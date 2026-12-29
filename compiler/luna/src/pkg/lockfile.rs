//! Deterministic `luna.lock` (v1 & v2) generation, parsing, serialization,
//! explicit v1-to-v2 migration, distribution snapshots, lock/offline policy
//! enforcement, and SHA-256 integrity verification.

use crate::pkg::manifest::{
    LoadedManifest, LoadedUmbrella, PackageManifest, ResolveOptions, TargetSelection,
    canonical_or_absolute, discover_umbrella, find_nearest_manifest, parse_manifest_file,
    relative_posix_path, resolve_graph_for_manifest,
};
use anar::json::JsonValue;
use flurry_hash::Sha256;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

pub const LOCK_VERSION: u32 = 1;

pub const LOCK_VERSION_V2: u32 = 2;

pub const DISTRIBUTION_SNAPSHOT_VERSION: u32 = 1;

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

// ---------- Lockfile v2, Explicit Migration, Distribution Snapshots & Policies ----------

/// Origin classification of a locked package in `luna.lock` v2 (Proposal 0019 §7).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum LockSourceKind {
    LocalPath,
    WorkspaceMember,
    Sysroot,
    LockedImmutable,
}

impl LockSourceKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::LocalPath => "local_path",
            Self::WorkspaceMember => "workspace_member",
            Self::Sysroot => "sysroot",
            Self::LockedImmutable => "locked_immutable",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw {
            "local_path" => Ok(Self::LocalPath),
            "workspace_member" => Ok(Self::WorkspaceMember),
            "sysroot" => Ok(Self::Sysroot),
            "locked_immutable" => Ok(Self::LockedImmutable),
            other => Err(format!("unknown lock v2 source_kind '{other}'")),
        }
    }

    pub const fn is_immutable(self) -> bool {
        matches!(self, Self::LockedImmutable)
    }
}

impl fmt::Display for LockSourceKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Resolved dependency edge recorded in `luna.lock` v2.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct LockedEdge {
    pub alias: String,
    pub target_name: String,
    pub target_version: String,
    pub target_source_kind: LockSourceKind,
    pub target_origin: String,
    pub optional: bool,
    pub activated: bool,
}

impl LockedEdge {
    /// Deterministic single-line serialization used in `edges` / `dev_edges`.
    pub fn encode(&self) -> String {
        let mut s = format!(
            "{} -> {}@{} [{}] ({})",
            self.alias,
            self.target_name,
            self.target_version,
            self.target_source_kind.as_str(),
            self.target_origin
        );
        if self.optional {
            s.push_str(if self.activated {
                " [optional:active]"
            } else {
                " [optional:inactive]"
            });
        }
        s
    }

    /// Lossless parser matching [`LockedEdge::encode`].
    pub fn decode(raw: &str) -> Result<Self, String> {
        let (core, optional, activated) =
            if let Some(prefix) = raw.strip_suffix(" [optional:active]") {
                (prefix, true, true)
            } else if let Some(prefix) = raw.strip_suffix(" [optional:inactive]") {
                (prefix, true, false)
            } else {
                (raw, false, true)
            };
        let (alias_raw, rest) = core
            .split_once(" -> ")
            .ok_or_else(|| format!("malformed lock v2 edge '{raw}': missing ` -> `"))?;
        let (name_ver, kind_and_origin) = rest
            .split_once(" [")
            .ok_or_else(|| format!("malformed lock v2 edge '{raw}': missing `[source_kind]`"))?;
        let (target_name, target_version) = name_ver
            .split_once('@')
            .ok_or_else(|| format!("malformed lock v2 edge '{raw}': missing `name@version`"))?;
        let (kind_raw, origin_wrapped) = kind_and_origin
            .split_once("] (")
            .ok_or_else(|| format!("malformed lock v2 edge '{raw}': missing `] (origin)`"))?;
        let target_origin = origin_wrapped
            .strip_suffix(')')
            .ok_or_else(|| format!("malformed lock v2 edge '{raw}': missing closing `)`"))?;
        Ok(Self {
            alias: alias_raw.to_owned(),
            target_name: target_name.to_owned(),
            target_version: target_version.to_owned(),
            target_source_kind: LockSourceKind::parse(kind_raw)?,
            target_origin: target_origin.to_owned(),
            optional,
            activated,
        })
    }
}

/// One replayable package resolution record in `luna.lock` v2.
///
/// Local mutable sources (`local_path`, `workspace_member`) intentionally omit
/// `immutable_digest` so routine `.fl` edits are validated by the build cache
/// or explicit [`DistributionSnapshot`], while resolution/origin/version/edge
/// changes are caught strictly by `luna.lock` v2.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockedPackageV2 {
    pub name: String,
    pub namespace: String,
    pub version: String,
    pub source_kind: LockSourceKind,
    pub origin: String,
    pub entry: String,
    pub immutable_digest: Option<String>,
    pub edges: Vec<LockedEdge>,
    pub dev_edges: Vec<LockedEdge>,
}

/// Complete deterministic `luna.lock` v2 document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockfileV2 {
    pub lock_version: u32,
    pub packages: Vec<LockedPackageV2>,
}

/// Discrepancy detected while validating a `luna.lock` v2 file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LockDriftV2 {
    MissingPackage {
        name: String,
        version: String,
        origin: String,
    },
    ExtraPackage {
        name: String,
        version: String,
        origin: String,
    },
    SourceKindMismatch {
        name: String,
        origin: String,
        locked: LockSourceKind,
        actual: LockSourceKind,
    },
    VersionMismatch {
        name: String,
        origin: String,
        locked: String,
        actual: String,
    },
    FieldMismatch {
        name: String,
        origin: String,
        field: &'static str,
        locked: String,
        actual: String,
    },
    EdgesChanged {
        name: String,
        origin: String,
        field: &'static str,
        added: Vec<String>,
        removed: Vec<String>,
    },
    ImmutableDigestMismatch {
        name: String,
        origin: String,
        locked: Option<String>,
        actual: Option<String>,
    },
}

impl fmt::Display for LockDriftV2 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingPackage {
                name,
                version,
                origin,
            } => write!(
                f,
                "missing package '{name}' v{version} ({origin}) in luna.lock v2"
            ),
            Self::ExtraPackage {
                name,
                version,
                origin,
            } => write!(
                f,
                "unexpected package '{name}' v{version} ({origin}) present in luna.lock v2"
            ),
            Self::SourceKindMismatch {
                name,
                origin,
                locked,
                actual,
            } => write!(
                f,
                "source_kind drift for '{name}' ({origin}): luna.lock has '{locked}', workspace has '{actual}'"
            ),
            Self::VersionMismatch {
                name,
                origin,
                locked,
                actual,
            } => write!(
                f,
                "version drift for '{name}' ({origin}): luna.lock has '{locked}', workspace has '{actual}'"
            ),
            Self::FieldMismatch {
                name,
                origin,
                field,
                locked,
                actual,
            } => write!(
                f,
                "{field} drift for '{name}' ({origin}): luna.lock has '{locked}', workspace has '{actual}'"
            ),
            Self::EdgesChanged {
                name,
                origin,
                field,
                added,
                removed,
            } => {
                write!(f, "{field} changed for '{name}' ({origin}):")?;
                if !added.is_empty() {
                    write!(f, " added [{}]", added.join(", "))?;
                }
                if !removed.is_empty() {
                    write!(f, " removed [{}]", removed.join(", "))?;
                }
                Ok(())
            }
            Self::ImmutableDigestMismatch {
                name,
                origin,
                locked,
                actual,
            } => write!(
                f,
                "immutable digest mismatch for '{name}' ({origin}): luna.lock has '{}', actual is '{}'",
                locked.as_deref().unwrap_or("<missing>"),
                actual.as_deref().unwrap_or("<missing>"),
            ),
        }
    }
}

/// Either a v1 or v2 lockfile parsed from disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AnyLockfile {
    V1(Lockfile),
    V2(LockfileV2),
}

impl AnyLockfile {
    pub fn lock_version(&self) -> u32 {
        match self {
            Self::V1(l) => l.lock_version,
            Self::V2(l) => l.lock_version,
        }
    }

