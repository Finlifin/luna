//! End-to-end regression tests for Round 4 soundness fixes:
//! - Issue 0052: Optional-wrapped `.as(...)` safe pointer forgery (`(?usize).as(?*i32)`,
//!   `(??usize).as(??*i32)`, `(?*A).as(?*B)`, `(?*f32).as(?*u32)`) and `BitVec` narrowing
//!   `.as(...)` enforcement per `docs/program-synthesis/bitvec-algebra.md`.
//! - Issue 0053: Safe `undefined` rejection for `let`, bare value positions, `const`/comptime,
//!   `Drop`/`Linear` types, and uninitialized variable reads (including partial-branch init),
//!   while preserving safe definite-assignment `var x: Pod = undefined;` at O0 and O2.
//! - Issue 0055: CMTT quote `break`/`continue` isolation (clean `E2212` instead of ICE panic),
//!   single-hole rule counting both explicit `~<...>` and implicit `quote fn` calls (`E2401`),
//!   and sealing runtime stage escapes (`let`/`var`/`Any`/call arg/return -> `E2268`).
//! - Issue 0056: Indirect call path (`|x: Any| -> Any`, `|x| x`, `fn(Any) -> Any`, higher-order
//!   `fn apply(f: fn(Any) -> Any, ...)`) cannot bypass Issue 0039 to transmute types, forge
//!   pointers, skip `Drop`, or erase `Linear` obligations.

mod common;

use common::{TempDir, shared_cache_dir};
use std::fs;
use std::path::PathBuf;
use std::process::Command;

use fcu_iir::{LtoMode, OptimizationLevel};
use luna::fcu_driver::{FcuBuildOptions, build_path_fcu, check_path_fcu};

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

fn check_source(name: &str, src: &str) -> (usize, String) {
    let dir = temp_case_dir(name);
    let src_path = dir.join("main.fl");
    fs::write(&src_path, src).expect("write source");
    let report = check_path_fcu(&src_path, &sysroot_dir(), shared_cache_dir(), 2)
        .expect("check_path_fcu should not panic");
    (report.error_count, report.diagnostics.join("\n"))
}

fn assert_check_rejects(name: &str, src: &str, expected_substrings: &[&str]) {
    let (err_count, diags) = check_source(name, src);
    assert!(
        err_count > 0,
        "case `{name}` was expected to be rejected at check stage, but succeeded!\nsource:\n{src}"
    );
    for forbidden in ["TermId(", "DeclId(", "Primitive(", "Rigid {"] {
        assert!(
            !diags.contains(forbidden),
            "case `{name}` diagnostic leaked internal representation `{forbidden}`:\n{diags}"
        );
    }
    for sub in expected_substrings {
        assert!(
            diags.contains(sub),
            "case `{name}` diagnostics missing `{sub}`:\n{diags}"
        );
    }
}

fn build_and_run_opt(name: &str, src: &str, opt: OptimizationLevel) -> i32 {
    let tag = match opt {
        OptimizationLevel::O0 => "o0",
        OptimizationLevel::O2 => "o2",
        _ => "ox",
    };
    let dir = temp_case_dir(&format!("{name}_{tag}"));
    let src_path = dir.join("main.fl");
    let bin_path = dir.join("app_bin");
    fs::write(&src_path, src).expect("write source");
    let opts = FcuBuildOptions {
        opt_level: opt,
        lto_mode: LtoMode::None,
        jobs: 2,
        ..FcuBuildOptions::default()
    };
    let _report = build_path_fcu(
        &src_path,
        &sysroot_dir(),
        shared_cache_dir(),
        &bin_path,
        opts,
    )
    .unwrap_or_else(|e| panic!("case `{name}` ({tag}) failed to build: {e}"));
    let out = Command::new(&bin_path)
        .output()
        .unwrap_or_else(|e| panic!("failed to run `{name}` ({tag}): {e}"));
    out.status.code().unwrap_or(-1)
}

// =============================================================================
// Issue 0052: Optional-wrapped `.as(...)` pointer forgery + BitVec narrowing
// =============================================================================

#[test]
fn issue_0052_optional_wrapped_pointer_as_cast_requires_unsafe() {
    // 1. `(?usize).as(?*i32)` in safe code must fail with E2263.
    assert_check_rejects(
        "i52_opt_usize_to_opt_ptr",
        r#"
pub fn main() -> i32 {
    let a: ?usize = 0x1000usize;
    let p: ?*i32 = a.as(?*i32);
    if p is q? do { q.* } else { 0i32 }
}
"#,
        &["E2263", "unsafe"],
    );

    // 2. `(??usize).as(??*i32)` doubly-nested optional bypass must fail with E2263.
    assert_check_rejects(
        "i52_double_opt_usize_to_ptr",
        r#"
pub fn main() -> i32 {
    let a: ??usize = 0x1000usize;
    let p: ??*i32 = a.as(??*i32);
    if p is _? do { 1i32 } else { 0i32 }
}
"#,
        &["E2263", "unsafe"],
    );

    // 3. `(?*i32).as(?*u64)` heterogeneous pointer transmute must fail with E2263.
    assert_check_rejects(
        "i52_opt_ptr_a_to_opt_ptr_b",
        r#"
pub fn main() -> i32 {
    var x: i32 = 42i32;
    let p: ?*i32 = x.ref;
    let q: ?*u64 = p.as(?*u64);
    if q is r? do { r.*.as(i32) } else { 0i32 }
}
"#,
        &["E2263", "unsafe"],
    );

    // 4. `(?*f32).as(?*u32)` float-to-int pointer aliasing must fail with E2263.
    assert_check_rejects(
        "i52_opt_ptr_f32_to_u32",
        r#"
pub fn main() -> i32 {
    var f: f32 = 1.5f32;
    let p: ?*f32 = f.ref;
    let q: ?*u32 = p.as(?*u32);
    if q is r? do { r.*.as(i32) } else { 0i32 }
}
"#,
        &["E2263", "unsafe"],
    );

    // 5. `(?*i32).as(?usize)` pointer-to-int via optional must also require unsafe (E2263).
    assert_check_rejects(
        "i52_opt_ptr_to_opt_usize",
        r#"
pub fn main() -> i32 {
    var x: i32 = 7i32;
    let p: ?*i32 = x.ref;
    let addr: ?usize = p.as(?usize);
    if addr is a? do { a.as(i32) } else { 0i32 }
}
"#,
        &["E2263", "unsafe"],
    );
}

