//! Macro locality, delimiter balance & container closure enforcement,
//! per-macro dependency fingerprints (`MacroFingerprint`), and file-local
//! template macro `define` usage tracking (`DefineUsageIndex`).
use crate::materialize::materialize_expanded;
use crate::provenance::{ExpansionMap, MacroToken, escape_sexp_str};
use crate::registry::{MacroDescriptor, MacroId};
use crate::{MacroError, MacroErrorKind};
use ast::TopLevelSpanTable;
use ast::sha256::{Sha256, hex_encode};
use diagnostic::DiagnosticContext;
use lex::TokenKind;
use parse::parser::Parser;
use rustc_span::source_map::FilePathMapping;
use rustc_span::{BytePos, FileName, SourceMap, Span};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fmt;

/// Syntactic container in which a macro invocation appears.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MacroContainerKind {
    /// Top-level item boundary (delimiter depth 0, not mid-statement/mid-expression).
    TopLevelItem,
    /// Inside a function/method/type body, expression, or delimited group.
    BodyOrInline,
}

impl MacroContainerKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::TopLevelItem => "top-level-item",
            Self::BodyOrInline => "body-or-inline",
        }
    }
}

impl fmt::Display for MacroContainerKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Compute net `(paren, bracket, brace)` delimiter counts for a token slice.
pub fn net_delimiter_counts(tokens: &[MacroToken]) -> (i32, i32, i32) {
    let (mut p, mut b, mut c) = (0i32, 0i32, 0i32);
    for tok in tokens {
        match tok.kind {
            TokenKind::LParen => p += 1,
            TokenKind::RParen => p -= 1,
            TokenKind::LBracket => b += 1,
            TokenKind::RBracket => b -= 1,
            TokenKind::LBrace => c += 1,
            TokenKind::RBrace => c -= 1,
            _ => {}
        }
    }
    (p, b, c)
}

/// Verify that `tokens` has strictly balanced `()`, `[]`, and `{}` delimiters
/// (with `{{ ... }}` token buffer literals skipped as atomic balanced units).
pub fn check_tokens_delimiter_balanced(tokens: &[MacroToken]) -> Result<(), (Span, String)> {
    let mut stack: Vec<(TokenKind, Span)> = Vec::new();
    let mut idx = 0usize;

    while idx < tokens.len() {
        let tok = &tokens[idx];

        // Treat `{{ ... }}` token-buffer literals as self-contained balanced constructs.
        if tok.kind == TokenKind::LBrace
            && tok.spacing == crate::provenance::TokenSpacing::Joint
            && tokens
                .get(idx + 1)
                .is_some_and(|next| next.kind == TokenKind::LBrace)
            && !matches!(
                idx.checked_sub(1)
                    .and_then(|p| tokens.get(p))
                    .map(|t| t.kind),
                Some(
                    TokenKind::Match
                        | TokenKind::Do
                        | TokenKind::When
                        | TokenKind::Else
                        | TokenKind::Hash
                        | TokenKind::Bang
                        | TokenKind::Struct
                        | TokenKind::Enum
                        | TokenKind::Union
                        | TokenKind::Trait
                        | TokenKind::Impl
                        | TokenKind::Extend
                        | TokenKind::Mod
                        | TokenKind::Unsafe
                        | TokenKind::Async
                        | TokenKind::Comptime
                )
            )
        {
            if let Some(after) = skip_token_buffer_tokens(tokens, idx) {
                idx = after;
                continue;
            } else {
                return Err((
                    tok.span,
                    "unterminated `{{ ... }}` token buffer in macro expansion".to_string(),
                ));
            }
        }

        match tok.kind {
            TokenKind::LParen | TokenKind::LBracket | TokenKind::LBrace => {
                stack.push((tok.kind, tok.span));
            }
            TokenKind::RParen => match stack.pop() {
                Some((TokenKind::LParen, _)) => {}
                Some((open, _)) => {
                    return Err((
                        tok.span,
                        format!(
                            "mismatched closing `)` for `{}` in macro expansion",
                            delimiter_str(open)
                        ),
                    ));
                }
                None => {
                    return Err((
                        tok.span,
                        "unmatched closing `)` escapes macro expansion boundary".to_string(),
                    ));
                }
            },
            TokenKind::RBracket => match stack.pop() {
                Some((TokenKind::LBracket, _)) => {}
                Some((open, _)) => {
                    return Err((
                        tok.span,
                        format!(
                            "mismatched closing `]` for `{}` in macro expansion",
                            delimiter_str(open)
                        ),
                    ));
                }
                None => {
                    return Err((
                        tok.span,
                        "unmatched closing `]` escapes macro expansion boundary".to_string(),
                    ));
                }
            },
            TokenKind::RBrace => match stack.pop() {
                Some((TokenKind::LBrace, _)) => {}
                Some((open, _)) => {
                    return Err((
                        tok.span,
                        format!(
                            "mismatched closing `}}` for `{}` in macro expansion",
                            delimiter_str(open)
                        ),
                    ));
                }
                None => {
                    return Err((
                        tok.span,
                        "unmatched closing `}` escapes macro expansion boundary".to_string(),
                    ));
                }
            },
            _ => {}
        }

        idx += 1;
    }

    if let Some((open, open_span)) = stack.last().copied() {
        return Err((
            open_span,
            format!(
                "unclosed `{}` escapes macro expansion boundary",
                delimiter_str(open)
            ),
        ));
    }

    Ok(())
}

