//! Scratch directories are private to one case. Only standard sysroot
//! compilation may use the shared content-addressed cache.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

mod scratch;
pub use scratch::TempDir;

fn repo_root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
}

// Each integration binary compiles this module independently. The runner
// owns the directory across binaries, and the lock serializes cold warmup.
pub fn shared_cache_dir() -> &'static PathBuf {
    static CACHE: OnceLock<PathBuf> = OnceLock::new();
    CACHE.get_or_init(|| {
        let repo = repo_root();
        let cache = std::env::var_os("LUNA_TEST_CACHE_DIR")
            .filter(|path| !path.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| repo.join("target/luna-test-flimg-cache"));
        fs::create_dir_all(&cache).expect("create shared test cache");
        let _lock = warm_lock(&cache);
        let warm = TempDir::new("sysroot_warm");
        let entry = warm.join("main.fl");
        fs::write(&entry, "pub fn main() -> i32 { 0i32 }\n").unwrap();
        let report = luna::fcu_driver::check_path_fcu(&entry, &repo.join("library"), &cache, 2)
            .expect("warm standard sysroot");
        assert_eq!(report.error_count, 0, "{:?}", report.diagnostics);
        cache
    })
}

fn warm_lock(cache: &Path) -> fs::File {
    let lock = fs::File::options()
        .create(true)
        .append(true)
        .open(cache.join("warm.lock"))
        .unwrap();
    lock.lock().expect("lock sysroot warmup");
    lock
}

// Native builds include CPU features in the image key. Warm their contexts
// independently of plain check, before parallel cases can race to build them.
#[allow(dead_code)]
pub fn native_cache_dir() -> &'static PathBuf {
    use fcu_iir::OptimizationLevel;
    use luna::fcu_driver::{FcuBuildOptions, build_path_fcu};

    let cache = shared_cache_dir();
    static WARM: OnceLock<()> = OnceLock::new();
    WARM.get_or_init(|| {
        let _lock = warm_lock(cache);
        let warm = TempDir::new("native_warm");
        let entry = warm.join("main.fl");
        fs::write(&entry, "pub fn main() -> i32 { 0i32 }\n").unwrap();
        for opt_level in [OptimizationLevel::O0, OptimizationLevel::O2] {
            build_path_fcu(
                &entry,
                &repo_root().join("library"),
                cache,
                &warm.join(format!("warm_{opt_level:?}")),
                FcuBuildOptions {
                    opt_level,
                    jobs: 2,
                    verify_modules: true,
                    ..FcuBuildOptions::default()
                },
            )
            .expect("warm native sysroot");
        }
    });
    cache
}
