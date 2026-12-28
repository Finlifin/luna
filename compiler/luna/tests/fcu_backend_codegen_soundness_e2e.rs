//! End-to-end backend codegen soundness regression suite:
//! - Issue 0197: `StorePlace` emits `align 1` stores for `^attrs.layout.byte` packed structs
//!   (direct `Simd`/`u128` fields, nested fields, and bit-packed subfields).
//! - Issue 0202: Cross-allocator method env-param delivery matches declared quotes by name
//!   without mis-mapping receiver allocator to static method allocator.
//! - Issue 0208: Enums with ZST `Drop` payloads compile cleanly without invalid `i8` GEP
//!   and invoke `Drop` glue exactly once.
//! - Issue 0247 (backend half): `unsafe` by-value and `*union` struct pattern destructuring
//!   projects byte offset 0 rather than OOB struct GEP or compiler segfault.
//! - Issue 0283: `^attrs.packed.bit` structs treat `BitVec<0>` fields as no-ops, unwrap
//!   `newtype` over floats cleanly, and handle `*BitPacked` pointer field reads/writes.
//! - Issue 0292: `emit_const_term_val` faithfully encodes `const` payload enums, `const`
//!   `Array<T, N>`, `const` `ErrorResult`s, and `const` anonymous records.

mod common;

use common::native_cache_dir as shared_cache_dir;
use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

use fcu_iir::{LtoMode, OptimizationLevel};
use luna::fcu_driver::{FcuBuildOptions, build_path_fcu, emit_artifact_path_fcu};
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
            "luna_fcu_backend_snd_{tag}_{}_{id}",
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

