use ast::{Ast, NodeKind, SpanMap, TopLevelSpanTable, hash_file_ast};
use diagnostic::DiagnosticContext;
use parse::parser::Parser;
use parse::{FullReparseReason, TopLevelDiffKind, diff_top_level_items, reparse_incremental};
use rustc_span::source_map::FilePathMapping;
use rustc_span::{BytePos, FileName, SourceMap};

fn fresh_parse(sm: &SourceMap, name: &str, src: &str) -> (Ast, BytePos, bool) {
    let sf = sm.new_source_file(FileName::Custom(name.into()), src.to_string());
    let (tokens, symbols, lex_errors) = lex::lex(src, sf.start_pos);
    assert!(lex_errors.is_empty(), "lex errors: {lex_errors:?}");
    let diag = DiagnosticContext::new(sm);
    let mut parser = Parser::new(sm, tokens, symbols, sf.start_pos);
    let ok = parser.parse(&diag);
    (parser.finalize(), sf.start_pos, ok)
}

#[test]
fn single_item_incremental_reparse_matches_full_parse_exactly() {
    let sm = SourceMap::new(FilePathMapping::empty());
    let old_src = "\
fn alpha(x: i32) -> i32 {
    x + 1
}

fn beta(y: i32) -> i32 {
    y * 2
}

pub impl:custom_ops Vec<T> {
    fn len(*self) -> usize { 0 }
}
";
    let new_src = "\
fn alpha(x: i32) -> i32 {
    x + 1
}

fn beta(y: i32) -> i32 {
    let tmp = y * 3;
    tmp + 10
}

pub impl:custom_ops Vec<T> {
    fn len(*self) -> usize { 0 }
}
";

    let (old_ast, _old_pos, ok) = fresh_parse(&sm, "old.fl", old_src);
    assert!(ok);
    let old_table = TopLevelSpanTable::from_ast(&old_ast, old_src);
    assert_eq!(old_table.len(), 3);
    assert!(old_table.items.iter().all(|it| it.balanced));
    assert!(old_table.to_string().starts_with("(top-level-span-table "));

    let diff = diff_top_level_items(old_src, new_src, &old_table);
    assert!(
        matches!(
            diff.kind,
            TopLevelDiffKind::SingleItem { item_index: 1, .. }
        ),
        "expected SingleItem(1), got {diff}"
    );

    let sf_new = sm.new_source_file(FileName::Custom("new.fl".into()), new_src.to_string());
    let diag = DiagnosticContext::new(&sm);
    let inc = reparse_incremental(
        &sm,
        &diag,
        &old_ast,
        old_src,
        new_src,
        &old_table,
        sf_new.start_pos,
    );
    assert!(inc.ok);
    assert!(inc.reused_unchanged_items);
    assert_eq!(inc.reused_item_count, 2);
    inc.ast.validate_structure().expect("valid incremental AST");

    // Compare against a completely fresh full parse of `new_src` at the exact same SourceFile!
    let (tokens, symbols, _) = lex::lex(new_src, sf_new.start_pos);
    let mut fresh_parser = Parser::new(&sm, tokens, symbols, sf_new.start_pos);
    assert!(fresh_parser.parse(&diag));
    let fresh_ast = fresh_parser.finalize();

    assert_eq!(
        inc.ast.dump_to_s_expression(inc.ast.root, &sm),
        fresh_ast.dump_to_s_expression(fresh_ast.root, &sm),
        "incremental AST must be structurally identical to fresh parse"
    );
    assert_eq!(
        hash_file_ast(&inc.ast, new_src),
        hash_file_ast(&fresh_ast, new_src),
        "Stage 4 hashes must match fresh parse"
    );
    assert_eq!(
        inc.span_table
            .items
            .iter()
            .map(|i| (i.start, i.end))
            .collect::<Vec<_>>(),
        TopLevelSpanTable::from_ast(&fresh_ast, new_src)
            .items
            .iter()
            .map(|i| (i.start, i.end))
            .collect::<Vec<_>>(),
        "TopLevelSpanTable ranges must match fresh parse"
    );

    // Check Stage 4 Header/Body Early Cutoff:
    // alpha (0) and custom_ops (2): both header & body unchanged
    // beta (1): header UNCHANGED, body CHANGED!
    let old_hashes = hash_file_ast(&old_ast, old_src);
    let new_hashes = hash_file_ast(&inc.ast, new_src);
    assert_eq!(
        old_hashes.items[0].header_hash,
        new_hashes.items[0].header_hash
    );
    assert_eq!(old_hashes.items[0].body_hash, new_hashes.items[0].body_hash);
    assert_eq!(
        old_hashes.items[1].header_hash,
        new_hashes.items[1].header_hash
    );
    assert_ne!(old_hashes.items[1].body_hash, new_hashes.items[1].body_hash);
    assert_eq!(
        old_hashes.items[2].header_hash,
        new_hashes.items[2].header_hash
    );
    assert_eq!(old_hashes.items[2].body_hash, new_hashes.items[2].body_hash);
    assert_eq!(old_hashes.file_header_hash, new_hashes.file_header_hash);
    assert_ne!(old_hashes.file_body_hash, new_hashes.file_body_hash);
}

