use elaboration::program::{Protocols, elaborate_packages, elaborate_packages_with_protocols};
use elaboration::ptc::{Budget, Context, Formula, Outcome};
use hir::{
    common::{Arg, BindingMode, DefId, FnParam, TyParam, TyParamKind},
    decl::LetDecl,
    item::{
        EnumDef, FieldDef, FnModifiers, ImplDef, ImplementationPhase, StructDef, TraitDef, Variant,
        VariantKind,
    },
    pattern::{Pattern, PatternKind},
    *,
};
use nir::{
    CompatibilityDomain, DeclarationId, DeclarationParameter, MatchDomain, MatchPattern, Primitive,
    SlotSelector, Sort, Term, TypeQualifier, Universe, program as n,
};
use rustc_span::DUMMY_SP;
use std::collections::BTreeMap;
use std::sync::Arc;

const PKG: u64 = 73;

fn ident(name: &str) -> Ident {
    Ident::new(Symbol::intern(name), DUMMY_SP)
}

fn id(owner: OwnerId, local: u32) -> HirId {
    HirId::new(owner, ItemLocalId::new(local))
}

fn def_id(owner: OwnerId) -> DefId {
    DefId {
        pkg: 0,
        index: owner.def_id.raw(),
    }
}

fn expr<'a>(arena: &'a HirArena, owner: OwnerId, local: u32, kind: ExprKind<'a>) -> &'a Expr<'a> {
    arena.alloc_expr(Expr {
        hir_id: id(owner, local),
        kind,
        span: DUMMY_SP,
    })
}

fn alloc_owner<'a>(
    package: &mut Package<'a>,
    arena: &'a HirArena,
    name: &str,
    kind: ItemKind<'a>,
) -> OwnerId {
    let owner = package.alloc_owner_id();
    let item = arena.alloc_item(Item {
        owner_id: owner,
        ident: ident(name),
        kind,
        span: DUMMY_SP,
    });
    package.bind_definition(def_id(owner), owner);
    package.insert_owner(
        owner,
        OwnerInfo {
            node: OwnerNode::Item(item),
            nodes: OwnerNodes::new(),
        },
    );
    owner
}

fn reserve_owner(package: &mut Package<'_>) -> OwnerId {
    let owner = package.alloc_owner_id();
    package.bind_definition(def_id(owner), owner);
    owner
}

fn finish_owner<'a>(
    package: &mut Package<'a>,
    arena: &'a HirArena,
    owner: OwnerId,
    name: &str,
    kind: ItemKind<'a>,
) {
    let item = arena.alloc_item(Item {
        owner_id: owner,
        ident: ident(name),
        kind,
        span: DUMMY_SP,
    });
    package.insert_owner(
        owner,
        OwnerInfo {
            node: OwnerNode::Item(item),
            nodes: OwnerNodes::new(),
        },
    );
}

fn fn_sig<'a>(
    params: &'a [FnParam<'a>],
    return_ty: &'a Expr<'a>,
    modifiers: FnModifiers,
) -> FnSig<'a> {
    FnSig {
        params,
        return_ty: Some(return_ty),
        return_bind: None,
        return_binding: None,
        modifiers,
        clause_params: &[],
        clause_constraints: &[],
        span: DUMMY_SP,
    }
}

fn body_params<'a>(
    arena: &'a HirArena,
    params: &'a [FnParam<'a>],
) -> &'a [hir::body::BodyParam<'a>] {
    arena.alloc_param_slice(params.iter().map(hir::body::BodyParam::from_fn_param))
}

fn self_param<'a>(arena: &'a HirArena, owner: OwnerId, local: u32) -> &'a [FnParam<'a>] {
    arena.alloc_fn_param_slice(vec![FnParam {
        template_annotation: None,
        hir_id: id(owner, local),
        name: ident("self"),
        index: 0,
        ty: TyParam::new(
            id(owner, local),
            TyParamKind::Itself { is_ref: false },
            DUMMY_SP,
        ),
        span: DUMMY_SP,
    }])
}

fn resolved_def<'a>(
    arena: &'a HirArena,
    owner: OwnerId,
    local: u32,
    name: &str,
    target: OwnerId,
) -> &'a Expr<'a> {
    expr(
        arena,
        owner,
        local,
        ExprKind::ResolvedDef {
            name: Symbol::intern(name),
            has_clause_param: false,
            def_id: def_id(target),
        },
    )
}

