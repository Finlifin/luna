//! Parallel per-CGU `.flobj`/ThinLTO `.flbc` codegen & incremental linker driver.
//!
//! Wires [`fcu_iir::CguPlan`], [`fcu_iir::CguDiskCache`], and [`fcu_iir::IirToLlvmEmitter`]
//! directly into [`super::llvm_capi_builder::LlvmCapiBuilderSink`] (`libLLVM` via `dlopen`)
//! with ZERO textual `.ll` assembly:
//!
//! - **Cache hits**: read existing `.flobj`/`.flbc` artifacts straight from [`CguDiskCache`]
//!   with zero LLVM work.
//! - **Cache misses**: compile in parallel across up to `jobs` worker threads, each owning an
//!   independent `LLVMContextRef` + `LLVMModuleRef` + `LLVMBuilderRef` + `LLVMTargetMachineRef`
//!   (zero lock contention!), publishing each artifact atomically via [`CguDiskCache::write_atomic`].
//! - **Fast `-O0` & `luna test`**: emit relocatable native `.flobj` objects and reuse cached
//!   library CGUs (including cached shared-library linking for test shards).
//! - **Release `-O2`/`-O3` ThinLTO**: emit `.flbc` bitcode CGUs and link via `lld` with
//!   `--thinlto-jobs=N` and `--thinlto-cache-dir=<cache_dir>/thinlto`.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use fcu::{CguId, Fcu, ModuleId, PackageId};
use fcu_iir::{
    COMPILER_CODEGEN_ABI_VERSION, CguArtifactKind, CguCacheKey, CguDiskCache, CguKind, CguPlan,
    CguPlannerConfig, FrozenCodegenIndex, IirToLlvmEmitter, IirUnit, LtoMode,
    OptimizationLevel as FcuOptLevel, TargetConfig,
};
use flurry_hash::{Sha256, hex_encode};

use super::llvm_capi_builder::{
    LlvmBuilderEngine, LlvmBuilderOptions, LlvmCapiBuilderSink, SharedUnitSymbolIndex,
    bitcode_has_thinlto_summary_and_hash,
};
use super::tools::{
    ArtifactKind, TargetLayout, TargetTripleInfo, Toolchain, memory_bounded_workers,
    release_allocator_pages, validate_artifact_bytes,
};

/// Salt XORed into `CguPlannerConfig::compiler_codegen_abi` for ThinLTO `.flbc` builds so
/// pre-existing summary-less `.flbc` disk cache entries are invalidated cleanly while
/// `-O0`/`-O1` `.flobj` caches remain warm.
pub const THINLTO_SUMMARY_ABI_SALT: u32 = 0x544C_0001;

// ── Configuration & Output Reports ───────────────────────────────────────────

/// Configuration for parallel FCU CGU codegen and native/ThinLTO linking.
#[derive(Clone, Debug)]
pub struct FcuCodegenConfig {
    pub debug: crate::debug_info::DebugOptions,
    pub opt_level: FcuOptLevel,
    pub lto_mode: LtoMode,
    /// Maximum worker threads for parallel CGU compilation and `--thinlto-jobs`.
    /// `0` auto-detects host parallelism bounded by available memory.
    pub jobs: usize,
    pub toolchain: Toolchain,
    /// Optional explicit ThinLTO linker cache directory. Defaults to `<cache_dir>/thinlto`.
    pub thinlto_cache_dir: Option<PathBuf>,
    /// Extra linker arguments (e.g. additional system libraries or `-L` paths).
    pub extra_link_args: Vec<OsString>,
    /// Verify every CGU LLVM module before and after optimization passes.
    pub verify_modules: bool,
    /// Mechanical `bitvec_opt` synthesis & SAT verification policy.
    pub bitvec_opt: fcu_iir::BitVecOptConfig,
}

impl Default for FcuCodegenConfig {
    fn default() -> Self {
        Self::fast_debug(0)
    }
}

impl FcuCodegenConfig {
    /// Fast `-O0` native `.flobj` CGU compilation (no LTO).
    pub fn fast_debug(jobs: usize) -> Self {
        Self {
            opt_level: FcuOptLevel::O0,
            lto_mode: LtoMode::None,
            jobs,
            toolchain: Toolchain::default(),
            thinlto_cache_dir: None,
            extra_link_args: Vec::new(),
            debug: Default::default(),
            verify_modules: true,
            bitvec_opt: fcu_iir::BitVecOptConfig::default(),
        }
    }

    /// Release `-O2`/`-O3` ThinLTO `.flbc` CGU compilation with `lld` ThinLTO cache.
    pub fn release_thinlto(opt_level: FcuOptLevel, jobs: usize) -> Self {
        Self {
            opt_level,
            lto_mode: LtoMode::ThinLto,
            jobs,
            toolchain: Toolchain::default(),
            thinlto_cache_dir: None,
            extra_link_args: Vec::new(),
            debug: Default::default(),
            verify_modules: true,
            bitvec_opt: fcu_iir::BitVecOptConfig::default(),
        }
    }

    /// Fast `-O0` test-suite configuration separating library CGUs from test shards.
    pub fn fast_test(jobs: usize) -> Self {
        Self::fast_debug(jobs)
    }

    pub fn with_toolchain(mut self, toolchain: Toolchain) -> Self {
        self.toolchain = toolchain;
        self
    }

    pub fn with_thinlto_cache_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.thinlto_cache_dir = Some(dir.into());
        self
    }

    pub fn with_extra_link_args(mut self, args: Vec<OsString>) -> Self {
        self.extra_link_args = args;
        self
    }

    /// Build a matching [`CguPlannerConfig`] stamped with the loaded host LLVM target
    /// triple, CPU, attributes, pointer width, and LLVM major version.
    pub fn planner_config(&self, engine: &LlvmBuilderEngine) -> Result<CguPlannerConfig, String> {
        let (target, cpu, attrs) = resolve_target_and_cpu(engine, &self.toolchain)?;
        let lto_mode = if is_cross_unix_target(self.toolchain.target_triple.as_deref()).is_some() {
            LtoMode::None
        } else {
            self.lto_mode
        };
        let compiler_codegen_abi = if lto_mode == LtoMode::ThinLto
            && matches!(self.opt_level, FcuOptLevel::O2 | FcuOptLevel::O3)
        {
            COMPILER_CODEGEN_ABI_VERSION ^ THINLTO_SUMMARY_ABI_SALT
        } else {
            COMPILER_CODEGEN_ABI_VERSION
        };
        Ok(CguPlannerConfig {
            compiler_codegen_abi,
            llvm_major_version: engine.llvm_major_version(),
            target: TargetConfig {
                triple: target.triple,
                cpu: cpu.unwrap_or_else(|| "generic".to_string()),
                attrs: attrs.unwrap_or_default(),
                pointer_bits: target.pointer_bits,
            },
            opt_level: self.opt_level,
            lto_mode,
            ..CguPlannerConfig::default()
        })
    }

    fn effective_jobs(&self, work_items: usize, engine_multithreaded: bool) -> usize {
        if !engine_multithreaded || work_items <= 1 {
            return 1;
        }
        let requested = if self.jobs == 0 {
            std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(4)
        } else {
            self.jobs
        };
        let (hard_cap, per_worker_bytes) = match self.opt_level {
            FcuOptLevel::O0 | FcuOptLevel::O1 => (16usize, 256 * 1024 * 1024),
            FcuOptLevel::O2 | FcuOptLevel::O3 => (8usize, 768 * 1024 * 1024),
        };
        let cpu_cap = requested.min(hard_cap).min(work_items).max(1);
        memory_bounded_workers(cpu_cap, per_worker_bytes, 2 * 1024 * 1024 * 1024)
    }
}

