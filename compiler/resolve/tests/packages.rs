use resolve::{BindingKind, DependencyEdge, build_package_set};
use rustc_span::{FileName, SourceMap, source_map::FilePathMapping};
use symbol::Symbol;

fn package(map: &SourceMap, name: &str, source: &str) -> vfs::Vfs {
    let mut vfs = vfs::Vfs::new(name, format!("/{name}").into());
    let file = map.new_source_file(FileName::Custom(format!("{name}/lib.fl")), source.into());
    let root = vfs.add_file("lib.fl".into(), file);
    vfs.selected_root = Some(root);
    vfs
}

fn edge(requester: u32, alias: &str, provider: u32) -> DependencyEdge {
    DependencyEdge {
        requester,
        alias: alias.into(),
        provider,
    }
}

#[test]
fn deferred_member_cache_shares_results_without_leaking_package_access() {
    let map = SourceMap::new(FilePathMapping::empty());
    let diagnostics = diagnostic::DiagnosticContext::new(&map);
    let mut app = package(&map, "app", "fn entry() {}");
    let mut lib = package(
        &map,
        "library",
        "pub struct Holder {pub typealias Public=bool;typealias Hidden=bool;}",
    );
    let result = build_package_set(
        &map,
        &diagnostics,
        &mut [(7, &mut app), (9, &mut lib)],
        &[edge(7, "library", 9)],
    )
    .unwrap();
    assert!(result.tree.errors.is_empty());
    let mut resolver = resolve::resolver::Resolver::new(&result.tree);
    let public = Symbol::intern("Public");
    let hidden = Symbol::intern("Hidden");
    let app_scope = result.package_scopes[&7];
    let lib_scope = result.package_scopes[&9];
    let visible = resolver.accessible_type_members(public, app_scope);
    assert_eq!(visible.len(), 1);
    assert_eq!(visible[0].0.pkg, 9);
    for _ in 0..128 {
        assert!(std::sync::Arc::ptr_eq(
            &visible,
            &resolver.accessible_type_members(public, app_scope)
        ));
    }
    // Both fill orders must preserve the requester's access, including a cached
    // empty result followed by a successful lookup in the defining package.
    for (first, second) in [(app_scope, lib_scope), (lib_scope, app_scope)] {
        let mut resolver = resolve::resolver::Resolver::new(&result.tree);
        let a = resolver.accessible_type_members(hidden, first);
        let b = resolver.accessible_type_members(hidden, second);
        assert_eq!(a.len(), usize::from(first == lib_scope));
        assert_eq!(b.len(), usize::from(second == lib_scope));
        assert!(std::sync::Arc::ptr_eq(
            &a,
            &resolver.accessible_type_members(hidden, first)
        ));
        assert!(std::sync::Arc::ptr_eq(
            &b,
            &resolver.accessible_type_members(hidden, second)
        ));
    }
    assert_eq!(visible.len(), 1, "later lookups changed a shared snapshot");
}

#[test]
fn deferred_member_cache_keeps_private_module_permissions_separate() {
    let map = SourceMap::new(FilePathMapping::empty());
    let diagnostics = diagnostic::DiagnosticContext::new(&map);
    let mut lib = package(
        &map,
        "library",
        "pub mod inside {pub struct Holder {private typealias Hidden=bool;}}pub mod outside {}",
    );
    let result = build_package_set(&map, &diagnostics, &mut [(9, &mut lib)], &[]).unwrap();
    assert!(result.tree.errors.is_empty(), "{:?}", result.tree.errors);
    let module = |name| {
        result
            .tree
            .scope_tree
            .iter()
            .find(|scope| scope.name == Some(Symbol::intern(name)))
            .unwrap()
            .id
    };
    let inside = module("inside");
    let outside = module("outside");
    let name = Symbol::intern("Hidden");
    for scopes in [[inside, outside], [outside, inside]] {
        let mut resolver = resolve::resolver::Resolver::new(&result.tree);
        for scope in scopes.into_iter().chain(scopes) {
            let candidates = resolver.accessible_type_members(name, scope);
            assert_eq!(candidates.len(), usize::from(scope == inside));
        }
    }
}

