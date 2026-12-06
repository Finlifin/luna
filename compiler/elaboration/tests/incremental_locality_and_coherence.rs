use elaboration::program::{
    HirChangeKind, HirChangeSet, IncrementalOptions, Protocols, compute_package_item_hashes,
    diff_hir_changes, elaborate_packages_incremental_with_cache, elaborate_packages_with_protocols,
};
use hir::common::{DefId, FnParam, TyParam, TyParamKind};
use hir::definitions::{
    DefinitionBatch, DefinitionNodes, Error, assemble_constant, assemble_function,
    assemble_function_declaration, assemble_impl, assemble_struct_definition, assemble_trait,
};
use hir::item::{DeriveRequest, DeriverDef, FnModifiers, PatternFnArm};
use hir::{
    ClauseParam, ClauseParamKind, Expr, ExprKind, FnSig, HirArena, HirId, Ident, ImplDef,
    ImplementationPhase, Item, ItemKind, ItemLocalId, Lit, LitKind, ModDef, Node, OwnerId,
    OwnerInfo, OwnerNode, OwnerNodes, Package, Pattern, PatternKind, StructDef, Symbol, TraitDef,
};
use nir::{DeclarationId, ImplSlotKey, ImplTypeHead};
use query::{NodeState, PushPullEngine, SlotKey, WorkArenaScope};
use rustc_span::DUMMY_SP;
use std::collections::{BTreeMap, BTreeSet};

fn ident(s: &str) -> Ident {
    Ident::new(Symbol::intern(s), DUMMY_SP)
}

fn def_id(pkg: u32, owner: OwnerId) -> DefId {
    DefId::new(pkg, owner.def_id.raw())
}

fn decl_id(pkg: u64, owner: OwnerId) -> DeclarationId {
    DeclarationId {
        package: pkg,
        local: owner.def_id.raw(),
    }
}

fn expr<'a>(
    arena: &'a HirArena,
    nodes: &mut DefinitionNodes<'a>,
    parent: HirId,
    kind: ExprKind<'a>,
    fuel: &mut usize,
) -> Result<&'a Expr<'a>, Error> {
    let node = arena.alloc_expr(Expr {
        hir_id: nodes.reserve(parent, fuel)?,
        kind,
        span: DUMMY_SP,
    });
    nodes.register(Node::Expr(node), fuel)?;
    Ok(node)
}

fn body_root_expr<'a>(
    arena: &'a HirArena,
    nodes: &mut DefinitionNodes<'a>,
    parent: HirId,
    kind: ExprKind<'a>,
    fuel: &mut usize,
) -> Result<&'a Expr<'a>, Error> {
    Ok(arena.alloc_expr(Expr {
        hir_id: nodes.reserve(parent, fuel)?,
        kind,
        span: DUMMY_SP,
    }))
}

fn add_root_mod<'a>(arena: &'a HirArena, package: &mut Package<'a>, items: Vec<OwnerId>) {
    let root = package.alloc_owner_id();
    let item = arena.alloc_item(Item {
        owner_id: root,
        ident: ident("root"),
        kind: ItemKind::Mod(ModDef { items }),
        span: DUMMY_SP,
    });
    let mut nodes = OwnerNodes::new();
    nodes.insert(ItemLocalId::new(0), ItemLocalId::new(0), Node::Item(item));
    package.insert_owner(
        root,
        OwnerInfo {
            node: OwnerNode::Item(item),
            nodes,
        },
    );
    package.bind_definition(DefId::new(0, root.def_id.raw()), root);
    package.root_mod = root;
}

fn make_empty_struct<'a>(
    arena: &'a HirArena,
    owner: OwnerId,
    name: &str,
    fuel: &mut usize,
) -> OwnerInfo<'a> {
    assemble_struct_definition(arena, owner, ident(name), DUMMY_SP, fuel, |_, _| {
        Ok(StructDef {
            fields: &[],
            clause_params: &[],
            clause_constraints: &[],
            nested_items: vec![],
        })
    })
    .unwrap()
}

fn make_i32_method_decl<'a>(
    arena: &'a HirArena,
    owner: OwnerId,
    name: &str,
    with_self: bool,
    fuel: &mut usize,
) -> OwnerInfo<'a> {
    assemble_function_declaration(arena, owner, ident(name), DUMMY_SP, fuel, |nodes, fuel| {
        let root = nodes.root();
        let ret = expr(
            arena,
            nodes,
            root,
            ExprKind::Builtin(Symbol::intern("i32")),
            fuel,
        )?;
        let params: &'a [FnParam<'a>] = if with_self {
            let p_id = nodes.reserve(root, fuel)?;
            arena.alloc_fn_param_slice(vec![FnParam {
                template_annotation: None,
                hir_id: p_id,
                name: ident("self"),
                index: 0,
                ty: TyParam {
                    hir_id: p_id,
                    flags: 0,
                    kind: TyParamKind::Itself { is_ref: false },
                    span: DUMMY_SP,
                },
                span: DUMMY_SP,
            }])
        } else {
            &[]
        };
        Ok(FnSig {
            params,
            return_ty: Some(ret),
            return_bind: None,
            return_binding: None,
            modifiers: FnModifiers::default(),
            clause_params: &[],
            clause_constraints: &[],
            span: DUMMY_SP,
        })
    })
    .unwrap()
}

fn make_i32_const_fn<'a>(
    arena: &'a HirArena,
    owner: OwnerId,
    name: &str,
    with_self: bool,
    value: i32,
    is_comptime: bool,
    fuel: &mut usize,
) -> (OwnerInfo<'a>, hir::BodyId, hir::Body<'a>) {
    let assembled = assemble_function(arena, owner, ident(name), DUMMY_SP, fuel, |nodes, fuel| {
        let root = nodes.root();
        let ret = expr(
            arena,
            nodes,
            root,
            ExprKind::Builtin(Symbol::intern("i32")),
            fuel,
        )?;
        let params: &'a [FnParam<'a>] = if with_self {
            let p_id = nodes.reserve(root, fuel)?;
            arena.alloc_fn_param_slice(vec![FnParam {
                template_annotation: None,
                hir_id: p_id,
                name: ident("self"),
                index: 0,
                ty: TyParam {
                    hir_id: p_id,
                    flags: 0,
                    kind: TyParamKind::Itself { is_ref: false },
                    span: DUMMY_SP,
                },
                span: DUMMY_SP,
            }])
        } else {
            &[]
        };
        let body_expr = body_root_expr(
            arena,
            nodes,
            root,
            ExprKind::Lit(Lit {
                kind: LitKind::Integer(value.to_string()),
                span: DUMMY_SP,
            }),
            fuel,
        )?;
        Ok((
            FnSig {
                params,
                return_ty: Some(ret),
                return_bind: None,
                return_binding: None,
                modifiers: FnModifiers {
                    is_comptime,
                    is_pure: is_comptime,
                    ..Default::default()
                },
                clause_params: &[],
                clause_constraints: &[],
                span: DUMMY_SP,
            },
            body_expr,
        ))
    })
    .unwrap();
    (assembled.definition, assembled.body_id, assembled.body)
}

fn pkg_ids() -> BTreeMap<u32, u64> {
    BTreeMap::from([(0, 100)])
}

