//! End-to-end verification suite for Wave 2F (`CMP-05-01` Sound Arithmetic & Termination Prover):
//! 1. Provable well-founded `decreases` loops (countdown, count-up with invariants, halving)
//!    certify `VerifyFlags::TERMINATES`, satisfy `verified fn` + `^attrs.purity.p5`, emit LLVM
//!    `willreturn`, and execute with exact runtime results.
//! 2. Provable direct self-recursion with well-founded `decreases` certifies `TERMINATES`,
//!    passes `verified fn` + `^attrs.purity.p5`, emits LLVM `willreturn`, and runs cleanly.
//! 3. Divergent, non-decreasing, conditional-skip, and overflow-unsafe `decreases` loops /
//!    self-recursions remain strictly rejected in `verified fn` (`E7504`) and `^attrs.purity.p5`
//!    (`E7501`) and NEVER emit LLVM `willreturn` (100% soundness preservation of Wave 1D `SND-05-01`).
//! 4. Path-sensitive linear arithmetic, unsigned non-negativity, early-return refinement,
//!    transitive difference constraints, `ensures` return-value binding, and pointer-alias
//!    soundness in `verified fn`.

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
        let root = std::env::temp_dir().join(format!(
            "luna_fcu_gap_w2_verify_{tag}_{}_{id}",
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

fn assert_has_error_code(report: &FcuCheckReport, code: u32, ctx: &str) {
    let needle = format!("E{code:04}");
    assert!(
        report.error_count > 0 && report.diagnostics.iter().any(|d| d.contains(&needle)),
        "[{ctx}] expected diagnostic {needle}, got error_count={} diags={:?}",
        report.error_count,
        report.diagnostics
    );
}

fn extract_fn_define_line<'a>(ir: &'a str, name_fragment: &str) -> Option<&'a str> {
    ir.lines()
        .find(|line| line.starts_with("define ") && line.contains(name_fragment))
}

fn fn_has_llvm_attr(ir: &str, name_fragment: &str, attr_needle: &str) -> bool {
    let Some(def_line) = extract_fn_define_line(ir, name_fragment) else {
        panic!("could not find LLVM define for `{name_fragment}` in IR:\n{ir}");
    };
    if def_line.contains(attr_needle) {
        return true;
    }
    for token in def_line.split_whitespace() {
        if let Some(rest) = token.strip_prefix('#')
            && rest.chars().all(|c| c.is_ascii_digit())
        {
            let prefix = format!("attributes #{rest} =");
            if let Some(attr_line) = ir.lines().find(|l| l.starts_with(&prefix))
                && attr_line.contains(attr_needle)
            {
                return true;
            }
        }
    }
    false
}

#[test]
fn w2_provable_decreases_loops_emit_willreturn_and_pass_verified_p5() {
    let src = r#"
^attrs.purity.p5
pub verified fn sum_countdown(n: i32) -> i32 {
    var i: i32 = n;
    var acc: i32 = 0i32;
    while i > 0i32 {
        decreases i;
        acc = acc + i;
        i = i - 1i32;
    }
    acc
}

^attrs.purity.p5
pub verified fn count_up_invariant(n: i32) -> r: i32
where
    requires n >= 0i32,
    ensures r == n,
{
    var i: i32 = 0i32;
    while i < n {
        invariant i >= 0i32;
        invariant i <= n;
        decreases n - i;
        i = i + 1i32;
    }
    i
}

^attrs.purity.p5
pub verified fn log2_steps(x: u32) -> i32 {
    var n: u32 = x;
    var steps: i32 = 0i32;
    while n > 0u32 {
        decreases n;
        steps = steps + 1i32;
        n = n / 2u32;
    }
    steps
}

pub fn call_proven_loops() -> i32 {
    sum_countdown(5i32) + count_up_invariant(7i32) + log2_steps(8u32)
}

pub fn main() -> i32 {
    call_proven_loops()
}
"#;
    let rep = check_source("w2_provable_loops_check", src);
    assert_eq!(
        rep.error_count, 0,
        "provable verified + p5 loops should pass cleanly: {:?}",
        rep.diagnostics
    );

    // Note: `fcu_iir/src/llvm_emit.rs:3280` conservatively sets `may_trap` on any function whose
    // own body contains a `TermId::NEVER` node (such as lowered `break`), so we verify `TERMINATES`
    // + `NO_TRAP_OR_UNWIND` end-to-end via `call_proven_loops` (whose LLVM `willreturn` requires
    // EVERY callee summary in `Fcu::summaries` to carry both `TERMINATES` and `NO_TRAP_OR_UNWIND`).
    let ir = emit_llvm_ir("w2_provable_loops_ir", src, OptimizationLevel::O0);
    assert!(
        fn_has_llvm_attr(&ir, "call_proven_loops", "willreturn"),
        "caller of proven P5/verified loops MUST emit LLVM `willreturn`:\n{ir}"
    );

    let out = build_and_run("w2_provable_loops_run", src, OptimizationLevel::O0);
    // sum_countdown(5) = 15, count_up_invariant(7) = 7, log2_steps(8) = 4 => 26
    assert_eq!(out.status.code(), Some(26));
}

#[test]
fn w2_provable_self_recursion_emits_willreturn_and_passes_verified_p5() {
    let src = r#"
^attrs.purity.p5
pub verified fn rec_sum(n: i32) -> i32
where
    decreases n,
{
    if n <= 0i32 {
        0i32
    } else {
        n + rec_sum(n - 1i32)
    }
}

pub fn main() -> i32 {
    rec_sum(6i32)
}
"#;
    let rep = check_source("w2_provable_rec_check", src);
    assert_eq!(
        rep.error_count, 0,
        "provable verified + p5 self-recursion should pass cleanly: {:?}",
        rep.diagnostics
    );

    let ir = emit_llvm_ir("w2_provable_rec_ir", src, OptimizationLevel::O0);
    assert!(
        fn_has_llvm_attr(&ir, "rec_sum", "willreturn"),
        "proven self-recursion MUST emit LLVM `willreturn`:\n{ir}"
    );

    let out = build_and_run("w2_provable_rec_run", src, OptimizationLevel::O0);
    assert_eq!(out.status.code(), Some(21));
}

