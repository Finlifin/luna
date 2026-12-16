//! In-memory virtual file overlays for zero-pollution speculative checks,
//! semantic queries, outlining, macro expansion, and ad-hoc evaluation.
//!
//! Supports two complementary strategies:
//! 1. In-memory seeding into [`anar::WorkspaceAnalyzer`] via `apply_open_document`
//!    with automatic state restoration ([`OverlayAnalyzerGuard`]) so warm MCP
//!    sessions stay clean across speculative overlay calls.
//! 2. Isolated temporary workspace materialization ([`materialize_overlay_workspace`])
//!    for pure-FCU compilation (`fcu_driver`), using hardlinks with copy fallback
//!    (never symlinks, since `packages::discover_sources_excluding` rejects symlink
//!    entries) and writing overlaid paths as fresh regular files so the user's
//!    real workspace is never mutated.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use anar::WorkspaceAnalyzer;
use anar::analysis::normalize_path;
use anar::json::JsonValue;
use anar::position::path_to_uri;

static OVERLAY_TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

const SKIPPED_COPY_DIRS: &[&str] = &[
    ".git",
    "target",
    ".cache",
    ".vscode",
    ".idea",
    "node_modules",
    "tmp",
];

/// Map of virtual file overlays: normalized target path -> replacement UTF-8 source text.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FileOverlays {
    pub entries: BTreeMap<PathBuf, String>,
}

impl FileOverlays {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Insert an overlay for `target`, normalizing the path against the current working directory.
    pub fn insert(&mut self, target: impl AsRef<Path>, content: String) {
        let norm = normalize_path(target.as_ref());
        self.entries.insert(norm, content);
    }

    /// Look up overlaid contents for `path` (checking normalized and raw paths).
    pub fn get(&self, path: &Path) -> Option<&str> {
        if let Some(s) = self.entries.get(path) {
            return Some(s.as_str());
        }
        let norm = normalize_path(path);
        self.entries.get(&norm).map(String::as_str)
    }

    /// Read `path` from overlays if present, otherwise from disk.
    pub fn read_to_string(&self, path: &Path) -> Result<String, String> {
        if let Some(overlaid) = self.get(path) {
            return Ok(overlaid.to_owned());
        }
        fs::read_to_string(path).map_err(|e| format!("cannot read '{}': {e}", path.display()))
    }

    /// Parse a CLI `--overlay <target>=<source_file>` argument.
    ///
    /// Reads `<source_file>` into memory; if `<source_file>` is `"-"`, reads UTF-8 text
    /// from standard input.
    pub fn parse_overlay_arg(&mut self, spec: &str) -> Result<(), String> {
        let Some((raw_target, raw_source)) = spec.split_once('=') else {
            return Err(format!(
                "invalid --overlay `{spec}`: expected `<target_path>=<source_file|->`"
            ));
        };
        let target = raw_target.trim();
        let source = raw_source.trim();
        if target.is_empty() || source.is_empty() {
            return Err(format!(
                "invalid --overlay `{spec}`: both target path and source must be non-empty"
            ));
        }
        let content = read_file_or_stdin(source)?;
        self.insert(Path::new(target), content);
        Ok(())
    }

    /// Parse a CLI `--overlay-json <path|->` argument.
    ///
    /// Supports both JSON object form:
    /// `{ "path/to/file.fl": "contents..." }`
    /// and JSON array form:
    /// `[{ "path": "path/to/file.fl", "content": "contents..." }]`
    pub fn parse_overlay_json_arg(&mut self, path_or_dash: &str) -> Result<(), String> {
        let raw = read_file_or_stdin(path_or_dash.trim())?;
        let parsed =
            JsonValue::parse(&raw).map_err(|e| format!("invalid --overlay-json payload: {e}"))?;
        let more = Self::from_json_value(&parsed, None)?;
        for (k, v) in more.entries {
            self.entries.insert(k, v);
        }
        Ok(())
    }

