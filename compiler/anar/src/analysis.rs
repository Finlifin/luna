//! Live workspace analyzer, in-memory buffer overlays, multi-package HIR lowering,
//! and LSP query providers for `luna lsp`.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use diagnostic::{DiagnosticContext, FlurryError, Level};
use hir::{HirArena, Package};
use lex::{TokenKind, lex};
use parse::parser::Parser;
use pkg_manifest::manifest::{self, ResolveOptions, ResolvedGraph};
use rustc_span::source_map::{FilePathMapping, SourceMap};
use rustc_span::{BytePos, FileName, RealFileName};
use symbol::DefId;
use vfs::Vfs;

use crate::index::{
    IndexBuilder, LoweredPackageInput, SymbolIndex, SymbolInfo, SymbolKey, build_semantic_tokens,
    lexical_fallback_symbols, lexical_local_types_before, lsp_completion_kind,
    span_to_file_offsets,
};
use crate::json::JsonValue;
use crate::position::{
    LineIndex, LspPosition, LspRange, apply_content_changes, path_to_uri, uri_to_path,
};

const SYSROOT_PACKAGES: &[(&str, bool)] = &[
    ("builtin", true),
    ("meta", true),
    ("build", true),
    ("attrs", true),
    ("verification", true),
    ("std", false),
];

const IGNORED_DIRS: &[&str] = &[
    ".git",
    "target",
    ".cache",
    ".vscode",
    ".idea",
    "node_modules",
    "eco",
];

/// LSP Diagnostic severity codes.
pub mod lsp_severity {
    pub const ERROR: u32 = 1;

    pub const WARNING: u32 = 2;

    pub const INFORMATION: u32 = 3;

    pub const HINT: u32 = 4;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelatedDiagInfo {
    pub file: PathBuf,
    pub range: LspRange,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LspDiagnostic {
    pub range: LspRange,
    pub severity: u32,
    pub code: Option<String>,
    pub message: String,
    pub related: Vec<RelatedDiagInfo>,
}

impl LspDiagnostic {
    pub fn to_json(&self) -> JsonValue {
        let mut fields = vec![
            ("range", self.range.to_json()),
            ("severity", JsonValue::from(self.severity)),
            ("source", JsonValue::from("luna")),
            ("message", JsonValue::from(self.message.as_str())),
        ];
        if let Some(ref code) = self.code {
            fields.push(("code", JsonValue::from(code.as_str())));
        }
        if !self.related.is_empty() {
            let rel: Vec<JsonValue> = self
                .related
                .iter()
                .map(|r| {
                    JsonValue::object([
                        (
                            "location",
                            JsonValue::object([
                                ("uri", JsonValue::from(path_to_uri(&r.file))),
                                ("range", r.range.to_json()),
                            ]),
                        ),
                        ("message", JsonValue::from(r.message.as_str())),
                    ])
                })
                .collect();
            fields.push(("relatedInformation", JsonValue::Array(rel)));
        }
        JsonValue::object(fields)
    }
}

/// Elaborated symbol metadata extracted from the real FCU pipeline (`fcu_elab` + `fcu_verify`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FcuSymbolSemantics {
    pub qualified_name: String,
    pub name: String,
    pub kind: String,
    pub signature: String,
    pub phase: String,
    pub error_row: Option<String>,
    pub effect_row: Option<String>,
    pub safety_level: Option<String>,
    pub purity_tier: Option<String>,
    pub file: Option<PathBuf>,
    pub line: Option<u32>,
}

/// Elaborated `impl` / `comptime impl` location extracted from FCU for `textDocument/implementation`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FcuImplLocation {
    pub file: PathBuf,
    pub line: u32,
    pub trait_name: Option<String>,
    pub subject_name: String,
    pub phase: String,
    /// Optional method locations inside this impl: `(method_name, 0-based line)`.
    pub methods: Vec<(String, u32)>,
}

#[derive(Debug, Clone)]
pub enum LiteralImpl {
    Selected(PathBuf, u32),
    Indexed(crate::index::LiteralSignature),
}

/// Authoritative FCU semantic analysis result (`fcu_elab` + `fcu_verify`) for a package.
#[derive(Debug, Clone, Default)]
pub struct FcuPackageSemantics {
    /// Diagnostics per file from the real FCU pipeline (matching `luna check`).
    pub diagnostics: BTreeMap<PathBuf, Vec<LspDiagnostic>>,
    /// Elaborated declarations keyed by qualified name.
    pub symbols_by_qname: BTreeMap<String, FcuSymbolSemantics>,
    /// Elaborated declarations keyed by simple name.
    pub symbols_by_name: BTreeMap<String, Vec<FcuSymbolSemantics>>,
    /// Elaborated declarations keyed by `(normalized_file, 0-based line)`.
    pub symbols_by_def_loc: BTreeMap<(PathBuf, u32), FcuSymbolSemantics>,
    /// Elaborated impl methods grouped by receiver nominal type name.
    pub nominal_members: BTreeMap<String, Vec<FcuSymbolSemantics>>,
    /// Elaborated `impl Trait for Type` locations grouped by simple trait name.
    pub impl_locations_by_trait: BTreeMap<String, Vec<FcuImplLocation>>,
    /// Elaborated inherent and trait `impl` locations grouped by simple subject type name.
    pub impl_locations_by_type: BTreeMap<String, Vec<FcuImplLocation>>,
    /// File-local literal byte start -> (exclusive end, conversion target).
    pub literal_impls: BTreeMap<PathBuf, BTreeMap<usize, (usize, Arc<LiteralImpl>)>>,
    /// Elaborated local binding types keyed by `(normalized_file, 0-based line, local_name)`.
    pub inferred_locals: BTreeMap<(PathBuf, u32, String), String>,
    /// True when the full `fcu_elab` + `fcu_verify` pipeline ran (not stopped at an earlier stage).
    pub ran_full_fcu: bool,
}

/// Pluggable semantic backend running the real FCU (`fcu_elab` + `fcu_verify`) pipeline for `luna lsp`.
pub trait SemanticProvider: Send + Sync {
    fn analyze_package(
        &self,
        pkg_root: &Path,
        active_file: Option<&Path>,
        sysroot: Option<&Path>,
        open_docs: &BTreeMap<PathBuf, String>,
    ) -> Option<FcuPackageSemantics>;
}

/// Live document buffer tracked via `didOpen` / `didChange` / `didClose`.
#[derive(Debug, Clone)]
pub struct DocumentState {
    pub uri: String,
    pub path: PathBuf,
    pub version: i64,
    pub text: String,
    pub line_index: LineIndex,
}

impl DocumentState {
    pub fn new(uri: String, path: PathBuf, version: i64, text: String) -> Self {
        let line_index = LineIndex::new(&text);
        Self {
            uri,
            path,
            version,
            text,
            line_index,
        }
    }

    pub fn apply_changes(&mut self, version: i64, changes: &[JsonValue]) {
        apply_content_changes(&mut self.text, changes);
        self.version = version;
        self.line_index = LineIndex::new(&self.text);
    }
}

/// Cached resolved & pre-indexed sysroot (`builtin`, `meta`, `build`, `attrs`,
/// `verification`, `std`) shared across edits so hot keystrokes never rescan
/// or re-lower the 78k LOC sysroot.
struct CachedSysroot {
    sysroot_dir: PathBuf,
    base: resolve::PackageSetBase,
    providers: Vec<(u32, String)>,
    builtin_id: Option<u32>,
    preludes: Vec<u32>,
    index: Arc<SymbolIndex>,
    parse_diags: Vec<(PathBuf, LspDiagnostic)>,
}

/// Cached `package.fl` dependency graph keyed by manifest text so source edits
/// inside a package do not re-parse `package.fl` on every keystroke.
struct CachedManifestGraph {
    manifest_text: String,
    result: Result<ResolvedGraph, String>,
}

/// Cached analysis result for one package root.
#[derive(Clone)]
pub struct PackageSnapshot {
    pub pkg_root: PathBuf,
    pub index: SymbolIndex,
    pub diagnostics: BTreeMap<PathBuf, Vec<LspDiagnostic>>,
    pub parsed_cleanly: BTreeSet<PathBuf>,
    pub fcu_semantics: Option<FcuPackageSemantics>,
}

impl PackageSnapshot {
    fn literal_impl_at(
        &self,
        analyzer: &WorkspaceAnalyzer,
        file: &Path,
        offset: usize,
    ) -> Option<JsonValue> {
        let sites = self.fcu_semantics.as_ref()?.literal_impls.get(file)?;
        let (_, (end, target)) = sites.range(..=offset).next_back()?;
        if offset >= *end {
            return None;
        }
        let (target, line) = match target.as_ref() {
            LiteralImpl::Selected(file, line) => (file, *line),
            LiteralImpl::Indexed(sig) => {
                let key = self
                    .index
                    .literal_impls
                    .get(sig)
                    .or_else(|| self.index.base.as_ref()?.literal_impls.get(sig))?;
                return analyzer.symbol_location_json(self.index.symbol(*key)?);
            }
        };
        let start = LspPosition::new(line, 0);
        Some(JsonValue::object([
            ("uri", JsonValue::from(path_to_uri(target))),
            ("range", LspRange::new(start, start).to_json()),
        ]))
    }
}

/// Central stateful analyzer managing open buffers, package roots, sysroot, and snapshots.
pub struct WorkspaceAnalyzer {
    pub workspace_roots: Vec<PathBuf>,
    pub sysroot_override: Option<PathBuf>,
    pub open_docs: BTreeMap<PathBuf, DocumentState>,
    snapshots: BTreeMap<PathBuf, PackageSnapshot>,
    /// Last-known-good per-file symbols & occurrences when a buffer temporarily fails to parse.
    last_good_index: BTreeMap<PathBuf, SymbolIndex>,
    /// Frozen sysroot `PackageSetBase` + read-only `Arc<SymbolIndex>` reused across edits.
    sysroot_cache: Option<CachedSysroot>,
    /// Number of full sysroot builds performed by this analyzer (exposed for tests/telemetry).
    sysroot_builds: usize,
    /// Number of hot sysroot cache hits served by this analyzer.
    sysroot_cache_hits: usize,
    /// Cached `package.fl` dependency graphs keyed by package root.
    manifest_cache: BTreeMap<PathBuf, CachedManifestGraph>,
    /// Optional real FCU (`fcu_elab` + `fcu_verify`) semantic provider supplied by `luna lsp`.
    semantic_provider: Option<Arc<dyn SemanticProvider>>,
    /// Emit compiler ariadne reports to stderr? Disabled during LSP stdio operation to keep logs quiet.
    pub quiet_diagnostics: bool,
    /// Suppress name-resolution diagnostics (`E4000..=E4999`) while keeping syntax/HIR diagnostics.
    pub ignore_name_resolution_errors: bool,
}

impl Default for WorkspaceAnalyzer {
    fn default() -> Self {
        Self::new(None)
    }
}

impl WorkspaceAnalyzer {
    pub fn new(sysroot_override: Option<PathBuf>) -> Self {
        Self {
            workspace_roots: Vec::new(),
            sysroot_override,
            open_docs: BTreeMap::new(),
            snapshots: BTreeMap::new(),
            last_good_index: BTreeMap::new(),
            sysroot_cache: None,
            sysroot_builds: 0,
            sysroot_cache_hits: 0,
            manifest_cache: BTreeMap::new(),
            semantic_provider: None,
            quiet_diagnostics: true,
            ignore_name_resolution_errors: false,
        }
    }

    pub fn with_semantic_provider(mut self, provider: Option<Arc<dyn SemanticProvider>>) -> Self {
        self.semantic_provider = provider;
        self
    }

    pub fn set_semantic_provider(&mut self, provider: Option<Arc<dyn SemanticProvider>>) {
        self.semantic_provider = provider;
        self.snapshots.clear();
    }

    pub fn sysroot_build_count(&self) -> usize {
        self.sysroot_builds
    }

    pub fn sysroot_cache_hit_count(&self) -> usize {
        self.sysroot_cache_hits
    }

    pub fn set_ignore_name_resolution_errors(&mut self, ignore: bool) {
        self.ignore_name_resolution_errors = ignore;
    }

    pub fn filter_diagnostics(&self, diags: &[LspDiagnostic]) -> Vec<LspDiagnostic> {
        if !self.ignore_name_resolution_errors {
            return diags.to_vec();
        }
        diags
            .iter()
            .filter(|d| !is_name_resolution_diagnostic(d))
            .cloned()
            .collect()
    }

    pub fn set_workspace_roots(&mut self, roots: Vec<PathBuf>) {
        self.workspace_roots = roots.into_iter().map(|p| normalize_path(&p)).collect();
    }

    pub fn set_sysroot_override(&mut self, sysroot: Option<PathBuf>) {
        let normalized = sysroot.map(|p| normalize_path(&p));
        if self.sysroot_override != normalized {
            self.sysroot_override = normalized;
            self.sysroot_cache = None;
            self.snapshots.clear();
        }
    }

    /// Update in-memory open buffer without immediately triggering package re-analysis.
    pub fn apply_open_document(
        &mut self,
        uri: &str,
        version: i64,
        text: String,
    ) -> Option<PathBuf> {
        let raw_path = uri_to_path(uri)?;
        let path = normalize_path(&raw_path);
        let canonical_uri = path_to_uri(&path);
        self.open_docs.insert(
            path.clone(),
            DocumentState::new(canonical_uri, path.clone(), version, text),
        );
        Some(path)
    }

    pub fn open_document(&mut self, uri: &str, version: i64, text: String) -> Option<PathBuf> {
        let path = self.apply_open_document(uri, version, text)?;
        self.reanalyze_for_file(&path);
        Some(path)
    }

    /// Apply incremental content changes to in-memory buffer without immediately re-analyzing.
    pub fn apply_change_document(
        &mut self,
        uri: &str,
        version: i64,
        changes: &[JsonValue],
    ) -> Option<PathBuf> {
        let raw_path = uri_to_path(uri)?;
        let path = normalize_path(&raw_path);
        if let Some(doc) = self.open_docs.get_mut(&path) {
            doc.apply_changes(version, changes);
        } else if let Some(first) = changes.last().and_then(|c| c.get_str("text")) {
            let canonical_uri = path_to_uri(&path);
            self.open_docs.insert(
                path.clone(),
                DocumentState::new(canonical_uri, path.clone(), version, first.to_owned()),
            );
        }
        Some(path)
    }

    pub fn change_document(
        &mut self,
        uri: &str,
        version: i64,
        changes: &[JsonValue],
    ) -> Option<PathBuf> {
        let path = self.apply_change_document(uri, version, changes)?;
        self.reanalyze_for_file(&path);
        Some(path)
    }

    /// Update buffer on save if new text was supplied. Returns `(path, needs_reanalysis)`.
    pub fn apply_save_document(
        &mut self,
        uri: &str,
        text: Option<String>,
    ) -> Option<(PathBuf, bool)> {
        let raw_path = uri_to_path(uri)?;
        let path = normalize_path(&raw_path);
        let mut changed = false;
        if let Some(new_text) = text {
            if let Some(doc) = self.open_docs.get_mut(&path) {
                if doc.text != new_text {
                    doc.text = new_text;
                    doc.line_index = LineIndex::new(&doc.text);
                    changed = true;
                }
            } else {
                changed = true;
            }
        }
        let needs_reanalysis = changed || !self.has_snapshot(&path);
        Some((path, needs_reanalysis))
    }

    pub fn save_document(&mut self, uri: &str, text: Option<String>) -> Option<PathBuf> {
        let (path, needs_reanalysis) = self.apply_save_document(uri, text)?;
        if needs_reanalysis {
            self.reanalyze_for_file(&path);
        }
        Some(path)
    }

    pub fn apply_close_document(&mut self, uri: &str) -> Option<PathBuf> {
        let raw_path = uri_to_path(uri)?;
        let path = normalize_path(&raw_path);
        self.open_docs.remove(&path);
        Some(path)
    }

    pub fn close_document(&mut self, uri: &str) -> Option<PathBuf> {
        let path = self.apply_close_document(uri)?;
        if path.exists() {
            self.reanalyze_for_file(&path);
        }
        Some(path)
    }

    pub fn has_snapshot(&self, file: &Path) -> bool {
        let norm = normalize_path(file);
        let pkg_root = self.find_package_root(&norm);
        self.snapshots.contains_key(&pkg_root)
    }

    pub fn invalidate_file_package(&mut self, file: &Path) {
        let norm = normalize_path(file);
        if self
            .sysroot_cache
            .as_ref()
            .is_some_and(|c| norm.starts_with(&c.sysroot_dir))
        {
            self.sysroot_cache = None;
        }
        let pkg_root = self.find_package_root(&norm);
        if norm
            .file_name()
            .is_some_and(|n| n == "package.fl" || n == "umbrella.fl")
        {
            self.manifest_cache.clear();
        } else {
            self.manifest_cache.remove(&pkg_root);
        }
        self.snapshots.remove(&pkg_root);
    }

    pub fn invalidate_snapshots_only(&mut self) {
        self.snapshots.clear();
    }

    pub fn invalidate_all(&mut self) {
        self.snapshots.clear();
        self.manifest_cache.clear();
        let open_paths: Vec<PathBuf> = self.open_docs.keys().cloned().collect();
        for p in open_paths {
            self.reanalyze_for_file(&p);
        }
    }

