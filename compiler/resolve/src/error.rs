//! Resolve errors and diagnostics.

use std::fmt;

use diagnostic::{DiagnosticContext, FlurryError};
use rustc_span::{DUMMY_SP, Span};

/// Convenience alias.
pub type ResolveResult<T> = Result<T, ResolveError>;

/// Base error code for name-resolution errors (`4001..=4099`).
pub const RESOLVE_ERROR_BASE: u32 = 4000;

/// Errors that can occur during early name resolution.
#[derive(Debug, Clone)]
pub enum ResolveError {
    /// A scope could not be created (e.g. duplicate module name).
    ScopeCreationFailed { message: String, span: Span },
    /// A module referenced in a path could not be found.
    ModuleNotFound { message: String, span: Span },
    /// An unexpected AST node kind was encountered.
    InvalidNodeType { message: String, span: Span },
    /// File reading or lexing failed.
    FileParsingFailed { message: String, span: Span },
    /// An identifier could not be resolved in the current scope chain.
    UnresolvedIdentifier {
        name: String,
        span: Span,
        suggestion: Option<String>,
    },
    /// A cyclic import was detected.
    CyclicImport { message: String, span: Span },
    /// Duplicate definition of the same name in the same namespace.
    DuplicateDefinition {
        name: String,
        first_span: Span,
        second_span: Span,
    },
    /// A `use` path segment could not be resolved.
    UnresolvedImportSegment {
        segment: String,
        span: Span,
        suggestion: Option<String>,
    },
    /// Invalid caller-supplied package identities or dependency edges.
    InvalidPackageGraph(String),
    /// Ambiguous lexical spelling; trait identities support member relevance checks.
    AmbiguousGlob {
        name: String,
        traits: Vec<symbol::DefId>,
        candidates: Vec<String>,
        span: Span,
    },
    /// Generic internal error.
    InternalError(String),
    /// An item or import entry is not accessible due to visibility rules.
    Inaccessible {
        message: String,
        span: Span,
        help: Option<String>,
    },
    /// An import source or public re-export is ambiguous across multiple candidates.
    AmbiguousImport {
        name: String,
        candidates: Vec<String>,
        span: Span,
    },
    /// A path segment did not refer to a module or container.
    InvalidPathSegment { message: String, span: Span },
    /// Public wildcard re-export (`pub use Path.*;`) is forbidden for incremental locality.
    PublicGlobImport { span: Span },
}

impl ResolveError {
    pub fn message(&self) -> String {
        match self {
            Self::AmbiguousGlob { name, .. } => format!("ambiguous glob import `{name}`"),
            Self::AmbiguousImport { name, .. } => format!("ambiguous import `{name}`"),
            Self::ScopeCreationFailed { message, .. } => message.clone(),
            Self::ModuleNotFound { message, .. } => message.clone(),
            Self::InvalidNodeType { message, .. } => message.clone(),
            Self::FileParsingFailed { message, .. } => message.clone(),
            Self::UnresolvedIdentifier { name, .. } => {
                format!("cannot find `{name}` in this scope")
            }
            Self::CyclicImport { message, .. } => message.clone(),
            Self::DuplicateDefinition { name, .. } => {
                format!("duplicate definition of `{name}`")
            }
            Self::UnresolvedImportSegment { segment, .. } => {
                format!("cannot resolve import segment `{segment}`")
            }
            Self::Inaccessible { message, .. } => message.clone(),
            Self::InvalidPathSegment { message, .. } => message.clone(),
            Self::PublicGlobImport { .. } => {
                "public glob re-exports (`pub use ...*`) are not allowed".to_string()
            }
            Self::InternalError(msg) | Self::InvalidPackageGraph(msg) => msg.clone(),
        }
    }

    pub fn primary_label(&self) -> String {
        match self {
            Self::ScopeCreationFailed { .. } => "could not create scope here".to_string(),
            Self::ModuleNotFound { .. } => "module or container not found".to_string(),
            Self::InvalidNodeType { .. } => "unexpected syntax here".to_string(),
            Self::FileParsingFailed { .. } => "failed while loading or parsing file".to_string(),
            Self::UnresolvedIdentifier { .. } => "not found in this scope".to_string(),
            Self::CyclicImport { .. } => "cyclic import detected here".to_string(),
            Self::DuplicateDefinition { .. } => "redefined here".to_string(),
            Self::UnresolvedImportSegment { segment, .. } => {
                format!("could not find `{segment}` here")
            }
            Self::AmbiguousGlob { .. } => "ambiguous name from multiple glob imports".to_string(),
            Self::AmbiguousImport { .. } => "ambiguous import candidate".to_string(),
            Self::Inaccessible { .. } => "not accessible from here".to_string(),
            Self::InvalidPathSegment { .. } => "expected a module or container".to_string(),
            Self::PublicGlobImport { .. } => "wildcard re-export is not permitted".to_string(),
            Self::InternalError(_) | Self::InvalidPackageGraph(_) => String::new(),
        }
    }

