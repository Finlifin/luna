use hir::common::{Arg, FnParam, PathSegment, TyParam, TyParamKind};
use hir::hash::{BodyTransparency, format_package_hashes, hash_item, hash_package_items};
use hir::item::FnModifiers;
use hir::*;
use rustc_span::{BytePos, Span};
use symbol::{DefId, PathAnchor};

fn span(lo: u32, hi: u32) -> Span {
    Span::new(BytePos(lo), BytePos(hi))
}

fn ident(name: &str, lo: u32) -> Ident {
    Ident::new(name, span(lo, lo + name.len() as u32))
}

fn def(pkg: u32, index: u32) -> DefId {
    DefId { pkg, index }
}

fn insert_item<'hir>(
    package: &mut Package<'hir>,
    arena: &'hir HirArena,
    owner: OwnerId,
    name: &str,
    kind: ItemKind<'hir>,
    sp: Span,
) {
    let item = arena.alloc_item(Item {
        owner_id: owner,
        ident: Ident::new(name, sp),
        kind,
        span: sp,
    });
    package.insert_owner(
        owner,
        OwnerInfo {
            node: OwnerNode::Item(item),
            nodes: OwnerNodes::new(),
        },
    );
}

#[test]
fn module_provenance_enforces_non_root_subtree_locality() {
    let mut pkg = Package::new();
    let root_mod = 1u32; // lib.fl
    let vec_mod = 2u32; // vec/mod.fl
    let iter_mod = 3u32; // vec/iter.fl
    let iter_sub_mod = 4u32; // vec/iter/sub.fl
    let map_mod = 5u32; // map/mod.fl

    pkg.package_root_modules.insert(root_mod);
    pkg.module_parents.insert(vec_mod, root_mod);
    pkg.module_parents.insert(iter_mod, vec_mod);
    pkg.module_parents.insert(iter_sub_mod, iter_mod);
    pkg.module_parents.insert(map_mod, root_mod);

    // Same module is always allowed, including package root.
    assert!(pkg.is_in_non_root_module_subtree(root_mod, root_mod));
    assert!(pkg.is_in_non_root_module_subtree(vec_mod, vec_mod));

    // Package root MUST NOT diffuse downward to submodules!
    assert!(!pkg.is_in_non_root_module_subtree(vec_mod, root_mod));
    assert!(!pkg.is_in_non_root_module_subtree(iter_mod, root_mod));
    assert!(!pkg.is_in_non_root_module_subtree(iter_sub_mod, root_mod));

    // Non-root module diffuses downward to direct and transitive submodules.
    assert!(pkg.is_in_non_root_module_subtree(iter_mod, vec_mod));
    assert!(pkg.is_in_non_root_module_subtree(iter_sub_mod, vec_mod));
    assert!(pkg.is_in_non_root_module_subtree(iter_sub_mod, iter_mod));

    // Parent and sibling modules are NOT in vec_mod's subtree.
    assert!(!pkg.is_in_non_root_module_subtree(root_mod, vec_mod));
    assert!(!pkg.is_in_non_root_module_subtree(map_mod, vec_mod));
    assert!(!pkg.is_in_non_root_module_subtree(vec_mod, iter_mod));

    // Owner-level helper checks.
    let o_root_ty = pkg.alloc_owner_id();
    let o_vec_ty = pkg.alloc_owner_id();
    let o_iter_impl = pkg.alloc_owner_id();
    let o_map_impl = pkg.alloc_owner_id();
    pkg.owner_modules.insert(o_root_ty, root_mod);
    pkg.owner_modules.insert(o_vec_ty, vec_mod);
    pkg.owner_modules.insert(o_iter_impl, iter_mod);
    pkg.owner_modules.insert(o_map_impl, map_mod);

    assert!(pkg.is_same_or_non_root_submodule(o_iter_impl, o_vec_ty));
    assert!(!pkg.is_same_or_non_root_submodule(o_iter_impl, o_root_ty));
    assert!(!pkg.is_same_or_non_root_submodule(o_map_impl, o_vec_ty));

    // Named impl / derive DOD tables + pattern_fn_arm_modules.
    pkg.set_impl_name(o_iter_impl, Symbol::intern("sort_for_ord_vec"));
    pkg.set_derive_name(o_map_impl, Symbol::intern("debug_map"));
    pkg.pattern_fn_arm_modules
        .insert(HirId::make_owner(o_iter_impl), iter_mod);
    assert_eq!(
        pkg.impl_name(o_iter_impl),
        Some(Symbol::intern("sort_for_ord_vec"))
    );
    assert_eq!(
        pkg.derive_name(o_map_impl),
        Some(Symbol::intern("debug_map"))
    );

    let dump = pkg.dump_to_lisp();
    assert!(dump.contains("(named-impls (named-impl (owner-id 2) \"sort_for_ord_vec\"))"));
    assert!(dump.contains("(named-derives (named-derive (owner-id 3) \"debug_map\"))"));
    assert!(dump.contains("(package-root-modules 1)"));
    assert!(dump.contains("(pattern-fn-arm-modules (arm-module (hir-id (owner 2) (local 0)) 3))"));

    // Guard against cyclic module_parents.
    pkg.module_parents.insert(90, 91);
    pkg.module_parents.insert(91, 90);
    assert!(!pkg.is_in_non_root_module_subtree(90, vec_mod));
}