/// Helper to build a package with `struct Widget {}`, `trait Score { fn score(self) -> i32; }`,
/// and an anonymous `impl Score for Widget` placed in `impl_mod`, with `Widget` in `type_mod`
/// and `Score` in `trait_mod`.
fn run_anonymous_trait_impl_locality_case(
    root_mod: u32,
    module_parents: &[(u32, u32)],
    type_mod: u32,
    trait_mod: u32,
    impl_mod: u32,
) -> Result<nir::program::Package, String> {
    let arena = HirArena::new();
    let mut package = Package::new();
    let mut fuel = 10_000;
    let mut batch = DefinitionBatch::new(&mut package);

    let ty_owner = batch.reserve().unwrap();
    let tr_owner = batch.reserve().unwrap();
    let tr_method = batch.reserve().unwrap();
    let imp_owner = batch.reserve().unwrap();
    let imp_method = batch.reserve().unwrap();

    let ty_info = make_empty_struct(&arena, ty_owner, "Widget", &mut fuel);
    let tr_method_info = make_i32_method_decl(&arena, tr_method, "score", true, &mut fuel);
    let tr_info = assemble_trait(
        &arena,
        tr_owner,
        ident("Score"),
        DUMMY_SP,
        &mut fuel,
        |_, _| {
            Ok(TraitDef {
                items: vec![tr_method],
                super_traits: None,
                clause_params: &[],
                clause_constraints: &[],
                comptime_only: false,
            })
        },
    )
    .unwrap();
    let (imp_method_info, imp_body_id, imp_body) =
        make_i32_const_fn(&arena, imp_method, "score", true, 42, false, &mut fuel);
    let imp_info = assemble_impl(
        &arena,
        imp_owner,
        ident("impl_score_widget"),
        DUMMY_SP,
        &mut fuel,
        |nodes, fuel| {
            let root = nodes.root();
            let self_ty = expr(
                &arena,
                nodes,
                root,
                ExprKind::ResolvedDef {
                    name: Symbol::intern("Widget"),
                    def_id: def_id(0, ty_owner),
                    has_clause_param: false,
                },
                fuel,
            )?;
            let trait_ref = expr(
                &arena,
                nodes,
                root,
                ExprKind::ResolvedDef {
                    name: Symbol::intern("Score"),
                    def_id: def_id(0, tr_owner),
                    has_clause_param: false,
                },
                fuel,
            )?;
            Ok(ImplDef {
                phase: ImplementationPhase::Runtime,
                trait_ref: Some(trait_ref),
                generation_trait: None,
                self_ty,
                items: vec![imp_method],
                clause_params: &[],
                clause_constraints: &[],
            })
        },
    )
    .unwrap();

    batch
        .define(ty_info, Some(def_id(0, ty_owner)), None)
        .unwrap();
    batch
        .define(tr_method_info, Some(def_id(0, tr_method)), None)
        .unwrap();
    batch
        .define(tr_info, Some(def_id(0, tr_owner)), None)
        .unwrap();
    batch
        .define(imp_method_info, Some(def_id(0, imp_method)), None)
        .unwrap();
    batch.body(imp_body_id, imp_body).unwrap();
    batch
        .define(imp_info, Some(def_id(0, imp_owner)), None)
        .unwrap();
    batch.publish(&mut fuel).unwrap();

    add_root_mod(&arena, &mut package, vec![ty_owner, tr_owner, imp_owner]);
    package.package_root_modules.insert(root_mod);
    for &(child, parent) in module_parents {
        package.module_parents.insert(child, parent);
    }
    package.owner_modules.insert(ty_owner, type_mod);
    package.owner_modules.insert(tr_owner, trait_mod);
    package.owner_modules.insert(imp_owner, impl_mod);

    elaborate_packages_with_protocols(&package, &pkg_ids(), &Protocols::default())
        .map_err(|e| e.message)
}

#[test]
fn two_tier_orphan_rule_enforces_non_root_module_subtree_for_anonymous_impls() {
    // Module hierarchy:
    //   1 (package root `lib.fl`)
    //   ├── 2 (`widget` module)
    //   │   └── 3 (`widget.score` non-root submodule)
    //   ├── 4 (`traits` module)
    //   │   └── 5 (`traits.impls` non-root submodule)
    //   └── 6 (`unrelated` sibling module)
    let root = 1;
    let parents = [(2, 1), (3, 2), (4, 1), (5, 4), (6, 1)];

    // Same module as Type -> ACCEPTED + records ImplSlotKey on NIR Package.
    let ok_same = run_anonymous_trait_impl_locality_case(root, &parents, 2, 4, 2)
        .expect("anonymous impl in Type's module should succeed");
    assert_eq!(ok_same.impl_slot_keys.len(), 1);
    let (&impl_decl, &slot_key) = ok_same.impl_slot_keys.iter().next().unwrap();
    assert!(!slot_key.is_blanket());
    assert!(matches!(slot_key.type_head, ImplTypeHead::Nominal(_)));
    assert_eq!(ok_same.impl_slot_key(impl_decl), Some(slot_key));

    // Non-root submodule of Type (`widget.score`) -> ACCEPTED.
    assert!(run_anonymous_trait_impl_locality_case(root, &parents, 2, 4, 3).is_ok());

    // Non-root submodule of Trait (`traits.impls`) -> ACCEPTED.
    assert!(run_anonymous_trait_impl_locality_case(root, &parents, 2, 4, 5).is_ok());

    // Sibling module (`unrelated`) -> REJECTED!
    let sibling_err = run_anonymous_trait_impl_locality_case(root, &parents, 2, 4, 6)
        .expect_err("anonymous impl in sibling module must be rejected");
    assert!(
        sibling_err.contains("orphan implementation"),
        "unexpected error: {sibling_err}"
    );

    // Package-root downward diffusion: Type & Trait in root `lib.fl` (mod 1),
    // anonymous impl in child module `2` -> REJECTED because root NEVER diffuses downward!
    let root_diff_err = run_anonymous_trait_impl_locality_case(root, &parents, 1, 1, 2)
        .expect_err("anonymous impl must not inherit ownership downward from package root");
    assert!(
        root_diff_err.contains("orphan implementation"),
        "unexpected error: {root_diff_err}"
    );

    // Type & Trait in root `lib.fl` (mod 1), anonymous impl ALSO in root `lib.fl` (mod 1) -> ACCEPTED.
    assert!(run_anonymous_trait_impl_locality_case(root, &parents, 1, 1, 1).is_ok());
}