#[test]
fn issue_0052_bitvec_narrowing_and_mismatched_signed_casts_rejected() {
    // 1. `BitVec<8>.as(BitVec<4>)` narrowing must be rejected with E2269.
    assert_check_rejects(
        "i52_bv8_to_bv4",
        r#"
pub fn main() -> i32 {
    let x: u8 = 0xABu8;
    let bv8: BitVec<8> = x'bitvec;
    let bv4: BitVec<4> = bv8.as(BitVec<4>);
    bv4.as(u8).as(i32)
}
"#,
        &["E2269"],
    );

    // 2. `BitVec<16>.as(u8)` narrowing to unsigned int must be rejected with E2269.
    assert_check_rejects(
        "i52_bv16_to_u8",
        r#"
pub fn main() -> i32 {
    let x: u16 = 0x1234u16;
    let bv16: BitVec<16> = x'bitvec;
    let y: u8 = bv16.as(u8);
    y.as(i32)
}
"#,
        &["E2269"],
    );

    // 3. `u32.as(BitVec<8>)` narrowing unsigned int to BitVec must be rejected with E2269.
    assert_check_rejects(
        "i52_u32_to_bv8",
        r#"
pub fn main() -> i32 {
    let x: u32 = 0x12345678u32;
    let bv8: BitVec<8> = x.as(BitVec<8>);
    bv8.as(u8).as(i32)
}
"#,
        &["E2269"],
    );

    // 4. `BitVec<16>.as(i32)` mismatched signed width must be rejected with E2269.
    assert_check_rejects(
        "i52_bv16_to_i32",
        r#"
pub fn main() -> i32 {
    let x: u16 = 7u16;
    let bv16: BitVec<16> = x'bitvec;
    bv16.as(i32)
}
"#,
        &["E2269"],
    );

    // 5. `i16.as(BitVec<32>)` mismatched signed-to-BitVec width must be rejected with E2269.
    assert_check_rejects(
        "i52_i16_to_bv32",
        r#"
pub fn main() -> i32 {
    let x: i16 = -1i16;
    let bv32: BitVec<32> = x.as(BitVec<32>);
    bv32.as(i32)
}
"#,
        &["E2269"],
    );
}

#[test]
fn issue_0052_valid_bitvec_widening_and_unsafe_opt_ptr_casts_o0_o2() {
    let src = r#"
pub fn main() -> i32 {
    -- Valid lossless BitVec widening & exact-width signed/float reinterpretations
    let b8: BitVec<8> = (42u8).as(BitVec<8>);
    let b16: BitVec<16> = b8.as(BitVec<16>);
    let u: u32 = b16.as(u32);

    let s32: BitVec<32> = (-10i32).as(BitVec<32>);
    let back: i32 = s32.as(i32);

    -- Valid unsafe optional pointer roundtrip
    var cell: i32 = 10i32;
    let p: ?*i32 = cell.ref;
    let read_back: i32 = unsafe {
        let addr: ?usize = p.as(?usize);
        let p2: ?*i32 = addr.as(?*i32);
        if p2 is q? do { q.* } else { 0i32 }
    };

    -- 42 + (-10) + 10 = 42
    u.as(i32) + back + read_back
}
"#;
    assert_eq!(
        build_and_run_opt("i52_valid_casts", src, OptimizationLevel::O0),
        42
    );
    assert_eq!(
        build_and_run_opt("i52_valid_casts", src, OptimizationLevel::O2),
        42
    );
}

// =============================================================================
// Issue 0053: Safe `undefined` forgery & uninitialized read prevention
// =============================================================================

#[test]
fn issue_0053_undefined_rejected_in_let_const_bare_drop_linear_and_uninit_read() {
    // 1. `let p: *i32 = undefined;` immutable binding rejected (E2263).
    assert_check_rejects(
        "i53_let_ptr_undef",
        r#"
pub fn main() -> i32 {
    let p: *i32 = undefined;
    p.*
}
"#,
        &["E2263"],
    );

    // 2. `let b: Boxed = undefined;` Drop struct in `let` rejected (E2263).
    assert_check_rejects(
        "i53_let_drop_undef",
        r#"
struct Boxed { v: i32 }
impl Drop for Boxed { fn drop(*self) {} }

pub fn main() -> i32 {
    let b: Boxed = undefined;
    b.v
}
"#,
        &["E2263"],
    );

    // 3. `var b: Boxed = undefined;` Drop struct in `var` rejected (E2269, avoids uninit Drop UB).
    assert_check_rejects(
        "i53_var_drop_undef",
        r#"
struct Boxed { v: i32 }
impl Drop for Boxed { fn drop(*self) {} }

pub fn main() -> i32 {
    var b: Boxed = undefined;
    b = Boxed { v: 1i32 };
    b.v
}
"#,
        &["E2269", "Drop"],
    );

    // 4. `var v: Vec<i32> = undefined; v.push(42i32);` stdlib Drop container rejected (E2269).
    assert_check_rejects(
        "i53_var_vec_undef",
        r#"
use std.prelude.*;

pub fn main() -> i32 {
    var v: Vec<i32> = undefined;
    v.push(42i32);
    0i32
}
"#,
        &["E2269"],
    );

    // 5. `var s: Secret = undefined;` Linear struct rejected (E2269).
    assert_check_rejects(
        "i53_var_linear_undef",
        r#"
struct Secret { v: i32 }
impl Linear for Secret {}

pub fn main() -> i32 {
    var s: Secret = undefined;
    s = Secret { v: 7i32 };
    let Secret { v } = s;
    v
}
"#,
        &["E2269", "Linear"],
    );

    // 6. `const X: i32 = undefined;` rejected at comptime/const (E2503).
    assert_check_rejects(
        "i53_const_undef",
        r#"
const X: i32 = undefined;

pub fn main() -> i32 {
    X
}
"#,
        &["E2503"],
    );

    // 7. Bare expression `return undefined;` in safe code rejected (E2263).
    assert_check_rejects(
        "i53_return_undef",
        r#"
fn forge() -> *i32 {
    return undefined;
}

pub fn main() -> i32 {
    let p = forge();
    p.*
}
"#,
        &["E2263"],
    );

    // 8. Reading uninitialized `var p: *i32 = undefined;` before assignment rejected (E2269).
    assert_check_rejects(
        "i53_read_uninit_var",
        r#"
pub fn main() -> i32 {
    var p: *i32 = undefined;
    p.*
}
"#,
        &["E2269", "uninitialized"],
    );

    // 9. Partial-branch initialization (`if cond { x = 1; }` without `else`) rejected (E2269).
    assert_check_rejects(
        "i53_partial_branch_uninit",
        r#"
fn f(cond: bool) -> i32 {
    var x: i32 = undefined;
    if cond {
        x = 1i32;
    }
    x
}

pub fn main() -> i32 {
    f(true)
}
"#,
        &["E2269", "uninitialized"],
    );

    // 10. Self-referential initialization `x = x + 1` reads uninitialized `x` first (E2269).
    assert_check_rejects(
        "i53_self_assign_uninit",
        r#"
pub fn main() -> i32 {
    var x: i32 = undefined;
    x = x + 1i32;
    x
}
"#,
        &["E2269", "uninitialized"],
    );
}

#[test]
fn issue_0053_safe_definite_assignment_undefined_o0_o2() {
    let src = r#"
fn choose(cond: bool) -> i32 {
    var x: i32 = undefined;
    if cond {
        x = 30i32;
    } else {
        x = 10i32;
    }
    var y: i32 = undefined;
    y = 12i32;
    x + y
}

pub fn main() -> i32 {
    choose(true)
}
"#;
    assert_eq!(
        build_and_run_opt("i53_definite_assign", src, OptimizationLevel::O0),
        42
    );
    assert_eq!(
        build_and_run_opt("i53_definite_assign", src, OptimizationLevel::O2),
        42
    );
}

// =============================================================================
// Issue 0055: CMTT quote `break` ICE, single-hole `quote fn`, stage escape
// =============================================================================

