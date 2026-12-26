//! Deterministic `luna.lock` (v1) generation, parsing, serialization, and
//! SHA-256 integrity verification.

use crate::pkg::manifest::{
    LoadedManifest, LoadedUmbrella, PackageManifest, ResolveOptions, TargetSelection,
    canonical_or_absolute, discover_umbrella, find_nearest_manifest, parse_manifest_file,
    relative_posix_path, resolve_graph_for_manifest,
};
use flurry_hash::Sha256;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

pub const LOCK_VERSION: u32 = 1;

/// One locked package record in `luna.lock`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockedPackage {
    pub name: String,
    pub namespace: String,
    pub version: String,
    pub path: String,
    pub entry: String,
    pub checksum: String,
    pub dependencies: Vec<String>,
    pub dev_dependencies: Vec<String>,
}

/// Complete deterministic `luna.lock` v1 document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lockfile {
    pub lock_version: u32,
    pub packages: Vec<LockedPackage>,
}

/// Specific discrepancy found when comparing an on-disk `luna.lock` against
/// the current workspace/package state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LockDrift {
    MissingPackage {
        name: String,
        version: String,
        path: String,
    },
    ExtraPackage {
        name: String,
        version: String,
        path: String,
    },
    VersionMismatch {
        name: String,
        path: String,
        locked: String,
        actual: String,
    },
    FieldMismatch {
        name: String,
        path: String,
        field: &'static str,
        locked: String,
        actual: String,
    },
    DependenciesChanged {
        name: String,
        path: String,
        field: &'static str,
        added: Vec<String>,
        removed: Vec<String>,
    },
    ChecksumMismatch {
        name: String,
        path: String,
        locked: String,
        actual: String,
    },
}

impl fmt::Display for LockDrift {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingPackage {
                name,
                version,
                path,
            } => write!(
                f,
                "missing package '{name}' v{version} ({path}) in luna.lock"
            ),
            Self::ExtraPackage {
                name,
                version,
                path,
            } => write!(
                f,
                "unexpected package '{name}' v{version} ({path}) present in luna.lock"
            ),
            Self::VersionMismatch {
                name,
                path,
                locked,
                actual,
            } => write!(
                f,
                "version drift for '{name}' ({path}): luna.lock has '{locked}', workspace has '{actual}'"
            ),
            Self::FieldMismatch {
                name,
                path,
                field,
                locked,
                actual,
            } => write!(
                f,
                "{field} drift for '{name}' ({path}): luna.lock has '{locked}', workspace has '{actual}'"
            ),
            Self::DependenciesChanged {
                name,
                path,
                field,
                added,
                removed,
            } => {
                write!(f, "{field} changed for '{name}' ({path}):")?;
                if !added.is_empty() {
                    write!(f, " added [{}]", added.join(", "))?;
                }
                if !removed.is_empty() {
                    write!(f, " removed [{}]", removed.join(", "))?;
                }
                Ok(())
            }
            Self::ChecksumMismatch {
                name,
                path,
                locked,
                actual,
            } => write!(
                f,
                "source checksum mismatch for '{name}' ({path}): luna.lock has '{locked}', actual is '{actual}'"
            ),
        }
    }
}

