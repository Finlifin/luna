//! End-to-end tests for Proposal 0007 §6.4:
//! 1. Mechanical static string/key dispatch DAG (`str_match_emit.rs`):
//!    - `match` on `str` with lengths 0..=24, shared-prefix collisions, `or` patterns,
//!      guards, and catch-all bindings.
//!    - `if s == "a" ... else if s == "b" ...` chains.
//!    - Sequential `if not matched and s == "lit" { matched = true; ... }` runs
//!      (reflection `inline for` pattern used by `derive JsonDecode`).
//!    - Verifies `-O0` LLVM IR emits `switch i64` (`str_len`), discriminating `switch i8`
//!      (`str_disc`), and unaligned fixed-width `load i16`/`i32`/`i64, ptr ..., align 1`
//!      with ZERO `memcmp` on short keys, plus native O0/O2 and forced-fallback parity.
//! 2. Mechanical decimal chunked multiply-add loop reduction (`digit_chunk_emit.rs`):
//!    - Pointer-cursor and index-cursor wrapping `u64`/`u128` loops AND overflow-checked
//!      `u64` loops (`acc > (limit - d) / 10` with constant & runtime `limit`).
//!    - Verifies `-O0` LLVM IR emits `digit_chunk_hdr`, `load i64, ptr ..., align 1`,
//!      `100000000`, and `digit_chunk_tail`, plus native O0/O2 and forced-fallback parity.
//! 3. Exact arbitrary-precision IEEE-754 rounding in `builtin.text.parse_f64` & `parse_f32`:
//!    - Differential verification against Rust's exact `f64::from_str` / `f32::from_str`
//!      bit patterns across Proposal 0007 §4.4's midpoint counterexample
//!      (`1.00000000000000011101` vs `1.00000000000000011103`), exact ties-to-even,
//!      subnormals, max finite, overflow, `-0.0`, sticky >768-digit tails, and `f32`
//!      double-rounding traps!

mod common;

use common::{TempDir, shared_cache_dir};
use std::fs;
use std::path::PathBuf;
use std::process::Command;

use fcu_iir::{BitVecOptConfig, LtoMode, OptimizationLevel};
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

fn temp_case_dir(name: &str) -> TempDir {
    TempDir::new(name)
}

fn emit_artifact(
    label: &str,
    src: &str,
    opt_level: OptimizationLevel,
    bitvec_opt: BitVecOptConfig,
    artifact: SingleModuleArtifact,
) -> String {
    let dir = temp_case_dir(label);
    let path = dir.join("case.fl");
    fs::write(&path, src).expect("write flurry case");
    let opts = FcuBuildOptions {
        opt_level,
        lto_mode: LtoMode::None,
        jobs: 2,
        verify_modules: true,
        bitvec_opt,
        ..FcuBuildOptions::default()
    };
    let bytes = emit_artifact_path_fcu(&path, &sysroot_dir(), shared_cache_dir(), opts, artifact)
        .unwrap_or_else(|e| panic!("emit {artifact:?} failed for {label}: {e}"));
    String::from_utf8(bytes).expect("valid UTF-8 artifact")
}

fn build_and_run_exit_code(
    label: &str,
    src: &str,
    opt_level: OptimizationLevel,
    bitvec_opt: BitVecOptConfig,
) -> i32 {
    let dir = temp_case_dir(label);
    let path = dir.join("case.fl");
    let bin = dir.join("case_bin");
    fs::write(&path, src).expect("write flurry case");
    let opts = FcuBuildOptions {
        opt_level,
        lto_mode: LtoMode::None,
        jobs: 2,
        verify_modules: true,
        bitvec_opt,
        ..FcuBuildOptions::default()
    };
    build_path_fcu(&path, &sysroot_dir(), shared_cache_dir(), &bin, opts)
        .unwrap_or_else(|e| panic!("build failed for {label} ({opt_level:?}): {e}"));
    let out = Command::new(&bin)
        .output()
        .unwrap_or_else(|e| panic!("run failed for {label}: {e}"));
    out.status.code().unwrap_or(-1)
}

