//! Machine-readable, structured diagnostics with 1-based line/column spans,
//! plain-text Ariadne/diagnostic parsing fallback, and zero-dependency JSON encoding.

use std::fmt::Write as _;

use rustc_span::{BytePos, DUMMY_SP, FileNameDisplayPreference, SourceMap, Span};

use crate::{Diagnostic, DiagnosticContext};

/// A 1-based source location span with file-relative byte offsets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StructuredSpan {
    pub file: String,
    pub line: usize,
    pub col: usize,
    pub end_line: usize,
    pub end_col: usize,
    pub byte_start: u32,
    pub byte_end: u32,
}

/// A labeled source region attached to a [`StructuredDiagnostic`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StructuredLabel {
    pub span: StructuredSpan,
    pub message: String,
    pub level: String,
    pub is_primary: bool,
}

/// A structured code fix / replacement suggestion attached to a [`StructuredDiagnostic`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StructuredSuggestion {
    pub file: String,
    pub span: StructuredSpan,
    pub replacement: String,
    pub message: String,
    pub applicability: String,
}

/// A complete, compiler-stage-tagged, machine-readable diagnostic record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StructuredDiagnostic {
    pub code: Option<String>,
    pub code_num: Option<u32>,
    pub stage: &'static str,
    pub severity: &'static str,
    pub message: String,
    pub primary_span: Option<StructuredSpan>,
    pub labels: Vec<StructuredLabel>,
    pub notes: Vec<String>,
    pub helps: Vec<String>,
    pub suggestions: Vec<StructuredSuggestion>,
    pub rendered: Option<String>,
}

/// Map a numeric diagnostic code to its compiler stage name.
pub fn stage_for_code(code: u32) -> &'static str {
    match code {
        1000..=1999 => "lex",
        2000..=2999 => "parse",
        3000..=3999 => "macro",
        4000..=4999 => "resolve",
        5000..=5999 => "lowering",
        6000..=6999 => "elab",
        7000..=7999 => "verify",
        8000..=8999 => "backend",
        _ => "general",
    }
}

/// Convert a `rustc_span::Span` into a 1-based [`StructuredSpan`] using `source_map`.
///
/// Returns `None` for `DUMMY_SP`, empty source maps, or spans that do not fall
/// inside any loaded source file.
pub fn span_to_structured(source_map: &SourceMap, span: Span) -> Option<StructuredSpan> {
    if span == DUMMY_SP || source_map.files().is_empty() {
        return None;
    }

    let lo = span.lo();
    let hi = span.hi();
    if lo > hi {
        return None;
    }

    // Verify `lo` falls inside a registered source file before calling `lookup_char_pos`
    // so synthetic/unmapped spans never panic.
    let files = source_map.files();
    let containing_file = files.iter().find(|sf| {
        let start = sf.start_pos.0;
        let end = sf
            .src
            .as_ref()
            .map(|s| start.saturating_add(s.len() as u32))
            .unwrap_or(sf.end_pos.0);
        lo.0 >= start && lo.0 <= end
    })?;

    let start_pos = containing_file.start_pos.0;
    let file_end = containing_file
        .src
        .as_ref()
        .map(|s| start_pos.saturating_add(s.len() as u32))
        .unwrap_or(containing_file.end_pos.0);

    let start_loc = source_map.lookup_char_pos(lo);
    let clamped_hi = BytePos(hi.0.min(file_end).max(lo.0));
    let end_loc = source_map.lookup_char_pos(clamped_hi);

    let file = format!(
        "{}",
        start_loc
            .file
            .name
            .display(FileNameDisplayPreference::Local)
            .to_string_lossy()
    );

    Some(StructuredSpan {
        file,
        line: start_loc.line,
        col: start_loc.col.0 + 1,
        end_line: end_loc.line,
        end_col: end_loc.col.0 + 1,
        byte_start: lo.0.saturating_sub(start_pos),
        byte_end: clamped_hi.0.saturating_sub(start_pos),
    })
}

impl StructuredSpan {
    /// Format as `file:line:col`.
    pub fn format_location(&self) -> String {
        format!("{}:{}:{}", self.file, self.line, self.col)
    }

