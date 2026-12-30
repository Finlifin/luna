//! End-to-end regression suite for Wave 1D (`fcu_verify` Soundness, Purity, Escape & De-specialization):
//! - `SND-05-01` / `DIV-05-02`: syntactic `decreases` on divergent loop / self-recursion MUST NOT
//!   emit LLVM `willreturn` or satisfy `^attrs.purity.p5`.
//! - `SND-05-02`: multi-branch `TextOrigin` (`if`, `match`, conditional overwrite) MUST join all
//!   branches and reject later-branch local buffer `str` escapes with `E7505`.
//! - `SND-05-03` / `DIV-05-05`: field-level `^attrs.mem.volatile` read/write downgrades purity to
//!   `P0` (`E7501` in `pure fn` / `^attrs.purity.p4`) and downgrades `SummaryDraft.memory_effect`
//!   to `MemoryEffect::Unknown` (no `memory(none|read|argmem: ...)` in LLVM IR).
//! - `GAP-05-22` / `DIV-05-04`: `GlobalStatic` purity distinguishes immutable non-volatile statics
//!   (allowed in `pure fn`) from uninitialized/volatile/written statics (`E7501`).
//! - `GAP-05-08` / `DIV-05-01`: multi-hop (>=3) loop-carried pointer rotation is caught by
//!   fixed-point convergence (`E7302` / `E7306`).
//! - `SND-05-05`: `verified fn` statically rejects unproven `asserts`, `ensures`, `invariant`,
//!   `decreases`, and unproven division (`E7504` / `E7503`), while accepting statically proven
//!   `verified fn`s.

mod common;

use common::native_cache_dir as shared_cache_dir;
use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

use fcu_iir::{LtoMode, OptimizationLevel};
use luna::fcu_driver::{
    FcuBuildOptions, FcuCheckReport, build_path_fcu, check_path_fcu, emit_artifact_path_fcu,
};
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
            "luna_fcu_gap_w1_verify_{tag}_{}_{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("create temp case dir");
        Self { root }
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

fn check_source(tag: &str, source: &str) -> FcuCheckReport {
    let case = TempCase::new(tag);
    let entry = case.write("main.fl", source);
    check_path_fcu(&entry, &sysroot_dir(), shared_cache_dir(), 2).expect("check_path_fcu")
}

fn build_and_run(tag: &str, source: &str, opt: OptimizationLevel) -> Output {
    let case = TempCase::new(tag);
    let entry = case.write("main.fl", source);
    let exe = case.root.join("prog");
    build_path_fcu(
        &entry,
        &sysroot_dir(),
        shared_cache_dir(),
        &exe,
        FcuBuildOptions {
            opt_level: opt,
            lto_mode: LtoMode::None,
            jobs: 2,
            verify_modules: true,
            ..FcuBuildOptions::default()
        },
    )
    .unwrap_or_else(|e| panic!("[{tag} {opt:?}] build failed: {e}"));
    Command::new(&exe)
        .output()
        .unwrap_or_else(|e| panic!("[{tag} {opt:?}] run failed: {e}"))
}

fn emit_llvm_ir(tag: &str, source: &str, opt: OptimizationLevel) -> String {
    let case = TempCase::new(tag);
    let entry = case.write("main.fl", source);
    let bytes = emit_artifact_path_fcu(
        &entry,
        &sysroot_dir(),
        shared_cache_dir(),
        FcuBuildOptions {
            opt_level: opt,
            lto_mode: LtoMode::None,
            jobs: 2,
            verify_modules: true,
            ..FcuBuildOptions::default()
        },
        SingleModuleArtifact::LlvmIr,
    )
    .unwrap_or_else(|e| panic!("[{tag} {opt:?}] emit LLVM IR failed: {e}"));
    String::from_utf8(bytes).expect("LLVM IR is valid UTF-8")
}

fn assert_has_error_code(report: &FcuCheckReport, code: u32, ctx: &str) {
    let needle = format!("E{code:04}");
    assert!(
        report.error_count > 0 && report.diagnostics.iter().any(|d| d.contains(&needle)),
        "[{ctx}] expected diagnostic {needle}, got error_count={} diags={:?}",
        report.error_count,
        report.diagnostics
    );
}

fn extract_fn_define_line<'a>(ir: &'a str, name_fragment: &str) -> Option<&'a str> {
    ir.lines()
        .find(|line| line.starts_with("define ") && line.contains(name_fragment))
}

fn fn_has_llvm_attr(ir: &str, name_fragment: &str, attr_needle: &str) -> bool {
    let Some(def_line) = extract_fn_define_line(ir, name_fragment) else {
        panic!("could not find LLVM define for `{name_fragment}` in IR:\n{ir}");
    };
    if def_line.contains(attr_needle) {
        return true;
    }
    // Check referenced attribute groups `#N` at the end of the `define` line.
    for token in def_line.split_whitespace() {
        if let Some(rest) = token.strip_prefix('#')
            && rest.chars().all(|c| c.is_ascii_digit())
        {
            let prefix = format!("attributes #{rest} =");
            if let Some(attr_line) = ir.lines().find(|l| l.starts_with(&prefix))
                && attr_line.contains(attr_needle)
            {
                return true;
            }
        }
    }
    false
}

#[test]
fn snd_05_01_syntactic_decreases_does_not_emit_willreturn_or_satisfy_p5() {
    // 1. Divergent loop with syntactic `decreases 1;` and non-decreasing self-recursion with
    //    `decreases n` MUST NOT receive LLVM `willreturn` at O0 or O2.
    let src = r#"
pub fn spin_with_decreases(flag: bool) -> i32 {
    while flag {
        decreases 1i32;
    }
    7i32
}

pub fn diverge_rec(n: i32) -> i32
where
    decreases n,
{
    if n <= 0i32 {
        0i32
    } else {
        diverge_rec(n)
    }
}

pub fn main() -> i32 {
    spin_with_decreases(false) + diverge_rec(0i32)
}
"#;
    let ir_o0 = emit_llvm_ir("snd_05_01_o0", src, OptimizationLevel::O0);
    assert!(
        !fn_has_llvm_attr(&ir_o0, "spin_with_decreases", "willreturn"),
        "SND-05-01: divergent loop with syntactic `decreases 1` MUST NOT emit `willreturn`:\n{ir_o0}"
    );
    assert!(
        !fn_has_llvm_attr(&ir_o0, "diverge_rec", "willreturn"),
        "SND-05-01: self-recursion with unproven `decreases n` MUST NOT emit `willreturn`:\n{ir_o0}"
    );

    // 2. `^attrs.purity.p5` MUST reject both with `E7501`.
    let bad_p5_loop = r#"
^attrs.purity.p5
fn bad_spin(flag: bool) -> i32 {
    while flag {
        decreases 1i32;
    }
    0i32
}

pub fn main() -> i32 { 0i32 }
"#;
    let rep = check_source("snd_05_01_p5_loop", bad_p5_loop);
    assert_has_error_code(&rep, 7501, "p5 loop with syntactic decreases");

    let bad_p5_rec = r#"
^attrs.purity.p5
fn bad_rec(n: i32) -> i32
where
    decreases n,
{
    if n <= 0i32 { 0i32 } else { bad_rec(n) }
}

pub fn main() -> i32 { 0i32 }
"#;
    let rep = check_source("snd_05_01_p5_rec", bad_p5_rec);
    assert_has_error_code(&rep, 7501, "p5 self-recursion with syntactic decreases");
}