#[test]
fn w2_unproven_or_overflow_unsafe_decreases_remains_rejected_without_willreturn() {
    // 1. Safe functions with unproven / overflow-unsafe / conditional-skip decreases MUST NOT get `willreturn`.
    let safe_src = r#"
pub fn bad_const_dec(flag: bool) -> i32 {
    while flag {
        decreases 1i32;
    }
    0i32
}

pub fn bad_overflow_step2(n: i32) -> i32 {
    var i: i32 = 0i32;
    while i < n {
        decreases n - i;
        i = i + 2i32;
    }
    i
}

pub fn bad_conditional_dec(n: i32, cond: bool) -> i32 {
    var i: i32 = n;
    while i > 0i32 {
        decreases i;
        if cond {
            i = i - 1i32;
        }
    }
    i
}

pub fn bad_rec_same(n: i32) -> i32
where
    decreases n,
{
    if n <= 0i32 {
        0i32
    } else {
        bad_rec_same(n)
    }
}

pub fn main() -> i32 {
    bad_const_dec(false) + bad_overflow_step2(0i32) + bad_conditional_dec(0i32, true) + bad_rec_same(0i32)
}
"#;
    let ir = emit_llvm_ir("w2_unproven_no_willreturn", safe_src, OptimizationLevel::O0);
    for fname in [
        "bad_const_dec",
        "bad_overflow_step2",
        "bad_conditional_dec",
        "bad_rec_same",
    ] {
        assert!(
            !fn_has_llvm_attr(&ir, fname, "willreturn"),
            "unproven `{fname}` MUST NOT emit LLVM `willreturn`:\n{ir}"
        );
    }

    // 2. Overflow-unsafe `i = i + 2` in `verified fn` MUST be rejected with `E7504`.
    let bad_verified_step2 = r#"
verified fn step2_unbounded(n: i32) -> i32 {
    var i: i32 = 0i32;
    while i < n {
        decreases n - i;
        i = i + 2i32;
    }
    i
}

pub fn main() -> i32 { 0i32 }
"#;
    let rep = check_source("w2_bad_verified_step2", bad_verified_step2);
    assert_has_error_code(&rep, 7504, "verified fn overflow-unsafe step2 decreases");

    // 3. Conditional-skip decrease in `verified fn` MUST be rejected with `E7504`.
    let bad_verified_cond = r#"
verified fn cond_dec(n: i32, flag: bool) -> i32 {
    var i: i32 = n;
    while i > 0i32 {
        decreases i;
        if flag {
            i = i - 1i32;
        }
    }
    i
}

pub fn main() -> i32 { 0i32 }
"#;
    let rep = check_source("w2_bad_verified_cond", bad_verified_cond);
    assert_has_error_code(&rep, 7504, "verified fn conditional-skip decreases");
}

#[test]
fn w2_verified_fn_linear_arithmetic_ensures_div_and_alias_soundness() {
    // 1. Positive suite: checked_increment (`ensures result == value + 1`), abs_i32 (`ensures r >= 0`),
    //    early-return div-by-zero refinement, unsigned `b + 1` non-zero div, and transitive DBM asserts.
    let good_src = r#"
verified fn checked_increment(value: u32) -> result: u32
where
    requires value < 4294967295u32,
    ensures result == value + 1u32,
{
    value + 1u32
}

verified fn abs_i32(x: i32) -> r: i32
where
    requires x > -2147483648i32,
    ensures r >= 0i32,
{
    if x >= 0i32 {
        x
    } else {
        -x
    }
}

verified fn safe_div_branch(a: i32, b: i32) -> i32 {
    if b == 0i32 or b == -1i32 {
        return 0i32;
    }
    a / b
}

verified fn safe_div_u32_plus1(a: u32, b: u32) -> u32
where
    requires b < 1000u32,
{
    a / (b + 1u32)
}

verified fn transitive_chain(a: i32, b: i32, c: i32) -> i32
where
    requires a < b,
    requires b < c,
    requires a >= 0i32,
    requires c <= 1000i32,
{
    asserts a < c;
    asserts c - a >= 2i32;
    c - a
}

pub fn main() -> i32 {
    let x = checked_increment(9u32);
    let y = abs_i32(-7i32);
    let d1 = safe_div_branch(20i32, 4i32);
    let d2 = safe_div_u32_plus1(12u32, 3u32);
    let t = transitive_chain(1i32, 2i32, 5i32);
    x.as(i32) + y + d1 + d2.as(i32) + t
}
"#;
    let rep = check_source("w2_verified_arith_good", good_src);
    assert_eq!(
        rep.error_count, 0,
        "soundly provable verified fn suite should pass: {:?}",
        rep.diagnostics
    );
    let out = build_and_run(
        "w2_verified_arith_good_run",
        good_src,
        OptimizationLevel::O0,
    );
    // 10 + 7 + 5 + 3 + 4 = 29
    assert_eq!(out.status.code(), Some(29));

    // 2. Negative test: pointer-aliased mutation MUST invalidate local constant facts (`E7504`)!
    let bad_alias = r#"
verified fn aliased_mutation() -> i32 {
    var x: i32 = 5i32;
    let p = x.ref;
    p.* = 0i32;
    asserts x == 5i32;
    x
}

pub fn main() -> i32 { 0i32 }
"#;
    let rep = check_source("w2_bad_alias_assert", bad_alias);
    assert_has_error_code(
        &rep,
        7504,
        "pointer-aliased write must invalidate local fact",
    );

    // 3. Negative test: unproven division without guard or unsigned +1 (`E7503`)!
    let bad_div = r#"
verified fn bad_u32_div(a: u32, b: u32) -> u32 {
    a / b
}

pub fn main() -> i32 { 0i32 }
"#;
    let rep = check_source("w2_bad_u32_div", bad_div);
    assert_has_error_code(&rep, 7503, "unproven u32 div-by-zero");

    // 4. Negative test: false ensures postcondition (`E7504`)!
    let bad_ensures = r#"
verified fn bad_inc_ensures(value: u32) -> result: u32
where
    requires value < 100u32,
    ensures result == value + 2u32,
{
    value + 1u32
}

pub fn main() -> i32 { 0i32 }
"#;
    let rep = check_source("w2_bad_ensures_inc", bad_ensures);
    assert_has_error_code(&rep, 7504, "false ensures postcondition");
}

#[test]
fn float_rounding_cannot_discharge_integer_obligations() {
    let bad_assert = r#"
pub verified fn rounded() -> i32 {
    let x = 16777216i32;
    let y = 16777217i32;
    if x.as(f32) == y.as(f32) {
        asserts false;
    }
    0
}

pub fn main() -> i32 { rounded() }
"#;
    let rep = check_source("rounding_assert", bad_assert);
    assert_has_error_code(&rep, 7504, "f32 equality can hold for distinct i32 inputs");

    let bad_div = r#"
^attrs.purity.p5
pub verified fn rounded_divisor() -> i64 {
    let x = 9007199254740992u64;
    let y = 9007199254740993u64;
    let divisor = 0i64;
    if x.as(f64) == y.as(f64) {
        return 100i64 / divisor;
    }
    42i64
}

pub fn main() -> i32 { rounded_divisor().as(i32) }
"#;
    let rep = check_source("rounding_div", bad_div);
    assert_has_error_code(&rep, 7503, "f64 equality cannot eliminate a zero divisor");

    let divergence = r#"
pub fn rounded_loop() -> i32 {
    let x = 9007199254740992u64;
    let y = 9007199254740993u64;
    if x.as(f64) == y.as(f64) {
        while true {
            decreases 0i64;
        }
    }
    42
}

pub fn main() -> i32 { rounded_loop() }
"#;
    let ir = emit_llvm_ir("rounding_loop", divergence, OptimizationLevel::O0);
    assert!(!fn_has_llvm_attr(&ir, "rounded_loop", "willreturn"), "{ir}");
}

