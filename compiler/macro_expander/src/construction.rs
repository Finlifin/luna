//! Construction macro token-stream expansion (`^macro3` / Mode 3) interleaved with template macros.
use crate::imports::MacroScope;
use crate::observed::ObservedMacroInputs;
use crate::provenance::{ExpansionId, ExpansionKind, ExpansionMap, MacroToken, TokenSpacing};
use crate::raw_source::encode_flurry_string_literal;
use crate::registry::{ExpansionContext, MacroInputMode};
use crate::template::expand_tokens_with_host;
use crate::{MacroBudget, MacroError, MacroErrorKind};
use lex::TokenKind;
use rustc_span::{BytePos, FileName, FileNameDisplayPreference, SourceFile, SourceMap, Span};
use std::path::{Component, Path, PathBuf};

/// Maximum file payload read by `@builtin.include_str` / `@builtin.include_bytes` (16 MiB).
const MAX_BUILTIN_INCLUDE_BYTES: usize = 16 * 1024 * 1024;

/// Mutable expansion context passed into token-stream macro expansion for `@path { ... }` calls.
pub struct ConstructionHost<'a, 'b> {
    pub scope: &'a MacroScope,
    pub ctx: &'a mut ExpansionContext<'b>,
    pub source_file: Option<(&'a SourceMap, &'a SourceFile)>,
    pub observed_inputs: ObservedMacroInputs,
}

/// Expand all file-local template macros (`define` / `$name`) and Mode 3 (`^macro3`) construction
/// macro calls in `input`. Returns `(tokens, expanded_anything)`.
pub fn expand_all_tokens(
    input: Vec<MacroToken>,
    scope: &MacroScope,
    ctx: &mut ExpansionContext<'_>,
    provenance: &mut ExpansionMap,
    budget: &mut MacroBudget,
) -> Result<(Vec<MacroToken>, bool), MacroError> {
    expand_all_tokens_with_source(input, scope, ctx, None, provenance, budget)
}

/// Expand all file-local template macros and construction macro calls with source-file provenance
/// for location/include built-ins (`@builtin.line`, `@builtin.file`, `@builtin.include_*`).
pub fn expand_all_tokens_with_source(
    input: Vec<MacroToken>,
    scope: &MacroScope,
    ctx: &mut ExpansionContext<'_>,
    source_file: Option<(&SourceMap, &SourceFile)>,
    provenance: &mut ExpansionMap,
    budget: &mut MacroBudget,
) -> Result<(Vec<MacroToken>, bool), MacroError> {
    let (tokens, expanded, _) =
        expand_all_tokens_with_observed(input, scope, ctx, source_file, provenance, budget)?;
    Ok((tokens, expanded))
}

/// Expand all file-local template macros and construction macro calls, also returning
/// any impure built-in macro inputs (`@builtin.env`, `@builtin.include_str`, `@builtin.include_bytes`).
pub fn expand_all_tokens_with_observed(
    input: Vec<MacroToken>,
    scope: &MacroScope,
    ctx: &mut ExpansionContext<'_>,
    source_file: Option<(&SourceMap, &SourceFile)>,
    provenance: &mut ExpansionMap,
    budget: &mut MacroBudget,
) -> Result<(Vec<MacroToken>, bool, ObservedMacroInputs), MacroError> {
    let mut host = ConstructionHost {
        scope,
        ctx,
        source_file,
        observed_inputs: ObservedMacroInputs::default(),
    };
    let (tokens, expanded) = expand_tokens_with_host(&input, Some(&mut host), provenance, budget)?;
    Ok((tokens, expanded, host.observed_inputs))
}

fn find_delimited_span(
    tokens: &[MacroToken],
    open_idx: usize,
    path_span: Span,
    open_kind: TokenKind,
    close_kind: TokenKind,
    macro_label: &str,
    macro_name: &str,
    delim_desc: &str,
    close_desc: &str,
    provenance: &ExpansionMap,
    parent_exp: Option<ExpansionId>,
) -> Result<(usize, usize), MacroError> {
    let Some(open_tok) = tokens.get(open_idx) else {
        return Err(MacroError::new(
            MacroErrorKind::DelimiterMismatch,
            format!("{macro_label} `@{macro_name}` requires `{delim_desc}` delimiters"),
            path_span,
        )
        .with_chain(provenance, parent_exp));
    };
    if open_tok.kind != open_kind {
        return Err(MacroError::new(
            MacroErrorKind::DelimiterMismatch,
            format!(
                "{macro_label} `@{macro_name}` requires `{delim_desc}` delimiters, found `{}`",
                open_tok.text
            ),
            open_tok.span,
        )
        .with_label(path_span, "macro called here")
        .with_chain(provenance, parent_exp));
    }

    let mut depth = 1usize;
    let mut scan = open_idx + 1;
    while scan < tokens.len() {
        if tokens[scan].kind == open_kind {
            depth += 1;
        } else if tokens[scan].kind == close_kind {
            depth -= 1;
            if depth == 0 {
                return Ok((open_idx, scan));
            }
        }
        scan += 1;
    }

    Err(MacroError::new(
        MacroErrorKind::UnterminatedMacroInput,
        format!(
            "unterminated {macro_label} input `{delim_desc}` for `@{macro_name}`; expected closing `{close_desc}`"
        ),
        open_tok.span,
    )
    .with_label(path_span, "macro called here")
    .with_chain(provenance, parent_exp))
}

