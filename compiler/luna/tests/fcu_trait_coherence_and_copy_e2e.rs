//! End-to-end regression suite for:
//! - Issue 0025: two-phase shared coherence (C25-A), specialized impl missing phase must not
//!   fall back to blanket impl (C25-B), `pure comptime trait` rejects ordinary `impl`/`derive`
//!   (C25-C), and user impls forbid closure subjects (C25-D).
//! - Issue 0029: `impl Copy`, `derive Copy`, and `derive Clone` recursively verify struct fields,
//!   enum variant payloads, nested compounds, transitive `Drop`, and generic `where T :- Copy`.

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

fn check_source(label: &str, src: &str) -> luna::fcu_driver::FcuCheckReport {
    let dir = temp_case_dir(label);
    let path = dir.join("case.fl");
    fs::write(&path, src).expect("write flurry case");
    check_path_fcu(&path, &sysroot_dir(), shared_cache_dir(), 2).expect("run check_path_fcu")
}

fn build_and_run_exit_code(label: &str, src: &str, opt_level: OptimizationLevel) -> i32 {
    let dir = temp_case_dir(label);
    let path = dir.join("case.fl");
    let bin = dir.join("case_bin");
    fs::write(&path, src).expect("write flurry case");
    let opts = FcuBuildOptions {
        opt_level,
        lto_mode: LtoMode::None,
        jobs: 2,
        verify_modules: true,
        ..FcuBuildOptions::default()
    };
    build_path_fcu(&path, &sysroot_dir(), shared_cache_dir(), &bin, opts)
        .unwrap_or_else(|e| panic!("build failed for {label} ({opt_level:?}): {e}"));
    let out = Command::new(&bin)
        .output()
        .unwrap_or_else(|e| panic!("run failed for {label}: {e}"));
    out.status.code().unwrap_or(-1)
}

#[test]
fn inline_trait_selection_keeps_positional_and_defaulted_arguments() {
    let src = r#"
struct Left {}
struct Right {}
struct Row {}
trait Access where Path, .Value: Type = u32 {}
impl Access<Left, .Value = u32> for Row {}

fn select(comptime Field: Type) -> i32 {
    inline if Row :- Access<Left, .Value = Field> { 1i32 } else { 0i32 }
}

trait Same where .Other: Type = Self {}
impl Same<.Other = Row> for Row {}
impl Left {
    fn accepts_row() -> bool {
        inline if Row :- Same<.Other = Self> { return false; }
        inline if Row :- Same { true } else { false }
    }
}

fn main() -> i32 {
    return 6i32 while not Left.accepts_row();
    const P = Left;
    inline if Row :- Access<Right> { return 1i32; }
    inline if Row :- Access<Left, .Value = bool> { return 2i32; }
    inline if Row :- Access<P> {
        return 3i32 while select(u32) != 1i32;
        return 4i32 while select(bool) != 0i32;
        0i32
    } else {
        5i32
    }
}
"#;
    assert_eq!(
        build_and_run_exit_code("inline_applied_trait", src, OptimizationLevel::O0),
        0
    );
}

// ── Issue 0025 ────────────────────────────────────────────────────────────────

#[test]
fn issue_0025_c25a_cross_phase_overlap_rejected_and_complementary_accepted() {
    let overlap_src = r#"
use attrs.comptime_phase;

trait Dual {
    fn rt(*self) -> i32;
    ^comptime_phase
    comptime fn ct(self) -> i32;
}

struct Pair where A, B { a: A, b: B }
struct TagA {}
struct TagB {}

impl Dual for Pair<TagA, T> where T {
    fn rt(*self) -> i32 { 1i32 }
}

comptime impl Dual for Pair<U, TagB> where U {
    ^comptime_phase
    comptime fn ct(self) -> i32 { 2i32 }
}

fn main() -> i32 { 0i32 }
"#;
    let rep = check_source("0025_c25a_overlap", overlap_src);
    assert!(
        rep.error_count > 0,
        "C25-A cross-phase equal-precision overlap must be rejected"
    );
    let combined = rep.diagnostics.join("\n");
    assert!(
        combined.contains("2601") || combined.contains("COHERENCE_OVERLAP"),
        "C25-A expected coherence overlap diagnostic, got:\n{combined}"
    );

    // Legal complementary same-head phases (blanket + concrete) must both pass.
    let complementary_ok = r#"
use attrs.comptime_phase;

trait Dual {
    fn rt(*self) -> i32;
    ^comptime_phase
    comptime fn ct(self) -> i32;
}

struct DeviceTag { code: i32 }

impl Dual for T where T {
    fn rt(*self) -> i32 { 1i32 }
}

comptime impl Dual for T where T {
    ^comptime_phase
    comptime fn ct(self) -> i32 { 10i32 }
}

impl Dual for DeviceTag {
    fn rt(*self) -> i32 { self.code.* }
}

comptime impl Dual for DeviceTag {
    ^comptime_phase
    comptime fn ct(self) -> i32 { self.code }
}

const C: i32 = comptime { (DeviceTag { code: 42i32 }).ct() };
fn main() -> i32 {
    let d = DeviceTag { code: 7i32 };
    d.rt() + C
}
"#;
    let rep_ok = check_source("0025_c25a_complementary_ok", complementary_ok);
    assert_eq!(
        rep_ok.error_count,
        0,
        "complementary two-phase impls must pass, got:\n{}",
        rep_ok.diagnostics.join("\n")
    );
    let code = build_and_run_exit_code(
        "0025_c25a_complementary_run",
        complementary_ok,
        OptimizationLevel::O0,
    );
    assert_eq!(code, 49);
}

