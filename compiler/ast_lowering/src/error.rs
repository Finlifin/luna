//! Lowering errors.
//!
//! Every lowering error implements [`FlurryError`] and is emitted through the
//! [`DiagnosticContext`], matching the project-wide diagnostic convention.

use std::fmt;

use diagnostic::{DiagnosticBuilder, DiagnosticContext, FlurryError};
use rustc_span::{BytePos, DUMMY_SP, Span};

/// Base error code for AST lowering errors (`5001..=5099`).
pub const LOWERING_ERROR_BASE: u32 = 5000;

// Lowering errors use the E5xxx range:
//   E5001  – unsupported AST node during lowering
//   E5002  – invalid AST structure or lowering constraint
//   E5003  – unsupported clause kind
//   E5004  – invalid function parameter
//   E5005  – invalid pattern form
//   E5006  – invalid item in context
//   E5007  – invalid enum variant
//   E5008  – invalid struct field
//   E5009  – missing identifier
//   E5010  – invalid type expression
//   E5011  – duplicate parameter or pattern binding

/// A lowering error carrying enough information to produce a full diagnostic.
#[derive(Debug, Clone)]
pub struct LoweringError {
    pub kind: LoweringErrorKind,
    pub span: Span,
    pub primary_label: Option<String>,
    pub secondary_labels: Vec<(Span, String)>,
    pub notes: Vec<String>,
    pub helps: Vec<String>,
}

#[derive(Debug, Clone)]
pub enum LoweringErrorKind {
    /// Encountered an AST construct that has no HIR equivalent (yet).
    UnsupportedNode(String),
    /// An AST lowering constraint or structural invariant failed.
    MalformedAst(String),
    /// A clause kind that we cannot lower.
    UnsupportedClause(String),
    /// A function parameter kind that we cannot lower.
    InvalidParameter(String),
    /// A pattern form that we cannot lower.
    InvalidPattern(String),
    /// An item appeared where it is not allowed.
    InvalidItemInContext(String),
    /// An enum variant form that we cannot lower.
    InvalidEnumVariant(String),
    /// A struct field is malformed.
    InvalidStructField(String),
    /// Expected an identifier node but got something else.
    MissingIdentifier,
    /// A type expression that we cannot lower.
    InvalidTypeExpr(String),
    /// Duplicate parameter or pattern binding.
    DuplicateBinding {
        what: String,
        name: String,
        first_span: Option<Span>,
    },
}

impl LoweringError {
    pub fn new(kind: LoweringErrorKind, span: Span) -> Self {
        Self {
            kind,
            span,
            primary_label: None,
            secondary_labels: Vec::new(),
            notes: Vec::new(),
            helps: Vec::new(),
        }
    }

    pub fn with_primary_label(mut self, label: impl Into<String>) -> Self {
        self.primary_label = Some(label.into());
        self
    }

    pub fn with_secondary_label(mut self, span: Span, label: impl Into<String>) -> Self {
        if span != DUMMY_SP {
            self.secondary_labels.push((span, label.into()));
        }
        self
    }

    pub fn with_note(mut self, note: impl Into<String>) -> Self {
        self.notes.push(note.into());
        self
    }

    pub fn with_help(mut self, help: impl Into<String>) -> Self {
        self.helps.push(help.into());
        self
    }

    pub fn unsupported_node(name: impl Into<String>, span: Span) -> Self {
        Self::new(LoweringErrorKind::UnsupportedNode(name.into()), span)
    }

    pub fn malformed_ast(msg: impl Into<String>, span: Span) -> Self {
        Self::new(LoweringErrorKind::MalformedAst(msg.into()), span)
    }

    pub fn unsupported_clause(msg: impl Into<String>, span: Span) -> Self {
        Self::new(LoweringErrorKind::UnsupportedClause(msg.into()), span)
    }

    pub fn invalid_parameter(msg: impl Into<String>, span: Span) -> Self {
        Self::new(LoweringErrorKind::InvalidParameter(msg.into()), span)
    }

    pub fn invalid_pattern(msg: impl Into<String>, span: Span) -> Self {
        Self::new(LoweringErrorKind::InvalidPattern(msg.into()), span)
    }