fn finish_macro_call_output(
    mut produced: Vec<MacroToken>,
    exp_id: ExpansionId,
    call_span: Span,
    close_spacing: TokenSpacing,
    next_cursor: usize,
    provenance: &ExpansionMap,
    budget: &mut MacroBudget,
) -> Result<(Vec<MacroToken>, ExpansionId, TokenSpacing, usize), MacroError> {
    budget
        .consume_tokens(produced.len())
        .map_err(|e| e.with_chain_if_empty(provenance, Some(exp_id), call_span))?;

    for tok in &mut produced {
        if tok.expansion_id.is_none() {
            tok.expansion_id = Some(exp_id);
        }
        if tok.span == rustc_span::DUMMY_SP {
            tok.span = call_span;
        }
    }

    Ok((produced, exp_id, close_spacing, next_cursor))
}

/// Parse and execute a Mode 1 / Mode 2 / Mode 3 construction macro call starting at `cursor` (`TokenKind::At`).
/// Returns `(produced_tokens, exp_id, trailing_spacing, next_cursor)`.
pub(crate) fn expand_at_call(
    tokens: &[MacroToken],
    cursor: usize,
    host: &mut ConstructionHost<'_, '_>,
    provenance: &mut ExpansionMap,
    budget: &mut MacroBudget,
    depth: usize,
    parent_exp: Option<ExpansionId>,
) -> Result<(Vec<MacroToken>, ExpansionId, TokenSpacing, usize), MacroError> {
    let at_tok = &tokens[cursor];
    debug_assert_eq!(at_tok.kind, TokenKind::At);

    let Some(first_tok) = tokens.get(cursor + 1) else {
        return Err(MacroError::new(
            MacroErrorKind::UndefinedMacro,
            "unexpected `@` at end of input; expected macro path",
            at_tok.span,
        )
        .with_chain(provenance, parent_exp));
    };
    if first_tok.kind != TokenKind::Id {
        return Err(MacroError::new(
            MacroErrorKind::UndefinedMacro,
            format!(
                "expected macro identifier after `@`, found `{}`",
                first_tok.text
            ),
            first_tok.span,
        )
        .with_chain(provenance, parent_exp));
    }

    let mut segments = vec![first_tok.text.clone()];
    let mut idx = cursor + 2;
    let mut path_hi = first_tok.span.hi();

    while tokens.get(idx).is_some_and(|t| t.kind == TokenKind::Dot)
        && tokens.get(idx + 1).is_some_and(|t| t.kind == TokenKind::Id)
    {
        let seg = &tokens[idx + 1];
        segments.push(seg.text.clone());
        path_hi = seg.span.hi();
        idx += 2;
    }

    let path_span = Span::new(at_tok.span.lo(), path_hi);
    let desc = host
        .scope
        .resolve_call_path(&segments, path_span, host.ctx)
        .map_err(|err| err.with_chain(provenance, parent_exp))?
        .clone();

    match desc.mode {
        MacroInputMode::RawSource
        | MacroInputMode::BuiltinRawStr
        | MacroInputMode::BuiltinRawStrAligned => Err(MacroError::new(
            MacroErrorKind::HandlerExecutionError,
            format!(
                "raw-source macro `@{}` requires raw pre-lexing source text and cannot be invoked from generated token streams",
                desc.full_path()
            ),
            path_span,
        )
        .with_chain(provenance, parent_exp)),
        MacroInputMode::Tokens => {
            let full_name = desc.full_path();
            let (open_idx, close_idx) = find_delimited_span(
                tokens,
                idx,
                path_span,
                TokenKind::LBrace,
                TokenKind::RBrace,
                "token macro",
                &full_name,
                "{ ... }",
                "}",
                provenance,
                parent_exp,
            )?;
            let close_tok = &tokens[close_idx];
            let call_span = Span::new(at_tok.span.lo(), close_tok.span.hi());
            if depth + 1 > budget.max_depth {
                return Err(MacroError::new(
                    MacroErrorKind::DepthExceeded,
                    format!(
                        "macro expansion depth limit ({}) exceeded while expanding `@{full_name}`",
                        budget.max_depth
                    ),
                    call_span,
                )
                .with_chain(provenance, parent_exp));
            }
            budget
                .consume_step()
                .map_err(|e| e.with_chain_if_empty(provenance, parent_exp, call_span))?;
            let exp_id = provenance.record(
                ExpansionKind::ConstructionTokens,
                full_name.clone(),
                call_span,
                desc.def_site,
                parent_exp,
            );
            let Some(executor) = host.ctx.executor.as_deref_mut() else {
                return Err(MacroError::new(
                    MacroErrorKind::HandlerExecutionError,
                    format!(
                        "cannot evaluate `^macro3` construction macro `@{full_name}` without a comptime macro executor"
                    ),
                    call_span,
                )
                .with_chain(provenance, Some(exp_id)));
            };
            let inner_tokens = &tokens[open_idx + 1..close_idx];
            let produced = executor
                .execute_tokens(&desc, inner_tokens, call_span, budget)
                .map_err(|e| e.with_chain_if_empty(provenance, Some(exp_id), call_span))?;
            finish_macro_call_output(
                produced,
                exp_id,
                call_span,
                close_tok.spacing,
                close_idx + 1,
                provenance,
                budget,
            )
        }
        MacroInputMode::BuiltinDefineMacro1 => Err(MacroError::new(
            MacroErrorKind::AstInputParseError,
            format!(
                "`@{}` must be bound to a `const` item: `[pub] const name = @define_macro1 {{ fn(...) -> TokenBuffer {{ ... }} }}`",
                desc.full_path()
            ),
            path_span,
        )
        .with_chain(provenance, parent_exp)),
        MacroInputMode::BuiltinDefineMacro2 => Err(MacroError::new(
            MacroErrorKind::PegGrammarError,
            format!(
                "`@{}` must be bound to a `const` item: `[pub] const name = @define_macro2 {{ Entry -> ...; fn(...) -> TokenBuffer {{ ... }} }}`",
                desc.full_path()
            ),
            path_span,
        )
        .with_chain(provenance, parent_exp)),
        MacroInputMode::Ast { ref params } => {
            let full_name = desc.full_path();
            let (open_idx, close_idx) = find_delimited_span(
                tokens,
                idx,
                path_span,
                TokenKind::LParen,
                TokenKind::RParen,
                "AST macro",
                &full_name,
                "(...)",
                ")",
                provenance,
                parent_exp,
            )?;
            let close_tok = &tokens[close_idx];
            let call_span = Span::new(at_tok.span.lo(), close_tok.span.hi());
            if depth + 1 > budget.max_depth {
                return Err(MacroError::new(
                    MacroErrorKind::DepthExceeded,
                    format!(
                        "macro expansion depth limit ({}) exceeded while expanding `@{full_name}`",
                        budget.max_depth
                    ),
                    call_span,
                )
                .with_chain(provenance, parent_exp));
            }
            budget
                .consume_step()
                .map_err(|e| e.with_chain_if_empty(provenance, parent_exp, call_span))?;
            let exp_id = provenance.record(
                ExpansionKind::ConstructionAst,
                full_name.clone(),
                call_span,
                desc.def_site,
                parent_exp,
            );
            let arg_tokens = &tokens[open_idx + 1..close_idx];
            let parsed_args = crate::ast_input::parse_ast_arguments(
                arg_tokens,
                params,
                &full_name,
                call_span,
                budget,
            )
            .map_err(|e| e.with_chain_if_empty(provenance, Some(exp_id), call_span))?;
            let Some(executor) = host.ctx.executor.as_deref_mut() else {
                return Err(MacroError::new(
                    MacroErrorKind::HandlerExecutionError,
                    format!(
                        "cannot evaluate AST macro `@{full_name}` without a comptime macro executor"
                    ),
                    call_span,
                )
                .with_chain(provenance, Some(exp_id)));
            };
            let produced = executor
                .execute_ast(&desc, &parsed_args, call_span, budget)
                .map_err(|e| e.with_chain_if_empty(provenance, Some(exp_id), call_span))?;
            finish_macro_call_output(
                produced,
                exp_id,
                call_span,
                close_tok.spacing,
                close_idx + 1,
                provenance,
                budget,
            )
        }
        MacroInputMode::Peg {
            ref grammar,
            param_shape,
        } => {
            let full_name = desc.full_path();
            let (open_idx, close_idx) = find_delimited_span(
                tokens,
                idx,
                path_span,
                TokenKind::LBrace,
                TokenKind::RBrace,
                "PEG macro",
                &full_name,
                "{ ... }",
                "}",
                provenance,
                parent_exp,
            )?;
            let close_tok = &tokens[close_idx];
            let call_span = Span::new(at_tok.span.lo(), close_tok.span.hi());
            if depth + 1 > budget.max_depth {
                return Err(MacroError::new(
                    MacroErrorKind::DepthExceeded,
                    format!(
                        "macro expansion depth limit ({}) exceeded while expanding `@{full_name}`",
                        budget.max_depth
                    ),
                    call_span,
                )
                .with_chain(provenance, parent_exp));
            }
            budget
                .consume_step()
                .map_err(|e| e.with_chain_if_empty(provenance, parent_exp, call_span))?;
            let exp_id = provenance.record(
                ExpansionKind::ConstructionPeg,
                full_name.clone(),
                call_span,
                desc.def_site,
                parent_exp,
            );
            let inner_tokens = &tokens[open_idx + 1..close_idx];
            let parsed_arg = crate::peg::parse_peg_input(
                inner_tokens,
                grammar,
                param_shape,
                &full_name,
                call_span,
                budget,
            )
            .map_err(|e| e.with_chain_if_empty(provenance, Some(exp_id), call_span))?;
            let Some(executor) = host.ctx.executor.as_deref_mut() else {
                return Err(MacroError::new(
                    MacroErrorKind::HandlerExecutionError,
                    format!(
                        "cannot evaluate PEG macro `@{full_name}` without a comptime macro executor"
                    ),
                    call_span,
                )
                .with_chain(provenance, Some(exp_id)));
            };
            let produced = executor
                .execute_peg(&desc, &parsed_arg, call_span, budget)
                .map_err(|e| e.with_chain_if_empty(provenance, Some(exp_id), call_span))?;
            finish_macro_call_output(
                produced,
                exp_id,
                call_span,
                close_tok.spacing,
                close_idx + 1,
                provenance,
                budget,
            )
        }
        MacroInputMode::BuiltinIncludeStr
        | MacroInputMode::BuiltinIncludeBytes
        | MacroInputMode::BuiltinEnv
        | MacroInputMode::BuiltinLine
        | MacroInputMode::BuiltinFile
        | MacroInputMode::BuiltinStringify
        | MacroInputMode::BuiltinConcatIdents => {
            let full_name = desc.full_path();
            let (open_idx, close_idx) = find_delimited_span(
                tokens,
                idx,
                path_span,
                TokenKind::LParen,
                TokenKind::RParen,
                "built-in macro",
                &full_name,
                "(...)",
                ")",
                provenance,
                parent_exp,
            )?;
            let close_tok = &tokens[close_idx];
            let call_span = Span::new(at_tok.span.lo(), close_tok.span.hi());
            if depth + 1 > budget.max_depth {
                return Err(MacroError::new(
                    MacroErrorKind::DepthExceeded,
                    format!(
                        "macro expansion depth limit ({}) exceeded while expanding `@{full_name}`",
                        budget.max_depth
                    ),
                    call_span,
                )
                .with_chain(provenance, parent_exp));
            }
            budget
                .consume_step()
                .map_err(|e| e.with_chain_if_empty(provenance, parent_exp, call_span))?;
            let exp_id = provenance.record(
                ExpansionKind::ConstructionTokens,
                full_name.clone(),
                call_span,
                desc.def_site,
                parent_exp,
            );
            let arg_tokens = &tokens[open_idx + 1..close_idx];
            let produced = match desc.mode {
                MacroInputMode::BuiltinStringify => {
                    expand_builtin_stringify(arg_tokens, call_span, exp_id)
                }
                MacroInputMode::BuiltinConcatIdents => {
                    expand_builtin_concat_idents(arg_tokens, call_span, exp_id)
                }
                MacroInputMode::BuiltinLine => {
                    expand_builtin_line(arg_tokens, host, provenance, parent_exp, call_span, exp_id)
                }
                MacroInputMode::BuiltinFile => {
                    expand_builtin_file(arg_tokens, host, call_span, exp_id)
                }
                MacroInputMode::BuiltinIncludeStr => {
                    expand_builtin_include_str(arg_tokens, host, call_span, exp_id)
                }
                MacroInputMode::BuiltinIncludeBytes => {
                    expand_builtin_include_bytes(arg_tokens, host, call_span, exp_id, budget)
                }
                MacroInputMode::BuiltinEnv => {
                    expand_builtin_env(arg_tokens, host, call_span, exp_id)
                }
                _ => unreachable!(),
            }
            .map_err(|e| e.with_chain_if_empty(provenance, Some(exp_id), call_span))?;
            finish_macro_call_output(
                produced,
                exp_id,
                call_span,
                close_tok.spacing,
                close_idx + 1,
                provenance,
                budget,
            )
        }
    }
}

