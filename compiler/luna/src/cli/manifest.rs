//! Package manifest (`package.fl`) AST discovery and dependency graph loading
//! for `luna check`.
use crate::packages::SourcePackage;
use interface::{CompilerConfig, CompilerInstance, Session};
use parse::ast::{Ast, NodeIndex, NodeKind};
use parse::parser::Parser;
use rustc_span::source_map::SourceMap;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

const IMPLICIT_BUILTIN_PACKAGES: &[&str] = &["builtin", "meta", "build", "attrs", "verification"];

const EXPLICIT_SYSROOT_PACKAGES: &[&str] = &["std"];

#[derive(Debug, Clone)]
pub(super) struct DiscoveredPackageGraph {
    pub(super) packages: Vec<SourcePackage>,
    pub(super) dependencies: Vec<(u32, String, u32)>,
    pub(super) primary: u32,
    pub(super) input_was_directory: bool,
}

#[derive(Debug, Clone)]
struct ParsedManifest {
    name: String,
    entry: PathBuf,
    dependencies: Vec<ManifestDep>,
}

#[derive(Debug, Clone)]
struct ManifestDep {
    name: String,
    path: Option<PathBuf>,
}

pub(super) fn resolve_package_graph_for_input(
    input: &Path,
) -> Result<Option<DiscoveredPackageGraph>, String> {
    let input_was_directory = input.is_dir();
    let Some((manifest_path, root_manifest)) = locate_enclosing_manifest(input)? else {
        return Ok(None);
    };
    if !input_was_directory && root_manifest.dependencies.is_empty() {
        return Ok(None);
    }

    let mut packages = Vec::new();
    let mut dependencies = Vec::new();
    let mut visited: BTreeMap<PathBuf, u32> = BTreeMap::new();
    let mut visiting: BTreeSet<PathBuf> = BTreeSet::new();

    let primary = register_manifest_package(
        &manifest_path,
        Some(root_manifest),
        &mut packages,
        &mut dependencies,
        &mut visited,
        &mut visiting,
    )?;

    Ok(Some(DiscoveredPackageGraph {
        packages,
        dependencies,
        primary,
        input_was_directory,
    }))
}

fn locate_enclosing_manifest(input: &Path) -> Result<Option<(PathBuf, ParsedManifest)>, String> {
    if input.is_dir() {
        let candidate = input.join("package.fl");
        if candidate.is_file() {
            let parsed = parse_manifest(&candidate)?;
            return Ok(Some((candidate, parsed)));
        }
        return Ok(None);
    }

    if input
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name == "package.fl")
    {
        return Ok(None);
    }

    let canonical_input = canonical_or_absolute(input);
    let mut dir = input.parent();
    for _ in 0..3 {
        let Some(current) = dir else {
            break;
        };
        let candidate = current.join("package.fl");
        if candidate.is_file() {
            let parsed = parse_manifest(&candidate)?;
            let declared_entry = current.join(&parsed.entry);
            if canonical_or_absolute(&declared_entry) == canonical_input {
                return Ok(Some((candidate, parsed)));
            }
            // Stop at the nearest package boundary if its entry is a different file.
            return Ok(None);
        }
        dir = current.parent();
    }
    Ok(None)
}

