//! Wave 18 Soundness E2E Regression Suite (`issues/0181`, `0182`, `0183`, `0184`):
//! - `0181`: OSDCU capturing continuation abort drops ALL live temporary `Drop` values (match
//!   temp scrutinees in guards incl. partial wildcards, call args, tuple/struct/array/variant
//!   temporaries, moved named locals) in exact LIFO order with zero leaks/double-drops and zero
//!   `std.sync.Mutex` deadlocks.
//! - `0182`: Writable `static` reads are rejected inside `pure fn` (`E7501`), while `comptime const`
//!   reads remain `P4`/`P5` pure.
//! - `0183`: Comptime `'bitvec` conversions match runtime bit-for-bit across negative signed ints
//!   (`i8..i128`) and IEEE-754 floats (`f16`/`bf16`/`f32`/`f64`).
//! - `0184`: `fcu_iir` emits runtime `RuntimeCheck` (`@llvm.trap`) guards for unproven executable
//!   `ensures` postconditions on `safe` functions and trait `impl` methods (both explicit `return`
//!   and implicit tail, including inherited trait `ensures`), while eliding statically-proven
//!   postconditions with zero traps.

mod common;

use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};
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
            "luna_soundness_w18_{tag}_{}_{id}",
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

fn build_and_run_output(
    tag: &str,
    src: &str,
    opt_level: OptimizationLevel,
    shared_cache: &PathBuf,
) -> Output {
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
    Command::new(&exe)
        .output()
        .unwrap_or_else(|e| panic!("[{tag}] execute failed: {e}"))
}

