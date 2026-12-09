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
//!    directly via zero-copy `fcu::MappedFlimg::open_and_bind_with_base` (`fcu_elab::mount_upstream_flimg`),
//!    skipping upstream parsing, HIR lowering, elaboration, AND verification; lowers ONLY the
//!    dirty leaf package; runs `fcu_elab::elaborate_and_check_fcu_with_executor` with
//!    `check_mode = true` (streaming `BodyIr` drop); and releases all remaining in-flight `BodyIr`
//!    memory (`BodyIrBudget::in_flight_bytes() == 0`).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use diagnostic::FlurryError;
use fcu::{BodyIrHandle, DeclId, Fcu, FcuConfig, PackageId};
use fcu_elab::{
    FLIMG_COMPILER_ABI_HASH, FcuElabExecutor, HirFileInput, IngestReport, PackageInput,
    PackageSource, collect_package_check_roots, default_package_flags,
    elaborate_and_check_fcu_with_executor, export_package_to_flimg, ingest_packages_into,
    mount_upstream_flimg,
};
use flurry_hash::Sha256;
use interface::{CompilerConfig, CompilerInstance, Session};

use crate::frontend::{discover_sources_excluding, sysroot_package_may_depend_on};
use crate::package_cache::parallel_map_ordered;
use crate::packages::SourcePackage;
use crate::pkg::manifest::{ResolveOptions, resolve_graph_for_input};

/// Layered sysroot package order matching `frontend::sysroot_package_may_depend_on`:
/// `{builtin, meta, attrs}` core SCC -> `build` -> `std` -> `verification`.
const CANONICAL_SYSROOT_ORDER: [&str; 6] =
    ["builtin", "meta", "attrs", "build", "std", "verification"];

const CORE_SCC_NAMES: [&str; 3] = ["builtin", "meta", "attrs"];

/// Exact telemetry, phase timings, `.flimg` cache stats, and memory report returned by
/// [`check_path_fcu`].
#[derive(Clone, Debug)]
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
}

impl FcuCheckReport {
    pub fn has_errors(&self) -> bool {
        self.error_count > 0
    }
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
    let t_total = Instant::now();
    let effective_jobs = jobs.clamp(1, fcu::MAX_THREADS);

    if !intrinsic::sysroot::Sysroot::is_valid_minimal_dir(sysroot) {
        return Err(format!(
            "invalid sysroot '{}': expected a directory containing builtin/",
            sysroot.display()
        ));
    }

    let flimg_dir = cache_dir.join("flimg");
    let flimg_objects_dir = flimg_dir.join("objects");
    fs::create_dir_all(&flimg_objects_dir).map_err(|e| {
        format!(
            "cannot create flimg cache directory '{}': {e}",
            flimg_objects_dir.display()
        )
    })?;

    // ── Phase 1: Discover package DAG, source files, and content-addressed Merkle keys ──
    let t_disc = Instant::now();
    let graph = discover_fcu_package_graph(entry, sysroot)?;
    let pkg_sources = discover_and_hash_package_sources(&graph, effective_jobs)?;
    let pkg_merkles = compute_package_merkle_keys(&graph, &pkg_sources);
    let upstream_count = graph.packages.len().saturating_sub(1);
    let primary_idx = upstream_count;
    let upstream_resolve_key = compute_upstream_resolve_key(&graph, &pkg_merkles, upstream_count);
    let discover_ms = elapsed_ms(t_disc);

    // Check which upstream packages already have immutable `.flimg` images on disk.
    let mut upstream_flimg_paths: Vec<Option<PathBuf>> = Vec::with_capacity(upstream_count);
    for idx in 0..upstream_count {
        let p = flimg_merkle_path(&flimg_dir, &pkg_merkles[idx]);
        if p.is_file() {
            upstream_flimg_paths.push(Some(p));
        } else {
            upstream_flimg_paths.push(None);
        }
    }
    let all_upstream_flimg_hit = upstream_flimg_paths.iter().all(|p| p.is_some());

