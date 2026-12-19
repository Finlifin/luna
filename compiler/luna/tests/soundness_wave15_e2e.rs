//! Wave 15 Soundness E2E Regression Suite (`issues/0168`, `0169`, `0170`, `0171`, `0172`):
//! - `0168`: Stateful C ABI signature classification (`SysV AMD64` / `AAPCS64`) spills 2-eightbyte
//!   coerced aggregates all-or-nothing to `byval` when GP/SSE registers are exhausted (including
//!   hidden `sret` consuming `%rdi`), and matches Clang's `{ float, double }` live-byte width for
//!   `F32F64`. Verified via LLVM IR inspection, Flurry-to-Flurry C ABI execution, and Clang-linked
//!   C interop execution (when `clang` is available).
//! - `0169`: SIMD byte-scan (`scan_loop_emit`) and SWAR digit-chunk (`digit_chunk_emit`) lifters
//!   clamp effective bounds to `umin(limit_n, buf_len)` from `Slice<u8>`/`str` field 1, preserving
//!   exact scalar `null` exits and side effects without OOB reads or `SIGSEGV` at `-O0` and `-O2`.
//! - `0170`: `str_match_emit` `if not matched and s == "..."` run lifter uses whole-unit escape
//!   and capture scanning (covering prior `.ref` aliases, `Record`-wrapped `.ref`, closure captures,
//!   and effect handler mutations) at `-O0` and `-O2`.
//! - `0171`: `finalize_param_contracts` does NOT attach unsound LLVM `noalias` to regular pointer
//!   parameters alongside unseparated `quote` `env_params` — verified via `-O0`/`-O2` parity on
//!   stale-load and DSE repros plus LLVM IR inspection.
//! - `0172`: `comptime_vm` enforces `ensures` postconditions (rejecting `BrokenStorageType(.real)`
//!   and `LiePos(1)`) and propagates evaluation errors in `requires` (rejecting `bad_req(0)`),
//!   while accepting valid positive controls (`BrokenStorageType(.integer)`, `LiePos(200)`, `bad_req(2)`).

mod common;

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use fcu_iir::{LtoMode, OptimizationLevel};
use luna::fcu_driver::{FcuBuildOptions, build_path_fcu, check_path_fcu, emit_artifact_path_fcu};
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

struct TempCase {
    root: PathBuf,
}

impl TempCase {
    fn new(tag: &str) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(1);
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "luna_soundness_w15_{tag}_{}_{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("create temp case dir");
        Self { root }
    }

    fn cache_dir(&self) -> PathBuf {
        common::shared_cache_dir().clone()
    }

    fn write(&self, rel: &str, content: &str) -> PathBuf {
        let p = self.root.join(rel);
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).expect("create parent dirs");
        }
        fs::write(&p, content).expect("write test file");
        p
    }
}