#[test]
fn issue_0197_store_place_byte_packed_simd_u128_and_nested_uses_align_1() {
    let src = r#"
use std.simd.Simd;

^attrs.layout.byte
struct PackedU128 {
    tag: u8,
    v: u128,
}

^attrs.layout.byte
struct PackedSimd {
    tag: u8,
    v: Simd<i32, 8>,
}

struct Inner {
    x: u64,
    y: u64,
}

^attrs.layout.byte
struct PackedOuter {
    tag: u8,
    inner: Inner,
}

^attrs.compilation.inline_never
pub fn write_packed_simd(x: Simd<i32, 8>) -> i32 {
    var s = PackedSimd { tag: 1u8, v: Simd<i32, 8>.splat(0) };
    s.v = x;
    let out = s.v;
    out.to_array()[0usize].*
}

^attrs.compilation.inline_never
pub fn write_packed_u128(x: u128) -> u128 {
    var s = PackedU128 { tag: 1u8, v: 0u128 };
    s.v = x;
    s.v
}

^attrs.compilation.inline_never
pub fn write_packed_nested(v: u64) -> u64 {
    var s = PackedOuter { tag: 1u8, inner: Inner { x: 0u64, y: 0u64 } };
    s.inner.x = v;
    s.inner.x
}

pub fn main() -> i32 {
    let v = Simd<i32, 8>.splat(42);
    let r = write_packed_simd(v);
    let u = write_packed_u128(123u128);
    let n = write_packed_nested(99u64);
    if r == 42 and u == 123u128 and n == 99u64 { 42 } else { 1 }
}
"#;

    let ir = emit_llvm_ir("issue_0197_ir", src, OptimizationLevel::O0);
    assert!(
        ir.contains(", ptr %place_gep, align 1"),
        "StorePlace into byte-packed struct must emit align 1 stores:\n{ir}"
    );
    assert!(
        !ir.contains(", ptr %place_gep, align 32")
            && !ir.contains(", ptr %place_gep, align 16")
            && !ir.contains(", ptr %place_gep1, align 8"),
        "StorePlace into byte-packed struct must never emit natural alignment > 1:\n{ir}"
    );

    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        let out = build_and_run("issue_0197", src, opt);
        assert_eq!(
            out.status.code(),
            Some(42),
            "issue_0197 failed at {opt:?}: status={} stderr={}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

#[test]
fn issue_0208_enum_with_zst_drop_payload_compiles_and_drops_cleanly() {
    let src = r#"
static var DROPS: i32 = 0i32;

struct Zst {}
impl Drop for Zst {
    fn drop(*self) {
        unsafe { DROPS = DROPS + 1i32; }
    }
}

enum E {
    A(Zst),
    B(Zst),
}

^attrs.compilation.inline_never
fn check_enum() -> i32 {
    let e = E.A(Zst {});
    e match {
        .A(_) => 10i32,
        .B(_) => 20i32,
    }
}

pub fn main() -> i32 {
    let r = check_enum();
    let d = unsafe { DROPS };
    if r == 10i32 and d == 1i32 { 42i32 } else { d }
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        let out = build_and_run("issue_0208", src, opt);
        assert_eq!(
            out.status.code(),
            Some(42),
            "issue_0208 failed at {opt:?}: status={} stderr={}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

#[test]
fn issue_0283_bit_packed_zero_width_newtype_float_and_ptr_field() {
    let src = r#"
newtype MyF32 = f32;

^attrs.packed.bit
struct BitWithZero {
    flag: bool,
    empty: BitVec<0>,
    val: u8,
}

^attrs.packed.bit
struct BitWithNewtypeFloat {
    flag: bool,
    x: MyF32,
}

^attrs.packed.bit
struct BitFlags {
    flag: bool,
    val: u8,
}

^attrs.compilation.inline_never
fn test_zero_field() -> u8 {
    let b1: BitVec<1> = 0b0;
    let z: BitVec<0> = b1[0..0];
    var s = BitWithZero { flag: true, empty: z, val: 0xFFu8 };
    s.empty = z;
    let _e = s.empty;
    s.val
}

^attrs.compilation.inline_never
fn test_newtype_float() -> i32 {
    var s = BitWithNewtypeFloat { flag: true, x: MyF32(42.0f32) };
    let f: f32 = s.x.as(f32);
    f.as(i32)
}

^attrs.compilation.inline_never
fn test_ptr_field() -> u8 {
    var bf = BitFlags { flag: true, val: 40u8 };
    let p: *BitFlags = bf.ref;
    p.val.* = 42u8;
    p.val.*
}

pub fn main() -> i32 {
    let a = test_zero_field();
    let b = test_newtype_float();
    let c = test_ptr_field();
    if a == 0xFFu8 and b == 42i32 and c == 42u8 { 42i32 } else { 1i32 }
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        let out = build_and_run("issue_0283", src, opt);
        assert_eq!(
            out.status.code(),
            Some(42),
            "issue_0283 failed at {opt:?}: status={} stderr={}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

#[test]
fn issue_0247_unsafe_union_pattern_reads_offset_zero_by_ptr_and_by_value() {
    let src = r#"
union BitPun {
    f: f64,
    bits: u64,
}

^attrs.compilation.inline_never
fn test_union_patterns() -> i32 {
    let u1 = BitPun { f: 1.0f64 };
    let by_ptr = unsafe {
        let BitPun { bits } = u1.ref;
        bits.*
    };
    let u2 = BitPun { f: 1.0f64 };
    let by_val = unsafe {
        let BitPun { bits } = u2;
        bits
    };
    let u3 = BitPun { f: 1.0f64 };
    let matched = unsafe {
        u3 match {
            BitPun { bits } => bits,
        }
    };
    let expected = 0x3FF0000000000000u64;
    if by_ptr == expected and by_val == expected and matched == expected {
        42i32
    } else {
        1i32
    }
}

pub fn main() -> i32 {
    test_union_patterns()
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        let out = build_and_run("issue_0247_backend", src, opt);
        assert_eq!(
            out.status.code(),
            Some(42),
            "issue_0247 backend failed at {opt:?}: status={} stderr={}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

#[test]
fn issue_0292_const_payload_enums_arrays_error_results_and_records() {
    let src = r#"
enum SafeVal {
    ptr(*i32),
    num(i32),
}

enum Msg {
    empty,
    num(i32),
    pair(i32, i32),
}

enum BoomErr {
    Fail(i32),
}

const C_SAFE: SafeVal = SafeVal.num(42i32);
const C_ENUM: Msg = Msg.num(42i32);
const C_PAIR: Msg = Msg.pair(10i32, 20i32);
const C_ARR: Array<i32, 3> = [11i32, 22i32, 33i32];
const C_ERR: !BoomErr i32 = error BoomErr.Fail(7i32);
const C_OK: !BoomErr i32 = 12i32;

pub fn main() -> i32 {
    let s = C_SAFE match {
        SafeVal.ptr(p) => p.*,
        SafeVal.num(v) => v,
    };
    let a = C_ENUM match {
        Msg.empty => 1i32,
        Msg.num(v) => v,
        Msg.pair(x, y) => x + y,
    };
    let b = C_PAIR match {
        Msg.empty => 2i32,
        Msg.num(v) => v,
        Msg.pair(x, y) => x + y,
    };
    let c = C_ARR[0usize].* + C_ARR[1usize].* + C_ARR[2usize].*;
    let e = C_ERR match {
        v! => 100i32 + v,
        error BoomErr.Fail(k) => k,
    };
    let ok = C_OK match {
        v! => v,
        error BoomErr.Fail(_) => 0i32,
    };
    var mask = 0i32;
    if s != 42i32 { mask = mask + 1i32; }
    if a != 42i32 { mask = mask + 2i32; }
    if b != 30i32 { mask = mask + 4i32; }
    if c != 66i32 { mask = mask + 8i32; }
    if e != 7i32 { mask = mask + 16i32; }
    if ok != 12i32 { mask = mask + 32i32; }
    if mask == 0i32 { 42i32 } else { mask }
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        let out = build_and_run("issue_0292", src, opt);
        assert_eq!(
            out.status.code(),
            Some(42),
            "issue_0292 failed at {opt:?}: status={} stderr={}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

#[test]
fn issue_0202_cross_allocator_method_preserves_receiver_allocator() {
    let handle = std::thread::Builder::new()
        .stack_size(16 * 1024 * 1024)
        .spawn(|| {
            let src = r#"
use std.collections.Vec;
use std.mem.{AllocErr, Allocator, DecideAllocErr, DefaultAllocator, Layout, RawBlock, deliver_alloc};

struct BudgetAlloc {
    remaining: usize,
}

unsafe impl Allocator for BudgetAlloc {
    fn allocate(*self, layout: Layout) -> !AllocErr RawBlock {
        if self.remaining.* == 0usize {
            return error AllocErr.OutOfMemory;
        }
        self.remaining.* = self.remaining.* - 1usize;
        DefaultAllocator.default.as(Allocator).allocate(layout)
    }

    fn allocate_zeroed(*self, layout: Layout) -> !AllocErr RawBlock {
        if self.remaining.* == 0usize {
            return error AllocErr.OutOfMemory;
        }
        self.remaining.* = self.remaining.* - 1usize;
        DefaultAllocator.default.as(Allocator).allocate_zeroed(layout)
    }

    unsafe fn deallocate(*self, block: RawBlock) {
        DefaultAllocator.default.as(Allocator).deallocate(block);
    }

    unsafe fn reallocate(*self, block: RawBlock, new_layout: Layout) -> !AllocErr RawBlock {
        if self.remaining.* == 0usize {
            return error AllocErr.OutOfMemory;
        }
        self.remaining.* = self.remaining.* - 1usize;
        DefaultAllocator.default.as(Allocator).reallocate(block, new_layout)
    }
}

struct Cell
where
    T: Type,
    .A: Type = DefaultAllocator,
    requires A :- Allocator,
    quote .allocator: lift *A = DefaultAllocator.default,
{
    value: T,
}

impl Cell<T, .A = A, .allocator = alloc>
where
    T: Type,
    A: Type,
    requires A :- Allocator,
    quote alloc: lift *A,
{
    pub fn new(value: T) -> Self {
        Cell<T, .A = A, .allocator = alloc> { value: value }
    }
}

struct Tx
where
    .A: Type = DefaultAllocator,
    requires A :- Allocator,
    quote .allocator: lift *A = DefaultAllocator.default,
{
    log: Vec<i32, .A = A, .allocator = allocator>,
}

impl Tx<.A = A, .allocator = alloc>
where
    A: Type,
    requires A :- Allocator,
    quote alloc: lift *A,
{
    pub fn new() -> Self {
        Tx<.A = A, .allocator = alloc> {
            log: Vec<i32, .A = A, .allocator = alloc>.new(),
        }
    }

    -- Exact Issue 0202 shape: receiver impl carries runtime `quote alloc: lift *A`
    -- (used in body via `self.log`), while method declares an additional `quote va: lift *VA`
    -- instantiated with `DefaultAllocator.default` and unused in body.
    ^attrs.compilation.inline_never
    pub fn write(*self, cell: *Cell<i32, .A = VA, .allocator = va>, value: i32) -> !DecideAllocErr(alloc) void
    where
        VA: Type,
        requires VA :- Allocator,
        quote va: lift *VA,
        outcomes modify(self) and modify(cell) and kill(self.log.buffer(), .heap) and system(),
    {
        let res: !AllocErr void = self.log.try_push(value);
        deliver_alloc<alloc>(res)!;
        cell.value.* = value;
    }

    ^attrs.compilation.inline_never
    pub fn read(*self, cell: *Cell<i32, .A = VA, .allocator = va>) -> i32
    where
        VA: Type,
        requires VA :- Allocator,
        quote va: lift *VA,
    {
        cell.value.*
    }
}

fn run_tx(body: %c fn(*Tx<.A = A, .allocator = allocator>) -> !AllocErr i32) -> !AllocErr i32
where
    .A: Type = DefaultAllocator,
    requires A :- Allocator,
    quote .allocator: lift *A = DefaultAllocator.default,
    c: Type.vars.Closure,
{
    var tx = Tx<.A = A, .allocator = allocator>.new();
    body(tx.ref)
}

pub fn main() -> i32 {
    var cell0 = Cell<i32>.new(10i32);
    let p0 = cell0.ref;
    var alloc = BudgetAlloc { remaining: 100usize };
    let r = run_tx<.A = BudgetAlloc, .allocator = alloc.ref>(
        |tx: *Tx<.A = BudgetAlloc, .allocator = alloc.ref>| -> !AllocErr i32 {
            tx.write(p0, 42i32)!;
            tx.read(p0)
        },
    ) match {
        v! => v,
        error _ => 1i32,
    };
    -- Confirm both result value and that BudgetAlloc (not DefaultAllocator) was actually called.
    if r == 42i32 and alloc.remaining < 100usize { 42i32 } else { 2i32 }
}
"#;
            for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
                let out = build_and_run("issue_0202", src, opt);
                assert_eq!(
                    out.status.code(),
                    Some(42),
                    "issue_0202 failed at {opt:?}: status={} stderr={}",
                    out.status,
                    String::from_utf8_lossy(&out.stderr)
                );
            }
        })
        .expect("spawn 16MB stack thread");
    handle.join().expect("issue_0202 test thread panicked");
}

#[test]
fn issue_0185_temp_drop_operand_in_null_comparison_drops_before_branch() {
    let src = r#"
static var DROPS: i32 = 0i32;

struct Track { id: i32 }
impl Drop for Track {
    fn drop(*self) {
        unsafe { DROPS = DROPS + 1i32; }
    }
}

^attrs.compilation.inline_never
fn make_track_opt(id: i32) -> ?Track {
    Track { id }
}

pub fn main() -> i32 {
    var observed_in_branch = -1i32;
    if make_track_opt(1i32) == null {
        return 99i32;
    } else {
        observed_in_branch = unsafe { DROPS };
    }
    if make_track_opt(2i32) != null {
        let mid = unsafe { DROPS };
        if observed_in_branch == 1i32 and mid == 2i32 {
            return 42i32;
        }
        return mid;
    }
    3i32
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        let out = build_and_run("issue_0185_temp_cmp", src, opt);
        assert_eq!(
            out.status.code(),
            Some(42),
            "issue_0185 temp comparison drop failed at {opt:?}: status={} stderr={}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

#[test]
fn issue_0185_borrowed_field_null_comparison_drops_exactly_once() {
    let src = r#"
static var DROPS: i32 = 0i32;

struct Track { id: i32 }
impl Drop for Track {
    fn drop(*self) {
        unsafe { DROPS = DROPS + 1i32; }
    }
}

struct Holder {
    opt: ?Track,
}

^attrs.compilation.inline_never
fn check_holder_ptr() -> i32 {
    let h = Holder { opt: Track { id: 1i32 } };
    var during = -1i32;
    unsafe {
        let p = h.opt.ref;
        if p.* == null {
            return 99i32;
        } else {
            during = DROPS;
        }
    }
    during
}

^attrs.compilation.inline_never
fn check_holder_field() -> i32 {
    let h = Holder { opt: Track { id: 2i32 } };
    var during = -1i32;
    if h.opt == null {
        return 98i32;
    } else {
        during = unsafe { DROPS };
    }
    during
}

pub fn main() -> i32 {
    let d1 = check_holder_ptr();
    let a1 = unsafe { DROPS };
    if d1 != 0i32 or a1 != 1i32 {
        return d1 * 10i32 + a1 + 100i32;
    }
    unsafe { DROPS = 0i32; }
    let d2 = check_holder_field();
    let a2 = unsafe { DROPS };
    if d2 == 0i32 and a2 == 1i32 {
        return 42i32;
    }
    d2 * 10i32 + a2
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        let out = build_and_run("issue_0185_borrowed_field_cmp", src, opt);
        assert_eq!(
            out.status.code(),
            Some(42),
            "issue_0185 borrowed field comparison drop failed at {opt:?}: status={} stderr={}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

#[test]
fn issue_0218_construct_struct_rejects_arity_and_field_type_mismatches() {
    let src_transmute = r#"
struct PtrU64 { p: *u64 }

pub fn main() -> i32 {
    var tiny: u8 = 0x5Au8;
    let confused: PtrU64 = meta.structs.construct_struct(PtrU64, (tiny.ref,));
    let _ = confused;
    0i32
}
"#;
    let case1 = TempCase::new("issue_0218_transmute");
    let entry1 = case1.write("main.fl", src_transmute);
    let exe1 = case1.root.join("prog");
    let res1 = build_path_fcu(
        &entry1,
        &sysroot_dir(),
        shared_cache_dir(),
        &exe1,
        FcuBuildOptions {
            opt_level: OptimizationLevel::O0,
            lto_mode: LtoMode::None,
            jobs: 2,
            verify_modules: true,
            ..FcuBuildOptions::default()
        },
    );
    assert!(
        res1.is_err(),
        "construct_struct must reject *u8 -> *u64 field type mismatch"
    );

    let src_arity = r#"
struct PtrU64 { p: *u64 }

pub fn main() -> i32 {
    let uninit: PtrU64 = meta.structs.construct_struct(PtrU64, ());
    let _ = uninit;
    0i32
}
"#;
    let case2 = TempCase::new("issue_0218_arity");
    let entry2 = case2.write("main.fl", src_arity);
    let exe2 = case2.root.join("prog");
    let res2 = build_path_fcu(
        &entry2,
        &sysroot_dir(),
        shared_cache_dir(),
        &exe2,
        FcuBuildOptions {
            opt_level: OptimizationLevel::O0,
            lto_mode: LtoMode::None,
            jobs: 2,
            verify_modules: true,
            ..FcuBuildOptions::default()
        },
    );
    assert!(
        res2.is_err(),
        "construct_struct must reject wrong field arity ()"
    );

    let src_non_nominal = r#"
pub fn main() -> i32 {
    let bad: i32 = meta.structs.construct_struct(i32, (1i32,));
    bad
}
"#;
    let case3 = TempCase::new("issue_0218_non_nominal");
    let entry3 = case3.write("main.fl", src_non_nominal);
    let exe3 = case3.root.join("prog");
    let res3 = build_path_fcu(
        &entry3,
        &sysroot_dir(),
        shared_cache_dir(),
        &exe3,
        FcuBuildOptions {
            opt_level: OptimizationLevel::O0,
            lto_mode: LtoMode::None,
            jobs: 2,
            verify_modules: true,
            ..FcuBuildOptions::default()
        },
    );
    assert!(
        res3.is_err(),
        "construct_struct must reject non-nominal primitive target i32"
    );
}

#[test]
fn issue_0246_aligned_newtype_no_oob_or_stack_corruption() {
    let src_ptr_nt = r#"
^attrs.layout.align(64)
newtype AlignedPtrNt64 = *u64;

impl Clone for AlignedPtrNt64 {
    fn clone(*self) -> Self {
        let p: *u64 = self.*.as(*u64);
        return p.as(AlignedPtrNt64);
    }
}
impl Copy for AlignedPtrNt64 {}

^attrs.compilation.inline_never
fn trigger_oob(p: *u64) -> u64 {
    let poison1 = [
        0x4141414141414141u64, 0x4141414141414141u64,
        0x4141414141414141u64, 0x4141414141414141u64,
        0x4141414141414141u64, 0x4141414141414141u64,
        0x4141414141414141u64, 0x4141414141414141u64,
    ];
    let nt_arr = [p.as(AlignedPtrNt64), p.as(AlignedPtrNt64)];
    let poison2 = [
        0x4141414141414141u64, 0x4141414141414141u64,
        0x4141414141414141u64, 0x4141414141414141u64,
        0x4141414141414141u64, 0x4141414141414141u64,
        0x4141414141414141u64, 0x4141414141414141u64,
    ];
    let s = nt_arr.as_slice();
    let p0 = unsafe { s[0].as(usize) };
    let p1 = unsafe { s[1].as(usize) };
    if p0 % 64usize != 0usize or (p1 - p0) != 64usize {
        return 99u64;
    }
    let val_ptr: *u64 = s[1].*.as(*u64);
    return val_ptr.* + poison1[0].* - poison2[0].*;
}

pub fn main() -> i32 {
    var x: u64 = 42u64;
    return trigger_oob(x.ref).as(i32);
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        let out = build_and_run("issue_0246_ptr_nt", src_ptr_nt, opt);
        assert_eq!(
            out.status.code(),
            Some(42),
            "issue_0246 AlignedPtrNt64 failed at {opt:?}: status={} stderr={}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        );
    }

    let src_byte_nt = r#"
^attrs.layout.align(32)
newtype AlignedByte32 = u8;

impl Clone for AlignedByte32 {
    fn clone(*self) -> Self {
        return self.*.as(u8).as(AlignedByte32);
    }
}
impl Copy for AlignedByte32 {}

^attrs.compilation.inline_never
fn trigger_stack_corruption() -> i32 {
    var guard1: u64 = 0x1111111111111111u64;
    var guard2: u64 = 0x2222222222222222u64;
    var nt_arr = [1u8.as(AlignedByte32), 2u8.as(AlignedByte32)];
    var guard3: u64 = 0x3333333333333333u64;
    var guard4: u64 = 0x4444444444444444u64;
    var guard5: u64 = 0x5555555555555555u64;
    var guard6: u64 = 0x6666666666666666u64;
    var s = nt_arr.as_slice();
    s[1].* = 0xFFu8.as(AlignedByte32);
    let raw_1: u8 = nt_arr[1].*.as(u8);
    let intact = guard1 == 0x1111111111111111u64
        and guard2 == 0x2222222222222222u64
        and guard3 == 0x3333333333333333u64
        and guard4 == 0x4444444444444444u64
        and guard5 == 0x5555555555555555u64
        and guard6 == 0x6666666666666666u64;
    if raw_1 == 0xFFu8 and intact {
        return 42i32;
    }
    1i32
}

pub fn main() -> i32 {
    trigger_stack_corruption()
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        let out = build_and_run("issue_0246_byte_nt", src_byte_nt, opt);
        assert_eq!(
            out.status.code(),
            Some(42),
            "issue_0246 AlignedByte32 stack guard failed at {opt:?}: status={} stderr={}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

#[test]
fn target_stride_and_address_arithmetic_preserve_boundaries() {
    let src = r#"
struct Empty {}
^attrs.layout.align(32)
struct Padded { value: u8 }

pub fn main() -> i32 {
    let top = builtin.mem.usize_max();
    if top != usize.MAX { return 1i32; }
    if builtin.mem.checked_add_usize(top, 1usize).is_some() { return 2i32; }
    if builtin.mem.checked_add_usize(top - 1usize, 1usize) != top { return 3i32; }
    if builtin.mem.checked_stride_of(Empty) != 0usize { return 4i32; }
    if builtin.mem.stride_of(Padded) != 32usize { return 5i32; }
    if builtin.mem.checked_stride_of(Padded) != 32usize { return 6i32; }
    if builtin.mem.align_up_usize(top, 2usize).is_some() { return 7i32; }
    if builtin.mem.checked_mul_usize(top, 2usize).is_some() { return 8i32; }
    if builtin.mem.checked_mul_usize(top, 0usize) != 0usize { return 9i32; }
    if builtin.mem.checked_mul_usize(0usize, top) != 0usize { return 10i32; }
    if builtin.mem.checked_mul_usize(top, 1usize) != top { return 11i32; }
    let limit = top / 3usize;
    if builtin.mem.checked_mul_usize(limit, 3usize) != top { return 12i32; }
    if builtin.mem.checked_mul_usize(limit + 1usize, 3usize).is_some() { return 13i32; }
    if builtin.mem.checked_mul_usize(2usize, top).is_some() { return 14i32; }
    42i32
}
"#;
    for opt in [
        OptimizationLevel::O0,
        OptimizationLevel::O1,
        OptimizationLevel::O2,
    ] {
        let out = build_and_run("target_stride", src, opt);
        assert_eq!(out.status.code(), Some(42), "{opt:?}: {out:?}");
    }
}

#[test]
fn issue_0246_aligned_enum_layout_stride_and_match_parity() {
    let src = r#"
^attrs.layout.align(32)
enum AlignedTagged {
    a(u8),
    b(u16),
}

^attrs.layout.align(64)
enum AlignedUnit {
    first,
    second,
    third,
}

struct SmallPair { x: u8, y: u8 }

^attrs.layout.align(32)
enum AlignedSingleScalar {
    only(u16),
}

^attrs.layout.align(32)
enum AlignedSingleStruct {
    only(SmallPair),
}

^attrs.compilation.inline_never
fn check_tagged() -> i32 {
    let arr = [AlignedTagged.a(10u8), AlignedTagged.b(32u16)];
    let p0 = unsafe { arr[0].as(usize) };
    let p1 = unsafe { arr[1].as(usize) };
    let stride = builtin.mem.stride_of(AlignedTagged);
    let align = builtin.mem.align_of(AlignedTagged);
    if align != 32usize or stride != 32usize or p0 % 32usize != 0usize or (p1 - p0) != stride {
        return 1i32;
    }
    let s = arr.as_slice();
    let v0 = s[0] match {
        .a(x) => x.*.as(i32),
        .b(y) => y.*.as(i32),
    };
    let v1 = s[1] match {
        .a(x) => x.*.as(i32),
        .b(y) => y.*.as(i32),
    };
    if v0 + v1 == 42i32 { 0i32 } else { 2i32 }
}

^attrs.compilation.inline_never
fn check_unit() -> i32 {
    let arr = [AlignedUnit.first, AlignedUnit.third];
    let p0 = unsafe { arr[0].as(usize) };
    let p1 = unsafe { arr[1].as(usize) };
    let stride = builtin.mem.stride_of(AlignedUnit);
    let align = builtin.mem.align_of(AlignedUnit);
    if align != 64usize or stride != 64usize or p0 % 64usize != 0usize or (p1 - p0) != stride {
        return 10i32;
    }
    let u = AlignedUnit.second;
    let code = u match {
        .first => 1i32,
        .second => 2i32,
        .third => 3i32,
    };
    let s = arr.as_slice();
    let c1 = s[1] match {
        .first => 1i32,
        .second => 2i32,
        .third => 3i32,
    };
    if code == 2i32 and c1 == 3i32 { 0i32 } else { 11i32 }
}

^attrs.compilation.inline_never
fn check_single() -> i32 {
    let a1 = [AlignedSingleScalar.only(7u16), AlignedSingleScalar.only(13u16)];
    let p0 = unsafe { a1[0].as(usize) };
    let p1 = unsafe { a1[1].as(usize) };
    let st1 = builtin.mem.stride_of(AlignedSingleScalar);
    if builtin.mem.align_of(AlignedSingleScalar) != 32usize or st1 != 32usize or (p1 - p0) != st1 {
        return 20i32;
    }
    let v1 = AlignedSingleScalar.only(15u16) match {
        .only(x) => x.as(i32),
    };
    let a2 = [
        AlignedSingleStruct.only(SmallPair { x: 1u8, y: 2u8 }),
        AlignedSingleStruct.only(SmallPair { x: 3u8, y: 4u8 }),
    ];
    let q0 = unsafe { a2[0].as(usize) };
    let q1 = unsafe { a2[1].as(usize) };
    let st2 = builtin.mem.stride_of(AlignedSingleStruct);
    if builtin.mem.align_of(AlignedSingleStruct) != 32usize or st2 != 32usize or (q1 - q0) != st2 {
        return 21i32;
    }
    let v2 = AlignedSingleStruct.only(SmallPair { x: 10u8, y: 17u8 }) match {
        .only(p) => p.x.as(i32) + p.y.as(i32),
    };
    if v1 + v2 == 42i32 { 0i32 } else { 22i32 }
}

pub fn main() -> i32 {
    let r1 = check_tagged();
    if r1 != 0i32 { return r1; }
    let r2 = check_unit();
    if r2 != 0i32 { return r2; }
    let r3 = check_single();
    if r3 != 0i32 { return r3; }
    42i32
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        let out = build_and_run("issue_0246_enum_align", src, opt);
        assert_eq!(
            out.status.code(),
            Some(42),
            "issue_0246 aligned enum parity failed at {opt:?}: status={} stderr={}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

#[test]
fn dr0015_volatile_field_and_newtype_emit_volatile_ir_without_nosync_or_readonly() {
    let src = r#"
struct MmioReg {
    ^attrs.mem.volatile
    ctrl: u32,
}

^attrs.mem.volatile
newtype Reg32 = u32;

impl Clone for Reg32 {
    fn clone(*self) -> Self {
        self.*.as(u32).as(Reg32)
    }
}
impl Copy for Reg32 {}

^attrs.abi(.c)
pub fn touch_volatile_field(r: *MmioReg) -> u32 {
    r.ctrl.* = 1u32;
    r.ctrl.* = 2u32;
    r.ctrl.*
}

^attrs.abi(.c)
pub fn touch_volatile_newtype(p: *Reg32) -> u32 {
    p.* = 1u32.as(Reg32);
    p.* = 2u32.as(Reg32);
    p.*.as(u32)
}

pub fn main() -> i32 {
    var r = MmioReg { ctrl: 0u32 };
    var n = 0u32.as(Reg32);
    let a = touch_volatile_field(r.ref);
    let b = touch_volatile_newtype(n.ref);
    if a == 2u32 and b == 2u32 { 42i32 } else { 1i32 }
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        let ir = emit_llvm_ir("dr0015_volatile_ir", src, opt);
        for fn_name in ["touch_volatile_field", "touch_volatile_newtype"] {
            let needle = format!("@{fn_name}(");
            let mut line_start = None;
            let mut offset = 0usize;
            for line in ir.split_inclusive('\n') {
                if line.starts_with("define ") && line.contains(&needle) {
                    line_start = Some(offset);
                    break;
                }
                offset += line.len();
            }
            let line_start = line_start
                .unwrap_or_else(|| panic!("[{opt:?}] missing define @{fn_name} in LLVM IR:\n{ir}"));
            let body_end = ir[line_start..]
                .find("\n}")
                .map_or(ir.len(), |i| line_start + i + 2);
            let fn_ir = &ir[line_start..body_end];
            assert!(
                fn_ir.contains("store volatile i32 1"),
                "[{opt:?}] @{fn_name} dropped first volatile write:\n{fn_ir}"
            );
            assert!(
                fn_ir.contains("store volatile i32 2"),
                "[{opt:?}] @{fn_name} dropped second volatile write:\n{fn_ir}"
            );
            assert!(
                fn_ir.contains("load volatile i32"),
                "[{opt:?}] @{fn_name} dropped volatile load:\n{fn_ir}"
            );
            let header = fn_ir.lines().next().unwrap_or("");
            assert!(
                !header.contains("readonly"),
                "[{opt:?}] @{fn_name} must not have readonly param attr:\n{header}"
            );
            // Resolve `#N` attribute group on the function header, if present.
            if let Some(hash_pos) = header.rfind('#') {
                let grp_id: String = header[hash_pos..]
                    .chars()
                    .take_while(|c| *c == '#' || c.is_ascii_digit())
                    .collect();
                let grp_prefix = format!("attributes {grp_id} =");
                if let Some(grp_line) = ir.lines().find(|l| l.starts_with(&grp_prefix)) {
                    assert!(
                        !grp_line.contains("nosync")
                            && !grp_line.contains("memory(none)")
                            && !grp_line.contains("memory(read")
                            && !grp_line.contains("memory(argmem: read)"),
                        "[{opt:?}] @{fn_name} has forbidden purity attr in {grp_line}"
                    );
                }
            }
        }
    }
}

#[test]
fn dr0017_target_feature_suppresses_incompatible_cross_boundary_inlining() {
    let src = r#"
^attrs.compilation.target_feature("+avx2")
^attrs.abi(.c)
pub fn avx2_step(x: i32) -> i32 {
    x + 7i32
}

^attrs.abi(.c)
pub fn baseline_caller(x: i32) -> i32 {
    unsafe { avx2_step(x) }
}

^attrs.compilation.target_feature("+avx2,+fma")
^attrs.abi(.c)
pub fn avx2_superset_caller(x: i32) -> i32 {
    unsafe { avx2_step(x) }
}

pub fn main() -> i32 {
    baseline_caller(35i32)
}
"#;
    let case = TempCase::new("dr0017_inline_suppress");
    let entry = case.write("main.fl", src);
    let bytes = emit_artifact_path_fcu(
        &entry,
        &sysroot_dir(),
        shared_cache_dir(),
        FcuBuildOptions {
            opt_level: OptimizationLevel::O2,
            lto_mode: LtoMode::None,
            jobs: 2,
            verify_modules: true,
            target_triple: Some("x86_64-unknown-linux-gnu".to_owned()),
            ..FcuBuildOptions::default()
        },
        SingleModuleArtifact::LlvmIr,
    )
    .unwrap_or_else(|e| panic!("[dr0017_inline_suppress O2] emit LLVM IR failed: {e}"));
    let ir = String::from_utf8(bytes).expect("LLVM IR is valid UTF-8");
    let def_start = ir
        .find("@baseline_caller(")
        .unwrap_or_else(|| panic!("missing @baseline_caller in LLVM IR:\n{ir}"));
    let body_end = ir[def_start..]
        .find("\n}")
        .map_or(ir.len(), |i| def_start + i + 2);
    let caller_ir = &ir[def_start..body_end];
    assert!(
        caller_ir.contains("@avx2_step("),
        "baseline_caller must NOT inline +avx2 callee @avx2_step at -O2:\n{caller_ir}"
    );
    let sup_start = ir
        .find("@avx2_superset_caller(")
        .unwrap_or_else(|| panic!("missing @avx2_superset_caller in LLVM IR:\n{ir}"));
    let sup_end = ir[sup_start..]
        .find("\n}")
        .map_or(ir.len(), |i| sup_start + i + 2);
    let sup_ir = &ir[sup_start..sup_end];
    assert!(
        !sup_ir.contains("@avx2_step("),
        "avx2_superset_caller (+avx2,+fma) should remain eligible to inline +avx2 @avx2_step at -O2:\n{sup_ir}"
    );
}

#[test]
fn dr0013_issue_0120_specialization_and_drop_do_not_inherit_blanket_memory_none_or_readonly() {
    let src = r#"
use std.sync.atomics.{AtomicU64, AtomicOrdering, static_atomic_u64};

static COUNTER: AtomicU64 = static_atomic_u64(0u64);

trait Act {
    fn run() -> i32;
}
impl Act for T where T {
    fn run() -> i32 { 1i32 }
}
impl Act for u64 {
    fn run() -> i32 {
        let _ = COUNTER.fetch_add(20u64, AtomicOrdering.relaxed);
        1i32
    }
}

trait Touch {
    fn touch(p: *Self) -> i32;
}
impl Touch for T where T {
    fn touch(p: *Self) -> i32 {
        let _ = p;
        0i32
    }
}
impl Touch for u64 {
    fn touch(p: *u64) -> i32 {
        p.* = 21u64;
        1i32
    }
}

struct DropBump {
    delta: u64,
}
impl Drop for DropBump {
    fn drop(*self) {
        let _ = COUNTER.fetch_add(self.delta.*, AtomicOrdering.relaxed);
    }
}

^attrs.compilation.inline_never
fn call_act() -> i32 where T {
    T.as(Act).run()
}

^attrs.compilation.inline_never
fn wrapper_act() -> i32 {
    let _ = call_act<u64>();
    0i32
}

^attrs.compilation.inline_never
fn call_touch(p: *T) -> i32 where T {
    T.as(Touch).touch(p)
}

^attrs.compilation.inline_never
fn consume_generic(x: T) -> i32 where T {
    let _ = x;
    0i32
}

pub fn main() -> i32 {
    let _ = wrapper_act();
    var slot: u64 = 0u64;
    let _ = call_touch(slot.ref);
    let _ = consume_generic(DropBump { delta: 1u64 });
    let c = COUNTER.load(AtomicOrdering.relaxed);
    (c + slot).as(i32)
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        let out = build_and_run("dr0013_issue_0120", src, opt);
        assert_eq!(
            out.status.code(),
            Some(42),
            "DR-0013 / issue_0120 specialization/drop summary test failed at {opt:?}: status={} stderr={}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

#[test]
fn issue_0207_i686_linux_layout_matches_llvm_datalayout() {
    let src = r#"
struct Pair64 {
    tag: u8,
    val: u64,
}

struct PairF64 {
    tag: u8,
    val: f64,
}

const SZ_U64_STRUCT: usize = Type.size_of(Pair64);
const AL_U64_STRUCT: usize = Type.align_of(Pair64);
const AL_U64: usize = Type.align_of(u64);
const SZ_F64_STRUCT: usize = Type.size_of(PairF64);
const AL_F64_STRUCT: usize = Type.align_of(PairF64);
const AL_F64: usize = Type.align_of(f64);

^attrs.abi(.c)
pub fn layout_code() -> i32 {
    (SZ_U64_STRUCT * 10000usize
        + AL_U64_STRUCT * 1000usize
        + AL_U64 * 100usize
        + SZ_F64_STRUCT * 10usize
        + AL_F64_STRUCT
        + AL_F64)
        .as(i32)
}

^attrs.abi(.c)
pub fn u64_field_offset(p: *Pair64) -> usize {
    let base = unsafe { builtin.mem.ptr_addr(p) };
    let fptr = unsafe { builtin.mem.ptr_addr(p.val) };
    fptr - base
}

^attrs.abi(.c)
pub fn f64_field_offset(p: *PairF64) -> usize {
    let base = unsafe { builtin.mem.ptr_addr(p) };
    let fptr = unsafe { builtin.mem.ptr_addr(p.val) };
    fptr - base
}

pub fn main() -> i32 {
    var x = Pair64 { tag: 1u8, val: 2u64 };
    var y = PairF64 { tag: 1u8, val: 2.0f64 };
    layout_code() + u64_field_offset(x.ref).as(i32) + f64_field_offset(y.ref).as(i32)
}
"#;
    let case = TempCase::new("issue_0207_i686");
    let entry = case.write("main.fl", src);
    let bytes = emit_artifact_path_fcu(
        &entry,
        &sysroot_dir(),
        shared_cache_dir(),
        FcuBuildOptions {
            opt_level: OptimizationLevel::O2,
            lto_mode: LtoMode::None,
            jobs: 2,
            verify_modules: true,
            target_triple: Some("i686-unknown-linux-gnu".to_owned()),
            ..FcuBuildOptions::default()
        },
        SingleModuleArtifact::LlvmIr,
    )
    .unwrap_or_else(|e| panic!("[issue_0207 i686 O2] emit LLVM IR failed: {e}"));
    let ir = String::from_utf8(bytes).expect("LLVM IR is valid UTF-8");
    assert!(
        ir.contains("target triple = \"i686-unknown-linux-gnu\""),
        "expected i686 target triple in IR:\n{ir}"
    );
    // 12 * 10000 + 4 * 1000 + 4 * 100 + 12 * 10 + 4 + 4 = 124528
    assert!(
        ir.contains("ret i32 124528"),
        "expected i686 layout_code() == 124528 (size=12, align=4 for Pair64 & PairF64), got:\n{ir}"
    );
    for fn_name in ["u64_field_offset", "f64_field_offset"] {
        let needle = format!("@{fn_name}(");
        let mut line_start = None;
        let mut offset = 0usize;
        for line in ir.split_inclusive('\n') {
            if line.starts_with("define ") && line.contains(&needle) {
                line_start = Some(offset);
                break;
            }
            offset += line.len();
        }
        let line_start =
            line_start.unwrap_or_else(|| panic!("missing define @{fn_name} in IR:\n{ir}"));
        let body_end = ir[line_start..]
            .find("\n}")
            .map_or(ir.len(), |i| line_start + i + 2);
        let fn_ir = &ir[line_start..body_end];
        assert!(
            fn_ir.contains("ret i32 4"),
            "expected LLVM i686 {fn_name} to fold to exact offset 4 matching Flurry layout:\n{fn_ir}"
        );
    }
}

#[test]
fn issue_0198_field_level_align_layout_offset_and_runtime_parity() {
    // Regression for #0198: field-level `^attrs.layout.align(N)` must raise the
    // field's offset, runtime pointer alignment, and enclosing struct/union alignment
    // identically across comptime reflection, IIR layout folding, LLVM struct lowering
    // (including fields following an over-aligned field, pattern matching, const/static
    // initializers, array strides, and structural pattern-enum niches), and C ABI.
    let src = r#"
struct FieldAligned {
    tag: u8,
    ^attrs.layout.align(64)
    val: u64,
}

struct ThreeFields {
    tag: u8,
    ^attrs.layout.align(64)
    val: u64,
    tail: u8,
}

struct FirstAligned {
    ^attrs.layout.align(32)
    head: u16,
    tail: u8,
}

^attrs.layout.base_type(u8)
enum MiniState {
    idle = 0b0000_0001,
    busy = 0b0000_0010,
}

struct WithNiche {
    tag: u8,
    ^attrs.layout.align(32)
    state: MiniState,
    tail: u8,
}

const CONST_THREE: ThreeFields = ThreeFields { tag: 7u8, val: 99u64, tail: 13u8 };

fn check_match(x: ThreeFields) -> i32 {
    x match {
        ThreeFields { tag, val, tail } => {
            if tag == 7u8 and val == 99u64 and tail == 13u8 {
                0i32
            } else {
                20i32
            }
        }
    }
}

fn check_niche(opt: ?WithNiche) -> i32 {
    opt match {
        null => 1i32,
        w? => {
            if w.tag == 5u8 and w.tail == 9u8 {
                w.state match {
                    .busy => 2i32,
                    .idle => 30i32,
                }
            } else {
                31i32
            }
        }
    }
}

pub fn main() -> i32 {
    -- 1. Comptime/IIR layout reflection parity
    if Type.align_of(FieldAligned) != 64usize or Type.size_of(FieldAligned) != 128usize {
        return 1i32;
    }
    if Type.align_of(ThreeFields) != 64usize or Type.size_of(ThreeFields) != 128usize {
        return 2i32;
    }
    if Type.align_of(FirstAligned) != 32usize or Type.size_of(FirstAligned) != 32usize {
        return 3i32;
    }
    if builtin.mem.stride_of(FirstAligned) != 32usize {
        return 4i32;
    }
    if Type.align_of(WithNiche) != 32usize or Type.size_of(WithNiche) != 64usize {
        return 5i32;
    }
    if Type.size_of(?WithNiche) != 64usize or Type.align_of(?WithNiche) != 32usize {
        return 6i32;
    }

    -- 2. Runtime field offsets, pointer alignment, mutation, and reads
    var fa = FieldAligned { tag: 1u8, val: 77u64 };
    let fa_base = unsafe { builtin.mem.ptr_addr(fa.ref) };
    let fa_val = unsafe { builtin.mem.ptr_addr(fa.val.ref) };
    if fa_base % 64usize != 0usize or fa_val % 64usize != 0usize {
        return 7i32;
    }
    if fa_val - fa_base != 64usize {
        return 8i32;
    }

    var tf = ThreeFields { tag: 3u8, val: 11u64, tail: 5u8 };
    tf.tag = 7u8;
    tf.val = 99u64;
    tf.tail = 13u8;
    let tf_base = unsafe { builtin.mem.ptr_addr(tf.ref) };
    let tf_val = unsafe { builtin.mem.ptr_addr(tf.val.ref) };
    let tf_tail = unsafe { builtin.mem.ptr_addr(tf.tail.ref) };
    if tf_base % 64usize != 0usize or tf_val % 64usize != 0usize {
        return 9i32;
    }
    if tf_val - tf_base != 64usize {
        return 10i32;
    }
    -- Crucial: tail follows val directly at 64 + 8 = 72 (not 128).
    if tf_tail - tf_base != 72usize {
        return 11i32;
    }
    if tf.tag != 7u8 or tf.val != 99u64 or tf.tail != 13u8 {
        return 12i32;
    }

    -- 3. Pattern match + const initializer parity
    let m1 = check_match(tf);
    if m1 != 0i32 {
        return m1;
    }
    let m2 = check_match(CONST_THREE);
    if m2 != 0i32 {
        return m2 + 1i32;
    }

    -- 4. Leading over-aligned field + array element stride parity
    var arr = [
        FirstAligned { head: 100u16, tail: 1u8 },
        FirstAligned { head: 200u16, tail: 2u8 },
    ];
    let a0 = unsafe { builtin.mem.ptr_addr(arr[0usize]) };
    let a0_head = unsafe { builtin.mem.ptr_addr(arr[0usize].head) };
    let a0_tail = unsafe { builtin.mem.ptr_addr(arr[0usize].tail) };
    let a1 = unsafe { builtin.mem.ptr_addr(arr[1usize]) };
    if a0 % 32usize != 0usize or a1 % 32usize != 0usize {
        return 13i32;
    }
    if a0_head - a0 != 0usize or a0_tail - a0 != 2usize or a1 - a0 != 32usize {
        return 14i32;
    }
    if arr[0usize].head.* != 100u16 or arr[0usize].tail.* != 1u8 or arr[1usize].head.* != 200u16 or arr[1usize].tail.* != 2u8 {
        return 15i32;
    }

    -- 5. Structural pattern-enum niche following an over-aligned field
    let opt_none: ?WithNiche = null;
    let opt_some: ?WithNiche = WithNiche { tag: 5u8, state: .busy, tail: 9u8 };
    if check_niche(opt_none) != 1i32 {
        return 16i32;
    }
    if check_niche(opt_some) != 2i32 {
        return 17i32;
    }

    42i32
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        let out = build_and_run("issue_0198_field_align_parity", src, opt);
        assert_eq!(
            out.status.code(),
            Some(42),
            "field-level align parity failed at {opt:?}; stderr={}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

#[test]
fn dr0016_static_rodata_constant_vs_writable_global_ir() {
    // Regression for DR-0016: pure immutable non-nominal `static` (scalars, fixed arrays,
    // tuples, optionals, records) must emit as LLVM `constant` (`.rodata`), whereas
    // `static var`, `Atomic*` / structs wrapping `Atomic*`, `^attrs.mem.volatile`, and
    // user-defined interior-mutable nominals fail closed to writable LLVM `global`s.
    let src = r#"
use std.sync.atomics.{AtomicU64, AtomicOrdering, static_atomic_u64};

struct AtomicWrap {
    cnt: AtomicU64,
}
derive std.sync.Sync for AtomicWrap;

struct UserAtomicCell {
    raw: u64,
}
unsafe impl std.sync.Sync for UserAtomicCell {}

^attrs.mem.volatile
struct MmioReg {
    bits: u32,
}
unsafe impl std.sync.Sync for MmioReg {}

static IMMUT_SCALAR: i32 = 42i32;
static IMMUT_LUT: Array<u8, 4usize> = [1u8, 2u8, 3u8, 4u8];
static var MUT_COUNTER: i32 = 5i32;
static ATOMIC_CELL: AtomicU64 = static_atomic_u64(7u64);
static ATOMIC_WRAP: AtomicWrap = AtomicWrap { cnt: static_atomic_u64(9u64) };
static USER_CELL: UserAtomicCell = UserAtomicCell { raw: 2u64 };
static VOL_REG: MmioReg = MmioReg { bits: 11u32 };

pub fn main() -> i32 {
    let a = IMMUT_SCALAR;
    let b = IMMUT_LUT[2usize].*.as(i32);
    let c = unsafe {
        MUT_COUNTER = MUT_COUNTER + 1i32;
        MUT_COUNTER
    };
    let d = ATOMIC_CELL.fetch_add(1u64, AtomicOrdering.seq_cst).as(i32);
    let e = ATOMIC_WRAP.cnt.fetch_add(1u64, AtomicOrdering.seq_cst).as(i32);
    let u = unsafe {
        builtin.atomics.atomic_store(USER_CELL.raw.ref, 4u64, 4u8);
        builtin.atomics.atomic_load(USER_CELL.raw.ref, 4u8).as(i32)
    };
    let f = VOL_REG.bits.as(i32);
    -- 42 + 3 + 6 + 7 + 9 + 4 + 11 = 82
    a + b + c + d + e + u + f
}
"#;
    let case = TempCase::new("dr0016_rodata");
    let entry = case.write("main.fl", src);
    let bytes = emit_artifact_path_fcu(
        &entry,
        &sysroot_dir(),
        shared_cache_dir(),
        FcuBuildOptions {
            opt_level: OptimizationLevel::O0,
            lto_mode: LtoMode::None,
            jobs: 2,
            verify_modules: true,
            ..FcuBuildOptions::default()
        },
        SingleModuleArtifact::LlvmIr,
    )
    .unwrap_or_else(|e| panic!("[dr0016_rodata] emit LLVM IR failed: {e}"));
    let ir = String::from_utf8(bytes).expect("LLVM IR is valid UTF-8");

    let find_global_line = |needle: &str| -> String {
        ir.lines()
            .find(|l| l.starts_with('@') && l.contains(needle) && l.contains(" = "))
            .unwrap_or_else(|| panic!("missing global matching `{needle}` in LLVM IR:\n{ir}"))
            .to_owned()
    };

    for immut_sym in ["IMMUT_SCALAR", "IMMUT_LUT"] {
        let line = find_global_line(immut_sym);
        assert!(
            line.contains(" constant "),
            "expected immutable `{immut_sym}` to be LLVM `constant` (.rodata), got:\n{line}"
        );
    }
    for writable_sym in ["MUT_COUNTER", "ATOMIC_CELL", "ATOMIC_WRAP", "USER_CELL", "VOL_REG"] {
        let line = find_global_line(writable_sym);
        assert!(
            line.contains(" global ") && !line.contains(" constant "),
            "expected writable/nominal `{writable_sym}` to be LLVM `global`, got:\n{line}"
        );
    }

    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        let out = build_and_run("dr0016_rodata_run", src, opt);
        assert_eq!(
            out.status.code(),
            Some(82),
            "DR-0016 static rodata/global runtime check failed at {opt:?}; stderr={}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

#[test]
fn atomic_store_dispatches_legal_orders_and_widens_bool() {
    let src = r#"
use std.sync.atomics.{AtomicU64, AtomicOrdering, static_atomic_u64};

static CELL: AtomicU64 = static_atomic_u64(7u64);

^attrs.abi(.c)
pub fn release_cell(x: u64) {
    CELL.store(x, AtomicOrdering.release);
}

^attrs.abi(.c)
pub fn strong_cell(x: u64) {
    CELL.store(x, AtomicOrdering.seq_cst);
}

^attrs.abi(.c)
pub fn relaxed_cell(x: u64) {
    CELL.store(x, AtomicOrdering.relaxed);
}

^attrs.abi(.c)
pub fn dynamic_cell(p: *u64, x: u64, order: u8) {
    unsafe { builtin.atomics.atomic_store(p, x, order); }
}

pub fn main() -> i32 {
    relaxed_cell(8u64);
    let r = CELL.load(AtomicOrdering.relaxed);
    release_cell(10u64);
    let a = CELL.load(AtomicOrdering.acquire);
    strong_cell(12u64);
    let s = CELL.load(AtomicOrdering.seq_cst);
    var b = false;
    unsafe { builtin.atomics.atomic_store(b.ref, true, 2u8); }
    var d = 77u64;
    dynamic_cell(d.ref, 4u64, 2u8);
    if b and r == 8u64 and a == 10u64 and s == 12u64 and d == 4u64 { 0i32 } else { 1i32 }
}
"#;
    let ir = emit_llvm_ir("atomic_store_order", src, OptimizationLevel::O0);
    for (storage, align) in [("i64", std::mem::align_of::<u64>()), ("i8", 1)] {
        for ordering in ["monotonic", "release", "seq_cst"] {
            assert!(
                ir.lines()
                    .any(|line| line.contains(&format!("store atomic {storage} "))
                        && line.contains(&format!(" {ordering}, align {align}"))),
                "missing {ordering} store for {storage}"
            );
        }
    }
    assert!(!ir.contains("store atomic i1 "));
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        let out = build_and_run("atomic_store_order", src, opt);
        assert_eq!(out.status.code(), Some(0), "{opt:?}: {:?}", out.status);
    }
}

#[test]
fn atomic_store_rejects_illegal_runtime_orders() {
    for tag in [1u8, 3, 5, 255] {
        let src = format!(
            r#"
pub fn main() -> i32 {{
    var cell = 0u64;
    unsafe {{ builtin.atomics.atomic_store(cell.ref, 7u64, {tag}u8); }}
    0i32
}}
"#
        );
        let out = build_and_run("bad_raw_store", &src, OptimizationLevel::O2);
        assert_store_trap(&out, &src);
    }
    for order in ["consume", "acquire", "acq_rel"] {
        let src = format!(
            r#"
use std.sync.atomics.{{AtomicU64, AtomicOrdering, static_atomic_u64}};
static CELL: AtomicU64 = static_atomic_u64(0u64);
pub fn main() -> i32 {{
    CELL.store(7u64, AtomicOrdering.{order});
    0i32
}}
"#
        );
        let out = build_and_run("bad_checked_store", &src, OptimizationLevel::O2);
        assert_store_trap(&out, &src);
    }
}

fn assert_store_trap(out: &Output, src: &str) {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        assert!(
            matches!(out.status.signal(), Some(4 | 5 | 6)),
            "expected an atomic order trap, got {:?} for {src}",
            out.status
        );
    }
    #[cfg(not(unix))]
    assert!(
        !out.status.success(),
        "expected an atomic order trap for {src}"
    );
}

#[test]
fn atomic_store_resolves_public_intrinsic_and_rejects_other_enums() {
    let good = r#"
pub fn main() -> i32 {
    var cell = 0u64;
    unsafe { builtin.atomics.target.Atomic.store'intrinsic(cell.ref, 19u64, 2u8); }
    cell.as(i32)
}
"#;
    let out = build_and_run("qualified_atomic_store", good, OptimizationLevel::O2);
    assert_eq!(out.status.code(), Some(19));

    let fake = r#"
pub mod unrelated {
    ^attrs.compilation.intrinsic_enum
    pub enum Atomic { store, }
}

pub fn main() -> i32 {
    var cell = 0u64;
    unsafe { unrelated.Atomic.store'intrinsic(cell.ref, 19u64, 2u8); }
    cell.as(i32)
}
"#;
    assert_rejected_store(fake, "unsupported runtime intrinsic");
}

#[test]
fn atomic_store_rejects_malformed_intrinsic_shapes() {
    for (args, expected) in [
        ("cell.ref, 1u64", "three operands"),
        ("cell.ref, 1u32, 2u8", "(*T, T, u8)"),
        ("cell.ref, 1u64, 2i8", "(*T, T, u8)"),
        ("1u64, 1u64, 2u8", "(*T, T, u8)"),
        ("pair.ref, pair, 2u8", "scalar memory representation"),
    ] {
        let src = format!(
            r#"
pub fn main() -> i32 {{
    var cell = 0u64;
    var pair = (4u64, 5u64);
    unsafe {{ builtin.atomics.target.Atomic.store'intrinsic({args}); }}
    0i32
}}
"#
        );
        assert_rejected_store(&src, expected);
    }
    let bad_result = r#"
pub fn main() -> i32 {
    var cell = 0u64;
    unsafe { builtin.atomics.target.Atomic.store'intrinsic(cell.ref, 1u64, 2u8).as(i32) }
}
"#;
    assert_rejected_store(bad_result, "cannot return a value");
}

fn assert_rejected_store(src: &str, expected: &str) {
    let case = TempCase::new("malformed_atomic_store");
    let entry = case.write("main.fl", src);
    let err = emit_artifact_path_fcu(
        &entry,
        &sysroot_dir(),
        shared_cache_dir(),
        FcuBuildOptions {
            opt_level: OptimizationLevel::O0,
            lto_mode: LtoMode::None,
            jobs: 2,
            verify_modules: true,
            ..FcuBuildOptions::default()
        },
        SingleModuleArtifact::LlvmIr,
    )
    .expect_err("invalid atomic store reached LLVM");
    assert!(
        err.contains(expected),
        "{src}\nexpected {expected}, got {err}"
    );
}