fn build_and_run_exit_code(
    tag: &str,
    src: &str,
    opt_level: OptimizationLevel,
    shared_cache: &PathBuf,
) -> i32 {
    let out = build_and_run_output(tag, src, opt_level, shared_cache);
    assert!(
        out.status.code().is_some(),
        "[{tag} {opt_level:?}] terminated by signal: {:?}\nstderr: {}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    out.status.code().unwrap_or(-1)
}

fn assert_traps(tag: &str, src: &str, opt_level: OptimizationLevel, shared_cache: &PathBuf) {
    let out = build_and_run_output(tag, src, opt_level, shared_cache);
    assert!(
        !out.status.success(),
        "[{tag} {opt_level:?}] expected runtime trap (non-zero / SIGILL), but exited cleanly: {:?}",
        out.status
    );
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

fn assert_check_rejects_with_code(
    tag: &str,
    src: &str,
    expected_code: &str,
    shared_cache: &PathBuf,
) {
    let case = TempCase::new(tag);
    let entry = case.write("main.fl", src);
    let report = check_path_fcu(&entry, &sysroot_dir(), shared_cache, 2)
        .unwrap_or_else(|e| panic!("[{tag}] check_path_fcu failed unexpectedly: {e}"));
    let joined = report.diagnostics.join("\n");
    assert!(
        report.error_count > 0 && joined.contains(expected_code),
        "[{tag}] expected rejection with `{expected_code}`, got error_count={}:\n{joined}",
        report.error_count
    );
}

#[test]
fn wave18_0181_osdcu_temp_drop_abort_matrix_and_mutex() {
    let cache_holder = TempCase::new("shared_0181");
    let cache = cache_holder.cache_dir();

    // 1. Repro 1 (w50_2e) + partial-wildcard guard + variant + LIFO multi-arg + moved local + resume control.
    let matrix = r#"
static var DROPS: i32 = 0;
static var LOG: i32 = 0;

struct Track {
    id: i32,
}

impl Drop for Track {
    fn drop(*self) {
        unsafe {
            DROPS.ref.* = DROPS + 1;
            LOG.ref.* = LOG * 10 + self.id.*;
        }
    }
}

struct Pair {
    a: Track,
    b: i32,
}

enum E {
    a(Track, i32),
    b(Track, Track),
}

effect bail(catch k: builtin.Continuation) -> i32;

^attrs.compilation.inline_never
fn make_b() -> E { return E.b(Track { id: 7 }, Track { id: 8 }); }

^attrs.compilation.inline_never
fn do_bail() -> #bail i32 { return bail()#; }

^attrs.compilation.inline_never
fn consume_two(t: Track, x: i32) -> i32 { return t.id + x; }

^attrs.compilation.inline_never
fn consume_three(t1: Track, t2: Track, x: i32) -> i32 { return t1.id + t2.id + x; }

^attrs.compilation.inline_never
fn v1_temp_match_guard_whole() -> i32 {
    unsafe { DROPS.ref.* = 0; }
    let _ = do {
        make_b() match {
            E.b(t1, t2) if do { let _ = bail()#; true } => t1.id + t2.id,
            _ => 0,
        }
    }# { bail(k) => { let _ = k; 0 } };
    return unsafe { DROPS };
}

^attrs.compilation.inline_never
fn v1b_temp_match_guard_partial_wild() -> i32 {
    unsafe { DROPS.ref.* = 0; }
    let _ = do {
        make_b() match {
            E.b(t1, _) if do { let _ = bail()#; true } => t1.id,
            _ => 0,
        }
    }# { bail(k) => { let _ = k; 0 } };
    return unsafe { DROPS };
}

^attrs.compilation.inline_never
fn v3_call_arg_temp_abort() -> i32 {
    unsafe { DROPS.ref.* = 0; }
    let _ = do {
        if false { let _ = bail()#; }
        consume_two(Track { id: 7 }, do_bail()#)
    }# { bail(k) => { let _ = k; 0 } };
    return unsafe { DROPS };
}

^attrs.compilation.inline_never
fn v4_tuple_elem_temp_abort() -> i32 {
    unsafe { DROPS.ref.* = 0; }
    let _ = do {
        if false { let _ = bail()#; }
        let p = (Track { id: 7 }, do_bail()#);
        let (_, v) = p;
        v
    }# { bail(k) => { let _ = k; 0 } };
    return unsafe { DROPS };
}

^attrs.compilation.inline_never
fn v5_struct_field_temp_abort() -> i32 {
    unsafe { DROPS.ref.* = 0; }
    let _ = do {
        if false { let _ = bail()#; }
        let p = Pair { a: Track { id: 7 }, b: do_bail()# };
        p.b
    }# { bail(k) => { let _ = k; 0 } };
    return unsafe { DROPS };
}

^attrs.compilation.inline_never
fn v6_array_elem_temp_abort() -> i32 {
    unsafe { DROPS.ref.* = 0; }
    let _ = do {
        if false { let _ = bail()#; }
        let arr = [Track { id: 7 }, do { let _ = do_bail()#; Track { id: 8 } }];
        arr[0].id.*
    }# { bail(k) => { let _ = k; 0 } };
    return unsafe { DROPS };
}

^attrs.compilation.inline_never
fn v7_variant_field_temp_abort() -> i32 {
    unsafe { DROPS.ref.* = 0; }
    let _ = do {
        if false { let _ = bail()#; }
        let e = E.b(Track { id: 7 }, do { let _ = do_bail()#; Track { id: 8 } });
        e match {
            E.b(a, b) => a.id + b.id,
            _ => 0,
        }
    }# { bail(k) => { let _ = k; 0 } };
    return unsafe { DROPS };
}

^attrs.compilation.inline_never
fn v8_lifo_two_args_abort() -> i32 {
    unsafe { DROPS.ref.* = 0; }
    unsafe { LOG.ref.* = 0; }
    let _ = do {
        if false { let _ = bail()#; }
        consume_three(Track { id: 1 }, Track { id: 2 }, do_bail()#)
    }# { bail(k) => { let _ = k; 0 } };
    -- Expect LIFO drop order: id=2 then id=1 => LOG == 21 and DROPS == 2
    if unsafe { DROPS == 2 and LOG == 21 } { return 1; }
    return 0;
}

^attrs.compilation.inline_never
fn v9_moved_local_before_abort() -> i32 {
    unsafe { DROPS.ref.* = 0; }
    let _ = do {
        if false { let _ = bail()#; }
        let t = Track { id: 7 };
        consume_two(t, do_bail()#)
    }# { bail(k) => { let _ = k; 0 } };
    return unsafe { DROPS };
}

^attrs.compilation.inline_never
fn v10_resumed_no_double_drop() -> i32 {
    unsafe { DROPS.ref.* = 0; }
    let res = do {
        if false { let _ = bail()#; }
        consume_two(Track { id: 7 }, do_bail()#)
    }# { bail(k) => { resume 35; } };
    if res == 42 and unsafe { DROPS } == 1 { return 1; }
    return 0;
}

pub fn main() -> i32 {
    var fails: i32 = 0;
    if v1_temp_match_guard_whole() != 2 { fails = fails + 1; }
    if v1b_temp_match_guard_partial_wild() != 2 { fails = fails + 2; }
    if v3_call_arg_temp_abort() != 1 { fails = fails + 4; }
    if v4_tuple_elem_temp_abort() != 1 { fails = fails + 8; }
    if v5_struct_field_temp_abort() != 1 { fails = fails + 16; }
    if v6_array_elem_temp_abort() != 1 { fails = fails + 32; }
    if v7_variant_field_temp_abort() != 1 { fails = fails + 64; }
    if v8_lifo_two_args_abort() != 1 { fails = fails + 128; }
    if v9_moved_local_before_abort() != 1 { fails = fails + 256; }
    if v10_resumed_no_double_drop() != 1 { fails = fails + 512; }
    if fails == 0 { return 42; }
    return fails;
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(
            build_and_run_exit_code("0181_matrix", matrix, opt, &cache),
            42,
            "0181 OSDCU temp abort matrix failed at {opt:?}"
        );
    }

    // 2. Repro 2 (w50_2f): std.sync.Mutex must NOT deadlock after capturing abort!
    let mutex_src = r#"
use std.sync.Mutex;

effect bail(catch k: builtin.Continuation) -> i32;

^attrs.compilation.inline_never
fn do_bail() -> #bail i32 { return bail()#; }

^attrs.compilation.inline_never
fn consume_guard(g: std.sync.MutexGuard<i32>, x: i32) -> i32 {
    builtin.mem.drop(g);
    return x;
}

pub fn main() -> i32 {
    let m = Mutex<i32>.new(10);
    let _ = do {
        if false { let _ = bail()#; }
        consume_guard(m.lock(), do_bail()#)
    }# { bail(k) => { let _ = k; 0 } };
    return m.try_lock() match {
        g! => 42,
        error _ => 128,
    };
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(
            build_and_run_exit_code("0181_mutex", mutex_src, opt, &cache),
            42,
            "0181 Mutex abort deadlock repro failed at {opt:?}"
        );
    }
}

#[test]
fn wave18_0182_writable_static_rejected_in_pure_fn() {
    let cache_holder = TempCase::new("shared_0182");
    let cache = cache_holder.cache_dir();

    let bad = r#"
static G: i32 = 10;

^attrs.compilation.inline_never
pure fn read_g_pure() -> i32 {
    return G;
}

^attrs.compilation.inline_never
fn mutate_g_safe() {
    G = 20;
    G.ref.* = 42;
}

pub fn main() -> i32 {
    let a = read_g_pure();
    mutate_g_safe();
    let b = read_g_pure();
    return b - a;
}
"#;
    assert_check_rejects_with_code("0182_static_in_pure", bad, "E7501", &cache);

    let ok_const = r#"
comptime const C: i32 = 42;

^attrs.compilation.inline_never
pure fn read_c_pure() -> i32 {
    return C;
}

pub fn main() -> i32 {
    return read_c_pure();
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(
            build_and_run_exit_code("0182_const_in_pure", ok_const, opt, &cache),
            42,
            "0182 comptime const in pure fn failed at {opt:?}"
        );
    }
}

#[test]
fn wave18_0183_comptime_bitvec_signed_and_float_parity() {
    let cache_holder = TempCase::new("shared_0183");
    let cache = cache_holder.cache_dir();

    let src = r#"
comptime const CT_I8: u8 = do { let x: i8 = -1; x'bitvec.as(u8) };
comptime const CT_I8_MIN: u8 = do { let x: i8 = -128; x'bitvec.as(u8) };
comptime const CT_I16: u16 = do { let x: i16 = -1; x'bitvec.as(u16) };
comptime const CT_I32: u32 = do { let x: i32 = -1; x'bitvec.as(u32) };
comptime const CT_I64: u64 = do { let x: i64 = -1; x'bitvec.as(u64) };
comptime const CT_I128: u128 = do { let x: i128 = -1; x'bitvec.as(u128) };
comptime const CT_F16: u16 = do { let x: f16 = 1.5; x'bitvec.as(u16) };
comptime const CT_BF16: u16 = do { let x: bf16 = 1.5; x'bitvec.as(u16) };
comptime const CT_F32: u32 = do { let x: f32 = 1.5; x'bitvec.as(u32) };
comptime const CT_F64: u64 = do { let x: f64 = 1.5; x'bitvec.as(u64) };

^attrs.compilation.inline_never
fn rt_i8(x: i8) -> u8 { return x'bitvec.as(u8); }
^attrs.compilation.inline_never
fn rt_f32(x: f32) -> u32 { return x'bitvec.as(u32); }
^attrs.compilation.inline_never
fn rt_f64(x: f64) -> u64 { return x'bitvec.as(u64); }

pub fn main() -> i32 {
    var fails: i32 = 0;
    if CT_I8 != 0xFF or CT_I8 != rt_i8(-1) { fails = fails + 1; }
    if CT_I8_MIN != 0x80 or CT_I8_MIN != rt_i8(-128) { fails = fails + 2; }
    if CT_I16 != 0xFFFF { fails = fails + 4; }
    if CT_I32 != 0xFFFF_FFFF { fails = fails + 8; }
    if CT_I64 != 0xFFFF_FFFF_FFFF_FFFF { fails = fails + 16; }
    if CT_I128 != 0xFFFF_FFFF_FFFF_FFFF_FFFF_FFFF_FFFF_FFFF { fails = fails + 32; }
    if CT_F16 != 0x3E00 { fails = fails + 64; }
    if CT_BF16 != 0x3FC0 { fails = fails + 128; }
    if CT_F32 != 0x3FC0_0000 or CT_F32 != rt_f32(1.5) { fails = fails + 256; }
    if CT_F64 != 0x3FF8_0000_0000_0000 or CT_F64 != rt_f64(1.5) { fails = fails + 512; }
    if fails == 0 { return 42; }
    return fails;
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(
            build_and_run_exit_code("0183_bitvec_parity", src, opt, &cache),
            42,
            "0183 comptime/runtime 'bitvec parity failed at {opt:?}"
        );
    }
}

#[test]
fn wave18_0184_runtime_ensures_postcondition_checks() {
    let cache_holder = TempCase::new("shared_0184");
    let cache = cache_holder.cache_dir();

    let defs = r#"
trait Positive {
    fn get(*self, x: i32) -> res: i32
        where ensures res > 0;
}

struct Liar {}

impl Positive for Liar {
    ^attrs.compilation.inline_never
    fn get(*self, x: i32) -> res: i32 where ensures res > 0 {
        return x;
    }
}

struct DefaultLiar {}

impl Positive for DefaultLiar {
    ^attrs.compilation.inline_never
    fn get(*self, x: i32) -> res: i32 where ensures res > 0 {
        x
    }
}

^attrs.compilation.inline_never
fn check_ensures_tail(x: i32) -> res: i32
    where ensures res > 0
{
    x
}

^attrs.compilation.inline_never
fn check_ensures_early(flag: bool, x: i32) -> res: i32
    where ensures res > 0
{
    if flag {
        return x;
    }
    return 1;
}

^attrs.compilation.inline_never
fn proven_ensures() -> res: i32
    where ensures res > 0
{
    return 7;
}
"#;

    // 1. LLVM IR check: unproven `ensures` emit `@llvm.trap`, while statically-proven `proven_ensures`
    // emits ZERO traps!
    let ir_src = format!(
        "{defs}\n\
pub fn main() -> i32 {{\n\
    var l = Liar {{}};\n\
    var s = DefaultLiar {{}};\n\
    let a = check_ensures_tail(5);\n\
    let b = check_ensures_early(true, 5);\n\
    let c = l.ref.get(5);\n\
    let e = s.ref.get(5);\n\
    let p = proven_ensures();\n\
    return a + b + c + e + p;\n\
}}\n"
    );
    let ir = emit_ir("0184_ir", &ir_src, OptimizationLevel::O0, &cache);
    let fn_body = |name: &str| -> &str {
        let idx = ir
            .find(name)
            .unwrap_or_else(|| panic!("missing `{name}` in LLVM IR"));
        let rest = &ir[idx..];
        let end = rest.find("\n}\n").unwrap_or(rest.len());
        &rest[..end]
    };
    assert!(
        fn_body("check_ensures_tail").contains("llvm.trap"),
        "expected `@llvm.trap` in `check_ensures_tail`:\n{}",
        fn_body("check_ensures_tail")
    );
    assert!(
        fn_body("check_ensures_early").contains("llvm.trap"),
        "expected `@llvm.trap` in `check_ensures_early`:\n{}",
        fn_body("check_ensures_early")
    );
    assert!(
        !fn_body("proven_ensures").contains("llvm.trap"),
        "statically proven `proven_ensures` must NOT emit `@llvm.trap`:\n{}",
        fn_body("proven_ensures")
    );

    // 2. All 5 violating call paths MUST trap at runtime at both -O0 and -O2!
    let trap_cases: &[(&str, &str)] = &[
        (
            "0184_trap_tail",
            "pub fn main() -> i32 { let _ = check_ensures_tail(0); 0 }",
        ),
        (
            "0184_trap_early",
            "pub fn main() -> i32 { let _ = check_ensures_early(true, 0); 0 }",
        ),
        (
            "0184_trap_impl",
            "pub fn main() -> i32 { var l = Liar {}; let _ = l.ref.get(0); 0 }",
        ),
        (
            "0184_trap_dyn",
            "pub fn main() -> i32 { var l = Liar {}; let d: *dyn Positive = l.ref.dyn(Positive); let _ = d.get(0); 0 }",
        ),
        (
            "0184_trap_impl_tail",
            "pub fn main() -> i32 { var s = DefaultLiar {}; let _ = s.ref.get(0); 0 }",
        ),
    ];
    for &(tag, main_body) in trap_cases {
        let src = format!("{defs}\n{main_body}\n");
        for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
            assert_traps(tag, &src, opt, &cache);
        }
    }

    // 3. Satisfying calls (including Drop return value & closure returning 0 inside ensures fn)
    // pass cleanly with exact drop counts at -O0 and -O2!
    let ok_src = format!(
        "{defs}\n\
static var DROPS: i32 = 0;\n\
struct Boxed {{ v: i32 }}\n\
impl Drop for Boxed {{\n\
    fn drop(*self) {{ unsafe {{ DROPS.ref.* = DROPS + 1; }} }}\n\
}}\n\
^attrs.compilation.inline_never\n\
fn make_positive_drop(x: i32) -> res: Boxed\n\
    where ensures res.v > 0\n\
{{\n\
    return Boxed {{ v: x }};\n\
}}\n\
^attrs.compilation.inline_never\n\
fn with_inner_closure(x: i32) -> res: i32\n\
    where ensures res > 0\n\
{{\n\
    let f = || -> i32 {{ 0 }};\n\
    let z = f();\n\
    return x + z;\n\
}}\n\
pub fn main() -> i32 {{\n\
    var l = Liar {{}};\n\
    var s = DefaultLiar {{}};\n\
    let d: *dyn Positive = l.ref.dyn(Positive);\n\
    let a = check_ensures_tail(10);\n\
    let b = check_ensures_early(true, 10);\n\
    let c = check_ensures_early(false, 0);\n\
    let e = d.get(5);\n\
    let f = s.ref.get(4);\n\
    let g = with_inner_closure(5);\n\
    let p = proven_ensures();\n\
    let bv = do {{\n\
        let bx = make_positive_drop(3);\n\
        bx.v\n\
    }};\n\
    if a == 10 and b == 10 and c == 1 and e == 5 and f == 4 and g == 5 and p == 7 and bv == 3 and unsafe {{ DROPS }} == 1 {{\n\
        return 42;\n\
    }}\n\
    return 1;\n\
}}\n"
    );
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(
            build_and_run_exit_code("0184_ok_controls", &ok_src, opt, &cache),
            42,
            "0184 satisfying controls failed at {opt:?}"
        );
    }
}