    pub fn span(&self) -> Span {
        match self {
            Self::AmbiguousGlob { span, .. }
            | Self::AmbiguousImport { span, .. }
            | Self::ScopeCreationFailed { span, .. }
            | Self::ModuleNotFound { span, .. }
            | Self::InvalidNodeType { span, .. }
            | Self::FileParsingFailed { span, .. }
            | Self::UnresolvedIdentifier { span, .. }
            | Self::CyclicImport { span, .. }
            | Self::UnresolvedImportSegment { span, .. }
            | Self::Inaccessible { span, .. }
            | Self::InvalidPathSegment { span, .. }
            | Self::PublicGlobImport { span } => *span,
            Self::DuplicateDefinition { second_span, .. } => *second_span,
            Self::InternalError(_) | Self::InvalidPackageGraph(_) => DUMMY_SP,
        }
    }
}

impl fmt::Display for ResolveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message())
    }
}

impl std::error::Error for ResolveError {}

impl FlurryError for ResolveError {
    fn error_code(&self) -> u32 {
        match self {
            Self::ScopeCreationFailed { .. } => RESOLVE_ERROR_BASE + 1,
            Self::ModuleNotFound { .. } => RESOLVE_ERROR_BASE + 2,
            Self::InvalidNodeType { .. } => RESOLVE_ERROR_BASE + 3,
            Self::FileParsingFailed { .. } => RESOLVE_ERROR_BASE + 4,
            Self::UnresolvedIdentifier { .. } => RESOLVE_ERROR_BASE + 5,
            Self::CyclicImport { .. } => RESOLVE_ERROR_BASE + 6,
            Self::DuplicateDefinition { .. } => RESOLVE_ERROR_BASE + 7,
            Self::UnresolvedImportSegment { .. } => RESOLVE_ERROR_BASE + 8,
            Self::InternalError(_) => RESOLVE_ERROR_BASE + 9,
            Self::InvalidPackageGraph(_) => RESOLVE_ERROR_BASE + 10,
            Self::AmbiguousGlob { .. } => RESOLVE_ERROR_BASE + 11,
            Self::Inaccessible { .. } => RESOLVE_ERROR_BASE + 12,
            Self::AmbiguousImport { .. } => RESOLVE_ERROR_BASE + 13,
            Self::InvalidPathSegment { .. } => RESOLVE_ERROR_BASE + 14,
            Self::PublicGlobImport { .. } => RESOLVE_ERROR_BASE + 15,
        }
    }