fn build_fn_package<'hir>(
    arena: &'hir HirArena,
    span_offset: u32,
    local_id_offset: u32,
    use_multi_segment_path: bool,
    alias_spelling: &str,
    body_addend: &str,
) -> (Package<'hir>, OwnerId) {
    let mut pkg = Package::new();
    let owner = pkg.alloc_owner_id();
    pkg.bind_definition(def(1, 10), owner);
    pkg.mark_public(owner);

    let ty_def = def(2, 42);
    let helper_def = def(2, 99);

    let make_ty_expr = |local: u32, sp_lo: u32| -> &'hir Expr<'hir> {
        let segs: &'hir [PathSegment<'hir>] = if use_multi_segment_path {
            arena.alloc_path_segment_slice([
                PathSegment {
                    ident: ident("pkg_mod", sp_lo),
                    args: &[],
                },
                PathSegment {
                    ident: ident("RealType", sp_lo + 8),
                    args: &[],
                },
            ])
        } else {
            arena.alloc_path_segment_slice([PathSegment {
                ident: ident(alias_spelling, sp_lo),
                args: &[],
            }])
        };
        arena.alloc_expr(Expr {
            hir_id: HirId::new(owner, ItemLocalId::new(local + local_id_offset)),
            kind: ExprKind::Path(Path {
                anchor: if use_multi_segment_path {
                    PathAnchor::Package
                } else {
                    PathAnchor::Local
                },
                segments: segs,
                span: span(sp_lo, sp_lo + 10),
                res: Some(ty_def),
            }),
            span: span(sp_lo, sp_lo + 10),
        })
    };

    let param_hir_id = HirId::new(owner, ItemLocalId::new(1 + local_id_offset));
    let param_ty_expr = make_ty_expr(2, 20 + span_offset);
    let ret_ty_expr = make_ty_expr(3, 40 + span_offset);

    let fn_params = arena.alloc_fn_param_slice([FnParam {
        template_annotation: None,
        hir_id: param_hir_id,
        name: ident("x", 15 + span_offset),
        index: 0,
        ty: TyParam::new(
            HirId::new(owner, ItemLocalId::new(4 + local_id_offset)),
            TyParamKind::Positional(param_ty_expr),
            span(20 + span_offset, 30 + span_offset),
        ),
        span: span(15 + span_offset, 30 + span_offset),
    }]);

    let sig = FnSig {
        params: fn_params,
        return_ty: Some(ret_ty_expr),
        return_bind: None,
        return_binding: None,
        modifiers: FnModifiers::default(),
        clause_params: &[],
        clause_constraints: &[],
        span: span(span_offset, 50 + span_offset),
    };

    let body_id = BodyId::new(HirId::make_owner(owner));
    let lhs = arena.alloc_expr(Expr {
        hir_id: HirId::new(owner, ItemLocalId::new(10 + local_id_offset)),
        kind: ExprKind::ResolvedFnParam(Symbol::intern("x"), param_hir_id),
        span: span(60 + span_offset, 61 + span_offset),
    });
    let helper_ref = arena.alloc_expr(Expr {
        hir_id: HirId::new(owner, ItemLocalId::new(11 + local_id_offset)),
        kind: ExprKind::ResolvedDef {
            name: Symbol::intern(alias_spelling),
            has_clause_param: false,
            def_id: helper_def,
        },
        span: span(65 + span_offset, 75 + span_offset),
    });
    let lit = arena.alloc_expr(Expr {
        hir_id: HirId::new(owner, ItemLocalId::new(12 + local_id_offset)),
        kind: ExprKind::Lit(Lit {
            kind: LitKind::Integer(body_addend.to_string()),
            span: span(76 + span_offset, 77 + span_offset),
        }),
        span: span(76 + span_offset, 77 + span_offset),
    });
    let call_args = arena.alloc_arg_slice([Arg::Positional(lit)]);
    let rhs = arena.alloc_expr(Expr {
        hir_id: HirId::new(owner, ItemLocalId::new(13 + local_id_offset)),
        kind: ExprKind::Application(helper_ref, call_args),
        span: span(65 + span_offset, 78 + span_offset),
    });
    let body_expr = arena.alloc_expr(Expr {
        hir_id: HirId::new(owner, ItemLocalId::new(14 + local_id_offset)),
        kind: ExprKind::Binary(BinOp::Add, lhs, rhs),
        span: span(60 + span_offset, 78 + span_offset),
    });

    let body_params = arena.alloc_param_slice([BodyParam::from_fn_param(&fn_params[0])]);
    pkg.insert_body(
        body_id,
        Body {
            params: body_params,
            value: body_expr,
        },
    );
    insert_item(
        &mut pkg,
        arena,
        owner,
        "compute",
        ItemKind::Fn(sig, body_id),
        span(span_offset, 80 + span_offset),
    );
    (pkg, owner)
}

