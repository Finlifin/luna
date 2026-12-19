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

fn with_large_stack<F: FnOnce() + Send + 'static>(f: F) {
    std::thread::Builder::new()
        .stack_size(32 * 1024 * 1024)
        .spawn(f)
        .expect("spawn test thread")
        .join()
        .unwrap_or_else(|e| std::panic::resume_unwind(e));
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

/// Issue #0249: `Slice` and `Array` in-place element mutators (`swap`,
/// `swap_with_slice`, `reverse`, `rotate_left`, `rotate_right`,
/// `copy_from_slice`, `sort*`, `select_nth_unstable`) must declare
/// `outcomes ... kill(...)` so live interior enum payload views are rejected
/// with `E7302`.
#[test]
fn issue_0249_slice_and_array_mutators_kill_views() {
    with_large_stack(|| {
    let dir = TempCaseDir::new("0249");

    let cases: &[(&str, &str)] = &[
        (
            "slice_swap",
            r#"
enum TagPtr { num(usize), ptr(*u64) }
fn main() -> i32 {
    var x: u64 = 42u64;
    var arr = [TagPtr.num(0x4141414141414141usize), TagPtr.ptr(x.ref)];
    var s = arr.as_slice();
    arr[1] match {
        TagPtr.ptr(q) => {
            let _ = s.swap(0usize, 1usize);
            return q.*.*.as(i32);
        },
        TagPtr.num(_) => return 0,
    }
}
"#,
        ),
        (
            "array_swap",
            r#"
enum TagPtr { num(usize), ptr(*u64) }
fn main() -> i32 {
    var x: u64 = 42u64;
    var arr = [TagPtr.num(0x4141414141414141usize), TagPtr.ptr(x.ref)];
    arr[1] match {
        TagPtr.ptr(q) => {
            let _ = arr.swap(0usize, 1usize);
            return q.*.*.as(i32);
        },
        TagPtr.num(_) => return 0,
    }
}
"#,
        ),
        (
            "slice_reverse",
            r#"
enum TagPtr { num(usize), ptr(*u64) }
fn main() -> i32 {
    var x: u64 = 42u64;
    var arr = [TagPtr.num(0x4141414141414141usize), TagPtr.ptr(x.ref)];
    var s = arr.as_slice();
    arr[1] match {
        TagPtr.ptr(q) => {
            s.reverse();
            return q.*.*.as(i32);
        },
        TagPtr.num(_) => return 0,
    }
}
"#,
        ),
        (
            "array_reverse",
            r#"
enum TagPtr { num(usize), ptr(*u64) }
fn main() -> i32 {
    var x: u64 = 42u64;
    var arr = [TagPtr.num(0x4141414141414141usize), TagPtr.ptr(x.ref)];
    arr[1] match {
        TagPtr.ptr(q) => {
            arr.reverse();
            return q.*.*.as(i32);
        },
        TagPtr.num(_) => return 0,
    }
}
"#,
        ),
        (
            "slice_rotate_left",
            r#"
enum TagPtr { num(usize), ptr(*u64) }
fn main() -> i32 {
    var x: u64 = 42u64;
    var arr = [TagPtr.num(0x4141414141414141usize), TagPtr.ptr(x.ref)];
    var s = arr.as_slice();
    arr[1] match {
        TagPtr.ptr(q) => {
            s.rotate_left(1usize);
            return q.*.*.as(i32);
        },
        TagPtr.num(_) => return 0,
    }
}
"#,
        ),
        (
            "slice_rotate_right",
            r#"
enum TagPtr { num(usize), ptr(*u64) }
fn main() -> i32 {
    var x: u64 = 42u64;
    var arr = [TagPtr.num(0x4141414141414141usize), TagPtr.ptr(x.ref)];
    var s = arr.as_slice();
    arr[1] match {
        TagPtr.ptr(q) => {
            s.rotate_right(1usize);
            return q.*.*.as(i32);
        },
        TagPtr.num(_) => return 0,
    }
}
"#,
        ),
        (
            "slice_swap_with_slice_lhs",
            r#"
enum TagPtr { num(usize), ptr(*u64) }
fn main() -> i32 {
    var x: u64 = 42u64;
    var a = [TagPtr.ptr(x.ref)];
    var b = [TagPtr.num(0x4141414141414141usize)];
    var sa = a.as_slice();
    var sb = b.as_slice();
    a[0] match {
        TagPtr.ptr(q) => {
            let _ = sa.swap_with_slice(sb.ref);
            return q.*.*.as(i32);
        },
        TagPtr.num(_) => return 0,
    }
}
"#,
        ),
        (
            "slice_swap_with_slice_rhs",
            r#"
enum TagPtr { num(usize), ptr(*u64) }
fn main() -> i32 {
    var x: u64 = 42u64;
    var a = [TagPtr.num(0x4141414141414141usize)];
    var b = [TagPtr.ptr(x.ref)];
    var sa = a.as_slice();
    var sb = b.as_slice();
    b[0] match {
        TagPtr.ptr(q) => {
            let _ = sa.swap_with_slice(sb.ref);
            return q.*.*.as(i32);
        },
        TagPtr.num(_) => return 0,
    }
}
"#,
        ),
        (
            "slice_copy_from_slice",
            r#"
enum TagPtr { num(usize), ptr(*u64) }
derive Clone, Copy for TagPtr;
fn main() -> i32 {
    var x: u64 = 42u64;
    var a = [TagPtr.ptr(x.ref)];
    var b = [TagPtr.num(0x4141414141414141usize)];
    var sa = a.as_slice();
    var sb = b.as_slice();
    a[0] match {
        TagPtr.ptr(q) => {
            let _ = sa.copy_from_slice(sb);
            return q.*.*.as(i32);
        },
        TagPtr.num(_) => return 0,
    }
}
"#,
        ),
        (
            "slice_sort_unstable_by",
            r#"
enum TagPtr { num(usize), ptr(*u64) }
fn main() -> i32 {
    var x: u64 = 42u64;
    var arr = [TagPtr.num(0x4141414141414141usize), TagPtr.ptr(x.ref)];
    var s = arr.as_slice();
    arr[1] match {
        TagPtr.ptr(q) => {
            s.sort_unstable_by(|_a: *TagPtr, _b: *TagPtr| -> Order { .greater });
            return q.*.*.as(i32);
        },
        TagPtr.num(_) => return 0,
    }
}
"#,
        ),
        (
            "slice_sort_by",
            r#"
enum TagPtr { num(usize), ptr(*u64) }
fn main() -> i32 {
    var x: u64 = 42u64;
    var arr = [TagPtr.num(0x4141414141414141usize), TagPtr.ptr(x.ref)];
    var s = arr.as_slice();
    arr[1] match {
        TagPtr.ptr(q) => {
            s.sort_by(|_a: *TagPtr, _b: *TagPtr| -> Order { .greater });
            return q.*.*.as(i32);
        },
        TagPtr.num(_) => return 0,
    }
}
"#,
        ),
    ];

    for (name, src) in cases {
        let (errs, diag) = check_case(dir.path(), name, src);
        assert!(
            errs > 0 && diag.contains("E7302"),
            "case `{name}`: expected E7302 invalidation, got errs={errs}:\n{diag}"
        );
    }

    // Positive end-to-end check at O0 and O2: normal mutation without stale views.
    let ok_src = r#"
fn main() -> i32 {
    var arr = [3i32, 1i32, 4i32, 2i32];
    let _ = arr.swap(0usize, 1usize);
    arr.reverse();
    var s = arr.as_slice();
    s.rotate_left(1usize);
    s.rotate_right(1usize);
    s.sort();
    var other = [10i32, 20i32, 30i32, 40i32];
    var s2 = other.as_slice();
    let _ = s.swap_with_slice(s2.ref);
    let _ = s.copy_from_slice(s2);
    s.sort_unstable();
    let mid = s.select_nth_unstable(2usize);
    let ok = mid match {
        (_, p, _)? => p.* == 3i32,
        null => false,
    };
    if ok { 0 } else { 1 }
}
"#;
    assert_exit_zero(
        &build_and_run_output(dir.path(), "ok_o0", ok_src, OptimizationLevel::O0),
        "0249 ok O0",
    );
    assert_exit_zero(
        &build_and_run_output(dir.path(), "ok_o2", ok_src, OptimizationLevel::O2),
        "0249 ok O2",
    );
    });
}