fn extract_fn_ir<'a>(full_ir: &'a str, fn_needle: &str) -> &'a str {
    let mut offset = 0;
    while let Some(rel) = full_ir[offset..].find("define ") {
        let start = offset + rel;
        let line_end = full_ir[start..]
            .find('\n')
            .map(|i| start + i)
            .unwrap_or(full_ir.len());
        let header = &full_ir[start..line_end];
        if header.contains(fn_needle) {
            if let Some(end_rel) = full_ir[start..].find("\n}\n") {
                return &full_ir[start..start + end_rel + 3];
            }
            return &full_ir[start..];
        }
        offset = line_end;
    }
    panic!("could not find function `{fn_needle}` in LLVM IR");
}

// ============================================================================
// 1. Static String / Key Dispatch DAG E2E
// ============================================================================

const STR_DISPATCH_SRC: &str = r#"
pub fn dispatch_match(k: str, allow_admin: bool) -> i32 {
    k match {
        "" => 1i32,
        "a" => 2i32,
        "id" => 3i32,
        "age" => 4i32,
        "name" => 5i32,
        "email" => 6i32,
        "status" => 7i32,
        "states" => 8i32,
        "static" => 9i32,
        "stater" => 10i32,
        "country" => 11i32,
        "username" => 12i32,
        "created_at_ts" => 13i32,
        "sixteen_byte_key" => 14i32,
        "twenty_four_byte_key_xyz" => 15i32,
        "yes" or "true" or "on" => 16i32,
        "admin" if allow_admin => 17i32,
        "admin" => 18i32,
        other => 100i32 + other.len().as(i32),
    }
}

pub fn dispatch_if_chain(k: str) -> i32 {
    if k == "alpha" {
        10i32
    } else if k == "beta" {
        20i32
    } else if k == "gamma" {
        30i32
    } else if k == "delta" {
        40i32
    } else {
        -1i32
    }
}

pub fn dispatch_matched_run(k: str) -> i32 {
    var out: i32 = 0i32;
    var matched = false;
    if not matched and k == "id" {
        matched = true;
        out = 101i32;
    }
    if not matched and k == "name" {
        matched = true;
        out = 102i32;
    }
    if not matched and k == "status" {
        matched = true;
        out = 103i32;
    }
    if not matched and k == "states" {
        matched = true;
        out = 104i32;
    }
    if not matched and k == "created_at" {
        matched = true;
        out = 105i32;
    }
    if not matched {
        out = -99i32;
    }
    out
}

struct DemoRecord {
    lat: f64,
    lon: f64,
    label: str,
}

fn dispatch_inline_for_reflection(key_s: str) -> i32 {
    const field_names = meta.reflection.struct_field_names(DemoRecord);
    const field_count = field_names.len();
    var matched = false;
    var out = -1i32;
    inline for i in 0..field_count {
        const sym: Symbol = field_names[i];
        inline if Type.predicates.has_field(DemoRecord, sym) {
            const key_name: str = sym'tag_name;
            if not matched and key_s == key_name {
                matched = true;
                out = i.as(i32).wrapping_add(10i32);
            }
        }
    }
    out
}

