//! Semantic query engine for Luna Agent CLI (`luna query ...`) and `luna mcp`.
//!
//! Serves both one-shot CLI invocations and persistent warm [`WorkspaceAnalyzer`]
//! sessions inside `luna mcp`, combining fast HIR/scope-tree indexing (`anar`)
//! with authoritative pure-FCU elaboration (`fcu` / `fcu_elab` / `fcu_tyres` / `fcu_verify`)
//! whenever a sysroot and cache directory are available.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use anar::WorkspaceAnalyzer;
use anar::analysis::normalize_path;
use anar::index::{SymbolIndex, SymbolInfo, SymbolKey, lsp_symbol_kind};
use anar::json::JsonValue;
use anar::position::{LspPosition, LspRange, uri_to_path};
use fcu::{DeclFlags, DeclId, DeclKind, Fcu, ImplPhase, TermId};
use fcu_elab::type_display::{format_decl_name, format_term};
use fcu_tyres::{
    ClauseItem, decode_clauses, decode_decl_slice, decode_impl_clauses, decode_phase_slice,
};
use fcu_verify::provider::{extract_result_rows, inspect_fn_signature, is_comptime_fn_signature};

use crate::agent::overlay::{FileOverlays, materialize_overlay_workspace};
use crate::fcu_driver::{FcuInspectSnapshot, prepare_fcu_inspect_snapshot};
use crate::pkg::sysroot::{SysrootContext, resolve_sysroot};

/// Reusable query context holding a mutable [`WorkspaceAnalyzer`] (for warm caching
/// across repeated queries in `luna mcp` or multi-query CLI workflows).
pub struct QueryContext<'a> {
    pub analyzer: &'a mut WorkspaceAnalyzer,
    pub root: PathBuf,
    pub sysroot: Option<PathBuf>,
    pub cache_dir: Option<PathBuf>,
}

impl<'a> QueryContext<'a> {
    pub fn new(
        analyzer: &'a mut WorkspaceAnalyzer,
        root: impl Into<PathBuf>,
        sysroot: Option<PathBuf>,
        cache_dir: Option<PathBuf>,
    ) -> Self {
        Self {
            analyzer,
            root: root.into(),
            sysroot,
            cache_dir,
        }
    }

    pub fn symbol(
        &mut self,
        pattern: &str,
        max_results: Option<usize>,
    ) -> Result<JsonValue, String> {
        query_symbol(self.analyzer, &self.root, pattern, max_results)
    }

    pub fn def(
        &mut self,
        file: &Path,
        line: usize,
        col: usize,
        overlays: &FileOverlays,
    ) -> Result<JsonValue, String> {
        query_def(self.analyzer, file, line, col, overlays)
    }

    pub fn refs(
        &mut self,
        target: &str,
        max_results: Option<usize>,
        overlays: &FileOverlays,
    ) -> Result<JsonValue, String> {
        query_refs(self.analyzer, &self.root, target, max_results, overlays)
    }

    pub fn impls(
        &mut self,
        target_name: &str,
        why_not_trait: Option<&str>,
        overlays: &FileOverlays,
    ) -> Result<JsonValue, String> {
        query_impls(
            self.analyzer,
            &self.root,
            target_name,
            why_not_trait,
            self.sysroot.as_deref(),
            self.cache_dir.as_deref(),
            overlays,
        )
    }

    pub fn type_at(
        &mut self,
        file: &Path,
        line: usize,
        col: usize,
        overlays: &FileOverlays,
    ) -> Result<JsonValue, String> {
        query_type(
            self.analyzer,
            file,
            line,
            col,
            self.sysroot.as_deref(),
            self.cache_dir.as_deref(),
            overlays,
        )
    }
}

/// Create a one-shot [`WorkspaceAnalyzer`] configured for `root` and optional `sysroot`.
pub fn create_oneshot_analyzer(root: &Path, sysroot: Option<&Path>) -> WorkspaceAnalyzer {
    let mut analyzer = WorkspaceAnalyzer::new(sysroot.map(Path::to_path_buf));
    let norm = normalize_path(root);
    let ws_root = if norm.is_file() {
        norm.parent().unwrap_or(Path::new(".")).to_path_buf()
    } else {
        norm
    };
    analyzer.set_workspace_roots(vec![ws_root]);
    analyzer
}

/// Search symbols across the workspace and loaded sysroot packages.
///
/// Returns `{ pattern, total, shown, truncated, symbols: [{ name, qualified_name, kind, file, range, signature, visibility, package }] }`.
pub fn query_symbol(
    analyzer: &mut WorkspaceAnalyzer,
    root: &Path,
    pattern: &str,
    max_results: Option<usize>,
) -> Result<JsonValue, String> {
    let norm_root = normalize_path(root);
    if !analyzer.workspace_roots.iter().any(|r| r == &norm_root) {
        let ws = if norm_root.is_file() {
            norm_root.parent().unwrap_or(Path::new(".")).to_path_buf()
        } else {
            norm_root.clone()
        };
        if !analyzer.workspace_roots.contains(&ws) {
            analyzer.workspace_roots.push(ws);
        }
    }

    let snap = analyzer.ensure_snapshot(&norm_root).clone();
    let pat_lower = pattern.trim().to_ascii_lowercase();

    let mut matches: Vec<(u8, bool, String, JsonValue)> = Vec::new();
    let mut seen: BTreeSet<(PathBuf, (usize, usize), String)> = BTreeSet::new();

    for sym in snap.index.all_symbols() {
        if matches!(sym.key, SymbolKey::Local { .. }) {
            continue;
        }
        let qualified = qualified_symbol_name(sym);
        let name_lower = sym.name.to_ascii_lowercase();
        let qual_lower = qualified.to_ascii_lowercase();

        let score: u8 = if pat_lower.is_empty() {
            if !sym.is_user_pkg {
                continue;
            }
            2
        } else if name_lower == pat_lower || qual_lower == pat_lower {
            0
        } else if name_lower.starts_with(&pat_lower) || qual_lower.starts_with(&pat_lower) {
            1
        } else if matches_glob_or_substr(&pat_lower, &name_lower)
            || matches_glob_or_substr(&pat_lower, &qual_lower)
        {
            2
        } else {
            continue;
        };

        if !seen.insert((sym.file.clone(), sym.selection_span, sym.name.clone())) {
            continue;
        }

        let range = symbol_range_1based(analyzer, &sym.file, sym.selection_span);
        let vis = detect_visibility_from_detail(&sym.detail);
        let pkg_label = infer_package_name(sym);

        let entry = JsonValue::object([
            ("name", JsonValue::from(sym.name.as_str())),
            ("qualified_name", JsonValue::from(qualified.as_str())),
            ("kind", JsonValue::from(symbol_kind_name(sym.kind))),
            (
                "file",
                JsonValue::from(sym.file.to_string_lossy().into_owned()),
            ),
            ("range", range),
            ("signature", JsonValue::from(sym.detail.as_str())),
            ("visibility", JsonValue::from(vis)),
            ("package", JsonValue::from(pkg_label)),
        ]);
        matches.push((score, !sym.is_user_pkg, qualified, entry));
    }

    matches.sort_by(|a, b| (a.0, a.1, &a.2).cmp(&(b.0, b.1, &b.2)));
    let total = matches.len();
    let limit = max_results.unwrap_or(50);
    let truncated = total > limit;
    if truncated {
        matches.truncate(limit);
    }
    let shown = matches.len();
    let symbols: Vec<JsonValue> = matches.into_iter().map(|(_, _, _, j)| j).collect();

    Ok(JsonValue::object([
        ("pattern", JsonValue::from(pattern)),
        ("total", JsonValue::from(total)),
        ("shown", JsonValue::from(shown)),
        ("truncated", JsonValue::from(truncated)),
        ("symbols", JsonValue::Array(symbols)),
    ]))
}

/// Jump-to-definition query at 1-based `(line, col)` in `file`.
pub fn query_def(
    analyzer: &mut WorkspaceAnalyzer,
    file: &Path,
    line: usize,
    col: usize,
    overlays: &FileOverlays,
) -> Result<JsonValue, String> {
    let guard = overlays.apply_to_analyzer(analyzer);
    let result = query_def_inner(analyzer, file, line, col);
    guard.restore(analyzer);
    result
}

