//! End-to-end regression tests for:
//! - Issue 0039 Defect A (gradual `Any` specialization: `fn pass_any(x: Any) -> Any { x }`
//!   specializes to the concrete argument type and never acts as a safe `transmute<A, B>`,
//!   while preserving legal gradual polymorphism at O0/O2).
//! - Issue 0039 Defect B (`'bitvec` operand domain check: rejects ordinary structs, `Drop`
//!   structs/newtypes, `Linear` structs/newtypes, pointers, and non-pattern enums instead of
//!   silently falling back to `BitVec<64>`).
//! - Issue 0028 (`dyn Trait` soundness: rejects heterogeneous `Self` arguments D28-A1/A2,
//!   rejects erasing non-empty `quote` runtime environments to bare `*dyn Trait` D28-B while
//!   supporting `%c *dyn Trait`, rejects generic/comptime methods on `dyn Trait` D28-C, and
//!   emits clean `DynCall` for `Self`-returning `d.dup().code()` D28-D).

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

fn assert_check_ok(name: &str, src: &str) {
    let (err_count, diags) = check_source(name, src);
    assert_eq!(
        err_count, 0,
        "case `{name}` expected clean check, got {err_count} error(s):\n{diags}\nsource:\n{src}"
    );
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
fn issue_0039_any_gradual_transmute_rejected() {
    // f3_1b: Safe pointer forgery via `Any`.
    assert_check_rejects(
        "i39_any_forge_ptr",
        r#"
fn pass_any(x: Any) -> Any { x }

pub fn main() -> i32 {
    let p: *i32 = pass_any(0x1000usize);
    p.*
}
"#,
        &["E2202"],
    );

    // f3_1c: Safe unrelated struct transmutation via `Any`.
    assert_check_rejects(
        "i39_any_struct_transmute",
        r#"
struct A { x: i64 }
struct B { p: *i32 }
fn pass_any(x: Any) -> Any { x }

pub fn main() -> i32 {
    let b: B = pass_any(A { x: 0x1000i64 });
    b.p.*
}
"#,
        &["E2202"],
    );

    // f3_1a: `i32` silently truncated to `bool`.
    assert_check_rejects(
        "i39_any_i32_to_bool",
        r#"
fn pass_any(x: Any) -> Any { x }

pub fn main() -> i32 {
    let b: bool = pass_any(42i32);
    b.as(i32)
}
"#,
        &["E2202"],
    );

    // p10: `u8` silently widened to `i64` (reading 7 bytes of uninitialized stack).
    assert_check_rejects(
        "i39_any_u8_to_i64",
        r#"
fn pass_any(x: Any) -> Any { x }

pub fn main() -> i32 {
    let big: i64 = pass_any(1u8);
    big.as(i32)
}
"#,
        &["E2202"],
    );

    // p11: `Drop` struct transmuted to `i128` (skipping Drop).
    assert_check_rejects(
        "i39_any_drop_to_i128",
        r#"
struct Trace { id: i32, log: *i32 }
impl Drop for Trace {
    fn drop(*self) { self.log.*.* = self.log.*.* + self.id.*; }
}
fn pass_any(x: Any) -> Any { x }

pub fn main() -> i32 {
    var log = 0i32;
    let fake: i128 = pass_any(Trace { id: 7i32, log: log.ref });
    let _ = fake;
    log
}
"#,
        &["E2202"],
    );

    // p7: Generic `fn transmute_any<A, B>(x: A) -> B { pass_any(x) }`.
    assert_check_rejects(
        "i39_any_generic_transmute_direct",
        r#"
fn pass_any(x: Any) -> Any { x }
fn transmute_any(x: A) -> B where A, B {
    pass_any(x)
}

pub fn main() -> i32 { 0i32 }
"#,
        &["E2202"],
    );

    assert_check_rejects(
        "i39_any_generic_transmute_via_let",
        r#"
fn pass_any(x: Any) -> Any { x }
fn transmute_any(x: A) -> B where A, B {
    let out: B = pass_any(x);
    out
}

pub fn main() -> i32 { 0i32 }
"#,
        &["E2202"],
    );

    // Unannotated intermediate local + chained `pass_any` must preserve concrete `usize`.
    assert_check_rejects(
        "i39_any_chained_unannotated",
        r#"
fn pass_any(x: Any) -> Any { x }

pub fn main() -> i32 {
    let tmp = pass_any(pass_any(0x1000usize));
    let p: *i32 = tmp;
    p.*
}
"#,
        &["E2202"],
    );

    // Heterogeneous explicit `return` branches inside `-> Any` function.
    assert_check_rejects(
        "i39_any_heterogeneous_returns",
        r#"
fn pick(flag: bool, x: Any) -> Any {
    if flag {
        return x;
    }
    return true;
}

pub fn main() -> i32 {
    let v: i32 = pick(true, 10i32);
    v
}
"#,
        &["E2202"],
    );
}

#[test]
fn batch_open_instance_keeps_gradual_results_without_staged_arguments() {
    let source = r#"
fn answer() -> Any { 21i32 }
fn first() -> i32 { answer() }
fn second() -> i32 { answer() }
pub fn main() -> i32 { first() + second() }
"#;
    assert_check_ok("open_any_ret_reused", source);
    assert_eq!(
        build_and_run_opt("open_any_ret_reused", source, OptimizationLevel::O2),
        42
    );
    assert_check_rejects(
        "open_any_ret_conflict",
        r#"
fn pick(flag: bool) -> Any {
    if flag { return 1i32; }
    return true;
}
pub fn main() -> i32 { pick(false) }
"#,
        &["E2202", "incompatible concrete return types"],
    );
}

#[test]
fn issue_0039_any_gradual_positive_native() {
    let src = r#"
struct Pair { a: i32, b: i32 }

fn pass_through(value: Any) -> Any {
    value
}

fn pass_explicit_ret(value: Any) -> Any {
    return value;
}

pub fn main() -> i32 {
    let integer: u32 = 7u32;
    let flag: bool = true;
    let forwarded_integer: u32 = pass_through(integer);
    let forwarded_flag: bool = pass_through(flag);
    if forwarded_integer != 7u32 { return 1i32; }
    if not forwarded_flag { return 2i32; }

    let chained = pass_through(pass_explicit_ret(Pair { a: 10i32, b: 32i32 }));
    if chained.a + chained.b != 42i32 { return 3i32; }

    0i32
}
"#;
    assert_eq!(
        build_and_run_opt("issue_0039_any_pos", src, OptimizationLevel::O0),
        0
    );
    assert_eq!(
        build_and_run_opt("issue_0039_any_pos", src, OptimizationLevel::O2),
        0
    );
}

#[test]
fn issue_0039_bitvec_illegal_types_rejected() {
    // p9: 16-byte `Drop` struct must be rejected (no silent `BitVec<64>` stack overflow).
    assert_check_rejects(
        "i39_bitvec_drop_struct",
        r#"
struct Trace { id: i32, log: *i32 }
impl Drop for Trace {
    fn drop(*self) { self.log.*.* = self.log.*.* + self.id.*; }
}

pub fn main() -> i32 {
    var log = 0i32;
    let t = Trace { id: 7i32, log: log.ref };
    let bv = t'bitvec;
    let _ = bv;
    log
}
"#,
        &["E2269"],
    );

    // p4: `Linear` struct must be rejected.
    assert_check_rejects(
        "i39_bitvec_linear_struct",
        r#"
struct Tok { id: i32 }
impl Linear for Tok {}

pub fn main() -> i32 {
    let tok = Tok { id: 7i32 };
    let bv = tok'bitvec;
    let _ = bv;
    0i32
}
"#,
        &["E2269"],
    );

    // `Linear` newtype over `u8` must be rejected.
    assert_check_rejects(
        "i39_bitvec_linear_newtype",
        r#"
newtype LinearByte = u8;
impl Linear for LinearByte {}

pub fn main() -> i32 {
    let b = 5u8.as(LinearByte);
    let bv = b'bitvec;
    let _ = bv;
    0i32
}
"#,
        &["E2269"],
    );

    // `Drop` newtype over `u8` must be rejected.
    assert_check_rejects(
        "i39_bitvec_drop_newtype",
        r#"
newtype DropByte = u8;
impl Drop for DropByte {
    fn drop(*self) {}
}

pub fn main() -> i32 {
    let b = 5u8.as(DropByte);
    let bv = b'bitvec;
    let _ = bv;
    0i32
}
"#,
        &["E2269"],
    );

    // p5: Raw pointer `*i32` must be rejected.
    assert_check_rejects(
        "i39_bitvec_pointer",
        r#"
pub fn main() -> i32 {
    var x = 1i32;
    let p = x.ref;
    let bv = p'bitvec;
    let _ = bv;
    0i32
}
"#,
        &["E2269"],
    );

    // Ordinary non-packed struct must be rejected.
    assert_check_rejects(
        "i39_bitvec_plain_struct",
        r#"
struct Plain { a: i32, b: i32 }

pub fn main() -> i32 {
    let s = Plain { a: 1i32, b: 2i32 };
    let bv = s'bitvec;
    let _ = bv;
    0i32
}
"#,
        &["E2269"],
    );

    // Regular (non-pattern) enum must be rejected.
    assert_check_rejects(
        "i39_bitvec_regular_enum",
        r#"
enum Color { red, green, blue }

pub fn main() -> i32 {
    let bv = Color.red'bitvec;
    let _ = bv;
    0i32
}
"#,
        &["E2269"],
    );
}

#[test]
fn issue_0039_bitvec_valid_pod_native() {
    let src = r#"
newtype Flags = u8;

^attrs.packed.bit
struct Bits8 {
    lo: BitVec<4>,
    hi: BitVec<4>,
}

pub fn main() -> i32 {
    let a: BitVec<8> = 0xA5u8'bitvec;
    if a.as(u8) != 0xA5u8 { return 1i32; }

    let f = 0x3Cu8.as(Flags);
    if f'bitvec.as(u8) != 0x3Cu8 { return 2i32; }

    let ch = 'A';
    if ch'bitvec.as(u32) != 65u32 { return 3i32; }

    let b = Bits8 { lo: 0x5u8'bitvec[0..4], hi: 0xAu8'bitvec[0..4] };
    if b'bitvec.as(u8) != 0xA5u8 { return 4i32; }

    0i32
}
"#;
    assert_eq!(
        build_and_run_opt("issue_0039_bitvec_pos", src, OptimizationLevel::O0),
        0
    );
    assert_eq!(
        build_and_run_opt("issue_0039_bitvec_pos", src, OptimizationLevel::O2),
        0
    );
}

#[test]
fn issue_0028_dyn_trait_soundness_rejected() {
    // D28-A1: Heterogeneous `*Self` parameter mix `db.same(da)` must be rejected at check.
    assert_check_rejects(
        "d28_a1_heterogeneous_ptr_self",
        r#"
trait Same {
    fn same(*self, other: *Self) -> i32;
}
struct A { x: i32 }
struct B { p: *i32, q: i64 }
impl Same for A {
    fn same(*self, other: *Self) -> i32 { self.x.* + other.x.* }
}
impl Same for B {
    fn same(*self, other: *Self) -> i32 { self.p.*.* + other.p.*.* }
}

pub fn main() -> i32 {
    let a = A { x: 1i32 };
    let v = 2i32;
    let b = B { p: v.ref, q: 3i64 };
    let da: *dyn Same = a.ref.dyn(Same);
    let db: *dyn Same = b.ref.dyn(Same);
    db.same(da)
}
"#,
        &["E2268"],
    );

    // D28-A2: Heterogeneous by-value `Self` parameter mix `db.same(da)` must be rejected at check.
    assert_check_rejects(
        "d28_a2_heterogeneous_val_self",
        r#"
trait SameVal {
    fn same(*self, other: Self) -> i32;
}
struct A { x: i32 }
struct B { p: *i32, q: i64 }
impl SameVal for A {
    fn same(*self, other: Self) -> i32 { self.x.* + other.x }
}
impl SameVal for B {
    fn same(*self, other: Self) -> i32 { self.p.*.* + other.p.* }
}

pub fn main() -> i32 {
    let a = A { x: 1i32 };
    let v = 2i32;
    let b = B { p: v.ref, q: 3i64 };
    let da: *dyn SameVal = a.ref.dyn(SameVal);
    let db: *dyn SameVal = b.ref.dyn(SameVal);
    db.same(da)
}
"#,
        &["E2268"],
    );

    // D28-B: `Sensor<c.ref>.ref.dyn(Reading)` carries non-empty `quote` environment and must NOT
    // silently erase to bare `*dyn Reading`.
    assert_check_rejects(
        "d28_b_erase_quote_env_to_bare_dyn",
        r#"
trait Reading { fn read(*self) -> i32; }
struct Cal { offset: i32 }
struct Sensor where quote cal: lift *Cal { value: i32 }
impl Reading for Sensor<cal> where quote cal: lift *Cal {
    fn read(*self) -> i32 { self.value.* + cal.offset.* }
}
fn show(r: *dyn Reading) -> i32 { r.read() }

pub fn main() -> i32 {
    let c = Cal { offset: 8i32 };
    let s = Sensor<c.ref> { value: 10i32 };
    show(s.ref.dyn(Reading))
}
"#,
        &["E2260"],
    );

    // D28-C: Generic method (`where T`) cannot be called via `dyn Gen`.
    assert_check_rejects(
        "d28_c_generic_method_on_dyn",
        r#"
trait Gen { fn id(*self, x: T) -> T where T; }
struct S {}
impl Gen for S { fn id(*self, x: T) -> T where T { x } }

pub fn main() -> i32 {
    let s = S {};
    let d: *dyn Gen = s.ref.dyn(Gen);
    d.id(42i32)
}
"#,
        &["E2268"],
    );

    // Comptime-parameterized method cannot be called via `dyn Trait`.
    assert_check_rejects(
        "d28_c_comptime_param_method_on_dyn",
        r#"
trait Scale { fn scale(*self, comptime k: i32) -> i32; }
struct S { v: i32 }
impl Scale for S { fn scale(*self, comptime k: i32) -> i32 { self.v.* * k } }

pub fn main() -> i32 {
    let s = S { v: 3i32 };
    let d: *dyn Scale = s.ref.dyn(Scale);
    d.scale(4i32)
}
"#,
        &["E2268"],
    );
}

#[test]
fn issue_0028_dyn_trait_valid_frontend_check() {
    // Borrowed `*dyn Reading` + contextual `%c *dyn Reading` (both empty-env and non-empty `quote` env)
    // + D28-D `Self`-returning `d.dup().code()` all pass frontend elaboration & verification cleanly.
    assert_check_ok(
        "d28_pos_bare_contextual_and_dup",
        r#"
trait Reading { fn read(*self) -> i32; }
struct Gauge { value: i32 }
impl Reading for Gauge { fn read(*self) -> i32 { self.value.* } }

struct Cal { offset: i32 }
struct Sensor where quote cal: lift *Cal { value: i32 }
impl Reading for Sensor<cal> where quote cal: lift *Cal {
    fn read(*self) -> i32 { self.value.* + cal.offset.* }
}

fn show_bare(r: *dyn Reading) -> i32 { r.read() }
fn relay_reading(reading: %c *dyn Reading) -> %c *dyn Reading where c: Type.vars.Closure {
    reading
}
fn read_contextual(reading: %c *dyn Reading) -> i32 where c: Type.vars.Closure {
    reading.read()
}

trait Dup {
    fn dup(*self) -> Self;
    fn code(*self) -> i32;
}
struct Item { n: i32 }
impl Dup for Item {
    fn dup(*self) -> Self { Item { n: self.n.* } }
    fn code(*self) -> i32 { self.n.* }
}

pub fn main() -> i32 {
    let g = Gauge { value: 27i32 };
    let view: *dyn Reading = g.ref.dyn(Reading);
    let other = view;
    let a = show_bare(view) + show_bare(other);
    let b = read_contextual(relay_reading(g.ref.dyn(Reading)));

    let c = Cal { offset: 8i32 };
    let s = Sensor<c.ref> { value: 10i32 };
    let d = read_contextual(relay_reading(s.ref.dyn(Reading)));

    let item = Item { n: 10i32 };
    let dup_dyn: *dyn Dup = item.ref.dyn(Dup);
    let e = dup_dyn.dup().code();

    a + b + d + e
}
"#,
    );
}

#[test]
fn issue_0338_bit_segments_require_a_total_representation_and_exact_width() {
    for (name, ty) in [
        ("character", "char"),
        ("record", "Record"),
        ("optional", "?u32"),
    ] {
        let src = format!(
            r#"
struct Record {{ value: u32 }}
pub fn decode(bits: BitVec<32>) -> bool {{
    bits match {{ 0b(_: {ty}) => true, _ => false }}
}}
"#
        );
        assert_check_rejects(name, &src, &["E2202", "bit segment", ty]);
    }
    for (name, pattern) in [
        ("wide", "0b(_: u16)"),
        ("short", "0b(_: u4)"),
        ("wide_suffix", "0b(_: u8) 1"),
        ("wide_prefix", "0b1 (_: u8)"),
        ("empty_input", "0b(_: u1)"),
    ] {
        let width = if name == "empty_input" { 0 } else { 8 };
        let src = format!(
            "pub fn f(bits: BitVec<{width}>) -> bool {{ bits match {{ {pattern} => true, _ => false }} }}"
        );
        assert_check_rejects(name, &src, &["E2202", "width"]);
    }
    assert_check_rejects(
        "enum_segment",
        r#"
^attrs.layout.base_type(u8)
^attrs.layout.width(8)
enum Packet { data: 0b10101010 (value: char) }
pub fn main() -> i32 { 0i32 }
"#,
        &["E2105", "bit segment", "char"],
    );
}

#[test]
fn issue_0338_alias_and_signed_segments_use_declared_widths() {
    let src = r#"
typealias High = i8;
fn decode(bits: BitVec<16>) -> i32 {
    bits match {
        0b(hi: High) (lo: u8) => hi.as(i32) + lo.as(i32),
    }
}
fn has_prefix(bits: BitVec<8>) -> bool {
    bits match {
        0b<0b0010'bitvec> (_: u4) => true,
        _ => false,
    }
}
fn main() -> i32 {
    if has_prefix(0x2b) and not has_prefix(0x3b) { decode(0xff2b) } else { 0i32 }
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(build_and_run_opt("signed_segments", src, opt), 42);
    }
}

#[test]
fn bit_segment_coverage_respects_guards_and_negation() {
    for pattern in ["not (0b10 (_: u2))", "0b((n if n > 0u4): u4)"] {
        let src =
            format!("pub fn f(bits: BitVec<4>) -> bool {{ bits match {{ {pattern} => true }} }}");
        assert_check_rejects("segment_not_exhaustive", &src, &["E2301", "non-exhaustive"]);
    }
    assert_check_ok(
        "segment_complement",
        r#"
pub fn f(bits: BitVec<8>) -> bool {
    bits match {
        not (0b01 (_: u4) 11) => false,
        0b01 (_: u4) 11 => true,
    }
}
"#,
    );
}

#[test]
fn issue_0339_ref_patterns_read_each_pointer_layer() {
    let src = r#"
fn read(p: *T) -> T where T :- Copy {
    p match { ref value => value }
}
fn nested(pp: **i32) -> i32 {
    pp match { ref (ref value) => value }
}
fn choose(p: *bool) -> i32 {
    p match { ref true => 1i32, ref false => 2i32 }
}
pub fn main() -> i32 {
    var x: i32 = 10;
    var p = x.ref;
    var pair = (9i32, 10i32);
    var yes = true;
    var no = false;
    let ref (a, b) = pair.ref;
    read(p) + nested(p.ref) + a + b + choose(yes.ref) + choose(no.ref)
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(build_and_run_opt("ref_match", src, opt), 42);
    }
}

#[test]
fn issue_0339_ref_patterns_require_copy_and_coverage() {
    assert_check_rejects(
        "ref_non_pointer",
        "pub fn bad(x: bool) -> bool { x match { ref v => v } }",
        &["E2226"],
    );
    assert_check_rejects(
        "ref_non_copy",
        r#"
struct Ticket { flag: bool }
impl Drop for Ticket { fn drop(*self) {} }
pub fn bad(p: *Ticket) -> Ticket { p match { ref v => v } }
"#,
        &["E2227", "Copy"],
    );
    assert_check_rejects(
        "ref_unbounded",
        "pub fn bad(p: *T) -> T where T { p match { ref v => v } }",
        &["E2227", "Copy"],
    );
    assert_check_rejects(
        "ref_partial",
        "pub fn bad(p: *bool) -> i32 { p match { ref true => 1i32 } }",
        &["E2301"],
    );
}

#[test]
fn issue_0340_wrapper_patterns_validate_the_scrutinee_and_row() {
    for (name, pat, message) in [
        ("some", "v?", "optional scrutinee"),
        ("null", "null", "optional scrutinee"),
        ("ok", "v!", "error result"),
        ("err", "error _", "error result"),
    ] {
        assert_check_rejects(
            name,
            &format!("pub fn bad(x: bool) -> i32 {{ x match {{ {pat} => 1i32, _ => 0i32 }} }}"),
            &["E2236", message],
        );
    }
    for row in ["FirstErr", "[FirstErr, SecondErr]"] {
        assert_check_rejects(
            "wrong_owner",
            &format!(
                r#"
enum FirstErr {{ Bad(i32) }}
enum SecondErr {{ Bad(i32) }}
enum OtherErr {{ Bad(i32) }}
pub fn bad(x: !{row} i32) -> i32 {{
    x match {{
        v! => v,
        error OtherErr.Bad(v) => v,
        error _ => 0i32,
    }}
}}
"#
            ),
            &["E2243", "error row"],
        );
    }
    assert_check_rejects(
        "foreign_instance",
        r#"
enum RouteErr where T: Type { Bad(T) }
pub fn bad(x: !RouteErr<u8> i32) -> i32 {
    x match {
        v! => v,
        error RouteErr<u32>.Bad(_) => 1i32,
        error _ => 0i32,
    }
}
"#,
        &["E2243", "error row"],
    );
    assert_check_ok(
        "matching_owner",
        r#"
enum FirstErr { Bad(i32) }
enum SecondErr { Bad(i32) }
pub fn good(x: ![FirstErr, SecondErr] i32) -> i32 {
    x match {
        v! => v,
        error SecondErr.Bad(v) => v,
        error FirstErr.Bad(v) => v,
    }
}
"#,
    );
}

#[test]
fn issue_0340_channel_uses_direct_mutex_guard() {
    let src = r#"
use std.sync.mpsc;
pub fn main() -> i32 {
    let (tx, rx) = mpsc.channel<i32>();
    tx.send(42i32) match {
        _! => {},
        error _ => return 1i32,
    }
    rx.recv() match { v! => v, error _ => 2i32 }
}
"#;
    assert_check_ok("channel_direct_guard", src);
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(build_and_run_opt("channel_direct_guard", src, opt), 42);
    }
}