/// Resulting on-disk artifact metadata for one compiled or cached CGU.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompiledCguArtifact {
    pub cgu_id: CguId,
    pub name: String,
    pub kind: CguKind,
    pub artifact_kind: CguArtifactKind,
    pub cache_key: CguCacheKey,
    pub path: PathBuf,
    pub cache_hit: bool,
    pub byte_len: usize,
}

/// Summary report returned by [`compile_cgus_parallel`] and [`build_executable_from_iir`].
#[derive(Clone, Debug)]
pub struct CguCodegenReport {
    pub artifacts: Vec<CompiledCguArtifact>,
    pub cache_hits: usize,
    pub cache_misses: usize,
    pub worker_threads_used: usize,
    pub target: TargetLayout,
    pub opt_level: FcuOptLevel,
    pub lto_mode: LtoMode,
}

impl Default for CguCodegenReport {
    fn default() -> Self {
        Self {
            artifacts: Vec::new(),
            cache_hits: 0,
            cache_misses: 0,
            worker_threads_used: 0,
            target: TargetLayout {
                triple: String::new(),
                data_layout: String::new(),
                pointer_bits: usize::BITS,
            },
            opt_level: FcuOptLevel::O0,
            lto_mode: LtoMode::None,
        }
    }
}

impl CguCodegenReport {
    /// All on-disk `.flobj`/`.flbc` paths in deterministic CGU order.
    pub fn artifact_paths(&self) -> Vec<PathBuf> {
        self.artifacts.iter().map(|a| a.path.clone()).collect()
    }

    /// Only `CguKind::LibraryModule` artifact paths.
    pub fn library_artifact_paths(&self) -> Vec<PathBuf> {
        self.artifacts
            .iter()
            .filter(|a| matches!(a.kind, CguKind::LibraryModule { .. }))
            .map(|a| a.path.clone())
            .collect()
    }

    /// Only `CguKind::TestShard` compiled artifacts.
    pub fn test_shard_artifacts(&self) -> Vec<&CompiledCguArtifact> {
        self.artifacts
            .iter()
            .filter(|a| matches!(a.kind, CguKind::TestShard { .. }))
            .collect()
    }

    pub fn find_by_cgu_name(&self, name: &str) -> Option<&CompiledCguArtifact> {
        self.artifacts.iter().find(|a| a.name == name)
    }

    pub fn find_by_module(&self, pkg: PackageId, module: ModuleId) -> Vec<&CompiledCguArtifact> {
        self.artifacts
            .iter()
            .filter(|a| {
                matches!(
                    a.kind,
                    CguKind::LibraryModule { pkg: p, module: m, .. } if p == pkg && m == module
                )
            })
            .collect()
    }
}

/// Native link target kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkOutputKind {
    Executable,
    SharedLibrary,
}

/// Result of linking a `luna test` suite with cached shared library + per-shard executables.
#[derive(Clone, Debug)]
pub struct TestSuiteLinkResult {
    pub codegen: CguCodegenReport,
    /// Shared library built from `CguKind::LibraryModule` CGUs (reused across test edits).
    pub shared_lib_path: Option<PathBuf>,
    pub shared_lib_reused: bool,
    /// Linked test shard executables (or object paths if no `main` harness was provided).
    pub test_shard_outputs: Vec<(String, PathBuf)>,
}

// ── Target & Linker Resolution Helpers ───────────────────────────────────────

fn validate_target_cpu_for_triple(
    toolchain: &Toolchain,
    triple: &str,
    cpu: &str,
) -> Result<(), String> {
    if cpu.is_empty()
        || !cpu
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_.,+=".contains(&byte))
    {
        return Err(format!("invalid LLVM target CPU '{cpu}'"));
    }
    if cpu == "native" || cpu == "generic" {
        return Ok(());
    }

    use fcu_iir::{FxHashMap, FxHashSet};
    use std::sync::OnceLock;
    static VALID_CPUS_CACHE: OnceLock<Mutex<FxHashMap<(PathBuf, String), FxHashSet<String>>>> =
        OnceLock::new();

    let llc_path = toolchain
        .directory()
        .map(|dir| dir.join("llc"))
        .ok()
        .filter(|p| p.is_file())
        .unwrap_or_else(|| PathBuf::from("llc"));
    let cache = VALID_CPUS_CACHE.get_or_init(|| Mutex::new(FxHashMap::default()));
    let key = (llc_path.clone(), triple.to_owned());

    if let Ok(guard) = cache.lock()
        && let Some(known) = guard.get(&key)
    {
        if !known.is_empty() && !known.contains(cpu) {
            return Err(format!(
                "unknown target CPU '{cpu}' for target triple '{triple}'"
            ));
        }
        return Ok(());
    }

    let mut known = FxHashSet::default();
    if let Ok(output) = Command::new(&llc_path)
        .arg(format!("-mtriple={triple}"))
        .arg("-mcpu=help")
        .output()
    {
        // LLVM prints `Available CPUs for this target:` to stderr (or stdout on some builds).
        for text in [
            String::from_utf8_lossy(&output.stderr),
            String::from_utf8_lossy(&output.stdout),
        ] {
            let mut in_cpus = false;
            for line in text.lines() {
                let trimmed = line.trim();
                if trimmed.starts_with("Available CPUs for this target:") {
                    in_cpus = true;
                    continue;
                }
                if in_cpus {
                    if trimmed.starts_with("Available ") {
                        break;
                    }
                    if let Some(name) = trimmed.split_whitespace().next()
                        && !name.is_empty()
                        && !name.starts_with('-')
                    {
                        known.insert(name.to_owned());
                    }
                }
            }
        }
    }

    let is_invalid = !known.is_empty() && !known.contains(cpu);
    if let Ok(mut guard) = cache.lock() {
        guard.insert(key, known);
    }
    if is_invalid {
        return Err(format!(
            "unknown target CPU '{cpu}' for target triple '{triple}'"
        ));
    }
    Ok(())
}

fn resolve_target_and_cpu(
    engine: &LlvmBuilderEngine,
    toolchain: &Toolchain,
) -> Result<(TargetLayout, Option<String>, Option<String>), String> {
    let triple = match &toolchain.target_triple {
        Some(t) => t.clone(),
        None => engine.default_target_triple()?,
    };
    let layout = engine.probe_layout(&triple)?;

    let (cpu, attrs) = if toolchain.target_triple.is_none()
        && toolchain.target_cpu.is_none()
        && toolchain.target_attrs.is_none()
    {
        (engine.host_cpu_name(), engine.host_cpu_features())
    } else if toolchain.target_cpu.as_deref() == Some("native") && toolchain.target_triple.is_none()
    {
        (
            engine.host_cpu_name(),
            toolchain
                .target_attrs
                .clone()
                .or_else(|| engine.host_cpu_features()),
        )
    } else {
        if let Some(explicit_cpu) = toolchain.target_cpu.as_deref() {
            validate_target_cpu_for_triple(toolchain, &layout.triple, explicit_cpu)?;
        }
        (toolchain.target_cpu.clone(), toolchain.target_attrs.clone())
    };

    Ok((layout, cpu, attrs))
}