fn query_def_inner(
    analyzer: &mut WorkspaceAnalyzer,
    file: &Path,
    line: usize,
    col: usize,
) -> Result<JsonValue, String> {
    let norm = normalize_path(file);
    let Some((text, line_idx)) = analyzer.file_text(&norm) else {
        return Err(format!("cannot read '{}'", file.display()));
    };
    let pos = cli_pos_to_lsp(line, col);
    let offset = line_idx.position_to_offset(&text, pos);
    let snap = analyzer.ensure_snapshot(&norm).clone();

    let mut resolved_sym: Option<SymbolInfo> = snap
        .index
        .occurrence_at(&norm, offset)
        .and_then(|occ| snap.index.symbol(occ.target))
        .cloned();

    let lsp_defs = analyzer.goto_definition(&norm, pos);
    let mut definitions = Vec::new();
    for loc in &lsp_defs {
        let Some(uri) = loc.get_str("uri") else {
            continue;
        };
        let target_path = uri_to_path(uri).unwrap_or_else(|| PathBuf::from(uri));
        let range = loc
            .get("range")
            .and_then(LspRange::from_json)
            .map(lsp_range_to_1based_json)
            .unwrap_or_else(empty_range_json);
        definitions.push(JsonValue::object([
            (
                "file",
                JsonValue::from(target_path.to_string_lossy().into_owned()),
            ),
            ("range", range),
        ]));
    }

    // If `occurrence_at` missed (e.g. lexical fallback succeeded in `goto_definition`),
    // look up the symbol at the target definition file/offset.
    if resolved_sym.is_none() {
        if let Some(first_loc) = lsp_defs.first() {
            if let Some(uri) = first_loc.get_str("uri") {
                if let Some(target_path) = uri_to_path(uri) {
                    if let Some(r) = first_loc.get("range").and_then(LspRange::from_json) {
                        if let Some((ttext, tlines)) = analyzer.file_text(&target_path) {
                            let toff = tlines.position_to_offset(&ttext, r.start);
                            let tnorm = normalize_path(&target_path);
                            if let Some(occ) = snap.index.occurrence_at(&tnorm, toff) {
                                resolved_sym = snap.index.symbol(occ.target).cloned();
                            }
                        }
                    }
                }
            }
        }
    }

    let found = resolved_sym.is_some() || !definitions.is_empty();
    let (symbol_name, kind, target_file, range_json, signature, doc) = match resolved_sym {
        Some(ref sym) => (
            sym.name.clone(),
            symbol_kind_name(sym.kind).to_owned(),
            sym.file.to_string_lossy().into_owned(),
            symbol_range_1based(analyzer, &sym.file, sym.selection_span),
            sym.detail.clone(),
            sym.doc.clone(),
        ),
        None => {
            if let Some(first) = definitions.first() {
                (
                    word_at_offset(&text, offset).unwrap_or_default(),
                    "unknown".to_owned(),
                    first.get_str("file").unwrap_or("").to_owned(),
                    first.get("range").cloned().unwrap_or_else(empty_range_json),
                    String::new(),
                    None,
                )
            } else {
                (
                    word_at_offset(&text, offset).unwrap_or_default(),
                    "unknown".to_owned(),
                    String::new(),
                    empty_range_json(),
                    String::new(),
                    None,
                )
            }
        }
    };

    let mut fields = vec![
        ("found", JsonValue::from(found)),
        (
            "query_file",
            JsonValue::from(norm.to_string_lossy().into_owned()),
        ),
        ("query_line", JsonValue::from(line)),
        ("query_col", JsonValue::from(col)),
        ("symbol", JsonValue::from(symbol_name)),
        ("kind", JsonValue::from(kind)),
        ("file", JsonValue::from(target_file)),
        ("range", range_json),
        ("signature", JsonValue::from(signature)),
        ("definitions", JsonValue::Array(definitions)),
    ];
    if let Some(d) = doc {
        fields.push(("doc", JsonValue::from(d)));
    }
    Ok(JsonValue::object(fields))
}

/// Find all references to a target specified either as `file:line:col` (1-based)
/// or as a symbol / qualified symbol name.
pub fn query_refs(
    analyzer: &mut WorkspaceAnalyzer,
    root: &Path,
    target: &str,
    max_results: Option<usize>,
    overlays: &FileOverlays,
) -> Result<JsonValue, String> {
    let guard = overlays.apply_to_analyzer(analyzer);
    let result = query_refs_inner(analyzer, root, target, max_results);
    guard.restore(analyzer);
    result
}

fn query_refs_inner(
    analyzer: &mut WorkspaceAnalyzer,
    root: &Path,
    target: &str,
    max_results: Option<usize>,
) -> Result<JsonValue, String> {
    let (snap, target_key, symbol_name) =
        if let Some((file_str, line, col)) = parse_file_line_col(target) {
            let p = PathBuf::from(file_str);
            let resolved_file = if p.is_absolute() || p.exists() {
                normalize_path(&p)
            } else {
                normalize_path(&root.join(&p))
            };
            let Some((text, line_idx)) = analyzer.file_text(&resolved_file) else {
                return Err(format!("cannot read '{}'", resolved_file.display()));
            };
            let offset = line_idx.position_to_offset(&text, cli_pos_to_lsp(line, col));
            let snap = analyzer.ensure_snapshot(&resolved_file).clone();
            let target_key = snap
                .index
                .occurrence_at(&resolved_file, offset)
                .ok_or_else(|| {
                    format!(
                        "no symbol found at {}:{line}:{col}",
                        resolved_file.display()
                    )
                })?
                .target;
            let sym_name = snap
                .index
                .symbol(target_key)
                .map(|s| qualified_symbol_name(s))
                .unwrap_or_else(|| target.to_owned());
            (snap, target_key, sym_name)
        } else {
            let norm_root = normalize_path(root);
            let snap = analyzer.ensure_snapshot(&norm_root).clone();
            let sym = find_symbol_by_name(&snap.index, target)
                .ok_or_else(|| format!("symbol `{target}` not found in workspace"))?;
            let key = sym.key;
            let qname = qualified_symbol_name(sym);
            (snap, key, qname)
        };

    let def_sym = snap.index.symbol(target_key).cloned();
    let raw_refs = snap.index.references_to(target_key, true);

    let mut entries = Vec::with_capacity(raw_refs.len());
    for (fpath, (lo, hi)) in raw_refs {
        let Some((ftext, flines)) = analyzer.file_text(&fpath) else {
            continue;
        };
        let lsp_range = flines.span_to_range(&ftext, lo, hi);
        let line_text = extract_line_text(&ftext, lsp_range.start.line as usize);
        let is_definition = def_sym
            .as_ref()
            .is_some_and(|s| s.file == fpath && s.selection_span == (lo, hi))
            || snap.index.file_occurrences.get(&fpath).is_some_and(|occs| {
                occs.iter()
                    .any(|o| o.target == target_key && o.span == (lo, hi) && o.is_decl)
            });

        entries.push(JsonValue::object([
            (
                "file",
                JsonValue::from(fpath.to_string_lossy().into_owned()),
            ),
            ("range", lsp_range_to_1based_json(lsp_range)),
            ("line_text", JsonValue::from(line_text)),
            ("is_definition", JsonValue::from(is_definition)),
        ]));
    }

    let total = entries.len();
    let limit = max_results.unwrap_or(100);
    let truncated = total > limit;
    if truncated {
        entries.truncate(limit);
    }
    let shown = entries.len();

    Ok(JsonValue::object([
        ("target", JsonValue::from(target)),
        ("symbol", JsonValue::from(symbol_name)),
        ("total", JsonValue::from(total)),
        ("shown", JsonValue::from(shown)),
        ("truncated", JsonValue::from(truncated)),
        ("references", JsonValue::Array(entries)),
    ]))
}

/// Query inherent methods, runtime trait impls, `comptime impl`s, implementing types
/// (when `target_name` is a trait), and optional `--why-not <Trait>` diagnostics.
pub fn query_impls(
    analyzer: &mut WorkspaceAnalyzer,
    root: &Path,
    target_name: &str,
    why_not_trait: Option<&str>,
    sysroot: Option<&Path>,
    cache_dir: Option<&Path>,
    overlays: &FileOverlays,
) -> Result<JsonValue, String> {
    let guard = overlays.apply_to_analyzer(analyzer);
    let result = query_impls_inner(
        analyzer,
        root,
        target_name,
        why_not_trait,
        sysroot,
        cache_dir,
        overlays,
    );
    guard.restore(analyzer);
    result
}

fn query_impls_inner(
    analyzer: &mut WorkspaceAnalyzer,
    root: &Path,
    target_name: &str,
    why_not_trait: Option<&str>,
    sysroot: Option<&Path>,
    cache_dir: Option<&Path>,
    overlays: &FileOverlays,
) -> Result<JsonValue, String> {
    let norm_root = normalize_path(root);
    let snap = analyzer.ensure_snapshot(&norm_root).clone();

    // Try authoritative FCU elaboration first when sysroot + cache_dir are available.
    let fcu_snap = try_prepare_fcu_snapshot(&norm_root, sysroot, cache_dir, overlays);
    if let Some(ref fcu_s) = fcu_snap {
        if let Some(json) = build_impls_from_fcu(&fcu_s.fcu, target_name, why_not_trait) {
            return Ok(json);
        }
    }

    // Fallback: HIR / SymbolIndex inspection (works even without full FCU elaboration).
    Ok(build_impls_from_index(
        &snap.index,
        target_name,
        why_not_trait,
    ))
}

