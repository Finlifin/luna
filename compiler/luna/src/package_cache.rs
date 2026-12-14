//! FCU cache configuration, deterministic parallel mapping, and cache cleanup (`luna clean`).

use std::fmt;
use std::fs;
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static NO_CACHE_SEQ: AtomicU64 = AtomicU64::new(0);

/// RAII handle to an effective cache directory. When created for `--no-cache`,
/// removes its unique temporary directory safely (never following symlinks) on drop.
#[derive(Debug)]
pub struct CacheDirGuard {
    path: PathBuf,
    cleanup_on_drop: bool,
}

impl CacheDirGuard {
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Deref for CacheDirGuard {
    type Target = Path;

    fn deref(&self) -> &Self::Target {
        &self.path
    }
}

impl AsRef<Path> for CacheDirGuard {
    fn as_ref(&self) -> &Path {
        &self.path
    }
}

impl Drop for CacheDirGuard {
    fn drop(&mut self) {
        if self.cleanup_on_drop {
            let mut files = 0u64;
            let mut bytes = 0u64;
            if let Ok(meta) = fs::symlink_metadata(&self.path)
                && !meta.file_type().is_symlink()
                && meta.file_type().is_dir()
            {
                let _ = remove_dir_contents_no_follow(&self.path, &mut files, &mut bytes);
                let _ = fs::remove_dir(&self.path);
            }
        }
    }
}

fn unique_no_cache_dir() -> PathBuf {
    let seq = NO_CACHE_SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    std::env::temp_dir().join(format!(
        "luna-nocache-{}-{:x}-{}",
        std::process::id(),
        nanos,
        seq
    ))
}

/// Incremental cache and parallelism configuration passed from CLI flags into the FCU driver.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IncrementalConfig {
    pub no_cache: bool,
    pub cache_dir: Option<PathBuf>,
    pub jobs: Option<usize>,
    pub single_shot: bool,
}

impl Default for IncrementalConfig {
    fn default() -> Self {
        Self {
            no_cache: false,
            cache_dir: None,
            jobs: None,
            single_shot: false,
        }
    }
}

impl IncrementalConfig {
    pub fn effective_cache_dir(&self) -> PathBuf {
        if self.no_cache {
            unique_no_cache_dir()
        } else if let Some(dir) = &self.cache_dir {
            dir.clone()
        } else {
            default_cache_dir()
        }
    }

    /// Acquire the effective cache directory with RAII cleanup when `--no-cache` is enabled.
    pub fn acquire_cache_dir(&self) -> CacheDirGuard {
        if self.no_cache {
            CacheDirGuard {
                path: unique_no_cache_dir(),
                cleanup_on_drop: true,
            }
        } else {
            CacheDirGuard {
                path: self.cache_dir.clone().unwrap_or_else(default_cache_dir),
                cleanup_on_drop: false,
            }
        }
    }

    pub fn effective_jobs(&self) -> usize {
        if let Some(j) = self.jobs
            && j > 0
        {
            j
        } else {
            std::thread::available_parallelism()
                .map(|n| n.get().clamp(1, 8))
                .unwrap_or(4)
        }
    }
}

/// Resolve the default disk cache directory for `.flimg`, `.flobj`, `.flbc`, and ThinLTO caches.
pub fn default_cache_dir() -> PathBuf {
    if let Ok(env_dir) = std::env::var("LUNA_CACHE_DIR")
        && !env_dir.trim().is_empty()
    {
        return PathBuf::from(env_dir);
    }
    if let Ok(xdg) = std::env::var("XDG_CACHE_HOME")
        && !xdg.trim().is_empty()
    {
        return PathBuf::from(xdg).join("luna");
    }
    if let Ok(home) = std::env::var("HOME")
        && !home.trim().is_empty()
    {
        return PathBuf::from(home).join(".cache").join("luna");
    }
    std::env::temp_dir().join("luna-cache")
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CleanReport {
    pub root: PathBuf,
    pub removed_files: u64,
    pub removed_bytes: u64,
}

impl fmt::Display for CleanReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "(clean (path {:?}) (removed-files {}) (removed-bytes {}))\n",
            self.root.to_string_lossy(),
            self.removed_files,
            self.removed_bytes
        )
    }
}