    /// Read current text and `LineIndex` for `path` (preferring live open buffer over disk).
    pub fn file_text(&self, path: &Path) -> Option<(String, LineIndex)> {
        let norm = normalize_path(path);
        if let Some(doc) = self.open_docs.get(&norm) {
            return Some((doc.text.clone(), doc.line_index.clone()));
        }
        let disk = fs::read_to_string(&norm).ok()?;
        let idx = LineIndex::new(&disk);
        Some((disk, idx))
    }

    /// Ensure the package owning `file` is analyzed and return its `PackageSnapshot`.
    pub fn ensure_snapshot(&mut self, file: &Path) -> &PackageSnapshot {
        let norm = normalize_path(file);
        let pkg_root = self.find_package_root(&norm);
        if !self.snapshots.contains_key(&pkg_root) {
            let snap = self.analyze_package(&pkg_root, Some(&norm));
            self.snapshots.insert(pkg_root.clone(), snap);
        }
        self.snapshots.get(&pkg_root).unwrap()
    }

    pub fn reanalyze_for_file(&mut self, file: &Path) -> Vec<(PathBuf, Vec<LspDiagnostic>)> {
        let norm = normalize_path(file);
        let pkg_root = self.find_package_root(&norm);
        let snap = self.analyze_package(&pkg_root, Some(&norm));
        let mut published: Vec<(PathBuf, Vec<LspDiagnostic>)> = Vec::new();

        // Collect diagnostics for every file in the package + open docs in that package.
        let mut all_files: BTreeSet<PathBuf> = snap.diagnostics.keys().cloned().collect();
        for f in snap.index.file_roots.keys() {
            if f.starts_with(&pkg_root) {
                all_files.insert(f.clone());
            }
        }
        all_files.insert(norm.clone());
        for f in all_files {
            if f.starts_with(&pkg_root) || f == norm {
                let diags = snap.diagnostics.get(&f).cloned().unwrap_or_default();
                published.push((f, diags));
            }
        }
        published.sort_by(|a, b| a.0.cmp(&b.0));
        self.snapshots.insert(pkg_root, snap);
        published
    }

    pub fn diagnostics_for(&mut self, file: &Path) -> Vec<LspDiagnostic> {
        let norm = normalize_path(file);
        let ignore = self.ignore_name_resolution_errors;
        let snap = self.ensure_snapshot(&norm);
        let raw = snap.diagnostics.get(&norm).cloned().unwrap_or_default();
        if ignore {
            raw.into_iter()
                .filter(|d| !is_name_resolution_diagnostic(d))
                .collect()
        } else {
            raw
        }
    }

    /// Discover the package root directory containing `file`.
    /// Walks upwards looking for `package.fl` (preferred) or `lib.fl`/`main.fl`,
    /// stopping at workspace roots or `library/<pkg>`.
    /// Loose `.fl` files without an enclosing `package.fl`/`lib.fl`/`main.fl` are treated
    /// as standalone single-file packages (never scanning the entire workspace root).
    pub fn find_package_root(&self, file: &Path) -> PathBuf {
        let is_fl_file = !file.is_dir() && file.extension().is_some_and(|e| e == "fl");
        let start_dir = if file.is_dir() {
            file.to_path_buf()
        } else {
            file.parent().unwrap_or(Path::new(".")).to_path_buf()
        };

        // First check if `file` lives inside a `package.fl` package (e.g. `pkg/package.fl` + `pkg/src/main.fl`).
        let mut cur = start_dir.as_path();
        loop {
            if self.has_package_manifest(cur) {
                return cur.to_path_buf();
            }
            if self.workspace_roots.iter().any(|r| r == cur) {
                break;
            }
            let Some(parent) = cur.parent() else {
                break;
            };
            cur = parent;
        }

        // Fallback for manifest-less packages anchored directly by `lib.fl` or `main.fl`.
        let mut cur = start_dir.as_path();
        loop {
            if self.has_entry_file(cur) {
                return cur.to_path_buf();
            }
            if self.workspace_roots.iter().any(|r| r == cur) {
                break;
            }
            let Some(parent) = cur.parent() else {
                break;
            };
            cur = parent;
        }

        // Loose standalone `.fl` file (e.g. `tmp/test.fl`, repros, scripts): scope strictly to this file.
        if is_fl_file {
            return file.to_path_buf();
        }
        start_dir
    }

    fn has_package_manifest(&self, dir: &Path) -> bool {
        let p = dir.join("package.fl");
        if let Some(doc) = self.open_docs.get(&p) {
            is_manifest_text(&doc.text) || dir.join("src").is_dir()
        } else {
            is_package_manifest_dir(dir)
        }
    }

    fn has_entry_file(&self, dir: &Path) -> bool {
        ["lib.fl", "main.fl"].iter().any(|marker| {
            let p = dir.join(marker);
            p.is_file() || self.open_docs.contains_key(&p)
        })
    }

    fn is_package_root_dir(&self, dir: &Path) -> bool {
        self.has_package_manifest(dir) || self.has_entry_file(dir)
    }

    /// Discover the `library/` sysroot directory if available.
    pub fn discover_sysroot(&self, from_pkg_root: &Path) -> Option<PathBuf> {
        if let Some(ref ov) = self.sysroot_override
            && ov.join("builtin/lib.fl").is_file()
        {
            return Some(ov.clone());
        }
        if let Ok(env_sr) = std::env::var("FLURRY_SYSROOT") {
            let p = normalize_path(Path::new(&env_sr));
            if p.join("builtin/lib.fl").is_file() {
                return Some(p);
            }
        }
        for ws in &self.workspace_roots {
            if ws.join("builtin/lib.fl").is_file() {
                return Some(ws.clone());
            }
            let cand = ws.join("library");
            if cand.join("builtin/lib.fl").is_file() {
                return Some(cand);
            }
        }
        let mut cur = Some(from_pkg_root);
        while let Some(dir) = cur {
            if dir.join("builtin/lib.fl").is_file() {
                return Some(dir.to_path_buf());
            }
            let cand = dir.join("library");
            if cand.join("builtin/lib.fl").is_file() {
                return Some(cand);
            }
            cur = dir.parent();
        }
        if let Ok(exe) = std::env::current_exe() {
            let mut cur = exe.parent();
            while let Some(dir) = cur {
                let cand = dir.join("library");
                if cand.join("builtin/lib.fl").is_file() {
                    return Some(normalize_path(&cand));
                }
                cur = dir.parent();
            }
        }
        None
    }

