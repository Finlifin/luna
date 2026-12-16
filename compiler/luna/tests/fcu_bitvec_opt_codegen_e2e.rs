//! End-to-end tests for mechanical `bitvec_opt` lowering in `fcu_iir` -> LLVM codegen:
//! - Verifies at `-O0` (before LLVM InstCombine) that pure BitVec algebra regions are
//!   extracted, mechanically simplified, formally CDCL-SAT verified, and lowered to:
//!   - `xor` (`bv_xor`), `llvm.bswap.i16` / `llvm.bswap.i32` (`bv_bswap*`), `llvm.fshr.i32`
//!     (`bv_rotr`) including across immutable `let` bindings.
//!   - Cross-boundary slice elimination (`((a ++ b) ++ c)[4..12]`) without full-width `bitcat`.
//!   - Flat balanced wide shift-or assembly for `parse_hex4_bytes`, UTF-16 surrogates,
//!     and UTF-8 multi-byte concat chains (zero narrow intermediate `bitcat`s).
//!   - Multi-output pure BitVec tuples with cross-output CSE (`bv_mo`).
//! - Verifies native `-O2` target assembly (`SingleModuleArtifact::Assembly`) emits real
//!   hardware instructions (`bswap`/`rolw`, `rorl`, `xor`) on x86_64.
//! - Verifies strict side-effect and evaluation-order preservation (dead-operand calls
//!   still run; repeated impure calls never alias into a single `InputIdentity`).
//! - Verifies forced fallback paths:
//!   - `BitVecOptConfig::exhausted_budget()` -> SAT `Unknown(Budget)` cleanly falls back
//!     to baseline lowering with bit-identical native results.
//!   - `BitVecOptConfig::generic_target()` -> disables target-specific `bswap`/`fshr`
//!     while preserving portable `xor`/flat shift-or and bit-identical native results.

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
            if let Some(body_end_rel) = full_ir[start..].find("\n}\n") {
                return &full_ir[start..start + body_end_rel + 3];
            }
            return &full_ir[start..];
        }
        offset = line_end;
    }
    panic!("could not find function `{fn_needle}` in LLVM IR:\n{full_ir}");
}

fn extract_asm_fn<'a>(full_asm: &'a str, fn_needle: &str) -> &'a str {
    let mut offset = 0;
    while let Some(rel) = full_asm[offset..].find(fn_needle) {
        let pos = offset + rel;
        let line_start = full_asm[..pos].rfind('\n').map(|i| i + 1).unwrap_or(0);
        let line_end = full_asm[pos..]
            .find('\n')
            .map(|i| pos + i)
            .unwrap_or(full_asm.len());
        let line = full_asm[line_start..line_end].trim();
        if line.ends_with(':') && !line.starts_with('.') {
            let body_start = line_start;
            let rest = &full_asm[line_end..];
            let end_offset = rest
                .find("\n.Lfunc_end")
                .or_else(|| rest.find("\n\t.size"))
                .unwrap_or(rest.len());
            return &full_asm[body_start..line_end + end_offset];
        }
        offset = line_end;
    }
    panic!("could not find assembly label containing `{fn_needle}` in asm:\n{full_asm}");
}

const IDIOM_AND_FLATTEN_SRC: &str = r#"
pub pure fn bv_xor_u8(a: u8, b: u8) -> u8 {
    let ab = a'bitvec;
    let bb = b'bitvec;
    ((ab and (not bb)) or ((not ab) and bb)).as(u8)
}

pub pure fn bv_bswap16_inline(w: u16) -> u16 {
    (w'bitvec[0..8] ++ w'bitvec[8..16]).as(u16)
}

pub pure fn bv_bswap16_via_lets(w: u16) -> u16 {
    let bits = w'bitvec;
    let lo = bits[0..8];
    let hi = bits[8..16];
    (lo ++ hi).as(u16)
}

pub pure fn bv_bswap32(w: u32) -> u32 {
    let b = w'bitvec;
    (b[0..8] ++ b[8..16] ++ b[16..24] ++ b[24..32]).as(u32)
}

