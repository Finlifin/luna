//! End-to-end demand-driven FCU elaboration & verification pipeline entry points
//! (`02-fcu-and-concurrency.md` §4–5 & `04-downstream-no-package.md` §2).
//!
//! Guarantees:
//! - `elaborate_and_check_fcu(fcu, roots, check_mode, jobs)` executes the **exact same**
//!   single-flight `PerThread::drive_unit` path for `jobs = 1` and `jobs = N`!
//! - Supports upstream `.flimg` packages + checking only dirty/primary leaf units with
//!   `DepGraph` Early Cutoff.
//! - In `check_mode = true`, drops opaque `BodyIr`s immediately after `FnVerify` so peak RSS
//!   remains O(`jobs`).

use fcu::{
    AnalUnit, DeclId, DeclKind, Diagnostic, EarlyCutoffOutcome, Fcu, FileHirBacking,
    FnVerificationSummary, PackageId, ThreadId, ThreadStats, VerifyKey, WeightedUnit,
};

use crate::executor::FcuElabExecutor;

// Debug builds keep substantially larger frames across nested expression,
// trait and verification queries. Reserve the same stack for the serial
// worker and its parallel peers. Only touched pages contribute to RSS.
const ELAB_STACK_BYTES: usize = if cfg!(debug_assertions) { 64 } else { 16 } * 1024 * 1024;

/// Deterministic summary report returned by [`elaborate_and_check_fcu`].
#[derive(Clone, Debug)]
pub struct ElabReport {
    /// All active diagnostics sorted deterministically (bit-identical across thread counts).
    pub diagnostics: Vec<Diagnostic>,
    /// Canonical S-expression dump of sorted diagnostics.
    pub diagnostics_sexpr: String,
    /// Per-thread telemetry counters (units executed, fast hits, steals, parks).
    pub thread_stats: Vec<ThreadStats>,
    /// Number of root `AnalUnit`s scheduled.
    pub roots_scheduled: usize,
    /// Number of published `FnVerificationSummary` certificates in `Fcu::summaries`.
    pub summaries_published: usize,
    /// Number of `OpenInstance` specializations interned in `Fcu::open_instances`.
    pub open_instances_count: u32,
    /// Number of `BodyIr`s still live in `Fcu::body_store` (low/0 for opaque fns in `check_mode`).
    pub live_bodies: usize,
    /// Number of opaque `BodyIr`s dropped via streaming release in `check_mode`.
    pub dropped_bodies: usize,
    /// Peak/current in-flight `BodyIr` bytes tracked by `BodyIrBudget`.
    pub in_flight_body_bytes: usize,
}

impl ElabReport {
    #[inline]
    pub fn has_errors(&self) -> bool {
        self.diagnostics
            .iter()
            .any(|d| d.severity == fcu::Severity::Error)
    }

    #[inline]
    pub fn error_count(&self) -> usize {
        self.diagnostics
            .iter()
            .filter(|d| d.severity == fcu::Severity::Error)
            .count()
    }
}

/// Primary end-to-end FCU elaboration & verification entry point.
///
/// Drives all `roots` (and their transitive on-demand dependencies via single-flight
/// `PerThread::drive_unit`) across `jobs.clamp(1, fcu.num_threads())` worker threads using
/// the **exact same code path** for `jobs = 1` and `jobs = N`!
///
/// When `check_mode = true`, opaque runtime `BodyIr`s are streaming-dropped immediately after
/// `FnVerify` publishes their 96B Pod [`FnVerificationSummary`].
pub fn elaborate_and_check_fcu(
    fcu: &Fcu,
    roots: &[AnalUnit],
    check_mode: bool,
    jobs: usize,
) -> ElabReport {
    let exec = FcuElabExecutor::new(check_mode);
    elaborate_and_check_fcu_with_executor(fcu, &exec, roots, jobs)
}

/// The roots of a phase are closed before dispatch. Claim them in LPT order
/// one at a time, so no worker hoards a batch of the heaviest bodies. Nested
/// queries still use drive_unit and the FCU's single-flight wait graph.
struct ClosedWave {
    roots: Vec<WeightedUnit>,
    next: std::sync::atomic::AtomicUsize,
}

impl ClosedWave {
    fn new(mut roots: Vec<WeightedUnit>) -> Self {
        roots.sort_unstable_by_key(|w| (std::cmp::Reverse(w.weight), w.unit));
        Self {
            roots,
            next: 0.into(),
        }
    }

    fn claim(&self) -> Option<AnalUnit> {
        // The channel publishes the immutable array. Only uniqueness of
        // indices depends on this counter.
        let i = self.next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.roots.get(i).map(|w| w.unit)
    }

    fn drain(&self, pt: &mut fcu::PerThread<'_>, exec: &impl fcu::UnitExecutor) {
        let mut deferred = Vec::new();
        while let Some(unit) = self.claim() {
            if pt.try_drive_root(unit, exec).is_none() {
                deferred.push(unit);
            }
        }
        // A closed wave never gains roots. Once all are claimed, wait
        // normally for each outstanding owner without polling or requeueing.
        for unit in deferred {
            let _ = pt.drive_unit(unit, exec);
        }
    }
}

struct AnalysisLane {
    start: std::sync::mpsc::Sender<std::sync::Arc<ClosedWave>>,
    finished: std::sync::mpsc::Receiver<ThreadStats>,
}

/// A package owns its worker stacks. Only active lanes acquire their FCU
/// scratch, and all release it before the coordinator can use MAIN again.
struct AnalysisTeam<'s, 'env: 's> {
    scope: &'s std::thread::Scope<'s, 'env>,
    fcu: &'env Fcu,
    exec: &'env FcuElabExecutor,
    jobs: usize,
    lanes: Vec<AnalysisLane>,
    stats: Vec<ThreadStats>,
}

impl AnalysisTeam<'_, '_> {
    fn drive(&mut self, roots: Vec<WeightedUnit>) {
        let width = self.jobs.min(roots.len());
        if width == 0 {
            return;
        }
        while self.lanes.len() < width {
            let raw = self.lanes.len();
            let tid = ThreadId(raw as u16);
            let (start, commands) = std::sync::mpsc::channel::<std::sync::Arc<ClosedWave>>();
            let (complete, finished) = std::sync::mpsc::channel();
            let (fcu, exec) = (self.fcu, self.exec);
            std::thread::Builder::new()
                .name(format!("fcu-elab-{raw}"))
                .stack_size(ELAB_STACK_BYTES)
                .spawn_scoped(self.scope, move || {
                    while let Ok(wave) = commands.recv() {
                        let stats = {
                            let mut pt = fcu.per_thread(tid);
                            // A callee waiting on another lane must never steal
                            // its own caller and report a spurious query cycle.
                            pt.steal_depth = u16::MAX;
                            wave.drain(&mut pt, exec);
                            pt.stats
                        };
                        drop(wave);
                        if complete.send(stats).is_err() {
                            break;
                        }
                    }
                })
                .expect("spawn FCU elab worker");
            self.lanes.push(AnalysisLane { start, finished });
        }
        let wave = std::sync::Arc::new(ClosedWave::new(roots));
        for lane in &self.lanes[..width] {
            lane.start.send(wave.clone()).expect("FCU worker stopped");
        }
        for (acc, lane) in self.stats.iter_mut().zip(&self.lanes[..width]) {
            let s = lane.finished.recv().expect("FCU worker panicked");
            acc.units_executed += s.units_executed;
            acc.units_hit_fast += s.units_hit_fast;
            acc.steals += s.steals;
            acc.parks += s.parks;
        }
    }
}

/// Variant accepting a pre-configured [`FcuElabExecutor`] (e.g., with registered `NormalFormRole`s
/// or preserved across incremental re-check rounds).
pub fn elaborate_and_check_fcu_with_executor(
    fcu: &Fcu,
    exec: &FcuElabExecutor,
    roots: &[AnalUnit],
    jobs: usize,
) -> ElabReport {
    exec.sync_builtin_nf_roles(fcu);
    // Partition into five dependency-ordered parallel waves so EVERY type signature,
    // nominal header, trait/impl header, fn signature, layout, and associated recipe is
    // published and immutable BEFORE `body_wave` (`FnBody` / `FnVerify`) starts —
    // guaranteeing 100% 1T-vs-NT determinism and zero cooperative-stealing false cycles!
    let mut wave_where_templates: Vec<WeightedUnit> = Vec::new();
    let mut wave_type_headers: Vec<WeightedUnit> = Vec::new();
    let mut wave_nominal_and_fn_sigs: Vec<WeightedUnit> = Vec::new();
    let mut wave_layouts: Vec<WeightedUnit> = Vec::new();
    let mut body_wave: Vec<WeightedUnit> = Vec::new();
    for &unit in roots {
        let wu = WeightedUnit::new(unit, estimate_unit_weight(fcu, unit));
        match unit.kind {
            fcu::AnalUnitKind::DeclAttributes
            | fcu::AnalUnitKind::PackageAttributes
            | fcu::AnalUnitKind::ModuleExports
            | fcu::AnalUnitKind::AliasDef
            | fcu::AnalUnitKind::TraitHeader
            | fcu::AnalUnitKind::ImplHeader
            | fcu::AnalUnitKind::ImplBucket => wave_type_headers.push(wu),
            fcu::AnalUnitKind::DeclSig => {
                let kind = fcu.decls.meta(DeclId(unit.id)).map(|m| m.kind);
                if kind == Some(DeclKind::WhereTemplate) {
                    wave_where_templates.push(wu);
                } else if matches!(
                    kind,
                    Some(DeclKind::Function | DeclKind::Method | DeclKind::OpenFn | DeclKind::Test)
                ) {
                    wave_nominal_and_fn_sigs.push(wu);
                } else {
                    wave_type_headers.push(wu);
                }
            }
            fcu::AnalUnitKind::NominalHeader => wave_nominal_and_fn_sigs.push(wu),
            fcu::AnalUnitKind::NominalLayout | fcu::AnalUnitKind::TraitAssoc => {
                wave_layouts.push(wu)
            }
            _ => body_wave.push(wu),
        }
    }

    let effective_jobs = jobs.clamp(1, fcu.num_threads());
    let (thread_stats, roots_scheduled) = std::thread::scope(|scope| {
        let mut team = AnalysisTeam {
            scope,
            fcu,
            exec,
            jobs: effective_jobs,
            lanes: Vec::new(),
            stats: if roots.is_empty() {
                Vec::new()
            } else {
                vec![ThreadStats::default(); effective_jobs]
            },
        };
        team.drive(wave_where_templates);
        team.drive(wave_type_headers);
        team.drive(wave_nominal_and_fn_sigs);
        team.drive(wave_layouts);
        let mut generated = Vec::new();
        verify_trait_impls_and_coherence(fcu, exec, roots, &mut generated);
        // SCC discovery walks other declarations' bodies. Starting that walk
        // while the same lanes still have bodies to produce can strand every
        // verifier behind one elaborator. Builds retain the requested bodies
        // for codegen, so schedule these dependencies before their consumers.
        // Checks must continue to release opaque bodies as they are verified.
        if effective_jobs > 1 && !exec.check_mode {
            let bodies = body_wave
                .iter()
                .filter_map(|root| {
                    let VerifyKey::Decl(decl) = VerifyKey::from_anal_unit(root.unit)? else {
                        return None;
                    };
                    if fcu.decls.verify_summaries.get(decl.0).is_some()
                        || fcu.decls.bodies.get(decl.0) != fcu::BodyIrHandle::NONE
                    {
                        return None;
                    }
                    Some(WeightedUnit::new(AnalUnit::fn_body(decl), root.weight))
                })
                .collect();
            team.drive(bodies);
        }
        team.drive(body_wave);
        elaborate_called_derive_specializations(fcu, exec, generated);

        // A factory can publish a method after package roots have been collected, and calls to
        // open / comptime-parameterized runtime functions can specialize `OpenInstance` bodies
        // whose deferred parameter types (e.g. `x: defer Pick(b)` resolving to a `Linear` type)
        // must be verified with full affine/linear and purity checks.
        let mut roots_scheduled = roots.len();
        let mut scheduled = rustc_hash::FxHashSet::default();
        let mut scheduled_instances = rustc_hash::FxHashSet::default();
        while !roots.is_empty() {
            let mut methods: Vec<_> = fcu
                .decls
                .synth_methods
                .read()
                .keys()
                .copied()
                .filter(|d| scheduled.insert(*d) && fcu.decls.verify_summaries.get(d.0).is_none())
                .collect();
            let mut instances: Vec<fcu::OpenInstanceId> = Vec::new();
            let inst_count = fcu.open_instances.len();
            for raw in 0..inst_count {
                let inst_id = fcu::OpenInstanceId(raw);
                if scheduled_instances.contains(&inst_id) {
                    continue;
                }
                let Some(key) = fcu.open_instances.key(inst_id) else {
                    continue;
                };
                if !key.has_staged_ordinary_input(&fcu.pool) {
                    continue;
                }
                let is_local_pkg = fcu
                    .decls
                    .meta(key.owner)
                    .is_some_and(|m| fcu.packages.mounted_flimg(m.pkg).is_none());
                if !is_local_pkg {
                    continue;
                }
                if exec
                    .open_instance_body(inst_id)
                    .is_some_and(|h| h.is_live())
                {
                    scheduled_instances.insert(inst_id);
                    instances.push(inst_id);
                }
            }
            if methods.is_empty() && instances.is_empty() {
                break;
            }
            methods.sort_unstable_by_key(|d| d.0);
            roots_scheduled += methods.len() + instances.len();
            let mut wave: Vec<WeightedUnit> = Vec::with_capacity(methods.len() + instances.len());
            for decl in methods {
                let unit = AnalUnit::fn_verify(VerifyKey::Decl(decl));
                wave.push(WeightedUnit::new(unit, estimate_unit_weight(fcu, unit)));
            }
            for inst_id in instances {
                let unit = AnalUnit::fn_verify(VerifyKey::Instance(inst_id));
                let weight = exec
                    .open_instance_body(inst_id)
                    .and_then(|h| fcu.body_store.get(h))
                    .map(|b| (b.node_count() as u32).max(1))
                    .unwrap_or_else(|| estimate_unit_weight(fcu, unit));
                wave.push(WeightedUnit::new(unit, weight));
            }
            team.drive(wave);
        }

        (team.stats, roots_scheduled)
    });

    let diagnostics = fcu.diags.sorted_diagnostics();
    let diagnostics_sexpr = fcu.diags.render_sorted_sexpr();

    ElabReport {
        diagnostics,
        diagnostics_sexpr,
        thread_stats,
        roots_scheduled,
        summaries_published: fcu.summaries.len() as usize,
        open_instances_count: fcu.open_instances.len(),
        live_bodies: fcu.body_store.live_count(),
        dropped_bodies: fcu.body_store.dropped_count(),
        in_flight_body_bytes: fcu.body_store.in_flight_bytes(),
    }
}

/// Collect the canonical leaf verification/elaboration roots for a specific package
/// (skipping closed upstream `.flimg` packages unless explicitly requested!).
pub fn collect_package_check_roots(fcu: &Fcu, target_pkg: PackageId) -> Vec<AnalUnit> {
    let mut roots = Vec::new();
    let count = fcu.decls.decl_count();
    for raw in 0..count {
        let decl = DeclId(raw);
        let Some(meta) = fcu.decls.meta(decl) else {
            continue;
        };
        if meta.pkg != target_pkg {
            continue;
        }
        if fcu.decls.attribute_targets.get(decl.0).is_some()
            && fcu.decls.attributes.get(decl.0).is_none()
        {
            roots.push(AnalUnit::decl_attributes(decl));
        }
        match meta.kind {
            DeclKind::Function | DeclKind::Method | DeclKind::Test => {
                roots.push(AnalUnit::decl_sig(decl));
                roots.push(AnalUnit::fn_verify(VerifyKey::Decl(decl)));
            }
            DeclKind::OpenFn => {
                roots.push(AnalUnit::decl_sig(decl));
            }
            DeclKind::Const => {
                roots.push(AnalUnit::decl_sig(decl));
                roots.push(AnalUnit::const_val(decl));
            }
            DeclKind::Static => {
                roots.push(AnalUnit::decl_sig(decl));
                roots.push(AnalUnit::static_decl(decl));
            }
            DeclKind::Struct | DeclKind::Union | DeclKind::Enum | DeclKind::Newtype => {
                roots.push(AnalUnit::decl_sig(decl));
                roots.push(AnalUnit::nominal_header(decl));
                roots.push(AnalUnit::nominal_layout(decl));
            }
            DeclKind::TypeAlias => {
                roots.push(AnalUnit::alias_def(decl));
            }
            DeclKind::Trait => {
                roots.push(AnalUnit::trait_header(decl));
            }
            DeclKind::Impl => {
                roots.push(AnalUnit::impl_header(decl));
            }
            DeclKind::Effect | DeclKind::EffectOp => {
                roots.push(AnalUnit::decl_sig(decl));
            }
            DeclKind::AssocType | DeclKind::AssocConst => {
                roots.push(AnalUnit::trait_assoc(decl));
            }
            DeclKind::ComptimeBlock => {
                roots.push(AnalUnit::comptime_block(decl));
            }
            DeclKind::CodeGenerator => {
                roots.push(AnalUnit::decl_sig(decl));
            }
            DeclKind::WhereTemplate => {
                roots.push(AnalUnit::decl_sig(decl));
            }
            _ => {}
        }
    }
    roots
}

