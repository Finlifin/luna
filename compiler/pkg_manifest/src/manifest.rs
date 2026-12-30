//! Complete `package.fl` and Umbrella (`umbrella.fl` / root `package.fl`)
//! AST manifest parser, constant evaluator, workspace discovery, and dependency
//! graph resolver.
//!
//! Enforces Flurry package boundaries:
//! - Rejects `tier` fields on packages, umbrellas, and dependencies.
//! - Rejects explicit declarations of the five implicit built-in packages
//!   (`builtin`, `meta`, `build`, `attrs`, `verification`); permits explicit `std`.
//! - Sibling umbrella members do not gain implicit dependency access; every
//!   inter-member dependency must be explicitly declared in `dependencies`.
//! - `dev_dependencies` apply only to the primary package when requested (e.g.
//!   `luna test` or `--example`) and are never propagated transitively.
//! - Validates SemVer 2.0 versions and dependency constraints, detects cycles
//!   with full cycle paths (`a -> b -> c -> a`), and computes deterministic
//!   topological build/test order (dependencies before consumers).

use crate::SourcePackage;
use crate::semver::{Version, VersionReq};
use diagnostic::DiagnosticContext;
use parse::ast::{Ast, NodeIndex, NodeKind};
use parse::parser::Parser;
use rustc_span::source_map::{FilePathMapping, SourceMap};
use rustc_span::{FileName, RealFileName};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Component, Path, PathBuf};

/// The five built-in packages whose preludes are imported implicitly; user
/// manifests must never declare them in `dependencies` or `dev_dependencies`.
pub const IMPLICIT_BUILTIN_PACKAGES: &[&str] =
    &["builtin", "meta", "build", "attrs", "verification"];

/// Built-in sysroot packages that may be explicitly declared without a local `path`.
pub const EXPLICIT_SYSROOT_PACKAGES: &[&str] = &["std"];

/// Constant value produced by the `package.fl` / `umbrella.fl` AST evaluator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ManifestValue {
    Str(String),
    Int(i64),
    Bool(bool),
    Symbol(String),
    List(Vec<ManifestValue>),
    Object(BTreeMap<String, ManifestValue>),
}

impl ManifestValue {
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::Str(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_str_or_symbol(&self) -> Option<&str> {
        match self {
            Self::Str(s) | Self::Symbol(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_int(&self) -> Option<i64> {
        match self {
            Self::Int(n) => Some(*n),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(b) => Some(*b),
            _ => None,
        }
    }

    pub fn as_list(&self) -> Option<&[ManifestValue]> {
        match self {
            Self::List(items) => Some(items),
            _ => None,
        }
    }

    pub fn as_object(&self) -> Option<&BTreeMap<String, ManifestValue>> {
        match self {
            Self::Object(map) => Some(map),
            _ => None,
        }
    }
}

/// Dependency entry declared inside `dependencies`, `dev_dependencies`, or an
/// umbrella's shared `dependencies` table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DependencySpec {
    pub alias: String,
    pub package: Option<String>,
    pub namespace: Option<String>,
    pub version: Option<VersionReq>,
    pub version_raw: Option<String>,
    pub path: Option<PathBuf>,
    pub workspace: bool,
    pub optional: bool,
    pub features: Vec<String>,
    pub default_features: Option<bool>,
    pub is_sysroot_std: bool,
}

impl DependencySpec {
    /// Logical target package name (`package` override if present, otherwise `alias`).
    pub fn package_name(&self) -> &str {
        self.package.as_deref().unwrap_or(&self.alias)
    }
}

/// Umbrella/workspace section declared either in `umbrella.fl` or inside a root `package.fl`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UmbrellaSection {
    pub name: Option<String>,
    pub members: Vec<String>,
    pub exclude: Vec<String>,
    pub default_members: Vec<String>,
    pub dependencies: BTreeMap<String, DependencySpec>,
}

/// Parsed `package.fl` package definition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageManifest {
    pub manifest_path: PathBuf,
    pub root_dir: PathBuf,
    pub namespace: Option<String>,
    pub name: String,
    pub version: Option<Version>,
    pub description: Option<String>,
    pub license: Option<String>,
    pub authors: Vec<String>,
    pub entry: PathBuf,
    pub entry_explicit: bool,
    pub kind: Option<String>,
    pub bin: Option<PathBuf>,
    pub bins: BTreeMap<String, PathBuf>,
    pub examples: BTreeMap<String, PathBuf>,
    pub dependencies: BTreeMap<String, DependencySpec>,
    pub dev_dependencies: BTreeMap<String, DependencySpec>,
    pub features: BTreeMap<String, Vec<String>>,
    pub default_features: Vec<String>,
    pub implicit_prelude: Option<bool>,
    pub build_mode: Option<String>,
    pub opt_level: Option<u8>,
    pub umbrella: Option<UmbrellaSection>,
}

impl PackageManifest {
    pub fn version_display(&self) -> String {
        self.version
            .as_ref()
            .map(ToString::to_string)
            .unwrap_or_else(|| "0.0.0".to_owned())
    }

    pub fn entry_path(&self) -> PathBuf {
        self.root_dir.join(&self.entry)
    }

    /// Resolve the requested compilation target entry path and target output name.
    pub fn resolve_target(&self, target: &TargetSelection) -> Result<(PathBuf, String), String> {
        match target {
            TargetSelection::Default => {
                let path = self.entry_path();
                if !path.is_file() {
                    return Err(format!(
                        "package '{}' entry '{}' does not exist (from '{}')",
                        self.name,
                        path.display(),
                        self.manifest_path.display()
                    ));
                }
                Ok((path, self.name.clone()))
            }
            TargetSelection::DefaultBinary => {
                if let Some(bin) = &self.bin {
                    let path = self.root_dir.join(bin);
                    if !path.is_file() {
                        return Err(format!(
                            "package '{}' bin '{}' does not exist (from '{}')",
                            self.name,
                            path.display(),
                            self.manifest_path.display()
                        ));
                    }
                    return Ok((path, self.name.clone()));
                }
                let default_main = self.root_dir.join("src").join("main.fl");
                if default_main.is_file() {
                    return Ok((default_main, self.name.clone()));
                }
                if self.bins.len() == 1
                    && let Some((bin_name, rel)) = self.bins.iter().next()
                {
                    let path = self.root_dir.join(rel);
                    if !path.is_file() {
                        return Err(format!(
                            "package '{}' bin '{}' ('{}') does not exist",
                            self.name,
                            bin_name,
                            path.display()
                        ));
                    }
                    return Ok((path, bin_name.clone()));
                }
                if self.bins.len() > 1 {
                    let names = self.bins.keys().cloned().collect::<Vec<_>>().join(", ");
                    return Err(format!(
                        "package '{}' has multiple binaries ({names}); select one with --bin <name>",
                        self.name
                    ));
                }
                let path = self.entry_path();
                if !path.is_file() {
                    return Err(format!(
                        "package '{}' entry '{}' does not exist (from '{}')",
                        self.name,
                        path.display(),
                        self.manifest_path.display()
                    ));
                }
                Ok((path, self.name.clone()))
            }
            TargetSelection::Bin(name) => {
                if let Some(rel) = self.bins.get(name) {
                    let path = self.root_dir.join(rel);
                    if !path.is_file() {
                        return Err(format!(
                            "package '{}' bin '{}' ('{}') does not exist",
                            self.name,
                            name,
                            path.display()
                        ));
                    }
                    return Ok((path, name.clone()));
                }
                if name == &self.name {
                    if let Some(rel) = &self.bin {
                        let path = self.root_dir.join(rel);
                        if path.is_file() {
                            return Ok((path, name.clone()));
                        }
                    }
                    let main_path = self.root_dir.join("src").join("main.fl");
                    if main_path.is_file() {
                        return Ok((main_path, name.clone()));
                    }
                }
                let conventional = self
                    .root_dir
                    .join("src")
                    .join("bin")
                    .join(format!("{name}.fl"));
                if conventional.is_file() {
                    return Ok((conventional, name.clone()));
                }
                let mut available: Vec<String> = self.bins.keys().cloned().collect();
                if self.bin.is_some() || self.root_dir.join("src/main.fl").is_file() {
                    if !available.contains(&self.name) {
                        available.push(self.name.clone());
                    }
                }
                available.sort();
                let hint = if available.is_empty() {
                    "none declared".to_owned()
                } else {
                    format!("available: {}", available.join(", "))
                };
                Err(format!(
                    "binary target '{name}' not found in package '{}' ({hint})",
                    self.name
                ))
            }
            TargetSelection::Example(name) => {
                if let Some(rel) = self.examples.get(name) {
                    let path = self.root_dir.join(rel);
                    if !path.is_file() {
                        return Err(format!(
                            "package '{}' example '{}' ('{}') does not exist",
                            self.name,
                            name,
                            path.display()
                        ));
                    }
                    return Ok((path, name.clone()));
                }
                let conventional = self.root_dir.join("examples").join(format!("{name}.fl"));
                if conventional.is_file() {
                    return Ok((conventional, name.clone()));
                }
                let available: Vec<String> = self.examples.keys().cloned().collect();
                let hint = if available.is_empty() {
                    "none declared".to_owned()
                } else {
                    format!("available: {}", available.join(", "))
                };
                Err(format!(
                    "example target '{name}' not found in package '{}' ({hint})",
                    self.name
                ))
            }
        }
    }
}

/// Parsed top-level manifest file (`package.fl` or `umbrella.fl`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoadedManifest {
    /// A package manifest (`pub const PACKAGE = { ... }`), possibly also an umbrella.
    Package(PackageManifest),
    /// A virtual umbrella manifest (`pub const UMBRELLA = { ... }`) without a root package.
    VirtualUmbrella {
        manifest_path: PathBuf,
        root_dir: PathBuf,
        umbrella: UmbrellaSection,
    },
}

impl LoadedManifest {
    pub fn manifest_path(&self) -> &Path {
        match self {
            Self::Package(p) => &p.manifest_path,
            Self::VirtualUmbrella { manifest_path, .. } => manifest_path,
        }
    }

    pub fn root_dir(&self) -> &Path {
        match self {
            Self::Package(p) => &p.root_dir,
            Self::VirtualUmbrella { root_dir, .. } => root_dir,
        }
    }

    pub fn umbrella_section(&self) -> Option<&UmbrellaSection> {
        match self {
            Self::Package(p) => p.umbrella.as_ref(),
            Self::VirtualUmbrella { umbrella, .. } => Some(umbrella),
        }
    }

    pub fn as_package(&self) -> Option<&PackageManifest> {
        match self {
            Self::Package(p) => Some(p),
            Self::VirtualUmbrella { .. } => None,
        }
    }
}

/// Resolved Umbrella workspace with all expanded member packages.
#[derive(Debug, Clone)]
pub struct LoadedUmbrella {
    pub manifest_path: PathBuf,
    pub root_dir: PathBuf,
    pub name: Option<String>,
    pub root_package: Option<PackageManifest>,
    pub members: Vec<PackageManifest>,
    pub default_member_indices: Vec<usize>,
    pub shared_dependencies: BTreeMap<String, DependencySpec>,
}

impl LoadedUmbrella {
    /// Find a member by package name.
    pub fn find_member(&self, name: &str) -> Option<&PackageManifest> {
        self.members.iter().find(|m| m.name == name)
    }

