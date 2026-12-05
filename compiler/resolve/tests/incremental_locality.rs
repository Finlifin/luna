use diagnostic::FlurryError;
use resolve::{
    BindingKind, DependencyEdge, ExportSlotKey, NegativeExportDep, ResolveError, Resolver, ScopeId,
    build_module_tree, build_package_set, build_package_set_with_preludes,
    format_negative_export_deps,
};
use rustc_span::{DUMMY_SP, FileName, SourceMap, source_map::FilePathMapping};
use symbol::Symbol;

fn single_package_tree(source: &str) -> (resolve::ModuleTree, SourceMap) {
    let map = SourceMap::new(FilePathMapping::empty());
    let diagnostics = diagnostic::DiagnosticContext::new(&map);
    let mut vfs = vfs::Vfs::new("app", "/app".into());
    let file = map.new_source_file(FileName::Custom("app/lib.fl".into()), source.into());
    vfs.selected_root = Some(vfs.add_file("lib.fl".into(), file));
    let tree = build_module_tree(&map, &diagnostics, &mut vfs);
    assert!(!diagnostics.has_errors(), "fixture must parse:\n{source}");
    (tree, map)
}

fn find_scope(tree: &resolve::ModuleTree, name: &str) -> ScopeId {
    tree.scope_tree
        .iter()
        .find(|s| s.name == Some(Symbol::intern(name)))
        .unwrap_or_else(|| panic!("missing scope `{name}`"))
        .id
}

#[test]
fn public_glob_reexport_is_rejected_while_local_globs_and_preludes_work() {
    // Direct `pub use source.*;` is rejected with ResolveError::PublicGlobImport (E4015).
    let (tree, map) = single_package_tree(
        "mod source { pub fn alpha() {} } pub mod bridge { pub use source.*; }",
    );
    assert_eq!(tree.errors.len(), 1, "{:?}", tree.errors);
    let err = &tree.errors[0];
    assert!(
        matches!(err, ResolveError::PublicGlobImport { .. }),
        "expected PublicGlobImport, got {err:?}"
    );
    assert_eq!(err.error_code(), 4015);
    assert_eq!(err.error_name(), "public_glob_import");
    let diag = diagnostic::DiagnosticContext::new(&map);
    err.emit(&diag, rustc_span::BytePos(0));
    let rendered = diag.diagnostics();
    assert_eq!(rendered.len(), 1);
    assert!(
        rendered[0]
            .helps
            .iter()
            .any(|h| h.contains("pub use Path.{Item1, Item2};")),
        "expected explicit re-export help, got {:?}",
        rendered[0].helps
    );

    // Grouped `pub use a.{b.*, c};` also rejects the wildcard member.
    let (grouped, _) = single_package_tree(
        "pub mod a { pub mod b { pub fn x() {} } pub fn c() {} } pub mod out { pub use a.{b.*, c}; }",
    );
    assert!(
        grouped
            .errors
            .iter()
            .any(|e| matches!(e, ResolveError::PublicGlobImport { .. })),
        "expected PublicGlobImport in grouped re-export, got {:?}",
        grouped.errors
    );

    // Local `use source.*;` and `private use source.*;` continue working identically.
    let (local_ok, _) = single_package_tree(
        "mod source { pub fn alpha() {} } mod client1 { use source.*; } mod client2 { private use source.*; }",
    );
    assert!(local_ok.errors.is_empty(), "{:?}", local_ok.errors);
    let resolver = Resolver::new(&local_ok);
    for client in ["client1", "client2"] {
        let scope = find_scope(&local_ok, client);
        assert!(
            resolver
                .resolve_name(Symbol::intern("alpha"), scope, DUMMY_SP)
                .is_ok(),
            "{client} should resolve `alpha` via local glob"
        );
    }

    // Default prelude injection (internal non-public glob) keeps working cleanly.
    let map = SourceMap::new(FilePathMapping::empty());
    let diagnostics = diagnostic::DiagnosticContext::new(&map);
    let make_pkg = |name: &str, src: &str| {
        let mut vfs = vfs::Vfs::new(name, format!("/{name}").into());
        let file = map.new_source_file(FileName::Custom(format!("{name}/lib.fl")), src.into());
        vfs.selected_root = Some(vfs.add_file("lib.fl".into(), file));
        vfs
    };
    let mut builtin = make_pkg("builtin", "pub mod prelude { pub fn core_item() {} }");
    let mut app = make_pkg("app", "fn main() {}");
    let res = build_package_set_with_preludes(
        &map,
        &diagnostics,
        &mut [(0, &mut builtin), (1, &mut app)],
        &[],
        Some(0),
        &[0],
    )
    .unwrap();
    assert!(res.tree.errors.is_empty(), "{:?}", res.tree.errors);
    let app_resolver = Resolver::new(&res.tree);
    assert!(
        app_resolver
            .resolve_name(
                Symbol::intern("core_item"),
                res.package_scopes[&1],
                DUMMY_SP
            )
            .is_ok()
    );
}

