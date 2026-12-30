//! End-to-end acceptance tests for Proposal 0016 (`template where` — Reusable Signature Clauses
//! and Section 4 General Allocator Type Inference).
//!
//! Covers all 6 acceptance cases from `docs/proposal/0016-where-templates.md` §5 plus Section 4
//! general allocator-type inference across both handwritten and template-imported signatures.

mod common;

use common::shared_cache_dir;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

use fcu_iir::{LtoMode, OptimizationLevel};
use luna::fcu_driver::{FcuBuildOptions, build_path_fcu, check_path_fcu};

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

fn sysroot_dir() -> PathBuf {
    repo_root().join("library")
}

struct TempCaseDir {
    path: PathBuf,
}

impl TempCaseDir {
    fn new(label: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "luna-fcu-where-tpl-{label}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempCaseDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn with_large_stack<F: FnOnce() + Send + 'static>(f: F) {
    std::thread::Builder::new()
        .stack_size(32 * 1024 * 1024)
        .spawn(f)
        .expect("spawn test thread")
        .join()
        .unwrap_or_else(|e| std::panic::resume_unwind(e));
}

fn check_case(dir: &Path, name: &str, src: &str) -> (usize, String) {
    let path = dir.join(format!("{name}.fl"));
    fs::write(&path, src).unwrap();
    match check_path_fcu(&path, &sysroot_dir(), shared_cache_dir(), 2) {
        Ok(rep) => (rep.error_count, rep.diagnostics.join("\n")),
        Err(err) => (1, err),
    }
}

fn check_pkg_with_cache(pkg_dir: &Path, cache_dir: &Path) -> (usize, String) {
    match check_path_fcu(pkg_dir, &sysroot_dir(), cache_dir, 2) {
        Ok(rep) => (rep.error_count, rep.diagnostics.join("\n")),
        Err(err) => (1, err),
    }
}

fn build_and_run(dir: &Path, name: &str, src: &str, opt_level: OptimizationLevel) -> Output {
    let path = dir.join(format!("{name}.fl"));
    let bin = dir.join(format!("{name}_bin_{opt_level:?}"));
    fs::write(&path, src).unwrap();
    build_path_fcu(
        &path,
        &sysroot_dir(),
        shared_cache_dir(),
        &bin,
        FcuBuildOptions {
            opt_level,
            lto_mode: LtoMode::None,
            jobs: 2,
            ..FcuBuildOptions::default()
        },
    )
    .unwrap_or_else(|e| panic!("expected `{name}` ({opt_level:?}) to build cleanly, got:\n{e}"));
    Command::new(&bin)
        .current_dir(dir)
        .output()
        .unwrap_or_else(|e| panic!("failed to run `{name}`: {e}"))
}

fn assert_exit_zero(out: &Output, ctx: &str) {
    assert_eq!(
        out.status.code(),
        Some(0),
        "{ctx}: expected exit code 0, got {:?}\nstdout:\n{}\nstderr:\n{}",
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
}

fn write_pkg(root: &Path, name: &str, deps_extra: &str, lib_src: &str) -> PathBuf {
    let dir = root.join(name);
    let src_dir = dir.join("src");
    fs::create_dir_all(&src_dir).unwrap();
    fs::write(
        dir.join("package.fl"),
        format!(
            "pub const PACKAGE = {{\n    namespace: \"test.p16\",\n    name: \"{name}\",\n    version: \"0.1.0\",\n    entry: \"src/lib.fl\",\n    dependencies: {{\n        std: {{ namespace: \"lang.flurry\" }},\n{deps_extra}\n    }},\n}}\n"
        ),
    )
    .unwrap();
    fs::write(src_dir.join("lib.fl"), lib_src).unwrap();
    dir
}

/// Proposal 0016 §5 Case 1:
/// Rewrite the same declaration with handwritten and imported clauses (`std.mem.alloc_params` /
/// `std.mem.alloc_binding`). Compare public signatures, call diagnostics, type identity, error
/// rows, and environment delivery plans across default and custom allocators.
#[test]
fn acceptance_1_handwritten_vs_imported_parity() {
    with_large_stack(|| {
        let dir = TempCaseDir::new("acc1_parity");
        let src = r#"
use std.mem.{
    AllocErr,
    Allocator,
    ArenaAllocator,
    DecideAllocErr,
    DefaultAllocator,
    Layout,
    RawBlock,
    alloc_binding,
    alloc_params,
    deliver_alloc,
}

-- Handwritten version
pub struct HandBox
where
    T,
    .A: Type = DefaultAllocator,
    requires A :- Allocator,
    quote .allocator: lift *A = DefaultAllocator.default,
{
    addr: usize,
    layout: Layout,
}

impl HandBox<T, .A = A, .allocator = alloc>
where
    T,
    A: Type,
    requires A :- Allocator,
    quote alloc: lift *A,
{
    pub fn try_new(val: T) -> !AllocErr Self {
        let layout? = Layout.of(T) else { return error AllocErr.InvalidLayout; }
        let blk = alloc.allocate(layout)!;
        unsafe {
            builtin.mem.write(builtin.mem.raw_ptr(T, blk.address()), val);
        }
        HandBox<T, .A = A, .allocator = alloc> { addr: blk.address(), layout: blk.layout() }
    }

    pub fn get(*self) -> T
    where requires T :- Copy,
    {
        unsafe { builtin.mem.read(builtin.mem.raw_ptr(T, self.addr.*)) }
    }
}

impl Drop for HandBox<T, .A = A, .allocator = alloc>
where
    T,
    A: Type,
    requires A :- Allocator,
    quote alloc: lift *A,
{
    fn drop(*self) {
        if self.addr.* != 0usize {
            unsafe {
                alloc.deallocate(RawBlock.from_raw_parts(self.addr.*, self.layout.*));
            }
        }
    }
}

pub fn make_hand(v: u64) -> !DecideAllocErr(allocator) HandBox<u64, .A = A, .allocator = allocator>
where
    .A: Type = DefaultAllocator,
    requires A :- Allocator,
    quote .allocator: lift *A = DefaultAllocator.default,
{
    deliver_alloc<allocator>(HandBox<u64, .A = A, .allocator = allocator>.try_new(v))
}

-- Imported `template where` version
pub struct TplBox
where
    T,
    use std.mem.alloc_params,
{
    addr: usize,
    layout: Layout,
}

impl TplBox<T, .A = A, .allocator = alloc>
where
    T,
    use std.mem.alloc_binding,
{
    pub fn try_new(val: T) -> !AllocErr Self {
        let layout? = Layout.of(T) else { return error AllocErr.InvalidLayout; }
        let blk = alloc.allocate(layout)!;
        unsafe {
            builtin.mem.write(builtin.mem.raw_ptr(T, blk.address()), val);
        }
        TplBox<T, .A = A, .allocator = alloc> { addr: blk.address(), layout: blk.layout() }
    }

    pub fn get(*self) -> T
    where requires T :- Copy,
    {
        unsafe { builtin.mem.read(builtin.mem.raw_ptr(T, self.addr.*)) }
    }
}

impl Drop for TplBox<T, .A = A, .allocator = alloc>
where
    T,
    use std.mem.alloc_binding,
{
    fn drop(*self) {
        if self.addr.* != 0usize {
            unsafe {
                alloc.deallocate(RawBlock.from_raw_parts(self.addr.*, self.layout.*));
            }
        }
    }
}

pub fn make_tpl(v: u64) -> !DecideAllocErr(allocator) TplBox<u64, .A = A, .allocator = allocator>
where
    use std.mem.alloc_params,
{
    deliver_alloc<allocator>(TplBox<u64, .A = A, .allocator = allocator>.try_new(v))
}

pub fn main() -> i32 {
    -- Default allocator: zero AllocErr on both versions + identical type identity
    let h_def: HandBox<u64> = make_hand(41u64);
    let t_def: TplBox<u64> = make_tpl(41u64);
    let t_explicit: TplBox<u64, .A = DefaultAllocator, .allocator = DefaultAllocator.default> = t_def;
    if h_def.get() != 41u64 or t_explicit.get() != 41u64 {
        return 1i32;
    }

    -- Custom allocator: both retain AllocErr and deliver runtime environment identically
    let arena = ArenaAllocator.new();
    let h_custom! = make_hand<.A = ArenaAllocator, .allocator = arena.ref>(41u64) else { return 2i32; }
    let t_custom! = make_tpl<.A = ArenaAllocator, .allocator = arena.ref>(41u64) else { return 3i32; }
    if h_custom.get() != 41u64 or t_custom.get() != 41u64 {
        return 4i32;
    }
    0i32
}
"#;
        for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
            let out = build_and_run(dir.path(), "parity", src, opt);
            assert_exit_zero(&out, &format!("parity ({opt:?})"));
        }

        // Negative call diagnostic parity: both reject non-Allocator type for `.A`.
        let neg_hand = r#"
use std.mem.{Allocator, DefaultAllocator}
struct NotAlloc {}
struct HandBox where T, .A: Type = DefaultAllocator, requires A :- Allocator, quote .allocator: lift *A = DefaultAllocator.default { x: usize }
fn bad() { let _: HandBox<u8, .A = NotAlloc>; }
"#;
        let neg_tpl = r#"
use std.mem.alloc_params
struct NotAlloc {}
struct TplBox where T, use alloc_params { x: usize }
fn bad() { let _: TplBox<u8, .A = NotAlloc>; }
"#;
        let (eh, dh) = check_case(dir.path(), "neg_hand", neg_hand);
        let (et, dt) = check_case(dir.path(), "neg_tpl", neg_tpl);
        assert!(eh > 0, "expected handwritten non-Allocator to fail:\n{dh}");
        assert!(et > 0, "expected imported non-Allocator to fail:\n{dt}");
    });
}

/// Proposal 0016 §5 Case 2:
/// Cross-package export & shadowing of `DefaultAllocator`, definition-site unbound rejection,
/// and position/kind mismatch diagnostics.
#[test]
fn acceptance_2_cross_package_shadowing_and_def_site_resolution() {
    with_large_stack(|| {
        let dir = TempCaseDir::new("acc2_cross_pkg");
        let dep_src = r#"
use std.mem.{AllocErr, Allocator, Layout, RawBlock}

pub struct DepAlloc {
    const GLOBAL: DepAlloc = DepAlloc {}
    pub const default: *DepAlloc = GLOBAL.ref;
}

derive Clone, Copy for DepAlloc;

unsafe impl Allocator for DepAlloc {
    fn allocate(*self, layout: Layout) -> !AllocErr RawBlock {
        std.mem.DefaultAllocator.default.allocate(layout)
    }
    fn allocate_zeroed(*self, layout: Layout) -> !AllocErr RawBlock {
        std.mem.DefaultAllocator.default.allocate_zeroed(layout)
    }
    unsafe fn deallocate(*self, block: RawBlock) {
        std.mem.DefaultAllocator.default.deallocate(block);
    }
    unsafe fn reallocate(*self, block: RawBlock, new_layout: Layout) -> !AllocErr RawBlock {
        std.mem.DefaultAllocator.default.reallocate(block, new_layout)
    }
}

pub typealias DefaultAllocator = DepAlloc;

pub template where dep_alloc_params {
    .A: Type = DefaultAllocator,
    requires A :- Allocator,
    quote .allocator: lift *A = DefaultAllocator.default,
}
"#;
        let dep_dir = write_pkg(dir.path(), "dep_shadow", "", dep_src);

        // `app` shadows `DefaultAllocator` with a non-Allocator struct, yet `dep_shadow.dep_alloc_params`
        // MUST resolve its default to `dep_shadow.DefaultAllocator` (`DepAlloc`), NOT `app.DefaultAllocator`!
        let app_src = r#"
use dep_shadow.{DepAlloc, dep_alloc_params}

-- Local shadow of `DefaultAllocator` that is NOT an `Allocator`!
struct DefaultAllocator {
    dummy: u8,
}

pub struct Holder
where
    T,
    use dep_alloc_params,
{
    tag: u8,
}

pub fn check_default_is_dep() -> Holder<u8, .A = DepAlloc, .allocator = DepAlloc.default> {
    let h: Holder<u8> = Holder<u8> { tag: 7u8 };
    h
}
"#;
        let app_dir = write_pkg(
            dir.path(),
            "app_shadow",
            &format!(
                "        dep_shadow: {{ namespace: \"test.p16\", version: \"^0.1.0\", path: \"{}\" }},",
                dep_dir.display()
            ),
            app_src,
        );
        let cache = dir.path().join("cache");
        let (errs, diags) = check_pkg_with_cache(&app_dir, &cache);
        assert_eq!(
            errs, 0,
            "expected cross-package shadowed default to resolve in def env, got:\n{diags}"
        );

        // Unresolved name inside `template where` MUST fail at definition even if host has same-named local!
        let unbound_src = r#"
template where bad_unbound {
    .U: Type = HostOnly,
}

struct Host
where
    HostOnly: Type,
    use bad_unbound,
{
    x: U,
}
"#;
        let (e_unb, d_unb) = check_case(dir.path(), "unbound_def_site", unbound_src);
        assert!(
            e_unb > 0,
            "expected unbound name inside template where to fail at definition:\n{d_unb}"
        );

        // Position / declaration kind mismatches:
        let bad_cases = [
            (
                "where_use_struct",
                "struct S {}\nstruct Bad where use S { x: u8 }\n",
            ),
            (
                "where_use_fn_template",
                "template fn tf(x: u8) -> u8;\nstruct Bad where use tf { x: u8 }\n",
            ),
            (
                "fn_use_where_template",
                "template where wt { T }\nfn bad use wt { 1u8 }\n",
            ),
            (
                "test_use_where_template",
                "template where wt { T }\ntest bad use wt { () }\n",
            ),
            (
                "impl_use_where_template",
                "template where wt { T }\nimpl use wt;\n",
            ),
            (
                "where_template_as_type",
                "template where wt { T }\nfn bad(x: wt) -> u8 { 0u8 }\n",
            ),
            (
                "where_template_as_value",
                "template where wt { T }\nfn bad() -> u8 { let _ = wt; 0u8 }\n",
            ),
        ];
        for (label, code) in bad_cases {
            let (e, d) = check_case(dir.path(), label, code);
            assert!(
                e > 0,
                "expected position/kind mismatch `{label}` to be rejected, got 0 errors:\n{d}"
            );
        }
    });
}

/// Proposal 0016 §5 Case 3:
/// Ordering, specialization, composition (all forms in §3), skipped overridden defaults,
/// rejected forward references, nested variadic conflicts, and unused invalid fixed constraints.
#[test]
fn acceptance_3_ordering_specialization_and_composition() {
    with_large_stack(|| {
        let dir = TempCaseDir::new("acc3_spec_comp");

        // Positive: every valid §3 form + nested composition + `template fn` + skipped overridden default
        let ok_src = r#"
use std.mem.{DefaultAllocator, alloc_params}

template where pair_types {
    T,
    .U: Type = T,
}

template where comparable_pair {
    use pair_types,
    requires U :- Eq,
}

template fn choose_right(left: T, right: U) -> U
where use comparable_pair;

fn second use choose_right {
    right
}

-- All §3 table forms:
struct OpenPair where use pair_types {
    a: T,
    b: U,
}

struct FixedBytes where use pair_types<u8> {
    a: T,
    b: U,
}

struct HalfFixed where X, use pair_types<X, .U = bool> {
    a: T,
    b: U,
}

struct FixedDefaultAlloc where use std.mem.alloc_params<> {
    tag: u8,
}

-- Skipped overridden default: `boom()` fails if evaluated, succeeds when overridden!
pure comptime fn boom() -> Type {
    builtin.compiler.compile_error("overridden default must not be evaluated");
    u8
}

template where opt_boom {
    .T: Type = boom(),
}

struct OverrideSafe where use opt_boom<.T = u64> {
    val: T,
}

pub fn main() -> i32 {
    let p1 = OpenPair<u8> { a: 1u8, b: 2u8 };
    let p2 = OpenPair<u8, .U = bool> { a: 3u8, b: true };
    let fb = FixedBytes { a: 4u8, b: 5u8 };
    let hf = HalfFixed<u64> { a: 6u64, b: true };
    let fa = FixedDefaultAlloc { tag: 7u8 };
    let ov = OverrideSafe { val: 8u64 };

    let r1 = second<u8>(10u8, 20u8);
    let r2 = second<u8, .U = bool>(10u8, true);

    if p1.a + p1.b != 3u8 { return 1i32; }
    if p2.a != 3u8 or not p2.b { return 2i32; }
    if fb.a + fb.b != 9u8 { return 3i32; }
    if hf.a != 6u64 or not hf.b { return 4i32; }
    if fa.tag != 7u8 { return 5i32; }
    if ov.val != 8u64 { return 6i32; }
    if r1 != 20u8 or not r2 { return 7i32; }
    0i32
}
"#;
        let out = build_and_run(dir.path(), "acc3_ok", ok_src, OptimizationLevel::O0);
        assert_exit_zero(&out, "acc3_ok");

        // Negative cases for §3:
        let neg_cases = [
            (
                "empty_angles_missing_required",
                r#"
template where pair_types { T, .U: Type = T }
struct Bad where use pair_types<> { a: T, b: U }
"#,
            ),
            (
                "caller_cannot_override_fixed_default_alloc",
                r#"
use std.mem.{ArenaAllocator, alloc_params}
struct FixedDefaultAlloc where use alloc_params<> { tag: u8 }
fn bad() { let _: FixedDefaultAlloc<.A = ArenaAllocator>; }
"#,
            ),
            (
                "caller_cannot_resupply_specialized_slot",
                r#"
template where pair_types { T, .U: Type = T }
struct FixedBytes where use pair_types<u8> { a: T, b: U }
fn bad() { let _: FixedBytes<u8>; }
"#,
            ),
            (
                "omitted_boom_default_is_evaluated",
                r#"
pure comptime fn boom() -> Type {
    builtin.compiler.compile_error("default evaluated");
    u8
}
template where opt_boom { .T: Type = boom() }
struct Boom where use opt_boom<> { val: T }
"#,
            ),
            (
                "forward_reference_in_template",
                r#"
template where bad_fwd { .U: Type = T, T }
"#,
            ),
            (
                "nested_variadic_conflict",
                r#"
template where v1 { ...As: meta.List<Type> }
template where v2 { ...Bs: meta.List<Type> }
struct Bad where use v1, use v2 { tag: u8 }
"#,
            ),
            (
                "positional_after_imported_variadic",
                r#"
template where v1 { ...As: meta.List<Type> }
struct Bad where use v1, T: Type { tag: u8 }
"#,
            ),
            (
                "unused_instance_violates_fixed_requirement",
                r#"
struct NoEq { x: u8 }
template where pair_types { T, .U: Type = T }
template where comparable_pair { use pair_types, requires U :- Eq }
-- Never referenced anywhere, MUST still fail at definition time!
struct UnusedBad where use comparable_pair<u8, .U = NoEq> { a: T, b: U }
pub fn main() -> i32 { 0i32 }
"#,
            ),
        ];
        for (label, code) in neg_cases {
            let (e, d) = check_case(dir.path(), label, code);
            assert!(
                e > 0,
                "expected §3 negative case `{label}` to be rejected, got 0 errors:\n{d}"
            );
        }
    });
}

/// Proposal 0016 §5 Case 4:
/// Two renamed uses in one signature, renamed public argument labels, obsolete label rejection,
/// renaming errors/collisions, direct & indirect cycle rejection, and recovery after fix.
#[test]
fn acceptance_4_renamed_uses_collisions_cycles_and_recovery() {
    with_large_stack(|| {
        let dir = TempCaseDir::new("acc4_rename_cycles");

        let ok_src = r#"
use std.mem.{ArenaAllocator, DefaultAllocator, alloc_params}

struct DualBox
where
    use std.mem.alloc_params as { A = A1, allocator = alloc1 },
    use std.mem.alloc_params as { A = A2, allocator = alloc2 },
{
    tag: u8,
}

-- Simultaneous swap renaming (`as { A = B, B = A }`) and specialization + rename
template where pair_types {
    T,
    .U: Type = T,
}

struct Swapped
where
    use pair_types as { T = U, U = T },
{
    first: U,
    second: T,
}

struct SpecRenamed
where
    use pair_types<u8, .U = bool> as { T = Key, U = Val },
{
    k: Key,
    v: Val,
}

pub fn main() -> i32 {
    let a1 = ArenaAllocator.new();
    let a2 = ArenaAllocator.new();

    let d0: DualBox = DualBox { tag: 1u8 };
    let d1: DualBox<.A1 = ArenaAllocator, .alloc1 = a1.ref, .A2 = ArenaAllocator, .alloc2 = a2.ref> =
        DualBox<.A1 = ArenaAllocator, .alloc1 = a1.ref, .A2 = ArenaAllocator, .alloc2 = a2.ref> { tag: 2u8 };
    let s = Swapped<u64, .T = bool> { first: 10u64, second: true };
    let sr = SpecRenamed { k: 3u8, v: true };

    if d0.tag + d1.tag != 3u8 { return 1i32; }
    if s.first != 10u64 or not s.second { return 2i32; }
    if sr.k != 3u8 or not sr.v { return 3i32; }
    0i32
}
"#;
        let out = build_and_run(dir.path(), "acc4_ok", ok_src, OptimizationLevel::O0);
        assert_exit_zero(&out, "acc4_ok");

        // Negative cases: obsolete labels, renaming errors, collisions, direct/indirect cycles
        let neg_cases = [
            (
                "obsolete_label_rejected",
                r#"
use std.mem.{DefaultAllocator, alloc_params}
struct Renamed where use alloc_params as { A = OA, allocator = out_alloc } { tag: u8 }
fn bad() { let _: Renamed<.A = DefaultAllocator>; }
"#,
            ),
            (
                "unknown_rename_source",
                r#"
template where p { T }
struct Bad where use p as { Missing = X } { tag: u8 }
"#,
            ),
            (
                "repeated_rename_source",
                r#"
template where p { T }
struct Bad where use p as { T = X, T = Y } { tag: u8 }
"#,
            ),
            (
                "duplicate_rename_target",
                r#"
template where p { T, U }
struct Bad where use p as { T = X, U = X } { tag: u8 }
"#,
            ),
            (
                "host_scope_collision_without_rename",
                r#"
use std.mem.alloc_params
struct Bad where A: Type, use alloc_params { tag: u8 }
"#,
            ),
            (
                "two_unrenamed_uses_collide",
                r#"
use std.mem.alloc_params
struct Bad where use alloc_params, use alloc_params { tag: u8 }
"#,
            ),
            (
                "direct_cycle",
                r#"
template where self_cyc { use self_cyc }
"#,
            ),
            (
                "indirect_cycle",
                r#"
template where cyc_a { use cyc_b }
template where cyc_b { use cyc_a }
"#,
            ),
        ];
        for (label, code) in neg_cases {
            let (e, d) = check_case(dir.path(), label, code);
            assert!(
                e > 0,
                "expected §4 negative case `{label}` to be rejected, got 0 errors:\n{d}"
            );
        }

        // Recovery after fixing a cycle/collision in the same file
        let rec_path = dir.path().join("recovery.fl");
        fs::write(
            &rec_path,
            "template where ca { use cb }\ntemplate where cb { use ca }\n",
        )
        .unwrap();
        let (e1, _) = check_pkg_with_cache(&rec_path, shared_cache_dir());
        assert!(e1 > 0, "expected cycle to fail before recovery");

        fs::write(
            &rec_path,
            "template where ca { T }\ntemplate where cb { use ca, .U: Type = T }\nstruct Ok where use cb { a: T, b: U }\n",
        )
        .unwrap();
        let (e2, d2) = check_pkg_with_cache(&rec_path, shared_cache_dir());
        assert_eq!(
            e2, 0,
            "expected recovery after fixing cycle to succeed:\n{d2}"
        );
    });
}

/// Proposal 0016 §5 Case 5:
/// `Vec`-like growable container with `append` (using renamed `alloc_binding`) and `Drop` with real
/// sysroot: cross default & custom allocators, force destination growth to fail (`AllocErr`),
/// verify preservation of both containers and exact single cleanup (`Drop` == 1) for each, and
/// reject cross-instance substitution.
#[test]
fn acceptance_5_vec_append_drop_real_sysroot_oom_and_cleanup() {
    with_large_stack(|| {
        let dir = TempCaseDir::new("acc5_vec_oom");
        let src = r#"
use std.mem.{
    AllocErr,
    Allocator,
    DecideAllocErr,
    DefaultAllocator,
    Layout,
    RawBlock,
    alloc_binding,
    alloc_params,
    deliver_alloc,
}

-- Counting / OOM-injecting custom allocator to verify exact allocation & single-drop cleanup.
pub struct CountingAlloc {
    alloc_limit: *usize,
    alloc_count: *usize,
    dealloc_count: *usize,
}

derive Clone, Copy for CountingAlloc;

unsafe impl Allocator for CountingAlloc {
    fn allocate(*self, layout: Layout) -> !AllocErr RawBlock {
        let cur = unsafe { builtin.mem.read(self.alloc_count.*) };
        let lim = unsafe { builtin.mem.read(self.alloc_limit.*) };
        if cur >= lim {
            return error AllocErr.OutOfMemory;
        }
        let blk = DefaultAllocator.default.allocate(layout)!;
        unsafe { builtin.mem.write(self.alloc_count.*, cur + 1usize); }
        blk
    }

    fn allocate_zeroed(*self, layout: Layout) -> !AllocErr RawBlock {
        let cur = unsafe { builtin.mem.read(self.alloc_count.*) };
        let lim = unsafe { builtin.mem.read(self.alloc_limit.*) };
        if cur >= lim {
            return error AllocErr.OutOfMemory;
        }
        let blk = DefaultAllocator.default.allocate_zeroed(layout)!;
        unsafe { builtin.mem.write(self.alloc_count.*, cur + 1usize); }
        blk
    }

    unsafe fn deallocate(*self, block: RawBlock) {
        let dc = builtin.mem.read(self.dealloc_count.*);
        builtin.mem.write(self.dealloc_count.*, dc + 1usize);
        DefaultAllocator.default.deallocate(block);
    }

    unsafe fn reallocate(*self, block: RawBlock, new_layout: Layout) -> !AllocErr RawBlock {
        let cur = builtin.mem.read(self.alloc_count.*);
        let lim = builtin.mem.read(self.alloc_limit.*);
        if cur >= lim {
            return error AllocErr.OutOfMemory;
        }
        let blk = DefaultAllocator.default.reallocate(block, new_layout)!;
        builtin.mem.write(self.alloc_count.*, cur + 1usize);
        blk
    }
}

pub struct MyVec
where
    T,
    use std.mem.alloc_params,
{
    raw_addr: usize,
    raw_len: usize,
    raw_cap: usize,
}

impl MyVec<T, .A = A, .allocator = alloc>
where
    T,
    use std.mem.alloc_binding,
{
    pub fn try_with_capacity(cap: usize) -> !AllocErr Self {
        if cap == 0usize {
            return MyVec<T, .A = A, .allocator = alloc> { raw_addr: 0usize, raw_len: 0usize, raw_cap: 0usize };
        }
        let layout? = Layout.array(T, cap.as(u64)) else { return error AllocErr.InvalidLayout; }
        let blk = alloc.allocate(layout)!;
        MyVec<T, .A = A, .allocator = alloc> { raw_addr: blk.address(), raw_len: 0usize, raw_cap: cap }
    }

    pub fn with_capacity(cap: usize) -> !DecideAllocErr(alloc) Self {
        deliver_alloc<alloc>(Self.try_with_capacity(cap))
    }

    pub fn len(*self) -> usize {
        self.raw_len.*
    }

    pub fn get(*self, idx: usize) -> T
    where requires T :- Copy,
    {
        unsafe {
            let p = builtin.mem.ptr_add(builtin.mem.raw_ptr(T, self.raw_addr.*), idx);
            builtin.mem.read(p)
        }
    }

    pub fn try_push(*self, val: T) -> !AllocErr void {
        if self.raw_len.* == self.raw_cap.* {
            let new_cap = if self.raw_cap.* == 0usize { 2usize } else { self.raw_cap.* * 2usize };
            let new_layout? = Layout.array(T, new_cap.as(u64)) else { return error AllocErr.InvalidLayout; }
            let new_blk = if self.raw_cap.* == 0usize {
                alloc.allocate(new_layout)!
            } else {
                let old_layout? = Layout.array(T, self.raw_cap.*.as(u64)) else { return error AllocErr.InvalidLayout; }
                unsafe { alloc.reallocate(RawBlock.from_raw_parts(self.raw_addr.*, old_layout), new_layout)! }
            };
            self.raw_addr.* = new_blk.address();
            self.raw_cap.* = new_cap;
        }
        unsafe {
            let p = builtin.mem.ptr_add(builtin.mem.raw_ptr(T, self.raw_addr.*), self.raw_len.*);
            builtin.mem.write(p, val);
        }
        self.raw_len.* = self.raw_len.* + 1usize;
    }

    pub fn push(*self, val: T) -> !DecideAllocErr(alloc) void {
        deliver_alloc<alloc>(self.try_push(val))
    }

    pub fn try_append(*self, other: *MyVec<T, .A = B, .allocator = b>) -> !AllocErr void
    where
        use std.mem.alloc_binding as { A = B, alloc = b },
        requires T :- Copy,
    {
        let needed = self.raw_len.* + other.raw_len.*;
        if needed > self.raw_cap.* {
            let new_layout? = Layout.array(T, needed.as(u64)) else { return error AllocErr.InvalidLayout; }
            let new_blk = if self.raw_cap.* == 0usize {
                alloc.allocate(new_layout)!
            } else {
                let old_layout? = Layout.array(T, self.raw_cap.*.as(u64)) else { return error AllocErr.InvalidLayout; }
                unsafe { alloc.reallocate(RawBlock.from_raw_parts(self.raw_addr.*, old_layout), new_layout)! }
            };
            self.raw_addr.* = new_blk.address();
            self.raw_cap.* = needed;
        }
        var i = 0usize;
        while i < other.raw_len.* {
            let v = other.get(i);
            unsafe {
                let p = builtin.mem.ptr_add(builtin.mem.raw_ptr(T, self.raw_addr.*), self.raw_len.* + i);
                builtin.mem.write(p, v);
            }
            i = i + 1usize;
        }
        self.raw_len.* = needed;
        other.raw_len.* = 0usize;
    }

    pub fn append(*self, other: *MyVec<T, .A = B, .allocator = b>) -> !DecideAllocErr(alloc) void
    where
        use std.mem.alloc_binding as { A = B, alloc = b },
        requires T :- Copy,
    {
        deliver_alloc<alloc>(self.try_append(other))
    }
}

impl Drop for MyVec<T, .A = A, .allocator = alloc>
where
    T,
    use std.mem.alloc_binding,
{
    fn drop(*self) {
        if self.raw_cap.* > 0usize and self.raw_addr.* != 0usize {
            let layout? = Layout.array(T, self.raw_cap.*.as(u64)) else { return; }
            unsafe {
                alloc.deallocate(RawBlock.from_raw_parts(self.raw_addr.*, layout));
            }
            self.raw_addr.* = 0usize;
            self.raw_cap.* = 0usize;
        }
    }
}

pub fn main() -> i32 {
    var dst_lim = 1usize;
    var dst_allocs = 0usize;
    var dst_deallocs = 0usize;
    let dst_alloc = CountingAlloc {
        alloc_limit: dst_lim.ref,
        alloc_count: dst_allocs.ref,
        dealloc_count: dst_deallocs.ref,
    };

    var src_lim = 4usize;
    var src_allocs = 0usize;
    var src_deallocs = 0usize;
    let src_alloc = CountingAlloc {
        alloc_limit: src_lim.ref,
        alloc_count: src_allocs.ref,
        dealloc_count: src_deallocs.ref,
    };

    do {
        -- 1. Cross default -> custom append succeeding when limit allows
        var def_vec: MyVec<u64> = MyVec<u64>.with_capacity(2usize);
        def_vec.push(10u64);
        def_vec.push(20u64);

        var src_vec! = MyVec<u64, .A = CountingAlloc, .allocator = src_alloc.ref>.with_capacity(2usize) else { return 1i32; }
        src_vec.push(30u64) match { _! => (), error _ => { return 2i32; } }
        src_vec.push(40u64) match { _! => (), error _ => { return 3i32; } }

        -- Default destination appending from custom source: infallible (AllocErr eliminated)!
        def_vec.append(src_vec.ref);
        if def_vec.len() != 4usize or src_vec.len() != 0usize {
            return 4i32;
        }
        if def_vec.get(0usize) != 10u64 or def_vec.get(3usize) != 40u64 {
            return 5i32;
        }

        -- Refill src_vec so we can force OOM on dst_vec.append(src_vec.ref)
        src_vec.push(77u64) match { _! => (), error _ => { return 6i32; } }
        src_vec.push(88u64) match { _! => (), error _ => { return 7i32; } }

        -- 2. Custom destination with limit=1 (already used 1 allocation for cap=1):
        --    growing to accommodate src_vec MUST fail with AllocErr.OutOfMemory,
        --    preserving BOTH dst_vec and src_vec!
        var dst_vec! = MyVec<u64, .A = CountingAlloc, .allocator = dst_alloc.ref>.with_capacity(1usize) else { return 8i32; }
        dst_vec.push(99u64) match { _! => (), error _ => { return 9i32; } }

        let oom_hit = dst_vec.append(src_vec.ref) match {
            _! => false,
            error AllocErr.OutOfMemory => true,
            error _ => false,
        };
        if not oom_hit {
            return 10i32;
        }
        -- Both containers preserved intact after failed growth!
        if dst_vec.len() != 1usize or dst_vec.get(0usize) != 99u64 {
            return 11i32;
        }
        if src_vec.len() != 2usize or src_vec.get(0usize) != 77u64 or src_vec.get(1usize) != 88u64 {
            return 12i32;
        }
    };

    -- Exact single cleanup for each custom-allocator container!
    if dst_deallocs != 1usize {
        return 13i32;
    }
    if src_deallocs != 1usize {
        return 14i32;
    }
    0i32
}
"#;
        for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
            let out = build_and_run(dir.path(), "vec_oom", src, opt);
            assert_exit_zero(&out, &format!("vec_oom ({opt:?})"));
        }

        // Cross-instance substitution rejection: two distinct ArenaAllocator instances have distinct types!
        let cross_inst_err = r#"
use std.mem.{ArenaAllocator, alloc_params}
struct MyVec where T, use alloc_params { raw_addr: usize }
fn bad() {
    let a1 = ArenaAllocator.new();
    let a2 = ArenaAllocator.new();
    let v1 = MyVec<u64, .A = ArenaAllocator, .allocator = a1.ref> { raw_addr: 0usize };
    let _v2: MyVec<u64, .A = ArenaAllocator, .allocator = a2.ref> = v1;
}
"#;
        let (ec, dc) = check_case(dir.path(), "cross_inst", cross_inst_err);
        assert!(
            ec > 0,
            "expected cross-instance allocator substitution to be rejected:\n{dc}"
        );
    });
}