    pub fn package_count(&self) -> usize {
        match self {
            Self::V1(l) => l.packages.len(),
            Self::V2(l) => l.packages.len(),
        }
    }
}

/// Read and parse either `luna.lock` v1 or v2 by inspecting `lock_version`.
pub fn read_any_lockfile(path: &Path) -> Result<AnyLockfile, String> {
    let text = fs::read_to_string(path).map_err(|e| {
        format!(
            "cannot read lockfile '{}' (run `luna lock` to generate it): {e}",
            path.display()
        )
    })?;
    parse_any_lockfile(&text).map_err(|e| format!("invalid lockfile '{}': {e}", path.display()))
}

/// Parse either `luna.lock` v1 or v2 text.
pub fn parse_any_lockfile(text: &str) -> Result<AnyLockfile, String> {
    let version = detect_lock_version(text)?;
    match version {
        LOCK_VERSION => Ok(AnyLockfile::V1(Lockfile::parse(text)?)),
        LOCK_VERSION_V2 => Ok(AnyLockfile::V2(LockfileV2::parse(text)?)),
        other => Err(format!(
            "unsupported lock_version {other} (supported: {LOCK_VERSION}, {LOCK_VERSION_V2})"
        )),
    }
}

fn detect_lock_version(text: &str) -> Result<u32, String> {
    for (i, raw_line) in text.lines().enumerate() {
        let line = strip_comment(raw_line).trim();
        if line.is_empty() {
            continue;
        }
        if line == "[[package]]" {
            break;
        }
        if let Some((key, val)) = line.split_once('=')
            && key.trim() == "lock_version"
        {
            return val
                .trim()
                .parse::<u32>()
                .map_err(|_| format!("line {}: invalid lock_version '{}'", i + 1, val.trim()));
        }
    }
    Err("missing `lock_version` header".into())
}

/// Generate a deterministic `luna.lock` v2 covering all reachable packages.
pub fn generate_v2(path: &Path) -> Result<(PathBuf, LockfileV2), String> {
    let manifest_path = resolve_manifest_entry(path)?;
    let umbrella = discover_umbrella(&manifest_path)?;
    if let Some(umb) = umbrella {
        let lock_path = umb.root_dir.join("luna.lock");
        let lock = generate_v2_for_umbrella(&umb)?;
        return Ok((lock_path, lock));
    }
    let loaded = parse_manifest_file(&manifest_path)?;
    match loaded {
        LoadedManifest::Package(pkg) => {
            let root_dir = pkg.root_dir.clone();
            let lock_path = root_dir.join("luna.lock");
            let lock = generate_v2_for_packages(&root_dir, &[pkg], None)?;
            Ok((lock_path, lock))
        }
        LoadedManifest::VirtualUmbrella { manifest_path, .. } => {
            let umb = crate::pkg::manifest::load_umbrella_from_manifest(&manifest_path)?;
            let lock_path = umb.root_dir.join("luna.lock");
            let lock = generate_v2_for_umbrella(&umb)?;
            Ok((lock_path, lock))
        }
    }
}

/// Generate a deterministic `luna.lock` v2 for an already-loaded umbrella workspace.
pub fn generate_v2_for_umbrella(umbrella: &LoadedUmbrella) -> Result<LockfileV2, String> {
    let sorted: Vec<PackageManifest> = umbrella
        .topo_sorted_members()?
        .into_iter()
        .cloned()
        .collect();
    generate_v2_for_packages(&umbrella.root_dir, &sorted, Some(umbrella))
}

fn classify_local_source_kind(dir: &Path, umbrella: Option<&LoadedUmbrella>) -> LockSourceKind {
    if let Some(umb) = umbrella
        && umb.find_member_by_dir(dir).is_some()
    {
        return LockSourceKind::WorkspaceMember;
    }
    LockSourceKind::LocalPath
}

fn generate_v2_for_packages(
    lock_root: &Path,
    roots: &[PackageManifest],
    umbrella: Option<&LoadedUmbrella>,
) -> Result<LockfileV2, String> {
    let mut by_dir: BTreeMap<PathBuf, LockedPackageV2> = BTreeMap::new();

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
            let mut runtime_edges: BTreeSet<LockedEdge> = BTreeSet::new();
            let mut dev_edges: BTreeSet<LockedEdge> = BTreeSet::new();

            for dep in node.manifest.dependencies.values() {
                if dep.is_sysroot_std {
                    let active =
                        !dep.optional || node.manifest.default_features.contains(&dep.alias);
                    runtime_edges.insert(LockedEdge {
                        alias: dep.alias.clone(),
                        target_name: "std".to_owned(),
                        target_version: "sysroot".to_owned(),
                        target_source_kind: LockSourceKind::Sysroot,
                        target_origin: "sysroot:std".to_owned(),
                        optional: dep.optional,
                        activated: active,
                    });
                }
            }
            if node.resolution_id == graph.primary {
                for dep in node.manifest.dev_dependencies.values() {
                    if dep.is_sysroot_std {
                        dev_edges.insert(LockedEdge {
                            alias: dep.alias.clone(),
                            target_name: "std".to_owned(),
                            target_version: "sysroot".to_owned(),
                            target_source_kind: LockSourceKind::Sysroot,
                            target_origin: "sysroot:std".to_owned(),
                            optional: dep.optional,
                            activated: true,
                        });
                    }
                }
            }

            for (alias, provider_id, is_dev) in &node.outgoing {
                if let Some(target) = graph.node(*provider_id) {
                    let target_rel = relative_posix_path(lock_root, &target.manifest.root_dir);
                    let target_kind =
                        classify_local_source_kind(&target.manifest.root_dir, umbrella);
                    let raw_spec = if *is_dev {
                        node.manifest.dev_dependencies.get(alias)
                    } else {
                        node.manifest.dependencies.get(alias)
                    };
                    let optional = raw_spec.is_some_and(|d| d.optional);
                    let edge = LockedEdge {
                        alias: alias.clone(),
                        target_name: target.manifest.name.clone(),
                        target_version: target.manifest.version_display(),
                        target_source_kind: target_kind,
                        target_origin: target_rel,
                        optional,
                        activated: true,
                    };
                    if *is_dev {
                        dev_edges.insert(edge);
                    } else {
                        runtime_edges.insert(edge);
                    }
                }
            }

            let entry = by_dir.entry(canon_dir).or_insert_with_key(|dir| {
                let rel_path = relative_posix_path(lock_root, dir);
                let source_kind = classify_local_source_kind(dir, umbrella);
                let entry_str = node
                    .manifest
                    .entry
                    .components()
                    .map(|c| c.as_os_str().to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
                    .join("/");
                LockedPackageV2 {
                    name: node.manifest.name.clone(),
                    namespace: node.manifest.namespace.clone().unwrap_or_default(),
                    version: node.manifest.version_display(),
                    source_kind,
                    origin: rel_path,
                    entry: entry_str,
                    immutable_digest: None,
                    edges: Vec::new(),
                    dev_edges: Vec::new(),
                }
            });

            let mut merged_rt: BTreeSet<LockedEdge> = entry.edges.iter().cloned().collect();
            merged_rt.extend(runtime_edges);
            entry.edges = merged_rt.into_iter().collect();

            let mut merged_dev: BTreeSet<LockedEdge> = entry.dev_edges.iter().cloned().collect();
            merged_dev.extend(dev_edges);
            entry.dev_edges = merged_dev.into_iter().collect();
        }
    }

    let mut packages: Vec<LockedPackageV2> = by_dir.into_values().collect();
    packages.sort_by(|a, b| {
        a.name
            .cmp(&b.name)
            .then_with(|| a.version.cmp(&b.version))
            .then_with(|| a.origin.cmp(&b.origin))
    });

    Ok(LockfileV2 {
        lock_version: LOCK_VERSION_V2,
        packages,
    })
}