fn delimiter_str(kind: TokenKind) -> &'static str {
    match kind {
        TokenKind::LParen => "(",
        TokenKind::LBracket => "[",
        TokenKind::LBrace => "{",
        _ => "?",
    }
}

fn skip_token_buffer_tokens(tokens: &[MacroToken], start: usize) -> Option<usize> {
    let mut cursor = start + 2;
    let mut inner_brace_depth = 0usize;
    while cursor < tokens.len() {
        let tok = &tokens[cursor];
        if tok.kind == TokenKind::LBrace
            && tok.spacing == crate::provenance::TokenSpacing::Joint
            && tokens
                .get(cursor + 1)
                .is_some_and(|n| n.kind == TokenKind::LBrace)
        {
            cursor = skip_token_buffer_tokens(tokens, cursor)?;
            continue;
        }
        match tok.kind {
            TokenKind::LBrace => {
                inner_brace_depth += 1;
                cursor += 1;
            }
            TokenKind::RBrace => {
                if inner_brace_depth > 0 {
                    inner_brace_depth -= 1;
                    cursor += 1;
                } else if tok.spacing == crate::provenance::TokenSpacing::Joint
                    && tokens
                        .get(cursor + 1)
                        .is_some_and(|n| n.kind == TokenKind::RBrace)
                {
                    return Some(cursor + 2);
                } else {
                    return None;
                }
            }
            _ => cursor += 1,
        }
    }
    None
}

