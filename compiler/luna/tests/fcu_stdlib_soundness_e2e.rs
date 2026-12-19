//! End-to-end soundness regression tests for Stage-0 built-in libraries (`library/`).

mod common;

use common::shared_cache_dir;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

use fcu_iir::{LtoMode, OptimizationLevel};
use luna::fcu_driver::{FcuBuildOptions, build_path_fcu, check_path_fcu};

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

fn sysroot_dir() -> PathBuf {
    repo_root().join("library")
}

struct TempCaseDir {
    path: PathBuf,
}

impl TempCaseDir {
    fn new(label: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "luna-fcu-stdlib-sound-{label}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempCaseDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn check_case(dir: &Path, name: &str, src: &str) -> (usize, String) {
    let path = dir.join(format!("{name}.fl"));
    fs::write(&path, src).unwrap();
    match check_path_fcu(&path, &sysroot_dir(), shared_cache_dir(), 2) {
        Ok(rep) => (rep.error_count, rep.diagnostics.join("\n")),
        Err(err) => (1, err),
    }
}

fn build_and_run_output(dir: &Path, name: &str, src: &str, opt_level: OptimizationLevel) -> Output {
    let path = dir.join(format!("{name}.fl"));
    let bin = dir.join(format!("{name}_bin"));
    fs::write(&path, src).unwrap();
    build_path_fcu(
        &path,
        &sysroot_dir(),
        shared_cache_dir(),
        &bin,
        FcuBuildOptions {
            opt_level,
            lto_mode: LtoMode::None,
            jobs: 2,
            ..FcuBuildOptions::default()
        },
    )
    .unwrap_or_else(|e| panic!("expected `{name}` to build cleanly, got:\n{e}"));
    Command::new(&bin)
        .current_dir(dir)
        .output()
        .unwrap_or_else(|e| panic!("failed to run `{name}`: {e}"))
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

fn assert_aborted_nonzero(out: &Output, ctx: &str) {
    assert!(
        !out.status.success(),
        "{ctx}: expected non-zero / signal abort, but exited cleanly with {:?}\nstdout:\n{}\nstderr:\n{}",
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
}

/// Issue #0240: `VariadicArrayBuffer` must enforce strict sequential `push`,
/// consume `self` by value in `into_array`, preserve reachability, and never
/// expose raw `write_slot` arbitrary-index overwrites or double reads.
#[test]
fn issue_0240_variadic_array_buffer_safety() {
    let dir = TempCaseDir::new("0240");

    // 1. Old raw `write_slot` API is removed.
    let (errs, diag) = check_case(
        dir.path(),
        "no_write_slot",
        r#"
fn main() -> i32 {
    var dummy: u64 = 1u64;
    var buf = builtin.mem.VariadicArrayBuffer<*u64, 2>.uninit();
    buf.write_slot(1usize, dummy.ref);
    let arr = buf.into_array();
    arr[0usize].*.*.as(i32)
}
"#,
    );
    assert!(errs > 0, "expected `write_slot` to be rejected, got:\n{diag}");

    // 2. Calling `into_array()` twice is rejected as a use of moved affine value (`E7402`).
    let (errs, diag) = check_case(
        dir.path(),
        "double_into_array",
        r#"
use std.collections.Vec;

fn main() -> i32 {
    var v1 = Vec<u64>.new();
    var v2 = Vec<u64>.new();
    var buf = builtin.mem.VariadicArrayBuffer<Vec<u64>, 2>.uninit();
    buf.push(v1);
    buf.push(v2);
    let a1 = buf.into_array();
    let a2 = buf.into_array();
    let _ = a1;
    let _ = a2;
    0
}
"#,
    );
    assert!(
        errs > 0 && diag.contains("E7402"),
        "expected E7402 on second `into_array()`, got errs={errs}:\n{diag}"
    );

    // 3. Returning `into_array()` holding a local pointer is rejected with `E7306`.
    let (errs, diag) = check_case(
        dir.path(),
        "escape_ptr",
        r#"
fn forge() -> Array<*u64, 1> {
    var x: u64 = 1u64;
    var buf = builtin.mem.VariadicArrayBuffer<*u64, 1>.uninit();
    buf.push(x.ref);
    buf.into_array()
}
fn main() -> i32 {
    let a = forge();
    a[0usize].*.*.as(i32)
}
"#,
    );
    assert!(
        errs > 0 && diag.contains("E7306"),
        "expected E7306 when returning local pointer via `VariadicArrayBuffer.into_array`, got errs={errs}:\n{diag}"
    );

    // 4. Positive end-to-end check at O0 and O2: sequential push, partial-fill Drop,
    // variadic Slice collection, Array helpers (`from_fn`, `split_at`, `each_ref`).
    let ok_src = r#"
struct DropCount {
    acc: *i64,
    id: i64,
}

impl Drop for DropCount {
    fn drop(*self) {
        self.acc.*.* = self.acc.*.* + self.id.*;
    }
}

fn sum_slice(...xs: Slice<i32>) -> i32 {
    var acc: i32 = 0;
    var i: usize = 0;
    while i < xs.len() {
        acc = acc + xs[i].*;
        i = i + 1;
    }
    acc
}

fn partial_drop(acc: *i64) {
    var buf = builtin.mem.VariadicArrayBuffer<DropCount, 3>.uninit();
    buf.push(DropCount { acc: acc, id: 10i64 });
    buf.push(DropCount { acc: acc, id: 20i64 });
    let s = buf.as_slice();
    if s.len() != 2usize {
        builtin.control.runtime_abort();
    }
}

fn main() -> i32 {
    var sum: i64 = 0i64;
    partial_drop(sum.ref);
    let a = Array<i32, 3>.from_fn(|i: usize| -> i32 { (i + 1usize).as(i32) });
    let (l, r) = a.split_at<1usize, 2usize>();
    let total = sum_slice(l[0usize].*, r[0usize].*, r[1usize].*);
    let refs = r.each_ref();
    let ref_sum = refs[0usize].*.* + refs[1usize].*.*;
    if sum == 30i64 and total == 6 and ref_sum == 5 { 0 } else { 1 }
}
"#;
    assert_exit_zero(
        &build_and_run_output(dir.path(), "ok_o0", ok_src, OptimizationLevel::O0),
        "0240 ok O0",
    );
    assert_exit_zero(
        &build_and_run_output(dir.path(), "ok_o2", ok_src, OptimizationLevel::O2),
        "0240 ok O2",
    );

    // 5. Over-pushing beyond N traps cleanly.
    let overpush_src = r#"
fn main() -> i32 {
    var buf = builtin.mem.VariadicArrayBuffer<u64, 1>.uninit();
    buf.push(1u64);
    buf.push(2u64);
    0
}
"#;
    assert_aborted_nonzero(
        &build_and_run_output(dir.path(), "overpush", overpush_src, OptimizationLevel::O0),
        "0240 overpush trap",
    );

    // 6. Calling `into_array` before all N slots are initialized traps cleanly.
    let underinit_src = r#"
fn main() -> i32 {
    var buf = builtin.mem.VariadicArrayBuffer<u64, 2>.uninit();
    buf.push(1u64);
    let arr = buf.into_array();
    arr[0usize].*.as(i32)
}
"#;
    assert_aborted_nonzero(
        &build_and_run_output(dir.path(), "underinit", underinit_src, OptimizationLevel::O0),
        "0240 underinit trap",
    );
}
