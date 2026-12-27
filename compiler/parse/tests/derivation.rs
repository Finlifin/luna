use ast::{Ast, NodeIndex, NodeKind};
use lex::TokenKind;
use parse::parser::Parser;
use rustc_span::source_map::FilePathMapping;
use rustc_span::{FileName, SourceMap};

fn declaration(source: &str) -> Result<(Ast, NodeIndex), String> {
    let map = SourceMap::new(FilePathMapping::empty());
    let file = map.new_source_file(FileName::Custom("derivation.fl".into()), source.into());
    let (tokens, symbols, errors) = lex::lex(source, file.start_pos);
    assert!(errors.is_empty(), "{source}: {errors:?}");
    let mut parser = Parser::new(&map, tokens, symbols, file.start_pos);
    let root = parser
        .try_statement_or_definition()
        .map_err(|error| format!("{error:?}"))?;
    parser.eat_token(TokenKind::Semi);
    if root == 0 || parser.peek_next_token().kind != TokenKind::Eof {
        return Err("incomplete declaration".into());
    }
    let ast = parser.finalize();
    ast.validate_node_layouts().unwrap();
    if ast.get_node_kind(root) == Some(NodeKind::DeriverDef) {
        let dump = ast.dump_to_s_expression(root, &map);
        assert!(dump.starts_with("(DeriverDef "), "{dump}");
        assert_eq!(dump, ast.dump_to_s_expression(root, &map));
    }
    Ok((ast, root))
}

#[test]
fn strategies_keep_inputs_target_clauses_and_members_separate() {
    let (ast,root)=declaration("derive fn fields(config:Config, .enabled:bool=true) for Hash where T :- Eq {assoc Element: Type = T; fn hash(self)->u64 {0}} ").unwrap();
    assert_eq!(ast.get_node_kind(root), Some(NodeKind::DeriverDef));
    let children = ast.get_children(root);
    assert_eq!(children.len(), 5);
    assert_eq!(ast.get_node_kind(children[0]), Some(NodeKind::Id));
    assert_eq!(ast.get_multi_child_slice(children[1]).unwrap().len(), 2);
    assert_eq!(ast.get_node_kind(children[2]), Some(NodeKind::Id));
    assert_eq!(ast.get_multi_child_slice(children[3]).unwrap().len(), 1);
    assert_eq!(ast.get_node_kind(children[4]), Some(NodeKind::Block));
    let body = ast.get_children(children[4]);
    let members = ast.get_multi_child_slice(body[0]).unwrap();
    assert_eq!(members.len(), 2);
    assert_eq!(ast.get_node_kind(members[0]), Some(NodeKind::AssocDecl));
    assert_eq!(ast.get_node_kind(members[1]), Some(NodeKind::Function));
}

#[test]
fn strategies_accept_optional_inputs_and_full_trait_expressions() {
    for text in [
        "derive fn empty for Hash {}",
        "derive fn empty() for Hash {}",
        "derive fn label(text:str) for Format<.json> {fn label(self)->str {text}}",
        "derive fn fields(value:T) for Hash where T, requires T :- Eq {fn hash(self)->u64 {0}}",
        "mod strategies { ^attrs.derivation.default derive fn standard for Hash {} }",
        "pub derive fn exposed for Hash {}",
        "derive fn fields(...types:meta.List<Type>) for Hash {}",
    ] {
        declaration(text).unwrap_or_else(|e| panic!("{text}: {e}"));
    }
}

#[test]
fn applications_keep_explicit_strategy_selection_and_phase_wrapper() {
    for text in [
        "derive Hash for Record",
        "derive Hash.use(fields) for Record",
        "comptime derive Hash.use(fields) for Record",
        "derive Format<.json>.use(label) for Record where T :- Eq",
    ] {
        let (ast, mut root) = declaration(text).unwrap();
        if text.starts_with("comptime") {
            assert_eq!(ast.get_node_kind(root), Some(NodeKind::AttributeSetTrue));
            root = ast.get_children(root)[1];
        }
        assert_eq!(ast.get_node_kind(root), Some(NodeKind::DeriveDef));
    }
}

#[test]
fn malformed_strategy_headers_and_bodies_are_rejected() {
    for text in [
        "derive fn for Hash {}",
        "derive fn missing {}",
        "derive fn missing for {}",
        "derive fn empty for Hash",
        "derive fn empty for Hash;",
        "derive fn empty for Hash = 1",
        "derive fn empty()->Type for Hash {}",
        "derive fn bad(value:) for Hash {}",
        "derive fn bad(.value:bool=) for Hash {}",
        "derive fn bad(value:bool for Hash {}",
        "derive fn bad for Hash {fn unfinished(}",
    ] {
        assert!(declaration(text).is_err(), "accepted: {text}");
    }
}

#[test]
fn default_and_move_are_ordinary_identifiers() {
    for name in ["default", "move"] {
        let (ast, root) = declaration(&format!("values.{name}")).unwrap();
        assert_eq!(ast.get_node_kind(root), Some(NodeKind::ExprStatement));
        assert_eq!(
            ast.get_node_kind(ast.get_children(root)[0]),
            Some(NodeKind::Projection)
        );
        for text in [
            format!("use values.{name} as {name}"),
            format!("use values.{{other as {name}}}"),
            format!("let {name} = true;"),
            format!("let ({name}, other) = pair;"),
            format!("fn {name}(value: u32) -> u32 {{ value }}"),
            format!("fn read({name}: u32) -> u32 {{ {name} }}"),
        ] {
            declaration(&text).unwrap_or_else(|error| panic!("{text}: {error}"));
        }
    }
    for name in ["Itself", "ghost", "opaque"] {
        assert!(declaration(&format!("use values.other as {name}")).is_err());
        assert!(declaration(&format!("let {name} = true;")).is_err());
    }
}

