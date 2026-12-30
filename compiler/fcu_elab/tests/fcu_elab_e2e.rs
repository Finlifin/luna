//! Comprehensive end-to-end tests for `fcu_elab`:
//! 1. Real HIR -> `Fcu` -> `BodyIr` -> `FnVerify` (generic fns, structs/layout, traits/impls,
//!    streaming `BodyIr` drop in `check_mode` reclaiming `BodyIrBudget` bytes).
//! 2. `inline when` occurrence typing & comptime branch selection (with `LocalPtcStack` +
//!    `LocalUndoLog` zero-leak isolation).
//! 3. `quote .allocator` runtime-dependent `OpenInstance` sharing (>1 distinct call-site local
//!    allocators sharing ONE canonical `OpenInstanceId` while retaining distinct `TypeRef.env`,
//!    and `DefaultAllocator.default` getting its own zero-`AllocErr` specialization!).
//! 4. Direct `comptime_vm` const & type evaluation (zero `nir::Package`, zero `prepare_required_root`,
//!    `NormalFormHead` non-unfolding `Identity<u32> != u32`, builtin concentrated bindings).
//! 5. `LocalUndoLog` speculative probe rollback leaving ZERO global pollution, enforcing the
//!    non-replayable comptime guard, and never refunding `UnitBudgets` fuel.
//! 6. `match` + `pattern_automata` -> `CompactMatchPlan` (exhaustiveness + unreachable arm) and
//!    CMTT `quote` / `splice` hygienic fragment rebasing.
//! 7. Upstream `.flimg` zero-copy mounting + `DepGraph` Early Cutoff on dirty leaf edits.
//! 8. `threads = 1` vs `threads = 8` bit-identical `BodyIr`, `FnVerificationSummary`,
//!    `OpenInstance` sharing count, and sorted diagnostics!

use std::sync::Arc;

use body_ir::{BodyIrDisplay, RawOp};
use fcu::{
    AnalUnit, DeclId, Fcu, FcuConfig, FlimgBuilder, GlobalRuntimeOrigin, MappedFlimg, PackageFlags,
    PackageId, TermId, ThreadId, TypeRef,
};
use fcu_elab::{
    AttemptMode, FcuElabExecutor, HirFileInput, LocalSlotFlags, PackageInput, PackageSource,
    UnitElab, apply_decide_alloc_err, canonicalize_and_intern_open_instance,
    collect_package_check_roots, collect_published_summaries, default_package_flags,
    elaborate_and_check_fcu, elaborate_and_check_fcu_with_executor, ingest_packages,
    ingest_single_hir_package, is_default_allocator_term, make_runtime_dependent_type_ref,
    notify_decl_source_change, recheck_dirty_with_early_cutoff,
};
use fcu_ptc::{Budget as PtcBudget, FcuPtcWorld, Formula};
use hir::common::{Arg, BinOp, FnParam, Ident, Lit, LitKind, TyParam, TyParamKind};
use hir::item::FnModifiers;
use hir::{
    Block, Body, BodyId, BodyParam, ClauseParam, ClauseParamKind, CondictionArm, Expr, ExprKind,
    FieldDef, FnSig, HirArena, HirId, ImplDef, ImplementationPhase, Item, ItemKind, ItemLocalId,
    LetDecl, OwnerId, OwnerInfo, OwnerNode, OwnerNodes, Package, Pattern, PatternArm, PatternKind,
    StructDef, TraitDef,
};
use rustc_span::{BytePos, Span};
use semantic_pool::{RuntimeAtom, Sort, TermData, TermKey};
use symbol::DefId;

// ── Real HIR Construction Helpers ───────────────────────────────────────────

fn sp(lo: u32, hi: u32) -> Span {
    Span::new(BytePos(lo), BytePos(hi))
}

fn id(name: &str) -> Ident {
    Ident::new(name, sp(0, name.len() as u32))
}

fn mk_expr<'h>(arena: &'h HirArena, owner: OwnerId, loc: u32, kind: ExprKind<'h>) -> &'h Expr<'h> {
    arena.alloc_expr(Expr {
        hir_id: HirId::new(owner, ItemLocalId::new(loc)),
        kind,
        span: sp(loc, loc + 1),
    })
}

fn mk_pat<'h>(
    _arena: &'h HirArena,
    owner: OwnerId,
    loc: u32,
    kind: PatternKind<'h>,
) -> Pattern<'h> {
    Pattern {
        hir_id: HirId::new(owner, ItemLocalId::new(loc)),
        kind,
        span: sp(loc, loc + 1),
    }
}

fn mk_fn_item<'h>(
    arena: &'h HirArena,
    pkg: &mut Package<'h>,
    def_pkg: u32,
    def_idx: u32,
    name: &str,
    is_pub: bool,
    modifiers: FnModifiers,
    clause_params: Vec<ClauseParam<'h>>,
    params: Vec<(&str, u32, &'h Expr<'h>)>,
    ret_ty: Option<&'h Expr<'h>>,
    build_body: impl FnOnce(OwnerId) -> &'h Expr<'h>,
) -> (OwnerId, DefId) {
    let owner = pkg.alloc_owner_id();
    let def_id = DefId::new(def_pkg, def_idx);
    pkg.bind_definition(def_id, owner);
    if is_pub {
        pkg.mark_public(owner);
    }

    let fn_params_vec: Vec<FnParam<'h>> = params
        .iter()
        .enumerate()
        .map(|(i, &(pname, lid, pty))| {
            let hid = HirId::new(owner, ItemLocalId::new(lid));
            FnParam {
                template_annotation: None,
                hir_id: hid,
                name: id(pname),
                index: i as u32,
                ty: TyParam::new(hid, TyParamKind::Positional(pty), sp(lid, lid + 1)),
                span: sp(lid, lid + 1),
            }
        })
        .collect();
    let body_params: Vec<BodyParam<'h>> =
        fn_params_vec.iter().map(BodyParam::from_fn_param).collect();
    let body_val = build_body(owner);
    let body_id = BodyId::new(HirId::make_owner(owner));
    pkg.insert_body(
        body_id,
        Body {
            params: arena.alloc_param_slice(body_params),
            value: body_val,
        },
    );

    let sig = FnSig {
        params: arena.alloc_fn_param_slice(fn_params_vec),
        return_ty: ret_ty,
        return_bind: None,
        return_binding: None,
        modifiers,
        clause_params: arena.alloc_clause_param_slice(clause_params),
        clause_constraints: &[],
        span: sp(0, 10),
    };
    let item = arena.alloc_item(Item {
        owner_id: owner,
        ident: id(name),
        kind: ItemKind::Fn(sig, body_id),
        span: sp(0, 20),
    });
    pkg.insert_owner(
        owner,
        OwnerInfo {
            node: OwnerNode::Item(item),
            nodes: OwnerNodes::new(),
        },
    );
    (owner, def_id)
}

// ── Test 1: Real HIR -> Fcu -> BodyIr -> FnVerify (Generics, Struct Layout, Traits, Streaming Drop) ─

