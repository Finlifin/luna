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

mod common;

use common::{TempDir, shared_cache_dir};
use std::fs;
use std::path::PathBuf;
use std::process::Command;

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

fn temp_case_dir(name: &str) -> TempDir {
    TempDir::new(name)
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
    let str_ir = extract_fn_ir(&ir, "match_str_fallback");
    assert!(
        str_ir.contains("switch i64") && str_ir.contains("str_len") && !str_ir.contains("@memcmp"),
        "expected `match_str_fallback` to emit via static string dispatch DAG:\n{str_ir}"
    );
    for fb_fn in [
        "consume_holder",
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
        // Both moving paths join before the live path in this order.
        let reordered = src.replace("        Holder.empty => 0i32,\n", "").replace(
            "Holder.two(first, _) => first.tag,",
            "Holder.two(first, _) => first.tag,\n        Holder.empty => 0i32,",
        );
        assert_eq!(
            build_and_run_exit_code("drop_after_moving_paths", &reordered, opt),
            0,
            "drop after moving arms at {opt:?}"
        );
    }
}

fn check_source(label: &str, src: &str) -> luna::fcu_driver::FcuCheckReport {
    let dir = temp_case_dir(label);
    let path = dir.join("case.fl");
    fs::write(&path, src).expect("write flurry case");
    check_path_fcu(&path, &sysroot_dir(), shared_cache_dir(), 2).expect("run check_path_fcu")
}

#[test]
fn dag_custom_views_purity_does_not_grant_copy_to_a_value_receiver() {
    let src = r#"
struct Box2 { x: i32, y: i32 }

impl Box2 {
    pub pure case pair(self) -> ?Tuple<i32, i32> {
        if self.x >= 0i32 { (self.x, self.y) } else { null }
    }
}

fn classify(b: Box2) -> i32 {
    b match {
        Box2.pair(1i32, y) => y,
        Box2.pair(_, y) => y + 1i32,
        _ => 0i32,
    }
}

pub fn main() -> i32 { classify(Box2 { x: 2i32, y: 5i32 }) }
"#;
    let report = check_source("non_copy_case_receiver", src);
    let diagnostics = report.diagnostics.join("\n");
    assert!(
        report.error_count > 0 && diagnostics.contains("E7401"),
        "{diagnostics}"
    );
}