    /// Find a member by canonical directory path.
    pub fn find_member_by_dir(&self, dir: &Path) -> Option<&PackageManifest> {
        let canon = canonical_or_absolute(dir);
        self.members
            .iter()
            .find(|m| canonical_or_absolute(&m.root_dir) == canon)
    }

    /// Return member indices in deterministic topological order (dependencies
    /// before consumers), validating inter-member cycles and SemVer constraints.
    pub fn topo_sorted_member_indices(&self) -> Result<Vec<usize>, String> {
        let mut by_dir: BTreeMap<PathBuf, usize> = BTreeMap::new();
        for (idx, member) in self.members.iter().enumerate() {
            by_dir.insert(canonical_or_absolute(&member.root_dir), idx);
        }

        // Build adjacency list: consumer -> [provider indices] (runtime deps only for build order).
        let mut deps_of: Vec<Vec<usize>> = vec![Vec::new(); self.members.len()];
        for (idx, member) in self.members.iter().enumerate() {
            for dep in member.dependencies.values() {
                let resolved_dep = resolve_workspace_dep(dep, Some(self))?;
                if resolved_dep.is_sysroot_std {
                    continue;
                }
                if let Ok(dep_dir) =
                    resolve_dependency_dir(&member.root_dir, &resolved_dep, Some(self))
                {
                    let key = canonical_or_absolute(&dep_dir);
                    if let Some(&provider_idx) = by_dir.get(&key) {
                        let target = &self.members[provider_idx];
                        validate_dependency_target(member, &resolved_dep, target)?;
                        if !deps_of[idx].contains(&provider_idx) {
                            deps_of[idx].push(provider_idx);
                        }
                    }
                }
            }
            // Deterministic tie-breaking by provider package name.
            deps_of[idx].sort_by(|&a, &b| self.members[a].name.cmp(&self.members[b].name));
        }

        // Deterministic DFS topological sort with full cycle path diagnostics.
        let mut order = Vec::with_capacity(self.members.len());
        let mut state: Vec<u8> = vec![0; self.members.len()]; // 0=unvisited, 1=visiting, 2=done
        let mut stack: Vec<usize> = Vec::new();

        // Sort starting roots by package name for deterministic output.
        let mut roots: Vec<usize> = (0..self.members.len()).collect();
        roots.sort_by(|&a, &b| self.members[a].name.cmp(&self.members[b].name));

        fn dfs(
            idx: usize,
            members: &[PackageManifest],
            deps_of: &[Vec<usize>],
            state: &mut [u8],
            stack: &mut Vec<usize>,
            order: &mut Vec<usize>,
        ) -> Result<(), String> {
            if state[idx] == 2 {
                return Ok(());
            }
            if state[idx] == 1 {
                let start = stack.iter().position(|&x| x == idx).unwrap_or(0);
                let cycle = stack[start..]
                    .iter()
                    .map(|&i| members[i].name.as_str())
                    .chain(std::iter::once(members[idx].name.as_str()))
                    .collect::<Vec<_>>()
                    .join(" -> ");
                return Err(format!("cyclic workspace dependency detected: {cycle}"));
            }
            state[idx] = 1;
            stack.push(idx);
            for &dep_idx in &deps_of[idx] {
                dfs(dep_idx, members, deps_of, state, stack, order)?;
            }
            stack.pop();
            state[idx] = 2;
            order.push(idx);
            Ok(())
        }

        for root in roots {
            dfs(
                root,
                &self.members,
                &deps_of,
                &mut state,
                &mut stack,
                &mut order,
            )?;
        }
        Ok(order)
    }

    /// Return members in deterministic topological order.
    pub fn topo_sorted_members(&self) -> Result<Vec<&PackageManifest>, String> {
        let indices = self.topo_sorted_member_indices()?;
        Ok(indices.into_iter().map(|i| &self.members[i]).collect())
    }
}

/// Which source entry inside a package to compile.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum TargetSelection {
    /// Package's default `entry` (`src/lib.fl` or `src/main.fl`).
    #[default]
    Default,
    /// Binary entry for `luna build` / `luna run` when `--bin` / `--example` is omitted.
    DefaultBinary,
    /// Specific named binary (`--bin <name>`).
    Bin(String),
    /// Specific named example (`--example <name>`).
    Example(String),
}

/// Options controlling package dependency graph resolution.
#[derive(Debug, Clone, Default)]
pub struct ResolveOptions {
    /// Include `dev_dependencies` of the primary package (never transitive).
    pub include_dev_dependencies: bool,
    /// Target entry selection for the primary package.
    pub target: TargetSelection,
}

/// Metadata for one resolved node in a package dependency graph.
#[derive(Debug, Clone)]
pub struct ResolvedNode {
    pub resolution_id: u32,
    pub identity: u64,
    pub manifest: PackageManifest,
    /// Actual entry file selected for this compilation (may differ from `manifest.entry` for primary `--bin`/`--example`).
    pub selected_entry: PathBuf,
    /// Outgoing resolved dependency edges `(alias, provider_resolution_id, is_dev)`.
    pub outgoing: Vec<(String, u32, bool)>,
}

/// Complete resolved dependency graph ready for compilation, testing, tree rendering, or locking.
#[derive(Debug, Clone)]
pub struct ResolvedGraph {
    pub packages: Vec<SourcePackage>,
    pub dependencies: Vec<(u32, String, u32)>,
    pub primary: u32,
    pub target_name: String,
    pub nodes: Vec<ResolvedNode>,
    /// Topological order of resolution IDs (dependencies first, consumers last).
    pub topo_order: Vec<u32>,
    pub input_was_directory: bool,
    pub umbrella_root: Option<PathBuf>,
}

impl ResolvedGraph {
    pub fn primary_node(&self) -> &ResolvedNode {
        self.nodes
            .iter()
            .find(|n| n.resolution_id == self.primary)
            .expect("primary node present")
    }

    pub fn node(&self, res_id: u32) -> Option<&ResolvedNode> {
        self.nodes.iter().find(|n| n.resolution_id == res_id)
    }
}

/// Byte spans inside a `package.fl` file used by `luna add` for AST-aware edits.
#[derive(Debug, Clone)]
pub struct ManifestEditSpans {
    pub package_object_open: usize,
    pub package_object_close: usize,
    pub dependencies_object: Option<(usize, usize)>,
    pub dev_dependencies_object: Option<(usize, usize)>,
}

/// Parse a `package.fl` or `umbrella.fl` file from disk.
pub fn parse_manifest_file(manifest_path: &Path) -> Result<LoadedManifest, String> {
    let text = fs::read_to_string(manifest_path).map_err(|err| {
        format!(
            "cannot read package manifest '{}': {err}",
            manifest_path.display()
        )
    })?;
    parse_manifest_str(manifest_path, &text)
}

/// Parse a `package.fl` file and require it to define a `PACKAGE` manifest.
pub fn parse_package_manifest(manifest_path: &Path) -> Result<PackageManifest, String> {
    match parse_manifest_file(manifest_path)? {
        LoadedManifest::Package(pkg) => Ok(pkg),
        LoadedManifest::VirtualUmbrella { .. } => Err(format!(
            "manifest '{}' defines `UMBRELLA` rather than `PACKAGE`",
            manifest_path.display()
        )),
    }
}

/// Parse a manifest from source text (used by disk parsing and `luna add` dry-run validation).
pub fn parse_manifest_str(manifest_path: &Path, text: &str) -> Result<LoadedManifest, String> {
    let (ast, source_map) = parse_manifest_ast(manifest_path, text)?;
    let consts = collect_top_level_consts(&ast, &source_map);
    let manifest_abs = canonical_or_absolute(manifest_path);
    let root_dir = manifest_abs
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf();

    let is_umbrella_file = manifest_path
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n == "umbrella.fl");

    if let Some(&package_node) = consts.get("PACKAGE") {
        let mut stack = BTreeSet::new();
        let val =
            eval_value(&ast, &source_map, &consts, package_node, &mut stack).map_err(|e| {
                format!(
                    "failed to evaluate `PACKAGE` in '{}': {e}",
                    manifest_path.display()
                )
            })?;
        let ManifestValue::Object(obj) = val else {
            return Err(format!(
                "package manifest '{}' `PACKAGE` must be an object literal",
                manifest_path.display()
            ));
        };
        let pkg = decode_package_object(manifest_path, &manifest_abs, &root_dir, &obj)?;
        return Ok(LoadedManifest::Package(pkg));
    }

    if let Some(&umbrella_node) = consts.get("UMBRELLA") {
        let mut stack = BTreeSet::new();
        let val =
            eval_value(&ast, &source_map, &consts, umbrella_node, &mut stack).map_err(|e| {
                format!(
                    "failed to evaluate `UMBRELLA` in '{}': {e}",
                    manifest_path.display()
                )
            })?;
        let ManifestValue::Object(obj) = val else {
            return Err(format!(
                "umbrella manifest '{}' `UMBRELLA` must be an object literal",
                manifest_path.display()
            ));
        };
        let umbrella = decode_umbrella_object(manifest_path, &obj)?;
        return Ok(LoadedManifest::VirtualUmbrella {
            manifest_path: manifest_abs,
            root_dir,
            umbrella,
        });
    }

    if is_umbrella_file {
        Err(format!(
            "umbrella manifest '{}' must define `pub const UMBRELLA = {{ ... }}`",
            manifest_path.display()
        ))
    } else {
        Err(format!(
            "package manifest '{}' must define `pub const PACKAGE = {{ ... }}`",
            manifest_path.display()
        ))
    }
}

/// Inspect byte spans of `PACKAGE`, `dependencies`, and `dev_dependencies` objects
/// in a `package.fl` text for safe AST-guided editing by `luna add`.
pub fn inspect_manifest_edit_spans(
    manifest_path: &Path,
    text: &str,
) -> Result<ManifestEditSpans, String> {
    let (ast, source_map) = parse_manifest_ast(manifest_path, text)?;
    let consts = collect_top_level_consts(&ast, &source_map);
    let Some(&package_node) = consts.get("PACKAGE") else {
        return Err(format!(
            "package manifest '{}' must define `pub const PACKAGE = {{ ... }}`",
            manifest_path.display()
        ));
    };
    let pkg_obj = resolve_expr_ref(&ast, &source_map, &consts, package_node, 0);
    if ast.get_node_kind(pkg_obj) != Some(NodeKind::Object) {
        return Err(format!(
            "package manifest '{}' `PACKAGE` must be an object literal",
            manifest_path.display()
        ));
    }
    let (pkg_lo, pkg_hi) = node_byte_range(&ast, &source_map, pkg_obj).ok_or_else(|| {
        format!(
            "cannot locate `PACKAGE` object span in '{}'",
            manifest_path.display()
        )
    })?;

    let mut deps_span = None;
    let mut dev_deps_span = None;
    for &prop in multi_children(&ast, pkg_obj) {
        if ast.get_node_kind(prop) == Some(NodeKind::Property) {
            let children = ast.get_children(prop);
            if children.len() >= 2 {
                let key = ident_text(&ast, &source_map, children[0]);
                let val = children[1];
                if key.as_deref() == Some("dependencies")
                    && ast.get_node_kind(val) == Some(NodeKind::Object)
                {
                    deps_span = node_byte_range(&ast, &source_map, val);
                } else if key.as_deref() == Some("dev_dependencies")
                    && ast.get_node_kind(val) == Some(NodeKind::Object)
                {
                    dev_deps_span = node_byte_range(&ast, &source_map, val);
                }
            }
        }
    }

    Ok(ManifestEditSpans {
        package_object_open: pkg_lo,
        package_object_close: pkg_hi,
        dependencies_object: deps_span,
        dev_dependencies_object: dev_deps_span,
    })
}

