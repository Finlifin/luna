//! End-to-end native execution tests for Wave 2D (`std.process.Command`/`Child`,
//! Wave 1A/1B downstream package sync, Tier 3 custom-allocator `async_rt`/`uring_rt`,
//! and Tier 3 portable `std.simd` hygiene).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

use fcu_iir::{LtoMode, OptimizationLevel};
use luna::fcu_driver::{FcuBuildOptions, build_path_fcu, check_path_fcu, test_path_fcu};

struct TempTestDir {
    root: PathBuf,
}

impl TempTestDir {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "luna-fcu-gap-w2-std-eco-{tag}-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        Self { root }
    }

    fn path(&self) -> &Path {
        &self.root
    }
}

impl Drop for TempTestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap()
}

fn sysroot_dir() -> PathBuf {
    repo_root().join("library")
}

fn assert_exit_zero(out: &Output, ctx: &str) {
    assert_eq!(
        out.status.code(),
        Some(0),
        "{ctx}: expected exit code 0, got {:?}\nstdout:\n{}\nstderr:\n{}",
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
}

#[test]
fn std_process_command_child_pipes_env_and_custom_allocator_e2e() {
    let dir = TempTestDir::new("std-process");
    let main_path = dir.path().join("main.fl");
    let cache_dir = dir.path().join(".fcu_cache");
    fs::create_dir_all(&cache_dir).unwrap();

    let src = r#"
use std.io.IoErr;
use std.mem.{AllocErr, Allocator, DefaultAllocator, Layout, RawBlock};
use std.prelude.*;
use std.process.{Command, Stdio};

struct TrackingAlloc {
    allocs: usize,
    deallocs: usize,
    live: usize,
}

impl TrackingAlloc {
    fn new() -> Self {
        TrackingAlloc { allocs: 0usize, deallocs: 0usize, live: 0usize }
    }
}

unsafe impl Allocator for TrackingAlloc {
    fn allocate(*self, layout: Layout) -> !AllocErr RawBlock {
        let blk = DefaultAllocator.default.allocate(layout)!;
        self.allocs.* += 1usize;
        self.live.* += 1usize;
        blk
    }

    fn allocate_zeroed(*self, layout: Layout) -> !AllocErr RawBlock {
        let blk = DefaultAllocator.default.allocate_zeroed(layout)!;
        self.allocs.* += 1usize;
        self.live.* += 1usize;
        blk
    }

    unsafe fn deallocate(*self, block: RawBlock) {
        self.deallocs.* += 1usize;
        if self.live.* > 0usize {
            self.live.* -= 1usize;
        }
        unsafe {
            DefaultAllocator.default.deallocate(block);
        }
    }

    unsafe fn reallocate(*self, block: RawBlock, layout: Layout) -> !AllocErr RawBlock {
        unsafe { DefaultAllocator.default.reallocate(block, layout) }
    }
}

pub fn main() -> i32 {
    -- 1. /bin/true -> exit status 0
    var cmd_true = Command.new("/bin/true");
    let st_true = cmd_true.status()! { _ => return 1 };
    if not st_true.success() or not st_true.code().contains(0) {
        return 2;
    }

    -- 2. /bin/false -> exit status 1
    var cmd_false = Command.new("/bin/false");
    let st_false = cmd_false.status()! { _ => return 3 };
    if st_false.success() or not st_false.code().contains(1) {
        return 4;
    }

    -- 3. /bin/echo with args -> captured stdout via output()
    var cmd_echo = Command.new("/bin/echo");
    let _ = cmd_echo.arg("hello").arg("flurry");
    let out_echo = cmd_echo.output()! { _ => return 5 };
    if not out_echo.exit_status().success() {
        return 6;
    }
    let echo_text = out_echo.stdout_str()! { _ => return 7 };
    if echo_text != "hello flurry\n" or not out_echo.stderr_bytes().is_empty() {
        return 8;
    }

    -- 4. Piped stdin + stdout roundtrip with /bin/cat
    var cmd_cat = Command.new("/bin/cat");
    let _ = cmd_cat.stdin(Stdio.piped).stdout(Stdio.piped).stderr(Stdio.null_io);
    var cat_child = cmd_cat.spawn()! { _ => return 9 };
    let stdin_h? = cat_child.take_stdin() else { return 10 };
    var stdin_pipe = stdin_h;
    stdin_pipe.write_str("pipe-roundtrip\n")! { _ => return 11 };
    stdin_pipe.close()! { _ => return 12 };
    let cat_out = cat_child.wait_with_output()! { _ => return 13 };
    if not cat_out.exit_status().success() {
        return 14;
    }
    let cat_text = cat_out.stdout_str()! { _ => return 15 };
    if cat_text != "pipe-roundtrip\n" {
        return 16;
    }

    -- 5. Environment variable & working directory propagation
    var cmd_env = Command.new("/bin/sh");
    let _ = cmd_env
        .arg("-c")
        .arg("printenv FLURRY_W2D_VAR && pwd")
        .env("FLURRY_W2D_VAR", "wave2d")
        .current_dir("/tmp");
    let env_out = cmd_env.output()! { _ => return 17 };
    if not env_out.exit_status().success() {
        return 18;
    }
    let env_text = env_out.stdout_str()! { _ => return 19 };
    if env_text != "wave2d\n/tmp\n" {
        return 20;
    }

    -- 6. Missing executable returns IoErr.Os(ENOENT = 2) cleanly via exec-error pipe
    var cmd_missing = Command.new("/nonexistent-flurry-wave2d-binary");
    let _ = cmd_missing.spawn() match {
        _! => return 21,
        error err => {
            if err != IoErr.Os(2) {
                return 22;
            }
        },
    };

    -- 7. Drop of an unwaited Child closes remaining pipes and reaps cleanly
    do {
        var cmd_drop = Command.new("/bin/true");
        let _ = cmd_drop.stdout(Stdio.piped);
        let child = cmd_drop.spawn()! { _ => return 23 };
        if child.id() == 0u32 {
            return 24;
        }
    }

    -- 8. Custom runtime-dependent allocator for Command + Output (zero leaks on Drop)
    var tr = TrackingAlloc.new();
    do {
        var custom_cmd = Command<.A = TrackingAlloc, .allocator = tr.ref>.new("/bin/echo")! {
            _ => return 25,
        };
        let _ = custom_cmd.arg("custom-alloc")! { _ => return 26 };
        let custom_out = custom_cmd.output()! { _ => return 27 };
        if not custom_out.exit_status().success() {
            return 28;
        }
        let custom_text = custom_out.stdout_str()! { _ => return 29 };
        if custom_text != "custom-alloc\n" {
            return 30;
        }
        if tr.allocs == 0usize {
            return 31;
        }
    }
    if tr.live != 0usize {
        return 32;
    }

    0
}
"#;
    fs::write(&main_path, src).unwrap();
    let bin_path = dir.path().join("std_process_e2e_bin");
    build_path_fcu(
        &main_path,
        &sysroot_dir(),
        &cache_dir,
        &bin_path,
        FcuBuildOptions {
            opt_level: OptimizationLevel::O2,
            lto_mode: LtoMode::None,
            jobs: 1,
            ..FcuBuildOptions::default()
        },
    )
    .unwrap_or_else(|e| panic!("build_path_fcu failed for std_process_e2e:\n{e}"));

    let out = Command::new(&bin_path)
        .current_dir(dir.path())
        .output()
        .expect("failed to execute std_process_e2e_bin");
    assert_exit_zero(
        &out,
        "std_process_command_child_pipes_env_and_custom_allocator_e2e",
    );
}

#[test]
fn custom_allocator_async_rt_and_uring_rt_e2e() {
    let dir = TempTestDir::new("custom-alloc-rt");
    let root = repo_root();
    let async_rt_path = root.join("packages/async_rt");
    let uring_rt_path = root.join("packages/uring_rt");
    let cache_dir = dir.path().join(".fcu_cache");
    fs::create_dir_all(dir.path().join("src")).unwrap();
    fs::create_dir_all(&cache_dir).unwrap();

    let pkg_fl = format!(
        r#"pub const PACKAGE = {{
    name: "wave2d_custom_rt_test",
    version: "0.1.0",
    entry: "src/main.fl",
    dependencies: {{
        std: {{ namespace: "lang.flurry" }},
        async_rt: {{ path: "{}" }},
        uring_rt: {{ path: "{}" }},
    }},
    bins: {{
        custom_rt_bin: "src/main.fl",
    }},
}}
"#,
        async_rt_path.display(),
        uring_rt_path.display(),
    );
    fs::write(dir.path().join("package.fl"), pkg_fl).unwrap();

    let main_fl = r#"