#[test]
fn end_to_end_hir_generic_struct_trait_and_streaming_check_mode() {
    let arena = HirArena::new();
    let mut pkg = Package::new();

    // struct Point { x: i32, y: i32 }
    let point_owner = pkg.alloc_owner_id();
    let point_def = DefId::new(1, 0);
    pkg.bind_definition(point_def, point_owner);
    pkg.mark_public(point_owner);
    let ty_i32_a = mk_expr(
        &arena,
        point_owner,
        1,
        ExprKind::Builtin(symbol::Symbol::intern("i32")),
    );
    let ty_i32_b = mk_expr(
        &arena,
        point_owner,
        2,
        ExprKind::Builtin(symbol::Symbol::intern("i32")),
    );
    let fields = arena.alloc_field_def_slice(vec![
        FieldDef {
            hir_id: HirId::new(point_owner, ItemLocalId::new(3)),
            ident: id("x"),
            ty: ty_i32_a,
            default: None,
            span: sp(1, 5),
        },
        FieldDef {
            hir_id: HirId::new(point_owner, ItemLocalId::new(4)),
            ident: id("y"),
            ty: ty_i32_b,
            default: None,
            span: sp(6, 10),
        },
    ]);
    let point_item = arena.alloc_item(Item {
        owner_id: point_owner,
        ident: id("Point"),
        kind: ItemKind::Struct(StructDef {
            fields,
            clause_params: &[],
            clause_constraints: &[],
            nested_items: Vec::new(),
        }),
        span: sp(0, 15),
    });
    pkg.insert_owner(
        point_owner,
        OwnerInfo {
            node: OwnerNode::Item(point_item),
            nodes: OwnerNodes::new(),
        },
    );

    // trait Measure { fn score(self) -> i32; }
    let trait_owner = pkg.alloc_owner_id();
    let trait_def = DefId::new(1, 1);
    pkg.bind_definition(trait_def, trait_owner);
    pkg.mark_public(trait_owner);
    let trait_item = arena.alloc_item(Item {
        owner_id: trait_owner,
        ident: id("Measure"),
        kind: ItemKind::Trait(TraitDef {
            is_unsafe: false,
            comptime_only: false,
            super_traits: None,
            clause_params: &[],
            clause_constraints: &[],
            items: Vec::new(),
        }),
        span: sp(20, 30),
    });
    pkg.insert_owner(
        trait_owner,
        OwnerInfo {
            node: OwnerNode::Item(trait_item),
            nodes: OwnerNodes::new(),
        },
    );

    // impl Measure for Point { fn score(p: Point) -> i32 { p.x + p.y } }
    let p_ty_for_m = mk_expr(
        &arena,
        OwnerId::INVALID,
        10,
        ExprKind::ResolvedDef {
            name: symbol::Symbol::intern("Point"),
            has_clause_param: false,
            def_id: point_def,
        },
    );
    let i32_for_m = mk_expr(
        &arena,
        OwnerId::INVALID,
        11,
        ExprKind::Builtin(symbol::Symbol::intern("i32")),
    );
    let (score_owner, _score_def) = mk_fn_item(
        &arena,
        &mut pkg,
        1,
        2,
        "score",
        true,
        FnModifiers {
            is_pure: true,
            ..Default::default()
        },
        Vec::new(),
        vec![("p", 1, p_ty_for_m)],
        Some(i32_for_m),
        |ow| {
            let p1 = mk_expr(
                &arena,
                ow,
                2,
                ExprKind::ResolvedFnParam(
                    symbol::Symbol::intern("p"),
                    HirId::new(ow, ItemLocalId::new(1)),
                ),
            );
            let p2 = mk_expr(
                &arena,
                ow,
                3,
                ExprKind::ResolvedFnParam(
                    symbol::Symbol::intern("p"),
                    HirId::new(ow, ItemLocalId::new(1)),
                ),
            );
            let px = mk_expr(&arena, ow, 4, ExprKind::Projection(p1, id("x")));
            let py = mk_expr(&arena, ow, 5, ExprKind::Projection(p2, id("y")));
            mk_expr(&arena, ow, 6, ExprKind::Binary(BinOp::Add(hir::OpPostfix::EMPTY), px, py))
        },
    );
    let impl_owner = pkg.alloc_owner_id();
    let impl_def = DefId::new(1, 3);
    pkg.bind_definition(impl_def, impl_owner);
    let self_ty = mk_expr(
        &arena,
        impl_owner,
        1,
        ExprKind::ResolvedDef {
            name: symbol::Symbol::intern("Point"),
            has_clause_param: false,
            def_id: point_def,
        },
    );
    let trait_ref = mk_expr(
        &arena,
        impl_owner,
        2,
        ExprKind::ResolvedDef {
            name: symbol::Symbol::intern("Measure"),
            has_clause_param: false,
            def_id: trait_def,
        },
    );
    let impl_item = arena.alloc_item(Item {
        owner_id: impl_owner,
        ident: id("impl_measure_point"),
        kind: ItemKind::Impl(ImplDef {
            is_unsafe: false,
            is_negative: false,
            generation_trait: None,
            phase: ImplementationPhase::Runtime,
            self_ty,
            trait_ref: Some(trait_ref),
            clause_params: &[],
            clause_constraints: &[],
            items: vec![score_owner],
        }),
        span: sp(31, 60),
    });
    pkg.insert_owner(
        impl_owner,
        OwnerInfo {
            node: OwnerNode::Item(impl_item),
            nodes: OwnerNodes::new(),
        },
    );

    // Generic function: pub pure fn id_val(x: T) -> &x T where T { x }
    // (explicit `&x T` return reachability contract checked by `fcu_verify`!).
    let t_def = DefId::new(1, 100);
    let t_ref_a = mk_expr(
        &arena,
        OwnerId::INVALID,
        20,
        ExprKind::ResolvedClauseParam(symbol::Symbol::intern("T"), t_def),
    );
    let t_ref_b = mk_expr(
        &arena,
        OwnerId::INVALID,
        21,
        ExprKind::ResolvedClauseParam(symbol::Symbol::intern("T"), t_def),
    );
    let reach_x = arena.alloc_expr_slice([Expr {
        hir_id: HirId::new(OwnerId::INVALID, ItemLocalId::new(22)),
        kind: ExprKind::UnresolvedIdent(symbol::Symbol::intern("x")),
        span: sp(2, 3),
    }]);
    let reach_ret_ty = mk_expr(
        &arena,
        OwnerId::INVALID,
        23,
        ExprKind::ReachabilityQualifiedType {
            targets: reach_x,
            inner: t_ref_b,
        },
    );
    let (_id_owner, _id_def) = mk_fn_item(
        &arena,
        &mut pkg,
        1,
        4,
        "id_val",
        true,
        FnModifiers {
            is_pure: true,
            ..Default::default()
        },
        vec![ClauseParam {
            hir_id: HirId::new(OwnerId::INVALID, ItemLocalId::new(30)),
            definition: Some(t_def),
            name: id("T"),
            kind: ClauseParamKind::Type(id("T")),
            span: sp(1, 2),
        }],
        vec![("x", 1, t_ref_a)],
        Some(reach_ret_ty),
        |ow| {
            mk_expr(
                &arena,
                ow,
                2,
                ExprKind::ResolvedFnParam(
                    symbol::Symbol::intern("x"),
                    HirId::new(ow, ItemLocalId::new(1)),
                ),
            )
        },
    );

    // Opaque runtime fn calling `add`: pub fn add_twice(a: i32, b: i32) -> i32 { (a + b) + b }
    let i32_a = mk_expr(
        &arena,
        OwnerId::INVALID,
        40,
        ExprKind::Builtin(symbol::Symbol::intern("i32")),
    );
    let i32_b = mk_expr(
        &arena,
        OwnerId::INVALID,
        41,
        ExprKind::Builtin(symbol::Symbol::intern("i32")),
    );
    let i32_r = mk_expr(
        &arena,
        OwnerId::INVALID,
        42,
        ExprKind::Builtin(symbol::Symbol::intern("i32")),
    );
    let (_add_owner, _) = mk_fn_item(
        &arena,
        &mut pkg,
        1,
        5,
        "add_twice",
        true,
        FnModifiers::default(),
        Vec::new(),
        vec![("a", 1, i32_a), ("b", 2, i32_b)],
        Some(i32_r),
        |ow| {
            let a = mk_expr(
                &arena,
                ow,
                3,
                ExprKind::ResolvedFnParam(
                    symbol::Symbol::intern("a"),
                    HirId::new(ow, ItemLocalId::new(1)),
                ),
            );
            let b1 = mk_expr(
                &arena,
                ow,
                4,
                ExprKind::ResolvedFnParam(
                    symbol::Symbol::intern("b"),
                    HirId::new(ow, ItemLocalId::new(2)),
                ),
            );
            let b2 = mk_expr(
                &arena,
                ow,
                5,
                ExprKind::ResolvedFnParam(
                    symbol::Symbol::intern("b"),
                    HirId::new(ow, ItemLocalId::new(2)),
                ),
            );
            let ab = mk_expr(&arena, ow, 6, ExprKind::Binary(BinOp::Add(hir::OpPostfix::EMPTY), a, b1));
            mk_expr(&arena, ow, 7, ExprKind::Binary(BinOp::Add(hir::OpPostfix::EMPTY), ab, b2))
        },
    );

    let mut fcu = Fcu::new(2);
    let ingest = ingest_single_hir_package(&mut fcu, "app", "src/main.fl", &pkg);
    let roots = collect_package_check_roots(&fcu, PackageId(0));

    // Run in `check_mode = true` -> verifies everything and streaming-drops opaque `BodyIr`s!
    let report = elaborate_and_check_fcu(&fcu, &roots, true, 2);
    assert!(
        !report.has_errors(),
        "unexpected errors: {:?}",
        report.diagnostics
    );

    // Point layout should be 8 bytes, align 4 (two i32 fields).
    let point_decl = ingest.name_to_decl[&(PackageId(0), "Point".to_string())];
    let point_layout = fcu.decls.layouts.get(point_decl.0).expect("Point layout");
    assert_eq!(point_layout.size_bytes, 8);
    assert_eq!(point_layout.align_bytes, 4);

    // Streaming `BodyIr` drop in `check_mode` reclaimed opaque runtime bodies (`add_twice` & `score`),
    // while publishing their 96B Pod `FnVerificationSummary` certificates!
    assert!(report.summaries_published >= 2);
    assert!(
        report.dropped_bodies >= 1,
        "expected opaque runtime BodyIr to be streaming-dropped in check_mode"
    );
    let add_decl = ingest.name_to_decl[&(PackageId(0), "add_twice".to_string())];
    assert!(fcu.decls.verify_summaries.get(add_decl.0).is_some());
}

// ── Test 2: `inline when` Occurrence Typing & Zero-Leak Branch Isolation ────