fn build_impls_from_fcu(
    fcu: &Fcu,
    target_name: &str,
    why_not_trait: Option<&str>,
) -> Option<JsonValue> {
    let total_decls = fcu.decls.decl_count();
    let target_tail = short_tail(target_name);

    // Find matching nominal/trait declaration(s) in FCU.
    let mut matched_trait_decl: Option<DeclId> = None;
    let mut matched_type_decl: Option<DeclId> = None;
    for raw in 0..total_decls {
        let d = DeclId(raw);
        let Some(meta) = fcu.decls.meta(d) else {
            continue;
        };
        let dname = fcu.pool.sym_str(meta.name);
        let qpath = fcu.cold_meta.decl_path(d).unwrap_or_default();
        let exact = qpath == target_name
            || dname == target_name
            || qpath.ends_with(&format!(".{target_name}"))
            || dname == target_tail;
        if !exact {
            continue;
        }
        match meta.kind {
            DeclKind::Trait if matched_trait_decl.is_none() => matched_trait_decl = Some(d),
            DeclKind::Struct
            | DeclKind::Union
            | DeclKind::Enum
            | DeclKind::Newtype
            | DeclKind::TypeAlias
                if matched_type_decl.is_none() =>
            {
                matched_type_decl = Some(d);
            }
            _ => {}
        }
    }

    let mut inherent_methods: Vec<JsonValue> = Vec::new();
    let mut runtime_trait_impls: Vec<JsonValue> = Vec::new();
    let mut comptime_trait_impls: Vec<JsonValue> = Vec::new();
    let mut implementing_types: Vec<JsonValue> = Vec::new();

    let mut matched_any_impl = false;
    let mut seen_inherent: BTreeSet<(String, String)> = BTreeSet::new();

    for raw in 0..total_decls {
        let d = DeclId(raw);
        let Some(meta) = fcu.decls.meta(d) else {
            continue;
        };
        if meta.kind != DeclKind::Impl {
            continue;
        }
        let Some(hdr) = fcu.decls.impls.get(d.0) else {
            continue;
        };
        let subject_str = format_term(fcu, hdr.subject);
        let is_inherent =
            hdr.trait_decl.0 == DeclId::NONE_RAW || fcu.decls.meta(hdr.trait_decl).is_none();
        let trait_str = if is_inherent {
            String::new()
        } else {
            format_decl_name(fcu, hdr.trait_decl)
        };
        let methods = decode_decl_slice(&fcu.pool, hdr.methods);
        let phase_str = impl_phase_str(hdr.phase);
        let file_str = decl_file_path(fcu, d).unwrap_or_default();
        let named_str = hdr.named_impl.get().map(|s| fcu.pool.sym_str(s).to_owned());

        // Case 1: Target is a trait -> collect all implementing types.
        if let Some(tr_decl) = matched_trait_decl {
            if !is_inherent && hdr.trait_decl == tr_decl {
                matched_any_impl = true;
                let method_names: Vec<JsonValue> = methods
                    .iter()
                    .filter_map(|&m| {
                        fcu.decls
                            .meta(m)
                            .map(|mm| JsonValue::from(fcu.pool.sym_str(mm.name)))
                    })
                    .collect();
                let mut obj = vec![
                    ("target", JsonValue::from(subject_str.as_str())),
                    ("phase", JsonValue::from(phase_str)),
                    ("methods", JsonValue::Array(method_names)),
                    ("file", JsonValue::from(file_str.as_str())),
                ];
                if let Some(ref n) = named_str {
                    obj.push(("named", JsonValue::from(n.as_str())));
                }
                implementing_types.push(JsonValue::object(obj));
            }
        }

        // Case 2: Target is a type (nominal or primitive name matching `subject_str`).
        let subject_matches = type_name_matches(&subject_str, target_name, target_tail)
            || matched_type_decl.is_some_and(|td| term_head_is_decl(fcu, hdr.subject, td));

        if subject_matches {
            matched_any_impl = true;
            if is_inherent {
                for &m in &methods {
                    let Some(mmeta) = fcu.decls.meta(m) else {
                        continue;
                    };
                    let mname = fcu.pool.sym_str(mmeta.name).to_owned();
                    let msig = fcu
                        .decls
                        .sigs
                        .get(m.0)
                        .map(|s| format_term(fcu, s.sig))
                        .unwrap_or_default();
                    if !seen_inherent.insert((mname.clone(), msig.clone())) {
                        continue;
                    }
                    let mphase = decl_phase_str(mmeta.flags);
                    let mvis = if mmeta.flags.contains(DeclFlags::IS_PUBLIC) {
                        "pub"
                    } else {
                        "private"
                    };
                    inherent_methods.push(JsonValue::object([
                        ("name", JsonValue::from(mname)),
                        ("signature", JsonValue::from(msig)),
                        ("phase", JsonValue::from(mphase)),
                        ("visibility", JsonValue::from(mvis)),
                        ("file", JsonValue::from(file_str.as_str())),
                    ]));
                }
            } else {
                let method_entries: Vec<JsonValue> = methods
                    .iter()
                    .filter_map(|&m| {
                        let mmeta = fcu.decls.meta(m)?;
                        let mname = fcu.pool.sym_str(mmeta.name);
                        let msig = fcu
                            .decls
                            .sigs
                            .get(m.0)
                            .map(|s| format_term(fcu, s.sig))
                            .unwrap_or_default();
                        Some(JsonValue::object([
                            ("name", JsonValue::from(mname)),
                            ("signature", JsonValue::from(msig)),
                            ("phase", JsonValue::from(decl_phase_str(mmeta.flags))),
                        ]))
                    })
                    .collect();

                let decoded_clauses = decode_impl_clauses(&fcu.pool, hdr.clauses);
                let reqs: Vec<JsonValue> = decoded_clauses
                    .requirements
                    .iter()
                    .map(|c| JsonValue::from(format_clause_item(fcu, c)))
                    .collect();

                let mut impl_obj = vec![
                    ("trait", JsonValue::from(trait_str.as_str())),
                    ("target", JsonValue::from(subject_str.as_str())),
                    ("phase", JsonValue::from(phase_str)),
                    ("methods", JsonValue::Array(method_entries)),
                    ("constraints", JsonValue::Array(reqs)),
                    ("file", JsonValue::from(file_str.as_str())),
                ];
                if let Some(ref n) = named_str {
                    impl_obj.push(("named", JsonValue::from(n.as_str())));
                }
                let entry = JsonValue::object(impl_obj);
                match hdr.phase {
                    ImplPhase::Comptime => comptime_trait_impls.push(entry),
                    ImplPhase::Runtime => runtime_trait_impls.push(entry),
                    ImplPhase::Both => {
                        runtime_trait_impls.push(entry.clone());
                        comptime_trait_impls.push(entry);
                    }
                }
            }
        }
    }

    if matched_trait_decl.is_none()
        && matched_type_decl.is_none()
        && !matched_any_impl
        && why_not_trait.is_none()
    {
        return None;
    }

    let why_not_json = why_not_trait
        .map(|tr_name| diagnose_why_not_fcu(fcu, target_name, matched_type_decl, tr_name));

    let target_kind = if matched_trait_decl.is_some() {
        "trait"
    } else if matched_type_decl.is_some() {
        "type"
    } else {
        "unknown"
    };

    let mut fields = vec![
        ("target", JsonValue::from(target_name)),
        ("target_kind", JsonValue::from(target_kind)),
        ("source", JsonValue::from("fcu_elab")),
        ("inherent_methods", JsonValue::Array(inherent_methods)),
        ("runtime_trait_impls", JsonValue::Array(runtime_trait_impls)),
        (
            "comptime_trait_impls",
            JsonValue::Array(comptime_trait_impls),
        ),
        ("implementing_types", JsonValue::Array(implementing_types)),
    ];
    if let Some(wn) = why_not_json {
        fields.push(("why_not", wn));
    }
    Some(JsonValue::object(fields))
}

