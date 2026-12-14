//! End-to-end tests for Decision DAG (`CompactMatchPlan`) LLVM codegen in `fcu_iir`:
//! - Verifies at `-O0` (before SimplifyCFG) that compiled `CompactMatchPlan`s emit genuine
//!   LLVM `switch` instructions and single shared `dag_arm` blocks (no `arm_test` fallback)
//!   for `Enum` (`UnitTag` and `TaggedUnion`), `Int` (point + range), `Char` (point + range),
//!   and `ErrorResult` (`![E1, E2, E3] T`) matches, including `or`-pattern shared arm bodies.
//! - Verifies native execution at both `O0` and `O2` (`verify_modules: true`) across enums,
//!   signed/unsigned integer points & ranges, chars, bools, tagged & pointer-niche optionals,
//!   single/multi/generic error rows, structs/tuples, `GuardCheck` pass/fail fallthrough,
//!   `case` pattern functions, non-Copy `Drop` moves, and sequential fallback parity (`str`,
//!   `f64`, `not`, partial-move wild drops, pointer auto-deref).

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;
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

fn shared_cache_dir() -> &'static PathBuf {
    static CACHE: OnceLock<PathBuf> = OnceLock::new();
    CACHE.get_or_init(|| {
        let cache =
            std::env::temp_dir().join(format!("luna_fcu_match_dag_cache_{}", std::process::id()));
        let _ = fs::remove_dir_all(&cache);
        fs::create_dir_all(&cache).expect("create shared cache dir");
        cache
    })
}

fn temp_case_dir(name: &str) -> PathBuf {
    static NEXT_ID: AtomicU64 = AtomicU64::new(0);
    let n = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "luna_fcu_match_dag_case_{}_{}_{}",
        std::process::id(),
        n,
        name
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create case dir");
    dir
}

fn emit_llvm_ir_o0(label: &str, src: &str) -> String {
    let dir = temp_case_dir(label);
    let path = dir.join("case.fl");
    fs::write(&path, src).expect("write flurry case");
    let opts = FcuBuildOptions {
        opt_level: OptimizationLevel::O0,
        lto_mode: LtoMode::None,
        jobs: 2,
        verify_modules: true,
        ..FcuBuildOptions::default()
    };
    let bytes = emit_artifact_path_fcu(
        &path,
        &sysroot_dir(),
        shared_cache_dir(),
        opts,
        SingleModuleArtifact::LlvmIr,
    )
    .unwrap_or_else(|e| panic!("emit LLVM IR failed for {label}: {e}"));
    String::from_utf8(bytes).expect("valid UTF-8 LLVM IR")
}

fn build_and_run_exit_code(label: &str, src: &str, opt_level: OptimizationLevel) -> i32 {
    let dir = temp_case_dir(label);
    let path = dir.join("case.fl");
    let bin = dir.join("case_bin");
    fs::write(&path, src).expect("write flurry case");
    let opts = FcuBuildOptions {
        opt_level,
        lto_mode: LtoMode::None,
        jobs: 2,
        verify_modules: true,
        ..FcuBuildOptions::default()
    };
    build_path_fcu(&path, &sysroot_dir(), shared_cache_dir(), &bin, opts)
        .unwrap_or_else(|e| panic!("build failed for {label} ({opt_level:?}): {e}"));
    let out = Command::new(&bin)
        .output()
        .unwrap_or_else(|e| panic!("run failed for {label}: {e}"));
    out.status.code().unwrap_or(-1)
}

fn extract_fn_ir<'a>(full_ir: &'a str, fn_needle: &str) -> &'a str {
    let mut offset = 0;
    while let Some(rel) = full_ir[offset..].find("define ") {
        let start = offset + rel;
        let line_end = full_ir[start..]
            .find('\n')
            .map(|i| start + i)
            .unwrap_or(full_ir.len());
        let header = &full_ir[start..line_end];
        if header.contains(fn_needle) {
            if let Some(body_end_rel) = full_ir[start..].find("\n}\n") {
                return &full_ir[start..start + body_end_rel + 3];
            }
            return &full_ir[start..];
        }
        offset = line_end;
    }
    panic!("could not find function `{fn_needle}` in LLVM IR:\n{full_ir}");
}

