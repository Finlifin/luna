//! Source package descriptors, deterministic `.fl` discovery, and layered sysroot DAG rules.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

pub use pkg_manifest::SourcePackage;

/// Discover all `.fl` source files and subdirectories under `root`, excluding canonicalized
/// `exclusions` paths. A filename such as `lib.fl` alone never creates a package boundary.
pub(crate) fn discover_sources_excluding(
    root: &Path,
    exclusions: &[PathBuf],
) -> Result<(Vec<PathBuf>, Vec<PathBuf>), String> {
    struct ExclusionMatcher<'a> {
        excluded_all: HashSet<&'a Path>,
        excluded_rel: HashSet<PathBuf>,
    }

    impl<'a> ExclusionMatcher<'a> {
        fn new(root: &Path, exclusions: &'a [PathBuf]) -> Result<Option<Self>, String> {
            if exclusions.is_empty() {
                return Ok(None);
            }
            let canon_root = std::fs::canonicalize(root)
                .map_err(|e| format!("cannot resolve source '{}': {e}", root.display()))?;
            let mut excluded_all = HashSet::with_capacity(exclusions.len());
            let mut excluded_rel = HashSet::new();
            for ex in exclusions {
                excluded_all.insert(ex.as_path());
                if let Ok(rel) = ex.strip_prefix(&canon_root)
                    && !rel.as_os_str().is_empty()
                {
                    excluded_rel.insert(rel.to_path_buf());
                }
            }
            Ok(Some(Self {
                excluded_all,
                excluded_rel,
            }))
        }

        #[inline]
        fn is_non_symlink_excluded(&self, rel: &Path) -> bool {
            // Because `canon_root` is canonical and every traversed ancestor directory was
            // verified not to be a symlink, a non-symlink entry at `rel` has canonical path
            // `canon_root.join(rel)`, so it can only match an exclusion under `canon_root`.
            !self.excluded_rel.is_empty() && self.excluded_rel.contains(rel)
        }

        fn is_symlink_excluded(&self, entry_path: &Path) -> Result<bool, String> {
            let absolute = std::fs::canonicalize(entry_path)
                .map_err(|e| format!("cannot resolve source '{}': {e}", entry_path.display()))?;
            Ok(self.excluded_all.contains(absolute.as_path()))
        }
    }

    fn visit(
        root: &Path,
        relative: &Path,
        matcher: Option<&ExclusionMatcher<'_>>,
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
            if kind.is_symlink() {
                if let Some(m) = matcher
                    && m.is_symlink_excluded(&entry.path())?
                {
                    continue;
                }
                return Err(format!(
                    "source discovery does not yet support symlink entry '{}'",
                    root.join(&path).display()
                ));
            }
            if let Some(m) = matcher
                && m.is_non_symlink_excluded(&path)
            {
                continue;
            }
            if kind.is_dir() {
                directories.push(path.clone());
                visit(root, &path, matcher, files, directories)?;
            } else if kind.is_file() && path.extension().is_some_and(|ext| ext == "fl") {
                files.push(path);
            }
        }
        Ok(())
    }
    let matcher = ExclusionMatcher::new(root, exclusions)?;
    let mut files = Vec::new();
    let mut directories = Vec::new();
    visit(
        root,
        Path::new(""),
        matcher.as_ref(),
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
    use std::path::PathBuf;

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

    #[test]
    fn discover_sources_excluding_prunes_nested_dirs_and_respects_exclusions() {
        let base =
            std::env::temp_dir().join(format!("luna-discover-excl-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let root = base.join("pkg");
        let sub = root.join("sub");
        let excluded_dir = root.join("nested_pkg");
        let outside = base.join("outside_pkg");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::create_dir_all(&excluded_dir).unwrap();
        std::fs::create_dir_all(&outside).unwrap();

        std::fs::write(root.join("lib.fl"), "pub const A = 1;\n").unwrap();
        std::fs::write(sub.join("b.fl"), "pub const B = 2;\n").unwrap();
        std::fs::write(sub.join("notes.txt"), "ignore\n").unwrap();
        std::fs::write(excluded_dir.join("lib.fl"), "pub const X = 3;\n").unwrap();

        let exclusions = vec![
            std::fs::canonicalize(&excluded_dir).unwrap(),
            std::fs::canonicalize(&outside).unwrap(),
        ];
        let (files, dirs) = super::discover_sources_excluding(&root, &exclusions).unwrap();
        assert_eq!(
            files,
            vec![PathBuf::from("lib.fl"), PathBuf::from("sub/b.fl")]
        );
        assert_eq!(dirs, vec![PathBuf::from("sub")]);

        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            // Symlink pointing to an excluded directory is skipped without error.
            symlink(&outside, root.join("linked_excluded")).unwrap();
            let (files2, _) = super::discover_sources_excluding(&root, &exclusions).unwrap();
            assert_eq!(files2, files);

            // Symlink pointing to a non-excluded target still errors cleanly.
            let unexcluded = base.join("unexcluded");
            std::fs::create_dir_all(&unexcluded).unwrap();
            symlink(&unexcluded, root.join("linked_bad")).unwrap();
            let err = super::discover_sources_excluding(&root, &exclusions).unwrap_err();
            assert!(err.contains("symlink"), "{err}");
        }

        let _ = std::fs::remove_dir_all(&base);
    }
}
