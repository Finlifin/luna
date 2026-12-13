//! End-to-end regression suite for Round 4 ABI/LLVM fixes:
//! - Issue 0054: `^attrs.mem.volatile` / `^attrs.volatile` on `struct`, fields, `newtype`, and
//!   `static` emits real LLVM `load volatile` / `store volatile` and gates P0 purity attrs
//!   (no `nosync`, no `memory(none|read|argmem: ...)`, no `readonly`/`writeonly`) so O2 never
//!   DSE-eliminates MMIO writes or merges consecutive MMIO reads; rejects `volatile` + `packed`
//!   and bare `__flurry_volatile` keys.
//! - Issue 0042 (backend): C ABI (`^attrs.abi(.c)`) verifier enforces concrete C ABI contract
//!   on valid interop signatures and rejects unclassified aggregates / Flurry-internal types /
//!   hidden `quote` env parameters before LLVM emission.

use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::OnceLock;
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

fn shared_cache_dir() -> &'static PathBuf {
    static CACHE: OnceLock<PathBuf> = OnceLock::new();
    CACHE.get_or_init(|| {
        let cache =
            std::env::temp_dir().join(format!("luna_fcu_abi_r4_cache_{}", std::process::id()));
        let _ = fs::remove_dir_all(&cache);
        fs::create_dir_all(&cache).expect("create shared cache dir");

        let warm =
            std::env::temp_dir().join(format!("luna_fcu_abi_r4_warm_{}", std::process::id()));
        let _ = fs::remove_dir_all(&warm);
        fs::create_dir_all(&warm).expect("create warm dir");
        let warm_src = warm.join("main.fl");
        let warm_exe = warm.join("warm_bin");
        fs::write(&warm_src, "pub fn main() -> i32 { 0i32 }\n").expect("write warm main.fl");

        let sysroot = sysroot_dir();
        let rep = check_path_fcu(&warm_src, &sysroot, &cache, 2).expect("warm check");
        assert_eq!(
            rep.error_count, 0,
            "warm check errors: {:?}",
            rep.diagnostics
        );
        build_path_fcu(
            &warm_src,
            &sysroot,
            &cache,
            &warm_exe,
            FcuBuildOptions {
                opt_level: OptimizationLevel::O0,
                lto_mode: LtoMode::None,
                jobs: 2,
                verify_modules: true,
                ..FcuBuildOptions::default()
            },
        )
        .expect("warm build");
        let _ = fs::remove_dir_all(&warm);
        cache
    })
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