/// Perform incremental re-analysis of ONLY `Outdated` / `PotentiallyOutdated` units discovered
/// by `Fcu::deps.find_outdated_to_analyze(&fcu.units)` with full `DepGraph` Early Cutoff!
///
/// When a re-analyzed producer's fingerprint (`DeclSig` / `ConstVal` / `FnSummary`) is unchanged,
/// `DepGraph::finish_reanalysis` returns [`EarlyCutoffOutcome::Unchanged`] and
/// skips re-checking downstream callers completely!
pub fn recheck_dirty_with_early_cutoff(fcu: &Fcu, exec: &FcuElabExecutor) -> (usize, usize) {
    let mut reanalyzed = 0usize;
    let mut cutoffs = 0usize;

    loop {
        let dirty = fcu.deps.find_outdated_to_analyze(&fcu.units);
        if dirty.is_empty() {
            break;
        }
        let mut pt = fcu.per_thread(ThreadId::MAIN);
        for slot_idx in dirty {
            let unit = fcu.units.unit_of(slot_idx);
            if unit.is_none() {
                continue;
            }
            // Reset single-flight slot & clear stale diagnostics for this dirty unit.
            fcu.units.reset_slot_quiescent(slot_idx);
            fcu.diags.clear_unit(unit);

            // Capture old produced fingerprint (if any).
            let produced = fcu::Dependee::produced_by_unit(unit);
            let old_fp = produced.and_then(|dep| fcu.deps.fingerprint(dep));

            let _ = pt.drive_unit(unit, exec);
            reanalyzed += 1;

            if let Some(dep) = produced {
                let new_fp = fcu.deps.fingerprint(dep).unwrap_or(0);
                let outcome = fcu
                    .deps
                    .finish_reanalysis(slot_idx, dep, new_fp, &fcu.units);
                if outcome == EarlyCutoffOutcome::Unchanged && old_fp == Some(new_fp) {
                    cutoffs += 1;
                }
            } else {
                fcu.deps.finish_leaf_reanalysis(slot_idx);
            }
        }
    }

    (reanalyzed, cutoffs)
}

/// Retrieve all published [`FnVerificationSummary`] certificates sorted deterministically by `DeclId`.
pub fn collect_published_summaries(fcu: &Fcu) -> Vec<(DeclId, FnVerificationSummary)> {
    let mut out = Vec::new();
    let count = fcu.decls.decl_count();
    for raw in 0..count {
        let decl = DeclId(raw);
        if let Some(&sid) = fcu.decls.verify_summaries.get(raw) {
            if let Some(&summary) = fcu.summaries.get(sid) {
                out.push((decl, summary));
            }
        }
    }
    out
}

fn estimate_decl_hir_weight(fcu: &Fcu, decl: DeclId) -> u32 {
    let Some(meta) = fcu.decls.meta(decl) else {
        return 1;
    };
    let Some(file) = fcu.hir.file(meta.file) else {
        return 1;
    };
    match &file.backing {
        FileHirBacking::InMemory { items, .. } => items
            .get(meta.hir_item as usize)
            .map_or(1, |it| it.body_weight.max(1)),
        FileHirBacking::MappedFlimg { .. } => 1,
    }
}

fn estimate_unit_weight(fcu: &Fcu, unit: AnalUnit) -> u32 {
    let decl = match unit.kind {
        fcu::AnalUnitKind::FnBody
        | fcu::AnalUnitKind::ConstVal
        | fcu::AnalUnitKind::StaticDecl
        | fcu::AnalUnitKind::ComptimeBlock => DeclId(unit.id),
        fcu::AnalUnitKind::OpenInstance => {
            let Some(key) = fcu.open_instances.key(fcu::OpenInstanceId(unit.id)) else {
                return 1;
            };
            key.owner
        }
        fcu::AnalUnitKind::FnVerify => match VerifyKey::from_anal_unit(unit) {
            Some(VerifyKey::Decl(decl)) => decl,
            Some(VerifyKey::Instance(inst_id)) => {
                let Some(key) = fcu.open_instances.key(inst_id) else {
                    return 1;
                };
                key.owner
            }
            Some(VerifyKey::DropGlue(_)) | None => return 1,
        },
        _ => return 1,
    };
    estimate_decl_hir_weight(fcu, decl)
}

/// Elaborate concrete `CodeGenerator` (`derive fn`) method specializations actually
/// referenced by elaborated user bodies during `check`, so body-level errors in called
/// derives (e.g. `E2211` misaligned packed-field pointers in `derive Eq/Clone/Debug`,
/// `#0219`) are reported at `luna check` time rather than slipping through to codegen.
fn elaborate_called_derive_specializations(
    fcu: &Fcu,
    exec: &FcuElabExecutor,
    generated: Vec<(DeclId, Vec<fcu::TermId>)>,
) {
    let mut seen: rustc_hash::FxHashSet<(DeclId, Vec<fcu::TermId>)> =
        rustc_hash::FxHashSet::default();
    let mut pt = fcu.per_thread(ThreadId::MAIN);
    // A concrete derive with no callers can still owe dispatch checks.
    // Use the actual residual in the template, not the method name or
    // an assumption that every generated implementation deferred lookup.
    for (decl, args) in generated {
        let mut handle = fcu.decls.bodies.get(decl.0);
        if handle != fcu::BodyIrHandle::DROPPED && !handle.is_live() {
            let Ok(h) = pt.ensure_fn_body(decl, exec) else {
                continue;
            };
            handle = h;
        }
        if handle.is_live()
            && fcu
                .body_store
                .get(handle)
                .is_some_and(|body| body.ops.contains(&body_ir::RawOp::PENDING_MEMBER_CALL))
        {
            exec.record_called_derive(decl, args);
        }
    }
    loop {
        let pending = exec.take_pending_called_derives();
        if pending.is_empty() {
            break;
        }
        let mut any = false;
        for (decl, args) in pending {
            if seen.insert((decl, args.clone())) {
                any = true;
                if let Ok(Some(body)) =
                    exec.elaborate_specialized_fn_body(&mut pt, decl, &args, false)
                {
                    // A generated implementation owes the same verification
                    // as a handwritten one, including at check time.
                    exec.verify_specialized_body(&mut pt, decl, &body);
                }
            }
        }
        if !any {
            break;
        }
    }
}

