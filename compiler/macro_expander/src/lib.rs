//! Flurry macro expansion engine (template macros, construction macros, provenance, and budgets).
pub mod ast_input;
pub mod construction;
pub mod define_macros;
pub mod imports;
pub mod locality;
pub mod materialize;
pub mod observed;
pub mod peg;
pub mod provenance;
pub mod raw_source;
pub mod registry;
pub mod template;

pub use ast_input::{AstArgValue, AstParamShape, ParsedSyntaxNode, ParsedSyntaxTree};
pub use locality::{
    DefineSite, DefineUsageIndex, DefineUsageSite, MacroContainerKind, MacroFingerprint,
    MacroFingerprintSet, check_tokens_delimiter_balanced, validate_macro_expansion_locality,
};
pub use peg::{
    ParsedPegNode, ParsedPegTree, PegArgValue, PegExpr, PegGrammar, PegParamShape, PegRule,
};

use diagnostic::{DiagnosticBuilder, DiagnosticContext, FlurryError};
use lex::{LexError, Symbol, Token, TokenKind};
pub use materialize::{ExpandedFile, materialize_expanded, tokens_to_macro_tokens};
pub use observed::{ObservedMacroInputs, sha256_bytes};
pub use provenance::{
    ExpansionId, ExpansionKind, ExpansionMap, ExpansionRecord, MacroToken, TokenSpacing,
    escape_sexp_str, is_separated_kind,
};
pub use raw_source::{
    RawDelimiterKind, RawDelimiterSpan, ReferencedMacros, scan_referenced_macro_roots,
    scan_static_raw_macro_delimiter,
};
pub use registry::{
    AstNodeKind, ExpansionContext, MacroDescriptor, MacroExecutor, MacroId, MacroInputMode,
    MacroRegistry, MacroVisibility,
};
use rustc_span::{BytePos, SourceFile, SourceMap, Span};
use std::collections::HashMap;
use std::fmt;

/// Bounded execution/materialization limits for macro expansion.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MacroBudget {
    pub max_depth: usize,
    pub max_tokens: usize,
    pub max_steps: usize,
    pub max_memo_entries: usize,
    pub used_tokens: usize,
    pub used_steps: usize,
}

impl Default for MacroBudget {
    fn default() -> Self {
        Self {
            max_depth: 64,
            max_tokens: 1_000_000,
            max_steps: 5_000_000,
            max_memo_entries: 2_000_000,
            used_tokens: 0,
            used_steps: 0,
        }
    }
}

impl MacroBudget {
    pub fn consume_step(&mut self) -> Result<(), MacroError> {
        self.used_steps = self.used_steps.saturating_add(1);
        if self.used_steps > self.max_steps {
            return Err(MacroError::new(
                MacroErrorKind::BudgetExhausted,
                format!("macro expansion step budget ({}) exhausted", self.max_steps),
                rustc_span::DUMMY_SP,
            ));
        }
        Ok(())
    }

    pub fn consume_tokens(&mut self, count: usize) -> Result<(), MacroError> {
        self.used_tokens = self.used_tokens.saturating_add(count);
        if self.used_tokens > self.max_tokens {
            return Err(MacroError::new(
                MacroErrorKind::BudgetExhausted,
                format!(
                    "macro expansion output token budget ({}) exhausted",
                    self.max_tokens
                ),
                rustc_span::DUMMY_SP,
            ));
        }
        Ok(())
    }
}

/// Classification of macro expansion failures.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MacroErrorKind {
    InvalidTemplateDefinition,
    InvalidTemplateBody,
    InvalidTemplateCall,
    UndefinedTemplateMacro,
    DepthExceeded,
    BudgetExhausted,
    InvalidMacroImport,
    UndefinedMacro,
    AmbiguousMacro,
    MacroVisibilityError,
    DelimiterMismatch,
    AstInputParseError,
    PegGrammarError,
    PegInputParseError,
    HandlerExecutionError,
    InvalidMacroOutput,
    PreparationCycle,
    UnterminatedMacroInput,
}