#[test]
fn snd_05_02_multi_branch_text_origin_rejects_local_buffer_escape() {
    let if_escape = r#"
fn bad_if(cond: bool) -> str {
    let buf: Array<u8, 4> = [65u8, 66u8, 67u8, 68u8];
    let local_s = unsafe { builtin.mem.borrow_str(buf.ref, builtin.mem.ptr_addr(buf.ref), 4usize) };
    if cond {
        "ok"
    } else {
        local_s
    }
}

pub fn main() -> i32 { 0i32 }
"#;
    let rep = check_source("snd_05_02_if", if_escape);
    assert_has_error_code(&rep, 7505, "if else-branch local str escape");

    let match_escape = r#"
fn bad_match(tag: i32) -> str {
    let buf: Array<u8, 4> = [65u8, 66u8, 67u8, 68u8];
    let local_s = unsafe { builtin.mem.borrow_str(buf.ref, builtin.mem.ptr_addr(buf.ref), 4usize) };
    tag match {
        0i32 => "ok",
        _ => local_s,
    }
}

pub fn main() -> i32 { 0i32 }
"#;
    let rep = check_source("snd_05_02_match", match_escape);
    assert_has_error_code(&rep, 7505, "match later-arm local str escape");

    let overwrite_escape = r#"
fn bad_overwrite(cond: bool) -> str {
    let buf: Array<u8, 4> = [65u8, 66u8, 67u8, 68u8];
    let local_s = unsafe { builtin.mem.borrow_str(buf.ref, builtin.mem.ptr_addr(buf.ref), 4usize) };
    var out: str = local_s;
    if cond {
        out = "ok";
    }
    out
}

pub fn main() -> i32 { 0i32 }
"#;
    let rep = check_source("snd_05_02_overwrite", overwrite_escape);
    assert_has_error_code(&rep, 7505, "conditional overwrite local str escape");
}

#[test]
fn snd_05_03_field_level_volatile_rejects_pure_and_drops_readonly_llvm_attrs() {
    // 1. Reading a field-level `^attrs.mem.volatile` field on a local struct in `pure fn`
    //    MUST fail with `E7501` (previously local storage was P5 and field-level volatile was missed!).
    let bad_pure_local_vol = r#"
struct MixedReg {
    normal: i32,
    ^attrs.mem.volatile
    reg: i32,
}

pure fn read_local_vol() -> i32 {
    var m = MixedReg { normal: 1i32, reg: 2i32 };
    m.reg
}

pub fn main() -> i32 { 0i32 }
"#;
    let rep = check_source("snd_05_03_pure_local_vol", bad_pure_local_vol);
    assert_has_error_code(&rep, 7501, "pure fn local field-level volatile read");

    // 2. Writing a field-level `^attrs.mem.volatile` field in `^attrs.purity.p4` MUST fail `E7501`.
    let bad_p4_write_vol = r#"
struct MixedReg {
    normal: i32,
    ^attrs.mem.volatile
    reg: i32,
}

^attrs.purity.p4
fn write_local_vol() -> i32 {
    var m = MixedReg { normal: 1i32, reg: 2i32 };
    m.reg = 9i32;
    m.normal
}

pub fn main() -> i32 { 0i32 }
"#;
    let rep = check_source("snd_05_03_p4_write_vol", bad_p4_write_vol);
    assert_has_error_code(&rep, 7501, "p4 local field-level volatile write");

    // 3. Aliased field-level volatile (`const mmio = attrs.mem.volatile; ^mmio`): bypasses
    //    `ingest.rs` text pre-scan so ONLY `nominal_volatile_fields` marks field 1 volatile.
    //    Field 1 (`reg`) MUST still be rejected in `pure fn` (`E7501`) and drop `memory(read)`/
    //    `nosync` in LLVM IR, while non-volatile sibling field 0 (`normal`) passes `^attrs.purity.p5`!
    let bad_pure_aliased_vol = r#"
const mmio = attrs.mem.volatile;

struct MixedReg {
    normal: i32,
    ^mmio
    reg: i32,
}

pure fn read_aliased_vol() -> i32 {
    var m = MixedReg { normal: 1i32, reg: 2i32 };
    m.reg
}

pub fn main() -> i32 { 0i32 }
"#;
    let rep = check_source("snd_05_03_pure_aliased_vol", bad_pure_aliased_vol);
    assert_has_error_code(&rep, 7501, "pure fn aliased field-level volatile read");

    let mixed_ir_src = r#"
const mmio = attrs.mem.volatile;

struct MixedReg {
    normal: i32,
    ^mmio
    reg: i32,
}

^attrs.purity.p5
pub fn read_normal_only() -> i32 {
    let m = MixedReg { normal: 11i32, reg: 22i32 };
    m.normal
}

pub fn read_volatile_field(m: *MixedReg) -> i32 {
    m.reg.*
}

pub fn main() -> i32 {
    var m = MixedReg { normal: 1i32, reg: 3i32 };
    read_normal_only() + read_volatile_field(m.ref)
}
"#;
    let rep = check_source("snd_05_03_mixed_ok", mixed_ir_src);
    assert_eq!(
        rep.error_count, 0,
        "non-volatile sibling field p5 and non-pure volatile reader should verify: {:?}",
        rep.diagnostics
    );
    let ir = emit_llvm_ir("snd_05_03_ir", mixed_ir_src, OptimizationLevel::O0);
    assert!(
        !fn_has_llvm_attr(&ir, "read_volatile_field", "memory(read")
            && !fn_has_llvm_attr(&ir, "read_volatile_field", "memory(none")
            && !fn_has_llvm_attr(&ir, "read_volatile_field", "memory(argmem: read")
            && !fn_has_llvm_attr(&ir, "read_volatile_field", "nosync"),
        "SND-05-03: volatile field reader MUST NOT carry memory(none|read|argmem:read) or nosync:\n{ir}"
    );
}

