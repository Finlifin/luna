//! Stage 3 source-level diffing, `TopLevelSpanTable` classification, and
//! single-item incremental re-parsing with guaranteed semantic equivalence.
use crate::parser::Parser;
use ast::{Ast, NodeBuilder, NodeIndex, NodeKind, TopLevelSpanTable, is_delimiter_balanced};
use diagnostic::DiagnosticContext;
use rustc_span::{BytePos, DUMMY_SP, SourceMap, Span};
use std::fmt;

/// Why a source edit could not be handled by single-item incremental re-parsing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FullReparseReason {
    EmptyOldTable,
    OutsideItemEdit,
    MultiItemEdit,
    DelimiterImbalance,
    StructuralSplitOrError,
}

impl FullReparseReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::EmptyOldTable => "empty-old-table",
            Self::OutsideItemEdit => "outside-item-edit",
            Self::MultiItemEdit => "multi-item-edit",
            Self::DelimiterImbalance => "delimiter-imbalance",
            Self::StructuralSplitOrError => "structural-split-or-error",
        }
    }
}

impl fmt::Display for FullReparseReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Classification of a source diff against a previous [`TopLevelSpanTable`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TopLevelDiffKind {
    /// `old_src == new_src`; no re-parsing needed.
    Unchanged,
    /// Edit is strictly contained inside a single delimiter-balanced top-level item.
    SingleItem {
        item_index: usize,
        new_item_start: usize,
        new_item_end: usize,
    },
    /// Structural, multi-item, boundary, or delimiter-imbalanced edit requiring full re-parse.
    FullReparse { reason: FullReparseReason },
}

/// Minimal byte-interval diff between `old_src` and `new_src` classified against `TopLevelSpanTable`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TopLevelDiff {
    pub edit_start: usize,
    pub old_edit_end: usize,
    pub new_edit_end: usize,
    pub byte_delta: i64,
    pub kind: TopLevelDiffKind,
}

impl fmt::Display for TopLevelDiff {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "(top-level-diff (old-range {} {}) (new-range {} {}) (delta {}) (kind ",
            self.edit_start, self.old_edit_end, self.edit_start, self.new_edit_end, self.byte_delta
        )?;
        match self.kind {
            TopLevelDiffKind::Unchanged => f.write_str("unchanged")?,
            TopLevelDiffKind::SingleItem {
                item_index,
                new_item_start,
                new_item_end,
            } => write!(
                f,
                "(single-item {item_index} (new-range {new_item_start} {new_item_end}))"
            )?,
            TopLevelDiffKind::FullReparse { reason } => {
                write!(f, "(full-reparse {reason})")?;
            }
        }
        f.write_str("))")
    }
}

/// Result of [`reparse_incremental`].
#[derive(Debug, Clone)]
pub struct IncrementalReparseOutput {
    pub ast: Ast,
    pub span_table: TopLevelSpanTable,
    pub diff: TopLevelDiff,
    /// `true` iff unchanged top-level subtrees were reused (or input was unchanged).
    pub reused_unchanged_items: bool,
    /// Number of unchanged top-level items reused from `old_ast`.
    pub reused_item_count: usize,
    /// `true` iff zero lex/parse errors occurred.
    pub ok: bool,
}

