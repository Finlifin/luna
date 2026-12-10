//! Safe automatic sysroot discovery for Luna package and workspace contexts.
//!
//! Priority order:
//! 1. `--no-sysroot` (forbids `--sysroot`, forces `None`)
//! 2. Explicit `--sysroot <path>`
//! 3. `LUNA_SYSROOT` environment variable
//! 4. Package/Umbrella context ONLY:
//!    a. Walk upward from `anchor_dir` (and cwd) for `<dir>/library/language-items.conf`
//!    b. Walk upward from the `luna` executable (`../library`, `../../library`, etc.)
//!
//! Compatibility guarantee: bare single `.fl` source invocations without an
//! enclosing package context and without `--sysroot` or `LUNA_SYSROOT` ALWAYS
//! resolve to `None`, preserving legacy standalone/test behavior.

use std::path::{Path, PathBuf};

/// Whether the current CLI invocation operates inside a package/umbrella
/// context or on a bare standalone `.fl` source file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SysrootContext {
    Package,
    BareSource,
}

/// Check whether `dir` looks like a complete Luna sysroot containing
/// `language-items.conf` and the `builtin/` package.
pub fn is_valid_sysroot_dir(dir: &Path) -> bool {
    dir.join("language-items.conf").is_file() && dir.join("builtin").is_dir()
}

/// Check whether `dir` is a minimal sysroot directory containing `builtin/`.
pub fn is_valid_minimal_sysroot_dir(dir: &Path) -> bool {
    dir.is_dir() && dir.join("builtin").is_dir()
}

/// Resolve the effective sysroot path according to the documented priority and
/// bare-source compatibility boundary.
pub fn resolve_sysroot(
    explicit: Option<&Path>,
    no_sysroot: bool,
    context: SysrootContext,
    anchor_dir: Option<&Path>,
) -> Result<Option<PathBuf>, String> {
    if no_sysroot {
        if explicit.is_some() {
            return Err("--no-sysroot cannot be combined with --sysroot".into());
        }
        return Ok(None);
    }
    if let Some(path) = explicit {
        return Ok(Some(path.to_path_buf()));
    }
    if let Some(env_val) = std::env::var_os("LUNA_SYSROOT")
        && !env_val.is_empty()
    {
        return Ok(Some(PathBuf::from(env_val)));
    }
    if context == SysrootContext::BareSource {
        return Ok(None);
    }

    if let Some(anchor) = anchor_dir
        && let Some(found) = search_ancestors_for_library(anchor)
    {
        return Ok(Some(found));
    }
    if let Ok(cwd) = std::env::current_dir()
        && let Some(found) = search_ancestors_for_library(&cwd)
    {
        return Ok(Some(found));
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(exe_dir) = exe.parent()
        && let Some(found) = search_exe_relatives_for_library(exe_dir)
    {
        return Ok(Some(found));
    }

    Ok(None)
}

fn search_ancestors_for_library(start: &Path) -> Option<PathBuf> {
    let dir = if start.is_file() {
        start.parent()?
    } else {
        start
    };
    let abs = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    let mut cursor = Some(abs.as_path());
    while let Some(current) = cursor {
        let candidate = current.join("library");
        if is_valid_sysroot_dir(&candidate) {
            return Some(candidate);
        }
        cursor = current.parent();
    }
    None
}

fn search_exe_relatives_for_library(exe_dir: &Path) -> Option<PathBuf> {
    let abs = std::fs::canonicalize(exe_dir).unwrap_or_else(|_| exe_dir.to_path_buf());
    let mut cursor = Some(abs.as_path());
    for _ in 0..5 {
        let Some(dir) = cursor else {
            break;
        };
        let direct = dir.join("library");
        if is_valid_sysroot_dir(&direct) {
            return Some(direct);
        }
        let share = dir.join("share").join("luna").join("library");
        if is_valid_sysroot_dir(&share) {
            return Some(share);
        }
        cursor = dir.parent();
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_sysroot_overrides_and_rejects_explicit_sysroot() {
        assert!(
            resolve_sysroot(
                Some(Path::new("/tmp/lib")),
                true,
                SysrootContext::Package,
                None
            )
            .is_err()
        );
        assert_eq!(
            resolve_sysroot(None, true, SysrootContext::Package, None).unwrap(),
            None
        );
    }

    #[test]
    fn explicit_sysroot_takes_highest_priority() {
        let explicit = PathBuf::from("/custom/sysroot");
        let resolved = resolve_sysroot(
            Some(&explicit),
            false,
            SysrootContext::Package,
            Some(Path::new(".")),
        )
        .unwrap();
        assert_eq!(resolved, Some(explicit));
    }

    #[test]
    fn bare_source_does_not_auto_discover_without_env() {
        if std::env::var_os("LUNA_SYSROOT").is_none() {
            let resolved = resolve_sysroot(
                None,
                false,
                SysrootContext::BareSource,
                Some(Path::new(env!("CARGO_MANIFEST_DIR"))),
            )
            .unwrap();
            assert_eq!(resolved, None);
        }
    }

    #[test]
    fn package_context_auto_discovers_workspace_library() {
        if std::env::var_os("LUNA_SYSROOT").is_none() {
            let resolved = resolve_sysroot(
                None,
                false,
                SysrootContext::Package,
                Some(Path::new(env!("CARGO_MANIFEST_DIR"))),
            )
            .unwrap();
            let found = resolved.expect("should discover repository library/");
            assert!(is_valid_sysroot_dir(&found));
        }
    }
}