    /// Construct [`FileOverlays`] from a parsed [`JsonValue`] (used by both CLI and `luna mcp`).
    ///
    /// Accepts:
    /// - `null` -> empty overlays
    /// - `{ "path": "content", ... }`
    /// - `[{ "path": "...", "content": "..." }, ...]`
    pub fn from_json_value(value: &JsonValue, base_dir: Option<&Path>) -> Result<Self, String> {
        let mut out = Self::new();
        match value {
            JsonValue::Null => Ok(out),
            JsonValue::Object(entries) => {
                for (path_str, content_val) in entries {
                    let Some(content) = content_val.as_str() else {
                        return Err(format!(
                            "overlay entry for `{path_str}` must have a string value"
                        ));
                    };
                    let resolved = resolve_overlay_target(path_str, base_dir);
                    out.insert(resolved, content.to_owned());
                }
                Ok(out)
            }
            JsonValue::Array(items) => {
                for (idx, item) in items.iter().enumerate() {
                    let Some(path_str) = item.get_str("path") else {
                        return Err(format!(
                            "overlay array element #{idx} missing string field `path`"
                        ));
                    };
                    let Some(content) = item.get_str("content") else {
                        return Err(format!(
                            "overlay array element #{idx} missing string field `content`"
                        ));
                    };
                    let resolved = resolve_overlay_target(path_str, base_dir);
                    out.insert(resolved, content.to_owned());
                }
                Ok(out)
            }
            _ => Err(
                "overlays JSON must be an object {\"path\": \"content\"} or array [{\"path\": ..., \"content\": ...}]"
                    .to_string(),
            ),
        }
    }

    /// Seed all virtual overlays into an existing [`WorkspaceAnalyzer`] in memory without
    /// touching disk. Call [`OverlayAnalyzerGuard::restore`] when done so persistent
    /// sessions (such as `luna mcp`) are not polluted by speculative edits.
    pub fn apply_to_analyzer(&self, analyzer: &mut WorkspaceAnalyzer) -> OverlayAnalyzerGuard {
        let mut previous = Vec::with_capacity(self.entries.len());
        for (path, content) in &self.entries {
            let norm = normalize_path(path);
            let prev = analyzer
                .open_docs
                .get(&norm)
                .map(|d| (d.version, d.text.clone()));
            let next_ver = prev.as_ref().map(|(v, _)| v + 1).unwrap_or(1);
            previous.push((norm.clone(), prev));
            let uri = path_to_uri(&norm);
            let _ = analyzer.apply_open_document(&uri, next_ver, content.clone());
            analyzer.invalidate_file_package(&norm);
        }
        OverlayAnalyzerGuard { previous }
    }
}

/// Restores [`WorkspaceAnalyzer::open_docs`] and invalidates modified package snapshots
/// after a speculative overlay query completes.
#[derive(Debug)]
pub struct OverlayAnalyzerGuard {
    previous: Vec<(PathBuf, Option<(i64, String)>)>,
}

impl OverlayAnalyzerGuard {
    pub fn restore(self, analyzer: &mut WorkspaceAnalyzer) {
        for (path, prev) in self.previous {
            let uri = path_to_uri(&path);
            match prev {
                Some((ver, text)) => {
                    let _ = analyzer.apply_open_document(&uri, ver, text);
                }
                None => {
                    let _ = analyzer.apply_close_document(&uri);
                }
            }
            analyzer.invalidate_file_package(&path);
        }
    }
}

/// Isolated temporary workspace snapshot with virtual overlays applied as regular files.
///
/// Automatically removes its temporary directory on [`Drop`].
#[derive(Debug)]
pub struct MaterializedOverlay {
    /// Entry path to pass into `fcu_driver` (points inside the isolated temp dir when
    /// overlays are active, or directly to the original entry when overlays are empty).
    pub effective_entry: PathBuf,
    /// Base for mapping the mirrored package directories back to original paths.
    pub source_root: Option<PathBuf>,
    /// Temporary root directory holding the materialized overlay copy (cleaned on Drop).
    temp_dir: Option<PathBuf>,
}

impl MaterializedOverlay {
    /// Returns the temporary workspace root if an isolated copy was materialized.
    pub fn temp_root(&self) -> Option<&Path> {
        self.temp_dir.as_deref()
    }

    /// Restore original paths before publishing or caching check results.
    pub fn remap_check_report(&self, report: &mut crate::fcu_driver::FcuCheckReport) {
        if self.temp_dir.is_none() {
            return;
        }
        report.entry_path = self.map_back_path(&report.entry_path);
        for diagnostic in &mut report.diagnostics {
            *diagnostic = self.remap_message(diagnostic);
        }
    }

    pub fn remap_message(&self, message: &str) -> String {
        let Some(tmp) = self.temp_root() else {
            return message.to_owned();
        };
        let original = self.map_back_path(tmp);
        message.replace(
            tmp.to_string_lossy().as_ref(),
            original.to_string_lossy().as_ref(),
        )
    }

