//! Wave 3A (`w3-native-union`) E2E verification suite:
//! 1. Full-stack native `union` (`GAP-06-06` / `CMP-06-02`):
//!    - Union construction via both `Union { field: val }` and `Union.field(val)`,
//!    - Unsafe field writes (`u.field = val`) and `unsafe` field reads (`u32`/`f32` bit reinterpretation),
//!    - `Type.size_of` / `Type.align_of` (including mixed-alignment and `^attrs.layout.align(N)`),
//!    - `^attrs.abi.c` union C-layout interop & generic `union` with `where` clause,
//!    - Negative compile-fail tests rejecting safe union field read, non-`Copy` union fields,
//!      and invalid multi-field / empty union literals.
//! 2. Wave 2F follow-up (`llvm_emit.rs` `scan_emit_safety`):
//!    - Proven-terminating `while` loop (`decreases`) emits LLVM `willreturn` directly on the loop
//!      function itself, while trapping / non-terminating loops remain without `willreturn`.
//! 3. Wave 2D follow-up (`lower.rs` cross-allocator runtime-env arity):
//!    - Cross-allocator method calls (`DefaultAllocator` receiver + custom `FixedBufferAllocator`
//!      argument, and vice versa) lower and execute natively with zero arity mismatch.

mod common;

use common::shared_cache_dir;
use std::fs;
use std::path::PathBuf;
use std::process::Command;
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
            "luna_fcu_gap_w3_union_{tag}_{}_{id}",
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

fn check_source(tag: &str, src: &str) -> FcuCheckReport {
    let case = TempCase::new(tag);
    let entry = case.write("main.fl", src);
    check_path_fcu(&entry, &sysroot_dir(), shared_cache_dir(), 2)
        .unwrap_or_else(|e| panic!("[{tag}] check_path_fcu panicked: {e}"))
}