use async_rt.{LocalRuntime, channel, oneshot};
use std.mem.{AllocErr, Allocator, DefaultAllocator, Layout, RawBlock};
use std.prelude.*;
use uring_rt.UringRuntime;

struct TrackingAlloc {
    allocs: usize,
    deallocs: usize,
    live: usize,
}

impl TrackingAlloc {
    fn new() -> Self {
        TrackingAlloc { allocs: 0usize, deallocs: 0usize, live: 0usize }
    }
}

unsafe impl Allocator for TrackingAlloc {
    fn allocate(*self, layout: Layout) -> !AllocErr RawBlock {
        let blk = DefaultAllocator.default.allocate(layout)!;
        self.allocs.* += 1usize;
        self.live.* += 1usize;
        blk
    }

    fn allocate_zeroed(*self, layout: Layout) -> !AllocErr RawBlock {
        let blk = DefaultAllocator.default.allocate_zeroed(layout)!;
        self.allocs.* += 1usize;
        self.live.* += 1usize;
        blk
    }

    unsafe fn deallocate(*self, block: RawBlock) {
        self.deallocs.* += 1usize;
        if self.live.* > 0usize {
            self.live.* -= 1usize;
        }
        unsafe {
            DefaultAllocator.default.deallocate(block);
        }
    }

