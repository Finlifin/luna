//! Private required invocation during concrete staged-input preparation.
use super::*;
use comptime_interpretor::{ClosureIdentity, CodeSession, Interpreter, Value};
use std::sync::atomic::{AtomicU64, Ordering};

pub(super) fn mat_timings_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| {
        std::env::var("LUNA_MAT_TIMINGS")
            .ok()
            .is_some_and(|v| !v.is_empty() && v != "0" && v != "false")
    })
}

pub(super) struct MatStats {
    pub invoke_calls: AtomicU64,
    pub invoke_ns: AtomicU64,
    pub memo_hits: AtomicU64,
    pub memo_misses: AtomicU64,
    pub memo_uncacheable: AtomicU64,
    pub fast_freeze_hits: AtomicU64,
    pub snapshot_rebuilds: AtomicU64,
    pub snapshot_rebuild_ns: AtomicU64,
    pub vm_prep_ns: AtomicU64,
    pub vm_exec_ns: AtomicU64,
    pub freeze_ns: AtomicU64,
    pub type_init_calls: AtomicU64,
    pub type_init_ns: AtomicU64,
}

impl MatStats {
    const fn new() -> Self {
        Self {
            invoke_calls: AtomicU64::new(0),
            invoke_ns: AtomicU64::new(0),
            memo_hits: AtomicU64::new(0),
            memo_misses: AtomicU64::new(0),
            memo_uncacheable: AtomicU64::new(0),
            fast_freeze_hits: AtomicU64::new(0),
            snapshot_rebuilds: AtomicU64::new(0),
            snapshot_rebuild_ns: AtomicU64::new(0),
            vm_prep_ns: AtomicU64::new(0),
            vm_exec_ns: AtomicU64::new(0),
            freeze_ns: AtomicU64::new(0),
            type_init_calls: AtomicU64::new(0),
            type_init_ns: AtomicU64::new(0),
        }
    }

    pub(super) fn dump_and_reset(&self, label: &str) {
        let ic = self.invoke_calls.swap(0, Ordering::Relaxed);
        let ins = self.invoke_ns.swap(0, Ordering::Relaxed);
        let mh = self.memo_hits.swap(0, Ordering::Relaxed);
        let mm = self.memo_misses.swap(0, Ordering::Relaxed);
        let mu = self.memo_uncacheable.swap(0, Ordering::Relaxed);
        let ff = self.fast_freeze_hits.swap(0, Ordering::Relaxed);
        let sr = self.snapshot_rebuilds.swap(0, Ordering::Relaxed);
        let srns = self.snapshot_rebuild_ns.swap(0, Ordering::Relaxed);
        let vmpns = self.vm_prep_ns.swap(0, Ordering::Relaxed);
        let vmns = self.vm_exec_ns.swap(0, Ordering::Relaxed);
        let fzns = self.freeze_ns.swap(0, Ordering::Relaxed);
        let tic = self.type_init_calls.swap(0, Ordering::Relaxed);
        let tins = self.type_init_ns.swap(0, Ordering::Relaxed);
        eprintln!(
            "[mat:{label}] invoke={ic} ({:.1}ms) memo(hit={mh}, miss={mm}, uncache={mu}) fast_freeze={ff} snap_rebuild={sr} ({:.1}ms) vm_prep={:.1}ms vm_run={:.1}ms freeze={:.1}ms type_init={tic} ({:.1}ms)",
            ins as f64 / 1e6,
            srns as f64 / 1e6,
            vmpns as f64 / 1e6,
            vmns as f64 / 1e6,
            fzns as f64 / 1e6,
            tins as f64 / 1e6,
        );
    }
}

pub(super) static MAT_STATS: MatStats = MatStats::new();

// Immutable source declarations outlive individual detached invocation bodies.
// Each invocation still owns its VM, environment, phase checks and result graph.
pub(super) struct Snapshot {
    source: DeclarationSnapshot,
    code: CodeSession,
    source_package_ptr: usize,
    published_source: Option<std::sync::Weak<n::Package>>,
    seed_declarations: std::collections::BTreeSet<nir::DeclarationId>,
    seed_runtime_ids: std::collections::BTreeSet<nir::RuntimeId>,
    seed_primitives: std::collections::BTreeSet<nir::Primitive>,
    seed_structural: nir::reachable::StructuralKinds,
    covered_declarations: std::collections::HashSet<nir::DeclarationId>,
    covered_runtime_ids: std::collections::HashSet<nir::RuntimeId>,
    uncovered_impl_primitives: std::collections::HashSet<nir::Primitive>,
    uncovered_impl_structural_reps: std::collections::HashSet<Term>,
    seed_structural_reps: std::collections::HashSet<Term>,
}

/// Optional verified reachable-closure pre-seed from `InstantiationSession` so
/// `Snapshot::for_scope_expression` builds its pruned snapshot and `CodeSession`
/// once instead of rebuilding quadratically as each new declaration is encountered.
pub(super) struct SnapshotPreseed<'a> {
    pub declarations: &'a std::collections::BTreeSet<nir::DeclarationId>,
    pub implementations: &'a std::collections::BTreeSet<nir::DeclarationId>,
    pub runtime_ids: &'a std::collections::BTreeSet<nir::RuntimeId>,
    pub primitives: &'a std::collections::BTreeSet<nir::Primitive>,
    pub structural: &'a [bool; 8],
}

pub(super) struct OwnedSnapshotPreseed {
    pub declarations: std::collections::BTreeSet<nir::DeclarationId>,
    pub implementations: std::collections::BTreeSet<nir::DeclarationId>,
    pub runtime_ids: std::collections::BTreeSet<nir::RuntimeId>,
    pub primitives: std::collections::BTreeSet<nir::Primitive>,
    pub structural: [bool; 8],
}

impl OwnedSnapshotPreseed {
    pub(super) fn as_ref(&self) -> SnapshotPreseed<'_> {
        SnapshotPreseed {
            declarations: &self.declarations,
            implementations: &self.implementations,
            runtime_ids: &self.runtime_ids,
            primitives: &self.primitives,
            structural: &self.structural,
        }
    }
}

fn collect_covered_ids(
    pruned: &n::Package,
    seed_declarations: &std::collections::BTreeSet<nir::DeclarationId>,
    seed_runtime_ids: &std::collections::BTreeSet<nir::RuntimeId>,
) -> (
    std::collections::HashSet<nir::DeclarationId>,
    std::collections::HashSet<nir::RuntimeId>,
) {
    let mut decls = std::collections::HashSet::with_capacity(
        seed_declarations.len()
            + pruned.functions.len()
            + pruned.quote_templates.len()
            + pruned.structs.len()
            + pruned.enums.len()
            + pruned.newtypes.len()
            + pruned.traits.len()
            + pruned.implementations.len()
            + pruned.normal_forms.len()
            + pruned.statics.len()
            + pruned.effects.len(),
    );
    decls.extend(seed_declarations.iter().copied());
    for f in pruned.functions.iter().chain(&pruned.quote_templates) {
        decls.insert(f.declaration);
        decls.extend(f.type_parameters.iter().copied());
    }
    for s in &pruned.structs {
        decls.insert(s.declaration);
        decls.extend(s.type_parameters.iter().copied());
    }
    for e in &pruned.enums {
        decls.insert(e.declaration);
        decls.extend(e.type_parameters.iter().copied());
    }
    for nt in &pruned.newtypes {
        decls.insert(nt.declaration);
        decls.extend(nt.type_parameters.iter().copied());
    }
    for tr in &pruned.traits {
        decls.insert(tr.declaration);
        decls.insert(tr.self_parameter);
        decls.extend(tr.type_parameters.iter().copied());
        for m in &tr.methods {
            decls.insert(m.declaration);
            decls.extend(m.type_parameters.iter().copied());
        }
    }
    for imp in &pruned.implementations {
        decls.insert(imp.declaration);
        decls.extend(imp.type_parameters.iter().copied());
    }
    for nf in &pruned.normal_forms {
        decls.insert(nf.declaration);
    }
    for st in &pruned.statics {
        decls.insert(st.declaration);
    }
    for ef in &pruned.effects {
        decls.insert(ef.declaration);
    }
    let mut rts =
        std::collections::HashSet::with_capacity(seed_runtime_ids.len() + pruned.runtime_domains.len());
    rts.extend(seed_runtime_ids.iter().copied());
    rts.extend(pruned.runtime_domains.keys().copied());
    (decls, rts)
}