    // Check cached upstream `resolve::PackageSetBase` (`.flres`).
    let flres_path = flimg_dir.join(format!(
        "{}.flres",
        flurry_hash::hex_encode(&upstream_resolve_key)
    ));
    let cached_resolve_base = if all_upstream_flimg_hit && flres_path.is_file() {
        fs::read(&flres_path)
            .ok()
            .and_then(|bytes| resolve::decode_package_set_base(&bytes).ok())
            .filter(|base| {
                base.upstream_ids.len() == upstream_count
                    && base
                        .upstream_ids
                        .iter()
                        .enumerate()
                        .all(|(i, &id)| id == graph.packages[i].resolution_id)
            })
    } else {
        None
    };
    let warm_resolve_hit = cached_resolve_base.is_some();

    // ── Phase 2: Front-End Lex + Builtin-Macro Expand + Parse ───────────────────────────
    let t_parse = Instant::now();
    let cwd =
        std::env::current_dir().map_err(|e| format!("cannot determine current directory: {e}"))?;
    let session = Session::new(CompilerConfig::new("fcu-check", cwd));
    // Reserve BytePos(0)..BytePos(1) so zero-width spans at byte 0 never collide with DUMMY_SP.
    let _ = session
        .source_map
        .new_source_file(rustc_span::FileName::Custom("dummy".into()), " ".into());
    let instance = CompilerInstance::new(&session);

    let parse_start_idx = if warm_resolve_hit { primary_idx } else { 0 };
    let mut vfs_inputs: Vec<(u32, vfs::Vfs)> =
        Vec::with_capacity(graph.packages.len() - parse_start_idx);
    let mut upstream_source_end_pos = 0u32;

    for pkg_idx in parse_start_idx..graph.packages.len() {
        let pkg = &graph.packages[pkg_idx];
        let src_info = &pkg_sources[pkg_idx];
        let mut vfs = vfs::Vfs::new(&pkg.name, src_info.directory.clone());

        for (file_i, file_rec) in src_info.files.iter().enumerate() {
            let sf = session.source_map.new_source_file(
                rustc_span::FileName::Real(rustc_span::RealFileName::LocalPath(
                    file_rec.full_path.clone(),
                )),
                file_rec.text.to_string(),
            );
            let fid = vfs.add_file(file_rec.rel_path.clone(), sf);
            if file_i == 0 {
                vfs.selected_root = Some(fid);
            }
        }
        vfs.source_directories = src_info.directories.clone();

        if pkg_idx < upstream_count {
            upstream_source_end_pos = session.source_map.files().last().map_or(0, |f| {
                f.start_pos
                    .0
                    .saturating_add(f.src.as_deref().map_or(0, |s| s.len() as u32))
            });
        }
        vfs_inputs.push((pkg.resolution_id, vfs));
    }

    // Parallel per-file builtin-macro expansion & parsing across `effective_jobs` threads.
    struct ParseWork {
        vfs_slot: usize,
        file_id: vfs::FileId,
        file_name: rustc_span::FileName,
        src: Arc<str>,
        target_start_pos: rustc_span::BytePos,
    }
    let mut parse_work = Vec::new();
    for (vfs_slot, (_, vfs)) in vfs_inputs.iter().enumerate() {
        for (file_id, entry) in vfs.files() {
            let Some(src) = entry.source_file.src.as_deref() else {
                continue;
            };
            parse_work.push(ParseWork {
                vfs_slot,
                file_id,
                file_name: entry.source_file.name.clone(),
                src: Arc::from(src.as_str()),
                target_start_pos: entry.source_file.start_pos,
            });
        }
    }