#[test]
fn issue_0341_destructuring_requires_matching_shape() {
    for (name, input, pattern, message) in [
        ("scalar_tuple", "true", "(a, b)", "tuple pattern requires"),
        ("scalar_list", "true", "[a, b]", "list pattern requires"),
        ("empty_list", "1i32", "[]", "list pattern requires"),
        (
            "short_tuple",
            "(1i32, 2i32, 3i32)",
            "(a, b)",
            "scrutinee has 3",
        ),
        ("long_tuple", "(1i32, 2i32)", "(a, b, c)", "scrutinee has 2"),
    ] {
        assert_check_rejects(
            name,
            &format!("pub fn bad() -> i32 {{ let {pattern} = {input}; 1i32 }}"),
            &["E2236", message],
        );
    }
    assert_check_ok(
        "nested_pair",
        "pub fn good() -> i32 { let ((a, b), c) = ((1i32, 2i32), 3i32); a + b + c }",
    );
}

#[test]
fn issue_0341_enumerate_destructures_each_element() {
    let src = r#"
pub fn main() -> i32 {
    let pairs = ((10i32, 11i32), (12i32, 9i32));
    var total = 0i32;
    inline for (a, b) in pairs'tuple_enumerate {
        total = total + a + b;
    }
    total
}
"#;
    assert_eq!(
        build_and_run_opt("enumerated_pairs", src, OptimizationLevel::O0),
        42
    );
}

#[test]
fn issue_0342_explicit_pattern_owners_must_match() {
    assert_check_rejects(
        "wrong_struct",
        r#"
struct Meters { val: i32 }
struct Seconds { val: i32 }
pub fn bad(m: Meters) -> i32 { let Seconds { val } = m; val }
"#,
        &["E2202", "Seconds", "Meters"],
    );
    assert_check_rejects(
        "wrong_variant",
        r#"
enum Color { red(i32), blue(i32) }
enum Signal { blue(i32), red(i32) }
pub fn bad(c: Color) -> i32 { c match { Signal.red(v) => v, _ => 0i32 } }
"#,
        &["E2202", "Signal", "Color"],
    );
    assert_check_rejects(
        "wrong_unit",
        r#"
enum Color { red, blue }
enum Signal { blue, red }
pub fn bad(c: Color) -> i32 { c match { Signal.red => 1i32, _ => 0i32 } }
"#,
        &["E2202", "Signal", "Color"],
    );
    assert_check_ok(
        "matching_struct",
        r#"
struct Meters { val: i32 }
typealias Distance = Meters;
pub fn good(m: Meters) -> i32 { let Distance { val } = m; val }
"#,
    );
}

#[test]
fn issue_0342_qualified_pattern_owners_preserve_module_identity() {
    let source = r#"
mod left {
    pub struct Point { pub x: i32 }
    pub enum Color { red(i32), blue }
}
mod right {
    pub struct Point { pub x: i32 }
    pub enum Color { red(i32), blue }
}
pub fn point(p: left.Point) -> i32 { let left.Point { x } = p; x }
pub fn color(c: left.Color) -> i32 {
    c match { left.Color.red(x) => x, _ => 0i32 }
}
"#;
    assert_check_ok("qualified_owner", source);
    assert_check_rejects(
        "foreign_point",
        &source.replace("let left.Point", "let right.Point"),
        &["E2202"],
    );
    assert_check_rejects(
        "foreign_color",
        &source.replace("left.Color.red", "right.Color.red"),
        &["E2202"],
    );
}

#[test]
fn issue_0342_applied_owner_checks_type_arguments() {
    let source = r#"
struct Value where T: Type { x: T }
enum Choice where T: Type { one(T), empty }
pub fn take(v: Value<i32>) -> i32 { let Value<i32> { x } = v; x }
pub fn pick(c: Choice<i32>) -> i32 {
    c match { Choice<i32>.one(x) => x, _ => 0i32 }
}
"#;
    assert_check_ok("applied_owner", source);
    assert_check_rejects(
        "foreign_value",
        &source.replace("let Value<i32>", "let Value<u32>"),
        &["E2202"],
    );
    assert_check_rejects(
        "foreign_choice",
        &source.replace("Choice<i32>.one", "Choice<u32>.one"),
        &["E2202"],
    );
}

#[test]
fn tuple_pointer_preserves_inferred_nominal_identity() {
    let src = r#"
typealias Pair = Tuple<i32, i32>;
fn sum(p: *Pair) -> i32 {
    let ref (x, y) = p;
    x + y
}
fn nested(p: *Tuple<Pair, i32>) -> i32 {
    let ref ((x, y), z) = p;
    x + y + z
}
pub fn main() -> i32 {
    var pair = (9i32, 10i32);
    var outer = ((10i32, 11i32), 2i32);
    sum(pair.ref) + nested(outer.ref)
}
"#;
    assert_check_ok("tuple_pointer", src);
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(build_and_run_opt("tuple_pointer", src, opt), 42);
    }
    for (tag, ty) in [
        ("signedness", "Tuple<i32, u32>"),
        ("arity", "Tuple<i32, i32, i32>"),
        ("optional", "Tuple<i32, ?i32>"),
    ] {
        assert_check_rejects(
            tag,
            &format!(
                r#"
fn consume(p: *{ty}) -> i32 {{ 0i32 }}
pub fn main() -> i32 {{
    var pair = (9i32, 10i32);
    consume(pair.ref)
}}
"#
            ),
            &["E2202"],
        );
    }
}

#[test]
fn inferred_tuple_keeps_linear_field_obligations() {
    let src = r#"
struct Token { id: i32 }
impl Linear for Token {}
pub fn main() -> i32 {
    let pair = (Token { id: 40i32 }, 2i32);
    let (Token { id }, n) = pair;
    id + n
}
"#;
    assert_check_ok("consume_tuple_fields", src);
    assert_check_rejects(
        "discard_tuple_field",
        &src.replace("(Token { id }, n)", "(_, n)")
            .replace("id + n", "n"),
        &["E7409"],
    );
}

#[test]
fn issue_0348_packed_conversions_respect_resource_contracts() {
    for (name, protocol) in [
        ("linear", "impl Linear for Packet {}"),
        ("drop", "impl Drop for Packet { fn drop(*self) {} }"),
    ] {
        for (direction, conversion) in [
            ("encode", "pub fn encode(x: Packet) -> u8 { x.as(u8) }"),
            (
                "decode",
                "pub fn decode(x: BitVec<8>) -> Packet { x.as(Packet) }",
            ),
            (
                "optional",
                "pub fn decode(x: ?u8) -> ?Packet { x.as(?Packet) }",
            ),
        ] {
            let src = format!(
                "^attrs.packed.bit struct Packet {{ value: u8 }}\n{protocol}\n{conversion}"
            );
            assert_check_rejects(
                &format!("{name}_{direction}"),
                &src,
                &["E2269", "packed bit conversion"],
            );
        }
    }
}

#[test]
fn issue_0348_packed_conversions_respect_nested_field_access() {
    let defs = r#"
mod wire {
    ^attrs.packed.bit
    pub struct Byte { private value: u8, }
    pub fn decode(x: u8) -> Byte { x.as(Byte) }
    pub fn encode(x: Byte) -> u8 { x.as(u8) }
}
^attrs.packed.bit
struct Packet { byte: wire.Byte, }
"#;
    for (name, conversion) in [
        (
            "private_decode",
            "pub fn f(x: u8) -> wire.Byte { x.as(wire.Byte) }",
        ),
        (
            "private_encode",
            "pub fn f(x: wire.Byte) -> u8 { x.as(u8) }",
        ),
        (
            "private_bits",
            "pub fn f(x: wire.Byte) -> BitVec<8> { x'bitvec }",
        ),
        (
            "nested_decode",
            "pub fn f(x: u8) -> Packet { x.as(Packet) }",
        ),
    ] {
        assert_check_rejects(name, &format!("{defs}\n{conversion}"), &["E2271", "value"]);
    }
    let src = format!("{defs}\npub fn main() -> i32 {{ wire.encode(wire.decode(42u8)).as(i32) }}");
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(build_and_run_opt("packed_owner", &src, opt), 42);
    }
}

#[test]
fn issue_0348_packed_resource_checks_use_the_selected_instance() {
    let defs = r#"
struct Managed {}
struct Plain {}
^attrs.packed.bit
struct Packet where Marker { value: u8, }
impl Drop for Packet<Managed> { fn drop(*self) {} }
"#;
    assert_check_rejects(
        "managed_packet",
        &format!("{defs} pub fn f(x: Packet<Managed>) -> u8 {{ x.as(u8) }}"),
        &["E2269"],
    );
    assert_check_ok(
        "plain_packet",
        &format!("{defs} pub fn f(x: u8) -> u8 {{ let p = x.as(Packet<Plain>); p'bitvec.as(u8) }}"),
    );
}

#[test]
fn borrowed_dyn_does_not_convey_ownership() {
    let src = r#"
trait Finish { fn finish(self) -> i32; }
struct Gauge { value: i32 }
impl Finish for Gauge { fn finish(self) -> i32 { self.value } }
fn main() -> i32 {
    let g = Gauge { value: 21i32 };
    let d: *dyn Finish = g.ref.dyn(Finish);
    d.finish()
}
"#;
    assert_check_rejects(
        "borrowed_dyn_consume",
        src,
        &["E2268", "borrowed dynamic interface"],
    );
    let without_storage = src.replace("g.ref.dyn", "g.dyn");
    assert_check_rejects(
        "dyn_without_storage",
        &without_storage,
        &["E2268", "explicit storage"],
    );
    let escaping = r#"
trait Reading { fn read(*self) -> i32; }
struct Gauge { value: i32 }
impl Reading for Gauge { fn read(*self) -> i32 { self.value.* } }
fn escape() -> *dyn Reading {
    let local = Gauge { value: 21i32 };
    local.ref.dyn(Reading)
}
fn main() -> i32 { 0i32 }
"#;
    assert_check_rejects("dyn_view_escape", escaping, &["E7306"]);
    let wrong_owner = src.replace("*dyn Finish", "dyn Finish");
    assert_check_rejects("borrowed_dyn_to_owner", &wrong_owner, &["type mismatch"]);
}

#[test]
fn borrowed_dyn_is_neither_a_thin_c_pointer_nor_a_copy_of_the_object() {
    let src = r#"
trait Reading { fn read(*self) -> i32; }
fn take(r: *dyn Reading) -> dyn Reading { r.* }
fn main() -> i32 { 0i32 }
"#;
    assert_check_rejects("dyn_read_owner", src, &["E2225", "Copy"]);
    let ffi = r#"
trait Reading { fn read(*self) -> i32; }
^attrs.abi(.c)
fn foreign(r: *dyn Reading) -> i32 { 0i32 }
fn main() -> i32 { 0i32 }
"#;
    assert_check_rejects("dyn_c_pointer", ffi, &["non-C-ABI", "dynamic interface"]);
    assert_check_rejects(
        "dyn_c_nullable",
        &ffi.replace("r: *dyn", "r: ?*dyn"),
        &["non-C-ABI", "nullable"],
    );
}

#[test]
fn borrowed_dyn_copy_leaves_cleanup_with_the_original() {
    let src = r#"
trait Reading { fn read(*self) -> i32; }
struct Gauge { count: *i32 }
impl Reading for Gauge { fn read(*self) -> i32 { self.count.*.* } }
impl Drop for Gauge {
    fn drop(*self) { self.count.*.* = self.count.*.* + 1i32; }
}
fn observe(r: *dyn Reading) -> usize { Type.size_of(*dyn Reading) }
fn main() -> i32 {
    var count = 0i32;
    let before = do {
        let g = Gauge { count: count.ref };
        let r = g.ref.dyn(Reading);
        let a = observe(r);
        let b = observe(r);
        if a != 2usize * Type.size_of(usize) or a != b { return 99i32; }
        count
    };
    10i32 * before + count
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(build_and_run_opt("borrowed_dyn_owner", src, opt), 1);
    }
}