#[test]
fn export_slot_table_and_exported_traits_isolate_non_trait_additions() {
    let base_src = "mod provider { pub fn foo() {} pub trait Show {} private trait Secret {} } mod client { use provider.*; }";
    let edited_src = "mod provider { pub fn bar_added_before() {} pub struct Extra {} pub fn foo() {} pub trait Show {} private trait Secret {} } mod client { use provider.*; }";
    let new_trait_src = "mod provider { pub fn foo() {} pub trait Show {} pub trait Eq {} private trait Secret {} } mod client { use provider.*; }";

    let (base_tree, _) = single_package_tree(base_src);
    let (edited_tree, _) = single_package_tree(edited_src);
    let (new_trait_tree, _) = single_package_tree(new_trait_src);
    assert!(base_tree.errors.is_empty(), "{:?}", base_tree.errors);
    assert!(edited_tree.errors.is_empty(), "{:?}", edited_tree.errors);
    assert!(
        new_trait_tree.errors.is_empty(),
        "{:?}",
        new_trait_tree.errors
    );

    let p_base = find_scope(&base_tree, "provider");
    let p_edited = find_scope(&edited_tree, "provider");
    let p_new_trait = find_scope(&new_trait_tree, "provider");

    // Adding unrelated non-trait declarations BEFORE `foo` and `Show` must NOT
    // dirty `ExportSlot(provider, "foo")` or `ExportedTraits(provider)`!
    let foo = Symbol::intern("foo");
    assert_eq!(
        base_tree.export_slots().slot_fingerprint(p_base, foo),
        edited_tree.export_slots().slot_fingerprint(p_edited, foo),
    );
    assert_eq!(
        base_tree.export_slots().exported_traits(p_base),
        edited_tree.export_slots().exported_traits(p_edited),
    );
    assert_eq!(
        base_tree.export_slots().exported_traits_fingerprint(p_base),
        edited_tree
            .export_slots()
            .exported_traits_fingerprint(p_edited),
    );

    // Adding a new trait `Eq` DOES change `ExportedTraits(provider)` and its fingerprint.
    assert_ne!(
        base_tree.export_slots().exported_traits_fingerprint(p_base),
        new_trait_tree
            .export_slots()
            .exported_traits_fingerprint(p_new_trait),
    );
    assert!(
        new_trait_tree
            .export_slots()
            .is_trait_exported(p_new_trait, Symbol::intern("Eq"))
    );
    assert!(
        !edited_tree
            .export_slots()
            .is_trait_exported(p_edited, Symbol::intern("Extra"))
    );

    // Glob trait dot-method discovery sees `Show` (from `ExportedTraits(provider)`)
    // and never leaks private `Secret` or non-trait `foo`/`Extra`.
    let resolver = Resolver::new(&edited_tree);
    let client = find_scope(&edited_tree, "client");
    let plan = resolver.visible_trait_sources(client, DUMMY_SP);
    let trait_names: Vec<&str> = plan.names.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(trait_names, ["Show"]);

    // Deterministic S-expression Display for ExportSlotTable.
    let sexp = edited_tree.export_slots().to_string();
    assert!(sexp.starts_with("(export-slot-table (slots"));
    assert!(sexp.contains("(exported-traits"));
}

#[test]
fn negative_export_deps_record_missing_glob_names_and_ignore_unrelated_additions() {
    let source = r#"
        pub fn outer_foo() {}
        mod provider {
            pub fn provided() {}
        }
        mod consumer {
            use provider.*;
            fn local_item() {}
        }
    "#;
    let (tree, _) = single_package_tree(source);
    assert!(tree.errors.is_empty(), "{:?}", tree.errors);

    let provider = find_scope(&tree, "provider");
    let consumer = find_scope(&tree, "consumer");
    let resolver = Resolver::new(&tree);

    let outer_foo = Symbol::intern("outer_foo");
    let local_item = Symbol::intern("local_item");
    let provided = Symbol::intern("provided");
    let unrelated_bar = Symbol::intern("bar");

    // Resolve an enclosing-scope name, a direct declaration, and a glob-provided name.
    assert!(resolver.resolve_name(outer_foo, consumer, DUMMY_SP).is_ok());
    assert!(
        resolver
            .resolve_name(local_item, consumer, DUMMY_SP)
            .is_ok()
    );
    assert!(resolver.resolve_name(provided, consumer, DUMMY_SP).is_ok());

    let deps = resolver.negative_export_deps();
    let consumer_deps = deps
        .get(&consumer)
        .expect("consumer should record negative deps");

    // `outer_foo` and `local_item` are NOT exported by `provider`, so both are recorded.
    assert!(consumer_deps.contains(&NegativeExportDep::new(provider, outer_foo)));
    assert!(consumer_deps.contains(&NegativeExportDep::new(provider, local_item)));
    // `provided` IS exported by `provider`, so it is a positive dep, NOT a negative dep.
    assert!(!consumer_deps.contains(&NegativeExportDep::new(provider, provided)));

    // Adding unrelated `bar` to `provider` does NOT invalidate `consumer`!
    assert!(
        !resolver
            .is_invalidated_by_export_change(consumer, ExportSlotKey::new(provider, unrelated_bar))
    );
    // Adding `outer_foo` to `provider` WOULD invalidate `consumer`.
    assert!(
        resolver.is_invalidated_by_export_change(consumer, ExportSlotKey::new(provider, outer_foo))
    );

    // Deterministic S-expression formatting.
    let sexp = format_negative_export_deps(&deps);
    assert!(sexp.starts_with("(negative-export-deps (consumer "));
    assert!(sexp.contains("\"outer_foo\""));
    assert!(sexp.contains("\"local_item\""));
}

