//! Token-efficient Flurry API surface outliner (`luna outline` & `flurry_outline`).
//!
//! Parses a `.fl` file, package directory (`package.fl` / `src/`), or module directory
//! (optionally expanding macros first via `macro_expander::expand_source_file`), extracts
//! declarations with their doc comments, `^attrs.*` attributes, phase/modifier markers,
//! fields, variants, associated items, clauses, and signatures — **strictly stripping
//! function bodies** — and renders both structured [`anar::json::JsonValue`] and clean
//! Flurry outline text.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use anar::analysis::normalize_path;
use anar::json::JsonValue;
use anar::position::LineIndex;
use diagnostic::DiagnosticContext;
use lex::lex;
use parse::ast::{Ast, NodeIndex, NodeKind};
use parse::parser::Parser;
use rustc_span::source_map::{FilePathMapping, SourceMap};
use rustc_span::{BytePos, FileName, RealFileName, Span};

use crate::agent::overlay::FileOverlays;

const SKIPPED_DIRS: &[&str] = &[
    ".git",
    "target",
    ".cache",
    ".vscode",
    ".idea",
    "node_modules",
    "tmp",
];

/// Configuration options for [`outline_path`].
#[derive(Debug, Clone)]
pub struct OutlineOptions {
    /// Include non-`pub` items in the outline (default: `false`).
    pub include_private: bool,
    /// Cap the number of top-level items emitted (setting `truncated: true` when clipped).
    pub max_items: Option<usize>,
    /// Run `macro_expander::expand_source_file` before parsing so macro-generated items
    /// are visible (default: `true`).
    pub expand_macros: bool,
}

impl Default for OutlineOptions {
    fn default() -> Self {
        Self {
            include_private: false,
            max_items: None,
            expand_macros: true,
        }
    }
}

/// Extract a deterministic, body-stripped API outline for `input` (single `.fl` file,
/// package directory, or module directory) with optional virtual `overlays`.
pub fn outline_path(
    input: &Path,
    overlays: &FileOverlays,
    opts: &OutlineOptions,
) -> Result<JsonValue, String> {
    let files = collect_outline_files(input, overlays)?;
    let mut all_items: Vec<OutlineItem> = Vec::new();
    let mut parse_warnings: Vec<String> = Vec::new();

    for file in &files {
        let src = match overlays.read_to_string(file) {
            Ok(s) => s,
            Err(e) => {
                parse_warnings.push(e);
                continue;
            }
        };
        let (mut file_items, warnings) = outline_single_source(file, &src, opts);
        all_items.append(&mut file_items);
        parse_warnings.extend(warnings);
    }

    // Deterministic order by (file path, start line, start col, name).
    all_items.sort_by(|a, b| {
        (&a.file, a.span.line, a.span.col, a.span.end_line, &a.name).cmp(&(
            &b.file,
            b.span.line,
            b.span.col,
            b.span.end_line,
            &b.name,
        ))
    });

    let total_items = all_items.len();
    let (shown_items, truncated) = match opts.max_items {
        Some(limit) if total_items > limit => {
            all_items.truncate(limit);
            (limit, true)
        }
        _ => (total_items, false),
    };

    let items_json: Vec<JsonValue> = all_items.iter().map(OutlineItem::to_json).collect();
    let files_json: Vec<JsonValue> = files
        .iter()
        .map(|f| JsonValue::from(f.to_string_lossy().into_owned()))
        .collect();
    let warnings_json: Vec<JsonValue> = parse_warnings.into_iter().map(JsonValue::from).collect();

    Ok(JsonValue::object([
        (
            "path",
            JsonValue::from(input.to_string_lossy().into_owned()),
        ),
        ("files_scanned", JsonValue::from(files.len())),
        ("files", JsonValue::Array(files_json)),
        ("include_private", JsonValue::from(opts.include_private)),
        ("expand_macros", JsonValue::from(opts.expand_macros)),
        ("total_items", JsonValue::from(total_items)),
        ("shown_items", JsonValue::from(shown_items)),
        ("truncated", JsonValue::from(truncated)),
        ("items", JsonValue::Array(items_json)),
        ("warnings", JsonValue::Array(warnings_json)),
    ]))
}

/// Render an outline JSON payload produced by [`outline_path`] as clean, idiomatic
/// Flurry surface syntax (grouped by file, with doc comments, attributes, fields,
/// variants, and bodyless signatures).
pub fn render_outline_flurry(json: &JsonValue) -> String {
    let mut out = String::new();
    let items = json.get_array("items").unwrap_or(&[]);
    let total = json.get_i64("total_items").unwrap_or(items.len() as i64);
    let shown = json.get_i64("shown_items").unwrap_or(items.len() as i64);
    let truncated = json.get_bool("truncated").unwrap_or(false);

    if items.is_empty() {
        out.push_str("-- (no matching declarations)\n");
        return out;
    }

    let mut current_file: Option<&str> = None;
    for item in items {
        let file = item.get_str("file").unwrap_or("");
        if current_file != Some(file) {
            if current_file.is_some() {
                out.push('\n');
            }
            if !file.is_empty() {
                out.push_str(&format!("-- file: {file}\n"));
            }
            current_file = Some(file);
        }
        render_item_flurry(item, 0, &mut out);
    }

    if truncated {
        out.push_str(&format!(
            "\n-- ... truncated: showing {shown} of {total} items (pass --max-items to adjust)\n"
        ));
    }
    out
}