#[test]
fn nested_continue_must_establish_the_target_loops_decrease() {
    let src = r#"
^attrs.purity.p5
pub verified fn skip_decrement(start: i64) -> i64
where requires start >= 0i64
{
    var n = start;
    while:outer n > 0i64 {
        decreases n;
        var k = 1i64;
        while k > 0i64 {
            decreases k;
            k = k - 1i64;
            continue outer;
        }
        n = n - 1i64;
    }
    n
}

pub fn main() -> i32 { skip_decrement(5i64).as(i32) }
"#;
    let rep = check_source("continue_outer", src);
    assert_has_error_code(
        &rep,
        7504,
        "outer measure is unchanged on a nested continue",
    );
    // Purity diagnostics are suppressed after a failed proof. Exercise
    // the P5 check independently of the verified-function requirement.
    let p5 = src.replace("pub verified fn", "pub fn");
    let rep = check_source("continue_outer_p5", &p5);
    assert_has_error_code(&rep, 7501, "a possible infinite loop cannot be P5");
    // Inspect attributes only. Running this program would not terminate.
    let ordinary = p5.replace("^attrs.purity.p5", "");
    let ir = emit_llvm_ir("continue_outer_ir", &ordinary, OptimizationLevel::O0);
    assert!(
        !fn_has_llvm_attr(&ir, "skip_decrement", "willreturn"),
        "{ir}"
    );
}

#[test]
fn nested_continue_checks_invariants_even_when_the_measure_decreases() {
    let src = r#"
pub verified fn invalidate(start: i64) -> i64
where requires start >= 2i64
{
    var n = start;
    var divisor = 1i64;
    while:outer n > 0i64 {
        invariant divisor != 0i64;
        decreases n;
        let _ = 100i64 / divisor;
        n = n - 1i64;
        var k = 1i64;
        while k > 0i64 {
            decreases k;
            k = k - 1i64;
            divisor = 0i64;
            continue outer;
        }
        divisor = 1i64;
    }
    n
}

pub fn main() -> i32 { invalidate(2i64).as(i32) }
"#;
    let rep = check_source("continue_invariant", src);
    assert_has_error_code(&rep, 7504, "the nested continue invalidates the invariant");
    assert_has_error_code(&rep, 7503, "the divisor may be zero on the next iteration");
}

#[test]
fn nested_continue_and_break_keep_valid_outer_proofs() {
    let src = r#"
^attrs.purity.p5
pub verified fn countdown(start: i64, stop: bool) -> i64
where requires start >= 0i64
{
    var n = start;
    while:outer n > 0i64 {
        decreases n;
        n = n - 1i64;
        var k = 1i64;
        while k > 0i64 {
            decreases k;
            k = k - 1i64;
            if stop { break outer; }
            continue outer;
        }
    }
    n
}

pub fn main() -> i32 {
    if countdown(4i64, true) != 3i64 { return 1; }
    if countdown(4i64, false) != 0i64 { return 2; }
    0
}
"#;
    let ir = emit_llvm_ir("continue_ok", src, OptimizationLevel::O0);
    assert!(fn_has_llvm_attr(&ir, "countdown", "willreturn"), "{ir}");
    let out = build_and_run("continue_ok_run", src, OptimizationLevel::O2);
    assert_eq!(out.status.code(), Some(0));
}

#[test]
fn closure_returns_belong_to_the_inner_callable() {
    let src = r#"
pub verified fn construct() -> r: i64
where ensures r > 0i64
{
    let g = |x: i64| -> i64 {
        if x < 0i64 { return -5i64; }
        1i64
    };
    let _ = g;
    42i64
}

pub fn main() -> i32 {
    if construct() == 42i64 { 0 } else { 1 }
}
"#;
    let rep = check_source("closure_return", src);
    assert_eq!(rep.error_count, 0, "{:?}", rep.diagnostics);
    let out = build_and_run("closure_return_run", src, OptimizationLevel::O2);
    assert_eq!(out.status.code(), Some(0));

    let bad = src.replace("42i64", "-42i64");
    let rep = check_source("closure_outer_return", &bad);
    assert_has_error_code(&rep, 7504, "the outer tail must still satisfy ensures");
}

#[test]
fn closure_construction_does_not_execute_the_loop() {
    let src = r#"
^attrs.purity.p5
pub verified fn make_only() -> i64 {
    let g = |n: i64| -> i64 {
        while n > 0i64 { let _ = n; }
        0i64
    };
    let _ = g;
    42i64
}

pub fn main() -> i32 {
    if make_only() == 42i64 { 0 } else { 1 }
}
"#;
    let rep = check_source("closure_make", src);
    assert_eq!(rep.error_count, 0, "{:?}", rep.diagnostics);
    let ir = emit_llvm_ir("closure_make_ir", src, OptimizationLevel::O0);
    assert!(fn_has_llvm_attr(&ir, "make_only", "willreturn"), "{ir}");
    let out = build_and_run("closure_make_run", src, OptimizationLevel::O2);
    assert_eq!(out.status.code(), Some(0));

    let call = src.replace("let _ = g;", "let _ = g(1i64);");
    let rep = check_source("closure_call", &call);
    assert_has_error_code(&rep, 7501, "calling the divergent closure is not P5");
}

#[test]
fn closure_body_still_requires_local_safety_proofs() {
    let src = r#"
pub verified fn construct() -> i64 {
    let g = |x: i64| -> i64 {
        let h = |y: i64| -> i64 { 100i64 / y };
        let _ = h;
        x
    };
    let _ = g;
    42i64
}

pub fn main() -> i32 { construct().as(i32) }
"#;
    let rep = check_source("closure_div", src);
    assert_has_error_code(&rep, 7503, "nested closure divisor can be zero");
    let bad = src.replace("100i64 / y", "asserts false; y");
    let rep = check_source("closure_assert", &bad);
    assert_has_error_code(&rep, 7504, "nested closure assertion cannot hold");
}

#[test]
fn drop_cycle_invalidates_public_p5_contracts() {
    let src = r#"
pub struct Guard {}

impl Drop for Guard {
    ^attrs.purity.p5
    fn drop(*self) -> void {
        let _ = through_guard();
    }
}

^attrs.purity.p5
pub verified fn through_guard() -> i64 {
    let guard = Guard {};
    1i64
}

pub fn main() -> i32 {
    let _ = through_guard();
    7
}
"#;
    let rep = check_source("drop_public", src);
    assert_has_error_code(&rep, 7501, "implicit Drop closes a public call cycle");
    assert!(
        !rep.diagnostics.iter().any(|d| d.contains("E9001")),
        "{:?}",
        rep.diagnostics
    );
    let nested = src
        .replace(
            "pub struct Guard {}",
            "pub struct Guard {}\nstruct Owner { guard: Guard }",
        )
        .replace(
            "let guard = Guard {};",
            "let owner = Owner { guard: Guard {} };",
        );
    let rep = check_source("nested_cleanup_cycle", &nested);
    assert_has_error_code(&rep, 7501, "nested cleanup closes a public call cycle");
    assert!(
        !rep.diagnostics.iter().any(|d| d.contains("E9001")),
        "{:?}",
        rep.diagnostics
    );
    let acyclic = src.replacen("let _ = through_guard();", "let _ = 1i64;", 1);
    let rep = check_source("drop_acyclic", &acyclic);
    assert_eq!(rep.error_count, 0, "{:?}", rep.diagnostics);

    let temporary = src.replace("let guard = Guard {};", "let _ = Guard {};");
    let rep = check_source("drop_temp", &temporary);
    assert_has_error_code(&rep, 7501, "discarding a temporary also invokes Drop");
}