#[test]
fn issue_0025_c25b_specialized_missing_phase_does_not_fallback_to_blanket() {
    let missing_phase_src = r#"
use attrs.comptime_phase;

trait Dual {
    fn rt(*self) -> i32;
    ^comptime_phase
    comptime fn ct(self) -> i32;
}

impl Dual for T where T {
    fn rt(*self) -> i32 { 1i32 }
}

comptime impl Dual for T where T {
    ^comptime_phase
    comptime fn ct(self) -> i32 { 10i32 }
}

impl Dual for i32 {
    fn rt(*self) -> i32 { 2i32 }
}

const C: i32 = comptime { (5i32).ct() };
fn main() -> i32 { C }
"#;
    let rep = check_source("0025_c25b_missing_phase", missing_phase_src);
    assert!(
        rep.error_count > 0,
        "C25-B specialized `impl Dual for i32` missing comptime phase must NOT fall back to blanket"
    );

    // Explicit `.as(Dual).ct()` must also be rejected for missing comptime phase.
    let explicit_missing_src = r#"
use attrs.comptime_phase;

trait Dual {
    fn rt(*self) -> i32;
    ^comptime_phase
    comptime fn ct(self) -> i32;
}

impl Dual for T where T {
    fn rt(*self) -> i32 { 1i32 }
}

comptime impl Dual for T where T {
    ^comptime_phase
    comptime fn ct(self) -> i32 { 10i32 }
}

impl Dual for i32 {
    fn rt(*self) -> i32 { 2i32 }
}

const C: i32 = comptime { (5i32).as(Dual).ct() };
fn main() -> i32 { C }
"#;
    let rep_exp = check_source("0025_c25b_explicit_missing", explicit_missing_src);
    assert!(
        rep_exp.error_count > 0,
        "C25-B explicit `.as(Dual).ct()` on missing comptime phase must be rejected"
    );

    // Adding `comptime impl Dual for i32` makes it succeed and hit the specialized `i32` impl (25)!
    let complete_src = r#"
use attrs.comptime_phase;

trait Dual {
    fn rt(*self) -> i32;
    ^comptime_phase
    comptime fn ct(self) -> i32;
}

impl Dual for T where T {
    fn rt(*self) -> i32 { 1i32 }
}

comptime impl Dual for T where T {
    ^comptime_phase
    comptime fn ct(self) -> i32 { 10i32 }
}

impl Dual for i32 {
    fn rt(*self) -> i32 { 2i32 }
}

comptime impl Dual for i32 {
    ^comptime_phase
    comptime fn ct(self) -> i32 { 25i32 }
}

const C: i32 = comptime { (5i32).ct() };
fn main() -> i32 { C }
"#;
    let code = build_and_run_exit_code(
        "0025_c25b_complete_run",
        complete_src,
        OptimizationLevel::O0,
    );
    assert_eq!(code, 25);
}

#[test]
fn issue_0025_c25c_pure_comptime_trait_requires_comptime_impl_and_derive() {
    let bad_impl = r#"
pure comptime trait OnlyCt {
    comptime fn val(self) -> i32;
}

struct S { x: i32 }

impl OnlyCt for S {
    comptime fn val(self) -> i32 { self.x }
}

fn main() -> i32 { 0i32 }
"#;
    let rep_bad = check_source("0025_c25c_bad_impl", bad_impl);
    assert!(
        rep_bad.error_count > 0,
        "C25-C ordinary `impl` for `pure comptime trait` must be rejected"
    );

    let bad_derive = r#"
pure comptime trait OnlyCt {
    comptime fn val(self) -> i32 { 1i32 }
}

struct S { x: i32 }

derive OnlyCt for S;

fn main() -> i32 { 0i32 }
"#;
    let rep_bad_d = check_source("0025_c25c_bad_derive", bad_derive);
    assert!(
        rep_bad_d.error_count > 0,
        "C25-C ordinary `derive` for `pure comptime trait` must be rejected"
    );

    let good_impl = r#"
pure comptime trait OnlyCt {
    comptime fn val(self) -> i32;
}

struct S { x: i32 }

comptime impl OnlyCt for S {
    comptime fn val(self) -> i32 { self.x }
}

const V: i32 = comptime { (S { x: 19i32 }).val() };
fn main() -> i32 { V }
"#;
    let code = build_and_run_exit_code("0025_c25c_good_impl", good_impl, OptimizationLevel::O0);
    assert_eq!(code, 19);
}

