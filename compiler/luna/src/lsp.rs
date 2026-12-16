//! Real FCU (`fcu_elab` + `fcu_verify`) semantic provider for `luna lsp`.
//!
//! Bridges `anar::WorkspaceAnalyzer` directly to `luna::fcu_driver::analyze_path_fcu_for_lsp`
//! so `luna lsp --stdio` and `luna lsp --check` run the exact same pipeline as `luna check`
//! (with `.flimg` zero-copy sysroot caching and isolated RAII overlay materialization for
//! unsaved editor buffers) and provide real elaborated signatures, error/effect rows, purity/safety
//! metadata, and impl methods for hover, go-to-definition, and dot completion.

use std::collections::{BTreeMap, HashMap};
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;

use anar::analysis::{
    FcuImplLocation, FcuPackageSemantics, FcuSymbolSemantics, LspDiagnostic, RelatedDiagInfo,
    SemanticProvider, normalize_path,
};
use anar::position::{LineIndex, LspPosition, LspRange};
use body_ir::handles::{LocalFlags, RawOp};
use body_ir::ops::ExprView;
use fcu::{DeclId, DeclKind, Fcu, ImplPhase, PackageId, TermId};
use fcu_elab::type_display::{format_decl_name, format_term};
use fcu_tyres::decode_decl_slice;
use fcu_verify::provider::{extract_result_rows, inspect_fn_signature, is_comptime_fn_signature};

use crate::agent::overlay::{FileOverlays, MaterializedOverlay, materialize_overlay_workspace};
use crate::agent::query::{decl_kind_str, decl_phase_str};
use crate::fcu_driver::{FcuLspDiagnostic, analyze_path_fcu_for_lsp};
use crate::package_cache::IncrementalConfig;
use crate::pkg::sysroot::{SysrootContext, resolve_sysroot};

/// Real FCU semantic provider backed by `luna::fcu_driver`.
#[derive(Debug, Default)]
pub struct LunaFcuSemanticProvider {
    cache_dir_override: Option<PathBuf>,
    jobs: usize,
}

impl LunaFcuSemanticProvider {
    pub fn new() -> Self {
        Self {
            cache_dir_override: None,
            jobs: 4,
        }
    }

    pub fn with_cache_dir(mut self, cache_dir: PathBuf) -> Self {
        self.cache_dir_override = Some(cache_dir);
        self
    }

    pub fn with_jobs(mut self, jobs: usize) -> Self {
        self.jobs = jobs.max(1);
        self
    }
}

/// Entry point for `luna lsp ...` wired with the real FCU semantic provider.
pub fn run_lsp_cli(args: Vec<OsString>) -> ExitCode {
    anar::cli::run_with_provider_factory(args, |cfg| {
        let mut provider = LunaFcuSemanticProvider::new();
        if let Some(ref dir) = cfg.cache_dir {
            provider = provider.with_cache_dir(dir.clone());
        }
        if let Some(jobs) = cfg.jobs {
            provider = provider.with_jobs(jobs);
        }
        Some(Arc::new(provider))
    })
}

impl SemanticProvider for LunaFcuSemanticProvider {
    fn analyze_package(
        &self,
        pkg_root: &Path,
        active_file: Option<&Path>,
        sysroot: Option<&Path>,
        open_docs: &BTreeMap<PathBuf, String>,
    ) -> Option<FcuPackageSemantics> {
        let entry = select_fcu_entry(pkg_root, active_file, open_docs)?;
        let start_dir = if pkg_root.is_dir() {
            Some(pkg_root)
        } else {
            pkg_root.parent()
        };
        let resolved_sysroot = resolve_sysroot(sysroot, false, SysrootContext::Package, start_dir)
            .ok()
            .flatten()?;

        // Never run the user-package FCU check driver when editing directly inside a sysroot
        // package directory without an external entry (sysroot packages have special SCC ordering).
        let norm_sysroot = normalize_path(&resolved_sysroot);
        let norm_pkg_root = normalize_path(pkg_root);
        if norm_pkg_root.starts_with(&norm_sysroot) {
            return None;
        }

        let cache_dir = self
            .cache_dir_override
            .clone()
            .unwrap_or_else(|| IncrementalConfig::default().effective_cache_dir());

        let mut overlays = FileOverlays::new();
        for (doc_path, text) in open_docs {
            let norm = normalize_path(doc_path);
            let differs_from_disk = fs::read_to_string(&norm)
                .map(|disk| disk != *text)
                .unwrap_or(true);
            if differs_from_disk {
                overlays.insert(norm, text.clone());
            }
        }

        let mat = materialize_overlay_workspace(&entry, &overlays).ok()?;
        let analysis = analyze_path_fcu_for_lsp(
            &mat.effective_entry,
            &resolved_sysroot,
            &cache_dir,
            self.jobs,
        )
        .ok()?;

        let anchor_file = active_file
            .map(normalize_path)
            .unwrap_or_else(|| normalize_path(&entry));

        let mut out = FcuPackageSemantics {
            ran_full_fcu: analysis.ran_full_fcu,
            ..Default::default()
        };

        let mut line_cache: HashMap<PathBuf, Option<(String, LineIndex)>> = HashMap::new();
        for raw_diag in &analysis.diagnostics {
            let (file, diag) =
                convert_fcu_lsp_diag(raw_diag, &mat, &anchor_file, open_docs, &mut line_cache);
            let list = out.diagnostics.entry(file).or_default();
            if !list.iter().any(|existing| {
                existing.range == diag.range
                    && existing.severity == diag.severity
                    && existing.code == diag.code
                    && existing.message == diag.message
            }) {
                list.push(diag);
            }
        }

        if let Some(snap) = &analysis.snapshot {
            populate_fcu_symbol_semantics(&snap.fcu, snap.primary_fcu_id, &mat, &mut out);
        }

        Some(out)
    }
}