#[test]
fn div_05_04_static_purity_distinguishes_immutable_vs_uninit_volatile_and_write() {
    // 1a. DR-0016 / Issue 0182: mutable `static var` declarations are external mutable state,
    // so reading a `static var` inside a `pure fn` (P4) MUST fail with `E7501`.
    let bad_read_static = r#"
static var TABLE_VAL: i32 = 17i32;

pure fn read_table() -> i32 {
    unsafe { TABLE_VAL }
}

pub fn main() -> i32 {
    read_table()
}
"#;
    let rep = check_source("div_05_04_bad_read_static", bad_read_static);
    assert_has_error_code(&rep, 7501, "pure fn reading mutable static var");

    // 1b. Compile-time `const` reads remain permitted in `pure fn` (P4/P5).
    let ok_const = r#"
comptime const TABLE_VAL: i32 = 17i32;

pure fn read_table() -> i32 {
    TABLE_VAL
}

pub fn main() -> i32 {
    read_table()
}
"#;
    let rep = check_source("div_05_04_ok_const", ok_const);
    assert_eq!(
        rep.error_count, 0,
        "reading comptime const in pure fn should pass: {:?}",
        rep.diagnostics
    );
    let out = build_and_run("div_05_04_ok_const_run", ok_const, OptimizationLevel::O0);
    assert_eq!(out.status.code(), Some(17));

    // 2. Writing a `static var` in `pure fn` MUST fail with `E7501`.
    let bad_write_static = r#"
static var COUNTER: i32 = 0i32;

pure fn bump() -> i32 {
    unsafe {
        COUNTER += 1i32;
        COUNTER
    }
}

pub fn main() -> i32 { 0i32 }
"#;
    let rep = check_source("div_05_04_bad_write", bad_write_static);
    assert_has_error_code(&rep, 7501, "pure fn writing static");

    // 3. Reading a `^attrs.mem.volatile` static in `pure fn` MUST fail with `E7501`.
    let bad_vol_static = r#"
^attrs.mem.volatile
static MMIO_REG: i32 = 5i32;

pure fn read_mmio() -> i32 {
    MMIO_REG
}

pub fn main() -> i32 { 0i32 }
"#;
    let rep = check_source("div_05_04_bad_vol", bad_vol_static);
    assert_has_error_code(&rep, 7501, "pure fn reading volatile static");

    // 4. Reading an uninitialized static (even inside `unsafe`) in `pure fn` MUST fail `E7501`.
    let bad_uninit_static = r#"
static UNINIT_SLOT: i32;

pure fn read_uninit() -> i32 {
    unsafe { UNINIT_SLOT }
}

pub fn main() -> i32 { 0i32 }
"#;
    let rep = check_source("div_05_04_bad_uninit", bad_uninit_static);
    assert_has_error_code(&rep, 7501, "pure fn reading uninitialized static");
}

#[test]
fn div_05_01_three_hop_loop_pointer_rotation_is_rejected() {
    let src = r#"
fn rotate_escape(n: i32) -> i32 {
    var safe_val = 10i32;
    var a = safe_val.ref;
    var b = safe_val.ref;
    var c = safe_val.ref;
    var i = 0i32;
    while i < n {
        a = b;
        b = c;
        let inner = 99i32;
        c = inner.ref;
        i = i + 1i32;
    }
    a.*
}

pub fn main() -> i32 {
    rotate_escape(4i32)
}
"#;
    let rep = check_source("div_05_01_three_hop_loop", src);
    assert_has_error_code(&rep, 7302, "3-hop loop-carried pointer rotation E7302");
}

#[test]
fn snd_05_05_verified_fn_rejects_unproven_and_accepts_proven() {
    // 1. Unproven `asserts` in `verified fn` -> rejected with `E7504`.
    let bad_assert = r#"
verified fn check_pos(x: i32) -> i32 {
    asserts x > 0i32;
    x
}

pub fn main() -> i32 { 0i32 }
"#;
    let rep = check_source("snd_05_05_bad_assert", bad_assert);
    assert_has_error_code(&rep, 7504, "verified fn unproven asserts");

    // 2. Unproven `ensures` in `verified fn` -> rejected with `E7504`.
    let bad_ensures = r#"
verified fn check_ensures(x: i32) -> i32
where
    ensures x > 0i32,
{
    x
}

pub fn main() -> i32 { 0i32 }
"#;
    let rep = check_source("snd_05_05_bad_ensures", bad_ensures);
    assert_has_error_code(&rep, 7504, "verified fn unproven ensures");

    // 3. Unproven `decreases` in `verified fn` -> rejected with `E7504`.
    let bad_decreases = r#"
verified fn check_decreases(n: i32) -> i32
where
    decreases n,
{
    if n <= 0i32 { 0i32 } else { check_decreases(n) }
}

pub fn main() -> i32 { 0i32 }
"#;
    let rep = check_source("snd_05_05_bad_decreases", bad_decreases);
    assert_has_error_code(&rep, 7504, "verified fn unproven decreases");

    // 4. Unproven division in `verified fn` -> rejected with `E7503`.
    let bad_div = r#"
verified fn check_div(a: i32, b: i32) -> i32 {
    a / b
}

pub fn main() -> i32 { 0i32 }
"#;
    let rep = check_source("snd_05_05_bad_div", bad_div);
    assert_has_error_code(&rep, 7503, "verified fn unproven div-by-zero");

    // 5. Nonzero alone still permits signed MIN / -1 (issue 0058).
    let nonzero_only = r#"
verified fn nonzero_div(a: i32, b: i32) -> i32
where requires b != 0i32
{
    a / b
}
pub fn main() -> i32 { nonzero_div(42i32, 2i32) }
"#;
    let rep = check_source("snd_05_05_nonzero_only", nonzero_only);
    assert_has_error_code(&rep, 7503, "nonzero divisor can still overflow");

    // 6. Discharge both the division-by-zero and signed overflow obligations.
    let good_verified = r#"
verified fn safe_div(a: i32, b: i32) -> i32
where
    requires b != 0i32 and b != -1i32,
    ensures true,
{
    asserts 1i32 + 1i32 == 2i32;
    a / b
}

pub fn main() -> i32 {
    safe_div(42i32, 2i32)
}
"#;
    let rep = check_source("snd_05_05_good", good_verified);
    assert_eq!(
        rep.error_count, 0,
        "statically proven verified fn should pass: {:?}",
        rep.diagnostics
    );
    let out = build_and_run("snd_05_05_good_run", good_verified, OptimizationLevel::O0);
    assert_eq!(out.status.code(), Some(21));
}

