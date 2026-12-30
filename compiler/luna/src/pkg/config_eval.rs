//! Proposal 0019 Stage A/B — Real Flurry Frontend + Comptime Configuration Evaluator
//! and Persistent Configuration Evaluation Cache.
//!
//! Architecture:
//! 1. **Discovery with Observation Recording**: discovers `package.fl` / `umbrella.fl`
//!    and local configuration helper modules while recording selected files (+ SHA-256),
//!    absent probes, scanned directories, observed env vars, and `build.*` observations.
//!    Application `src/` files never enter the configuration module tree.
//! 2. **5-Base-Package Isolated Bootstrap**: mounts ONLY the 5 implicit base packages
//!    (`attrs`, `verification`, `builtin`, `meta`, `build`; NO `std`!) into a fresh,
//!    isolated `Fcu` with read-only host/requested `target` & `mode` inputs and
//!    `config_eval_mode = true` (forbidding cyclic `build.package_metadata(...)` reads).
//! 3. **Single Real Evaluator**: evaluates `pub const PACKAGE` / `pub const UMBRELLA`
//!    through the real Stage-0 frontend (`fcu_elab`) & `comptime_vm`, supporting
//!    ordinary `pure comptime fn`, control flow, `build.util`, typed `build.package.*`
//!    declarations, `build.tasks.{BuildDag, TaskSpec, TaskAction}`, and legacy `{ ... }`
//!    objects via `build.package.{from_legacy_package_v1, from_legacy_umbrella_v1}`.
//! 4. **Recursive Resolution & Contract Enforcement**: validates provider `FeatureParam`
//!    contracts (reporting both requesting and provider paths), detects conflicting
//!    provider parameters across paths (reporting both paths), detects configuration
//!    cycles with full source paths, and rejects missing explicit deps / forbidden `tier`
//!    / implicit builtin deps.
//! 5. **Configuration Evaluation Cache with Early Cutoff**: caches normalized configs
//!    plus their observed read sets atomically; if helper implementation changes without
//!    changing the normalized configuration digest, updates observations and stops
//!    downstream propagation.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use fcu::{
    BuildFeatureValue, BuildInstance, BuildInstanceTable, BuildIntKind, BuildObservation, Fcu,
    FcuTargetSpec, PerThread, ThreadId, canonical_type_key_of_term_basic,
    decode_build_observations, encode_build_observations, revalidate_build_observations,
};
use fcu_elab::flimg_codec::FLIMG_COMPILER_ABI_HASH;
use flurry_hash::Sha256;
use pkg_manifest::manifest::{
    IMPLICIT_BUILTIN_PACKAGES, TargetSelection, canonical_or_absolute, find_nearest_manifest,
    is_umbrella_manifest_candidate, normalize_lexical_path,
};
use semantic_pool::{DeclId, SymId, TermData, TermId};

use crate::fcu_driver::{
    ConfigBootstrap, ConfigEvalSession, prepare_config_eval_session, release_session_bodies,
};

pub const CONFIG_CACHE_FORMAT_VERSION: u32 = 2;

static CONFIG_TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

// ── Public Configuration Request & Result Types ─────────────────────────────

#[derive(Clone, Debug)]
pub struct ConfigEvalOptions {
    pub sysroot: PathBuf,
    pub cache_dir: PathBuf,
    pub jobs: usize,
    pub requested_target: FcuTargetSpec,
    pub requested_mode: String,
    pub include_dev_dependencies: bool,
    pub target_selection: TargetSelection,
}

