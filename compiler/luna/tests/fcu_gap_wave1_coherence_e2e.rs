//! End-to-end regression tests for Wave 1B (`elab-coherence`):
//! - `SND-02-01` / `DIV-02-02`: Unified impl coherence via `fcu_tyres::coherence` (ordered local
//!   identity orphan rules, blanket inherent impl prohibition `impl T where T`, closure-body impl
//!   prohibition, overlap checking, and `dyn Trait` object-safety dispatch validation).
//! - `GAP-02-22` / `DIV-02-03`: Exhaustive runtime-dependent hole preservation across function
//!   types, closures, and contextual `dyn Trait`, plus call-site trait bound discharge on local
//!   runtime-dependent types (`TermData::Hole { sort: Sort::Runtime }`).
//! - `SND-02-03`: Generic `.as(...)` cast soundness (rejecting unconstrained open-type casts at
//!   definition time while preserving reflexive, newtype, pointer-in-unsafe, PTC-proven, and
//!   symbolic `inline when` casts).
//! - `SND-02-04`: Sealing `TermId::ANY_TYPE` leak points (`var x: Any` pointer forgery, `dyn u32`,
//!   non-indexable concrete indexing).

mod common;

use common::shared_cache_dir;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use fcu_iir::{LtoMode, OptimizationLevel};
use luna::fcu_driver::{FcuBuildOptions, FcuCheckReport, build_path_fcu, check_path_fcu};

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
        let root =
            std::env::temp_dir().join(format!("luna_fcu_w1b_{tag}_{}_{id}", std::process::id()));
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

fn check_entry(entry: &Path) -> Result<FcuCheckReport, String> {
    check_path_fcu(entry, &sysroot_dir(), shared_cache_dir(), 2)
}

fn assert_check_ok(tag: &str, source: &str) {
    let case = TempCase::new(tag);
    let entry = case.write("main.fl", source);
    let report = check_entry(&entry).unwrap_or_else(|e| {
        panic!("[{tag}] expected clean check, got Err:\n{e}\n--- source ---\n{source}")
    });
    assert_eq!(
        report.error_count,
        0,
        "[{tag}] expected 0 errors, got {}:\n{}\n--- source ---\n{source}",
        report.error_count,
        report.diagnostics.join("\n")
    );
}

fn assert_check_rejects(tag: &str, source: &str, expected_any: &[&str]) {
    let case = TempCase::new(tag);
    let entry = case.write("main.fl", source);
    let err = match check_entry(&entry) {
        Err(e) => e,
        Ok(report) => {
            assert!(
                report.error_count > 0,
                "[{tag}] expected rejection, but check succeeded with 0 errors!\n--- source ---\n{source}"
            );
            report.diagnostics.join("\n")
        }
    };
    for forbidden in ["TermId(", "DeclId(", "Primitive(", "Rigid {"] {
        assert!(
            !err.contains(forbidden),
            "[{tag}] diagnostic leaked internal representation `{forbidden}`:\n{err}"
        );
    }
    if !expected_any.is_empty() {
        let lower = err.to_ascii_lowercase();
        assert!(
            expected_any
                .iter()
                .any(|needle| lower.contains(&needle.to_ascii_lowercase())),
            "[{tag}] rejection did not match any of {expected_any:?}:\n{err}"
        );
    }
}

fn make_two_package_case(tag: &str, base_lib: &str, app_main: &str) -> (TempCase, PathBuf) {
    let case = TempCase::new(tag);
    case.write(
        "base/package.fl",
        r#"pub const PACKAGE = {
    namespace: "test.coherence",
    name: "base",
    version: "0.1.0",
    entry: "src/lib.fl",
    implicit_prelude: false,
    dependencies: {
        std: {
            namespace: "lang.flurry",
        },
    },
}
"#,
    );
    case.write("base/src/lib.fl", base_lib);
    case.write(
        "app/package.fl",
        r#"pub const PACKAGE = {
    namespace: "test.coherence",
    name: "app",
    version: "0.1.0",
    entry: "src/main.fl",
    implicit_prelude: false,
    dependencies: {
        std: {
            namespace: "lang.flurry",
        },
        base: {
            namespace: "test.coherence",
            version: "^0.1.0",
            path: "../base",
        },
    },
}
"#,
    );
    case.write("app/src/main.fl", app_main);
    let app_dir = case.root.join("app");
    (case, app_dir)
}

fn assert_two_package_ok(tag: &str, base_lib: &str, app_main: &str) {
    let (_case, app_dir) = make_two_package_case(tag, base_lib, app_main);
    let report = check_entry(&app_dir)
        .unwrap_or_else(|e| panic!("[{tag}] expected two-package check OK, got Err:\n{e}"));
    assert_eq!(
        report.error_count,
        0,
        "[{tag}] expected 0 errors, got {}:\n{}",
        report.error_count,
        report.diagnostics.join("\n")
    );
}