fn structural_kinds_from_flags(flags: &[bool; 8]) -> nir::reachable::StructuralKinds {
    let void = || Term::Primitive(nir::Primitive::Void);
    let mut reps = Vec::new();
    if flags[0] {
        reps.push(Term::Optional(Box::new(void())));
    }
    if flags[1] {
        reps.push(Term::ErrorResult {
            errors: vec![void()],
            result: Box::new(void()),
        });
    }
    if flags[2] {
        reps.push(Term::Pointer(Box::new(void())));
    }
    if flags[3] {
        reps.push(Term::Tuple(vec![]));
    }
    if flags[4] {
        reps.push(Term::Record(vec![]));
    }
    if flags[5] {
        reps.push(Term::Function {
            parameters: vec![],
            result: Box::new(void()),
        });
    }
    if flags[6] {
        reps.push(Term::Lift(Box::new(void())));
    }
    if flags[7] {
        reps.push(Term::Computation {
            effects: vec![],
            result: Box::new(void()),
        });
    }
    let mut structural = nir::reachable::StructuralKinds::default();
    if !reps.is_empty() {
        let mut decls = std::collections::BTreeSet::new();
        let mut rts = std::collections::BTreeSet::new();
        let mut prims = std::collections::BTreeSet::new();
        for term in reps {
            let probe = n::Expr {
                source: n::SourceRange { start: 0, end: 0 },
                ty: term,
                kind: K::Unit,
            };
            nir::reachable::seed_shapes_from_expr(
                &probe,
                &mut decls,
                &mut rts,
                &mut prims,
                &mut structural,
            );
        }
    }
    structural
}

fn collect_hydrated_impl_primitives(
    package: &n::Package,
    reachable_declarations: &std::collections::BTreeSet<nir::DeclarationId>,
) -> std::collections::BTreeSet<nir::Primitive> {
    let mut hydrated_fns: std::collections::HashSet<nir::DeclarationId> =
        std::collections::HashSet::with_capacity(
            package.functions.len()
                + package.quote_templates.len()
                + package.normal_forms.len()
                + package.runtime_function_identities.len()
                + package.open_function_identities.len()
                + package.method_links.len(),
        );
    for f in package.functions.iter().chain(&package.quote_templates) {
        hydrated_fns.insert(f.declaration);
    }
    for nf in &package.normal_forms {
        hydrated_fns.insert(nf.declaration);
    }
    for id in &package.runtime_function_identities {
        hydrated_fns.insert(id.declaration);
    }
    for id in &package.open_function_identities {
        hydrated_fns.insert(id.declaration);
    }
    for link in &package.method_links {
        hydrated_fns.insert(link.declaration);
    }
    for tr in &package.traits {
        for m in &tr.methods {
            hydrated_fns.insert(m.declaration);
            if let Some(def) = m.default {
                hydrated_fns.insert(def);
            }
        }
    }
    let mut candidate_prims = std::collections::BTreeSet::new();
    let mut unhydrated_prims = std::collections::HashSet::new();
    let mut dummy_decls = std::collections::BTreeSet::new();
    let mut dummy_rts = std::collections::BTreeSet::new();
    let mut dummy_struct = nir::reachable::StructuralKinds::default();
    for imp in &package.implementations {
        // `nir::reachable` only follows trait impls whose interface is reachable,
        // so an unhydrated impl for an unreachable upstream trait cannot be pulled in.
        if let Some(iface) = imp.interface
            && !reachable_declarations.contains(&iface)
        {
            continue;
        }
        let mut imp_prims = std::collections::BTreeSet::new();
        let probe = n::Expr {
            source: n::SourceRange { start: 0, end: 0 },
            ty: imp.subject.clone(),
            kind: K::Unit,
        };
        nir::reachable::seed_shapes_from_expr(
            &probe,
            &mut dummy_decls,
            &mut dummy_rts,
            &mut imp_prims,
            &mut dummy_struct,
        );
        if imp_prims.is_empty() {
            continue;
        }
        let all_hydrated = imp
            .methods
            .iter()
            .all(|(_, body_decl)| hydrated_fns.contains(body_decl));
        if all_hydrated {
            candidate_prims.extend(imp_prims);
        } else {
            unhydrated_prims.extend(imp_prims);
        }
    }
    candidate_prims.retain(|p| !unhydrated_prims.contains(p));
    candidate_prims
}

fn collect_uncovered_impl_shapes(
    source_package: &n::Package,
    covered_declarations: &std::collections::HashSet<nir::DeclarationId>,
) -> (
    std::collections::HashSet<nir::Primitive>,
    std::collections::HashSet<Term>,
) {
    let mut prims = std::collections::BTreeSet::new();
    let mut structural = nir::reachable::StructuralKinds::default();
    let mut dummy_decls = std::collections::BTreeSet::new();
    let mut dummy_rts = std::collections::BTreeSet::new();
    for imp in &source_package.implementations {
        if covered_declarations.contains(&imp.declaration) {
            continue;
        }
        if let Some(iface) = imp.interface
            && !covered_declarations.contains(&iface)
        {
            continue;
        }
        let probe = n::Expr {
            source: n::SourceRange { start: 0, end: 0 },
            ty: imp.subject.clone(),
            kind: K::Unit,
        };
        nir::reachable::seed_shapes_from_expr(
            &probe,
            &mut dummy_decls,
            &mut dummy_rts,
            &mut prims,
            &mut structural,
        );
    }
    (
        prims.into_iter().collect(),
        structural.representative_terms().into_iter().collect(),
    )
}

impl Snapshot {
    #[cfg(test)]
    fn capture(
        source: DeclarationSource<'_>,
        fuel: &mut usize,
    ) -> Result<Self, nir::copy_budget::CopyBudgetExhausted> {
        let source_package_ptr = source.package() as *const n::Package as usize;
        let source = source.retain_for_invocation(fuel)?;
        let code = CodeSession::new(source.package().clone());
        let seed_declarations = std::collections::BTreeSet::new();
        let seed_runtime_ids = std::collections::BTreeSet::new();
        let (covered_declarations, covered_runtime_ids) =
            collect_covered_ids(source.package(), &seed_declarations, &seed_runtime_ids);
        Ok(Self {
            source,
            code,
            source_package_ptr,
            published_source: None,
            seed_declarations,
            seed_runtime_ids,
            seed_primitives: std::collections::BTreeSet::new(),
            seed_structural: nir::reachable::StructuralKinds::default(),
            covered_declarations,
            covered_runtime_ids,
            uncovered_impl_primitives: std::collections::HashSet::new(),
            uncovered_impl_structural_reps: std::collections::HashSet::new(),
            seed_structural_reps: std::collections::HashSet::new(),
        })
    }

