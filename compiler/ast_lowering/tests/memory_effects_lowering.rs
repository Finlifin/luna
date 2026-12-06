use ast_lowering::lower_to_hir;
use hir::{
    ClauseConstraintKind, ExprKind, HirArena, ItemKind, OutcomeExpr, OwnerId, Package, Symbol,
};
use resolve::{Resolver, build_module_tree};
use rustc_span::{FileName, SourceMap, source_map::FilePathMapping};

fn lower_source<'hir>(arena: &'hir HirArena, src: &str) -> Package<'hir> {
    let map = SourceMap::new(FilePathMapping::empty());
    let diagnostics = diagnostic::DiagnosticContext::new(&map);
    let mut vfs = vfs::Vfs::new("app", "/app".into());
    let sf = map.new_source_file(FileName::Custom("app/lib.fl".into()), src.into());
    let id = vfs.add_file("lib.fl".into(), sf);
    vfs.selected_root = Some(id);

    let module_tree = build_module_tree(&map, &diagnostics, &mut vfs);
    assert!(
        !diagnostics.has_errors(),
        "parse errors: {:?}",
        diagnostics.diagnostics()
    );
    assert!(
        module_tree.errors.is_empty(),
        "resolve errors: {:?}",
        module_tree.errors
    );

    let mut package = Package::new();
    let mut resolver = Resolver::new(&module_tree);
    let ast = vfs.get_ast(id).expect("parsed AST");
    let file_scope = module_tree.file_scopes[&id];
    lower_to_hir(
        ast,
        id,
        arena,
        &map,
        &diagnostics,
        &mut package,
        &mut resolver,
        file_scope,
    );
    assert!(
        !diagnostics.has_errors(),
        "lowering errors: {:?}",
        diagnostics.diagnostics()
    );
    package
}

fn find_owner(package: &Package<'_>, name: &str) -> OwnerId {
    let sym = Symbol::intern(name);
    package
        .owners()
        .find_map(|(owner, _)| {
            let item = package.item(owner)?;
            (item.ident.name == sym).then_some(owner)
        })
        .unwrap_or_else(|| panic!("missing HIR owner `{name}`"))
}