    fn error_name(&self) -> &'static str {
        match self {
            Self::ScopeCreationFailed { .. } => "scope_creation_failed",
            Self::ModuleNotFound { .. } => "module_not_found",
            Self::InvalidNodeType { .. } => "invalid_node_type",
            Self::FileParsingFailed { .. } => "file_parsing_failed",
            Self::UnresolvedIdentifier { .. } => "unresolved_name",
            Self::CyclicImport { .. } => "cyclic_import",
            Self::DuplicateDefinition { .. } => "duplicate_definition",
            Self::UnresolvedImportSegment { .. } => "unresolved_import_segment",
            Self::InternalError(_) => "internal_error",
            Self::InvalidPackageGraph(_) => "invalid_package_graph",
            Self::AmbiguousGlob { .. } => "ambiguous_glob",
            Self::Inaccessible { .. } => "inaccessible_item",
            Self::AmbiguousImport { .. } => "ambiguous_import",
            Self::InvalidPathSegment { .. } => "invalid_path_segment",
            Self::PublicGlobImport { .. } => "public_glob_import",
        }
    }

    fn emit(&self, diag_ctx: &DiagnosticContext, _offset: rustc_span::BytePos) {
        let span = self.span();
        let message = self.message();

        let mut builder = diag_ctx.error(message).with_code(self.error_code());
        if span != DUMMY_SP {
            builder = builder
                .with_primary_span(span)
                .with_error_label(span, self.primary_label());
        }

        match self {
            Self::DuplicateDefinition {
                name,
                first_span,
                second_span,
            } => {
                if *first_span != DUMMY_SP && *first_span != *second_span {
                    builder = builder.with_note_label(
                        *first_span,
                        format!("previous definition of `{name}` here"),
                    );
                }
            }
            Self::AmbiguousGlob {
                name,
                traits,
                candidates,
                ..
            } => {
                if !candidates.is_empty() {
                    for candidate in candidates {
                        builder = builder.with_note(format!("candidate: `{candidate}`"));
                    }
                } else if !traits.is_empty() {
                    builder = builder.with_note(format!(
                        "`{name}` is brought into scope by {} conflicting glob imports",
                        traits.len()
                    ));
                }
                builder = builder.with_help(format!(
                    "import `{name}` explicitly or qualify its path to disambiguate"
                ));
            }
            Self::AmbiguousImport {
                name, candidates, ..
            } => {
                for candidate in candidates {
                    builder = builder.with_note(format!("candidate: `{candidate}`"));
                }
                builder = builder.with_help(format!(
                    "import `{name}` explicitly from a single module to disambiguate"
                ));
            }
            Self::UnresolvedIdentifier {
                suggestion: Some(suggested),
                ..
            }
            | Self::UnresolvedImportSegment {
                suggestion: Some(suggested),
                ..
            } => {
                builder = builder.with_help(format!("did you mean `{suggested}`?"));
            }
            Self::Inaccessible {
                help: Some(help), ..
            } => {
                builder = builder.with_help(help.clone());
            }
            Self::PublicGlobImport { .. } => {
                builder = builder.with_help(
                    "list re-exported items explicitly, e.g. `pub use Path.{Item1, Item2};`"
                        .to_string(),
                );
            }
            _ => {}
        }

        builder.emit(diag_ctx);
    }
}

/// Compute Levenshtein edit distance between two strings (by Unicode scalar value).
pub(crate) fn levenshtein_distance(a: &str, b: &str) -> usize {
    let a_chars: Vec<char> = a.chars().collect();
    let b_chars: Vec<char> = b.chars().collect();
    let m = a_chars.len();
    let n = b_chars.len();
    if m == 0 {
        return n;
    }
    if n == 0 {
        return m;
    }
    let mut prev: Vec<usize> = (0..=n).collect();
    let mut curr = vec![0usize; n + 1];
    for i in 1..=m {
        curr[0] = i;
        for j in 1..=n {
            let cost = usize::from(a_chars[i - 1] != b_chars[j - 1]);
            curr[j] = (prev[j] + 1).min(curr[j - 1] + 1).min(prev[j - 1] + cost);
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    prev[n]
}

/// Find the closest visible candidate name to `target` within a reasonable edit distance.
pub(crate) fn find_best_suggestion<'a>(
    target: &str,
    candidates: impl IntoIterator<Item = &'a str>,
) -> Option<String> {
    let target_len = target.chars().count();
    if target_len == 0 {
        return None;
    }
    let max_dist = match target_len {
        1..=2 => 1,
        3..=4 => 1,
        5..=8 => 2,
        _ => 3,
    };

    let mut best: Option<(usize, &str)> = None;
    for candidate in candidates {
        if candidate.is_empty() || candidate == target {
            continue;
        }
        let cand_len = candidate.chars().count();
        if cand_len.abs_diff(target_len) > max_dist {
            continue;
        }
        // For very short names (1..=2 chars), only suggest case-insensitive matches
        // to avoid noisy single-letter suggestions like `x` -> `y`.
        let dist = if target_len <= 2 {
            if candidate.eq_ignore_ascii_case(target) {
                1
            } else {
                continue;
            }
        } else {
            levenshtein_distance(target, candidate)
        };
        if dist == 0 || dist > max_dist {
            continue;
        }
        match best {
            None => best = Some((dist, candidate)),
            Some((best_dist, best_name))
                if dist < best_dist || (dist == best_dist && candidate < best_name) =>
            {
                best = Some((dist, candidate));
            }
            _ => {}
        }
    }
    best.map(|(_, name)| name.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn levenshtein_and_suggestion_work() {
        assert_eq!(levenshtein_distance("count", "cont"), 1);
        assert_eq!(levenshtein_distance("println", "prntln"), 1);
        assert_eq!(
            find_best_suggestion("cont", ["count", "other", "context"]),
            Some("count".to_string())
        );
        assert_eq!(find_best_suggestion("foo", ["bar", "baz", "quux"]), None);
        assert_eq!(find_best_suggestion("x", ["y", "z"]), None);
        assert_eq!(
            find_best_suggestion("id", ["ID", "ok"]),
            Some("ID".to_string())
        );
    }
}