fn diagnose_why_not_fcu(
    fcu: &Fcu,
    target_name: &str,
    matched_type_decl: Option<DeclId>,
    trait_name: &str,
) -> JsonValue {
    let trait_tail = short_tail(trait_name);
    let target_tail = short_tail(target_name);
    let total_decls = fcu.decls.decl_count();

    let mut trait_decl: Option<DeclId> = None;
    for raw in 0..total_decls {
        let d = DeclId(raw);
        let Some(meta) = fcu.decls.meta(d) else {
            continue;
        };
        if meta.kind != DeclKind::Trait {
            continue;
        }
        let dname = fcu.pool.sym_str(meta.name);
        let qpath = fcu.cold_meta.decl_path(d).unwrap_or_default();
        if qpath == trait_name
            || dname == trait_name
            || qpath.ends_with(&format!(".{trait_name}"))
            || dname == trait_tail
        {
            trait_decl = Some(d);
            break;
        }
    }

    let Some(tr_id) = trait_decl else {
        return JsonValue::object([
            ("trait", JsonValue::from(trait_name)),
            ("target", JsonValue::from(target_name)),
            ("satisfied", JsonValue::from(false)),
            (
                "summary",
                JsonValue::from(format!("trait `{trait_name}` not found in loaded packages")),
            ),
            ("missing_items", JsonValue::Array(Vec::new())),
            ("unmet_constraints", JsonValue::Array(Vec::new())),
        ]);
    };

    // Gather required trait members + phases from `TraitHeaderData`.
    let mut required_members: Vec<(String, &'static str, &'static str)> = Vec::new();
    let mut super_constraints: Vec<String> = Vec::new();
    if let Some(tr_hdr) = fcu.decls.traits.get(tr_id.0) {
        let members = decode_decl_slice(&fcu.pool, tr_hdr.members);
        let phases = decode_phase_slice(&fcu.pool, tr_hdr.member_phases);
        for (idx, &m) in members.iter().enumerate() {
            if let Some(mmeta) = fcu.decls.meta(m) {
                let mname = fcu.pool.sym_str(mmeta.name).to_owned();
                let mkind = decl_kind_str(mmeta.kind);
                let mphase = phases
                    .get(idx)
                    .copied()
                    .map(impl_phase_str)
                    .unwrap_or_else(|| decl_phase_str(mmeta.flags));
                required_members.push((mname, mkind, mphase));
            }
        }
        for c in decode_clauses(&fcu.pool, tr_hdr.super_capabilities) {
            super_constraints.push(format_clause_item(fcu, &c));
        }
    }

    // Check existing impls of `tr_id` for `target_name`.
    let mut has_runtime_impl = false;
    let mut has_comptime_impl = false;
    let mut provided_members: BTreeSet<String> = BTreeSet::new();
    let mut impl_constraints: Vec<String> = Vec::new();
    let mut matching_impls: Vec<JsonValue> = Vec::new();

    for raw in 0..total_decls {
        let d = DeclId(raw);
        let Some(meta) = fcu.decls.meta(d) else {
            continue;
        };
        if meta.kind != DeclKind::Impl {
            continue;
        }
        let Some(hdr) = fcu.decls.impls.get(d.0) else {
            continue;
        };
        if hdr.trait_decl != tr_id {
            continue;
        }
        let subject_str = format_term(fcu, hdr.subject);
        let matches = type_name_matches(&subject_str, target_name, target_tail)
            || matched_type_decl.is_some_and(|td| term_head_is_decl(fcu, hdr.subject, td));
        if !matches {
            continue;
        }
        match hdr.phase {
            ImplPhase::Runtime => has_runtime_impl = true,
            ImplPhase::Comptime => has_comptime_impl = true,
            ImplPhase::Both => {
                has_runtime_impl = true;
                has_comptime_impl = true;
            }
        }
        for &m in &decode_decl_slice(&fcu.pool, hdr.methods) {
            if let Some(mm) = fcu.decls.meta(m) {
                provided_members.insert(fcu.pool.sym_str(mm.name).to_owned());
            }
        }
        for &a in &decode_decl_slice(&fcu.pool, hdr.assoc_recipes) {
            if let Some(am) = fcu.decls.meta(a) {
                provided_members.insert(fcu.pool.sym_str(am.name).to_owned());
            }
        }
        let decoded_clauses = decode_impl_clauses(&fcu.pool, hdr.clauses);
        for c in &decoded_clauses.requirements {
            impl_constraints.push(format_clause_item(fcu, c));
        }
        matching_impls.push(JsonValue::object([
            ("subject", JsonValue::from(subject_str)),
            ("phase", JsonValue::from(impl_phase_str(hdr.phase))),
            (
                "file",
                JsonValue::from(decl_file_path(fcu, d).unwrap_or_default()),
            ),
        ]));
    }

    let missing_items: Vec<JsonValue> = required_members
        .iter()
        .filter(|(name, _, _)| !provided_members.contains(name))
        .map(|(name, kind, phase)| {
            JsonValue::object([
                ("name", JsonValue::from(name.as_str())),
                ("kind", JsonValue::from(*kind)),
                ("phase", JsonValue::from(*phase)),
            ])
        })
        .collect();

    let mut unmet_constraints: Vec<JsonValue> = Vec::new();
    for sc in &super_constraints {
        unmet_constraints.push(JsonValue::from(format!("super-trait requirement: {sc}")));
    }
    for ic in &impl_constraints {
        unmet_constraints.push(JsonValue::from(format!("impl clause constraint: {ic}")));
    }

    let satisfied = (has_runtime_impl || has_comptime_impl) && missing_items.is_empty();
    let phase_coverage = match (has_runtime_impl, has_comptime_impl) {
        (true, true) => "both",
        (true, false) => "runtime_only",
        (false, true) => "comptime_only",
        (false, false) => "none",
    };

    let summary = if satisfied {
        if impl_constraints.is_empty() {
            format!(
                "`{target_name}` implements `{}` (phase: {phase_coverage})",
                format_decl_name(fcu, tr_id)
            )
        } else {
            format!(
                "`{target_name}` has a conditional impl of `{}` (phase: {phase_coverage}); check constraints: {}",
                format_decl_name(fcu, tr_id),
                impl_constraints.join(", ")
            )
        }
    } else if !has_runtime_impl && !has_comptime_impl {
        format!(
            "no `impl {} for {target_name}` found ({} required trait item(s) missing)",
            format_decl_name(fcu, tr_id),
            missing_items.len()
        )
    } else {
        format!(
            "partial impl of `{}` for `{target_name}` (phase: {phase_coverage}): missing {} item(s)",
            format_decl_name(fcu, tr_id),
            missing_items.len()
        )
    };

    JsonValue::object([
        ("trait", JsonValue::from(format_decl_name(fcu, tr_id))),
        ("target", JsonValue::from(target_name)),
        ("satisfied", JsonValue::from(satisfied)),
        ("phase_coverage", JsonValue::from(phase_coverage)),
        ("existing_impls", JsonValue::Array(matching_impls)),
        ("missing_items", JsonValue::Array(missing_items)),
        ("unmet_constraints", JsonValue::Array(unmet_constraints)),
        ("summary", JsonValue::from(summary)),
    ])
}

