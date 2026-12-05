//! Source-rendered diagnostics for elaboration and program verification errors.
use diagnostic::{DiagnosticBuilder, DiagnosticContext};
use elaboration::program::{CallSourceLocator, DiagnosticNote, Error as ElaborationError};
use nir::program::{ExpansionSource, SourceRange};
use rustc_span::{
    BytePos, FileName, FileNameDisplayPreference, RealFileName, SourceMap, Span,
    source_map::FilePathMapping,
};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

static EMITTED_ANY_ERROR_DIAGNOSTIC: AtomicBool = AtomicBool::new(false);

/// Reset the per-process flag tracking whether an Ariadne error diagnostic has
/// already been rendered to stderr. Called by the CLI binary before executing a
/// command.
pub fn reset_emitted_diagnostic() {
    EMITTED_ANY_ERROR_DIAGNOSTIC.store(false, Ordering::SeqCst);
}

/// Record that at least one Ariadne error diagnostic was rendered to stderr.
pub(crate) fn record_emitted_diagnostic() {
    EMITTED_ANY_ERROR_DIAGNOSTIC.store(true, Ordering::SeqCst);
}

/// Return `true` when at least one Ariadne error diagnostic has already been
/// emitted to stderr since the last reset.
pub fn has_emitted_diagnostic() -> bool {
    EMITTED_ANY_ERROR_DIAGNOSTIC.load(Ordering::SeqCst)
}

/// Format a `DiagnosticContext` failure summary for library callers and record
/// that Ariadne error diagnostics were already emitted when `diag_ctx` holds
/// errors.
pub(crate) fn failure_summary(diag_ctx: &DiagnosticContext<'_>, stage: &str) -> String {
    if diag_ctx.has_errors() {
        record_emitted_diagnostic();
    }
    diag_ctx.failure_summary(stage)
}

/// Recover the originating source location when `range` identifies a hygienic expansion.
pub(crate) fn unwind_source(range: SourceRange, expansions: &[ExpansionSource]) -> SourceRange {
    if expansions.is_empty() {
        range
    } else {
        range.original(expansions).unwrap_or(range)
    }
}

/// Map a resolved `SourceRange` onto an existing `rustc_span::SourceMap` when its byte
/// offsets lie within a loaded file that carries source text.
pub(crate) fn span_in_source_map(source_map: &SourceMap, range: SourceRange) -> Option<Span> {
    if range.expansion_index().is_some()
        || range.start > range.end
        || (range.start == 0 && range.end == 0)
    {
        return None;
    }
    let fits = source_map.files().iter().any(|file| {
        file.src.as_ref().is_some_and(|src| {
            let start = file.start_pos.0;
            let end = start.saturating_add(src.len() as u32);
            start <= range.start && range.end <= end
        })
    });
    fits.then(|| Span::new(BytePos(range.start), BytePos(range.end)))
}

#[derive(Clone, Debug)]
struct ResolvedLocation {
    file: String,
    line: usize,
    col: usize,
    snippet: Option<String>,
}

impl ResolvedLocation {
    fn file_line_col(&self) -> String {
        format!("{}:{}:{}", self.file, self.line, self.col)
    }

    fn inline_snippet(&self) -> String {
        self.snippet
            .as_deref()
            .map(|s| format!(" `{s}`"))
            .unwrap_or_default()
    }
}

fn filter_inline_snippet(raw: &str) -> Option<String> {
    (!raw.is_empty() && !raw.contains('\n') && raw.len() <= 120).then(|| raw.to_string())
}

fn resolve_in_source_map(
    source_map: &SourceMap,
    range: SourceRange,
) -> Option<(Span, ResolvedLocation)> {
    let span = span_in_source_map(source_map, range)?;
    let loc = source_map.lookup_char_pos(span.lo());
    let file = loc
        .file
        .name
        .display(FileNameDisplayPreference::Local)
        .to_string();
    let snippet = source_map
        .span_to_snippet(span)
        .ok()
        .and_then(|s| filter_inline_snippet(&s));
    Some((
        span,
        ResolvedLocation {
            file,
            line: loc.line,
            col: loc.col.0 + 1,
            snippet,
        },
    ))
}