/// Eagerly verify trait impl coherence (overlap), supertrait requirements, method signature
/// conformance, and associated value types for all `ImplHeader` roots after header/sig waves.
fn verify_trait_impls_and_coherence(
    fcu: &Fcu,
    exec: &FcuElabExecutor,
    roots: &[AnalUnit],
    generated: &mut Vec<(DeclId, Vec<fcu::TermId>)>,
) {
    use fcu::{FileId, Severity, SourceSpan, TermId, TypeRef};
    use fcu_ptc::{FcuPtcWorld, LocalPtcStack};
    use fcu_tyres::{
        Budget as TyBudget, CapabilityEnv, ClauseItem, CoherenceConflict, FcuPtcAdapter,
        ImplQueryContext, LocalImplOverlay, MountedNamedImpls, QueryPhase, TraitGoal,
        check_bucket_coherence, decode_clauses, decode_decl_slice, decode_param_decls,
    };
    use semantic_pool::{TermData, TermKey};
    use std::collections::{HashMap, HashSet};

    let mut pt = fcu.per_thread(ThreadId::MAIN);
    let mut checked_buckets: HashSet<(DeclId, fcu::TypeHeadKey)> = HashSet::new();
    let mut inherent = crate::impl_scope::InherentSlots::default();
    let empty_overlay = LocalImplOverlay::new();
    let empty_named = MountedNamedImpls::new();

    for &unit in roots {
        if unit.kind != fcu::AnalUnitKind::ImplHeader {
            continue;
        }
        let impl_decl = DeclId(unit.id);
        let Some(impl_hdr) = fcu.decls.impls.get(impl_decl.0).copied() else {
            continue;
        };
        let trait_decl = impl_hdr.trait_decl;
        let impl_meta = fcu.decls.meta(impl_decl).copied();
        let impl_file = impl_meta.map_or(FileId(0), |m| m.file);
        let impl_span = exec
            .load_decl_hir(fcu, impl_decl)
            .map_or(SourceSpan::DUMMY, |(_, it)| it.span);

        // Local impls join their visible world at the declaration statement.
        // Retain signature checking below, without adding them to static buckets.
        let is_local = impl_meta.is_some_and(|m| m.flags.contains(fcu::DeclFlags::IS_LOCAL_IMPL));
        if trait_decl == crate::impl_scope::INHERENT {
            if !is_local && let Err(message) = inherent.insert(fcu, &impl_hdr) {
                fcu.diags.emit(
                    unit,
                    impl_file,
                    impl_span,
                    Severity::Error,
                    Some(2601),
                    message,
                );
            }
            continue;
        }

        // 1. Eager bucket coherence check (duplicate / overlapping anonymous trait impls, even uncalled).
        if !is_local && impl_hdr.named_impl.is_none() {
            let head = fcu.canonicalize_type_head(fcu_tyres::type_head_key_of_term(
                &fcu.pool,
                impl_hdr.subject,
            ));
            if checked_buckets.insert((trait_decl, head)) {
                let mut impls = fcu.impl_index.lookup_bucket(trait_decl, head);
                impls.extend(fcu.impl_index.lookup_negative_bucket(trait_decl, head));
                impls.extend(fcu.impl_index.lookup_blankets(trait_decl));
                impls.extend(fcu.impl_index.lookup_negative_blankets(trait_decl));
                impls.sort_unstable_by_key(|d| d.0);
                impls.dedup();
                if impls.len() > 1 {
                    let ptc_stack = LocalPtcStack::new();
                    let mut world = FcuPtcWorld::new(fcu);
                    let mut adapter = FcuPtcAdapter::new(&ptc_stack, &mut world, pt.tid);
                    let mut budget = TyBudget::default();
                    let report =
                        check_bucket_coherence(fcu, pt.tid, &impls, &mut adapter, &mut budget);
                    if let Some(conflict) = report.conflicts.first() {
                        let target_decl = match conflict {
                            CoherenceConflict::Overlap { impl_a, .. } => Some(*impl_a),
                            CoherenceConflict::Ownership { impl_decl: d, .. } => Some(*d),
                            CoherenceConflict::BudgetExhausted => None,
                        };
                        let cfile = target_decl
                            .and_then(|d| fcu.decls.meta(d))
                            .map_or(impl_file, |m| m.file);
                        let cspan = target_decl
                            .and_then(|d| exec.load_decl_hir(fcu, d))
                            .map_or(impl_span, |(_, it)| it.span);
                        fcu.diags.emit(
                            unit,
                            cfile,
                            cspan,
                            Severity::Error,
                            Some(2601),
                            format!("{conflict}"),
                        );
                    }
                }
            }
        }

        // Explicit negative trait impls (`impl not C for T`) undergo ownership & coherence
        // checks above, and have no supertrait/member/derivation obligations below.
        if fcu.decls.is_negative_impl(impl_decl) {
            continue;
        }

        let Some(trait_hdr) = fcu.decls.traits.get(trait_decl.0).copied() else {
            continue;
        };
        let trait_name = fcu
            .decls
            .meta(trait_decl)
            .map(|m| fcu.pool.sym_str(m.name).to_string())
            .unwrap_or_else(|| format!("trait#{}", trait_decl.0));

        // Check the impl universally. Its parameters are rigid, not candidate
        // inference variables, and only its own premises are available.
        let subject = impl_hdr.subject;
        let impl_params = decode_param_decls(&fcu.pool, impl_hdr.type_params);
        let mut impl_rigids: smallvec::SmallVec<[TermId; 4]> =
            smallvec::SmallVec::with_capacity(impl_params.len());
        for (idx, pd) in impl_params.iter().enumerate() {
            let r = fcu.pool.intern_term(
                pt.tid,
                &TermKey::Rigid {
                    decl: DeclId(0x7F00_0000 | (idx as u32)),
                    sort: pd.sort,
                },
            );
            impl_rigids.push(r);
        }
        let inst_subject = if impl_rigids.is_empty() {
            subject
        } else {
            semantic_pool::subst_term(&fcu.pool, pt.tid, subject, 0, &impl_rigids)
        };
        let phase = match impl_hdr.phase {
            fcu::ImplPhase::Comptime => QueryPhase::Comptime,
            fcu::ImplPhase::Runtime | fcu::ImplPhase::Both => QueryPhase::Runtime,
        };
        let mut qctx = ImplQueryContext::new(&empty_overlay, &empty_named);
        if let Some(m) = impl_meta {
            qctx = qctx.with_caller_pkg(m.pkg);
        }
        let mut lex_caps = CapabilityEnv::new();
        let impl_clauses = fcu_tyres::decode_impl_clauses(&fcu.pool, impl_hdr.clauses);
        let instantiate = |t| semantic_pool::subst_term(&fcu.pool, pt.tid, t, 0, &impl_rigids);
        let mut ptc_stack = LocalPtcStack::new();
        for clause in &impl_clauses.requirements {
            let ty = |t| TypeRef::from_closed(instantiate(t));
            match clause {
                ClauseItem::TraitBound {
                    subject,
                    trait_id,
                    trait_args,
                } => {
                    lex_caps.push(TraitGoal::new(
                        ty(*subject),
                        *trait_id,
                        trait_args.iter().copied().map(instantiate).collect(),
                        phase,
                    ));
                }
                ClauseItem::TypeEq { left, right } => {
                    ptc_stack.assume_type_eq(ty(*left), ty(*right))
                }
                ClauseItem::TypeNeq { left, right } => {
                    ptc_stack.assume_type_neq(ty(*left), ty(*right))
                }
                ClauseItem::Subtype { sub, sup } => ptc_stack.assume_subtype(ty(*sub), ty(*sup)),
                ClauseItem::NotTraitBound {
                    subject,
                    trait_id,
                    trait_args,
                } => {
                    let s = instantiate(*subject);
                    let raw_targs: smallvec::SmallVec<[u32; 4]> = trait_args
                        .iter()
                        .copied()
                        .map(|a| instantiate(a).0)
                        .collect();
                    let args_slice = if raw_targs.is_empty() {
                        fcu::ExtraSlice::EMPTY
                    } else {
                        fcu.pool.alloc_extra(pt.tid, &raw_targs)
                    };
                    ptc_stack.assume(fcu_ptc::Formula::Not(Box::new(
                        fcu_ptc::Formula::has_trait(s, *trait_id, args_slice),
                    )));
                }
                ClauseItem::ComptimePred { expr, expected } => {
                    let e = instantiate(*expr);
                    let rhs = if *expected {
                        TermId::VAL_TRUE
                    } else {
                        TermId::VAL_FALSE
                    };
                    ptc_stack.assume(fcu_ptc::Formula::term_eq(e, rhs));
                }
                ClauseItem::TypePred {
                    pred,
                    subject,
                    expected,
                } => {
                    let s = instantiate(*subject);
                    let pname = fcu.pool.sym_str(*pred);
                    if let Some(kind) = crate::ptc_bridge::predicate_name_to_type_kind(pname) {
                        let base = fcu_ptc::Formula::has_kind(s, kind);
                        ptc_stack.assume(if *expected {
                            base
                        } else {
                            fcu_ptc::Formula::Not(Box::new(base))
                        });
                    } else if pname == "is_not_sized" {
                        let base = fcu_ptc::Formula::not_sized(s);
                        ptc_stack.assume(if *expected {
                            base
                        } else {
                            fcu_ptc::Formula::Not(Box::new(base))
                        });
                    }
                }
                _ => {}
            }
        }
        if !trait_hdr.super_capabilities.is_empty() {
            let implemented = TraitGoal::new(
                TypeRef::from_closed(inst_subject),
                trait_decl,
                impl_clauses
                    .trait_args
                    .iter()
                    .copied()
                    .map(instantiate)
                    .collect(),
                phase,
            );
            for goal in implemented.direct_requirements(&pt, &trait_hdr) {
                let mut world = FcuPtcWorld::new(fcu);
                let mut adapter = FcuPtcAdapter::new(&ptc_stack, &mut world, pt.tid);
                let outcome = implemented.discharge_requirement(
                    &mut pt,
                    Some(exec),
                    &qctx,
                    &lex_caps,
                    &goal,
                    &mut adapter,
                    &mut TyBudget::default(),
                );
                match outcome {
                    fcu_tyres::CapabilityOutcome::Satisfied(_) => {}
                    other => {
                        let super_name = fcu
                            .decls
                            .meta(goal.trait_id)
                            .map(|m| fcu.pool.sym_str(m.name).to_string())
                            .unwrap_or_else(|| "<unknown>".into());
                        let subj_str = crate::type_display::format_term(fcu, subject);
                        let detail = match other {
                            fcu_tyres::CapabilityOutcome::Unsatisfied => {
                                "required supertrait is not proven"
                            }
                            fcu_tyres::CapabilityOutcome::Pending(_) => {
                                "required supertrait obligation is unresolved"
                            }
                            fcu_tyres::CapabilityOutcome::Ambiguous { .. } => {
                                "required supertrait implementation is ambiguous"
                            }
                            fcu_tyres::CapabilityOutcome::Cycle => {
                                "required supertrait obligation is cyclic"
                            }
                            fcu_tyres::CapabilityOutcome::BudgetExhausted => {
                                "trait resolution budget exhausted while checking supertrait"
                            }
                            fcu_tyres::CapabilityOutcome::ElabError(_) => {
                                "failed to elaborate required supertrait"
                            }
                            fcu_tyres::CapabilityOutcome::Satisfied(_) => unreachable!(),
                        };
                        fcu.diags.emit(
                            unit,
                            impl_file,
                            impl_span,
                            Severity::Error,
                            Some(2237),
                            format!(
                                "cannot implement `{trait_name}` for `{subj_str}`: `{super_name}` ({detail})"
                            ),
                        );
                    }
                }
            }
        }

        // 2b. Structural `Copy` / transitive-`Drop`, default `derive Clone`, and DR-0014
        // compiler-verified structural `derive Send` / `derive Sync` validation
        // (`docs/resource-management/once-clone-copy.md`, `docs/traits/declarations.md:58`):
        // - Every `impl Copy` and `derive Copy` on a nominal type must have no direct `Drop`,
        //   no field/variant payload with direct or transitive `Drop`, and every field/variant
        //   payload must satisfy `Copy` (using the impl's own `where` capabilities for generics).
        // - Every default `derive Clone` (without custom `.use(strategy)`) must have every
        //   field/variant payload satisfy `Clone`.
        // - Every default structural `derive Send` / `derive Sync` (without custom `.use(...)`)
        //   must target a nominal type and recursively verify that every field/variant payload
        //   satisfies `Send` / `Sync`.
        let copy_tr = fcu.protocols.copy_trait;
        let clone_tr = fcu.protocols.clone_trait;
        let send_tr = fcu.protocols.send_trait;
        let sync_tr = fcu.protocols.sync_trait;
        let is_copy_impl = copy_tr == Some(trait_decl);
        let is_default_derive = exec.load_decl_hir(fcu, impl_decl).is_some_and(|(_, it)| {
            matches!(
                &it.kind,
                crate::hir_repr::OwnedItemKind::Derive { strategies, .. }
                    if strategies.first().copied().flatten().is_none()
            )
        });
        let is_default_derive_clone = clone_tr == Some(trait_decl) && is_default_derive;
        let is_default_derive_send = send_tr == Some(trait_decl) && is_default_derive;
        let is_default_derive_sync = sync_tr == Some(trait_decl) && is_default_derive;
        if (is_copy_impl
            || is_default_derive_clone
            || is_default_derive_send
            || is_default_derive_sync)
            && subject != TermId::ANY_TYPE
        {
            if let TermData::Nominal {
                decl: subj_decl,
                args: subj_args,
            } = fcu.pool.view(inst_subject)
            {
                let subj_str = crate::type_display::format_term(fcu, subject);
                let mut direct_drop_conflict = false;
                if is_copy_impl
                    && fcu.protocols.drop_trait.is_some_and(|dt| {
                        fcu.impl_index
                            .lookup_bucket(dt, fcu::TypeHeadKey::nominal(subj_decl))
                            .into_iter()
                            .any(|d| !fcu.decls.is_negative_impl(d))
                    })
                {
                    direct_drop_conflict = true;
                    fcu.diags.emit(
                        unit,
                        impl_file,
                        impl_span,
                        Severity::Error,
                        Some(2001),
                        format!("type `{subj_str}` cannot implement both `Copy` and `Drop`"),
                    );
                }

                if !direct_drop_conflict
                    && let Ok(nh) = pt.ensure_nominal_header(subj_decl, exec).copied()
                {
                    let fields = collect_nominal_member_types(fcu, pt.tid, &nh, &subj_args);
                    for (label, fty) in fields {
                        if is_copy_impl {
                            let mut drop_vis = smallvec::SmallVec::new();
                            if type_has_transitive_drop(fcu, pt.tid, fty, &mut drop_vis, 0) {
                                let fty_str = crate::type_display::format_term(fcu, fty);
                                fcu.diags.emit(
                                    unit,
                                    impl_file,
                                    impl_span,
                                    Severity::Error,
                                    Some(2001),
                                    format!(
                                        "cannot implement `Copy` for `{subj_str}`: {label} of type `{fty_str}` implements `Drop` (directly or transitively)"
                                    ),
                                );
                                break;
                            }
                            let mut copy_vis = smallvec::SmallVec::new();
                            if !type_satisfies_copy_or_clone(
                                &mut pt,
                                exec,
                                &qctx,
                                &lex_caps,
                                trait_decl,
                                true,
                                phase,
                                fty,
                                &mut copy_vis,
                                0,
                            ) {
                                let fty_str = crate::type_display::format_term(fcu, fty);
                                fcu.diags.emit(
                                    unit,
                                    impl_file,
                                    impl_span,
                                    Severity::Error,
                                    Some(2001),
                                    format!(
                                        "cannot implement `Copy` for `{subj_str}`: {label} of type `{fty_str}` does not implement `Copy`"
                                    ),
                                );
                                break;
                            }
                        } else if is_default_derive_clone {
                            let mut clone_vis = smallvec::SmallVec::new();
                            if !type_satisfies_copy_or_clone(
                                &mut pt,
                                exec,
                                &qctx,
                                &lex_caps,
                                trait_decl,
                                false,
                                phase,
                                fty,
                                &mut clone_vis,
                                0,
                            ) {
                                let fty_str = crate::type_display::format_term(fcu, fty);
                                fcu.diags.emit(
                                    unit,
                                    impl_file,
                                    impl_span,
                                    Severity::Error,
                                    Some(2001),
                                    format!(
                                        "cannot derive `Clone` for `{subj_str}`: {label} of type `{fty_str}` does not implement `Clone`"
                                    ),
                                );
                                break;
                            }
                        } else if is_default_derive_send || is_default_derive_sync {
                            let mut marker_vis = smallvec::SmallVec::new();
                            if !type_satisfies_send_or_sync(
                                &mut pt,
                                exec,
                                &qctx,
                                &lex_caps,
                                &ptc_stack,
                                trait_decl,
                                phase,
                                fty,
                                &mut marker_vis,
                                0,
                            ) {
                                let marker_name = if is_default_derive_send {
                                    "Send"
                                } else {
                                    "Sync"
                                };
                                let fty_str = crate::type_display::format_term(fcu, fty);
                                fcu.diags.emit(
                                    unit,
                                    impl_file,
                                    impl_span,
                                    Severity::Error,
                                    Some(2001),
                                    format!(
                                        "cannot derive `{marker_name}` for `{subj_str}`: {label} of type `{fty_str}` does not implement `{marker_name}`"
                                    ),
                                );
                                break;
                            }
                        }
                    }
                }
            } else if is_default_derive_send || is_default_derive_sync {
                let marker_name = if is_default_derive_send {
                    "Send"
                } else {
                    "Sync"
                };
                let subj_str = crate::type_display::format_term(fcu, subject);
                fcu.diags.emit(
                    unit,
                    impl_file,
                    impl_span,
                    Severity::Error,
                    Some(2001),
                    format!(
                        "cannot structurally derive `{marker_name}` for non-nominal type `{subj_str}`"
                    ),
                );
            }
        }

        // 3. Associated type map + associated value type checking (e.g. `assoc capacity: usize = true;`).
        let mut assoc_map: HashMap<fcu::SymId, TermId> = HashMap::new();
        let assoc_decls = decode_decl_slice(&fcu.pool, impl_hdr.assoc_recipes);
        for &ad in &assoc_decls {
            let Some(ameta) = fcu.decls.meta(ad) else {
                continue;
            };
            if let Some(rec) = fcu.decls.assoc_recipes.get(ad.0)
                && !rec.equation_term.is_none()
            {
                assoc_map.insert(ameta.name, TermId(rec.equation_term.0));
            }
            // Check unused closed associated values as eagerly as used ones.
            // Parameterized impl associated values depend on impl type parameters and
            // are reduced via their `assoc_recipes` equation upon instantiation.
            if impl_hdr.type_params.is_empty()
                && let Some((_, aitem)) = exec.load_decl_hir(fcu, ad)
                && let crate::hir_repr::OwnedItemKind::Associated(assoc) = &aitem.kind
                && assoc.default.is_some()
                && let Ok(asig) = pt.ensure_decl_sig(ad, exec)
                && crate::sigs::is_assoc_value(&fcu.pool, asig.sig)
            {
                let _ = pt.ensure_const_val(ad, exec);
            }
        }

        let trait_members = decode_decl_slice(&fcu.pool, trait_hdr.members);
        let mut equations = assoc_decls.clone();
        for &member in &trait_members {
            let Some(meta) = fcu.decls.meta(member) else {
                continue;
            };
            if meta.kind != DeclKind::AssocType
                || assoc_decls
                    .iter()
                    .any(|&id| fcu.decls.meta(id).is_some_and(|m| m.name == meta.name))
            {
                continue;
            }
            if let Some(default) = crate::sigs::associated_type_default(
                exec,
                &mut pt,
                member,
                subject,
                &impl_clauses.trait_args,
            ) {
                assoc_map.insert(meta.name, default);
                equations.push(member);
            }
        }

        // Collect dependencies on this implementation's own associated
        // types, including projections nested beneath type constructors.
        let mut dependencies = HashMap::new();
        for &ad in &equations {
            let Some(meta) = fcu.decls.meta(ad) else {
                continue;
            };
            if meta.kind != DeclKind::AssocType {
                continue;
            }
            let Some(&root) = assoc_map.get(&meta.name) else {
                continue;
            };
            let mut work = vec![(root, 0)];
            let mut seen = HashSet::new();
            let mut names = HashSet::new();
            while let Some((term, depth)) = work.pop() {
                if !seen.insert((term, depth)) {
                    continue;
                }
                let same_subject = |base| {
                    base == semantic_pool::shift_bound(&fcu.pool, pt.tid, subject, depth as i32, 0)
                };
                match fcu.pool.view(term) {
                    TermData::FieldType {
                        subject: base,
                        field,
                    } if same_subject(base) => {
                        if let TermData::ValSymbol(name) = fcu.pool.view(field) {
                            names.insert(name);
                        }
                    }
                    TermData::AssociatedType {
                        interface,
                        member,
                        subject: base,
                        args,
                    } if interface == trait_decl && same_subject(base) && args.is_empty() => {
                        if let Some(m) = fcu.decls.meta(member) {
                            names.insert(m.name);
                        }
                    }
                    _ => {}
                }
                semantic_pool::runtime_env::map_term_children(
                    &fcu.pool,
                    pt.tid,
                    term,
                    |child, extra| {
                        work.push((child, depth + extra));
                        child
                    },
                );
            }
            dependencies.insert(meta.name, names);
        }
        // Remove leaves until only cycles and their dependants remain.
        loop {
            let old = dependencies.len();
            let keys: HashSet<_> = dependencies.keys().copied().collect();
            dependencies.retain(|_, edges| edges.iter().any(|m| keys.contains(m)));
            if dependencies.len() == old {
                break;
            }
        }
        if !dependencies.is_empty() {
            fcu.diags.emit(
                unit,
                impl_file,
                impl_span,
                Severity::Error,
                Some(2202),
                format!("cyclic associated type equations in impl of `{trait_name}`"),
            );
            continue;
        }

        // 4. Trait impl method signature conformance (arity, receiver, parameter types, return type).
        let impl_methods = decode_decl_slice(&fcu.pool, impl_hdr.methods);

        fn unwrap_fn_sig(
            pool: &semantic_pool::SemanticPool,
            mut t: TermId,
        ) -> Option<(smallvec::SmallVec<[semantic_pool::ParamSpec; 4]>, TermId)> {
            for _ in 0..8 {
                match pool.view(t) {
                    TermData::PureFunction(inner)
                    | TermData::UnsafeFunction(inner)
                    | TermData::ComptimeFunction(inner)
                    | TermData::AbiFunction { inner, .. }
                    | TermData::NormalFormFunction { inner, .. } => t = inner,
                    TermData::Function { params, result, .. } => {
                        return Some((params, result));
                    }
                    _ => return None,
                }
            }
            None
        }

        fn fn_sig_safety_and_purity(
            pool: &semantic_pool::SemanticPool,
            meta: Option<&fcu::DeclMeta>,
            sig: &fcu::DeclSigData,
        ) -> (bool, fcu::PurityTier) {
            let mut is_unsafe = sig.safety_level == fcu::SafetyLevel::Unsafe
                || meta.is_some_and(|m| m.flags.contains(fcu::DeclFlags::IS_UNSAFE));
            let declared_tier = sig.attrs.declared_purity_tier();
            let mut is_pure = meta.is_some_and(|m| m.flags.contains(fcu::DeclFlags::IS_PURE))
                || sig.attrs.contains(fcu::DeclAttrBits::PURE_COMPTIME);
            let mut cur = sig.sig;
            for _ in 0..8 {
                match pool.view(cur) {
                    TermData::UnsafeFunction(inner) => {
                        is_unsafe = true;
                        cur = inner;
                    }
                    TermData::PureFunction(inner) => {
                        is_pure = true;
                        cur = inner;
                    }
                    TermData::ComptimeFunction(inner)
                    | TermData::NormalFormFunction { inner, .. }
                    | TermData::AbiFunction { inner, .. } => {
                        cur = inner;
                    }
                    _ => break,
                }
            }
            // A method promises both the signature and the attribute minimum.
            // Body verification checks these guarantees independently.
            let tier = declared_tier.unwrap_or(fcu::PurityTier::P0);
            let effective = if is_pure && (tier as u8) < (fcu::PurityTier::P4 as u8) {
                fcu::PurityTier::P4
            } else {
                tier
            };
            (is_unsafe, effective)
        }

        struct TraitSubstitution<'a> {
            fcu: &'a Fcu,
            tid: ThreadId,
            trait_decl: DeclId,
            subject: TermId,
            assoc_map: &'a HashMap<fcu::SymId, TermId>,
            recipes: &'a [DeclId],
            methods: &'a [DeclId],
            args: &'a [TermId],
            impl_params: u32,
        }

        impl TraitSubstitution<'_> {
            fn apply(&self, term: TermId, depth: u32) -> TermId {
                let pool = &self.fcu.pool;
                let lift = |t| semantic_pool::shift_bound(pool, self.tid, t, depth as i32, 0);
                match pool.view(term) {
                    TermData::Rigid { decl, .. } if decl == self.trait_decl => {
                        return lift(self.subject);
                    }
                    TermData::Bound {
                        depth: d,
                        index,
                        sort,
                    } if d == depth => {
                        if let Some(&arg) = self.args.get(index as usize) {
                            return lift(arg);
                        }
                        return pool.intern_term(
                            self.tid,
                            &TermKey::Bound {
                                depth,
                                index: index - self.args.len() as u32 + self.impl_params,
                                sort,
                            },
                        );
                    }
                    _ => {}
                }
                let mapped = semantic_pool::runtime_env::map_term_children(
                    pool,
                    self.tid,
                    term,
                    |child, extra| self.apply(child, depth + extra),
                );
                let member = match pool.view(mapped) {
                    TermData::FieldType {
                        subject: base,
                        field,
                    } if base == lift(self.subject) => match pool.view(field) {
                        TermData::ValSymbol(name) => Some(name),
                        _ => None,
                    },
                    TermData::AssociatedType {
                        subject: base,
                        interface,
                        member,
                        ..
                    } if interface == self.trait_decl && base == lift(self.subject) => {
                        self.fcu.decls.meta(member).map(|m| m.name)
                    }
                    TermData::ComptimeCall {
                        decl,
                        ty,
                        type_args,
                        args,
                    } => {
                        // Only an unqualified call to this trait's own member
                        // uses the current witness. A call with an explicit
                        // receiver must dispatch against that receiver.
                        if type_args.is_empty()
                            && let Some(meta) = self.fcu.decls.meta(decl)
                            && meta.parent.get() == Some(self.trait_decl)
                            && meta.kind == DeclKind::Method
                            && meta.flags.contains(fcu::DeclFlags::IS_COMPTIME)
                            && let Some(&selected) = self.methods.iter().find(|id| {
                                self.fcu.decls.meta(**id).is_some_and(|m| {
                                    m.name == meta.name
                                        && m.flags.contains(fcu::DeclFlags::IS_COMPTIME)
                                })
                            })
                        {
                            return pool.intern_term(
                                self.tid,
                                &TermKey::ComptimeCall {
                                    decl: selected,
                                    ty,
                                    type_args: &type_args,
                                    args: &args,
                                },
                            );
                        }
                        None
                    }
                    TermData::Nominal { decl, args } => {
                        if let Some(meta) = self.fcu.decls.meta(decl)
                            && meta.kind == DeclKind::AssocType
                            && meta.parent.get() == Some(self.trait_decl)
                            && let Some(&recipe) = self.recipes.iter().find(|id| {
                                self.fcu
                                    .decls
                                    .meta(**id)
                                    .is_some_and(|m| m.name == meta.name)
                            })
                        {
                            return pool.intern_term(
                                self.tid,
                                &TermKey::Nominal {
                                    decl: recipe,
                                    args: &args,
                                },
                            );
                        }
                        None
                    }
                    _ => None,
                };
                member
                    .and_then(|name| self.assoc_map.get(&name).copied())
                    .map(lift)
                    .unwrap_or(mapped)
            }
        }

        fn terms_equiv_for_clause(fcu: &Fcu, a: TermId, b: TermId) -> bool {
            if a == b {
                return true;
            }
            match (fcu.pool.view(a), fcu.pool.view(b)) {
                (
                    TermData::FieldType {
                        subject: sa,
                        field: fa,
                    },
                    TermData::AssociatedType {
                        member: mb,
                        subject: sb,
                        ..
                    },
                ) => {
                    terms_equiv_for_clause(fcu, sa, sb)
                        && matches!(fcu.pool.view(fa), TermData::ValSymbol(sym)
                            if fcu.decls.meta(mb).is_some_and(|m| m.name == sym))
                }
                (
                    TermData::AssociatedType {
                        member: ma,
                        subject: sa,
                        ..
                    },
                    TermData::FieldType {
                        subject: sb,
                        field: fb,
                    },
                ) => {
                    terms_equiv_for_clause(fcu, sa, sb)
                        && matches!(fcu.pool.view(fb), TermData::ValSymbol(sym)
                            if fcu.decls.meta(ma).is_some_and(|m| m.name == sym))
                }
                _ => false,
            }
        }

        fn clause_equiv(fcu: &Fcu, a: &fcu_tyres::ClauseItem, b: &fcu_tyres::ClauseItem) -> bool {
            if a == b {
                return true;
            }
            match (a, b) {
                (
                    fcu_tyres::ClauseItem::TypeEq {
                        left: l1,
                        right: r1,
                    },
                    fcu_tyres::ClauseItem::TypeEq {
                        left: l2,
                        right: r2,
                    },
                )
                | (
                    fcu_tyres::ClauseItem::TypeNeq {
                        left: l1,
                        right: r1,
                    },
                    fcu_tyres::ClauseItem::TypeNeq {
                        left: l2,
                        right: r2,
                    },
                ) => {
                    (terms_equiv_for_clause(fcu, *l1, *l2) && terms_equiv_for_clause(fcu, *r1, *r2))
                        || (terms_equiv_for_clause(fcu, *l1, *r2)
                            && terms_equiv_for_clause(fcu, *r1, *l2))
                }
                (
                    fcu_tyres::ClauseItem::TraitBound {
                        subject: s1,
                        trait_id: t1,
                        trait_args: a1,
                    },
                    fcu_tyres::ClauseItem::TraitBound {
                        subject: s2,
                        trait_id: t2,
                        trait_args: a2,
                    },
                )
                | (
                    fcu_tyres::ClauseItem::NotTraitBound {
                        subject: s1,
                        trait_id: t1,
                        trait_args: a1,
                    },
                    fcu_tyres::ClauseItem::NotTraitBound {
                        subject: s2,
                        trait_id: t2,
                        trait_args: a2,
                    },
                ) => {
                    t1 == t2
                        && terms_equiv_for_clause(fcu, *s1, *s2)
                        && a1.len() == a2.len()
                        && a1
                            .iter()
                            .zip(a2.iter())
                            .all(|(&x, &y)| terms_equiv_for_clause(fcu, x, y))
                }
                (
                    fcu_tyres::ClauseItem::Subtype { sub: s1, sup: p1 },
                    fcu_tyres::ClauseItem::Subtype { sub: s2, sup: p2 },
                ) => terms_equiv_for_clause(fcu, *s1, *s2) && terms_equiv_for_clause(fcu, *p1, *p2),
                _ => false,
            }
        }

        let trait_tparams = fcu_tyres::decode_param_decls(&fcu.pool, trait_hdr.type_params);
        let impl_subst = TraitSubstitution {
            fcu,
            tid: pt.tid,
            trait_decl,
            subject,
            assoc_map: &assoc_map,
            recipes: &assoc_decls,
            methods: &impl_methods,
            args: &[],
            impl_params: 0,
        };
        let mut effective_trait_args = smallvec::SmallVec::<[TermId; 4]>::new();
        for (i, pd) in trait_tparams.iter().enumerate() {
            let arg = impl_clauses
                .trait_args
                .get(i)
                .copied()
                .filter(|&arg| arg != TermId::ANY_TYPE)
                .unwrap_or_else(|| {
                    semantic_pool::subst_term(
                        &fcu.pool,
                        pt.tid,
                        pd.default_val,
                        0,
                        &effective_trait_args,
                    )
                });
            effective_trait_args.push(impl_subst.apply(arg, 0));
        }
        let trait_subst = TraitSubstitution {
            args: &effective_trait_args,
            impl_params: impl_params.len() as u32,
            ..impl_subst
        };

        for &im in &impl_methods {
            let Some(im_meta) = fcu.decls.meta(im) else {
                continue;
            };
            let im_is_comptime = im_meta.flags.contains(fcu::DeclFlags::IS_COMPTIME);
            let Some(&tm) = trait_members
                .iter()
                .find(|&&tm| {
                    fcu.decls.meta(tm).is_some_and(|m| {
                        m.name == im_meta.name
                            && m.flags.contains(fcu::DeclFlags::IS_COMPTIME) == im_is_comptime
                    })
                })
                .or_else(|| {
                    trait_members
                        .iter()
                        .find(|&&tm| fcu.decls.meta(tm).is_some_and(|m| m.name == im_meta.name))
                })
            else {
                continue;
            };
            let (Some(im_sig), Some(tm_sig)) = (fcu.decls.sigs.get(im.0), fcu.decls.sigs.get(tm.0))
            else {
                continue;
            };
            // Generated methods are declared under the strategy, whose
            // first binder is Self. Substitute the construction inputs and
            // rebase only the method's own binders into the impl context.
            let mut strategy_args = smallvec::SmallVec::<[TermId; 4]>::new();
            let mut inherited = 0;
            let mut parent_params = impl_params.len();
            if let Some(parent) = im_meta.parent.get()
                && fcu
                    .decls
                    .meta(parent)
                    .is_some_and(|m| m.kind == DeclKind::CodeGenerator)
            {
                let Ok(strategy) = pt.ensure_decl_sig(parent, exec) else {
                    continue;
                };
                parent_params = decode_param_decls(&fcu.pool, strategy.type_params).len();
                strategy_args.push(subject);
                for index in 1..parent_params {
                    strategy_args.push(
                        effective_trait_args
                            .get(index - 1)
                            .copied()
                            .unwrap_or(TermId::ANY_TYPE),
                    );
                }
                // The strategy may be unused by any caller in this package.
                // Discharge the generated body's obligations as soon as every
                // input is supplied, using the same queue as concrete calls.
                if !im_meta
                    .flags
                    .intersects(fcu::DeclFlags::IS_SPEC | fcu::DeclFlags::IS_COMPTIME)
                    && decode_param_decls(&fcu.pool, im_sig.type_params).len()
                        == strategy_args.len()
                    && strategy_args.iter().all(|&ty| {
                        ty != TermId::ANY_TYPE && !fcu_tyres::contains_symbolic_param(&fcu.pool, ty)
                    })
                {
                    generated.push((im, strategy_args.to_vec()));
                }
                // Strategy preconditions are checked at construction. Only
                // requirements declared by the generated method are callable
                // obligations. Signatures store parent clauses first.
                inherited = fcu_tyres::decode_clauses(&fcu.pool, strategy.capabilities).len();
            }
            let method_subst = TraitSubstitution {
                args: &strategy_args,
                impl_params: if strategy_args.is_empty() {
                    0
                } else {
                    impl_params.len() as u32
                },
                ..impl_subst
            };
            let tm_meta = fcu.decls.meta(tm);
            let (Some((im_params, im_ret)), Some((tm_params, tm_ret))) = (
                unwrap_fn_sig(&fcu.pool, im_sig.sig),
                unwrap_fn_sig(&fcu.pool, tm_sig.sig),
            ) else {
                continue;
            };
            let mname = fcu.pool.sym_str(im_meta.name).to_string();
            let mspan = exec
                .load_decl_hir(fcu, im)
                .map_or(impl_span, |(_, it)| it.span);

            // 1. Safety & purity conformance (`Issue 0099`):
            //    - `unsafe fn` cannot implement a safe trait method (would let safe / `dyn Trait`
            //      callers invoke `unsafe` code without an `unsafe` block).
            //    - Non-`pure` `fn` cannot implement a `pure fn` trait method (would let generic
            //      `pure fn` callers perform side effects / static mutation).
            let (im_is_unsafe, im_tier) =
                fn_sig_safety_and_purity(&fcu.pool, Some(im_meta), im_sig);
            let (tm_is_unsafe, tm_tier) = fn_sig_safety_and_purity(&fcu.pool, tm_meta, tm_sig);
            if im_is_unsafe && !tm_is_unsafe {
                fcu.diags.emit(
                    unit,
                    im_meta.file,
                    mspan,
                    Severity::Error,
                    Some(2262),
                    format!(
                        "method `{mname}` in `impl {trait_name}` is declared `unsafe`, but trait `{trait_name}` declares it as safe"
                    ),
                );
            }
            if tm_sig.safety_level == fcu::SafetyLevel::Verified
                && im_sig.safety_level != fcu::SafetyLevel::Verified
            {
                fcu.diags.emit(
                    unit,
                    im_meta.file,
                    mspan,
                    Severity::Error,
                    Some(2202),
                    format!(
                        "method `{mname}` in `impl {trait_name}` must be declared `verified` to satisfy trait `{trait_name}`"
                    ),
                );
            }
            if (im_tier as u8) < (tm_tier as u8) {
                let requirement = if tm_tier == fcu::PurityTier::P4 {
                    "must be declared `pure` or provide an equivalent purity guarantee"
                } else {
                    "has a lower purity tier than required"
                };
                fcu.diags.emit(
                    unit,
                    im_meta.file,
                    mspan,
                    Severity::Error,
                    Some(2202),
                    format!(
                        "method `{mname}` in `impl {trait_name}` {requirement} (expected `{tm_tier:?}`, found `{im_tier:?}`)"
                    ),
                );
            }

            // 2. Extra `requires` / `where` bounds conformance (`Issue 0099`):
            //    An impl method may NOT impose extra constraints beyond those already declared
            //    on the `impl` header or the trait method itself (unless globally satisfied).
            if !im_sig.capabilities.is_empty() {
                let requirements =
                    |sig: &fcu::DeclSigData, subst: &TraitSubstitution<'_>, skip: usize| {
                        let subst_t = |t: TermId| subst.apply(t, 0);
                        fcu_tyres::decode_clauses(&fcu.pool, sig.capabilities)
                            .into_iter()
                            .skip(skip)
                            .filter_map(|c| match c {
                                fcu_tyres::ClauseItem::TraitArg(_) => None,
                                fcu_tyres::ClauseItem::TraitBound {
                                    subject: s,
                                    trait_id,
                                    trait_args,
                                } => Some(fcu_tyres::ClauseItem::TraitBound {
                                    subject: subst_t(s),
                                    trait_id,
                                    trait_args: trait_args.into_iter().map(&subst_t).collect(),
                                }),
                                fcu_tyres::ClauseItem::NotTraitBound {
                                    subject: s,
                                    trait_id,
                                    trait_args,
                                } => Some(fcu_tyres::ClauseItem::NotTraitBound {
                                    subject: subst_t(s),
                                    trait_id,
                                    trait_args: trait_args.into_iter().map(&subst_t).collect(),
                                }),
                                fcu_tyres::ClauseItem::TypeEq { left, right } => {
                                    Some(fcu_tyres::ClauseItem::TypeEq {
                                        left: subst_t(left),
                                        right: subst_t(right),
                                    })
                                }
                                fcu_tyres::ClauseItem::TypeNeq { left, right } => {
                                    Some(fcu_tyres::ClauseItem::TypeNeq {
                                        left: subst_t(left),
                                        right: subst_t(right),
                                    })
                                }
                                fcu_tyres::ClauseItem::Subtype { sub, sup } => {
                                    Some(fcu_tyres::ClauseItem::Subtype {
                                        sub: subst_t(sub),
                                        sup: subst_t(sup),
                                    })
                                }
                                fcu_tyres::ClauseItem::ComptimePred { expr, expected } => {
                                    Some(fcu_tyres::ClauseItem::ComptimePred {
                                        expr: subst_t(expr),
                                        expected,
                                    })
                                }
                                fcu_tyres::ClauseItem::TypePred {
                                    pred,
                                    subject,
                                    expected,
                                } => Some(fcu_tyres::ClauseItem::TypePred {
                                    pred,
                                    subject: subst_t(subject),
                                    expected,
                                }),
                            })
                            .collect::<smallvec::SmallVec<[fcu_tyres::ClauseItem; 4]>>()
                    };
                let im_reqs = requirements(im_sig, &method_subst, inherited);
                if !im_reqs.is_empty() {
                    let tm_reqs_subst = requirements(tm_sig, &trait_subst, 0);
                    for req in &im_reqs {
                        if impl_clauses
                            .requirements
                            .iter()
                            .any(|r| clause_equiv(fcu, req, r))
                            || tm_reqs_subst.iter().any(|r| clause_equiv(fcu, req, r))
                        {
                            continue;
                        }
                        let trivially_satisfied = match req {
                            fcu_tyres::ClauseItem::TraitBound {
                                subject: b_subj,
                                trait_id: b_tr,
                                trait_args: b_args,
                            } if b_args.is_empty() => {
                                pt.ensure_trait_impl_headers_for_term(*b_tr, *b_subj, exec);
                                fcu.type_satisfies_trait_impl(*b_tr, *b_subj)
                            }
                            fcu_tyres::ClauseItem::TypeEq { left, right } => {
                                terms_equiv_for_clause(fcu, *left, *right)
                            }
                            _ => false,
                        };
                        if !trivially_satisfied {
                            fcu.diags.emit(
                                unit,
                                im_meta.file,
                                mspan,
                                Severity::Error,
                                Some(2202),
                                format!(
                                    "method `{mname}` in `impl {trait_name}` has stricter `where`/`requires` constraints than declared in trait `{trait_name}`"
                                ),
                            );
                            break;
                        }
                    }
                }
            }

            // 2b & 2c. Runtime `requires` (contravariant) & `ensures` (covariant) behavioral-subtyping
            //          conformance (`Issues 0158 & 0161`):
            //          - `trait_requires => impl_requires`: an `impl` method may repeat or weaken
            //            runtime `requires`, but may NOT add or strengthen them.
            //          - `impl_ensures => trait_ensures`: an `impl` method may repeat or strengthen
            //            runtime `ensures`, but may NOT omit or weaken them.
            if let (Some((im_file, im_item)), Some((tm_file, tm_item))) =
                (exec.load_decl_hir(fcu, im), exec.load_decl_hir(fcu, tm))
                && let (Some(im_hir_sig), Some(tm_hir_sig)) =
                    (item_fn_sig(&im_item), item_fn_sig(&tm_item))
            {
                if !im_hir_sig.clause_constraints.is_empty()
                    && !impl_runtime_requires_implied_by_trait(
                        &im_file, im_hir_sig, &tm_file, tm_hir_sig,
                    )
                {
                    fcu.diags.emit(
                        unit,
                        im_meta.file,
                        mspan,
                        Severity::Error,
                        Some(2202),
                        format!(
                            "method `{mname}` in `impl {trait_name}` has stricter `requires` precondition than declared in trait `{trait_name}`"
                        ),
                    );
                }
                if !tm_hir_sig.clause_constraints.is_empty()
                    && !impl_runtime_ensures_implies_trait(
                        &im_file, im_hir_sig, &tm_file, tm_hir_sig,
                    )
                {
                    fcu.diags.emit(
                        unit,
                        im_meta.file,
                        mspan,
                        Severity::Error,
                        Some(2202),
                        format!(
                            "method `{mname}` in `impl {trait_name}` has weaker or missing `ensures` postcondition than declared in trait `{trait_name}`"
                        ),
                    );
                }
            }

            if im_params.len() != tm_params.len() {
                fcu.diags.emit(
                    unit,
                    im_meta.file,
                    mspan,
                    Severity::Error,
                    Some(2202),
                    format!(
                        "method `{mname}` in `impl {trait_name}` has {} parameter(s), but trait `{trait_name}` declares {}",
                        im_params.len(),
                        tm_params.len()
                    ),
                );
                continue;
            }
            let im_tparams = decode_param_decls(&fcu.pool, im_sig.type_params);
            let tm_tparams = decode_param_decls(&fcu.pool, tm_sig.type_params);
            if im_tparams
                .iter()
                .skip(parent_params)
                .map(|p| (p.sort, method_subst.apply(p.domain, 0)))
                .ne(tm_tparams
                    .iter()
                    .skip(trait_tparams.len())
                    .map(|p| (p.sort, trait_subst.apply(p.domain, 0))))
            {
                fcu.diags.emit(
                    unit, im_meta.file, mspan, Severity::Error, Some(2202),
                    format!("method `{mname}` in `impl {trait_name}` has incompatible generic parameters"),
                );
                continue;
            }
            // Rebase method binders after instantiating trait parameters.
            // An impl binder is universally quantified, never a wildcard.
            let lifted_impl_subject =
                semantic_pool::shift_bound(&fcu.pool, ThreadId::MAIN, impl_hdr.subject, 1, 0);
            let mut signature_types = |required, provided| {
                let expected = trait_subst.apply(required, 1);
                let actual = method_subst.apply(provided, 1);
                if expected == actual {
                    return (expected, actual);
                }
                (
                    crate::sigs::normalize_error_result_with_self(
                        exec,
                        &mut pt,
                        expected,
                        Some(lifted_impl_subject),
                        0,
                    ),
                    crate::sigs::normalize_error_result_with_self(
                        exec,
                        &mut pt,
                        actual,
                        Some(lifted_impl_subject),
                        0,
                    ),
                )
            };
            let equivalent = |a, b| {
                if a == b {
                    return true;
                }
                if ptc_stack.assumptions().is_empty() {
                    return false;
                }
                let rigid = |t| {
                    TypeRef::from_closed(semantic_pool::subst_term(
                        &fcu.pool,
                        ThreadId::MAIN,
                        t,
                        1,
                        &impl_rigids,
                    ))
                };
                ptc_stack.prove_type_eq(
                    &mut FcuPtcWorld::new(fcu),
                    rigid(a),
                    rigid(b),
                    fcu_ptc::Budget::default(),
                ) == fcu_ptc::QueryOutcome::Valid
            };
            for (pi, (ip, tp)) in im_params.iter().zip(&tm_params).enumerate() {
                let (exp_p, actual) = signature_types(tp.ty, ip.ty);
                // As in elaborate_ty_param, a domain instantiated to Type
                // carries a type parameter even when Self was initially abstract.
                let sort = |ty, declared| {
                    if ty == TermId::TYPE {
                        semantic_pool::Sort::Type
                    } else {
                        declared
                    }
                };
                if sort(actual, ip.sort) != sort(exp_p, tp.sort) {
                    fcu.diags.emit(
                        unit, im_meta.file, mspan, Severity::Error, Some(2202),
                        format!("parameter {} of method `{mname}` in `impl {trait_name}` has incompatible evaluation phase", pi + 1),
                    );
                    continue;
                }
                if !equivalent(exp_p, actual) {
                    let exp_s = crate::type_display::format_term(fcu, exp_p);
                    let got_s = crate::type_display::format_term(fcu, actual);
                    fcu.diags.emit(
                        unit,
                        im_meta.file,
                        mspan,
                        Severity::Error,
                        Some(2202),
                        format!(
                            "parameter {} of method `{mname}` in `impl {trait_name}` has incompatible type: expected `{exp_s}`, found `{got_s}`",
                            pi + 1
                        ),
                    );
                }
            }
            let (exp_ret, im_ret) = signature_types(tm_ret, im_ret);
            if !equivalent(exp_ret, im_ret) {
                let exp_s = crate::type_display::format_term(fcu, exp_ret);
                let got_s = crate::type_display::format_term(fcu, im_ret);
                fcu.diags.emit(
                    unit,
                    im_meta.file,
                    mspan,
                    Severity::Error,
                    Some(2202),
                    format!(
                        "return type of method `{mname}` in `impl {trait_name}` does not match trait: expected `{exp_s}`, found `{got_s}`"
                    ),
                );
            }
        }
    }

    // 4. Native `union` field Copy / ManuallyDrop safety validation (`docs/type/user-defined-types/unions.md`):
    //    Every field of a `union` must be `Copy` (no direct or transitive `Drop`, and not `Linear`)
    //    unless explicitly wrapped in `ManuallyDrop` / `MaybeUninit`.
    let copy_tr = fcu.protocols.copy_trait;
    let total_decls = fcu.decls.decl_count();
    for raw_d in 0..total_decls {
        let udecl = DeclId(raw_d);
        let Some(umeta) = fcu.decls.meta(udecl).copied() else {
            continue;
        };
        if umeta.kind != DeclKind::Union {
            continue;
        }
        let Ok(nh) = pt.ensure_nominal_header(udecl, exec).copied() else {
            continue;
        };
        let Ok(usig) = pt.ensure_decl_sig(udecl, exec).copied() else {
            continue;
        };
        let uparams = decode_param_decls(&fcu.pool, usig.type_params);
        let mut urigids: smallvec::SmallVec<[TermId; 4]> =
            smallvec::SmallVec::with_capacity(uparams.len());
        for (idx, pd) in uparams.iter().enumerate() {
            urigids.push(fcu.pool.intern_term(
                pt.tid,
                &TermKey::Rigid {
                    decl: DeclId(0x7E00_0000 | (idx as u32)),
                    sort: pd.sort,
                },
            ));
        }
        let mut u_caps = CapabilityEnv::new();
        for clause in decode_clauses(&fcu.pool, usig.capabilities) {
            if let ClauseItem::TraitBound {
                subject: cs,
                trait_id: ct,
                trait_args: ca,
            } = clause
            {
                let inst_cs = if urigids.is_empty() {
                    cs
                } else {
                    semantic_pool::subst_term(&fcu.pool, pt.tid, cs, 0, &urigids)
                };
                let inst_ca: smallvec::SmallVec<[TermId; 4]> = ca
                    .into_iter()
                    .map(|a| {
                        if urigids.is_empty() {
                            a
                        } else {
                            semantic_pool::subst_term(&fcu.pool, pt.tid, a, 0, &urigids)
                        }
                    })
                    .collect();
                u_caps.push(TraitGoal::new(
                    TypeRef::from_closed(inst_cs),
                    ct,
                    inst_ca,
                    QueryPhase::Runtime,
                ));
            }
        }
        let qctx = ImplQueryContext::new(&empty_overlay, &empty_named).with_caller_pkg(umeta.pkg);
        let uname = fcu.pool.sym_str(umeta.name).to_string();
        let uspan = fcu
            .decls
            .cold_diag
            .get(udecl.0)
            .map_or(fcu::SourceSpan::DUMMY, |c| c.span);
        let unit = AnalUnit::nominal_layout(udecl);
        let fields = collect_nominal_member_types(fcu, pt.tid, &nh, &urigids);
        for (label, fty) in fields {
            if is_manually_drop_or_maybe_uninit(fcu, exec, fty) {
                continue;
            }
            if crate::sigs::is_type_linear(fcu, fty, 0) {
                let fty_str = crate::type_display::format_term(fcu, fty);
                fcu.diags.emit(
                    unit,
                    umeta.file,
                    uspan,
                    Severity::Error,
                    Some(2104),
                    format!(
                        "union `{uname}` cannot contain {label} of `Linear` type `{fty_str}`; wrap it in `ManuallyDrop`"
                    ),
                );
                continue;
            }
            let mut drop_vis = smallvec::SmallVec::new();
            if type_has_transitive_drop(fcu, pt.tid, fty, &mut drop_vis, 0) {
                let fty_str = crate::type_display::format_term(fcu, fty);
                fcu.diags.emit(
                    unit,
                    umeta.file,
                    uspan,
                    Severity::Error,
                    Some(2104),
                    format!(
                        "union `{uname}` cannot contain {label} of type `{fty_str}` which requires `Drop`; wrap it in `ManuallyDrop`"
                    ),
                );
                continue;
            }
            if let Some(copy_trait) = copy_tr {
                let mut copy_vis = smallvec::SmallVec::new();
                if !type_satisfies_copy_or_clone(
                    &mut pt,
                    exec,
                    &qctx,
                    &u_caps,
                    copy_trait,
                    true,
                    QueryPhase::Runtime,
                    fty,
                    &mut copy_vis,
                    0,
                ) {
                    let fty_str = crate::type_display::format_term(fcu, fty);
                    fcu.diags.emit(
                        unit,
                        umeta.file,
                        uspan,
                        Severity::Error,
                        Some(2104),
                        format!(
                            "union `{uname}` cannot contain non-`Copy` {label} of type `{fty_str}`; wrap it in `ManuallyDrop`"
                        ),
                    );
                }
            }
        }
    }
}

