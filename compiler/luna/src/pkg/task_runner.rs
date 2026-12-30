//! Declarative build task DAG validation, deterministic content-addressed
//! execution cache, generated source registration, pre-parse macro scheduling,
//! concurrent execution under a shared worker budget, and strict failure
//! propagation (Proposal 0019 Stage D).
//!
//! Mirrors the Flurry `library/build/tasks/mod.fl` (`BuildDag`, `TaskSpec`,
//! `TaskKind`, `TaskAction`, `Artifact`, `InvalidationDep`, `CacheKey`) and
//! `library/build/generated/mod.fl` (`GeneratedRegistry`, `GeneratedEntry`)
//! data contracts on the Stage-0 driver side.

use crate::agent::overlay::{FileOverlays, materialize_overlay_workspace};
use crate::fcu_driver::{
    FcuBuildOptions, FlimgBuildContext, build_path_fcu, check_path_fcu_with_context,
    fcu_default_lto_mode, fcu_opt_level,
};
use crate::host::OptimizationLevel;
use crate::pkg::manifest::{
    ResolveOptions, TargetSelection, canonical_or_absolute, parse_package_manifest,
    resolve_graph_for_manifest,
};
use crate::pkg::sysroot::{SysrootContext, resolve_sysroot};
use anar::json::JsonValue;
use flurry_hash::Sha256;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

static ATOMIC_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

// ---------- Core Task & Artifact Data Model ----------

/// Stable task identifier inside a [`TaskDag`].
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TaskId(pub String);

impl TaskId {
    pub fn new(raw: impl Into<String>) -> Result<Self, TaskValidationError> {
        let s = raw.into();
        if s.trim().is_empty() {
            return Err(TaskValidationError::EmptyTaskId);
        }
        Ok(Self(s))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl From<&str> for TaskId {
    fn from(value: &str) -> Self {
        Self(value.to_owned())
    }
}

impl From<String> for TaskId {
    fn from(value: String) -> Self {
        Self(value)
    }
}

impl fmt::Display for TaskId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Phase/kind of work performed by a task node (mirrors `build.tasks.TaskKind`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskKind {
    PrepareMacro,
    GenerateSource,
    CompilePackage,
    LinkArtifact,
    CustomScript(String),
}

impl TaskKind {
    pub fn kind_name(&self) -> String {
        match self {
            Self::PrepareMacro => "prepare_macro".to_owned(),
            Self::GenerateSource => "generate_source".to_owned(),
            Self::CompilePackage => "compile_package".to_owned(),
            Self::LinkArtifact => "link_artifact".to_owned(),
            Self::CustomScript(name) => format!("custom_script:{name}"),
        }
    }
}

/// Execution outcome for one task in a [`TaskDag`] (mirrors `build.tasks.TaskStatus`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskStatus {
    Pending,
    CacheHit,
    ExecutedOk,
    Failed,
    BlockedByUpstream,
}

impl TaskStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::CacheHit => "cache_hit",
            Self::ExecutedOk => "executed_ok",
            Self::Failed => "failed",
            Self::BlockedByUpstream => "blocked_by_upstream",
        }
    }

    pub const fn is_ok(self) -> bool {
        matches!(self, Self::CacheHit | Self::ExecutedOk)
    }
}

/// Tracked invalidation dependency contributing to a task's [`CacheKey`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InvalidationDep {
    FileContentHash {
        path: String,
        sha256_hex: String,
    },
    EnvVarValue {
        name: String,
        observed: Option<String>,
    },
    TargetFeatureFlag {
        package_id: String,
        feature: String,
        observed: Option<bool>,
    },
    PackageModeFlag {
        package_id: String,
        mode: String,
    },
    ToolVersionStamp {
        tool_name: String,
        stamp: String,
    },
    UpstreamArtifactHash {
        upstream_task: String,
        artifact_path: String,
        sha256_hex: String,
    },
}

/// Content-addressed build cache key together with its observed invalidation deps.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CacheKey {
    pub digest_hex: String,
    pub request_fingerprint: String,
    pub deps: Vec<InvalidationDep>,
}

/// Category of an artifact produced by a task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArtifactKind {
    NativeSharedLibrary,
    NativeStaticLibrary,
    Executable,
    GeneratedSource,
    MacroArtifact,
    StagedFile,
    StagingReceipt,
    Custom(String),
}

impl ArtifactKind {
    pub fn as_str(&self) -> &str {
        match self {
            Self::NativeSharedLibrary => "native_shared_library",
            Self::NativeStaticLibrary => "native_static_library",
            Self::Executable => "executable",
            Self::GeneratedSource => "generated_source",
            Self::MacroArtifact => "macro_artifact",
            Self::StagedFile => "staged_file",
            Self::StagingReceipt => "staging_receipt",
            Self::Custom(s) => s.as_str(),
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw {
            "native_shared_library" => Self::NativeSharedLibrary,
            "native_static_library" => Self::NativeStaticLibrary,
            "executable" => Self::Executable,
            "generated_source" => Self::GeneratedSource,
            "macro_artifact" => Self::MacroArtifact,
            "staged_file" => Self::StagedFile,
            "staging_receipt" => Self::StagingReceipt,
            other => Self::Custom(other.to_owned()),
        }
    }
}

/// Materialized output artifact of a task (mirrors `build.tasks.Artifact`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Artifact {
    pub name: String,
    pub kind: ArtifactKind,
    pub output_path: String,
    pub content_hash_hex: String,
    pub size_bytes: u64,
}

/// Executable or declarative action carried by a [`TaskSpec`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskAction {
    None,
    /// Run an external tool subprocess. Supports `${SANDBOX}` and `${WORKSPACE}`
    /// placeholders inside `args`, `cwd`, and `env`.
    ShellCommand {
        program: String,
        args: Vec<String>,
        cwd: Option<String>,
        env: BTreeMap<String, String>,
    },
    /// Copy an artifact atomically (`temp + rename`) into a sandbox-contained `dst`.
    /// `src` is resolved first inside `sandbox_root`, then inside `workspace_root`.
    CopyArtifact {
        src: String,
        dst: String,
        executable: bool,
    },
    /// Emit a validated Flurry `.fl` source into the sandboxed generated output
    /// root and register its logical module path in [`GeneratedRegistry`].
    GenerateSource {
        module_path: Vec<String>,
        out_path: String,
        content: String,
    },
    /// Prepare a construction macro strictly ahead of consumer package parsing.
    /// Statically rejects preparation cycles `consumer -> task -> consumer`.
    PrepareMacro {
        entry_path: String,
        consumer_package: String,
        macro_name: String,
        produced_module_path: Option<Vec<String>>,
        generated_out_path: Option<String>,
        emitted_source: Option<String>,
    },
    /// Compile or check a Flurry package/entry through the real Stage-0 FCU
    /// frontend, automatically mounting upstream generated modules pre-parse.
    CompileTarget {
        manifest_or_entry: String,
        out_path: String,
        release: bool,
        sysroot: Option<PathBuf>,
        include_dev: bool,
        check_only: bool,
    },
    /// Verify all required staged artifacts exist inside the sandbox and write
    /// an atomic JSON readiness receipt.
    SealStagingDir {
        required_files: Vec<String>,
        receipt_path: String,
    },
}

impl TaskAction {
    pub const fn action_kind_name(&self) -> &'static str {
        match self {
            Self::None => "none",
            Self::ShellCommand { .. } => "shell_command",
            Self::CopyArtifact { .. } => "copy_artifact",
            Self::GenerateSource { .. } => "generate_source",
            Self::PrepareMacro { .. } => "prepare_macro",
            Self::CompileTarget { .. } => "compile_target",
            Self::SealStagingDir { .. } => "seal_staging_dir",
        }
    }

    /// Any output path implied directly by this action (in addition to `declared_outputs`).
    pub fn implied_output_path(&self) -> Option<&str> {
        match self {
            Self::CopyArtifact { dst, .. } => Some(dst.as_str()),
            Self::GenerateSource { out_path, .. } => Some(out_path.as_str()),
            Self::PrepareMacro {
                generated_out_path, ..
            } => generated_out_path.as_deref(),
            Self::CompileTarget { out_path, .. } => Some(out_path.as_str()),
            Self::SealStagingDir { receipt_path, .. } => Some(receipt_path.as_str()),
            Self::None | Self::ShellCommand { .. } => None,
        }
    }
}

/// Declarative build task node (mirrors `build.tasks.TaskSpec`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskSpec {
    pub id: TaskId,
    pub kind: TaskKind,
    pub owner_package: String,
    pub target_triple: String,
    pub depends_on: Vec<TaskId>,
    pub declared_inputs: Vec<String>,
    pub expected_outputs: Vec<ArtifactKind>,
    pub declared_outputs: Vec<String>,
    pub tracked_env_vars: Vec<String>,
    pub tool_stamps: BTreeMap<String, String>,
    pub action: TaskAction,
}

impl TaskSpec {
    pub fn new(
        id: impl Into<TaskId>,
        kind: TaskKind,
        owner_package: impl Into<String>,
        action: TaskAction,
    ) -> Self {
        Self {
            id: id.into(),
            kind,
            owner_package: owner_package.into(),
            target_triple: host_target_triple(),
            depends_on: Vec::new(),
            declared_inputs: Vec::new(),
            expected_outputs: Vec::new(),
            declared_outputs: Vec::new(),
            tracked_env_vars: Vec::new(),
            tool_stamps: BTreeMap::new(),
            action,
        }
    }

    pub fn with_depends_on(mut self, deps: impl IntoIterator<Item = impl Into<TaskId>>) -> Self {
        self.depends_on = deps.into_iter().map(Into::into).collect();
        self
    }

    pub fn with_inputs(mut self, inputs: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.declared_inputs = inputs.into_iter().map(Into::into).collect();
        self
    }

    pub fn with_outputs(mut self, outputs: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.declared_outputs = outputs.into_iter().map(Into::into).collect();
        self
    }

    pub fn with_expected_outputs(mut self, kinds: impl IntoIterator<Item = ArtifactKind>) -> Self {
        self.expected_outputs = kinds.into_iter().collect();
        self
    }

    pub fn with_tracked_env(mut self, vars: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.tracked_env_vars = vars.into_iter().map(Into::into).collect();
        self
    }

    pub fn with_tool_stamp(mut self, tool: impl Into<String>, stamp: impl Into<String>) -> Self {
        self.tool_stamps.insert(tool.into(), stamp.into());
        self
    }

    pub fn with_target_triple(mut self, triple: impl Into<String>) -> Self {
        self.target_triple = triple.into();
        self
    }

    /// Return all unique output paths declared on this task or implied by its action.
    pub fn all_output_paths(&self) -> Vec<String> {
        let mut out = Vec::new();
        for p in &self.declared_outputs {
            if !out.contains(p) {
                out.push(p.clone());
            }
        }
        if let Some(implied) = self.action.implied_output_path()
            && !implied.is_empty()
            && !out.iter().any(|p| p == implied)
        {
            out.push(implied.to_owned());
        }
        out
    }
}

// ---------- Generated Source Registry (mirrors `build.generated`) ----------

/// Validated generated Flurry source registered by a producer task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GeneratedEntry {
    pub producer_task: TaskId,
    pub owner_package: String,
    pub target_triple: String,
    pub logical_module_path: Vec<String>,
    pub relative_out_path: String,
    pub absolute_out_path: PathBuf,
    pub content_sha256: String,
    pub content_text: String,
}

impl GeneratedEntry {
    pub fn dotted_module_path(&self) -> String {
        self.logical_module_path.join(".")
    }
}

/// Registry collecting generated Flurry sources for pre-parse frontend registration.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GeneratedRegistry {
    pub entries: Vec<GeneratedEntry>,
}