fn decode_flurry_string_literal(raw: &str, span: Span) -> Result<String, MacroError> {
    let Some(inner) = raw.strip_prefix('"').and_then(|s| s.strip_suffix('"')) else {
        return Err(MacroError::new(
            MacroErrorKind::AstInputParseError,
            format!("expected string literal, found `{raw}`"),
            span,
        ));
    };
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            let Some(esc) = chars.next() else {
                return Err(MacroError::new(
                    MacroErrorKind::AstInputParseError,
                    "unterminated escape sequence in string literal",
                    span,
                ));
            };
            match esc {
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                '\\' => out.push('\\'),
                '"' => out.push('"'),
                '\'' => out.push('\''),
                '0' => out.push('\0'),
                '$' => out.push('$'),
                'x' => {
                    if chars.next() != Some('{') {
                        return Err(MacroError::new(
                            MacroErrorKind::AstInputParseError,
                            "expected `{` after `\\x` in string literal",
                            span,
                        ));
                    }
                    let mut hex = String::new();
                    let mut closed = false;
                    for c in chars.by_ref() {
                        if c == '}' {
                            closed = true;
                            break;
                        }
                        hex.push(c);
                    }
                    if !closed || hex.is_empty() || hex.len() > 6 {
                        return Err(MacroError::new(
                            MacroErrorKind::AstInputParseError,
                            "invalid `\\x{...}` unicode escape in string literal",
                            span,
                        ));
                    }
                    let code = u32::from_str_radix(&hex, 16)
                        .ok()
                        .and_then(char::from_u32)
                        .ok_or_else(|| {
                            MacroError::new(
                                MacroErrorKind::AstInputParseError,
                                format!("invalid unicode scalar `\\x{{{hex}}}` in string literal"),
                                span,
                            )
                        })?;
                    out.push(code);
                }
                other => {
                    return Err(MacroError::new(
                        MacroErrorKind::AstInputParseError,
                        format!("unsupported escape sequence `\\{other}` in string literal"),
                        span,
                    ));
                }
            }
        } else {
            out.push(ch);
        }
    }
    Ok(out)
}