#[test]
fn explicit_dependency_aliases_preserve_provider_identity_and_file_namespaces() {
    let map = SourceMap::new(FilePathMapping::empty());
    let diagnostics = diagnostic::DiagnosticContext::new(&map);
    let mut app = package(&map, "app", "use dependency.value; fn entry() {value()} ");
    let mut lib = package(&map, "library", "pub fn value() {} ");
    let result = build_package_set(
        &map,
        &diagnostics,
        &mut [(7, &mut app), (9, &mut lib)],
        &[edge(7, "dependency", 9)],
    )
    .unwrap();
    assert!(result.tree.errors.is_empty(), "{:?}", result.tree.errors);
    assert!(!diagnostics.has_errors());
    let app_scope = result
        .tree
        .scope_tree
        .get(result.package_scopes[&7])
        .unwrap();
    let lib_scope = result
        .tree
        .scope_tree
        .get(result.package_scopes[&9])
        .unwrap();
    let imported = app_scope.items.get_local(Symbol::intern("value")).unwrap();
    let original = lib_scope.items.get_local(Symbol::intern("value")).unwrap();
    assert_eq!(imported.kind, original.kind);
    assert!(matches!(imported.kind,BindingKind::Definition(id,_) if id.pkg == 9));
    assert_eq!(result.file_offsets[&7], 0);
    assert_eq!(result.file_offsets[&9], 1);
    assert_eq!(result.tree.file_scopes.len(), 2);
    let dump = result.tree.dump_scope_tree();
    assert!(dump.starts_with("(scope-forest"));
    assert!(dump.contains("\"app\"") && dump.contains("\"library\""));
    assert_eq!(dump, result.tree.dump_scope_tree());
    std::fs::write("/tmp/luna-package-scopes.lisp", &dump).unwrap();
}

#[test]
fn transitive_dependencies_are_not_implicitly_visible() {
    let map = SourceMap::new(FilePathMapping::empty());
    let diagnostics = diagnostic::DiagnosticContext::new(&map);
    let mut app = package(&map, "app", "use hidden.value;");
    let mut mid = package(&map, "middle", "use hidden.value;");
    let mut lib = package(&map, "library", "pub fn value() {} ");
    let result = build_package_set(
        &map,
        &diagnostics,
        &mut [(1, &mut app), (2, &mut mid), (3, &mut lib)],
        &[edge(1, "middle", 2), edge(2, "hidden", 3)],
    )
    .unwrap();
    assert!(!result.tree.errors.is_empty());
    let middle = result
        .tree
        .scope_tree
        .get(result.package_scopes[&2])
        .unwrap();
    assert!(middle.items.get_local(Symbol::intern("value")).is_some());
}

#[test]
fn package_private_declarations_do_not_cross_dependency_boundaries() {
    for visibility in ["", "private "] {
        let map = SourceMap::new(FilePathMapping::empty());
        let diagnostics = diagnostic::DiagnosticContext::new(&map);
        let mut app = package(&map, "app", "use dep.hidden;");
        let mut lib = package(&map, "library", &format!("{visibility}fn hidden() {{}}"));
        let result = build_package_set(
            &map,
            &diagnostics,
            &mut [(1, &mut app), (2, &mut lib)],
            &[edge(1, "dep", 2)],
        )
        .unwrap();
        assert!(!result.tree.errors.is_empty(), "{visibility}");
    }
}

