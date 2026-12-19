//! Source package descriptors, deterministic `.fl` discovery, and layered sysroot DAG rules.

use std::path::{Path, PathBuf};

pub use pkg_manifest::SourcePackage;

/// Discover all `.fl` source files and subdirectories under `root`, excluding canonicalized
/// `exclusions` paths. A filename such as `lib.fl` alone never creates a package boundary.
pub(crate) fn discover_sources_excluding(
    root: &Path,
    exclusions: &[PathBuf],
) -> Result<(Vec<PathBuf>, Vec<PathBuf>), String> {
    fn visit(
        root: &Path,
        relative: &Path,
        exclusions: &[PathBuf],
        files: &mut Vec<PathBuf>,
        directories: &mut Vec<PathBuf>,
    ) -> Result<(), String> {
        let directory = root.join(relative);
        let mut entries = std::fs::read_dir(&directory)
            .map_err(|e| format!("cannot scan '{}': {e}", directory.display()))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            let kind = entry.file_type().map_err(|e| e.to_string())?;
            let path = relative.join(entry.file_name());
            if !exclusions.is_empty() {
                let absolute = std::fs::canonicalize(entry.path()).map_err(|e| {
                    format!("cannot resolve source '{}': {e}", entry.path().display())
                })?;
                if exclusions.contains(&absolute) {
                    continue;
                }
            }
            if kind.is_symlink() {
                return Err(format!(
                    "source discovery does not yet support symlink entry '{}'",
                    root.join(&path).display()
                ));
            }
            if kind.is_dir() {
                directories.push(path.clone());
                visit(root, &path, exclusions, files, directories)?;
            } else if kind.is_file() && path.extension().is_some_and(|ext| ext == "fl") {
                files.push(path);
            }
        }
        Ok(())
    }
    let mut files = Vec::new();
    let mut directories = Vec::new();
    visit(
        root,
        Path::new(""),
        exclusions,
        &mut files,
        &mut directories,
    )?;
    Ok((files, directories))
}

/// Enforce the strictly acyclic layered sysroot dependency DAG:
/// `attrs` <- `verification` <- `builtin` <- `meta` <- `build` <- `std`.
///
/// Each sysroot package may only depend on strictly lower layers, eliminating
/// the historical `{builtin, meta, attrs}` circular SCC. Non-sysroot
/// (user/ecosystem) packages may depend on any sysroot package.
pub(crate) fn sysroot_package_may_depend_on(requester_name: &str, provider_name: &str) -> bool {
    if requester_name == provider_name {
        return false;
    }
    match requester_name {
        "attrs" => false,
        "verification" => matches!(provider_name, "attrs"),
        "builtin" => matches!(provider_name, "attrs" | "verification"),
        "meta" => matches!(provider_name, "attrs" | "verification" | "builtin"),
        "build" => matches!(provider_name, "attrs" | "verification" | "builtin" | "meta"),
        "std" => matches!(
            provider_name,
            "attrs" | "verification" | "builtin" | "meta" | "build"
        ),
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::sysroot_package_may_depend_on;

    #[test]
    fn sysroot_dag_is_strictly_acyclic_layered_topology() {
        let layers = ["attrs", "verification", "builtin", "meta", "build", "std"];
        for (req_idx, req) in layers.iter().enumerate() {
            for (prov_idx, prov) in layers.iter().enumerate() {
                assert_eq!(
                    sysroot_package_may_depend_on(req, prov),
                    prov_idx < req_idx,
                    "expected {req} -> {prov} allowed={}",
                    prov_idx < req_idx
                );
                // Strictly antisymmetric: no 2-cycle is ever permitted.
                if sysroot_package_may_depend_on(req, prov) {
                    assert!(
                        !sysroot_package_may_depend_on(prov, req),
                        "cycle detected between {req} and {prov}"
                    );
                }
            }
        }
        // Non-sysroot packages may depend on any sysroot package.
        for prov in layers {
            assert!(sysroot_package_may_depend_on("app", prov));
        }
    }
}
