//! Per-`AnalUnit` `DiagnosticStore` with deterministic report-time sorting and single-emit
//! canonical cycle deduplication (`02-fcu-and-concurrency.md` §4.3 & §4.5).
//!
//! Guarantees bit-identical diagnostics across `threads = 1` and `threads = N`.

use std::fmt;

use parking_lot::RwLock;
use rustc_hash::FxHashMap;

use crate::handles::{DiagId, FileId, SourceSpan};
use crate::unit::AnalUnit;

#[repr(u8)]
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub enum Severity {
    Error = 0,
    Warning = 1,
    Note = 2,
}

impl Severity {
    pub const fn sexpr_name(self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::Warning => "warning",
            Self::Note => "note",
        }
    }
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct DiagNote {
    pub file: FileId,
    pub span: SourceSpan,
    pub message: String,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Diagnostic {
    pub id: DiagId,
    pub unit: AnalUnit,
    pub file: FileId,
    pub span: SourceSpan,
    pub severity: Severity,
    pub code: Option<u32>,
    pub message: String,
    pub notes: Vec<DiagNote>,
}

/// Write a string escaped for deterministic Lisp-style S-expressions.
pub fn write_escaped_sexpr_str(f: &mut fmt::Formatter<'_>, s: &str) -> fmt::Result {
    f.write_str("\"")?;
    for ch in s.chars() {
        match ch {
            '"' => f.write_str("\\\"")?,
            '\\' => f.write_str("\\\\")?,
            '\n' => f.write_str("\\n")?,
            '\r' => f.write_str("\\r")?,
            '\t' => f.write_str("\\t")?,
            c if c.is_control() => write!(f, "\\x{:02x}", c as u32)?,
            c => write!(f, "{c}")?,
        }
    }
    f.write_str("\"")
}

impl fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "(diagnostic (severity {}) (file {}) (span {} {}) (unit {})",
            self.severity.sexpr_name(),
            self.file.0,
            self.span.start,
            self.span.end,
            self.unit,
        )?;
        if let Some(code) = self.code {
            write!(f, " (code E{code:04})")?;
        }
        f.write_str(" (message ")?;
        write_escaped_sexpr_str(f, &self.message)?;
        f.write_str(")")?;
        if !self.notes.is_empty() {
            f.write_str(" (notes")?;
            for note in &self.notes {
                write!(
                    f,
                    " (note (file {}) (span {} {}) ",
                    note.file.0, note.span.start, note.span.end
                )?;
                write_escaped_sexpr_str(f, &note.message)?;
                f.write_str(")")?;
            }
            f.write_str(")")?;
        }
        f.write_str(")")
    }
}

struct DiagInner {
    by_id: Vec<Diagnostic>,
    by_unit: FxHashMap<AnalUnit, Vec<DiagId>>,
    /// Deduplication map for canonicalized cycle diagnostics keyed by `min(cycle)`.
    recorded_cycles: FxHashMap<AnalUnit, DiagId>,
}

/// Thread-safe per-`AnalUnit` diagnostic store (`02-fcu-and-concurrency.md` §4.5).
pub struct DiagnosticStore {
    inner: RwLock<DiagInner>,
}

impl DiagnosticStore {
    pub fn new() -> Self {
        Self {
            inner: RwLock::new(DiagInner {
                by_id: Vec::new(),
                by_unit: FxHashMap::default(),
                recorded_cycles: FxHashMap::default(),
            }),
        }
    }

    /// Record a diagnostic owned by `unit` and return its `DiagId`.
    pub fn emit(
        &self,
        unit: AnalUnit,
        file: FileId,
        span: SourceSpan,
        severity: Severity,
        code: Option<u32>,
        message: impl Into<String>,
    ) -> DiagId {
        self.emit_with_notes(unit, file, span, severity, code, message, Vec::new())
    }

    /// Record a diagnostic with attached notes owned by `unit`.
    pub fn emit_with_notes(
        &self,
        unit: AnalUnit,
        file: FileId,
        span: SourceSpan,
        severity: Severity,
        code: Option<u32>,
        message: impl Into<String>,
        notes: Vec<DiagNote>,
    ) -> DiagId {
        let mut inner = self.inner.write();
        let id = DiagId(inner.by_id.len() as u32);
        inner.by_id.push(Diagnostic {
            id,
            unit,
            file,
            span,
            severity,
            code,
            message: message.into(),
            notes,
        });
        inner.by_unit.entry(unit).or_default().push(id);
        id
    }