#[test]
fn dag_custom_views_ir_switches_caching_and_impure_fallback() {
    let src = r#"
struct PurePairList {
    n: usize,
    a: i32,
    b: i32,
}

impl ListPatternView for PurePairList {
    assoc Element: Type = i32;
    assoc Rest: Type = PurePairList;

    ^attrs.purity.p3
    fn list_pattern_view_get_len(*self) -> usize {
        self.n.*
    }

    ^attrs.purity.p3
    unsafe fn list_pattern_view_get_element(*self, comptime index: usize) -> i32 {
        inline if index == 0usize {
            self.a.*
        } else {
            self.b.*
        }
    }

    ^attrs.purity.p3
    fn list_pattern_view_rest(*self, comptime start: usize) -> PurePairList {
        PurePairList { n: 0usize, a: 0i32, b: 0i32 }
    }
}

struct ImpurePairList {
    n: usize,
    a: i32,
    b: i32,
    calls: *i32,
}

impl ListPatternView for ImpurePairList {
    assoc Element: Type = i32;
    assoc Rest: Type = ImpurePairList;

    fn list_pattern_view_get_len(*self) -> usize {
        let p = self.calls.*;
        p.* = p.* + 1i32;
        self.n.*
    }

    unsafe fn list_pattern_view_get_element(*self, comptime index: usize) -> i32 {
        inline if index == 0usize {
            self.a.*
        } else {
            self.b.*
        }
    }

    fn list_pattern_view_rest(*self, comptime start: usize) -> ImpurePairList {
        ImpurePairList { n: 0usize, a: 0i32, b: 0i32, calls: self.calls.* }
    }
}

struct Box2 {
    x: i32,
    y: i32,
}
derive Copy, Clone for Box2;

impl Box2 {
    pub pure case pair(self) -> ?Tuple<i32, i32> {
        if self.x >= 0i32 { (self.x, self.y) } else { null }
    }

    ^attrs.purity.p3
    pub case is_zero(*self) -> bool {
        self.x.* == 0i32 and self.y.* == 0i32
    }
}

struct ImpureBox {
    v: i32,
    hits: *i32,
}

impl ImpureBox {
    pub case bump(*self) -> ?i32 {
        let p = self.hits.*;
        p.* = p.* + 1i32;
        self.v.*
    }
}

struct Packed {
    raw: i32,
}

pure comptime fn packed_field_type(name: Symbol) -> Type {
    name match {
        .lo => i32,
        .hi => i32,
        _ => NoReturn,
    }
}

impl StructPatternView for Packed {
    assoc FieldType: pure comptime fn(Symbol) -> Type = packed_field_type;

    ^attrs.purity.p3
    fn struct_pattern_view_get(*self, comptime field: Symbol) -> FieldType(field) {
        inline if field == .lo {
            self.raw.* % 1000i32
        } else {
            self.raw.* / 1000i32
        }
    }
}

struct Score {
    val: i32,
}

impl RangePatternView for Score {
    assoc Bound: Type = i32;

    ^attrs.purity.p3
    fn range_pattern_view_contains(*self, start: RangeEnd<i32>, end: RangeEnd<i32>) -> bool {
        let lo_ok = start match {
            RangeEnd.unbounded => true,
            RangeEnd.inclusive(lo) => self.val.* >= lo,
            RangeEnd.exclusive(lo) => self.val.* > lo,
        };
        let hi_ok = end match {
            RangeEnd.unbounded => true,
            RangeEnd.inclusive(hi) => self.val.* <= hi,
            RangeEnd.exclusive(hi) => self.val.* < hi,
        };
        lo_ok and hi_ok
    }
}

-- 1. PureMethods ListPatternView (no StableListPatternView!): exhaustive without `_` + LLVM switch
fn match_pure_list(xs: PurePairList) -> i32 {
    xs match {
        [] => 1i32,
        [a] => a + 10i32,
        [a, b, ..._] => a + b + 100i32,
    }
}

-- 2. Impure ListPatternView: must fall back to sequential arm_test
fn match_impure_list(xs: ImpurePairList) -> i32 {
    xs match {
        [] => 1i32,
        [a] => a + 10i32,
        [a, b] => a + b + 100i32,
        _ => 999i32,
    }
}

-- 3. Pure case view: shared case_id + LLVM switch on payload
fn match_pure_case(b: Box2) -> i32 {
    b match {
        Box2.is_zero() => 1i32,
        Box2.pair(1i32, y) => y + 10i32,
        Box2.pair(2i32, y) => y + 20i32,
        Box2.pair(_, y) => y + 30i32,
        _ => 99i32,
    }
}

-- 4. Impure case view: must fall back to sequential arm_test
fn match_impure_case(b: ImpureBox) -> i32 {
    b match {
        ImpureBox.bump(1i32) => 10i32,
        ImpureBox.bump(2i32) => 20i32,
        ImpureBox.bump(3i32) => 30i32,
        _ => 40i32,
    }
}

-- 5. Pure StructPatternView: cached field reads + LLVM switch
fn match_struct_view(p: Packed) -> i32 {
    p match {
        Packed { lo: 1i32, hi } => hi + 10i32,
        Packed { lo: 2i32, hi } => hi + 20i32,
        Packed { lo, hi } => lo + hi,
    }
}

-- 6. Stable ConcatPatternView on str: chained `++` deduplicates outer prefix strip
fn match_concat_view(s: str) -> i32 {
    s match {
        "http://" ++ ("api/" ++ _) => 1i32,
        "http://" ++ _ => 2i32,
        "https://" ++ _ => 3i32,
        _ => 4i32,
    }
}

-- 7. Pure RangePatternView
fn match_range_view(s: Score) -> i32 {
    s match {
        0i32..=59i32 => 1i32,
        60i32..=89i32 => 2i32,
        90i32..=100i32 => 3i32,
        _ => 4i32,
    }
}

fn main() -> i32 {
    var c: i32 = 0i32;
    let a = match_pure_list(PurePairList { n: 2usize, a: 3i32, b: 4i32 });
    let b = match_impure_list(ImpurePairList { n: 2usize, a: 3i32, b: 4i32, calls: c.ref });
    let d = match_pure_case(Box2 { x: 2i32, y: 5i32 });
    let e = match_impure_case(ImpureBox { v: 3i32, hits: c.ref });
    let f = match_struct_view(Packed { raw: 3002i32 });
    let g = match_concat_view("http://api/v1");
    let h = match_range_view(Score { val: 75i32 });
    a + b + d + e + f + g + h
}
"#;
    let ir = emit_llvm_ir_o0("custom_views_ir", src);

    // Pure / stable views MUST emit Decision DAG with lazy caches (`dag_vc_hit`) and zero `arm_test`.
    for dag_fn in [
        "match_pure_list",
        "match_pure_case",
        "match_struct_view",
        "match_concat_view",
        "match_range_view",
    ] {
        let fn_ir = extract_fn_ir(&ir, dag_fn);
        assert!(
            fn_ir.contains("dag_arm") && fn_ir.contains("dag_vc_hit"),
            "expected Decision DAG + lazy view cache (`dag_vc_hit`) in `{dag_fn}` at -O0:\n{fn_ir}"
        );
        assert!(
            !fn_ir.contains("arm_test"),
            "unexpected sequential `arm_test` fallback in pure/stable `{dag_fn}`:\n{fn_ir}"
        );
    }

    // `match_pure_list`, `match_pure_case`, and `match_struct_view` MUST emit genuine LLVM `switch`!
    for sw_fn in ["match_pure_list", "match_pure_case", "match_struct_view"] {
        let fn_ir = extract_fn_ir(&ir, sw_fn);
        assert!(
            fn_ir.contains("switch "),
            "expected genuine LLVM `switch` in `{sw_fn}` at -O0:\n{fn_ir}"
        );
    }

    // Impure views MUST fall back to sequential `arm_test` (zero `dag_vc_hit` caching!).
    for imp_fn in ["match_impure_list", "match_impure_case"] {
        let fn_ir = extract_fn_ir(&ir, imp_fn);
        assert!(
            fn_ir.contains("arm_test") && !fn_ir.contains("dag_vc_hit"),
            "expected impure `{imp_fn}` to fall back without caching:\n{fn_ir}"
        );
    }

    // Negative diagnostic check: impure `ListPatternView` omitting `_` MUST fail E2301!
    let impure_non_exh = r#"
struct BadList { n: usize }
impl ListPatternView for BadList {
    assoc Element: Type = i32;
    assoc Rest: Type = BadList;
    fn list_pattern_view_get_len(*self) -> usize { self.n.* }
    unsafe fn list_pattern_view_get_element(*self, comptime index: usize) -> i32 { 0i32 }
    fn list_pattern_view_rest(*self, comptime start: usize) -> BadList { BadList { n: 0usize } }
}
fn bad(xs: BadList) -> i32 {
    xs match {
        [] => 0i32,
        [a, ..._] => a,
    }
}
fn main() -> i32 { bad(BadList { n: 0usize }) }
"#;
    let rep = check_source("impure_list_non_exh", impure_non_exh);
    assert!(
        rep.error_count > 0 && rep.diagnostics.join("\n").contains("2301"),
        "impure ListPatternView omitting `_` must fail with E2301, got:\n{}",
        rep.diagnostics.join("\n")
    );

    // Negative purity verification check: declaring `^attrs.purity.p3` on a mutating view method
    // MUST be rejected by `fcu_verify` (`E7501`), preventing forged pure views!
    let forged_p3 = r#"
struct MutBox { v: i32, log: *i32 }
impl MutBox {
    ^attrs.purity.p3
    pub case peek(*self) -> ?i32 {
        let p = self.log.*;
        p.* = p.* + 1i32;
        self.v.*
    }
}
fn main() -> i32 {
    var log: i32 = 0i32;
    let b = MutBox { v: 1i32, log: log.ref };
    b match {
        MutBox.peek(x) => x,
        _ => 0i32,
    }
}
"#;
    let rep_p3 = check_source("forged_p3_view", forged_p3);
    assert!(
        rep_p3.error_count > 0 && rep_p3.diagnostics.join("\n").contains("7501"),
        "mutating view falsely declared `^attrs.purity.p3` must fail with E7501, got:\n{}",
        rep_p3.diagnostics.join("\n")
    );
}

