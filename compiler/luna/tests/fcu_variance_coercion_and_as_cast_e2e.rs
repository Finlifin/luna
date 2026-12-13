//! End-to-end regression tests for:
//! - Issue 0024 (function variance soundness: no value-level implicit lifting on function
//!   parameter or return types, no `unsafe fn` coercion to safe `fn`, and sound wrapper
//!   coercion in `coerce_to_expected_wrapper` without pointer covariance, arbitrary function
//!   signature erasure, or unconditional trait-object acceptance).
//! - Issue 0036 (`.as(...)` cast soundness: `newtype` restricted to single direct
//!   representation edge with safe `*T <-> Newtype` exemption from E2263, rejection of safe
//!   integer/`BitVec` casts to payload-bearing or non-exhaustive enums, and safe `.as(char)`
//!   restricted to total `u8` sources).

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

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

fn shared_cache_dir() -> &'static PathBuf {
    static CACHE: OnceLock<PathBuf> = OnceLock::new();
    CACHE.get_or_init(|| {
        let cache = std::env::temp_dir().join(format!(
            "luna_fcu_variance_as_cast_cache_{}",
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
        "luna_fcu_var_cast_{}_{}_{}",
        std::process::id(),
        n,
        name
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create case dir");
    dir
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

#[test]
fn issue_0024_function_variance_and_wrapper_coercion_rejected() {
    // V24-A1: Reversed parameter covariance `fn(*i32) -> i32` assigned to `fn(?*i32) -> i32`.
    assert_check_rejects(
        "v24_a1_param_optional_covariant",
        r#"
fn deref_ptr(p: *i32) -> i32 { p.* }

pub fn main() -> i32 {
    let f: fn(?*i32) -> i32 = deref_ptr;
    f(null)
}
"#,
        &["E2202"],
    );

    // V24-A2: Reversed parameter covariance `fn(*i32) -> i32` assigned to `fn(!BadErr *i32) -> i32`.
    assert_check_rejects(
        "v24_a2_param_error_covariant",
        r#"
enum BadErr { Fail }
fn deref_ptr(p: *i32) -> i32 { p.* }

pub fn main() -> i32 {
    let f: fn(!BadErr *i32) -> i32 = deref_ptr;
    let err_val: !BadErr *i32 = BadErr.Fail;
    f(err_val)
}
"#,
        &["E2202"],
    );

    // V24-A tag confusion: `fn(i32) -> i32` assigned to `fn(?i32) -> i32` or `fn(!BadErr i32) -> i32`.
    assert_check_rejects(
        "v24_a_param_optional_tag_confusion",
        r#"
fn id(x: i32) -> i32 { x }

pub fn main() -> i32 {
    let f: fn(?i32) -> i32 = id;
    f(42i32)
}
"#,
        &["E2202"],
    );

    assert_check_rejects(
        "v24_a_param_error_tag_confusion",
        r#"
enum BadErr { Fail }
fn id(x: i32) -> i32 { x }

pub fn main() -> i32 {
    let f: fn(!BadErr i32) -> i32 = id;
    f(42i32)
}
"#,
        &["E2202"],
    );

    // V24-B: Effect escape via higher-order parameter covariance
    // `fn(fn() -> i32) -> i32` assigned to `fn(fn() -> #[boom] i32) -> i32`.
    assert_check_rejects(
        "v24_b_effect_escape_higher_order",
        r#"
effect boom() -> i32;

fn run_pure(g: fn() -> i32) -> i32 { g() }
fn do_boom() -> #[boom] i32 { boom() }

pub fn main() -> i32 {
    let f: fn(fn() -> #[boom] i32) -> i32 = run_pure;
    f(do_boom)
}
"#,
        &["E2202"],
    );

    // V24-B reverse: effectful function pointer assigned to pure/effect-free function pointer.
    assert_check_rejects(
        "v24_b_effectful_fn_to_plain_fn",
        r#"
effect boom() -> i32;
fn do_boom() -> #[boom] i32 { boom() }

pub fn main() -> i32 {
    let f: fn() -> i32 = do_boom;
    f()
}
"#,
        &["E2202"],
    );

    // V24-C1: Thunk-less optional return lifting `fn() -> i32` -> `fn() -> ?i32`.
    assert_check_rejects(
        "v24_c1_return_optional_no_thunk",
        r#"
fn ret_zero() -> i32 { 0i32 }

pub fn main() -> i32 {
    let f: fn() -> ?i32 = ret_zero;
    f() match {
        v? => v,
        null => 1i32,
    }
}
"#,
        &["E2202"],
    );

    // V24-C2: Thunk-less error return lifting `fn() -> i32` -> `fn() -> !MyErr i32`.
    assert_check_rejects(
        "v24_c2_return_error_no_thunk",
        r#"
enum MyErr { Boom }
fn ret_zero() -> i32 { 0i32 }

pub fn main() -> i32 {
    let f: fn() -> !MyErr i32 = ret_zero;
    f()! { _ => 1i32 }
}
"#,
        &["E2202"],
    );

    // V24-C3: Thunk-less error-row return widening `fn() -> !ErrA i32` -> `fn() -> ![ErrA, ErrB] i32`.
    assert_check_rejects(
        "v24_c3_return_error_row_no_thunk",
        r#"
enum ErrA { A }
enum ErrB { B }
fn ret_a() -> !ErrA i32 { 7i32 }

pub fn main() -> i32 {
    let f: fn() -> ![ErrA, ErrB] i32 = ret_a;
    f()! { _ => 1i32 }
}
"#,
        &["E2202"],
    );

    // V24-D1a: Arbitrary function signature hidden inside `?(fn() -> i32)`.
    assert_check_rejects(
        "v24_d1_optional_arbitrary_fn_sig",
        r#"
fn take_two(a: *i32, b: *i32) -> i32 { a.* + b.* }

pub fn main() -> i32 {
    let f: ?(fn() -> i32) = take_two;
    f match {
        g? => g(),
        null => 0i32,
    }
}
"#,
        &["E2202"],
    );

    // V24-D1b: `unsafe fn` smuggled directly or inside `?(fn(*i32) -> i32)`.
    assert_check_rejects(
        "v24_d1_unsafe_fn_direct_to_safe_fn",
        r#"
unsafe fn dangerous(p: *i32) -> i32 { p.* }

pub fn main() -> i32 {
    var x: i32 = 1i32;
    let f: fn(*i32) -> i32 = dangerous;
    f(x.ref)
}
"#,
        &["E2202"],
    );

    assert_check_rejects(
        "v24_d1_unsafe_fn_wrapped_in_optional",
        r#"
unsafe fn dangerous(p: *i32) -> i32 { p.* }

pub fn main() -> i32 {
    var x: i32 = 1i32;
    let f: ?(fn(*i32) -> i32) = dangerous;
    f match {
        g? => g(x.ref),
        null => 0i32,
    }
}
"#,
        &["E2202"],
    );

    // V24-D2a: Mutable pointer covariance `*i32` -> `?(*?i32)`.
    assert_check_rejects(
        "v24_d2_optional_pointer_covariance",
        r#"
pub fn main() -> i32 {
    var x: i32 = 42i32;
    let p: ?(*?i32) = x.ref;
    p match {
        q? => { q.* = null; 0i32 },
        null => 1i32,
    }
}
"#,
        &["E2202"],
    );

    // V24-D2b: Mutable pointer covariance at `if/else` branch join.
    assert_check_rejects(
        "v24_d2_if_join_pointer_covariance",
        r#"
pub fn main() -> i32 {
    var x: i32 = 42i32;
    var opt: ?i32 = null;
    let opt_ptr: ?(*?i32) = opt.ref;
    let p = if true { x.ref } else { opt_ptr };
    p match {
        q? => { q.* = null; 0i32 },
        null => 1i32,
    }
}
"#,
        &["E2202"],
    );

    // V24-D3: Non-implementing value wrapped into `?dyn Trait` must be rejected.
    assert_check_rejects(
        "v24_d3_optional_trait_object_coercion",
        r#"
trait Marker {
    fn tag(*self) -> i32;
}

pub fn main() -> i32 {
    let m: ?(dyn Marker) = 42i32;
    let _ = m;
    0i32
}
"#,
        &["E2202"],
    );

    // V24-D4: `?i32` cannot silently become `?(!BadErr i32)` without mapping IR.
    assert_check_rejects(
        "v24_d4_optional_inner_error_lifting",
        r#"
enum BadErr { Fail }

pub fn main() -> i32 {
    let a: ?i32 = 10i32;
    let b: ?(!BadErr i32) = a;
    let _ = b;
    0i32
}
"#,
        &["E2202"],
    );
}

#[test]
fn issue_0024_valid_value_coercions_and_fn_subtyping_native() {
    let src = r#"
enum AErr { A }
enum BErr { B }

pure fn pure_add1(x: i32) -> i32 { x + 1i32 }
fn read_ptr(p: *i32) -> i32 { p.* }
fn ret_err_a(flag: bool) -> !AErr i32 {
    if flag { 20i32 } else { error AErr.A }
}
fn widen_err(flag: bool) -> ![AErr, BErr] i32 {
    ret_err_a(flag)
}
fn wrap_opt_err() -> !AErr ?i32 {
    7i32
}

pub fn main() -> i32 {
    let a: ?i32 = 42;
    let av = a match { v? => v, null => return 1i32 };
    if av != 42i32 { return 2i32; }

    let b: ??i32 = a;
    let bv = b match { inner? => inner match { v? => v, null => return 3i32 }, null => return 4i32 };
    if bv != 42i32 { return 5i32; }

    let f_plain: fn(i32) -> i32 = pure_add1;
    if f_plain(9i32) != 10i32 { return 6i32; }

    let f_opt: ?(fn(i32) -> i32) = pure_add1;
    let fv = f_opt match { g? => g(10i32), null => return 7i32 };
    if fv != 11i32 { return 8i32; }

    var x: i32 = 55i32;
    let fp_opt: ?(fn(*i32) -> i32) = read_ptr;
    let xv = fp_opt match { g? => g(x.ref), null => return 9i32 };
    if xv != 55i32 { return 10i32; }

    let fp_unsafe: unsafe fn(*i32) -> i32 = read_ptr;
    let uv = unsafe { fp_unsafe(x.ref) };
    if uv != 55i32 { return 11i32; }

    let w_ok = widen_err(true)! { _ => return 12i32 };
    if w_ok != 20i32 { return 13i32; }
    let w_err = widen_err(false)! {
        AErr.A => 99i32,
        _ => return 14i32,
    };
    if w_err != 99i32 { return 15i32; }

    let oe = wrap_opt_err()! { _ => return 16i32 };
    let oev = oe match { v? => v, null => return 17i32 };
    if oev != 7i32 { return 18i32; }

    let joined = if true { 33i32 } else { null };
    let jv = joined match { v? => v, null => return 19i32 };
    if jv != 33i32 { return 20i32; }

    0i32
}
"#;
    assert_eq!(
        build_and_run_opt("issue_0024_pos", src, OptimizationLevel::O0),
        0
    );
    assert_eq!(
        build_and_run_opt("issue_0024_pos", src, OptimizationLevel::O2),
        0
    );
}

#[test]
fn issue_0036_as_cast_soundness_rejected() {
    // A36-A1: Unrelated newtype / struct transmute must be rejected with E2269.
    assert_check_rejects(
        "a36_a1_struct_to_unrelated_newtype",
        r#"
struct A { x: usize }
struct B { p: *i32 }
newtype WrapB = B;

pub fn main() -> i32 {
    let a = A { x: 0x1000usize };
    let wb = a.as(WrapB);
    let _ = wb;
    0i32
}
"#,
        &["E2269"],
    );

    assert_check_rejects(
        "a36_a1_newtype_to_unrelated_struct",
        r#"
struct A { x: usize }
struct B { p: *i32 }
newtype WrapA = A;

pub fn main() -> i32 {
    let wa = (A { x: 0x1000usize }).as(WrapA);
    let b = wa.as(B);
    let _ = b;
    0i32
}
"#,
        &["E2269"],
    );

    // A36-A2: Distinct newtypes with same underlying type cannot cast directly to each other,
    // nor cast directly to/from a different integer width.
    assert_check_rejects(
        "a36_a2_newtype_to_other_newtype",
        r#"
newtype UserId = u32;
newtype OrderId = u32;

pub fn main() -> i32 {
    let u = 42u32.as(UserId);
    let o = u.as(OrderId);
    let _ = o;
    0i32
}
"#,
        &["E2269"],
    );

    assert_check_rejects(
        "a36_a2_newtype_wrong_underlying_width",
        r#"
newtype UserId = u32;

pub fn main() -> i32 {
    let u = 42u64.as(UserId);
    let _ = u;
    0i32
}
"#,
        &["E2269"],
    );

    // A36-A3: Forging a pointer-wrapping newtype from usize or wrong pointer type.
    assert_check_rejects(
        "a36_a3_usize_to_ptr_newtype",
        r#"
newtype AnyPtr = *i32;

pub fn main() -> i32 {
    let p = (0x1000usize).as(AnyPtr);
    let _ = p;
    0i32
}
"#,
        &["E2269"],
    );

    assert_check_rejects(
        "a36_a3_wrong_ptr_to_ptr_newtype",
        r#"
newtype AnyPtr = *i32;

pub fn main() -> i32 {
    var f: f64 = 1.0f64;
    let p = f.ref.as(AnyPtr);
    let _ = p;
    0i32
}
"#,
        &["E2263"],
    );

    // A36-A4: Concrete `NormalForm` (`Array<u8, 4>`) must not bypass newtype cast checking.
    assert_check_rejects(
        "a36_a4_array_nf_to_unrelated_newtype",
        r#"
newtype UserId = u32;

pub fn main() -> i32 {
    let arr: Array<u8, 4> = [1u8, 2u8, 3u8, 4u8];
    let u = arr.as(UserId);
    let _ = u;
    0i32
}
"#,
        &["E2269"],
    );

    // A36-B1: Safe integer / BitVec cast to payload-bearing enum must be rejected.
    assert_check_rejects(
        "a36_b1_int_to_payload_enum",
        r#"
enum Bad {
    num(i32),
    ptr(*i32),
}

pub fn main() -> i32 {
    let b = (1u8).as(Bad);
    b match {
        Bad.ptr(p) => p.*,
        Bad.num(n) => n,
    }
}
"#,
        &["E2269"],
    );

    assert_check_rejects(
        "a36_b1_bitvec_to_payload_enum",
        r#"
enum Bad {
    num(i32),
    ptr(*i32),
}

pub fn main() -> i32 {
    let b = (1u8)'bitvec.as(Bad);
    let _ = b;
    0i32
}
"#,
        &["E2269"],
    );

    // A36-B2: Safe integer / BitVec cast to non-exhaustive unit enum must be rejected.
    assert_check_rejects(
        "a36_b2_int_to_unit_enum",
        r#"
enum Color {
    red,
    green,
    blue,
}

pub fn main() -> i32 {
    let c = (99u8).as(Color);
    c match {
        Color.red => 1i32,
        Color.green => 2i32,
        Color.blue => 3i32,
    }
}
"#,
        &["E2269"],
    );

    assert_check_rejects(
        "a36_b2_bitvec_to_unit_enum",
        r#"
enum Color {
    red,
    green,
    blue,
}

pub fn main() -> i32 {
    let c = (3u8)'bitvec.as(Color);
    let _ = c;
    0i32
}
"#,
        &["E2269"],
    );

    // A36-C1/C2/C3: Safe `.as(char)` must reject non-`u8` integer sources (surrogates / out of range).
    assert_check_rejects(
        "a36_c1_u32_surrogate_to_char",
        r#"
pub fn main() -> i32 {
    let c = (0xD800u32).as(char);
    let _ = c;
    0i32
}
"#,
        &["E2269"],
    );

    assert_check_rejects(
        "a36_c2_u32_out_of_range_to_char",
        r#"
pub fn main() -> i32 {
    let c = (0x110000u32).as(char);
    let _ = c;
    0i32
}
"#,
        &["E2269"],
    );

    assert_check_rejects(
        "a36_c3_u16_and_untyped_int_to_char",
        r#"
pub fn main() -> i32 {
    let c1 = (65u16).as(char);
    let c2 = (0xD800).as(char);
    let _ = (c1, c2);
    0i32
}
"#,
        &["E2269"],
    );
}

#[test]
fn issue_0036_valid_as_casts_native() {
    let src = r#"
newtype UserId = u32;
newtype AnyPtr = *i32;
newtype Flag = bool;
newtype Policy = Flag;
newtype Boxed<T> = T;

enum Color {
    red,
    green,
    blue,
}

pub fn main() -> i32 {
    -- Direct single-step newtype wrap/unwrap (explicit `u32` and annotated local)
    let u1 = 42u32.as(UserId);
    if u1.as(u32) != 42u32 { return 1i32; }
    let count: u32 = 42;
    let u2 = count.as(UserId);
    if u2.as(u32) != 42u32 { return 2i32; }

    -- Safe pointer-wrapping newtype wrap/unwrap (must NOT require `unsafe`)
    var x: i32 = 77i32;
    let ap = x.ref.as(AnyPtr);
    if ap.as(*i32).* != 77i32 { return 3i32; }

    -- Step-by-step nested newtype conversions
    let pol = true.as(Flag).as(Policy);
    if not pol.as(Flag).as(bool) { return 4i32; }

    -- Generic newtype wrap/unwrap
    let b = 99i32.as(Boxed<i32>);
    if b.as(i32) != 99i32 { return 5i32; }

    -- Unit enum -> integer discriminant
    if Color.red.as(u8) != 0u8 { return 6i32; }
    if Color.blue.as(u8) != 2u8 { return 7i32; }

    -- Total `char` casts: `u8 -> char` and `char -> u32`
    let ch = (65u8).as(char);
    if ch != 'A' { return 8i32; }
    if ch.as(u32) != 65u32 { return 9i32; }

    0i32
}
"#;
    assert_eq!(
        build_and_run_opt("issue_0036_pos", src, OptimizationLevel::O0),
        0
    );
    assert_eq!(
        build_and_run_opt("issue_0036_pos", src, OptimizationLevel::O2),
        0
    );
}