impl GeneratedRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&mut self, entry: GeneratedEntry) -> Result<(), TaskValidationError> {
        validate_sandbox_relative_path(entry.producer_task.as_str(), &entry.relative_out_path)?;
        validate_module_path(entry.producer_task.as_str(), &entry.logical_module_path)?;
        let norm_rel = normalize_sandbox_key(&entry.relative_out_path);
        if let Some(existing) = self
            .entries
            .iter()
            .find(|e| normalize_sandbox_key(&e.relative_out_path) == norm_rel)
        {
            return Err(TaskValidationError::DuplicateOutputPath {
                path: entry.relative_out_path,
                first_task: existing.producer_task.0.clone(),
                second_task: entry.producer_task.0,
            });
        }
        if let Some(existing) = self.entries.iter().find(|e| {
            e.owner_package == entry.owner_package
                && e.logical_module_path == entry.logical_module_path
        }) {
            return Err(TaskValidationError::DuplicateGeneratedModule {
                package: entry.owner_package,
                module_path: entry.logical_module_path.join("."),
                first_task: existing.producer_task.0.clone(),
                second_task: entry.producer_task.0,
            });
        }
        self.entries.push(entry);
        Ok(())
    }

    /// Return a map of `logical.module.path -> materialized absolute path` for a package.
    pub fn module_map_for_package(&self, package: &str) -> BTreeMap<String, PathBuf> {
        self.entries
            .iter()
            .filter(|e| e.owner_package == package)
            .map(|e| (e.dotted_module_path(), e.absolute_out_path.clone()))
            .collect()
    }

    /// Return all entries owned by `package`.
    pub fn entries_for_package(&self, package: &str) -> Vec<&GeneratedEntry> {
        self.entries
            .iter()
            .filter(|e| e.owner_package == package)
            .collect()
    }
}

// ---------- Static Validation & Sandbox Containment ----------

/// Static validation error raised before any task is scheduled or executed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskValidationError {
    EmptyTaskId,
    DuplicateTaskId {
        task: String,
    },
    MissingUpstream {
        task: String,
        upstream: String,
    },
    CyclicDependency {
        cycle: Vec<String>,
    },
    PreparationCycle {
        cycle: Vec<String>,
    },
    DuplicateOutputPath {
        path: String,
        first_task: String,
        second_task: String,
    },
    DuplicateGeneratedModule {
        package: String,
        module_path: String,
        first_task: String,
        second_task: String,
    },
    SandboxViolation {
        task: String,
        path: String,
        reason: String,
    },
    InvalidModulePath {
        task: String,
        reason: String,
    },
}

impl fmt::Display for TaskValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyTaskId => write!(f, "task id must not be empty"),
            Self::DuplicateTaskId { task } => write!(f, "duplicate task id '{task}' in BuildDag"),
            Self::MissingUpstream { task, upstream } => write!(
                f,
                "task '{task}' depends on missing upstream producer '{upstream}'"
            ),
            Self::CyclicDependency { cycle } => {
                write!(f, "cyclic task dependency detected: {}", cycle.join(" -> "))
            }
            Self::PreparationCycle { cycle } => {
                write!(
                    f,
                    "cyclic pre-parse macro preparation detected: {}",
                    cycle.join(" -> ")
                )
            }
            Self::DuplicateOutputPath {
                path,
                first_task,
                second_task,
            } => write!(
                f,
                "duplicate declared output path '{path}' claimed by both '{first_task}' and '{second_task}'"
            ),
            Self::DuplicateGeneratedModule {
                package,
                module_path,
                first_task,
                second_task,
            } => write!(
                f,
                "duplicate generated module '{module_path}' in package '{package}' produced by both '{first_task}' and '{second_task}'"
            ),
            Self::SandboxViolation { task, path, reason } => write!(
                f,
                "sandbox violation in task '{task}' for output path '{path}': {reason}"
            ),
            Self::InvalidModulePath { task, reason } => {
                write!(
                    f,
                    "invalid generated module path in task '{task}': {reason}"
                )
            }
        }
    }
}

/// Strictly validate that `raw_path` is a safe sandbox-relative output path.
///
/// Rejects:
/// - empty paths
/// - NUL (`\0`) bytes
/// - leading `/` or `\`
/// - Windows drive prefixes (e.g. `C:...`)
/// - any `..` parent traversal segment (with `/` or `\` separators)
pub fn validate_sandbox_relative_path(
    task: &str,
    raw_path: &str,
) -> Result<String, TaskValidationError> {
    if raw_path.is_empty() {
        return Err(TaskValidationError::SandboxViolation {
            task: task.to_owned(),
            path: raw_path.to_owned(),
            reason: "output path must not be empty".to_owned(),
        });
    }
    let bytes = raw_path.as_bytes();
    if bytes.contains(&0) {
        return Err(TaskValidationError::SandboxViolation {
            task: task.to_owned(),
            path: raw_path.to_owned(),
            reason: "output path must not contain NUL bytes".to_owned(),
        });
    }
    if bytes[0] == b'/' || bytes[0] == b'\\' {
        return Err(TaskValidationError::SandboxViolation {
            task: task.to_owned(),
            path: raw_path.to_owned(),
            reason: "output path must be relative (leading path separator forbidden)".to_owned(),
        });
    }
    if bytes.len() >= 2 && bytes[1] == b':' {
        return Err(TaskValidationError::SandboxViolation {
            task: task.to_owned(),
            path: raw_path.to_owned(),
            reason: "output path must not contain a drive prefix".to_owned(),
        });
    }
    let mut normalized_segments: Vec<&str> = Vec::new();
    for seg in raw_path.split(['/', '\\']) {
        if seg == ".." {
            return Err(TaskValidationError::SandboxViolation {
                task: task.to_owned(),
                path: raw_path.to_owned(),
                reason: "parent directory traversal (`..`) escapes sandbox".to_owned(),
            });
        }
        if !seg.is_empty() && seg != "." {
            normalized_segments.push(seg);
        }
    }
    if normalized_segments.is_empty() {
        return Err(TaskValidationError::SandboxViolation {
            task: task.to_owned(),
            path: raw_path.to_owned(),
            reason: "output path resolves to sandbox root rather than a file".to_owned(),
        });
    }
    Ok(normalized_segments.join("/"))
}

fn normalize_sandbox_key(raw_path: &str) -> String {
    raw_path
        .split(['/', '\\'])
        .filter(|s| !s.is_empty() && *s != ".")
        .collect::<Vec<_>>()
        .join("/")
}

fn validate_module_path(task: &str, segments: &[String]) -> Result<(), TaskValidationError> {
    if segments.is_empty() {
        return Err(TaskValidationError::InvalidModulePath {
            task: task.to_owned(),
            reason: "logical module path must not be empty".to_owned(),
        });
    }
    for seg in segments {
        let mut chars = seg.chars();
        let Some(first) = chars.next() else {
            return Err(TaskValidationError::InvalidModulePath {
                task: task.to_owned(),
                reason: "module path segment must not be empty".to_owned(),
            });
        };
        if !(first.is_ascii_alphabetic() || first == '_')
            || !chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
        {
            return Err(TaskValidationError::InvalidModulePath {
                task: task.to_owned(),
                reason: format!("segment '{seg}' is not a valid Flurry identifier"),
            });
        }
    }
    Ok(())
}

// ---------- Declarative Task DAG ----------

/// Acyclic build task graph supporting static validation, pre-parse macro
/// scheduling, concurrent execution, and strict failure propagation.
#[derive(Debug, Clone, Default)]
pub struct TaskDag {
    pub tasks: Vec<TaskSpec>,
}

impl TaskDag {
    pub fn empty() -> Self {
        Self::default()
    }

    pub fn add_task(&mut self, spec: TaskSpec) -> &mut Self {
        self.tasks.push(spec);
        self
    }

    pub fn find_task(&self, id: &TaskId) -> Option<&TaskSpec> {
        self.tasks.iter().find(|t| &t.id == id)
    }

    /// Statically validate the entire DAG BEFORE running any task:
    /// 1. Non-empty, unique task IDs.
    /// 2. All declared upstream task producers exist.
    /// 3. Sandbox path containment & output-path uniqueness across all tasks.
    /// 4. Generated module path validity & uniqueness.
    /// 5. Explicit cycle detection with exact directed cycle path (`a -> b -> a`).
    /// 6. Pre-parse macro preparation ordering & preparation cycle detection
    ///    (`consumer -> macro_task -> consumer`).
    ///
    /// Returns a deterministic upstream-first topological order of [`TaskId`]s.
    pub fn validate(&self) -> Result<Vec<TaskId>, TaskValidationError> {
        let mut id_to_idx: BTreeMap<&str, usize> = BTreeMap::new();
        for (idx, task) in self.tasks.iter().enumerate() {
            if task.id.0.trim().is_empty() {
                return Err(TaskValidationError::EmptyTaskId);
            }
            if id_to_idx.insert(task.id.as_str(), idx).is_some() {
                return Err(TaskValidationError::DuplicateTaskId {
                    task: task.id.0.clone(),
                });
            }
        }

        // Check missing upstreams, sandbox containment, output uniqueness, and module uniqueness.
        let mut claimed_outputs: BTreeMap<String, String> = BTreeMap::new();
        let mut claimed_modules: BTreeMap<(String, String), String> = BTreeMap::new();

        for task in &self.tasks {
            for dep in &task.depends_on {
                if !id_to_idx.contains_key(dep.as_str()) {
                    return Err(TaskValidationError::MissingUpstream {
                        task: task.id.0.clone(),
                        upstream: dep.0.clone(),
                    });
                }
            }

            for out in task.all_output_paths() {
                let norm = validate_sandbox_relative_path(task.id.as_str(), &out)?;
                if let Some(prev_task) = claimed_outputs.insert(norm, task.id.0.clone()) {
                    return Err(TaskValidationError::DuplicateOutputPath {
                        path: out,
                        first_task: prev_task,
                        second_task: task.id.0.clone(),
                    });
                }
            }

            match &task.action {
                TaskAction::GenerateSource {
                    module_path,
                    out_path,
                    ..
                } => {
                    validate_sandbox_relative_path(task.id.as_str(), out_path)?;
                    validate_module_path(task.id.as_str(), module_path)?;
                    let key = (task.owner_package.clone(), module_path.join("."));
                    if let Some(prev) = claimed_modules.insert(key.clone(), task.id.0.clone()) {
                        return Err(TaskValidationError::DuplicateGeneratedModule {
                            package: key.0,
                            module_path: key.1,
                            first_task: prev,
                            second_task: task.id.0.clone(),
                        });
                    }
                }
                TaskAction::PrepareMacro {
                    consumer_package,
                    produced_module_path,
                    generated_out_path,
                    ..
                } => {
                    if let Some(out_path) = generated_out_path {
                        validate_sandbox_relative_path(task.id.as_str(), out_path)?;
                    }
                    if let Some(mod_path) = produced_module_path {
                        validate_module_path(task.id.as_str(), mod_path)?;
                        let key = (consumer_package.clone(), mod_path.join("."));
                        if let Some(prev) = claimed_modules.insert(key.clone(), task.id.0.clone()) {
                            return Err(TaskValidationError::DuplicateGeneratedModule {
                                package: key.0,
                                module_path: key.1,
                                first_task: prev,
                                second_task: task.id.0.clone(),
                            });
                        }
                    }
                }
                TaskAction::CopyArtifact { dst, .. } => {
                    validate_sandbox_relative_path(task.id.as_str(), dst)?;
                }
                TaskAction::CompileTarget { out_path, .. } => {
                    validate_sandbox_relative_path(task.id.as_str(), out_path)?;
                }
                TaskAction::SealStagingDir {
                    required_files,
                    receipt_path,
                } => {
                    validate_sandbox_relative_path(task.id.as_str(), receipt_path)?;
                    for req in required_files {
                        validate_sandbox_relative_path(task.id.as_str(), req)?;
                    }
                }
                TaskAction::None | TaskAction::ShellCommand { .. } => {}
            }
        }

        // 1. Check explicit edges for cycles first.
        let explicit_edges = self.build_effective_edges(&id_to_idx, false);
        if let Some(cycle) = find_directed_cycle(&self.tasks, &explicit_edges) {
            return Err(TaskValidationError::CyclicDependency { cycle });
        }

        // 2. Enforce pre-parse macro preparation ordering:
        //    every CompilePackage/CompileTarget task for `consumer_package` must run
        //    AFTER any `PrepareMacro` task targeting `consumer_package`.
        //    If adding that implicit pre-parse edge creates a cycle, report a
        //    `PreparationCycle` with the exact directed cycle path (`consumer -> macro -> consumer`).
        let effective_edges = self.build_effective_edges(&id_to_idx, true);
        if let Some(cycle) = find_directed_cycle(&self.tasks, &effective_edges) {
            return Err(TaskValidationError::PreparationCycle { cycle });
        }

        // 3. Deterministic topological order (upstream first).
        let order_indices = topo_sort_indices(&self.tasks, &effective_edges);
        Ok(order_indices
            .into_iter()
            .map(|i| self.tasks[i].id.clone())
            .collect())
    }