#[test]
fn dag_custom_views_single_observation_purity_and_loop_reset() {
    let src = r#"
struct CountingList {
    n: usize,
    a: i32,
    b: i32,
    len_calls: *i32,
    elem_calls: *i32,
}

impl ListPatternView for CountingList {
    assoc Element: Type = i32;
    assoc Rest: Type = CountingList;

    fn list_pattern_view_get_len(*self) -> usize {
        let p = self.len_calls.*;
        p.* = p.* + 1i32;
        self.n.*
    }

    unsafe fn list_pattern_view_get_element(*self, comptime index: usize) -> i32 {
        let p = self.elem_calls.*;
        p.* = p.* + 1i32;
        inline if index == 0usize { self.a.* } else { self.b.* }
    }

    fn list_pattern_view_rest(*self, comptime start: usize) -> CountingList {
        CountingList {
            n: 0usize,
            a: 0i32,
            b: 0i32,
            len_calls: self.len_calls.*,
            elem_calls: self.elem_calls.*,
        }
    }
}

unsafe impl StableListPatternView for CountingList {}

struct ImpureList {
    n: usize,
    a: i32,
    b: i32,
    len_calls: *i32,
}

impl ListPatternView for ImpureList {
    assoc Element: Type = i32;
    assoc Rest: Type = ImpureList;

    fn list_pattern_view_get_len(*self) -> usize {
        let p = self.len_calls.*;
        p.* = p.* + 1i32;
        self.n.*
    }

    unsafe fn list_pattern_view_get_element(*self, comptime index: usize) -> i32 {
        inline if index == 0usize { self.a.* } else { self.b.* }
    }

    fn list_pattern_view_rest(*self, comptime start: usize) -> ImpureList {
        ImpureList { n: 0usize, a: 0i32, b: 0i32, len_calls: self.len_calls.* }
    }
}

struct ImpureBox {
    v: i32,
    hits: *i32,
}

impl ImpureBox {
    pub case bump(*self) -> ?i32 {
        let p = self.hits.*;
        p.* = p.* + 1i32;
        self.v.*
    }
}

struct Box2 {
    x: i32,
    y: i32,
}
derive Copy, Clone for Box2;

impl Box2 {
    pub pure case pair(self) -> ?Tuple<i32, i32> {
        if self.x >= 0i32 { (self.x, self.y) } else { null }
    }

    ^attrs.purity.p3
    pub case is_zero(*self) -> bool {
        self.x.* == 0i32 and self.y.* == 0i32
    }
}

struct Packed {
    raw: i32,
}

pure comptime fn packed_field_type(name: Symbol) -> Type {
    name match {
        .lo => i32,
        .hi => i32,
        _ => NoReturn,
    }
}

impl StructPatternView for Packed {
    assoc FieldType: pure comptime fn(Symbol) -> Type = packed_field_type;

    ^attrs.purity.p3
    fn struct_pattern_view_get(*self, comptime field: Symbol) -> FieldType(field) {
        inline if field == .lo {
            self.raw.* % 1000i32
        } else {
            self.raw.* / 1000i32
        }
    }
}

fn dispatch_counting(xs: CountingList) -> i32 {
    xs match {
        [] => 1i32,
        [1i32] => 2i32,
        [2i32] => 3i32,
        [1i32, 2i32] => 4i32,
        [a, b, ..._] => a * 10i32 + b,
        _ => 99i32,
    }
}

fn dispatch_impure(xs: ImpureList) -> i32 {
    xs match {
        [] => 1i32,
        [1i32] => 2i32,
        [1i32, 2i32] => 4i32,
        [a, b] => a * 10i32 + b,
        _ => 99i32,
    }
}

fn dispatch_impure_case(b: ImpureBox) -> i32 {
    b match {
        ImpureBox.bump(1i32) => 10i32,
        ImpureBox.bump(2i32) => 20i32,
        ImpureBox.bump(3i32) => 30i32,
        _ => 40i32,
    }
}

fn dispatch_pure_case(b: Box2) -> i32 {
    b match {
        Box2.is_zero() => 1i32,
        Box2.pair(1i32, y) => y + 10i32,
        Box2.pair(2i32, y) => y + 20i32,
        Box2.pair(_, y) => y + 30i32,
        _ => 99i32,
    }
}

fn dispatch_concat(s: str) -> i32 {
    s match {
        "http://" ++ ("api/" ++ _) => 1i32,
        "http://" ++ _ => 2i32,
        "https://" ++ _ => 3i32,
        _ => 4i32,
    }
}

fn dispatch_packed(p: Packed) -> i32 {
    p match {
        Packed { lo: 1i32, hi } => hi + 10i32,
        Packed { lo: 2i32, hi } => hi + 20i32,
        Packed { lo, hi } => lo + hi,
    }
}

fn main() -> i32 {
    -- 1. Single-observation proof on CountingList across 5 arms:
    --    len_calls MUST be 1 and elem_calls MUST be 2 (never re-evaluated across arms).
    var len_c: i32 = 0i32;
    var elem_c: i32 = 0i32;
    let r1 = dispatch_counting(CountingList {
        n: 2usize,
        a: 1i32,
        b: 9i32,
        len_calls: len_c.ref,
        elem_calls: elem_c.ref,
    });
    if r1 != 19i32 { return 1i32; }
    if len_c != 1i32 { return 2i32; }
    if elem_c != 2i32 { return 3i32; }

    -- 2. Loop reset proof: 3 iterations inside a while loop must observe fresh len each iteration.
    var loop_len_c: i32 = 0i32;
    var loop_elem_c: i32 = 0i32;
    var i: usize = 0usize;
    var sum: i32 = 0i32;
    while i < 3usize {
        let cur = CountingList {
            n: i,
            a: 1i32,
            b: 2i32,
            len_calls: loop_len_c.ref,
            elem_calls: loop_elem_c.ref,
        };
        let v = cur match {
            [] => 1i32,
            [1i32] => 2i32,
            [1i32, 2i32] => 4i32,
            _ => 99i32,
        };
        sum = sum + v;
        i = i + 1usize;
    }
    if sum != 7i32 { return 4i32; }
    if loop_len_c != 3i32 { return 5i32; }
    -- i=0: 0 elem reads; i=1: 1 elem read; i=2: 2 elem reads => total 3
    if loop_elem_c != 3i32 { return 6i32; }

    -- 3. Impure ListPatternView MUST re-observe len per arm (4 arms checked -> 4 calls!).
    var imp_len: i32 = 0i32;
    let r_imp = dispatch_impure(ImpureList { n: 2usize, a: 1i32, b: 9i32, len_calls: imp_len.ref });
    if r_imp != 19i32 { return 7i32; }
    if imp_len != 4i32 { return 8i32; }

    -- 4. Impure case view MUST re-invoke per arm (3 arms checked -> 3 calls!).
    var imp_hits: i32 = 0i32;
    let r_ic = dispatch_impure_case(ImpureBox { v: 3i32, hits: imp_hits.ref });
    if r_ic != 30i32 { return 9i32; }
    if imp_hits != 3i32 { return 10i32; }

    -- 5. Pure case (predicate + payload), ConcatPatternView, StructPatternView.
    if dispatch_pure_case(Box2 { x: 0i32, y: 0i32 }) != 1i32 { return 11i32; }
    if dispatch_pure_case(Box2 { x: 1i32, y: 5i32 }) != 15i32 { return 12i32; }
    if dispatch_pure_case(Box2 { x: 2i32, y: 5i32 }) != 25i32 { return 13i32; }
    if dispatch_pure_case(Box2 { x: 7i32, y: 5i32 }) != 35i32 { return 14i32; }
    if dispatch_pure_case(Box2 { x: -1i32, y: 5i32 }) != 99i32 { return 15i32; }
    if dispatch_concat("http://api/v1") != 1i32 { return 16i32; }
    if dispatch_concat("http://home") != 2i32 { return 17i32; }
    if dispatch_concat("https://secure") != 3i32 { return 18i32; }
    if dispatch_concat("ftp://other") != 4i32 { return 19i32; }
    if dispatch_packed(Packed { raw: 5001i32 }) != 15i32 { return 20i32; }
    if dispatch_packed(Packed { raw: 5002i32 }) != 25i32 { return 21i32; }
    if dispatch_packed(Packed { raw: 5003i32 }) != 8i32 { return 22i32; }

    0i32
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        let code = build_and_run_exit_code("custom_views_runtime", src, opt);
        assert_eq!(
            code, 0,
            "custom views runtime suite failed at {opt:?} with exit code {code}"
        );
    }
}

