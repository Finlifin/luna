//! Live End-to-End Native Execution Verification for the Pure-FCU Build & Test Pipeline
//! (`fcu_driver` -> `fcu_elab` -> `fcu_verify` -> `fcu_iir` -> `fcu_codegen` -> `LlvmCapiBuilderSink`
//! -> native ELF execution, ZERO `nir::Package`, ZERO `iir::Package`, ZERO textual `.ll`).
//!
//! 1. `hello_std_native`: Real Flurry program using `std.prelude.*` (`println`, `Vec`, `String`,
//!    `DefaultAllocator`) built via `build_path_fcu`, executed natively, verifying exact stdout & exit 0.
//! 2. `soa_kit_tests_native`: Real `packages/soa_kit` (7/7 tests) built & executed natively via
//!    `test_path_fcu` against real `library/` sysroot.
//! 3. `json_kit_tests_native`: Real `packages/json_kit` (25/25 tests) built & executed natively via
//!    `test_path_fcu`, PLUS warm re-run after editing 1 test proving `.flobj` + `.so` cache reuse!
//! 4. `complex_flurry_native`: Real `tmp/json_bench/complex/flurry/` built via `build_path_fcu`
//!    and executed natively, verifying valid benchmark output & exit 0.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use luna::fcu_driver::{FcuBuildOptions, build_path_fcu, test_path_fcu};

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("compiler dir")
        .parent()
        .expect("repo root")
        .to_path_buf()
}

fn sysroot_dir() -> PathBuf {
    repo_root().join("library")
}

fn fresh_temp_dir(tag: &str) -> PathBuf {
    static SEQ: AtomicU64 = AtomicU64::new(1);
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "luna_fcu_build_test_e2e_{tag}_{}_{}",
        std::process::id(),
        n
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp test dir");
    dir
}

fn copy_dir_recursive(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).expect("mkdir dst");
    for entry in fs::read_dir(src).expect("read_dir src") {
        let entry = entry.expect("dir entry");
        let name = entry.file_name();
        if name == "target" || name == ".git" {
            continue;
        }
        let src_path = entry.path();
        let dst_path = dst.join(&name);
        if src_path.is_dir() {
            copy_dir_recursive(&src_path, &dst_path);
        } else {
            fs::copy(&src_path, &dst_path).expect("copy file");
        }
    }
}

#[test]
fn hello_std_native() {
    let sysroot = sysroot_dir();
    let work = fresh_temp_dir("hello_std");
    let cache_dir = work.join("cache");
    let src_path = work.join("hello_std.fl");
    let exe_path = work.join("hello_std_bin");

    let source = r#"
use std.prelude.*;

pub fn main() -> i32 {
    var nums = Vec<i64>.new();
    nums.ref.push(10i64);
    nums.ref.push(20i64);
    nums.ref.push(12i64);

    var sum: i64 = 0i64;
    var i: usize = 0usize;
    while i < nums.ref.len() {
        let v = nums.ref.get(i) match { x? => x, null => 0i64 };
        sum = sum + v;
        i = i + 1usize;
    }

    var msg = String.from_str("hello flurry fcu")! { _ => builtin.control.runtime_abort() };
    println("msg={}, sum={}, len={}", msg.ref.as_str(), sum, nums.ref.len());
    0i32
}
"#;
    fs::write(&src_path, source).expect("write hello_std.fl");

    let report = build_path_fcu(
        &src_path,
        &sysroot,
        &cache_dir,
        &exe_path,
        FcuBuildOptions::default(),
    )
    .expect("build_path_fcu must compile hello_std.fl cleanly");

    eprintln!(
        "[hello_std_native] units={} drop_glues={} cgus={} fe={:.1}ms mono={:.1}ms cg+link={:.1}ms total={:.1}ms",
        report.mono_units_count,
        report.drop_glue_units_count,
        report.cgu_count,
        report.frontend_ms,
        report.mono_lower_ms,
        report.codegen_and_link_ms,
        report.total_ms,
    );

    let out = Command::new(&exe_path)
        .output()
        .expect("execute native hello_std binary");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "hello_std native binary failed (status={:?}):\nstdout: {stdout}\nstderr: {stderr}",
        out.status
    );
    assert_eq!(stdout, "msg=hello flurry fcu, sum=42, len=3\n");

    let _ = fs::remove_dir_all(&work);
}

#[test]
fn soa_kit_tests_native() {
    let root = repo_root();
    let sysroot = sysroot_dir();
    let soa_pkg = root.join("packages/soa_kit");
    let work = fresh_temp_dir("soa_kit");
    let cache_dir = work.join("cache");
    let out_dir = work.join("out");

    let report = test_path_fcu(
        &soa_pkg,
        &sysroot,
        &cache_dir,
        &out_dir,
        FcuBuildOptions::default(),
    )
    .expect("test_path_fcu must compile and run packages/soa_kit");

    eprintln!(
        "[soa_kit_tests_native] passed={}/{} units={} drop_glues={} fe={:.1}ms mono={:.1}ms cg+link={:.1}ms run={:.1}ms",
        report.passed_tests,
        report.total_tests,
        report.mono_units_count,
        report.drop_glue_units_count,
        report.frontend_ms,
        report.mono_lower_ms,
        report.codegen_and_link_ms,
        report.run_tests_ms,
    );
    for case in &report.cases {
        if !case.passed {
            eprintln!(
                "  FAIL {} (exit={:?}): stdout={:?} stderr={:?}",
                case.name, case.exit_code, case.stdout, case.stderr
            );
        }
    }

    assert_eq!(report.total_tests, 7, "soa_kit must have 7 tests");
    assert_eq!(
        report.passed_tests, 7,
        "all 7/7 soa_kit tests must pass natively"
    );
    assert_eq!(report.failed_tests, 0);

    let _ = fs::remove_dir_all(&work);
}

