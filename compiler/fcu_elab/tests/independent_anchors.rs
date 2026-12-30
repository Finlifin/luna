//! A minimal builtin binding module exercises resolution before image writing.
use ast_lowering::lower_to_hir;
use fcu::{AnalUnit, BuiltinAttrId, Fcu};
use fcu_elab::{elaborate_and_check_fcu, ingest_single_hir_package};
use hir::{HirArena, Package};
use resolve::{Resolver, build_module_tree};
use rustc_span::{FileName, SourceMap, source_map::FilePathMapping};

fn ingest(package_name: &str, source: &str) -> Fcu {
    let arena = HirArena::new();
    let map = SourceMap::new(FilePathMapping::empty());
    let diagnostics = diagnostic::DiagnosticContext::new(&map);
    let mut files = vfs::Vfs::new(package_name, "/fixture".into());
    let file = map.new_source_file(FileName::Custom("fixture/lib.fl".into()), source.into());
    let id = files.add_file("lib.fl".into(), file);
    files.selected_root = Some(id);
    let tree = build_module_tree(&map, &diagnostics, &mut files);
    assert!(tree.errors.is_empty(), "{:?}", tree.errors);
    let mut package = Package::new();
    lower_to_hir(
        files.get_ast(id).unwrap(),
        id,
        &arena,
        &map,
        &diagnostics,
        &mut package,
        &mut Resolver::new(&tree),
        tree.file_scopes[&id],
    );
    assert!(!diagnostics.has_errors(), "{:?}", diagnostics.diagnostics());
    let mut fcu = Fcu::new(1);
    ingest_single_hir_package(&mut fcu, package_name, "lib.fl", &package);
    fcu
}

#[test]
fn names_alone_cannot_supply_language_protocols() {
    let fcu = ingest(
        "app",
        "trait Copy {} trait Drop {} trait Eq {} comptime trait ComptimeEq {}",
    );
    assert!(fcu.protocols.copy_trait.is_none());
    assert!(fcu.protocols.drop_trait.is_none());
    assert!(fcu.protocols.eq_trait.is_none());
    assert!(fcu.protocols.comptime_eq_trait.is_none());
}

#[test]
fn independent_bindings_keep_original_identities_after_renaming() {
    let fcu = ingest(
        "builtin",
        r#"
typealias Object = .Object'builtin;
const early: Object = .lang_comptime_stable_list_pattern_view'builtin;
const late: Object = .lang_stable_list_pattern_view'builtin;
^early
comptime unsafe trait Early {}
^late
unsafe trait Late {}
"#,
    );
    for (anchor, expected) in [
        (BuiltinAttrId::LangComptimeStableListPatternView, "Early"),
        (BuiltinAttrId::LangStableListPatternView, "Late"),
    ] {
        let decl = fcu.protocols.trait_decl(anchor).expect("bound protocol");
        assert_eq!(
            fcu.pool.sym_str(fcu.decls.meta(decl).unwrap().name),
            expected
        );
    }
}

#[test]
fn reject_wrong_execution_stage_in_literal_contract() {
    let fcu = ingest(
        "builtin",
        r#"
typealias Object = .Object'builtin;
typealias Symbol = .Symbol'builtin;
typealias Type = .Type'builtin;
const early: Object = .lang_comptime_literal_into'builtin;
^early
comptime trait Early where suffix: Symbol, R: Type {
    pure fn literal_into(comptime value: Self) -> R;
}
"#,
    );
    let id = fcu
        .protocols
        .trait_decl(BuiltinAttrId::LangComptimeLiteralInto)
        .unwrap();
    let report = elaborate_and_check_fcu(&fcu, &[AnalUnit::trait_header(id)], false, 1);
    assert!(
        report.diagnostics.iter().any(|d| {
            d.message.contains("lang_comptime_literal_into")
                && d.message.contains("comptime fn literal_into")
        }),
        "{:?}",
        report.diagnostics
    );
}

#[test]
fn specialized_bound_invokes_derived_siblings_with_concrete_self() {
    use body_ir::{ExprId, ExprView, RawOp};
    use fcu::{DeclId, PackageId, ThreadId};
    use fcu_elab::{
        FcuElabExecutor, collect_package_check_roots, elaborate_and_check_fcu_with_executor,
    };

    let fcu = ingest(
        "builtin",
        r#"
typealias Type = .Type'builtin;
typealias i32 = .i32'builtin;

trait Read {
    fn leaf() -> i32;
    fn outer() -> i32;
}
struct Token {}
derive fn by_value for Read {
    fn leaf() -> i32 { 42i32 }
    fn outer() -> i32 { Self.leaf() }
}
derive Read.use(by_value) for Token;
fn invoke() -> i32 where T :- Read { T.outer() }
"#,
    );
    let exec = FcuElabExecutor::new(false);
    let roots = collect_package_check_roots(&fcu, PackageId(0));
    let report = elaborate_and_check_fcu_with_executor(&fcu, &exec, &roots, 1);
    assert!(!report.has_errors(), "{}", report.diagnostics_sexpr);

    let find = |name: &str| {
        (0..fcu.decls.decl_count())
            .map(DeclId)
            .find(|&d| {
                fcu.decls
                    .meta(d)
                    .is_some_and(|m| fcu.pool.sym_str(m.name) == name)
            })
            .unwrap()
    };
    let token = fcu.pool.intern_term(
        ThreadId::MAIN,
        &semantic_pool::TermKey::Nominal {
            decl: find("Token"),
            args: &[],
        },
    );
    let mut pt = fcu.per_thread(ThreadId::MAIN);
    let mut caller = find("invoke");
    for method in ["outer", "leaf"] {
        let body = exec
            .elaborate_specialized_fn_body(&mut pt, caller, &[token], false)
            .expect("specialize caller")
            .expect("caller body");
        assert!(!body.ops.contains(&RawOp::PENDING_MEMBER_CALL));
        let (callee, arguments) = (0..body.ops.len())
            .find_map(|i| match body.expr_view(ExprId(i as u32)) {
                ExprView::FunctionInstance {
                    declaration,
                    arguments,
                } if fcu
                    .decls
                    .meta(declaration)
                    .is_some_and(|m| fcu.pool.sym_str(m.name) == method) =>
                {
                    Some((declaration, arguments))
                }
                _ => None,
            })
            .expect("generated method call must have a specialization key");
        assert_eq!(fcu.pool.term_slice(arguments).as_slice(), &[token]);
        caller = callee;
    }
}