    unsafe fn reallocate(*self, block: RawBlock, layout: Layout) -> !AllocErr RawBlock {
        unsafe { DefaultAllocator.default.reallocate(block, layout) }
    }
}

async effect compute_add(a: u32, b: u32) -> u32;

pub fn main() -> i32 {
    -- 1. Custom-allocator LocalRuntime + custom-allocator channel + oneshot
    var tr1 = TrackingAlloc.new();
    do {
        var rt = LocalRuntime<.A = TrackingAlloc, .allocator = tr1.ref>.new()! {
            _ => return 1,
        };
        let tr1_ptr = tr1.ref;
        let total = rt.block_on<u32>(|| {
            let (tx, rx) = channel<u32, .A = TrackingAlloc, .allocator = tr1_ptr>(4usize)! {
                _ => return 0u32,
            };
            do {
                let (otx, orx) = oneshot<u32>()#;
                let h = compute_add(19u32, 23u32)#;
                tx.send(100u32)#! { _ => return 0u32 };
                otx.send(5u32)! { _ => return 0u32 };
                let a = h.await;
                let b = rx.recv()#! { _ => return 0u32 };
                let c = orx.recv()#! { _ => return 0u32 };
                a + b + c
            }# {
                async compute_add(x, y) => x + y,
            }
        });
        if total != 147u32 {
            return 3;
        }
        if tr1.allocs == 0usize {
            return 4;
        }
    }
    if tr1.live != 0usize {
        return 5;
    }

    -- 2. Custom-allocator UringRuntime (epoll backend)
    var tr2 = TrackingAlloc.new();
    do {
        var urt = UringRuntime<.A = TrackingAlloc, .allocator = tr2.ref>.new_epoll()! {
            _ => return 6,
        };
        let val = urt.block_on<u32>(|| {
            do {
                let h = compute_add(7u32, 8u32)#;
                h.await
            }# {
                async compute_add(x, y) => x + y,
            }
        });
        if val != 15u32 {
            return 7;
        }
        if tr2.allocs == 0usize {
            return 8;
        }
    }
    if tr2.live != 0usize {
        return 9;
    }

    0
}
"#;
    fs::write(dir.path().join("src/main.fl"), main_fl).unwrap();
    let bin_path = dir.path().join("custom_rt_bin");
    build_path_fcu(
        dir.path(),
        &sysroot_dir(),
        &cache_dir,
        &bin_path,
        FcuBuildOptions {
            opt_level: OptimizationLevel::O2,
            lto_mode: LtoMode::None,
            jobs: 1,
            ..FcuBuildOptions::default()
        },
    )
    .unwrap_or_else(|e| {
        panic!("build_path_fcu failed for custom_allocator_async_rt_and_uring_rt_e2e:\n{e}")
    });

    let out = Command::new(&bin_path)
        .current_dir(dir.path())
        .output()
        .expect("failed to execute custom_rt_bin");
    assert_exit_zero(&out, "custom_allocator_async_rt_and_uring_rt_e2e");
}