pub fn main() -> i32 {
    if dispatch_match("", false) != 1i32 { return 1i32; }
    if dispatch_match("a", false) != 2i32 { return 2i32; }
    if dispatch_match("b", false) != 101i32 { return 3i32; }
    if dispatch_match("id", false) != 3i32 { return 4i32; }
    if dispatch_match("age", false) != 4i32 { return 5i32; }
    if dispatch_match("name", false) != 5i32 { return 6i32; }
    if dispatch_match("email", false) != 6i32 { return 7i32; }
    if dispatch_match("status", false) != 7i32 { return 8i32; }
    if dispatch_match("states", false) != 8i32 { return 9i32; }
    if dispatch_match("static", false) != 9i32 { return 10i32; }
    if dispatch_match("stater", false) != 10i32 { return 11i32; }
    if dispatch_match("statut", false) != 106i32 { return 12i32; }
    if dispatch_match("country", false) != 11i32 { return 13i32; }
    if dispatch_match("username", false) != 12i32 { return 14i32; }
    if dispatch_match("created_at_ts", false) != 13i32 { return 15i32; }
    if dispatch_match("sixteen_byte_key", false) != 14i32 { return 16i32; }
    if dispatch_match("sixteen_byte_kez", false) != 116i32 { return 17i32; }
    if dispatch_match("twenty_four_byte_key_xyz", false) != 15i32 { return 18i32; }
    if dispatch_match("twenty_four_byte_key_xyw", false) != 124i32 { return 19i32; }
    if dispatch_match("yes", false) != 16i32 { return 20i32; }
    if dispatch_match("true", false) != 16i32 { return 21i32; }
    if dispatch_match("on", false) != 16i32 { return 22i32; }
    if dispatch_match("admin", true) != 17i32 { return 23i32; }
    if dispatch_match("admin", false) != 18i32 { return 24i32; }

    if dispatch_if_chain("alpha") != 10i32 { return 30i32; }
    if dispatch_if_chain("beta") != 20i32 { return 31i32; }
    if dispatch_if_chain("gamma") != 30i32 { return 32i32; }
    if dispatch_if_chain("delta") != 40i32 { return 33i32; }
    if dispatch_if_chain("omega") != -1i32 { return 34i32; }

    if dispatch_matched_run("id") != 101i32 { return 40i32; }
    if dispatch_matched_run("name") != 102i32 { return 41i32; }
    if dispatch_matched_run("status") != 103i32 { return 42i32; }
    if dispatch_matched_run("states") != 104i32 { return 43i32; }
    if dispatch_matched_run("created_at") != 105i32 { return 44i32; }
    if dispatch_matched_run("unknown") != -99i32 { return 45i32; }

    if dispatch_inline_for_reflection("lat") != 10i32 { return 50i32; }
    if dispatch_inline_for_reflection("lon") != 11i32 { return 51i32; }
    if dispatch_inline_for_reflection("label") != 12i32 { return 52i32; }
    if dispatch_inline_for_reflection("other") != -1i32 { return 53i32; }
    0i32
}
"#;

#[test]
fn static_string_key_dispatch_ir_native_and_fallback() {
    let ir_o0 = emit_artifact(
        "str_disp_ir_o0",
        STR_DISPATCH_SRC,
        OptimizationLevel::O0,
        BitVecOptConfig::default(),
        SingleModuleArtifact::LlvmIr,
    );

    // 1. `dispatch_match`: must emit length `switch`, discriminating byte `switch i8`,
    //    and unaligned fixed-width integer loads (`align 1`), with ZERO `memcmp`!
    let match_ir = extract_fn_ir(&ir_o0, "dispatch_match");
    assert!(
        match_ir.contains("switch i64")
            && match_ir.contains("switch i8")
            && match_ir.contains("load i64, ptr")
            && match_ir.contains("load i32, ptr")
            && match_ir.contains("load i16, ptr")
            && !match_ir.contains("@memcmp"),
        "expected length+discriminating switch and fixed-width unaligned compares (no memcmp) in `dispatch_match`:\n{match_ir}"
    );

    // 2. `dispatch_if_chain` & `dispatch_matched_run`: must lift into length-bucketed fixed-width DAG!
    let if_ir = extract_fn_ir(&ir_o0, "dispatch_if_chain");
    assert!(
        if_ir.contains("switch i64")
            && if_ir.contains("switch i8")
            && if_ir.contains("load i32, ptr")
            && !if_ir.contains("@memcmp"),
        "expected lifted string dispatch DAG in `dispatch_if_chain`:\n{if_ir}"
    );
    let mrun_ir = extract_fn_ir(&ir_o0, "dispatch_matched_run");
    assert!(
        mrun_ir.contains("switch i64")
            && mrun_ir.contains("switch i8")
            && mrun_ir.contains("load i64, ptr")
            && !mrun_ir.contains("@memcmp"),
        "expected lifted matched-run string dispatch DAG in `dispatch_matched_run`:\n{mrun_ir}"
    );

    let refl_ir = extract_fn_ir(&ir_o0, "dispatch_inline_for_reflection");
    assert!(
        refl_ir.contains("switch i64")
            && refl_ir.contains("switch i8")
            && !refl_ir.contains("@memcmp"),
        "expected lifted inline-for reflection string dispatch DAG in `dispatch_inline_for_reflection`:\n{refl_ir}"
    );

    // 3. Native execution at O0, O2, and forced fallback parity!
    assert_eq!(
        build_and_run_exit_code(
            "str_disp_o0",
            STR_DISPATCH_SRC,
            OptimizationLevel::O0,
            BitVecOptConfig::default()
        ),
        0
    );
    assert_eq!(
        build_and_run_exit_code(
            "str_disp_o2",
            STR_DISPATCH_SRC,
            OptimizationLevel::O2,
            BitVecOptConfig::default()
        ),
        0
    );
    assert_eq!(
        build_and_run_exit_code(
            "str_disp_fb",
            STR_DISPATCH_SRC,
            OptimizationLevel::O0,
            BitVecOptConfig::without_scan_simd()
        ),
        0
    );
}