/// Compute the deterministic SHA-256 content hash of a package directory.
///
/// Covers `package.fl` bytes plus all `.fl` source files owned by this package
/// (sorted lexicographically by forward-slash relative path), skipping `target/`,
/// hidden directories, and nested child packages that contain their own
/// `package.fl` or `umbrella.fl`.
pub fn compute_package_checksum(pkg_root: &Path) -> Result<String, String> {
    let root = canonical_or_absolute(pkg_root);
    let mut hasher = Sha256::new();
    hasher.update(b"luna-pkg-content-v1\0");

    let manifest_path = root.join("package.fl");
    if manifest_path.is_file() {
        let bytes = fs::read(&manifest_path).map_err(|e| {
            format!(
                "cannot read '{}' while hashing package: {e}",
                manifest_path.display()
            )
        })?;
        hasher.update(b"manifest\0");
        hasher.update(&(bytes.len() as u64).to_le_bytes());
        hasher.update(&bytes);
    }

    let mut fl_files: Vec<(String, PathBuf)> = Vec::new();
    collect_package_fl_files(&root, &root, &mut fl_files)?;
    fl_files.sort_by(|a, b| a.0.cmp(&b.0));

    let mut embedded_assets: BTreeMap<String, PathBuf> = BTreeMap::new();
    for (rel_path, full_path) in fl_files {
        let bytes = fs::read(&full_path).map_err(|e| {
            format!(
                "cannot read source '{}' while hashing package: {e}",
                full_path.display()
            )
        })?;
        hasher.update(b"source\0");
        hasher.update(rel_path.as_bytes());
        hasher.update(b"\0");
        hasher.update(&(bytes.len() as u64).to_le_bytes());
        hasher.update(&bytes);

        if let Ok(text) = std::str::from_utf8(&bytes) {
            collect_included_assets(&root, &full_path, text, &mut embedded_assets);
        }
    }

    // SND-07-04: Also hash non-`.fl` assets referenced via `@builtin.include_str` /
    // `@builtin.include_bytes` (only adding bytes when such assets are actually referenced
    // so packages without embedded assets retain byte-identical lockfile checksums).
    for (asset_rel, asset_full) in embedded_assets {
        let bytes = fs::read(&asset_full).map_err(|e| {
            format!(
                "cannot read embedded asset '{}' while hashing package: {e}",
                asset_full.display()
            )
        })?;
        hasher.update(b"include\0");
        hasher.update(asset_rel.as_bytes());
        hasher.update(b"\0");
        hasher.update(&(bytes.len() as u64).to_le_bytes());
        hasher.update(&bytes);
    }

    let digest = hasher.finalize();
    Ok(format!("sha256:{}", hex_encode(&digest)))
}

fn collect_included_assets(
    pkg_root: &Path,
    source_file: &Path,
    src: &str,
    out: &mut BTreeMap<String, PathBuf>,
) {
    if !src.contains("include_str") && !src.contains("include_bytes") {
        return;
    }
    let Some(base_dir) = source_file.parent() else {
        return;
    };
    let (tokens, _, _) = lex::lex(src, rustc_span::BytePos(0));
    let mut i = 0usize;
    while i < tokens.len() {
        if tokens[i].kind != lex::TokenKind::At {
            i += 1;
            continue;
        }
        let mut idx = i + 1;
        let mut last_seg: Option<&str> = None;
        let mut valid_path = false;
        if let Some(tok) = tokens.get(idx)
            && tok.kind == lex::TokenKind::Id
        {
            last_seg = src.get(tok.from..tok.to);
            idx += 1;
            valid_path = true;
            while tokens
                .get(idx)
                .is_some_and(|t| t.kind == lex::TokenKind::Dot)
                && tokens
                    .get(idx + 1)
                    .is_some_and(|t| t.kind == lex::TokenKind::Id)
            {
                let seg_tok = &tokens[idx + 1];
                last_seg = src.get(seg_tok.from..seg_tok.to);
                idx += 2;
            }
        }
        if valid_path
            && matches!(last_seg, Some("include_str" | "include_bytes"))
            && tokens
                .get(idx)
                .is_some_and(|t| t.kind == lex::TokenKind::LParen)
            && let Some(str_tok) = tokens.get(idx + 1)
            && str_tok.kind == lex::TokenKind::Str
            && let Some(raw_lit) = src.get(str_tok.from..str_tok.to)
            && let Some(rel_str) = decode_simple_string_literal(raw_lit)
        {
            let candidate = base_dir.join(&rel_str);
            if let Ok(canon) = fs::canonicalize(&candidate)
                && canon.is_file()
                && let Ok(rel_to_pkg) = canon.strip_prefix(pkg_root)
            {
                let norm_rel = rel_to_pkg
                    .components()
                    .map(|c| c.as_os_str().to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
                    .join("/");
                out.insert(norm_rel, canon);
            }
            i = idx + 2;
            continue;
        }
        i += 1;
    }
}

fn decode_simple_string_literal(raw: &str) -> Option<String> {
    let inner = raw.strip_prefix('"')?.strip_suffix('"')?;
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next()? {
                '\\' => out.push('\\'),
                '"' => out.push('"'),
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                '0' => out.push('\0'),
                other => out.push(other),
            }
        } else {
            out.push(c);
        }
    }
    Some(out)
}