    fn for_scope_expression<'s>(
        slot: &'s mut Option<Self>,
        scope: &type_resolution::dispatch::DeclarationScope<'_>,
        expression: &n::Expr,
        extra_declarations: &[nir::DeclarationId],
        preseed: Option<&SnapshotPreseed<'_>>,
        fuel: &mut usize,
    ) -> Result<&'s mut Self, nir::copy_budget::CopyBudgetExhausted> {
        let package = scope.declaration_source().package();
        let source_package_ptr = package as *const n::Package as usize;
        let current_published = scope.published_snapshot();
        let mut expr_decls = std::collections::BTreeSet::new();
        let mut expr_rts = std::collections::BTreeSet::new();
        let mut expr_prims = std::collections::BTreeSet::new();
        let mut expr_structural = nir::reachable::StructuralKinds::default();
        nir::reachable::seed_shapes_from_expr(
            expression,
            &mut expr_decls,
            &mut expr_rts,
            &mut expr_prims,
            &mut expr_structural,
        );
        expr_decls.extend(extra_declarations.iter().copied());
        let same_source = slot.as_ref().is_some_and(|existing| {
            existing.source_package_ptr == source_package_ptr
                && match (&existing.published_source, current_published) {
                    (Some(prev), Some(curr)) => prev
                        .upgrade()
                        .is_some_and(|prev| std::sync::Arc::ptr_eq(&prev, curr.package())),
                    (None, None) => true,
                    _ => false,
                }
        });
        let covered = same_source
            && slot.as_ref().is_some_and(|existing| {
                let decls_ok = expr_decls
                    .iter()
                    .all(|id| existing.covered_declarations.contains(id));
                let rts_ok = expr_rts
                    .iter()
                    .all(|rt| existing.covered_runtime_ids.contains(rt));
                let prims_ok = expr_prims.iter().all(|p| {
                    existing.seed_primitives.contains(p)
                        || !existing.uncovered_impl_primitives.contains(p)
                });
                let struct_ok = expr_structural.is_subset(&existing.seed_structural)
                    || expr_structural.representative_terms().iter().all(|rep| {
                        existing.seed_structural_reps.contains(rep)
                            || !existing.uncovered_impl_structural_reps.contains(rep)
                    });
                decls_ok && rts_ok && prims_ok && struct_ok
            });
        if covered {
            return Ok(slot.as_mut().expect("source snapshot was captured"));
        }
        let rebuild_start = mat_timings_enabled().then(std::time::Instant::now);
        let mut merged_decls = slot
            .as_ref()
            .filter(|_| same_source)
            .map(|existing| existing.seed_declarations.clone())
            .unwrap_or_default();
        merged_decls.extend(expr_decls);
        let mut merged_rts = slot
            .as_ref()
            .filter(|_| same_source)
            .map(|existing| existing.seed_runtime_ids.clone())
            .unwrap_or_default();
        merged_rts.extend(expr_rts);
        let mut merged_prims = slot
            .as_ref()
            .filter(|_| same_source)
            .map(|existing| existing.seed_primitives.clone())
            .unwrap_or_default();
        merged_prims.extend(expr_prims);
        let mut merged_structural = slot
            .as_ref()
            .filter(|_| same_source)
            .map(|existing| existing.seed_structural)
            .unwrap_or_default();
        merged_structural.merge(expr_structural);
        // When an outer `InstantiationSession` has already verified a reachable
        // phase closure and ample budget is available, pre-seed the snapshot once
        // with that verified closure so we build one pruned snapshot and one
        // warm `CodeSession` instead of rebuilding O(K) times as declarations appear.
        if !same_source
            && *fuel >= 1_000_000
            && let Some(seed) = preseed
        {
            merged_decls.extend(seed.declarations.iter().copied());
            merged_decls.extend(seed.implementations.iter().copied());
            merged_rts.extend(seed.runtime_ids.iter().copied());
            merged_prims.extend(seed.primitives.iter().copied());
            merged_prims.extend(collect_hydrated_impl_primitives(package, &merged_decls));
            merged_structural.merge(structural_kinds_from_flags(seed.structural));
        }
        *fuel = fuel
            .checked_sub(1)
            .ok_or(nir::copy_budget::CopyBudgetExhausted::Steps)?;
        let decl_vec: Vec<_> = merged_decls.iter().copied().collect();
        let rt_vec: Vec<_> = merged_rts.iter().copied().collect();
        let mut shape_terms = merged_structural.representative_terms();
        shape_terms.extend(merged_prims.iter().copied().map(Term::Primitive));
        let shape_term_refs: Vec<_> = shape_terms.iter().collect();
        let seeds = nir::reachable::Seeds {
            declarations: &decl_vec,
            runtime_ids: &rt_vec,
            terms: &shape_term_refs,
            expressions: &[expression],
            include_package_zero: !package.builtin_implementation_packages.is_empty(),
            programs: None,
        };
        let pruned = nir::copy_budget::clone_reachable_declaration_source(package, &seeds, fuel)?;
        let (covered_declarations, covered_runtime_ids) =
            collect_covered_ids(&pruned, &merged_decls, &merged_rts);
        let (uncovered_impl_primitives, uncovered_impl_structural_reps) =
            collect_uncovered_impl_shapes(package, &covered_declarations);
        let seed_structural_reps = merged_structural
            .representative_terms()
            .into_iter()
            .collect();
        let source = DeclarationSnapshot::new(std::sync::Arc::new(pruned));
        let code = CodeSession::new(source.package().clone());
        if let Some(start) = rebuild_start {
            MAT_STATS.snapshot_rebuilds.fetch_add(1, Ordering::Relaxed);
            MAT_STATS
                .snapshot_rebuild_ns
                .fetch_add(start.elapsed().as_nanos() as u64, Ordering::Relaxed);
        }
        *slot = Some(Self {
            source,
            code,
            source_package_ptr,
            published_source: current_published.map(|s| std::sync::Arc::downgrade(s.package())),
            seed_declarations: merged_decls,
            seed_runtime_ids: merged_rts,
            seed_primitives: merged_prims,
            seed_structural: merged_structural,
            covered_declarations,
            covered_runtime_ids,
            uncovered_impl_primitives,
            uncovered_impl_structural_reps,
            seed_structural_reps,
        });
        Ok(slot.as_mut().expect("source snapshot was captured"))
    }
}

#[derive(Clone, Debug, PartialEq, Hash)]
struct CanonicalExpr(n::Expr);

impl Eq for CanonicalExpr {}

/// Pure, scope-keyed memoization cache for closed staged comptime evaluations
/// (`invoke_staged_input`) that produce data results without publishing new
/// definitions. Invalidates automatically whenever the declaration source or
/// published nominal snapshot changes.
#[derive(Default)]
pub(super) struct StagedMemoCache {
    source_package_ptr: usize,
    published_source: Option<std::sync::Weak<n::Package>>,
    entries: std::collections::HashMap<CanonicalExpr, n::Expr>,
}

impl StagedMemoCache {
    fn sync_scope(&mut self, scope: &type_resolution::dispatch::DeclarationScope<'_>) {
        let source_package_ptr = scope.declaration_source().package() as *const n::Package as usize;
        let current_published = scope.published_snapshot();
        let same = self.source_package_ptr == source_package_ptr
            && match (&self.published_source, current_published) {
                (Some(prev), Some(curr)) => prev
                    .upgrade()
                    .is_some_and(|prev| std::sync::Arc::ptr_eq(&prev, curr.package())),
                (None, None) => true,
                _ => false,
            };
        if !same {
            self.entries.clear();
            self.source_package_ptr = source_package_ptr;
            self.published_source = current_published.map(|s| std::sync::Arc::downgrade(s.package()));
        }
    }

    fn get(
        &mut self,
        scope: &type_resolution::dispatch::DeclarationScope<'_>,
        key: &CanonicalExpr,
    ) -> Option<&n::Expr> {
        self.sync_scope(scope);
        self.entries.get(key)
    }

    fn insert(
        &mut self,
        scope: &type_resolution::dispatch::DeclarationScope<'_>,
        key: CanonicalExpr,
        value: n::Expr,
    ) {
        self.sync_scope(scope);
        if self.entries.len() < 16_384 {
            self.entries.insert(key, value);
        }
    }
}

fn canonicalize_expr_for_memo(expression: &n::Expr) -> Option<CanonicalExpr> {
    // Bound memo key construction so huge expressions bypass caching cheaply.
    let mut node_budget = 2048usize;
    let mut can_cache = true;
    if iir::visit::expression_pruned(expression, &mut node_budget, |expr, _| {
        if !can_cache {
            return Ok(false);
        }
        match &expr.kind {
            K::Closure { .. }
            | K::Match { .. }
            | K::LetPattern { .. }
            | K::Loop { .. }
            | K::Break(_)
            | K::Continue(_)
            | K::EffectHandle { .. }
            | K::EffectRequest { .. }
            | K::EffectResume(_)
            | K::Assign { .. }
            | K::BitAssign { .. }
            | K::BitUpdate { .. }
            | K::PublishLocalDef { .. } => {
                can_cache = false;
                return Ok(false);
            }
            K::NominalType {
                bindings: Some(_), ..
            }
            | K::CheckTypeAlias {
                bindings: Some(_), ..
            } => {
                can_cache = false;
                return Ok(false);
            }
            K::ApplyNormalForm {
                plan: Some(plan), ..
            } if !plan.bindings.is_empty() => {
                can_cache = false;
                return Ok(false);
            }
            K::Call { arguments, .. } if arguments.iter().any(|arg| arg.is_default) => {
                can_cache = false;
                return Ok(false);
            }
            _ => Ok(true),
        }
    })
    .is_err()
        || !can_cache
    {
        return None;
    }

    fn alpha_normalize(
        expr: &mut n::Expr,
        env: &mut std::collections::HashMap<n::LocalId, n::LocalId>,
        next_local: &mut u32,
        fuel: &mut usize,
    ) -> bool {
        let mut ok = true;
        let res = iir::visit::expression_mut_pruned(expr, fuel, |node, fuel| {
            if !ok {
                return Ok(false);
            }
            node.source = n::SourceRange { start: 0, end: 0 };
            match &mut node.kind {
                K::Block { statements, result } | K::CallPreparation { statements, result } => {
                    let has_let = statements
                        .iter()
                        .any(|stmt| matches!(stmt.kind, K::Let { .. }));
                    let saved = has_let.then(|| env.clone());
                    for stmt in statements.iter_mut() {
                        if let K::Let { binding, value } = &mut stmt.kind {
                            stmt.source = n::SourceRange { start: 0, end: 0 };
                            if !alpha_normalize(value, env, next_local, fuel) {
                                ok = false;
                                break;
                            }
                            let canonical_id = n::LocalId {
                                owner: 0,
                                index: *next_local,
                            };
                            *next_local = next_local.saturating_add(1);
                            env.insert(*binding, canonical_id);
                            *binding = canonical_id;
                        } else if !alpha_normalize(stmt, env, next_local, fuel) {
                            ok = false;
                            break;
                        }
                    }
                    if ok && let Some(res_expr) = result.as_deref_mut() {
                        if !alpha_normalize(res_expr, env, next_local, fuel) {
                            ok = false;
                        }
                    }
                    if let Some(saved) = saved {
                        *env = saved;
                    }
                    Ok(false)
                }
                K::Let { .. } => {
                    ok = false;
                    Ok(false)
                }
                K::Local(id) => {
                    if let Some(&canonical_id) = env.get(id) {
                        *id = canonical_id;
                    } else {
                        ok = false;
                    }
                    Ok(false)
                }
                K::Call {
                    parameter_bindings, ..
                } => {
                    parameter_bindings.clear();
                    Ok(true)
                }
                _ => Ok(true),
            }
        });
        res.is_ok() && ok
    }

    let mut canonical = expression.clone();
    let mut env = std::collections::HashMap::new();
    let mut next_local = 0u32;
    let mut fuel = 4096usize;
    if alpha_normalize(&mut canonical, &mut env, &mut next_local, &mut fuel) {
        Some(CanonicalExpr(canonical))
    } else {
        None
    }
}

