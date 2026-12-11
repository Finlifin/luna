//! Layer 1: `Fcu` (Flurry Compilation Unit) — the sole long-lived `Send + Sync`
//! compilation database replacing `nir::program::Package` and monolithic `Checker`
//! (`02-fcu-and-concurrency.md` §2.2 & `04-downstream-no-package.md` §1).

use std::fmt;
use std::time::Duration;

use parking_lot::{Condvar, Mutex};
use semantic_pool::{DeclId, SemanticPool, TermId};

use crate::decl_table::DenseDeclTable;
use crate::dep_graph::DepGraph;
use crate::diagnostics::DiagnosticStore;
use crate::handles::{MAX_THREADS, ThreadId, TypeHeadKey};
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

/// Target platform description carried by an [`Fcu`] for `build.target` and layout queries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FcuTargetSpec {
    pub arch: String,
    pub os: String,
    pub pointer_bits: u32,
    pub features: Vec<(String, bool)>,
}

impl FcuTargetSpec {
    pub fn host() -> Self {
        Self {
            arch: Self::normalize_arch(std::env::consts::ARCH),
            os: Self::normalize_os(std::env::consts::OS),
            pointer_bits: usize::BITS,
            features: Vec::new(),
        }
    }

    pub fn normalize_arch(raw: &str) -> String {
        let lower = raw.to_ascii_lowercase();
        match lower.as_str() {
            "x86_64" | "amd64" | "x86-64" => "x86_64".to_string(),
            "x86" | "i386" | "i486" | "i586" | "i686" => "x86".to_string(),
            "aarch64" | "aarch64_be" | "arm64" => "aarch64".to_string(),
            s if s.starts_with("armv") || s.starts_with("thumb") || s == "arm" => "arm".to_string(),
            s if s.starts_with("riscv64") => "riscv64".to_string(),
            s if s.starts_with("riscv32") => "riscv32".to_string(),
            "wasm" | "wasm32" => "wasm32".to_string(),
            "wasm64" => "wasm64".to_string(),
            _ => lower,
        }
    }

    pub fn normalize_os(raw: &str) -> String {
        let lower = raw.to_ascii_lowercase();
        if lower.starts_with("linux") {
            "linux".to_string()
        } else if lower.starts_with("darwin") || lower.starts_with("macos") {
            "macos".to_string()
        } else if lower.starts_with("windows")
            || lower.starts_with("mingw")
            || lower.starts_with("msvc")
            || lower.starts_with("cygwin")
        {
            "windows".to_string()
        } else if lower.starts_with("wasi") {
            "wasi".to_string()
        } else if lower.starts_with("freebsd") {
            "freebsd".to_string()
        } else if lower.starts_with("openbsd") {
            "openbsd".to_string()
        } else if lower.starts_with("netbsd") {
            "netbsd".to_string()
        } else if lower == "unix" || lower == "posix" {
            "unix".to_string()
        } else if lower == "freestanding" || lower == "none" {
            "unknown".to_string()
        } else {
            lower
        }
    }

    pub fn default_pointer_bits_for_arch(arch: &str) -> u32 {
        match arch {
            "x86" | "arm" | "riscv32" | "wasm32" | "mips" | "mipsel" | "powerpc" => 32,
            _ => 64,
        }
    }

    pub fn from_triple(triple: &str) -> Self {
        let mut parts = triple.split('-');
        let raw_arch = parts.next().unwrap_or("");
        let rest: Vec<&str> = parts.collect();
        let arch = if raw_arch.is_empty() {
            Self::normalize_arch(std::env::consts::ARCH)
        } else {
            Self::normalize_arch(raw_arch)
        };
        let mut os = None;
        for part in &rest {
            let norm = Self::normalize_os(part);
            if matches!(
                norm.as_str(),
                "linux" | "macos" | "windows" | "wasi" | "freebsd" | "openbsd" | "netbsd" | "unix"
            ) {
                os = Some(norm);
                break;
            }
        }
        let os = os.unwrap_or_else(|| {
            if matches!(arch.as_str(), "wasm32" | "wasm64") {
                "unknown".to_string()
            } else {
                Self::normalize_os(std::env::consts::OS)
            }
        });
        let pointer_bits = Self::default_pointer_bits_for_arch(&arch);
        Self {
            arch,
            os,
            pointer_bits,
            features: Vec::new(),
        }
    }

    pub fn is_unix(&self) -> bool {
        matches!(
            self.os.as_str(),
            "linux" | "macos" | "freebsd" | "openbsd" | "netbsd" | "unix"
        )
    }