fn register_manifest_package(
    manifest_path: &Path,
    preparsed: Option<ParsedManifest>,
    packages: &mut Vec<SourcePackage>,
    dependencies: &mut Vec<(u32, String, u32)>,
    visited: &mut BTreeMap<PathBuf, u32>,
    visiting: &mut BTreeSet<PathBuf>,
) -> Result<u32, String> {
    let key = canonical_or_absolute(manifest_path);
    if let Some(&existing) = visited.get(&key) {
        return Ok(existing);
    }
    if !visiting.insert(key.clone()) {
        return Err(format!(
            "cyclic package.fl dependency involving '{}'",
            manifest_path.display()
        ));
    }

    let parsed = match preparsed {
        Some(parsed) => parsed,
        None => parse_manifest(manifest_path)?,
    };
    let manifest_dir = manifest_path
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let entry_path = manifest_dir.join(&parsed.entry);
    if !entry_path.is_file() {
        return Err(format!(
            "package '{}' entry '{}' does not exist (from '{}')",
            parsed.name,
            entry_path.display(),
            manifest_path.display()
        ));
    }

    let res_id = packages.len() as u32;
    let identity = res_id as u64;
    packages.push(SourcePackage {
        resolution_id: res_id,
        identity,
        name: parsed.name.clone(),
        entry: entry_path,
    });
    visited.insert(key.clone(), res_id);

    for dep in &parsed.dependencies {
        if EXPLICIT_SYSROOT_PACKAGES.contains(&dep.name.as_str()) {
            continue;
        }
        let dep_dir = resolve_dependency_dir(manifest_dir, dep)?;
        let dep_manifest = dep_dir.join("package.fl");
        let dep_res_id = if dep_manifest.is_file() {
            register_manifest_package(
                &dep_manifest,
                None,
                packages,
                dependencies,
                visited,
                visiting,
            )?
        } else {
            let fallback_entry = dep_dir.join("src").join("lib.fl");
            if !fallback_entry.is_file() {
                return Err(format!(
                    "dependency '{}' of package '{}' not found at '{}'",
                    dep.name,
                    parsed.name,
                    dep_dir.display()
                ));
            }
            let dep_key = canonical_or_absolute(&fallback_entry);
            if let Some(&existing) = visited.get(&dep_key) {
                existing
            } else {
                let id = packages.len() as u32;
                packages.push(SourcePackage {
                    resolution_id: id,
                    identity: id as u64,
                    name: dep.name.clone(),
                    entry: fallback_entry,
                });
                visited.insert(dep_key, id);
                id
            }
        };
        if !dependencies
            .iter()
            .any(|(req, alias, _)| *req == res_id && alias == &dep.name)
        {
            dependencies.push((res_id, dep.name.clone(), dep_res_id));
        }
    }

    visiting.remove(&key);
    Ok(res_id)
}

fn resolve_dependency_dir(manifest_dir: &Path, dep: &ManifestDep) -> Result<PathBuf, String> {
    if let Some(rel) = &dep.path {
        let candidate = manifest_dir.join(rel);
        if candidate.is_dir() {
            return Ok(candidate);
        }
    }
    if let Some(parent) = manifest_dir.parent() {
        let sibling = parent.join(&dep.name);
        if sibling.is_dir() {
            return Ok(sibling);
        }
    }
    let fallback = dep
        .path
        .as_ref()
        .map(|rel| manifest_dir.join(rel))
        .unwrap_or_else(|| manifest_dir.join("..").join(&dep.name));
    Err(format!(
        "cannot locate dependency '{}' directory (checked '{}')",
        dep.name,
        fallback.display()
    ))
}

fn canonical_or_absolute(path: &Path) -> PathBuf {
    if let Ok(canon) = std::fs::canonicalize(path) {
        return canon;
    }
    if path.is_absolute() {
        path.to_path_buf()
    } else if let Ok(cwd) = std::env::current_dir() {
        cwd.join(path)
    } else {
        path.to_path_buf()
    }
}