#[test]
fn dag_llvm_ir_emits_real_switches_and_shared_arms_at_o0() {
    let src = r#"
enum Color { red, green, blue, yellow, cyan }

enum Shape {
    dot,
    circle(i32),
    rect { w: i32, h: i32 },
    line(i32, i32),
}

enum ErrA { A }
enum ErrB { B }
enum ErrC { C }

fn classify_color(c: Color) -> i32 {
    c match {
        Color.red or Color.yellow => 10i32,
        Color.green => 20i32,
        Color.blue or Color.cyan => 30i32,
    }
}

fn shape_metric(s: Shape) -> i32 {
    s match {
        Shape.dot => 1i32,
        Shape.circle(r) => r * 2i32,
        Shape.rect { w, h } => w + h,
        Shape.line(a, b) => a - b,
    }
}

fn classify_int(x: i32) -> i32 {
    x match {
        0i32 => 1i32,
        1i32 or 2i32 => 2i32,
        3i32 => 3i32,
        10i32..=19i32 => 4i32,
        -20i32..-10i32 => 5i32,
        _ => 6i32,
    }
}

fn classify_char(ch: char) -> i32 {
    ch match {
        'a' or 'e' or 'i' or 'o' or 'u' => 1i32,
        '0'..='9' => 2i32,
        'A'..='Z' => 3i32,
        _ => 4i32,
    }
}

fn handle_multi_err(r: ![ErrA, ErrB, ErrC] i32) -> i32 {
    r match {
        ok! => ok,
        error ErrA.A => 100i32,
        error ErrB.B => 200i32,
        error ErrC.C => 300i32,
    }
}

fn main() -> i32 {
    let a = classify_color(Color.red);
    let b = shape_metric(Shape.circle(5i32));
    let c = classify_int(15i32);
    let d = classify_char('7');
    let e = handle_multi_err(1i32);
    a + b + c + d + e
}
"#;
    let ir = emit_llvm_ir_o0("ir_switches", src);

    for fn_name in [
        "classify_color",
        "shape_metric",
        "classify_int",
        "classify_char",
        "handle_multi_err",
    ] {
        let fn_ir = extract_fn_ir(&ir, fn_name);
        assert!(
            fn_ir.contains("switch "),
            "expected genuine LLVM `switch` instruction in `{fn_name}` at -O0, got:\n{fn_ir}"
        );
        assert!(
            fn_ir.contains("dag_arm"),
            "expected `dag_arm` blocks in `{fn_name}` at -O0, got:\n{fn_ir}"
        );
        assert!(
            !fn_ir.contains("arm_test"),
            "unexpected sequential `arm_test` fallback in `{fn_name}` at -O0:\n{fn_ir}"
        );
    }

    // `classify_color` has 3 arms (with 2 `or`-patterns): verify each arm body is emitted ONCE.
    let color_ir = extract_fn_ir(&ir, "classify_color");
    let arm0_defs = color_ir.matches("dag_arm0").count();
    let arm2_defs = color_ir.matches("dag_arm2").count();
    assert!(
        arm0_defs >= 2 && color_ir.matches("\ndag_arm0").count() == 1,
        "expected exactly 1 shared `dag_arm0` block definition in `classify_color`:\n{color_ir}"
    );
    assert!(
        arm2_defs >= 2 && color_ir.matches("\ndag_arm2").count() == 1,
        "expected exactly 1 shared `dag_arm2` block definition in `classify_color`:\n{color_ir}"
    );
}

