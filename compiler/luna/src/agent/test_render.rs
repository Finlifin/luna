//! Modern human- and agent-friendly `luna test` rendering across
//! `text`, `concise`, `json`, and `jsonl` formats.

use std::fmt::Write as _;

use anar::json::JsonValue;

use crate::fcu_driver::{FcuTestCaseResult, FcuTestReport};

use super::format::{OutputFormat, OutputOptions, format_duration_ms, round_ms};

const ANSI_GREEN: &str = "\x1b[32m";

const ANSI_RED: &str = "\x1b[31m";

const ANSI_DIM: &str = "\x1b[2m";

const ANSI_BOLD: &str = "\x1b[1m";

const ANSI_RESET: &str = "\x1b[0m";

/// Render an [`FcuTestReport`] according to `opts.format` (`text`, `concise`, `json`, `jsonl`).
pub fn render_test_report(report: &FcuTestReport, list_only: bool, opts: &OutputOptions) -> String {
    match opts.format {
        OutputFormat::Text => render_test_report_text(report, list_only, opts),
        OutputFormat::Concise => render_test_report_concise(report, list_only),
        OutputFormat::Json => {
            let mut s = test_report_to_json(report, list_only).to_json_string();
            s.push('\n');
            s
        }
        OutputFormat::Jsonl => render_test_report_jsonl(report, list_only),
    }
}

/// Convert an [`FcuTestReport`] into a complete [`anar::json::JsonValue`] object.
pub fn test_report_to_json(report: &FcuTestReport, list_only: bool) -> JsonValue {
    let kind = if list_only {
        "test_inventory"
    } else {
        "test_results"
    };
    let duration_ms = effective_duration_ms(report, list_only);

    JsonValue::object([
        ("schema_version", JsonValue::from(1u32)),
        ("kind", JsonValue::from(kind)),
        ("package", JsonValue::from(report.primary_package.as_str())),
        ("ok", JsonValue::from(report.failed_tests == 0)),
        ("total", JsonValue::from(report.total_tests)),
        ("passed", JsonValue::from(report.passed_tests)),
        ("failed", JsonValue::from(report.failed_tests)),
        ("filtered_out", JsonValue::from(report.filtered_out)),
        ("duration_ms", JsonValue::Float(round_ms(duration_ms))),
        (
            "cases",
            JsonValue::array(report.cases.iter().map(|c| test_case_to_json(c, list_only))),
        ),
    ])
}

/// Format a single package status line for workspace `luna test --workspace`.
pub fn render_workspace_package_line(
    pkg_name: &str,
    version: &str,
    report: &FcuTestReport,
    use_ansi: bool,
) -> String {
    let ok = report.failed_tests == 0;
    let status = style_status(ok, use_ansi);
    let dur = style_dim(
        &format!(
            "({})",
            format_duration_ms(effective_duration_ms(report, false))
        ),
        use_ansi,
    );
    format!(
        "Testing {pkg_name} v{version} ... {status} ({} passed, {} failed, {} filtered) {dur}",
        report.passed_tests, report.failed_tests, report.filtered_out
    )
}

/// Format a single package error line when a workspace package fails to build/run tests.
pub fn render_workspace_package_error_line(
    pkg_name: &str,
    version: &str,
    use_ansi: bool,
) -> String {
    let status = style_status(false, use_ansi);
    format!("Testing {pkg_name} v{version} ... {status} (error)")
}

/// Format the aggregate summary line for workspace `luna test --workspace`.
pub fn render_workspace_summary(
    passed_pkgs: usize,
    total_pkgs: usize,
    passed_tests: usize,
    failed_tests: usize,
    filtered_out: usize,
    elapsed_ms: f64,
    use_ansi: bool,
) -> String {
    let ok = passed_pkgs == total_pkgs && failed_tests == 0;
    let status = style_status(ok, use_ansi);
    let pkg_word = if total_pkgs == 1 {
        "package"
    } else {
        "packages"
    };
    format!(
        "workspace test result: {status}. {passed_pkgs}/{total_pkgs} {pkg_word} passed; {passed_tests} passed; {failed_tests} failed; {filtered_out} filtered out; finished in {}",
        format_duration_ms(elapsed_ms)
    )
}

/// Build a structured JSON summary for workspace test runs.
pub fn workspace_summary_to_json(
    passed_pkgs: usize,
    total_pkgs: usize,
    passed_tests: usize,
    failed_tests: usize,
    filtered_out: usize,
    elapsed_ms: f64,
    packages: Vec<JsonValue>,
) -> JsonValue {
    let ok = passed_pkgs == total_pkgs && failed_tests == 0;
    JsonValue::object([
        ("schema_version", JsonValue::from(1u32)),
        ("kind", JsonValue::from("workspace_test_results")),
        ("ok", JsonValue::from(ok)),
        ("passed_packages", JsonValue::from(passed_pkgs)),
        ("total_packages", JsonValue::from(total_pkgs)),
        ("passed", JsonValue::from(passed_tests)),
        ("failed", JsonValue::from(failed_tests)),
        ("filtered_out", JsonValue::from(filtered_out)),
        ("duration_ms", JsonValue::Float(round_ms(elapsed_ms))),
        ("packages", JsonValue::Array(packages)),
    ])
}