#[test]
fn inherent_and_blanket_anonymous_impls_enforce_strict_module_subtrees() {
    // 1. Inherent anonymous impl in sibling module & package-root submodule -> REJECTED;
    //    in non-root submodule -> ACCEPTED.
    let check_inherent = |type_mod: u32, impl_mod: u32| -> Result<(), String> {
        let arena = HirArena::new();
        let mut package = Package::new();
        let mut fuel = 10_000;
        let mut batch = DefinitionBatch::new(&mut package);
        let ty_owner = batch.reserve().unwrap();
        let imp_owner = batch.reserve().unwrap();
        let imp_method = batch.reserve().unwrap();

        let ty_info = make_empty_struct(&arena, ty_owner, "Boxed", &mut fuel);
        let (m_info, m_body_id, m_body) =
            make_i32_const_fn(&arena, imp_method, "len", true, 7, false, &mut fuel);
        let imp_info = assemble_impl(
            &arena,
            imp_owner,
            ident("impl_boxed"),
            DUMMY_SP,
            &mut fuel,
            |nodes, fuel| {
                let root = nodes.root();
                let self_ty = expr(
                    &arena,
                    nodes,
                    root,
                    ExprKind::ResolvedDef {
                        name: Symbol::intern("Boxed"),
                        def_id: def_id(0, ty_owner),
                        has_clause_param: false,
                    },
                    fuel,
                )?;
                Ok(ImplDef {
                    phase: ImplementationPhase::Runtime,
                    trait_ref: None,
                    generation_trait: None,
                    self_ty,
                    items: vec![imp_method],
                    clause_params: &[],
                    clause_constraints: &[],
                })
            },
        )
        .unwrap();

        batch
            .define(ty_info, Some(def_id(0, ty_owner)), None)
            .unwrap();
        batch
            .define(m_info, Some(def_id(0, imp_method)), None)
            .unwrap();
        batch.body(m_body_id, m_body).unwrap();
        batch
            .define(imp_info, Some(def_id(0, imp_owner)), None)
            .unwrap();
        batch.publish(&mut fuel).unwrap();
        add_root_mod(&arena, &mut package, vec![ty_owner, imp_owner]);
        package.package_root_modules.insert(1);
        package.module_parents.insert(2, 1);
        package.module_parents.insert(3, 2);
        package.module_parents.insert(4, 1);
        package.owner_modules.insert(ty_owner, type_mod);
        package.owner_modules.insert(imp_owner, impl_mod);

        elaborate_packages_with_protocols(&package, &pkg_ids(), &Protocols::default())
            .map(|_| ())
            .map_err(|e| e.message)
    };

    assert!(check_inherent(2, 2).is_ok());
    assert!(check_inherent(2, 3).is_ok());
    assert!(
        check_inherent(2, 4)
            .unwrap_err()
            .contains("orphan inherent implementation")
    );
    assert!(
        check_inherent(1, 2)
            .unwrap_err()
            .contains("orphan inherent implementation")
    );

    // 2. Blanket anonymous `impl Trait for T` locked strictly to Trait's non-root subtree.
    let check_blanket = |trait_mod: u32, impl_mod: u32| -> Result<nir::program::Package, String> {
        let arena = HirArena::new();
        let mut package = Package::new();
        let mut fuel = 10_000;
        let mut batch = DefinitionBatch::new(&mut package);
        let tr_owner = batch.reserve().unwrap();
        let tr_method = batch.reserve().unwrap();
        let imp_owner = batch.reserve().unwrap();
        let imp_method = batch.reserve().unwrap();
        let clause_def = DefId::new(0, 900);

        let tr_m_info = make_i32_method_decl(&arena, tr_method, "tag", true, &mut fuel);
        let tr_info = assemble_trait(
            &arena,
            tr_owner,
            ident("Tagged"),
            DUMMY_SP,
            &mut fuel,
            |_, _| {
                Ok(TraitDef {
                    items: vec![tr_method],
                    super_traits: None,
                    clause_params: &[],
                    clause_constraints: &[],
                    comptime_only: false,
                })
            },
        )
        .unwrap();
        let (m_info, m_body_id, m_body) =
            make_i32_const_fn(&arena, imp_method, "tag", true, 1, false, &mut fuel);
        let imp_info = assemble_impl(
            &arena,
            imp_owner,
            ident("impl_blanket_tagged"),
            DUMMY_SP,
            &mut fuel,
            |nodes, fuel| {
                let root = nodes.root();
                let cp_id = nodes.reserve(root, fuel)?;
                let cp_slice = arena.alloc_clause_param_slice(vec![ClauseParam {
                    hir_id: cp_id,
                    name: ident("T"),
                    definition: Some(clause_def),
                    kind: ClauseParamKind::Type(ident("T")),
                    span: DUMMY_SP,
                }]);
                nodes.register(Node::ClauseParam(&cp_slice[0]), fuel)?;
                let self_ty = expr(
                    &arena,
                    nodes,
                    root,
                    ExprKind::ResolvedClauseParam(Symbol::intern("T"), clause_def),
                    fuel,
                )?;
                let trait_ref = expr(
                    &arena,
                    nodes,
                    root,
                    ExprKind::ResolvedDef {
                        name: Symbol::intern("Tagged"),
                        def_id: def_id(0, tr_owner),
                        has_clause_param: false,
                    },
                    fuel,
                )?;
                Ok(ImplDef {
                    phase: ImplementationPhase::Runtime,
                    trait_ref: Some(trait_ref),
                    generation_trait: None,
                    self_ty,
                    items: vec![imp_method],
                    clause_params: cp_slice,
                    clause_constraints: &[],
                })
            },
        )
        .unwrap();

        batch
            .define(tr_m_info, Some(def_id(0, tr_method)), None)
            .unwrap();
        batch
            .define(tr_info, Some(def_id(0, tr_owner)), None)
            .unwrap();
        batch
            .define(m_info, Some(def_id(0, imp_method)), None)
            .unwrap();
        batch.body(m_body_id, m_body).unwrap();
        batch
            .define(imp_info, Some(def_id(0, imp_owner)), None)
            .unwrap();
        batch.publish(&mut fuel).unwrap();
        add_root_mod(&arena, &mut package, vec![tr_owner, imp_owner]);
        package.package_root_modules.insert(1);
        package.module_parents.insert(2, 1);
        package.module_parents.insert(3, 2);
        package.module_parents.insert(4, 1);
        package.owner_modules.insert(tr_owner, trait_mod);
        package.owner_modules.insert(imp_owner, impl_mod);

        elaborate_packages_with_protocols(&package, &pkg_ids(), &Protocols::default())
            .map_err(|e| e.message)
    };

    let ok_blanket = check_blanket(2, 3).expect("blanket impl in trait's non-root submodule");
    let (&imp_decl, &slot_key) = ok_blanket.impl_slot_keys.iter().next().unwrap();
    assert!(slot_key.is_blanket());
    assert_eq!(ok_blanket.impl_slot_key(imp_decl), Some(slot_key));

    assert!(
        check_blanket(2, 4)
            .unwrap_err()
            .contains("orphan blanket implementation")
    );
    assert!(
        check_blanket(1, 2)
            .unwrap_err()
            .contains("orphan blanket implementation")
    );
}