    /// Encode this span as a compact RFC 8259 JSON object string.
    pub fn to_json_string(&self) -> String {
        let mut out = String::with_capacity(96);
        self.write_json_to(&mut out);
        out
    }

    pub(crate) fn write_json_to(&self, out: &mut String) {
        out.push_str("{\"file\":");
        write_json_escaped(out, &self.file);
        let _ = write!(
            out,
            ",\"line\":{},\"col\":{},\"end_line\":{},\"end_col\":{},\"byte_start\":{},\"byte_end\":{}}}",
            self.line, self.col, self.end_line, self.end_col, self.byte_start, self.byte_end
        );
    }
}

impl StructuredLabel {
    /// Encode this label as a compact RFC 8259 JSON object string.
    pub fn to_json_string(&self) -> String {
        let mut out = String::with_capacity(128);
        self.write_json_to(&mut out);
        out
    }

    pub(crate) fn write_json_to(&self, out: &mut String) {
        out.push_str("{\"span\":");
        self.span.write_json_to(out);
        out.push_str(",\"message\":");
        write_json_escaped(out, &self.message);
        out.push_str(",\"level\":");
        write_json_escaped(out, &self.level);
        let _ = write!(out, ",\"is_primary\":{}}}", self.is_primary);
    }
}

impl StructuredSuggestion {
    /// Encode this suggestion as a compact RFC 8259 JSON object string.
    pub fn to_json_string(&self) -> String {
        let mut out = String::with_capacity(160);
        self.write_json_to(&mut out);
        out
    }

    pub(crate) fn write_json_to(&self, out: &mut String) {
        out.push_str("{\"file\":");
        write_json_escaped(out, &self.file);
        out.push_str(",\"span\":");
        self.span.write_json_to(out);
        out.push_str(",\"replacement\":");
        write_json_escaped(out, &self.replacement);
        out.push_str(",\"message\":");
        write_json_escaped(out, &self.message);
        out.push_str(",\"applicability\":");
        write_json_escaped(out, &self.applicability);
        out.push('}');
    }
}

impl StructuredDiagnostic {
    /// Convert a [`Diagnostic`] emitted into `ctx` into a [`StructuredDiagnostic`].
    pub fn from_diagnostic(ctx: &DiagnosticContext<'_>, diag: &Diagnostic) -> Self {
        let source_map = ctx.source_map();
        let code_num = diag.code;
        let code = code_num.map(|c| diag.level.format_code(c));
        let stage = code_num.map(stage_for_code).unwrap_or("general");
        let severity = diag.level.name();

        let primary_span = diag
            .primary_span
            .and_then(|sp| span_to_structured(source_map, sp))
            .or_else(|| {
                diag.labels
                    .iter()
                    .find(|l| l.is_primary)
                    .and_then(|l| span_to_structured(source_map, l.span))
            })
            .or_else(|| {
                diag.labels
                    .iter()
                    .find_map(|l| span_to_structured(source_map, l.span))
            });

        let mut labels = Vec::with_capacity(diag.labels.len());
        let mut notes = Vec::with_capacity(diag.notes.len());

        for label in &diag.labels {
            if let Some(span) = span_to_structured(source_map, label.span) {
                labels.push(StructuredLabel {
                    span,
                    message: label.message.clone(),
                    level: label.level.name().to_string(),
                    is_primary: label.is_primary,
                });
            } else if !label.message.is_empty() {
                notes.push(format!("{}: {}", label.level.name(), label.message));
            }
        }
        notes.extend(diag.notes.iter().cloned());

        let rendered = Some(ctx.render_to_plain_string(diag));

        Self {
            code,
            code_num,
            stage,
            severity,
            message: diag.message.clone(),
            primary_span,
            labels,
            notes,
            helps: diag.helps.clone(),
            suggestions: Vec::new(),
            rendered,
        }
    }

