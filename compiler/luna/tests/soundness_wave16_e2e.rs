//! Wave 16 Soundness E2E Regression Suite (`issues/0176`, `0177`, `0178`):
//! - `0176`: `coerce_to_expected_wrapper` must NOT treat symbolic error-row parameters
//!   (`Rigid`/`Bound`/`AssociatedType`/`FieldType`) as universal wildcards — rejecting all 4
//!   generic vectors (`![AErr]->![E]`, `![A]->![B]`, `![E]->![BErr]`, `if` join) and comptime
//!   `ct_transmute_err` at definition site (`E2202`), while preserving valid error-row embedding
//!   (`![A]->![A, B]`, `![AErr]->![AErr, E]`, `DecideAllocErr`).
//! - `0177`: `fcu_iir` (`lower.rs` + `llvm_emit.rs`) must emit function-wide LLVM `noalias`
//!   EXCLUSIVELY from `fcu_verify`-certified `PointerParamAttrs::NOALIAS` (never unilaterally from
//!   pairwise `separated(p0, p1)`), preventing `-O2` miscompilations on 3-param partial separation
//!   and `separated(p0, p1) + quote env_q`, while keeping `noalias` on clean 2-param `separated`.
//! - `0178`: `fcu_verify::memory_effects::verify_separated` is strictly default-deny (`E7307`),
//!   rejecting pointer-field indirection (`pr.a, pr.b`), `Param` vs `EnvParam`, `EnvParam` vs
//!   `EnvParam`, and `Global` vs `Param`, while accepting proven disjoint controls (`x.ref, y.ref`,
//!   `pt.x.ref, pt.y.ref`, `G1.ref, G2.ref`, assumed `separated(a, b)`).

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
            "luna_soundness_w16_{tag}_{}_{id}",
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
fn wave16_0176_symbolic_error_row_parametric_soundness() {
    let cache_holder = TempCase::new("shared_0176");
    let shared_cache = cache_holder.cache_dir();

    let reject_cases: &[(&str, &str)] = &[
        (
            "0176_v1_concrete_to_generic",
            r#"
struct AErr { raw: u64 }
fn make_a(v: u64) -> ![AErr] i32 { error AErr { raw: v } }
pub fn v1_concrete_to_generic(v: u64) -> ![E] i32 where E, {
    make_a(v)
}
pub fn main() -> i32 { 0 }
"#,
        ),
        (
            "0176_v2_generic_to_generic",
            r#"
fn id_rt(x: ![E] i32) -> &x ![E] i32 where E, { x }
pub fn v2_generic_to_generic(x: ![A] i32) -> &x ![B] i32 where A, B, {
    id_rt(x)
}
pub fn main() -> i32 { 0 }
"#,
        ),
        (
            "0176_v3_generic_to_concrete",
            r#"
struct BErr { ptr: *i32 }
fn id_rt(x: ![E] i32) -> &x ![E] i32 where E, { x }
pub fn v3_generic_to_concrete(x: ![E] i32) -> &x ![BErr] i32 where E, {
    id_rt(x)
}
pub fn main() -> i32 { 0 }
"#,
        ),
        (
            "0176_v4_if_join",
            r#"
struct AErr { raw: u64 }
fn make_a(v: u64) -> ![AErr] i32 { error AErr { raw: v } }
pub fn v4_if_join(c: bool, v: u64) -> ![E] i32 where E, {
    if c { make_a(v) } else { 0 }
}
pub fn main() -> i32 { 0 }
"#,
        ),
        (
            "0176_ct_transmute_err",
            r#"
struct AErr { raw: u64 }
struct BErr { msg: str }
comptime fn id_err(x: ![E] i32) -> ![E] i32 where E, { x }
comptime fn ct_transmute_err(x: ![A] i32) -> ![B] i32 where A, B, { id_err(x) }
pub fn main() -> i32 { 0 }
"#,
        ),
    ];

    for &(tag, src) in reject_cases {
        assert_check_rejects_with_code(tag, src, "E2202", &shared_cache);
    }

    // Positive controls: sound row widening (`![A] -> ![A, B]`, `![AErr] -> ![AErr, E]`) +
    // `std` `DecideAllocErr` container allocation (`Box`).
    let ok_src = r#"
use std.mem.Box;

struct AErr { code: i32 }
struct BErr { code: i32 }

fn make_a(c: i32) -> ![AErr] i32 { error AErr { code: c } }

fn widen_ab(x: ![A] i32) -> &x ![A, B] i32 where A, B, {
    x
}

fn widen_ae(c: i32) -> ![AErr, E] i32 where E, {
    make_a(c)
}

pub fn main() -> i32 {
    let b = Box<i32>.new(20);
    let r1 = widen_ab<.A = AErr, .B = BErr>(make_a(12)) match {
        v! => v,
        error AErr { code } => code,
        error BErr { code } => code + 100,
    };
    let r2 = widen_ae<.E = BErr>(10) match {
        v! => v,
        error AErr { code } => code,
        error BErr { code } => code + 100,
    };
    b.get() + r1 + r2
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        let code = build_and_run_exit_code("0176_ok", ok_src, opt, &shared_cache);
        assert_eq!(code, 42, "0176 positive control failed at {opt:?}: {code}");
    }
}