/// Test 1: Comptime-fn-local `struct Pair` + inherent `impl Pair` + trait `impl Tag for Pair`
/// instantiated twice (`PairOf(u32)` and `PairOf(bool)`), verifying distinct nominal IDs,
/// inherent method dispatch, trait method dispatch, and zero coherence conflict.
#[test]
fn comptime_local_struct_inherent_impl_and_trait_impl_publish_and_dispatch() {
    let arena = HirArena::new();
    let mut package = Package::new();

    // trait Tag { fn tag(self) -> u32; }
    let tag_trait = reserve_owner(&mut package);
    let tag_method = reserve_owner(&mut package);
    finish_owner(
        &mut package,
        &arena,
        tag_method,
        "tag",
        ItemKind::FnDeclaration(fn_sig(
            self_param(&arena, tag_method, 1),
            expr(
                &arena,
                tag_method,
                2,
                ExprKind::Builtin(Symbol::intern("u32")),
            ),
            FnModifiers::default(),
        )),
    );
    finish_owner(
        &mut package,
        &arena,
        tag_trait,
        "Tag",
        ItemKind::Trait(TraitDef {
            comptime_only: false,
            super_traits: None,
            clause_params: &[],
            clause_constraints: &[],
            items: vec![tag_method],
        }),
    );

    // comptime fn PairOf(T: Type) -> Type {
    //     struct Pair { first: T, second: T }
    //     impl Pair { fn get_first(self) -> T { self.first } }
    //     impl Tag for Pair { fn tag(self) -> u32 { 7 } }
    //     Pair
    // }
    let pair_of = reserve_owner(&mut package);
    let t_param_id = id(pair_of, 1);

    // Local struct Pair
    let pair_struct = reserve_owner(&mut package);
    package.lexical_parents.insert(pair_struct, pair_of);
    let pair_fields = arena.alloc_field_def_slice(vec![
        FieldDef {
            hir_id: id(pair_struct, 1),
            ident: ident("first"),
            ty: expr(
                &arena,
                pair_struct,
                2,
                ExprKind::ResolvedFnParam(Symbol::intern("T"), t_param_id),
            ),
            default: None,
            span: DUMMY_SP,
        },
        FieldDef {
            hir_id: id(pair_struct, 3),
            ident: ident("second"),
            ty: expr(
                &arena,
                pair_struct,
                4,
                ExprKind::ResolvedFnParam(Symbol::intern("T"), t_param_id),
            ),
            default: None,
            span: DUMMY_SP,
        },
    ]);
    finish_owner(
        &mut package,
        &arena,
        pair_struct,
        "Pair",
        ItemKind::Struct(StructDef {
            fields: pair_fields,
            clause_params: &[],
            clause_constraints: &[],
            nested_items: vec![],
        }),
    );

    // Local inherent `impl Pair { fn get_first(self) -> T { self.first } }`
    let pair_inh_impl = reserve_owner(&mut package);
    package.lexical_parents.insert(pair_inh_impl, pair_of);
    let get_first = reserve_owner(&mut package);
    let gf_body_val = expr(
        &arena,
        get_first,
        3,
        ExprKind::Projection(
            expr(
                &arena,
                get_first,
                4,
                ExprKind::ResolvedFnParam(Symbol::intern("self"), id(get_first, 1)),
            ),
            ident("first"),
        ),
    );
    let gf_body = BodyId::new(id(get_first, 3));
    let gf_params = self_param(&arena, get_first, 1);
    package.insert_body(
        gf_body,
        Body {
            params: body_params(&arena, gf_params),
            value: gf_body_val,
        },
    );
    finish_owner(
        &mut package,
        &arena,
        get_first,
        "get_first",
        ItemKind::Fn(
            fn_sig(
                gf_params,
                expr(
                    &arena,
                    get_first,
                    2,
                    ExprKind::ResolvedFnParam(Symbol::intern("T"), t_param_id),
                ),
                FnModifiers::default(),
            ),
            gf_body,
        ),
    );
    finish_owner(
        &mut package,
        &arena,
        pair_inh_impl,
        "Pair_impl",
        ItemKind::Impl(ImplDef {
            generation_trait: None,
            phase: ImplementationPhase::Runtime,
            self_ty: resolved_def(&arena, pair_inh_impl, 1, "Pair", pair_struct),
            trait_ref: None,
            clause_params: &[],
            clause_constraints: &[],
            items: vec![get_first],
        }),
    );

    // Local trait `impl Tag for Pair { fn tag(self) -> u32 { 7 } }`
    let pair_trait_impl = reserve_owner(&mut package);
    package.lexical_parents.insert(pair_trait_impl, pair_of);
    let impl_tag_fn = reserve_owner(&mut package);
    let tag_body_val = expr(
        &arena,
        impl_tag_fn,
        3,
        ExprKind::Lit(Lit {
            kind: LitKind::Integer("7".into()),
            span: DUMMY_SP,
        }),
    );
    let tag_body = BodyId::new(id(impl_tag_fn, 3));
    let tag_params = self_param(&arena, impl_tag_fn, 1);
    package.insert_body(
        tag_body,
        Body {
            params: body_params(&arena, tag_params),
            value: tag_body_val,
        },
    );
    finish_owner(
        &mut package,
        &arena,
        impl_tag_fn,
        "tag",
        ItemKind::Fn(
            fn_sig(
                tag_params,
                expr(
                    &arena,
                    impl_tag_fn,
                    2,
                    ExprKind::Builtin(Symbol::intern("u32")),
                ),
                FnModifiers::default(),
            ),
            tag_body,
        ),
    );
    finish_owner(
        &mut package,
        &arena,
        pair_trait_impl,
        "Tag_for_Pair",
        ItemKind::Impl(ImplDef {
            generation_trait: None,
            phase: ImplementationPhase::Runtime,
            self_ty: resolved_def(&arena, pair_trait_impl, 1, "Pair", pair_struct),
            trait_ref: Some(resolved_def(&arena, pair_trait_impl, 2, "Tag", tag_trait)),
            clause_params: &[],
            clause_constraints: &[],
            items: vec![impl_tag_fn],
        }),
    );

    // Finish PairOf body: { struct Pair; impl Pair; impl Tag for Pair; Pair }
    let stmts = arena.alloc_expr_slice(vec![
        Expr {
            hir_id: id(pair_of, 10),
            kind: ExprKind::Item(pair_struct),
            span: DUMMY_SP,
        },
        Expr {
            hir_id: id(pair_of, 11),
            kind: ExprKind::Item(pair_inh_impl),
            span: DUMMY_SP,
        },
        Expr {
            hir_id: id(pair_of, 12),
            kind: ExprKind::Item(pair_trait_impl),
            span: DUMMY_SP,
        },
    ]);
    let block = arena.alloc_block(Block {
        hir_id: id(pair_of, 13),
        stmts,
        expr: Some(resolved_def(&arena, pair_of, 14, "Pair", pair_struct)),
        span: DUMMY_SP,
    });
    let pair_of_body_val = expr(&arena, pair_of, 15, ExprKind::Block(block));
    let pair_of_body = BodyId::new(id(pair_of, 15));
    let pair_of_params = arena.alloc_fn_param_slice(vec![FnParam {
        template_annotation: None,
        hir_id: t_param_id,
        name: ident("T"),
        index: 0,
        ty: TyParam::new(
            t_param_id,
            TyParamKind::Positional(expr(&arena, pair_of, 2, ExprKind::TyType)),
            DUMMY_SP,
        ),
        span: DUMMY_SP,
    }]);
    package.insert_body(
        pair_of_body,
        Body {
            params: body_params(&arena, pair_of_params),
            value: pair_of_body_val,
        },
    );
    finish_owner(
        &mut package,
        &arena,
        pair_of,
        "PairOf",
        ItemKind::Fn(
            fn_sig(
                pair_of_params,
                expr(&arena, pair_of, 3, ExprKind::TyType),
                FnModifiers {
                    is_comptime: true,
                    ..Default::default()
                },
            ),
            pair_of_body,
        ),
    );

    // typealias U32Pair = PairOf(u32);
    let u32_pair = reserve_owner(&mut package);
    let u32_call = expr(
        &arena,
        u32_pair,
        1,
        ExprKind::Application(
            resolved_def(&arena, u32_pair, 2, "PairOf", pair_of),
            arena.alloc_arg_slice(vec![Arg::Positional(expr(
                &arena,
                u32_pair,
                3,
                ExprKind::Builtin(Symbol::intern("u32")),
            ))]),
        ),
    );
    finish_owner(
        &mut package,
        &arena,
        u32_pair,
        "U32Pair",
        ItemKind::TypeAlias(u32_call, &[], &[]),
    );

    // typealias BoolPair = PairOf(bool);
    let bool_pair = reserve_owner(&mut package);
    let bool_call = expr(
        &arena,
        bool_pair,
        1,
        ExprKind::Application(
            resolved_def(&arena, bool_pair, 2, "PairOf", pair_of),
            arena.alloc_arg_slice(vec![Arg::Positional(expr(
                &arena,
                bool_pair,
                3,
                ExprKind::Builtin(Symbol::intern("bool")),
            ))]),
        ),
    );
    finish_owner(
        &mut package,
        &arena,
        bool_pair,
        "BoolPair",
        ItemKind::TypeAlias(bool_call, &[], &[]),
    );

    // fn use_u32_pair(p: U32Pair) -> u32 { p.get_first() }
    let use_inherent = reserve_owner(&mut package);
    let ui_call = expr(
        &arena,
        use_inherent,
        3,
        ExprKind::Application(
            expr(
                &arena,
                use_inherent,
                4,
                ExprKind::Projection(
                    expr(
                        &arena,
                        use_inherent,
                        5,
                        ExprKind::ResolvedFnParam(Symbol::intern("p"), id(use_inherent, 1)),
                    ),
                    ident("get_first"),
                ),
            ),
            &[],
        ),
    );
    let ui_body = BodyId::new(id(use_inherent, 3));
    let ui_params = arena.alloc_fn_param_slice(vec![FnParam {
        template_annotation: None,
        hir_id: id(use_inherent, 1),
        name: ident("p"),
        index: 0,
        ty: TyParam::new(
            id(use_inherent, 1),
            TyParamKind::Positional(resolved_def(&arena, use_inherent, 2, "U32Pair", u32_pair)),
            DUMMY_SP,
        ),
        span: DUMMY_SP,
    }]);
    package.insert_body(
        ui_body,
        Body {
            params: body_params(&arena, ui_params),
            value: ui_call,
        },
    );
    finish_owner(
        &mut package,
        &arena,
        use_inherent,
        "use_u32_pair",
        ItemKind::Fn(
            fn_sig(
                ui_params,
                expr(
                    &arena,
                    use_inherent,
                    6,
                    ExprKind::Builtin(Symbol::intern("u32")),
                ),
                FnModifiers::default(),
            ),
            ui_body,
        ),
    );

    // fn use_trait(p: U32Pair) -> u32 { p.as(Tag).tag() }
    let use_trait = reserve_owner(&mut package);
    let ut_call = expr(
        &arena,
        use_trait,
        3,
        ExprKind::Application(
            expr(
                &arena,
                use_trait,
                4,
                ExprKind::Projection(
                    expr(
                        &arena,
                        use_trait,
                        5,
                        ExprKind::Cast(
                            expr(
                                &arena,
                                use_trait,
                                6,
                                ExprKind::ResolvedFnParam(Symbol::intern("p"), id(use_trait, 1)),
                            ),
                            resolved_def(&arena, use_trait, 7, "Tag", tag_trait),
                        ),
                    ),
                    ident("tag"),
                ),
            ),
            &[],
        ),
    );
    let ut_body = BodyId::new(id(use_trait, 3));
    let ut_params = arena.alloc_fn_param_slice(vec![FnParam {
        template_annotation: None,
        hir_id: id(use_trait, 1),
        name: ident("p"),
        index: 0,
        ty: TyParam::new(
            id(use_trait, 1),
            TyParamKind::Positional(resolved_def(&arena, use_trait, 2, "U32Pair", u32_pair)),
            DUMMY_SP,
        ),
        span: DUMMY_SP,
    }]);
    package.insert_body(
        ut_body,
        Body {
            params: body_params(&arena, ut_params),
            value: ut_call,
        },
    );
    finish_owner(
        &mut package,
        &arena,
        use_trait,
        "use_trait",
        ItemKind::Fn(
            fn_sig(
                ut_params,
                expr(
                    &arena,
                    use_trait,
                    8,
                    ExprKind::Builtin(Symbol::intern("u32")),
                ),
                FnModifiers::default(),
            ),
            ut_body,
        ),
    );

    // fn use_bool_pair(p: BoolPair) -> bool { p.get_first() }
    let use_bool = reserve_owner(&mut package);
    let ub_call = expr(
        &arena,
        use_bool,
        3,
        ExprKind::Application(
            expr(
                &arena,
                use_bool,
                4,
                ExprKind::Projection(
                    expr(
                        &arena,
                        use_bool,
                        5,
                        ExprKind::ResolvedFnParam(Symbol::intern("p"), id(use_bool, 1)),
                    ),
                    ident("get_first"),
                ),
            ),
            &[],
        ),
    );
    let ub_body = BodyId::new(id(use_bool, 3));
    let ub_params = arena.alloc_fn_param_slice(vec![FnParam {
        template_annotation: None,
        hir_id: id(use_bool, 1),
        name: ident("p"),
        index: 0,
        ty: TyParam::new(
            id(use_bool, 1),
            TyParamKind::Positional(resolved_def(&arena, use_bool, 2, "BoolPair", bool_pair)),
            DUMMY_SP,
        ),
        span: DUMMY_SP,
    }]);
    package.insert_body(
        ub_body,
        Body {
            params: body_params(&arena, ub_params),
            value: ub_call,
        },
    );
    finish_owner(
        &mut package,
        &arena,
        use_bool,
        "use_bool_pair",
        ItemKind::Fn(
            fn_sig(
                ub_params,
                expr(
                    &arena,
                    use_bool,
                    6,
                    ExprKind::Builtin(Symbol::intern("bool")),
                ),
                FnModifiers::default(),
            ),
            ub_body,
        ),
    );

    let identities = BTreeMap::from([(0, PKG)]);
    let nir = elaborate_packages(&package, &identities)
        .expect("PairOf(u32) and PairOf(bool) with local struct + inherent impl + trait impl must elaborate");

    // Two distinct generated structs: Pair(u32) and Pair(bool)
    assert_eq!(nir.structs.len(), 2, "expected 2 generated Pair structs");
    assert_ne!(nir.structs[0].declaration, nir.structs[1].declaration);
    // Four generated implementations: 2 inherent impls + 2 Tag impls
    assert_eq!(
        nir.implementations.len(),
        4,
        "expected 2 inherent + 2 trait impls, got {}",
        nir.implementations.len()
    );
    let inherent_impls = nir
        .implementations
        .iter()
        .filter(|i| i.interface.is_none())
        .count();
    let trait_impls = nir
        .implementations
        .iter()
        .filter(|i| i.interface.is_some())
        .count();
    assert_eq!(inherent_impls, 2);
    assert_eq!(trait_impls, 2);
    // All 4 monomorphized methods exist in nir.functions
    let get_first_fns: Vec<_> = nir
        .functions
        .iter()
        .filter(|f| f.name == "get_first")
        .collect();
    assert_eq!(get_first_fns.len(), 2);
    assert_ne!(get_first_fns[0].declaration, get_first_fns[1].declaration);
    let tag_fns: Vec<_> = nir.functions.iter().filter(|f| f.name == "tag").collect();
    assert_eq!(tag_fns.len(), 2);
    assert_ne!(tag_fns[0].declaration, tag_fns[1].declaration);
}