    /// Upgrade a plain or ANSI-colored rendered diagnostic string (such as Ariadne
    /// output or plain `error[E6012]: ...` text from `FcuCheckReport::diagnostics`)
    /// into a [`StructuredDiagnostic`] without losing any information.
    pub fn from_rendered_text(text: &str) -> Self {
        let clean = strip_ansi_escapes(text);
        let trimmed = clean.trim();

        let mut severity: &'static str = "error";
        let mut code: Option<String> = None;
        let mut code_num: Option<u32> = None;
        let mut message = String::new();
        let mut primary_span: Option<StructuredSpan> = None;
        let mut labels: Vec<StructuredLabel> = Vec::new();
        let mut notes: Vec<String> = Vec::new();
        let mut helps: Vec<String> = Vec::new();

        let mut lines = trimmed.lines().peekable();

        // Parse header line.
        if let Some(first_line) = lines.next() {
            let line = first_line.trim();
            if let Some(parsed) = parse_header_line(line) {
                severity = parsed.severity;
                code = parsed.code;
                code_num = parsed.code_num;
                message = parsed.message;
                if let Some(sp) = parsed.span {
                    primary_span = Some(sp);
                }
            } else {
                message = line.to_string();
            }
        }

        // Track current file/line context while scanning Ariadne box-drawing output.
        let mut current_span: Option<StructuredSpan> = primary_span.clone();
        let mut seen_primary_label = false;

        for raw_line in lines {
            let line = raw_line.trim();
            if line.is_empty() {
                continue;
            }

            // 1. Ariadne span header: `╭─[file:line:col]`, `├─[file:line:col]`, or ASCII `,-[file:line:col]` / `|-[file:line:col]`
            if let Some(sp) = parse_ariadne_span_header(line) {
                if primary_span.is_none() {
                    primary_span = Some(sp.clone());
                }
                current_span = Some(sp);
                continue;
            }

            // 2. Ariadne note / help line (possibly prefixed with `│ ` or `| `).
            let stripped_bar = strip_leading_box_prefix(line);
            if let Some(note) = stripped_bar
                .strip_prefix("Note:")
                .or_else(|| stripped_bar.strip_prefix("note:"))
            {
                let text = note.trim();
                if !text.is_empty() {
                    notes.push(text.to_string());
                }
                continue;
            }
            if let Some(help) = stripped_bar
                .strip_prefix("Help:")
                .or_else(|| stripped_bar.strip_prefix("help:"))
            {
                let text = help.trim();
                if !text.is_empty() {
                    helps.push(text.to_string());
                }
                continue;
            }

            // 3. Ariadne inline label pointer: `╰── msg`, `├── msg`, `\`-- msg`, `|-- msg`
            if let Some(label_msg) = parse_ariadne_label_line(stripped_bar) {
                if let Some(ref sp) = current_span {
                    let is_primary = !seen_primary_label;
                    seen_primary_label = true;
                    labels.push(StructuredLabel {
                        span: sp.clone(),
                        message: label_msg,
                        level: if is_primary {
                            severity.to_string()
                        } else {
                            "note".to_string()
                        },
                        is_primary,
                    });
                }
                continue;
            }

            // 4. Plain-format indented label: `file:line:col: error: msg` / `note: msg` / `warning: msg`
            if let Some((sp, lvl, msg)) = parse_plain_label_line(line) {
                if primary_span.is_none() {
                    primary_span = Some(sp.clone());
                }
                let is_primary = !seen_primary_label && lvl == severity;
                if is_primary {
                    seen_primary_label = true;
                }
                labels.push(StructuredLabel {
                    span: sp,
                    message: msg,
                    level: lvl.to_string(),
                    is_primary,
                });
                continue;
            }
        }

        let stage = code_num.map(stage_for_code).unwrap_or("general");

        Self {
            code,
            code_num,
            stage,
            severity,
            message,
            primary_span,
            labels,
            notes,
            helps,
            suggestions: Vec::new(),
            rendered: if clean.is_empty() { None } else { Some(clean) },
        }
    }

    /// Encode this diagnostic as a compact RFC 8259 JSON object string.
    pub fn to_json_string(&self) -> String {
        let mut out = String::with_capacity(256);
        self.write_json_to(&mut out);
        out
    }