fn node_byte_range(ast: &Ast, source_map: &SourceMap, node: NodeIndex) -> Option<(usize, usize)> {
    let span = ast.get_span(node)?;
    let sf = source_map.lookup_source_file(span.lo());
    let start = (span.lo().0.saturating_sub(sf.start_pos.0)) as usize;
    let end = (span.hi().0.saturating_sub(sf.start_pos.0)) as usize;
    Some((start, end))
}

fn parse_manifest_ast(manifest_path: &Path, text: &str) -> Result<(Ast, SourceMap), String> {
    let source_map = SourceMap::new(FilePathMapping::empty());
    let source_file = source_map.new_source_file(
        FileName::Real(RealFileName::LocalPath(manifest_path.to_path_buf())),
        text.to_owned(),
    );
    let diag_ctx = DiagnosticContext::new_silent(&source_map);
    let mut macro_budget = macro_expander::MacroBudget::default();
    let (expanded, lex_errors) =
        macro_expander::expand_source_file(&source_map, &source_file, &mut macro_budget).map_err(
            |err| {
                format!(
                    "failed to lex package manifest '{}': {}",
                    manifest_path.display(),
                    err.message
                )
            },
        )?;
    if !lex_errors.is_empty() {
        return Err(format!(
            "lexical error in package manifest '{}'",
            manifest_path.display()
        ));
    }
    let mut parser = Parser::new(
        &source_map,
        expanded.tokens,
        expanded.symbols,
        expanded.start_pos,
    );
    parser.parse(&diag_ctx);
    if diag_ctx.has_errors() {
        return Err(format!(
            "syntax error in package manifest '{}'",
            manifest_path.display()
        ));
    }
    let ast = parser.finalize();
    drop(diag_ctx);
    Ok((ast, source_map))
}

fn decode_package_object(
    display_path: &Path,
    manifest_abs: &Path,
    root_dir: &Path,
    obj: &BTreeMap<String, ManifestValue>,
) -> Result<PackageManifest, String> {
    if obj.contains_key("tier") {
        return Err(format!(
            "package manifest '{}' must not specify `tier`",
            display_path.display()
        ));
    }
    const KNOWN_PACKAGE_FIELDS: &[&str] = &[
        "name",
        "namespace",
        "version",
        "description",
        "license",
        "authors",
        "kind",
        "bin",
        "bins",
        "examples",
        "entry",
        "dependencies",
        "dev_dependencies",
        "features",
        "default_features",
        "implicit_prelude",
        "build_mode",
        "opt_level",
        "members",
        "exclude",
        "default_members",
    ];
    for key in obj.keys() {
        if !KNOWN_PACKAGE_FIELDS.contains(&key.as_str()) {
            return Err(format!(
                "package manifest '{}' contains unknown field `{key}`",
                display_path.display()
            ));
        }
    }

    let default_name = root_dir
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("package")
        .to_owned();

    let name = match obj.get("name") {
        Some(v) => v
            .as_str()
            .ok_or_else(|| {
                format!(
                    "package manifest '{}' field `name` must be a string",
                    display_path.display()
                )
            })?
            .to_owned(),
        None => default_name,
    };
    if name.is_empty() {
        return Err(format!(
            "package manifest '{}' field `name` must not be empty",
            display_path.display()
        ));
    }

    let namespace = opt_string_field(display_path, obj, "namespace")?;
    let version = match opt_string_field(display_path, obj, "version")? {
        Some(raw) => Some(Version::parse(&raw).map_err(|e| {
            format!(
                "package manifest '{}' invalid `version`: {e}",
                display_path.display()
            )
        })?),
        None => None,
    };
    let description = opt_string_field(display_path, obj, "description")?;
    let license = opt_string_field(display_path, obj, "license")?;
    let authors = opt_string_list_field(display_path, obj, "authors")?;
    let kind = match obj.get("kind") {
        Some(v) => Some(
            v.as_str_or_symbol()
                .ok_or_else(|| {
                    format!(
                        "package manifest '{}' field `kind` must be a string or symbol",
                        display_path.display()
                    )
                })?
                .to_owned(),
        ),
        None => None,
    };
    let bin = opt_string_field(display_path, obj, "bin")?
        .map(|raw| validate_package_relative_path(display_path, root_dir, "bin", &raw))
        .transpose()?;
    let mut bins = BTreeMap::new();
    for (k, v) in opt_string_map_field(display_path, obj, "bins")? {
        let p = validate_package_relative_path(display_path, root_dir, "bins", &v)?;
        bins.insert(k, p);
    }
    let mut examples = BTreeMap::new();
    for (k, v) in opt_string_map_field(display_path, obj, "examples")? {
        let p = validate_package_relative_path(display_path, root_dir, "examples", &v)?;
        examples.insert(k, p);
    }

    let (entry, entry_explicit) = match opt_string_field(display_path, obj, "entry")? {
        Some(raw) => (
            validate_package_relative_path(display_path, root_dir, "entry", &raw)?,
            true,
        ),
        None => (smart_default_entry(root_dir, bin.as_deref()), false),
    };

    let dependencies = decode_dependency_table(display_path, obj, "dependencies")?;
    let dev_dependencies = decode_dependency_table(display_path, obj, "dev_dependencies")?;

    let mut features = BTreeMap::new();
    if let Some(feat_val) = obj.get("features") {
        let ManifestValue::Object(feat_obj) = feat_val else {
            return Err(format!(
                "package manifest '{}' field `features` must be an object literal",
                display_path.display()
            ));
        };
        for (fname, fval) in feat_obj {
            match fval {
                ManifestValue::List(items) => {
                    let mut list = Vec::with_capacity(items.len());
                    for item in items {
                        let s = item.as_str().ok_or_else(|| {
                            format!(
                                "package manifest '{}' feature '{fname}' items must be strings",
                                display_path.display()
                            )
                        })?;
                        list.push(s.to_owned());
                    }
                    features.insert(fname.clone(), list);
                }
                ManifestValue::Bool(_) => {
                    features.insert(fname.clone(), Vec::new());
                }
                _ => {
                    return Err(format!(
                        "package manifest '{}' feature '{fname}' must be a string array or bool",
                        display_path.display()
                    ));
                }
            }
        }
    }

    let default_features = opt_string_list_field(display_path, obj, "default_features")?;
    let implicit_prelude = opt_bool_field(display_path, obj, "implicit_prelude")?;
    let build_mode = match obj.get("build_mode") {
        Some(v) => Some(
            v.as_str_or_symbol()
                .ok_or_else(|| {
                    format!(
                        "package manifest '{}' field `build_mode` must be a string or symbol",
                        display_path.display()
                    )
                })?
                .to_owned(),
        ),
        None => None,
    };
    let opt_level = match obj.get("opt_level") {
        Some(v) => {
            let n = v.as_int().ok_or_else(|| {
                format!(
                    "package manifest '{}' field `opt_level` must be an integer 0..=3",
                    display_path.display()
                )
            })?;
            if !(0..=3).contains(&n) {
                return Err(format!(
                    "package manifest '{}' field `opt_level` must be between 0 and 3 (got {n})",
                    display_path.display()
                ));
            }
            Some(n as u8)
        }
        None => None,
    };

    let umbrella = if obj.contains_key("members") {
        Some(UmbrellaSection {
            name: Some(name.clone()),
            members: opt_string_list_field(display_path, obj, "members")?,
            exclude: opt_string_list_field(display_path, obj, "exclude")?,
            default_members: opt_string_list_field(display_path, obj, "default_members")?,
            dependencies: dependencies.clone(),
        })
    } else {
        None
    };

    Ok(PackageManifest {
        manifest_path: manifest_abs.to_path_buf(),
        root_dir: root_dir.to_path_buf(),
        namespace,
        name,
        version,
        description,
        license,
        authors,
        entry,
        entry_explicit,
        kind,
        bin,
        bins,
        examples,
        dependencies,
        dev_dependencies,
        features,
        default_features,
        implicit_prelude,
        build_mode,
        opt_level,
        umbrella,
    })
}

