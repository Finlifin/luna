use ast_lowering::lower_to_hir;
use hir::{
    HirArena, HirId, ItemKind, OwnerId, Package, Symbol,
    hash::{BodyTransparency, hash_item},
    item::ImplementationPhase,
};
use resolve::{Resolver, build_module_tree};
use rustc_span::{FileName, SourceMap, source_map::FilePathMapping};

fn lower_files<'hir>(arena: &'hir HirArena, files: &[(&str, &str)]) -> Package<'hir> {
    let map = SourceMap::new(FilePathMapping::empty());
    let diagnostics = diagnostic::DiagnosticContext::new(&map);
    let mut vfs = vfs::Vfs::new("app", "/app".into());
    let mut file_ids = Vec::new();
    for &(rel_path, content) in files {
        let sf = map.new_source_file(FileName::Custom(format!("app/{rel_path}")), content.into());
        let id = vfs.add_file(rel_path.into(), sf);
        if rel_path == "lib.fl" {
            vfs.selected_root = Some(id);
        }
        file_ids.push(id);
    }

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
    for file_id in file_ids {
        let mut resolver = Resolver::new(&module_tree);
        let ast = vfs.get_ast(file_id).expect("parsed AST");
        let file_scope = module_tree.file_scopes[&file_id];
        lower_to_hir(
            ast,
            file_id,
            arena,
            &map,
            &diagnostics,
            &mut package,
            &mut resolver,
            file_scope,
        );
    }
    assert!(
        !diagnostics.has_errors(),
        "lowering errors: {:?}",
        diagnostics.diagnostics()
    );
    package
}