/// Issue #0222: `std.os.linux.fcntl`, `std.os.linux.close`, and
/// `std.os.unix.close` must require `unsafe` so safe code cannot perform
/// kernel-assisted raw-pointer writes (`F_GETLK`) or hijack owned file
/// descriptors.
#[test]
fn issue_0222_linux_unix_fcntl_and_close_require_unsafe() {
    with_large_stack(|| {
        let dir = TempCaseDir::new("0222");

        let (errs, diag) = check_case(
            dir.path(),
            "safe_linux_fcntl",
            r#"
use std.os.linux;
use std.collections.Vec;

fn main() -> i32 {
    var buf = Vec<u8>.new();
    buf.push(1u8);
    let _ = linux.fcntl(0, 5, buf.as_addr().as(u64));
    0
}
"#,
        );
        assert!(
            errs > 0 && diag.contains("E2262"),
            "expected E2262 on safe `linux.fcntl`, got errs={errs}:\n{diag}"
        );

        let (errs, diag) = check_case(
            dir.path(),
            "safe_linux_close",
            r#"
use std.os.linux;

fn main() -> i32 {
    let _ = linux.close(999);
    0
}
"#,
        );
        assert!(
            errs > 0 && diag.contains("E2262"),
            "expected E2262 on safe `linux.close`, got errs={errs}:\n{diag}"
        );

        let (errs, diag) = check_case(
            dir.path(),
            "safe_unix_close",
            r#"
use std.os.unix;

fn main() -> i32 {
    let _ = unix.close(999);
    0
}
"#,
        );
        assert!(
            errs > 0 && diag.contains("E2262"),
            "expected E2262 on safe `unix.close`, got errs={errs}:\n{diag}"
        );

        // Positive: safe `File` and `UnixStream` + `unsafe { linux.fcntl / close }` still work.
        let ok_src = r#"
use std.net.UnixStream;
use std.os.linux;

fn main() -> i32 {
    let (a, b) = UnixStream.pair() match {
        p! => p,
        error _ => return 1,
    };
    let flags = unsafe { linux.fcntl(a.as_raw_fd().as(i32), linux.F_GETFL, 0u64) };
    let _ = b;
    if flags >= 0i64 { 0 } else { 2 }
}
"#;
        assert_exit_zero(
            &build_and_run_output(dir.path(), "ok_o0", ok_src, OptimizationLevel::O0),
            "0222 ok O0",
        );
        assert_exit_zero(
            &build_and_run_output(dir.path(), "ok_o2", ok_src, OptimizationLevel::O2),
            "0222 ok O2",
        );
    });
}

/// Issue #0104: `IoSlice`/`IoSliceMut` must gate `from_raw_parts` behind
/// `unsafe fn`, carry `&slice`/`&text` reachability through `Slice<u8>` so
/// dangling local escapes (`E7306`) and stale backing buffers (`E7302`) are
/// rejected, while preserving Linux `struct iovec` ABI compatibility.
#[test]
fn issue_0104_ioslice_reachability_and_unsafe_raw_parts() {
    with_large_stack(|| {
        let dir = TempCaseDir::new("0104");

        // 1. Safe `IoSlice.from_raw_parts` and `IoSliceMut.from_raw_parts` rejected (`E2262`).
        for (name, src) in [
            (
                "raw_parts_ro",
                r#"
use std.io.IoSlice;
fn main() -> i32 {
    let _ = IoSlice.from_raw_parts(0x1000usize, 8usize);
    0
}
"#,
            ),
            (
                "raw_parts_mut",
                r#"
use std.io.IoSliceMut;
fn main() -> i32 {
    let _ = IoSliceMut.from_raw_parts(0x1000usize, 8usize);
    0
}
"#,
            ),
        ] {
            let (errs, diag) = check_case(dir.path(), name, src);
            assert!(
                errs > 0 && diag.contains("E2262"),
                "case `{name}`: expected E2262, got errs={errs}:\n{diag}"
            );
        }

        // 2. Dangling `IoSlice`/`IoSliceMut` escaping local backing buffers rejected (`E7306`).
        for (name, src) in [
            (
                "escape_from_str",
                r#"
use std.io.IoSlice;
use std.string.String;
fn make_dangling() -> IoSlice {
    var s = String.from_str("AAAAAAAAAAAAAAAA");
    IoSlice.from_str(s.as_str())
}
fn main() -> i32 {
    let iov = make_dangling();
    iov.len().as(i32)
}
"#,
            ),
            (
                "escape_from_slice",
                r#"
use std.io.IoSlice;
fn make_dangling() -> IoSlice {
    var arr = [65u8, 66u8, 67u8, 68u8];
    IoSlice.from_slice(arr.as_slice())
}
fn main() -> i32 {
    let iov = make_dangling();
    iov.len().as(i32)
}
"#,
            ),
            (
                "escape_mut_from_slice",
                r#"
use std.io.IoSliceMut;
use std.collections.Vec;
fn make_dangling() -> IoSliceMut {
    var v = Vec<u8>.new();
    v.push(65u8);
    IoSliceMut.from_slice(v.as_slice())
}
fn main() -> i32 {
    let iov = make_dangling();
    iov.len().as(i32)
}
"#,
            ),
        ] {
            let (errs, diag) = check_case(dir.path(), name, src);
            assert!(
                errs > 0 && diag.contains("E7306"),
                "case `{name}`: expected E7306, got errs={errs}:\n{diag}"
            );
        }

        // 3. Clearing backing `String` invalidates `Vec<IoSlice>` passed to `write_vectored` (`E7302`).
        let (errs, diag) = check_case(
            dir.path(),
            "stale_vec_ioslice",
            r#"
use std.io.IoSlice;
use std.collections.Vec;
use std.net.UnixStream;
use std.string.String;

fn main() -> i32 {
    var s = String.from_str("AAAAAAAAAAAAAAAA");
    let iov = IoSlice.from_str(s.as_str());
    var iovs = Vec<IoSlice>.new();
    iovs.push(iov);
    s.clear();
    let (a, _b) = UnixStream.pair() match {
        p! => p,
        error _ => return 1,
    };
    let _ = a.write_vectored(iovs.as_slice());
    0
}
"#,
        );
        assert!(
            errs > 0 && diag.contains("E7302"),
            "expected E7302 on stale Vec<IoSlice> after s.clear(), got errs={errs}:\n{diag}"
        );

        // 4. Positive O0/O2 roundtrip via `UnixStream.pair()` verifying exact iovec ABI.
        let ok_src = r#"
use std.io.{IoSlice, IoSliceMut};
use std.net.UnixStream;
use std.string.String;

fn main() -> i32 {
    let (a, b) = UnixStream.pair() match {
        p! => p,
        error _ => return 1,
    };
    let s = String.from_str("hello");
    var tail = [33u8, 63u8];
    var wiovs = [IoSlice.from_str(s.as_str()), IoSlice.from_slice(tail.as_slice())];
    let wn = a.write_vectored(wiovs.as_slice()) match {
        n! => n,
        error _ => return 2,
    };
    if wn != 7usize { return 3; }

    var r1 = [0u8, 0u8, 0u8];
    var r2 = [0u8, 0u8, 0u8, 0u8];
    var riovs = [IoSliceMut.from_slice(r1.as_slice()), IoSliceMut.from_slice(r2.as_slice())];
    let rn = b.read_vectored(riovs.as_slice()) match {
        n! => n,
        error _ => return 4,
    };
    if rn != 7usize { return 5; }
    if r1[0usize].* == 104u8 and r1[2usize].* == 108u8 and r2[2usize].* == 33u8 and r2[3usize].* == 63u8 {
        0
    } else {
        6
    }
}
"#;
        assert_exit_zero(
            &build_and_run_output(dir.path(), "ok_o0", ok_src, OptimizationLevel::O0),
            "0104 ok O0",
        );
        assert_exit_zero(
            &build_and_run_output(dir.path(), "ok_o2", ok_src, OptimizationLevel::O2),
            "0104 ok O2",
        );
    });
}