impl ConfigEvalOptions {
    pub fn new(sysroot: PathBuf, cache_dir: PathBuf) -> Self {
        Self {
            sysroot,
            cache_dir,
            jobs: 2,
            requested_target: FcuTargetSpec::host(),
            requested_mode: "debug".to_string(),
            include_dev_dependencies: false,
            target_selection: TargetSelection::Default,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ConfigDiscoveryTrace {
    pub selected_files: Vec<(PathBuf, [u8; 32])>,
    pub absent_probes: Vec<PathBuf>,
    pub scanned_dirs: Vec<(PathBuf, Vec<String>)>,
    pub observed_env: Vec<(String, Option<String>)>,
    pub build_observations: Vec<BuildObservation>,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ConfigSource {
    Path(String),
    Member(String),
    Sysroot(String),
    Locked { locator: String, digest: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EvaluatedDependency {
    pub alias: String,
    pub source: ConfigSource,
    pub package: Option<String>,
    pub namespace: Option<String>,
    pub version: Option<String>,
    pub optional: bool,
    pub features: Vec<(Option<String>, BuildFeatureValue)>,
    pub default_features: Option<bool>,
    pub legacy_features: Vec<String>,
}

impl EvaluatedDependency {
    pub fn target_package_name(&self) -> &str {
        self.package.as_deref().unwrap_or(&self.alias)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EvaluatedNamedTarget {
    pub name: String,
    pub entry: String,
    pub kind: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EvaluatedFeatureParam {
    pub name: String,
    pub value_type: String,
    pub required: bool,
    pub min_i64: Option<i64>,
    pub max_i64: Option<i64>,
    pub allowed_symbols: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EvaluatedTaskAction {
    None,
    ShellCommand {
        program: String,
        args: Vec<String>,
        cwd: Option<String>,
    },
    CopyArtifact {
        src: String,
        dst: String,
    },
    GenerateSource {
        module_path: Vec<String>,
        out_path: String,
        content: String,
    },
    PrepareMacro {
        entry_path: String,
    },
    CompileTarget,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EvaluatedTaskSpec {
    pub id: String,
    pub kind: String,
    pub owner_package: String,
    pub depends_on: Vec<String>,
    pub declared_inputs: Vec<String>,
    pub expected_outputs: Vec<String>,
    pub declared_outputs: Vec<String>,
    pub action: EvaluatedTaskAction,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EvaluatedPackageConfig {
    pub manifest_path: PathBuf,
    pub root_dir: PathBuf,
    pub name: String,
    pub version: Option<String>,
    pub namespace: Option<String>,
    pub kind: String,
    pub entry: Option<String>,
    pub resolved_entry: String,
    pub targets: Vec<EvaluatedNamedTarget>,
    pub examples: Vec<EvaluatedNamedTarget>,
    pub dependencies: Vec<EvaluatedDependency>,
    pub dev_dependencies: Vec<EvaluatedDependency>,
    pub feature_params: Vec<EvaluatedFeatureParam>,
    pub default_features: Vec<String>,
    pub description: Option<String>,
    pub license: Option<String>,
    pub authors: Vec<String>,
    pub implicit_prelude: Option<bool>,
    pub build_mode: Option<String>,
    pub opt_level: Option<u8>,
    pub tasks: Vec<EvaluatedTaskSpec>,
    pub extra: Vec<(Option<String>, BuildFeatureValue)>,
    pub used_legacy_adapter: bool,
    /// Digest of semantic compilation inputs (explicitly excludes `extra`).
    pub semantic_config_digest: [u8; 32],
    /// Digest of full normalized configuration (includes `semantic_config_digest` + `extra`).
    pub normalized_config_digest: [u8; 32],
    pub trace: ConfigDiscoveryTrace,
    pub cache_hit: bool,
    pub output_unchanged_from_cache: bool,
}

impl EvaluatedPackageConfig {
    pub fn entry_path(&self) -> PathBuf {
        self.root_dir.join(&self.resolved_entry)
    }

    pub fn resolve_target(&self, sel: &TargetSelection) -> Result<(PathBuf, String), String> {
        match sel {
            TargetSelection::Default => {
                let p = self.entry_path();
                if !p.is_file() {
                    return Err(format!(
                        "package '{}' entry '{}' does not exist (from '{}')",
                        self.name,
                        p.display(),
                        self.manifest_path.display()
                    ));
                }
                Ok((p, self.name.clone()))
            }
            TargetSelection::Bin(bin_name) => {
                for t in &self.targets {
                    if t.name == *bin_name {
                        let p = self.root_dir.join(&t.entry);
                        if !p.is_file() {
                            return Err(format!(
                                "package '{}' target '{}' ('{}') does not exist",
                                self.name,
                                bin_name,
                                p.display()
                            ));
                        }
                        return Ok((p, t.name.clone()));
                    }
                }
                Err(format!(
                    "package '{}' has no target named '{}' (from '{}')",
                    self.name,
                    bin_name,
                    self.manifest_path.display()
                ))
            }
            TargetSelection::Example(ex_name) => {
                for ex in &self.examples {
                    if ex.name == *ex_name {
                        let p = self.root_dir.join(&ex.entry);
                        if !p.is_file() {
                            return Err(format!(
                                "package '{}' example '{}' ('{}') does not exist",
                                self.name,
                                ex_name,
                                p.display()
                            ));
                        }
                        return Ok((p, ex.name.clone()));
                    }
                }
                Err(format!(
                    "package '{}' has no example named '{}' (from '{}')",
                    self.name,
                    ex_name,
                    self.manifest_path.display()
                ))
            }
            TargetSelection::DefaultBinary => {
                if self.kind == "binary_app" {
                    let p = self.entry_path();
                    if p.is_file() {
                        return Ok((p, self.name.clone()));
                    }
                }
                if self.targets.len() == 1 {
                    let t = &self.targets[0];
                    let p = self.root_dir.join(&t.entry);
                    if p.is_file() {
                        return Ok((p, t.name.clone()));
                    }
                }
                let main_path = self.root_dir.join("src").join("main.fl");
                if main_path.is_file() {
                    return Ok((main_path, self.name.clone()));
                }
                Err(format!(
                    "package '{}' has no binary target (from '{}')",
                    self.name,
                    self.manifest_path.display()
                ))
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EvaluatedUmbrellaConfig {
    pub manifest_path: PathBuf,
    pub root_dir: PathBuf,
    pub name: Option<String>,
    pub members: Vec<String>,
    pub exclude: Vec<String>,
    pub default_members: Vec<String>,
    pub dependencies: Vec<EvaluatedDependency>,
    pub extra: Vec<(Option<String>, BuildFeatureValue)>,
    pub used_legacy_adapter: bool,
    pub normalized_config_digest: [u8; 32],
    pub trace: ConfigDiscoveryTrace,
    pub cache_hit: bool,
    pub output_unchanged_from_cache: bool,
}

#[derive(Clone, Debug)]
pub struct EvaluatedProjectNode {
    pub resolution_id: u32,
    pub pkg_semantic_id: u64,
    pub config: EvaluatedPackageConfig,
    pub entry_path: PathBuf,
    /// Validated accepted parameters passed to this provider instance.
    pub accepted_features: Vec<(Option<String>, BuildFeatureValue)>,
    /// Direct dependency edges from this package: `alias -> provider resolution_id` (or `None` for sysroot `std`).
    pub direct_deps: BTreeMap<String, ResolvedDepTarget>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResolvedDepTarget {
    LocalNode(u32),
    Sysroot(String),
}

#[derive(Clone, Debug)]
pub struct EvaluatedProjectGraph {
    pub primary_resolution_id: u32,
    /// Topological order: dependencies before consumers, primary package last.
    pub nodes: Vec<EvaluatedProjectNode>,
    pub umbrella: Option<EvaluatedUmbrellaConfig>,
    pub config_evaluations: usize,
    pub config_cache_hits: usize,
    pub config_early_cutoffs: usize,
}

impl EvaluatedProjectGraph {
    pub fn primary_node(&self) -> &EvaluatedProjectNode {
        self.nodes
            .iter()
            .find(|n| n.resolution_id == self.primary_resolution_id)
            .expect("primary node present")
    }
}

// ── Single Manifest Evaluation (Real Stage-0 Frontend + ComptimeVm + Cache) ─

fn sha256_file(path: &Path) -> Result<([u8; 32], String), String> {
    let text = fs::read_to_string(path)
        .map_err(|e| format!("cannot read manifest '{}': {e}", path.display()))?;
    let digest = Sha256::digest(text.as_bytes());
    Ok((digest, text))
}

fn scan_dir_sorted(dir: &Path) -> Result<Vec<String>, String> {
    let mut names = Vec::new();
    let rd =
        fs::read_dir(dir).map_err(|e| format!("cannot read directory '{}': {e}", dir.display()))?;
    for ent in rd {
        let ent = ent.map_err(|e| format!("error reading dir '{}': {e}", dir.display()))?;
        names.push(ent.file_name().to_string_lossy().into_owned());
    }
    names.sort();
    Ok(names)
}

/// Discover optional top-level `mod <ident>;` helper files declared inside `manifest_text`
/// beside `manifest_path` (explicitly excluding `src/`).
fn discover_config_helper_files(
    manifest_path: &Path,
    manifest_text: &str,
    trace: &mut ConfigDiscoveryTrace,
) -> Result<Vec<(PathBuf, PathBuf, String)>, String> {
    let root_dir = manifest_path.parent().unwrap_or_else(|| Path::new("."));
    let mut helpers = Vec::new();
    let mut seen = BTreeSet::new();

    for line in manifest_text.lines() {
        let trimmed = line.trim();
        let rest = if let Some(r) = trimmed.strip_prefix("pub mod ") {
            r
        } else if let Some(r) = trimmed.strip_prefix("mod ") {
            r
        } else {
            continue;
        };
        if let Some(semi) = rest.strip_suffix(';') {
            let mod_name = semi.trim();
            if mod_name.is_empty()
                || mod_name == "src"
                || !mod_name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_')
            {
                continue;
            }
            if !seen.insert(mod_name.to_string()) {
                continue;
            }
            let direct = root_dir.join(format!("{mod_name}.fl"));
            let nested = root_dir.join(mod_name).join("mod.fl");
            if direct.is_file() {
                let (sha, txt) = sha256_file(&direct)?;
                trace.selected_files.push((direct.clone(), sha));
                helpers.push((PathBuf::from(format!("{mod_name}.fl")), direct, txt));
            } else {
                trace.absent_probes.push(direct);
                if nested.is_file() {
                    let (sha, txt) = sha256_file(&nested)?;
                    trace.selected_files.push((nested.clone(), sha));
                    helpers.push((PathBuf::from(format!("{mod_name}/mod.fl")), nested, txt));
                } else {
                    trace.absent_probes.push(nested);
                }
            }
        }
    }
    Ok(helpers)
}

/// Evaluate a single `package.fl` manifest through the real Stage-0 frontend & `comptime_vm`,
/// consulting and updating the persistent Configuration Evaluation Cache.
pub fn evaluate_package_manifest(
    manifest_path: &Path,
    options: &ConfigEvalOptions,
) -> Result<EvaluatedPackageConfig, String> {
    evaluate_package_in_project(manifest_path, options, &ConfigBootstrap::default())
}

fn evaluate_package_in_project(
    manifest_path: &Path,
    options: &ConfigEvalOptions,
    bootstrap: &ConfigBootstrap,
) -> Result<EvaluatedPackageConfig, String> {
    let abs_manifest = canonical_or_absolute(manifest_path);
    if !abs_manifest.is_file() {
        return Err(format!(
            "package manifest '{}' does not exist",
            abs_manifest.display()
        ));
    }
    let root_dir = abs_manifest
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf();

    let cfg_pkg_sem_id = config_eval_pkg_semantic_id(&abs_manifest);
    let cache_path = config_cache_file_path(&options.cache_dir, &abs_manifest, "package");
    let mut previous_digest: Option<[u8; 32]> = None;

    if let Some(cached) = load_cached_package_config(&cache_path) {
        if revalidate_config_trace(&cached.trace, cfg_pkg_sem_id, options) {
            let mut hit = cached;
            hit.cache_hit = true;
            hit.output_unchanged_from_cache = false;
            return Ok(hit);
        }
        previous_digest = Some(cached.normalized_config_digest);
    }

    let mut trace = ConfigDiscoveryTrace::default();
    let (manifest_sha, manifest_text) = sha256_file(&abs_manifest)?;
    trace
        .selected_files
        .push((abs_manifest.clone(), manifest_sha));
    if let Ok(entries) = scan_dir_sorted(&root_dir) {
        trace.scanned_dirs.push((root_dir.clone(), entries));
    }
    let helpers = discover_config_helper_files(&abs_manifest, &manifest_text, &mut trace)?;

    let mut config_files = Vec::with_capacity(1 + helpers.len());
    config_files.push((
        PathBuf::from("package.fl"),
        abs_manifest.clone(),
        manifest_text,
    ));
    config_files.extend(helpers);

    let req_instance = BuildInstance::default_from_target(
        cfg_pkg_sem_id,
        "__flurry_config",
        options.requested_mode.clone(),
        options.requested_target.clone(),
    );

    let sess = prepare_config_eval_session(
        bootstrap,
        &abs_manifest,
        config_files,
        &options.sysroot,
        &options.cache_dir,
        options.jobs,
        &options.requested_target,
        req_instance,
    )?;

    let res = extract_and_validate_package_from_session(&sess, &abs_manifest, &root_dir);
    let build_obs = sess
        .fcu
        .build_observations
        .observations_for_pkg(sess.config_pkg_id);
    release_session_bodies(&sess.fcu);

    let mut cfg = res?;
    trace.build_observations = build_obs;
    cfg.trace = trace;
    compute_package_config_digests(&mut cfg);
    cfg.cache_hit = false;
    cfg.output_unchanged_from_cache = previous_digest == Some(cfg.normalized_config_digest);

    // Publish updated configuration cache atomically ONLY on verified success.
    let _ = save_cached_package_config(&cache_path, &cfg);
    Ok(cfg)
}

/// Evaluate a single `umbrella.fl` (or root `package.fl` exporting `pub const UMBRELLA`)
/// through the real Stage-0 frontend & `comptime_vm`, with persistent cache support.
pub fn evaluate_umbrella_manifest(
    manifest_path: &Path,
    options: &ConfigEvalOptions,
) -> Result<EvaluatedUmbrellaConfig, String> {
    evaluate_umbrella_in_project(manifest_path, options, &ConfigBootstrap::default())
}

fn evaluate_umbrella_in_project(
    manifest_path: &Path,
    options: &ConfigEvalOptions,
    bootstrap: &ConfigBootstrap,
) -> Result<EvaluatedUmbrellaConfig, String> {
    let abs_manifest = canonical_or_absolute(manifest_path);
    if !abs_manifest.is_file() {
        return Err(format!(
            "umbrella manifest '{}' does not exist",
            abs_manifest.display()
        ));
    }
    let root_dir = abs_manifest
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf();

    let cfg_pkg_sem_id = config_eval_pkg_semantic_id(&abs_manifest);
    let cache_path = config_cache_file_path(&options.cache_dir, &abs_manifest, "umbrella");
    let mut previous_digest: Option<[u8; 32]> = None;

    if let Some(cached) = load_cached_umbrella_config(&cache_path) {
        if revalidate_config_trace(&cached.trace, cfg_pkg_sem_id, options) {
            let mut hit = cached;
            hit.cache_hit = true;
            hit.output_unchanged_from_cache = false;
            return Ok(hit);
        }
        previous_digest = Some(cached.normalized_config_digest);
    }

    let mut trace = ConfigDiscoveryTrace::default();
    let (manifest_sha, manifest_text) = sha256_file(&abs_manifest)?;
    trace
        .selected_files
        .push((abs_manifest.clone(), manifest_sha));
    if let Ok(entries) = scan_dir_sorted(&root_dir) {
        trace.scanned_dirs.push((root_dir.clone(), entries));
    }
    let helpers = discover_config_helper_files(&abs_manifest, &manifest_text, &mut trace)?;

    let root_rel = abs_manifest
        .file_name()
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("umbrella.fl"));
    let mut config_files = Vec::with_capacity(1 + helpers.len());
    config_files.push((root_rel, abs_manifest.clone(), manifest_text));
    config_files.extend(helpers);

    let req_instance = BuildInstance::default_from_target(
        cfg_pkg_sem_id,
        "__flurry_config",
        options.requested_mode.clone(),
        options.requested_target.clone(),
    );

    let sess = prepare_config_eval_session(
        bootstrap,
        &abs_manifest,
        config_files,
        &options.sysroot,
        &options.cache_dir,
        options.jobs,
        &options.requested_target,
        req_instance,
    )?;

    let res = extract_and_validate_umbrella_from_session(&sess, &abs_manifest, &root_dir);
    let build_obs = sess
        .fcu
        .build_observations
        .observations_for_pkg(sess.config_pkg_id);
    release_session_bodies(&sess.fcu);

    let mut umb = res?;
    trace.build_observations = build_obs;
    umb.trace = trace;
    umb.normalized_config_digest = compute_umbrella_config_digest(&umb);
    umb.cache_hit = false;
    umb.output_unchanged_from_cache = previous_digest == Some(umb.normalized_config_digest);

    let _ = save_cached_umbrella_config(&cache_path, &umb);
    Ok(umb)
}

/// Evaluate a full project graph starting from an input file, directory, or `package.fl`:
/// discovers enclosing umbrella, recursively resolves all explicit dependencies, checks
/// cycles with full source paths, validates provider `FeatureParam` contracts, and rejects
/// conflicting parameter requests across paths (reporting both requesting paths).
pub fn evaluate_project_config_for_input(
    input: &Path,
    options: &ConfigEvalOptions,
) -> Result<Option<EvaluatedProjectGraph>, String> {
    let manifest_path = if input.is_file()
        && input
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n == "package.fl" || n == "umbrella.fl")
    {
        canonical_or_absolute(input)
    } else if input.is_dir() {
        let pkg = input.join("package.fl");
        if pkg.is_file() {
            canonical_or_absolute(&pkg)
        } else {
            return Ok(None);
        }
    } else {
        let start_dir = input.parent().unwrap_or_else(|| Path::new("."));
        match find_nearest_manifest(start_dir) {
            Some(p) if p.file_name().and_then(|n| n.to_str()) == Some("package.fl") => {
                canonical_or_absolute(&p)
            }
            _ => return Ok(None),
        }
    };

    evaluate_project_config(&manifest_path, options).map(Some)
}

pub fn evaluate_project_config(
    primary_manifest: &Path,
    options: &ConfigEvalOptions,
) -> Result<EvaluatedProjectGraph, String> {
    let abs_primary = canonical_or_absolute(primary_manifest);
    let mut config_evaluations = 0usize;
    let mut config_cache_hits = 0usize;
    let mut config_early_cutoffs = 0usize;

    // Optional enclosing umbrella discovery (recording absent probes cleanly).
    let bootstrap = ConfigBootstrap::default();
    let umbrella = discover_enclosing_umbrella(&abs_primary, options, &bootstrap)?;
    if let Some(ref umb) = umbrella {
        if umb.cache_hit {
            config_cache_hits += 1;
        } else {
            config_evaluations += 1;
            if umb.output_unchanged_from_cache {
                config_early_cutoffs += 1;
            }
        }
    }

    let mut account_pkg = |cfg: &EvaluatedPackageConfig| {
        if cfg.cache_hit {
            config_cache_hits += 1;
        } else {
            config_evaluations += 1;
            if cfg.output_unchanged_from_cache {
                config_early_cutoffs += 1;
            }
        }
    };

    fn wildcard_match(pattern: &str, text: &str) -> bool {
        let p: Vec<char> = pattern.chars().collect();
        let t: Vec<char> = text.chars().collect();
        let (mut pi, mut ti) = (0usize, 0usize);
        let (mut star, mut match_ti) = (None, 0usize);
        while ti < t.len() {
            if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
                pi += 1;
                ti += 1;
            } else if pi < p.len() && p[pi] == '*' {
                star = Some(pi);
                pi += 1;
                match_ti = ti;
            } else if let Some(s) = star {
                pi = s + 1;
                match_ti += 1;
                ti = match_ti;
            } else {
                return false;
            }
        }
        while pi < p.len() && p[pi] == '*' {
            pi += 1;
        }
        pi == p.len()
    }

    fn expand_umbrella_pattern(root_dir: &Path, pattern: &str) -> Vec<PathBuf> {
        let cleaned = pattern.trim();
        if cleaned.is_empty() {
            return Vec::new();
        }
        if cleaned == "." {
            return vec![root_dir.to_path_buf()];
        }
        let segments: Vec<&str> = cleaned
            .split('/')
            .filter(|s| !s.is_empty() && *s != ".")
            .collect();
        if segments.is_empty() {
            return vec![root_dir.to_path_buf()];
        }
        let mut current = vec![root_dir.to_path_buf()];
        for seg in segments {
            let mut next = Vec::new();
            if seg.contains('*') || seg.contains('?') {
                for dir in &current {
                    let Ok(entries) = fs::read_dir(dir) else {
                        continue;
                    };
                    let mut children: Vec<(String, PathBuf)> = Vec::new();
                    for entry in entries.flatten() {
                        let path = entry.path();
                        if !path.is_dir() {
                            continue;
                        }
                        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                            continue;
                        };
                        if name == "target" || name == ".git" || name.starts_with('.') {
                            continue;
                        }
                        if wildcard_match(seg, &name) {
                            children.push((name, path));
                        }
                    }
                    children.sort_by(|a, b| a.0.cmp(&b.0));
                    next.extend(children.into_iter().map(|(_, p)| p));
                }
            } else {
                for dir in &current {
                    let candidate = normalize_lexical_path(&dir.join(seg));
                    if candidate.is_dir() {
                        next.push(candidate);
                    }
                }
            }
            current = next;
        }
        current
    }

    // Build member name -> manifest path map if inside an umbrella (expanding globs,
    // respecting `exclude`, and honoring umbrella shared `dependencies`).
    let mut evaluated_members = BTreeMap::new();
    let mut member_manifests: BTreeMap<String, PathBuf> = BTreeMap::new();
    if let Some(ref umb) = umbrella {
        let mut excluded_dirs: BTreeSet<PathBuf> = BTreeSet::new();
        for excl in &umb.exclude {
            for dir in expand_umbrella_pattern(&umb.root_dir, excl) {
                excluded_dirs.insert(canonical_or_absolute(&dir));
            }
        }
        let mut seen_dirs: BTreeSet<PathBuf> = BTreeSet::new();
        for member in &umb.members {
            for member_dir in expand_umbrella_pattern(&umb.root_dir, member) {
                let canon_dir = canonical_or_absolute(&member_dir);
                if excluded_dirs.contains(&canon_dir) || !seen_dirs.insert(canon_dir) {
                    continue;
                }
                let m_path = member_dir.join("package.fl");
                if m_path.is_file() {
                    let path = canonical_or_absolute(&m_path);
                    let m_cfg = evaluate_package_in_project(&path, options, &bootstrap)?;
                    account_pkg(&m_cfg);
                    member_manifests.insert(m_cfg.name.clone(), path.clone());
                    evaluated_members.insert(path, m_cfg);
                }
            }
        }
        for shared in &umb.dependencies {
            if let ConfigSource::Path(rel) = &shared.source {
                let dep_dir = normalize_lexical_path(&umb.root_dir.join(rel));
                let m_path = dep_dir.join("package.fl");
                if m_path.is_file() {
                    let canon = canonical_or_absolute(&m_path);
                    member_manifests
                        .entry(shared.alias.clone())
                        .or_insert_with(|| canon.clone());
                    if let Some(ref pkg_name) = shared.package {
                        member_manifests.entry(pkg_name.clone()).or_insert(canon);
                    }
                }
            }
        }
    }

    // Recursive DFS resolution with cycle detection, contract validation, and conflict tracking.
    struct ResolverState<'a> {
        bootstrap: &'a ConfigBootstrap,
        evaluated_members: BTreeMap<PathBuf, EvaluatedPackageConfig>,
        by_manifest: BTreeMap<PathBuf, usize>,
        configs: Vec<EvaluatedPackageConfig>,
        edges: Vec<BTreeMap<String, ResolvedDepTarget>>,
        visiting: Vec<PathBuf>,
        /// For each provider manifest path, map `feature_key -> (requesting_path_desc, value)`.
        provider_feature_claims: BTreeMap<PathBuf, BTreeMap<String, (String, BuildFeatureValue)>>,
        /// Ordered accepted feature entries per provider manifest path.
        provider_accepted_features: BTreeMap<PathBuf, Vec<(Option<String>, BuildFeatureValue)>>,
        topo_order: Vec<usize>,
    }

    let mut state = ResolverState {
        bootstrap: &bootstrap,
        evaluated_members,
        by_manifest: BTreeMap::new(),
        configs: Vec::new(),
        edges: Vec::new(),
        visiting: Vec::new(),
        provider_feature_claims: BTreeMap::new(),
        provider_accepted_features: BTreeMap::new(),
        topo_order: Vec::new(),
    };

    #[allow(clippy::too_many_arguments)]
    fn visit(
        manifest_path: &Path,
        is_primary: bool,
        req_chain: &str,
        options: &ConfigEvalOptions,
        umbrella: Option<&EvaluatedUmbrellaConfig>,
        member_manifests: &BTreeMap<String, PathBuf>,
        state: &mut ResolverState<'_>,
        account_pkg: &mut dyn FnMut(&EvaluatedPackageConfig),
    ) -> Result<usize, String> {
        let canonical = canonical_or_absolute(manifest_path);
        if let Some(cycle_pos) = state.visiting.iter().position(|p| p == &canonical) {
            let mut cycle_paths: Vec<String> = state.visiting[cycle_pos..]
                .iter()
                .map(|p| p.display().to_string())
                .collect();
            cycle_paths.push(canonical.display().to_string());
            return Err(format!(
                "configuration dependency cycle detected: {}",
                cycle_paths.join(" -> ")
            ));
        }
        if let Some(&existing_idx) = state.by_manifest.get(&canonical) {
            return Ok(existing_idx);
        }

        state.visiting.push(canonical.clone());
        // Member discovery already recorded the inputs of this manifest.
        // Visit its edges once, in dependency order, using that same result.
        let cfg = if let Some(member) = state.evaluated_members.remove(&canonical) {
            member
        } else {
            let cfg = evaluate_package_in_project(&canonical, options, state.bootstrap)?;
            account_pkg(&cfg);
            cfg
        };

        let idx = state.configs.len();
        state.by_manifest.insert(canonical.clone(), idx);
        state.configs.push(cfg.clone());
        state.edges.push(BTreeMap::new());

        let mut active_deps = cfg.dependencies.clone();
        if is_primary && options.include_dev_dependencies {
            active_deps.extend(cfg.dev_dependencies.clone());
        }

        let mut direct_edges = BTreeMap::new();
        for dep in &active_deps {
            if dep.optional {
                continue;
            }
            if IMPLICIT_BUILTIN_PACKAGES.contains(&dep.alias.as_str())
                || IMPLICIT_BUILTIN_PACKAGES.contains(&dep.target_package_name())
            {
                return Err(format!(
                    "manifest '{}' forbids declaring implicit built-in package '{}' as a dependency",
                    canonical.display(),
                    dep.alias
                ));
            }

            let child_chain = if req_chain.is_empty() {
                format!("{} ({})", cfg.name, canonical.display())
            } else {
                format!("{req_chain} -> {} [alias `{}`]", cfg.name, dep.alias)
            };

            match &dep.source {
                ConfigSource::Sysroot(sym) => {
                    if sym != "std" {
                        return Err(format!(
                            "manifest '{}' dependency '{}' references unsupported sysroot package '{}'",
                            canonical.display(),
                            dep.alias,
                            sym
                        ));
                    }
                    direct_edges.insert(dep.alias.clone(), ResolvedDepTarget::Sysroot(sym.clone()));
                }
                ConfigSource::Path(rel) => {
                    let dep_dir = normalize_lexical_path(&cfg.root_dir.join(rel));
                    let dep_manifest = dep_dir.join("package.fl");
                    if !dep_manifest.is_file() {
                        return Err(format!(
                            "missing explicit dependency '{}' declared in '{}': expected manifest at '{}'",
                            dep.alias,
                            canonical.display(),
                            dep_manifest.display()
                        ));
                    }
                    let dep_canonical = canonical_or_absolute(&dep_manifest);
                    let prov_idx = visit(
                        &dep_canonical,
                        false,
                        &child_chain,
                        options,
                        umbrella,
                        member_manifests,
                        state,
                        account_pkg,
                    )?;
                    validate_and_claim_provider_features(
                        &canonical,
                        &child_chain,
                        dep,
                        &state.configs[prov_idx],
                        &dep_canonical,
                        &mut state.provider_feature_claims,
                        &mut state.provider_accepted_features,
                    )?;
                    direct_edges.insert(
                        dep.alias.clone(),
                        ResolvedDepTarget::LocalNode(prov_idx as u32),
                    );
                }
                ConfigSource::Member(member_name) => {
                    if let Some(sysroot_name) = umbrella.and_then(|u| {
                        u.dependencies.iter().find_map(|shared| {
                            if shared.alias == *member_name
                                || shared.package.as_deref() == Some(member_name.as_str())
                            {
                                if let ConfigSource::Sysroot(s) = &shared.source {
                                    return Some(s.clone());
                                }
                            }
                            None
                        })
                    }) {
                        direct_edges
                            .insert(dep.alias.clone(), ResolvedDepTarget::Sysroot(sysroot_name));
                        continue;
                    }
                    let Some(dep_manifest) = member_manifests.get(member_name) else {
                        let umb_hint = umbrella
                            .map(|u| format!(" in umbrella '{}'", u.manifest_path.display()))
                            .unwrap_or_else(|| " (no enclosing umbrella found)".to_string());
                        return Err(format!(
                            "missing explicit workspace member dependency '{}' (member '{}') declared in '{}'{umb_hint}",
                            dep.alias,
                            member_name,
                            canonical.display()
                        ));
                    };
                    let dep_canonical = canonical_or_absolute(dep_manifest);
                    let prov_idx = visit(
                        &dep_canonical,
                        false,
                        &child_chain,
                        options,
                        umbrella,
                        member_manifests,
                        state,
                        account_pkg,
                    )?;
                    validate_and_claim_provider_features(
                        &canonical,
                        &child_chain,
                        dep,
                        &state.configs[prov_idx],
                        &dep_canonical,
                        &mut state.provider_feature_claims,
                        &mut state.provider_accepted_features,
                    )?;
                    direct_edges.insert(
                        dep.alias.clone(),
                        ResolvedDepTarget::LocalNode(prov_idx as u32),
                    );
                }
                ConfigSource::Locked { locator, .. } => {
                    return Err(format!(
                        "manifest '{}' dependency '{}' uses external locked source '{}' (Stage E not yet enabled)",
                        canonical.display(),
                        dep.alias,
                        locator
                    ));
                }
            }
        }

        state.edges[idx] = direct_edges;
        state.visiting.pop();
        state.topo_order.push(idx);
        Ok(idx)
    }

    let primary_raw_idx = visit(
        &abs_primary,
        true,
        "",
        options,
        umbrella.as_ref(),
        &member_manifests,
        &mut state,
        &mut account_pkg,
    )?;

    // Also verify required FeatureParams on providers that had no incoming feature entries.
    for (idx, cfg) in state.configs.iter().enumerate() {
        if idx == primary_raw_idx {
            continue;
        }
        let accepted = state
            .provider_accepted_features
            .get(&cfg.manifest_path)
            .cloned()
            .unwrap_or_default();
        for param in &cfg.feature_params {
            if param.required
                && !accepted
                    .iter()
                    .any(|(k, _)| k.as_deref() == Some(param.name.as_str()))
            {
                return Err(format!(
                    "provider '{}' ('{}') requires feature parameter '{}' of type `{}` which was not supplied",
                    cfg.name,
                    cfg.manifest_path.display(),
                    param.name,
                    param.value_type
                ));
            }
        }
    }

    // Reindex nodes in deterministic topological order (providers before consumers, primary LAST).
    let mut raw_to_topo: BTreeMap<usize, u32> = BTreeMap::new();
    for (topo_pos, &raw_idx) in state.topo_order.iter().enumerate() {
        raw_to_topo.insert(raw_idx, topo_pos as u32);
    }

    let mut nodes = Vec::with_capacity(state.topo_order.len());
    for (topo_pos, &raw_idx) in state.topo_order.iter().enumerate() {
        let cfg = state.configs[raw_idx].clone();
        let entry_path = if raw_idx == primary_raw_idx {
            cfg.resolve_target(&options.target_selection)?.0
        } else {
            cfg.resolve_target(&TargetSelection::Default)?.0
        };
        let mut direct_deps = BTreeMap::new();
        for (alias, target) in &state.edges[raw_idx] {
            match target {
                ResolvedDepTarget::LocalNode(old_id) => {
                    let mapped = raw_to_topo[&(*old_id as usize)];
                    direct_deps.insert(alias.clone(), ResolvedDepTarget::LocalNode(mapped));
                }
                ResolvedDepTarget::Sysroot(s) => {
                    direct_deps.insert(alias.clone(), ResolvedDepTarget::Sysroot(s.clone()));
                }
            }
        }
        let accepted_features = state
            .provider_accepted_features
            .get(&cfg.manifest_path)
            .cloned()
            .unwrap_or_default();
        let pkg_semantic_id = fcu_elab::ingest::stable_pkg_semantic_id(&cfg.name);
        nodes.push(EvaluatedProjectNode {
            resolution_id: topo_pos as u32,
            pkg_semantic_id,
            config: cfg,
            entry_path,
            accepted_features,
            direct_deps,
        });
    }

    let primary_resolution_id = raw_to_topo[&primary_raw_idx];
    Ok(EvaluatedProjectGraph {
        primary_resolution_id,
        nodes,
        umbrella,
        config_evaluations,
        config_cache_hits,
        config_early_cutoffs,
    })
}

fn validate_and_claim_provider_features(
    requester_manifest: &Path,
    requester_path_desc: &str,
    dep: &EvaluatedDependency,
    provider: &EvaluatedPackageConfig,
    provider_manifest: &Path,
    claims: &mut BTreeMap<PathBuf, BTreeMap<String, (String, BuildFeatureValue)>>,
    accepted: &mut BTreeMap<PathBuf, Vec<(Option<String>, BuildFeatureValue)>>,
) -> Result<(), String> {
    // 1. Validate unique keys on dep.features.
    let mut seen_keys = BTreeSet::new();
    for (k_opt, _) in &dep.features {
        let Some(k) = k_opt else {
            return Err(format!(
                "manifest '{}' dependency '{}' features object contains an unnamed positional entry",
                requester_manifest.display(),
                dep.alias
            ));
        };
        if !seen_keys.insert(k.clone()) {
            return Err(format!(
                "manifest '{}' dependency '{}' features object contains duplicate key '{}'",
                requester_manifest.display(),
                dep.alias,
                k
            ));
        }
    }

    // 2. Validate against provider's declared `FeatureParam` contracts.
    for param in &provider.feature_params {
        let found = dep
            .features
            .iter()
            .rev()
            .find(|(k, _)| k.as_deref() == Some(param.name.as_str()));
        let Some((_, val)) = found else {
            if param.required {
                return Err(format!(
                    "feature contract violation: '{}' (dependency `{}`) omitted required parameter `{}` (`{}`) declared by provider '{}' ('{}')",
                    requester_manifest.display(),
                    dep.alias,
                    param.name,
                    param.value_type,
                    provider.name,
                    provider_manifest.display()
                ));
            }
            continue;
        };

        let actual_ty = val.canonical_type_key();
        if actual_ty != param.value_type {
            return Err(format!(
                "feature contract violation: '{}' (dependency `{}`) passed `{}` with type `{}` where provider '{}' ('{}') requires `{}`",
                requester_manifest.display(),
                dep.alias,
                param.name,
                actual_ty,
                provider.name,
                provider_manifest.display(),
                param.value_type
            ));
        }

        if param.min_i64.is_some() || param.max_i64.is_some() {
            if let BuildFeatureValue::Int { value, .. } = val {
                if let Some(lo) = param.min_i64
                    && *value < lo as i128
                {
                    return Err(format!(
                        "feature contract violation: '{}' (dependency `{}`) passed `{} = {}` below provider '{}' ('{}') minimum `{}`",
                        requester_manifest.display(),
                        dep.alias,
                        param.name,
                        value,
                        provider.name,
                        provider_manifest.display(),
                        lo
                    ));
                }
                if let Some(hi) = param.max_i64
                    && *value > hi as i128
                {
                    return Err(format!(
                        "feature contract violation: '{}' (dependency `{}`) passed `{} = {}` above provider '{}' ('{}') maximum `{}`",
                        requester_manifest.display(),
                        dep.alias,
                        param.name,
                        value,
                        provider.name,
                        provider_manifest.display(),
                        hi
                    ));
                }
            }
        }

        if !param.allowed_symbols.is_empty() && param.value_type == "Symbol" {
            if let BuildFeatureValue::Symbol(sym) = val {
                if !param.allowed_symbols.contains(sym) {
                    return Err(format!(
                        "feature contract violation: '{}' (dependency `{}`) passed `{} = .{}` not in provider '{}' ('{}') allowed symbols {:?}",
                        requester_manifest.display(),
                        dep.alias,
                        param.name,
                        sym,
                        provider.name,
                        provider_manifest.display(),
                        param.allowed_symbols
                    ));
                }
            }
        }
    }

    // 3. Detect conflicting parameter values across multiple paths to the same provider!
    let prov_claims = claims.entry(provider_manifest.to_path_buf()).or_default();
    let prov_accepted = accepted.entry(provider_manifest.to_path_buf()).or_default();
    let this_path_desc = format!(
        "{requester_path_desc} -> {} [{}]",
        provider.name,
        requester_manifest.display()
    );
    for (k_opt, val) in &dep.features {
        let Some(k) = k_opt else { continue };
        if let Some((prev_path, prev_val)) = prov_claims.get(k) {
            if prev_val != val {
                return Err(format!(
                    "conflicting feature parameter `{}` for provider '{}' ('{}'):\n  path 1: {} requested {:?} ({})\n  path 2: {} requested {:?} ({})",
                    k,
                    provider.name,
                    provider_manifest.display(),
                    prev_path,
                    prev_val,
                    prev_val.canonical_type_key(),
                    this_path_desc,
                    val,
                    val.canonical_type_key()
                ));
            }
        } else {
            prov_claims.insert(k.clone(), (this_path_desc.clone(), val.clone()));
            prov_accepted.push((Some(k.clone()), val.clone()));
        }
    }

    Ok(())
}

fn discover_enclosing_umbrella(
    manifest_path: &Path,
    options: &ConfigEvalOptions,
    bootstrap: &ConfigBootstrap,
) -> Result<Option<EvaluatedUmbrellaConfig>, String> {
    let mut dir = manifest_path.parent().map(Path::to_path_buf);
    while let Some(cur) = dir {
        let umb_fl = cur.join("umbrella.fl");
        if is_umbrella_manifest_candidate(&umb_fl) {
            return evaluate_umbrella_in_project(&umb_fl, options, bootstrap).map(Some);
        }
        let pkg_fl = cur.join("package.fl");
        if pkg_fl.is_file() && canonical_or_absolute(&pkg_fl) != manifest_path {
            if let Ok(txt) = fs::read_to_string(&pkg_fl)
                && txt.contains("pub const UMBRELLA")
            {
                return evaluate_umbrella_in_project(&pkg_fl, options, bootstrap).map(Some);
            }
        }
        dir = cur.parent().map(Path::to_path_buf);
    }
    Ok(None)
}

// ── Decoding Evaluated Stage-0 SemanticPool Terms ───────────────────────────

fn find_export_const_in_pkg(fcu: &Fcu, pkg: fcu::PackageId, name: &str) -> Option<DeclId> {
    for raw in 0..fcu.decls.decl_count() {
        let d = DeclId(raw);
        let Some(meta) = fcu.decls.meta(d) else {
            continue;
        };
        if meta.pkg == pkg
            && meta.kind == fcu::DeclKind::Const
            && meta.parent.is_none()
            && fcu.pool.sym_str(meta.name) == name
        {
            return Some(d);
        }
    }
    None
}

fn find_build_pkg_id(fcu: &Fcu) -> Option<fcu::PackageId> {
    for idx in 0..fcu.packages.len() {
        let pid = fcu::PackageId(idx as u16);
        if fcu
            .packages
            .package_name(pid)
            .and_then(|s| fcu.pool.try_sym_str(s))
            == Some("build")
        {
            return Some(pid);
        }
    }
    None
}

fn find_build_decl(fcu: &Fcu, suffix: &str) -> Option<DeclId> {
    let build_pkg = find_build_pkg_id(fcu)?;
    let leaf = suffix.rsplit('.').next().unwrap_or(suffix);
    let mut fallback = None;
    for raw in 0..fcu.decls.decl_count() {
        let d = DeclId(raw);
        let Some(meta) = fcu.decls.meta(d) else {
            continue;
        };
        if meta.pkg != build_pkg || meta.parent.is_some() {
            continue;
        }
        if fcu.pool.sym_str(meta.name) != leaf {
            continue;
        }
        if fcu
            .cold_meta
            .decl_path(d)
            .is_some_and(|p| p == suffix || p.ends_with(&format!(".{suffix}")))
        {
            return Some(d);
        }
        if fallback.is_none() {
            fallback = Some(d);
        }
    }
    fallback
}

fn find_build_method_on(fcu: &Fcu, type_suffix: &str, method_name: &str) -> Option<DeclId> {
    let build_pkg = find_build_pkg_id(fcu)?;
    let target_ty_decl = find_build_decl(fcu, type_suffix)?;
    for raw in 0..fcu.decls.decl_count() {
        let d = DeclId(raw);
        let Some(meta) = fcu.decls.meta(d) else {
            continue;
        };
        if meta.pkg != build_pkg
            || !matches!(meta.kind, fcu::DeclKind::Function | fcu::DeclKind::Method)
            || fcu.pool.sym_str(meta.name) != method_name
        {
            continue;
        }
        if let Some(impl_decl) = meta.parent.get()
            && let Some(ihdr) = fcu.decls.impls.get(impl_decl.0)
            && matches!(
                fcu.pool.view(ihdr.subject),
                TermData::Nominal { decl, .. } if decl == target_ty_decl
            )
        {
            return Some(d);
        }
    }
    None
}

fn format_package_err_variant(fcu: &Fcu, err_val: TermId) -> String {
    match fcu.pool.view(err_val) {
        TermData::ValNominal {
            variant: Some(v), ..
        } => {
            let name = match v {
                0 => "EmptyPackageId",
                1 => "EmptyPackageName",
                2 => "EmptyDependencyAlias",
                3 => "DuplicatePackageId",
                4 => "DuplicateDependencyAlias",
                5 => "UnknownPackageId",
                6 => "SelfDependency",
                7 => "CyclicPackageDependency",
                8 => "ForbiddenTierField",
                9 => "ForbiddenImplicitBuiltin",
                10 => "UnknownManifestField",
                11 => "InvalidManifestFieldType",
                12 => "DuplicateTargetName",
                13 => "ConflictingTargetRoot",
                14 => "InvalidRelativePath",
                15 => "DuplicateObjectKey",
                16 => "ConflictingFeatureParam",
                17 => "InvalidFeatureValue",
                18 => "LossyLegacyConversion",
                19 => "ConflictingLegacyAndNewField",
                other => return format!("PackageErr#{other}"),
            };
            format!("PackageErr.{name}")
        }
        _ => fcu_elab::type_display::format_term(fcu, err_val),
    }
}

fn unwrap_error_result(fcu: &Fcu, term: TermId, ctx: &str) -> Result<TermId, String> {
    match fcu.pool.view(term) {
        TermData::ValError {
            label: Some(_),
            value,
            ..
        } => Err(format!("{ctx}: {}", format_package_err_variant(fcu, value))),
        TermData::ValError {
            label: None, value, ..
        } => Ok(value),
        _ => Ok(term),
    }
}

fn extract_and_validate_package_from_session(
    sess: &ConfigEvalSession,
    manifest_path: &Path,
    root_dir: &Path,
) -> Result<EvaluatedPackageConfig, String> {
    if sess.error_count > 0 {
        return Err(format!(
            "failed to evaluate configuration '{}':\n{}",
            manifest_path.display(),
            sess.diagnostics.join("\n")
        ));
    }

    let Some(pkg_const) = find_export_const_in_pkg(&sess.fcu, sess.config_pkg_id, "PACKAGE") else {
        return Err(format!(
            "manifest '{}' must export `pub const PACKAGE`",
            manifest_path.display()
        ));
    };

    let mut pt = PerThread::new(&sess.fcu, ThreadId(0));
    let cv = pt.ensure_const_val(pkg_const, &sess.exec).map_err(|e| {
        format!(
            "failed evaluating `PACKAGE` in '{}': {e:?}",
            manifest_path.display()
        )
    })?;

    let package_struct_decl = find_build_decl(&sess.fcu, "build.package.Package")
        .ok_or_else(|| "sysroot `build.package.Package` not found".to_string())?;

    let (pkg_term, used_legacy_adapter) = match sess.fcu.pool.view(cv.val) {
        TermData::ValNominal { ty, .. }
            if matches!(
                sess.fcu.pool.view(ty),
                TermData::Nominal { decl, .. } if decl == package_struct_decl
            ) =>
        {
            // Invoke `Package.validate(self)` inside the real ComptimeVm!
            if let Some(validate_fn) =
                find_build_method_on(&sess.fcu, "build.package.Package", "validate")
            {
                let vres = sess
                    .exec
                    .eval_comptime_call(
                        &mut pt,
                        validate_fn,
                        &[comptime_vm::ComptimeVal::term(cv.val)],
                    )
                    .map_err(|e| {
                        format!(
                            "failed running `Package.validate` for '{}': {e:?}",
                            manifest_path.display()
                        )
                    })?;
                unwrap_error_result(
                    &sess.fcu,
                    vres,
                    &format!(
                        "invalid package configuration in '{}'",
                        manifest_path.display()
                    ),
                )?;
            }
            (cv.val, false)
        }
        TermData::ValRecord(_) => {
            // Legacy `pub const PACKAGE = { ... }` — convert through `build.package.from_legacy_package_v1`!
            let adapter_fn = find_build_decl(&sess.fcu, "build.package.from_legacy_package_v1")
                .ok_or_else(|| {
                    "sysroot `build.package.from_legacy_package_v1` not found".to_string()
                })?;
            let adapted = sess
                .exec
                .eval_comptime_call(
                    &mut pt,
                    adapter_fn,
                    &[comptime_vm::ComptimeVal::term(cv.val)],
                )
                .map_err(|e| {
                    format!(
                        "failed running `from_legacy_package_v1` for '{}': {e:?}",
                        manifest_path.display()
                    )
                })?;
            let unwrapped = unwrap_error_result(
                &sess.fcu,
                adapted,
                &format!(
                    "invalid legacy package configuration in '{}'",
                    manifest_path.display()
                ),
            )?;
            (unwrapped, true)
        }
        other => {
            return Err(format!(
                "manifest '{}' `PACKAGE` must have type `build.package.Package` or legacy `meta.Object`, got {other:?}",
                manifest_path.display()
            ));
        }
    };

    decode_package_term(
        &sess.fcu,
        pkg_term,
        manifest_path,
        root_dir,
        used_legacy_adapter,
    )
}

fn extract_and_validate_umbrella_from_session(
    sess: &ConfigEvalSession,
    manifest_path: &Path,
    root_dir: &Path,
) -> Result<EvaluatedUmbrellaConfig, String> {
    if sess.error_count > 0 {
        return Err(format!(
            "failed to evaluate umbrella configuration '{}':\n{}",
            manifest_path.display(),
            sess.diagnostics.join("\n")
        ));
    }

    let Some(umb_const) = find_export_const_in_pkg(&sess.fcu, sess.config_pkg_id, "UMBRELLA")
    else {
        return Err(format!(
            "umbrella manifest '{}' must export `pub const UMBRELLA`",
            manifest_path.display()
        ));
    };

    let mut pt = PerThread::new(&sess.fcu, ThreadId(0));
    let cv = pt.ensure_const_val(umb_const, &sess.exec).map_err(|e| {
        format!(
            "failed evaluating `UMBRELLA` in '{}': {e:?}",
            manifest_path.display()
        )
    })?;

    let umbrella_struct_decl = find_build_decl(&sess.fcu, "build.package.Umbrella")
        .ok_or_else(|| "sysroot `build.package.Umbrella` not found".to_string())?;

    let (umb_term, used_legacy_adapter) = match sess.fcu.pool.view(cv.val) {
        TermData::ValNominal { ty, .. }
            if matches!(
                sess.fcu.pool.view(ty),
                TermData::Nominal { decl, .. } if decl == umbrella_struct_decl
            ) =>
        {
            if let Some(validate_fn) =
                find_build_method_on(&sess.fcu, "build.package.Umbrella", "validate")
            {
                let vres = sess
                    .exec
                    .eval_comptime_call(
                        &mut pt,
                        validate_fn,
                        &[comptime_vm::ComptimeVal::term(cv.val)],
                    )
                    .map_err(|e| {
                        format!(
                            "failed running `Umbrella.validate` for '{}': {e:?}",
                            manifest_path.display()
                        )
                    })?;
                unwrap_error_result(
                    &sess.fcu,
                    vres,
                    &format!(
                        "invalid umbrella configuration in '{}'",
                        manifest_path.display()
                    ),
                )?;
            }
            (cv.val, false)
        }
        TermData::ValRecord(_) => {
            let adapter_fn = find_build_decl(&sess.fcu, "build.package.from_legacy_umbrella_v1")
                .ok_or_else(|| {
                    "sysroot `build.package.from_legacy_umbrella_v1` not found".to_string()
                })?;
            let adapted = sess
                .exec
                .eval_comptime_call(
                    &mut pt,
                    adapter_fn,
                    &[comptime_vm::ComptimeVal::term(cv.val)],
                )
                .map_err(|e| {
                    format!(
                        "failed running `from_legacy_umbrella_v1` for '{}': {e:?}",
                        manifest_path.display()
                    )
                })?;
            let unwrapped = unwrap_error_result(
                &sess.fcu,
                adapted,
                &format!(
                    "invalid legacy umbrella configuration in '{}'",
                    manifest_path.display()
                ),
            )?;
            (unwrapped, true)
        }
        other => {
            return Err(format!(
                "manifest '{}' `UMBRELLA` must have type `build.package.Umbrella` or legacy `meta.Object`, got {other:?}",
                manifest_path.display()
            ));
        }
    };

    decode_umbrella_term(
        &sess.fcu,
        umb_term,
        manifest_path,
        root_dir,
        used_legacy_adapter,
    )
}

fn decode_str_term(fcu: &Fcu, t: TermId) -> Result<String, String> {
    match fcu.pool.view(t) {
        TermData::ValString(s) => Ok(fcu.pool.sym_str(s).to_string()),
        other => Err(format!("expected `str` term, got {other:?}")),
    }
}

fn decode_sym_term(fcu: &Fcu, t: TermId) -> Result<String, String> {
    match fcu.pool.view(t) {
        TermData::ValSymbol(s) => Ok(fcu.pool.sym_str(s).to_string()),
        other => Err(format!("expected `Symbol` term, got {other:?}")),
    }
}

fn decode_bool_term(fcu: &Fcu, t: TermId) -> Result<bool, String> {
    match fcu.pool.view(t) {
        TermData::ValBool(b) => Ok(b),
        other => Err(format!("expected `bool` term, got {other:?}")),
    }
}

fn decode_i128_term(fcu: &Fcu, t: TermId) -> Result<i128, String> {
    match fcu.pool.view(t) {
        TermData::ValInt(bi) => {
            let mut mag: u128 = 0;
            for (i, &limb) in bi.limbs.iter().enumerate() {
                if i < 4 {
                    mag |= (limb as u128) << (i * 32);
                }
            }
            Ok(if bi.negative {
                -(mag as i128)
            } else {
                mag as i128
            })
        }
        other => Err(format!("expected integer term, got {other:?}")),
    }
}

fn decode_opt_term<T>(
    fcu: &Fcu,
    t: TermId,
    f: impl FnOnce(TermId) -> Result<T, String>,
) -> Result<Option<T>, String> {
    match fcu.pool.view(t) {
        TermData::ValOptional { value: None, .. } => Ok(None),
        TermData::ValOptional {
            value: Some(inner), ..
        } => f(inner).map(Some),
        _ => f(t).map(Some),
    }
}

fn decode_list_items(fcu: &Fcu, t: TermId) -> Result<Vec<TermId>, String> {
    let mut out = Vec::new();
    fn rec(fcu: &Fcu, cur: TermId, out: &mut Vec<TermId>) -> Result<(), String> {
        match fcu.pool.view(cur) {
            TermData::ValListConcat { parts, .. } => {
                for p in parts {
                    if matches!(fcu.pool.view(p), TermData::ValListConcat { .. }) {
                        rec(fcu, p, out)?;
                    } else {
                        out.push(p);
                    }
                }
                Ok(())
            }
            TermData::ValTuple(items) => {
                out.extend(items);
                Ok(())
            }
            other => Err(format!("expected `List` term, got {other:?}")),
        }
    }
    rec(fcu, t, &mut out)?;
    Ok(out)
}

fn decode_object_entries(
    fcu: &Fcu,
    t: TermId,
) -> Result<Vec<(Option<String>, BuildFeatureValue)>, String> {
    let list_nf = fcu.protocols.list_nf_decl;
    if let Some(typed) = fcu.pool.view_typed_record(t) {
        let mut out = Vec::with_capacity(typed.len());
        for (k, ety, ev) in typed {
            let key = if k == SymId::EMPTY {
                None
            } else {
                Some(fcu.pool.sym_str(k).to_string())
            };
            let val = BuildFeatureValue::from_pool_term(&fcu.pool, ety, ev, list_nf)
                .ok_or_else(|| format!("unsupported feature value in Object entry `{key:?}`"))?;
            out.push((key, val));
        }
        return Ok(out);
    }
    if let TermData::ValRecord(pairs) = fcu.pool.view(t) {
        let mut out = Vec::with_capacity(pairs.len());
        for (k, ev) in pairs {
            let key = if k == SymId::EMPTY {
                None
            } else {
                Some(fcu.pool.sym_str(k).to_string())
            };
            let val = BuildFeatureValue::from_pool_term(&fcu.pool, TermId::ANY_TYPE, ev, list_nf)
                .ok_or_else(|| {
                format!("unsupported feature value in Object entry `{key:?}`")
            })?;
            out.push((key, val));
        }
        return Ok(out);
    }
    Err(format!(
        "expected `meta.Object` term, got {:?}",
        fcu.pool.view(t)
    ))
}

fn decode_package_kind(fcu: &Fcu, t: TermId) -> Result<String, String> {
    match fcu.pool.view(t) {
        TermData::ValNominal {
            variant: Some(v), ..
        } => Ok(match v {
            0 => "binary_app",
            1 => "library_pkg",
            2 => "macro_pkg",
            3 => "pipeline_backend_pkg",
            4 => "builtin_sysroot_pkg",
            other => return Err(format!("unknown PackageKind variant {other}")),
        }
        .to_string()),
        other => Err(format!("expected `PackageKind`, got {other:?}")),
    }
}

fn decode_source(fcu: &Fcu, t: TermId) -> Result<ConfigSource, String> {
    match fcu.pool.view(t) {
        TermData::ValNominal {
            variant: Some(0),
            fields,
            ..
        } if !fields.is_empty() => Ok(ConfigSource::Path(decode_str_term(fcu, fields[0])?)),
        TermData::ValNominal {
            variant: Some(1),
            fields,
            ..
        } if !fields.is_empty() => Ok(ConfigSource::Member(decode_str_term(fcu, fields[0])?)),
        TermData::ValNominal {
            variant: Some(2),
            fields,
            ..
        } if !fields.is_empty() => Ok(ConfigSource::Sysroot(decode_sym_term(fcu, fields[0])?)),
        TermData::ValNominal {
            variant: Some(3),
            fields,
            ..
        } if fields.len() >= 2 => Ok(ConfigSource::Locked {
            locator: decode_str_term(fcu, fields[0])?,
            digest: decode_str_term(fcu, fields[1])?,
        }),
        other => Err(format!("expected `build.package.Source`, got {other:?}")),
    }
}

fn decode_dependency(fcu: &Fcu, t: TermId) -> Result<EvaluatedDependency, String> {
    let TermData::ValNominal { fields, .. } = fcu.pool.view(t) else {
        return Err(format!(
            "expected `Dependency` struct, got {:?}",
            fcu.pool.view(t)
        ));
    };
    if fields.len() < 9 {
        return Err(format!(
            "`Dependency` expected 9 fields, got {}",
            fields.len()
        ));
    }
    let alias = decode_str_term(fcu, fields[0])?;
    let source = decode_source(fcu, fields[1])?;
    let package = decode_opt_term(fcu, fields[2], |v| decode_str_term(fcu, v))?;
    let namespace = decode_opt_term(fcu, fields[3], |v| decode_str_term(fcu, v))?;
    let version = decode_opt_term(fcu, fields[4], |v| decode_str_term(fcu, v))?;
    let optional = decode_bool_term(fcu, fields[5])?;
    let features = decode_object_entries(fcu, fields[6])?;
    let default_features = decode_opt_term(fcu, fields[7], |v| decode_bool_term(fcu, v))?;
    let mut legacy_features = Vec::new();
    for item in decode_list_items(fcu, fields[8])? {
        legacy_features.push(decode_str_term(fcu, item)?);
    }
    Ok(EvaluatedDependency {
        alias,
        source,
        package,
        namespace,
        version,
        optional,
        features,
        default_features,
        legacy_features,
    })
}

fn decode_named_target(fcu: &Fcu, t: TermId) -> Result<EvaluatedNamedTarget, String> {
    let TermData::ValNominal { fields, .. } = fcu.pool.view(t) else {
        return Err(format!(
            "expected `NamedTarget`, got {:?}",
            fcu.pool.view(t)
        ));
    };
    if fields.len() < 3 {
        return Err(format!(
            "`NamedTarget` expected 3 fields, got {}",
            fields.len()
        ));
    }
    Ok(EvaluatedNamedTarget {
        name: decode_str_term(fcu, fields[0])?,
        entry: decode_str_term(fcu, fields[1])?,
        kind: decode_package_kind(fcu, fields[2])?,
    })
}

fn decode_feature_param(fcu: &Fcu, t: TermId) -> Result<EvaluatedFeatureParam, String> {
    let TermData::ValNominal { fields, .. } = fcu.pool.view(t) else {
        return Err(format!(
            "expected `FeatureParam`, got {:?}",
            fcu.pool.view(t)
        ));
    };
    if fields.len() < 6 {
        return Err(format!(
            "`FeatureParam` expected 6 fields, got {}",
            fields.len()
        ));
    }
    let name = decode_sym_term(fcu, fields[0])?;
    let value_type =
        canonical_type_key_of_term_basic(&fcu.pool, fields[1], fcu.protocols.list_nf_decl);
    let required = decode_bool_term(fcu, fields[2])?;
    let min_i64 = decode_opt_term(fcu, fields[3], |v| Ok(decode_i128_term(fcu, v)? as i64))?;
    let max_i64 = decode_opt_term(fcu, fields[4], |v| Ok(decode_i128_term(fcu, v)? as i64))?;
    let mut allowed_symbols = Vec::new();
    for item in decode_list_items(fcu, fields[5])? {
        allowed_symbols.push(decode_sym_term(fcu, item)?);
    }
    Ok(EvaluatedFeatureParam {
        name,
        value_type,
        required,
        min_i64,
        max_i64,
        allowed_symbols,
    })
}

fn decode_single_str_struct(fcu: &Fcu, t: TermId) -> Result<String, String> {
    match fcu.pool.view(t) {
        TermData::ValNominal { fields, .. } if !fields.is_empty() => {
            decode_str_term(fcu, fields[0])
        }
        other => Err(format!(
            "expected wrapper struct with str field, got {other:?}"
        )),
    }
}

fn decode_task_action(fcu: &Fcu, t: TermId) -> Result<EvaluatedTaskAction, String> {
    match fcu.pool.view(t) {
        TermData::ValNominal {
            variant: Some(0), ..
        } => Ok(EvaluatedTaskAction::None),
        TermData::ValNominal {
            variant: Some(1),
            fields,
            ..
        } if fields.len() >= 3 => {
            let program = decode_str_term(fcu, fields[0])?;
            let mut args = Vec::new();
            for item in decode_list_items(fcu, fields[1])? {
                args.push(decode_str_term(fcu, item)?);
            }
            let cwd = decode_opt_term(fcu, fields[2], |v| decode_str_term(fcu, v))?;
            Ok(EvaluatedTaskAction::ShellCommand { program, args, cwd })
        }
        TermData::ValNominal {
            variant: Some(2),
            fields,
            ..
        } if fields.len() >= 2 => Ok(EvaluatedTaskAction::CopyArtifact {
            src: decode_str_term(fcu, fields[0])?,
            dst: decode_str_term(fcu, fields[1])?,
        }),
        TermData::ValNominal {
            variant: Some(3),
            fields,
            ..
        } if fields.len() >= 3 => {
            let mut module_path = Vec::new();
            for item in decode_list_items(fcu, fields[0])? {
                module_path.push(decode_sym_term(fcu, item)?);
            }
            Ok(EvaluatedTaskAction::GenerateSource {
                module_path,
                out_path: decode_str_term(fcu, fields[1])?,
                content: decode_str_term(fcu, fields[2])?,
            })
        }
        TermData::ValNominal {
            variant: Some(4),
            fields,
            ..
        } if !fields.is_empty() => Ok(EvaluatedTaskAction::PrepareMacro {
            entry_path: decode_str_term(fcu, fields[0])?,
        }),
        TermData::ValNominal {
            variant: Some(5), ..
        } => Ok(EvaluatedTaskAction::CompileTarget),
        other => Err(format!("expected `build.tasks.TaskAction`, got {other:?}")),
    }
}

fn decode_build_dag_tasks(fcu: &Fcu, dag_term: TermId) -> Result<Vec<EvaluatedTaskSpec>, String> {
    let TermData::ValNominal { fields, .. } = fcu.pool.view(dag_term) else {
        return Ok(Vec::new());
    };
    let Some(&list_term) = fields.first() else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    for task_t in decode_list_items(fcu, list_term)? {
        let TermData::ValNominal { fields: tf, .. } = fcu.pool.view(task_t) else {
            return Err(format!(
                "expected `TaskSpec`, got {:?}",
                fcu.pool.view(task_t)
            ));
        };
        if tf.len() < 9 {
            return Err(format!("`TaskSpec` expected 9 fields, got {}", tf.len()));
        }
        let id = decode_single_str_struct(fcu, tf[0])?;
        let kind = match fcu.pool.view(tf[1]) {
            TermData::ValNominal {
                variant: Some(0), ..
            } => "prepare_macro".to_string(),
            TermData::ValNominal {
                variant: Some(1), ..
            } => "generate_source".to_string(),
            TermData::ValNominal {
                variant: Some(2), ..
            } => "compile_package".to_string(),
            TermData::ValNominal {
                variant: Some(3), ..
            } => "link_artifact".to_string(),
            TermData::ValNominal {
                variant: Some(4),
                fields: kf,
                ..
            } => {
                let sym = kf
                    .first()
                    .and_then(|&s| decode_sym_term(fcu, s).ok())
                    .unwrap_or_default();
                format!("custom_script:{sym}")
            }
            _ => "unknown".to_string(),
        };
        let owner_package = decode_single_str_struct(fcu, tf[2])?;
        let mut depends_on = Vec::new();
        for dep_t in decode_list_items(fcu, tf[4])? {
            depends_on.push(decode_single_str_struct(fcu, dep_t)?);
        }
        let mut declared_inputs = Vec::new();
        for inp_t in decode_list_items(fcu, tf[5])? {
            declared_inputs.push(decode_str_term(fcu, inp_t)?);
        }
        let mut expected_outputs = Vec::new();
        for eo_t in decode_list_items(fcu, tf[6])? {
            expected_outputs.push(fcu_elab::type_display::format_term(fcu, eo_t));
        }
        let mut declared_outputs = Vec::new();
        for do_t in decode_list_items(fcu, tf[7])? {
            declared_outputs.push(decode_str_term(fcu, do_t)?);
        }
        let action = decode_task_action(fcu, tf[8])?;
        out.push(EvaluatedTaskSpec {
            id,
            kind,
            owner_package,
            depends_on,
            declared_inputs,
            expected_outputs,
            declared_outputs,
            action,
        });
    }
    Ok(out)
}

fn decode_package_term(
    fcu: &Fcu,
    term: TermId,
    manifest_path: &Path,
    root_dir: &Path,
    used_legacy_adapter: bool,
) -> Result<EvaluatedPackageConfig, String> {
    let TermData::ValNominal { fields, .. } = fcu.pool.view(term) else {
        return Err(format!(
            "expected `build.package.Package` value in '{}', got {:?}",
            manifest_path.display(),
            fcu.pool.view(term)
        ));
    };
    if fields.len() < 20 {
        return Err(format!(
            "`build.package.Package` expected 20 fields, got {}",
            fields.len()
        ));
    }

    let name = decode_str_term(fcu, fields[0])?;
    let version = decode_opt_term(fcu, fields[1], |v| decode_str_term(fcu, v))?;
    let namespace = decode_opt_term(fcu, fields[2], |v| decode_str_term(fcu, v))?;
    let kind = decode_package_kind(fcu, fields[3])?;
    let entry = decode_opt_term(fcu, fields[4], |v| decode_str_term(fcu, v))?;
    let resolved_entry = entry.clone().unwrap_or_else(|| {
        if kind == "binary_app" {
            "src/main.fl".to_string()
        } else {
            "src/lib.fl".to_string()
        }
    });

    let mut targets = Vec::new();
    for item in decode_list_items(fcu, fields[5])? {
        targets.push(decode_named_target(fcu, item)?);
    }
    let mut examples = Vec::new();
    for item in decode_list_items(fcu, fields[6])? {
        examples.push(decode_named_target(fcu, item)?);
    }
    let mut dependencies = Vec::new();
    for item in decode_list_items(fcu, fields[7])? {
        dependencies.push(decode_dependency(fcu, item)?);
    }
    let mut dev_dependencies = Vec::new();
    for item in decode_list_items(fcu, fields[8])? {
        dev_dependencies.push(decode_dependency(fcu, item)?);
    }
    let mut feature_params = Vec::new();
    for item in decode_list_items(fcu, fields[9])? {
        feature_params.push(decode_feature_param(fcu, item)?);
    }
    let mut default_features = Vec::new();
    for item in decode_list_items(fcu, fields[11])? {
        default_features.push(decode_str_term(fcu, item)?);
    }
    let description = decode_opt_term(fcu, fields[12], |v| decode_str_term(fcu, v))?;
    let license = decode_opt_term(fcu, fields[13], |v| decode_str_term(fcu, v))?;
    let mut authors = Vec::new();
    for item in decode_list_items(fcu, fields[14])? {
        authors.push(decode_str_term(fcu, item)?);
    }
    let implicit_prelude = decode_opt_term(fcu, fields[15], |v| decode_bool_term(fcu, v))?;
    let build_mode = decode_opt_term(fcu, fields[16], |v| decode_sym_term(fcu, v))?;
    let opt_level = decode_opt_term(fcu, fields[17], |v| Ok(decode_i128_term(fcu, v)? as u8))?;
    let tasks = decode_build_dag_tasks(fcu, fields[18])?;
    let extra = decode_object_entries(fcu, fields[19])?;

    Ok(EvaluatedPackageConfig {
        manifest_path: manifest_path.to_path_buf(),
        root_dir: root_dir.to_path_buf(),
        name,
        version,
        namespace,
        kind,
        entry,
        resolved_entry,
        targets,
        examples,
        dependencies,
        dev_dependencies,
        feature_params,
        default_features,
        description,
        license,
        authors,
        implicit_prelude,
        build_mode,
        opt_level,
        tasks,
        extra,
        used_legacy_adapter,
        semantic_config_digest: [0u8; 32],
        normalized_config_digest: [0u8; 32],
        trace: ConfigDiscoveryTrace::default(),
        cache_hit: false,
        output_unchanged_from_cache: false,
    })
}

fn decode_umbrella_term(
    fcu: &Fcu,
    term: TermId,
    manifest_path: &Path,
    root_dir: &Path,
    used_legacy_adapter: bool,
) -> Result<EvaluatedUmbrellaConfig, String> {
    let TermData::ValNominal { fields, .. } = fcu.pool.view(term) else {
        return Err(format!(
            "expected `build.package.Umbrella` value in '{}', got {:?}",
            manifest_path.display(),
            fcu.pool.view(term)
        ));
    };
    if fields.len() < 6 {
        return Err(format!(
            "`build.package.Umbrella` expected 6 fields, got {}",
            fields.len()
        ));
    }
    let name = decode_opt_term(fcu, fields[0], |v| decode_str_term(fcu, v))?;
    let mut members = Vec::new();
    for item in decode_list_items(fcu, fields[1])? {
        members.push(decode_str_term(fcu, item)?);
    }
    let mut exclude = Vec::new();
    for item in decode_list_items(fcu, fields[2])? {
        exclude.push(decode_str_term(fcu, item)?);
    }
    let mut default_members = Vec::new();
    for item in decode_list_items(fcu, fields[3])? {
        default_members.push(decode_str_term(fcu, item)?);
    }
    let mut dependencies = Vec::new();
    for item in decode_list_items(fcu, fields[4])? {
        dependencies.push(decode_dependency(fcu, item)?);
    }
    let extra = decode_object_entries(fcu, fields[5])?;

    Ok(EvaluatedUmbrellaConfig {
        manifest_path: manifest_path.to_path_buf(),
        root_dir: root_dir.to_path_buf(),
        name,
        members,
        exclude,
        default_members,
        dependencies,
        extra,
        used_legacy_adapter,
        normalized_config_digest: [0u8; 32],
        trace: ConfigDiscoveryTrace::default(),
        cache_hit: false,
        output_unchanged_from_cache: false,
    })
}

// ── Normalized Configuration Digests & Atomic Config Evaluation Cache ───────

fn hash_str(h: &mut Sha256, s: &str) {
    h.update(&(s.len() as u64).to_le_bytes());
    h.update(s.as_bytes());
}

fn hash_opt_str(h: &mut Sha256, s: Option<&str>) {
    match s {
        Some(v) => {
            h.update(&[1u8]);
            hash_str(h, v);
        }
        None => h.update(&[0u8]),
    }
}

fn hash_dep(h: &mut Sha256, d: &EvaluatedDependency) {
    hash_str(h, &d.alias);
    match &d.source {
        ConfigSource::Path(p) => {
            h.update(&[0u8]);
            hash_str(h, p);
        }
        ConfigSource::Member(m) => {
            h.update(&[1u8]);
            hash_str(h, m);
        }
        ConfigSource::Sysroot(s) => {
            h.update(&[2u8]);
            hash_str(h, s);
        }
        ConfigSource::Locked { locator, digest } => {
            h.update(&[3u8]);
            hash_str(h, locator);
            hash_str(h, digest);
        }
    }
    hash_opt_str(h, d.package.as_deref());
    hash_opt_str(h, d.namespace.as_deref());
    hash_opt_str(h, d.version.as_deref());
    h.update(&[u8::from(d.optional)]);
    h.update(&(d.features.len() as u32).to_le_bytes());
    for (k, v) in &d.features {
        hash_opt_str(h, k.as_deref());
        v.hash_into(h);
    }
    h.update(&[match d.default_features {
        None => 0,
        Some(false) => 1,
        Some(true) => 2,
    }]);
    h.update(&(d.legacy_features.len() as u32).to_le_bytes());
    for f in &d.legacy_features {
        hash_str(h, f);
    }
}

fn compute_package_config_digests(cfg: &mut EvaluatedPackageConfig) {
    let mut h = Sha256::new();
    h.update(b"flurry-eval-pkg-semantic-v2:");
    hash_str(&mut h, &cfg.name);
    hash_opt_str(&mut h, cfg.version.as_deref());
    hash_opt_str(&mut h, cfg.namespace.as_deref());
    hash_str(&mut h, &cfg.kind);
    hash_opt_str(&mut h, cfg.entry.as_deref());
    hash_str(&mut h, &cfg.resolved_entry);
    h.update(&(cfg.targets.len() as u32).to_le_bytes());
    for t in &cfg.targets {
        hash_str(&mut h, &t.name);
        hash_str(&mut h, &t.entry);
        hash_str(&mut h, &t.kind);
    }
    h.update(&(cfg.examples.len() as u32).to_le_bytes());
    for ex in &cfg.examples {
        hash_str(&mut h, &ex.name);
        hash_str(&mut h, &ex.entry);
        hash_str(&mut h, &ex.kind);
    }
    h.update(&(cfg.dependencies.len() as u32).to_le_bytes());
    for d in &cfg.dependencies {
        hash_dep(&mut h, d);
    }
    h.update(&(cfg.dev_dependencies.len() as u32).to_le_bytes());
    for d in &cfg.dev_dependencies {
        hash_dep(&mut h, d);
    }
    h.update(&(cfg.feature_params.len() as u32).to_le_bytes());
    for p in &cfg.feature_params {
        hash_str(&mut h, &p.name);
        hash_str(&mut h, &p.value_type);
        h.update(&[u8::from(p.required)]);
        match p.min_i64 {
            Some(v) => {
                h.update(&[1u8]);
                h.update(&v.to_le_bytes());
            }
            None => h.update(&[0u8]),
        }
        match p.max_i64 {
            Some(v) => {
                h.update(&[1u8]);
                h.update(&v.to_le_bytes());
            }
            None => h.update(&[0u8]),
        }
        h.update(&(p.allowed_symbols.len() as u32).to_le_bytes());
        for s in &p.allowed_symbols {
            hash_str(&mut h, s);
        }
    }
    h.update(&(cfg.default_features.len() as u32).to_le_bytes());
    for f in &cfg.default_features {
        hash_str(&mut h, f);
    }
    hash_opt_str(&mut h, cfg.build_mode.as_deref());
    h.update(&[cfg.opt_level.unwrap_or(u8::MAX)]);
    h.update(&(cfg.tasks.len() as u32).to_le_bytes());
    for t in &cfg.tasks {
        hash_str(&mut h, &t.id);
        hash_str(&mut h, &t.kind);
        hash_str(&mut h, &t.owner_package);
        for d in &t.depends_on {
            hash_str(&mut h, d);
        }
        for i in &t.declared_inputs {
            hash_str(&mut h, i);
        }
        for o in &t.declared_outputs {
            hash_str(&mut h, o);
        }
        match &t.action {
            EvaluatedTaskAction::None => h.update(&[0u8]),
            EvaluatedTaskAction::ShellCommand { program, args, cwd } => {
                h.update(&[1u8]);
                hash_str(&mut h, program);
                for a in args {
                    hash_str(&mut h, a);
                }
                hash_opt_str(&mut h, cwd.as_deref());
            }
            EvaluatedTaskAction::CopyArtifact { src, dst } => {
                h.update(&[2u8]);
                hash_str(&mut h, src);
                hash_str(&mut h, dst);
            }
            EvaluatedTaskAction::GenerateSource {
                module_path,
                out_path,
                content,
            } => {
                h.update(&[3u8]);
                for m in module_path {
                    hash_str(&mut h, m);
                }
                hash_str(&mut h, out_path);
                hash_str(&mut h, content);
            }
            EvaluatedTaskAction::PrepareMacro { entry_path } => {
                h.update(&[4u8]);
                hash_str(&mut h, entry_path);
            }
            EvaluatedTaskAction::CompileTarget => h.update(&[5u8]),
        }
    }
    cfg.semantic_config_digest = h.finalize();

    let mut full = Sha256::new();
    full.update(b"flurry-eval-pkg-full-v2:");
    full.update(&cfg.semantic_config_digest);
    full.update(&(cfg.extra.len() as u32).to_le_bytes());
    for (k, v) in &cfg.extra {
        hash_opt_str(&mut full, k.as_deref());
        v.hash_into(&mut full);
    }
    cfg.normalized_config_digest = full.finalize();
}

fn compute_umbrella_config_digest(umb: &EvaluatedUmbrellaConfig) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(b"flurry-eval-umbrella-v2:");
    hash_opt_str(&mut h, umb.name.as_deref());
    h.update(&(umb.members.len() as u32).to_le_bytes());
    for m in &umb.members {
        hash_str(&mut h, m);
    }
    h.update(&(umb.exclude.len() as u32).to_le_bytes());
    for e in &umb.exclude {
        hash_str(&mut h, e);
    }
    h.update(&(umb.default_members.len() as u32).to_le_bytes());
    for d in &umb.default_members {
        hash_str(&mut h, d);
    }
    h.update(&(umb.dependencies.len() as u32).to_le_bytes());
    for dep in &umb.dependencies {
        hash_dep(&mut h, dep);
    }
    h.update(&(umb.extra.len() as u32).to_le_bytes());
    for (k, v) in &umb.extra {
        hash_opt_str(&mut h, k.as_deref());
        v.hash_into(&mut h);
    }
    h.finalize()
}

fn config_eval_pkg_semantic_id(manifest_path: &Path) -> u64 {
    let digest = Sha256::digest(manifest_path.to_string_lossy().as_bytes());
    u64::from_le_bytes([
        digest[0], digest[1], digest[2], digest[3], digest[4], digest[5], digest[6], digest[7],
    ])
}

fn config_cache_file_path(cache_dir: &Path, manifest_path: &Path, kind: &str) -> PathBuf {
    let mut h = Sha256::new();
    h.update(kind.as_bytes());
    h.update(b":");
    h.update(manifest_path.to_string_lossy().as_bytes());
    let digest = h.finalize();
    cache_dir
        .join("config_eval")
        .join(format!("{}.flcfg", flurry_hash::hex_encode(&digest)))
}

fn revalidate_config_trace(
    trace: &ConfigDiscoveryTrace,
    cfg_pkg_sem_id: u64,
    options: &ConfigEvalOptions,
) -> bool {
    for (path, expected_sha) in &trace.selected_files {
        let Ok(bytes) = fs::read(path) else {
            return false;
        };
        if Sha256::digest(&bytes) != *expected_sha {
            return false;
        }
    }
    for absent in &trace.absent_probes {
        if absent.exists() {
            return false;
        }
    }
    for (dir, expected_entries) in &trace.scanned_dirs {
        let Ok(actual) = scan_dir_sorted(dir) else {
            return false;
        };
        if &actual != expected_entries {
            return false;
        }
    }
    for (var, expected_val) in &trace.observed_env {
        let actual = std::env::var(var).ok();
        if &actual != expected_val {
            return false;
        }
    }
    if !trace.build_observations.is_empty() {
        let tbl = BuildInstanceTable::new(options.requested_target.clone());
        tbl.register_detached(BuildInstance::default_from_target(
            cfg_pkg_sem_id,
            "__flurry_config",
            options.requested_mode.clone(),
            options.requested_target.clone(),
        ));
        if !revalidate_build_observations(&trace.build_observations, &tbl) {
            return false;
        }
    }
    true
}

// ── Compact Binary Codec for Persistent Configuration Cache (`.flcfg`) ──────

struct BinWriter(Vec<u8>);

impl BinWriter {
    fn new() -> Self {
        Self(Vec::new())
    }

    fn u8(&mut self, v: u8) {
        self.0.push(v);
    }

    fn u32(&mut self, v: u32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }

    fn u64(&mut self, v: u64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }

    fn i64(&mut self, v: i64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }

    fn i128(&mut self, v: i128) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }

    fn bytes32(&mut self, b: &[u8; 32]) {
        self.0.extend_from_slice(b);
    }

    fn slice(&mut self, s: &[u8]) {
        self.u32(s.len() as u32);
        self.0.extend_from_slice(s);
    }

    fn str(&mut self, s: &str) {
        self.slice(s.as_bytes());
    }

    fn opt_str(&mut self, s: Option<&str>) {
        match s {
            Some(v) => {
                self.u8(1);
                self.str(v);
            }
            None => self.u8(0),
        }
    }

    fn str_vec(&mut self, xs: &[String]) {
        self.u32(xs.len() as u32);
        for x in xs {
            self.str(x);
        }
    }

    fn feat_val(&mut self, v: &BuildFeatureValue) {
        match v {
            BuildFeatureValue::Unit => self.u8(0),
            BuildFeatureValue::Bool(b) => {
                self.u8(1);
                self.u8(u8::from(*b));
            }
            BuildFeatureValue::Char(c) => {
                self.u8(2);
                self.u32(*c as u32);
            }
            BuildFeatureValue::Int { kind, value } => {
                self.u8(3);
                self.u8(kind.to_tag());
                self.i128(*value);
            }
            BuildFeatureValue::Float64Bits(bits) => {
                self.u8(4);
                self.u64(*bits);
            }
            BuildFeatureValue::Str(s) => {
                self.u8(5);
                self.str(s);
            }
            BuildFeatureValue::Symbol(s) => {
                self.u8(6);
                self.str(s);
            }
            BuildFeatureValue::List { elem_type, items } => {
                self.u8(7);
                self.opt_str(elem_type.as_deref());
                self.u32(items.len() as u32);
                for it in items {
                    self.feat_val(it);
                }
            }
            BuildFeatureValue::Object(entries) => {
                self.u8(8);
                self.obj_entries(entries);
            }
            BuildFeatureValue::Optional { inner_type, value } => {
                self.u8(9);
                self.opt_str(inner_type.as_deref());
                match value {
                    Some(inner) => {
                        self.u8(1);
                        self.feat_val(inner);
                    }
                    None => self.u8(0),
                }
            }
        }
    }

    fn obj_entries(&mut self, entries: &[(Option<String>, BuildFeatureValue)]) {
        self.u32(entries.len() as u32);
        for (k, v) in entries {
            self.opt_str(k.as_deref());
            self.feat_val(v);
        }
    }

    fn dep(&mut self, d: &EvaluatedDependency) {
        self.str(&d.alias);
        match &d.source {
            ConfigSource::Path(p) => {
                self.u8(0);
                self.str(p);
            }
            ConfigSource::Member(m) => {
                self.u8(1);
                self.str(m);
            }
            ConfigSource::Sysroot(s) => {
                self.u8(2);
                self.str(s);
            }
            ConfigSource::Locked { locator, digest } => {
                self.u8(3);
                self.str(locator);
                self.str(digest);
            }
        }
        self.opt_str(d.package.as_deref());
        self.opt_str(d.namespace.as_deref());
        self.opt_str(d.version.as_deref());
        self.u8(u8::from(d.optional));
        self.obj_entries(&d.features);
        self.u8(match d.default_features {
            None => 0,
            Some(false) => 1,
            Some(true) => 2,
        });
        self.str_vec(&d.legacy_features);
    }

    fn trace(&mut self, t: &ConfigDiscoveryTrace) {
        self.u32(t.selected_files.len() as u32);
        for (p, sha) in &t.selected_files {
            self.str(&p.to_string_lossy());
            self.bytes32(sha);
        }
        self.u32(t.absent_probes.len() as u32);
        for p in &t.absent_probes {
            self.str(&p.to_string_lossy());
        }
        self.u32(t.scanned_dirs.len() as u32);
        for (d, entries) in &t.scanned_dirs {
            self.str(&d.to_string_lossy());
            self.str_vec(entries);
        }
        self.u32(t.observed_env.len() as u32);
        for (k, v) in &t.observed_env {
            self.str(k);
            self.opt_str(v.as_deref());
        }
        let obs_bytes = encode_build_observations(&t.build_observations);
        self.slice(&obs_bytes);
    }
}

struct BinReader<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> BinReader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }

    fn u8(&mut self) -> Option<u8> {
        let b = *self.bytes.get(self.pos)?;
        self.pos += 1;
        Some(b)
    }

    fn u32(&mut self) -> Option<u32> {
        let s = self.bytes.get(self.pos..self.pos + 4)?;
        self.pos += 4;
        Some(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
    }

    fn u64(&mut self) -> Option<u64> {
        let s = self.bytes.get(self.pos..self.pos + 8)?;
        self.pos += 8;
        Some(u64::from_le_bytes([
            s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7],
        ]))
    }

    fn i64(&mut self) -> Option<i64> {
        Some(self.u64()? as i64)
    }

    fn i128(&mut self) -> Option<i128> {
        let s = self.bytes.get(self.pos..self.pos + 16)?;
        self.pos += 16;
        let mut arr = [0u8; 16];
        arr.copy_from_slice(s);
        Some(i128::from_le_bytes(arr))
    }

    fn bytes32(&mut self) -> Option<[u8; 32]> {
        let s = self.bytes.get(self.pos..self.pos + 32)?;
        self.pos += 32;
        let mut arr = [0u8; 32];
        arr.copy_from_slice(s);
        Some(arr)
    }

    fn slice(&mut self) -> Option<&'a [u8]> {
        let len = self.u32()? as usize;
        let end = self.pos.checked_add(len)?;
        let s = self.bytes.get(self.pos..end)?;
        self.pos = end;
        Some(s)
    }

    fn str(&mut self) -> Option<String> {
        std::str::from_utf8(self.slice()?).ok().map(str::to_owned)
    }

    fn opt_str(&mut self) -> Option<Option<String>> {
        match self.u8()? {
            0 => Some(None),
            1 => Some(Some(self.str()?)),
            _ => None,
        }
    }

    fn str_vec(&mut self) -> Option<Vec<String>> {
        let n = self.u32()? as usize;
        let mut out = Vec::with_capacity(n.min(1024));
        for _ in 0..n {
            out.push(self.str()?);
        }
        Some(out)
    }

    fn feat_val(&mut self) -> Option<BuildFeatureValue> {
        match self.u8()? {
            0 => Some(BuildFeatureValue::Unit),
            1 => Some(BuildFeatureValue::Bool(self.u8()? != 0)),
            2 => Some(BuildFeatureValue::Char(char::from_u32(self.u32()?)?)),
            3 => Some(BuildFeatureValue::Int {
                kind: BuildIntKind::from_tag(self.u8()?)?,
                value: self.i128()?,
            }),
            4 => Some(BuildFeatureValue::Float64Bits(self.u64()?)),
            5 => Some(BuildFeatureValue::Str(self.str()?)),
            6 => Some(BuildFeatureValue::Symbol(self.str()?)),
            7 => {
                let elem_type = self.opt_str()?;
                let n = self.u32()? as usize;
                let mut items = Vec::with_capacity(n.min(1024));
                for _ in 0..n {
                    items.push(self.feat_val()?);
                }
                Some(BuildFeatureValue::List { elem_type, items })
            }
            8 => Some(BuildFeatureValue::Object(self.obj_entries()?)),
            9 => {
                let inner_type = self.opt_str()?;
                let value = match self.u8()? {
                    0 => None,
                    1 => Some(Box::new(self.feat_val()?)),
                    _ => return None,
                };
                Some(BuildFeatureValue::Optional { inner_type, value })
            }
            _ => None,
        }
    }

    fn obj_entries(&mut self) -> Option<Vec<(Option<String>, BuildFeatureValue)>> {
        let n = self.u32()? as usize;
        let mut out = Vec::with_capacity(n.min(1024));
        for _ in 0..n {
            let k = self.opt_str()?;
            let v = self.feat_val()?;
            out.push((k, v));
        }
        Some(out)
    }

    fn dep(&mut self) -> Option<EvaluatedDependency> {
        let alias = self.str()?;
        let source = match self.u8()? {
            0 => ConfigSource::Path(self.str()?),
            1 => ConfigSource::Member(self.str()?),
            2 => ConfigSource::Sysroot(self.str()?),
            3 => ConfigSource::Locked {
                locator: self.str()?,
                digest: self.str()?,
            },
            _ => return None,
        };
        let package = self.opt_str()?;
        let namespace = self.opt_str()?;
        let version = self.opt_str()?;
        let optional = self.u8()? != 0;
        let features = self.obj_entries()?;
        let default_features = match self.u8()? {
            0 => None,
            1 => Some(false),
            2 => Some(true),
            _ => return None,
        };
        let legacy_features = self.str_vec()?;
        Some(EvaluatedDependency {
            alias,
            source,
            package,
            namespace,
            version,
            optional,
            features,
            default_features,
            legacy_features,
        })
    }

    fn trace(&mut self) -> Option<ConfigDiscoveryTrace> {
        let sf_n = self.u32()? as usize;
        let mut selected_files = Vec::with_capacity(sf_n.min(1024));
        for _ in 0..sf_n {
            selected_files.push((PathBuf::from(self.str()?), self.bytes32()?));
        }
        let ap_n = self.u32()? as usize;
        let mut absent_probes = Vec::with_capacity(ap_n.min(1024));
        for _ in 0..ap_n {
            absent_probes.push(PathBuf::from(self.str()?));
        }
        let sd_n = self.u32()? as usize;
        let mut scanned_dirs = Vec::with_capacity(sd_n.min(1024));
        for _ in 0..sd_n {
            scanned_dirs.push((PathBuf::from(self.str()?), self.str_vec()?));
        }
        let env_n = self.u32()? as usize;
        let mut observed_env = Vec::with_capacity(env_n.min(1024));
        for _ in 0..env_n {
            observed_env.push((self.str()?, self.opt_str()?));
        }
        let obs_slice = self.slice()?;
        let build_observations = decode_build_observations(obs_slice)?;
        Some(ConfigDiscoveryTrace {
            selected_files,
            absent_probes,
            scanned_dirs,
            observed_env,
            build_observations,
        })
    }
}

fn write_atomic_bytes(dest: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = dest.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent).map_err(|e| format!("cannot create '{}': {e}", parent.display()))?;
    let seq = CONFIG_TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp = parent.join(format!(".flcfg.tmp.{}.{seq}", std::process::id()));
    fs::write(&tmp, bytes).map_err(|e| format!("cannot write '{}': {e}", tmp.display()))?;
    fs::rename(&tmp, dest).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!(
            "cannot rename '{}' -> '{}': {e}",
            tmp.display(),
            dest.display()
        )
    })
}

fn save_cached_package_config(path: &Path, cfg: &EvaluatedPackageConfig) -> Result<(), String> {
    let mut w = BinWriter::new();
    w.0.extend_from_slice(b"FLCP");
    w.u32(CONFIG_CACHE_FORMAT_VERSION);
    w.u64(FLIMG_COMPILER_ABI_HASH);
    w.str(&cfg.manifest_path.to_string_lossy());
    w.str(&cfg.root_dir.to_string_lossy());
    w.str(&cfg.name);
    w.opt_str(cfg.version.as_deref());
    w.opt_str(cfg.namespace.as_deref());
    w.str(&cfg.kind);
    w.opt_str(cfg.entry.as_deref());
    w.str(&cfg.resolved_entry);
    w.u32(cfg.targets.len() as u32);
    for t in &cfg.targets {
        w.str(&t.name);
        w.str(&t.entry);
        w.str(&t.kind);
    }
    w.u32(cfg.examples.len() as u32);
    for ex in &cfg.examples {
        w.str(&ex.name);
        w.str(&ex.entry);
        w.str(&ex.kind);
    }
    w.u32(cfg.dependencies.len() as u32);
    for d in &cfg.dependencies {
        w.dep(d);
    }
    w.u32(cfg.dev_dependencies.len() as u32);
    for d in &cfg.dev_dependencies {
        w.dep(d);
    }
    w.u32(cfg.feature_params.len() as u32);
    for p in &cfg.feature_params {
        w.str(&p.name);
        w.str(&p.value_type);
        w.u8(u8::from(p.required));
        match p.min_i64 {
            Some(v) => {
                w.u8(1);
                w.i64(v);
            }
            None => w.u8(0),
        }
        match p.max_i64 {
            Some(v) => {
                w.u8(1);
                w.i64(v);
            }
            None => w.u8(0),
        }
        w.str_vec(&p.allowed_symbols);
    }
    w.str_vec(&cfg.default_features);
    w.opt_str(cfg.description.as_deref());
    w.opt_str(cfg.license.as_deref());
    w.str_vec(&cfg.authors);
    w.u8(match cfg.implicit_prelude {
        None => 0,
        Some(false) => 1,
        Some(true) => 2,
    });
    w.opt_str(cfg.build_mode.as_deref());
    w.u8(cfg.opt_level.unwrap_or(u8::MAX));
    w.u32(cfg.tasks.len() as u32);
    for t in &cfg.tasks {
        w.str(&t.id);
        w.str(&t.kind);
        w.str(&t.owner_package);
        w.str_vec(&t.depends_on);
        w.str_vec(&t.declared_inputs);
        w.str_vec(&t.expected_outputs);
        w.str_vec(&t.declared_outputs);
        match &t.action {
            EvaluatedTaskAction::None => w.u8(0),
            EvaluatedTaskAction::ShellCommand { program, args, cwd } => {
                w.u8(1);
                w.str(program);
                w.str_vec(args);
                w.opt_str(cwd.as_deref());
            }
            EvaluatedTaskAction::CopyArtifact { src, dst } => {
                w.u8(2);
                w.str(src);
                w.str(dst);
            }
            EvaluatedTaskAction::GenerateSource {
                module_path,
                out_path,
                content,
            } => {
                w.u8(3);
                w.str_vec(module_path);
                w.str(out_path);
                w.str(content);
            }
            EvaluatedTaskAction::PrepareMacro { entry_path } => {
                w.u8(4);
                w.str(entry_path);
            }
            EvaluatedTaskAction::CompileTarget => w.u8(5),
        }
    }
    w.obj_entries(&cfg.extra);
    w.u8(u8::from(cfg.used_legacy_adapter));
    w.bytes32(&cfg.semantic_config_digest);
    w.bytes32(&cfg.normalized_config_digest);
    w.trace(&cfg.trace);
    write_atomic_bytes(path, &w.0)
}

fn load_cached_package_config(path: &Path) -> Option<EvaluatedPackageConfig> {
    let bytes = fs::read(path).ok()?;
    if bytes.len() < 16 || &bytes[0..4] != b"FLCP" {
        return None;
    }
    let mut r = BinReader::new(&bytes[4..]);
    if r.u32()? != CONFIG_CACHE_FORMAT_VERSION || r.u64()? != FLIMG_COMPILER_ABI_HASH {
        return None;
    }
    let manifest_path = PathBuf::from(r.str()?);
    let root_dir = PathBuf::from(r.str()?);
    let name = r.str()?;
    let version = r.opt_str()?;
    let namespace = r.opt_str()?;
    let kind = r.str()?;
    let entry = r.opt_str()?;
    let resolved_entry = r.str()?;
    let tn = r.u32()? as usize;
    let mut targets = Vec::with_capacity(tn.min(1024));
    for _ in 0..tn {
        targets.push(EvaluatedNamedTarget {
            name: r.str()?,
            entry: r.str()?,
            kind: r.str()?,
        });
    }
    let en = r.u32()? as usize;
    let mut examples = Vec::with_capacity(en.min(1024));
    for _ in 0..en {
        examples.push(EvaluatedNamedTarget {
            name: r.str()?,
            entry: r.str()?,
            kind: r.str()?,
        });
    }
    let dn = r.u32()? as usize;
    let mut dependencies = Vec::with_capacity(dn.min(1024));
    for _ in 0..dn {
        dependencies.push(r.dep()?);
    }
    let ddn = r.u32()? as usize;
    let mut dev_dependencies = Vec::with_capacity(ddn.min(1024));
    for _ in 0..ddn {
        dev_dependencies.push(r.dep()?);
    }
    let fpn = r.u32()? as usize;
    let mut feature_params = Vec::with_capacity(fpn.min(1024));
    for _ in 0..fpn {
        let pname = r.str()?;
        let value_type = r.str()?;
        let required = r.u8()? != 0;
        let min_i64 = match r.u8()? {
            0 => None,
            1 => Some(r.i64()?),
            _ => return None,
        };
        let max_i64 = match r.u8()? {
            0 => None,
            1 => Some(r.i64()?),
            _ => return None,
        };
        let allowed_symbols = r.str_vec()?;
        feature_params.push(EvaluatedFeatureParam {
            name: pname,
            value_type,
            required,
            min_i64,
            max_i64,
            allowed_symbols,
        });
    }
    let default_features = r.str_vec()?;
    let description = r.opt_str()?;
    let license = r.opt_str()?;
    let authors = r.str_vec()?;
    let implicit_prelude = match r.u8()? {
        0 => None,
        1 => Some(false),
        2 => Some(true),
        _ => return None,
    };
    let build_mode = r.opt_str()?;
    let opt_raw = r.u8()?;
    let opt_level = (opt_raw != u8::MAX).then_some(opt_raw);
    let task_n = r.u32()? as usize;
    let mut tasks = Vec::with_capacity(task_n.min(1024));
    for _ in 0..task_n {
        let id = r.str()?;
        let tkind = r.str()?;
        let owner_package = r.str()?;
        let depends_on = r.str_vec()?;
        let declared_inputs = r.str_vec()?;
        let expected_outputs = r.str_vec()?;
        let declared_outputs = r.str_vec()?;
        let action = match r.u8()? {
            0 => EvaluatedTaskAction::None,
            1 => EvaluatedTaskAction::ShellCommand {
                program: r.str()?,
                args: r.str_vec()?,
                cwd: r.opt_str()?,
            },
            2 => EvaluatedTaskAction::CopyArtifact {
                src: r.str()?,
                dst: r.str()?,
            },
            3 => EvaluatedTaskAction::GenerateSource {
                module_path: r.str_vec()?,
                out_path: r.str()?,
                content: r.str()?,
            },
            4 => EvaluatedTaskAction::PrepareMacro {
                entry_path: r.str()?,
            },
            5 => EvaluatedTaskAction::CompileTarget,
            _ => return None,
        };
        tasks.push(EvaluatedTaskSpec {
            id,
            kind: tkind,
            owner_package,
            depends_on,
            declared_inputs,
            expected_outputs,
            declared_outputs,
            action,
        });
    }
    let extra = r.obj_entries()?;
    let used_legacy_adapter = r.u8()? != 0;
    let semantic_config_digest = r.bytes32()?;
    let normalized_config_digest = r.bytes32()?;
    let trace = r.trace()?;
    Some(EvaluatedPackageConfig {
        manifest_path,
        root_dir,
        name,
        version,
        namespace,
        kind,
        entry,
        resolved_entry,
        targets,
        examples,
        dependencies,
        dev_dependencies,
        feature_params,
        default_features,
        description,
        license,
        authors,
        implicit_prelude,
        build_mode,
        opt_level,
        tasks,
        extra,
        used_legacy_adapter,
        semantic_config_digest,
        normalized_config_digest,
        trace,
        cache_hit: true,
        output_unchanged_from_cache: false,
    })
}

fn save_cached_umbrella_config(path: &Path, umb: &EvaluatedUmbrellaConfig) -> Result<(), String> {
    let mut w = BinWriter::new();
    w.0.extend_from_slice(b"FLCU");
    w.u32(CONFIG_CACHE_FORMAT_VERSION);
    w.u64(FLIMG_COMPILER_ABI_HASH);
    w.str(&umb.manifest_path.to_string_lossy());
    w.str(&umb.root_dir.to_string_lossy());
    w.opt_str(umb.name.as_deref());
    w.str_vec(&umb.members);
    w.str_vec(&umb.exclude);
    w.str_vec(&umb.default_members);
    w.u32(umb.dependencies.len() as u32);
    for d in &umb.dependencies {
        w.dep(d);
    }
    w.obj_entries(&umb.extra);
    w.u8(u8::from(umb.used_legacy_adapter));
    w.bytes32(&umb.normalized_config_digest);
    w.trace(&umb.trace);
    write_atomic_bytes(path, &w.0)
}

fn load_cached_umbrella_config(path: &Path) -> Option<EvaluatedUmbrellaConfig> {
    let bytes = fs::read(path).ok()?;
    if bytes.len() < 16 || &bytes[0..4] != b"FLCU" {
        return None;
    }
    let mut r = BinReader::new(&bytes[4..]);
    if r.u32()? != CONFIG_CACHE_FORMAT_VERSION || r.u64()? != FLIMG_COMPILER_ABI_HASH {
        return None;
    }
    let manifest_path = PathBuf::from(r.str()?);
    let root_dir = PathBuf::from(r.str()?);
    let name = r.opt_str()?;
    let members = r.str_vec()?;
    let exclude = r.str_vec()?;
    let default_members = r.str_vec()?;
    let dn = r.u32()? as usize;
    let mut dependencies = Vec::with_capacity(dn.min(1024));
    for _ in 0..dn {
        dependencies.push(r.dep()?);
    }
    let extra = r.obj_entries()?;
    let used_legacy_adapter = r.u8()? != 0;
    let normalized_config_digest = r.bytes32()?;
    let trace = r.trace()?;
    Some(EvaluatedUmbrellaConfig {
        manifest_path,
        root_dir,
        name,
        members,
        exclude,
        default_members,
        dependencies,
        extra,
        used_legacy_adapter,
        normalized_config_digest,
        trace,
        cache_hit: true,
        output_unchanged_from_cache: false,
    })
}