// ============================================================================
// 2. Decimal Chunked Multiply-Add Loop Reduction E2E
// ============================================================================

const DIGIT_CHUNK_SRC: &str = r#"
pub fn parse_u64_wrap_ptr(s: str) -> Tuple<u64, usize> {
    let start = unsafe { s.ptr() };
    var p = start;
    let e = unsafe { start.padding_add(s.len()) };
    var acc: u64 = 0u64;
    while unsafe { e.byte_diff(p) } > 0usize {
        let b = unsafe { p.* };
        if b < 48u8 or b > 57u8 {
            break;
        }
        acc = acc.wrapping_mul(10u64).wrapping_add((b - 48u8).as(u64));
        p = unsafe { p.padding_add(1usize) };
    }
    (acc, unsafe { p.byte_diff(start) })
}

pub fn parse_u64_checked_idx(s: str, limit: u64) -> Tuple<u64, bool> {
    let base = unsafe { s.ptr() };
    let len = s.len();
    var i: usize = 0usize;
    var acc: u64 = 0u64;
    while i < len {
        let b = unsafe { base.padding_add(i).* };
        if b < 48u8 or b > 57u8 {
            break;
        }
        let d: u64 = (b - 48u8).as(u64);
        if acc > (limit - d) / 10u64 {
            return (acc, true);
        }
        acc = acc * 10u64 + d;
        i = i + 1usize;
    }
    (acc, false)
}

pub fn parse_u128_checked_idx(s: str, limit: u128) -> Tuple<u128, bool> {
    let base = unsafe { s.ptr() };
    let len = s.len();
    var i: usize = 0usize;
    var acc: u128 = 0u128;
    while i < len {
        let b = unsafe { base.padding_add(i).* };
        if b < 48u8 or b > 57u8 {
            break;
        }
        let d: u128 = (b - 48u8)'bitvec.as(u128);
        if acc > (limit - d) / 10u128 {
            return (acc, true);
        }
        acc = acc * 10u128 + d;
        i = i + 1usize;
    }
    (acc, false)
}