/// Issues #0137, #0174, #0191, #0241 (DR-0012):
/// - `Allocator` is `pub unsafe trait` (safe `impl Allocator` rejected).
/// - `RawBlock.from_raw_parts` requires `unsafe`.
/// - Bulk reclamation (`reset`/`reset_retain`/`rewind`) on `ArenaAllocator`,
///   `FixedBufferAllocator`, `PoolAllocator`, `ScratchAllocator`, and
///   `CursorAllocator` requires `unsafe`.
/// - `CursorAllocator.allocate` rejects alignment wraparound instead of
///   returning NULL `0x0` or corrupting `cursor_addr`.
/// - `Box.{into_raw, leak}` declare `&alloc *T` reachability and still allow
///   escaping allocations from global `DefaultAllocator.default`.
#[test]
fn issue_0137_0174_0191_0241_dr0012_allocator_safety() {
    with_large_stack(|| {
        let dir = TempCaseDir::new("dr0012");

        // 1. Safe `impl Allocator` is rejected because `Allocator` is an `unsafe trait`.
        let (errs, diag) = check_case(
            dir.path(),
            "safe_impl_allocator",
            r#"
use std.mem.{AllocErr, Allocator, Layout, RawBlock};

struct BadAlloc {}

impl Allocator for BadAlloc {
    fn allocate(*self, _layout: Layout) -> !AllocErr RawBlock {
        error AllocErr.OutOfMemory
    }
    fn allocate_zeroed(*self, _layout: Layout) -> !AllocErr RawBlock {
        error AllocErr.OutOfMemory
    }
    unsafe fn deallocate(*self, _block: RawBlock) {}
    unsafe fn reallocate(*self, _block: RawBlock, _new_layout: Layout) -> !AllocErr RawBlock {
        error AllocErr.OutOfMemory
    }
}

fn main() -> i32 { 0 }
"#,
        );
        assert!(
            errs > 0,
            "expected safe `impl Allocator` to be rejected, got:\n{diag}"
        );

        // 2. Safe `RawBlock.from_raw_parts` is rejected (`E2262`).
        let (errs, diag) = check_case(
            dir.path(),
            "safe_raw_block",
            r#"
use std.mem.{Layout, RawBlock};
fn main() -> i32 {
    let l? = Layout.of(u64) else { return 1; }
    let _ = RawBlock.from_raw_parts(0x1000usize, l);
    0
}
"#,
        );
        assert!(
            errs > 0 && diag.contains("E2262"),
            "expected E2262 on safe `RawBlock.from_raw_parts`, got errs={errs}:\n{diag}"
        );

        // 3. Safe bulk `reset` / `reset_retain` / `rewind` rejected (`E2262`).
        let bulk_cases: &[(&str, &str)] = &[
            (
                "arena_reset",
                r#"
use std.mem.ArenaAllocator;
fn main() -> i32 {
    var a = ArenaAllocator.new();
    a.reset();
    0
}
"#,
            ),
            (
                "arena_reset_retain",
                r#"
use std.mem.ArenaAllocator;
fn main() -> i32 {
    var a = ArenaAllocator.new();
    a.reset_retain();
    0
}
"#,
            ),
            (
                "arena_rewind",
                r#"
use std.mem.ArenaAllocator;
fn main() -> i32 {
    var a = ArenaAllocator.new();
    let m = a.mark();
    a.rewind(m);
    0
}
"#,
            ),
            (
                "fixed_reset",
                r#"
use std.mem.{FixedBufferAllocator, Layout, RawBlock};
fn main() -> i32 {
    var buf = Array<u8, 64>.from_repeat(0u8);
    let l? = Layout.new(64u64, 1u64) else { return 1; }
    var a = unsafe { FixedBufferAllocator.from_raw_block(RawBlock.from_raw_parts(builtin.mem.ptr_addr(buf.as_ptr()), l)) };
    a.reset();
    0
}
"#,
            ),
            (
                "fixed_rewind",
                r#"
use std.mem.{FixedBufferAllocator, Layout, RawBlock};
fn main() -> i32 {
    var buf = Array<u8, 64>.from_repeat(0u8);
    let l? = Layout.new(64u64, 1u64) else { return 1; }
    var a = unsafe { FixedBufferAllocator.from_raw_block(RawBlock.from_raw_parts(builtin.mem.ptr_addr(buf.as_ptr()), l)) };
    let m = a.mark();
    a.rewind(m);
    0
}
"#,
            ),
            (
                "pool_reset",
                r#"
use std.mem.PoolAllocator;
fn main() -> i32 {
    var p = PoolAllocator<i32>.new();
    p.reset();
    0
}
"#,
            ),
            (
                "pool_reset_retain",
                r#"
use std.mem.PoolAllocator;
fn main() -> i32 {
    var p = PoolAllocator<i32>.new();
    p.reset_retain();
    0
}
"#,
            ),
            (
                "scratch_reset",
                r#"
use std.mem.ScratchAllocator;
fn main() -> i32 {
    var buf = Array<u8, 64>.from_repeat(0u8);
    var s = unsafe { ScratchAllocator.from_raw_parts(builtin.mem.ptr_addr(buf.as_ptr()), 64usize) };
    s.reset();
    0
}
"#,
            ),
            (
                "scratch_rewind",
                r#"
use std.mem.ScratchAllocator;
fn main() -> i32 {
    var buf = Array<u8, 64>.from_repeat(0u8);
    var s = unsafe { ScratchAllocator.from_raw_parts(builtin.mem.ptr_addr(buf.as_ptr()), 64usize) };
    let m = s.mark();
    s.rewind(m);
    0
}
"#,
            ),
            (
                "cursor_reset",
                r#"
use std.mem.CursorAllocator;
fn main() -> i32 {
    var buf = Array<u8, 64>.from_repeat(0u8);
    var c = unsafe { CursorAllocator.from_raw_parts(builtin.mem.ptr_addr(buf.as_ptr()), 64usize) };
    c.reset();
    0
}
"#,
            ),
        ];

        for (name, src) in bulk_cases {
            let (errs, diag) = check_case(dir.path(), name, src);
            assert!(
                errs > 0 && diag.contains("E2262"),
                "case `{name}`: expected E2262, got errs={errs}:\n{diag}"
            );
        }

        // 4. Positive O0/O2: CursorAllocator alignment wraparound returns OutOfMemory
        // (never NULL 0x0 or corrupted pos), unsafe reset works, and global Box.leak escapes.
        let ok_src = r#"
use std.mem.{Allocator, Box, CursorAllocator, Layout};

fn leak_global() -> *i32 {
    let b = Box<i32>.new(42);
    b.leak()
}

fn main() -> i32 {
    -- #0241 alignment wraparound near usize::MAX must return OutOfMemory, not 0x0!
    let hi_base: usize = 0xFFFFFFFFFFFFFF01usize;
    var hi_cur = unsafe { CursorAllocator.from_raw_parts(hi_base, 128usize) };
    let big_layout? = Layout.new(8u64, 256u64) else { return 1; }
    let wrap_rejected = hi_cur.allocate(big_layout) match {
        _! => false,
        error _ => true,
    };
    if not wrap_rejected or hi_cur.cursor_addr() != hi_base {
        return 2;
    }

    -- Normal CursorAllocator + unsafe reset + global Box.leak.
    var backing = Array<u8, 256>.from_repeat(0u8);
    let base = unsafe { builtin.mem.ptr_addr(backing.as_ptr()) };
    var cur = unsafe { CursorAllocator.from_raw_parts(base, 256usize) };
    do {
        let b = Box<u64, .A = CursorAllocator, .allocator = cur.ref>.try_new(77u64) match {
            v! => v,
            error _ => return 3,
        };
        if b.into_inner() != 77u64 { return 4; }
    };
    unsafe { cur.reset(); }
    if cur.used() != 0usize { return 5; }

    let leaked = leak_global();
    if leaked.* == 42 { 0 } else { 6 }
}
"#;
        assert_exit_zero(
            &build_and_run_output(dir.path(), "ok_o0", ok_src, OptimizationLevel::O0),
            "dr0012 ok O0",
        );
        assert_exit_zero(
            &build_and_run_output(dir.path(), "ok_o2", ok_src, OptimizationLevel::O2),
            "dr0012 ok O2",
        );
    });
}