impl LockfileV2 {
    /// Render `luna.lock` v2 to deterministic human-readable text.
    pub fn render(&self) -> String {
        let mut out = String::new();
        out.push_str("# This file is automatically generated by luna (lock format v2).\n");
        out.push_str(
            "# Local mutable source edits are tracked by build cache / distribution snapshots.\n",
        );
        out.push_str(&format!("lock_version = {}\n", self.lock_version));

        for pkg in &self.packages {
            out.push_str("\n[[package]]\n");
            out.push_str(&format!("name = {}\n", escape_lock_str(&pkg.name)));
            out.push_str(&format!(
                "namespace = {}\n",
                escape_lock_str(&pkg.namespace)
            ));
            out.push_str(&format!("version = {}\n", escape_lock_str(&pkg.version)));
            out.push_str(&format!(
                "source_kind = {}\n",
                escape_lock_str(pkg.source_kind.as_str())
            ));
            out.push_str(&format!("origin = {}\n", escape_lock_str(&pkg.origin)));
            out.push_str(&format!("entry = {}\n", escape_lock_str(&pkg.entry)));
            if let Some(digest) = &pkg.immutable_digest {
                out.push_str(&format!("immutable_digest = {}\n", escape_lock_str(digest)));
            }
            let rt_strings: Vec<String> = pkg.edges.iter().map(LockedEdge::encode).collect();
            write_string_array(&mut out, "edges", &rt_strings);
            if !pkg.dev_edges.is_empty() {
                let dev_strings: Vec<String> =
                    pkg.dev_edges.iter().map(LockedEdge::encode).collect();
                write_string_array(&mut out, "dev_edges", &dev_strings);
            }
        }
        out
    }

    /// Write `luna.lock` v2 atomically to `path`.
    pub fn write(&self, path: &Path) -> Result<(), String> {
        let rendered = self.render();
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let tmp = parent.join(format!(".luna-lock-v2-{}.tmp", std::process::id()));
        fs::write(&tmp, rendered.as_bytes())
            .map_err(|e| format!("cannot write temporary lockfile '{}': {e}", tmp.display()))?;
        fs::rename(&tmp, path).map_err(|e| {
            let _ = fs::remove_file(&tmp);
            format!("cannot publish lockfile '{}': {e}", path.display())
        })
    }

    /// Read and parse a `luna.lock` v2 file from disk.
    pub fn read(path: &Path) -> Result<Self, String> {
        let text = fs::read_to_string(path).map_err(|e| {
            format!(
                "cannot read lockfile '{}' (run `luna lock` to generate it): {e}",
                path.display()
            )
        })?;
        Self::parse(&text).map_err(|e| format!("invalid lockfile v2 '{}': {e}", path.display()))
    }