#[test]
fn stage5_hir_hash_is_invariant_to_spans_hir_ids_and_import_aliases() {
    let arena = HirArena::new();

    let (pkg_base, owner_base) = build_fn_package(&arena, 0, 0, false, "ShortAlias", "1");
    let (pkg_shifted_spans_and_ids, owner_shifted) =
        build_fn_package(&arena, 500, 1000, true, "RenamedImportAlias", "1");
    let (pkg_body_changed, owner_body_changed) =
        build_fn_package(&arena, 0, 0, false, "ShortAlias", "2");

    let h_base = hash_item(&pkg_base, owner_base).unwrap();
    let h_shifted = hash_item(&pkg_shifted_spans_and_ids, owner_shifted).unwrap();
    let h_body_changed = hash_item(&pkg_body_changed, owner_body_changed).unwrap();

    // Ordinary non-generic pub fn is Opaque.
    assert_eq!(h_base.transparency, BodyTransparency::Opaque);

    // Shifted spans + shifted HirIds + different import alias spelling produce
    // bit-identical header_hash and body_hash!
    assert_eq!(h_base.header_hash, h_shifted.header_hash);
    assert_eq!(h_base.body_hash, h_shifted.body_hash);

    // Body-only edit keeps header_hash bit-identical while changing body_hash!
    assert_eq!(h_base.header_hash, h_body_changed.header_hash);
    assert_ne!(h_base.body_hash, h_body_changed.body_hash);

    // Deterministic S-expression formatting.
    let sexp = h_base.to_string();
    assert!(sexp.starts_with("(hir-item-hash (transparency opaque) (header \""));
    let pkg_hashes = hash_package_items(&pkg_base);
    assert_eq!(pkg_hashes.len(), 1);
    let pkg_sexp = format_package_hashes(&pkg_hashes);
    assert!(pkg_sexp.starts_with("(hir-package-hashes (entry (owner-id 0) (hir-item-hash "));
}