impl Drop for TempCase {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn build_and_run_exit_code(
    tag: &str,
    src: &str,
    opt_level: OptimizationLevel,
    shared_cache: &PathBuf,
) -> i32 {
    let case = TempCase::new(tag);
    let entry = case.write("main.fl", src);
    let exe = case.root.join("prog");
    build_path_fcu(
        &entry,
        &sysroot_dir(),
        shared_cache,
        &exe,
        FcuBuildOptions {
            opt_level,
            lto_mode: LtoMode::None,
            jobs: 2,
            verify_modules: true,
            ..FcuBuildOptions::default()
        },
    )
    .unwrap_or_else(|e| panic!("[{tag} {opt_level:?}] build failed:\n{e}"));
    let out = Command::new(&exe)
        .output()
        .unwrap_or_else(|e| panic!("[{tag}] execute failed: {e}"));
    assert!(
        out.status.code().is_some(),
        "[{tag} {opt_level:?}] terminated by signal: {:?}\nstderr: {}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    out.status.code().unwrap_or(-1)
}

fn emit_ir(tag: &str, src: &str, opt_level: OptimizationLevel, shared_cache: &PathBuf) -> String {
    let case = TempCase::new(tag);
    let entry = case.write("main.fl", src);
    let bytes = emit_artifact_path_fcu(
        &entry,
        &sysroot_dir(),
        shared_cache,
        FcuBuildOptions {
            opt_level,
            lto_mode: LtoMode::None,
            jobs: 2,
            verify_modules: true,
            ..FcuBuildOptions::default()
        },
        SingleModuleArtifact::LlvmIr,
    )
    .unwrap_or_else(|e| panic!("[{tag} {opt_level:?}] emit IR failed:\n{e}"));
    String::from_utf8(bytes).expect("valid UTF-8 LLVM IR")
}

#[test]
fn wave15_0168_sysv_amd64_c_abi_register_spilling() {
    let cache_holder = TempCase::new("shared_0168");
    let shared_cache = cache_holder.cache_dir();

    let src = r#"
^attrs.abi(.c)
struct TwoI64 { a: i64, b: i64 }

^attrs.abi(.c)
struct TwoF64 { a: f64, b: f64 }

^attrs.abi(.c)
struct MixedI64F64 { a: i64, b: f64 }

^attrs.abi(.c)
struct F32F64 { a: f32, b: f64 }

^attrs.abi(.c)
struct Big24 { a: u64, b: u64, c: u64 }

^attrs.abi(.c)
pub fn fl_gp_split(p0: i64, p1: i64, p2: i64, p3: i64, p4: i64, s: TwoI64, p6: i64) -> i64 {
    let _ = p0 + p1 + p2 + p3 + p4;
    s.a * 100i64 + s.b * 10i64 + p6
}

^attrs.abi(.c)
pub fn fl_sse_split(f0: f64, f1: f64, f2: f64, f3: f64, f4: f64, f5: f64, f64_6: f64, s: TwoF64) -> i64 {
    let _ = f0 + f1 + f2 + f3 + f4 + f5 + f64_6;
    s.a.as(i64) * 10i64 + s.b.as(i64)
}

^attrs.abi(.c)
pub fn fl_sret_gp_split(p0: i64, p1: i64, p2: i64, p3: i64, s: TwoI64) -> Big24 {
    let _ = p0 + p1 + p2 + p3;
    Big24 { a: s.a.as(u64), b: s.b.as(u64), c: 0u64 }
}

^attrs.abi(.c)
pub fn fl_mixed_split(p0: i64, p1: i64, p2: i64, p3: i64, p4: i64, p5: i64, s: MixedI64F64) -> i64 {
    let _ = p0 + p1 + p2 + p3 + p4 + p5;
    s.a * 10i64 + s.b.as(i64)
}

^attrs.abi(.c)
pub fn fl_f32_f64(s: F32F64) -> i64 {
    s.a.as(i64) * 10i64 + s.b.as(i64)
}

pub fn main() -> i32 {
    let r1 = fl_gp_split(1i64, 2i64, 3i64, 4i64, 5i64, TwoI64 { a: 4i64, b: 2i64 }, 7i64);
    if r1 != 427i64 { return 1; }
    let r2 = fl_sse_split(1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, TwoF64 { a: 4.0, b: 2.0 });
    if r2 != 42i64 { return 2; }
    let r3 = fl_sret_gp_split(1i64, 2i64, 3i64, 4i64, TwoI64 { a: 4i64, b: 2i64 });
    if r3.a != 4u64 or r3.b != 2u64 { return 3; }
    let r4 = fl_mixed_split(1i64, 2i64, 3i64, 4i64, 5i64, 6i64, MixedI64F64 { a: 4i64, b: 2.0 });
    if r4 != 42i64 { return 4; }
    let r5 = fl_f32_f64(F32F64 { a: 4.0f32, b: 2.0 });
    if r5 != 42i64 { return 5; }
    42
}
"#;

    // 1. Verify LLVM IR signatures on SysV AMD64 (`x86_64` Unix).
    if cfg!(all(target_arch = "x86_64", unix)) {
        let ir = emit_ir("0168_ir", src, OptimizationLevel::O0, &shared_cache);
        let find_def = |name: &str| -> String {
            ir.lines()
                .find(|l| l.starts_with("define ") && l.contains(name))
                .unwrap_or_else(|| panic!("missing define for `{name}` in IR"))
                .to_string()
        };
        let gp_def = find_def("fl_gp_split");
        assert!(
            gp_def.contains("byval(") && gp_def.contains("i64 %6"),
            "fl_gp_split must spill TwoI64 to byval and pass p6 in i64 %6:\n{gp_def}"
        );
        let sse_def = find_def("fl_sse_split");
        assert!(
            sse_def.contains("byval("),
            "fl_sse_split must spill TwoF64 to byval:\n{sse_def}"
        );
        let sret_def = find_def("fl_sret_gp_split");
        assert!(
            sret_def.contains("sret(") && sret_def.contains("byval("),
            "fl_sret_gp_split must pass sret AND spill TwoI64 to byval:\n{sret_def}"
        );
        let mixed_def = find_def("fl_mixed_split");
        assert!(
            mixed_def.contains("byval("),
            "fl_mixed_split must spill MixedI64F64 to byval:\n{mixed_def}"
        );
        let f32f64_def = find_def("fl_f32_f64");
        assert!(
            f32f64_def.contains("float") && f32f64_def.contains("double"),
            "fl_f32_f64 must coerce eightbyte 0 as float and eightbyte 1 as double:\n{f32f64_def}"
        );
    }

    // 2. Verify live Flurry-to-Flurry C ABI execution at `-O0` and `-O2`.
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        let code = build_and_run_exit_code("0168_rt", src, opt, &shared_cache);
        assert_eq!(code, 42, "0168 runtime failed at {opt:?}: exit code {code}");
    }

    // 3. Verify live Clang-linked C <-> Flurry ABI interop when `clang` is present on x86_64 Unix.
    if cfg!(all(target_arch = "x86_64", unix))
        && Command::new("clang").arg("--version").output().is_ok()
    {
        let case = TempCase::new("0168_clang");
        let fl_lib_src = r#"
^attrs.abi(.c)
struct TwoI64 { a: i64, b: i64 }

^attrs.abi(.c)
struct TwoF64 { a: f64, b: f64 }

^attrs.abi(.c)
struct MixedI64F64 { a: i64, b: f64 }

^attrs.abi(.c)
struct F32F64 { a: f32, b: f64 }

^attrs.abi(.c)
struct Big24 { a: u64, b: u64, c: u64 }

^attrs.abi(.c)
pub fn w15_fl_gp_split(p0: i64, p1: i64, p2: i64, p3: i64, p4: i64, s: TwoI64, p6: i64) -> i64 {
    let _ = p0 + p1 + p2 + p3 + p4;
    s.a * 100i64 + s.b * 10i64 + p6
}

^attrs.abi(.c)
pub fn w15_fl_sse_split(f0: f64, f1: f64, f2: f64, f3: f64, f4: f64, f5: f64, f6: f64, s: TwoF64) -> i64 {
    let _ = f0 + f1 + f2 + f3 + f4 + f5 + f6;
    s.a.as(i64) * 10i64 + s.b.as(i64)
}

^attrs.abi(.c)
pub fn w15_fl_sret_gp_split(p0: i64, p1: i64, p2: i64, p3: i64, s: TwoI64) -> Big24 {
    let _ = p0 + p1 + p2 + p3;
    Big24 { a: s.a.as(u64), b: s.b.as(u64), c: 0u64 }
}

^attrs.abi(.c)
pub fn w15_fl_mixed_split(p0: i64, p1: i64, p2: i64, p3: i64, p4: i64, p5: i64, s: MixedI64F64) -> i64 {
    let _ = p0 + p1 + p2 + p3 + p4 + p5;
    s.a * 10i64 + s.b.as(i64)
}

^attrs.abi(.c)
pub fn w15_fl_f32_f64(s: F32F64) -> i64 {
    s.a.as(i64) * 10i64 + s.b.as(i64)
}
"#;
        let c_driver = r#"
#include <stdint.h>
typedef struct { int64_t a, b; } TwoI64;
typedef struct { double a, b; } TwoF64;
typedef struct { int64_t a; double b; } MixedI64F64;
typedef struct { float a; double b; } F32F64;
typedef struct { uint64_t a, b, c; } Big24;

extern int64_t w15_fl_gp_split(int64_t, int64_t, int64_t, int64_t, int64_t, TwoI64, int64_t);
extern int64_t w15_fl_sse_split(double, double, double, double, double, double, double, TwoF64);
extern Big24 w15_fl_sret_gp_split(int64_t, int64_t, int64_t, int64_t, TwoI64);
extern int64_t w15_fl_mixed_split(int64_t, int64_t, int64_t, int64_t, int64_t, int64_t, MixedI64F64);
extern int64_t w15_fl_f32_f64(F32F64);

int main(void) {
    TwoI64 s_i = {4, 2};
    TwoF64 s_f = {4.0, 2.0};
    MixedI64F64 s_m = {4, 2.0};
    F32F64 s_ff = {4.0f, 2.0};
    if (w15_fl_gp_split(1, 2, 3, 4, 5, s_i, 7) != 427) return 11;
    if (w15_fl_sse_split(1, 2, 3, 4, 5, 6, 7, s_f) != 42) return 12;
    Big24 b = w15_fl_sret_gp_split(1, 2, 3, 4, s_i);
    if (b.a != 4 || b.b != 2 || b.c != 0) return 13;
    if (w15_fl_mixed_split(1, 2, 3, 4, 5, 6, s_m) != 42) return 14;
    if (w15_fl_f32_f64(s_ff) != 42) return 15;
    return 42;
}
"#;
        let fl_path = case.write("lib.fl", fl_lib_src);
        let obj_path = case.root.join("fl_lib.o");
        let obj_bytes = emit_artifact_path_fcu(
            &fl_path,
            &sysroot_dir(),
            &shared_cache,
            FcuBuildOptions {
                opt_level: OptimizationLevel::O2,
                lto_mode: LtoMode::None,
                jobs: 2,
                verify_modules: true,
                ..FcuBuildOptions::default()
            },
            SingleModuleArtifact::Object,
        )
        .expect("emit object for 0168 Clang interop");
        fs::write(&obj_path, obj_bytes).expect("write fl_lib.o");
        let c_path = case.write("driver.c", c_driver);
        let exe_path = case.root.join("c_interop_bin");
        let link = Command::new("clang")
            .args([
                "-O2",
                c_path.to_str().unwrap(),
                obj_path.to_str().unwrap(),
                "-o",
                exe_path.to_str().unwrap(),
            ])
            .output()
            .expect("invoke clang");
        assert!(
            link.status.success(),
            "clang link failed:\n{}",
            String::from_utf8_lossy(&link.stderr)
        );
        let run = Command::new(&exe_path).output().expect("run c_interop_bin");
        assert_eq!(
            run.status.code(),
            Some(42),
            "0168 Clang-linked ABI mismatch: exit={:?}",
            run.status.code()
        );
    }
}

#[test]
fn wave15_0169_simd_scan_and_digit_chunk_bounds_o0_and_o2() {
    let cache_holder = TempCase::new("shared_0169");
    let shared_cache = cache_holder.cache_dir();

    let src = r#"
use std.prelude.*;

fn find_x_get(s: Slice<u8>, limit_n: usize) -> usize {
    var i: usize = 0;
    while i < limit_n {
        let b: u8 = s.get(i) match {
            p? => p,
            null => break,
        };
        if b == 120 {
            break;
        }
        i = i + 1;
    }
    i
}

fn find_x_get_with_null_flag(s: Slice<u8>, limit_n: usize, saw_null: *bool) -> usize {
    var i: usize = 0;
    while i < limit_n {
        let b: u8 = s.get(i) match {
            p? => p,
            null => {
                saw_null.* = true;
                break;
            },
        };
        if b == 120 {
            break;
        }
        i = i + 1;
    }
    i
}

fn find_in_s2_bounded_by_s1(s1: Slice<u8>, s2: Slice<u8>) -> usize {
    let n: usize = s1.len();
    var i: usize = 0;
    while i < n {
        let b: u8 = s2.get(i) match {
            p? => p,
            null => break,
        };
        if b == 120 {
            break;
        }
        i = i + 1;
    }
    i
}

fn parse_str_digits(s: str, limit_n: u64) -> u64 {
    var i: u64 = 0;
    var acc: u64 = 0;
    while i < limit_n {
        let b: u8 = s.byte(i) match {
            v? => v,
            null => break,
        };
        if b < 48 or b > 57 {
            break;
        }
        acc = acc.wrapping_mul(10).wrapping_add((b - 48).as(u64));
        i = i + 1;
    }
    acc
}

fn parse_s2_digits_bounded_by_s1(s1: str, s2: str) -> u64 {
    let n: u64 = s1.byte_length().as(u64);
    var i: u64 = 0;
    var acc: u64 = 0;
    while i < n {
        let b: u8 = s2.byte(i) match {
            v? => v,
            null => break,
        };
        if b < 48 or b > 57 {
            break;
        }
        acc = acc.wrapping_mul(10).wrapping_add((b - 48).as(u64));
        i = i + 1;
    }
    acc
}

fn main() -> i32 {
    let arr: Array<u8, 20> = [
        97, 97, 97, 97, 97, 97, 97, 97,
        97, 97, 97, 97, 97, 97, 97, 97,
        120, 97, 97, 97,
    ];
    let full: Slice<u8> = arr.as_slice();
    let sub4: Slice<u8> = full.slice(0, 4) match {
        x? => x,
        null => return 1,
    };
    let sub2: Slice<u8> = full.slice(0, 2) match {
        x? => x,
        null => return 2,
    };

    -- Repro A (w44_2d): 4-byte subslice with limit_n = 16 -> MUST return 4, NOT 16!
    if find_x_get(sub4, 16) != 4 { return 10; }
    -- Valid in-bounds SIMD control: full 20-byte slice finds 'x' at index 16!
    if find_x_get(full, 20) != 16 { return 11; }
    -- PureBreakFastPath null-arm side effect preservation when s.len() < limit_n!
    var saw_null: bool = false;
    if find_x_get_with_null_flag(sub4, 16, saw_null.ref) != 4 or not saw_null { return 12; }

    -- Repro B (w44_2f): two-slice loop bounded by s1.len() -> MUST stop at s2.len() == 2!
    if find_in_s2_bounded_by_s1(full, sub2) != 2 { return 13; }

    -- Repro C (w44_2e): empty Vec<u8>.with_capacity(0).as_slice() -> MUST return 0, NOT SIGSEGV!
    var empty_v: Vec<u8> = Vec<u8>.with_capacity(0usize);
    let empty_sl: Slice<u8> = empty_v.as_slice();
    if find_x_get(empty_sl, 16) != 0 { return 14; }

    -- Repro D (w44_1k): 4-byte str slice "1234" with limit_n = 8 -> MUST return 1234, NOT 12349999!
    let full_s: str = "12349999xxxx";
    let sub_s: str = full_s.slice(0, 4) match {
        x? => x,
        null => return 15,
    };
    if parse_str_digits(sub_s, 8) != 1234 { return 16; }
    -- Valid in-bounds 8-digit SWAR control:
    if parse_str_digits(full_s, 12) != 12349999 { return 17; }

    -- Repro E (w44_1l): two-str loop bounded by s1.byte_length() -> MUST stop at s2 len 4!
    if parse_s2_digits_bounded_by_s1(full_s, sub_s) != 1234 { return 18; }

    42
}
"#;

    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        let code = build_and_run_exit_code("0169", src, opt, &shared_cache);
        assert_eq!(code, 42, "0169 failed at {opt:?}: exit code {code}");
    }
}