#[test]
fn issue_0025_c25d_closure_subject_forbidden_for_user_impl() {
    let bad_closure_impl = r#"
trait Marker { fn mark(*self) -> i32; }

impl Marker for %c fn() -> i32 where c: Type.vars.Closure {
    fn mark(*self) -> i32 { 1i32 }
}

fn main() -> i32 { 0i32 }
"#;
    let rep = check_source("0025_c25d_closure_impl", bad_closure_impl);
    assert!(
        rep.error_count > 0,
        "C25-D user `impl Marker for %c fn() -> i32` must be rejected"
    );

    // User blanket `impl Marker for T where T` must NOT bypass closure-subject prohibition.
    let blanket_on_closure = r#"
trait Marker { fn mark(*self) -> i32; }

impl Marker for T where T {
    fn mark(*self) -> i32 { 1i32 }
}

fn main() -> i32 {
    let base: i32 = 41i32;
    let f = |x: i32| -> i32 { x + base };
    f.as(Marker).mark()
}
"#;
    let rep_blanket = check_source("0025_c25d_blanket_closure_call", blanket_on_closure);
    assert!(
        rep_blanket.error_count > 0,
        "C25-D user blanket impl must not apply to closure subject"
    );

    let blanket_bound_on_closure = r#"
trait Marker { fn mark(*self) -> i32; }

impl Marker for T where T {
    fn mark(*self) -> i32 { 1i32 }
}

fn use_marker(x: X) -> i32 where X :- Marker {
    x.as(Marker).mark()
}

fn main() -> i32 {
    let base: i32 = 41i32;
    let f = |x: i32| -> i32 { x + base };
    use_marker(f)
}
"#;
    let rep_bound = check_source("0025_c25d_blanket_bound_closure", blanket_bound_on_closure);
    assert!(
        rep_bound.error_count > 0,
        "C25-D user blanket impl must not satisfy `X :- Marker` for closure subject"
    );
}

// ── Issue 0029 ────────────────────────────────────────────────────────────────