fn validate_package_relative_path(
    display_path: &Path,
    root_dir: &Path,
    field: &str,
    raw: &str,
) -> Result<PathBuf, String> {
    use std::path::Component;
    if raw.trim().is_empty() {
        return Err(format!(
            "package manifest '{}' field `{field}` must not be empty",
            display_path.display()
        ));
    }
    let rel = PathBuf::from(raw);
    if rel.is_absolute()
        || rel.components().any(|c| {
            matches!(
                c,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        })
    {
        return Err(format!(
            "package manifest '{}' field `{field}` path '{raw}' must be relative to the package root without `..`",
            display_path.display()
        ));
    }
    let joined = root_dir.join(&rel);
    if joined.exists() {
        if let (Ok(canon_root), Ok(canon_target)) =
            (fs::canonicalize(root_dir), fs::canonicalize(&joined))
        {
            if !canon_target.starts_with(&canon_root) {
                return Err(format!(
                    "package manifest '{}' field `{field}` path '{raw}' escapes package root",
                    display_path.display()
                ));
            }
        }
    }
    Ok(rel)
}

fn smart_default_entry(root_dir: &Path, bin: Option<&Path>) -> PathBuf {
    if root_dir.join("src/lib.fl").is_file() {
        return PathBuf::from("src/lib.fl");
    }
    if let Some(bin_path) = bin {
        return bin_path.to_path_buf();
    }
    if root_dir.join("src/main.fl").is_file() {
        return PathBuf::from("src/main.fl");
    }
    PathBuf::from("src/lib.fl")
}

fn decode_umbrella_object(
    display_path: &Path,
    obj: &BTreeMap<String, ManifestValue>,
) -> Result<UmbrellaSection, String> {
    if obj.contains_key("tier") {
        return Err(format!(
            "umbrella manifest '{}' must not specify `tier`",
            display_path.display()
        ));
    }
    const KNOWN_UMBRELLA_FIELDS: &[&str] = &[
        "name",
        "members",
        "exclude",
        "default_members",
        "dependencies",
    ];
    for key in obj.keys() {
        if !KNOWN_UMBRELLA_FIELDS.contains(&key.as_str()) {
            return Err(format!(
                "umbrella manifest '{}' contains unknown field `{key}`",
                display_path.display()
            ));
        }
    }
    let name = opt_string_field(display_path, obj, "name")?;
    let members = opt_string_list_field(display_path, obj, "members")?;
    let exclude = opt_string_list_field(display_path, obj, "exclude")?;
    let default_members = opt_string_list_field(display_path, obj, "default_members")?;
    let dependencies = decode_dependency_table(display_path, obj, "dependencies")?;
    Ok(UmbrellaSection {
        name,
        members,
        exclude,
        default_members,
        dependencies,
    })
}

fn decode_dependency_table(
    display_path: &Path,
    parent: &BTreeMap<String, ManifestValue>,
    field: &str,
) -> Result<BTreeMap<String, DependencySpec>, String> {
    let mut deps = BTreeMap::new();
    let Some(table_val) = parent.get(field) else {
        return Ok(deps);
    };
    let ManifestValue::Object(table) = table_val else {
        return Err(format!(
            "package manifest '{}' `{field}` must be an object literal",
            display_path.display()
        ));
    };
    for (alias, dep_val) in table {
        if IMPLICIT_BUILTIN_PACKAGES.contains(&alias.as_str()) {
            return Err(format!(
                "package manifest '{}' must not declare implicit built-in dependency '{}' (only `std` is declared explicitly)",
                display_path.display(),
                alias
            ));
        }
        let ManifestValue::Object(dep_obj) = dep_val else {
            return Err(format!(
                "package manifest '{}' dependency '{}' must be an object literal",
                display_path.display(),
                alias
            ));
        };
        if dep_obj.contains_key("tier") {
            return Err(format!(
                "package manifest '{}' dependency '{}' must not specify `tier`",
                display_path.display(),
                alias
            ));
        }
        const KNOWN_DEP_FIELDS: &[&str] = &[
            "package",
            "namespace",
            "version",
            "path",
            "workspace",
            "optional",
            "features",
            "default_features",
        ];
        for key in dep_obj.keys() {
            if !KNOWN_DEP_FIELDS.contains(&key.as_str()) {
                return Err(format!(
                    "package manifest '{}' dependency '{}' contains unknown field `{key}`",
                    display_path.display(),
                    alias
                ));
            }
        }
        let package = opt_string_field(display_path, dep_obj, "package")?;
        if let Some(pkg_name) = &package {
            if IMPLICIT_BUILTIN_PACKAGES.contains(&pkg_name.as_str()) {
                return Err(format!(
                    "package manifest '{}' must not declare implicit built-in dependency '{}' (only `std` is declared explicitly)",
                    display_path.display(),
                    pkg_name
                ));
            }
        }
        let namespace = opt_string_field(display_path, dep_obj, "namespace")?;
        let version_raw = opt_string_field(display_path, dep_obj, "version")?;
        let version = match &version_raw {
            Some(raw) => Some(VersionReq::parse(raw).map_err(|e| {
                format!(
                    "package manifest '{}' dependency '{}' invalid `version`: {e}",
                    display_path.display(),
                    alias
                )
            })?),
            None => None,
        };
        let path = opt_string_field(display_path, dep_obj, "path")?.map(PathBuf::from);
        let workspace = opt_bool_field(display_path, dep_obj, "workspace")?.unwrap_or(false);
        if workspace && path.is_some() {
            return Err(format!(
                "package manifest '{}' dependency '{}' cannot specify both `workspace: true` and `path`",
                display_path.display(),
                alias
            ));
        }
        let optional = opt_bool_field(display_path, dep_obj, "optional")?.unwrap_or(false);
        let features = opt_string_list_field(display_path, dep_obj, "features")?;
        let default_features = opt_bool_field(display_path, dep_obj, "default_features")?;
        let target_name = package.as_deref().unwrap_or(alias.as_str());
        let is_sysroot_std =
            EXPLICIT_SYSROOT_PACKAGES.contains(&target_name) && path.is_none() && !workspace;

        deps.insert(
            alias.clone(),
            DependencySpec {
                alias: alias.clone(),
                package,
                namespace,
                version,
                version_raw,
                path,
                workspace,
                optional,
                features,
                default_features,
                is_sysroot_std,
            },
        );
    }
    Ok(deps)
}

fn opt_string_field(
    display_path: &Path,
    obj: &BTreeMap<String, ManifestValue>,
    key: &str,
) -> Result<Option<String>, String> {
    match obj.get(key) {
        Some(val) => val.as_str().map(|s| Some(s.to_owned())).ok_or_else(|| {
            format!(
                "package manifest '{}' field `{key}` must be a string",
                display_path.display()
            )
        }),
        None => Ok(None),
    }
}

fn opt_bool_field(
    display_path: &Path,
    obj: &BTreeMap<String, ManifestValue>,
    key: &str,
) -> Result<Option<bool>, String> {
    match obj.get(key) {
        Some(val) => val.as_bool().map(Some).ok_or_else(|| {
            format!(
                "package manifest '{}' field `{key}` must be a boolean",
                display_path.display()
            )
        }),
        None => Ok(None),
    }
}

fn opt_string_list_field(
    display_path: &Path,
    obj: &BTreeMap<String, ManifestValue>,
    key: &str,
) -> Result<Vec<String>, String> {
    let Some(val) = obj.get(key) else {
        return Ok(Vec::new());
    };
    let items = val.as_list().ok_or_else(|| {
        format!(
            "package manifest '{}' field `{key}` must be an array of strings",
            display_path.display()
        )
    })?;
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let s = item.as_str().ok_or_else(|| {
            format!(
                "package manifest '{}' field `{key}` elements must be strings",
                display_path.display()
            )
        })?;
        out.push(s.to_owned());
    }
    Ok(out)
}

fn opt_string_map_field(
    display_path: &Path,
    obj: &BTreeMap<String, ManifestValue>,
    key: &str,
) -> Result<BTreeMap<String, String>, String> {
    let Some(val) = obj.get(key) else {
        return Ok(BTreeMap::new());
    };
    let map = val.as_object().ok_or_else(|| {
        format!(
            "package manifest '{}' field `{key}` must be an object literal",
            display_path.display()
        )
    })?;
    let mut out = BTreeMap::new();
    for (k, v) in map {
        let s = v.as_str().ok_or_else(|| {
            format!(
                "package manifest '{}' field `{key}.{k}` must be a string",
                display_path.display()
            )
        })?;
        out.insert(k.clone(), s.to_owned());
    }
    Ok(out)
}

// ---------- AST Constant Evaluator ----------

fn multi_children(ast: &Ast, node: NodeIndex) -> &[NodeIndex] {
    let slots = ast.get_children(node);
    slots
        .first()
        .and_then(|&head| ast.get_multi_child_slice(head))
        .unwrap_or(&[])
}

fn collect_top_level_consts(ast: &Ast, source_map: &SourceMap) -> BTreeMap<String, NodeIndex> {
    let mut consts = BTreeMap::new();
    for &item in multi_children(ast, ast.root) {
        let unwrapped = match ast.get_node_kind(item) {
            Some(NodeKind::Pub) => ast.get_children(item).first().copied().unwrap_or(0),
            _ => item,
        };
        match ast.get_node_kind(unwrapped) {
            Some(NodeKind::ConstDecl | NodeKind::ConstDef) => {
                let children = ast.get_children(unwrapped);
                if children.len() >= 3
                    && let Some(name) = ident_text(ast, source_map, children[0])
                {
                    consts.insert(name, children[2]);
                }
            }
            _ => {}
        }
    }
    consts
}

fn resolve_expr_ref(
    ast: &Ast,
    source_map: &SourceMap,
    consts: &BTreeMap<String, NodeIndex>,
    node: NodeIndex,
    depth: usize,
) -> NodeIndex {
    if depth >= 32 {
        return node;
    }
    if ast.get_node_kind(node) == Some(NodeKind::Id)
        && let Some(name) = ident_text(ast, source_map, node)
        && let Some(&target) = consts.get(&name)
    {
        return resolve_expr_ref(ast, source_map, consts, target, depth + 1);
    }
    node
}

fn ident_text(ast: &Ast, source_map: &SourceMap, node: NodeIndex) -> Option<String> {
    match ast.get_node_kind(node) {
        Some(NodeKind::Id) => ast.source_content(node, source_map),
        _ => None,
    }
}