#[test]
fn predicate_facts_follow_evaluation_order() {
    let template = r#"
fn change(p: *i32) -> bool { p.* = 1i32; true }
verified fn verify_input() -> i32 {
    var x = 0i32;
    BODY
    x
}
pub fn main() -> i32 { verify_input() }
"#;
    for (name, body) in [
        ("assume_call", "assumes change(x.ref);"),
        ("assert_call", "asserts change(x.ref);"),
        (
            "assert_write",
            "asserts (x == 0i32) and do { x = x + 1i32; true };",
        ),
        ("assert_mutate_first", "asserts do { x = 1i32; x == 1i32 };"),
        ("before_update", "asserts x == 1i32; x = 1i32;"),
        (
            "after_update",
            "asserts x == 0i32; x = 1i32; asserts x == 0i32;",
        ),
        ("false_or", "asserts (x == 1i32) or do { x = 1i32; false };"),
        (
            "stale_and",
            "asserts (x == 0i32) and do { x = 1i32; true }; asserts x == 0i32;",
        ),
        (
            "assume_write",
            "assumes (x == 0i32) and do { x = 1i32; true };",
        ),
        (
            "assume_pointer",
            "let p = x.ref; assumes do { p.* = 1i32; true };",
        ),
        (
            "nested_comparison",
            "if (x == 1i32) == (do { x = 1i32; true }) { } else { asserts false; }",
        ),
    ] {
        let report = check_source(name, &template.replace("BODY", body));
        assert_has_error_code(&report, 7504, name);
        if name.starts_with("assume") || name.starts_with("assert_") {
            assert!(
                report
                    .diagnostics
                    .iter()
                    .any(|d| d.contains("side-effect free")),
                "{:?}",
                report.diagnostics
            );
        }
    }
    let positive = r#"
use std.prelude.*;
fn one_byte(sl: Slice<u8>) -> i32 {
    assumes sl.len() == 1usize;
    sl.len().as(i32)
}
pure fn positive(x: i32) -> bool { x > 0i32 }
verified fn observe() -> i32 {
    var x = 0i32;
    asserts x == 0i32;
    x = x + 1i32;
    asserts x == 1i32;
    assumes positive(x);
    x
}
pub fn main() -> i32 {
    var bytes = Vec<u8>.new();
    bytes.push(42u8);
    observe() - one_byte(bytes.as_slice())
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        let output = build_and_run("predicate_program_point", positive, opt);
        assert_eq!(output.status.code(), Some(0), "{opt:?}");
    }
}

#[test]
fn quote_view_effect_tracks_the_carried_parameter_not_the_callee_ordinal() {
    let source = r#"
use std.mem.Allocator;
use std.prelude.*;

pub fn append_one(out: *Vec<u8, .A = A, .allocator = a>) -> !std.mem.AllocErr void
where
    A: Type, requires A :- Allocator, quote a: lift *A,
    outcomes modify(out, A.as(Allocator).alloc_state_view(a)) and kill(out.buffer())
        and read(.heap) and write(.heap) and kill(.heap) and system(),
{
    out.try_push(1u8)
}

pub fn forward(src: *Vec<u8, .A = A, .allocator = first>, dst: *Vec<u8, .A = A, .allocator = second>) -> !std.mem.AllocErr void
where
    A: Type, requires A :- Allocator, quote first: lift *A, quote second: lift *A,
    outcomes read(src) and modify(dst, A.as(Allocator).alloc_state_view(second))
        and kill(dst.buffer()) and read(.heap) and write(.heap) and kill(.heap) and system(),
{
    append_one(dst)
}
pub fn main() -> i32 { 0 }
"#;
    let ok = check_source("quote_effect", source);
    assert_eq!(ok.error_count, 0, "{:?}", ok.diagnostics);
    let wrong = source.replace("alloc_state_view(second)", "alloc_state_view(first)");
    let rejected = check_source("wrong_quote_effect", &wrong);
    assert_has_error_code(
        &rejected,
        7301,
        "write through a different runtime dependency",
    );
}

#[test]
fn copied_views_keep_their_source_but_not_the_temporary_holder() {
    let source = r#"
use std.prelude.*;

fn copy_first(v: *Vec<str>) -> ?str {
    v.get(0usize)
}

fn take_text(input: str) -> ?str {
    var values = Vec<str>.new();
    values.push(input);
    copy_first(values.ref)
}

pub fn main() -> i32 {
    let text = take_text("stable");
    if text.unwrap_or("") == "stable" { 0 } else { 1 }
}
"#;
    let ok = check_source("copied_text", source);
    assert_eq!(ok.error_count, 0, "{:?}", ok.diagnostics);
    let dangling = source.replace(
        "values.push(input);",
        "let s = String<>.from_str(input); values.push(s.as_str());",
    );
    let bad = check_source("copied_local_text", &dangling);
    assert_has_error_code(&bad, 7306, "copied view still refers to local storage");
}

#[test]
fn arithmetic_requirements_are_checked_after_comptime_substitution() {
    let source = r#"
pure comptime fn width(n: usize) -> usize { n + 1usize }

fn sized(comptime n: usize, comptime m: usize) -> i32
where requires n != 0usize and width(n) * 2usize == m
{
    1
}

pub fn main() -> i32 { sized(3usize, 8usize) }
"#;
    let ok = check_source("sized", source);
    assert_eq!(ok.error_count, 0, "{:?}", ok.diagnostics);
    let bad = check_source("wrong_size", &source.replace("8usize", "7usize"));
    assert_has_error_code(&bad, 2237, "deferred arithmetic requirement");
}

#[test]
fn reading_a_descriptor_field_does_not_read_its_allocator_witness() {
    let source = r#"
use std.prelude.*;
use std.mem.{Allocator, DefaultAllocator}

struct Descriptor
where
    .A: Type = DefaultAllocator,
    requires A :- Allocator,
    quote .allocator: lift *A = DefaultAllocator.default,
{
    first: usize,
    count: usize,
    capacity: usize,
}

impl Descriptor<.A = A, .allocator = alloc>
where
    A: Type,
    requires A :- Allocator,
    quote alloc: lift *A,
{
    fn limit(*self, comptime field: Symbol) -> usize
    where
        outcomes read(self),
    {
        self.capacity.*
    }
}

fn demo(ptr: *Descriptor) -> usize {
    ptr.limit(.capacity)
}

fn open_query(ptr: *Descriptor<.A = A, .allocator = alloc>) -> usize
where
    A :- Allocator,
    quote alloc: lift *A,
    outcomes read(ptr),
{
    ptr.limit(.capacity)
}
"#;
    let read = check_source("quoted_descriptor_read", source);
    assert_eq!(read.error_count, 0, "{:?}", read.diagnostics);
    let caller = source.replace("outcomes read(ptr)", "outcomes empty_effect()");
    let forwarded = check_source("quoted_descriptor_call", &caller);
    assert_has_error_code(
        &forwarded,
        7301,
        "the caller must allow the actual field read",
    );
    let denied = source.replace("outcomes read(self)", "outcomes empty_effect()");
    let empty = check_source("quoted_descriptor_empty", &denied);
    assert_has_error_code(&empty, 7301, "the actual field read still needs permission");
}

#[test]
fn atomic_load_has_a_read_only_memory_contract() {
    let source = r#"
use std.sync.atomics.{AtomicUsize, AtomicOrdering}
use std.prelude.*;

pub fn inspect(counter: *AtomicUsize) -> usize
where
    outcomes read(counter) and system(),
{
    counter.load(AtomicOrdering.acquire)
}
"#;
    let read = check_source("atomic_load_read", source);
    assert_eq!(read.error_count, 0, "{:?}", read.diagnostics);

    let store = source.replace(
        "counter.load(AtomicOrdering.acquire)",
        "counter.store(9usize, AtomicOrdering.release);\n    counter.load(AtomicOrdering.acquire)",
    );
    let write = check_source("atomic_load_write", &store);
    assert_has_error_code(&write, 7301, "a store cannot satisfy a read-only contract");
}