/// Issue #0285: `std.sync.Barrier.wait` must serialize `(count, generation_id)`
/// under `Mutex<BarrierState>` + `Condvar` so there are no duplicate leaders,
/// premature barrier releases, lost arrivals, or deadlocks across reuse and
/// `k > n` concurrent arrivals.
#[test]
fn issue_0285_barrier_wait_no_race_deadlock_or_dup_leader() {
    with_large_stack(|| {
        let dir = TempCaseDir::new("0285");

        let src = r#"
use std.mem.Arc;
use std.sync.Barrier;
use std.sync.atomics.{AtomicUsize, AtomicOrdering};
use std.sync.thread;

fn worker_4x200(b: Arc<Barrier>, leaders: Arc<AtomicUsize>, stage: Arc<AtomicUsize>) -> i32 {
    var r: usize = 0usize;
    while r < 200usize {
        let _ = unsafe { stage.as_ptr().fetch_add(1usize, AtomicOrdering.acq_rel) };
        let res = unsafe { b.as_ptr().wait() };
        let seen = unsafe { stage.as_ptr().load(AtomicOrdering.acquire) };
        if seen < (r + 1usize) * 4usize {
            return 77;
        }
        if res.is_leader() {
            let _ = unsafe { leaders.as_ptr().fetch_add(1usize, AtomicOrdering.acq_rel) };
        }
        r = r + 1usize;
    }
    0
}

fn worker_race_pair(b: Arc<Barrier>, leaders: Arc<AtomicUsize>) -> i32 {
    let res = unsafe { b.as_ptr().wait() };
    if res.is_leader() {
        let _ = unsafe { leaders.as_ptr().fetch_add(1usize, AtomicOrdering.acq_rel) };
    }
    0
}

fn main() -> i32 {
    let b4 = Arc<Barrier>.new(Barrier.new(4usize));
    let l4 = Arc<AtomicUsize>.new(AtomicUsize.new(0usize));
    let st = Arc<AtomicUsize>.new(AtomicUsize.new(0usize));
    let b4_1 = b4.clone(); let l4_1 = l4.clone(); let st_1 = st.clone();
    let b4_2 = b4.clone(); let l4_2 = l4.clone(); let st_2 = st.clone();
    let b4_3 = b4.clone(); let l4_3 = l4.clone(); let st_3 = st.clone();
    let b4_4 = b4.clone(); let l4_4 = l4.clone(); let st_4 = st.clone();
    let h1 = thread.spawn(|| -> i32 { worker_4x200(b4_1, l4_1, st_1) }) match { ok! => ok, error _ => return 11 };
    let h2 = thread.spawn(|| -> i32 { worker_4x200(b4_2, l4_2, st_2) }) match { ok! => ok, error _ => return 12 };
    let h3 = thread.spawn(|| -> i32 { worker_4x200(b4_3, l4_3, st_3) }) match { ok! => ok, error _ => return 13 };
    let h4 = thread.spawn(|| -> i32 { worker_4x200(b4_4, l4_4, st_4) }) match { ok! => ok, error _ => return 14 };
    let r1 = h1.join() match { v! => v, error _ => return 15 };
    let r2 = h2.join() match { v! => v, error _ => return 16 };
    let r3 = h3.join() match { v! => v, error _ => return 17 };
    let r4 = h4.join() match { v! => v, error _ => return 18 };
    if r1 != 0 or r2 != 0 or r3 != 0 or r4 != 0 { return 19; }
    if unsafe { l4.as_ptr().load(AtomicOrdering.acquire) } != 200usize { return 20; }

    let b2 = Arc<Barrier>.new(Barrier.new(2usize));
    let l2 = Arc<AtomicUsize>.new(AtomicUsize.new(0usize));
    var iter: usize = 0usize;
    while iter < 20usize {
        let p1 = b2.clone(); let lp1 = l2.clone();
        let p2 = b2.clone(); let lp2 = l2.clone();
        let p3 = b2.clone(); let lp3 = l2.clone();
        let p4 = b2.clone(); let lp4 = l2.clone();
        let t1 = thread.spawn(|| -> i32 { worker_race_pair(p1, lp1) }) match { ok! => ok, error _ => return 31 };
        let t2 = thread.spawn(|| -> i32 { worker_race_pair(p2, lp2) }) match { ok! => ok, error _ => return 32 };
        let t3 = thread.spawn(|| -> i32 { worker_race_pair(p3, lp3) }) match { ok! => ok, error _ => return 33 };
        let t4 = thread.spawn(|| -> i32 { worker_race_pair(p4, lp4) }) match { ok! => ok, error _ => return 34 };
        let _ = t1.join();
        let _ = t2.join();
        let _ = t3.join();
        let _ = t4.join();
        iter = iter + 1usize;
    }
    if unsafe { l2.as_ptr().load(AtomicOrdering.acquire) } != 40usize { return 35; }
    0
}
"#;
        assert_exit_zero(
            &build_and_run_output(dir.path(), "barrier_o0", src, OptimizationLevel::O0),
            "0285 barrier O0",
        );
        assert_exit_zero(
            &build_and_run_output(dir.path(), "barrier_o2", src, OptimizationLevel::O2),
            "0285 barrier O2",
        );
    });
}