#[test]
fn named_impl_relaxes_module_rule_skips_global_coherence_and_dispatches_via_as() {
    let arena = HirArena::new();
    let mut package = Package::new();
    let mut fuel = 10_000;
    let mut batch = DefinitionBatch::new(&mut package);

    let ty_owner = batch.reserve().unwrap();
    let tr_owner = batch.reserve().unwrap();
    let tr_method = batch.reserve().unwrap();
    let tr_static = batch.reserve().unwrap();
    let anon_impl = batch.reserve().unwrap();
    let anon_method = batch.reserve().unwrap();
    let anon_static = batch.reserve().unwrap();
    let fast_impl = batch.reserve().unwrap();
    let fast_method = batch.reserve().unwrap();
    let fast_static = batch.reserve().unwrap();
    let slow_impl = batch.reserve().unwrap();
    let slow_method = batch.reserve().unwrap();
    let slow_static = batch.reserve().unwrap();
    let caller_fn = batch.reserve().unwrap();

    let ty_info = make_empty_struct(&arena, ty_owner, "Item", &mut fuel);
    let tr_m_info = make_i32_method_decl(&arena, tr_method, "score", true, &mut fuel);
    let tr_s_info = make_i32_method_decl(&arena, tr_static, "weight", false, &mut fuel);
    let tr_info = assemble_trait(
        &arena,
        tr_owner,
        ident("Scorer"),
        DUMMY_SP,
        &mut fuel,
        |_, _| {
            Ok(TraitDef {
                items: vec![tr_method, tr_static],
                super_traits: None,
                clause_params: &[],
                clause_constraints: &[],
                comptime_only: false,
            })
        },
    )
    .unwrap();

    let make_trait_impl =
        |owner: OwnerId, m_owner: OwnerId, s_owner: OwnerId, label: &str, fuel: &mut usize| {
            assemble_impl(
                &arena,
                owner,
                ident(label),
                DUMMY_SP,
                fuel,
                |nodes, fuel| {
                    let root = nodes.root();
                    let self_ty = expr(
                        &arena,
                        nodes,
                        root,
                        ExprKind::ResolvedDef {
                            name: Symbol::intern("Item"),
                            def_id: def_id(0, ty_owner),
                            has_clause_param: false,
                        },
                        fuel,
                    )?;
                    let trait_ref = expr(
                        &arena,
                        nodes,
                        root,
                        ExprKind::ResolvedDef {
                            name: Symbol::intern("Scorer"),
                            def_id: def_id(0, tr_owner),
                            has_clause_param: false,
                        },
                        fuel,
                    )?;
                    Ok(ImplDef {
                        phase: ImplementationPhase::Runtime,
                        trait_ref: Some(trait_ref),
                        generation_trait: None,
                        self_ty,
                        items: vec![m_owner, s_owner],
                        clause_params: &[],
                        clause_constraints: &[],
                    })
                },
            )
            .unwrap()
        };

    let (am, am_bid, am_body) =
        make_i32_const_fn(&arena, anon_method, "score", true, 1, false, &mut fuel);
    let (as_, as_bid, as_body) =
        make_i32_const_fn(&arena, anon_static, "weight", false, 10, false, &mut fuel);
    let anon_info = make_trait_impl(anon_impl, anon_method, anon_static, "anon_impl", &mut fuel);

    let (fm, fm_bid, fm_body) =
        make_i32_const_fn(&arena, fast_method, "score", true, 100, false, &mut fuel);
    let (fs, fs_bid, fs_body) =
        make_i32_const_fn(&arena, fast_static, "weight", false, 200, false, &mut fuel);
    let fast_info = make_trait_impl(
        fast_impl,
        fast_method,
        fast_static,
        "fast_scorer",
        &mut fuel,
    );

    let (sm, sm_bid, sm_body) =
        make_i32_const_fn(&arena, slow_method, "score", true, 5, false, &mut fuel);
    let (ss, ss_bid, ss_body) =
        make_i32_const_fn(&arena, slow_static, "weight", false, 50, false, &mut fuel);
    let slow_info = make_trait_impl(
        slow_impl,
        slow_method,
        slow_static,
        "slow_scorer",
        &mut fuel,
    );

    // Caller: `fn use_named(x: Item) -> i32 { x.as(fast_scorer).score(); Item.as(slow_scorer).weight() }`
    let caller_assembled = assemble_function(
        &arena,
        caller_fn,
        ident("use_named"),
        DUMMY_SP,
        &mut fuel,
        |nodes, fuel| {
            let root = nodes.root();
            let param_id = nodes.reserve(root, fuel)?;
            let param_ty = expr(
                &arena,
                nodes,
                param_id,
                ExprKind::ResolvedDef {
                    name: Symbol::intern("Item"),
                    def_id: def_id(0, ty_owner),
                    has_clause_param: false,
                },
                fuel,
            )?;
            let params = arena.alloc_fn_param_slice(vec![FnParam {
                template_annotation: None,
                hir_id: param_id,
                name: ident("x"),
                index: 0,
                ty: TyParam {
                    hir_id: param_id,
                    flags: 0,
                    kind: TyParamKind::Positional(param_ty),
                    span: DUMMY_SP,
                },
                span: DUMMY_SP,
            }]);
            let ret = expr(
                &arena,
                nodes,
                root,
                ExprKind::Builtin(Symbol::intern("i32")),
                fuel,
            )?;

            // Statement 1: `x.as(fast_scorer).score()`
            let x_ref = expr(
                &arena,
                nodes,
                root,
                ExprKind::ResolvedFnParam(Symbol::intern("x"), param_id),
                fuel,
            )?;
            let fast_ref = expr(
                &arena,
                nodes,
                root,
                ExprKind::ResolvedDef {
                    name: Symbol::intern("fast_scorer"),
                    def_id: def_id(0, fast_impl),
                    has_clause_param: false,
                },
                fuel,
            )?;
            let cast_fast = expr(&arena, nodes, root, ExprKind::Cast(x_ref, fast_ref), fuel)?;
            let proj_score = expr(
                &arena,
                nodes,
                root,
                ExprKind::Projection(cast_fast, ident("score")),
                fuel,
            )?;
            let call_fast = expr(
                &arena,
                nodes,
                root,
                ExprKind::Application(proj_score, &[]),
                fuel,
            )?;
            let semi_id = nodes.reserve(root, fuel)?;
            let stmts = arena.alloc_expr_slice(vec![Expr {
                hir_id: semi_id,
                kind: ExprKind::Semi(call_fast),
                span: DUMMY_SP,
            }]);
            nodes.register(Node::Expr(&stmts[0]), fuel)?;

            // Result expr: `Item.as(slow_scorer).weight()`
            let item_ref = expr(
                &arena,
                nodes,
                root,
                ExprKind::ResolvedDef {
                    name: Symbol::intern("Item"),
                    def_id: def_id(0, ty_owner),
                    has_clause_param: false,
                },
                fuel,
            )?;
            let slow_ref = expr(
                &arena,
                nodes,
                root,
                ExprKind::ResolvedDef {
                    name: Symbol::intern("slow_scorer"),
                    def_id: def_id(0, slow_impl),
                    has_clause_param: false,
                },
                fuel,
            )?;
            let cast_slow = expr(
                &arena,
                nodes,
                root,
                ExprKind::Cast(item_ref, slow_ref),
                fuel,
            )?;
            let proj_weight = expr(
                &arena,
                nodes,
                root,
                ExprKind::Projection(cast_slow, ident("weight")),
                fuel,
            )?;
            let call_slow = expr(
                &arena,
                nodes,
                root,
                ExprKind::Application(proj_weight, &[]),
                fuel,
            )?;

            let block = arena.alloc_block(hir::Block {
                hir_id: nodes.reserve(root, fuel)?,
                stmts,
                expr: Some(call_slow),
                span: DUMMY_SP,
            });
            nodes.register(Node::Block(block), fuel)?;
            let block_expr = body_root_expr(&arena, nodes, root, ExprKind::Block(block), fuel)?;
            Ok((
                FnSig {
                    params,
                    return_ty: Some(ret),
                    return_bind: None,
                    return_binding: None,
                    modifiers: FnModifiers::default(),
                    clause_params: &[],
                    clause_constraints: &[],
                    span: DUMMY_SP,
                },
                block_expr,
            ))
        },
    )
    .unwrap();

    batch
        .define(ty_info, Some(def_id(0, ty_owner)), None)
        .unwrap();
    batch
        .define(tr_m_info, Some(def_id(0, tr_method)), None)
        .unwrap();
    batch
        .define(tr_s_info, Some(def_id(0, tr_static)), None)
        .unwrap();
    batch
        .define(tr_info, Some(def_id(0, tr_owner)), None)
        .unwrap();
    batch
        .define(am, Some(def_id(0, anon_method)), None)
        .unwrap();
    batch.body(am_bid, am_body).unwrap();
    batch
        .define(as_, Some(def_id(0, anon_static)), None)
        .unwrap();
    batch.body(as_bid, as_body).unwrap();
    batch
        .define(anon_info, Some(def_id(0, anon_impl)), None)
        .unwrap();
    batch
        .define(fm, Some(def_id(0, fast_method)), None)
        .unwrap();
    batch.body(fm_bid, fm_body).unwrap();
    batch
        .define(fs, Some(def_id(0, fast_static)), None)
        .unwrap();
    batch.body(fs_bid, fs_body).unwrap();
    batch
        .define(fast_info, Some(def_id(0, fast_impl)), None)
        .unwrap();
    batch
        .define(sm, Some(def_id(0, slow_method)), None)
        .unwrap();
    batch.body(sm_bid, sm_body).unwrap();
    batch
        .define(ss, Some(def_id(0, slow_static)), None)
        .unwrap();
    batch.body(ss_bid, ss_body).unwrap();
    batch
        .define(slow_info, Some(def_id(0, slow_impl)), None)
        .unwrap();
    batch
        .define(
            caller_assembled.definition,
            Some(def_id(0, caller_fn)),
            None,
        )
        .unwrap();
    batch
        .body(caller_assembled.body_id, caller_assembled.body)
        .unwrap();
    batch.publish(&mut fuel).unwrap();

    add_root_mod(
        &arena,
        &mut package,
        vec![
            ty_owner, tr_owner, anon_impl, fast_impl, slow_impl, caller_fn,
        ],
    );
    // Module layout: Type in mod 2, Trait in mod 3, anonymous impl in mod 2,
    // BOTH named impls in sibling mod 4 (would fail anonymous orphan rule AND
    // would overlap `anon_impl` in global coherence if not excluded!).
    package.package_root_modules.insert(1);
    package.module_parents.insert(2, 1);
    package.module_parents.insert(3, 1);
    package.module_parents.insert(4, 1);
    package.owner_modules.insert(ty_owner, 2);
    package.owner_modules.insert(tr_owner, 3);
    package.owner_modules.insert(anon_impl, 2);
    package.owner_modules.insert(fast_impl, 4);
    package.owner_modules.insert(slow_impl, 4);
    package.set_impl_name(fast_impl, Symbol::intern("fast_scorer"));
    package.set_impl_name(slow_impl, Symbol::intern("slow_scorer"));

    let nir_pkg = elaborate_packages_with_protocols(&package, &pkg_ids(), &Protocols::default())
        .expect("named impls in sibling module should elaborate cleanly without overlap");

    let anon_decl = decl_id(100, anon_impl);
    let fast_decl = decl_id(100, fast_impl);
    let slow_decl = decl_id(100, slow_impl);
    let tr_decl = decl_id(100, tr_owner);
    let ty_decl = decl_id(100, ty_owner);

    assert_eq!(nir_pkg.named_implementation(fast_decl), Some("fast_scorer"));
    assert_eq!(nir_pkg.named_implementation(slow_decl), Some("slow_scorer"));
    assert!(!nir_pkg.is_named_implementation(anon_decl));
    assert_eq!(nir_pkg.impl_slot_key(fast_decl), None);
    assert_eq!(nir_pkg.impl_slot_key(slow_decl), None);

    let slot = ImplSlotKey::new(tr_decl, ImplTypeHead::Nominal(ty_decl));
    assert_eq!(nir_pkg.impl_slot_key(anon_decl), Some(slot));
    let anon_candidates = nir_pkg.anonymous_implementations_for_slot(slot);
    assert_eq!(anon_candidates.len(), 1);
    assert_eq!(anon_candidates[0].declaration, anon_decl);

    // Verify `use_named` directly dispatches to `fast_method` and `slow_static`!
    let caller_nir = nir_pkg
        .functions
        .iter()
        .find(|f| f.interface.name == "use_named")
        .expect("caller function elaborated");
    let body_sexp = caller_nir.body.to_string();
    assert!(
        body_sexp.contains(&decl_id(100, fast_method).to_string()),
        "expected direct call to fast_scorer.score in {body_sexp}"
    );
    assert!(
        body_sexp.contains(&decl_id(100, slow_static).to_string()),
        "expected direct call to slow_scorer.weight in {body_sexp}"
    );
}