#[test]
fn loaded_pointer_relays_projected_kills_without_proving_separation() {
    let source = r#"
use std.prelude.*;

struct Store { values: Vec<u32> }
impl Store {
    pub fn append(*self)
    where outcomes modify(self) and kill(self.values.buffer()) and io_effect(),
    {
        self.values.push(42u32);
    }
}

struct Cursor where T {
    store: *Store,
    spare: ?*T,
}

impl Cursor<T> where T {
    fn relay(*self) {
        self.store.*.append();
    }

    fn check_bytes(*self, input: Slice<u8>) -> u8 {
        self.relay();
        input[0usize].*
    }
}
"#;
    let good = check_source("loaded_disjoint", source);
    assert_eq!(good.error_count, 0, "{:?}", good.diagnostics);
    let alias = source.replace("Slice<u8>) -> u8", "Slice<u32>) -> u32");
    let bad = check_source("loaded_alias", &alias);
    assert_has_error_code(
        &bad,
        7302,
        "a loaded storage path can alias the same element type",
    );
}

#[test]
fn allocation_depth_tracks_each_directory_field() {
    let source = r#"
use std.prelude.*;

struct Directory { tags: Vec<u32>, rows: Vec<Vec<u8>> }
impl Directory {
    pub fn append(*self)
    where
        outcomes modify(self) and kill(self.tags.storage_view(), self.rows.buffer()) and io_effect(),
    {
        self.tags.clear();
        self.rows.push(Vec<u8>.new());
    }
}

fn observe(dst: *Directory, src: Slice<u8>) -> u8 {
    dst.append();
    src[0usize].*
}
"#;
    let good = check_source("sibling_storage", source);
    assert_eq!(good.error_count, 0, "{:?}", good.diagnostics);

    let retired = source
        .replace("self.rows.buffer()", "self.rows.storage_view()")
        .replace("self.rows.push(Vec<u8>.new());", "self.rows.clear();");
    let bad = check_source("retired_rows", &retired);
    assert_has_error_code(&bad, 7302, "clearing rows destroys their inner allocations");

    let outer = source.replace("src: Slice<u8>) -> u8", "src: Slice<u32>) -> u32");
    let bad = check_source("retired_tags", &outer);
    assert_has_error_code(&bad, 7302, "the sibling tags themselves are retired");
}

#[test]
fn wrapped_kills_preserve_fields_and_all_match_arms() {
    let source = r#"
use std.prelude.*;

struct Directory { tags: Vec<u32>, rows: Vec<Vec<u8>>, keys: ?Vec<u64> }
impl Directory {
    spec fn published(*self) -> MemoryView {
        self.keys match {
            keys? => keys.buffer(),
            null => empty_view(),
        }
    }

    spec fn mutations(*self) -> MemoryView {
        union_view(self.rows.buffer(), self.tags.storage_view(), self.published())
    }

    pub fn append(*self)
    where outcomes modify(self) and kill(self.mutations()) and io_effect(),
    {
        self.tags.clear();
        self.rows.push(Vec<u8>.new());
    }
}

fn observe(dst: *Directory, src: Slice<u8>) -> u8 {
    dst.append();
    src[0usize].*
}
"#;
    let good = check_source("wrapped_kill", source);
    assert_eq!(good.error_count, 0, "{:?}", good.diagnostics);
    let retired = source
        .replace("self.rows.buffer()", "self.rows.storage_view()")
        .replace("self.rows.push(Vec<u8>.new());", "self.rows.clear();");
    let bad = check_source("wrapped_retire", &retired);
    assert_has_error_code(&bad, 7302, "wrapped storage_view retires elements");
    let other_arm = source.replace("null => empty_view()", "null => self.rows.storage_view()");
    let bad = check_source("wrapped_match", &other_arm);
    assert_has_error_code(&bad, 7302, "the null arm can retire the nested rows");
}

#[test]
fn allocation_union_preserves_distinct_owner_depths() {
    let source = r#"
use std.prelude.*;

struct Directory { prefix: String<>, entries: Vec<String<>> }
impl Directory {
    spec fn storage(*self) -> MemoryView {
        union_view(self.prefix.buffer(), self.entries.elements().buffer())
    }

    pub fn first(*self, choose_prefix: bool) -> &self.storage() str {
        if choose_prefix { self.prefix.as_str() } else { self.entries[0usize].as_str() }
    }

    pub fn grow(*self)
    where outcomes modify(self) and read(.heap) and write(.heap)
        and kill(self.entries.buffer()) and kill(.heap) and system()
    {
        self.entries.push(String<>.new());
    }
}

pub fn main() -> i32 {
    var d = Directory { prefix: String<>.from_str("held"), entries: Vec<String<>>.new() }
    d.entries.push(String<>.from_str("held"));
    let text = d.first(false);
    d.grow();
    if text == "held" { 0 } else { 1 }
}
"#;
    let good = check_source("mixed_grow", source);
    assert_eq!(good.error_count, 0, "{:?}", good.diagnostics);
    let clear = source
        .replace("self.entries.buffer()", "self.entries.storage_view()")
        .replace(
            "self.entries.push(String<>.new());",
            "self.entries.clear();",
        );
    let bad = check_source("mixed_clear", &clear);
    assert_has_error_code(&bad, 7302, "the nested strings were dropped");
    let direct = source
        .replace("d.first(false)", "d.first(true)")
        .replace("self.entries.buffer()", "self.prefix.buffer()")
        .replace(
            "self.entries.push(String<>.new());",
            "self.prefix.push_str(\"more\");",
        );
    let bad = check_source("mixed_prefix", &direct);
    assert_has_error_code(&bad, 7302, "the prefix is a direct allocation");

    for (grow_tag, retire_tag, qualifier) in [
        (
            "chain_grow",
            "chain_retire",
            "&self.entries.elements().buffer() &self.prefix.buffer()",
        ),
        (
            "group_grow",
            "group_retire",
            "&(self.prefix.buffer(), self.entries.elements().buffer())",
        ),
    ] {
        let good = check_source(grow_tag, &source.replace("&self.storage()", qualifier));
        assert_eq!(good.error_count, 0, "{:?}", good.diagnostics);
        let bad = check_source(retire_tag, &direct.replace("&self.storage()", qualifier));
        assert_has_error_code(&bad, 7302, "a nested arm cannot protect the direct arm");
    }

    // A spec method forwarding an inline pointer does not cross an
    // allocation boundary, even though its result is a typed pointer.
    let inline = direct
        .replace(
            "spec fn storage",
            "spec fn header(*self) -> *String<> = self.prefix;\n    spec fn storage",
        )
        .replace(
            "union_view(self.prefix.buffer(), self.entries.elements().buffer())",
            "self.header().buffer()",
        )
        .replace(
            "if choose_prefix { self.prefix.as_str() } else { self.entries[0usize].as_str() }",
            "self.prefix.as_str()",
        );
    let bad = check_source("inline_owner", &inline);
    assert_has_error_code(
        &bad,
        7302,
        "an inline pointer cannot grant nested provenance",
    );
}