/// Enforce delimiter balance and container closure on a macro expansion's produced tokens.
///
/// - For all containers (`TopLevelItem` and `BodyOrInline`): enforces strict delimiter balance
///   (`()`, `[]`, `{}`) so no macro expansion can break out of its enclosing container or
///   swallow surrounding tokens.
/// - For `TopLevelItem` expansions (when non-empty and free of deferred unexpanded `$`/`@`
///   macro invocations): verifies that the expanded tokens parse cleanly as 0 or more complete
///   top-level items/statements without leaving a dangling partial item header.
pub fn validate_macro_expansion_locality(
    tokens: &[MacroToken],
    container: MacroContainerKind,
    macro_name: &str,
    call_span: Span,
    provenance: &ExpansionMap,
    exp_id: Option<crate::provenance::ExpansionId>,
) -> Result<(), MacroError> {
    if let Err((bad_span, reason)) = check_tokens_delimiter_balanced(tokens) {
        let span = if bad_span == rustc_span::DUMMY_SP {
            call_span
        } else {
            bad_span
        };
        let container_hint = match container {
            MacroContainerKind::TopLevelItem => {
                "top-level macro expansions must be delimiter-balanced and expand to complete top-level items"
            }
            MacroContainerKind::BodyOrInline => {
                "body/inline macro expansions must be delimiter-balanced and strictly contained inside their enclosing container"
            }
        };
        return Err(MacroError::new(
            MacroErrorKind::DelimiterMismatch,
            format!("macro `{macro_name}` violated delimiter balance: {reason} ({container_hint})"),
            span,
        )
        .with_label(call_span, "macro invoked here")
        .with_chain(provenance, exp_id));
    }

    if container == MacroContainerKind::TopLevelItem && !tokens.is_empty() {
        // Only run top-level completeness parse when there are no remaining unexpanded
        // macro directives/invocations (such as raw macro emitting `@define_macro1` or `define`).
        let has_deferred_macro = tokens.iter().any(|tok| {
            matches!(
                tok.kind,
                TokenKind::Define | TokenKind::At | TokenKind::Dollar
            )
        });
        if !has_deferred_macro {
            let sm = SourceMap::new(FilePathMapping::empty());
            let dummy_file = sm.new_source_file(
                FileName::Custom(format!("<macro:{macro_name}>")),
                String::new(),
            );
            let materialized = materialize_expanded(&sm, &dummy_file, tokens, ExpansionMap::new());
            let diag = DiagnosticContext::new(&sm);
            let mut parser = Parser::new(
                &sm,
                materialized.tokens,
                materialized.symbols,
                materialized.start_pos,
            );
            let ok = parser.parse(&diag);
            if !ok || parser.has_errors() {
                let first_err = parser
                    .errors()
                    .first()
                    .map(|e| format!("{e:?}"))
                    .unwrap_or_else(|| "incomplete top-level item".to_string());
                return Err(MacroError::new(
                    MacroErrorKind::InvalidMacroOutput,
                    format!(
                        "top-level macro `{macro_name}` must expand to 0 or more complete top-level items: {first_err}"
                    ),
                    call_span,
                )
                .with_chain(provenance, exp_id));
            }
        }
    }

    Ok(())
}

/// Per-macro dependency fingerprint keyed by individual macro identity + its dependency closure,
/// replacing whole-`scripts/` black-box hashing.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct MacroFingerprint {
    pub macro_id: MacroId,
    pub canonical_path: Vec<String>,
    /// SHA-256 of this macro's own definition (normalized source or IR bytes).
    pub def_hash: [u8; 32],
    /// Sorted map of direct/transitive dependency identities -> their SHA-256 digests.
    pub dependency_hashes: BTreeMap<String, [u8; 32]>,
    /// Combined SHA-256 digest of `(macro_id, canonical_path, def_hash, dependency_hashes)`.
    pub closure_hash: [u8; 32],
}

impl MacroFingerprint {
    /// Compute a per-macro fingerprint from raw definition bytes and dependency digests.
    pub fn compute(
        macro_id: MacroId,
        canonical_path: Vec<String>,
        def_bytes: &[u8],
        dependency_hashes: BTreeMap<String, [u8; 32]>,
    ) -> Self {
        let mut def_hasher = Sha256::new();
        def_hasher.update_str("flurry.macro.def.v1");
        def_hasher.update(def_bytes);
        let def_hash = def_hasher.finalize();

        Self::from_def_hash(macro_id, canonical_path, def_hash, dependency_hashes)
    }

    /// Compute a per-macro fingerprint from Flurry macro definition source text,
    /// stripping comments and insignificant whitespace so formatting edits do not
    /// trigger false invalidations.
    pub fn from_normalized_source(
        macro_id: MacroId,
        canonical_path: Vec<String>,
        def_source: &str,
        dependency_hashes: BTreeMap<String, [u8; 32]>,
    ) -> Self {
        let (tokens, _, _) = lex::lex(def_source, BytePos(0));
        let mut def_hasher = Sha256::new();
        def_hasher.update_str("flurry.macro.def.norm.v1");
        for tok in tokens {
            if matches!(
                tok.kind,
                TokenKind::Sof | TokenKind::Eof | TokenKind::Comment
            ) {
                continue;
            }
            def_hasher.update_u64(tok.kind.hash_tag());
            let slice = def_source.get(tok.from..tok.to).unwrap_or("");
            def_hasher.update_str(slice);
        }
        let def_hash = def_hasher.finalize();

        Self::from_def_hash(macro_id, canonical_path, def_hash, dependency_hashes)
    }