fn render_item_flurry(item: &JsonValue, indent: usize, out: &mut String) {
    let pad = "    ".repeat(indent);

    if let Some(doc) = item.get_str("doc") {
        for line in doc.lines() {
            out.push_str(&pad);
            if line.is_empty() {
                out.push_str("---\n");
            } else {
                out.push_str("--- ");
                out.push_str(line);
                out.push('\n');
            }
        }
    }

    if let Some(attrs) = item.get_array("attributes") {
        for attr in attrs {
            if let Some(s) = attr.as_str() {
                out.push_str(&pad);
                out.push_str(s);
                out.push('\n');
            }
        }
    }

    let sig = item.get_str("signature").unwrap_or("");
    let children = item.get_array("children").unwrap_or(&[]);
    let kind = item.get_str("kind").unwrap_or("");
    let is_container = matches!(
        kind,
        "struct"
            | "enum"
            | "error"
            | "union"
            | "trait"
            | "impl"
            | "extend"
            | "module"
            | "effect_enum"
    );

    if is_container && !children.is_empty() {
        out.push_str(&pad);
        out.push_str(sig.trim_end());
        out.push_str(" {\n");
        for child in children {
            render_item_flurry(child, indent + 1, out);
        }
        out.push_str(&pad);
        out.push_str("}\n");
    } else if is_container && kind != "module" {
        out.push_str(&pad);
        out.push_str(sig.trim_end());
        out.push_str(" {}\n");
    } else {
        out.push_str(&pad);
        out.push_str(sig.trim_end());
        if !sig.trim_end().ends_with(';')
            && !sig.trim_end().ends_with(',')
            && !sig.trim_end().ends_with('}')
        {
            if matches!(kind, "field" | "variant" | "union_variant") {
                out.push(',');
            } else {
                out.push(';');
            }
        }
        out.push('\n');
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct OutlineSpan {
    line: usize,
    col: usize,
    end_line: usize,
    end_col: usize,
}

impl OutlineSpan {
    fn to_json(self) -> JsonValue {
        JsonValue::object([
            ("line", JsonValue::from(self.line)),
            ("col", JsonValue::from(self.col)),
            ("end_line", JsonValue::from(self.end_line)),
            ("end_col", JsonValue::from(self.end_col)),
        ])
    }
}

#[derive(Debug, Clone)]
struct OutlineItem {
    name: String,
    kind: &'static str,
    visibility: &'static str,
    phase: &'static str,
    is_error_type: bool,
    file: String,
    span: OutlineSpan,
    attributes: Vec<String>,
    doc: Option<String>,
    signature: String,
    children: Vec<OutlineItem>,
}

impl OutlineItem {
    fn to_json(&self) -> JsonValue {
        let mut fields = vec![
            ("name", JsonValue::from(self.name.as_str())),
            ("kind", JsonValue::from(self.kind)),
            ("visibility", JsonValue::from(self.visibility)),
            ("phase", JsonValue::from(self.phase)),
            ("file", JsonValue::from(self.file.as_str())),
            ("span", self.span.to_json()),
            ("signature", JsonValue::from(self.signature.as_str())),
            (
                "attributes",
                JsonValue::Array(
                    self.attributes
                        .iter()
                        .cloned()
                        .map(JsonValue::from)
                        .collect(),
                ),
            ),
            (
                "children",
                JsonValue::Array(self.children.iter().map(OutlineItem::to_json).collect()),
            ),
        ];
        if self.is_error_type {
            fields.push(("is_error_type", JsonValue::from(true)));
        }
        if let Some(ref doc) = self.doc {
            fields.push(("doc", JsonValue::from(doc.as_str())));
        }
        JsonValue::object(fields)
    }
}

fn collect_outline_files(input: &Path, overlays: &FileOverlays) -> Result<Vec<PathBuf>, String> {
    let norm = normalize_path(input);

    // If `input` is an overlaid file that doesn't exist on disk yet, accept it directly.
    if overlays.get(&norm).is_some() || overlays.get(input).is_some() {
        return Ok(vec![norm]);
    }

    if norm.is_file() {
        return Ok(vec![norm]);
    }

    if !norm.is_dir() {
        return Err(format!("outline path '{}' does not exist", input.display()));
    }

    // For a package directory with `package.fl` + `src/`, scan `src/` (plus any root `.fl`
    // source files other than `package.fl`/`flurryfmt.fl`).
    let scan_root = if norm.join("package.fl").is_file() && norm.join("src").is_dir() {
        norm.join("src")
    } else {
        norm.clone()
    };

    let mut files = BTreeSet::new();
    walk_fl_files(&scan_root, &scan_root, &mut files);

    // Also include any virtual overlaid `.fl` files under `scan_root` (or `norm`) not yet on disk.
    for ov_path in overlays.entries.keys() {
        if (ov_path.starts_with(&scan_root) || ov_path.starts_with(&norm))
            && ov_path.extension().is_some_and(|e| e == "fl")
            && ov_path
                .file_name()
                .is_none_or(|n| n != "package.fl" && n != "flurryfmt.fl")
        {
            files.insert(ov_path.clone());
        }
    }

    Ok(files.into_iter().collect())
}

fn walk_fl_files(root: &Path, dir: &Path, out: &mut BTreeSet<PathBuf>) {
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = rd.filter_map(Result::ok).collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str.starts_with('.') || SKIPPED_DIRS.contains(&name_str.as_ref()) {
            continue;
        }
        if entry.file_type().is_ok_and(|ft| ft.is_symlink()) {
            continue;
        }
        let path = entry.path();
        if path.is_dir() {
            // Do not cross into nested independent packages.
            if path != root && path.join("package.fl").is_file() {
                continue;
            }
            walk_fl_files(root, &path, out);
        } else if path.extension().is_some_and(|e| e == "fl")
            && name_str != "flurryfmt.fl"
            && !(dir == root && name_str == "package.fl")
        {
            out.insert(normalize_path(&path));
        }
    }
}

fn outline_single_source(
    file: &Path,
    src: &str,
    opts: &OutlineOptions,
) -> (Vec<OutlineItem>, Vec<String>) {
    let mut warnings = Vec::new();
    let source_map = SourceMap::new(FilePathMapping::empty());
    let _ = source_map.new_source_file(FileName::Custom("dummy".into()), " ".into());
    let sf = source_map.new_source_file(
        FileName::Real(RealFileName::LocalPath(file.to_path_buf())),
        src.to_owned(),
    );

    let (tokens, symbols, start_pos, active_text, was_expanded) = if opts.expand_macros {
        let mut budget = macro_expander::MacroBudget::default();
        match macro_expander::expand_source_file(&source_map, &sf, &mut budget) {
            Ok((expanded, _lex_errors)) => {
                let text = expanded.source_text.unwrap_or_else(|| src.to_owned());
                (
                    expanded.tokens,
                    expanded.symbols,
                    expanded.start_pos,
                    text,
                    expanded.expanded,
                )
            }
            Err(err) => {
                warnings.push(format!(
                    "macro expansion skipped for '{}': {}",
                    file.display(),
                    err.message
                ));
                let (toks, syms, _) = lex(src, sf.start_pos);
                (toks, syms, sf.start_pos, src.to_owned(), false)
            }
        }
    } else {
        let (toks, syms, _) = lex(src, sf.start_pos);
        (toks, syms, sf.start_pos, src.to_owned(), false)
    };

    let diag = DiagnosticContext::new_silent(&source_map);
    let mut parser = Parser::new(&source_map, tokens, symbols, start_pos);
    let _ = parser.parse(&diag);
    let ast = parser.finalize();

    let ctx = ExtractCtx {
        file: file.to_string_lossy().into_owned(),
        src: &active_text,
        orig_src: src,
        was_expanded,
        start_pos,
        line_index: LineIndex::new(&active_text),
        ast: &ast,
        opts,
    };

    let mut items = Vec::new();
    if let Some((NodeKind::FileScope, _, children)) = ast.get_node(ast.root) {
        if let Some(&list_handle) = children.first() {
            if let Some(top_nodes) = ast.get_multi_child_slice(list_handle) {
                for &node in top_nodes {
                    if let Some(item) = ctx.extract_node(node, ContainerContext::TopLevel) {
                        items.push(item);
                    }
                }
            }
        }
    }
    (items, warnings)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ContainerContext {
    TopLevel,
    StructOrUnion,
    Enum,
    Trait,
    TraitImpl,
    InherentImpl,
}

struct ExtractCtx<'a> {
    file: String,
    src: &'a str,
    orig_src: &'a str,
    was_expanded: bool,
    start_pos: BytePos,
    line_index: LineIndex,
    ast: &'a Ast,
    opts: &'a OutlineOptions,
}

impl<'a> ExtractCtx<'a> {
    fn span_offsets(&self, span: Span) -> Option<(usize, usize)> {
        if span == rustc_span::DUMMY_SP {
            return None;
        }
        let base = self.start_pos.0;
        if span.lo().0 < base || span.hi().0 < span.lo().0 {
            return None;
        }
        let lo = (span.lo().0 - base) as usize;
        let hi = (span.hi().0 - base) as usize;
        if hi <= self.src.len() {
            Some((lo, hi))
        } else {
            None
        }
    }

    fn slice_span(&self, span: Span) -> Option<&'a str> {
        let (lo, hi) = self.span_offsets(span)?;
        self.src.get(lo..hi)
    }

    fn slice_range(&self, lo: usize, hi: usize) -> &'a str {
        let clamped_lo = lo.min(self.src.len());
        let clamped_hi = hi.max(clamped_lo).min(self.src.len());
        &self.src[clamped_lo..clamped_hi]
    }

    fn outline_span(&self, span: Span) -> OutlineSpan {
        if let Some((lo, hi)) = self.span_offsets(span) {
            let r = self.line_index.span_to_range(self.src, lo, hi);
            OutlineSpan {
                line: r.start.line as usize + 1,
                col: r.start.character as usize + 1,
                end_line: r.end.line as usize + 1,
                end_col: r.end.character as usize + 1,
            }
        } else {
            OutlineSpan {
                line: 1,
                col: 1,
                end_line: 1,
                end_col: 1,
            }
        }
    }

    fn node_ident_text(&self, node: NodeIndex) -> Option<String> {
        if node == 0 {
            return None;
        }
        if let Some(sym) = self.ast.decode_id_symbol(node) {
            return Some(sym.as_str().to_owned());
        }
        let (_, span, _) = self.ast.get_node(node)?;
        self.slice_span(span).map(|s| s.trim().to_owned())
    }

    fn extract_leading_doc(&self, outer_span: Span) -> Option<String> {
        // Doc comments are preserved in `src` whenever macro expansion did not rewrite the file.
        if self.was_expanded {
            return None;
        }
        let (lo, _) = self.span_offsets(outer_span)?;
        let before = self.orig_src.get(..lo)?;
        let mut doc_lines: Vec<String> = Vec::new();
        for raw_line in before.lines().rev() {
            let trimmed = raw_line.trim();
            if trimmed.is_empty() && doc_lines.is_empty() {
                continue;
            }
            if let Some(rest) = trimmed.strip_prefix("---") {
                doc_lines.push(rest.trim_start().to_owned());
            } else {
                break;
            }
        }
        if doc_lines.is_empty() {
            None
        } else {
            doc_lines.reverse();
            Some(doc_lines.join("\n"))
        }
    }

    fn extract_node(&self, node: NodeIndex, container: ContainerContext) -> Option<OutlineItem> {
        let (_, outer_span, _) = self.ast.get_node(node)?;
        let doc = self.extract_leading_doc(outer_span);

        let mut is_pub = false;
        let mut is_explicit_private = false;
        let mut attributes: Vec<String> = Vec::new();
        let mut kw_modifiers: Vec<&'static str> = Vec::new();
        let mut cur = node;

        loop {
            let (kind, span, children) = self.ast.get_node(cur)?;
            match kind {
                NodeKind::Pub if children.len() == 1 => {
                    is_pub = true;
                    cur = children[0];
                }
                NodeKind::Private if children.len() == 1 => {
                    is_explicit_private = true;
                    cur = children[0];
                }
                NodeKind::Attribute if children.len() == 2 => {
                    if let Some((_, attr_span, _)) = self.ast.get_node(children[0]) {
                        if let Some(raw) = self.slice_span(attr_span) {
                            let trimmed = raw.trim();
                            if trimmed.starts_with('^') {
                                attributes.push(trimmed.to_owned());
                            } else {
                                attributes.push(format!("^{trimmed}"));
                            }
                        }
                    } else if let Some(raw) = self.slice_span(span) {
                        if let Some(first_line) = raw.lines().next() {
                            attributes.push(first_line.trim().to_owned());
                        }
                    }
                    cur = children[1];
                }
                NodeKind::AttributeSetTrue if children.len() == 2 => {
                    if let Some(kw) = self.node_ident_text(children[0]) {
                        match kw.as_str() {
                            "__flurry_kw_pure" => kw_modifiers.push("pure"),
                            "__flurry_kw_comptime" => kw_modifiers.push("comptime"),
                            "__flurry_kw_comptime_only_trait" => {
                                kw_modifiers.push("pure");
                                kw_modifiers.push("comptime");
                            }
                            "__flurry_kw_inline" => kw_modifiers.push("inline"),
                            "__flurry_kw_unsafe" => kw_modifiers.push("unsafe"),
                            "__flurry_kw_spec" => kw_modifiers.push("spec"),
                            "__flurry_kw_verified" => kw_modifiers.push("verified"),
                            "__flurry_kw_atomic" => kw_modifiers.push("atomic"),
                            "__flurry_kw_async" => kw_modifiers.push("async"),
                            "__flurry_kw_quote" => kw_modifiers.push("quote"),
                            other => attributes.push(format!("^{other}")),
                        }
                    }
                    cur = children[1];
                }
                _ => break,
            }
        }

        let (kind, inner_span, children) = self.ast.get_node(cur)?;
        let phase = detect_phase(&kw_modifiers, &attributes, kind);

        let visibility: &'static str = if is_pub {
            "pub"
        } else if is_explicit_private {
            "private"
        } else if matches!(
            container,
            ContainerContext::Trait | ContainerContext::TraitImpl | ContainerContext::Enum
        ) {
            // Trait members, trait impl members, and enum variants inherit their parent's visibility.
            "pub"
        } else {
            "private"
        };

        let always_visible_kind = matches!(
            kind,
            NodeKind::ImplDef
                | NodeKind::NamedImplDef
                | NodeKind::ImplTraitDef
                | NodeKind::NegImplTraitDef
                | NodeKind::NamedImplTraitDef
                | NodeKind::ExtendDef
                | NodeKind::ExtendTraitDef
                | NodeKind::DeriveDef
                | NodeKind::NamedDeriveDef
                | NodeKind::StructField
                | NodeKind::UnionVariant
                | NodeKind::PatternEnumVariant
                | NodeKind::ExprEnumVariant
                | NodeKind::TupleEnumVariant
                | NodeKind::StructEnumVariant
                | NodeKind::SubEnumEnumVariant
        );

        if !self.opts.include_private
            && visibility != "pub"
            && !always_visible_kind
            && !matches!(container, ContainerContext::Enum)
        {
            return None;
        }

        let (outer_lo, outer_hi) = self
            .span_offsets(outer_span)
            .or_else(|| self.span_offsets(inner_span))
            .unwrap_or((0, 0));
        let (inner_lo, inner_hi) = self
            .span_offsets(inner_span)
            .unwrap_or((outer_lo, outer_hi));

        // Header start: start after any leading `^attr` nodes so `signature` itself doesn't
        // duplicate the attributes already listed in `attributes`.
        let header_start = self.header_start_offset(node, inner_lo);

        match kind {
            NodeKind::Function
            | NodeKind::NormalFormHeadDef
            | NodeKind::CaseDef
            | NodeKind::DeriverDef => {
                // Children: [id, params, return_type, clauses, body]
                let name = self
                    .node_ident_text(children.first().copied().unwrap_or(0))
                    .unwrap_or_else(|| "<anonymous>".to_owned());
                let body_node = children.get(4).copied().unwrap_or(0);
                let sig_end = self.before_body_offset(body_node, inner_hi);
                let mut sig = normalize_signature_slice(self.slice_range(header_start, sig_end));
                // Strip trailing `=` for expression-bodied functions (`fn foo() -> i32 = 1`).
                if let Some(stripped) = sig.strip_suffix('=') {
                    sig = stripped.trim_end().to_owned();
                }
                let item_kind = match kind {
                    NodeKind::NormalFormHeadDef => "normal_form_fn",
                    NodeKind::CaseDef => "case",
                    NodeKind::DeriverDef => "derive_fn",
                    _ => "fn",
                };
                Some(OutlineItem {
                    name,
                    kind: item_kind,
                    visibility,
                    phase,
                    is_error_type: false,
                    file: self.file.clone(),
                    span: self.outline_span(outer_span),
                    attributes,
                    doc,
                    signature: sig,
                    children: Vec::new(),
                })
            }

            NodeKind::FunctionTemplateDef if children.len() == 1 => {
                let mut inner = self.extract_node(children[0], container)?;
                if !inner.signature.starts_with("template ")
                    && !inner.signature.starts_with("pub template ")
                {
                    inner.signature = format!("template {}", inner.signature);
                }
                inner.attributes = [attributes, inner.attributes].concat();
                if inner.doc.is_none() {
                    inner.doc = doc;
                }
                Some(inner)
            }

            NodeKind::AlgebraicEffect => {
                // Children: [id, params, return_type, clauses, body]
                let name = self
                    .node_ident_text(children.first().copied().unwrap_or(0))
                    .unwrap_or_else(|| "<effect>".to_owned());
                let sig = normalize_signature_slice(self.slice_range(header_start, inner_hi));
                Some(OutlineItem {
                    name,
                    kind: "effect",
                    visibility,
                    phase,
                    is_error_type: false,
                    file: self.file.clone(),
                    span: self.outline_span(outer_span),
                    attributes,
                    doc,
                    signature: sig,
                    children: Vec::new(),
                })
            }

            NodeKind::EffectEnumDef => {
                // Children: [id, clauses, body]
                let name = self
                    .node_ident_text(children.first().copied().unwrap_or(0))
                    .unwrap_or_else(|| "<effect_enum>".to_owned());
                let body_node = children.get(2).copied().unwrap_or(0);
                let sig_end = self.before_body_offset(body_node, inner_hi);
                let sig = normalize_signature_slice(self.slice_range(header_start, sig_end));
                let child_items = self.extract_block_children(body_node, ContainerContext::Trait);
                Some(OutlineItem {
                    name,
                    kind: "effect_enum",
                    visibility,
                    phase,
                    is_error_type: false,
                    file: self.file.clone(),
                    span: self.outline_span(outer_span),
                    attributes,
                    doc,
                    signature: sig,
                    children: child_items,
                })
            }

            NodeKind::StructDef | NodeKind::UnionDef => {
                // Children: [id, clauses, body]
                let name = self
                    .node_ident_text(children.first().copied().unwrap_or(0))
                    .unwrap_or_else(|| "<struct>".to_owned());
                let body_node = children.get(2).copied().unwrap_or(0);
                let sig_end = self.before_body_offset(body_node, inner_hi);
                let sig = normalize_signature_slice(self.slice_range(header_start, sig_end));
                let child_items =
                    self.extract_block_children(body_node, ContainerContext::StructOrUnion);
                let is_err = is_error_type_name(&name);
                let item_kind = if kind == NodeKind::UnionDef {
                    "union"
                } else if is_err {
                    "error"
                } else {
                    "struct"
                };
                Some(OutlineItem {
                    name,
                    kind: item_kind,
                    visibility,
                    phase,
                    is_error_type: is_err,
                    file: self.file.clone(),
                    span: self.outline_span(outer_span),
                    attributes,
                    doc,
                    signature: sig,
                    children: child_items,
                })
            }

            NodeKind::EnumDef => {
                // Children: [id, clauses, body]
                let name = self
                    .node_ident_text(children.first().copied().unwrap_or(0))
                    .unwrap_or_else(|| "<enum>".to_owned());
                let body_node = children.get(2).copied().unwrap_or(0);
                let sig_end = self.before_body_offset(body_node, inner_hi);
                let sig = normalize_signature_slice(self.slice_range(header_start, sig_end));
                let child_items = self.extract_block_children(body_node, ContainerContext::Enum);
                let is_err = is_error_type_name(&name);
                Some(OutlineItem {
                    name,
                    kind: if is_err { "error" } else { "enum" },
                    visibility,
                    phase,
                    is_error_type: is_err,
                    file: self.file.clone(),
                    span: self.outline_span(outer_span),
                    attributes,
                    doc,
                    signature: sig,
                    children: child_items,
                })
            }

            NodeKind::StructField => {
                let name = self
                    .node_ident_text(children.first().copied().unwrap_or(0))
                    .unwrap_or_else(|| "<field>".to_owned());
                let sig = normalize_signature_slice(self.slice_range(header_start, inner_hi));
                Some(OutlineItem {
                    name,
                    kind: "field",
                    visibility,
                    phase,
                    is_error_type: false,
                    file: self.file.clone(),
                    span: self.outline_span(outer_span),
                    attributes,
                    doc,
                    signature: sig,
                    children: Vec::new(),
                })
            }

            NodeKind::UnionVariant => {
                let name = self
                    .node_ident_text(children.first().copied().unwrap_or(0))
                    .unwrap_or_else(|| "<variant>".to_owned());
                let sig = normalize_signature_slice(self.slice_range(header_start, inner_hi));
                Some(OutlineItem {
                    name,
                    kind: "union_variant",
                    visibility,
                    phase,
                    is_error_type: false,
                    file: self.file.clone(),
                    span: self.outline_span(outer_span),
                    attributes,
                    doc,
                    signature: sig,
                    children: Vec::new(),
                })
            }

            NodeKind::PatternEnumVariant
            | NodeKind::ExprEnumVariant
            | NodeKind::TupleEnumVariant
            | NodeKind::StructEnumVariant
            | NodeKind::SubEnumEnumVariant => {
                let name = self
                    .node_ident_text(children.first().copied().unwrap_or(0))
                    .unwrap_or_else(|| "<variant>".to_owned());
                let sig = normalize_signature_slice(self.slice_range(header_start, inner_hi));
                Some(OutlineItem {
                    name,
                    kind: "variant",
                    visibility: "pub",
                    phase,
                    is_error_type: false,
                    file: self.file.clone(),
                    span: self.outline_span(outer_span),
                    attributes,
                    doc,
                    signature: sig,
                    children: Vec::new(),
                })
            }

            // Unit enum variant inside an `enum { A, B }` block is parsed as bare `Id`.
            NodeKind::Id if container == ContainerContext::Enum => {
                let name = self.node_ident_text(cur)?;
                Some(OutlineItem {
                    name: name.clone(),
                    kind: "variant",
                    visibility: "pub",
                    phase,
                    is_error_type: false,
                    file: self.file.clone(),
                    span: self.outline_span(outer_span),
                    attributes,
                    doc,
                    signature: name,
                    children: Vec::new(),
                })
            }

            NodeKind::TraitDef => {
                // Children: [id, super_trait, clauses, body]
                let name = self
                    .node_ident_text(children.first().copied().unwrap_or(0))
                    .unwrap_or_else(|| "<trait>".to_owned());
                let body_node = children.get(3).copied().unwrap_or(0);
                let sig_end = self.before_body_offset(body_node, inner_hi);
                let sig = normalize_signature_slice(self.slice_range(header_start, sig_end));
                let child_items = self.extract_block_children(body_node, ContainerContext::Trait);
                Some(OutlineItem {
                    name,
                    kind: "trait",
                    visibility,
                    phase,
                    is_error_type: false,
                    file: self.file.clone(),
                    span: self.outline_span(outer_span),
                    attributes,
                    doc,
                    signature: sig,
                    children: child_items,
                })
            }

            NodeKind::AssocDecl => {
                // Children: [id, params, type, default, clauses]
                let name = self
                    .node_ident_text(children.first().copied().unwrap_or(0))
                    .unwrap_or_else(|| "<assoc>".to_owned());
                let sig = normalize_signature_slice(self.slice_range(header_start, inner_hi));
                Some(OutlineItem {
                    name,
                    kind: "assoc",
                    visibility,
                    phase,
                    is_error_type: false,
                    file: self.file.clone(),
                    span: self.outline_span(outer_span),
                    attributes,
                    doc,
                    signature: sig,
                    children: Vec::new(),
                })
            }

            NodeKind::ImplDef
            | NodeKind::NamedImplDef
            | NodeKind::ImplTraitDef
            | NodeKind::NegImplTraitDef
            | NodeKind::NamedImplTraitDef
            | NodeKind::ExtendDef
            | NodeKind::ExtendTraitDef => {
                let (body_slot, is_trait_impl, item_kind) = match kind {
                    NodeKind::ImplDef => (2, false, "impl"),
                    NodeKind::NamedImplDef => (3, false, "impl"),
                    NodeKind::ImplTraitDef | NodeKind::NegImplTraitDef => (3, true, "impl"),
                    NodeKind::NamedImplTraitDef => (4, true, "impl"),
                    NodeKind::ExtendDef => (2, false, "extend"),
                    NodeKind::ExtendTraitDef => (3, true, "extend"),
                    _ => unreachable!(),
                };
                let body_node = children.get(body_slot).copied().unwrap_or(0);
                let sig_end = self.before_body_offset(body_node, inner_hi);
                let sig = normalize_signature_slice(self.slice_range(header_start, sig_end));
                let child_ctx = if is_trait_impl {
                    ContainerContext::TraitImpl
                } else {
                    ContainerContext::InherentImpl
                };
                let child_items = self.extract_block_children(body_node, child_ctx);
                // Omit inherent impl blocks with zero visible members when private items are hidden.
                if !self.opts.include_private && !is_trait_impl && child_items.is_empty() {
                    return None;
                }
                let name = sig.clone();
                Some(OutlineItem {
                    name,
                    kind: item_kind,
                    visibility: if is_trait_impl { "pub" } else { visibility },
                    phase,
                    is_error_type: false,
                    file: self.file.clone(),
                    span: self.outline_span(outer_span),
                    attributes,
                    doc,
                    signature: sig,
                    children: child_items,
                })
            }

            NodeKind::DeriveDef | NodeKind::NamedDeriveDef => {
                let sig = normalize_signature_slice(self.slice_range(header_start, inner_hi));
                Some(OutlineItem {
                    name: sig.clone(),
                    kind: "derive",
                    visibility: "pub",
                    phase,
                    is_error_type: false,
                    file: self.file.clone(),
                    span: self.outline_span(outer_span),
                    attributes,
                    doc,
                    signature: sig,
                    children: Vec::new(),
                })
            }

            NodeKind::TypealiasDef | NodeKind::NewtypeDef => {
                let name = self
                    .node_ident_text(children.first().copied().unwrap_or(0))
                    .unwrap_or_else(|| "<type>".to_owned());
                let sig = normalize_signature_slice(self.slice_range(header_start, inner_hi));
                let is_err = is_error_type_name(&name);
                Some(OutlineItem {
                    name,
                    kind: if kind == NodeKind::TypealiasDef {
                        "typealias"
                    } else {
                        "newtype"
                    },
                    visibility,
                    phase,
                    is_error_type: is_err,
                    file: self.file.clone(),
                    span: self.outline_span(outer_span),
                    attributes,
                    doc,
                    signature: sig,
                    children: Vec::new(),
                })
            }

            NodeKind::ConstDef | NodeKind::StaticDef | NodeKind::StaticVarDef => {
                // Children: [id, type, init]
                let name = self
                    .node_ident_text(children.first().copied().unwrap_or(0))
                    .unwrap_or_else(|| "<const>".to_owned());
                let init_node = children.get(2).copied().unwrap_or(0);
                let raw = self.slice_range(header_start, inner_hi);
                // Compact multi-line block initializers to keep the outline concise.
                let sig = if raw.contains('\n') && init_node != 0 {
                    let init_end = self.before_body_offset(init_node, inner_hi);
                    let prefix =
                        normalize_signature_slice(self.slice_range(header_start, init_end));
                    format!("{} ...", prefix.trim_end())
                } else {
                    normalize_signature_slice(raw)
                };
                Some(OutlineItem {
                    name,
                    kind: if kind == NodeKind::ConstDef {
                        "const"
                    } else {
                        "static"
                    },
                    visibility,
                    phase: if kind == NodeKind::ConstDef {
                        "comptime"
                    } else {
                        phase
                    },
                    is_error_type: false,
                    file: self.file.clone(),
                    span: self.outline_span(outer_span),
                    attributes,
                    doc,
                    signature: sig,
                    children: Vec::new(),
                })
            }

            NodeKind::ModuleDef => {
                // Children: [id, body]
                let name = self
                    .node_ident_text(children.first().copied().unwrap_or(0))
                    .unwrap_or_else(|| "<mod>".to_owned());
                let body_node = children.get(1).copied().unwrap_or(0);
                let sig_end = self.before_body_offset(body_node, inner_hi);
                let sig = normalize_signature_slice(self.slice_range(header_start, sig_end));
                let child_items =
                    self.extract_block_children(body_node, ContainerContext::TopLevel);
                Some(OutlineItem {
                    name,
                    kind: "module",
                    visibility,
                    phase,
                    is_error_type: false,
                    file: self.file.clone(),
                    span: self.outline_span(outer_span),
                    attributes,
                    doc,
                    signature: sig,
                    children: child_items,
                })
            }

            NodeKind::ModStatement => {
                let name = self
                    .node_ident_text(children.first().copied().unwrap_or(0))
                    .unwrap_or_else(|| "<mod>".to_owned());
                let sig = normalize_signature_slice(self.slice_range(header_start, inner_hi));
                Some(OutlineItem {
                    name,
                    kind: "module",
                    visibility,
                    phase,
                    is_error_type: false,
                    file: self.file.clone(),
                    span: self.outline_span(outer_span),
                    attributes,
                    doc,
                    signature: sig,
                    children: Vec::new(),
                })
            }

            NodeKind::TestDef => {
                if !self.opts.include_private {
                    return None;
                }
                let name = self
                    .node_ident_text(children.first().copied().unwrap_or(0))
                    .unwrap_or_else(|| "<test>".to_owned());
                let body_node = children.get(1).copied().unwrap_or(0);
                let sig_end = self.before_body_offset(body_node, inner_hi);
                let sig = normalize_signature_slice(self.slice_range(header_start, sig_end));
                Some(OutlineItem {
                    name,
                    kind: "test",
                    visibility: "private",
                    phase: "runtime",
                    is_error_type: false,
                    file: self.file.clone(),
                    span: self.outline_span(outer_span),
                    attributes,
                    doc,
                    signature: sig,
                    children: Vec::new(),
                })
            }

            _ => None,
        }
    }

    fn extract_block_children(
        &self,
        body_node: NodeIndex,
        child_ctx: ContainerContext,
    ) -> Vec<OutlineItem> {
        let Some((kind, _, children)) = self.ast.get_node(body_node) else {
            return Vec::new();
        };
        if kind != NodeKind::Block {
            return Vec::new();
        }
        let Some(&list_handle) = children.first() else {
            return Vec::new();
        };
        let Some(nodes) = self.ast.get_multi_child_slice(list_handle) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for &child in nodes {
            if let Some(item) = self.extract_node(child, child_ctx) {
                out.push(item);
            }
        }
        out
    }

    /// Skip outer `^attr` wrapper nodes so `signature` starts at `pub` / keyword modifiers /
    /// declaration keyword instead of repeating attributes already stored in `attributes`.
    fn header_start_offset(&self, mut node: NodeIndex, fallback: usize) -> usize {
        while let Some((NodeKind::Attribute, _, children)) = self.ast.get_node(node) {
            if children.len() == 2 {
                node = children[1];
            } else {
                break;
            }
        }
        self.ast
            .get_span(node)
            .and_then(|sp| self.span_offsets(sp))
            .map(|(lo, _)| lo)
            .unwrap_or(fallback)
    }

    fn before_body_offset(&self, body_node: NodeIndex, fallback: usize) -> usize {
        if body_node == 0 {
            return fallback;
        }
        self.ast
            .get_span(body_node)
            .and_then(|sp| self.span_offsets(sp))
            .map(|(lo, _)| lo)
            .unwrap_or(fallback)
    }
}