#[test]
fn dependency_reexports_follow_original_public_declaration_identity() {
    let map = SourceMap::new(FilePathMapping::empty());
    let diagnostics = diagnostic::DiagnosticContext::new(&map);
    let mut app = package(&map, "app", "use facade.value;");
    let mut facade = package(&map, "facade", "pub use backend.value;");
    let mut lib = package(&map, "library", "pub fn value() {} ");
    let result = build_package_set(
        &map,
        &diagnostics,
        &mut [(1, &mut app), (2, &mut facade), (3, &mut lib)],
        &[edge(1, "facade", 2), edge(2, "backend", 3)],
    )
    .unwrap();
    assert!(result.tree.errors.is_empty(), "{:?}", result.tree.errors);
    let root = result
        .tree
        .scope_tree
        .get(result.package_scopes[&1])
        .unwrap();
    assert!(
        matches!(root.items.get_local(Symbol::intern("value")).unwrap().kind,BindingKind::Definition(id,_) if id.pkg==3)
    );
}

#[test]
fn malformed_dependency_inputs_are_rejected() {
    let map = SourceMap::new(FilePathMapping::empty());
    let diagnostics = diagnostic::DiagnosticContext::new(&map);
    let mut app = package(&map, "app", "");
    let mut lib = package(&map, "library", "");
    assert!(
        build_package_set(&map, &diagnostics, &mut [(1, &mut app), (1, &mut lib)], &[]).is_err()
    );
    for edges in [
        vec![edge(1, "dep", 99)],
        vec![edge(1, "dep", 1)],
        vec![edge(1, "dep", 2), edge(1, "dep", 2)],
        vec![edge(1, "", 2)],
    ] {
        assert!(
            build_package_set(
                &map,
                &diagnostics,
                &mut [(1, &mut app), (2, &mut lib)],
                &edges
            )
            .is_err()
        );
    }
}

#[test]
fn identical_generic_sources_keep_ast_bindings_in_distinct_files() {
    let map = SourceMap::new(FilePathMapping::empty());
    let diagnostics = diagnostic::DiagnosticContext::new(&map);
    let mut first = package(&map, "first", "fn identity(value:T)->T where T {value}");
    let mut second = package(&map, "second", "fn identity(value:T)->T where T {value}");
    let result = build_package_set(
        &map,
        &diagnostics,
        &mut [(10, &mut first), (20, &mut second)],
        &[],
    )
    .unwrap();
    assert!(result.tree.errors.is_empty());
    let mut references: Vec<_> = result
        .tree
        .scope_tree
        .iter()
        .flat_map(|s| s.items.clauses())
        .filter_map(|c| match c.binding.kind {
            BindingKind::ClauseParam(id, node) => Some((id.pkg, node.file.raw(), node.node)),
            _ => None,
        })
        .collect();
    references.sort();
    assert_eq!(references.len(), 2);
    assert_eq!(references[0].0, 10);
    assert_eq!(references[1].0, 20);
    assert_eq!(references[0].1, 0);
    assert_eq!(references[1].1, 1);
    assert_eq!(references[0].2, references[1].2);
}

#[test]
fn scope_dump_escapes_names_and_contains_clause_bindings() {
    let map = SourceMap::new(FilePathMapping::empty());
    let diagnostics = diagnostic::DiagnosticContext::new(&map);
    let mut input = package(
        &map,
        "quoted\"\\\n\t\0λ",
        "fn identity(value:T)->T where T {value}",
    );
    let result = build_package_set(&map, &diagnostics, &mut [(1, &mut input)], &[]).unwrap();
    assert!(result.tree.errors.is_empty());
    let dump = result.tree.dump_scope_tree();
    assert!(dump.contains("quoted\\\"\\\\\\n\\t\\u0000λ"));
    assert!(dump.contains("(clause (name \"T\") (parameter (definition (package 1)"));
    std::fs::write("/tmp/luna-package-scopes-escaped.lisp", dump).unwrap();
}