#[test]
fn stage5_hir_hash_classifies_opaque_vs_transparent_and_isolates_impl_method_bodies() {
    let arena = HirArena::new();
    let mut pkg = Package::new();

    let unit_expr = arena.alloc_expr(Expr {
        hir_id: HirId::INVALID,
        kind: ExprKind::Unit,
        span: span(0, 2),
    });
    let lit_1 = arena.alloc_expr(Expr {
        hir_id: HirId::INVALID,
        kind: ExprKind::Lit(Lit {
            kind: LitKind::Integer("1".into()),
            span: span(0, 1),
        }),
        span: span(0, 1),
    });
    let lit_2 = arena.alloc_expr(Expr {
        hir_id: HirId::INVALID,
        kind: ExprKind::Lit(Lit {
            kind: LitKind::Integer("2".into()),
            span: span(0, 1),
        }),
        span: span(0, 1),
    });

    fn add_fn<'hir>(
        pkg: &mut Package<'hir>,
        arena: &'hir HirArena,
        unit_expr: &'hir Expr<'hir>,
        name: &str,
        is_pub: bool,
        modifiers: FnModifiers,
        clause_params: &[ClauseParam<'hir>],
        body_val: &'hir Expr<'hir>,
    ) -> OwnerId {
        let owner = pkg.alloc_owner_id();
        if is_pub {
            pkg.mark_public(owner);
        }
        let body_id = BodyId::new(HirId::make_owner(owner));
        pkg.insert_body(
            body_id,
            Body {
                params: &[],
                value: body_val,
            },
        );
        let sig = FnSig {
            params: &[],
            return_ty: Some(unit_expr),
            return_bind: None,
            return_binding: None,
            modifiers,
            clause_params: arena.alloc_clause_param_slice(clause_params.iter().cloned()),
            clause_constraints: &[],
            span: span(0, 10),
        };
        insert_item(
            pkg,
            arena,
            owner,
            name,
            ItemKind::Fn(sig, body_id),
            span(0, 10),
        );
        owner
    }

    let pub_fn = add_fn(
        &mut pkg,
        &arena,
        unit_expr,
        "pub_fn",
        true,
        FnModifiers::default(),
        &[],
        lit_1,
    );
    let priv_fn = add_fn(
        &mut pkg,
        &arena,
        unit_expr,
        "priv_fn",
        false,
        FnModifiers::default(),
        &[],
        lit_1,
    );
    let comptime_fn = add_fn(
        &mut pkg,
        &arena,
        unit_expr,
        "ct_fn",
        true,
        FnModifiers {
            is_comptime: true,
            ..Default::default()
        },
        &[],
        lit_1,
    );
    let quote_fn = add_fn(
        &mut pkg,
        &arena,
        unit_expr,
        "q_fn",
        true,
        FnModifiers {
            is_quote: true,
            ..Default::default()
        },
        &[],
        lit_1,
    );
    let inline_fn = add_fn(
        &mut pkg,
        &arena,
        unit_expr,
        "in_fn",
        true,
        FnModifiers {
            is_inline: true,
            ..Default::default()
        },
        &[],
        lit_1,
    );
    let clause = [ClauseParam {
        hir_id: HirId::INVALID,
        definition: Some(def(1, 500)),
        name: ident("T", 0),
        kind: ClauseParamKind::Type(ident("T", 0)),
        span: span(0, 1),
    }];
    let generic_fn = add_fn(
        &mut pkg,
        &arena,
        unit_expr,
        "gen_fn",
        true,
        FnModifiers::default(),
        &clause,
        lit_1,
    );

    let const_owner = pkg.alloc_owner_id();
    insert_item(
        &mut pkg,
        &arena,
        const_owner,
        "C",
        ItemKind::Const(unit_expr, lit_1),
        span(0, 5),
    );
    let alias_owner = pkg.alloc_owner_id();
    insert_item(
        &mut pkg,
        &arena,
        alias_owner,
        "MyAlias",
        ItemKind::TypeAlias(unit_expr, &[], &[]),
        span(0, 5),
    );

    // Non-generic runtime impl + method.
    let impl_method = add_fn(
        &mut pkg,
        &arena,
        unit_expr,
        "run",
        false,
        FnModifiers::default(),
        &[],
        lit_1,
    );
    let impl_owner = pkg.alloc_owner_id();
    insert_item(
        &mut pkg,
        &arena,
        impl_owner,
        "impl",
        ItemKind::Impl(ImplDef {
            generation_trait: None,
            phase: ImplementationPhase::Runtime,
            self_ty: unit_expr,
            trait_ref: None,
            clause_params: &[],
            clause_constraints: &[],
            items: vec![impl_method],
        }),
        span(0, 20),
    );

    // Generic impl + method -> Transparent!
    let gen_impl_method = add_fn(
        &mut pkg,
        &arena,
        unit_expr,
        "run",
        false,
        FnModifiers::default(),
        &[],
        lit_1,
    );
    let gen_impl_owner = pkg.alloc_owner_id();
    insert_item(
        &mut pkg,
        &arena,
        gen_impl_owner,
        "impl_gen",
        ItemKind::Impl(ImplDef {
            generation_trait: None,
            phase: ImplementationPhase::Runtime,
            self_ty: unit_expr,
            trait_ref: None,
            clause_params: arena.alloc_clause_param_slice(clause.iter().cloned()),
            clause_constraints: &[],
            items: vec![gen_impl_method],
        }),
        span(0, 20),
    );

    let hashes_before = hash_package_items(&pkg);
    assert_eq!(
        hashes_before[&pub_fn].transparency,
        BodyTransparency::Opaque
    );
    assert_eq!(
        hashes_before[&impl_method].transparency,
        BodyTransparency::Opaque
    );
    assert_eq!(
        hashes_before[&priv_fn].transparency,
        BodyTransparency::Transparent
    );
    assert_eq!(
        hashes_before[&comptime_fn].transparency,
        BodyTransparency::Transparent
    );
    assert_eq!(
        hashes_before[&quote_fn].transparency,
        BodyTransparency::Transparent
    );
    assert_eq!(
        hashes_before[&inline_fn].transparency,
        BodyTransparency::Transparent
    );
    assert_eq!(
        hashes_before[&generic_fn].transparency,
        BodyTransparency::Transparent
    );
    assert_eq!(
        hashes_before[&gen_impl_method].transparency,
        BodyTransparency::Transparent
    );
    assert_eq!(
        hashes_before[&const_owner].transparency,
        BodyTransparency::Transparent
    );
    assert_eq!(
        hashes_before[&alias_owner].transparency,
        BodyTransparency::Transparent
    );

    // Mutate only the impl method's body: impl_owner.header_hash AND impl_method.header_hash
    // MUST remain unchanged, while their body_hashes change!
    pkg.insert_body(
        BodyId::new(HirId::make_owner(impl_method)),
        Body {
            params: &[],
            value: lit_2,
        },
    );
    let hashes_after = hash_package_items(&pkg);
    assert_eq!(
        hashes_before[&impl_method].header_hash,
        hashes_after[&impl_method].header_hash
    );
    assert_ne!(
        hashes_before[&impl_method].body_hash,
        hashes_after[&impl_method].body_hash
    );
    assert_eq!(
        hashes_before[&impl_owner].header_hash,
        hashes_after[&impl_owner].header_hash
    );
    assert_ne!(
        hashes_before[&impl_owner].body_hash,
        hashes_after[&impl_owner].body_hash
    );
}