    pub fn invalid_item(msg: impl Into<String>, span: Span) -> Self {
        Self::new(LoweringErrorKind::InvalidItemInContext(msg.into()), span)
    }

    pub fn invalid_enum_variant(msg: impl Into<String>, span: Span) -> Self {
        Self::new(LoweringErrorKind::InvalidEnumVariant(msg.into()), span)
    }

    pub fn invalid_struct_field(msg: impl Into<String>, span: Span) -> Self {
        Self::new(LoweringErrorKind::InvalidStructField(msg.into()), span)
    }

    pub fn missing_identifier(span: Span) -> Self {
        Self::new(LoweringErrorKind::MissingIdentifier, span)
    }

    pub fn invalid_type_expr(msg: impl Into<String>, span: Span) -> Self {
        Self::new(LoweringErrorKind::InvalidTypeExpr(msg.into()), span)
    }

    pub fn duplicate_binding(
        what: impl Into<String>,
        name: impl Into<String>,
        first_span: Option<Span>,
        span: Span,
    ) -> Self {
        Self::new(
            LoweringErrorKind::DuplicateBinding {
                what: what.into(),
                name: name.into(),
                first_span,
            },
            span,
        )
    }

    pub fn headline(&self) -> String {
        match &self.kind {
            LoweringErrorKind::UnsupportedNode(name) => {
                format!("unsupported syntax `{name}` is not supported here")
            }
            LoweringErrorKind::MalformedAst(msg) => msg.clone(),
            LoweringErrorKind::UnsupportedClause(msg) => {
                format!("unsupported `where` clause: {msg}")
            }
            LoweringErrorKind::InvalidParameter(msg) => {
                format!("invalid function parameter: {msg}")
            }
            LoweringErrorKind::InvalidPattern(msg) => {
                format!("invalid pattern: {msg}")
            }
            LoweringErrorKind::InvalidItemInContext(msg) => {
                format!("item is not allowed in this context: {msg}")
            }
            LoweringErrorKind::InvalidEnumVariant(msg) => {
                format!("invalid enum variant: {msg}")
            }
            LoweringErrorKind::InvalidStructField(msg) => {
                format!("invalid struct field: {msg}")
            }
            LoweringErrorKind::MissingIdentifier => "expected an identifier".to_string(),
            LoweringErrorKind::InvalidTypeExpr(msg) => {
                format!("invalid type expression: {msg}")
            }
            LoweringErrorKind::DuplicateBinding { what, name, .. } => {
                format!("duplicate {what} `{name}`")
            }
        }
    }

    pub fn default_primary_label(&self) -> String {
        match &self.kind {
            LoweringErrorKind::UnsupportedNode(_) => "not supported here".to_string(),
            LoweringErrorKind::MalformedAst(_) => "invalid construct here".to_string(),
            LoweringErrorKind::UnsupportedClause(_) => "unsupported clause form".to_string(),
            LoweringErrorKind::InvalidParameter(_) => "invalid parameter here".to_string(),
            LoweringErrorKind::InvalidPattern(_) => "invalid pattern here".to_string(),
            LoweringErrorKind::InvalidItemInContext(_) => "not allowed in this context".to_string(),
            LoweringErrorKind::InvalidEnumVariant(_) => "invalid enum variant".to_string(),
            LoweringErrorKind::InvalidStructField(_) => "invalid struct field".to_string(),
            LoweringErrorKind::MissingIdentifier => "expected identifier here".to_string(),
            LoweringErrorKind::InvalidTypeExpr(_) => "invalid type expression".to_string(),
            LoweringErrorKind::DuplicateBinding { .. } => "redefined here".to_string(),
        }
    }
}

impl fmt::Display for LoweringError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.headline())
    }
}

impl std::error::Error for LoweringError {}