fn build_impls_from_index(
    index: &SymbolIndex,
    target_name: &str,
    why_not_trait: Option<&str>,
) -> JsonValue {
    let target_tail = short_tail(target_name);
    let mut inherent_methods: Vec<JsonValue> = Vec::new();
    let mut runtime_trait_impls: Vec<JsonValue> = Vec::new();
    let mut comptime_trait_impls: Vec<JsonValue> = Vec::new();
    let mut implementing_types: Vec<JsonValue> = Vec::new();
    let mut is_trait = false;

    for sym in index.all_symbols() {
        if (sym.name == target_name
            || sym.name == target_tail
            || qualified_symbol_name(sym) == target_name)
            && sym.kind == lsp_symbol_kind::INTERFACE
        {
            is_trait = true;
        }
        // Inherent methods attached to nominal types via `container_name`.
        if let Some(ref container) = sym.container_name {
            if (container == target_name || container == target_tail)
                && matches!(
                    sym.kind,
                    lsp_symbol_kind::METHOD | lsp_symbol_kind::FUNCTION
                )
            {
                let phase = if sym.detail.contains("comptime") {
                    "comptime"
                } else {
                    "runtime"
                };
                inherent_methods.push(JsonValue::object([
                    ("name", JsonValue::from(sym.name.as_str())),
                    ("signature", JsonValue::from(sym.detail.as_str())),
                    ("phase", JsonValue::from(phase)),
                    (
                        "visibility",
                        JsonValue::from(detect_visibility_from_detail(&sym.detail)),
                    ),
                    (
                        "file",
                        JsonValue::from(sym.file.to_string_lossy().into_owned()),
                    ),
                ]));
            }
        }
        // Impl blocks indexed as `impl Trait for Type` / `comptime impl Trait for Type`.
        if sym.name.starts_with("impl ")
            || sym.detail.starts_with("impl ")
            || sym.detail.starts_with("comptime impl ")
        {
            let is_ct =
                sym.detail.starts_with("comptime impl ") || sym.name.starts_with("comptime impl ");
            let header = sym
                .detail
                .strip_prefix("comptime impl ")
                .or_else(|| sym.detail.strip_prefix("impl "))
                .or_else(|| sym.name.strip_prefix("impl "))
                .unwrap_or(&sym.detail);
            if let Some((tr_part, ty_part)) = header.split_once(" for ") {
                let tr_clean = tr_part.trim();
                let ty_clean = ty_part.split(" where ").next().unwrap_or(ty_part).trim();
                let child_methods: Vec<JsonValue> = sym
                    .children
                    .iter()
                    .filter_map(|&k| index.symbol(k))
                    .map(|m| {
                        JsonValue::object([
                            ("name", JsonValue::from(m.name.as_str())),
                            ("signature", JsonValue::from(m.detail.as_str())),
                        ])
                    })
                    .collect();

                if type_name_matches(ty_clean, target_name, target_tail) {
                    let obj = JsonValue::object([
                        ("trait", JsonValue::from(tr_clean)),
                        ("target", JsonValue::from(ty_clean)),
                        (
                            "phase",
                            JsonValue::from(if is_ct { "comptime" } else { "runtime" }),
                        ),
                        ("methods", JsonValue::Array(child_methods.clone())),
                        (
                            "file",
                            JsonValue::from(sym.file.to_string_lossy().into_owned()),
                        ),
                    ]);
                    if is_ct {
                        comptime_trait_impls.push(obj);
                    } else {
                        runtime_trait_impls.push(obj);
                    }
                }
                if type_name_matches(tr_clean, target_name, target_tail) {
                    implementing_types.push(JsonValue::object([
                        ("target", JsonValue::from(ty_clean)),
                        (
                            "phase",
                            JsonValue::from(if is_ct { "comptime" } else { "runtime" }),
                        ),
                        ("methods", JsonValue::Array(child_methods)),
                        (
                            "file",
                            JsonValue::from(sym.file.to_string_lossy().into_owned()),
                        ),
                    ]));
                }
            }
        }
    }

    let why_not = why_not_trait.map(|tr_name| {
        let tr_tail = short_tail(tr_name);
        let trait_sym = index.all_symbols().into_iter().find(|s| {
            s.kind == lsp_symbol_kind::INTERFACE
                && (s.name == tr_name || s.name == tr_tail || qualified_symbol_name(s) == tr_name)
        });
        let required: Vec<String> = trait_sym
            .map(|ts| {
                ts.children
                    .iter()
                    .filter_map(|&k| index.symbol(k).map(|c| c.name.clone()))
                    .collect()
            })
            .unwrap_or_default();
        let has_rt = runtime_trait_impls.iter().any(|i| {
            i.get_str("trait")
                .is_some_and(|t| type_name_matches(t, tr_name, tr_tail))
        });
        let has_ct = comptime_trait_impls.iter().any(|i| {
            i.get_str("trait")
                .is_some_and(|t| type_name_matches(t, tr_name, tr_tail))
        });
        let satisfied = has_rt || has_ct;
        let missing: Vec<JsonValue> = if satisfied {
            Vec::new()
        } else {
            required
                .into_iter()
                .map(|m| {
                    JsonValue::object([
                        ("name", JsonValue::from(m)),
                        ("kind", JsonValue::from("method")),
                    ])
                })
                .collect()
        };
        JsonValue::object([
            ("trait", JsonValue::from(tr_name)),
            ("target", JsonValue::from(target_name)),
            ("satisfied", JsonValue::from(satisfied)),
            (
                "phase_coverage",
                JsonValue::from(match (has_rt, has_ct) {
                    (true, true) => "both",
                    (true, false) => "runtime_only",
                    (false, true) => "comptime_only",
                    (false, false) => "none",
                }),
            ),
            ("missing_items", JsonValue::Array(missing)),
            ("unmet_constraints", JsonValue::Array(Vec::new())),
            (
                "summary",
                JsonValue::from(if satisfied {
                    format!("`{target_name}` implements `{tr_name}` (HIR index)")
                } else {
                    format!("no `impl {tr_name} for {target_name}` found in HIR index")
                }),
            ),
        ])
    });

    let mut fields = vec![
        ("target", JsonValue::from(target_name)),
        (
            "target_kind",
            JsonValue::from(if is_trait { "trait" } else { "type" }),
        ),
        ("source", JsonValue::from("hir_fallback")),
        ("inherent_methods", JsonValue::Array(inherent_methods)),
        ("runtime_trait_impls", JsonValue::Array(runtime_trait_impls)),
        (
            "comptime_trait_impls",
            JsonValue::Array(comptime_trait_impls),
        ),
        ("implementing_types", JsonValue::Array(implementing_types)),
    ];
    if let Some(wn) = why_not {
        fields.push(("why_not", wn));
    }
    JsonValue::object(fields)
}

/// Query elaborated type, signature, phase, error row, effect row, and implicit/clause
/// metadata at 1-based `(line, col)` in `file`.
///
/// Uses FCU elaboration (`source: "fcu_elab"`) whenever the enclosing package elaborates
/// cleanly, gracefully falling back to HIR/resolve metadata (`source: "hir_fallback"`).
pub fn query_type(
    analyzer: &mut WorkspaceAnalyzer,
    file: &Path,
    line: usize,
    col: usize,
    sysroot: Option<&Path>,
    cache_dir: Option<&Path>,
    overlays: &FileOverlays,
) -> Result<JsonValue, String> {
    let guard = overlays.apply_to_analyzer(analyzer);
    let result = query_type_inner(analyzer, file, line, col, sysroot, cache_dir, overlays);
    guard.restore(analyzer);
    result
}

fn query_type_inner(
    analyzer: &mut WorkspaceAnalyzer,
    file: &Path,
    line: usize,
    col: usize,
    sysroot: Option<&Path>,
    cache_dir: Option<&Path>,
    overlays: &FileOverlays,
) -> Result<JsonValue, String> {
    let norm = normalize_path(file);
    let Some((text, line_idx)) = analyzer.file_text(&norm) else {
        return Err(format!("cannot read '{}'", file.display()));
    };
    let pos = cli_pos_to_lsp(line, col);
    let offset = line_idx.position_to_offset(&text, pos);
    let snap = analyzer.ensure_snapshot(&norm).clone();

    let occ = snap.index.occurrence_at(&norm, offset).cloned();
    let sym = occ
        .as_ref()
        .and_then(|o| snap.index.symbol(o.target))
        .cloned();
    let hover = analyzer.hover(&norm, pos);

    let symbol_name = sym
        .as_ref()
        .map(|s| s.name.clone())
        .or_else(|| word_at_offset(&text, offset))
        .unwrap_or_default();
    let qualified_name = sym
        .as_ref()
        .map(qualified_symbol_name)
        .unwrap_or_else(|| symbol_name.clone());

    let mut ty_str = sym
        .as_ref()
        .map(|s| s.detail.clone())
        .or_else(|| {
            hover
                .as_ref()
                .and_then(|h| h.get("contents"))
                .and_then(|c| c.get_str("value"))
                .map(extract_code_fence_signature)
        })
        .unwrap_or_default();
    let mut phase = if ty_str.contains("pure comptime") {
        "pure comptime".to_owned()
    } else if ty_str.contains("comptime") {
        "comptime".to_owned()
    } else {
        "runtime".to_owned()
    };
    let mut error_row: Option<String> = None;
    let mut effect_row: Option<String> = None;
    let mut safety_level: Option<String> = None;
    let mut purity_tier: Option<String> = None;
    let mut implicit_params: Vec<JsonValue> = Vec::new();
    let mut dispatch_target: Option<String> = None;
    let mut source = "hir_fallback";

    // Enrich with local nominal type hint if this is a local variable / parameter.
    if let Some(ref s) = sym {
        if let Some(&nom_def) = snap.index.local_type_hints.get(&s.key) {
            if let Some(nom_sym) = snap.index.symbol(SymbolKey::Def(nom_def)) {
                if ty_str.is_empty() || !ty_str.contains(':') {
                    ty_str = nom_sym.name.clone();
                }
            }
        }
    }

    // Attempt FCU elaboration on enclosing package to upgrade to `fcu_elab` precision!
    let pkg_root = analyzer.find_package_root(&norm);
    if let Some(fcu_s) = try_prepare_fcu_snapshot(&pkg_root, sysroot, cache_dir, overlays) {
        if let Some(decl_id) = match_fcu_decl_for_symbol(&fcu_s.fcu, &qualified_name, &symbol_name)
        {
            source = "fcu_elab";
            dispatch_target = Some(format_decl_name(&fcu_s.fcu, decl_id));
            if let Some(meta) = fcu_s.fcu.decls.meta(decl_id) {
                phase = decl_phase_str(meta.flags).to_owned();
            }
            if let Some(sig_data) = fcu_s.fcu.decls.sigs.get(decl_id.0) {
                ty_str = format_term(&fcu_s.fcu, sig_data.sig);
                safety_level = Some(sig_data.safety_level.sexpr_name().to_owned());
                if is_comptime_fn_signature(&fcu_s.fcu, sig_data.sig) && phase == "runtime" {
                    phase = "comptime".to_owned();
                }
                let (_, err_r, eff_r, _, _) = inspect_fn_signature(&fcu_s.fcu, sig_data.sig);
                if err_r != TermId::EMPTY_ROW {
                    error_row = Some(format_term(&fcu_s.fcu, err_r));
                }
                if eff_r != TermId::EMPTY_ROW {
                    effect_row = Some(format_term(&fcu_s.fcu, eff_r));
                }
                for p in fcu_tyres::decode_param_decls(&fcu_s.fcu.pool, sig_data.type_params) {
                    let pname = p
                        .name
                        .get()
                        .map(|s| fcu_s.fcu.pool.sym_str(s))
                        .unwrap_or("_");
                    let pty = format_term(&fcu_s.fcu, p.domain);
                    implicit_params.push(JsonValue::object([
                        ("name", JsonValue::from(pname)),
                        ("type", JsonValue::from(pty)),
                    ]));
                }
            } else if let Some(cv) = fcu_s.fcu.decls.consts.get(decl_id.0) {
                ty_str = format_term(&fcu_s.fcu, cv.ty);
                let (err_r, eff_r) = extract_result_rows(&fcu_s.fcu, cv.ty);
                if err_r != TermId::EMPTY_ROW {
                    error_row = Some(format_term(&fcu_s.fcu, err_r));
                }
                if eff_r != TermId::EMPTY_ROW {
                    effect_row = Some(format_term(&fcu_s.fcu, eff_r));
                }
            } else if let Some(st) = fcu_s.fcu.decls.statics.get(decl_id.0) {
                ty_str = format_term(&fcu_s.fcu, st.ty);
            } else if let Some(al) = fcu_s.fcu.decls.aliases.get(decl_id.0) {
                ty_str = format_term(&fcu_s.fcu, al.target_ty);
            }

            if let Some(&sid) = fcu_s.fcu.decls.verify_summaries.get(decl_id.0) {
                if let Some(summary) = fcu_s.fcu.summaries.get(sid) {
                    purity_tier = Some(summary.purity_tier_enum().sexpr_name().to_owned());
                    safety_level = Some(summary.safety_level_enum().sexpr_name().to_owned());
                    if summary.error_row != TermId::EMPTY_ROW && summary.error_row != TermId(0) {
                        error_row = Some(format_term(&fcu_s.fcu, summary.error_row));
                    }
                    if summary.effect_row != TermId::EMPTY_ROW && summary.effect_row != TermId(0) {
                        effect_row = Some(format_term(&fcu_s.fcu, summary.effect_row));
                    }
                }
            }
        }
    }

    let range_json = occ
        .as_ref()
        .map(|o| lsp_range_to_1based_json(line_idx.span_to_range(&text, o.span.0, o.span.1)))
        .unwrap_or_else(|| {
            JsonValue::object([
                ("line", JsonValue::from(line)),
                ("col", JsonValue::from(col)),
                ("end_line", JsonValue::from(line)),
                ("end_col", JsonValue::from(col)),
            ])
        });

    let mut fields = vec![
        ("file", JsonValue::from(norm.to_string_lossy().into_owned())),
        ("line", JsonValue::from(line)),
        ("col", JsonValue::from(col)),
        ("range", range_json),
        ("symbol", JsonValue::from(symbol_name)),
        ("qualified_name", JsonValue::from(qualified_name)),
        ("type", JsonValue::from(ty_str)),
        ("phase", JsonValue::from(phase)),
        ("source", JsonValue::from(source)),
        ("implicit_params", JsonValue::Array(implicit_params)),
    ];
    if let Some(er) = error_row {
        fields.push(("error_row", JsonValue::from(er)));
    }
    if let Some(ef) = effect_row {
        fields.push(("effect_row", JsonValue::from(ef)));
    }
    if let Some(sl) = safety_level {
        fields.push(("safety", JsonValue::from(sl)));
    }
    if let Some(pt) = purity_tier {
        fields.push(("purity", JsonValue::from(pt)));
    }
    if let Some(dt) = dispatch_target {
        fields.push(("dispatch_target", JsonValue::from(dt)));
    }
    if let Some(ref s) = sym {
        fields.push(("kind", JsonValue::from(symbol_kind_name(s.kind))));
        if let Some(ref doc) = s.doc {
            fields.push(("doc", JsonValue::from(doc.as_str())));
        }
    }
    Ok(JsonValue::object(fields))
}