#[test]
fn nested_allocations_survive_directory_growth_but_not_clear() {
    let source = r#"
use std.prelude.*;

struct Directory { entries: Vec<String<>> }
impl Directory {
    spec fn storage(*self) -> MemoryView = self.entries[0usize].buffer();

    pub fn first(*self) -> &self.storage() str {
        self.entries[0usize].as_str()
    }

    pub fn grow(*self)
    where outcomes modify(self) and read(.heap) and write(.heap)
        and kill(self.entries.buffer()) and kill(.heap) and system()
    {
        self.entries.push(String<>.new());
    }

    pub fn clear(*self)
    where outcomes modify(self) and read(.heap) and write(.heap)
        and kill(self.storage()) and kill(self.entries.buffer()) and kill(.heap) and system()
    {
        self.entries.clear();
    }
}

pub fn main() -> i32 {
    var d = Directory { entries: Vec<String<>>.new() }
    d.entries.push(String<>.from_str("held"));
    let text = d.first();
    d.grow();
    if text == "held" { 0 } else { 1 }
}
"#;
    let unindexed = source.replace(
        "self.entries[0usize].buffer()",
        "self.entries.elements().buffer()",
    );
    let good = check_source("nested_unindexed_grow", &unindexed);
    assert_eq!(good.error_count, 0, "{:?}", good.diagnostics);
    let bad = check_source(
        "nested_unindexed_clear",
        &unindexed.replace("d.grow();", "d.clear();"),
    );
    assert_has_error_code(&bad, 7302, "unindexed elements are retired by clear");
    let sibling = source
        .replace(
            "entries: Vec<String<>> }",
            "entries: Vec<String<>>, tags: Vec<u32> = Vec<u32>.new() }",
        )
        .replace(
            "kill(self.entries.buffer())",
            "kill(self.entries.buffer(), self.tags.storage_view())",
        )
        .replace(
            "self.entries.push(String<>.new());",
            "self.tags.clear(); self.entries.push(String<>.new());",
        );
    let good = check_source("nested_sibling", &sibling);
    assert_eq!(good.error_count, 0, "{:?}", good.diagnostics);
    let bad = check_source(
        "nested_sibling_retire",
        &sibling.replace("d.grow();", "d.clear();"),
    );
    assert_has_error_code(
        &bad,
        7302,
        "the nested allocation is still invalidated by clear",
    );

    let good = check_source("nested_grow", source);
    assert_eq!(good.error_count, 0, "{:?}", good.diagnostics);
    let bad = check_source("nested_clear", &source.replace("d.grow();", "d.clear();"));
    assert_has_error_code(&bad, 7302, "clear retires nested allocations");
    let bad = check_source(
        "directory_view",
        &source
            .replace("let text = d.first();", "let text = d.entries.as_slice();")
            .replace("text == \"held\"", "text.len() > 0usize"),
    );
    assert_has_error_code(&bad, 7302, "directory borrow does not survive growth");
}

#[test]
fn moved_element_carries_its_own_borrows_across_slot_reuse() {
    let source = r#"
use std.prelude.*;

fn extract(slots: *Vec<?T>) -> ?T where T {
    let value = slots[0usize].take();
    slots.clear();
    value
}

fn read(input: str) -> ?str {
    var slots = Vec<?str>.new();
    slots.push(input);
    extract(slots.ref)
}

pub fn main() -> i32 {
    if read("abc").unwrap() == "abc" { 0 } else { 1 }
}
"#;
    let good = check_source("transferred_element", source);
    assert_eq!(good.error_count, 0, "{:?}", good.diagnostics);
    let bad = check_source(
        "transferred_local",
        &source.replace(
            "slots.push(input);",
            "let local = String<>.from_str(input); slots.push(local.as_str());",
        ),
    );
    assert_has_error_code(&bad, 7306, "stored borrow survives the move");
}

#[test]
fn direct_request_payload_is_checked_with_its_concrete_shape() {
    let source = r#"
use builtin.emit_item;
fn keep(comptime T: Type, value: T) -> ?T {
    var result: ?T = null;
    do { emit_item(value)#; }# {
        emit_item(candidate) => { result = candidate; }
    };
    result
}
pub fn main() -> i32 {
    let n = 5i32;
    keep(i32, n).unwrap()
}
"#;
    let good = check_source("owned_request", source);
    assert_eq!(good.error_count, 0, "{:?}", good.diagnostics);
    let bad = check_source(
        "borrowed_request",
        &source.replace("keep(i32, n).unwrap()", "keep(*i32, n.ref).unwrap().*"),
    );
    assert_has_error_code(&bad, 7306, "borrowed request must not escape its arm");
}

#[test]
fn private_pointer_writes_distinguish_data_from_captures() {
    let source = r#"
struct Pair { p: *i32, value: i32 }
fn copy(dst: *Pair, src: *i32) {
    dst.value.* = src.*;
}
fn fill(dst: *Pair) {
    let local = 42i32;
    copy(dst, local.ref);
}
pub fn main() -> i32 {
    let n = 0i32;
    var out = Pair { p: n.ref, value: n }
    fill(out.ref);
    out.value
}
"#;
    let good = check_source("private_copy", source);
    assert_eq!(good.error_count, 0, "{:?}", good.diagnostics);
    let bad = check_source(
        "private_capture",
        &source.replace("dst.value.* = src.*", "dst.p.* = src"),
    );
    assert_has_error_code(&bad, 7306, "a stored stack pointer must still be rejected");
}

#[test]
fn reacquiring_a_guard_does_not_revive_prior_views() {
    let source = r#"
use std.sync.{Condvar, Mutex}
fn inspect(m: *Mutex<i32>, c: *Condvar) -> i32 {
    let guard = m.lock();
    let renewed = c.wait_while(guard, |x| false);
    renewed.as_ptr().*
}
pub fn main() -> i32 {
    let m = Mutex<i32>.new(42i32);
    let c = Condvar.new();
    inspect(m.ref, c.ref)
}
"#;
    let good = check_source("renewed_guard", source);
    assert_eq!(good.error_count, 0, "{:?}", good.diagnostics);
    let bad = check_source(
        "expired_guard_view",
        &source
            .replace("let renewed =", "let old = guard.as_ptr(); let renewed =")
            .replace("renewed.as_ptr().*", "old.*"),
    );
    assert_has_error_code(&bad, 7302, "sibling view must remain invalidated");
}