#[test]
fn json_kit_tests_native() {
    let root = repo_root();
    let sysroot = sysroot_dir();
    let work = fresh_temp_dir("json_kit");
    let pkg_copy = work.join("json_kit");
    copy_dir_recursive(&root.join("packages/json_kit"), &pkg_copy);
    // Point package.fl dependency paths back to real workspace packages if relative.
    let pkg_fl = pkg_copy.join("package.fl");
    if pkg_fl.is_file() {
        let text = fs::read_to_string(&pkg_fl).expect("read json_kit/package.fl");
        let patched = text.replace("\"../", &format!("\"{}/", root.join("packages").display()));
        fs::write(&pkg_fl, patched).expect("patch json_kit/package.fl");
    }

    let cache_dir = work.join("cache");
    let out_dir = work.join("out");

    // 1. Cold run: compile & run all 25 json_kit tests natively.
    let cold = test_path_fcu(
        &pkg_copy,
        &sysroot,
        &cache_dir,
        &out_dir,
        FcuBuildOptions::default(),
    )
    .expect("cold test_path_fcu must compile and run packages/json_kit");

    eprintln!(
        "[json_kit_tests_native cold] passed={}/{} units={} hits={} misses={} so_reused={} total={:.1}ms",
        cold.passed_tests,
        cold.total_tests,
        cold.mono_units_count,
        cold.codegen.cache_hits,
        cold.codegen.cache_misses,
        cold.shared_lib_reused,
        cold.total_ms,
    );
    for case in &cold.cases {
        if !case.passed {
            eprintln!(
                "  FAIL {} (exit={:?}): stdout={:?} stderr={:?}",
                case.name, case.exit_code, case.stdout, case.stderr
            );
        }
    }
    assert_eq!(cold.total_tests, 25, "json_kit must have 25 tests");
    assert_eq!(
        cold.passed_tests, 25,
        "all 25/25 json_kit tests must pass natively"
    );

    // 2. Edit a test in `src/conformance_tests.fl` and verify warm CGU + shared-lib reuse!
    let conf_path = pkg_copy.join("src/conformance_tests.fl");
    let mut conf_src = fs::read_to_string(&conf_path).expect("read conformance_tests.fl");
    conf_src.push_str("\n-- warm CGU cache test edit\n");
    fs::write(&conf_path, conf_src).expect("write edited conformance_tests.fl");

    let warm = test_path_fcu(
        &pkg_copy,
        &sysroot,
        &cache_dir,
        &out_dir,
        FcuBuildOptions::default(),
    )
    .expect("warm test_path_fcu must succeed after test edit");

    eprintln!(
        "[json_kit_tests_native warm] passed={}/{} hits={} misses={} so_reused={} cg+link={:.1}ms total={:.1}ms",
        warm.passed_tests,
        warm.total_tests,
        warm.codegen.cache_hits,
        warm.codegen.cache_misses,
        warm.shared_lib_reused,
        warm.codegen_and_link_ms,
        warm.total_ms,
    );
    for case in &warm.cases {
        if !case.passed {
            eprintln!(
                "  [warm FAIL] {} exit={:?} stdout={:?} stderr={:?}",
                case.name, case.exit_code, case.stdout, case.stderr
            );
        }
    }
    assert_eq!(warm.passed_tests, 25);
    assert!(
        warm.codegen.cache_hits > 0,
        "warm re-run after editing a test must hit cached library .flobj CGUs"
    );
    assert!(
        warm.shared_lib_reused,
        "warm re-run after editing only a test must reuse cached library .so"
    );

    let _ = fs::remove_dir_all(&work);
}

#[test]
fn complex_flurry_native() {
    let root = repo_root();
    let sysroot = sysroot_dir();
    let bench_pkg = root.join("tmp/json_bench/complex/flurry");
    if !bench_pkg.exists() {
        panic!("expected real benchmark package at {}", bench_pkg.display());
    }

    let work = fresh_temp_dir("complex_flurry");
    let cache_dir = work.join("cache");
    let exe_path = work.join("complex_flurry_bin");

    let report = build_path_fcu(
        &bench_pkg,
        &sysroot,
        &cache_dir,
        &exe_path,
        FcuBuildOptions::default(),
    )
    .expect("build_path_fcu must compile tmp/json_bench/complex/flurry/");

    eprintln!(
        "[complex_flurry_native] units={} drop_glues={} cgus={} fe={:.1}ms mono={:.1}ms cg+link={:.1}ms total={:.1}ms",
        report.mono_units_count,
        report.drop_glue_units_count,
        report.cgu_count,
        report.frontend_ms,
        report.mono_lower_ms,
        report.codegen_and_link_ms,
        report.total_ms,
    );

    let out = Command::new(&exe_path)
        .output()
        .expect("execute native complex_flurry binary");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "complex_flurry native binary failed (status={:?}):\nstdout: {stdout}\nstderr: {stderr}",
        out.status
    );
    assert!(
        stdout.contains("COMPLEX|flurry_json_kit|"),
        "expected COMPLEX|flurry_json_kit| benchmark rows in stdout, got:\n{stdout}"
    );

    let _ = fs::remove_dir_all(&work);
}