#[test]
fn default_member_is_available_in_qualified_imports() {
    for text in [
        "use attrs.derivation.default",
        "use attrs.derivation.default as automatic",
        "pub use attrs.derivation.default",
        "use attrs.derivation.{default as automatic, other}",
        "use attrs.{derivation.{default as automatic}, other}",
        "use .default as automatic",
        "use ..attrs.derivation.default as automatic",
    ] {
        declaration(text).unwrap_or_else(|error| panic!("{text}: {error}"));
    }
}

#[test]
fn invalid_import_alias_forms_remain_rejected() {
    for text in [
        "use attrs.derivation.{default as}",
        "use attrs.derivation.default extra",
        "use @attrs.derivation.default as automatic",
        "use @foo.bar",
        "impl use @m.part",
    ] {
        assert!(declaration(text).is_err(), "accepted: {text}");
    }
}

#[test]
fn multi_trait_derive_parses_traits_trailing_comma_and_per_trait_strategies() {
    for (text, expected_traits, expected_clauses) in [
        ("derive Copy, Eq, Clone, Debug for DeserializeErr;", 4, 0),
        ("derive Copy, Eq, Clone, for DeserializeErr;", 3, 0),
        (
            "derive Copy, Hash.use(fields), Format<.json>.use(label) for Record<T> where T :- Eq;",
            3,
            1,
        ),
        (
            "comptime derive ComptimeEq, ComptimeClone, ComptimeDebug for Record;",
            3,
            0,
        ),
    ] {
        let (ast, mut root) = declaration(text).unwrap_or_else(|e| panic!("{text}: {e}"));
        if text.starts_with("comptime") {
            assert_eq!(ast.get_node_kind(root), Some(NodeKind::AttributeSetTrue));
            root = ast.get_children(root)[1];
        }
        assert_eq!(ast.get_node_kind(root), Some(NodeKind::DeriveDef));
        let children = ast.get_children(root);
        assert_eq!(children.len(), 3, "{text}");
        let traits = ast.get_multi_child_slice(children[0]).unwrap();
        assert_eq!(traits.len(), expected_traits, "{text}");
        let clauses = ast.get_multi_child_slice(children[2]).unwrap();
        assert_eq!(clauses.len(), expected_clauses, "{text}");
    }

    // Named derive cannot list multiple traits.
    assert!(
        declaration("derive:multi Copy, Clone for Record;").is_err(),
        "named derive must reject multiple traits"
    );
    // Missing trait expression before `for` or double comma must be rejected.
    assert!(declaration("derive for Record;").is_err());
    assert!(declaration("derive Copy, , Clone for Record;").is_err());
}

#[test]
fn reserved_and_contextual_keywords_escape_in_member_and_path_positions() {
    let keywords = [
        "static", "inline", "case", "catch", "atomic", "spec", "verified", "ghost", "opaque",
        "opens", "extend", "axiom", "lemma", "Fn",
    ];
    for kw in keywords {
        // Qualified member projection and attribute path.
        let proj = format!("attrs.mem.{kw}");
        let (ast, root) = declaration(&proj).unwrap_or_else(|e| panic!("{proj}: {e}"));
        assert_eq!(ast.get_node_kind(root), Some(NodeKind::ExprStatement));
        let proj_node = ast.get_children(root)[0];
        assert_eq!(ast.get_node_kind(proj_node), Some(NodeKind::Projection));
        let member_node = ast.get_children(proj_node)[1];
        assert_eq!(
            ast.decode_id_symbol(member_node),
            Some(lex::Symbol::intern(kw)),
            "member symbol must preserve `{kw}`"
        );

        // Qualified import path + grouped import with alias.
        for use_stmt in [
            format!("use attrs.mem.{kw} as aliased_member"),
            format!("use attrs.mem.{{{kw} as aliased_member}}"),
            format!("pub use attrs.mem.{kw} as pub_aliased"),
        ] {
            declaration(&use_stmt).unwrap_or_else(|e| panic!("{use_stmt}: {e}"));
        }

        // Ordinary alias/binding target remains rejected for reserved/keyword spellings.
        let bad_alias = format!("use attrs.mem.{kw} as {kw}");
        assert!(
            declaration(&bad_alias).is_err(),
            "keyword `{kw}` must remain rejected as import alias: {bad_alias}"
        );
    }
}

#[test]
fn struct_fields_accept_pub_and_private_visibility_modifiers() {
    let src = r#"
        struct Encapsulated {
            pub visible: i32,
            private secret: i32 = 1,
            package_local: i32,
        }
    "#;
    let (ast, root) = declaration(src).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(ast.get_node_kind(root), Some(NodeKind::StructDef));
    let block = ast.get_children(root)[2];
    let elems_node = ast.get_children(block)[0];
    let elems = ast.get_multi_child_slice(elems_node).unwrap();
    assert_eq!(elems.len(), 3);
    assert_eq!(ast.get_node_kind(elems[0]), Some(NodeKind::Pub));
    assert_eq!(
        ast.get_node_kind(ast.get_children(elems[0])[0]),
        Some(NodeKind::StructField)
    );
    assert_eq!(ast.get_node_kind(elems[1]), Some(NodeKind::Private));
    assert_eq!(
        ast.get_node_kind(ast.get_children(elems[1])[0]),
        Some(NodeKind::StructField)
    );
    assert_eq!(ast.get_node_kind(elems[2]), Some(NodeKind::StructField));
}