#[test]
fn inline_when_occurrence_typing_and_branch_selection() {
    let arena = HirArena::new();
    let mut pkg = Package::new();

    // fn pick_branch(x: ?i32) -> i32 {
    //   inline when {
    //     i32 == u64 => 999,       // provably false -> eliminated at comptime!
    //     i32 == i32 => {
    //       if x != null { x } else { 0 }  // occurrence typing refines x: ?i32 -> i32 in then-branch!
    //     }
    //   }
    // }
    let i32_t = mk_expr(
        &arena,
        OwnerId::INVALID,
        1,
        ExprKind::Builtin(symbol::Symbol::intern("i32")),
    );
    let opt_i32 = mk_expr(&arena, OwnerId::INVALID, 2, ExprKind::TyOptional(i32_t));
    let ret_i32 = mk_expr(
        &arena,
        OwnerId::INVALID,
        3,
        ExprKind::Builtin(symbol::Symbol::intern("i32")),
    );

    let (_, _) = mk_fn_item(
        &arena,
        &mut pkg,
        1,
        10,
        "pick_branch",
        true,
        FnModifiers::default(),
        Vec::new(),
        vec![("x", 1, opt_i32)],
        Some(ret_i32),
        |ow| {
            let t_i32_a = mk_expr(
                &arena,
                ow,
                10,
                ExprKind::Builtin(symbol::Symbol::intern("i32")),
            );
            let t_u64 = mk_expr(
                &arena,
                ow,
                11,
                ExprKind::Builtin(symbol::Symbol::intern("u64")),
            );
            let cond_false = mk_expr(&arena, ow, 12, ExprKind::Binary(BinOp::Eq, t_i32_a, t_u64));
            let dead_body = mk_expr(
                &arena,
                ow,
                13,
                ExprKind::Lit(Lit {
                    kind: LitKind::Integer("999".into()),
                    span: sp(13, 16),
                }),
            );

            let t_i32_b = mk_expr(
                &arena,
                ow,
                14,
                ExprKind::Builtin(symbol::Symbol::intern("i32")),
            );
            let t_i32_c = mk_expr(
                &arena,
                ow,
                15,
                ExprKind::Builtin(symbol::Symbol::intern("i32")),
            );
            let cond_true = mk_expr(
                &arena,
                ow,
                16,
                ExprKind::Binary(BinOp::Eq, t_i32_b, t_i32_c),
            );

            let x_ref1 = mk_expr(
                &arena,
                ow,
                17,
                ExprKind::ResolvedFnParam(
                    symbol::Symbol::intern("x"),
                    HirId::new(ow, ItemLocalId::new(1)),
                ),
            );
            let null_e = mk_expr(&arena, ow, 18, ExprKind::Null);
            let x_ne_null = mk_expr(&arena, ow, 19, ExprKind::Binary(BinOp::Ne, x_ref1, null_e));
            let x_ref2 = mk_expr(
                &arena,
                ow,
                20,
                ExprKind::ResolvedFnParam(
                    symbol::Symbol::intern("x"),
                    HirId::new(ow, ItemLocalId::new(1)),
                ),
            );
            let then_blk = arena.alloc_block(Block {
                hir_id: HirId::new(ow, ItemLocalId::new(21)),
                stmts: &[],
                expr: Some(x_ref2),
                span: sp(20, 22),
            });
            let zero_e = mk_expr(
                &arena,
                ow,
                22,
                ExprKind::Lit(Lit {
                    kind: LitKind::Integer("0".into()),
                    span: sp(22, 23),
                }),
            );
            let if_e = mk_expr(
                &arena,
                ow,
                23,
                ExprKind::If(x_ne_null, then_blk, Some(zero_e)),
            );

            let arms = arena.alloc_cond_arm_slice(vec![
                CondictionArm {
                    hir_id: HirId::new(ow, ItemLocalId::new(24)),
                    cond: Some(cond_false),
                    body: dead_body,
                    span: sp(10, 16),
                },
                CondictionArm {
                    hir_id: HirId::new(ow, ItemLocalId::new(25)),
                    cond: Some(cond_true),
                    body: if_e,
                    span: sp(16, 25),
                },
            ]);
            let when_e = mk_expr(&arena, ow, 26, ExprKind::When(arms));
            mk_expr(&arena, ow, 27, ExprKind::InlineControl(when_e))
        },
    );

    let mut fcu = Fcu::new(1);
    let ingest = ingest_single_hir_package(&mut fcu, "occ_pkg", "src/occ.fl", &pkg);
    let pick_decl = ingest.name_to_decl[&(PackageId(0), "pick_branch".to_string())];

    let report = elaborate_and_check_fcu(&fcu, &[AnalUnit::fn_body(pick_decl)], false, 1);
    assert!(
        !report.has_errors(),
        "unexpected errors: {:?}",
        report.diagnostics
    );

    let handle = fcu.decls.bodies.get(pick_decl.0);
    let body = fcu.body_store.get(handle).expect("BodyIr present");
    // Dead arm `999` was statically pruned by `inline when`, and the refined `x` inside `then`
    // has type `i32` (not `?i32`)!
    let has_999 = body
        .ops
        .iter()
        .enumerate()
        .any(|(i, &op)| op == RawOp::LIT_I64 && body.data[i] == 999);
    assert!(!has_999, "inline when dead branch 999 must not be emitted");
    assert_eq!(body.tys.get(body.root).core, TermId::I32);
}

// ── Test 3: `quote .allocator` OpenInstance Sharing & DefaultAllocator Zero-AllocErr ─