fn assert_two_package_rejects(tag: &str, base_lib: &str, app_main: &str, expected_any: &[&str]) {
    let (_case, app_dir) = make_two_package_case(tag, base_lib, app_main);
    let err = match check_entry(&app_dir) {
        Err(e) => e,
        Ok(report) => {
            assert!(
                report.error_count > 0,
                "[{tag}] expected two-package rejection, but succeeded with 0 errors!"
            );
            report.diagnostics.join("\n")
        }
    };
    if !expected_any.is_empty() {
        let lower = err.to_ascii_lowercase();
        assert!(
            expected_any
                .iter()
                .any(|needle| lower.contains(&needle.to_ascii_lowercase())),
            "[{tag}] rejection did not match any of {expected_any:?}:\n{err}"
        );
    }
}

fn build_and_run_zero(tag: &str, source: &str) {
    let case = TempCase::new(tag);
    let entry = case.write("main.fl", source);
    let bin = case.root.join("app_bin");
    let opts = FcuBuildOptions {
        opt_level: OptimizationLevel::O0,
        lto_mode: LtoMode::None,
        jobs: 2,
        ..FcuBuildOptions::default()
    };
    let _report = build_path_fcu(&entry, &sysroot_dir(), shared_cache_dir(), &bin, opts)
        .unwrap_or_else(|e| panic!("[{tag}] build failed:\n{e}\n--- source ---\n{source}"));
    let out = Command::new(&bin)
        .output()
        .unwrap_or_else(|e| panic!("[{tag}] exec failed: {e}"));
    assert_eq!(
        out.status.code(),
        Some(0),
        "[{tag}] expected exit code 0, got {:?}\nstdout: {}\nstderr: {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

// =============================================================================
// 1. SND-02-01 / DIV-02-02: Coherence, Orphan Rules, Blanket Inherent, Closure
// =============================================================================

#[test]
fn snd_02_01_blanket_inherent_and_closure_impls_rejected() {
    // Blanket inherent impl `impl T where T` MUST be rejected in user packages.
    assert_check_rejects(
        "blanket_inherent_impl",
        r#"
impl T
where T
{
    fn bad(self) {}
}
pub fn main() -> i32 { 0i32 }
"#,
        &["orphan", "inherent", "unconstrained"],
    );

    // User inherent impl on `typealias` over builtin `u32` MUST be rejected (alias expands!).
    assert_check_rejects(
        "inherent_typealias_builtin",
        r#"
typealias LocalAlias = u32;
impl LocalAlias {
    fn bad(self) -> u32 { self }
}
pub fn main() -> i32 { 0i32 }
"#,
        &["orphan", "inherent", "builtin", "foreign"],
    );

    // User inherent impl on `newtype` over `u32` MUST be accepted (newtype creates local identity).
    assert_check_ok(
        "inherent_newtype_local",
        r#"
newtype LocalWord = u32;
impl LocalWord {
    pub fn raw(self) -> u32 { self.as(u32) }
}
pub fn main() -> i32 {
    let w = 7u32.as(LocalWord);
    if w.raw() == 7u32 { 0i32 } else { 1i32 }
}
"#,
    );

    // Closure-body trait impl MUST be rejected (even for a local trait!).
    assert_check_rejects(
        "closure_subject_trait_impl",
        r#"
trait Tag {
    fn tag(*self) -> i32;
}
impl Tag for %{ x: i32 } fn() -> i32 {
    fn tag(*self) -> i32 { 1i32 }
}
pub fn main() -> i32 { 0i32 }
"#,
        &["closure"],
    );

    // Closure-body inherent impl MUST be rejected.
    assert_check_rejects(
        "closure_subject_inherent_impl",
        r#"
impl %{ x: i32 } fn() -> i32 {
    fn bad(*self) -> i32 { 1i32 }
}
pub fn main() -> i32 { 0i32 }
"#,
        &["closure"],
    );

    // Named `impl:name` on a closure subject MUST also be rejected in user packages.
    assert_check_rejects(
        "closure_subject_named_impl",
        r#"
trait Tag {
    fn tag(*self) -> i32;
}
impl:bad_clos Tag for %{ x: i32 } fn() -> i32 {
    fn tag(*self) -> i32 { 1i32 }
}
pub fn main() -> i32 { 0i32 }
"#,
        &["closure"],
    );
}

#[test]
fn snd_02_01_ordered_local_identity_and_overlap_coherence() {
    let base_lib = r#"
pub trait Label {
    fn label(*self) -> i32;
}

pub trait PairTrait
where R: Type
{
    fn tag(*self) -> i32;
}

pub struct Pair
where A, B
{
    pub first: A,
    pub second: B,
}
"#;

    // Positive: `Pair<LocalA, T>` hits local identity `LocalA` before open `T` -> ALLOWED.
    assert_two_package_ok(
        "ordered_local_first_ok",
        base_lib,
        r#"
use base.{Label, Pair};

struct LocalA {}

impl Label for Pair<LocalA, T>
where T
{
    fn label(*self) -> i32 { 10i32 }
}

pub fn main() -> i32 {
    let p = Pair<LocalA, i32> { first: LocalA {}, second: 1i32 };
    if p.label() == 10i32 { 0i32 } else { 1i32 }
}
"#,
    );

    // Negative: `Pair<U, LocalB>` encounters uncovered `U` before `LocalB` -> REJECTED.
    assert_two_package_rejects(
        "ordered_open_before_local_reject",
        base_lib,
        r#"
use base.{Label, Pair};

struct LocalB {}

impl Label for Pair<U, LocalB>
where U
{
    fn label(*self) -> i32 { 20i32 }
}

pub fn main() -> i32 { 0i32 }
"#,
        &["orphan", "uncovered type parameter", "precedes local"],
    );

    // Positive: concrete foreign subject `u32` + local trait arg `LocalArg` -> ALLOWED.
    assert_two_package_ok(
        "ordered_trait_arg_local_ok",
        base_lib,
        r#"
use base.PairTrait;

struct LocalArg {}

impl PairTrait<LocalArg> for u32 {
    fn tag(*self) -> i32 { 42i32 }
}

pub fn main() -> i32 { 0i32 }
"#,
    );

    // Negative: uncovered `U` in subject before local trait arg `LocalArg` -> REJECTED.
    assert_two_package_rejects(
        "ordered_open_subj_before_local_trait_arg_reject",
        base_lib,
        r#"
use base.PairTrait;

struct LocalArg {}

impl PairTrait<LocalArg> for U
where U
{
    fn tag(*self) -> i32 { 42i32 }
}

pub fn main() -> i32 { 0i32 }
"#,
        &["orphan", "uncovered type parameter", "precedes local"],
    );

    // Overlap: equal-precision `BoxPair<T, T>` vs `BoxPair<A, B>` MUST be rejected (`COHERENCE_OVERLAP`).
    assert_check_rejects(
        "overlap_equal_precision_pairs",
        r#"
trait Merge {
    fn code(*self) -> i32;
}
struct BoxPair where A, B { a: A, b: B }

impl Merge for BoxPair<T, T>
where T
{
    fn code(*self) -> i32 { 1i32 }
}

impl Merge for BoxPair<A, B>
where A, B
{
    fn code(*self) -> i32 { 2i32 }
}

pub fn main() -> i32 { 0i32 }
"#,
        &["coherence_overlap", "overlapping"],
    );

    // Legal Flurry specialization: `Wrap<i32>` (precision 2) vs `Wrap<T>` (precision 1) -> OK!
    build_and_run_zero(
        "ordered_specialization_ok",
        r#"
trait Score {
    fn score(*self) -> i32;
}
struct Wrap where T { val: T }

impl Score for Wrap<T>
where T
{
    fn score(*self) -> i32 { 1i32 }
}

impl Score for Wrap<i32> {
    fn score(*self) -> i32 { 42i32 }
}

pub fn main() -> i32 {
    let a = Wrap<i32> { val: 0i32 };
    let b = Wrap<bool> { val: true };
    if a.score() == 42i32 and b.score() == 1i32 { 0i32 } else { 1i32 }
}
"#,
    );
}

#[test]
fn snd_02_01_dyn_trait_object_safety_dispatch_validation() {
    // Non-receiver `*Self` parameter rejected via `fcu_tyres::validate_dyn_method_call`.
    assert_check_rejects(
        "dyn_non_receiver_self",
        r#"
trait Same {
    fn eq_self(*self, other: *Self) -> bool;
}
struct Item { v: i32 }
impl Same for Item {
    fn eq_self(*self, other: *Self) -> bool { self.v.* == other.v.* }
}
pub fn main() -> i32 {
    let a = Item { v: 1i32 };
    let b = Item { v: 1i32 };
    let da: dyn Same = a.ref.dyn(Same);
    let db: dyn Same = b.ref.dyn(Same);
    if da.eq_self(db) { 0i32 } else { 1i32 }
}
"#,
        &["E2268", "non-receiver parameter references `Self`"],
    );

    // Method-level generic clause parameter rejected on `dyn Trait`.
    assert_check_rejects(
        "dyn_generic_method",
        r#"
trait Gen {
    fn map(*self, x: T) -> i32 where T;
}
struct S {}
impl Gen for S {
    fn map(*self, _x: T) -> i32 where T { 1i32 }
}
pub fn main() -> i32 {
    let s = S {};
    let d: dyn Gen = s.ref.dyn(Gen);
    d.map(42i32)
}
"#,
        &["E2268", "cannot be dynamically dispatched"],
    );
}

// =============================================================================
// 2. SND-02-03: Generic `.as(...)` Cast Soundness
// =============================================================================

#[test]
fn snd_02_03_generic_as_cast_soundness() {
    // Unconstrained `T -> char` MUST be rejected at definition time.
    assert_check_rejects(
        "generic_cast_t_to_char",
        r#"
fn bad(x: T) -> char
where T
{
    x.as(char)
}
pub fn main() -> i32 { 0i32 }
"#,
        &["E2269", "invalid conversion"],
    );

    // Unconstrained `T -> MyStruct` MUST be rejected at definition time.
    assert_check_rejects(
        "generic_cast_t_to_struct",
        r#"
struct MyStruct { v: i32 }
fn bad(x: T) -> MyStruct
where T
{
    x.as(MyStruct)
}
pub fn main() -> i32 { 0i32 }
"#,
        &["E2269", "invalid conversion"],
    );

    // Unconstrained `i32 -> T` MUST be rejected at definition time.
    assert_check_rejects(
        "generic_cast_i32_to_t",
        r#"
fn bad(x: i32) -> T
where T
{
    x.as(T)
}
pub fn main() -> i32 { 0i32 }
"#,
        &["E2269", "invalid conversion"],
    );

    // Unconstrained `T -> u32` MUST be rejected at definition time.
    assert_check_rejects(
        "generic_cast_t_to_u32",
        r#"
fn bad(x: T) -> u32
where T
{
    x.as(u32)
}
pub fn main() -> i32 { 0i32 }
"#,
        &["E2269", "invalid conversion"],
    );

    // Mixed disjunction `'u8 or 'MyStruct` MUST STILL reject `v.as(u32)` because PTC cannot prove
    // `MyStruct` is numeric!
    assert_check_rejects(
        "generic_cast_mixed_or_pattern_rejected",
        r#"
struct MyStruct { v: i32 }
fn bad(v: T) -> u32
where T: Type
{
    inline if T is do {
        'u8 or 'MyStruct => v.as(u32),
        _ => 0u32,
    }
}
pub fn main() -> i32 { 0i32 }
"#,
        &["E2269", "invalid conversion"],
    );

    // Positive: reflexive `x.as(T)`, direct generic newtype `Boxed<T>.as(T)`, PTC-proven
    // disjunctive type-pattern `'u8 or 'u16 => v.as(u32)`, and `inline when` deferred cast
    // MUST all compile and run natively!
    build_and_run_zero(
        "generic_cast_valid_cases",
        r#"
newtype Boxed<T> = T;

fn refl(x: T) -> T
where T
{
    x.as(T)
}

fn unwrap_box(b: Boxed<T>) -> T
where T
{
    b.as(T)
}

fn wrap_box(x: T) -> Boxed<T>
where T
{
    x.as(Boxed<T>)
}

fn widen_small_uint(v: T) -> u32
where T: Type
{
    inline if T is do {
        'u8 or 'u16 => v.as(u32),
        _ => 0u32,
    }
}

fn zero_for(comptime T: Type) -> T {
    inline when {
        T == i32 => 0i32,
        else => 0u8.as(T),
    }
}

pub fn main() -> i32 {
    let a = refl(10i32);
    let b = unwrap_box(wrap_box(22i32));
    let w = widen_small_uint(10u8).as(i32);
    let z = zero_for(i32);
    if a + b + w + z == 42i32 { 0i32 } else { 1i32 }
}
"#,
    );
}

// =============================================================================
// 3. SND-02-04: `TermId::ANY_TYPE` Leak Point Sealing
// =============================================================================

#[test]
fn snd_02_04_any_type_leak_points_rejected() {
    // Mutable `var x: Any = 0x1000usize; let p: *i32 = x;` MUST NOT forge a pointer.
    assert_check_rejects(
        "var_any_pointer_forgery",
        r#"
pub fn main() -> i32 {
    var x: Any = 0x1000usize;
    let p: *i32 = x;
    p.*
}
"#,
        &["E2202"],
    );

    // `dyn u32` (non-trait after `dyn`) MUST be rejected instead of decaying to `Any`.
    assert_check_rejects(
        "dyn_non_trait_type",
        r#"
fn bad(x: dyn u32) -> i32 {
    x
}
pub fn main() -> i32 { 0i32 }
"#,
        &["expected a trait after `dyn`"],
    );

    // Indexing a concrete non-indexable primitive MUST be rejected instead of returning `Any`.
    assert_check_rejects(
        "index_non_indexable_primitive",
        r#"
pub fn main() -> i32 {
    let x: i32 = 42i32;
    let _y = x[0usize];
    0i32
}
"#,
        &["cannot index into value of type"],
    );
}

// =============================================================================
// 4. GAP-02-22 / #18: Runtime Holes in Fn/Closure/Dyn & Local-Hole Trait Bounds
// =============================================================================

#[test]
fn gap_02_22_runtime_holes_and_local_hole_trait_bound_discharge() {
    // Positive native test: runtime-dependent struct `Handle<s.ref>` flowing through a function
    // parameter and captured inside a closure preserves its carried runtime hole end-to-end.
    build_and_run_zero(
        "runtime_holes_fn_and_closure_ok",
        r#"
struct Storage {
    value: i32,
}

trait Reading {
    fn read(*self) -> i32;
}

struct Handle
where quote store: lift *Storage
{
    bias: i32,
}

impl Reading for Handle<store>
where quote store: lift *Storage
{
    fn read(*self) -> i32 {
        store.value.* + self.bias.*
    }
}

fn read_via_fn(h: *Handle<store>) -> i32
where quote store: lift *Storage
{
    h.read()
}

pub fn main() -> i32 {
    let s = Storage { value: 30i32 };
    let h = Handle<s.ref> { bias: 12i32 };
    let f_val = read_via_fn(h.ref);
    let get = || -> i32 { h.read() };
    if f_val == 42i32 and get() == 42i32 { 0i32 } else { 1i32 }
}
"#,
    );

    // Positive frontend check: runtime-dependent struct boxed into contextual `%c dyn Reading`
    // retains its runtime hole through `relay_reading` and `read_contextual`.
    assert_check_ok(
        "runtime_holes_contextual_dyn_ok",
        r#"
struct Storage {
    value: i32,
}

trait Reading {
    fn read(*self) -> i32;
}

struct Handle
where quote store: lift *Storage
{
    bias: i32,
}

impl Reading for Handle<store>
where quote store: lift *Storage
{
    fn read(*self) -> i32 {
        store.value.* + self.bias.*
    }
}

fn relay_reading(r: %c dyn Reading) -> %c dyn Reading
where c: Type.vars.Closure
{
    r
}

fn read_contextual(r: %c dyn Reading) -> i32
where c: Type.vars.Closure
{
    r.read()
}

pub fn main() -> i32 {
    let s = Storage { value: 30i32 };
    let h = Handle<s.ref> { bias: 12i32 };
    read_contextual(relay_reading(h.ref.dyn(Reading)))
}
"#,
    );

    // Negative: distinct runtime storage identities MUST NOT unify.
    assert_check_rejects(
        "runtime_hole_distinct_identity_reject",
        r#"
struct Storage {
    value: i32,
}

struct Handle
where quote store: lift *Storage
{
    bias: i32,
}

fn take_handle(h: Handle<s>) -> i32
where quote s: lift *Storage
{
    h.bias
}

pub fn main() -> i32 {
    let s1 = Storage { value: 1i32 };
    let s2 = Storage { value: 2i32 };
    let h1: Handle<s1.ref> = Handle<s1.ref> { bias: 1i32 };
    let h2: Handle<s2.ref> = h1;
    take_handle(h2)
}
"#,
        &["E2202", "mismatch", "identity"],
    );

    // Critical regression (#18 / SND-09-01): call-site trait bound discharge MUST check bounds
    // on concrete types instantiated with a LOCAL runtime-dependent hole (`local_alloc.ref`),
    // NOT silently skip because of `TermData::Hole { sort: Sort::Runtime }`!
    assert_check_rejects(
        "local_runtime_hole_unsatisfied_trait_bound_rejected",
        r#"
trait MarkerSend {}
trait MarkerSync {}

struct NonSyncAlloc {
    cap: usize,
}

struct SyncAlloc {
    cap: usize,
}

impl MarkerSync for SyncAlloc {}

struct AllocBox
where T, A: Type, quote alloc: lift *A
{
    val: T,
}

impl MarkerSend for i32 {}

impl MarkerSend for AllocBox<T, A, alloc>
where
    T :- MarkerSend,
    A: Type,
    requires A :- MarkerSync,
    quote alloc: lift *A,
{}

fn require_send(x: X) -> i32
where X :- MarkerSend
{
    let _ = x;
    0i32
}

pub fn main() -> i32 {
    let local_alloc = NonSyncAlloc { cap: 64usize };
    let b = AllocBox<i32, NonSyncAlloc, local_alloc.ref> { val: 7i32 };
    require_send(b)
}
"#,
        &["E2237", "trait bound not satisfied"],
    );

    // Positive control: local runtime-dependent hole with `SyncAlloc :- MarkerSync` MUST pass!
    build_and_run_zero(
        "local_runtime_hole_satisfied_trait_bound_ok",
        r#"
trait MarkerSend {}
trait MarkerSync {}

struct SyncAlloc {
    cap: usize,
}

impl MarkerSync for SyncAlloc {}

struct AllocBox
where T, A: Type, quote alloc: lift *A
{
    val: T,
}

impl MarkerSend for i32 {}

impl MarkerSend for AllocBox<T, A, alloc>
where
    T :- MarkerSend,
    A: Type,
    requires A :- MarkerSync,
    quote alloc: lift *A,
{}

fn require_send(x: X) -> i32
where X :- MarkerSend
{
    let _ = x;
    0i32
}

pub fn main() -> i32 {
    let local_alloc = SyncAlloc { cap: 64usize };
    let b = AllocBox<i32, SyncAlloc, local_alloc.ref> { val: 7i32 };
    require_send(b)
}
"#,
    );
}

#[test]
fn issue_0346_qualified_calls_require_receiver_evidence() {
    let defs = r#"
struct Record { n: i32, }
trait Read { fn read(self) -> i32 { 42i32 } }
trait Number { fn number() -> i32 { 42i32 } }
trait Label where T: Type { fn label(self) -> i32 { 1i32 } }
impl Label<i32> for Record {}
"#;
    for (tag, body) in [
        ("nominal", "x.as(Read).read()"),
        ("different_args", "x.as(Label<bool>).label()"),
        ("primitive", "1i32.as(Read).read()"),
        ("tuple", "(1i32, true).as(Read).read()"),
        ("associated", "Record.as(Number).number()"),
        ("primitive_associated", "i32.as(Number).number()"),
    ] {
        let src = format!("{defs} pub fn bad(x: Record) -> i32 {{ {body} }}");
        assert_check_rejects(tag, &src, &["E2237"]);
    }
}

#[test]
fn issue_0346_qualified_calls_accept_defaults_and_lexical_bounds() {
    build_and_run_zero(
        "qualified_evidence",
        r#"
struct Record { n: i32, }
trait Read { fn read(self) -> i32 { 20i32 } }
trait Number { fn number() -> i32 { 22i32 } }
impl Read for Record {}
impl Number for Record {}
fn total(x: T) -> i32
where T, requires T :- Read, requires T :- Number
{
    x.as(Read).read() + T.as(Number).number()
}
pub fn main() -> i32 {
    let x = Record { n: 1i32 };
    if total(x) == 42i32 { 0i32 } else { 1i32 }
}
"#,
    );
}

#[test]
fn issue_0354_trait_methods_require_the_promised_purity_tier() {
    for (required, implementation, actual) in [
        ("p1", "", "P0"),
        ("p2", "", "P0"),
        ("p3", "", "P0"),
        ("p4", "", "P0"),
        ("p5", "", "P0"),
        ("p5", "pure", "P4"),
        ("p5", "^attrs.purity.p4", "P4"),
        ("p3", "^attrs.purity.p2", "P2"),
    ] {
        let src = format!(
            r#"
trait Query {{
    ^attrs.purity.{required}
    fn read(*self) -> i32;
}}
struct Reader {{}}
impl Query for Reader {{
    {implementation}
    fn read(*self) -> i32 {{ 7 }}
}}
"#
        );
        let expected = format!("expected `{}`, found `{actual}`", required.to_uppercase());
        assert_check_rejects("insufficient_purity", &src, &[&expected]);
    }
}

#[test]
fn issue_0354_equal_and_stronger_purity_satisfy_the_interface() {
    assert_check_ok(
        "sufficient_purity",
        r#"
trait Query {
    fn ordinary(*self) -> i32;
    ^attrs.purity.p3
    fn stable(*self) -> i32;
    ^attrs.purity.p4
    fn value(*self) -> i32;
    ^attrs.purity.p5
    fn total(*self) -> i32;
    pure fn declared(*self) -> i32;
}
struct Reader {}
impl Query for Reader {
    fn ordinary(*self) -> i32 { 0 }
    pure fn stable(*self) -> i32 { 3 }
    pure fn value(*self) -> i32 { 4 }
    ^attrs.purity.p5
    fn total(*self) -> i32 { 5 }
    ^attrs.purity.p5
    fn declared(*self) -> i32 { 5 }
}
"#,
    );
}

#[test]
fn issue_0352_supertraits_require_evidence_for_every_instance() {
    for (tag, src) in [
        (
            "blanket",
            "trait Base {} trait Child :- Base {} impl Child for T where T {}",
        ),
        (
            "absent",
            "trait Base where U {} trait Child :- Base<U> where U {} struct A {} impl Child<i32> for A {}",
        ),
        (
            "different",
            "trait Base where U {} trait Child :- Base<U> where U {} struct A {} impl Base<bool> for A {} impl Child<i32> for A {}",
        ),
        (
            "unbounded",
            "trait Base {} trait Child :- Base {} struct Boxed where T { x: T } impl Base for Boxed<T> where T, requires T :- Base {} impl Child for Boxed<T> where T {}",
        ),
        (
            "conjunction",
            "trait First {} trait Base {} trait Child :- First + Base {} struct A {} impl First for A {} impl Child for A {}",
        ),
        (
            "cycle",
            "trait Base {} trait Child :- Base {} struct A {} impl Base for T where T, requires T :- Child {} impl Child for A {}",
        ),
        (
            "wrong_order",
            "trait Base where U, V {} trait Child :- Base<V, U> where U, V {} struct A {} impl Base<i32, bool> for A {} impl Child<i32, bool> for A {}",
        ),
    ] {
        assert_check_rejects(tag, src, &["required supertrait `Base`"]);
    }
}

#[test]
fn issue_0352_supertraits_use_lexical_and_specialized_evidence() {
    assert_check_ok(
        "nested_super_arguments",
        r#"
trait Base where U, V {}
trait Child :- Base<?V, U> where U, V {}
struct A {}
impl Base<?bool, i32> for A {}
impl Child<i32, bool> for A {}
"#,
    );
    assert_check_ok(
        "default_super_argument",
        r#"
trait Base where U {}
trait Child :- Base<U> where .U: Type = Self {}
struct A {}
impl Base<A> for A {}
impl Child for A {}
"#,
    );
    assert_check_ok(
        "super_arguments",
        r#"
trait Base where U {}
trait Child :- Base<U> where U {}
struct A {}
impl Base<i32> for A {}
impl Child<i32> for A {}
struct Boxed where T { x: T }
impl Base<U> for Boxed<T> where T, U, requires T :- Base<U> {}
impl Child<U> for Boxed<T> where T, U, requires T :- Child<U> {}
"#,
    );
    assert_check_ok(
        "super_blanket",
        r#"
trait Base {}
trait Child :- Base {}
impl Child for T where T, requires T :- Base {}
"#,
    );
}

#[test]
fn issue_0353_methods_check_function_types_and_universal_parameters() {
    for (tag, signature, implementation, diagnostic) in [
        (
            "callback_result",
            "fn value(*self) -> fn() -> i32;",
            "fn value(*self) -> i32 { 1 }",
            "return type of method",
        ),
        (
            "callback_input",
            "fn value(*self, f: fn() -> i32) -> i32;",
            "fn value(*self, f: i32) -> i32 { f }",
            "parameter 2 of method",
        ),
        (
            "generic_result",
            "fn value(self) -> i32;",
            "fn value(self) -> T { self.item }",
            "return type of method",
        ),
        (
            "generic_input",
            "fn value(self, f: i32) -> i32;",
            "fn value(self, f: T) -> i32 { 1 }",
            "parameter 2 of method",
        ),
        (
            "phase",
            "fn value(self, n: i32) -> i32;",
            "fn value(self, comptime n: i32) -> i32 { n }",
            "incompatible evaluation phase",
        ),
        (
            "arity",
            "fn value(self) -> i32;",
            "fn value(self) -> i32 where X { 0 }",
            "incompatible generic parameters",
        ),
        (
            "nested",
            "fn value(self) -> ?i32;",
            "fn value(self) -> ?T { null }",
            "return type of method",
        ),
        (
            "domain",
            "fn value(self) -> i32 where N: i32;",
            "fn value(self) -> i32 where N: bool { 0 }",
            "incompatible generic parameters",
        ),
    ] {
        let src = format!(
            "trait Query {{ {signature} }} struct Data where T {{ item: T }} impl Query for Data<T> where T {{ {implementation} }}"
        );
        assert_check_rejects(tag, &src, &[diagnostic]);
    }
}

#[test]
fn issue_0353_methods_substitute_trait_arguments_and_rename_binders() {
    assert_check_ok(
        "rebase_method",
        r#"
trait Read where U {
    fn run(*self, f: fn(U) -> U, x: X) -> X where X;
}
struct Reader {}
impl Read<i32> for Reader {
    fn run(*self, f: fn(i32) -> i32, x: Y) -> Y where Y { x }
}
"#,
    );
    assert_check_ok(
        "proven_equality",
        r#"
trait Read { fn read(self) -> i32; }
struct Reader where T { value: T }
impl Read for Reader<T>
where T, requires T == i32
{
    fn read(self) -> T { self.value }
}
"#,
    );
    assert_check_ok(
        "method_arguments",
        r#"
trait Query where U {
    fn read(self) -> U;
    fn forward(*self, x: X) -> X where X;
    fn callback(*self, f: fn() -> i32) -> i32;
}
struct Data where T { item: T }
impl Query<T> for Data<T> where T {
    fn read(self) -> T { self.item }
    fn forward(*self, x: Y) -> Y where Y { x }
    fn callback(*self, f: fn() -> i32) -> i32 { f() }
}
"#,
    );
}

#[test]
fn issue_0353_compatible_callback_survives_dynamic_dispatch() {
    build_and_run_zero(
        "dyn_callback",
        r#"
trait Apply {
    fn apply(*self, f: fn(i32) -> i32) -> i32;
}
struct Data where T { item: T }
impl Apply for Data<i32> {
    fn apply(*self, f: fn(i32) -> i32) -> i32 { f(self.item.*) }
}
fn twice(x: i32) -> i32 { x + x }
pub fn main() -> i32 {
    let data = Data<i32> { item: 21 };
    let view: dyn Apply = data.ref.dyn(Apply);
    if view.apply(twice) == 42 { 0 } else { 1 }
}
"#,
    );
}

#[test]
fn issue_0355_anonymous_impls_stay_in_their_defining_subtree() {
    assert_check_rejects(
        "named_foreign",
        "impl:foreign i32 { fn extra(self) -> i32 { self } }",
        &["orphan inherent impl"],
    );
    for (name, src) in [
        (
            "sibling",
            "mod a { pub struct A {} } mod b { use @.a.A; impl A {} }",
        ),
        ("root_child", "struct A {} mod child { use @.A; impl A {} }"),
        (
            "sibling_trait",
            "mod a { pub struct A {} } mod b { use @.a.A; impl Clone for A { fn clone(*self) -> A { A {} } } }",
        ),
        (
            "blanket",
            "trait Tag {} mod child { use @.Tag; impl Tag for T where T {} }",
        ),
        (
            "derive",
            "mod a { pub struct A {} } mod b { use @.a.A; derive Clone for A; }",
        ),
    ] {
        assert_check_rejects(name, src, &["module subtree"]);
    }
}

#[test]
fn issue_0355_anonymous_impls_accept_either_nonroot_anchor() {
    assert_check_ok(
        "descendant",
        r#"
mod model {
    pub struct Item {}
    mod ops {
        use @.model.Item;
        impl Item { fn score(*self) -> i32 { 1 } }
    }
}
mod protocol {
    pub trait Score { fn score(*self) -> i32; }
    mod ops {
        use @.model.Item;
        use @.protocol.Score;
        impl Score for Item { fn score(*self) -> i32 { 2 } }
    }
}
mod other {
    use @.model.Item;
    impl:alt Item { fn other(*self) -> i32 { 3 } }
}
"#,
    );
}

#[test]
fn issue_0355_assoc_checks_unused_value_expressions() {
    for (tag, expr) in [
        ("name", "BAD"),
        ("call", "bad()"),
        ("object", "{ BAD }"),
        ("block", "do { BAD }"),
        ("literal", "true"),
    ] {
        assert_check_rejects(
            tag,
            &format!(
                r#"
use std.prelude.*;
trait HasCap {{ assoc CAP: i32; }}
const BAD: str = "hello";
pure comptime fn bad() -> str {{ BAD }}
struct S {{}}
impl HasCap for S {{ assoc CAP: i32 = {expr}; }}
fn main() -> i32 {{ 0 }}
"#
            ),
            &["type mismatch"],
        );
    }
}

#[test]
fn issue_0355_assoc_rejects_invalid_value_at_use() {
    assert_check_rejects(
        "assoc_used",
        r#"
use std.prelude.*;
trait HasCap { assoc CAP: i32; }
const BAD: str = "hello";
struct S {}
impl HasCap for S { assoc CAP: i32 = BAD; }
fn main() -> i32 { S.CAP }
"#,
        &["E2202"],
    );
}

#[test]
fn issue_0355_assoc_value_reaches_native_code() {
    build_and_run_zero(
        "assoc_value",
        r#"
use std.prelude.*;
trait HasCap { assoc CAP: i32; }
const BASE: i32 = 40;
pure comptime fn cap() -> i32 { BASE + 2 }
struct S {}
impl HasCap for S { assoc CAP: i32 = do { cap() }; }
struct Other {}
impl HasCap for Other { assoc CAP: i32 = BASE; }
fn main() -> i32 { if S.CAP == 42 and Other.CAP == 40 { 0 } else { 1 } }
"#,
    );
}

#[test]
fn unsafe_trait_contract_is_checked_at_the_impl() {
    for header in ["impl", "impl:plain", "comptime impl"] {
        assert_check_rejects(
            "missing_unsafe",
            &format!("unsafe trait Stable {{}} struct S {{}} {header} Stable for S {{}}"),
            &["requires an explicit `unsafe impl`"],
        );
    }
    assert_check_rejects(
        "extra_unsafe",
        "trait Ordinary {} struct S {} unsafe impl Ordinary for S {}",
        &["requires an unsafe trait"],
    );
    assert_check_ok(
        "marked_impl",
        r#"
unsafe trait Stable { fn value(*self) -> i32; }
struct S {}
unsafe impl Stable for S { fn value(*self) -> i32 { 42 } }
unsafe trait Marker {}
comptime unsafe impl Marker for S {}
pub fn main() -> i32 { let s = S {}; s.value() - 42 }
"#,
    );
}