fn is_pure_cacheable_result(expr: &n::Expr) -> bool {
    let mut fuel = 4096usize;
    let mut pure_data = true;
    let ok = iir::visit::expression_pruned(expr, &mut fuel, |node, _| {
        if !pure_data {
            return Ok(false);
        }
        if matches!(
            node.kind,
            K::Closure { .. } | K::Block { .. } | K::Let { .. } | K::CallPreparation { .. }
        ) {
            pure_data = false;
            return Ok(false);
        }
        Ok(true)
    });
    ok.is_ok() && pure_data
}

fn restamp_expr_source(expr: &mut n::Expr, source: n::SourceRange) {
    let mut fuel = usize::MAX;
    let _ = iir::visit::expression_mut(expr, &mut fuel, |node, _| {
        node.source = source;
        Ok(())
    });
}

struct InvocationFailure(&'static str, comptime_interpretor::Error, Option<String>);

impl std::fmt::Display for InvocationFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "staged comptime {}: {}", self.0, self.1)?;
        if let Some(reason) = &self.2 {
            write!(f, "; definition publication: {reason}")?;
        }
        Ok(())
    }
}

impl Snapshot {
    fn execute(
        &mut self,
        expression: &n::Expr,
        world: crate::capabilities::World<'_>,
        limits: Budget,
        fuel: &mut usize,
        publication: Option<(&dyn Expansion, u64)>,
    ) -> Result<(Value, Option<(n::PublishedDefinitions, u32)>), InvocationFailure> {
        let snapshot = self.source.package();
        // The checked expression is source code, not a concrete IIR closure.
        // Resolve each demanded member in the same immutable declaration world;
        // rebuilding every concrete implementation here duplicates outer work.
        let source_queries = SourceInvocationQueries::in_source(
            DeclarationSource::Snapshot(&self.source),
            world.context,
            world.assumptions,
        );
        let solver = |predicate: &n::TypePredicate, remaining: &mut u64| {
            source_queries.check(
                predicate,
                Budget {
                    steps: usize::MAX,
                    ..limits
                },
                remaining,
            )
        };
        let associated_resolver =
            |access: &n::Expr, remaining: &mut u64| source_queries.associated(access, remaining);
        let method_resolver =
            |callee: &n::Expr, remaining: &mut u64| source_queries.resolve(callee, remaining);
        let mut invocation_budget = comptime_interpretor::Budget {
            steps: std::mem::take(fuel) as u64,
            depth: 128,
        };
        let publisher = publication
            .and_then(|(provider, owner)| provider.definition_publisher(snapshot, owner, &solver));
        let prep_start = mat_timings_enabled().then(std::time::Instant::now);
        let prepared = Interpreter::for_comptime_resolving_in_scope_in_session(
            snapshot,
            &mut self.code,
            world.assumptions,
            &[],
            &[],
            comptime_interpretor::SourceResolvers {
                types: &solver,
                methods: &method_resolver,
                associated: &associated_resolver,
            },
            &mut invocation_budget,
        );
        if let Some(start) = prep_start {
            MAT_STATS
                .vm_prep_ns
                .fetch_add(start.elapsed().as_nanos() as u64, Ordering::Relaxed);
        }
        *fuel = usize::try_from(invocation_budget.steps).unwrap_or(usize::MAX);
        let mut interpreter =
            prepared.map_err(|error| InvocationFailure("preparation", error, None))?;
        if let Some(service) = publisher.as_deref() {
            interpreter = interpreter.with_definition_service(service);
        }
        let run_start = mat_timings_enabled().then(std::time::Instant::now);
        let value = interpreter.with_code_session(&mut self.code, |vm| {
            vm.invoke_comptime_expression(expression)
        });
        *fuel = usize::try_from(interpreter.remaining_steps()).unwrap_or(usize::MAX);
        drop(interpreter);
        if let Some(start) = run_start {
            MAT_STATS
                .vm_exec_ns
                .fetch_add(start.elapsed().as_nanos() as u64, Ordering::Relaxed);
        }
        let value = value.map_err(|error| {
            InvocationFailure(
                "invocation",
                error,
                publisher.as_ref().and_then(|p| p.last_diagnostic()),
            )
        })?;
        Ok((value, publisher.map(|p| p.finish())))
    }
}

pub(super) fn type_initializer_host<'a>(
    expansion: Option<&'a dyn Expansion>,
    retained: &'a mut Option<Snapshot>,
    preseed: Option<SnapshotPreseed<'a>>,
) -> impl FnMut(
    &type_resolution::dispatch::DeclarationScope<'_>,
    &Term,
    Id,
    n::SourceRange,
    &mut Budget,
) -> Result<crate::associated::TypeInitializerResult, nir::NominalAdmissionError>
+ 'a {
    move |scope, key, implementation, site, budget| {
        let ti_start = mat_timings_enabled().then(std::time::Instant::now);
        if ti_start.is_some() {
            MAT_STATS.type_init_calls.fetch_add(1, Ordering::Relaxed);
        }
        let _ti_guard = ti_start.map(|start| {
            struct Guard(std::time::Instant);
            impl Drop for Guard {
                fn drop(&mut self) {
                    MAT_STATS
                        .type_init_ns
                        .fetch_add(self.0.elapsed().as_nanos() as u64, Ordering::Relaxed);
                }
            }
            Guard(start)
        });
        crate::associated::charge_projection_copy(key, &mut budget.steps)?;
        let read = match key {
            Term::AssociatedType {
                origin,
                arguments,
                subject,
            } => n::Expr {
                source: site,
                ty: Term::Primitive(nir::Primitive::Type),
                kind: K::AssociatedValue {
                    interface: n::InterfaceInstance {
                        declaration: origin.interface,
                        arguments: arguments.clone(),
                    },
                    subject: subject.as_ref().clone(),
                    member: origin.member,
                },
            },
            Term::AssociatedTypeCall(call) => crate::associated::associated_call_expression(
                scope.capabilities().traits,
                call,
                site,
                scope.capabilities().context.scope(),
                &mut budget.steps,
            )?,
            Term::ComptimeCall(call) => {
                let package = scope.declaration_source().package();
                let function = package
                    .functions
                    .iter()
                    .find(|f| f.declaration == call.declaration)
                    .ok_or("comptime call target declaration missing")?;
                crate::associated::comptime_call_expression(
                    function,
                    call,
                    site,
                    &mut budget.steps,
                )?
            }
            _ => return Err("expected an associated Type projection".into()),
        };
        let snapshot = Snapshot::for_scope_expression(
            retained,
            scope,
            &read,
            &[implementation],
            preseed.as_ref(),
            &mut budget.steps,
        )
        .map_err(|_| nir::NominalAdmissionError::Budget)?;
        match snapshot.execute(
            &read,
            scope.capabilities(),
            *budget,
            &mut budget.steps,
            expansion.map(|p| (p, implementation.package)),
        ) {
            Ok((Value::Type(value), publication)) => {
                Ok(crate::associated::TypeInitializerResult { value, publication })
            }
            Ok((other, publication)) if matches!(key, Term::ComptimeCall(_)) => {
                let mut rt_budget = comptime_runtime::Budget {
                    steps: budget.steps,
                    max_limbs: 4096,
                };
                let value = other.to_normal_term(&mut rt_budget).map_err(|error| {
                    format!(
                        "comptime call result export failed: {}",
                        crate::fmt_comptime_error_kind(error)
                    )
                })?;
                budget.steps = rt_budget.steps;
                Ok(crate::associated::TypeInitializerResult { value, publication })
            }
            Ok(_) => Err("associated Type initializer did not return a type identity".into()),
            Err(InvocationFailure(
                _,
                comptime_interpretor::Error {
                    kind: comptime_interpretor::ErrorKind::StepsExhausted,
                    ..
                },
                _,
            )) => Err(nir::NominalAdmissionError::Budget),
            Err(failure) => Err(failure.to_string().into()),
        }
    }
}