fn eval_value(
    ast: &Ast,
    source_map: &SourceMap,
    consts: &BTreeMap<String, NodeIndex>,
    node: NodeIndex,
    visiting_consts: &mut BTreeSet<String>,
) -> Result<ManifestValue, String> {
    let kind = ast
        .get_node_kind(node)
        .ok_or_else(|| "invalid AST node in manifest".to_owned())?;
    match kind {
        NodeKind::Id => {
            let name = ident_text(ast, source_map, node)
                .ok_or_else(|| "cannot read identifier in manifest".to_owned())?;
            let &target = consts
                .get(&name)
                .ok_or_else(|| format!("undefined constant '{name}' in manifest"))?;
            if !visiting_consts.insert(name.clone()) {
                return Err(format!("cyclic constant reference '{name}' in manifest"));
            }
            let val = eval_value(ast, source_map, consts, target, visiting_consts);
            visiting_consts.remove(&name);
            val
        }
        NodeKind::Str => {
            let raw = ast
                .source_content(node, source_map)
                .ok_or_else(|| "cannot read string literal".to_owned())?;
            let decoded = unquote_flurry_string(&raw)
                .ok_or_else(|| format!("invalid string literal {raw}"))?;
            Ok(ManifestValue::Str(decoded))
        }
        NodeKind::StringConcat => {
            let mut out = String::new();
            for &child in multi_children(ast, node) {
                let val = eval_value(ast, source_map, consts, child, visiting_consts)?;
                let ManifestValue::Str(part) = val else {
                    return Err("string concatenation expects string literal".into());
                };
                out.push_str(&part);
            }
            Ok(ManifestValue::Str(out))
        }
        NodeKind::PostfixAdd if ast.decode_op_postfix(node) == parse::ast::OpPostfix::PLUS => {
            let children = ast.get_children(node);
            if children.len() < 2 {
                return Err("malformed `++` expression in manifest".into());
            }
            let left = eval_value(ast, source_map, consts, children[0], visiting_consts)?;
            let right = eval_value(ast, source_map, consts, children[1], visiting_consts)?;
            match (left, right) {
                (ManifestValue::Str(mut a), ManifestValue::Str(b)) => {
                    a.push_str(&b);
                    Ok(ManifestValue::Str(a))
                }
                (ManifestValue::List(mut a), ManifestValue::List(b)) => {
                    a.extend(b);
                    Ok(ManifestValue::List(a))
                }
                _ => Err("`++` in manifest requires two strings or two arrays".into()),
            }
        }
        NodeKind::Int => {
            let raw = ast
                .source_content(node, source_map)
                .ok_or_else(|| "cannot read integer literal".to_owned())?;
            let parsed = parse_flurry_int(&raw)
                .ok_or_else(|| format!("invalid integer literal '{raw}' in manifest"))?;
            Ok(ManifestValue::Int(parsed))
        }
        NodeKind::Negative => {
            let children = ast.get_children(node);
            let inner = *children
                .first()
                .ok_or_else(|| "malformed unary `-` in manifest".to_owned())?;
            let val = eval_value(ast, source_map, consts, inner, visiting_consts)?;
            let ManifestValue::Int(n) = val else {
                return Err("unary `-` in manifest requires an integer".into());
            };
            n.checked_neg()
                .map(ManifestValue::Int)
                .ok_or_else(|| "integer overflow in unary `-`".to_owned())
        }
        NodeKind::Add | NodeKind::Sub | NodeKind::Mul | NodeKind::Div | NodeKind::Mod => {
            let children = ast.get_children(node);
            if children.len() < 2 {
                return Err("malformed arithmetic expression in manifest".into());
            }
            let ManifestValue::Int(a) =
                eval_value(ast, source_map, consts, children[0], visiting_consts)?
            else {
                return Err("arithmetic in manifest requires integer operands".into());
            };
            let ManifestValue::Int(b) =
                eval_value(ast, source_map, consts, children[1], visiting_consts)?
            else {
                return Err("arithmetic in manifest requires integer operands".into());
            };
            let out = match kind {
                NodeKind::Add => a.checked_add(b),
                NodeKind::Sub => a.checked_sub(b),
                NodeKind::Mul => a.checked_mul(b),
                NodeKind::Div => {
                    if b == 0 {
                        return Err("division by zero in manifest".into());
                    }
                    a.checked_div(b)
                }
                NodeKind::Mod => {
                    if b == 0 {
                        return Err("modulo by zero in manifest".into());
                    }
                    a.checked_rem(b)
                }
                other => {
                    return Err(format!(
                        "unsupported manifest arithmetic operator {other:?}"
                    ));
                }
            };
            out.map(ManifestValue::Int)
                .ok_or_else(|| "integer overflow in manifest arithmetic".to_owned())
        }
        NodeKind::Bool => {
            let raw = ast
                .source_content(node, source_map)
                .ok_or_else(|| "cannot read boolean literal".to_owned())?;
            match raw.trim() {
                "true" => Ok(ManifestValue::Bool(true)),
                "false" => Ok(ManifestValue::Bool(false)),
                other => Err(format!("invalid boolean literal '{other}'")),
            }
        }
        NodeKind::BoolNot => {
            let children = ast.get_children(node);
            let inner = *children
                .first()
                .ok_or_else(|| "malformed `not` expression".to_owned())?;
            let ManifestValue::Bool(b) =
                eval_value(ast, source_map, consts, inner, visiting_consts)?
            else {
                return Err("`not` in manifest requires a boolean".into());
            };
            Ok(ManifestValue::Bool(!b))
        }
        NodeKind::BoolAnd | NodeKind::BoolOr => {
            let children = ast.get_children(node);
            if children.len() < 2 {
                return Err("malformed boolean expression".into());
            }
            let ManifestValue::Bool(a) =
                eval_value(ast, source_map, consts, children[0], visiting_consts)?
            else {
                return Err("boolean operator in manifest requires booleans".into());
            };
            let ManifestValue::Bool(b) =
                eval_value(ast, source_map, consts, children[1], visiting_consts)?
            else {
                return Err("boolean operator in manifest requires booleans".into());
            };
            Ok(ManifestValue::Bool(if kind == NodeKind::BoolAnd {
                a && b
            } else {
                a || b
            }))
        }
        NodeKind::Symbol => {
            let children = ast.get_children(node);
            if let Some(&id_node) = children.first()
                && let Some(name) = ident_text(ast, source_map, id_node)
            {
                return Ok(ManifestValue::Symbol(name));
            }
            let raw = ast
                .source_content(node, source_map)
                .ok_or_else(|| "cannot read symbol literal".to_owned())?;
            Ok(ManifestValue::Symbol(
                raw.trim().trim_start_matches('.').to_owned(),
            ))
        }
        NodeKind::ListOf => {
            let mut items = Vec::new();
            for &child in multi_children(ast, node) {
                if ast.get_node_kind(child) == Some(NodeKind::ExpandArg) {
                    let inner = ast.get_children(child).first().copied().unwrap_or(0);
                    let ManifestValue::List(spread) =
                        eval_value(ast, source_map, consts, inner, visiting_consts)?
                    else {
                        return Err("list spread `...` in manifest requires an array".into());
                    };
                    items.extend(spread);
                } else {
                    items.push(eval_value(ast, source_map, consts, child, visiting_consts)?);
                }
            }
            Ok(ManifestValue::List(items))
        }
        NodeKind::Object => {
            let mut map = BTreeMap::new();
            let mut explicit_keys = BTreeSet::new();
            for &entry in multi_children(ast, node) {
                match ast.get_node_kind(entry) {
                    Some(NodeKind::Property) => {
                        let children = ast.get_children(entry);
                        if children.len() < 2 {
                            return Err("malformed object property in manifest".into());
                        }
                        let key = ident_text(ast, source_map, children[0]).ok_or_else(|| {
                            "object property key in manifest must be an identifier".to_owned()
                        })?;
                        let val =
                            eval_value(ast, source_map, consts, children[1], visiting_consts)?;
                        if !explicit_keys.insert(key.clone()) {
                            return Err(format!(
                                "duplicate key '{key}' in manifest object literal"
                            ));
                        }
                        map.insert(key, val);
                    }
                    Some(NodeKind::Id) => {
                        let key = ident_text(ast, source_map, entry)
                            .ok_or_else(|| "invalid shorthand property in manifest".to_owned())?;
                        let val = eval_value(ast, source_map, consts, entry, visiting_consts)?;
                        if !explicit_keys.insert(key.clone()) {
                            return Err(format!(
                                "duplicate key '{key}' in manifest object literal"
                            ));
                        }
                        map.insert(key, val);
                    }
                    Some(NodeKind::ExpandArg) => {
                        let inner = ast.get_children(entry).first().copied().unwrap_or(0);
                        let ManifestValue::Object(spread) =
                            eval_value(ast, source_map, consts, inner, visiting_consts)?
                        else {
                            return Err("object spread `...` in manifest requires an object".into());
                        };
                        for (k, v) in spread {
                            if !explicit_keys.contains(&k) {
                                map.insert(k, v);
                            }
                        }
                    }
                    other => {
                        return Err(format!(
                            "unsupported entry ({other:?}) inside manifest object literal"
                        ));
                    }
                }
            }
            Ok(ManifestValue::Object(map))
        }
        NodeKind::Block if multi_children(ast, node).is_empty() => {
            Ok(ManifestValue::Object(BTreeMap::new()))
        }
        NodeKind::Projection => {
            let children = ast.get_children(node);
            if children.len() < 2 {
                return Err("malformed projection expression in manifest".into());
            }
            let base = eval_value(ast, source_map, consts, children[0], visiting_consts)?;
            let field = ident_text(ast, source_map, children[1])
                .ok_or_else(|| "projection field must be an identifier".to_owned())?;
            let ManifestValue::Object(map) = base else {
                return Err(format!(
                    "cannot access field '.{field}' on non-object value in manifest"
                ));
            };
            map.get(&field)
                .cloned()
                .ok_or_else(|| format!("field '{field}' not found on manifest object"))
        }
        other => Err(format!(
            "unsupported constant expression ({other:?}) in manifest"
        )),
    }
}

fn unquote_flurry_string(raw: &str) -> Option<String> {
    let inner = raw.strip_prefix('"')?.strip_suffix('"')?;
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.next()? {
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                '0' => out.push('\0'),
                '\\' => out.push('\\'),
                '"' => out.push('"'),
                '\'' => out.push('\''),
                'x' => {
                    let h1 = chars.next()?;
                    let h2 = chars.next()?;
                    let byte = u8::from_str_radix(&format!("{h1}{h2}"), 16).ok()?;
                    out.push(byte as char);
                }
                'u' => {
                    if chars.next()? != '{' {
                        return None;
                    }
                    let mut hex = String::new();
                    for c in chars.by_ref() {
                        if c == '}' {
                            break;
                        }
                        hex.push(c);
                    }
                    let code = u32::from_str_radix(&hex, 16).ok()?;
                    out.push(char::from_u32(code)?);
                }
                other => out.push(other),
            }
        } else {
            out.push(ch);
        }
    }
    Some(out)
}

fn parse_flurry_int(raw: &str) -> Option<i64> {
    let s = raw.trim();
    // Strip optional integer type suffix (e.g. `u8`, `i32`, `u64`, `usize`, `isize`).
    let stripped = [
        "i128", "u128", "isize", "usize", "i64", "u64", "i32", "u32", "i16", "u16", "i8", "u8",
    ]
    .iter()
    .find_map(|suffix| s.strip_suffix(suffix))
    .unwrap_or(s);
    let cleaned: String = stripped.chars().filter(|&c| c != '_').collect();
    if let Some(hex) = cleaned
        .strip_prefix("0x")
        .or_else(|| cleaned.strip_prefix("0X"))
    {
        i64::from_str_radix(hex, 16).ok()
    } else if let Some(oct) = cleaned
        .strip_prefix("0o")
        .or_else(|| cleaned.strip_prefix("0O"))
    {
        i64::from_str_radix(oct, 8).ok()
    } else if let Some(bin) = cleaned
        .strip_prefix("0b")
        .or_else(|| cleaned.strip_prefix("0B"))
    {
        i64::from_str_radix(bin, 2).ok()
    } else {
        cleaned.parse::<i64>().ok()
    }
}

// ---------- Umbrella Discovery & Member Glob Expansion ----------

/// Load an Umbrella workspace directly from a directory or manifest file.
pub fn load_umbrella_from_manifest(manifest_path: &Path) -> Result<LoadedUmbrella, String> {
    let loaded = parse_manifest_file(manifest_path)?;
    let Some(section) = loaded.umbrella_section().cloned() else {
        return Err(format!(
            "manifest '{}' is not an umbrella (missing `members` / `UMBRELLA`)",
            manifest_path.display()
        ));
    };
    let root_dir = loaded.root_dir().to_path_buf();
    let root_package = loaded.as_package().cloned();
    build_loaded_umbrella(
        loaded.manifest_path().to_path_buf(),
        root_dir,
        section,
        root_package,
    )
}

fn build_loaded_umbrella(
    manifest_path: PathBuf,
    root_dir: PathBuf,
    section: UmbrellaSection,
    root_package: Option<PackageManifest>,
) -> Result<LoadedUmbrella, String> {
    let mut excluded_dirs: BTreeSet<PathBuf> = BTreeSet::new();
    for pat in &section.exclude {
        for dir in expand_member_pattern(&root_dir, pat, false)? {
            excluded_dirs.insert(canonical_or_absolute(&dir));
        }
    }

    let mut member_dirs: Vec<PathBuf> = Vec::new();
    let mut seen_dirs: BTreeSet<PathBuf> = BTreeSet::new();
    if let Some(root_pkg) = &root_package {
        let canon = canonical_or_absolute(&root_pkg.root_dir);
        if !excluded_dirs.contains(&canon) && seen_dirs.insert(canon) {
            member_dirs.push(root_pkg.root_dir.clone());
        }
    }
    for pat in &section.members {
        let is_glob = pat.contains('*');
        let matched = expand_member_pattern(&root_dir, pat, !is_glob)?;
        for dir in matched {
            let canon = canonical_or_absolute(&dir);
            if excluded_dirs.contains(&canon) {
                continue;
            }
            let member_manifest = dir.join("package.fl");
            if is_glob && !member_manifest.is_file() {
                continue;
            }
            if !member_manifest.is_file() {
                return Err(format!(
                    "umbrella member '{}' (from '{}') is missing package.fl",
                    dir.display(),
                    manifest_path.display()
                ));
            }
            if seen_dirs.insert(canon) {
                member_dirs.push(dir);
            }
        }
    }

    let mut members = Vec::with_capacity(member_dirs.len());
    let mut seen_names: BTreeMap<String, PathBuf> = BTreeMap::new();
    for dir in member_dirs {
        let pkg = if let Some(rp) = root_package
            .as_ref()
            .filter(|rp| canonical_or_absolute(&rp.root_dir) == canonical_or_absolute(&dir))
        {
            rp.clone()
        } else {
            parse_package_manifest(&dir.join("package.fl"))?
        };
        if let Some(prev) = seen_names.insert(pkg.name.clone(), pkg.root_dir.clone()) {
            return Err(format!(
                "duplicate umbrella member name '{}' at '{}' and '{}'",
                pkg.name,
                prev.display(),
                pkg.root_dir.display()
            ));
        }
        members.push(pkg);
    }

    let mut default_member_indices = Vec::new();
    if !section.default_members.is_empty() {
        for pat in &section.default_members {
            let is_glob = pat.contains('*');
            let matched = expand_member_pattern(&root_dir, pat, !is_glob)?;
            for dir in matched {
                let canon = canonical_or_absolute(&dir);
                if let Some(idx) = members
                    .iter()
                    .position(|m| canonical_or_absolute(&m.root_dir) == canon)
                {
                    if !default_member_indices.contains(&idx) {
                        default_member_indices.push(idx);
                    }
                } else if !is_glob {
                    return Err(format!(
                        "umbrella default_members entry '{}' is not a member of '{}'",
                        pat,
                        manifest_path.display()
                    ));
                }
            }
        }
    }

    Ok(LoadedUmbrella {
        manifest_path,
        root_dir,
        name: section.name,
        root_package,
        members,
        default_member_indices,
        shared_dependencies: section.dependencies,
    })
}