#[test]
fn impl_use_codec_roundtrip_display_and_header_hash_sensitivity() {
    use hir::codec::{decode_hir_base, encode_hir_base};
    use hir::item::{ImplUse, UseKind, UsePath};
    use std::sync::Arc;

    fn build_pkg<'hir>(
        arena: &'hir HirArena,
        target_def: DefId,
        span_shift: u32,
    ) -> (Package<'hir>, OwnerId, OwnerId, OwnerId) {
        let mut pkg = Package::new();
        let mod_owner = pkg.alloc_owner_id();
        let struct_owner = pkg.alloc_owner_id();
        let mod_mount_owner = pkg.alloc_owner_id();
        let struct_mount_owner = pkg.alloc_owner_id();
        pkg.bind_definition(def(1, 1), mod_owner);
        pkg.bind_definition(def(1, 2), struct_owner);
        pkg.root_mod = mod_owner;

        let make_use_path = |lo: u32| UsePath {
            path: Path {
                anchor: PathAnchor::Package,
                segments: arena.alloc_path_segment_slice([
                    PathSegment {
                        ident: ident("sorts", lo),
                        args: &[],
                    },
                    PathSegment {
                        ident: ident("score_impl", lo + 6),
                        args: &[],
                    },
                ]),
                span: span(lo, lo + 16),
                res: None,
            },
            kind: UseKind::Simple,
            span: span(lo, lo + 16),
        };

        insert_item(
            &mut pkg,
            arena,
            mod_mount_owner,
            "<impl-use>",
            ItemKind::ImplUse(ImplUse {
                use_path: make_use_path(10 + span_shift),
                package: 1,
                enclosing_type: None,
                targets: vec![(target_def, span(10 + span_shift, 26 + span_shift))],
            }),
            span(10 + span_shift, 26 + span_shift),
        );
        insert_item(
            &mut pkg,
            arena,
            struct_mount_owner,
            "<impl-use>",
            ItemKind::ImplUse(ImplUse {
                use_path: make_use_path(40 + span_shift),
                package: 1,
                enclosing_type: Some(struct_owner),
                targets: vec![(target_def, span(40 + span_shift, 56 + span_shift))],
            }),
            span(40 + span_shift, 56 + span_shift),
        );
        insert_item(
            &mut pkg,
            arena,
            struct_owner,
            "Boxed",
            ItemKind::Struct(StructDef {
                fields: &[],
                clause_params: &[],
                clause_constraints: &[],
                nested_items: vec![struct_mount_owner],
            }),
            span(30 + span_shift, 60 + span_shift),
        );
        insert_item(
            &mut pkg,
            arena,
            mod_owner,
            "types",
            ItemKind::Mod(ModDef {
                items: vec![struct_owner, mod_mount_owner],
            }),
            span(0, 80 + span_shift),
        );
        (pkg, mod_owner, struct_owner, mod_mount_owner)
    }

    let arena1 = HirArena::new();
    let (pkg1, mod1, struct1, mount1) = build_pkg(&arena1, def(1, 50), 0);

    // 1. S-expression display includes `(impl-use`.
    let dump = pkg1.dump_to_lisp();
    assert!(
        dump.contains("(impl-use "),
        "expected `(impl-use` in HIR dump:\n{dump}"
    );

    // 2. Binary FLHB codec round-trip preserves `ItemKind::ImplUse` targets, package, and enclosing_type.
    let bytes = encode_hir_base(&pkg1, 128).expect("encode_hir_base should succeed");
    let arena_dec = HirArena::new();
    let decoded = decode_hir_base(Arc::from(bytes), &arena_dec, Some(128), true)
        .expect("decode_hir_base should succeed");
    let ItemKind::ImplUse(decoded_mod_mount) = &decoded.item(mount1).unwrap().kind else {
        panic!("expected decoded ItemKind::ImplUse");
    };
    assert_eq!(decoded_mod_mount.package, 1);
    assert_eq!(decoded_mod_mount.enclosing_type, None);
    assert_eq!(decoded_mod_mount.targets.len(), 1);
    assert_eq!(decoded_mod_mount.targets[0].0, def(1, 50));

    // 3. Span-only shift preserves `Mod` and `Struct` header hashes, while target `DefId` change perturbs both!
    let arena2 = HirArena::new();
    let (pkg_shifted, mod2, struct2, _) = build_pkg(&arena2, def(1, 50), 25);
    let arena3 = HirArena::new();
    let (pkg_retargeted, mod3, struct3, _) = build_pkg(&arena3, def(1, 51), 0);

    let h1 = hash_package_items(&pkg1);
    let h2 = hash_package_items(&pkg_shifted);
    let h3 = hash_package_items(&pkg_retargeted);

    assert_eq!(h1[&mod1].header_hash, h2[&mod2].header_hash);
    assert_eq!(h1[&struct1].header_hash, h2[&struct2].header_hash);
    assert_ne!(h1[&mod1].header_hash, h3[&mod3].header_hash);
    assert_ne!(h1[&struct1].header_hash, h3[&struct3].header_hash);
}