#[derive(Default)]
struct FrozenGraph {
    // Retaining each Arc makes identity stable until the whole snapshot finishes.
    // None marks a currently active closure and detects recursive environments.
    closures: std::collections::HashMap<ClosureIdentity, Option<(n::LocalId, Term)>>,
    bindings: Vec<n::Expr>,
}

impl Builder<'_, '_> {
    /// Keep completed data cheap; all computation uses the ordinary source VM.
    /// Shape recognition does not validate a value. Validation/copy failures
    /// propagate directly and must never trigger a second execution attempt.
    pub(super) fn complete_staged_input(
        &mut self,
        expression: &n::Expr,
    ) -> Result<n::Expr, String> {
        let mut data = true;
        iir::visit::expression_pruned(expression, &mut self.fuel, |expr, _| {
            if !data {
                return Ok(false);
            }
            data = matches!(
                expr.kind,
                K::Unit
                    | K::TypeValue(_)
                    | K::Function(_)
                    | K::FunctionInstance { .. }
                    | K::TraitMethod { .. }
                    | K::Tuple(_)
                    | K::Array(_)
                    | K::TypeList(_)
                    | K::Record { .. }
                    | K::AnonymousRecord { .. }
                    | K::Variant { .. }
                    | K::OptionalAbsent
                    | K::OptionalPresent(_)
                    | K::Literal(_)
            ) && !matches!(
                expr.kind,
                K::Literal(n::Literal::PendingInteger { .. } | n::Literal::PendingFloat { .. })
            );
            Ok(data)
        })?;
        if !data {
            return self.invoke_staged_input(expression);
        }
        iir::staging::canonical_input_with_layouts(
            self.world.scope().declaration_source().package().into(),
            expression,
            &mut self.fuel,
        )?;
        let mut remaining = self.fuel as u64;
        let copied = nir::copy_budget::charge_expression(expression, &mut remaining);
        self.fuel = usize::try_from(remaining).unwrap_or(usize::MAX);
        copied.map_err(|limit| {
            format!(
                "staged data copy budget exhausted: {}",
                crate::fmt_copy_budget(limit)
            )
        })?;
        Ok(expression.clone())
    }

    /// Fast-path trivial scalar `K::ComptimeValue(term)` nodes without spinning up
    /// a comptime VM frame. Validates domain/range identically via
    /// `nir::comptime_values::validate_in` and falls back to `invoke_staged_input`
    /// for composite/Type/function/int values.
    pub(super) fn try_fast_freeze_comptime_value(
        &mut self,
        expr: &n::Expr,
    ) -> Result<Option<n::Expr>, String> {
        let K::ComptimeValue(value) = &expr.kind else {
            return Ok(None);
        };
        use nir::Primitive as P;
        let kind = match (value, &expr.ty) {
            (Term::Unit, Term::Primitive(P::Void)) => K::Unit,
            (Term::Bool(b), Term::Primitive(P::Bool)) => K::Literal(n::Literal::Bool(*b)),
            (Term::Char(c), Term::Primitive(P::Char)) => K::Literal(n::Literal::Char(*c)),
            (Term::String(s), Term::Primitive(P::Str)) => {
                K::Literal(n::Literal::String(s.as_ref().to_owned()))
            }
            (Term::Symbol(s), Term::Primitive(P::Symbol)) => {
                K::Literal(n::Literal::Symbol(s.as_ref().to_owned()))
            }
            (Term::Float16(bits), Term::Primitive(P::F16)) => {
                K::Literal(n::Literal::Float16(*bits))
            }
            (Term::BFloat16(bits), Term::Primitive(P::Bf16)) => {
                K::Literal(n::Literal::BFloat16(*bits))
            }
            (Term::Float32(bits), Term::Primitive(P::F32)) => {
                K::Literal(n::Literal::Float32(*bits))
            }
            (Term::Float64(bits), Term::Primitive(P::F64)) => {
                K::Literal(n::Literal::Float64(*bits))
            }
            (
                Term::Integer(int),
                Term::Primitive(P::I8 | P::I16 | P::I32 | P::I64 | P::I128 | P::Isize),
            ) => {
                let Some(v) = int.to_i128().ok() else {
                    return Ok(None);
                };
                K::Literal(n::Literal::SignedInteger(v))
            }
            (
                Term::Integer(int),
                Term::Primitive(P::U8 | P::U16 | P::U32 | P::U64 | P::U128 | P::Usize),
            ) => {
                let Some(v) = int.to_u128().ok() else {
                    return Ok(None);
                };
                K::Literal(n::Literal::UnsignedInteger(v))
            }
            _ => return Ok(None),
        };
        self.tick(0)?;
        let validated =
            nir::comptime_values::validate_in(value, &expr.ty, self.package.target, &mut self.fuel);
        match validated {
            Ok(()) => {}
            Err(nir::comptime_values::Error::Budget) => {
                return Err("staged comptime value validation budget exhausted".into());
            }
            Err(_) => {
                // Defer invalid domain mismatches to the source VM so diagnostic
                // formatting matches the exact interpreter error path.
                return Ok(None);
            }
        }
        if mat_timings_enabled() {
            MAT_STATS.fast_freeze_hits.fetch_add(1, Ordering::Relaxed);
        }
        Ok(Some(n::Expr {
            source: expr.source,
            ty: expr.ty.clone(),
            kind,
        }))
    }

    pub(super) fn invoke_staged_input(&mut self, expression: &n::Expr) -> Result<n::Expr, String> {
        let invoke_start = mat_timings_enabled().then(std::time::Instant::now);
        if invoke_start.is_some() {
            MAT_STATS.invoke_calls.fetch_add(1, Ordering::Relaxed);
        }
        self.tick(0)?;
        let memo_key = if self.world.capabilities().assumptions.is_empty() {
            canonicalize_expr_for_memo(expression)
        } else {
            None
        };
        if let Some(ref key) = memo_key
            && let Some(cached) = self.staged_memo.get(self.world.scope(), key).cloned()
        {
            if let Some(start) = invoke_start {
                MAT_STATS.memo_hits.fetch_add(1, Ordering::Relaxed);
                MAT_STATS
                    .invoke_ns
                    .fetch_add(start.elapsed().as_nanos() as u64, Ordering::Relaxed);
            }
            iir::visit::expression(expression, &mut self.fuel, |_, _| Ok(()))?;
            crate::associated::charge_projection_copy(&expression.ty, &mut self.fuel)
                .map_err(|_| "staged result type budget exhausted")?;
            let mut remaining = self.fuel as u64;
            let copied = nir::copy_budget::charge_expression(&cached, &mut remaining);
            self.fuel = usize::try_from(remaining).unwrap_or(usize::MAX);
            copied.map_err(|limit| {
                format!(
                    "staged memo copy budget exhausted: {}",
                    crate::fmt_copy_budget(limit)
                )
            })?;
            let mut result = cached;
            restamp_expr_source(&mut result, expression.source);
            return Ok(result);
        }
        if invoke_start.is_some() {
            if memo_key.is_some() {
                MAT_STATS.memo_misses.fetch_add(1, Ordering::Relaxed);
            } else {
                MAT_STATS.memo_uncacheable.fetch_add(1, Ordering::Relaxed);
            }
        }
        let preseed = self
            .snapshot_preseed
            .as_ref()
            .map(OwnedSnapshotPreseed::as_ref);
        Snapshot::for_scope_expression(
            &mut self.invocation_snapshot,
            self.world.scope(),
            expression,
            &[],
            preseed.as_ref(),
            &mut self.fuel,
        )
        .map_err(|error| {
            format!(
                "staged source retention budget exhausted: {}",
                crate::fmt_copy_budget(error)
            )
        })?;
        let mut snapshot = self
            .invocation_snapshot
            .take()
            .expect("source snapshot was captured");
        let (result, published_any) = self.invoke_with_snapshot(expression, &mut snapshot);
        self.invocation_snapshot = Some(snapshot);
        if let Some(start) = invoke_start {
            MAT_STATS
                .invoke_ns
                .fetch_add(start.elapsed().as_nanos() as u64, Ordering::Relaxed);
        }
        let result = result?;
        if !published_any
            && let Some(key) = memo_key
            && is_pure_cacheable_result(&result)
        {
            self.staged_memo
                .insert(self.world.scope(), key, result.clone());
        }
        Ok(result)
    }

