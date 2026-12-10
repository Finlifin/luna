//! Layer 1: `Fcu` (Flurry Compilation Unit) — the sole long-lived `Send + Sync`
//! compilation database replacing `nir::program::Package` and monolithic `Checker`
//! (`02-fcu-and-concurrency.md` §2.2 & `04-downstream-no-package.md` §1).

use std::fmt;
use std::time::Duration;

use parking_lot::{Condvar, Mutex};
use semantic_pool::SemanticPool;

use crate::decl_table::DenseDeclTable;
use crate::dep_graph::DepGraph;
use crate::diagnostics::DiagnosticStore;
use crate::handles::{MAX_THREADS, ThreadId};
use crate::per_thread::{PerThread, UnitExecutor};
use crate::scheduler::{WeightedUnit, WorkStealingPool};
use crate::scratch::{ThreadScratch, ThreadStats};
use crate::single_flight::UnitTable;
use crate::summary::SummaryStore;
use crate::tables::{
    BodyStore, BuildConfigTracker, ColdMetaStore, ComptimeMemoTable, FrozenImplIndex,
    FrozenInherentIndex, GlobalRuntimeOrigins, HirStore, ModuleTree, OpenInstanceTable,
    PackageTable, Protocols, RefinementPool,
};
use crate::wait_graph::WaitGraph;

/// Configuration parameters for constructing an `Fcu`.
#[derive(Clone, Copy, Debug)]
pub struct FcuConfig {
    pub num_threads: usize,
    pub track_deps: bool,
    pub body_ir_budget_bytes: usize,
    pub target_pointer_bits: u32,
}

impl Default for FcuConfig {
    fn default() -> Self {
        Self {
            num_threads: 1,
            track_deps: true,
            body_ir_budget_bytes: BodyStore::DEFAULT_BUDGET_BYTES,
            target_pointer_bits: 64,
        }
    }
}

/// Per-field bit layout for a pattern-encoded enum variant (`add: 0b0000000 (rs2: BitVec<5>) ...`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PatternEnumFieldSpec {
    pub name: semantic_pool::SymId,
    pub bit_start: u32,
    pub bit_width: u32,
    pub ty: semantic_pool::TermId,
}

/// Bit-mask/value encoding and field bit ranges for one variant of a pattern-encoded enum.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PatternEnumVariantSpec {
    pub fixed_mask: u128,
    pub fixed_value: u128,
    pub fields: Vec<PatternEnumFieldSpec>,
}

/// Bit-level encoding layout for a fixed-width pattern-encoded enum (`.base_type` / `.width`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PatternEnumLayout {
    pub bit_width: u32,
    pub variants: Vec<PatternEnumVariantSpec>,
}

/// The Flurry Compilation Unit (`Fcu`) — Layer 1 shared compilation database.
///
/// Strictly `Send + Sync` with zero `unsafe impl Sync` hacks and zero global cloning
/// across worker threads.
pub struct Fcu {
    // ── Immutable configuration & metadata ───────────────────────────────────
    pub target_pointer_bits: u32,
    pub protocols: Protocols,
    pub packages: PackageTable,
    pub modules: ModuleTree,
    pub build_config: BuildConfigTracker,

    // ── Per-file / per-package HIR store (NO whole-world hir::Package merge!) ─
    pub hir: HirStore,

    // ── Sharded lock-free-read semantic intern pool (01-semantic-pool.md) ────
    pub pool: SemanticPool,

    // ── Dense declaration catalog (replaces 40+ BTreeMap<OwnerId, _>) ────────
    pub decls: DenseDeclTable,

    // ── Frozen & demand-populated trait / inherent resolution indices ────────
    pub impl_index: FrozenImplIndex,
    pub inherent_index: FrozenInherentIndex,

    // ── Content-addressed specializations & comptime memoization ─────────────
    pub open_instances: OpenInstanceTable,
    pub comptime_memo: ComptimeMemoTable,
    pub runtime_origins: GlobalRuntimeOrigins,
    pub refinements: RefinementPool,
    pub pattern_enums:
        parking_lot::RwLock<rustc_hash::FxHashMap<semantic_pool::DeclId, PatternEnumLayout>>,
    pub param_refinements: parking_lot::RwLock<
        rustc_hash::FxHashMap<(semantic_pool::DeclId, usize), (semantic_pool::FileId, u32)>,
    >,

    // ── Parallel single-flight execution & incremental dependency engine ─────
    pub units: UnitTable,
    pub wait_graph: Mutex<WaitGraph>,
    pub deps: DepGraph,
    pub diags: DiagnosticStore,

    // ── Streaming BodyIr memory controller, verification summaries & cold meta
    pub body_store: BodyStore,
    pub summaries: SummaryStore,
    pub cold_meta: ColdMetaStore,

    // ── Cooperative work-stealing scheduler & per-thread reusable scratches ──
    pub scheduler: WorkStealingPool,
    thread_scratches: Box<[ThreadScratch]>,
}

impl Fcu {
    pub fn new(num_threads: usize) -> Self {
        Self::with_config(FcuConfig {
            num_threads,
            ..FcuConfig::default()
        })
    }