fn split_top_level_args<'a>(
    tokens: &'a [MacroToken],
    macro_name: &str,
    call_span: Span,
) -> Result<Vec<&'a [MacroToken]>, MacroError> {
    if tokens.is_empty() {
        return Ok(Vec::new());
    }
    let mut parts = Vec::new();
    let mut start = 0usize;
    let mut paren = 0usize;
    let mut bracket = 0usize;
    let mut brace = 0usize;
    for (idx, tok) in tokens.iter().enumerate() {
        match tok.kind {
            TokenKind::LParen => paren += 1,
            TokenKind::RParen => paren = paren.saturating_sub(1),
            TokenKind::LBracket => bracket += 1,
            TokenKind::RBracket => bracket = bracket.saturating_sub(1),
            TokenKind::LBrace => brace += 1,
            TokenKind::RBrace => brace = brace.saturating_sub(1),
            TokenKind::Comma if paren == 0 && bracket == 0 && brace == 0 => {
                let slice = &tokens[start..idx];
                if slice.is_empty() {
                    return Err(MacroError::new(
                        MacroErrorKind::AstInputParseError,
                        format!("empty argument before `,` in `@{macro_name}`"),
                        tok.span,
                    ));
                }
                parts.push(slice);
                start = idx + 1;
            }
            _ => {}
        }
    }
    if start < tokens.len() {
        parts.push(&tokens[start..]);
    }
    if parts.is_empty() {
        return Err(MacroError::new(
            MacroErrorKind::AstInputParseError,
            format!("missing arguments in `@{macro_name}`"),
            call_span,
        ));
    }
    Ok(parts)
}