    fn invoke_with_snapshot(
        &mut self,
        expression: &n::Expr,
        retained: &mut Snapshot,
    ) -> (Result<n::Expr, String>, bool) {
        if let Err(err) = iir::visit::expression(expression, &mut self.fuel, |_, _| Ok(())) {
            return (Err(err), false);
        }
        if crate::associated::charge_projection_copy(&expression.ty, &mut self.fuel).is_err() {
            return (Err("staged result type budget exhausted".into()), false);
        }
        let owner = self.expression_owner;
        let (value, generated) = match retained
            .execute(
                expression,
                self.world.capabilities(),
                self.budget,
                &mut self.fuel,
                self.expansion.zip(owner),
            )
            .map_err(|failure| failure.to_string())
        {
            Ok(pair) => pair,
            Err(err) => return (Err(err), false),
        };
        let mut budget = Budget {
            steps: self.fuel,
            ..self.budget
        };
        let freeze = |package: &n::Package, budget: &mut Budget| {
            ValueFreezer { package, budget }.freeze_staged_value(
                value,
                &expression.ty,
                expression.source,
                0,
            )
        };
        let (result, published_any) = match generated {
            Some((definitions, next)) if !definitions.is_empty() => (
                self.world.with_published_nominals(
                    definitions,
                    owner.expect("configured publisher has an owner"),
                    next,
                    &mut budget,
                    freeze,
                ),
                true,
            ),
            _ => (
                freeze(
                    self.world.scope().declaration_source().package(),
                    &mut budget,
                ),
                false,
            ),
        };
        self.fuel = budget.steps;
        (result, published_any)
    }
}

struct ValueFreezer<'p, 'b> {
    package: &'p n::Package,
    budget: &'b mut Budget,
}

impl ValueFreezer<'_, '_> {
    fn freeze_staged_value(
        &mut self,
        value: Value,
        ty: &Term,
        source: n::SourceRange,
        depth: usize,
    ) -> Result<n::Expr, String> {
        let mut graph = FrozenGraph::default();
        let result = self.freeze_staged_value_in(&value, ty, source, depth, &mut graph)?;
        if graph.bindings.is_empty() {
            return Ok(result);
        }
        crate::associated::charge_projection_copy(ty, &mut self.budget.steps)
            .map_err(|_| "staged snapshot result type copy budget exhausted")?;
        // All generated bindings are private to this block. Capture initializers
        // refer only to these bindings; closure bodies use their own environments.
        Ok(n::Expr {
            source,
            ty: ty.clone(),
            kind: K::Block {
                statements: graph.bindings,
                result: Some(Box::new(result)),
            },
        })
    }