#[test]
fn issue_0321_raw_intrinsic_requires_unsafe_and_builtin_restricted() {
    // 1. Safe user code cannot call raw `'intrinsic` (zeroed, raw_read, ptr_write).
    assert_check_rejects(
        "safe_user_intrinsic_zeroed",
        r#"
struct Ticket { id: i64 }
impl Linear for Ticket {}
fn forge() -> Ticket {
    target.Memory.zeroed'intrinsic().as(Ticket)
}
fn main() -> i32 {
    let t = forge();
    let Ticket { id } = t;
    id.as(i32)
}
"#,
        &["E2263", "unsafe"],
    );
    assert_check_rejects(
        "safe_user_intrinsic_ptr_write",
        r#"
fn mutate() -> i32 {
    let x: i32 = 1i32;
    let p: *i32 = x.ref;
    target.Memory.ptr_write'intrinsic(p, 42i32);
    x
}
fn main() -> i32 { mutate() }
"#,
        &["E2263", "unsafe"],
    );
    // 2. Intrinsic call without explicit `.as(T)` delivers `void`, not enclosing expected type.
    assert_check_rejects(
        "unsafe_intrinsic_missing_as",
        r#"
unsafe fn bad_read(addr: usize) -> i32 {
    target.Memory.raw_read'intrinsic(addr)
}
fn main() -> i32 { 0i32 }
"#,
        &["E2202", "expected `i32`", "found `void`"],
    );
    // 3. Direct `.op'builtin(...)` calls are forbidden in user packages.
    assert_check_rejects(
        "user_direct_builtin_call",
        r#"
fn main() -> i32 {
    let x: i32 = .unknown_op'builtin(1i32, 2i32);
    x
}
"#,
        &["E2263", "builtin packages"],
    );
}

#[test]
fn issue_0324_dyn_as_and_dyn_casts_validate_generic_args_and_context() {
    // 1. `.as(*dyn Producer<*i32>)` and `.as(dyn Producer<*i32>)` must reject mismatched generic args.
    assert_check_rejects(
        "dyn_as_generic_args_mismatch",
        r#"
trait Producer where T {
    fn get(*self) -> T;
}
struct AddrSource { addr: u64 }
impl Producer<u64> for AddrSource {
    fn get(*self) -> u64 { self.*.addr }
}
fn main() -> i32 {
    let src = AddrSource { addr: 0xDEAD_BEEFu64 };
    let d_u64 = src.ref.dyn(Producer<u64>);
    let d_ptr = d_u64.as(*dyn Producer<*i32>);
    d_ptr.get().*
}
"#,
        &["E2202", "expected `*i32`", "found `u64`"],
    );
    // 2. `.as(dyn Reading)` must not erase `%c` closure context.
    assert_check_rejects(
        "dyn_as_context_erasure",
        r#"
trait Reading { fn value(*self) -> i32; }
fn erase_context(r: %c *dyn Reading) -> *dyn Reading
where c: Type.vars.Closure
{
    r.as(*dyn Reading)
}
fn main() -> i32 { 0i32 }
"#,
        &["E2237", "closure context"],
    );
    // 3. `.dyn(Producer<*i32>)` on `*dyn Producer<u64>` must check generic args.
    assert_check_rejects(
        "dyn_op_generic_args_mismatch",
        r#"
trait Producer where T {
    fn get(*self) -> T;
}
struct AddrSource { addr: u64 }
impl Producer<u64> for AddrSource {
    fn get(*self) -> u64 { self.*.addr }
}
fn main() -> i32 {
    let src = AddrSource { addr: 0xDEAD_BEEFu64 };
    let d_u64 = src.ref.dyn(Producer<u64>);
    let d_ptr = d_u64.dyn(Producer<*i32>);
    d_ptr.get().*
}
"#,
        &["E2237"],
    );
    // 4. Direct call on `*dyn Producer<u64>` must bind `T = u64` from the trait object,
    //    rejecting an incompatible expected return type `*i32`.
    assert_check_rejects(
        "dyn_call_binds_trait_args",
        r#"
trait Producer where T {
    fn get(*self) -> T;
}
struct AddrSource { addr: u64 }
impl Producer<u64> for AddrSource {
    fn get(*self) -> u64 { self.*.addr }
}
fn main() -> i32 {
    let src = AddrSource { addr: 0xDEAD_BEEFu64 };
    let d_u64: *dyn Producer<u64> = src.ref.dyn(Producer<u64>);
    let forged: *i32 = d_u64.get();
    forged.*
}
"#,
        &["E2202", "expected `*i32`", "found `u64`"],
    );
    // 5. Reject stripping `*` (`*dyn -> dyn`) or fabricating bare `dyn` from concrete pointer (DR-0007).
    assert_check_rejects(
        "dyn_as_strips_pointer",
        r#"
trait Producer where T {
    fn get(*self) -> T;
}
struct ValSource { val: u64 }
impl Producer<u64> for ValSource {
    fn get(*self) -> u64 { self.*.val }
}
fn main() -> i32 {
    let src = ValSource { val: 42u64 };
    let d1 = src.ref.dyn(Producer<u64>);
    let bad: dyn Producer<u64> = d1.as(dyn Producer<u64>);
    bad.get().as(i32)
}
"#,
        &["E2268", "explicit storage"],
    );
    assert_check_rejects(
        "concrete_ptr_as_bare_dyn",
        r#"
trait Producer where T {
    fn get(*self) -> T;
}
struct ValSource { val: u64 }
impl Producer<u64> for ValSource {
    fn get(*self) -> u64 { self.*.val }
}
fn main() -> i32 {
    let src = ValSource { val: 42u64 };
    let bad: dyn Producer<u64> = src.ref.as(dyn Producer<u64>);
    bad.get().as(i32)
}
"#,
        &["E2268", "explicit storage"],
    );
    // 6. Positive control: matching generic args `.as(*dyn Producer<u64>)` succeeds.
    let positive = r#"
trait Producer where T {
    fn get(*self) -> T;
}
struct ValSource { val: u64 }
impl Producer<u64> for ValSource {
    fn get(*self) -> u64 { self.*.val }
}
fn main() -> i32 {
    let src = ValSource { val: 42u64 };
    let d1 = src.ref.dyn(Producer<u64>);
    let d2 = d1.as(*dyn Producer<u64>);
    d2.get().as(i32)
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(build_and_run_opt("dyn_as_same_generic_args", positive, opt), 42);
    }
}

#[test]
fn issue_0342_dr0020_struct_pattern_omission_visibility_and_linear_encapsulation() {
    // 1. Owning by-value destructuring with an omitted private field must fail (`E2271`),
    //    even for a non-Linear struct.
    assert_check_rejects(
        "owning_struct_omits_private_field",
        r#"
mod secret {
    pub struct Boxed {
        pub visible: i32,
        private hidden: i32,
    }
    pub fn make() -> Boxed { Boxed { visible: 1i32, hidden: 2i32 } }
}
fn main() -> i32 {
    let b = secret.make();
    let secret.Boxed { visible } = b;
    visible
}
"#,
        &["E2271", "hidden", "private"],
    );

    // 2. Owning destructuring of a `Linear` struct cannot omit fields or use `...` (`E7409`).
    assert_check_rejects(
        "owning_linear_struct_silent_omission",
        r#"
struct TxToken { id: i32 }
impl Linear for TxToken {}
fn main() -> i32 {
    let tok = TxToken { id: 99i32 };
    let TxToken {} = tok;
    42i32
}
"#,
        &["E7409", "cannot omit field `id`"],
    );
    assert_check_rejects(
        "owning_linear_struct_rest_wildcard",
        r#"
struct TxToken { id: i32 }
impl Linear for TxToken {}
fn main() -> i32 {
    let tok = TxToken { id: 99i32 };
    let TxToken { ... } = tok;
    42i32
}
"#,
        &["E7409", "cannot use `...`"],
    );
    assert_check_rejects(
        "owning_linear_struct_empty_anon_braces",
        r#"
mod secret {
    pub struct TxToken { private id: i32 }
    impl Linear for TxToken {}
    pub fn mint() -> TxToken { TxToken { id: 99i32 } }
}
fn main() -> i32 {
    let tok = secret.mint();
    let {} = tok;
    42i32
}
"#,
        &["E2271", "id", "private"],
    );
    // Second-order bypasses via `as whole` wrapping `and ... is ...`, `not`, or guard expressions.
    assert_check_rejects(
        "owning_linear_struct_under_as_whole_then",
        r#"
mod secret {
    pub struct TxToken { private id: i32 }
    impl Linear for TxToken {}
    pub fn mint() -> TxToken { TxToken { id: 99i32 } }
}
fn main() -> i32 {
    let tok = secret.mint();
    let (_ and tok is secret.TxToken {}) as _w = 0i32;
    42i32
}
"#,
        &["E2271", "id", "private"],
    );
    assert_check_rejects(
        "owning_linear_struct_under_as_whole_guard",
        r#"
struct TxToken { id: i32 }
impl Linear for TxToken {}
fn main() -> i32 {
    let tok = TxToken { id: 99i32 };
    let (_ if do { let TxToken {} = tok; true }) as _w = 0i32;
    42i32
}
"#,
        &["E7409", "cannot omit field `id`"],
    );

    // 3. Positive control (DR-0020 Option A): observational patterns (`as whole` and `*S`)
    //    allow matching public fields while omitting private fields on both plain and Linear structs.
    let observational = r#"
mod secret {
    pub struct Packet {
        pub tag: i32,
        private secret_id: i32,
    }
    impl Linear for Packet {}
    pub fn mint(tag: i32) -> Packet { Packet { tag, secret_id: 40i32 } }
    pub fn finish(p: Packet) -> i32 {
        let Packet { tag, secret_id } = p;
        tag + secret_id
    }
}
fn main() -> i32 {
    let p = secret.mint(2i32);
    let ok = p.ref match {
        { tag: ref 2i32 } => true,
        _ => false,
    };
    let { tag } as whole = p;
    if ok and tag == 2i32 {
        secret.finish(whole)
    } else {
        let _ = secret.finish(whole);
        0i32
    }
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(build_and_run_opt("dr0020_observational_pattern", observational, opt), 42);
    }
}

#[test]
fn issue_0273_variant_pattern_view_struct_payload_enforces_field_visibility() {
    assert_check_rejects(
        "variant_view_private_vec_fields",
        r#"
use std.collections.Vec;

enum PeekTag { peek }
pure comptime fn peek_view(tag: Symbol) -> Type { *Vec<u64> }

struct VecPeek { v: *Vec<u64> }
impl VariantPatternView for VecPeek {
    assoc Tag: Type = PeekTag;
    assoc View: pure comptime fn(Symbol) -> Type = peek_view;
    fn variant_pattern_view_tag(*self) -> PeekTag { PeekTag.peek }
    fn variant_pattern_view_payload(*self, comptime tag: Symbol) -> *Vec<u64> { self.v.* }
}

fn main() -> i32 {
    var v = Vec<u64>.new();
    v.push(42u64);
    let pk = VecPeek { v: v.ref };
    pk match {
        .peek { raw_addr, raw_len, ... } => {
            raw_addr.* = 1usize;
            raw_len.* = 1usize;
        },
        _ => {},
    };
    v[0].*.as(i32)
}
"#,
        &["E2271", "raw_addr"],
    );
}

#[test]
fn issue_0247_union_struct_pattern_requires_unsafe() {
    assert_check_rejects(
        "union_ptr_pattern_safe",
        r#"
union EvilPtr {
    ptr: *u64,
    addr: usize,
}
fn main() -> i32 {
    let u = EvilPtr { addr: 0x4141414141414141usize };
    let EvilPtr { ptr } = u.ref;
    ptr.*.*.as(i32)
}
"#,
        &["E2272", "union `EvilPtr`", "unsafe"],
    );
    assert_check_rejects(
        "union_by_value_pattern_safe",
        r#"
union EvilPtr {
    addr: usize,
    ptr: *u64,
}
fn main() -> i32 {
    let u = EvilPtr { addr: 0x4141414141414141usize };
    let EvilPtr { ptr } = u;
    ptr.*.as(i32)
}
"#,
        &["E2272", "union `EvilPtr`", "unsafe"],
    );
}

#[test]
fn issue_0272_inherent_method_resolution_enforces_visibility() {
    assert_check_rejects(
        "oncelock_package_private_finish_init",
        r#"
use std.sync.OnceLock;
fn main() -> i32 {
    let cell = OnceLock<u64>.new();
    cell.finish_init(2u32);
    0i32
}
"#,
        &["E2271", "finish_init", "package-private"],
    );
    assert_check_rejects(
        "private_static_inherent_method",
        r#"
mod vault {
    pub struct Secret { private val: u64 }
    impl Secret {
        private fn make_secret() -> Self { Secret { val: 42u64 } }
    }
}
fn main() -> i32 {
    let _ = vault.Secret.make_secret();
    0i32
}
"#,
        &["E2271", "make_secret", "private"],
    );
    assert_check_rejects(
        "private_receiver_inherent_method",
        r#"
mod vault {
    pub struct Secret { private val: u64 }
    impl Secret {
        pub fn make() -> Self { Secret { val: 42u64 } }
        private fn read_secret(*self) -> u64 { self.val.* }
    }
}
fn main() -> i32 {
    let s = vault.Secret.make();
    s.read_secret().as(i32)
}
"#,
        &["E2271", "read_secret", "private"],
    );
    assert_check_rejects(
        "vec_package_private_reserve_slow",
        r#"
use std.collections.Vec;
fn main() -> i32 {
    var v = Vec<u64>.new();
    let _ = v.reserve_slow(0usize, 0usize, 4usize) ! { _ => {} };
    0i32
}
"#,
        &["E2271", "reserve_slow", "package-private"],
    );
}

#[test]
fn issue_0278_pattern_then_and_guard_check_and_propagate_effect_rows() {
    assert_check_rejects(
        "then_pattern_undeclared_effect",
        r#"
effect ping() -> i32;
fn supposedly_pure() -> i32 {
    1i32 match {
        _ and do { let x = ping(); x > 0i32 } is _ => 42i32,
    }
}
fn main() -> i32 { supposedly_pure() }
"#,
        &["E2243", "ping"],
    );
    assert_check_rejects(
        "nested_guard_undeclared_effect",
        r#"
effect ping() -> i32;
fn bad() -> i32 {
    (1i32, 2i32) match {
        (1i32, _ if do { let _ = ping(); true }) => 42i32,
        _ => 1i32,
    }
}
fn main() -> i32 { bad() }
"#,
        &["E2243", "ping"],
    );
    assert_check_rejects(
        "let_then_undeclared_effect",
        r#"
effect ping() -> i32;
fn bad() -> i32 {
    let _ and do { let _ = ping(); true } is _ = 1i32;
    42i32
}
fn main() -> i32 { bad() }
"#,
        &["E2243", "ping"],
    );
    assert_check_rejects(
        "top_level_guard_undeclared_effect",
        r#"
effect ping() -> i32;
fn bad() -> i32 {
    1i32 match {
        _ if do { let _ = ping(); true } => 42i32,
        _ => 0i32,
    }
}
fn main() -> i32 { bad() }
"#,
        &["E2243", "ping"],
    );
    // Positive control: handled effect inside `Then` pattern runs under `# { ping() => resume(...) }`.
    let positive = r#"
effect ping() -> i32;
fn main() -> i32 {
    do {
        1i32 match {
            _ and do { let x = ping(); x > 0i32 } is true => 42i32,
            _ => 0i32,
        }
    }# {
        ping() => resume(1i32),
    }
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(build_and_run_opt("handled_then_pattern_effect", positive, opt), 42);
    }
}

#[test]
fn issue_0290_const_and_static_reject_linear_types() {
    assert_check_rejects(
        "module_const_linear",
        r#"
struct MustUse { tag: i32 }
impl Linear for MustUse {}
const C_LIN: MustUse = MustUse { tag: 21i32 };
fn main() -> i32 { 0i32 }
"#,
        &["E7404", "Linear"],
    );
    assert_check_rejects(
        "module_static_linear",
        r#"
struct MustUse { tag: i32 }
impl Linear for MustUse {}
static S_LIN: MustUse = MustUse { tag: 99i32 };
fn main() -> i32 { 0i32 }
"#,
        &["E7404", "Linear"],
    );
    assert_check_rejects(
        "local_const_linear",
        r#"
struct MustUse { tag: i32 }
impl Linear for MustUse {}
fn main() -> i32 {
    const L_LIN: MustUse = MustUse { tag: 7i32 };
    let MustUse { tag } = L_LIN;
    tag
}
"#,
        &["E7404", "Linear"],
    );
}