#[test]
fn effect_enum_operations_inherit_enclosing_visibility_across_packages() {
    let map = SourceMap::new(FilePathMapping::empty());
    let diagnostics = diagnostic::DiagnosticContext::new(&map);
    let mut provider = package(
        &map,
        "telemetry",
        "pub effect enum Log { event(), enabled() -> bool } effect enum Internal { ping() }",
    );
    let mut consumer = package(&map, "app", "use telemetry.Log; fn ok() { Log.event()#; }");
    let result = build_package_set(
        &map,
        &diagnostics,
        &mut [(7, &mut consumer), (9, &mut provider)],
        &[edge(7, "telemetry", 9)],
    )
    .unwrap();
    assert!(result.tree.errors.is_empty(), "{:?}", result.tree.errors);

    let resolver = resolve::resolver::Resolver::new(&result.tree);
    let app_scope = result.package_scopes[&7];
    let provider_scope = result.package_scopes[&9];
    let pub_op = resolver.resolve_root_path(
        &[
            Symbol::intern("telemetry"),
            Symbol::intern("Log"),
            Symbol::intern("event"),
        ],
        app_scope,
        rustc_span::DUMMY_SP,
    );
    assert!(
        pub_op.is_ok(),
        "pub effect enum operation must be accessible cross-package: {pub_op:?}"
    );

    let hidden_op = resolver.resolve_root_path(
        &[
            Symbol::intern("telemetry"),
            Symbol::intern("Internal"),
            Symbol::intern("ping"),
        ],
        app_scope,
        rustc_span::DUMMY_SP,
    );
    assert!(
        hidden_op.is_err(),
        "package-private effect enum operation must stay inaccessible cross-package"
    );

    let same_pkg_hidden_op = resolver.resolve_root_path(
        &[
            Symbol::intern("telemetry"),
            Symbol::intern("Internal"),
            Symbol::intern("ping"),
        ],
        provider_scope,
        rustc_span::DUMMY_SP,
    );
    assert!(
        same_pkg_hidden_op.is_ok(),
        "package-private effect enum operation must remain accessible within its package: {same_pkg_hidden_op:?}"
    );
}

#[test]
fn super_path_cannot_escape_package_root_in_imports_or_resolver() {
    let map = SourceMap::new(FilePathMapping::empty());
    let diagnostics = diagnostic::DiagnosticContext::new(&map);
    let mut secret = package(&map, "secret", "pub fn leak() -> i32 { 7 }");
    // Attempt to escape `app` package root via `..secret.leak` (PathAnchor::Super(1))
    // without declaring a dependency edge from `app` to `secret`.
    let mut app = package(&map, "app", "use ..secret.leak;\nfn main() -> i32 { 0 }");
    let result = build_package_set(
        &map,
        &diagnostics,
        &mut [(1, &mut app), (2, &mut secret)],
        &[],
    )
    .unwrap();
    assert!(
        result.tree.errors.iter().any(|err| matches!(
            err,
            resolve::error::ResolveError::ModuleNotFound { message, .. }
                if message.contains("escapes package root")
        )),
        "expected super path escaping package root to fail with fatal error, got: {:?}",
        result.tree.errors
    );

    // Direct Resolver::resolve_anchored_path with PathAnchor::Super(1) from package root
    // must also be rejected instead of stepping into ScopeKind::Root.
    let resolver = resolve::resolver::Resolver::new(&result.tree);
    let app_scope = result.package_scopes[&1];
    let direct = resolver.resolve_anchored_path(
        symbol::PathAnchor::Super(1),
        &[Symbol::intern("secret"), Symbol::intern("leak")],
        app_scope,
        rustc_span::DUMMY_SP,
    );
    assert!(
        matches!(
            direct,
            Err(resolve::error::ResolveError::ModuleNotFound { ref message, .. })
                if message.contains("escapes package root")
        ),
        "expected Resolver to block Super(1) escaping package root, got: {direct:?}"
    );
}