    /// Build or return the cached resolved + indexed sysroot (`PackageSetBase` + `Arc<SymbolIndex>`).
    ///
    /// Runs ONCE per `sysroot_dir` and is reused across every subsequent edit,
    /// eliminating per-keystroke rescanning/lowering of the 78k LOC sysroot.
    fn ensure_cached_sysroot(&mut self, sysroot_dir: &Path) -> Option<&CachedSysroot> {
        let norm_sr = normalize_path(sysroot_dir);
        if self
            .sysroot_cache
            .as_ref()
            .is_some_and(|c| c.sysroot_dir == norm_sr)
        {
            self.sysroot_cache_hits += 1;
            return self.sysroot_cache.as_ref();
        }

        let source_map = SourceMap::new(FilePathMapping::empty());
        let diag_ctx = DiagnosticContext::new_silent(&source_map);

        let mut sr_packages: Vec<(u32, String, Vfs)> = Vec::new();
        let mut providers: Vec<(u32, String)> = Vec::new();
        let mut builtin_id: Option<u32> = None;
        let mut preludes: Vec<u32> = Vec::new();
        let mut parse_diags: Vec<(PathBuf, LspDiagnostic)> = Vec::new();

        let mut next_id = 1u32;
        for &(sr_name, is_prelude) in SYSROOT_PACKAGES {
            let sr_root = normalize_path(&norm_sr.join(sr_name));
            if !sr_root.join("lib.fl").is_file() {
                continue;
            }
            let (sr_vfs, _, sr_diags) =
                self.load_package_vfs(sr_name, &sr_root, None, &[], &source_map);
            for (sr_file, diags) in sr_diags {
                for mut d in diags {
                    d.message =
                        format!("[sysroot `{sr_name}`: {}] {}", sr_file.display(), d.message);
                    parse_diags.push((sr_file.clone(), d));
                }
            }
            let id = next_id;
            next_id += 1;
            if sr_name == "builtin" {
                builtin_id = Some(id);
            }
            if is_prelude {
                preludes.push(id);
            }
            providers.push((id, sr_name.to_owned()));
            sr_packages.push((id, sr_name.to_owned(), sr_vfs));
        }

        if sr_packages.is_empty() {
            return None;
        }

        let mut sr_deps: Vec<resolve::DependencyEdge> = Vec::new();
        for (req_id, _, _) in &sr_packages {
            for (prov_id, prov_name) in &providers {
                if req_id != prov_id {
                    sr_deps.push(resolve::DependencyEdge {
                        requester: *req_id,
                        alias: prov_name.clone(),
                        provider: *prov_id,
                    });
                }
            }
        }

        let source_end_pos = source_map.files().last().map_or(0u32, |sf| sf.end_pos.0);

        let base = {
            let mut refs: Vec<(u32, &mut Vfs)> = sr_packages
                .iter_mut()
                .map(|(id, _, vfs)| (*id, vfs))
                .collect();
            resolve::build_package_set_base(
                &source_map,
                &diag_ctx,
                &mut refs,
                &sr_deps,
                builtin_id,
                &preludes,
                source_end_pos,
            )
            .ok()?
        };

        // Lower sysroot packages ONCE into HIR and build the shared read-only `SymbolIndex`.
        let arena = HirArena::new();
        let mut lowered_hir: Vec<(u32, String, Package<'_>)> =
            Vec::with_capacity(sr_packages.len());
        let mut vfs_combined_files: Vec<(u32, vfs::FileId, PathBuf)> = Vec::new();
        let silent_diag = DiagnosticContext::new_silent(&source_map);

        for (pkg_id, name, vfs) in &sr_packages {
            let offset = base.file_offsets.get(pkg_id).copied().unwrap_or(0);
            let mut hir_pkg = Package::new();
            let mut ordered_files: Vec<vfs::FileId> = vfs.files().map(|(fid, _)| fid).collect();
            if let Some(sel) = vfs.selected_root
                && let Some(pos) = ordered_files.iter().position(|&f| f == sel)
            {
                ordered_files.remove(pos);
                ordered_files.insert(0, sel);
            }
            let mut first_root = None;
            for local_fid in ordered_files {
                let entry = vfs.file(local_fid);
                let full_path = normalize_path(&vfs.root.join(&entry.rel_path));
                let combined_fid = vfs::FileId::from_raw(local_fid.raw() + offset);
                vfs_combined_files.push((*pkg_id, combined_fid, full_path));
                let Some(ast) = vfs.get_ast(local_fid) else {
                    continue;
                };
                let Some(&file_scope) = base.tree.file_scopes.get(&combined_fid) else {
                    continue;
                };
                let mut resolver = resolve::Resolver::new(&base.tree);
                ast_lowering::lower_to_hir(
                    ast,
                    combined_fid,
                    &arena,
                    &source_map,
                    &silent_diag,
                    &mut hir_pkg,
                    &mut resolver,
                    file_scope,
                );
                if first_root.is_none() && hir_pkg.root_mod != hir::OwnerId::INVALID {
                    first_root = Some(hir_pkg.root_mod);
                }
            }
            if let Some(root) = first_root {
                hir_pkg.root_mod = root;
            }
            lowered_hir.push((*pkg_id, name.clone(), hir_pkg));
        }

        let inputs: Vec<LoweredPackageInput<'_, '_>> = lowered_hir
            .iter()
            .map(|(pkg_id, name, hir_pkg)| LoweredPackageInput {
                pkg_id: *pkg_id,
                is_user_pkg: false,
                pkg_name: name.as_str(),
                hir_pkg,
            })
            .collect();
        let sr_index =
            IndexBuilder::new(&source_map, &base.tree).build(&inputs, &vfs_combined_files);

        self.sysroot_builds += 1;
        self.sysroot_cache = Some(CachedSysroot {
            sysroot_dir: norm_sr,
            base,
            providers,
            builtin_id,
            preludes,
            index: Arc::new(sr_index),
            parse_diags,
        });
        self.sysroot_cache.as_ref()
    }

    /// Resolve a `package.fl` manifest dependency graph (cached by manifest text)
    /// using the shared `pkg_manifest::manifest` resolver.
    fn resolve_manifest_graph_cached(
        &mut self,
        pkg_root: &Path,
    ) -> Option<Result<ResolvedGraph, String>> {
        let manifest_path = pkg_root.join("package.fl");
        let manifest_text = if let Some(doc) = self.open_docs.get(&manifest_path) {
            doc.text.clone()
        } else if let Ok(disk) = fs::read_to_string(&manifest_path) {
            disk
        } else {
            return None;
        };

        // Ignore minimal non-canonical dummy `package.fl` files that do not declare `PACKAGE` or `UMBRELLA`.
        if !manifest_text.contains("PACKAGE") && !manifest_text.contains("UMBRELLA") {
            return None;
        }

        if let Some(cached) = self.manifest_cache.get(pkg_root)
            && cached.manifest_text == manifest_text
        {
            return Some(cached.result.clone());
        }

        let parsed = match manifest::parse_manifest_str(&manifest_path, &manifest_text) {
            Ok(manifest::LoadedManifest::VirtualUmbrella { .. }) => return None,
            Ok(manifest::LoadedManifest::Package(_)) => {
                let umbrella = manifest::discover_umbrella(pkg_root).ok().flatten();
                manifest::resolve_graph_for_manifest(
                    &manifest_path,
                    &ResolveOptions {
                        include_dev_dependencies: true,
                        ..ResolveOptions::default()
                    },
                    umbrella.as_ref(),
                )
            }
            Err(err) => Err(err),
        };

        self.manifest_cache.insert(
            pkg_root.to_path_buf(),
            CachedManifestGraph {
                manifest_text,
                result: parsed.clone(),
            },
        );
        Some(parsed)
    }

    /// Run macro expansion, lexing, parsing, incremental multi-package resolution
    /// (reusing the cached 78k LOC sysroot base), HIR lowering, and layered symbol indexing!
    fn analyze_package(&mut self, pkg_root: &Path, active_file: Option<&Path>) -> PackageSnapshot {
        let is_standalone_file =
            !pkg_root.is_dir() && pkg_root.extension().is_some_and(|e| e == "fl");
        let sysroot_search_dir = if is_standalone_file {
            pkg_root.parent().unwrap_or(Path::new("."))
        } else {
            pkg_root
        };
        let sysroot_dir = self.discover_sysroot(sysroot_search_dir);

        // Check whether `pkg_root` is itself one of the sysroot packages (`library/<name>`).
        let mut user_sysroot_role: Option<(&'static str, bool)> = None;
        if !is_standalone_file && let Some(ref sr) = sysroot_dir {
            for &(name, is_prelude) in SYSROOT_PACKAGES {
                if normalize_path(&sr.join(name)) == pkg_root {
                    user_sysroot_role = Some((name, is_prelude));
                    break;
                }
            }
        }

        // Resolve `package.fl` manifest graph via shared `pkg_manifest::manifest`.
        let mut manifest_graph: Option<ResolvedGraph> = None;
        let mut manifest_diags: BTreeMap<PathBuf, Vec<LspDiagnostic>> = BTreeMap::new();
        if !is_standalone_file && user_sysroot_role.is_none() {
            if let Some(res) = self.resolve_manifest_graph_cached(pkg_root) {
                match res {
                    Ok(graph) => manifest_graph = Some(graph),
                    Err(err) => {
                        push_unique_diag(
                            &mut manifest_diags,
                            pkg_root.join("package.fl"),
                            LspDiagnostic {
                                range: LspRange::new(
                                    LspPosition::new(0, 0),
                                    LspPosition::new(0, 0),
                                ),
                                severity: lsp_severity::ERROR,
                                code: Some(String::from("E4100")),
                                message: format!("package.fl manifest error: {err}"),
                                related: Vec::new(),
                            },
                        );
                    }
                }
            }
        }

        let pkg_name = user_sysroot_role
            .map(|(n, _)| n.to_owned())
            .or_else(|| {
                manifest_graph
                    .as_ref()
                    .map(|g| sanitize_ident(&g.primary_node().manifest.name))
            })
            .or_else(|| {
                let raw = if is_standalone_file {
                    pkg_root.file_stem()
                } else {
                    pkg_root.file_name()
                };
                raw.map(|n| sanitize_ident(&n.to_string_lossy()))
            })
            .filter(|s| {
                !s.is_empty()
                    && (!is_standalone_file || !SYSROOT_PACKAGES.iter().any(|(sr, _)| *sr == s))
            })
            .unwrap_or_else(|| String::from("app"));

        // Determine if we can use the zero-rescan cached sysroot fast path!
        let has_open_sysroot_doc = sysroot_dir
            .as_ref()
            .is_some_and(|sr| self.open_docs.keys().any(|p| p.starts_with(sr)));
        let can_use_cached_sysroot =
            user_sysroot_role.is_none() && sysroot_dir.is_some() && !has_open_sysroot_doc;

        // Warm or hit the cached sysroot BEFORE building the lightweight downstream SourceMap.
        let cached_sysroot_parts = if can_use_cached_sysroot {
            let sr = sysroot_dir.as_ref().unwrap().clone();
            self.ensure_cached_sysroot(&sr).map(|c| {
                (
                    c.base.clone(),
                    c.providers.clone(),
                    c.builtin_id,
                    c.preludes.clone(),
                    Arc::clone(&c.index),
                    c.parse_diags.clone(),
                )
            })
        } else {
            None
        };

        let source_map = SourceMap::new(FilePathMapping::empty());
        let diag_ctx = if self.quiet_diagnostics {
            DiagnosticContext::new_silent(&source_map)
        } else {
            DiagnosticContext::new(&source_map)
        };

        // Collect exclusions (do not pull nested `library/` into root).
        let mut exclusions: Vec<PathBuf> = Vec::new();
        if let Some(ref sr) = sysroot_dir
            && sr.starts_with(pkg_root)
            && sr != pkg_root
        {
            exclusions.push(sr.clone());
        }

        // For canonical `package.fl` layouts (e.g. `entry: "src/lib.fl"`), anchor VFS at
        // `entry.parent()` when the active file lives inside it so `use sibling_mod;` matches `luna`!
        let user_vfs_root = manifest_graph
            .as_ref()
            .and_then(|g| g.primary_node().selected_entry.parent().map(normalize_path))
            .filter(|entry_dir| {
                entry_dir.is_dir() && active_file.is_none_or(|act| act.starts_with(entry_dir))
            })
            .unwrap_or_else(|| pkg_root.to_path_buf());

        let (user_vfs, user_clean_files, mut raw_parse_diags) = self.load_package_vfs(
            &pkg_name,
            &user_vfs_root,
            active_file,
            &exclusions,
            &source_map,
        );
        for (mf_file, diags) in manifest_diags {
            for d in diags {
                push_unique_diag(&mut raw_parse_diags, mf_file.clone(), d);
            }
        }

        let anchor_file = active_file
            .filter(|p| p.starts_with(pkg_root))
            .map(Path::to_path_buf)
            .or_else(|| {
                manifest_graph
                    .as_ref()
                    .map(|g| normalize_path(&g.primary_node().selected_entry))
            })
            .or_else(|| {
                [
                    "lib.fl",
                    "main.fl",
                    "src/lib.fl",
                    "src/main.fl",
                    "package.fl",
                ]
                .iter()
                .map(|m| normalize_path(&pkg_root.join(m)))
                .find(|p| p.is_file() || self.open_docs.contains_key(p))
            })
            .or_else(|| {
                user_vfs
                    .files()
                    .next()
                    .map(|(_, entry)| normalize_path(&user_vfs.root.join(&entry.rel_path)))
            })
            .unwrap_or_else(|| normalize_path(&pkg_root.join("lib.fl")));

        // Build downstream package list: `0` = user package, `100..` = local `package.fl` dependencies.
        let mut downstream_packages: Vec<(u32, bool, String, Vfs)> = Vec::new();
        downstream_packages.push((0, true, pkg_name.clone(), user_vfs));

        let mut manifest_dep_edges: Vec<resolve::DependencyEdge> = Vec::new();
        if let Some(ref graph) = manifest_graph {
            let mut res_to_pkg_id: BTreeMap<u32, u32> = BTreeMap::new();
            res_to_pkg_id.insert(graph.primary, 0);
            let mut next_dep_id = 100u32;
            for node in &graph.nodes {
                if node.resolution_id == graph.primary {
                    continue;
                }
                let dep_pkg_id = next_dep_id;
                next_dep_id += 1;
                res_to_pkg_id.insert(node.resolution_id, dep_pkg_id);
                let dep_vfs_root = node
                    .selected_entry
                    .parent()
                    .map(normalize_path)
                    .filter(|p| p.is_dir())
                    .unwrap_or_else(|| normalize_path(&node.manifest.root_dir));
                let dep_name = sanitize_ident(&node.manifest.name);
                let (dep_vfs, _, _) =
                    self.load_package_vfs(&dep_name, &dep_vfs_root, None, &[], &source_map);
                downstream_packages.push((dep_pkg_id, false, dep_name, dep_vfs));
            }
            for &(req_res, ref alias, prov_res) in &graph.dependencies {
                if let (Some(&req_id), Some(&prov_id)) =
                    (res_to_pkg_id.get(&req_res), res_to_pkg_id.get(&prov_res))
                    && req_id != prov_id
                {
                    manifest_dep_edges.push(resolve::DependencyEdge {
                        requester: req_id,
                        alias: alias.clone(),
                        provider: prov_id,
                    });
                }
            }
        }

        // Fast path: extend cached 78k LOC sysroot `PackageSetBase` with ONLY downstream packages!
        let (packages_to_lower, module_tree, file_offsets, base_index, base_errors_len) =
            if let Some((
                sr_base,
                sr_providers,
                sr_builtin_id,
                sr_preludes,
                sr_index,
                sr_parse_diags,
            )) = cached_sysroot_parts
            {
                for (_, d) in sr_parse_diags {
                    push_unique_diag(&mut raw_parse_diags, anchor_file.clone(), d);
                }

                let mut dependencies = manifest_dep_edges;
                for (req_id, _, _, _) in &downstream_packages {
                    for (prov_id, prov_name) in &sr_providers {
                        dependencies.push(resolve::DependencyEdge {
                            requester: *req_id,
                            alias: prov_name.clone(),
                            provider: *prov_id,
                        });
                    }
                }

                let base_err_len = sr_base.tree.errors.len();
                let resolved_res = {
                    let mut refs: Vec<(u32, &mut Vfs)> = downstream_packages
                        .iter_mut()
                        .map(|(id, _, _, vfs)| (*id, vfs))
                        .collect();
                    resolve::extend_package_set_with_downstream(
                        sr_base,
                        &source_map,
                        &diag_ctx,
                        &mut refs,
                        &dependencies,
                        sr_builtin_id,
                        &sr_preludes,
                    )
                };

                match resolved_res {
                    Ok(pkg_set) => (
                        downstream_packages,
                        pkg_set.tree,
                        pkg_set.file_offsets,
                        Some(sr_index),
                        base_err_len,
                    ),
                    Err(err) => {
                        let (err_file, err_range) = if let Some((fpath, (lo, hi))) =
                            span_to_file_offsets(&source_map, err.span())
                            && let Some((text, line_idx)) = self.file_text(&fpath)
                        {
                            (fpath, line_idx.span_to_range(&text, lo, hi))
                        } else {
                            (
                                anchor_file.clone(),
                                LspRange::new(LspPosition::new(0, 0), LspPosition::new(0, 0)),
                            )
                        };
                        push_unique_diag(
                            &mut raw_parse_diags,
                            err_file,
                            LspDiagnostic {
                                range: err_range,
                                severity: lsp_severity::ERROR,
                                code: Some(format!("E{:04}", err.error_code())),
                                message: err.message(),
                                related: Vec::new(),
                            },
                        );
                        let mut fallback_vfs = downstream_packages.remove(0).3;
                        let tree =
                            resolve::build_module_tree(&source_map, &diag_ctx, &mut fallback_vfs);
                        let mut fo = HashMap::new();
                        fo.insert(0u32, 0u32);
                        (
                            vec![(0, true, pkg_name.clone(), fallback_vfs)],
                            tree,
                            fo,
                            Some(sr_index),
                            0,
                        )
                    }
                }
            } else {
                // Fallback full-graph path (when editing inside sysroot itself or without a sysroot).
                let mut packages = downstream_packages;
                let mut builtin_id: Option<u32> =
                    if user_sysroot_role.map(|(n, _)| n) == Some("builtin") {
                        Some(0)
                    } else {
                        None
                    };
                let mut preludes: Vec<u32> = Vec::new();
                if let Some((_, true)) = user_sysroot_role {
                    preludes.push(0);
                }

                if let Some(ref sr) = sysroot_dir {
                    let mut next_id = 1u32;
                    for &(sr_name, is_prelude) in SYSROOT_PACKAGES {
                        let sr_root = normalize_path(&sr.join(sr_name));
                        if sr_root == pkg_root || !sr_root.join("lib.fl").is_file() {
                            continue;
                        }
                        let (sr_vfs, _, sr_diags) =
                            self.load_package_vfs(sr_name, &sr_root, None, &[], &source_map);
                        for (sr_file, diags) in sr_diags {
                            for d in diags {
                                let mut surfaced = d;
                                surfaced.message = format!(
                                    "[sysroot `{sr_name}`: {}] {}",
                                    sr_file.display(),
                                    surfaced.message
                                );
                                push_unique_diag(
                                    &mut raw_parse_diags,
                                    anchor_file.clone(),
                                    surfaced,
                                );
                            }
                        }
                        let id = next_id;
                        next_id += 1;
                        if sr_name == "builtin" {
                            builtin_id = Some(id);
                        }
                        if is_prelude {
                            preludes.push(id);
                        }
                        packages.push((id, false, sr_name.to_owned(), sr_vfs));
                    }
                }

                let sysroot_providers: Vec<(u32, String)> = packages
                    .iter()
                    .filter_map(|(id, is_user, name, _)| {
                        if (*id < 100 && !*is_user) || user_sysroot_role.is_some() {
                            Some((*id, name.clone()))
                        } else {
                            None
                        }
                    })
                    .collect();

                let mut dependencies = manifest_dep_edges;
                for (req_id, _, _, _) in &packages {
                    for (prov_id, prov_name) in &sysroot_providers {
                        if req_id != prov_id {
                            dependencies.push(resolve::DependencyEdge {
                                requester: *req_id,
                                alias: prov_name.clone(),
                                provider: *prov_id,
                            });
                        }
                    }
                }

                let resolved_res = {
                    let mut refs: Vec<(u32, &mut Vfs)> = packages
                        .iter_mut()
                        .map(|(id, _, _, vfs)| (*id, vfs))
                        .collect();
                    resolve::build_package_set_with_preludes(
                        &source_map,
                        &diag_ctx,
                        &mut refs,
                        &dependencies,
                        builtin_id,
                        &preludes,
                    )
                };

                match resolved_res {
                    Ok(pkg_set) => (packages, pkg_set.tree, pkg_set.file_offsets, None, 0),
                    Err(err) => {
                        let (err_file, err_range) = if let Some((fpath, (lo, hi))) =
                            span_to_file_offsets(&source_map, err.span())
                            && let Some((text, line_idx)) = self.file_text(&fpath)
                        {
                            (fpath, line_idx.span_to_range(&text, lo, hi))
                        } else {
                            (
                                anchor_file.clone(),
                                LspRange::new(LspPosition::new(0, 0), LspPosition::new(0, 0)),
                            )
                        };
                        push_unique_diag(
                            &mut raw_parse_diags,
                            err_file,
                            LspDiagnostic {
                                range: err_range,
                                severity: lsp_severity::ERROR,
                                code: Some(format!("E{:04}", err.error_code())),
                                message: err.message(),
                                related: Vec::new(),
                            },
                        );
                        let mut fallback_vfs = packages.remove(0).3;
                        let tree =
                            resolve::build_module_tree(&source_map, &diag_ctx, &mut fallback_vfs);
                        let mut fo = HashMap::new();
                        fo.insert(0u32, 0u32);
                        (
                            vec![(0, true, pkg_name.clone(), fallback_vfs)],
                            tree,
                            fo,
                            None,
                            0,
                        )
                    }
                }
            };

        // Lower ONLY the uncached packages (user + local deps; sysroot already indexed in `base_index`)!
        let arena = HirArena::new();
        let mut lowered_hir: Vec<(u32, bool, String, Package<'_>)> =
            Vec::with_capacity(packages_to_lower.len());
        let mut vfs_combined_files: Vec<(u32, vfs::FileId, PathBuf)> = Vec::new();

        for (pkg_id, is_user, name, vfs) in &packages_to_lower {
            let offset = file_offsets.get(pkg_id).copied().unwrap_or(0);
            let mut hir_pkg = Package::new();

            let mut ordered_files: Vec<vfs::FileId> = vfs.files().map(|(fid, _)| fid).collect();
            if let Some(sel) = vfs.selected_root
                && let Some(pos) = ordered_files.iter().position(|&f| f == sel)
            {
                ordered_files.remove(pos);
                ordered_files.insert(0, sel);
            }

            let mut first_root = None;
            for local_fid in ordered_files {
                let entry = vfs.file(local_fid);
                let full_path = normalize_path(&vfs.root.join(&entry.rel_path));
                let combined_fid = vfs::FileId::from_raw(local_fid.raw() + offset);
                vfs_combined_files.push((*pkg_id, combined_fid, full_path));

                let Some(ast) = vfs.get_ast(local_fid) else {
                    continue;
                };
                let Some(&file_scope) = module_tree.file_scopes.get(&combined_fid) else {
                    continue;
                };

                let sysroot_silent_diag = DiagnosticContext::new_silent(&source_map);
                let target_diag = if *is_user {
                    &diag_ctx
                } else {
                    &sysroot_silent_diag
                };
                let mut resolver = resolve::Resolver::new(&module_tree);
                ast_lowering::lower_to_hir(
                    ast,
                    combined_fid,
                    &arena,
                    &source_map,
                    target_diag,
                    &mut hir_pkg,
                    &mut resolver,
                    file_scope,
                );
                if first_root.is_none() && hir_pkg.root_mod != hir::OwnerId::INVALID {
                    first_root = Some(hir_pkg.root_mod);
                }
            }
            if let Some(root) = first_root {
                hir_pkg.root_mod = root;
            }
            lowered_hir.push((*pkg_id, *is_user, name.clone(), hir_pkg));
        }

        // Build layered `SymbolIndex` with zero-clone `Arc<SymbolIndex>` sysroot base!
        let inputs: Vec<LoweredPackageInput<'_, '_>> = lowered_hir
            .iter()
            .map(|(pkg_id, is_user, name, hir_pkg)| LoweredPackageInput {
                pkg_id: *pkg_id,
                is_user_pkg: *is_user,
                pkg_name: name.as_str(),
                hir_pkg,
            })
            .collect();
        let mut index = IndexBuilder::new_with_base(&source_map, &module_tree, base_index)
            .build(&inputs, &vfs_combined_files);

        // Update or merge `last_good_index` per file so broken buffers retain navigation!
        if let Some((_, _, _, user_vfs_ref)) = packages_to_lower.first() {
            for (_, entry) in user_vfs_ref.files() {
                let fpath = normalize_path(&user_vfs_ref.root.join(&entry.rel_path));
                if user_clean_files.contains(&fpath) {
                    self.save_good_file_snapshot(&fpath, &index);
                } else {
                    self.merge_last_good_into(&fpath, &mut index);
                }
            }
        }

        // Collect & deduplicate diagnostics from:
        // 1) `raw_parse_diags` (manifest + macro + lex + parse errors)
        // 2) newly emitted `module_tree.errors[base_errors_len..]`
        // 3) `diag_ctx.diagnostics()` (emitted by `ast_lowering` / `Resolver`)
        for r_err in module_tree.errors.iter().skip(base_errors_len) {
            if let Some((fpath, (lo, hi))) = span_to_file_offsets(&source_map, r_err.span()) {
                // Only report secondary resolution diagnostics on files that parsed cleanly
                // (so a syntax-broken file keeps its own parse diagnostics without cascading noise).
                if user_clean_files.contains(&fpath) {
                    if let Some((text, line_idx)) = self.file_text(&fpath) {
                        let range = line_idx.span_to_range(&text, lo, hi);
                        push_unique_diag(
                            &mut raw_parse_diags,
                            fpath,
                            LspDiagnostic {
                                range,
                                severity: lsp_severity::ERROR,
                                code: Some(format!("E{:04}", r_err.error_code())),
                                message: r_err.message(),
                                related: Vec::new(),
                            },
                        );
                    }
                }
            } else {
                push_unique_diag(
                    &mut raw_parse_diags,
                    anchor_file.clone(),
                    LspDiagnostic {
                        range: LspRange::new(LspPosition::new(0, 0), LspPosition::new(0, 0)),
                        severity: lsp_severity::ERROR,
                        code: Some(format!("E{:04}", r_err.error_code())),
                        message: r_err.message(),
                        related: Vec::new(),
                    },
                );
            }
        }

        for d in diag_ctx.diagnostics().iter() {
            let primary = d
                .primary_span
                .or_else(|| d.labels.first().map(|l| l.span))
                .unwrap_or(rustc_span::DUMMY_SP);
            let Some((fpath, (lo, hi))) = span_to_file_offsets(&source_map, primary) else {
                if d.level == Level::Error {
                    push_unique_diag(
                        &mut raw_parse_diags,
                        anchor_file.clone(),
                        LspDiagnostic {
                            range: LspRange::new(LspPosition::new(0, 0), LspPosition::new(0, 0)),
                            severity: lsp_severity::ERROR,
                            code: d.code.map(|c| format!("E{c:04}")),
                            message: d.message.clone(),
                            related: Vec::new(),
                        },
                    );
                }
                continue;
            };
            if !fpath.starts_with(pkg_root) && Some(fpath.as_path()) != active_file {
                continue;
            }
            if !user_clean_files.contains(&fpath) {
                continue;
            }
            let Some((text, line_idx)) = self.file_text(&fpath) else {
                continue;
            };
            let severity = match d.level {
                Level::Error => lsp_severity::ERROR,
                Level::Warning => lsp_severity::WARNING,
                Level::Note => lsp_severity::INFORMATION,
                Level::Help => lsp_severity::HINT,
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
                if Some(lbl.span) != Some(primary)
                    && let Some((lf, (llo, lhi))) = span_to_file_offsets(&source_map, lbl.span)
                    && let Some((lt, lidx)) = self.file_text(&lf)
                {
                    related.push(RelatedDiagInfo {
                        file: lf,
                        range: lidx.span_to_range(&lt, llo, lhi),
                        message: lbl.message.clone(),
                    });
                }
            }
            let code_prefix = match d.level {
                Level::Warning => "W",
                _ => "E",
            };
            push_unique_diag(
                &mut raw_parse_diags,
                fpath,
                LspDiagnostic {
                    range: line_idx.span_to_range(&text, lo, hi),
                    severity,
                    code: d.code.map(|c| format!("{code_prefix}{c:04}")),
                    message,
                    related,
                },
            );
        }

        let fcu_semantics = if let Some(provider) = self.semantic_provider.clone() {
            let open_doc_texts: BTreeMap<PathBuf, String> = self
                .open_docs
                .iter()
                .map(|(p, doc)| (p.clone(), doc.text.clone()))
                .collect();
            provider.analyze_package(
                pkg_root,
                active_file,
                sysroot_dir.as_deref(),
                &open_doc_texts,
            )
        } else {
            None
        };

        if let Some(ref fcu_sem) = fcu_semantics {
            if fcu_sem.ran_full_fcu {
                // Full FCU elaboration + verification ran cleanly through frontend:
                // replace HIR-only resolve/lowering diagnostics on cleanly-parsed files
                // with authoritative `fcu_elab` + `fcu_verify` diagnostics matching `luna check`.
                for clean_file in &user_clean_files {
                    raw_parse_diags.remove(clean_file);
                }
            }
            for (fpath, diags) in &fcu_sem.diagnostics {
                for d in diags {
                    push_unique_diag(&mut raw_parse_diags, fpath.clone(), d.clone());
                }
            }
        }

        PackageSnapshot {
            pkg_root: pkg_root.to_path_buf(),
            index,
            diagnostics: raw_parse_diags,
            parsed_cleanly: user_clean_files,
            fcu_semantics,
        }
    }

    /// Load all `.fl` files for a package (preferring open document overlays over disk),
    /// pre-parsing each file so syntax errors in one file never abort scanning of sibling files!
    fn load_package_vfs(
        &self,
        pkg_name: &str,
        pkg_root: &Path,
        active_file: Option<&Path>,
        exclusions: &[PathBuf],
        source_map: &SourceMap,
    ) -> (
        Vfs,
        BTreeSet<PathBuf>,
        BTreeMap<PathBuf, Vec<LspDiagnostic>>,
    ) {
        let is_standalone_file =
            !pkg_root.is_dir() && pkg_root.extension().is_some_and(|e| e == "fl");
        let (vfs_root, mut rel_files, dirs) = if is_standalone_file {
            let parent = pkg_root.parent().unwrap_or(Path::new(".")).to_path_buf();
            let file_name = pkg_root
                .file_name()
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("main.fl"));
            (parent, vec![file_name], Vec::new())
        } else {
            let (mut rel_files, dirs) = discover_package_files(pkg_root, exclusions);
            // Also include any open `.fl` buffer inside `pkg_root` that hasn't been saved to disk yet!
            for open_path in self.open_docs.keys() {
                if let Ok(rel) = open_path.strip_prefix(pkg_root)
                    && !rel.as_os_str().is_empty()
                    && !exclusions.iter().any(|ex| open_path.starts_with(ex))
                    && !rel_files.contains(&rel.to_path_buf())
                {
                    rel_files.push(rel.to_path_buf());
                }
            }
            if let Some(act) = active_file
                && let Ok(rel) = act.strip_prefix(pkg_root)
                && !rel.as_os_str().is_empty()
                && !rel_files.contains(&rel.to_path_buf())
            {
                rel_files.push(rel.to_path_buf());
            }
            rel_files.sort();
            rel_files.dedup();
            (pkg_root.to_path_buf(), rel_files, dirs)
        };
        let mut vfs = Vfs::new(pkg_name, vfs_root.clone());
        vfs.source_directories = dirs;

        // Avoid `"multiple source bodies for one module"` if a directory has BOTH `lib.fl` and `main.fl`!
        let has_lib = rel_files
            .iter()
            .any(|p| p == Path::new("lib.fl") || p == Path::new("src/lib.fl"));
        let has_main = rel_files
            .iter()
            .any(|p| p == Path::new("main.fl") || p == Path::new("src/main.fl"));
        let active_rel = active_file.and_then(|a| a.strip_prefix(&vfs_root).ok());
        if has_lib && has_main {
            if active_rel == Some(Path::new("main.fl"))
                || active_rel == Some(Path::new("src/main.fl"))
            {
                rel_files.retain(|p| p != Path::new("lib.fl") && p != Path::new("src/lib.fl"));
            } else {
                rel_files.retain(|p| p != Path::new("main.fl") && p != Path::new("src/main.fl"));
            }
        }

        let mut clean_files = BTreeSet::new();
        let mut parse_diags: BTreeMap<PathBuf, Vec<LspDiagnostic>> = BTreeMap::new();

        for rel in rel_files {
            let abs = normalize_path(&vfs_root.join(&rel));
            let content = if let Some(doc) = self.open_docs.get(&abs) {
                doc.text.clone()
            } else if let Ok(disk) = fs::read_to_string(&abs) {
                disk
            } else {
                continue;
            };

            let sf = source_map.new_source_file(
                FileName::Real(RealFileName::LocalPath(abs.clone())),
                content.clone(),
            );

            // Run macro expansion (`define` template macros + `@builtin.*` construction macros)
            // before parsing, surfacing macro errors cleanly while falling back to raw lexing
            // so syntax navigation in the rest of the file stays alive!
            let line_idx = LineIndex::new(&content);
            let mut macro_budget = macro_expander::MacroBudget::default();
            let (tokens, symbols, parse_start_pos, lex_errors, macro_ok) =
                match macro_expander::expand_source_file(source_map, &sf, &mut macro_budget) {
                    Ok((expanded, lex_errors)) => (
                        expanded.tokens,
                        expanded.symbols,
                        expanded.start_pos,
                        lex_errors,
                        true,
                    ),
                    Err(macro_err) => {
                        let (lo, hi) = span_to_file_offsets(source_map, macro_err.span)
                            .map(|(_, s)| s)
                            .unwrap_or((0, 0));
                        push_unique_diag(
                            &mut parse_diags,
                            abs.clone(),
                            LspDiagnostic {
                                range: line_idx.span_to_range(&content, lo, hi),
                                severity: lsp_severity::ERROR,
                                code: Some(format!("E{:04}", macro_err.error_code())),
                                message: macro_err.message,
                                related: Vec::new(),
                            },
                        );
                        let (raw_tokens, raw_symbols, raw_lex_errors) = lex(&content, sf.start_pos);
                        (raw_tokens, raw_symbols, sf.start_pos, raw_lex_errors, false)
                    }
                };
            let mut file_ok = macro_ok && lex_errors.is_empty();

            let parse_diag_ctx = if self.quiet_diagnostics {
                DiagnosticContext::new_silent(source_map)
            } else {
                DiagnosticContext::new(source_map)
            };
            for lerr in &lex_errors {
                lerr.emit(&parse_diag_ctx, sf.start_pos);
            }

            let mut parser = Parser::new(source_map, tokens, symbols, parse_start_pos);
            let parsed = parser.parse(&parse_diag_ctx);
            if !parsed {
                file_ok = false;
            }

            for d in parse_diag_ctx.diagnostics().iter() {
                let primary = d
                    .primary_span
                    .or_else(|| d.labels.first().map(|l| l.span))
                    .unwrap_or(rustc_span::DUMMY_SP);
                let (lo, hi) = span_to_file_offsets(source_map, primary)
                    .map(|(_, s)| s)
                    .unwrap_or((0, 0));
                let severity = match d.level {
                    Level::Error => lsp_severity::ERROR,
                    Level::Warning => lsp_severity::WARNING,
                    Level::Note => lsp_severity::INFORMATION,
                    Level::Help => lsp_severity::HINT,
                };
                let code_prefix = match d.level {
                    Level::Warning => "W",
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
                        && let Some((lf, (llo, lhi))) = span_to_file_offsets(source_map, lbl.span)
                    {
                        let rel_range = if lf == abs {
                            line_idx.span_to_range(&content, llo, lhi)
                        } else if let Some((lt, lidx)) = self.file_text(&lf) {
                            lidx.span_to_range(&lt, llo, lhi)
                        } else {
                            continue;
                        };
                        related.push(RelatedDiagInfo {
                            file: lf,
                            range: rel_range,
                            message: lbl.message.clone(),
                        });
                    }
                }
                push_unique_diag(
                    &mut parse_diags,
                    abs.clone(),
                    LspDiagnostic {
                        range: line_idx.span_to_range(&content, lo, hi),
                        severity,
                        code: d.code.map(|c| format!("{code_prefix}{c:04}")),
                        message,
                        related,
                    },
                );
            }

            let ast = parser.finalize();
            match ast.validate_structure() {
                Ok(()) => {
                    if file_ok {
                        clean_files.insert(abs);
                    } else if parse_diags.get(&abs).is_none_or(Vec::is_empty) {
                        push_unique_diag(
                            &mut parse_diags,
                            abs,
                            LspDiagnostic {
                                range: LspRange::new(
                                    LspPosition::new(0, 0),
                                    LspPosition::new(0, 0),
                                ),
                                severity: lsp_severity::ERROR,
                                code: None,
                                message: String::from("syntax or lexical error during parsing"),
                                related: Vec::new(),
                            },
                        );
                    }
                    // Retain the parser's recovered AST even when `!file_ok` so sibling
                    // items in the same file remain resolvable without masking parse errors.
                    let fid = vfs.add_file(rel.clone(), sf.clone());
                    if rel == Path::new("lib.fl")
                        || rel == Path::new("main.fl")
                        || rel == Path::new("src/lib.fl")
                        || rel == Path::new("src/main.fl")
                    {
                        vfs.selected_root = Some(fid);
                    }
                    vfs.set_ast(fid, ast);
                }
                Err(validation_err) => {
                    // Never mask structurally invalid ASTs with a synthetic empty AST:
                    // record all parse/validation diagnostics and exclude the broken file from
                    // VFS so sibling files remain unaffected without fabricating an empty module.
                    push_unique_diag(
                        &mut parse_diags,
                        abs,
                        LspDiagnostic {
                            range: LspRange::new(LspPosition::new(0, 0), LspPosition::new(0, 0)),
                            severity: lsp_severity::ERROR,
                            code: None,
                            message: format!("AST validation failed: {validation_err}"),
                            related: Vec::new(),
                        },
                    );
                }
            }
        }

        // If a standalone single-file directory has no `lib.fl`/`main.fl`, mark that single file as root.
        if vfs.selected_root.is_none() && vfs.file_count() == 1 {
            vfs.selected_root = Some(vfs::FileId::from_raw(0));
        }

        (vfs, clean_files, parse_diags)
    }

    fn save_good_file_snapshot(&mut self, file: &Path, index: &SymbolIndex) {
        let mut sub = SymbolIndex::default();
        if let Some(roots) = index.file_roots.get(file) {
            sub.file_roots.insert(file.to_path_buf(), roots.clone());
        }
        if let Some(occs) = index.file_occurrences.get(file) {
            sub.file_occurrences
                .insert(file.to_path_buf(), occs.clone());
            for occ in occs {
                if let Some(sym) = index.symbols.get(&occ.target) {
                    sub.symbols.insert(occ.target, sym.clone());
                }
            }
        }
        for (k, sym) in &index.symbols {
            if sym.file == file {
                sub.symbols.insert(*k, sym.clone());
            }
        }
        for (nom, members) in &index.nominal_members {
            let kept: Vec<_> = members
                .iter()
                .filter(|m| index.symbols.get(&m.key).is_some_and(|s| s.file == file))
                .cloned()
                .collect();
            if !kept.is_empty() {
                sub.nominal_members.insert(*nom, kept);
            }
        }
        if let Some(vis) = index.file_visible_defs.get(file) {
            sub.file_visible_defs
                .insert(file.to_path_buf(), vis.clone());
        }
        self.last_good_index.insert(file.to_path_buf(), sub);
    }

    fn merge_last_good_into(&self, file: &Path, index: &mut SymbolIndex) {
        let Some(good) = self.last_good_index.get(file) else {
            return;
        };
        for (k, sym) in &good.symbols {
            index.symbols.entry(*k).or_insert_with(|| sym.clone());
            if let SymbolKey::Def(def_id) = k {
                let entry = index.defs_by_name.entry(sym.name.clone()).or_default();
                if !entry.contains(def_id) {
                    entry.insert(0, *def_id);
                }
            }
        }
        if !index.file_roots.contains_key(file)
            && let Some(roots) = good.file_roots.get(file)
        {
            index.file_roots.insert(file.to_path_buf(), roots.clone());
        }
        if !index.file_occurrences.contains_key(file)
            && let Some(occs) = good.file_occurrences.get(file)
        {
            index
                .file_occurrences
                .insert(file.to_path_buf(), occs.clone());
        }
        for (nom, members) in &good.nominal_members {
            let dst = index.nominal_members.entry(*nom).or_default();
            for m in members {
                if !dst.iter().any(|x| x.name == m.name) {
                    dst.push(m.clone());
                }
            }
        }
    }

    // ── LSP Feature Queries ─────────────────────────────────────────────────

    pub fn goto_definition(&mut self, file: &Path, pos: LspPosition) -> Vec<JsonValue> {
        let norm = normalize_path(file);
        let Some((text, line_idx)) = self.file_text(&norm) else {
            return Vec::new();
        };
        let offset = line_idx.position_to_offset(&text, pos);
        let snap = self.ensure_snapshot(&norm).clone();
        if let Some(loc) = snap.literal_impl_at(self, &norm, offset) {
            return vec![loc];
        }

        if let Some(occ) = snap.index.occurrence_at(&norm, offset)
            && let Some(sym) = snap.index.symbol(occ.target)
            && let Some(loc) = self.symbol_location_json(sym)
        {
            return vec![loc];
        }

        // Lexical fallback when cursor is on `receiver.member` or `Ident` in an unparsed edit!
        if let Some((recv, member)) = dot_access_at(&text, offset) {
            for sym in self.lookup_dot_members(&snap, &norm, &text, offset, &recv) {
                if sym.name == member
                    && let Some(loc) = self.symbol_location_json(&sym)
                {
                    return vec![loc];
                }
            }
        }
        if let Some((word, _)) = word_at(&text, offset) {
            let defs = snap.index.defs_named(&word);
            if !defs.is_empty() {
                let mut locs = Vec::new();
                for d in defs {
                    if let Some(sym) = snap.index.symbol(SymbolKey::Def(d))
                        && let Some(loc) = self.symbol_location_json(sym)
                    {
                        locs.push(loc);
                        break;
                    }
                }
                return locs;
            }
            if let Some(ref fcu_sem) = snap.fcu_semantics
                && let Some(fcu_sym) = fcu_sem
                    .symbols_by_name
                    .get(&word)
                    .and_then(|list| list.first())
                && let Some(loc) = fcu_symbol_location_json(fcu_sym)
            {
                return vec![loc];
            }
        }
        Vec::new()
    }

    pub fn find_references(
        &mut self,
        file: &Path,
        pos: LspPosition,
        include_decl: bool,
    ) -> Vec<JsonValue> {
        let norm = normalize_path(file);
        let Some((text, line_idx)) = self.file_text(&norm) else {
            return Vec::new();
        };
        let offset = line_idx.position_to_offset(&text, pos);
        let snap = self.ensure_snapshot(&norm).clone();
        let Some(occ) = snap.index.occurrence_at(&norm, offset) else {
            return Vec::new();
        };
        let refs = snap.index.references_to(occ.target, include_decl);
        let mut out = Vec::with_capacity(refs.len());
        for (f, (lo, hi)) in refs {
            if let Some((ftext, flines)) = self.file_text(&f) {
                out.push(JsonValue::object([
                    ("uri", JsonValue::from(path_to_uri(&f))),
                    ("range", flines.span_to_range(&ftext, lo, hi).to_json()),
                ]));
            }
        }
        out
    }

    pub fn document_highlights(&mut self, file: &Path, pos: LspPosition) -> Vec<JsonValue> {
        let norm = normalize_path(file);
        let Some((text, line_idx)) = self.file_text(&norm) else {
            return Vec::new();
        };
        let offset = line_idx.position_to_offset(&text, pos);
        let snap = self.ensure_snapshot(&norm).clone();
        let Some(occ) = snap.index.occurrence_at(&norm, offset) else {
            return Vec::new();
        };
        // LSP DocumentHighlightKind: Text = 1, Read = 2, Write = 3
        snap.index
            .highlights_in_file(&norm, occ.target)
            .into_iter()
            .map(|h| {
                let kind = if h.is_write { 3u32 } else { 2u32 };
                JsonValue::object([
                    (
                        "range",
                        line_idx.span_to_range(&text, h.span.0, h.span.1).to_json(),
                    ),
                    ("kind", JsonValue::from(kind)),
                ])
            })
            .collect()
    }

    pub fn hover(&mut self, file: &Path, pos: LspPosition) -> Option<JsonValue> {
        let norm = normalize_path(file);
        let (text, line_idx) = self.file_text(&norm)?;
        let offset = line_idx.position_to_offset(&text, pos);
        let snap = self.ensure_snapshot(&norm).clone();

        if let Some(occ) = snap.index.occurrence_at(&norm, offset)
            && let Some(sym) = snap.index.symbol(occ.target)
        {
            let range = line_idx.span_to_range(&text, occ.span.0, occ.span.1);
            let fcu_sym = self.lookup_fcu_semantics_for_symbol(&snap, sym);
            if matches!(sym.key, SymbolKey::Local { .. })
                && fcu_sym.is_none()
                && let Some(inferred_ty) = self.lookup_fcu_inferred_local(&snap, sym)
            {
                let mut enriched = sym.clone();
                let kw = if sym.is_mutable { "var" } else { "let" };
                enriched.detail = format!("{kw} {}: {inferred_ty}", sym.name);
                return Some(build_hover_json(&enriched, None, Some(range)));
            }
            return Some(build_hover_json(sym, fcu_sym, Some(range)));
        }

        if let Some((recv, member)) = dot_access_at(&text, offset) {
            for sym in self.lookup_dot_members(&snap, &norm, &text, offset, &recv) {
                if sym.name == member {
                    let range = word_at(&text, offset)
                        .map(|(_, (lo, hi))| line_idx.span_to_range(&text, lo, hi));
                    let fcu_sym = self.lookup_fcu_semantics_for_symbol(&snap, &sym);
                    return Some(build_hover_json(&sym, fcu_sym, range));
                }
            }
            if let Some(ref fcu_sem) = snap.fcu_semantics {
                for m in self.lookup_fcu_dot_members(&snap, fcu_sem, &norm, &text, offset, &recv) {
                    if m.name == member {
                        let range = word_at(&text, offset)
                            .map(|(_, (lo, hi))| line_idx.span_to_range(&text, lo, hi));
                        return Some(build_fcu_only_hover_json(m, range));
                    }
                }
            }
        }

        // Hovering built-in primitives or keywords (`Type`, `NoReturn`, `void`, `Any`, `Self`, etc.)!
        let (word, (lo, hi)) = word_at(&text, offset)?;
        let defs = snap.index.defs_named(&word);
        if let Some(&d) = defs.first()
            && let Some(sym) = snap.index.symbol(SymbolKey::Def(d))
        {
            let fcu_sym = self.lookup_fcu_semantics_for_symbol(&snap, sym);
            return Some(build_hover_json(
                sym,
                fcu_sym,
                Some(line_idx.span_to_range(&text, lo, hi)),
            ));
        }
        if let Some(ref fcu_sem) = snap.fcu_semantics
            && let Some(fcu_sym) = fcu_sem
                .symbols_by_name
                .get(&word)
                .and_then(|list| list.first())
        {
            return Some(build_fcu_only_hover_json(
                fcu_sym,
                Some(line_idx.span_to_range(&text, lo, hi)),
            ));
        }

        let builtin_doc = match word.as_str() {
            "Type" => Some(("Type", "Universe of runtime and comptime types in Flurry.")),
            "void" => Some(("void", "Unit / empty result type.")),
            "NoReturn" => Some(("NoReturn", "Bottom type of diverging computations.")),
            "Any" => Some(("Any", "Top gradual / erased comptime type domain.")),
            "Integer" => Some(("Integer", "Arbitrary-precision compile-time integer type.")),
            "Float" => Some(("Float", "Compile-time floating-point type.")),
            "Symbol" => Some((
                "Symbol",
                "Interned nominal symbol literal type (e.g. `.tag`).",
            )),
            "f16" => Some((
                "f16",
                "IEEE 754 binary16 half-precision floating-point type.",
            )),
            "bf16" => Some(("bf16", "Brain floating-point 16-bit type (`bfloat16`).")),
            "Self" => Some(("Self", "Enclosing nominal or trait implementing type.")),
            _ => None,
        };
        if let Some((sig, doc)) = builtin_doc {
            let md = format!("```flurry\n{sig}\n```\n---\n{doc}");
            return Some(JsonValue::object([
                (
                    "contents",
                    JsonValue::object([
                        ("kind", JsonValue::from("markdown")),
                        ("value", JsonValue::from(md)),
                    ]),
                ),
                ("range", line_idx.span_to_range(&text, lo, hi).to_json()),
            ]));
        }
        None
    }

    pub fn complete(&mut self, file: &Path, pos: LspPosition) -> Vec<JsonValue> {
        let norm = normalize_path(file);
        let Some((text, line_idx)) = self.file_text(&norm) else {
            return Vec::new();
        };
        let offset = line_idx.position_to_offset(&text, pos);
        let snap = self.ensure_snapshot(&norm).clone();

        let line_start = text[..offset].rfind('\n').map(|i| i + 1).unwrap_or(0);
        let line_prefix = &text[line_start..offset];

        // 1. `--%` formatter directive completion inside comments!
        if let Some(after_dir) = line_prefix.trim_start().strip_prefix("--%") {
            return complete_fmt_directives(after_dir.trim());
        }

        // 2. Postfix / member / module access after `.`: e.g. `p.`, `p.no`, `std.io.`!
        if let Some((receiver_chain, partial)) = dot_completion_context(line_prefix) {
            let mut items = Vec::new();
            let mut seen = BTreeSet::new();

            if !receiver_chain.is_empty() {
                for sym in self.lookup_dot_members(&snap, &norm, &text, offset, &receiver_chain) {
                    if sym.name.starts_with(&partial) && seen.insert(sym.name.clone()) {
                        items.push(symbol_to_completion_item(&sym, "0"));
                    }
                }
                if let Some(ref fcu_sem) = snap.fcu_semantics {
                    for fcu_member in self.lookup_fcu_dot_members(
                        &snap,
                        fcu_sem,
                        &norm,
                        &text,
                        offset,
                        &receiver_chain,
                    ) {
                        if fcu_member.name.starts_with(&partial)
                            && seen.insert(fcu_member.name.clone())
                        {
                            items.push(JsonValue::object([
                                ("label", JsonValue::from(fcu_member.name.as_str())),
                                ("kind", JsonValue::from(lsp_completion_kind::METHOD)),
                                ("detail", JsonValue::from(fcu_member.signature.as_str())),
                                (
                                    "sortText",
                                    JsonValue::from(format!("0_{}", fcu_member.name)),
                                ),
                            ]));
                        }
                    }
                }
                // Flurry postfix operators (`docs/grammar/syntax`): `.ref`, `.*`, `.as`, `.dyn`, `.use`, `.await`!
                for (op, detail, insert) in [
                    ("ref", "Take address / reference (.ref)", "ref"),
                    ("*", "Dereference pointer (.*)", "*"),
                    ("as", "Explicit conversion (.as<T>)", "as"),
                    ("dyn", "Dynamic trait coercion (.dyn<Trait>)", "dyn"),
                    ("use", "Explicit capability/value use (.use)", "use"),
                    ("await", "Await async computation (.await)", "await"),
                ] {
                    if op.starts_with(&partial) && seen.insert(op.to_owned()) {
                        items.push(JsonValue::object([
                            ("label", JsonValue::from(op)),
                            ("kind", JsonValue::from(lsp_completion_kind::KEYWORD)),
                            ("detail", JsonValue::from(detail)),
                            ("insertText", JsonValue::from(insert)),
                            ("sortText", JsonValue::from(format!("1_{op}"))),
                        ]));
                    }
                }
            }
            return items;
        }

        // 3. Take-view completion after `'`: e.g. `expr'bitvec`, `Type'attribute`!
        if let Some(view_partial) = quote_view_context(line_prefix) {
            return [
                ("bitvec", "Bit-vector view ('bitvec)"),
                ("tag_name", "Enum tag name view ('tag_name)"),
                ("old", "Pre-state value in ensures ('old)"),
                ("attribute", "Attached attribute metadata view ('attribute)"),
                ("type", "Static type reflection view ('type)"),
                ("intrinsic", "Compiler intrinsic view ('intrinsic)"),
                (
                    "tuple_enumerate",
                    "Structural tuple enumeration ('tuple_enumerate)",
                ),
                (
                    "tuple_indexed",
                    "Indexed structural tuple enumeration ('tuple_indexed)",
                ),
                ("cell", "Storage cell memory view ('cell)"),
                ("refcell", "Referenced storage cell memory view ('refcell)"),
                (
                    "reach",
                    "Carried external reachability memory view ('reach)",
                ),
                (
                    "call_outcomes",
                    "Projected memory effects of a spec call ('call_outcomes)",
                ),
                (
                    "drop_outcomes",
                    "Projected cleanup memory effects of a value ('drop_outcomes)",
                ),
                (
                    "call_view",
                    "Projected return reachability view of a spec call ('call_view)",
                ),
                ("unfold", "Unfold verification predicate view ('unfold)"),
                ("fold", "Fold verification predicate view ('fold)"),
            ]
            .into_iter()
            .filter(|(label, _)| label.starts_with(view_partial))
            .map(|(label, detail)| {
                JsonValue::object([
                    ("label", JsonValue::from(label)),
                    ("kind", JsonValue::from(lsp_completion_kind::PROPERTY)),
                    ("detail", JsonValue::from(detail)),
                ])
            })
            .collect();
        }

        // 4. General lexical + module + prelude + keyword completion!
        let partial = identifier_prefix(line_prefix);
        let mut items = Vec::new();
        let mut seen = BTreeSet::new();

        // 4a. Local symbols declared before `offset` in the same file.
        for sym in snap.index.symbols.values() {
            if matches!(sym.key, SymbolKey::Local { .. })
                && sym.file == norm
                && sym.selection_span.0 <= offset
                && sym.name.starts_with(partial)
                && seen.insert(sym.name.clone())
            {
                items.push(symbol_to_completion_item(sym, "0"));
            }
        }

        // Also include lexically scanned locals from the current unparsed edit!
        for (lname, lty) in lexical_local_types_before(&text, offset) {
            if lname.starts_with(partial) && seen.insert(lname.clone()) {
                items.push(JsonValue::object([
                    ("label", JsonValue::from(lname.as_str())),
                    ("kind", JsonValue::from(lsp_completion_kind::VARIABLE)),
                    ("detail", JsonValue::from(format!("let {lname}: {lty}"))),
                    ("sortText", JsonValue::from(format!("0_{lname}"))),
                ]));
            }
        }

        // 4b. File-visible definitions (current module, ancestor modules, `use` imports, preludes).
        if let Some(vis_list) = snap.index.visible_defs_for(&norm) {
            for (vname, key) in vis_list {
                if vname.starts_with(partial)
                    && seen.insert(vname.clone())
                    && let Some(sym) = snap.index.symbol(*key)
                {
                    let prio = if sym.is_user_pkg { "1" } else { "2" };
                    items.push(symbol_to_completion_item(sym, prio));
                }
            }
        }

        // 4c. Same-package top-level definitions (helpful when `file_visible_defs` fell back on broken file).
        for sym in snap.index.symbols.values() {
            if sym.is_user_pkg
                && matches!(sym.key, SymbolKey::Def(_))
                && !sym.name.starts_with("impl ")
                && !sym.name.starts_with("derive ")
                && !sym.name.starts_with("test")
                && sym.name.starts_with(partial)
                && seen.insert(sym.name.clone())
            {
                items.push(symbol_to_completion_item(sym, "1"));
            }
        }

        // 4d. Well-known package roots (`builtin`, `meta`, `build`, `attrs`, `verification`, `std`).
        for &(pkg_kw, _) in SYSROOT_PACKAGES {
            if pkg_kw.starts_with(partial) && seen.insert(pkg_kw.to_owned()) {
                items.push(JsonValue::object([
                    ("label", JsonValue::from(pkg_kw)),
                    ("kind", JsonValue::from(lsp_completion_kind::MODULE)),
                    (
                        "detail",
                        JsonValue::from(format!("sysroot package {pkg_kw}")),
                    ),
                    ("sortText", JsonValue::from(format!("2_{pkg_kw}"))),
                ]));
            }
        }

        // 4e. Flurry keywords & built-in universe types.
        for kw in FLURRY_KEYWORDS {
            if kw.starts_with(partial) && seen.insert((*kw).to_owned()) {
                items.push(JsonValue::object([
                    ("label", JsonValue::from(*kw)),
                    ("kind", JsonValue::from(lsp_completion_kind::KEYWORD)),
                    ("sortText", JsonValue::from(format!("3_{kw}"))),
                ]));
            }
        }

        items
    }

    fn lookup_dot_members(
        &self,
        snap: &PackageSnapshot,
        file: &Path,
        src: &str,
        cursor_offset: usize,
        receiver_chain: &str,
    ) -> Vec<SymbolInfo> {
        let segments: Vec<&str> = receiver_chain
            .split('.')
            .map(str::trim)
            .filter(|s| !s.is_empty() && *s != "*" && *s != "ref")
            .collect();
        if segments.is_empty() {
            return Vec::new();
        }

        // Resolve first segment:
        // 1) Local variable / parameter at cursor in `file` via HIR `local_type_hints`
        // 2) Lexical fallback only if the file failed to parse cleanly
        // 3) Nominal type / module in `defs_by_name` (including sysroot packages `std`, `builtin`, `meta`)
        let first = segments[0];
        let mut candidate_defs: Vec<DefId> = Vec::new();

        // Check HIR local occurrences in this file declared before `cursor_offset`.
        for sym in snap.index.symbols.values() {
            if sym.file == file
                && sym.name == first
                && sym.selection_span.0 <= cursor_offset
                && let Some(&nom_def) = snap.index.local_type_hints.get(&sym.key)
                && !candidate_defs.contains(&nom_def)
            {
                candidate_defs.push(nom_def);
            }
        }

        // Only fall back to lexical local scanning when HIR didn't already resolve `first`.
        if candidate_defs.is_empty() {
            let lex_locals = lexical_local_types_before(src, cursor_offset);
            if let Some(ty_name) = lex_locals.get(first) {
                for d in snap.index.defs_named(ty_name) {
                    if !candidate_defs.contains(&d) {
                        candidate_defs.push(d);
                    }
                }
            }
        }

        // Check direct module / nominal type name (`Point`, `std`, `builtin`, `meta`, etc.).
        for d in snap.index.defs_named(first) {
            if !candidate_defs.contains(&d) {
                candidate_defs.push(d);
            }
        }

        // Walk remaining chain segments (`a.b.c.`) using HIR-resolved member & type hints.
        for &seg in &segments[1..] {
            let mut next_defs = Vec::new();
            for cur_def in candidate_defs {
                for m in snap.index.members_of(cur_def) {
                    if m.name == seg {
                        match m.key {
                            SymbolKey::Def(d) => {
                                if let Some(ret_nom) = snap.index.type_hint(m.key) {
                                    next_defs.push(ret_nom);
                                } else {
                                    next_defs.push(d);
                                }
                            }
                            SymbolKey::Field { .. } => {
                                if let Some(field_nom) = snap.index.type_hint(m.key) {
                                    next_defs.push(field_nom);
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
            candidate_defs = next_defs;
        }

        let mut out = Vec::new();
        let mut seen = BTreeSet::new();
        for d in candidate_defs {
            for m in snap.index.members_of(d) {
                if seen.insert((m.name.clone(), m.key))
                    && let Some(sym) = snap.index.symbol(m.key)
                {
                    out.push(sym.clone());
                }
            }
        }
        out
    }

    fn lookup_fcu_dot_members<'a>(
        &self,
        snap: &PackageSnapshot,
        fcu_sem: &'a FcuPackageSemantics,
        file: &Path,
        src: &str,
        cursor_offset: usize,
        receiver_chain: &str,
    ) -> Vec<&'a FcuSymbolSemantics> {
        let first = receiver_chain
            .split('.')
            .map(str::trim)
            .find(|s| !s.is_empty() && *s != "*" && *s != "ref")
            .unwrap_or("");
        if first.is_empty() {
            return Vec::new();
        }
        let mut type_names: BTreeSet<String> = BTreeSet::new();
        type_names.insert(first.to_owned());
        for sym in snap.index.symbols.values() {
            if sym.file == file
                && sym.name == first
                && sym.selection_span.0 <= cursor_offset
                && let Some(&nom_def) = snap.index.local_type_hints.get(&sym.key)
                && let Some(nom_sym) = snap.index.symbol(SymbolKey::Def(nom_def))
            {
                type_names.insert(nom_sym.name.clone());
            }
        }
        if let Some(ty_name) = lexical_local_types_before(src, cursor_offset).get(first) {
            type_names.insert(ty_name.clone());
        }
        let mut out = Vec::new();
        for tn in type_names {
            if let Some(members) = fcu_sem.nominal_members.get(&tn) {
                out.extend(members.iter());
            }
        }
        out
    }

    fn lookup_fcu_semantics_for_symbol<'a>(
        &self,
        snap: &'a PackageSnapshot,
        sym: &SymbolInfo,
    ) -> Option<&'a FcuSymbolSemantics> {
        let fcu_sem = snap.fcu_semantics.as_ref()?;
        if let Some((ftext, flines)) = self.file_text(&sym.file) {
            let def_line = flines.offset_to_position(&ftext, sym.selection_span.0).line;
            if let Some(found) = fcu_sem
                .symbols_by_def_loc
                .get(&(sym.file.clone(), def_line))
            {
                return Some(found);
            }
        }
        if let Some(ref container) = sym.container_name
            && !container.is_empty()
        {
            let qname = format!("{container}.{}", sym.name);
            if let Some(found) = fcu_sem.symbols_by_qname.get(&qname) {
                return Some(found);
            }
        }
        if let Some(found) = fcu_sem.symbols_by_qname.get(&sym.name) {
            return Some(found);
        }
        fcu_sem
            .symbols_by_name
            .get(&sym.name)
            .and_then(|list| if list.len() == 1 { list.first() } else { None })
    }

    pub fn signature_help(&mut self, file: &Path, pos: LspPosition) -> Option<JsonValue> {
        let norm = normalize_path(file);
        let (text, line_idx) = self.file_text(&norm)?;
        let offset = line_idx.position_to_offset(&text, pos);
        let snap = self.ensure_snapshot(&norm).clone();

        let (callee_span, active_param) = enclosing_call_context(&text, offset)?;
        let callee_text = text[callee_span.0..callee_span.1].trim();

        // Try exact HIR occurrence on the callee end first!
        let mut target_sym: Option<SymbolInfo> = snap
            .index
            .occurrence_at(&norm, callee_span.1.saturating_sub(1))
            .and_then(|occ| snap.index.symbol(occ.target))
            .cloned();

        // Fallback to member or name lookup!
        if target_sym.is_none() {
            if let Some((recv, method)) = callee_text.rsplit_once('.') {
                target_sym = self
                    .lookup_dot_members(&snap, &norm, &text, callee_span.0, recv.trim())
                    .into_iter()
                    .find(|s| s.name == method.trim());
            } else {
                let defs = snap.index.defs_named(callee_text);
                target_sym = defs
                    .into_iter()
                    .filter_map(|d| snap.index.symbol(SymbolKey::Def(d)))
                    .find(|s| !s.params.is_empty() || s.detail.contains("fn "))
                    .cloned();
            }
        }

        let sym = target_sym?;
        let fcu_sym = self.lookup_fcu_semantics_for_symbol(&snap, &sym);
        // For method calls `recv.method(arg0, ...)`, strip leading `self` / `*self` parameter!
        let is_method_call = callee_text.contains('.');
        let skip_self = usize::from(
            is_method_call
                && sym
                    .params
                    .first()
                    .is_some_and(|p| p.label == "self" || p.label == "*self"),
        );
        let visible_params: Vec<JsonValue> = sym
            .params
            .iter()
            .skip(skip_self)
            .map(|p| JsonValue::object([("label", JsonValue::from(p.label.as_str()))]))
            .collect();

        let label = fcu_sym
            .filter(|f| !f.signature.is_empty())
            .map(|f| f.signature.as_str())
            .unwrap_or(sym.detail.as_str());
        let mut sig_obj = vec![
            ("label", JsonValue::from(label)),
            ("parameters", JsonValue::Array(visible_params)),
        ];
        let mut doc_md = String::new();
        if let Some(ref doc) = sym.doc {
            doc_md.push_str(doc);
        }
        if let Some(fcu) = fcu_sym {
            append_fcu_metadata_md(&mut doc_md, fcu);
        }
        let doc_trimmed = doc_md.trim();
        if !doc_trimmed.is_empty() {
            sig_obj.push((
                "documentation",
                JsonValue::object([
                    ("kind", JsonValue::from("markdown")),
                    ("value", JsonValue::from(doc_trimmed)),
                ]),
            ));
        }

        Some(JsonValue::object([
            (
                "signatures",
                JsonValue::Array(vec![JsonValue::object(sig_obj)]),
            ),
            ("activeSignature", JsonValue::from(0u32)),
            ("activeParameter", JsonValue::from(active_param as u32)),
        ]))
    }

    pub fn document_symbols(&mut self, file: &Path) -> Vec<JsonValue> {
        let norm = normalize_path(file);
        let Some((text, line_idx)) = self.file_text(&norm) else {
            return Vec::new();
        };
        let snap = self.ensure_snapshot(&norm).clone();

        if (snap.parsed_cleanly.contains(&norm) || self.last_good_index.contains_key(&norm))
            && let Some(roots) = snap.index.file_roots_for(&norm)
            && !roots.is_empty()
        {
            return roots
                .iter()
                .filter_map(|&k| build_document_symbol_json(k, &snap.index, &text, &line_idx))
                .collect();
        }

        // Lexical fallback outline if the file has never parsed cleanly yet!
        lexical_fallback_symbols(&norm, &text)
            .into_iter()
            .map(|sym| {
                let range = line_idx.span_to_range(&text, sym.full_span.0, sym.full_span.1);
                let sel = line_idx.span_to_range(&text, sym.selection_span.0, sym.selection_span.1);
                JsonValue::object([
                    ("name", JsonValue::from(sym.name)),
                    ("detail", JsonValue::from(sym.detail)),
                    ("kind", JsonValue::from(sym.kind)),
                    ("range", range.to_json()),
                    ("selectionRange", sel.to_json()),
                ])
            })
            .collect()
    }

    pub fn workspace_symbols(&mut self, query: &str) -> Vec<JsonValue> {
        // Ensure all workspace roots and open documents are indexed.
        let roots = self.workspace_roots.clone();
        for r in roots {
            if self.is_package_root_dir(&r) {
                let _ = self.ensure_snapshot(&r);
            }
        }
        let open_files: Vec<PathBuf> = self.open_docs.keys().cloned().collect();
        for f in open_files {
            let _ = self.ensure_snapshot(&f);
        }

        let q_lower = query.to_ascii_lowercase();
        let mut results = Vec::new();
        let mut seen = BTreeSet::new();

        let snaps: Vec<PackageSnapshot> = self.snapshots.values().cloned().collect();
        for snap in snaps {
            for sym in snap.index.all_symbols() {
                if matches!(sym.key, SymbolKey::Local { .. }) {
                    continue;
                }
                if !q_lower.is_empty() && !sym.name.to_ascii_lowercase().contains(&q_lower) {
                    continue;
                }
                // Prioritize user packages; only include sysroot symbols when a non-empty query matches!
                if !sym.is_user_pkg && q_lower.is_empty() {
                    continue;
                }
                if !seen.insert((sym.file.clone(), sym.selection_span, sym.name.clone())) {
                    continue;
                }
                if let Some(loc) = self.symbol_location_json(sym) {
                    let mut fields = vec![
                        ("name", JsonValue::from(sym.name.as_str())),
                        ("kind", JsonValue::from(sym.kind)),
                        ("location", loc),
                    ];
                    if let Some(ref c) = sym.container_name {
                        fields.push(("containerName", JsonValue::from(c.as_str())));
                    }
                    results.push((
                        !sym.is_user_pkg,
                        sym.name.clone(),
                        JsonValue::object(fields),
                    ));
                }
            }
        }
        results.sort_by(|a, b| (a.0, &a.1).cmp(&(b.0, &b.1)));
        results.truncate(250);
        results.into_iter().map(|(_, _, j)| j).collect()
    }

    pub fn prepare_rename(&mut self, file: &Path, pos: LspPosition) -> Option<JsonValue> {
        let norm = normalize_path(file);
        let (text, line_idx) = self.file_text(&norm)?;
        let offset = line_idx.position_to_offset(&text, pos);
        let snap = self.ensure_snapshot(&norm).clone();
        let occ = snap.index.occurrence_at(&norm, offset)?;
        let sym = snap.index.symbol(occ.target)?;
        if !sym.is_user_pkg || sym.name == "self" || sym.name == "Self" {
            return None;
        }
        let range = line_idx.span_to_range(&text, occ.span.0, occ.span.1);
        Some(JsonValue::object([
            ("range", range.to_json()),
            ("placeholder", JsonValue::from(sym.name.as_str())),
        ]))
    }

    pub fn rename(
        &mut self,
        file: &Path,
        pos: LspPosition,
        new_name: &str,
    ) -> Result<JsonValue, String> {
        if !is_valid_flurry_ident(new_name) {
            return Err(format!("`{new_name}` is not a valid Flurry identifier"));
        }
        let norm = normalize_path(file);
        let Some((text, line_idx)) = self.file_text(&norm) else {
            return Err(String::from("file content unavailable"));
        };
        let offset = line_idx.position_to_offset(&text, pos);
        let snap = self.ensure_snapshot(&norm).clone();
        let Some(occ) = snap.index.occurrence_at(&norm, offset) else {
            return Err(String::from("no symbol at cursor position"));
        };
        let Some(sym) = snap.index.symbol(occ.target) else {
            return Err(String::from("symbol definition unavailable"));
        };
        if !sym.is_user_pkg {
            return Err(String::from("cannot rename sysroot library definitions"));
        }

        let refs = snap.index.references_to(occ.target, true);
        let mut by_uri: BTreeMap<String, Vec<JsonValue>> = BTreeMap::new();
        for (fpath, (lo, hi)) in refs {
            if let Some((ftext, flines)) = self.file_text(&fpath) {
                let uri = path_to_uri(&fpath);
                by_uri.entry(uri).or_default().push(JsonValue::object([
                    ("range", flines.span_to_range(&ftext, lo, hi).to_json()),
                    ("newText", JsonValue::from(new_name)),
                ]));
            }
        }
        let changes = JsonValue::Object(
            by_uri
                .into_iter()
                .map(|(k, v)| (k, JsonValue::Array(v)))
                .collect(),
        );
        Ok(JsonValue::object([("changes", changes)]))
    }

    pub fn folding_ranges(&self, file: &Path) -> Vec<JsonValue> {
        let Some((text, _)) = self.file_text(file) else {
            return Vec::new();
        };
        folding_ranges_for_text(&text)
    }

    pub fn semantic_tokens(&mut self, file: &Path) -> Vec<u32> {
        let norm = normalize_path(file);
        let Some((text, line_idx)) = self.file_text(&norm) else {
            return Vec::new();
        };
        let snap = self.ensure_snapshot(&norm).clone();
        build_semantic_tokens(&text, &line_idx, &norm, Some(&snap.index))
    }

    pub fn format_document(&self, file: &Path) -> Result<Vec<JsonValue>, String> {
        let norm = normalize_path(file);
        let Some((text, _)) = self.file_text(&norm) else {
            return Ok(Vec::new());
        };
        format_text(&norm, &text)
    }

    /// LSP 3.17 `textDocument/typeDefinition`: jump from any variable, parameter,
    /// field, or callable to the definition of its type.
    pub fn type_definition(&mut self, file: &Path, pos: LspPosition) -> Vec<JsonValue> {
        let norm = normalize_path(file);
        let Some((text, line_idx)) = self.file_text(&norm) else {
            return Vec::new();
        };
        let offset = line_idx.position_to_offset(&text, pos);
        let snap = self.ensure_snapshot(&norm).clone();

        let mut target_defs: Vec<DefId> = Vec::new();
        if let Some(occ) = snap.index.occurrence_at(&norm, offset) {
            if let Some(&ty_def) = snap.index.local_type_hints.get(&occ.target) {
                target_defs.push(ty_def);
            } else if let Some(ty_def) = snap.index.type_hint(occ.target) {
                target_defs.push(ty_def);
            } else if let Some(sym) = snap.index.symbol(occ.target) {
                // Fallback to FCU-elaborated local type or declared type name in `sym.detail`.
                let ty_str = self
                    .lookup_fcu_inferred_local(&snap, sym)
                    .map(str::to_owned)
                    .or_else(|| extract_type_head_from_detail(&sym.detail));
                if let Some(raw_ty) = ty_str {
                    let head = extract_nominal_head(&raw_ty);
                    if !head.is_empty() {
                        target_defs.extend(snap.index.defs_named(head));
                    }
                }
            }
        } else if let Some((word, _)) = word_at(&text, offset) {
            if let Some(ty_name) = lexical_local_types_before(&text, offset).get(&word) {
                target_defs.extend(snap.index.defs_named(extract_nominal_head(ty_name)));
            }
        }

        let mut out = Vec::new();
        let mut seen = BTreeSet::new();
        for def_id in target_defs {
            if let Some(sym) = snap.index.symbol(SymbolKey::Def(def_id))
                && seen.insert((sym.file.clone(), sym.selection_span))
                && let Some(loc) = self.symbol_location_json(sym)
            {
                out.push(loc);
            }
        }
        out
    }

    /// LSP 3.17 `textDocument/implementation`: jump from a trait, nominal type,
    /// or trait method to all implementing `impl` / `comptime impl` blocks or methods.
    pub fn implementations(&mut self, file: &Path, pos: LspPosition) -> Vec<JsonValue> {
        let norm = normalize_path(file);
        let Some((text, line_idx)) = self.file_text(&norm) else {
            return Vec::new();
        };
        let offset = line_idx.position_to_offset(&text, pos);
        let snap = self.ensure_snapshot(&norm).clone();
        if let Some(loc) = snap.literal_impl_at(self, &norm, offset) {
            return vec![loc];
        }

        let target_sym = snap
            .index
            .occurrence_at(&norm, offset)
            .and_then(|occ| snap.index.symbol(occ.target))
            .cloned()
            .or_else(|| {
                let (word, _) = word_at(&text, offset)?;
                snap.index
                    .defs_named(&word)
                    .into_iter()
                    .find_map(|d| snap.index.symbol(SymbolKey::Def(d)).cloned())
            });
        let Some(sym) = target_sym else {
            return Vec::new();
        };

        let mut out: Vec<JsonValue> = Vec::new();
        let mut seen: BTreeSet<(PathBuf, u32)> = BTreeSet::new();

        let push_loc = |out: &mut Vec<JsonValue>,
                        seen: &mut BTreeSet<(PathBuf, u32)>,
                        loc_file: &Path,
                        line: u32| {
            let norm_loc = normalize_path(loc_file);
            if seen.insert((norm_loc.clone(), line)) {
                let range = LspRange::new(LspPosition::new(line, 0), LspPosition::new(line, 0));
                out.push(JsonValue::object([
                    ("uri", JsonValue::from(path_to_uri(&norm_loc))),
                    ("range", range.to_json()),
                ]));
            }
        };

        // Case 1: Trait method -> jump to matching method in every `impl <Trait> for ...`!
        let is_trait_method = sym.kind == crate::index::lsp_symbol_kind::METHOD
            || sym.kind == crate::index::lsp_symbol_kind::FUNCTION;
        if is_trait_method
            && let Some(ref trait_container) = sym.container_name
            && !trait_container.is_empty()
        {
            if let Some(ref fcu_sem) = snap.fcu_semantics
                && let Some(impls) = fcu_sem.impl_locations_by_trait.get(trait_container)
            {
                for imp in impls {
                    if let Some((_, mline)) = imp.methods.iter().find(|(mn, _)| mn == &sym.name) {
                        push_loc(&mut out, &mut seen, &imp.file, *mline);
                    } else {
                        push_loc(&mut out, &mut seen, &imp.file, imp.line);
                    }
                }
            }
            for cand in snap.index.all_symbols() {
                if is_impl_symbol_for_trait(cand, trait_container) {
                    let mut matched_method = false;
                    for &child_key in &cand.children {
                        if let Some(child) = snap.index.symbol(child_key)
                            && child.name == sym.name
                            && let Some((ctext, clines)) = self.file_text(&child.file)
                        {
                            let line = clines
                                .offset_to_position(&ctext, child.selection_span.0)
                                .line;
                            push_loc(&mut out, &mut seen, &child.file, line);
                            matched_method = true;
                        }
                    }
                    if !matched_method && let Some((ctext, clines)) = self.file_text(&cand.file) {
                        let line = clines
                            .offset_to_position(&ctext, cand.selection_span.0)
                            .line;
                        push_loc(&mut out, &mut seen, &cand.file, line);
                    }
                }
            }
            if !out.is_empty() {
                return out;
            }
        }

        // Case 2: Trait or nominal type (`struct`, `enum`, `union`, `trait`).
        if let Some(ref fcu_sem) = snap.fcu_semantics {
            if let Some(impls) = fcu_sem.impl_locations_by_trait.get(&sym.name) {
                for imp in impls {
                    push_loc(&mut out, &mut seen, &imp.file, imp.line);
                }
            }
            if let Some(impls) = fcu_sem.impl_locations_by_type.get(&sym.name) {
                for imp in impls {
                    push_loc(&mut out, &mut seen, &imp.file, imp.line);
                }
            }
        }
        for cand in snap.index.all_symbols() {
            if is_impl_symbol_for_trait(cand, &sym.name) || is_impl_symbol_for_type(cand, &sym.name)
            {
                if let Some((ctext, clines)) = self.file_text(&cand.file) {
                    let line = clines
                        .offset_to_position(&ctext, cand.selection_span.0)
                        .line;
                    push_loc(&mut out, &mut seen, &cand.file, line);
                }
            }
        }
        out
    }

    /// LSP 3.17 `textDocument/inlayHint`: inferred type hints for unannotated `let`/`var`
    /// bindings (prioritizing authoritative FCU types, falling back to HIR type hints).
    pub fn inlay_hints(&mut self, file: &Path, range: Option<LspRange>) -> Vec<JsonValue> {
        let norm = normalize_path(file);
        let Some((text, line_idx)) = self.file_text(&norm) else {
            return Vec::new();
        };
        let snap = self.ensure_snapshot(&norm).clone();
        let mut hints = Vec::new();
        let mut seen_positions: BTreeSet<(u32, u32)> = BTreeSet::new();

        for sym in snap.index.symbols.values() {
            if !matches!(sym.key, SymbolKey::Local { .. }) || sym.file != norm {
                continue;
            }
            if sym.name.is_empty() || sym.name.starts_with('_') || sym.name == "self" {
                continue;
            }
            let (lo, hi) = sym.selection_span;
            if hi == 0 || hi > text.len() || lo >= hi {
                continue;
            }
            // Only annotate `let` / `var` bindings (not function parameters) that lack explicit `: Type`.
            let before = text[..lo].trim_end();
            let is_let_or_var = before.ends_with("let") || before.ends_with("var");
            if !is_let_or_var {
                continue;
            }
            let after = text[hi..].trim_start();
            if after.starts_with(':') {
                continue;
            }

            let end_pos = line_idx.offset_to_position(&text, hi);
            if let Some(r) = range {
                if end_pos.line < r.start.line || end_pos.line > r.end.line {
                    continue;
                }
            }

            let inferred_ty = self
                .lookup_fcu_inferred_local(&snap, sym)
                .map(str::to_owned)
                .or_else(|| {
                    snap.index
                        .local_type_hints
                        .get(&sym.key)
                        .and_then(|&d| snap.index.symbol(SymbolKey::Def(d)))
                        .map(|s| s.name.clone())
                });
            let Some(ty_label) = inferred_ty else {
                continue;
            };
            if ty_label.is_empty() || ty_label == "Any" || ty_label == "<error>" {
                continue;
            }
            if !seen_positions.insert((end_pos.line, end_pos.character)) {
                continue;
            }
            // LSP InlayHintKind: Type = 1, Parameter = 2
            hints.push(JsonValue::object([
                ("position", end_pos.to_json()),
                ("label", JsonValue::from(format!(": {ty_label}"))),
                ("kind", JsonValue::from(1u32)),
                ("paddingLeft", JsonValue::Bool(false)),
                ("paddingRight", JsonValue::Bool(false)),
            ]));
        }
        hints
    }

    /// LSP 3.17 `textDocument/codeAction`: quick-fix auto-imports for unresolved names
    /// and document formatting actions.
    pub fn code_actions(
        &mut self,
        file: &Path,
        range: LspRange,
        context_diagnostics: &[JsonValue],
        only_kinds: &[String],
        format_enabled: bool,
    ) -> Vec<JsonValue> {
        let norm = normalize_path(file);
        let Some((text, line_idx)) = self.file_text(&norm) else {
            return Vec::new();
        };
        let snap = self.ensure_snapshot(&norm).clone();
        let uri = path_to_uri(&norm);

        let wants_quickfix = only_kinds.is_empty()
            || only_kinds
                .iter()
                .any(|k| k == "quickfix" || k.starts_with("quickfix."));
        let wants_source_fmt = only_kinds.is_empty()
            || only_kinds
                .iter()
                .any(|k| k == "source" || k == "source.formatDocument");

        let mut actions = Vec::new();

        if wants_quickfix {
            let mut missing_names: Vec<(String, Option<JsonValue>)> = Vec::new();
            let mut seen_names: BTreeSet<String> = BTreeSet::new();

            for d in context_diagnostics {
                if let Some(msg) = d.get_str("message")
                    && let Some(ident) = extract_unresolved_ident(msg)
                    && seen_names.insert(ident.clone())
                {
                    missing_names.push((ident, Some(d.clone())));
                }
            }
            if let Some(file_diags) = snap.diagnostics.get(&norm) {
                for d in file_diags {
                    if ranges_overlap(d.range, range)
                        && let Some(ident) = extract_unresolved_ident(&d.message)
                        && seen_names.insert(ident.clone())
                    {
                        missing_names.push((ident, Some(d.to_json())));
                    }
                }
            }

            let insert_pos = find_use_insert_position(&text);
            let insert_range = LspRange::new(insert_pos, insert_pos);

            for (ident, diag_json) in missing_names {
                let mut candidates: Vec<String> = Vec::new();
                for def_id in snap.index.defs_named(&ident) {
                    if let Some(sym) = snap.index.symbol(SymbolKey::Def(def_id))
                        && let Some(import_path) = build_import_path_for_symbol(sym)
                        && !candidates.contains(&import_path)
                    {
                        candidates.push(import_path);
                    }
                }
                if let Some(ref fcu_sem) = snap.fcu_semantics
                    && let Some(list) = fcu_sem.symbols_by_name.get(&ident)
                {
                    for fcu_sym in list {
                        if fcu_sym.qualified_name.contains('.')
                            && !candidates.contains(&fcu_sym.qualified_name)
                        {
                            candidates.push(fcu_sym.qualified_name.clone());
                        }
                    }
                }
                candidates.sort();
                for import_path in candidates.into_iter().take(5) {
                    let edit = JsonValue::object([(
                        "changes",
                        JsonValue::object([(
                            uri.as_str(),
                            JsonValue::Array(vec![JsonValue::object([
                                ("range", insert_range.to_json()),
                                ("newText", JsonValue::from(format!("use {import_path};\n"))),
                            ])]),
                        )]),
                    )]);
                    let mut fields = vec![
                        ("title", JsonValue::from(format!("Import `{import_path}`"))),
                        ("kind", JsonValue::from("quickfix")),
                        ("edit", edit),
                    ];
                    if let Some(ref dj) = diag_json {
                        fields.push(("diagnostics", JsonValue::Array(vec![dj.clone()])));
                    }
                    actions.push(JsonValue::object(fields));
                }
            }
        }

        if wants_source_fmt && format_enabled {
            if let Ok(edits) = format_text(&norm, &text)
                && !edits.is_empty()
            {
                let edit = JsonValue::object([(
                    "changes",
                    JsonValue::object([(uri.as_str(), JsonValue::Array(edits))]),
                )]);
                actions.push(JsonValue::object([
                    ("title", JsonValue::from("Format Flurry document")),
                    ("kind", JsonValue::from("source.formatDocument")),
                    ("edit", edit),
                ]));
            }
        }

        let _ = line_idx;
        actions
    }

    /// LSP 3.17 `textDocument/selectionRange`.
    pub fn selection_ranges(&self, file: &Path, positions: &[LspPosition]) -> Vec<JsonValue> {
        let Some((text, _)) = self.file_text(file) else {
            return Vec::new();
        };
        selection_ranges_for_text(&text, positions)
    }

    /// LSP 3.17 `textDocument/diagnostic` (pull diagnostics).
    pub fn pull_diagnostics(&mut self, file: &Path) -> JsonValue {
        let norm = normalize_path(file);
        let snap = self.ensure_snapshot(&norm).clone();
        let raw = snap
            .diagnostics
            .get(&norm)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let filtered = self.filter_diagnostics(raw);
        let items: Vec<JsonValue> = filtered.iter().map(LspDiagnostic::to_json).collect();
        JsonValue::object([
            ("kind", JsonValue::from("full")),
            ("items", JsonValue::Array(items)),
        ])
    }

    fn lookup_fcu_inferred_local<'a>(
        &self,
        snap: &'a PackageSnapshot,
        sym: &SymbolInfo,
    ) -> Option<&'a str> {
        let fcu_sem = snap.fcu_semantics.as_ref()?;
        let (ftext, flines) = self.file_text(&sym.file)?;
        let line = flines.offset_to_position(&ftext, sym.selection_span.0).line;
        fcu_sem
            .inferred_locals
            .get(&(sym.file.clone(), line, sym.name.clone()))
            .map(String::as_str)
    }

    fn symbol_location_json(&self, sym: &SymbolInfo) -> Option<JsonValue> {
        let (ftext, flines) = self.file_text(&sym.file)?;
        let range = flines.span_to_range(&ftext, sym.selection_span.0, sym.selection_span.1);
        Some(JsonValue::object([
            ("uri", JsonValue::from(path_to_uri(&sym.file))),
            ("range", range.to_json()),
        ]))
    }
}

// ── Helper Functions ─────────────────────────────────────────────────────────

/// Returns `true` when `diag` is a name-resolution diagnostic (`E4000..=E4999`).
pub fn is_name_resolution_diagnostic(diag: &LspDiagnostic) -> bool {
    let Some(code) = diag.code.as_deref() else {
        return false;
    };
    let Some(num_str) = code.strip_prefix('E') else {
        return false;
    };
    num_str
        .parse::<u32>()
        .is_ok_and(|n| (4000..=4999).contains(&n))
}

/// Format raw Flurry source text directly (panic-safe, independent of package HIR snapshots).
pub fn format_text(file: &Path, text: &str) -> Result<Vec<JsonValue>, String> {
    let norm = normalize_path(file);
    let line_idx = LineIndex::new(text);
    let config = fmt::FormatConfig::discover(norm.parent().unwrap_or(Path::new(".")), None)
        .unwrap_or_default();
    let display = norm.to_string_lossy().into_owned();
    let formatted_res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        fmt::format_source(text, &display, &config, false)
    }));
    let res = match formatted_res {
        Ok(Ok(r)) => r,
        Ok(Err(e)) => return Err(e.to_string()),
        Err(_) => return Err(String::from("internal panic during formatting")),
    };
    if res.formatted == text {
        return Ok(Vec::new());
    }
    Ok(vec![JsonValue::object([
        ("range", line_idx.full_range(text).to_json()),
        ("newText", JsonValue::from(res.formatted)),
    ])])
}