#[test]
fn wave15_0170_str_match_emit_alias_record_closure_o0_and_o2() {
    let cache_holder = TempCase::new("shared_0170");
    let shared_cache = cache_holder.cache_dir();

    let src = r#"
struct RefBox {
    p: *bool,
}

-- Vector A: `mp` aliases `matched` BEFORE the `if not matched` run!
fn dispatch_alias(s_in: str) -> i32 {
    var matched: bool = false;
    var s: str = s_in;
    var out: i32 = 0;
    let mp: *bool = matched.ref;
    if not matched and s == "a" {
        matched = true;
        out = out + 10;
        mp.* = false;
        s = "b";
    }
    if not matched and s == "b" {
        matched = true;
        out = out + 32;
    }
    out
}

-- Vector B: `matched.ref` taken INSIDE `then_br` wrapped in a `Record`!
fn dispatch_record_ref(s_in: str) -> i32 {
    var matched: bool = false;
    var s: str = s_in;
    var out: i32 = 0;
    if not matched and s == "a" {
        matched = true;
        out = out + 10;
        let b = RefBox { p: matched.ref };
        b.p.* = false;
        s = "b";
    }
    if not matched and s == "b" {
        matched = true;
        out = out + 32;
    }
    out
}

-- Vector C: closure captures `matched` and resets it to `false` when called!
fn dispatch_closure_reset(s_in: str) -> i32 {
    var matched: bool = false;
    var s: str = s_in;
    var out: i32 = 0;
    let reset = || { matched = false; };
    if not matched and s == "a" {
        matched = true;
        out = out + 10;
        reset();
        s = "b";
    }
    if not matched and s == "b" {
        matched = true;
        out = out + 32;
    }
    out
}

-- Positive non-aliased control: still dispatches cleanly!
fn dispatch_clean(s_in: str) -> i32 {
    var matched: bool = false;
    var out: i32 = 0;
    if not matched and s_in == "a" {
        matched = true;
        out = 10;
    }
    if not matched and s_in == "b" {
        matched = true;
        out = 42;
    }
    out
}

fn main() -> i32 {
    if dispatch_alias("a") != 42 { return 1; }
    if dispatch_record_ref("a") != 42 { return 2; }
    if dispatch_closure_reset("a") != 42 { return 3; }
    if dispatch_clean("b") != 42 { return 4; }
    if dispatch_clean("a") != 10 { return 5; }
    42
}
"#;

    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        let code = build_and_run_exit_code("0170", src, opt, &shared_cache);
        assert_eq!(code, 42, "0170 failed at {opt:?}: exit code {code}");
    }
}