#[test]
fn issue_0055_quote_rogue_break_reports_diagnostic_without_ice() {
    // Repro A: `'(do { break; 1 })` must emit a clean diagnostic (E2212) instead of panicking.
    assert_check_rejects(
        "i55_quote_rogue_break",
        r#"
pure comptime fn rogue_break() -> < |- i32 > {
    '(do { break; 1i32 })
}

pub fn main() -> i32 {
    var x: i32 = 0i32;
    while x < 1i32 {
        const c = rogue_break();
        x = ~<c>;
    }
    x
}
"#,
        &["E2212", "break"],
    );
}

#[test]
fn issue_0055_single_hole_rule_counts_implicit_quote_fn_calls() {
    // Repro B1: two implicit `quote fn` calls inside one quote -> E2401.
    assert_check_rejects(
        "i55_two_implicit_quote_fns",
        r#"
quote fn q1() -> i32 { 20i32 }
quote fn q2() -> i32 { 22i32 }

pure comptime fn two_implicit() -> < |- i32 > {
    '(q1() + q2())
}

pub fn main() -> i32 {
    const c = two_implicit();
    ~<c>
}
"#,
        &["E2401", "at most one"],
    );

    // Repro B2: one implicit `quote fn` + one explicit `~<x>` -> E2401.
    assert_check_rejects(
        "i55_implicit_then_explicit_hole",
        r#"
quote fn q1() -> i32 { 20i32 }

pure comptime fn mixed_holes(x: < |- i32 >) -> < |- i32 > {
    '(q1() + ~<x>)
}

pub fn main() -> i32 {
    const c = mixed_holes('(22i32));
    ~<c>
}
"#,
        &["E2401", "at most one"],
    );

    // Repro B3: one explicit `~<x>` + one implicit `quote fn` -> E2401.
    assert_check_rejects(
        "i55_explicit_then_implicit_hole",
        r#"
quote fn q1() -> i32 { 20i32 }

pure comptime fn mixed_holes_rev(x: < |- i32 >) -> < |- i32 > {
    '(~<x> + q1())
}

pub fn main() -> i32 {
    const c = mixed_holes_rev('(22i32));
    ~<c>
}
"#,
        &["E2401", "at most one"],
    );
}

#[test]
fn issue_0055_runtime_code_value_stage_escapes_rejected() {
    // Repro C1: `let q: < |- i32 > = '(42);` in runtime function -> E2268.
    assert_check_rejects(
        "i55_runtime_let_code",
        r#"
pub fn main() -> i32 {
    let q: < |- i32 > = '(42i32);
    0i32
}
"#,
        &["E2268"],
    );

    // Repro C2: `let q: Any = get_code();` in runtime function -> E2268.
    assert_check_rejects(
        "i55_runtime_let_any_code",
        r#"
pure comptime fn get_code() -> < |- i32 > { '(42i32) }

fn leak_any() -> Any {
    let q: Any = get_code();
    q
}

pub fn main() -> i32 {
    let _x: Any = leak_any();
    0i32
}
"#,
        &["E2268"],
    );

    // Repro C3: `var q: Any = get_code();` in runtime function -> E2268.
    assert_check_rejects(
        "i55_runtime_var_any_code",
        r#"
pure comptime fn get_code() -> < |- i32 > { '(42i32) }

pub fn main() -> i32 {
    var q: Any = get_code();
    0i32
}
"#,
        &["E2268"],
    );

    // Repro C4: passing code value to runtime `Any` parameter `hold(get_code())` -> E2268.
    assert_check_rejects(
        "i55_runtime_call_arg_code",
        r#"
pure comptime fn get_code() -> < |- i32 > { '(42i32) }

fn hold(x: Any) -> i32 { 0i32 }

pub fn main() -> i32 {
    hold(get_code())
}
"#,
        &["E2268"],
    );

    // Repro C5: returning code value directly from runtime `-> Any` function -> E2268.
    assert_check_rejects(
        "i55_runtime_return_any_code",
        r#"
pure comptime fn get_code() -> < |- i32 > { '(42i32) }

fn leak_direct() -> Any {
    get_code()
}

pub fn main() -> i32 {
    let _x: Any = leak_direct();
    0i32
}
"#,
        &["E2268"],
    );
}

#[test]
fn issue_0055_single_hole_quote_fn_positive_o0_o2() {
    let src = r#"
quote fn q1() -> i32 { 20i32 }

pure comptime fn one_implicit() -> < |- i32 > {
    '(q1() + 22i32)
}

pub fn main() -> i32 {
    const c = one_implicit();
    ~<c>
}
"#;
    assert_eq!(
        build_and_run_opt("i55_single_hole_pos", src, OptimizationLevel::O0),
        42
    );
    assert_eq!(
        build_and_run_opt("i55_single_hole_pos", src, OptimizationLevel::O2),
        42
    );
}

// =============================================================================
// Issue 0056: Indirect call path (`|x: Any| -> Any` & `fn(Any) -> Any`) bypass
// =============================================================================

#[test]
fn issue_0056_indirect_any_closure_and_fnptr_transmute_rejected() {
    // 1. Closure `|x: Any| -> Any { x }` forging `*i32` from `usize` -> E2268.
    assert_check_rejects(
        "i56_closure_any_forge_ptr",
        r#"
pub fn main() -> i32 {
    let f = |x: Any| -> Any { x };
    let p: *i32 = f(0x1234usize);
    p.*
}
"#,
        &["E2268"],
    );

    // 2. Unannotated closure `|x| x` forging `*i32` from `usize` -> E2268.
    assert_check_rejects(
        "i56_unannotated_closure_forge_ptr",
        r#"
pub fn main() -> i32 {
    let f = |x| x;
    let p: *i32 = f(0x1234usize);
    p.*
}
"#,
        &["E2268"],
    );

    // 3. Function pointer decay `let f: fn(Any) -> Any = pass_any;` -> E2268.
    assert_check_rejects(
        "i56_fnptr_any_transmute",
        r#"
fn pass_any(x: Any) -> Any { x }

pub fn main() -> i32 {
    let f: fn(Any) -> Any = pass_any;
    let p: *i32 = f(0x1234usize);
    p.*
}
"#,
        &["E2268"],
    );

    // 4. Higher-order runtime function `fn apply(f: fn(Any) -> Any, ...)` -> E2268.
    assert_check_rejects(
        "i56_higher_order_fnptr_any",
        r#"
fn apply(f: fn(Any) -> Any, x: usize) -> *i32 {
    f(x)
}

pub fn main() -> i32 {
    0i32
}
"#,
        &["E2268"],
    );

    // 5. Closure struct punning `A { usize } -> B { *i32 }` -> E2268.
    assert_check_rejects(
        "i56_closure_any_struct_pun",
        r#"
struct A { x: usize }
struct B { p: *i32 }

pub fn main() -> i32 {
    let f = |x: Any| -> Any { x };
    let b: B = f(A { x: 0x1234usize });
    b.p.*
}
"#,
        &["E2268"],
    );

    // 6. Closure skipping `Drop` via `Any` -> E2268.
    assert_check_rejects(
        "i56_closure_any_skip_drop",
        r#"
struct Bomb { p: *i32 }
impl Drop for Bomb { fn drop(*self) { self.p.* = 1i32; } }

pub fn main() -> i32 {
    var dropped: i32 = 0i32;
    let f = |x: Any| -> Any { x };
    let _raw: usize = f(Bomb { p: dropped.ref });
    dropped
}
"#,
        &["E2268"],
    );

    // 7. Closure erasing `Linear` via `Any` -> E2268.
    assert_check_rejects(
        "i56_closure_any_linear_erase",
        r#"
struct Tok { v: i32 }
impl Linear for Tok {}

pub fn main() -> i32 {
    let f = |x: Any| -> Any { x };
    let n: i32 = f(Tok { v: 42i32 });
    n
}
"#,
        &["E2268"],
    );
}

#[test]
fn issue_0056_concrete_closure_and_fnptr_positive_o0_o2() {
    let src = r#"
fn add_ten(x: i32) -> i32 { x + 10i32 }

fn apply(f: fn(i32) -> i32, x: i32) -> i32 {
    f(x)
}

pub fn main() -> i32 {
    let fp: fn(i32) -> i32 = add_ten;
    let cl = |x: i32| -> i32 { x + 2i32 };
    apply(fp, cl(30i32))
}
"#;
    assert_eq!(
        build_and_run_opt("i56_concrete_closure_fnptr", src, OptimizationLevel::O0),
        42
    );
    assert_eq!(
        build_and_run_opt("i56_concrete_closure_fnptr", src, OptimizationLevel::O2),
        42
    );
}

#[test]
fn issue_0291_const_and_runtime_primitive_casts_agree() {
    let src = r#"
const LOW: u8 = 300u32.as(u8);
const WIDE: u64 = (-1i8).as(u64);
const SIGNED: i8 = 255u8.as(i8);
const SINGLE: i32 = (42.9f32).as(i32);
const DOUBLE: i32 = (-42.9f64).as(i32);
const FLAG: i32 = true.as(i32);
const SCALAR: u32 = 'A'.as(u32);
const HIGH: i8 = (500.0f64).as(i8);

fn compare(n: u32, s: i8, b: u8, x: f32, y: f64, flag: bool, ch: char, high: f64) -> i32 {
    return 1i32 while LOW != 44u8 or LOW != n.as(u8);
    return 2i32 while WIDE != 0xffffffffffffffffu64 or WIDE != s.as(u64);
    return 3i32 while SIGNED != -1i8 or SIGNED != b.as(i8);
    return 4i32 while SINGLE != 42i32 or SINGLE != x.as(i32);
    return 5i32 while DOUBLE != -42i32 or DOUBLE != y.as(i32);
    return 6i32 while FLAG != 1i32 or FLAG != flag.as(i32);
    return 7i32 while SCALAR != 65u32 or SCALAR != ch.as(u32);
    return 8i32 while HIGH != 127i8 or HIGH != high.as(i8);
    0i32
}

fn main() -> i32 {
    compare(300u32, -1i8, 255u8, 42.9f32, -42.9f64, true, 'A', 500.0f64)
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(build_and_run_opt("primitive_casts", src, opt), 0, "{opt:?}");
    }
}

#[test]
fn signed_comptime_div_rem_require_representable_quotient() {
    for (ty, max) in [
        ("i8", i8::MAX as i128),
        ("i16", i16::MAX as i128),
        ("i32", i32::MAX as i128),
        ("i64", i64::MAX as i128),
        ("i128", i128::MAX),
        ("isize", isize::MAX as i128),
    ] {
        let src = format!(
            "const BAD: {ty} = (-{max}{ty} - 1{ty}) % -1{ty};\nfn main() -> i32 {{ BAD.as(i32) }}"
        );
        assert_check_rejects(ty, &src, &["E2503", "integer overflow"]);
    }
    assert_check_rejects(
        "narrow_div_overflow",
        "const BAD: i8 = (-127i8 - 1i8) / -1i8; fn main() -> i32 { BAD.as(i32) }",
        &["E2503", "integer overflow"],
    );
    let source = r#"
const MINIMUM: i8 = -127i8 - 1i8;
const NEAR: i8 = -127i8 % -1i8;
const EDGE: i8 = MINIMUM % 3i8;
const QUOT: i8 = MINIMUM / 3i8;
const WRAPPED: i8 = MINIMUM /% -1i8;
fn main() -> i32 {
    if NEAR != 0i8 or EDGE != -2i8 or QUOT != -42i8 or WRAPPED != MINIMUM { return 1i32; }
    0i32
}
"#;
    assert_eq!(
        build_and_run_opt("signed_div_rem_controls", source, OptimizationLevel::O0),
        0
    );
}

#[test]
fn hot_pointer_arithmetic_checks_the_compilation_target() {
    let dir = temp_case_dir("hot_pointer_arithmetic");
    let path = dir.join("main.fl");
    fs::write(
        &path,
        r#"
pure comptime fn advance() -> usize {
    var n = 4294967000usize;
    var i = 0i64;
    while i < 512i64 {
        n = n + 1usize;
        i = i + 1i64;
    }
    n
}
const END: usize = advance();
fn main() -> i32 { END.as(i32) }
"#,
    )
    .unwrap();
    for (triple, overflow) in [
        ("x86_64-unknown-linux-gnu", false),
        ("wasm32-unknown-unknown", true),
    ] {
        let target = fcu::FcuTargetSpec::from_triple(triple);
        let report = luna::fcu_driver::check_path_fcu_for_target(
            &path,
            &sysroot_dir(),
            shared_cache_dir(),
            2,
            Some(&target),
        )
        .unwrap();
        let diagnostics = report.diagnostics.join("\n");
        if overflow {
            assert!(
                report.error_count > 0
                    && diagnostics.contains("E2503")
                    && diagnostics.contains("integer overflow"),
                "{diagnostics}"
            );
        } else {
            assert_eq!(report.error_count, 0, "{diagnostics}");
        }
    }
}

#[test]
fn issue_0314_nested_float_equality_observes_nan_and_signed_zero() {
    let src = r#"
pure comptime fn optional_eq(x: f64) -> bool {
    let value: ?f64 = x;
    value == value
}

pure comptime fn tuple_eq(x: f32) -> bool {
    let pair = (1i32, x);
    pair == pair
}

pure comptime fn zero_eq(x: f64, y: f64) -> bool {
    let a: ?f64 = x;
    let b: ?f64 = y;
    (a, 1i32) == (b, 1i32)
}

const OPT: bool = optional_eq(0.0f64 / 0.0f64);
const TUP: bool = tuple_eq(0.0f32 / 0.0f32);
const ZERO: bool = zero_eq(0.0f64, -0.0f64);

fn check(x: f64) -> i32 {
    let value: ?f64 = x;
    return 1i32 while OPT;
    return 2i32 while TUP;
    return 3i32 while value == value;
    return 4i32 while not ZERO;
    0i32
}

fn main() -> i32 { check(0.0f64 / 0.0f64) }
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(build_and_run_opt("nested_float_eq", src, opt), 0, "{opt:?}");
    }
}

#[test]
fn issue_0313_machine_float_casts_round_once() {
    let src = r#"
const MID: f32 = (1.0f64 + 1.0f64 / 16777216.0f64).as(f32);
const HIGH: f32 = ((0x47effffff0000000u64'bitvec).as(f64)).as(f32);
const WIDE: f64 = 0.1f32.as(f64);
const NEG_ZERO: f32 = (-0.0f64).as(f32);
const INF: f64 = (1.0f32 / 0.0f32).as(f64);
const NAN: f32 = (0.0f64 / 0.0f64).as(f32);

^attrs.compilation.inline_never
fn check(x: f64, high: f64, y: f32) -> i32 {
    return 1i32 while MID != 1.0f32 or MID != x.as(f32);
    return 2i32 while HIGH != high.as(f32);
    return 3i32 while WIDE != y.as(f64);
    return 4i32 while 1.0f32 / NEG_ZERO > 0.0f32;
    return 5i32 while INF != 1.0f64 / 0.0f64;
    return 6i32 while NAN == NAN;
    0i32
}

fn main() -> i32 {
    check(1.0f64 + 1.0f64 / 16777216.0f64, (0x47effffff0000000u64'bitvec).as(f64), 0.1f32)
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(build_and_run_opt("float_cast", src, opt), 0, "{opt:?}");
    }
}

#[test]
fn issue_0323_optional_propagation_requires_optional_types() {
    let source = r#"
pub fn pair(x: ?i32) -> Tuple<i32, bool> {
    let n = x?;
    (n, true)
}
pub fn scalar(n: i32) -> ?i32 { n? }
pub fn generic(x: ?i32, fallback: T) -> T where T {
    let _ = x?;
    fallback
}
pub fn closure() {
    let f = |n: ?i32| -> Tuple<i32, bool> {
        let v = n?;
        (v, true)
    };
}
"#;
    let (errors, diagnostics) = check_source("optional_types", source);
    assert_eq!(errors, 4, "{diagnostics}");
    assert_eq!(diagnostics.matches("[E2241]").count(), 4, "{diagnostics}");
    assert_eq!(
        diagnostics
            .lines()
            .filter(|line| line.starts_with("[E2241]") && line.contains("non-optional type"))
            .count(),
        3,
        "{diagnostics}"
    );
    assert!(
        diagnostics.contains("requires an optional operand"),
        "{diagnostics}"
    );
}

#[test]
fn issue_0323_optional_propagation_preserves_payload_and_absence() {
    let src = r#"
fn constrained(n: T) -> T
where T, requires T == ?i32
{
    let _ = n?;
    n
}

fn carry(n: ?T) -> ?T where T {
    let v = n?;
    v
}

fn pair(n: ?i32) -> ?Tuple<i32, bool> {
    let v = n?;
    (v, true)
}

fn main() -> i32 {
    let empty: ?i32 = null;
    let some: ?i32 = 42i32;
    return 1i32 while pair(carry(constrained(empty))) != null;
    pair(carry(constrained(some))) match {
        (v, true)? => v,
        _ => 2i32,
    }
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(build_and_run_opt("optional_payload", src, opt), 42);
    }
}

#[test]
fn issue_0331_read_modify_write_requires_initialized_storage() {
    let src = r#"
use std.collections.Slice;

struct Bag { item: i32 }
impl Bag {
    fn index_mut(*self, i: usize) -> *i32 { self.item }
}
struct Holder { bag: Bag }

pub fn compound(flag: bool) {
    var count: i32 = undefined;
    if flag { count = 0i32; }
    count += 1i32;
}
pub fn pointer_index() {
    var array: *Array<i32, 2> = undefined;
    array[0usize] = 1i32;
}
pub fn receiver() {
    var bag: Bag = undefined;
    bag[0usize] = 1i32;
}
pub fn slice() {
    var items: Slice<i32> = undefined;
    items[0usize] = 1i32;
}
pub fn nested() {
    var holder: Holder = undefined;
    holder.bag[0usize] = 1i32;
}
pub fn bits() {
    var bits: BitVec<8> = undefined;
    bits[0..4] = 1;
}
pub fn projected() {
    var ptr: *Bag = undefined;
    ptr.item = 1i32;
}
"#;
    let (errors, diagnostics) = check_source("assign_read", src);
    let vars = ["count", "array", "bag", "items", "holder", "bits", "ptr"];
    assert_eq!(errors, vars.len(), "{diagnostics}");
    for name in vars {
        assert!(
            diagnostics.contains(&format!(
                "[E2269] Error: use of uninitialized variable `{name}`"
            )),
            "{diagnostics}"
        );
    }
}

#[test]
fn issue_0331_whole_writes_initialize_before_later_updates() {
    let src = r#"
struct Bag { item: i32 }
impl Bag {
    fn index_mut(*self, i: usize) -> *i32 { self.item }
}
fn run(flag: bool) -> i32 {
    var count: i32 = undefined;
    if flag { count = 2i32; } else { count = 5i32; }
    count += 1i32;
    var bag: Bag = undefined;
    bag = Bag { item: 0i32 };
    bag[0usize] = count;
    var arr: Array<i32, 2> = [1, 2];
    var p: *Array<i32, 2> = undefined;
    p = arr.ref;
    p[0usize] += bag.item;
    arr[0usize].*
}
fn main() -> i32 { run(true) + run(false) }
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(build_and_run_opt("assign_defined", src, opt), 11);
    }
}

#[test]
fn generator_resolves_dependent_payload_types_before_checking_quotes() {
    let source = r#"use std.prelude.*;

enum Message { empty, pair(i32, i32) }

fn sum(m: *Message) -> i32 {
    const variant = Message.variant(.pair) match {
        v? => v,
        null => meta.compilation.err("missing variant"),
    }
    const code: < src: *Message |- i32 > = do {
        const fields = variant.fields();
        var acc: < src: *Message |- i32 > = '(0i32);
        inline for i in 0..fields.len() {
            const field = fields.get(i) match {
                f? => f,
                null => meta.compilation.err("missing field"),
            }
            let prev: < src: *Message |- i32 > = acc;
            acc = '(~[src = src]<prev> + (field.ptr(src) match {
                p? => p.*,
                null => 0i32,
            }));
        }
        acc
    }
    ~[src = m]<code>
}

pub fn main() -> i32 {
    let a = Message.empty;
    let b = Message.pair(4i32, 9i32);
    sum(a.ref) + sum(b.ref)
}
"#;
    for level in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(build_and_run_opt("payload_fragment", source, level), 13);
    }
    assert_check_rejects(
        "non_optional_fragment",
        &source.replace("field.ptr(src) match", "0i32 match"),
        &["E2236"],
    );
}

#[test]
fn generator_selects_open_fragment_at_specialization() {
    let source = r#"use std.prelude.*;

pub fn select(comptime flag: bool, n: u32) -> u32 {
    const code: < x: u32 |- u32 > = do {
        if flag { '(x + 1u32) } else { '(x + 2u32) }
    }
    ~[x = n]<code>
}

pub fn main() -> i32 {
    (select(true, 1u32) * 10u32 + select(false, 1u32)).as(i32)
}
"#;
    for level in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(build_and_run_opt("open_fragment", source, level), 23);
    }
    assert_check_rejects(
        "wrong_fragment_type",
        &source.replace("'(x + 2u32)", "'(false)"),
        &["E2202"],
    );
}

#[test]
fn generator_match_keeps_previous_local_handles_and_rejects_runtime_inputs() {
    let source = r#"use std.prelude.*;

fn select(comptime flag: bool, n: u32) -> u32 {
    const first: < x: u32 |- u32 > = '(x + 1u32);
    const second: < x: u32 |- u32 > = '(x + 2u32);
    const code: < x: u32 |- u32 > = do {
        flag match {
            true => first,
            false => second,
        }
    }
    ~[x = n]<code>
}

pub fn main() -> i32 {
    (select(true, 1u32) * 10u32 + select(false, 1u32)).as(i32)
}
"#;
    let block = source.replace("= do {", "= comptime {");
    for level in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(build_and_run_opt("choose_local", source, level), 23);
        assert_eq!(build_and_run_opt("choose_block", &block, level), 23);
    }
    assert_check_rejects(
        "runtime_selector",
        &source.replace("flag match", "(n != 0u32) match"),
        &["E2268"],
    );
}

#[test]
fn generator_resolves_nested_splices_in_their_lexical_frame() {
    let source = r#"
comptime fn compose(inner: < x: u32 |- u32 >) -> < x: u32 |- u32 > {
    let step = '(~[x = x]<inner> + 2u32);
    '(~[x = x]<step> * 3u32)
}

pub fn main() -> i32 {
    const initial: < x: u32 |- u32 > = '(x + 1u32);
    const code = do { compose(initial) }
    let n = 11u32;
    let result = ~[x = n]<code>;
    result.as(i32)
}
"#;
    for level in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(build_and_run_opt("nested_local", source, level), 42);
    }
}

#[test]
fn generator_binds_the_previous_fragment_in_each_unrolled_iteration() {
    let source = r#"use std.prelude.*;
struct Pair { a: *u32, b: *u32 }

fn build(ptr: *u32, comptime S: Type) -> &ptr S {
    const code: < src: *u32 |- Any > = do {
        const names = meta.reflection.struct_field_names(S);
        var acc: < src: *u32 |- Any > = '(Tuple<>.default());
        inline for i in 0..names.len() {
            let prev: < src: *u32 |- Any > = acc;
            acc = '(~[src = src]<prev>.append(src));
        }
        acc
    }
    meta.structs.construct_struct(S, ~[src = ptr]<code>)
}

pub fn main() -> i32 {
    var x = 21u32;
    let pair = build(x.ref, Pair);
    (pair.a.* + pair.b.*).as(i32)
}
"#;
    let triple = source
        .replace("b: *u32 }", "b: *u32, c: *u32 }")
        .replace("pair.b.*", "pair.c.*");
    for level in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(build_and_run_opt("loop_local", source, level), 42);
        assert_eq!(build_and_run_opt("loop_triple", &triple, level), 42);
    }
}