/// Recursively remove directory contents without EVER following symbolic links.
/// Symlinks (including directory symlinks) are unlinked directly via `fs::remove_file`
/// without traversing or modifying their targets.
fn remove_dir_contents_no_follow(
    dir: &Path,
    files: &mut u64,
    bytes: &mut u64,
) -> Result<(), String> {
    for entry in
        fs::read_dir(dir).map_err(|e| format!("cannot read cache dir '{}': {e}", dir.display()))?
    {
        let entry = entry.map_err(|e| e.to_string())?;
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)
            .map_err(|e| format!("cannot inspect '{}': {e}", path.display()))?;
        let file_type = meta.file_type();
        if file_type.is_symlink() {
            fs::remove_file(&path)
                .map_err(|e| format!("cannot remove symlink '{}': {e}", path.display()))?;
            *files += 1;
        } else if file_type.is_dir() {
            remove_dir_contents_no_follow(&path, files, bytes)?;
            let _ = fs::remove_dir(&path);
        } else {
            *bytes = bytes.saturating_add(meta.len());
            fs::remove_file(&path)
                .map_err(|e| format!("cannot remove '{}': {e}", path.display()))?;
            *files += 1;
        }
    }
    Ok(())
}

/// Remove cached `.flimg`, `.flobj`, `.flbc`, `.so`, and ThinLTO artifacts under `cache_dir`.
///
/// Uses `symlink_metadata` before every inspection and deletion so `luna clean`
/// never follows symlinks outside the cache directory.
pub fn clean_cache(cache_dir: Option<&Path>) -> Result<CleanReport, String> {
    let root = cache_dir
        .map(PathBuf::from)
        .unwrap_or_else(default_cache_dir);
    let mut removed_files = 0u64;
    let mut removed_bytes = 0u64;
    let root_meta = match fs::symlink_metadata(&root) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(CleanReport {
                root,
                removed_files,
                removed_bytes,
            });
        }
        Err(e) => {
            return Err(format!(
                "cannot inspect cache dir '{}': {e}",
                root.display()
            ));
        }
    };
    if root_meta.file_type().is_symlink() {
        return Err(format!(
            "refusing to clean symlinked cache root '{}'",
            root.display()
        ));
    }
    if root_meta.file_type().is_dir() {
        for entry in fs::read_dir(&root)
            .map_err(|e| format!("cannot read cache dir '{}': {e}", root.display()))?
        {
            let entry = entry.map_err(|e| e.to_string())?;
            let path = entry.path();
            let meta = fs::symlink_metadata(&path)
                .map_err(|e| format!("cannot inspect '{}': {e}", path.display()))?;
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let is_cache_name = matches!(name, "flimg" | "flimg_build" | "cgu" | "thinlto")
                || (name.starts_with('v')
                    && name.len() > 1
                    && name[1..].bytes().all(|b| b.is_ascii_digit()));
            if !is_cache_name {
                continue;
            }
            let file_type = meta.file_type();
            if file_type.is_symlink() {
                fs::remove_file(&path)
                    .map_err(|e| format!("cannot remove symlink '{}': {e}", path.display()))?;
                removed_files += 1;
            } else if file_type.is_dir() {
                remove_dir_contents_no_follow(&path, &mut removed_files, &mut removed_bytes)?;
                let _ = fs::remove_dir(&path);
            }
        }
    }
    Ok(CleanReport {
        root,
        removed_files,
        removed_bytes,
    })
}