/// Test 2a: `build_struct` (`StructBuilder`) `Storage` + local `impl Storage` with concrete
/// captures (`T`) + runtime method dispatch.
#[test]
fn struct_builder_storage_with_local_impl_and_captures_elaborates() {
    let arena = HirArena::new();
    let mut package = Package::new();

    // Declare minimal `pure comptime fn List where T -> Type` normal-form head for meta_list protocol.
    let list_nf = reserve_owner(&mut package);
    let list_body_val = expr(
        &arena,
        list_nf,
        3,
        ExprKind::Builtin(Symbol::intern("bool")),
    );
    let list_body = BodyId::new(id(list_nf, 3));
    package.insert_body(
        list_body,
        Body {
            params: &[],
            value: list_body_val,
        },
    );
    let list_clause_def = DefId {
        pkg: 0,
        index: 9001,
    };
    let list_clauses = arena.alloc_clause_param_slice(vec![hir::clause::ClauseParam {
        hir_id: id(list_nf, 1),
        name: ident("T"),
        kind: hir::clause::ClauseParamKind::Type(ident("T")),
        definition: Some(list_clause_def),
        span: DUMMY_SP,
    }]);
    finish_owner(
        &mut package,
        &arena,
        list_nf,
        "List",
        ItemKind::Fn(
            FnSig {
                params: &[],
                return_ty: Some(expr(&arena, list_nf, 4, ExprKind::TyType)),
                return_bind: None,
                return_binding: None,
                modifiers: FnModifiers {
                    is_pure: true,
                    is_comptime: true,
                    is_normal_form_head: true,
                    ..Default::default()
                },
                clause_params: list_clauses,
                clause_constraints: &[],
                span: DUMMY_SP,
            },
            list_body,
        ),
    );
    let list_decl = DeclarationId {
        package: PKG,
        local: list_nf.def_id.raw(),
    };

    // comptime fn BuiltBox(T: Type) -> Type {
    //     let Storage = .build_struct'builtin(.Storage, [.value], [T]);
    //     impl Storage {
    //         fn read(self) -> T { self.value }
    //     }
    //     Storage
    // }
    let built_box = reserve_owner(&mut package);
    let t_param = id(built_box, 1);
    let storage_local = id(built_box, 20);

    let storage_impl = reserve_owner(&mut package);
    package.lexical_parents.insert(storage_impl, built_box);
    let read_fn = reserve_owner(&mut package);
    let read_body_val = expr(
        &arena,
        read_fn,
        3,
        ExprKind::Projection(
            expr(
                &arena,
                read_fn,
                4,
                ExprKind::ResolvedFnParam(Symbol::intern("self"), id(read_fn, 1)),
            ),
            ident("value"),
        ),
    );
    let read_body = BodyId::new(id(read_fn, 3));
    let read_params = self_param(&arena, read_fn, 1);
    package.insert_body(
        read_body,
        Body {
            params: body_params(&arena, read_params),
            value: read_body_val,
        },
    );
    finish_owner(
        &mut package,
        &arena,
        read_fn,
        "read",
        ItemKind::Fn(
            fn_sig(
                read_params,
                expr(
                    &arena,
                    read_fn,
                    2,
                    ExprKind::ResolvedFnParam(Symbol::intern("T"), t_param),
                ),
                FnModifiers::default(),
            ),
            read_body,
        ),
    );
    finish_owner(
        &mut package,
        &arena,
        storage_impl,
        "Storage_impl",
        ItemKind::Impl(ImplDef {
            generation_trait: None,
            phase: ImplementationPhase::Runtime,
            self_ty: expr(
                &arena,
                storage_impl,
                1,
                ExprKind::ResolvedLocal(Symbol::intern("Storage"), storage_local),
            ),
            trait_ref: None,
            clause_params: &[],
            clause_constraints: &[],
            items: vec![read_fn],
        }),
    );

    let build_call = expr(
        &arena,
        built_box,
        10,
        ExprKind::Application(
            expr(
                &arena,
                built_box,
                11,
                ExprKind::Builtin(Symbol::intern("build_struct")),
            ),
            arena.alloc_arg_slice(vec![
                Arg::Positional(expr(
                    &arena,
                    built_box,
                    12,
                    ExprKind::Lit(Lit {
                        kind: LitKind::Symbol(Symbol::intern("Storage")),
                        span: DUMMY_SP,
                    }),
                )),
                Arg::Positional(expr(
                    &arena,
                    built_box,
                    13,
                    ExprKind::List(arena.alloc_expr_slice(vec![Expr {
                        hir_id: id(built_box, 14),
                        kind: ExprKind::Lit(Lit {
                            kind: LitKind::Symbol(Symbol::intern("value")),
                            span: DUMMY_SP,
                        }),
                        span: DUMMY_SP,
                    }])),
                )),
                Arg::Positional(expr(
                    &arena,
                    built_box,
                    15,
                    ExprKind::List(arena.alloc_expr_slice(vec![Expr {
                        hir_id: id(built_box, 16),
                        kind: ExprKind::ResolvedFnParam(Symbol::intern("T"), t_param),
                        span: DUMMY_SP,
                    }])),
                )),
            ]),
        ),
    );
    let let_storage = arena.alloc_let_decl(LetDecl {
        hir_id: id(built_box, 19),
        pattern: Pattern {
            hir_id: storage_local,
            kind: PatternKind::Binding(BindingMode::ByValue, ident("Storage"), None),
            span: DUMMY_SP,
        },
        ty: None,
        init: Some(build_call),
        guard: None,
        otherwise: None,
        mutable: false,
        comptime: false,
        span: DUMMY_SP,
    });
    let stmts = arena.alloc_expr_slice(vec![
        Expr {
            hir_id: id(built_box, 21),
            kind: ExprKind::Let(let_storage),
            span: DUMMY_SP,
        },
        Expr {
            hir_id: id(built_box, 22),
            kind: ExprKind::Item(storage_impl),
            span: DUMMY_SP,
        },
    ]);
    let bb_block = arena.alloc_block(Block {
        hir_id: id(built_box, 23),
        stmts,
        expr: Some(expr(
            &arena,
            built_box,
            24,
            ExprKind::ResolvedLocal(Symbol::intern("Storage"), storage_local),
        )),
        span: DUMMY_SP,
    });
    let bb_body_val = expr(&arena, built_box, 25, ExprKind::Block(bb_block));
    let bb_body = BodyId::new(id(built_box, 25));
    let bb_params = arena.alloc_fn_param_slice(vec![FnParam {
        template_annotation: None,
        hir_id: t_param,
        name: ident("T"),
        index: 0,
        ty: TyParam::new(
            t_param,
            TyParamKind::Positional(expr(&arena, built_box, 2, ExprKind::TyType)),
            DUMMY_SP,
        ),
        span: DUMMY_SP,
    }]);
    package.insert_body(
        bb_body,
        Body {
            params: body_params(&arena, bb_params),
            value: bb_body_val,
        },
    );
    finish_owner(
        &mut package,
        &arena,
        built_box,
        "BuiltBox",
        ItemKind::Fn(
            fn_sig(
                bb_params,
                expr(&arena, built_box, 3, ExprKind::TyType),
                FnModifiers {
                    is_comptime: true,
                    ..Default::default()
                },
            ),
            bb_body,
        ),
    );

    // typealias U32Storage = BuiltBox(u32);
    let u32_storage = reserve_owner(&mut package);
    let call_bb = expr(
        &arena,
        u32_storage,
        1,
        ExprKind::Application(
            resolved_def(&arena, u32_storage, 2, "BuiltBox", built_box),
            arena.alloc_arg_slice(vec![Arg::Positional(expr(
                &arena,
                u32_storage,
                3,
                ExprKind::Builtin(Symbol::intern("u32")),
            ))]),
        ),
    );
    finish_owner(
        &mut package,
        &arena,
        u32_storage,
        "U32Storage",
        ItemKind::TypeAlias(call_bb, &[], &[]),
    );

    // fn read_storage(s: U32Storage) -> u32 { s.read() }
    let consumer = reserve_owner(&mut package);
    let call_read = expr(
        &arena,
        consumer,
        3,
        ExprKind::Application(
            expr(
                &arena,
                consumer,
                4,
                ExprKind::Projection(
                    expr(
                        &arena,
                        consumer,
                        5,
                        ExprKind::ResolvedFnParam(Symbol::intern("s"), id(consumer, 1)),
                    ),
                    ident("read"),
                ),
            ),
            &[],
        ),
    );
    let consumer_body = BodyId::new(id(consumer, 3));
    let consumer_params = arena.alloc_fn_param_slice(vec![FnParam {
        template_annotation: None,
        hir_id: id(consumer, 1),
        name: ident("s"),
        index: 0,
        ty: TyParam::new(
            id(consumer, 1),
            TyParamKind::Positional(resolved_def(&arena, consumer, 2, "U32Storage", u32_storage)),
            DUMMY_SP,
        ),
        span: DUMMY_SP,
    }]);
    package.insert_body(
        consumer_body,
        Body {
            params: body_params(&arena, consumer_params),
            value: call_read,
        },
    );
    finish_owner(
        &mut package,
        &arena,
        consumer,
        "read_storage",
        ItemKind::Fn(
            fn_sig(
                consumer_params,
                expr(
                    &arena,
                    consumer,
                    6,
                    ExprKind::Builtin(Symbol::intern("u32")),
                ),
                FnModifiers::default(),
            ),
            consumer_body,
        ),
    );

    let protocols = Protocols {
        meta_list: Some(list_decl),
        ..Default::default()
    };
    let identities = BTreeMap::from([(0, PKG)]);
    let nir = elaborate_packages_with_protocols(&package, &identities, &protocols)
        .expect("build_struct Storage + local impl Storage must elaborate cleanly");
    assert_eq!(nir.structs.len(), 1);
    assert_eq!(nir.structs[0].name, "Storage");
    assert_eq!(nir.implementations.len(), 1);
    assert!(nir.functions.iter().any(|f| f.name == "read"));
}