/// Render human-readable text output for any `luna query <kind>` JSON payload.
pub fn render_query_text(kind: &str, json: &JsonValue) -> String {
    let mut out = String::new();
    match kind {
        "symbol" => {
            let symbols = json.get_array("symbols").unwrap_or(&[]);
            let total = json.get_i64("total").unwrap_or(symbols.len() as i64);
            let shown = json.get_i64("shown").unwrap_or(symbols.len() as i64);
            let truncated = json.get_bool("truncated").unwrap_or(false);
            if symbols.is_empty() {
                out.push_str("No matching symbols found.\n");
                return out;
            }
            for s in symbols {
                let k = s.get_str("kind").unwrap_or("symbol");
                let qn = s
                    .get_str("qualified_name")
                    .or_else(|| s.get_str("name"))
                    .unwrap_or("");
                let file = s.get_str("file").unwrap_or("");
                let line = s.get("range").and_then(|r| r.get_i64("line")).unwrap_or(1);
                let col = s.get("range").and_then(|r| r.get_i64("col")).unwrap_or(1);
                let sig = s.get_str("signature").unwrap_or("");
                out.push_str(&format!("[{k}] {qn}  {file}:{line}:{col}\n"));
                if !sig.is_empty() {
                    out.push_str(&format!("    {sig}\n"));
                }
            }
            if truncated {
                out.push_str(&format!("... showing {shown} of {total} symbols\n"));
            }
        }
        "def" => {
            if !json.get_bool("found").unwrap_or(false) {
                out.push_str("No definition found at cursor.\n");
                return out;
            }
            let sym = json.get_str("symbol").unwrap_or("");
            let k = json.get_str("kind").unwrap_or("symbol");
            let file = json.get_str("file").unwrap_or("");
            let line = json
                .get("range")
                .and_then(|r| r.get_i64("line"))
                .unwrap_or(1);
            let col = json
                .get("range")
                .and_then(|r| r.get_i64("col"))
                .unwrap_or(1);
            let sig = json.get_str("signature").unwrap_or("");
            out.push_str(&format!("[{k}] {sym}  {file}:{line}:{col}\n"));
            if !sig.is_empty() {
                out.push_str(&format!("signature: {sig}\n"));
            }
            if let Some(doc) = json.get_str("doc") {
                out.push_str(&format!("doc: {doc}\n"));
            }
        }
        "refs" => {
            let refs = json.get_array("references").unwrap_or(&[]);
            let sym = json.get_str("symbol").unwrap_or("");
            let total = json.get_i64("total").unwrap_or(refs.len() as i64);
            let shown = json.get_i64("shown").unwrap_or(refs.len() as i64);
            let truncated = json.get_bool("truncated").unwrap_or(false);
            out.push_str(&format!("References for `{sym}` ({total} total):\n"));
            for r in refs {
                let file = r.get_str("file").unwrap_or("");
                let line = r
                    .get("range")
                    .and_then(|rg| rg.get_i64("line"))
                    .unwrap_or(1);
                let col = r.get("range").and_then(|rg| rg.get_i64("col")).unwrap_or(1);
                let tag = if r.get_bool("is_definition").unwrap_or(false) {
                    " [def]"
                } else {
                    ""
                };
                let lt = r.get_str("line_text").unwrap_or("");
                out.push_str(&format!("  {file}:{line}:{col}{tag}: {lt}\n"));
            }
            if truncated {
                out.push_str(&format!("... showing {shown} of {total} references\n"));
            }
        }
        "impls" => {
            let target = json.get_str("target").unwrap_or("");
            let src = json.get_str("source").unwrap_or("hir_fallback");
            out.push_str(&format!(
                "Implementations for `{target}` (source: {src}):\n"
            ));

            let inherent = json.get_array("inherent_methods").unwrap_or(&[]);
            if !inherent.is_empty() {
                out.push_str(&format!("\nInherent methods ({}):\n", inherent.len()));
                for m in inherent {
                    let name = m.get_str("name").unwrap_or("");
                    let phase = m.get_str("phase").unwrap_or("runtime");
                    let sig = m.get_str("signature").unwrap_or("");
                    out.push_str(&format!("  [{phase}] {name}: {sig}\n"));
                }
            }

            let rt = json.get_array("runtime_trait_impls").unwrap_or(&[]);
            if !rt.is_empty() {
                out.push_str(&format!("\nRuntime trait impls ({}):\n", rt.len()));
                for imp in rt {
                    let tr = imp.get_str("trait").unwrap_or("");
                    let file = imp.get_str("file").unwrap_or("");
                    out.push_str(&format!("  impl {tr} for {target}  ({file})\n"));
                }
            }

            let ct = json.get_array("comptime_trait_impls").unwrap_or(&[]);
            if !ct.is_empty() {
                out.push_str(&format!("\nComptime trait impls ({}):\n", ct.len()));
                for imp in ct {
                    let tr = imp.get_str("trait").unwrap_or("");
                    let file = imp.get_str("file").unwrap_or("");
                    out.push_str(&format!("  comptime impl {tr} for {target}  ({file})\n"));
                }
            }

            let impl_types = json.get_array("implementing_types").unwrap_or(&[]);
            if !impl_types.is_empty() {
                out.push_str(&format!("\nImplementing types ({}):\n", impl_types.len()));
                for it in impl_types {
                    let ty = it.get_str("target").unwrap_or("");
                    let phase = it.get_str("phase").unwrap_or("runtime");
                    out.push_str(&format!("  [{phase}] {ty}\n"));
                }
            }

            if let Some(wn) = json.get("why_not") {
                out.push_str("\nWhy-not analysis:\n");
                if let Some(summary) = wn.get_str("summary") {
                    out.push_str(&format!("  {summary}\n"));
                }
                if let Some(missing) = wn.get_array("missing_items") {
                    if !missing.is_empty() {
                        out.push_str("  missing items:\n");
                        for m in missing {
                            let name = m.get_str("name").unwrap_or("");
                            let mk = m.get_str("kind").unwrap_or("item");
                            let ph = m.get_str("phase").unwrap_or("runtime");
                            out.push_str(&format!("    - [{mk}/{ph}] {name}\n"));
                        }
                    }
                }
                if let Some(unmet) = wn.get_array("unmet_constraints") {
                    if !unmet.is_empty() {
                        out.push_str("  constraints:\n");
                        for c in unmet {
                            if let Some(s) = c.as_str() {
                                out.push_str(&format!("    - {s}\n"));
                            }
                        }
                    }
                }
            }
        }
        "type" => {
            let sym = json.get_str("symbol").unwrap_or("");
            let ty = json.get_str("type").unwrap_or("<unknown>");
            let phase = json.get_str("phase").unwrap_or("runtime");
            let src = json.get_str("source").unwrap_or("hir_fallback");
            out.push_str(&format!("{sym}: {ty}\n"));
            out.push_str(&format!("  phase: {phase} (source: {src})\n"));
            if let Some(er) = json.get_str("error_row") {
                out.push_str(&format!("  error_row: {er}\n"));
            }
            if let Some(ef) = json.get_str("effect_row") {
                out.push_str(&format!("  effect_row: {ef}\n"));
            }
            if let Some(sf) = json.get_str("safety") {
                out.push_str(&format!("  safety: {sf}\n"));
            }
            if let Some(pt) = json.get_str("purity") {
                out.push_str(&format!("  purity: {pt}\n"));
            }
            if let Some(dt) = json.get_str("dispatch_target") {
                out.push_str(&format!("  dispatch_target: {dt}\n"));
            }
        }
        _ => {
            out.push_str(&json.to_json_string());
            out.push('\n');
        }
    }
    out
}