fn render_test_report_text(
    report: &FcuTestReport,
    list_only: bool,
    opts: &OutputOptions,
) -> String {
    let use_ansi = opts.use_ansi_stdout();
    let mut out = String::new();

    if list_only {
        write_inventory_text(&mut out, report);
        return out;
    }

    let test_word = plural(report.total_tests, "test", "tests");
    if report.filtered_out > 0 {
        let _ = writeln!(
            out,
            "running {} {test_word} ({} filtered out)",
            report.total_tests, report.filtered_out
        );
    } else {
        let _ = writeln!(out, "running {} {test_word}", report.total_tests);
    }

    if !opts.quiet {
        for case in &report.cases {
            let status = style_status(case.passed, use_ansi);
            let timing = style_dim(
                &format!("({})", format_duration_ms(case.duration_ms)),
                use_ansi,
            );
            let _ = writeln!(out, "test {} ... {status} {timing}", case.name);
        }
    }

    let failed_cases: Vec<&FcuTestCaseResult> = report.cases.iter().filter(|c| !c.passed).collect();
    if !failed_cases.is_empty() {
        out.push('\n');
        if use_ansi {
            let _ = writeln!(out, "{ANSI_BOLD}failures:{ANSI_RESET}");
        } else {
            out.push_str("failures:\n");
        }
        for case in failed_cases {
            out.push('\n');
            write_failure_detail(&mut out, case, false);
        }
    }

    out.push('\n');
    write_result_footer(&mut out, report, use_ansi);
    out
}

fn render_test_report_concise(report: &FcuTestReport, list_only: bool) -> String {
    let mut out = String::new();
    if list_only {
        write_inventory_text(&mut out, report);
        return out;
    }

    let failed_cases: Vec<&FcuTestCaseResult> = report.cases.iter().filter(|c| !c.passed).collect();
    if !failed_cases.is_empty() {
        for case in failed_cases {
            write_failure_detail(&mut out, case, true);
        }
        out.push('\n');
    }

    write_result_footer(&mut out, report, false);
    out
}

fn render_test_report_jsonl(report: &FcuTestReport, list_only: bool) -> String {
    let mut out = String::new();
    let duration_ms = effective_duration_ms(report, list_only);

    let start = JsonValue::object([
        ("kind", JsonValue::from("suite_start")),
        ("package", JsonValue::from(report.primary_package.as_str())),
        ("list_only", JsonValue::from(list_only)),
        ("total", JsonValue::from(report.total_tests)),
        ("filtered_out", JsonValue::from(report.filtered_out)),
    ]);
    out.push_str(&start.to_json_string());
    out.push('\n');

    for case in &report.cases {
        let mut entries = vec![("kind".to_string(), JsonValue::from("case"))];
        if let JsonValue::Object(fields) = test_case_to_json(case, list_only) {
            entries.extend(fields);
        }
        out.push_str(&JsonValue::Object(entries).to_json_string());
        out.push('\n');
    }

    let end = JsonValue::object([
        ("kind", JsonValue::from("suite_end")),
        ("package", JsonValue::from(report.primary_package.as_str())),
        ("list_only", JsonValue::from(list_only)),
        ("ok", JsonValue::from(report.failed_tests == 0)),
        ("total", JsonValue::from(report.total_tests)),
        ("passed", JsonValue::from(report.passed_tests)),
        ("failed", JsonValue::from(report.failed_tests)),
        ("filtered_out", JsonValue::from(report.filtered_out)),
        ("duration_ms", JsonValue::Float(round_ms(duration_ms))),
    ]);
    out.push_str(&end.to_json_string());
    out.push('\n');
    out
}

fn write_inventory_text(out: &mut String, report: &FcuTestReport) {
    if report.cases.is_empty() {
        if report.filtered_out > 0 {
            let _ = writeln!(
                out,
                "No tests found ({} filtered out).",
                report.filtered_out
            );
        } else {
            out.push_str("No tests found.\n");
        }
        return;
    }

    let count = report.cases.len();
    let test_word = plural(count, "test", "tests");
    if report.filtered_out > 0 {
        let _ = writeln!(
            out,
            "Discovered {count} {test_word} ({} filtered out):",
            report.filtered_out
        );
    } else {
        let _ = writeln!(out, "Discovered {count} {test_word}:");
    }
    for case in &report.cases {
        let _ = writeln!(out, "  {}", case.name);
    }
}

