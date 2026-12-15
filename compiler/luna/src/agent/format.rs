//! Output format selection, structured diagnostic JSON/JSONL/text/concise
//! renderers, and FCU rendered-diagnostic parser for human & agent workflows.

use std::fmt::Write as _;
use std::io::{self, IsTerminal};

use anar::json::JsonValue;
use diagnostic::{StructuredDiagnostic, StructuredLabel, StructuredSpan, StructuredSuggestion};

use crate::fcu_driver::FcuCheckReport;

/// Output rendering format shared across Luna CLI commands and agent tools.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OutputFormat {
    #[default]
    Text,
    Json,
    Jsonl,
    Concise,
}

impl OutputFormat {
    /// Parse a CLI `--format` value (case-insensitive).
    pub fn parse(s: &str) -> Result<Self, String> {
        match s.trim().to_ascii_lowercase().as_str() {
            "text" | "human" => Ok(Self::Text),
            "json" => Ok(Self::Json),
            "jsonl" | "ndjson" => Ok(Self::Jsonl),
            "concise" | "short" | "compact" => Ok(Self::Concise),
            other => Err(format!(
                "unknown output format `{other}`; expected one of: text, json, jsonl, concise"
            )),
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Json => "json",
            Self::Jsonl => "jsonl",
            Self::Concise => "concise",
        }
    }
}

/// Output formatting options shared across CLI commands.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct OutputOptions {
    pub format: OutputFormat,
    pub max_diagnostics: Option<usize>,
    pub no_ansi: bool,
    pub quiet: bool,
}

impl OutputOptions {
    /// Returns `true` when ANSI styling should be emitted to stdout.
    pub fn use_ansi_stdout(&self) -> bool {
        !self.no_ansi && std::env::var_os("NO_COLOR").is_none() && io::stdout().is_terminal()
    }

    /// Returns `true` when ANSI styling should be emitted to stderr.
    pub fn use_ansi_stderr(&self) -> bool {
        !self.no_ansi && std::env::var_os("NO_COLOR").is_none() && io::stderr().is_terminal()
    }
}

/// Summary metadata accompanying a batch of [`StructuredDiagnostic`] records.
#[derive(Debug, Clone, PartialEq)]
pub struct DiagnosticSummary {
    pub command: String,
    pub ok: bool,
    pub error_count: usize,
    pub warning_count: usize,
    pub truncated_count: usize,
    pub elapsed_ms: f64,
}

impl DiagnosticSummary {
    pub fn from_diagnostics(
        command: impl Into<String>,
        diagnostics: &[StructuredDiagnostic],
        truncated_count: usize,
        elapsed_ms: f64,
    ) -> Self {
        let error_count = diagnostics.iter().filter(|d| d.severity == "error").count();
        let warning_count = diagnostics
            .iter()
            .filter(|d| d.severity == "warning")
            .count();
        Self {
            command: command.into(),
            ok: error_count == 0,
            error_count,
            warning_count,
            truncated_count,
            elapsed_ms,
        }
    }
}

/// Parse an Ariadne or plain-text rendered FCU diagnostic string into a [`StructuredDiagnostic`].
pub fn parse_rendered_fcu_diagnostic(raw: &str) -> StructuredDiagnostic {
    StructuredDiagnostic::from_rendered_text(raw)
}

/// Parse a slice of rendered FCU diagnostic strings into [`StructuredDiagnostic`] records.
pub fn parse_rendered_fcu_diagnostics(raw_list: &[String]) -> Vec<StructuredDiagnostic> {
    raw_list
        .iter()
        .map(|s| parse_rendered_fcu_diagnostic(s))
        .collect()
}

/// Apply an optional `max_diagnostics` cap, returning `(visible, truncated_count)`.
pub fn apply_max_diagnostics<'a>(
    diagnostics: &'a [StructuredDiagnostic],
    max_diagnostics: Option<usize>,
) -> (&'a [StructuredDiagnostic], usize) {
    match max_diagnostics {
        Some(limit) if diagnostics.len() > limit => {
            (&diagnostics[..limit], diagnostics.len() - limit)
        }
        _ => (diagnostics, 0),
    }
}

/// Round milliseconds to 2 decimal places for clean JSON serialization.
pub(crate) fn round_ms(ms: f64) -> f64 {
    if !ms.is_finite() {
        0.0
    } else {
        (ms * 100.0).round() / 100.0
    }
}