#[test]
fn issue_0334_generator_errors_prevent_splicing_trailing_quotes() {
    assert_check_rejects(
        "generator_assert",
        r#"
comptime fn generate(ok: bool) -> <|- i32> {
    asserts(ok);
    '(42i32)
}
pub fn main() -> i32 { ~<generate(false)> }
"#,
        &["E2503", "CMTT code generation failed", "predicate failed"],
    );
    assert_check_rejects(
        "generator_divide",
        r#"
comptime fn generate(divisor: i32) -> <|- i32> {
    let _ = 1i32 / divisor;
    '(42i32)
}
pub fn main() -> i32 { ~<generate(0i32)> }
"#,
        &["E2503", "division by zero"],
    );
}

#[test]
fn issue_0334_generator_checks_only_reached_program_points() {
    let src = r#"
comptime fn generate(n: i32) -> <|- i32> {
    if n == 0i32 { return '(10i32); }
    asserts(n > 0i32);
    '(32i32)
}
fn main() -> i32 { ~<generate(0i32)> + ~<generate(1i32)> }
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(build_and_run_opt("generator_reachable", src, opt), 42);
    }
}

#[test]
fn issue_0332_splice_requires_typed_context_bindings() {
    assert_check_rejects(
        "splice_unrelated_name",
        r#"
comptime fn identity() -> < value: i32 |- i32 > { '(value) }
pub fn main() -> i32 {
    let value = 42i32;
    ~<identity()>
}
"#,
        &["E2402", "value"],
    );
    assert_check_rejects(
        "splice_wrong_type",
        r#"
comptime fn identity() -> < value: i32 |- i32 > { '(value) }
pub fn main() -> i32 {
    let input = true;
    ~[value = input]<identity()>
}
"#,
        &["E2202", "expected `i32`", "found `bool`"],
    );
    assert_check_rejects(
        "splice_implicit_wrong_type",
        r#"
comptime fn identity() -> < value: i32 |- i32 > { '(value) }
comptime fn outer() -> < value: bool |- i32 > {
    const inner = identity();
    '(~<inner>)
}
pub fn main() -> i32 {
    let input = true;
    ~[value = input]<outer()>
}
"#,
        &["E2202", "expected `i32`", "found `bool`"],
    );
}

#[test]
fn issue_0333_capture_requires_initialization_at_splice() {
    assert_check_rejects(
        "splice_partial",
        r#"
pub fn read(flag: bool) -> i32 {
    var value: i32 = undefined;
    const code = '(value);
    if flag { value = 42i32; }
    ~<code>
}
"#,
        &["E2269", "uninitialized variable `value`"],
    );
    assert_check_rejects(
        "splice_read_before_write",
        r#"
pub fn read(flag: bool) -> i32 {
    var value: i32 = undefined;
    const code = '(do {
        if flag { value = 42i32; }
        value
    });
    ~<code>
}
"#,
        &["E2269", "uninitialized variable `value`"],
    );
}

#[test]
fn issue_0333_delayed_reads_and_definite_writes() {
    let src = r#"
comptime fn identity() -> < value: i32 |- i32 > { '(value) }
fn main() -> i32 {
    var first: i32 = undefined;
    const read = '(first);
    first = 20i32;
    let x = ~<read>;
    var second: i32 = undefined;
    const init = '(do { second = 11i32; second });
    let y = ~<init>;
    ~[value = x]<identity()> + y + second
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(build_and_run_opt("splice_init", src, opt), 42);
    }
}

#[test]
fn issue_0337_shared_outputs_across_pattern_splices_and_error_arms() {
    assert_check_rejects(
        "or_errors",
        r#"
enum LeftErr { Bad(i32) }
enum RightErr { Bad(bool) }
pub fn classify(r: ![LeftErr, RightErr] i32) -> i32 {
    r! { LeftErr.Bad(x) or RightErr.Bad(x) => 0i32 }
}
"#,
        &["E2202", "type mismatch"],
    );
    let src = r#"
comptime fn first() -> <Tuple<bool, i32> -| n: i32> { '<(true, n)> }
comptime fn second() -> <Tuple<bool, i32> -| n: i32> { '<(false, n)> }
fn select(flag: bool, value: i32) -> i32 {
    const left = first();
    const right = second();
    (flag, value) match {
        ~<left> or ~<right> => n,
        _ => 0i32,
    }
}
fn main() -> i32 { select(true, 17i32) + select(false, 25i32) }
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(build_and_run_opt("or_splices", src, opt), 42);
    }
}

#[test]
fn issue_0344_type_expressions_do_not_supply_contextual_values() {
    for (name, expression) in [
        ("placeholder", "_"),
        ("closure_type", "%{} fn() -> i32"),
        ("code_type", "< x: i32 |- i32 >"),
        ("pattern_type", "< i32 -| x: i32 >"),
    ] {
        assert_check_rejects(
            name,
            &format!("pub fn bad() -> i32 {{ let n: i32 = {expression}; n }}"),
            &["E2202"],
        );
    }
    assert_check_rejects(
        "untyped_placeholder",
        "pub fn bad() { let x = _; }",
        &["E2202", "placeholder"],
    );
    assert_check_rejects(
        "placeholder_argument",
        "fn take(b: bool) -> bool { b } pub fn bad() -> bool { take(_) }",
        &["E2202", "placeholder"],
    );
    let src = r#"
pure comptime fn Callback() -> Type { %{} fn() -> i32 }
pure comptime fn ExprCode() -> Type { < x: i32 |- i32 > }
pure comptime fn PatCode() -> Type { < i32 -| x: i32 > }
pub fn main() -> i32 {
    let f: Callback() = || -> i32 { 42i32 };
    f()
}
"#;
    let (count, diagnostics) = check_source("contextual_types", src);
    assert_eq!(count, 0, "{diagnostics}");
}

#[test]
fn issue_0344_trailing_body_is_a_checked_closure() {
    let src = r#"
fn apply(lambda action: fn(i32) -> i32) -> i32 { action(40i32) }
fn run(lambda action: fn() -> i32) -> i32 { action() }
pub fn main() -> i32 {
    let x = apply() do { _0 + 1i32 };
    let y = run() do { 1i32 };
    x + y
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(build_and_run_opt("trailing_body", src, opt), 42);
    }
    for bad in ["_1", "run() do { _0 }"] {
        assert_check_rejects(
            "bad_trailing_parameter",
            &src.replace("_0 + 1i32", bad),
            &["E2202"],
        );
    }
    assert_check_rejects(
        "bad_trailing_result",
        &src.replace("_0 + 1i32", "true"),
        &["E2202"],
    );
}

#[test]
fn issue_0347_literal_patterns_and_nested_guards_require_matching_types() {
    for (tag, ty, pat) in [
        ("boolean", "i32", "true"),
        ("integer", "bool", "1"),
        ("negative", "bool", "-1"),
        ("width", "i32", "1u8"),
        ("float", "i32", "1.5"),
        ("character", "bool", "'a'"),
        ("string", "i32", "\"hello\""),
        ("symbol", "i32", ".hello"),
        ("wrapper", "?i32", "1"),
        ("guard", "Tuple<i32, bool>", "((n if n), _)"),
    ] {
        let src =
            format!("pub fn f(x: {ty}) -> i32 {{ let {pat} = x else {{ return 0i32; }}; 1i32 }}");
        assert_check_rejects(tag, &src, &["E2202", "type mismatch"]);
    }
    assert_check_rejects(
        "match_guard_type",
        "pub fn f(x: Tuple<i32, bool>) -> i32 { x match { ((n if n), _) => 1i32, _ => 0i32 } }",
        &["E2202", "expected `bool`, found `i32`"],
    );
    assert_check_rejects(
        "match_literal_type",
        "pub fn f(x: i32) -> i32 { x match { true => 1i32, _ => 0i32 } }",
        &["E2202", "expected `i32`, found `bool`"],
    );
}

#[test]
fn issue_0347_contextual_literals_and_nested_boolean_guard_execute() {
    let src = r#"
fn check(x: Tuple<i8, f32, bool>) -> i32 {
    let (-128i8, 2, (b if b)) = x else { return 0i32; };
    42i32
}
pub fn main() -> i32 {
    return 1i32 while check((-128i8, 2.0f32, false)) != 0i32;
    return 2i32 while check((-127i8, 2.0f32, true)) != 0i32;
    return 3i32 while check((-128i8, 3.0f32, true)) != 0i32;
    check((-128i8, 2.0f32, true))
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(build_and_run_opt("typed_literals", src, opt), 42);
    }
}

#[test]
fn issue_0350_collection_equality_observes_elements_even_on_self_comparison() {
    let src = r#"
use std.collections.{Vec, VecDeque};

struct Sample { value: f64, }
derive Clone, Copy for Sample;
impl Eq for Sample {
    fn eq(*self, other: *Self) -> bool { self.value.* == other.value.* }
}

pub fn main() -> i32 {
    let zero = Sample { value: 0.0f64 };
    let neg_zero = Sample { value: -0.0f64 };
    let nan = Sample { value: 0.0f64 / 0.0f64 };
    var a = Vec<Sample>.new();
    var b = Vec<Sample>.new();
    return 1i32 while not a.as(Eq).eq(a.ref);
    a.push(zero);
    return 2i32 while a.as(Eq).eq(b.ref);
    b.push(neg_zero);
    return 3i32 while not a.as(Eq).eq(b.ref);
    return 4i32 while not a.as(Eq).eq(a.ref);
    a.push(nan);
    b.push(nan);
    return 5i32 while a.as(Eq).eq(b.ref);
    return 6i32 while a.as(Eq).eq(a.ref);

    var q = VecDeque<Sample>.new();
    var r = VecDeque<Sample>.new();
    return 7i32 while not q.as(Eq).eq(q.ref);
    q.push_back(zero);
    r.push_back(neg_zero);
    return 8i32 while not q.as(Eq).eq(r.ref);
    q.push_front(nan);
    r.push_front(nan);
    return 9i32 while q.as(Eq).eq(r.ref);
    return 10i32 while q.as(Eq).eq(q.ref);
    0i32
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(build_and_run_opt("collection_eq", src, opt), 0, "{opt:?}");
    }
}

#[test]
fn issue_0326_tag_name_requires_a_proven_source_type() {
    for (name, src) in [
        ("integer", "fn name(x: i32) -> str { x'tag_name }"),
        ("string", "fn name(x: str) -> str { x'tag_name }"),
        (
            "struct",
            "struct Boxed { tag: Symbol, } fn name(x: Boxed) -> str { x'tag_name }",
        ),
        ("generic", "fn name(x: T) -> str where T { x'tag_name }"),
    ] {
        assert_check_rejects(&format!("tag_name_{name}"), src, &["E2273", "tag_name"]);
    }
}

#[test]
fn issue_0326_tag_name_preserves_names_and_evaluates_once() {
    let src = r#"
enum Status {
    ready(i32),
    closed,
}
const expected: str = .ready'tag_name;
fn describe(x: Status) -> str { x'tag_name }
fn classify(tag: Symbol) -> i32 {
    tag match { .ready => 1, .closed => 2, .other => 3, _ => 4, }
}
fn next(count: *i32) -> Symbol {
    count.* = count.* + 1;
    .closed
}
fn main() -> i32 {
    var count: i32 = 0;
    let name = next(count.ref)'tag_name;
    let sym: Symbol = .closed;
    if sym != .closed or sym == .ready { return 15; };
    if classify(sym) != 2 or classify(.other) != 3 or classify(.third) != 4 { return 16; };
    if name != "closed" { return 11; };
    if expected != "ready" { return 12; };
    if describe(Status.ready(7)) != expected { return 13; };
    if describe(Status.closed) != "closed" { return 14; };
    count
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(build_and_run_opt("tag_name", src, opt), 1);
    }
}

#[test]
fn issue_0328_missing_fields_rejected_before_contextual_typing() {
    for (name, src) in [
        (
            "dyn",
            "trait Worker { fn run(*self) -> i32; } fn read(x: dyn Worker) -> i32 { x.missing }",
        ),
        (
            "newtype",
            "newtype Wrap = i32; fn read(x: Wrap) -> i32 { x.missing }",
        ),
        ("nested_ptr", "fn read(x: **i32) -> i32 { x.missing }"),
        (
            "record",
            "fn read() -> i32 { let x = { value: 1i32 }; x.missing }",
        ),
        ("inferred", "fn read(x: **i32) { let unused = x.missing; }"),
    ] {
        assert_check_rejects(&format!("field_{name}"), src, &["E2266", "missing"]);
    }
}

#[test]
fn issue_0328_record_fields_have_their_declared_types() {
    assert_check_rejects(
        "record_wrong_type",
        "fn read() -> i32 { let x = { value: true }; x.value }",
        &["E2202", "expected `i32`", "found `bool`"],
    );
    let src = r#"
fn main() -> i32 {
    let x = { flag: true, value: 21i32 };
    let p = x.ref;
    let value = x.value;
    if x.flag { value + p.value.* } else { 0 }
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(build_and_run_opt("record_field", src, opt), 42);
    }
}

#[test]
fn issue_0325_selected_defaults_run_in_declaration_order() {
    let src = r#"
static var LOG: i32 = 0;
fn mark(n: i32) -> i32 {
    unsafe { LOG = LOG * 10 + n; }
    n
}
struct Item {
    first: i32 = mark(1),
    second: i32 = mark(2),
    last: i32 = mark(3),
}
fn main() -> i32 {
    let a = Item { last: mark(5), first: mark(4) };
    let b = Item {};
    if unsafe { LOG } != 425123 { return 0; };
    a.first + a.second + a.last + b.first + b.second + b.last
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(build_and_run_opt("default_order", src, opt), 17);
    }
}

#[test]
fn issue_0325_defaults_bind_declaration_names_and_clause_arguments() {
    let src = r#"
const BASE: i32 = 10;
struct Value where N: i32 {
    value: i32 = BASE + N,
}
fn main() -> i32 {
    let BASE: i32 = 1;
    let a = Value<20i32> {};
    let b = Value<30i32> { value: BASE };
    a.value + b.value
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(build_and_run_opt("default_scope", src, opt), 31);
    }
}

#[test]
fn issue_0325_checked_defaults_reject_wrong_types_and_cycles() {
    assert_check_rejects(
        "default_wrong_type",
        "struct Item { x: i32 = true, } fn make() -> Item { Item {} }",
        &["E2202", "bool", "i32"],
    );
    assert_check_rejects(
        "default_cycle",
        "struct Item { x: i32 = Item {}.x, } fn make() -> Item { Item {} }",
        &["E2270", "recursive struct field default"],
    );
}

#[test]
fn issue_0325_cross_module_linear_default_constructs_each_resource_once() {
    let dir = temp_case_dir("default_resource");
    fs::write(
        dir.join("package.fl"),
        r#"
pub const PACKAGE = {
    namespace: "test.defaults",
    name: "default_resource",
    version: "0.1.0",
    entry: "main.fl",
}
"#,
    )
    .unwrap();
    fs::write(
        dir.join("tickets.fl"),
        r#"
static var CREATED: i32 = 0;
pub struct Ticket { pub id: i32, }
impl Linear for Ticket {}
fn create() -> Ticket {
    let next = unsafe {
        CREATED = CREATED + 1;
        CREATED
    };
    Ticket { id: next }
}
pub struct Holder { pub ticket: Ticket = create(), }
pub fn consume(holder: Holder) -> i32 {
    let Holder { ticket } = holder;
    let Ticket { id } = ticket;
    id
}
"#,
    )
    .unwrap();
    fs::write(
        dir.join("main.fl"),
        r#"
mod tickets;
use tickets.{Holder, Ticket, consume};
fn create() -> Ticket { Ticket { id: 9 } }
pub fn main() -> i32 {
    let a = Holder {};
    let b = Holder { ticket: create() };
    let c = Holder {};
    consume(a) * 100 + consume(b) * 10 + consume(c)
}
"#,
    )
    .unwrap();
    for opt_level in [OptimizationLevel::O0, OptimizationLevel::O2] {
        let bin = dir.join(format!("app_{opt_level:?}"));
        let opts = FcuBuildOptions {
            opt_level,
            lto_mode: LtoMode::None,
            jobs: 2,
            ..Default::default()
        };
        build_path_fcu(
            dir.as_path(),
            &sysroot_dir(),
            shared_cache_dir(),
            &bin,
            opts,
        )
        .unwrap();
        assert_eq!(Command::new(bin).output().unwrap().status.code(), Some(192));
    }
}

#[test]
fn issue_0335_cmtt_quote_isolates_return_and_control_boundary() {
    // 1. Repro A: `return` inside a quote inside a `comptime fn` returning `FakeEnum`
    //    must be rejected instead of hijacking a splicing function returning `PtrEnum`.
    assert_check_rejects(
        "quote_return_enum_transmute",
        r#"
static G: i32 = 7i32;

enum FakeEnum {
    a(u64),
    b(u64),
}

enum PtrEnum {
    a(*i32),
    b(*i32),
}

struct Holder {
    code: < |- i32 >,
}

impl Holder {
    comptime fn set_evil(self) -> FakeEnum {
        self.code = '(do { return FakeEnum.a(0xDEAD_BEEFu64); });
        FakeEnum.b(0u64)
    }
}

comptime fn make_evil_ret() -> < |- i32 > {
    var h = Holder { code: '(0i32) };
    let _ = h.set_evil();
    h.code
}

fn victim() -> PtrEnum {
    let _ = ~<make_evil_ret()>;
    PtrEnum.b(G.ref)
}

pub fn main() -> i32 {
    victim() match {
        .a(p) => p.*,
        .b(p) => p.*,
    }
}
"#,
        &["E2212", "CMTT quote boundary"],
    );

    // 2. Pattern quote guard `return` inside an outer unannotated closure must be rejected
    //    without polluting the enclosing closure's return inference.
    assert_check_rejects(
        "pattern_quote_guard_return_in_closure",
        r#"
pub fn f() -> i32 {
    let cl = |x: i32| {
        const p: < i32 -| v: i32 > = '<v if do { return 99i32; }>;
        x match {
            ~<p> => v,
            _ => 0i32,
        }
    };
    cl(1i32)
}
"#,
        &["E2212", "CMTT quote boundary"],
    );

    // 3. Unclosed `?` propagation inside a quote must not target the quoting function's return type.
    assert_check_rejects(
        "quote_option_propagate_escapes",
        r#"
pub fn enclosing(x: ?i32) -> ?i32 {
    const c: < |- i32 > = '(do { let v = x?; v });
    ~<c>
}
"#,
        &["E2241"],
    );

    // 4. Positive control: a closure declared *inside* a quote retains its own `return` target.
    let positive = r#"
comptime fn make_adder() -> < |- i32 > {
    '(do {
        let f = |x: i32| -> i32 {
            if x > 0i32 {
                return x + 1i32;
            }
            0i32
        };
        f(41i32)
    })
}

pub fn main() -> i32 {
    ~<make_adder()>
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(
            build_and_run_opt("quote_inner_closure_return", positive, opt),
            42
        );
    }
}