    /// Build adjacency list `deps_of[task_idx] = [upstream_indices]`.
    fn build_effective_edges(
        &self,
        id_to_idx: &BTreeMap<&str, usize>,
        include_preparse_macro_edges: bool,
    ) -> Vec<Vec<usize>> {
        let mut deps_of: Vec<Vec<usize>> = vec![Vec::new(); self.tasks.len()];
        for (idx, task) in self.tasks.iter().enumerate() {
            for dep in &task.depends_on {
                if let Some(&up_idx) = id_to_idx.get(dep.as_str())
                    && !deps_of[idx].contains(&up_idx)
                {
                    deps_of[idx].push(up_idx);
                }
            }
        }

        if include_preparse_macro_edges {
            // Collect all PrepareMacro tasks by consumer package name.
            let mut macro_tasks_by_consumer: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
            for (idx, task) in self.tasks.iter().enumerate() {
                if let TaskAction::PrepareMacro {
                    consumer_package, ..
                } = &task.action
                {
                    macro_tasks_by_consumer
                        .entry(consumer_package.as_str())
                        .or_default()
                        .push(idx);
                }
            }
            for (idx, task) in self.tasks.iter().enumerate() {
                let is_consumer_compile = matches!(task.kind, TaskKind::CompilePackage)
                    || matches!(task.action, TaskAction::CompileTarget { .. });
                if !is_consumer_compile {
                    continue;
                }
                if let Some(macro_indices) =
                    macro_tasks_by_consumer.get(task.owner_package.as_str())
                {
                    for &m_idx in macro_indices {
                        if m_idx != idx && !deps_of[idx].contains(&m_idx) {
                            deps_of[idx].push(m_idx);
                        }
                    }
                }
            }
        }

        for list in &mut deps_of {
            list.sort_by(|&a, &b| self.tasks[a].id.cmp(&self.tasks[b].id));
        }
        deps_of
    }
}

/// DFS cycle finder returning the exact directed cycle `a -> b -> ... -> a`
/// following `consumer -> dependency` edges.
fn find_directed_cycle(tasks: &[TaskSpec], deps_of: &[Vec<usize>]) -> Option<Vec<String>> {
    let n = tasks.len();
    let mut state = vec![0u8; n]; // 0 = unvisited, 1 = visiting, 2 = done
    let mut stack: Vec<usize> = Vec::new();

    let mut roots: Vec<usize> = (0..n).collect();
    roots.sort_by(|&a, &b| tasks[a].id.cmp(&tasks[b].id));

    fn dfs(
        u: usize,
        tasks: &[TaskSpec],
        deps_of: &[Vec<usize>],
        state: &mut [u8],
        stack: &mut Vec<usize>,
    ) -> Option<Vec<String>> {
        state[u] = 1;
        stack.push(u);
        for &v in &deps_of[u] {
            if state[v] == 1 {
                let start = stack.iter().position(|&x| x == v).unwrap_or(0);
                let mut cycle: Vec<String> = stack[start..]
                    .iter()
                    .map(|&i| tasks[i].id.0.clone())
                    .collect();
                cycle.push(tasks[v].id.0.clone());
                return Some(cycle);
            }
            if state[v] == 0
                && let Some(cycle) = dfs(v, tasks, deps_of, state, stack)
            {
                return Some(cycle);
            }
        }
        stack.pop();
        state[u] = 2;
        None
    }

    for r in roots {
        if state[r] == 0
            && let Some(cycle) = dfs(r, tasks, deps_of, &mut state, &mut stack)
        {
            return Some(cycle);
        }
    }
    None
}

fn topo_sort_indices(tasks: &[TaskSpec], deps_of: &[Vec<usize>]) -> Vec<usize> {
    let n = tasks.len();
    let mut indegree: Vec<usize> = deps_of.iter().map(Vec::len).collect();
    let mut dependents: Vec<Vec<usize>> = vec![Vec::new(); n];
    for (u, ups) in deps_of.iter().enumerate() {
        for &up in ups {
            dependents[up].push(u);
        }
    }
    let mut ready: BTreeSet<(String, usize)> = BTreeSet::new();
    for i in 0..n {
        if indegree[i] == 0 {
            ready.insert((tasks[i].id.0.clone(), i));
        }
    }
    let mut order = Vec::with_capacity(n);
    while let Some((_, u)) = ready.pop_first() {
        order.push(u);
        for &down in &dependents[u] {
            indegree[down] = indegree[down].saturating_sub(1);
            if indegree[down] == 0 {
                ready.insert((tasks[down].id.0.clone(), down));
            }
        }
    }
    order
}

// ---------- Task Execution Configuration & Reports ----------

/// Runtime configuration for executing a [`TaskDag`].
#[derive(Debug, Clone)]
pub struct TaskExecutionConfig {
    pub workspace_root: PathBuf,
    pub sandbox_root: PathBuf,
    pub cache_dir: PathBuf,
    pub sysroot: Option<PathBuf>,
    pub max_workers: usize,
    pub env_overrides: BTreeMap<String, String>,
}

impl TaskExecutionConfig {
    pub fn new(workspace_root: PathBuf, sandbox_root: PathBuf, cache_dir: PathBuf) -> Self {
        let default_workers = std::thread::available_parallelism()
            .map(|n| n.get().clamp(1, 8))
            .unwrap_or(4);
        Self {
            workspace_root,
            sandbox_root,
            cache_dir,
            sysroot: None,
            max_workers: default_workers,
            env_overrides: BTreeMap::new(),
        }
    }
}

/// Execution record for a single task (mirrors `build.tasks.TaskResult`).
#[derive(Debug, Clone)]
pub struct TaskResult {
    pub id: TaskId,
    pub status: TaskStatus,
    pub cache_key: CacheKey,
    pub artifacts: Vec<Artifact>,
    pub diagnostics: Vec<String>,
    pub wave_index: usize,
    pub duration_ms: f64,
}

/// Complete report produced by [`execute_task_dag`].
#[derive(Debug, Clone)]
pub struct DagExecutionReport {
    pub ok: bool,
    pub topo_order: Vec<TaskId>,
    pub results: BTreeMap<TaskId, TaskResult>,
    pub generated_registry: GeneratedRegistry,
    pub failed_edges: Vec<String>,
    pub invalidated_stale_paths: Vec<PathBuf>,
    pub executed_count: usize,
    pub cache_hit_count: usize,
    pub failed_count: usize,
    pub blocked_count: usize,
    pub total_duration_ms: f64,
}

impl DagExecutionReport {
    pub fn result(&self, id: &str) -> Option<&TaskResult> {
        self.results.get(&TaskId(id.to_owned()))
    }

    pub fn status(&self, id: &str) -> Option<TaskStatus> {
        self.result(id).map(|r| r.status)
    }
}

// ---------- Cache Key Computation & Persistent Task Cache ----------

#[derive(Debug, Clone)]
struct CachedTaskRecord {
    digest_hex: String,
    artifacts: Vec<Artifact>,
    generated_entries: Vec<CachedGeneratedEntry>,
}

#[derive(Debug, Clone)]
struct CachedGeneratedEntry {
    owner_package: String,
    target_triple: String,
    logical_module_path: Vec<String>,
    relative_out_path: String,
    content_sha256: String,
}

fn cache_entry_path(cache_dir: &Path, task_id: &TaskId, digest_hex: &str) -> PathBuf {
    let safe_id: String = task_id
        .0
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let prefix = &digest_hex[..digest_hex.len().min(16)];
    cache_dir
        .join("tasks")
        .join(format!("{safe_id}-{prefix}.json"))
}

fn compute_task_cache_key(
    task: &TaskSpec,
    upstream_results: &BTreeMap<TaskId, TaskResult>,
    cfg: &TaskExecutionConfig,
) -> Result<CacheKey, String> {
    let mut hasher = Sha256::new();
    let mut req_hasher = Sha256::new();
    let mut deps = Vec::new();

    hasher.update(b"luna-task-cache-v1\0");
    hasher.update_str(task.id.as_str());
    hasher.update_str(&task.kind.kind_name());
    hasher.update_str(&task.owner_package);
    hasher.update_str(&task.target_triple);

    req_hasher.update(b"luna-task-req-v1\0");
    req_hasher.update_str(task.id.as_str());
    req_hasher.update_str(&task.owner_package);
    req_hasher.update_str(&task.target_triple);

    // Hash action details deterministically.
    hash_action(&mut hasher, &task.action);

    // Hash declared outputs list.
    let outputs = task.all_output_paths();
    hasher.update_u64(outputs.len() as u64);
    for out in &outputs {
        hasher.update_str(out);
    }

    // Hash declared input files/directories deterministically.
    let mut sorted_inputs = task.declared_inputs.clone();
    sorted_inputs.sort();
    sorted_inputs.dedup();
    hasher.update_u64(sorted_inputs.len() as u64);
    for input_rel in &sorted_inputs {
        let resolved = resolve_input_path(input_rel, &cfg.sandbox_root, &cfg.workspace_root);
        let sha = hash_path_contents(&resolved)?;
        hasher.update_str(input_rel);
        hasher.update_str(&sha);
        deps.push(InvalidationDep::FileContentHash {
            path: input_rel.clone(),
            sha256_hex: sha,
        });
    }

    // For CopyArtifact, also hash source file content if not already in declared_inputs.
    if let TaskAction::CopyArtifact { src, .. } = &task.action
        && !sorted_inputs.contains(src)
    {
        let resolved = resolve_input_path(src, &cfg.sandbox_root, &cfg.workspace_root);
        let sha = hash_path_contents(&resolved)?;
        hasher.update_str("copy_src");
        hasher.update_str(src);
        hasher.update_str(&sha);
        deps.push(InvalidationDep::FileContentHash {
            path: src.clone(),
            sha256_hex: sha,
        });
    }

    // For PrepareMacro, hash the macro entry file content.
    if let TaskAction::PrepareMacro { entry_path, .. } = &task.action
        && !sorted_inputs.contains(entry_path)
    {
        let resolved = resolve_input_path(entry_path, &cfg.sandbox_root, &cfg.workspace_root);
        let sha = hash_path_contents(&resolved)?;
        hasher.update_str("macro_entry");
        hasher.update_str(entry_path);
        hasher.update_str(&sha);
        deps.push(InvalidationDep::FileContentHash {
            path: entry_path.clone(),
            sha256_hex: sha,
        });
    }

    // For CompileTarget, hash the target package's manifest + owned `.fl` sources!
    if let TaskAction::CompileTarget {
        manifest_or_entry, ..
    } = &task.action
    {
        let resolved =
            resolve_input_path(manifest_or_entry, &cfg.sandbox_root, &cfg.workspace_root);
        let pkg_sha = hash_compile_target_sources(&resolved)?;
        hasher.update_str("compile_target_sources");
        hasher.update_str(&pkg_sha);
        deps.push(InvalidationDep::FileContentHash {
            path: manifest_or_entry.clone(),
            sha256_hex: pkg_sha,
        });
    }

    // For SealStagingDir, hash all required staged files.
    if let TaskAction::SealStagingDir { required_files, .. } = &task.action {
        let mut sorted_req = required_files.clone();
        sorted_req.sort();
        for req in &sorted_req {
            let resolved = cfg.sandbox_root.join(normalize_sandbox_key(req));
            let sha = hash_path_contents(&resolved)?;
            hasher.update_str("seal_req");
            hasher.update_str(req);
            hasher.update_str(&sha);
            deps.push(InvalidationDep::FileContentHash {
                path: req.clone(),
                sha256_hex: sha,
            });
        }
    }

    // Hash upstream cache keys and artifact digests.
    let mut sorted_deps = task.depends_on.clone();
    sorted_deps.sort();
    hasher.update_u64(sorted_deps.len() as u64);
    for up_id in &sorted_deps {
        hasher.update_str(up_id.as_str());
        if let Some(up_res) = upstream_results.get(up_id) {
            hasher.update_str(&up_res.cache_key.digest_hex);
            for art in &up_res.artifacts {
                hasher.update_str(&art.output_path);
                hasher.update_str(&art.content_hash_hex);
                deps.push(InvalidationDep::UpstreamArtifactHash {
                    upstream_task: up_id.0.clone(),
                    artifact_path: art.output_path.clone(),
                    sha256_hex: art.content_hash_hex.clone(),
                });
            }
        }
    }

    // Hash tracked environment variables.
    let mut sorted_envs = task.tracked_env_vars.clone();
    sorted_envs.sort();
    sorted_envs.dedup();
    hasher.update_u64(sorted_envs.len() as u64);
    for name in &sorted_envs {
        let observed = cfg
            .env_overrides
            .get(name)
            .cloned()
            .or_else(|| std::env::var(name).ok());
        hasher.update_str(name);
        match &observed {
            Some(v) => {
                hasher.update_bool(true);
                hasher.update_str(v);
            }
            None => hasher.update_bool(false),
        }
        deps.push(InvalidationDep::EnvVarValue {
            name: name.clone(),
            observed,
        });
    }

    // Hash declared tool version stamps.
    hasher.update_u64(task.tool_stamps.len() as u64);
    for (tool, stamp) in &task.tool_stamps {
        hasher.update_str(tool);
        hasher.update_str(stamp);
        deps.push(InvalidationDep::ToolVersionStamp {
            tool_name: tool.clone(),
            stamp: stamp.clone(),
        });
    }

    Ok(CacheKey {
        digest_hex: hex_encode(&hasher.finalize()),
        request_fingerprint: hex_encode(&req_hasher.finalize()),
        deps,
    })
}