    pub fn is_wasm(&self) -> bool {
        matches!(self.arch.as_str(), "wasm32" | "wasm64")
    }

    pub fn is_wasi(&self) -> bool {
        self.os == "wasi"
    }

    pub fn canonical_llvm_triple(&self) -> String {
        match (self.arch.as_str(), self.os.as_str(), self.pointer_bits) {
            ("wasm32", "wasi", _) => "wasm32-wasip1".to_string(),
            ("wasm64", "wasi", _) => "wasm64-wasip1".to_string(),
            ("wasm32", "unknown", _) => "wasm32-unknown-unknown".to_string(),
            ("wasm64", "unknown", _) => "wasm64-unknown-unknown".to_string(),
            ("x86_64", "windows", _) => "x86_64-pc-windows-gnu".to_string(),
            ("x86", "windows", _) => "i686-pc-windows-gnu".to_string(),
            ("aarch64", "windows", _) => "aarch64-pc-windows-gnullvm".to_string(),
            ("x86_64", "macos", _) => "x86_64-apple-darwin".to_string(),
            ("aarch64", "macos", _) => "aarch64-apple-darwin".to_string(),
            ("x86_64", "linux", _) => "x86_64-unknown-linux-gnu".to_string(),
            ("x86", "linux", _) => "i686-unknown-linux-gnu".to_string(),
            ("aarch64", "linux", _) => "aarch64-unknown-linux-gnu".to_string(),
            ("arm", "linux", _) => "armv7-unknown-linux-gnueabihf".to_string(),
            ("riscv64", "linux", _) => "riscv64-unknown-linux-gnu".to_string(),
            ("riscv32", "linux", _) => "riscv32-unknown-linux-gnu".to_string(),
            ("x86_64", "unix", _) | ("x86_64", "freebsd", _) => {
                "x86_64-unknown-freebsd".to_string()
            }
            ("aarch64", "unix", _) | ("aarch64", "freebsd", _) => {
                "aarch64-unknown-freebsd".to_string()
            }
            ("riscv64", "unix", _) | ("riscv64", "freebsd", _) => {
                "riscv64-unknown-freebsd".to_string()
            }
            ("arm", "unix", _) => "armv7-unknown-freebsd".to_string(),
            ("x86", "unix", _) => "i686-unknown-freebsd".to_string(),
            ("riscv32", "unix", _) => "riscv32-unknown-linux-gnu".to_string(),
            (a, o, _) => format!("{a}-unknown-{o}"),
        }
    }
}

impl Default for FcuTargetSpec {
    fn default() -> Self {
        Self::host()
    }
}

/// Configuration parameters for constructing an `Fcu`.
#[derive(Clone, Debug)]
pub struct FcuConfig {
    pub num_threads: usize,
    pub track_deps: bool,
    pub body_ir_budget_bytes: usize,
    pub target_pointer_bits: u32,
    pub target_arch: String,
    pub target_os: String,
    pub target_features: Vec<(String, bool)>,
}

