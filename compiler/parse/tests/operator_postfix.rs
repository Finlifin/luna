use ast::{Ast, NodeIndex, NodeKind, OpPostfix};
use diagnostic::DiagnosticContext;
use lex::TokenKind;
use parse::parser::Parser;
use rustc_span::source_map::FilePathMapping;
use rustc_span::{FileName, SourceMap};

fn parse_expr(source: &str) -> (Ast, NodeIndex) {
    let map = SourceMap::new(FilePathMapping::empty());
    let file = map.new_source_file(
        FileName::Custom("operator_postfix.fl".into()),
        source.into(),
    );
    let (tokens, symbols, errors) = lex::lex(source, file.start_pos);
    assert!(errors.is_empty(), "{source}: lex errors {errors:?}");
    let mut parser = Parser::new(&map, tokens, symbols, file.start_pos);
    let root = parser
        .try_expr()
        .unwrap_or_else(|error| panic!("{source}: parse error {error:?}"));
    assert_ne!(root, 0, "{source}");
    assert_eq!(parser.peek_next_token().kind, TokenKind::Eof, "{source}");
    (parser.finalize(), root)
}

fn parse_file_ok(source: &str) {
    let map = SourceMap::new(FilePathMapping::empty());
    let file = map.new_source_file(
        FileName::Custom("operator_postfix_file.fl".into()),
        source.into(),
    );
    let (tokens, symbols, errors) = lex::lex(source, file.start_pos);
    assert!(errors.is_empty(), "{source}: lex errors {errors:?}");
    let mut parser = Parser::new(&map, tokens, symbols, file.start_pos);
    let diag_ctx = DiagnosticContext::new(&map);
    let ok = parser.parse(&diag_ctx);
    assert!(ok, "{source}: parse failed");
}

fn parse_file_err(source: &str) {
    let map = SourceMap::new(FilePathMapping::empty());
    let file = map.new_source_file(
        FileName::Custom("operator_postfix_err.fl".into()),
        source.into(),
    );
    let (tokens, symbols, lex_errors) = lex::lex(source, file.start_pos);
    if !lex_errors.is_empty() {
        return;
    }
    let mut parser = Parser::new(&map, tokens, symbols, file.start_pos);
    let diag_ctx = DiagnosticContext::new(&map);
    let ok = parser.parse(&diag_ctx);
    assert!(!ok, "{source}: expected parse error, but parsed cleanly");
}

#[test]
fn non_empty_angle_ops_have_precedence_55_between_cmp_40_and_add_60() {
    // a == b << 1  ==>  a == (b << 1)
    let (ast, root) = parse_expr("a == b << 1");
    assert_eq!(ast.get_node_kind(root), Some(NodeKind::BoolEq));
    let rhs = ast.get_children(root)[1];
    assert_eq!(ast.get_node_kind(rhs), Some(NodeKind::PostfixLt));
    assert_eq!(ast.decode_op_postfix(rhs), OpPostfix::LT);

    // a + 1 << 2  ==>  (a + 1) << 2
    let (ast, root) = parse_expr("a + 1 << 2");
    assert_eq!(ast.get_node_kind(root), Some(NodeKind::PostfixLt));
    assert_eq!(ast.decode_op_postfix(root), OpPostfix::LT);
    let lhs = ast.get_children(root)[0];
    assert_eq!(ast.get_node_kind(lhs), Some(NodeKind::Add));

    // Left associativity across <<, <<<, >>, >>>
    let (ast, root) = parse_expr("a << 1 <<< 2 >> 3 >>> 4");
    assert_eq!(ast.get_node_kind(root), Some(NodeKind::PostfixGt));
    assert_eq!(ast.decode_op_postfix(root), OpPostfix::GT_GT);
    let c1 = ast.get_children(root)[0];
    assert_eq!(ast.get_node_kind(c1), Some(NodeKind::PostfixGt));
    assert_eq!(ast.decode_op_postfix(c1), OpPostfix::GT);
    let c2 = ast.get_children(c1)[0];
    assert_eq!(ast.get_node_kind(c2), Some(NodeKind::PostfixLt));
    assert_eq!(ast.decode_op_postfix(c2), OpPostfix::LT_LT);
    let c3 = ast.get_children(c2)[0];
    assert_eq!(ast.get_node_kind(c3), Some(NodeKind::PostfixLt));
    assert_eq!(ast.decode_op_postfix(c3), OpPostfix::LT);
}