/// Test 2b: Orphan inherent impl on primitive `u32` inside a `comptime fn` MUST be rejected!
#[test]
fn comptime_local_orphan_inherent_impl_is_rejected() {
    let arena = HirArena::new();
    let mut package = Package::new();

    let bad_factory = reserve_owner(&mut package);
    let orphan_impl = reserve_owner(&mut package);
    package.lexical_parents.insert(orphan_impl, bad_factory);
    let bad_method = reserve_owner(&mut package);
    let bm_val = expr(
        &arena,
        bad_method,
        3,
        ExprKind::ResolvedFnParam(Symbol::intern("self"), id(bad_method, 1)),
    );
    let bm_body = BodyId::new(id(bad_method, 3));
    let bm_params = self_param(&arena, bad_method, 1);
    package.insert_body(
        bm_body,
        Body {
            params: body_params(&arena, bm_params),
            value: bm_val,
        },
    );
    finish_owner(
        &mut package,
        &arena,
        bad_method,
        "bad",
        ItemKind::Fn(
            fn_sig(
                bm_params,
                expr(
                    &arena,
                    bad_method,
                    2,
                    ExprKind::Builtin(Symbol::intern("u32")),
                ),
                FnModifiers::default(),
            ),
            bm_body,
        ),
    );
    finish_owner(
        &mut package,
        &arena,
        orphan_impl,
        "orphan_u32",
        ItemKind::Impl(ImplDef {
            generation_trait: None,
            phase: ImplementationPhase::Runtime,
            self_ty: expr(
                &arena,
                orphan_impl,
                1,
                ExprKind::Builtin(Symbol::intern("u32")),
            ),
            trait_ref: None,
            clause_params: &[],
            clause_constraints: &[],
            items: vec![bad_method],
        }),
    );

    let stmts = arena.alloc_expr_slice(vec![Expr {
        hir_id: id(bad_factory, 10),
        kind: ExprKind::Item(orphan_impl),
        span: DUMMY_SP,
    }]);
    let block = arena.alloc_block(Block {
        hir_id: id(bad_factory, 11),
        stmts,
        expr: Some(expr(
            &arena,
            bad_factory,
            12,
            ExprKind::Builtin(Symbol::intern("u32")),
        )),
        span: DUMMY_SP,
    });
    let bf_val = expr(&arena, bad_factory, 13, ExprKind::Block(block));
    let bf_body = BodyId::new(id(bad_factory, 13));
    package.insert_body(
        bf_body,
        Body {
            params: &[],
            value: bf_val,
        },
    );
    finish_owner(
        &mut package,
        &arena,
        bad_factory,
        "BadOrphan",
        ItemKind::Fn(
            fn_sig(
                &[],
                expr(&arena, bad_factory, 2, ExprKind::TyType),
                FnModifiers {
                    is_comptime: true,
                    ..Default::default()
                },
            ),
            bf_body,
        ),
    );

    let trigger = reserve_owner(&mut package);
    let call = expr(
        &arena,
        trigger,
        1,
        ExprKind::Application(
            resolved_def(&arena, trigger, 2, "BadOrphan", bad_factory),
            &[],
        ),
    );
    finish_owner(
        &mut package,
        &arena,
        trigger,
        "Triggered",
        ItemKind::TypeAlias(call, &[], &[]),
    );

    let identities = BTreeMap::from([(0, PKG)]);
    let err = elaborate_packages(&package, &identities)
        .expect_err("orphan local inherent impl on u32 must fail ownership check");
    assert!(
        err.message.contains("ownership") || err.message.contains("admission failed"),
        "expected ownership/admission error, got: {}",
        err.message
    );
}