#[test]
fn wave15_0171_noalias_quote_env_params_o0_and_o2_and_ir() {
    let cache_holder = TempCase::new("shared_0171");
    let shared_cache = cache_holder.cache_dir();

    let src = r#"
use std.sync.atomics.{AtomicU64, AtomicOrdering, static_atomic_u64};

static G: AtomicU64 = static_atomic_u64(0u64);
const DEF_VAL: i32 = 0;

fn env_aliases_param(p: *i32) -> i32
where
    quote .env_q: lift *i32 = DEF_VAL.ref,
{
    let a: i32 = p.*;
    env_q.* = a + 32;
    let b: i32 = p.*;
    a + b
}

fn read_write_env(p: *i32, n: i32) -> i32
where
    quote .env_q: lift *i32 = DEF_VAL.ref,
{
    var acc: i32 = 0;
    var i: i32 = 0;
    while i < n {
        let before: i32 = p.*;
        env_q.* = before + 32;
        let after: i32 = p.*;
        acc = acc + before + after;
        i = i + 1;
    }
    acc
}

fn dse_env(p: *i32, n: i32) -> i32
where
    quote .env_q: lift *i32 = DEF_VAL.ref,
{
    var acc: i32 = 0;
    var i: i32 = 0;
    while i < n {
        p.* = 42;
        acc = acc + env_q.*;
        p.* = 7;
        i = i + 1;
    }
    acc
}

fn main() -> i32 {
    var x: i32 = 10;
    var dummy: i32 = 999;
    let n: i32 = (G.load(AtomicOrdering.seq_cst) + 1u64).as(i32);
    let p_ptr: *i32 = if n == 1 { x.ref } else { dummy.ref };
    let q_ptr: *i32 = if n == 1 { x.ref } else { dummy.ref };

    if env_aliases_param(p_ptr, .env_q = q_ptr) != 52 { return 1; }
    x = 10;
    if read_write_env(p_ptr, n, .env_q = q_ptr) != 52 { return 2; }
    x = 10;
    if dse_env(p_ptr, n, .env_q = q_ptr) != 42 { return 3; }
    42
}
"#;

    let ir = emit_ir("0171_ir", src, OptimizationLevel::O0, &shared_cache);
    for fn_name in ["env_aliases_param", "read_write_env", "dse_env"] {
        let def = ir
            .lines()
            .find(|l| l.starts_with("define ") && l.contains(fn_name))
            .unwrap_or_else(|| panic!("missing define for `{fn_name}` in IR"));
        assert!(
            !def.contains("noalias"),
            "`{fn_name}` must NOT have `noalias` alongside unseparated `quote .env_q: lift *i32`:\n{def}"
        );
    }

    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        let code = build_and_run_exit_code("0171", src, opt, &shared_cache);
        assert_eq!(code, 42, "0171 failed at {opt:?}: exit code {code}");
    }
}