/// Issue #0220: `VecDeque<Zst>[idx]` must not trap with `SIGILL` (`cap == 0`
/// is the valid ZST invariant) and `as_slices()` must use non-null aligned
/// `Type.align_of(T)` rather than `0usize`.
#[test]
fn issue_0220_vecdeque_zst_index_and_as_slices() {
    with_large_stack(|| {
        let dir = TempCaseDir::new("0220");

        let src = r#"
use std.collections.VecDeque;

^attrs.compilation.inline_never
fn test_zst_deque() -> i32 {
    var d = VecDeque<void>.new();
    d.push_back(());
    d.push_back(());
    let p0: *void = d[0usize];
    let p1: *void = d[1usize];
    let slices = d.as_slices();
    let addr0 = unsafe { builtin.mem.ptr_addr(p0) };
    let addr1 = unsafe { builtin.mem.ptr_addr(p1) };
    if d.len() == 2usize and slices.len() == 2usize and addr0 != 0usize and addr1 != 0usize {
        0
    } else {
        1
    }
}

fn main() -> i32 {
    test_zst_deque()
}
"#;
        assert_exit_zero(
            &build_and_run_output(dir.path(), "zst_o0", src, OptimizationLevel::O0),
            "0220 zst O0",
        );
        assert_exit_zero(
            &build_and_run_output(dir.path(), "zst_o2", src, OptimizationLevel::O2),
            "0220 zst O2",
        );
    });
}

/// Issue #0250: `String` must not implement safe `AsRef<Vec<u8>>` (which would
/// expose a writable `*Vec<u8>` breaking the UTF-8 invariant); mutable backing
/// access is gated behind `unsafe fn as_mut_vec`.
#[test]
fn issue_0250_string_no_safe_as_ref_vec_u8() {
    with_large_stack(|| {
        let dir = TempCaseDir::new("0250");

        let (errs, diag) = check_case(
            dir.path(),
            "as_ref_vec_rejected",
            r#"
use std.collections.Vec;
use std.string.String;

fn main() -> i32 {
    var s = String.from_str("hello");
    let raw_vec = s.as(AsRef<Vec<u8>>).as_ref();
    raw_vec.push(0xFFu8);
    0
}
"#,
        );
        assert!(
            errs > 0,
            "expected `String.as(AsRef<Vec<u8>>)` to be rejected, got:\n{diag}"
        );

        let (errs, diag) = check_case(
            dir.path(),
            "safe_as_mut_vec_rejected",
            r#"
use std.string.String;

fn main() -> i32 {
    var s = String.from_str("hello");
    let _ = s.as_mut_vec();
    0
}
"#,
        );
        assert!(
            errs > 0 && diag.contains("E2262"),
            "expected E2262 on safe `String.as_mut_vec()`, got errs={errs}:\n{diag}"
        );

        let ok_src = r#"
use std.string.String;

fn main() -> i32 {
    var s = String.from_str("hi");
    unsafe {
        s.as_mut_vec().push(33u8);
    }
    if s.is_valid_utf8() and s.len() == 3usize { 0 } else { 1 }
}
"#;
        assert_exit_zero(
            &build_and_run_output(dir.path(), "ok_o0", ok_src, OptimizationLevel::O0),
            "0250 ok O0",
        );
        assert_exit_zero(
            &build_and_run_output(dir.path(), "ok_o2", ok_src, OptimizationLevel::O2),
            "0250 ok O2",
        );
    });
}

/// Issue #0209: `MpscSender.try_send` and `MpmcSender.try_send` must transfer
/// ZST ownership with `builtin.mem.forget(value)` rather than dropping `value`
/// on send (preventing double-drop on receive or channel teardown).
#[test]
fn issue_0209_channel_zst_send_does_not_drop_on_send() {
    with_large_stack(|| {
        let dir = TempCaseDir::new("0209");

        // Type/effect verification of ZST Drop channel roundtrip (native build
        // of `TrySendErr<ZstDrop>` awaits backend #0208).
        let (errs, diag) = check_case(
            dir.path(),
            "zst_drop_check",
            r#"
use std.sync.atomics.{AtomicOrdering, AtomicU64, static_atomic_u64};
use std.sync.{mpsc_channel, mpmc_channel, Send};

static MPSC_DROPS: AtomicU64 = static_atomic_u64(0u64);
static MPMC_DROPS: AtomicU64 = static_atomic_u64(0u64);

struct ZstDropMpsc {}
unsafe impl Send for ZstDropMpsc {}
impl Drop for ZstDropMpsc {
    fn drop(*self) { let _ = MPSC_DROPS.fetch_add(1u64, AtomicOrdering.acq_rel); }
}

struct ZstDropMpmc {}
unsafe impl Send for ZstDropMpmc {}
impl Drop for ZstDropMpmc {
    fn drop(*self) { let _ = MPMC_DROPS.fetch_add(1u64, AtomicOrdering.acq_rel); }
}

fn main() -> i32 {
    let (tx, rx) = mpsc_channel<ZstDropMpsc>();
    let _ = tx.try_send(ZstDropMpsc {});
    let _ = rx.try_recv();
    let (tx2, rx2) = mpmc_channel<ZstDropMpmc>(4usize);
    let _ = tx2.try_send(ZstDropMpmc {});
    let _ = rx2.try_recv();
    0
}
"#,
        );
        assert_eq!(errs, 0, "expected ZST Drop channel check to pass, got:\n{diag}");

        // End-to-end O0/O2 execution for ZST `void` and non-ZST `Drop` values.
        let ok_src = r#"
use std.sync.atomics.{AtomicOrdering, AtomicU64, static_atomic_u64};
use std.sync.{mpsc_channel, mpmc_channel, Send};

static BOX_DROPS: AtomicU64 = static_atomic_u64(0u64);

struct CountDrop {
    tag: u64,
}
unsafe impl Send for CountDrop {}
impl Drop for CountDrop {
    fn drop(*self) {
        let _ = BOX_DROPS.fetch_add(1u64, AtomicOrdering.acq_rel);
    }
}

fn main() -> i32 {
    do {
        let (tx, rx) = mpsc_channel<void>();
        tx.try_send(())! { _ => return 1, };
        let _ = rx.try_recv()! { _ => return 2, };
    };
    do {
        let (tx2, rx2) = mpmc_channel<void>(4usize);
        tx2.try_send(())! { _ => return 3, };
        let _ = rx2.try_recv()! { _ => return 4, };
    };
    do {
        let (tx3, rx3) = mpsc_channel<CountDrop>();
        tx3.try_send(CountDrop { tag: 1u64 })! { _ => return 5, };
        let v = rx3.try_recv()! { _ => return 6, };
        let _ = v;
    };
    do {
        let (tx4, rx4) = mpmc_channel<CountDrop>(4usize);
        tx4.try_send(CountDrop { tag: 2u64 })! { _ => return 7, };
        let v2 = rx4.try_recv()! { _ => return 8, };
        let _ = v2;
    };
    if BOX_DROPS.load(AtomicOrdering.acquire) == 2u64 { 0 } else { 9 }
}
"#;
        assert_exit_zero(
            &build_and_run_output(dir.path(), "ok_o0", ok_src, OptimizationLevel::O0),
            "0209 ok O0",
        );
        assert_exit_zero(
            &build_and_run_output(dir.path(), "ok_o2", ok_src, OptimizationLevel::O2),
            "0209 ok O2",
        );
    });
}