#[test]
fn issue_0348_dr0021_newtype_repr_visibility_and_linear_drop_safety() {
    // 1. Default `pub newtype` keeps its representation private to its defining module (`E2271`).
    assert_check_rejects(
        "newtype_private_repr_wrap_cross_mod",
        r#"
mod ids {
    pub newtype NonZeroU32 = u32;
}
fn main() -> i32 {
    let _ = 0u32.as(ids.NonZeroU32);
    0i32
}
"#,
        &["E2271", "NonZeroU32", "private to its defining module"],
    );
    assert_check_rejects(
        "newtype_private_repr_call_ctor_cross_mod",
        r#"
mod ids {
    pub newtype NonZeroU32 = u32;
}
fn main() -> i32 {
    let _ = ids.NonZeroU32(0u32);
    0i32
}
"#,
        &["E2271", "NonZeroU32", "private to its defining module"],
    );

    // 2. Cross-module `Linear` newtype cannot be forged or destroyed via `.as(...)`, even with `= pub`.
    assert_check_rejects(
        "newtype_linear_forge_cross_mod",
        r#"
mod secret {
    pub newtype TxToken = pub i32;
    impl Linear for TxToken {}
    pub fn consume(t: TxToken) -> i32 { t.as(i32) }
}
fn main() -> i32 {
    let forged = 42i32.as(secret.TxToken);
    secret.consume(forged)
}
"#,
        &["E2271", "Linear", "TxToken"],
    );
    assert_check_rejects(
        "newtype_linear_destroy_cross_mod",
        r#"
mod secret {
    pub newtype TxToken = i32;
    impl Linear for TxToken {}
    pub fn mint() -> TxToken { 42i32.as(TxToken) }
}
fn main() -> i32 {
    let tok = secret.mint();
    tok.as(i32)
}
"#,
        &["E2271", "Linear", "TxToken"],
    );

    // 3. Safe `.as(Underlying)` unwrap of a `Drop` newtype is rejected (`E2269`).
    assert_check_rejects(
        "newtype_drop_safe_unwrap",
        r#"
newtype Guard = i32;
impl Drop for Guard {
    fn drop(*self) -> void { builtin.control.runtime_abort(); }
}
fn main() -> i32 {
    let g = 42i32.as(Guard);
    g.as(i32)
}
"#,
        &["E2269", "Drop", "Guard"],
    );

    // 4. Positive controls: `= pub Underlying` allows cross-module transparent `.as(...)`,
    //    and defining-module methods can wrap/unwrap a private `Linear` newtype.
    let positive = r#"
mod ids {
    pub newtype UserId = pub u64;
}
mod secret {
    pub newtype TxToken = i32;
    impl Linear for TxToken {}
    pub fn mint(v: i32) -> TxToken { v.as(TxToken) }
    pub fn consume(t: TxToken) -> i32 { t.as(i32) }
}
fn main() -> i32 {
    let uid: ids.UserId = 10u64.as(ids.UserId);
    let tok = secret.mint(32i32);
    uid.as(u64).as(i32) + secret.consume(tok)
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(build_and_run_opt("dr0021_newtype_positive", positive, opt), 42);
    }
}

#[test]
fn issue_0237_positive_copy_check_rejects_non_copy_compound_and_generic_deref() {
    // 1. `!MyErr LinTok` and `!MyErr Vec<u64>` must reject `p.*` with `E2225`.
    assert_check_rejects(
        "issue_0237_err_linear_deref",
        r#"
struct LinTok { v: i64 }
impl Linear for LinTok {}
struct MyErr {}
impl Copy for MyErr {}
fn main() -> i32 {
    let r1: !MyErr LinTok = LinTok { v: 1i64 };
    let r2 = do { let p = r1.ref; p.* };
    let _ = r1 match { LinTok { v }! => v, error _ => 0i64 };
    let _ = r2 match { LinTok { v }! => v, error _ => 0i64 };
    0i32
}
"#,
        &["E2225", "Copy"],
    );
    assert_check_rejects(
        "issue_0237_err_vec_deref",
        r#"
use std.collections.Vec;
struct MyErr {}
impl Copy for MyErr {}
fn main() -> i32 {
    let v = Vec<u64>.new();
    let r1: !MyErr Vec<u64> = v;
    let _r2 = do { let p = r1.ref; p.* };
    0i32
}
"#,
        &["E2225", "Copy"],
    );

    // 2. `Array<DropTok, 1>` must reject `p.*` with `E2225`.
    assert_check_rejects(
        "issue_0237_array_drop_deref",
        r#"
struct DropTok { id: i32 }
impl Drop for DropTok { fn drop(*self) -> void {} }
fn main() -> i32 {
    let arr: Array<DropTok, 1> = [DropTok { id: 1i32 }];
    let _dup = arr.ref.*;
    0i32
}
"#,
        &["E2225", "Copy"],
    );

    // 3. Closure capturing a non-`Copy` value must reject `p.*` with `E2225`.
    assert_check_rejects(
        "issue_0237_closure_non_copy_deref",
        r#"
struct DropTok { id: i32 }
impl Drop for DropTok { fn drop(*self) -> void {} }
fn main() -> i32 {
    let tok = DropTok { id: 7i32 };
    let f = |x: i32| -> i32 { let _ = tok; x };
    let _g = f.ref.*;
    0i32
}
"#,
        &["E2225", "Copy"],
    );

    // 4. Generic `Wrap<T>` without `Copy` bound (or with `T :- Linear`) must reject `p.*`.
    assert_check_rejects(
        "issue_0237_generic_wrap_linear_deref",
        r#"
struct Wrap where T { inner: T }
impl Copy for Wrap<T> where T :- Copy {}
fn clone_wrap(x: Wrap<T>) -> Wrap<T> where T, requires T :- Linear {
    let p = x.ref;
    let _dup = p.*;
    x
}
fn main() -> i32 { 0i32 }
"#,
        &["E2225", "Copy"],
    );

    // 5. `ref` pattern on `*!MyErr DropTok` must reject with `E2227`.
    assert_check_rejects(
        "issue_0237_ref_pat_err_drop",
        r#"
struct DropTok { id: i32 }
impl Drop for DropTok { fn drop(*self) -> void {} }
struct MyErr {}
impl Copy for MyErr {}
fn main() -> i32 {
    let r: !MyErr DropTok = DropTok { id: 1i32 };
    let p = r.ref;
    p match {
        ref _x => 1i32,
    }
}
"#,
        &["E2227", "Copy"],
    );

    // 6. Positive controls: structural `Copy` compounds (`!CopyErr i32`, `Array<(i32, i32), 2>`,
    //    `Copy`-capturing closure, and generic `Wrap<T>` with `T :- Copy`) deref cleanly.
    let positive = r#"
struct CopyErr {}
impl Clone for CopyErr { fn clone(*self) -> Self { CopyErr {} } }
impl Copy for CopyErr {}
struct Wrap where T { inner: T }
impl Clone for Wrap<T> where T :- Copy {
    fn clone(*self) -> Self { Wrap<T> { inner: self.inner.* } }
}
impl Copy for Wrap<T> where T :- Copy {}

fn deref_wrap(w: *Wrap<T>) -> T where T :- Copy {
    let copied = w.*;
    copied.inner
}

fn main() -> i32 {
    let r: !CopyErr i32 = 10i32;
    let r2 = r.ref.*;
    let v1 = r2 match { x! => x, error _ => 0i32 };

    let arr: Array<Tuple<i32, i32>, 2> = [(1i32, 2i32), (3i32, 4i32)];
    let arr2 = arr.ref.*;
    let (a0, a1) = arr2[0].*;
    let (b0, b1) = arr2[1].*;
    let v2 = a0 + a1 + b0 + b1;

    let base: i32 = 12i32;
    let f = |x: i32| -> i32 { base + x };
    let g = f.ref.*;
    let v3 = g(0i32);

    let w = Wrap<i32> { inner: 10i32 };
    let v4 = deref_wrap(w.ref);
    v1 + v2 + v3 + v4
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(build_and_run_opt("issue_0237_positive_copy_deref", positive, opt), 42);
    }
}

#[test]
fn issue_0238_call_arg_and_compound_any_type_checks_enforce_outer_heads() {
    // 1. Defect A: `(null, FakeLinear { ... })` (`Tuple<?Any, FakeLinear>`) must be rejected
    //    when passed to a nominal struct parameter or returned as a nominal struct (`E2202`).
    assert_check_rejects(
        "issue_0238_tuple_null_transmute_call",
        r#"
struct SecretLinear { secret: u64 }
impl Linear for SecretLinear {}
struct FakeLinear { secret: u64 }
struct TargetLinear { opt: ?u64, tok: SecretLinear }
fn forge_linear(pair: TargetLinear) -> SecretLinear { pair.tok }
fn main() -> i32 {
    let tok = forge_linear((null, FakeLinear { secret: 1u64 }));
    let SecretLinear { secret } = tok;
    secret.as(i32)
}
"#,
        &["E2202"],
    );
    assert_check_rejects(
        "issue_0238_tuple_null_transmute_return",
        r#"
struct SecretLinear { secret: u64 }
impl Linear for SecretLinear {}
struct FakeLinear { secret: u64 }
struct TargetLinear { opt: ?u64, tok: SecretLinear }
fn forge_ret() -> TargetLinear {
    (null, FakeLinear { secret: 1u64 })
}
fn main() -> i32 {
    let TargetLinear { opt: _, tok } = forge_ret();
    let SecretLinear { secret } = tok;
    secret.as(i32)
}
"#,
        &["E2202"],
    );
    assert_check_rejects(
        "issue_0238_tuple_null_to_bool",
        r#"
fn takes_bool(b: bool) -> i32 { if b { 1i32 } else { 0i32 } }
fn main() -> i32 { takes_bool((null, 1i64)) }
"#,
        &["E2202"],
    );

    // 2. Defect B: passing non-pointer or `Linear` newtype to `fn(p: *T) where T` or
    //    non-`MyWrap` to `fn(w: MyWrap<T>) where T` must be rejected with `E2202`.
    assert_check_rejects(
        "issue_0238_linear_newtype_to_generic_ptr",
        r#"
newtype LinearToken = *u64;
impl Linear for LinearToken {}
fn drop_linear_via_unbound_ptr(p: *T) -> i32 where T { let _ = p; 7i32 }
fn main() -> i32 {
    var x: u64 = 42u64;
    let tok: LinearToken = x.ref.as(LinearToken);
    drop_linear_via_unbound_ptr(tok)
}
"#,
        &["E2202"],
    );
    assert_check_rejects(
        "issue_0238_u64_to_generic_ptr",
        r#"
fn takes_generic_ptr(p: *T) -> i32 where T { let _ = p; 7i32 }
fn main() -> i32 { takes_generic_ptr(42u64) }
"#,
        &["E2202"],
    );
    assert_check_rejects(
        "issue_0238_u64_to_generic_wrap",
        r#"
struct MyWrap where T { val: T }
fn takes_wrap(w: MyWrap<T>) -> i32 where T { let _ = w; 7i32 }
fn main() -> i32 { takes_wrap(42u64) }
"#,
        &["E2202"],
    );

    // 3. Positive controls: valid `(null, 42i32)` passed to `(?T, T)` and `*i32` passed to `*T`.
    let positive = r#"
fn take_pair(p: Tuple<?T, T>) -> T where T :- Copy {
    let (opt, fallback) = p;
    opt match {
        v? => v,
        null => fallback,
    }
}
fn read_ptr(p: *T) -> T where T :- Copy {
    p.*
}
fn main() -> i32 {
    let a = take_pair<i32>((null, 20i32));
    var x: i32 = 22i32;
    let b = read_ptr(x.ref);
    a + b
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(build_and_run_opt("issue_0238_positive_generic_and_tuple_null", positive, opt), 42);
    }
}

#[test]
fn issue_0256_let_else_requires_diverging_else_branch() {
    // Non-diverging `else` in `let pat = expr else { ... }` must be rejected with `E2202`.
    assert_check_rejects(
        "issue_0256_non_div_let_else_void",
        r#"
enum Two { a(u64), b(u64) }
fn non_div(e: Two) -> i32 {
    let Two.a(_x) = e else {
        let _ = 1i32;
    };
    42i32
}
fn main() -> i32 { non_div(Two.b(1u64)) }
"#,
        &["E2202", "diverge"],
    );
    assert_check_rejects(
        "issue_0256_non_div_let_else_value",
        r#"
enum Two { a(u64), b(u64) }
fn non_div(e: Two) -> i32 {
    let Two.a(_x) = e else { 99i32 };
    42i32
}
fn main() -> i32 { non_div(Two.b(1u64)) }
"#,
        &["E2202", "diverge"],
    );
    assert_check_rejects(
        "issue_0256_non_div_let_else_partial_if",
        r#"
enum Two { a(u64), b(u64) }
fn non_div(e: Two, c: bool) -> i32 {
    let Two.a(_x) = e else {
        if c { return 0i32; }
    };
    42i32
}
fn main() -> i32 { non_div(Two.b(1u64), false) }
"#,
        &["E2202", "diverge"],
    );

    // Positive controls: diverging `else { return ...; }`, `else { break; }`, and `else { if c { return } else { return } }`.
    let positive = r#"
enum Two { a(i32), b(i32) }
fn pick(e: Two) -> i32 {
    let Two.a(x) = e else {
        return 20i32;
    };
    x
}
fn loop_break(flag: bool) -> i32 {
    var acc: i32 = 0i32;
    var i: i32 = 0i32;
    while i < 3i32 {
        i = i + 1i32;
        let cur = if flag { Two.b(9i32) } else { Two.a(1i32) };
        let Two.a(x) = cur else {
            break;
        };
        acc = acc + x;
    }
    acc
}
fn main() -> i32 {
    pick(Two.b(1i32)) + pick(Two.a(22i32)) + loop_break(true)
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(build_and_run_opt("issue_0256_div_let_else_positive", positive, opt), 42);
    }
}

#[test]
fn issue_0258_then_nested_guard_exhaustiveness_and_bare_refutable_let() {
    // 1. `PatView::Then` with refutable second pattern must not claim full coverage (`E2301`).
    assert_check_rejects(
        "issue_0258_then_non_exhaustive",
        r#"
enum One { a(u64), b }
fn f(e: One) -> i32 {
    e match {
        One.a(_) and false is true => 1i32,
        One.b => 2i32,
    }
}
fn main() -> i32 { f(One.a(7u64)) }
"#,
        &["E2301"],
    );

    // 2. Nested `PatView::Guard` inside variant payload must not claim full coverage (`E2301`).
    assert_check_rejects(
        "issue_0258_nested_guard_non_exhaustive",
        r#"
enum One { a(u64), b }
fn f(e: One) -> i32 {
    e match {
        One.a(_ if false) => 1i32,
        One.b => 2i32,
    }
}
fn main() -> i32 { f(One.a(7u64)) }
"#,
        &["E2301"],
    );

    // 3. Bare refutable `let` without `else` must be rejected with `E2301`.
    assert_check_rejects(
        "issue_0258_bare_refutable_let_variant",
        r#"
enum One { a(u64), b }
fn main() -> i32 {
    let e = One.b;
    let One.a(x) = e;
    x.as(i32)
}
"#,
        &["E2301", "else"],
    );
    assert_check_rejects(
        "issue_0258_bare_refutable_let_then",
        r#"
fn main() -> i32 {
    let _ and false is true = 1i32;
    42i32
}
"#,
        &["E2301", "else"],
    );
    assert_check_rejects(
        "issue_0258_bare_refutable_let_guard",
        r#"
fn main() -> i32 {
    let x if x > 0i32 = 1i32;
    x
}
"#,
        &["E2301", "else"],
    );
    assert_check_rejects(
        "issue_0258_bare_refutable_let_generic_optional",
        r#"
fn bad(x: ?T) -> T where T {
    let v? = x;
    v
}
fn main() -> i32 { 0i32 }
"#,
        &["E2301", "else"],
    );
    assert_check_rejects(
        "issue_0258_bare_refutable_let_generic_enum",
        r#"
enum GenericEnum where T { a(T), b }
fn bad(x: GenericEnum<T>) -> T where T {
    let GenericEnum.a(v) = x;
    v
}
fn main() -> i32 { 0i32 }
"#,
        &["E2301", "else"],
    );
    assert_check_rejects(
        "issue_0258_bare_refutable_let_generic_error_result",
        r#"
fn bad(x: !E T) -> T where E, T {
    let v! = x;
    v
}
fn main() -> i32 { 0i32 }
"#,
        &["E2301", "else"],
    );

    // 4. Positive controls: adding `_ => ...` after `Then`/nested `Guard` compiles cleanly
    //    (with NO false `W2302` unreachable-arm warning), and irrefutable `let` (struct, tuple,
    //    irrefutable `Then`) succeeds without `else`.
    let positive = r#"
enum One { a(i32), b }
struct Pair { x: i32, y: i32 }

fn match_then_and_guard(e: One) -> i32 {
    let r1 = e match {
        One.a(v) and v > 10i32 is true => v,
        One.b => 1i32,
        _ => 20i32,
    };
    let r2 = e match {
        One.a(v if v > 10i32) => v,
        One.b => 2i32,
        _ => 12i32,
    };
    r1 + r2
}

fn main() -> i32 {
    let Pair { x, y } = Pair { x: 4i32, y: 6i32 };
    let v and v + y is total = x;
    match_then_and_guard(One.a(5i32)) + total
}
"#;
    let (err_count, diags) = check_source("issue_0258_positive_no_w2302", positive);
    assert!(
        err_count == 0 && !diags.contains("W2302"),
        "expected zero errors and zero W2302 warnings, got (errors={err_count}):\n{diags}"
    );
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(build_and_run_opt("issue_0258_positive_native", positive, opt), 42);
    }
}

#[test]
fn issue_0260_error_handle_exhaustiveness_checks_variant_and_record_payloads() {
    assert_check_rejects(
        "issue_0260_err_variant_payload_partial",
        r#"
enum SampleErr { Code(u64) }
fn fail_enum(v: u64) -> !SampleErr i32 { error SampleErr.Code(v) }
fn handle_partial(v: u64) -> i32 {
    fail_enum(v) ! {
        SampleErr.Code(1u64) => 10i32,
    }
}
fn main() -> i32 { handle_partial(2u64) }
"#,
        &["E2244"],
    );
    assert_check_rejects(
        "issue_0260_err_struct_payload_partial",
        r#"
struct CodeErr { code: u64 }
fn fail_struct(v: u64) -> !CodeErr i32 { error CodeErr { code: v } }
fn handle_partial(v: u64) -> i32 {
    fail_struct(v) ! {
        CodeErr { code: 1u64 } => 10i32,
    }
}
fn main() -> i32 { handle_partial(2u64) }
"#,
        &["E2244"],
    );

    let positive = r#"
enum SampleErr { Code(i32) }
fn fail_enum(v: i32) -> !SampleErr i32 { error SampleErr.Code(v) }
fn main() -> i32 {
    fail_enum(42i32) ! {
        SampleErr.Code(1i32) => 10i32,
        SampleErr.Code(other) => other,
    }
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(build_and_run_opt("issue_0260_positive_err_payload", positive, opt), 42);
    }
}

