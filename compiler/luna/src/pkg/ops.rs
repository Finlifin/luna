//! High-level package management operations (`init`, `new`, `add`, `tree`,
//! `lock`, `metadata`, `run`) and workspace-aware orchestration for `check`,
//! `build`, `test`, `dump`, `interpret`, `comptime`, and `analyze`.

use crate::cli::{Emit, HostOutput, Options};
use crate::fcu_driver::{
    FcuBuildOptions, build_path_fcu, dump_ast_or_hir, fcu_default_lto_mode, fcu_opt_level,
    test_path_fcu_with_timeout,
};
use crate::host::OptimizationLevel;
use crate::pkg::lockfile::{self, LockPolicy, LockSourceKind};
use crate::pkg::manifest::{
    DependencySpec, IMPLICIT_BUILTIN_PACKAGES, LoadedManifest, LoadedUmbrella, PackageManifest,
    ResolveOptions, ResolvedGraph, TargetSelection, canonical_or_absolute, discover_umbrella,
    find_nearest_manifest, inspect_manifest_edit_spans, load_umbrella_from_manifest,
    parse_manifest_file, parse_manifest_str, parse_package_manifest, relative_posix_path,
    resolve_graph_for_input, resolve_graph_for_manifest, resolve_workspace_dep,
};
use crate::pkg::semver::VersionReq;
use crate::pkg::sysroot::{SysrootContext, resolve_sysroot};
use crate::pkg::task_runner::{self, DagExecutionReport, TaskDag, TaskExecutionConfig};
use anar::json::JsonValue;
use flurry_hash::Sha256;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Command as ProcessCommand, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

// ---------- Init / New ----------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InitKind {
    Lib,
    Bin,
    Umbrella,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InitOptions {
    pub dir: PathBuf,
    pub kind: InitKind,
    pub name: Option<String>,
    pub namespace: Option<String>,
    /// `true` for `luna new` (must create a fresh directory), `false` for `luna init`.
    pub create_dir: bool,
}

pub fn init_package(opts: &InitOptions) -> Result<String, String> {
    if opts.create_dir {
        if opts.dir.exists() {
            return Err(format!(
                "destination '{}' already exists; use `luna init` to initialize an existing directory",
                opts.dir.display()
            ));
        }
        fs::create_dir_all(&opts.dir)
            .map_err(|e| format!("cannot create directory '{}': {e}", opts.dir.display()))?;
    } else if !opts.dir.exists() {
        fs::create_dir_all(&opts.dir)
            .map_err(|e| format!("cannot create directory '{}': {e}", opts.dir.display()))?;
    }

    let manifest_path = opts.dir.join("package.fl");
    let umbrella_path = opts.dir.join("umbrella.fl");
    if manifest_path.exists() {
        return Err(format!(
            "cannot initialize: '{}' already exists",
            manifest_path.display()
        ));
    }
    if umbrella_path.exists() {
        return Err(format!(
            "cannot initialize: '{}' already exists",
            umbrella_path.display()
        ));
    }

    let abs_dir = canonical_or_absolute(&opts.dir);
    let raw_name = match &opts.name {
        Some(n) => n.clone(),
        None => abs_dir
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("flurry_pkg")
            .replace('-', "_"),
    };
    let name = validate_package_ident(&raw_name)?;
    let namespace = opts.namespace.clone().unwrap_or_else(|| "local".to_owned());

    match opts.kind {
        InitKind::Lib => {
            let manifest = format!(
                r#"pub const PACKAGE = {{
    namespace: {},
    name: {},
    version: "0.1.0",
    entry: "src/lib.fl",
    description: "",
    dependencies: {{
        std: {{
            namespace: "lang.flurry",
        }},
    }},
    dev_dependencies: {{}},
}}
"#,
                quote_flurry_str(&namespace),
                quote_flurry_str(&name),
            );
            fs::write(&manifest_path, manifest)
                .map_err(|e| format!("cannot write '{}': {e}", manifest_path.display()))?;
            let src_dir = opts.dir.join("src");
            fs::create_dir_all(&src_dir)
                .map_err(|e| format!("cannot create '{}': {e}", src_dir.display()))?;
            let lib_path = src_dir.join("lib.fl");
            if !lib_path.exists() {
                let lib_src = r#"use builtin.u64;

pub pure fn add(a: u64, b: u64) -> u64 {
    a + b
}

test add_works {
    assumes add(2u64, 2u64) == 4u64;
}
"#;
                fs::write(&lib_path, lib_src)
                    .map_err(|e| format!("cannot write '{}': {e}", lib_path.display()))?;
            }
            Ok(format!(
                "Initialized library package '{name}' in {}\n",
                opts.dir.display()
            ))
        }
        InitKind::Bin => {
            let manifest = format!(
                r#"pub const PACKAGE = {{
    namespace: {},
    name: {},
    version: "0.1.0",
    entry: "src/main.fl",
    bin: "src/main.fl",
    description: "",
    dependencies: {{
        std: {{
            namespace: "lang.flurry",
        }},
    }},
    dev_dependencies: {{}},
}}
"#,
                quote_flurry_str(&namespace),
                quote_flurry_str(&name),
            );
            fs::write(&manifest_path, manifest)
                .map_err(|e| format!("cannot write '{}': {e}", manifest_path.display()))?;
            let src_dir = opts.dir.join("src");
            fs::create_dir_all(&src_dir)
                .map_err(|e| format!("cannot create '{}': {e}", src_dir.display()))?;
            let main_path = src_dir.join("main.fl");
            if !main_path.exists() {
                let greeting = format!("Hello from {name}!");
                let main_src = format!(
                    r#"use std.prelude.*;

pub fn main() -> i32 {{
    println({});
    0i32
}}

test main_succeeds {{
    let code = main();
    assumes code == 0i32;
}}
"#,
                    quote_flurry_str(&greeting),
                );
                fs::write(&main_path, main_src)
                    .map_err(|e| format!("cannot write '{}': {e}", main_path.display()))?;
            }
            Ok(format!(
                "Initialized binary package '{name}' in {}\n",
                opts.dir.display()
            ))
        }
        InitKind::Umbrella => {
            let manifest = format!(
                r#"pub const UMBRELLA = {{
    name: {},
    members: [],
    exclude: [],
    dependencies: {{}},
}}
"#,
                quote_flurry_str(&name),
            );
            fs::write(&manifest_path, manifest)
                .map_err(|e| format!("cannot write '{}': {e}", manifest_path.display()))?;
            Ok(format!(
                "Initialized umbrella workspace '{name}' in {}\n",
                opts.dir.display()
            ))
        }
    }
}

fn validate_package_ident(name: &str) -> Result<String, String> {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return Err("package name must not be empty".into());
    };
    if !(first.is_ascii_alphabetic() || first == '_') {
        return Err(format!(
            "invalid package name '{name}': must start with an ASCII letter or '_'"
        ));
    }
    if !chars.all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return Err(format!(
            "invalid package name '{name}': must contain only ASCII letters, digits, or '_'"
        ));
    }
    if IMPLICIT_BUILTIN_PACKAGES.contains(&name) || name == "std" {
        return Err(format!(
            "invalid package name '{name}': reserved built-in package name"
        ));
    }
    Ok(name.to_owned())
}

// ---------- Tree ----------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeOptions {
    pub path: Option<PathBuf>,
    pub workspace: bool,
    pub member: Option<String>,
    pub depth: Option<usize>,
    pub duplicates: bool,
}

pub fn render_tree(opts: &TreeOptions) -> Result<String, String> {
    let anchor = opts.path.clone().unwrap_or_else(|| PathBuf::from("."));
    let selection = select_packages(&anchor, opts.workspace, opts.member.as_deref())?;
    if selection.packages.is_empty() {
        return Ok("(empty workspace)\n".into());
    }

    let mut graphs = Vec::with_capacity(selection.packages.len());
    for pkg in &selection.packages {
        let graph = resolve_graph_for_manifest(
            &pkg.manifest_path,
            &ResolveOptions {
                include_dev_dependencies: true,
                target: TargetSelection::Default,
            },
            selection.umbrella.as_ref(),
        )?;
        graphs.push(graph);
    }

    if opts.duplicates {
        return Ok(render_tree_duplicates(&graphs));
    }

    let mut out = String::new();
    let mut expanded_globally: BTreeSet<PathBuf> = BTreeSet::new();
    for (idx, graph) in graphs.iter().enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        let root_node = graph.primary_node();
        let root_key = canonical_or_absolute(&root_node.manifest.root_dir);
        let repeated = !expanded_globally.insert(root_key);
        out.push_str(&format_tree_node(
            &root_node.manifest,
            None,
            false,
            repeated,
        ));
        out.push('\n');
        if !repeated && opts.depth != Some(0) {
            render_tree_children(
                graph,
                graph.primary,
                "",
                1,
                opts.depth,
                &mut expanded_globally,
                &mut out,
            );
        }
    }
    Ok(out)
}

fn render_tree_children(
    graph: &ResolvedGraph,
    parent_id: u32,
    prefix: &str,
    depth: usize,
    max_depth: Option<usize>,
    expanded: &mut BTreeSet<PathBuf>,
    out: &mut String,
) {
    let Some(parent) = graph.node(parent_id) else {
        return;
    };
    // Collect explicit std plus resolved graph edges deterministically.
    let mut std_entries: Vec<(String, bool)> = Vec::new();
    for dep in parent.manifest.dependencies.values() {
        if dep.is_sysroot_std {
            std_entries.push((dep.alias.clone(), false));
        }
    }
    if parent_id == graph.primary {
        for dep in parent.manifest.dev_dependencies.values() {
            if dep.is_sysroot_std {
                std_entries.push((dep.alias.clone(), true));
            }
        }
    }

    let total = std_entries.len() + parent.outgoing.len();
    let mut rendered = 0usize;

    for (alias, is_dev) in std_entries {
        rendered += 1;
        let is_last = rendered == total;
        let connector = if is_last { "└── " } else { "├── " };
        let dev_tag = if is_dev { " [dev]" } else { "" };
        if alias == "std" {
            out.push_str(&format!("{prefix}{connector}std (sysroot){dev_tag}\n"));
        } else {
            out.push_str(&format!(
                "{prefix}{connector}{alias} -> std (sysroot){dev_tag}\n"
            ));
        }
    }

    for (alias, child_id, is_dev) in &parent.outgoing {
        rendered += 1;
        let is_last = rendered == total;
        let connector = if is_last { "└── " } else { "├── " };
        let Some(child) = graph.node(*child_id) else {
            continue;
        };
        let key = canonical_or_absolute(&child.manifest.root_dir);
        let already_expanded = !expanded.insert(key);
        let alias_opt = if alias != &child.manifest.name {
            Some(alias.as_str())
        } else {
            None
        };
        out.push_str(&format!(
            "{prefix}{connector}{}\n",
            format_tree_node(&child.manifest, alias_opt, *is_dev, already_expanded)
        ));
        if !already_expanded && max_depth.is_none_or(|limit| depth < limit) {
            let child_prefix = if is_last {
                format!("{prefix}    ")
            } else {
                format!("{prefix}│   ")
            };
            render_tree_children(
                graph,
                *child_id,
                &child_prefix,
                depth + 1,
                max_depth,
                expanded,
                out,
            );
        }
    }
}

fn format_tree_node(
    pkg: &PackageManifest,
    alias: Option<&str>,
    is_dev: bool,
    repeated: bool,
) -> String {
    let mut s = String::new();
    if let Some(a) = alias {
        s.push_str(&format!("{a} -> "));
    }
    s.push_str(&format!(
        "{} v{} ({})",
        pkg.name,
        pkg.version_display(),
        pkg.root_dir.display()
    ));
    if is_dev {
        s.push_str(" [dev]");
    }
    if repeated {
        s.push_str(" (*)");
    }
    s
}

fn render_tree_duplicates(graphs: &[ResolvedGraph]) -> String {
    // Track (canonical_dir -> (manifest, set of dependents)) and (name -> set of canonical_dirs).
    let mut by_dir: BTreeMap<PathBuf, (PackageManifest, BTreeSet<String>)> = BTreeMap::new();
    let mut dirs_by_name: BTreeMap<String, BTreeSet<PathBuf>> = BTreeMap::new();

    for graph in graphs {
        for node in &graph.nodes {
            let dir = canonical_or_absolute(&node.manifest.root_dir);
            dirs_by_name
                .entry(node.manifest.name.clone())
                .or_default()
                .insert(dir.clone());
            by_dir
                .entry(dir)
                .or_insert_with(|| (node.manifest.clone(), BTreeSet::new()));
        }
        for node in &graph.nodes {
            let parent_label = format!(
                "{} v{}",
                node.manifest.name,
                node.manifest.version_display()
            );
            for (_, target_id, is_dev) in &node.outgoing {
                if let Some(target) = graph.node(*target_id) {
                    let target_dir = canonical_or_absolute(&target.manifest.root_dir);
                    let label = if *is_dev {
                        format!("{parent_label} [dev]")
                    } else {
                        parent_label.clone()
                    };
                    if let Some((_, parents)) = by_dir.get_mut(&target_dir) {
                        parents.insert(label);
                    }
                }
            }
        }
    }

    let mut out = String::new();
    for (name, dirs) in &dirs_by_name {
        let multi_instance = dirs.len() > 1;
        for dir in dirs {
            let Some((pkg, parents)) = by_dir.get(dir) else {
                continue;
            };
            if multi_instance || parents.len() > 1 {
                if !out.is_empty() {
                    out.push('\n');
                }
                let reason = if multi_instance {
                    "multiple instances"
                } else {
                    "shared dependency"
                };
                out.push_str(&format!(
                    "{name} v{} ({}) ({reason}) (*)\n",
                    pkg.version_display(),
                    pkg.root_dir.display()
                ));
                let parent_list: Vec<&String> = parents.iter().collect();
                for (idx, p) in parent_list.iter().enumerate() {
                    let connector = if idx + 1 == parent_list.len() {
                        "└── "
                    } else {
                        "├── "
                    };
                    out.push_str(&format!("{connector}required by {p}\n"));
                }
            }
        }
    }

    if out.is_empty() {
        "(no duplicate dependencies)\n".into()
    } else {
        out
    }
}

// ---------- Lock ----------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockOptions {
    pub path: Option<PathBuf>,
    pub check: bool,
}

pub fn run_lock(opts: &LockOptions) -> Result<String, String> {
    let target = opts.path.clone().unwrap_or_else(|| PathBuf::from("."));
    if opts.check {
        let (lock_path, count) = lockfile::verify_lockfile(&target)?;
        Ok(format!(
            "Lockfile '{}' is up to date ({count} package{})\n",
            lock_path.display(),
            if count == 1 { "" } else { "s" }
        ))
    } else {
        let (lock_path, lock) = lockfile::generate(&target)?;
        let count = lock.packages.len();
        lock.write(&lock_path)?;
        Ok(format!(
            "Wrote '{}' ({count} package{})\n",
            lock_path.display(),
            if count == 1 { "" } else { "s" }
        ))
    }
}

// ---------- Metadata ----------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MetadataFormat {
    Json,
    Text,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MetadataOptions {
    pub path: Option<PathBuf>,
    pub format: MetadataFormat,
}