fn find_owner_by_name(package: &Package<'_>, name: &str) -> OwnerId {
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
fn lowers_named_impls_named_derives_and_public_visibility_flags() {
    let arena = HirArena::new();
    let src = r#"
        pub struct Num {}
        pub trait Show {
            fn show(self) -> Num;
        }
        pub struct Pair where T {
            value: T,
        }
        pub fn public_fn(x: Num) -> Num {
            x
        }
        fn private_fn(x: Num) -> Num {
            x
        }
        pub impl:pair_inherent Pair<T> where T {
            pub fn tag(x: Num) -> Num { x }
        }
        pub impl:show_pair Show for Pair<T> where T {
            fn show(self) -> Num { Num {} }
        }
        comptime impl:ct_show_pair Show for Pair<T> where T {
            fn show(self) -> Num { Num {} }
        }
        pub derive:derive_show_pair Show for Pair<T> where T;
        impl Pair<T> where T {
            fn anon_helper(x: Num) -> Num { x }
        }
        impl Show for Pair<T> where T {
            fn show(self) -> Num { Num {} }
        }
        derive Show for Pair<T> where T;
    "#;

    let package = lower_files(&arena, &[("lib.fl", src)]);

    // `pub` visibility tracking + Stage 5 HIR BodyTransparency classification.
    let pub_fn = find_owner_by_name(&package, "public_fn");
    let priv_fn = find_owner_by_name(&package, "private_fn");
    assert!(package.is_public(pub_fn));
    assert!(!package.is_public(priv_fn));
    assert_eq!(
        hash_item(&package, pub_fn).unwrap().transparency,
        BodyTransparency::Opaque
    );
    assert_eq!(
        hash_item(&package, priv_fn).unwrap().transparency,
        BodyTransparency::Transparent
    );

    // Named inherent impl.
    let named_inherent = find_owner_by_name(&package, "pair_inherent");
    assert_eq!(
        package.impl_name(named_inherent),
        Some(Symbol::intern("pair_inherent"))
    );
    assert!(package.is_public(named_inherent));
    match &package.item(named_inherent).unwrap().kind {
        ItemKind::Impl(impl_def) => {
            assert!(impl_def.trait_ref.is_none());
            assert_eq!(impl_def.phase, ImplementationPhase::Runtime);
            assert_eq!(impl_def.clause_params.len(), 1);
            assert_eq!(impl_def.items.len(), 1);
        }
        other => panic!("expected ItemKind::Impl, got {other:?}"),
    }

    // Named trait impl.
    let named_trait = find_owner_by_name(&package, "show_pair");
    assert_eq!(
        package.impl_name(named_trait),
        Some(Symbol::intern("show_pair"))
    );
    assert!(package.is_public(named_trait));
    match &package.item(named_trait).unwrap().kind {
        ItemKind::Impl(impl_def) => {
            assert!(impl_def.trait_ref.is_some());
            assert_eq!(impl_def.phase, ImplementationPhase::Runtime);
            assert_eq!(impl_def.clause_params.len(), 1);
            assert_eq!(impl_def.items.len(), 1);
        }
        other => panic!("expected ItemKind::Impl, got {other:?}"),
    }

    // Comptime named trait impl (not `pub`).
    let ct_named_trait = find_owner_by_name(&package, "ct_show_pair");
    assert_eq!(
        package.impl_name(ct_named_trait),
        Some(Symbol::intern("ct_show_pair"))
    );
    assert!(!package.is_public(ct_named_trait));
    match &package.item(ct_named_trait).unwrap().kind {
        ItemKind::Impl(impl_def) => {
            assert!(impl_def.trait_ref.is_some());
            assert_eq!(impl_def.phase, ImplementationPhase::Comptime);
        }
        other => panic!("expected ItemKind::Impl, got {other:?}"),
    }

    // Named derive.
    let named_derive = find_owner_by_name(&package, "derive_show_pair");
    assert_eq!(
        package.derive_name(named_derive),
        Some(Symbol::intern("derive_show_pair"))
    );
    assert!(package.is_public(named_derive));
    assert!(matches!(
        package.item(named_derive).unwrap().kind,
        ItemKind::Derive(_)
    ));

    // Anonymous impls and derive have no name recorded in DOD side tables.
    let anon_impls: Vec<OwnerId> = package
        .owners()
        .filter_map(|(owner, _)| {
            let item = package.item(owner)?;
            (matches!(item.kind, ItemKind::Impl(_)) && package.impl_name(owner).is_none())
                .then_some(owner)
        })
        .collect();
    assert_eq!(anon_impls.len(), 2);

    let anon_derives: Vec<OwnerId> = package
        .owners()
        .filter_map(|(owner, _)| {
            let item = package.item(owner)?;
            (matches!(item.kind, ItemKind::Derive(_)) && package.derive_name(owner).is_none())
                .then_some(owner)
        })
        .collect();
    assert_eq!(anon_derives.len(), 1);
}

#[test]
fn populates_hir_module_provenance_for_multifile_and_inline_submodules() {
    let arena = HirArena::new();
    let package = lower_files(
        &arena,
        &[
            (
                "lib.fl",
                r#"
                    pub struct RootTy {}
                    pub trait Show {}
                "#,
            ),
            (
                "vec/mod.fl",
                r#"
                    pub struct VecTy {}
                "#,
            ),
            (
                "vec/iter.fl",
                r#"
                    use .VecTy;
                    use ..RootTy;
                    impl VecTy {
                        fn iter_method() {}
                    }
                    mod deep {
                        use ..VecTy;
                        impl VecTy {
                            fn deep_method() {}
                        }
                    }
                "#,
            ),
            (
                "map/mod.fl",
                r#"
                    use vec.VecTy;
                    impl VecTy {
                        fn sibling_method() {}
                    }
                "#,
            ),
        ],
    );

    let root_ty = find_owner_by_name(&package, "RootTy");
    let vec_ty = find_owner_by_name(&package, "VecTy");
    let iter_method = find_owner_by_name(&package, "iter_method");
    let deep_method = find_owner_by_name(&package, "deep_method");
    let sibling_method = find_owner_by_name(&package, "sibling_method");

    let root_mod = package.owner_module(root_ty);
    let vec_mod = package.owner_module(vec_ty);
    let iter_mod = package.owner_module(iter_method);
    let deep_mod = package.owner_module(deep_method);
    let map_mod = package.owner_module(sibling_method);

    // Every module ID is non-zero and distinct.
    for id in [root_mod, vec_mod, iter_mod, deep_mod, map_mod] {
        assert_ne!(id, 0);
    }
    assert_ne!(root_mod, vec_mod);
    assert_ne!(vec_mod, iter_mod);
    assert_ne!(iter_mod, deep_mod);
    assert_ne!(vec_mod, map_mod);

    // Package root module is marked in `package_root_modules`; submodules are not.
    assert!(package.package_root_modules.contains(&root_mod));
    assert!(!package.package_root_modules.contains(&vec_mod));
    assert!(!package.package_root_modules.contains(&iter_mod));
    assert!(!package.package_root_modules.contains(&deep_mod));
    assert!(!package.package_root_modules.contains(&map_mod));

    // Parent module links form the exact hierarchy.
    assert_eq!(package.module_parents.get(&vec_mod), Some(&root_mod));
    assert_eq!(package.module_parents.get(&iter_mod), Some(&vec_mod));
    assert_eq!(package.module_parents.get(&deep_mod), Some(&iter_mod));
    assert_eq!(package.module_parents.get(&map_mod), Some(&root_mod));

    // Non-root module subtree rules work end-to-end:
    // - `vec/iter.fl` and `vec/iter.fl::deep` ARE in `vec`'s subtree.
    assert!(package.is_same_or_non_root_submodule(iter_method, vec_ty));
    assert!(package.is_same_or_non_root_submodule(deep_method, vec_ty));
    // - Package root `lib.fl` MUST NOT diffuse downward into `vec` or `vec/iter`.
    assert!(!package.is_same_or_non_root_submodule(vec_ty, root_ty));
    assert!(!package.is_same_or_non_root_submodule(iter_method, root_ty));
    // - Sibling `map` is NOT in `vec`'s subtree.
    assert!(!package.is_same_or_non_root_submodule(sibling_method, vec_ty));
}

#[test]
fn populates_pattern_fn_arm_modules_for_open_fn_locality() {
    let arena = HirArena::new();
    let src = r#"
        pub struct Num {}
        pub fn root_step(x: Num) -> Num;
        mod root_sub {
            fn root_step(case _) -> Num { Num {} }
        }
        mod eval {
            pub fn step(x: Num) -> Num;
            mod zero_case {
                fn step(case _) -> Num { Num {} }
            }
        }
    "#;

    let package = lower_files(&arena, &[("lib.fl", src)]);
    assert_eq!(package.pattern_fn_arms.len(), 2);

    let root_base = find_owner_by_name(&package, "root_step");
    let eval_base = find_owner_by_name(&package, "step");
    let root_mod = package.owner_module(root_base);
    let eval_mod = package.owner_module(eval_base);
    assert!(package.package_root_modules.contains(&root_mod));
    assert!(!package.package_root_modules.contains(&eval_mod));

    let mut checked_root = false;
    let mut checked_eval = false;
    for arm in &package.pattern_fn_arms {
        let arm_hir = HirId::make_owner(arm.arm);
        let arm_mod = *package
            .pattern_fn_arm_modules
            .get(&arm_hir)
            .expect("pattern_fn_arm_modules must record every PatternFnArm");
        assert_ne!(arm_mod, 0);
        assert_eq!(arm_mod, package.owner_module(arm.arm));

        let target_owner = package
            .definition_owner(arm.target)
            .expect("arm target owner");
        if target_owner == root_base {
            // Candidate in submodule of package root -> NOT allowed by non-root subtree rule!
            assert!(!package.is_in_non_root_module_subtree(arm_mod, root_mod));
            checked_root = true;
        } else if target_owner == eval_base {
            // Candidate in non-root submodule `eval.zero_case` -> ALLOWED!
            assert!(package.is_in_non_root_module_subtree(arm_mod, eval_mod));
            checked_eval = true;
        }
    }
    assert!(checked_root && checked_eval);
}

#[test]
fn preserves_three_tier_item_and_struct_field_visibility_in_hir() {
    let arena = HirArena::new();
    let src = r#"
        pub struct Data {
            pub open_field: Num,
            private hidden_field: Num,
            pkg_field: Num,
        }
        pub struct Num {}
        pub fn vis_pub() -> Num { Num {} }
        private fn vis_private() -> Num { Num {} }
        fn vis_package() -> Num { Num {} }
    "#;
    let package = lower_files(&arena, &[("lib.fl", src)]);

    let pub_owner = find_owner_by_name(&package, "vis_pub");
    let priv_owner = find_owner_by_name(&package, "vis_private");
    let pkg_owner = find_owner_by_name(&package, "vis_package");

    assert_eq!(package.visibility(pub_owner), hir::Visibility::Public);
    assert_eq!(package.visibility(priv_owner), hir::Visibility::Private);
    assert_eq!(package.visibility(pkg_owner), hir::Visibility::Package);
    assert!(package.is_public(pub_owner) && !package.is_private(pub_owner));
    assert!(package.is_private(priv_owner) && !package.is_public(priv_owner));
    assert!(!package.is_public(pkg_owner) && !package.is_private(pkg_owner));

    // Struct field visibility must be preserved without rejecting field visibility.
    assert!(
        !package
            .pending_semantics
            .iter()
            .any(|(_, msg)| msg.contains("field visibility")),
        "field visibility must not be rejected: {:?}",
        package.pending_semantics
    );
    let data_owner = find_owner_by_name(&package, "Data");
    let ItemKind::Struct(struct_def) = &package.item(data_owner).unwrap().kind else {
        panic!("expected Struct item");
    };
    assert_eq!(struct_def.fields.len(), 3);
    assert_eq!(
        package.field_visibility(struct_def.fields[0].hir_id),
        hir::Visibility::Public
    );
    assert_eq!(
        package.field_visibility(struct_def.fields[1].hir_id),
        hir::Visibility::Private
    );
    assert_eq!(
        package.field_visibility(struct_def.fields[2].hir_id),
        hir::Visibility::Package
    );

    let sexpr = package.to_string();
    assert!(sexpr.contains("(public-owners"), "{sexpr}");
    assert!(sexpr.contains("(private-owners"), "{sexpr}");
    assert!(sexpr.contains("(field-visibilities"), "{sexpr}");

    // Changing field visibility changes the struct's HIR header hash.
    let src_changed = r#"
        pub struct Data {
            private open_field: Num,
            private hidden_field: Num,
            pkg_field: Num,
        }
        pub struct Num {}
        pub fn vis_pub() -> Num { Num {} }
        private fn vis_private() -> Num { Num {} }
        fn vis_package() -> Num { Num {} }
    "#;
    let package2 = lower_files(&arena, &[("lib.fl", src_changed)]);
    let data_owner2 = find_owner_by_name(&package2, "Data");
    assert_ne!(
        hash_item(&package, data_owner).unwrap().header_hash,
        hash_item(&package2, data_owner2).unwrap().header_hash,
        "field visibility change must invalidate HIR struct header hash"
    );
}