#[test]
fn issue_0029_copy_impl_and_derive_reject_drop_and_non_copy_fields() {
    // C29-A1: `impl Copy` on struct with `Drop` field.
    let c29_a1 = r#"
struct Inner { id: i32, log: *i32 }
impl Drop for Inner {
    fn drop(*self) { self.log.*.* = self.log.*.* + 1i32; }
}
impl Clone for Inner {
    fn clone(*self) -> Self { Inner { id: self.id.*, log: self.log.* } }
}
struct Wrap { inner: Inner }
derive Clone for Wrap;
impl Copy for Wrap {}
fn main() -> i32 { 0i32 }
"#;
    let r = check_source("0029_c29_a1_impl_copy_drop_field", c29_a1);
    assert!(
        r.error_count > 0,
        "C29-A1 `impl Copy` with `Drop` field must be rejected"
    );

    // C29-A2: `derive Copy` on struct with `Drop` field.
    let c29_a2 = r#"
struct Inner { id: i32, log: *i32 }
impl Drop for Inner {
    fn drop(*self) { self.log.*.* = self.log.*.* + 1i32; }
}
impl Clone for Inner {
    fn clone(*self) -> Self { Inner { id: self.id.*, log: self.log.* } }
}
struct Wrap { inner: Inner }
derive Clone for Wrap;
derive Copy for Wrap;
fn main() -> i32 { 0i32 }
"#;
    let r = check_source("0029_c29_a2_derive_copy_drop_field", c29_a2);
    assert!(
        r.error_count > 0,
        "C29-A2 `derive Copy` with `Drop` field must be rejected"
    );

    // C29-B: `derive Copy` on struct with non-`Copy` affine field (even though `Clone` is impl'd).
    let c29_b = r#"
struct Ticket { id: i32 }
impl Clone for Ticket {
    fn clone(*self) -> Self { Ticket { id: self.id.* } }
}
struct Wrap { t: Ticket }
derive Clone for Wrap;
derive Copy for Wrap;
fn main() -> i32 { 0i32 }
"#;
    let r = check_source("0029_c29_b_derive_copy_non_copy_field", c29_b);
    assert!(
        r.error_count > 0,
        "C29-B `derive Copy` with non-`Copy` field must be rejected"
    );

    // C29-C: `derive Clone` alone on struct with non-`Clone` field must be rejected.
    let c29_c = r#"
struct NonClone { id: i32 }
struct Wrap { inner: NonClone }
derive Clone for Wrap;
fn main() -> i32 { 0i32 }
"#;
    let r = check_source("0029_c29_c_non_clone_field", c29_c);
    assert!(
        r.error_count > 0,
        "C29-C `derive Clone` with non-`Clone` field must be rejected"
    );

    // C29-C2: Direct `impl Copy` + `impl Drop` on the same type (even when `impl Drop` appears after `impl Copy`).
    let c29_direct_drop = r#"
struct Handle { id: i32 }
impl Clone for Handle {
    fn clone(*self) -> Self { Handle { id: self.id.* } }
}
impl Copy for Handle {}
impl Drop for Handle {
    fn drop(*self) {}
}
fn main() -> i32 { 0i32 }
"#;
    let r = check_source("0029_c29_direct_drop_after_copy", c29_direct_drop);
    assert!(
        r.error_count > 0,
        "C29 direct `impl Copy` + `impl Drop` (order-independent) must be rejected"
    );

    // C29-C3: Two-level transitive `Drop` (`Outer -> Mid -> Inner`).
    let c29_transitive = r#"
struct Inner { id: i32 }
impl Drop for Inner { fn drop(*self) {} }
impl Clone for Inner { fn clone(*self) -> Self { Inner { id: self.id.* } } }
struct Mid { inner: Inner }
derive Clone for Mid;
struct Outer { mid: Mid }
derive Clone for Outer;
impl Copy for Outer {}
fn main() -> i32 { 0i32 }
"#;
    let r = check_source("0029_c29_transitive_drop", c29_transitive);
    assert!(
        r.error_count > 0,
        "C29 transitive `Drop` (`Outer -> Mid -> Inner`) must be rejected for `impl Copy`"
    );

    // C29-D: Enum variant payload with `Drop` or non-`Copy` field.
    let c29_enum = r#"
struct Ticket { id: i32 }
impl Clone for Ticket {
    fn clone(*self) -> Self { Ticket { id: self.id.* } }
}
enum Choice {
    num(i32),
    hold(Ticket),
}
derive Clone for Choice;
impl Copy for Choice {}
fn main() -> i32 { 0i32 }
"#;
    let r = check_source("0029_c29_d_enum_non_copy_payload", c29_enum);
    assert!(
        r.error_count > 0,
        "C29-D `impl Copy` on enum with non-`Copy` payload must be rejected"
    );

    // C29-E: Generic `impl Copy for Wrap<T> where T` missing `T :- Copy` bound.
    let c29_generic_missing = r#"
struct Wrap where T { inner: T }
impl Clone for Wrap<T> where T :- Clone {
    fn clone(*self) -> Self { Wrap<T> { inner: self.inner.clone() } }
}
impl Copy for Wrap<T> where T {}
fn main() -> i32 { 0i32 }
"#;
    let r = check_source("0029_c29_e_generic_missing_bound", c29_generic_missing);
    assert!(
        r.error_count > 0,
        "C29-E generic `impl Copy for Wrap<T> where T` without `T :- Copy` must be rejected"
    );

    // C29-F: Compound fields (`?Inner`, `(i32, Inner)`, `Array<Inner, 2>`) with `Drop`.
    let c29_compound = r#"
struct Inner { id: i32 }
impl Drop for Inner {
    fn drop(*self) {}
}
impl Clone for Inner {
    fn clone(*self) -> Self { Inner { id: self.id.* } }
}
struct Wrap { maybe: ?Inner }
derive Clone for Wrap;
impl Copy for Wrap {}
fn main() -> i32 { 0i32 }
"#;
    let r = check_source("0029_c29_f_optional_drop_field", c29_compound);
    assert!(
        r.error_count > 0,
        "C29-F `impl Copy` with `?Drop` field must be rejected"
    );

    let c29_tuple_compound = r#"
struct Inner { id: i32 }
impl Drop for Inner { fn drop(*self) {} }
impl Clone for Inner { fn clone(*self) -> Self { Inner { id: self.id.* } } }
struct Wrap { pair: (i32, Inner) }
derive Clone for Wrap;
impl Copy for Wrap {}
fn main() -> i32 { 0i32 }
"#;
    let r = check_source("0029_c29_f_tuple_drop_field", c29_tuple_compound);
    assert!(
        r.error_count > 0,
        "C29-F `impl Copy` with `(i32, Drop)` field must be rejected"
    );

    // Positive controls: legal Copy struct, pointer to Drop struct, and conditional generic Copy!
    let legal_copy = r#"
struct Inner { id: i32 }
impl Drop for Inner {
    fn drop(*self) {}
}

struct Point { x: i32, y: i32 }
derive Clone, Copy for Point;

struct PtrHolder { p: *Inner }
derive Clone, Copy for PtrHolder;

struct Boxed where T { value: T }
derive Clone for Boxed<T> where T :- Clone;
derive Copy for Boxed<T> where T :- Copy;

enum Small {
    none,
    pt(Point),
}
derive Clone, Copy for Small;

fn main() -> i32 {
    let p = Point { x: 10i32, y: 20i32 };
    let q = p;
    let b = Boxed<Point> { value: q };
    let b2 = b;
    p.x + b2.value.y
}
"#;
    let rep_ok = check_source("0029_legal_copy_ok", legal_copy);
    assert_eq!(
        rep_ok.error_count,
        0,
        "legal Copy structs/enums/pointer-holders/generic-bounded impls must pass, got:\n{}",
        rep_ok.diagnostics.join("\n")
    );
    let code = build_and_run_exit_code("0029_legal_copy_run", legal_copy, OptimizationLevel::O0);
    assert_eq!(code, 30);
}