fn select_fcu_entry(
    pkg_root: &Path,
    active_file: Option<&Path>,
    open_docs: &BTreeMap<PathBuf, String>,
) -> Option<PathBuf> {
    if !pkg_root.is_dir() && pkg_root.extension().is_some_and(|e| e == "fl") {
        return Some(pkg_root.to_path_buf());
    }
    if pkg_root.join("package.fl").is_file() {
        return Some(pkg_root.to_path_buf());
    }
    if let Some(act) = active_file
        && act.starts_with(pkg_root)
        && act.extension().is_some_and(|e| e == "fl")
    {
        for candidate in ["src/lib.fl", "src/main.fl", "lib.fl", "main.fl"] {
            let full = normalize_path(&pkg_root.join(candidate));
            if full == normalize_path(act) && (full.is_file() || open_docs.contains_key(&full)) {
                return Some(full);
            }
        }
    }
    for candidate in ["src/lib.fl", "src/main.fl", "lib.fl", "main.fl"] {
        let full = normalize_path(&pkg_root.join(candidate));
        if full.is_file() || open_docs.contains_key(&full) {
            return Some(full);
        }
    }
    active_file
        .filter(|p| p.extension().is_some_and(|e| e == "fl"))
        .map(Path::to_path_buf)
}

fn read_text_for_range(path: &Path, open_docs: &BTreeMap<PathBuf, String>) -> Option<String> {
    if let Some(text) = open_docs.get(path) {
        return Some(text.clone());
    }
    let norm = normalize_path(path);
    if let Some(text) = open_docs.get(&norm) {
        return Some(text.clone());
    }
    fs::read_to_string(&norm).ok()
}

fn offsets_to_range(
    path: &Path,
    lo: usize,
    hi: usize,
    open_docs: &BTreeMap<PathBuf, String>,
    line_cache: &mut HashMap<PathBuf, Option<(String, LineIndex)>>,
) -> LspRange {
    let norm = normalize_path(path);
    let entry = line_cache.entry(norm.clone()).or_insert_with(|| {
        read_text_for_range(&norm, open_docs).map(|text| {
            let idx = LineIndex::new(&text);
            (text, idx)
        })
    });
    if let Some((text, line_idx)) = entry.as_ref() {
        line_idx.span_to_range(text, lo, hi)
    } else {
        LspRange::new(LspPosition::new(0, 0), LspPosition::new(0, 0))
    }
}

fn convert_fcu_lsp_diag(
    raw: &FcuLspDiagnostic,
    mat: &MaterializedOverlay,
    anchor_file: &Path,
    open_docs: &BTreeMap<PathBuf, String>,
    line_cache: &mut HashMap<PathBuf, Option<(String, LineIndex)>>,
) -> (PathBuf, LspDiagnostic) {
    let target_file = raw
        .file
        .as_ref()
        .map(|p| normalize_path(&mat.map_back_path(p)))
        .unwrap_or_else(|| anchor_file.to_path_buf());
    let range = offsets_to_range(&target_file, raw.lo, raw.hi, open_docs, line_cache);
    let mut related = Vec::with_capacity(raw.related.len());
    for rel in &raw.related {
        let rel_file = normalize_path(&mat.map_back_path(&rel.file));
        let rel_range = offsets_to_range(&rel_file, rel.lo, rel.hi, open_docs, line_cache);
        related.push(RelatedDiagInfo {
            file: rel_file,
            range: rel_range,
            message: rel.message.clone(),
        });
    }
    (
        target_file,
        LspDiagnostic {
            range,
            severity: raw.severity,
            code: raw.code.clone(),
            message: raw.message.clone(),
            related,
        },
    )
}