/// Issue #0201: `std.sync.stm` must retain `TVarCell<T>` via atomic refcounting
/// across active `Tx.reads`/`Tx.writes` so dropping a local `TVar` inside
/// `atomically` cannot cause heap UAF, double-free, or address-reuse type
/// confusion (`SIGSEGV`).
#[test]
fn issue_0201_stm_refcounted_tvar_cell_prevents_uaf_and_type_confusion() {
    with_large_stack(|| {
        let dir = TempCaseDir::new("0201");

        let src = r#"
use std.sync.{Send, Sync};
use std.mem.Box;
use std.sync.stm.{StmErr, TVar, Tx, atomically};
use std.sync.atomics.{AtomicOrdering, AtomicU32, static_atomic_u32};

static DROPS: AtomicU32 = static_atomic_u32(0u32);

struct TrackBox {
    b: Box<i32>,
}

impl Clone for TrackBox {
    fn clone(*self) -> Self {
        TrackBox { b: Box<i32>.new(self.b.get()) }
    }
}

impl Drop for TrackBox {
    fn drop(*self) {
        let _ = DROPS.fetch_add(1u32, AtomicOrdering.relaxed);
    }
}

unsafe impl Send for TrackBox {}
unsafe impl Sync for TrackBox {}

struct FakeWords {
    w0: usize,
    w1: usize,
    w2: usize,
}
derive Clone, Copy for FakeWords;
unsafe impl Send for FakeWords {}
unsafe impl Sync for FakeWords {}

struct RealBox {
    bx: Box<u64>,
}
impl Clone for RealBox {
    fn clone(*self) -> Self {
        RealBox { bx: Box<u64>.new(self.bx.get()) }
    }
}
unsafe impl Send for RealBox {}
unsafe impl Sync for RealBox {}

fn main() -> i32 {
    let d_before = DROPS.load(AtomicOrdering.acquire);
    let r = atomically(|tx: *Tx| -> !StmErr i32 {
        do {
            let local_tv = TVar<TrackBox>.new(TrackBox { b: Box<i32>.new(111) });
            tx.write(local_tv.ref, TrackBox { b: Box<i32>.new(222) })!;
        };
        42
    });
    let d_after = DROPS.load(AtomicOrdering.acquire);
    if r != 42 or (d_after - d_before) != 2u32 {
        return 1;
    }

    let r2 = atomically(|tx: *Tx| -> !StmErr u64 {
        do {
            let tv1 = TVar<FakeWords>.new(FakeWords { w0: 1usize, w1: 2usize, w2: 3usize });
            tx.write(tv1.ref, FakeWords { w0: 0x4141414141414141usize, w1: 8usize, w2: 8usize })!;
        };
        let tv2 = TVar<RealBox>.new(RealBox { bx: Box<u64>.new(99u64) });
        let got = tx.read(tv2.ref)!;
        got.bx.get()
    });
    if r2 != 99u64 { 2 } else { 0 }
}
"#;
        assert_exit_zero(
            &build_and_run_output(dir.path(), "stm_o0", src, OptimizationLevel::O0),
            "0201 stm O0",
        );
        assert_exit_zero(
            &build_and_run_output(dir.path(), "stm_o2", src, OptimizationLevel::O2),
            "0201 stm O2",
        );
    });
}

/// Issues #0071, #0175, #0189, #0210:
/// - `Rc.{as_ptr, with_ref}` require `unsafe`; safe code uses `RcRef<T>`,
///   `get`, `clone_inner`, or unique `get_mut` (invalidated by `Rc.clone` with
///   `E7302`, matching `Arc`).
/// - `Mutex.get_mut`, `RwLock.get_mut`, `RwLockReadGuard.as_ptr`,
///   `OnceLock.{take, get, get_or_init, get_or_try_init, with_ref}`, and
///   `LazyLock.{force, get, with_ref}` require `unsafe`; safe read-only value
///   accessors work without `unsafe`.
#[test]
fn issue_0071_0175_0189_0210_rc_and_locks_shared_mut_safety() {
    with_large_stack(|| {
        let dir = TempCaseDir::new("rc_locks");

        let unsafe_cases: &[(&str, &str)] = &[
            (
                "rc_as_ptr",
                r#"
use std.mem.Rc;
fn main() -> i32 {
    let r = Rc<i32>.new(10);
    r.as_ptr().*
}
"#,
            ),
            (
                "rc_with_ref",
                r#"
use std.mem.Rc;
fn main() -> i32 {
    let r = Rc<i32>.new(10);
    r.with_ref(|p: *i32| -> i32 { p.* })
}
"#,
            ),
            (
                "mutex_get_mut",
                r#"
use std.sync.Mutex;
fn main() -> i32 {
    let m = Mutex<i32>.new(10);
    m.get_mut().* = 20;
    0
}
"#,
            ),
            (
                "rwlock_get_mut",
                r#"
use std.sync.RwLock;
fn main() -> i32 {
    let rw = RwLock<i32>.new(10);
    rw.get_mut().* = 20;
    0
}
"#,
            ),
            (
                "rwlock_read_guard_as_ptr",
                r#"
use std.sync.RwLock;
fn main() -> i32 {
    let rw = RwLock<i32>.new(10);
    let g = rw.read();
    g.as_ptr().* = 20;
    0
}
"#,
            ),
            (
                "oncelock_take",
                r#"
use std.sync.OnceLock;
fn main() -> i32 {
    let c = OnceLock<i32>.new();
    let _ = c.set(10);
    let _ = c.take();
    0
}
"#,
            ),
            (
                "oncelock_get",
                r#"
use std.sync.OnceLock;
fn main() -> i32 {
    let c = OnceLock<i32>.new();
    let _ = c.set(10);
    let _ = c.get();
    0
}
"#,
            ),
            (
                "lazylock_force",
                r#"
use std.sync.LazyLock;
fn main() -> i32 {
    let l = LazyLock<i32, _>.new(|| -> i32 { 10 });
    l.force().* = 20;
    0
}
"#,
            ),
        ];

        for (name, src) in unsafe_cases {
            let (errs, diag) = check_case(dir.path(), name, src);
            assert!(
                errs > 0 && diag.contains("E2262"),
                "case `{name}`: expected E2262, got errs={errs}:\n{diag}"
            );
        }

        // `Rc.get_mut()` pointer invalidated by `Rc.clone()` (`E7302`).
        let (errs, diag) = check_case(
            dir.path(),
            "rc_get_mut_clone_invalidated",
            r#"
use std.mem.Rc;
fn main() -> i32 {
    let r = Rc<i32>.new(10);
    let p? = r.get_mut() else { return 1; }
    let r2 = r.clone();
    p.* = 55;
    let _ = r2.get();
    0
}
"#,
        );
        assert!(
            errs > 0 && diag.contains("E7302"),
            "expected E7302 when using Rc.get_mut() after Rc.clone(), got errs={errs}:\n{diag}"
        );

        // Positive O0/O2: safe `RcRef`, `Rc.get_mut` when unique, `RwLockReadGuard.get`,
        // `OnceLock.{get_copy, into_inner}`, `LazyLock.force_copy`.
        let ok_src = r#"
use std.mem.Rc;
use std.sync.{LazyLock, OnceLock, RwLock};

fn main() -> i32 {
    let r = Rc<i32>.new(10);
    r.get_mut() match {
        p? => { p.* = 25; },
        null => return 1,
    };
    let r2 = r.clone();
    if r.get_mut().is_some() { return 2; }
    let view = r2.as_ref();
    if view.get() != 25 { return 3; }

    let rw = RwLock<i32>.new(7);
    let rg = rw.read();
    if rg.get() != 7 { return 4; }

    let cell = OnceLock<i32>.new();
    let _ = cell.set(9);
    if cell.get_copy().unwrap_or(0) != 9 { return 5; }
    if cell.into_inner().unwrap_or(0) != 9 { return 6; }

    let lz = LazyLock<i32, _>.new(|| -> i32 { 11 });
    if lz.force_copy() != 11 { return 7; }
    0
}
"#;
        assert_exit_zero(
            &build_and_run_output(dir.path(), "ok_o0", ok_src, OptimizationLevel::O0),
            "rc_locks ok O0",
        );
        assert_exit_zero(
            &build_and_run_output(dir.path(), "ok_o2", ok_src, OptimizationLevel::O2),
            "rc_locks ok O2",
        );
    });
}