/// Compute the minimal changed UTF-8 byte interval `[edit_start, old_edit_end)` ->
/// `[edit_start, new_edit_end)` and classify whether the edit is contained inside
/// a single delimiter-balanced top-level item of `old_table`.
pub fn diff_top_level_items(
    old_src: &str,
    new_src: &str,
    old_table: &TopLevelSpanTable,
) -> TopLevelDiff {
    if old_src == new_src {
        return TopLevelDiff {
            edit_start: 0,
            old_edit_end: 0,
            new_edit_end: 0,
            byte_delta: 0,
            kind: TopLevelDiffKind::Unchanged,
        };
    }

    let old_bytes = old_src.as_bytes();
    let new_bytes = new_src.as_bytes();
    let byte_delta = (new_bytes.len() as i64) - (old_bytes.len() as i64);

    // Longest common prefix aligned to UTF-8 char boundaries in both strings.
    let mut prefix = old_bytes
        .iter()
        .zip(new_bytes.iter())
        .take_while(|(a, b)| a == b)
        .count();
    while prefix > 0 && (!old_src.is_char_boundary(prefix) || !new_src.is_char_boundary(prefix)) {
        prefix -= 1;
    }

    // Longest common suffix within the remaining tail, aligned to UTF-8 char boundaries.
    let max_suffix = (old_bytes.len() - prefix).min(new_bytes.len() - prefix);
    let mut suffix = 0usize;
    while suffix < max_suffix
        && old_bytes[old_bytes.len() - 1 - suffix] == new_bytes[new_bytes.len() - 1 - suffix]
    {
        suffix += 1;
    }
    while suffix > 0
        && (!old_src.is_char_boundary(old_bytes.len() - suffix)
            || !new_src.is_char_boundary(new_bytes.len() - suffix))
    {
        suffix -= 1;
    }

    let edit_start = prefix;
    let old_edit_end = old_bytes.len() - suffix;
    let new_edit_end = new_bytes.len() - suffix;

    if old_table.is_empty() {
        return TopLevelDiff {
            edit_start,
            old_edit_end,
            new_edit_end,
            byte_delta,
            kind: TopLevelDiffKind::FullReparse {
                reason: FullReparseReason::EmptyOldTable,
            },
        };
    }

    // Check how many items intersect or touch [edit_start, old_edit_end].
    let start_u32 = edit_start as u32;
    let end_u32 = old_edit_end as u32;

    let Some(candidate) = old_table.item_covering_range(start_u32, end_u32) else {
        // Distinguish multi-item overlap from edit completely outside any item.
        let overlaps_any = old_table
            .items
            .iter()
            .any(|item| item.start < end_u32 && start_u32 < item.end);
        let reason = if overlaps_any {
            FullReparseReason::MultiItemEdit
        } else {
            FullReparseReason::OutsideItemEdit
        };
        return TopLevelDiff {
            edit_start,
            old_edit_end,
            new_edit_end,
            byte_delta,
            kind: TopLevelDiffKind::FullReparse { reason },
        };
    };

    // Edits touching an exact item boundary are only eligible for single-item re-parse
    // if they are pure token-continuation edits (no whitespace, comments, semicolons, or braces).
    let touches_boundary = start_u32 == candidate.start || end_u32 == candidate.end;
    if touches_boundary {
        let added = &new_src[edit_start..new_edit_end];
        let removed = &old_src[edit_start..old_edit_end];
        let is_boundary_safe = |s: &str| {
            !s.is_empty()
                && s.chars().all(|c| {
                    !c.is_whitespace() && !matches!(c, ';' | '{' | '}' | '(' | ')' | '[' | ']')
                })
        };
        let added_ok = added.is_empty() || is_boundary_safe(added);
        let removed_ok = removed.is_empty() || is_boundary_safe(removed);
        if !(added_ok && removed_ok) {
            return TopLevelDiff {
                edit_start,
                old_edit_end,
                new_edit_end,
                byte_delta,
                kind: TopLevelDiffKind::FullReparse {
                    reason: FullReparseReason::OutsideItemEdit,
                },
            };
        }
    }

    let new_item_start = candidate.start as usize;
    let Some(new_item_end_i64) = i64::from(candidate.end).checked_add(byte_delta) else {
        return TopLevelDiff {
            edit_start,
            old_edit_end,
            new_edit_end,
            byte_delta,
            kind: TopLevelDiffKind::FullReparse {
                reason: FullReparseReason::DelimiterImbalance,
            },
        };
    };
    let Ok(new_item_end) = usize::try_from(new_item_end_i64) else {
        return TopLevelDiff {
            edit_start,
            old_edit_end,
            new_edit_end,
            byte_delta,
            kind: TopLevelDiffKind::FullReparse {
                reason: FullReparseReason::DelimiterImbalance,
            },
        };
    };

    if new_item_start > new_item_end
        || new_item_end > new_src.len()
        || !new_src.is_char_boundary(new_item_start)
        || !new_src.is_char_boundary(new_item_end)
    {
        return TopLevelDiff {
            edit_start,
            old_edit_end,
            new_edit_end,
            byte_delta,
            kind: TopLevelDiffKind::FullReparse {
                reason: FullReparseReason::DelimiterImbalance,
            },
        };
    }

    let new_slice = &new_src[new_item_start..new_item_end];
    if !candidate.balanced || !is_delimiter_balanced(new_slice) {
        return TopLevelDiff {
            edit_start,
            old_edit_end,
            new_edit_end,
            byte_delta,
            kind: TopLevelDiffKind::FullReparse {
                reason: FullReparseReason::DelimiterImbalance,
            },
        };
    }

    TopLevelDiff {
        edit_start,
        old_edit_end,
        new_edit_end,
        byte_delta,
        kind: TopLevelDiffKind::SingleItem {
            item_index: candidate.item_index,
            new_item_start,
            new_item_end,
        },
    }
}