    let parsed_results =
        parallel_map_ordered(&parse_work, effective_jobs, |item| -> Result<_, ()> {
            let local_sm = rustc_span::source_map::SourceMap::new(
                rustc_span::source_map::FilePathMapping::empty(),
            );
            let _ =
                local_sm.new_source_file(rustc_span::FileName::Custom("dummy".into()), " ".into());
            let local_sf = local_sm.new_source_file(item.file_name.clone(), item.src.to_string());
            let local_diag = diagnostic::DiagnosticContext::new(&local_sm);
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

    for (work, maybe_ast) in parse_work.into_iter().zip(parsed_results) {
        if let Some(mut ast) = maybe_ast {
            ast.rebase(work.target_start_pos);
            vfs_inputs[work.vfs_slot].1.set_ast(work.file_id, ast);
        } else {
            // Sequential fallback with full diagnostics on error or builtin macro expansion.
            let sf = vfs_inputs[work.vfs_slot]
                .1
                .file(work.file_id)
                .source_file
                .clone();
            let mut budget = macro_expander::MacroBudget::default();
            let (expanded, lex_errors) = macro_expander::expand_source_file(
                &session.source_map,
                &sf,
                &mut budget,
            )
            .map_err(|err| {
                err.emit(&instance.diag_ctx, sf.start_pos);
                crate::diagnostic_render::failure_summary(&instance.diag_ctx, "macro expansion")
            })?;
            for err in &lex_errors {
                err.emit(&instance.diag_ctx, sf.start_pos);
            }
            if instance.diag_ctx.has_errors() {
                return Err(crate::diagnostic_render::failure_summary(
                    &instance.diag_ctx,
                    "lexing",
                ));
            }
            let mut parser = parse::parser::Parser::new(
                &session.source_map,
                expanded.tokens,
                expanded.symbols,
                expanded.start_pos,
            );
            parser.parse(&instance.diag_ctx);
            if instance.diag_ctx.has_errors() {
                return Err(crate::diagnostic_render::failure_summary(
                    &instance.diag_ctx,
                    "parsing",
                ));
            }
            let ast = parser.finalize();
            ast.validate_structure().map_err(|e| e.to_string())?;
            vfs_inputs[work.vfs_slot].1.set_ast(work.file_id, ast);
        }
    }
    let frontend_parse_ms = elapsed_ms(t_parse);

    // ── Phase 3: Early Name Resolution (`resolve`) ──────────────────────────────────────
    let t_resolve = Instant::now();
    let mut vfs_refs: Vec<(u32, &mut vfs::Vfs)> =
        vfs_inputs.iter_mut().map(|(id, vfs)| (*id, vfs)).collect();

    let resolved = if let Some(base) = cached_resolve_base {
        resolve::extend_package_set_with_downstream(
            base,
            &session.source_map,
            &instance.diag_ctx,
            &mut vfs_refs,
            &graph.dependencies,
            graph.builtin_res_id,
            &graph.preludes,
        )
        .map_err(|e| {
            e.emit(&instance.diag_ctx, rustc_span::BytePos(0));
            crate::diagnostic_render::failure_summary(&instance.diag_ctx, "package resolution")
        })?
    } else if upstream_count > 0 {
        let upstream_edges: Vec<resolve::DependencyEdge> = graph
            .dependencies
            .iter()
            .filter(|e| e.requester < upstream_count as u32 && e.provider < upstream_count as u32)
            .cloned()
            .collect();
        let base = resolve::build_package_set_base(
            &session.source_map,
            &instance.diag_ctx,
            &mut vfs_refs[..upstream_count],
            &upstream_edges,
            graph.builtin_res_id,
            &graph.preludes,
            upstream_source_end_pos,
        )
        .map_err(|e| {
            e.emit(&instance.diag_ctx, rustc_span::BytePos(0));
            crate::diagnostic_render::failure_summary(&instance.diag_ctx, "package resolution")
        })?;
        if base.tree.errors.is_empty() && !instance.diag_ctx.has_errors() {
            let encoded = resolve::encode_package_set_base(&base);
            let _ = write_bytes_atomic(&flres_path, &encoded);
        }
        resolve::extend_package_set_with_downstream(
            base,
            &session.source_map,
            &instance.diag_ctx,
            &mut vfs_refs[upstream_count..],
            &graph.dependencies,
            graph.builtin_res_id,
            &graph.preludes,
        )
        .map_err(|e| {
            e.emit(&instance.diag_ctx, rustc_span::BytePos(0));
            crate::diagnostic_render::failure_summary(&instance.diag_ctx, "package resolution")
        })?
    } else {
        resolve::build_package_set_with_preludes(
            &session.source_map,
            &instance.diag_ctx,
            &mut vfs_refs,
            &graph.dependencies,
            graph.builtin_res_id,
            &graph.preludes,
        )
        .map_err(|e| {
            e.emit(&instance.diag_ctx, rustc_span::BytePos(0));
            crate::diagnostic_render::failure_summary(&instance.diag_ctx, "package resolution")
        })?
    };

    for error in &resolved.tree.errors {
        error.emit(&instance.diag_ctx, rustc_span::BytePos(0));
    }
    if instance.diag_ctx.has_errors() {
        return Err(crate::diagnostic_render::failure_summary(
            &instance.diag_ctx,
            "package resolution",
        ));
    }
    let frontend_resolve_ms = elapsed_ms(t_resolve);

    // ── Phase 4: Per-File AST -> HIR Lowering (ONLY for uncached/dirty packages!) ───────
    // Zero whole-world `hir::Package` merge: every file lowers into its own `HirPackageBox`!
    let t_hir = Instant::now();
    struct LoweredFile {
        file_path: String,
        module_path: Vec<String>,
        is_pkg_root: bool,
        hir_box: middle::HirPackageBox,
    }
    struct LoweredPackage {
        pkg_idx: usize,
        files: Vec<LoweredFile>,
    }

    let mut lowered_packages: Vec<LoweredPackage> = Vec::new();
    for pkg_idx in 0..graph.packages.len() {
        let is_upstream_hit = pkg_idx < upstream_count && upstream_flimg_paths[pkg_idx].is_some();
        if is_upstream_hit {
            // Skip HIR lowering completely for upstream `.flimg` hits!
            continue;
        }
        let vfs_slot = pkg_idx - parse_start_idx;
        let (res_id, vfs) = &vfs_inputs[vfs_slot];
        let file_offset = resolved.file_offsets[res_id];
        let selected_root = vfs.selected_root;
        let mut lowered_files = Vec::new();

        let mut file_entries: Vec<(vfs::FileId, PathBuf)> = vfs
            .files()
            .map(|(fid, entry)| (fid, entry.rel_path.clone()))
            .collect();
        file_entries.sort_by(|a, b| a.1.cmp(&b.1));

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

            let sm_ref = &session.source_map;
            let diag_ref = &instance.diag_ctx;
            let tree_ref = &resolved.tree;
            let hir_box = middle::HirPackageBox::new(|arena| {
                let mut hir_pkg = hir::Package::new();
                let mut resolver = resolve::Resolver::new(tree_ref);
                ast_lowering::lower_to_hir(
                    ast,
                    global_fid,
                    arena,
                    sm_ref,
                    diag_ref,
                    &mut hir_pkg,
                    &mut resolver,
                    file_scope,
                );
                hir_pkg
            });
            lowered_files.push(LoweredFile {
                file_path,
                module_path,
                is_pkg_root,
                hir_box,
            });
        }

        if instance.diag_ctx.has_errors() {
            return Err(crate::diagnostic_render::failure_summary(
                &instance.diag_ctx,
                "HIR lowering",
            ));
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
        target_pointer_bits: usize::BITS,
        ..FcuConfig::default()
    });
    let mut ingest_report = IngestReport::default();
    let mut pkg_idx_to_fcu_id: Vec<Option<PackageId>> = vec![None; graph.packages.len()];
    let mut mounted_flimg_packages = Vec::new();
    let mut compiled_source_packages = Vec::new();

    // First mount all upstream `.flimg` hits in topological order via zero-copy `open_and_bind_with_base`!
    for pkg_idx in 0..upstream_count {
        if let Some(flimg_path) = &upstream_flimg_paths[pkg_idx] {
            let pkg = &graph.packages[pkg_idx];
            let flags = default_package_flags(&pkg.name, false, true);
            let fcu_pkg_id = mount_upstream_flimg(
                &mut fcu,
                &pkg.name,
                pkg.identity,
                flags,
                pkg_merkles[pkg_idx],
                flimg_path,
                &mut ingest_report,
            )
            .map_err(|e| {
                format!(
                    "failed to mount upstream .flimg '{}' for package '{}': {e}",
                    flimg_path.display(),
                    pkg.name
                )
            })?;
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
                merkle_key: pkg_merkles[lp.pkg_idx],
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
    // Drop per-file `hir::Package` arenas immediately — `Fcu::hir` now holds compact `OwnedFileHir`!
    drop(lowered_packages);
    let ingest_and_mount_ms = elapsed_ms(t_ingest);

    // Invert `def_to_decl` for `.flimg` export provenance (`DeclId -> (def_pkg, def_index)`).
    let mut decl_to_def: HashMap<DeclId, (u32, u32)> = HashMap::new();
    for (&def_id, &decl_id) in &ingest_report.def_to_decl {
        decl_to_def.insert(decl_id, def_id);
    }

    // ── Phase 6: Demand-Driven Parallel `fcu_elab` + `fcu_verify` (`check_mode = true`) ──
    // And atomic `.flimg` emission for every freshly verified upstream package!
    let t_elab = Instant::now();
    let exec = FcuElabExecutor::new(true);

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
        if upstream_flimg_paths[pkg_idx].is_some() {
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
        // if this upstream package verified cleanly!
        if !rep.has_errors() {
            let t_w = Instant::now();
            let mut builder =
                export_package_to_flimg(&fcu, fcu_pkg_id, pkg_merkles[pkg_idx], &decl_to_def);
            let (obj_path, _digest) = builder
                .write_content_addressed(&flimg_objects_dir)
                .map_err(|e| {
                    format!(
                        "failed to write .flimg for upstream package '{}': {e}",
                        graph.packages[pkg_idx].name
                    )
                })?;
            let merkle_path = flimg_merkle_path(&flimg_dir, &pkg_merkles[pkg_idx]);
            link_or_copy_atomic(&obj_path, &merkle_path)?;
            written_flimg_paths.push(merkle_path);
            flimg_write_ms += elapsed_ms(t_w);
        }
    }

    // 6b. Elaborate & verify the primary package!
    let primary_fcu_id = pkg_idx_to_fcu_id[primary_idx]
        .ok_or_else(|| "primary package missing from FCU".to_string())?;
    let primary_roots = collect_package_check_roots(&fcu, primary_fcu_id);
    total_roots_scheduled += primary_roots.len();
    let primary_report =
        elaborate_and_check_fcu_with_executor(&fcu, &exec, &primary_roots, effective_jobs);
    for st in &primary_report.thread_stats {
        total_units_executed += st.units_executed;
        total_fast_hits += st.units_hit_fast;
    }

    let primary_summaries_published = count_package_summaries(&fcu, primary_fcu_id);
    let elab_and_verify_ms = (elapsed_ms(t_elab) - flimg_write_ms).max(0.0);

    // Capture streaming BodyIr telemetry before releasing remaining transparent bodies.
    let live_bodies_after_verify = fcu.body_store.live_count();
    let dropped_bodies_during_verify = fcu.body_store.dropped_count();

    // Release any remaining cached transparent/generic/comptime `BodyIr` handles now that
    // `check_path_fcu` is complete so `BodyIrBudget::in_flight_bytes() == 0`!
    release_all_remaining_bodies(&fcu);
    let dropped_bodies = fcu.body_store.dropped_count();
    let in_flight_body_bytes = fcu.body_store.in_flight_bytes();

    // Also compute OpenInstance reuse / hit rate from fast-path unit hits & interned instances.
    let open_instances_count = fcu.open_instances.len();
    let total_lookups = total_units_executed + total_fast_hits;
    let open_instance_hit_rate = if total_lookups > 0 {
        (total_fast_hits as f64) / (total_lookups as f64)
    } else {
        0.0
    };

    let sorted_diags = fcu.diags.sorted_diagnostics();
    let error_count = sorted_diags
        .iter()
        .filter(|d| d.severity == fcu::Severity::Error)
        .count();
    let diagnostics: Vec<String> = sorted_diags
        .iter()
        .map(|d| {
            let code_str = d.code.map_or_else(String::new, |c| format!("[E{c}] "));
            let resolved_decl = if d.unit.kind == fcu::AnalUnitKind::OpenInstance {
                fcu.open_instances
                    .key(fcu::OpenInstanceId(d.unit.id))
                    .map(|k| k.owner)
                    .unwrap_or(DeclId(d.unit.id))
            } else {
                DeclId(d.unit.id)
            };
            let decl_name = fcu
                .cold_meta
                .decl_path(resolved_decl)
                .unwrap_or_else(|| format!("unit:{:?}", d.unit));
            format!(
                "{:?}: {code_str}{} ({decl_name} [{:?}#{}])",
                d.severity, d.message, d.unit.kind, d.unit.id
            )
        })
        .collect();

    let (vm_hwm_kib, vm_rss_kib) = read_proc_mem_kib();
    let total_ms = elapsed_ms(t_total);

    let _ = dropped_bodies_during_verify;

    Ok(FcuCheckReport {
        entry_path: entry.to_path_buf(),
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
        total_ms,
        roots_scheduled: total_roots_scheduled,
        summaries_published: fcu.summaries.len() as usize,
        primary_summaries_published,
        decl_count: fcu.decls.decl_count(),
        live_bodies_after_verify,
        dropped_bodies,
        in_flight_body_bytes,
        open_instances_count,
        open_instance_hit_rate,
        total_units_executed,
        total_fast_hits,
        diagnostic_count: diagnostics.len(),
        error_count,
        diagnostics,
        vm_hwm_kib,
        vm_rss_kib,
    })
}

// ── Internal Graph Discovery, Hashing, and Cache Helpers ────────────────────

struct FcuPackageGraph {
    packages: Vec<SourcePackage>,
    dependencies: Vec<resolve::DependencyEdge>,
    builtin_res_id: Option<u32>,
    preludes: Vec<u32>,
    _sysroot_count: usize,
}

fn discover_fcu_package_graph(entry: &Path, sysroot: &Path) -> Result<FcuPackageGraph, String> {
    let manifest_graph = resolve_graph_for_input(entry, &ResolveOptions::default())?;

    let mut packages: Vec<SourcePackage> = Vec::new();
    let mut name_to_new_id: HashMap<String, u32> = HashMap::new();
    let mut preludes: Vec<u32> = Vec::new();

    // 1. Add the 6 sysroot packages first in canonical layered order.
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

    // 2. Add user / workspace packages in deterministic topological order, primary LAST.
    let mut raw_user_edges: Vec<(u32, String, u32)> = Vec::new();
    if let Some(mg) = manifest_graph {
        // Topological sort of non-primary user packages, primary always last.
        let mut old_to_pkg: BTreeMap<u32, SourcePackage> = BTreeMap::new();
        for p in mg.packages {
            old_to_pkg.insert(p.resolution_id, p);
        }
        let mut deps_of: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
        let mut rdeps_of: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
        for &(req, _, prov) in &mg.dependencies {
            if old_to_pkg.contains_key(&req) && old_to_pkg.contains_key(&prov) && req != prov {
                deps_of.entry(req).or_default().push(prov);
                rdeps_of.entry(prov).or_default().push(req);
            }
        }
        let non_primary_ids: Vec<u32> = old_to_pkg
            .keys()
            .copied()
            .filter(|&id| id != mg.primary)
            .collect();
        let mut indegree: BTreeMap<u32, usize> = BTreeMap::new();
        for &id in &non_primary_ids {
            let mut d = deps_of.get(&id).cloned().unwrap_or_default();
            d.retain(|p| *p != mg.primary);
            d.sort_unstable();
            d.dedup();
            indegree.insert(id, d.len());
        }
        let mut ordered_old: Vec<u32> = Vec::with_capacity(old_to_pkg.len());
        let mut visited: HashSet<u32> = HashSet::new();
        loop {
            let mut ready: Vec<(String, u32)> = indegree
                .iter()
                .filter(|&(&id, &deg)| deg == 0 && !visited.contains(&id))
                .map(|(&id, _)| (old_to_pkg[&id].name.clone(), id))
                .collect();
            if ready.is_empty() {
                break;
            }
            ready.sort();
            let (_, next_id) = ready[0];
            visited.insert(next_id);
            ordered_old.push(next_id);
            if let Some(dependents) = rdeps_of.get(&next_id) {
                for &dep_id in dependents {
                    if let Some(deg) = indegree.get_mut(&dep_id) {
                        *deg = deg.saturating_sub(1);
                    }
                }
            }
        }
        // Append any remaining non-primary packages deterministically (if any cycle existed).
        for &id in &non_primary_ids {
            if visited.insert(id) {
                ordered_old.push(id);
            }
        }
        ordered_old.push(mg.primary);

        let mut old_to_new: HashMap<u32, u32> = HashMap::new();
        for old_id in ordered_old {
            let mut pkg = old_to_pkg.remove(&old_id).unwrap();
            if let Some(&existing_sys) = name_to_new_id.get(&pkg.name) {
                old_to_new.insert(old_id, existing_sys);
                continue;
            }
            let new_id = packages.len() as u32;
            pkg.resolution_id = new_id;
            pkg.identity = fcu_elab::ingest::stable_pkg_semantic_id(&pkg.name);
            name_to_new_id.insert(pkg.name.clone(), new_id);
            old_to_new.insert(old_id, new_id);
            packages.push(pkg);
        }
        for (req, alias, prov) in mg.dependencies {
            if let (Some(&new_req), Some(&new_prov)) = (old_to_new.get(&req), old_to_new.get(&prov))
            {
                if new_req != new_prov {
                    raw_user_edges.push((new_req, alias, new_prov));
                }
            }
        }
    } else {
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
        packages,
        dependencies,
        builtin_res_id,
        preludes,
        _sysroot_count: sysroot_count,
    })
}

struct FileSourceRec {
    rel_path: PathBuf,
    full_path: PathBuf,
    text: Arc<str>,
    sha256: [u8; 32],
}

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
            let entry_text: Arc<str> = fs::read_to_string(&pkg.entry)
                .map_err(|e| format!("cannot read '{}': {e}", pkg.entry.display()))?
                .into();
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
                if let Some(scripts_dir) = crate::macro_host::scripts_exclusion(&pkg.entry) {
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
                    let full_path = directory.join(&rel);
                    let text: Arc<str> = fs::read_to_string(&full_path)
                        .map_err(|e| format!("cannot read '{}': {e}", full_path.display()))?
                        .into();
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

fn compute_package_merkle_keys(
    graph: &FcuPackageGraph,
    sources: &[PackageSources],
) -> Vec<[u8; 32]> {
    let n = graph.packages.len();
    let mut keys = vec![[0u8; 32]; n];

    // Joint input hash for `{builtin, meta, attrs}` core SCC so mutual dependencies stay acyclic.
    let mut scc_hasher = Sha256::new();
    scc_hasher.update(b"flurry-fcu-core-scc-v1:");
    scc_hasher.update(&FLIMG_COMPILER_ABI_HASH.to_le_bytes());
    scc_hasher.update(&usize::BITS.to_le_bytes());
    for (idx, pkg) in graph.packages.iter().enumerate() {
        if CORE_SCC_NAMES.contains(&pkg.name.as_str()) {
            scc_hasher.update(pkg.name.as_bytes());
            scc_hasher.update(&[0u8]);
            hash_pkg_files(&mut scc_hasher, &sources[idx]);
        }
    }
    let core_scc_digest = scc_hasher.finalize();

    for idx in 0..n {
        let pkg = &graph.packages[idx];
        let mut h = Sha256::new();
        h.update(b"flurry-fcu-pkg-merkle-v1:");
        h.update(&FLIMG_COMPILER_ABI_HASH.to_le_bytes());
        h.update(&usize::BITS.to_le_bytes());
        h.update(&pkg.resolution_id.to_le_bytes());
        h.update(pkg.name.as_bytes());
        h.update(&[0u8]);

        if CORE_SCC_NAMES.contains(&pkg.name.as_str()) {
            h.update(&core_scc_digest);
        } else {
            hash_pkg_files(&mut h, &sources[idx]);
            let mut dep_entries: Vec<(&str, [u8; 32])> = graph
                .dependencies
                .iter()
                .filter(|e| e.requester == pkg.resolution_id)
                .filter_map(|e| {
                    let prov_idx = e.provider as usize;
                    (prov_idx < idx).then_some((e.alias.as_str(), keys[prov_idx]))
                })
                .collect();
            dep_entries.sort_by_key(|(alias, _)| *alias);
            for (alias, dep_key) in dep_entries {
                h.update(alias.as_bytes());
                h.update(&[0u8]);
                h.update(&dep_key);
            }
        }
        keys[idx] = h.finalize();
    }
    keys
}

fn hash_pkg_files(h: &mut Sha256, src: &PackageSources) {
    let mut sorted: Vec<(&Path, [u8; 32])> = src
        .files
        .iter()
        .map(|f| (f.rel_path.as_path(), f.sha256))
        .collect();
    sorted.sort_by_key(|(p, _)| *p);
    h.update(&(sorted.len() as u32).to_le_bytes());
    for (p, sha) in sorted {
        let norm = p.to_string_lossy().replace('\\', "/");
        h.update(norm.as_bytes());
        h.update(&[0u8]);
        h.update(&sha);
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
            fcu.body_store.drop_body(h);
            fcu.decls.bodies.set(raw, BodyIrHandle::DROPPED);
        }
    }
    // Also sweep any open-instance / auxiliary handles still live in BodyStore.
    let mut idx = 0u32;
    while fcu.body_store.live_count() > 0 && idx < 1_000_000 {
        let h = BodyIrHandle(idx);
        if fcu.body_store.get(h).is_some() {
            fcu.body_store.drop_body(h);
        } else if idx > decl_count.saturating_add(4096) {
            break;
        }
        idx += 1;
    }
}

fn link_or_copy_atomic(src: &Path, dest: &Path) -> Result<(), String> {
    if dest.exists() {
        return Ok(());
    }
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
