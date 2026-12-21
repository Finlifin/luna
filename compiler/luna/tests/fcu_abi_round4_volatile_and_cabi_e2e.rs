//! End-to-end regression suite for Round 4 ABI/LLVM fixes:
//! - Issue 0054: `^attrs.mem.volatile` / `^attrs.volatile` on `struct`, fields, `newtype`, and
//!   `static` emits real LLVM `load volatile` / `store volatile` and gates P0 purity attrs
//!   (no `nosync`, no `memory(none|read|argmem: ...)`, no `readonly`/`writeonly`) so O2 never
//!   DSE-eliminates MMIO writes or merges consecutive MMIO reads; rejects `volatile` + `packed`
//!   and bare `__flurry_volatile` keys.
//! - Issue 0042 (backend): C ABI (`^attrs.abi(.c)`) verifier enforces concrete C ABI contract
//!   on valid interop signatures and rejects unclassified aggregates / Flurry-internal types /
//!   hidden `quote` env parameters before LLVM emission.

mod common;

use common::native_cache_dir as shared_cache_dir;
use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};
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
        let root =
            std::env::temp_dir().join(format!("luna_fcu_abi_r4_{tag}_{}_{id}", std::process::id()));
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

fn check_source(tag: &str, source: &str) -> FcuCheckReport {
    let case = TempCase::new(tag);
    let entry = case.write("main.fl", source);
    check_path_fcu(&entry, &sysroot_dir(), shared_cache_dir(), 2).expect("check_path_fcu")
}