/// Incrementally re-parse `new_src`, reusing unchanged top-level subtrees from `old_ast`
/// (with rebased spans) whenever the edit is contained in a single delimiter-balanced
/// top-level item. Falls back to full fresh parsing whenever structural equivalence
/// cannot be guaranteed.
pub fn reparse_incremental(
    source_map: &SourceMap,
    diag_ctx: &DiagnosticContext,
    old_ast: &Ast,
    old_src: &str,
    new_src: &str,
    old_table: &TopLevelSpanTable,
    new_file_byte_pos: BytePos,
) -> IncrementalReparseOutput {
    let diff = diff_top_level_items(old_src, new_src, old_table);

    match diff.kind {
        TopLevelDiffKind::Unchanged => {
            let mut ast = old_ast.clone();
            ast.rebase(new_file_byte_pos);
            let span_table = TopLevelSpanTable::from_ast(&ast, new_src);
            let reused = span_table.len();
            return IncrementalReparseOutput {
                ast,
                span_table,
                diff,
                reused_unchanged_items: true,
                reused_item_count: reused,
                ok: true,
            };
        }
        TopLevelDiffKind::SingleItem {
            item_index,
            new_item_start,
            new_item_end,
        } => {
            if let Some(output) = try_single_item_reparse(
                source_map,
                old_ast,
                new_src,
                old_table,
                new_file_byte_pos,
                diff,
                item_index,
                new_item_start,
                new_item_end,
            ) {
                return output;
            }
            // Fall back to full fresh parse when single-item parse had errors or split items.
            let fallback_diff = TopLevelDiff {
                kind: TopLevelDiffKind::FullReparse {
                    reason: FullReparseReason::StructuralSplitOrError,
                },
                ..diff
            };
            return full_fresh_parse(
                source_map,
                diag_ctx,
                new_src,
                new_file_byte_pos,
                fallback_diff,
            );
        }
        TopLevelDiffKind::FullReparse { .. } => {
            full_fresh_parse(source_map, diag_ctx, new_src, new_file_byte_pos, diff)
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn try_single_item_reparse(
    source_map: &SourceMap,
    old_ast: &Ast,
    new_src: &str,
    old_table: &TopLevelSpanTable,
    new_file_byte_pos: BytePos,
    diff: TopLevelDiff,
    item_index: usize,
    new_item_start: usize,
    new_item_end: usize,
) -> Option<IncrementalReparseOutput> {
    if old_ast.get_node_kind(old_ast.root) != Some(NodeKind::FileScope) {
        return None;
    }
    let old_root_children = old_ast.get_children(old_ast.root);
    let old_list_handle = *old_root_children.first()?;
    let old_items = old_ast.get_multi_child_slice(old_list_handle)?;
    if item_index >= old_items.len() || old_items.len() != old_table.items.len() {
        return None;
    }
    // Verify table alignment with `FileScope` children order.
    for (idx, item) in old_table.items.iter().enumerate() {
        if item.item_index != idx || item.node != old_items[idx] {
            return None;
        }
    }

    let item_slice = new_src.get(new_item_start..new_item_end)?;
    let item_base_pos = new_file_byte_pos + BytePos(new_item_start as u32);
    let (tokens, symbols, lex_errors) = lex::lex(item_slice, item_base_pos);
    if !lex_errors.is_empty() {
        return None;
    }

    let mut item_parser = Parser::new(source_map, tokens, symbols, item_base_pos);
    let item_diag = DiagnosticContext::new(source_map);
    let item_ok = item_parser.parse(&item_diag);
    if !item_ok || item_parser.has_errors() {
        return None;
    }
    let item_ast = item_parser.finalize();
    if item_ast.get_node_kind(item_ast.root) != Some(NodeKind::FileScope) {
        return None;
    }
    let reparsed_list = *item_ast.get_children(item_ast.root).first()?;
    let reparsed_items = item_ast.get_multi_child_slice(reparsed_list)?;
    if reparsed_items.len() != 1 {
        return None;
    }
    let reparsed_node = reparsed_items[0];

    let base_shift = i64::from(new_file_byte_pos.0) - i64::from(old_ast.file_byte_pos.0);
    let mut merged = Ast::new(new_file_byte_pos);
    let mut new_top_nodes: Vec<NodeIndex> = Vec::with_capacity(old_items.len());

    for (idx, &old_item_node) in old_items.iter().enumerate() {
        if idx < item_index {
            let cloned = old_ast.clone_subtree_into(old_item_node, &mut merged, base_shift);
            new_top_nodes.push(cloned);
        } else if idx == item_index {
            let cloned = item_ast.clone_subtree_into(reparsed_node, &mut merged, 0);
            new_top_nodes.push(cloned);
        } else {
            let delta = base_shift + diff.byte_delta;
            let cloned = old_ast.clone_subtree_into(old_item_node, &mut merged, delta);
            new_top_nodes.push(cloned);
        }
    }

    let old_root_span = old_ast.get_span(old_ast.root).unwrap_or(DUMMY_SP);
    let new_root_span = if old_root_span == DUMMY_SP {
        DUMMY_SP
    } else {
        let lo = u32::try_from(i64::from(old_root_span.lo().0) + base_shift).ok()?;
        let hi =
            u32::try_from(i64::from(old_root_span.hi().0) + base_shift + diff.byte_delta).ok()?;
        Span::new(BytePos(lo), BytePos(hi))
    };

    let root = NodeBuilder::new(NodeKind::FileScope, new_root_span)
        .add_multiple_children(new_top_nodes)
        .build(&mut merged);
    merged.root = root;

    let span_table = TopLevelSpanTable::from_ast(&merged, new_src);
    let reused_item_count = old_items.len().saturating_sub(1);
    Some(IncrementalReparseOutput {
        ast: merged,
        span_table,
        diff,
        reused_unchanged_items: true,
        reused_item_count,
        ok: true,
    })
}

fn full_fresh_parse(
    source_map: &SourceMap,
    diag_ctx: &DiagnosticContext,
    new_src: &str,
    new_file_byte_pos: BytePos,
    diff: TopLevelDiff,
) -> IncrementalReparseOutput {
    let (tokens, symbols, lex_errors) = lex::lex(new_src, new_file_byte_pos);
    let lex_ok = lex_errors.is_empty();
    let mut parser = Parser::new(source_map, tokens, symbols, new_file_byte_pos);
    let parse_ok = parser.parse(diag_ctx);
    let ast = parser.finalize();
    let span_table = TopLevelSpanTable::from_ast(&ast, new_src);
    IncrementalReparseOutput {
        ast,
        span_table,
        diff,
        reused_unchanged_items: false,
        reused_item_count: 0,
        ok: lex_ok && parse_ok,
    }
}