fn collect_package_fl_files(
    pkg_root: &Path,
    current: &Path,
    out: &mut Vec<(String, PathBuf)>,
) -> Result<(), String> {
    let entries = fs::read_dir(current).map_err(|e| {
        format!(
            "cannot scan directory '{}' while hashing package: {e}",
            current.display()
        )
    })?;
    let mut children: Vec<(std::ffi::OsString, PathBuf, fs::FileType)> = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|e| format!("directory entry error: {e}"))?;
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_symlink() {
            continue;
        }
        children.push((entry.file_name(), entry.path(), file_type));
    }
    children.sort_by(|a, b| a.1.cmp(&b.1));

    for (raw_name, path, file_type) in children {
        let Some(file_name) = raw_name.to_str() else {
            continue;
        };
        if file_type.is_dir() {
            if file_name == "target" || file_name == ".git" || file_name.starts_with('.') {
                continue;
            }
            // Do not descend into child packages or nested umbrellas.
            if path.join("package.fl").is_file() || path.join("umbrella.fl").is_file() {
                continue;
            }
            collect_package_fl_files(pkg_root, &path, out)?;
        } else if file_type.is_file() {
            if current == pkg_root && (file_name == "package.fl" || file_name == "umbrella.fl") {
                continue;
            }
            if path.extension().and_then(|e| e.to_str()) == Some("fl") {
                let rel = path
                    .strip_prefix(pkg_root)
                    .unwrap_or(&path)
                    .components()
                    .map(|c| c.as_os_str().to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
                    .join("/");
                out.push((rel, path));
            }
        }
    }
    Ok(())
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

/// Locate the lockfile root directory (`umbrella` root if inside an umbrella,
/// otherwise the enclosing `package.fl` directory) and generate a deterministic
/// `Lockfile` covering all reachable packages.
pub fn generate(path: &Path) -> Result<(PathBuf, Lockfile), String> {
    let manifest_path = resolve_manifest_entry(path)?;
    let umbrella = discover_umbrella(&manifest_path)?;
    if let Some(umb) = umbrella {
        let lock_path = umb.root_dir.join("luna.lock");
        let lock = generate_for_umbrella(&umb)?;
        return Ok((lock_path, lock));
    }
    let loaded = parse_manifest_file(&manifest_path)?;
    match loaded {
        LoadedManifest::Package(pkg) => {
            let root_dir = pkg.root_dir.clone();
            let lock_path = root_dir.join("luna.lock");
            let lock = generate_for_packages(&root_dir, &[pkg], None)?;
            Ok((lock_path, lock))
        }
        LoadedManifest::VirtualUmbrella { manifest_path, .. } => {
            let umb = crate::pkg::manifest::load_umbrella_from_manifest(&manifest_path)?;
            let lock_path = umb.root_dir.join("luna.lock");
            let lock = generate_for_umbrella(&umb)?;
            Ok((lock_path, lock))
        }
    }
}

/// Generate a deterministic lockfile for an already-loaded umbrella workspace.
pub fn generate_for_umbrella(umbrella: &LoadedUmbrella) -> Result<Lockfile, String> {
    let sorted: Vec<PackageManifest> = umbrella
        .topo_sorted_members()?
        .into_iter()
        .cloned()
        .collect();
    generate_for_packages(&umbrella.root_dir, &sorted, Some(umbrella))
}

fn generate_for_packages(
    lock_root: &Path,
    roots: &[PackageManifest],
    umbrella: Option<&LoadedUmbrella>,
) -> Result<Lockfile, String> {
    let mut by_dir: BTreeMap<PathBuf, LockedPackage> = BTreeMap::new();

    for root_pkg in roots {
        let graph = resolve_graph_for_manifest(
            &root_pkg.manifest_path,
            &ResolveOptions {
                include_dev_dependencies: true,
                target: TargetSelection::Default,
            },
            umbrella,
        )?;

        for node in &graph.nodes {
            let canon_dir = canonical_or_absolute(&node.manifest.root_dir);
            let mut runtime_deps = BTreeSet::new();
            let mut dev_deps = BTreeSet::new();

            // Record explicit `std` if declared.
            for dep in node.manifest.dependencies.values() {
                if dep.is_sysroot_std {
                    runtime_deps.insert(format!("{} = std (sysroot)", dep.alias));
                }
            }
            if node.resolution_id == graph.primary {
                for dep in node.manifest.dev_dependencies.values() {
                    if dep.is_sysroot_std {
                        dev_deps.insert(format!("{} = std (sysroot)", dep.alias));
                    }
                }
            }

            for (alias, provider_id, is_dev) in &node.outgoing {
                if let Some(target) = graph.node(*provider_id) {
                    let target_rel = relative_posix_path(lock_root, &target.manifest.root_dir);
                    let edge = format!(
                        "{alias} = {} {} ({target_rel})",
                        target.manifest.name,
                        target.manifest.version_display()
                    );
                    if *is_dev {
                        dev_deps.insert(edge);
                    } else {
                        runtime_deps.insert(edge);
                    }
                }
            }

            let entry = by_dir.entry(canon_dir).or_insert_with_key(|dir| {
                let rel_path = relative_posix_path(lock_root, dir);
                let entry_str = node
                    .manifest
                    .entry
                    .components()
                    .map(|c| c.as_os_str().to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
                    .join("/");
                LockedPackage {
                    name: node.manifest.name.clone(),
                    namespace: node.manifest.namespace.clone().unwrap_or_default(),
                    version: node.manifest.version_display(),
                    path: rel_path,
                    entry: entry_str,
                    checksum: String::new(),
                    dependencies: Vec::new(),
                    dev_dependencies: Vec::new(),
                }
            });
            // Merge edges in case a package was first visited transitively (without dev_deps)
            // and later visited as a workspace root member (with dev_deps).
            let mut merged_rt: BTreeSet<String> = entry.dependencies.iter().cloned().collect();
            merged_rt.extend(runtime_deps);
            entry.dependencies = merged_rt.into_iter().collect();

            let mut merged_dev: BTreeSet<String> = entry.dev_dependencies.iter().cloned().collect();
            merged_dev.extend(dev_deps);
            entry.dev_dependencies = merged_dev.into_iter().collect();
        }
    }

    // Hash each unique package directory exactly once (in parallel for multi-package workspaces),
    // avoiding O(N^2) redundant re-hashing of shared transitive dependencies.
    let unique_dirs: Vec<PathBuf> = by_dir.keys().cloned().collect();
    let jobs = if unique_dirs.len() > 1 {
        crate::package_cache::IncrementalConfig::default().effective_jobs()
    } else {
        1
    };
    let checksums = crate::package_cache::parallel_map_ordered(&unique_dirs, jobs, |dir| {
        compute_package_checksum(dir)
    })?;
    for (pkg, checksum) in by_dir.values_mut().zip(checksums) {
        pkg.checksum = checksum;
    }

    let mut packages: Vec<LockedPackage> = by_dir.into_values().collect();
    packages.sort_by(|a, b| {
        a.name
            .cmp(&b.name)
            .then_with(|| a.version.cmp(&b.version))
            .then_with(|| a.path.cmp(&b.path))
    });

    Ok(Lockfile {
        lock_version: LOCK_VERSION,
        packages,
    })
}

fn resolve_manifest_entry(path: &Path) -> Result<PathBuf, String> {
    if path.is_file() {
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if name == "package.fl" || name == "umbrella.fl" {
            return Ok(path.to_path_buf());
        }
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        return find_nearest_manifest(parent).ok_or_else(|| {
            format!(
                "no package.fl or umbrella.fl found for '{}'",
                path.display()
            )
        });
    }
    if path.is_dir() {
        let umb = path.join("umbrella.fl");
        if umb.is_file() {
            return Ok(umb);
        }
        let pkg = path.join("package.fl");
        if pkg.is_file() {
            return Ok(pkg);
        }
        return find_nearest_manifest(path).ok_or_else(|| {
            format!(
                "no package.fl or umbrella.fl found in '{}' or its ancestors",
                path.display()
            )
        });
    }
    Err(format!("path '{}' does not exist", path.display()))
}

impl Lockfile {
    /// Render the lockfile to deterministic human-readable text.
    pub fn render(&self) -> String {
        let mut out = String::new();
        out.push_str("# This file is automatically generated by luna.\n");
        out.push_str("# It is not intended for manual editing.\n");
        out.push_str(&format!("lock_version = {}\n", self.lock_version));

        for pkg in &self.packages {
            out.push_str("\n[[package]]\n");
            out.push_str(&format!("name = {}\n", escape_lock_str(&pkg.name)));
            out.push_str(&format!(
                "namespace = {}\n",
                escape_lock_str(&pkg.namespace)
            ));
            out.push_str(&format!("version = {}\n", escape_lock_str(&pkg.version)));
            out.push_str(&format!("path = {}\n", escape_lock_str(&pkg.path)));
            out.push_str(&format!("entry = {}\n", escape_lock_str(&pkg.entry)));
            out.push_str(&format!("checksum = {}\n", escape_lock_str(&pkg.checksum)));
            write_string_array(&mut out, "dependencies", &pkg.dependencies);
            if !pkg.dev_dependencies.is_empty() {
                write_string_array(&mut out, "dev_dependencies", &pkg.dev_dependencies);
            }
        }
        out
    }

    /// Write the lockfile atomically to `path`.
    pub fn write(&self, path: &Path) -> Result<(), String> {
        let rendered = self.render();
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let tmp = parent.join(format!(".luna-lock-{}.tmp", std::process::id()));
        fs::write(&tmp, rendered.as_bytes())
            .map_err(|e| format!("cannot write temporary lockfile '{}': {e}", tmp.display()))?;
        fs::rename(&tmp, path).map_err(|e| {
            let _ = fs::remove_file(&tmp);
            format!("cannot publish lockfile '{}': {e}", path.display())
        })
    }

    /// Read and parse a `luna.lock` file from disk.
    pub fn read(path: &Path) -> Result<Self, String> {
        let text = fs::read_to_string(path).map_err(|e| {
            format!(
                "cannot read lockfile '{}' (run `luna lock` to generate it): {e}",
                path.display()
            )
        })?;
        Self::parse(&text).map_err(|e| format!("invalid lockfile '{}': {e}", path.display()))
    }

    /// Parse deterministic `luna.lock` v1 text.
    pub fn parse(text: &str) -> Result<Self, String> {
        let mut lock_version: Option<u32> = None;
        let mut packages: Vec<LockedPackage> = Vec::new();
        let mut current: Option<PartialLockedPackage> = None;

        let lines: Vec<&str> = text.lines().collect();
        let mut idx = 0;
        while idx < lines.len() {
            let line = strip_comment(lines[idx]).trim();
            idx += 1;
            if line.is_empty() {
                continue;
            }
            if line == "[[package]]" {
                if let Some(partial) = current.take() {
                    packages.push(partial.finish()?);
                }
                current = Some(PartialLockedPackage::default());
                continue;
            }
            let Some((key, val_raw)) = line.split_once('=') else {
                return Err(format!("line {idx}: expected `key = value`, got '{line}'"));
            };
            let key = key.trim();
            let val_raw = val_raw.trim();

            if current.is_none() {
                if key == "lock_version" {
                    let v = val_raw
                        .parse::<u32>()
                        .map_err(|_| format!("line {idx}: invalid lock_version '{val_raw}'"))?;
                    if v != LOCK_VERSION {
                        return Err(format!(
                            "unsupported lock_version {v} (expected {LOCK_VERSION})"
                        ));
                    }
                    lock_version = Some(v);
                    continue;
                }
                return Err(format!("line {idx}: unexpected top-level key '{key}'"));
            }

            let pkg = current.as_mut().unwrap();
            match key {
                "name" => pkg.name = Some(unescape_lock_str(val_raw, idx)?),
                "namespace" => pkg.namespace = Some(unescape_lock_str(val_raw, idx)?),
                "version" => pkg.version = Some(unescape_lock_str(val_raw, idx)?),
                "path" => pkg.path = Some(unescape_lock_str(val_raw, idx)?),
                "entry" => pkg.entry = Some(unescape_lock_str(val_raw, idx)?),
                "checksum" => pkg.checksum = Some(unescape_lock_str(val_raw, idx)?),
                "dependencies" => {
                    pkg.dependencies = Some(parse_string_array(val_raw, &lines, &mut idx)?);
                }
                "dev_dependencies" => {
                    pkg.dev_dependencies = Some(parse_string_array(val_raw, &lines, &mut idx)?);
                }
                other => {
                    return Err(format!("line {idx}: unknown [[package]] key '{other}'"));
                }
            }
        }
        if let Some(partial) = current.take() {
            packages.push(partial.finish()?);
        }

        let lock_version = lock_version.ok_or("missing `lock_version = 1` header")?;
        Ok(Self {
            lock_version,
            packages,
        })
    }

    /// Compare `self` (the on-disk lockfile) against `actual` (freshly generated
    /// from the current workspace) and report all discrepancies.
    pub fn verify(&self, actual: &Self) -> Result<(), Vec<LockDrift>> {
        let mut drifts = Vec::new();
        let locked_by_key: BTreeMap<(&str, &str), &LockedPackage> = self
            .packages
            .iter()
            .map(|p| ((p.name.as_str(), p.path.as_str()), p))
            .collect();
        let actual_by_key: BTreeMap<(&str, &str), &LockedPackage> = actual
            .packages
            .iter()
            .map(|p| ((p.name.as_str(), p.path.as_str()), p))
            .collect();

        for (&key, actual_pkg) in &actual_by_key {
            let Some(&locked_pkg) = locked_by_key.get(&key) else {
                drifts.push(LockDrift::MissingPackage {
                    name: actual_pkg.name.clone(),
                    version: actual_pkg.version.clone(),
                    path: actual_pkg.path.clone(),
                });
                continue;
            };
            if locked_pkg.version != actual_pkg.version {
                drifts.push(LockDrift::VersionMismatch {
                    name: actual_pkg.name.clone(),
                    path: actual_pkg.path.clone(),
                    locked: locked_pkg.version.clone(),
                    actual: actual_pkg.version.clone(),
                });
            }
            if locked_pkg.namespace != actual_pkg.namespace {
                drifts.push(LockDrift::FieldMismatch {
                    name: actual_pkg.name.clone(),
                    path: actual_pkg.path.clone(),
                    field: "namespace",
                    locked: locked_pkg.namespace.clone(),
                    actual: actual_pkg.namespace.clone(),
                });
            }
            if locked_pkg.entry != actual_pkg.entry {
                drifts.push(LockDrift::FieldMismatch {
                    name: actual_pkg.name.clone(),
                    path: actual_pkg.path.clone(),
                    field: "entry",
                    locked: locked_pkg.entry.clone(),
                    actual: actual_pkg.entry.clone(),
                });
            }
            diff_dep_list(
                &actual_pkg.name,
                &actual_pkg.path,
                "dependencies",
                &locked_pkg.dependencies,
                &actual_pkg.dependencies,
                &mut drifts,
            );
            diff_dep_list(
                &actual_pkg.name,
                &actual_pkg.path,
                "dev_dependencies",
                &locked_pkg.dev_dependencies,
                &actual_pkg.dev_dependencies,
                &mut drifts,
            );
            if locked_pkg.checksum != actual_pkg.checksum {
                drifts.push(LockDrift::ChecksumMismatch {
                    name: actual_pkg.name.clone(),
                    path: actual_pkg.path.clone(),
                    locked: locked_pkg.checksum.clone(),
                    actual: actual_pkg.checksum.clone(),
                });
            }
        }

        for (&key, locked_pkg) in &locked_by_key {
            if !actual_by_key.contains_key(&key) {
                drifts.push(LockDrift::ExtraPackage {
                    name: locked_pkg.name.clone(),
                    version: locked_pkg.version.clone(),
                    path: locked_pkg.path.clone(),
                });
            }
        }

        if drifts.is_empty() {
            Ok(())
        } else {
            Err(drifts)
        }
    }
}

/// Verify the `luna.lock` governing `path`, returning `(lockfile_path, package_count)` on success.
pub fn verify_lockfile(path: &Path) -> Result<(PathBuf, usize), String> {
    let (lock_path, expected) = generate(path)?;
    let on_disk = Lockfile::read(&lock_path)?;
    match on_disk.verify(&expected) {
        Ok(()) => Ok((lock_path, expected.packages.len())),
        Err(drifts) => {
            let mut msg = format!(
                "lockfile '{}' is out of date ({} discrepancy{}):\n",
                lock_path.display(),
                drifts.len(),
                if drifts.len() == 1 { "" } else { "ies" }
            );
            for drift in drifts {
                msg.push_str(&format!("  - {drift}\n"));
            }
            msg.push_str("run `luna lock` to update luna.lock");
            Err(msg)
        }
    }
}

fn diff_dep_list(
    name: &str,
    path: &str,
    field: &'static str,
    locked: &[String],
    actual: &[String],
    drifts: &mut Vec<LockDrift>,
) {
    let locked_set: BTreeSet<&str> = locked.iter().map(String::as_str).collect();
    let actual_set: BTreeSet<&str> = actual.iter().map(String::as_str).collect();
    let added: Vec<String> = actual_set
        .difference(&locked_set)
        .map(|s| (*s).to_owned())
        .collect();
    let removed: Vec<String> = locked_set
        .difference(&actual_set)
        .map(|s| (*s).to_owned())
        .collect();
    if !added.is_empty() || !removed.is_empty() {
        drifts.push(LockDrift::DependenciesChanged {
            name: name.to_owned(),
            path: path.to_owned(),
            field,
            added,
            removed,
        });
    }
}

#[derive(Default)]
struct PartialLockedPackage {
    name: Option<String>,
    namespace: Option<String>,
    version: Option<String>,
    path: Option<String>,
    entry: Option<String>,
    checksum: Option<String>,
    dependencies: Option<Vec<String>>,
    dev_dependencies: Option<Vec<String>>,
}

impl PartialLockedPackage {
    fn finish(self) -> Result<LockedPackage, String> {
        Ok(LockedPackage {
            name: self.name.ok_or("[[package]] missing `name`")?,
            namespace: self.namespace.unwrap_or_default(),
            version: self.version.ok_or("[[package]] missing `version`")?,
            path: self.path.ok_or("[[package]] missing `path`")?,
            entry: self.entry.ok_or("[[package]] missing `entry`")?,
            checksum: self.checksum.ok_or("[[package]] missing `checksum`")?,
            dependencies: self.dependencies.unwrap_or_default(),
            dev_dependencies: self.dev_dependencies.unwrap_or_default(),
        })
    }
}

fn write_string_array(out: &mut String, key: &str, items: &[String]) {
    if items.is_empty() {
        out.push_str(&format!("{key} = []\n"));
        return;
    }
    out.push_str(&format!("{key} = [\n"));
    for item in items {
        out.push_str(&format!("  {},\n", escape_lock_str(item)));
    }
    out.push_str("]\n");
}

fn escape_lock_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn unescape_lock_str(raw: &str, line_no: usize) -> Result<String, String> {
    let raw = raw.trim();
    let Some(inner) = raw.strip_prefix('"').and_then(|s| s.strip_suffix('"')) else {
        return Err(format!(
            "line {line_no}: expected quoted string, got '{raw}'"
        ));
    };
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.next() {
                Some('\\') => out.push('\\'),
                Some('"') => out.push('"'),
                Some('n') => out.push('\n'),
                Some('r') => out.push('\r'),
                Some('t') => out.push('\t'),
                Some(other) => {
                    return Err(format!(
                        "line {line_no}: unsupported escape '\\{other}' in lockfile"
                    ));
                }
                None => return Err(format!("line {line_no}: trailing backslash in string")),
            }
        } else {
            out.push(ch);
        }
    }
    Ok(out)
}