    fn freeze_staged_value_in(
        &mut self,
        value: &Value,
        ty: &Term,
        source: n::SourceRange,
        depth: usize,
        graph: &mut FrozenGraph,
    ) -> Result<n::Expr, String> {
        if depth >= self.budget.max_depth.min(128) || self.budget.steps == 0 {
            return Err("dispatch materialization budget exhausted".into());
        }
        self.budget.steps -= 1;
        crate::associated::charge_projection_copy(ty, &mut self.budget.steps)
            .map_err(|_| "staged value type copy budget exhausted")?;
        let kind = match value {
            Value::IirCallable(_) | Value::FunctionInstance { .. }
                if matches!(ty.callable_signature(), Term::Function { .. }) =>
            {
                if let Value::IirCallable(handle) = value
                    && ty.is_comptime_callable() != handle.ty().is_comptime_callable()
                {
                    return Err("staged callable phase mismatch".into());
                }
                let (declaration, arguments) = value
                    .declaration_instance()
                    .ok_or("staged callable lacks declaration instance")?;
                // The source VM has checked this result against `ty`. Named
                // identities can belong to either phase; freezing preserves
                // the original signature rather than granting runtime entry.
                for argument in arguments {
                    nir::type_computations::charge_term(argument, &mut self.budget.steps)
                        .map_err(|error| error.to_string())?;
                    iir::completed_type_in_domains(
                        argument,
                        Some(&self.package.runtime_domains),
                        &mut self.budget.steps,
                    )?;
                }
                K::FunctionInstance {
                    declaration,
                    arguments: arguments.to_vec(),
                }
            }
            Value::RuntimeTraitMethod(identity)
                if !ty.is_comptime_callable()
                    && matches!(ty.callable_signature(), Term::Function { .. }) =>
            {
                let comptime_interpretor::TraitMethodIdentity {
                    interface,
                    subject,
                    member,
                    method_arguments,
                } = identity.as_ref();
                for argument in std::iter::once(subject)
                    .chain(&interface.arguments)
                    .chain(method_arguments)
                {
                    nir::type_computations::charge_term(argument, &mut self.budget.steps)
                        .map_err(|error| error.to_string())?;
                    iir::completed_type_in_domains(
                        argument,
                        Some(&self.package.runtime_domains),
                        &mut self.budget.steps,
                    )?;
                }
                K::TraitMethod {
                    interface: interface.declaration,
                    interface_arguments: interface.arguments.clone(),
                    subject: subject.clone(),
                    member: *member,
                    method_arguments: method_arguments.clone(),
                }
            }
            Value::Function(declaration)
                if matches!(ty.callable_signature(), Term::Function { .. }) =>
            {
                K::Function(*declaration)
            }
            Value::Closure(closure)
                if matches!(ty.callable_signature(), Term::Function { .. })
                    && ty.is_comptime_callable() == closure.ty().is_comptime_callable() =>
            {
                let identity = ClosureIdentity::new(closure);
                if let Some(previous) = graph.closures.get(&identity) {
                    let (binding, previous_type) = previous
                        .as_ref()
                        .ok_or("cyclic staged closure environment")?;
                    if previous_type != ty {
                        return Err("shared staged closure type mismatch".into());
                    }
                    return Ok(n::Expr {
                        source,
                        ty: ty.clone(),
                        kind: K::Local(*binding),
                    });
                }
                let capture_types: &[Term] = match ty {
                    Term::Closure { environment, .. } => environment,
                    _ => &[],
                };
                if capture_types.len() != closure.captured_values().len() {
                    return Err("staged closure environment shape mismatch".into());
                }
                graph.closures.insert(identity.clone(), None);
                let mut steps = self.budget.steps as u64;
                let checked = nir::copy_budget::charge_type_rewrite(closure.body(), &mut steps);
                self.budget.steps = usize::try_from(steps).unwrap_or(usize::MAX);
                checked.map_err(|error| {
                    format!(
                        "staged closure body exceeds copy limits: {}",
                        crate::fmt_copy_budget(error)
                    )
                })?;
                self.budget.steps = self
                    .budget
                    .steps
                    .checked_sub(capture_types.len() + closure.parameters().len())
                    .ok_or("staged closure environment budget exhausted")?;
                let mut captures = Vec::new();
                for ((binding, value), capture_type) in closure.captured_values().zip(capture_types)
                {
                    let captured = if let Value::Storage(cell) = value {
                        let mut steps = self.budget.steps as u64;
                        let result = cell.inspect_owned(&mut steps, 128, |value, steps| {
                            self.budget.steps = usize::try_from(*steps).unwrap_or(usize::MAX);
                            let result = self.freeze_staged_value_in(
                                value,
                                capture_type,
                                source,
                                depth + 1,
                                graph,
                            );
                            *steps = self.budget.steps as u64;
                            result
                        });
                        self.budget.steps = usize::try_from(steps).unwrap_or(usize::MAX);
                        result.map_err(|e| {
                            format!(
                                "staged capture storage: {}",
                                crate::fmt_comptime_error_kind(e)
                            )
                        })??
                    } else {
                        self.freeze_staged_value_in(value, capture_type, source, depth + 1, graph)?
                    };
                    captures.push(n::Capture {
                        binding,
                        ty: capture_type.clone(),
                        value: Some(Box::new(captured)),
                    });
                }
                let binding = n::LocalId {
                    owner: u32::MAX,
                    index: u32::try_from(graph.bindings.len())
                        .map_err(|_| "staged closure binding space exhausted")?,
                };
                let value = n::Expr {
                    source,
                    ty: ty.clone(),
                    kind: K::Closure {
                        parameters: closure.parameters().to_vec(),
                        captures,
                        body: closure.body().clone(),
                    },
                };
                graph.bindings.push(n::Expr {
                    source,
                    ty: Term::Primitive(nir::Primitive::Void),
                    kind: K::Let {
                        binding,
                        value: Box::new(value),
                    },
                });
                graph.closures.insert(identity, Some((binding, ty.clone())));
                K::Local(binding)
            }
            Value::Optional { ty: actual, value } => {
                if actual != ty {
                    return Err("staged optional identity mismatch".into());
                }
                let Term::Optional(payload) = ty else {
                    return Err("staged optional type missing".into());
                };
                match value {
                    None => K::OptionalAbsent,
                    Some(value) => K::OptionalPresent(Box::new(self.freeze_staged_value_in(
                        value,
                        payload,
                        source,
                        depth + 1,
                        graph,
                    )?)),
                }
            }
            Value::ErrorResult {
                ty: actual,
                error,
                value,
            } => {
                if actual != ty {
                    return Err("staged error result identity mismatch".into());
                }
                let Term::ErrorResult { errors, result } = ty else {
                    return Err("staged error result type missing".into());
                };
                let (conversion, domain) = match error {
                    None => (nir::error_results::Conversion::Success, result.as_ref()),
                    Some(index) => (
                        nir::error_results::Conversion::Failure,
                        errors
                            .get(*index)
                            .ok_or("staged error result tag invalid")?,
                    ),
                };
                K::ErrorConvert {
                    conversion,
                    value: Box::new(self.freeze_staged_value_in(
                        value,
                        domain,
                        source,
                        depth + 1,
                        graph,
                    )?),
                }
            }
            Value::Newtype { ty: actual, value } => {
                if actual != ty {
                    return Err("staged newtype identity mismatch".into());
                }
                let Term::Nominal {
                    declaration,
                    arguments,
                } = ty
                else {
                    return Err("staged newtype requires a nominal type".into());
                };
                let package = self.package;
                let definition = package
                    .newtypes
                    .iter()
                    .find(|definition| definition.declaration == *declaration)
                    .ok_or("staged newtype declaration is missing")?;
                self.budget.steps = self
                    .budget
                    .steps
                    .checked_sub(package.newtypes.len())
                    .ok_or("staged newtype layout budget exhausted")?;
                let representation = definition
                    .representation_budgeted(arguments, &[], &mut self.budget.steps)
                    .map_err(|error| error.to_string())?;
                K::NewtypeConvert(Box::new(self.freeze_staged_value_in(
                    value,
                    &representation,
                    source,
                    depth + 1,
                    graph,
                )?))
            }
            Value::Unit => K::Unit,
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
                // Preserve the existing exact floating-domain checks. This
                // serialization helper does not confer type admission.
                let expected = match scalar {
                    Value::Float(_) => Some(nir::Primitive::Float),
                    Value::Float16(_) => Some(nir::Primitive::F16),
                    Value::BFloat16(_) => Some(nir::Primitive::Bf16),
                    Value::Float32(_) => Some(nir::Primitive::F32),
                    Value::Float64(_) => Some(nir::Primitive::F64),
                    _ => None,
                };
                if expected.is_some_and(|domain| *ty != Term::Primitive(domain)) {
                    return Err("staged floating value identity mismatch".into());
                }
                let mut budget = comptime_runtime::Budget {
                    steps: self.budget.steps,
                    max_limbs: 4096,
                };
                let literal = scalar.freeze_literal(&mut budget);
                self.budget.steps = budget.steps;
                K::Literal(
                    literal
                        .map_err(|e| e.to_string())?
                        .ok_or("staged scalar lacks literal representation")?,
                )
            }
            Value::Type(v) => {
                crate::associated::charge_projection_copy(v, &mut self.budget.steps)
                    .map_err(|_| "staged Type payload copy budget exhausted")?;
                K::TypeValue(v.clone())
            }
            Value::List { ty: actual, values } => {
                if actual != ty {
                    return Err("staged list type identity mismatch".into());
                }
                let element = self
                    .package
                    .normal_forms
                    .iter()
                    .find_map(|head| head.list_element(ty))
                    .cloned()
                    .ok_or("staged list requires trusted meta.List")?;
                self.budget.steps = self
                    .budget
                    .steps
                    .checked_sub(values.len())
                    .ok_or("staged list budget exhausted")?;
                K::TypeList(
                    values
                        .into_iter()
                        .map(|value| {
                            self.freeze_staged_value_in(value, &element, source, depth + 1, graph)
                        })
                        .collect::<Result<_, _>>()?,
                )
            }
            Value::Object(object) => {
                if *ty != Term::Primitive(nir::Primitive::Object) {
                    return Err("staged Object identity mismatch".into());
                }
                let entries = object.entries();
                self.budget.steps = self
                    .budget
                    .steps
                    .checked_sub(entries.len())
                    .ok_or("staged Object entry budget exhausted")?;
                let mut names = Vec::with_capacity(entries.len());
                let mut fields = Vec::with_capacity(entries.len());
                for entry in entries {
                    self.budget.steps = self
                        .budget
                        .steps
                        .checked_sub(entry.key().map_or(0, str::len))
                        .ok_or("staged Object key budget exhausted")?;
                    names.push(entry.key().map(str::to_owned));
                    let value = entry.value();
                    fields.push(self.freeze_staged_value_in(
                        &value.value,
                        &value.ty,
                        source,
                        depth + 1,
                        graph,
                    )?);
                }
                K::Object { names, fields }
            }
            Value::AnonymousRecord(values) => {
                let Term::Record(types) = ty else {
                    return Err("staged record result type mismatch".into());
                };
                if values.len() != types.len() {
                    return Err("staged record result arity mismatch".into());
                }
                let mut fields = Vec::new();
                for ((name, value), (expected_name, ty)) in values.into_iter().zip(types) {
                    self.budget.steps = self
                        .budget
                        .steps
                        .checked_sub(name.len())
                        .ok_or("staged record budget exhausted")?;
                    if name != expected_name {
                        return Err("staged record result label mismatch".into());
                    }
                    fields.push(self.freeze_staged_value_in(
                        value,
                        ty,
                        source,
                        depth + 1,
                        graph,
                    )?);
                }
                K::AnonymousRecord { fields }
            }
            Value::Tuple(values) => {
                let Some(types) = nir::normal_forms::tuple_fields(Some(self.package), ty) else {
                    return Err("staged tuple result type mismatch".into());
                };
                if types.len() != values.len() {
                    return Err("staged tuple result arity mismatch".into());
                }
                K::Tuple(
                    values
                        .into_iter()
                        .zip(types)
                        .map(|(v, t)| self.freeze_staged_value_in(v, t, source, depth + 1, graph))
                        .collect::<Result<_, _>>()?,
                )
            }
            Value::Record {
                declaration,
                arguments,
                fields,
            } => {
                let fields = self.freeze_staged_nominal_fields(
                    *declaration,
                    arguments,
                    fields,
                    None,
                    ty,
                    source,
                    depth,
                    graph,
                )?;
                K::Record {
                    declaration: *declaration,
                    fields,
                }
            }
            Value::Variant {
                declaration,
                arguments,
                index,
                fields,
            } => {
                let variant = u32::try_from(*index)
                    .map_err(|_| "staged enum variant index exceeds representation")?;
                let fields = self.freeze_staged_nominal_fields(
                    *declaration,
                    arguments,
                    fields,
                    Some(variant),
                    ty,
                    source,
                    depth,
                    graph,
                )?;
                K::Variant {
                    declaration: *declaration,
                    index: *index,
                    fields,
                }
            }
            _ => {
                return Err(
                    "staged invocation result cannot yet be frozen as an instance input".into(),
                );
            }
        };
        Ok(n::Expr {
            kind,
            ty: ty.clone(),
            source,
        })
    }

    fn freeze_staged_nominal_fields(
        &mut self,
        declaration: Id,
        arguments: &[Term],
        fields: &[Value],
        variant: Option<u32>,
        ty: &Term,
        source: n::SourceRange,
        depth: usize,
        graph: &mut FrozenGraph,
    ) -> Result<Vec<n::Expr>, String> {
        nir::type_computations::charge_term(ty, &mut self.budget.steps)
            .map_err(|error| error.to_string())?;
        if !matches!(ty, Term::Nominal { declaration: expected, arguments: expected_arguments }
            if *expected == declaration && expected_arguments == arguments)
        {
            return Err("staged nominal result identity mismatch".into());
        }
        let types = nir::normal_forms::query_nominal_value_fields(
            self.package,
            ty,
            variant,
            &mut self.budget.steps,
        )
        .map_err(|error| format!("staged nominal layout: {error}"))?;
        if fields.len() != types.len() {
            return Err("staged nominal field count mismatch".into());
        }
        fields
            .into_iter()
            .zip(types)
            .map(|(value, ty)| self.freeze_staged_value_in(value, &ty, source, depth + 1, graph))
            .collect()
    }
}