/// An ordinary module named `umbrella.fl` may sit between a source entry and
/// its package root. Only skip a successfully parsed module without any
/// manifest declaration. Unreadable or malformed candidates must still reach
/// the manifest loader so discovery never hides a configuration error.
pub fn is_umbrella_manifest_candidate(path: &Path) -> bool {
    if !path.is_file() {
        return false;
    }
    let Ok(text) = fs::read_to_string(path) else {
        return true;
    };
    let Ok((ast, source_map)) = parse_manifest_ast(path, &text) else {
        return true;
    };
    let consts = collect_top_level_consts(&ast, &source_map);
    consts.contains_key("UMBRELLA") || consts.contains_key("PACKAGE")
}

/// Discover the nearest enclosing Umbrella workspace starting from `start`
/// (a file or directory). If `start` belongs to a member directory, returns
/// the ancestor Umbrella only if that member is actually included (not excluded).
pub fn discover_umbrella(start: &Path) -> Result<Option<LoadedUmbrella>, String> {
    let start_dir = if start.is_dir() {
        canonical_or_absolute(start)
    } else if let Some(parent) = start.parent() {
        canonical_or_absolute(if parent.as_os_str().is_empty() {
            Path::new(".")
        } else {
            parent
        })
    } else {
        canonical_or_absolute(Path::new("."))
    };

    // Remember the nearest enclosing package directory (if any) so we verify
    // membership in any higher umbrella.
    let mut nearest_pkg_dir: Option<PathBuf> = None;

    let mut cursor = Some(start_dir.as_path());
    while let Some(dir) = cursor {
        let umbrella_file = dir.join("umbrella.fl");
        if is_umbrella_manifest_candidate(&umbrella_file) {
            let umbrella = load_umbrella_from_manifest(&umbrella_file)?;
            if dir == start_dir
                || nearest_pkg_dir
                    .as_ref()
                    .is_none_or(|pkg| umbrella.find_member_by_dir(pkg).is_some())
            {
                return Ok(Some(umbrella));
            }
            return Ok(None);
        }

        let pkg_file = dir.join("package.fl");
        if pkg_file.is_file() {
            let loaded = parse_manifest_file(&pkg_file)?;
            if loaded.umbrella_section().is_some() {
                let umbrella = load_umbrella_from_manifest(&pkg_file)?;
                if dir == start_dir
                    || nearest_pkg_dir
                        .as_ref()
                        .is_none_or(|pkg| umbrella.find_member_by_dir(pkg).is_some())
                {
                    return Ok(Some(umbrella));
                }
                return Ok(None);
            }
            if nearest_pkg_dir.is_none() {
                nearest_pkg_dir = Some(dir.to_path_buf());
            }
        }
        cursor = dir.parent();
    }

    Ok(None)
}

/// Find the nearest `package.fl` or `umbrella.fl` at or above `start_dir`.
pub fn find_nearest_manifest(start_dir: &Path) -> Option<PathBuf> {
    let start = canonical_or_absolute(start_dir);
    let mut cursor = Some(start.as_path());
    while let Some(dir) = cursor {
        let pkg = dir.join("package.fl");
        if pkg.is_file() {
            return Some(pkg);
        }
        let umb = dir.join("umbrella.fl");
        if is_umbrella_manifest_candidate(&umb) {
            return Some(umb);
        }
        cursor = dir.parent();
    }
    None
}

fn expand_member_pattern(
    root_dir: &Path,
    pattern: &str,
    must_exist: bool,
) -> Result<Vec<PathBuf>, String> {
    let cleaned = pattern.trim();
    if cleaned.is_empty() {
        return Ok(Vec::new());
    }
    if cleaned == "." {
        return Ok(vec![root_dir.to_path_buf()]);
    }
    let segments: Vec<&str> = cleaned
        .split('/')
        .filter(|s| !s.is_empty() && *s != ".")
        .collect();
    if segments.is_empty() {
        return Ok(vec![root_dir.to_path_buf()]);
    }

    let mut current = vec![root_dir.to_path_buf()];
    for seg in segments {
        let mut next = Vec::new();
        if seg.contains('*') {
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
                let candidate = dir.join(seg);
                if candidate.is_dir() {
                    next.push(candidate);
                } else if must_exist {
                    return Err(format!(
                        "umbrella member directory '{}' does not exist (from pattern '{pattern}')",
                        candidate.display()
                    ));
                }
            }
        }
        current = next;
    }
    current.sort();
    Ok(current)
}

fn wildcard_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star_p, mut star_t) = (None, 0usize);
    while ti < t.len() {
        if pi < p.len() && p[pi] == t[ti] {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_p = Some(pi);
            star_t = ti;
            pi += 1;
        } else if let Some(sp) = star_p {
            pi = sp + 1;
            star_t += 1;
            ti = star_t;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

// ---------- Dependency Graph Resolution ----------

/// Resolve a `workspace: true` dependency against the enclosing umbrella's shared
/// `dependencies` table, resolving inherited paths relative to the umbrella root.
pub fn resolve_workspace_dep(
    dep: &DependencySpec,
    umbrella: Option<&LoadedUmbrella>,
) -> Result<DependencySpec, String> {
    if !dep.workspace {
        return Ok(dep.clone());
    }
    let Some(umb) = umbrella else {
        return Err(format!(
            "dependency '{}' specifies `workspace: true` but no enclosing umbrella was found",
            dep.alias
        ));
    };
    let lookup = dep.package_name();
    let shared = umb
        .shared_dependencies
        .get(lookup)
        .or_else(|| umb.shared_dependencies.get(&dep.alias))
        .ok_or_else(|| {
            format!(
                "dependency '{}' specifies `workspace: true` but '{}' is not defined in umbrella dependencies ('{}')",
                dep.alias,
                lookup,
                umb.manifest_path.display()
            )
        })?;
    let mut merged = shared.clone();
    merged.alias = dep.alias.clone();
    if dep.package.is_some() {
        merged.package = dep.package.clone();
    }
    if dep.namespace.is_some() {
        merged.namespace = dep.namespace.clone();
    }
    if dep.optional {
        merged.optional = true;
    }
    if let Some(df) = dep.default_features {
        merged.default_features = Some(df);
    }
    for feat in &dep.features {
        if !merged.features.contains(feat) {
            merged.features.push(feat.clone());
        }
    }
    // Resolve inherited `path` relative to the UMBRELLA ROOT directory!
    if let Some(rel) = &shared.path {
        merged.path = Some(if rel.is_absolute() {
            rel.clone()
        } else {
            umb.root_dir.join(rel)
        });
    }
    merged.workspace = false;
    Ok(merged)
}

fn resolve_dependency_dir(
    manifest_dir: &Path,
    dep: &DependencySpec,
    umbrella: Option<&LoadedUmbrella>,
) -> Result<PathBuf, String> {
    if let Some(rel) = &dep.path {
        let candidate = if rel.is_absolute() {
            rel.clone()
        } else {
            manifest_dir.join(rel)
        };
        if candidate.is_dir() {
            return Ok(candidate);
        }
        return Err(format!(
            "cannot locate dependency '{}' directory (checked '{}')",
            dep.alias,
            candidate.display()
        ));
    }

    // No explicit `path`: look up explicitly declared dependency by package name
    // inside the enclosing umbrella first, then sibling directory fallback.
    let target_name = dep.package_name();
    if let Some(umb) = umbrella
        && let Some(member) = umb.find_member(target_name)
    {
        return Ok(member.root_dir.clone());
    }
    if let Some(parent) = manifest_dir.parent() {
        let sibling = parent.join(target_name);
        if sibling.is_dir() {
            return Ok(sibling);
        }
    }
    let fallback = manifest_dir.join("..").join(target_name);
    Err(format!(
        "cannot locate dependency '{}' directory (checked '{}')",
        dep.alias,
        fallback.display()
    ))
}

fn validate_dependency_target(
    requester: &PackageManifest,
    dep: &DependencySpec,
    target: &PackageManifest,
) -> Result<(), String> {
    if let Some(expected_pkg) = &dep.package
        && &target.name != expected_pkg
    {
        return Err(format!(
            "dependency '{}' of package '{}' expected package '{}', but found '{}' at '{}'",
            dep.alias,
            requester.name,
            expected_pkg,
            target.name,
            target.manifest_path.display()
        ));
    }
    if let (Some(req), Some(actual)) = (&dep.version, &target.version)
        && !req.matches(actual)
    {
        return Err(format!(
            "dependency '{}' of package '{}' requires version '{}', but found '{}' version '{}' at '{}'",
            dep.alias,
            requester.name,
            req,
            target.name,
            actual,
            target.manifest_path.display()
        ));
    }
    Ok(())
}

/// Resolve the full dependency graph rooted at a specific `package.fl` manifest.
pub fn resolve_graph_for_manifest(
    manifest_path: &Path,
    opts: &ResolveOptions,
    umbrella: Option<&LoadedUmbrella>,
) -> Result<ResolvedGraph, String> {
    let owned_umbrella;
    let effective_umbrella = match umbrella {
        Some(u) => Some(u),
        None => {
            owned_umbrella = discover_umbrella(manifest_path)?;
            owned_umbrella.as_ref()
        }
    };

    let root_manifest = parse_package_manifest(manifest_path)?;
    resolve_graph_from_parsed(root_manifest, opts, effective_umbrella, true)
}

/// Resolve a package graph for an arbitrary CLI input path (directory, `package.fl`, or `.fl` entry file).
/// Returns `Ok(None)` for bare `.fl` source files that are not a package entry.
pub fn resolve_graph_for_input(
    input: &Path,
    opts: &ResolveOptions,
) -> Result<Option<ResolvedGraph>, String> {
    let input_was_directory = input.is_dir();
    let Some((manifest_path, root_manifest)) = locate_enclosing_package(input)? else {
        return Ok(None);
    };
    let umbrella = discover_umbrella(&manifest_path)?;
    let graph = resolve_graph_from_parsed(
        root_manifest,
        opts,
        umbrella.as_ref(),
        input_was_directory
            || input
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n == "package.fl"),
    )?;
    Ok(Some(graph))
}

fn locate_enclosing_package(input: &Path) -> Result<Option<(PathBuf, PackageManifest)>, String> {
    if input.is_dir() {
        let candidate = input.join("package.fl");
        if candidate.is_file() {
            let parsed = parse_package_manifest(&candidate)?;
            return Ok(Some((candidate, parsed)));
        }
        return Ok(None);
    }

    if input
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name == "package.fl")
        && input.is_file()
    {
        let parsed = parse_package_manifest(input)?;
        return Ok(Some((input.to_path_buf(), parsed)));
    }

    let canonical_input = canonical_or_absolute(input);
    let mut dir = input.parent();
    for _ in 0..3 {
        let Some(current) = dir else {
            break;
        };
        let candidate = current.join("package.fl");
        if candidate.is_file() {
            let parsed = match parse_manifest_file(&candidate)? {
                LoadedManifest::Package(pkg) => pkg,
                LoadedManifest::VirtualUmbrella { .. } => return Ok(None),
            };
            let declared_entry = current.join(&parsed.entry);
            if canonical_or_absolute(&declared_entry) == canonical_input {
                return Ok(Some((candidate, parsed)));
            }
            if let Some(bin) = &parsed.bin
                && canonical_or_absolute(&current.join(bin)) == canonical_input
            {
                return Ok(Some((candidate, parsed)));
            }
            if parsed
                .bins
                .values()
                .chain(parsed.examples.values())
                .any(|p| canonical_or_absolute(&current.join(p)) == canonical_input)
            {
                return Ok(Some((candidate, parsed)));
            }
            return Ok(None);
        }
        dir = current.parent();
    }
    Ok(None)
}