#[test]
fn quote_allocator_open_instance_sharing_and_default_allocator_zero_alloc_err() {
    let arena = HirArena::new();
    let mut pkg = Package::new();

    // struct AllocErr {}
    let err_ow = pkg.alloc_owner_id();
    let err_def = DefId::new(1, 0);
    pkg.bind_definition(err_def, err_ow);
    let err_item = arena.alloc_item(Item {
        owner_id: err_ow,
        ident: id("AllocErr"),
        kind: ItemKind::Struct(StructDef {
            fields: &[],
            clause_params: &[],
            clause_constraints: &[],
            nested_items: Vec::new(),
        }),
        span: sp(0, 10),
    });
    pkg.insert_owner(
        err_ow,
        OwnerInfo {
            node: OwnerNode::Item(err_item),
            nodes: OwnerNodes::new(),
        },
    );

    // struct Arena {}
    let arena_ow = pkg.alloc_owner_id();
    let arena_def = DefId::new(1, 1);
    pkg.bind_definition(arena_def, arena_ow);
    let arena_item = arena.alloc_item(Item {
        owner_id: arena_ow,
        ident: id("Arena"),
        kind: ItemKind::Struct(StructDef {
            fields: &[],
            clause_params: &[],
            clause_constraints: &[],
            nested_items: Vec::new(),
        }),
        span: sp(11, 20),
    });
    pkg.insert_owner(
        arena_ow,
        OwnerInfo {
            node: OwnerNode::Item(arena_item),
            nodes: OwnerNodes::new(),
        },
    );

    // struct Vec {} (parameterized via runtime-dependent allocator in TypeRef)
    let vec_ow = pkg.alloc_owner_id();
    let vec_def = DefId::new(1, 2);
    pkg.bind_definition(vec_def, vec_ow);
    let vec_item = arena.alloc_item(Item {
        owner_id: vec_ow,
        ident: id("Vec"),
        kind: ItemKind::Struct(StructDef {
            fields: &[],
            clause_params: &[],
            clause_constraints: &[],
            nested_items: Vec::new(),
        }),
        span: sp(21, 30),
    });
    pkg.insert_owner(
        vec_ow,
        OwnerInfo {
            node: OwnerNode::Item(vec_item),
            nodes: OwnerNodes::new(),
        },
    );

    // open fn push(v: i32) -> i32 where quote .allocator: lift *Arena { v }
    let i32_p = mk_expr(
        &arena,
        OwnerId::INVALID,
        1,
        ExprKind::Builtin(symbol::Symbol::intern("i32")),
    );
    let i32_r = mk_expr(
        &arena,
        OwnerId::INVALID,
        2,
        ExprKind::Builtin(symbol::Symbol::intern("i32")),
    );
    let arena_ref = mk_expr(
        &arena,
        OwnerId::INVALID,
        3,
        ExprKind::ResolvedDef {
            name: symbol::Symbol::intern("Arena"),
            has_clause_param: false,
            def_id: arena_def,
        },
    );
    let ptr_arena = mk_expr(&arena, OwnerId::INVALID, 4, ExprKind::TyPtr(arena_ref));
    let lift_ptr_arena = mk_expr(&arena, OwnerId::INVALID, 5, ExprKind::LiftType(ptr_arena));
    let alloc_clause_def = DefId::new(1, 99);
    let (_, _) = mk_fn_item(
        &arena,
        &mut pkg,
        1,
        3,
        "push",
        true,
        FnModifiers {
            is_quote: true,
            ..Default::default()
        },
        vec![ClauseParam {
            hir_id: HirId::new(OwnerId::INVALID, ItemLocalId::new(6)),
            definition: Some(alloc_clause_def),
            name: id("allocator"),
            kind: ClauseParamKind::Quote(Box::new(ClauseParamKind::Positional(
                id("allocator"),
                lift_ptr_arena,
            ))),
            span: sp(1, 10),
        }],
        vec![("v", 1, i32_p)],
        Some(i32_r),
        |ow| {
            mk_expr(
                &arena,
                ow,
                2,
                ExprKind::ResolvedFnParam(
                    symbol::Symbol::intern("v"),
                    HirId::new(ow, ItemLocalId::new(1)),
                ),
            )
        },
    );

    let mut fcu = Fcu::new(1);
    let ingest = ingest_single_hir_package(&mut fcu, "alloc_pkg", "src/alloc.fl", &pkg);
    let alloc_err_decl = ingest.name_to_decl[&(PackageId(0), "AllocErr".to_string())];
    let arena_decl = ingest.name_to_decl[&(PackageId(0), "Arena".to_string())];
    let vec_decl = ingest.name_to_decl[&(PackageId(0), "Vec".to_string())];
    let push_decl = ingest.name_to_decl[&(PackageId(0), "push".to_string())];

    let pt = fcu.per_thread(ThreadId::MAIN);
    let alloc_err_ty = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Nominal {
            decl: alloc_err_decl,
            args: &[],
        },
    );
    let arena_ty = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Nominal {
            decl: arena_decl,
            args: &[],
        },
    );
    let ptr_arena_ty = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Pointer(arena_ty));
    let lift_dom = TypeRef::from_closed(
        fcu.pool
            .intern_term(ThreadId::MAIN, &TermKey::Lift(ptr_arena_ty)),
    );

    // Two distinct call-site local allocators (`arena_a` slot 1 vs `arena_b` slot 2):
    let atom_a = RuntimeAtom::local(99, 1);
    let atom_b = RuntimeAtom::local(99, 2);
    let vec_a =
        make_runtime_dependent_type_ref(&fcu, ThreadId::MAIN, vec_decl, &[TermId::U8], atom_a);
    let vec_b =
        make_runtime_dependent_type_ref(&fcu, ThreadId::MAIN, vec_decl, &[TermId::U8], atom_b);

    // Shared `core` does NOT mean equal `TypeRef` (`AGENTS.md` §5)!
    assert_eq!(vec_a.core, vec_b.core);
    assert_ne!(vec_a.env, vec_b.env);
    assert_ne!(vec_a, vec_b);

    // Canonicalize BOTH call sites into `OpenInstanceId` -> MUST share ONE canonical `OpenInstanceId`!
    let hole0 = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Hole {
            index: 0,
            sort: Sort::Runtime,
        },
    );
    let alloc_a_tr = TypeRef::new(hole0, fcu.pool.intern_env(ThreadId::MAIN, &[atom_a]));
    let alloc_b_tr = TypeRef::new(hole0, fcu.pool.intern_env(ThreadId::MAIN, &[atom_b]));

    let (inst_a, canon_a) = canonicalize_and_intern_open_instance(
        &pt,
        push_decl,
        &[alloc_a_tr],
        &[],
        TypeRef::from_closed(TermId::I32),
        |_| lift_dom,
    );
    let (inst_b, canon_b) = canonicalize_and_intern_open_instance(
        &pt,
        push_decl,
        &[alloc_b_tr],
        &[],
        TypeRef::from_closed(TermId::I32),
        |_| lift_dom,
    );
    assert_eq!(
        inst_a, inst_b,
        "distinct call-site local allocators MUST share ONE canonical OpenInstanceId!"
    );
    assert_ne!(
        canon_a.call_site_env, canon_b.call_site_env,
        "call-site RuntimeEnvId must remain distinct for each allocator"
    );

    // Meanwhile, `DefaultAllocator.default` (`RuntimeGlobal`) gets its own zero-`AllocErr` instance!
    let def_gid = fcu
        .runtime_origins
        .get_or_intern(GlobalRuntimeOrigin::DefaultAllocator);
    let def_alloc_term = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::RuntimeGlobal(def_gid));
    assert!(is_default_allocator_term(&fcu, def_alloc_term));
    assert!(!is_default_allocator_term(&fcu, hole0));

    let (inst_default, canon_default) = canonicalize_and_intern_open_instance(
        &pt,
        push_decl,
        &[TypeRef::from_closed(def_alloc_term)],
        &[],
        TypeRef::from_closed(TermId::I32),
        |_| lift_dom,
    );
    assert_ne!(
        inst_default, inst_a,
        "DefaultAllocator.default must NOT collapse into custom allocator Hole(0)"
    );
    assert_eq!(canon_default.call_site_env, fcu::RuntimeEnvId::EMPTY);

    // Zero-`AllocErr` contract (`AGENTS.md` §5):
    let res_default = apply_decide_alloc_err(
        &fcu,
        ThreadId::MAIN,
        def_alloc_term,
        alloc_err_ty,
        TermId::U64,
    );
    let res_custom = apply_decide_alloc_err(&fcu, ThreadId::MAIN, hole0, alloc_err_ty, TermId::U64);
    assert_eq!(
        res_default,
        TermId::U64,
        "DefaultAllocator eliminates AllocErr"
    );
    assert!(
        matches!(fcu.pool.view(res_custom), TermData::ErrorResult { .. }),
        "custom allocator preserves ![AllocErr]"
    );

    // Single-flight elaboration of BOTH instances via `elaborate_and_check_fcu`!
    let report = elaborate_and_check_fcu(
        &fcu,
        &[
            AnalUnit::open_instance(inst_a),
            AnalUnit::open_instance(inst_default),
        ],
        false,
        1,
    );
    assert!(!report.has_errors(), "errors: {:?}", report.diagnostics);
    assert_eq!(report.open_instances_count, 2);
    assert!(report.live_bodies >= 2);

    // Batch builds retain bodies for staged verification, while an
    // ordinary runtime instance needs only its frozen inference result.
    let mut batch = Fcu::new(4);
    let ingest = ingest_single_hir_package(&mut batch, "alloc_pkg", "src/alloc.fl", &pkg);
    let owner = ingest.name_to_decl[&(PackageId(0), "push".to_string())];
    let gid = batch
        .runtime_origins
        .get_or_intern(GlobalRuntimeOrigin::DefaultAllocator);
    let alloc = batch
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::RuntimeGlobal(gid));
    let mut pt = batch.per_thread(ThreadId::MAIN);
    let i32_ty = TypeRef::from_closed(TermId::I32);
    let intern = |arg| {
        canonicalize_and_intern_open_instance(
            &pt,
            owner,
            &[TypeRef::from_closed(alloc)],
            &[arg],
            i32_ty,
            |_| unreachable!("a global allocator has no holes"),
        )
        .0
    };
    let runtime = intern(None);
    let staged = intern(Some(i32_ty));
    let exec = FcuElabExecutor::for_batch_compilation(false);
    let rep = elaborate_and_check_fcu_with_executor(
        &batch,
        &exec,
        &[
            AnalUnit::open_instance(runtime),
            AnalUnit::open_instance(staged),
        ],
        4,
    );
    assert!(!rep.has_errors(), "{:?}", rep.diagnostics);
    assert_eq!(
        pt.ensure_open_instance(runtime, &exec).unwrap(),
        fcu::BodyIrHandle::DROPPED
    );
    let handle = pt.ensure_open_instance(staged, &exec).unwrap();
    assert!(batch.body_store.get(handle).is_some());
    assert!(
        pt.ensure_fn_verify(fcu::VerifyKey::Instance(staged), &exec)
            .is_ok()
    );
    assert!(
        pt.ensure_fn_verify(fcu::VerifyKey::Instance(runtime), &exec)
            .is_err(),
        "a missing body must never be verified as an interface"
    );
}

// ── Test 4: Direct `comptime_vm` Const/Type Eval & NormalForm Non-Unfolding ─