    /// Translate a path inside the materialized temporary workspace back to the original
    /// user workspace path (for clean diagnostic/location reporting).
    pub fn map_back_path(&self, path: &Path) -> PathBuf {
        if let (Some(tmp), Some(orig)) = (&self.temp_dir, &self.source_root) {
            let base = if orig.is_file() || orig.extension().is_some_and(|e| e == "fl") {
                orig.parent().unwrap_or(Path::new("."))
            } else {
                orig.as_path()
            };
            if let Ok(rel) = path.strip_prefix(tmp) {
                if rel.as_os_str().is_empty() {
                    return base.to_owned();
                }
                return pkg_manifest::manifest::normalize_lexical_path(&base.join(rel));
            }
            let norm = normalize_path(path);
            let norm_tmp = normalize_path(tmp);
            if let Ok(rel) = norm.strip_prefix(&norm_tmp) {
                return base.join(rel);
            }
        }
        path.to_path_buf()
    }
}

impl Drop for MaterializedOverlay {
    fn drop(&mut self) {
        if let Some(ref dir) = self.temp_dir {
            let _ = fs::remove_dir_all(dir);
        }
    }
}

/// Create an isolated temporary copy of the package/workspace containing `entry` with all
/// [`FileOverlays`] applied, without mutating any file in the user's real workspace.
///
/// When `overlays.is_empty()`, returns immediately with zero filesystem overhead.
/// Untouched files are hardlinked (with fallback to `fs::copy`) — never symlinked — so
/// `packages::discover_sources_excluding` accepts every file cleanly.
pub fn materialize_overlay_workspace(
    entry: &Path,
    overlays: &FileOverlays,
) -> Result<MaterializedOverlay, String> {
    if overlays.is_empty() {
        return Ok(MaterializedOverlay {
            effective_entry: entry.to_path_buf(),
            source_root: None,
            temp_dir: None,
        });
    }

    let norm_entry = normalize_path(entry);
    let root = find_overlay_mirror_root(&norm_entry, overlays);
    let (source_root, dirs) = overlay_layout(root, overlays);

    let seq = OVERLAY_TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let temp_root = std::env::temp_dir().join(format!("luna-overlay-{}-{seq}", std::process::id()));
    fs::create_dir_all(&temp_root).map_err(|e| {
        format!(
            "cannot create temporary overlay workspace '{}': {e}",
            temp_root.display()
        )
    })?;

    let result = (|| -> Result<PathBuf, String> {
        if source_root.is_file() {
            // Standalone `.fl` file: place just this file (and any overlays in the same dir)
            // inside `temp_root`.
            let fname = source_root
                .file_name()
                .ok_or_else(|| format!("invalid file entry '{}'", source_root.display()))?;
            let dst = temp_root.join(fname);
            if let Some(overlaid) = overlays.get(&source_root) {
                fs::write(&dst, overlaid)
                    .map_err(|e| format!("cannot write overlaid file '{}': {e}", dst.display()))?;
            } else {
                hardlink_or_copy(&source_root, &dst)?;
            }
            // Also materialize any additional overlays relative to the file's parent directory.
            if let Some(parent) = source_root.parent() {
                for (ov_path, content) in &overlays.entries {
                    if let Ok(rel) = ov_path.strip_prefix(parent) {
                        let target = temp_root.join(rel);
                        if let Some(p) = target.parent() {
                            fs::create_dir_all(p).map_err(|e| {
                                format!("cannot create overlay subdir '{}': {e}", p.display())
                            })?;
                        }
                        fs::write(&target, content).map_err(|e| {
                            format!("cannot write overlaid file '{}': {e}", target.display())
                        })?;
                    }
                }
            }
            Ok(dst)
        } else {
            for dir in &dirs {
                let dst = temp_root.join(dir.strip_prefix(&source_root).unwrap());
                fs::create_dir_all(&dst)
                    .map_err(|e| format!("cannot create overlay dir '{}': {e}", dst.display()))?;
                mirror_directory_with_overlays(dir, &dst, overlays)?;
            }
            // Only materialize new files in mirrored packages, never unrelated open buffers.
            for (ov_path, content) in &overlays.entries {
                if dirs.iter().any(|dir| ov_path.starts_with(dir))
                    && let Ok(rel) = ov_path.strip_prefix(&source_root)
                {
                    let target = temp_root.join(rel);
                    if target.is_file() {
                        // Already written while mirroring. Never write through a hardlink.
                        continue;
                    }
                    if let Some(p) = target.parent() {
                        fs::create_dir_all(p).map_err(|e| {
                            format!("cannot create overlay subdir '{}': {e}", p.display())
                        })?;
                    }
                    fs::write(&target, content).map_err(|e| {
                        format!("cannot write overlaid file '{}': {e}", target.display())
                    })?;
                }
            }
            let rel_entry = norm_entry
                .strip_prefix(&source_root)
                .unwrap_or(Path::new(""));
            if rel_entry.as_os_str().is_empty() {
                Ok(temp_root.clone())
            } else {
                Ok(temp_root.join(rel_entry))
            }
        }
    })();

    match result {
        Ok(effective_entry) => Ok(MaterializedOverlay {
            effective_entry,
            source_root: Some(source_root),
            temp_dir: Some(temp_root),
        }),
        Err(err) => {
            let _ = fs::remove_dir_all(&temp_root);
            Err(err)
        }
    }
}