#[test]
fn dag_native_enum_int_char_optional_error_guards_and_case_fns() {
    let src = r#"
enum Color { red, green, blue, yellow, cyan }

enum Shape {
    dot,
    circle(i32),
    rect { w: i32, h: i32 },
    nested(Color, i32),
}

struct Pair {
    x: i32,
    y: i32,
}

enum ErrA { A(i32) }
enum ErrB { B }
enum ErrC { C(i32) }

fn color_val(c: Color) -> i32 {
    c match {
        Color.red or Color.yellow => 1i32,
        Color.green => 2i32,
        Color.blue or Color.cyan => 3i32,
    }
}

fn shape_val(s: Shape) -> i32 {
    s match {
        Shape.dot => 5i32,
        Shape.circle(r) if r > 10i32 => r + 100i32,
        Shape.circle(r) => r * 2i32,
        Shape.rect { w, h } if w == h => w * w,
        Shape.rect { w, h } => w + h,
        Shape.nested(Color.red or Color.blue, k) => k + 10i32,
        Shape.nested(_, k) => k,
    }
}

fn int_val(x: i32) -> i32 {
    x match {
        0i32 => 1i32,
        1i32 or 2i32 => 2i32,
        3i32..=9i32 => 3i32,
        10i32..20i32 => 4i32,
        -10i32..=-1i32 => 5i32,
        _ => 6i32,
    }
}

fn u8_exhaustive(b: u8) -> i32 {
    b match {
        0u8 => 1i32,
        1u8..=127u8 => 2i32,
        128u8..=255u8 => 3i32,
    }
}

fn char_val(c: char) -> i32 {
    c match {
        'a' or 'e' or 'i' or 'o' or 'u' => 1i32,
        '0'..='9' => 2i32,
        'A'..='Z' => 3i32,
        _ => 4i32,
    }
}

fn opt_tagged(v: ?i32) -> i32 {
    v match {
        null => 1i32,
        x? if x > 5i32 => x * 2i32,
        x? => x + 1i32,
    }
}

fn opt_ptr_niche(p: ?*i32) -> i32 {
    p match {
        null => 7i32,
        q? => q.*,
    }
}

fn pair_val(p: Pair) -> i32 {
    p match {
        Pair { x: 0i32, y } => y + 10i32,
        Pair { x, y: 0i32 } => x + 20i32,
        Pair { x, y } if x > y => x - y,
        Pair { x, y } => x + y,
    }
}

fn make_multi(tag: i32) -> ![ErrA, ErrB, ErrC] i32 {
    tag match {
        0i32 => 42i32,
        1i32 => error ErrA.A(7i32),
        2i32 => error ErrB.B,
        _ => error ErrC.C(9i32),
    }
}

fn multi_err_val(tag: i32) -> i32 {
    make_multi(tag) match {
        ok! => ok,
        error ErrA.A(v) => v + 10i32,
        error ErrB.B => 20i32,
        error ErrC.C(v) => v + 30i32,
    }
}

fn generic_err_match(r: !E i32, fallback: i32) -> i32 where E {
    r match {
        ok! => ok,
        error _ => fallback,
    }
}

fn mix_case(c: Color, y: i32) -> i32;
fn mix_case(case .red, y: i32) -> i32 { y + 100i32 }
fn mix_case(case .green, y: i32) -> i32 { y + 200i32 }
fn mix_case(case .blue or .yellow or .cyan, y: i32) -> i32 { y + 300i32 }

fn main() -> i32 {
    -- 1. UnitTag enums + or patterns
    if color_val(Color.red) != 1i32 { return 1i32; }
    if color_val(Color.yellow) != 1i32 { return 2i32; }
    if color_val(Color.green) != 2i32 { return 3i32; }
    if color_val(Color.cyan) != 3i32 { return 4i32; }

    -- 2. TaggedUnion enums + struct/tuple payloads + guards + nested or
    if shape_val(Shape.dot) != 5i32 { return 5i32; }
    if shape_val(Shape.circle(12i32)) != 112i32 { return 6i32; }
    if shape_val(Shape.circle(4i32)) != 8i32 { return 7i32; }
    if shape_val(Shape.rect { w: 6i32, h: 6i32 }) != 36i32 { return 8i32; }
    if shape_val(Shape.rect { w: 3i32, h: 4i32 }) != 7i32 { return 9i32; }
    if shape_val(Shape.nested(Color.blue, 5i32)) != 15i32 { return 10i32; }
    if shape_val(Shape.nested(Color.green, 5i32)) != 5i32 { return 11i32; }

    -- 3. Int points + signed/unsigned inclusive & exclusive ranges
    if int_val(0i32) != 1i32 { return 12i32; }
    if int_val(2i32) != 2i32 { return 13i32; }
    if int_val(9i32) != 3i32 { return 14i32; }
    if int_val(10i32) != 4i32 { return 15i32; }
    if int_val(19i32) != 4i32 { return 16i32; }
    if int_val(20i32) != 6i32 { return 17i32; }
    if int_val(-10i32) != 5i32 { return 18i32; }
    if int_val(-1i32) != 5i32 { return 19i32; }
    if int_val(-11i32) != 6i32 { return 20i32; }
    if u8_exhaustive(0u8) != 1i32 { return 21i32; }
    if u8_exhaustive(127u8) != 2i32 { return 22i32; }
    if u8_exhaustive(255u8) != 3i32 { return 23i32; }

    -- 4. Char points + ranges
    if char_val('e') != 1i32 { return 24i32; }
    if char_val('5') != 2i32 { return 25i32; }
    if char_val('Z') != 3i32 { return 26i32; }
    if char_val('!') != 4i32 { return 27i32; }

    -- 5. Optionals (tagged + pointer niche)
    if opt_tagged(null) != 1i32 { return 28i32; }
    if opt_tagged(8i32) != 16i32 { return 29i32; }
    if opt_tagged(3i32) != 4i32 { return 30i32; }
    var target: i32 = 55i32;
    if opt_ptr_niche(null) != 7i32 { return 31i32; }
    if opt_ptr_niche(target.ref) != 55i32 { return 32i32; }

    -- 6. Struct destructuring + guards
    if pair_val(Pair { x: 0i32, y: 5i32 }) != 15i32 { return 33i32; }
    if pair_val(Pair { x: 4i32, y: 0i32 }) != 24i32 { return 34i32; }
    if pair_val(Pair { x: 9i32, y: 3i32 }) != 6i32 { return 35i32; }
    if pair_val(Pair { x: 2i32, y: 8i32 }) != 10i32 { return 36i32; }

    -- 7. Multi-error & generic error rows
    if multi_err_val(0i32) != 42i32 { return 37i32; }
    if multi_err_val(1i32) != 17i32 { return 38i32; }
    if multi_err_val(2i32) != 20i32 { return 39i32; }
    if multi_err_val(3i32) != 39i32 { return 40i32; }
    let ok_a: !ErrA i32 = 13i32;
    let err_a: !ErrA i32 = error ErrA.A(1i32);
    let err_b: !ErrB i32 = error ErrB.B;
    if generic_err_match(ok_a, 99i32) != 13i32 { return 41i32; }
    if generic_err_match(err_a, 77i32) != 77i32 { return 42i32; }
    if generic_err_match(err_b, 88i32) != 88i32 { return 43i32; }

    -- 8. case pattern function with mixed case and plain bound parameters
    if mix_case(Color.red, 5i32) != 105i32 { return 44i32; }
    if mix_case(Color.green, 5i32) != 205i32 { return 45i32; }
    if mix_case(Color.cyan, 4i32) != 304i32 { return 46i32; }

    0i32
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        let code = build_and_run_exit_code("native_dag_suite", src, opt);
        assert_eq!(
            code, 0,
            "native DAG suite failed at {opt:?} with exit code {code}"
        );
    }
}