/// Test 2c: Duplicate overlapping local inherent impls on the SAME struct MUST be rejected!
#[test]
fn comptime_local_overlapping_inherent_impls_fail_coherence() {
    let arena = HirArena::new();
    let mut package = Package::new();

    let dup_factory = reserve_owner(&mut package);
    let boxed = reserve_owner(&mut package);
    package.lexical_parents.insert(boxed, dup_factory);
    finish_owner(
        &mut package,
        &arena,
        boxed,
        "Boxed",
        ItemKind::Struct(StructDef {
            fields: arena.alloc_field_def_slice(vec![FieldDef {
                hir_id: id(boxed, 1),
                ident: ident("x"),
                ty: expr(&arena, boxed, 2, ExprKind::Builtin(Symbol::intern("u32"))),
                default: None,
                span: DUMMY_SP,
            }]),
            clause_params: &[],
            clause_constraints: &[],
            nested_items: vec![],
        }),
    );

    let mut make_impl = |impl_name: &str, ret_lit: &str| {
        let imp = reserve_owner(&mut package);
        package.lexical_parents.insert(imp, dup_factory);
        let method = reserve_owner(&mut package);
        let val = expr(
            &arena,
            method,
            3,
            ExprKind::Lit(Lit {
                kind: LitKind::Integer(ret_lit.into()),
                span: DUMMY_SP,
            }),
        );
        let body = BodyId::new(id(method, 3));
        let m_params = self_param(&arena, method, 1);
        package.insert_body(
            body,
            Body {
                params: body_params(&arena, m_params),
                value: val,
            },
        );
        finish_owner(
            &mut package,
            &arena,
            method,
            "dup_method",
            ItemKind::Fn(
                fn_sig(
                    m_params,
                    expr(&arena, method, 2, ExprKind::Builtin(Symbol::intern("u32"))),
                    FnModifiers::default(),
                ),
                body,
            ),
        );
        finish_owner(
            &mut package,
            &arena,
            imp,
            impl_name,
            ItemKind::Impl(ImplDef {
                generation_trait: None,
                phase: ImplementationPhase::Runtime,
                self_ty: resolved_def(&arena, imp, 1, "Boxed", boxed),
                trait_ref: None,
                clause_params: &[],
                clause_constraints: &[],
                items: vec![method],
            }),
        );
        imp
    };

    let imp1 = make_impl("Boxed_impl_1", "1");
    let imp2 = make_impl("Boxed_impl_2", "2");

    let stmts = arena.alloc_expr_slice(vec![
        Expr {
            hir_id: id(dup_factory, 10),
            kind: ExprKind::Item(boxed),
            span: DUMMY_SP,
        },
        Expr {
            hir_id: id(dup_factory, 11),
            kind: ExprKind::Item(imp1),
            span: DUMMY_SP,
        },
        Expr {
            hir_id: id(dup_factory, 12),
            kind: ExprKind::Item(imp2),
            span: DUMMY_SP,
        },
    ]);
    let block = arena.alloc_block(Block {
        hir_id: id(dup_factory, 13),
        stmts,
        expr: Some(resolved_def(&arena, dup_factory, 14, "Boxed", boxed)),
        span: DUMMY_SP,
    });
    let df_val = expr(&arena, dup_factory, 15, ExprKind::Block(block));
    let df_body = BodyId::new(id(dup_factory, 15));
    package.insert_body(
        df_body,
        Body {
            params: &[],
            value: df_val,
        },
    );
    finish_owner(
        &mut package,
        &arena,
        dup_factory,
        "DupFactory",
        ItemKind::Fn(
            fn_sig(
                &[],
                expr(&arena, dup_factory, 2, ExprKind::TyType),
                FnModifiers {
                    is_comptime: true,
                    ..Default::default()
                },
            ),
            df_body,
        ),
    );

    let trigger = reserve_owner(&mut package);
    let call = expr(
        &arena,
        trigger,
        1,
        ExprKind::Application(
            resolved_def(&arena, trigger, 2, "DupFactory", dup_factory),
            &[],
        ),
    );
    finish_owner(
        &mut package,
        &arena,
        trigger,
        "DupAlias",
        ItemKind::TypeAlias(call, &[], &[]),
    );

    let identities = BTreeMap::from([(0, PKG)]);
    let err = elaborate_packages(&package, &identities)
        .expect_err("overlapping local inherent impls must fail coherence");
    assert!(
        err.message.contains("coherence") || err.message.contains("overlap"),
        "expected coherence error, got: {}",
        err.message
    );
}