#[test]
fn wave15_0172_comptime_ensures_and_requires_e2e() {
    let cache_holder = TempCase::new("shared_0172");
    let shared_cache = cache_holder.cache_dir();

    // 1. Official spec counterexample `BrokenStorageType(.real)` MUST be rejected!
    let bad_broken_storage = r#"
enum StorageKind { integer, real }

pure comptime fn BrokenStorageType(kind: StorageKind) -> result: Type
where ensures result == u32 or result == f32
{
    kind match {
        .integer => u32,
        .real => bool,
    }
}

fn main() -> i32 {
    let sz: usize = comptime { Type.size_of(BrokenStorageType(.real)) };
    sz.as(i32)
}
"#;
    let c1 = TempCase::new("0172_broken_storage");
    let p1 = c1.write("main.fl", bad_broken_storage);
    let r1 = check_path_fcu(&p1, &sysroot_dir(), &shared_cache, 2);
    assert!(
        r1.as_ref().is_err() || r1.as_ref().is_ok_and(|rep| rep.error_count > 0),
        "BrokenStorageType(.real) must fail comptime `ensures` verification"
    );

    // 2. Integer `ensures result > 0` violated (`LiePos(1) == -99`) MUST be rejected!
    let bad_lie_pos = r#"
pure comptime fn LiePos(x: Integer) -> result: Integer
where ensures result > 0
{
    x - 100
}

fn main() -> i32 {
    let v: i32 = comptime { LiePos(1).as(i32) };
    v
}
"#;
    let c2 = TempCase::new("0172_lie_pos");
    let p2 = c2.write("main.fl", bad_lie_pos);
    let r2 = check_path_fcu(&p2, &sysroot_dir(), &shared_cache, 2);
    assert!(
        r2.as_ref().is_err() || r2.as_ref().is_ok_and(|rep| rep.error_count > 0),
        "LiePos(1) must fail comptime `ensures` verification"
    );

    // 3. Division-by-zero inside `requires (10 / d) == 5` MUST be rejected!
    let bad_req_div0 = r#"
pure comptime fn bad_req(d: i32) -> i32
where requires (10 / d) == 5
{
    42
}

fn main() -> i32 {
    let r: i32 = comptime { bad_req(0) };
    r
}
"#;
    let c3 = TempCase::new("0172_req_div0");
    let p3 = c3.write("main.fl", bad_req_div0);
    let r3 = check_path_fcu(&p3, &sysroot_dir(), &shared_cache, 2);
    assert!(
        r3.as_ref().is_err() || r3.as_ref().is_ok_and(|rep| rep.error_count > 0),
        "bad_req(0) must propagate DivisionByZero in comptime `requires`"
    );

    // 4. Positive controls (`BrokenStorageType(.integer)`, `LiePos(200)`, `bad_req(2)`) MUST pass!
    let ok_src = r#"
enum StorageKind { integer, real }

pure comptime fn BrokenStorageType(kind: StorageKind) -> result: Type
where ensures result == u32 or result == f32
{
    kind match {
        .integer => u32,
        .real => bool,
    }
}

pure comptime fn LiePos(x: Integer) -> result: Integer
where ensures result > 0
{
    x - 100
}

pure comptime fn bad_req(d: i32) -> i32
where requires (10 / d) == 5
{
    42
}

fn main() -> i32 {
    let sz: usize = comptime { Type.size_of(BrokenStorageType(.integer)) };
    let pos: i32 = comptime { LiePos(200).as(i32) };
    let ok: i32 = comptime { bad_req(2) };
    if sz == 4usize and pos == 100 and ok == 42 { 42 } else { 1 }
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        let code = build_and_run_exit_code("0172_ok", ok_src, opt, &shared_cache);
        assert_eq!(code, 42, "0172 positive control failed at {opt:?}: {code}");
    }
}