fn decl_file_and_line(
    fcu: &Fcu,
    decl: DeclId,
    mat: &MaterializedOverlay,
) -> Option<(PathBuf, u32)> {
    fcu.cold_meta
        .reflection_span(decl)
        .and_then(|(_, sp)| fcu.cold_meta.lookup_file_and_line(sp.start))
        .or_else(|| {
            fcu.decls
                .cold_diag
                .get(decl.0)
                .and_then(|cd| fcu.cold_meta.lookup_file_and_line(cd.span.start))
        })
        .map(|(f, line_1based)| {
            let mapped = normalize_path(&mat.map_back_path(Path::new(&f)));
            (mapped, line_1based.saturating_sub(1))
        })
}

/// Recover the selected impl from a mounted dependency without re-running
/// overload resolution. Its header survives even when source spans do not.
fn cached_literal_impl(fcu: &Fcu, decl: DeclId) -> Option<anar::analysis::LiteralImpl> {
    use fcu_tyres::{ClauseItem, decode_clauses};
    let meta = fcu.decls.meta(decl)?;
    let package = fcu.packages.package_name(meta.pkg)?;
    let imp = fcu.decls.impls.get(decl.0)?;
    let clauses = decode_clauses(&fcu.pool, imp.clauses);
    let mut args = clauses.iter().filter_map(|clause| match clause {
        ClauseItem::TraitArg(t) => Some(*t),
        _ => None,
    });
    let semantic_pool::TermData::ValSymbol(suffix) = fcu.pool.view(args.next()?) else {
        return None;
    };
    Some(anar::analysis::LiteralImpl::Indexed(
        anar::index::LiteralSignature {
            package: fcu.pool.sym_str(package).to_owned(),
            subject: format_term(fcu, imp.subject),
            suffix: fcu.pool.sym_str(suffix).to_owned(),
            result: format_term(fcu, args.next()?),
            comptime: imp.phase == ImplPhase::Comptime,
        },
    ))
}

