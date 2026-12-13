//! End-to-end regression suite for Round 3 ABI/VM/Codegen fixes:
//! - Issue 0027: Comptime `self` value-reference mutation writeback (inherent `comptime fn`,
//!   `pure comptime trait`, nested fields, forwarded `self.sub.inc()`), immutable `let` rejection
//!   for mutating comptime methods while allowing read-only `self` methods, and `E2210` control.
//! - Issue 0044: `E2211` rejection of auto-ref `*self` method calls and nested `.ref` on
//!   `^attrs.packed.byte` and `^attrs.packed.bit` fields, whole-struct `*self` control, and
//!   aligned-temporary `Drop` glue (`align 1` load before `<Field>.drop_glue`) at O0 & O2.
//! - Issue 0043 (backend): Capturing handler-arm `Drop` cleanup executing in LIFO order before
//!   tail `resume` at O0 & O2 (`f5_2a` -> `12`), plus `Type.needs_drop(builtin.Continuation) == true`.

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
            std::env::temp_dir().join(format!("luna_fcu_abi_r3_cache_{}", std::process::id()));
        let _ = fs::remove_dir_all(&cache);
        fs::create_dir_all(&cache).expect("create shared cache dir");

        let warm =
            std::env::temp_dir().join(format!("luna_fcu_abi_r3_warm_{}", std::process::id()));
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
            std::env::temp_dir().join(format!("luna_fcu_abi_r3_{tag}_{}_{id}", std::process::id()));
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

// ── Issue 0027: Comptime `self` Value-Reference Writeback & Immutable Rejection ──

#[test]
fn issue_0027_comptime_self_value_reference_writeback_and_immutable_rejection() {
    let ok_src = r#"
pure comptime trait Bump {
    comptime fn bump(self);
}

struct Counter {
    n: i32,
    comptime fn inc(self) -> i32 {
        self.n = self.n + 1i32;
        self.n
    }
    comptime fn get(self) -> i32 {
        self.n
    }
    comptime fn reset(self, v: i32) {
        self = Counter { n: v };
    }
    comptime fn forward_reset(self, v: i32) {
        self.reset(v);
    }
}

comptime impl Bump for Counter {
    comptime fn bump(self) {
        self.n = self.n + 5i32;
    }
}

struct Inner { v: i32 }

struct Outer {
    inner: Inner,
    sub: Counter,
    comptime fn set_inner(self, x: i32) {
        self.inner.v = x;
    }
    comptime fn inc_sub(self) -> i32 {
        self.sub.inc()
    }
}

const C27_A1: i32 = comptime {
    var c = Counter { n: 10i32 };
    let _ = c.inc();
    let _ = c.inc();
    c.n
};

const C27_A2: i32 = comptime {
    var c = Counter { n: 10i32 };
    let r1 = c.inc();
    let r2 = c.inc();
    (r1 * 100i32 + r2) % 256i32
};

const C27_B: i32 = comptime {
    var c = Counter { n: 10i32 };
    c.bump();
    c.n
};

const C27_C: i32 = comptime {
    var o = Outer { inner: Inner { v: 1i32 }, sub: Counter { n: 30i32 } };
    o.set_inner(42i32);
    let _ = o.inc_sub();
    let _ = o.inc_sub();
    o.inner.v + o.sub.n
};

const C27_VAR_REBIND: i32 = comptime {
    var c = Counter { n: 10i32 };
    c.forward_reset(55i32);
    c.n
};

-- Per `docs/comptime/index.md` & `docs/resource-management/bindings.md`, `let` permits
-- in-place field mutation (writing back to the slot!) while forbidding whole-binding rebind.
const C27_LET_FIELD_MUT: i32 = comptime {
    let c = Counter { n: 10i32 };
    let _ = c.inc();
    c.n
};

const FROZEN_COUNTER: Counter = Counter { n: 17i32 };
const C27_CONST_READ: i32 = comptime {
    FROZEN_COUNTER.get()
};

pub fn main() -> i32 {
    if C27_A1 != 12i32 { return 1i32; }
    if C27_A2 != 88i32 { return 2i32; }
    if C27_B != 15i32 { return 3i32; }
    if C27_C != 74i32 { return 4i32; }
    if C27_VAR_REBIND != 55i32 { return 5i32; }
    if C27_LET_FIELD_MUT != 11i32 { return 6i32; }
    if C27_CONST_READ != 17i32 { return 7i32; }
    0i32
}
"#;

    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        let out = build_and_run("c27_ok", ok_src, opt);
        assert_eq!(
            out.status.code(),
            Some(0),
            "C27 positive suite failed at {opt:?}: status={} stderr={}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        );
    }

    // Whole-slot rebind (`self = ...`) through a method on a `let` binding (including forwarded
    // `self.reset()`) MUST be rejected (`docs/comptime/index.md` `ComptimeReferenceNoRebind`).
    let bad_let_rebind = r#"
struct Counter {
    n: i32,
    comptime fn reset(self, v: i32) {
        self = Counter { n: v };
    }
    comptime fn forward_reset(self, v: i32) {
        self.reset(v);
    }
}
const BAD: i32 = comptime {
    let c = Counter { n: 10i32 };
    c.forward_reset(99i32);
    c.n
};
pub fn main() -> i32 { BAD }
"#;
    let rep_rebind = check_source("c27_d_let_rebind", bad_let_rebind);
    assert!(
        rep_rebind.error_count > 0,
        "whole-slot rebind via forwarded method on `let` must be rejected; diagnostics={:?}",
        rep_rebind.diagnostics
    );

    // Mutating fields of a `const` binding via comptime `self` MUST be rejected (`ImmutableSlotWrite`).
    let bad_const_mut = r#"
struct Counter {
    n: i32,
    comptime fn inc(self) -> i32 {
        self.n = self.n + 1i32;
        self.n
    }
}
const FROZEN: Counter = Counter { n: 10i32 };
const BAD: i32 = comptime {
    FROZEN.inc()
};
pub fn main() -> i32 { BAD }
"#;
    let rep_const = check_source("c27_d_const_mut", bad_const_mut);
    assert!(
        rep_const.error_count > 0,
        "mutating fields on `const` binding must be rejected; diagnostics={:?}",
        rep_const.diagnostics
    );

    // Control: Comptime pointer `.ref` / `.*` remains strictly rejected with E2210.
    let bad_ptr = r#"
const BAD: i32 = comptime {
    var x = 10i32;
    let p = x.ref;
    p.*
};
pub fn main() -> i32 { BAD }
"#;
    let rep_ptr = check_source("c27_ctrl_e2210", bad_ptr);
    let diag_str = rep_ptr.diagnostics.join("\n");
    assert!(
        rep_ptr.error_count > 0 && diag_str.contains("E2210"),
        "comptime pointer control must emit E2210; diagnostics={diag_str}"
    );
}