#[test]
fn lowers_views_outcomes_reachability_labels_and_move_spec_fn() {
    let arena = HirArena::new();
    let src = r#"
        pub struct MemoryView {}
        pub struct MemoryEffect {}
        pub struct Str {}
        pub struct Int {}

        pub spec fn move(v: MemoryView) -> MemoryEffect = MemoryEffect {};
        pub spec fn read(v: MemoryView) -> MemoryEffect = MemoryEffect {};
        pub spec fn write(v: MemoryView) -> MemoryEffect = MemoryEffect {};

        pub fn longer(a: Str, b: Str) -> &(a, b) Str
        where outcomes read(a'cell)
        {
            assumes:both_ok true;
            a
        }

        pub fn chained(a: Str, b: Str) -> &a &b Str
        where outcomes
            case:first true => read(a'refcell),
            case:fallback else => write(b'refcell(0)),
            ensures:done true
        {
            asserts:check true;
            a
        }
    "#;
    let package = lower_source(&arena, src);

    // 1. `move` is lowered as an ordinary spec fn item.
    let move_owner = find_owner(&package, "move");
    let ItemKind::Fn(move_sig, _) = &package.item(move_owner).unwrap().kind else {
        panic!("expected `move` to lower as Fn");
    };
    assert!(move_sig.modifiers.is_spec);

    // 2. `longer` lowers `&(a, b) Str` to 2 reachability targets, unconditional outcomes with TakeCell, and `:both_ok` label.
    let longer_owner = find_owner(&package, "longer");
    let ItemKind::Fn(longer_sig, longer_body) = &package.item(longer_owner).unwrap().kind else {
        panic!("expected `longer` Fn");
    };
    let ret = longer_sig.return_ty.expect("return type");
    let ExprKind::ReachabilityQualifiedType { targets, .. } = ret.kind else {
        panic!("expected ReachabilityQualifiedType, got {:?}", ret.kind);
    };
    assert_eq!(targets.len(), 2);
    assert_eq!(longer_sig.clause_constraints.len(), 1);
    let ClauseConstraintKind::Outcome(OutcomeExpr::Unconditional(eff)) =
        longer_sig.clause_constraints[0].kind
    else {
        panic!("expected unconditional OutcomeExpr");
    };
    let ExprKind::Application(_, args) = eff.kind else {
        panic!("expected Application in outcomes");
    };
    let hir::common::Arg::Positional(arg0) = args[0] else {
        panic!("expected positional arg");
    };
    assert!(matches!(arg0.kind, ExprKind::TakeCell(_)));

    let body_expr = package.body(*longer_body).unwrap().value;
    let ExprKind::Block(block) = body_expr.kind else {
        panic!("expected block body");
    };
    let assumes_expr = match block.stmts[0].kind {
        ExprKind::Semi(inner) => inner,
        _ => &block.stmts[0],
    };
    assert!(matches!(assumes_expr.kind, ExprKind::Assumes(_)));
    assert_eq!(
        package
            .statement_labels
            .get(&assumes_expr.hir_id)
            .map(|id| id.name),
        Some(Symbol::intern("both_ok"))
    );

    // 3. `chained` lowers `&a &b Str`, conditional `outcomes` cases with TakeRefCell (bare + ranged), and trailing `ensures:done`.
    let chained_owner = find_owner(&package, "chained");
    let ItemKind::Fn(chained_sig, chained_body) = &package.item(chained_owner).unwrap().kind else {
        panic!("expected `chained` Fn");
    };
    let ret = chained_sig.return_ty.expect("return type");
    let ExprKind::ReachabilityQualifiedType { targets, inner } = ret.kind else {
        panic!("expected outer ReachabilityQualifiedType");
    };
    assert_eq!(targets.len(), 1);
    assert!(matches!(
        inner.kind,
        ExprKind::ReachabilityQualifiedType { .. }
    ));

    assert_eq!(chained_sig.clause_constraints.len(), 2);
    let ClauseConstraintKind::Outcome(OutcomeExpr::Cases(cases)) =
        chained_sig.clause_constraints[0].kind
    else {
        panic!("expected conditional OutcomeExpr::Cases");
    };
    assert_eq!(cases.len(), 2);
    assert_eq!(cases[0].label.unwrap().name, Symbol::intern("first"));
    assert!(cases[0].condition.is_some());
    assert_eq!(cases[1].label.unwrap().name, Symbol::intern("fallback"));
    assert!(cases[1].condition.is_none());

    let ExprKind::Application(_, c0_args) = cases[0].effect.kind else {
        panic!("expected Application in case 0");
    };
    let hir::common::Arg::Positional(c0_arg) = c0_args[0] else {
        panic!("expected positional arg");
    };
    assert!(matches!(
        c0_arg.kind,
        ExprKind::TakeRefCell { range: None, .. }
    ));

    let ExprKind::Application(_, c1_args) = cases[1].effect.kind else {
        panic!("expected Application in case 1");
    };
    let hir::common::Arg::Positional(c1_arg) = c1_args[0] else {
        panic!("expected positional arg");
    };
    assert!(matches!(
        c1_arg.kind,
        ExprKind::TakeRefCell { range: Some(_), .. }
    ));

    assert!(matches!(
        chained_sig.clause_constraints[1].kind,
        ClauseConstraintKind::Ensures(_)
    ));
    assert_eq!(
        chained_sig.clause_constraints[1].label.unwrap().name,
        Symbol::intern("done")
    );

    let chained_body_expr = package.body(*chained_body).unwrap().value;
    let ExprKind::Block(chained_block) = chained_body_expr.kind else {
        panic!("expected block body");
    };
    let asserts_expr = match chained_block.stmts[0].kind {
        ExprKind::Semi(inner) => inner,
        _ => &chained_block.stmts[0],
    };
    assert!(matches!(asserts_expr.kind, ExprKind::Asserts(_)));
    assert_eq!(
        package
            .statement_labels
            .get(&asserts_expr.hir_id)
            .map(|id| id.name),
        Some(Symbol::intern("check"))
    );
}