    /// Build a fingerprint for a registered [`MacroDescriptor`] from its normalized source.
    pub fn from_descriptor(
        descriptor: &MacroDescriptor,
        def_source: &str,
        dependency_hashes: BTreeMap<String, [u8; 32]>,
    ) -> Self {
        Self::from_normalized_source(
            descriptor.id,
            descriptor.canonical_path.clone(),
            def_source,
            dependency_hashes,
        )
    }

    fn from_def_hash(
        macro_id: MacroId,
        canonical_path: Vec<String>,
        def_hash: [u8; 32],
        dependency_hashes: BTreeMap<String, [u8; 32]>,
    ) -> Self {
        let mut closure = Sha256::new();
        closure.update_str("flurry.macro.closure.v1");
        closure.update_u32(macro_id.package);
        closure.update_u32(macro_id.local);
        closure.update_u64(canonical_path.len() as u64);
        for seg in &canonical_path {
            closure.update_str(seg);
        }
        closure.update(&def_hash);
        closure.update_u64(dependency_hashes.len() as u64);
        for (dep_name, dep_hash) in &dependency_hashes {
            closure.update_str(dep_name);
            closure.update(dep_hash);
        }
        let closure_hash = closure.finalize();

        Self {
            macro_id,
            canonical_path,
            def_hash,
            dependency_hashes,
            closure_hash,
        }
    }

    pub fn full_path(&self) -> String {
        self.canonical_path.join(".")
    }
}

impl fmt::Display for MacroFingerprint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "(macro-fingerprint (id {}) (path \"{}\") (def \"{}\") (closure \"{}\") (deps",
            self.macro_id,
            escape_sexp_str(&self.full_path()),
            hex_encode(&self.def_hash),
            hex_encode(&self.closure_hash)
        )?;
        for (name, digest) in &self.dependency_hashes {
            write!(
                f,
                " (dep \"{}\" \"{}\")",
                escape_sexp_str(name),
                hex_encode(digest)
            )?;
        }
        f.write_str("))")
    }
}

/// Collection of per-macro fingerprints enabling fine-grained invalidation diffing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MacroFingerprintSet {
    pub entries: BTreeMap<MacroId, MacroFingerprint>,
}

impl MacroFingerprintSet {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&mut self, fp: MacroFingerprint) {
        self.entries.insert(fp.macro_id, fp);
    }

    pub fn get(&self, id: MacroId) -> Option<&MacroFingerprint> {
        self.entries.get(&id)
    }

    /// Return all `MacroId`s that were added, removed, or whose `closure_hash` changed.
    pub fn diff_changed(&self, previous: &Self) -> Vec<MacroId> {
        let mut changed = BTreeSet::new();
        for (&id, fp) in &self.entries {
            match previous.entries.get(&id) {
                Some(old_fp) if old_fp.closure_hash == fp.closure_hash => {}
                _ => {
                    changed.insert(id);
                }
            }
        }
        for &id in previous.entries.keys() {
            if !self.entries.contains_key(&id) {
                changed.insert(id);
            }
        }
        changed.into_iter().collect()
    }
}

impl fmt::Display for MacroFingerprintSet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("(macro-fingerprint-set")?;
        for fp in self.entries.values() {
            write!(f, " {fp}")?;
        }
        f.write_str(")")
    }
}

/// Recorded `define <name> ... { ... }` template macro definition site in a file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DefineSite {
    pub name: String,
    pub start: u32,
    pub end: u32,
    /// Direct `$other` template macro names referenced inside this definition's body.
    pub body_references: BTreeSet<String>,
}

impl fmt::Display for DefineSite {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "(define-site (name \"{}\") (range {} {}) (refs",
            escape_sexp_str(&self.name),
            self.start,
            self.end
        )?;
        for r in &self.body_references {
            write!(f, " \"{}\"", escape_sexp_str(r))?;
        }
        f.write_str("))")
    }
}

/// Recorded `$name` template macro usage site in a file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DefineUsageSite {
    pub name: String,
    pub start: u32,
    pub end: u32,
    /// Enclosing top-level item index when mapped against a [`TopLevelSpanTable`].
    pub item_index: Option<usize>,
}

impl fmt::Display for DefineUsageSite {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "(define-usage (name \"{}\") (range {} {}) (item ",
            escape_sexp_str(&self.name),
            self.start,
            self.end
        )?;
        match self.item_index {
            Some(idx) => write!(f, "{idx}))"),
            None => f.write_str("none))"),
        }
    }
}