    pub(crate) fn write_json_to(&self, out: &mut String) {
        out.push_str("{\"code\":");
        match &self.code {
            Some(c) => write_json_escaped(out, c),
            None => out.push_str("null"),
        }
        out.push_str(",\"code_num\":");
        match self.code_num {
            Some(n) => {
                let _ = write!(out, "{n}");
            }
            None => out.push_str("null"),
        }
        out.push_str(",\"stage\":");
        write_json_escaped(out, self.stage);
        out.push_str(",\"severity\":");
        write_json_escaped(out, self.severity);
        out.push_str(",\"message\":");
        write_json_escaped(out, &self.message);
        out.push_str(",\"primary_span\":");
        match &self.primary_span {
            Some(sp) => sp.write_json_to(out),
            None => out.push_str("null"),
        }
        out.push_str(",\"labels\":[");
        for (i, label) in self.labels.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            label.write_json_to(out);
        }
        out.push_str("],\"notes\":[");
        for (i, note) in self.notes.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            write_json_escaped(out, note);
        }
        out.push_str("],\"helps\":[");
        for (i, help) in self.helps.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            write_json_escaped(out, help);
        }
        out.push_str("],\"suggestions\":[");
        for (i, suggestion) in self.suggestions.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            suggestion.write_json_to(out);
        }
        out.push_str("],\"rendered\":");
        match &self.rendered {
            Some(r) => write_json_escaped(out, r),
            None => out.push_str("null"),
        }
        out.push('}');
    }
}

/// Remove ANSI CSI escape sequences (e.g. `\x1b[31m`, `\x1b[0m`) from `s`.
pub fn strip_ansi_escapes(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' {
            if chars.peek() == Some(&'[') {
                chars.next();
                for c in chars.by_ref() {
                    if ('@'..='~').contains(&c) {
                        break;
                    }
                }
            }
        } else {
            out.push(ch);
        }
    }
    out
}

struct ParsedHeader {
    severity: &'static str,
    code: Option<String>,
    code_num: Option<u32>,
    message: String,
    span: Option<StructuredSpan>,
}

fn parse_header_line(line: &str) -> Option<ParsedHeader> {
    // Case 1: Ariadne style `[E6012] Error: message` or `[W4001] Warning: message`
    if let Some(after_open) = line.strip_prefix('[')
        && let Some((raw_code, rest)) = after_open.split_once(']')
    {
        let (code, code_num) = parse_code_token(raw_code.trim());
        if code.is_some() {
            let rest = rest.trim_start();
            if let Some((sev, msg)) = split_severity_prefix(rest) {
                return Some(ParsedHeader {
                    severity: sev,
                    code,
                    code_num,
                    message: msg.to_string(),
                    span: None,
                });
            }
        }
    }

    // Case 2: Optional leading `file:line:col: ` followed by `error[E6012]: message`
    let (leading_span, remainder) = split_leading_file_span(line);

    if let Some((sev, after_sev)) = split_severity_word(remainder) {
        let after_sev = after_sev.trim_start();
        if let Some(after_open) = after_sev.strip_prefix('[')
            && let Some((raw_code, rest)) = after_open.split_once(']')
        {
            let (code, code_num) = parse_code_token(raw_code.trim());
            let msg = rest.trim_start().strip_prefix(':').unwrap_or(rest).trim();
            return Some(ParsedHeader {
                severity: sev,
                code,
                code_num,
                message: msg.to_string(),
                span: leading_span,
            });
        }
        if let Some(msg) = after_sev.strip_prefix(':') {
            return Some(ParsedHeader {
                severity: sev,
                code: None,
                code_num: None,
                message: msg.trim().to_string(),
                span: leading_span,
            });
        }
    }

    // Case 3: Leading `file:line:col: <message>` without explicit severity keyword
    if let Some(sp) = leading_span {
        return Some(ParsedHeader {
            severity: "error",
            code: None,
            code_num: None,
            message: remainder.trim().to_string(),
            span: Some(sp),
        });
    }

    None
}

fn parse_code_token(tok: &str) -> (Option<String>, Option<u32>) {
    let tok = tok.trim();
    if tok.len() >= 2 {
        let mut chars = tok.chars();
        let first = chars.next().unwrap_or('\0');
        let rest = chars.as_str();
        if matches!(first, 'E' | 'W' | 'e' | 'w')
            && !rest.is_empty()
            && rest.chars().all(|c| c.is_ascii_digit())
            && let Ok(num) = rest.parse::<u32>()
        {
            let prefix = first.to_ascii_uppercase();
            return (Some(format!("{prefix}{num:04}")), Some(num));
        }
    }
    if !tok.is_empty()
        && tok.chars().all(|c| c.is_ascii_digit())
        && let Ok(num) = tok.parse::<u32>()
    {
        return (Some(format!("E{num:04}")), Some(num));
    }
    (None, None)
}