fn detect_phase(kw_modifiers: &[&str], attributes: &[String], kind: NodeKind) -> &'static str {
    if kw_modifiers.contains(&"comptime")
        || matches!(kind, NodeKind::NormalFormHeadDef | NodeKind::DeriverDef)
    {
        return "comptime";
    }
    if attributes
        .iter()
        .any(|a| a.contains("comptime_phase") || a.contains("pure_comptime"))
    {
        return "comptime_phase";
    }
    "runtime"
}

fn is_error_type_name(name: &str) -> bool {
    name.len() > 3
        && name.ends_with("Err")
        && name.chars().next().is_some_and(|c| c.is_ascii_uppercase())
}

fn normalize_signature_slice(raw: &str) -> String {
    let trimmed = raw.trim().trim_end_matches(';').trim_end();
    // Collapse multi-line internal indentation/newlines into clean single spaces while
    // preserving string literals and punctuation readability.
    let mut out = String::with_capacity(trimmed.len());
    let mut prev_ws = false;
    let mut in_str = false;
    let mut escape = false;
    for ch in trimmed.chars() {
        if in_str {
            out.push(ch);
            if escape {
                escape = false;
            } else if ch == '\\' {
                escape = true;
            } else if ch == '"' {
                in_str = false;
            }
            continue;
        }
        if ch == '"' {
            in_str = true;
            prev_ws = false;
            out.push(ch);
        } else if ch.is_whitespace() {
            if !prev_ws {
                out.push(' ');
                prev_ws = true;
            }
        } else {
            prev_ws = false;
            out.push(ch);
        }
    }
    out.trim().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outlines_declarations_and_strips_function_bodies() {
        let src = r#"
--- 2D integer point.
pub struct Point {
    x: i32,
    y: i32,
}

pub enum ParseErr {
    UnexpectedEof,
    InvalidSyntax(str),
}

pub trait Display {
    fn fmt(self) -> str;
    ^attrs.comptime_phase
    comptime fn fmt_ct(self) -> str;
}

impl Point {
    pub fn add(self, other: Point) -> Point {
        let secret_body_token = 12345;
        Point { x: self.x + other.x, y: self.y + other.y }
    }

    fn private_helper(self) -> i32 {
        self.x
    }
}

pub pure comptime fn double(x: i32) -> i32 {
    x + x
}

fn private_top() -> i32 {
    42
}
"#;
        let fake_path = std::env::temp_dir().join("luna_outline_unit_test.fl");
        let mut overlays = FileOverlays::new();
        overlays.insert(&fake_path, src.to_owned());

        let pub_only = outline_path(&fake_path, &overlays, &OutlineOptions::default())
            .expect("outline pub only");
        let rendered = render_outline_flurry(&pub_only);

        assert!(rendered.contains("pub struct Point"));
        assert!(rendered.contains("x: i32"));
        assert!(rendered.contains("y: i32"));
        assert!(rendered.contains("pub enum ParseErr"));
        assert!(rendered.contains("UnexpectedEof"));
        assert!(rendered.contains("pub trait Display"));
        assert!(rendered.contains("^attrs.comptime_phase"));
        assert!(rendered.contains("pub fn add(self, other: Point) -> Point"));
        assert!(rendered.contains("pub pure comptime fn double(x: i32) -> i32"));
        // Function body MUST be completely stripped!
        assert!(!rendered.contains("secret_body_token"));
        assert!(!rendered.contains("12345"));
        // Private items excluded by default!
        assert!(!rendered.contains("private_helper"));
        assert!(!rendered.contains("private_top"));

        // With `include_private: true`, private items appear (still without bodies!).
        let with_priv = outline_path(
            &fake_path,
            &overlays,
            &OutlineOptions {
                include_private: true,
                max_items: Some(2),
                expand_macros: true,
            },
        )
        .expect("outline with private and max_items");
        assert_eq!(with_priv.get_bool("truncated"), Some(true));
        assert_eq!(with_priv.get_i64("shown_items"), Some(2));
        assert!(with_priv.get_i64("total_items").unwrap() > 2);
    }
}