fn validate_cached_cgu_bytes(bytes: &[u8], kind: CguArtifactKind) -> Option<usize> {
    if bytes.is_empty() {
        return None;
    }
    match kind {
        CguArtifactKind::Flobj => {
            // Native object header checks (ELF <= 64B, Mach-O <= 32B, Wasm 8B, ar 8B, COFF 20B)
            // only inspect the leading 64 bytes; validate directly from the bytes already read
            // during cache integrity verification (zero second open/read).
            let header_len = bytes.len().min(64);
            validate_artifact_bytes(
                &bytes[..header_len],
                "cached CGU",
                ArtifactKind::NativeObject,
            )
            .ok()?;
            Some(bytes.len())
        }
        CguArtifactKind::Flbc => {
            validate_artifact_bytes(bytes, "cached CGU", ArtifactKind::LlvmBitcode).ok()?;
            if !bitcode_has_thinlto_summary_and_hash(bytes) {
                return None;
            }
            Some(bytes.len())
        }
    }
}

/// Per-invocation isolated object staging directory for cross/Wasm/Windows links so
/// concurrent linker invocations sharing a cache directory never unlink or overwrite each
/// other's staged `.o` files. Automatically cleans up on drop.
struct LinkStagingDir {
    dir: PathBuf,
}

impl LinkStagingDir {
    fn create(cache_dir: &Path, bucket: &str) -> Result<Self, String> {
        static LINK_STAGE_SEQ: AtomicUsize = AtomicUsize::new(0);
        let dir = cache_dir.join(bucket).join(format!(
            "pid-{}-{}",
            std::process::id(),
            LINK_STAGE_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).map_err(|e| {
            format!(
                "cannot create isolated {bucket} staging directory {}: {e}",
                dir.display()
            )
        })?;
        Ok(Self { dir })
    }

    fn stage_objects(
        &self,
        artifacts: &[PathBuf],
        passthrough_exts: &[&str],
        label: &str,
    ) -> Result<Vec<OsString>, String> {
        let mut obj_args = Vec::with_capacity(artifacts.len());
        for (idx, art) in artifacts.iter().enumerate() {
            let ext = art.extension().and_then(|e| e.to_str()).unwrap_or("");
            if passthrough_exts.contains(&ext) {
                obj_args.push(art.as_os_str().to_owned());
            } else {
                let stem = art.file_stem().and_then(|s| s.to_str()).unwrap_or("cgu");
                let staged = self.dir.join(format!("{stem}_{idx}.o"));
                if std::fs::hard_link(art, &staged).is_err() {
                    std::fs::copy(art, &staged).map_err(|e| {
                        format!(
                            "cannot stage {label} object {} -> {}: {e}",
                            art.display(),
                            staged.display()
                        )
                    })?;
                }
                obj_args.push(staged.as_os_str().to_owned());
            }
        }
        Ok(obj_args)
    }
}

impl Drop for LinkStagingDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn has_executable_on_path(program: &str) -> bool {
    let Some(path_env) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path_env).any(|dir| dir.join(program).is_file())
}

pub(crate) fn has_lld_available() -> bool {
    std::env::var_os("LUNA_DISABLE_LLD").is_none() && has_executable_on_path("ld.lld")
}

// ── Parallel Per-CGU Compilation Driver ──────────────────────────────────────

/// Schedule the heaviest modules first, retaining one single-writer result
/// slot per cache miss. Reports and failures are consumed in plan order.
fn compile_misses<T: Send + Sync>(
    misses: &[usize],
    workers: usize,
    cost: impl Fn(usize) -> usize,
    compile: impl Fn(usize) -> Result<T, String> + Sync,
) -> Result<Vec<T>, String> {
    use std::cmp::Reverse;
    use std::sync::OnceLock;

    let mut order: Vec<_> = misses
        .iter()
        .enumerate()
        .map(|(slot, &idx)| (Reverse(cost(idx)), slot))
        .collect();
    order.sort_unstable();
    let results: Vec<_> = (0..misses.len()).map(|_| OnceLock::new()).collect();
    let next = AtomicUsize::new(0);
    let run = || {
        while let Some(&(_, slot)) = order.get(next.fetch_add(1, Ordering::Relaxed)) {
            let outcome = compile(misses[slot]);
            assert!(results[slot].set(outcome).is_ok());
        }
    };
    std::thread::scope(|scope| -> Result<(), String> {
        for worker in 0..workers {
            std::thread::Builder::new()
                .name(format!("fcu-codegen-{worker}"))
                .stack_size(16 * 1024 * 1024)
                .spawn_scoped(scope, &run)
                .map_err(|err| format!("failed to spawn FCU codegen worker: {err}"))?;
        }
        Ok(())
    })?;
    results
        .into_iter()
        .map(|slot| slot.into_inner().expect("missing CGU result"))
        .collect()
}