fn split_severity_prefix(s: &str) -> Option<(&'static str, &str)> {
    let (sev, rest) = split_severity_word(s)?;
    let msg = rest.trim_start().strip_prefix(':')?.trim();
    Some((sev, msg))
}

fn split_severity_word(s: &str) -> Option<(&'static str, &str)> {
    let candidates: &[(&str, &str)] = &[
        ("Error", "error"),
        ("error", "error"),
        ("ERROR", "error"),
        ("Warning", "warning"),
        ("warning", "warning"),
        ("WARNING", "warning"),
        ("Advice", "note"),
        ("Note", "note"),
        ("note", "note"),
        ("Help", "help"),
        ("help", "help"),
    ];
    for &(prefix, canonical) in candidates {
        if let Some(rest) = s.strip_prefix(prefix) {
            if rest.is_empty()
                || rest.starts_with(':')
                || rest.starts_with('[')
                || rest.starts_with(' ')
            {
                return Some((canonical, rest));
            }
        }
    }
    None
}

fn parse_file_line_col(spec: &str) -> Option<StructuredSpan> {
    // Parse `file:line:col` from the right so Windows drive letters or colons in paths work.
    let (before_col, col_str) = spec.rsplit_once(':')?;
    let (file_part, line_str) = before_col.rsplit_once(':')?;
    let file = file_part.trim();
    if file.is_empty() {
        return None;
    }
    let line: usize = line_str.trim().parse().ok()?;
    let col: usize = col_str.trim().parse().ok()?;
    if line == 0 || col == 0 {
        return None;
    }
    Some(StructuredSpan {
        file: file.to_string(),
        line,
        col,
        end_line: line,
        end_col: col,
        byte_start: 0,
        byte_end: 0,
    })
}

fn split_leading_file_span(line: &str) -> (Option<StructuredSpan>, &str) {
    // Look for `file:line:col: <rest>`
    let bytes = line.as_bytes();
    for (idx, &b) in bytes.iter().enumerate() {
        if b == b':' && bytes.get(idx + 1) == Some(&b' ') {
            let candidate = &line[..idx];
            if let Some(sp) = parse_file_line_col(candidate) {
                return (Some(sp), line[idx + 2..].trim_start());
            }
        }
    }
    (None, line)
}

fn parse_ariadne_span_header(line: &str) -> Option<StructuredSpan> {
    // Matches `╭─[path:line:col]`, `├─[path:line:col]`, `,-[path:line:col]`, `|-[path:line:col]`
    let start = line
        .find("─[")
        .map(|i| i + "─[".len())
        .or_else(|| line.find("-[").map(|i| i + "-[".len()))?;
    let rest = &line[start..];
    let end = rest.rfind(']')?;
    let inner = &rest[..end];
    parse_file_line_col(inner)
}

fn strip_leading_box_prefix(line: &str) -> &str {
    let mut s = line.trim_start();
    while let Some(rest) = s
        .strip_prefix('│')
        .or_else(|| s.strip_prefix('|'))
        .or_else(|| s.strip_prefix('·'))
    {
        s = rest.trim_start();
    }
    s
}

fn parse_ariadne_label_line(stripped: &str) -> Option<String> {
    // Matches `╰── message`, `├── message`, `` `-- message ``, `|-- message`
    let after_corner = stripped
        .strip_prefix("╰")
        .or_else(|| stripped.strip_prefix("├"))
        .or_else(|| stripped.strip_prefix("`"))?;
    let rest = after_corner.trim_start_matches(['─', '-', '┬', '┴', '┼', ' ']);
    if rest.is_empty() {
        return None;
    }
    // Filter out pure box-drawing footer lines like `───╯`
    if rest
        .chars()
        .all(|c| matches!(c, '─' | '-' | '╯' | '╰' | '│' | '|'))
    {
        return None;
    }
    Some(rest.trim().to_string())
}

fn parse_plain_label_line(line: &str) -> Option<(StructuredSpan, &'static str, String)> {
    let (Some(sp), rest) = split_leading_file_span(line) else {
        return None;
    };
    let (sev, msg) = split_severity_prefix(rest)?;
    Some((sp, sev, msg.to_string()))
}