#[test]
fn named_derive_generates_named_impl_excluded_from_global_slot_and_callable_via_as() {
    let arena = HirArena::new();
    let mut package = Package::new();
    let mut fuel = 10_000;
    let mut batch = DefinitionBatch::new(&mut package);

    let ty_owner = batch.reserve().unwrap();
    let tr_owner = batch.reserve().unwrap();
    let tr_method = batch.reserve().unwrap();
    let deriver_owner = batch.reserve().unwrap();
    let deriver_method = batch.reserve().unwrap();
    let derive_req_owner = batch.reserve().unwrap();
    let caller_fn = batch.reserve().unwrap();

    let ty_info = make_empty_struct(&arena, ty_owner, "Point", &mut fuel);
    let tr_m_info = make_i32_method_decl(&arena, tr_method, "hash", true, &mut fuel);
    let tr_info = assemble_trait(
        &arena,
        tr_owner,
        ident("Hashable"),
        DUMMY_SP,
        &mut fuel,
        |_, _| {
            Ok(TraitDef {
                items: vec![tr_method],
                super_traits: None,
                clause_params: &[],
                clause_constraints: &[],
                comptime_only: false,
            })
        },
    )
    .unwrap();
    let (dm_info, dm_bid, dm_body) =
        make_i32_const_fn(&arena, deriver_method, "hash", true, 99, false, &mut fuel);

    // Build `deriver simple_hash for Hashable { fn hash(self) -> i32 { 99 } }`
    let mut deriver_nodes = DefinitionNodes::new(deriver_owner).unwrap();
    let d_root = deriver_nodes.root();
    let d_trait_ref = expr(
        &arena,
        &mut deriver_nodes,
        d_root,
        ExprKind::ResolvedDef {
            name: Symbol::intern("Hashable"),
            def_id: def_id(0, tr_owner),
            has_clause_param: false,
        },
        &mut fuel,
    )
    .unwrap();
    let d_item_id = deriver_nodes.reserve(d_root, &mut fuel).unwrap();
    let d_stmts = arena.alloc_expr_slice(vec![Expr {
        hir_id: d_item_id,
        kind: ExprKind::Item(deriver_method),
        span: DUMMY_SP,
    }]);
    deriver_nodes
        .register(Node::Expr(&d_stmts[0]), &mut fuel)
        .unwrap();
    let d_block = arena.alloc_block(hir::Block {
        hir_id: deriver_nodes.reserve(d_root, &mut fuel).unwrap(),
        stmts: d_stmts,
        expr: None,
        span: DUMMY_SP,
    });
    deriver_nodes
        .register(Node::Block(d_block), &mut fuel)
        .unwrap();
    let d_body_expr = expr(
        &arena,
        &mut deriver_nodes,
        d_root,
        ExprKind::Block(d_block),
        &mut fuel,
    )
    .unwrap();
    let d_body_id = hir::BodyId {
        hir_id: d_body_expr.hir_id,
    };
    let d_item = arena.alloc_item(Item {
        owner_id: deriver_owner,
        ident: ident("simple_hash"),
        kind: ItemKind::Deriver(DeriverDef {
            trait_ref: d_trait_ref,
            parameters: &[],
            clause_params: &[],
            clause_constraints: &[],
            body: d_body_id,
        }),
        span: DUMMY_SP,
    });
    let deriver_info = deriver_nodes.finish(d_item, &mut fuel).unwrap();
    let deriver_body = hir::Body {
        params: &[],
        value: d_body_expr,
    };

    // Build `derive:my_hash Hashable for Point use simple_hash;`
    let mut req_nodes = DefinitionNodes::new(derive_req_owner).unwrap();
    let r_root = req_nodes.root();
    let r_trait_ref = expr(
        &arena,
        &mut req_nodes,
        r_root,
        ExprKind::ResolvedDef {
            name: Symbol::intern("Hashable"),
            def_id: def_id(0, tr_owner),
            has_clause_param: false,
        },
        &mut fuel,
    )
    .unwrap();
    let r_self_ty = expr(
        &arena,
        &mut req_nodes,
        r_root,
        ExprKind::ResolvedDef {
            name: Symbol::intern("Point"),
            def_id: def_id(0, ty_owner),
            has_clause_param: false,
        },
        &mut fuel,
    )
    .unwrap();
    let r_strategy = expr(
        &arena,
        &mut req_nodes,
        r_root,
        ExprKind::ResolvedDef {
            name: Symbol::intern("simple_hash"),
            def_id: def_id(0, deriver_owner),
            has_clause_param: false,
        },
        &mut fuel,
    )
    .unwrap();
    let r_item = arena.alloc_item(Item {
        owner_id: derive_req_owner,
        ident: ident("my_hash"),
        kind: ItemKind::Derive(DeriveRequest {
            phase: ImplementationPhase::Runtime,
            targets: arena.alloc_derive_target_slice([hir::item::DeriveTarget {
                trait_ref: r_trait_ref,
                strategy: Some(r_strategy),
            }]),
            self_ty: r_self_ty,
            clause_params: &[],
            clause_constraints: &[],
        }),
        span: DUMMY_SP,
    });
    let req_info = req_nodes.finish(r_item, &mut fuel).unwrap();

    // Caller: `fn call_derived(p: Point) -> i32 { p.as(my_hash).hash() }`
    let caller_assembled = assemble_function(
        &arena,
        caller_fn,
        ident("call_derived"),
        DUMMY_SP,
        &mut fuel,
        |nodes, fuel| {
            let root = nodes.root();
            let param_id = nodes.reserve(root, fuel)?;
            let param_ty = expr(
                &arena,
                nodes,
                param_id,
                ExprKind::ResolvedDef {
                    name: Symbol::intern("Point"),
                    def_id: def_id(0, ty_owner),
                    has_clause_param: false,
                },
                fuel,
            )?;
            let params = arena.alloc_fn_param_slice(vec![FnParam {
                template_annotation: None,
                hir_id: param_id,
                name: ident("p"),
                index: 0,
                ty: TyParam {
                    hir_id: param_id,
                    flags: 0,
                    kind: TyParamKind::Positional(param_ty),
                    span: DUMMY_SP,
                },
                span: DUMMY_SP,
            }]);
            let ret = expr(
                &arena,
                nodes,
                root,
                ExprKind::Builtin(Symbol::intern("i32")),
                fuel,
            )?;
            let p_ref = expr(
                &arena,
                nodes,
                root,
                ExprKind::ResolvedFnParam(Symbol::intern("p"), param_id),
                fuel,
            )?;
            let req_ref = expr(
                &arena,
                nodes,
                root,
                ExprKind::ResolvedDef {
                    name: Symbol::intern("my_hash"),
                    def_id: def_id(0, derive_req_owner),
                    has_clause_param: false,
                },
                fuel,
            )?;
            let cast_expr = expr(&arena, nodes, root, ExprKind::Cast(p_ref, req_ref), fuel)?;
            let proj = expr(
                &arena,
                nodes,
                root,
                ExprKind::Projection(cast_expr, ident("hash")),
                fuel,
            )?;
            let call = body_root_expr(&arena, nodes, root, ExprKind::Application(proj, &[]), fuel)?;
            Ok((
                FnSig {
                    params,
                    return_ty: Some(ret),
                    return_bind: None,
                    return_binding: None,
                    modifiers: FnModifiers::default(),
                    clause_params: &[],
                    clause_constraints: &[],
                    span: DUMMY_SP,
                },
                call,
            ))
        },
    )
    .unwrap();

    batch
        .define(ty_info, Some(def_id(0, ty_owner)), None)
        .unwrap();
    batch
        .define(tr_m_info, Some(def_id(0, tr_method)), None)
        .unwrap();
    batch
        .define(tr_info, Some(def_id(0, tr_owner)), None)
        .unwrap();
    batch
        .define(dm_info, Some(def_id(0, deriver_method)), None)
        .unwrap();
    batch.body(dm_bid, dm_body).unwrap();
    batch
        .define(deriver_info, Some(def_id(0, deriver_owner)), None)
        .unwrap();
    batch.body(d_body_id, deriver_body).unwrap();
    batch
        .define(req_info, Some(def_id(0, derive_req_owner)), None)
        .unwrap();
    batch
        .define(
            caller_assembled.definition,
            Some(def_id(0, caller_fn)),
            None,
        )
        .unwrap();
    batch
        .body(caller_assembled.body_id, caller_assembled.body)
        .unwrap();
    batch.publish(&mut fuel).unwrap();

    add_root_mod(
        &arena,
        &mut package,
        vec![
            ty_owner,
            tr_owner,
            deriver_owner,
            derive_req_owner,
            caller_fn,
        ],
    );
    // Put `derive:my_hash` in sibling module 4 (package-level orphan rule OK!).
    package.package_root_modules.insert(1);
    package.module_parents.insert(2, 1);
    package.module_parents.insert(3, 1);
    package.module_parents.insert(4, 1);
    package.owner_modules.insert(ty_owner, 2);
    package.owner_modules.insert(tr_owner, 3);
    package.owner_modules.insert(derive_req_owner, 4);
    package.set_derive_name(derive_req_owner, Symbol::intern("my_hash"));
    package
        .pending_semantics
        .push((DUMMY_SP, "derivation expansion".into()));

    let nir_pkg = elaborate_packages_with_protocols(&package, &pkg_ids(), &Protocols::default())
        .expect("named derive:my_hash should expand and dispatch via .as(my_hash)");

    let derived_decl = decl_id(100, derive_req_owner);
    assert_eq!(nir_pkg.named_implementation(derived_decl), Some("my_hash"));
    assert!(nir_pkg.impl_slot_keys.is_empty());
    assert!(
        nir_pkg
            .functions
            .iter()
            .any(|f| f.interface.name == "call_derived")
    );
}