/// Compile all CGUs in `cgu_plan` using `CguDiskCache` at `cache_dir`.
///
/// - Any CGU whose `(cache_key, artifact_kind)` is already cached and valid on disk is served
///   directly from disk with **zero LLVM invocations**.
/// - All cache misses are compiled in parallel across up to `config.jobs` worker threads, each
///   owning a fresh `LLVMContextRef`, `LLVMModuleRef`, `LLVMBuilderRef`, and
///   `LLVMTargetMachineRef` via [`LlvmCapiBuilderSink::for_cgu`], and atomically published to
///   `CguDiskCache`.
pub fn compile_cgus_parallel(
    fcu: &Fcu,
    all_units: &[IirUnit],
    cgu_plan: &CguPlan,
    cache_dir: &Path,
    config: &FcuCodegenConfig,
) -> Result<CguCodegenReport, String> {
    let _t_cgus = crate::timings::phase("fcu.compile_cgus_parallel");
    fcu_iir::symbol::validate_definitions(all_units)?;
    let engine = LlvmBuilderEngine::load_for_toolchain(&config.toolchain)?;
    let (target, cpu, attrs) = resolve_target_and_cpu(engine, &config.toolchain)?;
    let disk_cache = CguDiskCache::new(cache_dir);

    let debug_plan = config
        .debug
        .enabled()
        .then(|| config.debug.plan(fcu, all_units, cgu_plan));
    let cgu_plan = debug_plan.as_ref().unwrap_or(cgu_plan);
    let total = cgu_plan.cgus.len();
    let mut results: Vec<Option<CompiledCguArtifact>> = vec![None; total];
    let mut misses: Vec<usize> = Vec::new();
    let mut cache_hits = 0usize;

    // 1. Zero-LLVM disk cache lookup pass (parallelized for multi-CGU batches so warm
    // `.flbc` ThinLTO validation and large `.flobj` sets don't serialize on disk I/O).
    let lookup_jobs = if total > 4 {
        config.effective_jobs(total, true)
    } else {
        1
    };
    let lookup_hits = crate::package_cache::parallel_map_ordered(
        &cgu_plan.cgus,
        lookup_jobs,
        |cgu| -> Result<Option<(PathBuf, usize)>, ()> {
            if let Some((cached_path, bytes)) =
                disk_cache.lookup_with_bytes(cgu.cache_key, cgu.artifact_kind)
                && let Some(byte_len) = validate_cached_cgu_bytes(&bytes, cgu.artifact_kind)
            {
                Ok(Some((cached_path, byte_len)))
            } else {
                Ok(None)
            }
        },
    )
    .expect("CGU disk cache lookup never fails");
    for (idx, (cgu, hit)) in cgu_plan.cgus.iter().zip(lookup_hits).enumerate() {
        if let Some((cached_path, byte_len)) = hit {
            results[idx] = Some(CompiledCguArtifact {
                cgu_id: cgu.id,
                name: cgu.name.clone(),
                kind: cgu.kind,
                artifact_kind: cgu.artifact_kind,
                cache_key: cgu.cache_key,
                path: cached_path,
                cache_hit: true,
                byte_len,
            });
            cache_hits += 1;
        } else {
            misses.push(idx);
        }
    }

    let mut cache_misses = misses.len();
    let worker_threads_used = if misses.is_empty() {
        0
    } else {
        config.effective_jobs(misses.len(), engine.is_multithreaded())
    };

    // 2. Parallel per-CGU compilation of all misses (isolated LLVMContext + TargetMachine per thread!).
    if !misses.is_empty() {
        // These two indexes read the frozen program independently. Use at
        // most one extra worker and join it before starting LLVM workers.
        let build_calls = || {
            let _t = crate::timings::phase("fcu.codegen_call_index");
            FrozenCodegenIndex::for_cgus(fcu, all_units, misses.iter().map(|&i| &cgu_plan.cgus[i]))
        };
        let build_symbols = || {
            let _t = crate::timings::phase("fcu.codegen_symbol_index");
            Arc::new(SharedUnitSymbolIndex::build(fcu, all_units))
        };
        let (symbols, calls) = if worker_threads_used > 1 && all_units.len() >= 128 {
            std::thread::scope(|scope| {
                let calls = std::thread::Builder::new()
                    .name("fcu-codegen-index".into())
                    .stack_size(16 * 1024 * 1024)
                    .spawn_scoped(scope, &build_calls);
                let symbols = build_symbols();
                let calls = match calls {
                    Ok(task) => task
                        .join()
                        .unwrap_or_else(|err| std::panic::resume_unwind(err)),
                    Err(_) => build_calls(),
                };
                (symbols, calls)
            })
        } else {
            (build_symbols(), build_calls())
        };
        let compiled = compile_misses(
            &misses,
            worker_threads_used,
            |i| {
                let cgu = &cgu_plan.cgus[i];
                cgu.unit_indices
                    .iter()
                    .chain(&cgu.inline_imports)
                    .map(|&u| all_units[u].inst_count())
                    .sum()
            },
            |i| {
                compile_single_cgu(
                    engine,
                    fcu,
                    all_units,
                    &cgu_plan.cgus[i],
                    &disk_cache,
                    &target,
                    cpu.clone(),
                    attrs.clone(),
                    config,
                    Arc::clone(&symbols),
                    &calls,
                )
            },
        );
        release_allocator_pages();
        for (idx, artifact) in misses.into_iter().zip(compiled?) {
            results[idx] = Some(artifact);
        }
    }

    let mut artifacts: Vec<CompiledCguArtifact> = results
        .into_iter()
        .enumerate()
        .map(|(i, opt)| {
            opt.ok_or_else(|| format!("internal error: CGU index {i} produced no artifact"))
        })
        .collect::<Result<Vec<_>, _>>()?;

    // Link the dedicated, cached pooled-stack continuation runtime CGU (`flurry_cont_rt.flobj`)
    // ONLY when at least one IIR unit uses `EffectAbi::Capturing` or `builtin.Continuation`.
    if super::fcu_continuations::any_unit_uses_capturing_continuations(fcu, all_units) {
        let rt_art = super::fcu_continuations::compile_continuation_runtime_cgu(
            engine,
            &target,
            cpu,
            attrs,
            config.opt_level,
            config.verify_modules,
            &disk_cache,
            CguId(artifacts.len() as u32),
        )?;
        if rt_art.cache_hit {
            cache_hits += 1;
        } else {
            cache_misses += 1;
        }
        artifacts.push(rt_art);
    }

    Ok(CguCodegenReport {
        artifacts,
        cache_hits,
        cache_misses,
        worker_threads_used,
        target,
        opt_level: config.opt_level,
        lto_mode: config.lto_mode,
    })
}

/// Single-module artifact output kinds supported by `luna dump --emit llvm|asm` and
/// `luna build --emit object|bitcode`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SingleModuleArtifact {
    LlvmIr,
    Assembly,
    Object,
    Bitcode,
}

/// Emit a single merged LLVM module containing all `all_units` to LLVM IR text, assembly text,
/// native object bytes, or LLVM bitcode bytes.
pub fn emit_single_module_artifact(
    fcu: &Fcu,
    all_units: &[IirUnit],
    config: &FcuCodegenConfig,
    kind: SingleModuleArtifact,
) -> Result<Vec<u8>, String> {
    fcu_iir::symbol::validate_definitions(all_units)?;
    let engine = LlvmBuilderEngine::load_for_toolchain(&config.toolchain)?;
    let (target, cpu, attrs) = resolve_target_and_cpu(engine, &config.toolchain)?;
    let artifact_kind = match kind {
        SingleModuleArtifact::Bitcode => CguArtifactKind::Flbc,
        SingleModuleArtifact::LlvmIr
        | SingleModuleArtifact::Assembly
        | SingleModuleArtifact::Object => CguArtifactKind::Flobj,
    };
    let mut unit_indices: Vec<usize> = (0..all_units.len()).collect();
    unit_indices.sort_by(|&a, &b| all_units[a].symbol.cmp(&all_units[b].symbol));
    unit_indices.dedup_by(|a, b| all_units[*a].symbol == all_units[*b].symbol);
    let defined_symbols: Vec<(String, [u8; 32])> = unit_indices
        .iter()
        .map(|&i| (all_units[i].symbol.clone(), all_units[i].content_hash))
        .collect();
    let cgu = fcu_iir::CguDescriptor {
        id: CguId(0),
        name: "module".to_string(),
        kind: fcu_iir::CguKind::LibraryModule {
            pkg: all_units.first().map_or(fcu::PackageId(0), |u| u.owner_pkg),
            module: all_units
                .first()
                .map_or(fcu::ModuleId(0), |u| u.owner_module),
            shard: 0,
        },
        artifact_kind,
        unit_indices,
        inline_imports: Vec::new(),
        defined_symbols,
        external_decls: Vec::new(),
        globals_hash: [0u8; 32],
        cache_key: fcu_iir::CguCacheKey([0u8; 32]),
    };
    let lto_mode = match kind {
        SingleModuleArtifact::Bitcode => LtoMode::ThinLto,
        _ => LtoMode::None,
    };
    let mut builder_opts = LlvmBuilderOptions::new(target.clone(), config.opt_level, lto_mode)
        .with_cpu_and_attrs(cpu, attrs);
    builder_opts.debug = config.debug.clone();
    builder_opts.verify_module = config.verify_modules;

    let mut sink = LlvmCapiBuilderSink::for_cgu(engine, builder_opts, fcu, &cgu, all_units);
    let mut emitter =
        IirToLlvmEmitter::new(fcu, &mut sink).with_bitvec_opt_config(config.bitvec_opt);
    let emitted = emitter
        .emit_cgu(&cgu, all_units, &target.triple)
        .map_err(|e| format!("direct LLVM-C emission failed: {e}"))?;

    match kind {
        SingleModuleArtifact::Object | SingleModuleArtifact::Bitcode => Ok(emitted),
        SingleModuleArtifact::LlvmIr => sink
            .print_module_ir_for_inspection()
            .map(|s| s.into_bytes()),
        SingleModuleArtifact::Assembly => sink.emit_assembly_text().map(|s| s.into_bytes()),
    }
}