/// Execute `f` over `items` with up to `jobs` scoped worker threads while guaranteeing output
/// order and returning the deterministic earliest-index error.
pub fn parallel_map_ordered<T, R, E, F>(items: &[T], jobs: usize, f: F) -> Result<Vec<R>, E>
where
    T: Sync,
    R: Send,
    E: Send,
    F: Fn(&T) -> Result<R, E> + Sync,
{
    if items.is_empty() {
        return Ok(Vec::new());
    }
    if jobs <= 1 || items.len() == 1 {
        let mut results = Vec::with_capacity(items.len());
        for item in items {
            results.push(f(item)?);
        }
        return Ok(results);
    }

    let worker_count = jobs.min(items.len()).max(1);
    let next_index = AtomicUsize::new(0);
    let earliest_error = AtomicUsize::new(usize::MAX);
    let slots: Vec<Mutex<Option<Result<R, E>>>> =
        (0..items.len()).map(|_| Mutex::new(None)).collect();

    std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(worker_count);
        for _ in 0..worker_count {
            let next_index = &next_index;
            let earliest_error = &earliest_error;
            let slots = &slots;
            let f = &f;
            handles.push(
                std::thread::Builder::new()
                    .stack_size(16 * 1024 * 1024)
                    .spawn_scoped(scope, move || {
                        loop {
                            let idx = next_index.fetch_add(1, Ordering::Relaxed);
                            if idx >= items.len() || idx > earliest_error.load(Ordering::Acquire) {
                                break;
                            }
                            let outcome = f(&items[idx]);
                            let failed = outcome.is_err();
                            *slots[idx].lock().expect("parallel slot lock poisoned") =
                                Some(outcome);
                            if failed {
                                earliest_error.fetch_min(idx, Ordering::Release);
                            }
                        }
                    })
                    .expect("spawn parallel worker thread"),
            );
        }
        for h in handles {
            let _ = h.join();
        }
    });

    let mut ordered = Vec::with_capacity(items.len());
    for slot in slots {
        let item = slot
            .into_inner()
            .expect("parallel slot lock poisoned")
            .expect("completed item slot must be populated unless an earlier error aborted it");
        ordered.push(item?);
    }
    Ok(ordered)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn clean_cache_never_follows_symlinks_to_external_dirs() {
        use std::os::unix::fs::symlink;

        let base =
            std::env::temp_dir().join(format!("luna-clean-symlink-unit-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let cache_root = base.join("cache");
        let outside_dir = base.join("outside_precious");
        let outside_file = outside_dir.join("sentinel.txt");
        fs::create_dir_all(cache_root.join("cgu")).unwrap();
        fs::create_dir_all(&outside_dir).unwrap();
        fs::write(&outside_file, b"do not delete").unwrap();
        fs::write(cache_root.join("cgu").join("real.flobj"), b"1234").unwrap();

        // 1. Top-level cache subdir `flimg` is a symlink to external dir.
        symlink(&outside_dir, cache_root.join("flimg")).unwrap();
        // 2. Nested entry inside `cgu/` is a symlink to external dir.
        symlink(&outside_dir, cache_root.join("cgu").join("linked_dir")).unwrap();

        let report = clean_cache(Some(&cache_root)).unwrap();
        assert!(report.removed_files >= 3, "{report:?}");
        assert!(
            !cache_root.join("flimg").exists()
                && fs::symlink_metadata(cache_root.join("flimg")).is_err(),
            "top-level symlink itself should be removed"
        );
        assert!(
            outside_file.is_file(),
            "external file must NEVER be deleted via symlink!"
        );
        assert_eq!(fs::read(&outside_file).unwrap(), b"do not delete");

        // 3. Symlinked cache root itself is refused without touching target.
        let root_link = base.join("cache_link");
        symlink(&outside_dir, &root_link).unwrap();
        let err = clean_cache(Some(&root_link)).unwrap_err();
        assert!(err.contains("symlinked cache root"), "{err}");
        assert!(outside_file.is_file());

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn no_cache_guard_uses_unique_dirs_and_cleans_up_on_drop() {
        let cfg = IncrementalConfig {
            no_cache: true,
            ..Default::default()
        };
        let g1 = cfg.acquire_cache_dir();
        let g2 = cfg.acquire_cache_dir();
        assert_ne!(g1.path(), g2.path());
        let p1 = g1.path().to_path_buf();
        fs::create_dir_all(p1.join("flimg")).unwrap();
        fs::write(p1.join("flimg").join("dummy"), b"x").unwrap();
        drop(g1);
        assert!(!p1.exists(), "no-cache dir must be cleaned up on drop");
    }
}