fn parse_manifest(manifest_path: &Path) -> Result<ParsedManifest, String> {
    let cwd = std::env::current_dir()
        .map_err(|err| format!("cannot determine current directory: {err}"))?;
    let sess = Session::new(CompilerConfig::new("package_manifest", cwd));
    let source_file = sess.source_map.load_file(manifest_path).map_err(|err| {
        format!(
            "cannot read package manifest '{}': {err}",
            manifest_path.display()
        )
    })?;
    let instance = CompilerInstance::new(&sess);
    let mut macro_budget = macro_expander::MacroBudget::default();
    let (expanded, lex_errors) =
        macro_expander::expand_source_file(&sess.source_map, &source_file, &mut macro_budget)
            .map_err(|err| {
                format!(
                    "failed to lex package manifest '{}': {}",
                    manifest_path.display(),
                    err.message
                )
            })?;
    if !lex_errors.is_empty() {
        return Err(format!(
            "lexical error in package manifest '{}'",
            manifest_path.display()
        ));
    }
    let mut parser = Parser::new(
        &sess.source_map,
        expanded.tokens,
        expanded.symbols,
        expanded.start_pos,
    );
    parser.parse(&instance.diag_ctx);
    if instance.diag_ctx.has_errors() {
        return Err(format!(
            "syntax error in package manifest '{}'",
            manifest_path.display()
        ));
    }
    let ast = parser.finalize();

    let consts = collect_top_level_consts(&ast, &sess.source_map);
    let Some(&package_node) = consts.get("PACKAGE") else {
        return Err(format!(
            "package manifest '{}' must define `pub const PACKAGE = {{ ... }}`",
            manifest_path.display()
        ));
    };
    let package_object = resolve_expr_ref(&ast, &sess.source_map, &consts, package_node, 0);
    if ast.get_node_kind(package_object) != Some(NodeKind::Object) {
        return Err(format!(
            "package manifest '{}' `PACKAGE` must be an object literal",
            manifest_path.display()
        ));
    }
    if object_property(&ast, &sess.source_map, &consts, package_object, "tier").is_some() {
        return Err(format!(
            "package manifest '{}' must not specify `tier`",
            manifest_path.display()
        ));
    }

    let default_name = manifest_path
        .parent()
        .and_then(|dir| dir.file_name())
        .and_then(|name| name.to_str())
        .unwrap_or("package")
        .to_string();

    let name = object_property(&ast, &sess.source_map, &consts, package_object, "name")
        .and_then(|val| eval_string(&ast, &sess.source_map, &consts, val, 0))
        .unwrap_or(default_name);

    let entry = object_property(&ast, &sess.source_map, &consts, package_object, "entry")
        .and_then(|val| eval_string(&ast, &sess.source_map, &consts, val, 0))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("src/lib.fl"));

    let mut deps = Vec::new();
    let mut seen = BTreeSet::new();
    if let Some(node) = object_property(
        &ast,
        &sess.source_map,
        &consts,
        package_object,
        "dependencies",
    ) {
        collect_dependency_object(
            manifest_path,
            &ast,
            &sess.source_map,
            &consts,
            node,
            &mut deps,
            &mut seen,
        )?;
    }

    Ok(ParsedManifest {
        name,
        entry,
        dependencies: deps,
    })
}

fn multi_children(ast: &Ast, node: NodeIndex) -> &[NodeIndex] {
    let slots = ast.get_children(node);
    slots
        .first()
        .and_then(|&head| ast.get_multi_child_slice(head))
        .unwrap_or(&[])
}

fn collect_top_level_consts(ast: &Ast, source_map: &SourceMap) -> BTreeMap<String, NodeIndex> {
    let mut consts = BTreeMap::new();
    let root_items = multi_children(ast, ast.root);
    for &item in root_items {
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
    if depth >= 16 {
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

fn eval_string(
    ast: &Ast,
    source_map: &SourceMap,
    consts: &BTreeMap<String, NodeIndex>,
    node: NodeIndex,
    depth: usize,
) -> Option<String> {
    let node = resolve_expr_ref(ast, source_map, consts, node, depth);
    if ast.get_node_kind(node) != Some(NodeKind::Str) {
        return None;
    }
    let raw = ast.source_content(node, source_map)?;
    unquote_flurry_string(&raw)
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
                '\\' => out.push('\\'),
                '"' => out.push('"'),
                other => out.push(other),
            }
        } else {
            out.push(ch);
        }
    }
    Some(out)
}

