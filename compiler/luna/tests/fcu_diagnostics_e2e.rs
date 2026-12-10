//! End-to-end diagnostic quality tests for the pure-FCU pipeline (`ariadne` source rendering,
//! human-readable Flurry `TypePrinter`, multi-error recovery, and PTC/call-argument provenance).

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use luna::fcu_driver::check_path_fcu;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

fn fresh_temp_dir(label: &str) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "luna-fcu-diag-{label}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn assert_no_internal_debug_leaks(rendered: &str) {
    for forbidden in [
        "TermId(",
        "DeclId(",
        "Primitive(",
        "Rigid {",
        "[FnBody#",
        "luna: error: Error:",
    ] {
        assert!(
            !rendered.contains(forbidden),
            "diagnostic leaked internal representation `{forbidden}`:\n{rendered}"
        );
    }
}

#[test]
fn inline_if_branch_type_assumption_reports_both_errors_with_ariadne_and_ptc_notes() {
    let dir = fresh_temp_dir("branch_type");
    let src_path = dir.join("branch_diag.fl");
    let cache_dir = dir.join("cache");
    let sysroot = repo_root().join("library");

    let source = r#"fn accept_u32(x: u32) -> u32 {
    x + 1u32
}

fn broken_branch_type_assumption(value: T) -> u32 where T {
    inline if T == u32 {
        let _ = accept_u32(value);
    } else {
        return accept_u32(value);
    }

    accept_u32(value)
}
"#;
    fs::write(&src_path, source).unwrap();

    // 1. Direct FCU driver check: must report BOTH independent errors with rich ariadne output.
    let report = check_path_fcu(&src_path, &sysroot, &cache_dir, 2).unwrap();
    assert_eq!(
        report.error_count,
        2,
        "expected both else-branch and post-merge errors in one pass, got:\n{}",
        report.diagnostics.join("\n")
    );
    let combined = report.diagnostics.join("\n");
    assert_no_internal_debug_leaks(&combined);

    // Exact source locations (line 9 col 27 for else branch, line 12 col 16 for post-merge).
    assert!(combined.contains(":9:27"), "{combined}");
    assert!(combined.contains(":12:16"), "{combined}");
    assert!(
        combined.contains("type mismatch: expected `u32`, found `T`"),
        "{combined}"
    );
    assert!(
        combined.contains("parameter `x` of `accept_u32` expects `u32`"),
        "{combined}"
    );
    assert!(
        combined.contains("type parameter `T` is declared here"),
        "{combined}"
    );
    assert!(
        combined.contains("in this `else` branch, `T != u32` is known from this condition"),
        "{combined}"
    );
    assert!(
        combined.contains(
            "type refinement `T == u32` only holds inside the `then` branch and is no longer in scope here"
        ),
        "{combined}"
    );

    // 2. Real CLI `luna check`: must print crisp ariadne diagnostics directly to stderr with no double prefix.
    let cli_out = Command::new(env!("CARGO_BIN_EXE_luna"))
        .arg("check")
        .arg(&src_path)
        .arg("--sysroot")
        .arg(&sysroot)
        .arg("--cache-dir")
        .arg(&cache_dir)
        .output()
        .unwrap();
    assert!(!cli_out.status.success());
    let stderr = String::from_utf8_lossy(&cli_out.stderr);
    assert_no_internal_debug_leaks(&stderr);
    assert!(stderr.contains("[E2202]"), "{stderr}");
    assert!(stderr.contains(":9:27"), "{stderr}");
    assert!(stderr.contains(":12:16"), "{stderr}");
    assert!(stderr.contains("`T != u32`"), "{stderr}");
    assert!(
        stderr.contains("only holds inside the `then` branch"),
        "{stderr}"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn multi_statement_block_recovers_and_reports_all_type_mismatches_with_readable_types() {
    let dir = fresh_temp_dir("multi_stmt");
    let src_path = dir.join("multi_stmt.fl");
    let cache_dir = dir.join("cache");
    let sysroot = repo_root().join("library");

    let source = r#"struct Foo { a: u32 }
struct Bar { b: u64 }

fn takes_foo(f: Foo) -> u32 { f.a }
fn takes_str(s: str) -> u32 { 0u32 }

fn multi_err(b: Bar, n: u64) -> u32 {
    let _ = takes_foo(b);
    takes_str(n)
}
"#;
    fs::write(&src_path, source).unwrap();

    let report = check_path_fcu(&src_path, &sysroot, &cache_dir, 2).unwrap();
    assert_eq!(
        report.error_count,
        2,
        "expected both statement errors in one pass, got:\n{}",
        report.diagnostics.join("\n")
    );
    let combined = report.diagnostics.join("\n");
    assert_no_internal_debug_leaks(&combined);
    assert!(
        combined.contains("type mismatch: expected `Foo`, found `Bar`"),
        "{combined}"
    );
    assert!(
        combined.contains("type mismatch: expected `str`, found `u64`"),
        "{combined}"
    );
    assert!(
        combined.contains("parameter `f` of `takes_foo` expects `Foo`"),
        "{combined}"
    );
    assert!(
        combined.contains("parameter `s` of `takes_str` expects `str`"),
        "{combined}"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn warm_flimg_cache_runs_upstream_comptime_calls_cleanly() {
    let dir = fresh_temp_dir("warm_flimg_comptime");
    let src_path = dir.join("warm_println.fl");
    let cache_dir = dir.join("cache");
    let sysroot = repo_root().join("library");

    let source = r#"use std.prelude.*;

fn main() {
    println("hello {}", 42u32);
}
"#;
    fs::write(&src_path, source).unwrap();

    // 1. Cold check populates `<cache_dir>/flimg/` with upstream sysroot `.flimg`s.
    let cold = check_path_fcu(&src_path, &sysroot, &cache_dir, 2).unwrap();
    assert_eq!(
        cold.error_count,
        0,
        "cold check failed:\n{}",
        cold.diagnostics.join("\n")
    );

    // 2. Warm check mounts cached `std.flimg` and still resolves `std.fmt_impl.arguments.Parse`
    //    via demand-paged `FHF1` HIR bodies (never failing with E2502 unresolved-decl).
    let warm = check_path_fcu(&src_path, &sysroot, &cache_dir, 2).unwrap();
    assert_eq!(
        warm.error_count,
        0,
        "warm check failed:\n{}",
        warm.diagnostics.join("\n")
    );
    assert!(
        warm.mounted_flimg_packages.iter().any(|p| p == "std"),
        "expected warm check to mount cached std.flimg, got {:?}",
        warm.mounted_flimg_packages
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn rejects_inline_control_flow_in_comptime_and_inline_post_match() {
    let dir = fresh_temp_dir("comptime_inline_reject");
    let cache_dir = dir.join("cache");
    let sysroot = repo_root().join("library");

    // 1. `inline if`, `inline when`, `inline for` inside `pure comptime fn` and `comptime { ... }`
    let ct_src = dir.join("ct_inline.fl");
    fs::write(
        &ct_src,
        r#"pure comptime fn bad_if(flag: bool) -> u32 {
    inline if flag { 1u32 } else { 2u32 }
}

pure comptime fn bad_when(flag: bool) -> u32 {
    inline when {
        flag => 1u32,
        else => 2u32,
    }
}

pure comptime fn bad_for() -> u32 {
    var acc = 0u32;
    inline for _ in 0..3 {
        acc += 1u32;
    }
    acc
}

fn bad_ct_block() -> u32 {
    comptime {
        inline if true { 1u32 } else { 2u32 }
    }
}
"#,
    )
    .unwrap();
    let rep = check_path_fcu(&ct_src, &sysroot, &cache_dir, 2).unwrap();
    assert!(
        rep.error_count >= 4,
        "expected 4 E2231 errors for inline control flow in comptime, got {}:\n{}",
        rep.error_count,
        rep.diagnostics.join("\n")
    );
    let combined = rep.diagnostics.join("\n");
    assert!(combined.contains("[E2231]"), "{combined}");
    assert!(
        combined.contains("not allowed in `comptime` context"),
        "{combined}"
    );

    // 2. Non-standard `inline expr match { ... }` must be rejected with hint to use `inline if expr is do`.
    let pm_src = dir.join("inline_post_match.fl");
    fs::write(
        &pm_src,
        r#"fn bad_match(v: T) -> u32 where T: Type {
    inline T match {
        'u32 => v,
        _ => 0u32,
    }
}
"#,
    )
    .unwrap();
    let pm_res = check_path_fcu(&pm_src, &sysroot, &cache_dir, 2);
    match pm_res {
        Err(msg) => assert!(
            msg.contains("inline if expr is do"),
            "expected inline-if-is-do hint, got: {msg}"
        ),
        Ok(r) => {
            assert!(
                r.error_count > 0,
                "expected `inline T match` to be rejected"
            );
            let txt = r.diagnostics.join("\n");
            assert!(txt.contains("inline if expr is do"), "{txt}");
        }
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn generic_type_bind_patterns_in_inline_if_is_do_work_natively() {
    let dir = fresh_temp_dir("generic_type_pat_e2e");
    let src_path = dir.join("generic_type_pat.fl");
    let bin_path = dir.join("generic_type_pat_bin");
    let cache_dir = dir.join("cache");
    let sysroot = repo_root().join("library");

    let source = r#"use std.mem.{ArenaAllocator, DefaultAllocator, FixedBufferAllocator};

struct Wrap where T: Type {
    val: T,
}

fn classify_alloc() -> u32 where A: Type {
    inline if A is do {
        'DefaultAllocator => 10u32,
        'ArenaAllocator<> => 20u32,
        'FixedBufferAllocator => 30u32,
        'Wrap<U> => Type.size_of(U).as(u32),
        _ => 99u32,
    }
}

pub fn main() -> i32 {
    let a = classify_alloc<DefaultAllocator>();
    let b = classify_alloc<ArenaAllocator<>>();
    let c = classify_alloc<FixedBufferAllocator>();
    let d = classify_alloc<Wrap<u64>>();
    let e = classify_alloc<u32>();
    if a == 10u32 and b == 20u32 and c == 30u32 and d == 8u32 and e == 99u32 {
        0i32
    } else {
        1i32
    }
}
"#;
    fs::write(&src_path, source).unwrap();

    let opts = luna::fcu_driver::FcuBuildOptions {
        jobs: 2,
        ..Default::default()
    };
    luna::fcu_driver::build_path_fcu(&src_path, &sysroot, &cache_dir, &bin_path, opts)
        .expect("build generic_type_pat.fl succeeded");
    let out = Command::new(&bin_path).output().unwrap();
    assert!(
        out.status.success(),
        "expected exit 0, got {:?}, stderr={}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn forwarded_comptime_type_param_equality_and_size_of_work_natively() {
    let dir = fresh_temp_dir("comptime_type_param_fwd");
    let src_path = dir.join("comptime_type_param_fwd.fl");
    let bin_path = dir.join("comptime_type_param_fwd_bin");
    let cache_dir = dir.join("cache");
    let sysroot = repo_root().join("library");

    let source = r#"use std.mem.{ArenaAllocator, DefaultAllocator, FixedBufferAllocator};

fn is_arena_direct(comptime T: Type) -> bool {
    T == ArenaAllocator<>
}

fn classify_via_param(comptime T: Type) -> u32 {
    inline when {
        T == DefaultAllocator => 1u32,
        T == ArenaAllocator<> => 2u32,
        else => 3u32,
    }
}

fn size_via_param(comptime T: Type) -> usize {
    Type.size_of(T)
}

fn forward_is_arena() -> bool where A: Type {
    is_arena_direct(A)
}

fn forward_classify() -> u32 where A: Type {
    classify_via_param(A)
}

fn forward_size() -> usize where A: Type {
    size_via_param(A)
}

pub fn main() -> i32 {
    var code: i32 = 0i32;
    if not forward_is_arena<ArenaAllocator<>>() { code += 1i32; }
    if forward_is_arena<DefaultAllocator>() { code += 2i32; }
    if forward_classify<DefaultAllocator>() != 1u32 { code += 4i32; }
    if forward_classify<ArenaAllocator<>>() != 2u32 { code += 8i32; }
    if forward_classify<FixedBufferAllocator>() != 3u32 { code += 16i32; }
    if forward_size<u64>() != 8usize { code += 32i32; }
    if forward_size<u32>() != 4usize { code += 64i32; }
    code
}
"#;
    fs::write(&src_path, source).unwrap();

    let opts = luna::fcu_driver::FcuBuildOptions {
        jobs: 2,
        ..Default::default()
    };
    luna::fcu_driver::build_path_fcu(&src_path, &sysroot, &cache_dir, &bin_path, opts)
        .expect("build comptime_type_param_fwd.fl succeeded");
    let out = Command::new(&bin_path).output().unwrap();
    assert!(
        out.status.success(),
        "expected exit 0, got {:?}, stderr={}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn noreturn_let_else_with_view_borrows_and_error_qualified_view_return_verify_cleanly() {
    let dir = fresh_temp_dir("verify_noreturn_and_err_view");
    let cache_dir = dir.join("cache");
    let sysroot = repo_root().join("library");

    // 1. Positive: `let ... else { fail() }` after view borrow (Issue 0005 #4) AND
    //    `&view !Err T` error propagation via `!` and explicit `match` (Issue 0005 #12).
    let ok_src = dir.join("ok_verify.fl");
    fs::write(
        &ok_src,
        r#"use std.prelude.*;

enum MyErr {
    Boom,
}

fn fail() -> NoReturn {
    builtin.control.runtime_abort()
}

struct Buf {
    val: u8,
}

impl Buf {
    pub fn view_opt(*self) -> &self ?*u8 {
        self.val
    }

    pub fn ensure_spare(*self, ok: bool) -> &self !MyErr ?*u8 {
        if not ok {
            return error MyErr.Boom;
        }
        self.val
    }
}

fn check_noreturn_let_else(b: *Buf) -> u8 {
    let p? = b.view_opt() else { fail() }
    p.*
}

pub fn propagate_with_bang(b: *Buf) -> !MyErr void {
    let p? = b.ensure_spare(true)! else { return; }
    let _ = p.*;
}

pub fn propagate_with_match(b: *Buf) -> !MyErr void {
    b.ensure_spare(false) match {
        opt! => {
            opt match {
                p? => {
                    let _ = p.*;
                },
                null => {},
            }
        },
        error err => return error err,
    }
}

pub fn main() -> i32 {
    var b = Buf { val: 7u8 };
    let v = check_noreturn_let_else(b.ref);
    propagate_with_bang(b.ref) match {
        _! => {},
        error _ => return 2i32,
    }
    propagate_with_match(b.ref) match {
        _! => return 3i32,
        error _ => {},
    }
    if v == 7u8 { 0i32 } else { 1i32 }
}
"#,
    )
    .unwrap();
    let bin_path = dir.join("ok_verify_bin");
    let opts = luna::fcu_driver::FcuBuildOptions {
        jobs: 2,
        ..Default::default()
    };
    luna::fcu_driver::build_path_fcu(&ok_src, &sysroot, &cache_dir, &bin_path, opts)
        .expect("ok_verify.fl built cleanly");
    let out = Command::new(&bin_path).output().unwrap();
    assert!(
        out.status.success(),
        "expected exit 0, got {:?}",
        out.status
    );

    // 2. Negative: returning the SUCCESS (`Ok`) payload of `&self !MyErr ?*u8` without declaring
    //    `&b` in the caller's return type MUST STILL be rejected with `[E7304]`.
    let bad_src = dir.join("bad_ok_escape.fl");
    fs::write(
        &bad_src,
        r#"enum MyErr {
    Boom,
}

struct Buf {
    val: u8,
}

impl Buf {
    pub fn ensure_spare(*self) -> &self !MyErr ?*u8 {
        self.val
    }
}

pub fn leaks_ok_view(b: *Buf) -> !MyErr ?*u8 {
    let p = b.ensure_spare()!;
    p
}
"#,
    )
    .unwrap();
    let bad_rep = check_path_fcu(&bad_src, &sysroot, &cache_dir, 2).unwrap();
    assert!(
        bad_rep.error_count > 0,
        "expected E7304 when Ok payload view escapes undeclared"
    );
    let bad_txt = bad_rep.diagnostics.join("\n");
    assert!(bad_txt.contains("[E7304]"), "{bad_txt}");

    let _ = fs::remove_dir_all(&dir);
}