/// Proposal 0016 §5 Case 6:
/// Incremental dependency template changes (default, constraint, label) and revert.
/// Verifies incremental check with `.flimg` cache agrees with clean check and recovers after revert.
#[test]
fn acceptance_6_incremental_dep_template_change_and_revert() {
    with_large_stack(|| {
        let dir = TempCaseDir::new("acc6_incr");
        let base_dep = r#"
pub trait Tag {}
impl Tag for u32 {}
impl Tag for u64 {}

pub template where cfg {
    .T: Type = u32,
    requires T :- Tag,
}
"#;
        let dep_dir = write_pkg(dir.path(), "dep_inc", "", base_dep);
        let app_src = r#"
use dep_inc.cfg;

pub struct Boxed where use cfg {
    val: T,
}

pub fn make_default() -> u32 {
    let b = Boxed { val: 42u32 };
    b.val
}

pub fn make_explicit() -> u64 {
    let b = Boxed<.T = u64> { val: 99u64 };
    b.val
}
"#;
        let app_dir = write_pkg(
            dir.path(),
            "app_inc",
            &format!(
                "        dep_inc: {{ namespace: \"test.p16\", version: \"^0.1.0\", path: \"{}\" }},",
                dep_dir.display()
            ),
            app_src,
        );
        let cache = dir.path().join("incr_cache");
        let clean_cache = dir.path().join("clean_cache");

        // 0. Baseline cold build
        let (e0, d0) = check_pkg_with_cache(&app_dir, &cache);
        assert_eq!(e0, 0, "baseline cold build failed:\n{d0}");

        // 1. Change default `.T: Type = bool` -> `make_default()` breaks!
        let mut_default = r#"
pub trait Tag {}
impl Tag for u32 {}
impl Tag for u64 {}
impl Tag for bool {}

pub template where cfg {
    .T: Type = bool,
    requires T :- Tag,
}
"#;
        fs::write(dep_dir.join("src/lib.fl"), mut_default).unwrap();
        let (ei1, _) = check_pkg_with_cache(&app_dir, &cache);
        let _ = fs::remove_dir_all(&clean_cache);
        let (ec1, _) = check_pkg_with_cache(&app_dir, &clean_cache);
        assert!(ei1 > 0, "incremental check must reject changed default");
        assert!(ec1 > 0, "clean check must reject changed default");

        // Revert 1
        fs::write(dep_dir.join("src/lib.fl"), base_dep).unwrap();
        let (er1, dr1) = check_pkg_with_cache(&app_dir, &cache);
        assert_eq!(
            er1, 0,
            "incremental check must recover after default revert:\n{dr1}"
        );

        // 2. Tighten constraint (`requires T :- StrictTag` where `u64` does NOT impl `StrictTag`)
        let mut_constraint = r#"
pub trait Tag {}
pub trait StrictTag {}
impl Tag for u32 {}
impl Tag for u64 {}
impl StrictTag for u32 {}

pub template where cfg {
    .T: Type = u32,
    requires T :- Tag,
    requires T :- StrictTag,
}
"#;
        fs::write(dep_dir.join("src/lib.fl"), mut_constraint).unwrap();
        let (ei2, _) = check_pkg_with_cache(&app_dir, &cache);
        let _ = fs::remove_dir_all(&clean_cache);
        let (ec2, _) = check_pkg_with_cache(&app_dir, &clean_cache);
        assert!(
            ei2 > 0,
            "incremental check must reject tightened constraint"
        );
        assert!(ec2 > 0, "clean check must reject tightened constraint");

        // Revert 2
        fs::write(dep_dir.join("src/lib.fl"), base_dep).unwrap();
        let (er2, dr2) = check_pkg_with_cache(&app_dir, &cache);
        assert_eq!(
            er2, 0,
            "incremental check must recover after constraint revert:\n{dr2}"
        );

        // 3. Change label `.T` -> `.Elem` -> `Boxed<.T = u64>` breaks!
        let mut_label = r#"
pub trait Tag {}
impl Tag for u32 {}
impl Tag for u64 {}

pub template where cfg {
    .Elem: Type = u32,
    requires Elem :- Tag,
}
"#;
        fs::write(dep_dir.join("src/lib.fl"), mut_label).unwrap();
        let (ei3, _) = check_pkg_with_cache(&app_dir, &cache);
        let _ = fs::remove_dir_all(&clean_cache);
        let (ec3, _) = check_pkg_with_cache(&app_dir, &clean_cache);
        assert!(ei3 > 0, "incremental check must reject renamed label");
        assert!(ec3 > 0, "clean check must reject renamed label");

        // Revert 3
        fs::write(dep_dir.join("src/lib.fl"), base_dep).unwrap();
        let (er3, dr3) = check_pkg_with_cache(&app_dir, &cache);
        assert_eq!(
            er3, 0,
            "incremental check must recover after label revert:\n{dr3}"
        );
    });
}

