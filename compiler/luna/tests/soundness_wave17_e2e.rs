//! Wave 17 Soundness E2E Regression Suite (`issues/0179`, `0180`):
//! - `0179`: Exact IEEE-754 `f16` / `bf16` / `f32` literals (including negative and integer-to-float
//!   coercions), `comptime const`s, `static` globals, `match` patterns, and comptime vs runtime
//!   `f16`/`bf16` arithmetic parity — no silent `f64` bit-truncation to `0.0` or garbage.
//! - `0180`: `ExprView::DynCall` enforces trait method `requires separated(...)` contracts via
//!   `verify_separated` (`E7307`), rejecting both `(p0, p1)` and `(self, p0)` aliasing on default
//!   methods, bodyless trait methods, and contextual `%c dyn Trait`, while accepting proven
//!   disjoint controls at `-O0` and `-O2`.

mod common;

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use fcu_iir::{LtoMode, OptimizationLevel};
use luna::fcu_driver::{FcuBuildOptions, build_path_fcu, check_path_fcu, emit_artifact_path_fcu};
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
            "luna_soundness_w17_{tag}_{}_{id}",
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

fn build_and_run_exit_code(
    tag: &str,
    src: &str,
    opt_level: OptimizationLevel,
    shared_cache: &PathBuf,
) -> i32 {
    let case = TempCase::new(tag);
    let entry = case.write("main.fl", src);
    let exe = case.root.join("prog");
    build_path_fcu(
        &entry,
        &sysroot_dir(),
        shared_cache,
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

fn emit_ir(tag: &str, src: &str, opt_level: OptimizationLevel, shared_cache: &PathBuf) -> String {
    let case = TempCase::new(tag);
    let entry = case.write("main.fl", src);
    let bytes = emit_artifact_path_fcu(
        &entry,
        &sysroot_dir(),
        shared_cache,
        FcuBuildOptions {
            opt_level,
            lto_mode: LtoMode::None,
            jobs: 2,
            verify_modules: true,
            ..FcuBuildOptions::default()
        },
        SingleModuleArtifact::LlvmIr,
    )
    .unwrap_or_else(|e| panic!("[{tag} {opt_level:?}] emit IR failed:\n{e}"));
    String::from_utf8(bytes).expect("valid UTF-8 LLVM IR")
}

fn assert_check_rejects_with_code(
    tag: &str,
    src: &str,
    expected_code: &str,
    shared_cache: &PathBuf,
) {
    let case = TempCase::new(tag);
    let entry = case.write("main.fl", src);
    let report = check_path_fcu(&entry, &sysroot_dir(), shared_cache, 2)
        .unwrap_or_else(|e| panic!("[{tag}] check_path_fcu failed unexpectedly: {e}"));
    let joined = report.diagnostics.join("\n");
    assert!(
        report.error_count > 0 && joined.contains(expected_code),
        "[{tag}] expected rejection with `{expected_code}`, got error_count={}:\n{joined}",
        report.error_count
    );
}

#[test]
fn wave17_0179_f16_bf16_and_f32_int_literals_consts_statics_and_matches() {
    let cache_holder = TempCase::new("shared_0179");
    let cache = cache_holder.cache_dir();

    // 1. Repro 1 (w49_10b): f16 / bf16 / f32 literals, comptime consts, statics (positive & negative).
    let repro1 = r#"
comptime const C_F16: f16 = 1.5;
comptime const C_BF16: bf16 = 1.5;
comptime const C_F32: f32 = 1.5;
comptime const C_F16_NEG: f16 = -1.5;
comptime const C_BF16_NEG: bf16 = -1.5;

static S_F16: f16 = 1.5;
static S_BF16: bf16 = 1.5;
static S_F32: f32 = 1.5;
static S_F16_NEG: f16 = -1.5;
static S_BF16_NEG: bf16 = -1.5;

^attrs.compilation.inline_never
fn id_f16(x: f16) -> f16 { return x; }
^attrs.compilation.inline_never
fn id_bf16(x: bf16) -> bf16 { return x; }
^attrs.compilation.inline_never
fn id_f32(x: f32) -> f32 { return x; }

pub fn main() -> i32 {
    let a: f16 = 1.5;
    let b: bf16 = 1.5;
    let c: f32 = 1.5;
    let d: f16 = C_F16;
    let e: bf16 = C_BF16;
    let f: f32 = C_F32;
    let g: f16 = S_F16;
    let h: bf16 = S_BF16;
    let i: f32 = S_F32;
    let na: f16 = -1.5;
    let nb: bf16 = -1.5;

    var fails: i32 = 0;
    let zero16: f16 = 0.0;
    let zerobf: bf16 = 0.0;
    let zero32: f32 = 0.0;
    if id_f16(a) == zero16 { fails = fails + 1; }
    if id_bf16(b) == zerobf { fails = fails + 2; }
    if id_f32(c) == zero32 { fails = fails + 4; }
    if id_f16(d) != id_f16(a) { fails = fails + 8; }
    if id_bf16(e) != id_bf16(b) { fails = fails + 16; }
    if id_f32(f) != id_f32(c) { fails = fails + 32; }
    if id_f16(g) != id_f16(a) { fails = fails + 64; }
    if id_bf16(h) != id_bf16(b) { fails = fails + 128; }
    if id_f32(i) != id_f32(c) { fails = fails + 256; }
    if id_f16(na) != id_f16(C_F16_NEG) or id_f16(na) != id_f16(S_F16_NEG) { fails = fails + 512; }
    if id_bf16(nb) != id_bf16(C_BF16_NEG) or id_bf16(nb) != id_bf16(S_BF16_NEG) { fails = fails + 1024; }
    if id_f16(a) + id_f16(na) != zero16 { fails = fails + 2048; }
    if id_bf16(b) + id_bf16(nb) != zerobf { fails = fails + 4096; }
    if fails == 0 { return 42; }
    return fails;
}
"#;
    let ir1 = emit_ir("0179_repro1_ir", repro1, OptimizationLevel::O0, &cache);
    assert!(
        ir1.contains("half 0xH3E00"),
        "expected exact f16 1.5 (`half 0xH3E00`) in LLVM IR:\n{ir1}"
    );
    assert!(
        ir1.contains("bfloat 0xR3FC0"),
        "expected exact bf16 1.5 (`bfloat 0xR3FC0`) in LLVM IR:\n{ir1}"
    );
    assert!(
        ir1.contains("float 1.500000e+00"),
        "expected exact f32 1.5 (`float 1.500000e+00`) in LLVM IR:\n{ir1}"
    );
    assert!(
        ir1.contains("half 0xHBE00"),
        "expected exact f16 -1.5 (`half 0xHBE00`) in LLVM IR:\n{ir1}"
    );
    assert!(
        ir1.contains("bfloat 0xRBFC0"),
        "expected exact bf16 -1.5 (`bfloat 0xRBFC0`) in LLVM IR:\n{ir1}"
    );
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(
            build_and_run_exit_code("0179_repro1", repro1, opt, &cache),
            42,
            "0179 repro1 (literals/consts/statics) failed at {opt:?}"
        );
    }

    // 2. Repro 2 (w49_10c): static float initialized from integer literal + match on f16 / bf16.
    let repro2 = r#"
static S_F32_FROM_INT: f32 = 3;
static S_F16_FROM_INT: f16 = 3;
static S_BF16_FROM_INT: bf16 = 3;

^attrs.compilation.inline_never
fn match_f16(x: f16) -> i32 {
    return x match {
        1.5 => 10,
        0.0 => 20,
        -1.5 => 25,
        _ => 30,
    };
}

^attrs.compilation.inline_never
fn match_bf16(x: bf16) -> i32 {
    return x match {
        1.5 => 10,
        0.0 => 20,
        -1.5 => 25,
        _ => 30,
    };
}

pub fn main() -> i32 {
    var fails: i32 = 0;
    let a: f16 = 1.5;
    let z16: f16 = 0.0;
    let n16: f16 = -1.5;
    let o16: f16 = 2.5;
    let b: bf16 = 1.5;
    let zbf: bf16 = 0.0;
    let nbf: bf16 = -1.5;
    let obf: bf16 = 2.5;

    if match_f16(a) != 10 { fails = fails + 1; }
    if match_f16(z16) != 20 { fails = fails + 2; }
    if match_f16(n16) != 25 { fails = fails + 4; }
    if match_f16(o16) != 30 { fails = fails + 8; }

    if match_bf16(b) != 10 { fails = fails + 16; }
    if match_bf16(zbf) != 20 { fails = fails + 32; }
    if match_bf16(nbf) != 25 { fails = fails + 64; }
    if match_bf16(obf) != 30 { fails = fails + 128; }

    let three32: f32 = 3.0;
    let three16: f16 = 3.0;
    let threebf: bf16 = 3.0;
    if S_F32_FROM_INT != three32 { fails = fails + 256; }
    if S_F16_FROM_INT != three16 { fails = fails + 512; }
    if S_BF16_FROM_INT != threebf { fails = fails + 1024; }
    if fails == 0 { return 42; }
    return fails;
}
"#;
    let ir2 = emit_ir("0179_repro2_ir", repro2, OptimizationLevel::O0, &cache);
    assert!(
        ir2.contains("float 3.000000e+00"),
        "expected `S_F32_FROM_INT` to emit `float 3.000000e+00`:\n{ir2}"
    );
    assert!(
        ir2.contains("half 0xH4200"),
        "expected `S_F16_FROM_INT` to emit `half 0xH4200`:\n{ir2}"
    );
    assert!(
        ir2.contains("bfloat 0xR4040"),
        "expected `S_BF16_FROM_INT` to emit `bfloat 0xR4040`:\n{ir2}"
    );
    assert!(
        ir2.contains("0xH3E00") && ir2.contains("0xR3FC0"),
        "expected f16/bf16 match arms to compare against `0xH3E00` and `0xR3FC0`:\n{ir2}"
    );
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(
            build_and_run_exit_code("0179_repro2", repro2, opt, &cache),
            42,
            "0179 repro2 (static int->float + match f16/bf16) failed at {opt:?}"
        );
    }

    // 3. Repro 3 (w49_10a): comptime vs runtime bf16 & f16 arithmetic parity.
    let repro3 = r#"
^attrs.compilation.inline_never
fn div_bf16(a: bf16, b: bf16) -> bf16 { return a / b; }
^attrs.compilation.inline_never
fn add_bf16(a: bf16, b: bf16) -> bf16 { return a + b; }
^attrs.compilation.inline_never
fn mul_bf16(a: bf16, b: bf16) -> bf16 { return a * b; }
^attrs.compilation.inline_never
fn div_f16(a: f16, b: f16) -> f16 { return a / b; }
^attrs.compilation.inline_never
fn add_f16(a: f16, b: f16) -> f16 { return a + b; }
^attrs.compilation.inline_never
fn mul_f16(a: f16, b: f16) -> f16 { return a * b; }

comptime const BF16_A: bf16 = 1.5;
comptime const BF16_B: bf16 = 2.25;
comptime const CT_BF16_DIV: bf16 = BF16_A / BF16_B;
comptime const CT_BF16_ADD: bf16 = BF16_A + BF16_B;
comptime const CT_BF16_MUL: bf16 = BF16_A * BF16_B;

comptime const F16_A: f16 = 1.5;
comptime const F16_B: f16 = 2.25;
comptime const CT_F16_DIV: f16 = F16_A / F16_B;
comptime const CT_F16_ADD: f16 = F16_A + F16_B;
comptime const CT_F16_MUL: f16 = F16_A * F16_B;

pub fn main() -> i32 {
    var fails: i32 = 0;
    if div_bf16(BF16_A, BF16_B) != CT_BF16_DIV { fails = fails + 1; }
    if add_bf16(BF16_A, BF16_B) != CT_BF16_ADD { fails = fails + 2; }
    if mul_bf16(BF16_A, BF16_B) != CT_BF16_MUL { fails = fails + 4; }
    if div_f16(F16_A, F16_B) != CT_F16_DIV { fails = fails + 8; }
    if add_f16(F16_A, F16_B) != CT_F16_ADD { fails = fails + 16; }
    if mul_f16(F16_A, F16_B) != CT_F16_MUL { fails = fails + 32; }
    if fails == 0 { return 42; }
    return fails;
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(
            build_and_run_exit_code("0179_repro3", repro3, opt, &cache),
            42,
            "0179 repro3 (comptime/runtime f16 & bf16 arithmetic parity) failed at {opt:?}"
        );
    }
}