/// Format a millisecond duration cleanly for human output (e.g. `0.4ms`, `14.2ms`, `1.35s`).
pub fn format_duration_ms(ms: f64) -> String {
    if !ms.is_finite() || ms < 0.0 {
        return "0.0ms".to_string();
    }
    if ms >= 1000.0 {
        format!("{:.2}s", ms / 1000.0)
    } else {
        format!("{ms:.1}ms")
    }
}

/// Convert a [`StructuredSpan`] into an [`anar::json::JsonValue`].
pub fn span_to_json(span: &StructuredSpan) -> JsonValue {
    JsonValue::object([
        ("file", JsonValue::from(span.file.as_str())),
        ("line", JsonValue::from(span.line)),
        ("col", JsonValue::from(span.col)),
        ("end_line", JsonValue::from(span.end_line)),
        ("end_col", JsonValue::from(span.end_col)),
        ("byte_start", JsonValue::from(span.byte_start)),
        ("byte_end", JsonValue::from(span.byte_end)),
    ])
}

/// Convert a [`StructuredLabel`] into an [`anar::json::JsonValue`].
pub fn label_to_json(label: &StructuredLabel) -> JsonValue {
    JsonValue::object([
        ("span", span_to_json(&label.span)),
        ("message", JsonValue::from(label.message.as_str())),
        ("level", JsonValue::from(label.level.as_str())),
        ("is_primary", JsonValue::from(label.is_primary)),
    ])
}

/// Convert a [`StructuredSuggestion`] into an [`anar::json::JsonValue`].
pub fn suggestion_to_json(suggestion: &StructuredSuggestion) -> JsonValue {
    JsonValue::object([
        ("file", JsonValue::from(suggestion.file.as_str())),
        ("span", span_to_json(&suggestion.span)),
        (
            "replacement",
            JsonValue::from(suggestion.replacement.as_str()),
        ),
        ("message", JsonValue::from(suggestion.message.as_str())),
        (
            "applicability",
            JsonValue::from(suggestion.applicability.as_str()),
        ),
    ])
}

/// Convert a [`StructuredDiagnostic`] into an [`anar::json::JsonValue`].
pub fn diagnostic_to_json(diag: &StructuredDiagnostic) -> JsonValue {
    let span_json = match &diag.primary_span {
        Some(sp) => span_to_json(sp),
        None => JsonValue::Null,
    };
    JsonValue::object([
        (
            "code",
            match &diag.code {
                Some(c) => JsonValue::from(c.as_str()),
                None => JsonValue::Null,
            },
        ),
        (
            "code_num",
            match diag.code_num {
                Some(n) => JsonValue::from(n),
                None => JsonValue::Null,
            },
        ),
        ("stage", JsonValue::from(diag.stage)),
        ("severity", JsonValue::from(diag.severity)),
        ("message", JsonValue::from(diag.message.as_str())),
        (
            "file",
            match &diag.primary_span {
                Some(sp) => JsonValue::from(sp.file.as_str()),
                None => JsonValue::Null,
            },
        ),
        ("span", span_json.clone()),
        ("primary_span", span_json),
        (
            "labels",
            JsonValue::array(diag.labels.iter().map(label_to_json)),
        ),
        (
            "notes",
            JsonValue::array(diag.notes.iter().map(|s| JsonValue::from(s.as_str()))),
        ),
        (
            "helps",
            JsonValue::array(diag.helps.iter().map(|s| JsonValue::from(s.as_str()))),
        ),
        (
            "suggestions",
            JsonValue::array(diag.suggestions.iter().map(suggestion_to_json)),
        ),
        (
            "rendered",
            match &diag.rendered {
                Some(r) => JsonValue::from(r.as_str()),
                None => JsonValue::Null,
            },
        ),
    ])
}

/// Build the complete structured JSON envelope for a diagnostic report.
pub fn diagnostics_report_to_json(
    diagnostics: &[StructuredDiagnostic],
    summary: &DiagnosticSummary,
) -> JsonValue {
    JsonValue::object([
        ("schema_version", JsonValue::from(1u32)),
        ("kind", JsonValue::from("diagnostics")),
        ("command", JsonValue::from(summary.command.as_str())),
        ("ok", JsonValue::from(summary.ok)),
        ("error_count", JsonValue::from(summary.error_count)),
        ("warning_count", JsonValue::from(summary.warning_count)),
        ("truncated_count", JsonValue::from(summary.truncated_count)),
        ("elapsed_ms", JsonValue::Float(round_ms(summary.elapsed_ms))),
        (
            "diagnostics",
            JsonValue::array(diagnostics.iter().map(diagnostic_to_json)),
        ),
    ])
}