#[test]
fn open_fn_candidate_module_subtree_locality() {
    let run_open_fn_case = |base_mod: u32, arm_mod: u32| -> Result<(), String> {
        let arena = HirArena::new();
        let mut package = Package::new();
        let mut fuel = 10_000;
        let mut batch = DefinitionBatch::new(&mut package);

        let base_owner = batch.reserve().unwrap();
        let arm_owner = batch.reserve().unwrap();

        // `fn dispatch(x: bool) -> i32;`
        let base_info = assemble_function_declaration(
            &arena,
            base_owner,
            ident("dispatch"),
            DUMMY_SP,
            &mut fuel,
            |nodes, fuel| {
                let root = nodes.root();
                let p_id = nodes.reserve(root, fuel)?;
                let p_ty = expr(
                    &arena,
                    nodes,
                    p_id,
                    ExprKind::Builtin(Symbol::intern("bool")),
                    fuel,
                )?;
                let params = arena.alloc_fn_param_slice(vec![FnParam {
                    template_annotation: None,
                    hir_id: p_id,
                    name: ident("x"),
                    index: 0,
                    ty: TyParam {
                        hir_id: p_id,
                        flags: 0,
                        kind: TyParamKind::Positional(p_ty),
                        span: DUMMY_SP,
                    },
                    span: DUMMY_SP,
                }]);
                let ret = expr(
                    &arena,
                    nodes,
                    root,
                    ExprKind::Builtin(Symbol::intern("i32")),
                    fuel,
                )?;
                Ok(FnSig {
                    params,
                    return_ty: Some(ret),
                    return_bind: None,
                    return_binding: None,
                    modifiers: FnModifiers::default(),
                    clause_params: &[],
                    clause_constraints: &[],
                    span: DUMMY_SP,
                })
            },
        )
        .unwrap();

        // Arm: `fn dispatch(case _) -> i32 { 1 }`
        let arm_assembled = assemble_function(
            &arena,
            arm_owner,
            ident("dispatch"),
            DUMMY_SP,
            &mut fuel,
            |nodes, fuel| {
                let root = nodes.root();
                let p_id = nodes.reserve(root, fuel)?;
                let pat = arena.alloc_pattern(Pattern {
                    hir_id: nodes.reserve(p_id, fuel)?,
                    kind: PatternKind::Wild,
                    span: DUMMY_SP,
                });
                nodes.register(Node::Pattern(pat), fuel)?;
                let params = arena.alloc_fn_param_slice(vec![FnParam {
                    template_annotation: None,
                    hir_id: p_id,
                    name: ident("_"),
                    index: 0,
                    ty: TyParam {
                        hir_id: p_id,
                        flags: 0,
                        kind: TyParamKind::Case(pat),
                        span: DUMMY_SP,
                    },
                    span: DUMMY_SP,
                }]);
                let ret = expr(
                    &arena,
                    nodes,
                    root,
                    ExprKind::Builtin(Symbol::intern("i32")),
                    fuel,
                )?;
                let body = body_root_expr(
                    &arena,
                    nodes,
                    root,
                    ExprKind::Lit(Lit {
                        kind: LitKind::Integer("1".into()),
                        span: DUMMY_SP,
                    }),
                    fuel,
                )?;
                Ok((
                    FnSig {
                        params,
                        return_ty: Some(ret),
                        return_bind: None,
                        return_binding: None,
                        modifiers: FnModifiers::default(),
                        clause_params: &[],
                        clause_constraints: &[],
                        span: DUMMY_SP,
                    },
                    body,
                ))
            },
        )
        .unwrap();

        batch
            .define(base_info, Some(def_id(0, base_owner)), None)
            .unwrap();
        batch
            .define(arm_assembled.definition, Some(def_id(0, arm_owner)), None)
            .unwrap();
        batch
            .body(arm_assembled.body_id, arm_assembled.body)
            .unwrap();
        batch.publish(&mut fuel).unwrap();

        add_root_mod(&arena, &mut package, vec![base_owner, arm_owner]);
        package.pattern_fn_arms.push(PatternFnArm {
            target: def_id(0, base_owner),
            arm: arm_owner,
            span: DUMMY_SP,
        });
        package.package_root_modules.insert(1);
        package.module_parents.insert(2, 1);
        package.module_parents.insert(3, 2);
        package.module_parents.insert(4, 1);
        package.owner_modules.insert(base_owner, base_mod);
        package
            .pattern_fn_arm_modules
            .insert(HirId::new(arm_owner, ItemLocalId::new(0)), arm_mod);

        elaborate_packages_with_protocols(&package, &pkg_ids(), &Protocols::default())
            .map(|_| ())
            .map_err(|e| e.message)
    };

    // Same module -> OK.
    assert!(run_open_fn_case(2, 2).is_ok());
    // Non-root submodule -> OK.
    assert!(run_open_fn_case(2, 3).is_ok());
    // Sibling module -> REJECTED!
    let sibling_err = run_open_fn_case(2, 4).unwrap_err();
    assert!(
        sibling_err.contains("open fn candidate arm"),
        "unexpected error: {sibling_err}"
    );
    // Package-root downward diffusion -> REJECTED!
    let root_err = run_open_fn_case(1, 2).unwrap_err();
    assert!(
        root_err.contains("open fn candidate arm"),
        "unexpected error: {root_err}"
    );
}

