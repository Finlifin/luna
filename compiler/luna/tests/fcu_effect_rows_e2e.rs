//! End-to-end regression suite for:
//! - Issue 0015: closed effect-row canonicalization, type identity, function value transfer,
//!   single-label error coverage, and dual-label generic error native dispatch at `-O0` and `-O2`.
//! - Issue 0019: R1 multi-layer propagation checking, R2 occurrence-counted handler elimination
//!   and function-value transfer parity, and R3 unlimited (>8) nested effect-layer traversal.

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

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

fn shared_cache_dir() -> &'static PathBuf {
    static CACHE: OnceLock<PathBuf> = OnceLock::new();
    CACHE.get_or_init(|| {
        let cache =
            std::env::temp_dir().join(format!("luna_fcu_effect_rows_cache_{}", std::process::id()));
        let _ = fs::remove_dir_all(&cache);
        fs::create_dir_all(&cache).expect("create shared cache dir");
        cache
    })
}

fn temp_case_dir(name: &str) -> PathBuf {
    static NEXT_ID: AtomicU64 = AtomicU64::new(0);
    let n = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "luna_fcu_effect_rows_case_{}_{}_{}",
        std::process::id(),
        n,
        name
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create case dir");
    dir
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