fn try_build(tag: &str, source: &str, opt: OptimizationLevel) -> Result<PathBuf, String> {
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
    )?;
    Ok(exe)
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
fn issue_0054_volatile_struct_field_and_static_preserve_volatile_ops_at_o2() {
    // 1. Struct-level `^attrs.mem.volatile`: O2 must preserve BOTH writes and the read!
    let v1_struct = r#"
^attrs.mem.volatile
struct Reg { val: i32 }

fn mmio_write(r: *Reg) -> i32 {
    r.val.* = 1i32;
    r.val.* = 2i32;
    r.val.*
}

pub fn main() -> i32 {
    var r = Reg { val: 0i32 };
    mmio_write(r.ref)
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        let out = build_and_run("v1_struct", v1_struct, opt);
        assert_eq!(
            out.status.code(),
            Some(2),
            "v1_struct failed at {opt:?}: status={} stderr={}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        );
    }
    let ir_v1_o2 = emit_llvm_ir("v1_struct_o2_ir", v1_struct, OptimizationLevel::O2);
    assert!(
        ir_v1_o2.contains("store volatile i32 1,")
            && ir_v1_o2.contains("store volatile i32 2,")
            && ir_v1_o2.contains("load volatile i32,"),
        "O2 LLVM IR for volatile struct must retain both volatile stores and volatile load:\n{ir_v1_o2}"
    );
    assert!(
        !ir_v1_o2.contains("memory(none)") && !ir_v1_o2.contains("memory(argmem: write)"),
        "O2 LLVM IR for volatile struct must not attach memory(none) or memory(argmem: write):\n{ir_v1_o2}"
    );

    // 2. Field-level `^attrs.mem.volatile`: O2 must preserve volatile field writes & read!
    let v2_field = r#"
struct MixedReg {
    normal: i32,
    ^attrs.mem.volatile
    val: i32,
}

fn mmio_field(r: *MixedReg) -> i32 {
    r.normal.* = 10i32;
    r.val.* = 1i32;
    r.val.* = 2i32;
    r.val.*
}

pub fn main() -> i32 {
    var r = MixedReg { normal: 0i32, val: 0i32 };
    mmio_field(r.ref)
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        let out = build_and_run("v2_field", v2_field, opt);
        assert_eq!(
            out.status.code(),
            Some(2),
            "v2_field failed at {opt:?}: status={} stderr={}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        );
    }
    let ir_v2_o2 = emit_llvm_ir("v2_field_o2_ir", v2_field, OptimizationLevel::O2);
    assert!(
        ir_v2_o2.contains("store volatile i32 1,")
            && ir_v2_o2.contains("store volatile i32 2,")
            && ir_v2_o2.contains("load volatile i32,"),
        "O2 LLVM IR for field-level volatile must retain both volatile stores and volatile load:\n{ir_v2_o2}"
    );

    // 3. Direct value-based local field read/write on volatile struct!
    let v2b_local = r#"
^attrs.volatile
struct LocalReg { val: i32 }

pub fn main() -> i32 {
    var r = LocalReg { val: 0i32 };
    r.val = 1i32;
    r.val = 2i32;
    r.val
}
"#;
    let out_v2b = build_and_run("v2b_local", v2b_local, OptimizationLevel::O2);
    assert_eq!(out_v2b.status.code(), Some(2));
    let ir_v2b_o2 = emit_llvm_ir("v2b_local_o2_ir", v2b_local, OptimizationLevel::O2);
    assert!(
        ir_v2b_o2.contains("store volatile i32 1,")
            && ir_v2b_o2.contains("store volatile i32 2,")
            && ir_v2b_o2.contains("load volatile i32,"),
        "O2 LLVM IR for direct local volatile field access must retain volatile stores & load:\n{ir_v2b_o2}"
    );

    // 4. Static-level `^attrs.mem.volatile`: O2 must keep 2 independent `load volatile i32`!
    let v3_static = r#"
^attrs.mem.volatile
static MMIO: i32 = 7i32;

fn mmio_read() -> i32 {
    let a = MMIO;
    let b = MMIO;
    a + b
}

pub fn main() -> i32 { mmio_read() }
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        let out = build_and_run("v3_static", v3_static, opt);
        assert_eq!(
            out.status.code(),
            Some(14),
            "v3_static failed at {opt:?}: status={} stderr={}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        );
    }
    let ir_v3_o2 = emit_llvm_ir("v3_static_o2_ir", v3_static, OptimizationLevel::O2);
    let volatile_load_count = ir_v3_o2.matches("load volatile i32,").count();
    assert!(
        volatile_load_count >= 2,
        "O2 LLVM IR for volatile static double-read must retain >= 2 independent load volatile i32 (found {volatile_load_count}):\n{ir_v3_o2}"
    );
    assert!(
        !ir_v3_o2.contains("memory(read,"),
        "O2 LLVM IR for volatile static must not carry memory(read, ...):\n{ir_v3_o2}"
    );
}

#[test]
fn issue_0054_rejects_volatile_packed_combinations_and_bare_volatile_key() {
    let cases = [
        (
            "v4_packed_byte",
            r#"
^attrs.mem.volatile
^attrs.packed.byte
struct BadReg { a: u8, b: i32 }
pub fn main() -> i32 { let r = BadReg { a: 1u8, b: 2i32 }; r.b }
"#,
        ),
        (
            "v4_packed_bit",
            r#"
^attrs.mem.volatile
^attrs.packed.bit
struct BadBit { a: bool, b: u3 }
pub fn main() -> i32 { let r = BadBit { a: true, b: 2u3 }; r.b.as(i32) }
"#,
        ),
        (
            "v4_packed_with_volatile_field",
            r#"
^attrs.packed.byte
struct BadField {
    pad: u8,
    ^attrs.mem.volatile
    reg: i32,
}
pub fn main() -> i32 { let r = BadField { pad: 1u8, reg: 2i32 }; r.reg }
"#,
        ),
        (
            "v4_bare_key_struct",
            r#"
^{ __flurry_volatile: true }
struct BareReg { val: i32 }
pub fn main() -> i32 { let r = BareReg { val: 2i32 }; r.val }
"#,
        ),
        (
            "v4_bare_key_field",
            r#"
struct BareField {
    ^{ __flurry_volatile: true }
    val: i32,
}
pub fn main() -> i32 { let r = BareField { val: 2i32 }; r.val }
"#,
        ),
    ];
    for (tag, src) in cases {
        let rep = check_source(tag, src);
        assert!(
            rep.error_count > 0,
            "[{tag}] must be rejected during check; diagnostics={:?}",
            rep.diagnostics
        );
    }
}

#[test]
fn issue_0042_c_abi_valid_interop_and_backend_aggregate_rejection() {
    // Valid C ABI functions: C scalars, raw pointer, single-field transparent wrapper, C fn ptr.
    let valid_c = r#"
struct Handle { raw: *i32 }

^attrs.abi(.c)
pub fn c_add(a: i32, b: i32) -> i32 { a + b }

^attrs.abi(.c)
pub fn c_read_handle(h: Handle) -> i32 { h.raw.* }

pub fn main() -> i32 {
    let x = 40i32;
    let h = Handle { raw: x.ref };
    let res = c_add(c_read_handle(h), 2i32);
    if res == 42i32 { 0i32 } else { res }
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        let out = build_and_run("cabi_valid", valid_c, opt);
        assert_eq!(
            out.status.code(),
            Some(0),
            "valid C ABI interop failed at {opt:?}: status={} stderr={}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        );
    }
    let ir_c = emit_llvm_ir("cabi_valid_ir", valid_c, OptimizationLevel::O0);
    assert!(
        ir_c.contains("@c_add(") && ir_c.contains("@c_read_handle("),
        "valid C ABI functions must export unmangled C symbols:\n{ir_c}"
    );

    // Invalid C ABI 24-byte multi-field aggregate must be rejected before LLVM emission.
    let bad_big = r#"
struct Big { a: i64, b: i64, c: i64 }

^attrs.abi(.c)
pub fn take_big(b: Big) -> Big { b }

pub fn main() -> i32 {
    let b = take_big(Big { a: 1i64, b: 2i64, c: 3i64 });
    b.a.as(i32)
}
"#;
    assert!(
        try_build("cabi_bad_big", bad_big, OptimizationLevel::O0).is_err(),
        "CallConv::C with unclassified 24-byte struct Big must be rejected"
    );

    // Invalid C ABI ZST struct must be rejected before LLVM emission.
    let bad_empty = r#"
struct Empty {}

^attrs.abi(.c)
pub fn take_empty(e: Empty) -> Empty { e }

pub fn main() -> i32 {
    let _ = take_empty(Empty {});
    0i32
}
"#;
    assert!(
        try_build("cabi_bad_empty", bad_empty, OptimizationLevel::O0).is_err(),
        "CallConv::C with ZST Empty struct must be rejected"
    );
}

#[test]
fn issue_0042_sysv_amd64_c_abi_struct_aggregate_interop_with_real_c() {
    let fl_src = r#"
^attrs.abi(.c)
pub struct S8Mix {
    a: i32,
    b: f32,
}

^attrs.abi(.c)
pub struct S8Flt {
    a: f32,
    b: f32,
}

^attrs.abi(.c)
pub struct S16Mix {
    a: i64,
    b: f64,
}

^attrs.abi(.c)
pub struct S24Big {
    a: i64,
    b: i64,
    c: i64,
}

^attrs.abi(.c)
pub struct Nested {
    inner: S8Mix,
    tag: i64,
}

^attrs.abi(.c)
fn c_mix8(x: S8Mix) -> S8Mix;

^attrs.abi(.c)
fn c_flt8(x: S8Flt) -> S8Flt;

^attrs.abi(.c)
fn c_mix16(x: S16Mix) -> S16Mix;

^attrs.abi(.c)
fn c_big24(x: S24Big) -> S24Big;

^attrs.abi(.c)
fn c_nested(x: Nested) -> Nested;

^attrs.abi(.c)
fn c_verify_flurry_exports() -> i32;

^attrs.abi(.c)
pub fn fl_mix8(x: S8Mix) -> S8Mix {
    S8Mix { a: x.a + 3i32, b: x.b + 1.5f32 }
}

^attrs.abi(.c)
pub fn fl_flt8(x: S8Flt) -> S8Flt {
    S8Flt { a: x.a * 2.0f32, b: x.b + 3.0f32 }
}

^attrs.abi(.c)
pub fn fl_mix16(x: S16Mix) -> S16Mix {
    S16Mix { a: x.a + 100i64, b: x.b * 2.0f64 }
}

^attrs.abi(.c)
pub fn fl_big24(x: S24Big) -> S24Big {
    S24Big { a: x.a + 1i64, b: x.b + 2i64, c: x.c + 3i64 }
}

^attrs.abi(.c)
pub fn fl_nested(x: Nested) -> Nested {
    Nested {
        inner: S8Mix { a: x.inner.a + 5i32, b: x.inner.b + 2.5f32 },
        tag: x.tag + 10i64,
    }
}

fn call_indirect_big(
    cb: ^attrs.abi(.c) unsafe fn(S24Big) -> S24Big,
    v: S24Big,
) -> S24Big {
    unsafe { cb(v) }
}

fn call_indirect_mix16(
    cb: ^attrs.abi(.c) unsafe fn(S16Mix) -> S16Mix,
    v: S16Mix,
) -> S16Mix {
    unsafe { cb(v) }
}

pub fn main() -> i32 {
    let m8 = unsafe { c_mix8(S8Mix { a: 7i32, b: 2.5f32 }) };
    if m8.a != 17i32 or m8.b != 5.0f32 { return 1i32; }

    let f8 = unsafe { c_flt8(S8Flt { a: 1.5f32, b: 4.5f32 }) };
    if f8.a != 3.5f32 or f8.b != 9.0f32 { return 2i32; }

    let m16 = unsafe { c_mix16(S16Mix { a: 1000i64, b: 12.25f64 }) };
    if m16.a != 1042i64 or m16.b != 24.5f64 { return 3i32; }

    let b24 = unsafe { c_big24(S24Big { a: 10i64, b: 20i64, c: 30i64 }) };
    if b24.a != 110i64 or b24.b != 220i64 or b24.c != 330i64 { return 4i32; }

    let n = unsafe { c_nested(Nested { inner: S8Mix { a: 4i32, b: 1.25f32 }, tag: 99i64 }) };
    if n.inner.a != 14i32 or n.inner.b != 3.75f32 or n.tag != 199i64 { return 5i32; }

    let ib = call_indirect_big(c_big24, S24Big { a: 1i64, b: 2i64, c: 3i64 });
    if ib.a != 101i64 or ib.b != 202i64 or ib.c != 303i64 { return 6i32; }

    let im = call_indirect_mix16(c_mix16, S16Mix { a: 5i64, b: 3.5f64 });
    if im.a != 47i64 or im.b != 7.0f64 { return 7i32; }

    let c_side = unsafe { c_verify_flurry_exports() };
    if c_side != 0i32 { return 10i32 + c_side; }

    0i32
}
"#;

    let c_src = r#"
#include <stdint.h>

typedef struct { int32_t a; float b; } S8Mix;
typedef struct { float a; float b; } S8Flt;
typedef struct { int64_t a; double b; } S16Mix;
typedef struct { int64_t a; int64_t b; int64_t c; } S24Big;
typedef struct { S8Mix inner; int64_t tag; } Nested;

extern S8Mix fl_mix8(S8Mix x);
extern S8Flt fl_flt8(S8Flt x);
extern S16Mix fl_mix16(S16Mix x);
extern S24Big fl_big24(S24Big x);
extern Nested fl_nested(Nested x);

S8Mix c_mix8(S8Mix x) {
    S8Mix r = { x.a + 10, x.b * 2.0f };
    return r;
}

S8Flt c_flt8(S8Flt x) {
    S8Flt r = { x.a + 2.0f, x.b * 2.0f };
    return r;
}

S16Mix c_mix16(S16Mix x) {
    S16Mix r = { x.a + 42, x.b * 2.0 };
    return r;
}

S24Big c_big24(S24Big x) {
    S24Big r = { x.a + 100, x.b + 200, x.c + 300 };
    return r;
}

Nested c_nested(Nested x) {
    Nested r = { { x.inner.a + 10, x.inner.b + 2.5f }, x.tag + 100 };
    return r;
}

int32_t c_verify_flurry_exports(void) {
    S8Mix m8 = fl_mix8((S8Mix){ 9, 2.0f });
    if (m8.a != 12 || m8.b != 3.5f) return 1;

    S8Flt f8 = fl_flt8((S8Flt){ 2.5f, 1.0f });
    if (f8.a != 5.0f || f8.b != 4.0f) return 2;

    S16Mix m16 = fl_mix16((S16Mix){ 23, 6.25 });
    if (m16.a != 123 || m16.b != 12.5) return 3;

    S24Big b24 = fl_big24((S24Big){ 10, 20, 30 });
    if (b24.a != 11 || b24.b != 22 || b24.c != 33) return 4;

    Nested n = fl_nested((Nested){ { 2, 0.5f }, 7 });
    if (n.inner.a != 7 || n.inner.b != 3.0f || n.tag != 17) return 5;

    return 0;
}
"#;

    // 1. Verify lowered LLVM IR signatures match SysV AMD64 C ABI.
    let ir = emit_llvm_ir("cabi_sysv_ir", fl_src, OptimizationLevel::O0);
    assert!(
        ir.contains("define i64 @fl_mix8(i64"),
        "S8Mix must coerce to i64 in LLVM IR:\n{ir}"
    );
    assert!(
        ir.contains("define double @fl_flt8(double"),
        "S8Flt must coerce to double (SSE eightbyte) in LLVM IR:\n{ir}"
    );
    assert!(
        ir.contains("define { i64, double } @fl_mix16(i64")
            && ir.contains("double"),
        "S16Mix must coerce to {{ i64, double }} in LLVM IR:\n{ir}"
    );
    assert!(
        ir.contains("define void @fl_big24(ptr noalias sret(") && ir.contains("byval("),
        "S24Big must lower to hidden sret + byval in LLVM IR:\n{ir}"
    );

    // 2. Link real Flurry .o with real Clang/GCC-compiled helper.o and execute at O0 and O2!
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        let case = TempCase::new(&format!("cabi_sysv_real_c_{opt:?}"));
        let fl_path = case.write("main.fl", fl_src);
        let c_path = case.write("helper.c", c_src);
        let fl_obj = case.root.join("flurry.o");
        let c_obj = case.root.join("helper.o");
        let exe = case.root.join("interop_prog");

        let obj_bytes = emit_artifact_path_fcu(
            &fl_path,
            &sysroot_dir(),
            shared_cache_dir(),
            FcuBuildOptions {
                opt_level: opt,
                lto_mode: LtoMode::None,
                jobs: 2,
                verify_modules: true,
                ..FcuBuildOptions::default()
            },
            SingleModuleArtifact::Object,
        )
        .unwrap_or_else(|e| panic!("emit Flurry object failed at {opt:?}: {e}"));
        fs::write(&fl_obj, obj_bytes).expect("write flurry.o");

        let cc_compile = Command::new("cc")
            .args(["-O2", "-c"])
            .arg(&c_path)
            .arg("-o")
            .arg(&c_obj)
            .output()
            .expect("invoke cc -c");
        assert!(
            cc_compile.status.success(),
            "cc -c helper.c failed: {}",
            String::from_utf8_lossy(&cc_compile.stderr)
        );

        let cc_link = Command::new("cc")
            .arg(&fl_obj)
            .arg(&c_obj)
            .arg("-o")
            .arg(&exe)
            .output()
            .expect("invoke cc link");
        assert!(
            cc_link.status.success(),
            "cc link failed at {opt:?}: {}",
            String::from_utf8_lossy(&cc_link.stderr)
        );

        let run = Command::new(&exe).output().expect("run interop_prog");
        assert_eq!(
            run.status.code(),
            Some(0),
            "SysV AMD64 C↔Flurry interop failed at {opt:?} (exit={:?}): stderr={}",
            run.status.code(),
            String::from_utf8_lossy(&run.stderr)
        );
    }
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[test]
fn issue_0224_sysv_noclass_live_c_interop_and_cross_target_signatures() {
    let fl_src = r#"
^attrs.abi(.c)
^attrs.layout.align(16)
pub struct AlignedI32 { x: i32 }

^attrs.abi(.c)
^attrs.layout.align(16)
pub struct AlignedF32 { x: f32 }

^attrs.abi(.c)
^attrs.layout.align(16)
pub struct AlignedF64 { x: f64 }

^attrs.abi(.c)
^attrs.layout.align(8)
pub struct Aligned8F32 { b: f32 }

^attrs.abi(.c)
pub struct TwoF32Padded { a: f32, s: Aligned8F32 }

^attrs.abi(.c)
pub unsafe fn c_take_aligned_i32(a: AlignedI32, sentinel: i32) -> i32;

^attrs.abi(.c)
pub unsafe fn c_take_aligned_f32(a: AlignedF32, sentinel: i32) -> i32;

^attrs.abi(.c)
pub unsafe fn c_take_aligned_f64(a: AlignedF64, sentinel: i32) -> i32;

^attrs.abi(.c)
pub unsafe fn c_ret_aligned_f32(x: f32) -> AlignedF32;

^attrs.abi(.c)
pub unsafe fn c_echo_two_padded(v: TwoF32Padded) -> TwoF32Padded;

^attrs.abi(.c)
pub fn fl_ret_aligned_i32(x: i32) -> AlignedI32 {
    AlignedI32 { x }
}

^attrs.abi(.c)
pub fn fl_ret_aligned_f32(x: f32) -> AlignedF32 {
    AlignedF32 { x }
}

^attrs.abi(.c)
pub fn fl_echo_two_padded(v: TwoF32Padded) -> TwoF32Padded {
    TwoF32Padded { a: v.a + 1.0f32, s: Aligned8F32 { b: v.s.b + 2.0f32 } }
}

^attrs.abi(.c)
pub unsafe fn c_verify_flurry_aligned() -> i32;

pub fn main() -> i32 {
    let r1 = unsafe { c_take_aligned_i32(AlignedI32 { x: 3i32 }, 77i32) };
    let r2 = unsafe { c_take_aligned_f32(AlignedF32 { x: 4.0f32 }, 88i32) };
    let r3 = unsafe { c_take_aligned_f64(AlignedF64 { x: 5.0f64 }, 99i32) };
    let rf = unsafe { c_ret_aligned_f32(6.5f32) };
    let tp = unsafe { c_echo_two_padded(TwoF32Padded { a: 1.5f32, s: Aligned8F32 { b: 9.25f32 } }) };
    let r4 = unsafe { c_verify_flurry_aligned() };
    var mask = 0i32;
    if r1 != 0i32 { mask = mask + 1i32; }
    if r2 != 0i32 { mask = mask + 2i32; }
    if r3 != 0i32 { mask = mask + 4i32; }
    if rf.x != 6.5f32 { mask = mask + 8i32; }
    if tp.a != 11.5f32 or tp.s.b != 29.25f32 { mask = mask + 16i32; }
    if r4 != 0i32 { mask = mask + 32i32; }
    mask
}
"#;

    let c_src = r#"
#include <stdint.h>

struct __attribute__((aligned(16))) AlignedI32 { int32_t x; };
struct __attribute__((aligned(16))) AlignedF32 { float x; };
struct __attribute__((aligned(16))) AlignedF64 { double x; };
struct __attribute__((aligned(8))) Aligned8F32 { float b; };
struct TwoF32Padded { float a; struct Aligned8F32 s; };

extern struct AlignedI32 fl_ret_aligned_i32(int32_t x);
extern struct AlignedF32 fl_ret_aligned_f32(float x);
extern struct TwoF32Padded fl_echo_two_padded(struct TwoF32Padded v);

int32_t c_take_aligned_i32(struct AlignedI32 a, int32_t sentinel) {
    return (a.x == 3 && sentinel == 77) ? 0 : 1;
}
int32_t c_take_aligned_f32(struct AlignedF32 a, int32_t sentinel) {
    return (a.x == 4.0f && sentinel == 88) ? 0 : 2;
}
int32_t c_take_aligned_f64(struct AlignedF64 a, int32_t sentinel) {
    return (a.x == 5.0 && sentinel == 99) ? 0 : 3;
}
struct AlignedF32 c_ret_aligned_f32(float x) {
    struct AlignedF32 r = { x };
    return r;
}
struct TwoF32Padded c_echo_two_padded(struct TwoF32Padded v) {
    struct TwoF32Padded r = { v.a + 10.0f, { v.s.b + 20.0f } };
    return r;
}
int32_t c_verify_flurry_aligned(void) {
    struct AlignedI32 ai = fl_ret_aligned_i32(42);
    if (ai.x != 42) return 1;
    struct AlignedF32 af = fl_ret_aligned_f32(7.5f);
    if (af.x != 7.5f) return 2;
    struct TwoF32Padded tp = fl_echo_two_padded((struct TwoF32Padded){ 3.0f, { 5.0f } });
    if (tp.a != 4.0f || tp.s.b != 7.0f) return 3;
    return 0;
}
"#;

    let ir = emit_llvm_ir("issue_0224_sysv_ir", fl_src, OptimizationLevel::O0);
    assert!(
        ir.contains("declare i32 @c_take_aligned_i32(i32, i32)"),
        "AlignedI32 must omit NO_CLASS eightbyte (i32, i32):\n{ir}"
    );
    assert!(
        ir.contains("declare i32 @c_take_aligned_f32(float, i32)"),
        "AlignedF32 must omit NO_CLASS eightbyte (float, i32):\n{ir}"
    );
    assert!(
        ir.contains("declare i32 @c_take_aligned_f64(double, i32)"),
        "AlignedF64 must omit NO_CLASS eightbyte (double, i32):\n{ir}"
    );
    assert!(
        ir.contains("declare float @c_ret_aligned_f32(float)"),
        "AlignedF32 return must be float, not {{ float, i64 }}:\n{ir}"
    );

    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        let case = TempCase::new(&format!("issue_0224_live_{opt:?}"));
        let fl_path = case.write("main.fl", fl_src);
        let c_path = case.write("helper.c", c_src);
        let fl_obj = case.root.join("flurry.o");
        let c_obj = case.root.join("helper.o");
        let exe = case.root.join("interop_prog");

        let obj_bytes = emit_artifact_path_fcu(
            &fl_path,
            &sysroot_dir(),
            shared_cache_dir(),
            FcuBuildOptions {
                opt_level: opt,
                lto_mode: LtoMode::None,
                jobs: 2,
                verify_modules: true,
                ..FcuBuildOptions::default()
            },
            SingleModuleArtifact::Object,
        )
        .unwrap_or_else(|e| panic!("issue_0224 object emit failed at {opt:?}: {e}"));
        fs::write(&fl_obj, obj_bytes).expect("write flurry.o");

        let cc_compile = Command::new("cc")
            .args(["-O2", "-c"])
            .arg(&c_path)
            .arg("-o")
            .arg(&c_obj)
            .output()
            .expect("invoke cc -c");
        assert!(
            cc_compile.status.success(),
            "cc -c failed: {}",
            String::from_utf8_lossy(&cc_compile.stderr)
        );
        let cc_link = Command::new("cc")
            .arg(&fl_obj)
            .arg(&c_obj)
            .arg("-o")
            .arg(&exe)
            .output()
            .expect("invoke cc link");
        assert!(
            cc_link.status.success(),
            "cc link failed: {}",
            String::from_utf8_lossy(&cc_link.stderr)
        );
        let run = Command::new(&exe).output().expect("run interop_prog");
        assert_eq!(
            run.status.code(),
            Some(0),
            "issue_0224 live C interop failed at {opt:?}: exit={:?} stderr={}",
            run.status.code(),
            String::from_utf8_lossy(&run.stderr)
        );
    }

    // Cross-target LLVM IR checks for i686 (sret/byval) and aarch64 (WrapI128 -> i128).
    let i686_src = r#"
^attrs.abi(.c)
pub struct WrapI32 { x: i32 }

^attrs.abi(.c)
pub struct WrapF32 { x: f32 }

^attrs.abi(.c)
pub unsafe fn c_ret_wrap_i32(x: i32) -> WrapI32;

^attrs.abi(.c)
pub unsafe fn c_ret_wrap_f32(x: f32) -> WrapF32;

pub fn main() -> i32 {
    let a = unsafe { c_ret_wrap_i32(1i32) };
    let b = unsafe { c_ret_wrap_f32(2.0f32) };
    a.x + b.x.as(i32)
}
"#;
    let i686_case = TempCase::new("issue_0224_i686");
    let i686_entry = i686_case.write("main.fl", i686_src);
    let i686_ir_bytes = emit_artifact_path_fcu(
        &i686_entry,
        &sysroot_dir(),
        shared_cache_dir(),
        FcuBuildOptions {
            opt_level: OptimizationLevel::O0,
            lto_mode: LtoMode::None,
            jobs: 2,
            verify_modules: true,
            target_triple: Some("i686-unknown-linux-gnu".to_string()),
            ..FcuBuildOptions::default()
        },
        SingleModuleArtifact::LlvmIr,
    )
    .expect("emit i686 LLVM IR");
    let i686_ir = String::from_utf8(i686_ir_bytes).expect("utf8");
    assert!(
        i686_ir.contains("declare void @c_ret_wrap_i32(ptr noalias sret(")
            && i686_ir.contains("declare void @c_ret_wrap_f32(ptr noalias sret("),
        "i686 Linux single-field <= 4B structs must return via hidden sret:\n{i686_ir}"
    );

    let aarch64_src = r#"
^attrs.abi(.c)
pub struct WrapI128 { x: i128 }

^attrs.abi(.c)
pub unsafe fn take_i128_wrap(pad: i32, w: WrapI128, k: i32) -> i64;

pub fn main() -> i32 {
    unsafe { take_i128_wrap(1i32, WrapI128 { x: 2i128 }, 3i32) }.as(i32)
}
"#;
    let a64_case = TempCase::new("issue_0224_aarch64");
    let a64_entry = a64_case.write("main.fl", aarch64_src);
    let a64_ir_bytes = emit_artifact_path_fcu(
        &a64_entry,
        &sysroot_dir(),
        shared_cache_dir(),
        FcuBuildOptions {
            opt_level: OptimizationLevel::O0,
            lto_mode: LtoMode::None,
            jobs: 2,
            verify_modules: true,
            target_triple: Some("aarch64-unknown-linux-gnu".to_string()),
            ..FcuBuildOptions::default()
        },
        SingleModuleArtifact::LlvmIr,
    )
    .expect("emit aarch64 LLVM IR");
    let a64_ir = String::from_utf8(a64_ir_bytes).expect("utf8");
    assert!(
        a64_ir.contains("declare i64 @take_i128_wrap(i32, i128, i32)"),
        "AAPCS64 WrapI128 must lower to i128 operand for even-register alignment:\n{a64_ir}"
    );
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[test]
fn issue_0286_nested_float_union_live_c_interop_o0_and_o2() {
    let fl_src = r#"
^attrs.abi(.c)
pub union FloatUnion {
    a: f64,
    b: f32,
}

impl Clone for FloatUnion {
    fn clone(*self) -> Self {
        unsafe { FloatUnion { a: self.a.* } }
    }
}
impl Copy for FloatUnion {}

^attrs.abi(.c)
pub struct WrapUnion {
    u: FloatUnion,
}

^attrs.abi(.c)
pub union OuterUnion {
    inner: FloatUnion,
    y: f32,
}

^attrs.abi(.c)
pub struct PairUnion {
    u: FloatUnion,
    tag: i64,
}

^attrs.abi(.c)
pub fn fl_id_union(u: FloatUnion) -> FloatUnion { u }

^attrs.abi(.c)
pub fn fl_id_wrap_union(w: WrapUnion) -> WrapUnion { w }

^attrs.abi(.c)
pub fn fl_id_outer_union(o: OuterUnion) -> OuterUnion { o }

^attrs.abi(.c)
pub unsafe fn c_add_union(u: FloatUnion) -> FloatUnion;

^attrs.abi(.c)
pub unsafe fn c_add_wrap_union(w: WrapUnion) -> WrapUnion;

^attrs.abi(.c)
pub unsafe fn c_add_outer_union(o: OuterUnion) -> OuterUnion;

^attrs.abi(.c)
pub unsafe fn c_bump_pair_union(p: PairUnion) -> PairUnion;

^attrs.abi(.c)
pub unsafe fn c_verify_flurry_unions() -> i32;

pub fn main() -> i32 {
    let u = unsafe { c_add_union(FloatUnion { a: 10.0f64 }) };
    let w = unsafe { c_add_wrap_union(WrapUnion { u: FloatUnion { a: 20.0f64 } }) };
    let o = unsafe { c_add_outer_union(OuterUnion { inner: FloatUnion { a: 30.0f64 } }) };
    let p = unsafe { c_bump_pair_union(PairUnion { u: FloatUnion { a: 40.0f64 }, tag: 7i64 }) };
    let c_ok = unsafe { c_verify_flurry_unions() };
    var mask = 0i32;
    if unsafe { u.a } != 11.5f64 { mask = mask + 1i32; }
    if unsafe { w.u.a } != 22.5f64 { mask = mask + 2i32; }
    if unsafe { o.inner.a } != 33.5f64 { mask = mask + 4i32; }
    if unsafe { p.u.a } != 44.5f64 or p.tag != 17i64 { mask = mask + 8i32; }
    if c_ok != 0i32 { mask = mask + 16i32; }
    mask
}
"#;

    let c_src = r#"
#include <stdint.h>

union FloatUnion { double a; float b; };
struct WrapUnion { union FloatUnion u; };
union OuterUnion { union FloatUnion inner; float y; };
struct PairUnion { union FloatUnion u; int64_t tag; };

extern union FloatUnion fl_id_union(union FloatUnion u);
extern struct WrapUnion fl_id_wrap_union(struct WrapUnion w);
extern union OuterUnion fl_id_outer_union(union OuterUnion o);

union FloatUnion c_add_union(union FloatUnion u) {
    union FloatUnion r;
    r.a = u.a + 1.5;
    return r;
}
struct WrapUnion c_add_wrap_union(struct WrapUnion w) {
    struct WrapUnion r;
    r.u.a = w.u.a + 2.5;
    return r;
}
union OuterUnion c_add_outer_union(union OuterUnion o) {
    union OuterUnion r;
    r.inner.a = o.inner.a + 3.5;
    return r;
}
struct PairUnion c_bump_pair_union(struct PairUnion p) {
    struct PairUnion r;
    r.u.a = p.u.a + 4.5;
    r.tag = p.tag + 10;
    return r;
}
int32_t c_verify_flurry_unions(void) {
    union FloatUnion u; u.a = 42.0;
    if (fl_id_union(u).a != 42.0) return 1;
    struct WrapUnion w; w.u.a = 43.0;
    if (fl_id_wrap_union(w).u.a != 43.0) return 2;
    union OuterUnion o; o.inner.a = 44.0;
    if (fl_id_outer_union(o).inner.a != 44.0) return 3;
    return 0;
}
"#;

    let ir = emit_llvm_ir("issue_0286_ir", fl_src, OptimizationLevel::O0);
    assert!(
        ir.contains("define double @fl_id_union(double"),
        "FloatUnion must pass/return in SSE double:\n{ir}"
    );
    assert!(
        ir.contains("define double @fl_id_wrap_union(double"),
        "WrapUnion wrapping FloatUnion must pass/return in SSE double:\n{ir}"
    );
    assert!(
        ir.contains("define double @fl_id_outer_union(double"),
        "OuterUnion nesting FloatUnion must pass/return in SSE double:\n{ir}"
    );

    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        let case = TempCase::new(&format!("issue_0286_live_{opt:?}"));
        let fl_path = case.write("main.fl", fl_src);
        let c_path = case.write("helper.c", c_src);
        let fl_obj = case.root.join("flurry.o");
        let c_obj = case.root.join("helper.o");
        let exe = case.root.join("interop_prog");

        let obj_bytes = emit_artifact_path_fcu(
            &fl_path,
            &sysroot_dir(),
            shared_cache_dir(),
            FcuBuildOptions {
                opt_level: opt,
                lto_mode: LtoMode::None,
                jobs: 2,
                verify_modules: true,
                ..FcuBuildOptions::default()
            },
            SingleModuleArtifact::Object,
        )
        .unwrap_or_else(|e| panic!("issue_0286 object emit failed at {opt:?}: {e}"));
        fs::write(&fl_obj, obj_bytes).expect("write flurry.o");

        let cc_compile = Command::new("cc")
            .args(["-O2", "-c"])
            .arg(&c_path)
            .arg("-o")
            .arg(&c_obj)
            .output()
            .expect("invoke cc -c");
        assert!(
            cc_compile.status.success(),
            "cc -c failed: {}",
            String::from_utf8_lossy(&cc_compile.stderr)
        );
        let cc_link = Command::new("cc")
            .arg(&fl_obj)
            .arg(&c_obj)
            .arg("-o")
            .arg(&exe)
            .output()
            .expect("invoke cc link");
        assert!(
            cc_link.status.success(),
            "cc link failed: {}",
            String::from_utf8_lossy(&cc_link.stderr)
        );
        let run = Command::new(&exe).output().expect("run interop_prog");
        assert_eq!(
            run.status.code(),
            Some(0),
            "issue_0286 live C interop failed at {opt:?}: exit={:?} stderr={}",
            run.status.code(),
            String::from_utf8_lossy(&run.stderr)
        );
    }
}