fn resolve_graph_from_parsed(
    root_manifest: PackageManifest,
    opts: &ResolveOptions,
    umbrella: Option<&LoadedUmbrella>,
    input_was_directory: bool,
) -> Result<ResolvedGraph, String> {
    let (primary_entry, target_name) = root_manifest.resolve_target(&opts.target)?;
    let mut packages = Vec::new();
    let mut dependencies = Vec::new();
    let mut nodes: Vec<ResolvedNode> = Vec::new();
    let mut visited: BTreeMap<PathBuf, u32> = BTreeMap::new();
    let mut visiting_stack: Vec<(PathBuf, String)> = Vec::new();
    let mut topo_order: Vec<u32> = Vec::new();

    let manifest_path = root_manifest.manifest_path.clone();
    let primary = register_package_recursive(
        &manifest_path,
        Some(root_manifest),
        Some(primary_entry),
        true,
        opts.include_dev_dependencies,
        umbrella,
        &mut packages,
        &mut dependencies,
        &mut nodes,
        &mut visited,
        &mut visiting_stack,
        &mut topo_order,
    )?;

    Ok(ResolvedGraph {
        packages,
        dependencies,
        primary,
        target_name,
        nodes,
        topo_order,
        input_was_directory,
        umbrella_root: umbrella.map(|u| u.root_dir.clone()),
    })
}

#[allow(clippy::too_many_arguments)]
fn register_package_recursive(
    manifest_path: &Path,
    preparsed: Option<PackageManifest>,
    override_entry: Option<PathBuf>,
    is_primary: bool,
    include_dev_for_primary: bool,
    umbrella: Option<&LoadedUmbrella>,
    packages: &mut Vec<SourcePackage>,
    dependencies: &mut Vec<(u32, String, u32)>,
    nodes: &mut Vec<ResolvedNode>,
    visited: &mut BTreeMap<PathBuf, u32>,
    visiting_stack: &mut Vec<(PathBuf, String)>,
    topo_order: &mut Vec<u32>,
) -> Result<u32, String> {
    let key = canonical_or_absolute(manifest_path);
    if let Some(pos) = visiting_stack.iter().position(|(p, _)| *p == key) {
        let cycle_target = visiting_stack[pos].1.as_str();
        let cycle = visiting_stack[pos..]
            .iter()
            .map(|(_, name)| name.as_str())
            .chain(std::iter::once(cycle_target))
            .collect::<Vec<_>>()
            .join(" -> ");
        return Err(format!("cyclic package dependency detected: {cycle}"));
    }
    if let Some(&existing) = visited.get(&key) {
        return Ok(existing);
    }

    let parsed = match preparsed {
        Some(p) => p,
        None => parse_package_manifest(manifest_path)?,
    };
    let entry_path = match override_entry {
        Some(path) => path,
        None => {
            let path = parsed.entry_path();
            if !path.is_file() {
                return Err(format!(
                    "package '{}' entry '{}' does not exist (from '{}')",
                    parsed.name,
                    path.display(),
                    manifest_path.display()
                ));
            }
            path
        }
    };
    if let Some(rel) = &parsed.bin {
        let bin_path = parsed.root_dir.join(rel);
        if !bin_path.is_file() {
            return Err(format!(
                "package '{}' bin '{}' does not exist (from '{}')",
                parsed.name,
                bin_path.display(),
                manifest_path.display()
            ));
        }
    }
    for (bin_name, rel) in &parsed.bins {
        let bin_path = parsed.root_dir.join(rel);
        if !bin_path.is_file() {
            return Err(format!(
                "package '{}' bin '{}' ('{}') does not exist (from '{}')",
                parsed.name,
                bin_name,
                bin_path.display(),
                manifest_path.display()
            ));
        }
    }

    let res_id = packages.len() as u32;
    let identity = res_id as u64;
    packages.push(SourcePackage {
        resolution_id: res_id,
        identity,
        name: parsed.name.clone(),
        entry: entry_path.clone(),
    });
    nodes.push(ResolvedNode {
        resolution_id: res_id,
        identity,
        manifest: parsed.clone(),
        selected_entry: entry_path,
        outgoing: Vec::new(),
    });
    visited.insert(key.clone(), res_id);
    visiting_stack.push((key.clone(), parsed.name.clone()));

    let mut dep_entries: Vec<(DependencySpec, bool)> = parsed
        .dependencies
        .values()
        .cloned()
        .map(|d| (d, false))
        .collect();
    // `dev_dependencies` apply ONLY to the primary package and NEVER transitively.
    if is_primary && include_dev_for_primary {
        for dev_dep in parsed.dev_dependencies.values() {
            dep_entries.push((dev_dep.clone(), true));
        }
    }

    let mut outgoing = Vec::new();
    for (raw_dep, is_dev) in dep_entries {
        let dep = resolve_workspace_dep(&raw_dep, umbrella)?;
        if dep.is_sysroot_std {
            continue;
        }
        let dep_dir = resolve_dependency_dir(&parsed.root_dir, &dep, umbrella)?;
        let dep_manifest_path = dep_dir.join("package.fl");
        let dep_res_id = if dep_manifest_path.is_file() {
            let dep_manifest = parse_package_manifest(&dep_manifest_path)?;
            validate_dependency_target(&parsed, &dep, &dep_manifest)?;
            register_package_recursive(
                &dep_manifest_path,
                Some(dep_manifest),
                None,
                false,
                false,
                umbrella,
                packages,
                dependencies,
                nodes,
                visited,
                visiting_stack,
                topo_order,
            )?
        } else {
            let fallback_entry = dep_dir.join("src").join("lib.fl");
            if !fallback_entry.is_file() {
                return Err(format!(
                    "dependency '{}' of package '{}' not found at '{}'",
                    dep.alias,
                    parsed.name,
                    dep_dir.display()
                ));
            }
            let dep_key = canonical_or_absolute(&fallback_entry);
            if let Some(&existing) = visited.get(&dep_key) {
                existing
            } else {
                let id = packages.len() as u32;
                let fallback_manifest = PackageManifest {
                    manifest_path: dep_dir.join("package.fl"),
                    root_dir: canonical_or_absolute(&dep_dir),
                    namespace: dep.namespace.clone(),
                    name: dep.package_name().to_owned(),
                    version: None,
                    description: None,
                    license: None,
                    authors: Vec::new(),
                    entry: PathBuf::from("src/lib.fl"),
                    entry_explicit: false,
                    kind: None,
                    bin: None,
                    bins: BTreeMap::new(),
                    examples: BTreeMap::new(),
                    dependencies: BTreeMap::new(),
                    dev_dependencies: BTreeMap::new(),
                    features: BTreeMap::new(),
                    default_features: Vec::new(),
                    implicit_prelude: None,
                    build_mode: None,
                    opt_level: None,
                    umbrella: None,
                };
                packages.push(SourcePackage {
                    resolution_id: id,
                    identity: id as u64,
                    name: dep.package_name().to_owned(),
                    entry: fallback_entry.clone(),
                });
                nodes.push(ResolvedNode {
                    resolution_id: id,
                    identity: id as u64,
                    manifest: fallback_manifest,
                    selected_entry: fallback_entry,
                    outgoing: Vec::new(),
                });
                visited.insert(dep_key, id);
                topo_order.push(id);
                id
            }
        };

        if !dependencies
            .iter()
            .any(|(req, alias, _)| *req == res_id && alias == &dep.alias)
        {
            dependencies.push((res_id, dep.alias.clone(), dep_res_id));
            outgoing.push((dep.alias.clone(), dep_res_id, is_dev));
        }
    }

    nodes[res_id as usize].outgoing = outgoing;
    visiting_stack.pop();
    topo_order.push(res_id);
    Ok(res_id)
}

/// Return the canonical `<pkg_root>/src/bin` directory exclusion when `package_entry`
/// is a package root (`<pkg_root>/src/lib.fl` or `<pkg_root>/src/main.fl`) alongside
/// a `package.fl` manifest, so separate binary targets under `src/bin/` are never
/// conflated with submodules of `src/lib.fl` or `src/main.fl`.
pub fn package_bin_dir_exclusion(package_entry: &Path) -> Option<PathBuf> {
    let fname = package_entry.file_name()?.to_str()?;
    if !matches!(fname, "lib.fl" | "main.fl") {
        return None;
    }
    let src_dir = package_entry.parent()?;
    if src_dir.file_name()?.to_str()? != "src" {
        return None;
    }
    let pkg_root = src_dir.parent()?;
    if !pkg_root.join("package.fl").is_file() {
        return None;
    }
    let bin_dir = src_dir.join("bin");
    if bin_dir.is_dir() {
        fs::canonicalize(bin_dir).ok()
    } else {
        None
    }
}

/// Canonicalize a path when it exists on disk, falling back to a lexical absolute path.
pub fn canonical_or_absolute(path: &Path) -> PathBuf {
    if let Ok(canon) = fs::canonicalize(path) {
        return canon;
    }
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else if let Ok(cwd) = std::env::current_dir() {
        cwd.join(path)
    } else {
        path.to_path_buf()
    };
    normalize_lexical_path(&abs)
}

/// Normalize `.` and `..` path components without requiring filesystem existence.
pub fn normalize_lexical_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push(comp);
                }
            }
            other => out.push(other),
        }
    }
    out
}