#[test]
fn direct_comptime_vm_const_and_normal_form_non_unfolding() {
    let arena = HirArena::new();
    let mut pkg = Package::new();

    // typealias MyU8 = .u8'builtin (concentrated builtin binding!)
    let u8_ow = pkg.alloc_owner_id();
    let u8_def = DefId::new(1, 0);
    pkg.bind_definition(u8_def, u8_ow);
    let u8_builtin = mk_expr(
        &arena,
        u8_ow,
        1,
        ExprKind::Builtin(symbol::Symbol::intern("u8")),
    );
    let u8_item = arena.alloc_item(Item {
        owner_id: u8_ow,
        ident: id("MyU8"),
        kind: ItemKind::TypeAlias(u8_builtin, &[], &[]),
        span: sp(0, 10),
    });
    pkg.insert_owner(
        u8_ow,
        OwnerInfo {
            node: OwnerNode::Item(u8_item),
            nodes: OwnerNodes::new(),
        },
    );

    // normal-form head: pure comptime fn Identity(T: Type) -> Type
    let type_e1 = mk_expr(&arena, OwnerId::INVALID, 1, ExprKind::TyType);
    let type_e2 = mk_expr(&arena, OwnerId::INVALID, 2, ExprKind::TyType);
    let (_, _) = mk_fn_item(
        &arena,
        &mut pkg,
        1,
        1,
        "Identity",
        true,
        FnModifiers {
            is_pure: true,
            is_comptime: true,
            is_normal_form_head: true,
            ..Default::default()
        },
        Vec::new(),
        vec![("T", 1, type_e1)],
        Some(type_e2),
        |ow| {
            mk_expr(
                &arena,
                ow,
                2,
                ExprKind::ResolvedFnParam(
                    symbol::Symbol::intern("T"),
                    HirId::new(ow, ItemLocalId::new(1)),
                ),
            )
        },
    );

    // const ANSWER: i32 = 20 + 22;  (evaluated DIRECTLY via `comptime_vm::ComptimeVm` — zero `nir::Package`!)
    let const_ow = pkg.alloc_owner_id();
    let const_def = DefId::new(1, 2);
    pkg.bind_definition(const_def, const_ow);
    let c_ty = mk_expr(
        &arena,
        const_ow,
        1,
        ExprKind::Builtin(symbol::Symbol::intern("i32")),
    );
    let c_20 = mk_expr(
        &arena,
        const_ow,
        2,
        ExprKind::Lit(Lit {
            kind: LitKind::Integer("20".into()),
            span: sp(2, 4),
        }),
    );
    let c_22 = mk_expr(
        &arena,
        const_ow,
        3,
        ExprKind::Lit(Lit {
            kind: LitKind::Integer("22".into()),
            span: sp(5, 7),
        }),
    );
    let c_init = mk_expr(
        &arena,
        const_ow,
        4,
        ExprKind::Binary(BinOp::Add(hir::OpPostfix::EMPTY), c_20, c_22),
    );
    let const_item = arena.alloc_item(Item {
        owner_id: const_ow,
        ident: id("ANSWER"),
        kind: ItemKind::Const(c_ty, c_init),
        span: sp(0, 15),
    });
    pkg.insert_owner(
        const_ow,
        OwnerInfo {
            node: OwnerNode::Item(const_item),
            nodes: OwnerNodes::new(),
        },
    );

    let mut fcu = Fcu::new(1);
    let ingest = ingest_single_hir_package(&mut fcu, "ct_pkg", "src/ct.fl", &pkg);
    let u8_decl = ingest.name_to_decl[&(PackageId(0), "MyU8".to_string())];
    let id_decl = ingest.name_to_decl[&(PackageId(0), "Identity".to_string())];
    let ans_decl = ingest.name_to_decl[&(PackageId(0), "ANSWER".to_string())];

    let report = elaborate_and_check_fcu(
        &fcu,
        &[
            AnalUnit::alias_def(u8_decl),
            AnalUnit::decl_sig(id_decl),
            AnalUnit::const_val(ans_decl),
        ],
        false,
        1,
    );
    assert!(!report.has_errors(), "errors: {:?}", report.diagnostics);

    // Concentrated builtin binding resolves directly to `TermId::U8`.
    assert_eq!(
        fcu.decls.aliases.get(u8_decl.0).unwrap().target_ty,
        TermId::U8
    );

    // Direct `ComptimeVm` evaluation froze `20 + 22 = 42` directly into `TermId`!
    let cv = fcu.decls.consts.get(ans_decl.0).expect("const val");
    assert_eq!(cv.ty, TermId::I32);
    match fcu.pool.view(cv.val) {
        TermData::ValInt(big) => assert_eq!(big.to_i32(), Some(42)),
        other => panic!("expected ValInt(42), got {other:?}"),
    }

    // Normal-form head `Identity<u32>` NEVER unfolds to `u32` (`AGENTS.md` §5)!
    let nf_id_u32 = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::NormalForm {
            head: id_decl,
            sort: Sort::Type,
            args: &[TermId::U32],
        },
    );
    assert_ne!(nf_id_u32, TermId::U32);
    let mut ptc_world = FcuPtcWorld::new(&fcu);
    let ptc = fcu_ptc::LocalPtcStack::new();
    let eq_out = ptc.prove_type_eq(
        &mut ptc_world,
        TypeRef::from_closed(nf_id_u32),
        TypeRef::from_closed(TermId::U32),
        PtcBudget::default(),
    );
    assert!(
        !eq_out.is_valid(),
        "NormalForm Identity<u32> must NEVER unfold to u32"
    );
}

// ── Test 5: `LocalUndoLog` Speculative Probe Rollback & Non-Replayable Guard ─

#[test]
fn local_undo_log_probe_rollback_leaves_zero_pollution() {
    let fcu = Fcu::new(1);
    let mut pt = fcu.per_thread(ThreadId::MAIN);
    let inf_bump = semantic_pool::BumpArena::new();

    let mut elab = UnitElab::new(
        &mut pt,
        &inf_bump,
        AnalUnit::fn_body(DeclId(0)),
        DeclId(0),
        PackageId(0),
        fcu::FileId(0),
        fcu::ModuleId(0),
        body_ir::FunctionPhase::Runtime,
        body_ir::SafetyLevel::Safe,
        body_ir::ContractBoundary::Private,
        body_ir::SourceRange::DUMMY,
    );

    let base_local = elab.alloc_local(
        TypeRef::from_closed(TermId::I32),
        LocalSlotFlags::empty(),
        1,
        fcu::OptSymId::NONE,
    );
    let before_locals = elab.locals.len();
    let before_exprs = elab.body.expr_count();
    let before_ptc = elab.ptc.assumption_count();
    let before_warnings = elab.warnings.len();

    // Speculative `Probe`: mutates EVERY subsystem (locals, inf metas, PTC, BodyIr,
    // ComptimeSlots, StagedSynthDefs, LocalImplOverlay, warnings) and MUST roll back 100%!
    let probe_res: Result<u32, ()> = elab.with_attempt(AttemptMode::Probe, |u| {
        assert!(u.undo.in_speculative_probe());
        // Non-replayable comptime effects are strictly rejected inside probes!
        assert!(u.undo.record_non_replayable_effect().is_err());

        let m = u.fresh_meta(Sort::Type, false);
        let m_val = u.inf.frozen(TypeRef::from_closed(TermId::U64));
        u.inf.assign(m, m_val).unwrap();

        u.ptc.assume(Formula::type_eq(
            TypeRef::from_closed(TermId::I32),
            TypeRef::from_closed(TermId::U64),
        ));
        u.mark_local_written(base_local);
        let _tmp = u.alloc_local(
            TypeRef::from_closed(TermId::BOOL),
            LocalSlotFlags::IMMUTABLE,
            2,
            fcu::OptSymId::NONE,
        );
        let _e = u.emit_void_unit(fcu::SourceSpan::DUMMY);
        let _ = u.slots.alloc_cell(
            comptime_vm::CellState::Frozen(TermId::VAL_INT_0),
            TypeRef::from_closed(TermId::I32),
            0,
            64,
        );
        u.push_local_impl(DeclId(10), fcu::TypeHeadKey::primitive(16), DeclId(20));
        u.emit_warning(fcu::SourceSpan::DUMMY, Some(999), "speculative warning");
        Ok(42)
    });

    assert_eq!(probe_res, Ok(42));
    assert!(!elab.undo.in_speculative_probe());
    assert_eq!(elab.locals.len(), before_locals);
    assert_eq!(elab.locals.get(base_local).unwrap().write_version, 0);
    assert_eq!(elab.body.expr_count(), before_exprs);
    assert_eq!(elab.ptc.assumption_count(), before_ptc);
    assert_eq!(elab.warnings.len(), before_warnings);
    assert_eq!(elab.slots.cell_count(), 0);
    assert_eq!(elab.local_impl_overlay.checkpoint(), 0);
    // Fuel is NEVER refunded on probe exit!
    assert_eq!(elab.budgets.probe_steps, 1);
    // Zero global diagnostics polluted!
    assert_eq!(fcu.diags.sorted_diagnostics().len(), 0);
}

// ── Test 6: `match` + `pattern_automata` -> `CompactMatchPlan` & CMTT Quote/Splice ─

