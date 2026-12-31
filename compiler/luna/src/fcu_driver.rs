//! Real-world FCU Check & `.flimg` Disk-Cache Driver (Wave 5A — ZERO `nir::Package`).
//!
//! Wires the FCU-native pipeline directly into `compiler/luna`:
//! 1. Package & sysroot discovery (`builtin`, `meta`, `attrs`, `build`, `std`, `verification`
//!    + `package.fl` / umbrella dependency DAG) in deterministic canonical topological order.
//! 2. Content-addressed per-package Merkle keys (`SHA-256`) + per-package `.flimg` cache under
//!    `<cache_dir>/flimg/<merkle>.flimg` (written atomically via `FlimgBuilder::write_content_addressed`).
//! 3. Cold run: lex -> parse -> builtin-macro-expand -> `resolve` -> per-file `ast_lowering`
//!    (zero whole-world `hir::Package` merge!) -> `fcu_elab::ingest_packages_into` ->
//!    `fcu_elab::elaborate_and_check_fcu_with_executor(..., check_mode = true, jobs)` ->
//!    atomic `.flimg` export for every upstream package + upstream `resolve::PackageSetBase` cache.
//! 4. Warm run (e.g., 1-line edit in leaf `main.fl`): mounts ALL unchanged upstream packages
//!    directly from the validated mapping (`fcu_elab::mount_mapped_flimg`),
//!    skipping upstream parsing, HIR lowering, elaboration, AND verification; lowers ONLY the
//!    dirty leaf package; runs `fcu_elab::elaborate_and_check_fcu_with_executor` with
//!    `check_mode = true` (streaming `BodyIr` drop); and releases all remaining in-flight `BodyIr`
//!    memory (`BodyIrBudget::in_flight_bytes() == 0`).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

use body_ir::{LocalIdx, SourceRange};
use diagnostic::FlurryError;
use fcu::{
    BodyIrHandle, DeclFlags, DeclId, DeclKind, Fcu, FcuConfig, FcuTargetSpec,
    FnVerificationSummary, ModuleId, PackageId, PerThread, TermId, ThreadId, TypeRef,
};
use fcu_elab::{
    FLIMG_COMPILER_ABI_HASH, FcuElabExecutor, HirFileInput, IngestReport, PackageInput,
    PackageSource, collect_package_check_roots, default_package_flags,
    elaborate_and_check_fcu_with_executor, export_package_to_flimg_with_exec, ingest_packages_into,
    mount_mapped_flimg,
};
use fcu_iir::{
    BehaviorAttributes, CallConv, DropGlueRoot, EnvSlotDeliveryKind, FunctionLinkAttrs,
    IirLocalMeta, IirOp, IirParam, IirUnit, LtoMode, MonoKey, MonoWorklist, OptimizationLevel,
    RuntimeEnvShape, RuntimeEnvShapeId, ScalarCmpOp, compute_physical_codegen_key, lower_mono_unit,
    plan_cgus, resolve_runtime_env_shape,
};
use flurry_hash::Sha256;
use semantic_pool::{TermData, TermKey};

use crate::host::fcu_codegen::{
    CguCodegenReport, FcuCodegenConfig, compile_cgus_parallel, link_executable, link_test_suite,
    prepare_test_output,
};
use crate::host::llvm_capi_builder::LlvmBuilderEngine;
use crate::package_cache::parallel_map_ordered;
use crate::packages::{SourcePackage, discover_sources_excluding, sysroot_package_may_depend_on};

/// Layered sysroot package order matching `packages::sysroot_package_may_depend_on`:
/// `attrs` <- `verification` <- `builtin` <- `meta` <- `build` <- `std`.
const CANONICAL_SYSROOT_ORDER: [&str; 6] =
    ["attrs", "verification", "builtin", "meta", "build", "std"];

/// The 5 implicit base packages mounted during `package.fl` / `umbrella.fl` configuration
/// evaluation (Proposal 0019 §1: strictly NO `std` during configuration).
const CONFIG_EVAL_SYSROOT_ORDER: [&str; 5] = ["attrs", "verification", "builtin", "meta", "build"];

/// Exact telemetry, phase timings, `.flimg` cache stats, and memory report returned by
/// [`check_path_fcu`].
#[derive(Clone, Debug, Default)]
pub struct FcuCheckReport {
    pub entry_path: PathBuf,
    pub primary_package: String,
    pub jobs: usize,
    pub total_packages: usize,
    pub mounted_flimg_packages: Vec<String>,
    pub compiled_source_packages: Vec<String>,
    pub written_flimg_paths: Vec<PathBuf>,
    pub warm_resolve_hit: bool,
    // Exact phase timings (milliseconds)
    pub discover_ms: f64,
    pub frontend_parse_ms: f64,
    pub frontend_resolve_ms: f64,
    pub frontend_hir_ms: f64,
    pub ingest_and_mount_ms: f64,
    pub elab_and_verify_ms: f64,
    pub flimg_write_ms: f64,
    pub total_ms: f64,
    // FCU elaboration / verification / BodyIr / OpenInstance / diagnostics / RSS metrics
    pub roots_scheduled: usize,
    pub summaries_published: usize,
    pub primary_summaries_published: usize,
    pub decl_count: u32,
    pub live_bodies_after_verify: usize,
    pub dropped_bodies: usize,
    pub in_flight_body_bytes: usize,
    pub open_instances_count: u32,
    pub open_instance_hit_rate: f64,
    pub total_units_executed: u64,
    pub total_fast_hits: u64,
    pub diagnostic_count: usize,
    pub error_count: usize,
    pub diagnostics: Vec<String>,
    pub vm_hwm_kib: u64,
    pub vm_rss_kib: u64,
    // Proposal 0019 configuration evaluation & fine-grained observation telemetry
    pub config_evaluations: usize,
    pub config_cache_hits: usize,
    pub config_early_cutoffs: usize,
    pub recorded_build_observations: Vec<fcu::BuildObservation>,
}

impl FcuCheckReport {
    pub fn has_errors(&self) -> bool {
        self.error_count > 0
    }
}

/// Build-context parameters hashed into `.flimg` Merkle cache keys so switching
/// build modes, optimization levels, target triples, target CPUs, or debug/release
/// flags invalidates cached `.flimg` images cleanly.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FlimgBuildContext {
    pub build_mode: String,
    pub package_build_modes: BTreeMap<String, String>,
    pub package_targets: BTreeMap<String, FcuTargetSpec>,
    pub package_features: BTreeMap<String, Vec<(Option<String>, fcu::BuildFeatureValue)>>,
    pub opt_level: OptimizationLevel,
    pub target_triple: Option<String>,
    pub target_cpu: Option<String>,
    pub target_attrs: Option<String>,
    pub debug: crate::debug_info::DebugOptions,
}

impl Default for FlimgBuildContext {
    fn default() -> Self {
        Self {
            build_mode: "debug".to_string(),
            package_build_modes: BTreeMap::new(),
            package_targets: BTreeMap::new(),
            package_features: BTreeMap::new(),
            opt_level: OptimizationLevel::O0,
            target_triple: None,
            target_cpu: None,
            target_attrs: None,
            debug: crate::debug_info::DebugOptions::default(),
        }
    }
}

impl FlimgBuildContext {
    pub fn from_build_options(options: &FcuBuildOptions) -> Self {
        let build_mode = options.build_mode.clone().unwrap_or_else(|| {
            match options.opt_level {
                OptimizationLevel::O0 => "debug",
                _ => "release",
            }
            .to_string()
        });
        Self {
            build_mode,
            package_build_modes: options.package_build_modes.clone(),
            package_targets: options.package_targets.clone(),
            package_features: options.package_features.clone(),
            opt_level: options.opt_level,
            target_triple: options.effective_target_triple(),
            target_cpu: options.target_cpu.clone(),
            target_attrs: options.target_attrs.clone(),
            debug: options.debug.clone(),
        }
    }

    pub fn from_cli(
        modes: &crate::build_context::ModeOptions,
        targets: &crate::build_context::TargetOptions,
        opt_level: OptimizationLevel,
        debug: &crate::debug_info::DebugOptions,
    ) -> Self {
        let build_mode = modes.default_mode.clone().unwrap_or_else(|| {
            match opt_level {
                OptimizationLevel::O0 => "debug",
                _ => "release",
            }
            .to_string()
        });
        let mut package_targets = BTreeMap::new();
        for (pkg, (arch, os, bits)) in &targets.package_targets {
            let mut spec = FcuTargetSpec {
                arch: FcuTargetSpec::normalize_arch(arch),
                os: FcuTargetSpec::normalize_os(os),
                pointer_bits: *bits,
                features: Vec::new(),
            };
            if let Some(feats) = targets.package_features.get(pkg) {
                spec.features = feats.iter().map(|(k, v)| (k.clone(), *v)).collect();
            }
            package_targets.insert(pkg.clone(), spec);
        }
        Self {
            build_mode,
            package_build_modes: modes.package_modes.clone(),
            package_targets,
            package_features: BTreeMap::new(),
            opt_level,
            target_triple: targets.effective_llvm_triple(),
            target_cpu: targets.target_cpu.clone(),
            target_attrs: targets.effective_llvm_target_attrs(),
            debug: debug.clone(),
        }
    }

    fn effective_mode_for<'a>(&'a self, pkg_name: &str) -> &'a str {
        self.package_build_modes
            .get(pkg_name)
            .map(String::as_str)
            .unwrap_or(self.build_mode.as_str())
    }

    fn effective_target_for<'a>(
        &'a self,
        pkg_name: &str,
        fallback: &'a FcuTargetSpec,
    ) -> &'a FcuTargetSpec {
        self.package_targets.get(pkg_name).unwrap_or(fallback)
    }
}

/// Options for pure-FCU native build (`build_path_fcu`) and test (`test_path_fcu`).
#[derive(Clone, Debug)]
pub struct FcuBuildOptions {
    pub debug: crate::debug_info::DebugOptions,
    pub opt_level: OptimizationLevel,
    pub lto_mode: LtoMode,
    pub jobs: usize,
    pub verify_modules: bool,
    pub target_triple: Option<String>,
    pub target_spec: Option<FcuTargetSpec>,
    pub target_cpu: Option<String>,
    pub target_attrs: Option<String>,
    pub build_mode: Option<String>,
    pub package_build_modes: BTreeMap<String, String>,
    pub package_targets: BTreeMap<String, FcuTargetSpec>,
    pub package_features: BTreeMap<String, Vec<(Option<String>, fcu::BuildFeatureValue)>>,
    pub entry_fn: Option<String>,
    pub filter: Option<String>,
    pub list_only: bool,
    pub include_dev_dependencies: bool,
    pub copy_protocol: Option<String>,
    pub drop_protocol: Option<String>,
    pub bitvec_opt: fcu_iir::BitVecOptConfig,
}

impl Default for FcuBuildOptions {
    fn default() -> Self {
        Self {
            debug: Default::default(),
            opt_level: OptimizationLevel::O0,
            lto_mode: LtoMode::None,
            jobs: 4,
            verify_modules: true,
            target_triple: None,
            target_spec: None,
            target_cpu: None,
            target_attrs: None,
            build_mode: None,
            package_build_modes: BTreeMap::new(),
            package_targets: BTreeMap::new(),
            package_features: BTreeMap::new(),
            entry_fn: None,
            filter: None,
            list_only: false,
            include_dev_dependencies: false,
            copy_protocol: None,
            drop_protocol: None,
            bitvec_opt: fcu_iir::BitVecOptConfig::default(),
        }
    }
}

impl FcuBuildOptions {
    pub fn effective_target_triple(&self) -> Option<String> {
        if let Some(ref triple) = self.target_triple {
            return Some(
                crate::build_context::normalize_target_triple(triple)
                    .unwrap_or_else(|_| triple.clone()),
            );
        }
        if let Some(ref spec) = self.target_spec {
            let host = FcuTargetSpec::host();
            if spec.arch != host.arch
                || spec.os != host.os
                || spec.pointer_bits != host.pointer_bits
            {
                return Some(spec.canonical_llvm_triple());
            }
        }
        None
    }

    fn resolved_target_spec(&self) -> FcuTargetSpec {
        if let Some(ref spec) = self.target_spec {
            return spec.clone();
        }
        let mut spec = if let Some(ref triple) = self.target_triple {
            let norm = crate::build_context::normalize_target_triple(triple)
                .unwrap_or_else(|_| triple.clone());
            FcuTargetSpec::from_triple(&norm)
        } else {
            FcuTargetSpec::host()
        };
        let mut tc = crate::host::Toolchain::default();
        tc.target_cpu = self.target_cpu.clone();
        tc.target_attrs = self.target_attrs.clone().or(tc.target_attrs);
        spec.features = tc
            .build_features(&spec.arch, self.target_triple.is_none())
            .into_iter()
            .collect();
        spec
    }
}

/// Result of dispatching compiler-side `^attrs.compilation.pipeline` callbacks discovered
/// via `__flurry_pipeline_projection` attributes on functions in an FCU session.
#[derive(Clone, Debug, Default)]
pub struct PipelineDispatchReport {
    pub invoked_callbacks: usize,
    pub projected_functions: Vec<String>,
    pub artifacts: Vec<comptime_vm::PipelineArtifact>,
}

/// Telemetry and native artifact report returned by [`build_path_fcu`].
#[derive(Clone, Debug)]
pub struct FcuBuildReport {
    pub entry_path: PathBuf,
    pub output_path: PathBuf,
    pub primary_package: String,
    pub mono_units_count: usize,
    pub drop_glue_units_count: usize,
    pub cgu_count: usize,
    pub codegen: CguCodegenReport,
    pub pipeline_report: PipelineDispatchReport,
    pub frontend_ms: f64,
    pub mono_lower_ms: f64,
    pub codegen_and_link_ms: f64,
    pub total_ms: f64,
}

/// Outcome of one natively executed Flurry `test` declaration in [`test_path_fcu`].
#[derive(Clone, Debug)]
pub struct FcuTestCaseResult {
    pub name: String,
    pub passed: bool,
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub duration_ms: f64,
}

/// Full native test-execution and incremental CGU/shared-lib cache report returned by
/// [`test_path_fcu`].
#[derive(Clone, Debug)]
pub struct FcuTestReport {
    pub entry_path: PathBuf,
    pub primary_package: String,
    pub total_tests: usize,
    pub passed_tests: usize,
    pub failed_tests: usize,
    pub filtered_out: usize,
    pub cases: Vec<FcuTestCaseResult>,
    pub mono_units_count: usize,
    pub drop_glue_units_count: usize,
    pub codegen: CguCodegenReport,
    pub shared_lib_path: Option<PathBuf>,
    pub shared_lib_reused: bool,
    pub frontend_ms: f64,
    pub mono_lower_ms: f64,
    pub codegen_and_link_ms: f64,
    pub run_tests_ms: f64,
    pub total_ms: f64,
}

/// Map host CLI `OptimizationLevel` into `fcu_iir::OptimizationLevel`.
pub fn fcu_opt_level(opt: Option<crate::host::OptimizationLevel>) -> OptimizationLevel {
    match opt {
        None | Some(crate::host::OptimizationLevel::O0) => OptimizationLevel::O0,
        Some(crate::host::OptimizationLevel::O1) => OptimizationLevel::O1,
        Some(crate::host::OptimizationLevel::O2) => OptimizationLevel::O2,
        Some(crate::host::OptimizationLevel::O3) => OptimizationLevel::O3,
    }
}

/// Select the default LTO mode for a native executable build at `opt`:
/// enable ThinLTO for `-O2`/`-O3` when `ld.lld` is available so cross-CGU
/// inlining works across module and package boundaries.
pub fn fcu_default_lto_mode(opt: OptimizationLevel) -> LtoMode {
    if matches!(opt, OptimizationLevel::O2 | OptimizationLevel::O3)
        && crate::host::fcu_codegen::has_lld_available()
    {
        LtoMode::ThinLto
    } else {
        LtoMode::None
    }
}

/// Format an [`FcuTestReport`] in the canonical CLI output format for both `--list`
/// inventory runs and native test executions.
pub fn format_test_report(report: &FcuTestReport, list_only: bool) -> String {
    format_test_report_with_options(
        report,
        list_only,
        &crate::agent::format::OutputOptions::default(),
    )
}

/// Format an [`FcuTestReport`] honoring explicit [`crate::agent::format::OutputOptions`]
/// (`text`, `concise`, `json`, `jsonl`, `--no-ansi`).
pub fn format_test_report_with_options(
    report: &FcuTestReport,
    list_only: bool,
    opts: &crate::agent::format::OutputOptions,
) -> String {
    crate::agent::test_render::render_test_report(report, list_only, opts)
}

/// Parse a single Flurry file (and optionally lower to HIR) for `luna dump --emit ast|hir`.
pub fn dump_ast_or_hir(input: &Path, emit_ast: bool) -> Result<String, String> {
    let src =
        fs::read_to_string(input).map_err(|e| format!("cannot read '{}': {e}", input.display()))?;
    let source_map =
        rustc_span::source_map::SourceMap::new(rustc_span::source_map::FilePathMapping::empty());
    let _ = source_map.new_source_file(rustc_span::FileName::Custom("dummy".into()), " ".into());
    let sf = source_map.new_source_file(
        rustc_span::FileName::Real(rustc_span::RealFileName::LocalPath(input.to_path_buf())),
        src,
    );
    let mut budget = macro_expander::MacroBudget::default();
    let (expanded, lex_errors) = macro_expander::expand_source_file(&source_map, &sf, &mut budget)
        .map_err(|e| format!("macro expansion failed for '{}': {e:?}", input.display()))?;
    if !lex_errors.is_empty() {
        return Err(format!("lex errors in '{}'", input.display()));
    }
    let mut parser = parse::parser::Parser::new(
        &source_map,
        expanded.tokens,
        expanded.symbols,
        expanded.start_pos,
    );
    let diag = diagnostic::DiagnosticContext::new(&source_map);
    if !parser.parse(&diag) || diag.has_errors() {
        return Err(format!("parse failed for '{}'", input.display()));
    }
    let ast = parser.finalize();
    if emit_ast {
        return Ok(format!("{}\n", ast.display(&source_map)));
    }
    let mut vfs = vfs::Vfs::new(
        "dump",
        input
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."))
            .to_path_buf(),
    );
    let fid = vfs.add_file(
        input
            .file_name()
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("main.fl")),
        sf,
    );
    vfs.selected_root = Some(fid);
    vfs.set_ast(fid, ast);
    let mut vfs_refs = vec![(0u32, &mut vfs)];
    let resolved =
        resolve::build_package_set_with_preludes(&source_map, &diag, &mut vfs_refs, &[], None, &[])
            .map_err(|e| format!("resolve failed for '{}': {e:?}", input.display()))?;
    let file_scope = *resolved
        .tree
        .file_scopes
        .get(&fid)
        .ok_or_else(|| format!("missing file scope for '{}'", input.display()))?;
    let ast_ref = vfs
        .get_ast(fid)
        .ok_or_else(|| format!("AST unavailable for '{}'", input.display()))?;
    let sm_ref = &source_map;
    let diag_ref = &diag;
    let tree_ref = &resolved.tree;
    let hir_box = hir::HirPackageBox::new(|arena| {
        let mut hir_pkg = hir::Package::new();
        let mut resolver = resolve::Resolver::new(tree_ref);
        ast_lowering::lower_to_hir(
            ast_ref,
            fid,
            arena,
            sm_ref,
            diag_ref,
            &mut hir_pkg,
            &mut resolver,
            file_scope,
        );
        hir_pkg
    });
    Ok(format!("{}\n", hir_box.package()))
}

struct PreparedFcuSession {
    dump_sources: Option<rustc_span::source_map::SourceMap>,
    fcu: Fcu,
    exec: FcuElabExecutor,
    primary_fcu_id: PackageId,
    primary_package: String,
    jobs: usize,
    total_packages: usize,
    mounted_flimg_packages: Vec<String>,
    compiled_source_packages: Vec<String>,
    written_flimg_paths: Vec<PathBuf>,
    warm_resolve_hit: bool,
    discover_ms: f64,
    frontend_parse_ms: f64,
    frontend_resolve_ms: f64,
    frontend_hir_ms: f64,
    ingest_and_mount_ms: f64,
    elab_and_verify_ms: f64,
    flimg_write_ms: f64,
    roots_scheduled: usize,
    primary_summaries_published: usize,
    total_units_executed: u64,
    total_fast_hits: u64,
    error_count: usize,
    diagnostics: Vec<String>,
    structured_diagnostics: Vec<FcuLspDiagnostic>,
    config_evaluations: usize,
    config_cache_hits: usize,
    config_early_cutoffs: usize,
    recorded_build_observations: Vec<fcu::BuildObservation>,
}

/// Isolated 5-base-package FCU session produced for Proposal 0019 configuration evaluation
/// (`package.fl` / `umbrella.fl`), mounting ONLY `attrs`, `verification`, `builtin`, `meta`,
/// and `build` (strictly NO `std`!).
pub(crate) struct ConfigEvalSession {
    pub fcu: Fcu,
    pub exec: FcuElabExecutor,
    pub config_pkg_id: PackageId,
    pub error_count: usize,
    pub diagnostics: Vec<String>,
}

pub(crate) fn release_session_bodies(fcu: &Fcu) {
    release_all_remaining_bodies(fcu);
}

/// Related diagnostic span extracted from FCU/frontend diagnostics for LSP.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FcuLspRelated {
    pub file: PathBuf,
    pub lo: usize,
    pub hi: usize,
    pub message: String,
}

/// Structured diagnostic with exact file path and byte offsets extracted from `fcu_driver`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FcuLspDiagnostic {
    pub file: Option<PathBuf>,
    pub lo: usize,
    pub hi: usize,
    pub severity: u32,
    pub code: Option<String>,
    pub message: String,
    pub related: Vec<FcuLspRelated>,
}

/// Complete silent FCU analysis result for `luna lsp`, preserving exact parity with `luna check`.
pub struct FcuLspAnalysis {
    pub snapshot: Option<FcuInspectSnapshot>,
    pub diagnostics: Vec<FcuLspDiagnostic>,
    pub ran_full_fcu: bool,
}

/// Live elaborated FCU snapshot retained for `luna inspect` and `luna query` operations.
///
/// Drops any still-live `BodyIr` allocations automatically when dropped.
pub struct FcuInspectSnapshot {
    pub fcu: Fcu,
    pub exec: FcuElabExecutor,
    pub primary_fcu_id: PackageId,
    pub primary_package: String,
    pub error_count: usize,
    pub diagnostics: Vec<String>,
}

impl Drop for FcuInspectSnapshot {
    fn drop(&mut self) {
        release_all_remaining_bodies(&self.fcu);
    }
}

/// Elaborate a source file or package and return a live [`FcuInspectSnapshot`] for
/// semantic inspection (`luna inspect item`, `luna inspect verify`, `luna query type`, etc.).
pub fn prepare_fcu_inspect_snapshot(
    entry: &Path,
    sysroot: &Path,
    cache_dir: &Path,
    jobs: usize,
    include_bodies: bool,
) -> Result<FcuInspectSnapshot, String> {
    let build_ctx = FlimgBuildContext::default();
    let sess = prepare_fcu_session(
        entry,
        sysroot,
        cache_dir,
        jobs,
        SessionBodies::Inspect { include_bodies },
        false,
        None,
        &FcuTargetSpec::host(),
        &build_ctx,
        false,
    )?;
    Ok(FcuInspectSnapshot {
        fcu: sess.fcu,
        exec: sess.exec,
        primary_fcu_id: sess.primary_fcu_id,
        primary_package: sess.primary_package,
        error_count: sess.error_count,
        diagnostics: sess.diagnostics,
    })
}

/// Run the exact `luna check` FCU pipeline (`macro_expander` -> `lex` -> `parse` -> `resolve` ->
/// `ast_lowering` -> `fcu_elab` + `fcu_verify`) silently for `luna lsp`, capturing structured
/// diagnostics at whichever stage emits them without writing to stdout/stderr.
pub fn analyze_path_fcu_for_lsp(
    entry: &Path,
    sysroot: &Path,
    cache_dir: &Path,
    jobs: usize,
) -> Result<FcuLspAnalysis, String> {
    let build_ctx = FlimgBuildContext::default();
    let target = FcuTargetSpec::host();
    match prepare_fcu_session_with_diagnostics(
        entry,
        sysroot,
        cache_dir,
        jobs,
        SessionBodies::Inspect {
            include_bodies: true,
        },
        false,
        None,
        &target,
        &build_ctx,
        false,
        SessionDiagnostics::Inspect,
    ) {
        Ok(sess) => {
            let structured = sess.structured_diagnostics;
            Ok(FcuLspAnalysis {
                snapshot: Some(FcuInspectSnapshot {
                    fcu: sess.fcu,
                    exec: sess.exec,
                    primary_fcu_id: sess.primary_fcu_id,
                    primary_package: sess.primary_package,
                    error_count: sess.error_count,
                    diagnostics: sess.diagnostics,
                }),
                diagnostics: structured,
                ran_full_fcu: true,
            })
        }
        Err(SessionPrepError::FrontendDiagnostics(diags)) => Ok(FcuLspAnalysis {
            snapshot: None,
            diagnostics: diags,
            ran_full_fcu: false,
        }),
        Err(err) => Err(err.into_message()),
    }
}

/// Invoke a top-level `comptime fn` (or evaluate a top-level `const`) named `entry_name`
/// on the pure-FCU `ComptimeVm`, returning a formatted result line for `luna comptime`.
pub fn invoke_comptime_entry_fcu(
    entry: &Path,
    sysroot: &Path,
    cache_dir: &Path,
    jobs: usize,
    entry_name: &str,
) -> Result<String, String> {
    invoke_comptime_entry_fcu_with_options(
        entry,
        sysroot,
        cache_dir,
        jobs,
        entry_name,
        None,
        &FlimgBuildContext::default(),
    )
}

/// Invoke a top-level `comptime fn` (or evaluate a top-level `const`) with explicit target and build context.
pub fn invoke_comptime_entry_fcu_with_options(
    entry: &Path,
    sysroot: &Path,
    cache_dir: &Path,
    jobs: usize,
    entry_name: &str,
    target: Option<&FcuTargetSpec>,
    build_ctx: &FlimgBuildContext,
) -> Result<String, String> {
    let default_target = FcuTargetSpec::host();
    let eff_target = target.unwrap_or(&default_target);
    let sess = prepare_fcu_session(
        entry,
        sysroot,
        cache_dir,
        jobs,
        SessionBodies::Build,
        false,
        None,
        eff_target,
        build_ctx,
        false,
    )?;
    if sess.error_count > 0 {
        emit_fcu_diagnostics_to_stderr(&sess.diagnostics);
        release_all_remaining_bodies(&sess.fcu);
        return Err(if sess.diagnostics.is_empty() {
            "compilation failed".into()
        } else {
            sess.diagnostics.join("")
        });
    }

    let mut target: Option<(DeclId, DeclKind)> = None;
    for raw in 0..sess.fcu.decls.decl_count() {
        let d = DeclId(raw);
        let Some(meta) = sess.fcu.decls.meta(d) else {
            continue;
        };
        if meta.pkg != sess.primary_fcu_id {
            continue;
        }
        let dname = sess.fcu.pool.sym_str(meta.name);
        let path_matches = sess
            .fcu
            .cold_meta
            .decl_path(d)
            .is_some_and(|p| p == entry_name || p.ends_with(&format!(".{entry_name}")));
        if dname != entry_name && !path_matches {
            continue;
        }
        match meta.kind {
            DeclKind::Function if meta.flags.contains(fcu::DeclFlags::IS_COMPTIME) => {
                target = Some((d, DeclKind::Function));
                break;
            }
            DeclKind::Const => {
                target = Some((d, DeclKind::Const));
            }
            _ => {}
        }
    }

    let Some((target_decl, kind)) = target else {
        release_all_remaining_bodies(&sess.fcu);
        return Err(format!(
            "comptime entry `{entry_name}` not found in primary package"
        ));
    };

    let mut pt = PerThread::new(&sess.fcu, ThreadId(0));
    let val_res = match kind {
        DeclKind::Function => sess.exec.eval_comptime_call(&mut pt, target_decl, &[]),
        DeclKind::Const => pt
            .ensure_const_val(target_decl, &sess.exec)
            .map(|cv| cv.val),
        _ => unreachable!(),
    };
    let rendered = match val_res {
        Ok(term) => match sess.fcu.pool.view(term) {
            TermData::ValInt(bi) => {
                let mut val: u128 = 0;
                for &limb in bi.limbs.iter().rev() {
                    val = (val << 32) | (limb as u128);
                }
                if bi.negative && val != 0 {
                    format!("-{val}\n")
                } else {
                    format!("{val}\n")
                }
            }
            TermData::ValBool(b) => format!("{b}\n"),
            TermData::ValChar(c) => format!("{c}\n"),
            TermData::ValString(s) => format!("{}\n", sess.fcu.pool.sym_str(s)),
            TermData::ValSymbol(s) => format!(".{}\n", sess.fcu.pool.sym_str(s)),
            TermData::ValUnit => "()\n".to_string(),
            TermData::ValFloat32(bits) => format!("{}\n", f32::from_bits(bits)),
            TermData::ValFloat64(bits) => format!("{}\n", f64::from_bits(bits)),
            _ => format!("{}\n", fcu_elab::type_display::format_term(&sess.fcu, term)),
        },
        Err(err) => {
            let msgs: Vec<String> = sess
                .fcu
                .diags
                .sorted_diagnostics()
                .into_iter()
                .map(|d| d.message)
                .collect();
            release_all_remaining_bodies(&sess.fcu);
            if !msgs.is_empty() {
                return Err(msgs.join("\n"));
            }
            return Err(format!(
                "comptime invocation of `{entry_name}` failed: {err:?}"
            ));
        }
    };
    release_all_remaining_bodies(&sess.fcu);
    Ok(rendered)
}

/// Check a Flurry source file or package (`entry`) against `sysroot` using the pure FCU pipeline
/// (`fcu_elab` + `fcu_verify` + `comptime_vm` + `fcu::flimg`, zero `nir::Package`), caching
/// immutable per-package `.flimg` images under `<cache_dir>/flimg/`.
pub fn check_path_fcu(
    entry: &Path,
    sysroot: &Path,
    cache_dir: &Path,
    jobs: usize,
) -> Result<FcuCheckReport, String> {
    check_path_fcu_for_target(entry, sysroot, cache_dir, jobs, None)
}

/// Check a Flurry source file or package (`entry`) for an explicit target platform.
pub fn check_path_fcu_for_target(
    entry: &Path,
    sysroot: &Path,
    cache_dir: &Path,
    jobs: usize,
    target: Option<&FcuTargetSpec>,
) -> Result<FcuCheckReport, String> {
    check_path_fcu_with_context(
        entry,
        sysroot,
        cache_dir,
        jobs,
        target,
        &FlimgBuildContext::default(),
    )
}

/// Check a Flurry source file or package (`entry`) with explicit target and build context
/// (build mode, optimization level, target triple/CPU, debug options).
pub fn check_path_fcu_with_context(
    entry: &Path,
    sysroot: &Path,
    cache_dir: &Path,
    jobs: usize,
    target: Option<&FcuTargetSpec>,
    build_ctx: &FlimgBuildContext,
) -> Result<FcuCheckReport, String> {
    let t_total = Instant::now();
    let default_target = FcuTargetSpec::host();
    let eff_target = target.unwrap_or(&default_target);
    let sess = match prepare_fcu_session_with_diagnostics(
        entry,
        sysroot,
        cache_dir,
        jobs,
        SessionBodies::Check,
        false,
        None,
        eff_target,
        build_ctx,
        build_ctx.debug.enabled(),
        SessionDiagnostics::Report,
    ) {
        Ok(sess) => sess,
        Err(SessionPrepError::Rejected(mut report)) => {
            report.total_ms = elapsed_ms(t_total);
            return Ok(*report);
        }
        Err(err) => return Err(err.into_message()),
    };

    // Capture streaming BodyIr telemetry before releasing remaining transparent bodies.
    let live_bodies_after_verify = sess.fcu.body_store.live_count();

    // Release any remaining cached transparent/generic/comptime `BodyIr` handles now that
    // `check_path_fcu` is complete so `BodyIrBudget::in_flight_bytes() == 0`!
    release_all_remaining_bodies(&sess.fcu);
    let dropped_bodies = sess.fcu.body_store.dropped_count();
    let in_flight_body_bytes = sess.fcu.body_store.in_flight_bytes();

    // Also compute OpenInstance reuse / hit rate from fast-path unit hits & interned instances.
    let open_instances_count = sess.fcu.open_instances.len();
    let total_lookups = sess.total_units_executed + sess.total_fast_hits;
    let open_instance_hit_rate = if total_lookups > 0 {
        (sess.total_fast_hits as f64) / (total_lookups as f64)
    } else {
        0.0
    };

    let (vm_hwm_kib, vm_rss_kib) = read_proc_mem_kib();
    let total_ms = elapsed_ms(t_total);

    Ok(FcuCheckReport {
        entry_path: entry.to_path_buf(),
        primary_package: sess.primary_package,
        jobs: sess.jobs,
        total_packages: sess.total_packages,
        mounted_flimg_packages: sess.mounted_flimg_packages,
        compiled_source_packages: sess.compiled_source_packages,
        written_flimg_paths: sess.written_flimg_paths,
        warm_resolve_hit: sess.warm_resolve_hit,
        discover_ms: sess.discover_ms,
        frontend_parse_ms: sess.frontend_parse_ms,
        frontend_resolve_ms: sess.frontend_resolve_ms,
        frontend_hir_ms: sess.frontend_hir_ms,
        ingest_and_mount_ms: sess.ingest_and_mount_ms,
        elab_and_verify_ms: sess.elab_and_verify_ms,
        flimg_write_ms: sess.flimg_write_ms,
        total_ms,
        roots_scheduled: sess.roots_scheduled,
        summaries_published: sess.fcu.summaries.len() as usize,
        primary_summaries_published: sess.primary_summaries_published,
        decl_count: sess.fcu.decls.decl_count(),
        live_bodies_after_verify,
        dropped_bodies,
        in_flight_body_bytes,
        open_instances_count,
        open_instance_hit_rate,
        total_units_executed: sess.total_units_executed,
        total_fast_hits: sess.total_fast_hits,
        diagnostic_count: sess.diagnostics.len(),
        error_count: sess.error_count,
        diagnostics: sess.diagnostics,
        vm_hwm_kib,
        vm_rss_kib,
        config_evaluations: sess.config_evaluations,
        config_cache_hits: sess.config_cache_hits,
        config_early_cutoffs: sess.config_early_cutoffs,
        recorded_build_observations: sess.recorded_build_observations,
    })
}

#[derive(Copy, Clone, PartialEq, Eq)]
enum SessionDiagnostics {
    Emit,
    Report,
    Dump,
    Inspect,
}

enum SessionPrepError {
    Rejected(Box<FcuCheckReport>),
    CorruptFlimgCache,
    FrontendDiagnostics(Vec<FcuLspDiagnostic>),
    Fatal(String),
}

impl SessionPrepError {
    fn into_message(self) -> String {
        match self {
            Self::CorruptFlimgCache => "persistent .flimg cache corruption after eviction".into(),
            Self::FrontendDiagnostics(_) | Self::Rejected(_) => {
                "frontend diagnostics failed".into()
            }
            Self::Fatal(msg) => msg,
        }
    }
}

impl From<String> for SessionPrepError {
    fn from(s: String) -> Self {
        Self::Fatal(s)
    }
}

#[derive(Clone, Copy)]
enum SessionBodies {
    Inspect { include_bodies: bool },
    Check,
    Build,
}

#[allow(clippy::too_many_arguments)]
fn prepare_fcu_session(
    entry: &Path,
    sysroot: &Path,
    cache_dir: &Path,
    jobs: usize,
    bodies: SessionBodies,
    include_dev_dependencies: bool,
    protocol_overrides: Option<(&str, &str)>,
    target: &FcuTargetSpec,
    build_ctx: &FlimgBuildContext,
    debug_sources: bool,
) -> Result<PreparedFcuSession, String> {
    prepare_fcu_session_with_diagnostics(
        entry,
        sysroot,
        cache_dir,
        jobs,
        bodies,
        include_dev_dependencies,
        protocol_overrides,
        target,
        build_ctx,
        debug_sources,
        SessionDiagnostics::Emit,
    )
    .map_err(SessionPrepError::into_message)
}

#[allow(clippy::too_many_arguments)]
fn prepare_fcu_session_with_diagnostics(
    entry: &Path,
    sysroot: &Path,
    cache_dir: &Path,
    jobs: usize,
    bodies: SessionBodies,
    include_dev_dependencies: bool,
    protocol_overrides: Option<(&str, &str)>,
    target: &FcuTargetSpec,
    build_ctx: &FlimgBuildContext,
    debug_sources: bool,
    mode: SessionDiagnostics,
) -> Result<PreparedFcuSession, SessionPrepError> {
    let prepare = |verify| {
        prepare_fcu_session_once(
            entry,
            sysroot,
            cache_dir,
            jobs,
            bodies,
            include_dev_dependencies,
            protocol_overrides,
            target,
            build_ctx,
            debug_sources,
            verify,
            mode,
        )
    };
    // Retry only after eviction, with full validation of every remaining chunk.
    match prepare(false) {
        Err(SessionPrepError::CorruptFlimgCache) => prepare(true),
        other => other,
    }
}

/// `SourceMap` has interior mutability and `SourceFile` stores Rc<String>.
/// Send only immutable views of the source to workers. A metadata-only prefix
/// reserves the original offsets, including the inter-file byte, so neither
/// AST spans nor diagnostic labels need a serial rebasing pass.
struct FrontendSource<'a> {
    name: &'a rustc_span::FileName,
    src: &'a str,
    start: rustc_span::BytePos,
}

impl<'a> FrontendSource<'a> {
    fn from_file(file: &'a rustc_span::SourceFile) -> Option<Self> {
        Some(Self {
            name: &file.name,
            src: file.src.as_deref()?.as_str(),
            start: file.start_pos,
        })
    }

    fn worker_map(&self) -> Option<rustc_span::SourceMap> {
        use rustc_span::{BytePos, FileName, SourceFileHash, SourceFileHashAlgorithm, SourceMap};
        let map = SourceMap::new(rustc_span::source_map::FilePathMapping::empty());
        if self.start.0 > 0 {
            static EMPTY_HASH: std::sync::OnceLock<SourceFileHash> = std::sync::OnceLock::new();
            let prefix_len = self.start.0 - 1;
            map.new_imported_source_file(
                FileName::Custom("dummy".into()),
                *EMPTY_HASH.get_or_init(|| SourceFileHash::new(SourceFileHashAlgorithm::Md5, "")),
                0,
                prefix_len as usize,
                Vec::new(),
                Vec::new(),
                Vec::new(),
                Vec::new(),
                BytePos(0),
                BytePos(prefix_len),
            );
        }
        let local = map.new_source_file(self.name.clone(), self.src.to_owned());
        // A second normalization can remove a second BOM or another CR.
        // Replay those unusual inputs on the original map.
        (local.start_pos == self.start && local.src.as_deref()?.len() == self.src.len())
            .then_some(map)
    }
}

struct HirWork<'a> {
    ast: &'a parse::ast::Ast,
    file: vfs::FileId,
    scope: resolve::ScopeId,
    source: Option<FrontendSource<'a>>,
    path: &'a Path,
    is_root: bool,
}

impl HirWork<'_> {
    fn lower_in_worker(
        &self,
        tree: &resolve::ModuleTree,
    ) -> Option<(hir::HirPackageBox, Vec<diagnostic::Diagnostic>)> {
        let map = self.source.as_ref()?.worker_map()?;
        let diag = diagnostic::DiagnosticContext::new_silent(&map);
        let package = self.lower(tree, &diag);
        let diagnostics = diag.diagnostics().to_vec();
        Some((package, diagnostics))
    }

    fn lower(
        &self,
        tree: &resolve::ModuleTree,
        diag: &diagnostic::DiagnosticContext<'_>,
    ) -> hir::HirPackageBox {
        hir::HirPackageBox::new(|arena| {
            let mut package = hir::Package::new();
            let mut resolver = resolve::Resolver::new(tree);
            ast_lowering::lower_to_hir(
                self.ast,
                self.file,
                arena,
                diag.source_map(),
                diag,
                &mut package,
                &mut resolver,
                self.scope,
            );
            package
        })
    }
}

#[allow(clippy::too_many_arguments)]
fn prepare_fcu_session_once(
    entry: &Path,
    sysroot: &Path,
    cache_dir: &Path,
    jobs: usize,
    bodies: SessionBodies,
    include_dev_dependencies: bool,
    protocol_overrides: Option<(&str, &str)>,
    target: &FcuTargetSpec,
    build_ctx: &FlimgBuildContext,
    debug_sources: bool,
    verify_all_flimg_chunks: bool,
    mode: SessionDiagnostics,
) -> Result<PreparedFcuSession, SessionPrepError> {
    let effective_jobs = jobs.clamp(1, fcu::MAX_THREADS);

    if !crate::pkg::sysroot::is_valid_minimal_sysroot_dir(sysroot) {
        return Err(SessionPrepError::Fatal(format!(
            "invalid sysroot '{}': expected a directory containing builtin/",
            sysroot.display()
        )));
    }

    // Share one unified `.flimg` cache across `check`, `build`, and `test`: every `.flimg`
    // embeds demand-paged `FHF1` HIR payloads (zero-copy mmap'd; never decoded unless a
    // downstream package actually invokes an upstream `comptime fn`/`derive fn`/generic body).
    let flimg_dir = cache_dir.join("flimg");
    let flimg_objects_dir = flimg_dir.join("objects");
    fs::create_dir_all(&flimg_objects_dir).map_err(|e| {
        format!(
            "cannot create flimg cache directory '{}': {e}",
            flimg_objects_dir.display()
        )
    })?;

    // ── Phase 1: Discover package DAG, source files, and decoupled candidate slot keys ──
    let t_disc = Instant::now();
    let graph = discover_fcu_package_graph(
        entry,
        sysroot,
        cache_dir,
        effective_jobs,
        target,
        build_ctx,
        include_dev_dependencies,
    )?;
    let pkg_sources = discover_and_hash_package_sources(&graph, effective_jobs)?;
    let pkg_file_digests: Vec<[u8; 32]> = pkg_sources.iter().map(hash_pkg_files_digest).collect();
    let lang_items_digest = hash_language_items_conf(sysroot);

    // Build immutable per-package `BuildInstanceTable` snapshot BEFORE probing candidates
    // so every candidate `.flimg` revalidates its `BuildObservationsSection` against the
    // exact defining-package instances for this fresh mount.
    let res_id_to_idx: BTreeMap<u32, usize> = graph
        .packages
        .iter()
        .enumerate()
        .map(|(i, p)| (p.resolution_id, i))
        .collect();
    let pre_mount_instances = build_graph_instance_table(&graph, &res_id_to_idx, target, build_ctx);
    let pkg_instances_vec =
        collect_graph_build_instances(&graph, &res_id_to_idx, target, build_ctx);

    let primary_idx = graph
        .sysroot_primary
        .unwrap_or_else(|| graph.packages.len().saturating_sub(1));
    let upstream_count = primary_idx;
    let split_resolution = graph
        .preludes
        .iter()
        .all(|&id| (id as usize) < upstream_count);
    let include_bodies = match bodies {
        SessionBodies::Inspect { include_bodies } => include_bodies,
        SessionBodies::Check => false,
        SessionBodies::Build => true,
    };
    let allow_primary_flimg_cache = !include_bodies
        && !debug_sources
        && protocol_overrides.is_none()
        && mode == SessionDiagnostics::Report
        && graph.sysroot_primary.is_none();

    let sysroot_generation = compute_sysroot_generation_key(
        &graph,
        &pkg_file_digests,
        target,
        build_ctx,
        lang_items_digest.as_ref(),
    );

    // Probe multi-candidate slots in topological order (`0..graph.packages.len()`),
    // revalidating each candidate's recorded `BuildObservation`s against `pre_mount_instances`.
    let n_pkgs = graph.packages.len();
    let mut pkg_slot_keys: Vec<[u8; 32]> = vec![[0u8; 32]; n_pkgs];
    let mut selected_pkg_digests: Vec<[u8; 32]> = vec![[0u8; 32]; n_pkgs];
    let mut candidates: Vec<Option<FlimgCandidate>> = (0..n_pkgs).map(|_| None).collect();
    let mut evicted_corrupt_flimg = false;

    for idx in 0..n_pkgs {
        let mut all_deps_hit = true;
        for edge in graph
            .dependencies
            .iter()
            .filter(|e| e.requester == graph.packages[idx].resolution_id)
        {
            if let Some(&prov_idx) = res_id_to_idx.get(&edge.provider)
                && prov_idx < idx
                && candidates[prov_idx].is_none()
            {
                all_deps_hit = false;
            }
        }
        let slot_key = compute_single_package_slot_key(
            idx,
            &graph,
            &pkg_file_digests[idx],
            &res_id_to_idx,
            &selected_pkg_digests,
            &sysroot_generation,
            target,
            build_ctx,
            lang_items_digest.as_ref(),
        )?;
        pkg_slot_keys[idx] = slot_key;
        selected_pkg_digests[idx] = slot_key;

        let can_probe = !debug_sources
            && all_deps_hit
            && (idx < upstream_count || (idx == primary_idx && allow_primary_flimg_cache));
        if can_probe {
            match probe_revalidated_flimg_candidate(
                &flimg_dir,
                &slot_key,
                graph.packages[idx].identity,
                &pre_mount_instances,
                verify_all_flimg_chunks,
            ) {
                CandidateProbeOutcome::Hit(candidate) => {
                    selected_pkg_digests[idx] = candidate.image.header().pkg_merkle_key;
                    candidates[idx] = Some(candidate);
                }
                CandidateProbeOutcome::Miss { evicted_corrupt } => {
                    if evicted_corrupt {
                        evicted_corrupt_flimg = true;
                    }
                }
            }
        }
    }

    // Propagate cache misses across `graph.dependencies` (including mutual sysroot edges)
    // so no mounted `.flimg` ever precedes an uncached dependency in `Fcu` ingestion.
    loop {
        let mut changed = false;
        for edge in &graph.dependencies {
            let (Some(&req_idx), Some(&prov_idx)) = (
                res_id_to_idx.get(&edge.requester),
                res_id_to_idx.get(&edge.provider),
            ) else {
                continue;
            };
            if candidates[req_idx].is_some() && candidates[prov_idx].is_none() {
                candidates[req_idx] = None;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }

    let upstream_hits: Vec<_> = candidates[..upstream_count]
        .iter()
        .map(Option::is_some)
        .collect();
    let primary_hit = candidates[primary_idx].is_some();
    let upstream_resolve_key =
        compute_upstream_resolve_key(&graph, &selected_pkg_digests, upstream_count);
    let discover_ms = elapsed_ms(t_disc);
    let all_upstream_flimg_hit = upstream_hits.iter().all(|&hit| hit);

    // Check cached upstream `resolve::PackageSetBase` (`.flres`).
    let flres_path = flimg_dir.join(format!(
        "{}.flres",
        flurry_hash::hex_encode(&upstream_resolve_key)
    ));
    if evicted_corrupt_flimg && flres_path.is_file() {
        let _ = fs::remove_file(&flres_path);
    }
    let t_flres = Instant::now();
    let cached_resolve_base = if split_resolution && all_upstream_flimg_hit && flres_path.is_file()
    {
        let decoded = fs::read(&flres_path)
            .ok()
            .and_then(|bytes| resolve::decode_package_set_base(&bytes).ok())
            .filter(|base| {
                base.upstream_ids.len() == upstream_count
                    && base
                        .upstream_ids
                        .iter()
                        .enumerate()
                        .all(|(i, &id)| id == graph.packages[i].resolution_id)
            });
        if decoded.is_none() {
            let _ = fs::remove_file(&flres_path);
        }
        decoded
    } else {
        None
    };
    let flres_decode_ms = elapsed_ms(t_flres);
    if flres_decode_ms > 0.05 {
        crate::timings::record_ms("fcu.flres_decode", flres_decode_ms);
    }
    let warm_resolve_hit = cached_resolve_base.is_some();

    // ── Phase 2: Front-End Lex + Builtin-Macro Expand + Parse ───────────────────────────
    let t_parse = Instant::now();
    let source_map =
        rustc_span::source_map::SourceMap::new(rustc_span::source_map::FilePathMapping::empty());
    // Reserve BytePos(0)..BytePos(1) so zero-width spans at byte 0 never collide with DUMMY_SP.
    let _ = source_map.new_source_file(rustc_span::FileName::Custom("dummy".into()), " ".into());
    let diag_ctx = if mode != SessionDiagnostics::Emit {
        diagnostic::DiagnosticContext::new_silent(&source_map)
    } else {
        diagnostic::DiagnosticContext::new(&source_map)
    };

    // A failed frontend is a compilation result, even when no FCU exists yet.
    // Render while the source map and all source overlays are still alive.
    let reject_frontend = |stage: &str| match mode {
        SessionDiagnostics::Emit => {
            SessionPrepError::Fatal(crate::diagnostic_render::failure_summary(&diag_ctx, stage))
        }
        SessionDiagnostics::Inspect => SessionPrepError::FrontendDiagnostics(
            extract_structured_frontend_diagnostics(&source_map, &diag_ctx),
        ),
        SessionDiagnostics::Report | SessionDiagnostics::Dump => {
            let diagnostics: Vec<_> = diag_ctx
                .diagnostics()
                .iter()
                .map(|d| diag_ctx.render_to_string(d))
                .collect();
            let (vm_hwm_kib, vm_rss_kib) = read_proc_mem_kib();
            SessionPrepError::Rejected(Box::new(FcuCheckReport {
                entry_path: entry.to_path_buf(),
                primary_package: graph.packages[primary_idx].name.clone(),
                jobs: effective_jobs,
                total_packages: graph.packages.len(),
                warm_resolve_hit,
                discover_ms,
                error_count: diag_ctx.error_count(),
                diagnostic_count: diagnostics.len(),
                diagnostics,
                vm_hwm_kib,
                vm_rss_kib,
                ..FcuCheckReport::default()
            }))
        }
    };

    let parse_start_idx = if warm_resolve_hit { primary_idx } else { 0 };
    let mut vfs_inputs: Vec<(u32, vfs::Vfs)> =
        Vec::with_capacity(graph.packages.len() - parse_start_idx);
    let mut upstream_source_end_pos = 0u32;

    for (pkg_idx, src_info) in pkg_sources.into_iter().enumerate() {
        if pkg_idx < parse_start_idx {
            // Drop cached upstream package source buffers immediately on warm resolve hits.
            continue;
        }
        let pkg = &graph.packages[pkg_idx];
        let mut vfs = vfs::Vfs::new(&pkg.name, src_info.directory);

        for (file_i, file_rec) in src_info.files.into_iter().enumerate() {
            let sf = source_map.new_source_file(
                rustc_span::FileName::Real(rustc_span::RealFileName::LocalPath(file_rec.full_path)),
                file_rec.text,
            );
            let fid = vfs.add_file(file_rec.rel_path, sf);
            if file_i == 0 {
                vfs.selected_root = Some(fid);
            }
        }
        vfs.source_directories = src_info.directories;

        if pkg_idx < upstream_count {
            upstream_source_end_pos = source_map.files().last().map_or(0, |f| {
                f.start_pos
                    .0
                    .saturating_add(f.src.as_deref().map_or(0, |s| s.len() as u32))
            });
        }
        vfs_inputs.push((pkg.resolution_id, vfs));
    }

    // Parallel per-file builtin-macro expansion & parsing across `effective_jobs` threads.
    // Borrow `&str` directly from `vfs_inputs` (immutable during parallel parsing) so
    // `parse_work` incurs zero source-buffer copies.
    struct ParseWork<'a> {
        vfs_slot: usize,
        file_id: vfs::FileId,
        source: FrontendSource<'a>,
    }
    let parsed_results = {
        let mut parse_work = Vec::new();
        for (vfs_slot, (_, vfs)) in vfs_inputs.iter().enumerate() {
            for (file_id, entry) in vfs.files() {
                let Some(source) = FrontendSource::from_file(&entry.source_file) else {
                    continue;
                };
                parse_work.push(ParseWork {
                    vfs_slot,
                    file_id,
                    source,
                });
            }
        }

        let asts = parallel_map_ordered(&parse_work, effective_jobs, |item| -> Result<_, ()> {
            let Some(local_sm) = item.source.worker_map() else {
                return Ok(None);
            };
            let local_sf = local_sm.lookup_source_file(item.source.start);
            let local_diag = diagnostic::DiagnosticContext::new_silent(&local_sm);
            let mut budget = macro_expander::MacroBudget::default();
            let Ok((expanded, lex_errors)) =
                macro_expander::expand_source_file(&local_sm, &local_sf, &mut budget)
            else {
                return Ok(None);
            };
            if expanded.expanded || !lex_errors.is_empty() {
                return Ok(None);
            }
            let mut parser = parse::parser::Parser::new(
                &local_sm,
                expanded.tokens,
                expanded.symbols,
                expanded.start_pos,
            );
            let ok = parser.parse(&local_diag);
            if !ok || !parser.warnings().is_empty() || local_diag.has_errors() {
                return Ok(None);
            }
            let ast = parser.finalize();
            if ast.validate_structure().is_err() {
                return Ok(None);
            }
            Ok(Some(ast))
        })
        .expect("parallel parser workers never fail");

        parse_work
            .into_iter()
            .zip(asts)
            .map(|(w, ast)| (w.vfs_slot, w.file_id, ast))
            .collect::<Vec<_>>()
    };

    for (vfs_slot, file_id, maybe_ast) in parsed_results {
        if let Some(ast) = maybe_ast {
            vfs_inputs[vfs_slot].1.set_ast(file_id, ast);
        } else {
            // Sequential fallback with full diagnostics on error or builtin macro expansion.
            let sf = vfs_inputs[vfs_slot].1.file(file_id).source_file.clone();
            let mut budget = macro_expander::MacroBudget::default();
            let (expanded, lex_errors) =
                match macro_expander::expand_source_file(&source_map, &sf, &mut budget) {
                    Ok(ok) => ok,
                    Err(err) => {
                        err.emit(&diag_ctx, sf.start_pos);
                        return Err(reject_frontend("macro expansion"));
                    }
                };
            for err in &lex_errors {
                err.emit(&diag_ctx, sf.start_pos);
            }
            if diag_ctx.has_errors() {
                return Err(reject_frontend("lexing"));
            }
            let mut parser = parse::parser::Parser::new(
                &source_map,
                expanded.tokens,
                expanded.symbols,
                expanded.start_pos,
            );
            parser.parse(&diag_ctx);
            if diag_ctx.has_errors() {
                return Err(reject_frontend("parsing"));
            }
            let ast = parser.finalize();
            ast.validate_structure().map_err(|e| e.to_string())?;
            vfs_inputs[vfs_slot].1.set_ast(file_id, ast);
        }
    }
    let frontend_parse_ms = elapsed_ms(t_parse);

    // ── Phase 3: Early Name Resolution (`resolve`) ──────────────────────────────────────
    let t_resolve = Instant::now();
    let mut vfs_refs: Vec<(u32, &mut vfs::Vfs)> =
        vfs_inputs.iter_mut().map(|(id, vfs)| (*id, vfs)).collect();

    let is_ephemeral_nocache = cache_dir
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.starts_with("luna-nocache-"));

    // A miss still has a provisional slot key. Preserve the encoded
    // base until the upstream packages have their final identities.
    let mut pending_resolve = None;
    let resolved = if let Some(base) = cached_resolve_base {
        resolve::extend_package_set_with_downstream(
            base,
            &source_map,
            &diag_ctx,
            &mut vfs_refs,
            &graph.dependencies,
            graph.builtin_res_id,
            &graph.preludes,
        )
        .map_err(|e| {
            e.emit(&diag_ctx, rustc_span::BytePos(0));
            reject_frontend("package resolution")
        })?
    } else if split_resolution && upstream_count > 0 {
        let upstream_edges: Vec<resolve::DependencyEdge> = graph
            .dependencies
            .iter()
            .filter(|e| e.requester < upstream_count as u32 && e.provider < upstream_count as u32)
            .cloned()
            .collect();
        let base = resolve::build_package_set_base(
            &source_map,
            &diag_ctx,
            &mut vfs_refs[..upstream_count],
            &upstream_edges,
            graph.builtin_res_id,
            &graph.preludes,
            upstream_source_end_pos,
        )
        .map_err(|e| {
            e.emit(&diag_ctx, rustc_span::BytePos(0));
            reject_frontend("package resolution")
        })?;
        if !is_ephemeral_nocache && base.tree.errors.is_empty() && !diag_ctx.has_errors() {
            pending_resolve = Some(resolve::encode_package_set_base_for_downstream(&base));
        }
        resolve::extend_package_set_with_downstream(
            base,
            &source_map,
            &diag_ctx,
            &mut vfs_refs[upstream_count..],
            &graph.dependencies,
            graph.builtin_res_id,
            &graph.preludes,
        )
        .map_err(|e| {
            e.emit(&diag_ctx, rustc_span::BytePos(0));
            reject_frontend("package resolution")
        })?
    } else {
        resolve::build_package_set_with_preludes(
            &source_map,
            &diag_ctx,
            &mut vfs_refs,
            &graph.dependencies,
            graph.builtin_res_id,
            &graph.preludes,
        )
        .map_err(|e| {
            e.emit(&diag_ctx, rustc_span::BytePos(0));
            reject_frontend("package resolution")
        })?
    };

    for error in &resolved.tree.errors {
        error.emit(&diag_ctx, rustc_span::BytePos(0));
    }
    if diag_ctx.has_errors() {
        return Err(reject_frontend("package resolution"));
    }
    let frontend_resolve_ms = elapsed_ms(t_resolve);

    // ── Phase 4: Per-File AST -> HIR Lowering (ONLY for uncached/dirty packages!) ───────
    // Zero whole-world `hir::Package` merge: every file lowers into its own `HirPackageBox`!
    let t_hir = Instant::now();
    struct LoweredFile {
        file_path: String,
        module_path: Vec<String>,
        is_pkg_root: bool,
        hir_box: hir::HirPackageBox,
    }
    struct LoweredPackage {
        pkg_idx: usize,
        files: Vec<LoweredFile>,
    }

    let mut lowered_packages: Vec<LoweredPackage> = Vec::new();
    for pkg_idx in 0..graph.packages.len() {
        let is_cached_hit = candidates[pkg_idx].is_some();
        if is_cached_hit {
            // Skip HIR lowering completely for revalidated `.flimg` hits!
            continue;
        }
        let vfs_slot = pkg_idx - parse_start_idx;
        let (res_id, vfs) = &vfs_inputs[vfs_slot];
        let file_offset = resolved.file_offsets[res_id];
        let selected_root = vfs.selected_root;
        let mut work = Vec::new();
        for (local_fid, entry) in vfs.files() {
            let global_fid = vfs::FileId::from_raw(local_fid.raw() + file_offset);
            let Some(&file_scope) = resolved.tree.file_scopes.get(&global_fid) else {
                continue;
            };
            let ast = vfs
                .get_ast(local_fid)
                .ok_or_else(|| format!("AST unavailable for '{}'", entry.rel_path.display()))?;
            // Expanded ASTs may refer to both generated and original files.
            // Keep them on the complete session map.
            let source = FrontendSource::from_file(&entry.source_file)
                .filter(|source| source.start == ast.file_byte_pos);
            work.push(HirWork {
                ast,
                file: global_fid,
                scope: file_scope,
                source,
                path: &entry.rel_path,
                is_root: selected_root == Some(local_fid),
            });
        }
        work.sort_by_key(|item| item.path);

        // The tree is immutable, each worker owns its arena, ribs and diagnostics.
        // Keep a package barrier: report all errors in the first rejected package
        // in canonical file order and never start the following package.
        let tree = &resolved.tree;
        let parallel = effective_jobs > 1 && work.len() > 1;
        let results = parallel_map_ordered(&work, effective_jobs, |item| -> Result<_, ()> {
            if !parallel {
                return Ok(None);
            }
            Ok(item.lower_in_worker(tree))
        })
        .expect("HIR worker failures are reported through diagnostics");
        let mut lowered_files = Vec::with_capacity(work.len());
        for (item, result) in work.into_iter().zip(results) {
            let hir_box = match result {
                Some((package, diagnostics)) => {
                    for diagnostic in diagnostics {
                        diag_ctx.emit(diagnostic);
                    }
                    package
                }
                None => item.lower(tree, &diag_ctx),
            };
            lowered_files.push(LoweredFile {
                file_path: item.path.to_string_lossy().replace('\\', "/"),
                module_path: derive_module_path(item.path, item.is_root),
                is_pkg_root: item.is_root,
                hir_box,
            });
        }

        if diag_ctx.has_errors() {
            return Err(reject_frontend("HIR lowering"));
        }

        lowered_packages.push(LoweredPackage {
            pkg_idx,
            files: lowered_files,
        });
    }
    let frontend_hir_ms = elapsed_ms(t_hir);

    // ── Phase 5: Mount Cached Upstream `.flimg`s & Ingest Dirty Per-File HIRs into `Fcu` ─
    let t_ingest = Instant::now();
    let mut fcu = Fcu::with_config(FcuConfig {
        num_threads: effective_jobs,
        track_deps: true,
        target_pointer_bits: target.pointer_bits,
        target_arch: target.arch.clone(),
        target_os: target.os.clone(),
        target_features: target.features.clone(),
        ..FcuConfig::default()
    });
    if mode == SessionDiagnostics::Inspect {
        fcu.cold_meta.literal_impls = Some(Default::default());
    }
    let mut ingest_report = IngestReport::default();
    let mut pkg_idx_to_fcu_id: Vec<Option<PackageId>> = vec![None; graph.packages.len()];
    let mut mounted_flimg_packages = Vec::new();
    let mut compiled_source_packages = Vec::new();

    // Compute each package's root `resolve::DefId.index` base so mounted/exported `.flimg`
    // images remain position-independent across different dependency graphs and sibling sets.
    let pkg_def_base_for = |res_id: u32| -> Option<u32> {
        let pkg_scope_id = *resolved.package_scopes.get(&res_id)?;
        let pkg_scope = resolved.tree.scope_tree.get(pkg_scope_id)?;
        if let Some(root_id) = pkg_scope.parent
            && let Some(root_scope) = resolved.tree.scope_tree.get(root_id)
        {
            return Some(root_scope.owner_def.index);
        }
        Some(pkg_scope.owner_def.index)
    };

    // First mount all revalidated `.flimg` hits in topological order from their original mappings.
    for (pkg_idx, candidate) in candidates.into_iter().enumerate() {
        if let Some(FlimgCandidate {
            path: flimg_path,
            image,
        }) = candidate
        {
            let pkg = &graph.packages[pkg_idx];
            let is_primary = pkg_idx == primary_idx;
            let flags = default_package_flags(&pkg.name, is_primary, !is_primary);
            let def_binding =
                pkg_def_base_for(pkg.resolution_id).map(|def_base| (pkg.resolution_id, def_base));
            let fcu_pkg_id = match mount_mapped_flimg(
                &mut fcu,
                &pkg.name,
                pkg.identity,
                flags,
                selected_pkg_digests[pkg_idx],
                image,
                def_binding,
                &mut ingest_report,
            ) {
                Ok(id) => id,
                Err(e) => {
                    let _ = fs::remove_file(&flimg_path);
                    let _ = fs::remove_file(&flres_path);
                    if !verify_all_flimg_chunks {
                        return Err(SessionPrepError::CorruptFlimgCache);
                    }
                    return Err(SessionPrepError::Fatal(format!(
                        "failed to mount .flimg '{}' for package '{}': {e}",
                        flimg_path.display(),
                        pkg.name
                    )));
                }
            };
            pkg_idx_to_fcu_id[pkg_idx] = Some(fcu_pkg_id);
            mounted_flimg_packages.push(pkg.name.clone());
        }
    }

    // Next ingest all uncached upstream packages + primary package from per-file HIRs!
    {
        let mut source_inputs = Vec::with_capacity(lowered_packages.len());
        let mut source_pkg_indices = Vec::with_capacity(lowered_packages.len());
        for lp in &lowered_packages {
            let pkg = &graph.packages[lp.pkg_idx];
            let is_primary = lp.pkg_idx == primary_idx;
            let flags = default_package_flags(&pkg.name, is_primary, !is_primary);
            let files: Vec<HirFileInput<'_, '_>> = lp
                .files
                .iter()
                .map(|lf| HirFileInput {
                    file_path: lf.file_path.clone(),
                    module_path: lf.module_path.clone(),
                    is_pkg_root: lf.is_pkg_root,
                    hir: lf.hir_box.package(),
                })
                .collect();
            source_inputs.push(PackageInput {
                name: pkg.name.clone(),
                semantic_id: pkg.identity,
                flags,
                merkle_key: selected_pkg_digests[lp.pkg_idx],
                source: PackageSource::SourceFiles { files },
            });
            source_pkg_indices.push(lp.pkg_idx);
            compiled_source_packages.push(pkg.name.clone());
        }

        let before_pkg_len = ingest_report.packages.len();
        ingest_packages_into(&mut fcu, source_inputs, &mut ingest_report);
        for (offset, pkg_idx) in source_pkg_indices.into_iter().enumerate() {
            pkg_idx_to_fcu_id[pkg_idx] = Some(ingest_report.packages[before_pkg_len + offset]);
        }
    }
    for (idx, pkg) in graph.packages.iter().enumerate() {
        if let (Some(id), Some(version)) = (pkg_idx_to_fcu_id[idx], graph.versions.get(&pkg.name)) {
            fcu.cold_meta
                .package_versions
                .write()
                .insert(id, version.clone());
        }
    }
    // Register per-file byte-offset -> (file_path, 1-based line) tables in `fcu.cold_meta`
    // for `ImplicitPassing` (`__file__` / `__line__`) and call-site diagnostics.
    for sf in source_map.files().iter() {
        let Some(src) = sf.src.as_ref() else {
            continue;
        };
        let file_path = match &sf.name {
            rustc_span::FileName::Real(rustc_span::RealFileName::LocalPath(p)) => {
                p.to_string_lossy().replace('\\', "/")
            }
            rustc_span::FileName::Custom(s) if s == "dummy" => continue,
            other => format!("{other:?}"),
        };
        let start = sf.start_pos.0;
        let end = start.saturating_add(src.len() as u32);
        let mut line_starts = vec![start];
        for (i, &b) in src.as_bytes().iter().enumerate() {
            if b == b'\n' {
                line_starts.push(start.saturating_add((i + 1) as u32));
            }
        }
        fcu.cold_meta
            .register_source_file_lines(fcu::SourceFileLineIndex {
                file_path,
                start_pos: start,
                end_pos: end,
                line_starts,
            });
    }
    // Drop per-file `hir::Package` arenas immediately — `Fcu::hir` now holds compact `OwnedFileHir`!
    drop(lowered_packages);
    let ingest_and_mount_ms = elapsed_ms(t_ingest);

    // Invert `def_to_decl` for `.flimg` export provenance (`DeclId -> (def_pkg, def_index)`).
    let mut decl_to_def: HashMap<DeclId, (u32, u32)> = HashMap::new();
    for (&def_id, &decl_id) in &ingest_report.def_to_decl {
        decl_to_def.insert(decl_id, def_id);
    }

    // Freeze ModuleTree for lock-free, allocation-free trait & module lookups during parallel elaboration.
    fcu.modules.freeze();

    // Register immutable per-package `BuildInstance`s for this fresh mount and freeze before elaboration.
    for (idx, inst) in pkg_instances_vec.into_iter().enumerate() {
        if let Some(fcu_pkg_id) = pkg_idx_to_fcu_id[idx] {
            fcu.build_instances.register(fcu_pkg_id, inst);
        }
    }
    fcu.build_instances.freeze();

    // ── Phase 6: Demand-Driven Parallel `fcu_elab` + `fcu_verify` ──────────────────────
    // And atomic `.flimg` emission for every freshly verified upstream package!
    let t_elab = Instant::now();
    let exec = match bodies {
        SessionBodies::Inspect { .. } => FcuElabExecutor::new(!include_bodies),
        SessionBodies::Check | SessionBodies::Build => {
            FcuElabExecutor::for_batch_compilation(!include_bodies)
        }
    };

    // Register well-known NormalFormRole bindings if present (generic — zero name special-casing
    // inside SemanticPool, purely driver-bound roles matching `AGENTS.md` §5).
    for (&(_pkg_id, ref name), &decl_id) in &ingest_report.name_to_decl {
        match name.as_str() {
            "Tuple" => {
                exec.register_normal_form_role(decl_id, semantic_pool::NormalFormRole::Tuple)
            }
            "List" => exec.register_normal_form_role(decl_id, semantic_pool::NormalFormRole::List),
            "Array" => {
                exec.register_normal_form_role(decl_id, semantic_pool::NormalFormRole::Array)
            }
            "MaybeUninitStorage" => exec.register_normal_form_role(
                decl_id,
                semantic_pool::NormalFormRole::MaybeUninitStorage,
            ),
            "ManuallyDropStorage" => exec.register_normal_form_role(
                decl_id,
                semantic_pool::NormalFormRole::ManuallyDropStorage,
            ),
            "SimdStorage" => {
                exec.register_normal_form_role(decl_id, semantic_pool::NormalFormRole::SimdVector)
            }
            "Pointer" => {
                exec.register_normal_form_role(decl_id, semantic_pool::NormalFormRole::Pointer)
            }
            "Optional" => {
                exec.register_normal_form_role(decl_id, semantic_pool::NormalFormRole::Optional)
            }
            "ErrorQualified" => exec
                .register_normal_form_role(decl_id, semantic_pool::NormalFormRole::ErrorQualified),
            _ => {}
        }
    }

    let mut total_roots_scheduled = 0usize;
    let mut total_units_executed = 0u64;
    let mut total_fast_hits = 0u64;
    let mut flimg_write_ms = 0.0f64;
    let mut written_flimg_paths = Vec::new();

    // 6a. Elaborate & verify each uncached upstream package in topological order, then write its `.flimg`.
    for pkg_idx in 0..upstream_count {
        if upstream_hits[pkg_idx] {
            continue;
        }
        let Some(fcu_pkg_id) = pkg_idx_to_fcu_id[pkg_idx] else {
            continue;
        };
        let roots = collect_package_check_roots(&fcu, fcu_pkg_id);
        total_roots_scheduled += roots.len();
        let rep = elaborate_and_check_fcu_with_executor(&fcu, &exec, &roots, effective_jobs);
        for st in &rep.thread_stats {
            total_units_executed += st.units_executed;
            total_fast_hits += st.units_hit_fast;
        }

        // Write immutable `.flimg` atomically via `FlimgBuilder::write_content_addressed(...)`
        // into multi-candidate slot storage if this upstream package verified cleanly!
        if !rep.has_errors() && !is_ephemeral_nocache {
            let t_w = Instant::now();
            // Recompute slot key using actual published upstream candidate digests.
            let slot_key = compute_single_package_slot_key(
                pkg_idx,
                &graph,
                &pkg_file_digests[pkg_idx],
                &res_id_to_idx,
                &selected_pkg_digests,
                &sysroot_generation,
                target,
                build_ctx,
                lang_items_digest.as_ref(),
            )?;
            pkg_slot_keys[pkg_idx] = slot_key;
            let obs = fcu.build_observations.observations_for_pkg(fcu_pkg_id);
            let obs_digest = Sha256::digest(&fcu::encode_build_observations(&obs));
            let cand_merkle = flimg_candidate_key(&slot_key, &obs_digest);
            selected_pkg_digests[pkg_idx] = cand_merkle;

            let mut builder = {
                let _t = crate::timings::phase("fcu.flimg_export");
                let pkg_def_base = pkg_def_base_for(graph.packages[pkg_idx].resolution_id);
                export_package_to_flimg_with_exec(
                    &fcu,
                    fcu_pkg_id,
                    cand_merkle,
                    &decl_to_def,
                    pkg_def_base,
                    true,
                    Some(&exec),
                )
            };
            let (obj_path, _digest) = {
                let _t = crate::timings::phase("fcu.flimg_write_disk");
                builder
                    .write_content_addressed(&flimg_objects_dir)
                    .map_err(|e| {
                        format!(
                            "failed to write .flimg for upstream package '{}': {e}",
                            graph.packages[pkg_idx].name
                        )
                    })?
            };
            let slot_cand_path = flimg_slot_candidate_path(&flimg_dir, &slot_key, &obs_digest);
            link_or_copy_atomic(&obj_path, &slot_cand_path)?;
            written_flimg_paths.push(slot_cand_path);
            flimg_write_ms += elapsed_ms(t_w);
        }
    }

    // Every upstream package must either have passed the probe or
    // completed verification and publication in this session.
    if let Some(encoded) = pending_resolve
        && written_flimg_paths.len() == upstream_hits.iter().filter(|&&hit| !hit).count()
    {
        let digest = compute_upstream_resolve_key(&graph, &selected_pkg_digests, upstream_count);
        let path = flimg_dir.join(format!("{}.flres", flurry_hash::hex_encode(&digest)));
        let _ = write_bytes_atomic(&path, &encoded);
    }

    // Apply explicit CLI `--copy-protocol` / `--drop-protocol` trait bindings after upstream
    // sysroot packages have verified against `builtin.Copy` / `builtin.Drop`, right before
    // verifying and lowering the primary package.
    if let Some((copy_sel, drop_sel)) = protocol_overrides {
        let primary_fcu = pkg_idx_to_fcu_id[primary_idx];
        let resolve_trait_selector = |sel: &str| -> Option<DeclId> {
            let stripped_input = sel.strip_prefix("input.");
            let last_seg = sel.rsplit('.').next().unwrap_or(sel);
            for (&(pkg_id, ref name), &decl_id) in &ingest_report.name_to_decl {
                if fcu
                    .decls
                    .meta(decl_id)
                    .is_none_or(|m| m.kind != fcu::DeclKind::Trait)
                {
                    continue;
                }
                if let Some(target_in_primary) = stripped_input
                    && Some(pkg_id) == primary_fcu
                    && name == target_in_primary
                {
                    return Some(decl_id);
                }
                if fcu.cold_meta.decl_path(decl_id).is_some_and(|p| p == sel) {
                    return Some(decl_id);
                }
                if Some(pkg_id) == primary_fcu && name == last_seg {
                    return Some(decl_id);
                }
            }
            None
        };
        if let Some(d) = resolve_trait_selector(copy_sel) {
            fcu.protocols.copy_trait = Some(d);
        }
        if let Some(d) = resolve_trait_selector(drop_sel) {
            fcu.protocols.drop_trait = Some(d);
        }
    }

    // 6b. Elaborate & verify the primary package (skipping recomputation on a revalidated `.flimg` hit!).
    let primary_fcu_id = pkg_idx_to_fcu_id[primary_idx]
        .ok_or_else(|| "primary package missing from FCU".to_string())?;
    if !primary_hit {
        let primary_roots = collect_package_check_roots(&fcu, primary_fcu_id);
        total_roots_scheduled += primary_roots.len();
        let primary_report =
            elaborate_and_check_fcu_with_executor(&fcu, &exec, &primary_roots, effective_jobs);
        for st in &primary_report.thread_stats {
            total_units_executed += st.units_executed;
            total_fast_hits += st.units_hit_fast;
        }

        // Atomically publish verified primary package candidate into multi-candidate slot storage
        // ONLY on zero errors so failure or cancellation never publishes stale success!
        let primary_ok = !primary_report.has_errors()
            && fcu
                .diags
                .sorted_diagnostics()
                .iter()
                .all(|d| d.severity != fcu::Severity::Error);
        if primary_ok
            && !is_ephemeral_nocache
            && !debug_sources
            && protocol_overrides.is_none()
            && graph.sysroot_primary.is_none()
        {
            let t_w = Instant::now();
            let slot_key = compute_single_package_slot_key(
                primary_idx,
                &graph,
                &pkg_file_digests[primary_idx],
                &res_id_to_idx,
                &selected_pkg_digests,
                &sysroot_generation,
                target,
                build_ctx,
                lang_items_digest.as_ref(),
            )?;
            let obs = fcu.build_observations.observations_for_pkg(primary_fcu_id);
            let obs_digest = Sha256::digest(&fcu::encode_build_observations(&obs));
            let cand_merkle = flimg_candidate_key(&slot_key, &obs_digest);

            let mut builder = {
                let _t = crate::timings::phase("fcu.flimg_export");
                let pkg_def_base = pkg_def_base_for(graph.packages[primary_idx].resolution_id);
                export_package_to_flimg_with_exec(
                    &fcu,
                    primary_fcu_id,
                    cand_merkle,
                    &decl_to_def,
                    pkg_def_base,
                    true,
                    Some(&exec),
                )
            };
            if let Ok((obj_path, _)) = builder.write_content_addressed(&flimg_objects_dir) {
                let slot_cand_path = flimg_slot_candidate_path(&flimg_dir, &slot_key, &obs_digest);
                if link_or_copy_atomic(&obj_path, &slot_cand_path).is_ok() {
                    written_flimg_paths.push(slot_cand_path);
                }
            }
            flimg_write_ms += elapsed_ms(t_w);
        }
    }

    let recorded_build_observations = fcu.build_observations.all_observations();

    let primary_summaries_published = count_package_summaries(&fcu, primary_fcu_id);
    let elab_and_verify_ms = (elapsed_ms(t_elab) - flimg_write_ms).max(0.0);
    crate::timings::record_ms("fcu.discover", discover_ms);
    crate::timings::record_ms("fcu.frontend_parse", frontend_parse_ms);
    crate::timings::record_ms("fcu.frontend_resolve", frontend_resolve_ms);
    crate::timings::record_ms("fcu.frontend_hir", frontend_hir_ms);
    crate::timings::record_ms("fcu.ingest_and_mount", ingest_and_mount_ms);
    crate::timings::record_ms("fcu.elab_and_verify", elab_and_verify_ms);
    crate::timings::record_ms("fcu.flimg_write", flimg_write_ms);

    let sorted_diags = fcu.diags.sorted_diagnostics();
    let error_count = sorted_diags
        .iter()
        .filter(|d| d.severity == fcu::Severity::Error)
        .count();
    let mut diagnostics = Vec::new();
    if matches!(mode, SessionDiagnostics::Report | SessionDiagnostics::Dump) {
        diagnostics.extend(
            diag_ctx
                .diagnostics()
                .iter()
                .map(|d| diag_ctx.render_to_string(d)),
        );
    }
    diagnostics.extend(
        sorted_diags
            .iter()
            .map(|d| render_fcu_diagnostic(&fcu, &source_map, &diag_ctx, d)),
    );
    let structured_diagnostics = if mode == SessionDiagnostics::Inspect {
        extract_structured_fcu_diagnostics(&fcu, &source_map, &sorted_diags)
    } else {
        Vec::new()
    };

    drop(diag_ctx);
    Ok(PreparedFcuSession {
        dump_sources: (mode == SessionDiagnostics::Dump).then_some(source_map),
        fcu,
        exec,
        primary_fcu_id,
        primary_package: graph.packages[primary_idx].name.clone(),
        jobs: effective_jobs,
        total_packages: graph.packages.len(),
        mounted_flimg_packages,
        compiled_source_packages,
        written_flimg_paths,
        warm_resolve_hit,
        discover_ms,
        frontend_parse_ms,
        frontend_resolve_ms,
        frontend_hir_ms,
        ingest_and_mount_ms,
        elab_and_verify_ms,
        flimg_write_ms,
        roots_scheduled: total_roots_scheduled,
        primary_summaries_published,
        total_units_executed,
        total_fast_hits,
        error_count,
        diagnostics,
        structured_diagnostics,
        config_evaluations: graph.config_evaluations,
        config_cache_hits: graph.config_cache_hits,
        config_early_cutoffs: graph.config_early_cutoffs,
        recorded_build_observations,
    })
}

/// Build a native ELF executable for `entry` against `sysroot` using the pure-FCU pipeline
/// (`fcu_elab` -> `fcu_verify` -> demand-driven `MonoWorklist` -> `fcu_iir` -> parallel
/// `fcu_codegen` / `LlvmCapiBuilderSink` -> `ld.lld`/`cc`), with ZERO `nir::Package`,
/// ZERO `iir::Package`, and ZERO textual `.ll`!
pub fn build_path_fcu(
    entry: &Path,
    sysroot: &Path,
    cache_dir: &Path,
    output_path: &Path,
    options: FcuBuildOptions,
) -> Result<FcuBuildReport, String> {
    let t_total = Instant::now();
    let t_fe = Instant::now();
    let protos = options
        .copy_protocol
        .as_deref()
        .zip(options.drop_protocol.as_deref());
    let target_spec = options.resolved_target_spec();
    let build_ctx = FlimgBuildContext::from_build_options(&options);
    let mut sess = prepare_fcu_session(
        entry,
        sysroot,
        cache_dir,
        options.jobs,
        SessionBodies::Build,
        options.include_dev_dependencies,
        protos,
        &target_spec,
        &build_ctx,
        options.debug.enabled(),
    )?;
    let effective_triple = options.effective_target_triple();
    sess.fcu.cold_meta.link_target = effective_triple.clone();
    let frontend_ms = elapsed_ms(t_fe);

    if sess.error_count > 0 {
        emit_fcu_diagnostics_to_stderr(&sess.diagnostics);
        return Err(sess.diagnostics.join(""));
    }

    let entry_name = options.entry_fn.as_deref().unwrap_or("main");
    let main_decl = find_primary_entry_decl(&sess.fcu, sess.primary_fcu_id, entry_name);
    let exported_roots =
        collect_primary_exported_fn_decls(&sess.fcu, &sess.exec, sess.primary_fcu_id);
    let pipeline_projections = collect_pipeline_projection_decls(&sess.fcu, sess.primary_fcu_id);
    let allow_reactor_without_main =
        target_spec.is_wasm() && !target_spec.is_wasi() && entry_name == "main";

    let mut mono_roots: Vec<MonoKey> = Vec::new();
    if let Some(md) = main_decl {
        mono_roots.push(MonoKey::monomorphic(md));
    } else if !allow_reactor_without_main || exported_roots.is_empty() {
        return Err(format!(
            "no `{entry_name}` entry function found in primary package `{}`",
            sess.primary_package
        ));
    }
    for ed in exported_roots {
        if main_decl != Some(ed) {
            mono_roots.push(MonoKey::monomorphic(ed));
        }
    }
    for &(proj_decl, _) in &pipeline_projections {
        let pk = MonoKey::monomorphic(proj_decl);
        if !mono_roots.contains(&pk) {
            mono_roots.push(pk);
        }
    }

    let t_mono = Instant::now();
    let mut lowered = lower_reachable_mono_units(&sess.fcu, &sess.exec, &mono_roots, false)?;
    let pipeline_report =
        dispatch_pipeline_projections_on_session(&sess, &lowered.units, &pipeline_projections)?;

    // Synthesize a C-ABI `extern "C" fn main() -> i32` (or `__main_void` on WASI) wrapper
    // if Flurry's `main` is mangled or uses FlurryFast calling convention or returns `void` / `!E T`.
    if let Some(main_decl) = main_decl {
        let main_key = MonoKey::monomorphic(main_decl);
        let main_unit_idx = lowered
            .units
            .iter()
            .position(|u| u.key.decl == main_decl && u.key.type_args.is_empty())
            .ok_or_else(|| "lowered `main` unit missing after monomorphization".to_string())?;
        let expected_entry_sym = if sess.fcu.target_os == "wasi" {
            "__main_void"
        } else {
            "main"
        };
        let main_needs_wrapper = lowered.units[main_unit_idx].symbol != expected_entry_sym
            || lowered.units[main_unit_idx].link_attrs.abi != CallConv::C
            || lowered.units[main_unit_idx].return_ty.core != TermId::I32;
        if main_needs_wrapper {
            let main_ret = lowered.units[main_unit_idx].return_ty;
            let main_owner_pkg = lowered.units[main_unit_idx].owner_pkg;
            let main_owner_mod = lowered.units[main_unit_idx].owner_module;
            let wrapper = synthesize_c_main_wrapper(
                &sess.fcu,
                main_key,
                main_ret,
                main_owner_pkg,
                main_owner_mod,
                lowered.next_synth_decl_id(),
            );
            lowered.units.push(wrapper);
        }
    }
    let mono_lower_ms = elapsed_ms(t_mono);
    crate::timings::record_ms("fcu.mono_lower_total", mono_lower_ms);

    let t_cg = Instant::now();
    let effective_lto = if target_spec.is_wasm()
        || effective_triple
            .as_deref()
            .is_some_and(|t| t.contains("windows") || t.contains("mingw") || t.contains("msvc"))
    {
        LtoMode::None
    } else {
        options.lto_mode
    };
    let mut cg_cfg = FcuCodegenConfig {
        debug: options.debug.clone(),
        opt_level: options.opt_level,
        lto_mode: effective_lto,
        jobs: options.jobs,
        verify_modules: options.verify_modules,
        bitvec_opt: options.bitvec_opt,
        ..FcuCodegenConfig::fast_debug(options.jobs)
    };
    if let Some(triple) = &effective_triple {
        cg_cfg.toolchain.target_triple = Some(triple.clone());
    }
    if let Some(cpu) = &options.target_cpu {
        cg_cfg.toolchain.target_cpu = Some(cpu.clone());
    }
    if let Some(attrs) = &options.target_attrs {
        cg_cfg.toolchain.target_attrs = Some(attrs.clone());
    }
    if effective_lto == LtoMode::ThinLto {
        cg_cfg.thinlto_cache_dir = Some(cache_dir.join("thinlto"));
    }
    append_fcu_link_libs(&sess.fcu, &mut cg_cfg.extra_link_args);
    let engine = LlvmBuilderEngine::load_for_toolchain(&cg_cfg.toolchain)?;
    let planner_cfg = cg_cfg.planner_config(engine)?;
    let cgu_plan = {
        let _t = crate::timings::phase("fcu.plan_cgus");
        plan_cgus(&sess.fcu, &lowered.units, &planner_cfg)
    };
    let cgu_cache_dir = cache_dir.join("cgu");
    if let Some(parent) = output_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create output directory '{}': {e}", parent.display()))?;
    }
    let compiled = sess.emit_cgus(lowered, cgu_plan, &cgu_cache_dir, &cg_cfg)?;
    link_executable(&compiled.codegen, &cgu_cache_dir, output_path, &cg_cfg)?;
    let codegen_and_link_ms = elapsed_ms(t_cg);
    crate::timings::record_ms("fcu.codegen_and_link_total", codegen_and_link_ms);

    Ok(FcuBuildReport {
        entry_path: entry.to_path_buf(),
        output_path: output_path.to_path_buf(),
        primary_package: compiled.primary_package,
        mono_units_count: compiled.mono_units_count,
        drop_glue_units_count: compiled.drop_glue_units_count,
        cgu_count: compiled.cgu_count,
        codegen: compiled.codegen,
        pipeline_report,
        frontend_ms,
        mono_lower_ms,
        codegen_and_link_ms,
        total_ms: elapsed_ms(t_total),
    })
}

fn lower_units_for_inspection(
    sess: &PreparedFcuSession,
    entry_fn: Option<&str>,
) -> Result<LoweredMonoBatch, String> {
    let target_decl = if let Some(entry_name) = entry_fn {
        Some(
            find_primary_entry_decl(&sess.fcu, sess.primary_fcu_id, entry_name).ok_or_else(
                || {
                    format!(
                        "no `{entry_name}` entry function found in primary package `{}`",
                        sess.primary_package
                    )
                },
            )?,
        )
    } else {
        find_primary_entry_decl(&sess.fcu, sess.primary_fcu_id, "main")
    };
    if let Some(main_decl) = target_decl {
        let main_key = MonoKey::monomorphic(main_decl);
        let mut root_keys = vec![main_key];
        for exported_decl in
            collect_primary_exported_fn_decls(&sess.fcu, &sess.exec, sess.primary_fcu_id)
        {
            if exported_decl != main_decl {
                root_keys.push(MonoKey::monomorphic(exported_decl));
            }
        }
        let mut lowered = lower_reachable_mono_units(&sess.fcu, &sess.exec, &root_keys, false)?;
        if let Some(main_unit_idx) = lowered
            .units
            .iter()
            .position(|u| u.key.decl == main_decl && u.key.type_args.is_empty())
        {
            let main_needs_wrapper = lowered.units[main_unit_idx].symbol != "main"
                || lowered.units[main_unit_idx].link_attrs.abi != CallConv::C
                || lowered.units[main_unit_idx].return_ty.core != TermId::I32;
            if main_needs_wrapper {
                let main_ret = lowered.units[main_unit_idx].return_ty;
                let main_owner_pkg = lowered.units[main_unit_idx].owner_pkg;
                let main_owner_mod = lowered.units[main_unit_idx].owner_module;
                let wrapper = synthesize_c_main_wrapper(
                    &sess.fcu,
                    main_key,
                    main_ret,
                    main_owner_pkg,
                    main_owner_mod,
                    lowered.next_synth_decl_id(),
                );
                lowered.units.push(wrapper);
            }
        }
        return Ok(lowered);
    }

    let mut pt = sess.fcu.per_thread(ThreadId(0));
    let mut roots: Vec<MonoKey> = Vec::new();
    for raw in 0..sess.fcu.decls.decl_count() {
        let decl = DeclId(raw);
        let Some(meta) = sess.fcu.decls.meta(decl) else {
            continue;
        };
        if meta.pkg != sess.primary_fcu_id {
            continue;
        }
        if !matches!(
            meta.kind,
            DeclKind::Function | DeclKind::Method | DeclKind::Test
        ) {
            continue;
        }
        if meta.flags.contains(fcu::DeclFlags::IS_COMPTIME) {
            continue;
        }
        if let Ok(sig) = pt.ensure_decl_sig(decl, &sess.exec)
            && sig.type_params.is_empty()
        {
            roots.push(MonoKey::monomorphic(decl));
        }
    }
    lower_reachable_mono_units(&sess.fcu, &sess.exec, &roots, false)
}

/// Discover and invoke all `^attrs.compilation.pipeline` callbacks attached to projected
/// functions in `entry`, returning published custom external artifacts.
pub fn dispatch_pipeline_projections_fcu(
    entry: &Path,
    sysroot: &Path,
    cache_dir: &Path,
    jobs: usize,
) -> Result<PipelineDispatchReport, String> {
    dispatch_pipeline_projections_fcu_with_sandbox(
        entry,
        sysroot,
        cache_dir,
        jobs,
        comptime_vm::HostSandboxConfig::default(),
    )
}

/// Discover and invoke all `^attrs.compilation.pipeline` callbacks attached to projected
/// functions in `entry` under an explicit compiler-enforced [`comptime_vm::HostSandboxConfig`].
pub fn dispatch_pipeline_projections_fcu_with_sandbox(
    entry: &Path,
    sysroot: &Path,
    cache_dir: &Path,
    jobs: usize,
    sandbox: comptime_vm::HostSandboxConfig,
) -> Result<PipelineDispatchReport, String> {
    let target_spec = FcuTargetSpec::host();
    let build_ctx = FlimgBuildContext::default();
    let sess = prepare_fcu_session(
        entry,
        sysroot,
        cache_dir,
        jobs,
        SessionBodies::Build,
        false,
        None,
        &target_spec,
        &build_ctx,
        false,
    )?;
    if sess.error_count > 0 {
        return Err(sess.diagnostics.join(""));
    }
    sess.exec
        .comptime_services
        .set_runtime_invoke_sandbox_config(sandbox);
    let projections = collect_pipeline_projection_decls(&sess.fcu, sess.primary_fcu_id);
    if projections.is_empty() {
        return Ok(PipelineDispatchReport::default());
    }
    let mono_roots: Vec<MonoKey> = projections
        .iter()
        .map(|&(proj_decl, _)| MonoKey::monomorphic(proj_decl))
        .collect();
    let lowered = lower_reachable_mono_units(&sess.fcu, &sess.exec, &mono_roots, false)?;
    dispatch_pipeline_projections_on_session(&sess, &lowered.units, &projections)
}

fn collect_pipeline_projection_decls(fcu: &Fcu, primary_pkg: PackageId) -> Vec<(DeclId, DeclId)> {
    let mut out = Vec::new();
    for raw in 0..fcu.decls.decl_count() {
        let decl = DeclId(raw);
        let Some(meta) = fcu.decls.meta(decl) else {
            continue;
        };
        if meta.pkg != primary_pkg {
            continue;
        }
        if !matches!(meta.kind, DeclKind::Function | DeclKind::Method)
            || meta.flags.contains(DeclFlags::IS_COMPTIME)
        {
            continue;
        }
        if let Some(callback_decl) = fcu.decls.pipeline_projection(decl) {
            out.push((decl, callback_decl));
        }
    }
    out
}

fn find_meta_iir_decls(pt: &mut PerThread<'_>, exec: &FcuElabExecutor) -> Option<(DeclId, DeclId)> {
    let fcu = pt.fcu;
    let mut candidates = Vec::new();
    for raw in 0..fcu.decls.decl_count() {
        let d = DeclId(raw);
        let Some(meta) = fcu.decls.meta(d) else {
            continue;
        };
        if meta.kind != DeclKind::Struct || fcu.pool.sym_str(meta.name) != "Func" {
            continue;
        }
        let is_meta_pkg = fcu
            .cold_meta
            .decl_path(d)
            .is_some_and(|p| p == "meta.Func" || (p.starts_with("meta.") && p.ends_with(".Func")));
        if is_meta_pkg {
            candidates.push(d);
        }
    }

    for func_decl in candidates {
        let Ok(hdr) = pt.ensure_nominal_header(func_decl, exec) else {
            continue;
        };
        let fields = comptime_vm::decode_nominal_fields(&fcu.pool, hdr.fields);
        let field_names: Vec<&str> = fields.iter().map(|f| fcu.pool.sym_str(f.name)).collect();
        if field_names
            != [
                "raw_id",
                "raw_name",
                "raw_param_count",
                "raw_is_frozen",
                "seal",
            ]
        {
            continue;
        }
        if let TermData::Nominal {
            decl: seal_decl, ..
        } = fcu.pool.view(fields[4].ty)
        {
            return Some((func_decl, seal_decl));
        }
    }
    None
}

/// RAII handle guard guaranteeing compiler-minted IIR handles are revoked immediately
/// when a pipeline callback returns or fails, preventing dangling handle reuse.
struct IirHandleGuard<'a> {
    services: &'a comptime_vm::ComptimeServices,
    handle_id: u64,
}

impl Drop for IirHandleGuard<'_> {
    fn drop(&mut self) {
        self.services.revoke_iir_func_snapshot(self.handle_id);
    }
}

fn dispatch_pipeline_projections_on_session(
    sess: &PreparedFcuSession,
    lowered_units: &[IirUnit],
    projections: &[(DeclId, DeclId)],
) -> Result<PipelineDispatchReport, String> {
    if projections.is_empty() {
        return Ok(PipelineDispatchReport::default());
    }
    let mut pt = PerThread::new(&sess.fcu, ThreadId(0));
    let Some((iir_func_decl, iir_seal_decl)) = find_meta_iir_decls(&mut pt, &sess.exec) else {
        return Err(
            "pipeline projection requires sysroot `meta.compilation.IIR.{Func, Seal}` declarations"
                .into(),
        );
    };
    let tid = pt.tid;
    let func_ty = sess.fcu.pool.intern_term(
        tid,
        &TermKey::Nominal {
            decl: iir_func_decl,
            args: &[],
        },
    );
    let seal_ty = sess.fcu.pool.intern_term(
        tid,
        &TermKey::Nominal {
            decl: iir_seal_decl,
            args: &[],
        },
    );
    let seal_val = sess.fcu.pool.intern_term(
        tid,
        &TermKey::ValNominal {
            ty: seal_ty,
            variant: None,
            fields: &[],
        },
    );

    let mut report = PipelineDispatchReport::default();

    for &(proj_decl, callback_decl) in projections {
        let cb_meta = sess.fcu.decls.meta(callback_decl).ok_or_else(|| {
            format!(
                "pipeline projection callback decl#{} is unresolved",
                callback_decl.0
            )
        })?;
        let cb_name = sess.fcu.pool.sym_str(cb_meta.name).to_owned();
        let cb_attrs = pt
            .ensure_decl_attrs(callback_decl, &sess.exec)
            .unwrap_or_else(|_| fcu::DeclAttrBits::empty());
        if !cb_meta.flags.contains(DeclFlags::IS_COMPTIME)
            || !cb_attrs.contains(fcu::DeclAttrBits::PIPELINE)
        {
            return Err(format!(
                "pipeline projection callback `{cb_name}` must be a `comptime fn` annotated with `^attrs.compilation.pipeline`"
            ));
        }

        let Some(unit) = lowered_units
            .iter()
            .find(|u| u.key.decl == proj_decl && u.key.type_args.is_empty())
        else {
            let pname = sess
                .fcu
                .decls
                .meta(proj_decl)
                .map(|m| sess.fcu.pool.sym_str(m.name).to_owned())
                .unwrap_or_else(|| format!("decl#{}", proj_decl.0));
            return Err(format!(
                "projected function `{pname}` has no lowered frozen IIR unit"
            ));
        };

        let proj_name = sess
            .fcu
            .decls
            .meta(proj_decl)
            .map(|m| sess.fcu.pool.sym_str(m.name).to_owned())
            .unwrap_or_else(|| unit.symbol.clone());
        let params: Vec<comptime_vm::IirParamSnapshot> = unit
            .params
            .iter()
            .enumerate()
            .map(|(i, p)| {
                let pname = p
                    .name
                    .get()
                    .and_then(|s| sess.fcu.pool.try_sym_str(s))
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("arg{i}"));
                let type_name = fcu_elab::type_display::format_term(&sess.fcu, p.ty.core);
                comptime_vm::IirParamSnapshot {
                    name: pname,
                    type_name,
                }
            })
            .collect();
        let return_type = fcu_elab::type_display::format_term(&sess.fcu, unit.return_ty.core);
        let body_sexpr = format!("{}", fcu_iir::IirUnitDisplay(&sess.fcu, unit));
        let param_count = params.len();

        let snapshot = comptime_vm::IirFuncSnapshot {
            handle_id: 0,
            decl_id: proj_decl,
            name: proj_name.clone(),
            symbol: unit.symbol.clone(),
            params,
            return_type,
            op_count: unit.ops.len(),
            block_count: unit
                .ops
                .iter()
                .filter(|op| op.0 == IirOp::Block as u8)
                .count()
                .max(1),
            body_sexpr,
            is_frozen: true,
        };
        let handle_id = sess
            .exec
            .comptime_services
            .register_iir_func_snapshot(snapshot);
        let _guard = IirHandleGuard {
            services: &sess.exec.comptime_services,
            handle_id,
        };

        // Construct genuine sealed `meta.compilation.IIR.Func` with compiler-minted `handle_id`.
        let id_term = if handle_id <= i32::MAX as u64 {
            sess.fcu
                .pool
                .intern_term(tid, &TermKey::ValIntI32(handle_id as i32))
        } else {
            let lo = handle_id as u32;
            let hi = (handle_id >> 32) as u32;
            let limbs = [lo, hi];
            sess.fcu.pool.intern_term(
                tid,
                &TermKey::ValIntBig {
                    negative: false,
                    limbs: &limbs,
                },
            )
        };
        let name_sym = sess.fcu.pool.intern_sym(tid, &proj_name);
        let name_term = sess
            .fcu
            .pool
            .intern_term(tid, &TermKey::ValString(name_sym));
        let pcount_term = sess
            .fcu
            .pool
            .intern_term(tid, &TermKey::ValIntI32(param_count as i32));
        let func_val = sess.fcu.pool.intern_term(
            tid,
            &TermKey::ValNominal {
                ty: func_ty,
                variant: None,
                fields: &[id_term, name_term, pcount_term, TermId::VAL_TRUE, seal_val],
            },
        );

        let cb_unit = fcu::AnalUnit::const_val(callback_decl);
        let mut staged =
            comptime_vm::StagedSynthDefs::new(cb_unit, cb_meta.pkg, cb_meta.file, cb_meta.module);
        let mut vm_diags: Vec<comptime_vm::EmittedDiagnostic> = Vec::new();
        let err_diags_before = sess.fcu.diags.error_count();
        let call_res = {
            let mut host = comptime_vm::FcuComptimeHost::with_services(
                &mut pt,
                &sess.exec,
                &sess.exec.comptime_services,
            );
            let mut vm = comptime_vm::ComptimeVm::new(
                &mut host,
                cb_unit,
                comptime_vm::VmBudget::default(),
                &mut staged,
                &mut vm_diags,
            );
            vm.call_decl(callback_decl, &[comptime_vm::VmVal::term(func_val)])
        };
        let err_diags_after = sess.fcu.diags.error_count();
        let emitted_err_msgs: Vec<String> = vm_diags
            .iter()
            .filter(|d| d.severity == comptime_vm::DiagnosticSeverity::Error)
            .map(|d| d.message.clone())
            .collect();

        let failed_msg: Option<String> = match call_res {
            Err(err) => Some(format!(
                "pipeline callback `{cb_name}` failed on `{proj_name}`: {}",
                fcu_elab::type_display::format_vm_error(&sess.fcu, &err)
            )),
            Ok(term) => match sess.fcu.pool.view(term) {
                TermData::ValError {
                    label: Some(_),
                    value,
                    ..
                } => Some(format!(
                    "pipeline callback `{cb_name}` returned error on `{proj_name}`: {}",
                    fcu_elab::type_display::format_term(&sess.fcu, value)
                )),
                _ if !emitted_err_msgs.is_empty() => Some(format!(
                    "pipeline callback `{cb_name}` emitted error diagnostic on `{proj_name}`: {}",
                    emitted_err_msgs.join("; ")
                )),
                _ if err_diags_after > err_diags_before => Some(format!(
                    "pipeline callback `{cb_name}` emitted error diagnostic on `{proj_name}`"
                )),
                _ => None,
            },
        };

        if let Some(msg) = failed_msg {
            staged.discard();
            sess.exec
                .comptime_services
                .discard_pipeline_artifacts_for_handle(handle_id);
            let diags: Vec<String> = sess
                .fcu
                .diags
                .sorted_diagnostics()
                .into_iter()
                .map(|d| d.message)
                .collect();
            if diags.is_empty() {
                return Err(msg);
            }
            return Err(format!("{msg}\n{}", diags.join("\n")));
        }

        staged.commit_to_fcu(&sess.fcu, tid);
        let published = sess
            .exec
            .comptime_services
            .take_pipeline_artifacts_for_handle(handle_id);
        report.invoked_callbacks += 1;
        report.projected_functions.push(proj_name);
        report.artifacts.extend(published);
    }

    Ok(report)
}

/// Emit LLVM IR text, assembly text, native object bytes, or LLVM bitcode bytes for `entry`
/// using the pure-FCU pipeline.
pub fn emit_artifact_path_fcu(
    entry: &Path,
    sysroot: &Path,
    cache_dir: &Path,
    options: FcuBuildOptions,
    kind: crate::host::fcu_codegen::SingleModuleArtifact,
) -> Result<Vec<u8>, String> {
    let protos = options
        .copy_protocol
        .as_deref()
        .zip(options.drop_protocol.as_deref());
    let target_spec = options.resolved_target_spec();
    let build_ctx = FlimgBuildContext::from_build_options(&options);
    let mut sess = prepare_fcu_session(
        entry,
        sysroot,
        cache_dir,
        options.jobs,
        SessionBodies::Build,
        options.include_dev_dependencies,
        protos,
        &target_spec,
        &build_ctx,
        options.debug.enabled(),
    )?;
    let effective_triple = options.effective_target_triple();
    sess.fcu.cold_meta.link_target = effective_triple.clone();
    if sess.error_count > 0 {
        emit_fcu_diagnostics_to_stderr(&sess.diagnostics);
        return Err(sess.diagnostics.join(""));
    }
    let lowered = lower_units_for_inspection(&sess, options.entry_fn.as_deref())?;
    let mut cg_cfg = FcuCodegenConfig {
        debug: options.debug.clone(),
        opt_level: options.opt_level,
        lto_mode: LtoMode::None,
        jobs: options.jobs,
        verify_modules: options.verify_modules,
        bitvec_opt: options.bitvec_opt,
        ..FcuCodegenConfig::fast_debug(options.jobs)
    };
    if let Some(triple) = &effective_triple {
        cg_cfg.toolchain.target_triple = Some(triple.clone());
    }
    if let Some(cpu) = &options.target_cpu {
        cg_cfg.toolchain.target_cpu = Some(cpu.clone());
    }
    if let Some(attrs) = &options.target_attrs {
        cg_cfg.toolchain.target_attrs = Some(attrs.clone());
    }
    crate::host::fcu_codegen::emit_single_module_artifact(&sess.fcu, &lowered.units, &cg_cfg, kind)
}

fn append_fcu_link_libs(fcu: &Fcu, extra_link_args: &mut Vec<std::ffi::OsString>) {
    for lib in fcu.link_libs.read().iter() {
        let arg = if lib.starts_with('-')
            || lib.contains('/')
            || lib.ends_with(".a")
            || lib.ends_with(".so")
            || lib.ends_with(".dylib")
            || lib.ends_with(".lib")
        {
            std::ffi::OsString::from(lib)
        } else {
            std::ffi::OsString::from(format!("-l{lib}"))
        };
        if !extra_link_args.contains(&arg) {
            extra_link_args.push(arg);
        }
    }
}

/// Dump lowered FCU `IirUnit`s for `entry` as formatted text (`luna dump --emit iir`).
pub fn dump_iir_path_fcu(
    entry: &Path,
    sysroot: &Path,
    cache_dir: &Path,
    jobs: usize,
) -> Result<String, String> {
    dump_iir_path_fcu_with_options(
        entry,
        sysroot,
        cache_dir,
        jobs,
        None,
        &FlimgBuildContext::default(),
    )
}

/// Dump lowered FCU `IirUnit`s for `entry` with explicit target and build context.
pub fn dump_iir_path_fcu_with_options(
    entry: &Path,
    sysroot: &Path,
    cache_dir: &Path,
    jobs: usize,
    target: Option<&FcuTargetSpec>,
    build_ctx: &FlimgBuildContext,
) -> Result<String, String> {
    dump_iir_entry_fcu(entry, sysroot, cache_dir, jobs, target, build_ctx, None).map_err(|error| {
        match error {
            IirDumpError::Setup(message) => message,
            IirDumpError::Diagnostics(records) => {
                emit_fcu_diagnostics_to_stderr(&records);
                records.join("")
            }
        }
    })
}

pub enum IirDumpError {
    Setup(String),
    Diagnostics(Vec<String>),
}

/// Lower the selected root using the same concrete entry as code generation.
/// Embedders without an entry can still inspect all available library bodies.
pub fn dump_iir_entry_fcu(
    entry: &Path,
    sysroot: &Path,
    cache_dir: &Path,
    jobs: usize,
    target: Option<&FcuTargetSpec>,
    build_ctx: &FlimgBuildContext,
    root: Option<&str>,
) -> Result<String, IirDumpError> {
    let default_target = FcuTargetSpec::host();
    let eff_target = target.unwrap_or(&default_target);
    let mut sess = prepare_fcu_session_with_diagnostics(
        entry,
        sysroot,
        cache_dir,
        jobs,
        SessionBodies::Build,
        false,
        None,
        eff_target,
        build_ctx,
        false,
        SessionDiagnostics::Dump,
    )
    .map_err(|err| match err {
        SessionPrepError::Rejected(report) => IirDumpError::Diagnostics(report.diagnostics),
        other => IirDumpError::Setup(other.into_message()),
    })?;
    sess.fcu.cold_meta.link_target = build_ctx.target_triple.clone();
    if sess.error_count > 0 {
        return Err(IirDumpError::Diagnostics(sess.diagnostics));
    }
    let owner = root.and_then(|name| find_primary_entry_decl(&sess.fcu, sess.primary_fcu_id, name));
    let reject = |reason: String| {
        let mut builder =
            diagnostic::DiagnosticBuilder::new(diagnostic::Level::Error, reason).with_code(8200);
        let Some(sources) = sess.dump_sources.as_ref() else {
            return IirDumpError::Setup("missing IIR diagnostic sources".to_string());
        };
        if let Some(decl) = owner
            && let Some(span) = sess
                .fcu
                .cold_meta
                .reflection_span(decl)
                .map(|(_, span)| span)
                .or_else(|| sess.fcu.decls.cold_diag.get(decl.0).map(|cd| cd.span))
            && let Some(primary) = fcu_span_to_rustc_span(sources, span)
        {
            builder = builder.with_primary_label(primary, "selected lowering root".into());
        }
        let context = diagnostic::DiagnosticContext::new_silent(sources);
        let mut records = sess.diagnostics.clone();
        records.push(context.render_to_string(&builder.build()));
        IirDumpError::Diagnostics(records)
    };
    let lowered = lower_units_for_inspection(&sess, root).map_err(reject)?;
    if let (Some(name), Some(decl)) = (root, owner)
        && !lowered
            .units
            .iter()
            .any(|unit| unit.key.decl == decl && unit.key.type_args.is_empty())
    {
        return Err(reject(format!(
            "cannot lower `{name}` as an IIR entry without a concrete body"
        )));
    }
    let mut out = String::new();
    for unit in &lowered.units {
        out.push_str(&format!("{}\n", fcu_iir::IirUnitDisplay(&sess.fcu, unit)));
    }
    Ok(out)
}

/// Compile and natively execute all `test` declarations in the primary package of `entry`
/// using the pure-FCU pipeline with shared-library `.so` + `.flobj` CGU caching across edits!
pub fn test_path_fcu(
    entry: &Path,
    sysroot: &Path,
    cache_dir: &Path,
    output_dir: &Path,
    options: FcuBuildOptions,
) -> Result<FcuTestReport, String> {
    test_path_fcu_with_timeout(entry, sysroot, cache_dir, output_dir, options, None)
}

/// Run each native test in a separate process group with its own deadline
/// when requested. A timed-out test must not prevent later cases from running.
pub fn test_path_fcu_with_timeout(
    entry: &Path,
    sysroot: &Path,
    cache_dir: &Path,
    output_dir: &Path,
    options: FcuBuildOptions,
    timeout: Option<std::time::Duration>,
) -> Result<FcuTestReport, String> {
    let t_total = Instant::now();
    let t_fe = Instant::now();
    let protos = options
        .copy_protocol
        .as_deref()
        .zip(options.drop_protocol.as_deref());
    let target_spec = options.resolved_target_spec();
    let build_ctx = FlimgBuildContext::from_build_options(&options);
    let mut sess = prepare_fcu_session(
        entry,
        sysroot,
        cache_dir,
        options.jobs,
        SessionBodies::Build,
        true,
        protos,
        &target_spec,
        &build_ctx,
        options.debug.enabled(),
    )?;
    let effective_triple = options.effective_target_triple();
    sess.fcu.cold_meta.link_target = effective_triple.clone();
    let frontend_ms = elapsed_ms(t_fe);

    if sess.error_count > 0 {
        emit_fcu_diagnostics_to_stderr(&sess.diagnostics);
        return Err(sess.diagnostics.join(""));
    }

    let mut test_decls = collect_primary_test_decls(&sess.fcu, sess.primary_fcu_id);
    let discovered_total = test_decls.len();
    if let Some(pat) = &options.filter
        && !pat.is_empty()
    {
        test_decls.retain(|(_, name)| name.contains(pat.as_str()));
    }
    let filtered_out = discovered_total.saturating_sub(test_decls.len());
    if test_decls.is_empty() {
        return Ok(FcuTestReport {
            entry_path: entry.to_path_buf(),
            primary_package: sess.primary_package,
            total_tests: 0,
            passed_tests: 0,
            failed_tests: 0,
            filtered_out,
            cases: Vec::new(),
            mono_units_count: 0,
            drop_glue_units_count: 0,
            codegen: CguCodegenReport::default(),
            shared_lib_path: None,
            shared_lib_reused: false,
            frontend_ms,
            mono_lower_ms: 0.0,
            codegen_and_link_ms: 0.0,
            run_tests_ms: 0.0,
            total_ms: elapsed_ms(t_total),
        });
    }
    if options.list_only {
        let cases: Vec<FcuTestCaseResult> = test_decls
            .into_iter()
            .map(|(_, name)| FcuTestCaseResult {
                name,
                passed: true,
                exit_code: Some(0),
                stdout: String::new(),
                stderr: String::new(),
                duration_ms: 0.0,
            })
            .collect();
        let total_tests = cases.len();
        return Ok(FcuTestReport {
            entry_path: entry.to_path_buf(),
            primary_package: sess.primary_package,
            total_tests,
            passed_tests: total_tests,
            failed_tests: 0,
            filtered_out,
            cases,
            mono_units_count: 0,
            drop_glue_units_count: 0,
            codegen: CguCodegenReport::default(),
            shared_lib_path: None,
            shared_lib_reused: false,
            frontend_ms,
            mono_lower_ms: 0.0,
            codegen_and_link_ms: 0.0,
            run_tests_ms: 0.0,
            total_ms: elapsed_ms(t_total),
        });
    }

    let t_mono = Instant::now();
    let test_seeds: Vec<MonoKey> = test_decls
        .iter()
        .map(|&(d, _)| MonoKey::monomorphic(d))
        .collect();
    let mut lowered = lower_reachable_mono_units(&sess.fcu, &sess.exec, &test_seeds, true)?;

    // Collect the exact lowered test return types in deterministic declaration order.
    let mut test_entries: Vec<(String, MonoKey, TypeRef)> = Vec::with_capacity(test_decls.len());
    for (decl, name) in &test_decls {
        let key = MonoKey::monomorphic(*decl);
        let ret_ty = lowered
            .units
            .iter()
            .find(|u| u.key.decl == *decl && u.key.type_args.is_empty())
            .map_or(TypeRef::from_closed(TermId::VOID), |u| u.return_ty);
        test_entries.push((name.clone(), key, ret_ty));
    }

    // Synthesize ONE `CguKind::TestShard` C-ABI `main(argc: i32, argv: *u8) -> i32` dispatcher
    // that runs test `i` when invoked with `i + 1` dummy arguments (`argc == i + 2`), or runs
    // all tests when `argc <= 1`. Marking it `is_test = true` puts it in the TestShard CGU so
    // ALL `LibraryModule` CGUs stay completely isolated in `libflurry_deps_<hash16>.so`!
    let dispatcher = synthesize_test_dispatcher_main(
        &sess.fcu,
        &test_entries,
        sess.primary_fcu_id,
        ModuleId(0),
        lowered.next_synth_decl_id(),
    );
    lowered.units.push(dispatcher);
    let mono_lower_ms = elapsed_ms(t_mono);
    crate::timings::record_ms("fcu.mono_lower_total", mono_lower_ms);

    let t_cg = Instant::now();
    let mut cg_cfg = FcuCodegenConfig {
        debug: options.debug.clone(),
        opt_level: options.opt_level,
        lto_mode: options.lto_mode,
        jobs: options.jobs,
        verify_modules: options.verify_modules,
        ..FcuCodegenConfig::fast_test(options.jobs)
    };
    if let Some(triple) = &effective_triple {
        cg_cfg.toolchain.target_triple = Some(triple.clone());
    }
    if let Some(cpu) = &options.target_cpu {
        cg_cfg.toolchain.target_cpu = Some(cpu.clone());
    }
    if let Some(attrs) = &options.target_attrs {
        cg_cfg.toolchain.target_attrs = Some(attrs.clone());
    }
    append_fcu_link_libs(&sess.fcu, &mut cg_cfg.extra_link_args);
    let engine = LlvmBuilderEngine::load_for_toolchain(&cg_cfg.toolchain)?;
    let mut planner_cfg = cg_cfg.planner_config(engine)?;
    // Keep all primary-package tests + synthesized `main` dispatcher in one test shard so every
    // library module stays in cached `.flobj` + `libflurry_deps_<hash16>.so` across test edits.
    planner_cfg.tests_per_shard = test_entries.len().saturating_add(4);
    let cgu_plan = {
        let _t = crate::timings::phase("fcu.plan_cgus");
        plan_cgus(&sess.fcu, &lowered.units, &planner_cfg)
    };
    let cgu_cache_dir = cache_dir.join("cgu");
    prepare_test_output(output_dir)?;
    let compiled = sess.emit_cgus(lowered, cgu_plan, &cgu_cache_dir, &cg_cfg)?;
    let link_res = link_test_suite(compiled.codegen, &cgu_cache_dir, output_dir, &cg_cfg, true)?;
    let codegen_and_link_ms = elapsed_ms(t_cg);
    crate::timings::record_ms("fcu.codegen_and_link_total", codegen_and_link_ms);

    let shard_exe = link_res
        .test_shard_outputs
        .first()
        .map(|(_, p)| p.clone())
        .ok_or_else(|| "test suite produced no linked test shard executable".to_string())?;

    // Execute every test in its own subprocess for full trap/signal isolation (`assumes` / abort).
    let t_run = Instant::now();
    let mut cases = Vec::with_capacity(test_entries.len());
    let mut passed_tests = 0usize;
    let mut failed_tests = 0usize;
    for (idx, (name, _, _)) in test_entries.iter().enumerate() {
        let t_case = Instant::now();
        // Pass idx + 1 dummy args so argc selects this test in the shard.
        let args = vec!["t"; idx + 1];
        let output = if let Some(deadline) = timeout {
            match crate::host::run_test_shard(&shard_exe, &args, deadline) {
                Ok(output) => output,
                Err(error) => {
                    failed_tests += 1;
                    cases.push(FcuTestCaseResult {
                        name: name.clone(),
                        passed: false,
                        exit_code: None,
                        stdout: String::new(),
                        stderr: error,
                        duration_ms: elapsed_ms(t_case),
                    });
                    continue;
                }
            }
        } else {
            Command::new(&shard_exe).args(args).output().map_err(|e| {
                format!(
                    "failed to execute native test binary '{}' for test `{name}`: {e}",
                    shard_exe.display()
                )
            })?
        };
        let passed = output.status.success();
        if passed {
            passed_tests += 1;
        } else {
            failed_tests += 1;
        }
        cases.push(FcuTestCaseResult {
            name: name.clone(),
            passed,
            exit_code: output.status.code(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
            duration_ms: elapsed_ms(t_case),
        });
    }
    let run_tests_ms = elapsed_ms(t_run);
    crate::timings::record_ms("fcu.run_tests", run_tests_ms);

    Ok(FcuTestReport {
        entry_path: entry.to_path_buf(),
        primary_package: compiled.primary_package,
        total_tests: test_entries.len(),
        passed_tests,
        failed_tests,
        filtered_out,
        cases,
        mono_units_count: compiled.mono_units_count,
        drop_glue_units_count: compiled.drop_glue_units_count,
        codegen: link_res.codegen,
        shared_lib_path: link_res.shared_lib_path,
        shared_lib_reused: link_res.shared_lib_reused,
        frontend_ms,
        mono_lower_ms,
        codegen_and_link_ms,
        run_tests_ms,
        total_ms: elapsed_ms(t_total),
    })
}

// ── Demand-Driven MonoWorklist Lowering & Drop-Glue / Entrypoint Synthesis ──

struct CompiledSession {
    primary_package: String,
    mono_units_count: usize,
    drop_glue_units_count: usize,
    cgu_count: usize,
    codegen: CguCodegenReport,
}

impl PreparedFcuSession {
    /// Consume the session and IIR here so their storage is released before
    /// the linker starts its own parallel optimization and code generation.
    fn emit_cgus(
        self,
        lowered: LoweredMonoBatch,
        plan: fcu_iir::CguPlan,
        cache_dir: &Path,
        config: &FcuCodegenConfig,
    ) -> Result<CompiledSession, String> {
        let large = self.fcu.body_store.in_flight_bytes() > fcu::BodyStore::DEFAULT_BUDGET_BYTES;
        // No further specialization can run. Volatility analysis in the
        // emitter still walks bodies reachable from the declaration table.
        {
            let _t = crate::timings::phase("fcu.retire_analysis");
            drop(self.exec);
            let decls = &self.fcu.decls;
            self.fcu
                .body_store
                .release_except((0..decls.decl_count()).map(|raw| decls.bodies.get(raw)));
            // LLVM chooses its worker count from available host memory.
            if large {
                crate::host::release_allocator_pages();
            }
        }
        let codegen = compile_cgus_parallel(&self.fcu, &lowered.units, &plan, cache_dir, config)?;
        let compiled = CompiledSession {
            primary_package: self.primary_package,
            mono_units_count: lowered.units.len(),
            drop_glue_units_count: lowered.drop_glue_count,
            cgu_count: plan.cgus.len(),
            codegen,
        };
        drop((self.fcu, lowered, plan));
        if large {
            crate::host::release_allocator_pages();
        }
        Ok(compiled)
    }
}

struct LoweredMonoBatch {
    units: Vec<IirUnit>,
    drop_glue_count: usize,
    next_synth_id: u32,
}

impl LoweredMonoBatch {
    fn next_synth_decl_id(&mut self) -> DeclId {
        let id = DeclId(u32::MAX - 16 - self.next_synth_id);
        self.next_synth_id += 1;
        id
    }
}

fn find_primary_entry_decl(fcu: &Fcu, primary_pkg: PackageId, entry_name: &str) -> Option<DeclId> {
    let mut fallback: Option<DeclId> = None;
    for raw in 0..fcu.decls.decl_count() {
        let decl = DeclId(raw);
        let Some(meta) = fcu.decls.meta(decl) else {
            continue;
        };
        if meta.pkg != primary_pkg
            || meta.kind != DeclKind::Function
            || meta.parent.is_some()
            || meta.flags.contains(DeclFlags::IS_COMPTIME)
        {
            continue;
        }
        let name_matches = fcu.pool.sym_str(meta.name) == entry_name;
        let path_matches = !name_matches
            && fcu
                .cold_meta
                .decl_path(decl)
                .is_some_and(|p| p == entry_name || p.ends_with(&format!(".{entry_name}")));
        if name_matches || path_matches {
            if meta.module == ModuleId(0) {
                return Some(decl);
            }
            if fallback.is_none() {
                fallback = Some(decl);
            }
        }
    }
    fallback
}

fn collect_primary_exported_fn_decls(
    fcu: &Fcu,
    exec: &FcuElabExecutor,
    primary_pkg: PackageId,
) -> Vec<DeclId> {
    let mut out = Vec::new();
    for raw in 0..fcu.decls.decl_count() {
        let decl = DeclId(raw);
        let Some(meta) = fcu.decls.meta(decl) else {
            continue;
        };
        if meta.pkg != primary_pkg
            || meta.kind != DeclKind::Function
            || meta.parent.is_some()
            || meta.flags.contains(DeclFlags::IS_COMPTIME)
        {
            continue;
        }
        let attrs = fcu
            .decls
            .sigs
            .get(decl.0)
            .map(|s| s.attrs)
            .unwrap_or_else(fcu::DeclAttrBits::empty);
        let is_exported = attrs.function_flags(meta.flags).contains(DeclFlags::C_ABI)
            || attrs.contains(fcu::DeclAttrBits::EXPORT_C)
            || attrs.contains(fcu::DeclAttrBits::NO_MANGLE);
        if !is_exported {
            continue;
        }
        let is_extern_decl = !meta.flags.contains(DeclFlags::HAS_CASE_BODY)
            && exec
                .with_decl_hir(fcu, decl, |_, item| {
                    matches!(
                        item.kind,
                        fcu_elab::hir_repr::OwnedItemKind::FnDeclaration(_)
                    )
                })
                .unwrap_or(true);
        if !is_extern_decl {
            out.push(decl);
        }
    }
    out
}

fn format_test_display_name(raw_name: &str, decl_path: Option<&str>) -> String {
    let clean_leaf = if let Some(rest) = raw_name.strip_prefix("$test$") {
        // Synthesized test names have shape `$test$<start>$<end>` or `$test$<start>$<end>$<name>`.
        let mut parts = rest.splitn(3, '$');
        let _start = parts.next();
        let _end = parts.next();
        match parts.next() {
            Some(user_name) if !user_name.is_empty() => user_name,
            _ => "anonymous",
        }
    } else if raw_name.is_empty() {
        "anonymous"
    } else {
        raw_name
    };
    if let Some(path) = decl_path {
        // Drop leading `<pkg>.` and trailing `.<raw_name>` to preserve any submodule prefix.
        let mut segs: Vec<&str> = path.split('.').collect();
        if segs.len() > 2 {
            segs.remove(0);
            segs.pop();
            return format!("{}.{clean_leaf}", segs.join("."));
        }
    }
    clean_leaf.to_string()
}

fn collect_primary_test_decls(fcu: &Fcu, primary_pkg: PackageId) -> Vec<(DeclId, String)> {
    let mut out = Vec::new();
    for raw in 0..fcu.decls.decl_count() {
        let decl = DeclId(raw);
        let Some(meta) = fcu.decls.meta(decl) else {
            continue;
        };
        if meta.pkg != primary_pkg || meta.kind != DeclKind::Test {
            continue;
        }
        let raw_name = fcu.pool.sym_str(meta.name);
        let decl_path = fcu.cold_meta.decl_path(decl);
        let name = format_test_display_name(raw_name, decl_path.as_deref());
        out.push((decl, name));
    }
    out
}

fn env_shape_is_default_allocator(shape_id: RuntimeEnvShapeId) -> bool {
    if shape_id == RuntimeEnvShapeId::EMPTY || shape_id == RuntimeEnvShapeId::DEFAULT_ALLOCATOR {
        return true;
    }
    let shape = resolve_runtime_env_shape(shape_id);
    !shape.slots.iter().any(|s| {
        matches!(
            s.kind,
            EnvSlotDeliveryKind::RuntimePointer | EnvSlotDeliveryKind::RuntimeValue
        )
    })
}

fn lookup_committed_impl_for_mono(
    pt: &mut PerThread<'_>,
    exec: &FcuElabExecutor,
    scoped: &[(fcu::TraitDispatchKey, fcu::CommittedTraitWitness)],
    trait_decl: DeclId,
    subject_ty: TermId,
    trait_args: &[TermId],
) -> Option<(DeclId, Vec<TermId>)> {
    let norm_subject = fcu::UnitExecutor::normalize_term(exec, pt, subject_ty);
    let norm_args: Vec<TermId> = trait_args
        .iter()
        .map(|&t| fcu::UnitExecutor::normalize_term(exec, pt, t))
        .collect();
    // 1. Caller-scoped local impl overlay / mounted named impl evidence takes precedence.
    for (k, w) in scoped {
        if k.trait_decl == trait_decl
            && k.phase == fcu::ImplPhase::Runtime
            && k.subject.core == norm_subject
            && k.trait_args.as_slice() == norm_args.as_slice()
        {
            let subst = w.subst_args.iter().map(|tr| tr.core).collect();
            return Some((w.impl_decl, subst));
        }
    }
    // 2. Global canonical evidence committed during elaboration or earlier in monomorphization.
    let key = fcu::TraitDispatchKey {
        trait_decl,
        subject: TypeRef::from_closed(norm_subject),
        trait_args: norm_args.into_iter().collect(),
        phase: fcu::ImplPhase::Runtime,
    };
    pt.fcu
        .lookup_global_trait_evidence(&key)
        .map(|w| (w.impl_decl, w.subst_args.iter().map(|tr| tr.core).collect()))
}

fn select_impl_for_mono(
    pt: &mut PerThread<'_>,
    exec: &FcuElabExecutor,
    scoped: &[(fcu::TraitDispatchKey, fcu::CommittedTraitWitness)],
    trait_decl: DeclId,
    subject_ty: TermId,
    trait_args: &[TermId],
) -> Result<Option<(DeclId, Vec<TermId>)>, String> {
    if let Some(hit) =
        lookup_committed_impl_for_mono(pt, exec, scoped, trait_decl, subject_ty, trait_args)
    {
        return Ok(Some(hit));
    }
    let norm_subject = fcu::UnitExecutor::normalize_term(exec, pt, subject_ty);
    let norm_args: Vec<TermId> = trait_args
        .iter()
        .map(|&t| fcu::UnitExecutor::normalize_term(exec, pt, t))
        .collect();
    let bump = semantic_pool::BumpArena::new();
    let mut inf = semantic_pool::InferenceArena::new(&bump);
    let subj_inf = inf.frozen(TypeRef::from_closed(norm_subject));
    let args_inf: Vec<semantic_pool::InferTermId> = norm_args
        .iter()
        .map(|&t| inf.frozen(TypeRef::from_closed(t)))
        .collect();
    let overlay = fcu_tyres::LocalImplOverlay::default();
    let mounted = fcu_tyres::MountedNamedImpls::default();
    let qctx = fcu_tyres::ImplQueryContext::new(&overlay, &mounted);
    let caps = fcu_tyres::CapabilityEnv::new();
    let stack = fcu_ptc::LocalPtcStack::new();
    let mut world = fcu_ptc::FcuPtcWorld::new(pt.fcu);
    let mut ptc = fcu_tyres::FcuPtcAdapter::new(&stack, &mut world, pt.tid);
    let mut budget = fcu_tyres::Budget::default();
    let reason = match fcu_tyres::select_impl_driving(
        pt,
        exec,
        &mut inf,
        &qctx,
        &caps,
        trait_decl,
        subj_inf,
        &args_inf,
        fcu_tyres::QueryPhase::Runtime,
        &mut ptc,
        &mut budget,
    ) {
        fcu_tyres::ImplSelection::Selected(sel) => {
            let key = fcu::TraitDispatchKey {
                trait_decl,
                subject: TypeRef::from_closed(norm_subject),
                trait_args: norm_args.iter().copied().collect(),
                phase: fcu::ImplPhase::Runtime,
            };
            let witness = fcu::CommittedTraitWitness {
                impl_decl: sel.impl_decl,
                subst_args: sel.subst_args.clone(),
                origin: fcu::CommittedImplOrigin::Global,
            };
            pt.fcu.record_global_trait_evidence(key, witness);
            let subst: Vec<TermId> = sel.subst_args.iter().map(|tr| tr.core).collect();
            return Ok(Some((sel.impl_decl, subst)));
        }
        fcu_tyres::ImplSelection::NotFound => return Ok(None),
        fcu_tyres::ImplSelection::Cycle => "cyclic trait obligation",
        fcu_tyres::ImplSelection::BudgetExhausted => "trait resolution budget exhausted",
        fcu_tyres::ImplSelection::Pending { .. } => "unresolved trait obligation",
        fcu_tyres::ImplSelection::Ambiguous { .. } => "ambiguous trait implementation",
        fcu_tyres::ImplSelection::ElabError(err) => {
            return Err(format!("trait header failed: {err:?}"));
        }
    };
    Err(format!(
        "{reason} during monomorphization of {subject_ty:?} against {trait_decl:?}"
    ))
}

fn instantiate_scoped_evidence(
    pt: &mut PerThread<'_>,
    exec: &FcuElabExecutor,
    raw: Vec<(fcu::TraitDispatchKey, fcu::CommittedTraitWitness)>,
    type_args: &[TermId],
) -> Vec<(fcu::TraitDispatchKey, fcu::CommittedTraitWitness)> {
    if raw.is_empty() || type_args.is_empty() {
        return raw;
    }
    let pool = &pt.fcu.pool;
    raw.into_iter()
        .map(|(mut k, mut w)| {
            let sub_subj = semantic_pool::subst_term(pool, pt.tid, k.subject.core, 0, type_args);
            k.subject.core = fcu::UnitExecutor::normalize_term(exec, pt, sub_subj);
            for arg in &mut k.trait_args {
                let s = semantic_pool::subst_term(pool, pt.tid, *arg, 0, type_args);
                *arg = fcu::UnitExecutor::normalize_term(exec, pt, s);
            }
            for sarg in &mut w.subst_args {
                let s = semantic_pool::subst_term(pool, pt.tid, sarg.core, 0, type_args);
                sarg.core = fcu::UnitExecutor::normalize_term(exec, pt, s);
            }
            (k, w)
        })
        .collect()
}

fn resolve_trait_method_target(
    pt: &mut PerThread<'_>,
    exec: &FcuElabExecutor,
    scoped: &[(fcu::TraitDispatchKey, fcu::CommittedTraitWitness)],
    trait_method_decl: DeclId,
    type_args: &[TermId],
) -> Result<Option<(DeclId, Vec<TermId>)>, String> {
    let Some(meta) = pt.fcu.decls.meta(trait_method_decl) else {
        return Ok(None);
    };
    let Some(parent_trait) = meta.parent.get() else {
        return Ok(None);
    };
    if !pt
        .fcu
        .decls
        .meta(parent_trait)
        .is_some_and(|m| m.kind == DeclKind::Trait)
    {
        return Ok(None);
    }
    let raw_subject_ty = type_args
        .first()
        .copied()
        .ok_or_else(|| format!("missing receiver for trait method {trait_method_decl:?}"))?;
    let hdr = pt
        .ensure_trait_header(parent_trait, exec)
        .map_err(|err| format!("trait header failed during monomorphization: {err:?}"))?;
    let trait_param_count = fcu_tyres::decode_param_decls(&pt.fcu.pool, hdr.type_params).len();
    let trait_args = type_args
        .get(1..1 + trait_param_count)
        .ok_or_else(|| format!("incomplete interface arguments for {trait_method_decl:?}"))?;
    // Unwrap `lift` / `*` wrappers (`quote alloc: lift *A`) when selecting concrete trait impls!
    let mut subject_candidates: Vec<TermId> = vec![raw_subject_ty];
    let mut cur_subj = raw_subject_ty;
    for _ in 0..4 {
        match pt.fcu.pool.view(cur_subj) {
            TermData::Lift(inner) | TermData::Pointer(inner) => {
                cur_subj = inner;
                subject_candidates.push(cur_subj);
            }
            _ => break,
        }
    }
    let mut selected = None;
    for &cand in &subject_candidates {
        let hit = select_impl_for_mono(pt, exec, scoped, parent_trait, cand, trait_args)?;
        if let Some((id, subst)) = hit {
            selected = Some((cand, id, subst));
            break;
        }
    }
    let (subject_ty, impl_decl, impl_subst) = selected.ok_or_else(|| {
        format!("no implementation for trait method {trait_method_decl:?} on {raw_subject_ty:?} during monomorphization")
    })?;
    let method_name = meta.name;

    // Find matching method declared inside `impl_decl`.
    let mut impl_method = None;
    for raw in 0..pt.fcu.decls.decl_count() {
        let d = DeclId(raw);
        if let Some(m) = pt.fcu.decls.meta(d) {
            if m.parent.get() == Some(impl_decl) && m.name == method_name {
                impl_method = Some(d);
                break;
            }
        }
    }

    // Build concrete clause args for the impl method directly from `SelectedImpl::subst_args`
    // (handling `impl JsonDecode for ?T`, `impl DecodeTuple for DecodePair<DecodeSlot<H>, T>`,
    // blanket impls, pointers, tuples, and nominals universally!), followed by method's own args.
    let mut impl_type_args: Vec<TermId> = impl_subst;
    if impl_type_args.is_empty() {
        if let TermData::Nominal { args, .. } = pt.fcu.pool.view(subject_ty) {
            impl_type_args.extend(args.into_iter());
        }
    }
    if let Some(target_method) = impl_method {
        if let Ok(sig) = pt.ensure_decl_sig(target_method, exec) {
            let tparams = fcu_tyres::decode_param_decls(&pt.fcu.pool, sig.type_params);
            let method_arg_base = 1 + trait_param_count;
            let mut full_args = Vec::with_capacity(tparams.len() + type_args.len());
            for (i, pd) in tparams.iter().enumerate() {
                if let Some(&a) = impl_type_args.get(i) {
                    full_args.push(a);
                } else if let Some(&a) =
                    type_args.get(method_arg_base + i.saturating_sub(impl_type_args.len()))
                {
                    full_args.push(a);
                } else if pd.default_val != TermId::ANY_TYPE {
                    let sub = semantic_pool::subst_term(
                        &pt.fcu.pool,
                        pt.tid,
                        pd.default_val,
                        0,
                        &full_args,
                    );
                    full_args.push(sub);
                }
            }
            // Preserve any trailing staged comptime/dependent arguments beyond method clauses.
            let consumed_method_clauses = tparams.len().saturating_sub(impl_type_args.len());
            let trailing_start = method_arg_base + consumed_method_clauses;
            if trailing_start < type_args.len() {
                full_args.extend_from_slice(&type_args[trailing_start..]);
            }
            return Ok(Some((target_method, full_args)));
        }
        return Ok(Some((target_method, impl_type_args)));
    }

    // Default trait method inherited from the trait itself: keep `trait_method_decl` and pass `type_args`.
    Ok(Some((trait_method_decl, type_args.to_vec())))
}

#[derive(Clone, Copy)]
enum CachedTermDepth {
    Exact(u32),
    AtLeast(u32),
}

fn term_nesting_depth(
    pool: &semantic_pool::SemanticPool,
    term: TermId,
    limit: u32,
    cache: &mut fcu_iir::FxHashMap<TermId, CachedTermDepth>,
) -> u32 {
    if limit == 0 {
        return 1;
    }
    let cap = limit + 1;
    if let Some(&cached) = cache.get(&term) {
        match cached {
            CachedTermDepth::Exact(d) => return d.min(cap),
            CachedTermDepth::AtLeast(lb) if lb >= cap => return cap,
            CachedTermDepth::AtLeast(_) => {}
        }
    }
    use semantic_pool::TermData;
    let depth = match pool.view(term) {
        TermData::Pointer(inner)
        | TermData::Optional(inner)
        | TermData::Lift(inner)
        | TermData::PureFunction(inner)
        | TermData::UnsafeFunction(inner)
        | TermData::ComptimeFunction(inner)
        | TermData::AbiFunction { inner, .. }
        | TermData::NormalFormFunction { inner, .. }
        | TermData::RefinedCallback { base: inner, .. }
        | TermData::Computation { result: inner, .. } => {
            1 + term_nesting_depth(pool, inner, limit - 1, cache)
        }
        TermData::Nominal { args, .. }
        | TermData::NormalForm { args, .. }
        | TermData::TraitObject { args, .. } => {
            let mut best = 0;
            for a in args {
                best = best.max(term_nesting_depth(pool, a, limit - 1, cache));
                if best >= limit {
                    break;
                }
            }
            1 + best
        }
        TermData::RefinedTrait { base, args, .. } => {
            let mut best = term_nesting_depth(pool, base, limit - 1, cache);
            if best < limit {
                for a in args {
                    best = best.max(term_nesting_depth(pool, a, limit - 1, cache));
                    if best >= limit {
                        break;
                    }
                }
            }
            1 + best
        }
        TermData::Tuple(elems)
        | TermData::ValTuple(elems)
        | TermData::ClosureContextValue(elems) => {
            let mut best = 0;
            for a in elems {
                best = best.max(term_nesting_depth(pool, a, limit - 1, cache));
                if best >= limit {
                    break;
                }
            }
            1 + best
        }
        TermData::Record(fields) => {
            let mut best = 0;
            for (_, ft) in fields {
                best = best.max(term_nesting_depth(pool, ft, limit - 1, cache));
                if best >= limit {
                    break;
                }
            }
            1 + best
        }
        TermData::Function { params, result } => {
            let mut best = term_nesting_depth(pool, result, limit - 1, cache);
            if best < limit {
                for p in params {
                    best = best.max(term_nesting_depth(pool, p.ty, limit - 1, cache));
                    if best >= limit {
                        break;
                    }
                }
            }
            1 + best
        }
        TermData::Closure {
            environment,
            signature,
        } => {
            let mut best = term_nesting_depth(pool, signature, limit - 1, cache);
            if best < limit {
                for e in environment {
                    best = best.max(term_nesting_depth(pool, e, limit - 1, cache));
                    if best >= limit {
                        break;
                    }
                }
            }
            1 + best
        }
        TermData::ContextualClosure { context, signature } => {
            let d1 = term_nesting_depth(pool, context, limit - 1, cache);
            let d2 = if d1 >= limit {
                d1
            } else {
                term_nesting_depth(pool, signature, limit - 1, cache)
            };
            1 + d1.max(d2)
        }
        TermData::ErrorResult { errors, result } => {
            let mut best = term_nesting_depth(pool, result, limit - 1, cache);
            if best < limit {
                for e in errors {
                    best = best.max(term_nesting_depth(pool, e, limit - 1, cache));
                    if best >= limit {
                        break;
                    }
                }
            }
            1 + best
        }
        _ => 1,
    };
    let entry = if depth <= limit {
        CachedTermDepth::Exact(depth)
    } else {
        CachedTermDepth::AtLeast(cap)
    };
    cache.insert(term, entry);
    depth
}

/// One immutable breadth-first frontier. Only claimed indices can publish;
/// on failure, closing the cursor leaves every earlier index in flight or
/// complete, so ordered commit still returns the earliest error.
struct MonoWave {
    keys: Vec<MonoKey>,
    next: std::sync::atomic::AtomicUsize,
    results: Vec<std::sync::OnceLock<Result<Option<IirUnit>, String>>>,
}

impl MonoWave {
    fn drain(&self, mut lower: impl FnMut(MonoKey) -> Result<Option<IirUnit>, String>) {
        use std::sync::atomic::Ordering;
        loop {
            let i = self.next.fetch_add(1, Ordering::Relaxed);
            let Some(&key) = self.keys.get(i) else { break };
            let result = lower(key);
            if result.is_err() {
                self.next.store(self.keys.len(), Ordering::Relaxed);
            }
            assert!(self.results[i].set(result).is_ok());
        }
    }
}

/// A worker owns its FCU scratch lane across waves. Dedicated acknowledgements
/// make a worker panic disconnect its own waiter even if its peers are idle.
struct MonoWorker {
    start: std::sync::mpsc::SyncSender<std::sync::Arc<MonoWave>>,
    done: std::sync::mpsc::Receiver<()>,
}

fn lower_mono_wave<'scope, 'env: 'scope, 'fcu: 'scope>(
    scope: &'scope std::thread::Scope<'scope, 'env>,
    workers: &mut Vec<MonoWorker>,
    pt: &mut PerThread<'fcu>,
    keys: Vec<MonoKey>,
    lower: &'scope (impl Fn(&mut PerThread<'_>, MonoKey) -> Result<Option<IirUnit>, String> + Sync),
    mut commit: impl FnMut(IirUnit),
) -> Result<(), String> {
    use std::sync::{Arc, mpsc::sync_channel};
    let fcu = pt.fcu;
    let jobs = fcu.num_threads().clamp(1, fcu::MAX_THREADS).min(keys.len());
    if jobs <= 1 || keys.len() <= 2 {
        for key in keys {
            if let Some(unit) = lower(pt, key)? {
                commit(unit);
            }
        }
        return Ok(());
    }

    let wave = Arc::new(MonoWave {
        results: (0..keys.len())
            .map(|_| std::sync::OnceLock::new())
            .collect(),
        keys,
        next: std::sync::atomic::AtomicUsize::new(0),
    });
    // The caller is lane zero. Grow only to the widest wave seen so far.
    for lane in (workers.len() + 1)..jobs {
        let (start, requests) = sync_channel::<Arc<MonoWave>>(1);
        let (ack, done) = sync_channel(1);
        std::thread::Builder::new()
            .name(format!("fcu-mono-{lane}"))
            .stack_size(16 * 1024 * 1024)
            .spawn_scoped(scope, move || {
                let mut worker = PerThread::new(fcu, ThreadId(lane as u16));
                while let Ok(batch) = requests.recv() {
                    batch.drain(|key| lower(&mut worker, key));
                    drop(batch);
                    if ack.send(()).is_err() {
                        break;
                    }
                }
            })
            .expect("spawn FCU mono worker thread");
        workers.push(MonoWorker { start, done });
    }
    let active = &workers[..jobs - 1];
    for worker in active {
        worker
            .start
            .send(Arc::clone(&wave))
            .expect("start FCU mono wave");
    }
    wave.drain(|key| lower(pt, key));
    for worker in active {
        worker.done.recv().expect("finish FCU mono wave");
    }
    let wave = Arc::into_inner(wave).expect("workers released their wave");
    for slot in wave.results {
        if let Some(unit) = slot
            .into_inner()
            .expect("missing FCU mono result before failure")?
        {
            commit(unit);
        }
    }
    Ok(())
}

fn lower_reachable_mono_units(
    fcu: &Fcu,
    exec: &FcuElabExecutor,
    seeds: &[MonoKey],
    mark_seeds_as_tests: bool,
) -> Result<LoweredMonoBatch, String> {
    let mut pt = PerThread::new(fcu, ThreadId(0));
    let mut worklist = MonoWorklist::new();
    let mut seed_decls: BTreeSet<DeclId> = BTreeSet::new();
    for &seed in seeds {
        worklist.enqueue_mono(&fcu.pool, seed);
        if mark_seeds_as_tests {
            seed_decls.insert(seed.decl);
        }
    }

    let mut units: Vec<IirUnit> = Vec::new();
    let mut synth_counter: u32 = 0;
    let mut drop_cursor: usize = 0;
    let mut drop_glue_count = 0usize;
    let mut per_decl_mono_counts: BTreeMap<DeclId, usize> = BTreeMap::new();
    let mut depth_cache: fcu_iir::FxHashMap<TermId, CachedTermDepth> =
        fcu_iir::FxHashMap::default();
    const MAX_MONO_TYPE_DEPTH: u32 = 48;
    const MAX_MONO_PER_DECL: usize = 65536;

    let scoped_evidence_map: std::sync::RwLock<
        fcu_iir::FxHashMap<
            fcu_iir::mono::MonoLookupKey,
            Vec<(fcu::TraitDispatchKey, fcu::CommittedTraitWitness)>,
        >,
    > = std::sync::RwLock::new(fcu_iir::FxHashMap::default());
    let outgoing_scoped_map: std::sync::RwLock<
        fcu_iir::FxHashMap<
            fcu_iir::mono::MonoLookupKey,
            Vec<(fcu::TraitDispatchKey, fcu::CommittedTraitWitness)>,
        >,
    > = std::sync::RwLock::new(fcu_iir::FxHashMap::default());

    let lower_one_key = |pt: &mut PerThread<'_>, key: MonoKey| -> Result<Option<IirUnit>, String> {
        let orig_meta = fcu.decls.meta(key.decl).copied();
        let orig_type_args: Vec<TermId> = fcu.pool.term_slice(key.type_args).into_iter().collect();
        let inherited_scoped = scoped_evidence_map
            .read()
            .expect("scoped_evidence_map lock")
            .get(&key.lookup_key(&fcu.pool))
            .cloned()
            .unwrap_or_default();

        // Resolve trait method calls (`Trait.method`) to their concrete `impl` method target!
        let (target_decl, concrete_type_args, is_trait_redirect) =
            if let Some((impl_method, impl_args)) =
                resolve_trait_method_target(pt, exec, &inherited_scoped, key.decl, &orig_type_args)?
            {
                (impl_method, impl_args, impl_method != key.decl)
            } else {
                (key.decl, orig_type_args, false)
            };

        let target_meta = fcu.decls.meta(target_decl).copied().or(orig_meta);
        let Some(meta) = target_meta else {
            return Ok(None);
        };

        // Skip non-function declarations (types, consts, statics) and bodyless C-ABI externs.
        if !matches!(
            meta.kind,
            DeclKind::Function | DeclKind::Method | DeclKind::Test | DeclKind::OpenFn
        ) {
            return Ok(None);
        }
        let attrs = fcu
            .decls
            .sigs
            .get(target_decl.0)
            .map(|s| s.attrs)
            .unwrap_or_default();
        if attrs.function_flags(meta.flags).contains(DeclFlags::C_ABI)
            && !meta.flags.contains(DeclFlags::HAS_CASE_BODY)
            && exec
                .with_decl_hir(fcu, target_decl, |_, item| {
                    matches!(
                        item.kind,
                        fcu_elab::hir_repr::OwnedItemKind::FnDeclaration(_)
                    )
                })
                .unwrap_or(true)
        {
            return Ok(None);
        }

        let is_default_alloc = env_shape_is_default_allocator(key.env_shape);
        let use_cached_mono = !is_trait_redirect
            && concrete_type_args.is_empty()
            && key.env_shape == RuntimeEnvShapeId::EMPTY;

        // Obtain concrete `BodyIr` and `FnVerificationSummary` for this specialization.
        let (body_arc, summary) = if use_cached_mono {
            let live_handle = fcu.decls.bodies.get(target_decl.0);
            let body_opt = if live_handle.is_live() {
                fcu.body_store.get(live_handle)
            } else {
                None
            };
            let body = match body_opt {
                Some(b) => b,
                None => match pt.drive_unit(fcu::AnalUnit::fn_body(target_decl), exec) {
                    Ok(raw_h) => {
                        let h = fcu::BodyIrHandle(raw_h);
                        if h.is_live() {
                            match fcu.body_store.get(h) {
                                Some(b) => b,
                                None => return Ok(None),
                            }
                        } else {
                            return Ok(None); // bodyless extern / declaration
                        }
                    }
                    Err(e) => {
                        let path = fcu
                            .cold_meta
                            .decl_path(target_decl)
                            .unwrap_or_else(|| format!("decl#{}", target_decl.0));
                        let diag_detail = fcu
                            .diags
                            .sorted_diagnostics()
                            .into_iter()
                            .filter(|d| d.severity == fcu::Severity::Error)
                            .map(|d| d.message)
                            .collect::<Vec<_>>()
                            .join("; ");
                        return Err(format!(
                            "failed to elaborate body of `{path}` during mono lowering: {e:?} ({diag_detail})"
                        ));
                    }
                },
            };
            let sum = fcu
                .decls
                .verify_summaries
                .get(target_decl.0)
                .and_then(|sid| fcu.summaries.get(*sid))
                .copied()
                .unwrap_or_else(|| {
                    let sid = exec.verify_specialized_body(pt, target_decl, &body);
                    fcu.summaries
                        .get(sid)
                        .copied()
                        .unwrap_or_else(FnVerificationSummary::zeroed)
                });
            (body, sum)
        } else {
            let body = {
                let _t = crate::timings::phase("mono.elab_spec");
                match exec.elaborate_specialized_fn_body(
                    pt,
                    target_decl,
                    &concrete_type_args,
                    is_default_alloc,
                ) {
                    Ok(Some(b)) => b,
                    Ok(None) => return Ok(None),
                    Err(e) => {
                        let path = fcu
                            .cold_meta
                            .decl_path(target_decl)
                            .unwrap_or_else(|| format!("decl#{}", target_decl.0));
                        let diag_msg = if let fcu::ElabError::Failed(did) = e {
                            fcu.diags
                                .sorted_diagnostics()
                                .into_iter()
                                .rev()
                                .find(|d| d.id == did)
                                .map(|d| format!(" ({} @ {:?})", d.message, d.span))
                                .unwrap_or_default()
                        } else {
                            String::new()
                        };
                        return Err(format!(
                            "failed to specialize `{path}` with {} type arg(s): {e:?}{diag_msg}",
                            concrete_type_args.len()
                        ));
                    }
                }
            };
            let sid = {
                let _t = crate::timings::phase("mono.verify_spec");
                exec.verify_specialized_body(pt, target_decl, &body)
            };
            let sum = fcu
                .summaries
                .get(sid)
                .copied()
                .unwrap_or_else(FnVerificationSummary::zeroed);
            (body, sum)
        };

        // Global delivery invariant: no artifact with an unresolved deferred trait obligation
        // may ever be lowered or emitted to codegen.
        if body_arc
            .header
            .flags
            .contains(body_ir::BodyFlags::DEFERRED_TRAIT_GOAL)
        {
            let path = fcu
                .cold_meta
                .decl_path(target_decl)
                .unwrap_or_else(|| format!("decl#{}", target_decl.0));
            return Err(format!(
                "cannot emit `{path}`: unresolved deferred trait obligation remained before codegen"
            ));
        }

        // Skip comptime/normal-form/spec/contract-only bodies if accidentally enqueued.
        if body_arc.root.is_none()
            || matches!(
                body_arc.header.phase(),
                Some(body_ir::FunctionPhase::Comptime | body_ir::FunctionPhase::NormalForm)
            )
            || body_arc.header.safety() == Some(body_ir::SafetyLevel::Spec)
        {
            return Ok(None);
        }

        // Issue 0156: Ensure any `DynCall` trait method carrying `requires` preconditions has
        // its contract-only `BodyIr` elaborated before `fcu_iir` lowers precondition guards.
        {
            let body_ref = (*body_arc).as_ref();
            for raw_idx in 0..body_ref.node_count() {
                if let body_ir::ExprView::DynCall { member, .. } =
                    body_ref.expr_view(body_ir::ExprId(raw_idx as u32))
                    && !fcu.decls.bodies.get(member.0).is_live()
                    && fcu
                        .decls
                        .contracts
                        .get(member.0)
                        .is_some_and(|c| !c.preconditions.is_empty())
                {
                    let _ = pt.drive_unit(fcu::AnalUnit::fn_body(member), exec);
                }
            }
        }

        let is_test_unit = meta.kind == DeclKind::Test || seed_decls.contains(&key.decl);
        let lower_key = if is_trait_redirect {
            let args_slice = if concrete_type_args.is_empty() {
                fcu::ExtraSlice::EMPTY
            } else {
                fcu.pool.alloc_term_slice(pt.tid, &concrete_type_args)
            };
            MonoKey::new(target_decl, args_slice, key.env_shape)
        } else {
            key
        };

        let mut unit = {
            let _t = crate::timings::phase("mono.lower_iir");
            lower_mono_unit(pt, lower_key, (*body_arc).as_ref(), &summary).map_err(|diag_id| {
                let path = fcu
                    .cold_meta
                    .decl_path(target_decl)
                    .unwrap_or_else(|| format!("decl#{}", target_decl.0));
                let msg = fcu
                    .diags
                    .sorted_diagnostics()
                    .into_iter()
                    .rev()
                    .find(|d| d.id == diag_id)
                    .map(|d| d.message)
                    .unwrap_or_else(|| format!("diag#{}", diag_id.0));
                format!("fcu_iir lowering failed for `{path}`: {msg}")
            })?
        };

        // Ensure `is_test` flag matches owner so tests stay in `CguKind::TestShard`.
        if is_test_unit {
            unit.link_attrs.is_test = true;
        }

        // Merge caller-inherited scoped evidence with any local/named impls proved inside this body.
        let mut active_scoped = inherited_scoped;
        let own_scoped = instantiate_scoped_evidence(
            pt,
            exec,
            fcu.body_scoped_evidence_for(target_decl),
            &concrete_type_args,
        );
        for (k, w) in own_scoped {
            if let Some((_, existing)) = active_scoped.iter_mut().find(|(ek, _)| *ek == k) {
                *existing = w;
            } else {
                active_scoped.push((k, w));
            }
        }

        // Rewrite trait-method callees in-place to their concrete `impl` method `MonoKey`s
        // so `plan_cgus` and `CguSymbolResolver` link directly against the lowered `IirUnit`!
        {
            let _t_callees = crate::timings::phase("mono.resolve_callees");
            let mut callees_rewritten = false;
            for callee in &mut unit.callees {
                let c_args = fcu.pool.term_slice(callee.type_args);
                if let Some((impl_method, impl_args)) =
                    resolve_trait_method_target(pt, exec, &active_scoped, callee.decl, &c_args)?
                {
                    if impl_method != callee.decl {
                        let args_slice = if impl_args.is_empty() {
                            fcu::ExtraSlice::EMPTY
                        } else {
                            fcu.pool.alloc_term_slice(pt.tid, &impl_args)
                        };
                        *callee = MonoKey::new(impl_method, args_slice, callee.env_shape);
                        callees_rewritten = true;
                    }
                }
            }
            if callees_rewritten {
                unit.recompute_hashes(fcu);
            }
        }
        if !active_scoped.is_empty() {
            outgoing_scoped_map
                .write()
                .expect("outgoing_scoped_map lock")
                .insert(unit.key.lookup_key(&fcu.pool), active_scoped);
        }
        Ok(Some(unit))
    };

    std::thread::scope(|scope| -> Result<(), String> {
        let mut workers = Vec::new();
        loop {
            let mut progressed = false;

            // Drain the entire current wave deterministically, checking recursion & instantiation limits.
            let mut wave: Vec<MonoKey> = Vec::new();
            while let Some(key) = worklist.pop_mono() {
                progressed = true;
                let orig_meta = fcu.decls.meta(key.decl).copied();
                let orig_type_args = fcu.pool.term_slice(key.type_args);

                let max_arg_depth = orig_type_args
                    .iter()
                    .map(|&t| {
                        term_nesting_depth(&fcu.pool, t, MAX_MONO_TYPE_DEPTH + 1, &mut depth_cache)
                    })
                    .max()
                    .unwrap_or(0);
                if max_arg_depth > MAX_MONO_TYPE_DEPTH {
                    let fn_name = fcu
                        .cold_meta
                        .decl_path(key.decl)
                        .or_else(|| orig_meta.map(|m| fcu.pool.sym_str(m.name).to_string()))
                        .unwrap_or_else(|| format!("decl#{}", key.decl.0));
                    return Err(format!(
                        "monomorphization recursion limit exceeded for `{fn_name}`: type argument nesting depth exceeded {MAX_MONO_TYPE_DEPTH} (possible infinite polymorphic recursion)"
                    ));
                }
                let decl_count = per_decl_mono_counts.entry(key.decl).or_insert(0);
                *decl_count += 1;
                if *decl_count > MAX_MONO_PER_DECL {
                    let fn_name = fcu
                        .cold_meta
                        .decl_path(key.decl)
                        .or_else(|| orig_meta.map(|m| fcu.pool.sym_str(m.name).to_string()))
                        .unwrap_or_else(|| format!("decl#{}", key.decl.0));
                    return Err(format!(
                        "monomorphization limit exceeded for `{fn_name}`: generated more than {MAX_MONO_PER_DECL} distinct instantiations (possible infinite polymorphic recursion)"
                    ));
                }
                wave.push(key);
            }

            let mut scoped_conflict: Option<String> = None;
            lower_mono_wave(scope, &mut workers, &mut pt, wave, &lower_one_key, |unit| {
                let caller_scoped = outgoing_scoped_map
                    .write()
                    .expect("outgoing_scoped_map lock")
                    .remove(&unit.key.lookup_key(&fcu.pool));
                for &callee in &unit.callees {
                    if let Some(ref ev) = caller_scoped {
                        let callee_lk = callee.lookup_key(&fcu.pool);
                        let mut guard = scoped_evidence_map
                            .write()
                            .expect("scoped_evidence_map lock");
                        let entry = guard.entry(callee_lk).or_default();
                        for (k, w) in ev {
                            if let Some((_, existing)) = entry.iter().find(|(ek, _)| ek == k) {
                                if existing.impl_decl != w.impl_decl && scoped_conflict.is_none() {
                                    scoped_conflict = Some(format!(
                                        "conflicting scoped trait implementations ({:?} vs {:?}) delivered to generic callee {:?}",
                                        existing.impl_decl, w.impl_decl, callee.decl
                                    ));
                                }
                            } else {
                                entry.push((k.clone(), w.clone()));
                            }
                        }
                    }
                    worklist.enqueue_mono(&fcu.pool, callee);
                }
                for &dg in &unit.drop_glues {
                    worklist.record_drop_glue(&fcu.pool, dg);
                }
                for &vt in &unit.vtables {
                    worklist.record_vtable(&fcu.pool, vt);
                }
                units.push(unit);
            })?;
            if let Some(conflict_msg) = scoped_conflict {
                return Err(conflict_msg);
            }

            // Drain ONLY newly discovered `DropGlueRoot`s since the previous wave (via an
            // incremental cursor over `worklist.drop_glues()`, which is already structurally
            // deduplicated and append-only).
            let drop_end = worklist.drop_glues().len();
            while drop_cursor < drop_end {
                let root = worklist.drop_glues()[drop_cursor];
                drop_cursor += 1;
                progressed = true;
                let synth_decl = DeclId(u32::MAX - 16 - synth_counter);
                synth_counter += 1;
                let (dg_unit, extra_callees, extra_drops) =
                    synthesize_drop_glue_unit(&mut pt, exec, root, synth_decl)?;
                for callee in extra_callees {
                    worklist.enqueue_mono(&fcu.pool, callee);
                }
                for child_drop in extra_drops {
                    worklist.record_drop_glue(&fcu.pool, child_drop);
                }
                units.push(dg_unit);
                drop_glue_count += 1;
            }

            if !progressed {
                break;
            }
        }

        Ok(())
    })?;

    // Check concrete dispatch and implicit cleanup before inlining obscures
    // call boundaries or any CGU caches a stale termination guarantee.
    let failed = fcu_iir::reconcile_concrete_termination(fcu, &mut units);
    if !failed.is_empty() {
        let mut names: Vec<_> = failed
            .into_iter()
            .map(|decl| {
                fcu.cold_meta
                    .decl_path(decl)
                    .unwrap_or_else(|| format!("decl#{}", decl.0))
            })
            .collect();
        names.sort();
        return Err(format!(
            "[E{}] Error: P5 total purity requires proven termination. Recursive call cycle after monomorphization affects {}",
            fcu_verify::diag_code::PURE_VIOLATION,
            names.join(", "),
        ));
    }

    // Run closed `inline effect` joint inlining & handler elimination before CGU planning,
    // then populate callee effect rows for Evidence Passing ABI.
    {
        let _t = crate::timings::phase("fcu.inline_effects");
        let _ = fcu_iir::optimize_inline_effects(fcu, &mut units);
    }
    {
        let _t = crate::timings::phase("fcu.populate_callee_effect_rows");
        fcu_iir::populate_callee_effect_rows(fcu, &mut units);
    }

    Ok(LoweredMonoBatch {
        units,
        drop_glue_count,
        next_synth_id: synth_counter,
    })
}

fn collect_runtime_hole_indices_driver(
    pool: &semantic_pool::SemanticPool,
    term: TermId,
    out: &mut Vec<u16>,
    depth: usize,
) {
    if depth > 24 || term.is_preinterned() {
        return;
    }
    match pool.view(term) {
        TermData::Hole {
            index,
            sort: fcu::Sort::Runtime,
        } => {
            if !out.contains(&index) {
                out.push(index);
            }
        }
        TermData::Pointer(i)
        | TermData::Optional(i)
        | TermData::Lift(i)
        | TermData::PureFunction(i)
        | TermData::UnsafeFunction(i)
        | TermData::ComptimeFunction(i)
        | TermData::AbiFunction { inner: i, .. }
        | TermData::NormalFormFunction { inner: i, .. } => {
            collect_runtime_hole_indices_driver(pool, i, out, depth + 1);
        }
        TermData::Nominal { args, .. }
        | TermData::NormalForm { args, .. }
        | TermData::TraitObject { args, .. }
        | TermData::AssociatedType { args, .. }
        | TermData::ComptimeCall { args, .. } => {
            for a in args {
                collect_runtime_hole_indices_driver(pool, a, out, depth + 1);
            }
        }
        TermData::Tuple(es) | TermData::ValTuple(es) | TermData::ClosureContextValue(es) => {
            for e in es {
                collect_runtime_hole_indices_driver(pool, e, out, depth + 1);
            }
        }
        TermData::Record(fields) | TermData::ValRecord(fields) => {
            for (_, fty) in fields {
                collect_runtime_hole_indices_driver(pool, fty, out, depth + 1);
            }
        }
        TermData::ValNominal { ty, fields, .. } => {
            collect_runtime_hole_indices_driver(pool, ty, out, depth + 1);
            for f in fields {
                collect_runtime_hole_indices_driver(pool, f, out, depth + 1);
            }
        }
        TermData::ValListConcat { ty, parts } => {
            collect_runtime_hole_indices_driver(pool, ty, out, depth + 1);
            for p in parts {
                collect_runtime_hole_indices_driver(pool, p, out, depth + 1);
            }
        }
        TermData::Closure {
            environment,
            signature,
        } => {
            for c in environment {
                collect_runtime_hole_indices_driver(pool, c, out, depth + 1);
            }
            collect_runtime_hole_indices_driver(pool, signature, out, depth + 1);
        }
        TermData::ContextualClosure { context, signature } => {
            collect_runtime_hole_indices_driver(pool, context, out, depth + 1);
            collect_runtime_hole_indices_driver(pool, signature, out, depth + 1);
        }
        TermData::ErrorResult { errors, result } => {
            for e in errors {
                collect_runtime_hole_indices_driver(pool, e, out, depth + 1);
            }
            collect_runtime_hole_indices_driver(pool, result, out, depth + 1);
        }
        TermData::DeferredErrorResult { errors, result } => {
            collect_runtime_hole_indices_driver(pool, errors, out, depth + 1);
            collect_runtime_hole_indices_driver(pool, result, out, depth + 1);
        }
        TermData::Computation { result, .. } => {
            collect_runtime_hole_indices_driver(pool, result, out, depth + 1);
        }
        TermData::Function { params, result } => {
            for p in params {
                collect_runtime_hole_indices_driver(pool, p.ty, out, depth + 1);
            }
            collect_runtime_hole_indices_driver(pool, result, out, depth + 1);
        }
        _ => {}
    }
}

fn max_runtime_hole_in_term(
    pool: &semantic_pool::SemanticPool,
    term: TermId,
    depth: usize,
) -> Option<u16> {
    if depth > 24 {
        return None;
    }
    match pool.view(term) {
        TermData::Hole {
            index,
            sort: fcu::Sort::Runtime,
        } => Some(index),
        TermData::Pointer(i) | TermData::Optional(i) | TermData::Lift(i) => {
            max_runtime_hole_in_term(pool, i, depth + 1)
        }
        TermData::Nominal { args, .. }
        | TermData::NormalForm { args, .. }
        | TermData::TraitObject { args, .. }
        | TermData::Tuple(args)
        | TermData::ValTuple(args)
        | TermData::ClosureContextValue(args) => args
            .into_iter()
            .filter_map(|a| max_runtime_hole_in_term(pool, a, depth + 1))
            .max(),
        TermData::RefinedTrait { base, args, .. } => std::iter::once(base)
            .chain(args)
            .filter_map(|a| max_runtime_hole_in_term(pool, a, depth + 1))
            .max(),
        TermData::RefinedCallback { base, .. } => max_runtime_hole_in_term(pool, base, depth + 1),
        TermData::Record(fields) | TermData::ValRecord(fields) => fields
            .into_iter()
            .filter_map(|(_, ft)| max_runtime_hole_in_term(pool, ft, depth + 1))
            .max(),
        TermData::Closure {
            environment,
            signature,
        } => environment
            .into_iter()
            .chain(std::iter::once(signature))
            .filter_map(|t| max_runtime_hole_in_term(pool, t, depth + 1))
            .max(),
        TermData::ContextualClosure { context, signature } => [context, signature]
            .into_iter()
            .filter_map(|t| max_runtime_hole_in_term(pool, t, depth + 1))
            .max(),
        TermData::ValNominal { ty, fields, .. } => std::iter::once(ty)
            .chain(fields)
            .filter_map(|t| max_runtime_hole_in_term(pool, t, depth + 1))
            .max(),
        TermData::ValListConcat { ty, parts } => std::iter::once(ty)
            .chain(parts)
            .filter_map(|t| max_runtime_hole_in_term(pool, t, depth + 1))
            .max(),
        TermData::ErrorResult { errors, result } => errors
            .into_iter()
            .chain(std::iter::once(result))
            .filter_map(|t| max_runtime_hole_in_term(pool, t, depth + 1))
            .max(),
        _ => None,
    }
}

fn synthesize_drop_glue_unit(
    pt: &mut PerThread<'_>,
    exec: &FcuElabExecutor,
    root: DropGlueRoot,
    synth_decl: DeclId,
) -> Result<(IirUnit, Vec<MonoKey>, Vec<DropGlueRoot>), String> {
    let fcu = pt.fcu;
    let (sym, link_digest) = fcu_iir::symbol::drop_symbol(fcu, &root);
    let ptr_ty = fcu.pool.intern_term(pt.tid, &TermKey::Pointer(root.ty));
    let void_tr = TypeRef::from_closed(TermId::VOID);

    let key = MonoKey::monomorphic(synth_decl);
    let shape = fcu_iir::resolve_runtime_env_shape(root.env_shape);
    let pkey = compute_physical_codegen_key(fcu, pt.tid, key, &shape, TermId::EMPTY_ROW, 0);

    let mut env_params = Vec::new();
    let mut env_locals = Vec::new();
    for slot in shape.physical_slots() {
        let env_loc = LocalIdx((1 + env_locals.len()) as u32);
        let ty = TypeRef::from_closed(slot.carrier_ty);
        env_locals.push(IirLocalMeta {
            ty,
            name: fcu::OptSymId::NONE,
            flags: body_ir::LocalFlags::PARAM,
            scope_depth: 0,
        });
        env_params.push(fcu_iir::IirEnvParam {
            decl: DeclId(0),
            hole_id: slot.hole_id,
            local: env_loc,
            ty,
            delivery_kind: slot.kind,
            global_id: None,
        });
    }
    let ptr_env = if let Some(max_h) = max_runtime_hole_in_term(&fcu.pool, ptr_ty, 0) {
        let mut atoms = Vec::with_capacity(max_h as usize + 1);
        for h in 0..=(max_h as u32) {
            if (h as usize) < env_params.len() {
                atoms.push(semantic_pool::RuntimeAtom::bound(0, h));
            } else {
                atoms.push(semantic_pool::RuntimeAtom::global(fcu::GlobalRuntimeId(0)));
            }
        }
        fcu.pool.intern_env(pt.tid, &atoms)
    } else {
        fcu::RuntimeEnvId::EMPTY
    };
    let ptr_tr = TypeRef::new(ptr_ty, ptr_env);

    let mut locals = vec![IirLocalMeta {
        ty: ptr_tr,
        name: fcu::OptSymId::NONE,
        flags: body_ir::LocalFlags::PARAM,
        scope_depth: 0,
    }];
    locals.extend(env_locals);

    let mut unit = IirUnit {
        key,
        physical_key: pkey,
        owner_pkg: PackageId(0),
        owner_module: ModuleId(0),
        symbol: sym,
        link_digest,
        content_hash: [0u8; 32],
        abi_signature_hash: [0u8; 16],
        params: vec![IirParam {
            local: LocalIdx(0),
            name: fcu::OptSymId::NONE,
            ty: ptr_tr,
            ptr_attrs: fcu_iir::PointerParamAttrs::default(),
            disposition: fcu_iir::AffineParamDisposition::BorrowMut,
        }],
        env_params,
        return_ty: void_tr,
        error_row: TermId::EMPTY_ROW,
        effect_row: TermId::EMPTY_ROW,
        env_delivery_plan: fcu_iir::RuntimeEnvDeliveryPlan::default(),
        behavior: {
            let mut b = BehaviorAttributes::from_summary(&FnVerificationSummary::zeroed());
            b.safety_level = fcu::SafetyLevel::Verified;
            b.memory_effect = fcu::MemoryEffect::Unknown;
            b
        },
        separated_params: Vec::new(),
        callsite_behaviors: Vec::new(),
        link_attrs: FunctionLinkAttrs {
            abi: CallConv::FlurryFast,
            ..FunctionLinkAttrs::default()
        },
        cleanup_sites: Vec::new(),
        ops: Vec::new(),
        data: Vec::new(),
        tys: Vec::new(),
        extra: Vec::new(),
        spans: Vec::new(),
        locals,
        patterns: body_ir::PatternStore::default(),
        pat_exprs: Vec::new(),
        match_plans: Vec::new(),
        root: fcu_iir::IirId::NONE,
        callees: Vec::new(),
        callee_effect_rows: Vec::new(),
        callee_takes_exec_ctx: Vec::new(),
        drop_glues: Vec::new(),
        vtables: Vec::new(),
        nominals: Vec::new(),
        statics: Vec::new(),
    };

    let mut extra_callees = Vec::new();
    let mut extra_drops = Vec::new();
    let mut stmts = Vec::new();

    // Both Drop and the OptionCase discriminator receive one pointer and
    // the current glue's physical environment. Optional adds no new holes
    // to its payload. A parent field's environment was already projected
    // and compacted when this glue was requested.
    let push_receiver_call = |unit: &mut IirUnit,
                              callees: &mut Vec<MonoKey>,
                              decl: DeclId,
                              args: fcu::ExtraSlice,
                              receiver: TypeRef,
                              result: TypeRef| {
        let key = MonoKey::new(decl, args, root.env_shape);
        let callee = unit.callees.len() as u32;
        unit.callees.push(key);
        callees.push(key);
        let base = unit.push_inst(IirOp::Local, 0, receiver, SourceRange::DUMMY);
        let extra = unit.extra.len() as u32;
        unit.extra
            .extend_from_slice(&[1, unit.env_params.len() as u32, u32::MAX, base.0]);
        for i in 0..unit.env_params.len() {
            let param = unit.env_params[i];
            let value = unit.push_inst(
                IirOp::Local,
                param.local.0 as u64,
                param.ty,
                SourceRange::DUMMY,
            );
            unit.extra.push(value.0);
        }
        unit.push_inst(
            IirOp::CallDirect,
            body_ir::pack2(callee, extra),
            result,
            SourceRange::DUMMY,
        )
    };

    // 1. If `root.ty` implements `Drop`, call `Drop.drop(self_ptr)` first (Flurry drops outer
    //    type before recursively dropping its fields!).
    if let Some(drop_tr) = fcu.protocols.drop_trait {
        if let Some((impl_decl, impl_subst)) =
            select_impl_for_mono(pt, exec, &[], drop_tr, root.ty, &[])?
        {
            let mut drop_method_decl = None;
            for raw in 0..fcu.decls.decl_count() {
                let d = DeclId(raw);
                if let Some(m) = fcu.decls.meta(d) {
                    if m.parent.get() == Some(impl_decl) && fcu.pool.sym_str(m.name) == "drop" {
                        drop_method_decl = Some(d);
                        break;
                    }
                }
            }
            if let Some(dm) = drop_method_decl {
                let mut impl_args: Vec<TermId> = impl_subst;
                if impl_args.is_empty() {
                    if let TermData::Nominal { args, .. } = fcu.pool.view(root.ty) {
                        impl_args.extend(args.into_iter());
                    }
                }
                let args_slice = if impl_args.is_empty() {
                    fcu::ExtraSlice::EMPTY
                } else {
                    fcu.pool.alloc_term_slice(pt.tid, &impl_args)
                };
                let call_id = push_receiver_call(
                    &mut unit,
                    &mut extra_callees,
                    dm,
                    args_slice,
                    ptr_tr,
                    void_tr,
                );
                stmts.push(call_id);
            }
        }
    }

    let push_drop_ptr = |unit: &mut IirUnit,
                         extra_drops: &mut Vec<DropGlueRoot>,
                         fptr: fcu_iir::IirId,
                         ft: TermId|
     -> fcu_iir::IirId {
        // Issue 0144: Compact each dropped field/element's runtime holes to canonical 0-based
        // indices and slice `root.env_shape` + `fptr`'s `RuntimeEnvId` so independent allocators
        // in tuples/closures/structs/enums always route to their own exact env parameter.
        let mut holes: Vec<u16> = Vec::new();
        collect_runtime_hole_indices_driver(&fcu.pool, ft, &mut holes, 0);
        holes.sort_unstable();
        let (eff_ft, child_env) = if holes.is_empty() {
            (ft, RuntimeEnvShapeId::EMPTY)
        } else {
            let compacted_ft = if holes.iter().enumerate().all(|(i, &h)| usize::from(h) == i) {
                ft
            } else {
                semantic_pool::subst_holes(&fcu.pool, pt.tid, ft, &mut |idx, sort| {
                    if sort != fcu::Sort::Runtime {
                        return None;
                    }
                    let pos = holes.iter().position(|&h| h == idx)?;
                    Some(fcu.pool.intern_term(
                        pt.tid,
                        &TermKey::Hole {
                            index: pos as u16,
                            sort: fcu::Sort::Runtime,
                        },
                    ))
                })
            };
            let mut child_slots: Vec<fcu_iir::RuntimeEnvSlotSpec> = Vec::with_capacity(holes.len());
            let mut fptr_atoms: Vec<semantic_pool::RuntimeAtom> = Vec::with_capacity(holes.len());
            for (new_i, &old_h) in holes.iter().enumerate() {
                let pslot = shape
                    .slots
                    .iter()
                    .find(|s| s.hole_id == u32::from(old_h))
                    .or_else(|| shape.slots.get(old_h as usize));
                if let Some(ps) = pslot {
                    let mut cs = *ps;
                    cs.hole_id = new_i as u32;
                    child_slots.push(cs);
                    if let Some(ep) = unit.env_params.iter().find(|ep| ep.hole_id == ps.hole_id) {
                        fptr_atoms
                            .push(semantic_pool::RuntimeAtom::local(synth_decl.0, ep.local.0));
                    } else if let Some(gid) = ps.global_id {
                        fptr_atoms.push(semantic_pool::RuntimeAtom::global(gid));
                    } else {
                        fptr_atoms
                            .push(semantic_pool::RuntimeAtom::global(fcu::GlobalRuntimeId(0)));
                    }
                } else {
                    child_slots.push(fcu_iir::RuntimeEnvSlotSpec::physical(
                        &fcu.pool,
                        new_i as u32,
                        TermId::TY_PTR_VOID,
                    ));
                    if let Some(ep) = unit
                        .env_params
                        .iter()
                        .find(|ep| ep.hole_id == u32::from(old_h))
                        .or_else(|| unit.env_params.get(old_h as usize))
                    {
                        fptr_atoms
                            .push(semantic_pool::RuntimeAtom::local(synth_decl.0, ep.local.0));
                    } else {
                        fptr_atoms
                            .push(semantic_pool::RuntimeAtom::global(fcu::GlobalRuntimeId(0)));
                    }
                }
            }
            let all_default = !child_slots.is_empty()
                && child_slots
                    .iter()
                    .all(|s| s.kind == fcu_iir::EnvSlotDeliveryKind::DefaultAllocator);
            let child_shape = if child_slots.len() == 1
                && child_slots[0].kind == fcu_iir::EnvSlotDeliveryKind::DefaultAllocator
            {
                RuntimeEnvShapeId::DEFAULT_ALLOCATOR
            } else {
                fcu_iir::intern_runtime_env_shape(fcu_iir::RuntimeEnvShape {
                    slots: child_slots.into_iter().collect(),
                    eliminates_alloc_err: all_default,
                    alloc_err_ty: shape.alloc_err_ty,
                })
            };
            let fptr_env = fcu.pool.intern_env(pt.tid, &fptr_atoms);
            let eff_ptr_ty = fcu
                .pool
                .intern_term(pt.tid, &TermKey::Pointer(compacted_ft));
            unit.tys[fptr.index()] = TypeRef::new(eff_ptr_ty, fptr_env);
            (compacted_ft, child_shape)
        };
        let child_root = DropGlueRoot::new(eff_ft, child_env);
        let glue_idx = if let Some(pos) = unit.drop_glues.iter().position(|r| *r == child_root) {
            pos as u32
        } else {
            let idx = unit.drop_glues.len() as u32;
            unit.drop_glues.push(child_root);
            idx
        };
        extra_drops.push(child_root);
        let extra_idx = unit.extra.len() as u32;
        unit.extra.extend_from_slice(&[fptr.0, eff_ft.0, glue_idx]);
        unit.push_inst(
            IirOp::DropCallPtr,
            body_ir::pack_sub(fcu_iir::CleanupActionKind::InvokeDrop as u8, extra_idx),
            void_tr,
            SourceRange::DUMMY,
        )
    };

    // 2. Recursively drop fields/elements/payloads in REVERSE declaration/index order
    //    (`docs/resource-management/drop-elaboration.md`, "聚合责任").
    match fcu.pool.view(root.ty) {
        TermData::Nominal { decl, args } => {
            if let Some(hdr) = fcu.decls.nominals.get(decl.0) {
                let arg_vec: Vec<TermId> = args.into_iter().collect();
                match hdr.kind {
                    DeclKind::Struct | DeclKind::SyntheticStruct => {
                        let is_packed_byte =
                            hdr.packed_mode == semantic_pool::PackedMode::Byte as u8;
                        let words = fcu.pool.extra_slice(hdr.fields);
                        for (fi, chunk) in words.chunks_exact(2).enumerate().rev() {
                            let raw_ft = TermId(chunk[1]);
                            let ft = if arg_vec.is_empty() {
                                raw_ft
                            } else {
                                semantic_pool::subst_term(&fcu.pool, pt.tid, raw_ft, 0, &arg_vec)
                            };
                            if term_needs_drop_shallow(fcu, pt.tid, ft) {
                                let field_ptr_ty =
                                    fcu.pool.intern_term(pt.tid, &TermKey::Pointer(ft));
                                let field_ptr_env =
                                    if max_runtime_hole_in_term(&fcu.pool, ft, 0).is_some() {
                                        ptr_env
                                    } else {
                                        fcu::RuntimeEnvId::EMPTY
                                    };
                                let field_ptr_tr = TypeRef::new(field_ptr_ty, field_ptr_env);
                                let base_ptr =
                                    unit.push_inst(IirOp::Local, 0, ptr_tr, SourceRange::DUMMY);
                                let pf_extra = unit.extra.len() as u32;
                                unit.extra.push(decl.0);
                                unit.extra.push(fi as u32);
                                let fptr = unit.push_inst(
                                    IirOp::PtrField,
                                    body_ir::pack2(base_ptr.0, pf_extra),
                                    field_ptr_tr,
                                    SourceRange::DUMMY,
                                );
                                let drop_ptr = if is_packed_byte {
                                    // Copy each unaligned `Drop` field via `align 1` load into a
                                    // properly aligned stack temporary before invoking its drop
                                    // glue (`issues/0044`, Defect 2).
                                    let field_tr = TypeRef::new(ft, field_ptr_env);
                                    let fval = unit.push_inst(
                                        IirOp::ReadPtr,
                                        fptr.0 as u64,
                                        field_tr,
                                        SourceRange::DUMMY,
                                    );
                                    let tmp_local = LocalIdx(unit.locals.len() as u32);
                                    unit.locals.push(IirLocalMeta {
                                        ty: field_tr,
                                        name: fcu::OptSymId::NONE,
                                        flags: body_ir::LocalFlags::empty(),
                                        scope_depth: 0,
                                    });
                                    let init_tmp = unit.push_inst(
                                        IirOp::Let,
                                        body_ir::pack2(tmp_local.0, fval.0),
                                        void_tr,
                                        SourceRange::DUMMY,
                                    );
                                    stmts.push(init_tmp);
                                    let tmp_ref = unit.push_inst(
                                        IirOp::Local,
                                        tmp_local.0 as u64,
                                        field_tr,
                                        SourceRange::DUMMY,
                                    );
                                    unit.push_inst(
                                        IirOp::AddressOf,
                                        tmp_ref.0 as u64,
                                        field_ptr_tr,
                                        SourceRange::DUMMY,
                                    )
                                } else {
                                    fptr
                                };
                                let drop_inst =
                                    push_drop_ptr(&mut unit, &mut extra_drops, drop_ptr, ft);
                                stmts.push(drop_inst);
                            }
                        }
                    }
                    DeclKind::Newtype => {
                        let words = fcu.pool.extra_slice(hdr.fields);
                        if let Some(chunk) = words.chunks_exact(2).next() {
                            let raw_ft = TermId(chunk[1]);
                            let ft = if arg_vec.is_empty() {
                                raw_ft
                            } else {
                                semantic_pool::subst_term(&fcu.pool, pt.tid, raw_ft, 0, &arg_vec)
                            };
                            if ft != root.ty && term_needs_drop_shallow(fcu, pt.tid, ft) {
                                let base_ptr =
                                    unit.push_inst(IirOp::Local, 0, ptr_tr, SourceRange::DUMMY);
                                let drop_inst =
                                    push_drop_ptr(&mut unit, &mut extra_drops, base_ptr, ft);
                                stmts.push(drop_inst);
                            }
                        }
                    }
                    DeclKind::Enum | DeclKind::SyntheticEnum => {
                        let words = fcu.pool.extra_slice(hdr.variants);
                        if !words.is_empty() {
                            let variant_count = words[0] as usize;
                            let mut variants_fields: Vec<(u32, Vec<TermId>)> =
                                Vec::with_capacity(variant_count);
                            let mut cursor = 1usize;
                            for vi in 0..variant_count {
                                if cursor + 3 > words.len() {
                                    break;
                                }
                                let fcount = words[cursor + 2] as usize;
                                cursor += 3;
                                let mut fts = Vec::with_capacity(fcount);
                                for _ in 0..fcount {
                                    if cursor + 2 > words.len() {
                                        break;
                                    }
                                    let raw_ft = TermId(words[cursor + 1]);
                                    cursor += 2;
                                    let ft = if arg_vec.is_empty() {
                                        raw_ft
                                    } else {
                                        semantic_pool::subst_term(
                                            &fcu.pool, pt.tid, raw_ft, 0, &arg_vec,
                                        )
                                    };
                                    fts.push(ft);
                                }
                                variants_fields.push((vi as u32, fts));
                            }
                            let any_variant_drops = variants_fields.iter().any(|(_, fts)| {
                                fts.iter()
                                    .any(|&ft| term_needs_drop_shallow(fcu, pt.tid, ft))
                            });
                            if any_variant_drops {
                                if variant_count == 1 {
                                    if let Some((_, fts)) = variants_fields.into_iter().next() {
                                        if fts.len() == 1 {
                                            let ft = fts[0];
                                            if term_needs_drop_shallow(fcu, pt.tid, ft) {
                                                let fptr_ty = fcu
                                                    .pool
                                                    .intern_term(pt.tid, &TermKey::Pointer(ft));
                                                let fptr_env =
                                                    if max_runtime_hole_in_term(&fcu.pool, ft, 0)
                                                        .is_some()
                                                    {
                                                        ptr_env
                                                    } else {
                                                        fcu::RuntimeEnvId::EMPTY
                                                    };
                                                let base_ptr = unit.push_inst(
                                                    IirOp::Local,
                                                    0,
                                                    TypeRef::new(fptr_ty, fptr_env),
                                                    SourceRange::DUMMY,
                                                );
                                                stmts.push(push_drop_ptr(
                                                    &mut unit,
                                                    &mut extra_drops,
                                                    base_ptr,
                                                    ft,
                                                ));
                                            }
                                        } else {
                                            for (fi, ft) in fts.into_iter().enumerate().rev() {
                                                if term_needs_drop_shallow(fcu, pt.tid, ft) {
                                                    let fptr_ty = fcu
                                                        .pool
                                                        .intern_term(pt.tid, &TermKey::Pointer(ft));
                                                    let base_ptr = unit.push_inst(
                                                        IirOp::Local,
                                                        0,
                                                        ptr_tr,
                                                        SourceRange::DUMMY,
                                                    );
                                                    let fptr_env = if max_runtime_hole_in_term(
                                                        &fcu.pool, ft, 0,
                                                    )
                                                    .is_some()
                                                    {
                                                        ptr_env
                                                    } else {
                                                        fcu::RuntimeEnvId::EMPTY
                                                    };
                                                    let fptr = unit.push_inst(
                                                        IirOp::PtrAnonField,
                                                        body_ir::pack2(base_ptr.0, fi as u32),
                                                        TypeRef::new(fptr_ty, fptr_env),
                                                        SourceRange::DUMMY,
                                                    );
                                                    stmts.push(push_drop_ptr(
                                                        &mut unit,
                                                        &mut extra_drops,
                                                        fptr,
                                                        ft,
                                                    ));
                                                }
                                            }
                                        }
                                    }
                                } else {
                                    let tag_term = match semantic_pool::sum_tag_bits(variant_count)
                                    {
                                        Ok(8) => TermId::U8,
                                        Ok(16) => TermId::U16,
                                        _ => TermId::U32,
                                    };
                                    let tag_ptr_ty =
                                        fcu.pool.intern_term(pt.tid, &TermKey::Pointer(tag_term));
                                    let base_ptr =
                                        unit.push_inst(IirOp::Local, 0, ptr_tr, SourceRange::DUMMY);
                                    let tag_ptr = unit.push_inst(
                                        IirOp::PtrAnonField,
                                        body_ir::pack2(base_ptr.0, 0),
                                        TypeRef::from_closed(tag_ptr_ty),
                                        SourceRange::DUMMY,
                                    );
                                    let tag_val = unit.push_inst(
                                        IirOp::ReadPtr,
                                        tag_ptr.0 as u64,
                                        TypeRef::from_closed(tag_term),
                                        SourceRange::DUMMY,
                                    );
                                    let mut chain =
                                        unit.push_inst(IirOp::Unit, 0, void_tr, SourceRange::DUMMY);
                                    for (vi, fts) in variants_fields.into_iter().rev() {
                                        if !fts
                                            .iter()
                                            .any(|&ft| term_needs_drop_shallow(fcu, pt.tid, ft))
                                        {
                                            continue;
                                        }
                                        let tup_term =
                                            fcu.pool.intern_term(pt.tid, &TermKey::Tuple(&fts));
                                        let tup_ptr_ty = fcu
                                            .pool
                                            .intern_term(pt.tid, &TermKey::Pointer(tup_term));
                                        let bptr = unit.push_inst(
                                            IirOp::Local,
                                            0,
                                            ptr_tr,
                                            SourceRange::DUMMY,
                                        );
                                        let tup_env =
                                            if max_runtime_hole_in_term(&fcu.pool, tup_term, 0)
                                                .is_some()
                                            {
                                                ptr_env
                                            } else {
                                                fcu::RuntimeEnvId::EMPTY
                                            };
                                        let pay_ptr = unit.push_inst(
                                            IirOp::PtrAnonField,
                                            body_ir::pack2(bptr.0, 1),
                                            TypeRef::new(tup_ptr_ty, tup_env),
                                            SourceRange::DUMMY,
                                        );
                                        let mut v_stmts = Vec::new();
                                        for (fi, ft) in fts.into_iter().enumerate().rev() {
                                            if term_needs_drop_shallow(fcu, pt.tid, ft) {
                                                let fptr_ty = fcu
                                                    .pool
                                                    .intern_term(pt.tid, &TermKey::Pointer(ft));
                                                let fptr_env =
                                                    if max_runtime_hole_in_term(&fcu.pool, ft, 0)
                                                        .is_some()
                                                    {
                                                        ptr_env
                                                    } else {
                                                        fcu::RuntimeEnvId::EMPTY
                                                    };
                                                let fptr = unit.push_inst(
                                                    IirOp::PtrAnonField,
                                                    body_ir::pack2(pay_ptr.0, fi as u32),
                                                    TypeRef::new(fptr_ty, fptr_env),
                                                    SourceRange::DUMMY,
                                                );
                                                v_stmts.push(push_drop_ptr(
                                                    &mut unit,
                                                    &mut extra_drops,
                                                    fptr,
                                                    ft,
                                                ));
                                            }
                                        }
                                        let v_unit = unit.push_inst(
                                            IirOp::Unit,
                                            0,
                                            void_tr,
                                            SourceRange::DUMMY,
                                        );
                                        let v_extra = unit.extra.len() as u32;
                                        unit.extra.push(v_stmts.len() as u32);
                                        for s in v_stmts {
                                            unit.extra.push(s.0);
                                        }
                                        let then_br = unit.push_inst(
                                            IirOp::Block,
                                            body_ir::pack2(v_unit.0, v_extra),
                                            void_tr,
                                            SourceRange::DUMMY,
                                        );
                                        let lit_vi = unit.push_inst(
                                            IirOp::LitU64,
                                            vi as u64,
                                            TypeRef::from_closed(tag_term),
                                            SourceRange::DUMMY,
                                        );
                                        let cmp_extra = unit.extra.len() as u32;
                                        unit.extra.extend_from_slice(&[tag_val.0, lit_vi.0]);
                                        let cond = unit.push_inst(
                                            IirOp::ScalarCmp,
                                            body_ir::pack_sub(
                                                fcu_iir::ScalarCmpOp::Eq as u8,
                                                cmp_extra,
                                            ),
                                            TypeRef::from_closed(TermId::BOOL),
                                            SourceRange::DUMMY,
                                        );
                                        let if_extra = unit.extra.len() as u32;
                                        unit.extra.extend_from_slice(&[then_br.0, chain.0]);
                                        chain = unit.push_inst(
                                            IirOp::If,
                                            body_ir::pack2(cond.0, if_extra),
                                            void_tr,
                                            SourceRange::DUMMY,
                                        );
                                    }
                                    stmts.push(chain);
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        TermData::Tuple(elems) => {
            let elem_vec: Vec<TermId> = elems.into_iter().collect();
            for (i, et) in elem_vec.into_iter().enumerate().rev() {
                if term_needs_drop_shallow(fcu, pt.tid, et) {
                    let eptr_ty = fcu.pool.intern_term(pt.tid, &TermKey::Pointer(et));
                    let eptr_env = if max_runtime_hole_in_term(&fcu.pool, et, 0).is_some() {
                        ptr_env
                    } else {
                        fcu::RuntimeEnvId::EMPTY
                    };
                    let base_ptr = unit.push_inst(IirOp::Local, 0, ptr_tr, SourceRange::DUMMY);
                    let eptr = unit.push_inst(
                        IirOp::PtrAnonField,
                        body_ir::pack2(base_ptr.0, i as u32),
                        TypeRef::new(eptr_ty, eptr_env),
                        SourceRange::DUMMY,
                    );
                    stmts.push(push_drop_ptr(&mut unit, &mut extra_drops, eptr, et));
                }
            }
        }
        TermData::Record(fields) => {
            let field_vec: Vec<(semantic_pool::SymId, TermId)> = fields.into_iter().collect();
            for (i, (_, ft)) in field_vec.into_iter().enumerate().rev() {
                if term_needs_drop_shallow(fcu, pt.tid, ft) {
                    let fptr_ty = fcu.pool.intern_term(pt.tid, &TermKey::Pointer(ft));
                    let fptr_env = if max_runtime_hole_in_term(&fcu.pool, ft, 0).is_some() {
                        ptr_env
                    } else {
                        fcu::RuntimeEnvId::EMPTY
                    };
                    let base_ptr = unit.push_inst(IirOp::Local, 0, ptr_tr, SourceRange::DUMMY);
                    let fptr = unit.push_inst(
                        IirOp::PtrAnonField,
                        body_ir::pack2(base_ptr.0, i as u32),
                        TypeRef::new(fptr_ty, fptr_env),
                        SourceRange::DUMMY,
                    );
                    stmts.push(push_drop_ptr(&mut unit, &mut extra_drops, fptr, ft));
                }
            }
        }
        TermData::Closure { environment, .. } => {
            let cap_vec: Vec<TermId> = environment.into_iter().collect();
            let mut cap_drops: Vec<fcu_iir::IirId> = Vec::new();
            for (ci, ct) in cap_vec.into_iter().enumerate().rev() {
                if term_needs_drop_shallow(fcu, pt.tid, ct) {
                    let cptr_ty = fcu.pool.intern_term(pt.tid, &TermKey::Pointer(ct));
                    let cptr_env = if max_runtime_hole_in_term(&fcu.pool, ct, 0).is_some() {
                        ptr_env
                    } else {
                        fcu::RuntimeEnvId::EMPTY
                    };
                    let base_ptr = unit.push_inst(IirOp::Local, 0, ptr_tr, SourceRange::DUMMY);
                    // Slot 0 of closure struct is `fn_ptr`; captures start at slot 1.
                    let cptr = unit.push_inst(
                        IirOp::PtrAnonField,
                        body_ir::pack2(base_ptr.0, (ci + 1) as u32),
                        TypeRef::new(cptr_ty, cptr_env),
                        SourceRange::DUMMY,
                    );
                    cap_drops.push(push_drop_ptr(&mut unit, &mut extra_drops, cptr, ct));
                }
            }
            if !cap_drops.is_empty() {
                // One-shot closures null slot 0 (`fn_ptr`) upon invocation once they take
                // ownership of their captures; only drop captures if `fn_ptr != null`.
                let usize_ptr_ty = fcu
                    .pool
                    .intern_term(pt.tid, &TermKey::Pointer(TermId::USIZE));
                let base_ptr = unit.push_inst(IirOp::Local, 0, ptr_tr, SourceRange::DUMMY);
                let fn_slot_ptr = unit.push_inst(
                    IirOp::PtrAnonField,
                    body_ir::pack2(base_ptr.0, 0),
                    TypeRef::from_closed(usize_ptr_ty),
                    SourceRange::DUMMY,
                );
                let fn_word = unit.push_inst(
                    IirOp::ReadPtr,
                    fn_slot_ptr.0 as u64,
                    TypeRef::from_closed(TermId::USIZE),
                    SourceRange::DUMMY,
                );
                let zero_word = unit.push_inst(
                    IirOp::LitU64,
                    0,
                    TypeRef::from_closed(TermId::USIZE),
                    SourceRange::DUMMY,
                );
                let cmp_extra = unit.extra.len() as u32;
                unit.extra.extend_from_slice(&[fn_word.0, zero_word.0]);
                let is_live = unit.push_inst(
                    IirOp::ScalarCmp,
                    body_ir::pack_sub(fcu_iir::ScalarCmpOp::Ne as u8, cmp_extra),
                    TypeRef::from_closed(TermId::BOOL),
                    SourceRange::DUMMY,
                );
                let drop_nop = unit.push_inst(IirOp::Unit, 0, void_tr, SourceRange::DUMMY);
                let blk_extra = unit.extra.len() as u32;
                unit.extra.push(cap_drops.len() as u32);
                for s in cap_drops {
                    unit.extra.push(s.0);
                }
                let drop_blk = unit.push_inst(
                    IirOp::Block,
                    body_ir::pack2(drop_nop.0, blk_extra),
                    void_tr,
                    SourceRange::DUMMY,
                );
                let else_nop = unit.push_inst(IirOp::Unit, 0, void_tr, SourceRange::DUMMY);
                let if_extra = unit.extra.len() as u32;
                unit.extra.extend_from_slice(&[drop_blk.0, else_nop.0]);
                let if_inst = unit.push_inst(
                    IirOp::If,
                    body_ir::pack2(is_live.0, if_extra),
                    void_tr,
                    SourceRange::DUMMY,
                );
                stmts.push(if_inst);
            }
        }
        TermData::TraitObject { interface, .. } => {
            let val_tr = TypeRef::new(root.ty, ptr_env);
            let base_ptr = unit.push_inst(IirOp::Local, 0, ptr_tr, SourceRange::DUMMY);
            let val = unit.push_inst(
                IirOp::ReadPtr,
                base_ptr.0 as u64,
                val_tr,
                SourceRange::DUMMY,
            );
            let tmp_local = LocalIdx(unit.locals.len() as u32);
            unit.locals.push(IirLocalMeta {
                ty: val_tr,
                name: fcu::OptSymId::NONE,
                flags: body_ir::LocalFlags::empty(),
                scope_depth: 0,
            });
            let init_tmp = unit.push_inst(
                IirOp::Let,
                body_ir::pack2(tmp_local.0, val.0),
                void_tr,
                SourceRange::DUMMY,
            );
            let drop_dyn = unit.push_inst(
                IirOp::DropTraitObject,
                body_ir::pack2(tmp_local.0, interface.0),
                void_tr,
                SourceRange::DUMMY,
            );
            stmts.push(init_tmp);
            stmts.push(drop_dyn);
        }
        TermData::ContextualClosure { signature, context } => {
            if let TermData::TraitObject { interface, .. } = fcu.pool.view(signature) {
                let val_tr = TypeRef::new(root.ty, ptr_env);
                let base_ptr = unit.push_inst(IirOp::Local, 0, ptr_tr, SourceRange::DUMMY);
                let val = unit.push_inst(
                    IirOp::ReadPtr,
                    base_ptr.0 as u64,
                    val_tr,
                    SourceRange::DUMMY,
                );
                let tmp_local = LocalIdx(unit.locals.len() as u32);
                unit.locals.push(IirLocalMeta {
                    ty: val_tr,
                    name: fcu::OptSymId::NONE,
                    flags: body_ir::LocalFlags::empty(),
                    scope_depth: 0,
                });
                let init_tmp = unit.push_inst(
                    IirOp::Let,
                    body_ir::pack2(tmp_local.0, val.0),
                    void_tr,
                    SourceRange::DUMMY,
                );
                let drop_dyn = unit.push_inst(
                    IirOp::DropTraitObject,
                    body_ir::pack2(tmp_local.0, interface.0),
                    void_tr,
                    SourceRange::DUMMY,
                );
                stmts.push(init_tmp);
                stmts.push(drop_dyn);
            } else {
                let cap_vec: Vec<TermId> = match fcu.pool.view(context) {
                    TermData::ClosureContextValue(elems) | TermData::Tuple(elems) => {
                        elems.into_iter().collect()
                    }
                    _ => Vec::new(),
                };
                let mut cap_drops: Vec<fcu_iir::IirId> = Vec::new();
                for (ci, ct) in cap_vec.into_iter().enumerate().rev() {
                    if term_needs_drop_shallow(fcu, pt.tid, ct) {
                        let cptr_ty = fcu.pool.intern_term(pt.tid, &TermKey::Pointer(ct));
                        let cptr_env = if max_runtime_hole_in_term(&fcu.pool, ct, 0).is_some() {
                            ptr_env
                        } else {
                            fcu::RuntimeEnvId::EMPTY
                        };
                        let base_ptr = unit.push_inst(IirOp::Local, 0, ptr_tr, SourceRange::DUMMY);
                        let cptr = unit.push_inst(
                            IirOp::PtrAnonField,
                            body_ir::pack2(base_ptr.0, (ci + 1) as u32),
                            TypeRef::new(cptr_ty, cptr_env),
                            SourceRange::DUMMY,
                        );
                        cap_drops.push(push_drop_ptr(&mut unit, &mut extra_drops, cptr, ct));
                    }
                }
                if !cap_drops.is_empty() {
                    let usize_ptr_ty = fcu
                        .pool
                        .intern_term(pt.tid, &TermKey::Pointer(TermId::USIZE));
                    let base_ptr = unit.push_inst(IirOp::Local, 0, ptr_tr, SourceRange::DUMMY);
                    let fn_slot_ptr = unit.push_inst(
                        IirOp::PtrAnonField,
                        body_ir::pack2(base_ptr.0, 0),
                        TypeRef::from_closed(usize_ptr_ty),
                        SourceRange::DUMMY,
                    );
                    let fn_word = unit.push_inst(
                        IirOp::ReadPtr,
                        fn_slot_ptr.0 as u64,
                        TypeRef::from_closed(TermId::USIZE),
                        SourceRange::DUMMY,
                    );
                    let zero_word = unit.push_inst(
                        IirOp::LitU64,
                        0,
                        TypeRef::from_closed(TermId::USIZE),
                        SourceRange::DUMMY,
                    );
                    let cmp_extra = unit.extra.len() as u32;
                    unit.extra.extend_from_slice(&[fn_word.0, zero_word.0]);
                    let is_live = unit.push_inst(
                        IirOp::ScalarCmp,
                        body_ir::pack_sub(fcu_iir::ScalarCmpOp::Ne as u8, cmp_extra),
                        TypeRef::from_closed(TermId::BOOL),
                        SourceRange::DUMMY,
                    );
                    let drop_nop = unit.push_inst(IirOp::Unit, 0, void_tr, SourceRange::DUMMY);
                    let blk_extra = unit.extra.len() as u32;
                    unit.extra.push(cap_drops.len() as u32);
                    for s in cap_drops {
                        unit.extra.push(s.0);
                    }
                    let drop_blk = unit.push_inst(
                        IirOp::Block,
                        body_ir::pack2(drop_nop.0, blk_extra),
                        void_tr,
                        SourceRange::DUMMY,
                    );
                    let else_nop = unit.push_inst(IirOp::Unit, 0, void_tr, SourceRange::DUMMY);
                    let if_extra = unit.extra.len() as u32;
                    unit.extra.extend_from_slice(&[drop_blk.0, else_nop.0]);
                    let if_inst = unit.push_inst(
                        IirOp::If,
                        body_ir::pack2(is_live.0, if_extra),
                        void_tr,
                        SourceRange::DUMMY,
                    );
                    stmts.push(if_inst);
                }
            }
        }
        TermData::Optional(inner) => {
            if term_needs_drop_shallow(fcu, pt.tid, inner) {
                let inner_ptr_ty = fcu.pool.intern_term(pt.tid, &TermKey::Pointer(inner));
                let inner_env = if max_runtime_hole_in_term(&fcu.pool, inner, 0).is_some() {
                    ptr_env
                } else {
                    fcu::RuntimeEnvId::EMPTY
                };
                let (tag_val, pay_ptr) = if let Some(oc) = fcu.resolve_option_case_impl(inner) {
                    let args_slice = if oc.type_args.is_empty() {
                        fcu::ExtraSlice::EMPTY
                    } else {
                        fcu.pool.alloc_term_slice(pt.tid, &oc.type_args)
                    };
                    let tag = push_receiver_call(
                        &mut unit,
                        &mut extra_callees,
                        oc.is_some_decl,
                        args_slice,
                        TypeRef::new(inner_ptr_ty, inner_env),
                        TypeRef::from_closed(TermId::BOOL),
                    );
                    let pay = unit.push_inst(
                        IirOp::Local,
                        0,
                        TypeRef::new(inner_ptr_ty, inner_env),
                        SourceRange::DUMMY,
                    );
                    (tag, pay)
                } else if let Some(niche) = fcu.structural_pattern_enum_niche_for_tid(pt.tid, inner)
                {
                    let mut cur_ty = inner;
                    let mut cur_ptr = unit.push_inst(
                        IirOp::Local,
                        0,
                        TypeRef::new(inner_ptr_ty, inner_env),
                        SourceRange::DUMMY,
                    );
                    for (&fi, &fty) in niche.field_path.iter().zip(niche.field_types.iter()) {
                        while let TermData::Nominal { decl, args } = fcu.pool.view(cur_ty)
                            && let Some(hdr) = fcu.decls.nominals.get(decl.0)
                            && hdr.kind == DeclKind::Newtype
                        {
                            let words = fcu.pool.extra_slice(hdr.fields);
                            let Some(chunk) = words.chunks_exact(2).next() else {
                                break;
                            };
                            let arg_vec: Vec<TermId> = args.into_iter().collect();
                            let unwrapped = if arg_vec.is_empty() {
                                TermId(chunk[1])
                            } else {
                                semantic_pool::subst_term(
                                    &fcu.pool,
                                    pt.tid,
                                    TermId(chunk[1]),
                                    0,
                                    &arg_vec,
                                )
                            };
                            let uptr_ty =
                                fcu.pool.intern_term(pt.tid, &TermKey::Pointer(unwrapped));
                            let uptr_env =
                                if max_runtime_hole_in_term(&fcu.pool, unwrapped, 0).is_some() {
                                    ptr_env
                                } else {
                                    fcu::RuntimeEnvId::EMPTY
                                };
                            cur_ptr = unit.push_inst(
                                IirOp::PtrAnonField,
                                body_ir::pack2(cur_ptr.0, 0),
                                TypeRef::new(uptr_ty, uptr_env),
                                SourceRange::DUMMY,
                            );
                            cur_ty = unwrapped;
                        }
                        let fptr_ty = fcu.pool.intern_term(pt.tid, &TermKey::Pointer(fty));
                        let fptr_env = if max_runtime_hole_in_term(&fcu.pool, fty, 0).is_some() {
                            ptr_env
                        } else {
                            fcu::RuntimeEnvId::EMPTY
                        };
                        cur_ptr = unit.push_inst(
                            IirOp::PtrAnonField,
                            body_ir::pack2(cur_ptr.0, fi),
                            TypeRef::new(fptr_ty, fptr_env),
                            SourceRange::DUMMY,
                        );
                        cur_ty = fty;
                    }
                    let loaded = unit.push_inst(
                        IirOp::ReadPtr,
                        cur_ptr.0 as u64,
                        TypeRef::from_closed(niche.leaf_ty),
                        SourceRange::DUMMY,
                    );
                    let bv_ty = fcu.pool.intern_term(
                        pt.tid,
                        &TermKey::Primitive(semantic_pool::Primitive::BitVec(niche.bit_width)),
                    );
                    let word_count = niche.bit_width.div_ceil(32).clamp(1, 4) as usize;
                    let all_words = [
                        niche.sentinel as u32,
                        (niche.sentinel >> 32) as u32,
                        (niche.sentinel >> 64) as u32,
                        (niche.sentinel >> 96) as u32,
                    ];
                    let sent_term = fcu.pool.intern_term(
                        pt.tid,
                        &TermKey::ValBitVec {
                            width: niche.bit_width,
                            words: &all_words[..word_count],
                        },
                    );
                    let sent = unit.push_inst(
                        IirOp::LitConstTerm,
                        sent_term.0 as u64,
                        TypeRef::from_closed(bv_ty),
                        SourceRange::DUMMY,
                    );
                    let is_null = unit.push_inst(
                        IirOp::BitEq,
                        body_ir::pack2(loaded.0, sent.0),
                        TypeRef::from_closed(TermId::BOOL),
                        SourceRange::DUMMY,
                    );
                    let tag = unit.push_inst(
                        IirOp::Not,
                        is_null.0 as u64,
                        TypeRef::from_closed(TermId::BOOL),
                        SourceRange::DUMMY,
                    );
                    let pay = unit.push_inst(
                        IirOp::Local,
                        0,
                        TypeRef::new(inner_ptr_ty, inner_env),
                        SourceRange::DUMMY,
                    );
                    (tag, pay)
                } else {
                    let tag_ptr_ty = fcu
                        .pool
                        .intern_term(pt.tid, &TermKey::Pointer(TermId::BOOL));
                    let base_ptr = unit.push_inst(IirOp::Local, 0, ptr_tr, SourceRange::DUMMY);
                    let tag_ptr = unit.push_inst(
                        IirOp::PtrAnonField,
                        body_ir::pack2(base_ptr.0, 0),
                        TypeRef::from_closed(tag_ptr_ty),
                        SourceRange::DUMMY,
                    );
                    let tag = unit.push_inst(
                        IirOp::ReadPtr,
                        tag_ptr.0 as u64,
                        TypeRef::from_closed(TermId::BOOL),
                        SourceRange::DUMMY,
                    );
                    let bptr2 = unit.push_inst(IirOp::Local, 0, ptr_tr, SourceRange::DUMMY);
                    let inner_env = if max_runtime_hole_in_term(&fcu.pool, inner, 0).is_some() {
                        ptr_env
                    } else {
                        fcu::RuntimeEnvId::EMPTY
                    };
                    let pay = unit.push_inst(
                        IirOp::PtrAnonField,
                        body_ir::pack2(bptr2.0, 1),
                        TypeRef::new(inner_ptr_ty, inner_env),
                        SourceRange::DUMMY,
                    );
                    (tag, pay)
                };
                let drop_inner = push_drop_ptr(&mut unit, &mut extra_drops, pay_ptr, inner);
                let nop = unit.push_inst(IirOp::Unit, 0, void_tr, SourceRange::DUMMY);
                let if_extra = unit.extra.len() as u32;
                unit.extra.extend_from_slice(&[drop_inner.0, nop.0]);
                let if_inst = unit.push_inst(
                    IirOp::If,
                    body_ir::pack2(tag_val.0, if_extra),
                    void_tr,
                    SourceRange::DUMMY,
                );
                stmts.push(if_inst);
            }
        }
        TermData::ErrorResult { errors, result } => {
            let mut err_vec: Vec<TermId> = errors.into_iter().collect();
            err_vec.sort_unstable_by_key(|&e| fcu::hash::term::error_order_key(fcu, e));
            let res_drops = term_needs_drop_shallow(fcu, pt.tid, result);
            let any_err_drops = err_vec
                .iter()
                .any(|&e| term_needs_drop_shallow(fcu, pt.tid, e));
            if res_drops || any_err_drops {
                if let Ok(semantic_pool::ErrorTagRepr::LocalCompact { bits }) =
                    semantic_pool::error_row_tag_repr(&fcu.pool, &err_vec)
                {
                    let tag_term = match bits {
                        8 => TermId::U8,
                        16 => TermId::U16,
                        _ => TermId::U32,
                    };
                    let tag_ptr_ty = fcu.pool.intern_term(pt.tid, &TermKey::Pointer(tag_term));
                    let base_ptr = unit.push_inst(IirOp::Local, 0, ptr_tr, SourceRange::DUMMY);
                    let tag_ptr = unit.push_inst(
                        IirOp::PtrAnonField,
                        body_ir::pack2(base_ptr.0, 0),
                        TypeRef::from_closed(tag_ptr_ty),
                        SourceRange::DUMMY,
                    );
                    let tag_val = unit.push_inst(
                        IirOp::ReadPtr,
                        tag_ptr.0 as u64,
                        TypeRef::from_closed(tag_term),
                        SourceRange::DUMMY,
                    );
                    let mut chain = unit.push_inst(IirOp::Unit, 0, void_tr, SourceRange::DUMMY);
                    for (ei, et) in err_vec.into_iter().enumerate().rev() {
                        if !term_needs_drop_shallow(fcu, pt.tid, et) {
                            continue;
                        }
                        let eptr_ty = fcu.pool.intern_term(pt.tid, &TermKey::Pointer(et));
                        let bp = unit.push_inst(IirOp::Local, 0, ptr_tr, SourceRange::DUMMY);
                        let eptr_env = if max_runtime_hole_in_term(&fcu.pool, et, 0).is_some() {
                            ptr_env
                        } else {
                            fcu::RuntimeEnvId::EMPTY
                        };
                        let pay_ptr = unit.push_inst(
                            IirOp::PtrAnonField,
                            body_ir::pack2(bp.0, 1),
                            TypeRef::new(eptr_ty, eptr_env),
                            SourceRange::DUMMY,
                        );
                        let then_br = push_drop_ptr(&mut unit, &mut extra_drops, pay_ptr, et);
                        let lit_tag = unit.push_inst(
                            IirOp::LitU64,
                            (ei + 1) as u64,
                            TypeRef::from_closed(tag_term),
                            SourceRange::DUMMY,
                        );
                        let cmp_extra = unit.extra.len() as u32;
                        unit.extra.extend_from_slice(&[tag_val.0, lit_tag.0]);
                        let cond = unit.push_inst(
                            IirOp::ScalarCmp,
                            body_ir::pack_sub(fcu_iir::ScalarCmpOp::Eq as u8, cmp_extra),
                            TypeRef::from_closed(TermId::BOOL),
                            SourceRange::DUMMY,
                        );
                        let if_extra = unit.extra.len() as u32;
                        unit.extra.extend_from_slice(&[then_br.0, chain.0]);
                        chain = unit.push_inst(
                            IirOp::If,
                            body_ir::pack2(cond.0, if_extra),
                            void_tr,
                            SourceRange::DUMMY,
                        );
                    }
                    if res_drops {
                        let rptr_ty = fcu.pool.intern_term(pt.tid, &TermKey::Pointer(result));
                        let bp = unit.push_inst(IirOp::Local, 0, ptr_tr, SourceRange::DUMMY);
                        let pay_ptr = unit.push_inst(
                            IirOp::PtrAnonField,
                            body_ir::pack2(bp.0, 1),
                            TypeRef::from_closed(rptr_ty),
                            SourceRange::DUMMY,
                        );
                        let then_br = push_drop_ptr(&mut unit, &mut extra_drops, pay_ptr, result);
                        let lit_zero = unit.push_inst(
                            IirOp::LitU64,
                            0,
                            TypeRef::from_closed(tag_term),
                            SourceRange::DUMMY,
                        );
                        let cmp_extra = unit.extra.len() as u32;
                        unit.extra.extend_from_slice(&[tag_val.0, lit_zero.0]);
                        let cond = unit.push_inst(
                            IirOp::ScalarCmp,
                            body_ir::pack_sub(fcu_iir::ScalarCmpOp::Eq as u8, cmp_extra),
                            TypeRef::from_closed(TermId::BOOL),
                            SourceRange::DUMMY,
                        );
                        let if_extra = unit.extra.len() as u32;
                        unit.extra.extend_from_slice(&[then_br.0, chain.0]);
                        chain = unit.push_inst(
                            IirOp::If,
                            body_ir::pack2(cond.0, if_extra),
                            void_tr,
                            SourceRange::DUMMY,
                        );
                    }
                    stmts.push(chain);
                }
            }
        }
        TermData::NormalForm { head, args, .. } => {
            let head_name = fcu
                .decls
                .meta(head)
                .map(|m| fcu.pool.sym_str(m.name))
                .unwrap_or("");
            let arg_vec: Vec<TermId> = args.into_iter().collect();
            match head_name {
                "Tuple" => {
                    let mut elems: Vec<TermId> = Vec::new();
                    for a in arg_vec {
                        collect_tuple_nf_elems_driver(fcu, a, &mut elems, 0);
                    }
                    for (i, et) in elems.into_iter().enumerate().rev() {
                        if term_needs_drop_shallow(fcu, pt.tid, et) {
                            let eptr_ty = fcu.pool.intern_term(pt.tid, &TermKey::Pointer(et));
                            let eptr_env = if max_runtime_hole_in_term(&fcu.pool, et, 0).is_some() {
                                ptr_env
                            } else {
                                fcu::RuntimeEnvId::EMPTY
                            };
                            let base_ptr =
                                unit.push_inst(IirOp::Local, 0, ptr_tr, SourceRange::DUMMY);
                            let eptr = unit.push_inst(
                                IirOp::PtrAnonField,
                                body_ir::pack2(base_ptr.0, i as u32),
                                TypeRef::new(eptr_ty, eptr_env),
                                SourceRange::DUMMY,
                            );
                            stmts.push(push_drop_ptr(&mut unit, &mut extra_drops, eptr, et));
                        }
                    }
                }
                "Array" => {
                    let elem_ty = arg_vec.first().copied().unwrap_or(TermId::VOID);
                    let len = arg_vec
                        .get(1)
                        .and_then(|&t| match fcu.pool.view(t) {
                            TermData::ValInt(bi) => bi.to_u64(),
                            _ => None,
                        })
                        .unwrap_or(0);
                    if len > 0 && term_needs_drop_shallow(fcu, pt.tid, elem_ty) {
                        // Reverse index loop: `var idx: usize = len; loop { if idx == 0 { break; } idx = idx - 1; drop(&arr[idx]); }`
                        let usize_tr = TypeRef::from_closed(TermId::USIZE);
                        let idx_local = LocalIdx(unit.locals.len() as u32);
                        unit.locals.push(IirLocalMeta {
                            ty: usize_tr,
                            name: fcu::OptSymId::NONE,
                            flags: body_ir::LocalFlags::MUTABLE,
                            scope_depth: 0,
                        });
                        let loop_label = LocalIdx(unit.locals.len() as u32);
                        unit.locals.push(IirLocalMeta {
                            ty: void_tr,
                            name: fcu::OptSymId::NONE,
                            flags: body_ir::LocalFlags::empty(),
                            scope_depth: 0,
                        });
                        let lit_len =
                            unit.push_inst(IirOp::LitU64, len, usize_tr, SourceRange::DUMMY);
                        let init_idx = unit.push_inst(
                            IirOp::Let,
                            body_ir::pack2(idx_local.0, lit_len.0),
                            void_tr,
                            SourceRange::DUMMY,
                        );
                        stmts.push(init_idx);

                        let cur_idx = unit.push_inst(
                            IirOp::Local,
                            idx_local.0 as u64,
                            usize_tr,
                            SourceRange::DUMMY,
                        );
                        let lit_zero =
                            unit.push_inst(IirOp::LitU64, 0, usize_tr, SourceRange::DUMMY);
                        let cmp_extra = unit.extra.len() as u32;
                        unit.extra.extend_from_slice(&[cur_idx.0, lit_zero.0]);
                        let is_zero = unit.push_inst(
                            IirOp::ScalarCmp,
                            body_ir::pack_sub(fcu_iir::ScalarCmpOp::Eq as u8, cmp_extra),
                            TypeRef::from_closed(TermId::BOOL),
                            SourceRange::DUMMY,
                        );
                        let brk = unit.push_inst(
                            IirOp::Break,
                            loop_label.0 as u64,
                            TypeRef::from_closed(TermId::NEVER),
                            SourceRange::DUMMY,
                        );
                        let nop = unit.push_inst(IirOp::Unit, 0, void_tr, SourceRange::DUMMY);
                        let if_extra = unit.extra.len() as u32;
                        unit.extra.extend_from_slice(&[brk.0, nop.0]);
                        let check_done = unit.push_inst(
                            IirOp::If,
                            body_ir::pack2(is_zero.0, if_extra),
                            void_tr,
                            SourceRange::DUMMY,
                        );

                        let cur_idx2 = unit.push_inst(
                            IirOp::Local,
                            idx_local.0 as u64,
                            usize_tr,
                            SourceRange::DUMMY,
                        );
                        let lit_one =
                            unit.push_inst(IirOp::LitU64, 1, usize_tr, SourceRange::DUMMY);
                        let sub_extra = unit.extra.len() as u32;
                        unit.extra.extend_from_slice(&[cur_idx2.0, lit_one.0]);
                        let dec_val = unit.push_inst(
                            IirOp::IntBinary,
                            body_ir::pack_sub(body_ir::IntegerOp::Subtract as u8, sub_extra),
                            usize_tr,
                            SourceRange::DUMMY,
                        );
                        let store_idx = unit.push_inst(
                            IirOp::AssignLocal,
                            body_ir::pack2(idx_local.0, dec_val.0),
                            void_tr,
                            SourceRange::DUMMY,
                        );
                        let cur_idx3 = unit.push_inst(
                            IirOp::Local,
                            idx_local.0 as u64,
                            usize_tr,
                            SourceRange::DUMMY,
                        );
                        let base_ptr = unit.push_inst(IirOp::Local, 0, ptr_tr, SourceRange::DUMMY);
                        let elem_ptr_ty = fcu.pool.intern_term(pt.tid, &TermKey::Pointer(elem_ty));
                        let elem_ptr = unit.push_inst(
                            IirOp::PtrElem,
                            body_ir::pack2(base_ptr.0, cur_idx3.0),
                            TypeRef::from_closed(elem_ptr_ty),
                            SourceRange::DUMMY,
                        );
                        let drop_elem =
                            push_drop_ptr(&mut unit, &mut extra_drops, elem_ptr, elem_ty);

                        let loop_unit = unit.push_inst(IirOp::Unit, 0, void_tr, SourceRange::DUMMY);
                        let lb_extra = unit.extra.len() as u32;
                        unit.extra.push(3);
                        unit.extra
                            .extend_from_slice(&[check_done.0, store_idx.0, drop_elem.0]);
                        let loop_body = unit.push_inst(
                            IirOp::Block,
                            body_ir::pack2(loop_unit.0, lb_extra),
                            void_tr,
                            SourceRange::DUMMY,
                        );
                        let loop_inst = unit.push_inst(
                            IirOp::Loop,
                            body_ir::pack2(loop_label.0, loop_body.0),
                            void_tr,
                            SourceRange::DUMMY,
                        );
                        stmts.push(loop_inst);
                    }
                }
                _ => {}
            }
        }
        TermData::Primitive(semantic_pool::Primitive::Continuation) if stmts.is_empty() => {
            // Fallback unconsumed `Continuation` drop glue when `impl Drop for Continuation`
            // from sysroot is absent (e.g. minimal no-sysroot unit tests): atomically load and
            // zero `*self`, then invoke `flurry_cont_abort` via `cont_drop_abort` while keeping
            // the standard `void(ptr)` drop-glue ABI (`issues/0043`, Defect B).
            let base_ptr = unit.push_inst(IirOp::Local, 0, ptr_tr, SourceRange::DUMMY);
            let op_sym = fcu.pool.intern_sym(pt.tid, "cont_drop_abort");
            let intr_extra = unit.extra.len() as u32;
            unit.extra
                .extend_from_slice(&[0x4249_4C54, op_sym.0, TermId::VOID.0, 1, base_ptr.0]);
            let abort_inst = unit.push_inst(
                IirOp::Intrinsic,
                body_ir::pack_flags24(0, 0, intr_extra),
                void_tr,
                SourceRange::DUMMY,
            );
            stmts.push(abort_inst);
        }
        _ => {}
    }

    let unit_val = unit.push_inst(IirOp::Unit, 0, void_tr, SourceRange::DUMMY);
    let blk_extra = unit.extra.len() as u32;
    unit.extra.push(stmts.len() as u32);
    for s in stmts {
        unit.extra.push(s.0);
    }
    let root_id = unit.push_inst(
        IirOp::Block,
        body_ir::pack2(unit_val.0, blk_extra),
        void_tr,
        SourceRange::DUMMY,
    );
    unit.root = root_id;
    unit.recompute_hashes(fcu);
    Ok((unit, extra_callees, extra_drops))
}

fn term_needs_drop_shallow(fcu: &Fcu, tid: semantic_pool::ThreadId, ty: TermId) -> bool {
    term_needs_drop_rec(fcu, tid, ty, 0)
}

/// Issue 0157: Full recursive `subst_term`-backed `needs_drop` classification for drop-glue
/// synthesis so compound generic fields (`?T`, `Tuple<T, U>`, `Record`, `Vec<T, ...>`, `Box<T, ...>`,
/// `Array<T, N>`, `Enum<?T>`) accurately propagate `Drop` through arbitrary nesting.
fn term_needs_drop_rec(fcu: &Fcu, tid: semantic_pool::ThreadId, ty: TermId, depth: usize) -> bool {
    if depth > 24 || ty == TermId::VOID || ty == TermId::NEVER || ty == TermId::ANY_TYPE {
        return false;
    }
    match fcu.pool.view(ty) {
        TermData::Primitive(semantic_pool::Primitive::Continuation)
        | TermData::TraitObject { .. } => true,
        TermData::Nominal { decl, args } => {
            if let Some(drop_tr) = fcu.protocols.drop_trait {
                if fcu.type_satisfies_trait_impl(drop_tr, ty) {
                    return true;
                }
            }
            if let Some(hdr) = fcu.decls.nominals.get(decl.0) {
                let arg_vec: Vec<TermId> = args.into_iter().collect();
                let resolve = |raw_ft: TermId| -> TermId {
                    if arg_vec.is_empty() {
                        raw_ft
                    } else {
                        semantic_pool::subst_term(&fcu.pool, tid, raw_ft, 0, &arg_vec)
                    }
                };
                match hdr.kind {
                    DeclKind::Struct | DeclKind::SyntheticStruct | DeclKind::Newtype => {
                        let words = fcu.pool.extra_slice(hdr.fields);
                        for chunk in words.chunks_exact(2) {
                            let ft = resolve(TermId(chunk[1]));
                            if ft != ty && term_needs_drop_rec(fcu, tid, ft, depth + 1) {
                                return true;
                            }
                        }
                    }
                    DeclKind::Enum | DeclKind::SyntheticEnum => {
                        let words = fcu.pool.extra_slice(hdr.variants);
                        if !words.is_empty() {
                            let vcount = words[0] as usize;
                            let mut cursor = 1usize;
                            for _ in 0..vcount {
                                if cursor + 3 > words.len() {
                                    break;
                                }
                                let fcount = words[cursor + 2] as usize;
                                cursor += 3;
                                for _ in 0..fcount {
                                    if cursor + 2 > words.len() {
                                        break;
                                    }
                                    let ft = resolve(TermId(words[cursor + 1]));
                                    cursor += 2;
                                    if ft != ty && term_needs_drop_rec(fcu, tid, ft, depth + 1) {
                                        return true;
                                    }
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
            false
        }
        TermData::Tuple(elems) => elems
            .into_iter()
            .any(|e| term_needs_drop_rec(fcu, tid, e, depth + 1)),
        TermData::Record(fields) => fields
            .into_iter()
            .any(|(_, ft)| term_needs_drop_rec(fcu, tid, ft, depth + 1)),
        TermData::Optional(inner) => term_needs_drop_rec(fcu, tid, inner, depth + 1),
        TermData::ErrorResult { errors, result } => {
            term_needs_drop_rec(fcu, tid, result, depth + 1)
                || errors
                    .into_iter()
                    .any(|e| term_needs_drop_rec(fcu, tid, e, depth + 1))
        }
        TermData::Closure { environment, .. } => environment
            .into_iter()
            .any(|e| term_needs_drop_rec(fcu, tid, e, depth + 1)),
        TermData::ContextualClosure { signature, context } => {
            matches!(fcu.pool.view(signature), TermData::TraitObject { .. })
                || match fcu.pool.view(context) {
                    TermData::ClosureContextValue(elems) | TermData::Tuple(elems) => elems
                        .into_iter()
                        .any(|e| term_needs_drop_rec(fcu, tid, e, depth + 1)),
                    _ => false,
                }
        }
        TermData::NormalForm { head, args, .. } => {
            let head_name = fcu
                .decls
                .meta(head)
                .map(|m| fcu.pool.sym_str(m.name))
                .unwrap_or("");
            let arg_vec: Vec<TermId> = args.into_iter().collect();
            match head_name {
                "ManuallyDropStorage" | "MaybeUninitStorage" | "SimdStorage" => false,
                "Array" => {
                    let len = arg_vec
                        .get(1)
                        .and_then(|&t| match fcu.pool.view(t) {
                            TermData::ValInt(bi) => bi.to_u64(),
                            _ => None,
                        })
                        .unwrap_or(0);
                    len > 0
                        && arg_vec
                            .first()
                            .is_some_and(|&elem| term_needs_drop_rec(fcu, tid, elem, depth + 1))
                }
                "Tuple" => {
                    let mut elems: Vec<TermId> = Vec::new();
                    for a in arg_vec {
                        collect_tuple_nf_elems_driver(fcu, a, &mut elems, 0);
                    }
                    elems
                        .into_iter()
                        .any(|e| term_needs_drop_rec(fcu, tid, e, depth + 1))
                }
                _ => false,
            }
        }
        _ => false,
    }
}

fn collect_tuple_nf_elems_driver(fcu: &Fcu, term: TermId, out: &mut Vec<TermId>, depth: usize) {
    if depth > 16 {
        out.push(term);
        return;
    }
    match fcu.pool.view(term) {
        TermData::ValTuple(es) | TermData::Tuple(es) => out.extend(es),
        TermData::ValListConcat { parts, .. } => {
            for p in parts {
                collect_tuple_nf_elems_driver(fcu, p, out, depth + 1);
            }
        }
        TermData::ValNominal { fields, .. } => {
            for f in fields {
                collect_tuple_nf_elems_driver(fcu, f, out, depth + 1);
            }
        }
        _ => out.push(term),
    }
}

fn synthesize_c_main_wrapper(
    fcu: &Fcu,
    flurry_main: MonoKey,
    flurry_main_ret: TypeRef,
    owner_pkg: PackageId,
    owner_module: ModuleId,
    synth_decl: DeclId,
) -> IirUnit {
    let i32_tr = TypeRef::from_closed(TermId::I32);
    let key = MonoKey::monomorphic(synth_decl);
    let empty_shape = RuntimeEnvShape::default();
    let pkey =
        compute_physical_codegen_key(fcu, ThreadId(0), key, &empty_shape, TermId::EMPTY_ROW, 0);

    let mut unit = IirUnit {
        key,
        physical_key: pkey,
        owner_pkg,
        owner_module,
        link_digest: [0; 32],
        symbol: if fcu.target_os == "wasi" {
            "__main_void".to_string()
        } else {
            "main".to_string()
        },
        content_hash: [0u8; 32],
        abi_signature_hash: [0u8; 16],
        params: Vec::new(),
        env_params: Vec::new(),
        return_ty: i32_tr,
        error_row: TermId::EMPTY_ROW,
        effect_row: TermId::EMPTY_ROW,
        env_delivery_plan: fcu_iir::RuntimeEnvDeliveryPlan::default(),
        behavior: {
            let mut b = BehaviorAttributes::from_summary(&FnVerificationSummary::zeroed());
            b.safety_level = fcu::SafetyLevel::Verified;
            b.memory_effect = fcu::MemoryEffect::Unknown;
            b
        },
        separated_params: Vec::new(),
        callsite_behaviors: Vec::new(),
        link_attrs: FunctionLinkAttrs {
            abi: CallConv::C,
            no_mangle: true,
            ..FunctionLinkAttrs::default()
        },
        cleanup_sites: Vec::new(),
        ops: Vec::new(),
        data: Vec::new(),
        tys: Vec::new(),
        extra: Vec::new(),
        spans: Vec::new(),
        locals: Vec::new(),
        patterns: body_ir::PatternStore::default(),
        pat_exprs: Vec::new(),
        match_plans: Vec::new(),
        root: fcu_iir::IirId::NONE,
        callees: vec![flurry_main],
        callee_effect_rows: Vec::new(),
        callee_takes_exec_ctx: Vec::new(),
        drop_glues: Vec::new(),
        vtables: Vec::new(),
        nominals: Vec::new(),
        statics: Vec::new(),
    };

    let extra_idx = unit.extra.len() as u32;
    unit.extra.push(0); // alen = 0
    unit.extra.push(0); // elen = 0
    unit.extra.push(u32::MAX);
    let call_id = unit.push_inst(
        IirOp::CallDirect,
        body_ir::pack2(0, extra_idx),
        flurry_main_ret,
        SourceRange::DUMMY,
    );

    let root = if flurry_main_ret.core == TermId::I32 {
        call_id
    } else if matches!(
        fcu.pool.view(flurry_main_ret.core),
        TermData::ErrorResult { errors, .. } if !errors.is_empty()
    ) {
        // Extract error tag (field 0: i32) — 0 means success, non-zero means error exit code 1.
        let tag = unit.push_inst(
            IirOp::AnonField,
            body_ir::pack2(call_id.0, 0),
            i32_tr,
            SourceRange::DUMMY,
        );
        let zero = unit.push_inst(IirOp::LitI64, 0, i32_tr, SourceRange::DUMMY);
        let one = unit.push_inst(IirOp::LitI64, 1, i32_tr, SourceRange::DUMMY);
        let cmp_extra = unit.extra.len() as u32;
        unit.extra.push(tag.0);
        unit.extra.push(zero.0);
        let is_ok = unit.push_inst(
            IirOp::ScalarCmp,
            body_ir::pack_sub(ScalarCmpOp::Eq as u8, cmp_extra),
            TypeRef::from_closed(TermId::BOOL),
            SourceRange::DUMMY,
        );
        let if_extra = unit.extra.len() as u32;
        unit.extra.push(zero.0);
        unit.extra.push(one.0);
        unit.push_inst(
            IirOp::If,
            body_ir::pack2(is_ok.0, if_extra),
            i32_tr,
            SourceRange::DUMMY,
        )
    } else {
        let zero = unit.push_inst(IirOp::LitI64, 0, i32_tr, SourceRange::DUMMY);
        let blk_extra = unit.extra.len() as u32;
        unit.extra.push(1);
        unit.extra.push(call_id.0);
        unit.push_inst(
            IirOp::Block,
            body_ir::pack2(zero.0, blk_extra),
            i32_tr,
            SourceRange::DUMMY,
        )
    };
    unit.root = root;
    unit.recompute_hashes(fcu);
    unit
}

fn synthesize_test_dispatcher_main(
    fcu: &Fcu,
    tests: &[(String, MonoKey, TypeRef)],
    owner_pkg: PackageId,
    owner_module: ModuleId,
    synth_decl: DeclId,
) -> IirUnit {
    let i32_tr = TypeRef::from_closed(TermId::I32);
    let ptr_tr = TypeRef::from_closed(TermId::TY_PTR_U8);
    let bool_tr = TypeRef::from_closed(TermId::BOOL);
    let void_tr = TypeRef::from_closed(TermId::VOID);
    let key = MonoKey::monomorphic(synth_decl);
    let empty_shape = RuntimeEnvShape::default();
    let pkey =
        compute_physical_codegen_key(fcu, ThreadId(0), key, &empty_shape, TermId::EMPTY_ROW, 0);

    let callees: Vec<MonoKey> = tests.iter().map(|(_, k, _)| *k).collect();

    let mut unit = IirUnit {
        key,
        physical_key: pkey,
        owner_pkg,
        owner_module,
        link_digest: [0; 32],
        symbol: if fcu.target_os == "wasi" {
            "__main_void".to_string()
        } else {
            "main".to_string()
        },
        content_hash: [0u8; 32],
        abi_signature_hash: [0u8; 16],
        params: vec![
            IirParam {
                local: LocalIdx(0),
                name: fcu::OptSymId::NONE,
                ty: i32_tr,
                ptr_attrs: fcu_iir::PointerParamAttrs::default(),
                disposition: fcu_iir::AffineParamDisposition::Copy,
            },
            IirParam {
                local: LocalIdx(1),
                name: fcu::OptSymId::NONE,
                ty: ptr_tr,
                ptr_attrs: fcu_iir::PointerParamAttrs::default(),
                disposition: fcu_iir::AffineParamDisposition::Copy,
            },
        ],
        env_params: Vec::new(),
        return_ty: i32_tr,
        error_row: TermId::EMPTY_ROW,
        effect_row: TermId::EMPTY_ROW,
        env_delivery_plan: fcu_iir::RuntimeEnvDeliveryPlan::default(),
        behavior: {
            let mut b = BehaviorAttributes::from_summary(&FnVerificationSummary::zeroed());
            b.safety_level = fcu::SafetyLevel::Verified;
            b.memory_effect = fcu::MemoryEffect::Unknown;
            b
        },
        separated_params: Vec::new(),
        callsite_behaviors: Vec::new(),
        link_attrs: FunctionLinkAttrs {
            abi: CallConv::C,
            no_mangle: true,
            is_test: true,
            ..FunctionLinkAttrs::default()
        },
        cleanup_sites: Vec::new(),
        ops: Vec::new(),
        data: Vec::new(),
        tys: Vec::new(),
        extra: Vec::new(),
        spans: Vec::new(),
        locals: vec![
            IirLocalMeta {
                ty: i32_tr,
                name: fcu::OptSymId::NONE,
                flags: body_ir::LocalFlags::PARAM,
                scope_depth: 0,
            },
            IirLocalMeta {
                ty: ptr_tr,
                name: fcu::OptSymId::NONE,
                flags: body_ir::LocalFlags::PARAM,
                scope_depth: 0,
            },
        ],
        patterns: body_ir::PatternStore::default(),
        pat_exprs: Vec::new(),
        match_plans: Vec::new(),
        root: fcu_iir::IirId::NONE,
        callees,
        callee_effect_rows: Vec::new(),
        callee_takes_exec_ctx: Vec::new(),
        drop_glues: Vec::new(),
        vtables: Vec::new(),
        nominals: Vec::new(),
        statics: Vec::new(),
    };

    let mut stmts = Vec::new();
    for (idx, (_, _, ret_ty)) in tests.iter().enumerate() {
        let argc_val = unit.push_inst(IirOp::Local, 0, i32_tr, SourceRange::DUMMY);
        let expected_argc =
            unit.push_inst(IirOp::LitI64, (idx + 2) as u64, i32_tr, SourceRange::DUMMY);
        let cmp_extra = unit.extra.len() as u32;
        unit.extra.push(argc_val.0);
        unit.extra.push(expected_argc.0);
        let cond = unit.push_inst(
            IirOp::ScalarCmp,
            body_ir::pack_sub(ScalarCmpOp::Eq as u8, cmp_extra),
            bool_tr,
            SourceRange::DUMMY,
        );

        let call_extra = unit.extra.len() as u32;
        unit.extra.push(0);
        unit.extra.push(0);
        unit.extra.push(u32::MAX);
        let call_id = unit.push_inst(
            IirOp::CallDirect,
            body_ir::pack2(idx as u32, call_extra),
            *ret_ty,
            SourceRange::DUMMY,
        );

        let exit_val = if matches!(
            fcu.pool.view(ret_ty.core),
            TermData::ErrorResult { errors, .. } if !errors.is_empty()
        ) {
            let tag = unit.push_inst(
                IirOp::AnonField,
                body_ir::pack2(call_id.0, 0),
                i32_tr,
                SourceRange::DUMMY,
            );
            let zero = unit.push_inst(IirOp::LitI64, 0, i32_tr, SourceRange::DUMMY);
            let one = unit.push_inst(IirOp::LitI64, 1, i32_tr, SourceRange::DUMMY);
            let ce = unit.extra.len() as u32;
            unit.extra.push(tag.0);
            unit.extra.push(zero.0);
            let ok = unit.push_inst(
                IirOp::ScalarCmp,
                body_ir::pack_sub(ScalarCmpOp::Eq as u8, ce),
                bool_tr,
                SourceRange::DUMMY,
            );
            let ie = unit.extra.len() as u32;
            unit.extra.push(zero.0);
            unit.extra.push(one.0);
            unit.push_inst(
                IirOp::If,
                body_ir::pack2(ok.0, ie),
                i32_tr,
                SourceRange::DUMMY,
            )
        } else {
            let zero = unit.push_inst(IirOp::LitI64, 0, i32_tr, SourceRange::DUMMY);
            let be = unit.extra.len() as u32;
            unit.extra.push(1);
            unit.extra.push(call_id.0);
            unit.push_inst(
                IirOp::Block,
                body_ir::pack2(zero.0, be),
                i32_tr,
                SourceRange::DUMMY,
            )
        };

        let ret_inst = unit.push_inst(
            IirOp::Return,
            exit_val.0 as u64,
            void_tr,
            SourceRange::DUMMY,
        );
        let noop = unit.push_inst(IirOp::Unit, 0, void_tr, SourceRange::DUMMY);
        let if_extra = unit.extra.len() as u32;
        unit.extra.push(ret_inst.0);
        unit.extra.push(noop.0);
        let branch = unit.push_inst(
            IirOp::If,
            body_ir::pack2(cond.0, if_extra),
            void_tr,
            SourceRange::DUMMY,
        );
        stmts.push(branch);
    }

    // Default fallback if argc is out of range: return 2.
    let bad_code = unit.push_inst(IirOp::LitI64, 2, i32_tr, SourceRange::DUMMY);
    let blk_extra = unit.extra.len() as u32;
    unit.extra.push(stmts.len() as u32);
    for s in stmts {
        unit.extra.push(s.0);
    }
    let root = unit.push_inst(
        IirOp::Block,
        body_ir::pack2(bad_code.0, blk_extra),
        i32_tr,
        SourceRange::DUMMY,
    );
    unit.root = root;
    unit.recompute_hashes(fcu);
    unit
}

// ── Internal Graph Discovery, Hashing, and Cache Helpers ────────────────────

struct FcuPackageGraph {
    versions: BTreeMap<String, String>,
    packages: Vec<SourcePackage>,
    dependencies: Vec<resolve::DependencyEdge>,
    builtin_res_id: Option<u32>,
    preludes: Vec<u32>,
    sysroot_count: usize,
    sysroot_primary: Option<usize>,
    package_features: BTreeMap<u32, Vec<(Option<String>, fcu::BuildFeatureValue)>>,
    package_build_modes: BTreeMap<u32, String>,
    config_evaluations: usize,
    config_cache_hits: usize,
    config_early_cutoffs: usize,
}

fn discover_fcu_package_graph(
    entry: &Path,
    sysroot: &Path,
    cache_dir: &Path,
    jobs: usize,
    target: &FcuTargetSpec,
    build_ctx: &FlimgBuildContext,
    include_dev_dependencies: bool,
) -> Result<FcuPackageGraph, String> {
    let mut packages: Vec<SourcePackage> = Vec::new();
    let mut name_to_new_id: BTreeMap<String, u32> = BTreeMap::new();
    let mut preludes: Vec<u32> = Vec::new();

    // Check if `entry` is a direct check of a sysroot package entry first.
    let canon_entry = if entry.is_file() {
        fs::canonicalize(entry).ok()
    } else {
        None
    };
    let mut sysroot_primary = None;
    for name in CANONICAL_SYSROOT_ORDER {
        let dir = sysroot.join(name);
        if !dir.exists() && dir.symlink_metadata().is_err() && name != "builtin" {
            continue;
        }
        let lib_entry = dir.join("lib.fl");
        if !lib_entry.is_file() {
            return Err(format!(
                "sysroot package '{name}' requires '{}'",
                lib_entry.display()
            ));
        }
        if canon_entry.as_ref().is_some_and(|path| {
            lib_entry == *path || fs::canonicalize(&lib_entry).as_ref().ok() == Some(path)
        }) {
            sysroot_primary = Some(packages.len());
        }
        let res_id = packages.len() as u32;
        let identity = fcu_elab::ingest::stable_pkg_semantic_id(name);
        packages.push(SourcePackage {
            resolution_id: res_id,
            identity,
            name: name.to_string(),
            entry: lib_entry,
        });
        name_to_new_id.insert(name.to_string(), res_id);
        if name != "std" {
            preludes.push(res_id);
        }
    }
    let sysroot_count = packages.len();
    let builtin_res_id = name_to_new_id.get("builtin").copied();

    let mut raw_user_edges: Vec<(u32, String, u32)> = Vec::new();
    let mut versions = BTreeMap::new();
    let mut package_features: BTreeMap<u32, Vec<(Option<String>, fcu::BuildFeatureValue)>> =
        BTreeMap::new();
    let mut package_build_modes: BTreeMap<u32, String> = BTreeMap::new();
    let mut config_evaluations = 0usize;
    let mut config_cache_hits = 0usize;
    let mut config_early_cutoffs = 0usize;

    // 2. Evaluate real Flurry configuration graph (`package.fl` / `umbrella.fl`) when present!
    let evaluated_graph = if sysroot_primary.is_none() {
        let cfg_opts = crate::pkg::config_eval::ConfigEvalOptions {
            sysroot: sysroot.to_path_buf(),
            cache_dir: cache_dir.to_path_buf(),
            jobs,
            requested_target: target.clone(),
            requested_mode: build_ctx.build_mode.clone(),
            include_dev_dependencies,
            target_selection: pkg_manifest::manifest::TargetSelection::Default,
        };
        crate::pkg::config_eval::evaluate_project_config_for_input(entry, &cfg_opts)?
    } else {
        None
    };

    if let Some(eg) = evaluated_graph {
        config_evaluations = eg.config_evaluations;
        config_cache_hits = eg.config_cache_hits;
        config_early_cutoffs = eg.config_early_cutoffs;

        let explicit_entry_file = entry.is_file()
            && entry.extension().and_then(|e| e.to_str()) == Some("fl")
            && entry
                .file_name()
                .and_then(|n| n.to_str())
                .is_none_or(|n| n != "package.fl" && n != "umbrella.fl");
        let explicit_entry_path = if explicit_entry_file {
            Some(fs::canonicalize(entry).unwrap_or_else(|_| entry.to_path_buf()))
        } else {
            None
        };

        let mut old_to_new: BTreeMap<u32, u32> = BTreeMap::new();
        for node in &eg.nodes {
            if let Some(ref version) = node.config.version {
                versions.insert(node.config.name.clone(), version.clone());
            }
            if let Some(&existing_sys) = name_to_new_id.get(&node.config.name) {
                old_to_new.insert(node.resolution_id, existing_sys);
                continue;
            }
            let new_id = packages.len() as u32;
            let entry_path = if node.resolution_id == eg.primary_resolution_id
                && let Some(ref explicit_path) = explicit_entry_path
            {
                explicit_path.clone()
            } else {
                node.entry_path.clone()
            };
            packages.push(SourcePackage {
                resolution_id: new_id,
                identity: node.pkg_semantic_id,
                name: node.config.name.clone(),
                entry: entry_path,
            });
            name_to_new_id.insert(node.config.name.clone(), new_id);
            old_to_new.insert(node.resolution_id, new_id);
            if !node.accepted_features.is_empty() {
                package_features.insert(new_id, node.accepted_features.clone());
            }
            if let Some(ref bm) = node.config.build_mode {
                package_build_modes.insert(new_id, bm.clone());
            }
        }
        for node in &eg.nodes {
            let Some(&new_req) = old_to_new.get(&node.resolution_id) else {
                continue;
            };
            for (alias, dep_target) in &node.direct_deps {
                match dep_target {
                    crate::pkg::config_eval::ResolvedDepTarget::LocalNode(prov_old) => {
                        if let Some(&new_prov) = old_to_new.get(prov_old)
                            && new_req != new_prov
                        {
                            raw_user_edges.push((new_req, alias.clone(), new_prov));
                        }
                    }
                    crate::pkg::config_eval::ResolvedDepTarget::Sysroot(sys_name) => {
                        if let Some(&new_prov) = name_to_new_id.get(sys_name)
                            && new_req != new_prov
                        {
                            raw_user_edges.push((new_req, alias.clone(), new_prov));
                        }
                    }
                }
            }
        }
    } else if sysroot_primary.is_none() {
        // Bare source file.
        if !entry.is_file() {
            return Err(format!("entry path '{}' does not exist", entry.display()));
        }
        let new_id = packages.len() as u32;
        let name = entry
            .file_stem()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty() && !name_to_new_id.contains_key(*s))
            .unwrap_or("input")
            .to_string();
        let identity = fcu_elab::ingest::stable_pkg_semantic_id(&name);
        packages.push(SourcePackage {
            resolution_id: new_id,
            identity,
            name,
            entry: entry.to_path_buf(),
        });
    }

    // 3. Build deduplicated `resolve::DependencyEdge` list.
    let mut dependencies: Vec<resolve::DependencyEdge> = Vec::new();
    let mut seen_edges: BTreeSet<(u32, String)> = BTreeSet::new();

    for (req, alias, prov) in raw_user_edges {
        if seen_edges.insert((req, alias.clone())) {
            dependencies.push(resolve::DependencyEdge {
                requester: req,
                alias,
                provider: prov,
            });
        }
    }
    for requester in &packages {
        for provider in &packages[..sysroot_count] {
            if requester.resolution_id != provider.resolution_id
                && sysroot_package_may_depend_on(&requester.name, &provider.name)
                && seen_edges.insert((requester.resolution_id, provider.name.clone()))
            {
                dependencies.push(resolve::DependencyEdge {
                    requester: requester.resolution_id,
                    alias: provider.name.clone(),
                    provider: provider.resolution_id,
                });
            }
        }
    }

    Ok(FcuPackageGraph {
        versions,
        packages,
        dependencies,
        builtin_res_id,
        preludes,
        sysroot_count,
        sysroot_primary,
        package_features,
        package_build_modes,
        config_evaluations,
        config_cache_hits,
        config_early_cutoffs,
    })
}

#[derive(Clone)]
struct FileSourceRec {
    rel_path: PathBuf,
    full_path: PathBuf,
    text: String,
    sha256: [u8; 32],
}

#[derive(Clone)]
struct PackageSources {
    directory: PathBuf,
    directories: Vec<PathBuf>,
    files: Vec<FileSourceRec>,
}

fn discover_and_hash_package_sources(
    graph: &FcuPackageGraph,
    jobs: usize,
) -> Result<Vec<PackageSources>, String> {
    let boundaries: Vec<(u32, PathBuf)> = graph
        .packages
        .iter()
        .map(|pkg| {
            let canon = fs::canonicalize(&pkg.entry)
                .map_err(|e| format!("cannot canonicalize '{}': {e}", pkg.entry.display()))?;
            let bound = if matches!(
                pkg.entry.file_name().and_then(|n| n.to_str()),
                Some("lib.fl" | "main.fl")
            ) {
                canon
                    .parent()
                    .ok_or_else(|| "package entry has no parent".to_string())?
                    .to_path_buf()
            } else {
                canon
            };
            Ok((pkg.resolution_id, bound))
        })
        .collect::<Result<Vec<_>, String>>()?;

    parallel_map_ordered(
        &graph.packages,
        jobs,
        |pkg| -> Result<PackageSources, String> {
            let directory = pkg
                .entry
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or_else(|| Path::new("."))
                .to_path_buf();
            let filename = pkg
                .entry
                .file_name()
                .ok_or_else(|| format!("package '{}' entry has no filename", pkg.name))?;
            let entry_rel = PathBuf::from(filename);
            let entry_text = fs::read_to_string(&pkg.entry)
                .map_err(|e| format!("cannot read '{}': {e}", pkg.entry.display()))?;
            let entry_sha = Sha256::digest(entry_text.as_bytes());

            let mut files = vec![FileSourceRec {
                rel_path: entry_rel.clone(),
                full_path: pkg.entry.clone(),
                text: entry_text,
                sha256: entry_sha,
            }];
            let mut directories = Vec::new();

            if matches!(filename.to_str(), Some("lib.fl" | "main.fl")) {
                let mut exclusions: Vec<PathBuf> = boundaries
                    .iter()
                    .filter(|(id, _)| *id != pkg.resolution_id)
                    .map(|(_, p)| p.clone())
                    .collect();
                if let Some(scripts_dir) = scripts_exclusion(&pkg.entry) {
                    exclusions.push(scripts_dir);
                }
                if let Some(bin_dir) = crate::pkg::manifest::package_bin_dir_exclusion(&pkg.entry) {
                    exclusions.push(bin_dir);
                }
                let (discovered_files, discovered_dirs) =
                    discover_sources_excluding(&directory, &exclusions)?;
                directories = discovered_dirs;
                for rel in discovered_files {
                    if rel == entry_rel {
                        continue;
                    }
                    if (entry_rel == Path::new("lib.fl") && rel == Path::new("main.fl"))
                        || (entry_rel == Path::new("main.fl") && rel == Path::new("lib.fl"))
                    {
                        continue;
                    }
                    let full_path = directory.join(&rel);
                    let text = fs::read_to_string(&full_path)
                        .map_err(|e| format!("cannot read '{}': {e}", full_path.display()))?;
                    let sha256 = Sha256::digest(text.as_bytes());
                    files.push(FileSourceRec {
                        rel_path: rel,
                        full_path,
                        text,
                        sha256,
                    });
                }
            }

            Ok(PackageSources {
                directory,
                directories,
                files,
            })
        },
    )
}

fn hash_language_items_conf(sysroot: &Path) -> Option<[u8; 32]> {
    let conf_path = sysroot.join("language-items.conf");
    fs::read(&conf_path)
        .ok()
        .map(|bytes| Sha256::digest(&bytes))
}

fn opt_level_tag(opt: OptimizationLevel) -> u8 {
    match opt {
        OptimizationLevel::O0 => 0,
        OptimizationLevel::O1 => 1,
        OptimizationLevel::O2 => 2,
        OptimizationLevel::O3 => 3,
    }
}

fn debug_level_tag(level: crate::debug_info::DebugLevel) -> u8 {
    match level {
        crate::debug_info::DebugLevel::None => 0,
        crate::debug_info::DebugLevel::Lines => 1,
        crate::debug_info::DebugLevel::Full => 2,
    }
}

fn hash_len_prefixed_bytes(h: &mut Sha256, bytes: &[u8]) {
    h.update(&(bytes.len() as u64).to_le_bytes());
    h.update(bytes);
}

fn hash_build_context(
    h: &mut Sha256,
    target: &FcuTargetSpec,
    build_ctx: &FlimgBuildContext,
    pkg_mode: Option<&str>,
    lang_items_digest: Option<&[u8; 32]>,
) {
    h.update(&FLIMG_COMPILER_ABI_HASH.to_le_bytes());
    h.update(&target.pointer_bits.to_le_bytes());
    hash_len_prefixed_bytes(h, target.arch.as_bytes());
    hash_len_prefixed_bytes(h, target.os.as_bytes());
    let effective_triple = build_ctx
        .target_triple
        .clone()
        .unwrap_or_else(|| target.canonical_llvm_triple());
    hash_len_prefixed_bytes(h, effective_triple.as_bytes());
    if let Some(cpu) = &build_ctx.target_cpu {
        h.update(&[1u8]);
        hash_len_prefixed_bytes(h, cpu.as_bytes());
    } else {
        h.update(&[0u8]);
    }
    if let Some(attrs) = &build_ctx.target_attrs {
        h.update(&[1u8]);
        hash_len_prefixed_bytes(h, attrs.as_bytes());
    } else {
        h.update(&[0u8]);
    }
    h.update(&[opt_level_tag(build_ctx.opt_level)]);
    h.update(&[
        debug_level_tag(build_ctx.debug.level),
        u8::from(build_ctx.debug.separate),
    ]);
    if let Some(mode) = pkg_mode {
        hash_len_prefixed_bytes(h, mode.as_bytes());
    } else {
        hash_len_prefixed_bytes(h, build_ctx.build_mode.as_bytes());
        h.update(&(build_ctx.package_build_modes.len() as u32).to_le_bytes());
        for (pkg, mode) in &build_ctx.package_build_modes {
            hash_len_prefixed_bytes(h, pkg.as_bytes());
            hash_len_prefixed_bytes(h, mode.as_bytes());
        }
    }
    if let Some(digest) = lang_items_digest {
        h.update(&[1u8]);
        h.update(digest);
    } else {
        h.update(&[0u8]);
    }
}

fn collect_graph_build_instances(
    graph: &FcuPackageGraph,
    res_id_to_idx: &BTreeMap<u32, usize>,
    target: &FcuTargetSpec,
    build_ctx: &FlimgBuildContext,
) -> Vec<fcu::BuildInstance> {
    let mut out = Vec::with_capacity(graph.packages.len());
    for pkg in &graph.packages {
        let mode = if let Some(explicit) = build_ctx.package_build_modes.get(&pkg.name) {
            explicit.clone()
        } else if let Some(manifest_mode) = graph.package_build_modes.get(&pkg.resolution_id) {
            manifest_mode.clone()
        } else {
            build_ctx.build_mode.clone()
        };
        let pkg_target = build_ctx.effective_target_for(&pkg.name, target).clone();
        let mut accepted_features = graph
            .package_features
            .get(&pkg.resolution_id)
            .cloned()
            .unwrap_or_default();
        if let Some(extra_feats) = build_ctx.package_features.get(&pkg.name) {
            accepted_features.extend(extra_feats.iter().cloned());
        }
        let mut direct_deps = BTreeMap::new();
        for edge in graph
            .dependencies
            .iter()
            .filter(|e| e.requester == pkg.resolution_id)
        {
            if let Some(&prov_idx) = res_id_to_idx.get(&edge.provider) {
                direct_deps.insert(edge.alias.clone(), graph.packages[prov_idx].identity);
            }
        }
        out.push(fcu::BuildInstance {
            pkg_semantic_id: pkg.identity,
            pkg_name: pkg.name.clone(),
            mode,
            target: pkg_target,
            accepted_features,
            direct_deps,
        });
    }
    out
}

fn build_graph_instance_table(
    graph: &FcuPackageGraph,
    res_id_to_idx: &BTreeMap<u32, usize>,
    target: &FcuTargetSpec,
    build_ctx: &FlimgBuildContext,
) -> fcu::BuildInstanceTable {
    let tbl = fcu::BuildInstanceTable::new(target.clone());
    for inst in collect_graph_build_instances(graph, res_id_to_idx, target, build_ctx) {
        tbl.register_detached(inst);
    }
    tbl
}

fn hash_pkg_files_digest(src: &PackageSources) -> [u8; 32] {
    let mut h = Sha256::new();
    hash_pkg_files(&mut h, src);
    h.finalize()
}

fn compute_sysroot_generation_key(
    graph: &FcuPackageGraph,
    pkg_file_digests: &[[u8; 32]],
    target: &FcuTargetSpec,
    build_ctx: &FlimgBuildContext,
    lang_items_digest: Option<&[u8; 32]>,
) -> [u8; 32] {
    let mut generation = Sha256::new();
    generation.update(b"flurry-fcu-sysroot-generation-v2:");
    generation.update(&fcu::FLIMG_FORMAT_VERSION.to_le_bytes());
    generation.update(&(graph.sysroot_count as u32).to_le_bytes());
    for (pkg, file_digest) in graph
        .packages
        .iter()
        .zip(pkg_file_digests)
        .take(graph.sysroot_count)
    {
        hash_len_prefixed_bytes(&mut generation, pkg.name.as_bytes());
        generation.update(&pkg.identity.to_le_bytes());
        hash_build_context(
            &mut generation,
            target,
            build_ctx,
            Some(build_ctx.effective_mode_for(&pkg.name)),
            lang_items_digest,
        );
        generation.update(file_digest);
    }
    generation.finalize()
}

#[allow(clippy::too_many_arguments)]
fn compute_single_package_slot_key(
    idx: usize,
    graph: &FcuPackageGraph,
    file_digest: &[u8; 32],
    res_id_to_idx: &BTreeMap<u32, usize>,
    selected_pkg_digests: &[[u8; 32]],
    sysroot_generation: &[u8; 32],
    target: &FcuTargetSpec,
    build_ctx: &FlimgBuildContext,
    lang_items_digest: Option<&[u8; 32]>,
) -> Result<[u8; 32], String> {
    let pkg = &graph.packages[idx];
    let pkg_target = build_ctx.effective_target_for(&pkg.name, target);
    let mut h = Sha256::new();
    h.update(b"flurry-fcu-pkg-slot-v5:");
    h.update(&fcu::FLIMG_FORMAT_VERSION.to_le_bytes());
    if idx < graph.sysroot_count {
        h.update(sysroot_generation);
        hash_build_context(
            &mut h,
            pkg_target,
            build_ctx,
            Some(build_ctx.effective_mode_for(&pkg.name)),
            lang_items_digest,
        );
    } else {
        // Proposal 0019 §6.1: Decouple user-package candidate slot keys from `extra`,
        // `accepted_features`, `build_mode`, and unconsumed target ISA switches!
        // Those inputs are revalidated via `BuildObservationsSection` per candidate.
        h.update(&FLIMG_COMPILER_ABI_HASH.to_le_bytes());
        h.update(&pkg_target.pointer_bits.to_le_bytes());
        hash_len_prefixed_bytes(&mut h, pkg_target.arch.as_bytes());
        hash_len_prefixed_bytes(&mut h, pkg_target.os.as_bytes());
        h.update(&[opt_level_tag(build_ctx.opt_level)]);
        h.update(&[
            debug_level_tag(build_ctx.debug.level),
            u8::from(build_ctx.debug.separate),
        ]);
        if let Some(digest) = lang_items_digest {
            h.update(&[1u8]);
            h.update(digest);
        } else {
            h.update(&[0u8]);
        }
    }

    hash_len_prefixed_bytes(&mut h, pkg.name.as_bytes());
    h.update(&pkg.identity.to_le_bytes());
    if let Some(version) = graph.versions.get(&pkg.name) {
        h.update(&[1u8]);
        hash_len_prefixed_bytes(&mut h, version.as_bytes());
    } else {
        h.update(&[0u8]);
    }
    h.update(file_digest);

    let mut dep_entries: Vec<(&str, [u8; 32])> = Vec::new();
    for e in graph
        .dependencies
        .iter()
        .filter(|e| e.requester == pkg.resolution_id)
    {
        let Some(&prov_idx) = res_id_to_idx.get(&e.provider) else {
            return Err(format!(
                "internal error: package '{}' depends on unknown provider id {}",
                pkg.name, e.provider
            ));
        };
        if prov_idx >= idx {
            return Err(format!(
                "internal error: non-topological dependency edge from '{}' (idx {}) to '{}' (idx {})",
                pkg.name, idx, graph.packages[prov_idx].name, prov_idx
            ));
        }
        dep_entries.push((e.alias.as_str(), selected_pkg_digests[prov_idx]));
    }
    dep_entries.sort_by_key(|(alias, _)| *alias);
    h.update(&(dep_entries.len() as u32).to_le_bytes());
    for (alias, dep_key) in dep_entries {
        hash_len_prefixed_bytes(&mut h, alias.as_bytes());
        h.update(&dep_key);
    }
    Ok(h.finalize())
}

fn flimg_slot_dir(flimg_dir: &Path, slot_key: &[u8; 32]) -> PathBuf {
    flimg_dir
        .join("slots")
        .join(flurry_hash::hex_encode(slot_key))
}

fn flimg_candidate_key(slot_key: &[u8; 32], obs_digest: &[u8; 32]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(b"flurry-flimg-cand-v5:");
    h.update(slot_key);
    h.update(obs_digest);
    h.finalize()
}

fn flimg_candidate_filename(obs_digest: &[u8; 32]) -> String {
    format!("{}.flimg", flurry_hash::hex_encode(obs_digest))
}

fn flimg_slot_candidate_path(
    flimg_dir: &Path,
    slot_key: &[u8; 32],
    obs_digest: &[u8; 32],
) -> PathBuf {
    flimg_slot_dir(flimg_dir, slot_key).join(flimg_candidate_filename(obs_digest))
}

struct FlimgCandidate {
    path: PathBuf,
    image: Box<fcu::MappedFlimg>,
}

enum CandidateProbeOutcome {
    Hit(FlimgCandidate),
    Miss { evicted_corrupt: bool },
}

fn probe_revalidated_flimg_candidate(
    flimg_dir: &Path,
    slot_key: &[u8; 32],
    package_identity: u64,
    instances: &fcu::BuildInstanceTable,
    verify_all_chunks: bool,
) -> CandidateProbeOutcome {
    let slot_dir = flimg_slot_dir(flimg_dir, slot_key);
    let Ok(rd) = fs::read_dir(&slot_dir) else {
        return CandidateProbeOutcome::Miss {
            evicted_corrupt: false,
        };
    };
    let mut cand_paths: Vec<PathBuf> = rd
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("flimg"))
        .collect();
    cand_paths.sort();

    let mut evicted_corrupt = false;
    for path in cand_paths {
        let candidate = fcu::MappedFlimg::open_standalone(&path)
            .ok()
            .and_then(|mapped| {
                let header = mapped.header();
                if header.format_version != fcu::FLIMG_FORMAT_VERSION
                    || header.compiler_abi_hash != FLIMG_COMPILER_ABI_HASH
                    || header.package_identity != package_identity
                {
                    return None;
                }
                let bytes = mapped.build_observation_bytes().ok()?;
                let digest = Sha256::digest(bytes);
                let merkle_key = flimg_candidate_key(slot_key, &digest);
                if header.pkg_merkle_key != merkle_key
                    || path.file_name()?.to_str()? != flimg_candidate_filename(&digest)
                {
                    return None;
                }
                if verify_all_chunks {
                    mapped.verify_all_chunks().ok()?;
                }
                let obs = fcu::decode_build_observations(bytes)?;
                Some((Box::new(mapped), obs))
            });
        let Some((image, obs)) = candidate else {
            // Only unlink the misplaced slot entry. Other slots and the object
            // store may share this inode.
            let _ = fs::remove_file(&path);
            evicted_corrupt = true;
            continue;
        };
        // A well-formed sibling for another configuration must remain available.
        if fcu::revalidate_build_observations(&obs, instances) {
            return CandidateProbeOutcome::Hit(FlimgCandidate { path, image });
        }
    }
    CandidateProbeOutcome::Miss { evicted_corrupt }
}

/// A graph evaluation reads one immutable input generation. Only source
/// data is shared. Each manifest still owns its FCU, target observations,
/// declarations and diagnostics. A fully warm graph never loads the inputs.
#[derive(Default)]
pub(crate) struct ConfigBootstrap(std::cell::OnceCell<Result<ConfigInputs, String>>);

struct ConfigInputs {
    packages: Vec<SourcePackage>,
    sources: Vec<PackageSources>,
    digests: Vec<[u8; 32]>,
    lang_items_digest: Option<[u8; 32]>,
}

impl ConfigInputs {
    fn discover(sysroot: &Path, jobs: usize) -> Result<Self, String> {
        let _timer = crate::timings::phase("config.discover_sysroot");
        if !crate::pkg::sysroot::is_valid_minimal_sysroot_dir(sysroot) {
            return Err(format!(
                "invalid sysroot '{}': expected a directory containing builtin/",
                sysroot.display()
            ));
        }

        let mut packages: Vec<SourcePackage> = Vec::with_capacity(6);
        for name in CONFIG_EVAL_SYSROOT_ORDER {
            let dir = sysroot.join(name);
            if !dir.exists() && dir.symlink_metadata().is_err() && name != "builtin" {
                continue;
            }
            let lib_entry = dir.join("lib.fl");
            if !lib_entry.is_file() {
                return Err(format!(
                    "sysroot package '{name}' requires '{}'",
                    lib_entry.display()
                ));
            }
            let res_id = packages.len() as u32;
            packages.push(SourcePackage {
                resolution_id: res_id,
                identity: fcu_elab::ingest::stable_pkg_semantic_id(name),
                name: name.to_string(),
                entry: lib_entry,
            });
        }

        let sources = parallel_map_ordered(&packages, jobs, discover_single_package_sources)?;
        let digests = sources.iter().map(hash_pkg_files_digest).collect();
        Ok(Self {
            packages,
            sources,
            digests,
            lang_items_digest: hash_language_items_conf(sysroot),
        })
    }
}

/// Bootstrap an isolated 5-base-package `Fcu` (`attrs`, `verification`, `builtin`, `meta`, `build`;
/// strictly NO `std`!) to evaluate a `package.fl` or `umbrella.fl` configuration through the real
/// Stage-0 frontend and `comptime_vm` (Proposal 0019 §§1–3).
#[allow(clippy::too_many_arguments)]
pub(crate) fn prepare_config_eval_session(
    bootstrap: &ConfigBootstrap,
    manifest_path: &Path,
    config_files: Vec<(PathBuf, PathBuf, String)>,
    sysroot: &Path,
    cache_dir: &Path,
    jobs: usize,
    requested_target: &FcuTargetSpec,
    req_instance: fcu::BuildInstance,
) -> Result<ConfigEvalSession, String> {
    let effective_jobs = jobs.clamp(1, fcu::MAX_THREADS);
    let _timer = crate::timings::phase("config.prepare");
    let inputs = bootstrap
        .0
        .get_or_init(|| ConfigInputs::discover(sysroot, effective_jobs))
        .as_ref()
        .map_err(Clone::clone)?;
    let flimg_dir = cache_dir.join("flimg");
    let flimg_objects_dir = flimg_dir.join("objects");
    fs::create_dir_all(&flimg_objects_dir).map_err(|e| {
        format!(
            "cannot create flimg cache directory '{}': {e}",
            flimg_objects_dir.display()
        )
    })?;

    // 1. Build 5-base-package + `__flurry_config` graph (NO `std`!).
    let mut packages = inputs.packages.clone();
    let sysroot_count = packages.len();
    let preludes = packages.iter().map(|pkg| pkg.resolution_id).collect();
    let builtin_res_id = packages
        .iter()
        .find(|pkg| pkg.name == "builtin")
        .map(|pkg| pkg.resolution_id);
    let config_res_id = packages.len() as u32;
    let config_pkg_sem_id = req_instance.pkg_semantic_id;
    packages.push(SourcePackage {
        resolution_id: config_res_id,
        identity: config_pkg_sem_id,
        name: "__flurry_config".to_string(),
        entry: manifest_path.to_path_buf(),
    });

    let mut dependencies: Vec<resolve::DependencyEdge> = Vec::new();
    for requester in &packages {
        for provider in &packages[..sysroot_count] {
            if requester.resolution_id != provider.resolution_id
                && (requester.resolution_id == config_res_id
                    || sysroot_package_may_depend_on(&requester.name, &provider.name))
            {
                dependencies.push(resolve::DependencyEdge {
                    requester: requester.resolution_id,
                    alias: provider.name.clone(),
                    provider: provider.resolution_id,
                });
            }
        }
    }

    let graph = FcuPackageGraph {
        versions: BTreeMap::new(),
        packages,
        dependencies,
        builtin_res_id,
        preludes,
        sysroot_count,
        sysroot_primary: None,
        package_features: BTreeMap::new(),
        package_build_modes: BTreeMap::new(),
        config_evaluations: 0,
        config_cache_hits: 0,
        config_early_cutoffs: 0,
    };

    // The configuration package contains only the selected manifest and helpers.
    let cfg_dir = manifest_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf();
    let cfg_files: Vec<FileSourceRec> = config_files
        .into_iter()
        .map(|(rel_path, full_path, text)| {
            let sha256 = Sha256::digest(text.as_bytes());
            FileSourceRec {
                rel_path,
                full_path,
                text,
                sha256,
            }
        })
        .collect();
    let cfg_sources = PackageSources {
        directory: cfg_dir,
        files: cfg_files,
        directories: Vec::new(),
    };

    let pkg_file_digests = &inputs.digests;
    let lang_items_digest = inputs.lang_items_digest;
    let build_ctx = FlimgBuildContext {
        build_mode: req_instance.mode.clone(),
        ..FlimgBuildContext::default()
    };
    let res_id_to_idx: BTreeMap<u32, usize> = graph
        .packages
        .iter()
        .enumerate()
        .map(|(i, p)| (p.resolution_id, i))
        .collect();
    let pre_mount_instances = fcu::BuildInstanceTable::new(requested_target.clone());
    for pkg in &graph.packages[..sysroot_count] {
        pre_mount_instances.register_detached(fcu::BuildInstance::default_from_target(
            pkg.identity,
            pkg.name.clone(),
            req_instance.mode.clone(),
            requested_target.clone(),
        ));
    }
    pre_mount_instances.register_detached(req_instance.clone());

    let sysroot_generation = compute_sysroot_generation_key(
        &graph,
        pkg_file_digests,
        requested_target,
        &build_ctx,
        lang_items_digest.as_ref(),
    );

    let mut selected_pkg_digests: Vec<[u8; 32]> = vec![[0u8; 32]; graph.packages.len()];
    let mut upstream_candidates: Vec<Option<FlimgCandidate>> =
        (0..sysroot_count).map(|_| None).collect();
    for idx in 0..sysroot_count {
        let mut deps_ok = true;
        for edge in graph
            .dependencies
            .iter()
            .filter(|e| e.requester == graph.packages[idx].resolution_id)
        {
            if let Some(&prov_idx) = res_id_to_idx.get(&edge.provider)
                && prov_idx < idx
                && upstream_candidates[prov_idx].is_none()
            {
                deps_ok = false;
            }
        }
        let slot_key = compute_single_package_slot_key(
            idx,
            &graph,
            &pkg_file_digests[idx],
            &res_id_to_idx,
            &selected_pkg_digests,
            &sysroot_generation,
            requested_target,
            &build_ctx,
            lang_items_digest.as_ref(),
        )?;
        selected_pkg_digests[idx] = slot_key;
        if deps_ok {
            if let CandidateProbeOutcome::Hit(candidate) = probe_revalidated_flimg_candidate(
                &flimg_dir,
                &slot_key,
                graph.packages[idx].identity,
                &pre_mount_instances,
                false,
            ) {
                selected_pkg_digests[idx] = candidate.image.header().pkg_merkle_key;
                upstream_candidates[idx] = Some(candidate);
            }
        }
    }
    loop {
        let mut changed = false;
        for edge in &graph.dependencies {
            let (Some(&req_idx), Some(&prov_idx)) = (
                res_id_to_idx.get(&edge.requester),
                res_id_to_idx.get(&edge.provider),
            ) else {
                continue;
            };
            if req_idx < sysroot_count
                && prov_idx < sysroot_count
                && upstream_candidates[req_idx].is_some()
                && upstream_candidates[prov_idx].is_none()
            {
                upstream_candidates[req_idx] = None;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }

    let upstream_hits: Vec<_> = upstream_candidates.iter().map(Option::is_some).collect();
    let all_upstream_flimg_hit = upstream_hits.iter().all(|&hit| hit);
    let upstream_resolve_key =
        compute_upstream_resolve_key(&graph, &selected_pkg_digests, sysroot_count);
    let flres_path = flimg_dir.join(format!(
        "{}.flres",
        flurry_hash::hex_encode(&upstream_resolve_key)
    ));
    let cached_resolve_base = if all_upstream_flimg_hit && flres_path.is_file() {
        fs::read(&flres_path)
            .ok()
            .and_then(|bytes| resolve::decode_package_set_base(&bytes).ok())
            .filter(|base| base.upstream_ids.len() == sysroot_count)
    } else {
        None
    };
    let warm_resolve_hit = cached_resolve_base.is_some();

    let source_map =
        rustc_span::source_map::SourceMap::new(rustc_span::source_map::FilePathMapping::empty());
    let _ = source_map.new_source_file(rustc_span::FileName::Custom("dummy".into()), " ".into());
    let diag_ctx = diagnostic::DiagnosticContext::new_silent(&source_map);

    let parse_start_idx = if warm_resolve_hit { sysroot_count } else { 0 };
    let mut vfs_inputs: Vec<(u32, vfs::Vfs)> =
        Vec::with_capacity(graph.packages.len() - parse_start_idx);
    let mut upstream_source_end_pos = 0u32;

    // Clone source text only for packages that need parsing. A mounted
    // base requires no VFS, SourceMap entries or string copies.
    let parse_sources = inputs.sources[parse_start_idx..]
        .iter()
        .cloned()
        .chain(std::iter::once(cfg_sources));
    for (slot, src_info) in parse_sources.enumerate() {
        let pkg_idx = parse_start_idx + slot;
        let pkg = &graph.packages[pkg_idx];
        let mut vfs = vfs::Vfs::new(&pkg.name, src_info.directory);
        for (file_i, file_rec) in src_info.files.into_iter().enumerate() {
            let sf = source_map.new_source_file(
                rustc_span::FileName::Real(rustc_span::RealFileName::LocalPath(file_rec.full_path)),
                file_rec.text,
            );
            let fid = vfs.add_file(file_rec.rel_path, sf);
            if file_i == 0 {
                vfs.selected_root = Some(fid);
            }
        }
        vfs.source_directories = src_info.directories;
        if pkg_idx < sysroot_count {
            upstream_source_end_pos = source_map.files().last().map_or(0, |f| {
                f.start_pos
                    .0
                    .saturating_add(f.src.as_deref().map_or(0, |s| s.len() as u32))
            });
        }
        vfs_inputs.push((pkg.resolution_id, vfs));
    }

    for (_, vfs) in &mut vfs_inputs {
        let fids: Vec<vfs::FileId> = vfs.files().map(|(fid, _)| fid).collect();
        for fid in fids {
            let sf = vfs.file(fid).source_file.clone();
            let mut budget = macro_expander::MacroBudget::default();
            let (expanded, lex_errors) =
                macro_expander::expand_source_file(&source_map, &sf, &mut budget).map_err(|e| {
                    e.emit(&diag_ctx, sf.start_pos);
                    format!(
                        "macro expansion failed in '{}': {}",
                        manifest_path.display(),
                        diag_ctx
                            .diagnostics()
                            .iter()
                            .map(|d| diag_ctx.render_to_string(d))
                            .collect::<Vec<_>>()
                            .join("\n")
                    )
                })?;
            for err in &lex_errors {
                err.emit(&diag_ctx, sf.start_pos);
            }
            if diag_ctx.has_errors() {
                let msgs: Vec<String> = diag_ctx
                    .diagnostics()
                    .iter()
                    .map(|d| diag_ctx.render_to_string(d))
                    .collect();
                return Err(format!(
                    "failed to lex configuration '{}':\n{}",
                    manifest_path.display(),
                    msgs.join("\n")
                ));
            }
            let mut parser = parse::parser::Parser::new(
                &source_map,
                expanded.tokens,
                expanded.symbols,
                expanded.start_pos,
            );
            let ok = parser.parse(&diag_ctx);
            if !ok || diag_ctx.has_errors() {
                let msgs: Vec<String> = diag_ctx
                    .diagnostics()
                    .iter()
                    .map(|d| diag_ctx.render_to_string(d))
                    .collect();
                return Err(format!(
                    "failed to parse configuration '{}':\n{}",
                    manifest_path.display(),
                    msgs.join("\n")
                ));
            }
            let ast = parser.finalize();
            vfs.set_ast(fid, ast);
        }
    }

    let mut vfs_refs: Vec<(u32, &mut vfs::Vfs)> =
        vfs_inputs.iter_mut().map(|(id, v)| (*id, v)).collect();
    let mut pending_resolve = None;
    let resolved = if let Some(base) = cached_resolve_base {
        resolve::extend_package_set_with_downstream(
            base,
            &source_map,
            &diag_ctx,
            &mut vfs_refs,
            &graph.dependencies,
            graph.builtin_res_id,
            &graph.preludes,
        )
        .map_err(|e| {
            e.emit(&diag_ctx, rustc_span::BytePos(0));
            format!(
                "failed to resolve configuration '{}'",
                manifest_path.display()
            )
        })?
    } else {
        let upstream_edges: Vec<resolve::DependencyEdge> = graph
            .dependencies
            .iter()
            .filter(|e| e.requester < sysroot_count as u32 && e.provider < sysroot_count as u32)
            .cloned()
            .collect();
        let base = resolve::build_package_set_base(
            &source_map,
            &diag_ctx,
            &mut vfs_refs[..sysroot_count],
            &upstream_edges,
            graph.builtin_res_id,
            &graph.preludes,
            upstream_source_end_pos,
        )
        .map_err(|e| {
            e.emit(&diag_ctx, rustc_span::BytePos(0));
            format!(
                "failed to resolve base sysroot for configuration '{}'",
                manifest_path.display()
            )
        })?;
        if base.tree.errors.is_empty() && !diag_ctx.has_errors() {
            pending_resolve = Some(resolve::encode_package_set_base_for_downstream(&base));
        }
        resolve::extend_package_set_with_downstream(
            base,
            &source_map,
            &diag_ctx,
            &mut vfs_refs[sysroot_count..],
            &graph.dependencies,
            graph.builtin_res_id,
            &graph.preludes,
        )
        .map_err(|e| {
            e.emit(&diag_ctx, rustc_span::BytePos(0));
            format!(
                "failed to resolve configuration '{}'",
                manifest_path.display()
            )
        })?
    };

    if diag_ctx.has_errors() {
        let msgs: Vec<String> = diag_ctx
            .diagnostics()
            .iter()
            .map(|d| diag_ctx.render_to_string(d))
            .collect();
        return Err(format!(
            "failed to resolve configuration '{}':\n{}",
            manifest_path.display(),
            msgs.join("\n")
        ));
    }

    let mut fcu = Fcu::with_config(FcuConfig {
        num_threads: effective_jobs,
        track_deps: true,
        target_pointer_bits: requested_target.pointer_bits,
        target_arch: requested_target.arch.clone(),
        target_os: requested_target.os.clone(),
        target_features: requested_target.features.clone(),
        ..FcuConfig::default()
    });
    fcu.build_instances.set_config_eval_mode(true);

    let mut ingest_report = IngestReport::default();
    let mut pkg_idx_to_fcu_id: Vec<Option<PackageId>> = vec![None; graph.packages.len()];

    let pkg_def_base_for = |res_id: u32| -> Option<u32> {
        let pkg_scope_id = *resolved.package_scopes.get(&res_id)?;
        let pkg_scope = resolved.tree.scope_tree.get(pkg_scope_id)?;
        if let Some(root_id) = pkg_scope.parent
            && let Some(root_scope) = resolved.tree.scope_tree.get(root_id)
        {
            return Some(root_scope.owner_def.index);
        }
        Some(pkg_scope.owner_def.index)
    };

    for (pkg_idx, candidate) in upstream_candidates.into_iter().enumerate() {
        if let Some(FlimgCandidate { image, .. }) = candidate {
            let pkg = &graph.packages[pkg_idx];
            let flags = default_package_flags(&pkg.name, false, true);
            let def_binding =
                pkg_def_base_for(pkg.resolution_id).map(|def_base| (pkg.resolution_id, def_base));
            let fcu_pkg_id = mount_mapped_flimg(
                &mut fcu,
                &pkg.name,
                pkg.identity,
                flags,
                selected_pkg_digests[pkg_idx],
                image,
                def_binding,
                &mut ingest_report,
            )
            .map_err(|e| {
                format!(
                    "failed to mount base sysroot '{}' for config eval: {e}",
                    pkg.name
                )
            })?;
            pkg_idx_to_fcu_id[pkg_idx] = Some(fcu_pkg_id);
        }
    }

    struct CfgLoweredFile {
        file_path: String,
        module_path: Vec<String>,
        is_pkg_root: bool,
        hir_box: hir::HirPackageBox,
    }
    let mut lowered_pkgs: Vec<(usize, Vec<CfgLoweredFile>)> = Vec::new();
    for pkg_idx in 0..graph.packages.len() {
        if pkg_idx < sysroot_count && upstream_hits[pkg_idx] {
            continue;
        }
        let vfs_slot = pkg_idx - parse_start_idx;
        let (res_id, vfs) = &vfs_inputs[vfs_slot];
        let file_offset = resolved.file_offsets[res_id];
        let selected_root = vfs.selected_root;
        let mut file_entries: Vec<(vfs::FileId, PathBuf)> = vfs
            .files()
            .map(|(fid, e)| (fid, e.rel_path.clone()))
            .collect();
        file_entries.sort_by(|a, b| a.1.cmp(&b.1));
        let mut files = Vec::new();
        for (local_fid, rel_path) in file_entries {
            let global_fid = vfs::FileId::from_raw(local_fid.raw() + file_offset);
            let Some(&file_scope) = resolved.tree.file_scopes.get(&global_fid) else {
                continue;
            };
            let ast = vfs
                .get_ast(local_fid)
                .ok_or_else(|| format!("AST unavailable for '{}'", rel_path.display()))?;
            let is_pkg_root = selected_root == Some(local_fid);
            let module_path = derive_module_path(&rel_path, is_pkg_root);
            let file_path = rel_path.to_string_lossy().replace('\\', "/");
            let hir_box = hir::HirPackageBox::new(|arena| {
                let mut hir_pkg = hir::Package::new();
                let mut resolver = resolve::Resolver::new(&resolved.tree);
                ast_lowering::lower_to_hir(
                    ast,
                    global_fid,
                    arena,
                    &source_map,
                    &diag_ctx,
                    &mut hir_pkg,
                    &mut resolver,
                    file_scope,
                );
                hir_pkg
            });
            files.push(CfgLoweredFile {
                file_path,
                module_path,
                is_pkg_root,
                hir_box,
            });
        }
        if diag_ctx.has_errors() {
            let msgs: Vec<String> = diag_ctx
                .diagnostics()
                .iter()
                .map(|d| diag_ctx.render_to_string(d))
                .collect();
            return Err(format!(
                "HIR lowering failed for configuration '{}':\n{}",
                manifest_path.display(),
                msgs.join("\n")
            ));
        }
        lowered_pkgs.push((pkg_idx, files));
    }

    {
        let mut source_inputs = Vec::with_capacity(lowered_pkgs.len());
        let mut source_indices = Vec::with_capacity(lowered_pkgs.len());
        for (pkg_idx, files) in &lowered_pkgs {
            let pkg = &graph.packages[*pkg_idx];
            let is_primary = *pkg_idx == sysroot_count;
            let flags = default_package_flags(&pkg.name, is_primary, !is_primary);
            let hir_files: Vec<HirFileInput<'_, '_>> = files
                .iter()
                .map(|lf| HirFileInput {
                    file_path: lf.file_path.clone(),
                    module_path: lf.module_path.clone(),
                    is_pkg_root: lf.is_pkg_root,
                    hir: lf.hir_box.package(),
                })
                .collect();
            source_inputs.push(PackageInput {
                name: pkg.name.clone(),
                semantic_id: pkg.identity,
                flags,
                merkle_key: selected_pkg_digests[*pkg_idx],
                source: PackageSource::SourceFiles { files: hir_files },
            });
            source_indices.push(*pkg_idx);
        }
        let before = ingest_report.packages.len();
        ingest_packages_into(&mut fcu, source_inputs, &mut ingest_report);
        for (offset, pkg_idx) in source_indices.into_iter().enumerate() {
            pkg_idx_to_fcu_id[pkg_idx] = Some(ingest_report.packages[before + offset]);
        }
    }
    drop(lowered_pkgs);

    let mut decl_to_def: HashMap<DeclId, (u32, u32)> = HashMap::new();
    for (&def_id, &decl_id) in &ingest_report.def_to_decl {
        decl_to_def.insert(decl_id, def_id);
    }

    fcu.modules.freeze();
    for pkg_idx in 0..sysroot_count {
        if let Some(fcu_pkg_id) = pkg_idx_to_fcu_id[pkg_idx] {
            let pkg = &graph.packages[pkg_idx];
            fcu.build_instances.register(
                fcu_pkg_id,
                fcu::BuildInstance::default_from_target(
                    pkg.identity,
                    pkg.name.clone(),
                    req_instance.mode.clone(),
                    requested_target.clone(),
                ),
            );
        }
    }
    let config_pkg_id = pkg_idx_to_fcu_id[sysroot_count]
        .ok_or_else(|| "configuration package missing from FCU".to_string())?;
    fcu.build_instances.register(config_pkg_id, req_instance);
    fcu.build_instances.freeze();

    let exec = FcuElabExecutor::new(false);
    for (&(_pkg_id, ref name), &decl_id) in &ingest_report.name_to_decl {
        match name.as_str() {
            "Tuple" => {
                exec.register_normal_form_role(decl_id, semantic_pool::NormalFormRole::Tuple)
            }
            "List" => exec.register_normal_form_role(decl_id, semantic_pool::NormalFormRole::List),
            "Array" => {
                exec.register_normal_form_role(decl_id, semantic_pool::NormalFormRole::Array)
            }
            "MaybeUninitStorage" => exec.register_normal_form_role(
                decl_id,
                semantic_pool::NormalFormRole::MaybeUninitStorage,
            ),
            "ManuallyDropStorage" => exec.register_normal_form_role(
                decl_id,
                semantic_pool::NormalFormRole::ManuallyDropStorage,
            ),
            "SimdStorage" => {
                exec.register_normal_form_role(decl_id, semantic_pool::NormalFormRole::SimdVector)
            }
            "Pointer" => {
                exec.register_normal_form_role(decl_id, semantic_pool::NormalFormRole::Pointer)
            }
            "Optional" => {
                exec.register_normal_form_role(decl_id, semantic_pool::NormalFormRole::Optional)
            }
            "ErrorQualified" => exec
                .register_normal_form_role(decl_id, semantic_pool::NormalFormRole::ErrorQualified),
            _ => {}
        }
    }

    // Configuration requests may evaluate many manifests. Even with
    // --no-cache the request-private CacheDirGuard owns a clean scratch
    // directory, so verified base images can serve later manifests without
    // ever consulting or populating the persistent cache.
    for pkg_idx in 0..sysroot_count {
        if upstream_hits[pkg_idx] {
            continue;
        }
        let Some(fcu_pkg_id) = pkg_idx_to_fcu_id[pkg_idx] else {
            continue;
        };
        let _timer = crate::timings::phase("config.compile_base");
        let roots = collect_package_check_roots(&fcu, fcu_pkg_id);
        let rep = elaborate_and_check_fcu_with_executor(&fcu, &exec, &roots, effective_jobs);
        if !rep.has_errors() {
            let slot_key = compute_single_package_slot_key(
                pkg_idx,
                &graph,
                &pkg_file_digests[pkg_idx],
                &res_id_to_idx,
                &selected_pkg_digests,
                &sysroot_generation,
                requested_target,
                &build_ctx,
                lang_items_digest.as_ref(),
            )?;
            let obs = fcu.build_observations.observations_for_pkg(fcu_pkg_id);
            let obs_digest = Sha256::digest(&fcu::encode_build_observations(&obs));
            let cand_merkle = flimg_candidate_key(&slot_key, &obs_digest);
            selected_pkg_digests[pkg_idx] = cand_merkle;
            let pkg_def_base = pkg_def_base_for(graph.packages[pkg_idx].resolution_id);
            let mut builder = export_package_to_flimg_with_exec(
                &fcu,
                fcu_pkg_id,
                cand_merkle,
                &decl_to_def,
                pkg_def_base,
                true,
                Some(&exec),
            );
            if let Ok((obj_path, _)) = builder.write_content_addressed(&flimg_objects_dir) {
                let slot_cand_path = flimg_slot_candidate_path(&flimg_dir, &slot_key, &obs_digest);
                let _ = link_or_copy_atomic(&obj_path, &slot_cand_path);
            }
        }
    }

    // The initial probe uses slot keys for misses. Publish the resolve
    // index under the final observation-qualified keys the next probe sees.
    if let Some(encoded) = pending_resolve
        && !fcu
            .diags
            .sorted_diagnostics()
            .iter()
            .any(|d| d.severity == fcu::Severity::Error)
    {
        let digest = compute_upstream_resolve_key(&graph, &selected_pkg_digests, sysroot_count);
        let path = flimg_dir.join(format!("{}.flres", flurry_hash::hex_encode(&digest)));
        let _ = write_bytes_atomic(&path, &encoded);
    }

    // Elaborate & verify the configuration package (`package.fl` / `umbrella.fl`).
    let cfg_roots = collect_package_check_roots(&fcu, config_pkg_id);
    let _ = elaborate_and_check_fcu_with_executor(&fcu, &exec, &cfg_roots, effective_jobs);

    let sorted_diags = fcu.diags.sorted_diagnostics();
    let error_count = sorted_diags
        .iter()
        .filter(|d| d.severity == fcu::Severity::Error)
        .count();
    let diagnostics: Vec<String> = sorted_diags
        .iter()
        .map(|d| render_fcu_diagnostic(&fcu, &source_map, &diag_ctx, d))
        .collect();

    Ok(ConfigEvalSession {
        fcu,
        exec,
        config_pkg_id,
        error_count,
        diagnostics,
    })
}

fn discover_single_package_sources(pkg: &SourcePackage) -> Result<PackageSources, String> {
    let dummy_graph = FcuPackageGraph {
        versions: BTreeMap::new(),
        packages: vec![pkg.clone()],
        dependencies: Vec::new(),
        builtin_res_id: None,
        preludes: Vec::new(),
        sysroot_count: 1,
        sysroot_primary: None,
        package_features: BTreeMap::new(),
        package_build_modes: BTreeMap::new(),
        config_evaluations: 0,
        config_cache_hits: 0,
        config_early_cutoffs: 0,
    };
    let mut all = discover_and_hash_package_sources(&dummy_graph, 1)?;
    Ok(all.remove(0))
}

#[allow(dead_code)]
fn compute_package_merkle_keys(
    graph: &FcuPackageGraph,
    sources: &[PackageSources],
    target: &FcuTargetSpec,
    build_ctx: &FlimgBuildContext,
    lang_items_digest: Option<&[u8; 32]>,
) -> Result<Vec<[u8; 32]>, String> {
    let n = graph.packages.len();
    let mut keys = vec![[0u8; 32]; n];
    let res_id_to_idx: BTreeMap<u32, usize> = graph
        .packages
        .iter()
        .enumerate()
        .map(|(i, p)| (p.resolution_id, i))
        .collect();

    let mut sorted_features = target.features.clone();
    sorted_features.sort_by(|a, b| a.0.cmp(&b.0));
    let hash_target_features = |h: &mut Sha256| {
        h.update(&(sorted_features.len() as u32).to_le_bytes());
        for (k, v) in &sorted_features {
            hash_len_prefixed_bytes(h, k.as_bytes());
            h.update(&[u8::from(*v)]);
        }
    };

    // Stage 0 still exports handles from a shared sysroot declaration space.
    // Adding an item in a higher layer can relocate handles embedded in an
    // earlier layer even though the source dependency DAG has no reverse edge.
    // Keep these images in one generation until all such handles are relocated
    // when mounting. User packages retain their ordinary dependency keys.
    let mut generation = Sha256::new();
    generation.update(b"flurry-fcu-sysroot-generation-v1:");
    generation.update(&(graph.sysroot_count as u32).to_le_bytes());
    for (pkg, src) in graph.packages.iter().zip(sources).take(graph.sysroot_count) {
        hash_len_prefixed_bytes(&mut generation, pkg.name.as_bytes());
        generation.update(&pkg.identity.to_le_bytes());
        hash_build_context(
            &mut generation,
            target,
            build_ctx,
            Some(build_ctx.effective_mode_for(&pkg.name)),
            lang_items_digest,
        );
        hash_pkg_files(&mut generation, src);
    }
    let generation = generation.finalize();

    for idx in 0..n {
        let pkg = &graph.packages[idx];
        let mut h = Sha256::new();
        h.update(b"flurry-fcu-pkg-merkle-v7:");
        if idx < graph.sysroot_count {
            h.update(&generation);
        }
        hash_build_context(
            &mut h,
            target,
            build_ctx,
            Some(build_ctx.effective_mode_for(&pkg.name)),
            lang_items_digest,
        );
        hash_target_features(&mut h);
        hash_len_prefixed_bytes(&mut h, pkg.name.as_bytes());
        h.update(&pkg.identity.to_le_bytes());
        if let Some(version) = graph.versions.get(&pkg.name) {
            h.update(&[1u8]);
            hash_len_prefixed_bytes(&mut h, version.as_bytes());
        } else {
            h.update(&[0u8]);
        }

        hash_pkg_files(&mut h, &sources[idx]);
        let mut dep_entries: Vec<(&str, [u8; 32])> = Vec::new();
        for e in graph
            .dependencies
            .iter()
            .filter(|e| e.requester == pkg.resolution_id)
        {
            let Some(&prov_idx) = res_id_to_idx.get(&e.provider) else {
                return Err(format!(
                    "internal error: package '{}' depends on unknown provider id {}",
                    pkg.name, e.provider
                ));
            };
            if prov_idx >= idx {
                return Err(format!(
                    "internal error: non-topological dependency edge from '{}' (idx {}) to '{}' (idx {})",
                    pkg.name, idx, graph.packages[prov_idx].name, prov_idx
                ));
            }
            dep_entries.push((e.alias.as_str(), keys[prov_idx]));
        }
        dep_entries.sort_by_key(|(alias, _)| *alias);
        h.update(&(dep_entries.len() as u32).to_le_bytes());
        for (alias, dep_key) in dep_entries {
            hash_len_prefixed_bytes(&mut h, alias.as_bytes());
            h.update(&dep_key);
        }
        keys[idx] = h.finalize();
    }
    Ok(keys)
}

fn hash_pkg_files(h: &mut Sha256, src: &PackageSources) {
    fn hash_path(h: &mut Sha256, path: &Path) {
        h.update(&(path.iter().count() as u32).to_le_bytes());
        for part in path {
            hash_len_prefixed_bytes(h, part.as_encoded_bytes());
        }
    }

    h.update(b"flurry-fcu-package-sources-v2:");
    let dirs = vfs::module_directories(
        &src.directories,
        src.files.iter().map(|file| file.rel_path.as_path()),
    );
    h.update(&(dirs.len() as u32).to_le_bytes());
    for dir in dirs {
        hash_path(h, dir);
    }

    let mut files: Vec<_> = src.files.iter().collect();
    files.sort_by_key(|file| file.rel_path.as_path());
    h.update(&(files.len() as u32).to_le_bytes());
    for file in files {
        hash_path(h, &file.rel_path);
        h.update(&file.sha256);
    }
}

#[cfg(test)]
mod package_digest_tests {
    use super::*;

    #[test]
    fn directory_edits_respect_package_boundaries_and_explicit_files() {
        let work = crate::package_cache::IncrementalConfig {
            no_cache: true,
            ..Default::default()
        }
        .acquire_cache_dir();
        let root = work.join("src");
        let child = root.join("dep");
        fs::create_dir_all(&child).unwrap();
        let package = |resolution_id: u32, name: &str, entry: PathBuf| {
            fs::write(&entry, "pub fn value() -> u32 { 1u32 }").unwrap();
            SourcePackage {
                resolution_id,
                identity: resolution_id.into(),
                name: name.to_owned(),
                entry,
            }
        };
        let explicit = package(2, "single", root.join("single.fl"));
        let graph = FcuPackageGraph {
            packages: vec![
                package(0, "dep", child.join("lib.fl")),
                package(1, "app", root.join("main.fl")),
                explicit,
            ],
            versions: BTreeMap::new(),
            dependencies: Vec::new(),
            builtin_res_id: None,
            preludes: Vec::new(),
            sysroot_count: 0,
            sysroot_primary: None,
            package_features: BTreeMap::new(),
            package_build_modes: BTreeMap::new(),
            config_evaluations: 0,
            config_cache_hits: 0,
            config_early_cutoffs: 0,
        };
        let digests = |jobs| {
            let sources = discover_and_hash_package_sources(&graph, jobs).unwrap();
            sources
                .iter()
                .map(hash_pkg_files_digest)
                .collect::<Vec<_>>()
        };
        let original = digests(1);
        fs::create_dir_all(child.join("empty")).unwrap();
        fs::create_dir_all(root.join("scripts/ignored")).unwrap();
        let edited = digests(4);
        assert_ne!(edited[0], original[0]);
        assert_eq!(edited[1..], original[1..]);
        fs::create_dir(root.join("visible")).unwrap();
        let parent = digests(1);
        assert_eq!(parent[0], edited[0]);
        assert_ne!(parent[1], edited[1]);
        assert_eq!(parent[2], edited[2]);
        fs::remove_dir(root.join("visible")).unwrap();
        fs::remove_dir(child.join("empty")).unwrap();
        assert_eq!(digests(4), original);
    }
}

fn compute_upstream_resolve_key(
    graph: &FcuPackageGraph,
    merkles: &[[u8; 32]],
    upstream_count: usize,
) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(b"flurry-fcu-resolve-base-v1:");
    h.update(&FLIMG_COMPILER_ABI_HASH.to_le_bytes());
    h.update(&(upstream_count as u32).to_le_bytes());
    for i in 0..upstream_count {
        h.update(&graph.packages[i].resolution_id.to_le_bytes());
        h.update(graph.packages[i].name.as_bytes());
        h.update(&[0u8]);
        h.update(&merkles[i]);
    }
    for &p in &graph.preludes {
        h.update(&p.to_le_bytes());
    }
    h.finalize()
}

#[allow(dead_code)]
fn flimg_merkle_path(flimg_dir: &Path, merkle: &[u8; 32]) -> PathBuf {
    flimg_dir.join(format!("{}.flimg", flurry_hash::hex_encode(merkle)))
}

fn derive_module_path(rel_path: &Path, is_pkg_root: bool) -> Vec<String> {
    if is_pkg_root {
        return Vec::new();
    }
    let mut segs: Vec<String> = Vec::new();
    let components: Vec<&std::ffi::OsStr> = rel_path.iter().collect();
    for (i, comp) in components.iter().enumerate() {
        let s = comp.to_string_lossy();
        if i + 1 == components.len() {
            let stem = s.strip_suffix(".fl").unwrap_or(&s);
            if stem != "mod" && stem != "lib" && stem != "main" && !stem.is_empty() {
                segs.push(stem.to_string());
            }
        } else if !s.is_empty() && s != "." {
            segs.push(s.to_string());
        }
    }
    segs
}

fn count_package_summaries(fcu: &Fcu, pkg: PackageId) -> usize {
    let mut count = 0usize;
    for raw in 0..fcu.decls.decl_count() {
        let decl = DeclId(raw);
        if fcu.decls.meta(decl).is_some_and(|m| m.pkg == pkg)
            && fcu
                .decls
                .verify_summaries
                .get(raw)
                .is_some_and(|sid| !sid.is_none())
        {
            count += 1;
        }
    }
    count
}

fn release_all_remaining_bodies(fcu: &Fcu) {
    let decl_count = fcu.decls.decl_count();
    for raw in 0..decl_count {
        let h = fcu.decls.bodies.get(raw);
        if h.is_live() {
            fcu.decls.bodies.set(raw, BodyIrHandle::DROPPED);
        }
    }
    fcu.body_store.release_except([]);
}

fn link_or_copy_atomic(src: &Path, dest: &Path) -> Result<(), String> {
    let parent = dest.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent).map_err(|e| format!("cannot create '{}': {e}", parent.display()))?;
    let tmp = parent.join(format!(
        ".flimg-link.tmp.{}.{}",
        std::process::id(),
        elapsed_nanos_salt()
    ));
    if fs::hard_link(src, &tmp).is_err() {
        fs::copy(src, &tmp).map_err(|e| {
            format!(
                "cannot copy flimg '{}' -> '{}': {e}",
                src.display(),
                tmp.display()
            )
        })?;
    }
    match fs::rename(&tmp, dest) {
        Ok(()) => Ok(()),
        Err(e) => {
            let _ = fs::remove_file(&tmp);
            if dest.exists() {
                Ok(())
            } else {
                Err(format!(
                    "cannot publish flimg '{}' -> '{}': {e}",
                    tmp.display(),
                    dest.display()
                ))
            }
        }
    }
}

fn write_bytes_atomic(dest: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = dest.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent).map_err(|e| format!("cannot create '{}': {e}", parent.display()))?;
    let tmp = parent.join(format!(
        ".flres.tmp.{}.{}",
        std::process::id(),
        elapsed_nanos_salt()
    ));
    fs::write(&tmp, bytes).map_err(|e| format!("cannot write '{}': {e}", tmp.display()))?;
    match fs::rename(&tmp, dest) {
        Ok(()) => Ok(()),
        Err(e) => {
            let _ = fs::remove_file(&tmp);
            if dest.exists() {
                Ok(())
            } else {
                Err(format!("cannot publish '{}': {e}", dest.display()))
            }
        }
    }
}

fn elapsed_nanos_salt() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(1);
    COUNTER.fetch_add(1, Ordering::Relaxed)
}

#[inline]
fn elapsed_ms(start: Instant) -> f64 {
    start.elapsed().as_secs_f64() * 1000.0
}

fn read_proc_mem_kib() -> (u64, u64) {
    let Ok(status) = fs::read_to_string("/proc/self/status") else {
        return (0, 0);
    };
    let mut hwm = 0u64;
    let mut rss = 0u64;
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("VmHWM:") {
            hwm = parse_kib_field(rest);
        } else if let Some(rest) = line.strip_prefix("VmRSS:") {
            rss = parse_kib_field(rest);
        }
    }
    (hwm, rss)
}

fn parse_kib_field(s: &str) -> u64 {
    s.split_whitespace()
        .next()
        .and_then(|tok| tok.parse::<u64>().ok())
        .unwrap_or(0)
}

/// Write already-rendered ariadne FCU diagnostics directly to stderr and mark the CLI run as
/// having emitted diagnostics so `main.rs` does not prepend a redundant `luna: error:` wrapper.
pub fn emit_fcu_diagnostics_to_stderr(diagnostics: &[String]) {
    use std::io::Write as _;
    if diagnostics.is_empty() {
        return;
    }
    let mut stderr = std::io::stderr().lock();
    for d in diagnostics {
        let _ = stderr.write_all(d.as_bytes());
        if !d.ends_with('\n') {
            let _ = stderr.write_all(b"\n");
        }
    }
    let _ = stderr.flush();
    crate::diagnostic_render::mark_emitted_diagnostic();
}

fn fcu_span_to_rustc_span(
    source_map: &rustc_span::source_map::SourceMap,
    span: fcu::SourceSpan,
) -> Option<rustc_span::Span> {
    if span == fcu::SourceSpan::DUMMY || span.start > span.end || (span.start == 0 && span.end == 0)
    {
        return None;
    }
    let fits = source_map.files().iter().any(|sf| {
        sf.src.as_ref().is_some_and(|src| {
            let start = sf.start_pos.0;
            let end = start.saturating_add(src.len() as u32);
            start <= span.start && span.end <= end
        })
    });
    if !fits {
        return None;
    }
    Some(rustc_span::Span::new(
        rustc_span::BytePos(span.start),
        rustc_span::BytePos(span.end),
    ))
}

fn rustc_span_to_file_offsets(
    source_map: &rustc_span::source_map::SourceMap,
    span: rustc_span::Span,
) -> Option<(PathBuf, usize, usize)> {
    if span == rustc_span::DUMMY_SP {
        return None;
    }
    let lo = span.lo().0;
    let hi = span.hi().0;
    for sf in source_map.files().iter() {
        let Some(src) = sf.src.as_deref() else {
            continue;
        };
        let sf_start = sf.start_pos.0;
        let sf_end = sf_start.saturating_add(src.len() as u32);
        if lo >= sf_start && lo <= sf_end {
            let path = match &sf.name {
                rustc_span::FileName::Real(rustc_span::RealFileName::LocalPath(p)) => p.clone(),
                _ => continue,
            };
            let rel_lo = (lo - sf_start) as usize;
            let rel_hi = (hi.clamp(lo, sf_end) - sf_start) as usize;
            return Some((path, rel_lo, rel_hi));
        }
    }
    None
}

fn extract_structured_frontend_diagnostics(
    source_map: &rustc_span::source_map::SourceMap,
    diag_ctx: &diagnostic::DiagnosticContext<'_>,
) -> Vec<FcuLspDiagnostic> {
    let mut out = Vec::new();
    for d in diag_ctx.diagnostics().iter() {
        let primary = d
            .primary_span
            .or_else(|| d.labels.first().map(|l| l.span))
            .unwrap_or(rustc_span::DUMMY_SP);
        let (file, lo, hi) = rustc_span_to_file_offsets(source_map, primary)
            .map(|(p, l, h)| (Some(p), l, h))
            .unwrap_or((None, 0, 0));
        let severity = match d.level {
            diagnostic::Level::Error => 1,
            diagnostic::Level::Warning => 2,
            diagnostic::Level::Note => 3,
            diagnostic::Level::Help => 4,
        };
        let code_prefix = match d.level {
            diagnostic::Level::Warning => "W",
            _ => "E",
        };
        let mut message = d.message.clone();
        for note in &d.notes {
            message.push_str(&format!("\nnote: {note}"));
        }
        for help in &d.helps {
            message.push_str(&format!("\nhelp: {help}"));
        }
        let mut related = Vec::new();
        for lbl in &d.labels {
            if lbl.span != primary
                && let Some((lf, llo, lhi)) = rustc_span_to_file_offsets(source_map, lbl.span)
            {
                related.push(FcuLspRelated {
                    file: lf,
                    lo: llo,
                    hi: lhi,
                    message: lbl.message.clone(),
                });
            }
        }
        out.push(FcuLspDiagnostic {
            file,
            lo,
            hi,
            severity,
            code: d.code.map(|c| format!("{code_prefix}{c:04}")),
            message,
            related,
        });
    }
    out
}

fn extract_structured_fcu_diagnostics(
    fcu: &Fcu,
    source_map: &rustc_span::source_map::SourceMap,
    sorted_diags: &[fcu::Diagnostic],
) -> Vec<FcuLspDiagnostic> {
    let mut out = Vec::with_capacity(sorted_diags.len());
    for d in sorted_diags {
        let severity = match d.severity {
            fcu::Severity::Error => 1,
            fcu::Severity::Warning => 2,
            fcu::Severity::Note => 3,
        };
        let code_prefix = match d.severity {
            fcu::Severity::Warning => "W",
            _ => "E",
        };
        let primary = fcu_span_to_rustc_span(source_map, d.span)
            .and_then(|sp| rustc_span_to_file_offsets(source_map, sp));
        let (file, lo, hi) = if let Some((p, l, h)) = primary {
            (Some(p), l, h)
        } else {
            let resolved_decl = if d.unit.kind == fcu::AnalUnitKind::OpenInstance {
                fcu.open_instances
                    .key(fcu::OpenInstanceId(d.unit.id))
                    .map(|k| k.owner)
                    .unwrap_or(DeclId(d.unit.id))
            } else {
                DeclId(d.unit.id)
            };
            let fallback_file = fcu
                .cold_meta
                .reflection_span(resolved_decl)
                .and_then(|(_, sp)| fcu.cold_meta.lookup_file_and_line(sp.start))
                .or_else(|| {
                    fcu.decls
                        .cold_diag
                        .get(resolved_decl.0)
                        .and_then(|cd| fcu.cold_meta.lookup_file_and_line(cd.span.start))
                })
                .map(|(f, _)| PathBuf::from(f));
            (fallback_file, 0, 0)
        };
        let mut message = d.message.clone();
        let mut related = Vec::new();
        for note in &d.notes {
            if let Some(sp) = fcu_span_to_rustc_span(source_map, note.span)
                && let Some((nf, nlo, nhi)) = rustc_span_to_file_offsets(source_map, sp)
            {
                related.push(FcuLspRelated {
                    file: nf,
                    lo: nlo,
                    hi: nhi,
                    message: note.message.clone(),
                });
            } else {
                message.push_str(&format!("\nnote: {}", note.message));
            }
        }
        out.push(FcuLspDiagnostic {
            file,
            lo,
            hi,
            severity,
            code: d.code.map(|c| format!("{code_prefix}{c:04}")),
            message,
            related,
        });
    }
    out
}

fn render_fcu_diagnostic(
    fcu: &Fcu,
    source_map: &rustc_span::source_map::SourceMap,
    diag_ctx: &diagnostic::DiagnosticContext<'_>,
    d: &fcu::Diagnostic,
) -> String {
    let level = match d.severity {
        fcu::Severity::Error => diagnostic::Level::Error,
        fcu::Severity::Warning => diagnostic::Level::Warning,
        fcu::Severity::Note => diagnostic::Level::Note,
    };
    let mut builder = diagnostic::DiagnosticBuilder::new(level, d.message.clone());
    if let Some(code) = d.code {
        builder = builder.with_code(code);
    }
    let inline_label = d
        .message
        .split_once(": ")
        .map_or(d.message.as_str(), |(_, rest)| rest)
        .to_string();
    if let Some(primary) = fcu_span_to_rustc_span(source_map, d.span) {
        builder = builder.with_primary_label(primary, inline_label);
    } else {
        // Fallback: attach declaration path context if no valid source span is available.
        let resolved_decl = if d.unit.kind == fcu::AnalUnitKind::OpenInstance {
            fcu.open_instances
                .key(fcu::OpenInstanceId(d.unit.id))
                .map(|k| k.owner)
                .unwrap_or(DeclId(d.unit.id))
        } else {
            DeclId(d.unit.id)
        };
        if let Some(decl_path) = fcu.cold_meta.decl_path(resolved_decl) {
            builder = builder.with_note(format!("in `{decl_path}`"));
        }
    }
    for note in &d.notes {
        if let Some(note_span) = fcu_span_to_rustc_span(source_map, note.span) {
            builder = builder.with_note_label(note_span, note.message.clone());
        } else {
            builder = builder.with_note(note.message.clone());
        }
    }
    diag_ctx.render_to_string(&builder.build())
}

fn scripts_exclusion(package_entry: &Path) -> Option<PathBuf> {
    let file_name = package_entry.file_name().and_then(|n| n.to_str())?;
    if !matches!(file_name, "main.fl" | "lib.fl") {
        return None;
    }
    let dir = package_entry
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let direct = dir.join("scripts");
    if direct.is_dir() {
        return fs::canonicalize(direct).ok();
    }
    if dir.file_name().and_then(|n| n.to_str()) == Some("src")
        && let Some(parent) = dir.parent()
    {
        let sibling = parent.join("scripts");
        if sibling.is_dir() {
            return fs::canonicalize(sibling).ok();
        }
    }
    None
}

#[cfg(test)]
mod frontend_schedule_tests {
    use super::*;

    #[test]
    fn hir_workers_preserve_item_order_and_global_spans() {
        use rustc_span::{FileName, SourceMap, source_map::FilePathMapping};
        let map = SourceMap::new(FilePathMapping::empty());
        let diag = diagnostic::DiagnosticContext::new_silent(&map);
        map.new_source_file(FileName::Custom("prefix".into()), " ".repeat(65536));
        let mut vfs = vfs::Vfs::new("app", "/app".into());
        for (path, source) in [
            ("lib.fl", "pub struct First {}"),
            ("other.fl", "pub struct Second {}"),
        ] {
            let file = map.new_source_file(FileName::Custom(path.into()), source.into());
            let id = vfs.add_file(path.into(), file);
            if path == "lib.fl" {
                vfs.selected_root = Some(id);
            }
        }
        let tree = resolve::build_module_tree(&map, &diag, &mut vfs);
        assert!(tree.errors.is_empty(), "{:?}", tree.errors);
        assert!(!diag.has_errors(), "{:?}", diag.diagnostics());
        let work: Vec<_> = vfs
            .files()
            .map(|(id, entry)| HirWork {
                ast: vfs.get_ast(id).unwrap(),
                file: id,
                scope: tree.file_scopes[&id],
                source: FrontendSource::from_file(&entry.source_file),
                path: &entry.rel_path,
                is_root: vfs.selected_root == Some(id),
            })
            .collect();
        let results =
            parallel_map_ordered(&work, 2, |item| item.lower_in_worker(&tree).ok_or(())).unwrap();
        let items = |package: &hir::HirPackageBox| {
            package
                .package()
                .owners()
                .filter_map(|(owner, _)| {
                    let item = package.package().item(owner)?;
                    Some((item.ident.name, item.span))
                })
                .collect::<Vec<_>>()
        };
        for (item, (package, diagnostics)) in work.iter().zip(results) {
            assert!(diagnostics.is_empty(), "{diagnostics:?}");
            let serial = item.lower(&tree, &diag);
            assert!(!items(&serial).is_empty());
            assert_eq!(items(&package), items(&serial));
        }
    }

    #[test]
    fn mono_workers_reuse_lanes_and_publish_first_error_in_input_order() {
        use std::sync::{
            Barrier,
            atomic::{AtomicUsize, Ordering},
        };
        let fcu = Fcu::new(2);
        let mut pt = PerThread::new(&fcu, ThreadId::MAIN);
        let rendezvous = Barrier::new(2);
        let visited = AtomicUsize::new(0);
        let lower = |pt: &mut PerThread<'_>, key: MonoKey| -> Result<Option<IirUnit>, String> {
            visited.fetch_add(1, Ordering::Relaxed);
            assert!(pt.tid.0 < 2);
            if key.decl.0 < 2 {
                rendezvous.wait();
                return Err(key.decl.0.to_string());
            }
            Ok(None)
        };
        std::thread::scope(|scope| {
            let mut workers = Vec::new();
            let keys = |range: std::ops::Range<u32>| {
                range.map(|id| MonoKey::monomorphic(DeclId(id))).collect()
            };
            let result = lower_mono_wave(
                scope,
                &mut workers,
                &mut pt,
                keys(0..12),
                &lower,
                |_| unreachable!(),
            );
            assert_eq!(result.unwrap_err(), "0");
            assert_eq!(visited.load(Ordering::Relaxed), 2);
            for _ in 0..2 {
                lower_mono_wave(
                    scope,
                    &mut workers,
                    &mut pt,
                    keys(2..12),
                    &lower,
                    |_| unreachable!(),
                )
                .unwrap();
                assert_eq!(workers.len(), 1);
            }
            assert_eq!(visited.load(Ordering::Relaxed), 22);
        });
    }
}

#[cfg(test)]
mod depth_cache_tests {
    use super::*;

    #[test]
    fn memoized_term_nesting_depth_handles_shared_dag_and_deep_chain() {
        let pool = semantic_pool::SemanticPool::new();
        let mut cache = fcu_iir::FxHashMap::default();

        // Build a 32-level binary tuple DAG: T_0 = i32, T_{k+1} = (T_k, T_k).
        // Without memoization this has 2^32 paths; with memoization it completes in 33 nodes.
        let mut dag = TermId::I32;
        for _ in 0..32 {
            dag = pool.intern_term(ThreadId::MAIN, &semantic_pool::TermKey::Tuple(&[dag, dag]));
        }
        assert_eq!(term_nesting_depth(&pool, dag, 49, &mut cache), 33);
        // Smaller budget query reuses cached Exact depth clamped to limit + 1.
        assert_eq!(term_nesting_depth(&pool, dag, 10, &mut cache), 11);

        // Deep chain exceeding budget returns limit + 1 = 50 and upgrades cleanly if queried deeper.
        let mut chain = TermId::I32;
        for _ in 0..60 {
            chain = pool.intern_term(ThreadId::MAIN, &semantic_pool::TermKey::Pointer(chain));
        }
        assert_eq!(term_nesting_depth(&pool, chain, 20, &mut cache), 21);
        assert_eq!(term_nesting_depth(&pool, chain, 49, &mut cache), 50);
        assert_eq!(term_nesting_depth(&pool, chain, 70, &mut cache), 61);
    }
}
