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
            let mut sorted = wave;
            sorted.sort_by(|a, b| b.weight.cmp(&a.weight).then_with(|| a.unit.cmp(&b.unit)));
            let stats = std::thread::scope(|s| {
                std::thread::Builder::new()
                    .name("fcu-elab-0".to_string())
                    .stack_size(16 * 1024 * 1024)
                    .spawn_scoped(s, move || {
                        let mut pt = fcu.per_thread(ThreadId::MAIN);
                        for wu in sorted {
                            let _ = pt.drive_unit(wu.unit, exec);
                        }
                        pt.stats
                    })
                    .expect("spawn FCU elab worker thread")
                    .join()
                    .expect("FCU worker thread panicked")
            });
            vec![stats]
        } else {
            // Bounded N-worker pool using the exact single-flight `drive_unit` path.
            // In `body_wave` (`allow_steal = false`), disable nested cooperative root-stealing
            // while a thread is waiting on an active callee (`steal_depth = u16::MAX`), preventing
            // a worker parked on callee `FnVerify(B)` from stealing caller `FnVerify(A)` onto its
            // own active stack and triggering a false intra-thread `WaitGraph` cycle!
            fcu.scheduler.enqueue_lpt(wave);
            let mut stats = vec![ThreadStats::default(); effective_jobs];
            std::thread::scope(|s| {
                let mut handles = Vec::with_capacity(effective_jobs);
                for raw_tid in 0..effective_jobs {
                    let tid = ThreadId(raw_tid as u16);
                    let h = std::thread::Builder::new()
                        .name(format!("fcu-elab-{raw_tid}"))
                        .stack_size(16 * 1024 * 1024)
                        .spawn_scoped(s, move || {
                            let mut pt = fcu.per_thread(tid);
                            if !allow_steal {
                                pt.steal_depth = u16::MAX;
                            }
                            while let Some(u) = fcu.scheduler.next_work(tid) {
                                let _ = pt.drive_unit(u, exec);
                            }
                            pt.stats
                        })
                        .expect("spawn FCU elab worker thread");
                    handles.push(h);
                }
                for (i, h) in handles.into_iter().enumerate() {
                    stats[i] = h.join().expect("FCU worker thread panicked");
                }
            });
            stats
        }
    };

    let mut thread_stats: Vec<ThreadStats> = Vec::new();
    let mut drive_wave = |wave| {
        let wave_stats = run_wave(wave, false);
        if wave_stats.is_empty() {
            return;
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
    };

    drive_wave(wave_type_headers);
    drive_wave(wave_nominal_and_fn_sigs);
    drive_wave(wave_layouts);
    verify_trait_impls_and_coherence(fcu, exec, roots);
    drive_wave(body_wave);

    // A factory can publish a method after package roots have been collected.
    // Drive verification even for uncalled methods, just like source functions.
    // Snapshot between waves: a generated body can itself publish more methods.
    let mut roots_scheduled = roots.len();
    let mut scheduled = rustc_hash::FxHashSet::default();
    while !roots.is_empty() {
        let mut methods: Vec<_> = fcu
            .decls
            .synth_methods
            .read()
            .keys()
            .copied()
            .filter(|d| scheduled.insert(*d) && fcu.decls.verify_summaries.get(d.0).is_none())
            .collect();
        if methods.is_empty() {
            break;
        }
        methods.sort_unstable_by_key(|d| d.0);
        roots_scheduled += methods.len();
        drive_wave(
            methods
                .into_iter()
                .map(|decl| {
                    let unit = AnalUnit::fn_verify(VerifyKey::Decl(decl));
                    WeightedUnit::new(unit, estimate_unit_weight(fcu, unit))
                })
                .collect(),
        );
    }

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

/// Eagerly verify trait impl coherence (overlap), supertrait requirements, method signature
/// conformance, and associated value types for all `ImplHeader` roots after header/sig waves.
fn verify_trait_impls_and_coherence(fcu: &Fcu, exec: &FcuElabExecutor, roots: &[AnalUnit]) {
    use fcu::{FileId, Severity, SourceSpan, TermId, TypeRef};
    use fcu_ptc::{FcuPtcWorld, LocalPtcStack};
    use fcu_tyres::{
        Budget as TyBudget, CapabilityEnv, ClauseItem, CoherenceConflict, FcuPtcAdapter,
        ImplQueryContext, LocalImplOverlay, MountedNamedImpls, QueryPhase, TraitGoal,
        check_bucket_coherence, decode_clauses, decode_decl_slice, decode_param_decls,
        discharge_trait_goal,
    };
    use semantic_pool::{Primitive, TermData, TermKey};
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
            let head = fcu_tyres::type_head_key_of_term(&fcu.pool, impl_hdr.subject);
            if checked_buckets.insert((trait_decl, head)) {
                let mut impls = fcu.impl_index.lookup_bucket(trait_decl, head);
                impls.extend(fcu.impl_index.lookup_blankets(trait_decl));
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
                    // Cross-phase consistency check for two-phase traits: shared associated
                    // types defined in both `impl` (Runtime) and `comptime impl` (Comptime)
                    // for the same `(trait, subject, trait_args)` must resolve identically.
                    for i in 0..impls.len() {
                        let Some(ha) = fcu.decls.impls.get(impls[i].0).copied() else {
                            continue;
                        };
                        for &ib in &impls[(i + 1)..] {
                            let Some(hb) = fcu.decls.impls.get(ib.0).copied() else {
                                continue;
                            };
                            if ha.phase == hb.phase
                                || ha.subject != hb.subject
                                || ha.named_impl != hb.named_impl
                            {
                                continue;
                            }
                            let aa = decode_decl_slice(&fcu.pool, ha.assoc_recipes);
                            let ab = decode_decl_slice(&fcu.pool, hb.assoc_recipes);
                            for &da in &aa {
                                let Some(ma) = fcu.decls.meta(da).copied() else {
                                    continue;
                                };
                                for &db in &ab {
                                    let Some(mb) = fcu.decls.meta(db).copied() else {
                                        continue;
                                    };
                                    if ma.name != mb.name {
                                        continue;
                                    }
                                    let Ok(ra) = pt.ensure_trait_assoc(da, exec).copied() else {
                                        continue;
                                    };
                                    let Ok(rb) = pt.ensure_trait_assoc(db, exec).copied() else {
                                        continue;
                                    };
                                    if ra.equation_term != rb.equation_term {
                                        let aname = fcu.pool.sym_str(ma.name).to_string();
                                        let bfile =
                                            fcu.decls.meta(db).map_or(impl_file, |m| m.file);
                                        let bspan = exec
                                            .load_decl_hir(fcu, db)
                                            .map_or(impl_span, |(_, it)| it.span);
                                        fcu.diags.emit(
                                            unit,
                                            bfile,
                                            bspan,
                                            Severity::Error,
                                            Some(2602),
                                            format!(
                                                "associated type `{aname}` disagrees between runtime `impl` and `comptime impl`"
                                            ),
                                        );
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        let Some(trait_hdr) = fcu.decls.traits.get(trait_decl.0).copied() else {
            continue;
        };
        let trait_name = fcu
            .decls
            .meta(trait_decl)
            .map(|m| fcu.pool.sym_str(m.name).to_string())
            .unwrap_or_else(|| format!("trait#{}", trait_decl.0));

        // 2. Supertrait requirement check on concrete trait impl subjects.
        let subject = impl_hdr.subject;
        let is_concrete_subj = subject != TermId::ANY_TYPE
            && !crate::sigs::term_contains_any_marker(&fcu.pool, subject, 0)
            && !matches!(
                fcu.pool.view(subject),
                TermData::Bound { .. } | TermData::Rigid { .. }
            )
            && decode_param_decls(&fcu.pool, impl_hdr.type_params).is_empty();
        if is_concrete_subj && !trait_hdr.super_capabilities.is_empty() {
            let phase = match impl_hdr.phase {
                fcu::ImplPhase::Comptime => QueryPhase::Comptime,
                fcu::ImplPhase::Runtime | fcu::ImplPhase::Both => QueryPhase::Runtime,
            };
            let qctx = ImplQueryContext::new(&empty_overlay, &empty_named);
            let mut lex_caps = CapabilityEnv::new();
            for clause in decode_clauses(&fcu.pool, impl_hdr.clauses) {
                if let ClauseItem::TraitBound {
                    subject: cs,
                    trait_id: ct,
                    trait_args: ca,
                } = clause
                {
                    let ca4: smallvec::SmallVec<[TermId; 4]> = ca.into_iter().collect();
                    lex_caps.push(TraitGoal::new(TypeRef::from_closed(cs), ct, ca4, phase));
                }
            }
            for sup in decode_clauses(&fcu.pool, trait_hdr.super_capabilities) {
                if let ClauseItem::TraitBound {
                    trait_id: super_id,
                    trait_args,
                    ..
                } = sup
                {
                    if super_id == trait_decl {
                        continue;
                    }
                    let super_args_closed = trait_args.iter().all(|&a| {
                        a != TermId::ANY_TYPE
                            && !matches!(
                                fcu.pool.view(a),
                                TermData::Bound { .. } | TermData::Rigid { .. }
                            )
                    });
                    if !super_args_closed {
                        continue;
                    }
                    let ptc_stack = LocalPtcStack::new();
                    let mut world = FcuPtcWorld::new(fcu);
                    let mut adapter = FcuPtcAdapter::new(&ptc_stack, &mut world, pt.tid);
                    let mut budget = TyBudget::default();
                    let ta4: smallvec::SmallVec<[TermId; 4]> = trait_args.into_iter().collect();
                    let goal = TraitGoal::new(TypeRef::from_closed(subject), super_id, ta4, phase);
                    let outcome = discharge_trait_goal(
                        &mut pt,
                        Some(exec),
                        &qctx,
                        &lex_caps,
                        &goal,
                        &mut adapter,
                        &mut budget,
                    );
                    if matches!(outcome, fcu_tyres::CapabilityOutcome::Unsatisfied) {
                        let super_name = fcu
                            .decls
                            .meta(super_id)
                            .map(|m| fcu.pool.sym_str(m.name).to_string())
                            .unwrap_or_else(|| format!("trait#{}", super_id.0));
                        let subj_str = crate::type_display::format_term(fcu, subject);
                        fcu.diags.emit(
                            unit,
                            impl_file,
                            impl_span,
                            Severity::Error,
                            Some(2237),
                            format!(
                                "cannot implement `{trait_name}` for `{subj_str}`: required supertrait `{super_name}` is not implemented"
                            ),
                        );
                    }
                }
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
            if let Some((afile, aitem)) = exec.load_decl_hir(fcu, ad)
                && let crate::hir_repr::OwnedItemKind::Associated(assoc) = &aitem.kind
                && let Some(def_expr) = assoc.default
                && let Some(asig) = fcu
                    .decls
                    .sigs
                    .get(ad.0)
                    .copied()
                    .or_else(|| pt.ensure_decl_sig(ad, exec).ok().copied())
                && asig.sig != TermId::TYPE
                && asig.sig != TermId::ANY_TYPE
            {
                let lit_ty_opt = match &afile.expr(def_expr).kind {
                    crate::hir_repr::OwnedExprKind::Lit(crate::hir_repr::OwnedLit::Bool(_)) => {
                        Some(TermId::BOOL)
                    }
                    crate::hir_repr::OwnedExprKind::Lit(crate::hir_repr::OwnedLit::String(_)) => {
                        Some(TermId::STR)
                    }
                    crate::hir_repr::OwnedExprKind::Lit(crate::hir_repr::OwnedLit::Char(_)) => {
                        Some(TermId::CHAR)
                    }
                    crate::hir_repr::OwnedExprKind::Lit(crate::hir_repr::OwnedLit::Integer(_)) => {
                        Some(TermId::INTEGER)
                    }
                    crate::hir_repr::OwnedExprKind::Lit(crate::hir_repr::OwnedLit::Float(_)) => {
                        Some(TermId::FLOAT)
                    }
                    _ => None,
                };
                if let Some(lt) = lit_ty_opt {
                    let ok = lt == asig.sig
                        || (lt == TermId::INTEGER
                            && matches!(
                                fcu.pool.view(asig.sig),
                                TermData::Primitive(
                                    Primitive::I8
                                        | Primitive::I16
                                        | Primitive::I32
                                        | Primitive::I64
                                        | Primitive::I128
                                        | Primitive::Isize
                                        | Primitive::U8
                                        | Primitive::U16
                                        | Primitive::U32
                                        | Primitive::U64
                                        | Primitive::U128
                                        | Primitive::SizedInt { .. }
                                        | Primitive::Usize
                                        | Primitive::Integer
                                )
                            ))
                        || (lt == TermId::FLOAT
                            && matches!(
                                fcu.pool.view(asig.sig),
                                TermData::Primitive(
                                    Primitive::F16
                                        | Primitive::Bf16
                                        | Primitive::F32
                                        | Primitive::F64
                                        | Primitive::Float
                                )
                            ));
                    if !ok {
                        let exp_s = crate::type_display::format_term(fcu, asig.sig);
                        let got_s = crate::type_display::format_term(fcu, lt);
                        let aname = fcu.pool.sym_str(ameta.name).to_string();
                        fcu.diags.emit(
                            unit,
                            ameta.file,
                            aitem.span,
                            Severity::Error,
                            Some(2202),
                            format!(
                                "type mismatch in associated item `{aname}`: expected `{exp_s}`, found `{got_s}`"
                            ),
                        );
                    }
                }
            }
        }

        // 4. Trait impl method signature conformance (arity, receiver, parameter types, return type).
        let is_derive = exec.load_decl_hir(fcu, impl_decl).is_some_and(|(_, it)| {
            matches!(it.kind, crate::hir_repr::OwnedItemKind::Derive { .. })
        });
        if is_derive {
            continue;
        }
        let trait_members = decode_decl_slice(&fcu.pool, trait_hdr.members);
        let impl_methods = decode_decl_slice(&fcu.pool, impl_hdr.methods);

        fn unwrap_fn_sig(
            pool: &semantic_pool::SemanticPool,
            mut t: TermId,
        ) -> Option<(smallvec::SmallVec<[TermId; 8]>, TermId)> {
            for _ in 0..8 {
                match pool.view(t) {
                    TermData::PureFunction(inner)
                    | TermData::UnsafeFunction(inner)
                    | TermData::ComptimeFunction(inner)
                    | TermData::AbiFunction { inner, .. }
                    | TermData::NormalFormFunction { inner, .. } => t = inner,
                    TermData::Function { params, result, .. } => {
                        return Some((params.iter().map(|p| p.ty).collect(), result));
                    }
                    _ => return None,
                }
            }
            None
        }

        fn subst_trait_self_and_assoc(
            fcu: &Fcu,
            tid: ThreadId,
            term: TermId,
            trait_decl: DeclId,
            subject: TermId,
            assoc_map: &HashMap<fcu::SymId, TermId>,
            depth: u32,
        ) -> TermId {
            if depth > 16 {
                return term;
            }
            match fcu.pool.view(term) {
                TermData::Rigid { decl, .. } if decl == trait_decl => subject,
                TermData::FieldType { subject: fs, field } => {
                    let s2 = subst_trait_self_and_assoc(
                        fcu,
                        tid,
                        fs,
                        trait_decl,
                        subject,
                        assoc_map,
                        depth + 1,
                    );
                    if s2 == subject
                        && let TermData::ValSymbol(sym) = fcu.pool.view(field)
                        && let Some(&bound_ty) = assoc_map.get(&sym)
                    {
                        return bound_ty;
                    }
                    term
                }
                TermData::AssociatedType {
                    member,
                    subject: asubj,
                    ..
                } => {
                    let s2 = subst_trait_self_and_assoc(
                        fcu,
                        tid,
                        asubj,
                        trait_decl,
                        subject,
                        assoc_map,
                        depth + 1,
                    );
                    if s2 == subject
                        && let Some(mmeta) = fcu.decls.meta(member)
                        && let Some(&bound_ty) = assoc_map.get(&mmeta.name)
                    {
                        return bound_ty;
                    }
                    term
                }
                TermData::Pointer(inner) => {
                    let i2 = subst_trait_self_and_assoc(
                        fcu,
                        tid,
                        inner,
                        trait_decl,
                        subject,
                        assoc_map,
                        depth + 1,
                    );
                    if i2 == inner {
                        term
                    } else {
                        fcu.pool.intern_term(tid, &TermKey::Pointer(i2))
                    }
                }
                TermData::Optional(inner) => {
                    let i2 = subst_trait_self_and_assoc(
                        fcu,
                        tid,
                        inner,
                        trait_decl,
                        subject,
                        assoc_map,
                        depth + 1,
                    );
                    if i2 == inner {
                        term
                    } else {
                        fcu.pool.intern_term(tid, &TermKey::Optional(i2))
                    }
                }
                TermData::Tuple(elems) => {
                    let mapped: smallvec::SmallVec<[TermId; 8]> = elems
                        .into_iter()
                        .map(|e| {
                            subst_trait_self_and_assoc(
                                fcu,
                                tid,
                                e,
                                trait_decl,
                                subject,
                                assoc_map,
                                depth + 1,
                            )
                        })
                        .collect();
                    fcu.pool.intern_term(tid, &TermKey::Tuple(&mapped))
                }
                TermData::Nominal { decl, args } => {
                    let mapped: smallvec::SmallVec<[TermId; 8]> = args
                        .into_iter()
                        .map(|a| {
                            subst_trait_self_and_assoc(
                                fcu,
                                tid,
                                a,
                                trait_decl,
                                subject,
                                assoc_map,
                                depth + 1,
                            )
                        })
                        .collect();
                    fcu.pool.intern_term(
                        tid,
                        &TermKey::Nominal {
                            decl,
                            args: &mapped,
                        },
                    )
                }
                TermData::ErrorResult { errors, result } => {
                    let mapped_errs: smallvec::SmallVec<[TermId; 4]> = errors
                        .into_iter()
                        .map(|e| {
                            subst_trait_self_and_assoc(
                                fcu,
                                tid,
                                e,
                                trait_decl,
                                subject,
                                assoc_map,
                                depth + 1,
                            )
                        })
                        .collect();
                    let r2 = subst_trait_self_and_assoc(
                        fcu,
                        tid,
                        result,
                        trait_decl,
                        subject,
                        assoc_map,
                        depth + 1,
                    );
                    fcu.pool.intern_term(
                        tid,
                        &TermKey::ErrorResult {
                            errors: &mapped_errs,
                            result: r2,
                        },
                    )
                }
                TermData::Computation { effects, result } => {
                    let mapped_ops: smallvec::SmallVec<
                        [(DeclId, smallvec::SmallVec<[TermId; 4]>); 4],
                    > = effects
                        .into_iter()
                        .map(|op| {
                            let args2: smallvec::SmallVec<[TermId; 4]> = op
                                .args
                                .iter()
                                .map(|&a| {
                                    subst_trait_self_and_assoc(
                                        fcu,
                                        tid,
                                        a,
                                        trait_decl,
                                        subject,
                                        assoc_map,
                                        depth + 1,
                                    )
                                })
                                .collect();
                            (op.decl, args2)
                        })
                        .collect();
                    let op_refs: smallvec::SmallVec<[semantic_pool::EffectOpRef<'_>; 4]> =
                        mapped_ops
                            .iter()
                            .map(|(decl, args)| semantic_pool::EffectOpRef { decl: *decl, args })
                            .collect();
                    let r2 = subst_trait_self_and_assoc(
                        fcu,
                        tid,
                        result,
                        trait_decl,
                        subject,
                        assoc_map,
                        depth + 1,
                    );
                    fcu.pool.intern_term(
                        tid,
                        &TermKey::Computation {
                            effects: &op_refs,
                            result: r2,
                        },
                    )
                }
                _ => term,
            }
        }

        fn is_strictly_concrete_for_conformance(
            pool: &semantic_pool::SemanticPool,
            t: TermId,
            depth: u32,
        ) -> bool {
            if depth > 12 || t == TermId::ANY_TYPE {
                return false;
            }
            match pool.view(t) {
                TermData::Bound { .. }
                | TermData::Rigid { .. }
                | TermData::Hole { .. }
                | TermData::Lift(_)
                | TermData::NormalForm { .. }
                | TermData::AssociatedType { .. }
                | TermData::FieldType { .. }
                | TermData::ComptimeCall { .. }
                | TermData::DomainMarker(_)
                | TermData::DeferredErrorResult { .. } => false,
                TermData::Pointer(i) | TermData::Optional(i) => {
                    is_strictly_concrete_for_conformance(pool, i, depth + 1)
                }
                TermData::Tuple(es) => es
                    .into_iter()
                    .all(|e| is_strictly_concrete_for_conformance(pool, e, depth + 1)),
                TermData::Nominal { args, .. } => args
                    .into_iter()
                    .all(|a| is_strictly_concrete_for_conformance(pool, a, depth + 1)),
                TermData::ErrorResult { errors, result } => {
                    is_strictly_concrete_for_conformance(pool, result, depth + 1)
                        && errors
                            .into_iter()
                            .all(|e| is_strictly_concrete_for_conformance(pool, e, depth + 1))
                }
                TermData::Computation { effects, result } => {
                    is_strictly_concrete_for_conformance(pool, result, depth + 1)
                        && effects.into_iter().all(|op| {
                            op.args
                                .iter()
                                .all(|&a| is_strictly_concrete_for_conformance(pool, a, depth + 1))
                        })
                }
                TermData::Primitive(_) => true,
                _ => false,
            }
        }

        for &im in &impl_methods {
            let Some(im_meta) = fcu.decls.meta(im) else {
                continue;
            };
            let Some(&tm) = trait_members
                .iter()
                .find(|&&tm| fcu.decls.meta(tm).is_some_and(|m| m.name == im_meta.name))
            else {
                continue;
            };
            let (Some(im_sig), Some(tm_sig)) = (fcu.decls.sigs.get(im.0), fcu.decls.sigs.get(tm.0))
            else {
                continue;
            };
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
            for (pi, (&ip, &tp)) in im_params.iter().zip(tm_params.iter()).enumerate() {
                let exp_p =
                    subst_trait_self_and_assoc(fcu, pt.tid, tp, trait_decl, subject, &assoc_map, 0);
                if is_strictly_concrete_for_conformance(&fcu.pool, exp_p, 0)
                    && is_strictly_concrete_for_conformance(&fcu.pool, ip, 0)
                    && exp_p != ip
                {
                    let exp_s = crate::type_display::format_term(fcu, exp_p);
                    let got_s = crate::type_display::format_term(fcu, ip);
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
            let exp_ret =
                subst_trait_self_and_assoc(fcu, pt.tid, tm_ret, trait_decl, subject, &assoc_map, 0);
            if is_strictly_concrete_for_conformance(&fcu.pool, exp_ret, 0)
                && is_strictly_concrete_for_conformance(&fcu.pool, im_ret, 0)
                && exp_ret != im_ret
            {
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
}