fn resolve_in_locator(
    locator: &CallSourceLocator,
    range: SourceRange,
) -> Option<(usize, ResolvedLocation)> {
    if range.expansion_index().is_some()
        || range.start > range.end
        || (range.start == 0 && range.end == 0)
    {
        return None;
    }
    let (file_idx, sf) = locator.files.iter().enumerate().find(|(_, file)| {
        file.src.is_some() && file.start_pos <= range.start && range.end <= file.end_pos
    })?;
    let src = sf.src.as_deref()?;
    let lines = sf.lines();
    let line = lines.partition_point(|&start| start <= range.start).max(1);
    let line_start = lines.get(line - 1).copied().unwrap_or(sf.start_pos);
    let rel_line = line_start.saturating_sub(sf.start_pos) as usize;
    let rel_lo = range.start.saturating_sub(sf.start_pos) as usize;
    let rel_hi = range.end.saturating_sub(sf.start_pos) as usize;
    let col = src.get(rel_line..rel_lo).map_or_else(
        || (range.start.saturating_sub(line_start) + 1) as usize,
        |slice| slice.chars().count() + 1,
    );
    let snippet = src.get(rel_lo..rel_hi).and_then(filter_inline_snippet);
    Some((
        file_idx,
        ResolvedLocation {
            file: sf.name.clone(),
            line,
            col,
            snippet,
        },
    ))
}

#[allow(clippy::too_many_arguments)]
fn emit_with_locator(
    locator: &CallSourceLocator,
    code: Option<u32>,
    primary: Option<SourceRange>,
    headline: &str,
    primary_label: Option<&str>,
    notes: &[(Option<SourceRange>, String)],
    helps: &[String],
) {
    let mut needed_files: Vec<usize> = Vec::new();
    let primary_idx = primary
        .and_then(|r| resolve_in_locator(locator, r))
        .map(|(idx, _)| {
            needed_files.push(idx);
            idx
        });
    let mut note_indices: Vec<Option<usize>> = Vec::with_capacity(notes.len());
    for (range, _) in notes {
        let idx = range
            .and_then(|r| resolve_in_locator(locator, r))
            .map(|(idx, _)| {
                if !needed_files.contains(&idx) {
                    needed_files.push(idx);
                }
                idx
            });
        note_indices.push(idx);
    }
    if primary_idx.is_none() && note_indices.iter().all(Option::is_none) {
        return;
    }

    let temp_sm = SourceMap::new(FilePathMapping::empty());
    // Reserve BytePos(0)..BytePos(1) so zero-width spans at byte 0 never become DUMMY_SP.
    let _ = temp_sm.new_source_file(FileName::Custom("dummy".into()), " ".into());
    let mut mapped_starts: Vec<(usize, u32, u32)> = Vec::with_capacity(needed_files.len());
    for idx in needed_files {
        let sf = &locator.files[idx];
        let Some(src) = sf.src.as_deref() else {
            continue;
        };
        let loaded = temp_sm.new_source_file(
            FileName::Real(RealFileName::LocalPath(PathBuf::from(&sf.name))),
            src.to_string(),
        );
        mapped_starts.push((idx, sf.start_pos, loaded.start_pos.0));
    }

    let map_span = |range: SourceRange, idx: usize| -> Option<Span> {
        let (_, orig_start, new_start) = mapped_starts.iter().find(|(i, _, _)| *i == idx)?;
        let rel_lo = range.start.saturating_sub(*orig_start);
        let rel_hi = range.end.saturating_sub(*orig_start);
        Some(Span::new(
            BytePos(new_start.saturating_add(rel_lo)),
            BytePos(new_start.saturating_add(rel_hi)),
        ))
    };

    let mut builder = DiagnosticBuilder::error(headline.to_string());
    if let Some(c) = code {
        builder = builder.with_code(c);
    }
    if let (Some(range), Some(idx)) = (primary, primary_idx)
        && let Some(span) = map_span(range, idx)
    {
        builder = builder.with_primary_label(span, primary_label.unwrap_or("").to_string());
    }
    for ((range, msg), maybe_idx) in notes.iter().zip(note_indices) {
        if let (Some(range), Some(idx)) = (range, maybe_idx)
            && let Some(span) = map_span(*range, idx)
        {
            builder = builder.with_note_label(span, msg.clone());
            continue;
        }
        builder = builder.with_note(msg.clone());
    }
    for help in helps {
        builder = builder.with_help(help.clone());
    }
    let diag_ctx = DiagnosticContext::new(&temp_sm);
    builder.emit(&diag_ctx);
    record_emitted_diagnostic();
}

