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

/// Variant accepting a pre-configured [`FcuElabExecutor`] (e.g., with registered `NormalFormRole`s
/// or preserved across incremental re-check rounds).
pub fn elaborate_and_check_fcu_with_executor(
    fcu: &Fcu,
    exec: &FcuElabExecutor,
    roots: &[AnalUnit],
    jobs: usize,
) -> ElabReport {
    // Partition into four dependency-ordered parallel waves so EVERY type signature,
    // nominal header, trait/impl header, fn signature, layout, and associated recipe is
    // published and immutable BEFORE `body_wave` (`FnBody` / `FnVerify`) starts —
    // guaranteeing 100% 1T-vs-NT determinism and zero cooperative-stealing false cycles!
    let mut wave_type_headers: Vec<WeightedUnit> = Vec::new();
    let mut wave_nominal_and_fn_sigs: Vec<WeightedUnit> = Vec::new();
    let mut wave_layouts: Vec<WeightedUnit> = Vec::new();
    let mut body_wave: Vec<WeightedUnit> = Vec::new();
    for &unit in roots {
        let wu = WeightedUnit::new(unit, estimate_unit_weight(fcu, unit));
        match unit.kind {
            fcu::AnalUnitKind::PackageAttributes
            | fcu::AnalUnitKind::ModuleExports
            | fcu::AnalUnitKind::AliasDef
            | fcu::AnalUnitKind::TraitHeader
            | fcu::AnalUnitKind::ImplHeader
            | fcu::AnalUnitKind::ImplBucket => wave_type_headers.push(wu),
            fcu::AnalUnitKind::DeclSig => {
                let is_fn_like = fcu.decls.meta(DeclId(unit.id)).is_some_and(|m| {
                    matches!(
                        m.kind,
                        DeclKind::Function | DeclKind::Method | DeclKind::OpenFn | DeclKind::Test
                    )
                });
                if is_fn_like {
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
    let run_wave = |wave: Vec<WeightedUnit>, allow_steal: bool| -> Vec<ThreadStats> {
        if wave.is_empty() {
            return Vec::new();
        }
        if effective_jobs == 1 {
            let mut pt = fcu.per_thread(ThreadId::MAIN);
            let mut sorted = wave;
            sorted.sort_by(|a, b| b.weight.cmp(&a.weight).then_with(|| a.unit.cmp(&b.unit)));
            for wu in sorted {
                let _ = pt.drive_unit(wu.unit, exec);
            }
            vec![pt.stats]
        } else {
            // Bounded N-worker pool using the exact single-flight `drive_unit` path.
            // In `body_wave` (`allow_steal = false`), disable nested cooperative root-stealing
            // while a thread is waiting on an active callee (`steal_depth = u16::MAX`), preventing
            // a worker parked on callee `FnVerify(B)` from stealing caller `FnVerify(A)` onto its
            // own active stack and triggering a false intra-thread `WaitGraph` cycle!
            fcu.scheduler.enqueue_lpt(wave);
            let mut stats = vec![ThreadStats::default(); effective_jobs];
            std::thread::scope(|s| {
                let mut handles = Vec::with_capacity(effective_jobs - 1);
                for raw_tid in 1..effective_jobs {
                    let tid = ThreadId(raw_tid as u16);
                    handles.push(s.spawn(move || {
                        let mut pt = fcu.per_thread(tid);
                        if !allow_steal {
                            pt.steal_depth = u16::MAX;
                        }
                        while let Some(u) = fcu.scheduler.next_work(tid) {
                            let _ = pt.drive_unit(u, exec);
                        }
                        pt.stats
                    }));
                }
                let mut main_pt = fcu.per_thread(ThreadId::MAIN);
                if !allow_steal {
                    main_pt.steal_depth = u16::MAX;
                }
                while let Some(u) = fcu.scheduler.next_work(ThreadId::MAIN) {
                    let _ = main_pt.drive_unit(u, exec);
                }
                stats[0] = main_pt.stats;
                for (i, h) in handles.into_iter().enumerate() {
                    stats[i + 1] = h.join().expect("FCU worker thread panicked");
                }
            });
            stats
        }
    };

    let mut thread_stats: Vec<ThreadStats> = Vec::new();
    for wave in [
        wave_type_headers,
        wave_nominal_and_fn_sigs,
        wave_layouts,
        body_wave,
    ] {
        let wave_stats = run_wave(wave, false);
        if wave_stats.is_empty() {
            continue;
        }
        if thread_stats.is_empty() {
            thread_stats = wave_stats;
        } else {
            for (acc, s) in thread_stats.iter_mut().zip(wave_stats.into_iter()) {
                acc.units_executed += s.units_executed;
                acc.units_hit_fast += s.units_hit_fast;
                acc.steals += s.steals;
                acc.parks += s.parks;
            }
        }
    }

    let diagnostics = fcu.diags.sorted_diagnostics();
    let diagnostics_sexpr = fcu.diags.render_sorted_sexpr();

    ElabReport {
        diagnostics,
        diagnostics_sexpr,
        thread_stats,
        roots_scheduled: roots.len(),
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
            DeclKind::Struct | DeclKind::Enum | DeclKind::Newtype => {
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

fn estimate_unit_weight(fcu: &Fcu, unit: AnalUnit) -> u32 {
    let decl = match unit.kind {
        fcu::AnalUnitKind::FnBody | fcu::AnalUnitKind::FnVerify => DeclId(unit.id),
        _ => return 1,
    };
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