    /// Parse deterministic `luna.lock` v2 text.
    pub fn parse(text: &str) -> Result<Self, String> {
        let mut lock_version: Option<u32> = None;
        let mut packages: Vec<LockedPackageV2> = Vec::new();
        let mut current: Option<PartialLockedPackageV2> = None;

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
                current = Some(PartialLockedPackageV2::default());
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
                    if v != LOCK_VERSION_V2 {
                        return Err(format!(
                            "unsupported lock_version {v} (expected {LOCK_VERSION_V2})"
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
                "source_kind" => {
                    let raw_kind = unescape_lock_str(val_raw, idx)?;
                    pkg.source_kind = Some(LockSourceKind::parse(&raw_kind)?);
                }
                "origin" => pkg.origin = Some(unescape_lock_str(val_raw, idx)?),
                "entry" => pkg.entry = Some(unescape_lock_str(val_raw, idx)?),
                "immutable_digest" => pkg.immutable_digest = Some(unescape_lock_str(val_raw, idx)?),
                "edges" => {
                    let raw_edges = parse_string_array(val_raw, &lines, &mut idx)?;
                    let mut decoded = Vec::with_capacity(raw_edges.len());
                    for raw in raw_edges {
                        decoded.push(LockedEdge::decode(&raw)?);
                    }
                    pkg.edges = Some(decoded);
                }
                "dev_edges" => {
                    let raw_edges = parse_string_array(val_raw, &lines, &mut idx)?;
                    let mut decoded = Vec::with_capacity(raw_edges.len());
                    for raw in raw_edges {
                        decoded.push(LockedEdge::decode(&raw)?);
                    }
                    pkg.dev_edges = Some(decoded);
                }
                other => {
                    return Err(format!(
                        "line {idx}: unknown [[package]] key '{other}' in lock v2"
                    ));
                }
            }
        }
        if let Some(partial) = current.take() {
            packages.push(partial.finish()?);
        }

        let lock_version = lock_version.ok_or("missing `lock_version = 2` header")?;
        Ok(Self {
            lock_version,
            packages,
        })
    }

    /// Compare `self` (the on-disk v2 lockfile) against `actual` (freshly
    /// resolved from workspace) and report all resolution/immutable drifts.
    pub fn verify(&self, actual: &Self) -> Result<(), Vec<LockDriftV2>> {
        let mut drifts = Vec::new();
        let locked_by_key: BTreeMap<(&str, &str), &LockedPackageV2> = self
            .packages
            .iter()
            .map(|p| ((p.name.as_str(), p.origin.as_str()), p))
            .collect();
        let actual_by_key: BTreeMap<(&str, &str), &LockedPackageV2> = actual
            .packages
            .iter()
            .map(|p| ((p.name.as_str(), p.origin.as_str()), p))
            .collect();

        for (&key, actual_pkg) in &actual_by_key {
            let Some(&locked_pkg) = locked_by_key.get(&key) else {
                drifts.push(LockDriftV2::MissingPackage {
                    name: actual_pkg.name.clone(),
                    version: actual_pkg.version.clone(),
                    origin: actual_pkg.origin.clone(),
                });
                continue;
            };
            if locked_pkg.source_kind != actual_pkg.source_kind {
                drifts.push(LockDriftV2::SourceKindMismatch {
                    name: actual_pkg.name.clone(),
                    origin: actual_pkg.origin.clone(),
                    locked: locked_pkg.source_kind,
                    actual: actual_pkg.source_kind,
                });
            }
            if locked_pkg.version != actual_pkg.version {
                drifts.push(LockDriftV2::VersionMismatch {
                    name: actual_pkg.name.clone(),
                    origin: actual_pkg.origin.clone(),
                    locked: locked_pkg.version.clone(),
                    actual: actual_pkg.version.clone(),
                });
            }
            if locked_pkg.namespace != actual_pkg.namespace {
                drifts.push(LockDriftV2::FieldMismatch {
                    name: actual_pkg.name.clone(),
                    origin: actual_pkg.origin.clone(),
                    field: "namespace",
                    locked: locked_pkg.namespace.clone(),
                    actual: actual_pkg.namespace.clone(),
                });
            }
            if locked_pkg.entry != actual_pkg.entry {
                drifts.push(LockDriftV2::FieldMismatch {
                    name: actual_pkg.name.clone(),
                    origin: actual_pkg.origin.clone(),
                    field: "entry",
                    locked: locked_pkg.entry.clone(),
                    actual: actual_pkg.entry.clone(),
                });
            }
            diff_v2_edges(
                &actual_pkg.name,
                &actual_pkg.origin,
                "edges",
                &locked_pkg.edges,
                &actual_pkg.edges,
                &mut drifts,
            );
            diff_v2_edges(
                &actual_pkg.name,
                &actual_pkg.origin,
                "dev_edges",
                &locked_pkg.dev_edges,
                &actual_pkg.dev_edges,
                &mut drifts,
            );
            if locked_pkg.source_kind.is_immutable()
                || actual_pkg.source_kind.is_immutable()
                || locked_pkg.immutable_digest.is_some()
                || actual_pkg.immutable_digest.is_some()
            {
                let missing_required =
                    actual_pkg.source_kind.is_immutable() && locked_pkg.immutable_digest.is_none();
                if missing_required || locked_pkg.immutable_digest != actual_pkg.immutable_digest {
                    drifts.push(LockDriftV2::ImmutableDigestMismatch {
                        name: actual_pkg.name.clone(),
                        origin: actual_pkg.origin.clone(),
                        locked: locked_pkg.immutable_digest.clone(),
                        actual: actual_pkg.immutable_digest.clone(),
                    });
                }
            }
        }

        for (&key, locked_pkg) in &locked_by_key {
            if !actual_by_key.contains_key(&key) {
                drifts.push(LockDriftV2::ExtraPackage {
                    name: locked_pkg.name.clone(),
                    version: locked_pkg.version.clone(),
                    origin: locked_pkg.origin.clone(),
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

fn diff_v2_edges(
    name: &str,
    origin: &str,
    field: &'static str,
    locked: &[LockedEdge],
    actual: &[LockedEdge],
    drifts: &mut Vec<LockDriftV2>,
) {
    let locked_set: BTreeSet<String> = locked.iter().map(LockedEdge::encode).collect();
    let actual_set: BTreeSet<String> = actual.iter().map(LockedEdge::encode).collect();
    let added: Vec<String> = actual_set.difference(&locked_set).cloned().collect();
    let removed: Vec<String> = locked_set.difference(&actual_set).cloned().collect();
    if !added.is_empty() || !removed.is_empty() {
        drifts.push(LockDriftV2::EdgesChanged {
            name: name.to_owned(),
            origin: origin.to_owned(),
            field,
            added,
            removed,
        });
    }
}

#[derive(Default)]
struct PartialLockedPackageV2 {
    name: Option<String>,
    namespace: Option<String>,
    version: Option<String>,
    source_kind: Option<LockSourceKind>,
    origin: Option<String>,
    entry: Option<String>,
    immutable_digest: Option<String>,
    edges: Option<Vec<LockedEdge>>,
    dev_edges: Option<Vec<LockedEdge>>,
}

impl PartialLockedPackageV2 {
    fn finish(self) -> Result<LockedPackageV2, String> {
        let source_kind = self
            .source_kind
            .ok_or("[[package]] missing `source_kind`")?;
        if source_kind.is_immutable() && self.immutable_digest.is_none() {
            return Err(format!(
                "[[package]] '{}' with source_kind 'locked_immutable' must specify `immutable_digest`",
                self.name.as_deref().unwrap_or("<unnamed>")
            ));
        }
        Ok(LockedPackageV2 {
            name: self.name.ok_or("[[package]] missing `name`")?,
            namespace: self.namespace.unwrap_or_default(),
            version: self.version.ok_or("[[package]] missing `version`")?,
            source_kind,
            origin: self.origin.ok_or("[[package]] missing `origin`")?,
            entry: self.entry.ok_or("[[package]] missing `entry`")?,
            immutable_digest: self.immutable_digest,
            edges: self.edges.unwrap_or_default(),
            dev_edges: self.dev_edges.unwrap_or_default(),
        })
    }
}

/// Verify a `luna.lock` v2 governing `path`.
pub fn verify_lockfile_v2(path: &Path) -> Result<(PathBuf, usize), String> {
    let (lock_path, expected) = generate_v2(path)?;
    let on_disk = LockfileV2::read(&lock_path)?;
    match on_disk.verify(&expected) {
        Ok(()) => Ok((lock_path, expected.packages.len())),
        Err(drifts) => {
            let mut msg = format!(
                "lockfile v2 '{}' is out of date ({} discrepancy{}):\n",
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

/// Verify whichever version (`v1` or `v2`) of `luna.lock` exists on disk for `path`.
/// Returns `(lockfile_path, lock_version, package_count)`.
pub fn verify_lockfile_any(path: &Path) -> Result<(PathBuf, u32, usize), String> {
    let manifest_path = resolve_manifest_entry(path)?;
    let lock_root = if let Some(umb) = discover_umbrella(&manifest_path)? {
        umb.root_dir
    } else {
        match parse_manifest_file(&manifest_path)? {
            LoadedManifest::Package(pkg) => pkg.root_dir,
            LoadedManifest::VirtualUmbrella { root_dir, .. } => root_dir,
        }
    };
    let lock_path = lock_root.join("luna.lock");
    match read_any_lockfile(&lock_path)? {
        AnyLockfile::V1(on_disk) => {
            let (_, expected) = generate(path)?;
            on_disk.verify(&expected).map_err(|drifts| {
                let mut msg = format!(
                    "lockfile '{}' (v1) is out of date ({} discrepancy{}):\n",
                    lock_path.display(),
                    drifts.len(),
                    if drifts.len() == 1 { "" } else { "ies" }
                );
                for drift in drifts {
                    msg.push_str(&format!("  - {drift}\n"));
                }
                msg.push_str("run `luna lock` to update luna.lock");
                msg
            })?;
            Ok((lock_path, LOCK_VERSION, expected.packages.len()))
        }
        AnyLockfile::V2(on_disk) => {
            let (_, expected) = generate_v2(path)?;
            on_disk.verify(&expected).map_err(|drifts| {
                let mut msg = format!(
                    "lockfile '{}' (v2) is out of date ({} discrepancy{}):\n",
                    lock_path.display(),
                    drifts.len(),
                    if drifts.len() == 1 { "" } else { "ies" }
                );
                for drift in drifts {
                    msg.push_str(&format!("  - {drift}\n"));
                }
                msg.push_str("run `luna lock` to update luna.lock");
                msg
            })?;
            Ok((lock_path, LOCK_VERSION_V2, expected.packages.len()))
        }
    }
}

// ---------- Explicit v1 -> v2 Migration ----------

/// Concrete migration difference produced by [`migrate_v1_to_v2`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MigrationDiff {
    VersionUpgraded {
        from: u32,
        to: u32,
    },
    SourceClassified {
        name: String,
        origin: String,
        source_kind: LockSourceKind,
    },
    LocalChecksumMovedToBuildCache {
        name: String,
        origin: String,
        previous_v1_checksum: String,
    },
    PackageAdded {
        name: String,
        version: String,
        origin: String,
        source_kind: LockSourceKind,
    },
    PackageRemoved {
        name: String,
        version: String,
        origin: String,
    },
    VersionChanged {
        name: String,
        origin: String,
        from: String,
        to: String,
    },
    FieldChanged {
        name: String,
        origin: String,
        field: &'static str,
        from: String,
        to: String,
    },
    EdgesChanged {
        name: String,
        origin: String,
        field: &'static str,
        added: Vec<String>,
        removed: Vec<String>,
    },
}

impl fmt::Display for MigrationDiff {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::VersionUpgraded { from, to } => {
                write!(f, "lock_version: {from} -> {to}")
            }
            Self::SourceClassified {
                name,
                origin,
                source_kind,
            } => write!(
                f,
                "package '{name}' ({origin}): classified source_kind = {source_kind}"
            ),
            Self::LocalChecksumMovedToBuildCache {
                name,
                origin,
                previous_v1_checksum,
            } => write!(
                f,
                "package '{name}' ({origin}): moved local source checksum ({previous_v1_checksum}) out of luna.lock v2 into build cache / distribution snapshot"
            ),
            Self::PackageAdded {
                name,
                version,
                origin,
                source_kind,
            } => write!(
                f,
                "added package '{name}' v{version} ({origin}, {source_kind})"
            ),
            Self::PackageRemoved {
                name,
                version,
                origin,
            } => write!(f, "removed package '{name}' v{version} ({origin})"),
            Self::VersionChanged {
                name,
                origin,
                from,
                to,
            } => write!(f, "package '{name}' ({origin}): version {from} -> {to}"),
            Self::FieldChanged {
                name,
                origin,
                field,
                from,
                to,
            } => write!(f, "package '{name}' ({origin}): {field} '{from}' -> '{to}'"),
            Self::EdgesChanged {
                name,
                origin,
                field,
                added,
                removed,
            } => {
                write!(f, "package '{name}' ({origin}): {field} updated:")?;
                if !added.is_empty() {
                    write!(f, " +[{}]", added.join(", "))?;
                }
                if !removed.is_empty() {
                    write!(f, " -[{}]", removed.join(", "))?;
                }
                Ok(())
            }
        }
    }
}

/// Explicitly migrate a v1 [`Lockfile`] to [`LockfileV2`] against `workspace`,
/// returning both the migrated v2 lockfile and concrete resolution diffs.
pub fn migrate_v1_to_v2(
    v1: &Lockfile,
    workspace: &Path,
) -> Result<(LockfileV2, Vec<MigrationDiff>), String> {
    let (_, v2) = generate_v2(workspace)?;
    let mut diffs = vec![MigrationDiff::VersionUpgraded {
        from: v1.lock_version,
        to: v2.lock_version,
    }];

    let v1_by_key: BTreeMap<(&str, &str), &LockedPackage> = v1
        .packages
        .iter()
        .map(|p| ((p.name.as_str(), p.path.as_str()), p))
        .collect();
    let v2_by_key: BTreeMap<(&str, &str), &LockedPackageV2> = v2
        .packages
        .iter()
        .map(|p| ((p.name.as_str(), p.origin.as_str()), p))
        .collect();

    for (&key, p2) in &v2_by_key {
        match v1_by_key.get(&key) {
            None => {
                diffs.push(MigrationDiff::PackageAdded {
                    name: p2.name.clone(),
                    version: p2.version.clone(),
                    origin: p2.origin.clone(),
                    source_kind: p2.source_kind,
                });
            }
            Some(&p1) => {
                diffs.push(MigrationDiff::SourceClassified {
                    name: p2.name.clone(),
                    origin: p2.origin.clone(),
                    source_kind: p2.source_kind,
                });
                if !p2.source_kind.is_immutable() && !p1.checksum.is_empty() {
                    diffs.push(MigrationDiff::LocalChecksumMovedToBuildCache {
                        name: p2.name.clone(),
                        origin: p2.origin.clone(),
                        previous_v1_checksum: p1.checksum.clone(),
                    });
                }
                if p1.version != p2.version {
                    diffs.push(MigrationDiff::VersionChanged {
                        name: p2.name.clone(),
                        origin: p2.origin.clone(),
                        from: p1.version.clone(),
                        to: p2.version.clone(),
                    });
                }
                if p1.namespace != p2.namespace {
                    diffs.push(MigrationDiff::FieldChanged {
                        name: p2.name.clone(),
                        origin: p2.origin.clone(),
                        field: "namespace",
                        from: p1.namespace.clone(),
                        to: p2.namespace.clone(),
                    });
                }
                if p1.entry != p2.entry {
                    diffs.push(MigrationDiff::FieldChanged {
                        name: p2.name.clone(),
                        origin: p2.origin.clone(),
                        field: "entry",
                        from: p1.entry.clone(),
                        to: p2.entry.clone(),
                    });
                }
                let v1_rt_aliases = normalize_v1_edge_set(&p1.dependencies);
                let v2_rt_aliases = normalize_v2_edge_set(&p2.edges);
                if v1_rt_aliases != v2_rt_aliases {
                    let added: Vec<String> =
                        v2_rt_aliases.difference(&v1_rt_aliases).cloned().collect();
                    let removed: Vec<String> =
                        v1_rt_aliases.difference(&v2_rt_aliases).cloned().collect();
                    diffs.push(MigrationDiff::EdgesChanged {
                        name: p2.name.clone(),
                        origin: p2.origin.clone(),
                        field: "edges",
                        added,
                        removed,
                    });
                }
                let v1_dev_aliases = normalize_v1_edge_set(&p1.dev_dependencies);
                let v2_dev_aliases = normalize_v2_edge_set(&p2.dev_edges);
                if v1_dev_aliases != v2_dev_aliases {
                    let added: Vec<String> = v2_dev_aliases
                        .difference(&v1_dev_aliases)
                        .cloned()
                        .collect();
                    let removed: Vec<String> = v1_dev_aliases
                        .difference(&v2_dev_aliases)
                        .cloned()
                        .collect();
                    diffs.push(MigrationDiff::EdgesChanged {
                        name: p2.name.clone(),
                        origin: p2.origin.clone(),
                        field: "dev_edges",
                        added,
                        removed,
                    });
                }
            }
        }
    }

    for (&key, p1) in &v1_by_key {
        if !v2_by_key.contains_key(&key) {
            diffs.push(MigrationDiff::PackageRemoved {
                name: p1.name.clone(),
                version: p1.version.clone(),
                origin: p1.path.clone(),
            });
        }
    }

    Ok((v2, diffs))
}

fn normalize_v1_edge_set(edges: &[String]) -> BTreeSet<String> {
    let mut set = BTreeSet::new();
    for raw in edges {
        if let Some((alias, rest)) = raw.split_once(" = ") {
            if rest.trim() == "std (sysroot)" {
                set.insert(format!("{alias} -> std@sysroot (sysroot:std)"));
            } else if let Some((name_ver, origin_part)) = rest.split_once(" (") {
                let origin = origin_part.trim_end_matches(')');
                let mut parts = name_ver.split_whitespace();
                let name = parts.next().unwrap_or("");
                let ver = parts.next().unwrap_or("");
                set.insert(format!("{alias} -> {name}@{ver} ({origin})"));
            } else {
                set.insert(raw.clone());
            }
        } else {
            set.insert(raw.clone());
        }
    }
    set
}

fn normalize_v2_edge_set(edges: &[LockedEdge]) -> BTreeSet<String> {
    edges
        .iter()
        .map(|e| {
            format!(
                "{} -> {}@{} ({})",
                e.alias, e.target_name, e.target_version, e.target_origin
            )
        })
        .collect()
}

// ---------- Lock & Offline Policy Enforcement ----------

/// Execution policy governing `--locked` (forbids implicit lockfile rewrites)
/// and `--offline` (forbids network fetches). Cleanly combinable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LockPolicy {
    pub locked: bool,
    pub offline: bool,
}

impl LockPolicy {
    pub const fn new(locked: bool, offline: bool) -> Self {
        Self { locked, offline }
    }

    /// Guard any operation that would write or update `luna.lock`.
    pub fn ensure_lock_write_allowed(&self, lock_path: &Path) -> Result<(), String> {
        if self.locked {
            return Err(format!(
                "cannot modify lockfile '{}' while `--locked` is active; run without `--locked` to update luna.lock",
                lock_path.display()
            ));
        }
        Ok(())
    }

    /// Guard any operation that would perform a network fetch for an external source.
    pub fn ensure_network_allowed(&self, origin: &str) -> Result<(), String> {
        if self.offline {
            return Err(format!(
                "cannot fetch external source '{origin}' while `--offline` is active"
            ));
        }
        Ok(())
    }

    /// Validate that `workspace` satisfies `self.locked` and `self.offline`
    /// given a predicate checking whether an immutable external source `(origin, digest)`
    /// is already present in the local offline cache.
    pub fn verify_workspace_with_cache<F>(
        &self,
        workspace: &Path,
        has_cached_immutable: F,
    ) -> Result<Option<(PathBuf, u32, usize)>, String>
    where
        F: Fn(&str, &str) -> bool,
    {
        let manifest_path = resolve_manifest_entry(workspace)?;
        let lock_root = if let Some(umb) = discover_umbrella(&manifest_path)? {
            umb.root_dir
        } else {
            match parse_manifest_file(&manifest_path)? {
                LoadedManifest::Package(pkg) => pkg.root_dir,
                LoadedManifest::VirtualUmbrella { root_dir, .. } => root_dir,
            }
        };
        let lock_path = lock_root.join("luna.lock");
        if self.locked && !lock_path.is_file() {
            return Err(format!(
                "`--locked` requires an existing lockfile at '{}' (run `luna lock` first)",
                lock_path.display()
            ));
        }
        if !lock_path.is_file() {
            return Ok(None);
        }

        let parsed = read_any_lockfile(&lock_path)?;
        if let AnyLockfile::V2(ref v2) = parsed {
            for pkg in &v2.packages {
                if pkg.source_kind.is_immutable() {
                    let digest = pkg.immutable_digest.as_deref().ok_or_else(|| {
                        format!(
                            "immutable package '{}' ({}) is missing `immutable_digest`",
                            pkg.name, pkg.origin
                        )
                    })?;
                    if !has_cached_immutable(&pkg.origin, digest) {
                        self.ensure_network_allowed(&pkg.origin)?;
                    }
                }
            }
        }

        if self.locked {
            let verified = verify_lockfile_any(workspace)?;
            return Ok(Some(verified));
        }
        Ok(Some((
            lock_path,
            parsed.lock_version(),
            parsed.package_count(),
        )))
    }
}

// ---------- Distribution Snapshots (Proposal 0019 §7) ----------

/// Tool requirement frozen in a [`DistributionSnapshot`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolRequirement {
    pub name: String,
    pub version_stamp: String,
    pub required: bool,
}

/// Frozen integrity record for one package (local or immutable) in a [`DistributionSnapshot`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrozenPackageRecord {
    pub name: String,
    pub namespace: String,
    pub version: String,
    pub source_kind: LockSourceKind,
    pub origin: String,
    pub entry: String,
    pub content_sha256: String,
    pub file_digests: BTreeMap<String, String>,
}

/// Explicit release/distribution integrity snapshot freezing local + external
/// sources, tool requirements, and SHA-256 content evidence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DistributionSnapshot {
    pub snapshot_version: u32,
    pub workspace_name: Option<String>,
    pub lock_version: u32,
    pub packages: Vec<FrozenPackageRecord>,
    pub tools: Vec<ToolRequirement>,
    pub bundle_sha256: String,
}

/// Specific integrity mismatch detected by [`verify_distribution_snapshot`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SnapshotDrift {
    BundleIntegrityMismatch {
        expected: String,
        actual: String,
    },
    MissingPackage {
        name: String,
        origin: String,
    },
    ExtraPackage {
        name: String,
        origin: String,
    },
    PackageMetadataMismatch {
        name: String,
        origin: String,
        field: &'static str,
        expected: String,
        actual: String,
    },
    PackageChecksumMismatch {
        name: String,
        origin: String,
        expected: String,
        actual: String,
    },
    FileDigestMismatch {
        package: String,
        file: String,
        expected: String,
        actual: String,
    },
    MissingFile {
        package: String,
        file: String,
    },
    ExtraFile {
        package: String,
        file: String,
    },
    ToolRequirementMismatch {
        tool: String,
        expected: String,
        actual: String,
    },
}

impl fmt::Display for SnapshotDrift {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BundleIntegrityMismatch { expected, actual } => write!(
                f,
                "distribution snapshot bundle SHA-256 mismatch: expected '{expected}', computed '{actual}'"
            ),
            Self::MissingPackage { name, origin } => {
                write!(
                    f,
                    "snapshot package '{name}' ({origin}) missing from workspace"
                )
            }
            Self::ExtraPackage { name, origin } => {
                write!(f, "workspace contains unfrozen package '{name}' ({origin})")
            }
            Self::PackageMetadataMismatch {
                name,
                origin,
                field,
                expected,
                actual,
            } => write!(
                f,
                "package '{name}' ({origin}) {field} mismatch: snapshot has '{expected}', workspace has '{actual}'"
            ),
            Self::PackageChecksumMismatch {
                name,
                origin,
                expected,
                actual,
            } => write!(
                f,
                "package '{name}' ({origin}) content SHA-256 mismatch: snapshot has '{expected}', actual is '{actual}'"
            ),
            Self::FileDigestMismatch {
                package,
                file,
                expected,
                actual,
            } => write!(
                f,
                "file '{file}' in package '{package}' modified: snapshot has '{expected}', actual is '{actual}'"
            ),
            Self::MissingFile { package, file } => {
                write!(f, "frozen file '{file}' in package '{package}' is missing")
            }
            Self::ExtraFile { package, file } => {
                write!(
                    f,
                    "unfrozen extra file '{file}' added to package '{package}'"
                )
            }
            Self::ToolRequirementMismatch {
                tool,
                expected,
                actual,
            } => write!(
                f,
                "required tool '{tool}' version mismatch: snapshot requires '{expected}', observed '{actual}'"
            ),
        }
    }
}

/// Compute per-file SHA-256 digests (`package.fl`, owned `.fl` sources, and
/// embedded `@builtin.include_str`/`include_bytes` assets) for a package root.
pub fn compute_package_file_digests(pkg_root: &Path) -> Result<BTreeMap<String, String>, String> {
    let root = canonical_or_absolute(pkg_root);
    let mut digests = BTreeMap::new();

    let manifest_path = root.join("package.fl");
    if manifest_path.is_file() {
        let bytes = fs::read(&manifest_path).map_err(|e| {
            format!(
                "cannot read '{}' while creating snapshot: {e}",
                manifest_path.display()
            )
        })?;
        digests.insert("package.fl".to_owned(), sha256_prefixed(&bytes));
    }

    let mut fl_files: Vec<(String, PathBuf)> = Vec::new();
    collect_package_fl_files(&root, &root, &mut fl_files)?;
    fl_files.sort_by(|a, b| a.0.cmp(&b.0));

    let mut embedded_assets: BTreeMap<String, PathBuf> = BTreeMap::new();
    for (rel_path, full_path) in fl_files {
        let bytes = fs::read(&full_path).map_err(|e| {
            format!(
                "cannot read '{}' while creating snapshot: {e}",
                full_path.display()
            )
        })?;
        if let Ok(text) = std::str::from_utf8(&bytes) {
            collect_included_assets(&root, &full_path, text, &mut embedded_assets);
        }
        digests.insert(rel_path, sha256_prefixed(&bytes));
    }

    for (asset_rel, asset_full) in embedded_assets {
        let bytes = fs::read(&asset_full).map_err(|e| {
            format!(
                "cannot read embedded asset '{}' while creating snapshot: {e}",
                asset_full.display()
            )
        })?;
        digests.insert(asset_rel, sha256_prefixed(&bytes));
    }

    Ok(digests)
}

fn sha256_prefixed(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    format!("sha256:{}", hex_encode(&h.finalize()))
}

fn compute_snapshot_bundle_sha256(
    snapshot_version: u32,
    workspace_name: Option<&str>,
    lock_version: u32,
    packages: &[FrozenPackageRecord],
    tools: &[ToolRequirement],
) -> String {
    let mut h = Sha256::new();
    h.update(b"luna-dist-snapshot-v1\0");
    h.update_u32(snapshot_version);
    h.update_str(workspace_name.unwrap_or(""));
    h.update_u32(lock_version);
    h.update_u64(packages.len() as u64);
    for pkg in packages {
        h.update_str(&pkg.name);
        h.update_str(&pkg.namespace);
        h.update_str(&pkg.version);
        h.update_str(pkg.source_kind.as_str());
        h.update_str(&pkg.origin);
        h.update_str(&pkg.entry);
        h.update_str(&pkg.content_sha256);
        h.update_u64(pkg.file_digests.len() as u64);
        for (rel, digest) in &pkg.file_digests {
            h.update_str(rel);
            h.update_str(digest);
        }
    }
    h.update_u64(tools.len() as u64);
    for tool in tools {
        h.update_str(&tool.name);
        h.update_str(&tool.version_stamp);
        h.update_bool(tool.required);
    }
    format!("sha256:{}", hex_encode(&h.finalize()))
}

/// Create a deterministic [`DistributionSnapshot`] freezing all reachable local
/// packages, their file-level SHA-256 evidence, and declared tool requirements.
pub fn create_distribution_snapshot(
    workspace_path: &Path,
    mut tools: Vec<ToolRequirement>,
) -> Result<DistributionSnapshot, String> {
    let manifest_path = resolve_manifest_entry(workspace_path)?;
    let umbrella = discover_umbrella(&manifest_path)?;
    let (lock_root, workspace_name, v2) = if let Some(umb) = umbrella {
        let lock = generate_v2_for_umbrella(&umb)?;
        (umb.root_dir.clone(), umb.name.clone(), lock)
    } else {
        match parse_manifest_file(&manifest_path)? {
            LoadedManifest::Package(pkg) => {
                let root = pkg.root_dir.clone();
                let name = Some(pkg.name.clone());
                let lock = generate_v2_for_packages(&root, &[pkg], None)?;
                (root, name, lock)
            }
            LoadedManifest::VirtualUmbrella { manifest_path, .. } => {
                let umb = crate::pkg::manifest::load_umbrella_from_manifest(&manifest_path)?;
                let lock = generate_v2_for_umbrella(&umb)?;
                (umb.root_dir.clone(), umb.name.clone(), lock)
            }
        }
    };

    let mut frozen = Vec::with_capacity(v2.packages.len());
    for pkg in &v2.packages {
        let pkg_dir = if pkg.origin == "." {
            lock_root.clone()
        } else {
            lock_root.join(&pkg.origin)
        };
        let content_sha256 = if let Some(imm) = &pkg.immutable_digest {
            imm.clone()
        } else {
            compute_package_checksum(&pkg_dir)?
        };
        let file_digests = if pkg.source_kind.is_immutable() {
            BTreeMap::new()
        } else {
            compute_package_file_digests(&pkg_dir)?
        };
        frozen.push(FrozenPackageRecord {
            name: pkg.name.clone(),
            namespace: pkg.namespace.clone(),
            version: pkg.version.clone(),
            source_kind: pkg.source_kind,
            origin: pkg.origin.clone(),
            entry: pkg.entry.clone(),
            content_sha256,
            file_digests,
        });
    }
    frozen.sort_by(|a, b| {
        a.name
            .cmp(&b.name)
            .then_with(|| a.version.cmp(&b.version))
            .then_with(|| a.origin.cmp(&b.origin))
    });
    tools.sort_by(|a, b| {
        a.name
            .cmp(&b.name)
            .then_with(|| a.version_stamp.cmp(&b.version_stamp))
    });

    let bundle_sha256 = compute_snapshot_bundle_sha256(
        DISTRIBUTION_SNAPSHOT_VERSION,
        workspace_name.as_deref(),
        v2.lock_version,
        &frozen,
        &tools,
    );

    Ok(DistributionSnapshot {
        snapshot_version: DISTRIBUTION_SNAPSHOT_VERSION,
        workspace_name,
        lock_version: v2.lock_version,
        packages: frozen,
        tools,
        bundle_sha256,
    })
}

/// Verify `workspace_path` and `observed_tools` against a frozen [`DistributionSnapshot`].
pub fn verify_distribution_snapshot(
    workspace_path: &Path,
    snapshot: &DistributionSnapshot,
    observed_tools: &[ToolRequirement],
) -> Result<(), Vec<SnapshotDrift>> {
    let mut drifts = Vec::new();

    // 1. Self-consistency check of the snapshot bundle Merkle digest.
    let expected_bundle = compute_snapshot_bundle_sha256(
        snapshot.snapshot_version,
        snapshot.workspace_name.as_deref(),
        snapshot.lock_version,
        &snapshot.packages,
        &snapshot.tools,
    );
    if snapshot.bundle_sha256 != expected_bundle {
        drifts.push(SnapshotDrift::BundleIntegrityMismatch {
            expected: snapshot.bundle_sha256.clone(),
            actual: expected_bundle,
        });
    }

    // 2. Tool requirement verification.
    let observed_tool_map: BTreeMap<&str, &str> = observed_tools
        .iter()
        .map(|t| (t.name.as_str(), t.version_stamp.as_str()))
        .collect();
    for req in &snapshot.tools {
        if !req.required {
            continue;
        }
        match observed_tool_map.get(req.name.as_str()) {
            None => drifts.push(SnapshotDrift::ToolRequirementMismatch {
                tool: req.name.clone(),
                expected: req.version_stamp.clone(),
                actual: "<missing>".to_owned(),
            }),
            Some(&actual_stamp) if actual_stamp != req.version_stamp => {
                drifts.push(SnapshotDrift::ToolRequirementMismatch {
                    tool: req.name.clone(),
                    expected: req.version_stamp.clone(),
                    actual: actual_stamp.to_owned(),
                });
            }
            _ => {}
        }
    }

    // 3. Recompute live workspace snapshot and compare package + per-file SHA-256 digests.
    let live = match create_distribution_snapshot(workspace_path, Vec::new()) {
        Ok(s) => s,
        Err(err) => {
            drifts.push(SnapshotDrift::BundleIntegrityMismatch {
                expected: snapshot.bundle_sha256.clone(),
                actual: format!("<workspace error: {err}>"),
            });
            return Err(drifts);
        }
    };

    let snap_by_key: BTreeMap<(&str, &str), &FrozenPackageRecord> = snapshot
        .packages
        .iter()
        .map(|p| ((p.name.as_str(), p.origin.as_str()), p))
        .collect();
    let live_by_key: BTreeMap<(&str, &str), &FrozenPackageRecord> = live
        .packages
        .iter()
        .map(|p| ((p.name.as_str(), p.origin.as_str()), p))
        .collect();

    for (&key, expected_pkg) in &snap_by_key {
        let Some(&actual_pkg) = live_by_key.get(&key) else {
            drifts.push(SnapshotDrift::MissingPackage {
                name: expected_pkg.name.clone(),
                origin: expected_pkg.origin.clone(),
            });
            continue;
        };
        if expected_pkg.version != actual_pkg.version {
            drifts.push(SnapshotDrift::PackageMetadataMismatch {
                name: expected_pkg.name.clone(),
                origin: expected_pkg.origin.clone(),
                field: "version",
                expected: expected_pkg.version.clone(),
                actual: actual_pkg.version.clone(),
            });
        }
        if expected_pkg.namespace != actual_pkg.namespace {
            drifts.push(SnapshotDrift::PackageMetadataMismatch {
                name: expected_pkg.name.clone(),
                origin: expected_pkg.origin.clone(),
                field: "namespace",
                expected: expected_pkg.namespace.clone(),
                actual: actual_pkg.namespace.clone(),
            });
        }
        if expected_pkg.entry != actual_pkg.entry {
            drifts.push(SnapshotDrift::PackageMetadataMismatch {
                name: expected_pkg.name.clone(),
                origin: expected_pkg.origin.clone(),
                field: "entry",
                expected: expected_pkg.entry.clone(),
                actual: actual_pkg.entry.clone(),
            });
        }
        if expected_pkg.content_sha256 != actual_pkg.content_sha256 {
            drifts.push(SnapshotDrift::PackageChecksumMismatch {
                name: expected_pkg.name.clone(),
                origin: expected_pkg.origin.clone(),
                expected: expected_pkg.content_sha256.clone(),
                actual: actual_pkg.content_sha256.clone(),
            });
        }
        for (file, exp_hash) in &expected_pkg.file_digests {
            match actual_pkg.file_digests.get(file) {
                None => drifts.push(SnapshotDrift::MissingFile {
                    package: expected_pkg.name.clone(),
                    file: file.clone(),
                }),
                Some(act_hash) if act_hash != exp_hash => {
                    drifts.push(SnapshotDrift::FileDigestMismatch {
                        package: expected_pkg.name.clone(),
                        file: file.clone(),
                        expected: exp_hash.clone(),
                        actual: act_hash.clone(),
                    });
                }
                _ => {}
            }
        }
        for file in actual_pkg.file_digests.keys() {
            if !expected_pkg.file_digests.contains_key(file) {
                drifts.push(SnapshotDrift::ExtraFile {
                    package: expected_pkg.name.clone(),
                    file: file.clone(),
                });
            }
        }
    }

    for (&key, actual_pkg) in &live_by_key {
        if !snap_by_key.contains_key(&key) {
            drifts.push(SnapshotDrift::ExtraPackage {
                name: actual_pkg.name.clone(),
                origin: actual_pkg.origin.clone(),
            });
        }
    }

    if drifts.is_empty() {
        Ok(())
    } else {
        Err(drifts)
    }
}

impl DistributionSnapshot {
    pub fn to_json(&self) -> JsonValue {
        let packages = self.packages.iter().map(|p| {
            let file_entries: Vec<(String, JsonValue)> = p
                .file_digests
                .iter()
                .map(|(k, v)| (k.clone(), JsonValue::from(v.as_str())))
                .collect();
            JsonValue::object([
                ("name", JsonValue::from(p.name.as_str())),
                ("namespace", JsonValue::from(p.namespace.as_str())),
                ("version", JsonValue::from(p.version.as_str())),
                ("source_kind", JsonValue::from(p.source_kind.as_str())),
                ("origin", JsonValue::from(p.origin.as_str())),
                ("entry", JsonValue::from(p.entry.as_str())),
                ("content_sha256", JsonValue::from(p.content_sha256.as_str())),
                ("file_digests", JsonValue::Object(file_entries)),
            ])
        });
        let tools = self.tools.iter().map(|t| {
            JsonValue::object([
                ("name", JsonValue::from(t.name.as_str())),
                ("version_stamp", JsonValue::from(t.version_stamp.as_str())),
                ("required", JsonValue::from(t.required)),
            ])
        });
        JsonValue::object([
            ("snapshot_version", JsonValue::from(self.snapshot_version)),
            (
                "workspace_name",
                JsonValue::from(self.workspace_name.as_deref()),
            ),
            ("lock_version", JsonValue::from(self.lock_version)),
            (
                "bundle_sha256",
                JsonValue::from(self.bundle_sha256.as_str()),
            ),
            ("packages", JsonValue::array(packages)),
            ("tools", JsonValue::array(tools)),
        ])
    }