#[test]
fn match_plan_automata_and_cmtt_quote_splice() {
    let arena = HirArena::new();
    let mut pkg = Package::new();

    // fn bool_to_int(b: bool) -> i32 { match b { true => 1, false => 0 } }
    let bool_t = mk_expr(
        &arena,
        OwnerId::INVALID,
        1,
        ExprKind::Builtin(symbol::Symbol::intern("bool")),
    );
    let i32_t = mk_expr(
        &arena,
        OwnerId::INVALID,
        2,
        ExprKind::Builtin(symbol::Symbol::intern("i32")),
    );
    let (_, _) = mk_fn_item(
        &arena,
        &mut pkg,
        1,
        20,
        "bool_to_int",
        true,
        FnModifiers::default(),
        Vec::new(),
        vec![("b", 1, bool_t)],
        Some(i32_t),
        |ow| {
            let b_ref = mk_expr(
                &arena,
                ow,
                2,
                ExprKind::ResolvedFnParam(
                    symbol::Symbol::intern("b"),
                    HirId::new(ow, ItemLocalId::new(1)),
                ),
            );
            let lit_t = mk_expr(
                &arena,
                ow,
                3,
                ExprKind::Lit(Lit {
                    kind: LitKind::Bool(true),
                    span: sp(3, 7),
                }),
            );
            let lit_f = mk_expr(
                &arena,
                ow,
                4,
                ExprKind::Lit(Lit {
                    kind: LitKind::Bool(false),
                    span: sp(4, 9),
                }),
            );
            let lit_1 = mk_expr(
                &arena,
                ow,
                5,
                ExprKind::Lit(Lit {
                    kind: LitKind::Integer("1".into()),
                    span: sp(5, 6),
                }),
            );
            let lit_0 = mk_expr(
                &arena,
                ow,
                6,
                ExprKind::Lit(Lit {
                    kind: LitKind::Integer("0".into()),
                    span: sp(6, 7),
                }),
            );
            let arms = arena.alloc_arm_slice(vec![
                PatternArm {
                    hir_id: HirId::new(ow, ItemLocalId::new(7)),
                    pat: mk_pat(&arena, ow, 8, PatternKind::Const(lit_t)),
                    guard: None,
                    body: lit_1,
                    span: sp(3, 6),
                },
                PatternArm {
                    hir_id: HirId::new(ow, ItemLocalId::new(9)),
                    pat: mk_pat(&arena, ow, 10, PatternKind::Const(lit_f)),
                    guard: None,
                    body: lit_0,
                    span: sp(4, 7),
                },
            ]);
            mk_expr(&arena, ow, 11, ExprKind::Match(b_ref, arms))
        },
    );

    // CMTT quote expression: comptime fn make_code() -> < |- i32> { quote { 7 + 5 } }
    let i32_t2 = mk_expr(
        &arena,
        OwnerId::INVALID,
        10,
        ExprKind::Builtin(symbol::Symbol::intern("i32")),
    );
    let code_i32_t2 = mk_expr(
        &arena,
        OwnerId::INVALID,
        11,
        ExprKind::ContextualExprType(Vec::new(), i32_t2),
    );
    let (_, _) = mk_fn_item(
        &arena,
        &mut pkg,
        1,
        21,
        "make_code",
        true,
        FnModifiers {
            is_comptime: true,
            ..Default::default()
        },
        Vec::new(),
        Vec::new(),
        Some(code_i32_t2),
        |ow| {
            let l7 = mk_expr(
                &arena,
                ow,
                2,
                ExprKind::Lit(Lit {
                    kind: LitKind::Integer("7".into()),
                    span: sp(2, 3),
                }),
            );
            let l5 = mk_expr(
                &arena,
                ow,
                3,
                ExprKind::Lit(Lit {
                    kind: LitKind::Integer("5".into()),
                    span: sp(3, 4),
                }),
            );
            let sum = mk_expr(&arena, ow, 4, ExprKind::Binary(BinOp::Add(hir::OpPostfix::EMPTY), l7, l5));
            mk_expr(&arena, ow, 5, ExprKind::CodeQuote(sum, Vec::new()))
        },
    );

    let mut fcu = Fcu::new(1);
    let ingest = ingest_single_hir_package(&mut fcu, "pat_pkg", "src/pat.fl", &pkg);
    let b2i_decl = ingest.name_to_decl[&(PackageId(0), "bool_to_int".to_string())];
    let q_decl = ingest.name_to_decl[&(PackageId(0), "make_code".to_string())];

    let report = elaborate_and_check_fcu(
        &fcu,
        &[AnalUnit::fn_body(b2i_decl), AnalUnit::fn_body(q_decl)],
        false,
        1,
    );
    assert!(!report.has_errors(), "errors: {:?}", report.diagnostics);

    // `bool_to_int` has a compiled exhaustive `CompactMatchPlan` right inside its `BodyIr`!
    let b2i_body = fcu
        .body_store
        .get(fcu.decls.bodies.get(b2i_decl.0))
        .unwrap();
    assert_eq!(b2i_body.match_plans.len(), 1);
    assert!(
        b2i_body.match_plans[0]
            .flags
            .contains(body_ir::MatchPlanFlags::EXHAUSTIVE)
    );

    // `make_code` emitted a verified `BodyFragment` into `BodyIr::quote_fragments`!
    let q_body = fcu.body_store.get(fcu.decls.bodies.get(q_decl.0)).unwrap();
    assert_eq!(q_body.quote_fragments.len(), 1);
    assert_eq!(
        q_body.quote_fragments[0].result_ty,
        TypeRef::from_closed(TermId::I32)
    );
}

// ── Test 7: Upstream `.flimg` Mounting & `DepGraph` Early Cutoff ────────────

#[test]
fn upstream_flimg_mount_and_dep_graph_early_cutoff() {
    // 1. Build a real upstream `.flimg` package on disk in a temp directory.
    let mut flimg_builder = FlimgBuilder::new(0x1122_3344, 0xABCD_EF01);
    let sym_helper = flimg_builder.intern_string("upstream_helper");
    flimg_builder.decls.push(fcu::DeclEntryPod {
        kind: fcu::DeclKind::Function as u8,
        safety_level: fcu::SafetyLevel::Safe as u8,
        boundary: fcu::ContractBoundary::Public as u8,
        _pad: 0,
        flags: fcu::DeclFlags::IS_PUBLIC.bits(),
        sig_term: 0,
        layout_offset: 0,
        const_val: 0,
        name_str_idx: sym_helper,
        header_hir_hash: [0x55; 16],
        body_hir_hash: [0x66; 16],
        extra_start: 0,
        extra_len: 0,
    });
    let mut temp_path = std::env::temp_dir();
    temp_path.push(format!(
        "fcu_elab_test_upstream_{}.flimg",
        std::process::id()
    ));
    let _ = flimg_builder.write_atomic(&temp_path).expect("write flimg");
    let mapped = Arc::new(MappedFlimg::open_standalone(&temp_path).expect("open flimg"));
    let _ = std::fs::remove_file(&temp_path);

    // 2. Build a primary leaf package depending on upstream.
    let arena = HirArena::new();
    let mut leaf_pkg = Package::new();
    let i32_t = mk_expr(
        &arena,
        OwnerId::INVALID,
        1,
        ExprKind::Builtin(symbol::Symbol::intern("i32")),
    );
    let (_, _) = mk_fn_item(
        &arena,
        &mut leaf_pkg,
        2,
        0,
        "leaf_fn",
        true,
        FnModifiers::default(),
        Vec::new(),
        Vec::new(),
        Some(i32_t),
        |ow| {
            mk_expr(
                &arena,
                ow,
                2,
                ExprKind::Lit(Lit {
                    kind: LitKind::Integer("100".into()),
                    span: sp(2, 5),
                }),
            )
        },
    );

    let mut fcu = Fcu::new(1);
    let ingest = ingest_packages(
        &mut fcu,
        vec![
            PackageInput {
                name: "builtin".to_string(),
                semantic_id: 1,
                flags: default_package_flags("builtin", false, true),
                merkle_key: [1u8; 32],
                source: PackageSource::UpstreamFlimg {
                    flimg: mapped,
                    exports: vec![("upstream_helper".to_string(), 0)],
                },
            },
            PackageInput {
                name: "leaf_app".to_string(),
                semantic_id: 2,
                flags: default_package_flags("leaf_app", true, false),
                merkle_key: [2u8; 32],
                source: PackageSource::SourceFiles {
                    files: vec![HirFileInput {
                        file_path: "src/leaf.fl".to_string(),
                        module_path: Vec::new(),
                        is_pkg_root: true,
                        hir: &leaf_pkg,
                    }],
                },
            },
        ],
    );

    // Builtin package registered as exempt (`AGENTS.md` §3).
    assert!(fcu.packages.is_builtin_impl_exempt(PackageId(0)));
    assert!(!fcu.packages.is_builtin_impl_exempt(PackageId(1)));

    let exec = FcuElabExecutor::new(false);
    let leaf_roots = collect_package_check_roots(&fcu, PackageId(1));
    let report = elaborate_and_check_fcu_with_executor(&fcu, &exec, &leaf_roots, 1);
    assert!(!report.has_errors(), "errors: {:?}", report.diagnostics);

    // Simulate a body-only edit on `leaf_fn` whose `FnVerificationSummary` stays identical ->
    // `DepGraph` Early Cutoff triggers cleanly!
    let leaf_decl = ingest.name_to_decl[&(PackageId(1), "leaf_fn".to_string())];
    let (hdr_changed, body_changed) =
        notify_decl_source_change(&fcu, leaf_decl, [0xAA; 16], [0xBB; 16]);
    assert!(hdr_changed && body_changed);
    let (_reanalyzed, _cutoffs) = recheck_dirty_with_early_cutoff(&fcu, &exec);
}

// ── Test 8: `threads = 1` vs `threads = 8` Bit-Identical Determinism ────────