// ── Shared Helpers ──────────────────────────────────────────────────────────

pub(crate) fn cli_pos_to_lsp(line: usize, col: usize) -> LspPosition {
    LspPosition::new(line.saturating_sub(1) as u32, col.saturating_sub(1) as u32)
}

pub(crate) fn lsp_range_to_1based_json(r: LspRange) -> JsonValue {
    JsonValue::object([
        ("line", JsonValue::from(r.start.line as usize + 1)),
        ("col", JsonValue::from(r.start.character as usize + 1)),
        ("end_line", JsonValue::from(r.end.line as usize + 1)),
        ("end_col", JsonValue::from(r.end.character as usize + 1)),
    ])
}

fn empty_range_json() -> JsonValue {
    JsonValue::object([
        ("line", JsonValue::from(1usize)),
        ("col", JsonValue::from(1usize)),
        ("end_line", JsonValue::from(1usize)),
        ("end_col", JsonValue::from(1usize)),
    ])
}

fn symbol_range_1based(
    analyzer: &WorkspaceAnalyzer,
    file: &Path,
    span: (usize, usize),
) -> JsonValue {
    if let Some((text, line_idx)) = analyzer.file_text(file) {
        lsp_range_to_1based_json(line_idx.span_to_range(&text, span.0, span.1))
    } else {
        empty_range_json()
    }
}

pub(crate) fn parse_file_line_col(spec: &str) -> Option<(&str, usize, usize)> {
    let (head, col_str) = spec.rsplit_once(':')?;
    let (file_str, line_str) = head.rsplit_once(':')?;
    let line = line_str.parse::<usize>().ok()?;
    let col = col_str.parse::<usize>().ok()?;
    if file_str.is_empty() || line == 0 || col == 0 {
        return None;
    }
    Some((file_str, line, col))
}

fn find_symbol_by_name<'a>(index: &'a SymbolIndex, target: &str) -> Option<&'a SymbolInfo> {
    let mut exact_user: Option<&SymbolInfo> = None;
    let mut exact_any: Option<&SymbolInfo> = None;
    let mut tail_match: Option<&SymbolInfo> = None;
    let tail = short_tail(target);

    for sym in index.all_symbols() {
        if matches!(sym.key, SymbolKey::Local { .. }) {
            continue;
        }
        let qn = qualified_symbol_name(sym);
        if qn == target || sym.name == target {
            if sym.is_user_pkg {
                exact_user = Some(sym);
                break;
            }
            if exact_any.is_none() {
                exact_any = Some(sym);
            }
        } else if sym.name == tail && tail_match.is_none() {
            tail_match = Some(sym);
        }
    }
    exact_user.or(exact_any).or(tail_match)
}

fn qualified_symbol_name(sym: &SymbolInfo) -> String {
    match sym.container_name.as_deref() {
        Some(c) if !c.is_empty() => format!("{c}.{}", sym.name),
        _ => sym.name.clone(),
    }
}

fn short_tail(name: &str) -> &str {
    name.rsplit('.').next().unwrap_or(name)
}

fn symbol_kind_name(kind: u32) -> &'static str {
    match kind {
        lsp_symbol_kind::FILE => "file",
        lsp_symbol_kind::MODULE => "module",
        lsp_symbol_kind::NAMESPACE => "namespace",
        lsp_symbol_kind::PACKAGE => "package",
        lsp_symbol_kind::CLASS => "class",
        lsp_symbol_kind::METHOD => "method",
        lsp_symbol_kind::PROPERTY => "property",
        lsp_symbol_kind::FIELD => "field",
        lsp_symbol_kind::CONSTRUCTOR => "constructor",
        lsp_symbol_kind::ENUM => "enum",
        lsp_symbol_kind::INTERFACE => "trait",
        lsp_symbol_kind::FUNCTION => "fn",
        lsp_symbol_kind::VARIABLE => "var",
        lsp_symbol_kind::CONSTANT => "const",
        lsp_symbol_kind::TYPE_PARAMETER => "type_param",
        lsp_symbol_kind::ENUM_MEMBER => "variant",
        lsp_symbol_kind::STRUCT => "struct",
        lsp_symbol_kind::EVENT => "effect",
        lsp_symbol_kind::OPERATOR => "operator",
        _ => "symbol",
    }
}

fn detect_visibility_from_detail(detail: &str) -> &'static str {
    if detail.trim_start().starts_with("pub ") {
        "pub"
    } else {
        "private"
    }
}

fn infer_package_name(sym: &SymbolInfo) -> String {
    if let Some(ref c) = sym.container_name {
        if let Some(first) = c.split('.').next() {
            if !first.is_empty() {
                return first.to_owned();
            }
        }
    }
    if !sym.is_user_pkg {
        for part in sym.file.components() {
            let s = part.as_os_str().to_string_lossy();
            if matches!(
                s.as_ref(),
                "builtin" | "meta" | "attrs" | "build" | "std" | "verification"
            ) {
                return s.into_owned();
            }
        }
    }
    "workspace".to_owned()
}

fn matches_glob_or_substr(pattern_lower: &str, candidate_lower: &str) -> bool {
    if !pattern_lower.contains('*') {
        return candidate_lower.contains(pattern_lower);
    }
    let parts: Vec<&str> = pattern_lower.split('*').filter(|p| !p.is_empty()).collect();
    let mut cursor = candidate_lower;
    for part in parts {
        let Some(idx) = cursor.find(part) else {
            return false;
        };
        cursor = &cursor[idx + part.len()..];
    }
    true
}

fn extract_line_text(text: &str, line_idx_0: usize) -> String {
    text.lines()
        .nth(line_idx_0)
        .map(|l| l.trim().to_owned())
        .unwrap_or_default()
}

fn word_at_offset(src: &str, offset: usize) -> Option<String> {
    let bytes = src.as_bytes();
    let is_id = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    let mut start = offset.min(bytes.len());
    if start == bytes.len() || !is_id(bytes[start]) {
        if start > 0 && is_id(bytes[start - 1]) {
            start -= 1;
        } else {
            return None;
        }
    }
    while start > 0 && is_id(bytes[start - 1]) {
        start -= 1;
    }
    let mut end = start;
    while end < bytes.len() && is_id(bytes[end]) {
        end += 1;
    }
    (end > start).then(|| src[start..end].to_owned())
}