fn hash_action(hasher: &mut Sha256, action: &TaskAction) {
    hasher.update_str(action.action_kind_name());
    match action {
        TaskAction::None => {}
        TaskAction::ShellCommand {
            program,
            args,
            cwd,
            env,
        } => {
            hasher.update_str(program);
            hasher.update_u64(args.len() as u64);
            for a in args {
                hasher.update_str(a);
            }
            hasher.update_str(cwd.as_deref().unwrap_or(""));
            hasher.update_u64(env.len() as u64);
            for (k, v) in env {
                hasher.update_str(k);
                hasher.update_str(v);
            }
        }
        TaskAction::CopyArtifact {
            src,
            dst,
            executable,
        } => {
            hasher.update_str(src);
            hasher.update_str(dst);
            hasher.update_bool(*executable);
        }
        TaskAction::GenerateSource {
            module_path,
            out_path,
            content,
        } => {
            hasher.update_u64(module_path.len() as u64);
            for seg in module_path {
                hasher.update_str(seg);
            }
            hasher.update_str(out_path);
            hasher.update_str(content);
        }
        TaskAction::PrepareMacro {
            entry_path,
            consumer_package,
            macro_name,
            produced_module_path,
            generated_out_path,
            emitted_source,
        } => {
            hasher.update_str(entry_path);
            hasher.update_str(consumer_package);
            hasher.update_str(macro_name);
            if let Some(mp) = produced_module_path {
                hasher.update_u64(mp.len() as u64);
                for seg in mp {
                    hasher.update_str(seg);
                }
            }
            hasher.update_str(generated_out_path.as_deref().unwrap_or(""));
            hasher.update_str(emitted_source.as_deref().unwrap_or(""));
        }
        TaskAction::CompileTarget {
            manifest_or_entry,
            out_path,
            release,
            include_dev,
            check_only,
            ..
        } => {
            hasher.update_str(manifest_or_entry);
            hasher.update_str(out_path);
            hasher.update_bool(*release);
            hasher.update_bool(*include_dev);
            hasher.update_bool(*check_only);
        }
        TaskAction::SealStagingDir {
            required_files,
            receipt_path,
        } => {
            hasher.update_str(receipt_path);
            hasher.update_u64(required_files.len() as u64);
            for f in required_files {
                hasher.update_str(f);
            }
        }
    }
}

fn try_load_valid_cache_hit(
    task: &TaskSpec,
    cache_key: &CacheKey,
    cfg: &TaskExecutionConfig,
) -> Option<(Vec<Artifact>, Vec<GeneratedEntry>)> {
    let path = cache_entry_path(&cfg.cache_dir, &task.id, &cache_key.digest_hex);
    let raw = fs::read_to_string(&path).ok()?;
    let rec = parse_cached_record(&raw).ok()?;
    if rec.digest_hex != cache_key.digest_hex {
        return None;
    }

    // Every cached artifact must STILL exist inside `sandbox_root` with matching SHA-256 & size!
    for art in &rec.artifacts {
        let abs = cfg
            .sandbox_root
            .join(normalize_sandbox_key(&art.output_path));
        let bytes = fs::read(&abs).ok()?;
        if bytes.len() as u64 != art.size_bytes {
            return None;
        }
        let actual_hash = sha256_hex(&bytes);
        if actual_hash != art.content_hash_hex {
            return None;
        }
    }

    // Reconstruct GeneratedEntry items from disk & verify their content hashes too.
    let mut gen_entries = Vec::with_capacity(rec.generated_entries.len());
    for g in &rec.generated_entries {
        let abs = cfg
            .sandbox_root
            .join(normalize_sandbox_key(&g.relative_out_path));
        let text = fs::read_to_string(&abs).ok()?;
        if sha256_hex(text.as_bytes()) != g.content_sha256 {
            return None;
        }
        gen_entries.push(GeneratedEntry {
            producer_task: task.id.clone(),
            owner_package: g.owner_package.clone(),
            target_triple: g.target_triple.clone(),
            logical_module_path: g.logical_module_path.clone(),
            relative_out_path: g.relative_out_path.clone(),
            absolute_out_path: abs,
            content_sha256: g.content_sha256.clone(),
            content_text: text,
        });
    }

    Some((rec.artifacts, gen_entries))
}

fn save_cache_record(
    task: &TaskSpec,
    cache_key: &CacheKey,
    artifacts: &[Artifact],
    generated_entries: &[GeneratedEntry],
    cfg: &TaskExecutionConfig,
) -> Result<(), String> {
    let path = cache_entry_path(&cfg.cache_dir, &task.id, &cache_key.digest_hex);
    let art_json = artifacts.iter().map(|a| {
        JsonValue::object([
            ("name", JsonValue::from(a.name.as_str())),
            ("kind", JsonValue::from(a.kind.as_str())),
            ("output_path", JsonValue::from(a.output_path.as_str())),
            (
                "content_hash_hex",
                JsonValue::from(a.content_hash_hex.as_str()),
            ),
            ("size_bytes", JsonValue::from(a.size_bytes as i64)),
        ])
    });
    let gen_json = generated_entries.iter().map(|g| {
        JsonValue::object([
            ("owner_package", JsonValue::from(g.owner_package.as_str())),
            ("target_triple", JsonValue::from(g.target_triple.as_str())),
            (
                "logical_module_path",
                JsonValue::array(
                    g.logical_module_path
                        .iter()
                        .map(|s| JsonValue::from(s.as_str())),
                ),
            ),
            (
                "relative_out_path",
                JsonValue::from(g.relative_out_path.as_str()),
            ),
            ("content_sha256", JsonValue::from(g.content_sha256.as_str())),
        ])
    });
    let doc = JsonValue::object([
        ("version", JsonValue::from(1i64)),
        ("task_id", JsonValue::from(task.id.as_str())),
        ("digest_hex", JsonValue::from(cache_key.digest_hex.as_str())),
        ("artifacts", JsonValue::array(art_json)),
        ("generated_entries", JsonValue::array(gen_json)),
    ]);
    atomic_write_bytes(&path, doc.to_json_string().as_bytes(), false)
}

fn parse_cached_record(raw: &str) -> Result<CachedTaskRecord, String> {
    let val = JsonValue::parse(raw).map_err(|e| e.to_string())?;
    let digest_hex = val
        .get_str("digest_hex")
        .ok_or("missing digest_hex")?
        .to_owned();
    let art_arr = val.get_array("artifacts").ok_or("missing artifacts")?;
    let mut artifacts = Vec::with_capacity(art_arr.len());
    for a in art_arr {
        artifacts.push(Artifact {
            name: a.get_str("name").ok_or("missing name")?.to_owned(),
            kind: ArtifactKind::parse(a.get_str("kind").ok_or("missing kind")?),
            output_path: a
                .get_str("output_path")
                .ok_or("missing output_path")?
                .to_owned(),
            content_hash_hex: a
                .get_str("content_hash_hex")
                .ok_or("missing content_hash_hex")?
                .to_owned(),
            size_bytes: a.get_i64("size_bytes").ok_or("missing size_bytes")? as u64,
        });
    }
    let mut generated_entries = Vec::new();
    if let Some(gen_arr) = val.get_array("generated_entries") {
        for g in gen_arr {
            let mod_arr = g
                .get_array("logical_module_path")
                .ok_or("missing logical_module_path")?;
            let mut mod_path = Vec::with_capacity(mod_arr.len());
            for seg in mod_arr {
                mod_path.push(seg.as_str().ok_or("non-string module segment")?.to_owned());
            }
            generated_entries.push(CachedGeneratedEntry {
                owner_package: g
                    .get_str("owner_package")
                    .ok_or("missing owner_package")?
                    .to_owned(),
                target_triple: g
                    .get_str("target_triple")
                    .ok_or("missing target_triple")?
                    .to_owned(),
                logical_module_path: mod_path,
                relative_out_path: g
                    .get_str("relative_out_path")
                    .ok_or("missing relative_out_path")?
                    .to_owned(),
                content_sha256: g
                    .get_str("content_sha256")
                    .ok_or("missing content_sha256")?
                    .to_owned(),
            });
        }
    }
    Ok(CachedTaskRecord {
        digest_hex,
        artifacts,
        generated_entries,
    })
}

// ---------- Concurrent Wave Scheduler & Strict Failure Propagation ----------