/// Render diagnostics and summary metadata according to `opts.format`.
///
/// If `opts.max_diagnostics` is set and `diagnostics` has not already been truncated,
/// this function truncates the rendered list and adds the additional count to
/// `summary.truncated_count`.
pub fn render_diagnostics(
    diagnostics: &[StructuredDiagnostic],
    summary: &DiagnosticSummary,
    opts: &OutputOptions,
) -> String {
    let (visible, extra_truncated) = apply_max_diagnostics(diagnostics, opts.max_diagnostics);
    let effective_summary = if extra_truncated > 0 {
        let mut s = summary.clone();
        s.truncated_count = s.truncated_count.saturating_add(extra_truncated);
        s
    } else {
        summary.clone()
    };

    match opts.format {
        OutputFormat::Text => render_diagnostics_text(visible, &effective_summary, opts),
        OutputFormat::Concise => render_diagnostics_concise(visible, &effective_summary),
        OutputFormat::Json => render_diagnostics_json(visible, &effective_summary),
        OutputFormat::Jsonl => render_diagnostics_jsonl(visible, &effective_summary),
    }
}

/// Render diagnostics as rich human-readable text (reusing Ariadne snippets when present).
pub fn render_diagnostics_text(
    diagnostics: &[StructuredDiagnostic],
    summary: &DiagnosticSummary,
    opts: &OutputOptions,
) -> String {
    let mut out = String::new();
    for diag in diagnostics {
        if let Some(ref rendered) = diag.rendered {
            let text = if opts.no_ansi {
                diagnostic::structured::strip_ansi_escapes(rendered)
            } else {
                rendered.clone()
            };
            out.push_str(text.trim_end());
            out.push('\n');
        } else {
            write_single_concise_line(&mut out, diag);
            for label in &diag.labels {
                let _ = writeln!(
                    out,
                    "  {}: {}: {}",
                    label.span.format_location(),
                    label.level,
                    label.message
                );
            }
            for note in &diag.notes {
                let _ = writeln!(out, "  note: {note}");
            }
            for help in &diag.helps {
                let _ = writeln!(out, "  help: {help}");
            }
        }
    }

    if summary.truncated_count > 0 {
        let _ = writeln!(
            out,
            "... {} more diagnostic(s) omitted (increase --max-diagnostics to see all)",
            summary.truncated_count
        );
    }

    if !opts.quiet {
        write_summary_line(&mut out, summary);
    }
    out
}

/// Render diagnostics in compact one-line-per-diagnostic format ideal for agents.
pub fn render_diagnostics_concise(
    diagnostics: &[StructuredDiagnostic],
    summary: &DiagnosticSummary,
) -> String {
    let mut out = String::new();
    for diag in diagnostics {
        write_single_concise_line(&mut out, diag);
        if let Some(first_help) = diag.helps.first() {
            let _ = writeln!(out, "  help: {first_help}");
        }
    }
    if summary.truncated_count > 0 {
        let _ = writeln!(
            out,
            "... {} more diagnostic(s) truncated",
            summary.truncated_count
        );
    }
    write_summary_line(&mut out, summary);
    out
}

/// Render diagnostics as a single RFC 8259 JSON object terminated by `\n`.
pub fn render_diagnostics_json(
    diagnostics: &[StructuredDiagnostic],
    summary: &DiagnosticSummary,
) -> String {
    let mut s = diagnostics_report_to_json(diagnostics, summary).to_json_string();
    s.push('\n');
    s
}

/// Render diagnostics as newline-delimited JSON (JSONL): one `diagnostic` event
/// per diagnostic followed by a final `summary` event.
pub fn render_diagnostics_jsonl(
    diagnostics: &[StructuredDiagnostic],
    summary: &DiagnosticSummary,
) -> String {
    let mut out = String::new();
    for diag in diagnostics {
        let mut entries = vec![("kind".to_string(), JsonValue::from("diagnostic"))];
        if let JsonValue::Object(fields) = diagnostic_to_json(diag) {
            entries.extend(fields);
        }
        let line = JsonValue::Object(entries).to_json_string();
        out.push_str(&line);
        out.push('\n');
    }
    let summary_obj = JsonValue::object([
        ("kind", JsonValue::from("summary")),
        ("schema_version", JsonValue::from(1u32)),
        ("command", JsonValue::from(summary.command.as_str())),
        ("ok", JsonValue::from(summary.ok)),
        ("error_count", JsonValue::from(summary.error_count)),
        ("warning_count", JsonValue::from(summary.warning_count)),
        ("truncated_count", JsonValue::from(summary.truncated_count)),
        ("elapsed_ms", JsonValue::Float(round_ms(summary.elapsed_ms))),
    ]);
    out.push_str(&summary_obj.to_json_string());
    out.push('\n');
    out
}