pub fn render_metadata(opts: &MetadataOptions) -> Result<String, String> {
    let anchor = opts.path.clone().unwrap_or_else(|| PathBuf::from("."));
    let selection = select_packages(&anchor, true, None)?;

    let (workspace_root, workspace_name, is_umbrella, default_members) =
        if let Some(umb) = &selection.umbrella {
            let defaults: Vec<String> = umb
                .default_member_indices
                .iter()
                .map(|&i| umb.members[i].name.clone())
                .collect();
            (umb.root_dir.clone(), umb.name.clone(), true, defaults)
        } else if let Some(first) = selection.packages.first() {
            (
                first.root_dir.clone(),
                Some(first.name.clone()),
                false,
                Vec::new(),
            )
        } else {
            (canonical_or_absolute(&anchor), None, false, Vec::new())
        };

    let workspace_members: Vec<String> =
        selection.packages.iter().map(|p| p.name.clone()).collect();
    let topo_order = workspace_members.clone();

    // Gather all packages (members + transitive dependencies) deterministically.
    let mut all_pkgs: BTreeMap<PathBuf, PackageManifest> = BTreeMap::new();
    let mut resolved_dep_paths: BTreeMap<(PathBuf, String, bool), PathBuf> = BTreeMap::new();

    for pkg in &selection.packages {
        all_pkgs.insert(canonical_or_absolute(&pkg.root_dir), pkg.clone());
        let graph = resolve_graph_for_manifest(
            &pkg.manifest_path,
            &ResolveOptions {
                include_dev_dependencies: true,
                target: TargetSelection::Default,
            },
            selection.umbrella.as_ref(),
        )?;
        for node in &graph.nodes {
            let dir = canonical_or_absolute(&node.manifest.root_dir);
            all_pkgs
                .entry(dir.clone())
                .or_insert_with(|| node.manifest.clone());
            for (alias, target_id, is_dev) in &node.outgoing {
                if let Some(target) = graph.node(*target_id) {
                    resolved_dep_paths.insert(
                        (dir.clone(), alias.clone(), *is_dev),
                        canonical_or_absolute(&target.manifest.root_dir),
                    );
                }
            }
        }
    }

    let mut packages: Vec<PackageManifest> = all_pkgs.into_values().collect();
    packages.sort_by(|a, b| {
        a.name
            .cmp(&b.name)
            .then_with(|| a.root_dir.cmp(&b.root_dir))
    });

    match opts.format {
        MetadataFormat::Text => Ok(render_metadata_text(
            &workspace_root,
            workspace_name.as_deref(),
            is_umbrella,
            &workspace_members,
            &packages,
        )),
        MetadataFormat::Json => Ok(render_metadata_json(
            &workspace_root,
            workspace_name.as_deref(),
            is_umbrella,
            &workspace_members,
            &default_members,
            &topo_order,
            &packages,
            &resolved_dep_paths,
            selection.umbrella.as_ref(),
        )),
    }
}

