//! Stage 3 `TopLevelSpanTable` and Stage 4 relative-offset `SpanMap`.
use crate::{Ast, NodeIndex, NodeKind};
use rustc_span::{BytePos, DUMMY_SP, Span};
use std::fmt;

/// Return `true` iff `src` has balanced `()`, `[]`, `{}`, closed strings, and closed
/// nested `{- ... -}` block comments (ignoring Flurry take-view apostrophes like `x'view`).
pub fn is_delimiter_balanced(src: &str) -> bool {
    let bytes = src.as_bytes();
    let len = bytes.len();
    let mut pos = 0usize;
    let mut stack: Vec<u8> = Vec::new();

    while pos < len {
        let b = bytes[pos];
        // Line comment: `-- ... \n`
        if b == b'-' && bytes.get(pos + 1) == Some(&b'-') {
            pos += 2;
            while pos < len && bytes[pos] != b'\n' {
                pos += 1;
            }
            continue;
        }
        // Nested block comment: `{- ... -}`
        if b == b'{' && bytes.get(pos + 1) == Some(&b'-') {
            pos += 2;
            let mut depth = 1usize;
            while pos < len && depth > 0 {
                if bytes[pos] == b'{' && bytes.get(pos + 1) == Some(&b'-') {
                    depth += 1;
                    pos += 2;
                } else if bytes[pos] == b'-' && bytes.get(pos + 1) == Some(&b'}') {
                    depth -= 1;
                    pos += 2;
                } else {
                    pos += 1;
                }
            }
            if depth != 0 {
                return false;
            }
            continue;
        }
        // String literal: `"..."`
        if b == b'"' {
            pos += 1;
            let mut closed = false;
            while pos < len {
                let c = bytes[pos];
                if c == b'\\' {
                    pos += 2;
                    continue;
                }
                if c == b'"' {
                    pos += 1;
                    closed = true;
                    break;
                }
                if c == b'\n' {
                    return false;
                }
                pos += 1;
            }
            if !closed {
                return false;
            }
            continue;
        }
        // Char literal (distinguished from take-view `expr'view`)
        if b == b'\'' {
            if let Some(after) = try_skip_char_literal(src, pos) {
                pos = after;
                continue;
            }
            pos += 1;
            continue;
        }

        match b {
            b'(' | b'[' | b'{' => stack.push(b),
            b')' => {
                if stack.pop() != Some(b'(') {
                    return false;
                }
            }
            b']' => {
                if stack.pop() != Some(b'[') {
                    return false;
                }
            }
            b'}' => {
                if stack.pop() != Some(b'{') {
                    return false;
                }
            }
            _ => {}
        }
        pos += 1;
    }

    stack.is_empty()
}

fn try_skip_char_literal(src: &str, start: usize) -> Option<usize> {
    let bytes = src.as_bytes();
    let len = bytes.len();
    let mut pos = start + 1;
    let ch = src.get(pos..)?.chars().next()?;
    if ch == '\n' || ch == '\r' || ch == '\'' {
        return None;
    }
    if ch == '\\' {
        pos += 1;
        let esc = src.get(pos..)?.chars().next()?;
        match esc {
            '\\' | '\'' | '"' | 'n' | 'r' | 't' | '0' | '$' => {
                pos += 1;
            }
            'x' => {
                pos += 1;
                if bytes.get(pos) != Some(&b'{') {
                    return None;
                }
                pos += 1;
                let hex_start = pos;
                while pos < len && bytes[pos] != b'}' {
                    if !bytes[pos].is_ascii_hexdigit() {
                        return None;
                    }
                    pos += 1;
                }
                if pos == hex_start || pos - hex_start > 6 || bytes.get(pos) != Some(&b'}') {
                    return None;
                }
                pos += 1;
            }
            _ => return None,
        }
    } else {
        pos += ch.len_utf8();
    }
    if bytes.get(pos) == Some(&b'\'') {
        Some(pos + 1)
    } else {
        None
    }
}