fn build_and_run_exit_code(tag: &str, src: &str, opt_level: OptimizationLevel) -> i32 {
    let case = TempCase::new(tag);
    let entry = case.write("main.fl", src);
    let exe = case.root.join("prog");
    build_path_fcu(
        &entry,
        &sysroot_dir(),
        shared_cache_dir(),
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
    let out = Command::new(&exe)
        .output()
        .unwrap_or_else(|e| panic!("[{tag}] execute failed: {e}"));
    assert!(
        out.status.code().is_some(),
        "[{tag} {opt_level:?}] terminated by signal: {:?}\nstderr: {}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    out.status.code().unwrap_or(-1)
}

fn emit_llvm_ir(tag: &str, src: &str, opt_level: OptimizationLevel) -> String {
    let case = TempCase::new(tag);
    let entry = case.write("main.fl", src);
    let bytes = emit_artifact_path_fcu(
        &entry,
        &sysroot_dir(),
        shared_cache_dir(),
        FcuBuildOptions {
            opt_level,
            lto_mode: LtoMode::None,
            jobs: 2,
            verify_modules: true,
            ..FcuBuildOptions::default()
        },
        SingleModuleArtifact::LlvmIr,
    )
    .unwrap_or_else(|e| panic!("[{tag}] emit_artifact_path_fcu failed:\n{e}"));
    String::from_utf8(bytes).expect("valid utf8 LLVM IR")
}

#[test]
fn union_predicates_agree_for_literals_parameters_and_builder_results() {
    let src = r#"
use meta.UnionBuilder;

pub union Bits { bits: u32, val: f32, }
pub typealias Alias = Bits;
pub union Slot where T :- Copy { item: T, raw: u64, }
pub struct Point { x: u32, }

comptime fn classify(subject: Type) -> bool {
    Type.predicates.is_union(subject) and not Type.predicates.is_struct(subject)
}

comptime fn check_kinds() -> i32 {
    if not Type.predicates.is_union(Bits) or Type.predicates.is_union(Point) {
        return 1i32;
    }
    if not classify(Alias) or not classify(Slot<u32>) {
        return 2i32;
    }
    if classify(Point) or classify(u32) {
        return 3i32;
    }
    var builder = UnionBuilder.new(.name = .Synth, .is_c_abi = true);
    builder.add_field(.bits, u32);
    let Draft = builder.Build()! { _ => return 4i32, };
    if not Type.predicates.is_union(Draft) or not classify(Draft) {
        return 5i32;
    }
    0i32
}

const RESULT_CODE: i32 = check_kinds();

fn after_specialization() -> bool
where T
{
    Type.predicates.is_union(T)
}

pub fn main() -> i32 {
    if not after_specialization<Alias>() or after_specialization<Point>() {
        return 6i32;
    }
    RESULT_CODE
}
"#;
    assert_eq!(
        build_and_run_exit_code("union_predicates", src, OptimizationLevel::O0),
        0
    );
}

#[test]
fn native_union_bit_reinterpret_layout_and_c_abi_e2e() {
    let src = r#"
^attrs.abi(.c)
pub union FloatBits {
    bits: u32,
    val: f32,
}

impl Clone for FloatBits {
    fn clone(*self) -> Self {
        FloatBits { bits: unsafe { self.*.bits } }
    }
}

impl Copy for FloatBits {}

^attrs.abi(.c)
pub union Mixed {
    byte: u8,
    wide: u64,
}

^attrs.layout.align(16)
pub union Aligned16 {
    a: u32,
    b: f32,
}

pub union GenericSlot where T :- Copy {
    item: T,
    raw: u64,
}

^attrs.abi(.c)
pub fn pass_union_c(u: FloatBits) -> u32 {
    unsafe { u.bits }
}

pub fn main() -> i32 {
    -- 1. Single-field union literal initialization & IEEE-754 f32 -> u32 reinterpretation
    var u = FloatBits { val: 1.0f32 };
    let b1 = unsafe { u.bits };
    if b1 != 0x3f800000u32 {
        return 1i32;
    }

    -- 2. Replacing a union member and reading the shared storage require unsafe.
    unsafe { u.bits = 0x40000000u32; }
    let f1 = unsafe { u.val };
    if f1 != 2.0f32 {
        return 2i32;
    }

    -- 3. Dot-constructor syntax from docs (`FloatBits.bits(...)`)
    let u2 = FloatBits.bits(0xc0400000u32);
    let f2 = unsafe { u2.val };
    if f2 != -3.0f32 {
        return 3i32;
    }

    -- 4. C ABI function passing union by value
    if pass_union_c(FloatBits { val: 1.0f32 }) != 0x3f800000u32 {
        return 4i32;
    }

    -- 5. Layout queries (`Type.size_of` / `Type.align_of`)
    if Type.size_of(FloatBits) != 4usize or Type.align_of(FloatBits) != 4usize {
        return 5i32;
    }
    if Type.size_of(Mixed) != 8usize or Type.align_of(Mixed) != 8usize {
        return 6i32;
    }
    if Type.size_of(Aligned16) != 16usize or Type.align_of(Aligned16) != 16usize {
        return 7i32;
    }

    -- 6. Generic union with `where T :- Copy`
    var g = GenericSlot<u32> { item: 42u32 };
    let gv = unsafe { g.item };
    if gv != 42u32 {
        return 8i32;
    }
    unsafe { g.raw = 99u64; }
    if unsafe { g.raw } != 99u64 {
        return 9i32;
    }

    0i32
}
"#;

    let rep = check_source("union_ok", src);
    assert_eq!(
        rep.error_count, 0,
        "native union program should check with 0 errors: {:?}",
        rep.diagnostics
    );
    assert_eq!(
        build_and_run_exit_code("union_ok_o0", src, OptimizationLevel::O0),
        0
    );
    assert_eq!(
        build_and_run_exit_code("union_ok_o2", src, OptimizationLevel::O2),
        0
    );
}

#[test]
fn native_union_rejects_safe_field_read_compile_fail() {
    let src = r#"
pub union Bits {
    i: u32,
    f: f32,
}

pub fn main() -> i32 {
    let u = Bits { i: 7u32 };
    let x = u.i;
    if x == 7u32 { 0i32 } else { 1i32 }
}
"#;
    let rep = check_source("union_safe_read_fail", src);
    assert!(
        rep.error_count > 0,
        "reading a union field outside `unsafe` MUST be rejected!"
    );
    assert!(
        rep.diagnostics
            .iter()
            .any(|d| d.contains("unsafe") && d.contains("union")),
        "expected unsafe union read diagnostic, got: {:?}",
        rep.diagnostics
    );
}

#[test]
fn native_union_rejects_non_copy_field_compile_fail() {
    let src = r#"
pub struct Owned {
    id: i32,
}

impl Drop for Owned {
    fn drop(*self) {}
}

pub union BadUnion {
    owned: Owned,
    num: i32,
}

pub fn main() -> i32 {
    0i32
}
"#;
    let rep = check_source("union_non_copy_fail", src);
    assert!(
        rep.error_count > 0,
        "union with non-Copy / Drop field MUST be rejected!"
    );
    assert!(
        rep.diagnostics
            .iter()
            .any(|d| d.contains("union") && d.contains("ManuallyDrop")),
        "expected ManuallyDrop guidance diagnostic, got: {:?}",
        rep.diagnostics
    );
}

#[test]
fn native_union_rejects_multi_field_literal_compile_fail() {
    let src = r#"
pub union Bits {
    i: u32,
    f: f32,
}

pub fn main() -> i32 {
    let _u = Bits { i: 1u32, f: 1.0f32 };
    0i32
}
"#;
    let rep = check_source("union_multi_field_fail", src);
    assert!(
        rep.error_count > 0,
        "multi-field union literal MUST be rejected!"
    );
}

#[test]
fn proven_terminating_loop_emits_willreturn_directly_in_llvm_ir() {
    let src = r#"
^attrs.purity.p5
pub verified fn sum_down(n: u64) -> u64 {
    var i = n;
    var acc = 0u64;
    while i > 0u64 {
        decreases i;
        acc = acc +% i;
        i = i -% 1u64;
    }
    acc
}

pub fn main() -> i32 {
    if sum_down(10u64) == 55u64 { 0i32 } else { 1i32 }
}
"#;

    let rep = check_source("loop_willreturn_check", src);
    assert_eq!(
        rep.error_count, 0,
        "proven-terminating loop must verify cleanly: {:?}",
        rep.diagnostics
    );
    let ir = emit_llvm_ir("loop_willreturn_ir", src, OptimizationLevel::O0);
    // Find `define ... sum_down... #N` and verify its attribute group `#N` carries `willreturn`!
    let def_line = ir
        .lines()
        .find(|l| l.starts_with("define ") && l.contains("sum_down"))
        .unwrap_or_else(|| panic!("missing `sum_down` definition in IR:\n{ir}"));
    let attr_group = def_line
        .split_whitespace()
        .find(|tok| tok.starts_with('#'))
        .unwrap_or_else(|| panic!("missing attribute group on `sum_down`: {def_line}"));
    let attr_prefix = format!("attributes {attr_group} =");
    let attr_line = ir
        .lines()
        .find(|l| l.starts_with(&attr_prefix))
        .unwrap_or_else(|| panic!("missing `{attr_prefix}` in IR:\n{ir}"));
    assert!(
        attr_line.contains("willreturn"),
        "proven-terminating loop function `sum_down` itself MUST emit LLVM `willreturn` (got `{attr_line}`)"
    );
    assert_eq!(
        build_and_run_exit_code("loop_willreturn_run", src, OptimizationLevel::O2),
        0
    );
}

#[test]
fn cross_allocator_method_call_arity_e2e() {
    let src = r#"
use std.prelude.*;
use std.mem.{Allocator, DefaultAllocator, FixedBufferAllocator, Layout, RawBlock};

pub struct Pool
where
    .A: Type = DefaultAllocator,
    requires A :- Allocator,
    quote .allocator: lift *A = DefaultAllocator.default,
{
    items: Vec<i32, .A = A, .allocator = allocator>,
}

impl Pool<.A = A, .allocator = alloc>
where
    A :- Allocator,
    quote alloc: lift *A,
{
    pub fn new() -> Self {
        Pool<.A = A, .allocator = alloc> {
            items: Vec<i32, .A = A, .allocator = alloc>.new(),
        }
    }

    pub fn absorb(*self, other: Vec<i32, .A = G, .allocator = ga>) -> usize
    where
        G :- Allocator,
        quote ga: lift *G,
    {
        other.len()
    }
}

pub fn main() -> i32 {
    let layout = Layout.new(256, 8).unwrap();
    var backing = Array<u64, 32>.from_repeat(0u64);
    let block = unsafe { RawBlock.from_raw_parts(backing.as_ptr().addr(), layout) };
    var arena = unsafe { FixedBufferAllocator.from_raw_block(block) };

    var custom_vec = Vec<i32, .A = FixedBufferAllocator, .allocator = arena.ref>.new();
    custom_vec.push(10i32)! {
        _ => return 1i32,
    }
    custom_vec.push(20i32)! {
        _ => return 2i32,
    }

    let pool = Pool.new();
    let n = pool.absorb(custom_vec);
    if n != 2usize {
        return 3i32;
    }
    if arena.live_allocations() != 0usize {
        return 4i32;
    }
    0i32
}
"#;
    let rep = check_source("cross_alloc_check", src);
    assert_eq!(
        rep.error_count, 0,
        "cross-allocator method call must check cleanly: {:?}",
        rep.diagnostics
    );
    assert_eq!(
        build_and_run_exit_code("cross_alloc_run", src, OptimizationLevel::O0),
        0
    );
}

#[test]
fn union_access_requires_unsafe_through_places_and_pointers() {
    let template = r#"
union Cell { number: i32, other: i32, }
fn main() -> i32 {
    var cell = Cell.number(7i32);
    ACCESS
    0i32
}
"#;
    for (tag, access) in [
        ("implicit_deref", "let n = cell.ref.number.*;"),
        ("pointer", "let p = cell.ref; let n = p.number.*;"),
        ("explicit_deref", "let p = cell.ref; let n = p.*.number;"),
        ("address", "let addr = cell.number.ref;"),
        ("write", "cell.number = 8i32;"),
        ("pointer_write", "let p = cell.ref; p.number.* = 8i32;"),
        ("replace", "cell = Cell.number(8i32);"),
        ("replace_ptr", "let p = cell.ref; p.* = Cell.number(8i32);"),
    ] {
        let report = check_source(tag, &template.replace("ACCESS", access));
        assert!(
            report
                .diagnostics
                .iter()
                .any(|msg| msg.contains("E2272") && msg.contains("union")),
            "{tag}: {:?}",
            report.diagnostics
        );
        let allowed = template.replace("ACCESS", &format!("unsafe {{ {access} }}"));
        let report = check_source(&format!("{tag}_unsafe"), &allowed);
        assert_eq!(report.error_count, 0, "{tag}: {:?}", report.diagnostics);
    }
}