    pub fn to_json_string(&self) -> String {
        self.to_json().to_json_string()
    }

    pub fn from_json_str(raw: &str) -> Result<Self, String> {
        let val = JsonValue::parse(raw)
            .map_err(|e| format!("invalid distribution snapshot JSON: {e}"))?;
        let snapshot_version = val
            .get_u32("snapshot_version")
            .ok_or("distribution snapshot missing `snapshot_version`")?;
        if snapshot_version != DISTRIBUTION_SNAPSHOT_VERSION {
            return Err(format!(
                "unsupported distribution snapshot version {snapshot_version} (expected {DISTRIBUTION_SNAPSHOT_VERSION})"
            ));
        }
        let workspace_name = val
            .get("workspace_name")
            .and_then(|v| v.as_str())
            .map(str::to_owned);
        let lock_version = val
            .get_u32("lock_version")
            .ok_or("distribution snapshot missing `lock_version`")?;
        let bundle_sha256 = val
            .get_str("bundle_sha256")
            .ok_or("distribution snapshot missing `bundle_sha256`")?
            .to_owned();

        let pkg_arr = val
            .get_array("packages")
            .ok_or("distribution snapshot missing `packages` array")?;
        let mut packages = Vec::with_capacity(pkg_arr.len());
        for p in pkg_arr {
            let mut file_digests = BTreeMap::new();
            if let Some(obj) = p.get("file_digests").and_then(|v| v.as_object()) {
                for (k, v) in obj {
                    let s = v
                        .as_str()
                        .ok_or_else(|| format!("file_digests.{k} must be a string"))?;
                    file_digests.insert(k.clone(), s.to_owned());
                }
            }
            packages.push(FrozenPackageRecord {
                name: p
                    .get_str("name")
                    .ok_or("package missing `name`")?
                    .to_owned(),
                namespace: p.get_str("namespace").unwrap_or("").to_owned(),
                version: p
                    .get_str("version")
                    .ok_or("package missing `version`")?
                    .to_owned(),
                source_kind: LockSourceKind::parse(
                    p.get_str("source_kind")
                        .ok_or("package missing `source_kind`")?,
                )?,
                origin: p
                    .get_str("origin")
                    .ok_or("package missing `origin`")?
                    .to_owned(),
                entry: p
                    .get_str("entry")
                    .ok_or("package missing `entry`")?
                    .to_owned(),
                content_sha256: p
                    .get_str("content_sha256")
                    .ok_or("package missing `content_sha256`")?
                    .to_owned(),
                file_digests,
            });
        }

        let tool_arr = val
            .get_array("tools")
            .ok_or("distribution snapshot missing `tools` array")?;
        let mut tools = Vec::with_capacity(tool_arr.len());
        for t in tool_arr {
            tools.push(ToolRequirement {
                name: t.get_str("name").ok_or("tool missing `name`")?.to_owned(),
                version_stamp: t
                    .get_str("version_stamp")
                    .ok_or("tool missing `version_stamp`")?
                    .to_owned(),
                required: t.get_bool("required").unwrap_or(true),
            });
        }

        Ok(Self {
            snapshot_version,
            workspace_name,
            lock_version,
            packages,
            tools,
            bundle_sha256,
        })
    }

