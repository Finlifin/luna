//! End-to-end regression suite for:
//! - Issue 0015: closed effect-row canonicalization, type identity, function value transfer,
//!   single-label error coverage, and dual-label generic error native dispatch at `-O0` and `-O2`.
//! - Issue 0019: R1 multi-layer propagation checking, R2 occurrence-counted handler elimination
//!   and function-value transfer parity, and R3 unlimited (>8) nested effect-layer traversal.

mod common;

use common::{TempDir, shared_cache_dir};
use std::fs;
use std::path::PathBuf;
use std::process::Command;

use fcu_iir::{LtoMode, OptimizationLevel};
use luna::fcu_driver::{FcuBuildOptions, build_path_fcu, check_path_fcu};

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

fn check_source(label: &str, src: &str) -> luna::fcu_driver::FcuCheckReport {
    let dir = temp_case_dir(label);
    let path = dir.join("case.fl");
    fs::write(&path, src).expect("write flurry case");
    check_path_fcu(&path, &sysroot_dir(), shared_cache_dir(), 2).expect("run check_path_fcu")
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

// ── Issue 0015 ────────────────────────────────────────────────────────────────

#[test]
fn issue_0015_dual_label_generic_error_dispatch_o0_and_o2() {
    let cases: &[(&str, &str, &str, i32)] = &[
        ("swap_list", "#[alpha, beta] i32", "#[beta, alpha] i32", 22),
        (
            "prefix_vs_list",
            "#alpha #beta i32",
            "#[alpha, beta] i32",
            22,
        ),
        (
            "dup_prefix_vs_list",
            "#alpha #alpha i32",
            "#[alpha, alpha] i32",
            22,
        ),
        (
            "swap_across_dup",
            "#[alpha, beta, alpha] i32",
            "#[beta, alpha, alpha] i32",
            22,
        ),
        ("empty_row_elim", "#[] i32", "i32", 22),
        ("single_vs_list", "#alpha i32", "#[alpha] i32", 22),
        ("neg_dup_vs_single", "#[alpha, alpha] i32", "#alpha i32", 12),
        ("neg_alpha_vs_beta", "#alpha i32", "#beta i32", 12),
        (
            "ctrl_error_swap",
            "![AlphaErr, BetaErr] i32",
            "![BetaErr, AlphaErr] i32",
            22,
        ),
    ];

    for &(label, left_ret, right_ret, expected_exit) in cases {
        let src = format!(
            r#"
effect alpha() -> i32;
effect beta() -> i32;
enum AlphaErr {{ Bad }}
enum BetaErr {{ Missing }}
typealias Left = fn() -> {left_ret};
typealias Right = fn() -> {right_ret};
enum LabelErr
where T: Type
{{
    Hit,
}}
fn make(b: bool) -> ![LabelErr<Left>, LabelErr<Right>] i32 {{
    if b {{ return error LabelErr<Left>.Hit; }}
    error LabelErr<Right>.Hit
}}
fn tag(b: bool) -> i32 {{
    make(b)! {{
        LabelErr<Right>.Hit => 2i32,
        _ => 1i32,
    }}
}}
fn main() -> i32 {{ tag(true) * 10i32 + tag(false) }}
"#
        );

        let report = check_source(&format!("0015_check_{label}"), &src);
        assert_eq!(
            report.error_count,
            0,
            "case `{label}` check failed:\n{}",
            report.diagnostics.join("\n")
        );

        for opt_level in [OptimizationLevel::O0, OptimizationLevel::O2] {
            let code =
                build_and_run_exit_code(&format!("0015_{label}_{opt_level:?}"), &src, opt_level);
            assert_eq!(
                code, expected_exit,
                "case `{label}` at {opt_level:?}: expected exit {expected_exit}, got {code}"
            );
        }
    }
}

#[test]
fn issue_0015_type_eq_transfer_and_single_label_coverage() {
    let cases: &[(&str, &str, &str, bool)] = &[
        (
            "swap_list",
            "#[alpha, beta] i32",
            "#[beta, alpha] i32",
            true,
        ),
        (
            "prefix_vs_list",
            "#alpha #beta i32",
            "#[alpha, beta] i32",
            true,
        ),
        (
            "dup_prefix_vs_list",
            "#alpha #alpha i32",
            "#[alpha, alpha] i32",
            true,
        ),
        (
            "swap_across_dup",
            "#[alpha, beta, alpha] i32",
            "#[beta, alpha, alpha] i32",
            true,
        ),
        ("empty_row_elim", "#[] i32", "i32", true),
        ("single_vs_list", "#alpha i32", "#[alpha] i32", true),
        (
            "neg_dup_vs_single",
            "#[alpha, alpha] i32",
            "#alpha i32",
            false,
        ),
        ("neg_alpha_vs_beta", "#alpha i32", "#beta i32", false),
        (
            "neg_prefix_dup_vs_single",
            "#alpha #alpha i32",
            "#alpha i32",
            false,
        ),
    ];

    for &(label, left_ret, right_ret, expect_same) in cases {
        // 1. Comptime `same(Left, Right)` check (returns 1 if true, 0 if false).
        let eq_src = format!(
            r#"
effect alpha() -> i32;
effect beta() -> i32;
typealias Left = fn() -> {left_ret};
typealias Right = fn() -> {right_ret};
pure comptime fn same(a: Type, b: Type) -> bool = a == b;
const SAME: bool = same(Left, Right);
fn main() -> i32 {{
    if SAME {{ 1i32 }} else {{ 0i32 }}
}}
"#
        );
        let code =
            build_and_run_exit_code(&format!("0015_eq_{label}"), &eq_src, OptimizationLevel::O0);
        assert_eq!(
            code == 1,
            expect_same,
            "comptime `same(Left, Right)` mismatch for `{label}`: expected {expect_same}, got exit {code}"
        );

        // 2. Function value transfer `fn transfer(f: Left) -> Right { f }`.
        let transfer_src = format!(
            r#"
effect alpha() -> i32;
effect beta() -> i32;
typealias Left = fn() -> {left_ret};
typealias Right = fn() -> {right_ret};
fn transfer(f: Left) -> Right {{ f }}
fn main() -> i32 {{ 0i32 }}
"#
        );
        let tr_report = check_source(&format!("0015_transfer_{label}"), &transfer_src);
        if expect_same {
            assert_eq!(
                tr_report.error_count,
                0,
                "transfer `{label}` should pass, got:\n{}",
                tr_report.diagnostics.join("\n")
            );
        } else {
            assert!(
                tr_report.error_count > 0,
                "transfer `{label}` should fail with E2202, but passed!"
            );
            let combined = tr_report.diagnostics.join("\n");
            assert!(
                combined.contains("2202") || combined.contains("type mismatch"),
                "transfer `{label}` expected E2202/type mismatch, got:\n{combined}"
            );
        }

        // 3. Single-label error coverage (`make() -> !LabelErr<Left> i32` handled by `LabelErr<Right>.Hit`).
        if expect_same {
            let single_src = format!(
                r#"
effect alpha() -> i32;
effect beta() -> i32;
typealias Left = fn() -> {left_ret};
typealias Right = fn() -> {right_ret};
enum LabelErr
where T: Type
{{
    Hit,
}}
fn make() -> !LabelErr<Left> i32 {{
    error LabelErr<Left>.Hit
}}
fn main() -> i32 {{
    make()! {{
        LabelErr<Right>.Hit => 2i32,
        _ => 1i32,
    }}
}}
"#
            );
            let code = build_and_run_exit_code(
                &format!("0015_single_{label}"),
                &single_src,
                OptimizationLevel::O0,
            );
            assert_eq!(
                code, 2,
                "single-label coverage `{label}` should hit named arm and return 2, got {code}"
            );
        }
    }
}

#[test]
fn issue_0015_symbolic_effect_params_not_unsafely_reordered() {
    // `State<T>` and `State<i32>` are NOT provably distinct; swapping them MUST NOT make them equal.
    let src = r#"
effect state() -> T where T: Type;
fn transfer(f: fn() -> #[state<T>, state<i32>] i32) -> fn() -> #[state<i32>, state<T>] i32
where T: Type
{
    f
}
fn main() -> i32 { 0i32 }
"#;
    let report = check_source("0015_symbolic_no_swap", src);
    assert!(
        report.error_count > 0,
        "swapping symbolic `#[state<T>, state<i32>]` and `#[state<i32>, state<T>]` must be rejected"
    );
}

// ── Issue 0019 ────────────────────────────────────────────────────────────────

#[test]
fn issue_0019_r1_propagation_checks_all_adjacent_layers() {
    let inputs = [
        ("prefix_ab", "#alpha #beta i32"),
        ("prefix_ba", "#beta #alpha i32"),
        ("list_ab", "#[alpha, beta] i32"),
        ("list_ba", "#[beta, alpha] i32"),
    ];
    let outputs = [
        ("only_alpha", "#alpha i32", false),
        ("only_beta", "#beta i32", false),
        ("both", "#[alpha, beta] i32", true),
        ("neither", "i32", false),
    ];

    for &(in_name, in_ty) in &inputs {
        for &(out_name, out_ty, expect_ok) in &outputs {
            let src = format!(
                r#"
effect alpha() -> i32;
effect beta() -> i32;
fn apply(f: fn() -> {in_ty}) -> {out_ty} {{
    f()#
}}
fn main() -> i32 {{ 0i32 }}
"#
            );
            let report = check_source(&format!("0019_r1_{in_name}_{out_name}"), &src);
            if expect_ok {
                assert_eq!(
                    report.error_count,
                    0,
                    "R1 `{in_name}` -> `{out_name}` should pass, got:\n{}",
                    report.diagnostics.join("\n")
                );
            } else {
                assert!(
                    report.error_count > 0,
                    "R1 `{in_name}` -> `{out_name}` should fail with E2243, but passed!"
                );
                let combined = report.diagnostics.join("\n");
                assert!(
                    combined.contains("2243") || combined.contains("unhandled effect"),
                    "R1 `{in_name}` -> `{out_name}` expected E2243, got:\n{combined}"
                );
            }
        }
    }
}

#[test]
fn issue_0019_r2_single_arm_eliminates_one_layer_and_full_57_case_matrix() {
    // 57-case bounded matrix from Issue 0019 (`5 × 3 × 2 + 3 × 3 × 3 = 57`):
    // Fits(a, b, out_a, handled_a, capacity_b) := a <= out_a + handled_a && b <= capacity_b.
    let inputs: &[(&str, &str, usize, usize)] = &[
        ("a1", "#alpha i32", 1, 0),
        ("a2_prefix", "#alpha #alpha i32", 2, 0),
        ("a2_list", "#[alpha, alpha] i32", 2, 0),
        ("a3_prefix", "#alpha #alpha #alpha i32", 3, 0),
        ("a3_list", "#[alpha, alpha, alpha] i32", 3, 0),
        ("aba_list", "#[alpha, beta, alpha] i32", 2, 1),
        ("ab_prefix", "#alpha #beta i32", 1, 1),
        ("ab_list", "#[alpha, beta] i32", 1, 1),
    ];
    let outputs: &[(&str, &str, usize)] = &[
        ("out0", "i32", 0),
        ("out1", "#alpha i32", 1),
        ("out2", "#[alpha, alpha] i32", 2),
    ];

    let mut total_cases = 0usize;
    let mut valid_cases = 0usize;
    let mut invalid_cases = 0usize;

    for &(in_name, in_ty, a_layers, b_layers) in inputs {
        for &(out_name, out_ty, out_a) in outputs {
            let modes: &[(&str, &str, usize, usize)] = if b_layers == 0 {
                &[
                    ("fwd", "f()#", 0, 0),
                    ("handle_a", "f()# { alpha() => 7i32, }", 1, 0),
                ]
            } else {
                &[
                    ("fwd", "f()#", 0, 0),
                    ("handle_a", "f()# { alpha() => 7i32, }", 1, 0),
                    (
                        "handle_ab",
                        "f()# { alpha() => 7i32, beta() => 8i32, }",
                        1,
                        1,
                    ),
                ]
            };

            for &(mode_name, body_expr, handled_a, capacity_b) in modes {
                total_cases += 1;
                let fits = a_layers <= out_a + handled_a && b_layers <= capacity_b;
                if fits {
                    valid_cases += 1;
                } else {
                    invalid_cases += 1;
                }
                let src = format!(
                    r#"
effect alpha() -> i32;
effect beta() -> i32;
fn apply(f: fn() -> {in_ty}) -> {out_ty} {{
    {body_expr}
}}
fn main() -> i32 {{ 0i32 }}
"#
                );
                let report =
                    check_source(&format!("0019_r2_{in_name}_{out_name}_{mode_name}"), &src);
                if fits {
                    assert_eq!(
                        report.error_count,
                        0,
                        "R2 valid case `{in_name}` / `{out_name}` / `{mode_name}` should pass, got:\n{}",
                        report.diagnostics.join("\n")
                    );
                } else {
                    assert!(
                        report.error_count > 0,
                        "R2 invalid case `{in_name}` / `{out_name}` / `{mode_name}` must fail with E2243, but passed!"
                    );
                    let combined = report.diagnostics.join("\n");
                    assert!(
                        combined.contains("2243") || combined.contains("unhandled effect"),
                        "R2 invalid case `{in_name}` / `{out_name}` / `{mode_name}` expected E2243, got:\n{combined}"
                    );
                }
            }
        }
    }
    assert_eq!(total_cases, 57);
    assert_eq!(valid_cases, 21);
    assert_eq!(invalid_cases, 36);

    // Nested handlers eliminating one layer each must succeed cleanly.
    let nested_ok = r#"
effect alpha() -> i32;
fn apply(f: fn() -> #alpha #alpha i32) -> i32 {
    (f()# { alpha() => 7i32, })# { alpha() => 8i32, }
}
fn main() -> i32 { 0i32 }
"#;
    let nested_report = check_source("0019_r2_nested_handlers_ok", nested_ok);
    assert_eq!(
        nested_report.error_count,
        0,
        "nested handlers eliminating two layers should pass, got:\n{}",
        nested_report.diagnostics.join("\n")
    );
}

#[test]
fn issue_0019_r3_deep_effect_layers_beyond_eight_allowed_and_handled() {
    // 24-case matrix: 7, 8, 9, 10 operations × {list, forward prefix, reverse prefix} × {first, last}.
    for count in [7usize, 8, 9, 10] {
        let mut decls = String::new();
        for i in 1..=count {
            decls.push_str(&format!("effect a{i}() -> i32;\n"));
        }
        let list_row = format!(
            "#[{}] i32",
            (1..=count)
                .map(|i| format!("a{i}"))
                .collect::<Vec<_>>()
                .join(", ")
        );
        let fwd_prefix_row = format!(
            "{} i32",
            (1..=count)
                .map(|i| format!("#a{i}"))
                .collect::<Vec<_>>()
                .join(" ")
        );
        let rev_prefix_row = format!(
            "{} i32",
            (1..=count)
                .rev()
                .map(|i| format!("#a{i}"))
                .collect::<Vec<_>>()
                .join(" ")
        );

        for (form_name, row_ty) in [
            ("list", list_row.as_str()),
            ("fwd", fwd_prefix_row.as_str()),
            ("rev", rev_prefix_row.as_str()),
        ] {
            for target_idx in [1usize, count] {
                let src = format!(
                    r#"
{decls}
fn request() -> {row_ty} {{ a{target_idx}()# }}
fn main() -> i32 {{ 0i32 }}
"#
                );
                let report = check_source(
                    &format!("0019_r3_{count}_{form_name}_req{target_idx}"),
                    &src,
                );
                assert_eq!(
                    report.error_count,
                    0,
                    "R3 `{count}` `{form_name}` requesting `a{target_idx}` should pass, got:\n{}",
                    report.diagnostics.join("\n")
                );
            }
        }
    }

    // Handler input collection on 10 nested prefix layers: handling `a10` leaves `a1..a9`
    // (accepted when output declares `a1..a9`, rejected when output omits `a9`).
    let mut decls10 = String::new();
    for i in 1..=10 {
        decls10.push_str(&format!("effect a{i}() -> i32;\n"));
    }
    let row10 = (1..=10)
        .map(|i| format!("#a{i}"))
        .collect::<Vec<_>>()
        .join(" ");
    let row9 = (1..=9)
        .map(|i| format!("#a{i}"))
        .collect::<Vec<_>>()
        .join(" ");
    let row8 = (1..=8)
        .map(|i| format!("#a{i}"))
        .collect::<Vec<_>>()
        .join(" ");

    let handle_10_ok = format!(
        r#"
{decls10}
fn handle_deep(f: fn() -> {row10} i32) -> {row9} i32 {{
    f()# {{ a10() => 10i32, }}
}}
fn main() -> i32 {{ 0i32 }}
"#
    );
    let r_ok = check_source("0019_r3_handle_10_ok", &handle_10_ok);
    assert_eq!(
        r_ok.error_count,
        0,
        "R3 handler on 10 layers leaving 9 should pass, got:\n{}",
        r_ok.diagnostics.join("\n")
    );

    let handle_10_missing_a9 = format!(
        r#"
{decls10}
fn handle_deep(f: fn() -> {row10} i32) -> {row8} i32 {{
    f()# {{ a10() => 10i32, }}
}}
fn main() -> i32 {{ 0i32 }}
"#
    );
    let r_err = check_source("0019_r3_handle_10_missing_a9", &handle_10_missing_a9);
    assert!(
        r_err.error_count > 0,
        "R3 handler on 10 layers omitting `a9` from output must fail with E2243"
    );
}

#[test]
fn issue_0327_handler_fallthrough_requires_a_result() {
    let src = r#"
effect ask() -> i32;
effect pause(catch k: builtin.Continuation);
fn run() -> #pause i32 { pause()#; 7i32 }

pub fn direct() -> i32 {
    ask()# { ask() => {} }
}
pub fn capture() -> i32 {
    run()# { pause(_) => {} }
}
pub fn partial(flag: bool) -> i32 {
    ask()# { ask() => { if flag { resume 1i32; } } }
}
"#;
    let report = check_source("void_arms", src);
    let diagnostics = report.diagnostics.join("\n");
    assert_eq!(report.error_count, 3, "{diagnostics}");
    assert_eq!(
        diagnostics
            .matches("[E2202] Error: type mismatch: expected `i32`, found `void`")
            .count(),
        3,
        "{diagnostics}"
    );
}

#[test]
fn issue_0327_handler_exits_and_void_operations() {
    let src = r#"
effect ask() -> i32;
effect tick();
effect pause(catch k: builtin.Continuation);
fn run() -> #pause i32 { pause()#; 7i32 }

pub fn direct(flag: bool) -> i32 {
    ask()# {
        ask() => {
            if flag { resume 1i32; } else { resume 2i32; }
        },
    }
}
pub fn capture() -> i32 {
    run()# { pause(_k) => { resume; } }
}
pub fn deliver() -> i32 {
    run()# { pause(_) => 9i32 }
}
pub fn empty() {
    tick()# { tick() => {} }
}

fn main() -> i32 {
    empty();
    return 1i32 while direct(true) != 1i32 or direct(false) != 2i32;
    return 2i32 while capture() != 7i32;
    return 3i32 while deliver() != 9i32;
    0i32
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(
            build_and_run_exit_code("handler_exits", src, opt),
            0,
            "{opt:?}"
        );
    }
}

#[test]
fn issue_0308_indirect_error_result_preserves_direct_evidence() {
    let src = r#"
enum ReadErr { Empty, }
effect enum Offset { amount() -> i32, }

trait Reader {
    fn read(*self) -> !ReadErr #Offset i32;
}
struct Input { value: i32, }
impl Reader for Input {
    fn read(*self) -> !ReadErr #Offset i32 {
        return self.*.value + Offset.amount();
    }
}

^attrs.compilation.inline_never
fn read_dynamic(input: *dyn Reader) -> !ReadErr #Offset i32 {
    return input.read();
}

^attrs.compilation.inline_never
fn adjust(x: i32) -> !ReadErr #Offset i32 {
    if x < 0 { return error ReadErr.Empty; }
    return x + Offset.amount();
}

^attrs.compilation.inline_never
fn apply(f: fn(i32) -> !ReadErr #Offset i32, x: i32) -> !ReadErr #Offset i32 {
    return f(x);
}

fn main() -> i32 {
    let f: fn(i32) -> !ReadErr #Offset i32 = adjust;
    let value = (apply(f, 12)! { ReadErr.Empty => 0, })# { Offset.amount() => 25, };
    let fallback = (apply(f, -1)! { ReadErr.Empty => 5, })# { Offset.amount() => 90, };
    let input = Input { value: 12 };
    let reader: *dyn Reader = input.ref.dyn(Reader);
    let dynamic = (read_dynamic(reader)! { ReadErr.Empty => 0, })# { Offset.amount() => 25, };
    if dynamic != value { return 1; }
    return value + fallback;
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(
            build_and_run_exit_code("indirect_error_evidence", src, opt),
            42
        );
    }
}

#[test]
fn issue_0318_dyn_error_result_preserves_capture_context() {
    let src = r#"
enum StepErr { Empty, }
effect enum Adjust { change(x: i32, catch k: Continuation) -> i32, }
trait Step {
    fn step(*self, x: i32) -> !StepErr #Adjust i32;
}
struct Counter { base: i32, }
impl Step for Counter {
    fn step(*self, x: i32) -> !StepErr #Adjust i32 {
        if x < 0 { return error StepErr.Empty; }
        let changed = Adjust.change(x + self.*.base);
        return changed + 2;
    }
}
^attrs.compilation.inline_never
fn advance(s: *dyn Step, x: i32) -> !StepErr #Adjust i32 {
    return s.step(x);
}
fn main() -> i32 {
    let counter = Counter { base: 9 };
    let s: *dyn Step = counter.ref.dyn(Step);
    return (advance(s, 7)! { StepErr.Empty => 0, })# {
        Adjust.change(v, k) => resume (v + 24),
    };
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(build_and_run_exit_code("dyn_error_context", src, opt), 42);
    }
}