impl MacroErrorKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::InvalidTemplateDefinition => "invalid-template-definition",
            Self::InvalidTemplateBody => "invalid-template-body",
            Self::InvalidTemplateCall => "invalid-template-call",
            Self::UndefinedTemplateMacro => "undefined-template-macro",
            Self::DepthExceeded => "depth-exceeded",
            Self::BudgetExhausted => "budget-exhausted",
            Self::InvalidMacroImport => "invalid-macro-import",
            Self::UndefinedMacro => "undefined-macro",
            Self::AmbiguousMacro => "ambiguous-macro",
            Self::MacroVisibilityError => "macro-visibility-error",
            Self::DelimiterMismatch => "delimiter-mismatch",
            Self::AstInputParseError => "ast-input-parse-error",
            Self::PegGrammarError => "peg-grammar-error",
            Self::PegInputParseError => "peg-input-parse-error",
            Self::HandlerExecutionError => "handler-execution-error",
            Self::InvalidMacroOutput => "invalid-macro-output",
            Self::PreparationCycle => "preparation-cycle",
            Self::UnterminatedMacroInput => "unterminated-macro-input",
        }
    }

    pub fn error_code(self) -> u32 {
        match self {
            Self::InvalidTemplateDefinition => 3001,
            Self::InvalidTemplateBody => 3002,
            Self::InvalidTemplateCall => 3003,
            Self::UndefinedTemplateMacro => 3004,
            Self::DepthExceeded => 3005,
            Self::BudgetExhausted => 3006,
            Self::InvalidMacroImport => 3007,
            Self::UndefinedMacro => 3008,
            Self::AmbiguousMacro => 3009,
            Self::MacroVisibilityError => 3010,
            Self::DelimiterMismatch => 3011,
            Self::AstInputParseError => 3012,
            Self::PegGrammarError => 3013,
            Self::PegInputParseError => 3014,
            Self::HandlerExecutionError => 3015,
            Self::InvalidMacroOutput => 3016,
            Self::PreparationCycle => 3017,
            Self::UnterminatedMacroInput => 3018,
        }
    }

    pub fn default_primary_label(self) -> &'static str {
        match self {
            Self::InvalidTemplateDefinition => "invalid template macro definition",
            Self::InvalidTemplateBody => "invalid template macro body",
            Self::InvalidTemplateCall => "invalid template macro call",
            Self::UndefinedTemplateMacro => "unknown template macro",
            Self::DepthExceeded => "macro expansion depth limit reached here",
            Self::BudgetExhausted => "macro expansion budget exhausted here",
            Self::InvalidMacroImport => "invalid macro import",
            Self::UndefinedMacro => "unknown macro",
            Self::AmbiguousMacro => "ambiguous macro name",
            Self::MacroVisibilityError => "macro is not accessible here",
            Self::DelimiterMismatch => "mismatched delimiter",
            Self::AstInputParseError => "failed to parse macro argument",
            Self::PegGrammarError => "invalid PEG macro grammar",
            Self::PegInputParseError => "macro input did not match grammar",
            Self::HandlerExecutionError => "macro handler failed",
            Self::InvalidMacroOutput => "invalid macro output",
            Self::PreparationCycle => "cyclic macro dependency",
            Self::UnterminatedMacroInput => "unterminated macro input",
        }
    }
}

/// Structured macro diagnostic with provenance chain and Lisp S-expression `Display`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MacroError {
    pub kind: MacroErrorKind,
    pub message: String,
    pub span: Span,
    pub primary_label: Option<String>,
    pub secondary_labels: Vec<(Span, String)>,
    pub expansion_chain: Vec<ExpansionRecord>,
    pub notes: Vec<String>,
    pub helps: Vec<String>,
    pub unresolved_root: Option<String>,
}

impl MacroError {
    pub fn new(kind: MacroErrorKind, message: impl Into<String>, span: Span) -> Self {
        Self {
            kind,
            message: message.into(),
            span,
            primary_label: None,
            secondary_labels: Vec::new(),
            expansion_chain: Vec::new(),
            notes: Vec::new(),
            helps: Vec::new(),
            unresolved_root: None,
        }
    }

    pub fn human_message(&self) -> String {
        self.message.clone()
    }

    pub fn with_span(mut self, span: Span) -> Self {
        if self.span == rustc_span::DUMMY_SP {
            self.span = span;
        }
        self
    }

    pub fn with_primary_label(mut self, label: impl Into<String>) -> Self {
        self.primary_label = Some(label.into());
        self
    }

    pub fn with_label(mut self, span: Span, message: impl Into<String>) -> Self {
        self.secondary_labels.push((span, message.into()));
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

    pub fn with_chain(mut self, provenance: &ExpansionMap, exp_id: Option<ExpansionId>) -> Self {
        if let Some(id) = exp_id {
            self.expansion_chain = provenance.chain(id);
        }
        self
    }

    pub fn with_chain_if_empty(
        mut self,
        provenance: &ExpansionMap,
        exp_id: Option<ExpansionId>,
        fallback_span: Span,
    ) -> Self {
        if self.span == rustc_span::DUMMY_SP {
            self.span = fallback_span;
        }
        if self.expansion_chain.is_empty() {
            if let Some(id) = exp_id {
                self.expansion_chain = provenance.chain(id);
            }
        }
        self
    }
}

impl fmt::Display for MacroError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "(macro-error (kind {}) (message \"{}\") (span {} {})",
            self.kind.as_str(),
            escape_sexp_str(&self.message),
            self.span.lo().0,
            self.span.hi().0,
        )?;
        if !self.expansion_chain.is_empty() {
            f.write_str(" (chain")?;
            for rec in &self.expansion_chain {
                write!(f, " {rec}")?;
            }
            f.write_str(")")?;
        }
        f.write_str(")")
    }
}