#[allow(clippy::too_many_arguments)]
fn emit_with_context(
    diag_ctx: &DiagnosticContext<'_>,
    code: Option<u32>,
    primary: Option<SourceRange>,
    headline: &str,
    primary_label: Option<&str>,
    notes: &[(Option<SourceRange>, String)],
    helps: &[String],
) {
    let sm = diag_ctx.source_map();
    let primary_span = primary.and_then(|r| span_in_source_map(sm, r));
    let mut note_spans: Vec<Option<Span>> = Vec::with_capacity(notes.len());
    for (range, _) in notes {
        note_spans.push(range.and_then(|r| span_in_source_map(sm, r)));
    }
    if primary_span.is_none() && note_spans.iter().all(Option::is_none) {
        return;
    }
    let mut builder = DiagnosticBuilder::error(headline.to_string());
    if let Some(c) = code {
        builder = builder.with_code(c);
    }
    if let Some(span) = primary_span {
        builder = builder.with_primary_label(span, primary_label.unwrap_or("").to_string());
    }
    for ((_, msg), maybe_span) in notes.iter().zip(note_spans) {
        if let Some(span) = maybe_span {
            builder = builder.with_note_label(span, msg.clone());
        } else {
            builder = builder.with_note(msg.clone());
        }
    }
    for help in helps {
        builder = builder.with_help(help.clone());
    }
    builder.emit(diag_ctx);
    record_emitted_diagnostic();
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum VerificationKind {
    FlowError,
    MoveError,
}

impl VerificationKind {
    fn tag(self) -> &'static str {
        match self {
            Self::FlowError => "flow-error",
            Self::MoveError => "move-error",
        }
    }
}

struct ParsedVerificationSexp<'a> {
    before: &'a str,
    kind: VerificationKind,
    source: SourceRange,
    reason: String,
    after: &'a str,
}

fn skip_ws(s: &str, mut i: usize) -> usize {
    let bytes = s.as_bytes();
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    i
}

fn parse_u32_token(s: &str, start: usize) -> Option<(u32, usize)> {
    let bytes = s.as_bytes();
    let mut i = start;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    if i == start {
        return None;
    }
    let val = s[start..i].parse::<u32>().ok()?;
    Some((val, i))
}