    pub fn with_config(config: FcuConfig) -> Self {
        let num_threads = config.num_threads.clamp(1, MAX_THREADS);
        let mut scratches = Vec::with_capacity(num_threads);
        for _ in 0..num_threads {
            scratches.push(ThreadScratch::new());
        }
        Self {
            target_pointer_bits: config.target_pointer_bits,
            protocols: Protocols::default(),
            packages: PackageTable::new(),
            modules: ModuleTree::new(),
            build_config: BuildConfigTracker::new(),
            hir: HirStore::new(),
            pool: SemanticPool::with_threads(num_threads),
            decls: DenseDeclTable::new(),
            impl_index: FrozenImplIndex::new(),
            inherent_index: FrozenInherentIndex::new(),
            open_instances: OpenInstanceTable::new(),
            comptime_memo: ComptimeMemoTable::new(),
            runtime_origins: GlobalRuntimeOrigins::new(),
            refinements: RefinementPool::new(),
            pattern_enums: parking_lot::RwLock::new(rustc_hash::FxHashMap::default()),
            param_refinements: parking_lot::RwLock::new(rustc_hash::FxHashMap::default()),
            units: UnitTable::new(),
            wait_graph: Mutex::new(WaitGraph::new()),
            deps: DepGraph::new(config.track_deps),
            diags: DiagnosticStore::new(),
            body_store: BodyStore::new(config.body_ir_budget_bytes),
            summaries: SummaryStore::new(),
            cold_meta: ColdMetaStore::new(),
            scheduler: WorkStealingPool::new(num_threads),
            thread_scratches: scratches.into_boxed_slice(),
        }
    }

    #[inline]
    pub fn num_threads(&self) -> usize {
        self.thread_scratches.len()
    }

    #[inline]
    pub fn thread_scratch(&self, tid: ThreadId) -> &ThreadScratch {
        &self.thread_scratches[tid.index()]
    }

    /// Create a `PerThread<'_>` execution handle bound to `tid`.
    #[inline]
    pub fn per_thread(&self, tid: ThreadId) -> PerThread<'_> {
        PerThread::new(self, tid)
    }

    /// Execute a batch of `WeightedUnit` roots across `self.num_threads()` workers in LPT
    /// descending weight order using the **exact same single-flight code path** for
    /// `threads = 1` and `threads = N` (zero divergence!).
    ///
    /// Returns per-thread telemetry stats indexed by `ThreadId(0..num_threads)`.
    pub fn run_units<E: UnitExecutor>(
        &self,
        roots: Vec<WeightedUnit>,
        exec: &E,
    ) -> Vec<ThreadStats> {
        let num_threads = self.num_threads();
        self.scheduler.enqueue_lpt(roots);

        let term = TerminationState {
            mu: Mutex::new((0usize, false)),
            cv: Condvar::new(),
            num_threads,
        };

        if num_threads == 1 {
            let stats = self.run_worker_loop(ThreadId::MAIN, exec, &term);
            return vec![stats];
        }

        let mut all_stats = vec![ThreadStats::default(); num_threads];
        std::thread::scope(|s| {
            let mut handles = Vec::with_capacity(num_threads);
            for tid_raw in 0..num_threads {
                let tid = ThreadId(tid_raw as u16);
                let term_ref = &term;
                let h = std::thread::Builder::new()
                    .name(format!("fcu-worker-{tid_raw}"))
                    .stack_size(16 * 1024 * 1024)
                    .spawn_scoped(s, move || self.run_worker_loop(tid, exec, term_ref))
                    .expect("spawn FCU worker thread");
                handles.push(h);
            }
            for (i, h) in handles.into_iter().enumerate() {
                all_stats[i] = h.join().expect("FCU worker thread panicked");
            }
        });
        all_stats
    }

    fn run_worker_loop<E: UnitExecutor>(
        &self,
        tid: ThreadId,
        exec: &E,
        term: &TerminationState,
    ) -> ThreadStats {
        let mut pt = self.per_thread(tid);

        loop {
            if let Some(unit) = self.scheduler.next_work(tid) {
                let _ = pt.drive_unit(unit, exec);
                continue;
            }

            // Slow-path termination check: only reached when local deque, global LPT queue,
            // and peer steals all appear empty.
            let mut guard = term.mu.lock();
            if guard.1 {
                break;
            }
            if let Some(unit) = self.scheduler.next_work(tid) {
                drop(guard);
                let _ = pt.drive_unit(unit, exec);
                continue;
            }

            guard.0 += 1;
            if guard.0 == term.num_threads && self.scheduler.is_empty() {
                guard.1 = true;
                term.cv.notify_all();
                break;
            }

            let _ = term.cv.wait_for(&mut guard, Duration::from_micros(200));
            if guard.1 {
                break;
            }
            guard.0 -= 1;
        }

        pt.stats
    }
}

struct TerminationState {
    /// `(idle_workers, all_done)`
    mu: Mutex<(usize, bool)>,
    cv: Condvar,
    num_threads: usize,
}

impl fmt::Display for Fcu {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "(fcu (threads {}) (packages {}) (decls {}) (units {}) (summaries {}) (open-instances {}) (live-bodies {}) (dropped-bodies {}) (diagnostics {}))",
            self.num_threads(),
            self.packages.len(),
            self.decls.decl_count(),
            self.units.len(),
            self.summaries.len(),
            self.open_instances.len(),
            self.body_store.live_count(),
            self.body_store.dropped_count(),
            self.diags.sorted_diagnostics().len(),
        )
    }
}

const _: fn() = || {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<Fcu>();
};