fn find_overlay_mirror_root(norm_entry: &Path, overlays: &FileOverlays) -> PathBuf {
    // Walk up from `norm_entry` to find enclosing `umbrella.fl` or `package.fl` or `lib.fl`/`main.fl`.
    let start_dir = if norm_entry.is_dir() {
        norm_entry.to_path_buf()
    } else {
        norm_entry.parent().unwrap_or(Path::new(".")).to_path_buf()
    };

    let mut pkg_root: Option<PathBuf> = None;
    // Pass 1: prefer enclosing `umbrella.fl` or `package.fl` (so `pkg/src/lib.fl`
    // resolves to `pkg/`, not `pkg/src/`!).
    let mut cur = Some(start_dir.as_path());
    while let Some(dir) = cur {
        if dir.join("umbrella.fl").is_file() {
            pkg_root = Some(dir.to_path_buf());
            break;
        }
        if dir.join("package.fl").is_file()
            || overlays.entries.contains_key(&dir.join("package.fl"))
        {
            pkg_root = Some(dir.to_path_buf());
            if let Some(parent) = dir.parent() {
                if parent.join("umbrella.fl").is_file() {
                    pkg_root = Some(parent.to_path_buf());
                }
            }
            break;
        }
        cur = dir.parent();
    }

    // Pass 2: fallback for manifest-less packages anchored by `lib.fl` / `main.fl`.
    if pkg_root.is_none() {
        let mut cur = Some(start_dir.as_path());
        while let Some(dir) = cur {
            if dir.join("lib.fl").is_file() || dir.join("main.fl").is_file() {
                pkg_root = Some(dir.to_path_buf());
                break;
            }
            cur = dir.parent();
        }
    }

    let Some(root) = pkg_root else {
        // Standalone `.fl` file without enclosing package root.
        if norm_entry.is_file() || norm_entry.extension().is_some_and(|e| e == "fl") {
            return norm_entry.to_path_buf();
        }
        return start_dir;
    };

    // If all overlays already live under `root`, use `root`; otherwise widen only if they share
    // a close enclosing directory (e.g. sibling local dependency packages).
    let mut best = root;
    for ov_path in overlays.entries.keys() {
        if !ov_path.starts_with(&best) {
            if let Some(common) = common_ancestor(&best, ov_path) {
                // Only widen when `common` contains a manifest/umbrella (avoid mirroring `/`).
                if common.join("umbrella.fl").is_file() || common.join("package.fl").is_file() {
                    best = common;
                }
            }
        }
    }
    best
}

fn common_ancestor(a: &Path, b: &Path) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    let mut matched = false;
    for (ca, cb) in a.components().zip(b.components()) {
        if ca == cb {
            out.push(ca.as_os_str());
            matched = true;
        } else {
            break;
        }
    }
    matched.then_some(out)
}