impl Default for FcuConfig {
    fn default() -> Self {
        let host = FcuTargetSpec::host();
        Self {
            num_threads: 1,
            track_deps: true,
            body_ir_budget_bytes: BodyStore::DEFAULT_BUDGET_BYTES,
            target_pointer_bits: host.pointer_bits,
            target_arch: host.arch,
            target_os: host.os,
            target_features: host.features,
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
    /// Total bit width of this variant (`== PatternEnumLayout.bit_width` for fixed-width enums,
    /// or a positive multiple of `PatternEnumLayout.bit_width` for `.dst true` variable-width enums).
    pub bit_width: u32,
    pub fixed_mask: u128,
    pub fixed_value: u128,
    pub fields: Vec<PatternEnumFieldSpec>,
}

/// Bit-level encoding layout for a pattern-encoded enum (`.base_type` / `.width` / `.dst`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PatternEnumLayout {
    /// Fixed total bit width (when `is_dst == false`) or base element bit width (when `is_dst == true`).
    pub bit_width: u32,
    /// `true` for `.dst true` variable-width cross-element pattern enums (e.g. `Utf8CodePoint`).
    pub is_dst: bool,
    pub variants: Vec<PatternEnumVariantSpec>,
}

impl PatternEnumLayout {
    /// Returns `true` iff the pairwise-disjoint variant bit patterns exhaustively
    /// partition every possible `bit_width`-bit value (`0..2^bit_width`).
    pub fn is_exhaustive(&self) -> bool {
        if self.is_dst || self.bit_width == 0 || self.bit_width > 128 || self.variants.is_empty() {
            return false;
        }
        let width_mask = if self.bit_width >= 128 {
            u128::MAX
        } else {
            (1u128 << self.bit_width) - 1
        };
        let mut total_lo: u128 = 0;
        let mut total_hi: u128 = 0;
        for v in &self.variants {
            let fixed_bits = (v.fixed_mask & width_mask).count_ones();
            if fixed_bits > self.bit_width {
                return false;
            }
            let free_bits = self.bit_width - fixed_bits;
            if free_bits >= 128 {
                total_hi = total_hi.saturating_add(1);
            } else {
                let (next, overflow) = total_lo.overflowing_add(1u128 << free_bits);
                total_lo = next;
                if overflow {
                    total_hi = total_hi.saturating_add(1);
                }
            }
        }
        if self.bit_width == 128 {
            total_hi == 1 && total_lo == 0
        } else {
            total_hi == 0 && total_lo == (1u128 << self.bit_width)
        }
    }
}

/// The Flurry Compilation Unit (`Fcu`) — Layer 1 shared compilation database.
///
/// Strictly `Send + Sync` with zero `unsafe impl Sync` hacks and zero global cloning
/// across worker threads.
pub struct Fcu {
    // ── Immutable configuration & metadata ───────────────────────────────────
    pub target_pointer_bits: u32,
    pub target_arch: String,
    pub target_os: String,
    pub target_features: Vec<(String, bool)>,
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
    /// Native libraries requested at comptime (e.g. via `meta.bindings.link_library` / `StaticLink`).
    pub link_libs: parking_lot::RwLock<Vec<String>>,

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
            target_arch: config.target_arch,
            target_os: config.target_os,
            target_features: config.target_features,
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
            link_libs: parking_lot::RwLock::new(Vec::new()),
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

    /// Record a native link library directive (deduplicated, preserving insertion order).
    pub fn add_link_library(&self, lib: &str) {
        if lib.is_empty() {
            return;
        }
        let mut libs = self.link_libs.write();
        if !libs.iter().any(|l| l == lib) {
            libs.push(lib.to_string());
        }
    }

    /// Resolve the `builtin.OptionCase` implementation for concrete type `ty`, returning
    /// the impl declaration, `option_case_is_some` / `option_case_null` method declarations,
    /// and the monomorphization type arguments for calling those methods.
    pub fn resolve_option_case_impl(&self, ty: TermId) -> Option<OptionCaseResolution> {
        let opt_tr = self.protocols.option_case_trait?;
        if term_has_symbolic_binder_shallow(&self.pool, ty, 0) {
            return None;
        }
        let head = match self.pool.view(ty) {
            semantic_pool::TermData::Nominal { decl, .. } => TypeHeadKey::nominal(decl),
            semantic_pool::TermData::Primitive(p) => TypeHeadKey::primitive(p.fixed_id()?),
            _ => return None,
        };
        let bucket = self.impl_index.lookup_bucket(opt_tr, head);
        if bucket.is_empty() {
            return None;
        }
        for impl_decl in bucket {
            let Some(hdr) = self.decls.impls.get(impl_decl.0) else {
                continue;
            };
            let mut subst = smallvec::SmallVec::<[TermId; 4]>::new();
            if !match_option_case_subject(&self.pool, hdr.subject, ty, &mut subst) {
                continue;
            }
            let method_words = self.pool.extra_slice(hdr.methods);
            let mut is_some_decl = None;
            let mut null_decl = None;
            for &raw_m in method_words {
                let m = DeclId(raw_m);
                if let Some(mm) = self.decls.meta(m) {
                    match self.pool.sym_str(mm.name) {
                        "option_case_is_some" => is_some_decl = Some(m),
                        "option_case_null" => null_decl = Some(m),
                        _ => {}
                    }
                }
            }
            if let (Some(is_some), Some(null_fn)) = (is_some_decl, null_decl) {
                let is_derived = self
                    .decls
                    .meta(is_some)
                    .and_then(|m| m.parent.get())
                    .and_then(|p| self.decls.meta(p))
                    .is_some_and(|pm| pm.kind == crate::decl_table::DeclKind::CodeGenerator);
                let mut type_args = smallvec::SmallVec::<[TermId; 4]>::new();
                if is_derived {
                    type_args.push(ty);
                }
                type_args.extend_from_slice(&subst);
                return Some(OptionCaseResolution {
                    impl_decl,
                    is_some_decl: is_some,
                    null_decl: null_fn,
                    type_args,
                });
            }
        }
        None
    }