impl std::error::Error for MacroError {}

impl FlurryError for MacroError {
    fn error_code(&self) -> u32 {
        self.kind.error_code()
    }

    fn error_name(&self) -> &'static str {
        self.kind.as_str()
    }

    fn emit(&self, diag_ctx: &DiagnosticContext, base_pos: BytePos) {
        let primary = if self.span == rustc_span::DUMMY_SP {
            Span::new(base_pos, base_pos)
        } else {
            self.span
        };
        let label = self
            .primary_label
            .clone()
            .unwrap_or_else(|| self.kind.default_primary_label().to_string());
        let mut builder = DiagnosticBuilder::error(self.message.clone())
            .with_code(self.error_code())
            .with_primary_span(primary)
            .with_error_label(primary, label);

        for (span, label) in &self.secondary_labels {
            if *span != rustc_span::DUMMY_SP {
                builder = builder.with_note_label(*span, label.clone());
            }
        }
        for rec in &self.expansion_chain {
            if rec.call_site != rustc_span::DUMMY_SP {
                builder = builder.with_note_label(
                    rec.call_site,
                    format!("expanded from {} macro `{}` here", rec.kind, rec.macro_name),
                );
            }
            builder = builder.with_note(format!(
                "in expansion of {} macro `{}`",
                rec.kind, rec.macro_name
            ));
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

/// Fast-path / full expansion entrypoint for a single lexed source file.
pub fn expand_source(
    source_map: &SourceMap,
    source_file: &SourceFile,
    tokens: Vec<Token>,
    symbols: HashMap<usize, Symbol>,
    budget: &mut MacroBudget,
) -> Result<ExpandedFile, MacroError> {
    let src = source_file.src.as_deref().map(String::as_str).unwrap_or("");
    let has_template_syntax = tokens
        .iter()
        .any(|tok| matches!(tok.kind, TokenKind::Define | TokenKind::Dollar));

    if !has_template_syntax {
        return Ok(ExpandedFile {
            tokens,
            symbols,
            start_pos: source_file.start_pos,
            expanded: false,
            provenance: ExpansionMap::new(),
            source_text: None,
            observed_inputs: ObservedMacroInputs::default(),
        });
    }

    let macro_tokens = tokens_to_macro_tokens(&tokens, src, source_file.start_pos);
    let mut provenance = ExpansionMap::new();
    let (expanded_tokens, expanded_any) =
        template::expand_template_macros(macro_tokens, &mut provenance, budget)?;

    if !expanded_any {
        return Ok(ExpandedFile {
            tokens,
            symbols,
            start_pos: source_file.start_pos,
            expanded: false,
            provenance,
            source_text: None,
            observed_inputs: ObservedMacroInputs::default(),
        });
    }

    Ok(materialize_expanded(
        source_map,
        source_file,
        &expanded_tokens,
        provenance,
    ))
}

/// Pre-lexing full macro expansion entrypoint for one source file using built-in macros only.
pub fn expand_source_file(
    source_map: &SourceMap,
    source_file: &SourceFile,
    budget: &mut MacroBudget,
) -> Result<(ExpandedFile, Vec<LexError>), MacroError> {
    let registry = MacroRegistry::with_builtins();
    let mut ctx = ExpansionContext::with_registry(&registry);
    expand_source_file_with_context(source_map, source_file, &mut ctx, budget)
}

/// Pre-lexing full macro expansion entrypoint for one source file.
///
/// Runs the Mode 4 / `@use` raw-source scanner before normal Flurry lexing so raw macro
/// bodies never fail ordinary lexing, then runs unified template + Mode 3 (`^macro3`) expansion.
pub fn expand_source_file_with_context(
    source_map: &SourceMap,
    source_file: &SourceFile,
    ctx: &mut ExpansionContext<'_>,
    budget: &mut MacroBudget,
) -> Result<(ExpandedFile, Vec<LexError>), MacroError> {
    let src = source_file.src.as_deref().map(String::as_str).unwrap_or("");
    let mut provenance = ExpansionMap::new();

    let (raw_tokens, macro_scope, raw_modified) = if src.contains('@') {
        let raw_pass = raw_source::process_raw_source_and_imports(
            src,
            source_file.start_pos,
            ctx,
            &mut provenance,
            budget,
        )?;
        if raw_pass.modified {
            if !raw_pass.lex_errors.is_empty() {
                return Ok((
                    ExpandedFile {
                        tokens: Vec::new(),
                        symbols: HashMap::new(),
                        start_pos: source_file.start_pos,
                        expanded: false,
                        provenance,
                        source_text: None,
                        observed_inputs: ObservedMacroInputs::default(),
                    },
                    raw_pass.lex_errors,
                ));
            }
            (Some(raw_pass.tokens), raw_pass.scope, true)
        } else {
            (None, raw_pass.scope, false)
        }
    } else {
        (None, imports::MacroScope::new(), false)
    };

    if let Some(macro_tokens) = raw_tokens {
        let needs_token_pass = src.contains('@')
            || macro_tokens.iter().any(|tok| {
                matches!(
                    tok.kind,
                    TokenKind::Define | TokenKind::Dollar | TokenKind::At
                )
            });
        let (final_tokens, observed_inputs) = if needs_token_pass {
            let (after_tokens, _, observed) = construction::expand_all_tokens_with_observed(
                macro_tokens,
                &macro_scope,
                ctx,
                Some((source_map, source_file)),
                &mut provenance,
                budget,
            )?;
            (after_tokens, observed)
        } else {
            (macro_tokens, ObservedMacroInputs::default())
        };
        let mut materialized =
            materialize_expanded(source_map, source_file, &final_tokens, provenance);
        materialized.observed_inputs = observed_inputs;
        return Ok((materialized, Vec::new()));
    }

    let (tokens, symbols, lex_errors) = lex::lex(src, source_file.start_pos);
    if !lex_errors.is_empty() {
        return Ok((
            ExpandedFile {
                tokens,
                symbols,
                start_pos: source_file.start_pos,
                expanded: false,
                provenance,
                source_text: None,
                observed_inputs: ObservedMacroInputs::default(),
            },
            lex_errors,
        ));
    }

    let needs_token_pass = src.contains('@')
        || tokens.iter().any(|tok| {
            matches!(
                tok.kind,
                TokenKind::Define | TokenKind::Dollar | TokenKind::At
            )
        });
    if !needs_token_pass {
        return Ok((
            ExpandedFile {
                tokens,
                symbols,
                start_pos: source_file.start_pos,
                expanded: false,
                provenance,
                source_text: None,
                observed_inputs: ObservedMacroInputs::default(),
            },
            Vec::new(),
        ));
    }

    let macro_tokens = tokens_to_macro_tokens(&tokens, src, source_file.start_pos);
    let (final_tokens, token_expanded, observed_inputs) =
        construction::expand_all_tokens_with_observed(
            macro_tokens,
            &macro_scope,
            ctx,
            Some((source_map, source_file)),
            &mut provenance,
            budget,
        )?;
    if !raw_modified && !token_expanded {
        return Ok((
            ExpandedFile {
                tokens,
                symbols,
                start_pos: source_file.start_pos,
                expanded: false,
                provenance,
                source_text: None,
                observed_inputs,
            },
            Vec::new(),
        ));
    }

    let mut materialized =
        materialize_expanded(source_map, source_file, &final_tokens, provenance);
    materialized.observed_inputs = observed_inputs;
    Ok((materialized, Vec::new()))
}

#[cfg(test)]
mod diagnostic_tests {
    use super::*;
    use rustc_span::FileName;

    #[test]
    fn macro_error_codes_use_3xxx_range_and_emit_primary_label_and_help() {
        let sm = SourceMap::new(rustc_span::source_map::FilePathMapping::empty());
        let sf = sm.new_source_file(
            FileName::Custom("macro_diag.fl".into()),
            "@unknown_macro(1)\n".into(),
        );
        let span = Span::new(sf.start_pos, sf.start_pos + BytePos(14));
        let err = MacroError::new(
            MacroErrorKind::UndefinedMacro,
            "unknown macro `@unknown_macro`",
            span,
        )
        .with_help("import the macro with `use` before calling it");

        assert_eq!(err.error_code(), 3008);
        assert_eq!(err.human_message(), "unknown macro `@unknown_macro`");
        assert!(err.to_string().starts_with("(macro-error "));

        let diag_ctx = DiagnosticContext::new(&sm);
        err.emit(&diag_ctx, sf.start_pos);
        let diags = diag_ctx.diagnostics();
        assert_eq!(diags.len(), 1);
        assert!(
            !diags[0].labels.is_empty(),
            "primary label must be attached"
        );
        let rendered = diag_ctx.render_to_string(&diags[0]);
        assert!(
            rendered.contains("unknown macro `@unknown_macro`"),
            "missing headline:\n{rendered}"
        );
        assert!(
            rendered.contains("unknown macro"),
            "missing primary label:\n{rendered}"
        );
        assert!(
            rendered.contains("import the macro with `use`"),
            "missing help:\n{rendered}"
        );
    }
}