// ── Issue 0044: Packed Struct Auto-Ref `E2211` & Aligned Drop Glue ──

#[test]
fn issue_0044_packed_auto_ref_nested_ref_e2211_and_aligned_drop_glue() {
    // f5_1a: `p.inner.get_ptr()` auto-ref on `^attrs.packed.byte` field -> E2211
    let f5_1a = r#"
struct Inner {
    v: i64,
    fn get_ptr(*self) -> &self *i64 { self.v }
}
^attrs.packed.byte
struct Packed {
    pad: u8,
    inner: Inner,
}
pub fn main() -> i32 {
    let p = Packed { pad: 1u8, inner: Inner { v: 42i64 } };
    let ptr: *i64 = p.inner.get_ptr();
    ptr.*.as(i32)
}
"#;
    let rep = check_source("i0044_f5_1a", f5_1a);
    let joined = rep.diagnostics.join("\n");
    assert!(
        rep.error_count > 0 && joined.contains("E2211"),
        "f5_1a must reject with E2211; diagnostics={joined}"
    );

    // f4_3a: `p.inner.read()` auto-ref on `^attrs.packed.byte` field -> E2211
    let f4_3a = r#"
struct Inner {
    v: i64,
    fn read(*self) -> i32 { self.v.*.as(i32) }
}
^attrs.packed.byte
struct Packed {
    pad: u8,
    inner: Inner,
}
pub fn main() -> i32 {
    let p = Packed { pad: 1u8, inner: Inner { v: 42i64 } };
    p.inner.read()
}
"#;
    let rep = check_source("i0044_f4_3a", f4_3a);
    let joined = rep.diagnostics.join("\n");
    assert!(
        rep.error_count > 0 && joined.contains("E2211"),
        "f4_3a must reject with E2211; diagnostics={joined}"
    );

    // f6_4e: nested `p.inner.v.ref` through outer `^attrs.packed.byte` -> E2211
    let f6_4e = r#"
struct Inner { v: i64 }
^attrs.packed.byte
struct Packed {
    pad: u8,
    inner: Inner,
}
pub fn main() -> i32 {
    let p = Packed { pad: 1u8, inner: Inner { v: 42i64 } };
    let ptr: *i64 = p.inner.v.ref;
    ptr.*.as(i32)
}
"#;
    let rep = check_source("i0044_f6_4e", f6_4e);
    let joined = rep.diagnostics.join("\n");
    assert!(
        rep.error_count > 0 && joined.contains("E2211"),
        "f6_4e nested .ref must reject with E2211; diagnostics={joined}"
    );

    // f5_1b: `o.inner.read_code()` auto-ref on `^attrs.packed.bit` field -> E2211 (no LLVM crash!)
    let f5_1b = r#"
^attrs.packed.bit
struct Inner {
    flag: bool,
    code: u3,
    fn read_code(*self) -> i32 { self.code.*.as(i32) }
}
^attrs.packed.bit
struct Outer {
    pad: u3,
    inner: Inner,
}
pub fn main() -> i32 {
    let o = Outer { pad: 5u3, inner: Inner { flag: true, code: 6u3 } };
    o.inner.read_code()
}
"#;
    let rep = check_source("i0044_f5_1b", f5_1b);
    let joined = rep.diagnostics.join("\n");
    assert!(
        rep.error_count > 0 && joined.contains("E2211"),
        "f5_1b packed.bit auto-ref must reject with E2211; diagnostics={joined}"
    );

    // Control: Whole-struct `*self` method and copying packed field to an aligned local remain valid.
    let whole_ctrl = r#"
struct Inner {
    v: i64,
    fn read(*self) -> i32 { self.v.*.as(i32) }
}
^attrs.packed.byte
struct Packed {
    pad: u8,
    inner: Inner,
    fn whole_pad(*self) -> i32 { self.pad.*.as(i32) }
}
pub fn main() -> i32 {
    let p = Packed { pad: 3u8, inner: Inner { v: 39i64 } };
    let pad_v = p.whole_pad();
    let copy_inner = p.inner;
    let sum = pad_v + copy_inner.read();
    if sum == 42i32 { 0i32 } else { sum }
}
"#;
    let out_ctrl = build_and_run("i0044_whole_ctrl", whole_ctrl, OptimizationLevel::O0);
    assert_eq!(
        out_ctrl.status.code(),
        Some(0),
        "whole packed *self control failed: stderr={}",
        String::from_utf8_lossy(&out_ctrl.stderr)
    );

    // f4_3c: `^attrs.packed.byte` struct with `Drop` field at offset 1 copies via `align 1` load
    // into a properly aligned temporary before invoking `Trace.drop_glue`.
    let f4_3c = r#"
struct Trace { id: i64, log: *i32 }
impl Drop for Trace {
    fn drop(*self) {
        let cur = self.log.*.*;
        self.log.*.* = cur + self.id.*.as(i32);
    }
}

^attrs.packed.byte
struct PackedDrop {
    pad: u8,
    t: Trace,
}

pub fn main() -> i32 {
    var log = 0i32;
    do {
        let p = PackedDrop { pad: 1u8, t: Trace { id: 7i64, log: log.ref } };
        let _ = p.pad;
    };
    if log == 7i32 { 0i32 } else { log }
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        let out = build_and_run("i0044_f4_3c", f4_3c, opt);
        assert_eq!(
            out.status.code(),
            Some(0),
            "f4_3c packed drop failed at {opt:?}: status={} stderr={}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        );
    }
    let ir = emit_llvm_ir("i0044_f4_3c_ir", f4_3c, OptimizationLevel::O0);
    assert!(
        ir.contains("packed_load") && ir.contains("align 1"),
        "O0 LLVM IR of PackedDrop.drop_glue must load unaligned field with align 1;\nIR snippet:\n{}",
        ir.lines()
            .filter(|l| l.contains("PackedDrop")
                || l.contains("packed_load")
                || l.contains("Trace")
                || l.contains("drop_glue"))
            .collect::<Vec<_>>()
            .join("\n")
    );
}

// ── Issue 0043 (Backend): Tail `resume` Arm Cleanup & `Continuation` `needs_drop` ──

#[test]
fn issue_0043_capturing_tail_resume_runs_arm_drops_and_cont_needs_drop() {
    // f5_2a: `arm_local` (id=1) MUST drop BEFORE tail `resume 10;`, then `after` (id=2) drops -> log == 12!
    // Also verify `Type.needs_drop(builtin.Continuation)` is `true` at both comptime and runtime.
    let f5_2a = r#"
effect ask(catch k: builtin.Continuation) -> i32;

struct Trace { id: i32, log: *i32 }
impl Drop for Trace {
    fn drop(*self) {
        let cur = self.log.*.*;
        self.log.*.* = cur * 10i32 + self.id.*;
    }
}

fn body(log: *i32) -> #[ask] i32 {
    let x = ask()#;
    let after = Trace { id: 2i32, log: log };
    x + after.id
}

const CONT_NEEDS_DROP_CT: bool = builtin.Type.needs_drop(builtin.Continuation);

pub fn main() -> i32 {
    if not CONT_NEEDS_DROP_CT { return 90i32; }
    if not builtin.Type.needs_drop(builtin.Continuation) { return 91i32; }
    var log = 0i32;
    let res = body(log.ref)# {
        ask(k) => {
            let arm_local = Trace { id: 1i32, log: log.ref };
            let _ = arm_local.id;
            resume 10i32;
        },
    };
    if res != 12i32 { return 92i32; }
    if log != 12i32 { return log; }

    -- Nested arm scopes must drop in strict LIFO order (inner=3, then outer=1) before after=2.
    var log2 = 0i32;
    let res2 = body(log2.ref)# {
        ask(k) => {
            let outer_arm = Trace { id: 1i32, log: log2.ref };
            let _ = outer_arm.id;
            do {
                let inner_arm = Trace { id: 3i32, log: log2.ref };
                let _ = inner_arm.id;
                resume 10i32;
            };
        },
    };
    if res2 != 12i32 { return 93i32; }
    if log2 != 312i32 { return log2 % 256i32; }
    0i32
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        let out = build_and_run("i0043_f5_2a", f5_2a, opt);
        assert_eq!(
            out.status.code(),
            Some(0),
            "f5_2a tail-resume arm cleanup failed at {opt:?}: status={} stderr={}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        );
    }
}