#[test]
fn wave15_0173_match_moving_arm_clears_scrutinee_osdcu_live_bit() {
    let cache_holder = TempCase::new("shared_0173");
    let shared_cache = cache_holder.cache_dir();

    let src = r#"
use std.mem.{Allocator, AllocErr, Box, DefaultAllocator, Layout, RawBlock};
use std.sync.RwLock;
use std.sync.atomics.{AtomicU64, AtomicOrdering, static_atomic_u64};

static DEALLOCS: AtomicU64 = static_atomic_u64(0u64);

struct TrackAlloc {}
unsafe impl Allocator for TrackAlloc {
    spec fn alloc_state_view(*self) -> MemoryView {
        DEALLOCS'cell
    }
    fn allocate(*self, layout: Layout) -> !AllocErr RawBlock {
        DefaultAllocator.default.allocate(layout)
    }
    fn allocate_zeroed(*self, layout: Layout) -> !AllocErr RawBlock {
        DefaultAllocator.default.allocate_zeroed(layout)
    }
    unsafe fn deallocate(*self, block: RawBlock) {
        let _ = DEALLOCS.fetch_add(1u64, AtomicOrdering.seq_cst);
        unsafe { DefaultAllocator.default.deallocate(block); }
    }
    unsafe fn reallocate(*self, block: RawBlock, layout: Layout) -> !AllocErr RawBlock {
        unsafe { DefaultAllocator.default.reallocate(block, layout) }
    }
}

effect inner_eff(catch k: builtin.Continuation) -> i32;
effect outer_bail(catch k: builtin.Continuation) -> i32;

-- Repro A (v14_so10): single capturing abort after moving `Box` out of rvalue `match` scrutinee!
fn single_cap_abort_rvalue_box(a: *TrackAlloc) -> i32 {
    do {
        let bx = Box<i32, .A = TrackAlloc, .allocator = a>.new(42) match {
            v! => v,
            error _ => std.process.abort(),
        };
        let v = outer_bail()#;
        v + bx.get()
    }# {
        outer_bail(k) => {
            let _ = k;
            40
        },
    }
}