#[test]
fn wave16_0177_pairwise_separated_must_not_emit_global_noalias() {
    let cache_holder = TempCase::new("shared_0177");
    let shared_cache = cache_holder.cache_dir();

    let src = r#"
const DEF_VAL: i32 = 0;

^attrs.compilation.inline_never
fn read_write_partial_sep(p0: *i32, p1: *i32, p2: *i32) -> i32
where
    requires separated(p0, p1),
{
    let before = p0.*;
    p1.* = 1;
    p2.* = 42;
    let after = p0.*;
    if before == 10 { after } else { 0 }
}

^attrs.compilation.inline_never
fn write_then_read_alias(p0: *i32, p1: *i32, p2: *i32) -> i32
where
    requires separated(p0, p1),
{
    p1.* = 1;
    p0.* = 42;
    p2.*
}

^attrs.compilation.inline_never
fn sep_with_quote_env(p0: *i32, p1: *i32) -> i32
where
    requires separated(p0, p1),
    quote .env_q: lift *i32 = DEF_VAL.ref,
{
    let before = p0.*;
    p1.* = 1;
    env_q.* = 42;
    let after = p0.*;
    if before == 10 { after } else { 0 }
}

^attrs.compilation.inline_never
fn sep_clean_two_params(p0: *i32, p1: *i32) -> i32
where
    requires separated(p0, p1),
{
    let a = p0.*;
    p1.* = 32;
    a + p1.*
}

pub fn main() -> i32 {
    var x: i32 = 10;
    var y: i32 = 20;
    let r1 = read_write_partial_sep(x.ref, y.ref, x.ref);
    if r1 != 42 { return 1; }

    var x2: i32 = 10;
    var y2: i32 = 20;
    let r2 = write_then_read_alias(x2.ref, y2.ref, x2.ref);
    if r2 != 42 { return 2; }

    var x3: i32 = 10;
    var y3: i32 = 20;
    let r3 = sep_with_quote_env(x3.ref, y3.ref, .env_q = x3.ref);
    if r3 != 42 { return 3; }

    var x4: i32 = 10;
    var y4: i32 = 0;
    let r4 = sep_clean_two_params(x4.ref, y4.ref);
    if r4 != 42 { return 4; }

    42
}
"#;

    let ir = emit_ir("0177_ir", src, OptimizationLevel::O0, &shared_cache);
    let find_def = |name: &str| -> String {
        ir.lines()
            .find(|l| l.starts_with("define ") && l.contains(name))
            .unwrap_or_else(|| panic!("missing define for `{name}` in IR"))
            .to_string()
    };

    // Unsound partial-separation cases MUST NOT emit `noalias`!
    for bad_fn in [
        "read_write_partial_sep",
        "write_then_read_alias",
        "sep_with_quote_env",
    ] {
        let def = find_def(bad_fn);
        assert!(
            !def.contains("noalias"),
            "`{bad_fn}` must NOT emit global `noalias` when an unseparated param/env_param exists:\n{def}"
        );
    }

    // Positive control: clean 2-param `requires separated(p0, p1)` with no other alias-capable
    // params/globals/effects MUST still emit `noalias` on BOTH `%0` and `%1`!
    let clean_def = find_def("sep_clean_two_params");
    assert!(
        clean_def.matches("noalias").count() >= 2,
        "`sep_clean_two_params` should certify `noalias` on both separated params:\n{clean_def}"
    );

    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        let code = build_and_run_exit_code("0177_rt", src, opt, &shared_cache);
        assert_eq!(code, 42, "0177 failed at {opt:?}: exit code {code}");
    }
}