#[test]
fn dag_pattern_enum_and_try_from_ir_and_native_256() {
    let src = r#"
use std.prelude.*;
use std.text.utf8.{Utf8Byte, decode_hex_digit, utf8_byte};

-- User-defined non-exhaustive discrete-tag pattern enum with distinct names & encodings:
-- combines exact constants, grouped variants, contiguous LSB ranges, and non-contiguous masks.
^attrs.layout.base_type(u8)
^attrs.layout.width(8)
^attrs.layout.discrete_tag
enum UserProtoByte {
    ctrl.{
        nul = 0x00,
        soh = 0x01,
        stx = 0x02,
        etx = 0x03,
    },
    frame_lo: 0b0010 (tag: BitVec<4>),
    frame_hi: 0b0011 (tag: BitVec<4>),
    mark_a = 0x55,
    mark_b = 0xAA,
    -- Non-contiguous mask (bit 5 free, fixed_mask = 0xDF): matches 0x48/0x68 and 0x49/0x69
    sig_h: 0b01 (_: BitVec<1>) 01000,
    sig_i: 0b01 (_: BitVec<1>) 01001,
}

fn classify_user_proto(b: u8) -> i32 {
    UserProtoByte.try_from(b) match {
        .ctrl? => 100i32,
        .frame_lo { tag }? => 200i32 + tag.as(u32).as(i32),
        .frame_hi { tag }? => 300i32 + tag.as(u32).as(i32),
        .mark_a? => 401i32,
        .mark_b? => 402i32,
        .sig_h? => 501i32,
        .sig_i? => 502i32,
        null => -1i32,
    }
}

fn is_frame_byte(b: u8) -> bool {
    UserProtoByte.try_from(b) match {
        .frame_lo { tag: _ }? or .frame_hi { tag: _ }? => true,
        _ => false,
    }
}

fn classify_hex_wrapper(b: u8) -> i32 {
    decode_hex_digit(b) match {
        v? => v.as(i32),
        null => -1i32,
    }
}

fn classify_utf8_byte(b: u8) -> i32 {
    utf8_byte(b) match {
        .ascii { bits } => bits.as(u32).as(i32),
        .cont { bits } => 1000i32 + bits.as(u32).as(i32),
        .lead2 { bits } => 2000i32 + bits.as(u32).as(i32),
        .lead3 { bits } => 3000i32 + bits.as(u32).as(i32),
        .lead4 { bits } => 4000i32 + bits.as(u32).as(i32),
        .invalid { bits } => 5000i32 + bits.as(u32).as(i32),
    }
}

fn ref_user_proto(b: u8) -> i32 {
    when {
        b <= 0x03u8 => 100i32,
        b >= 0x20u8 and b <= 0x2Fu8 => 200i32 + (b - 0x20u8).as(i32),
        b >= 0x30u8 and b <= 0x3Fu8 => 300i32 + (b - 0x30u8).as(i32),
        b == 0x55u8 => 401i32,
        b == 0xAAu8 => 402i32,
        b == 0x48u8 or b == 0x68u8 => 501i32,
        b == 0x49u8 or b == 0x69u8 => 502i32,
        else => -1i32,
    }
}

fn ref_hex(b: u8) -> i32 {
    when {
        b >= 0x30u8 and b <= 0x39u8 => (b - 0x30u8).as(i32),
        b >= 0x41u8 and b <= 0x46u8 => (b - 0x41u8).as(i32) + 10i32,
        b >= 0x61u8 and b <= 0x66u8 => (b - 0x61u8).as(i32) + 10i32,
        else => -1i32,
    }
}

fn ref_utf8(b: u8) -> i32 {
    when {
        b < 0x80u8 => b.as(i32),
        b < 0xC0u8 => 1000i32 + (b - 0x80u8).as(i32),
        b < 0xE0u8 => 2000i32 + (b - 0xC0u8).as(i32),
        b < 0xF0u8 => 3000i32 + (b - 0xE0u8).as(i32),
        b < 0xF8u8 => 4000i32 + (b - 0xF0u8).as(i32),
        else => 5000i32 + (b - 0xF8u8).as(i32),
    }
}

fn main() -> i32 {
    var raw: i32 = 0i32;
    while raw < 256i32 {
        let b: u8 = raw'bitvec[0..8].as(u8);
        if classify_user_proto(b) != ref_user_proto(b) { return 1i32; }
        let want_frame = b >= 0x20u8 and b <= 0x3Fu8;
        if is_frame_byte(b) != want_frame { return 2i32; }
        if classify_hex_wrapper(b) != ref_hex(b) { return 3i32; }
        if classify_utf8_byte(b) != ref_utf8(b) { return 4i32; }
        raw = raw + 1i32;
    }
    0i32
}
"#;

    // 1. Verify -O0 LLVM IR emits genuine Decision DAG switches, coalesced ranges,
    //    shared-mask switches (`dag_pe_m`), and zero sequential `arm_test` / `pe_mask` fallback.
    let ir_o0 = emit_llvm_ir_o0("pattern_enum_dag_ir", src);

    let proto_ir = extract_fn_ir(&ir_o0, "classify_user_proto");
    assert!(
        proto_ir.contains("dag_arm"),
        "classify_user_proto must lower via CompactMatchPlan DAG:\n{proto_ir}"
    );
    assert!(
        proto_ir.contains("switch i8 "),
        "classify_user_proto must emit native LLVM switch for point variants:\n{proto_ir}"
    );
    assert!(
        proto_ir.contains("dag_pe_m"),
        "classify_user_proto must emit shared-mask `and` for non-contiguous bit masks:\n{proto_ir}"
    );
    assert!(
        !proto_ir.contains("arm_test") && !proto_ir.contains("pe_mask"),
        "classify_user_proto (and its try_from) must NOT fall back to sequential pattern lowering:\n{proto_ir}"
    );

    let frame_ir = extract_fn_ir(&ir_o0, "is_frame_byte");
    assert!(
        frame_ir.contains("dag_arm")
            && !frame_ir.contains("arm_test")
            && !frame_ir.contains("pe_mask"),
        "is_frame_byte must lower via CompactMatchPlan DAG:\n{frame_ir}"
    );
    // `.frame_lo or .frame_hi` must coalesce [0x20..=0x2F] and [0x30..=0x3F] into [32..=63]!
    assert!(
        frame_ir.contains("icmp uge i8 ") && frame_ir.contains(" 32") && frame_ir.contains(" 63"),
        "is_frame_byte should coalesce adjacent prefix ranges [0x20..=0x2F] and [0x30..=0x3F] into [32..=63]:\n{frame_ir}"
    );

    let utf8_ir = extract_fn_ir(&ir_o0, "classify_utf8_byte");
    assert!(
        utf8_ir.contains("dag_arm")
            && !utf8_ir.contains("arm_test")
            && !utf8_ir.contains("pe_mask"),
        "classify_utf8_byte must lower via CompactMatchPlan DAG:\n{utf8_ir}"
    );

    // Real sysroot `std.text.utf8.decode_hex_digit` must also lower through DAG without fallback!
    let hex_ir = extract_fn_ir(&ir_o0, "decode_hex_digit");
    assert!(
        hex_ir.contains("dag_arm") && hex_ir.contains("dag_pe_m"),
        "sysroot std.text.utf8.decode_hex_digit must lower via DAG with shared-mask switch:\n{hex_ir}"
    );
    assert!(
        !hex_ir.contains("arm_test") && !hex_ir.contains("pe_mask"),
        "sysroot std.text.utf8.decode_hex_digit must NOT fall back to sequential lowering:\n{hex_ir}"
    );

    // 2. Verify native execution across all 256 byte values at both O0 and O2.
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        let code = build_and_run_exit_code("pattern_enum_dag_native", src, opt);
        assert_eq!(
            code, 0,
            "pattern_enum 256-byte native suite failed at {opt:?} with exit code {code}"
        );
    }

    // 3. Cold-cache vs. warm-cache parity on real sysroot (.flimg serialization of PatternEnumLayout + CompactMatchPlan).
    let cold_cache = temp_case_dir("pattern_enum_cold_cache");
    let case_dir = temp_case_dir("pattern_enum_cache_src");
    let case_path = case_dir.join("case.fl");
    fs::write(&case_path, src).expect("write cache test case");
    let opts = FcuBuildOptions {
        opt_level: OptimizationLevel::O0,
        lto_mode: LtoMode::None,
        jobs: 2,
        verify_modules: true,
        ..FcuBuildOptions::default()
    };
    let cold_ir = String::from_utf8(
        emit_artifact_path_fcu(
            &case_path,
            &sysroot_dir(),
            &cold_cache,
            opts.clone(),
            SingleModuleArtifact::LlvmIr,
        )
        .expect("cold-cache IR emit"),
    )
    .expect("valid UTF-8");
    let warm_ir = String::from_utf8(
        emit_artifact_path_fcu(
            &case_path,
            &sysroot_dir(),
            &cold_cache,
            opts,
            SingleModuleArtifact::LlvmIr,
        )
        .expect("warm-cache IR emit"),
    )
    .expect("valid UTF-8");
    assert_eq!(
        extract_fn_ir(&cold_ir, "classify_user_proto"),
        extract_fn_ir(&warm_ir, "classify_user_proto"),
        "cold and warm cache must produce identical DAG LLVM IR"
    );
    assert_eq!(
        extract_fn_ir(&cold_ir, "decode_hex_digit"),
        extract_fn_ir(&warm_ir, "decode_hex_digit"),
        "cold and warm cache must produce identical sysroot decode_hex_digit DAG LLVM IR"
    );
}