/// Compute a portable forward-slash relative path from `base` to `target`.
pub fn relative_posix_path(base: &Path, target: &Path) -> String {
    let base = canonical_or_absolute(base);
    let target = canonical_or_absolute(target);
    let base_parts: Vec<Component<'_>> = base.components().collect();
    let target_parts: Vec<Component<'_>> = target.components().collect();

    let mut common = 0;
    while common < base_parts.len()
        && common < target_parts.len()
        && base_parts[common] == target_parts[common]
    {
        common += 1;
    }

    let mut rel = Vec::new();
    for _ in common..base_parts.len() {
        rel.push("..".to_owned());
    }
    for comp in &target_parts[common..] {
        if let Component::Normal(s) = comp {
            rel.push(s.to_string_lossy().into_owned());
        }
    }
    if rel.is_empty() {
        ".".to_owned()
    } else {
        rel.join("/")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn scratch_dir(label: &str) -> PathBuf {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "luna-pkg-manifest-{label}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn evaluates_rich_flurry_manifest_constants_and_expressions() {
        let dir = scratch_dir("rich-eval");
        fs::create_dir_all(dir.join("src/bin")).unwrap();
        fs::write(dir.join("src/lib.fl"), "pub fn x() -> bool { true }\n").unwrap();
        fs::write(
            dir.join("src/bin/tool.fl"),
            "pub fn main() -> bool { true }\n",
        )
        .unwrap();

        let manifest_path = dir.join("package.fl");
        fs::write(
            &manifest_path,
            r#"
const NS = "org." ++ "example";
const BASE_VER = "1.2.3";
const AUTHORS = ["Alice"] ++ ["Bob"];
const KIND = .lib;
const OPT = 2;
const META = {
    license: "MIT",
    release_mode: .release,
};

pub const PACKAGE = {
    namespace: NS,
    name: "demo_pkg",
    version: BASE_VER,
    description: "Rich " ++ "manifest",
    license: META.license,
    authors: AUTHORS,
    kind: KIND,
    bins: {
        tool: "src/bin/tool.fl",
    },
    examples: {
        hello: "examples/hello.fl",
    },
    features: {
        fast: [],
        all: ["fast"],
    },
    default_features: ["fast"],
    implicit_prelude: false,
    build_mode: META.release_mode,
    opt_level: OPT,
    dependencies: {
        std: {
            namespace: "lang.flurry",
        },
    },
    dev_dependencies: {},
}
"#,
        )
        .unwrap();

        let pkg = parse_package_manifest(&manifest_path).unwrap();
        assert_eq!(pkg.namespace.as_deref(), Some("org.example"));
        assert_eq!(pkg.name, "demo_pkg");
        assert_eq!(pkg.version, Some(Version::new(1, 2, 3)));
        assert_eq!(pkg.description.as_deref(), Some("Rich manifest"));
        assert_eq!(pkg.license.as_deref(), Some("MIT"));
        assert_eq!(pkg.authors, vec!["Alice", "Bob"]);
        assert_eq!(pkg.kind.as_deref(), Some("lib"));
        assert_eq!(pkg.entry, PathBuf::from("src/lib.fl"));
        assert_eq!(
            pkg.bins.get("tool"),
            Some(&PathBuf::from("src/bin/tool.fl"))
        );
        assert_eq!(
            pkg.examples.get("hello"),
            Some(&PathBuf::from("examples/hello.fl"))
        );
        assert_eq!(pkg.default_features, vec!["fast"]);
        assert_eq!(pkg.implicit_prelude, Some(false));
        assert_eq!(pkg.build_mode.as_deref(), Some("release"));
        assert_eq!(pkg.opt_level, Some(2));
        assert!(pkg.dependencies.get("std").unwrap().is_sysroot_std);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn smart_entry_defaults_to_main_when_lib_is_absent() {
        let dir = scratch_dir("smart-entry");
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::write(dir.join("src/main.fl"), "pub fn main() -> bool { true }\n").unwrap();
        let manifest_path = dir.join("package.fl");
        fs::write(
            &manifest_path,
            r#"
pub const PACKAGE = {
    name: "cli_app",
    version: "0.1.0",
    dependencies: {},
}
"#,
        )
        .unwrap();
        let pkg = parse_package_manifest(&manifest_path).unwrap();
        assert_eq!(pkg.entry, PathBuf::from("src/main.fl"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn umbrella_module_does_not_shadow_the_package_manifest() {
        let dir = scratch_dir("umbrella-module");
        let src = dir.join("src");
        fs::create_dir_all(&src).unwrap();
        let pkg = dir.join("package.fl");
        fs::write(&pkg, r#"pub const PACKAGE = { name: "app" }"#).unwrap();
        fs::write(src.join("lib.fl"), "pub use umbrella.value;").unwrap();
        let module = src.join("umbrella.fl");
        fs::write(
            &module,
            "-- pub const UMBRELLA = {}\npub const value = 7u32;",
        )
        .unwrap();
        assert_eq!(
            find_nearest_manifest(&src),
            Some(canonical_or_absolute(&pkg))
        );
        assert!(discover_umbrella(&src).unwrap().is_none());

        // A real declaration remains a boundary even if its value is invalid.
        fs::write(&module, "pub const UMBRELLA = false;").unwrap();
        assert_eq!(
            find_nearest_manifest(&src),
            Some(canonical_or_absolute(&module))
        );
        assert!(discover_umbrella(&src).is_err());
        fs::write(&module, "pub const UMBRELLA = {").unwrap();
        assert!(discover_umbrella(&src).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn umbrella_glob_workspace_deps_semver_cycle_and_topo_order() {
        let dir = scratch_dir("umbrella-full");
        fs::create_dir_all(dir.join("crates/core/src")).unwrap();
        fs::create_dir_all(dir.join("crates/mid/src")).unwrap();
        fs::create_dir_all(dir.join("crates/app/src")).unwrap();
        fs::create_dir_all(dir.join("crates/test_helper/src")).unwrap();
        fs::create_dir_all(dir.join("crates/excluded/src")).unwrap();

        fs::write(
            dir.join("umbrella.fl"),
            r#"
pub const UMBRELLA = {
    name: "demo_ws",
    members: ["crates/*"],
    exclude: ["crates/excluded"],
    dependencies: {
        core: {
            version: "^1.0.0",
            path: "crates/core",
        },
        test_helper: {
            version: "0.1.0",
            path: "crates/test_helper",
        },
    },
}
"#,
        )
        .unwrap();

        fs::write(
            dir.join("crates/core/package.fl"),
            r#"
pub const PACKAGE = {
    name: "core",
    version: "1.2.0",
    dependencies: {},
    dev_dependencies: {
        test_helper: { workspace: true },
    },
}
"#,
        )
        .unwrap();
        fs::write(
            dir.join("crates/core/src/lib.fl"),
            "pub fn c() -> bool { true }\n",
        )
        .unwrap();

        fs::write(
            dir.join("crates/test_helper/package.fl"),
            r#"
pub const PACKAGE = {
    name: "test_helper",
    version: "0.1.0",
    dependencies: {},
}
"#,
        )
        .unwrap();
        fs::write(
            dir.join("crates/test_helper/src/lib.fl"),
            "pub fn h() -> bool { true }\n",
        )
        .unwrap();

        fs::write(
            dir.join("crates/mid/package.fl"),
            r#"
pub const PACKAGE = {
    name: "mid",
    version: "0.1.0",
    dependencies: {
        core: { workspace: true },
    },
}
"#,
        )
        .unwrap();
        fs::write(
            dir.join("crates/mid/src/lib.fl"),
            "pub fn m() -> bool { true }\n",
        )
        .unwrap();

        fs::write(
            dir.join("crates/app/package.fl"),
            r#"
pub const PACKAGE = {
    name: "app",
    version: "0.1.0",
    dependencies: {
        mid: { path: "../mid", version: "^0.1.0" },
    },
}
"#,
        )
        .unwrap();
        fs::write(
            dir.join("crates/app/src/main.fl"),
            "pub fn main() -> bool { true }\n",
        )
        .unwrap();

        fs::write(
            dir.join("crates/excluded/package.fl"),
            r#"
pub const PACKAGE = {
    name: "excluded",
    version: "0.1.0",
    dependencies: {},
}
"#,
        )
        .unwrap();
        fs::write(
            dir.join("crates/excluded/src/lib.fl"),
            "pub fn e() -> bool { true }\n",
        )
        .unwrap();

        let umb = discover_umbrella(&dir.join("crates/app")).unwrap().unwrap();
        assert_eq!(umb.name.as_deref(), Some("demo_ws"));
        let names: Vec<&str> = umb.members.iter().map(|m| m.name.as_str()).collect();
        assert!(!names.contains(&"excluded"));
        assert!(names.contains(&"core"));
        assert!(names.contains(&"mid"));
        assert!(names.contains(&"app"));

        // Topological order: core before mid before app.
        let topo: Vec<&str> = umb
            .topo_sorted_members()
            .unwrap()
            .into_iter()
            .map(|m| m.name.as_str())
            .collect();
        let pos = |n: &str| topo.iter().position(|&x| x == n).unwrap();
        assert!(pos("core") < pos("mid"));
        assert!(pos("mid") < pos("app"));

        // Transitive dev_dependencies of `core` MUST NOT leak into `app`!
        let app_graph = resolve_graph_for_manifest(
            &dir.join("crates/app/package.fl"),
            &ResolveOptions {
                include_dev_dependencies: true,
                target: TargetSelection::Default,
            },
            Some(&umb),
        )
        .unwrap();
        assert!(
            !app_graph.packages.iter().any(|p| p.name == "test_helper"),
            "dev_dependencies of transitive dep `core` must not leak into `app`"
        );

        // Primary `core` with include_dev_dependencies DOES include `test_helper`.
        let core_graph = resolve_graph_for_manifest(
            &dir.join("crates/core/package.fl"),
            &ResolveOptions {
                include_dev_dependencies: true,
                target: TargetSelection::Default,
            },
            Some(&umb),
        )
        .unwrap();
        assert!(core_graph.packages.iter().any(|p| p.name == "test_helper"));

        // SemVer mismatch rejection:
        fs::write(
            dir.join("crates/app/package.fl"),
            r#"
pub const PACKAGE = {
    name: "app",
    version: "0.1.0",
    dependencies: {
        mid: { path: "../mid", version: "^2.0.0" },
    },
}
"#,
        )
        .unwrap();
        let err = resolve_graph_for_manifest(
            &dir.join("crates/app/package.fl"),
            &ResolveOptions::default(),
            Some(&umb),
        )
        .unwrap_err();
        assert!(
            err.contains("^2.0.0") && err.contains("0.1.0"),
            "unexpected semver error: {err}"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn cycle_detection_reports_full_cycle_path() {
        let dir = scratch_dir("cycle");
        for (pkg, dep) in [("a", "b"), ("b", "c"), ("c", "a")] {
            fs::create_dir_all(dir.join(pkg).join("src")).unwrap();
            fs::write(
                dir.join(pkg).join("package.fl"),
                format!(
                    r#"
pub const PACKAGE = {{
    name: "{pkg}",
    version: "0.1.0",
    dependencies: {{
        {dep}: {{ path: "../{dep}" }},
    }},
}}
"#
                ),
            )
            .unwrap();
            fs::write(
                dir.join(pkg).join("src/lib.fl"),
                "pub fn f() -> bool { true }\n",
            )
            .unwrap();
        }
        let err =
            resolve_graph_for_manifest(&dir.join("a/package.fl"), &ResolveOptions::default(), None)
                .unwrap_err();
        assert!(
            err.contains("a -> b -> c -> a"),
            "expected full cycle path in error, got: {err}"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn manifest_object_spread_defaults_and_explicit_duplicates() {
        let dir = scratch_dir("manifest_spread");
        fs::write(dir.join("lib.fl"), "pub const value = 1;\n").unwrap();

        for fields in [r#"...BASE, name: "app""#, r#"name: "app", ...BASE"#] {
            fs::write(
                dir.join("package.fl"),
                format!(
                    "const BASE = {{ name: \"base\", version: \"0.2.0\" }}\npub const PACKAGE = {{ {fields}, entry: \"lib.fl\" }}\n"
                ),
            )
            .unwrap();
            let parsed = parse_package_manifest(&dir.join("package.fl")).unwrap();
            assert_eq!(parsed.name, "app");
            assert_eq!(
                parsed.version.as_ref().map(|v| v.to_string()).as_deref(),
                Some("0.2.0")
            );
        }

        fs::write(
            dir.join("package.fl"),
            "const BASE = { name: \"base\" }\npub const PACKAGE = { name: \"app\", name: \"other\", entry: \"lib.fl\" }\n",
        )
        .unwrap();
        let err = parse_package_manifest(&dir.join("package.fl")).unwrap_err();
        assert!(
            err.contains("duplicate key 'name'"),
            "expected duplicate key error, got: {err}"
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