// Inline argument frames retain ordinary evaluation order. A named template
// reference itself has no runtime evaluation, storage or environment, so its
// immutable aliases can be substituted before specializing the exposed calls.
// Do not propagate through writes, address-taking or closure capture.
pub(super) fn forward_template_aliases(
    expression: &mut n::Expr,
    next: &mut u32,
    sources: &mut Vec<n::ExpansionSource>,
    fuel: &mut usize,
) -> Result<(), String> {
    use std::collections::{BTreeMap, BTreeSet};
    let mut unavailable = BTreeSet::new();
    let mut declarations = Vec::new();
    iir::visit::expression_pruned(expression, fuel, |expr, fuel| {
        if matches!(
            expr.kind,
            K::Assign { .. }
                | K::AddressOf(_)
                | K::ConstAddress { .. }
                | K::Closure { .. }
                | K::TemplateEqual(..)
        ) {
            unavailable.extend(nir::free_bindings::collect(expr, fuel)?);
            return Ok(false);
        }
        if let K::Let { binding, value } = &expr.kind {
            if matches!(value.ty.callable_signature(), Term::Function { parameters, .. }
                if parameters.iter().any(|p| p.sort != nir::Sort::Runtime))
                && matches!(
                    value.kind,
                    K::Function(_)
                        | K::FunctionInstance { .. }
                        | K::TraitMethod { .. }
                        | K::Local(_)
                        | K::If { .. }
                        | K::Match { .. }
                        | K::Block { .. }
                        | K::CallPreparation { .. }
                )
            {
                let mut remaining = *fuel as u64;
                nir::copy_budget::charge_expression(value, &mut remaining)
                    .map_err(|_| "template alias collection budget exhausted")?;
                *fuel = remaining as usize;
                declarations.push((*binding, value.as_ref().clone()));
            }
        }
        Ok(true)
    })?;
    let mut values = BTreeMap::new();
    let mut selections = BTreeMap::new();
    loop {
        let mut changed = false;
        for (binding, initializer) in &declarations {
            *fuel = fuel
                .checked_sub(1)
                .ok_or("template alias budget exhausted")?;
            if unavailable.contains(binding) || values.contains_key(binding) {
                continue;
            }
            if matches!(
                initializer.kind,
                K::If { .. } | K::Match { .. } | K::Block { .. } | K::CallPreparation { .. }
            ) {
                let mut remaining = *fuel as u64;
                nir::copy_budget::charge_expression(initializer, &mut remaining)
                    .map_err(|_| "template selection alias budget exhausted")?;
                *fuel = remaining as usize;
                let mut candidate = initializer.clone();
                iir::visit::expression_mut_pruned(&mut candidate, fuel, |expr, fuel| {
                    if matches!(expr.kind, K::Closure { .. }) {
                        return Ok(false);
                    }
                    if let K::Local(binding) = expr.kind {
                        if let Some(value) = values.get(&binding) {
                            let mut remaining = *fuel as u64;
                            nir::copy_budget::charge_expression(value, &mut remaining)
                                .map_err(|_| "template selection alias copy budget exhausted")?;
                            *fuel = remaining as usize;
                            let source = expr.source;
                            *expr = value.clone();
                            expr.source = source;
                        }
                    }
                    Ok(true)
                })?;
                if let Some((selection, dispatch)) =
                    super::conditional_calls::freeze_template_selection(
                        &candidate, next, sources, fuel,
                    )?
                {
                    selections.insert(*binding, selection);
                    values.insert(*binding, dispatch);
                    changed = true;
                }
                continue;
            }
            let value = if let K::Local(source) = initializer.kind {
                let Some(value) = values.get(&source) else {
                    continue;
                };
                value
            } else {
                initializer
            };
            let mut remaining = *fuel as u64;
            nir::copy_budget::charge_expression(value, &mut remaining)
                .map_err(|_| "template alias copy budget exhausted")?;
            *fuel = remaining as usize;
            values.insert(*binding, value.clone());
            changed = true;
        }
        if !changed {
            break;
        }
    }
    if values.is_empty() {
        return Ok(());
    }
    iir::visit::expression_mut_pruned(expression, fuel, |expr, fuel| {
        if matches!(expr.kind, K::Closure { .. }) {
            return Ok(false);
        }
        if let K::Local(binding) = expr.kind {
            if let Some(value) = values.get(&binding) {
                let mut remaining = *fuel as u64;
                nir::copy_budget::charge_expression(value, &mut remaining)
                    .map_err(|_| "template alias copy budget exhausted")?;
                *fuel = remaining as usize;
                let source = expr.source;
                *expr = value.clone();
                expr.source = source;
            }
        } else if let K::Let { binding, .. } = expr.kind {
            if values.contains_key(&binding) {
                if let Some(selection) = selections.remove(&binding) {
                    *expr = selection;
                } else {
                    expr.kind = K::Unit;
                }
            }
        }
        Ok(true)
    })
}

#[cfg(test)]
mod source_tests;

/// Forward immutable Symbol bindings into field-access operands after staged
/// calls and quotes expand so downstream verifiers and LLVM lowering see the
/// resolved Symbol constant directly.
pub(super) fn forward_symbol_aliases(
    expression: &mut n::Expr,
    fuel: &mut usize,
) -> Result<(), String> {
    use std::collections::{BTreeMap, BTreeSet};
    let mut unavailable = BTreeSet::new();
    let mut declarations = Vec::new();
    iir::visit::expression_pruned(expression, fuel, |expr, fuel| {
        if matches!(
            expr.kind,
            K::Assign { .. } | K::AddressOf(_) | K::ConstAddress { .. } | K::Closure { .. }
        ) {
            unavailable.extend(nir::free_bindings::collect(expr, fuel)?);
            return Ok(false);
        }
        if let K::Let { binding, value } = &expr.kind
            && value.ty == Term::Primitive(nir::Primitive::Symbol)
        {
            declarations.push((*binding, value.as_ref().clone()));
        }
        Ok(true)
    })?;
    let mut values: BTreeMap<n::LocalId, n::Expr> = BTreeMap::new();
    loop {
        let mut changed = false;
        for (binding, initializer) in &declarations {
            *fuel = fuel.checked_sub(1).ok_or("symbol alias budget exhausted")?;
            if unavailable.contains(binding) || values.contains_key(binding) {
                continue;
            }
            let mut inner = initializer;
            while let K::Block {
                statements,
                result: Some(res),
            }
            | K::CallPreparation {
                statements,
                result: Some(res),
            } = &inner.kind
                && statements.is_empty()
            {
                inner = res;
            }
            let resolved = match &inner.kind {
                K::Literal(n::Literal::Symbol(_))
                | K::ComptimeValue(Term::Symbol(_))
                | K::TypeValue(Term::Symbol(_)) => Some(inner.clone()),
                K::Local(source) => values.get(source).cloned(),
                _ => None,
            };
            if let Some(value) = resolved {
                values.insert(*binding, value);
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    if values.is_empty() {
        return Ok(());
    }
    iir::visit::expression_mut_pruned(expression, fuel, |expr, _fuel| {
        if matches!(expr.kind, K::Closure { .. }) {
            return Ok(false);
        }
        let field_slot = match &mut expr.kind {
            K::FieldPtr { field, .. }
            | K::FieldValue { field, .. }
            | K::TypeHasField { field, .. }
            | K::TypeFieldType { field, .. }
            | K::StructFieldType { field, .. }
            | K::ComptimeFieldEntry { field, .. } => Some(field.as_mut()),
            _ => None,
        };
        if let Some(slot) = field_slot {
            let mut cursor: &n::Expr = slot;
            while let K::Block {
                statements,
                result: Some(res),
            }
            | K::CallPreparation {
                statements,
                result: Some(res),
            } = &cursor.kind
                && statements.is_empty()
            {
                cursor = res;
            }
            if let K::Local(id) = cursor.kind
                && let Some(resolved) = values.get(&id)
            {
                let source = slot.source;
                *slot = resolved.clone();
                slot.source = source;
            }
        }
        Ok(true)
    })
}