/// Validate and execute a [`TaskDag`] under `cfg`'s shared worker budget.
///
/// - Statically rejects cycles, preparation cycles, missing upstreams, duplicate
///   outputs, and sandbox escapes BEFORE running any task.
/// - Runs independent ready tasks concurrently in waves up to `cfg.max_workers`.
/// - Reuses cached artifacts deterministically on cache hit.
/// - On ANY task failure: immediately deletes/invalidates stale outputs of the
///   failed task AND all transitive downstream tasks, marks downstream tasks
///   [`TaskStatus::BlockedByUpstream`], and returns `report.ok == false`.
pub fn execute_task_dag(
    dag: &TaskDag,
    cfg: &TaskExecutionConfig,
) -> Result<DagExecutionReport, TaskValidationError> {
    let started = Instant::now();
    let topo_order = dag.validate()?;

    let _ = fs::create_dir_all(&cfg.sandbox_root);
    let _ = fs::create_dir_all(&cfg.cache_dir);

    let n = dag.tasks.len();
    let id_to_idx: BTreeMap<&str, usize> = dag
        .tasks
        .iter()
        .enumerate()
        .map(|(i, t)| (t.id.as_str(), i))
        .collect();
    let effective_deps = dag.build_effective_edges(&id_to_idx, true);
    let mut dependents: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut remaining_deps: Vec<usize> = effective_deps.iter().map(Vec::len).collect();
    for (u, ups) in effective_deps.iter().enumerate() {
        for &up in ups {
            dependents[up].push(u);
        }
    }

    let mut results: BTreeMap<TaskId, TaskResult> = BTreeMap::new();
    let mut generated_registry = GeneratedRegistry::new();
    let mut failed_edges: Vec<String> = Vec::new();
    let mut invalidated_stale_paths: Vec<PathBuf> = Vec::new();
    let mut blocked: Vec<bool> = vec![false; n];
    let mut blocked_reason: Vec<Option<String>> = vec![None; n];
    let mut completed: Vec<bool> = vec![false; n];

    let mut ready_wave: Vec<usize> = (0..n).filter(|&i| remaining_deps[i] == 0).collect();
    ready_wave.sort_by(|&a, &b| dag.tasks[a].id.cmp(&dag.tasks[b].id));

    let max_workers = cfg.max_workers.max(1);
    let mut wave_index = 0usize;

    while !ready_wave.is_empty() {
        // Snapshot immutable inputs for this wave so concurrent workers need no locks on results.
        let wave_tasks: Vec<usize> = std::mem::take(&mut ready_wave);
        let worker_count = max_workers.min(wave_tasks.len()).max(1);
        let per_task_jobs = (max_workers / worker_count).max(1);

        let wave_outcomes: Vec<Mutex<Option<(TaskResult, Vec<GeneratedEntry>)>>> =
            (0..wave_tasks.len()).map(|_| Mutex::new(None)).collect();
        let next_slot = std::sync::atomic::AtomicUsize::new(0);

        let results_ref = &results;
        let gen_reg_ref = &generated_registry;

        std::thread::scope(|scope| {
            let mut handles = Vec::with_capacity(worker_count);
            for _ in 0..worker_count {
                let wave_tasks = &wave_tasks;
                let wave_outcomes = &wave_outcomes;
                let next_slot = &next_slot;
                handles.push(
                    std::thread::Builder::new()
                        .stack_size(16 * 1024 * 1024)
                        .spawn_scoped(scope, move || {
                            loop {
                                let slot = next_slot.fetch_add(1, Ordering::Relaxed);
                                if slot >= wave_tasks.len() {
                                    break;
                                }
                                let task_idx = wave_tasks[slot];
                                let task = &dag.tasks[task_idx];
                                let outcome = run_single_task(
                                    task,
                                    results_ref,
                                    gen_reg_ref,
                                    cfg,
                                    wave_index,
                                    per_task_jobs,
                                );
                                *wave_outcomes[slot].lock().expect("wave outcome lock") =
                                    Some(outcome);
                            }
                        })
                        .expect("spawn task worker thread"),
                );
            }
            for h in handles {
                let _ = h.join();
            }
        });

        let mut next_ready_set: BTreeSet<usize> = BTreeSet::new();

        for (slot, &task_idx) in wave_tasks.iter().enumerate() {
            let (task_result, gen_entries) = wave_outcomes[slot]
                .lock()
                .expect("wave outcome lock")
                .take()
                .expect("wave task outcome populated");
            completed[task_idx] = true;

            if task_result.status.is_ok() {
                for ge in gen_entries {
                    generated_registry.register(ge)?;
                }
                results.insert(task_result.id.clone(), task_result);
                for &down in &dependents[task_idx] {
                    if blocked[down] {
                        continue;
                    }
                    remaining_deps[down] = remaining_deps[down].saturating_sub(1);
                    if remaining_deps[down] == 0 {
                        next_ready_set.insert(down);
                    }
                }
            } else {
                // STRICT FAILURE PROPAGATION:
                // 1. Invalidate any stale outputs of the failed task itself.
                let failed_task = &dag.tasks[task_idx];
                invalidate_task_outputs(
                    failed_task,
                    &cfg.sandbox_root,
                    &mut invalidated_stale_paths,
                );
                results.insert(task_result.id.clone(), task_result);

                // 2. BFS over all transitive downstream tasks: mark BlockedByUpstream
                //    and remove/invalidate all their stale artifacts & staging copies!
                let mut q: VecDeque<(usize, String)> = VecDeque::new();
                for &down in &dependents[task_idx] {
                    let edge = format!("{} -> {}", failed_task.id, dag.tasks[down].id);
                    if !failed_edges.contains(&edge) {
                        failed_edges.push(edge.clone());
                    }
                    if !blocked[down] {
                        blocked[down] = true;
                        blocked_reason[down] = Some(format!(
                            "blocked by failed upstream task '{}' (edge: {edge})",
                            failed_task.id
                        ));
                        q.push_back((down, edge));
                    }
                }
                while let Some((cur, _)) = q.pop_front() {
                    let cur_task = &dag.tasks[cur];
                    invalidate_task_outputs(
                        cur_task,
                        &cfg.sandbox_root,
                        &mut invalidated_stale_paths,
                    );
                    for &next_down in &dependents[cur] {
                        let edge = format!("{} -> {}", cur_task.id, dag.tasks[next_down].id);
                        if !failed_edges.contains(&edge) {
                            failed_edges.push(edge.clone());
                        }
                        if !blocked[next_down] {
                            blocked[next_down] = true;
                            blocked_reason[next_down] = Some(format!(
                                "blocked by failed upstream task '{}' via '{}'",
                                failed_task.id, cur_task.id
                            ));
                            q.push_back((next_down, edge));
                        }
                    }
                }
            }
        }

        // Remove any task from next_ready_set that became blocked during this wave.
        ready_wave = next_ready_set
            .into_iter()
            .filter(|&i| !blocked[i] && !completed[i])
            .collect();
        ready_wave.sort_by(|&a, &b| dag.tasks[a].id.cmp(&dag.tasks[b].id));
        wave_index += 1;
    }

    // Record BlockedByUpstream results for every blocked task.
    for (idx, task) in dag.tasks.iter().enumerate() {
        if blocked[idx] && !results.contains_key(&task.id) {
            let reason = blocked_reason[idx]
                .clone()
                .unwrap_or_else(|| "blocked by failed upstream task".to_owned());
            results.insert(
                task.id.clone(),
                TaskResult {
                    id: task.id.clone(),
                    status: TaskStatus::BlockedByUpstream,
                    cache_key: CacheKey::default(),
                    artifacts: Vec::new(),
                    diagnostics: vec![reason],
                    wave_index,
                    duration_ms: 0.0,
                },
            );
        }
    }

    let mut executed_count = 0usize;
    let mut cache_hit_count = 0usize;
    let mut failed_count = 0usize;
    let mut blocked_count = 0usize;
    for res in results.values() {
        match res.status {
            TaskStatus::ExecutedOk => executed_count += 1,
            TaskStatus::CacheHit => cache_hit_count += 1,
            TaskStatus::Failed => failed_count += 1,
            TaskStatus::BlockedByUpstream => blocked_count += 1,
            TaskStatus::Pending => {}
        }
    }

    Ok(DagExecutionReport {
        ok: failed_count == 0 && blocked_count == 0,
        topo_order,
        results,
        generated_registry,
        failed_edges,
        invalidated_stale_paths,
        executed_count,
        cache_hit_count,
        failed_count,
        blocked_count,
        total_duration_ms: started.elapsed().as_secs_f64() * 1000.0,
    })
}

fn invalidate_task_outputs(task: &TaskSpec, sandbox_root: &Path, invalidated: &mut Vec<PathBuf>) {
    for rel in task.all_output_paths() {
        let norm = normalize_sandbox_key(&rel);
        if norm.is_empty() {
            continue;
        }
        let target = sandbox_root.join(&norm);
        if let Ok(meta) = fs::symlink_metadata(&target) {
            let removed = if meta.file_type().is_dir() && !meta.file_type().is_symlink() {
                fs::remove_dir_all(&target).is_ok()
            } else {
                fs::remove_file(&target).is_ok()
            };
            if removed {
                invalidated.push(target);
            }
        }
    }
}

fn run_single_task(
    task: &TaskSpec,
    upstream_results: &BTreeMap<TaskId, TaskResult>,
    generated_registry: &GeneratedRegistry,
    cfg: &TaskExecutionConfig,
    wave_index: usize,
    per_task_jobs: usize,
) -> (TaskResult, Vec<GeneratedEntry>) {
    let started = Instant::now();
    let cache_key = match compute_task_cache_key(task, upstream_results, cfg) {
        Ok(k) => k,
        Err(err) => {
            return (
                TaskResult {
                    id: task.id.clone(),
                    status: TaskStatus::Failed,
                    cache_key: CacheKey::default(),
                    artifacts: Vec::new(),
                    diagnostics: vec![format!(
                        "task '{}' failed while computing cache key: {err}",
                        task.id
                    )],
                    wave_index,
                    duration_ms: started.elapsed().as_secs_f64() * 1000.0,
                },
                Vec::new(),
            );
        }
    };

    // Check deterministic content-addressed cache first!
    if let Some((artifacts, gen_entries)) = try_load_valid_cache_hit(task, &cache_key, cfg) {
        return (
            TaskResult {
                id: task.id.clone(),
                status: TaskStatus::CacheHit,
                cache_key,
                artifacts,
                diagnostics: Vec::new(),
                wave_index,
                duration_ms: started.elapsed().as_secs_f64() * 1000.0,
            },
            gen_entries,
        );
    }

    // Cache miss -> execute action!
    let exec_res = execute_task_action(task, generated_registry, cfg, per_task_jobs);
    let duration_ms = started.elapsed().as_secs_f64() * 1000.0;
    match exec_res {
        Ok((artifacts, gen_entries)) => {
            let _ = save_cache_record(task, &cache_key, &artifacts, &gen_entries, cfg);
            (
                TaskResult {
                    id: task.id.clone(),
                    status: TaskStatus::ExecutedOk,
                    cache_key,
                    artifacts,
                    diagnostics: Vec::new(),
                    wave_index,
                    duration_ms,
                },
                gen_entries,
            )
        }
        Err(diags) => (
            TaskResult {
                id: task.id.clone(),
                status: TaskStatus::Failed,
                cache_key,
                artifacts: Vec::new(),
                diagnostics: diags,
                wave_index,
                duration_ms,
            },
            Vec::new(),
        ),
    }
}