fn is_manually_drop_or_maybe_uninit(fcu: &Fcu, exec: &FcuElabExecutor, ty: fcu::TermId) -> bool {
    use semantic_pool::{NormalFormRole, TermData};
    match fcu.pool.view(ty) {
        TermData::NormalForm { head, .. } => matches!(
            exec.comptime_services.normal_form_role(head),
            Some(NormalFormRole::ManuallyDropStorage | NormalFormRole::MaybeUninitStorage)
        ),
        TermData::Nominal { decl, .. } => {
            if let Some(nh) = fcu.decls.nominals.get(decl.0) {
                let fw = fcu.pool.extra_slice(nh.fields);
                if fw.len() == 2 {
                    return matches!(
                        fcu.pool.view(fcu::TermId(fw[1])),
                        TermData::NormalForm { head, .. }
                            if matches!(
                                exec.comptime_services.normal_form_role(head),
                                Some(
                                    NormalFormRole::ManuallyDropStorage
                                        | NormalFormRole::MaybeUninitStorage
                                )
                            )
                    );
                }
            }
            false
        }
        _ => false,
    }
}

fn collect_nominal_member_types(
    fcu: &Fcu,
    tid: ThreadId,
    nh: &fcu::NominalHeaderData,
    subj_args: &[fcu::TermId],
) -> Vec<(String, fcu::TermId)> {
    use fcu::{DeclKind, SymId, TermId};
    let inst = |raw: TermId| {
        if subj_args.is_empty() {
            raw
        } else {
            semantic_pool::subst_term(&fcu.pool, tid, raw, 0, subj_args)
        }
    };
    let mut out = Vec::new();
    match nh.kind {
        DeclKind::Struct | DeclKind::SyntheticStruct | DeclKind::Union | DeclKind::Newtype => {
            let fw = fcu.pool.extra_slice(nh.fields);
            let mut i = 0;
            while i + 1 < fw.len() {
                let name = fcu.pool.sym_str(SymId(fw[i]));
                let label = if name.is_empty() {
                    format!("field #{}", i / 2)
                } else {
                    format!("field `{name}`")
                };
                out.push((label, inst(TermId(fw[i + 1]))));
                i += 2;
            }
        }
        DeclKind::Enum | DeclKind::SyntheticEnum => {
            let words = fcu.pool.extra_slice(nh.variants);
            if !words.is_empty() {
                let count = words[0] as usize;
                let mut cursor = 1usize;
                for _ in 0..count {
                    if cursor + 3 > words.len() {
                        break;
                    }
                    let vname = fcu.pool.sym_str(SymId(words[cursor])).to_string();
                    let field_count = words[cursor + 2] as usize;
                    cursor += 3;
                    for fi in 0..field_count {
                        if cursor + 2 > words.len() {
                            break;
                        }
                        let fname = fcu.pool.sym_str(SymId(words[cursor]));
                        let fty = inst(TermId(words[cursor + 1]));
                        cursor += 2;
                        let label = if fname.is_empty() {
                            format!("payload #{fi} of variant `{vname}`")
                        } else {
                            format!("field `{fname}` of variant `{vname}`")
                        };
                        out.push((label, fty));
                    }
                }
            }
        }
        _ => {}
    }
    out
}