/// Issues #0078, #0199, #0205: raw pointer accessors that can yield NULL,
/// uninitialized, one-past-the-end, `.rodata`, or invariant-breaking writable
/// pointers (`Vec.as_ptr`, `Slice.{ptr, as_ptr, as_ptr_range}`, `str.ptr`,
/// `CowStr.ptr`, `CStr.as_ptr`, `CString.as_ptr`) must require `unsafe`.
#[test]
fn issue_0078_0199_0205_raw_ptr_accessors_require_unsafe() {
    with_large_stack(|| {
        let dir = TempCaseDir::new("raw_ptrs");

        let cases: &[(&str, &str)] = &[
            (
                "vec_as_ptr",
                r#"
use std.collections.Vec;
fn main() -> i32 { Vec<i32>.new().as_ptr().* }
"#,
            ),
            (
                "cowstr_ptr",
                r#"
use std.string.CowStr;
fn main() -> i32 { CowStr.empty().ptr().*.as(i32) }
"#,
            ),
            (
                "slice_ptr",
                r#"
fn main() -> i32 { Slice<i32>.empty().ptr().* }
"#,
            ),
            (
                "slice_as_ptr",
                r#"
fn main() -> i32 { Slice<i32>.empty().as_ptr().* }
"#,
            ),
            (
                "slice_as_ptr_range",
                r#"
fn main() -> i32 {
    var arr = [10i32, 20i32];
    let (_, end_ptr) = arr.as_slice().as_ptr_range();
    end_ptr.* = 999i32;
    0
}
"#,
            ),
            (
                "str_ptr",
                r#"
fn main() -> i32 {
    let s: str = "hello";
    s.ptr().* = 0xffu8;
    0
}
"#,
            ),
            (
                "cstring_as_ptr",
                r#"
use std.ffi.CString;
fn main() -> i32 {
    let c = CString.new("hello")! { _ => return 1, };
    c.as_ptr().* = 0xffu8;
    0
}
"#,
            ),
            (
                "cstr_as_ptr",
                r#"
use std.ffi.CString;
fn main() -> i32 {
    let c = CString.new("hello")! { _ => return 1, };
    let cs = c.as_c_str();
    cs.as_ptr().* = 0u8;
    0
}
"#,
            ),
        ];

        for (name, src) in cases {
            let (errs, diag) = check_case(dir.path(), name, src);
            assert!(
                errs > 0 && diag.contains("E2262"),
                "case `{name}`: expected E2262, got errs={errs}:\n{diag}"
            );
        }

        // Positive O0/O2: safe `get_ref`, `byte_at`, `str.byte`, plus explicit `unsafe` raw ptrs.
        let ok_src = r#"
use std.collections.Vec;
use std.ffi.CString;

fn main() -> i32 {
    var v = Vec<i32>.new();
    v.push(10);
    v.push(20);
    let first = v.get_ref(0usize) match { p? => p.*, null => 0 };
    let s = "hello";
    let b0 = s.byte(0u64).unwrap_or(0u8);
    let c = CString.new("abc")! { _ => return 1, };
    let cb = c.byte_at(1usize).unwrap_or(0u8);
    let csb = c.as_c_str().byte_at(2usize).unwrap_or(0u8);
    let raw_v = unsafe { v.as_ptr().* };
    if first == 10 and raw_v == 10 and b0 == 104u8 and cb == 98u8 and csb == 99u8 {
        0
    } else {
        2
    }
}
"#;
        assert_exit_zero(
            &build_and_run_output(dir.path(), "ok_o0", ok_src, OptimizationLevel::O0),
            "raw_ptrs ok O0",
        );
        assert_exit_zero(
            &build_and_run_output(dir.path(), "ok_o2", ok_src, OptimizationLevel::O2),
            "raw_ptrs ok O2",
        );
    });
}

/// Issue #0130 (DR-0014): `std.sync.Send` and `std.sync.Sync` must be
/// `pub unsafe trait`, rejecting safe `impl Send` / `impl Sync` forgery on
/// structs wrapping `!Send` fields (`Rc`, `*T`) as well as directly on
/// `Rc<Local>`, `*Local`, and `MutexGuard<Local>`.
#[test]
fn issue_0130_dr0014_send_sync_require_unsafe_impl() {
    with_large_stack(|| {
        let dir = TempCaseDir::new("0130");

        let cases: &[(&str, &str)] = &[
            (
                "safe_send_rc_wrapper",
                r#"
use std.mem.Rc;
use std.sync.Send;
struct Bad { r: Rc<i32> }
impl Send for Bad {}
fn main() -> i32 { 0 }
"#,
            ),
            (
                "safe_sync_rc_wrapper",
                r#"
use std.mem.Rc;
use std.sync.Sync;
struct Bad { r: Rc<i32> }
impl Sync for Bad {}
fn main() -> i32 { 0 }
"#,
            ),
            (
                "safe_send_raw_ptr_wrapper",
                r#"
use std.sync.Send;
struct BadPtr { p: *i32 }
impl Send for BadPtr {}
fn main() -> i32 { 0 }
"#,
            ),
            (
                "safe_send_rc_local",
                r#"
use std.mem.Rc;
use std.sync.Send;
struct Local { x: i32 }
impl Send for Rc<Local> {}
fn main() -> i32 { 0 }
"#,
            ),
            (
                "safe_send_ptr_local",
                r#"
use std.sync.Send;
struct Local { x: i32 }
impl Send for *Local {}
fn main() -> i32 { 0 }
"#,
            ),
            (
                "safe_send_mutex_guard_local",
                r#"
use std.sync.{MutexGuard, Send};
struct Local { x: i32 }
unsafe impl Send for Local {}
impl Send for MutexGuard<Local> {}
fn main() -> i32 { 0 }
"#,
            ),
        ];

        for (name, src) in cases {
            let (errs, diag) = check_case(dir.path(), name, src);
            assert!(
                errs > 0,
                "case `{name}`: expected safe `impl Send`/`Sync` to be rejected, got:\n{diag}"
            );
        }

        // Positive O0/O2: explicit `unsafe impl Send`/`Sync` still works across threads.
        let ok_src = r#"
use std.sync.{Send, Sync, thread};

struct Counter { v: i32 }
unsafe impl Send for Counter {}
unsafe impl Sync for Counter {}

fn main() -> i32 {
    let c = Counter { v: 42 };
    let h = thread.spawn(|| -> i32 { c.v }) match {
        ok! => ok,
        error _ => return 1,
    };
    let got = h.join() match { v! => v, error _ => return 2 };
    if got == 42 { 0 } else { 3 }
}
"#;
        assert_exit_zero(
            &build_and_run_output(dir.path(), "ok_o0", ok_src, OptimizationLevel::O0),
            "0130 ok O0",
        );
        assert_exit_zero(
            &build_and_run_output(dir.path(), "ok_o2", ok_src, OptimizationLevel::O2),
            "0130 ok O2",
        );
    });
}