fn execute_task_action(
    task: &TaskSpec,
    generated_registry: &GeneratedRegistry,
    cfg: &TaskExecutionConfig,
    per_task_jobs: usize,
) -> Result<(Vec<Artifact>, Vec<GeneratedEntry>), Vec<String>> {
    match &task.action {
        TaskAction::None => {
            let artifacts = collect_declared_artifacts(task, &cfg.sandbox_root)?;
            Ok((artifacts, Vec::new()))
        }
        TaskAction::ShellCommand {
            program,
            args,
            cwd,
            env,
        } => {
            let sandbox_str = cfg.sandbox_root.to_string_lossy();
            let ws_str = cfg.workspace_root.to_string_lossy();
            let expand = |s: &str| {
                s.replace("${SANDBOX}", &sandbox_str)
                    .replace("${WORKSPACE}", &ws_str)
            };

            let expanded_program = expand(program);
            let expanded_args: Vec<String> = args.iter().map(|a| expand(a)).collect();
            let working_dir = match cwd {
                Some(c) => {
                    let expanded = expand(c);
                    let p = PathBuf::from(&expanded);
                    if p.is_absolute() {
                        p
                    } else {
                        cfg.workspace_root.join(p)
                    }
                }
                None => cfg.workspace_root.clone(),
            };

            // Ensure parent directories for all declared outputs exist inside sandbox.
            for rel in task.all_output_paths() {
                let target = cfg.sandbox_root.join(normalize_sandbox_key(&rel));
                if let Some(parent) = target.parent() {
                    let _ = fs::create_dir_all(parent);
                }
            }

            let mut cmd = Command::new(&expanded_program);
            cmd.args(&expanded_args).current_dir(&working_dir);
            for (k, v) in &cfg.env_overrides {
                cmd.env(k, v);
            }
            for (k, v) in env {
                cmd.env(k, expand(v));
            }

            let output = cmd.output().map_err(|e| {
                vec![format!(
                    "task '{}' failed to spawn '{}': {e}",
                    task.id, expanded_program
                )]
            })?;
            if !output.status.success() {
                let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
                let stdout = String::from_utf8_lossy(&output.stdout).trim().to_owned();
                let mut diags = vec![format!(
                    "task '{}' command '{}' exited with status {:?}",
                    task.id,
                    expanded_program,
                    output.status.code()
                )];
                if !stderr.is_empty() {
                    diags.push(stderr);
                }
                if !stdout.is_empty() {
                    diags.push(stdout);
                }
                return Err(diags);
            }

            let artifacts = collect_declared_artifacts(task, &cfg.sandbox_root)?;
            Ok((artifacts, Vec::new()))
        }
        TaskAction::CopyArtifact {
            src,
            dst,
            executable,
        } => {
            let src_path = resolve_input_path(src, &cfg.sandbox_root, &cfg.workspace_root);
            let bytes = fs::read(&src_path).map_err(|e| {
                vec![format!(
                    "task '{}' cannot read copy source '{}': {e}",
                    task.id,
                    src_path.display()
                )]
            })?;
            let norm_dst = normalize_sandbox_key(dst);
            let dst_path = cfg.sandbox_root.join(&norm_dst);
            let preserve_exec = *executable || is_executable_file(&src_path);
            atomic_write_bytes(&dst_path, &bytes, preserve_exec).map_err(|e| vec![e])?;

            let art = Artifact {
                name: Path::new(&norm_dst)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or(&norm_dst)
                    .to_owned(),
                kind: task
                    .expected_outputs
                    .first()
                    .cloned()
                    .unwrap_or(ArtifactKind::StagedFile),
                output_path: norm_dst,
                content_hash_hex: sha256_hex(&bytes),
                size_bytes: bytes.len() as u64,
            };
            Ok((vec![art], Vec::new()))
        }
        TaskAction::GenerateSource {
            module_path,
            out_path,
            content,
        } => {
            let norm_out = normalize_sandbox_key(out_path);
            let abs_out = cfg.sandbox_root.join(&norm_out);
            let bytes = content.as_bytes();
            atomic_write_bytes(&abs_out, bytes, false).map_err(|e| vec![e])?;
            let hash = sha256_hex(bytes);

            let entry = GeneratedEntry {
                producer_task: task.id.clone(),
                owner_package: task.owner_package.clone(),
                target_triple: task.target_triple.clone(),
                logical_module_path: module_path.clone(),
                relative_out_path: norm_out.clone(),
                absolute_out_path: abs_out,
                content_sha256: hash.clone(),
                content_text: content.clone(),
            };
            let art = Artifact {
                name: module_path.join("."),
                kind: ArtifactKind::GeneratedSource,
                output_path: norm_out,
                content_hash_hex: hash,
                size_bytes: bytes.len() as u64,
            };
            Ok((vec![art], vec![entry]))
        }
        TaskAction::PrepareMacro {
            entry_path,
            consumer_package,
            macro_name,
            produced_module_path,
            generated_out_path,
            emitted_source,
        } => {
            let resolved_entry =
                resolve_input_path(entry_path, &cfg.sandbox_root, &cfg.workspace_root);
            let macro_src = fs::read_to_string(&resolved_entry).map_err(|e| {
                vec![format!(
                    "task '{}' cannot read macro source '{}': {e}",
                    task.id,
                    resolved_entry.display()
                )]
            })?;
            // Validate macro source lexes & parses cleanly before consumer parsing begins!
            validate_flurry_syntax(&resolved_entry, &macro_src).map_err(|e| {
                vec![format!(
                    "pre-parse macro '{}' (task '{}') failed syntax validation: {e}",
                    macro_name, task.id
                )]
            })?;

            let mut artifacts = Vec::new();
            let mut gen_entries = Vec::new();

            if let (Some(mod_path), Some(out_path)) = (produced_module_path, generated_out_path) {
                let source_text = emitted_source.clone().unwrap_or_else(|| macro_src.clone());
                let norm_out = normalize_sandbox_key(out_path);
                let abs_out = cfg.sandbox_root.join(&norm_out);
                atomic_write_bytes(&abs_out, source_text.as_bytes(), false).map_err(|e| vec![e])?;
                let hash = sha256_hex(source_text.as_bytes());
                gen_entries.push(GeneratedEntry {
                    producer_task: task.id.clone(),
                    owner_package: consumer_package.clone(),
                    target_triple: task.target_triple.clone(),
                    logical_module_path: mod_path.clone(),
                    relative_out_path: norm_out.clone(),
                    absolute_out_path: abs_out,
                    content_sha256: hash.clone(),
                    content_text: source_text.clone(),
                });
                artifacts.push(Artifact {
                    name: format!("macro:{macro_name}"),
                    kind: ArtifactKind::MacroArtifact,
                    output_path: norm_out,
                    content_hash_hex: hash,
                    size_bytes: source_text.len() as u64,
                });
            } else {
                // Record macro entry validation artifact if declared_outputs exist.
                artifacts.extend(collect_declared_artifacts(task, &cfg.sandbox_root)?);
            }

            Ok((artifacts, gen_entries))
        }
        TaskAction::CompileTarget {
            manifest_or_entry,
            out_path,
            release,
            sysroot,
            include_dev,
            check_only,
        } => {
            let input_path =
                resolve_input_path(manifest_or_entry, &cfg.sandbox_root, &cfg.workspace_root);
            let (pkg_root, entry_path) = resolve_compile_entry(&input_path).map_err(|e| vec![e])?;

            let effective_sysroot = sysroot
                .clone()
                .or_else(|| cfg.sysroot.clone())
                .or_else(|| {
                    resolve_sysroot(None, false, SysrootContext::Package, Some(&pkg_root))
                        .ok()
                        .flatten()
                })
                .ok_or_else(|| {
                    vec![format!(
                        "task '{}' cannot locate Flurry sysroot for '{}'",
                        task.id,
                        pkg_root.display()
                    )]
                })?;

            // Register all upstream generated modules targeting this package pre-parse!
            let pkg_generated = generated_registry.entries_for_package(&task.owner_package);
            let mut overlays = FileOverlays::new();
            let src_dir = entry_path
                .parent()
                .unwrap_or(pkg_root.as_path())
                .to_path_buf();
            let mut generated_overlay_targets: Vec<(String, &GeneratedEntry)> = Vec::new();
            let mut parent_mod_children: BTreeMap<PathBuf, BTreeSet<String>> = BTreeMap::new();

            for ge in &pkg_generated {
                let rel_mod_file = generated_module_rel_path(&ge.logical_module_path);
                let overlay_target = src_dir.join(&rel_mod_file);
                overlays.insert(&overlay_target, ge.content_text.clone());
                generated_overlay_targets
                    .push((rel_mod_file.to_string_lossy().replace('\\', "/"), *ge));

                // Register intermediate directory `mod.fl` glue when module path has >= 2 segments
                // (e.g. `["generated", "config"]` -> `src/generated/mod.fl` declares `pub mod config;`).
                if ge.logical_module_path.len() >= 2 {
                    let mut cur_dir = src_dir.clone();
                    for seg_idx in 0..(ge.logical_module_path.len() - 1) {
                        cur_dir = cur_dir.join(&ge.logical_module_path[seg_idx]);
                        let child_mod = ge.logical_module_path[seg_idx + 1].clone();
                        parent_mod_children
                            .entry(cur_dir.clone())
                            .or_default()
                            .insert(child_mod);
                    }
                }
            }
            for (dir, children) in parent_mod_children {
                let mod_file = dir.join("mod.fl");
                if !mod_file.is_file() && overlays.get(&mod_file).is_none() {
                    let mut glue = String::new();
                    for child in children {
                        glue.push_str(&format!("pub mod {child};\n"));
                    }
                    overlays.insert(&mod_file, glue);
                }
            }

            let materialized =
                materialize_overlay_workspace(&entry_path, &overlays).map_err(|e| vec![e])?;
            let effective_entry = materialized.effective_entry.as_path();

            let norm_out = normalize_sandbox_key(out_path);
            let abs_out = cfg.sandbox_root.join(&norm_out);
            if let Some(parent) = abs_out.parent() {
                fs::create_dir_all(parent).map_err(|e| {
                    vec![format!(
                        "cannot create output directory '{}': {e}",
                        parent.display()
                    )]
                })?;
            }

            let opt_level = if *release {
                fcu_opt_level(Some(OptimizationLevel::O3))
            } else {
                fcu_opt_level(Some(OptimizationLevel::O0))
            };
            let fcu_cache_dir = cfg.cache_dir.join("fcu");
            let _ = fs::create_dir_all(&fcu_cache_dir);

            if *check_only {
                let build_ctx = FlimgBuildContext {
                    build_mode: if *release {
                        "release".to_owned()
                    } else {
                        "debug".to_owned()
                    },
                    opt_level,
                    ..FlimgBuildContext::default()
                };
                let mut report = check_path_fcu_with_context(
                    effective_entry,
                    &effective_sysroot,
                    &fcu_cache_dir,
                    per_task_jobs,
                    None,
                    &build_ctx,
                )
                .map_err(|e| vec![attach_generated_provenance(&e, &generated_overlay_targets)])?;
                materialized.remap_check_report(&mut report);
                if report.has_errors() {
                    let diags: Vec<String> = report
                        .diagnostics
                        .iter()
                        .map(|d| attach_generated_provenance(d, &generated_overlay_targets))
                        .collect();
                    return Err(diags);
                }
                let marker = format!(
                    "{{\"checked\":true,\"package\":\"{}\",\"summaries\":{}}}\n",
                    task.owner_package, report.summaries_published
                );
                atomic_write_bytes(&abs_out, marker.as_bytes(), false).map_err(|e| vec![e])?;
                let art = Artifact {
                    name: task.owner_package.clone(),
                    kind: ArtifactKind::Custom("check_stamp".to_owned()),
                    output_path: norm_out,
                    content_hash_hex: sha256_hex(marker.as_bytes()),
                    size_bytes: marker.len() as u64,
                };
                return Ok((vec![art], Vec::new()));
            }

            let fcu_opts = FcuBuildOptions {
                opt_level,
                lto_mode: fcu_default_lto_mode(opt_level),
                jobs: per_task_jobs,
                verify_modules: true,
                build_mode: Some(if *release {
                    "release".to_owned()
                } else {
                    "debug".to_owned()
                }),
                include_dev_dependencies: *include_dev,
                ..FcuBuildOptions::default()
            };
            if let Err(err) = build_path_fcu(
                effective_entry,
                &effective_sysroot,
                &fcu_cache_dir,
                &abs_out,
                fcu_opts,
            ) {
                let remapped = materialized.remap_message(&err);
                return Err(vec![attach_generated_provenance(
                    &remapped,
                    &generated_overlay_targets,
                )]);
            }

            let bytes = fs::read(&abs_out).map_err(|e| {
                vec![format!(
                    "task '{}' compiled executable missing at '{}': {e}",
                    task.id,
                    abs_out.display()
                )]
            })?;
            let art = Artifact {
                name: Path::new(&norm_out)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or(&norm_out)
                    .to_owned(),
                kind: ArtifactKind::Executable,
                output_path: norm_out,
                content_hash_hex: sha256_hex(&bytes),
                size_bytes: bytes.len() as u64,
            };
            Ok((vec![art], Vec::new()))
        }
        TaskAction::SealStagingDir {
            required_files,
            receipt_path,
        } => {
            let mut entries = Vec::with_capacity(required_files.len());
            for req in required_files {
                let norm = normalize_sandbox_key(req);
                let abs = cfg.sandbox_root.join(&norm);
                let bytes = fs::read(&abs).map_err(|e| {
                    vec![format!(
                        "staging task '{}' missing required artifact '{}': {e}",
                        task.id, norm
                    )]
                })?;
                entries.push(JsonValue::object([
                    ("path", JsonValue::from(norm.as_str())),
                    ("sha256", JsonValue::from(sha256_hex(&bytes).as_str())),
                    ("size_bytes", JsonValue::from(bytes.len() as i64)),
                ]));
            }
            let receipt = JsonValue::object([
                ("ready", JsonValue::from(true)),
                ("task_id", JsonValue::from(task.id.as_str())),
                ("artifacts", JsonValue::array(entries)),
            ]);
            let norm_receipt = normalize_sandbox_key(receipt_path);
            let abs_receipt = cfg.sandbox_root.join(&norm_receipt);
            let raw = receipt.to_json_string();
            atomic_write_bytes(&abs_receipt, raw.as_bytes(), false).map_err(|e| vec![e])?;
            let art = Artifact {
                name: Path::new(&norm_receipt)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or(&norm_receipt)
                    .to_owned(),
                kind: ArtifactKind::StagingReceipt,
                output_path: norm_receipt,
                content_hash_hex: sha256_hex(raw.as_bytes()),
                size_bytes: raw.len() as u64,
            };
            Ok((vec![art], Vec::new()))
        }
    }
}