/// Byte range of a single top-level item in a parsed source file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TopLevelItemSpan {
    /// 0-based index of the item within the `FileScope`.
    pub item_index: usize,
    /// Root `NodeIndex` of this top-level item in the `Ast`.
    pub node: NodeIndex,
    /// File-relative inclusive start byte offset.
    pub start: u32,
    /// File-relative exclusive end byte offset.
    pub end: u32,
    /// Whether `src[start..end]` is delimiter-balanced.
    pub balanced: bool,
}

impl TopLevelItemSpan {
    pub fn span_in_file(&self, file_byte_pos: BytePos) -> Span {
        Span::new(
            file_byte_pos + BytePos(self.start),
            file_byte_pos + BytePos(self.end),
        )
    }

    pub fn byte_len(&self) -> u32 {
        self.end.saturating_sub(self.start)
    }
}

impl fmt::Display for TopLevelItemSpan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "(item {} (node {}) (range {} {}) (balanced {}))",
            self.item_index, self.node, self.start, self.end, self.balanced
        )
    }
}

/// Sorted table of top-level item byte ranges for a single file (Stage 3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TopLevelSpanTable {
    pub file_byte_pos: BytePos,
    pub items: Vec<TopLevelItemSpan>,
}

impl TopLevelSpanTable {
    /// Build a `TopLevelSpanTable` from a parsed file `Ast` and its source text.
    pub fn from_ast(ast: &Ast, src: &str) -> Self {
        let mut items = Vec::new();
        let file_base = ast.file_byte_pos.0;
        let src_len = src.len() as u32;

        if ast.get_node_kind(ast.root) == Some(NodeKind::FileScope) {
            let children = ast.get_children(ast.root);
            if let Some(&list_handle) = children.first() {
                if let Some(top_nodes) = ast.get_multi_child_slice(list_handle) {
                    for (item_index, &node) in top_nodes.iter().enumerate() {
                        let Some(span) = ast.get_span(node) else {
                            continue;
                        };
                        if span == DUMMY_SP {
                            continue;
                        }
                        let start = span.lo().0.saturating_sub(file_base).min(src_len);
                        let end = span
                            .hi()
                            .0
                            .saturating_sub(file_base)
                            .min(src_len)
                            .max(start);
                        let balanced = src
                            .get(start as usize..end as usize)
                            .is_some_and(is_delimiter_balanced);
                        items.push(TopLevelItemSpan {
                            item_index,
                            node,
                            start,
                            end,
                            balanced,
                        });
                    }
                }
            }
        }

        items.sort_by_key(|item| (item.start, item.end, item.item_index));
        Self {
            file_byte_pos: ast.file_byte_pos,
            items,
        }
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Return the top-level item whose `[start, end)` range contains `offset`.
    pub fn item_containing(&self, offset: u32) -> Option<&TopLevelItemSpan> {
        let idx = self.items.partition_point(|item| item.end <= offset);
        let candidate = self.items.get(idx)?;
        (offset >= candidate.start && offset < candidate.end).then_some(candidate)
    }

    /// Return the unique top-level item covering `[start, end]`, if any.
    pub fn item_covering_range(&self, start: u32, end: u32) -> Option<&TopLevelItemSpan> {
        if start > end {
            return None;
        }
        let idx = self.items.partition_point(|item| item.end < start);
        let candidate = self.items.get(idx)?;
        (start >= candidate.start && end <= candidate.end).then_some(candidate)
    }
}

impl fmt::Display for TopLevelSpanTable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "(top-level-span-table (file-base {}) (items",
            self.file_byte_pos.0
        )?;
        for item in &self.items {
            write!(f, " {item}")?;
        }
        f.write_str("))")
    }
}

/// Relative byte span stored in the Stage 4 `SpanMap` side table.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RelativeSpan {
    /// Owning top-level item index, or `None` for file-root/unowned nodes.
    pub item_index: Option<u32>,
    /// Inclusive offset relative to the owning item's `start` (or file start).
    pub rel_lo: u32,
    /// Exclusive offset relative to the owning item's `start` (or file start).
    pub rel_hi: u32,
    /// True if the original AST span was `DUMMY_SP`.
    pub is_dummy: bool,
}