    pub fn write(&self, path: &Path) -> Result<(), String> {
        let json = self.to_json_string();
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        fs::create_dir_all(parent).map_err(|e| {
            format!(
                "cannot create snapshot directory '{}': {e}",
                parent.display()
            )
        })?;
        let tmp = parent.join(format!(".luna-dist-snap-{}.tmp", std::process::id()));
        fs::write(&tmp, json.as_bytes())
            .map_err(|e| format!("cannot write temporary snapshot '{}': {e}", tmp.display()))?;
        fs::rename(&tmp, path).map_err(|e| {
            let _ = fs::remove_file(&tmp);
            format!("cannot publish snapshot '{}': {e}", path.display())
        })
    }

    pub fn read(path: &Path) -> Result<Self, String> {
        let raw = fs::read_to_string(path).map_err(|e| {
            format!(
                "cannot read distribution snapshot '{}': {e}",
                path.display()
            )
        })?;
        Self::from_json_str(&raw)
    }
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

    #[test]
    fn lockfile_v2_migration_policy_and_distribution_snapshot() {
        let dir = scratch_dir("v2-migrate-snap");
        fs::create_dir_all(dir.join("lib_a/src")).unwrap();
        fs::create_dir_all(dir.join("app_b/src")).unwrap();
        fs::write(
            dir.join("umbrella.fl"),
            r#"
pub const UMBRELLA = {
    name: "p19_ws",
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

        // Generate v1 lockfile and migrate explicitly to v2.
        let (lock_path, v1) = generate(&dir).unwrap();
        v1.write(&lock_path).unwrap();
        let (v2, diffs) = migrate_v1_to_v2(&v1, &dir).unwrap();
        assert_eq!(v2.lock_version, LOCK_VERSION_V2);
        assert!(
            diffs
                .iter()
                .any(|d| matches!(d, MigrationDiff::VersionUpgraded { from: 1, to: 2 }))
        );
        assert!(diffs.iter().any(|d| matches!(d, MigrationDiff::LocalChecksumMovedToBuildCache { name, .. } if name == "lib_a")));

        v2.write(&lock_path).unwrap();
        let parsed = LockfileV2::read(&lock_path).unwrap();
        assert_eq!(parsed, v2);

        // Local mutable source edit does NOT break lockfile v2!
        fs::write(
            dir.join("lib_a/src/lib.fl"),
            "pub fn a() -> bool { false }\n",
        )
        .unwrap();
        assert!(verify_lockfile_v2(&dir).is_ok());

        // Distribution snapshot DOES catch the local edit when created beforehand!
        let tools = vec![ToolRequirement {
            name: "cc".into(),
            version_stamp: "gcc-14".into(),
            required: true,
        }];
        let snap = create_distribution_snapshot(&dir, tools.clone()).unwrap();
        let snap_json = snap.to_json_string();
        let snap_roundtrip = DistributionSnapshot::from_json_str(&snap_json).unwrap();
        assert_eq!(snap, snap_roundtrip);
        assert!(verify_distribution_snapshot(&dir, &snap, &tools).is_ok());

        fs::write(
            dir.join("lib_a/src/lib.fl"),
            "pub fn a() -> bool { true }\n",
        )
        .unwrap();
        let drifts = verify_distribution_snapshot(&dir, &snap, &tools).unwrap_err();
        assert!(
            drifts.iter().any(|d| matches!(d, SnapshotDrift::FileDigestMismatch { package, file, .. } if package == "lib_a" && file == "src/lib.fl")),
            "expected FileDigestMismatch, got {drifts:?}"
        );

        // Manifest/version edit IS caught by lockfile v2!
        fs::write(
            dir.join("lib_a/package.fl"),
            r#"
pub const PACKAGE = {
    namespace: "demo",
    name: "lib_a",
    version: "0.1.5",
    dependencies: {},
}
"#,
        )
        .unwrap();
        let v2_err = verify_lockfile_v2(&dir).unwrap_err();
        assert!(
            v2_err.contains("version drift") && v2_err.contains("edges changed"),
            "{v2_err}"
        );

        // LockPolicy --locked + --offline enforcement.
        let policy = LockPolicy::new(true, true);
        assert!(policy.ensure_lock_write_allowed(&lock_path).is_err());
        assert!(
            policy
                .ensure_network_allowed("https://registry.example/pkg")
                .is_err()
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