fn run_package_tests(pkg_name: &str) {
    let pkg = pkg_name.to_string();
    let handle = std::thread::Builder::new()
        .name(format!("fcu-pkg-{pkg}"))
        .stack_size(32 * 1024 * 1024)
        .spawn(move || {
            let root = repo_root();
            let sysroot = sysroot_dir();
            let dir = TempTestDir::new(&pkg);
            let cache_dir = dir.path().join("cache");
            let out_dir = dir.path().join("out");
            let pkg_path = root.join("packages").join(&pkg);
            let report = test_path_fcu(
                &pkg_path,
                &sysroot,
                &cache_dir,
                &out_dir,
                FcuBuildOptions::default(),
            )
            .unwrap_or_else(|e| panic!("test_path_fcu failed for `packages/{pkg}`:\n{e}"));

            for case in &report.cases {
                if !case.passed {
                    eprintln!(
                        "  FAIL {pkg}::{} (exit={:?}): stdout={:?} stderr={:?}",
                        case.name, case.exit_code, case.stdout, case.stderr
                    );
                }
            }
            assert!(
                report.total_tests > 0,
                "packages/{pkg} must discover at least one test"
            );
            assert_eq!(
                report.failed_tests, 0,
                "packages/{pkg} had {}/{} failing tests",
                report.failed_tests, report.total_tests
            );
        })
        .expect("spawn compiler worker thread");
    handle
        .join()
        .unwrap_or_else(|payload| std::panic::resume_unwind(payload));
}

#[test]
fn wave1_synced_silver_i18n_native_e2e() {
    run_package_tests("silver_i18n");
}

#[test]
fn wave1_synced_yaml_kit_native_e2e() {
    run_package_tests("yaml_kit");
}

#[test]
fn wave1_synced_parallel_kit_check_e2e() {
    let root = repo_root();
    let sysroot = sysroot_dir();
    let dir = TempTestDir::new("parallel_kit_check");
    let cache_dir = dir.path().join("cache");
    let pkg_path = root.join("packages/parallel_kit");
    let report = check_path_fcu(&pkg_path, &sysroot, &cache_dir, 1)
        .unwrap_or_else(|e| panic!("check_path_fcu failed for `packages/parallel_kit`:\n{e}"));
    assert_eq!(
        report.error_count, 0,
        "packages/parallel_kit must type-check & verify with 0 errors after Wave 1A Arc/spawn sync"
    );
}

#[test]
fn wave1_synced_intern_kit_and_index_vec_native_e2e() {
    run_package_tests("intern_kit");
    run_package_tests("index_vec");
}

#[test]
fn simd_hygiene_csv_http_fast_num_native_e2e() {
    run_package_tests("csv_kit");
    run_package_tests("http_wire");
    run_package_tests("fast_num");
}

#[test]
fn simd_hygiene_json_kit_native_e2e() {
    run_package_tests("json_kit");
}

#[test]
fn tier3_async_rt_and_uring_rt_native_e2e() {
    run_package_tests("async_rt");
    run_package_tests("uring_rt");
}