#[test]
fn unqualified_member_requires_a_unique_trait_source() {
    let left = "trait Left { fn get(*self) -> i32; } impl Left for Count { fn get(*self) -> i32 = self.n.*; }";
    let right =
        "trait Right { fn get(*self) -> i32; } impl Right for Count { fn get(*self) -> i32 = 1; }";
    for (a, b) in [(left, right), (right, left)] {
        let src = format!(
            "struct Count {{ n: i32 }} {a} {b} fn main() -> i32 {{ let x = Count {{ n: 42 }} x.get() }}"
        );
        let report = check_source("ambiguous", &src);
        let diagnostics = report.diagnostics.join("\n");
        assert!(
            diagnostics.contains("ambiguous trait member `get` from Left, Right"),
            "{diagnostics}"
        );
        let qualified = src.replace("x.get()", "x.as(Left).get()");
        assert_eq!(
            build_and_run_exit_code("qualified", &qualified, OptimizationLevel::O0),
            42
        );
    }
}

#[test]
fn derivation_requires_a_registered_strategy_and_complete_output() {
    let source = r#"
trait Read { fn get(*self) -> i32; }
struct Count { n: i32 }
derive fn by_field for Read { fn get(*self) -> i32 = self.n.*; }
derive Read for Count;
pub fn main() -> i32 = 0;
"#;
    let explicit = source.replace("derive Read for", "derive Read.use(by_field) for");
    let valid = check_source("explicit", &explicit);
    assert_eq!(valid.error_count, 0, "{:?}", valid.diagnostics);
    for (label, src, message) in [
        ("unmarked", source.to_owned(), "no default derivation"),
        (
            "empty",
            explicit.replace("fn get(*self) -> i32 = self.n.*;", ""),
            "missing required member",
        ),
        (
            "marker",
            "trait Marker {} struct Count {} derive Marker for Count;".to_owned(),
            "no default derivation",
        ),
    ] {
        let report = check_source(label, &src);
        assert!(
            report.diagnostics.join("\n").contains(message),
            "{label}: {:?}",
            report.diagnostics
        );
    }
}

#[test]
fn generated_signatures_are_checked_even_without_a_call() {
    let source = r#"
trait Read { fn get(*self, n: i32) -> i32; }
struct Count { n: i32 }
derive fn by_field for Read { fn get(*self, n: i32) -> i32 = self.n.* + n; }
derive Read.use(by_field) for Count;
pub fn main() -> i32 = 0;
"#;
    let valid = check_source("valid_generated", source);
    assert_eq!(valid.error_count, 0, "{:?}", valid.diagnostics);
    for (label, method, message) in [
        (
            "return",
            "fn get(*self, n: i32) -> bool = false;",
            "return type",
        ),
        (
            "argument",
            "fn get(*self, n: bool) -> i32 = 0;",
            "parameter 2",
        ),
        ("arity", "fn get(*self) -> i32 = 0;", "parameter(s)"),
    ] {
        let src = source.replace("fn get(*self, n: i32) -> i32 = self.n.* + n;", method);
        let report = check_source(label, &src);
        assert!(
            report.diagnostics.join("\n").contains(message),
            "{label}: {:?}",
            report.diagnostics
        );
    }
}

#[test]
fn specialization_keeps_the_bound_member_source() {
    let src = r#"
trait Read { fn get(*self) -> i32; }
struct Count { n: i32 }
impl Read for Count { fn get(*self) -> i32 = self.n.*; }
impl Count { fn get(*self) -> i32 = 1; }
fn read(x: T, y: Count) -> i32 where T :- Read = x.get() + y.get();
fn main() -> i32 = read(Count { n: 41 }, Count { n: 0 });
"#;
    assert_eq!(
        build_and_run_exit_code("bound_origin", src, OptimizationLevel::O0),
        42
    );
}

#[test]
fn specialization_keeps_the_default_method_source() {
    let src = r#"
trait Read { fn get(*self) -> i32; fn twice(*self) -> i32 { self.get() + self.get() } }
struct Count { n: i32 }
impl Read for Count { fn get(*self) -> i32 = self.n.*; }
impl Count { fn get(*self) -> i32 = 1; }
fn main() -> i32 { let a = Count { n: 21 }; a.twice() }
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(build_and_run_exit_code("default_origin", src, opt), 42);
    }
}