/// Proposal 0016 §4:
/// General allocator-type inference from a later explicit argument (`*B` vs `lift *A`)
/// before filling defaults, conflict rejection, and no instance synthesis from type alone.
#[test]
fn section_4_allocator_type_inference() {
    with_large_stack(|| {
        let dir = TempCaseDir::new("sec4_infer");
        let ok_src = r#"
use std.mem.{
    AllocErr,
    Allocator,
    ArenaAllocator,
    DecideAllocErr,
    DefaultAllocator,
    Layout,
    RawBlock,
    alloc_binding,
    alloc_params,
    deliver_alloc,
}

-- Imported template container
pub struct TplBuf
where
    T,
    use std.mem.alloc_params,
{
    addr: usize,
    layout: Layout,
}

impl TplBuf<T, .A = A, .allocator = alloc>
where
    T,
    use std.mem.alloc_binding,
{
    pub fn try_new(val: T) -> !AllocErr Self {
        let layout? = Layout.of(T) else { return error AllocErr.InvalidLayout; }
        let blk = alloc.allocate(layout)!;
        unsafe { builtin.mem.write(builtin.mem.raw_ptr(T, blk.address()), val); }
        TplBuf<T, .A = A, .allocator = alloc> { addr: blk.address(), layout: blk.layout() }
    }

    pub fn get(*self) -> T
    where requires T :- Copy,
    {
        unsafe { builtin.mem.read(builtin.mem.raw_ptr(T, self.addr.*)) }
    }
}

impl Drop for TplBuf<T, .A = A, .allocator = alloc>
where
    T,
    use std.mem.alloc_binding,
{
    fn drop(*self) {
        if self.addr.* != 0usize {
            unsafe { alloc.deallocate(RawBlock.from_raw_parts(self.addr.*, self.layout.*)); }
        }
    }
}

pub fn make_tpl_buf(v: u64) -> !DecideAllocErr(allocator) TplBuf<u64, .A = A, .allocator = allocator>
where use std.mem.alloc_params,
{
    deliver_alloc<allocator>(TplBuf<u64, .A = A, .allocator = allocator>.try_new(v))
}

-- Handwritten container (must behave identically under the same general rule!)
pub struct HandBuf
where
    T,
    .A: Type = DefaultAllocator,
    requires A :- Allocator,
    quote .allocator: lift *A = DefaultAllocator.default,
{
    tag: u64,
}

pub fn main() -> i32 {
    let arena = ArenaAllocator.new();

    -- Omitting `.A` while supplying `.allocator = arena.ref` infers `.A = ArenaAllocator`!
    let t_inferred: TplBuf<u64, .allocator = arena.ref> =
        TplBuf<u64, .allocator = arena.ref>.try_new(55u64) match { v! => v, error _ => { return 1i32; } };
    let t_from_fn: TplBuf<u64, .allocator = arena.ref> =
        make_tpl_buf<.allocator = arena.ref>(66u64) match { v! => v, error _ => { return 2i32; } };
    let h_inferred: HandBuf<u64, .allocator = arena.ref> =
        HandBuf<u64, .allocator = arena.ref> { tag: 77u64 };

    -- Omitting both applies ordinary defaults (zero AllocErr!)
    let t_def: TplBuf<u64> = make_tpl_buf(88u64);

    if t_inferred.get() != 55u64 { return 3i32; }
    if t_from_fn.get() != 66u64 { return 4i32; }
    if h_inferred.tag != 77u64 { return 5i32; }
    if t_def.get() != 88u64 { return 6i32; }
    0i32
}
"#;
        for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
            let out = build_and_run(dir.path(), "sec4_ok", ok_src, opt);
            assert_exit_zero(&out, &format!("sec4_ok ({opt:?})"));
        }

        // Negative cases for Section 4:
        let neg_cases = [
            (
                "type_conflict_nominal_tpl",
                r#"
use std.mem.{ArenaAllocator, SystemAllocator, alloc_params}
struct Buf where T, use alloc_params { x: usize }
fn bad() {
    let arena = ArenaAllocator.new();
    let _: Buf<u8, .A = SystemAllocator, .allocator = arena.ref>;
}
"#,
            ),
            (
                "type_conflict_nominal_hand",
                r#"
use std.mem.{Allocator, ArenaAllocator, DefaultAllocator, SystemAllocator}
struct Buf where T, .A: Type = DefaultAllocator, requires A :- Allocator, quote .allocator: lift *A = DefaultAllocator.default { x: usize }
fn bad() {
    let arena = ArenaAllocator.new();
    let _: Buf<u8, .A = SystemAllocator, .allocator = arena.ref>;
}
"#,
            ),
            (
                "type_conflict_call_site",
                r#"
use std.mem.{ArenaAllocator, SystemAllocator, alloc_params}
fn take_alloc(x: u8) -> u8 where use alloc_params { x }
fn bad() {
    let arena = ArenaAllocator.new();
    let _ = take_alloc<.A = SystemAllocator, .allocator = arena.ref>(1u8);
}
"#,
            ),
            (
                "no_instance_synthesis_nominal",
                r#"
use std.mem.{ArenaAllocator, alloc_params}
struct Buf where T, use alloc_params { x: usize }
fn bad() {
    let _: Buf<u8, .A = ArenaAllocator>;
}
"#,
            ),
            (
                "no_instance_synthesis_call",
                r#"
use std.mem.{ArenaAllocator, alloc_params}
fn take_alloc(x: u8) -> u8 where use alloc_params { x }
fn bad() {
    let _ = take_alloc<.A = ArenaAllocator>(1u8);
}
"#,
            ),
        ];
        for (label, code) in neg_cases {
            let (e, d) = check_case(dir.path(), label, code);
            assert!(
                e > 0,
                "expected §4 negative case `{label}` to be rejected, got 0 errors:\n{d}"
            );
        }
    });
}