#[test]
fn empty_result_view_excludes_implicit_element_sources_only() {
    let detached = check_source(
        "detached_generic_input",
        r#"use std.prelude.*;
struct Reader where T { input: str }
impl Reader<T> where T {
    pub fn next(*self) -> &empty_view() ?T { null }
}
pub fn collect(comptime T: Type, input: str) -> &empty_view() Vec<T> {
    var reader = Reader<T> { input: input }
    var result = Vec<T>.new();
    while reader.ref.next() is item? do { result.push(item); }
    result
}
"#,
    );
    assert_eq!(detached.error_count, 0, "{:?}", detached.diagnostics);

    let retained = check_source(
        "retained_generic_input",
        "pub fn invalid(value: T) -> &empty_view() T where T { value }",
    );
    assert_has_error_code(
        &retained,
        7304,
        "a real input dependency must remain visible",
    );
}

#[test]
fn range_separation_keeps_forwarded_fields_and_witness_members_distinct() {
    let source = r#"pub struct Buffer { first: u8, second: u8 }
fn emit(data: Slice<u8>, out: *u8) -> usize
where requires separated(data, out)
{
    data.len()
}
pub fn forward(payload: Slice<u8>, out: *Buffer) -> usize
where requires separated(payload, out.first)
{
    emit(payload, out.first)
}
"#;
    let valid = check_source("forwarded_fields", source);
    assert_eq!(valid.error_count, 0, "{:?}", valid.diagnostics);
    let invalid = check_source(
        "different_fields",
        &source.replace("emit(payload, out.first)", "emit(payload, out.second)"),
    );
    assert_has_error_code(
        &invalid,
        7307,
        "separation must retain the selected projection",
    );
    let source = r#"pub trait Windows {
    spec fn left(*self) -> MemoryView;
    spec fn right(*self) -> MemoryView;
}
fn emit(data: Slice<u8>, out: *W) -> usize
where
    W :- Windows,
    requires separated(data, W.as(Windows).left(out)),
{
    data.len()
}
pub fn forward(payload: Slice<u8>, out: *W) -> usize
where
    W :- Windows,
    requires separated(payload, W.as(Windows).left(out)),
{
    emit(payload, out)
}
"#;
    let valid = check_source("forwarded_views", source);
    assert_eq!(valid.error_count, 0, "{:?}", valid.diagnostics);
    let invalid = check_source(
        "different_views",
        &source.replace(
            "separated(payload, W.as(Windows).left(out))",
            "separated(payload, W.as(Windows).right(out))",
        ),
    );
    assert_has_error_code(
        &invalid,
        7307,
        "separation must retain the selected projection",
    );
}

#[test]
fn range_separation_forwards_the_selected_concrete_override() {
    let source = r#"pub trait Windows {
    spec fn left(*self) -> MemoryView;
    spec fn right(*self) -> MemoryView;
}
pub struct Rows { a: u32, b: u32 }
impl Windows for Rows {
    spec fn left(*self) -> MemoryView { self.a }
    spec fn right(*self) -> MemoryView { self.b }
}
fn emit(data: Slice<u8>, out: *W) -> usize
where
    W :- Windows,
    requires separated(data, W.as(Windows).left(out)),
{
    data.len()
}
pub fn forward(payload: Slice<u8>, out: *Rows) -> usize
where
    requires separated(payload, Rows.as(Windows).left(out)),
{
    emit(payload, out)
}
"#;
    let valid = check_source("concrete_projection", source);
    assert_eq!(valid.error_count, 0, "{:?}", valid.diagnostics);
    let invalid = check_source(
        "sibling_projection",
        &source.replace("Rows.as(Windows).left(out)", "Rows.as(Windows).right(out)"),
    );
    assert_has_error_code(
        &invalid,
        7307,
        "the sibling override cannot establish the selected region",
    );
}

#[test]
fn delegated_trait_effects_compare_only_the_bound_arguments() {
    let source = r#"pub trait Sink {
    spec fn usage(*self) -> MemoryEffect;
    fn put(*self, byte: u8) -> void
    where outcomes Self.as(Sink).usage(self);

    fn forward(*self, other: *Self, byte: u8) -> void
    where outcomes Self.as(Sink).usage(self)
    {
        self.put(byte);
    }
}
"#;
    let valid = check_source("effect_delegate", source);
    assert_eq!(valid.error_count, 0, "{:?}", valid.diagnostics);
    let invalid = check_source(
        "effect_wrong_receiver",
        &source.replace("self.put", "other.put"),
    );
    assert_has_error_code(
        &invalid,
        7308,
        "an unrelated receiver cannot reuse the caller's delegated effect",
    );
}

#[test]
fn delegated_trait_effects_preserve_unrelated_reads() {
    let source = r#"pub trait Sink {
    spec fn usage(*self) -> MemoryEffect;
    fn put(*self, ptr: *u8) -> void
    where outcomes Self.as(Sink).usage(self) and read(ptr);

    fn forward(*self, ptr: *u8) -> void
    where outcomes Self.as(Sink).usage(self) and read(ptr)
    {
        self.put(ptr);
    }
}
"#;
    let valid = check_source("effect_with_read", source);
    assert_eq!(valid.error_count, 0, "{:?}", valid.diagnostics);
    let invalid = check_source(
        "effect_missing_read",
        &source.replace(" and read(ptr)\n", "\n"),
    );
    assert_has_error_code(
        &invalid,
        7308,
        "the callee's independent read still needs a declared outcome",
    );
}

#[test]
fn delegated_trait_effects_relocate_runtime_clause_arguments() {
    let source = r#"use std.mem.{Allocator, DefaultAllocator, alloc_effect}

pub trait Sink {
    fn put(value: u8) -> void
    where
        .A: Type = DefaultAllocator,
        requires A :- Allocator,
        quote .allocator: lift *A = DefaultAllocator.default,
        outcomes alloc_effect(allocator);
}

pub fn write_byte(value: u8) -> void
where
    T :- Sink,
    outcomes heap_effect(),
{
    T.as(Sink).put(value);
}
"#;
    let implicit = check_source("effect_trait_allocator_default", source);
    assert_eq!(implicit.error_count, 0, "{:?}", implicit.diagnostics);
    let custom = source
        .replace(
            "T :- Sink,",
            "T :- Sink, A :- Allocator, quote alloc: lift *A,",
        )
        .replace("put(value);", "put<.A = A, .allocator = alloc>(value);");
    let invalid = check_source("effect_trait_allocator_unbound", &custom);
    assert_has_error_code(
        &invalid,
        7301,
        "a non-default allocator still needs its own state effect",
    );
    let valid = check_source(
        "effect_trait_allocator_bound",
        &custom.replace("outcomes heap_effect()", "outcomes alloc_effect(alloc)"),
    );
    assert_eq!(valid.error_count, 0, "{:?}", valid.diagnostics);
}

#[test]
fn delegated_trait_effects_relocate_quotes_after_interface_parameters() {
    let source = r#"pub trait Emit where format: Symbol, Element: Type {
    fn put(value: Element) -> void
    where
        use std.mem.alloc_params,
        outcomes std.mem.alloc_effect(allocator);
}