fn generated_module_rel_path(segments: &[String]) -> PathBuf {
    let mut rel = PathBuf::new();
    for (idx, seg) in segments.iter().enumerate() {
        if idx + 1 == segments.len() {
            rel.push(format!("{seg}.fl"));
        } else {
            rel.push(seg);
        }
    }
    rel
}

fn attach_generated_provenance(
    diagnostic: &str,
    generated_targets: &[(String, &GeneratedEntry)],
) -> String {
    let mut annotations = Vec::new();
    for (rel_file, ge) in generated_targets {
        if diagnostic.contains(rel_file.as_str())
            || diagnostic.contains(ge.dotted_module_path().as_str())
            || generated_targets.len() == 1
        {
            annotations.push(format!(
                "[generated provenance: producer_task='{}', module='{}', out_path='{}', sha256='{}']",
                ge.producer_task,
                ge.dotted_module_path(),
                ge.relative_out_path,
                ge.content_sha256
            ));
        }
    }
    if annotations.is_empty() {
        diagnostic.to_owned()
    } else {
        format!("{diagnostic}\n{}", annotations.join("\n"))
    }
}

fn validate_flurry_syntax(path: &Path, src: &str) -> Result<(), String> {
    use diagnostic::DiagnosticContext;
    use parse::parser::Parser;
    use rustc_span::source_map::{FilePathMapping, SourceMap};
    use rustc_span::{FileName, RealFileName};

    let source_map = SourceMap::new(FilePathMapping::empty());
    let source_file = source_map.new_source_file(
        FileName::Real(RealFileName::LocalPath(path.to_path_buf())),
        src.to_owned(),
    );
    let diag_ctx = DiagnosticContext::new_silent(&source_map);
    let mut macro_budget = macro_expander::MacroBudget::default();
    let (expanded, lex_errors) =
        macro_expander::expand_source_file(&source_map, &source_file, &mut macro_budget)
            .map_err(|e| format!("lex error: {}", e.message))?;
    if !lex_errors.is_empty() {
        return Err(format!("{} lexical error(s)", lex_errors.len()));
    }
    let mut parser = Parser::new(
        &source_map,
        expanded.tokens,
        expanded.symbols,
        expanded.start_pos,
    );
    parser.parse(&diag_ctx);
    if diag_ctx.has_errors() {
        return Err("syntax error in macro source".to_owned());
    }
    Ok(())
}

fn resolve_compile_entry(input: &Path) -> Result<(PathBuf, PathBuf), String> {
    if input.is_dir() {
        let manifest_path = input.join("package.fl");
        if manifest_path.is_file() {
            let graph = resolve_graph_for_manifest(
                &manifest_path,
                &ResolveOptions {
                    include_dev_dependencies: false,
                    target: TargetSelection::DefaultBinary,
                },
                None,
            )?;
            let pkg = parse_package_manifest(&manifest_path)?;
            return Ok((pkg.root_dir, graph.primary_node().selected_entry.clone()));
        }
        return Err(format!(
            "compile target directory '{}' does not contain package.fl",
            input.display()
        ));
    }
    if input
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n == "package.fl")
    {
        let graph = resolve_graph_for_manifest(
            input,
            &ResolveOptions {
                include_dev_dependencies: false,
                target: TargetSelection::DefaultBinary,
            },
            None,
        )?;
        let pkg = parse_package_manifest(input)?;
        return Ok((pkg.root_dir, graph.primary_node().selected_entry.clone()));
    }
    let parent = input
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf();
    let pkg_root = parent
        .parent()
        .filter(|p| p.join("package.fl").is_file())
        .map(Path::to_path_buf)
        .unwrap_or(parent);
    Ok((pkg_root, input.to_path_buf()))
}

fn collect_declared_artifacts(
    task: &TaskSpec,
    sandbox_root: &Path,
) -> Result<Vec<Artifact>, Vec<String>> {
    let mut artifacts = Vec::new();
    for (idx, rel) in task.all_output_paths().into_iter().enumerate() {
        let norm = normalize_sandbox_key(&rel);
        let abs = sandbox_root.join(&norm);
        let bytes = fs::read(&abs).map_err(|e| {
            vec![format!(
                "task '{}' did not produce declared output '{}' (at '{}'): {e}",
                task.id,
                norm,
                abs.display()
            )]
        })?;
        let kind = task
            .expected_outputs
            .get(idx)
            .cloned()
            .unwrap_or(ArtifactKind::StagedFile);
        artifacts.push(Artifact {
            name: Path::new(&norm)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(&norm)
                .to_owned(),
            kind,
            output_path: norm,
            content_hash_hex: sha256_hex(&bytes),
            size_bytes: bytes.len() as u64,
        });
    }
    Ok(artifacts)
}

fn resolve_input_path(raw: &str, sandbox_root: &Path, workspace_root: &Path) -> PathBuf {
    let p = Path::new(raw);
    if p.is_absolute() {
        return p.to_path_buf();
    }
    let in_sandbox = sandbox_root.join(p);
    if in_sandbox.exists() {
        return in_sandbox;
    }
    workspace_root.join(p)
}

fn hash_path_contents(path: &Path) -> Result<String, String> {
    if path.is_file() {
        let bytes = fs::read(path)
            .map_err(|e| format!("cannot read task input '{}': {e}", path.display()))?;
        return Ok(sha256_hex(&bytes));
    }
    if path.is_dir() {
        let mut files = Vec::new();
        collect_dir_files(path, path, &mut files)?;
        files.sort_by(|a, b| a.0.cmp(&b.0));
        let mut h = Sha256::new();
        h.update(b"luna-dir-input-v1\0");
        for (rel, full) in files {
            let bytes = fs::read(&full)
                .map_err(|e| format!("cannot read directory input '{}': {e}", full.display()))?;
            h.update_str(&rel);
            h.update_len_prefixed(&bytes);
        }
        return Ok(hex_encode(&h.finalize()));
    }
    Err(format!("task input '{}' does not exist", path.display()))
}

fn hash_compile_target_sources(input: &Path) -> Result<String, String> {
    let (pkg_root, entry_path) = resolve_compile_entry(input)?;
    let canon_root = canonical_or_absolute(&pkg_root);
    if canon_root.join("package.fl").is_file() {
        // Hash the package manifest and all reachable local dependency packages so
        // editing either the app or a local dependency invalidates the compile task!
        let graph = resolve_graph_for_manifest(
            &canon_root.join("package.fl"),
            &ResolveOptions::default(),
            None,
        )?;
        let mut h = Sha256::new();
        h.update(b"luna-compile-closure-v1\0");
        h.update_str(&entry_path.to_string_lossy());
        let mut dirs: Vec<PathBuf> = graph
            .nodes
            .iter()
            .map(|n| canonical_or_absolute(&n.manifest.root_dir))
            .collect();
        dirs.sort();
        dirs.dedup();
        for dir in dirs {
            let cksum = crate::pkg::lockfile::compute_package_checksum(&dir)?;
            h.update_str(&dir.to_string_lossy());
            h.update_str(&cksum);
        }
        return Ok(hex_encode(&h.finalize()));
    }
    hash_path_contents(&entry_path)
}

fn collect_dir_files(
    root: &Path,
    cur: &Path,
    out: &mut Vec<(String, PathBuf)>,
) -> Result<(), String> {
    let entries = fs::read_dir(cur)
        .map_err(|e| format!("cannot scan input directory '{}': {e}", cur.display()))?;
    for entry in entries {
        let entry = entry.map_err(|e| e.to_string())?;
        let path = entry.path();
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() {
            continue;
        }
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if ft.is_dir() {
            if name_str == "target" || name_str.starts_with('.') {
                continue;
            }
            collect_dir_files(root, &path, out)?;
        } else if ft.is_file() {
            let rel = path
                .strip_prefix(root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            out.push((rel, path));
        }
    }
    Ok(())
}

fn atomic_write_bytes(destination: &Path, bytes: &[u8], executable: bool) -> Result<(), String> {
    let parent = destination
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)
        .map_err(|e| format!("cannot create output directory '{}': {e}", parent.display()))?;
    let seq = ATOMIC_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = parent.join(format!(".luna-task-{}-{seq}.tmp", std::process::id()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)
        .map_err(|e| format!("cannot create temporary artifact '{}': {e}", tmp.display()))?;
    if let Err(e) = file.write_all(bytes).and_then(|()| file.sync_all()) {
        drop(file);
        let _ = fs::remove_file(&tmp);
        return Err(format!(
            "cannot write artifact '{}': {e}",
            destination.display()
        ));
    }
    #[cfg(unix)]
    if executable {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(meta) = file.metadata() {
            let mode = meta.permissions().mode();
            let _ = file.set_permissions(fs::Permissions::from_mode((mode & 0o777) | 0o111));
        }
    }
    #[cfg(not(unix))]
    let _ = executable;
    drop(file);
    fs::rename(&tmp, destination).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("cannot publish artifact '{}': {e}", destination.display())
    })
}