/// File-local index of template macro `define` definitions and `$name` usage sites,
/// enabling fine-grained invalidation of only subsequent items referencing `$name`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DefineUsageIndex {
    pub definitions: Vec<DefineSite>,
    pub usages: Vec<DefineUsageSite>,
}

impl DefineUsageIndex {
    /// Scan `src` for all file-local `define` template macro definitions and `$name` usage sites.
    ///
    /// If `table` is provided, each usage site is mapped to its enclosing top-level item index.
    pub fn scan(src: &str, table: Option<&TopLevelSpanTable>) -> Self {
        let mut index = Self::default();
        if !src.contains("define") && !src.contains('$') {
            return index;
        }

        let (raw_tokens, _, _) = lex::lex(src, BytePos(0));
        let tokens: Vec<_> = raw_tokens
            .into_iter()
            .filter(|t| !matches!(t.kind, TokenKind::Sof | TokenKind::Eof | TokenKind::Comment))
            .collect();

        let mut i = 0usize;
        while i < tokens.len() {
            // Skip `{{ ... }}` token buffer literals verbatim.
            if tokens[i].kind == TokenKind::LBrace
                && tokens
                    .get(i + 1)
                    .is_some_and(|n| n.kind == TokenKind::LBrace && n.from == tokens[i].to)
            {
                if let Some(after) = skip_raw_token_buffer_lex(&tokens, i) {
                    i = after;
                    continue;
                }
            }

            if tokens[i].kind == TokenKind::Define {
                if let Some((site, next_i)) = scan_define_site(src, &tokens, i) {
                    index.definitions.push(site);
                    i = next_i;
                    continue;
                }
            }

            if tokens[i].kind == TokenKind::Dollar {
                // Skip escaped `$$`.
                if tokens
                    .get(i + 1)
                    .is_some_and(|n| n.kind == TokenKind::Dollar && n.from == tokens[i].to)
                {
                    i += 2;
                    continue;
                }
                if let Some(name_tok) = tokens.get(i + 1) {
                    if name_tok.kind == TokenKind::Id {
                        let name = src
                            .get(name_tok.from..name_tok.to)
                            .unwrap_or("")
                            .to_string();
                        let start = tokens[i].from as u32;
                        let end = name_tok.to as u32;
                        let item_index = table
                            .and_then(|t| t.item_containing(start))
                            .map(|item| item.item_index);
                        index.usages.push(DefineUsageSite {
                            name,
                            start,
                            end,
                            item_index,
                        });
                        i += 2;
                        continue;
                    }
                }
            }

            i += 1;
        }

        index
    }

    /// Return the sorted, deduplicated top-level item indices that appear AFTER `define <name>`
    /// and reference `$name` directly or transitively through subsequent `define` macros.
    pub fn invalidated_items_for_define(
        &self,
        define_name: &str,
        table: &TopLevelSpanTable,
    ) -> Vec<usize> {
        let Some(first_def) = self.definitions.iter().find(|d| d.name == define_name) else {
            return Vec::new();
        };
        let affected_names = self.transitive_affected_defines(define_name, first_def.start);

        let mut invalidated = BTreeSet::new();
        for usage in &self.usages {
            if usage.start >= first_def.end && affected_names.contains(&usage.name) {
                let item_idx = usage.item_index.or_else(|| {
                    table
                        .item_containing(usage.start)
                        .map(|item| item.item_index)
                });
                if let Some(idx) = item_idx {
                    invalidated.insert(idx);
                }
            }
        }
        invalidated.into_iter().collect()
    }

    /// Return the file-relative byte offsets of all subsequent `$name` usages affected by
    /// editing `define <define_name>` (including transitive template macro references).
    pub fn invalidated_usage_offsets(&self, define_name: &str) -> Vec<u32> {
        let Some(first_def) = self.definitions.iter().find(|d| d.name == define_name) else {
            return Vec::new();
        };
        let affected_names = self.transitive_affected_defines(define_name, first_def.start);

        self.usages
            .iter()
            .filter(|u| u.start >= first_def.end && affected_names.contains(&u.name))
            .map(|u| u.start)
            .collect()
    }