fn object_property(
    ast: &Ast,
    source_map: &SourceMap,
    consts: &BTreeMap<String, NodeIndex>,
    node: NodeIndex,
    key: &str,
) -> Option<NodeIndex> {
    let node = resolve_expr_ref(ast, source_map, consts, node, 0);
    if ast.get_node_kind(node) != Some(NodeKind::Object) {
        return None;
    }
    for &prop in multi_children(ast, node) {
        if ast.get_node_kind(prop) == Some(NodeKind::Property) {
            let children = ast.get_children(prop);
            if children.len() >= 2
                && ident_text(ast, source_map, children[0]).as_deref() == Some(key)
            {
                return Some(children[1]);
            }
        }
    }
    None
}

fn collect_dependency_object(
    manifest_path: &Path,
    ast: &Ast,
    source_map: &SourceMap,
    consts: &BTreeMap<String, NodeIndex>,
    node: NodeIndex,
    out: &mut Vec<ManifestDep>,
    seen: &mut BTreeSet<String>,
) -> Result<(), String> {
    let node = resolve_expr_ref(ast, source_map, consts, node, 0);
    if ast.get_node_kind(node) != Some(NodeKind::Object) {
        return Err(format!(
            "package manifest '{}' `dependencies` must be an object literal",
            manifest_path.display()
        ));
    }
    for &prop in multi_children(ast, node) {
        if ast.get_node_kind(prop) != Some(NodeKind::Property) {
            continue;
        }
        let children = ast.get_children(prop);
        if children.len() < 2 {
            continue;
        }
        let Some(name) = ident_text(ast, source_map, children[0]) else {
            continue;
        };
        if IMPLICIT_BUILTIN_PACKAGES.contains(&name.as_str()) {
            return Err(format!(
                "package manifest '{}' must not declare implicit built-in dependency '{}' (only `std` is declared explicitly)",
                manifest_path.display(),
                name
            ));
        }
        let value = resolve_expr_ref(ast, source_map, consts, children[1], 0);
        if ast.get_node_kind(value) != Some(NodeKind::Object) {
            return Err(format!(
                "package manifest '{}' dependency '{}' must be an object literal",
                manifest_path.display(),
                name
            ));
        }
        if object_property(ast, source_map, consts, value, "tier").is_some() {
            return Err(format!(
                "package manifest '{}' dependency '{}' must not specify `tier`",
                manifest_path.display(),
                name
            ));
        }
        if EXPLICIT_SYSROOT_PACKAGES.contains(&name.as_str()) {
            continue;
        }
        let path = object_property(ast, source_map, consts, value, "path")
            .and_then(|v| eval_string(ast, source_map, consts, v, 0))
            .map(PathBuf::from);
        if seen.insert(name.clone()) {
            out.push(ManifestDep { name, path });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_manifest(name: &str, content: &str) -> (PathBuf, PathBuf) {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "luna-manifest-{name}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("package.fl");
        fs::write(&path, content).unwrap();
        (dir, path)
    }

    #[test]
    fn parses_canonical_package_manifest_with_std_and_path_deps() {
        let (dir, path) = temp_manifest(
            "canonical",
            r#"
pub const PACKAGE = {
    namespace: "lang.flurry",
    name: "http",
    version: "0.1.0",
    entry: "src/lib.fl",
    implicit_prelude: false,
    description: "HTTP protocols",
    dependencies: {
        std: {
            namespace: "lang.flurry",
        },
        wire: {
            namespace: "lang.flurry",
            version: "0.1.0",
            path: "../wire",
        },
    },
}
"#,
        );
        let parsed = parse_manifest(&path).expect("canonical manifest must parse");
        assert_eq!(parsed.name, "http");
        assert_eq!(parsed.entry, PathBuf::from("src/lib.fl"));
        assert_eq!(parsed.dependencies.len(), 1);
        assert_eq!(parsed.dependencies[0].name, "wire");
        assert_eq!(parsed.dependencies[0].path, Some(PathBuf::from("../wire")));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn parses_empty_dependencies_object() {
        let (dir, path) = temp_manifest(
            "empty-deps",
            r#"
pub const PACKAGE = {
    namespace: "lang.flurry",
    name: "color",
    version: "0.1.0",
    entry: "src/lib.fl",
    implicit_prelude: false,
    description: "Color protocols",
    dependencies: {},
}
"#,
        );
        let parsed = parse_manifest(&path).expect("empty dependencies must parse");
        assert_eq!(parsed.name, "color");
        assert!(parsed.dependencies.is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_tier_and_implicit_builtin_dependencies() {
        let (dir1, path1) = temp_manifest(
            "reject-tier",
            r#"
pub const PACKAGE = {
    namespace: "lang.flurry",
    name: "demo",
    version: "0.1.0",
    tier: .tier2_protocol,
    entry: "src/lib.fl",
    dependencies: {},
}
"#,
        );
        let err1 = parse_manifest(&path1).unwrap_err();
        assert!(err1.contains("tier"), "unexpected error: {err1}");
        let _ = fs::remove_dir_all(&dir1);

        let (dir2, path2) = temp_manifest(
            "reject-dep-tier",
            r#"
pub const PACKAGE = {
    namespace: "lang.flurry",
    name: "demo",
    version: "0.1.0",
    entry: "src/lib.fl",
    dependencies: {
        std: {
            namespace: "lang.flurry",
            tier: .tier1_builtin,
        },
    },
}
"#,
        );
        let err2 = parse_manifest(&path2).unwrap_err();
        assert!(err2.contains("tier"), "unexpected error: {err2}");
        let _ = fs::remove_dir_all(&dir2);

        for implicit in IMPLICIT_BUILTIN_PACKAGES {
            let (dir3, path3) = temp_manifest(
                implicit,
                &format!(
                    r#"
pub const PACKAGE = {{
    namespace: "lang.flurry",
    name: "demo",
    version: "0.1.0",
    entry: "src/lib.fl",
    dependencies: {{
        {implicit}: {{
            namespace: "lang.flurry",
        }},
    }},
}}
"#
                ),
            );
            let err3 = parse_manifest(&path3).unwrap_err();
            assert!(
                err3.contains("implicit built-in"),
                "expected implicit builtin rejection for {implicit}, got: {err3}"
            );
            let _ = fs::remove_dir_all(&dir3);
        }
    }

    #[test]
    fn rejects_legacy_manifest_without_package_const() {
        let (dir, path) = temp_manifest(
            "reject-legacy",
            r#"
pub const MANIFEST = {
    name: "legacy",
    entry: "src/lib.fl",
}
"#,
        );
        let err = parse_manifest(&path).unwrap_err();
        assert!(err.contains("PACKAGE"), "unexpected error: {err}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn all_ecosystem_package_manifests_conform_to_canonical_contract() {
        let workspace_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .to_path_buf();
        let ecosystem_dir = workspace_root.join("ecosystem");
        let mut count = 0usize;
        for entry in fs::read_dir(&ecosystem_dir).expect("read ecosystem/") {
            let entry = entry.unwrap();
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let manifest_path = path.join("package.fl");
            assert!(
                manifest_path.is_file(),
                "missing package.fl in {}",
                path.display()
            );
            let parsed = parse_manifest(&manifest_path)
                .unwrap_or_else(|err| panic!("failed to parse {}: {err}", manifest_path.display()));
            assert_eq!(
                parsed.name,
                path.file_name().unwrap().to_str().unwrap(),
                "package name mismatch in {}",
                manifest_path.display()
            );
            assert_eq!(parsed.entry, PathBuf::from("src/lib.fl"));
            count += 1;
        }
        assert_eq!(count, 27, "expected all 27 ecosystem packages");
    }
}