#[test]
fn issue_0261_implicit_drop_invalidates_occurrence_narrowing() {
    // 1. Block scope exit implicit `Drop` invalidates narrowing on address-taken `opt` (`E2202`).
    assert_check_rejects(
        "issue_0261_block_exit_drop",
        r#"
struct ResetOnDrop { target: *?*u64 }
impl Drop for ResetOnDrop {
    fn drop(*self) -> void { self.target.*.* = null; }
}
fn test_block_drop() -> u64 {
    var v: u64 = 42u64;
    var opt: ?*u64 = v.ref;
    let p: *?*u64 = opt.ref;
    if opt != null {
        do {
            let _guard = ResetOnDrop { target: p };
        };
        let inner: *u64 = opt;
        return inner.*;
    }
    0u64
}
fn main() -> i32 { test_block_drop().as(i32) }
"#,
        &["E2202"],
    );

    // 2. Local overwrite implicit `Drop` invalidates narrowing (`E2202`).
    assert_check_rejects(
        "issue_0261_overwrite_drop",
        r#"
struct ResetOnDrop { target: *?*u64 }
impl Drop for ResetOnDrop {
    fn drop(*self) -> void { self.target.*.* = null; }
}
fn test_overwrite_drop() -> u64 {
    var v: u64 = 11u64;
    var opt: ?*u64 = v.ref;
    var dummy: ?*u64 = null;
    let p: *?*u64 = opt.ref;
    var g = ResetOnDrop { target: p };
    if opt != null {
        g = ResetOnDrop { target: dummy.ref };
        let inner: *u64 = opt;
        return inner.*;
    }
    0u64
}
fn main() -> i32 { test_overwrite_drop().as(i32) }
"#,
        &["E2202"],
    );

    // 3. Expression-statement temporary discard (`Semi`) invalidates narrowing (`E2202`).
    assert_check_rejects(
        "issue_0261_semi_temp_drop",
        r#"
struct ResetOnDrop { target: *?*u64 }
impl Drop for ResetOnDrop {
    fn drop(*self) -> void { self.target.*.* = null; }
}
fn test_semi_drop() -> u64 {
    var v: u64 = 22u64;
    var opt: ?*u64 = v.ref;
    let p: *?*u64 = opt.ref;
    if opt != null {
        ResetOnDrop { target: p };
        let inner: *u64 = opt;
        return inner.*;
    }
    0u64
}
fn main() -> i32 { test_semi_drop().as(i32) }
"#,
        &["E2202"],
    );

    // 4. Wildcard discard (`let _ = ResetOnDrop { ... };`) invalidates narrowing (`E2202`).
    assert_check_rejects(
        "issue_0261_wildcard_drop",
        r#"
struct ResetOnDrop { target: *?*u64 }
impl Drop for ResetOnDrop {
    fn drop(*self) -> void { self.target.*.* = null; }
}
fn test_wild_drop() -> u64 {
    var v: u64 = 33u64;
    var opt: ?*u64 = v.ref;
    let p: *?*u64 = opt.ref;
    if opt != null {
        let _ = ResetOnDrop { target: p };
        let inner: *u64 = opt;
        return inner.*;
    }
    0u64
}
fn main() -> i32 { test_wild_drop().as(i32) }
"#,
        &["E2202"],
    );

    // 5. Positive control: `Copy` locals inside a block do NOT invalidate narrowing on `opt`.
    let positive = r#"
fn main() -> i32 {
    var v: i32 = 42i32;
    var opt: ?*i32 = v.ref;
    let _p: *?*i32 = opt.ref;
    if opt != null {
        do {
            let k: i32 = 10i32;
            let _ = k;
        };
        let inner: *i32 = opt;
        return inner.*;
    }
    0i32
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(build_and_run_opt("issue_0261_positive_copy_block", positive, opt), 42);
    }
}

#[test]
fn issue_0223_hoist_partial_eval_operands_covers_comptime_dyncall_effect_and_closure() {
    // 1. Call with `comptime T: Type` parameter must still reject `Linear` abandonment (`E7409`).
    assert_check_rejects(
        "issue_0223_comptime_arg_linear",
        r#"
struct Ticket { id: i32 }
impl Linear for Ticket {}
struct FailErr { code: i32 }
fn always_fail_lin() -> !FailErr Ticket { error FailErr { code: 1i32 } }
fn sink_lin(comptime T: Type, a: Ticket, b: Ticket) -> i32 {
    let Ticket { id: x } = a;
    let Ticket { id: y } = b;
    x + y
}
fn test_abandon() -> !FailErr i32 {
    sink_lin(i32, Ticket { id: 1i32 }, always_fail_lin()!)
}
fn main() -> i32 {
    test_abandon() match { v! => v, error _ => 0i32 }
}
"#,
        &["E7409"],
    );

    // 2. `DynCall` must reject `Linear` abandonment on early exit in later arg (`E7409`).
    assert_check_rejects(
        "issue_0223_dyncall_linear",
        r#"
struct Ticket { id: i32 }
impl Linear for Ticket {}
trait Consumer {
    fn take(*self, a: Ticket, b: Ticket) -> i32;
}
struct Sink {}
impl Consumer for Sink {
    fn take(*self, a: Ticket, b: Ticket) -> i32 {
        let Ticket { id: x } = a;
        let Ticket { id: y } = b;
        x + y
    }
}
fn run_dyn(d: *dyn Consumer, flag: bool) -> i32 {
    d.take(Ticket { id: 1i32 }, if flag { return 42i32 } else { Ticket { id: 2i32 } })
}
fn main() -> i32 {
    let s = Sink {};
    run_dyn(s.ref.dyn(Consumer), true)
}
"#,
        &["E7409"],
    );

    // 3. `EffectRequest` must reject `Linear` abandonment on early exit in later arg (`E7409`).
    assert_check_rejects(
        "issue_0223_effect_req_linear",
        r#"
struct Ticket { id: i32 }
impl Linear for Ticket {}
effect emit_lin(a: Ticket, b: Ticket) -> i32;
fn run_eff(flag: bool) -> #emit_lin i32 {
    emit_lin(Ticket { id: 1i32 }, if flag { return 42i32 } else { Ticket { id: 2i32 } })
}
fn main() -> i32 {
    run_eff(true)# {
        emit_lin(a, b) => {
            let Ticket { id: x } = a;
            let Ticket { id: y } = b;
            resume(x + y)
        },
    }
}
"#,
        &["E7409"],
    );

    // 4. Move-capturing closure callee must reject `Linear` abandonment when arg exits early (`E7409`).
    assert_check_rejects(
        "issue_0223_closure_callee_linear",
        r#"
struct Ticket { id: i32 }
impl Linear for Ticket {}
fn run_closure(flag: bool) -> i32 {
    let tk = Ticket { id: 1i32 };
    (|x: i32| -> i32 { let Ticket { id } = tk; id + x })(if flag { return 42i32 } else { 1i32 })
}
fn main() -> i32 { run_closure(true) }
"#,
        &["E7409"],
    );

    // 5. Positive native `-O0` & `-O2` execution: `Drop` runs exactly once on each of the 4
    //    partial-eval early-exit paths (`comptime` arg call, `DynCall`, `EffectRequest`, and
    //    move-capturing closure callee).
    let positive = r#"
struct Tracker { drops: *i32 }
impl Drop for Tracker {
    fn drop(*self) -> void { self.drops.*.* = self.drops.*.* + 1i32; }
}
struct FailErr { code: i32 }
fn fail_t() -> !FailErr Tracker { error FailErr { code: 1i32 } }
fn sink_t(comptime T: Type, a: Tracker, b: Tracker) -> i32 { let _ = a; let _ = b; 0i32 }

trait Consumer {
    fn take(*self, a: Tracker, b: Tracker) -> i32;
}
struct Sink {}
impl Consumer for Sink {
    fn take(*self, a: Tracker, b: Tracker) -> i32 { let _ = a; let _ = b; 0i32 }
}

effect emit_t(a: Tracker, b: Tracker) -> i32;

fn case_comptime(drops: *i32) -> !FailErr i32 {
    sink_t(i32, Tracker { drops: drops }, fail_t()!)
}
fn case_dyncall(d: *dyn Consumer, drops: *i32, flag: bool) -> i32 {
    d.take(Tracker { drops: drops }, if flag { return 10i32 } else { Tracker { drops: drops } })
}
fn case_effect(drops: *i32, flag: bool) -> #emit_t i32 {
    emit_t(Tracker { drops: drops }, if flag { return 10i32 } else { Tracker { drops: drops } })
}
fn case_closure(drops: *i32, flag: bool) -> i32 {
    let t = Tracker { drops: drops };
    (|x: i32| -> i32 { let _ = t; x })(if flag { return 10i32 } else { 1i32 })
}

fn main() -> i32 {
    var drops: i32 = 0i32;
    let _ = case_comptime(drops.ref);
    let s = Sink {};
    let r2 = case_dyncall(s.ref.dyn(Consumer), drops.ref, true);
    let r3 = case_effect(drops.ref, true)# {
        emit_t(a, b) => { let _ = a; let _ = b; resume(0i32) },
    };
    let r4 = case_closure(drops.ref, true);
    if drops == 4i32 { r2 + r3 + r4 + 12i32 } else { drops }
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(build_and_run_opt("issue_0223_positive_drop_on_early_exit", positive, opt), 42);
    }
}

#[test]
fn issue_0245_impl_not_trait_bound_relational_requires_and_symbolic_comptime_pred() {
    // 1. Defect A (concrete): `BadType :- Forbidden` must NOT satisfy `SafeOnly` via `requires not(T :- Forbidden)`.
    assert_check_rejects(
        "issue_0245_impl_not_trait_bound_concrete",
        r#"
trait Forbidden {}
struct BadType { x: i32 }
impl Forbidden for BadType {}
trait SafeOnly {}
impl SafeOnly for T where T, requires not(T :- Forbidden) {}
fn only_safe(x: *T) -> i32 where T, requires T :- SafeOnly { let _ = x; 42i32 }
fn main() -> i32 {
    let b = BadType { x: 1i32 };
    only_safe(b.ref)
}
"#,
        &["E2237"],
    );

    // 2. Defect A (open generic): unconstrained `U` must NOT satisfy `SafeOnly` without `requires not(U :- Forbidden)`.
    assert_check_rejects(
        "issue_0245_impl_not_trait_bound_open_generic",
        r#"
trait Forbidden {}
trait SafeOnly {}
impl SafeOnly for T where T, requires not(T :- Forbidden) {}
fn only_safe(x: *T) -> i32 where T, requires T :- SafeOnly { let _ = x; 42i32 }
fn bad_generic(x: *U) -> i32 where U { only_safe(x) }
fn main() -> i32 { 0i32 }
"#,
        &["E2237"],
    );

    // 3. Defect B: violated relational/disjunctive/negated `requires` predicates must reject with `E2237`.
    assert_check_rejects(
        "issue_0245_requires_gt",
        r#"
fn require_gt() -> i32 where N: usize, requires N > 0 { N.as(i32) }
fn main() -> i32 { require_gt<.N = 0>() }
"#,
        &["E2237"],
    );
    assert_check_rejects(
        "issue_0245_requires_lt",
        r#"
fn require_lt() -> i32 where N: usize, requires N < 5 { N.as(i32) }
fn main() -> i32 { require_lt<.N = 100>() }
"#,
        &["E2237"],
    );
    assert_check_rejects(
        "issue_0245_requires_or",
        r#"
fn require_or() -> i32 where N: usize, requires N == 1 or N == 2 { N.as(i32) }
fn main() -> i32 { require_or<.N = 7>() }
"#,
        &["E2237"],
    );
    assert_check_rejects(
        "issue_0245_requires_not_gt",
        r#"
fn require_not_gt() -> i32 where N: usize, requires not (N > 5) { N.as(i32) }
fn main() -> i32 { require_not_gt<.N = 9>() }
"#,
        &["E2237"],
    );

    // 4. Defect C: unconstrained generic `where N: usize` calling `ComptimePred`-guarded impl must fail `luna check`.
    assert_check_rejects(
        "issue_0245_unproved_comptime_pred_generic",
        r#"
pure comptime fn is_positive(n: usize) -> bool { n > 0 }
trait PositiveOnly {}
struct Wrapper where N: usize { x: i32 }
impl PositiveOnly for Wrapper<N> where N: usize, requires is_positive(N) {}
fn require_pos() -> i32 where N: usize, requires Wrapper<N> :- PositiveOnly { N.as(i32) }
fn generic_bypass() -> i32 where N: usize { require_pos<.N = N>() }
fn main() -> i32 { 0i32 }
"#,
        &["E2237"],
    );

    // 5. Positive controls: concrete non-`Forbidden` type, generic with `requires not(U :- Forbidden)`,
    //    satisfied relational/disjunctive `requires`, and generic with `requires is_positive(N)`.
    let positive = r#"
trait Forbidden {}
struct GoodType { x: i32 }
trait SafeOnly {}
impl SafeOnly for T where T, requires not(T :- Forbidden) {}
fn only_safe(x: *T) -> i32 where T, requires T :- SafeOnly { let _ = x; 10i32 }
fn good_generic(x: *U) -> i32 where U, requires not(U :- Forbidden) { only_safe(x) }

fn require_gt() -> i32 where N: usize, requires N > 0 { N.as(i32) }
fn require_or() -> i32 where N: usize, requires N == 1 or N == 2 { N.as(i32) }

pure comptime fn is_positive(n: usize) -> bool { n > 0 }
trait PositiveOnly {}
struct Wrapper where N: usize { x: i32 }
impl PositiveOnly for Wrapper<N> where N: usize, requires is_positive(N) {}
fn require_pos() -> i32 where N: usize, requires Wrapper<N> :- PositiveOnly { N.as(i32) }
fn good_pos_generic() -> i32 where N: usize, requires is_positive(N) { require_pos<.N = N>() }

fn main() -> i32 {
    let g = GoodType { x: 1i32 };
    only_safe(g.ref) + good_generic(g.ref) + require_gt<.N = 10>() + require_or<.N = 2>() + good_pos_generic<.N = 10>()
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(build_and_run_opt("issue_0245_positive_requires", positive, opt), 42);
    }
}

#[test]
fn issue_0254_impure_and_nonterminating_lambdas_rejected_for_pure_fn_targets() {
    // 1. Impure lambda mutating global `AtomicU64` must be rejected for `%c pure fn` (`E2202`).
    assert_check_rejects(
        "issue_0254_impure_atomic_contextual_pure_fn",
        r#"
use std.sync.atomics.{AtomicU64, AtomicOrdering, static_atomic_u64};
static COUNTER: AtomicU64 = static_atomic_u64(0u64);
pure fn call_pure_closure(f: %c pure fn(u64) -> u64, x: u64) -> u64
where c: Type.vars.Closure
{
    f(x)
}
fn main() -> i32 {
    let _ = call_pure_closure(|x: u64| -> u64 {
        let cur = COUNTER.load(AtomicOrdering.relaxed);
        COUNTER.store(cur + x, AtomicOrdering.relaxed);
        x + 1u64
    }, 21u64);
    0i32
}
"#,
        &["E2202"],
    );

    // 2. Non-terminating `while` lambda must be rejected for both `%c pure fn` and plain `pure fn` (`E2202`).
    assert_check_rejects(
        "issue_0254_nonterm_while_contextual_pure_fn",
        r#"
pure fn call_pure_closure(f: %c pure fn(u64) -> u64, x: u64) -> u64
where c: Type.vars.Closure
{
    f(x)
}
fn main() -> i32 {
    let _ = call_pure_closure(|x: u64| -> u64 {
        var i = x;
        while i > 0u64 {}
        x
    }, 1u64);
    0i32
}
"#,
        &["E2202"],
    );
    assert_check_rejects(
        "issue_0254_nonterm_while_plain_pure_fn",
        r#"
pure fn call_plain_pure(f: pure fn(u64) -> u64, x: u64) -> u64 {
    f(x)
}
fn main() -> i32 {
    let _ = call_plain_pure(|x: u64| -> u64 {
        var i = x;
        while i > 0u64 {}
        x
    }, 1u64);
    0i32
}
"#,
        &["E2202"],
    );

    // 3. Impure call inside `BitSlice` (`x[0..8]`) and discarded `Drop` temporaries must also be
    //    rejected for `pure fn` targets (`E2202`).
    assert_check_rejects(
        "issue_0254_impure_bitslice_subexpr_rejected",
        r#"
use std.sync.atomics.{AtomicU64, AtomicOrdering, static_atomic_u64};
static SLICED: AtomicU64 = static_atomic_u64(0u64);
fn impure_bits(x: u64) -> BitVec<64> {
    SLICED.store(x, AtomicOrdering.relaxed);
    x.as(BitVec<64>)
}
pure fn call_plain_pure(f: pure fn(u64) -> BitVec<8>, x: u64) -> BitVec<8> {
    f(x)
}
fn main() -> i32 {
    let _ = call_plain_pure(|x: u64| -> BitVec<8> { impure_bits(x)[0..8] }, 7u64);
    0i32
}
"#,
        &["E2202"],
    );
    assert_check_rejects(
        "issue_0254_discarded_impure_drop_temporary_rejected",
        r#"
use std.sync.atomics.{AtomicU64, AtomicOrdering, static_atomic_u64};
static DROPPED: AtomicU64 = static_atomic_u64(0u64);
struct ImpureDrop {}
impl Drop for ImpureDrop {
    fn drop(*self) {
        DROPPED.store(1u64, AtomicOrdering.relaxed);
    }
}
pure fn call_pure_closure(f: %c pure fn(u64) -> u64, x: u64) -> u64
where c: Type.vars.Closure
{
    f(x)
}
fn main() -> i32 {
    let _ = call_pure_closure(|x: u64| -> u64 {
        ImpureDrop {};
        x + 1u64
    }, 41u64);
    0i32
}
"#,
        &["E2202"],
    );
    assert_check_rejects(
        "issue_0254_captured_impure_drop_rejected_for_pure_closure",
        r#"
use std.sync.atomics.{AtomicU64, AtomicOrdering, static_atomic_u64};
static DROPPED: AtomicU64 = static_atomic_u64(0u64);
struct ImpureDrop {}
impl Drop for ImpureDrop {
    fn drop(*self) {
        DROPPED.store(1u64, AtomicOrdering.relaxed);
    }
}
pure fn call_pure_closure(f: %c pure fn(u64) -> u64, x: u64) -> u64
where c: Type.vars.Closure
{
    f(x)
}
fn main() -> i32 {
    let g = ImpureDrop {};
    let _ = call_pure_closure(|x: u64| -> u64 {
        let _ = g;
        x + 1u64
    }, 41u64);
    0i32
}
"#,
        &["E2202"],
    );

    // 4. Positive controls: genuinely pure lambdas (non-capturing & capturing) satisfy both
    //    plain `pure fn(...)` and `%c pure fn(...)`.
    let positive = r#"
pure fn call_plain_pure(f: pure fn(u64) -> u64, x: u64) -> u64 {
    f(x)
}
pure fn call_pure_closure(f: %c pure fn(u64) -> u64, x: u64) -> u64
where c: Type.vars.Closure
{
    f(x)
}
fn main() -> i32 {
    let a = call_plain_pure(|x: u64| -> u64 { x + 10u64 }, 10u64);
    let bias: u64 = 12u64;
    let b = call_pure_closure(|x: u64| -> u64 { x + bias }, 10u64);
    (a + b).as(i32)
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(build_and_run_opt("issue_0254_positive_pure_lambdas", positive, opt), 42);
    }
}

