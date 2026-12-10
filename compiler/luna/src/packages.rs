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

/// Enforce the layered sysroot dependency DAG instead of an all-to-all $K_6$ graph:
/// `{builtin, meta, attrs}` core SCC <- `build` <- `std` <- `verification`.
///
/// Non-sysroot (user/ecosystem) packages may depend on any sysroot package.
pub(crate) fn sysroot_package_may_depend_on(requester_name: &str, provider_name: &str) -> bool {
    if requester_name == provider_name {
        return false;
    }
    match requester_name {
        "builtin" | "meta" | "attrs" => matches!(provider_name, "builtin" | "meta" | "attrs"),
        "build" => matches!(provider_name, "builtin" | "meta" | "attrs"),
        "std" => matches!(provider_name, "builtin" | "meta" | "attrs" | "build"),
        "verification" => matches!(
            provider_name,
            "builtin" | "meta" | "attrs" | "build" | "std"
        ),
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::sysroot_package_may_depend_on;

    #[test]
    fn sysroot_dag_restricts_k6_to_layered_topology() {
        for req in ["builtin", "meta", "attrs"] {
            for prov in ["builtin", "meta", "attrs"] {
                assert_eq!(sysroot_package_may_depend_on(req, prov), req != prov);
            }
            for disallowed in ["build", "std", "verification"] {
                assert!(!sysroot_package_may_depend_on(req, disallowed));
            }
        }
        assert!(sysroot_package_may_depend_on("std", "builtin"));
        assert!(sysroot_package_may_depend_on("std", "build"));
        assert!(!sysroot_package_may_depend_on("std", "verification"));
    }
}