/// Compute LSP folding ranges directly from raw source text (independent of package HIR snapshots).
pub fn folding_ranges_for_text(text: &str) -> Vec<JsonValue> {
    let line_idx = LineIndex::new(text);
    let (tokens, _, _) = lex(text, BytePos(0));
    let mut ranges = Vec::new();
    let mut brace_stack: Vec<(TokenKind, u32)> = Vec::new();

    for tok in &tokens {
        if tok.to <= tok.from || tok.to > text.len() {
            continue;
        }
        let start_line = line_idx.offset_to_position(text, tok.from).line;
        let end_line = line_idx
            .offset_to_position(text, tok.to.saturating_sub(1))
            .line;
        match tok.kind {
            TokenKind::Comment if end_line > start_line => {
                ranges.push(JsonValue::object([
                    ("startLine", JsonValue::from(start_line)),
                    ("endLine", JsonValue::from(end_line)),
                    ("kind", JsonValue::from("comment")),
                ]));
            }
            TokenKind::LBrace | TokenKind::LParen | TokenKind::LBracket => {
                brace_stack.push((tok.kind, start_line));
            }
            TokenKind::RBrace | TokenKind::RParen | TokenKind::RBracket => {
                let expected = match tok.kind {
                    TokenKind::RBrace => TokenKind::LBrace,
                    TokenKind::RParen => TokenKind::LParen,
                    _ => TokenKind::LBracket,
                };
                if let Some(pos) = brace_stack.iter().rposition(|(k, _)| *k == expected) {
                    let (_, open_line) = brace_stack.remove(pos);
                    if end_line > open_line {
                        ranges.push(JsonValue::object([
                            ("startLine", JsonValue::from(open_line)),
                            (
                                "endLine",
                                JsonValue::from(end_line.saturating_sub(1).max(open_line)),
                            ),
                            ("kind", JsonValue::from("region")),
                        ]));
                    }
                }
            }
            _ => {}
        }
    }
    ranges
}

