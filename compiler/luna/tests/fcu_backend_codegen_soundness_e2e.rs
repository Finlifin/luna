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
static DROPS: i32 = 0i32;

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
use std.mem.{AllocErr, Allocator, DefaultAllocator, Layout, RawBlock};
use std.sync.stm.{StmErr, TVar, Tx, atomically_bounded};

struct BudgetAlloc {
    remaining: usize,
}

impl Allocator for BudgetAlloc {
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

pub fn main() -> i32 {
    let tv0 = TVar<i32>.new(10i32);
    let p0 = tv0.ref;
    var alloc = BudgetAlloc { remaining: 100usize };
    let r = atomically_bounded<.A = BudgetAlloc, .allocator = alloc.ref>(
        0usize,
        |tx: *Tx<.A = BudgetAlloc, .allocator = alloc.ref>| -> !StmErr i32 {
            tx.write(p0, 42i32)!;
            tx.read(p0)!
        },
    ) match {
        v! => v,
        error _ => 1i32,
    };
    if r == 42i32 { 42i32 } else { 2i32 }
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
static DROPS: i32 = 0i32;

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
static DROPS: i32 = 0i32;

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
    if d2 == 0i32 and a2 <= 1i32 {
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