fn parse_balanced_sexp(s: &str, start: usize) -> Option<usize> {
    let bytes = s.as_bytes();
    if bytes.get(start) != Some(&b'(') {
        return None;
    }
    let mut depth = 0usize;
    let mut i = start;
    let mut in_string = false;
    let mut escaped = false;
    while i < bytes.len() {
        let b = bytes[i];
        if in_string {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_string = false;
            }
            i += 1;
            continue;
        }
        match b {
            b'"' => in_string = true,
            b'(' => depth += 1,
            b')' => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some(i + 1);
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

fn parse_string_literal(s: &str, start: usize) -> Option<(String, usize)> {
    let bytes = s.as_bytes();
    if bytes.get(start) != Some(&b'"') {
        return None;
    }
    let mut i = start + 1;
    let mut out = String::new();
    while i < bytes.len() {
        let rest = &s[i..];
        let ch = rest.chars().next()?;
        if ch == '"' {
            return Some((out, i + 1));
        }
        if ch == '\\' {
            i += 1;
            let esc = s[i..].chars().next()?;
            match esc {
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                '\\' => out.push('\\'),
                '"' => out.push('"'),
                '\'' => out.push('\''),
                '0' => out.push('\0'),
                other => {
                    out.push('\\');
                    out.push(other);
                }
            }
            i += esc.len_utf8();
        } else {
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    None
}

fn parse_source_field(s: &str, start: usize) -> Option<(SourceRange, usize)> {
    let s_rest = s.get(start..)?;
    if !s_rest.starts_with("(source ") {
        return None;
    }
    let mut i = skip_ws(s, start + "(source ".len());
    let range = if s[i..].starts_with("(source ") {
        let inner = skip_ws(s, i + "(source ".len());
        let (lo, next) = parse_u32_token(s, inner)?;
        let next = skip_ws(s, next);
        let (hi, next) = parse_u32_token(s, next)?;
        let next = skip_ws(s, next);
        if s.as_bytes().get(next) != Some(&b')') {
            return None;
        }
        i = next + 1;
        SourceRange { start: lo, end: hi }
    } else if s[i..].starts_with("(generated-source ") {
        let inner = skip_ws(s, i + "(generated-source ".len());
        let (idx, next) = parse_u32_token(s, inner)?;
        let next = skip_ws(s, next);
        if s.as_bytes().get(next) != Some(&b')') {
            return None;
        }
        i = next + 1;
        SourceRange::generated(idx)
    } else {
        let (lo, next) = parse_u32_token(s, i)?;
        let next = skip_ws(s, next);
        let (hi, next) = parse_u32_token(s, next)?;
        i = next;
        SourceRange { start: lo, end: hi }
    };
    i = skip_ws(s, i);
    if s.as_bytes().get(i) != Some(&b')') {
        return None;
    }
    Some((range, i + 1))
}

fn parse_reason_field(s: &str, start: usize) -> Option<(String, usize)> {
    let s_rest = s.get(start..)?;
    if !s_rest.starts_with("(reason ") {
        return None;
    }
    let inner = skip_ws(s, start + "(reason ".len());
    let (reason, after_val) = if s.as_bytes().get(inner) == Some(&b'"') {
        parse_string_literal(s, inner)?
    } else if s[inner..].starts_with("(string ") {
        let str_start = skip_ws(s, inner + "(string ".len());
        let (unquoted, after_str) = parse_string_literal(s, str_start)?;
        let after_str_ws = skip_ws(s, after_str);
        if s.as_bytes().get(after_str_ws) != Some(&b')') {
            return None;
        }
        (unquoted, after_str_ws + 1)
    } else if s.as_bytes().get(inner) == Some(&b'(') {
        let end = parse_balanced_sexp(s, inner)?;
        (s[inner..end].to_string(), end)
    } else {
        let bytes = s.as_bytes();
        let mut end = inner;
        while end < bytes.len() && !bytes[end].is_ascii_whitespace() && bytes[end] != b')' {
            end += 1;
        }
        if end == inner {
            return None;
        }
        (s[inner..end].to_string(), end)
    };
    let after_ws = skip_ws(s, after_val);
    if s.as_bytes().get(after_ws) != Some(&b')') {
        return None;
    }
    Some((reason, after_ws + 1))
}

fn parse_verification_sexp(input: &str) -> Option<ParsedVerificationSexp<'_>> {
    let flow_pos = input.find("(flow-error ");
    let move_pos = input.find("(move-error ");
    let (pos, kind, head_len) = match (flow_pos, move_pos) {
        (Some(f), Some(m)) if f <= m => (f, VerificationKind::FlowError, "(flow-error ".len()),
        (Some(_), Some(m)) => (m, VerificationKind::MoveError, "(move-error ".len()),
        (Some(f), None) => (f, VerificationKind::FlowError, "(flow-error ".len()),
        (None, Some(m)) => (m, VerificationKind::MoveError, "(move-error ".len()),
        (None, None) => return None,
    };
    let mut i = skip_ws(input, pos + head_len);
    let (source, next) = parse_source_field(input, i)?;
    i = skip_ws(input, next);
    let (reason, next) = parse_reason_field(input, i)?;
    i = skip_ws(input, next);
    if input.as_bytes().get(i) != Some(&b')') {
        return None;
    }
    Some(ParsedVerificationSexp {
        before: &input[..pos],
        kind,
        source,
        reason,
        after: &input[i + 1..],
    })
}

fn unquote_reason_display(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.starts_with('"')
        && let Some((unquoted, end)) = parse_string_literal(trimmed, 0)
        && end == trimmed.len()
    {
        return unquoted;
    }
    trimmed.to_string()
}

fn format_source_fallback(range: SourceRange) -> String {
    if let Some(idx) = range.expansion_index() {
        format!("(generated-source {idx})")
    } else {
        format!("(source {}..{})", range.start, range.end)
    }
}

fn resolve_location(
    range: SourceRange,
    source_map: Option<&SourceMap>,
    locator: Option<&CallSourceLocator>,
) -> Option<ResolvedLocation> {
    if let Some(sm) = source_map
        && let Some((_, loc)) = resolve_in_source_map(sm, range)
    {
        return Some(loc);
    }
    if let Some(loc) = locator
        && let Some((_, resolved)) = resolve_in_locator(loc, range)
    {
        return Some(resolved);
    }
    None
}

struct ClassifiedVerification {
    code: u32,
    headline: String,
    primary_label: String,
    notes: Vec<(Option<SourceRange>, String)>,
    helps: Vec<String>,
}

fn clean_move_primary_label(label: String) -> String {
    if let Some(pos) = label.find(" (owned-place ") {
        let prefix = label[..pos].trim();
        if prefix == "use of unavailable value" {
            return "this value has already been moved or is unavailable".to_string();
        }
        return prefix.to_string();
    }
    label
}

fn classify_parsed_verification(
    kind: VerificationKind,
    source: SourceRange,
    reason: &str,
) -> ClassifiedVerification {
    match kind {
        VerificationKind::MoveError => {
            let err = elaboration::verification::moves::Error {
                source,
                reason: reason.to_string(),
            };
            ClassifiedVerification {
                code: err.error_code(),
                headline: err.headline(),
                primary_label: clean_move_primary_label(err.primary_label()),
                notes: Vec::new(),
                helps: err.helps(),
            }
        }
        VerificationKind::FlowError => {
            use elaboration::verification::flow::{Error as FlowError, Reason};
            let clean_reason = unquote_reason_display(reason);
            let mapped = if clean_reason.contains("machine arithmetic range is not proven") {
                Some(Reason::MissingMachineProof)
            } else if clean_reason.contains("integer divisor is not proven nonzero") {
                Some(Reason::MissingDivisionProof)
            } else if clean_reason.contains("BitVec index is not proven in bounds") {
                Some(Reason::MissingBitIndexProof)
            } else if clean_reason.contains("BitVec slice bounds or constant width are not proven")
            {
                Some(Reason::MissingBitWindowProof)
            } else if clean_reason.contains("program precondition is not proven") {
                Some(Reason::MissingPreconditionProof)
            } else if clean_reason.contains("program postcondition is not proven") {
                Some(Reason::MissingPostconditionProof)
            } else if clean_reason.contains("assertion is not proven") {
                Some(Reason::MissingAssertionProof)
            } else if clean_reason.contains("loop invariant is not proven") {
                Some(Reason::MissingInvariantProof)
            } else if clean_reason.contains("termination decreases measure is not proven") {
                Some(Reason::MissingTerminationProof)
            } else if clean_reason == "unsupported-construct" {
                Some(Reason::Unsupported)
            } else if clean_reason == "depth-limit" {
                Some(Reason::DepthLimit)
            } else if clean_reason == "invalid-signature" {
                Some(Reason::InvalidSignature)
            } else {
                None
            };
            if let Some(flow_reason) = mapped {
                let err = FlowError {
                    source,
                    reason: flow_reason,
                };
                ClassifiedVerification {
                    code: err.error_code(),
                    headline: err.headline(),
                    primary_label: err.primary_label(),
                    notes: err.notes().into_iter().map(|n| (None, n)).collect(),
                    helps: err.helps(),
                }
            } else {
                ClassifiedVerification {
                    code: 7010,
                    headline: "static flow verification failed".to_string(),
                    primary_label: clean_reason,
                    notes: Vec::new(),
                    helps: Vec::new(),
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_diagnostic(
    code: Option<u32>,
    primary: Option<SourceRange>,
    headline: &str,
    primary_label: Option<&str>,
    notes: &[(Option<SourceRange>, String)],
    helps: &[String],
    diag_ctx: Option<&DiagnosticContext<'_>>,
    source_map: Option<&SourceMap>,
    locator: Option<&CallSourceLocator>,
) {
    if let Some(ctx) = diag_ctx {
        emit_with_context(ctx, code, primary, headline, primary_label, notes, helps);
        return;
    }
    if let Some(sm) = source_map {
        let ctx = DiagnosticContext::new(sm);
        emit_with_context(&ctx, code, primary, headline, primary_label, notes, helps);
        return;
    }
    if let Some(loc) = locator {
        emit_with_locator(loc, code, primary, headline, primary_label, notes, helps);
    }
}

/// Emit an Ariadne diagnostic (when `diag_ctx` resolves the primary or note spans) and
/// format an elaboration error with `file:line:col` instead of raw byte offsets.
pub(crate) fn emit_and_format_elaboration_error(
    diag_ctx: &DiagnosticContext<'_>,
    prefix: &str,
    error: &ElaborationError,
    expansions: &[ExpansionSource],
) -> String {
    let sm = diag_ctx.source_map();
    if let Some(parsed) = parse_verification_sexp(&error.message) {
        let unwound = unwind_source(parsed.source, expansions);
        let classified = classify_parsed_verification(parsed.kind, unwound, &parsed.reason);
        let mut note_items: Vec<(Option<SourceRange>, String)> = error
            .notes
            .iter()
            .map(|n| (Some(unwind_source(n.source, expansions)), n.message.clone()))
            .collect();
        note_items.extend(classified.notes);
        let helps = if error.helps.is_empty() {
            classified.helps
        } else {
            error.helps.clone()
        };
        emit_with_context(
            diag_ctx,
            error.code.or(Some(classified.code)),
            Some(unwound),
            &classified.headline,
            error
                .primary_label
                .as_deref()
                .or(Some(&classified.primary_label)),
            &note_items,
            &helps,
        );
        let text_headline = format!("{}: {}", parsed.kind.tag(), parsed.reason);
        let mut out = if let Some((_, loc)) = resolve_in_source_map(sm, unwound) {
            format!(
                "{prefix}: {}: {}{}{}{}",
                loc.file_line_col(),
                parsed.before,
                text_headline,
                loc.inline_snippet(),
                parsed.after
            )
        } else {
            format!(
                "{prefix}: {}{} {} {}{}",
                parsed.before,
                parsed.kind.tag(),
                parsed.reason,
                format_source_fallback(unwound),
                parsed.after
            )
        };
        append_formatted_notes(&mut out, &error.notes, expansions, Some(sm), None);
        append_formatted_helps(&mut out, &error.helps);
        return out;
    }

    let primary = unwind_source(error.source, expansions);
    let note_items: Vec<(Option<SourceRange>, String)> = error
        .notes
        .iter()
        .map(|n| (Some(unwind_source(n.source, expansions)), n.message.clone()))
        .collect();
    emit_with_context(
        diag_ctx,
        error.code,
        Some(primary),
        &error.message,
        error.primary_label.as_deref(),
        &note_items,
        &error.helps,
    );

    let mut out = if let Some((_, loc)) = resolve_in_source_map(sm, primary) {
        format!(
            "{prefix}: {}: {}{}",
            loc.file_line_col(),
            error.message,
            loc.inline_snippet()
        )
    } else {
        format!(
            "{prefix}: {}..{}: {}",
            primary.start, primary.end, error.message
        )
    };
    append_formatted_notes(&mut out, &error.notes, expansions, Some(sm), None);
    append_formatted_helps(&mut out, &error.helps);
    out
}

fn append_formatted_notes(
    out: &mut String,
    notes: &[DiagnosticNote],
    expansions: &[ExpansionSource],
    source_map: Option<&SourceMap>,
    locator: Option<&CallSourceLocator>,
) {
    use std::fmt::Write as _;
    for note in notes {
        let unwound = unwind_source(note.source, expansions);
        if let Some(loc) = resolve_location(unwound, source_map, locator) {
            let _ = write!(
                out,
                "\n  note: {}: {}{}",
                loc.file_line_col(),
                note.message,
                loc.inline_snippet()
            );
        } else {
            let _ = write!(
                out,
                "\n  note: {}..{}: {}",
                unwound.start, unwound.end, note.message
            );
        }
    }
}

fn append_formatted_helps(out: &mut String, helps: &[String]) {
    use std::fmt::Write as _;
    for help in helps {
        let _ = write!(out, "\n  help: {help}");
    }
}

/// Emit an Ariadne diagnostic and return a `file:line:col` formatted `flow::Error` string.
pub(crate) fn emit_and_format_flow_error(
    prefix: &str,
    error: &elaboration::verification::flow::Error,
    expansions: &[ExpansionSource],
    locator: Option<&CallSourceLocator>,
    source_map: Option<&SourceMap>,
    diag_ctx: Option<&DiagnosticContext<'_>>,
) -> String {
    let unwound = unwind_source(error.source, expansions);
    let code = error.error_code();
    let headline = error.headline();
    let primary_label = error.primary_label();
    let notes: Vec<(Option<SourceRange>, String)> =
        error.notes().into_iter().map(|n| (None, n)).collect();
    let helps = error.helps();
    emit_diagnostic(
        Some(code),
        Some(unwound),
        &headline,
        Some(&primary_label),
        &notes,
        &helps,
        diag_ctx,
        source_map,
        locator,
    );
    let sm = diag_ctx.map(|c| c.source_map()).or(source_map);
    let reason = unquote_reason_display(&error.reason.to_string());
    let text_headline = format!("flow-error: {reason}");
    if let Some(loc) = resolve_location(unwound, sm, locator) {
        format!(
            "{prefix}: {}: {text_headline}{}",
            loc.file_line_col(),
            loc.inline_snippet()
        )
    } else {
        format!(
            "{prefix}: {text_headline} {}",
            format_source_fallback(unwound)
        )
    }
}

/// Emit an Ariadne diagnostic and return a `file:line:col` formatted `moves::Error` string.
pub(crate) fn emit_and_format_move_error(
    prefix: &str,
    error: &elaboration::verification::moves::Error,
    expansions: &[ExpansionSource],
    locator: Option<&CallSourceLocator>,
    source_map: Option<&SourceMap>,
    diag_ctx: Option<&DiagnosticContext<'_>>,
) -> String {
    let unwound = unwind_source(error.source, expansions);
    let code = error.error_code();
    let headline = error.headline();
    let primary_label = clean_move_primary_label(error.primary_label());
    let helps = error.helps();
    emit_diagnostic(
        Some(code),
        Some(unwound),
        &headline,
        Some(&primary_label),
        &[],
        &helps,
        diag_ctx,
        source_map,
        locator,
    );
    let sm = diag_ctx.map(|c| c.source_map()).or(source_map);
    let text_headline = format!("move-error: {}", error.reason);
    if let Some(loc) = resolve_location(unwound, sm, locator) {
        format!(
            "{prefix}: {}: {text_headline}{}",
            loc.file_line_col(),
            loc.inline_snippet()
        )
    } else {
        format!(
            "{prefix}: {text_headline} {}",
            format_source_fallback(unwound)
        )
    }
}

/// Format (and emit Ariadne when source text is available) string-encoded verification errors
/// returned by `cleanup`, `host`, or `execution`.
pub(crate) fn emit_and_format_verification_error(
    outer_prefix: Option<&str>,
    message: &str,
    expansions: &[ExpansionSource],
    locator: Option<&CallSourceLocator>,
    source_map: Option<&SourceMap>,
    diag_ctx: Option<&DiagnosticContext<'_>>,
) -> String {
    let sm = diag_ctx.map(|c| c.source_map()).or(source_map);
    if let Some(parsed) = parse_verification_sexp(message) {
        let unwound = unwind_source(parsed.source, expansions);
        let classified = classify_parsed_verification(parsed.kind, unwound, &parsed.reason);
        emit_diagnostic(
            Some(classified.code),
            Some(unwound),
            &classified.headline,
            Some(&classified.primary_label),
            &classified.notes,
            &classified.helps,
            diag_ctx,
            source_map,
            locator,
        );
        let text_headline = format!("{}: {}", parsed.kind.tag(), parsed.reason);
        let formatted_inner = if let Some(loc) = resolve_location(unwound, sm, locator) {
            format!(
                "{}{}: {}{}{}",
                parsed.before,
                loc.file_line_col(),
                text_headline,
                loc.inline_snippet(),
                parsed.after
            )
        } else {
            format!(
                "{}{} {} {}{}",
                parsed.before,
                text_headline,
                format_source_fallback(unwound),
                parsed.after,
                ""
            )
        };
        let trimmed = formatted_inner.trim_end();
        return match outer_prefix {
            Some(prefix) => format!("{prefix}: {trimmed}"),
            None => trimmed.to_string(),
        };
    }

    match outer_prefix {
        Some(prefix) => format!("{prefix}: {message}"),
        None => message.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unwind_and_parse_verification_sexps_preserve_keywords_and_reasons() {
        let flow = "(flow-error (source 12 20) (reason \"machine arithmetic range is not proven; add an earlier checked assumes or a stronger contract\"))";
        let parsed = parse_verification_sexp(flow).unwrap();
        assert_eq!(parsed.kind, VerificationKind::FlowError);
        assert_eq!(parsed.source, SourceRange { start: 12, end: 20 });
        assert!(
            parsed
                .reason
                .contains("machine arithmetic range is not proven")
        );

        let mv =
            "(move-error (source (source 40 48)) (reason \"use of moved value (NotPresent)\"))";
        let parsed = parse_verification_sexp(mv).unwrap();
        assert_eq!(parsed.kind, VerificationKind::MoveError);
        assert_eq!(parsed.source, SourceRange { start: 40, end: 48 });
        assert_eq!(parsed.reason, "use of moved value (NotPresent)");

        let generated_mv = "residual program contract: foo: (move-error (source (generated-source 0)) (reason \"double move\"))";
        let parsed = parse_verification_sexp(generated_mv).unwrap();
        assert_eq!(parsed.before, "residual program contract: foo: ");
        assert_eq!(parsed.source, SourceRange::generated(0));
        assert_eq!(parsed.reason, "double move");

        let expansions = vec![ExpansionSource {
            original: SourceRange { start: 5, end: 11 },
            site: SourceRange { start: 5, end: 11 },
        }];
        let sm = SourceMap::new(FilePathMapping::empty());
        let sf = sm.new_source_file(
            FileName::Real(RealFileName::LocalPath(PathBuf::from("sample.fl"))),
            "fn f() {\n    take(x);\n}\n".to_string(),
        );
        let offset = sf.start_pos.0;
        let flow_in_file = format!(
            "(flow-error (source {} {}) (reason \"machine arithmetic range is not proven\"))",
            offset + 13,
            offset + 20
        );
        let rendered = emit_and_format_verification_error(
            Some("check failed"),
            &flow_in_file,
            &expansions,
            None,
            Some(&sm),
            None,
        );
        assert!(rendered.starts_with("check failed: "), "{rendered}");
        assert!(rendered.contains("sample.fl:2:5"), "{rendered}");
        assert!(rendered.contains("flow-error"), "{rendered}");
        assert!(
            rendered.contains("machine arithmetic range is not proven"),
            "{rendered}"
        );
        assert!(!rendered.contains("(source "), "{rendered}");
    }

    #[test]
    fn locator_resolves_line_col_and_unwinds_expansion_sources() {
        let text = "fn main() {\n    let a = x + 1;\n}\n";
        let locator = CallSourceLocator {
            files: vec![elaboration::program::CallSourceFile {
                name: "app.fl".into(),
                start_pos: 100,
                end_pos: 100 + text.len() as u32,
                lines: std::sync::OnceLock::from(vec![100, 112, 131]),
                src: Some(std::sync::Arc::from(text)),
            }],
        };
        let expansions = vec![ExpansionSource {
            original: SourceRange {
                start: 124,
                end: 129,
            },
            site: SourceRange {
                start: 124,
                end: 129,
            },
        }];
        let err = elaboration::verification::moves::Error {
            source: SourceRange::generated(0),
            reason: "use after move".into(),
        };
        let rendered = emit_and_format_move_error(
            "resource verification failed",
            &err,
            &expansions,
            Some(&locator),
            None,
            None,
        );
        assert!(rendered.contains("app.fl:2:13"), "{rendered}");
        assert!(
            rendered.contains("move-error: use after move"),
            "{rendered}"
        );
        assert!(rendered.contains("`x + 1`"), "{rendered}");
    }
}