fn expand_builtin_stringify(
    arg_tokens: &[MacroToken],
    call_span: Span,
    exp_id: ExpansionId,
) -> Result<Vec<MacroToken>, MacroError> {
    let mut rendered = String::new();
    for (idx, tok) in arg_tokens.iter().enumerate() {
        rendered.push_str(&tok.text);
        if idx + 1 < arg_tokens.len() {
            match tok.spacing {
                TokenSpacing::Joint => {}
                TokenSpacing::Alone | TokenSpacing::Separated => rendered.push(' '),
                TokenSpacing::Newline => rendered.push('\n'),
            }
        }
    }
    let encoded = encode_flurry_string_literal(&rendered);
    Ok(vec![MacroToken::new(
        TokenKind::Str,
        encoded,
        call_span,
        TokenSpacing::Alone,
        Some(exp_id),
    )])
}

fn expand_builtin_concat_idents(
    arg_tokens: &[MacroToken],
    call_span: Span,
    exp_id: ExpansionId,
) -> Result<Vec<MacroToken>, MacroError> {
    if arg_tokens.is_empty() {
        return Err(MacroError::new(
            MacroErrorKind::AstInputParseError,
            "`@builtin.concat_idents` requires at least one argument",
            call_span,
        ));
    }
    let parts = split_top_level_args(arg_tokens, "builtin.concat_idents", call_span)?;
    let mut combined = String::new();
    for part in parts {
        match part {
            [tok] if tok.kind == TokenKind::Id => combined.push_str(&tok.text),
            [tok] if tok.kind == TokenKind::Underscore => combined.push('_'),
            [tok] if tok.kind == TokenKind::Int => combined.push_str(&tok.text),
            [tok] if tok.kind == TokenKind::Str => {
                let decoded = decode_flurry_string_literal(&tok.text, tok.span)?;
                combined.push_str(&decoded);
            }
            [dot, id] if dot.kind == TokenKind::Dot && id.kind == TokenKind::Id => {
                combined.push_str(&id.text);
            }
            _ => {
                let err_span = part.first().map(|t| t.span).unwrap_or(call_span);
                return Err(MacroError::new(
                    MacroErrorKind::AstInputParseError,
                    "`@builtin.concat_idents` expects identifier, `.symbol`, integer, `_`, or string literal pieces",
                    err_span,
                ));
            }
        }
    }
    if combined.is_empty() {
        return Err(MacroError::new(
            MacroErrorKind::InvalidMacroOutput,
            "`@builtin.concat_idents` produced an empty identifier",
            call_span,
        ));
    }
    let (lexed, _, lex_errors) = lex::lex(&combined, BytePos(0));
    let valid_single_ident = lex_errors.is_empty()
        && lexed.len() == 3
        && lexed[1].kind == TokenKind::Id
        && lexed[1].from == 0
        && lexed[1].to == combined.len();
    if !valid_single_ident {
        return Err(MacroError::new(
            MacroErrorKind::InvalidMacroOutput,
            format!(
                "`@builtin.concat_idents` produced `{combined}`, which is not a valid non-keyword Flurry identifier"
            ),
            call_span,
        ));
    }
    Ok(vec![MacroToken::new(
        TokenKind::Id,
        combined,
        call_span,
        TokenSpacing::Alone,
        Some(exp_id),
    )])
}