/// Preserve relative dependency paths without copying the common ancestor
/// (which can be a whole checkout). Read manifests through the overlay so a
/// pending package edit can add or redirect a dependency in the same request.
fn overlay_layout(root: PathBuf, overlays: &FileOverlays) -> (PathBuf, Vec<PathBuf>) {
    use pkg_manifest::manifest::{load_umbrella_from_manifest, parse_manifest_str};

    if root.is_file() {
        return (root, Vec::new());
    }
    let mut pending = vec![root.clone()];
    let mut visited = BTreeSet::new();
    while let Some(dir) = pending.pop() {
        if !visited.insert(dir.clone()) {
            continue;
        }
        for name in ["package.fl", "umbrella.fl"] {
            let path = dir.join(name);
            let Ok(text) = overlays.read_to_string(&path) else {
                continue;
            };
            // The compiler reports invalid manifests with the usual diagnostics.
            let Ok(manifest) = parse_manifest_str(&path, &text) else {
                continue;
            };
            if manifest.umbrella_section().is_some()
                && let Ok(umbrella) = load_umbrella_from_manifest(&path)
            {
                pending.extend(umbrella.members.into_iter().map(|m| m.root_dir));
            }
            let mut deps = Vec::new();
            if let Some(pkg) = manifest.as_package() {
                deps.extend(pkg.dependencies.values());
                if dir == root {
                    deps.extend(pkg.dev_dependencies.values());
                }
            }
            if let Some(umbrella) = manifest.umbrella_section() {
                deps.extend(umbrella.dependencies.values());
            }
            for dep in deps {
                if dep.is_sysroot_std || dep.workspace {
                    continue;
                }
                let candidate = match &dep.path {
                    Some(path) if path.is_absolute() => continue,
                    Some(path) => dir.join(path),
                    None => dir.join("..").join(dep.package_name()),
                };
                let candidate = normalize_path(&candidate);
                if candidate.is_dir()
                    && ["package.fl", "src/lib.fl"].iter().any(|name| {
                        let file = candidate.join(name);
                        file.is_file() || overlays.entries.contains_key(&file)
                    })
                {
                    pending.push(candidate);
                }
            }
        }
    }

    let mut base = root;
    let mut dirs: Vec<PathBuf> = Vec::new();
    // Path ordering visits parents before descendants; mirror each tree once.
    for dir in visited {
        if dirs.iter().any(|parent| dir.starts_with(parent)) {
            continue;
        }
        if let Some(common) = common_ancestor(&base, &dir) {
            base = common;
            dirs.push(dir);
        }
    }
    (base, dirs)
}

fn mirror_directory_with_overlays(
    src_dir: &Path,
    dst_dir: &Path,
    overlays: &FileOverlays,
) -> Result<(), String> {
    let rd =
        fs::read_dir(src_dir).map_err(|e| format!("cannot scan '{}': {e}", src_dir.display()))?;
    let mut entries: Vec<_> = rd.filter_map(Result::ok).collect();
    entries.sort_by_key(|e| e.file_name());

    for entry in entries {
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str.starts_with('.') || SKIPPED_COPY_DIRS.contains(&name_str.as_ref()) {
            continue;
        }
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        // Skip symlinks entirely so `discover_sources_excluding` never errors on symlinks.
        if ft.is_symlink() {
            continue;
        }
        let src_path = entry.path();
        let dst_path = dst_dir.join(&name);
        if ft.is_dir() {
            fs::create_dir_all(&dst_path)
                .map_err(|e| format!("cannot create overlay dir '{}': {e}", dst_path.display()))?;
            mirror_directory_with_overlays(&src_path, &dst_path, overlays)?;
        } else if ft.is_file() {
            let norm_src = normalize_path(&src_path);
            if let Some(overlaid) = overlays.entries.get(&norm_src) {
                fs::write(&dst_path, overlaid).map_err(|e| {
                    format!("cannot write overlaid file '{}': {e}", dst_path.display())
                })?;
            } else {
                hardlink_or_copy(&src_path, &dst_path)?;
            }
        }
    }
    Ok(())
}

fn hardlink_or_copy(src: &Path, dst: &Path) -> Result<(), String> {
    if fs::hard_link(src, dst).is_ok() {
        return Ok(());
    }
    fs::copy(src, dst).map_err(|e| {
        format!(
            "cannot copy '{}' to '{}': {e}",
            src.display(),
            dst.display()
        )
    })?;
    Ok(())
}

fn resolve_overlay_target(raw: &str, base_dir: Option<&Path>) -> PathBuf {
    let p = Path::new(raw);
    if p.is_absolute() {
        normalize_path(p)
    } else if let Some(base) = base_dir {
        normalize_path(&base.join(p))
    } else {
        normalize_path(p)
    }
}