#[test]
fn dr0015_volatile_pointer_projection_escape_rejected_and_direct_access_allowed() {
    // 1. Escaping plain `*i32` from field-level `^attrs.mem.volatile` must fail with `E2263`.
    assert_check_rejects(
        "dr0015_volatile_field_ptr_escape",
        r#"
struct Regs {
    ^attrs.mem.volatile
    ctrl: i32,
}
fn leak(r: *Regs) -> *i32 { r.ctrl }
fn main() -> i32 {
    var r = Regs { ctrl: 1i32 };
    let p = leak(r.ref);
    p.*
}
"#,
        &["E2263"],
    );

    // 2. Escaping plain `*i32` from struct-level `^attrs.mem.volatile` must fail with `E2263`.
    assert_check_rejects(
        "dr0015_volatile_struct_ptr_escape",
        r#"
^attrs.mem.volatile
struct Reg { val: i32 }
fn leak(r: *Reg) -> *i32 { r.val }
fn main() -> i32 {
    var r = Reg { val: 1i32 };
    let p = leak(r.ref);
    p.*
}
"#,
        &["E2263"],
    );

    // 3. Taking `.ref` on a local volatile field or volatile static must fail with `E2263`.
    assert_check_rejects(
        "dr0015_volatile_local_field_ref",
        r#"
struct Regs {
    ^attrs.mem.volatile
    ctrl: i32,
}
fn main() -> i32 {
    var r = Regs { ctrl: 1i32 };
    let p: *i32 = r.ctrl.ref;
    p.*
}
"#,
        &["E2263"],
    );
    assert_check_rejects(
        "dr0015_volatile_static_ref",
        r#"
^attrs.mem.volatile
static MMIO: i32 = 7i32;
fn main() -> i32 {
    let p: *i32 = MMIO.ref;
    p.*
}
"#,
        &["E2263"],
    );

    // 4. Pattern-destructuring `*Reg` to bind a plain `*i32` pointer to a volatile field must fail.
    assert_check_rejects(
        "dr0015_volatile_pattern_ptr_escape",
        r#"
^attrs.mem.volatile
struct Reg { val: i32 }
fn main() -> i32 {
    var r = Reg { val: 7i32 };
    r.ref match {
        Reg { val: p } => p.*,
    }
}
"#,
        &["E2263"],
    );

    // 5. Positive controls: direct `r.ctrl.*` / `r.ctrl.* = v`, `*VolatileCell` field projection
    //    (where the field type itself is `^attrs.mem.volatile`), and explicit `unsafe` escape.
    let positive = r#"
^attrs.mem.volatile
struct VolatileCell { val: i32 }

struct Regs {
    ^attrs.mem.volatile
    ctrl: i32,
    cell: VolatileCell,
}

fn direct_access(r: *Regs) -> i32 {
    r.ctrl.* = 20i32;
    let cell_ptr: *VolatileCell = r.cell;
    cell_ptr.val.* = 12i32;
    let via_unsafe = unsafe {
        let p: *i32 = r.ctrl;
        p.*
    };
    cell_ptr.val.* + via_unsafe + 10i32
}

fn main() -> i32 {
    var r = Regs { ctrl: 0i32, cell: VolatileCell { val: 0i32 } };
    direct_access(r.ref)
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(build_and_run_opt("dr0015_positive_volatile", positive, opt), 42);
    }
}

#[test]
fn dr0017_target_feature_safety_allowlist_inline_always_and_fn_ptr_ban() {
    let (extra_feat, sub_feat, baseline_feat, wrong_arch_feat) = if cfg!(target_arch = "aarch64") {
        ("+sve", "+fp16", "+neon", "+avx2")
    } else {
        ("+avx2", "+sse4.2", "+sse2", "+neon")
    };

    // 1. Safe caller calling extra-`target_feature` callee without `unsafe` -> rejected (`E2262`).
    assert_check_rejects(
        "dr0017_safe_call_extra_feature",
        &format!(
            r#"
^attrs.compilation.target_feature("{extra_feat}")
fn fast_add(a: i32, b: i32) -> i32 {{ a + b }}
fn main() -> i32 {{ fast_add(20i32, 22i32) }}
"#
        ),
        &["E2262"],
    );

    // 2. Coercing safe extra-`target_feature` fn to plain safe function pointer -> rejected (`E2268`).
    assert_check_rejects(
        "dr0017_safe_fn_ptr_coercion_rejected",
        &format!(
            r#"
^attrs.compilation.target_feature("{extra_feat}")
fn fast_add(a: i32, b: i32) -> i32 {{ a + b }}
fn main() -> i32 {{
    let fp: fn(i32, i32) -> i32 = fast_add;
    fp(20i32, 22i32)
}}
"#
        ),
        &["E2268"],
    );

    // 3. Combining `inline_always` with extra `target_feature` -> rejected (`E2001`).
    assert_check_rejects(
        "dr0017_inline_always_conflict",
        &format!(
            r#"
^attrs.compilation.target_feature("{extra_feat}")
^attrs.compilation.inline_always
fn fast_add(a: i32, b: i32) -> i32 {{ a + b }}
fn main() -> i32 {{ unsafe {{ fast_add(20i32, 22i32) }} }}
"#
        ),
        &["E2001"],
    );

    // 4. Unknown feature name and wrong-architecture feature name -> rejected (`E2001`).
    assert_check_rejects(
        "dr0017_unknown_feature_rejected",
        r#"
^attrs.compilation.target_feature("bogus_nonexistent_feature")
fn bad_feat(x: i32) -> i32 { x }
fn main() -> i32 { 0i32 }
"#,
        &["E2001"],
    );
    assert_check_rejects(
        "dr0017_wrong_arch_feature_rejected",
        &format!(
            r#"
^attrs.compilation.target_feature("{wrong_arch_feat}")
fn wrong_arch(x: i32) -> i32 {{ x }}
fn main() -> i32 {{ 0i32 }}
"#
        ),
        &["E2001"],
    );

    // 5. Positive controls: baseline feature called safely, superset caller calling implied
    //    sub-feature callee safely, and `unsafe { ... }` call site.
    let positive = format!(
        r#"
^attrs.compilation.target_feature("{baseline_feat}")
fn base_add(a: i32, b: i32) -> i32 {{ a + b }}

^attrs.compilation.target_feature("{sub_feat}")
fn sub_add(a: i32, b: i32) -> i32 {{ a + b }}

^attrs.compilation.target_feature("{extra_feat}")
fn super_caller(a: i32, b: i32) -> i32 {{
    sub_add(a, b)
}}

fn main() -> i32 {{
    let a = base_add(10i32, 12i32);
    let b = unsafe {{ sub_add(10i32, 10i32) }};
    a + b
}}
"#
    );
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(build_and_run_opt("dr0017_positive_target_feature", &positive, opt), 42);
    }
}

#[test]
fn dr0019_cmtt_quote_unsafe_propagation_and_splice_gate() {
    // 1. Returning a quote containing `unsafe { ... }` as a safe `< |- i32 >` -> rejected (`E2202`).
    assert_check_rejects(
        "dr0019_unsafe_quote_as_safe_type",
        r#"
unsafe fn secret() -> i32 { 42i32 }
comptime fn gen() -> < |- i32 > {
    '(unsafe { secret() })
}
fn main() -> i32 { ~<gen()> }
"#,
        &["E2202"],
    );

    // 2. Splicing `unsafe < |- i32 >` inside a safe function -> rejected (`E2262`).
    assert_check_rejects(
        "dr0019_splice_unsafe_code_in_safe_fn",
        r#"
unsafe fn secret() -> i32 { 42i32 }
comptime fn gen() -> unsafe < |- i32 > {
    '(unsafe { secret() })
}
fn main() -> i32 { ~<gen()> }
"#,
        &["E2262"],
    );

    // 3. Direct local quote with `unsafe { ... }` spliced in safe code -> rejected (`E2262`).
    assert_check_rejects(
        "dr0019_local_unsafe_quote_spliced_safely",
        r#"
unsafe fn secret() -> i32 { 42i32 }
fn main() -> i32 {
    const c = '(unsafe { secret() });
    ~<c>
}
"#,
        &["E2262"],
    );

    // 4. Multi-stage quote splicing an unsafe quote without `unsafe` -> rejected (`E2262`).
    assert_check_rejects(
        "dr0019_multistage_unsafe_splice_without_unsafe",
        r#"
unsafe fn secret() -> i32 { 42i32 }
fn main() -> i32 {
    const inner = '(unsafe { secret() });
    const outer = '(~<inner>);
    unsafe { ~<outer> }
}
"#,
        &["E2262"],
    );

    // 5. Positive controls: `unsafe < |- i32 >` spliced inside `unsafe { ... }`, safe quote
    //    widening to `unsafe < |- i32 >`, and safe quote spliced in safe `main()`.
    let positive = r#"
unsafe fn secret(x: i32) -> i32 { x + 20i32 }

comptime fn gen_unsafe() -> unsafe < x: i32 |- i32 > {
    '(unsafe { secret(x) })
}

comptime fn gen_widened() -> unsafe < |- i32 > {
    '(12i32)
}

comptime fn gen_safe() -> < |- i32 > {
    '(10i32)
}

fn main() -> i32 {
    let base = 0i32;
    let a = unsafe { ~[x = base]<gen_unsafe()> };
    let b = unsafe { ~<gen_widened()> };
    let c = ~<gen_safe()>;
    a + b + c
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(build_and_run_opt("dr0019_positive_unsafe_quote", positive, opt), 42);
    }
}

#[test]
fn dr0013_issue_0120_blanket_assoc_symbolic_and_ptr_receiver_specialization() {
    // 1. DR-0013 B1 / Issue `#0120` Repro C: overridable blanket `assoc Out = T` must stay
    //    symbolic in ordinary normalization (`E2202` when returning `T` as `T.as(Id).Out`).
    assert_check_rejects(
        "dr0013_issue_0120_blanket_assoc_not_prematurely_reduced",
        r#"
trait Id {
    assoc Out: Type;
    fn into_out(self) -> Self.as(Id).Out;
}
impl Id for T where T {
    assoc Out: Type = T;
    fn into_out(self) -> T { self }
}
impl Id for usize {
    assoc Out: Type = *i32;
    fn into_out(self) -> *i32 { builtin.control.runtime_abort() }
}
fn generic_cast(x: T) -> T.as(Id).Out where T {
    x
}
fn main() -> i32 { 0i32 }
"#,
        &["E2202"],
    );

    // 2. Issue `#0120` Repro B: `x.as(Pick).val()` on `x: *T` must dispatch to specialized
    //    `impl Pick for i32` (20) rather than letting blanket `impl Pick for T` steal `*i32` (10).
    let positive = r#"
trait Pick { fn val(*self) -> i32; }
impl Pick for T where T { fn val(*self) -> i32 { 10i32 } }
impl Pick for i32 { fn val(*self) -> i32 { 20i32 } }

fn call_gen(x: *T) -> i32 where T {
    x.as(Pick).val()
}

fn main() -> i32 {
    var n: i32 = 5i32;
    let direct = n.as(Pick).val();
    let via_gen = call_gen(n.ref);
    direct + via_gen + 2i32
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(build_and_run_opt("dr0013_issue_0120_ptr_receiver_spec", positive, opt), 42);
    }
}

#[test]
fn issue_0218_and_0219_meta_struct_enum_visibility_types_arity_and_packed_align() {
    // 1. `#0218` Repro 1: `meta.structs.field_ptr` on private stdlib field `Vec.raw_addr` -> rejected.
    assert_check_rejects(
        "issue_0218_field_ptr_private_stdlib_rejected",
        r#"
use std.collections.Vec;
fn main() -> i32 {
    var v = Vec<u8>.new();
    let p: *usize = meta.structs.field_ptr(v.ref, .raw_addr);
    p.*.as(i32)
}
"#,
        &["E2271"],
    );

    // 2. `#0218` Repro 2: `meta.structs.construct_struct` on `Slice<u8>` with private fields -> rejected.
    assert_check_rejects(
        "issue_0218_construct_struct_private_stdlib_rejected",
        r#"
use builtin.mem.Slice;
fn main() -> i32 {
    let forged = meta.structs.construct_struct(Slice<u8>, (0xdeadbeefusize, 100usize));
    let _ = forged;
    0i32
}
"#,
        &["E2271"],
    );

    // 3. `#0218` Repro 3: wrong field type (`*u8` vs `*u64`) and wrong arity (`()` vs 1 field) -> `E2202`.
    assert_check_rejects(
        "issue_0218_construct_struct_ptr_transmute_rejected",
        r#"
struct PtrU64 { p: *u64 }
fn main() -> i32 {
    var tiny: u8 = 90u8;
    let c: PtrU64 = meta.structs.construct_struct(PtrU64, (tiny.ref,));
    let _ = c;
    0i32
}
"#,
        &["E2202"],
    );
    assert_check_rejects(
        "issue_0218_construct_struct_wrong_arity_rejected",
        r#"
struct PtrU64 { p: *u64 }
fn main() -> i32 {
    let c: PtrU64 = meta.structs.construct_struct(PtrU64, ());
    let _ = c;
    0i32
}
"#,
        &["E2202"],
    );

    // 4. `#0218`: `meta.enums.construct_enum` wrong payload type / arity -> `E2202`.
    assert_check_rejects(
        "issue_0218_construct_enum_wrong_type_rejected",
        r#"
enum Boxed { num(i32), ptr(*u64) }
fn main() -> i32 {
    var tiny: u8 = 1u8;
    let e: Boxed = meta.enums.construct_enum(Boxed, 1usize, (tiny.ref,));
    let _ = e;
    0i32
}
"#,
        &["E2202"],
    );

    // 5. `#0219`: direct safe `meta.structs.field_ptr` on misaligned `^attrs.packed.byte` field
    //    must reject with `E2211`, while `derive Eq` on `PackedSimd` (using `read_unaligned` in
    //    `library/meta/deriving/runtime/eq.fl`) compiles and runs safely at O0 & O2.
    assert_check_rejects(
        "issue_0219_field_ptr_packed_misaligned_rejected",
        r#"
^attrs.packed.byte
struct PackedPair { tag: u8, big: u64 }
fn main() -> i32 {
    var s = PackedPair { tag: 1u8, big: 42u64 };
    let p: *u64 = meta.structs.field_ptr(s.ref, .big);
    p.*.as(i32)
}
"#,
        &["E2211"],
    );
    let packed_derive_positive = r#"
use std.simd.Simd;
^attrs.packed.byte
struct PackedSimd {
    tag: u8,
    vec: Simd<f64, 4>,
}
derive Clone, Copy, Eq for PackedSimd;
^attrs.compilation.inline_never
fn run_eq(a: *PackedSimd, b: *PackedSimd) -> i32 {
    if a.as(Eq).eq(b) { 42i32 } else { 1i32 }
}
fn main() -> i32 {
    let arr: Array<PackedSimd, 2> = [
        PackedSimd { tag: 1u8, vec: Simd<f64, 4>.splat(3.25f64) },
        PackedSimd { tag: 1u8, vec: Simd<f64, 4>.splat(3.25f64) },
    ];
    run_eq(arr[0usize], arr[1usize])
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(
            build_and_run_opt("issue_0219_derive_eq_packed_simd_safe", packed_derive_positive, opt),
            42
        );
    }

    // 6. Positive controls: visible local struct/enum with exact matching arity and types.
    let positive = r#"
struct Pair { a: i32, b: i32 }
enum Val { single(i32), empty }

fn main() -> i32 {
    var p: Pair = meta.structs.construct_struct(Pair, (20i32, 12i32));
    let pa: *i32 = meta.structs.field_ptr(p.ref, .a);
    let e: Val = meta.enums.construct_enum(Val, 0usize, (10i32,));
    let ev = e match { Val.single(x) => x, Val.empty => 0i32 };
    pa.* + p.b + ev
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(build_and_run_opt("issue_0218_positive_meta_structs", positive, opt), 42);
    }
}