#[test]
fn concat_and_additive_postfixes_share_precedence_60_below_multiplicative_70() {
    // a ++ b + c  ==>  (a ++ b) + c
    let (ast, root) = parse_expr("a ++ b + c");
    assert_eq!(ast.get_node_kind(root), Some(NodeKind::Add));
    let lhs = ast.get_children(root)[0];
    assert_eq!(ast.get_node_kind(lhs), Some(NodeKind::PostfixAdd));
    assert_eq!(ast.decode_op_postfix(lhs), OpPostfix::PLUS);

    // a +| b *| c  ==>  a +| (b *| c)
    let (ast, root) = parse_expr("a +| b *| c");
    assert_eq!(ast.get_node_kind(root), Some(NodeKind::PostfixAdd));
    assert_eq!(ast.decode_op_postfix(root), OpPostfix::PIPE);
    let rhs = ast.get_children(root)[1];
    assert_eq!(ast.get_node_kind(rhs), Some(NodeKind::PostfixMul));
    assert_eq!(ast.decode_op_postfix(rhs), OpPostfix::PIPE);

    // a +. b *. c  ==>  a +. (b *. c)
    let (ast, root) = parse_expr("a +. b *. c");
    assert_eq!(ast.get_node_kind(root), Some(NodeKind::PostfixAdd));
    assert_eq!(ast.decode_op_postfix(root), OpPostfix::DOT);
    let rhs = ast.get_children(root)[1];
    assert_eq!(ast.get_node_kind(rhs), Some(NodeKind::PostfixMul));
    assert_eq!(ast.decode_op_postfix(rhs), OpPostfix::DOT);
}

#[test]
fn all_seven_postfix_binary_nodes_preserve_exact_postfix_payloads() {
    let cases = [
        ("a +^! b", NodeKind::PostfixAdd, "^!"),
        ("a -| b", NodeKind::PostfixSub, "|"),
        ("a *% b", NodeKind::PostfixMul, "%"),
        ("a /. b", NodeKind::PostfixDiv, "."),
        ("a %# b", NodeKind::PostfixRem, "#"),
        ("a <> b", NodeKind::PostfixLt, ">"),
        ("a >< b", NodeKind::PostfixGt, "<"),
    ];
    for (src, kind, pf) in cases {
        let (ast, root) = parse_expr(src);
        assert_eq!(ast.get_node_kind(root), Some(kind), "{src}");
        assert_eq!(
            ast.decode_op_postfix(root),
            OpPostfix::from_str(pf).unwrap(),
            "{src}"
        );
    }
}

#[test]
fn concat_pattern_requires_spaces_around_double_plus() {
    parse_file_ok(
        r#"
fn split(s: str) -> str {
    s match {
        "hi " ++ rest => rest,
        _ => s,
    }
}
"#,
    );
    parse_file_err(
        r#"
fn split_bad(s: str) -> str {
    s match {
        "hi "++rest => rest,
        _ => s,
    }
}
"#,
    );
}

#[test]
fn wrapping_compound_assignments_are_rejected_and_cmtt_forms_still_parse() {
    for op in ["+%=", "-%=", "*%=", "/%="] {
        parse_file_err(&format!(
            "fn bad() -> u8 {{ var x: u8 = 1; x {op} 2; x }}"
        ));
    }

    parse_file_ok(
        r#"
fn cmtt_ok(x: < S -| v: i32 >) -> <|- i32> {
    x
}
"#,
    );
}