impl FlurryError for LoweringError {
    fn error_code(&self) -> u32 {
        match &self.kind {
            LoweringErrorKind::UnsupportedNode(_) => LOWERING_ERROR_BASE + 1,
            LoweringErrorKind::MalformedAst(_) => LOWERING_ERROR_BASE + 2,
            LoweringErrorKind::UnsupportedClause(_) => LOWERING_ERROR_BASE + 3,
            LoweringErrorKind::InvalidParameter(_) => LOWERING_ERROR_BASE + 4,
            LoweringErrorKind::InvalidPattern(_) => LOWERING_ERROR_BASE + 5,
            LoweringErrorKind::InvalidItemInContext(_) => LOWERING_ERROR_BASE + 6,
            LoweringErrorKind::InvalidEnumVariant(_) => LOWERING_ERROR_BASE + 7,
            LoweringErrorKind::InvalidStructField(_) => LOWERING_ERROR_BASE + 8,
            LoweringErrorKind::MissingIdentifier => LOWERING_ERROR_BASE + 9,
            LoweringErrorKind::InvalidTypeExpr(_) => LOWERING_ERROR_BASE + 10,
            LoweringErrorKind::DuplicateBinding { .. } => LOWERING_ERROR_BASE + 11,
        }
    }

    fn error_name(&self) -> &'static str {
        match &self.kind {
            LoweringErrorKind::UnsupportedNode(_) => "unsupported_node",
            LoweringErrorKind::MalformedAst(_) => "invalid_lowering_form",
            LoweringErrorKind::UnsupportedClause(_) => "unsupported_clause",
            LoweringErrorKind::InvalidParameter(_) => "invalid_parameter",
            LoweringErrorKind::InvalidPattern(_) => "invalid_pattern",
            LoweringErrorKind::InvalidItemInContext(_) => "invalid_item_in_context",
            LoweringErrorKind::InvalidEnumVariant(_) => "invalid_enum_variant",
            LoweringErrorKind::InvalidStructField(_) => "invalid_struct_field",
            LoweringErrorKind::MissingIdentifier => "missing_identifier",
            LoweringErrorKind::InvalidTypeExpr(_) => "invalid_type_expr",
            LoweringErrorKind::DuplicateBinding { .. } => "duplicate_binding",
        }
    }

    fn emit(&self, diag_ctx: &DiagnosticContext, _base_pos: BytePos) {
        let mut builder = DiagnosticBuilder::error(self.headline()).with_code(self.error_code());

        if self.span != DUMMY_SP {
            let label = self
                .primary_label
                .clone()
                .unwrap_or_else(|| self.default_primary_label());
            builder = builder
                .with_primary_span(self.span)
                .with_error_label(self.span, label);
        }

        if let LoweringErrorKind::DuplicateBinding {
            what,
            name,
            first_span: Some(first),
        } = &self.kind
        {
            if *first != DUMMY_SP && *first != self.span {
                builder = builder
                    .with_note_label(*first, format!("previous {what} `{name}` defined here"));
            }
        }

        for (span, msg) in &self.secondary_labels {
            if *span != DUMMY_SP {
                builder = builder.with_note_label(*span, msg.clone());
            }
        }
        for note in &self.notes {
            builder = builder.with_note(note.clone());
        }
        for help in &self.helps {
            builder = builder.with_help(help.clone());
        }

        builder.emit(diag_ctx);
    }
}

/// Convert an internal AST `NodeKind` into readable lowercase English prose
/// instead of leaking Rust `Debug` enum names like `NodeKind::StructDef`.
pub(crate) fn describe_node_kind(kind: ast::NodeKind) -> String {
    let raw = format!("{kind:?}");
    let mut out = String::with_capacity(raw.len() + 4);
    for (idx, ch) in raw.chars().enumerate() {
        if ch.is_uppercase() {
            if idx > 0 {
                out.push(' ');
            }
            for lower in ch.to_lowercase() {
                out.push(lower);
            }
        } else {
            out.push(ch);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_codes_are_in_5xxx_range() {
        let err = LoweringError::unsupported_node("foo", DUMMY_SP);
        assert_eq!(err.error_code(), 5001);
        let dup = LoweringError::duplicate_binding("function parameter", "x", None, DUMMY_SP);
        assert_eq!(dup.error_code(), 5011);
        assert_eq!(dup.to_string(), "duplicate function parameter `x`");
    }

    #[test]
    fn describe_node_kind_is_human_readable() {
        assert_eq!(describe_node_kind(ast::NodeKind::StructDef), "struct def");
        assert_eq!(
            describe_node_kind(ast::NodeKind::PipePrepend),
            "pipe prepend"
        );
    }
}