#[test]
fn drop_cycle_in_private_helpers_is_not_a_query_cycle() {
    let src = r#"
struct Guard { n: i64 }

impl Drop for Guard {
    fn drop(*self) -> void {
        if self.*.n > 0i64 { let _ = through_guard(self.*.n); }
    }
}

^attrs.purity.p5
fn through_guard(n: i64) -> i64 {
    let guard = Guard { n: n };
    n
}

pub fn main() -> i32 { through_guard(0i64).as(i32) }
"#;
    let rep = check_source("drop_private", src);
    assert!(
        !rep.diagnostics.iter().any(|d| d.contains("E9001")),
        "{:?}",
        rep.diagnostics
    );
    assert_has_error_code(
        &rep,
        7501,
        "private recursion through cleanup cannot promise P5",
    );

    let ordinary = src.replace("^attrs.purity.p5", "");
    let rep = check_source("drop_private_safe", &ordinary);
    assert_eq!(rep.error_count, 0, "{:?}", rep.diagnostics);
    let ir = emit_llvm_ir("drop_private_ir", &ordinary, OptimizationLevel::O0);
    assert!(
        !fn_has_llvm_attr(&ir, "through_guard", "willreturn"),
        "{ir}"
    );
    let out = build_and_run("drop_private_run", &ordinary, OptimizationLevel::O2);
    assert_eq!(out.status.code(), Some(0));
}

#[test]
fn drop_cycle_discovery_respects_moved_results() {
    let src = r#"
pub struct Guard {}

impl Drop for Guard {
    fn drop(*self) -> void {
        let _ = make_guard();
    }
}

^attrs.purity.p5
pub verified fn make_guard() -> Guard {
    let guard = Guard {};
    guard
}

pub fn main() -> i32 { 0 }
"#;
    let rep = check_source("drop_moved", src);
    assert_eq!(rep.error_count, 0, "{:?}", rep.diagnostics);
}

fn assert_cyclic_p5_fails_to_lower(tag: &str, src: &str) {
    let case = TempCase::new(tag);
    let entry = case.write("main.fl", src);
    for opt_level in [OptimizationLevel::O0, OptimizationLevel::O2] {
        let result = emit_artifact_path_fcu(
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
        );
        let Err(message) = result else {
            panic!("cyclic P5 instance should not produce LLVM IR at {opt_level:?}");
        };
        assert!(message.contains("E7501"), "{message}");
    }
}

#[test]
fn concrete_trait_recursion_cannot_claim_p5() {
    let src = r#"
pub trait Ping {
    ^attrs.purity.p5
    fn ping(self) -> i64;
}

pub struct S {}
pub struct Other {}

impl Ping for Other {
    ^attrs.purity.p5
    fn ping(self) -> i64 { 7i64 }
}

impl Ping for S {
    ^attrs.purity.p5
    fn ping(self) -> i64 { pong(S {}) }
}

^attrs.purity.p5
pub verified fn pong(x: T) -> i64
where T, requires T :- Ping
{
    x.ping()
}

pub fn main() -> i32 {
    let _ = pong(S {});
    7
}
"#;
    assert_cyclic_p5_fails_to_lower("trait_cycle", src);

    // The same generic function is acyclic when dispatch selects Other.
    let acyclic = src.replacen("pong(S {})", "pong(Other {})", 1);
    let out = build_and_run("trait_chain", &acyclic, OptimizationLevel::O2);
    assert_eq!(out.status.code(), Some(7));
}

#[test]
fn concrete_cleanup_follows_field_glue_after_the_outer_destructor() {
    let src = r#"
pub struct Inner {}
pub struct Outer { inner: Inner }

impl Drop for Outer {
    ^attrs.purity.p5
    fn drop(*self) {}
}

impl Drop for Inner {
    ^attrs.purity.p5
    fn drop(*self) { let _ = construct(); }
}

^attrs.purity.p5
pub verified fn construct() -> i64 {
    let value = Outer { inner: Inner {} };
    1i64
}

pub fn main() -> i32 {
    let _ = construct();
    7
}
"#;
    assert_cyclic_p5_fails_to_lower("field_cycle", src);
}

#[test]
fn nested_field_addresses_write_through_to_the_original_slot() {
    let src = r#"
struct Item { guard: i64, count: i64 }
struct Wrap { tag: i64, item: Item }
struct Root { wrap: Wrap }

^attrs.compilation.inline_never
fn set(p: *i64, v: i64) { p.* = v; }

pub fn main() -> i32 {
    var r = Root { wrap: Wrap { tag: 5i64, item: Item { guard: 6i64, count: 7i64 } } };
    set(r.wrap.item.count.ref, 23i64);
    if r.wrap.item.count != 23i64 { return 1; }
    let p = r.ref;
    set(p.*.wrap.item.count.ref, 29i64);
    if r.wrap.item.count != 29i64 { return 2; }
    if r.wrap.tag != 5i64 or r.wrap.item.guard != 6i64 { return 3; }
    0
}
"#;
    let moved = src.replace(
        "set(p.*.wrap.item.count.ref, 29i64);",
        "let moved = p.*.wrap;",
    );
    assert_has_error_code(
        &check_source("nested_field_move", &moved),
        2225,
        "reading the non-Copy field by value still requires Copy",
    );
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        let out = build_and_run("nested_field_address", src, opt);
        assert_eq!(out.status.code(), Some(0), "{opt:?}");
    }
}

const DROPPING_GUARD: &str = r#"
struct Guard { target: *i64, value: i64 }
impl Drop for Guard {
    fn drop(*self) { self.target.*.* = self.value.*; }
}

^attrs.compilation.inline_never
fn mutate_via_drop(p: *i64) -> i64
{
    do {
        let guard = Guard { target: p, value: 77i64 };
    };
    p.*
}

pub fn main() -> i32 {
    var x = 10i64;
    let result = mutate_via_drop(x.ref);
    if result != 77i64 { return 1; }
    if x != 77i64 { return 2; }
    0
}
"#;

#[test]
fn stored_pointer_drop_writes_reach_caller_and_llvm() {
    let ir = emit_llvm_ir("drop_writes", DROPPING_GUARD, OptimizationLevel::O0);
    let header = extract_fn_define_line(&ir, "mutate_via_drop").unwrap();
    assert!(!header.contains("readonly"), "{header}");
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        let out = build_and_run("drop_writes", DROPPING_GUARD, opt);
        assert_eq!(out.status.code(), Some(0), "{opt:?}");
    }
}

#[test]
fn stored_pointer_drop_checks_read_only_contracts() {
    let restricted = DROPPING_GUARD.replace("-> i64\n{", "-> i64\nwhere outcomes read(p)\n{");
    assert_has_error_code(
        &check_source("drop_read", &restricted),
        7301,
        "destructor writes p",
    );
}