pub fn normalize_path(path: &Path) -> PathBuf {
    if let Ok(canon) = fs::canonicalize(path) {
        return canon;
    }
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path)
    };
    let mut out = PathBuf::new();
    for comp in abs.components() {
        match comp {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    if let Some(parent) = out.parent()
        && let Some(fname) = out.file_name()
        && let Ok(canon_parent) = fs::canonicalize(parent)
    {
        return canon_parent.join(fname);
    }
    out
}

fn sanitize_ident(raw: &str) -> String {
    let mut s = String::new();
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            s.push(ch);
        } else if ch == '-' {
            s.push('_');
        }
    }
    if s.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        s.insert(0, '_');
    }
    s
}

fn discover_package_files(root: &Path, exclusions: &[PathBuf]) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let mut files = Vec::new();
    let mut dirs = Vec::new();
    walk_pkg_dir(root, root, exclusions, &mut files, &mut dirs);
    files.sort();
    dirs.sort();
    (files, dirs)
}

fn walk_pkg_dir(
    root: &Path,
    dir: &Path,
    exclusions: &[PathBuf],
    files: &mut Vec<PathBuf>,
    dirs: &mut Vec<PathBuf>,
) {
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = rd.filter_map(Result::ok).collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') || IGNORED_DIRS.contains(&name.as_str()) {
            continue;
        }
        // Never crawl symlinked directories (e.g. external reference symlinks like `proposal_trace`).
        if entry.file_type().is_ok_and(|ft| ft.is_symlink()) {
            continue;
        }
        let norm = normalize_path(&path);
        if exclusions.iter().any(|ex| norm.starts_with(ex)) {
            continue;
        }
        if path.is_dir() {
            // Skip nested independent packages that define their own manifest `package.fl`
            // or entry `lib.fl` / `main.fl` (except `<root>/src`, which holds the package's
            // own entry root under `package.fl` layouts). A plain source module named
            // `package.fl` inside a submodule directory (e.g. `library/build/info/package.fl`)
            // is NOT a nested package root.
            let is_pkg_src_dir = dir == root && name == "src";
            if path != root
                && !is_pkg_src_dir
                && (is_package_manifest_dir(&path)
                    || path.join("lib.fl").is_file()
                    || path.join("main.fl").is_file())
            {
                continue;
            }
            if let Ok(rel) = path.strip_prefix(root) {
                dirs.push(rel.to_path_buf());
            }
            walk_pkg_dir(root, &path, exclusions, files, dirs);
        } else if path.extension().is_some_and(|e| e == "fl")
            && name != "flurryfmt.fl"
            && !(name == "package.fl" && (dir == root || is_package_manifest_dir(dir)))
            && let Ok(rel) = path.strip_prefix(root)
        {
            files.push(rel.to_path_buf());
        }
    }
}