fn write_failure_detail(out: &mut String, case: &FcuTestCaseResult, trim_outer: bool) {
    let _ = writeln!(out, "---- {} ----", case.name);
    if case.exit_code != Some(0) {
        match case.exit_code {
            Some(code) => {
                let _ = writeln!(out, "exit code: {code}");
            }
            None => {
                out.push_str("exit code: unavailable (signal or execution failure)\n");
            }
        }
    }
    let stdout_trimmed = case.stdout.trim();
    if !stdout_trimmed.is_empty() {
        out.push_str("stdout:\n");
        let body = if trim_outer {
            stdout_trimmed
        } else {
            case.stdout.trim_end()
        };
        for line in body.lines() {
            let _ = writeln!(out, "  {line}");
        }
    }
    let stderr_trimmed = case.stderr.trim();
    if !stderr_trimmed.is_empty() {
        out.push_str("stderr:\n");
        let body = if trim_outer {
            stderr_trimmed
        } else {
            case.stderr.trim_end()
        };
        for line in body.lines() {
            let _ = writeln!(out, "  {line}");
        }
    }
}

fn write_result_footer(out: &mut String, report: &FcuTestReport, use_ansi: bool) {
    let ok = report.failed_tests == 0;
    let status = style_status(ok, use_ansi);
    let dur = format_duration_ms(effective_duration_ms(report, false));
    let _ = writeln!(
        out,
        "test result: {status}. {} passed; {} failed; {} filtered out; finished in {dur}",
        report.passed_tests, report.failed_tests, report.filtered_out
    );
}

fn test_case_to_json(case: &FcuTestCaseResult, list_only: bool) -> JsonValue {
    let status = if list_only {
        "listed"
    } else if case.passed {
        "ok"
    } else {
        "failed"
    };
    JsonValue::object([
        ("name", JsonValue::from(case.name.as_str())),
        ("status", JsonValue::from(status)),
        ("passed", JsonValue::from(case.passed)),
        (
            "exit_code",
            match case.exit_code {
                Some(code) => JsonValue::from(code),
                None => JsonValue::Null,
            },
        ),
        ("duration_ms", JsonValue::Float(round_ms(case.duration_ms))),
        ("stdout", JsonValue::from(case.stdout.as_str())),
        ("stderr", JsonValue::from(case.stderr.as_str())),
    ])
}

fn effective_duration_ms(report: &FcuTestReport, list_only: bool) -> f64 {
    if list_only {
        return report.total_ms;
    }
    if report.run_tests_ms > 0.0 {
        report.run_tests_ms
    } else {
        let sum: f64 = report.cases.iter().map(|c| c.duration_ms).sum();
        if sum > 0.0 { sum } else { report.total_ms }
    }
}

fn style_status(ok: bool, use_ansi: bool) -> String {
    match (ok, use_ansi) {
        (true, true) => format!("{ANSI_GREEN}ok{ANSI_RESET}"),
        (true, false) => "ok".to_string(),
        (false, true) => format!("{ANSI_RED}FAILED{ANSI_RESET}"),
        (false, false) => "FAILED".to_string(),
    }
}

fn style_dim(text: &str, use_ansi: bool) -> String {
    if use_ansi {
        format!("{ANSI_DIM}{text}{ANSI_RESET}")
    } else {
        text.to_string()
    }
}