#[test]
fn dag_bitvec_patterns_ir_and_native() {
    let src = r#"
use std.prelude.*;

typealias SignBit = ArbitraryWidthInteger<1>;
typealias UnsignedNibble = ArbitraryWidthInteger<4>;
typealias Nibble = BitVec<4>;
typealias Pair2 = BitVec<2>;

-- 1. Integer literal match on BitVec<4> (same shape as json_kit_neo writer `lo match { 0x8 => ... }`)
fn map_ctrl_nibble(lo: Nibble) -> i32 {
    lo match {
        0x8 => 80i32,
        0x9 => 90i32,
        0xA => 100i32,
        0xC => 120i32,
        0xD => 130i32,
        _ => lo.as(u32).as(i32),
    }
}

-- 2. Or-pattern binding same variable from DIFFERENT bit offsets (docs/control-flow/pattern-matching/bitvec.md)
fn selected_segment(value: Nibble) -> Pair2 {
    value match {
        0b (part: Pair2) 11 or 0b00 (part: Pair2) => part,
        _ => 0,
    }
}

-- 3. Multi-segment BitVec<8> with fixed prefixes, wildcards, typed UnsignedNibble/bool/BitVec slices, and arm guard
fn decode_byte_bv(bits: BitVec<8>) -> i32 {
    bits match {
        0b1111 (lo: UnsignedNibble) if lo >= 10 => 500i32 + lo'bitvec.as(u32).as(i32),
        0b1111 (lo: UnsignedNibble) => 400i32 + lo'bitvec.as(u32).as(i32),
        0b (flag: bool) 010 (lo: BitVec<4>) => {
            if flag { 300i32 + lo.as(u32).as(i32) } else { 200i32 + lo.as(u32).as(i32) }
        },
        0x0x => 100i32,
        _ => bits.as(u32).as(i32),
    }
}

-- 4. IEEE-754 f32 bit decomposition with typed SignBit/u8/BitVec<23> segments and guard
fn classify_f32_bits(bits: BitVec<32>) -> i32 {
    bits match {
        0b(_: SignBit) 11111111 (mantissa: BitVec<23>) if mantissa != 0 => 1i32,
        0b(sign: SignBit) 11111111 00000000000000000000000 => if sign == 0 { 2i32 } else { 3i32 },
        0b(sign: SignBit) (exp: u8) (mant: BitVec<23>) if exp == 130u8 and mant == 0b10110100000000000000000 => {
            10i32 + sign'bitvec.as(u32).as(i32)
        },
        _ => 0i32,
    }
}

-- 5. Fallback parity: `not (...)` on BitVec must still fall back cleanly and match exact semantics
fn outside_prefix(value: Nibble) -> bool {
    value match {
        not (0b10 (_: Pair2)) => true,
        0b10 (_: Pair2) => false,
    }
}

-- 6. Fallback parity: inner guard inside a typed BitVec segment must fall back safely
fn inner_guard_bv(bits: BitVec<8>) -> i32 {
    bits match {
        0b1010 ((x if x > 5): UnsignedNibble) => 100i32 + x'bitvec.as(u32).as(i32),
        0b1010 (x: UnsignedNibble) => 50i32 + x'bitvec.as(u32).as(i32),
        _ => 0i32,
    }
}

fn main() -> i32 {
    -- Verify all 16 BitVec<4> values on map_ctrl_nibble, selected_segment, outside_prefix
    var n: i32 = 0i32;
    while n < 16i32 {
        let bv: Nibble = n'bitvec[0..4];
        let got_ctrl = map_ctrl_nibble(bv);
        let ref_ctrl = when {
            n == 8i32 => 80i32,
            n == 9i32 => 90i32,
            n == 10i32 => 100i32,
            n == 12i32 => 120i32,
            n == 13i32 => 130i32,
            else => n,
        };
        if got_ctrl != ref_ctrl { return 1i32; }

        let hi2 = n / 4i32;
        let lo2 = n % 4i32;
        let ref_seg = if lo2 == 3i32 { hi2 } else if hi2 == 0i32 { lo2 } else { 0i32 };
        if selected_segment(bv).as(u32).as(i32) != ref_seg { return 2i32; }

        let ref_out = hi2 != 2i32;
        if outside_prefix(bv) != ref_out { return 3i32; }
        n = n + 1i32;
    }

    -- Verify all 256 BitVec<8> values on decode_byte_bv and inner_guard_bv
    var i: i32 = 0i32;
    while i < 256i32 {
        let bv8: BitVec<8> = i'bitvec[0..8];
        let hi4 = i / 16i32;
        let lo4 = i % 16i32;
        let ref_dec = when {
            hi4 == 15i32 and lo4 >= 10i32 => 500i32 + lo4,
            hi4 == 15i32 => 400i32 + lo4,
            hi4 == 10i32 => 300i32 + lo4,
            hi4 == 2i32 => 200i32 + lo4,
            hi4 == 0i32 => 100i32,
            else => i,
        };
        if decode_byte_bv(bv8) != ref_dec { return 4i32; }

        let ref_ig = when {
            hi4 == 10i32 and lo4 > 5i32 => 100i32 + lo4,
            hi4 == 10i32 => 50i32 + lo4,
            else => 0i32,
        };
        if inner_guard_bv(bv8) != ref_ig { return 5i32; }
        i = i + 1i32;
    }

    -- Verify IEEE-754 f32 classification (13.625, -13.625, +Inf, -Inf, NaN, normal)
    let f_pos: f32 = 13.625f32;
    let f_neg: f32 = -13.625f32;
    if classify_f32_bits(f_pos'bitvec) != 10i32 { return 6i32; }
    if classify_f32_bits(f_neg'bitvec) != 11i32 { return 7i32; }
    if classify_f32_bits(0x7F800000u32'bitvec) != 2i32 { return 8i32; }
    if classify_f32_bits(0xFF800000u32'bitvec) != 3i32 { return 9i32; }
    if classify_f32_bits(0x7FC00001u32'bitvec) != 1i32 { return 10i32; }
    if classify_f32_bits(0x3F800000u32'bitvec) != 0i32 { return 11i32; }

    0i32
}
"#;

    let ir_o0 = emit_llvm_ir_o0("bitvec_dag_ir", src);

    for fn_name in [
        "map_ctrl_nibble",
        "selected_segment",
        "decode_byte_bv",
        "classify_f32_bits",
    ] {
        let fn_ir = extract_fn_ir(&ir_o0, fn_name);
        assert!(
            fn_ir.contains("dag_arm"),
            "{fn_name} must lower through CompactMatchPlan DAG:\n{fn_ir}"
        );
        assert!(
            !fn_ir.contains("arm_test"),
            "{fn_name} must NOT fall back to sequential arm_test:\n{fn_ir}"
        );
    }

    let ctrl_ir = extract_fn_ir(&ir_o0, "map_ctrl_nibble");
    assert!(
        ctrl_ir.contains("switch i4 "),
        "map_ctrl_nibble must emit native LLVM `switch i4` for BitVec<4> literal cases:\n{ctrl_ir}"
    );

    let seg_ir = extract_fn_ir(&ir_o0, "selected_segment");
    let seg_arm_count = seg_ir.matches("dag_arm").count();
    assert!(
        seg_arm_count >= 1,
        "selected_segment must emit shared dag_arm block across or-alternatives:\n{seg_ir}"
    );

    // Unsupported inner guard & `not` must cleanly fall back to sequential lowering.
    let ig_ir = extract_fn_ir(&ir_o0, "inner_guard_bv");
    assert!(
        !ig_ir.contains("dag_arm"),
        "inner_guard_bv (inner guard inside BitVec segment) must stay on sequential fallback:\n{ig_ir}"
    );

    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        let code = build_and_run_exit_code("bitvec_dag_native", src, opt);
        assert_eq!(
            code, 0,
            "BitVec DAG native suite failed at {opt:?} with exit code {code}"
        );
    }
}

#[test]
fn failed_alternatives_cancel_only_their_own_wildcard_drops() {
    let src = r#"
struct Mark { counter: *i32, weight: i32, }
impl Drop for Mark {
    fn drop(*self) {
        self.counter.*.* += self.weight.*;
    }
}

fn group(p: *i32, n: i32) -> Tuple<?Mark, i32, Mark> {
    (Mark { counter: p, weight: 10i32 }, n, Mark { counter: p, weight: 1i32 })
}

fn matched(p: *i32, n: i32) -> i32 {
    group(p, n) match {
        (_?, 1i32, x) or (_?, 2i32, x) or (_?, 3i32, x) => x.weight,
        _ => 0i32,
    }
}

fn nested(p: *i32) -> i32 {
    let prefix: ?Mark = Mark { counter: p, weight: 100i32 };
    (prefix, group(p, 2i32)) match {
        (_?, ((_?, 1i32, x) or (_?, 2i32, x))) => x.weight,
        _ => 0i32,
    }
}

fn bound(p: *i32) -> i32 {
    let (_?, 1i32, x) or (_?, 2i32, x) = group(p, 2i32) else { return 0i32; };
    x.weight
}

fn main() -> i32 {
    var count = 0i32;
    return 1i32 while matched(count.ref, 1i32) != 1i32 or count != 11i32;
    return 2i32 while matched(count.ref, 3i32) != 1i32 or count != 22i32;
    return 3i32 while matched(count.ref, 4i32) != 0i32 or count != 33i32;
    return 4i32 while nested(count.ref) != 1i32 or count != 144i32;
    return 5i32 while bound(count.ref) != 1i32 or count != 155i32;
    0i32
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(
            build_and_run_exit_code("or_wildcard_cleanup", src, opt),
            0,
            "{opt:?}"
        );
    }
}

#[test]
fn issue_0303_comptime_arm_bindings_are_lexical() {
    let src = r#"
pure comptime fn shadow(v: ?i32) -> i32 {
    let x = 100i32;
    let r = v match { x? => x + 1i32, null => 0i32 };
    r + x
}

pure comptime fn PickType(v: ?Type) -> Type {
    let x: Type = i32;
    let _ = v match { x? => x, null => bool };
    x
}

fn runtime(v: ?i32) -> i32 {
    let x = 100i32;
    let r = v match { x? => x + 1i32, null => 0i32 };
    r + x
}

pure comptime fn guarded(v: ?i32) -> i32 {
    let x = 100i32;
    let n = v match {
        x? if x < 0i32 => 1i32,
        x? => x,
        null => 0i32,
    };
    n + x
}

const GUARDED: i32 = guarded(7i32);
const OUT: i32 = shadow(7i32);
const SIZE: usize = Type.size_of(PickType(u64));

fn main() -> i32 {
    return 1i32 while OUT != 108i32 or OUT != runtime(7i32);
    return 2i32 while SIZE != 4usize;
    return 3i32 while GUARDED != 107i32;
    0i32
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(build_and_run_exit_code("ct_shadow", src, opt), 0, "{opt:?}");
    }
}

#[test]
fn issue_0303_comptime_named_fields_and_nested_variants() {
    let src = r#"
struct Point { x: i32, y: i32 }
enum Shape { dot, rect { w: i32, h: i32 } }

pure comptime fn point(p: Point) -> i32 {
    let y = true;
    let r = p match {
        Point { x: 0, y } => y,
        Point { x, y } => x + y,
    };
    if y { r } else { 0i32 }
}

pure comptime fn nested(v: ?Shape) -> i32 {
    v match {
        Shape.rect { w: 3, h }? => h,
        Shape.rect { w, h }? => w + h,
        _ => 0i32,
    }
}

const A: i32 = point(Point { x: 10, y: 20 });
const B: i32 = point(Point { x: 0, y: 7 });
const C: i32 = nested(Shape.rect { w: 3, h: 9 });
const D: i32 = nested(Shape.rect { w: 4, h: 9 });
const E: i32 = nested(Shape.dot);

fn main() -> i32 {
    return 1i32 while A != 30i32 or B != 7i32;
    return 2i32 while C != 9i32 or D != 13i32 or E != 0i32;
    0i32
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(build_and_run_exit_code("ct_fields", src, opt), 0, "{opt:?}");
    }
}

#[test]
fn case_function_abi_exports_include_dispatch_bodies() {
    let src = r#"
^attrs.abi(.c)
pub fn exported_case(x: i32) -> i32;
fn exported_case(case 0) -> i32 { 41i32 }
fn exported_case(case ..0) -> i32 { 42i32 }
fn exported_case(case 1..) -> i32 { 43i32 }

fn main() -> i32 { 0i32 }
"#;
    let ir = emit_llvm_ir_o0("case_export", src);
    let dispatch = extract_fn_ir(&ir, "exported_case");
    for value in ["41", "42", "43"] {
        assert!(
            dispatch.contains(value),
            "missing arm result {value} in {dispatch}"
        );
    }
}

#[test]
fn issue_0320_known_match_exits_and_loop_returns() {
    let src = r#"
enum Signal { idle, ready(Tuple<bool, bool>) }
struct Flag { on: bool }

pub fn spin() -> bool {
    while true {
        Signal.ready((true, false)) match {
            .ready((true, false)) => continue,
            _ => break,
        }
    }
}

fn value() -> i32 {
    while true {
        Flag { on: true } match {
            Flag { on: true } => return 42i32,
            _ => break,
        }
    }
}

fn main() -> i32 { value() }
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(build_and_run_exit_code("loop_returns", src, opt), 42);
    }
}

#[test]
fn issue_0306_range_endpoints_are_checked_before_coverage() {
    for (label, ty, range, code) in [
        ("u8_upper", "u8", "1..=256", "E2238"),
        ("u8_lower", "u8", "-1..", "E2238"),
        ("i8_upper", "i8", "..128", "E2238"),
        ("i8_lower", "i8", "-129..=0", "E2238"),
        ("narrow", "ArbitraryWidthInteger<4>", "..=16", "E2238"),
        ("suffix", "u8", "0..=10u16", "E2202"),
        ("char", "char", "1..=2", "E2202"),
        ("computed", "i32", "0..=limit", "E2202"),
        ("float", "f32", "0.0..=2.0f64", "E2202"),
    ] {
        let src = format!(
            "pub fn classify(x: {ty}, limit: bool) -> bool {{ x match {{ {range} => true, _ => false }} }}"
        );
        let report = check_source(label, &src);
        assert!(
            report.error_count > 0 && report.diagnostics.iter().any(|d| d.contains(code)),
            "{label} expected {code}: {:?}",
            report.diagnostics
        );
    }
}

#[test]
fn issue_0306_range_boundaries_agree_with_scalar_comparisons() {
    let src = r#"
fn signed(x: i8) -> i32 {
    x match { -128..= -1 => 1i32, 0..=127 => 2i32 }
}
fn unsigned(x: u8) -> i32 {
    x match { 0..128 => 3i32, 128..=255 => 4i32 }
}
fn within(x: i32, limit: i32) -> bool {
    x match { 0..=limit => true, _ => false }
}
pub fn main() -> i32 {
    return 1i32 while signed(-128i8) != 1i32 or signed(-1i8) != 1i32;
    return 2i32 while signed(0i8) != 2i32 or signed(127i8) != 2i32;
    return 3i32 while unsigned(0u8) != 3i32 or unsigned(127u8) != 3i32;
    return 4i32 while unsigned(128u8) != 4i32 or unsigned(255u8) != 4i32;
    return 5i32 while not within(7i32, 7i32) or within(8i32, 7i32);
    0i32
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(
            build_and_run_exit_code("range_boundaries", src, opt),
            0,
            "{opt:?}"
        );
    }
}