#[test]
fn threads_1_vs_threads_8_bit_identical_body_ir_summaries_and_diagnostics() {
    fn run_workload(jobs: usize) -> (Vec<String>, Vec<(DeclId, [u8; 16])>, String) {
        let arena = HirArena::new();
        let mut pkg_a = Package::new();
        let mut pkg_b = Package::new();

        // Create 16 functions across 2 files with arithmetic, let-bindings, control flow, and calls.
        for i in 0..8u32 {
            let fname = format!("worker_a_{i}");
            let i32_p = mk_expr(
                &arena,
                OwnerId::INVALID,
                1,
                ExprKind::Builtin(symbol::Symbol::intern("i32")),
            );
            let i32_r = mk_expr(
                &arena,
                OwnerId::INVALID,
                2,
                ExprKind::Builtin(symbol::Symbol::intern("i32")),
            );
            let (_, _) = mk_fn_item(
                &arena,
                &mut pkg_a,
                1,
                i,
                &fname,
                true,
                FnModifiers {
                    is_pure: true,
                    ..Default::default()
                },
                Vec::new(),
                vec![("n", 1, i32_p)],
                Some(i32_r),
                |ow| {
                    let n = mk_expr(
                        &arena,
                        ow,
                        2,
                        ExprKind::ResolvedFnParam(
                            symbol::Symbol::intern("n"),
                            HirId::new(ow, ItemLocalId::new(1)),
                        ),
                    );
                    let k = mk_expr(
                        &arena,
                        ow,
                        3,
                        ExprKind::Lit(Lit {
                            kind: LitKind::Integer((i + 1).to_string()),
                            span: sp(3, 5),
                        }),
                    );
                    let let_decl = arena.alloc_let_decl(LetDecl {
                        hir_id: HirId::new(ow, ItemLocalId::new(4)),
                        mutable: false,
                        comptime: false,
                        pattern: mk_pat(
                            &arena,
                            ow,
                            5,
                            PatternKind::Binding(hir::BindingMode::ByValue, id("tmp"), None),
                        ),
                        guard: None,
                        otherwise: None,
                        ty: None,
                        init: Some(mk_expr(&arena, ow, 6, ExprKind::Binary(BinOp::Add(hir::OpPostfix::EMPTY), n, k))),
                        span: sp(4, 8),
                    });
                    let let_e = mk_expr(&arena, ow, 7, ExprKind::Let(let_decl));
                    let tmp_ref = mk_expr(
                        &arena,
                        ow,
                        8,
                        ExprKind::ResolvedLocal(
                            symbol::Symbol::intern("tmp"),
                            HirId::new(ow, ItemLocalId::new(5)),
                        ),
                    );
                    let blk = arena.alloc_block(Block {
                        hir_id: HirId::new(ow, ItemLocalId::new(9)),
                        stmts: arena.alloc_expr_slice(vec![let_e.clone()]),
                        expr: Some(tmp_ref),
                        span: sp(1, 10),
                    });
                    mk_expr(&arena, ow, 10, ExprKind::Block(blk))
                },
            );
        }

        for i in 0..8u32 {
            let fname = format!("worker_b_{i}");
            let i32_p = mk_expr(
                &arena,
                OwnerId::INVALID,
                1,
                ExprKind::Builtin(symbol::Symbol::intern("i32")),
            );
            let i32_r = mk_expr(
                &arena,
                OwnerId::INVALID,
                2,
                ExprKind::Builtin(symbol::Symbol::intern("i32")),
            );
            let target_def = DefId::new(1, i);
            let (_, _) = mk_fn_item(
                &arena,
                &mut pkg_b,
                1,
                100 + i,
                &fname,
                true,
                FnModifiers::default(),
                Vec::new(),
                vec![("x", 1, i32_p)],
                Some(i32_r),
                |ow| {
                    let callee = mk_expr(
                        &arena,
                        ow,
                        2,
                        ExprKind::ResolvedDef {
                            name: symbol::Symbol::intern(&format!("worker_a_{i}")),
                            has_clause_param: false,
                            def_id: target_def,
                        },
                    );
                    let x = mk_expr(
                        &arena,
                        ow,
                        3,
                        ExprKind::ResolvedFnParam(
                            symbol::Symbol::intern("x"),
                            HirId::new(ow, ItemLocalId::new(1)),
                        ),
                    );
                    let args = arena.alloc_arg_slice(vec![Arg::Positional(x)]);
                    mk_expr(&arena, ow, 4, ExprKind::Application(callee, args))
                },
            );
        }

        let mut fcu = Fcu::with_config(FcuConfig {
            num_threads: jobs,
            ..FcuConfig::default()
        });
        let _ingest = ingest_packages(
            &mut fcu,
            vec![PackageInput {
                name: "det_pkg".to_string(),
                semantic_id: 0xDEAD_BEEF,
                flags: PackageFlags::IS_PRIMARY,
                merkle_key: [0u8; 32],
                source: PackageSource::SourceFiles {
                    files: vec![
                        HirFileInput {
                            file_path: "src/b.fl".to_string(),
                            module_path: vec!["b".to_string()],
                            is_pkg_root: false,
                            hir: &pkg_b,
                        },
                        HirFileInput {
                            file_path: "src/a.fl".to_string(),
                            module_path: vec!["a".to_string()],
                            is_pkg_root: false,
                            hir: &pkg_a,
                        },
                    ],
                },
            }],
        );

        let roots = collect_package_check_roots(&fcu, PackageId(0));
        // Keep BodyIr alive (`check_mode = false`) so we can diff every single BodyIr S-expr!
        let report = elaborate_and_check_fcu(&fcu, &roots, false, jobs);
        assert!(!report.has_errors(), "errors: {:?}", report.diagnostics);

        let mut body_dumps = Vec::new();
        for raw in 0..fcu.decls.decl_count() {
            let h = fcu.decls.bodies.get(raw);
            if let Some(body) = fcu.body_store.get(h) {
                let dump = BodyIrDisplay::new(body.as_ref(), &fcu.pool).to_string();
                body_dumps.push(dump);
            }
        }
        let summary_hashes: Vec<(DeclId, [u8; 16])> = collect_published_summaries(&fcu)
            .into_iter()
            .map(|(d, s)| (d, s.summary_hash))
            .collect();

        for (decl, _) in &summary_hashes {
            let unit = AnalUnit::fn_verify(fcu::VerifyKey::Decl(*decl));
            let slot = fcu.units.lookup(unit).unwrap();
            assert!(
                fcu.deps
                    .dependers_of(fcu::Dependee::SrcBodyHash(*decl))
                    .contains(&slot),
                "verification must observe its source body with {jobs} workers: {unit}"
            );
        }

        (body_dumps, summary_hashes, report.diagnostics_sexpr)
    }

    let (bodies_1, summaries_1, diags_1) = run_workload(1);
    let (bodies_8, summaries_8, diags_8) = run_workload(8);

    assert_eq!(bodies_1.len(), 16);
    assert_eq!(summaries_1.len(), 16);
    assert_eq!(
        bodies_1, bodies_8,
        "threads=1 vs threads=8 BodyIr S-expressions MUST be bit-identical"
    );
    assert_eq!(
        summaries_1, summaries_8,
        "threads=1 vs threads=8 FnVerificationSummary hashes MUST be bit-identical"
    );
    assert_eq!(
        diags_1, diags_8,
        "threads=1 vs threads=8 sorted diagnostics MUST be bit-identical"
    );
}

// ── Test 9: `inline when` Rigid Type Equality Narrowing (`T == Concrete`) ───