#[allow(clippy::too_many_arguments)]
fn compile_single_cgu(
    engine: &'static LlvmBuilderEngine,
    fcu: &Fcu,
    all_units: &[IirUnit],
    cgu: &fcu_iir::CguDescriptor,
    disk_cache: &CguDiskCache,
    target: &TargetLayout,
    cpu: Option<String>,
    attrs: Option<String>,
    config: &FcuCodegenConfig,
    shared_sym_index: Arc<SharedUnitSymbolIndex>,
    frozen_call_index: &FrozenCodegenIndex<'_>,
) -> Result<CompiledCguArtifact, String> {
    let mut builder_opts =
        LlvmBuilderOptions::new(target.clone(), config.opt_level, config.lto_mode)
            .with_cpu_and_attrs(cpu, attrs);
    builder_opts.debug = config.debug.clone();
    builder_opts.verify_module = config.verify_modules;

    let mut sink = LlvmCapiBuilderSink::for_cgu_shared(
        engine,
        builder_opts,
        fcu,
        cgu,
        all_units,
        shared_sym_index,
    );
    let mut emitter =
        IirToLlvmEmitter::new(fcu, &mut sink).with_bitvec_opt_config(config.bitvec_opt);
    let bytes = emitter
        .emit_cgu_with_index(cgu, all_units, &target.triple, frozen_call_index)
        .map_err(|e| {
        if let fcu_iir::EmitError::VerificationFailed(_) = &e {
            if let Some(&bad_idx) = cgu
                .unit_indices
                .iter()
                .find(|&&idx| fcu_iir::verify_iir_unit(fcu, &all_units[idx]).is_err())
            {
                let u = &all_units[bad_idx];
                return format!(
                    "CGU `{}` unit `{}` (decl#{}, pkg={}, mod={}) direct LLVM-C emission failed: {e}",
                    cgu.name, u.symbol, u.key.decl.0, u.owner_pkg.0, u.owner_module.0
                );
            }
        }
        format!("CGU `{}` direct LLVM-C emission failed: {e}", cgu.name)
    })?;

    let path = disk_cache
        .write_atomic(cgu.cache_key, cgu.artifact_kind, &bytes)
        .map_err(|e| format!("failed to write CGU `{}` to disk cache: {e}", cgu.name))?;

    Ok(CompiledCguArtifact {
        cgu_id: cgu.id,
        name: cgu.name.clone(),
        kind: cgu.kind,
        artifact_kind: cgu.artifact_kind,
        cache_key: cgu.cache_key,
        path,
        cache_hit: false,
        byte_len: bytes.len(),
    })
}

// ── Native & ThinLTO Linker Driver ───────────────────────────────────────────