#[test]
fn fallback_handles_delimiter_imbalance_multi_item_and_split_edits() {
    let sm = SourceMap::new(FilePathMapping::empty());
    let old_src = "fn a() -> i32 { 1 }\nfn b() -> i32 { 2 }\n";
    let (old_ast, _, ok) = fresh_parse(&sm, "base.fl", old_src);
    assert!(ok);
    let old_table = TopLevelSpanTable::from_ast(&old_ast, old_src);

    // 1. Delimiter imbalance inside item 0 -> FullReparse(DelimiterImbalance)
    let bad_src = "fn a() -> i32 { (1 }\nfn b() -> i32 { 2 }\n";
    let d1 = diff_top_level_items(old_src, bad_src, &old_table);
    assert_eq!(
        d1.kind,
        TopLevelDiffKind::FullReparse {
            reason: FullReparseReason::DelimiterImbalance
        }
    );

    // 2. Edit spanning across item 0 and item 1 -> FullReparse(MultiItemEdit)
    let multi_src = "fn a() -> i32 { 10 }\nfn b_renamed() -> i32 { 2 }\n";
    let d2 = diff_top_level_items(old_src, multi_src, &old_table);
    assert_eq!(
        d2.kind,
        TopLevelDiffKind::FullReparse {
            reason: FullReparseReason::MultiItemEdit
        }
    );

    // 3. Edit strictly inside item 0 that splits it into two items -> reparse_incremental safely falls back!
    let split_src = "fn a() -> i32 { 10 } fn extra() -> i32 { 9 }\nfn b() -> i32 { 2 }\n";
    let sf_split = sm.new_source_file(FileName::Custom("split.fl".into()), split_src.to_string());
    let diag = DiagnosticContext::new(&sm);
    let inc = reparse_incremental(
        &sm,
        &diag,
        &old_ast,
        old_src,
        split_src,
        &old_table,
        sf_split.start_pos,
    );
    assert!(inc.ok);
    assert!(!inc.reused_unchanged_items);
    assert_eq!(inc.span_table.len(), 3);
    assert_eq!(
        inc.diff.kind,
        TopLevelDiffKind::FullReparse {
            reason: FullReparseReason::StructuralSplitOrError
        }
    );

    // 4. Appending a new item right after item 0's boundary -> OutsideItemEdit immediately!
    let append_src = "fn a() -> i32 { 1 } fn extra() -> i32 { 9 }\nfn b() -> i32 { 2 }\n";
    let d4 = diff_top_level_items(old_src, append_src, &old_table);
    assert_eq!(
        d4.kind,
        TopLevelDiffKind::FullReparse {
            reason: FullReparseReason::OutsideItemEdit
        }
    );
}