#[test]
fn wave16_0178_verify_separated_default_deny_and_controls() {
    let cache_holder = TempCase::new("shared_0178");
    let shared_cache = cache_holder.cache_dir();

    let preamble = r#"
^attrs.compilation.inline_never
fn need_sep(p0: *i32, p1: *i32) -> i32
where
    requires separated(p0, p1),
{
    let before = p0.*;
    p1.* = 42;
    let after = p0.*;
    if before == 10 { after } else { 0 }
}

struct Pair {
    a: *i32,
    b: *i32,
}
"#;

    let reject_cases: &[(&str, &str)] = &[
        (
            "0178_v1_local_struct_fields",
            r#"
fn v1() -> i32 {
    var x: i32 = 10;
    let pr = Pair { a: x.ref, b: x.ref };
    need_sep(pr.a, pr.b)
}
pub fn main() -> i32 { v1() }
"#,
        ),
        (
            "0178_v2_param_struct_fields",
            r#"
fn v2(pr: Pair) -> i32 {
    need_sep(pr.a, pr.b)
}
pub fn main() -> i32 {
    var x: i32 = 10;
    v2(Pair { a: x.ref, b: x.ref })
}
"#,
        ),
        (
            "0178_v3_param_vs_quote_env",
            r#"
fn v3(p: *i32) -> i32
where
    quote env_q: lift *i32,
{
    need_sep(p, env_q)
}
pub fn main() -> i32 {
    var x: i32 = 10;
    v3<.env_q = x.ref>(x.ref)
}
"#,
        ),
        (
            "0178_v4_two_quote_envs",
            r#"
fn v4() -> i32
where
    quote e0: lift *i32,
    quote e1: lift *i32,
{
    need_sep(e0, e1)
}
pub fn main() -> i32 {
    var x: i32 = 10;
    v4<.e0 = x.ref, .e1 = x.ref>()
}
"#,
        ),
        (
            "0178_v5_global_vs_param",
            r#"
static G: i32 = 10;
fn v5(p: *i32) -> i32 {
    need_sep(G.ref, p)
}
pub fn main() -> i32 { v5(G.ref) }
"#,
        ),
    ];

    for &(tag, body) in reject_cases {
        let full = format!("{preamble}\n{body}");
        assert_check_rejects_with_code(tag, &full, "E7307", &shared_cache);
    }

    // Positive controls: distinct locals, distinct direct non-pointer struct fields (`pt.x.ref, pt.y.ref`),
    // distinct static globals (`G1.ref, G2.ref`), and forwarded `requires separated(a, b)`.
    let ok_src = r#"
^attrs.compilation.inline_never
fn need_sep(p0: *i32, p1: *i32) -> i32
where
    requires separated(p0, p1),
{
    let a = p0.*;
    p1.* = 32;
    a + p1.*
}

struct Point {
    x: i32,
    y: i32,
}

static G1: i32 = 10;
static G2: i32 = 0;

fn forward_sep(a: *i32, b: *i32) -> i32
where
    requires separated(a, b),
{
    need_sep(a, b)
}

pub fn main() -> i32 {
    var x: i32 = 10;
    var y: i32 = 0;
    if need_sep(x.ref, y.ref) != 42 { return 1; }

    var pt = Point { x: 10, y: 0 };
    if need_sep(pt.x.ref, pt.y.ref) != 42 { return 2; }

    if need_sep(G1.ref, G2.ref) != 42 { return 3; }

    var a: i32 = 10;
    var b: i32 = 0;
    if forward_sep(a.ref, b.ref) != 42 { return 4; }

    42
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        let code = build_and_run_exit_code("0178_ok", ok_src, opt, &shared_cache);
        assert_eq!(code, 42, "0178 positive control failed at {opt:?}: {code}");
    }
}