/// Test 3: All 9 new `TypePredicate` variants lowered through elaboration into PTC,
/// plus real Flurry `enum` variant admission (`admit_enum_variants` / `HasSlot(Variant(..))`)
/// and `PredicateCall` rule unfolding (`register_predicate_rule`).
#[test]
fn all_nine_new_type_predicates_and_enum_variant_admission_work_in_ptc() {
    // 1. Elaborate a real package containing `enum Color { red, green, blue }` and
    //    `struct Point { x: u32, y: u32 }`.
    let arena = HirArena::new();
    let mut package = Package::new();
    let color_owner = alloc_owner(
        &mut package,
        &arena,
        "Color",
        ItemKind::Enum(EnumDef {
            is_intrinsic: false,
            variants: arena.alloc_variant_slice(vec![
                Variant {
                    hir_id: HirId::new(
                        OwnerId::new(hir_id::LocalDefId::new(0)),
                        ItemLocalId::new(1),
                    ),
                    ident: ident("red"),
                    kind: VariantKind::Unit,
                    span: DUMMY_SP,
                },
                Variant {
                    hir_id: HirId::new(
                        OwnerId::new(hir_id::LocalDefId::new(0)),
                        ItemLocalId::new(2),
                    ),
                    ident: ident("green"),
                    kind: VariantKind::Unit,
                    span: DUMMY_SP,
                },
                Variant {
                    hir_id: HirId::new(
                        OwnerId::new(hir_id::LocalDefId::new(0)),
                        ItemLocalId::new(3),
                    ),
                    ident: ident("blue"),
                    kind: VariantKind::Unit,
                    span: DUMMY_SP,
                },
            ]),
            configurations: vec![],
            clause_params: &[],
            clause_constraints: &[],
            nested_items: vec![],
        }),
    );
    let point_owner = alloc_owner(
        &mut package,
        &arena,
        "Point",
        ItemKind::Struct(StructDef {
            fields: arena.alloc_field_def_slice(vec![FieldDef {
                hir_id: HirId::new(
                    OwnerId::new(hir_id::LocalDefId::new(1)),
                    ItemLocalId::new(1),
                ),
                ident: ident("x"),
                ty: expr(
                    &arena,
                    OwnerId::new(hir_id::LocalDefId::new(1)),
                    2,
                    ExprKind::Builtin(Symbol::intern("u32")),
                ),
                default: None,
                span: DUMMY_SP,
            }]),
            clause_params: &[],
            clause_constraints: &[],
            nested_items: vec![],
        }),
    );

    let identities = BTreeMap::from([(0, PKG)]);
    let nir = elaborate_packages(&package, &identities)
        .expect("package with Color enum and Point struct must elaborate");
    let mut ctx = Context::from_package(&nir).expect("PTC context from elaborated package");

    let color_ty = Term::Nominal {
        declaration: DeclarationId {
            package: PKG,
            local: color_owner.def_id.raw(),
        },
        arguments: vec![],
    };
    let point_ty = Term::Nominal {
        declaration: DeclarationId {
            package: PKG,
            local: point_owner.def_id.raw(),
        },
        arguments: vec![],
    };
    let u32_ty = Term::Primitive(Primitive::U32);
    let opt_u32 = Term::Optional(Box::new(u32_ty.clone()));
    let never_ty = Term::Primitive(Primitive::Never);

    let assert_entailed = |ctx: &Context, pred: &n::TypePredicate, label: &str| {
        let formula = Formula::from_predicate(pred);
        let outcome = ctx.prove(formula, Budget::default());
        assert!(
            matches!(outcome, Outcome::Entailed(_)),
            "{label}: expected Entailed, got {outcome}"
        );
    };

    // A03: InUniverse
    assert_entailed(
        &ctx,
        &n::TypePredicate::InUniverse(u32_ty.clone(), Universe::Runtime),
        "A03 InUniverse(u32, Runtime)",
    );
    assert_entailed(
        &ctx,
        &n::TypePredicate::InUniverse(Term::Primitive(Primitive::Type), Universe::TypeLevel),
        "A03 InUniverse(Type, TypeLevel)",
    );

    // A04: Qualified
    assert_entailed(
        &ctx,
        &n::TypePredicate::Qualified(opt_u32.clone(), TypeQualifier::Optional),
        "A04 Qualified(?u32, Optional)",
    );
    assert_entailed(
        &ctx,
        &n::TypePredicate::Not(Box::new(n::TypePredicate::Qualified(
            u32_ty.clone(),
            TypeQualifier::Optional,
        ))),
        "A04 !Qualified(u32, Optional)",
    );

    // A05: HasSlot (Field + Variant from real elaborated enum!)
    assert_entailed(
        &ctx,
        &n::TypePredicate::HasSlot {
            subject: point_ty.clone(),
            slot: SlotSelector::Field(Arc::from("x")),
        },
        "A05 HasSlot(Point, Field(x))",
    );
    assert_entailed(
        &ctx,
        &n::TypePredicate::HasSlot {
            subject: color_ty.clone(),
            slot: SlotSelector::Variant(Arc::from("red")),
        },
        "A05 HasSlot(Color, Variant(red))",
    );
    assert_entailed(
        &ctx,
        &n::TypePredicate::Not(Box::new(n::TypePredicate::HasSlot {
            subject: color_ty.clone(),
            slot: SlotSelector::Variant(Arc::from("yellow")),
        })),
        "A05 !HasSlot(Color, Variant(yellow))",
    );

    // A07: Matches
    assert_entailed(
        &ctx,
        &n::TypePredicate::Matches {
            domain: MatchDomain::Type,
            subject: u32_ty.clone(),
            pattern: MatchPattern::Exact(u32_ty.clone()),
        },
        "A07 Matches(Type, u32, Exact(u32))",
    );

    // A08: Compatible
    assert_entailed(
        &ctx,
        &n::TypePredicate::Compatible {
            domain: CompatibilityDomain::Type,
            left: u32_ty.clone(),
            right: u32_ty.clone(),
        },
        "A08 Compatible(Type, u32, u32)",
    );

    // A09: Subtype
    assert_entailed(
        &ctx,
        &n::TypePredicate::Subtype {
            sub: never_ty,
            sup: u32_ty.clone(),
        },
        "A09 Subtype(Never, u32)",
    );

    // A14: BvUnsignedLe
    assert_entailed(
        &ctx,
        &n::TypePredicate::BvUnsignedLe {
            left: Term::Integer(comptime_runtime::integer::Integer::from_i128(1)),
            right: Term::Integer(comptime_runtime::integer::Integer::from_i128(255)),
            width: 8,
        },
        "A14 BvUnsignedLe(1, 255, 8)",
    );

    // A15: BvSignedLe (-1 <= 1 in signed 8-bit)
    assert_entailed(
        &ctx,
        &n::TypePredicate::BvSignedLe {
            left: Term::Integer(comptime_runtime::integer::Integer::from_i128(-1)),
            right: Term::Integer(comptime_runtime::integer::Integer::from_i128(1)),
            width: 8,
        },
        "A15 BvSignedLe(-1, 1, 8)",
    );

    // A19: PredicateCall + register_predicate_rule
    let pred_def = DeclarationId {
        package: PKG,
        local: 999,
    };
    let param_decl = DeclarationId {
        package: PKG,
        local: 1000,
    };
    ctx.register_predicate_rule(
        pred_def,
        vec![DeclarationParameter {
            declaration: param_decl,
            sort: Sort::Type,
        }],
        Formula::in_universe(
            Term::Rigid {
                declaration: param_decl,
                sort: Sort::Type,
            },
            Universe::Runtime,
        ),
    );
    assert_entailed(
        &ctx,
        &n::TypePredicate::PredicateCall {
            definition: pred_def,
            arguments: vec![u32_ty.clone()],
        },
        "A19 PredicateCall unfolded via register_predicate_rule",
    );

    // A06: HasHeadShape
    let box_decl = DeclarationId {
        package: PKG,
        local: 1001,
    };
    let boxed_u32 = Term::Nominal {
        declaration: box_decl,
        arguments: vec![u32_ty.clone()],
    };
    assert_entailed(
        &ctx,
        &n::TypePredicate::HasHeadShape {
            subject: boxed_u32,
            head: box_decl,
        },
        "A06 HasHeadShape(Box<u32>, Box)",
    );

    // A13: IntCongruent (12 % 4 == 0)
    assert_entailed(
        &ctx,
        &n::TypePredicate::IntCongruent {
            term: nir::IntegerTerm::constant(12),
            remainder: 0,
            modulus: 4,
        },
        "A13 IntCongruent(12, 0, 4)",
    );

    // A16-A18: RowContains, RowSubset, RowDisjoint (both Error and Effect rows)
    let err_a = Term::Nominal {
        declaration: DeclarationId {
            package: PKG,
            local: 1010,
        },
        arguments: vec![],
    };
    let err_b = Term::Nominal {
        declaration: DeclarationId {
            package: PKG,
            local: 1011,
        },
        arguments: vec![],
    };
    let err_c = Term::Nominal {
        declaration: DeclarationId {
            package: PKG,
            local: 1012,
        },
        arguments: vec![],
    };
    let row_a = Term::error_result(vec![err_a.clone()], u32_ty.clone());
    let row_ab = Term::error_result(vec![err_a.clone(), err_b.clone()], u32_ty.clone());
    let row_c = Term::error_result(vec![err_c.clone()], u32_ty.clone());
    assert_entailed(
        &ctx,
        &n::TypePredicate::RowContains {
            kind: nir::RowKind::Error,
            row: row_ab.clone(),
            label: nir::RowLabel::Error(err_a.clone()),
        },
        "A16 RowContains(Error, ![A, B] u32, A)",
    );
    assert_entailed(
        &ctx,
        &n::TypePredicate::RowSubset {
            kind: nir::RowKind::Error,
            left: row_a.clone(),
            right: row_ab.clone(),
        },
        "A17 RowSubset(Error, ![A] u32, ![A, B] u32)",
    );
    assert_entailed(
        &ctx,
        &n::TypePredicate::RowDisjoint {
            kind: nir::RowKind::Error,
            left: row_ab,
            right: row_c,
        },
        "A18 RowDisjoint(Error, ![A, B] u32, ![C] u32)",
    );

    let op_1 = nir::effects::Operation {
        declaration: DeclarationId {
            package: PKG,
            local: 1020,
        },
        arguments: vec![],
    };
    let op_2 = nir::effects::Operation {
        declaration: DeclarationId {
            package: PKG,
            local: 1021,
        },
        arguments: vec![],
    };
    let op_3 = nir::effects::Operation {
        declaration: DeclarationId {
            package: PKG,
            local: 1022,
        },
        arguments: vec![],
    };
    let eff_1 = Term::computation(vec![op_1.clone()], u32_ty.clone());
    let eff_12 = Term::computation(vec![op_1.clone(), op_2.clone()], u32_ty.clone());
    let eff_3 = Term::computation(vec![op_3], u32_ty);
    assert_entailed(
        &ctx,
        &n::TypePredicate::RowContains {
            kind: nir::RowKind::Effect,
            row: eff_12.clone(),
            label: nir::RowLabel::Effect(op_1),
        },
        "A16 RowContains(Effect, #[op1, op2] u32, op1)",
    );
    assert_entailed(
        &ctx,
        &n::TypePredicate::RowSubset {
            kind: nir::RowKind::Effect,
            left: eff_1,
            right: eff_12.clone(),
        },
        "A17 RowSubset(Effect, #[op1] u32, #[op1, op2] u32)",
    );
    assert_entailed(
        &ctx,
        &n::TypePredicate::RowDisjoint {
            kind: nir::RowKind::Effect,
            left: eff_12,
            right: eff_3,
        },
        "A18 RowDisjoint(Effect, #[op1, op2] u32, #[op3] u32)",
    );
}