fn extract_code_fence_signature(md: &str) -> String {
    if let Some(after) = md.strip_prefix("```flurry\n") {
        if let Some((sig, _)) = after.split_once("\n```") {
            return sig.trim().to_owned();
        }
    }
    md.lines().next().unwrap_or("").trim().to_owned()
}

fn try_prepare_fcu_snapshot(
    entry: &Path,
    sysroot: Option<&Path>,
    cache_dir: Option<&Path>,
    overlays: &FileOverlays,
) -> Option<FcuInspectSnapshot> {
    let resolved_sysroot = match sysroot {
        Some(s) => s.to_path_buf(),
        None => resolve_sysroot(None, false, SysrootContext::Package, Some(entry))
            .ok()
            .flatten()?,
    };
    let resolved_cache = cache_dir
        .map(Path::to_path_buf)
        .unwrap_or_else(|| std::env::temp_dir().join("luna-agent-cache"));
    let mat = materialize_overlay_workspace(entry, overlays).ok()?;
    prepare_fcu_inspect_snapshot(
        &mat.effective_entry,
        &resolved_sysroot,
        &resolved_cache,
        2,
        false,
    )
    .ok()
}

fn match_fcu_decl_for_symbol(fcu: &Fcu, qualified_name: &str, simple_name: &str) -> Option<DeclId> {
    if simple_name.is_empty() && qualified_name.is_empty() {
        return None;
    }
    let mut suffix_match: Option<DeclId> = None;
    let mut simple_match: Option<DeclId> = None;

    for raw in 0..fcu.decls.decl_count() {
        let d = DeclId(raw);
        let Some(meta) = fcu.decls.meta(d) else {
            continue;
        };
        if matches!(meta.kind, DeclKind::Impl | DeclKind::Module) {
            continue;
        }
        let dname = fcu.pool.sym_str(meta.name);
        if let Some(qpath) = fcu.cold_meta.decl_path(d) {
            if !qualified_name.is_empty() && qpath == qualified_name {
                return Some(d);
            }
            if !qualified_name.is_empty()
                && qpath.ends_with(&format!(".{qualified_name}"))
                && suffix_match.is_none()
            {
                suffix_match = Some(d);
            }
        }
        if !simple_name.is_empty() && dname == simple_name && simple_match.is_none() {
            simple_match = Some(d);
        }
    }
    suffix_match.or(simple_match)
}

fn type_name_matches(rendered: &str, target: &str, target_tail: &str) -> bool {
    let base = rendered
        .split('<')
        .next()
        .unwrap_or(rendered)
        .trim_start_matches('*')
        .trim_start_matches('?')
        .trim();
    base == target
        || base == target_tail
        || base.ends_with(&format!(".{target}"))
        || base.ends_with(&format!(".{target_tail}"))
}

fn term_head_is_decl(fcu: &Fcu, term: TermId, expected: DeclId) -> bool {
    matches!(
        fcu.pool.view(term),
        semantic_pool::TermData::Nominal { decl, .. }
            | semantic_pool::TermData::NormalForm { head: decl, .. }
            if decl == expected
    )
}

pub(crate) fn impl_phase_str(phase: ImplPhase) -> &'static str {
    match phase {
        ImplPhase::Runtime => "runtime",
        ImplPhase::Comptime => "comptime",
        ImplPhase::Both => "both",
    }
}

pub(crate) fn decl_phase_str(flags: DeclFlags) -> &'static str {
    if flags.contains(DeclFlags::IS_PURE) && flags.contains(DeclFlags::IS_COMPTIME) {
        "pure comptime"
    } else if flags.contains(DeclFlags::IS_COMPTIME) {
        "comptime"
    } else {
        "runtime"
    }
}

pub(crate) fn decl_kind_str(kind: DeclKind) -> &'static str {
    match kind {
        DeclKind::Function => "fn",
        DeclKind::Method => "method",
        DeclKind::OpenFn => "open_fn",
        DeclKind::Struct => "struct",
        DeclKind::Union => "union",
        DeclKind::Enum => "enum",
        DeclKind::Newtype => "newtype",
        DeclKind::TypeAlias => "typealias",
        DeclKind::Trait => "trait",
        DeclKind::Impl => "impl",
        DeclKind::AssocType => "assoc_type",
        DeclKind::AssocConst => "assoc_const",
        DeclKind::Const => "const",
        DeclKind::Static => "static",
        DeclKind::Effect => "effect",
        DeclKind::EffectOp => "effect_op",
        DeclKind::NormalFormHead => "normal_form_head",
        DeclKind::CodeGenerator => "code_generator",
        DeclKind::PatternGenerator => "pattern_generator",
        DeclKind::DataConsumer => "data_consumer",
        DeclKind::ComptimeBlock => "comptime_block",
        DeclKind::Test => "test",
        DeclKind::Module => "module",
        DeclKind::SyntheticEnum => "synthetic_enum",
        DeclKind::SyntheticStruct => "synthetic_struct",
        DeclKind::WhereTemplate => "where_template",
    }
}

pub(crate) fn decl_file_path(fcu: &Fcu, decl: DeclId) -> Option<String> {
    if let Some((_, span)) = fcu.cold_meta.reflection_span(decl) {
        if let Some((path, _)) = fcu.cold_meta.lookup_file_and_line(span.start) {
            return Some(path);
        }
    }
    if let Some(cd) = fcu.decls.cold_diag.get(decl.0) {
        if let Some((path, _)) = fcu.cold_meta.lookup_file_and_line(cd.span.start) {
            return Some(path);
        }
    }
    None
}

fn format_clause_item(fcu: &Fcu, item: &ClauseItem) -> String {
    match item {
        ClauseItem::TraitArg(t) => format_term(fcu, *t),
        ClauseItem::TraitBound {
            subject,
            trait_id,
            trait_args,
        } => {
            let subj = format_term(fcu, *subject);
            let tr = format_decl_name(fcu, *trait_id);
            if trait_args.is_empty() {
                format!("{subj} :- {tr}")
            } else {
                let args: Vec<String> = trait_args.iter().map(|&a| format_term(fcu, a)).collect();
                format!("{subj} :- {tr}<{}>", args.join(", "))
            }
        }
        ClauseItem::NotTraitBound {
            subject, trait_id, ..
        } => format!(
            "not ({} :- {})",
            format_term(fcu, *subject),
            format_decl_name(fcu, *trait_id)
        ),
        ClauseItem::TypeEq { left, right } => {
            format!(
                "{} == {}",
                format_term(fcu, *left),
                format_term(fcu, *right)
            )
        }
        ClauseItem::TypeNeq { left, right } => {
            format!(
                "{} != {}",
                format_term(fcu, *left),
                format_term(fcu, *right)
            )
        }
        ClauseItem::Subtype { sub, sup } => {
            format!("{} <: {}", format_term(fcu, *sub), format_term(fcu, *sup))
        }
        ClauseItem::ComptimePred { expr, expected } => {
            if *expected {
                format_term(fcu, *expr)
            } else {
                format!("not ({})", format_term(fcu, *expr))
            }
        }
        ClauseItem::TypePred {
            pred,
            subject,
            expected,
        } => {
            let p = fcu.pool.sym_str(*pred);
            let s = format_term(fcu, *subject);
            if *expected {
                format!("Type.predicates.{p}({s})")
            } else {
                format!("not Type.predicates.{p}({s})")
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_file_line_col_targets() {
        assert_eq!(
            parse_file_line_col("src/main.fl:12:5"),
            Some(("src/main.fl", 12, 5))
        );
        assert_eq!(parse_file_line_col("std.vec.Vec"), None);
        assert_eq!(parse_file_line_col("a.fl:0:1"), None);
    }

    #[test]
    fn queries_symbols_defs_and_refs_on_in_memory_document() {
        let dir = std::env::temp_dir().join(format!("luna-query-unit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("main.fl");
        let src = "pub struct Widget {\n    pub count: i32,\n}\n\npub fn make_widget() -> Widget {\n    Widget { count: 1 }\n}\n";
        std::fs::write(&file, src).unwrap();

        let mut analyzer = create_oneshot_analyzer(&file, None);
        let syms = query_symbol(&mut analyzer, &file, "Widget", Some(10)).expect("query_symbol");
        assert!(syms.get_i64("total").unwrap() >= 1);
        let text = render_query_text("symbol", &syms);
        assert!(text.contains("Widget"));

        let def = query_def(&mut analyzer, &file, 5, 25, &FileOverlays::new()).expect("query_def");
        assert_eq!(def.get_bool("found"), Some(true));
        assert_eq!(def.get_str("symbol"), Some("Widget"));

        let refs = query_refs(
            &mut analyzer,
            &file,
            "Widget",
            Some(20),
            &FileOverlays::new(),
        )
        .expect("query_refs");
        assert!(refs.get_i64("total").unwrap() >= 2);
        let refs_text = render_query_text("refs", &refs);
        assert!(refs_text.contains("Widget"));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