#[test]
fn public_interface_self_containment_rejects_placeholder_signatures() {
    let arena = HirArena::new();
    let mut package = Package::new();
    let mut fuel = 10_000;
    let mut batch = DefinitionBatch::new(&mut package);

    let pub_fn = batch.reserve().unwrap();
    let assembled = assemble_function(
        &arena,
        pub_fn,
        ident("leaked_ret"),
        DUMMY_SP,
        &mut fuel,
        |nodes, fuel| {
            let root = nodes.root();
            let ret = expr(&arena, nodes, root, ExprKind::TyPlaceholder, fuel)?;
            let body = body_root_expr(
                &arena,
                nodes,
                root,
                ExprKind::Lit(Lit {
                    kind: LitKind::Integer("1".into()),
                    span: DUMMY_SP,
                }),
                fuel,
            )?;
            Ok((
                FnSig {
                    params: &[],
                    return_ty: Some(ret),
                    return_bind: None,
                    return_binding: None,
                    modifiers: FnModifiers::default(),
                    clause_params: &[],
                    clause_constraints: &[],
                    span: DUMMY_SP,
                },
                body,
            ))
        },
    )
    .unwrap();
    batch
        .define(assembled.definition, Some(def_id(0, pub_fn)), None)
        .unwrap();
    batch.body(assembled.body_id, assembled.body).unwrap();
    batch.publish(&mut fuel).unwrap();
    add_root_mod(&arena, &mut package, vec![pub_fn]);
    package.mark_public(pub_fn);

    let err = elaborate_packages_with_protocols(&package, &pkg_ids(), &Protocols::default())
        .expect_err("pub fn with placeholder return type must be rejected");
    assert!(
        err.message.contains("explicit return type") && err.message.contains("public interfaces"),
        "unexpected error: {}",
        err.message
    );
}