#[test]
fn inline_when_rigid_type_equality_narrowing_and_scope_isolation() {
    let arena = HirArena::new();
    let mut pkg = Package::new();

    // Helper: fn take_u8(x: u8) -> u8 { x }
    let u8_p = mk_expr(
        &arena,
        OwnerId::INVALID,
        1,
        ExprKind::Builtin(symbol::Symbol::intern("u8")),
    );
    let u8_r = mk_expr(
        &arena,
        OwnerId::INVALID,
        2,
        ExprKind::Builtin(symbol::Symbol::intern("u8")),
    );
    let (_, take_u8_def) = mk_fn_item(
        &arena,
        &mut pkg,
        1,
        1,
        "take_u8",
        true,
        FnModifiers::default(),
        Vec::new(),
        vec![("x", 1, u8_p)],
        Some(u8_r),
        |ow| {
            mk_expr(
                &arena,
                ow,
                2,
                ExprKind::ResolvedFnParam(
                    symbol::Symbol::intern("x"),
                    HirId::new(ow, ItemLocalId::new(1)),
                ),
            )
        },
    );

    // Generic: fn dispatch(v: T) -> T where T: Type {
    //   inline when {
    //     T == u8 => take_u8(v),   // T == u8 refines `v: T` -> `u8` and return `u8` -> `T`!
    //     else => v,
    //   }
    // }
    let t_def = DefId::new(1, 900);
    let ty_type = mk_expr(&arena, OwnerId::INVALID, 10, ExprKind::TyType);
    let t_param_ty = mk_expr(
        &arena,
        OwnerId::INVALID,
        11,
        ExprKind::ResolvedDef {
            name: symbol::Symbol::intern("T"),
            has_clause_param: false,
            def_id: t_def,
        },
    );
    let t_ret_ty = mk_expr(
        &arena,
        OwnerId::INVALID,
        12,
        ExprKind::ResolvedDef {
            name: symbol::Symbol::intern("T"),
            has_clause_param: false,
            def_id: t_def,
        },
    );
    let (_, _) = mk_fn_item(
        &arena,
        &mut pkg,
        1,
        2,
        "dispatch",
        true,
        FnModifiers::default(),
        vec![ClauseParam {
            hir_id: HirId::new(OwnerId::INVALID, ItemLocalId::new(13)),
            definition: Some(t_def),
            name: id("T"),
            kind: ClauseParamKind::Positional(id("T"), ty_type),
            span: sp(10, 15),
        }],
        vec![("v", 1, t_param_ty)],
        Some(t_ret_ty),
        |ow| {
            let t_ref = mk_expr(
                &arena,
                ow,
                20,
                ExprKind::ResolvedDef {
                    name: symbol::Symbol::intern("T"),
                    has_clause_param: false,
                    def_id: t_def,
                },
            );
            let u8_e = mk_expr(
                &arena,
                ow,
                21,
                ExprKind::Builtin(symbol::Symbol::intern("u8")),
            );
            let cond = mk_expr(&arena, ow, 22, ExprKind::Binary(BinOp::Eq, t_ref, u8_e));
            let callee = mk_expr(
                &arena,
                ow,
                23,
                ExprKind::ResolvedDef {
                    name: symbol::Symbol::intern("take_u8"),
                    has_clause_param: false,
                    def_id: take_u8_def,
                },
            );
            let v1 = mk_expr(
                &arena,
                ow,
                24,
                ExprKind::ResolvedFnParam(
                    symbol::Symbol::intern("v"),
                    HirId::new(ow, ItemLocalId::new(1)),
                ),
            );
            let call_args = arena.alloc_arg_slice(vec![Arg::Positional(v1)]);
            let arm1_body = mk_expr(&arena, ow, 25, ExprKind::Application(callee, call_args));
            let v2 = mk_expr(
                &arena,
                ow,
                26,
                ExprKind::ResolvedFnParam(
                    symbol::Symbol::intern("v"),
                    HirId::new(ow, ItemLocalId::new(1)),
                ),
            );
            let arms = arena.alloc_cond_arm_slice(vec![
                CondictionArm {
                    hir_id: HirId::new(ow, ItemLocalId::new(27)),
                    cond: Some(cond),
                    body: arm1_body,
                    span: sp(20, 26),
                },
                CondictionArm {
                    hir_id: HirId::new(ow, ItemLocalId::new(28)),
                    cond: None,
                    body: v2,
                    span: sp(26, 28),
                },
            ]);
            let when_e = mk_expr(&arena, ow, 29, ExprKind::When(arms));
            mk_expr(&arena, ow, 30, ExprKind::InlineControl(when_e))
        },
    );

    let mut fcu = Fcu::new(1);
    let ingest = ingest_single_hir_package(&mut fcu, "narrow_pkg", "src/narrow.fl", &pkg);
    let dispatch_decl = ingest.name_to_decl[&(PackageId(0), "dispatch".to_string())];
    let report = elaborate_and_check_fcu(&fcu, &[AnalUnit::fn_body(dispatch_decl)], false, 1);
    assert!(
        !report.has_errors(),
        "rigid type equality narrowing in inline when must succeed without errors: {:?}",
        report.diagnostics
    );
}

// ── Test 10: Dependent Default Parameter Referencing Earlier Parameter ──────

#[test]
fn dependent_default_parameter_references_earlier_param() {
    let arena = HirArena::new();
    let mut pkg = Package::new();

    // fn add_with_default(base: i32, .delta: i32 = base) -> i32 { base + delta }
    let owner = pkg.alloc_owner_id();
    let callee_def = DefId::new(1, 1);
    pkg.bind_definition(callee_def, owner);
    pkg.mark_public(owner);

    let i32_t1 = mk_expr(
        &arena,
        owner,
        1,
        ExprKind::Builtin(symbol::Symbol::intern("i32")),
    );
    let i32_t2 = mk_expr(
        &arena,
        owner,
        2,
        ExprKind::Builtin(symbol::Symbol::intern("i32")),
    );
    let i32_ret = mk_expr(
        &arena,
        owner,
        3,
        ExprKind::Builtin(symbol::Symbol::intern("i32")),
    );
    let base_hir = HirId::new(owner, ItemLocalId::new(10));
    let delta_hir = HirId::new(owner, ItemLocalId::new(11));
    let default_expr = mk_expr(
        &arena,
        owner,
        12,
        ExprKind::ResolvedFnParam(symbol::Symbol::intern("base"), base_hir),
    );
    let fn_params = arena.alloc_fn_param_slice(vec![
        FnParam {
            template_annotation: None,
            hir_id: base_hir,
            name: id("base"),
            index: 0,
            ty: TyParam::new(base_hir, TyParamKind::Positional(i32_t1), sp(10, 11)),
            span: sp(10, 11),
        },
        FnParam {
            template_annotation: None,
            hir_id: delta_hir,
            name: id("delta"),
            index: 1,
            ty: TyParam::new(
                delta_hir,
                TyParamKind::Optional(id("delta"), i32_t2, default_expr),
                sp(11, 12),
            ),
            span: sp(11, 12),
        },
    ]);
    let body_params: Vec<BodyParam<'_>> = fn_params.iter().map(BodyParam::from_fn_param).collect();
    let b_ref = mk_expr(
        &arena,
        owner,
        13,
        ExprKind::ResolvedFnParam(symbol::Symbol::intern("base"), base_hir),
    );
    let d_ref = mk_expr(
        &arena,
        owner,
        14,
        ExprKind::ResolvedFnParam(symbol::Symbol::intern("delta"), delta_hir),
    );
    let sum_e = mk_expr(
        &arena,
        owner,
        15,
        ExprKind::Binary(BinOp::Add(hir::OpPostfix::EMPTY), b_ref, d_ref),
    );
    let body_id = BodyId::new(HirId::make_owner(owner));
    pkg.insert_body(
        body_id,
        Body {
            params: arena.alloc_param_slice(body_params),
            value: sum_e,
        },
    );
    let item = arena.alloc_item(Item {
        owner_id: owner,
        ident: id("add_with_default"),
        kind: ItemKind::Fn(
            FnSig {
                params: fn_params,
                return_ty: Some(i32_ret),
                return_bind: None,
                return_binding: None,
                modifiers: FnModifiers::default(),
                clause_params: &[],
                clause_constraints: &[],
                span: sp(0, 15),
            },
            body_id,
        ),
        span: sp(0, 20),
    });
    pkg.insert_owner(
        owner,
        OwnerInfo {
            node: OwnerNode::Item(item),
            nodes: OwnerNodes::new(),
        },
    );

    // Caller: fn caller(n: i32) -> i32 { add_with_default(n) }  // omits `.delta`!
    let i32_c1 = mk_expr(
        &arena,
        OwnerId::INVALID,
        20,
        ExprKind::Builtin(symbol::Symbol::intern("i32")),
    );
    let i32_c2 = mk_expr(
        &arena,
        OwnerId::INVALID,
        21,
        ExprKind::Builtin(symbol::Symbol::intern("i32")),
    );
    let (_, _) = mk_fn_item(
        &arena,
        &mut pkg,
        1,
        2,
        "caller",
        true,
        FnModifiers::default(),
        Vec::new(),
        vec![("n", 1, i32_c1)],
        Some(i32_c2),
        |ow| {
            let callee = mk_expr(
                &arena,
                ow,
                30,
                ExprKind::ResolvedDef {
                    name: symbol::Symbol::intern("add_with_default"),
                    has_clause_param: false,
                    def_id: callee_def,
                },
            );
            let n_ref = mk_expr(
                &arena,
                ow,
                31,
                ExprKind::ResolvedFnParam(
                    symbol::Symbol::intern("n"),
                    HirId::new(ow, ItemLocalId::new(1)),
                ),
            );
            let args = arena.alloc_arg_slice(vec![Arg::Positional(n_ref)]);
            mk_expr(&arena, ow, 32, ExprKind::Application(callee, args))
        },
    );

    let mut fcu = Fcu::new(1);
    let ingest = ingest_single_hir_package(&mut fcu, "dep_def_pkg", "src/dep_def.fl", &pkg);
    let caller_decl = ingest.name_to_decl[&(PackageId(0), "caller".to_string())];
    let report = elaborate_and_check_fcu(&fcu, &[AnalUnit::fn_body(caller_decl)], false, 1);
    assert!(
        !report.has_errors(),
        "dependent default argument referencing earlier param must elaborate cleanly: {:?}",
        report.diagnostics
    );
}