fn extract_builtin_tuple_nf_elems(
    fcu: &Fcu,
    head: DeclId,
    args: &[fcu::TermId],
) -> Option<smallvec::SmallVec<[fcu::TermId; 8]>> {
    use semantic_pool::TermData;
    let is_tuple = fcu.decls.meta(head).is_some_and(|m| {
        fcu.pool.sym_str(m.name) == "Tuple"
            && fcu
                .protocols
                .builtin_implementation_packages
                .contains(&m.pkg)
    });
    if !is_tuple {
        return None;
    }
    if args.len() == 1 {
        match fcu.pool.view(args[0]) {
            TermData::ValUnit => Some(smallvec::SmallVec::new()),
            TermData::ValListConcat { parts, .. } => Some(parts.into_iter().collect()),
            TermData::ValTuple(xs) => Some(xs.into_iter().collect()),
            TermData::ValNominal { fields, .. } => Some(fields.into_iter().collect()),
            _ => Some(smallvec::SmallVec::from_slice(args)),
        }
    } else {
        Some(smallvec::SmallVec::from_slice(args))
    }
}

fn extract_builtin_array_nf_elem(
    fcu: &Fcu,
    head: DeclId,
    args: &[fcu::TermId],
) -> Option<fcu::TermId> {
    let is_array = fcu.decls.meta(head).is_some_and(|m| {
        fcu.pool.sym_str(m.name) == "Array"
            && fcu
                .protocols
                .builtin_implementation_packages
                .contains(&m.pkg)
    });
    if is_array {
        args.first().copied()
    } else {
        None
    }
}

/// Returns `true` iff `ty` directly implements `Drop` or structurally owns a field / variant
/// payload that implements `Drop` (stopping at raw pointers `*T`, which do not own their target).
fn type_has_transitive_drop(
    fcu: &Fcu,
    tid: ThreadId,
    ty: fcu::TermId,
    visited: &mut smallvec::SmallVec<[fcu::TermId; 16]>,
    depth: u32,
) -> bool {
    use semantic_pool::{Primitive, TermData};
    if depth > 24 || visited.contains(&ty) {
        return false;
    }
    visited.push(ty);
    match fcu.pool.view(ty) {
        TermData::Primitive(Primitive::Continuation) => true,
        TermData::Primitive(_)
        | TermData::Pointer(_)
        | TermData::Function { .. }
        | TermData::PureFunction(_)
        | TermData::UnsafeFunction(_)
        | TermData::AbiFunction { .. }
        | TermData::ComptimeFunction(_)
        | TermData::NormalFormFunction { .. }
        | TermData::DomainMarker(_)
        | TermData::Bound { .. }
        | TermData::Rigid { .. }
        | TermData::Hole { .. } => false,
        TermData::Optional(inner)
        | TermData::Lift(inner)
        | TermData::Computation { result: inner, .. }
        | TermData::DeferredErrorResult { result: inner, .. } => {
            type_has_transitive_drop(fcu, tid, inner, visited, depth + 1)
        }
        TermData::Tuple(elems) => elems
            .iter()
            .any(|&e| type_has_transitive_drop(fcu, tid, e, visited, depth + 1)),
        TermData::Record(fields) => fields
            .iter()
            .any(|&(_, fty)| type_has_transitive_drop(fcu, tid, fty, visited, depth + 1)),
        TermData::ErrorResult { errors, result } => {
            type_has_transitive_drop(fcu, tid, result, visited, depth + 1)
                || errors
                    .iter()
                    .any(|&e| type_has_transitive_drop(fcu, tid, e, visited, depth + 1))
        }
        TermData::Closure { environment, .. } => environment
            .iter()
            .any(|&cap| type_has_transitive_drop(fcu, tid, cap, visited, depth + 1)),
        TermData::Nominal { decl, args } => {
            if fcu.protocols.drop_trait.is_some_and(|dt| {
                fcu.impl_index
                    .lookup_bucket(dt, fcu::TypeHeadKey::nominal(decl))
                    .into_iter()
                    .any(|d| !fcu.decls.is_negative_impl(d))
            }) {
                return true;
            }
            if let Some(nh) = fcu.decls.nominals.get(decl.0) {
                if nh.kind == fcu::DeclKind::Union {
                    return false;
                }
                let members = collect_nominal_member_types(fcu, tid, nh, &args);
                for (_, fty) in members {
                    if type_has_transitive_drop(fcu, tid, fty, visited, depth + 1) {
                        return true;
                    }
                }
            }
            false
        }
        TermData::NormalForm { head, args, .. } => {
            if fcu.protocols.drop_trait.is_some_and(|dt| {
                fcu.impl_index
                    .lookup_bucket(dt, fcu::TypeHeadKey::normal_form(head))
                    .into_iter()
                    .any(|d| !fcu.decls.is_negative_impl(d))
            }) {
                return true;
            }
            if let Some(elem) = extract_builtin_array_nf_elem(fcu, head, &args) {
                return type_has_transitive_drop(fcu, tid, elem, visited, depth + 1);
            }
            if let Some(elems) = extract_builtin_tuple_nf_elems(fcu, head, &args) {
                return elems
                    .iter()
                    .any(|&e| type_has_transitive_drop(fcu, tid, e, visited, depth + 1));
            }
            false
        }
        _ => false,
    }
}

