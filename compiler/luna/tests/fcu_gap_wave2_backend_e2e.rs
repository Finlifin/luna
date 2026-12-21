//! Wave 2B (`w2-iir-despec-union`) backend E2E test suite:
//! - `GAP-06-04` (`DIV-06-02`): User-defined structs named `Tuple`, `Array`, `Simd`, `List`,
//!   and `Slice` compile and execute natively without colliding with builtin layouts or intrinsics.
//! - Contextual `%c dyn Trait` native LLVM lowering: bare `dyn Trait`, empty-context `%c dyn Trait`,
//!   single-capture and multi-capture runtime-dependent `%c dyn Trait` (both pointer-carried and
//!   value-carried `quote` parameters) with multi-method vtables execute natively at O0 and O2.
//! - `CMP-06-01` / `GAP-06-15`: Win64 x86_64 continuation runtime LLVM IR emission (`VirtualAlloc` /
//!   `VirtualProtect` / `VirtualFree` + Win64 `xmm6..xmm15` context-switch assembly).
//! - `ROB-06`: Deterministic LLVM IR codegen across repeated compilations.

mod common;

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use fcu_iir::{LtoMode, OptimizationLevel};
use luna::fcu_driver::{FcuBuildOptions, build_path_fcu, emit_artifact_path_fcu};
use luna::host::TargetLayout;
use luna::host::fcu_codegen::SingleModuleArtifact;
use luna::host::fcu_continuations::emit_continuation_runtime_into_sink;
use luna::host::llvm_capi_builder::{LlvmBuilderEngine, LlvmBuilderOptions, LlvmCapiBuilderSink};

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

/// Self-cleaning RAII temporary directory (holds both test source and cache so `/tmp` stays clean).
struct TempCase {
    root: PathBuf,
}

