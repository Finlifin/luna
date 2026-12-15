//! End-to-end tests for Proposal 0007 §6.3:
//! - Mode 1: Universal `<16 x i8>` SIMD first-event byte-scan lifting on pointer-cursor
//!   (`read_json_str`-style pattern enum match, `skip_ws`-style helper predicate) and
//!   index-cursor (`write_json_str`-style chunk-flushing writer, ASCII prefix scan) loops.
//! - Mode 2: Mechanically derived `<16 x i8>` bounded-history automaton block validation
//!   on real sysroot `std.text.utf8.validate_utf8_raw`, `builtin.text.validate_utf8`, and
//!   custom user-written multi-byte validators (including non-UTF-8 2-byte framing).
//! - Verifies `-O0` LLVM IR (`<16 x i8>`, `bitcast <16 x i1> to i16`, `llvm.cttz.i16`,
//!   `bha_simd_fast`, `shufflevector`, `bha_simd_rewind`), `-O2` x86_64 assembly
//!   (`pmovmskb`/`vpmovmskb`, `tzcnt`/`bsf`), exhaustive boundary/cross-block/error-position
//!   native parity, and clean fallback under `without_scan_simd()` / `generic_target()` /
//!   `exhausted_budget()`.

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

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

fn shared_cache_dir() -> &'static PathBuf {
    static CACHE: OnceLock<PathBuf> = OnceLock::new();
    CACHE.get_or_init(|| {
        let cache =
            std::env::temp_dir().join(format!("luna_fcu_scan_simd_cache_{}", std::process::id()));
        let _ = fs::remove_dir_all(&cache);
        fs::create_dir_all(&cache).expect("create shared cache dir");
        cache
    })
}

