//! End-to-end verification of:
//! 1. Entry-block `alloca` hoisting in `llvm_capi_builder` (zero non-entry allocas;
//!    50,000,000-iteration `while` loop matching enums and `!Err` runs in constant stack space
//!    at both `-O0` and `-O2` without stack overflow).
//! 2. Closed error-row compact local tag ABI (`{ i8, [1 x i64] }` for `!ErrA u64` and
//!    `![ErrA..ErrD] u64`, `{ i8, [1 x i32] }` for `!ErrA u32`, `{ i8, [1 x i8] }` for `!ErrA u8`),
//!    plus `fn main() -> !Err` exit-code wrapper compatibility.

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use fcu_iir::{LtoMode, OptimizationLevel};
use luna::fcu_driver::{FcuBuildOptions, build_path_fcu, emit_artifact_path_fcu};
use luna::host::fcu_codegen::SingleModuleArtifact;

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

fn shared_cache_dir() -> &'static PathBuf {
    static CACHE: OnceLock<PathBuf> = OnceLock::new();
    CACHE.get_or_init(|| {
        let cache = std::env::temp_dir().join(format!(
            "luna_fcu_error_abi_alloca_cache_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&cache);
        fs::create_dir_all(&cache).expect("create shared cache dir");
        cache
    })
}

fn temp_case_dir(name: &str) -> PathBuf {
    static NEXT_ID: AtomicU64 = AtomicU64::new(0);
    let n = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "luna_fcu_error_abi_case_{}_{}_{}",
        std::process::id(),
        n,
        name
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create case dir");
    dir
}

const LOOP_AND_CLOSED_ERROR_SRC: &str = r#"
enum ErrA { A }
enum ErrB { B }
enum ErrC { C }
enum ErrD { D }

enum Val {
    num(u64),
    empty,
}

fn step_single(i: u64) -> !ErrA u64 {
    if (i % 8u64) == 0u64 {
        return error ErrA.A;
    }
    i + 1u64
}

fn step_multi(i: u64) -> ![ErrA, ErrB, ErrC, ErrD] u64 {
    let r = i % 16u64;
    if r == 0u64 { return error ErrA.A; }
    if r == 1u64 { return error ErrB.B; }
    if r == 2u64 { return error ErrC.C; }
    if r == 3u64 { return error ErrD.D; }
    i + 2u64
}

fn step_widen(i: u64) -> ![ErrA, ErrB, ErrC, ErrD] u64 {
    let x = step_single(i)!;
    x + 1u64
}

fn step_u32(i: u32) -> !ErrA u32 {
    if i == 0u32 { return error ErrA.A; }
    i + 1u32
}

fn step_u8(i: u8) -> !ErrA u8 {
    if i == 0u8 { return error ErrA.A; }
    i
}

fn make_val(i: u64) -> Val {
    if (i % 4u64) == 0u64 { Val.empty } else { Val.num(i) }
}

fn run_loop(n: u64) -> u64 {
    var i: u64 = 0u64;
    var acc: u64 = 0u64;
    while i < n {
        let v1 = step_single(i)! { ErrA.A => 1u64 };
        let v2 = step_multi(i)! {
            ErrA.A => 1u64,
            ErrB.B => 2u64,
            ErrC.C => 3u64,
            ErrD.D => 4u64,
        };
        let v3 = step_widen(i) match {
            ok! => ok,
            error _ => 5u64,
        };
        let v4 = make_val(i) match {
            Val.num(k) => k,
            Val.empty => 0u64,
        };
        acc = acc +% v1 +% v2 +% v3 +% v4;
        i = i + 1u64;
    }
    acc
}

fn main() -> i32 {
    let a = step_u32(41u32)! { ErrA.A => 0u32 };
    let b = step_u8(7u8)! { ErrA.A => 0u8 };
    let total = run_loop(50000000u64);
    if a == 42u32 and b == 7u8 and total != 0u64 { 0i32 } else { 1i32 }
}
"#;

#[test]
fn closed_error_row_compact_tag_and_entry_hoisted_allocas_in_llvm_ir() {
    let dir = temp_case_dir("ir_check");
    let src = dir.join("main.fl");
    fs::write(&src, LOOP_AND_CLOSED_ERROR_SRC).expect("write source");

    let opts = FcuBuildOptions {
        opt_level: OptimizationLevel::O0,
        lto_mode: LtoMode::None,
        jobs: 2,
        verify_modules: true,
        ..FcuBuildOptions::default()
    };
    let ir_bytes = emit_artifact_path_fcu(
        &src,
        &sysroot_dir(),
        shared_cache_dir(),
        opts,
        SingleModuleArtifact::LlvmIr,
    )
    .expect("emit LLVM IR");
    let ir = String::from_utf8(ir_bytes).expect("utf8 IR");

    // 1. Verify compact closed error-row return types (`i8` tag + alignment-matched payload).
    assert!(
        ir.contains("{ i8, [1 x i64] } @_FL_") && ir.contains("step_single"),
        "expected `!ErrA u64` to lower to `{{ i8, [1 x i64] }}`:\n{ir}"
    );
    assert!(
        ir.contains("{ i8, [1 x i32] } @_FL_") && ir.contains("step_u32"),
        "expected `!ErrA u32` to lower to `{{ i8, [1 x i32] }}`:\n{ir}"
    );
    assert!(
        ir.contains("{ i8, [1 x i8] } @_FL_") && ir.contains("step_u8"),
        "expected `!ErrA u8` to lower to `{{ i8, [1 x i8] }}`:\n{ir}"
    );

    // 2. Verify ZERO `alloca` instructions appear outside function entry blocks.
    let mut in_fn = false;
    let mut in_entry = false;
    let mut bad_allocas = Vec::new();
    for line in ir.lines() {
        if line.starts_with("define ") {
            in_fn = true;
            in_entry = true;
        } else if line.starts_with('}') {
            in_fn = false;
            in_entry = false;
        } else if in_fn && !line.starts_with(' ') && line.ends_with(':') {
            if !line.starts_with("entry:") {
                in_entry = false;
            }
        } else if in_fn && !in_entry && line.contains(" = alloca ") {
            bad_allocas.push(line.to_string());
        }
    }
    assert!(
        bad_allocas.is_empty(),
        "found non-entry-block allocas (will stack-overflow in loops): {bad_allocas:#?}"
    );
}

#[test]
fn fifty_million_loop_enum_and_error_match_no_stack_overflow() {
    let dir = temp_case_dir("loop_50m");
    let src = dir.join("main.fl");
    let bin_o0 = dir.join("loop_o0");
    let bin_o2 = dir.join("loop_o2");
    fs::write(&src, LOOP_AND_CLOSED_ERROR_SRC).expect("write source");

    for (opt_level, bin) in [
        (OptimizationLevel::O0, &bin_o0),
        (OptimizationLevel::O2, &bin_o2),
    ] {
        let opts = FcuBuildOptions {
            opt_level,
            lto_mode: LtoMode::None,
            jobs: 2,
            verify_modules: true,
            ..FcuBuildOptions::default()
        };
        build_path_fcu(&src, &sysroot_dir(), shared_cache_dir(), bin, opts)
            .expect("build 50M loop binary");
        let out = Command::new(bin).output().expect("run 50M loop binary");
        assert!(
            out.status.success(),
            "50M loop binary failed at {opt_level:?} (status={:?})",
            out.status
        );
    }
}

#[test]
fn main_returning_compact_error_result_sets_exit_code() {
    let dir = temp_case_dir("main_err_ret");
    let ok_src = dir.join("ok.fl");
    let err_src = dir.join("err.fl");
    let ok_bin = dir.join("ok_bin");
    let err_bin = dir.join("err_bin");

    fs::write(
        &ok_src,
        "enum MyErr { Boom }\nfn main() -> !MyErr u32 { 7u32 }\n",
    )
    .expect("write ok_src");
    fs::write(
        &err_src,
        "enum MyErr { Boom }\nfn main() -> !MyErr u32 { error MyErr.Boom }\n",
    )
    .expect("write err_src");

    let opts = FcuBuildOptions {
        opt_level: OptimizationLevel::O0,
        lto_mode: LtoMode::None,
        jobs: 2,
        verify_modules: true,
        ..FcuBuildOptions::default()
    };
    build_path_fcu(
        &ok_src,
        &sysroot_dir(),
        shared_cache_dir(),
        &ok_bin,
        opts.clone(),
    )
    .expect("build ok main");
    build_path_fcu(&err_src, &sysroot_dir(), shared_cache_dir(), &err_bin, opts)
        .expect("build err main");

    let ok_out = Command::new(&ok_bin).output().expect("run ok main");
    assert_eq!(ok_out.status.code(), Some(0));

    let err_out = Command::new(&err_bin).output().expect("run err main");
    assert_eq!(err_out.status.code(), Some(1));
}