/// DR-0014: Explicit `impl not Send` / `impl not Sync` in `std.sync.marker`
/// must block even `unsafe impl Send`/`Sync` forgery on external `!Send`/`!Sync`
/// wrappers parameterized by a local type (`Rc<Local>`, `*Local`,
/// `MutexGuard<Local>`, `Slice<Local>`) via coherence (`E2601`), while making
/// `requires not (T :- Send)` / `requires not (T :- Sync)` provable in open-world
/// generic code.
#[test]
fn dr0014_negative_send_sync_impls_block_coherence_forgery() {
    with_large_stack(|| {
        let dir = TempCaseDir::new("dr0014_neg");

        let overlap_cases: &[(&str, &str)] = &[
            (
                "unsafe_send_rc_local",
                r#"
use std.mem.Rc;
use std.sync.Send;
struct Local { x: i32 }
unsafe impl Send for Rc<Local> {}
fn main() -> i32 { 0 }
"#,
            ),
            (
                "unsafe_sync_rc_local",
                r#"
use std.mem.Rc;
use std.sync.Sync;
struct Local { x: i32 }
unsafe impl Sync for Rc<Local> {}
fn main() -> i32 { 0 }
"#,
            ),
            (
                "unsafe_send_ptr_local",
                r#"
use std.sync.Send;
struct Local { x: i32 }
unsafe impl Send for *Local {}
fn main() -> i32 { 0 }
"#,
            ),
            (
                "unsafe_sync_ptr_local",
                r#"
use std.sync.Sync;
struct Local { x: i32 }
unsafe impl Sync for *Local {}
fn main() -> i32 { 0 }
"#,
            ),
            (
                "unsafe_send_mutex_guard_local",
                r#"
use std.sync.{MutexGuard, Send};
struct Local { x: i32 }
unsafe impl Send for Local {}
unsafe impl Send for MutexGuard<Local> {}
fn main() -> i32 { 0 }
"#,
            ),
            (
                "unsafe_sync_mutex_guard_local",
                r#"
use std.sync.{MutexGuard, Send, Sync};
struct Local { x: i32 }
unsafe impl Send for Local {}
unsafe impl Sync for MutexGuard<Local> {}
fn main() -> i32 { 0 }
"#,
            ),
            (
                "unsafe_send_slice_local",
                r#"
use std.sync.Send;
struct Local { x: i32 }
unsafe impl Send for Slice<Local> {}
fn main() -> i32 { 0 }
"#,
            ),
            (
                "unsafe_sync_slice_local",
                r#"
use std.sync.Sync;
struct Local { x: i32 }
unsafe impl Sync for Slice<Local> {}
fn main() -> i32 { 0 }
"#,
            ),
        ];

        for (name, src) in overlap_cases {
            let (errs, diag) = check_case(dir.path(), name, src);
            assert!(
                errs > 0 && diag.contains("E2601"),
                "case `{name}`: expected coherence overlap E2601, got errs={errs}:\n{diag}"
            );
        }

        // Positive O0/O2: open-world negative bounds are provably discharged by
        // `impl not Send` / `impl not Sync` in `std.sync.marker`.
        let neg_bound_ok = r#"
use std.mem.Rc;
use std.sync.{MutexGuard, Send, Sync};

fn require_not_send() -> i32 where T, requires not (T :- Send) { 1 }
fn require_not_sync() -> i32 where T, requires not (T :- Sync) { 1 }

fn main() -> i32 {
    let sum = require_not_send<*i32>()
        + require_not_sync<*i32>()
        + require_not_send<Rc<i32>>()
        + require_not_sync<Rc<i32>>()
        + require_not_send<MutexGuard<i32>>()
        + require_not_sync<MutexGuard<i32>>()
        + require_not_send<Slice<i32>>()
        + require_not_sync<Slice<i32>>()
        + require_not_send<builtin.Continuation>()
        + require_not_sync<builtin.Continuation>();
    if sum == 10 { 0 } else { sum }
}
"#;
        assert_exit_zero(
            &build_and_run_output(dir.path(), "neg_bound_o0", neg_bound_ok, OptimizationLevel::O0),
            "dr0014 neg bounds O0",
        );
        assert_exit_zero(
            &build_and_run_output(dir.path(), "neg_bound_o2", neg_bound_ok, OptimizationLevel::O2),
            "dr0014 neg bounds O2",
        );
    });
}

/// Issue #0219: Built-in `derive Eq`, `Clone`, `Debug`, `Hash`, `Ord` on
/// `^attrs.packed.byte` structs must copy misaligned fields (`align_of(F) >
/// align_of(Self)`) via `read_unaligned` into aligned `ManuallyDrop<F>` locals
/// instead of passing unaligned `*F` pointers that trigger `#GP`/`SIGSEGV`.
#[test]
fn issue_0219_packed_struct_derives_unaligned_safe() {
    with_large_stack(|| {
        let dir = TempCaseDir::new("0219");

        let src = r#"
use std.simd.Simd;
use std.string.String;
use std.hash.DefaultHasher;
use std.mem.Box;
use std.sync.atomics.{AtomicOrdering, AtomicU32, static_atomic_u32};

static PACKED_DROPS: AtomicU32 = static_atomic_u32(0u32);

struct TrackDrop {
    bx: Box<i32>,
}

impl Clone for TrackDrop {
    fn clone(*self) -> Self {
        TrackDrop { bx: Box<i32>.new(self.bx.get()) }
    }
}

impl Eq for TrackDrop {
    fn eq(*self, other: *Self) -> bool {
        self.bx.get() == other.bx.get()
    }
}

impl Drop for TrackDrop {
    fn drop(*self) {
        let _ = PACKED_DROPS.fetch_add(1u32, AtomicOrdering.relaxed);
    }
}

^attrs.packed.byte
struct PackedSimd {
    tag: u8,
    vec: Simd<f64, 4>,
}

derive Clone, Copy, Eq, Debug for PackedSimd;

^attrs.packed.byte
struct PackedOrd {
    tag: u8,
    val: u128,
}

derive Clone, Copy, Eq, Ord, Hash, Debug for PackedOrd;

^attrs.packed.byte
struct PackedDrop {
    tag: u8,
    td: TrackDrop,
}

derive Clone, Eq for PackedDrop;

^attrs.compilation.inline_never
fn run_checks(a: *PackedSimd, b: *PackedSimd, c: *PackedOrd, d: *PackedOrd) -> i32 {
    if not a.as(Eq).eq(b) { return 1; }
    let cloned = b.as(Clone).clone();
    if not cloned.ref.as(Eq).eq(a) { return 2; }
    var out = String.new();
    b.as(builtin.fmt.Debug).write_debug(out.ref)! { _ => return 3, };
    if out.len() == 0usize { return 4; }
    if not (c.as(Ord).cmp(d) matches .less) { return 5; }
    var h = DefaultHasher.new();
    d.as(Hash).hash(h.ref);
    let _ = h.finish();
    0
}

fn main() -> i32 {
    let arr: Array<PackedSimd, 2> = [
        PackedSimd { tag: 1u8, vec: Simd<f64, 4>.splat(3.25f64) },
        PackedSimd { tag: 1u8, vec: Simd<f64, 4>.splat(3.25f64) },
    ];
    let ord_arr: Array<PackedOrd, 2> = [
        PackedOrd { tag: 1u8, val: 10u128 },
        PackedOrd { tag: 1u8, val: 20u128 },
    ];
    let rc = run_checks(arr[0usize], arr[1usize], ord_arr[0usize], ord_arr[1usize]);
    if rc != 0 { return rc; }

    let before = PACKED_DROPS.load(AtomicOrdering.acquire);
    do {
        let p1 = PackedDrop { tag: 1u8, td: TrackDrop { bx: Box<i32>.new(7) } };
        let p2 = p1.as(Clone).clone();
        if not p1.as(Eq).eq(p2.ref) { return 6; }
    };
    let after = PACKED_DROPS.load(AtomicOrdering.acquire);
    if (after - before) != 2u32 { return 7; }
    0
}
"#;
        assert_exit_zero(
            &build_and_run_output(dir.path(), "packed_o0", src, OptimizationLevel::O0),
            "0219 packed O0",
        );
        assert_exit_zero(
            &build_and_run_output(dir.path(), "packed_o2", src, OptimizationLevel::O2),
            "0219 packed O2",
        );
    });
}