fn is_manifest_text(text: &str) -> bool {
    text.contains("PACKAGE") || text.contains("UMBRELLA")
}

fn is_package_manifest_dir(dir: &Path) -> bool {
    let manifest = dir.join("package.fl");
    if !manifest.is_file() {
        return false;
    }
    dir.join("src").is_dir() || fs::read_to_string(&manifest).is_ok_and(|s| is_manifest_text(&s))
}

fn push_unique_diag(
    map: &mut BTreeMap<PathBuf, Vec<LspDiagnostic>>,
    file: PathBuf,
    diag: LspDiagnostic,
) {
    let list = map.entry(file).or_default();
    if !list.iter().any(|existing| {
        existing.range == diag.range
            && existing.severity == diag.severity
            && existing.message == diag.message
    }) {
        list.push(diag);
    }
}

fn fcu_symbol_location_json(sym: &FcuSymbolSemantics) -> Option<JsonValue> {
    let file = sym.file.as_ref()?;
    let line = sym.line.unwrap_or(0);
    let range = LspRange::new(LspPosition::new(line, 0), LspPosition::new(line, 0));
    Some(JsonValue::object([
        ("uri", JsonValue::from(path_to_uri(file))),
        ("range", range.to_json()),
    ]))
}

fn append_fcu_metadata_md(md: &mut String, fcu_sym: &FcuSymbolSemantics) {
    let mut tags = Vec::new();
    if !fcu_sym.phase.is_empty() && fcu_sym.phase != "runtime" {
        tags.push(format!("phase: `{}`", fcu_sym.phase));
    }
    if let Some(ref err_row) = fcu_sym.error_row {
        tags.push(format!("errors: `{err_row}`"));
    }
    if let Some(ref eff_row) = fcu_sym.effect_row {
        tags.push(format!("effects: `{eff_row}`"));
    }
    if let Some(ref purity) = fcu_sym.purity_tier {
        tags.push(format!("purity: `{purity}`"));
    }
    if let Some(ref safety) = fcu_sym.safety_level {
        tags.push(format!("safety: `{safety}`"));
    }
    if !tags.is_empty() {
        md.push_str("\n\n");
        md.push_str(&tags.join(" · "));
    }
}