#[test]
fn named_impl_and_derive_register_as_named_export_slots_and_support_pub_use() {
    let map = SourceMap::new(FilePathMapping::empty());
    let diagnostics = diagnostic::DiagnosticContext::new(&map);

    let provider_src = r#"
        pub trait Show {
            fn show(self) -> bool;
        }
        pub struct Boxed where T {
            value: T,
        }
        pub mod internal {
            use .Show;
            use .Boxed;

            pub impl:boxed_helper Boxed<T> where T {
                pub fn helper() {}
            }
            pub impl:show_for_boxed Show for Boxed<T> where T {
                fn show(self) -> bool { true }
            }
            pub derive:debug_boxed Show for Boxed<T> where T;
            private impl:hidden_impl Show for Boxed<T> where T {
                fn show(self) -> bool { false }
            }
        }
        pub use internal.{boxed_helper, show_for_boxed, debug_boxed};
    "#;
    let client_src = r#"
        use lib_pkg.{boxed_helper, show_for_boxed, debug_boxed};
    "#;

    let make_pkg = |name: &str, src: &str| {
        let mut vfs = vfs::Vfs::new(name, format!("/{name}").into());
        let file = map.new_source_file(FileName::Custom(format!("{name}/lib.fl")), src.into());
        vfs.selected_root = Some(vfs.add_file("lib.fl".into(), file));
        vfs
    };
    let mut lib_pkg = make_pkg("lib_pkg", provider_src);
    let mut client_pkg = make_pkg("client", client_src);
    let res = build_package_set(
        &map,
        &diagnostics,
        &mut [(1, &mut lib_pkg), (2, &mut client_pkg)],
        &[DependencyEdge {
            requester: 2,
            alias: "lib_pkg".into(),
            provider: 1,
        }],
    )
    .unwrap();
    assert!(!diagnostics.has_errors());
    assert!(res.tree.errors.is_empty(), "{:?}", res.tree.errors);

    let internal_scope = find_scope(&res.tree, "internal");
    let lib_root = res.package_scopes[&1];
    let client_root = res.package_scopes[&2];
    let resolver = Resolver::new(&res.tree);

    for name in ["boxed_helper", "show_for_boxed", "debug_boxed"] {
        let sym = Symbol::intern(name);
        // Registered in internal's ExportSlot and re-exported in lib_root's ExportSlot.
        let orig_slot = resolver
            .export_slots()
            .slot(internal_scope, sym)
            .unwrap_or_else(|| panic!("missing slot `{name}` in internal"));
        let reexport_slot = resolver
            .export_slots()
            .slot(lib_root, sym)
            .unwrap_or_else(|| panic!("missing re-export slot `{name}` in lib_root"));
        assert_eq!(orig_slot.binding.kind, reexport_slot.binding.kind);
        assert!(matches!(
            orig_slot.binding.kind,
            BindingKind::Definition(def_id, owner) if def_id.pkg == 1 && owner == internal_scope
        ));

        // Resolved identically in downstream client package.
        let client_res = resolver.resolve_name(sym, client_root, DUMMY_SP).unwrap();
        assert_eq!(client_res.kind, orig_slot.binding.kind);
    }

    // Clauses (`T`) and body items (`helper`, `show`) inside named impls are scanned into impl_scope.
    let helper_directive = res
        .tree
        .impls
        .iter()
        .find(|d| d.name == Some(Symbol::intern("boxed_helper")))
        .expect("boxed_helper directive");
    let helper_scope = res
        .tree
        .scope_tree
        .get(helper_directive.impl_scope)
        .unwrap();
    assert!(helper_scope.items.get_local(Symbol::intern("T")).is_some());
    assert!(
        helper_scope
            .items
            .get_direct(Symbol::intern("helper"))
            .is_some()
    );

    // Private `hidden_impl` is blocked across module boundaries.
    let hidden = Symbol::intern("hidden_impl");
    let internal_def = res.tree.scope_tree.get(internal_scope).unwrap().owner_def;
    assert!(matches!(
        resolver.resolve_member(internal_def, hidden, lib_root, DUMMY_SP),
        Err(ResolveError::Inaccessible { .. })
    ));
}