fn expand_builtin_line(
    arg_tokens: &[MacroToken],
    host: &ConstructionHost<'_, '_>,
    provenance: &ExpansionMap,
    parent_exp: Option<ExpansionId>,
    call_span: Span,
    exp_id: ExpansionId,
) -> Result<Vec<MacroToken>, MacroError> {
    if !arg_tokens.is_empty() {
        return Err(MacroError::new(
            MacroErrorKind::AstInputParseError,
            "`@builtin.line()` takes no arguments",
            arg_tokens[0].span,
        ));
    }
    let effective_span = match parent_exp {
        Some(parent) => provenance
            .chain(parent)
            .last()
            .map(|rec| rec.call_site)
            .unwrap_or(call_span),
        None => call_span,
    };
    let line_num = if let Some((sm, sf)) = host.source_file {
        if let Ok(loc) = sm.lookup_line(effective_span.lo()) {
            loc.line + 1
        } else if let Some(src) = sf.src.as_deref() {
            let rel = effective_span.lo().0.saturating_sub(sf.start_pos.0) as usize;
            let prefix_len = rel.min(src.len());
            src.as_bytes()[..prefix_len]
                .iter()
                .filter(|&&b| b == b'\n')
                .count()
                + 1
        } else {
            1
        }
    } else {
        1
    };
    Ok(vec![
        MacroToken::new(
            TokenKind::Int,
            line_num.to_string(),
            call_span,
            TokenSpacing::Joint,
            Some(exp_id),
        ),
        MacroToken::new(
            TokenKind::Id,
            "usize",
            call_span,
            TokenSpacing::Alone,
            Some(exp_id),
        ),
    ])
}

fn expand_builtin_file(
    arg_tokens: &[MacroToken],
    host: &ConstructionHost<'_, '_>,
    call_span: Span,
    exp_id: ExpansionId,
) -> Result<Vec<MacroToken>, MacroError> {
    if !arg_tokens.is_empty() {
        return Err(MacroError::new(
            MacroErrorKind::AstInputParseError,
            "`@builtin.file()` takes no arguments",
            arg_tokens[0].span,
        ));
    }
    let path_str = match host.source_file {
        Some((_, sf)) => match &sf.name {
            FileName::Custom(name) => name.clone(),
            other => other.display(FileNameDisplayPreference::Local).to_string(),
        },
        None => "<unknown>".to_string(),
    };
    let encoded = encode_flurry_string_literal(&path_str);
    Ok(vec![MacroToken::new(
        TokenKind::Str,
        encoded,
        call_span,
        TokenSpacing::Alone,
        Some(exp_id),
    )])
}

fn resolve_sandboxed_include_path(
    arg_tokens: &[MacroToken],
    host: &ConstructionHost<'_, '_>,
    macro_name: &str,
    call_span: Span,
) -> Result<PathBuf, MacroError> {
    let [path_tok] = arg_tokens else {
        return Err(MacroError::new(
            MacroErrorKind::AstInputParseError,
            format!("`@{macro_name}` expects a single relative string literal path"),
            arg_tokens.first().map(|t| t.span).unwrap_or(call_span),
        ));
    };
    if path_tok.kind != TokenKind::Str {
        return Err(MacroError::new(
            MacroErrorKind::AstInputParseError,
            format!(
                "`@{macro_name}` expects a string literal path, found `{}`",
                path_tok.text
            ),
            path_tok.span,
        ));
    }
    let rel_str = decode_flurry_string_literal(&path_tok.text, path_tok.span)?;
    if rel_str.is_empty() || rel_str.contains('\0') {
        return Err(MacroError::new(
            MacroErrorKind::HandlerExecutionError,
            format!(
                "`@{macro_name}` path violation: path must be a non-empty relative path without NUL bytes"
            ),
            path_tok.span,
        ));
    }
    let rel_path = Path::new(&rel_str);
    if rel_path.is_absolute() {
        return Err(MacroError::new(
            MacroErrorKind::HandlerExecutionError,
            format!("`@{macro_name}` path violation: absolute path `{rel_str}` is forbidden"),
            path_tok.span,
        ));
    }
    for comp in rel_path.components() {
        if matches!(
            comp,
            Component::ParentDir | Component::RootDir | Component::Prefix(_)
        ) {
            return Err(MacroError::new(
                MacroErrorKind::HandlerExecutionError,
                format!(
                    "`@{macro_name}` path violation: `{rel_str}` cannot traverse outside the source directory"
                ),
                path_tok.span,
            ));
        }
    }
    let Some((_, sf)) = host.source_file else {
        return Err(MacroError::new(
            MacroErrorKind::HandlerExecutionError,
            format!("`@{macro_name}` requires a real filesystem source file"),
            call_span,
        ));
    };
    let FileName::Real(real) = &sf.name else {
        return Err(MacroError::new(
            MacroErrorKind::HandlerExecutionError,
            format!("`@{macro_name}` requires a real filesystem source file"),
            call_span,
        ));
    };
    let Some(local_path) = real.local_path() else {
        return Err(MacroError::new(
            MacroErrorKind::HandlerExecutionError,
            format!("`@{macro_name}` requires a local filesystem source file"),
            call_span,
        ));
    };
    let base_dir = local_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let canonical_base = std::fs::canonicalize(base_dir).map_err(|err| {
        MacroError::new(
            MacroErrorKind::HandlerExecutionError,
            format!("`@{macro_name}` failed to resolve source directory: {err}"),
            call_span,
        )
    })?;
    let candidate = canonical_base.join(rel_path);
    let canonical_target = std::fs::canonicalize(&candidate).map_err(|err| {
        MacroError::new(
            MacroErrorKind::HandlerExecutionError,
            format!("`@{macro_name}` could not read `{rel_str}`: {err}"),
            path_tok.span,
        )
    })?;
    if !canonical_target.starts_with(&canonical_base) {
        return Err(MacroError::new(
            MacroErrorKind::HandlerExecutionError,
            format!(
                "`@{macro_name}` path violation: `{rel_str}` escapes the source directory sandbox"
            ),
            path_tok.span,
        ));
    }
    if !canonical_target.is_file() {
        return Err(MacroError::new(
            MacroErrorKind::HandlerExecutionError,
            format!("`@{macro_name}` target `{rel_str}` is not a regular file"),
            path_tok.span,
        ));
    }
    Ok(canonical_target)
}