/// Test 4: Comptime-fn-local `enum` (with `HasSlot(Variant)` PTC admission),
/// local `newtype`, and sibling method calls inside a local `impl`.
#[test]
fn comptime_local_enum_newtype_and_sibling_method_calls() {
    let arena = HirArena::new();
    let mut package = Package::new();

    // comptime fn MakeEnum(T: Type) -> Type {
    //     enum Choice { empty, value(T) }
    //     impl Choice {
    //         fn helper(self) -> u32 { 11 }
    //         fn compute(self) -> u32 { self.helper() }
    //     }
    //     Choice
    // }
    let make_enum = reserve_owner(&mut package);
    let t_param = id(make_enum, 1);

    let choice_enum = reserve_owner(&mut package);
    package.lexical_parents.insert(choice_enum, make_enum);
    let choice_variants = arena.alloc_variant_slice(vec![
        Variant {
            hir_id: id(choice_enum, 1),
            ident: ident("empty"),
            kind: VariantKind::Unit,
            span: DUMMY_SP,
        },
        Variant {
            hir_id: id(choice_enum, 2),
            ident: ident("value"),
            kind: VariantKind::Tuple(arena.alloc_expr_slice(vec![Expr {
                hir_id: id(choice_enum, 3),
                kind: ExprKind::ResolvedFnParam(Symbol::intern("T"), t_param),
                span: DUMMY_SP,
            }])),
            span: DUMMY_SP,
        },
    ]);
    finish_owner(
        &mut package,
        &arena,
        choice_enum,
        "Choice",
        ItemKind::Enum(EnumDef {
            is_intrinsic: false,
            variants: choice_variants,
            configurations: vec![],
            clause_params: &[],
            clause_constraints: &[],
            nested_items: vec![],
        }),
    );

    let choice_impl = reserve_owner(&mut package);
    package.lexical_parents.insert(choice_impl, make_enum);

    let helper_fn = reserve_owner(&mut package);
    let helper_params = self_param(&arena, helper_fn, 1);
    let helper_body = BodyId::new(id(helper_fn, 3));
    package.insert_body(
        helper_body,
        Body {
            params: body_params(&arena, helper_params),
            value: expr(
                &arena,
                helper_fn,
                3,
                ExprKind::Lit(Lit {
                    kind: LitKind::Integer("11".into()),
                    span: DUMMY_SP,
                }),
            ),
        },
    );
    finish_owner(
        &mut package,
        &arena,
        helper_fn,
        "helper",
        ItemKind::Fn(
            fn_sig(
                helper_params,
                expr(
                    &arena,
                    helper_fn,
                    2,
                    ExprKind::Builtin(Symbol::intern("u32")),
                ),
                FnModifiers::default(),
            ),
            helper_body,
        ),
    );

    let compute_fn = reserve_owner(&mut package);
    let compute_params = self_param(&arena, compute_fn, 1);
    let compute_body = BodyId::new(id(compute_fn, 3));
    package.insert_body(
        compute_body,
        Body {
            params: body_params(&arena, compute_params),
            value: expr(
                &arena,
                compute_fn,
                3,
                ExprKind::Application(
                    expr(
                        &arena,
                        compute_fn,
                        4,
                        ExprKind::Projection(
                            expr(
                                &arena,
                                compute_fn,
                                5,
                                ExprKind::ResolvedFnParam(
                                    Symbol::intern("self"),
                                    id(compute_fn, 1),
                                ),
                            ),
                            ident("helper"),
                        ),
                    ),
                    &[],
                ),
            ),
        },
    );
    finish_owner(
        &mut package,
        &arena,
        compute_fn,
        "compute",
        ItemKind::Fn(
            fn_sig(
                compute_params,
                expr(
                    &arena,
                    compute_fn,
                    2,
                    ExprKind::Builtin(Symbol::intern("u32")),
                ),
                FnModifiers::default(),
            ),
            compute_body,
        ),
    );

    finish_owner(
        &mut package,
        &arena,
        choice_impl,
        "Choice_impl",
        ItemKind::Impl(ImplDef {
            generation_trait: None,
            phase: ImplementationPhase::Runtime,
            self_ty: resolved_def(&arena, choice_impl, 1, "Choice", choice_enum),
            trait_ref: None,
            clause_params: &[],
            clause_constraints: &[],
            items: vec![helper_fn, compute_fn],
        }),
    );

    let me_stmts = arena.alloc_expr_slice(vec![
        Expr {
            hir_id: id(make_enum, 10),
            kind: ExprKind::Item(choice_enum),
            span: DUMMY_SP,
        },
        Expr {
            hir_id: id(make_enum, 11),
            kind: ExprKind::Item(choice_impl),
            span: DUMMY_SP,
        },
    ]);
    let me_block = arena.alloc_block(Block {
        hir_id: id(make_enum, 12),
        stmts: me_stmts,
        expr: Some(resolved_def(&arena, make_enum, 13, "Choice", choice_enum)),
        span: DUMMY_SP,
    });
    let me_body = BodyId::new(id(make_enum, 14));
    let me_params = arena.alloc_fn_param_slice(vec![FnParam {
        template_annotation: None,
        hir_id: t_param,
        name: ident("T"),
        index: 0,
        ty: TyParam::new(
            t_param,
            TyParamKind::Positional(expr(&arena, make_enum, 2, ExprKind::TyType)),
            DUMMY_SP,
        ),
        span: DUMMY_SP,
    }]);
    package.insert_body(
        me_body,
        Body {
            params: body_params(&arena, me_params),
            value: expr(&arena, make_enum, 14, ExprKind::Block(me_block)),
        },
    );
    finish_owner(
        &mut package,
        &arena,
        make_enum,
        "MakeEnum",
        ItemKind::Fn(
            fn_sig(
                me_params,
                expr(&arena, make_enum, 3, ExprKind::TyType),
                FnModifiers {
                    is_comptime: true,
                    ..Default::default()
                },
            ),
            me_body,
        ),
    );

    // comptime fn WrapNewtype(T: Type) -> Type {
    //     newtype Wrapped = T;
    //     Wrapped
    // }
    let wrap_nt = reserve_owner(&mut package);
    let nt_t = id(wrap_nt, 1);
    let wrapped = reserve_owner(&mut package);
    package.lexical_parents.insert(wrapped, wrap_nt);
    finish_owner(
        &mut package,
        &arena,
        wrapped,
        "Wrapped",
        ItemKind::Newtype(
            expr(
                &arena,
                wrapped,
                1,
                ExprKind::ResolvedFnParam(Symbol::intern("T"), nt_t),
            ),
            &[],
            &[],
        ),
    );
    let w_block = arena.alloc_block(Block {
        hir_id: id(wrap_nt, 11),
        stmts: arena.alloc_expr_slice(vec![Expr {
            hir_id: id(wrap_nt, 10),
            kind: ExprKind::Item(wrapped),
            span: DUMMY_SP,
        }]),
        expr: Some(resolved_def(&arena, wrap_nt, 12, "Wrapped", wrapped)),
        span: DUMMY_SP,
    });
    let w_body = BodyId::new(id(wrap_nt, 13));
    let w_params = arena.alloc_fn_param_slice(vec![FnParam {
        template_annotation: None,
        hir_id: nt_t,
        name: ident("T"),
        index: 0,
        ty: TyParam::new(
            nt_t,
            TyParamKind::Positional(expr(&arena, wrap_nt, 2, ExprKind::TyType)),
            DUMMY_SP,
        ),
        span: DUMMY_SP,
    }]);
    package.insert_body(
        w_body,
        Body {
            params: body_params(&arena, w_params),
            value: expr(&arena, wrap_nt, 13, ExprKind::Block(w_block)),
        },
    );
    finish_owner(
        &mut package,
        &arena,
        wrap_nt,
        "WrapNewtype",
        ItemKind::Fn(
            fn_sig(
                w_params,
                expr(&arena, wrap_nt, 3, ExprKind::TyType),
                FnModifiers {
                    is_comptime: true,
                    ..Default::default()
                },
            ),
            w_body,
        ),
    );

    // typealias U32Choice = MakeEnum(u32);
    let u32_choice = reserve_owner(&mut package);
    finish_owner(
        &mut package,
        &arena,
        u32_choice,
        "U32Choice",
        ItemKind::TypeAlias(
            expr(
                &arena,
                u32_choice,
                1,
                ExprKind::Application(
                    resolved_def(&arena, u32_choice, 2, "MakeEnum", make_enum),
                    arena.alloc_arg_slice(vec![Arg::Positional(expr(
                        &arena,
                        u32_choice,
                        3,
                        ExprKind::Builtin(Symbol::intern("u32")),
                    ))]),
                ),
            ),
            &[],
            &[],
        ),
    );

    // typealias U32Wrapped = WrapNewtype(u32);
    let u32_wrapped = reserve_owner(&mut package);
    finish_owner(
        &mut package,
        &arena,
        u32_wrapped,
        "U32Wrapped",
        ItemKind::TypeAlias(
            expr(
                &arena,
                u32_wrapped,
                1,
                ExprKind::Application(
                    resolved_def(&arena, u32_wrapped, 2, "WrapNewtype", wrap_nt),
                    arena.alloc_arg_slice(vec![Arg::Positional(expr(
                        &arena,
                        u32_wrapped,
                        3,
                        ExprKind::Builtin(Symbol::intern("u32")),
                    ))]),
                ),
            ),
            &[],
            &[],
        ),
    );

    // fn run_choice(c: U32Choice) -> u32 { c.compute() }
    let run_choice = reserve_owner(&mut package);
    let rc_params = arena.alloc_fn_param_slice(vec![FnParam {
        template_annotation: None,
        hir_id: id(run_choice, 1),
        name: ident("c"),
        index: 0,
        ty: TyParam::new(
            id(run_choice, 1),
            TyParamKind::Positional(resolved_def(&arena, run_choice, 2, "U32Choice", u32_choice)),
            DUMMY_SP,
        ),
        span: DUMMY_SP,
    }]);
    let rc_body = BodyId::new(id(run_choice, 3));
    package.insert_body(
        rc_body,
        Body {
            params: body_params(&arena, rc_params),
            value: expr(
                &arena,
                run_choice,
                3,
                ExprKind::Application(
                    expr(
                        &arena,
                        run_choice,
                        4,
                        ExprKind::Projection(
                            expr(
                                &arena,
                                run_choice,
                                5,
                                ExprKind::ResolvedFnParam(Symbol::intern("c"), id(run_choice, 1)),
                            ),
                            ident("compute"),
                        ),
                    ),
                    &[],
                ),
            ),
        },
    );
    finish_owner(
        &mut package,
        &arena,
        run_choice,
        "run_choice",
        ItemKind::Fn(
            fn_sig(
                rc_params,
                expr(
                    &arena,
                    run_choice,
                    6,
                    ExprKind::Builtin(Symbol::intern("u32")),
                ),
                FnModifiers::default(),
            ),
            rc_body,
        ),
    );

    let identities = BTreeMap::from([(0, PKG)]);
    let nir = elaborate_packages(&package, &identities)
        .expect("local enum + sibling method calls + local newtype must elaborate");
    assert_eq!(nir.enums.len(), 1);
    assert_eq!(nir.enums[0].name, "Choice");
    assert_eq!(nir.newtypes.len(), 1);
    assert_eq!(nir.newtypes[0].name, "Wrapped");
    assert!(nir.functions.iter().any(|f| f.name == "helper"));
    assert!(nir.functions.iter().any(|f| f.name == "compute"));

    // Verify dynamically published local enum variants are admitted in PTC!
    let ctx = Context::from_package(&nir).expect("PTC context from package with local enum");
    let choice_ty = Term::Nominal {
        declaration: nir.enums[0].declaration,
        arguments: vec![],
    };
    assert!(matches!(
        ctx.prove(
            Formula::has_slot(choice_ty.clone(), SlotSelector::Variant(Arc::from("empty"))),
            Budget::default()
        ),
        Outcome::Entailed(_)
    ));
    assert!(matches!(
        ctx.prove(
            Formula::has_slot(choice_ty.clone(), SlotSelector::Variant(Arc::from("value"))),
            Budget::default()
        ),
        Outcome::Entailed(_)
    ));
    assert!(matches!(
        ctx.prove(
            Formula::has_slot(choice_ty, SlotSelector::Variant(Arc::from("missing"))).negate(),
            Budget::default()
        ),
        Outcome::Entailed(_)
    ));
}