#[test]
fn wave17_0180_dyncall_enforces_verify_separated_and_controls() {
    let cache_holder = TempCase::new("shared_0180");
    let cache = cache_holder.cache_dir();

    let trait_defs = r#"
trait SepOp {
    ^attrs.compilation.inline_never
    fn run(*self, p0: *i32, p1: *i32) -> i32
        where
            requires separated(self, p0),
            requires separated(self, p1),
            requires separated(p0, p1)
    {
        let before = p0.*;
        p1.* = 42;
        let after = p0.*;
        return after - before;
    }

    ^attrs.compilation.inline_never
    fn touch_self(*self, p0: *i32) -> i32
        where requires separated(self, p0)
    {
        let before = p0.*;
        self.write_val(42);
        let after = p0.*;
        return after - before;
    }

    fn bodyless_touch(*self, p0: *i32) -> i32
        where requires separated(self, p0);

    fn write_val(*self, v: i32);
}

struct Adder {
    v: i32,
}

impl SepOp for Adder {
    ^attrs.compilation.inline_never
    fn bodyless_touch(*self, p0: *i32) -> i32 {
        let before = p0.*;
        self.v.* = 42;
        let after = p0.*;
        return after - before;
    }

    ^attrs.compilation.inline_never
    fn write_val(*self, v: i32) {
        self.v.* = v;
    }
}
"#;

    // 1. Vector 1 (w49_11g): arg-arg aliasing through `dyn SepOp` -> E7307.
    assert_check_rejects_with_code(
        "0180_dyn_arg_alias",
        &format!(
            "{trait_defs}\n\
pub fn main() -> i32 {{\n\
    var x: i32 = 10;\n\
    var a = Adder {{ v: 1 }};\n\
    let d: *dyn SepOp = a.ref.dyn(SepOp);\n\
    return d.run(x.ref, x.ref);\n\
}}\n"
        ),
        "E7307",
        &cache,
    );

    // 2. Vector 2 (w49_11g): self-arg aliasing through `dyn SepOp` -> E7307.
    assert_check_rejects_with_code(
        "0180_dyn_self_alias",
        &format!(
            "{trait_defs}\n\
pub fn main() -> i32 {{\n\
    var a = Adder {{ v: 10 }};\n\
    let d: *dyn SepOp = a.ref.dyn(SepOp);\n\
    return d.touch_self(a.v.ref);\n\
}}\n"
        ),
        "E7307",
        &cache,
    );

    // 3. Vector 3: bodyless trait method `requires separated(self, p0)` through `dyn SepOp` -> E7307.
    assert_check_rejects_with_code(
        "0180_dyn_bodyless_self_alias",
        &format!(
            "{trait_defs}\n\
pub fn main() -> i32 {{\n\
    var a = Adder {{ v: 10 }};\n\
    let d: *dyn SepOp = a.ref.dyn(SepOp);\n\
    return d.bodyless_touch(a.v.ref);\n\
}}\n"
        ),
        "E7307",
        &cache,
    );

    // 4. Vector 4: contextual `%c *dyn SepOp` arg-arg and self-arg aliasing -> E7307.
    assert_check_rejects_with_code(
        "0180_ctx_dyn_arg_alias",
        &format!(
            "{trait_defs}\n\
fn call_ctx(d: %c *dyn SepOp, x: *i32) -> i32 where c: Type.vars.Closure {{\n\
    return d.run(x, x);\n\
}}\n\
pub fn main() -> i32 {{\n\
    var x: i32 = 10;\n\
    var a = Adder {{ v: 1 }};\n\
    return call_ctx(a.ref.dyn(SepOp), x.ref);\n\
}}\n"
        ),
        "E7307",
        &cache,
    );

    assert_check_rejects_with_code(
        "0180_ctx_dyn_self_alias",
        &format!(
            "{trait_defs}\n\
fn call_ctx_self(d: %c *dyn SepOp, p0: *i32) -> i32 where c: Type.vars.Closure {{\n\
    return d.touch_self(p0);\n\
}}\n\
pub fn main() -> i32 {{\n\
    var a = Adder {{ v: 10 }};\n\
    return call_ctx_self(a.ref.dyn(SepOp), a.v.ref);\n\
}}\n"
        ),
        "E7307",
        &cache,
    );

    // 5. Positive controls: genuinely disjoint args & self pass cleanly at -O0 and -O2.
    let positive = format!(
        "{trait_defs}\n\
fn call_ctx_ok(d: %c *dyn SepOp) -> i32\n\
where\n\
    c: Type.vars.Closure\n\
{{\n\
    var x2: i32 = 10;\n\
    var y2: i32 = 20;\n\
    let r = d.run(x2.ref, y2.ref);\n\
    if r == 0 and y2 == 42 {{ return 0; }}\n\
    return 1;\n\
}}\n\
pub fn main() -> i32 {{\n\
    var x: i32 = 10;\n\
    var y: i32 = 20;\n\
    var other: i32 = 5;\n\
    var a = Adder {{ v: 1 }};\n\
    let d: *dyn SepOp = a.ref.dyn(SepOp);\n\
    let r1 = d.run(x.ref, y.ref);\n\
    let r2 = d.touch_self(other.ref);\n\
    let r3 = d.bodyless_touch(other.ref);\n\
    let r4 = call_ctx_ok(a.ref.dyn(SepOp));\n\
    if r1 == 0 and r2 == 0 and r3 == 0 and r4 == 0 and y == 42 and a.v == 42 {{\n\
        return 42;\n\
    }}\n\
    return 1;\n\
}}\n"
    );
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(
            build_and_run_exit_code("0180_positive_disjoint", &positive, opt, &cache),
            42,
            "0180 positive disjoint dyn controls failed at {opt:?}"
        );
    }
}