fn read_bounded_include_file(
    path: &Path,
    macro_name: &str,
    call_span: Span,
) -> Result<Vec<u8>, MacroError> {
    let metadata = std::fs::metadata(path).map_err(|err| {
        MacroError::new(
            MacroErrorKind::HandlerExecutionError,
            format!("`@{macro_name}` failed to inspect file: {err}"),
            call_span,
        )
    })?;
    if metadata.len() as usize > MAX_BUILTIN_INCLUDE_BYTES {
        return Err(MacroError::new(
            MacroErrorKind::BudgetExhausted,
            format!(
                "`@{macro_name}` file size ({} bytes) exceeds maximum limit ({MAX_BUILTIN_INCLUDE_BYTES} bytes)",
                metadata.len()
            ),
            call_span,
        ));
    }
    std::fs::read(path).map_err(|err| {
        MacroError::new(
            MacroErrorKind::HandlerExecutionError,
            format!("`@{macro_name}` failed to read file: {err}"),
            call_span,
        )
    })
}

fn expand_builtin_include_str(
    arg_tokens: &[MacroToken],
    host: &mut ConstructionHost<'_, '_>,
    call_span: Span,
    exp_id: ExpansionId,
) -> Result<Vec<MacroToken>, MacroError> {
    let target =
        resolve_sandboxed_include_path(arg_tokens, host, "builtin.include_str", call_span)?;
    let bytes = read_bounded_include_file(&target, "builtin.include_str", call_span)?;
    host.observed_inputs.record_file(target, &bytes);
    let text = String::from_utf8(bytes).map_err(|err| {
        MacroError::new(
            MacroErrorKind::HandlerExecutionError,
            format!("`@builtin.include_str` file is not valid UTF-8: {err}"),
            call_span,
        )
    })?;
    let encoded = encode_flurry_string_literal(&text);
    Ok(vec![MacroToken::new(
        TokenKind::Str,
        encoded,
        call_span,
        TokenSpacing::Alone,
        Some(exp_id),
    )])
}

fn expand_builtin_include_bytes(
    arg_tokens: &[MacroToken],
    host: &mut ConstructionHost<'_, '_>,
    call_span: Span,
    exp_id: ExpansionId,
    budget: &mut MacroBudget,
) -> Result<Vec<MacroToken>, MacroError> {
    let target =
        resolve_sandboxed_include_path(arg_tokens, host, "builtin.include_bytes", call_span)?;
    let bytes = read_bounded_include_file(&target, "builtin.include_bytes", call_span)?;
    host.observed_inputs.record_file(target, &bytes);
    let estimated_tokens = bytes.len().saturating_mul(3).saturating_add(2);
    if budget.used_tokens.saturating_add(estimated_tokens) > budget.max_tokens {
        return Err(MacroError::new(
            MacroErrorKind::BudgetExhausted,
            format!(
                "`@builtin.include_bytes` output ({estimated_tokens} tokens) exceeds macro token budget ({})",
                budget.max_tokens
            ),
            call_span,
        ));
    }
    let mut out = Vec::with_capacity(estimated_tokens);
    out.push(MacroToken::new(
        TokenKind::LBracket,
        "[",
        call_span,
        TokenSpacing::Joint,
        Some(exp_id),
    ));
    for (idx, byte) in bytes.iter().enumerate() {
        let is_last = idx + 1 == bytes.len();
        out.push(MacroToken::new(
            TokenKind::Int,
            byte.to_string(),
            call_span,
            TokenSpacing::Joint,
            Some(exp_id),
        ));
        out.push(MacroToken::new(
            TokenKind::Id,
            "u8",
            call_span,
            if is_last {
                TokenSpacing::Joint
            } else {
                TokenSpacing::Joint
            },
            Some(exp_id),
        ));
        if !is_last {
            out.push(MacroToken::new(
                TokenKind::Comma,
                ",",
                call_span,
                TokenSpacing::Alone,
                Some(exp_id),
            ));
        }
    }
    out.push(MacroToken::new(
        TokenKind::RBracket,
        "]",
        call_span,
        TokenSpacing::Alone,
        Some(exp_id),
    ));
    Ok(out)
}