impl TempCase {
    fn new(tag: &str) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(1);
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "luna_fcu_gap_w2_backend_{tag}_{}_{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("create temp case dir");
        Self { root }
    }

    fn cache_dir(&self) -> PathBuf {
        common::shared_cache_dir().clone()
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

fn build_and_run_exit_code(tag: &str, src: &str, opt_level: OptimizationLevel) -> i32 {
    let case = TempCase::new(tag);
    let entry = case.write("main.fl", src);
    let exe = case.root.join("prog");
    let cache = case.cache_dir();
    build_path_fcu(
        &entry,
        &sysroot_dir(),
        &cache,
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
    let cache = case.cache_dir();
    let bytes = emit_artifact_path_fcu(
        &entry,
        &sysroot_dir(),
        &cache,
        FcuBuildOptions {
            opt_level,
            lto_mode: LtoMode::None,
            jobs: 2,
            verify_modules: true,
            ..FcuBuildOptions::default()
        },
        SingleModuleArtifact::LlvmIr,
    )
    .unwrap_or_else(|e| panic!("[{tag}] emit LLVM IR failed:\n{e}"));
    String::from_utf8(bytes).expect("valid UTF-8 LLVM IR")
}

#[test]
fn user_defined_struct_tuple_array_simd_list_slice_execute_natively() {
    let src = r#"
struct Tuple {
    a: i64,
    b: i64,
}

struct Array {
    x: i32,
    y: i32,
    z: i32,
}

struct Simd {
    lo: u32,
    hi: u32,
}

struct List {
    head: i32,
    len: i32,
}

struct Slice {
    tag: i32,
    count: i32,
}

fn sum_tuple(t: Tuple) -> i64 = t.a + t.b;

fn sum_array(a: Array) -> i32 = a.x + a.y + a.z;

fn sum_simd(s: Simd) -> u32 = s.lo + s.hi;

fn sum_list(l: List) -> i32 = l.head * l.len;

fn sum_slice(s: Slice) -> i32 = s.tag + s.count;

pub fn main() -> i32 {
    let t = Tuple { a: 10i64, b: 15i64 };
    let a = Array { x: 1i32, y: 2i32, z: 3i32 };
    let s = Simd { lo: 4u32, hi: 5u32 };
    let l = List { head: 3i32, len: 4i32 };
    let sl = Slice { tag: 7i32, count: 8i32 };

    let total = sum_tuple(t).as(i32)
        + sum_array(a)
        + sum_simd(s).as(i32)
        + sum_list(l)
        + sum_slice(sl);
    -- 25 + 6 + 9 + 12 + 15 = 67
    if total == 67i32 { 0i32 } else { total }
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        let code = build_and_run_exit_code("user_named_structs", src, opt);
        assert_eq!(
            code, 0,
            "user-defined Tuple/Array/Simd/List/Slice failed at {opt:?}"
        );
    }
}

#[test]
fn bare_and_contextual_dyn_trait_execute_natively() {
    let src = r#"
struct Storage {
    value: i32,
}

struct Scale {
    factor: i32,
}

trait Reading {
    fn read(*self) -> i32;
    fn read_plus(*self, delta: i32) -> i32;
}

struct Gauge {
    value: i32,
}

impl Reading for Gauge {
    fn read(*self) -> i32 = self.value.*;
    fn read_plus(*self, delta: i32) -> i32 = self.value.* + delta;
}

struct Handle
where quote store: lift *Storage
{
    bias: i32,
}

impl Reading for Handle<store>
where quote store: lift *Storage
{
    fn read(*self) -> i32 = store.value.* + self.bias.*;
    fn read_plus(*self, delta: i32) -> i32 = store.value.* + self.bias.* + delta;
}

struct ScaledHandle
where quote store: lift *Storage, quote sc: lift *Scale
{
    bias: i32,
}

impl Reading for ScaledHandle<store, sc>
where quote store: lift *Storage, quote sc: lift *Scale
{
    fn read(*self) -> i32 = store.value.* * sc.factor.* + self.bias.*;
    fn read_plus(*self, delta: i32) -> i32 = store.value.* * sc.factor.* + self.bias.* + delta;
}

fn read_bare(r: *dyn Reading) -> i32 = r.read();

fn read_bare_plus(r: *dyn Reading, d: i32) -> i32 = r.read_plus(d);

fn relay_reading(r: %c *dyn Reading) -> %c *dyn Reading
where c: Type.vars.Closure
{
    r
}

fn read_contextual(r: %c *dyn Reading) -> i32
where c: Type.vars.Closure
{
    r.read()
}

fn read_contextual_plus(r: %c *dyn Reading, d: i32) -> i32
where c: Type.vars.Closure
{
    r.read_plus(d)
}

pub fn main() -> i32 {
    -- 1. Bare dyn Trait + empty contextual %c dyn Trait
    let g = Gauge { value: 10i32 };
    let a = read_bare(g.ref.dyn(Reading));
    let b = read_bare_plus(g.ref.dyn(Reading), 5i32);
    let c = read_contextual(relay_reading(g.ref.dyn(Reading)));

    -- 2. Single runtime-dependent capture in %c dyn Trait
    let st = Storage { value: 30i32 };
    let h = Handle<st.ref> { bias: 12i32 };
    let d = read_contextual(relay_reading(h.ref.dyn(Reading)));
    let e = read_contextual_plus(relay_reading(h.ref.dyn(Reading)), 8i32);

    -- 3. Multi-capture runtime-dependent %c dyn Trait
    let sc = Scale { factor: 3i32 };
    let sh = ScaledHandle<st.ref, sc.ref> { bias: 7i32 };
    let f = read_contextual(relay_reading(sh.ref.dyn(Reading)));
    let k = read_contextual_plus(relay_reading(sh.ref.dyn(Reading)), 3i32);

    -- a=10, b=15, c=10, d=42, e=50, f=97, k=100
    if a == 10i32
        and b == 15i32
        and c == 10i32
        and d == 42i32
        and e == 50i32
        and f == 97i32
        and k == 100i32
    {
        0i32
    } else {
        1i32
    }
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        let code = build_and_run_exit_code("contextual_dyn_trait", src, opt);
        assert_eq!(code, 0, "contextual %c dyn Trait failed at {opt:?}");
    }
}

#[test]
fn win64_continuation_runtime_ir_verifies_in_llvm() {
    let engine = LlvmBuilderEngine::discover_default().expect("load libLLVM");
    let win_triple = "x86_64-pc-windows-msvc";
    let target = TargetLayout {
        triple: win_triple.to_string(),
        data_layout:
            "e-m:w-p270:32:32-p271:32:32-p272:64:64-i64:64-i128:128-f80:128-n8:16:32:64-S128"
                .to_string(),
        pointer_bits: 64,
    };
    let mut sink = LlvmCapiBuilderSink::new(
        engine,
        LlvmBuilderOptions::new(target, OptimizationLevel::O0, LtoMode::None),
    );
    emit_continuation_runtime_into_sink(&mut sink, win_triple)
        .expect("emit Win64 continuation runtime");
    let ir = sink
        .print_module_ir_for_inspection()
        .expect("print Win64 continuation runtime LLVM IR");
    assert!(ir.contains("VirtualAlloc"), "missing VirtualAlloc:\n{ir}");
    assert!(
        ir.contains("VirtualProtect"),
        "missing VirtualProtect:\n{ir}"
    );
    assert!(ir.contains("VirtualFree"), "missing VirtualFree:\n{ir}");
    assert!(
        ir.contains("movups %xmm15, 152(%rsp)"),
        "missing Win64 XMM15 save/restore asm"
    );
    assert!(
        !ir.contains("declare ptr @mmap"),
        "Win64 runtime must not declare POSIX mmap"
    );
    assert!(
        !ir.contains("declare i32 @mprotect"),
        "Win64 runtime must not declare POSIX mprotect"
    );
}

#[test]
fn deterministic_llvm_ir_codegen_across_runs() {
    let src = r#"
enum Mode {
    alpha { x: i32 },
    beta { y: i32 },
    gamma,
}

derive Clone, Copy for Mode;

trait Eval {
    fn eval(*self, k: i32) -> i32;
}

struct Bias {
    n: i32,
}

struct Runner
where quote b: lift *Bias
{
    m: Mode,
}

impl Eval for Runner<b>
where quote b: lift *Bias
{
    fn eval(*self, k: i32) -> i32 {
        let base = self.m.* match {
            .alpha { x } => x + k,
            .beta { y } => y * 2i32 + k,
            .gamma => k,
        };
        base + b.n.*
    }
}

fn call_eval(e: %c *dyn Eval, k: i32) -> i32
where c: Type.vars.Closure
{
    e.eval(k)
}

pub fn main() -> i32 {
    let b = Bias { n: 5i32 };
    let r = Runner<b.ref> { m: Mode.beta { y: 10i32 } };
    let v = call_eval(r.ref.dyn(Eval), 7i32);
    if v == 32i32 { 0i32 } else { 1i32 }
}
"#;
    let ir_1 = emit_llvm_ir("det_run_1", src, OptimizationLevel::O0);
    let ir_2 = emit_llvm_ir("det_run_2", src, OptimizationLevel::O0);
    assert_eq!(
        ir_1, ir_2,
        "LLVM IR output must be byte-for-byte deterministic across independent runs"
    );
}

#[test]
fn indexed_constant_arrays_preserve_elements_and_enum_tags() {
    let source = r#"
use std.prelude.*;
enum Mode { first, second, third }
derive Clone, Copy, Eq for Mode;
const MODES: Array<Mode, 3> = [Mode.third, Mode.second, Mode.first];
const VALUES: Array<u32, 3> = [1u32, 4u32, 7u32];
pub fn main() -> i32 {
    for i in 0usize..3usize {
        return 1i32 while VALUES[i].* != 1u32 + i.as(u32) * 3u32;
        let mode = MODES[i].*;
        let code = mode match { .first => 2usize, .second => 1usize, .third => 0usize, }
        return 2i32 while i != code;
    }
    0i32
}
"#;
    for level in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(build_and_run_exit_code("constant-array", source, level), 0);
    }
}
