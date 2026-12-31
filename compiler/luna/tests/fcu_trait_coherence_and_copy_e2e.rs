//! End-to-end regression suite for:
//! - Independent implementation selection, contextual member lookup, stage
//!   checking and the prohibition of closure subjects in user impls.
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
fn overlap_is_checked_within_each_trait_definition() {
    let overlap_src = r#"
trait Dual {
    fn rt(*self) -> i32;
}

struct Pair where A, B { a: A, b: B }
struct TagA {}
struct TagB {}

impl Dual for Pair<TagA, T> where T
{
    fn rt(*self) -> i32 { 1i32 }
}

impl Dual for Pair<U, TagB> where U
{
    fn rt(*self) -> i32 { 2i32 }
}

fn main() -> i32 { 0i32 }
"#;
    let rep = check_source("0025_c25a_overlap", overlap_src);
    assert!(
        rep.error_count > 0,
        "C25-A same-definition equal-precision overlap must be rejected"
    );
    let combined = rep.diagnostics.join("\n");
    assert!(
        combined.contains("2601") || combined.contains("COHERENCE_OVERLAP"),
        "C25-A expected coherence overlap diagnostic, got:\n{combined}"
    );

    // Two independent definitions may specialize the same receiver.
    let complementary_ok = r#"
trait Dual {
    fn code(*self) -> i32;
}
comptime trait Describe {
    comptime fn code(self) -> i32;
}

struct DeviceTag { number: i32 }

impl Dual for T where T {
    fn code(*self) -> i32 { 1i32 }
}

comptime impl Describe for T where T {
    comptime fn code(self) -> i32 { 10i32 }
}

impl Dual for DeviceTag {
    fn code(*self) -> i32 { self.number.* }
}

comptime impl Describe for DeviceTag {
    comptime fn code(self) -> i32 { self.number }
}

const C: i32 = comptime { (DeviceTag { number: 42i32 }).code() };
fn main() -> i32 {
    let d = DeviceTag { number: 7i32 };
    d.code() + C
}
"#;
    let rep_ok = check_source("0025_c25a_complementary_ok", complementary_ok);
    assert_eq!(
        rep_ok.error_count,
        0,
        "independent impls must pass, got:\n{}",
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
fn trait_kind_is_independent_of_specialization_and_execution_stage() {
    let source = r#"
trait Printed { fn code(self) -> i32; }
comptime trait Describe { comptime fn code(self) -> i32; }
comptime trait Stamp { fn stamp(self) -> i32; }
trait Measure { comptime fn count(self) -> i32; }

struct Tag {}
impl Printed for T where T {
    fn code(self) -> i32 { 1i32 }
}
impl Printed for Tag { fn code(self) -> i32 { 2i32 } }
comptime impl Describe for T where T {
    comptime fn code(self) -> i32 { 10i32 }
}
comptime impl Stamp for Tag { fn stamp(self) -> i32 { 3i32 } }
impl Measure for Tag { comptime fn count(self) -> i32 { 4i32 } }

const C: i32 = comptime { (Tag {}).code() + (Tag {}).count() };
fn main() -> i32 { (Tag {}).code() + (Tag {}).stamp() + C }
"#;
    assert_eq!(
        build_and_run_exit_code("independent_traits", source, OptimizationLevel::O0),
        19
    );
}

#[test]
fn comptime_map_dispatches_defaulted_equality_for_distinct_keys() {
    let source = r#"
use std.ffi.c;

comptime fn lookup() -> i32 {
    var m = meta.Map<Symbol, i32>.empty();
    let _ = m.insert(.alpha, 7i32);
    let _ = m.insert(.beta, 13i32);
    let _ = m.insert(.alpha, 23i32);
    m.get(.alpha) match {
        v? => v,
        null => 0i32,
    }
}

const Answer: i32 = lookup();
const Api: Type = c.DynamicLink {
    alpha: fn(i32) -> i32,
    beta: fn(i32) -> i32,
} match {
    t! => t,
    error _ => c.void,
};

fn main() -> i32 {
    if Type.size_of(Api) == 0usize { return 1i32; }
    Answer
}
"#;
    assert_eq!(
        build_and_run_exit_code("comptime_map_witness", source, OptimizationLevel::O0),
        23
    );
}

#[test]
fn independent_traits_reject_wrong_kind_ambiguous_source_and_stage() {
    for (label, source) in [
        (
            "wrong_impl",
            "trait A {} struct S {} comptime impl A for S {}",
        ),
        (
            "wrong_derive",
            "trait A {} struct S {} comptime derive A for S;",
        ),
        (
            "wrong_member",
            "trait A { fn f(self); } struct S {} impl A for S { comptime fn f(self) {} }",
        ),
        (
            "ambiguous",
            r#"
            trait A { fn f(self) -> i32; }
            trait B { fn f(self) -> i32; }
            struct S {}
            impl A for S { fn f(self) -> i32 { 1i32 } }
            impl B for S { fn f(self) -> i32 { 2i32 } }
            fn test_member() -> i32 { (S {}).f() }
        "#,
        ),
    ] {
        let rep = check_source(label, &format!("{source}\nfn main() -> i32 {{ 0i32 }}"));
        assert!(rep.error_count > 0, "{label} unexpectedly accepted");
    }
}

#[test]
fn comptime_trait_requires_comptime_impl_and_derive() {
    let bad_impl = r#"
comptime trait OnlyCt {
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
        "C25-C ordinary `impl` for `comptime trait` must be rejected"
    );

    let bad_derive = r#"
comptime trait OnlyCt {
    comptime fn val(self) -> i32 { 1i32 }
}

struct S { x: i32 }

derive OnlyCt for S;

fn main() -> i32 { 0i32 }
"#;
    let rep_bad_d = check_source("0025_c25c_bad_derive", bad_derive);
    assert!(
        rep_bad_d.error_count > 0,
        "C25-C ordinary `derive` for `comptime trait` must be rejected"
    );

    let good_impl = r#"
comptime trait OnlyCt {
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
fn default_method_defers_comptime_associated_calls_until_self_is_known() {
    let src = r#"
struct Descriptor { code: i32 }
trait Describe {
    pure comptime fn describe() -> Descriptor;
    fn read() -> i32 {
        let local = Self.describe();
        local.code
    }
}

struct First {}
struct Second {}
impl Describe for First {
    pure comptime fn describe() -> Descriptor { Descriptor { code: 11i32 } }
}
impl Describe for Second {
    pure comptime fn describe() -> Descriptor { Descriptor { code: 31i32 } }
}
impl First {
    pure comptime fn describe() -> Descriptor { Descriptor { code: 1i32 } }
}

fn main() -> i32 { First.read() + Second.read() }
"#;
    assert_eq!(
        build_and_run_exit_code("deferred_associated_call", src, OptimizationLevel::O0),
        42
    );
}

#[test]
fn open_trait_witness_does_not_make_runtime_inputs_comptime() {
    let src = r#"
trait Describe {
    pure comptime fn describe(n: i32) -> i32;
    fn read(n: i32) -> i32 { Self.describe(n) }
}
fn main() -> i32 { 0i32 }
"#;
    let report = check_source("open_witness_runtime_input", src);
    assert!(
        report.error_count > 0,
        "runtime input accepted by comptime method"
    );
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

fn trait_diamond(depth: usize, missing_first: Option<bool>) -> String {
    use std::fmt::Write;
    let mut src = String::from("struct Leaf {}\ntrait Missing {}\n");
    for level in 0..=depth {
        for side in ["Left", "Right"] {
            if level == depth && side == "Right" {
                break;
            }
            let name = format!("{side}{level}");
            if level == 0 {
                writeln!(src, "trait {name} {{}}\nimpl {name} for Leaf {{}}").unwrap();
                continue;
            }
            let prev = level - 1;
            let mut bounds = format!("Left{prev} + Right{prev}");
            if level == depth {
                match missing_first {
                    Some(true) => bounds.insert_str(0, "Missing + "),
                    Some(false) => bounds.push_str(" + Missing"),
                    None => {}
                }
                writeln!(src, "trait {name} {{ fn read(self) -> i32; }}").unwrap();
                writeln!(
                    src,
                    "impl {name} for T where T :- {bounds} {{ fn read(self) -> i32 {{ 7 }} }}"
                )
                .unwrap();
            } else {
                writeln!(
                    src,
                    "trait {name} {{}}\nimpl {name} for T where T :- {bounds} {{}}"
                )
                .unwrap();
            }
        }
    }
    src
}

#[test]
fn mandatory_trait_bounds_survive_unused_dictionaries_and_permutations() {
    for first in [true, false] {
        let mut src = trait_diamond(14, Some(first));
        src.push_str("fn require_leaf() -> i32 where T :- Left14 { 7 }\n");
        src.push_str("pub fn main() -> i32 { require_leaf<Leaf>() }");
        let rep = check_source("missing_diamond_premise", &src);
        let msg = rep.diagnostics.join("\n");
        assert!(rep.error_count > 0 && msg.contains("Left14"), "{msg}");
    }
}

#[test]
fn mandatory_trait_bound_reports_depth_limit_even_without_a_method_call() {
    use std::fmt::Write;
    let mut src = String::from("struct Leaf {}\ntrait Link0 {}\nimpl Link0 for Leaf {}\n");
    for i in 1..=132 {
        writeln!(
            src,
            "trait Link{i} {{}}\nimpl Link{i} for T where T :- Link{} {{}}",
            i - 1
        )
        .unwrap();
    }
    src.push_str(
        "fn need() -> i32 where T :- Link132 { 7 }\npub fn main() -> i32 { need<Leaf>() }",
    );
    let rep = check_source("trait_depth_limit", &src);
    let msg = rep.diagnostics.join("\n");
    assert!(
        rep.error_count > 0
            && msg.contains("trait resolution budget exhausted")
            && msg.contains("Link132"),
        "{msg}"
    );
}

#[test]
fn generic_dispatch_keeps_interface_and_method_inputs_separate() {
    let src = r#"
struct Leaf {}
trait Read where Key { fn read(self, key: Key, fallback: V) -> V where V; }
impl Read<u32> for Leaf {
    fn read(self, key: u32, fallback: V) -> V where V { fallback }
}
fn call(x: T) -> i32 where T :- Read<u32> { x.as(Read<u32>).read(1u32, 7i32) }
pub fn main() -> i32 { call(Leaf {}) }
"#;
    assert_eq!(
        build_and_run_exit_code("trait_dispatch_args", src, OptimizationLevel::O0),
        7
    );
}

#[test]
fn diamond_evidence_reaches_direct_and_generic_dispatch() {
    let mut src = trait_diamond(24, None);
    src.push_str(
        r#"
fn call(x: T) -> i32 where T :- Left24 { x.as(Left24).read() }
pub fn main() -> i32 { call(Leaf {}) + Leaf {}.as(Left24).read() }
"#,
    );
    assert_eq!(
        build_and_run_exit_code("shared_trait_proofs", &src, OptimizationLevel::O0),
        14
    );
}

#[test]
fn local_impl_evidence_transports_across_generic_call_boundary() {
    let src = r#"
struct Token {}
trait Mark { fn mark(self) -> i32; }
fn invoke(x: T) -> i32 where T :- Mark { x.as(Mark).mark() }
pub fn main() -> i32 {
    comptime { impl Mark for Token { fn mark(self) -> i32 = 17i32; } }
    invoke(Token {})
}
"#;
    assert_eq!(
        build_and_run_exit_code("local_impl_generic_transport", src, OptimizationLevel::O0),
        17
    );
}

#[test]
fn pure_cyclic_trait_obligation_is_rejected_and_never_self_proves() {
    let src = r#"
struct Leaf {}
trait CycA { fn val(self) -> i32; }
trait CycB {}
impl CycA for Leaf where requires Leaf :- CycB { fn val(self) -> i32 { 1i32 } }
impl CycB for Leaf where requires Leaf :- CycA {}
fn call(x: T) -> i32 where T :- CycA { x.as(CycA).val() }
pub fn main() -> i32 { call(Leaf {}) }
"#;
    let rep = check_source("pure_cyclic_trait", src);
    let msg = rep.diagnostics.join("\n");
    assert!(
        rep.error_count > 0 && msg.contains("cyclic trait obligation"),
        "expected cyclic trait obligation diagnostic, got:\n{msg}"
    );
}

#[test]
fn positive_recursion_with_exit_resolves_and_runs_end_to_end() {
    let src = r#"
struct Leaf {}
trait Base {}
trait RecA { fn val(self) -> i32; }
trait RecB { fn val(self) -> i32; }
trait Top { fn val(self) -> i32; }
impl Base for Leaf {}
impl RecA for T where T :- RecB { fn val(self) -> i32 { 10i32 } }
impl RecA for Leaf where requires Leaf :- Base { fn val(self) -> i32 { 3i32 } }
impl RecB for Leaf where requires Leaf :- RecA { fn val(self) -> i32 { 4i32 } }
impl Top for Leaf where requires Leaf :- RecA, requires Leaf :- RecB {
    fn val(self) -> i32 { Leaf {}.as(RecA).val() + self.as(RecB).val() }
}
fn call(x: T) -> i32 where T :- Top { x.as(Top).val() }
pub fn main() -> i32 { call(Leaf {}) }
"#;
    assert_eq!(
        build_and_run_exit_code("positive_recursion_exit", src, OptimizationLevel::O0),
        7
    );
}