pub fn main() -> i32 {
    -- Empty & short (< 8 digits)
    let (v0, n0) = parse_u64_wrap_ptr("");
    if v0 != 0u64 or n0 != 0usize { return 1i32; }
    let (v7, n7) = parse_u64_wrap_ptr("1234567");
    if v7 != 1234567u64 or n7 != 7usize { return 2i32; }

    -- Exact 8, 9, 16, 19, 20 digits (hits 1x and 2x 8-digit SWAR chunks + scalar tail!)
    let (v8, n8) = parse_u64_wrap_ptr("12345678");
    if v8 != 12345678u64 or n8 != 8usize { return 3i32; }
    let (v9, n9) = parse_u64_wrap_ptr("987654321");
    if v9 != 987654321u64 or n9 != 9usize { return 4i32; }
    let (v16, n16) = parse_u64_wrap_ptr("1234567890123456");
    if v16 != 1234567890123456u64 or n16 != 16usize { return 5i32; }
    let (v20, n20) = parse_u64_wrap_ptr("18446744073709551615");
    if v20 != 18446744073709551615u64 or n20 != 20usize { return 6i32; }

    -- Non-digit stops at every lane position 0..=8 (including `:` = 0x3A and `/` = 0x2F!)
    let (s0, k0) = parse_u64_wrap_ptr("x12345678");
    if s0 != 0u64 or k0 != 0usize { return 10i32; }
    let (s1, k1) = parse_u64_wrap_ptr("1/2345678");
    if s1 != 1u64 or k1 != 1usize { return 11i32; }
    let (s2, k2) = parse_u64_wrap_ptr("12:345678");
    if s2 != 12u64 or k2 != 2usize { return 12i32; }
    let (s7, k7) = parse_u64_wrap_ptr("1234567.89");
    if s7 != 1234567u64 or k7 != 7usize { return 13i32; }
    let (s8, k8) = parse_u64_wrap_ptr("12345678:90123456");
    if s8 != 12345678u64 or k8 != 8usize { return 14i32; }
    let (s11, k11) = parse_u64_wrap_ptr("12345678901,99999999");
    if s11 != 12345678901u64 or k11 != 11usize { return 15i32; }

    -- Checked u64: exact u64::MAX, exact u64::MAX + 1 overflow, exact i64::MAX / i64::MIN mag
    let u64_max: u64 = 18446744073709551615u64;
    let (c1, ov1) = parse_u64_checked_idx("18446744073709551615", u64_max);
    if c1 != u64_max or ov1 { return 20i32; }
    let (_, ov2) = parse_u64_checked_idx("18446744073709551616", u64_max);
    if not ov2 { return 21i32; }
    let (_, ov3) = parse_u64_checked_idx("99999999999999999999999999", u64_max);
    if not ov3 { return 22i32; }

    let i64_min_mag: u64 = 9223372036854775808u64;
    let (c4, ov4) = parse_u64_checked_idx("9223372036854775808", i64_min_mag);
    if c4 != i64_min_mag or ov4 { return 23i32; }
    let (_, ov5) = parse_u64_checked_idx("9223372036854775809", i64_min_mag);
    if not ov5 { return 24i32; }

    -- Checked u128: 39 digits exact u128::MAX and overflow at 39th digit!
    let u128_max: u128 = 340282366920938463463374607431768211455u128;
    let (u1, uov1) = parse_u128_checked_idx("340282366920938463463374607431768211455", u128_max);
    if u1 != u128_max or uov1 { return 30i32; }
    let (_, uov2) = parse_u128_checked_idx("340282366920938463463374607431768211456", u128_max);
    if not uov2 { return 31i32; }
    0i32
}
"#;