    fn transitive_affected_defines(&self, root_name: &str, root_start: u32) -> HashSet<String> {
        let mut affected = HashSet::new();
        affected.insert(root_name.to_string());
        let mut changed = true;
        while changed {
            changed = false;
            for def in &self.definitions {
                if def.start <= root_start {
                    continue;
                }
                if !affected.contains(&def.name)
                    && def.body_references.iter().any(|r| affected.contains(r))
                {
                    affected.insert(def.name.clone());
                    changed = true;
                }
            }
        }
        affected
    }
}

impl fmt::Display for DefineUsageIndex {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("(define-usage-index (defs")?;
        for def in &self.definitions {
            write!(f, " {def}")?;
        }
        f.write_str(") (usages")?;
        for usage in &self.usages {
            write!(f, " {usage}")?;
        }
        f.write_str("))")
    }
}

fn skip_raw_token_buffer_lex(tokens: &[lex::Token], start: usize) -> Option<usize> {
    let mut cursor = start + 2;
    let mut depth = 0usize;
    while cursor < tokens.len() {
        match tokens[cursor].kind {
            TokenKind::LBrace => {
                depth += 1;
                cursor += 1;
            }
            TokenKind::RBrace => {
                if depth > 0 {
                    depth -= 1;
                    cursor += 1;
                } else if tokens
                    .get(cursor + 1)
                    .is_some_and(|n| n.kind == TokenKind::RBrace && n.from == tokens[cursor].to)
                {
                    return Some(cursor + 2);
                } else {
                    return None;
                }
            }
            _ => cursor += 1,
        }
    }
    None
}

fn scan_define_site(
    src: &str,
    tokens: &[lex::Token],
    start_idx: usize,
) -> Option<(DefineSite, usize)> {
    let name_tok = tokens.get(start_idx + 1)?;
    if name_tok.kind != TokenKind::Id {
        return None;
    }
    let name = src.get(name_tok.from..name_tok.to)?.to_string();
    let mut cursor = start_idx + 2;
    let mut param_names: HashSet<String> = HashSet::new();

    // Parse parameter list: either `(p1, p2, ...)` or `<int> (...)`
    if tokens
        .get(cursor)
        .is_some_and(|t| t.kind == TokenKind::LParen)
    {
        cursor += 1;
        while cursor < tokens.len() && tokens[cursor].kind != TokenKind::RParen {
            if tokens[cursor].kind == TokenKind::Id {
                if let Some(p) = src.get(tokens[cursor].from..tokens[cursor].to) {
                    param_names.insert(p.to_string());
                }
            }
            cursor += 1;
        }
        if cursor >= tokens.len() {
            return None;
        }
        cursor += 1; // consume ')'
    } else {
        while cursor < tokens.len() && tokens[cursor].kind != TokenKind::LBrace {
            cursor += 1;
        }
    }

    if !tokens
        .get(cursor)
        .is_some_and(|t| t.kind == TokenKind::LBrace)
    {
        return None;
    }
    let body_open = cursor;
    let mut depth = 1usize;
    cursor += 1;
    let mut body_refs = BTreeSet::new();

    while cursor < tokens.len() && depth > 0 {
        match tokens[cursor].kind {
            TokenKind::LBrace => depth += 1,
            TokenKind::RBrace => {
                depth -= 1;
                if depth == 0 {
                    break;
                }
            }
            TokenKind::Dollar => {
                // Skip escaped `$$`
                if tokens
                    .get(cursor + 1)
                    .is_some_and(|n| n.kind == TokenKind::Dollar && n.from == tokens[cursor].to)
                {
                    cursor += 2;
                    continue;
                }
                if let Some(ref_tok) = tokens.get(cursor + 1) {
                    if ref_tok.kind == TokenKind::Id {
                        if let Some(ref_name) = src.get(ref_tok.from..ref_tok.to) {
                            if !param_names.contains(ref_name) {
                                body_refs.insert(ref_name.to_string());
                            }
                        }
                    }
                }
            }
            _ => {}
        }
        cursor += 1;
    }

    if depth != 0 || cursor <= body_open {
        return None;
    }

    let site = DefineSite {
        name,
        start: tokens[start_idx].from as u32,
        end: tokens[cursor].to as u32,
        body_references: body_refs,
    };
    Some((site, cursor + 1))
}