#[test]
fn issue_0310_nested_continuation_retains_outer_handler() {
    let src = r#"
use builtin.Continuation;

struct Inner where U { value: U, }
struct Outer where T { nested: Inner<T>, }

effect enum Pause { pause(catch k: Continuation) -> i32, }
effect enum Bonus { amount() -> i32, }

fn compute() -> #[Pause, Bonus] i32 {
    let resumed = Pause.pause();
    return resumed + Bonus.amount();
}

^attrs.compilation.inline_never
fn continue_with(w: Outer<Continuation>) -> i32 {
    let k = w.nested.value;
    var input: i32 = 17;
    var output: i32 = 0;
    let _ = unsafe {
        k.resume_raw(builtin.mem.ptr_addr(input.ref), builtin.mem.ptr_addr(output.ref))
    };
    output
}

fn main() -> i32 {
    (compute()# {
        Pause.pause(k) => continue_with(Outer<Continuation> {
            nested: Inner<Continuation> { value: k },
        }),
    })# {
        Bonus.amount() => 25,
    }
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(build_and_run_exit_code("nested_continuation", src, opt), 42);
    }
}

#[test]
fn parametric_effect_join_shares_one_layer_after_instantiation() {
    let src = r#"
effect ask() -> T where T: Type;

fn both(f: fn() -> #[ask<T>] i32, g: fn() -> #[ask<U>] i32) -> #[ask<T>, ask<U>] i32
where T: Type, U: Type
{
    let a = f()#;
    let b = g()#;
    a + b
}
fn together(f: fn() -> #[ask<i32>] i32) -> #[ask<i32>] i32 {
    both<i32, i32>(f, f)#
}
fn main() -> i32 { 0i32 }
"#;
    let report = check_source("parametric_join_same", src);
    assert_eq!(report.error_count, 0, "{}", report.diagnostics.join("\n"));
    let distinct = src
        .replace(
            "together(f: fn() -> #[ask<i32>] i32)",
            "together(f: fn() -> #[ask<i32>] i32, g: fn() -> #[ask<u32>] i32)",
        )
        .replace("both<i32, i32>(f, f)", "both<i32, u32>(f, g)");
    let supplied = distinct.replace(") -> #[ask<i32>] i32 {", ") -> #[ask<i32>, ask<u32>] i32 {");
    let report = check_source("parametric_join_both", &supplied);
    assert_eq!(report.error_count, 0, "{}", report.diagnostics.join("\n"));
    let report = check_source("parametric_join_distinct", &distinct);
    assert!(
        report.error_count > 0 && report.diagnostics.join("\n").contains("ask"),
        "missing the distinct ask<u32> capability should fail: {:?}",
        report.diagnostics
    );
}

#[test]
fn issue_0309_context_entries_require_direct_calls() {
    for (label, binding) in [
        (
            "swap",
            "let f: unsafe fn(usize) -> usize = builtin.ev_swap_ancestor;",
        ),
        ("capture", "let f = builtin.ev_capture_slice;"),
    ] {
        let report = check_source(label, &format!("fn main() -> i32 {{ {binding} 0i32 }}"));
        let diagnostics = report.diagnostics.join("\n");
        assert!(
            report.error_count > 0
                && diagnostics.contains("E2268")
                && diagnostics.contains("execution context"),
            "{label} must diagnose the missing execution context, got {diagnostics:?}"
        );
    }
}

#[test]
fn issue_0309_direct_context_and_ordinary_function_pointer() {
    let src = r#"
unsafe fn identity(x: usize) -> usize { x }
^attrs.compilation.inline_never
unsafe fn apply(f: unsafe fn(usize) -> usize, x: usize) -> usize { f(x) }
fn main() -> i32 {
    var cont = 1usize;
    var head = 1usize;
    unsafe { builtin.ev_capture_slice(cont.ref, head.ref) }
    let previous = unsafe { builtin.ev_swap_ancestor(0usize) };
    if cont != 0usize or head != 0usize or previous != 0usize { return 1i32; }
    unsafe { apply(identity, 42usize).as(i32) }
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(build_and_run_exit_code("direct_ctx", src, opt), 42);
    }
}

#[test]
fn continuation_reach_distinguishes_siblings_from_enclosing_frames() {
    let prelude = r#"
effect pause(catch k: builtin.Continuation);
effect amount() -> u32;

fn emit() -> #[pause, amount] ?builtin.Continuation {
    pause()#;
    let _ = amount()#;
    null
}

fn nested() -> #amount ?builtin.Continuation {
    emit()# { pause(k) => k, }
}