/// Check whether `ty` satisfies `Copy` (when `is_copy_check`) or `Clone` (when `!is_copy_check`)
/// under the enclosing impl's lexical capabilities `lex_caps`.
#[allow(clippy::too_many_arguments)]
fn type_satisfies_copy_or_clone(
    pt: &mut fcu::PerThread<'_>,
    exec: &FcuElabExecutor,
    qctx: &fcu_tyres::ImplQueryContext<'_>,
    lex_caps: &fcu_tyres::CapabilityEnv,
    target_trait: DeclId,
    is_copy_check: bool,
    phase: fcu_tyres::QueryPhase,
    ty: fcu::TermId,
    visited: &mut smallvec::SmallVec<[fcu::TermId; 16]>,
    depth: u32,
) -> bool {
    use fcu::{Sort, TermId, TypeRef};
    use fcu_ptc::{FcuPtcWorld, LocalPtcStack};
    use fcu_tyres::{
        Budget as TyBudget, CapabilityOutcome, FcuPtcAdapter, TraitGoal, discharge_trait_goal,
    };
    use semantic_pool::{Primitive, TermData};

    if depth > 24 || visited.contains(&ty) {
        return true;
    }
    visited.push(ty);

    match pt.fcu.pool.view(ty) {
        TermData::Primitive(Primitive::Continuation) => false,
        TermData::Primitive(_)
        | TermData::Pointer(_)
        | TermData::Function { .. }
        | TermData::PureFunction(_)
        | TermData::UnsafeFunction(_)
        | TermData::AbiFunction { .. }
        | TermData::ComptimeFunction(_)
        | TermData::NormalFormFunction { .. }
        | TermData::DomainMarker(_)
        | TermData::ValUnit
        | TermData::ValBool(_)
        | TermData::ValChar(_)
        | TermData::ValFloat16(_)
        | TermData::ValBFloat16(_)
        | TermData::ValFloat32(_)
        | TermData::ValFloat64(_)
        | TermData::ValInt(_)
        | TermData::ValDecimal(_)
        | TermData::ValBitVec(_)
        | TermData::ValString(_)
        | TermData::ValSymbol(_)
        | TermData::Rigid {
            sort: Sort::ComptimeValue | Sort::Runtime,
            ..
        }
        | TermData::Bound {
            sort: Sort::ComptimeValue | Sort::Runtime,
            ..
        } => true,
        TermData::Optional(inner)
        | TermData::Lift(inner)
        | TermData::Computation { result: inner, .. } => type_satisfies_copy_or_clone(
            pt,
            exec,
            qctx,
            lex_caps,
            target_trait,
            is_copy_check,
            phase,
            inner,
            visited,
            depth + 1,
        ),
        TermData::Tuple(elems) => elems.iter().all(|&e| {
            type_satisfies_copy_or_clone(
                pt,
                exec,
                qctx,
                lex_caps,
                target_trait,
                is_copy_check,
                phase,
                e,
                visited,
                depth + 1,
            )
        }),
        TermData::Record(fields) => fields.iter().all(|&(_, fty)| {
            type_satisfies_copy_or_clone(
                pt,
                exec,
                qctx,
                lex_caps,
                target_trait,
                is_copy_check,
                phase,
                fty,
                visited,
                depth + 1,
            )
        }),
        TermData::ErrorResult { errors, result } => {
            type_satisfies_copy_or_clone(
                pt,
                exec,
                qctx,
                lex_caps,
                target_trait,
                is_copy_check,
                phase,
                result,
                visited,
                depth + 1,
            ) && errors.iter().all(|&e| {
                type_satisfies_copy_or_clone(
                    pt,
                    exec,
                    qctx,
                    lex_caps,
                    target_trait,
                    is_copy_check,
                    phase,
                    e,
                    visited,
                    depth + 1,
                )
            })
        }
        TermData::Closure { environment, .. } => environment.iter().all(|&cap| {
            type_satisfies_copy_or_clone(
                pt,
                exec,
                qctx,
                lex_caps,
                target_trait,
                is_copy_check,
                phase,
                cap,
                visited,
                depth + 1,
            )
        }),
        TermData::ContextualClosure { .. } => false,
        TermData::NormalForm { head, args, .. } => {
            if let Some(elem) = extract_builtin_array_nf_elem(pt.fcu, head, &args) {
                return type_satisfies_copy_or_clone(
                    pt,
                    exec,
                    qctx,
                    lex_caps,
                    target_trait,
                    is_copy_check,
                    phase,
                    elem,
                    visited,
                    depth + 1,
                );
            }
            if let Some(elems) = extract_builtin_tuple_nf_elems(pt.fcu, head, &args) {
                return elems.iter().all(|&e| {
                    type_satisfies_copy_or_clone(
                        pt,
                        exec,
                        qctx,
                        lex_caps,
                        target_trait,
                        is_copy_check,
                        phase,
                        e,
                        visited,
                        depth + 1,
                    )
                });
            }
            let ptc_stack = LocalPtcStack::new();
            let mut world = FcuPtcWorld::new(pt.fcu);
            let mut adapter = FcuPtcAdapter::new(&ptc_stack, &mut world, pt.tid);
            let mut budget = TyBudget::default();
            let goal = TraitGoal::new(
                TypeRef::from_closed(ty),
                target_trait,
                smallvec::SmallVec::new(),
                phase,
            );
            matches!(
                discharge_trait_goal(
                    pt,
                    Some(exec),
                    qctx,
                    lex_caps,
                    &goal,
                    &mut adapter,
                    &mut budget,
                ),
                CapabilityOutcome::Satisfied(_)
            )
        }
        TermData::Nominal { .. }
        | TermData::Rigid {
            sort: Sort::Type, ..
        }
        | TermData::Bound {
            sort: Sort::Type, ..
        }
        | TermData::AssociatedType { .. }
        | TermData::FieldType { .. } => {
            if is_copy_check {
                let mut drop_vis = smallvec::SmallVec::new();
                if type_has_transitive_drop(pt.fcu, pt.tid, ty, &mut drop_vis, 0) {
                    return false;
                }
            }
            let ptc_stack = LocalPtcStack::new();
            let mut world = FcuPtcWorld::new(pt.fcu);
            let mut adapter = FcuPtcAdapter::new(&ptc_stack, &mut world, pt.tid);
            let mut budget = TyBudget::default();
            let goal = TraitGoal::new(
                TypeRef::from_closed(ty),
                target_trait,
                smallvec::SmallVec::new(),
                phase,
            );
            matches!(
                discharge_trait_goal(
                    pt,
                    Some(exec),
                    qctx,
                    lex_caps,
                    &goal,
                    &mut adapter,
                    &mut budget,
                ),
                CapabilityOutcome::Satisfied(_)
            )
        }
        TermData::DeferredErrorResult { .. } | TermData::Hole { .. } => {
            ty == TermId::ANY_TYPE || !is_copy_check
        }
        _ => false,
    }
}

/// Check whether `ty` satisfies `std.sync.Send` or `std.sync.Sync` for compiler-verified
/// structural `derive Send` / `derive Sync` (DR-0014, `docs/traits/declarations.md:58`).
///
/// Raw pointers (`*T`), continuations (`builtin.Continuation`), and contextual closures are
/// unconditionally non-`Send` / non-`Sync`; nominals (such as `Slice<T>`, `Box<T>`, `Rc<T>`,
/// and user structs/enums) and type parameters must discharge `target_trait` via `impl` or
/// lexical `where` capabilities.
#[allow(clippy::too_many_arguments)]
pub(crate) fn type_satisfies_send_or_sync(
    pt: &mut fcu::PerThread<'_>,
    exec: &FcuElabExecutor,
    qctx: &fcu_tyres::ImplQueryContext<'_>,
    lex_caps: &fcu_tyres::CapabilityEnv,
    ptc_stack: &fcu_ptc::LocalPtcStack,
    target_trait: DeclId,
    phase: fcu_tyres::QueryPhase,
    ty: fcu::TermId,
    visited: &mut smallvec::SmallVec<[fcu::TermId; 16]>,
    depth: u32,
) -> bool {
    use fcu::{Sort, TypeRef};
    use fcu_ptc::FcuPtcWorld;
    use fcu_tyres::{
        Budget as TyBudget, CapabilityOutcome, FcuPtcAdapter, TraitGoal, discharge_trait_goal,
    };
    use semantic_pool::{Primitive, TermData};

    if visited.contains(&ty) {
        return true;
    }
    if depth > 24 {
        return false;
    }
    visited.push(ty);

    match pt.fcu.pool.view(ty) {
        TermData::Primitive(Primitive::Continuation)
        | TermData::Pointer(_)
        | TermData::ContextualClosure { .. } => false,
        TermData::Primitive(_)
        | TermData::Function { .. }
        | TermData::PureFunction(_)
        | TermData::UnsafeFunction(_)
        | TermData::AbiFunction { .. }
        | TermData::ComptimeFunction(_)
        | TermData::NormalFormFunction { .. }
        | TermData::DomainMarker(_)
        | TermData::ValUnit
        | TermData::ValBool(_)
        | TermData::ValChar(_)
        | TermData::ValFloat16(_)
        | TermData::ValBFloat16(_)
        | TermData::ValFloat32(_)
        | TermData::ValFloat64(_)
        | TermData::ValInt(_)
        | TermData::ValDecimal(_)
        | TermData::ValBitVec(_)
        | TermData::ValString(_)
        | TermData::ValSymbol(_)
        | TermData::Rigid {
            sort: Sort::ComptimeValue | Sort::Runtime,
            ..
        }
        | TermData::Bound {
            sort: Sort::ComptimeValue | Sort::Runtime,
            ..
        } => true,
        TermData::Optional(inner)
        | TermData::Lift(inner)
        | TermData::Computation { result: inner, .. }
        | TermData::RefinedCallback { base: inner, .. }
        | TermData::RefinedTrait { base: inner, .. } => type_satisfies_send_or_sync(
            pt,
            exec,
            qctx,
            lex_caps,
            ptc_stack,
            target_trait,
            phase,
            inner,
            visited,
            depth + 1,
        ),
        TermData::Tuple(elems) => elems.iter().all(|&e| {
            type_satisfies_send_or_sync(
                pt,
                exec,
                qctx,
                lex_caps,
                ptc_stack,
                target_trait,
                phase,
                e,
                visited,
                depth + 1,
            )
        }),
        TermData::Record(fields) => fields.iter().all(|&(_, fty)| {
            type_satisfies_send_or_sync(
                pt,
                exec,
                qctx,
                lex_caps,
                ptc_stack,
                target_trait,
                phase,
                fty,
                visited,
                depth + 1,
            )
        }),
        TermData::ErrorResult { errors, result } => {
            type_satisfies_send_or_sync(
                pt,
                exec,
                qctx,
                lex_caps,
                ptc_stack,
                target_trait,
                phase,
                result,
                visited,
                depth + 1,
            ) && errors.iter().all(|&e| {
                type_satisfies_send_or_sync(
                    pt,
                    exec,
                    qctx,
                    lex_caps,
                    ptc_stack,
                    target_trait,
                    phase,
                    e,
                    visited,
                    depth + 1,
                )
            })
        }
        TermData::Closure { environment, .. } => environment.iter().all(|&cap| {
            type_satisfies_send_or_sync(
                pt,
                exec,
                qctx,
                lex_caps,
                ptc_stack,
                target_trait,
                phase,
                cap,
                visited,
                depth + 1,
            )
        }),
        TermData::NormalForm { head, args, .. } => {
            if let Some(elem) = extract_builtin_array_nf_elem(pt.fcu, head, &args) {
                return type_satisfies_send_or_sync(
                    pt,
                    exec,
                    qctx,
                    lex_caps,
                    ptc_stack,
                    target_trait,
                    phase,
                    elem,
                    visited,
                    depth + 1,
                );
            }
            if let Some(elems) = extract_builtin_tuple_nf_elems(pt.fcu, head, &args) {
                return elems.iter().all(|&e| {
                    type_satisfies_send_or_sync(
                        pt,
                        exec,
                        qctx,
                        lex_caps,
                        ptc_stack,
                        target_trait,
                        phase,
                        e,
                        visited,
                        depth + 1,
                    )
                });
            }
            let mut world = FcuPtcWorld::new(pt.fcu);
            let mut adapter = FcuPtcAdapter::new(ptc_stack, &mut world, pt.tid);
            let mut budget = TyBudget::default();
            let goal = TraitGoal::new(
                TypeRef::from_closed(ty),
                target_trait,
                smallvec::SmallVec::new(),
                phase,
            );
            matches!(
                discharge_trait_goal(
                    pt,
                    Some(exec),
                    qctx,
                    lex_caps,
                    &goal,
                    &mut adapter,
                    &mut budget,
                ),
                CapabilityOutcome::Satisfied(_)
            )
        }
        TermData::Nominal { .. }
        | TermData::Rigid {
            sort: Sort::Type, ..
        }
        | TermData::Bound {
            sort: Sort::Type, ..
        }
        | TermData::AssociatedType { .. }
        | TermData::FieldType { .. } => {
            let mut world = FcuPtcWorld::new(pt.fcu);
            let mut adapter = FcuPtcAdapter::new(ptc_stack, &mut world, pt.tid);
            let mut budget = TyBudget::default();
            let goal = TraitGoal::new(
                TypeRef::from_closed(ty),
                target_trait,
                smallvec::SmallVec::new(),
                phase,
            );
            matches!(
                discharge_trait_goal(
                    pt,
                    Some(exec),
                    qctx,
                    lex_caps,
                    &goal,
                    &mut adapter,
                    &mut budget,
                ),
                CapabilityOutcome::Satisfied(_)
            )
        }
        _ => false,
    }
}