    /// Record a canonicalized dependency cycle diagnostic AT MOST ONCE for `u_min = min(cycle)`.
    ///
    /// Even if multiple worker threads simultaneously detect the same cycle, this guarantees
    /// a single deterministic diagnostic attached to `u_min`.
    pub fn record_cycle_once(&self, u_min: AnalUnit, canonical_cycle: &[AnalUnit]) -> DiagId {
        {
            let inner = self.inner.read();
            if let Some(&existing) = inner.recorded_cycles.get(&u_min) {
                return existing;
            }
        }
        let mut inner = self.inner.write();
        if let Some(&existing) = inner.recorded_cycles.get(&u_min) {
            return existing;
        }
        let mut msg = String::from("cyclic dependency detected: ");
        for (i, u) in canonical_cycle.iter().enumerate() {
            if i > 0 {
                msg.push_str(" -> ");
            }
            msg.push_str(&u.to_string());
        }
        if let Some(first) = canonical_cycle.first() {
            msg.push_str(" -> ");
            msg.push_str(&first.to_string());
        }
        let id = DiagId(inner.by_id.len() as u32);
        inner.by_id.push(Diagnostic {
            id,
            unit: u_min,
            file: FileId(0),
            span: SourceSpan::DUMMY,
            severity: Severity::Error,
            code: Some(9001),
            message: msg,
            notes: Vec::new(),
        });
        inner.by_unit.entry(u_min).or_default().push(id);
        inner.recorded_cycles.insert(u_min, id);
        id
    }

    /// Clear all diagnostics attached to `unit` before incrementally re-analyzing `unit`.
    pub fn clear_unit(&self, unit: AnalUnit) {
        let mut inner = self.inner.write();
        inner.by_unit.remove(&unit);
        inner.recorded_cycles.remove(&unit);
    }

    /// Fetch a single diagnostic by `DiagId`.
    pub fn get(&self, id: DiagId) -> Option<Diagnostic> {
        self.inner.read().by_id.get(id.0 as usize).cloned()
    }

    /// Return all active diagnostics sorted deterministically by
    /// `(file, span.start, span.end, severity, unit, code, message, notes)`.
    ///
    /// Note: `DiagId` is intentionally excluded from the sort key so `threads = 1` and
    /// `threads = N` produce bit-identical sorted diagnostic sequences!
    pub fn sorted_diagnostics(&self) -> Vec<Diagnostic> {
        let inner = self.inner.read();
        let mut active = Vec::new();
        for ids in inner.by_unit.values() {
            for &id in ids {
                if let Some(d) = inner.by_id.get(id.0 as usize) {
                    active.push(d.clone());
                }
            }
        }
        active.sort_by(|a, b| {
            (
                a.file,
                a.span.start,
                a.span.end,
                a.severity,
                a.unit,
                a.code,
                &a.message,
                &a.notes,
            )
                .cmp(&(
                    b.file,
                    b.span.start,
                    b.span.end,
                    b.severity,
                    b.unit,
                    b.code,
                    &b.message,
                    &b.notes,
                ))
        });
        active
    }

    /// Format all active sorted diagnostics as a canonical Lisp S-expression string
    /// (bit-identical across thread counts).
    pub fn render_sorted_sexpr(&self) -> String {
        let diags = self.sorted_diagnostics();
        let mut out = String::from("(diagnostics");
        for d in &diags {
            out.push(' ');
            out.push_str(&d.to_string());
        }
        out.push(')');
        out
    }

    pub fn error_count(&self) -> usize {
        let inner = self.inner.read();
        inner
            .by_unit
            .values()
            .flat_map(|ids| ids.iter())
            .filter(|&&id| {
                inner
                    .by_id
                    .get(id.0 as usize)
                    .is_some_and(|d| d.severity == Severity::Error)
            })
            .count()
    }

    pub fn has_errors(&self) -> bool {
        self.error_count() > 0
    }
}

impl Default for DiagnosticStore {
    fn default() -> Self {
        Self::new()
    }
}