fn parse_string_array(
    first_val: &str,
    lines: &[&str],
    idx: &mut usize,
) -> Result<Vec<String>, String> {
    let start_line = *idx;
    if !first_val.starts_with('[') {
        return Err(format!("line {start_line}: expected '[' for array"));
    }
    if first_val == "[]" {
        return Ok(Vec::new());
    }
    let mut items = Vec::new();
    if let Some(inner) = first_val
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
    {
        for part in split_quoted_comma(inner) {
            let trimmed = part.trim();
            if !trimmed.is_empty() {
                items.push(unescape_lock_str(trimmed, start_line)?);
            }
        }
        return Ok(items);
    }

    // Multi-line array.
    let mut closed = false;
    while *idx < lines.len() {
        let line_no = *idx + 1;
        let line = strip_comment(lines[*idx]).trim();
        *idx += 1;
        if line.is_empty() {
            continue;
        }
        if line == "]" {
            closed = true;
            break;
        }
        let item_str = line.strip_suffix(',').unwrap_or(line).trim();
        items.push(unescape_lock_str(item_str, line_no)?);
    }
    if !closed {
        return Err(format!("line {start_line}: unterminated array '['"));
    }
    Ok(items)
}

fn split_quoted_comma(input: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut in_str = false;
    let mut escaped = false;
    let mut start = 0usize;
    for (i, ch) in input.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' if in_str => escaped = true,
            '"' => in_str = !in_str,
            ',' if !in_str => {
                parts.push(&input[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    parts.push(&input[start..]);
    parts
}

fn strip_comment(line: &str) -> &str {
    let mut in_str = false;
    let mut escaped = false;
    for (i, ch) in line.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' if in_str => escaped = true,
            '"' => in_str = !in_str,
            '#' if !in_str => return &line[..i],
            _ => {}
        }
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn scratch_dir(label: &str) -> PathBuf {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "luna-pkg-lock-{label}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn lockfile_roundtrip_and_tamper_detection() {
        let dir = scratch_dir("roundtrip");
        fs::create_dir_all(dir.join("lib_a/src")).unwrap();
        fs::create_dir_all(dir.join("app_b/src")).unwrap();
        fs::write(
            dir.join("umbrella.fl"),
            r#"
pub const UMBRELLA = {
    name: "lock_ws",
    members: ["lib_a", "app_b"],
    dependencies: {},
}
"#,
        )
        .unwrap();
        fs::write(
            dir.join("lib_a/package.fl"),
            r#"
pub const PACKAGE = {
    namespace: "demo",
    name: "lib_a",
    version: "0.1.0",
    dependencies: {},
}
"#,
        )
        .unwrap();
        fs::write(
            dir.join("lib_a/src/lib.fl"),
            "pub fn a() -> bool { true }\n",
        )
        .unwrap();

        fs::write(
            dir.join("app_b/package.fl"),
            r#"
pub const PACKAGE = {
    namespace: "demo",
    name: "app_b",
    version: "0.2.0",
    dependencies: {
        lib_a: { path: "../lib_a", version: "^0.1.0" },
    },
}
"#,
        )
        .unwrap();
        fs::write(
            dir.join("app_b/src/main.fl"),
            "pub fn main() -> bool { true }\n",
        )
        .unwrap();

        let (lock_path, lock) = generate(&dir).unwrap();
        assert_eq!(lock_path, canonical_or_absolute(&dir).join("luna.lock"));
        assert_eq!(lock.packages.len(), 2);
        // Sorted by name: app_b before lib_a.
        assert_eq!(lock.packages[0].name, "app_b");
        assert_eq!(lock.packages[1].name, "lib_a");

        lock.write(&lock_path).unwrap();
        let parsed = Lockfile::read(&lock_path).unwrap();
        assert_eq!(parsed, lock);
        assert!(verify_lockfile(&dir).is_ok());

        // Mutate a source file -> checksum drift detected!
        fs::write(
            dir.join("lib_a/src/lib.fl"),
            "pub fn a() -> bool { false }\n",
        )
        .unwrap();
        let err = verify_lockfile(&dir).unwrap_err();
        assert!(
            err.contains("checksum mismatch") && err.contains("lib_a"),
            "expected checksum drift diagnostic, got:\n{err}"
        );

        // Mutate version -> version drift + dependency edge drift detected!
        fs::write(
            dir.join("lib_a/package.fl"),
            r#"
pub const PACKAGE = {
    namespace: "demo",
    name: "lib_a",
    version: "0.1.1",
    dependencies: {},
}
"#,
        )
        .unwrap();
        let err = verify_lockfile(&dir).unwrap_err();
        assert!(
            err.contains("version drift"),
            "expected version drift: {err}"
        );
        assert!(
            err.contains("dependencies changed"),
            "expected dep edge drift: {err}"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn lockfile_checksum_detects_include_str_and_include_bytes_asset_drift() {
        let dir = scratch_dir("include_asset_drift");
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::write(
            dir.join("package.fl"),
            r#"
pub const PACKAGE = {
    namespace: "demo",
    name: "assets_pkg",
    version: "0.1.0",
    dependencies: {},
}
"#,
        )
        .unwrap();
        fs::write(dir.join("src/data.txt"), "hello v1\n").unwrap();
        fs::write(
            dir.join("src/lib.fl"),
            r#"
pub fn greeting() -> str {
    @builtin.include_str("data.txt")
}
"#,
        )
        .unwrap();

        let (lock_path, lock) = generate(&dir).unwrap();
        lock.write(&lock_path).unwrap();
        assert!(verify_lockfile(&dir).is_ok());

        // Modifying the embedded non-`.fl` asset must trigger checksum drift!
        fs::write(dir.join("src/data.txt"), "hello v2\n").unwrap();
        let err = verify_lockfile(&dir).unwrap_err();
        assert!(
            err.contains("checksum mismatch") && err.contains("assets_pkg"),
            "expected checksum mismatch after mutating included asset, got:\n{err}"
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