#[test]
fn lexical_bounds_require_a_unique_member_source() {
    let src = r#"
trait Read { fn get(*self) -> i32; }
trait Other { fn get(*self) -> i32; }
struct Count { n: i32 }
impl Read for Count { fn get(*self) -> i32 = self.n.*; }
impl Other for Count { fn get(*self) -> i32 = 0; }
fn read(x: T) -> i32 where T :- Read + Other = x.get();
fn main() -> i32 = read(Count { n: 42 });
"#;
    for bounds in ["Read + Other", "Other + Read"] {
        let report = check_source("bound_collision", &src.replace("Read + Other", bounds));
        assert!(
            report
                .diagnostics
                .join("\n")
                .contains("ambiguous trait member `get` from Other, Read"),
            "{:?}",
            report.diagnostics
        );
    }
    let inherited = src.replace("T :- Read + Other", "T :- Both");
    for bounds in ["Read + Other", "Other + Read"] {
        let code = format!("{inherited} trait Both :- {bounds} {{}} impl Both for Count {{}}");
        let report = check_source("inherited_collision", &code);
        assert!(
            report
                .diagnostics
                .join("\n")
                .contains("ambiguous trait member `get` from Other, Read"),
            "{:?}",
            report.diagnostics
        );
    }
    let diamond = format!(
        "{inherited} trait Left :- Read {{}} trait Right :- Read {{}} trait Both :- Left + Right {{}} impl Left for Count {{}} impl Right for Count {{}} impl Both for Count {{}}"
    );
    assert_eq!(
        build_and_run_exit_code("diamond", &diamond, OptimizationLevel::O0),
        42
    );
    let explicit = src.replace("x.get()", "x.as(Read).get()");
    assert_eq!(
        build_and_run_exit_code("bound_explicit", &explicit, OptimizationLevel::O0),
        42
    );
}

#[test]
fn associated_family_binds_declared_inputs_before_reduction() {
    let source = r#"
trait Family {
    assoc Out: for<S: Type, T: Type> Type = |x: Type, y: Type| -> Type { x }
}
struct Data {}
impl Family for Data {}
fn take(n: Data.Out<.T = bool, .S = i32>) -> i32 { n }
fn main() -> i32 { take(42) }
"#;
    assert_eq!(
        build_and_run_exit_code("family_named", source, OptimizationLevel::O0),
        42
    );
    for (label, args) in [
        ("extra", "i32, bool, i32"),
        ("missing", "i32"),
        ("unknown", "i32, .x = bool"),
        ("duplicate", "i32, .S = i32"),
        ("domain", "i32, 42"),
    ] {
        let report = check_source(label, &source.replace(".T = bool, .S = i32", args));
        assert!(report.error_count > 0, "accepted {args}");
    }
}

#[test]
fn associated_equations_reject_cycles_before_use() {
    let used = r#"
trait Source {
    assoc Item: Type;
    fn get(*self) -> Self.Item;
}
struct Data { n: i32 }
impl Source for Data {
    assoc Item: Type = Self.Item;
    fn get(*self) -> i32 { self.n.* }
}
fn fetch(p: *A) -> A.Item
where A :- Source
{ p.get() }
fn main() -> i32 { let d = Data { n: 42 } fetch(d.ref) }
"#;
    let report = check_source("used_cycle", used);
    assert!(
        report
            .diagnostics
            .join("\n")
            .contains("cyclic associated type"),
        "{:?}",
        report.diagnostics
    );

    for equation in ["Self.Item", "Self.Other"] {
        let src = format!(
            r#"
trait Source {{ assoc Item: Type; assoc Other: Type; }}
struct Data {{}}
impl Source for Data {{
    assoc Item: Type = {equation};
    assoc Other: Type = ?Self.Item;
}}
fn main() -> i32 = 0;
"#
        );
        let report = check_source("assoc_cycle", &src);
        assert!(
            report
                .diagnostics
                .join("\n")
                .contains("cyclic associated type"),
            "{:?}",
            report.diagnostics
        );
    }
}

#[test]
fn associated_defaults_follow_the_selected_implementation() {
    let src = r#"
trait Source {
    assoc Item: Type = i32;
    fn get(*self) -> Self.Item;
}
struct Data { n: i32 }
impl Source for Data {
    fn get(*self) -> i32 { self.n.* }
}
fn fetch(p: *A) -> A.Item
where A :- Source
{ p.get() }
fn main() -> i32 { let d = Data { n: 42 } fetch(d.ref) }
"#;
    assert_eq!(
        build_and_run_exit_code("default_type", src, OptimizationLevel::O0),
        42
    );
    let overridden = src.replace("Type = i32", "Type = bool").replace(
        "impl Source for Data {",
        "impl Source for Data { assoc Item: Type = i32;",
    );
    assert_eq!(
        build_and_run_exit_code("override_type", &overridden, OptimizationLevel::O0),
        42
    );
}