fn build_fcu_only_hover_json(sym: &FcuSymbolSemantics, range: Option<LspRange>) -> JsonValue {
    let sig = if !sym.signature.is_empty() {
        sym.signature.as_str()
    } else {
        sym.qualified_name.as_str()
    };
    let mut md = format!("```flurry\n{sig}\n```");
    append_fcu_metadata_md(&mut md, sym);
    let mut fields = vec![(
        "contents",
        JsonValue::object([
            ("kind", JsonValue::from("markdown")),
            ("value", JsonValue::from(md)),
        ]),
    )];
    if let Some(r) = range {
        fields.push(("range", r.to_json()));
    }
    JsonValue::object(fields)
}

fn build_hover_json(
    sym: &SymbolInfo,
    fcu_sym: Option<&FcuSymbolSemantics>,
    range: Option<LspRange>,
) -> JsonValue {
    let code_sig = fcu_sym
        .filter(|f| !f.signature.is_empty())
        .map(|f| f.signature.as_str())
        .unwrap_or(sym.detail.as_str());
    let mut md = format!("```flurry\n{code_sig}\n```");
    if let Some(ref container) = sym.container_name
        && !container.is_empty()
    {
        md.push_str(&format!("\n*in `{container}`*"));
    }
    if let Some(fcu) = fcu_sym {
        append_fcu_metadata_md(&mut md, fcu);
    }
    if let Some(ref doc) = sym.doc
        && !doc.is_empty()
    {
        md.push_str("\n\n---\n\n");
        md.push_str(doc);
    }
    let mut fields = vec![(
        "contents",
        JsonValue::object([
            ("kind", JsonValue::from("markdown")),
            ("value", JsonValue::from(md)),
        ]),
    )];
    if let Some(r) = range {
        fields.push(("range", r.to_json()));
    }
    JsonValue::object(fields)
}