fn read_file_or_stdin(source: &str) -> Result<String, String> {
    if source == "-" {
        let mut buf = String::new();
        std::io::stdin()
            .read_to_string(&mut buf)
            .map_err(|e| format!("failed reading overlay from stdin: {e}"))?;
        Ok(buf)
    } else {
        fs::read_to_string(source)
            .map_err(|e| format!("cannot read overlay source '{source}': {e}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_json_object_and_array_overlays() {
        let base = std::env::temp_dir().join("luna_overlay_parse_test");
        let obj = JsonValue::parse(r#"{"src/main.fl":"fn main() {}\n"}"#).unwrap();
        let ov1 = FileOverlays::from_json_value(&obj, Some(&base)).unwrap();
        assert_eq!(ov1.len(), 1);
        assert_eq!(ov1.get(&base.join("src/main.fl")), Some("fn main() {}\n"));

        let arr =
            JsonValue::parse(r#"[{"path":"src/lib.fl","content":"pub fn hi() -> i32 { 1 }\n"}]"#)
                .unwrap();
        let ov2 = FileOverlays::from_json_value(&arr, Some(&base)).unwrap();
        assert_eq!(ov2.len(), 1);
        assert_eq!(
            ov2.get(&base.join("src/lib.fl")),
            Some("pub fn hi() -> i32 { 1 }\n")
        );
    }

    #[test]
    fn materializes_isolated_overlay_without_mutating_source_or_creating_symlinks() {
        let unique =
            std::env::temp_dir().join(format!("luna-overlay-unit-src-{}", std::process::id()));
        let _ = fs::remove_dir_all(&unique);
        fs::create_dir_all(unique.join("src")).unwrap();
        fs::write(unique.join("package.fl"), "const PACKAGE = .{};\n").unwrap();
        fs::write(unique.join("src/lib.fl"), "pub fn orig() -> i32 { 1 }\n").unwrap();
        fs::write(unique.join("src/keep.fl"), "pub fn kept() -> i32 { 2 }\n").unwrap();

        let mut overlays = FileOverlays::new();
        overlays.insert(
            unique.join("src/lib.fl"),
            "pub fn orig() -> i32 { 99 }\n".to_string(),
        );
        overlays.insert(
            unique.join("src/brand_new.fl"),
            "pub fn added() -> i32 { 7 }\n".to_string(),
        );

        let tmp_dir_path;
        {
            let mat = materialize_overlay_workspace(&unique.join("src/lib.fl"), &overlays)
                .expect("materialize overlay");
            tmp_dir_path = mat.temp_root().unwrap().to_path_buf();

            // Overlaid file has new content; original on disk is untouched!
            assert_eq!(
                fs::read_to_string(&mat.effective_entry).unwrap(),
                "pub fn orig() -> i32 { 99 }\n"
            );
            assert_eq!(
                fs::read_to_string(unique.join("src/lib.fl")).unwrap(),
                "pub fn orig() -> i32 { 1 }\n"
            );
            // Untouched file is present as a real file (not a symlink).
            let kept_copy = tmp_dir_path.join("src/keep.fl");
            assert!(kept_copy.is_file());
            assert!(
                !fs::symlink_metadata(&kept_copy)
                    .unwrap()
                    .file_type()
                    .is_symlink()
            );
            assert_eq!(
                fs::read_to_string(&kept_copy).unwrap(),
                "pub fn kept() -> i32 { 2 }\n"
            );
            // Brand-new overlaid file was materialized.
            assert_eq!(
                fs::read_to_string(tmp_dir_path.join("src/brand_new.fl")).unwrap(),
                "pub fn added() -> i32 { 7 }\n"
            );
            // `map_back_path` translates back to real workspace path.
            assert_eq!(
                mat.map_back_path(&mat.effective_entry),
                normalize_path(&unique.join("src/lib.fl"))
            );
        }
        // Temp dir cleaned up automatically on Drop.
        assert!(!tmp_dir_path.exists());
        let _ = fs::remove_dir_all(&unique);
    }

    #[test]
    fn analyzer_overlay_guard_restores_previous_state() {
        let mut analyzer = WorkspaceAnalyzer::new(None);
        let p = normalize_path(&std::env::temp_dir().join("luna_guard_test.fl"));
        let uri = path_to_uri(&p);
        analyzer.apply_open_document(&uri, 1, "fn a() {}\n".to_string());

        let mut ov = FileOverlays::new();
        ov.insert(&p, "fn b() {}\n".to_string());
        let guard = ov.apply_to_analyzer(&mut analyzer);
        assert_eq!(analyzer.open_docs.get(&p).unwrap().text, "fn b() {}\n");

        guard.restore(&mut analyzer);
        assert_eq!(analyzer.open_docs.get(&p).unwrap().text, "fn a() {}\n");
    }
}