#[test]
fn runtime_requires_compares_cast_values_and_targets() {
    let src = r#"
trait Reader {
    fn read(*self, n: u32, other: u32)
    where
        requires n.as(u64) > other.as(u64);
}
struct Input {}
impl Reader for Input {
    fn read(*self, count: u32, limit: u32)
    where
        requires count.as(u64) > limit.as(u64),
    {}
}
"#;
    let ok = check_source("repeat_cast", src);
    assert_eq!(ok.error_count, 0, "{:?}", ok.diagnostics);

    for (case, condition) in [
        ("cast_target", "count.as(u16) > limit.as(u16)"),
        ("cast_value", "limit.as(u64) > count.as(u64)"),
        (
            "opaque_cast_value",
            "(if count > limit { limit } else { count }).as(u64) > limit.as(u64)",
        ),
    ] {
        let report = check_source(
            case,
            &src.replace("count.as(u64) > limit.as(u64)", condition),
        );
        assert!(
            report.error_count > 0
                && report
                    .diagnostics
                    .join("\n")
                    .contains("stricter `requires` precondition"),
            "{case}: {:?}",
            report.diagnostics
        );
    }
}

#[test]
fn runtime_requires_matches_method_clause_parameters_by_position() {
    let src = r#"
trait Checker {
    fn check(*self, n: usize)
    where
        A: usize,
        B: usize,
        requires n > A;
}
struct Input {}
impl Checker for Input {
    fn check(*self, count: usize)
    where
        First: usize,
        Second: usize,
        requires count > First,
    {}
}
"#;
    let positive = check_source("renamed_clause", src);
    assert_eq!(positive.error_count, 0, "{:?}", positive.diagnostics);
    let swapped = check_source(
        "swapped_clause",
        &src.replace("count > First", "count > Second"),
    );
    assert!(
        swapped.error_count > 0
            && swapped
                .diagnostics
                .join("\n")
                .contains("stricter `requires` precondition"),
        "{:?}",
        swapped.diagnostics
    );
}