/// Link a slice of `.flobj`/`.flbc` CGU artifact paths into a native executable or shared
/// library. Automatically engages `lld` with `--thinlto-jobs=N` and `--thinlto-cache-dir`
/// whenever ThinLTO bitcode (`.flbc`) is present or `opt_level >= O2` with `LtoMode::ThinLto`.
pub fn link_cgu_artifacts(
    artifacts: &[PathBuf],
    output_path: &Path,
    kind: LinkOutputKind,
    config: &FcuCodegenConfig,
    cache_dir: &Path,
) -> Result<PathBuf, String> {
    if config.debug.separate {
        if !config.debug.enabled()
            || !config
                .toolchain
                .target_triple
                .as_deref()
                .map_or(cfg!(target_os = "linux"), |t| {
                    t.split('-').any(|v| v == "linux")
                })
        {
            return Err("separate debug output requires debug information and Linux ELF".into());
        }
        let mut embedded = config.clone();
        embedded.debug.separate = false;
        return crate::symbolize::split(output_path, |staged| {
            link_cgu_artifacts(artifacts, staged, kind, &embedded, cache_dir).map(|_| ())
        });
    }
    let _t_link = crate::timings::phase("fcu.link_cgu_artifacts");
    if artifacts.is_empty() {
        return Err("cannot link empty CGU artifact list".into());
    }
    if let Some(parent) = output_path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create output directory {}: {e}", parent.display()))?;
    }

    let has_bitcode = artifacts.iter().any(|p| {
        p.extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e == "flbc" || e == "bc")
    });
    let thinlto_active = has_bitcode
        || (config.lto_mode == LtoMode::ThinLto
            && matches!(config.opt_level, FcuOptLevel::O2 | FcuOptLevel::O3));

    let has_lld =
        std::env::var_os("LUNA_DISABLE_LLD").is_none() && has_executable_on_path("ld.lld");
    if has_bitcode && !has_lld {
        return Err("linking ThinLTO .flbc bitcode CGUs requires `ld.lld` on PATH".into());
    }

    let thinlto_cache_dir = if thinlto_active {
        let dir = config
            .thinlto_cache_dir
            .clone()
            .unwrap_or_else(|| cache_dir.join("thinlto"));
        std::fs::create_dir_all(&dir).map_err(|e| {
            format!(
                "cannot create ThinLTO cache directory {}: {e}",
                dir.display()
            )
        })?;
        Some(dir)
    } else {
        None
    };

    let thinlto_jobs = if config.jobs == 0 {
        std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4)
            .min(16)
    } else {
        config.jobs
    };

    let target_is_windows = config
        .toolchain
        .target_triple
        .as_deref()
        .is_some_and(|t| TargetTripleInfo::parse(t).is_windows);
    let target_is_wasm = config
        .toolchain
        .target_triple
        .as_deref()
        .is_some_and(|t| TargetTripleInfo::parse(t).is_wasm);
    let cross_unix = is_cross_unix_target(config.toolchain.target_triple.as_deref());

    if target_is_wasm {
        let triple = config
            .toolchain
            .target_triple
            .as_deref()
            .unwrap_or("wasm32-wasip1");
        let spec = fcu::FcuTargetSpec::from_triple(triple);
        let is_wasi = spec.is_wasi();
        let is_wasm64 = spec.arch == "wasm64";

        let staging = LinkStagingDir::create(cache_dir, "wasm_link")?;
        let obj_args = staging.stage_objects(artifacts, &["o", "obj", "a"], "Wasm")?;

        let default_linker = config.toolchain.linker == Path::new("cc");
        let (prog, mut args): (PathBuf, Vec<OsString>) =
            if is_wasi && !is_wasm64 && default_linker && has_executable_on_path("zig") {
                (
                    PathBuf::from("zig"),
                    vec!["cc".into(), "-target".into(), "wasm32-wasi".into()],
                )
            } else if !is_wasi && default_linker && has_executable_on_path("zig") {
                let zt = if is_wasm64 {
                    "wasm64-freestanding"
                } else {
                    "wasm32-freestanding"
                };
                (
                    PathBuf::from("zig"),
                    vec![
                        "cc".into(),
                        "-target".into(),
                        zt.into(),
                        "-Wl,--no-entry".into(),
                        "-Wl,--export-dynamic".into(),
                    ],
                )
            } else if has_executable_on_path("wasm-ld") {
                let mut a: Vec<OsString> = Vec::new();
                if is_wasm64 {
                    a.push("-mwasm64".into());
                }
                a.push("--no-entry".into());
                a.push("--export-dynamic".into());
                a.push("--allow-undefined".into());
                (PathBuf::from("wasm-ld"), a)
            } else {
                (config.toolchain.linker.clone(), Vec::new())
            };
        args.extend(obj_args);
        for extra in &config.extra_link_args {
            args.push(extra.clone());
        }
        args.push("-o".into());
        args.push(output_path.as_os_str().to_owned());
        let output = Command::new(&prog).args(&args).output().map_err(|e| {
            format!(
                "failed to invoke WebAssembly linker `{}`: {e}",
                prog.display()
            )
        })?;
        drop(staging);
        if !output.status.success() {
            return Err(format!(
                "WebAssembly linker `{}` failed ({}):\nstdout: {}\nstderr: {}",
                prog.display(),
                output.status,
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            ));
        }
        let linked_bytes = std::fs::read(output_path).map_err(|e| {
            format!(
                "cannot read linked Wasm output {}: {e}",
                output_path.display()
            )
        })?;
        if linked_bytes.len() < 8 || !linked_bytes.starts_with(b"\0asm") {
            return Err(format!(
                "linked Wasm output {} does not have a valid WebAssembly magic header",
                output_path.display()
            ));
        }
        return Ok(output_path.to_path_buf());
    }

    if target_is_windows {
        let triple = config
            .toolchain
            .target_triple
            .as_deref()
            .unwrap_or("x86_64-pc-windows-gnu");
        let spec = fcu::FcuTargetSpec::from_triple(triple);
        let zig_target = match spec.arch.as_str() {
            "x86" => "x86-windows-gnu",
            "aarch64" => "aarch64-windows-gnu",
            _ => "x86_64-windows-gnu",
        };
        let (prog, mut args): (PathBuf, Vec<OsString>) =
            if config.toolchain.linker == Path::new("cc") && has_executable_on_path("zig") {
                (
                    PathBuf::from("zig"),
                    vec!["cc".into(), "-target".into(), zig_target.into()],
                )
            } else {
                (config.toolchain.linker.clone(), Vec::new())
            };
        if kind == LinkOutputKind::SharedLibrary {
            args.push("-shared".into());
        }
        // `zig cc` only triggers its built-in MinGW+LLD COFF linker for `.o`/`.obj` inputs;
        // `.flobj` triggers a fallback to host `/usr/bin/ld`. Stage cheap `.o` links in an
        // isolated per-invocation staging directory under cache_dir.
        let staging = LinkStagingDir::create(cache_dir, "win_link")?;
        args.extend(staging.stage_objects(artifacts, &["o", "obj", "a", "lib"], "Windows")?);
        for extra in &config.extra_link_args {
            args.push(extra.clone());
        }
        args.push("-lkernel32".into());
        args.push("-lws2_32".into());
        args.push("-lbcrypt".into());
        args.push("-o".into());
        args.push(output_path.as_os_str().to_owned());
        let output = Command::new(&prog)
            .args(&args)
            .output()
            .map_err(|e| format!("failed to invoke Windows linker `{}`: {e}", prog.display()))?;
        drop(staging);
        if !output.status.success() {
            return Err(format!(
                "Windows linker `{}` failed ({}):\nstdout: {}\nstderr: {}",
                prog.display(),
                output.status,
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            ));
        }
        let linked_bytes = std::fs::read(output_path)
            .map_err(|e| format!("cannot read linked artifact {}: {e}", output_path.display()))?;
        validate_artifact_bytes(
            &linked_bytes,
            match kind {
                LinkOutputKind::Executable => "linked CGU Windows executable",
                LinkOutputKind::SharedLibrary => "linked CGU Windows shared library",
            },
            ArtifactKind::Executable,
        )?;
        return Ok(output_path.to_path_buf());
    }

    if let Some((cross_arch, is_darwin)) = cross_unix {
        let default_linker = config.toolchain.linker == Path::new("cc");
        let (prog, mut args): (PathBuf, Vec<OsString>) = if is_darwin {
            let zt = if cross_arch == "aarch64" || cross_arch == "arm64" {
                "aarch64-macos"
            } else {
                "x86_64-macos"
            };
            if default_linker && has_executable_on_path("zig") {
                (
                    PathBuf::from("zig"),
                    vec!["cc".into(), "-target".into(), zt.into()],
                )
            } else {
                (config.toolchain.linker.clone(), Vec::new())
            }
        } else if default_linker && has_executable_on_path("aarch64-linux-gnu-gcc") {
            (PathBuf::from("aarch64-linux-gnu-gcc"), Vec::new())
        } else if default_linker && has_executable_on_path("zig") {
            (
                PathBuf::from("zig"),
                vec!["cc".into(), "-target".into(), "aarch64-linux-gnu".into()],
            )
        } else {
            (config.toolchain.linker.clone(), Vec::new())
        };
        if kind == LinkOutputKind::SharedLibrary {
            args.push("-shared".into());
        }
        if !is_darwin {
            args.push("-Wl,-z,now".into());
        }
        let staging = LinkStagingDir::create(cache_dir, "cross_link")?;
        args.extend(staging.stage_objects(artifacts, &["o", "obj", "a"], "cross")?);
        for extra in &config.extra_link_args {
            args.push(extra.clone());
        }
        if !is_darwin {
            args.push("-lm".into());
        }
        args.push("-o".into());
        args.push(output_path.as_os_str().to_owned());
        let output = Command::new(&prog).args(&args).output();
        drop(staging);
        let output = output
            .map_err(|e| format!("failed to invoke cross linker `{}`: {e}", prog.display()))?;
        if !output.status.success() {
            return Err(format!(
                "cross linker `{}` failed ({}):\nstdout: {}\nstderr: {}",
                prog.display(),
                output.status,
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            ));
        }
        let linked_bytes = std::fs::read(output_path)
            .map_err(|e| format!("cannot read linked artifact {}: {e}", output_path.display()))?;
        validate_artifact_bytes(
            &linked_bytes,
            match kind {
                LinkOutputKind::Executable => "linked CGU cross executable",
                LinkOutputKind::SharedLibrary => "linked CGU cross shared library",
            },
            ArtifactKind::Executable,
        )?;
        #[cfg(unix)]
        if kind == LinkOutputKind::Executable {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(output_path, std::fs::Permissions::from_mode(0o755))
                .map_err(|e| format!("cannot mark {} executable: {e}", output_path.display()))?;
        }
        return Ok(output_path.to_path_buf());
    }

    // Prefer `clang` when linking ThinLTO bitcode if the configured linker is generic `cc`,
    // otherwise use `config.toolchain.linker` (`cc` + `-fuse-ld=lld` also forwards `.flbc` to lld).
    let linker_prog: PathBuf = if has_bitcode
        && config.toolchain.linker == Path::new("cc")
        && has_executable_on_path("clang")
    {
        PathBuf::from("clang")
    } else {
        config.toolchain.linker.clone()
    };

    let target_is_linux = config
        .toolchain
        .target_triple
        .as_deref()
        .map_or(cfg!(target_os = "linux"), |t| {
            t.split('-').any(|v| v == "linux")
        });
    let build_args = |use_lld: bool| -> Vec<OsString> {
        let mut args: Vec<OsString> = Vec::with_capacity(artifacts.len() + 12);
        if use_lld {
            args.push("-fuse-ld=lld".into());
        }
        if config.debug.enabled() && target_is_linux {
            args.push("-Wl,--build-id=sha1".into());
        }
        if kind == LinkOutputKind::SharedLibrary {
            args.push("-shared".into());
            if target_is_linux && let Some(fname) = output_path.file_name().and_then(|n| n.to_str())
            {
                args.push(format!("-Wl,-soname,{fname}").into());
            }
        }
        // Eager PLT/GOT binding on Linux ensures dynamic symbols resolve on the
        // main OS thread stack at startup rather than triggering glibc's
        // `_dl_runtime_resolve` (which needs ~4+ KiB for AVX-512 state + ELF
        // lookup) inside tiny BoundedStackPool coroutine stacks.
        if target_is_linux {
            args.push("-Wl,-z,now".into());
        }
        if use_lld && thinlto_active {
            let lto_opt = match config.opt_level {
                FcuOptLevel::O3 => 3,
                FcuOptLevel::O2 => 2,
                FcuOptLevel::O1 => 1,
                FcuOptLevel::O0 => 0,
            };
            args.push(format!("-Wl,--lto-O{lto_opt}").into());
            args.push(format!("-Wl,--thinlto-jobs={thinlto_jobs}").into());
            if let Some(ref lto_cache) = thinlto_cache_dir {
                args.push(format!("-Wl,--thinlto-cache-dir={}", lto_cache.display()).into());
            }
        }
        for art in artifacts {
            args.push(art.as_os_str().to_owned());
        }
        for extra in &config.extra_link_args {
            args.push(extra.clone());
        }
        args.push("-lm".into());
        args.push("-o".into());
        args.push(output_path.as_os_str().to_owned());
        args
    };

    let use_lld = has_lld;
    let first_args = build_args(use_lld);
    let output = Command::new(&linker_prog)
        .args(&first_args)
        .output()
        .map_err(|e| format!("failed to invoke linker `{}`: {e}", linker_prog.display()))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        // Only fall back to system ld when NOT linking LLVM bitcode.
        if use_lld && !has_bitcode && (stderr.contains("fuse-ld") || stderr.contains("lld")) {
            let fallback_args = build_args(false);
            let fb = Command::new(&linker_prog)
                .args(&fallback_args)
                .output()
                .map_err(|e| {
                    format!(
                        "failed to invoke fallback linker `{}`: {e}",
                        linker_prog.display()
                    )
                })?;
            if !fb.status.success() {
                return Err(format!(
                    "linker `{}` failed ({}):\nstdout: {}\nstderr: {}",
                    linker_prog.display(),
                    fb.status,
                    String::from_utf8_lossy(&fb.stdout),
                    String::from_utf8_lossy(&fb.stderr)
                ));
            }
        } else {
            return Err(format!(
                "linker `{}` failed ({}):\nstdout: {}\nstderr: {}",
                linker_prog.display(),
                output.status,
                stdout,
                stderr
            ));
        }
    }

    let linked_bytes = std::fs::read(output_path)
        .map_err(|e| format!("cannot read linked artifact {}: {e}", output_path.display()))?;
    validate_artifact_bytes(
        &linked_bytes,
        match kind {
            LinkOutputKind::Executable => "linked CGU executable",
            LinkOutputKind::SharedLibrary => "linked CGU shared library",
        },
        ArtifactKind::Executable,
    )?;

    #[cfg(unix)]
    if kind == LinkOutputKind::Executable {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(output_path, std::fs::Permissions::from_mode(0o755))
            .map_err(|e| format!("cannot mark {} executable: {e}", output_path.display()))?;
    }

    Ok(output_path.to_path_buf())
}

