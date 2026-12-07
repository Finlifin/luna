use diagnostic::DiagnosticContext;
use parse::parser::Parser;
use rustc_span::source_map::FilePathMapping;
use rustc_span::{FileName, SourceMap};

fn parse_file_sexpr(source: &str) -> String {
    let map = SourceMap::new(FilePathMapping::empty());
    let file = map.new_source_file(FileName::Custom("object_literals.fl".into()), source.into());
    let (tokens, symbols, errors) = lex::lex(source, file.start_pos);
    assert!(errors.is_empty(), "{source}: {errors:?}");
    let diag = DiagnosticContext::new(&map);
    let mut parser = Parser::new(&map, tokens, symbols, file.start_pos);
    assert!(parser.parse(&diag), "{source}: parse errors encountered");
    let ast = parser.finalize();
    ast.validate_structure().unwrap();
    ast.dump_to_s_expression(ast.root, &map)
}

#[test]
fn object_literal_parses_directly_as_block_tail_expression() {
    let source = r#"
pub pure comptime fn tag_field(tag_name: str) -> Object {
    {
        serialization_tag_field: tag_name,
    }
}
"#;
    let dump = parse_file_sexpr(source);
    assert!(dump.contains("(Object"), "{dump}");
    assert!(dump.contains("(Property"), "{dump}");
}

#[test]
fn object_literal_parses_in_lambda_match_when_and_postfix_positions() {
    let source = r#"
pub pure comptime fn make(a: str, b: str, flag: bool) -> Object {
    let f = |x: str| { key: x };
    let m = flag match {
        true => { first: a, second: b },
        false => { first: b },
    };
    let w = when {
        flag => { a, b },
        else => { a: a },
    };
    { first: a }.merge(m)
}
"#;
    let dump = parse_file_sexpr(source);
    assert!(dump.contains("(Object"), "{dump}");
    assert!(dump.contains("(Property"), "{dump}");
}

#[test]
fn empty_braces_in_statement_or_tail_position_parse_as_object_not_block() {
    let source = r#"
pub pure comptime fn empty_obj() -> Object {
    {}
}
"#;
    let dump = parse_file_sexpr(source);
    assert!(dump.contains("(Object"), "{dump}");
    assert_eq!(dump.matches("(Block").count(), 1, "{dump}");
}