pub fn main() -> i32 { let _ = escape(); 0i32 }
"#;
    for (label, computation, should_escape) in [
        (
            "sibling_inline",
            "do { pause()#; let _ = amount()#; null }# { pause(k) => k, amount() => 42u32, }",
            true,
        ),
        (
            "sibling_call",
            "emit()# { pause(k) => k, amount() => 42u32, }",
            true,
        ),
        (
            "outer_inline",
            "(emit()# { pause(k) => k, })# { amount() => 42u32, }",
            false,
        ),
        ("outer_call", "nested()# { amount() => 42u32, }", false),
    ] {
        let src = format!("{prelude}fn escape() -> ?builtin.Continuation {{ {computation} }}");
        let report = check_source(label, &src);
        let diagnostics = report.diagnostics.join("\n");
        if should_escape {
            assert_eq!(report.error_count, 0, "{label}\n{diagnostics}");
        } else {
            assert!(diagnostics.contains("E7306"), "{label}\n{diagnostics}");
        }
    }
}

#[test]
fn continuation_reach_retains_the_installed_stack_pool() {
    let prelude = r#"
use std.prelude.*;
use std.runtime.BoundedStackPool;

effect pause(catch k: builtin.Continuation);

fn save() -> ?builtin.Continuation {
    do { pause()#; null }# { pause(k) => k, }
}

fn relay() -> ?builtin.Continuation { save() }
fn pass(k: ?builtin.Continuation) -> ?builtin.Continuation { k }
fn save_in(pool: *BoundedStackPool<65536usize>) -> ?builtin.Continuation {
    save().use(pool)
}

pub fn main() -> i32 { let _ = escape(); 0i32 }
"#;
    let pool = "unsafe { BoundedStackPool<65536usize>.new(4usize) }! { _ => abort() }";
    for (label, computation, should_escape) in [
        (
            "pool_inline",
            "(do { pause()#; null }# { pause(k) => k, }).use(local.ref)",
            false,
        ),
        ("pool_call", "relay().use(local.ref)", false),
        ("pool_by_value", "save().use(local)", false),
        ("pool_parameter", "save_in(local.ref)", false),
        (
            "pool_indirect",
            "do { let call = save; call().use(local.ref) }",
            false,
        ),
        (
            "pool_forwarded",
            "do { let k = save(); pass(k).use(local.ref) }",
            true,
        ),
        (
            "pool_shadowed",
            "(relay().use(local.ref)).use(outer.ref)",
            false,
        ),
        (
            "pool_shadowing",
            "(relay().use(outer.ref)).use(local.ref)",
            true,
        ),
    ] {
        let src = format!(
            r#"{prelude}
fn escape() -> ?builtin.Continuation {{
    var outer = {pool};
    let saved = do {{
        var local = {pool};
        {computation}
    }};
    let _ = saved;
    null
}}"#
        );
        let report = check_source(label, &src);
        let diagnostics = report.diagnostics.join("\n");
        if should_escape {
            assert_eq!(report.error_count, 0, "{label}\n{diagnostics}");
        } else {
            assert!(diagnostics.contains("E7302"), "{label}\n{diagnostics}");
        }
    }
}

#[test]
fn continuation_reach_preserves_pool_on_dynamic_dispatch() {
    let src = r#"
use std.prelude.*;
use std.runtime.BoundedStackPool;

trait Factory {
    fn save(*self) -> ?builtin.Continuation;
}

fn escape(factory: *dyn Factory) -> ?builtin.Continuation {
    var pool = unsafe { BoundedStackPool<65536usize>.new(4usize) }! { _ => abort() };
    factory.save().use(pool.ref)
}

pub fn main() -> i32 { 0i32 }
"#;
    let report = check_source("dyn_pool", src);
    let diagnostics = report.diagnostics.join("\n");
    assert!(
        diagnostics.contains("E7306") && diagnostics.contains("local `pool`"),
        "{diagnostics}"
    );
}

#[test]
fn opaque_continuation_results_keep_the_owner_and_local_store_distinct() {
    let src = r#"
use std.prelude.*;
use std.runtime.StackPool;
effect pause(catch k: builtin.Continuation);
enum Step { done, paused(builtin.Continuation), }
pub fn start(pool: *P, entry: %c fn() -> #pause Step) -> &pool &entry Step
where P: Type, requires P :- StackPool, c: Type.vars.Closure
{
    (entry()# { pause(k) => Step.paused(k), }).use(pool)
}
pub fn main() -> i32 { 0i32 }
"#;
    let report = check_source("opaque_entry", src);
    assert_eq!(report.error_count, 0, "{}", report.diagnostics.join("\n"));
    let src = r#"
effect pause(catch k: builtin.Continuation);
enum Step { done, paused(builtin.Continuation), }
pub fn empty() -> Step { Step.done }
fn worker() -> #pause Step { pause()#; empty() }
fn start() -> Step { worker()# { pause(k) => Step.paused(k), } }
pub fn main() -> i32 { let _ = start(); 0i32 }
"#;
    let report = check_source("opaque_wrapper", src);
    assert_eq!(report.error_count, 0, "{}", report.diagnostics.join("\n"));
    let src = r#"
use std.prelude.*;
struct Queue { waiters: Vec<builtin.Continuation>, ptr: ?*i32, }
impl Queue {
    pub fn init() -> Queue { Queue { waiters: Vec<builtin.Continuation>.new(), ptr: null } }
    pub fn put(*self, p: *i32)
    where outcomes modify(self) and connect(p, self)
    {
        self.ptr.* = p;
    }
}
pub fn main() -> i32 {
    var x = 3i32;
    var q = Queue.init();
    q.put(x.ref);
    0i32
}
"#;
    let report = check_source("opaque_connect", src);
    assert_eq!(report.error_count, 0, "{}", report.diagnostics.join("\n"));
    let outlives = src
        .replace("pub fn main() -> i32 {", "fn escape() -> Queue {")
        .replace("    0i32", "    q");
    let report = check_source("opaque_connect_escapes", &outlives);
    let diagnostics = report.diagnostics.join("\n");
    assert!(
        diagnostics.contains("E7306") && diagnostics.contains("local `x`"),
        "{diagnostics}"
    );
}

#[test]
fn effect_catch_preserves_ordinary_continuation_payloads() {
    let src = r#"
effect receive(catch k: Continuation, value: i32) -> i32;
effect relay(x: i32, catch k: Continuation, prior: Continuation) -> i32;
effect retire(x: i32, prior: Continuation) -> i32;

fn ask() -> #receive i32 { receive(40i32)# }
fn send(n: i32, outer: Continuation) -> #relay i32 { relay(n, outer)# + 1i32 }
fn finish(n: i32, outer: Continuation) -> #retire i32 { retire(n, outer)# }

fn main() -> i32 {
    ask()# {
        receive(outer, x) => send(x, outer)# {
            relay(n, inner, previous) => {
                let value = finish(n, previous)# {
                    retire(y, prior) => y + 1i32,
                }
                resume value
            },
        },
    }
}
"#;
    for opt in [OptimizationLevel::O0, OptimizationLevel::O2] {
        assert_eq!(
            build_and_run_exit_code("effect_catch_payload", src, opt),
            42
        );
    }
}

#[test]
fn effect_request_excludes_only_the_control_slot() {
    for (case, src, message) in [
        (
            "duplicate",
            "effect bad(catch a: Continuation, n: i32, catch b: Continuation);",
            "only one",
        ),
        (
            "missing",
            "effect op(catch k: Continuation, n: i32); fn bad() -> #op void { op()# }",
            "argument",
        ),
        (
            "extra",
            "effect op(n: i32, catch k: Continuation); fn bad(k: Continuation) -> #op void { op(1i32, k)# }",
            "argument",
        ),
        (
            "wrong_payload_type",
            "effect op(catch k: Continuation, n: i32); fn bad(k: Continuation) -> #op void { op(k)# }",
            "parameter `n` of `op` expects `i32`",
        ),
        (
            "payload",
            "effect op(n: i32, previous: Continuation); fn bad() -> #op void { op(1i32)# }",
            "argument",
        ),
    ] {
        let report = check_source(case, &format!("{src}\nfn main() -> i32 {{ 0i32 }}"));
        assert!(
            report.error_count > 0 && report.diagnostics.join("\n").contains(message),
            "{case}: {:?}",
            report.diagnostics,
        );
    }
}

#[test]
fn mounted_effect_retains_its_control_slot() {
    let dir = temp_case_dir("mounted_effect_catch");
    let lib = dir.join("signals");
    let app = dir.join("app");
    fs::create_dir_all(lib.join("src")).unwrap();
    fs::create_dir_all(app.join("src")).unwrap();
    fs::write(
        lib.join("package.fl"),
        r#"pub const PACKAGE = {
    namespace: "test.effect",
    name: "signals",
    version: "0.1.0",
    entry: "src/lib.fl",
}
"#,
    )
    .unwrap();
    fs::write(
        lib.join("src/lib.fl"),
        "pub effect ask(catch k: Continuation, x: i32) -> i32;",
    )
    .unwrap();
    fs::write(
        app.join("package.fl"),
        r#"pub const PACKAGE = {
    namespace: "test.effect",
    name: "app",
    version: "0.1.0",
    entry: "src/main.fl",
    dependencies: {
        signals: { namespace: "test.effect", version: ">=0.1.0", path: "../signals" },
    },
}
"#,
    )
    .unwrap();
    let main = app.join("src/main.fl");
    fs::write(
        &main,
        r#"
use signals.ask;
fn query() -> #ask i32 { ask(41i32)# }
pub fn main() -> i32 { query()# { ask(k, x) => resume x + 1i32, } }
"#,
    )
    .unwrap();
    let cache = dir.join("cache");
    for warm in [false, true] {
        let report = check_path_fcu(&main, &sysroot_dir(), &cache, 2).unwrap();
        assert_eq!(report.error_count, 0, "{:?}", report.diagnostics);
        if warm {
            assert!(
                report
                    .mounted_flimg_packages
                    .iter()
                    .any(|name| name == "signals"),
                "{:?}",
                report.mounted_flimg_packages
            );
        }
    }
}
