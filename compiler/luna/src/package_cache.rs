//! FCU cache configuration, deterministic parallel mapping, and cache cleanup (`luna clean`).

use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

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
            std::env::temp_dir().join(format!("luna-nocache-{}", std::process::id()))
        } else if let Some(dir) = &self.cache_dir {
            dir.clone()
        } else {
            default_cache_dir()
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

/// Remove cached `.flimg`, `.flobj`, `.flbc`, `.so`, and ThinLTO artifacts under `cache_dir`.
pub fn clean_cache(cache_dir: Option<&Path>) -> Result<CleanReport, String> {
    let root = cache_dir
        .map(PathBuf::from)
        .unwrap_or_else(default_cache_dir);
    let mut removed_files = 0u64;
    let mut removed_bytes = 0u64;
    if root.exists() {
        fn remove_dir_contents(dir: &Path, files: &mut u64, bytes: &mut u64) -> Result<(), String> {
            for entry in fs::read_dir(dir)
                .map_err(|e| format!("cannot read cache dir '{}': {e}", dir.display()))?
            {
                let entry = entry.map_err(|e| e.to_string())?;
                let path = entry.path();
                let meta = entry.metadata().map_err(|e| e.to_string())?;
                if meta.is_dir() {
                    remove_dir_contents(&path, files, bytes)?;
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
        for entry in fs::read_dir(&root)
            .map_err(|e| format!("cannot read cache dir '{}': {e}", root.display()))?
        {
            let entry = entry.map_err(|e| e.to_string())?;
            let path = entry.path();
            let meta = entry.metadata().map_err(|e| e.to_string())?;
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let is_cache_subdir = meta.is_dir()
                && (matches!(name, "flimg" | "flimg_build" | "cgu" | "thinlto")
                    || (name.starts_with('v')
                        && name.len() > 1
                        && name[1..].bytes().all(|b| b.is_ascii_digit())));
            if is_cache_subdir {
                remove_dir_contents(&path, &mut removed_files, &mut removed_bytes)?;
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