#[test]
fn issue_0198_and_0246_field_level_layout_align_and_tagged_enum_base_type() {
    // 1. `#0198` Repro 2: field-level `^attrs.layout.align(64)` combined with `^attrs.layout.byte` -> `E2107`.
    assert_check_rejects(
        "issue_0198_packed_field_align_conflict",
        r#"
^attrs.layout.byte
struct BadPackedFieldAlign {
    tag: u8,
    ^attrs.layout.align(64)
    val: u64,
}
fn main() -> i32 {
    let s = BadPackedFieldAlign { tag: 1u8, val: 2u64 };
    s.tag.as(i32)
}
"#,
        &["E2107"],
    );

    // 2. `#0198`: non-power-of-two field alignment -> `E2107`.
    assert_check_rejects(
        "issue_0198_invalid_field_align",
        r#"
struct BadFieldAlign {
    tag: u8,
    ^attrs.layout.align(3)
    val: u64,
}
fn main() -> i32 { 0i32 }
"#,
        &["E2107"],
    );

    // 3. `#0246` Defect B part 2: `^attrs.layout.base_type(u64)` on non-pattern tagged data enum -> `E2105`.
    assert_check_rejects(
        "issue_0246_base_type_on_tagged_data_enum_rejected",
        r#"
^attrs.layout.base_type(u64)
enum WideTagged {
    a(u8),
    b(u16),
}
fn main() -> i32 { 0i32 }
"#,
        &["E2105"],
    );

    // 4. Positive `#0198` elaboration layout reflection (`fcu_elab::FcuLayoutWorld::field_alignment`):
    //    `Type.align_of(FieldAligned) == 64` and `Type.size_of(FieldAligned) == 128`.
    let positive = r#"
struct FieldAligned {
    tag: u8,
    ^attrs.layout.align(64)
    val: u64,
}

fn main() -> i32 {
    inline if Type.align_of(FieldAligned) == 64usize and Type.size_of(FieldAligned) == 128usize {
        42i32
    } else {
        1i32
    }
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(build_and_run_opt("issue_0198_positive_field_align_reflection", positive, opt), 42);
    }
}

#[test]
fn dr_0013_a1_explicit_negative_impls_and_open_world_negative_bounds() {
    // 1. Open-world NAF rejection: local trait + external builtin `i32` without explicit
    //    `impl not Marker for i32 {}` MUST NOT discharge `requires not (T :- Marker)`!
    assert_check_rejects(
        "dr0013_a1_open_world_naf_local_trait_builtin_rejected",
        r#"
trait Marker {}
fn only_not_marker(x: T) -> i32 where T, requires not (T :- Marker) {
    let _ = x;
    42i32
}
fn main() -> i32 {
    only_not_marker(7i32)
}
"#,
        &["E2237"],
    );

    // 2. Open-world NAF rejection: external trait `std.sync.Send` + local struct without
    //    explicit `impl not Send for LocalNoSend {}` MUST NOT discharge `requires not (T :- Send)`!
    assert_check_rejects(
        "dr0013_a1_open_world_naf_ext_trait_local_struct_rejected",
        r#"
use std.sync.Send;
struct LocalNoSend { x: i32 }
fn only_not_send(x: T) -> i32 where T, requires not (T :- Send) {
    let _ = x;
    42i32
}
fn main() -> i32 {
    only_not_send(LocalNoSend { x: 1i32 })
}
"#,
        &["E2237"],
    );

    // 3. Explicit `impl not` must NOT satisfy a positive trait bound (`T :- Marker`).
    assert_check_rejects(
        "dr0013_a1_negative_impl_not_positive_witness",
        r#"
trait Marker {}
impl not Marker for i32 {}
fn need_marker(x: T) -> i32 where T :- Marker {
    let _ = x;
    1i32
}
fn main() -> i32 {
    need_marker(7i32)
}
"#,
        &["E2237"],
    );

    // 4. Same-precision negative vs positive overlap -> `E2601`.
    assert_check_rejects(
        "dr0013_a1_neg_pos_same_precision_overlap",
        r#"
trait Mark {}
struct Item { x: i32 }
impl not Mark for Item {}
impl Mark for Item {}
fn main() -> i32 { 0i32 }
"#,
        &["E2601"],
    );

    // 5. Cross-precision negative vs positive overlap -> MUST STILL REJECT with `E2601`
    //    (more specific positive `Holder<i32>` cannot override `impl not Mark for Holder<T>`!).
    assert_check_rejects(
        "dr0013_a1_neg_pos_cross_precision_overlap",
        r#"
trait Mark {}
struct Holder where T { x: T }
impl not Mark for Holder<T> where T {}
impl Mark for Holder<i32> {}
fn main() -> i32 { 0i32 }
"#,
        &["E2601"],
    );

    // 6. Negative blanket vs concrete positive overlap -> `E2601`.
    assert_check_rejects(
        "dr0013_a1_neg_blanket_vs_concrete_pos_overlap",
        r#"
trait Mark {}
struct Local { x: i32 }
impl not Mark for T where T {}
impl Mark for Local {}
fn main() -> i32 { 0i32 }
"#,
        &["E2601"],
    );

    // 7. Non-empty body on `impl not` is rejected.
    assert_check_rejects(
        "dr0013_a1_neg_impl_non_empty_body_rejected",
        r#"
trait Mark {
    fn tag() -> i32;
}
struct Local { x: i32 }
impl not Mark for Local {
    fn tag() -> i32 { 1i32 }
}
fn main() -> i32 { 0i32 }
"#,
        &["negative trait implementation cannot declare methods"],
    );

    // 8. `unsafe impl not` is rejected (negative impls are safe).
    assert_check_rejects(
        "dr0013_a1_unsafe_neg_impl_rejected",
        r#"
use std.sync.Send;
struct Local { x: i32 }
unsafe impl not Send for Local {}
fn main() -> i32 { 0i32 }
"#,
        &["negative trait implementation cannot be marked `unsafe`"],
    );

    // 9. Orphan violation on `impl not` for external trait + external type.
    assert_check_rejects(
        "dr0013_a1_neg_impl_orphan_rejected",
        r#"
use std.sync.Send;
impl not Send for *i32 {}
fn main() -> i32 { 0i32 }
"#,
        &["orphan trait impl"],
    );

    // 10. Positive controls (O0 & O2):
    //     - Explicit `impl not Marker for i32 {}` (cross-package open pair)
    //     - Explicit `impl not std.sync.Send for LocalNotSend {}` (external unsafe trait)
    //     - Conditional `impl not Marker for Wrap<T> where T, requires not (T :- Marker) {}`
    //     - Closed local orphan pair (`LocalOnly` + `LocalPlain`)
    //     - Complementary disjoint clauses (`Wrap2<T> where T :- Copy` vs `not (T :- Copy)`)
    let positive = r#"
use std.sync.Send;

trait Marker {}
impl not Marker for i32 {}

struct Wrap where T { inner: T }
impl not Marker for Wrap<T> where T, requires not (T :- Marker) {}

struct LocalNotSend { x: i32 }
impl not Send for LocalNotSend {}

trait LocalOnly {}
struct LocalPlain { x: i32 }

trait Disjoint {}
struct Wrap2 where T { inner: T }
impl Disjoint for Wrap2<T> where T :- Copy {}
impl not Disjoint for Wrap2<T> where T, requires not (T :- Copy) {}

fn only_not_marker(x: T) -> i32 where T, requires not (T :- Marker) {
    let _ = x;
    10i32
}

fn only_not_send(x: T) -> i32 where T, requires not (T :- Send) {
    let _ = x;
    11i32
}

fn only_not_local(x: T) -> i32 where T, requires not (T :- LocalOnly) {
    let _ = x;
    11i32
}

fn generic_wrap_not_marker(w: Wrap<U>) -> i32 where U, requires not (U :- Marker) {
    only_not_marker(w)
}

fn main() -> i32 {
    let a = only_not_marker(1i32);
    let b = generic_wrap_not_marker(Wrap<i32> { inner: 2i32 });
    let c = only_not_send(LocalNotSend { x: 3i32 });
    let d = only_not_local(LocalPlain { x: 4i32 });
    a + b + c + d
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(build_and_run_opt("dr0013_a1_positive_negative_impls", positive, opt), 42);
    }
}

#[test]
fn dr_0014_structural_derive_send_sync_soundness() {
    // 1. Safe `derive Send` on struct with raw pointer `*i32` MUST be rejected (`E2001`).
    assert_check_rejects(
        "dr0014_derive_send_raw_ptr_rejected",
        r#"
use std.sync.Send;
struct BadPtr { p: *i32 }
derive Send for BadPtr;
fn main() -> i32 { 0i32 }
"#,
        &["E2001", "cannot derive `Send`"],
    );

    // 2. Safe `derive Sync` on enum with raw pointer `*i32` MUST be rejected (`E2001`).
    assert_check_rejects(
        "dr0014_derive_sync_raw_ptr_enum_rejected",
        r#"
use std.sync.Sync;
enum BadEnum { ok(i32), bad(*i32) }
derive Sync for BadEnum;
fn main() -> i32 { 0i32 }
"#,
        &["E2001", "cannot derive `Sync`"],
    );

    // 3. Safe `derive Send` on struct with `Slice<i32>` (non-Send) MUST be rejected (`E2001`).
    assert_check_rejects(
        "dr0014_derive_send_slice_rejected",
        r#"
use std.sync.Send;
struct BadSlice { s: Slice<i32> }
derive Send for BadSlice;
fn main() -> i32 { 0i32 }
"#,
        &["E2001", "cannot derive `Send`"],
    );

    // 4. Safe `derive Send` on struct containing non-Send local struct MUST be rejected (`E2001`).
    assert_check_rejects(
        "dr0014_derive_send_nested_non_send_rejected",
        r#"
use std.sync.Send;
struct NotSend { x: i32 }
struct Outer { inner: NotSend }
derive Send for Outer;
fn main() -> i32 { 0i32 }
"#,
        &["E2001", "cannot derive `Send`"],
    );

    // 5. Generic `derive Send for Pair<T> where T;` without `T :- Send` MUST be rejected (`E2001`).
    assert_check_rejects(
        "dr0014_derive_send_generic_missing_bound_rejected",
        r#"
use std.sync.Send;
struct Pair where T { first: T, second: i32 }
derive Send for Pair<T> where T;
fn main() -> i32 { 0i32 }
"#,
        &["E2001", "cannot derive `Send`"],
    );

    // 6. Hand-written safe `impl Send` STILL requires `unsafe impl`.
    assert_check_rejects(
        "dr0014_handwritten_safe_impl_send_still_rejected",
        r#"
use std.sync.Send;
struct Plain { x: i32 }
impl Send for Plain {}
fn main() -> i32 { 0i32 }
"#,
        &["requires `unsafe impl`"],
    );

    // 7. Positive controls (O0 & O2):
    //    - Safe structural `derive Send, Sync` on structs, enums, nested Send/Sync structs,
    //      generic `Pair<T> where T :- Send` / `T :- Sync`
    //    - Hand-written `unsafe impl Send` for raw-pointer wrapper still permitted
    let positive = r#"
use std.sync.{Send, Sync};

struct Inner { a: i32, b: bool }
derive Send for Inner;
derive Sync for Inner;

struct Outer {
    inner: Inner,
    opt: ?i64,
    pair: Tuple<u8, i32>,
}
derive Send for Outer;
derive Sync for Outer;

enum Message {
    ping(i32),
    nested(Inner),
}
derive Send for Message;
derive Sync for Message;

struct GenericBox where T { value: T }
derive Send for GenericBox<T> where T :- Send;
derive Sync for GenericBox<T> where T :- Sync;

struct LowLevelHandle { raw: *i32 }
unsafe impl Send for LowLevelHandle {}

fn require_send_sync(x: T) -> i32 where T :- Send + Sync {
    let _ = x;
    10i32
}

fn require_send(x: T) -> i32 where T :- Send {
    let _ = x;
    12i32
}

fn main() -> i32 {
    var dummy: i32 = 1i32;
    let o = Outer { inner: Inner { a: 1i32, b: true }, opt: 2i64, pair: (3u8, 4i32) };
    let m = Message.nested(Inner { a: 5i32, b: false });
    let g = GenericBox<Outer> { value: o };
    let h = LowLevelHandle { raw: dummy.ref };
    require_send_sync(m) + require_send_sync(g) + require_send_sync(Inner { a: 9i32, b: true }) + require_send(h)
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(build_and_run_opt("dr0014_positive_derive_send_sync", positive, opt), 42);
    }
}

#[test]
fn dr_0016_issue_0084_static_immutable_sync_and_static_var_unsafe_soundness() {
    // 1. Issue 0084 Repro 1: assigning to default immutable `static G: i32` is rejected (`E2262`).
    assert_check_rejects(
        "dr0016_assign_immutable_static_rejected",
        r#"
static G: i32 = 0i32;
fn main() -> i32 {
    G = 42i32;
    G
}
"#,
        &["E2262", "cannot assign to immutable `static`"],
    );

    // 2. Writing through `G.ref.* = ...` or `let p = G.ref; p.* = ...` on immutable `static`
    //    in safe code is rejected (`E2262`).
    assert_check_rejects(
        "dr0016_deref_write_immutable_static_rejected",
        r#"
static G: i32 = 10i32;
fn main() -> i32 {
    G.ref.* = 42i32;
    G
}
"#,
        &["E2262", "immutable `static`"],
    );
    assert_check_rejects(
        "dr0016_local_ptr_write_immutable_static_rejected",
        r#"
static G: i32 = 10i32;
fn main() -> i32 {
    let p = G.ref;
    p.* = 42i32;
    G
}
"#,
        &["E2262", "immutable `static`"],
    );

    // 3. Issue 0084 Repro 3: non-`Sync` immutable `static` (`?Rc<i32>`, `*i32`, non-Sync struct)
    //    MUST be rejected (`E2237`).
    assert_check_rejects(
        "dr0016_non_sync_rc_static_rejected",
        r#"
use std.mem.Rc;
static TELEPORT: ?Rc<i32> = null;
fn main() -> i32 { 0i32 }
"#,
        &["E2237", "Sync"],
    );
    assert_check_rejects(
        "dr0016_non_sync_struct_static_rejected",
        r#"
struct NotSync { x: i32 }
static BAD: NotSync = NotSync { x: 1i32 };
fn main() -> i32 { BAD.x }
"#,
        &["E2237", "Sync"],
    );

    // 4. `static var` reads, writes, and `.ref` outside `unsafe` MUST be rejected (`E2262`).
    assert_check_rejects(
        "dr0016_static_var_safe_write_rejected",
        r#"
static var G: i32 = 0i32;
fn main() -> i32 {
    G = 42i32;
    0i32
}
"#,
        &["E2262", "unsafe"],
    );
    assert_check_rejects(
        "dr0016_static_var_safe_read_rejected",
        r#"
static var G: i32 = 10i32;
fn main() -> i32 {
    G
}
"#,
        &["E2262", "unsafe"],
    );
    assert_check_rejects(
        "dr0016_static_var_safe_ref_rejected",
        r#"
static var G: i32 = 10i32;
fn main() -> i32 {
    let _p = G.ref;
    0i32
}
"#,
        &["E2262", "unsafe"],
    );

    // 5. Positive controls (O0 & O2):
    //    - Safe read of immutable `static` scalar, `derive Sync` struct, and `AtomicU64`
    //    - `unsafe` read/write of `static var` (both initialized and uninitialized)
    let positive = r#"
use std.sync.Sync;
use std.sync.atomics.{AtomicOrdering, AtomicU64, static_atomic_u64};

struct Config { base: i32 }
derive Sync for Config;

static CFG: Config = Config { base: 10i32 };
static SHARED: AtomicU64 = static_atomic_u64(0u64);
static var MUT_COUNTER: i32 = 2i32;
static var UNINIT_SLOT: i32;

fn main() -> i32 {
    let _ = SHARED.fetch_add(10u64, AtomicOrdering.seq_cst);
    let a = SHARED.load(AtomicOrdering.seq_cst).as(i32);
    let b = unsafe {
        MUT_COUNTER = MUT_COUNTER + 8i32;
        UNINIT_SLOT = 12i32;
        MUT_COUNTER + UNINIT_SLOT
    };
    CFG.base + a + b
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(build_and_run_opt("dr0016_positive_static_and_static_var", positive, opt), 42);
    }
}

