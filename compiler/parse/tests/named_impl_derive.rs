use ast::{Ast, NodeIndex, NodeKind};
use diagnostic::DiagnosticContext;
use parse::fragment::FragmentKind;
use parse::parser::Parser;
use rustc_span::source_map::FilePathMapping;
use rustc_span::{FileName, SourceMap};

fn parse_file(src: &str) -> (Ast, SourceMap, bool) {
    let sm = SourceMap::new(FilePathMapping::empty());
    let sf = sm.new_source_file(FileName::Custom("named_impl.fl".into()), src.to_string());
    let (tokens, symbols, lex_errors) = lex::lex(src, sf.start_pos);
    assert!(lex_errors.is_empty(), "lex errors: {lex_errors:?}");
    let diag = DiagnosticContext::new(&sm);
    let mut parser = Parser::new(&sm, tokens, symbols, sf.start_pos);
    let ok = parser.parse(&diag);
    (parser.finalize(), sm, ok)
}

fn top_items(ast: &Ast) -> Vec<NodeIndex> {
    assert_eq!(ast.get_node_kind(ast.root), Some(NodeKind::FileScope));
    let list = ast.get_children(ast.root)[0];
    ast.get_multi_child_slice(list).unwrap().to_vec()
}

fn unwrap_wrappers(ast: &Ast, mut node: NodeIndex) -> (Vec<NodeKind>, NodeIndex) {
    let mut wrappers = Vec::new();
    while let Some(kind) = ast.get_node_kind(node) {
        let ch = ast.get_children(node);
        match kind {
            NodeKind::Pub | NodeKind::Private => {
                wrappers.push(kind);
                node = ch[0];
            }
            NodeKind::Attribute | NodeKind::AttributeSetTrue => {
                wrappers.push(kind);
                node = ch[1];
            }
            _ => break,
        }
    }
    (wrappers, node)
}

#[test]
fn parses_named_trait_impl_inherent_impl_and_derive() {
    let src = r#"
impl:sort_for_ord_vec Sort for Vec<T> where T :- math.Order {
    fn sort(*self) {}
}

impl:custom_ops Vec<T> where T {
    fn helper() -> i32 { 1 }
}

derive:some_derivation Debug for SomeData where T :- Debug;
"#;
    let (ast, _sm, ok) = parse_file(src);
    assert!(ok, "expected clean parse");
    ast.validate_structure().expect("valid AST structure");

    let items = top_items(&ast);
    assert_eq!(items.len(), 3);

    // 1. NamedImplTraitDef
    let (kind0, _, ch0) = ast.get_node(items[0]).unwrap();
    assert_eq!(kind0, NodeKind::NamedImplTraitDef);
    assert_eq!(ch0.len(), 5);
    assert_eq!(
        ast.decode_id_symbol(ch0[0]).map(|s| s.as_str().to_string()),
        Some("sort_for_ord_vec".to_string())
    );
    assert_eq!(
        ast.decode_id_symbol(ch0[1]).map(|s| s.as_str().to_string()),
        Some("Sort".to_string())
    );
    assert_eq!(
        ast.get_node_kind(ch0[2]),
        Some(NodeKind::NormalFormHeadApplication)
    );
    assert_eq!(ast.get_multi_child_slice(ch0[3]).unwrap().len(), 1);
    assert_eq!(ast.get_node_kind(ch0[4]), Some(NodeKind::Block));

    // 2. NamedImplDef
    let (kind1, _, ch1) = ast.get_node(items[1]).unwrap();
    assert_eq!(kind1, NodeKind::NamedImplDef);
    assert_eq!(ch1.len(), 4);
    assert_eq!(
        ast.decode_id_symbol(ch1[0]).map(|s| s.as_str().to_string()),
        Some("custom_ops".to_string())
    );
    assert_eq!(
        ast.get_node_kind(ch1[1]),
        Some(NodeKind::NormalFormHeadApplication)
    );
    assert_eq!(ast.get_multi_child_slice(ch1[2]).unwrap().len(), 1);
    assert_eq!(ast.get_node_kind(ch1[3]), Some(NodeKind::Block));

    // 3. NamedDeriveDef
    let (kind2, _, ch2) = ast.get_node(items[2]).unwrap();
    assert_eq!(kind2, NodeKind::NamedDeriveDef);
    assert_eq!(ch2.len(), 4);
    assert_eq!(
        ast.decode_id_symbol(ch2[0]).map(|s| s.as_str().to_string()),
        Some("some_derivation".to_string())
    );
    assert_eq!(
        ast.decode_id_symbol(ch2[1]).map(|s| s.as_str().to_string()),
        Some("Debug".to_string())
    );
    assert_eq!(
        ast.decode_id_symbol(ch2[2]).map(|s| s.as_str().to_string()),
        Some("SomeData".to_string())
    );
    assert_eq!(ast.get_multi_child_slice(ch2[3]).unwrap().len(), 1);
}