#[test]
fn open_spec_method_keeps_template_bounds_for_as_cell() {
    with_large_stack(|| {
        let dir = TempCaseDir::new("open_spec_bounds");
        let src = r#"
pub struct Window
where T, use std.mem.alloc_params
{
    data: *T,
}

impl AsCell for Window<T, .A = A, .allocator = alloc>
where T, use std.mem.alloc_binding
{
    spec fn as_cell(self) -> MemoryView = self.data'refcell;
}

impl Window<T, .A = B, .allocator = owner>
where T, use std.mem.alloc_binding as { A = B, alloc = owner }
{
    spec fn edit(self, handle: *B) -> MemoryEffect = modify(self) and read(handle);

    pub fn reserve_edit(self)
    where outcomes self.edit(owner)
    {}
}
"#;
        let (errors, diagnostics) = check_case(dir.path(), "valid", src);
        assert_eq!(errors, 0, "{diagnostics}");

        // The imported allocator bound cannot satisfy an independent
        // requirement on the element type.
        let invalid = src.replacen(
            "where T, use std.mem.alloc_binding\n",
            "where T, requires T :- Copy, use std.mem.alloc_binding\n",
            1,
        );
        let (errors, diagnostics) = check_case(dir.path(), "missing_bound", &invalid);
        assert!(
            errors > 0 && diagnostics.contains("E2202") && diagnostics.contains("AsCell"),
            "{diagnostics}"
        );
    });
}