fn temp_case_dir(name: &str) -> PathBuf {
    static NEXT_ID: AtomicU64 = AtomicU64::new(0);
    let n = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "luna_fcu_scan_simd_case_{}_{}_{}",
        std::process::id(),
        n,
        name
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create case dir");
    dir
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

const FIRST_EVENT_SCAN_SRC: &str = r#"
^attrs.layout.base_type(u8)
^attrs.layout.width(8)
^attrs.layout.discrete_tag
pub enum StrEventByte {
    dquote = 0x22,
    backslash = 0x5C,
    ctrl_0x: 0b0000 (lo: BitVec<4>),
    ctrl_1x: 0b0001 (lo: BitVec<4>),
}

pub pure fn is_ws_byte(b: u8) -> bool {
    b == 0x20u8 or b == 0x09u8 or b == 0x0Au8 or b == 0x0Du8
}

-- 1. Pointer-cursor string scan via pattern enum `try_from` (matches JsonReader.read_json_str)
pub unsafe fn scan_str_event_ptr(base: *u8, len: usize) -> Tuple<usize, u8> {
    var p = base;
    let e = base.padding_add(len);
    while unsafe { e.byte_diff(p) } > 0usize {
        StrEventByte.try_from(unsafe { p.* }) match {
            .dquote? => return (unsafe { p.byte_diff(base) }, 1u8),
            .backslash? => return (unsafe { p.byte_diff(base) }, 2u8),
            .ctrl_0x { lo: _ }? or .ctrl_1x { lo: _ }? => return (unsafe { p.byte_diff(base) }, 3u8),
            _ => {
                p = unsafe { p.padding_add(1usize) };
            },
        }
    }
    (len, 0u8)
}

-- 2. Pointer-cursor whitespace span via pure helper call (matches JsonReader.skip_ws)
pub unsafe fn scan_ws_span_ptr(base: *u8, len: usize) -> usize {
    var p = base;
    let e = base.padding_add(len);
    while unsafe { e.byte_diff(p) } > 0usize {
        let b = unsafe { p.* };
        break while not is_ws_byte(b);
        p = unsafe { p.padding_add(1usize) };
    }
    unsafe { p.byte_diff(base) }
}

-- 3. Index-cursor ASCII prefix scan
pub unsafe fn scan_ascii_prefix(base: *u8, len: usize) -> usize {
    var i: usize = 0usize;
    while i < len {
        let b = unsafe { base.read_padding(i, u8) };
        break while b >= 0x80u8;
        i = i.wrapping_add(1usize);
    }
    i
}

-- 4. Index-cursor multi-event escaping writer (matches JsonWriter.write_json_str chunk-flush pattern)
pub unsafe fn escape_into_buf(src: *u8, len: usize, dst: *u8) -> usize {
    var out_len: usize = 0usize;
    var chunk_start: usize = 0usize;
    var i: usize = 0usize;
    while i < len {
        let b = unsafe { src.read_padding(i, u8) };
        StrEventByte.try_from(b) match {
            .dquote? => {
                var k = chunk_start;
                while k < i {
                    dst.write_padding(out_len, src.read_padding(k, u8));
                    out_len = out_len.wrapping_add(1usize);
                    k = k.wrapping_add(1usize);
                }
                dst.write_padding(out_len, 0x5Cu8);
                dst.write_padding(out_len.wrapping_add(1usize), 0x22u8);
                out_len = out_len.wrapping_add(2usize);
                chunk_start = i.wrapping_add(1usize);
            },
            .backslash? => {
                var k = chunk_start;
                while k < i {
                    dst.write_padding(out_len, src.read_padding(k, u8));
                    out_len = out_len.wrapping_add(1usize);
                    k = k.wrapping_add(1usize);
                }
                dst.write_padding(out_len, 0x5Cu8);
                dst.write_padding(out_len.wrapping_add(1usize), 0x5Cu8);
                out_len = out_len.wrapping_add(2usize);
                chunk_start = i.wrapping_add(1usize);
            },
            .ctrl_0x { lo: _ }? or .ctrl_1x { lo: _ }? => {
                var k = chunk_start;
                while k < i {
                    dst.write_padding(out_len, src.read_padding(k, u8));
                    out_len = out_len.wrapping_add(1usize);
                    k = k.wrapping_add(1usize);
                }
                dst.write_padding(out_len, 0x3Fu8);
                out_len = out_len.wrapping_add(1usize);
                chunk_start = i.wrapping_add(1usize);
            },
            _ => {},
        }
        i = i.wrapping_add(1usize);
    }
    var k = chunk_start;
    while k < len {
        dst.write_padding(out_len, src.read_padding(k, u8));
        out_len = out_len.wrapping_add(1usize);
        k = k.wrapping_add(1usize);
    }
    out_len
}

pub fn main() -> i32 {
    -- Test zero-length buffers
    var empty: Array<u8, 1> = [0x22u8];
    let (e_off, e_kind) = unsafe { scan_str_event_ptr(empty.as_ptr(), 0usize) };
    if e_off != 0usize or e_kind != 0u8 { return 1i32; }
    if unsafe { scan_ws_span_ptr(empty.as_ptr(), 0usize) } != 0usize { return 2i32; }
    if unsafe { scan_ascii_prefix(empty.as_ptr(), 0usize) } != 0usize { return 3i32; }

    -- Sweep EVERY hit position 0..=35 across two 16-byte SIMD blocks + tail!
    var buf: Array<u8, 40> = [
        0x61u8, 0x62u8, 0x63u8, 0x64u8, 0x65u8, 0x66u8, 0x67u8, 0x68u8,
        0x69u8, 0x6Au8, 0x6Bu8, 0x6Cu8, 0x6Du8, 0x6Eu8, 0x6Fu8, 0x70u8,
        0x71u8, 0x72u8, 0x73u8, 0x74u8, 0x75u8, 0x76u8, 0x77u8, 0x78u8,
        0x79u8, 0x7Au8, 0x41u8, 0x42u8, 0x43u8, 0x44u8, 0x45u8, 0x46u8,
        0x47u8, 0x48u8, 0x49u8, 0x4Au8, 0x4Bu8, 0x4Cu8, 0x4Du8, 0x4Eu8,
    ];

    -- Clean 36-byte ASCII run (no stop event)
    let (c_off, c_kind) = unsafe { scan_str_event_ptr(buf.as_ptr(), 36usize) };
    if c_off != 36usize or c_kind != 0u8 { return 4i32; }
    if unsafe { scan_ascii_prefix(buf.as_ptr(), 36usize) } != 36usize { return 5i32; }

    -- Place stop byte at every single index `pos in 0..36` (including 0, 15, 16, 17, 31, 32, 35)
    var pos: usize = 0usize;
    while pos < 36usize {
        let orig = buf[pos].*;
        -- Quote
        unsafe { buf.as_ptr().write_padding(pos, 0x22u8) };
        let (q_off, q_kind) = unsafe { scan_str_event_ptr(buf.as_ptr(), 36usize) };
        if q_off != pos or q_kind != 1u8 { return 10i32; }
        -- Backslash
        unsafe { buf.as_ptr().write_padding(pos, 0x5Cu8) };
        let (b_off, b_kind) = unsafe { scan_str_event_ptr(buf.as_ptr(), 36usize) };
        if b_off != pos or b_kind != 2u8 { return 11i32; }
        -- Control byte 0x1F (highest control byte) and 0x00 (lowest)
        unsafe { buf.as_ptr().write_padding(pos, 0x1Fu8) };
        let (t_off, t_kind) = unsafe { scan_str_event_ptr(buf.as_ptr(), 36usize) };
        if t_off != pos or t_kind != 3u8 { return 12i32; }
        -- High byte 0x80 (ordinary in JSON string, STOP in ASCII scan!)
        unsafe { buf.as_ptr().write_padding(pos, 0x80u8) };
        let (h_off, h_kind) = unsafe { scan_str_event_ptr(buf.as_ptr(), 36usize) };
        if h_off != 36usize or h_kind != 0u8 { return 13i32; }
        if unsafe { scan_ascii_prefix(buf.as_ptr(), 36usize) } != pos { return 14i32; }

        unsafe { buf.as_ptr().write_padding(pos, orig) };
        pos = pos.wrapping_add(1usize);
    }

    -- Whitespace span across 16-byte boundary (22 whitespace bytes then '{')
    var ws: Array<u8, 25> = [
        0x20u8, 0x09u8, 0x0Au8, 0x0Du8, 0x20u8, 0x20u8, 0x09u8, 0x0Au8,
        0x0Du8, 0x20u8, 0x20u8, 0x09u8, 0x0Au8, 0x0Du8, 0x20u8, 0x20u8,
        0x09u8, 0x0Au8, 0x0Du8, 0x20u8, 0x09u8, 0x20u8, 0x7Bu8, 0x20u8,
        0x7Du8,
    ];
    if unsafe { scan_ws_span_ptr(ws.as_ptr(), 25usize) } != 22usize { return 20i32; }
    if unsafe { scan_ws_span_ptr(ws.as_ptr(), 15usize) } != 15usize { return 21i32; }

    -- Multi-event writer with long run + 20 consecutive backslashes across 16-byte boundary + quote + ctrl
    var src: Array<u8, 42> = [
        0x61u8, 0x62u8, 0x63u8, 0x64u8, 0x65u8, 0x66u8, 0x67u8, 0x68u8,
        0x69u8, 0x6Au8, 0x6Bu8, 0x6Cu8, 0x6Du8, 0x6Eu8, 0x6Fu8, 0x70u8,
        0x71u8, 0x22u8, 0x5Cu8, 0x5Cu8, 0x5Cu8, 0x5Cu8, 0x5Cu8, 0x5Cu8,
        0x5Cu8, 0x5Cu8, 0x5Cu8, 0x5Cu8, 0x5Cu8, 0x5Cu8, 0x5Cu8, 0x5Cu8,
        0x5Cu8, 0x5Cu8, 0x5Cu8, 0x5Cu8, 0x5Cu8, 0x5Cu8, 0x0Au8, 0x7Au8,
        0x79u8, 0x78u8,
    ];
    var dst: Array<u8, 128> = [0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8,
        0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8,
        0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8,
        0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8,
        0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8,
        0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8,
        0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8,
        0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8,
        0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8,
        0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8,
        0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8,
        0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8,
        0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8,
        0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8,
        0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8,
        0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8];
    -- Expected output length: 17 clean + 2 (`\"`) + 40 (20×`\\`) + 1 (`?`) + 3 (`zyx`) = 63
    let out_n = unsafe { escape_into_buf(src.as_ptr(), 42usize, dst.as_ptr()) };
    if out_n != 63usize { return 30i32; }
    if dst[0].* != 0x61u8 or dst[16].* != 0x71u8 { return 31i32; }
    if dst[17].* != 0x5Cu8 or dst[18].* != 0x22u8 { return 32i32; }
    if dst[58].* != 0x5Cu8 or dst[59].* != 0x3Fu8 { return 33i32; }
    if dst[60].* != 0x7Au8 or dst[62].* != 0x78u8 { return 34i32; }

    0i32
}
"#;

#[test]
fn mode1_first_event_simd_ir_asm_native_and_fallback() {
    let ir_o0 = emit_artifact(
        "m1_ir_o0",
        FIRST_EVENT_SCAN_SRC,
        OptimizationLevel::O0,
        BitVecOptConfig::default(),
        SingleModuleArtifact::LlvmIr,
    );

    // Every single one of the 4 distinct loop shapes must lift to `<16 x i8>` SIMD scan at -O0!
    for fn_name in [
        "scan_str_event_ptr",
        "scan_ws_span_ptr",
        "scan_ascii_prefix",
        "escape_into_buf",
    ] {
        let fn_ir = extract_fn_ir(&ir_o0, fn_name);
        assert!(
            fn_ir.contains("load <16 x i8>")
                && fn_ir.contains("bitcast <16 x i1>")
                && fn_ir.contains("llvm.cttz.i16"),
            "expected <16 x i8> first-event SIMD scan in `{fn_name}` at -O0:\n{fn_ir}"
        );
    }
    // Proposal 0008 §2: JSON string stop set (`<32 | '"' | '\\'`) must synthesize SingleTable
    // (`llvm.umax.v16i8` + 16-byte shuffle lookup), and JSON whitespace must synthesize SingleTable
    // (`Identity` + 16-byte shuffle lookup) on SSSE3+/NEON hosts!
    if cfg!(target_arch = "x86_64") || cfg!(target_arch = "aarch64") {
        let str_ir = extract_fn_ir(&ir_o0, "scan_str_event_ptr");
        assert!(
            str_ir.contains("llvm.umax.v16i8")
                && (str_ir.contains("pshuf.b") || str_ir.contains("neon.tbl1")),
            "expected Proposal 0008 SingleTable (`umax` + `pshufb`/`tbl1`) in `scan_str_event_ptr`:\n{str_ir}"
        );
        let ws_ir = extract_fn_ir(&ir_o0, "scan_ws_span_ptr");
        assert!(
            ws_ir.contains("pshuf.b") || ws_ir.contains("neon.tbl1"),
            "expected Proposal 0008 SingleTable (`pshufb`/`tbl1`) in `scan_ws_span_ptr`:\n{ws_ir}"
        );
    }

    // Native -O2 x86_64 assembly verification: must emit hardware SIMD compare/movemask + tzcnt/bsf!
    if cfg!(target_arch = "x86_64") {
        let asm_o2 = emit_artifact(
            "m1_asm_o2",
            FIRST_EVENT_SCAN_SRC,
            OptimizationLevel::O2,
            BitVecOptConfig::default(),
            SingleModuleArtifact::Assembly,
        );
        for fn_name in [
            "scan_str_event_ptr",
            "scan_ws_span_ptr",
            "scan_ascii_prefix",
        ] {
            let fn_asm = extract_asm_fn(&asm_o2, fn_name);
            assert!(
                fn_asm.contains("pmovmskb")
                    || fn_asm.contains("kortestw")
                    || fn_asm.contains("kmovd"),
                "expected hardware SIMD mask (`pmovmskb`/`kortestw`/`kmovd`) in `{fn_name}` -O2 assembly:\n{fn_asm}"
            );
            assert!(
                fn_asm.contains("tzcnt") || fn_asm.contains("bsf"),
                "expected hardware `tzcnt`/`bsf` in `{fn_name}` -O2 assembly:\n{fn_asm}"
            );
        }
    }

    // Native execution at O0 and O2
    assert_eq!(
        build_and_run_exit_code(
            "m1_run_o0",
            FIRST_EVENT_SCAN_SRC,
            OptimizationLevel::O0,
            BitVecOptConfig::default(),
        ),
        0
    );
    assert_eq!(
        build_and_run_exit_code(
            "m1_run_o2",
            FIRST_EVENT_SCAN_SRC,
            OptimizationLevel::O2,
            BitVecOptConfig::default(),
        ),
        0
    );

    // Forced fallback (`without_scan_simd` & `generic_target`): zero `<16 x i8>` loads, identical native result!
    for (tag, cfg) in [
        ("m1_fb_noscan", BitVecOptConfig::without_scan_simd()),
        ("m1_fb_generic", BitVecOptConfig::generic_target()),
        ("m1_fb_budget", BitVecOptConfig::exhausted_budget()),
    ] {
        let ir_fb = emit_artifact(
            tag,
            FIRST_EVENT_SCAN_SRC,
            OptimizationLevel::O0,
            cfg,
            SingleModuleArtifact::LlvmIr,
        );
        let str_fb = extract_fn_ir(&ir_fb, "scan_str_event_ptr");
        assert!(
            !str_fb.contains("load <16 x i8>"),
            "{tag} must fall back cleanly without <16 x i8> SIMD:\n{str_fb}"
        );
        assert_eq!(
            build_and_run_exit_code(tag, FIRST_EVENT_SCAN_SRC, OptimizationLevel::O0, cfg),
            0
        );
    }
}

const BOUNDED_HISTORY_UTF8_AND_CUSTOM_SRC: &str = r#"
use builtin.text.{Utf8Err, validate_utf8};
use std.text.utf8.validate_utf8_raw;

-- Custom non-UTF-8 2-byte framed protocol:
--   0x00..=0x7F => 1-byte item
--   0x80..=0xFE followed by 0x01..=0x7F => 2-byte item
--   anything else => invalid (returns failing offset)
pub unsafe fn validate_custom_framed(base: *u8, len: usize) -> ?usize {
    var i: usize = 0usize;
    while i < len {
        let b0 = unsafe { base.read_padding(i, u8) };
        if b0 <= 0x7Fu8 {
            i = i.wrapping_add(1usize);
        } else if b0 <= 0xFEu8 {
            if len.wrapping_sub(i) < 2usize {
                return i;
            }
            let b1 = unsafe { base.read_padding(i.wrapping_add(1usize), u8) };
            if b1 < 0x01u8 or b1 > 0x7Fu8 {
                return i;
            }
            i = i.wrapping_add(2usize);
        } else {
            return i;
        }
    }
    null
}

^attrs.compilation.inline_never
fn count_chunk(times: *usize) {
    times.* = times.* + 1usize;
}

^attrs.compilation.inline_never
pub unsafe fn framed_with_counter(base: *u8, len: usize, times: *usize) -> ?usize
where outcomes modify(times) and read(base'refcell(0usize..len))
{
    let mask = 0x8080808080808080u64'bitvec;
    var i: usize = 0usize;
    while i < len {
        while len.wrapping_sub(i) >= 8usize {
            count_chunk(times);
            let word = base.read_padding(i, u64, .aligned = false);
            break while (word'bitvec and mask) != 0u64'bitvec;
            i = i.wrapping_add(8usize);
        }
        break while i >= len;
        let b = base.read_padding(i, u8);
        if b <= 0x7Fu8 {
            i = i.wrapping_add(1usize);
        } else {
            if len.wrapping_sub(i) < 2usize { return i; }
            let next = base.read_padding(i.wrapping_add(1usize), u8);
            if next < 1u8 or next > 127u8 { return i; }
            i = i.wrapping_add(2usize);
        }
    }
    null
}

-- A full ASCII mask in the expression cannot justify skipping a lane
-- whose bit is later cleared.
^attrs.compilation.inline_never
pub unsafe fn framed_with_partial_mask(base: *u8, len: usize) -> ?usize {
    let mask = 0x8080808080808080u64'bitvec;
    var i: usize = 0usize;
    while i < len {
        while len.wrapping_sub(i) >= 8usize {
            let word = base.read_padding(i, u64, .aligned = false);
            let high = word'bitvec and mask;
            break while (high and 0x00FFFFFFFFFFFF00u64'bitvec) != 0u64'bitvec;
            i = i.wrapping_add(8usize);
        }
        break while i >= len;
        let b = base.read_padding(i, u8);
        if b <= 0x7Fu8 {
            i = i.wrapping_add(1usize);
        } else {
            if len.wrapping_sub(i) < 2usize { return i; }
            let next = base.read_padding(i.wrapping_add(1usize), u8);
            if next < 1u8 or next > 127u8 { return i; }
            i = i.wrapping_add(2usize);
        }
    }
    null
}

pub fn check_std_utf8(sl: Slice<u8>) -> !Utf8Err void {
    unsafe { validate_utf8_raw(sl.as_ptr(), sl.len()) }
}

pub fn check_builtin_utf8(sl: Slice<u8>) -> !Utf8Err void {
    validate_utf8(sl)
}

pub fn main() -> i32 {
    -- 1. Zero-length UTF-8
    var empty: Array<u8, 1> = [0xFFu8];
    let empty_sl = unsafe { Slice<u8>.from_raw_parts(empty.as_ptr().addr(), 0usize) };
    check_std_utf8(empty_sl) match { _! => {}, error _ => return 1i32 };
    check_builtin_utf8(empty_sl) match { _! => {}, error _ => return 2i32 };

    -- 2. Pure ASCII > 32 bytes (hits self-loop fast-skip across multiple 16-byte blocks)
    let ascii = "0123456789abcdef0123456789abcdef_tail_ok";
    var times: usize = 0usize;
    if (unsafe { framed_with_counter(ascii.ptr(), 32usize, times.ref) } match { null => false, _ => true }) {
        return 50i32;
    }
    if times != 4usize { return 51i32; }
    if (unsafe { framed_with_partial_mask(ascii.ptr(), 32usize) } match { null => false, _ => true }) {
        return 52i32;
    }
    let ascii_sl = unsafe { Slice<u8>.from_raw_parts(ascii.ptr().addr(), ascii.len()) };
    check_std_utf8(ascii_sl) match { _! => {}, error _ => return 3i32 };
    check_builtin_utf8(ascii_sl) match { _! => {}, error _ => return 4i32 };

    -- 3. Multi-block mixed UTF-8 with 2-, 3-, and 4-byte chars straddling 16-byte boundaries!
    --    "aaaaaaaaaaaaaaaébbbbbbbbbbbbbb中ccccccccccccc😀tail"
    --    lane 15 = 0xC3 (start of 2-byte é), lane 16 = 0xA9!
    --    Also test 3-byte straddle (E4 B8 | AD) and 4-byte straddle (F0 9F 98 | 80)!
    let mixed = "aaaaaaaaaaaaaaaébbbbbbbbbbbbbb中ccccccccccccc😀end";
    let mixed_sl = unsafe { Slice<u8>.from_raw_parts(mixed.ptr().addr(), mixed.len()) };
    check_std_utf8(mixed_sl) match { _! => {}, error _ => return 5i32 };
    check_builtin_utf8(mixed_sl) match { _! => {}, error _ => return 6i32 };

    -- 4. Exact distinct error contracts on `41 E1 80 41` placed across block boundary (offset 14):
    --    `std.text.utf8.validate_utf8_raw` reports InvalidByte { valid_up_to: 15, error_len: 1 }
    --    `builtin.text.validate_utf8` reports InvalidByte { valid_up_to: 15, error_len: 2 }!
    var cross_err: Array<u8, 34> = [
        0x41u8, 0x41u8, 0x41u8, 0x41u8, 0x41u8, 0x41u8, 0x41u8, 0x41u8,
        0x41u8, 0x41u8, 0x41u8, 0x41u8, 0x41u8, 0x41u8, 0x41u8, 0xE1u8,
        0x80u8, 0x41u8, 0x41u8, 0x41u8, 0x41u8, 0x41u8, 0x41u8, 0x41u8,
        0x41u8, 0x41u8, 0x41u8, 0x41u8, 0x41u8, 0x41u8, 0x41u8, 0x41u8,
        0x41u8, 0x41u8,
    ];
    let ce_sl = unsafe { Slice<u8>.from_raw_parts(cross_err.as_ptr().addr(), 34usize) };
    check_std_utf8(ce_sl) match {
        _! => return 10i32,
        error Utf8Err.InvalidByte { valid_up_to, error_len } => {
            if valid_up_to != 15usize or error_len != 1u8 { return 11i32; }
        },
        error _ => return 12i32,
    };
    check_builtin_utf8(ce_sl) match {
        _! => return 13i32,
        error Utf8Err.InvalidByte { valid_up_to, error_len } => {
            if valid_up_to != 15usize or error_len != 2u8 { return 14i32; }
        },
        error _ => return 15i32,
    };

    -- 5b. Proposal 0008 §3 deferred-lead `0xC0 0x41` straddling a 16-byte chunk boundary (offset 15):
    --     MUST roll back cleanly to offset 15 and report exact `valid_up_to: 15, error_len: 1`!
    var c0_cross: Array<u8, 34> = [
        0x41u8, 0x41u8, 0x41u8, 0x41u8, 0x41u8, 0x41u8, 0x41u8, 0x41u8,
        0x41u8, 0x41u8, 0x41u8, 0x41u8, 0x41u8, 0x41u8, 0x41u8, 0xC0u8,
        0x41u8, 0x41u8, 0x41u8, 0x41u8, 0x41u8, 0x41u8, 0x41u8, 0x41u8,
        0x41u8, 0x41u8, 0x41u8, 0x41u8, 0x41u8, 0x41u8, 0x41u8, 0x41u8,
        0x41u8, 0x41u8,
    ];
    let c0_sl = unsafe { Slice<u8>.from_raw_parts(c0_cross.as_ptr().addr(), 34usize) };
    check_std_utf8(c0_sl) match {
        _! => return 24i32,
        error Utf8Err.InvalidByte { valid_up_to, error_len } => {
            if valid_up_to != 15usize or error_len != 1u8 { return 25i32; }
        },
        error _ => return 26i32,
    };
    check_builtin_utf8(c0_sl) match {
        _! => return 27i32,
        error Utf8Err.InvalidByte { valid_up_to, error_len } => {
            if valid_up_to != 15usize or error_len != 1u8 { return 28i32; }
        },
        error _ => return 29i32,
    };

    -- 5. Truncated 3-byte char right at EOF (15 ASCII + E1 80 = 17 bytes):
    --    `builtin.text.validate_utf8` MUST report IncompleteSequence { valid_up_to: 15 }!
    let trunc_sl = unsafe { Slice<u8>.from_raw_parts(cross_err.as_ptr().addr(), 17usize) };
    check_std_utf8(trunc_sl) match {
        _! => return 16i32,
        error Utf8Err.InvalidByte { valid_up_to, error_len: _ } => {
            if valid_up_to != 15usize { return 17i32; }
        },
        error _ => return 18i32,
    };
    check_builtin_utf8(trunc_sl) match {
        _! => return 19i32,
        error Utf8Err.IncompleteSequence { valid_up_to } => {
            if valid_up_to != 15usize { return 20i32; }
        },
        error _ => return 21i32,
    };

    -- 6. Surrogate (ED A0 80) and overlong (E0 80 80, F0 80 80 80) and > U+10FFFF (F4 90 80 80)
    --    placed inside the second 16-byte block (offset 18):
    var bad_seq: Array<u8, 36> = [
        0x61u8, 0x61u8, 0x61u8, 0x61u8, 0x61u8, 0x61u8, 0x61u8, 0x61u8,
        0x61u8, 0x61u8, 0x61u8, 0x61u8, 0x61u8, 0x61u8, 0x61u8, 0x61u8,
        0x61u8, 0x61u8, 0xEDu8, 0xA0u8, 0x80u8, 0x61u8, 0x61u8, 0x61u8,
        0x61u8, 0x61u8, 0x61u8, 0x61u8, 0x61u8, 0x61u8, 0x61u8, 0x61u8,
        0x61u8, 0x61u8, 0x61u8, 0x61u8,
    ];
    let bs_sl = unsafe { Slice<u8>.from_raw_parts(bad_seq.as_ptr().addr(), 36usize) };
    check_std_utf8(bs_sl) match {
        _! => return 22i32,
        error e => if e.valid_up_to() != 18usize { return 23i32; },
    };
    check_builtin_utf8(bs_sl) match {
        _! => return 24i32,
        error e => if e.valid_up_to() != 18usize { return 25i32; },
    };

    -- Overlong F0 80 80 80 at offset 18
    unsafe {
        bad_seq.as_ptr().write_padding(18usize, 0xF0u8);
        bad_seq.as_ptr().write_padding(19usize, 0x80u8);
        bad_seq.as_ptr().write_padding(20usize, 0x80u8);
        bad_seq.as_ptr().write_padding(21usize, 0x80u8);
    }
    check_std_utf8(bs_sl) match {
        _! => return 26i32,
        error e => if e.valid_up_to() != 18usize { return 27i32; },
    };
    check_builtin_utf8(bs_sl) match {
        _! => return 28i32,
        error e => if e.valid_up_to() != 18usize { return 29i32; },
    };

    -- > U+10FFFF (F4 90 80 80) at offset 18
    unsafe {
        bad_seq.as_ptr().write_padding(18usize, 0xF4u8);
        bad_seq.as_ptr().write_padding(19usize, 0x90u8);
    }
    check_std_utf8(bs_sl) match {
        _! => return 30i32,
        error e => if e.valid_up_to() != 18usize { return 31i32; },
    };
    check_builtin_utf8(bs_sl) match {
        _! => return 32i32,
        error e => if e.valid_up_to() != 18usize { return 33i32; },
    };

    -- 7. Custom non-UTF-8 2-byte framed validator across 16-byte boundary!
    var framed: Array<u8, 34> = [
        0x10u8, 0x20u8, 0x80u8, 0x01u8, 0x30u8, 0x40u8, 0x50u8, 0x60u8,
        0x70u8, 0x7Fu8, 0x00u8, 0x11u8, 0x22u8, 0x33u8, 0x44u8, 0x90u8,
        0x42u8, 0x55u8, 0x66u8, 0x77u8, 0x81u8, 0x05u8, 0x10u8, 0x20u8,
        0x30u8, 0x40u8, 0x50u8, 0x60u8, 0x70u8, 0x11u8, 0x22u8, 0x33u8,
        0x82u8, 0x7Fu8,
    ];
    if (unsafe { validate_custom_framed(framed.as_ptr(), 34usize) } match { null => false, _ => true }) {
        return 40i32;
    }
    -- Corrupt lane 16 (second byte of cross-boundary pair starting at lane 15) to 0x00 (illegal!)
    unsafe { framed.as_ptr().write_padding(16usize, 0x00u8) };
    let bad_off? = unsafe { validate_custom_framed(framed.as_ptr(), 34usize) } else { return 41i32; };
    if bad_off != 15usize { return 42i32; }

    0i32
}
"#;

#[test]
fn mode2_bounded_history_utf8_and_custom_simd_ir_asm_native_and_fallback() {
    let ir_o0 = emit_artifact(
        "m2_ir_o0",
        BOUNDED_HISTORY_UTF8_AND_CUSTOM_SRC,
        OptimizationLevel::O0,
        BitVecOptConfig::default(),
        SingleModuleArtifact::LlvmIr,
    );

    // 1. Custom non-UTF-8 2-byte framed validator MUST lift to Mode 2 bounded-history SIMD!
    let custom_ir = extract_fn_ir(&ir_o0, "validate_custom_framed");
    assert!(
        custom_ir.contains("bha_simd_hdr")
            && custom_ir.contains("load <16 x i8>")
            && custom_ir.contains("shufflevector")
            && custom_ir.contains("bha_simd_rewind"),
        "expected Mode 2 bounded-history SIMD validator in `validate_custom_framed`:\n{custom_ir}"
    );

    let with_counter = extract_fn_ir(&ir_o0, "framed_with_counter");
    assert!(
        !with_counter.contains("bha_simd_hdr") && !with_counter.contains("tt_hdr"),
        "a skipped chunk would hide the counter update"
    );

    let partial = extract_fn_ir(&ir_o0, "framed_with_partial_mask");
    assert!(
        !partial.contains("bha_simd_hdr") && !partial.contains("tt_hdr"),
        "the effective mask must constrain every skipped byte"
    );

    // 2. Real sysroot `builtin.text.validate_utf8` MUST lift to Proposal 0008 §3 3-table SIMD
    //    (or general `bha_simd_hdr` on targets without 16-byte SIMD shuffle)!
    let builtin_utf8_ir = extract_fn_ir(&ir_o0, "validate_utf8G");
    assert!(
        ((builtin_utf8_ir.contains("tt_hdr")
            && builtin_utf8_ir.contains("tt_fast")
            && builtin_utf8_ir.contains("tt_rewind")
            && (builtin_utf8_ir.contains("pshuf.b") || builtin_utf8_ir.contains("neon.tbl1")))
            || (builtin_utf8_ir.contains("bha_simd_hdr")
                && builtin_utf8_ir.contains("bha_simd_fast")
                && builtin_utf8_ir.contains("bha_simd_rewind")))
            && builtin_utf8_ir.contains("load <16 x i8>")
            && builtin_utf8_ir.contains("shufflevector"),
        "expected Mode 2 bounded-history / 3-table SIMD validator in `builtin.text.validate_utf8`:\n{builtin_utf8_ir}"
    );

    // 3. Real sysroot `std.text.utf8.validate_utf8_raw` MUST lift to Proposal 0008 §3 3-table SIMD!
    let std_utf8_ir = extract_fn_ir(&ir_o0, "validate_utf8_raw");
    assert!(
        ((std_utf8_ir.contains("tt_hdr")
            && std_utf8_ir.contains("tt_fast")
            && std_utf8_ir.contains("tt_rewind")
            && (std_utf8_ir.contains("pshuf.b") || std_utf8_ir.contains("neon.tbl1")))
            || (std_utf8_ir.contains("bha_simd_hdr")
                && std_utf8_ir.contains("bha_simd_fast")
                && std_utf8_ir.contains("bha_simd_rewind")))
            && std_utf8_ir.contains("load <16 x i8>")
            && std_utf8_ir.contains("shufflevector"),
        "expected Mode 2 bounded-history / 3-table SIMD validator in `std.text.utf8.validate_utf8_raw`:\n{std_utf8_ir}"
    );

    // 4. Native -O2 x86_64 assembly verification
    if cfg!(target_arch = "x86_64") {
        let asm_o2 = emit_artifact(
            "m2_asm_o2",
            BOUNDED_HISTORY_UTF8_AND_CUSTOM_SRC,
            OptimizationLevel::O2,
            BitVecOptConfig::default(),
            SingleModuleArtifact::Assembly,
        );
        let custom_asm = extract_asm_fn(&asm_o2, "validate_custom_framed");
        assert!(
            custom_asm.contains("pmovmskb")
                || custom_asm.contains("kortestw")
                || custom_asm.contains("kmovd")
                || custom_asm.contains("vpcmpeqb")
                || custom_asm.contains("vpcmp"),
            "expected hardware SIMD mask/compare in `validate_custom_framed` -O2 asm:\n{custom_asm}"
        );
    }

    // 5. Native execution at O0 and O2
    assert_eq!(
        build_and_run_exit_code(
            "m2_run_o0",
            BOUNDED_HISTORY_UTF8_AND_CUSTOM_SRC,
            OptimizationLevel::O0,
            BitVecOptConfig::default(),
        ),
        0
    );
    assert_eq!(
        build_and_run_exit_code(
            "m2_run_o2",
            BOUNDED_HISTORY_UTF8_AND_CUSTOM_SRC,
            OptimizationLevel::O2,
            BitVecOptConfig::default(),
        ),
        0
    );

    // 6. Forced fallback (`without_scan_simd`): zero `bha_simd_hdr`, bit-identical native execution!
    let ir_fb = emit_artifact(
        "m2_fb_noscan",
        BOUNDED_HISTORY_UTF8_AND_CUSTOM_SRC,
        OptimizationLevel::O0,
        BitVecOptConfig::without_scan_simd(),
        SingleModuleArtifact::LlvmIr,
    );
    let custom_fb = extract_fn_ir(&ir_fb, "validate_custom_framed");
    assert!(
        !custom_fb.contains("bha_simd_hdr"),
        "without_scan_simd must not emit bha_simd_hdr:\n{custom_fb}"
    );
    assert_eq!(
        build_and_run_exit_code(
            "m2_fb_run_o0",
            BOUNDED_HISTORY_UTF8_AND_CUSTOM_SRC,
            OptimizationLevel::O0,
            BitVecOptConfig::without_scan_simd(),
        ),
        0
    );
}

const BORROW_AND_FAILING_ALLOC_SRC: &str = r#"
use std.collections.Vec;
use std.mem.{AllocErr, Allocator, Layout, RawBlock, SystemAllocator};
use std.string.{CowStr, String};

^attrs.layout.base_type(u8)
^attrs.layout.width(8)
^attrs.layout.discrete_tag
pub enum StrByte {
    dquote = 0x22,
    backslash = 0x5C,
    ctrl_0x: 0b0000 (lo: BitVec<4>),
    ctrl_1x: 0b0001 (lo: BitVec<4>),
}

pub struct BudgetAllocator {
    remaining: u64,
    alloc_calls: u32,
}

impl Allocator for BudgetAllocator {
    fn allocate(*self, layout: Layout) -> !AllocErr RawBlock {
        self.alloc_calls.* = self.alloc_calls.*.wrapping_add(1u32);
        let sz = layout.byte_size();
        if sz > self.remaining.* {
            return error AllocErr.OutOfMemory;
        }
        self.remaining.* = self.remaining.*.wrapping_sub(sz);
        SystemAllocator.default.allocate(layout)
    }

    fn allocate_zeroed(*self, layout: Layout) -> !AllocErr RawBlock {
        self.alloc_calls.* = self.alloc_calls.*.wrapping_add(1u32);
        let sz = layout.byte_size();
        if sz > self.remaining.* {
            return error AllocErr.OutOfMemory;
        }
        self.remaining.* = self.remaining.*.wrapping_sub(sz);
        SystemAllocator.default.allocate_zeroed(layout)
    }

    unsafe fn deallocate(*self, block: RawBlock) {
        SystemAllocator.default.deallocate(block)
    }

    unsafe fn reallocate(*self, block: RawBlock, new_layout: Layout) -> !AllocErr RawBlock {
        self.alloc_calls.* = self.alloc_calls.*.wrapping_add(1u32);
        let sz = new_layout.byte_size();
        if sz > self.remaining.* {
            return error AllocErr.OutOfMemory;
        }
        self.remaining.* = self.remaining.*.wrapping_sub(sz);
        SystemAllocator.default.reallocate(block, new_layout)
    }
}

pub fn read_str_cow(input: str) -> &input !AllocErr CowStr<.A = A, .allocator = alloc>
where
    A: Type,
    requires A :- Allocator,
    quote alloc: lift *A,
{
    let start = unsafe { input.ptr().padding_add(1usize) };
    var p = start;
    let e = unsafe { input.ptr().padding_add(input.len()) };
    while unsafe { e.byte_diff(p) } > 0usize {
        StrByte.try_from(unsafe { p.* }) match {
            .dquote? => {
                let len = unsafe { p.byte_diff(start) };
                return unsafe {
                    CowStr<.A = A, .allocator = alloc>.from_borrowed_raw(start.addr(), len)
                };
            },
            .backslash? => {
                var buf = Vec<u8, .A = A, .allocator = alloc>.with_capacity(32usize)!;
                let prefix_len = unsafe { p.byte_diff(start) };
                if prefix_len > 0usize {
                    let sl = unsafe { Slice<u8>.from_raw_parts(start.addr(), prefix_len) };
                    buf.extend_from_slice(sl)!;
                }
                buf.push(0x5Cu8)!;
                let owned = unsafe { String<.A = A, .allocator = alloc>.from_utf8_vec_unchecked(buf) };
                return CowStr<.A = A, .allocator = alloc>.from_string(owned);
            },
            .ctrl_0x { lo: _ }? or .ctrl_1x { lo: _ }? => {
                return error AllocErr.InvalidLayout;
            },
            _ => {
                p = unsafe { p.padding_add(1usize) };
            },
        }
    }
    error AllocErr.InvalidLayout
}

pub fn write_str_escaped(
    out: *Vec<u8, .A = A, .allocator = alloc>,
    s: str,
) -> !AllocErr void
where
    A: Type,
    requires A :- Allocator,
    quote alloc: lift *A,
    outcomes
        modify(out, A.as(Allocator).alloc_state_view(alloc))
            and read(s, .heap)
            and write(.heap)
            and kill(out.buffer())
            and kill(.heap)
            and system(),
{
    let len = s.len();
    let base = s.ptr();
    var chunk_start: usize = 0usize;
    var i: usize = 0usize;
    while i < len {
        let b = unsafe { base.read_padding(i, u8) };
        StrByte.try_from(b) match {
            .dquote? => {
                if i > chunk_start {
                    let sl = unsafe {
                        Slice<u8>.from_raw_parts(
                            base.padding_add(chunk_start).addr(),
                            i.wrapping_sub(chunk_start),
                        )
                    };
                    out.extend_from_slice(sl)!;
                }
                out.push(0x5Cu8)!;
                out.push(0x22u8)!;
                chunk_start = i.wrapping_add(1usize);
            },
            .backslash? => {
                if i > chunk_start {
                    let sl = unsafe {
                        Slice<u8>.from_raw_parts(
                            base.padding_add(chunk_start).addr(),
                            i.wrapping_sub(chunk_start),
                        )
                    };
                    out.extend_from_slice(sl)!;
                }
                out.push(0x5Cu8)!;
                out.push(0x5Cu8)!;
                chunk_start = i.wrapping_add(1usize);
            },
            .ctrl_0x { lo: _ }? or .ctrl_1x { lo: _ }? => {
                out.push(0x3Fu8)!;
                chunk_start = i.wrapping_add(1usize);
            },
            _ => {},
        }
        i = i.wrapping_add(1usize);
    }
    if len > chunk_start {
        let sl = unsafe {
            Slice<u8>.from_raw_parts(
                base.padding_add(chunk_start).addr(),
                len.wrapping_sub(chunk_start),
            )
        };
        out.extend_from_slice(sl)!;
    }
}

pub fn main() -> i32 {
    -- 1. Zero-budget allocator: clean 40-byte string MUST borrow with 0 allocations & exact ptr identity!
    var zero_alloc = BudgetAllocator { remaining: 0u64, alloc_calls: 0u32 };
    let clean = "\"abcdefghijklmnopqrstuvwxyz0123456789ABCD\"";
    let cow = read_str_cow<.A = BudgetAllocator, .allocator = zero_alloc.ref>(clean) match {
        ok! => ok,
        error _ => return 1i32,
    };
    if zero_alloc.alloc_calls != 0u32 { return 2i32; }
    if cow.as_str().len() != 40usize { return 3i32; }
    if unsafe { cow.as_str().ptr().addr() } != unsafe { clean.ptr().addr() }.wrapping_add(1usize) { return 4i32; }

    -- 2. Zero-budget allocator on escaped string: MUST fail cleanly with AllocErr.OutOfMemory!
    let escaped = "\"abcdefghijklmnopqrst\\\\tail\"";
    read_str_cow<.A = BudgetAllocator, .allocator = zero_alloc.ref>(escaped) match {
        _! => return 5i32,
        error AllocErr.OutOfMemory => {},
        error _ => return 6i32,
    };

    -- 3. Escaped writer with sufficient budget vs insufficient budget (failing allocator)
    var ok_alloc = BudgetAllocator { remaining: 1024u64, alloc_calls: 0u32 };
    var out_ok = Vec<u8, .A = BudgetAllocator, .allocator = ok_alloc.ref>.new();
    let raw = "0123456789abcdef_\"_\\\\_tail";
    write_str_escaped(out_ok.ref, raw) match {
        _! => {},
        error _ => return 7i32,
    };
    -- Expected: 17 + `\"` (2) + `_` (1) + `\\\\` (4) + `_tail` (5) = 29 bytes
    if out_ok.len() != 29usize { return 8i32; }

    var tiny_alloc = BudgetAllocator { remaining: 4u64, alloc_calls: 0u32 };
    var out_fail = Vec<u8, .A = BudgetAllocator, .allocator = tiny_alloc.ref>.new();
    write_str_escaped(out_fail.ref, raw) match {
        _! => return 9i32,
        error AllocErr.OutOfMemory => {},
        error _ => return 10i32,
    };

    0i32
}
"#;

#[test]
fn mode1_borrow_identity_and_failing_allocator_e2e() {
    let ir_o0 = emit_artifact(
        "borrow_alloc_ir_o0",
        BORROW_AND_FAILING_ALLOC_SRC,
        OptimizationLevel::O0,
        BitVecOptConfig::default(),
        SingleModuleArtifact::LlvmIr,
    );
    for fn_name in ["read_str_cow", "write_str_escaped"] {
        let fn_ir = extract_fn_ir(&ir_o0, fn_name);
        assert!(
            fn_ir.contains("load <16 x i8>")
                && fn_ir.contains("bitcast <16 x i1>")
                && fn_ir.contains("llvm.cttz.i16"),
            "expected <16 x i8> SIMD scan in `{fn_name}`:\n{fn_ir}"
        );
    }

    assert_eq!(
        build_and_run_exit_code(
            "borrow_alloc_run_o0",
            BORROW_AND_FAILING_ALLOC_SRC,
            OptimizationLevel::O0,
            BitVecOptConfig::default(),
        ),
        0
    );
    assert_eq!(
        build_and_run_exit_code(
            "borrow_alloc_run_o2",
            BORROW_AND_FAILING_ALLOC_SRC,
            OptimizationLevel::O2,
            BitVecOptConfig::default(),
        ),
        0
    );
}

// Issues 0213 and 0221. Exercise both probes on the real Slice and str access paths.
#[test]
fn byte_loops_preserve_position_remaining_length_and_signed_widening() {
    let mut src = String::from("use std.collections.Vec;\n");
    for (name, condition) in [
        ("at_a", "i > 0usize and b == 65u8"),
        ("at_five", "i == 5usize"),
        ("long_suffix", "(len - i) > 16usize and b == 65u8"),
        ("short_suffix", "(len - i) < 16usize"),
        ("negative", "b'bitvec.as(i8).as(i32) < 0i32"),
    ] {
        src.push_str(&format!(
            r#"
^attrs.compilation.inline_never
fn {name}(bytes: builtin.mem.Slice<u8>) -> usize {{
    let len = bytes.len();
    var i: usize = 0usize;
    while i < len {{
        let b = bytes.get(i) match {{ v? => v, null => break, }};
        if b == 0u8 {{ break; }}
        if {condition} {{ break; }}
        i = i + 1usize;
    }}
    i
}}
"#
        ));
    }
    for (name, condition) in [
        ("year", "i == 4usize"),
        ("stop_nine", "i > 0usize and b == 57u8"),
    ] {
        src.push_str(&format!(
            r#"
^attrs.compilation.inline_never
fn {name}(s: str) -> Tuple<u64, usize> {{
    let base = s.ptr();
    let len = s.len();
    var i: usize = 0usize;
    var acc: u64 = 0u64;
    while i < len {{
        let b = unsafe {{ base.padding_add(i).* }};
        if b < 48u8 or b > 57u8 {{ break; }}
        if {condition} {{ break; }}
        acc = acc *% 10u64 +% (b - 48u8).as(u64);
        i = i + 1usize;
    }}
    (acc, i)
}}
"#
        ));
    }
    src.push_str(
        r#"
^attrs.compilation.inline_never
fn absolute_digit(s: str) -> u64 {
    let base = s.ptr();
    let len = s.len();
    var i: usize = 0usize;
    var acc: u64 = 0u64;
    while i < len {
        let b = unsafe { base.* };
        if b < 48u8 or b > 57u8 { break; }
        acc = acc *% 10u64 +% (b - 48u8).as(u64);
        i = i + 1usize;
    }
    acc
}

^attrs.compilation.inline_never
fn framed(s: str) -> usize {
    let base = s.ptr();
    let len = s.len();
    var i: usize = 0usize;
    while i < len {
        let b = unsafe { base.read_padding(i, u8) };
        if b <= 127u8 {
            if len - i > 4usize and b == 65u8 { break; }
            i = i + 1usize;
        } else {
            if len - i < 2usize { break; }
            let next = unsafe { base.read_padding(i + 1usize, u8) };
            if next == 0u8 { break; }
            i = i + 2usize;
        }
    }
    i
}

pub fn main() -> i32 {
    var v = Vec<u8>.new();
    var k: usize = 0usize;
    while k < 31usize {
        if k == 3usize { v.push(65u8); }
        else if k == 7usize { v.push(255u8); }
        else { v.push(120u8); }
        k = k + 1usize;
    }
    v.push(0u8);
    let sl = v.as_slice();
    var failures: i32 = 0;
    if at_a(sl) != 3usize { failures = failures + 1; }
    if at_five(sl) != 5usize { failures = failures + 2; }
    if long_suffix(sl) != 3usize { failures = failures + 4; }
    if short_suffix(sl) != 17usize { failures = failures + 8; }
    if negative(sl) != 7usize { failures = failures + 16; }
    let (v1, n1) = year("20261215");
    let (v2, n2) = stop_nine("12394567");
    if v1 != 2026u64 or n1 != 4usize { failures = failures + 32; }
    if v2 != 123u64 or n2 != 3usize { failures = failures + 64; }
    if absolute_digit("12345678") != 11111111u64 { return 128; }
    if framed("abcAdefghijklmnopqrstuvwxyz012345") != 3usize { return 129; }
    failures
}
"#,
    );
    let results = [OptimizationLevel::O0, OptimizationLevel::O2].map(|opt| {
        build_and_run_exit_code("byte_loop_breaks", &src, opt, BitVecOptConfig::default())
    });
    assert_eq!(results, [0, 0]);
}