fn item_fn_sig(item: &crate::hir_repr::OwnedItem) -> Option<&crate::hir_repr::OwnedFnSig> {
    match &item.kind {
        crate::hir_repr::OwnedItemKind::Fn(sig, _)
        | crate::hir_repr::OwnedItemKind::FnDeclaration(sig)
        | crate::hir_repr::OwnedItemKind::Case(sig, _) => Some(sig),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum CanonCmpOp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

impl CanonCmpOp {
    fn flip(self) -> Self {
        match self {
            Self::Eq => Self::Eq,
            Self::Ne => Self::Ne,
            Self::Lt => Self::Gt,
            Self::Le => Self::Ge,
            Self::Gt => Self::Lt,
            Self::Ge => Self::Le,
        }
    }

    fn negate(self) -> Self {
        match self {
            Self::Eq => Self::Ne,
            Self::Ne => Self::Eq,
            Self::Lt => Self::Ge,
            Self::Le => Self::Gt,
            Self::Gt => Self::Le,
            Self::Ge => Self::Lt,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum CanonReq {
    Param(usize),
    ClauseParam(usize),
    OuterClauseParam(u32, u32),
    Def(u32),
    DefKey(u32, u32),
    Int(i128),
    Bool(bool),
    Null,
    Ident(String),
    Deref(Box<CanonReq>),
    Ref(Box<CanonReq>),
    Cell(Box<CanonReq>),
    Reach(Box<CanonReq>),
    RefCell(Box<CanonReq>, Option<Box<CanonReq>>),
    Cast(Box<CanonReq>, Box<CanonReq>),
    CallView(Box<CanonReq>),
    Old(Box<CanonReq>),
    Proj(Box<CanonReq>, String),
    Index(Box<CanonReq>, Vec<CanonReq>),
    Not(Box<CanonReq>),
    Neg(Box<CanonReq>),
    Cmp(CanonCmpOp, Box<CanonReq>, Box<CanonReq>),
    And(Box<CanonReq>, Box<CanonReq>),
    Or(Box<CanonReq>, Box<CanonReq>),
    Arith(u8, Box<CanonReq>, Box<CanonReq>),
    Call(Box<CanonReq>, Vec<CanonReq>),
    // An opaque expression ID is meaningful only within its source file.
    Opaque(u16, u32, u32),
}

fn parse_req_int_lit(s: &str) -> Option<i128> {
    let cleaned: String = s.chars().filter(|&c| c != '_').collect();
    if let Some(hex) = cleaned
        .strip_prefix("0x")
        .or_else(|| cleaned.strip_prefix("0X"))
    {
        i128::from_str_radix(hex, 16).ok()
    } else if let Some(bin) = cleaned
        .strip_prefix("0b")
        .or_else(|| cleaned.strip_prefix("0B"))
    {
        i128::from_str_radix(bin, 2).ok()
    } else if let Some(oct) = cleaned
        .strip_prefix("0o")
        .or_else(|| cleaned.strip_prefix("0O"))
    {
        i128::from_str_radix(oct, 8).ok()
    } else {
        cleaned.parse::<i128>().ok()
    }
}

fn req_expr_mentions_runtime_param_or_lit(
    file: &crate::hir_repr::OwnedFileHir,
    expr_id: crate::hir_repr::OwnedExprId,
    param_names: &[&str],
    depth: u32,
) -> bool {
    use crate::hir_repr::{OwnedArg, OwnedExprKind, OwnedLit};
    if expr_id.is_none() || depth > 32 {
        return false;
    }
    match &file.expr(expr_id).kind {
        OwnedExprKind::SelfValue => param_names.contains(&"self"),
        OwnedExprKind::UnresolvedIdent(n)
        | OwnedExprKind::ResolvedLocal(n, _)
        | OwnedExprKind::ResolvedFnParam(n, _) => param_names.contains(&n.as_str()),
        OwnedExprKind::Path { segments, .. } if segments.len() == 1 => {
            param_names.contains(&segments[0].name.as_str())
        }
        OwnedExprKind::Lit(
            OwnedLit::Integer(_) | OwnedLit::Float(_) | OwnedLit::Bool(_) | OwnedLit::Char(_),
        )
        | OwnedExprKind::Null => true,
        OwnedExprKind::LiteralConversion { literal, .. } => {
            req_expr_mentions_runtime_param_or_lit(file, *literal, param_names, depth + 1)
        }
        OwnedExprKind::Binary(_, l, r) => {
            req_expr_mentions_runtime_param_or_lit(file, *l, param_names, depth + 1)
                || req_expr_mentions_runtime_param_or_lit(file, *r, param_names, depth + 1)
        }
        OwnedExprKind::TakeRefCell { target, range } => {
            req_expr_mentions_runtime_param_or_lit(file, *target, param_names, depth + 1)
                || range.is_some_and(|r| {
                    req_expr_mentions_runtime_param_or_lit(file, r, param_names, depth + 1)
                })
        }
        OwnedExprKind::TakeCell(inner)
        | OwnedExprKind::TakeReach(inner)
        | OwnedExprKind::TakeCallView(inner)
        | OwnedExprKind::TakeOld(inner)
        | OwnedExprKind::Unary(_, inner)
        | OwnedExprKind::Deref(inner)
        | OwnedExprKind::Ref(inner)
        | OwnedExprKind::Projection(inner, _)
        | OwnedExprKind::Cast(inner, _) => {
            req_expr_mentions_runtime_param_or_lit(file, *inner, param_names, depth + 1)
        }
        OwnedExprKind::Application(head, args)
        | OwnedExprKind::ExtendedApplication(head, args)
        | OwnedExprKind::NFApplication(head, args) => {
            req_expr_mentions_runtime_param_or_lit(file, *head, param_names, depth + 1)
                || args.iter().any(|a| {
                    let e = match a {
                        OwnedArg::Positional(e)
                        | OwnedArg::Named(_, e)
                        | OwnedArg::Property(_, e)
                        | OwnedArg::Expand(e)
                        | OwnedArg::Implicit(e)
                        | OwnedArg::PostLambda(e) => *e,
                    };
                    req_expr_mentions_runtime_param_or_lit(file, e, param_names, depth + 1)
                })
        }
        _ => false,
    }
}

fn is_type_level_requires_atom(
    file: &crate::hir_repr::OwnedFileHir,
    expr_id: crate::hir_repr::OwnedExprId,
    param_names: &[&str],
    depth: u32,
) -> bool {
    use crate::hir_repr::{OwnedBinOp, OwnedExprKind, OwnedUnOp};
    if expr_id.is_none() || depth > 32 {
        return false;
    }
    match &file.expr(expr_id).kind {
        OwnedExprKind::TraitBound(..) => true,
        OwnedExprKind::Unary(OwnedUnOp::Not, inner) => {
            is_type_level_requires_atom(file, *inner, param_names, depth + 1)
        }
        OwnedExprKind::Binary(OwnedBinOp::Or, l, r) => {
            is_type_level_requires_atom(file, *l, param_names, depth + 1)
                && is_type_level_requires_atom(file, *r, param_names, depth + 1)
        }
        OwnedExprKind::Binary(OwnedBinOp::Eq | OwnedBinOp::Ne, l, r) => {
            !req_expr_mentions_runtime_param_or_lit(file, *l, param_names, 0)
                && !req_expr_mentions_runtime_param_or_lit(file, *r, param_names, 0)
        }
        OwnedExprKind::Binary(
            OwnedBinOp::Lt(_) | OwnedBinOp::Gt(_) | OwnedBinOp::Le | OwnedBinOp::Ge,
            l,
            r,
        ) => {
            // Comptime layout queries like `Type.size_of(Self) > 0usize` have a `Type.*` head
            // and mention no runtime parameters.
            let has_type_layout_head =
                |eid: crate::hir_repr::OwnedExprId| match &file.expr(eid).kind {
                    OwnedExprKind::Application(h, _) | OwnedExprKind::ExtendedApplication(h, _) => {
                        matches!(
                            &file.expr(*h).kind,
                            OwnedExprKind::Projection(_, name)
                                if matches!(
                                    name.as_str(),
                                    "size_of" | "align_of" | "stride_of" | "bit_width_of"
                                )
                        )
                    }
                    _ => false,
                };
            (has_type_layout_head(*l) || has_type_layout_head(*r))
                && !req_expr_mentions_runtime_param_only(file, *l, param_names, 0)
                && !req_expr_mentions_runtime_param_only(file, *r, param_names, 0)
        }
        OwnedExprKind::Application(_, _) | OwnedExprKind::ExtendedApplication(_, _) => {
            !req_expr_mentions_runtime_param_or_lit(file, expr_id, param_names, 0)
        }
        _ => false,
    }
}

fn req_expr_mentions_runtime_param_only(
    file: &crate::hir_repr::OwnedFileHir,
    expr_id: crate::hir_repr::OwnedExprId,
    param_names: &[&str],
    depth: u32,
) -> bool {
    use crate::hir_repr::{OwnedArg, OwnedExprKind};
    if expr_id.is_none() || depth > 32 {
        return false;
    }
    match &file.expr(expr_id).kind {
        OwnedExprKind::SelfValue => param_names.contains(&"self"),
        OwnedExprKind::UnresolvedIdent(n)
        | OwnedExprKind::ResolvedLocal(n, _)
        | OwnedExprKind::ResolvedFnParam(n, _) => param_names.contains(&n.as_str()),
        OwnedExprKind::Path { segments, .. } if segments.len() == 1 => {
            param_names.contains(&segments[0].name.as_str())
        }
        OwnedExprKind::Binary(_, l, r) => {
            req_expr_mentions_runtime_param_only(file, *l, param_names, depth + 1)
                || req_expr_mentions_runtime_param_only(file, *r, param_names, depth + 1)
        }
        OwnedExprKind::TakeRefCell { target, range } => {
            req_expr_mentions_runtime_param_only(file, *target, param_names, depth + 1)
                || range.is_some_and(|r| {
                    req_expr_mentions_runtime_param_only(file, r, param_names, depth + 1)
                })
        }
        OwnedExprKind::TakeCell(inner)
        | OwnedExprKind::TakeReach(inner)
        | OwnedExprKind::TakeCallView(inner)
        | OwnedExprKind::TakeOld(inner)
        | OwnedExprKind::Unary(_, inner)
        | OwnedExprKind::Deref(inner)
        | OwnedExprKind::Ref(inner)
        | OwnedExprKind::Projection(inner, _)
        | OwnedExprKind::Cast(inner, _) => {
            req_expr_mentions_runtime_param_only(file, *inner, param_names, depth + 1)
        }
        OwnedExprKind::Application(head, args)
        | OwnedExprKind::ExtendedApplication(head, args)
        | OwnedExprKind::NFApplication(head, args) => {
            req_expr_mentions_runtime_param_only(file, *head, param_names, depth + 1)
                || args.iter().any(|a| {
                    let e = match a {
                        OwnedArg::Positional(e)
                        | OwnedArg::Named(_, e)
                        | OwnedArg::Property(_, e)
                        | OwnedArg::Expand(e)
                        | OwnedArg::Implicit(e)
                        | OwnedArg::PostLambda(e) => *e,
                    };
                    req_expr_mentions_runtime_param_only(file, e, param_names, depth + 1)
                })
        }
        _ => false,
    }
}

struct ContractScope<'a> {
    params: &'a [&'a str],
    clauses: &'a [crate::hir_repr::OwnedClauseParam],
}

fn canonicalize_req_expr(
    file: &crate::hir_repr::OwnedFileHir,
    expr_id: crate::hir_repr::OwnedExprId,
    scope: &ContractScope<'_>,
    depth: u32,
) -> CanonReq {
    use crate::hir_repr::{OwnedArg, OwnedBinOp, OwnedExprKind, OwnedLit, OwnedUnOp};
    if expr_id.is_none() || depth > 32 {
        return CanonReq::Opaque(file.pkg.0, file.file_id.0, expr_id.0);
    }
    match &file.expr(expr_id).kind {
        OwnedExprKind::SelfValue => scope
            .params
            .iter()
            .position(|&p| p == "self")
            .map_or_else(|| CanonReq::Ident("self".to_string()), CanonReq::Param),
        OwnedExprKind::UnresolvedIdent(n)
        | OwnedExprKind::ResolvedLocal(n, _)
        | OwnedExprKind::ResolvedFnParam(n, _) => scope
            .params
            .iter()
            .position(|&p| p == n.as_str())
            .map_or_else(|| CanonReq::Ident(n.clone()), CanonReq::Param),
        // A clause's definition index is local to the package. Compare
        // method parameters by binder slot, retaining the full identity
        // of an enclosing binder that does not belong to this signature.
        OwnedExprKind::ResolvedClauseParam(_, def) => scope
            .clauses
            .iter()
            .position(|p| p.def_id == Some(*def))
            .map_or(
                CanonReq::OuterClauseParam(def.0, def.1),
                CanonReq::ClauseParam,
            ),
        OwnedExprKind::ResolvedDef { def_id, .. } => file
            .def_to_decl
            .get(def_id)
            .map_or(CanonReq::DefKey(def_id.0, def_id.1), |d| CanonReq::Def(d.0)),
        OwnedExprKind::Path { segments, res } => {
            if let Some(def_id) = res
                && segments.iter().all(|s| s.args.is_empty())
            {
                file.def_to_decl
                    .get(def_id)
                    .map_or(CanonReq::DefKey(def_id.0, def_id.1), |d| CanonReq::Def(d.0))
            } else if segments.len() == 1 && segments[0].args.is_empty() {
                let n = &segments[0].name;
                scope
                    .params
                    .iter()
                    .position(|&p| p == n.as_str())
                    .map_or_else(|| CanonReq::Ident(n.clone()), CanonReq::Param)
            } else {
                CanonReq::Opaque(file.pkg.0, file.file_id.0, expr_id.0)
            }
        }
        // A projected view belongs to its formal receiver, even when the
        // implementation renames the argument or comes from another file.
        // Keep the projection kind and any explicit range in its identity.
        OwnedExprKind::TakeCell(inner) => CanonReq::Cell(Box::new(canonicalize_req_expr(
            file,
            *inner,
            scope,
            depth + 1,
        ))),
        OwnedExprKind::TakeReach(inner) => CanonReq::Reach(Box::new(canonicalize_req_expr(
            file,
            *inner,
            scope,
            depth + 1,
        ))),
        OwnedExprKind::TakeRefCell { target, range } => CanonReq::RefCell(
            Box::new(canonicalize_req_expr(file, *target, scope, depth + 1)),
            range.map(|e| Box::new(canonicalize_req_expr(file, e, scope, depth + 1))),
        ),
        // A cast can select a trait view or change a value's domain. Both
        // operands belong to the contract. Unsupported subexpressions retain
        // their file-local opaque identities through the recursive comparison.
        OwnedExprKind::Cast(value, target) => CanonReq::Cast(
            Box::new(canonicalize_req_expr(file, *value, scope, depth + 1)),
            Box::new(canonicalize_req_expr(file, *target, scope, depth + 1)),
        ),
        OwnedExprKind::TakeCallView(inner) => CanonReq::CallView(Box::new(canonicalize_req_expr(
            file,
            *inner,
            scope,
            depth + 1,
        ))),
        OwnedExprKind::TakeOld(inner) => CanonReq::Old(Box::new(canonicalize_req_expr(
            file,
            *inner,
            scope,
            depth + 1,
        ))),
        OwnedExprKind::Ref(inner) => CanonReq::Ref(Box::new(canonicalize_req_expr(
            file,
            *inner,
            scope,
            depth + 1,
        ))),
        OwnedExprKind::Index(base, args) => {
            let cargs = args
                .iter()
                .map(|a| {
                    let e = match a {
                        OwnedArg::Positional(e)
                        | OwnedArg::Named(_, e)
                        | OwnedArg::Property(_, e)
                        | OwnedArg::Expand(e)
                        | OwnedArg::Implicit(e)
                        | OwnedArg::PostLambda(e) => *e,
                    };
                    canonicalize_req_expr(file, e, scope, depth + 1)
                })
                .collect();
            CanonReq::Index(
                Box::new(canonicalize_req_expr(file, *base, scope, depth + 1)),
                cargs,
            )
        }
        OwnedExprKind::Lit(OwnedLit::Integer(s)) => parse_req_int_lit(s).map_or_else(
            || CanonReq::Opaque(file.pkg.0, file.file_id.0, expr_id.0),
            CanonReq::Int,
        ),
        OwnedExprKind::Lit(OwnedLit::Bool(b)) => CanonReq::Bool(*b),
        OwnedExprKind::LiteralConversion { literal, .. } => {
            canonicalize_req_expr(file, *literal, scope, depth + 1)
        }
        OwnedExprKind::Null => CanonReq::Null,
        OwnedExprKind::Deref(inner) => CanonReq::Deref(Box::new(canonicalize_req_expr(
            file,
            *inner,
            scope,
            depth + 1,
        ))),
        OwnedExprKind::Projection(base, field) => CanonReq::Proj(
            Box::new(canonicalize_req_expr(file, *base, scope, depth + 1)),
            field.clone(),
        ),
        OwnedExprKind::Unary(OwnedUnOp::Neg, inner) => {
            match canonicalize_req_expr(file, *inner, scope, depth + 1) {
                CanonReq::Int(v) => v
                    .checked_neg()
                    .map_or_else(|| CanonReq::Neg(Box::new(CanonReq::Int(v))), CanonReq::Int),
                other => CanonReq::Neg(Box::new(other)),
            }
        }
        OwnedExprKind::Unary(OwnedUnOp::Not, inner) => {
            match canonicalize_req_expr(file, *inner, scope, depth + 1) {
                CanonReq::Bool(b) => CanonReq::Bool(!b),
                CanonReq::Not(x) => *x,
                CanonReq::Cmp(op, l, r) => CanonReq::Cmp(op.negate(), l, r),
                other => CanonReq::Not(Box::new(other)),
            }
        }
        OwnedExprKind::Binary(op, l, r) => {
            let cl = canonicalize_req_expr(file, *l, scope, depth + 1);
            let cr = canonicalize_req_expr(file, *r, scope, depth + 1);
            match op {
                OwnedBinOp::And => CanonReq::And(Box::new(cl), Box::new(cr)),
                OwnedBinOp::Or => CanonReq::Or(Box::new(cl), Box::new(cr)),
                OwnedBinOp::Eq
                | OwnedBinOp::Ne
                | OwnedBinOp::Lt(_)
                | OwnedBinOp::Le
                | OwnedBinOp::Gt(_)
                | OwnedBinOp::Ge => {
                    let cmp = match op {
                        OwnedBinOp::Eq => CanonCmpOp::Eq,
                        OwnedBinOp::Ne => CanonCmpOp::Ne,
                        OwnedBinOp::Lt(_) => CanonCmpOp::Lt,
                        OwnedBinOp::Le => CanonCmpOp::Le,
                        OwnedBinOp::Gt(_) => CanonCmpOp::Gt,
                        OwnedBinOp::Ge => CanonCmpOp::Ge,
                        _ => unreachable!(),
                    };
                    // Normalize `Int op NonInt` -> `NonInt flip(op) Int` and sort commutative ops.
                    if matches!(cl, CanonReq::Int(_)) && !matches!(cr, CanonReq::Int(_)) {
                        CanonReq::Cmp(cmp.flip(), Box::new(cr), Box::new(cl))
                    } else if matches!(cmp, CanonCmpOp::Eq | CanonCmpOp::Ne) && cr < cl {
                        CanonReq::Cmp(cmp, Box::new(cr), Box::new(cl))
                    } else {
                        CanonReq::Cmp(cmp, Box::new(cl), Box::new(cr))
                    }
                }
                OwnedBinOp::Add(_) => {
                    if cr < cl {
                        CanonReq::Arith(1, Box::new(cr), Box::new(cl))
                    } else {
                        CanonReq::Arith(1, Box::new(cl), Box::new(cr))
                    }
                }
                OwnedBinOp::Sub(_) => CanonReq::Arith(2, Box::new(cl), Box::new(cr)),
                OwnedBinOp::Mul(_) => {
                    if cr < cl {
                        CanonReq::Arith(3, Box::new(cr), Box::new(cl))
                    } else {
                        CanonReq::Arith(3, Box::new(cl), Box::new(cr))
                    }
                }
                OwnedBinOp::Div(_) => CanonReq::Arith(4, Box::new(cl), Box::new(cr)),
                OwnedBinOp::Rem(_) => CanonReq::Arith(5, Box::new(cl), Box::new(cr)),
                OwnedBinOp::Implies => {
                    CanonReq::Or(Box::new(CanonReq::Not(Box::new(cl))), Box::new(cr))
                }
            }
        }
        OwnedExprKind::Application(head, args)
        | OwnedExprKind::ExtendedApplication(head, args)
        | OwnedExprKind::NFApplication(head, args) => {
            let ch = canonicalize_req_expr(file, *head, scope, depth + 1);
            let cargs = args
                .iter()
                .map(|a| {
                    let e = match a {
                        OwnedArg::Positional(e)
                        | OwnedArg::Named(_, e)
                        | OwnedArg::Property(_, e)
                        | OwnedArg::Expand(e)
                        | OwnedArg::Implicit(e)
                        | OwnedArg::PostLambda(e) => *e,
                    };
                    canonicalize_req_expr(file, e, scope, depth + 1)
                })
                .collect();
            CanonReq::Call(Box::new(ch), cargs)
        }
        _ => CanonReq::Opaque(file.pkg.0, file.file_id.0, expr_id.0),
    }
}

fn collect_runtime_contract_atoms(
    file: &crate::hir_repr::OwnedFileHir,
    fn_sig: &crate::hir_repr::OwnedFnSig,
    collect_ensures: bool,
) -> Vec<CanonReq> {
    use crate::hir_repr::{OwnedBinOp, OwnedClauseConstraintKind, OwnedExprKind};
    let mut param_names: smallvec::SmallVec<[&str; 8]> =
        fn_sig.params.iter().map(|p| p.name.as_str()).collect();
    if collect_ensures && let Some(ref ret_bind) = fn_sig.return_bind {
        param_names.push(ret_bind.as_str());
    }
    let scope = ContractScope {
        params: &param_names,
        clauses: &fn_sig.clause_params,
    };
    let mut out = Vec::new();
    fn split_and(
        file: &crate::hir_repr::OwnedFileHir,
        expr_id: crate::hir_repr::OwnedExprId,
        scope: &ContractScope<'_>,
        out: &mut Vec<CanonReq>,
        depth: u32,
    ) {
        if expr_id.is_none() || depth > 32 {
            return;
        }
        if let OwnedExprKind::Binary(OwnedBinOp::And, l, r) = &file.expr(expr_id).kind {
            split_and(file, *l, scope, out, depth + 1);
            split_and(file, *r, scope, out, depth + 1);
            return;
        }
        if is_type_level_requires_atom(file, expr_id, scope.params, 0) {
            return;
        }
        out.push(canonicalize_req_expr(file, expr_id, scope, 0));
    }
    for c in &fn_sig.clause_constraints {
        match c.kind {
            OwnedClauseConstraintKind::Requires(e) if !collect_ensures => {
                split_and(file, e, &scope, &mut out, 0);
            }
            OwnedClauseConstraintKind::Ensures(e) if collect_ensures => {
                split_and(file, e, &scope, &mut out, 0);
            }
            _ => {}
        }
    }
    out
}

#[derive(Default)]
struct ParamIntBound {
    min: Option<i128>,
    max: Option<i128>,
    neq: smallvec::SmallVec<[i128; 4]>,
}

impl ParamIntBound {
    fn tighten_min(&mut self, v: i128) {
        self.min = Some(self.min.map_or(v, |cur| cur.max(v)));
    }

    fn tighten_max(&mut self, v: i128) {
        self.max = Some(self.max.map_or(v, |cur| cur.min(v)));
    }

    fn is_contradictory(&self) -> bool {
        if let (Some(lo), Some(hi)) = (self.min, self.max) {
            if lo > hi {
                return true;
            }
            if lo == hi && self.neq.contains(&lo) {
                return true;
            }
        }
        false
    }
}

fn canon_req_implied(
    req: &CanonReq,
    trait_atoms: &[CanonReq],
    bounds: &[ParamIntBound],
    rels: &[(usize, CanonCmpOp, usize)],
    contradictory: bool,
) -> bool {
    if contradictory || matches!(req, CanonReq::Bool(true)) {
        return true;
    }
    if trait_atoms.contains(req) {
        return true;
    }
    match req {
        CanonReq::And(a, b) => {
            canon_req_implied(a, trait_atoms, bounds, rels, contradictory)
                && canon_req_implied(b, trait_atoms, bounds, rels, contradictory)
        }
        CanonReq::Or(a, b) => {
            canon_req_implied(a, trait_atoms, bounds, rels, contradictory)
                || canon_req_implied(b, trait_atoms, bounds, rels, contradictory)
        }
        CanonReq::Cmp(op, lhs, rhs) => match (lhs.as_ref(), rhs.as_ref()) {
            (CanonReq::Param(idx), CanonReq::Int(k)) => {
                let Some(b) = bounds.get(*idx) else {
                    return false;
                };
                match op {
                    CanonCmpOp::Ge => b.min.is_some_and(|lo| lo >= *k),
                    CanonCmpOp::Gt => k
                        .checked_add(1)
                        .is_some_and(|k1| b.min.is_some_and(|lo| lo >= k1)),
                    CanonCmpOp::Le => b.max.is_some_and(|hi| hi <= *k),
                    CanonCmpOp::Lt => k
                        .checked_sub(1)
                        .is_some_and(|k1| b.max.is_some_and(|hi| hi <= k1)),
                    CanonCmpOp::Eq => b.min == Some(*k) && b.max == Some(*k),
                    CanonCmpOp::Ne => {
                        b.neq.contains(k)
                            || b.min.is_some_and(|lo| lo > *k)
                            || b.max.is_some_and(|hi| hi < *k)
                    }
                }
            }
            (CanonReq::Param(i), CanonReq::Param(j)) => rels.iter().any(|&(ti, top, tj)| {
                let eff_op = if ti == *i && tj == *j {
                    Some(top)
                } else if ti == *j && tj == *i {
                    Some(top.flip())
                } else {
                    None
                };
                eff_op.is_some_and(|e| match op {
                    CanonCmpOp::Eq => e == CanonCmpOp::Eq,
                    CanonCmpOp::Ne => matches!(e, CanonCmpOp::Ne | CanonCmpOp::Lt | CanonCmpOp::Gt),
                    CanonCmpOp::Lt => e == CanonCmpOp::Lt,
                    CanonCmpOp::Le => matches!(e, CanonCmpOp::Lt | CanonCmpOp::Le | CanonCmpOp::Eq),
                    CanonCmpOp::Gt => e == CanonCmpOp::Gt,
                    CanonCmpOp::Ge => matches!(e, CanonCmpOp::Gt | CanonCmpOp::Ge | CanonCmpOp::Eq),
                })
            }),
            _ => false,
        },
        _ => false,
    }
}

fn atoms_imply_atoms(hypotheses: &[CanonReq], goals: &[CanonReq], var_count: usize) -> bool {
    if goals.is_empty() {
        return true;
    }
    let mut bounds: Vec<ParamIntBound> = (0..var_count).map(|_| ParamIntBound::default()).collect();
    let mut rels: Vec<(usize, CanonCmpOp, usize)> = Vec::new();
    let mut contradictory = false;
    for atom in hypotheses {
        match atom {
            CanonReq::Bool(false) => contradictory = true,
            CanonReq::Cmp(op, lhs, rhs) => match (lhs.as_ref(), rhs.as_ref()) {
                (CanonReq::Param(idx), CanonReq::Int(k)) => {
                    if let Some(b) = bounds.get_mut(*idx) {
                        match op {
                            CanonCmpOp::Ge => b.tighten_min(*k),
                            CanonCmpOp::Gt => {
                                if let Some(k1) = k.checked_add(1) {
                                    b.tighten_min(k1);
                                }
                            }
                            CanonCmpOp::Le => b.tighten_max(*k),
                            CanonCmpOp::Lt => {
                                if let Some(k1) = k.checked_sub(1) {
                                    b.tighten_max(k1);
                                }
                            }
                            CanonCmpOp::Eq => {
                                b.tighten_min(*k);
                                b.tighten_max(*k);
                            }
                            CanonCmpOp::Ne => {
                                if !b.neq.contains(k) {
                                    b.neq.push(*k);
                                }
                            }
                        }
                    }
                }
                (CanonReq::Param(i), CanonReq::Param(j)) => rels.push((*i, *op, *j)),
                _ => {}
            },
            _ => {}
        }
    }
    // One-pass relational bound propagation (e.g. `requires d > 0` + `ensures result >= d` => `result > 0`).
    for _ in 0..2 {
        for &(i, op, j) in &rels {
            if i >= bounds.len() || j >= bounds.len() {
                continue;
            }
            let (i_min, i_max) = (bounds[i].min, bounds[i].max);
            let (j_min, j_max) = (bounds[j].min, bounds[j].max);
            match op {
                CanonCmpOp::Eq => {
                    if let Some(v) = j_min {
                        bounds[i].tighten_min(v);
                    }
                    if let Some(v) = j_max {
                        bounds[i].tighten_max(v);
                    }
                    if let Some(v) = i_min {
                        bounds[j].tighten_min(v);
                    }
                    if let Some(v) = i_max {
                        bounds[j].tighten_max(v);
                    }
                }
                CanonCmpOp::Ge => {
                    if let Some(v) = j_min {
                        bounds[i].tighten_min(v);
                    }
                    if let Some(v) = i_max {
                        bounds[j].tighten_max(v);
                    }
                }
                CanonCmpOp::Gt => {
                    if let Some(v) = j_min.and_then(|x| x.checked_add(1)) {
                        bounds[i].tighten_min(v);
                    }
                    if let Some(v) = i_max.and_then(|x| x.checked_sub(1)) {
                        bounds[j].tighten_max(v);
                    }
                }
                CanonCmpOp::Le => {
                    if let Some(v) = j_max {
                        bounds[i].tighten_max(v);
                    }
                    if let Some(v) = i_min {
                        bounds[j].tighten_min(v);
                    }
                }
                CanonCmpOp::Lt => {
                    if let Some(v) = j_max.and_then(|x| x.checked_sub(1)) {
                        bounds[i].tighten_max(v);
                    }
                    if let Some(v) = i_min.and_then(|x| x.checked_add(1)) {
                        bounds[j].tighten_min(v);
                    }
                }
                CanonCmpOp::Ne => {}
            }
        }
    }
    if bounds.iter().any(ParamIntBound::is_contradictory) {
        contradictory = true;
    }
    goals
        .iter()
        .all(|goal| canon_req_implied(goal, hypotheses, &bounds, &rels, contradictory))
}

fn impl_runtime_requires_implied_by_trait(
    im_file: &crate::hir_repr::OwnedFileHir,
    im_sig: &crate::hir_repr::OwnedFnSig,
    tm_file: &crate::hir_repr::OwnedFileHir,
    tm_sig: &crate::hir_repr::OwnedFnSig,
) -> bool {
    let im_atoms = collect_runtime_contract_atoms(im_file, im_sig, false);
    if im_atoms.is_empty() {
        return true;
    }
    let tm_atoms = collect_runtime_contract_atoms(tm_file, tm_sig, false);
    let param_count = im_sig.params.len().max(tm_sig.params.len());
    atoms_imply_atoms(&tm_atoms, &im_atoms, param_count)
}

fn impl_runtime_ensures_implies_trait(
    im_file: &crate::hir_repr::OwnedFileHir,
    im_sig: &crate::hir_repr::OwnedFnSig,
    tm_file: &crate::hir_repr::OwnedFileHir,
    tm_sig: &crate::hir_repr::OwnedFnSig,
) -> bool {
    let tm_ensures = collect_runtime_contract_atoms(tm_file, tm_sig, true);
    if tm_ensures.is_empty() {
        return true;
    }
    let mut hypotheses = collect_runtime_contract_atoms(im_file, im_sig, true);
    // Trait `requires` preconditions hold on every valid call and may be used alongside
    // the impl's `ensures` to imply the trait's `ensures` (e.g. `requires d > 0` + `ensures result >= d`).
    hypotheses.extend(collect_runtime_contract_atoms(tm_file, tm_sig, false));
    let var_count = im_sig.params.len().max(tm_sig.params.len()) + 1;
    atoms_imply_atoms(&hypotheses, &tm_ensures, var_count)
}

#[cfg(test)]
mod tests {
    use super::*;
    use fcu::{
        ContractBoundary, DeclFlags, DeclMeta, ExtraSlice, FileHir, FileHirBacking, FileHirItem,
        FileId, ModuleId, OpenInstanceKey, OptDeclId, SourceSpan, StableDefHash128, TermId,
    };

    #[test]
    fn busy_root_yields_to_ready_work_then_observes_the_owners_failure() {
        use fcu::{ElabError, PerThread};
        use std::sync::{Mutex, mpsc};
        use std::time::Duration;

        let fcu = Fcu::new(2);
        let caller = AnalUnit::const_val(DeclId(1));
        let busy = AnalUnit::const_val(DeclId(2));
        let ready = AnalUnit::const_val(DeclId(3));
        let wave = ClosedWave::new(vec![
            WeightedUnit::new(busy, 2),
            WeightedUnit::new(ready, 1),
        ]);
        let (entered, started) = mpsc::channel();
        let (release, released) = mpsc::channel();
        let (published, done) = mpsc::channel();
        let released = Mutex::new(released);
        let done = Mutex::new(done);
        // Channels establish the order. The timeout only bounds regressions
        // that park on the busy root before starting the independent one.
        let timeout = Duration::from_secs(10);
        std::thread::scope(|scope| {
            let owner = scope.spawn(|| {
                let mut pt = fcu.per_thread(ThreadId(1));
                let result = pt.drive_unit(caller, &|pt: &mut PerThread<'_>, _: AnalUnit| {
                    pt.drive_unit(busy, &|_: &mut PerThread<'_>, _: AnalUnit| {
                        entered.send(()).unwrap();
                        released.lock().unwrap().recv_timeout(timeout).unwrap();
                        Err(ElabError::TransitiveFail)
                    })
                });
                published.send(()).unwrap();
                result
            });

            started.recv_timeout(timeout).unwrap();
            let mut pt = fcu.per_thread(ThreadId::MAIN);
            pt.steal_depth = u16::MAX;
            wave.drain(&mut pt, &|pt: &mut PerThread<'_>, unit: AnalUnit| {
                assert_eq!(unit, ready);
                assert!(pt.fcu.wait_graph.lock().waiting_on[pt.tid.index()].is_none());
                release.send(()).unwrap();
                done.lock().unwrap().recv_timeout(timeout).unwrap();
                Ok(unit.id)
            });
            assert_eq!(owner.join().unwrap(), Err(ElabError::TransitiveFail));
            assert_eq!(pt.stats.units_executed, 1);
            assert_eq!(pt.stats.parks, 0);
            // Publication preceded the retry, so exactly one fast hit proves
            // the failed root was revisited before this lane completed.
            assert_eq!(pt.stats.units_hit_fast, 1);
        });
    }

    #[test]
    fn closed_waves_claim_heavy_roots_first_and_exactly_once() {
        let wave = ClosedWave::new(
            (0..1024)
                .rev()
                .map(|i| {
                    WeightedUnit::new(AnalUnit::decl_sig(DeclId(i)), if i == 7 { 4 } else { 1 })
                })
                .collect(),
        );
        assert_eq!(wave.claim(), Some(AnalUnit::decl_sig(DeclId(7))));
        assert_eq!(wave.claim(), Some(AnalUnit::decl_sig(DeclId(0))));
        let mut ids = std::thread::scope(|scope| {
            let lanes: Vec<_> = (0..8)
                .map(|_| {
                    scope.spawn(|| {
                        std::iter::from_fn(|| wave.claim())
                            .map(|unit| unit.id)
                            .collect::<Vec<_>>()
                    })
                })
                .collect();
            lanes
                .into_iter()
                .flat_map(|lane| lane.join().unwrap())
                .collect::<Vec<_>>()
        });
        ids.sort_unstable();
        assert_eq!(ids, (1..1024).filter(|&i| i != 7).collect::<Vec<_>>());
        assert!(wave.claim().is_none());
    }

    #[test]
    fn estimate_unit_weight_uses_the_decl_that_owns_the_body() {
        let fcu = Fcu::new(1);
        let path_sym = fcu.pool.intern_sym(ThreadId::MAIN, "test.fl");
        let file_id = fcu.hir.add_file(std::sync::Arc::new(FileHir {
            file_id: FileId(0),
            pkg: PackageId(0),
            module: ModuleId(0),
            path: path_sym,
            backing: FileHirBacking::InMemory {
                items: vec![
                    FileHirItem {
                        decl_id: DeclId(0),
                        header_hash: [0u8; 16],
                        body_hash: [0u8; 16],
                        span: SourceSpan::DUMMY,
                        body_weight: 3,
                    },
                    FileHirItem {
                        decl_id: DeclId(1),
                        header_hash: [1u8; 16],
                        body_hash: [1u8; 16],
                        span: SourceSpan::DUMMY,
                        body_weight: 250,
                    },
                ]
                .into_boxed_slice(),
                raw_payload: Box::new([]),
            },
        }));
        let s0 = fcu.pool.intern_sym(ThreadId::MAIN, "tiny");
        let s1 = fcu.pool.intern_sym(ThreadId::MAIN, "heavy_open");
        let d0 = fcu.decls.alloc_static_decl(DeclMeta {
            pkg: PackageId(0),
            kind: DeclKind::Function,
            boundary: ContractBoundary::Public,
            file: file_id,
            module: ModuleId(0),
            flags: DeclFlags::empty(),
            hir_item: 0,
            name: s0,
            parent: OptDeclId::NONE,
            stable_hash: StableDefHash128([0u8; 16]),
        });
        let d1 = fcu.decls.alloc_static_decl(DeclMeta {
            pkg: PackageId(0),
            kind: DeclKind::OpenFn,
            boundary: ContractBoundary::Public,
            file: file_id,
            module: ModuleId(0),
            flags: DeclFlags::empty(),
            hir_item: 1,
            name: s1,
            parent: OptDeclId::NONE,
            stable_hash: StableDefHash128([1u8; 16]),
        });
        assert_eq!(d0, DeclId(0));
        assert_eq!(d1, DeclId(1));

        // Initializers and comptime blocks use declaration IDs directly.
        // A signature for the same owner must not inherit the body weight.
        for unit in [
            AnalUnit::const_val(d1),
            AnalUnit::static_decl(d1),
            AnalUnit::comptime_block(d1),
        ] {
            assert_eq!(estimate_unit_weight(&fcu, unit), 250);
        }
        assert_eq!(estimate_unit_weight(&fcu, AnalUnit::decl_sig(d1)), 1);

        // OpenInstanceId(0) belongs to DeclId(1) (weight 250), NOT DeclId(0) (weight 3)!
        let inst_id = fcu.open_instances.get_or_intern(OpenInstanceKey {
            owner: d1,
            decl_inputs: ExtraSlice::EMPTY,
            ordinary_inputs: ExtraSlice::EMPTY,
            signature: TermId::VOID,
            hole_domains: ExtraSlice::EMPTY,
        });
        assert_eq!(inst_id.0, 0);

        assert_eq!(
            estimate_unit_weight(&fcu, AnalUnit::fn_verify(VerifyKey::Decl(d0))),
            3
        );
        assert_eq!(
            estimate_unit_weight(&fcu, AnalUnit::fn_verify(VerifyKey::Decl(d1))),
            250
        );
        assert_eq!(
            estimate_unit_weight(&fcu, AnalUnit::fn_verify(VerifyKey::Instance(inst_id))),
            250,
            "FnVerify(Instance) must resolve weight via OpenInstanceKey::owner, not raw DeclId(inst_id.0)"
        );
        assert_eq!(
            estimate_unit_weight(&fcu, AnalUnit::open_instance(inst_id)),
            250
        );
        assert_eq!(
            estimate_unit_weight(&fcu, AnalUnit::fn_verify(VerifyKey::DropGlue(TermId::I32))),
            1
        );
    }
}