enum EnvDefault {
    Str(String),
    Null,
}

fn expand_builtin_env(
    arg_tokens: &[MacroToken],
    host: &mut ConstructionHost<'_, '_>,
    call_span: Span,
    exp_id: ExpansionId,
) -> Result<Vec<MacroToken>, MacroError> {
    if arg_tokens.is_empty() {
        return Err(MacroError::new(
            MacroErrorKind::AstInputParseError,
            "`@builtin.env` requires an environment variable name string literal",
            call_span,
        ));
    }
    let parts = split_top_level_args(arg_tokens, "builtin.env", call_span)?;
    if parts.len() > 2 {
        return Err(MacroError::new(
            MacroErrorKind::AstInputParseError,
            "`@builtin.env` accepts at most 2 arguments: `(name)` or `(name, .default = ...)`",
            call_span,
        ));
    }
    let [name_tok] = parts[0] else {
        return Err(MacroError::new(
            MacroErrorKind::AstInputParseError,
            "`@builtin.env` first argument must be a string literal environment variable name",
            parts[0].first().map(|t| t.span).unwrap_or(call_span),
        ));
    };
    if name_tok.kind != TokenKind::Str {
        return Err(MacroError::new(
            MacroErrorKind::AstInputParseError,
            format!(
                "`@builtin.env` expects a string literal variable name, found `{}`",
                name_tok.text
            ),
            name_tok.span,
        ));
    }
    let var_name = decode_flurry_string_literal(&name_tok.text, name_tok.span)?;
    if var_name.is_empty() || var_name.contains('=') || var_name.contains('\0') {
        return Err(MacroError::new(
            MacroErrorKind::HandlerExecutionError,
            format!("`@builtin.env` invalid environment variable name `{var_name}`"),
            name_tok.span,
        ));
    }
    let default_val = if let Some(second) = parts.get(1) {
        match second {
            [dot, key, eq, val]
                if dot.kind == TokenKind::Dot
                    && key.kind == TokenKind::Id
                    && key.text == "default"
                    && eq.kind == TokenKind::Eq =>
            {
                match val.kind {
                    TokenKind::Str => Some(EnvDefault::Str(decode_flurry_string_literal(
                        &val.text, val.span,
                    )?)),
                    TokenKind::Null => Some(EnvDefault::Null),
                    _ => {
                        return Err(MacroError::new(
                            MacroErrorKind::AstInputParseError,
                            "`@builtin.env` `.default` must be a string literal or `null`",
                            val.span,
                        ));
                    }
                }
            }
            _ => {
                return Err(MacroError::new(
                    MacroErrorKind::AstInputParseError,
                    "`@builtin.env` second argument must be `.default = \"...\"` or `.default = null`",
                    second.first().map(|t| t.span).unwrap_or(call_span),
                ));
            }
        }
    } else {
        None
    };

    match std::env::var(&var_name) {
        Ok(val) => {
            host.observed_inputs.record_env(var_name, Some(&val));
            let encoded = encode_flurry_string_literal(&val);
            Ok(vec![MacroToken::new(
                TokenKind::Str,
                encoded,
                call_span,
                TokenSpacing::Alone,
                Some(exp_id),
            )])
        }
        Err(_) => {
            host.observed_inputs.record_env(var_name.clone(), None);
            match default_val {
                Some(EnvDefault::Str(fallback)) => {
                    let encoded = encode_flurry_string_literal(&fallback);
                    Ok(vec![MacroToken::new(
                        TokenKind::Str,
                        encoded,
                        call_span,
                        TokenSpacing::Alone,
                        Some(exp_id),
                    )])
                }
                Some(EnvDefault::Null) => Ok(vec![MacroToken::new(
                    TokenKind::Null,
                    "null",
                    call_span,
                    TokenSpacing::Alone,
                    Some(exp_id),
                )]),
                None => Err(MacroError::new(
                    MacroErrorKind::HandlerExecutionError,
                    format!(
                        "environment variable `{var_name}` is not set for `@builtin.env` (pass `.default = \"...\"` or `.default = null` for a fallback)"
                    ),
                    name_tok.span,
                )),
            }
        }
    }
}