#[test]
fn stored_pointer_drop_invalidates_old_element_views() {
    let source = r#"
use std.collections.Vec;
struct Guard { target: *Vec<u64> }
impl Drop for Guard {
    fn drop(*self) { self.target.*.push(42u64); }
}
fn consume(guard: Guard) {}

pub fn main() -> i32 {
    var v = Vec<u64>.new();
    v.push(73u64);
    let old? = v.get_ref(0usize) else { return 1; };
    RETIRE
    old.*.as(i32)
}
"#;
    for (tag, retire) in [
        ("scope", "do { let guard = Guard { target: v.ref }; };"),
        ("parameter", "consume(Guard { target: v.ref });"),
        (
            "overwrite",
            "var guard = Guard { target: v.ref }; guard = Guard { target: v.ref };",
        ),
        ("discard", "let _ = Guard { target: v.ref };"),
    ] {
        let report = check_source(tag, &source.replace("RETIRE", retire));
        assert_has_error_code(&report, 7302, tag);
    }
}

#[test]
fn stored_pointer_drop_distinguishes_private_writes_from_pointee_writes() {
    let source = DROPPING_GUARD
        .replace("-> i64\n{", "-> i64\nwhere outcomes read(p)\n{")
        .replace(
            "self.target.*.* = self.value.*;",
            "self.value.* = self.target.*.*;",
        );
    let report = check_source("drop_private_write", &source);
    assert_eq!(report.error_count, 0, "{:?}", report.diagnostics);
}

#[test]
fn nested_cleanup_checks_specialized_fields_after_outer_drop() {
    let source = DROPPING_GUARD
        .replace(
            "struct Guard",
            "struct Wrap where T { item: T }
struct Outer { wrap: Wrap<Guard> }
impl Drop for Outer { fn drop(*self) {} }
struct Guard",
        )
        .replace("-> i64\n{", "-> i64\nwhere outcomes read(p)\n{")
        .replace(
            "let guard = Guard { target: p, value: 77i64 };",
            "let outer = Outer { wrap: Wrap<Guard> { item: Guard { target: p, value: 77i64 } } };",
        );
    let control = source.replace(
        "self.target.*.* = self.value.*;",
        "self.value.* = self.target.*.*;",
    );
    let report = check_source("nested_read", &control);
    assert_eq!(report.error_count, 0, "{:?}", report.diagnostics);
    assert_has_error_code(
        &check_source("nested_write", &source),
        7301,
        "nested drop writes p",
    );
}

#[test]
fn nested_cleanup_checks_remaining_field_after_partial_move() {
    let source = DROPPING_GUARD
        .replace("struct Guard", "struct Token {}\nimpl Drop for Token { fn drop(*self) {} }\nstruct Pair { token: Token, guard: Guard }\nstruct Guard")
        .replace("-> i64\n{", "-> i64\nwhere outcomes read(p)\n{")
        .replace("let guard = Guard { target: p, value: 77i64 };",
            "let pair = Pair { token: Token {}, guard: Guard { target: p, value: 77i64 } };\n        let moved = pair.token;");
    let control = source.replace(
        "self.target.*.* = self.value.*;",
        "self.value.* = self.target.*.*;",
    );
    let report = check_source("partial_read", &control);
    assert_eq!(report.error_count, 0, "{:?}", report.diagnostics);
    assert_has_error_code(
        &check_source("partial_write", &source),
        7301,
        "remaining field writes p",
    );
}

#[test]
fn nf_cleanup_checks_owned_elements() {
    let template = DROPPING_GUARD.replace("-> i64\n{", "-> i64\nwhere outcomes read(p)\n{");
    for (tag, binding) in [
        ("array", "let owned: Array<Guard, 1> = [ITEM];"),
        ("tuple", "let owned: Tuple<u32, Guard> = (1u32, ITEM);"),
        (
            "nested",
            "let owned: Tuple<Array<Guard, 1>, u32> = ([ITEM], 1u32);",
        ),
    ] {
        let item = "Guard { target: p, value: 77i64 }";
        let source = template.replace(
            "let guard = Guard { target: p, value: 77i64 };",
            &binding.replace("ITEM", item),
        );
        let control = source.replace(
            "self.target.*.* = self.value.*;",
            "self.value.* = self.target.*.*;",
        );
        let report = check_source(tag, &control);
        assert_eq!(report.error_count, 0, "{tag}: {:?}", report.diagnostics);
        assert_has_error_code(&check_source(tag, &source), 7301, tag);
    }
}

#[test]
fn nf_cleanup_distinguishes_storage_from_initialized_elements() {
    let template = r#"
struct Guard { target: *i64 }
impl Drop for Guard {
    fn drop(*self) { self.target.*.* = 1i64; }
}
struct Token {}
impl Drop for Token { fn drop(*self) {} }

pub fn retire(owned: Tuple<Token, ITEM>)
where outcomes empty_effect()
{}

pub fn main() -> i32 { 0 }
"#;
    for item in [
        "Array<Guard, 0>",
        "builtin.mem.ManuallyDrop<Guard>",
        "builtin.mem.MaybeUninit<Guard>",
    ] {
        let report = check_source("inactive_storage", &template.replace("ITEM", item));
        assert_eq!(report.error_count, 0, "{item}: {:?}", report.diagnostics);
    }
    assert_has_error_code(
        &check_source(
            "active_storage",
            &template.replace("ITEM", "Array<Guard, 1>"),
        ),
        7301,
        "initialized element",
    );
}

#[test]
fn nf_cleanup_preserves_native_writes() {
    let src = DROPPING_GUARD.replace(
        "let guard = Guard { target: p, value: 77i64 };",
        "let owned: Tuple<Array<Guard, 1>, u32> = ([Guard { target: p, value: 77i64 }], 1u32);",
    );
    let ir = emit_llvm_ir("nested_writes", &src, OptimizationLevel::O0);
    let header = extract_fn_define_line(&ir, "mutate_via_drop").unwrap();
    assert!(!header.contains("readonly"), "{header}");
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        let out = build_and_run("nested_writes", &src, opt);
        assert_eq!(out.status.code(), Some(0), "{opt:?}");
    }
}