fn symbol_to_completion_item(sym: &SymbolInfo, priority_group: &str) -> JsonValue {
    let mut fields = vec![
        ("label", JsonValue::from(sym.name.as_str())),
        ("kind", JsonValue::from(sym.completion_kind)),
        ("detail", JsonValue::from(sym.detail.as_str())),
        (
            "sortText",
            JsonValue::from(format!("{priority_group}_{}", sym.name)),
        ),
    ];
    if let Some(ref doc) = sym.doc {
        fields.push((
            "documentation",
            JsonValue::object([
                ("kind", JsonValue::from("markdown")),
                ("value", JsonValue::from(doc.as_str())),
            ]),
        ));
    }
    JsonValue::object(fields)
}

fn build_document_symbol_json(
    key: SymbolKey,
    index: &SymbolIndex,
    text: &str,
    line_idx: &LineIndex,
) -> Option<JsonValue> {
    let sym = index.symbol(key)?;
    let full_range = line_idx.span_to_range(text, sym.full_span.0, sym.full_span.1);
    let sel_lo = sym
        .selection_span
        .0
        .max(sym.full_span.0)
        .min(sym.full_span.1);
    let sel_hi = sym.selection_span.1.max(sel_lo).min(sym.full_span.1);
    let sel_range = line_idx.span_to_range(text, sel_lo, sel_hi);

    let children: Vec<JsonValue> = sym
        .children
        .iter()
        .filter_map(|&c| {
            let csym = index.symbol(c)?;
            if csym.file != sym.file {
                return None;
            }
            build_document_symbol_json(c, index, text, line_idx)
        })
        .collect();

    let mut fields = vec![
        ("name", JsonValue::from(sym.name.as_str())),
        ("detail", JsonValue::from(sym.detail.as_str())),
        ("kind", JsonValue::from(sym.kind)),
        ("range", full_range.to_json()),
        ("selectionRange", sel_range.to_json()),
    ];
    if !children.is_empty() {
        fields.push(("children", JsonValue::Array(children)));
    }
    Some(JsonValue::object(fields))
}

fn word_at(src: &str, offset: usize) -> Option<(String, (usize, usize))> {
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
    (end > start).then(|| (src[start..end].to_owned(), (start, end)))
}

fn dot_access_at(src: &str, offset: usize) -> Option<(String, String)> {
    let (member, (m_lo, _)) = word_at(src, offset)?;
    let before = src[..m_lo].trim_end();
    let recv_part = before.strip_suffix('.')?;
    let recv = extract_trailing_chain(recv_part);
    (!recv.is_empty()).then_some((recv, member))
}

fn dot_completion_context(line_prefix: &str) -> Option<(String, String)> {
    let ident_len = line_prefix
        .bytes()
        .rev()
        .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_')
        .count();
    let partial = &line_prefix[line_prefix.len() - ident_len..];
    let before_partial = &line_prefix[..line_prefix.len() - ident_len];
    let before_dot = before_partial.strip_suffix('.')?;
    // Ignore `..` range operator!
    if before_dot.ends_with('.') {
        return None;
    }
    let chain = extract_trailing_chain(before_dot);
    Some((chain, partial.to_owned()))
}

fn extract_trailing_chain(s: &str) -> String {
    let trimmed = s.trim_end();
    let len = trimmed
        .bytes()
        .rev()
        .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_' || *b == b'.' || *b == b'*')
        .count();
    trimmed[trimmed.len() - len..].trim_matches('.').to_owned()
}

fn quote_view_context(line_prefix: &str) -> Option<&str> {
    let ident_len = line_prefix
        .bytes()
        .rev()
        .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_')
        .count();
    let partial = &line_prefix[line_prefix.len() - ident_len..];
    let before = &line_prefix[..line_prefix.len() - ident_len];
    let before_quote = before.strip_suffix('\'')?;
    let prev = before_quote.bytes().last()?;
    if prev.is_ascii_alphanumeric() || matches!(prev, b'_' | b')' | b']' | b'}') {
        Some(partial)
    } else {
        None
    }
}

fn identifier_prefix(line_prefix: &str) -> &str {
    let len = line_prefix
        .bytes()
        .rev()
        .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_')
        .count();
    &line_prefix[line_prefix.len() - len..]
}

fn enclosing_call_context(src: &str, offset: usize) -> Option<((usize, usize), usize)> {
    let prefix = &src[..offset.min(src.len())];
    let (tokens, _, _) = lex(prefix, BytePos(0));
    let mut paren_stack: Vec<(usize, usize)> = Vec::new(); // (lparen_token_idx, comma_count)
    for (idx, tok) in tokens.iter().enumerate() {
        match tok.kind {
            TokenKind::LParen => paren_stack.push((idx, 0)),
            TokenKind::RParen => {
                paren_stack.pop();
            }
            TokenKind::Comma => {
                if let Some(top) = paren_stack.last_mut() {
                    top.1 += 1;
                }
            }
            _ => {}
        }
    }
    let (lparen_idx, active_param) = *paren_stack.last()?;
    // Walk backwards across optional `<...>` clause args and `a.b.callee` before `(`.
    let mut end_tok = lparen_idx.checked_sub(1)?;
    while end_tok > 0 && tokens[end_tok].kind == TokenKind::Comment {
        end_tok -= 1;
    }
    if tokens[end_tok].kind == TokenKind::Gt {
        let mut depth = 1i32;
        while end_tok > 0 && depth > 0 {
            end_tok -= 1;
            match tokens[end_tok].kind {
                TokenKind::Gt => depth += 1,
                TokenKind::Lt => depth -= 1,
                _ => {}
            }
        }
        end_tok = end_tok.checked_sub(1)?;
    }
    let hi = tokens[end_tok].to;
    let mut start_tok = end_tok;
    while start_tok > 1 {
        let prev = tokens[start_tok - 1].kind;
        if prev == TokenKind::Dot
            && matches!(
                tokens.get(start_tok - 2).map(|t| t.kind),
                Some(TokenKind::Id | TokenKind::SelfLower)
            )
        {
            start_tok -= 2;
        } else {
            break;
        }
    }
    let lo = tokens[start_tok].from;
    (hi > lo).then_some(((lo, hi), active_param))
}

fn complete_fmt_directives(partial: &str) -> Vec<JsonValue> {
    [
        (
            ".skip",
            "Skip formatting the next syntactic item/statement/expression",
        ),
        (
            ".off",
            "Disable formatting until `--% .on` or end of enclosing block",
        ),
        (".on", "Re-enable formatting after `--% .off`"),
        (
            ".max_width = 100",
            "Override maximum line width for current scope",
        ),
        (
            ".tab_spaces = 4",
            "Override indentation spaces per level for current scope",
        ),
        (
            ".fn_call_width = 60",
            "Override single-line function call width limit",
        ),
        (
            ".struct_lit_width = 35",
            "Override single-line struct initializer width limit",
        ),
        (
            ".chain_width = 60",
            "Override single-line method/postfix chain width limit",
        ),
    ]
    .into_iter()
    .filter(|(label, _)| label.starts_with(partial))
    .map(|(label, detail)| {
        JsonValue::object([
            ("label", JsonValue::from(label)),
            ("kind", JsonValue::from(lsp_completion_kind::PROPERTY)),
            ("detail", JsonValue::from(detail)),
        ])
    })
    .collect()
}

fn is_valid_flurry_ident(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == '_') {
        return false;
    }
    if !chars.all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return false;
    }
    !FLURRY_KEYWORDS.contains(&name)
}

pub const FLURRY_KEYWORDS: &[&str] = &[
    "and",
    "Any",
    "as",
    "asserts",
    "assoc",
    "assumes",
    "async",
    "atomic",
    "await",
    "axiom",
    "break",
    "case",
    "catch",
    "comptime",
    "const",
    "continue",
    "decreases",
    "defer",
    "define",
    "derive",
    "do",
    "dyn",
    "effect",
    "else",
    "ensures",
    "enum",
    "error",
    "exists",
    "extend",
    "false",
    "fn",
    "Fn",
    "for",
    "forall",
    "ghost",
    "handles",
    "if",
    "impl",
    "implicit",
    "in",
    "inline",
    "invariant",
    "is",
    "itself",
    "lambda",
    "lemma",
    "let",
    "lift",
    "match",
    "matches",
    "mod",
    "newtype",
    "NoReturn",
    "not",
    "null",
    "opaque",
    "opens",
    "or",
    "outcomes",
    "predicate",
    "private",
    "pub",
    "pure",
    "quote",
    "ref",
    "refines",
    "requires",
    "resume",
    "return",
    "self",
    "Self",
    "spec",
    "static",
    "struct",
    "template",
    "test",
    "trait",
    "true",
    "Type",
    "typealias",
    "undefined",
    "union",
    "unsafe",
    "use",
    "var",
    "verified",
    "void",
    "when",
    "where",
    "while",
];

fn extract_nominal_head(ty: &str) -> &str {
    let mut s = ty.trim();
    loop {
        if let Some(rest) = s.strip_prefix('*') {
            s = rest.trim_start();
        } else if let Some(rest) = s.strip_prefix('?') {
            s = rest.trim_start();
        } else if let Some(rest) = s.strip_prefix("lift ") {
            s = rest.trim_start();
        } else {
            break;
        }
    }
    let before_generic = s.split('<').next().unwrap_or(s).trim();
    before_generic
        .rsplit('.')
        .next()
        .unwrap_or(before_generic)
        .trim()
}

fn extract_type_head_from_detail(detail: &str) -> Option<String> {
    if let Some((_, ret)) = detail.rsplit_once("->") {
        let r = ret.trim();
        if !r.is_empty() {
            return Some(r.to_owned());
        }
    }
    if let Some((_, ty)) = detail.split_once(':') {
        let t = ty.trim();
        if !t.is_empty() {
            return Some(t.to_owned());
        }
    }
    None
}

fn is_impl_symbol_for_trait(sym: &SymbolInfo, trait_name: &str) -> bool {
    let text = if !sym.detail.is_empty() {
        sym.detail.as_str()
    } else {
        sym.name.as_str()
    };
    let Some(after_impl) = text
        .strip_prefix("pure comptime impl ")
        .or_else(|| text.strip_prefix("comptime impl "))
        .or_else(|| text.strip_prefix("impl "))
    else {
        return false;
    };
    let Some((lhs, _)) = after_impl.split_once(" for ") else {
        return false;
    };
    extract_nominal_head(lhs) == trait_name
}

fn is_impl_symbol_for_type(sym: &SymbolInfo, type_name: &str) -> bool {
    let text = if !sym.detail.is_empty() {
        sym.detail.as_str()
    } else {
        sym.name.as_str()
    };
    let Some(after_impl) = text
        .strip_prefix("pure comptime impl ")
        .or_else(|| text.strip_prefix("comptime impl "))
        .or_else(|| text.strip_prefix("impl "))
    else {
        return false;
    };
    let subject = match after_impl.split_once(" for ") {
        Some((_, rhs)) => rhs,
        None => after_impl,
    };
    let before_where = subject.split(" where ").next().unwrap_or(subject).trim();
    extract_nominal_head(before_where) == type_name
}

fn ranges_overlap(a: LspRange, b: LspRange) -> bool {
    let before = a.end.line < b.start.line
        || (a.end.line == b.start.line && a.end.character < b.start.character);
    let after = b.end.line < a.start.line
        || (b.end.line == a.start.line && b.end.character < a.start.character);
    !before && !after
}

fn extract_unresolved_ident(message: &str) -> Option<String> {
    let lower = message.to_ascii_lowercase();
    let is_unresolved = lower.contains("unresolved")
        || lower.contains("undefined")
        || lower.contains("cannot find")
        || lower.contains("not found")
        || lower.contains("unknown type")
        || lower.contains("unknown identifier")
        || lower.contains("unknown name");
    if !is_unresolved {
        return None;
    }
    // Extract the first backtick-quoted or single-quoted identifier.
    for quote in ['`', '\''] {
        if let Some(start) = message.find(quote) {
            let rest = &message[start + 1..];
            if let Some(end) = rest.find(quote) {
                let candidate = rest[..end].trim();
                let tail = candidate.rsplit('.').next().unwrap_or(candidate);
                if is_valid_flurry_ident(tail) {
                    return Some(tail.to_owned());
                }
            }
        }
    }
    None
}

fn find_use_insert_position(text: &str) -> LspPosition {
    let mut insert_line: u32 = 0;
    for (idx, line) in text.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.starts_with("use ") || trimmed.starts_with("pub use ") {
            insert_line = (idx + 1) as u32;
        } else if !trimmed.is_empty() && !trimmed.starts_with("--") && insert_line == 0 {
            break;
        }
    }
    LspPosition::new(insert_line, 0)
}

fn build_import_path_for_symbol(sym: &SymbolInfo) -> Option<String> {
    if sym.name.is_empty()
        || sym.name.starts_with("impl ")
        || sym.name.starts_with("derive ")
        || sym.name.starts_with("test")
    {
        return None;
    }
    if let Some(ref container) = sym.container_name
        && !container.is_empty()
    {
        return Some(format!("{container}.{}", sym.name));
    }
    None
}

/// Pure-text nested selection range computation for `textDocument/selectionRange`
/// (safe to run directly on the LSP reader fast-path thread without blocking on HIR).
pub fn selection_ranges_for_text(text: &str, positions: &[LspPosition]) -> Vec<JsonValue> {
    let line_idx = LineIndex::new(text);
    // Precompute balanced delimiter pairs `(open_offset, close_offset_exclusive)`.
    let bytes = text.as_bytes();
    let mut stack: Vec<(u8, usize)> = Vec::new();
    let mut pairs: Vec<(usize, usize)> = Vec::new();
    let mut i = 0usize;
    let mut in_str = false;
    let mut in_line_comment = false;
    while i < bytes.len() {
        let b = bytes[i];
        if in_line_comment {
            if b == b'\n' {
                in_line_comment = false;
            }
            i += 1;
            continue;
        }
        if in_str {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == b'"' {
                in_str = false;
            }
            i += 1;
            continue;
        }
        if b == b'-' && i + 1 < bytes.len() && bytes[i + 1] == b'-' {
            in_line_comment = true;
            i += 2;
            continue;
        }
        if b == b'"' {
            in_str = true;
            i += 1;
            continue;
        }
        match b {
            b'(' | b'[' | b'{' => stack.push((b, i)),
            b')' | b']' | b'}' => {
                let want = match b {
                    b')' => b'(',
                    b']' => b'[',
                    _ => b'{',
                };
                if let Some((open, open_pos)) = stack.pop()
                    && open == want
                {
                    pairs.push((open_pos, i + 1));
                }
            }
            _ => {}
        }
        i += 1;
    }

    let doc_span = (0usize, text.len());
    positions
        .iter()
        .map(|&pos| {
            let offset = line_idx.position_to_offset(text, pos);
            let mut spans: Vec<(usize, usize)> = Vec::new();

            if let Some((_, (wlo, whi))) = word_at(text, offset) {
                spans.push((wlo, whi));
            }

            // Enclosing trimmed line content and full line.
            let line_start = text[..offset].rfind('\n').map(|p| p + 1).unwrap_or(0);
            let line_end = text[offset..]
                .find('\n')
                .map(|p| offset + p)
                .unwrap_or(text.len());
            let trimmed_start = line_start
                + text[line_start..line_end]
                    .bytes()
                    .take_while(|b| b.is_ascii_whitespace())
                    .count();
            let trimmed_end = line_end
                - text[trimmed_start..line_end]
                    .bytes()
                    .rev()
                    .take_while(|b| b.is_ascii_whitespace())
                    .count();
            if trimmed_start < trimmed_end {
                spans.push((trimmed_start, trimmed_end));
            }
            if line_start < line_end {
                spans.push((line_start, line_end));
            }

            // Enclosing balanced delimiter pairs from innermost to outermost.
            let mut enclosing: Vec<(usize, usize)> = pairs
                .iter()
                .copied()
                .filter(|&(lo, hi)| lo <= offset && offset <= hi)
                .collect();
            enclosing.sort_by_key(|&(lo, hi)| hi.saturating_sub(lo));
            for (lo, hi) in enclosing {
                if lo + 1 < hi - 1 {
                    spans.push((lo + 1, hi - 1));
                }
                spans.push((lo, hi));
            }
            spans.push(doc_span);

            // Keep strictly nested, deduplicated ranges from innermost to outermost.
            let mut chain: Vec<(usize, usize)> = Vec::new();
            for sp in spans {
                if let Some(&prev) = chain.last() {
                    if sp == prev {
                        continue;
                    }
                    if sp.0 > prev.0 || sp.1 < prev.1 {
                        continue;
                    }
                }
                chain.push(sp);
            }
            if chain.is_empty() {
                chain.push((offset, offset));
            }

            // Fold outermost -> innermost into LSP SelectionRange linked list.
            let mut acc: Option<JsonValue> = None;
            for (lo, hi) in chain.into_iter().rev() {
                let r = line_idx.span_to_range(text, lo, hi).to_json();
                let mut fields = vec![("range", r)];
                if let Some(parent) = acc {
                    fields.push(("parent", parent));
                }
                acc = Some(JsonValue::object(fields));
            }
            acc.unwrap_or_else(|| JsonValue::object([("range", LspRange::new(pos, pos).to_json())]))
        })
        .collect()
}