#[test]
fn stage4_hashes_and_span_map_are_invariant_to_whitespace_comments_and_byte_pos() {
    let sm = SourceMap::new(FilePathMapping::empty());
    let src_compact = "\
pub struct Point { x: i32, y: i32 }
pub fn add(a: i32, b: i32) -> i32 { a + b }
impl:fast_eq Eq for Point { fn eq(*self, other: Point) -> bool { true } }
const LIMIT: i32 = 100;
";
    let src_commented = "
-- Leading file comment!
{- Nested {- block -} comment -}


pub struct Point {
    -- field comment
    x: i32,
    y: i32
}

-- blank lines and comment before add
pub fn add(
    a: i32, -- first param
    b: i32,
) -> i32 {
    {- inside body -}
    a   +   b
}

impl:fast_eq Eq for Point {
    -- method comment
    fn eq(*self, other: Point) -> bool {
        true
    }
}

const LIMIT: i32 = 100;
";

    let (ast1, pos1, ok1) = fresh_parse(&sm, "compact.fl", src_compact);
    let (ast2, pos2, ok2) = fresh_parse(&sm, "commented.fl", src_commented);
    assert!(ok1 && ok2);
    assert_ne!(
        pos1, pos2,
        "distinct SourceFiles must have different BytePos bases"
    );

    let h1 = hash_file_ast(&ast1, src_compact);
    let h2 = hash_file_ast(&ast2, src_commented);
    assert_eq!(h1.items.len(), 4);
    assert_eq!(h2.items.len(), 4);
    assert_eq!(h1.file_header_hash, h2.file_header_hash);
    assert_eq!(h1.file_body_hash, h2.file_body_hash);
    for (a, b) in h1.items.iter().zip(h2.items.iter()) {
        assert_eq!(a.item_kind, b.item_kind);
        assert_eq!(a.name, b.name);
        assert_eq!(a.header_hash, b.header_hash);
        assert_eq!(a.body_hash, b.body_hash);
    }

    // Verify extracted names & kinds
    assert_eq!(h1.items[0].item_kind, NodeKind::StructDef);
    assert_eq!(h1.items[0].name.unwrap().as_str(), "Point");
    assert_eq!(h1.items[1].item_kind, NodeKind::Function);
    assert_eq!(h1.items[1].name.unwrap().as_str(), "add");
    assert_eq!(h1.items[2].item_kind, NodeKind::NamedImplTraitDef);
    assert_eq!(h1.items[2].name.unwrap().as_str(), "fast_eq");
    assert_eq!(h1.items[3].item_kind, NodeKind::ConstDecl);
    assert_eq!(h1.items[3].name.unwrap().as_str(), "LIMIT");

    // Verify S-expression Display
    let sexpr = h1.to_string();
    assert!(sexpr.starts_with("(ast-file-hashes "), "{sexpr}");
    assert!(sexpr.contains("(name \"fast_eq\")"), "{sexpr}");

    // Verify SpanMap relative offsets stay identical when blank lines are prepended!
    let src_shifted = format!("\n\n\n\n-- prepended comment\n{src_compact}");
    let (ast3, _pos3, ok3) = fresh_parse(&sm, "shifted.fl", &src_shifted);
    assert!(ok3);
    let t1 = TopLevelSpanTable::from_ast(&ast1, src_compact);
    let t3 = TopLevelSpanTable::from_ast(&ast3, &src_shifted);
    let map1 = SpanMap::from_ast(&ast1, &t1);
    let map3 = SpanMap::from_ast(&ast3, &t3);

    for idx in 0..t1.len() {
        let n1 = t1.items[idx].node;
        let n3 = t3.items[idx].node;
        assert_eq!(map1.get(n1), map3.get(n3));
        assert_eq!(map3.to_absolute_span(n3, &t3), ast3.get_span(n3));
    }
    assert!(map1.to_string().starts_with("(span-map "));
}

#[test]
fn stage4_header_body_separation_for_impl_methods_consts_and_signatures() {
    let sm = SourceMap::new(FilePathMapping::empty());
    let base = "\
pub impl:ord_vec Sort for Vec<T> where T :- Order {
    pub fn sort(*self) -> i32 { 1 }
}
pub const MAX: i32 = 10;
";
    let edited_bodies = "\
pub impl:ord_vec Sort for Vec<T> where T :- Order {
    pub fn sort(*self) -> i32 { 999 }
}
pub const MAX: i32 = 20;
";
    let edited_header = "\
pub impl:ord_vec_v2 Sort for Vec<T> where T :- Order {
    pub fn sort(*self) -> i32 { 1 }
}
pub const MAX: u64 = 10;
";

    let (a_base, _, ok0) = fresh_parse(&sm, "b0.fl", base);
    let (a_body, _, ok1) = fresh_parse(&sm, "b1.fl", edited_bodies);
    let (a_hdr, _, ok2) = fresh_parse(&sm, "b2.fl", edited_header);
    assert!(ok0 && ok1 && ok2);

    let h_base = hash_file_ast(&a_base, base);
    let h_body = hash_file_ast(&a_body, edited_bodies);
    let h_hdr = hash_file_ast(&a_hdr, edited_header);

    // Body-only edits preserve header_hash for both impl method and const!
    assert_eq!(h_base.items[0].header_hash, h_body.items[0].header_hash);
    assert_ne!(h_base.items[0].body_hash, h_body.items[0].body_hash);
    assert_eq!(h_base.items[1].header_hash, h_body.items[1].header_hash);
    assert_ne!(h_base.items[1].body_hash, h_body.items[1].body_hash);

    // Header edits change header_hash!
    assert_ne!(h_base.items[0].header_hash, h_hdr.items[0].header_hash);
    assert_ne!(h_base.items[1].header_hash, h_hdr.items[1].header_hash);
}