#[test]
fn stored_pointer_drop_invalidates_variant_layout() {
    let template = r#"
enum Value { num(i32), flag(bool), }
struct Guard { target: *Value, }
impl Drop for Guard {
    fn drop(*self) { self.target.*.* = Value.num(3i32); }
}
fn main() -> i32 {
    var v = Value.num(2i32);
    let old: *i32 = v match {
        .num(n) => n.ref,
        .flag(_) => return 0i32,
    };
    RETIRE
    old.*
}
"#;
    for (tag, retire) in [
        ("scope", "do { let g = Guard { target: v.ref }; };"),
        ("discard", "let _ = Guard { target: v.ref };"),
        (
            "overwrite",
            "var g = Guard { target: v.ref }; g = Guard { target: v.ref };",
        ),
        (
            "nested",
            "do { let pair = (Guard { target: v.ref }, 1i32); };",
        ),
    ] {
        assert_has_error_code(
            &check_source(tag, &template.replace("RETIRE", retire)),
            7303,
            tag,
        );
    }
    let scoped = template.replace("RETIRE", "do { let g = Guard { target: v.ref }; };");
    let wrapped = scoped
        .replace(
            "struct Guard",
            "struct Wrap { value: Value, }\nstruct Guard",
        )
        .replace("target: *Value", "target: *Wrap")
        .replace(
            "self.target.*.* = Value.num(3i32);",
            "self.target.*.* = Wrap { value: Value.num(3i32) };",
        )
        .replace(
            "var v = Value.num(2i32);",
            "var v = Wrap { value: Value.num(2i32) };",
        )
        .replace("v match", "v.value match");
    assert_has_error_code(
        &check_source("wrapped", &wrapped),
        7303,
        "aggregate replacement",
    );

    let sibling = wrapped
        .replace(
            "struct Wrap { value: Value, }",
            "struct Wrap { value: Value, count: i32, }",
        )
        .replace(
            "value: Value.num(2i32) }",
            "value: Value.num(2i32), count: 0i32 }",
        )
        .replace("target: *Wrap", "target: *i32")
        .replace("target: v.ref", "target: v.count.ref")
        .replace("Wrap { value: Value.num(3i32) }", "1i32");
    let conditional = template
        .replace("fn main() -> i32", "fn check(flag: bool) -> i32")
        .replace("RETIRE", "if flag { let g = Guard { target: v.ref }; }");
    let joined = format!("{conditional}\nfn main() -> i32 {{ check(false) }}");
    assert_has_error_code(
        &check_source("joined", &joined),
        7303,
        "one predecessor replaces the tag",
    );
    let fresh = scoped.replace(
        "    old.*",
        "    v match { .num(n) => n, .flag(_) => 0i32, }",
    );
    for (tag, src) in [
        ("fresh", fresh),
        ("disjoint_scalar", sibling),
        (
            "other_slot",
            scoped
                .replace("target: v.ref", "target: other.ref")
                .replace("var v =", "var other = Value.flag(false); var v ="),
        ),
        (
            "payload_only",
            scoped
                .replace("target: *Value", "target: *i32")
                .replace("target: v.ref", "target: old")
                .replace("Value.num(3i32)", "3i32"),
        ),
        (
            "read_only",
            scoped.replace(
                "self.target.*.* = Value.num(3i32);",
                "let _ = self.target.*;",
            ),
        ),
    ] {
        let report = check_source(tag, &src);
        assert_eq!(report.error_count, 0, "{tag}: {:?}", report.diagnostics);
    }
}

#[test]
fn aggregate_writes_invalidate_only_overlapping_variant_views() {
    let template = r#"
enum Value { num(i32), flag(bool), }
struct Inner { value: Value, }
struct Wrap { inner: Inner, count: i32, }

fn replace(w: *Wrap) {
    w.* = Wrap { inner: Inner { value: Value.num(8i32) }, count: 1i32 };
}
fn replace_inner(p: *Inner) { p.* = Inner { value: Value.num(9i32) }; }
fn set_count(p: *i32) { p.* = 4i32; }
fn change_count(w: *Wrap) { w.count.* = 4i32; }
fn inspect(w: *Wrap) -> i32 { w.count.* }
fn indirect(f: fn(*Wrap), w: *Wrap) { f(w); }
fn indirect_count(f: fn(*i32), p: *i32) { f(p); }
trait Change { fn change(*self, w: *Wrap); fn count(*self, n: *i32); }
struct Editor {}
impl Change for Editor {
    fn change(*self, w: *Wrap) { replace(w); }
    fn count(*self, n: *i32) { set_count(n); }
}
fn dispatch_count(c: *dyn Change, w: *Wrap) { c.count(w.count); }
fn dispatch(c: *dyn Change, w: *Wrap) { c.change(w); }

fn main() -> i32 {
    var w = Wrap { inner: Inner { value: Value.num(2i32) }, count: 0i32 };
    let old: *i32 = w.inner.value.ref match {
        .num(n) => n,
        .flag(_) => return 0i32,
    };
    ACTION
    old.*
}
"#;
    for (tag, action) in [
        ("whole", "replace(w.ref);"),
        ("parent", "replace_inner(w.inner.ref);"),
        ("indirect", "indirect(replace, w.ref);"),
        (
            "dyn",
            "let e = Editor {}; dispatch(e.ref.dyn(Change), w.ref);",
        ),
        ("local", "w.inner = Inner { value: Value.num(5i32) };"),
        (
            "pointer",
            "let p = w.inner.ref; p.* = Inner { value: Value.num(5i32) };",
        ),
    ] {
        let report = check_source(tag, &template.replace("ACTION", action));
        assert_has_error_code(&report, 7303, tag);
    }
    for (tag, action) in [
        ("read", "let n = inspect(w.ref);"),
        ("formal_field", "change_count(w.ref);"),
        ("actual_field", "set_count(w.count.ref);"),
        ("indirect_field", "indirect_count(set_count, w.count.ref);"),
        (
            "dyn_field",
            "let e = Editor {}; dispatch_count(e.ref.dyn(Change), w.ref);",
        ),
        ("local_field", "w.count = 3i32;"),
    ] {
        let report = check_source(tag, &template.replace("ACTION", action));
        assert_eq!(report.error_count, 0, "{tag}: {:?}", report.diagnostics);
    }
}

#[test]
fn condvar_wait_while_callback_can_update_guarded_value() {
    let source = r#"
use std.sync.Mutex;
use std.sync.Condvar;

fn update(value: *i32) -> bool {
    value.* = 42i32;
    false
}
fn main() -> i32 {
    var m = Mutex<i32>.new(1i32);
    var cv = Condvar.new();
    let guard = cv.wait_while(m.lock(), update);
    guard.as_ptr().* - 42i32
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        let result = build_and_run("condvar_callback_write", source, opt);
        assert_eq!(result.status.code(), Some(0), "{opt:?}");
    }
}

#[test]
fn inline_slot_reborrow_preserves_existing_buffer_dependencies() {
    let source = r#"
use std.collections.Vec;
struct Handle where T { slot: *T, }
pub fn keep(p: *i32) -> &p Handle<i32> { Handle<i32> { slot: p } }
fn main() -> i32 {
    INPUT
    h.slot.*
}
"#;
    let plain = source.replace("INPUT", "var x = 1i32; let h = keep(x.ref); x = 2i32;");
    let report = check_source("inline_slot", &plain);
    assert_eq!(report.error_count, 0, "{:?}", report.diagnostics);
    let buffered = source.replace(
        "INPUT",
        r#"
    var v = Vec<i32>.new();
    v.push(1i32);
    let p? = v.get_ref(0usize) else { return 1i32; };
    let h = keep(p);
    v.push(2i32);
    "#,
    );
    assert_has_error_code(&check_source("buffer_slot", &buffered), 7302, "buffer_slot");
}