fn write_json_escaped(out: &mut String, s: &str) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\x08' => out.push_str("\\b"),
            '\x0c' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{DiagnosticBuilder, ELAB_BASE, LEX_BASE, PARSE_BASE, VERIF_BASE};
    use rustc_span::{FileName, RealFileName, source_map::FilePathMapping};
    use std::path::PathBuf;

    #[test]
    fn stage_for_code_maps_all_ranges() {
        assert_eq!(stage_for_code(1000), "lex");
        assert_eq!(stage_for_code(1999), "lex");
        assert_eq!(stage_for_code(2000), "parse");
        assert_eq!(stage_for_code(2999), "parse");
        assert_eq!(stage_for_code(3000), "macro");
        assert_eq!(stage_for_code(4000), "resolve");
        assert_eq!(stage_for_code(5000), "lowering");
        assert_eq!(stage_for_code(6000), "elab");
        assert_eq!(stage_for_code(7000), "verify");
        assert_eq!(stage_for_code(8000), "backend");
        assert_eq!(stage_for_code(42), "general");
        assert_eq!(stage_for_code(9001), "general");
    }

    #[test]
    fn structured_diagnostics_extracts_1_based_spans_and_metadata() {
        let map = SourceMap::new(FilePathMapping::empty());
        let src = "fn main() {\n    let x: u32 = true;\n}\n";
        let sf = map.new_source_file(
            FileName::Real(RealFileName::LocalPath(PathBuf::from("src/main.fl"))),
            src.into(),
        );
        // `true` starts at line 2, col 18 (0-based byte 29..33)
        let true_offset = src.find("true").unwrap() as u32;
        let true_span = Span::new(
            sf.start_pos + BytePos(true_offset),
            sf.start_pos + BytePos(true_offset + 4),
        );
        let ty_offset = src.find("u32").unwrap() as u32;
        let ty_span = Span::new(
            sf.start_pos + BytePos(ty_offset),
            sf.start_pos + BytePos(ty_offset + 3),
        );

        let ctx = DiagnosticContext::new_silent(&map);
        ctx.error("mismatched types".into())
            .with_code(ELAB_BASE + 12)
            .with_primary_label(true_span, "expected `u32`, found `bool`".into())
            .with_note_label(ty_span, "expected due to this annotation".into())
            .with_note("boolean values do not coerce to integers".into())
            .with_help("use `1` instead of `true`".into())
            .emit(&ctx);

        let structured = ctx.structured_diagnostics();
        assert_eq!(structured.len(), 1);
        let d = &structured[0];
        assert_eq!(d.code.as_deref(), Some("E6012"));
        assert_eq!(d.code_num, Some(6012));
        assert_eq!(d.stage, "elab");
        assert_eq!(d.severity, "error");
        assert_eq!(d.message, "mismatched types");

        let sp = d.primary_span.as_ref().expect("primary span");
        assert_eq!(sp.file, "src/main.fl");
        assert_eq!(sp.line, 2);
        assert_eq!(sp.col, 18);
        assert_eq!(sp.end_line, 2);
        assert_eq!(sp.end_col, 22);
        assert_eq!(sp.byte_start, true_offset);
        assert_eq!(sp.byte_end, true_offset + 4);

        assert_eq!(d.labels.len(), 2);
        assert!(d.labels[0].is_primary);
        assert_eq!(d.labels[0].level, "error");
        assert!(!d.labels[1].is_primary);
        assert_eq!(d.labels[1].level, "note");
        assert_eq!(d.labels[1].span.line, 2);
        assert_eq!(d.labels[1].span.col, 12);

        assert_eq!(d.notes, vec!["boolean values do not coerce to integers"]);
        assert_eq!(d.helps, vec!["use `1` instead of `true`"]);

        let rendered = d.rendered.as_deref().expect("rendered text");
        assert!(rendered.contains("[E6012]"), "{rendered}");
        assert!(!rendered.contains('\x1b'));

        let json = d.to_json_string();
        assert!(json.contains("\"code\":\"E6012\""), "{json}");
        assert!(json.contains("\"stage\":\"elab\""), "{json}");
        assert!(json.contains("\"line\":2,\"col\":18"), "{json}");
    }

    #[test]
    fn from_rendered_text_roundtrips_ariadne_and_plain_outputs() {
        let map = SourceMap::new(FilePathMapping::empty());
        let src = "fn demo() {\n    let a = 1;\n}\n";
        let sf = map.new_source_file(
            FileName::Real(RealFileName::LocalPath(PathBuf::from("demo.fl"))),
            src.into(),
        );
        let a_off = src.find('a').unwrap() as u32;
        let span = Span::new(
            sf.start_pos + BytePos(a_off),
            sf.start_pos + BytePos(a_off + 1),
        );

        let ctx = DiagnosticContext::new_silent(&map);
        let diag = DiagnosticBuilder::warning("unused variable `a`".into())
            .with_code(VERIF_BASE + 1)
            .with_primary_label(span, "declared here".into())
            .with_note("local bindings must be read or prefixed with `_`".into())
            .with_help("rename to `_a`".into())
            .build();
        let rendered = ctx.render_to_plain_string(&diag);

        let parsed = StructuredDiagnostic::from_rendered_text(&rendered);
        assert_eq!(parsed.severity, "warning");
        assert_eq!(parsed.code.as_deref(), Some("W7001"));
        assert_eq!(parsed.code_num, Some(7001));
        assert_eq!(parsed.stage, "verify");
        assert_eq!(parsed.message, "unused variable `a`");
        let sp = parsed.primary_span.as_ref().expect("parsed span");
        assert_eq!(sp.file, "demo.fl");
        assert_eq!(sp.line, 2);
        assert_eq!(sp.col, 9);
        assert_eq!(
            parsed.notes,
            vec!["local bindings must be read or prefixed with `_`"]
        );
        assert_eq!(parsed.helps, vec!["rename to `_a`"]);

        // Also test plain diagnostic string with ANSI escape codes
        let ansi = "\x1b[31merror[E1001]\x1b[0m: unterminated string\n  src/a.fl:4:12: error: starts here\n  help: add closing quote";
        let parsed_plain = StructuredDiagnostic::from_rendered_text(ansi);
        assert_eq!(parsed_plain.severity, "error");
        assert_eq!(parsed_plain.code.as_deref(), Some("E1001"));
        assert_eq!(parsed_plain.code_num, Some(LEX_BASE + 1));
        assert_eq!(parsed_plain.stage, "lex");
        assert_eq!(parsed_plain.message, "unterminated string");
        assert_eq!(parsed_plain.primary_span.as_ref().unwrap().file, "src/a.fl");
        assert_eq!(parsed_plain.primary_span.as_ref().unwrap().line, 4);
        assert_eq!(parsed_plain.primary_span.as_ref().unwrap().col, 12);
        assert_eq!(parsed_plain.helps, vec!["add closing quote"]);

        // Test plain with leading file:line:col:
        let leading = "lib/foo.fl:7:3: error[E2006]: use `.` instead of `::`";
        let parsed_lead = StructuredDiagnostic::from_rendered_text(leading);
        assert_eq!(parsed_lead.code.as_deref(), Some("E2006"));
        assert_eq!(parsed_lead.code_num, Some(PARSE_BASE + 6));
        assert_eq!(parsed_lead.stage, "parse");
        assert_eq!(parsed_lead.primary_span.as_ref().unwrap().line, 7);
        assert_eq!(parsed_lead.primary_span.as_ref().unwrap().col, 3);
    }

    #[test]
    fn dummy_span_produces_none_primary_span_without_panicking() {
        let map = SourceMap::new(FilePathMapping::empty());
        let _ = map.new_source_file(FileName::Custom("pad".into()), " ".into());
        let ctx = DiagnosticContext::new_silent(&map);
        ctx.error("standalone error".into())
            .with_primary_span(DUMMY_SP)
            .with_note_label(DUMMY_SP, "synthetic label".into())
            .emit(&ctx);

        let structured = ctx.structured_diagnostics();
        assert_eq!(structured.len(), 1);
        assert!(structured[0].primary_span.is_none());
        assert!(structured[0].labels.is_empty());
        assert_eq!(structured[0].notes, vec!["note: synthetic label"]);
    }
}