fn is_executable_file(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::metadata(path)
            .map(|m| (m.permissions().mode() & 0o111) != 0)
            .unwrap_or(false)
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        false
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    hex_encode(&h.finalize())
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

pub fn host_target_triple() -> String {
    format!("{}-{}", std::env::consts::ARCH, std::env::consts::OS)
}

// ---------- Silver Calculator Acceptance Plan (Proposal 0019 §8) ----------

/// Configuration for building the Proposal 0019 §8 Silver Calculator task DAG:
/// - `silver_window:native_build` (independent of app compilation so it can overlap!)
/// - `calculator:compile` (compiles Flurry application)
/// - `calculator:stage_lib` (atomically copies `libsilver_window.so` into run dir)
/// - `calculator:stage_bin` (atomically copies `calculator` executable into run dir)
/// - `calculator:stage_run_dir` (seals runnable directory receipt only when both succeed)
#[derive(Debug, Clone)]
pub struct SilverPlanConfig {
    pub native_inputs: Vec<String>,
    pub native_build_program: String,
    pub native_build_args: Vec<String>,
    pub native_build_cwd: Option<String>,
    pub native_tool_stamps: BTreeMap<String, String>,
    pub native_lib_rel_out: String,
    pub app_manifest_or_entry: String,
    pub app_bin_rel_out: String,
    pub staging_dir_rel: String,
    pub sysroot: Option<PathBuf>,
    pub release: bool,
    pub target_triple: String,
}

/// Construct the declarative Silver Calculator task DAG matching Proposal 0019 §8.
///
/// Because `libsilver_window.so` is loaded dynamically at runtime (`dlopen`),
/// `calculator:compile` does NOT depend on `silver_window:native_build`, enabling
/// concurrent overlap on cold builds and independent cache reuse when only Flurry
/// code or only native C/header inputs change.
pub fn build_silver_task_dag(cfg: &SilverPlanConfig) -> TaskDag {
    let staged_lib = format!(
        "{}/libsilver_window.so",
        cfg.staging_dir_rel.trim_end_matches('/')
    );
    let staged_bin = format!("{}/calculator", cfg.staging_dir_rel.trim_end_matches('/'));
    let staged_receipt = format!(
        "{}/run.manifest.json",
        cfg.staging_dir_rel.trim_end_matches('/')
    );

    let mut native_task = TaskSpec::new(
        "silver_window:native_build",
        TaskKind::CustomScript("native_build".to_owned()),
        "silver_window",
        TaskAction::ShellCommand {
            program: cfg.native_build_program.clone(),
            args: cfg.native_build_args.clone(),
            cwd: cfg.native_build_cwd.clone(),
            env: BTreeMap::new(),
        },
    )
    .with_inputs(cfg.native_inputs.clone())
    .with_outputs([cfg.native_lib_rel_out.clone()])
    .with_expected_outputs([ArtifactKind::NativeSharedLibrary])
    .with_target_triple(cfg.target_triple.clone());
    for (tool, stamp) in &cfg.native_tool_stamps {
        native_task = native_task.with_tool_stamp(tool.clone(), stamp.clone());
    }

    let compile_task = TaskSpec::new(
        "calculator:compile",
        TaskKind::CompilePackage,
        "calculator",
        TaskAction::CompileTarget {
            manifest_or_entry: cfg.app_manifest_or_entry.clone(),
            out_path: cfg.app_bin_rel_out.clone(),
            release: cfg.release,
            sysroot: cfg.sysroot.clone(),
            include_dev: false,
            check_only: false,
        },
    )
    .with_outputs([cfg.app_bin_rel_out.clone()])
    .with_expected_outputs([ArtifactKind::Executable])
    .with_target_triple(cfg.target_triple.clone());

    let stage_lib_task = TaskSpec::new(
        "calculator:stage_lib",
        TaskKind::LinkArtifact,
        "calculator",
        TaskAction::CopyArtifact {
            src: cfg.native_lib_rel_out.clone(),
            dst: staged_lib.clone(),
            executable: true,
        },
    )
    .with_depends_on(["silver_window:native_build"])
    .with_outputs([staged_lib.clone()])
    .with_expected_outputs([ArtifactKind::NativeSharedLibrary])
    .with_target_triple(cfg.target_triple.clone());

    let stage_bin_task = TaskSpec::new(
        "calculator:stage_bin",
        TaskKind::LinkArtifact,
        "calculator",
        TaskAction::CopyArtifact {
            src: cfg.app_bin_rel_out.clone(),
            dst: staged_bin.clone(),
            executable: true,
        },
    )
    .with_depends_on(["calculator:compile"])
    .with_outputs([staged_bin.clone()])
    .with_expected_outputs([ArtifactKind::Executable])
    .with_target_triple(cfg.target_triple.clone());

    let stage_run_dir_task = TaskSpec::new(
        "calculator:stage_run_dir",
        TaskKind::CustomScript("stage_run_dir".to_owned()),
        "calculator",
        TaskAction::SealStagingDir {
            required_files: vec![staged_lib, staged_bin],
            receipt_path: staged_receipt.clone(),
        },
    )
    .with_depends_on(["calculator:stage_lib", "calculator:stage_bin"])
    .with_outputs([staged_receipt])
    .with_expected_outputs([ArtifactKind::StagingReceipt])
    .with_target_triple(cfg.target_triple.clone());

    let mut dag = TaskDag::empty();
    dag.add_task(native_task)
        .add_task(compile_task)
        .add_task(stage_lib_task)
        .add_task(stage_bin_task)
        .add_task(stage_run_dir_task);
    dag
}

/// Gate launch of the staged Silver run directory: strictly refuses to launch
/// if the DAG failed, if staging was blocked, or if any required staged artifact
/// or receipt is absent (zero stale-directory fallback!).
pub fn verify_staged_launch_ready(
    report: &DagExecutionReport,
    sandbox_root: &Path,
    staging_dir_rel: &str,
) -> Result<PathBuf, String> {
    if !report.ok {
        return Err(format!(
            "launch blocked: build task DAG failed (failed edges: [{}])",
            report.failed_edges.join(", ")
        ));
    }
    let stage_status = report.status("calculator:stage_run_dir");
    if !stage_status.is_some_and(TaskStatus::is_ok) {
        return Err(format!(
            "launch blocked: staging task 'calculator:stage_run_dir' status is {:?}",
            stage_status
        ));
    }
    let norm_dir = normalize_sandbox_key(staging_dir_rel);
    let staged_dir = sandbox_root.join(&norm_dir);
    let bin_path = staged_dir.join("calculator");
    let lib_path = staged_dir.join("libsilver_window.so");
    let receipt_path = staged_dir.join("run.manifest.json");
    if !bin_path.is_file() || !lib_path.is_file() || !receipt_path.is_file() {
        return Err(format!(
            "launch blocked: incomplete staging directory '{}' (bin={}, lib={}, receipt={})",
            staged_dir.display(),
            bin_path.is_file(),
            lib_path.is_file(),
            receipt_path.is_file()
        ));
    }
    Ok(bin_path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch_dir(label: &str) -> PathBuf {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "luna-task-runner-{label}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn static_validation_rejects_cycles_missing_upstreams_duplicates_and_sandbox_escapes() {
        // 1. Cycle path `a -> b -> a`
        let mut dag = TaskDag::empty();
        dag.add_task(
            TaskSpec::new(
                "a",
                TaskKind::CustomScript("a".into()),
                "p",
                TaskAction::None,
            )
            .with_depends_on(["b"]),
        )
        .add_task(
            TaskSpec::new(
                "b",
                TaskKind::CustomScript("b".into()),
                "p",
                TaskAction::None,
            )
            .with_depends_on(["a"]),
        );
        let err = dag.validate().unwrap_err();
        assert_eq!(
            err,
            TaskValidationError::CyclicDependency {
                cycle: vec!["a".into(), "b".into(), "a".into()]
            }
        );

        // 2. Missing upstream producer
        let mut dag = TaskDag::empty();
        dag.add_task(
            TaskSpec::new(
                "a",
                TaskKind::CustomScript("a".into()),
                "p",
                TaskAction::None,
            )
            .with_depends_on(["missing_producer"]),
        );
        assert_eq!(
            dag.validate().unwrap_err(),
            TaskValidationError::MissingUpstream {
                task: "a".into(),
                upstream: "missing_producer".into()
            }
        );

        // 3. Duplicate declared output path
        let mut dag = TaskDag::empty();
        dag.add_task(
            TaskSpec::new(
                "t1",
                TaskKind::CustomScript("t1".into()),
                "p",
                TaskAction::None,
            )
            .with_outputs(["out/shared.so"]),
        )
        .add_task(
            TaskSpec::new(
                "t2",
                TaskKind::CustomScript("t2".into()),
                "p",
                TaskAction::None,
            )
            .with_outputs(["out/shared.so"]),
        );
        assert!(matches!(
            dag.validate().unwrap_err(),
            TaskValidationError::DuplicateOutputPath { .. }
        ));

        // 4. Sandbox escapes (empty, NUL, absolute, drive prefix, `..`)
        for bad in [
            "",
            "a\0b",
            "/etc/passwd",
            "\\windows\\sys",
            "C:foo/bar",
            "../escape.fl",
            "a/../../escape.fl",
        ] {
            assert!(
                validate_sandbox_relative_path("t", bad).is_err(),
                "expected sandbox violation for '{bad:?}'"
            );
        }

        // 5. Pre-parse macro preparation cycle `consumer -> prep_macro -> consumer`
        let mut dag = TaskDag::empty();
        dag.add_task(TaskSpec::new(
            "consumer_compile",
            TaskKind::CompilePackage,
            "app",
            TaskAction::CompileTarget {
                manifest_or_entry: "app/package.fl".into(),
                out_path: "bin/app".into(),
                release: false,
                sysroot: None,
                include_dev: false,
                check_only: true,
            },
        ))
        .add_task(
            TaskSpec::new(
                "prep_macro",
                TaskKind::PrepareMacro,
                "macros",
                TaskAction::PrepareMacro {
                    entry_path: "macros/src/lib.fl".into(),
                    consumer_package: "app".into(),
                    macro_name: "gen_cfg".into(),
                    produced_module_path: None,
                    generated_out_path: None,
                    emitted_source: None,
                },
            )
            .with_depends_on(["consumer_compile"]),
        );
        assert!(
            matches!(
                dag.validate().unwrap_err(),
                TaskValidationError::PreparationCycle { .. }
            ),
            "expected PreparationCycle"
        );
    }

    #[test]
    fn failure_propagation_invalidates_stale_downstream_outputs() {
        let dir = scratch_dir("fail-prop");
        let ws = dir.join("ws");
        let sandbox = dir.join("sandbox");
        let cache = dir.join("cache");
        fs::create_dir_all(&ws).unwrap();
        fs::write(ws.join("flag.txt"), "ok").unwrap();

        let make_dag = |should_fail: bool| {
            let mut dag = TaskDag::empty();
            let args = if should_fail {
                vec!["-c".into(), "echo boom >&2; exit 1".into()]
            } else {
                vec![
                    "-c".into(),
                    "printf 'fresh-artifact' > ${SANDBOX}/raw/out.bin".into(),
                ]
            };
            dag.add_task(
                TaskSpec::new(
                    "producer",
                    TaskKind::CustomScript("build".into()),
                    "pkg",
                    TaskAction::ShellCommand {
                        program: "sh".into(),
                        args,
                        cwd: None,
                        env: BTreeMap::new(),
                    },
                )
                .with_inputs(["flag.txt"])
                .with_outputs(["raw/out.bin"]),
            )
            .add_task(
                TaskSpec::new(
                    "stage",
                    TaskKind::LinkArtifact,
                    "pkg",
                    TaskAction::CopyArtifact {
                        src: "raw/out.bin".into(),
                        dst: "stage/out.bin".into(),
                        executable: false,
                    },
                )
                .with_depends_on(["producer"])
                .with_outputs(["stage/out.bin"]),
            );
            dag
        };

        let cfg = TaskExecutionConfig::new(ws.clone(), sandbox.clone(), cache.clone());
        let r1 = execute_task_dag(&make_dag(false), &cfg).unwrap();
        assert!(r1.ok);
        assert!(sandbox.join("stage/out.bin").is_file());

        // Second run with unchanged inputs hits cache!
        let r2 = execute_task_dag(&make_dag(false), &cfg).unwrap();
        assert!(r2.ok);
        assert_eq!(r2.status("producer"), Some(TaskStatus::CacheHit));
        assert_eq!(r2.status("stage"), Some(TaskStatus::CacheHit));

        // Third run fails upstream -> stale raw/out.bin AND stage/out.bin MUST be removed!
        fs::write(ws.join("flag.txt"), "broken").unwrap();
        let r3 = execute_task_dag(&make_dag(true), &cfg).unwrap();
        assert!(!r3.ok);
        assert_eq!(r3.status("producer"), Some(TaskStatus::Failed));
        assert_eq!(r3.status("stage"), Some(TaskStatus::BlockedByUpstream));
        assert!(!sandbox.join("raw/out.bin").exists());
        assert!(!sandbox.join("stage/out.bin").exists());

        let _ = fs::remove_dir_all(&dir);
    }
}