#[test]
fn inline_array_owner_borrows_the_slot_but_keeps_an_incoming_buffer_epoch() {
    let source = r#"
use std.prelude.*;
struct Owner { index: Array<u8, 512usize>, rows: Vec<i32> }
struct Outer { inner: Owner }
struct Handle { owner: *Owner, cache: Vec<i32> }
impl Owner {
    fn new() -> Self {
        Self { index: Array<u8, 512usize>.from_repeat(0u8), rows: Vec<i32>.new() }
    }
    pub fn grow(*self)
    where outcomes modify(self) and read(.heap) and write(.heap)
        and kill(self.rows.buffer()) and kill(.heap) and system()
    {
        self.rows.push(1i32);
    }
}
pub fn keep(p: *Owner) -> &p Handle {
    Handle { owner: p, cache: Vec<i32>.new() }
}
fn main() -> i32 {
    INPUT
    h.owner.rows.len().as(i32)
}
"#;
    let plain = source.replace(
        "INPUT",
        "var o = Owner.new(); let h = keep(o.ref); o.grow();",
    );
    let report = check_source("owner_inline_array", &plain);
    assert_eq!(report.error_count, 0, "{:?}", report.diagnostics);
    let projected = source.replace(
        "INPUT",
        "var x = Outer { inner: Owner.new() }; let h = keep(x.ref.inner); x.ref.inner.grow();",
    );
    let report = check_source("owner_inline_field", &projected);
    assert_eq!(report.error_count, 0, "{:?}", report.diagnostics);
    let buffered = source.replace(
        "INPUT",
        r#"
    var owners = Vec<Owner>.new();
    owners.push(Owner.new());
    let p? = owners.get_ref(0usize) else { return 1i32; };
    let h = keep(p);
    owners.push(Owner.new());
    "#,
    );
    assert_has_error_code(
        &check_source("owner_buffered_array", &buffered),
        7302,
        "owner_buffered_array",
    );
    let nested = buffered
        .replace("Vec<Owner>", "Vec<Outer>")
        .replace(
            "owners.push(Owner.new())",
            "owners.push(Outer { inner: Owner.new() })",
        )
        .replace("keep(p)", "keep(p.inner)");
    assert_has_error_code(
        &check_source("owner_buffered_field", &nested),
        7302,
        "owner_buffered_field",
    );
}

#[test]
fn exact_pointer_reborrows_preserve_the_owner_and_retire_buffer_views() {
    let source = r#"
use std.prelude.*;
enum Mode { ready, done }
struct Builder { rows: Vec<u32>, mode: Mode }
impl Builder {
    fn new() -> Self {
        Self { rows: Vec<u32>.new(), mode: .ready }
    }

    pub fn grow(*self) -> &self *Self
    where
        outcomes modify(self) and kill(self.rows.buffer()) and heap_effect(),
    {
        self.rows.push(1u32);
        self
    }

    pub fn keep(*self) -> &self *Self {
        self
    }
}
fn main() -> i32 {
    var b = Builder.new();
    INPUT
}
"#;
    for (tag, body) in [
        ("chain", "b.grow().grow().grow().grow().rows.len().as(i32)"),
        (
            "saved",
            "let p = b.keep().grow(); let _ = b.grow(); p.rows.len().as(i32)",
        ),
    ] {
        let report = check_source(tag, &source.replace("INPUT", body));
        assert_eq!(report.error_count, 0, "{tag}: {:?}", report.diagnostics);
    }
    for (tag, body) in [
        (
            "old_buffer",
            r#"let _ = b.grow();
    let old = b.rows.as_slice();
    let _ = b.keep().grow();
    old[0usize].*.as(i32)"#,
        ),
        (
            "rebound",
            r#"let p = b.grow().keep();
    b = Builder.new();
    p.rows.len().as(i32)"#,
        ),
        (
            "outer_buffer",
            r#"var owners = Vec<Builder>.new();
    owners.push(b);
    let p? = owners.get_ref(0usize) else { return 1i32; }
    let saved = p.keep().keep();
    owners.push(Builder.new());
    saved.rows.len().as(i32)"#,
        ),
    ] {
        assert_has_error_code(
            &check_source(tag, &source.replace("INPUT", body)),
            7302,
            tag,
        );
    }
}

#[test]
fn recursive_owner_reborrow_can_point_into_the_instantiated_child_buffer() {
    let source = r#"
use std.prelude.*;
struct Node where T {
    data: T,
    children: Vec<Node<T>>,
}
pub fn first(p: *Node<u32>) -> &p *Node<u32> {
    p.children.get_ref(0usize).unwrap()
}
fn read(p: *Node<u32>) -> u32 {
    let child = first(p);
    CHANGE
    child.data.*
}
"#;
    let report = check_source("recursive_read", &source.replace("CHANGE", ""));
    assert_eq!(report.error_count, 0, "{:?}", report.diagnostics);
    let stale = source.replace("CHANGE", "p.children.clear();");
    assert_has_error_code(
        &check_source("recursive_clear", &stale),
        7302,
        "recursive_clear",
    );
    let projected = stale
        .replace("let child = first(p);", "let data = first(p).data;")
        .replace("child.data.*", "data.*");
    assert_has_error_code(
        &check_source("recursive_clear_projected", &projected),
        7302,
        "recursive_clear_projected",
    );
}

#[test]
fn command_reborrows_survive_same_and_different_field_growth() {
    let report = check_source(
        "command_reborrows",
        r#"
use std.process.Command;
fn main() -> i32 {
    var cmd = Command.new("sh");
    let _ = cmd.arg("-c").arg("pwd").env("MODE", "test").current_dir("/tmp");
    let _ = cmd.env_clear().env("PATH", "/bin").env("MARK", "a").env("MARK", "b");
    0i32
}
"#,
    );
    assert_eq!(report.error_count, 0, "{:?}", report.diagnostics);
}

#[test]
fn projected_buffer_kill_only_retires_slots_reachable_from_that_field() {
    let source = r#"
use std.prelude.*;
struct Row { id: u32 }
struct Table { rows: Vec<Row>, flags: Vec<u32> }
struct Outer { table: Table }
fn read_after_growth(p: *Outer, row: *Row) -> u32 {
    p.table.flags.push(1u32);
    row.id.*
}
"#;
    let report = check_source("sibling_slot", source);
    assert_eq!(report.error_count, 0, "{:?}", report.diagnostics);
    let alias = source.replace("flags.push(1u32)", "rows.push(Row { id: 1u32 })");
    assert_has_error_code(&check_source("same_slot", &alias), 7302, "same_slot");
    let embedded = source
        .replace("struct Table", "struct Flag { row: Row }\nstruct Table")
        .replace("flags: Vec<u32>", "flags: Vec<Flag>")
        .replace(
            "flags.push(1u32)",
            "flags.push(Flag { row: Row { id: 1u32 } })",
        );
    assert_has_error_code(
        &check_source("embedded_slot", &embedded),
        7302,
        "embedded_slot",
    );
}