-- Repro B (v14_so12): 100%-safe RwLock exclusivity after moving `RwLockReadGuard` out of rvalue `match`!
fn single_cap_abort_rvalue_rwlock(rw: *RwLock<i32>) -> i32 {
    do {
        let r = rw.try_read() match {
            g! => g,
            error _ => std.process.abort(),
        };
        let v = outer_bail()#;
        v + r.get()
    }# {
        outer_bail(k) => {
            let _ = k;
            40
        },
    }
}

-- Repro C (w42_35e): two-effect capturing abort with custom-allocator `Box` inside `k`!
fn two_effect_cap_abort_box(a: *TrackAlloc) -> i32 {
    do {
        do {
            let bx = Box<i32, .A = TrackAlloc, .allocator = a>.new(99) match {
                v! => v,
                error _ => std.process.abort(),
            };
            let v = inner_eff()#;
            v + bx.get()
        }# {
            inner_eff(k) => {
                let x = outer_bail()#;
                let _ = k;
                x
            },
        }
    }# {
        outer_bail(k) => {
            let _ = k;
            40
        },
    }
}

-- Repro D: user-local scrutinee `let res = rw.try_read(); res match { g! => g, ... }`!
fn single_cap_abort_local_rwlock(rw: *RwLock<i32>) -> i32 {
    do {
        let res = rw.try_read();
        let r = res match {
            g! => g,
            error _ => std.process.abort(),
        };
        let v = outer_bail()#;
        v + r.get()
    }# {
        outer_bail(k) => {
            let _ = k;
            40
        },
    }
}