pub trait Encode {
    fn encode(value: u8) -> void
    where
        use std.mem.alloc_binding,
        outcomes heap_effect();
}

impl Encode for T where T :- Emit<.binary, u8> {
    fn encode(value: u8) -> void
    where use std.mem.alloc_binding
    {
        T.as(Emit<.binary, u8>).put(value);
    }
}
"#;
    let implicit = check_source("effect_split_default", source);
    assert_eq!(implicit.error_count, 0, "{:?}", implicit.diagnostics);

    let custom = source.replace(".put(value);", ".put<.A = A, .allocator = alloc>(value);");
    let invalid = check_source("effect_split_unbound", &custom);
    assert_has_error_code(
        &invalid,
        7308,
        "an explicit allocator's state still requires permission",
    );
    let bound = check_source(
        "effect_split_bound",
        &custom.replace(
            "outcomes heap_effect()",
            "outcomes std.mem.alloc_effect(alloc)",
        ),
    );
    assert_eq!(bound.error_count, 0, "{:?}", bound.diagnostics);
}

#[test]
fn delegated_trait_effects_follow_another_trait_bound() {
    let source = r#"pub trait Sink {
    spec fn usage(*self) -> MemoryEffect {
        modify(self) and io_effect()
    }
    fn put(*self, byte: u8) -> void
    where outcomes Self.as(Sink).usage(self);
}

pub trait Emit {
    fn emit(*self, out: *W) -> void
    where
        W :- Sink,
        outcomes read(self) and modify(out) and W.as(Sink).usage(out);
}

pub trait Encode {
    fn encode(*self, out: *W, other: *W, flags: u32) -> void
    where
        W :- Sink,
        outcomes read(self) and modify(out, other) and W.as(Sink).usage(out);
}

impl Encode for T where T :- Emit {
    fn encode(*self, out: *W, other: *W, flags: u32) -> void
    where
        W :- Sink,
        outcomes read(self) and modify(out, other) and W.as(Sink).usage(out),
    {
        self.as(Emit).emit(out);
    }
}
"#;
    let ok = check_source("bound_direct", source);
    assert_eq!(ok.error_count, 0, "{:?}", ok.diagnostics);
    let inherited = check_source(
        "bound_inherited",
        &source.replace(
            "        outcomes read(self) and modify(out, other) and W.as(Sink).usage(out),\n",
            "",
        ),
    );
    assert_eq!(inherited.error_count, 0, "{:?}", inherited.diagnostics);
    for (name, input) in [
        (
            "sibling",
            source.replace("self.as(Emit).emit(out)", "self.as(Emit).emit(other)"),
        ),
        (
            "extra_system",
            source.replacen("usage(out);", "usage(out) and system();", 1),
        ),
        (
            "extra_read",
            source.replace("read(self) and modify(out, other)", "modify(out, other)"),
        ),
    ] {
        let result = check_source(name, &input);
        assert!(
            result
                .diagnostics
                .iter()
                .any(|d| d.contains("E7301") || d.contains("E7308")),
            "{name}: {:?}",
            result.diagnostics
        );
    }
}

#[test]
fn spec_replay_preserves_mixed_quote_provenance_across_calls() {
    let source = r#"
use std.prelude.*;

const increment: u32 = 9u32;

-- Dynamic quotes have expression slots. The global between them only
-- contributes an identity. Routing them by raw ordinal mixes up the slots.
spec fn copy_effects() -> MemoryEffect
where
    quote source: lift *u32,
    quote offset: lift *u32,
    quote target: lift *u32,
{
    read(source, offset) and modify(target)
}

spec fn forward_copy() -> MemoryEffect
where
    quote output: lift *u32,
    quote input: lift *u32,
{
    copy_effects<input, increment.ref, output>()
}

fn copy_into(dst: *u32, src: *u32)
where
    outcomes forward_copy<dst, src>(),
{
    dst.* = src.* +% increment;
}

"#;
    let valid = check_source("spec_mix_ok", source);
    assert_eq!(valid.error_count, 0, "{:?}", valid.diagnostics);
    let invalid = check_source(
        "spec_mix_write_input",
        &source.replace("dst.* = src.* +% increment;", "src.* = 1u32;"),
    );
    assert_has_error_code(&invalid, 7301, "the source quote must stay read-only");
}

#[test]
fn explicit_payload_reach_preserves_projected_owner_provenance() {
    let extract = r#"pub fn take(value: ?T) -> &value'reach T where T {
    value match {
        x? => x,
        null => std.panic.panic("absent"),
    }
}"#;
    let caller = r#"struct Item {
    message: String,
    sibling: String,
}

struct Scratch { entries: Vec<str> }

fn sink(scratch: Scratch, out: *String)
where
    requires separated(scratch'reach, out),
    requires separated(scratch.entries.buffer(), out),
{}

struct Input { notes: Vec<Item> }

fn render(src: *Input, out: *String)
where
    requires separated(src, out),
    requires separated(.constant, out),
    requires out.ghost.mutability == .writable,
    requires separated(src.notes.buffer(), out),
    requires separated(src.notes.elements().message.buffer(), out),
{
    let item = take(src.notes.get_ref(0usize));
    var entries = Vec<str>.new();
    entries.push(item.message.as_str());
    sink(Scratch { entries: entries }, out);
}
"#;
    let source = format!("use std.prelude.*;\n{extract}\n{caller}");
    let carried = check_source("carried_projection", &source);
    assert_eq!(carried.error_count, 0, "{:?}", carried.diagnostics);
    let sibling = check_source(
        "sibling_projection",
        &source.replace(".message.buffer()", ".sibling.buffer()"),
    );
    assert_has_error_code(&sibling, 7307, "a sibling buffer is not the input");
    let distinct = r#"pub fn take(value: ?T) -> &value'reach U where T, U {
    std.panic.panic("no conversion")
}"#;
    let caller = caller.replace("take(src.", "take<*Item, *Item>(src.");
    let independent = format!("use std.prelude.*;\n{distinct}\n{caller}");
    let unrelated = check_source("independent_payload", &independent);
    assert_has_error_code(
        &unrelated,
        7307,
        "different formal payload types must not alias by substitution",
    );
    let read = r#"pub fn read() -> u32 {
    var input = Vec<u32>.new();
    input.push(21u32);
    let ptr = take(input.get_ref(0usize));
    input.push(26u32);
    ptr.*
}"#;
    let source = format!("use std.prelude.*;\n{extract}\n{read}");
    let stale = check_source("stale_payload", &source);
    assert_has_error_code(&stale, 7302, "moving a pointer retains the owner epoch");
    let copied = check_source(
        "copied_payload",
        &source.replace("get_ref(", "get(").replace("ptr.*", "ptr"),
    );
    assert_eq!(copied.error_count, 0, "{:?}", copied.diagnostics);
}