fn plural<'a>(count: usize, singular: &'a str, plural: &'a str) -> &'a str {
    if count == 1 { singular } else { plural }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::fcu_codegen::CguCodegenReport;
    use std::path::PathBuf;

    fn mock_report(cases: Vec<FcuTestCaseResult>, filtered_out: usize) -> FcuTestReport {
        let total_tests = cases.len();
        let passed_tests = cases.iter().filter(|c| c.passed).count();
        let failed_tests = total_tests - passed_tests;
        FcuTestReport {
            entry_path: PathBuf::from("src/lib.fl"),
            primary_package: "math".to_string(),
            total_tests,
            passed_tests,
            failed_tests,
            filtered_out,
            cases,
            mono_units_count: 0,
            drop_glue_units_count: 0,
            codegen: CguCodegenReport::default(),
            shared_lib_path: None,
            shared_lib_reused: false,
            frontend_ms: 1.0,
            mono_lower_ms: 1.0,
            codegen_and_link_ms: 2.0,
            run_tests_ms: 14.2,
            total_ms: 18.2,
        }
    }

    #[test]
    fn text_list_only_renders_clean_inventory() {
        let report = mock_report(
            vec![
                FcuTestCaseResult {
                    name: "math.add".to_string(),
                    passed: true,
                    exit_code: Some(0),
                    stdout: String::new(),
                    stderr: String::new(),
                    duration_ms: 0.0,
                },
                FcuTestCaseResult {
                    name: "math.sub".to_string(),
                    passed: true,
                    exit_code: Some(0),
                    stdout: String::new(),
                    stderr: String::new(),
                    duration_ms: 0.0,
                },
            ],
            1,
        );
        let opts = OutputOptions {
            format: OutputFormat::Text,
            no_ansi: true,
            ..Default::default()
        };
        let rendered = render_test_report(&report, true, &opts);
        assert_eq!(
            rendered,
            "Discovered 2 tests (1 filtered out):\n  math.add\n  math.sub\n"
        );

        let empty = mock_report(vec![], 0);
        assert_eq!(render_test_report(&empty, true, &opts), "No tests found.\n");

        let empty_filtered = mock_report(vec![], 3);
        assert_eq!(
            render_test_report(&empty_filtered, true, &opts),
            "No tests found (3 filtered out).\n"
        );
    }

    #[test]
    fn text_run_renders_passing_and_failing_cases_with_details() {
        let report = mock_report(
            vec![
                FcuTestCaseResult {
                    name: "math.add".to_string(),
                    passed: true,
                    exit_code: Some(0),
                    stdout: String::new(),
                    stderr: String::new(),
                    duration_ms: 0.4,
                },
                FcuTestCaseResult {
                    name: "math.fail".to_string(),
                    passed: false,
                    exit_code: Some(1),
                    stdout: String::new(),
                    stderr: "assertion failed: expected 4, got 5\n".to_string(),
                    duration_ms: 1.2,
                },
            ],
            1,
        );
        let opts = OutputOptions {
            format: OutputFormat::Text,
            no_ansi: true,
            ..Default::default()
        };
        let rendered = render_test_report(&report, false, &opts);
        assert!(
            rendered.contains("running 2 tests (1 filtered out)\n"),
            "{rendered}"
        );
        assert!(
            rendered.contains("test math.add ... ok (0.4ms)\n"),
            "{rendered}"
        );
        assert!(
            rendered.contains("test math.fail ... FAILED (1.2ms)\n"),
            "{rendered}"
        );
        assert!(rendered.contains("failures:\n\n---- math.fail ----\nexit code: 1\nstderr:\n  assertion failed: expected 4, got 5\n"), "{rendered}");
        assert!(!rendered.contains("stdout:"), "{rendered}");
        assert!(
            rendered.contains(
                "test result: FAILED. 1 passed; 1 failed; 1 filtered out; finished in 14.2ms\n"
            ),
            "{rendered}"
        );
    }

    #[test]
    fn concise_json_and_jsonl_formats_work() {
        let report = mock_report(
            vec![
                FcuTestCaseResult {
                    name: "math.add".to_string(),
                    passed: true,
                    exit_code: Some(0),
                    stdout: String::new(),
                    stderr: String::new(),
                    duration_ms: 0.4,
                },
                FcuTestCaseResult {
                    name: "math.fail".to_string(),
                    passed: false,
                    exit_code: Some(1),
                    stdout: String::new(),
                    stderr: "boom".to_string(),
                    duration_ms: 1.2,
                },
            ],
            0,
        );

        let concise = render_test_report(
            &report,
            false,
            &OutputOptions {
                format: OutputFormat::Concise,
                no_ansi: true,
                ..Default::default()
            },
        );
        assert!(!concise.contains("math.add"), "{concise}");
        assert!(concise.contains("---- math.fail ----"), "{concise}");
        assert!(concise.contains("test result: FAILED."), "{concise}");

        let json_str = render_test_report(
            &report,
            false,
            &OutputOptions {
                format: OutputFormat::Json,
                ..Default::default()
            },
        );
        let parsed = JsonValue::parse(json_str.trim()).expect("valid json");
        assert_eq!(parsed.get_str("kind"), Some("test_results"));
        assert_eq!(parsed.get_str("package"), Some("math"));
        assert_eq!(parsed.get_bool("ok"), Some(false));
        assert_eq!(parsed.get_i64("passed"), Some(1));
        assert_eq!(parsed.get_i64("failed"), Some(1));
        assert_eq!(parsed.get_array("cases").unwrap().len(), 2);

        let jsonl_str = render_test_report(
            &report,
            false,
            &OutputOptions {
                format: OutputFormat::Jsonl,
                ..Default::default()
            },
        );
        let lines: Vec<&str> = jsonl_str.lines().collect();
        assert_eq!(lines.len(), 4);
        assert_eq!(
            JsonValue::parse(lines[0]).unwrap().get_str("kind"),
            Some("suite_start")
        );
        assert_eq!(
            JsonValue::parse(lines[1]).unwrap().get_str("kind"),
            Some("case")
        );
        assert_eq!(
            JsonValue::parse(lines[3]).unwrap().get_str("kind"),
            Some("suite_end")
        );
    }
}