fn populate_fcu_symbol_semantics(
    fcu: &Fcu,
    primary_pkg: PackageId,
    mat: &MaterializedOverlay,
    out: &mut FcuPackageSemantics,
) {
    use anar::analysis::LiteralImpl;
    use anar::index::LiteralSignature;
    use fcu::tables::LiteralTarget;
    let mut impl_owner_for_method: BTreeMap<DeclId, String> = BTreeMap::new();
    for raw in 0..fcu.decls.decl_count() {
        let decl = DeclId(raw);
        let Some(imp) = fcu.decls.impls.get(decl.0) else {
            continue;
        };
        let subject_str = format_term(fcu, imp.subject);
        let subject_simple = subject_str
            .split('<')
            .next()
            .unwrap_or(subject_str.as_str())
            .rsplit('.')
            .next()
            .unwrap_or(subject_str.as_str())
            .trim()
            .to_owned();
        if subject_simple.is_empty() {
            continue;
        }
        let methods = decode_decl_slice(&fcu.pool, imp.methods);
        for &m in &methods {
            impl_owner_for_method.insert(m, subject_simple.clone());
        }

        // Index `impl` / `comptime impl` locations for `textDocument/implementation`.
        if let Some((imp_file, imp_line)) = decl_file_and_line(fcu, decl, mat) {
            let trait_name = if imp.trait_decl != DeclId(u32::MAX) {
                fcu.decls
                    .meta(imp.trait_decl)
                    .map(|tm| fcu.pool.sym_str(tm.name).to_owned())
            } else {
                None
            };
            let phase = match imp.phase {
                ImplPhase::Comptime => "comptime".to_owned(),
                ImplPhase::Both => "both".to_owned(),
                ImplPhase::Runtime => "runtime".to_owned(),
            };
            let method_locs: Vec<(String, u32)> = methods
                .iter()
                .filter_map(|&m| {
                    let mname = fcu
                        .decls
                        .meta(m)
                        .map(|mm| fcu.pool.sym_str(mm.name).to_owned())?;
                    let (_, mline) = decl_file_and_line(fcu, m, mat)?;
                    Some((mname, mline))
                })
                .collect();
            let loc = FcuImplLocation {
                file: imp_file,
                line: imp_line,
                trait_name: trait_name.clone(),
                subject_name: subject_simple.clone(),
                phase,
                methods: method_locs,
            };
            if let Some(tname) = trait_name {
                out.impl_locations_by_trait
                    .entry(tname)
                    .or_default()
                    .push(loc.clone());
            }
            out.impl_locations_by_type
                .entry(subject_simple)
                .or_default()
                .push(loc);
        }
    }

    if let Some(sites) = &fcu.cold_meta.literal_impls {
        let mut files = fcu.cold_meta.source_files();
        files.sort_unstable_by_key(|f| f.start_pos);
        let mut paths = HashMap::new();
        let mut targets = HashMap::new();
        for (&span, &target) in sites.read().iter() {
            let Some(loc) = targets.entry(target).or_insert_with(|| match target {
                LiteralTarget::Selected(decl) => decl_file_and_line(fcu, decl, mat)
                    .map(|(path, line)| LiteralImpl::Selected(path, line))
                    .or_else(|| cached_literal_impl(fcu, decl))
                    .map(Arc::new),
                LiteralTarget::Primitive {
                    subject,
                    suffix,
                    result,
                    comptime,
                } => Some(Arc::new(LiteralImpl::Indexed(LiteralSignature {
                    package: "builtin".to_owned(),
                    subject: format_term(fcu, subject),
                    suffix: fcu.pool.sym_str(suffix).to_owned(),
                    result: format_term(fcu, result),
                    comptime,
                }))),
            }) else {
                continue;
            };
            let idx = files.partition_point(|f| f.start_pos <= span.start);
            let Some(file) = files[..idx].last().filter(|f| span.end <= f.end_pos) else {
                continue;
            };
            let path = paths
                .entry(idx)
                .or_insert_with(|| normalize_path(&mat.map_back_path(Path::new(&file.file_path))));
            out.literal_impls.entry(path.clone()).or_default().insert(
                (span.start - file.start_pos) as usize,
                ((span.end - file.start_pos) as usize, loc.clone()),
            );
        }
    }

    for raw in 0..fcu.decls.decl_count() {
        let decl = DeclId(raw);
        let Some(meta) = fcu.decls.meta(decl).copied() else {
            continue;
        };
        let is_primary = meta.pkg == primary_pkg;
        if matches!(
            meta.kind,
            DeclKind::Impl | DeclKind::Module | DeclKind::Test
        ) {
            continue;
        }
        // Always index full semantics for the primary package; for upstream/sysroot packages,
        // also index methods and top-level public functions/types so hover, signatureHelp,
        // and dot completion reflect authoritative FCU signatures and error/effect rows.
        if !is_primary && !impl_owner_for_method.contains_key(&decl) && meta.parent.is_some() {
            continue;
        }
        let name = fcu.pool.sym_str(meta.name).to_owned();
        if name.is_empty() || name.starts_with("__") {
            continue;
        }
        let qname = format_decl_name(fcu, decl);
        let kind = decl_kind_str(meta.kind).to_owned();
        let mut phase = decl_phase_str(meta.flags).to_owned();
        let mut signature = String::new();
        let mut error_row: Option<String> = None;
        let mut effect_row: Option<String> = None;
        let mut safety_level: Option<String> = None;
        let mut purity_tier: Option<String> = None;

        if let Some(sig_data) = fcu.decls.sigs.get(decl.0) {
            let formatted_ty = format_term(fcu, sig_data.sig);
            signature = format!("{kind} {name}: {formatted_ty}");
            safety_level = Some(sig_data.safety_level.sexpr_name().to_owned());
            if is_comptime_fn_signature(fcu, sig_data.sig) && phase == "runtime" {
                phase = "comptime".to_owned();
            }
            let (_, err_r, eff_r, _, _) = inspect_fn_signature(fcu, sig_data.sig);
            if err_r != TermId::EMPTY_ROW {
                error_row = Some(format_term(fcu, err_r));
            }
            if eff_r != TermId::EMPTY_ROW {
                effect_row = Some(format_term(fcu, eff_r));
            }
        } else if let Some(cv) = fcu.decls.consts.get(decl.0) {
            signature = format!("const {name}: {}", format_term(fcu, cv.ty));
            let (err_r, eff_r) = extract_result_rows(fcu, cv.ty);
            if err_r != TermId::EMPTY_ROW {
                error_row = Some(format_term(fcu, err_r));
            }
            if eff_r != TermId::EMPTY_ROW {
                effect_row = Some(format_term(fcu, eff_r));
            }
        } else if let Some(st) = fcu.decls.statics.get(decl.0) {
            signature = format!("static {name}: {}", format_term(fcu, st.ty));
        } else if let Some(al) = fcu.decls.aliases.get(decl.0) {
            signature = format!("typealias {name} = {}", format_term(fcu, al.target_ty));
        } else if matches!(
            meta.kind,
            DeclKind::Struct | DeclKind::Union | DeclKind::Enum | DeclKind::Trait
        ) {
            signature = format!("{kind} {name}");
        }

        if let Some(&sid) = fcu.decls.verify_summaries.get(decl.0)
            && let Some(summary) = fcu.summaries.get(sid)
        {
            purity_tier = Some(summary.purity_tier_enum().sexpr_name().to_owned());
            safety_level = Some(summary.safety_level_enum().sexpr_name().to_owned());
            if summary.error_row != TermId::EMPTY_ROW && summary.error_row != TermId(0) {
                error_row = Some(format_term(fcu, summary.error_row));
            }
            if summary.effect_row != TermId::EMPTY_ROW && summary.effect_row != TermId(0) {
                effect_row = Some(format_term(fcu, summary.effect_row));
            }
        }

        let (file, line) = if is_primary {
            decl_file_and_line(fcu, decl, mat)
                .map(|(f, l)| (Some(f), Some(l)))
                .unwrap_or((None, None))
        } else {
            (None, None)
        };

        let info = FcuSymbolSemantics {
            qualified_name: qname.clone(),
            name: name.clone(),
            kind,
            signature,
            phase,
            error_row,
            effect_row,
            safety_level,
            purity_tier,
            file: file.clone(),
            line,
        };

        out.symbols_by_qname.insert(qname, info.clone());
        if is_primary {
            out.symbols_by_name
                .entry(name)
                .or_default()
                .push(info.clone());
            if let (Some(f), Some(l)) = (file, line) {
                out.symbols_by_def_loc.insert((f, l), info.clone());
            }
        }
        if let Some(owner_nominal) = impl_owner_for_method.get(&decl) {
            out.nominal_members
                .entry(owner_nominal.clone())
                .or_default()
                .push(info);
        }

        // Extract FCU-inferred local variable types for primary package bodies
        // to power `textDocument/inlayHint`, `textDocument/hover`, and `textDocument/typeDefinition`.
        if is_primary {
            let body_handle = fcu.decls.bodies.get(decl.0);
            if body_handle.is_live()
                && let Some(body) = fcu.body_store.get(body_handle)
            {
                let bref = body.as_ref();
                for idx in 0..bref.ops.len() {
                    if bref.ops[idx] != RawOp::LET {
                        continue;
                    }
                    let ExprView::Let { binding, .. } = bref.expr_view(body_ir::ExprId(idx as u32))
                    else {
                        continue;
                    };
                    let Some(loc_meta) = bref.locals.get(binding.0 as usize) else {
                        continue;
                    };
                    if loc_meta.flags.contains(LocalFlags::PARAM)
                        || loc_meta.flags.contains(LocalFlags::ENV_PARAM)
                        || loc_meta.flags.contains(LocalFlags::LOOP_LABEL)
                    {
                        continue;
                    }
                    let Some(sym_id) = loc_meta.name.get() else {
                        continue;
                    };
                    let loc_name = fcu.pool.sym_str(sym_id);
                    if loc_name.is_empty() || loc_name.starts_with('_') {
                        continue;
                    }
                    let Some(sp) = bref.spans.get(idx) else {
                        continue;
                    };
                    if sp.start == 0 && sp.end == 0 {
                        continue;
                    }
                    let Some((raw_file, line_1based)) =
                        fcu.cold_meta.lookup_file_and_line(sp.start)
                    else {
                        continue;
                    };
                    let mapped_file = normalize_path(&mat.map_back_path(Path::new(&raw_file)));
                    let ty_str = format_term(fcu, loc_meta.ty.core);
                    if !ty_str.is_empty() && ty_str != "Any" && ty_str != "<error>" {
                        out.inferred_locals.insert(
                            (
                                mapped_file,
                                line_1based.saturating_sub(1),
                                loc_name.to_owned(),
                            ),
                            ty_str,
                        );
                    }
                }
            }
        }
    }
}