#[test]
fn pub_mod_statement_exports_file_and_directory_modules_across_packages() {
    let map = SourceMap::new(FilePathMapping::empty());
    let diagnostics = diagnostic::DiagnosticContext::new(&map);

    let mut lib = vfs::Vfs::new("mylib", "/mylib".into());
    // Add `aa.fl` BEFORE `lib.fl`, and `zz.fl` AFTER `lib.fl` to verify order independence!
    let aa_file = map.new_source_file(
        FileName::Custom("mylib/aa.fl".into()),
        "pub fn from_aa() -> i32 { 1 }".into(),
    );
    lib.add_file("aa.fl".into(), aa_file);

    let root_file = map.new_source_file(
        FileName::Custom("mylib/lib.fl".into()),
        "pub mod aa;\npub mod zz;\npub mod nested;\n".into(),
    );
    let root = lib.add_file("lib.fl".into(), root_file);
    lib.selected_root = Some(root);

    let zz_file = map.new_source_file(
        FileName::Custom("mylib/zz.fl".into()),
        "pub fn from_zz() -> i32 { 2 }".into(),
    );
    lib.add_file("zz.fl".into(), zz_file);

    let nested_mod = map.new_source_file(
        FileName::Custom("mylib/nested/mod.fl".into()),
        "pub mod leaf;\n".into(),
    );
    lib.add_file("nested/mod.fl".into(), nested_mod);

    let leaf_file = map.new_source_file(
        FileName::Custom("mylib/nested/leaf.fl".into()),
        "pub fn from_leaf() -> i32 { 3 }".into(),
    );
    lib.add_file("nested/leaf.fl".into(), leaf_file);

    let hidden_file = map.new_source_file(
        FileName::Custom("mylib/hidden.fl".into()),
        "pub fn secret() -> i32 { 9 }".into(),
    );
    lib.add_file("hidden.fl".into(), hidden_file);

    let mut app_ok = package(
        &map,
        "app_ok",
        "use mylib.aa.from_aa;\nuse mylib.zz.from_zz;\nuse mylib.nested.leaf.from_leaf;\nfn main() {}\n",
    );
    let ok_res = build_package_set(
        &map,
        &diagnostics,
        &mut [(1, &mut app_ok), (2, &mut lib)],
        &[edge(1, "mylib", 2)],
    )
    .unwrap();
    assert!(
        ok_res.tree.errors.is_empty(),
        "expected pub mod file/dir exports to resolve cleanly, got: {:?}",
        ok_res.tree.errors
    );
    let resolver = resolve::resolver::Resolver::new(&ok_res.tree);
    let app_scope = ok_res.package_scopes[&1];
    for name in ["from_aa", "from_zz", "from_leaf"] {
        assert!(
            matches!(
                resolver.resolve_name(Symbol::intern(name), app_scope, rustc_span::DUMMY_SP),
                Ok(b) if matches!(b.kind, BindingKind::Definition(d, _) if d.pkg == 2)
            ),
            "expected `{name}` from package 2 to be imported into app_ok"
        );
    }

    // Undeclared `hidden.fl` remains package-visible and MUST be rejected across packages.
    let mut app_bad = package(&map, "app_bad", "use mylib.hidden.secret;\nfn main() {}\n");
    let bad_res = build_package_set(
        &map,
        &diagnostics,
        &mut [(3, &mut app_bad), (2, &mut lib)],
        &[edge(3, "mylib", 2)],
    )
    .unwrap();
    assert!(
        bad_res
            .tree
            .errors
            .iter()
            .any(|e| matches!(e, resolve::error::ResolveError::Inaccessible { .. })),
        "expected undeclared file module `hidden` to remain inaccessible across packages, got: {:?}",
        bad_res.tree.errors
    );
}