#[test]
fn issue_0186_eq_and_ne_dispatch_through_eq_and_comptime_eq_traits() {
    // 1. Non-`Eq` struct, `?NonEq == ?NonEq`, `(NonEq, i32) == (NonEq, i32)`, and `Array<NonEq, 1>`
    //    MUST be rejected (`E2269`) instead of falling back to raw structural comparison!
    assert_check_rejects(
        "issue_0186_non_eq_struct_rejected",
        r#"
struct NonEq { x: i32 }
fn main() -> i32 {
    let a = NonEq { x: 1i32 };
    let b = NonEq { x: 1i32 };
    if a == b { 1i32 } else { 0i32 }
}
"#,
        &["E2269", "Eq"],
    );
    assert_check_rejects(
        "issue_0186_optional_non_eq_rejected",
        r#"
struct NonEq { x: i32 }
fn main() -> i32 {
    let a: ?NonEq = NonEq { x: 1i32 };
    let b: ?NonEq = NonEq { x: 1i32 };
    if a == b { 1i32 } else { 0i32 }
}
"#,
        &["E2269", "Eq"],
    );
    assert_check_rejects(
        "issue_0186_tuple_non_eq_rejected",
        r#"
struct NonEq { x: i32 }
fn main() -> i32 {
    let a = (NonEq { x: 1i32 }, 2i32);
    let b = (NonEq { x: 1i32 }, 2i32);
    if a == b { 1i32 } else { 0i32 }
}
"#,
        &["E2269", "Eq"],
    );
    assert_check_rejects(
        "issue_0186_array_non_eq_rejected",
        r#"
struct NonEq { x: i32 }
fn main() -> i32 {
    let a: Array<NonEq, 1> = [NonEq { x: 1i32 }];
    let b: Array<NonEq, 1> = [NonEq { x: 1i32 }];
    if a == b { 1i32 } else { 0i32 }
}
"#,
        &["E2269", "Eq"],
    );
    assert_check_rejects(
        "issue_0186_unconstrained_generic_eq_rejected",
        r#"
fn eq_any(a: T, b: T) -> bool where T { a == b }
fn main() -> i32 { 0i32 }
"#,
        &["E2269", "Eq"],
    );

    // 2. Full runtime + comptime dispatch parity at O0 and O2:
    //    - `String == String`, `String == "hello"` (`Eq<.Rhs = str>`)
    //    - `Vec<i32> == Vec<i32>`
    //    - Custom `Mod10` (`==`, `!=`, `?Mod10 == ?Mod10`, `(Mod10, i32) == (Mod10, i32)`)
    //    - `TotalFloat<f64>` IEEE-754 `totalOrder` (`-0.0 != +0.0`, `NaN == NaN`)
    //    - `ComptimeEq` on `CMod10` inside `comptime` block
    //    - `?NonEq == null` tag check remains valid!
    let positive = r#"
use std.prelude.*;
use std.string.String;
use std.collections.Vec;

struct Mod10 { v: i32 }
impl Eq for Mod10 {
    fn eq(*self, other: *Self) -> bool {
        (self.v.* % 10i32) == (other.v.* % 10i32)
    }
}

struct CMod10 { v: i32 }
comptime impl ComptimeEq for CMod10 {
    pure comptime fn eq(self, other: Self) -> bool {
        (self.v % 10i32) == (other.v % 10i32)
    }
}

struct NonEq { x: i32 }

const CT_EQ: bool = comptime {
    let a = CMod10 { v: 13i32 };
    let b = CMod10 { v: 23i32 };
    let c = CMod10 { v: 24i32 };
    (a == b) and (a != c)
};

fn main() -> i32 {
    var fails = 0i32;

    -- 1. String == String and heterogeneous String == str
    let s1 = String.from_str("hello");
    let s2 = String.from_str("hello");
    if not (s1 == s2) { fails = fails + 1i32; }
    if not (s1 == "hello") { fails = fails + 2i32; }

    -- 2. Vec == Vec
    var v1 = Vec<i32>.new();
    var v2 = Vec<i32>.new();
    v1.ref.push(1i32);
    v1.ref.push(2i32);
    v2.ref.push(1i32);
    v2.ref.push(2i32);
    if not (v1 == v2) { fails = fails + 4i32; }

    -- 3. Custom Eq `==`, `!=`, `?Mod10 == ?Mod10`, `(Mod10, i32) == (Mod10, i32)`
    let a = Mod10 { v: 13i32 };
    let b = Mod10 { v: 23i32 };
    if not (a == b) { fails = fails + 8i32; }
    if a != b { fails = fails + 16i32; }
    let oa: ?Mod10 = Mod10 { v: 13i32 };
    let ob: ?Mod10 = Mod10 { v: 23i32 };
    if not (oa == ob) { fails = fails + 32i32; }
    let ta = (Mod10 { v: 13i32 }, 7i32);
    let tb = (Mod10 { v: 23i32 }, 7i32);
    if not (ta == tb) { fails = fails + 64i32; }

    -- 4. ComptimeEq
    if not CT_EQ { fails = fails + 128i32; }

    -- 5. TotalFloat IEEE-754 totalOrder: -0.0 != +0.0, NaN == NaN
    let t_neg = TotalFloat<f64>.new(-0.0f64);
    let t_pos = TotalFloat<f64>.new(0.0f64);
    if t_neg == t_pos { fails = fails + 256i32; }
    let nan = 0.0f64 / 0.0f64;
    let tn1 = TotalFloat<f64>.new(nan);
    let tn2 = TotalFloat<f64>.new(nan);
    if not (tn1 == tn2) { fails = fails + 512i32; }

    -- 6. `?NonEq == null` tag check stays valid
    let opt_ne: ?NonEq = null;
    if not (opt_ne == null) { fails = fails + 1024i32; }

    -- 7. Rvalue struct and rvalue tuple equality dispatch
    if not (Mod10 { v: 13i32 } == Mod10 { v: 23i32 }) { fails = fails + 2048i32; }
    if not ((Mod10 { v: 13i32 }, 7i32) == (Mod10 { v: 23i32 }, 7i32)) { fails = fails + 4096i32; }

    if fails == 0i32 { return 42i32; }
    fails
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(build_and_run_opt("issue_0186_eq_comptime_eq_dispatch", positive, opt), 42);
    }
}

#[test]
fn issue_0186_enum_variant_shorthand_eq_and_ne() {
    // Data-carrying enum without `Eq` still rejects `== .variant` with `E2269`.
    assert_check_rejects(
        "issue_0186_shorthand_non_eq_data_enum_rejected",
        r#"
enum NonEqData {
    empty,
    num(i32),
}
fn main() -> i32 {
    let e = NonEqData.empty;
    if e == .empty { 1i32 } else { 0i32 }
}
"#,
        &["E2269", "Eq"],
    );

    let positive = r#"
enum LineBreaks {
    editor,
    strict,
    unicode,
}

enum Mode {
    fast,
    slow,
}
derive Clone, Copy, Eq for Mode;

enum TaggedMod10 {
    empty,
    num(i32),
}
derive Clone, Copy for TaggedMod10;

impl Eq for TaggedMod10 {
    fn eq(*self, other: *Self) -> bool {
        (self.*, other.*) match {
            (TaggedMod10.empty, TaggedMod10.empty) => true,
            (TaggedMod10.num(a), TaggedMod10.num(b)) => (a % 10i32) == (b % 10i32),
            _ => false,
        }
    }
}

fn main() -> i32 {
    var fails = 0i32;

    -- 1. Plain unit-only enum (no `Eq` impl) with `.variant` shorthand on RHS and LHS
    let policy = LineBreaks.editor;
    if not (policy == .editor) { fails = fails + 1i32; }
    if policy != .editor { fails = fails + 2i32; }
    if policy == .strict { fails = fails + 4i32; }
    if not (.editor == policy) { fails = fails + 8i32; }
    if not (.strict != policy) { fails = fails + 16i32; }

    -- 2. Optional `Eq` enum with `.variant` shorthand on RHS and LHS
    let opt_m: ?Mode = .fast;
    if not (opt_m == .fast) { fails = fails + 32i32; }
    if not (.fast == opt_m) { fails = fails + 64i32; }
    if opt_m == .slow { fails = fails + 128i32; }

    -- 3. Data-carrying enum with custom `Eq` and unit/payload `.variant` shorthands
    let e0 = TaggedMod10.empty;
    if not (e0 == .empty) { fails = fails + 256i32; }
    if not (.empty == e0) { fails = fails + 512i32; }
    if e0 == .num(13i32) { fails = fails + 1024i32; }
    let e1 = TaggedMod10.num(13i32);
    if not (e1 == .num(23i32)) { fails = fails + 2048i32; }
    if e1 != .num(23i32) { fails = fails + 4096i32; }
    if e1 == .num(24i32) { fails = fails + 8192i32; }
    let opt_e: ?TaggedMod10 = .num(13i32);
    if not (opt_e == .num(23i32)) { fails = fails + 16384i32; }

    if fails == 0i32 { return 42i32; }
    fails
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(
            build_and_run_opt("issue_0186_enum_shorthand_eq", positive, opt),
            42
        );
    }
}

#[test]
fn issue_0424_quote_parameter_domain_enforced_with_or_without_lift() {
    // 1. Non-`lift` nominal `quote owner: *u32` rejects `*u16` with `E2202`.
    assert_check_rejects(
        "issue_0424_non_lift_quote_mismatch",
        r#"
fn inspect(p: *u32) -> u32 { 1u32 }
struct Slot where quote owner: *u32 { index: u32 }
impl Slot<owner> where quote owner: *u32 {
    fn inspect_owner(*self) -> u32 { inspect(owner) }
}
fn main() -> u32 {
    var value = 7u16;
    let slot = Slot<value.ref> { index: 0u32 };
    slot.inspect_owner()
}
"#,
        &["E2202", "*u32", "*u16"],
    );

    // 2. `lift` nominal `quote owner: lift *u32` also rejects `*u16` with `E2202`.
    assert_check_rejects(
        "issue_0424_lift_quote_mismatch",
        r#"
fn inspect(p: *u32) -> u32 { 1u32 }
struct Slot where quote owner: lift *u32 { index: u32 }
impl Slot<owner> where quote owner: lift *u32 {
    fn inspect_owner(*self) -> u32 { inspect(owner) }
}
fn main() -> u32 {
    var value = 7u16;
    let slot = Slot<value.ref> { index: 0u32 };
    slot.inspect_owner()
}
"#,
        &["E2202", "*u32", "*u16"],
    );

    // 3. Global `static` address supplied to non-`lift` `quote owner: *u32` also rejects `*u16`.
    assert_check_rejects(
        "issue_0424_global_non_lift_quote_mismatch",
        r#"
static BAD: u16 = 7u16;
const BAD_PTR: *u16 = BAD.ref;
struct Slot where quote owner: *u32 { index: u32 }
fn main() -> i32 {
    let _slot: Slot<BAD_PTR> = Slot<BAD_PTR> { index: 0u32 };
    0i32
}
"#,
        &["E2202", "*u32", "*u16"],
    );

    // 4. Matching `*u32` succeeds for both non-`lift` and `lift` quote parameters at O0 and O2.
    let valid_src = r#"
fn inspect(p: *u32) -> u32 { p.* }

struct PlainSlot where quote owner: *u32 { index: u32 }
impl PlainSlot<owner> where quote owner: *u32 {
    fn inspect_owner(*self) -> u32 { inspect(owner) + self.index.* }
}

struct LiftSlot where quote owner: lift *u32 { index: u32 }
impl LiftSlot<owner> where quote owner: lift *u32 {
    fn inspect_owner(*self) -> u32 { inspect(owner) + self.index.* }
}

pub fn main() -> i32 {
    var value = 20u32;
    let s1 = PlainSlot<value.ref> { index: 1u32 };
    let s2 = LiftSlot<value.ref> { index: 1u32 };
    if (s1.inspect_owner() + s2.inspect_owner()) == 42u32 { 42i32 } else { 1i32 }
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(
            build_and_run_opt("issue_0424_quote_domain_valid", valid_src, opt),
            42
        );
    }
}

#[test]
fn issue_0419_borrow_error_result_in_place_and_clone_provenance() {
    // 1. Negative: returning borrowed Ok pointer under an unrelated projection must be rejected.
    assert_check_rejects(
        "issue_0419_wrong_ok_projection_rejected",
        r#"
enum SmallErr { Bad }
fn bad_ok(value: *!SmallErr i32, other: *i32) -> &other *i32 {
    value match {
        x! => x,
        error _ => other,
    }
}
fn main() -> i32 { 0i32 }
"#,
        &["E7304", "value"],
    );

    // 2. Negative: returning borrowed Err pointer under an unrelated projection must be rejected.
    assert_check_rejects(
        "issue_0419_wrong_err_projection_rejected",
        r#"
enum SmallErr { Bad }
fn bad_err(value: *!SmallErr i32, other: *SmallErr) -> &other *SmallErr {
    value match {
        _! => other,
        error err => err,
    }
}
fn main() -> i32 { 0i32 }
"#,
        &["E7304", "value"],
    );

    // 3. Negative: overwriting the error-result storage while a borrowed payload pointer is live
    //    must be rejected (`E7303` layout invalidation).
    assert_check_rejects(
        "issue_0419_overwrite_invalidates_borrowed_payload",
        r#"
enum SmallErr { Bad }
fn main() -> i32 {
    var r: !SmallErr i32 = 10i32;
    let p: ?*i32 = r.ref match {
        x! => x,
        error _ => null,
    };
    r = error SmallErr.Bad;
    p match {
        q? => q.*,
        null => 0i32,
    }
}
"#,
        &["E7303"],
    );

    // 4. Negative: multi-error catch-all binding cannot borrow `*![E1, E2] T` in place.
    assert_check_rejects(
        "issue_0419_multi_error_catchall_borrow_rejected",
        r#"
enum E1Err { A }
enum E2Err { B }
fn inspect(v: *![E1Err, E2Err] i32) -> i32 {
    v match {
        x! => x.*,
        error e => 0i32,
    }
}
fn main() -> i32 { 0i32 }
"#,
        &["E2236"],
    );

    // 5. Positive runtime O0/O2 matrix:
    //    - exact `issues/0419-borrow-error-result/repro.fl` behavior
    //    - in-place mutation through borrowed Ok `*i32` and Err `*ErrBox` proves no temp copy
    //    - returning `&value ?*T` / `&value ?*E` preserves provenance
    //    - `Clone for !E T` (from `library.patch`) works in place on both Ok and Err branches
    //      for non-Copy types and preserves exact original storage address
    let positive = r#"
enum SmallErr { Bad }
derive Clone, Copy for SmallErr;

struct PayloadErr { code: i32 }
derive Clone, Copy for PayloadErr;

struct NonCopyVal { v: i32 }
impl Clone for NonCopyVal {
    fn clone(*self) -> Self {
        NonCopyVal { v: self.v.* }
    }
}

struct BorrowedSlot {
    tag: i32,
    origin: ?*i32,
}
impl Clone for BorrowedSlot {
    spec fn clone_view(*self) -> MemoryView {
        self'cell
    }

    fn clone(*self) -> Self {
        BorrowedSlot { tag: self.tag.*, origin: self.tag }
    }
}

fn inspect(value: *!SmallErr i32) -> i32 {
    value match {
        x! => x.*,
        error err => 1i32,
    }
}

fn borrow_ok(value: *!PayloadErr i32) -> &value ?*i32
where outcomes read(value'cell)
{
    value match {
        x! => x,
        error _ => null,
    }
}

fn borrow_err(value: *!PayloadErr i32) -> &value ?*PayloadErr
where outcomes read(value'cell)
{
    value match {
        _! => null,
        error err => err,
    }
}

pub fn main() -> i32 {
    var fails = 0i32;

    -- 1. Exact repro.fl check
    var r0: !SmallErr i32 = 42i32;
    if inspect(r0.ref) != 42i32 { fails = fails + 1i32; }

    -- 2. In-place mutation of Ok payload via borrowed `*i32` + `&value` return view
    var r1: !PayloadErr i32 = 10i32;
    r1.ref match {
        p! => { p.* = 25i32; },
        error _ => { fails = fails + 2i32; },
    };
    let v1 = borrow_ok(r1.ref) match {
        p? => p.*,
        null => 0i32,
    };
    if v1 != 25i32 { fails = fails + 4i32; }

    -- 3. In-place mutation of Err payload via borrowed `*PayloadErr` + `&value` return view
    var r2: !PayloadErr i32 = error PayloadErr { code: 7i32 };
    r2.ref match {
        _! => { fails = fails + 8i32; },
        error ep => { ep.code.* = 99i32; },
    };
    let c2 = borrow_err(r2.ref) match {
        ep? => ep.code.*,
        null => 0i32,
    };
    if c2 != 99i32 { fails = fails + 16i32; }

    -- 4. `Clone for !E T` on non-Copy `NonCopyVal` (both Ok and Err paths)
    var ok_val: !PayloadErr NonCopyVal = NonCopyVal { v: 77i32 };
    let ok_cloned: !PayloadErr NonCopyVal = ok_val.as(Clone).clone();
    let ok_match = ok_cloned.ref match {
        s! => s.v.* == 77i32,
        error _ => false,
    };
    if not ok_match { fails = fails + 32i32; }

    var err_val: !PayloadErr NonCopyVal = error PayloadErr { code: 55i32 };
    let err_cloned: !PayloadErr NonCopyVal = err_val.as(Clone).clone();
    let err_match = err_cloned.ref match {
        _! => false,
        error e => e.code.* == 55i32,
    };
    if not err_match { fails = fails + 64i32; }

    -- 5. `Clone for !E T` borrows in place so `clone()` observes the original storage address!
    var slot_res: !PayloadErr BorrowedSlot = BorrowedSlot { tag: 88i32, origin: null };
    let slot_cloned: !PayloadErr BorrowedSlot = slot_res.as(Clone).clone();
    let cloned_addr: ?*i32 = slot_cloned.ref match {
        b! => b.origin.*,
        error _ => null,
    };
    let orig_addr: ?*i32 = slot_res.ref match {
        b! => b.tag,
        error _ => null,
    };
    let same_addr = (orig_addr, cloned_addr) match {
        (p1?, p2?) => (p1 == p2) and (p2.* == 88i32),
        _ => false,
    };
    if not same_addr { fails = fails + 128i32; }

    if fails == 0i32 { return 42i32; }
    fails
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(
            build_and_run_opt("issue_0419_borrow_error_result", positive, opt),
            42
        );
    }
}