#[test]
fn dag_native_drop_safety_and_fallback_parity() {
    let src = r#"
struct Tracked {
    counter: *i32,
    tag: i32,
}

impl Drop for Tracked {
    fn drop(*self) {
        let p = self.counter.*;
        p.* = p.* + self.tag.*;
    }
}

enum Holder {
    empty,
    one(Tracked),
    two(Tracked, Tracked),
}

enum Tag { a, b, c }

fn consume_holder(h: Holder) -> i32 {
    h match {
        Holder.empty => 0i32,
        Holder.one(t) => t.tag,
        -- Partial move: first moves out, _ must drop the second Tracked (triggers fallback).
        Holder.two(first, _) => first.tag,
    }
}

fn consume_opt(o: ?Tracked) -> i32 {
    o match {
        null => 0i32,
        t? => t.tag,
    }
}

fn match_str_fallback(s: str) -> i32 {
    s match {
        "alpha" => 1i32,
        "beta" => 2i32,
        _ => 3i32,
    }
}

fn match_float_fallback(x: f64) -> i32 {
    x match {
        0.0f64 => 1i32,
        1.5f64 => 2i32,
        _ => 3i32,
    }
}

fn match_not_fallback(x: i32) -> i32 {
    x match {
        not 0i32 => 10i32,
        _ => 20i32,
    }
}

fn match_ptr_autoderef_fallback(p: *Tag) -> i32 {
    p match {
        Tag.a => 1i32,
        Tag.b => 2i32,
        Tag.c => 3i32,
    }
}

fn main() -> i32 {
    -- 1. Move out of single-payload enum (DAG) + partial-move wild drop (fallback):
    --    Holder.one(tag=10) drops once (+10); Holder.two(tag=20, tag=30) drops both (+50).
    var drops: i32 = 0i32;
    let r1 = consume_holder(Holder.one(Tracked { counter: drops.ref, tag: 10i32 }));
    if r1 != 10i32 { return 1i32; }
    if drops != 10i32 { return 2i32; }

    let r2 = consume_holder(Holder.two(
        Tracked { counter: drops.ref, tag: 20i32 },
        Tracked { counter: drops.ref, tag: 30i32 },
    ));
    if r2 != 20i32 { return 3i32; }
    if drops != 60i32 { return 4i32; }

    -- 2. Move out of ?Tracked (DAG): drops once (+7).
    let r3 = consume_opt(Tracked { counter: drops.ref, tag: 7i32 });
    if r3 != 7i32 { return 5i32; }
    if drops != 67i32 { return 6i32; }
    if consume_opt(null) != 0i32 { return 7i32; }
    if drops != 67i32 { return 8i32; }

    -- 3. Fallback parity checks: str, f64, not, pointer auto-deref.
    if match_str_fallback("alpha") != 1i32 { return 9i32; }
    if match_str_fallback("beta") != 2i32 { return 10i32; }
    if match_str_fallback("gamma") != 3i32 { return 11i32; }
    if match_float_fallback(0.0f64) != 1i32 { return 12i32; }
    if match_float_fallback(1.5f64) != 2i32 { return 13i32; }
    if match_float_fallback(2.5f64) != 3i32 { return 14i32; }
    if match_not_fallback(5i32) != 10i32 { return 15i32; }
    if match_not_fallback(0i32) != 20i32 { return 16i32; }
    let tb = Tag.b;
    if match_ptr_autoderef_fallback(tb.ref) != 2i32 { return 17i32; }

    0i32
}
"#;
    // Verify fallback functions cleanly use sequential `arm_test`, while `consume_opt` uses DAG.
    let ir = emit_llvm_ir_o0("drop_and_fallback_ir", src);
    let opt_ir = extract_fn_ir(&ir, "consume_opt");
    assert!(
        opt_ir.contains("dag_arm") && !opt_ir.contains("arm_test"),
        "expected `consume_opt` to emit via Decision DAG:\n{opt_ir}"
    );
    for fb_fn in [
        "consume_holder",
        "match_str_fallback",
        "match_float_fallback",
        "match_not_fallback",
        "match_ptr_autoderef_fallback",
    ] {
        let fn_ir = extract_fn_ir(&ir, fb_fn);
        assert!(
            fn_ir.contains("arm_test"),
            "expected `{fb_fn}` to cleanly fall back to `arm_test`:\n{fn_ir}"
        );
    }

    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        let code = build_and_run_exit_code("drop_and_fallback", src, opt);
        assert_eq!(
            code, 0,
            "drop & fallback parity suite failed at {opt:?} with exit code {code}"
        );
    }
}