#[test]
fn stage5_hir_change_set_early_cutoff_build_keys_and_work_arena_scope() {
    fn build_pkg<'a>(
        arena: &'a HirArena,
        pub_val: i32,
        ct_val: i32,
        pub_ret_ty: &str,
    ) -> (Package<'a>, OwnerId, OwnerId) {
        let mut package = Package::new();
        let mut fuel = 10_000;
        let mut batch = DefinitionBatch::new(&mut package);
        let pub_fn = batch.reserve().unwrap();
        let ct_fn = batch.reserve().unwrap();
        let mode_const = batch.reserve().unwrap();
        let mode_reader = batch.reserve().unwrap();

        // `pub fn opaque_api() -> <pub_ret_ty> { <pub_val> }`
        let pub_assembled = assemble_function(
            arena,
            pub_fn,
            ident("opaque_api"),
            DUMMY_SP,
            &mut fuel,
            |nodes, fuel| {
                let root = nodes.root();
                let ret = expr(
                    arena,
                    nodes,
                    root,
                    ExprKind::Builtin(Symbol::intern(pub_ret_ty)),
                    fuel,
                )?;
                let body = body_root_expr(
                    arena,
                    nodes,
                    root,
                    ExprKind::Lit(Lit {
                        kind: LitKind::Integer(pub_val.to_string()),
                        span: DUMMY_SP,
                    }),
                    fuel,
                )?;
                Ok((
                    FnSig {
                        params: &[],
                        return_ty: Some(ret),
                        return_bind: None,
                        return_binding: None,
                        modifiers: FnModifiers::default(),
                        clause_params: &[],
                        clause_constraints: &[],
                        span: DUMMY_SP,
                    },
                    body,
                ))
            },
        )
        .unwrap();

        // `pure comptime fn transparent_ct() -> i32 { <ct_val> }`
        let (ct_info, ct_bid, ct_body) = make_i32_const_fn(
            arena,
            ct_fn,
            "transparent_ct",
            false,
            ct_val,
            true,
            &mut fuel,
        );

        // `const BUILD_MODE: Symbol = .build_mode'builtin;`
        let mode_const_info = assemble_constant(
            arena,
            mode_const,
            ident("BUILD_MODE"),
            DUMMY_SP,
            &mut fuel,
            |nodes, fuel| {
                let root = nodes.root();
                let ty = expr(
                    arena,
                    nodes,
                    root,
                    ExprKind::Builtin(Symbol::intern("Symbol")),
                    fuel,
                )?;
                let init = expr(
                    arena,
                    nodes,
                    root,
                    ExprKind::Builtin(Symbol::intern("build_mode")),
                    fuel,
                )?;
                Ok((ty, init))
            },
        )
        .unwrap();

        // `fn read_mode() -> Symbol { BUILD_MODE }`
        let reader_assembled = assemble_function(
            arena,
            mode_reader,
            ident("read_mode"),
            DUMMY_SP,
            &mut fuel,
            |nodes, fuel| {
                let root = nodes.root();
                let ret = expr(
                    arena,
                    nodes,
                    root,
                    ExprKind::Builtin(Symbol::intern("Symbol")),
                    fuel,
                )?;
                let body = body_root_expr(
                    arena,
                    nodes,
                    root,
                    ExprKind::ResolvedDef {
                        name: Symbol::intern("BUILD_MODE"),
                        def_id: def_id(0, mode_const),
                        has_clause_param: false,
                    },
                    fuel,
                )?;
                Ok((
                    FnSig {
                        params: &[],
                        return_ty: Some(ret),
                        return_bind: None,
                        return_binding: None,
                        modifiers: FnModifiers {
                            is_comptime: true,
                            is_pure: true,
                            ..Default::default()
                        },
                        clause_params: &[],
                        clause_constraints: &[],
                        span: DUMMY_SP,
                    },
                    body,
                ))
            },
        )
        .unwrap();

        batch
            .define(pub_assembled.definition, Some(def_id(0, pub_fn)), None)
            .unwrap();
        batch
            .body(pub_assembled.body_id, pub_assembled.body)
            .unwrap();
        batch.define(ct_info, Some(def_id(0, ct_fn)), None).unwrap();
        batch.body(ct_bid, ct_body).unwrap();
        batch
            .define(mode_const_info, Some(def_id(0, mode_const)), None)
            .unwrap();
        batch
            .define(
                reader_assembled.definition,
                Some(def_id(0, mode_reader)),
                None,
            )
            .unwrap();
        batch
            .body(reader_assembled.body_id, reader_assembled.body)
            .unwrap();
        batch.publish(&mut fuel).unwrap();
        add_root_mod(
            arena,
            &mut package,
            vec![pub_fn, ct_fn, mode_const, mode_reader],
        );
        package.mark_public(pub_fn);
        (package, pub_fn, ct_fn)
    }

    let arena = HirArena::new();
    let (pkg_v1, pub_fn, ct_fn) = build_pkg(&arena, 1, 10, "i32");
    let (pkg_v2_opaque_body, _, _) = build_pkg(&arena, 2, 10, "i32");
    let (pkg_v3_transparent_body, _, _) = build_pkg(&arena, 1, 20, "i32");
    let (pkg_v4_header, _, _) = build_pkg(&arena, 1, 10, "i64");

    let ids = pkg_ids();
    let h1 = compute_package_item_hashes(&pkg_v1, &ids);
    let h2 = compute_package_item_hashes(&pkg_v2_opaque_body, &ids);
    let h3 = compute_package_item_hashes(&pkg_v3_transparent_body, &ids);
    let h4 = compute_package_item_hashes(&pkg_v4_header, &ids);

    let pub_decl = decl_id(100, pub_fn);
    let ct_decl = decl_id(100, ct_fn);

    // 1. Editing opaque `pub fn` body -> OpaqueBodyChanged (strong Early Cutoff; downstream stays Clean!).
    let diff_opaque = diff_hir_changes(&h1, &h2);
    assert_eq!(
        diff_opaque.classify(pub_decl),
        Some(HirChangeKind::OpaqueBodyChanged)
    );
    assert!(diff_opaque.triggers_strong_cutoff(pub_decl));
    assert!(!diff_opaque.pushes_maybe_dirty(pub_decl));
    assert!(diff_opaque.to_string().contains("(opaque-body-changed"));

    let engine = PushPullEngine::new();
    let pub_slot = SlotKey::ItemHeader {
        def_id: nir::declaration_slot_id(pub_decl),
    };
    let ct_slot = SlotKey::ItemHeader {
        def_id: nir::declaration_slot_id(ct_decl),
    };
    let downstream_slot = SlotKey::ItemBody { def_id: 9999 };
    engine.set_input(pub_slot.clone(), 1u32, [1u8; 32]);
    engine.set_input(ct_slot.clone(), 2u32, [2u8; 32]);
    let pub_slot_dep = pub_slot.clone();
    let ct_slot_dep = ct_slot.clone();
    engine.register_provider(downstream_slot.clone(), move |eng| {
        let (a, _) = eng.get::<u32>(&pub_slot_dep)?;
        let (b, _) = eng.get::<u32>(&ct_slot_dep)?;
        Ok((a + b, [3u8; 32]))
    });
    assert_eq!(engine.get::<u32>(&downstream_slot).unwrap().0, 3);
    assert_eq!(engine.node_state(&downstream_slot), Some(NodeState::Clean));

    let slot_for = |id: DeclarationId| SlotKey::ItemHeader {
        def_id: nir::declaration_slot_id(id),
    };
    diff_opaque.apply_to_push_pull(&engine, slot_for);
    assert_eq!(engine.node_state(&downstream_slot), Some(NodeState::Clean));

    // 2. Editing transparent `comptime fn` body -> TransparentBodyChanged (pushes MaybeDirty).
    let diff_transparent = diff_hir_changes(&h1, &h3);
    assert_eq!(
        diff_transparent.classify(ct_decl),
        Some(HirChangeKind::TransparentBodyChanged)
    );
    assert!(diff_transparent.pushes_maybe_dirty(ct_decl));
    assert!(
        diff_transparent
            .to_string()
            .contains("(transparent-body-changed")
    );
    assert!(HirChangeSet::secondary_cutoff_matches([7u8; 32], [7u8; 32]));
    assert!(!HirChangeSet::secondary_cutoff_matches(
        [7u8; 32], [8u8; 32]
    ));
    diff_transparent.apply_to_push_pull(&engine, slot_for);
    assert_eq!(
        engine.node_state(&downstream_slot),
        Some(NodeState::MaybeDirty)
    );

    // 3. Editing `pub fn` signature -> HeaderChanged.
    let diff_header = diff_hir_changes(&h1, &h4);
    assert_eq!(
        diff_header.classify(pub_decl),
        Some(HirChangeKind::HeaderChanged)
    );
    assert!(diff_header.pushes_maybe_dirty(pub_decl));

    // 4. Elaborating `pkg_v1` records `item_hashes`, fine-grained `build.*` keys,
    //    and enters/releases per-body `WorkArenaScope` frames cleanly!
    WorkArenaScope::reset_stats();
    let mut protocols = Protocols::default();
    protocols.build_modes.insert(100, "debug".into());
    let incremental = IncrementalOptions {
        record_upstream_packages: BTreeSet::from([100]),
        ..IncrementalOptions::default()
    };
    let (_nir_pkg, cached) =
        elaborate_packages_incremental_with_cache(&pkg_v1, &ids, &protocols, None, &incremental)
            .expect("elaboration with build_mode and incremental recording should succeed");

    let cached = cached.expect("recorded CachedUpstreamBodies");
    assert!(cached.item_hashes.contains_key(&pub_decl));
    assert!(cached.item_hashes.contains_key(&ct_decl));
    assert!(
        cached.tracked_build_keys.contains("build.mode"),
        "expected build.mode in {:?}",
        cached.tracked_build_keys
    );
    assert!(
        cached.tracked_build_keys.contains("build.mode:100"),
        "expected build.mode:100 in {:?}",
        cached.tracked_build_keys
    );

    let arena_stats = WorkArenaScope::stats();
    assert!(
        arena_stats.scopes_entered >= 2,
        "expected per-function WorkArenaScope entries, got {arena_stats}"
    );
    assert_eq!(arena_stats.scopes_entered, arena_stats.scopes_released);
    assert_eq!(arena_stats.current_depth, 0);
}