// ── End-to-End Convenience Entrypoints ───────────────────────────────────────

/// Compile all CGUs in parallel (reusing cached `.flobj`/`.flbc` files on disk) and link
/// them into a native executable at `output_path`.
pub fn build_executable_from_iir(
    fcu: &Fcu,
    all_units: &[IirUnit],
    cgu_plan: &CguPlan,
    cache_dir: &Path,
    output_path: &Path,
    config: &FcuCodegenConfig,
) -> Result<CguCodegenReport, String> {
    let report = compile_cgus_parallel(fcu, all_units, cgu_plan, cache_dir, config)?;
    link_executable(&report, cache_dir, output_path, config)?;
    Ok(report)
}

pub(crate) fn link_executable(
    report: &CguCodegenReport,
    cache_dir: &Path,
    output_path: &Path,
    config: &FcuCodegenConfig,
) -> Result<(), String> {
    let paths = report.artifact_paths();
    link_cgu_artifacts(
        &paths,
        output_path,
        LinkOutputKind::Executable,
        config,
        cache_dir,
    )?;
    Ok(())
}

/// Compile and link a `luna test` suite using shared-library reuse for library CGUs and
/// isolated test-shard CGUs.
///
/// - All `CguKind::LibraryModule` CGUs are linked once into a content-addressed shared library
///   inside `output_dir` (`libflurry_deps_<hash16>.so`), which is reused across test edits
///   without relinking whenever library CGU keys are unchanged.
/// - Each `CguKind::TestShard` CGU is linked independently against that shared library (or
///   returned as a standalone linked shard if `link_shards_as_executables` is true).
pub fn build_test_suite_with_shared_libs(
    fcu: &Fcu,
    all_units: &[IirUnit],
    cgu_plan: &CguPlan,
    cache_dir: &Path,
    output_dir: &Path,
    config: &FcuCodegenConfig,
    link_shards_as_executables: bool,
) -> Result<TestSuiteLinkResult, String> {
    prepare_test_output(output_dir)?;
    let report = compile_cgus_parallel(fcu, all_units, cgu_plan, cache_dir, config)?;
    link_test_suite(
        report,
        cache_dir,
        output_dir,
        config,
        link_shards_as_executables,
    )
}

pub(crate) fn prepare_test_output(output_dir: &Path) -> Result<(), String> {
    std::fs::create_dir_all(output_dir).map_err(|e| {
        format!(
            "cannot create test output dir {}: {e}",
            output_dir.display()
        )
    })
}

pub(crate) fn link_test_suite(
    report: CguCodegenReport,
    cache_dir: &Path,
    output_dir: &Path,
    config: &FcuCodegenConfig,
    link_shards_as_executables: bool,
) -> Result<TestSuiteLinkResult, String> {
    let lib_artifacts: Vec<&CompiledCguArtifact> = report
        .artifacts
        .iter()
        .filter(|a| matches!(a.kind, CguKind::LibraryModule { .. }))
        .collect();

    let (shared_lib_path, shared_lib_reused) = if !lib_artifacts.is_empty() {
        let mut h = Sha256::new();
        h.update(b"FLURRY_TEST_SHARED_LIB_V1");
        h.update_bool(config.debug.separate);
        h.update_u32(lib_artifacts.len() as u32);
        for art in &lib_artifacts {
            h.update(&art.cache_key.0);
        }
        let digest = hex_encode(&h.finalize());
        #[cfg(target_os = "macos")]
        let lib_filename = format!("libflurry_deps_{}.dylib", &digest[..16]);
        #[cfg(not(target_os = "macos"))]
        let lib_filename = format!("libflurry_deps_{}.so", &digest[..16]);
        let lib_path = output_dir.join(&lib_filename);

        if lib_path.is_file()
            && (!config.debug.separate || crate::symbolize::has_matching_debug(&lib_path))
        {
            (Some(lib_path), true)
        } else {
            let lib_paths: Vec<PathBuf> = lib_artifacts.iter().map(|a| a.path.clone()).collect();
            link_cgu_artifacts(
                &lib_paths,
                &lib_path,
                LinkOutputKind::SharedLibrary,
                config,
                cache_dir,
            )?;
            (Some(lib_path), false)
        }
    } else {
        (None, false)
    };

    let mut test_shard_outputs = Vec::new();
    for shard in report.test_shard_artifacts() {
        if link_shards_as_executables {
            let shard_exe = output_dir.join(&shard.name);
            let mut shard_cfg = config.clone();
            if let Some(ref so_path) = shared_lib_path {
                shard_cfg
                    .extra_link_args
                    .push(so_path.as_os_str().to_owned());
                shard_cfg
                    .extra_link_args
                    .push(format!("-Wl,-rpath,{}", output_dir.display()).into());
            }
            link_cgu_artifacts(
                std::slice::from_ref(&shard.path),
                &shard_exe,
                LinkOutputKind::Executable,
                &shard_cfg,
                cache_dir,
            )?;
            test_shard_outputs.push((shard.name.clone(), shard_exe));
        } else {
            test_shard_outputs.push((shard.name.clone(), shard.path.clone()));
        }
    }

    Ok(TestSuiteLinkResult {
        codegen: report,
        shared_lib_path,
        shared_lib_reused,
        test_shard_outputs,
    })
}