    /// Fast query for layout/codegen: returns `true` iff concrete type `ty` implements
    /// `builtin.OptionCase`, authorizing zero-overhead `?ty` niche layout (`size_of(?ty) == size_of(ty)`).
    pub fn has_option_case_impl(&self, ty: TermId) -> bool {
        let Some(opt_tr) = self.protocols.option_case_trait else {
            return false;
        };
        if term_has_symbolic_binder_shallow(&self.pool, ty, 0) {
            return false;
        }
        let head = match self.pool.view(ty) {
            semantic_pool::TermData::Nominal { decl, .. } => TypeHeadKey::nominal(decl),
            semantic_pool::TermData::Primitive(p) => {
                let Some(fid) = p.fixed_id() else {
                    return false;
                };
                TypeHeadKey::primitive(fid)
            }
            _ => return false,
        };
        let bucket = self.impl_index.lookup_bucket(opt_tr, head);
        if bucket.is_empty() {
            return false;
        }
        for impl_decl in bucket {
            if let Some(hdr) = self.decls.impls.get(impl_decl.0) {
                let mut subst = smallvec::SmallVec::<[TermId; 4]>::new();
                if match_option_case_subject(&self.pool, hdr.subject, ty, &mut subst) {
                    return true;
                }
            } else {
                // Impl header not yet published during early phase-1 layout: conservative head match.
                return true;
            }
        }
        false
    }

    #[inline]
    pub fn is_target_unix(&self) -> bool {
        matches!(
            self.target_os.as_str(),
            "linux" | "macos" | "freebsd" | "openbsd" | "netbsd" | "unix"
        )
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

/// Resolved `builtin.OptionCase` implementation methods for a concrete type `T`,
/// authorizing zero-overhead `?T` niche representation (`size_of(?T) == size_of(T)`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OptionCaseResolution {
    pub impl_decl: DeclId,
    pub is_some_decl: DeclId,
    pub null_decl: DeclId,
    pub type_args: smallvec::SmallVec<[TermId; 4]>,
}

fn term_has_symbolic_binder_shallow(pool: &SemanticPool, ty: TermId, depth: usize) -> bool {
    if depth > 12 {
        return false;
    }
    match pool.view(ty) {
        semantic_pool::TermData::Bound { .. }
        | semantic_pool::TermData::Rigid { .. }
        | semantic_pool::TermData::Hole { .. }
        | semantic_pool::TermData::DomainMarker(_) => true,
        semantic_pool::TermData::Nominal { args, .. }
        | semantic_pool::TermData::NormalForm { args, .. } => args
            .into_iter()
            .any(|a| term_has_symbolic_binder_shallow(pool, a, depth + 1)),
        semantic_pool::TermData::Pointer(i)
        | semantic_pool::TermData::Optional(i)
        | semantic_pool::TermData::Lift(i) => {
            term_has_symbolic_binder_shallow(pool, i, depth + 1)
        }
        semantic_pool::TermData::Tuple(es) => es
            .into_iter()
            .any(|e| term_has_symbolic_binder_shallow(pool, e, depth + 1)),
        _ => false,
    }
}

fn match_option_case_subject(
    pool: &SemanticPool,
    pattern: TermId,
    concrete: TermId,
    subst: &mut smallvec::SmallVec<[TermId; 4]>,
) -> bool {
    if pattern == concrete {
        return true;
    }
    match (pool.view(pattern), pool.view(concrete)) {
        (semantic_pool::TermData::Bound { index, .. }, _) => {
            let idx = index as usize;
            if subst.len() <= idx {
                subst.resize(idx + 1, TermId::ANY_TYPE);
            }
            if subst[idx] == TermId::ANY_TYPE {
                subst[idx] = concrete;
                true
            } else {
                subst[idx] == concrete
            }
        }
        (
            semantic_pool::TermData::Nominal {
                decl: pd,
                args: pargs,
            },
            semantic_pool::TermData::Nominal {
                decl: cd,
                args: cargs,
            },
        ) => {
            if pd != cd {
                return false;
            }
            let pv: smallvec::SmallVec<[TermId; 4]> = pargs.into_iter().collect();
            let cv: smallvec::SmallVec<[TermId; 4]> = cargs.into_iter().collect();
            if pv.len() != cv.len() {
                return false;
            }
            pv.iter()
                .zip(cv.iter())
                .all(|(&p, &c)| match_option_case_subject(pool, p, c, subst))
        }
        _ => false,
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