#[test]
fn issue_0329_old_is_scoped_to_entry_data_in_postconditions() {
    let src = r#"
verified fn body_assertion() -> i32 {
    var x: i32 = 0;
    x = 9;
    asserts(x == x'old);
    x
}
pub fn ordinary(x: i32) -> i32 { x'old }
pub fn before(x: i32) -> i32
where requires x == x'old
{
    x
}
pub fn bad_result(x: i32) -> result: i32
where ensures result == result'old
{
    x
}
"#;
    let report = check_source("old_scope", src);
    let diagnostics = report.diagnostics.join("\n");
    assert_eq!(report.error_count, 4, "{diagnostics}");
    assert_eq!(
        diagnostics
            .lines()
            .filter(|l| l.contains("Error:") && l.contains("'old"))
            .count(),
        4,
        "{diagnostics}"
    );
}

#[test]
fn issue_0329_entry_values_are_distinct_from_exit_and_result() {
    let src = r#"
struct Flag { value: bool }
impl Flag {
    comptime fn flip(self) -> bool
    where ensures self.value != self'old.value and self.value != self.value'old
    {
        self.value = not self.value;
        self.value
    }
}

verified fn same(x: i32) -> result: i32
where ensures result == x'old
{
    x
}

^attrs.compilation.inline_never
fn select(x: i32, early: bool) -> result: i32
where ensures result >= x'old
{
    if early { return x; }
    42i32
}

fn main() -> i32 {
    const flipped = comptime {
        var f = Flag { value: false };
        f.flip()
    };
    return 1i32 while not flipped;
    return 2i32 while select(8i32, true) != 8i32;
    select(same(9i32), false)
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        let out = build_and_run("old_entry", src, opt);
        assert_eq!(out.status.code(), Some(42), "{opt:?}: {out:?}");
    }
}

#[test]
fn issue_0329_snapshot_is_not_a_result_binding() {
    let src = r#"
verified fn wrong(x: i32) -> answer: i32
where ensures answer == x'old
{
    42i32
}
trait Keep {
    verified fn keep(*self, x: i32) -> answer: i32
    where ensures answer == x'old;
}
struct Bad {}
impl Keep for Bad {
    verified fn keep(*self, x: i32) -> i32 { 42i32 }
}
"#;
    let report = check_source("old_result", src);
    let diagnostics = report.diagnostics.join("\n");
    assert_eq!(diagnostics.matches("[E7504]").count(), 2, "{diagnostics}");
}

#[test]
fn issue_0329_runtime_guard_reads_entry_value_without_named_return() {
    let source = r#"
^attrs.compilation.inline_never
fn check_input(x: i32) -> i32
where ensures x'old > 0i32
{
    42i32
}
fn main() -> i32 { check_input(0i32) }
"#;
    let ir = emit_llvm_ir("old_guard", source, OptimizationLevel::O0);
    assert!(ir.contains("call void @llvm.trap("), "{ir}");
    let output = build_and_run("old_guard", source, OptimizationLevel::O0);
    assert!(output.status.code().is_none(), "{output:?}");
}

#[test]
fn issue_0329_pointer_load_occurs_before_body_writes() {
    let src = r#"
struct State { value: i32 }
^attrs.compilation.inline_never
fn replace(p: *i32) -> result: i32
where ensures result == p.*'old
{
    let previous = p.*;
    p.* = 30i32;
    return previous;
}
^attrs.compilation.inline_never
fn bump(s: *State) -> i32
where ensures s.value.* > s.value.*'old
{
    s.value.* = 12i32;
    50i32
}
fn main() -> i32 {
    var x = 7i32;
    let was = replace(x.ref);
    var state = State { value: 3i32 };
    let n = bump(state.ref);
    return 1i32 while x != 30i32 or state.value != 12i32;
    was + n
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        let out = build_and_run("old_pointer", src, opt);
        assert_eq!(out.status.code(), Some(57), "{opt:?}: {out:?}");
    }
}

#[test]
fn issue_0329_entry_load_cannot_copy_a_linear_resource() {
    let src = r#"
struct Ticket { id: i32 }
impl Linear for Ticket {}
pub fn observe(p: *Ticket) -> i32
where ensures p.*'old.id > 0i32
{
    1i32
}
"#;
    let report = check_source("old_linear", src);
    let diagnostics = report.diagnostics.join("\n");
    assert!(diagnostics.contains("copyable entry load"), "{diagnostics}");
}

#[test]
fn issue_0343_closures_cannot_target_outer_control_frames() {
    for jump in ["break", "continue"] {
        let source = format!(
            r#"
pub fn main() -> i32 {{
    while true {{
        let f = || -> void {{ {jump}; }};
        f();
        break;
    }}
    0i32
}}
"#
        );
        assert_has_error_code(&check_source(jump, &source), 2212, jump);
    }
    let source = r#"
effect ask(x: i32, catch k: Continuation) -> i32;
fn request() -> #ask i32 { ask(1i32)# }
pub fn main() -> i32 {
    request()# {
        ask(x, _k) => {
            let f = || -> i32 { resume x };
            f()
        }
    }
}
"#;
    assert_has_error_code(&check_source("outer_resume", source), 2244, "outer resume");
}

#[test]
fn issue_0343_closure_local_loop_restores_outer_loop_and_handler() {
    let src = r#"
effect ask(x: i32, catch k: Continuation) -> i32;
fn request() -> #ask i32 { ask(42i32)# }
pub fn main() -> i32 {
    request()# {
        ask(x, _k) => {
            while true {
                let f = || -> i32 {
                    while true { break; }
                    0i32
                };
                let _ = f();
                break;
            }
            resume x
        }
    }
}
"#;
    let report = check_source("restore_control", src);
    assert_eq!(report.error_count, 0, "{:?}", report.diagnostics);
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(
            build_and_run("restore_control", src, opt).status.code(),
            Some(42)
        );
    }
}

#[test]
fn issue_0351_contract_predicates_require_boolean_values() {
    for (tag, statement) in [
        ("assert_type", "asserts x;"),
        ("assume_type", "assumes x;"),
        ("invariant_type", "while false { invariant x; }"),
    ] {
        let source = format!("pub fn check(x: u64) {{ {statement} }}");
        let report = check_source(tag, &source);
        assert_has_error_code(&report, 2202, tag);
        assert!(
            report
                .diagnostics
                .join("\n")
                .contains("expected `bool`, found `u64`"),
            "{:?}",
            report.diagnostics
        );
    }
    let source = r#"
pub fn check(x: u64) -> result: u64
where requires x, ensures result
{
    x
}
"#;
    let report = check_source("contract_types", source);
    let diagnostics = report.diagnostics.join("\n");
    assert_eq!(diagnostics.matches("[E2202]").count(), 2, "{diagnostics}");
    assert_eq!(
        diagnostics.lines().filter(|line| line.contains("[E2202]") && line.contains("expected `bool`, found `u64`")).count(),
        2,
        "{diagnostics}"
    );
}

#[test]
fn issue_0351_boolean_contracts_keep_program_point_obligations() {
    let source = r#"
verified fn check(x: i32) -> result: i32
where requires x == 41i32, ensures result == 42i32
{
    var n = x;
    asserts n == 41i32;
    n = 42i32;
    asserts n == 42i32;
    n
}
pub fn main() -> i32 {
    assumes true;
    check(41i32)
}
"#;
    let invalid = source.replace("asserts n == 41i32;", "asserts n == 42i32;");
    assert_has_error_code(
        &check_source("premature_fact", &invalid),
        7504,
        "premature_fact",
    );
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        let result = build_and_run("boolean_contracts", source, opt);
        assert_eq!(result.status.code(), Some(42), "{opt:?}: {result:?}");
    }
}