fn is_cross_unix_target(triple: Option<&str>) -> Option<(&str, bool)> {
    let triple = triple?;
    let info = TargetTripleInfo::parse(triple);
    if info.is_wasm || info.is_windows {
        return None;
    }
    if info.is_darwin {
        if cfg!(target_os = "macos") {
            return None;
        }
        return Some((info.arch, true));
    }
    if info.is_linux
        && (info.arch == "aarch64" || info.arch == "arm64")
        && !cfg!(target_arch = "aarch64")
    {
        return Some(("aarch64", false));
    }
    None
}

#[cfg(test)]
mod thinlto_cache_tests {
    use super::*;
    use fcu_iir::{CallConv, LlvmBuilderSink, LlvmTypeDesc};

    #[test]
    fn cgu_schedule_preserves_plan_order_for_hits_and_errors() {
        let misses = [1, 4, 6, 8];
        let weights = |idx| if idx == 1 { 0 } else { 20 };
        let order = Mutex::new(Vec::new());
        let out = compile_misses(&misses, 1, weights, |idx| {
            order.lock().unwrap().push(idx);
            Ok(idx)
        })
        .unwrap();
        assert_eq!(order.into_inner().unwrap(), [4, 6, 8, 1]);
        assert_eq!(out, misses);
        let attempts = [const { AtomicUsize::new(0) }; 9];
        let err = compile_misses(&misses, 3, weights, |idx| {
            attempts[idx].fetch_add(1, Ordering::Relaxed);
            if idx == 1 || idx == 8 {
                Err(format!("bad {idx}"))
            } else {
                Ok(idx)
            }
        })
        .unwrap_err();
        assert_eq!(err, "bad 1");
        for (idx, n) in attempts.iter().enumerate() {
            assert_eq!(
                n.load(Ordering::Relaxed),
                usize::from(misses.contains(&idx))
            );
        }
    }

    #[test]
    fn planner_config_salts_thinlto_abi_to_invalidate_summaryless_flbc_caches() {
        let engine =
            LlvmBuilderEngine::discover_default().expect("host libLLVM must load via dlopen");
        let o0 = FcuCodegenConfig::fast_debug(1)
            .planner_config(engine)
            .expect("o0 planner config");
        let o2 = FcuCodegenConfig::release_thinlto(FcuOptLevel::O2, 1)
            .planner_config(engine)
            .expect("o2 thinlto planner config");
        let o3 = FcuCodegenConfig::release_thinlto(FcuOptLevel::O3, 1)
            .planner_config(engine)
            .expect("o3 thinlto planner config");

        assert_eq!(o0.compiler_codegen_abi, COMPILER_CODEGEN_ABI_VERSION);
        assert_eq!(
            o2.compiler_codegen_abi,
            COMPILER_CODEGEN_ABI_VERSION ^ THINLTO_SUMMARY_ABI_SALT
        );
        assert_eq!(o2.compiler_codegen_abi, o3.compiler_codegen_abi);
        assert_ne!(o0.compiler_codegen_abi, o2.compiler_codegen_abi);
    }

    #[test]
    fn cached_flbc_validator_rejects_summaryless_bitcode_and_accepts_thinlto_summary() {
        let engine =
            LlvmBuilderEngine::discover_default().expect("host libLLVM must load via dlopen");
        let triple = engine.default_target_triple().expect("default triple");
        let layout = engine.probe_layout(&triple).expect("target layout");

        let emit = |lto_mode: LtoMode| -> Vec<u8> {
            let mut sink = LlvmCapiBuilderSink::new(
                engine,
                LlvmBuilderOptions::new(layout.clone(), FcuOptLevel::O2, lto_mode),
            );
            sink.begin_module("cache_validation_probe", &triple);
            let i32_ty = sink.define_type(LlvmTypeDesc::Int(32));
            let f = sink.define_fn("probe", CallConv::C, &[], i32_ty);
            let bb = sink.append_block(f, "entry");
            sink.position_at_end(bb);
            let v = sink.const_int(i32_ty, 7, false);
            sink.build_ret(v);
            sink.end_module();
            sink.emit_artifact(CguArtifactKind::Flbc)
                .expect("emit bitcode")
        };

        let plain_bc = emit(LtoMode::None);
        let thin_bc = emit(LtoMode::ThinLto);

        assert!(
            validate_cached_cgu_bytes(&plain_bc, CguArtifactKind::Flbc).is_none(),
            "summary-less .flbc must be rejected as a cache miss"
        );
        assert_eq!(
            validate_cached_cgu_bytes(&thin_bc, CguArtifactKind::Flbc),
            Some(thin_bc.len()),
            "ThinLTO .flbc with GLOBALVAL_SUMMARY_BLOCK + HASH must validate as cache hit"
        );

        // Verify header-only `.flobj` validation preserves exact length on multi-KB ELF objects
        // and rejects truncated or invalid objects without a second file read.
        let mut fake_elf = vec![0u8; 4096];
        fake_elf[0..4].copy_from_slice(b"\x7fELF");
        fake_elf[4] = 2; // ELFCLASS64
        fake_elf[5] = 1; // ELFDATA2LSB
        fake_elf[6] = 1; // EV_CURRENT
        fake_elf[16..18].copy_from_slice(&1u16.to_le_bytes()); // ET_REL
        assert_eq!(
            validate_cached_cgu_bytes(&fake_elf, CguArtifactKind::Flobj),
            Some(fake_elf.len()),
            "header-only .flobj validation must return full byte length"
        );
        assert!(
            validate_cached_cgu_bytes(b"not-an-object", CguArtifactKind::Flobj).is_none(),
            "corrupt .flobj must be rejected as a cache miss"
        );
    }

    #[test]
    fn link_staging_dir_isolates_concurrent_invocations_and_cleans_up() {
        let dir =
            std::env::temp_dir().join(format!("luna_link_staging_iso_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("mkdir");
        let art = dir.join("shared_cgu.flobj");
        std::fs::write(&art, b"FAKE-OBJ-BYTES").expect("write art");

        let barrier = std::sync::Arc::new(std::sync::Barrier::new(6));
        let dirs: std::sync::Mutex<Vec<PathBuf>> = std::sync::Mutex::new(Vec::new());
        std::thread::scope(|s| {
            for idx in 0..6usize {
                let bucket = match idx % 3 {
                    0 => "wasm_link",
                    1 => "win_link",
                    _ => "cross_link",
                };
                let dir_ref = &dir;
                let art_ref = &art;
                let barrier = std::sync::Arc::clone(&barrier);
                let dirs_ref = &dirs;
                s.spawn(move || {
                    let staging =
                        LinkStagingDir::create(dir_ref, bucket).expect("create staging dir");
                    let stage_path = staging.dir.clone();
                    dirs_ref.lock().unwrap().push(stage_path.clone());
                    let staged_args = staging
                        .stage_objects(std::slice::from_ref(art_ref), &["o", "obj", "a"], bucket)
                        .expect("stage object");
                    assert_eq!(staged_args.len(), 1);
                    let staged_file = PathBuf::from(&staged_args[0]);
                    assert!(staged_file.starts_with(&stage_path));
                    // Wait until all concurrent invocations have staged before reading & dropping.
                    barrier.wait();
                    assert_eq!(
                        std::fs::read(&staged_file).expect("staged object remains intact"),
                        b"FAKE-OBJ-BYTES"
                    );
                    barrier.wait();
                    drop(staging);
                    assert!(
                        !stage_path.exists(),
                        "staging directory {} must be cleaned up on drop",
                        stage_path.display()
                    );
                });
            }
        });

        let collected = dirs.into_inner().unwrap();
        let unique: std::collections::HashSet<_> = collected.iter().collect();
        assert_eq!(
            unique.len(),
            collected.len(),
            "every concurrent link invocation must receive a distinct staging directory"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