#[test]
fn preserves_visibility_comptime_attributes_and_anonymous_forms() {
    let src = r#"
pub impl:pub_sort Sort for Vec<T> {}
private impl:priv_ops Foo {}
comptime impl:ct_ops Foo {}
pub comptime impl:pub_ct_trait Bar for Foo {}
pub derive:pub_dbg Debug for Foo;
^attrs.custom_tag pub impl:attr_impl Foo {}

impl Vec<T> {}
impl Sort for Vec<T> {}
derive Debug for Foo;
derive fn my_strategy for Debug {}
"#;
    let (ast, _sm, ok) = parse_file(src);
    assert!(ok, "expected clean parse");
    ast.validate_structure().expect("valid AST structure");

    let items = top_items(&ast);
    assert_eq!(items.len(), 10);

    let (w0, n0) = unwrap_wrappers(&ast, items[0]);
    assert_eq!(w0, vec![NodeKind::Pub]);
    assert_eq!(ast.get_node_kind(n0), Some(NodeKind::NamedImplTraitDef));

    let (w1, n1) = unwrap_wrappers(&ast, items[1]);
    assert_eq!(w1, vec![NodeKind::Private]);
    assert_eq!(ast.get_node_kind(n1), Some(NodeKind::NamedImplDef));

    let (w2, n2) = unwrap_wrappers(&ast, items[2]);
    assert_eq!(w2, vec![NodeKind::AttributeSetTrue]);
    assert_eq!(ast.get_node_kind(n2), Some(NodeKind::NamedImplDef));

    let (w3, n3) = unwrap_wrappers(&ast, items[3]);
    assert_eq!(w3, vec![NodeKind::Pub, NodeKind::AttributeSetTrue]);
    assert_eq!(ast.get_node_kind(n3), Some(NodeKind::NamedImplTraitDef));

    let (w4, n4) = unwrap_wrappers(&ast, items[4]);
    assert_eq!(w4, vec![NodeKind::Pub]);
    assert_eq!(ast.get_node_kind(n4), Some(NodeKind::NamedDeriveDef));

    let (w5, n5) = unwrap_wrappers(&ast, items[5]);
    assert_eq!(w5, vec![NodeKind::Attribute, NodeKind::Pub]);
    assert_eq!(ast.get_node_kind(n5), Some(NodeKind::NamedImplDef));

    // Anonymous forms remain 100% identical
    assert_eq!(ast.get_node_kind(items[6]), Some(NodeKind::ImplDef));
    assert_eq!(ast.get_node_kind(items[7]), Some(NodeKind::ImplTraitDef));
    assert_eq!(ast.get_node_kind(items[8]), Some(NodeKind::DeriveDef));
    assert_eq!(ast.get_node_kind(items[9]), Some(NodeKind::DeriverDef));
}

#[test]
fn rejects_malformed_named_impl_and_derive() {
    for bad in [
        "impl: Foo {}",
        "impl:123 Foo {}",
        "derive: Debug for Foo;",
        "derive:bad fn strategy for Debug {}",
    ] {
        let (_ast, _sm, ok) = parse_file(bad);
        assert!(!ok, "expected syntax error for `{bad}`");
    }
}

#[test]
fn fragment_item_accepts_named_impl_and_derive() {
    for src in [
        "impl:ops Foo { fn x() -> i32 { 1 } }",
        "impl:ord Order for Foo {}",
        "derive:dbg Debug for Foo;",
        "impl use sorts.sort_impl;",
        "impl use sorts.{a, b};",
    ] {
        let sm = SourceMap::new(FilePathMapping::empty());
        let sf = sm.new_source_file(FileName::Custom("frag.fl".into()), src.to_string());
        let (tokens, symbols, lex_errors) = lex::lex(src, sf.start_pos);
        assert!(lex_errors.is_empty());
        let mut parser = Parser::new(&sm, tokens, symbols, sf.start_pos);
        let m = parser
            .parse_single_fragment(FragmentKind::Item)
            .expect("should parse as Item fragment");
        assert_ne!(m.root, 0);
    }
}

#[test]
fn parses_impl_use_paths_grouped_and_inside_adts() {
    let src = r#"
impl use sorts.sort_impl;
impl use .helper.{first, second};
impl use local_mod.ops;

struct Boxed {
    x: i32,
    impl use sorts.boxed_ops;
}

enum Choice {
    empty,
    impl use sorts.choice_impl;
}
"#;
    let (ast, _sm, ok) = parse_file(src);
    assert!(ok, "expected clean parse for `impl use`");
    ast.validate_structure().expect("valid AST structure");

    let items = top_items(&ast);
    assert_eq!(items.len(), 5);
    assert_eq!(ast.get_node_kind(items[0]), Some(NodeKind::ImplUse));
    assert_eq!(ast.get_node_kind(items[1]), Some(NodeKind::ImplUse));
    assert_eq!(ast.get_node_kind(items[2]), Some(NodeKind::ImplUse));
    assert_eq!(ast.get_node_kind(items[3]), Some(NodeKind::StructDef));
    assert_eq!(ast.get_node_kind(items[4]), Some(NodeKind::EnumDef));

    // Verify nested `impl use` inside `struct` and `enum` bodies (`StructDef`/`EnumDef`: a, N, b where b is Block).
    let struct_block = ast.get_children(items[3])[2];
    let struct_members = ast
        .get_multi_child_slice(ast.get_children(struct_block)[0])
        .unwrap();
    assert_eq!(
        ast.get_node_kind(struct_members[1]),
        Some(NodeKind::ImplUse)
    );

    let enum_block = ast.get_children(items[4])[2];
    let enum_members = ast
        .get_multi_child_slice(ast.get_children(enum_block)[0])
        .unwrap();
    assert_eq!(ast.get_node_kind(enum_members[1]), Some(NodeKind::ImplUse));
}

#[test]
fn named_derive_rejects_multiple_traits() {
    let (_ast, _sm, ok) = parse_file("derive:bad Copy, Clone for Point;");
    assert!(!ok, "named derive must reject multiple traits");
}

#[test]
fn rejects_at_package_path_in_use_and_impl_use() {
    for src in [
        "use @foo.bar;",
        "use @.a.A;",
        "use .@foo.bar;",
        "use a.{@b};",
        "impl use @sorts.sort_impl;",
        "impl use @sorts.{a, b};",
        "struct S { impl use @sorts.ops; }",
    ] {
        let (_ast, _sm, ok) = parse_file(src);
        assert!(
            !ok,
            "`@` is reserved for macros; parser must reject `{src}`"
        );
    }
}