pub pure fn bv_rotr32_by7(w: u32) -> u32 {
    let b = w'bitvec;
    (b[0..7] ++ b[7..32]).as(u32)
}

pub pure fn bv_cross_slice(a: u8, b: u8, c: u8) -> u8 {
    ((a'bitvec ++ b'bitvec) ++ c'bitvec)[4..12].as(u8)
}

pub pure fn bv_pack_hex4(d0: u32, d1: u32, d2: u32, d3: u32) -> u32 {
    (d0'bitvec[0..4] ++ d1'bitvec[0..4] ++ d2'bitvec[0..4] ++ d3'bitvec[0..4]).as(u32)
}

pub pure fn bv_pack_utf8_4(ws: BitVec<3>, xs: BitVec<6>, ys: BitVec<6>, zs: BitVec<6>) -> u32 {
    (ws ++ xs ++ ys ++ zs).as(u32)
}

pub pure fn bv_multi_out(a: u8, b: u8) -> Tuple<u8, u8> {
    let ab = a'bitvec;
    let bb = b'bitvec;
    let x = (ab and (not bb)) or ((not ab) and bb);
    (x.as(u8), (x and ab).as(u8))
}

pub fn main() -> i32 {
    if bv_xor_u8(0xAAu8, 0x0Fu8) != 0xA5u8 { return 1i32; }
    if bv_xor_u8(0x5Cu8, 0x5Cu8) != 0x00u8 { return 2i32; }

    if bv_bswap16_inline(0x1234u16) != 0x3412u16 { return 3i32; }
    if bv_bswap16_via_lets(0xBEEFu16) != 0xEFBEu16 { return 4i32; }

    if bv_bswap32(0x12345678u32) != 0x78563412u32 { return 5i32; }

    -- 0x00000081 rotated right by 7 => bit 0 moves to bit 25 (0x02000000), bit 7 moves to bit 0 (0x1)
    if bv_rotr32_by7(0x00000081u32) != 0x02000001u32 { return 6i32; }

    -- 0xABCDEF[4..12] == 0xDE
    if bv_cross_slice(0xABu8, 0xCDu8, 0xEFu8) != 0xDEu8 { return 7i32; }

    if bv_pack_hex4(0xAu32, 0xBu32, 0xCu32, 0xDu32) != 0xABCDu32 { return 8i32; }

    -- U+1F600: ws=0, xs=0x1F, ys=0x18, zs=0x00
    if bv_pack_utf8_4(0u3'bitvec, 0x1Fu6'bitvec, 0x18u6'bitvec, 0u6'bitvec) != 0x1F600u32 {
        return 9i32;
    }

    let (m0, m1) = bv_multi_out(0xCAu8, 0x35u8);
    if m0 != 0xFFu8 or m1 != 0xCAu8 { return 10i32; }

    0i32
}
"#;

#[test]
fn bitvec_opt_ir_o0_and_assembly_o2_verify_mechanical_idioms() {
    let ir_o0 = emit_artifact(
        "idioms_ir_o0",
        IDIOM_AND_FLATTEN_SRC,
        OptimizationLevel::O0,
        BitVecOptConfig::default(),
        SingleModuleArtifact::LlvmIr,
    );

    // 1. XOR idiom directly emitted at -O0 by bitvec_opt (`%bv_xor`)
    let xor_ir = extract_fn_ir(&ir_o0, "bv_xor_u8");
    assert!(
        xor_ir.contains("xor i8") && xor_ir.contains("%bv_xor"),
        "expected bitvec_opt xor at -O0:\n{xor_ir}"
    );

    // 2. bswap16 both inline and across immutable `let` bindings
    let bswap16_inline = extract_fn_ir(&ir_o0, "bv_bswap16_inline");
    assert!(
        bswap16_inline.contains("llvm.bswap.i16"),
        "expected llvm.bswap.i16 at -O0:\n{bswap16_inline}"
    );
    let bswap16_lets = extract_fn_ir(&ir_o0, "bv_bswap16_via_lets");
    assert!(
        bswap16_lets.contains("llvm.bswap.i16"),
        "expected llvm.bswap.i16 across pure immutable lets at -O0:\n{bswap16_lets}"
    );

    // 3. bswap32
    let bswap32_ir = extract_fn_ir(&ir_o0, "bv_bswap32");
    assert!(
        bswap32_ir.contains("llvm.bswap.i32"),
        "expected llvm.bswap.i32 at -O0:\n{bswap32_ir}"
    );

    // 4. rotate-right 32 by 7 via llvm.fshr.i32
    let rotr_ir = extract_fn_ir(&ir_o0, "bv_rotr32_by7");
    assert!(
        rotr_ir.contains("llvm.fshr.i32"),
        "expected llvm.fshr.i32 at -O0:\n{rotr_ir}"
    );

    // 5. Cross-boundary slice eliminates intermediate 24-bit concat
    let cross_ir = extract_fn_ir(&ir_o0, "bv_cross_slice");
    assert!(
        !cross_ir.contains("i24"),
        "expected cross-boundary slice to eliminate 24-bit concat:\n{cross_ir}"
    );

    // 6. parse_hex4_bytes & UTF-8 4-byte concat flattened directly to 32-bit shift-or (no bitcat)
    let hex4_ir = extract_fn_ir(&ir_o0, "bv_pack_hex4");
    assert!(
        hex4_ir.contains("bv_shl") && hex4_ir.contains("bv_or") && !hex4_ir.contains("bitcat"),
        "expected flat 32-bit shift-or without narrow bitcat for hex4:\n{hex4_ir}"
    );
    let utf8_ir = extract_fn_ir(&ir_o0, "bv_pack_utf8_4");
    assert!(
        utf8_ir.contains("bv_shl") && utf8_ir.contains("bv_or") && !utf8_ir.contains("bitcat"),
        "expected flat 32-bit shift-or without narrow bitcat for utf8_4:\n{utf8_ir}"
    );

    // 7. Multi-output pure BitVec tuple emits `bv_mo` with CSE-deduplicated `bv_xor`
    let mo_ir = extract_fn_ir(&ir_o0, "bv_multi_out");
    assert!(
        mo_ir.contains("bv_mo") && mo_ir.contains("bv_xor"),
        "expected multi-output CSE tuple lowering (`bv_mo` + `bv_xor`):\n{mo_ir}"
    );
    assert_eq!(
        mo_ir.matches("xor i8").count(),
        1,
        "expected CSE to deduplicate shared xor across both tuple outputs:\n{mo_ir}"
    );

    // 8. Native -O2 target assembly verification (x86_64 host)
    if cfg!(target_arch = "x86_64") {
        let asm_o2 = emit_artifact(
            "idioms_asm_o2",
            IDIOM_AND_FLATTEN_SRC,
            OptimizationLevel::O2,
            BitVecOptConfig::default(),
            SingleModuleArtifact::Assembly,
        );
        let asm_bswap32 = extract_asm_fn(&asm_o2, "bv_bswap32");
        assert!(
            asm_bswap32.contains("bswapl"),
            "expected hardware `bswapl` in -O2 assembly:\n{asm_bswap32}"
        );
        let asm_rotr32 = extract_asm_fn(&asm_o2, "bv_rotr32_by7");
        assert!(
            asm_rotr32.contains("rorl") || asm_rotr32.contains("rorxl"),
            "expected hardware `rorl`/`rorxl` in -O2 assembly:\n{asm_rotr32}"
        );
        let asm_xor = extract_asm_fn(&asm_o2, "bv_xor_u8");
        assert!(
            asm_xor.contains("xorl") || asm_xor.contains("xorb"),
            "expected hardware `xor` in -O2 assembly:\n{asm_xor}"
        );
    }

    // 9. Native execution parity at O0 and O2
    assert_eq!(
        build_and_run_exit_code(
            "idioms_run_o0",
            IDIOM_AND_FLATTEN_SRC,
            OptimizationLevel::O0,
            BitVecOptConfig::default(),
        ),
        0
    );
    assert_eq!(
        build_and_run_exit_code(
            "idioms_run_o2",
            IDIOM_AND_FLATTEN_SRC,
            OptimizationLevel::O2,
            BitVecOptConfig::default(),
        ),
        0
    );
}

#[test]
fn bitvec_opt_forced_budget_exhaustion_and_generic_target_fallbacks() {
    // 1. Exhausted SAT budget: must fall back cleanly to baseline (no bv_bswap/bv_xor)
    //    AND execute with bit-identical results.
    let ir_exhausted = emit_artifact(
        "fallback_budget_ir",
        IDIOM_AND_FLATTEN_SRC,
        OptimizationLevel::O0,
        BitVecOptConfig::exhausted_budget(),
        SingleModuleArtifact::LlvmIr,
    );
    let bswap16_fb = extract_fn_ir(&ir_exhausted, "bv_bswap16_inline");
    assert!(
        !bswap16_fb.contains("llvm.bswap.i16"),
        "exhausted budget must not emit unverified bswap16:\n{bswap16_fb}"
    );
    let xor_fb = extract_fn_ir(&ir_exhausted, "bv_xor_u8");
    assert!(
        !xor_fb.contains("%bv_xor"),
        "exhausted budget must not emit unverified %bv_xor:\n{xor_fb}"
    );
    assert_eq!(
        build_and_run_exit_code(
            "fallback_budget_run_o0",
            IDIOM_AND_FLATTEN_SRC,
            OptimizationLevel::O0,
            BitVecOptConfig::exhausted_budget(),
        ),
        0
    );

    // 2. TargetProfile::Generic (disabled target features): must NOT emit bswap/fshr,
    //    while portable `xor` and flat shift-or remain verified, AND execute bit-identically.
    let ir_generic = emit_artifact(
        "fallback_generic_ir",
        IDIOM_AND_FLATTEN_SRC,
        OptimizationLevel::O0,
        BitVecOptConfig::generic_target(),
        SingleModuleArtifact::LlvmIr,
    );
    let bswap32_gen = extract_fn_ir(&ir_generic, "bv_bswap32");
    assert!(
        !bswap32_gen.contains("llvm.bswap.i32"),
        "Generic profile must not emit target-specific llvm.bswap.i32:\n{bswap32_gen}"
    );
    let rotr_gen = extract_fn_ir(&ir_generic, "bv_rotr32_by7");
    assert!(
        !rotr_gen.contains("llvm.fshr.i32"),
        "Generic profile must not emit target-specific llvm.fshr.i32:\n{rotr_gen}"
    );
    let xor_gen = extract_fn_ir(&ir_generic, "bv_xor_u8");
    assert!(
        xor_gen.contains("%bv_xor"),
        "Generic profile should still optimize portable xor:\n{xor_gen}"
    );
    assert_eq!(
        build_and_run_exit_code(
            "fallback_generic_run_o0",
            IDIOM_AND_FLATTEN_SRC,
            OptimizationLevel::O0,
            BitVecOptConfig::generic_target(),
        ),
        0
    );
}

#[test]
fn bitvec_opt_preserves_side_effects_and_distinct_impure_calls() {
    let src = r#"
fn produce_bits(counter: *u32, step: u8) -> BitVec<8> {
    let cur = counter.*;
    counter.* = cur.wrapping_add(1u32);
    let v = (cur.wrapping_mul(17u32)).as(u8).wrapping_add(step);
    v'bitvec
}

pub fn dead_rhs_must_still_run(counter: *u32) -> u8 {
    -- `0 and produce_bits(...)` algebraically folds to 0, but `produce_bits` MUST still run once!
    (0u8'bitvec and produce_bits(counter, 0x5Au8)).as(u8)
}

pub fn distinct_calls_must_not_alias(counter: *u32) -> u8 {
    -- Two calls to `produce_bits` produce DIFFERENT values (0x0F then 0x20);
    -- `bitvec_opt` must give them distinct InputIdentities and NEVER collapse `call() and not call()` to 0!
    let r = produce_bits(counter, 0x0Fu8) and (not produce_bits(counter, 0x0Fu8));
    r.as(u8)
}

pub fn main() -> i32 {
    var c1: u32 = 0u32;
    let r1 = dead_rhs_must_still_run(c1.ref);
    if r1 != 0u8 { return 1i32; }
    if c1 != 1u32 { return 2i32; }

    var c2: u32 = 0u32;
    -- Call 1: cur=0 -> v=0x0F; Call 2: cur=1 -> v=17+15=32=0x20; 0x0F & !0x20 = 0x0F
    let r2 = distinct_calls_must_not_alias(c2.ref);
    if r2 != 0x0Fu8 { return 3i32; }
    if c2 != 2u32 { return 4i32; }

    0i32
}
"#;

    assert_eq!(
        build_and_run_exit_code(
            "side_effects_o0",
            src,
            OptimizationLevel::O0,
            BitVecOptConfig::default(),
        ),
        0
    );
    assert_eq!(
        build_and_run_exit_code(
            "side_effects_o2",
            src,
            OptimizationLevel::O2,
            BitVecOptConfig::default(),
        ),
        0
    );
}

#[test]
fn bitvec_opt_std_text_utf8_real_sysroot_e2e() {
    let src = r#"
use std.text.utf8.{
    parse_hex4_bytes,
    decode_utf16_surrogate_pair,
    decode_utf8_step,
    encode_utf8_raw,
};

pub pure fn check_hex4(b0: u8, b1: u8, b2: u8, b3: u8) -> u32 {
    let v? = parse_hex4_bytes(b0, b1, b2, b3) else { return 0xFFFF_FFFFu32; };
    v
}

pub fn main() -> i32 {
    -- 1. parse_hex4_bytes
    if check_hex4(0x31u8, 0x61u8, 0x46u8, 0x39u8) != 0x1AF9u32 { return 1i32; }
    if check_hex4(0x30u8, 0x30u8, 0x30u8, 0x30u8) != 0u32 { return 2i32; }
    if check_hex4(0x66u8, 0x46u8, 0x66u8, 0x46u8) != 0xFFFFu32 { return 3i32; }
    if check_hex4(0x47u8, 0x30u8, 0x30u8, 0x30u8) != 0xFFFF_FFFFu32 { return 4i32; }

    -- 2. decode_utf16_surrogate_pair (U+D83D + U+DE00 => U+1F600)
    let cp_surr? = decode_utf16_surrogate_pair(0xD83Du32, 0xDE00u32) else { return 5i32; };
    if cp_surr != 0x1F600u32 { return 6i32; }
    let bad_surr = decode_utf16_surrogate_pair(0x0041u32, 0xDE00u32);
    if (bad_surr match { null => false, _ => true }) { return 7i32; }

    -- 3. encode_utf8_raw + decode_utf8_step roundtrip across 1-, 2-, 3-, 4-byte scalars
    var buf: Array<u8, 4> = [0u8, 0u8, 0u8, 0u8];
    let samples: Array<u32, 5> = [0x41u32, 0x00E9u32, 0x4E2Du32, 0x1F600u32, 0x10FFFFu32];
    let expected_lens: Array<usize, 5> = [1usize, 2usize, 3usize, 4usize, 4usize];

    var idx: usize = 0usize;
    while idx < 5usize {
        let cp = samples[idx].*;
        let want_len = expected_lens[idx].*;
        let n = unsafe { encode_utf8_raw(buf.as_ptr(), cp) };
        if n != want_len { return 10i32 + idx.as(i32); }
        let (dec_cp, dec_len)? = unsafe { decode_utf8_step(buf.as_ptr(), n) } else { return 20i32 + idx.as(i32); };
        if dec_cp != cp or dec_len != want_len { return 30i32 + idx.as(i32); }
        idx = idx.wrapping_add(1usize);
    }

    -- Overlong 2-byte sequence C0 80 must be rejected
    let overlong: Array<u8, 2> = [0xC0u8, 0x80u8];
    if (unsafe { decode_utf8_step(overlong.as_ptr(), 2usize) } match { null => false, _ => true }) {
        return 40i32;
    }

    -- Surrogate 3-byte sequence ED A0 80 (U+D800) must be rejected
    let surr_utf8: Array<u8, 3> = [0xEDu8, 0xA0u8, 0x80u8];
    if (unsafe { decode_utf8_step(surr_utf8.as_ptr(), 3usize) } match { null => false, _ => true }) {
        return 41i32;
    }

    0i32
}
"#;

    let ir_o0 = emit_artifact(
        "std_utf8_ir_o0",
        src,
        OptimizationLevel::O0,
        BitVecOptConfig::default(),
        SingleModuleArtifact::LlvmIr,
    );
    let hex_fn_ir = extract_fn_ir(&ir_o0, "parse_hex4_bytes");
    assert!(
        hex_fn_ir.contains("bv_shl") && hex_fn_ir.contains("bv_or"),
        "expected std.text.utf8.parse_hex4_bytes to lower through bitvec_opt flat shift-or:\n{hex_fn_ir}"
    );

    assert_eq!(
        build_and_run_exit_code(
            "std_utf8_run_o0",
            src,
            OptimizationLevel::O0,
            BitVecOptConfig::default(),
        ),
        0
    );
    assert_eq!(
        build_and_run_exit_code(
            "std_utf8_run_o2",
            src,
            OptimizationLevel::O2,
            BitVecOptConfig::default(),
        ),
        0
    );
}

#[test]
fn issue_0215_wide_and_empty_bit_ranges() {
    let src = r#"
fn empty(calls: *u32) -> BitVec<0> {
    calls.* = calls.* + 1u32;
    0u8'bitvec[0..0]
}

^attrs.compilation.inline_never
fn replace(x: u128, y: u128) -> u128 {
    var bits = x'bitvec;
    bits[8..88] = y'bitvec[0..80];
    bits.as(u128)
}

fn main() -> i32 {
    var errors = 0i32;
    if replace(0xFE00000000000000000000ABu128, 0x123456789ABCDEF01122u128)
        != 0xFE123456789ABCDEF01122ABu128 { errors = errors + 1i32; }
    if replace(0xFFFFFFFFFFFFFFFFFFFFFFFFu128, 0u128)
        != 0xFF00000000000000000000FFu128 { errors = errors + 2i32; }
    var calls = 0u32;
    var byte = 0x5Au8'bitvec;
    byte[4..4] = empty(calls.ref);
    if byte.as(u8) != 0x5Au8 { errors = errors + 4i32; }
    if (byte ++ empty(calls.ref)).as(u8) != 0x5Au8 { errors = errors + 8i32; }
    if (empty(calls.ref) ++ byte).as(u8) != 0x5Au8 { errors = errors + 16i32; }
    if calls != 3u32 { errors = errors + 32i32; }
    errors
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(
            build_and_run_exit_code("bit_ranges", src, opt, BitVecOptConfig::default()),
            0,
            "{opt:?}"
        );
    }
}

#[test]
fn issue_0215_projected_bit_assignment() {
    let src = r#"
struct Reg { tag: u64, bits: BitVec<32>, tail: u64 }
struct Frame { prefix: u32, reg: Reg }
^attrs.packed.bit
struct Packed { prefix: u8, bits: BitVec<16>, tail: u8 }

fn main() -> i32 {
    var f = Frame {
        prefix: 7u32,
        reg: Reg { tag: 1u64, bits: 0x1234560Au32'bitvec, tail: 2u64 },
    };
    f.reg.bits[4..8] = f.reg.bits[0..4];
    if f.reg.bits.as(u32) != 0x123456AAu32 { return 1i32; }
    if f.prefix != 7u32 or f.reg.tag != 1u64 or f.reg.tail != 2u64 { return 2i32; }
    var p = Packed { prefix: 1u8, bits: 0xABCDu16'bitvec, tail: 2u8 };
    p.bits[4..12] = 0x12u8'bitvec;
    if p.bits.as(u16) != 0xA12Du16 or p.prefix != 1u8 or p.tail != 2u8 { return 3i32; }
    0i32
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(
            build_and_run_exit_code("bit_field", src, opt, BitVecOptConfig::default()),
            0,
            "{opt:?}"
        );
    }
}

#[test]
fn issue_0215_bit_selection_storage() {
    let src = r#"
struct Reg { prefix: u8, bits: BitVec<32> }

^attrs.compilation.inline_never
fn patch(p: *BitVec<32>, i: usize) {
    p.*[12..20] = 0xA5u8'bitvec;
    p.*[i] = 1u8'bitvec[0..1];
}

^attrs.compilation.inline_never
fn update(i: usize) -> u32 {
    var r = Reg { prefix: 0x42u8, bits: 0x12345678u32'bitvec };
    r.bits[i] = 0u8'bitvec[0..1];
    patch(r.bits.ref, 31usize);
    if r.prefix != 0x42u8 { return 0u32; }
    r.bits.as(u32)
}

fn main() -> i32 {
    if update(3usize) != 0x923A5670u32 { return 1i32; }
    if update(30usize) != 0x923A5678u32 { return 2i32; }
    0i32
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(
            build_and_run_exit_code("bit_storage", src, opt, BitVecOptConfig::default()),
            0,
            "{opt:?}"
        );
    }
}

#[test]
fn issue_0215_bit_selection_checks_before_narrowing() {
    let src = r#"
^attrs.compilation.inline_never
fn patch(i: u128) -> u8 {
    var bits = 0u8'bitvec;
    bits[i] = 1u8'bitvec[0..1];
    bits.as(u8)
}
fn main() -> i32 { patch(0x10000000000000001u128).as(i32) }
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(
            build_and_run_exit_code("bit_offset", src, opt, BitVecOptConfig::default()),
            -1,
            "{opt:?}"
        );
    }
}

#[test]
fn issue_0215_dynamic_windows() {
    let src = r#"
^attrs.compilation.inline_never
fn window(p: *BitVec<16>, start: usize, end: usize) -> u16 {
    p.*[start..end] = 0x5Au8'bitvec;
    var word = p.*;
    word[(start + 1usize)..(start + 5usize)] = 0xFu8'bitvec[0..4];
    let nibble = word[start..(start + 4usize)];
    if nibble.as(u8) != 0xEu8 { return 0u16; }
    word[end..end] = 0u8'bitvec[0..0];
    word.as(u16)
}

fn main() -> i32 {
    var bits = 0xC003u16'bitvec;
    if window(bits.ref, 4usize, 12usize) != 0xC5E3u16 { return 1i32; }
    if bits.as(u16) != 0xC5A3u16 { return 2i32; }
    if window(bits.ref, 8usize, 16usize) != 0x5EA3u16 { return 3i32; }
    0i32
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(
            build_and_run_exit_code("bit_windows", src, opt, BitVecOptConfig::default()),
            0,
            "{opt:?}"
        );
    }
}

#[test]
fn issue_0215_nested_and_compound_places() {
    let src = r#"
struct Toggle { mask: BitVec<4> }

impl Add<.Rhs = Toggle> for BitVec<4> {
    assoc Output: Type = BitVec<4>;
    fn add(self, rhs: Toggle) -> BitVec<4> {
        (self or rhs.mask) and (not (self and rhs.mask))
    }
}

fn mark(calls: *u32) -> usize {
    calls.* = calls.* + 1u32;
    4usize
}

fn change(p: *BitVec<16>) -> Toggle {
    p.* = 0x1234u16'bitvec;
    Toggle { mask: 0xFu8'bitvec[0..4] }
}

fn main() -> i32 {
    var bits = 0xABCDu16'bitvec;
    var calls = 0u32;
    bits[4..12][2..6] = 0u8'bitvec[0..4];
    if bits.as(u16) != 0xA80Du16 { return 1i32; }
    let p = bits.ref;
    p.*[4..12][mark(calls.ref)..8] += change(p);
    if calls != 1u32 { return 2i32; }
    if bits.as(u16) != 0x1734u16 { return 3i32; }
    0i32
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(
            build_and_run_exit_code("compound_places", src, opt, BitVecOptConfig::default()),
            0,
            "{opt:?}"
        );
    }
}