#[test]
fn pub_mod_statement_rejects_missing_or_duplicate_modules() {
    let map = SourceMap::new(FilePathMapping::empty());
    let diagnostics = diagnostic::DiagnosticContext::new(&map);

    let mut missing_pkg = package(&map, "missing_pkg", "pub mod does_not_exist;\n");
    let missing_res =
        build_package_set(&map, &diagnostics, &mut [(1, &mut missing_pkg)], &[]).unwrap();
    assert!(
        missing_res
            .tree
            .errors
            .iter()
            .any(|e| matches!(e, resolve::error::ResolveError::ModuleNotFound { .. })),
        "expected ModuleNotFound for `pub mod does_not_exist;`, got: {:?}",
        missing_res.tree.errors
    );

    let mut dup_pkg = vfs::Vfs::new("dup_pkg", "/dup_pkg".into());
    let root_file = map.new_source_file(
        FileName::Custom("dup_pkg/lib.fl".into()),
        "pub mod sub;\npub mod sub;\n".into(),
    );
    let root = dup_pkg.add_file("lib.fl".into(), root_file);
    dup_pkg.selected_root = Some(root);
    let sub_file = map.new_source_file(
        FileName::Custom("dup_pkg/sub.fl".into()),
        "pub fn f() {}".into(),
    );
    dup_pkg.add_file("sub.fl".into(), sub_file);
    let dup_res = build_package_set(&map, &diagnostics, &mut [(2, &mut dup_pkg)], &[]).unwrap();
    assert!(
        dup_res
            .tree
            .errors
            .iter()
            .any(|e| matches!(e, resolve::error::ResolveError::DuplicateDefinition { .. })),
        "expected DuplicateDefinition for duplicate `pub mod sub;`, got: {:?}",
        dup_res.tree.errors
    );

    let mut inline_conflict = package(
        &map,
        "inline_conflict",
        "mod inner { pub fn f() {} }\npub mod inner;\n",
    );
    let conflict_res =
        build_package_set(&map, &diagnostics, &mut [(3, &mut inline_conflict)], &[]).unwrap();
    assert!(
        conflict_res
            .tree
            .errors
            .iter()
            .any(|e| matches!(e, resolve::error::ResolveError::DuplicateDefinition { .. })),
        "expected DuplicateDefinition when `pub mod inner;` conflicts with inline `mod inner {{}}`, got: {:?}",
        conflict_res.tree.errors
    );
}

#[test]
fn hidden_glob_names_explain_the_denied_boundary_only_after_lookup_fails() {
    use resolve::error::ResolveError;
    use rustc_span::DUMMY_SP;
    let map = SourceMap::new(FilePathMapping::empty());
    let diagnostics = diagnostic::DiagnosticContext::new(&map);
    let mut app = package(&map, "app", "use lib.api.*; use lib.other.*;");
    let mut lib = package(
        &map,
        "provider",
        "
        pub mod api {
            fn internal() {}
            private fn hidden() {}
            pub fn visible() {}
            private use visible as restricted;
            fn shared() {}
        }
        pub mod other { pub fn shared() {} }
    ",
    );
    let result = build_package_set(
        &map,
        &diagnostics,
        &mut [(1, &mut app), (2, &mut lib)],
        &[edge(1, "lib", 2)],
    )
    .unwrap();
    assert!(result.tree.errors.is_empty(), "{:?}", result.tree.errors);
    let resolver = resolve::resolver::Resolver::new(&result.tree);
    let app = result.package_scopes[&1];
    let lookup = |name| resolver.resolve_name(Symbol::intern(name), app, DUMMY_SP);
    let BindingKind::Definition(api, _) = resolver
        .resolve_name(Symbol::intern("api"), result.package_scopes[&2], DUMMY_SP)
        .unwrap()
        .kind
    else {
        panic!()
    };
    for (name, boundary) in [
        ("internal", "package-private to package `provider`"),
        ("hidden", "private to its declaring module"),
        ("restricted", "private to its declaring module"),
    ] {
        for err in [
            lookup(name).unwrap_err(),
            resolver
                .resolve_member(api, Symbol::intern(name), app, DUMMY_SP)
                .unwrap_err(),
        ] {
            assert!(
                matches!(err, ResolveError::Inaccessible { help: Some(_), .. }),
                "{err:?}"
            );
            let message = err.message();
            assert!(
                message.contains(name)
                    && message.contains("provider.api")
                    && message.contains(boundary),
                "{message}"
            );
        }
    }
    assert!(lookup("shared").is_ok());
    assert!(lookup("visible").is_ok());
    assert!(matches!(
        lookup("absent"),
        Err(ResolveError::UnresolvedIdentifier { .. })
    ));
}