#[test]
fn runtime_requires_repeats_a_projected_trait_view() {
    let src = r#"
use builtin.fmt.ByteWriter;
trait Source {
    fn emit(*self, out: *W)
    where
        W :- ByteWriter,
        requires separated(self, W.as(ByteWriter).spare_view(out)),
        requires separated(self.*'reach, W.as(ByteWriter).spare_view(out)),
        requires separated(self, out);
}
struct Input {}
impl Source for Input {
    fn emit(*self, out: *W)
    where
        W :- ByteWriter,
        requires separated(self, W.as(ByteWriter).spare_view(out)),
        requires separated(self.*'reach, W.as(ByteWriter).spare_view(out)),
        requires separated(self, out),
    {}
}
"#;
    let report = check_source("repeat_writer_projection", src);
    assert_eq!(report.error_count, 0, "{:?}", report.diagnostics);
}

#[test]
fn signature_projection_requires_a_unique_member() {
    let src = r#"
trait Source { assoc Item: Type; }
trait Other { assoc Item: Type; }
fn pass(x: *T.Item) -> &x *T.Item where T :- Source { x }
"#;
    for (case, source, msg) in [
        ("valid", src.to_owned(), ""),
        (
            "missing",
            src.replace("T.Item", "T.Missing"),
            "no trait bound supplies associated member",
        ),
        (
            "ambiguous",
            src.replace("T :- Source", "T :- Source + Other"),
            "ambiguous associated member",
        ),
    ] {
        let report = check_source(case, &source);
        assert_eq!(
            report.error_count == 0,
            msg.is_empty(),
            "{:?}",
            report.diagnostics
        );
        assert!(
            report.diagnostics.join("\n").contains(msg),
            "{:?}",
            report.diagnostics
        );
    }
}

#[test]
fn projected_receiver_requires_a_stable_source() {
    let src = r#"
trait Source {
    assoc Item: Type;
    fn get(self) -> Self.Item;
}
trait Read { fn read(self) -> i32; }
struct Entry { n: i32 }
impl Read for Entry { fn read(self) -> i32 { self.n } }
impl Entry { fn read(self) -> i32 { 1 } }
struct Data { value: Entry }
impl Source for Data {
    assoc Item: Type = Entry;
    fn get(self) -> Entry { self.value }
}
fn fetch(p: A) -> i32
where A :- Source, requires A.Item :- Read
{ p.get().read() }
fn main() -> i32 { fetch(Data { value: Entry { n: 42 } }) }
"#;
    let report = check_source(
        "missing_projected_bound",
        &src.replace(", requires A.Item :- Read", ""),
    );
    assert!(
        report.diagnostics.join("\n").contains("no field `read`"),
        "{:?}",
        report.diagnostics
    );
    assert_eq!(
        build_and_run_exit_code("projected_bound", src, OptimizationLevel::O0),
        42
    );
}

#[test]
fn trait_type_calls_rebind_the_member_but_preserve_its_arguments() {
    let src = r#"
trait Converter {
    pure comptime fn Domain(name: str) -> Type;
    comptime fn keep(name: str, other: str, x: Domain(name)) -> Domain(name);
}
struct Engine {}
impl Converter for Engine {
    pure comptime fn Domain(name: str) -> Type { if name == "u" { i32 } else { bool } }
    comptime fn keep(name: str, other: str, x: Domain(name)) -> Domain(name) { x }
}
fn main() -> i32 { 42 }
"#;
    let report = check_source("trait_method_family", src);
    assert_eq!(report.error_count, 0, "{:?}", report.diagnostics);

    let bad = src.replace(
        "x: Domain(name)) -> Domain(name) { x }",
        "x: Domain(other)) -> Domain(other) { x }",
    );
    let report = check_source("trait_method_family_wrong_argument", &bad);
    let diagnostics = report.diagnostics.join("\n");
    assert!(diagnostics.contains("incompatible type"), "{diagnostics}");
    assert!(
        diagnostics.contains("return type of method"),
        "{diagnostics}"
    );
}

#[test]
fn closure_qualifier_checks_parameter_domain() {
    let src = r#"
fn add(x: i32) -> i32 { x + 1 }
fn apply(f: %c fn(i32) -> i32, x: i32) -> i32
where c: Type.vars.Closure
{ f(x) }
fn main() -> i32 { apply(add, 41) }
"#;
    let valid = check_source("closure_domain", src);
    assert_eq!(valid.error_count, 0, "{:?}", valid.diagnostics);
    for domain in ["Type", "bool", "usize"] {
        let bad = check_source(
            "bad_closure_domain",
            &src.replace("Type.vars.Closure", domain),
        );
        assert!(
            bad.diagnostics
                .join("\n")
                .contains("expected a closure environment parameter"),
            "{:?}",
            bad.diagnostics
        );
    }
}

#[test]
fn staged_clause_groups_bind_before_signature_evaluation() {
    let src = r#"
pure comptime fn Choose(t: Type) -> Type where V: Type { V }
pure comptime fn Default() -> Type where .V: Type = i32 { V }
fn read(x: Choose<i32>(bool)) -> Default() { x }
fn main() -> i32 { read(42) }
"#;
    assert_eq!(
        build_and_run_exit_code("staged_groups", src, OptimizationLevel::O0),
        42
    );
    for bad in [
        "Choose<i32>()",
        "Choose<i32>(1)",
        "Choose<.Missing = i32>(bool)",
    ] {
        let report = check_source("bad_group", &src.replace("Choose<i32>(bool)", bad));
        assert!(report.error_count > 0, "{bad}");
    }
    let report = check_source(
        "bad_bound",
        r#"
trait Flag {}
struct A {}
pure comptime fn Choose() -> Type where V :- Flag { i32 }
fn read(x: Choose<A>()) -> i32 { x }
fn main() -> i32 { read(42) }
"#,
    );
    assert!(report.error_count > 0);
}

#[test]
fn associated_comptime_calls_bind_the_selected_recipe() {
    let source = r#"
trait Mapper {
    assoc Output: pure comptime fn(Symbol) -> Type;
}
struct Number {}
struct Flag {}
pure comptime fn Choose(key: Symbol) -> Type where V: Type { V }
impl Mapper for Number {
    assoc Output: pure comptime fn(Symbol) -> Type = Choose<i32>;
}
impl Mapper for Flag {
    assoc Output: pure comptime fn(Symbol) -> Type = Choose<bool>;
}
fn read(x: Number.Output(.value)) -> i32 { x }
fn flag(x: Flag.Output(.value)) -> bool { x }
fn main() -> i32 { if flag(true) { read(42) } else { 0 } }
"#;
    assert_eq!(
        build_and_run_exit_code("assoc_function", source, OptimizationLevel::O0),
        42
    );
    for bad in [
        "Number.Output()",
        "Number.Output(.x, .y)",
        "Flag.Output(.x)",
    ] {
        let report = check_source("wrong_assoc", &source.replace("Number.Output(.value)", bad));
        assert!(report.error_count > 0, "{bad}");
    }
}

#[cfg(target_os = "linux")]
#[test]
fn required_comptime_inputs_forward_through_unix_write() {
    let src = r#"
fn main() -> i32 {
    let written = std.os.unix.write<"abc">(1, 1u64)! { _ => return 1, }
    written.as(i32)
}
"#;
    assert_eq!(
        build_and_run_exit_code("text_forward", src, OptimizationLevel::O0),
        2
    );
}