fn render_metadata_text(
    workspace_root: &Path,
    workspace_name: Option<&str>,
    is_umbrella: bool,
    workspace_members: &[String],
    packages: &[PackageManifest],
) -> String {
    let mut out = String::new();
    out.push_str(&format!("workspace_root: {}\n", workspace_root.display()));
    if let Some(name) = workspace_name {
        out.push_str(&format!("workspace_name: {name}\n"));
    }
    out.push_str(&format!("is_umbrella: {is_umbrella}\n"));
    out.push_str(&format!(
        "workspace_members: [{}]\n",
        workspace_members.join(", ")
    ));
    for pkg in packages {
        out.push_str(&format!(
            "\npackage {} v{}\n",
            pkg.name,
            pkg.version_display()
        ));
        if let Some(ns) = &pkg.namespace {
            out.push_str(&format!("  namespace: {ns}\n"));
        }
        out.push_str(&format!("  manifest: {}\n", pkg.manifest_path.display()));
        out.push_str(&format!("  entry: {}\n", pkg.entry.display()));
        if !pkg.dependencies.is_empty() {
            let names: Vec<&str> = pkg.dependencies.keys().map(String::as_str).collect();
            out.push_str(&format!("  dependencies: {}\n", names.join(", ")));
        }
        if !pkg.dev_dependencies.is_empty() {
            let names: Vec<&str> = pkg.dev_dependencies.keys().map(String::as_str).collect();
            out.push_str(&format!("  dev_dependencies: {}\n", names.join(", ")));
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn render_metadata_json(
    workspace_root: &Path,
    workspace_name: Option<&str>,
    is_umbrella: bool,
    workspace_members: &[String],
    default_members: &[String],
    topo_order: &[String],
    packages: &[PackageManifest],
    resolved_dep_paths: &BTreeMap<(PathBuf, String, bool), PathBuf>,
    umbrella: Option<&LoadedUmbrella>,
) -> String {
    let mut out = String::new();
    out.push_str("{\n");
    out.push_str("  \"format_version\": 1,\n");
    out.push_str(&format!(
        "  \"workspace_root\": {},\n",
        json_str(&workspace_root.display().to_string())
    ));
    out.push_str(&format!(
        "  \"workspace_name\": {},\n",
        json_opt_str(workspace_name)
    ));
    out.push_str(&format!("  \"is_umbrella\": {is_umbrella},\n"));
    out.push_str(&format!(
        "  \"workspace_members\": {},\n",
        json_str_array(workspace_members)
    ));
    out.push_str(&format!(
        "  \"default_members\": {},\n",
        json_str_array(default_members)
    ));
    out.push_str(&format!(
        "  \"topo_order\": {},\n",
        json_str_array(topo_order)
    ));
    out.push_str("  \"packages\": [");
    if !packages.is_empty() {
        out.push('\n');
    }
    for (idx, pkg) in packages.iter().enumerate() {
        let pkg_dir = canonical_or_absolute(&pkg.root_dir);
        out.push_str("    {\n");
        out.push_str(&format!("      \"name\": {},\n", json_str(&pkg.name)));
        out.push_str(&format!(
            "      \"namespace\": {},\n",
            json_opt_str(pkg.namespace.as_deref())
        ));
        out.push_str(&format!(
            "      \"version\": {},\n",
            json_str(&pkg.version_display())
        ));
        out.push_str(&format!(
            "      \"description\": {},\n",
            json_opt_str(pkg.description.as_deref())
        ));
        out.push_str(&format!(
            "      \"license\": {},\n",
            json_opt_str(pkg.license.as_deref())
        ));
        out.push_str(&format!(
            "      \"authors\": {},\n",
            json_str_array(&pkg.authors)
        ));
        out.push_str(&format!(
            "      \"manifest_path\": {},\n",
            json_str(&pkg.manifest_path.display().to_string())
        ));
        out.push_str(&format!(
            "      \"root_dir\": {},\n",
            json_str(&pkg.root_dir.display().to_string())
        ));
        out.push_str(&format!(
            "      \"entry\": {},\n",
            json_str(&pkg.entry.display().to_string())
        ));
        out.push_str(&format!(
            "      \"bin\": {},\n",
            json_opt_str(pkg.bin.as_ref().map(|p| p.to_str().unwrap_or("")))
        ));
        out.push_str(&format!("      \"bins\": {},\n", json_path_map(&pkg.bins)));
        out.push_str(&format!(
            "      \"examples\": {},\n",
            json_path_map(&pkg.examples)
        ));
        out.push_str(&format!(
            "      \"implicit_prelude\": {},\n",
            match pkg.implicit_prelude {
                Some(b) => b.to_string(),
                None => "null".to_owned(),
            }
        ));
        out.push_str(&format!(
            "      \"build_mode\": {},\n",
            json_opt_str(pkg.build_mode.as_deref())
        ));
        out.push_str(&format!(
            "      \"opt_level\": {},\n",
            match pkg.opt_level {
                Some(n) => n.to_string(),
                None => "null".to_owned(),
            }
        ));
        out.push_str(&format!(
            "      \"default_features\": {},\n",
            json_str_array(&pkg.default_features)
        ));
        out.push_str("      \"dependencies\": ");
        write_json_deps(
            &mut out,
            &pkg_dir,
            &pkg.dependencies,
            false,
            resolved_dep_paths,
            umbrella,
        );
        out.push_str(",\n");
        out.push_str("      \"dev_dependencies\": ");
        write_json_deps(
            &mut out,
            &pkg_dir,
            &pkg.dev_dependencies,
            true,
            resolved_dep_paths,
            umbrella,
        );
        out.push('\n');
        out.push_str("    }");
        if idx + 1 < packages.len() {
            out.push(',');
        }
        out.push('\n');
    }
    out.push_str("  ]\n");
    out.push_str("}\n");
    out
}

fn write_json_deps(
    out: &mut String,
    pkg_dir: &Path,
    deps: &BTreeMap<String, crate::pkg::manifest::DependencySpec>,
    is_dev: bool,
    resolved_dep_paths: &BTreeMap<(PathBuf, String, bool), PathBuf>,
    umbrella: Option<&LoadedUmbrella>,
) {
    if deps.is_empty() {
        out.push_str("[]");
        return;
    }
    out.push_str("[\n");
    let count = deps.len();
    for (idx, dep) in deps.values().enumerate() {
        let effective = resolve_workspace_dep(dep, umbrella).unwrap_or_else(|_| dep.clone());
        let resolved = resolved_dep_paths
            .get(&(pkg_dir.to_path_buf(), dep.alias.clone(), is_dev))
            .map(|p| p.display().to_string());
        out.push_str("        {\n");
        out.push_str(&format!("          \"alias\": {},\n", json_str(&dep.alias)));
        out.push_str(&format!(
            "          \"package\": {},\n",
            json_str(effective.package_name())
        ));
        out.push_str(&format!(
            "          \"namespace\": {},\n",
            json_opt_str(effective.namespace.as_deref())
        ));
        out.push_str(&format!(
            "          \"version_req\": {},\n",
            json_opt_str(effective.version_raw.as_deref())
        ));
        out.push_str(&format!(
            "          \"path\": {},\n",
            json_opt_str(dep.path.as_ref().map(|p| p.to_str().unwrap_or("")))
        ));
        out.push_str(&format!(
            "          \"resolved_path\": {},\n",
            json_opt_str(resolved.as_deref())
        ));
        out.push_str(&format!("          \"workspace\": {},\n", dep.workspace));
        out.push_str(&format!("          \"optional\": {},\n", dep.optional));
        out.push_str(&format!(
            "          \"features\": {}\n",
            json_str_array(&effective.features)
        ));
        out.push_str("        }");
        if idx + 1 < count {
            out.push(',');
        }
        out.push('\n');
    }
    out.push_str("      ]");
}

fn json_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn json_opt_str(s: Option<&str>) -> String {
    match s {
        Some(v) => json_str(v),
        None => "null".to_owned(),
    }
}

fn json_str_array(items: &[String]) -> String {
    let inner = items
        .iter()
        .map(|s| json_str(s))
        .collect::<Vec<_>>()
        .join(", ");
    format!("[{inner}]")
}

fn json_path_map(map: &BTreeMap<String, PathBuf>) -> String {
    if map.is_empty() {
        return "{}".to_owned();
    }
    let inner = map
        .iter()
        .map(|(k, v)| format!("{}: {}", json_str(k), json_str(&v.display().to_string())))
        .collect::<Vec<_>>()
        .join(", ");
    format!("{{ {inner} }}")
}

// ---------- Add ----------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddOptions {
    pub spec: String,
    pub alias: Option<String>,
    pub dev: bool,
    pub manifest_path: Option<PathBuf>,
    pub version: Option<String>,
}

pub fn add_dependency(opts: &AddOptions) -> Result<String, String> {
    let manifest_path = match &opts.manifest_path {
        Some(p) if p.is_dir() => p.join("package.fl"),
        Some(p) => p.clone(),
        None => {
            let cwd = std::env::current_dir()
                .map_err(|e| format!("cannot determine current directory: {e}"))?;
            find_nearest_manifest(&cwd).ok_or_else(|| {
                "no package.fl found in current directory or ancestors (specify --manifest-path)"
                    .to_owned()
            })?
        }
    };
    let manifest_abs = canonical_or_absolute(&manifest_path);
    let target_pkg = parse_package_manifest(&manifest_abs)?;
    let umbrella = discover_umbrella(&manifest_abs)?;

    if IMPLICIT_BUILTIN_PACKAGES.contains(&opts.spec.as_str()) {
        return Err(format!(
            "cannot add implicit built-in package '{}' as a dependency (only `std` is declared explicitly)",
            opts.spec
        ));
    }

    if let Some(ver_req) = &opts.version {
        VersionReq::parse(ver_req)
            .map_err(|e| format!("invalid --version requirement '{ver_req}': {e}"))?;
    }

    let (alias, dep_block, dep_manifest_opt) = if opts.spec == "std" && !Path::new("std").is_dir() {
        let alias = opts.alias.clone().unwrap_or_else(|| "std".to_owned());
        validate_dep_alias(&alias)?;
        let mut fields = vec![format!("namespace: {}", quote_flurry_str("lang.flurry"))];
        if alias != "std" {
            fields.insert(0, format!("package: {}", quote_flurry_str("std")));
        }
        (alias, fields, None)
    } else {
        let dep_pkg = resolve_add_target(&opts.spec, &target_pkg.root_dir, umbrella.as_ref())?;
        let dep_canon = canonical_or_absolute(&dep_pkg.root_dir);
        let self_canon = canonical_or_absolute(&target_pkg.root_dir);
        if dep_canon == self_canon {
            return Err(format!(
                "cannot add package '{}' as a dependency of itself",
                target_pkg.name
            ));
        }

        // Reject cycles BEFORE writing!
        let dep_graph = resolve_graph_for_manifest(
            &dep_pkg.manifest_path,
            &ResolveOptions::default(),
            umbrella.as_ref(),
        )?;
        if dep_graph
            .nodes
            .iter()
            .any(|n| canonical_or_absolute(&n.manifest.root_dir) == self_canon)
        {
            return Err(format!(
                "adding '{}' to '{}' would introduce a cyclic dependency ({} -> {} -> ... -> {})",
                dep_pkg.name, target_pkg.name, target_pkg.name, dep_pkg.name, target_pkg.name
            ));
        }

        let alias = opts.alias.clone().unwrap_or_else(|| dep_pkg.name.clone());
        validate_dep_alias(&alias)?;

        let rel_path = relative_posix_path(&target_pkg.root_dir, &dep_pkg.root_dir);
        let version_str = match &opts.version {
            Some(v) => {
                if let Some(actual) = &dep_pkg.version {
                    let req = VersionReq::parse(v)?;
                    if !req.matches(actual) {
                        return Err(format!(
                            "version requirement '{v}' does not match target package '{}' version '{actual}'",
                            dep_pkg.name
                        ));
                    }
                }
                Some(v.clone())
            }
            None => dep_pkg.version.as_ref().map(ToString::to_string),
        };

        let mut fields = Vec::new();
        if let Some(ns) = &dep_pkg.namespace {
            fields.push(format!("namespace: {}", quote_flurry_str(ns)));
        }
        if alias != dep_pkg.name {
            fields.push(format!("package: {}", quote_flurry_str(&dep_pkg.name)));
        }
        if let Some(v) = version_str {
            fields.push(format!("version: {}", quote_flurry_str(&v)));
        }
        fields.push(format!("path: {}", quote_flurry_str(&rel_path)));
        (alias, fields, Some(dep_pkg))
    };

    let section_name = if opts.dev {
        "dev_dependencies"
    } else {
        "dependencies"
    };
    let existing = if opts.dev {
        &target_pkg.dev_dependencies
    } else {
        &target_pkg.dependencies
    };
    if existing.contains_key(&alias) {
        return Err(format!(
            "dependency '{alias}' already exists in `{section_name}` of '{}'",
            manifest_abs.display()
        ));
    }

    let original_text = fs::read_to_string(&manifest_abs)
        .map_err(|e| format!("cannot read '{}': {e}", manifest_abs.display()))?;
    let spans = inspect_manifest_edit_spans(&manifest_abs, &original_text)?;

    let section_span = if opts.dev {
        spans.dev_dependencies_object
    } else {
        spans.dependencies_object
    };

    let updated_text = splice_dependency_entry(
        &original_text,
        spans.package_object_open,
        spans.package_object_close,
        section_span,
        section_name,
        &alias,
        &dep_block,
    )?;

    // Re-validate the modified manifest before touching disk.
    let reparsed = parse_manifest_str(&manifest_abs, &updated_text)
        .map_err(|e| format!("internal validation failed after editing manifest: {e}"))?;
    let LoadedManifest::Package(reparsed_pkg) = reparsed else {
        return Err("edited manifest is no longer a valid PACKAGE".into());
    };
    let target_map = if opts.dev {
        &reparsed_pkg.dev_dependencies
    } else {
        &reparsed_pkg.dependencies
    };
    if !target_map.contains_key(&alias) {
        return Err(format!(
            "internal validation failed: '{alias}' missing after edit"
        ));
    }

    fs::write(&manifest_abs, &updated_text).map_err(|e| {
        format!(
            "cannot write updated manifest '{}': {e}",
            manifest_abs.display()
        )
    })?;

    // Final end-to-end graph check on disk.
    resolve_graph_for_manifest(
        &manifest_abs,
        &ResolveOptions {
            include_dev_dependencies: opts.dev,
            target: TargetSelection::Default,
        },
        umbrella.as_ref(),
    )
    .map_err(|e| {
        let _ = fs::write(&manifest_abs, &original_text);
        format!("reverted manifest edit after dependency validation failure: {e}")
    })?;

    let detail = match dep_manifest_opt {
        Some(dep) => format!("{} v{}", dep.name, dep.version_display()),
        None => "std (sysroot)".to_owned(),
    };
    Ok(format!(
        "Added {} '{alias}' ({detail}) to {}\n",
        if opts.dev {
            "dev-dependency"
        } else {
            "dependency"
        },
        manifest_abs.display()
    ))
}

fn validate_dep_alias(alias: &str) -> Result<(), String> {
    if alias.is_empty() {
        return Err("dependency alias must not be empty".into());
    }
    if IMPLICIT_BUILTIN_PACKAGES.contains(&alias) {
        return Err(format!(
            "cannot use implicit built-in package name '{alias}' as a dependency alias"
        ));
    }
    let mut chars = alias.chars();
    let Some(first) = chars.next() else {
        return Err("dependency alias must not be empty".into());
    };
    if !(first.is_ascii_alphabetic() || first == '_')
        || !chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
    {
        return Err(format!(
            "invalid dependency alias '{alias}': must be a valid Flurry identifier"
        ));
    }
    Ok(())
}

fn resolve_add_target(
    spec: &str,
    target_root: &Path,
    umbrella: Option<&LoadedUmbrella>,
) -> Result<PackageManifest, String> {
    let as_path = Path::new(spec);
    let candidates = [as_path.to_path_buf(), target_root.join(as_path)];
    for candidate in &candidates {
        if candidate.is_file()
            && candidate
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n == "package.fl")
        {
            return parse_package_manifest(candidate);
        }
        if candidate.is_dir() {
            let pkg_fl = candidate.join("package.fl");
            if pkg_fl.is_file() {
                return parse_package_manifest(&pkg_fl);
            }
        }
    }
    if let Some(umb) = umbrella
        && let Some(member) = umb.find_member(spec)
    {
        return Ok(member.clone());
    }
    Err(format!(
        "cannot locate dependency '{spec}' as a package directory, package.fl path, or umbrella member"
    ))
}

fn splice_dependency_entry(
    text: &str,
    pkg_open: usize,
    pkg_close: usize,
    section_span: Option<(usize, usize)>,
    section_name: &str,
    alias: &str,
    fields: &[String],
) -> Result<String, String> {
    if let Some((sec_lo, sec_hi)) = section_span {
        let close_brace = find_closing_brace(text, sec_lo, sec_hi)
            .ok_or_else(|| format!("cannot locate closing '}}' of `{section_name}`"))?;
        let inner = &text[sec_lo + 1..close_brace];
        let is_empty = inner.trim().is_empty();
        let entry_formatted = format_dep_entry(alias, fields, "        ");
        let mut out = String::with_capacity(text.len() + entry_formatted.len() + 32);
        if is_empty {
            out.push_str(&text[..sec_lo + 1]);
            out.push('\n');
            out.push_str(&entry_formatted);
            out.push_str("    ");
            out.push_str(&text[close_brace..]);
        } else {
            let before = &text[..close_brace];
            let trimmed_end = before.trim_end();
            let needs_comma = !trimmed_end.ends_with(',') && !trimmed_end.ends_with('{');
            out.push_str(trimmed_end);
            if needs_comma {
                out.push(',');
            }
            out.push('\n');
            out.push_str(&entry_formatted);
            out.push_str("    ");
            out.push_str(&text[close_brace..]);
        }
        return Ok(out);
    }

    // Section does not exist yet: insert `<section_name>: { ... },` before closing `}` of `PACKAGE`.
    let close_brace = find_closing_brace(text, pkg_open, pkg_close)
        .ok_or("cannot locate closing '}' of `PACKAGE` object")?;
    let before = &text[..close_brace];
    let trimmed_end = before.trim_end();
    let needs_comma = !trimmed_end.ends_with(',') && !trimmed_end.ends_with('{');
    let entry_formatted = format_dep_entry(alias, fields, "        ");

    let mut out = String::with_capacity(text.len() + entry_formatted.len() + 64);
    out.push_str(trimmed_end);
    if needs_comma {
        out.push(',');
    }
    out.push('\n');
    out.push_str(&format!("    {section_name}: {{\n"));
    out.push_str(&entry_formatted);
    out.push_str("    },\n");
    out.push_str(&text[close_brace..]);
    Ok(out)
}

fn find_closing_brace(text: &str, lo: usize, hi: usize) -> Option<usize> {
    let slice = text.get(lo..hi)?;
    let rel = slice.rfind('}')?;
    Some(lo + rel)
}

fn format_dep_entry(alias: &str, fields: &[String], indent: &str) -> String {
    let mut s = String::new();
    s.push_str(&format!("{indent}{alias}: {{\n"));
    for field in fields {
        s.push_str(&format!("{indent}    {field},\n"));
    }
    s.push_str(&format!("{indent}}},\n"));
    s
}

// ---------- Workspace / Package Execution ----------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkspaceAction {
    Check,
    Build {
        output_kind: HostOutput,
        host_fma: Option<String>,
        host_sqrt: Option<String>,
        host_copysign: Option<String>,
        host_intrinsics: Vec<(String, String)>,
        discard: bool,
        entry: String,
        explicit_entry: bool,
        fuel: u64,
        inline: bool,
        optimization: Option<OptimizationLevel>,
        protocols: Option<(String, String)>,
    },
    DumpHost {
        assembly: bool,
        host_fma: Option<String>,
        host_sqrt: Option<String>,
        host_copysign: Option<String>,
        host_intrinsics: Vec<(String, String)>,
        discard: bool,
        entry: String,
        fuel: u64,
        inline: bool,
        optimization: Option<OptimizationLevel>,
        protocols: Option<(String, String)>,
    },
    DumpIr,
    Instantiate {
        entry: String,
        fuel: u64,
    },
    Test {
        host_fma: Option<String>,
        host_sqrt: Option<String>,
        host_copysign: Option<String>,
        host_intrinsics: Vec<(String, String)>,
        timeout: std::time::Duration,
        optimization: Option<OptimizationLevel>,
        native: bool,
        list_only: bool,
        filter: Option<String>,
        fuel: u64,
        inline: bool,
        protocols: Option<(String, String)>,
    },
    Invoke {
        definition_fuel: usize,
        protocols: Option<(String, String)>,
        entry: String,
        fuel: u64,
    },
    Interpret {
        entry: String,
        fuel: u64,
        inline: bool,
        protocols: Option<(String, String)>,
    },
    AnalyzeTextRegions {
        entry: String,
        fuel: u64,
        inline: bool,
    },
    AnalyzeResources {
        entry: String,
        fuel: u64,
        copy: String,
        drop: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceRequest {
    pub path: Option<PathBuf>,
    pub workspace: bool,
    pub member: Option<String>,
    pub locked: bool,
    pub release: bool,
    pub no_sysroot: bool,
    pub target: TargetSelection,
    pub options: Options,
    pub action: WorkspaceAction,
    pub explicit_build_mode: bool,
    pub explicit_opt_level: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunRequest {
    pub path: Option<PathBuf>,
    pub member: Option<String>,
    pub locked: bool,
    pub release: bool,
    pub no_sysroot: bool,
    pub target: TargetSelection,
    pub entry: String,
    pub explicit_entry: bool,
    pub options: Options,
    pub host_fma: Option<String>,
    pub host_sqrt: Option<String>,
    pub host_copysign: Option<String>,
    pub host_intrinsics: Vec<(String, String)>,
    pub discard: bool,
    pub fuel: u64,
    pub inline: bool,
    pub optimization: Option<OptimizationLevel>,
    pub protocols: Option<(String, String)>,
    pub explicit_build_mode: bool,
    pub explicit_opt_level: bool,
    pub program_args: Vec<OsString>,
}

struct SelectedPackages {
    packages: Vec<PackageManifest>,
    umbrella: Option<LoadedUmbrella>,
    is_workspace_batch: bool,
}

fn select_packages(
    anchor: &Path,
    workspace: bool,
    member_name: Option<&str>,
) -> Result<SelectedPackages, String> {
    if workspace && member_name.is_some() {
        return Err("--workspace cannot be combined with -p / --member".into());
    }

    let manifest_path = if anchor.is_dir() {
        if anchor.join("umbrella.fl").is_file() {
            anchor.join("umbrella.fl")
        } else if anchor.join("package.fl").is_file() {
            anchor.join("package.fl")
        } else {
            find_nearest_manifest(anchor).ok_or_else(|| {
                format!(
                    "no package.fl or umbrella.fl found in '{}' or its ancestors",
                    anchor.display()
                )
            })?
        }
    } else if anchor.is_file() {
        let fname = anchor.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if fname == "package.fl" || fname == "umbrella.fl" {
            anchor.to_path_buf()
        } else {
            let parent = anchor
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or_else(|| Path::new("."));
            find_nearest_manifest(parent).ok_or_else(|| {
                format!(
                    "no package.fl or umbrella.fl found for '{}'",
                    anchor.display()
                )
            })?
        }
    } else {
        return Err(format!("path '{}' does not exist", anchor.display()));
    };

    let loaded = parse_manifest_file(&manifest_path)?;
    let umbrella = match &loaded {
        LoadedManifest::VirtualUmbrella { manifest_path, .. } => {
            Some(load_umbrella_from_manifest(manifest_path)?)
        }
        LoadedManifest::Package(pkg) if pkg.umbrella.is_some() => {
            Some(load_umbrella_from_manifest(&pkg.manifest_path)?)
        }
        LoadedManifest::Package(pkg) => discover_umbrella(&pkg.manifest_path)?,
    };

    if let Some(target_member) = member_name {
        if let Some(umb) = &umbrella {
            if let Some(found) = umb.find_member(target_member) {
                return Ok(SelectedPackages {
                    packages: vec![found.clone()],
                    umbrella,
                    is_workspace_batch: false,
                });
            }
            let available: Vec<&str> = umb.members.iter().map(|m| m.name.as_str()).collect();
            return Err(format!(
                "workspace member '{target_member}' not found (available: {})",
                available.join(", ")
            ));
        }
        if let LoadedManifest::Package(pkg) = loaded {
            if pkg.name == target_member {
                return Ok(SelectedPackages {
                    packages: vec![pkg],
                    umbrella: None,
                    is_workspace_batch: false,
                });
            }
            return Err(format!(
                "package '{target_member}' not found (current package is '{}')",
                pkg.name
            ));
        }
    }

    if workspace {
        if let Some(umb) = umbrella {
            let sorted: Vec<PackageManifest> =
                umb.topo_sorted_members()?.into_iter().cloned().collect();
            return Ok(SelectedPackages {
                packages: sorted,
                umbrella: Some(umb),
                is_workspace_batch: true,
            });
        }
        if let LoadedManifest::Package(pkg) = loaded {
            return Ok(SelectedPackages {
                packages: vec![pkg],
                umbrella: None,
                is_workspace_batch: true,
            });
        }
    }

    match loaded {
        LoadedManifest::Package(pkg) => {
            // If invoked directly on a root package that is also an umbrella with
            // explicit `default_members`, honor `default_members`; otherwise operate on the root package.
            if let Some(umb) = &umbrella
                && canonical_or_absolute(&umb.root_dir) == canonical_or_absolute(&pkg.root_dir)
                && !umb.default_member_indices.is_empty()
            {
                let sorted_indices = umb.topo_sorted_member_indices()?;
                let selected: Vec<PackageManifest> = sorted_indices
                    .into_iter()
                    .filter(|idx| umb.default_member_indices.contains(idx))
                    .map(|idx| umb.members[idx].clone())
                    .collect();
                let batch = selected.len() > 1;
                return Ok(SelectedPackages {
                    packages: selected,
                    umbrella,
                    is_workspace_batch: batch,
                });
            }
            Ok(SelectedPackages {
                packages: vec![pkg],
                umbrella,
                is_workspace_batch: false,
            })
        }
        LoadedManifest::VirtualUmbrella { .. } => {
            let umb = umbrella.ok_or_else(|| {
                "internal error: virtual umbrella manifest not loaded".to_string()
            })?;
            let sorted_indices = umb.topo_sorted_member_indices()?;
            let selected: Vec<PackageManifest> = if umb.default_member_indices.is_empty() {
                sorted_indices
                    .into_iter()
                    .map(|idx| umb.members[idx].clone())
                    .collect()
            } else {
                sorted_indices
                    .into_iter()
                    .filter(|idx| umb.default_member_indices.contains(idx))
                    .map(|idx| umb.members[idx].clone())
                    .collect()
            };
            Ok(SelectedPackages {
                packages: selected,
                umbrella: Some(umb),
                is_workspace_batch: true,
            })
        }
    }
}

impl WorkspaceRequest {
    pub fn execute(&self) -> Result<(), String> {
        let anchor = self.path.clone().unwrap_or_else(|| PathBuf::from("."));
        if self.locked {
            lockfile::verify_lockfile_any(&anchor)?;
        }

        let selection = select_packages(&anchor, self.workspace, self.member.as_deref())?;
        if selection.packages.is_empty() {
            return Err("workspace has no member packages to process".into());
        }
        if selection.packages.len() > 1 && self.options.output.is_some() {
            return Err(
                "--output cannot be used when operating on multiple workspace packages".into(),
            );
        }

        if let WorkspaceAction::Test { .. } = &self.action
            && selection.is_workspace_batch
        {
            return self.execute_workspace_tests(&selection);
        }

        let mut failures: Vec<(String, String)> = Vec::new();

        for pkg in &selection.packages {
            let res = self.execute_single_package(
                pkg,
                selection.umbrella.as_ref(),
                selection.is_workspace_batch,
            );
            match res {
                Ok(()) => {
                    if selection.is_workspace_batch && matches!(self.action, WorkspaceAction::Check)
                    {
                        let _ = writeln!(
                            io::stdout().lock(),
                            "Checked {} v{} ... ok",
                            pkg.name,
                            pkg.version_display()
                        );
                    }
                }
                Err(err) => {
                    if selection.is_workspace_batch {
                        let _ = writeln!(
                            io::stderr().lock(),
                            "Failed {} v{}: {err}",
                            pkg.name,
                            pkg.version_display()
                        );
                        failures.push((pkg.name.clone(), err));
                    } else {
                        return Err(err);
                    }
                }
            }
        }

        if !failures.is_empty() {
            let names = failures
                .iter()
                .map(|(n, _)| n.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            return Err(format!(
                "{} workspace package{} failed: {names}",
                failures.len(),
                if failures.len() == 1 { "" } else { "s" }
            ));
        }
        Ok(())
    }

    fn execute_workspace_tests(&self, selection: &SelectedPackages) -> Result<(), String> {
        use crate::agent::format::OutputFormat;
        use crate::agent::test_render::{
            render_test_report, render_workspace_package_error_line, render_workspace_package_line,
            render_workspace_summary, test_report_to_json, workspace_summary_to_json,
        };

        let started = std::time::Instant::now();
        let opts = &self.options.output_options;
        let use_ansi = opts.use_ansi_stdout();
        let mut total_pkgs = 0usize;
        let mut passed_pkgs = 0usize;
        let mut total_tests = 0usize;
        let mut total_failures = 0usize;
        let mut total_filtered = 0usize;
        let mut failed_packages: Vec<String> = Vec::new();
        let mut package_jsons: Vec<anar::json::JsonValue> = Vec::new();

        let (list_only, filter) = match &self.action {
            WorkspaceAction::Test {
                list_only, filter, ..
            } => (*list_only, filter.clone()),
            _ => (false, None),
        };

        for pkg in &selection.packages {
            total_pkgs += 1;
            match self.run_fcu_tests_for_pkg(
                pkg,
                selection.umbrella.as_ref(),
                TargetSelection::Default,
                list_only,
                filter.clone(),
            ) {
                Ok(report) => {
                    let count = report.total_tests;
                    let fails = report.failed_tests;
                    let filtered = report.filtered_out;
                    total_tests += count;
                    total_failures += fails;
                    total_filtered += filtered;
                    if fails == 0 {
                        passed_pkgs += 1;
                    } else {
                        failed_packages.push(pkg.name.clone());
                    }
                    match opts.format {
                        OutputFormat::Json => {
                            package_jsons.push(test_report_to_json(&report, list_only));
                        }
                        OutputFormat::Jsonl => {
                            let rendered = render_test_report(&report, list_only, opts);
                            let _ = io::stdout().lock().write_all(rendered.as_bytes());
                        }
                        OutputFormat::Text | OutputFormat::Concise => {
                            let line = render_workspace_package_line(
                                &pkg.name,
                                &pkg.version_display(),
                                &report,
                                use_ansi,
                            );
                            if !opts.quiet || fails > 0 {
                                let _ = writeln!(io::stdout().lock(), "{line}");
                            }
                            if list_only && !report.cases.is_empty() {
                                let rendered = render_test_report(&report, true, opts);
                                let _ = io::stdout().lock().write_all(rendered.as_bytes());
                            } else if fails > 0 {
                                let rendered = render_test_report(&report, false, opts);
                                let _ = io::stdout().lock().write_all(rendered.as_bytes());
                            }
                        }
                    }
                }
                Err(err) => {
                    failed_packages.push(pkg.name.clone());
                    match opts.format {
                        OutputFormat::Json => {
                            package_jsons.push(anar::json::JsonValue::object([
                                ("package", anar::json::JsonValue::from(pkg.name.as_str())),
                                ("ok", anar::json::JsonValue::from(false)),
                                ("error", anar::json::JsonValue::from(err.as_str())),
                            ]));
                        }
                        OutputFormat::Jsonl => {
                            let evt = anar::json::JsonValue::object([
                                ("kind", anar::json::JsonValue::from("package_error")),
                                ("package", anar::json::JsonValue::from(pkg.name.as_str())),
                                ("error", anar::json::JsonValue::from(err.as_str())),
                            ]);
                            let _ = writeln!(io::stdout().lock(), "{}", evt.to_json_string());
                        }
                        OutputFormat::Text | OutputFormat::Concise => {
                            let line = render_workspace_package_error_line(
                                &pkg.name,
                                &pkg.version_display(),
                                use_ansi,
                            );
                            let _ = writeln!(io::stdout().lock(), "{line}");
                            let _ = writeln!(io::stderr().lock(), "  {err}");
                        }
                    }
                }
            }
        }

        let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
        let total_passed_tests = total_tests.saturating_sub(total_failures);
        match opts.format {
            OutputFormat::Json => {
                let summary_json = workspace_summary_to_json(
                    passed_pkgs,
                    total_pkgs,
                    total_passed_tests,
                    total_failures,
                    total_filtered,
                    elapsed_ms,
                    package_jsons,
                );
                let _ = writeln!(io::stdout().lock(), "{}", summary_json.to_json_string());
            }
            OutputFormat::Jsonl => {
                let summary_evt = anar::json::JsonValue::object([
                    ("kind", anar::json::JsonValue::from("workspace_end")),
                    (
                        "ok",
                        anar::json::JsonValue::from(failed_packages.is_empty()),
                    ),
                    ("passed_packages", anar::json::JsonValue::from(passed_pkgs)),
                    ("total_packages", anar::json::JsonValue::from(total_pkgs)),
                    ("passed", anar::json::JsonValue::from(total_passed_tests)),
                    ("failed", anar::json::JsonValue::from(total_failures)),
                    ("filtered_out", anar::json::JsonValue::from(total_filtered)),
                    (
                        "duration_ms",
                        anar::json::JsonValue::Float((elapsed_ms * 100.0).round() / 100.0),
                    ),
                ]);
                let _ = writeln!(io::stdout().lock(), "{}", summary_evt.to_json_string());
            }
            OutputFormat::Text | OutputFormat::Concise => {
                let summary = render_workspace_summary(
                    passed_pkgs,
                    total_pkgs,
                    total_passed_tests,
                    total_failures,
                    total_filtered,
                    elapsed_ms,
                    use_ansi,
                );
                let _ = writeln!(io::stdout().lock(), "{summary}");
            }
        }

        if failed_packages.is_empty() {
            Ok(())
        } else {
            crate::diagnostic_render::mark_emitted_diagnostic();
            Err(format!(
                "workspace tests failed in: {}",
                failed_packages.join(", ")
            ))
        }
    }

    fn execute_single_package(
        &self,
        pkg: &PackageManifest,
        umbrella: Option<&LoadedUmbrella>,
        is_batch: bool,
    ) -> Result<(), String> {
        let effective_target = match (&self.target, &self.action) {
            (
                TargetSelection::Default,
                WorkspaceAction::Build {
                    explicit_entry,
                    output_kind,
                    ..
                },
            ) => {
                let has_bin = pkg.bin.is_some()
                    || !pkg.bins.is_empty()
                    || pkg.root_dir.join("src/main.fl").is_file();
                if is_batch && !has_bin && !explicit_entry && *output_kind == HostOutput::Executable
                {
                    // Library-only member during `luna build --workspace`: type-check it
                    // with the same target and build context as binary workspace members.
                    let (entry, sysroot, cache_dir, jobs) =
                        self.resolve_fcu_inputs(pkg, umbrella, TargetSelection::Default, false)?;
                    let target = self.options.build_targets.effective_fcu_target();
                    let build_ctx = crate::fcu_driver::FlimgBuildContext::from_cli(
                        &self.options.build_modes,
                        &self.options.build_targets,
                        fcu_opt_level(self.effective_opt_level(pkg)),
                        &self.options.debug,
                    );
                    let report = crate::fcu_driver::check_path_fcu_with_context(
                        &entry,
                        &sysroot,
                        &cache_dir,
                        jobs,
                        Some(&target),
                        &build_ctx,
                    )?;
                    if report.has_errors() {
                        return Err(format_fcu_errors(&report.diagnostics));
                    }
                    let _ = writeln!(
                        io::stdout().lock(),
                        "Checked library {} v{} ... ok",
                        pkg.name,
                        pkg.version_display()
                    );
                    return Ok(());
                }
                TargetSelection::DefaultBinary
            }
            (other, _) => other.clone(),
        };

        let include_dev = matches!(self.action, WorkspaceAction::Test { .. })
            || matches!(effective_target, TargetSelection::Example(_));

        match &self.action {
            WorkspaceAction::Check => {
                let (entry, sysroot, cache_dir, jobs) =
                    self.resolve_fcu_inputs(pkg, umbrella, effective_target, include_dev)?;
                let target = self.options.build_targets.effective_fcu_target();
                let build_ctx = crate::fcu_driver::FlimgBuildContext::from_cli(
                    &self.options.build_modes,
                    &self.options.build_targets,
                    fcu_opt_level(self.effective_opt_level(pkg)),
                    &self.options.debug,
                );
                let _materialized = if !self.options.overlays.is_empty() {
                    Some(crate::agent::overlay::materialize_overlay_workspace(
                        &entry,
                        &self.options.overlays,
                    )?)
                } else {
                    None
                };
                let effective_entry = _materialized
                    .as_ref()
                    .map(|m| m.effective_entry.as_path())
                    .unwrap_or(entry.as_path());
                let report = crate::fcu_driver::check_path_fcu_with_context(
                    effective_entry,
                    &sysroot,
                    &cache_dir,
                    jobs,
                    Some(&target),
                    &build_ctx,
                )?;
                let opts = &self.options.output_options;
                if opts.format != crate::agent::format::OutputFormat::Text {
                    let rendered = crate::agent::format::render_check_report(&report, opts);
                    if !rendered.is_empty() {
                        emit_text_output(self.options.output.as_deref(), &rendered)?;
                    }
                    if report.has_errors() {
                        crate::diagnostic_render::mark_emitted_diagnostic();
                        return Err("compilation failed".into());
                    }
                    return Ok(());
                }
                if report.has_errors() {
                    return Err(format_fcu_errors(&report.diagnostics));
                }
                Ok(())
            }
            WorkspaceAction::Build {
                output_kind,
                entry: entry_fn,
                ..
            } => {
                if *output_kind != HostOutput::Executable {
                    return Err(format!(
                        "pure-FCU build emits native executables directly (unsupported output kind {output_kind:?})"
                    ));
                }
                let graph = resolve_graph_for_manifest(
                    &pkg.manifest_path,
                    &ResolveOptions {
                        include_dev_dependencies: include_dev,
                        target: effective_target,
                    },
                    umbrella,
                )?;
                let target_name = graph.target_name.clone();
                let entry = graph.primary_node().selected_entry.clone();
                let sysroot = self.resolve_pkg_sysroot(pkg)?;
                let cache_dir = self.options.incremental.acquire_cache_dir();
                let jobs = self.options.incremental.effective_jobs();
                let out_path = match &self.options.output {
                    Some(p) => p.clone(),
                    None => default_build_output_path(&pkg.root_dir, &target_name, *output_kind),
                };
                let effective_opt = self.effective_opt_level(pkg);
                let opt_level = fcu_opt_level(effective_opt);
                let fcu_opts = FcuBuildOptions {
                    debug: self.options.debug.clone(),
                    opt_level,
                    lto_mode: fcu_default_lto_mode(opt_level),
                    jobs,
                    verify_modules: true,
                    target_triple: self.options.build_targets.effective_llvm_triple(),
                    target_spec: Some(self.options.build_targets.effective_fcu_target()),
                    target_cpu: self.options.build_targets.target_cpu.clone(),
                    target_attrs: self.options.build_targets.effective_llvm_target_attrs(),
                    build_mode: self
                        .options
                        .build_modes
                        .default_mode
                        .clone()
                        .or_else(|| self.release.then(|| "release".to_string()))
                        .or_else(|| pkg.build_mode.clone()),
                    package_build_modes: self.options.build_modes.package_modes.clone(),
                    entry_fn: Some(entry_fn.clone()),
                    include_dev_dependencies: include_dev,
                    ..FcuBuildOptions::default()
                };
                let tree = crate::agent::overlay::materialize_overlay_workspace(
                    &entry,
                    &self.options.overlays,
                )?;
                build_path_fcu(&tree.effective_entry, &sysroot, &cache_dir, &out_path, fcu_opts)?;
                if is_batch {
                    let _ = writeln!(
                        io::stdout().lock(),
                        "Built {} v{} -> {}",
                        pkg.name,
                        pkg.version_display(),
                        out_path.display()
                    );
                }
                Ok(())
            }
            WorkspaceAction::Test {
                list_only, filter, ..
            } => {
                let report = self.run_fcu_tests_for_pkg(
                    pkg,
                    umbrella,
                    effective_target,
                    *list_only,
                    filter.clone(),
                )?;
                let rendered = crate::fcu_driver::format_test_report_with_options(
                    &report,
                    *list_only,
                    &self.options.output_options,
                );
                if !*list_only && report.failed_tests > 0 {
                    let _ = io::stdout().lock().write_all(rendered.as_bytes());
                    crate::diagnostic_render::mark_emitted_diagnostic();
                    return Err(format!("{} test(s) failed", report.failed_tests));
                }
                emit_text_output(self.options.output.as_deref(), &rendered)?;
                Ok(())
            }
            WorkspaceAction::DumpIr => {
                let (entry_path, _) = pkg.resolve_target(&effective_target)?;
                let _materialized = if !self.options.overlays.is_empty() {
                    Some(crate::agent::overlay::materialize_overlay_workspace(
                        &entry_path,
                        &self.options.overlays,
                    )?)
                } else {
                    None
                };
                let effective_entry = _materialized
                    .as_ref()
                    .map(|m| m.effective_entry.as_path())
                    .unwrap_or(entry_path.as_path());
                match self.options.emit {
                    Emit::Ast => {
                        let dump = dump_ast_or_hir(effective_entry, true)?;
                        let (filtered, _) = crate::agent::inspect::filter_dump_by_item(
                            "ast",
                            &dump,
                            self.options.dump_item.as_deref(),
                            self.options.dump_max_lines,
                        );
                        emit_text_output(self.options.output.as_deref(), &filtered)
                    }
                    Emit::Hir => {
                        let dump = dump_ast_or_hir(effective_entry, false)?;
                        let (filtered, _) = crate::agent::inspect::filter_dump_by_item(
                            "hir",
                            &dump,
                            self.options.dump_item.as_deref(),
                            self.options.dump_max_lines,
                        );
                        emit_text_output(self.options.output.as_deref(), &filtered)
                    }
                    other => Err(format!(
                        "`luna dump --emit {other:?}` was retired with the legacy NIR pipeline; use `--emit ast`, `--emit hir`, `--emit iir`, `--emit llvm`, or `--emit asm`"
                    )),
                }
            }
            WorkspaceAction::DumpHost {
                assembly,
                optimization,
                ..
            } => {
                let (entry, sysroot, cache_dir, jobs) =
                    self.resolve_fcu_inputs(pkg, umbrella, effective_target, include_dev)?;
                let _materialized = if !self.options.overlays.is_empty() {
                    Some(crate::agent::overlay::materialize_overlay_workspace(
                        &entry,
                        &self.options.overlays,
                    )?)
                } else {
                    None
                };
                let effective_entry = _materialized
                    .as_ref()
                    .map(|m| m.effective_entry.as_path())
                    .unwrap_or(entry.as_path());
                let opt_level = fcu_opt_level(*optimization);
                let fcu_opts = FcuBuildOptions {
                    debug: self.options.debug.clone(),
                    opt_level,
                    lto_mode: fcu_iir::LtoMode::None,
                    jobs,
                    verify_modules: true,
                    target_triple: self.options.build_targets.effective_llvm_triple(),
                    target_spec: Some(self.options.build_targets.effective_fcu_target()),
                    target_cpu: self.options.build_targets.target_cpu.clone(),
                    target_attrs: self.options.build_targets.effective_llvm_target_attrs(),
                    build_mode: self
                        .options
                        .build_modes
                        .default_mode
                        .clone()
                        .or_else(|| self.release.then(|| "release".to_string()))
                        .or_else(|| pkg.build_mode.clone()),
                    package_build_modes: self.options.build_modes.package_modes.clone(),
                    include_dev_dependencies: include_dev,
                    ..FcuBuildOptions::default()
                };
                let kind = if *assembly {
                    crate::host::fcu_codegen::SingleModuleArtifact::Assembly
                } else {
                    crate::host::fcu_codegen::SingleModuleArtifact::LlvmIr
                };
                let bytes = crate::fcu_driver::emit_artifact_path_fcu(
                    effective_entry,
                    &sysroot,
                    &cache_dir,
                    fcu_opts,
                    kind,
                )?;
                let text = String::from_utf8_lossy(&bytes);
                let emit_kind = if *assembly { "asm" } else { "llvm" };
                let (filtered, _) = crate::agent::inspect::filter_dump_by_item(
                    emit_kind,
                    &text,
                    self.options.dump_item.as_deref(),
                    self.options.dump_max_lines,
                );
                emit_text_output(self.options.output.as_deref(), &filtered)
            }
            WorkspaceAction::Invoke { entry: fn_name, .. } => {
                let (entry, sysroot, cache_dir, jobs) =
                    self.resolve_fcu_inputs(pkg, umbrella, effective_target, include_dev)?;
                let out = crate::fcu_driver::invoke_comptime_entry_fcu(
                    &entry,
                    &sysroot,
                    &cache_dir,
                    jobs,
                    &fn_name,
                )?;
                emit_text_output(self.options.output.as_deref(), &out)
            }
            WorkspaceAction::Instantiate { .. } => {
                let (entry, sysroot, cache_dir, jobs) =
                    self.resolve_fcu_inputs(pkg, umbrella, effective_target, include_dev)?;
                let _materialized = if !self.options.overlays.is_empty() {
                    Some(crate::agent::overlay::materialize_overlay_workspace(
                        &entry,
                        &self.options.overlays,
                    )?)
                } else {
                    None
                };
                let effective_entry = _materialized
                    .as_ref()
                    .map(|m| m.effective_entry.as_path())
                    .unwrap_or(entry.as_path());
                let dump = crate::fcu_driver::dump_iir_path_fcu(
                    effective_entry,
                    &sysroot,
                    &cache_dir,
                    jobs,
                )?;
                let (filtered, _) = crate::agent::inspect::filter_dump_by_item(
                    "iir",
                    &dump,
                    self.options.dump_item.as_deref(),
                    self.options.dump_max_lines,
                );
                emit_text_output(self.options.output.as_deref(), &filtered)
            }
            WorkspaceAction::Interpret { .. }
            | WorkspaceAction::AnalyzeTextRegions { .. }
            | WorkspaceAction::AnalyzeResources { .. } => Err(
                "legacy NIR inspection/interpreter subcommands were retired in the pure-FCU architecture; use `luna check`, `luna build`, `luna test`, `luna inspect`, or `luna eval`".into(),
            ),
        }
    }

    fn resolve_pkg_sysroot(&self, pkg: &PackageManifest) -> Result<PathBuf, String> {
        resolve_sysroot(
            self.options.sysroot.as_deref(),
            self.no_sysroot,
            SysrootContext::Package,
            Some(&pkg.root_dir),
        )?
        .ok_or_else(|| {
            "cannot locate Flurry sysroot; pass `--sysroot <dir>` or set LUNA_SYSROOT".into()
        })
    }

    fn resolve_fcu_inputs(
        &self,
        pkg: &PackageManifest,
        umbrella: Option<&LoadedUmbrella>,
        target: TargetSelection,
        include_dev: bool,
    ) -> Result<(PathBuf, PathBuf, PathBuf, usize), String> {
        let graph = resolve_graph_for_manifest(
            &pkg.manifest_path,
            &ResolveOptions {
                include_dev_dependencies: include_dev,
                target,
            },
            umbrella,
        )?;
        let entry = graph.primary_node().selected_entry.clone();
        let sysroot = self.resolve_pkg_sysroot(pkg)?;
        let cache_dir = self.options.incremental.effective_cache_dir();
        let jobs = self.options.incremental.effective_jobs();
        Ok((entry, sysroot, cache_dir, jobs))
    }

    fn run_fcu_tests_for_pkg(
        &self,
        pkg: &PackageManifest,
        umbrella: Option<&LoadedUmbrella>,
        target: TargetSelection,
        list_only: bool,
        filter: Option<String>,
    ) -> Result<crate::fcu_driver::FcuTestReport, String> {
        let (entry, sysroot, cache_dir, jobs) =
            self.resolve_fcu_inputs(pkg, umbrella, target, true)?;
        let _materialized = if !self.options.overlays.is_empty() {
            Some(crate::agent::overlay::materialize_overlay_workspace(
                &entry,
                &self.options.overlays,
            )?)
        } else {
            None
        };
        let effective_entry = _materialized
            .as_ref()
            .map(|m| m.effective_entry.as_path())
            .unwrap_or(entry.as_path());
        let effective_opt = self.effective_opt_level(pkg);
        let test_out_dir = pkg.root_dir.join("target").join("luna").join("tests");
        fs::create_dir_all(&test_out_dir).map_err(|e| {
            format!(
                "cannot create test output directory '{}': {e}",
                test_out_dir.display()
            )
        })?;
        let fcu_opts = FcuBuildOptions {
            debug: self.options.debug.clone(),
            opt_level: fcu_opt_level(effective_opt),
            lto_mode: fcu_iir::LtoMode::None,
            jobs,
            verify_modules: true,
            target_triple: self.options.build_targets.effective_llvm_triple(),
            target_spec: Some(self.options.build_targets.effective_fcu_target()),
            target_cpu: self.options.build_targets.target_cpu.clone(),
            target_attrs: self.options.build_targets.effective_llvm_target_attrs(),
            build_mode: self
                .options
                .build_modes
                .default_mode
                .clone()
                .or_else(|| self.release.then(|| "release".to_string()))
                .or_else(|| pkg.build_mode.clone()),
            package_build_modes: self.options.build_modes.package_modes.clone(),
            entry_fn: None,
            filter,
            list_only,
            include_dev_dependencies: true,
            ..FcuBuildOptions::default()
        };
        test_path_fcu_with_timeout(
            effective_entry,
            &sysroot,
            &cache_dir,
            &test_out_dir,
            fcu_opts,
            match &self.action {
                WorkspaceAction::Test { timeout, .. } => Some(*timeout),
                _ => None,
            },
        )
    }

    fn effective_opt_level(&self, pkg: &PackageManifest) -> Option<OptimizationLevel> {
        let cli_opt = match &self.action {
            WorkspaceAction::Build { optimization, .. }
            | WorkspaceAction::DumpHost { optimization, .. }
            | WorkspaceAction::Test { optimization, .. } => *optimization,
            _ => None,
        };
        if self.explicit_opt_level {
            return cli_opt;
        }
        if self.release {
            return Some(OptimizationLevel::O3);
        }
        if let Some(opt) = cli_opt {
            return Some(opt);
        }
        pkg.opt_level.and_then(opt_level_from_u8)
    }
}

impl RunRequest {
    /// Compile and immediately execute the target binary, inheriting stdio and
    /// returning the child process's exit code.
    pub fn execute(&self) -> Result<i32, String> {
        // Detect whether input is a bare single `.fl` file vs a package/umbrella target.
        let is_bare_file = if let Some(path) = &self.path {
            path.is_file()
                && !path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n == "package.fl" || n == "umbrella.fl")
                && self.member.is_none()
                && self.target == TargetSelection::Default
                && resolve_graph_for_input(path, &ResolveOptions::default())?.is_none()
        } else {
            false
        };

        if is_bare_file && let Some(bare_path) = self.path.as_ref() {
            if self.locked {
                return Err("--locked requires a package.fl or umbrella.fl project".into());
            }
            return self.execute_bare_source(bare_path);
        }

        let anchor = self.path.clone().unwrap_or_else(|| PathBuf::from("."));
        if self.locked {
            lockfile::verify_lockfile_any(&anchor)?;
        }

        let selection = select_packages(&anchor, false, self.member.as_deref())?;
        if selection.packages.len() != 1 {
            let names = selection
                .packages
                .iter()
                .map(|p| p.name.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            return Err(format!(
                "luna run requires a single package; select one with -p <name> (available: {names})"
            ));
        }
        let pkg = &selection.packages[0];
        let target = if self.target == TargetSelection::Default {
            TargetSelection::DefaultBinary
        } else {
            self.target.clone()
        };
        let include_dev = matches!(target, TargetSelection::Example(_));
        let graph = resolve_graph_for_manifest(
            &pkg.manifest_path,
            &ResolveOptions {
                include_dev_dependencies: include_dev,
                target,
            },
            selection.umbrella.as_ref(),
        )?;

        let entry = graph.primary_node().selected_entry.clone();
        let sysroot = resolve_sysroot(
            self.options.sysroot.as_deref(),
            self.no_sysroot,
            SysrootContext::Package,
            Some(&pkg.root_dir),
        )?
        .ok_or_else(|| {
            "cannot locate Flurry sysroot; pass `--sysroot <dir>` or set LUNA_SYSROOT".to_string()
        })?;
        let cache_dir = self.options.incremental.acquire_cache_dir();
        let jobs = self.options.incremental.effective_jobs();
        let effective_opt = if self.explicit_opt_level {
            self.optimization
        } else if self.release {
            Some(OptimizationLevel::O3)
        } else {
            self.optimization
                .or_else(|| pkg.opt_level.and_then(opt_level_from_u8))
        };
        let bin_path =
            default_build_output_path(&pkg.root_dir, &graph.target_name, HostOutput::Executable);
        let opt_level = fcu_opt_level(effective_opt);
        let fcu_opts = FcuBuildOptions {
            debug: self.options.debug.clone(),
            opt_level,
            lto_mode: fcu_default_lto_mode(opt_level),
            jobs,
            verify_modules: true,
            target_triple: self.options.build_targets.effective_llvm_triple(),
            target_spec: Some(self.options.build_targets.effective_fcu_target()),
            target_cpu: self.options.build_targets.target_cpu.clone(),
            target_attrs: self.options.build_targets.effective_llvm_target_attrs(),
            build_mode: self
                .options
                .build_modes
                .default_mode
                .clone()
                .or_else(|| self.release.then(|| "release".to_string()))
                .or_else(|| pkg.build_mode.clone()),
            package_build_modes: self.options.build_modes.package_modes.clone(),
            include_dev_dependencies: include_dev,
            ..FcuBuildOptions::default()
        };
        build_path_fcu(&entry, &sysroot, &cache_dir, &bin_path, fcu_opts)?;
        run_executable_and_forward_status(&bin_path, &self.program_args)
    }

    fn execute_bare_source(&self, input: &Path) -> Result<i32, String> {
        let sysroot = resolve_sysroot(
            self.options.sysroot.as_deref(),
            self.no_sysroot,
            SysrootContext::Package,
            input.parent(),
        )?
        .ok_or_else(|| {
            "cannot locate Flurry sysroot; pass `--sysroot <dir>` or set LUNA_SYSROOT".to_string()
        })?;
        let cache_dir = self.options.incremental.acquire_cache_dir();
        let jobs = self.options.incremental.effective_jobs();
        let optimization = if self.explicit_opt_level {
            self.optimization
        } else if self.release {
            Some(OptimizationLevel::O3)
        } else {
            self.optimization
        };
        static NEXT_TMP: AtomicU64 = AtomicU64::new(0);
        let tmp_bin = std::env::temp_dir().join(format!(
            "luna-run-{}-{}",
            std::process::id(),
            NEXT_TMP.fetch_add(1, Ordering::Relaxed)
        ));
        let opt_level = fcu_opt_level(optimization);
        let fcu_opts = FcuBuildOptions {
            debug: self.options.debug.clone(),
            opt_level,
            lto_mode: fcu_default_lto_mode(opt_level),
            jobs,
            verify_modules: true,
            target_triple: self.options.build_targets.effective_llvm_triple(),
            target_spec: Some(self.options.build_targets.effective_fcu_target()),
            target_cpu: self.options.build_targets.target_cpu.clone(),
            target_attrs: self.options.build_targets.effective_llvm_target_attrs(),
            build_mode: self
                .options
                .build_modes
                .default_mode
                .clone()
                .or_else(|| self.release.then(|| "release".to_string())),
            package_build_modes: self.options.build_modes.package_modes.clone(),
            ..FcuBuildOptions::default()
        };
        build_path_fcu(input, &sysroot, &cache_dir, &tmp_bin, fcu_opts)?;
        let res = run_executable_and_forward_status(&tmp_bin, &self.program_args);
        let _ = fs::remove_file(&tmp_bin);
        res
    }
}

fn format_fcu_errors(diagnostics: &[String]) -> String {
    if diagnostics.is_empty() {
        "compilation failed".into()
    } else {
        crate::fcu_driver::emit_fcu_diagnostics_to_stderr(diagnostics);
        diagnostics.join("")
    }
}

fn run_executable_and_forward_status(bin_path: &Path, args: &[OsString]) -> Result<i32, String> {
    let status = ProcessCommand::new(bin_path)
        .args(args)
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status()
        .map_err(|e| format!("failed to execute '{}': {e}", bin_path.display()))?;
    if let Some(code) = status.code() {
        Ok(code)
    } else {
        #[cfg(unix)]
        {
            use std::os::unix::process::ExitStatusExt;
            if let Some(sig) = status.signal() {
                return Ok(128 + sig);
            }
        }
        Ok(1)
    }
}

pub fn default_build_output_path(
    pkg_root: &Path,
    target_name: &str,
    output_kind: HostOutput,
) -> PathBuf {
    let file_name = match output_kind {
        HostOutput::Object => format!("{target_name}.o"),
        HostOutput::Bitcode => format!("{target_name}.bc"),
        _ => target_name.to_owned(),
    };
    pkg_root.join("target").join("luna").join(file_name)
}

fn publish_binary_output(destination: &Path, bytes: &[u8], executable: bool) -> Result<(), String> {
    let parent = destination
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)
        .map_err(|e| format!("cannot create output directory '{}': {e}", parent.display()))?;
    static NEXT_ID: AtomicU64 = AtomicU64::new(0);
    let tmp = parent.join(format!(
        ".luna-out-{}-{}.tmp",
        std::process::id(),
        NEXT_ID.fetch_add(1, Ordering::Relaxed)
    ));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)
        .map_err(|e| format!("cannot create temporary output '{}': {e}", tmp.display()))?;
    if let Err(e) = file.write_all(bytes).and_then(|()| file.sync_all()) {
        drop(file);
        let _ = fs::remove_file(&tmp);
        return Err(format!(
            "cannot write output '{}': {e}",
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
        format!("cannot publish output '{}': {e}", destination.display())
    })
}

fn emit_text_output(output: Option<&Path>, text: &str) -> Result<(), String> {
    if let Some(path) = output {
        let mut bytes = text.as_bytes().to_vec();
        if !text.ends_with('\n') {
            bytes.push(b'\n');
        }
        publish_binary_output(path, &bytes, false)
    } else {
        let mut stdout = io::stdout().lock();
        stdout
            .write_all(text.as_bytes())
            .and_then(|()| {
                if !text.ends_with('\n') {
                    stdout.write_all(b"\n")?;
                }
                stdout.flush()
            })
            .map_err(|e| format!("cannot write stdout: {e}"))
    }
}

fn opt_level_from_u8(n: u8) -> Option<OptimizationLevel> {
    match n {
        0 => Some(OptimizationLevel::O0),
        1 => Some(OptimizationLevel::O1),
        2 => Some(OptimizationLevel::O2),
        3 => Some(OptimizationLevel::O3),
        _ => None,
    }
}

fn quote_flurry_str(s: &str) -> String {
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

// ---------- Lockfile v2 / Migration / Policy Operations ----------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockPolicyOptions {
    pub path: Option<PathBuf>,
    pub check: bool,
    pub version: u32,
    pub migrate_v1_to_v2: bool,
    pub policy: LockPolicy,
}

impl Default for LockPolicyOptions {
    fn default() -> Self {
        Self {
            path: None,
            check: false,
            version: lockfile::LOCK_VERSION_V2,
            migrate_v1_to_v2: false,
            policy: LockPolicy::default(),
        }
    }
}

/// Policy-aware lockfile generation, verification, and explicit v1 -> v2 migration.
///
/// Respects `--locked` (forbids implicit rewrites) and `--offline` (forbids
/// network fetches), and supports combining both flags cleanly.
pub fn run_lock_with_policy(opts: &LockPolicyOptions) -> Result<String, String> {
    let target = opts.path.clone().unwrap_or_else(|| PathBuf::from("."));
    if opts.migrate_v1_to_v2 {
        let (lock_path, _) = lockfile::generate(&target)?;
        let v1 = lockfile::Lockfile::read(&lock_path)?;
        let (v2, diffs) = lockfile::migrate_v1_to_v2(&v1, &target)?;
        let mut out = String::new();
        out.push_str(&format!(
            "Migration plan for '{}' (v1 -> v2, {} change{}):\n",
            lock_path.display(),
            diffs.len(),
            if diffs.len() == 1 { "" } else { "s" }
        ));
        for diff in &diffs {
            out.push_str(&format!("  - {diff}\n"));
        }
        if !opts.check {
            opts.policy.ensure_lock_write_allowed(&lock_path)?;
            v2.write(&lock_path)?;
            out.push_str(&format!(
                "Migrated '{}' to luna.lock v2 ({} package{})\n",
                lock_path.display(),
                v2.packages.len(),
                if v2.packages.len() == 1 { "" } else { "s" }
            ));
        }
        return Ok(out);
    }

    if opts.check {
        let verified = opts
            .policy
            .verify_workspace_with_cache(&target, |_, _| false)?;
        if let Some((lock_path, ver, count)) = verified {
            if !opts.policy.locked {
                let (verified_path, verified_ver, verified_count) =
                    lockfile::verify_lockfile_any(&target)?;
                return Ok(format!(
                    "Lockfile '{}' (v{verified_ver}) is up to date ({verified_count} package{})\n",
                    verified_path.display(),
                    if verified_count == 1 { "" } else { "s" }
                ));
            }
            return Ok(format!(
                "Lockfile '{}' (v{ver}) is up to date ({count} package{})\n",
                lock_path.display(),
                if count == 1 { "" } else { "s" }
            ));
        }
        let (lock_path, ver, count) = lockfile::verify_lockfile_any(&target)?;
        return Ok(format!(
            "Lockfile '{}' (v{ver}) is up to date ({count} package{})\n",
            lock_path.display(),
            if count == 1 { "" } else { "s" }
        ));
    }

    match opts.version {
        lockfile::LOCK_VERSION => {
            let (lock_path, lock) = lockfile::generate(&target)?;
            opts.policy.ensure_lock_write_allowed(&lock_path)?;
            let count = lock.packages.len();
            lock.write(&lock_path)?;
            Ok(format!(
                "Wrote '{}' (v1, {count} package{})\n",
                lock_path.display(),
                if count == 1 { "" } else { "s" }
            ))
        }
        lockfile::LOCK_VERSION_V2 => {
            let (lock_path, lock) = lockfile::generate_v2(&target)?;
            opts.policy.ensure_lock_write_allowed(&lock_path)?;
            let count = lock.packages.len();
            lock.write(&lock_path)?;
            Ok(format!(
                "Wrote '{}' (v2, {count} package{})\n",
                lock_path.display(),
                if count == 1 { "" } else { "s" }
            ))
        }
        other => Err(format!(
            "unsupported lockfile version {other} (supported: 1, 2)"
        )),
    }
}

// ---------- Versioned Project Resolution & Structured JSON Query (project_query_v1) ----------

pub const PROJECT_QUERY_SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone)]
pub struct ProjectQueryOptions {
    pub path: PathBuf,
    pub member: Option<String>,
    pub target: TargetSelection,
    pub include_dev_dependencies: bool,
    pub enabled_features: Vec<String>,
    pub no_default_features: bool,
    pub lock_policy: LockPolicy,
    /// When true, returns `Err(...)` if any path/feature conflict is detected.
    /// When false, populates `ProjectQueryResult.conflicts` for structured inspection.
    pub strict_conflicts: bool,
    pub task_dag: Option<TaskDag>,
}

impl ProjectQueryOptions {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            member: None,
            target: TargetSelection::Default,
            include_dev_dependencies: false,
            enabled_features: Vec::new(),
            no_default_features: false,
            lock_policy: LockPolicy::default(),
            strict_conflicts: false,
            task_dag: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DependencyActivation {
    Required,
    ActiveOptional { enabled_by: String },
    InactiveOptional,
    PrimaryDevActive,
    PrimaryDevSkipped,
    TransitiveDevIsolated,
}

impl DependencyActivation {
    pub const fn status_str(&self) -> &'static str {
        match self {
            Self::Required => "required",
            Self::ActiveOptional { .. } => "active_optional",
            Self::InactiveOptional => "inactive_optional",
            Self::PrimaryDevActive => "primary_dev_active",
            Self::PrimaryDevSkipped => "primary_dev_skipped",
            Self::TransitiveDevIsolated => "transitive_dev_isolated",
        }
    }

    pub fn reason(&self) -> String {
        match self {
            Self::Required => "required runtime dependency".to_owned(),
            Self::ActiveOptional { enabled_by } => {
                format!("optional dependency activated by feature '{enabled_by}'")
            }
            Self::InactiveOptional => "optional dependency not enabled by active features".to_owned(),
            Self::PrimaryDevActive => {
                "primary package dev_dependency active for test/example target".to_owned()
            }
            Self::PrimaryDevSkipped => {
                "primary package dev_dependency inactive for non-test/example target".to_owned()
            }
            Self::TransitiveDevIsolated => {
                "transitive dev_dependency isolated (dev_dependencies apply only to primary package)"
                    .to_owned()
            }
        }
    }

    pub const fn is_active(&self) -> bool {
        matches!(
            self,
            Self::Required | Self::ActiveOptional { .. } | Self::PrimaryDevActive
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedDepQuery {
    pub alias: String,
    pub package: String,
    pub namespace: Option<String>,
    pub source_kind: LockSourceKind,
    pub origin: String,
    pub resolved_path: Option<PathBuf>,
    pub is_dev: bool,
    pub optional: bool,
    pub activated: bool,
    pub activation: DependencyActivation,
    pub version_req: Option<String>,
    pub requested_features: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedPackageQuery {
    pub name: String,
    pub namespace: Option<String>,
    pub version: String,
    pub source_kind: LockSourceKind,
    pub origin: String,
    pub root_dir: PathBuf,
    pub manifest_path: PathBuf,
    pub entry: PathBuf,
    pub is_primary: bool,
    pub active_features: Vec<String>,
    pub dependencies: Vec<ResolvedDepQuery>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DependencyConflict {
    pub kind: String,
    pub package: String,
    pub path_a: String,
    pub detail_a: String,
    pub path_b: String,
    pub detail_b: String,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskNodeQuery {
    pub id: String,
    pub kind: String,
    pub owner_package: String,
    pub target_triple: String,
    pub depends_on: Vec<String>,
    pub inputs: Vec<String>,
    pub outputs: Vec<String>,
    pub action_kind: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TaskDagQuerySummary {
    pub nodes: Vec<TaskNodeQuery>,
    pub topo_order: Vec<String>,
    pub validation_ok: bool,
    pub validation_error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidationSummary {
    pub tracked_manifests: Vec<String>,
    pub tracked_source_roots: Vec<String>,
    pub tracked_task_inputs: Vec<String>,
    pub tracked_env_vars: Vec<String>,
    pub tracked_tools: Vec<String>,
    pub fingerprint_sha256: String,
}

#[derive(Debug, Clone)]
pub struct ProjectQueryResult {
    pub schema_version: u32,
    pub workspace_root: PathBuf,
    pub workspace_name: Option<String>,
    pub is_umbrella: bool,
    pub workspace_members: Vec<String>,
    pub default_members: Vec<String>,
    pub selected_member: String,
    pub selected_target_kind: String,
    pub selected_target_name: String,
    pub selected_entry: PathBuf,
    pub include_dev_dependencies: bool,
    pub available_bins: BTreeMap<String, PathBuf>,
    pub available_examples: BTreeMap<String, PathBuf>,
    pub lock_policy: LockPolicy,
    pub lockfile_present: bool,
    pub lockfile_version: Option<u32>,
    pub packages: Vec<ResolvedPackageQuery>,
    pub topo_order: Vec<String>,
    pub conflicts: Vec<DependencyConflict>,
    pub task_summary: TaskDagQuerySummary,
    pub invalidation_summary: InvalidationSummary,
}

impl ProjectQueryResult {
    pub fn to_json(&self) -> JsonValue {
        let bins_obj: Vec<(String, JsonValue)> = self
            .available_bins
            .iter()
            .map(|(k, v)| (k.clone(), JsonValue::from(v.display().to_string())))
            .collect();
        let examples_obj: Vec<(String, JsonValue)> = self
            .available_examples
            .iter()
            .map(|(k, v)| (k.clone(), JsonValue::from(v.display().to_string())))
            .collect();

        let packages_json = self.packages.iter().map(|pkg| {
            let deps_json = pkg.dependencies.iter().map(|d| {
                JsonValue::object([
                    ("alias", JsonValue::from(d.alias.as_str())),
                    ("package", JsonValue::from(d.package.as_str())),
                    ("namespace", JsonValue::from(d.namespace.as_deref())),
                    ("source_kind", JsonValue::from(d.source_kind.as_str())),
                    ("origin", JsonValue::from(d.origin.as_str())),
                    (
                        "resolved_path",
                        JsonValue::from(d.resolved_path.as_ref().map(|p| p.display().to_string())),
                    ),
                    ("is_dev", JsonValue::from(d.is_dev)),
                    ("optional", JsonValue::from(d.optional)),
                    ("activated", JsonValue::from(d.activated)),
                    (
                        "activation_status",
                        JsonValue::from(d.activation.status_str()),
                    ),
                    ("activation_reason", JsonValue::from(d.activation.reason())),
                    ("version_req", JsonValue::from(d.version_req.as_deref())),
                    (
                        "requested_features",
                        JsonValue::array(
                            d.requested_features
                                .iter()
                                .map(|f| JsonValue::from(f.as_str())),
                        ),
                    ),
                ])
            });
            JsonValue::object([
                ("name", JsonValue::from(pkg.name.as_str())),
                ("namespace", JsonValue::from(pkg.namespace.as_deref())),
                ("version", JsonValue::from(pkg.version.as_str())),
                ("source_kind", JsonValue::from(pkg.source_kind.as_str())),
                ("origin", JsonValue::from(pkg.origin.as_str())),
                (
                    "root_dir",
                    JsonValue::from(pkg.root_dir.display().to_string()),
                ),
                (
                    "manifest_path",
                    JsonValue::from(pkg.manifest_path.display().to_string()),
                ),
                ("entry", JsonValue::from(pkg.entry.display().to_string())),
                ("is_primary", JsonValue::from(pkg.is_primary)),
                (
                    "active_features",
                    JsonValue::array(
                        pkg.active_features
                            .iter()
                            .map(|f| JsonValue::from(f.as_str())),
                    ),
                ),
                ("dependencies", JsonValue::array(deps_json)),
            ])
        });

        let conflicts_json = self.conflicts.iter().map(|c| {
            JsonValue::object([
                ("kind", JsonValue::from(c.kind.as_str())),
                ("package", JsonValue::from(c.package.as_str())),
                ("path_a", JsonValue::from(c.path_a.as_str())),
                ("detail_a", JsonValue::from(c.detail_a.as_str())),
                ("path_b", JsonValue::from(c.path_b.as_str())),
                ("detail_b", JsonValue::from(c.detail_b.as_str())),
                ("message", JsonValue::from(c.message.as_str())),
            ])
        });

        let task_nodes_json = self.task_summary.nodes.iter().map(|t| {
            JsonValue::object([
                ("id", JsonValue::from(t.id.as_str())),
                ("kind", JsonValue::from(t.kind.as_str())),
                ("owner_package", JsonValue::from(t.owner_package.as_str())),
                ("target_triple", JsonValue::from(t.target_triple.as_str())),
                (
                    "depends_on",
                    JsonValue::array(t.depends_on.iter().map(|d| JsonValue::from(d.as_str()))),
                ),
                (
                    "inputs",
                    JsonValue::array(t.inputs.iter().map(|i| JsonValue::from(i.as_str()))),
                ),
                (
                    "outputs",
                    JsonValue::array(t.outputs.iter().map(|o| JsonValue::from(o.as_str()))),
                ),
                ("action_kind", JsonValue::from(t.action_kind.as_str())),
            ])
        });

        JsonValue::object([
            ("schema_version", JsonValue::from(self.schema_version)),
            ("query_kind", JsonValue::from("project_query_v1")),
            (
                "workspace",
                JsonValue::object([
                    (
                        "root",
                        JsonValue::from(self.workspace_root.display().to_string()),
                    ),
                    ("name", JsonValue::from(self.workspace_name.as_deref())),
                    ("is_umbrella", JsonValue::from(self.is_umbrella)),
                    (
                        "members",
                        JsonValue::array(
                            self.workspace_members
                                .iter()
                                .map(|m| JsonValue::from(m.as_str())),
                        ),
                    ),
                    (
                        "default_members",
                        JsonValue::array(
                            self.default_members
                                .iter()
                                .map(|m| JsonValue::from(m.as_str())),
                        ),
                    ),
                ]),
            ),
            (
                "selection",
                JsonValue::object([
                    ("member", JsonValue::from(self.selected_member.as_str())),
                    (
                        "target_kind",
                        JsonValue::from(self.selected_target_kind.as_str()),
                    ),
                    (
                        "target_name",
                        JsonValue::from(self.selected_target_name.as_str()),
                    ),
                    (
                        "entry",
                        JsonValue::from(self.selected_entry.display().to_string()),
                    ),
                    (
                        "include_dev_dependencies",
                        JsonValue::from(self.include_dev_dependencies),
                    ),
                    (
                        "available_targets",
                        JsonValue::object([
                            ("bins", JsonValue::Object(bins_obj)),
                            ("examples", JsonValue::Object(examples_obj)),
                        ]),
                    ),
                ]),
            ),
            (
                "lock_policy",
                JsonValue::object([
                    ("locked", JsonValue::from(self.lock_policy.locked)),
                    ("offline", JsonValue::from(self.lock_policy.offline)),
                    ("lockfile_present", JsonValue::from(self.lockfile_present)),
                    ("lockfile_version", JsonValue::from(self.lockfile_version)),
                ]),
            ),
            ("packages", JsonValue::array(packages_json)),
            (
                "topo_order",
                JsonValue::array(self.topo_order.iter().map(|n| JsonValue::from(n.as_str()))),
            ),
            ("conflicts", JsonValue::array(conflicts_json)),
            (
                "tasks",
                JsonValue::object([
                    ("nodes", JsonValue::array(task_nodes_json)),
                    (
                        "topo_order",
                        JsonValue::array(
                            self.task_summary
                                .topo_order
                                .iter()
                                .map(|t| JsonValue::from(t.as_str())),
                        ),
                    ),
                    (
                        "validation_ok",
                        JsonValue::from(self.task_summary.validation_ok),
                    ),
                    (
                        "validation_error",
                        JsonValue::from(self.task_summary.validation_error.as_deref()),
                    ),
                ]),
            ),
            (
                "invalidation_summary",
                JsonValue::object([
                    (
                        "tracked_manifests",
                        JsonValue::array(
                            self.invalidation_summary
                                .tracked_manifests
                                .iter()
                                .map(|s| JsonValue::from(s.as_str())),
                        ),
                    ),
                    (
                        "tracked_source_roots",
                        JsonValue::array(
                            self.invalidation_summary
                                .tracked_source_roots
                                .iter()
                                .map(|s| JsonValue::from(s.as_str())),
                        ),
                    ),
                    (
                        "tracked_task_inputs",
                        JsonValue::array(
                            self.invalidation_summary
                                .tracked_task_inputs
                                .iter()
                                .map(|s| JsonValue::from(s.as_str())),
                        ),
                    ),
                    (
                        "tracked_env_vars",
                        JsonValue::array(
                            self.invalidation_summary
                                .tracked_env_vars
                                .iter()
                                .map(|s| JsonValue::from(s.as_str())),
                        ),
                    ),
                    (
                        "tracked_tools",
                        JsonValue::array(
                            self.invalidation_summary
                                .tracked_tools
                                .iter()
                                .map(|s| JsonValue::from(s.as_str())),
                        ),
                    ),
                    (
                        "fingerprint_sha256",
                        JsonValue::from(self.invalidation_summary.fingerprint_sha256.as_str()),
                    ),
                ]),
            ),
        ])
    }

    pub fn to_json_string(&self) -> String {
        self.to_json().to_json_string()
    }
}

/// Execute versioned project resolution & query (`project_query_v1`), enforcing:
/// - umbrella multi-target selection
/// - strict `dev_dependencies` isolation (primary package tests/examples ONLY, never transitive)
/// - optional edge activation driven by active features
/// - conflicting-path / conflicting-feature diagnostics
/// - `--locked` / `--offline` policy checks
/// - task DAG node/input/output summary and invalidation fingerprint
pub fn query_project_v1(opts: &ProjectQueryOptions) -> Result<ProjectQueryResult, String> {
    let lock_info = opts
        .lock_policy
        .verify_workspace_with_cache(&opts.path, |_, _| false)?;
    let (lockfile_present, lockfile_version) = match lock_info {
        Some((_, ver, _)) => (true, Some(ver)),
        None => (false, None),
    };

    let selection = select_packages(&opts.path, false, opts.member.as_deref())?;
    let primary_pkg = if selection.packages.len() == 1 {
        selection.packages[0].clone()
    } else if selection.packages.is_empty() {
        return Err("workspace has no member packages to query".into());
    } else {
        // When querying a multi-member umbrella without `-p`, pick the first default member
        // or require `-p <member>` if a specific target (`--bin`/`--example`) was requested.
        if opts.target != TargetSelection::Default {
            let names = selection
                .packages
                .iter()
                .map(|p| p.name.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            return Err(format!(
                "umbrella workspace has multiple members ({names}); select one with `member` for target {:?}",
                opts.target
            ));
        }
        selection.packages[0].clone()
    };

    let umbrella = selection.umbrella.as_ref();
    let (workspace_root, workspace_name, is_umbrella, workspace_members, default_members) =
        if let Some(umb) = umbrella {
            let members: Vec<String> = umb.members.iter().map(|m| m.name.clone()).collect();
            let defaults: Vec<String> = umb
                .default_member_indices
                .iter()
                .map(|&i| umb.members[i].name.clone())
                .collect();
            (
                umb.root_dir.clone(),
                umb.name.clone(),
                true,
                members,
                defaults,
            )
        } else {
            (
                primary_pkg.root_dir.clone(),
                Some(primary_pkg.name.clone()),
                false,
                vec![primary_pkg.name.clone()],
                Vec::new(),
            )
        };

    let (selected_entry, selected_target_name) = primary_pkg.resolve_target(&opts.target)?;
    let selected_target_kind = match &opts.target {
        TargetSelection::Default => "default",
        TargetSelection::DefaultBinary => "default_binary",
        TargetSelection::Bin(_) => "bin",
        TargetSelection::Example(_) => "example",
    }
    .to_owned();

    let include_dev =
        opts.include_dev_dependencies || matches!(opts.target, TargetSelection::Example(_));

    // Available named targets (bins + examples) on the selected package.
    let mut available_bins = primary_pkg.bins.clone();
    if let Some(bin_rel) = &primary_pkg.bin {
        available_bins
            .entry(primary_pkg.name.clone())
            .or_insert_with(|| bin_rel.clone());
    } else if primary_pkg.root_dir.join("src/main.fl").is_file() {
        available_bins
            .entry(primary_pkg.name.clone())
            .or_insert_with(|| PathBuf::from("src/main.fl"));
    }
    let available_examples = primary_pkg.examples.clone();

    // Feature-aware traversal with dev-dep isolation, optional edge activation,
    // cycle detection, and conflicting-path / conflicting-feature tracking.
    let mut visited_order: Vec<PathBuf> = Vec::new();
    let mut pkg_map: BTreeMap<PathBuf, ResolvedPackageQuery> = BTreeMap::new();
    let mut visiting_stack: Vec<(PathBuf, String)> = Vec::new();
    let mut providers_by_name: BTreeMap<String, Vec<(PathBuf, String, String)>> = BTreeMap::new();
    let mut requests_by_dir: BTreeMap<PathBuf, Vec<(Vec<String>, String)>> = BTreeMap::new();
    let mut conflicts: Vec<DependencyConflict> = Vec::new();

    let primary_features = compute_active_features(
        &primary_pkg,
        !opts.no_default_features,
        &opts.enabled_features,
    );

    let mut ctx = QueryResolveCtx {
        workspace_root: &workspace_root,
        umbrella,
        include_dev_for_primary: include_dev,
        visited_order: &mut visited_order,
        pkg_map: &mut pkg_map,
        visiting_stack: &mut visiting_stack,
        providers_by_name: &mut providers_by_name,
        requests_by_dir: &mut requests_by_dir,
    };

    resolve_query_package_recursive(
        &primary_pkg,
        &selected_entry,
        true,
        &primary_features,
        &[primary_pkg.name.clone()],
        &mut ctx,
    )?;

    // Detect conflicting-path & conflicting-feature diagnostics across the active closure.
    for (pkg_name, instances) in &providers_by_name {
        let mut distinct_dirs: BTreeMap<&PathBuf, (&str, &str)> = BTreeMap::new();
        for (dir, ver, chain) in instances {
            distinct_dirs
                .entry(dir)
                .or_insert((ver.as_str(), chain.as_str()));
        }
        if distinct_dirs.len() > 1 {
            let entries: Vec<(&PathBuf, (&str, &str))> = distinct_dirs.into_iter().collect();
            for i in 0..entries.len() {
                for j in (i + 1)..entries.len() {
                    let (dir_a, (ver_a, chain_a)) = entries[i];
                    let (dir_b, (ver_b, chain_b)) = entries[j];
                    let msg = format!(
                        "conflicting paths for package '{pkg_name}': {chain_a} resolves to '{}' (v{ver_a}), while {chain_b} resolves to '{}' (v{ver_b})",
                        dir_a.display(),
                        dir_b.display()
                    );
                    conflicts.push(DependencyConflict {
                        kind: "conflicting_path".to_owned(),
                        package: pkg_name.clone(),
                        path_a: chain_a.to_owned(),
                        detail_a: format!("{} (v{ver_a})", dir_a.display()),
                        path_b: chain_b.to_owned(),
                        detail_b: format!("{} (v{ver_b})", dir_b.display()),
                        message: msg,
                    });
                }
            }
        }
    }

    for (dir, reqs) in &requests_by_dir {
        if reqs.len() < 2 {
            continue;
        }
        let pkg_name = pkg_map
            .get(dir)
            .map(|p| p.name.clone())
            .unwrap_or_else(|| dir.display().to_string());
        let first = &reqs[0];
        for other in &reqs[1..] {
            if first.0 != other.0 {
                let fa = format!("[{}]", first.0.join(", "));
                let fb = format!("[{}]", other.0.join(", "));
                let msg = format!(
                    "conflicting feature requests for '{pkg_name}' ({}): {} requested features {fa}, while {} requested features {fb}",
                    dir.display(),
                    first.1,
                    other.1
                );
                conflicts.push(DependencyConflict {
                    kind: "conflicting_features".to_owned(),
                    package: pkg_name.clone(),
                    path_a: first.1.clone(),
                    detail_a: fa,
                    path_b: other.1.clone(),
                    detail_b: fb,
                    message: msg,
                });
            }
        }
    }

    if opts.strict_conflicts && !conflicts.is_empty() {
        let mut msg = format!(
            "project resolution failed with {} dependency conflict{}:\n",
            conflicts.len(),
            if conflicts.len() == 1 { "" } else { "s" }
        );
        for c in &conflicts {
            msg.push_str(&format!("  - {}\n", c.message));
        }
        return Err(msg);
    }

    let topo_order: Vec<String> = visited_order
        .iter()
        .filter_map(|d| pkg_map.get(d).map(|p| p.name.clone()))
        .collect();
    let mut packages: Vec<ResolvedPackageQuery> = pkg_map.into_values().collect();
    packages.sort_by(|a, b| {
        b.is_primary
            .cmp(&a.is_primary)
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.origin.cmp(&b.origin))
    });

    // Summarize task DAG & invalidation evidence.
    let task_summary = summarize_task_dag(opts.task_dag.as_ref());
    let invalidation_summary = compute_invalidation_summary(
        &workspace_root,
        &packages,
        opts.task_dag.as_ref(),
        &selected_target_name,
    );

    Ok(ProjectQueryResult {
        schema_version: PROJECT_QUERY_SCHEMA_VERSION,
        workspace_root,
        workspace_name,
        is_umbrella,
        workspace_members,
        default_members,
        selected_member: primary_pkg.name,
        selected_target_kind,
        selected_target_name,
        selected_entry,
        include_dev_dependencies: include_dev,
        available_bins,
        available_examples,
        lock_policy: opts.lock_policy,
        lockfile_present,
        lockfile_version,
        packages,
        topo_order,
        conflicts,
        task_summary,
        invalidation_summary,
    })
}

struct QueryResolveCtx<'a> {
    workspace_root: &'a Path,
    umbrella: Option<&'a LoadedUmbrella>,
    include_dev_for_primary: bool,
    visited_order: &'a mut Vec<PathBuf>,
    pkg_map: &'a mut BTreeMap<PathBuf, ResolvedPackageQuery>,
    visiting_stack: &'a mut Vec<(PathBuf, String)>,
    providers_by_name: &'a mut BTreeMap<String, Vec<(PathBuf, String, String)>>,
    requests_by_dir: &'a mut BTreeMap<PathBuf, Vec<(Vec<String>, String)>>,
}

fn compute_active_features(
    pkg: &PackageManifest,
    use_defaults: bool,
    requested: &[String],
) -> BTreeSet<String> {
    let mut active = BTreeSet::new();
    let mut queue: Vec<String> = Vec::new();
    if use_defaults {
        for f in &pkg.default_features {
            if active.insert(f.clone()) {
                queue.push(f.clone());
            }
        }
    }
    for f in requested {
        if active.insert(f.clone()) {
            queue.push(f.clone());
        }
    }
    while let Some(feat) = queue.pop() {
        if let Some(implies) = pkg.features.get(&feat) {
            for target in implies {
                if active.insert(target.clone()) {
                    queue.push(target.clone());
                }
                if let Some(dep_alias) = target.strip_prefix("dep:")
                    && active.insert(dep_alias.to_owned())
                {
                    queue.push(dep_alias.to_owned());
                }
            }
        }
    }
    active
}

fn optional_dep_enabled_by(
    pkg: &PackageManifest,
    active_features: &BTreeSet<String>,
    alias: &str,
) -> Option<String> {
    let dep_key = format!("dep:{alias}");
    if active_features.contains(&dep_key) {
        // Prefer naming the higher-level feature that activated `dep:<alias>`, if any.
        for (fname, items) in &pkg.features {
            if active_features.contains(fname)
                && (items.iter().any(|x| x == &dep_key || x == alias))
            {
                return Some(fname.clone());
            }
        }
        return Some(dep_key);
    }
    if active_features.contains(alias) {
        return Some(alias.to_owned());
    }
    None
}

fn resolve_local_dep_dir_for_query(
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
    Err(format!(
        "cannot locate dependency '{}' directory for '{}'",
        dep.alias, target_name
    ))
}

fn resolve_query_package_recursive(
    pkg: &PackageManifest,
    selected_entry: &Path,
    is_primary: bool,
    active_features: &BTreeSet<String>,
    chain: &[String],
    ctx: &mut QueryResolveCtx<'_>,
) -> Result<(), String> {
    let canon_dir = canonical_or_absolute(&pkg.root_dir);
    let chain_str = chain.join(" -> ");
    ctx.providers_by_name
        .entry(pkg.name.clone())
        .or_default()
        .push((canon_dir.clone(), pkg.version_display(), chain_str));

    if let Some(pos) = ctx.visiting_stack.iter().position(|(p, _)| *p == canon_dir) {
        let cycle = ctx.visiting_stack[pos..]
            .iter()
            .map(|(_, n)| n.as_str())
            .chain(std::iter::once(pkg.name.as_str()))
            .collect::<Vec<_>>()
            .join(" -> ");
        return Err(format!("cyclic package dependency detected: {cycle}"));
    }

    if ctx.pkg_map.contains_key(&canon_dir) {
        return Ok(());
    }

    ctx.visiting_stack
        .push((canon_dir.clone(), pkg.name.clone()));
    let mut dep_queries = Vec::new();

    // 1. Runtime dependencies (with optional edge activation!)
    for raw_dep in pkg.dependencies.values() {
        let dep = resolve_workspace_dep(raw_dep, ctx.umbrella)?;
        let activation = if dep.optional {
            match optional_dep_enabled_by(pkg, active_features, &dep.alias) {
                Some(by) => DependencyActivation::ActiveOptional { enabled_by: by },
                None => DependencyActivation::InactiveOptional,
            }
        } else {
            DependencyActivation::Required
        };

        let activated = activation.is_active();
        if dep.is_sysroot_std {
            dep_queries.push(ResolvedDepQuery {
                alias: dep.alias.clone(),
                package: "std".to_owned(),
                namespace: dep.namespace.clone().or_else(|| Some("lang.flurry".into())),
                source_kind: LockSourceKind::Sysroot,
                origin: "sysroot:std".to_owned(),
                resolved_path: None,
                is_dev: false,
                optional: dep.optional,
                activated,
                activation,
                version_req: dep.version_raw.clone(),
                requested_features: dep.features.clone(),
            });
            continue;
        }

        if !activated {
            let origin = dep
                .path
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| dep.package_name().to_owned());
            dep_queries.push(ResolvedDepQuery {
                alias: dep.alias.clone(),
                package: dep.package_name().to_owned(),
                namespace: dep.namespace.clone(),
                source_kind: LockSourceKind::LocalPath,
                origin,
                resolved_path: None,
                is_dev: false,
                optional: dep.optional,
                activated: false,
                activation,
                version_req: dep.version_raw.clone(),
                requested_features: dep.features.clone(),
            });
            continue;
        }

        let dep_dir = resolve_local_dep_dir_for_query(&pkg.root_dir, &dep, ctx.umbrella)?;
        let dep_canon = canonical_or_absolute(&dep_dir);
        let dep_manifest_path = dep_canon.join("package.fl");
        let dep_manifest = parse_package_manifest(&dep_manifest_path)?;
        validate_dep_version_for_query(pkg, &dep, &dep_manifest)?;

        let mut next_chain = chain.to_vec();
        next_chain.push(format!("{}({})", dep.alias, dep_manifest.name));
        let mut sorted_req_feats = dep.features.clone();
        sorted_req_feats.sort();
        ctx.requests_by_dir
            .entry(dep_canon.clone())
            .or_default()
            .push((sorted_req_feats, next_chain.join(" -> ")));

        let dep_features = compute_active_features(
            &dep_manifest,
            dep.default_features.unwrap_or(true),
            &dep.features,
        );
        let dep_entry = dep_manifest.entry_path();
        resolve_query_package_recursive(
            &dep_manifest,
            &dep_entry,
            false,
            &dep_features,
            &next_chain,
            ctx,
        )?;

        let source_kind = if ctx
            .umbrella
            .is_some_and(|u| u.find_member_by_dir(&dep_canon).is_some())
        {
            LockSourceKind::WorkspaceMember
        } else {
            LockSourceKind::LocalPath
        };
        let origin = relative_posix_path(ctx.workspace_root, &dep_canon);
        dep_queries.push(ResolvedDepQuery {
            alias: dep.alias.clone(),
            package: dep_manifest.name.clone(),
            namespace: dep_manifest.namespace.clone(),
            source_kind,
            origin,
            resolved_path: Some(dep_canon),
            is_dev: false,
            optional: dep.optional,
            activated: true,
            activation,
            version_req: dep.version_raw.clone(),
            requested_features: dep.features.clone(),
        });
    }

    // 2. Development dependencies (STRICTLY isolated to primary package ONLY!)
    for raw_dep in pkg.dev_dependencies.values() {
        let dep = resolve_workspace_dep(raw_dep, ctx.umbrella)?;
        let activation = if !is_primary {
            DependencyActivation::TransitiveDevIsolated
        } else if !ctx.include_dev_for_primary {
            DependencyActivation::PrimaryDevSkipped
        } else if dep.optional {
            match optional_dep_enabled_by(pkg, active_features, &dep.alias) {
                Some(by) => DependencyActivation::ActiveOptional { enabled_by: by },
                None => DependencyActivation::InactiveOptional,
            }
        } else {
            DependencyActivation::PrimaryDevActive
        };
        let activated = activation.is_active();

        if dep.is_sysroot_std {
            dep_queries.push(ResolvedDepQuery {
                alias: dep.alias.clone(),
                package: "std".to_owned(),
                namespace: dep.namespace.clone().or_else(|| Some("lang.flurry".into())),
                source_kind: LockSourceKind::Sysroot,
                origin: "sysroot:std".to_owned(),
                resolved_path: None,
                is_dev: true,
                optional: dep.optional,
                activated,
                activation,
                version_req: dep.version_raw.clone(),
                requested_features: dep.features.clone(),
            });
            continue;
        }

        if !activated {
            let origin = dep
                .path
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| dep.package_name().to_owned());
            dep_queries.push(ResolvedDepQuery {
                alias: dep.alias.clone(),
                package: dep.package_name().to_owned(),
                namespace: dep.namespace.clone(),
                source_kind: LockSourceKind::LocalPath,
                origin,
                resolved_path: None,
                is_dev: true,
                optional: dep.optional,
                activated: false,
                activation,
                version_req: dep.version_raw.clone(),
                requested_features: dep.features.clone(),
            });
            continue;
        }

        let dep_dir = resolve_local_dep_dir_for_query(&pkg.root_dir, &dep, ctx.umbrella)?;
        let dep_canon = canonical_or_absolute(&dep_dir);
        let dep_manifest_path = dep_canon.join("package.fl");
        let dep_manifest = parse_package_manifest(&dep_manifest_path)?;
        validate_dep_version_for_query(pkg, &dep, &dep_manifest)?;

        let mut next_chain = chain.to_vec();
        next_chain.push(format!("{}[dev]({})", dep.alias, dep_manifest.name));
        let dep_features = compute_active_features(
            &dep_manifest,
            dep.default_features.unwrap_or(true),
            &dep.features,
        );
        let dep_entry = dep_manifest.entry_path();
        resolve_query_package_recursive(
            &dep_manifest,
            &dep_entry,
            false,
            &dep_features,
            &next_chain,
            ctx,
        )?;

        let source_kind = if ctx
            .umbrella
            .is_some_and(|u| u.find_member_by_dir(&dep_canon).is_some())
        {
            LockSourceKind::WorkspaceMember
        } else {
            LockSourceKind::LocalPath
        };
        let origin = relative_posix_path(ctx.workspace_root, &dep_canon);
        dep_queries.push(ResolvedDepQuery {
            alias: dep.alias.clone(),
            package: dep_manifest.name.clone(),
            namespace: dep_manifest.namespace.clone(),
            source_kind,
            origin,
            resolved_path: Some(dep_canon),
            is_dev: true,
            optional: dep.optional,
            activated: true,
            activation,
            version_req: dep.version_raw.clone(),
            requested_features: dep.features.clone(),
        });
    }

    let source_kind = if ctx
        .umbrella
        .is_some_and(|u| u.find_member_by_dir(&canon_dir).is_some())
    {
        LockSourceKind::WorkspaceMember
    } else {
        LockSourceKind::LocalPath
    };
    let origin = relative_posix_path(ctx.workspace_root, &canon_dir);

    ctx.pkg_map.insert(
        canon_dir.clone(),
        ResolvedPackageQuery {
            name: pkg.name.clone(),
            namespace: pkg.namespace.clone(),
            version: pkg.version_display(),
            source_kind,
            origin,
            root_dir: canon_dir.clone(),
            manifest_path: pkg.manifest_path.clone(),
            entry: selected_entry.to_path_buf(),
            is_primary,
            active_features: active_features.iter().cloned().collect(),
            dependencies: dep_queries,
        },
    );
    ctx.visiting_stack.pop();
    ctx.visited_order.push(canon_dir);
    Ok(())
}

fn validate_dep_version_for_query(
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

fn summarize_task_dag(dag: Option<&TaskDag>) -> TaskDagQuerySummary {
    let Some(dag) = dag else {
        return TaskDagQuerySummary {
            nodes: Vec::new(),
            topo_order: Vec::new(),
            validation_ok: true,
            validation_error: None,
        };
    };
    let nodes: Vec<TaskNodeQuery> = dag
        .tasks
        .iter()
        .map(|t| TaskNodeQuery {
            id: t.id.0.clone(),
            kind: t.kind.kind_name(),
            owner_package: t.owner_package.clone(),
            target_triple: t.target_triple.clone(),
            depends_on: t.depends_on.iter().map(|d| d.0.clone()).collect(),
            inputs: t.declared_inputs.clone(),
            outputs: t.all_output_paths(),
            action_kind: t.action.action_kind_name().to_owned(),
        })
        .collect();
    match dag.validate() {
        Ok(order) => TaskDagQuerySummary {
            nodes,
            topo_order: order.into_iter().map(|id| id.0).collect(),
            validation_ok: true,
            validation_error: None,
        },
        Err(err) => TaskDagQuerySummary {
            nodes,
            topo_order: Vec::new(),
            validation_ok: false,
            validation_error: Some(err.to_string()),
        },
    }
}

fn compute_invalidation_summary(
    workspace_root: &Path,
    packages: &[ResolvedPackageQuery],
    dag: Option<&TaskDag>,
    selected_target_name: &str,
) -> InvalidationSummary {
    let mut manifests = BTreeSet::new();
    let mut source_roots = BTreeSet::new();
    let mut task_inputs = BTreeSet::new();
    let mut env_vars = BTreeSet::new();
    let mut tools = BTreeSet::new();

    for pkg in packages {
        manifests.insert(relative_posix_path(workspace_root, &pkg.manifest_path));
        source_roots.insert(relative_posix_path(workspace_root, &pkg.root_dir));
    }
    if let Some(d) = dag {
        for task in &d.tasks {
            for inp in &task.declared_inputs {
                task_inputs.insert(inp.clone());
            }
            for env in &task.tracked_env_vars {
                env_vars.insert(env.clone());
            }
            for (tool, stamp) in &task.tool_stamps {
                tools.insert(format!("{tool}={stamp}"));
            }
        }
    }

    let mut hasher = Sha256::new();
    hasher.update(b"luna-project-query-v1\0");
    hasher.update_str(selected_target_name);
    for pkg in packages {
        hasher.update_str(&pkg.name);
        hasher.update_str(&pkg.version);
        hasher.update_str(&pkg.origin);
        for f in &pkg.active_features {
            hasher.update_str(f);
        }
    }
    for m in &manifests {
        hasher.update_str(m);
    }
    for ti in &task_inputs {
        hasher.update_str(ti);
    }
    for ev in &env_vars {
        hasher.update_str(ev);
    }
    for tl in &tools {
        hasher.update_str(tl);
    }
    let digest = hasher.finalize();
    let hex = {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut s = String::with_capacity(64);
        for b in digest {
            s.push(HEX[(b >> 4) as usize] as char);
            s.push(HEX[(b & 0x0f) as usize] as char);
        }
        s
    };

    InvalidationSummary {
        tracked_manifests: manifests.into_iter().collect(),
        tracked_source_roots: source_roots.into_iter().collect(),
        tracked_task_inputs: task_inputs.into_iter().collect(),
        tracked_env_vars: env_vars.into_iter().collect(),
        tracked_tools: tools.into_iter().collect(),
        fingerprint_sha256: format!("sha256:{hex}"),
    }
}

/// Enforce lock/offline policy for `workspace_path` and execute `dag` via [`task_runner`].
pub fn execute_project_tasks(
    workspace_path: &Path,
    lock_policy: LockPolicy,
    dag: &TaskDag,
    cfg: &TaskExecutionConfig,
) -> Result<DagExecutionReport, String> {
    lock_policy.verify_workspace_with_cache(workspace_path, |_, _| false)?;
    task_runner::execute_task_dag(dag, cfg).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch_dir(label: &str) -> PathBuf {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "luna-pkg-ops-{label}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn init_add_tree_lock_and_metadata_work_end_to_end() {
        let dir = scratch_dir("ops-e2e");
        let core_dir = dir.join("core");
        let app_dir = dir.join("app");

        init_package(&InitOptions {
            dir: core_dir.clone(),
            kind: InitKind::Lib,
            name: Some("core".into()),
            namespace: Some("demo".into()),
            create_dir: true,
        })
        .unwrap();

        init_package(&InitOptions {
            dir: app_dir.clone(),
            kind: InitKind::Bin,
            name: Some("app".into()),
            namespace: Some("demo".into()),
            create_dir: true,
        })
        .unwrap();

        // Add `core` to `app`.
        add_dependency(&AddOptions {
            spec: core_dir.to_str().unwrap().to_owned(),
            alias: None,
            dev: false,
            manifest_path: Some(app_dir.join("package.fl")),
            version: None,
        })
        .unwrap();

        // Adding `app` back to `core` must reject the cycle!
        let cycle_err = add_dependency(&AddOptions {
            spec: app_dir.to_str().unwrap().to_owned(),
            alias: None,
            dev: false,
            manifest_path: Some(core_dir.join("package.fl")),
            version: None,
        })
        .unwrap_err();
        assert!(
            cycle_err.contains("cyclic"),
            "unexpected error: {cycle_err}"
        );

        // Tree output includes app and core with versions.
        let tree = render_tree(&TreeOptions {
            path: Some(app_dir.clone()),
            workspace: false,
            member: None,
            depth: None,
            duplicates: false,
        })
        .unwrap();
        assert!(tree.contains("app v0.1.0"), "{tree}");
        assert!(tree.contains("core v0.1.0"), "{tree}");

        // Lock generate & check.
        run_lock(&LockOptions {
            path: Some(app_dir.clone()),
            check: false,
        })
        .unwrap();
        run_lock(&LockOptions {
            path: Some(app_dir.clone()),
            check: true,
        })
        .unwrap();

        // Metadata JSON output.
        let meta = render_metadata(&MetadataOptions {
            path: Some(app_dir.clone()),
            format: MetadataFormat::Json,
        })
        .unwrap();
        assert!(meta.contains("\"format_version\": 1"), "{meta}");
        assert!(meta.contains("\"name\": \"app\""), "{meta}");
        assert!(meta.contains("\"name\": \"core\""), "{meta}");

        let _ = fs::remove_dir_all(&dir);
    }
}