/// Extract structured diagnostics from an [`FcuCheckReport`].
pub fn check_report_to_diagnostics(report: &FcuCheckReport) -> Vec<StructuredDiagnostic> {
    parse_rendered_fcu_diagnostics(&report.diagnostics)
}

/// Convert an [`FcuCheckReport`] into a rich JSON object suitable for both
/// `luna check --format json` and the `flurry_check` MCP tool.
pub fn check_report_to_json(report: &FcuCheckReport, max_diagnostics: Option<usize>) -> JsonValue {
    let all_diags = check_report_to_diagnostics(report);
    let warning_count = all_diags.iter().filter(|d| d.severity == "warning").count();
    let (visible, truncated_count) = apply_max_diagnostics(&all_diags, max_diagnostics);

    JsonValue::object([
        ("schema_version", JsonValue::from(1u32)),
        ("kind", JsonValue::from("diagnostics")),
        ("command", JsonValue::from("check")),
        ("ok", JsonValue::from(!report.has_errors())),
        ("package", JsonValue::from(report.primary_package.as_str())),
        (
            "entry_path",
            JsonValue::from(report.entry_path.display().to_string()),
        ),
        ("error_count", JsonValue::from(report.error_count)),
        ("warning_count", JsonValue::from(warning_count)),
        ("diagnostic_count", JsonValue::from(report.diagnostic_count)),
        ("truncated_count", JsonValue::from(truncated_count)),
        ("elapsed_ms", JsonValue::Float(round_ms(report.total_ms))),
        ("total_packages", JsonValue::from(report.total_packages)),
        (
            "mounted_flimg_packages",
            JsonValue::array(
                report
                    .mounted_flimg_packages
                    .iter()
                    .map(|p| JsonValue::from(p.as_str())),
            ),
        ),
        (
            "compiled_source_packages",
            JsonValue::array(
                report
                    .compiled_source_packages
                    .iter()
                    .map(|p| JsonValue::from(p.as_str())),
            ),
        ),
        (
            "diagnostics",
            JsonValue::array(visible.iter().map(diagnostic_to_json)),
        ),
    ])
}

/// Render an [`FcuCheckReport`] in the requested [`OutputOptions`].
pub fn render_check_report(report: &FcuCheckReport, opts: &OutputOptions) -> String {
    let all_diags = check_report_to_diagnostics(report);
    let warning_count = all_diags.iter().filter(|d| d.severity == "warning").count();
    let (visible, truncated_count) = apply_max_diagnostics(&all_diags, opts.max_diagnostics);
    let summary = DiagnosticSummary {
        command: "check".to_string(),
        ok: !report.has_errors(),
        error_count: report.error_count,
        warning_count,
        truncated_count,
        elapsed_ms: report.total_ms,
    };

    match opts.format {
        OutputFormat::Json => {
            let mut s = check_report_to_json(report, opts.max_diagnostics).to_json_string();
            s.push('\n');
            s
        }
        OutputFormat::Jsonl => render_diagnostics_jsonl(visible, &summary),
        OutputFormat::Concise => render_diagnostics_concise(visible, &summary),
        OutputFormat::Text => render_diagnostics_text(visible, &summary, opts),
    }
}

fn write_single_concise_line(out: &mut String, diag: &StructuredDiagnostic) {
    if let Some(ref sp) = diag.primary_span {
        let _ = write!(out, "{}: ", sp.format_location());
    }
    out.push_str(diag.severity);
    if let Some(ref code) = diag.code {
        let _ = write!(out, "[{code}]");
    }
    let _ = writeln!(out, ": {}", diag.message);
}