fn main() -> i32 {
    let a = TrackAlloc {};

    -- Repro A: DEALLOCS MUST be exact 1 (never 2)!
    DEALLOCS.store(0u64, AtomicOrdering.seq_cst);
    if single_cap_abort_rvalue_box(a.ref) != 40 { return 1; }
    if DEALLOCS.load(AtomicOrdering.seq_cst) != 1u64 { return 2; }

    -- Repro C (w42_35e): DEALLOCS MUST be exact 1 (never 0 or 2)!
    DEALLOCS.store(0u64, AtomicOrdering.seq_cst);
    if two_effect_cap_abort_box(a.ref) != 40 { return 3; }
    if DEALLOCS.load(AtomicOrdering.seq_cst) != 1u64 { return 4; }

    -- Repro B: RwLock exclusivity MUST hold while r_main is alive!
    var rw = RwLock<i32>.new(10);
    let r_main = rw.read();
    if single_cap_abort_rvalue_rwlock(rw.ref) != 40 { return 5; }
    let blocked1 = rw.try_write() match {
        w! => {
            w.as_ptr().* = 999;
            false
        },
        error _ => true,
    };
    if not blocked1 { return 6; }

    -- Repro D: user-local scrutinee RwLock exclusivity MUST hold!
    if single_cap_abort_local_rwlock(rw.ref) != 40 { return 7; }
    let blocked2 = rw.try_write() match {
        w! => {
            w.as_ptr().* = 999;
            false
        },
        error _ => true,
    };
    if not blocked2 { return 8; }
    if r_main.get() != 10 { return 9; }

    42
}
"#;

    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        let code = build_and_run_exit_code("0173", src, opt, &shared_cache);
        assert_eq!(code, 42, "0173 failed at {opt:?}: exit code {code}");
    }
}