impl RelativeSpan {
    pub const DUMMY: Self = Self {
        item_index: None,
        rel_lo: 0,
        rel_hi: 0,
        is_dummy: true,
    };
}

impl fmt::Display for RelativeSpan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.is_dummy {
            return f.write_str("(rel-span dummy)");
        }
        match self.item_index {
            Some(idx) => write!(f, "(rel-span (item {idx}) {} {})", self.rel_lo, self.rel_hi),
            None => write!(f, "(rel-span (file) {} {})", self.rel_lo, self.rel_hi),
        }
    }
}

/// Side table mapping every AST `NodeIndex` to a relative span from its enclosing
/// top-level item's start byte offset.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpanMap {
    pub entries: Vec<RelativeSpan>,
}

impl SpanMap {
    /// Build a `SpanMap` for `ast` using the item origins in `table`.
    pub fn from_ast(ast: &Ast, table: &TopLevelSpanTable) -> Self {
        let mut entries = vec![RelativeSpan::DUMMY; ast.nodes.len()];
        let file_base = ast.file_byte_pos.0;

        // Record root `FileScope` relative to file start.
        if let Some(root_span) = ast.get_span(ast.root) {
            if root_span != DUMMY_SP {
                entries[ast.root as usize] = RelativeSpan {
                    item_index: None,
                    rel_lo: root_span.lo().0.saturating_sub(file_base),
                    rel_hi: root_span.hi().0.saturating_sub(file_base),
                    is_dummy: false,
                };
            }
        }

        // Walk each top-level item and record every reachable node relative to `item.start`.
        let mut stack = Vec::new();
        for item in &table.items {
            let item_abs_start = file_base.saturating_add(item.start);
            let item_idx = item.item_index as u32;
            stack.push(item.node);
            while let Some(node) = stack.pop() {
                if node == 0 || (node as usize) >= entries.len() {
                    continue;
                }
                if let Some(span) = ast.get_span(node) {
                    if span == DUMMY_SP {
                        entries[node as usize] = RelativeSpan {
                            item_index: Some(item_idx),
                            rel_lo: 0,
                            rel_hi: 0,
                            is_dummy: true,
                        };
                    } else {
                        entries[node as usize] = RelativeSpan {
                            item_index: Some(item_idx),
                            rel_lo: span.lo().0.saturating_sub(item_abs_start),
                            rel_hi: span.hi().0.saturating_sub(item_abs_start),
                            is_dummy: false,
                        };
                    }
                }
                for child in ast.direct_child_nodes(node) {
                    stack.push(child);
                }
            }
        }

        Self { entries }
    }

    pub fn get(&self, node: NodeIndex) -> Option<RelativeSpan> {
        self.entries.get(node as usize).copied()
    }

    /// Reconstruct the absolute `Span` of `node` using `table`'s item start offsets.
    pub fn to_absolute_span(&self, node: NodeIndex, table: &TopLevelSpanTable) -> Option<Span> {
        let rel = self.get(node)?;
        if rel.is_dummy {
            return Some(DUMMY_SP);
        }
        let base = match rel.item_index {
            Some(idx) => {
                let item = table
                    .items
                    .iter()
                    .find(|item| item.item_index == idx as usize)?;
                table.file_byte_pos.0.checked_add(item.start)?
            }
            None => table.file_byte_pos.0,
        };
        let lo = base.checked_add(rel.rel_lo)?;
        let hi = base.checked_add(rel.rel_hi)?;
        Some(Span::new(BytePos(lo), BytePos(hi)))
    }
}

impl fmt::Display for SpanMap {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "(span-map (count {})", self.entries.len())?;
        for (idx, entry) in self.entries.iter().enumerate().skip(1) {
            if !entry.is_dummy {
                write!(f, " (node {idx} {entry})")?;
            }
        }
        f.write_str(")")
    }
}