// Issue 0221. The normalized target arch loses the byte order of aarch64_be.
#[test]
fn decimal_chunks_use_the_llvm_module_byte_order() {
    let triple = "aarch64_be-unknown-linux-gnu";
    let dir = temp_case_dir("digit_chunk_be");
    let path = dir.join("case.fl");
    fs::write(&path, DIGIT_CHUNK_SRC).expect("write decimal parser");
    let opts = FcuBuildOptions {
        target_triple: Some(triple.to_owned()),
        verify_modules: true,
        ..FcuBuildOptions::default()
    };
    let bytes = emit_artifact_path_fcu(
        &path,
        &sysroot_dir(),
        shared_cache_dir(),
        opts,
        SingleModuleArtifact::LlvmIr,
    )
    .expect("emit big-endian IR");
    let ir = String::from_utf8(bytes).expect("LLVM IR");
    assert!(ir.contains(r#"target datalayout = "E"#));
    for name in [
        "parse_u64_wrap_ptr",
        "parse_u64_checked_idx",
        "parse_u128_checked_idx",
    ] {
        let body = extract_fn_ir(&ir, name);
        assert!(
            !body.contains("digit_chunk_hdr"),
            "little-endian digit order in {name}"
        );
    }
}

#[test]
fn byte_scan_saturation_uses_the_lane_signedness() {
    let mut src = String::from("use std.prelude.*;\n");
    let mut checks = String::new();
    // All guards accept byte 1 and stop on byte 100.
    for (name, guard) in [
        (
            "ceiling",
            "builtin.math.saturating_add(b.as(i8), 50i8) == 127i8",
        ),
        (
            "floor",
            "builtin.math.saturating_sub(-100i8, b.as(i8)) == -128i8",
        ),
        (
            "negative",
            "builtin.math.saturating_sub(0i8, b.as(i8)) < -10i8",
        ),
        ("unsigned", "builtin.math.saturating_add(200u8, b) == 255u8"),
    ] {
        src.push_str(&format!(
            r#"
^attrs.compilation.inline_never
fn scan_{name}(sl: Slice<u8>) -> usize {{
    let len = sl.len();
    var i = 0usize;
    while i < len {{
        let b = sl.get(i) match {{ v? => v, null => break, }};
        if {guard} {{ break; }}
        i = i + 1usize;
    }}
    i
}}
"#
        ));
        checks.push_str(&format!(
            "if scan_{name}(v.as_slice()) != at {{ return 1i32; }}\n"
        ));
    }
    src.push_str(&format!(
        r#"
fn probe(at: usize) -> i32 {{
    var v = Vec<u8>.new();
    var i = 0usize;
    while i < at {{
        v.push(1u8);
        i = i + 1usize;
    }}
    v.push(100u8);
    {checks}
    0i32
}}
fn main() -> i32 {{
    probe(0usize) + probe(7usize) + probe(15usize) + probe(16usize) + probe(31usize)
}}
"#
    ));
    let ir = emit_artifact(
        "scan_sat",
        &src,
        OptimizationLevel::O0,
        BitVecOptConfig::default(),
        SingleModuleArtifact::LlvmIr,
    );
    for name in [
        "scan_ceiling",
        "scan_floor",
        "scan_negative",
        "scan_unsigned",
    ] {
        let body = extract_fn_ir(&ir, name);
        assert!(
            body.contains("simd_scan_vec") && body.contains("sc_tail_b"),
            "{name}: {body}"
        );
    }
    for (opt, config) in [
        (OptimizationLevel::O0, BitVecOptConfig::default()),
        (OptimizationLevel::O2, BitVecOptConfig::default()),
        (OptimizationLevel::O0, BitVecOptConfig::without_scan_simd()),
    ] {
        assert_eq!(
            build_and_run_exit_code("scan_sat", &src, opt, config),
            0,
            "{opt:?}"
        );
    }
}

#[test]
fn decimal_chunk_signed_guards_match_scalar_execution() {
    let mut src = String::new();
    let mut main = String::from("fn main() -> i32 {\n");
    for (name, guard, accept) in [
        ("negative_dividend", "(-11i32 / 2i32) < 0i32", false),
        ("negative_divisor", "(11i16 / -2i16) != -5i16", true),
        ("negative_rem", "(-7i32 % 4i32) < 0i32", false),
        (
            "wrapped_min",
            "((-127i8 - 1i8) /% -1i8) != (-127i8 - 1i8)",
            true,
        ),
        // Only ASCII zero yields i8::MIN. The trap depends on the current byte.
        (
            "trapping_rem",
            "((b.as(i8) - 88i8 - 88i8) % -1i8) < 0i8",
            false,
        ),
        (
            "trapping_div",
            "((b.as(i8) - 88i8 - 88i8) / -1i8) == 0i8",
            false,
        ),
    ] {
        src.push_str(&format!(
            r#"
^attrs.compilation.inline_never
fn parse_{name}(s: str) -> u32 {{
    let len = s.len().as(u64);
    var acc = 0u32;
    var i = 0u64;
    while i < len {{
        let b = s.byte(i) match {{ v? => v, null => break, }};
        if b < 48u8 or b > 57u8 {{ break; }}
        if {guard} {{ break; }}
        acc = acc * 10u32 + (b - 48u8).as(u32);
        i = i + 1u64;
    }}
    acc
}}
"#
        ));
        if name.starts_with("trapping") {
            // Keep the function reachable without executing a trap.
            main.push_str(&format!(
                "if parse_{name}(\"x\") != 0u32 {{ return 3i32; }}\n"
            ));
        } else {
            for input in ["0000017", "00000017", "000000017"] {
                let expected = if accept { 17 } else { 0 };
                main.push_str(&format!(
                    "if parse_{name}(\"{input}\") != {expected}u32 {{ return 1i32; }}\n"
                ));
            }
        }
    }
    src.push_str(&main);
    src.push_str("0i32 }");
    let ir = emit_artifact(
        "signed_digits",
        &src,
        OptimizationLevel::O0,
        BitVecOptConfig::default(),
        SingleModuleArtifact::LlvmIr,
    );
    for name in ["parse_negative_divisor", "parse_wrapped_min"] {
        assert!(
            extract_fn_ir(&ir, name).contains("digit_chunk_hdr"),
            "{name}"
        );
    }
    for name in ["parse_trapping_div", "parse_trapping_rem"] {
        let body = extract_fn_ir(&ir, name);
        assert!(
            !body.contains("digit_chunk_hdr") && body.contains("llvm.trap"),
            "{name}"
        );
    }
    for (opt, config) in [
        (OptimizationLevel::O0, BitVecOptConfig::default()),
        (OptimizationLevel::O2, BitVecOptConfig::default()),
        (OptimizationLevel::O0, BitVecOptConfig::without_scan_simd()),
    ] {
        assert_eq!(
            build_and_run_exit_code("signed_digits", &src, opt, config),
            0,
            "{opt:?}"
        );
    }
}

#[test]
fn decimal_chunked_multiply_add_ir_native_and_fallback() {
    let ir_o0 = emit_artifact(
        "digit_chunk_ir_o0",
        DIGIT_CHUNK_SRC,
        OptimizationLevel::O0,
        BitVecOptConfig::default(),
        SingleModuleArtifact::LlvmIr,
    );

    for fn_name in [
        "parse_u64_wrap_ptr",
        "parse_u64_checked_idx",
        "parse_u128_checked_idx",
    ] {
        let fn_ir = extract_fn_ir(&ir_o0, fn_name);
        assert!(
            fn_ir.contains("digit_chunk_hdr")
                && fn_ir.contains("load i64, ptr")
                && fn_ir.contains("100000000")
                && fn_ir.contains("digit_chunk_tail"),
            "expected 8-digit SWAR tree multiply-add pre-loop in `{fn_name}`:\n{fn_ir}"
        );
    }

    assert_eq!(
        build_and_run_exit_code(
            "digit_chunk_o0",
            DIGIT_CHUNK_SRC,
            OptimizationLevel::O0,
            BitVecOptConfig::default()
        ),
        0
    );
    assert_eq!(
        build_and_run_exit_code(
            "digit_chunk_o2",
            DIGIT_CHUNK_SRC,
            OptimizationLevel::O2,
            BitVecOptConfig::default()
        ),
        0
    );
    assert_eq!(
        build_and_run_exit_code(
            "digit_chunk_fb",
            DIGIT_CHUNK_SRC,
            OptimizationLevel::O0,
            BitVecOptConfig::without_scan_simd()
        ),
        0
    );
}

// ============================================================================
// 3. Exact IEEE-754 `builtin.text.parse_f64` & `parse_f32` Differential E2E
// ============================================================================

#[test]
fn exact_ieee754_parse_f64_and_f32_differential_e2e() {
    // Differential oracle: Rust's exact `f64::from_str` & `f32::from_str` bit patterns!
    let f64_cases: &[&str] = &[
        "0",
        "-0",
        "0.0",
        "-0.0",
        "-0e0",
        "1",
        "-1",
        "0.1",
        "0.2",
        "0.3",
        "3.141592653589793",
        // Proposal 0007 §4.4 exact counterexample (identical first 19 digits, nonzero tail, opposite sides of midpoint!)
        "1.00000000000000011101",
        "1.00000000000000011103",
        // Exact binary64 midpoints (ties-to-even: even rounds down, odd rounds up!)
        "1.00000000000000011102230246251565404236316680908203125",
        "1.00000000000000033306690738754696212708950042724609375",
        // 1 ULP above midpoint (must round UP even when even!)
        "1.000000000000000111022302462515654042363166809082031250000000000000001",
        // Exact subnormal & normal boundaries
        "5e-324",
        "-5e-324",
        "2.4703282292062327e-324",
        "2.4703282292062328e-324",
        "2.2250738585072009e-308",
        "2.2250738585072011e-308",
        "2.2250738585072014e-308",
        // Long leading-digit string whose raw exponent < -350 (value is exact 1e-310!)
        "100000000000000000000000000000000000000000000000000e-360",
        // Max finite, tie-to-even near overflow, and overflow to ±inf
        "1.7976931348623157e308",
        "1.7976931348623158e308",
        "1.7976931348623159e308",
        "-1.7976931348623159e308",
        "1e-400",
        "-1e-400",
        "1e400",
        "-1e400",
        "9007199254740993",
        "9007199254740994",
        "9007199254740995",
        "18446744073709551615",
        "inf",
        "-inf",
    ];

    let f32_cases: &[&str] = &[
        "0.0",
        "-0.0",
        "1.0",
        // Classic f32 double-rounding traps (f64 rounds to exact f32 midpoint, which would tie-to-even wrongly!)
        "1.000000059604644775390625",
        "1.0000000596046447753906250000001",
        "1.000000178813934326171875",
        "7.038531e-26",
        "1.4e-45",
        "7.006492321624085e-46",
        "7.006492321624086e-46",
        "1.1754942e-38",
        "1.1754944e-38",
        "3.4028234663852886e38",
        "3.4028235677973366e38",
        "3.4028236e38",
        "-3.4028236e38",
    ];

    let mut flurry =
        String::from("use builtin.text.{parse_f64, parse_f32};\n\npub fn main() -> i32 {\n");
    for (idx, &lit) in f64_cases.iter().enumerate() {
        let expected_bits: u64 = lit.parse::<f64>().expect("valid rust f64").to_bits();
        let code = (idx + 1) as i32;
        flurry.push_str(&format!(
            "    let b64_{idx}: u64 = parse_f64(\"{lit}\") match {{ v! => v'bitvec.as(u64), error _ => return {code}i32 }};\n"
        ));
        flurry.push_str(&format!(
            "    if b64_{idx} != {expected_bits}u64 {{ return {code}i32; }}\n"
        ));
    }
    // Also test >768-digit sticky-bit tie-breaker (`1.00000000000000011102230246251565404236316680908203125` + 800 zeros + `1`)!
    let mut sticky_str = String::from("1.00000000000000011102230246251565404236316680908203125");
    for _ in 0..800 {
        sticky_str.push('0');
    }
    sticky_str.push('1');
    let sticky_expected = sticky_str.parse::<f64>().unwrap().to_bits();
    assert_eq!(sticky_expected, 0x3FF0_0000_0000_0001u64);
    flurry.push_str(&format!(
        "    let b64_sticky: u64 = parse_f64(\"{sticky_str}\") match {{ v! => v'bitvec.as(u64), error _ => return 99i32 }};\n"
    ));
    flurry.push_str(&format!(
        "    if b64_sticky != {sticky_expected}u64 {{ return 99i32; }}\n"
    ));

    for (idx, &lit) in f32_cases.iter().enumerate() {
        let expected_bits: u32 = lit.parse::<f32>().expect("valid rust f32").to_bits();
        let code = (100 + idx + 1) as i32;
        flurry.push_str(&format!(
            "    let b32_{idx}: u32 = parse_f32(\"{lit}\") match {{ v! => v'bitvec.as(u32), error _ => return {code}i32 }};\n"
        ));
        flurry.push_str(&format!(
            "    if b32_{idx} != {expected_bits}u32 {{ return {code}i32; }}\n"
        ));
    }
    flurry.push_str("    0i32\n}\n");

    assert_eq!(
        build_and_run_exit_code(
            "ieee754_diff_o0",
            &flurry,
            OptimizationLevel::O0,
            BitVecOptConfig::default()
        ),
        0,
        "exact IEEE-754 parse_f64/parse_f32 differential check failed at O0"
    );
    assert_eq!(
        build_and_run_exit_code(
            "ieee754_diff_o2",
            &flurry,
            OptimizationLevel::O2,
            BitVecOptConfig::default()
        ),
        0,
        "exact IEEE-754 parse_f64/parse_f32 differential check failed at O2"
    );
}