fn write_summary_line(out: &mut String, summary: &DiagnosticSummary) {
    let status = if summary.ok { "ok" } else { "FAILED" };
    let err_word = if summary.error_count == 1 {
        "error"
    } else {
        "errors"
    };
    let warn_word = if summary.warning_count == 1 {
        "warning"
    } else {
        "warnings"
    };
    let _ = writeln!(
        out,
        "{}: {} ({} {}, {} {}, {})",
        summary.command,
        status,
        summary.error_count,
        err_word,
        summary.warning_count,
        warn_word,
        format_duration_ms(summary.elapsed_ms),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_diag(
        code: &str,
        code_num: u32,
        sev: &'static str,
        msg: &str,
    ) -> StructuredDiagnostic {
        StructuredDiagnostic {
            code: Some(code.to_string()),
            code_num: Some(code_num),
            stage: diagnostic::stage_for_code(code_num),
            severity: sev,
            message: msg.to_string(),
            primary_span: Some(StructuredSpan {
                file: "src/main.fl".to_string(),
                line: 12,
                col: 5,
                end_line: 12,
                end_col: 10,
                byte_start: 100,
                byte_end: 105,
            }),
            labels: Vec::new(),
            notes: vec!["in `main`".to_string()],
            helps: vec!["check the expression type".to_string()],
            suggestions: Vec::new(),
            rendered: None,
        }
    }

    #[test]
    fn output_format_parsing_handles_aliases_and_errors() {
        assert_eq!(OutputFormat::parse("text").unwrap(), OutputFormat::Text);
        assert_eq!(OutputFormat::parse("JSON").unwrap(), OutputFormat::Json);
        assert_eq!(OutputFormat::parse("jsonl").unwrap(), OutputFormat::Jsonl);
        assert_eq!(
            OutputFormat::parse("concise").unwrap(),
            OutputFormat::Concise
        );
        assert!(OutputFormat::parse("yaml").is_err());
    }

    #[test]
    fn json_and_jsonl_rendering_are_valid_json() {
        let diags = vec![
            sample_diag("E6012", 6012, "error", "type mismatch"),
            sample_diag("W4001", 4001, "warning", "unused import"),
        ];
        let summary = DiagnosticSummary::from_diagnostics("check", &diags, 0, 12.345);

        let json_str = render_diagnostics_json(&diags, &summary);
        let parsed = JsonValue::parse(json_str.trim()).expect("valid json");
        assert_eq!(parsed.get_str("command"), Some("check"));
        assert_eq!(parsed.get_bool("ok"), Some(false));
        assert_eq!(parsed.get_i64("error_count"), Some(1));
        assert_eq!(parsed.get_i64("warning_count"), Some(1));
        let arr = parsed.get_array("diagnostics").expect("diagnostics array");
        assert_eq!(arr.len(), 2);
        assert_eq!(arr[0].get_str("code"), Some("E6012"));
        assert_eq!(arr[0].get_str("stage"), Some("elab"));
        assert_eq!(arr[1].get_str("code"), Some("W4001"));
        assert_eq!(arr[1].get_str("stage"), Some("resolve"));

        let jsonl = render_diagnostics_jsonl(&diags, &summary);
        let lines: Vec<&str> = jsonl.lines().collect();
        assert_eq!(lines.len(), 3);
        assert_eq!(
            JsonValue::parse(lines[0]).unwrap().get_str("kind"),
            Some("diagnostic")
        );
        assert_eq!(
            JsonValue::parse(lines[2]).unwrap().get_str("kind"),
            Some("summary")
        );
    }

    #[test]
    fn max_diagnostics_truncates_and_records_count() {
        let diags = vec![
            sample_diag("E6001", 6001, "error", "first"),
            sample_diag("E6002", 6002, "error", "second"),
            sample_diag("E6003", 6003, "error", "third"),
        ];
        let summary = DiagnosticSummary::from_diagnostics("check", &diags, 0, 5.0);
        let opts = OutputOptions {
            format: OutputFormat::Concise,
            max_diagnostics: Some(1),
            no_ansi: true,
            quiet: false,
        };
        let rendered = render_diagnostics(&diags, &summary, &opts);
        assert!(rendered.contains("E6001"));
        assert!(!rendered.contains("E6002"));
        assert!(rendered.contains("2 more diagnostic(s) truncated"));
    }

    #[test]
    fn parse_rendered_fcu_diagnostic_extracts_ariadne_fields() {
        let raw = "[E6012] Error: mismatched types\n   ╭─[src/lib.fl:7:9]\n   │\n 7 │     let x: u32 = true;\n   │                  ──┬─\n   │                    ╰── expected `u32`, found `bool`\n   │\n   │ Note: in `demo`\n───╯\n";
        let d = parse_rendered_fcu_diagnostic(raw);
        assert_eq!(d.severity, "error");
        assert_eq!(d.code.as_deref(), Some("E6012"));
        assert_eq!(d.code_num, Some(6012));
        assert_eq!(d.stage, "elab");
        assert_eq!(d.message, "mismatched types");
        let sp = d.primary_span.expect("span");
        assert_eq!(sp.file, "src/lib.fl");
        assert_eq!(sp.line, 7);
        assert_eq!(sp.col, 9);
        assert_eq!(d.notes, vec!["in `demo`"]);
    }
}
