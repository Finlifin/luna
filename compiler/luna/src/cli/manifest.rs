//! Package manifest (`package.fl`) AST discovery and dependency graph loading
//! delegated to [`crate::pkg::manifest`].
use crate::packages::SourcePackage;
use crate::pkg::manifest::{self, ResolveOptions};
use std::path::Path;

#[allow(dead_code)]
#[derive(Debug, Clone)]
pub(super) struct DiscoveredPackageGraph {
    pub(super) packages: Vec<SourcePackage>,
    pub(super) dependencies: Vec<(u32, String, u32)>,
    pub(super) primary: u32,
    pub(super) input_was_directory: bool,
}

#[allow(dead_code)]
pub(super) fn resolve_package_graph_for_input(
    input: &Path,
) -> Result<Option<DiscoveredPackageGraph>, String> {
    let Some(graph) = manifest::resolve_graph_for_input(input, &ResolveOptions::default())? else {
        return Ok(None);
    };
    if !graph.input_was_directory && graph.dependencies.is_empty() {
        return Ok(None);
    }
    Ok(Some(DiscoveredPackageGraph {
        packages: graph.packages,
        dependencies: graph.dependencies,
        primary: graph.primary,
        input_was_directory: graph.input_was_directory,
    }))
}

#[cfg(test)]
fn parse_manifest(manifest_path: &Path) -> Result<manifest::PackageManifest, String> {
    manifest::parse_package_manifest(manifest_path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pkg::manifest::IMPLICIT_BUILTIN_PACKAGES;
    use std::fs;
    use std::path::PathBuf;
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
        let non_std: Vec<_> = parsed
            .dependencies
            .values()
            .filter(|d| !d.is_sysroot_std)
            .collect();
        assert_eq!(non_std.len(), 1);
        assert_eq!(non_std[0].alias, "wire");
        assert_eq!(non_std[0].path, Some(PathBuf::from("../wire")));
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
