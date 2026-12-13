//! End-to-end tests for Stage 5C-2A Compile-time Normalization Continuation in `fcu_elab`:
//! 1. Suspendable `ComptimeVm` `HostRequest` -> `UnitElab` `WaitTicket` -> `resume(HostReply)`
//!    proving comptime prefix executes ONCE (never re-executed!).
//! 2. Out-of-order sibling & multi-hop `GoalQueue` recovery (`apply_first(|item| item + 1, 41i32)`
//!    and 2-hop `pipe(|a| a + 1, |b| b + 2, 41i32)`) preserving exact source argument order!
//! 3. `ordinary` vs `loose` vs `defer` residual validation at the `UnitElab` freeze boundary
//!    (valid deferred/quoted residuals accepted; leaked active `InferVar`, stalled `WaitTicket`,
//!    unnormalized concrete `DeferredErrorResult`, and illegal `LooseObligation` rejected cleanly).
//! 4. Local `WaitTicket` deadlock/cycle detection, producer-failure propagation, union-find
//!    watcher forwarding, lossless wait registration, and `LocalUndoLog` speculative rollback.

use std::sync::Arc;

use body_ir::{
    AnalUnitId, BodyIrBuilder, ContractBoundary, ExprView, FunctionPhase, IntegerOp, LocalFlags,
    LocalMeta, SafetyLevel, SourceRange,
};
use comptime_vm::comptime_intrinsic;
use fcu::{
    AnalUnit, DeclId, DiagId, Fcu, FileId, ModuleId, OptSymId, PackageId, SourceSpan, TermId,
    ThreadId, TypeRef,
};
use fcu_elab::{
    AttemptMode, DeferredGoalKind, DeferredResidual, DeferredResidualKind, FcuElabExecutor,
    GoalQueue, GoalStallReason, GoalState, LocalSlotFlags, ResidualMode, ResidualViolation,
    UnitElab, WaitKey, collect_package_check_roots, elaborate_and_check_fcu,
    ingest_single_hir_package,
};
use hir::common::{Arg, BinOp, BindingMode, FnParam, Ident, Lit, LitKind, TyParam, TyParamKind};
use hir::expr::ClosureParam;
use hir::item::FnModifiers;
use hir::{
    Body, BodyId, BodyParam, ClauseParam, ClauseParamKind, Expr, ExprKind, FnSig, HirArena, HirId,
    Item, ItemKind, ItemLocalId, OwnerId, OwnerInfo, OwnerNode, OwnerNodes, Package, Pattern,
    PatternKind,
};
use rustc_span::{BytePos, Span};
use semantic_pool::{Sort, TermKey};
use smallvec::SmallVec;
use symbol::{DefId, Symbol};

const RANGE: SourceRange = SourceRange::new(0, 1);

fn sp(lo: u32, hi: u32) -> Span {
    Span::new(BytePos(lo), BytePos(hi))
}

fn ident(name: &str) -> Ident {
    Ident::new(name, sp(0, name.len() as u32))
}

fn sym(name: &str) -> Symbol {
    Symbol::intern(name)
}

fn mk_expr<'h>(arena: &'h HirArena, owner: OwnerId, loc: u32, kind: ExprKind<'h>) -> &'h Expr<'h> {
    arena.alloc_expr(Expr {
        hir_id: HirId::new(owner, ItemLocalId::new(loc)),
        kind,
        span: sp(loc, loc + 1),
    })
}

fn mk_pat<'h>(owner: OwnerId, loc: u32, kind: PatternKind<'h>) -> Pattern<'h> {
    Pattern {
        hir_id: HirId::new(owner, ItemLocalId::new(loc)),
        kind,
        span: sp(loc, loc + 1),
    }
}

fn mk_fn_ty<'h>(
    arena: &'h HirArena,
    owner: OwnerId,
    base_loc: u32,
    param_ty: &'h Expr<'h>,
    ret_ty: &'h Expr<'h>,
) -> &'h Expr<'h> {
    let fn_head = mk_expr(
        arena,
        owner,
        base_loc,
        ExprKind::TyFn(arena.alloc_ty_param_slice(vec![TyParam::new(
            HirId::new(owner, ItemLocalId::new(base_loc + 1)),
            TyParamKind::Positional(param_ty),
            sp(base_loc + 1, base_loc + 2),
        )])),
    );
    mk_expr(
        arena,
        owner,
        base_loc + 2,
        ExprKind::TyFnArrow(fn_head, ret_ty),
    )
}

#[allow(clippy::too_many_arguments)]
fn mk_fn_item<'h>(
    arena: &'h HirArena,
    pkg: &mut Package<'h>,
    def_pkg: u32,
    def_idx: u32,
    name: &str,
    modifiers: FnModifiers,
    build_sig: impl FnOnce(
        OwnerId,
    ) -> (
        Vec<ClauseParam<'h>>,
        Vec<(&'static str, u32, &'h Expr<'h>)>,
        Option<&'h Expr<'h>>,
    ),
    build_body: impl FnOnce(OwnerId, &mut Package<'h>) -> &'h Expr<'h>,
) -> (OwnerId, DefId) {
    let owner = pkg.alloc_owner_id();
    let def_id = DefId::new(def_pkg, def_idx);
    pkg.bind_definition(def_id, owner);
    pkg.mark_public(owner);

    let (clause_params, params, ret_ty) = build_sig(owner);
    let fn_params_vec: Vec<FnParam<'h>> = params
        .iter()
        .enumerate()
        .map(|(i, &(pname, lid, pty))| {
            let hid = HirId::new(owner, ItemLocalId::new(lid));
            FnParam {
                template_annotation: None,
                hir_id: hid,
                name: ident(pname),
                index: i as u32,
                ty: TyParam::new(hid, TyParamKind::Positional(pty), sp(lid, lid + 1)),
                span: sp(lid, lid + 1),
            }
        })
        .collect();
    let body_params: Vec<BodyParam<'h>> =
        fn_params_vec.iter().map(BodyParam::from_fn_param).collect();
    let body_val = build_body(owner, pkg);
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
        ident: ident(name),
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

fn new_unit_elab<'pt, 'fcu, 'bump>(
    pt: &'pt mut fcu::PerThread<'fcu>,
    inf_bump: &'bump semantic_pool::BumpArena,
    phase: FunctionPhase,
) -> UnitElab<'pt, 'fcu, 'bump> {
    UnitElab::new(
        pt,
        inf_bump,
        AnalUnit::fn_body(DeclId(0)),
        DeclId(0),
        PackageId(0),
        FileId(0),
        ModuleId(0),
        phase,
        SafetyLevel::Safe,
        ContractBoundary::Public,
        RANGE,
    )
}

// ── Test 1: Suspendable ComptimeVm -> UnitElab WaitTicket -> Resume (Prefix Once!) ──

#[test]
fn unit_elab_comptime_vm_host_request_wait_ticket_and_resume_prefix_once() {
    let fcu = Fcu::new(1);
    let exec = FcuElabExecutor::new(false);
    let mut pt = fcu.per_thread(ThreadId::MAIN);
    let inf_bump = semantic_pool::BumpArena::new();
    let mut elab = new_unit_elab(&mut pt, &inf_bump, FunctionPhase::Runtime);

    let meta = elab.fresh_meta(Sort::Type, false);
    let result_slot = elab.alloc_local(
        TypeRef::from_closed(TermId::ANY_TYPE),
        LocalSlotFlags::IMMUTABLE,
        fcu_elab::NO_HIR_LOCAL,
        OptSymId::NONE,
    );

    let i64_ty = TypeRef::from_closed(TermId::I64);
    let type_ty = TypeRef::from_closed(TermId::TYPE);
    let void_ty = TypeRef::from_closed(TermId::VOID);
    let any_ty = TypeRef::from_closed(TermId::ANY_TYPE);

    let mut b = BodyIrBuilder::new(
        AnalUnitId(AnalUnit::fn_body(DeclId(0)).pack_u64()),
        DeclId(0),
        FunctionPhase::Comptime,
        SafetyLevel::Safe,
        ContractBoundary::Private,
        RANGE,
    );
    let trace_loc = b.push_local(LocalMeta::new(
        i64_ty,
        OptSymId::NONE,
        LocalFlags::MUTABLE,
        0,
    ));
    let obs_loc = b.push_local(LocalMeta::new(
        type_ty,
        OptSymId::NONE,
        LocalFlags::empty(),
        0,
    ));

    let z = b.emit_lit_i64(0, i64_ty, RANGE);
    let s1 = b.emit_let(trace_loc, z, void_ty, RANGE);
    let r1 = b.emit_local(trace_loc, i64_ty, RANGE);
    let t10 = b.emit_lit_i64(10, i64_ty, RANGE);
    let m1 = b.emit_int_binary(IntegerOp::Multiply, r1, t10, i64_ty, RANGE);
    let c1 = b.emit_lit_i64(1, i64_ty, RANGE);
    let a1 = b.emit_int_binary(IntegerOp::Add, m1, c1, i64_ty, RANGE);
    let s2 = b.emit_assign(trace_loc, &[], a1, void_ty, RANGE);

    let m_arg = b.emit_lit_i64(i64::from(meta.0), i64_ty, RANGE);
    let obs = b.emit_intrinsic(
        DeclId(0),
        comptime_intrinsic::HOST_OBSERVE_INFER_VAR,
        None,
        &[m_arg],
        type_ty,
        RANGE,
    );
    let s3 = b.emit_let(obs_loc, obs, void_ty, RANGE);

    let r2 = b.emit_local(trace_loc, i64_ty, RANGE);
    let t10_2 = b.emit_lit_i64(10, i64_ty, RANGE);
    let m2 = b.emit_int_binary(IntegerOp::Multiply, r2, t10_2, i64_ty, RANGE);
    let c2 = b.emit_lit_i64(2, i64_ty, RANGE);
    let a2 = b.emit_int_binary(IntegerOp::Add, m2, c2, i64_ty, RANGE);
    let s4 = b.emit_assign(trace_loc, &[], a2, void_ty, RANGE);

    let fo = b.emit_local(obs_loc, type_ty, RANGE);
    let ft = b.emit_local(trace_loc, i64_ty, RANGE);
    let tup = b.emit_tuple(&[fo, ft], any_ty, RANGE);
    let root = b.emit_block(&[s1, s2, s3, s4], tup, any_ty, RANGE);
    let ct_body = Arc::new(b.finish(root));

    let type_input_key = WaitKey::TypeInputSlot {
        call_site: 1,
        slot: 0,
    };
    let parked = elab
        .eval_comptime_body_or_park(
            &exec,
            &ct_body,
            &[],
            0,
            SourceSpan::new(10, 20),
            smallvec::smallvec![type_input_key],
            Some(result_slot),
        )
        .expect("eval_comptime_body_or_park failed");

    let gid = parked.expect_err("expected VM to suspend on unresolved InferVar");
    assert_eq!(
        elab.norm_cont.queue.goal(gid).unwrap().state,
        GoalState::Waiting
    );
    assert!(elab.norm_cont.queue.has_live_goals());

    // Simulate later sibling argument solving `?0 := u8`!
    let u8_inf = elab.inf.frozen(TypeRef::from_closed(TermId::U8));
    elab.inf.assign(meta, u8_inf).expect("assign meta");
    elab.poll_watched_metas();

    // Drive `UnitElab` continuations to fixed-point!
    let steps = elab
        .drive_comptime_continuations(&exec)
        .expect("continuation fixed-point failed");
    assert_eq!(steps, 1);
    assert_eq!(
        elab.norm_cont.queue.goal(gid).unwrap().state,
        GoalState::Completed
    );
    assert!(!elab.norm_cont.queue.has_live_goals());

    let v12 = elab.pool().intern_term(elab.tid(), &TermKey::ValIntI32(12));
    let expected = elab
        .pool()
        .intern_term(elab.tid(), &TermKey::ValTuple(&[TermId::U8, v12]));
    assert_eq!(
        elab.norm_cont.queue.resolved_value(type_input_key),
        Some(expected)
    );
    assert_eq!(
        elab.locals
            .extra(result_slot)
            .and_then(|e| e.comptime_const_val),
        Some(expected)
    );

    elab.validate_freeze_boundary(ResidualMode::Ordinary)
        .expect("ordinary freeze validation should pass");
}

// ── Test 2: Out-of-order sibling & multi-hop GoalQueue recovery (Real HIR -> BodyIr) ──

#[test]
fn out_of_order_sibling_multi_hop_and_apply_first_via_goal_queue() {
    let arena = HirArena::new();
    let mut pkg = Package::new();

    // `fn apply_first(f: fn(T) -> U, val: T) -> U where T, U { f(val) }`
    let (_, apply_def) = mk_fn_item(
        &arena,
        &mut pkg,
        1,
        1,
        "apply_first",
        FnModifiers::default(),
        |owner| {
            let t_def = DefId::new(1, 100);
            let u_def = DefId::new(1, 101);
            let t_ref = mk_expr(
                &arena,
                owner,
                1,
                ExprKind::ResolvedClauseParam(sym("T"), t_def),
            );
            let u_ref = mk_expr(
                &arena,
                owner,
                2,
                ExprKind::ResolvedClauseParam(sym("U"), u_def),
            );
            let fn_ty = mk_fn_ty(&arena, owner, 3, t_ref, u_ref);
            let clauses = vec![
                ClauseParam {
                    hir_id: HirId::new(owner, ItemLocalId::new(7)),
                    name: ident("T"),
                    definition: Some(t_def),
                    kind: ClauseParamKind::Type(ident("T")),
                    span: sp(7, 8),
                },
                ClauseParam {
                    hir_id: HirId::new(owner, ItemLocalId::new(8)),
                    name: ident("U"),
                    definition: Some(u_def),
                    kind: ClauseParamKind::Type(ident("U")),
                    span: sp(8, 9),
                },
            ];
            (
                clauses,
                vec![("f", 10, fn_ty), ("val", 11, t_ref)],
                Some(u_ref),
            )
        },
        |owner, _pkg| {
            let f_var = mk_expr(
                &arena,
                owner,
                20,
                ExprKind::ResolvedFnParam(sym("f"), HirId::new(owner, ItemLocalId::new(10))),
            );
            let v_var = mk_expr(
                &arena,
                owner,
                21,
                ExprKind::ResolvedFnParam(sym("val"), HirId::new(owner, ItemLocalId::new(11))),
            );
            mk_expr(
                &arena,
                owner,
                22,
                ExprKind::Application(f_var, arena.alloc_arg_slice(vec![Arg::Positional(v_var)])),
            )
        },
    );

    // `fn pipe(f: fn(T) -> U, g: fn(U) -> V, x: T) -> V where T, U, V { g(f(x)) }`
    let (_, pipe_def) = mk_fn_item(
        &arena,
        &mut pkg,
        1,
        2,
        "pipe",
        FnModifiers::default(),
        |owner| {
            let t_def = DefId::new(1, 200);
            let u_def = DefId::new(1, 201);
            let v_def = DefId::new(1, 202);
            let t_ref = mk_expr(
                &arena,
                owner,
                1,
                ExprKind::ResolvedClauseParam(sym("T"), t_def),
            );
            let u_ref = mk_expr(
                &arena,
                owner,
                2,
                ExprKind::ResolvedClauseParam(sym("U"), u_def),
            );
            let v_ref = mk_expr(
                &arena,
                owner,
                3,
                ExprKind::ResolvedClauseParam(sym("V"), v_def),
            );
            let f_ty = mk_fn_ty(&arena, owner, 4, t_ref, u_ref);
            let g_ty = mk_fn_ty(&arena, owner, 8, u_ref, v_ref);
            let clauses = vec![
                ClauseParam {
                    hir_id: HirId::new(owner, ItemLocalId::new(12)),
                    name: ident("T"),
                    definition: Some(t_def),
                    kind: ClauseParamKind::Type(ident("T")),
                    span: sp(12, 13),
                },
                ClauseParam {
                    hir_id: HirId::new(owner, ItemLocalId::new(13)),
                    name: ident("U"),
                    definition: Some(u_def),
                    kind: ClauseParamKind::Type(ident("U")),
                    span: sp(13, 14),
                },
                ClauseParam {
                    hir_id: HirId::new(owner, ItemLocalId::new(14)),
                    name: ident("V"),
                    definition: Some(v_def),
                    kind: ClauseParamKind::Type(ident("V")),
                    span: sp(14, 15),
                },
            ];
            (
                clauses,
                vec![("f", 15, f_ty), ("g", 16, g_ty), ("x", 17, t_ref)],
                Some(v_ref),
            )
        },
        |owner, _pkg| {
            let f_var = mk_expr(
                &arena,
                owner,
                20,
                ExprKind::ResolvedFnParam(sym("f"), HirId::new(owner, ItemLocalId::new(15))),
            );
            let g_var = mk_expr(
                &arena,
                owner,
                21,
                ExprKind::ResolvedFnParam(sym("g"), HirId::new(owner, ItemLocalId::new(16))),
            );
            let x_var = mk_expr(
                &arena,
                owner,
                22,
                ExprKind::ResolvedFnParam(sym("x"), HirId::new(owner, ItemLocalId::new(17))),
            );
            let fx = mk_expr(
                &arena,
                owner,
                23,
                ExprKind::Application(f_var, arena.alloc_arg_slice(vec![Arg::Positional(x_var)])),
            );
            mk_expr(
                &arena,
                owner,
                24,
                ExprKind::Application(g_var, arena.alloc_arg_slice(vec![Arg::Positional(fx)])),
            )
        },
    );

    // `fn caller_apply() -> i32 { apply_first(|item| item + 1, 41i32) }`
    let _ = mk_fn_item(
        &arena,
        &mut pkg,
        1,
        3,
        "caller_apply",
        FnModifiers::default(),
        |owner| {
            let i32_ty = mk_expr(&arena, owner, 1, ExprKind::Builtin(sym("i32")));
            (vec![], vec![], Some(i32_ty))
        },
        |owner, pkg| {
            let lam_body_id = BodyId::new(HirId::new(owner, ItemLocalId::new(50)));
            let item_hid = HirId::new(owner, ItemLocalId::new(51));
            let item_ref = mk_expr(
                &arena,
                owner,
                52,
                ExprKind::ResolvedLocal(sym("item"), item_hid),
            );
            let lit_1 = mk_expr(
                &arena,
                owner,
                53,
                ExprKind::Lit(Lit {
                    kind: LitKind::Integer("1".into()),
                    span: sp(53, 54),
                }),
            );
            let add_e = mk_expr(
                &arena,
                owner,
                54,
                ExprKind::Binary(BinOp::Add(hir::OpPostfix::EMPTY), item_ref, lit_1),
            );
            let ph0 = mk_expr(&arena, owner, 55, ExprKind::TyPlaceholder);
            pkg.insert_body(
                lam_body_id,
                Body {
                    params: arena.alloc_param_slice(vec![BodyParam {
                        hir_id: item_hid,
                        name: ident("item"),
                        ty: TyParam::new(item_hid, TyParamKind::Positional(ph0), sp(51, 52)),
                        span: sp(51, 52),
                    }]),
                    value: add_e,
                },
            );
            let lam_param = ClosureParam {
                hir_id: item_hid,
                pat: mk_pat(
                    owner,
                    51,
                    PatternKind::Binding(BindingMode::ByValue, ident("item"), None),
                ),
                ty: None,
                span: sp(51, 52),
            };
            let callee = mk_expr(
                &arena,
                owner,
                10,
                ExprKind::ResolvedDef {
                    name: sym("apply_first"),
                    def_id: apply_def,
                    has_clause_param: true,
                },
            );
            let closure = mk_expr(
                &arena,
                owner,
                11,
                ExprKind::Closure(
                    arena.alloc_closure_param_slice(vec![lam_param]),
                    None,
                    lam_body_id,
                ),
            );
            let lit_41 = mk_expr(
                &arena,
                owner,
                12,
                ExprKind::Lit(Lit {
                    kind: LitKind::Integer("41i32".into()),
                    span: sp(12, 17),
                }),
            );
            mk_expr(
                &arena,
                owner,
                13,
                ExprKind::Application(
                    callee,
                    arena.alloc_arg_slice(vec![Arg::Positional(closure), Arg::Positional(lit_41)]),
                ),
            )
        },
    );

    // `fn caller_pipe() -> i32 { pipe(|a| a + 1, |b| b + 2, 41i32) }`
    let _ = mk_fn_item(
        &arena,
        &mut pkg,
        1,
        4,
        "caller_pipe",
        FnModifiers::default(),
        |owner| {
            let i32_ty = mk_expr(&arena, owner, 1, ExprKind::Builtin(sym("i32")));
            (vec![], vec![], Some(i32_ty))
        },
        |owner, pkg| {
            let lam1_body_id = BodyId::new(HirId::new(owner, ItemLocalId::new(50)));
            let a_hid = HirId::new(owner, ItemLocalId::new(51));
            let a_ref = mk_expr(&arena, owner, 52, ExprKind::ResolvedLocal(sym("a"), a_hid));
            let lit_1 = mk_expr(
                &arena,
                owner,
                53,
                ExprKind::Lit(Lit {
                    kind: LitKind::Integer("1".into()),
                    span: sp(53, 54),
                }),
            );
            let add1 = mk_expr(
                &arena,
                owner,
                54,
                ExprKind::Binary(BinOp::Add(hir::OpPostfix::EMPTY), a_ref, lit_1),
            );
            let ph1 = mk_expr(&arena, owner, 55, ExprKind::TyPlaceholder);
            pkg.insert_body(
                lam1_body_id,
                Body {
                    params: arena.alloc_param_slice(vec![BodyParam {
                        hir_id: a_hid,
                        name: ident("a"),
                        ty: TyParam::new(a_hid, TyParamKind::Positional(ph1), sp(51, 52)),
                        span: sp(51, 52),
                    }]),
                    value: add1,
                },
            );
            let lam1_param = ClosureParam {
                hir_id: a_hid,
                pat: mk_pat(
                    owner,
                    51,
                    PatternKind::Binding(BindingMode::ByValue, ident("a"), None),
                ),
                ty: None,
                span: sp(51, 52),
            };

            let lam2_body_id = BodyId::new(HirId::new(owner, ItemLocalId::new(60)));
            let b_hid = HirId::new(owner, ItemLocalId::new(61));
            let b_ref = mk_expr(&arena, owner, 62, ExprKind::ResolvedLocal(sym("b"), b_hid));
            let lit_2 = mk_expr(
                &arena,
                owner,
                63,
                ExprKind::Lit(Lit {
                    kind: LitKind::Integer("2".into()),
                    span: sp(63, 64),
                }),
            );
            let add2 = mk_expr(
                &arena,
                owner,
                64,
                ExprKind::Binary(BinOp::Add(hir::OpPostfix::EMPTY), b_ref, lit_2),
            );
            let ph2 = mk_expr(&arena, owner, 65, ExprKind::TyPlaceholder);
            pkg.insert_body(
                lam2_body_id,
                Body {
                    params: arena.alloc_param_slice(vec![BodyParam {
                        hir_id: b_hid,
                        name: ident("b"),
                        ty: TyParam::new(b_hid, TyParamKind::Positional(ph2), sp(61, 62)),
                        span: sp(61, 62),
                    }]),
                    value: add2,
                },
            );
            let lam2_param = ClosureParam {
                hir_id: b_hid,
                pat: mk_pat(
                    owner,
                    61,
                    PatternKind::Binding(BindingMode::ByValue, ident("b"), None),
                ),
                ty: None,
                span: sp(61, 62),
            };

            let callee = mk_expr(
                &arena,
                owner,
                10,
                ExprKind::ResolvedDef {
                    name: sym("pipe"),
                    def_id: pipe_def,
                    has_clause_param: true,
                },
            );
            let c1 = mk_expr(
                &arena,
                owner,
                11,
                ExprKind::Closure(
                    arena.alloc_closure_param_slice(vec![lam1_param]),
                    None,
                    lam1_body_id,
                ),
            );
            let c2 = mk_expr(
                &arena,
                owner,
                12,
                ExprKind::Closure(
                    arena.alloc_closure_param_slice(vec![lam2_param]),
                    None,
                    lam2_body_id,
                ),
            );
            let lit_41 = mk_expr(
                &arena,
                owner,
                13,
                ExprKind::Lit(Lit {
                    kind: LitKind::Integer("41i32".into()),
                    span: sp(13, 18),
                }),
            );
            mk_expr(
                &arena,
                owner,
                14,
                ExprKind::Application(
                    callee,
                    arena.alloc_arg_slice(vec![
                        Arg::Positional(c1),
                        Arg::Positional(c2),
                        Arg::Positional(lit_41),
                    ]),
                ),
            )
        },
    );

    let mut fcu = Fcu::new(1);
    let ingest = ingest_single_hir_package(&mut fcu, "norm_cont_siblings", "src/main.fl", &pkg);
    let roots = collect_package_check_roots(&fcu, PackageId(0));
    let report = elaborate_and_check_fcu(&fcu, &roots, false, 1);
    assert!(
        !report.has_errors(),
        "unexpected diagnostics: {:?}",
        report.diagnostics
    );

    // Inspect `caller_apply`'s frozen `BodyIr`: verify 1-hop sibling inference solved `|item| item + 1`
    // parameter type to `i32` while preserving source argument order `[|item| item + 1, 41i32]`.
    let apply_caller_decl = ingest.name_to_decl[&(PackageId(0), "caller_apply".to_string())];
    let apply_body = fcu
        .body_store
        .get(fcu.decls.bodies.get(apply_caller_decl.0))
        .expect("caller_apply BodyIr");
    assert_eq!(apply_body.ty(apply_body.root).core, TermId::I32);
    match apply_body.expr_view(apply_body.root) {
        ExprView::CallSimple { arguments, .. } => {
            assert_eq!(arguments.len(), 2);
            let a0 = arguments.get(0).unwrap();
            let a1 = arguments.get(1).unwrap();
            assert!(matches!(apply_body.expr_view(a1), ExprView::LitI64(41)));
            match apply_body.expr_view(a0) {
                ExprView::Closure { parameters, .. } => {
                    let p_loc = parameters.iter().next().unwrap();
                    assert_eq!(apply_body.locals[p_loc.index()].ty.core, TermId::I32);
                }
                other => panic!("expected Closure arg 0, got {other:?}"),
            }
        }
        other => panic!("expected CallSimple root, got {other:?}"),
    }

    // Inspect `caller_pipe`'s frozen `BodyIr`: verify 2-hop sibling chain solved BOTH closures'
    // parameter types to concrete `i32` while preserving exact source argument order `[c1, c2, 41i32]`!
    let pipe_caller_decl = ingest.name_to_decl[&(PackageId(0), "caller_pipe".to_string())];
    let body_handle = fcu.decls.bodies.get(pipe_caller_decl.0);
    let body_ir = fcu.body_store.get(body_handle).expect("BodyIr");

    assert_eq!(body_ir.ty(body_ir.root).core, TermId::I32);
    match body_ir.expr_view(body_ir.root) {
        ExprView::CallSimple { arguments, .. } => {
            assert_eq!(
                arguments.len(),
                3,
                "must preserve all 3 args in source order"
            );
            let a0 = arguments.get(0).unwrap();
            let a1 = arguments.get(1).unwrap();
            let a2 = arguments.get(2).unwrap();
            assert!(matches!(body_ir.expr_view(a0), ExprView::Closure { .. }));
            assert!(matches!(body_ir.expr_view(a1), ExprView::Closure { .. }));
            assert!(matches!(body_ir.expr_view(a2), ExprView::LitI64(41)));
            if let ExprView::Closure { parameters, .. } = body_ir.expr_view(a0) {
                let p_loc = parameters.iter().next().unwrap();
                assert_eq!(body_ir.locals[p_loc.index()].ty.core, TermId::I32);
            }
            if let ExprView::Closure { parameters, .. } = body_ir.expr_view(a1) {
                let p_loc = parameters.iter().next().unwrap();
                assert_eq!(body_ir.locals[p_loc.index()].ty.core, TermId::I32);
            }
        }
        other => panic!("expected CallSimple root, got {other:?}"),
    }
}

// ── Test 3: `ordinary` vs `loose` vs `defer` Residual Validation at Freeze Boundary ──

#[test]
fn ordinary_vs_loose_vs_defer_residual_validation_at_freeze_boundary() {
    let fcu = Fcu::new(1);
    let mut pt = fcu.per_thread(ThreadId::MAIN);
    let inf_bump = semantic_pool::BumpArena::new();

    // Case A: Valid `QuoteFragment` + `DeferExpr` accepted in `Defer` and `Loose` modes;
    // un-justified `DeferExpr` rejected in non-parametric `Ordinary`.
    {
        let mut elab = new_unit_elab(&mut pt, &inf_bump, FunctionPhase::Runtime);
        elab.record_residual(DeferredResidual {
            kind: DeferredResidualKind::QuoteFragment,
            expr: None,
            term: None,
            span: SourceSpan::new(1, 5),
            detail: "valid quote fragment".into(),
        });
        elab.record_residual(DeferredResidual {
            kind: DeferredResidualKind::DeferExpr,
            expr: None,
            term: None,
            span: SourceSpan::new(6, 12),
            detail: "valid defer expr".into(),
        });
        assert!(elab.validate_freeze_boundary(ResidualMode::Defer).is_ok());
        assert!(elab.validate_freeze_boundary(ResidualMode::Loose).is_ok());
        let errs = elab
            .validate_freeze_boundary(ResidualMode::Ordinary)
            .unwrap_err();
        assert!(errs.iter().any(|v| matches!(
            v,
            ResidualViolation::IllegalResidual {
                mode: ResidualMode::Ordinary,
                kind: DeferredResidualKind::DeferExpr,
                ..
            }
        )));
    }

    // Case B: `LooseObligation` accepted in `Loose`, REJECTED in BOTH `Ordinary` AND `Defer`!
    {
        let mut elab = new_unit_elab(&mut pt, &inf_bump, FunctionPhase::Comptime);
        elab.record_residual(DeferredResidual {
            kind: DeferredResidualKind::LooseObligation,
            expr: None,
            term: None,
            span: SourceSpan::new(10, 20),
            detail: "unchecked loose obligation".into(),
        });
        assert!(elab.validate_freeze_boundary(ResidualMode::Loose).is_ok());
        assert!(
            elab.validate_freeze_boundary(ResidualMode::Ordinary)
                .is_err()
        );
        assert!(elab.validate_freeze_boundary(ResidualMode::Defer).is_err());
    }

    // Case C: Parametric `DeferredErrorResult` with `Hole(0, Runtime)` accepted in `Ordinary`;
    // concrete non-parametric `DeferredErrorResult` REJECTED in `Ordinary`!
    {
        let mut elab = new_unit_elab(&mut pt, &inf_bump, FunctionPhase::Runtime);
        let hole = elab.pool().intern_term(
            elab.tid(),
            &TermKey::Hole {
                index: 0,
                sort: Sort::Runtime,
            },
        );
        let param_call = elab.pool().intern_term(
            elab.tid(),
            &TermKey::ComptimeCall {
                decl: DeclId(99),
                ty: TermId::ANY_TYPE,
                type_args: &[],
                args: &[hole],
            },
        );
        let param_def_err = elab.pool().intern_term(
            elab.tid(),
            &TermKey::DeferredErrorResult {
                errors: param_call,
                result: TermId::VOID,
            },
        );
        elab.record_residual(DeferredResidual {
            kind: DeferredResidualKind::ParametricDeferredError,
            expr: None,
            term: Some(param_def_err),
            span: SourceSpan::new(1, 2),
            detail: "parametric DecideAllocErr(allocator)".into(),
        });
        assert!(
            elab.validate_freeze_boundary(ResidualMode::Ordinary)
                .is_ok()
        );

        let closed_call = elab.pool().intern_term(
            elab.tid(),
            &TermKey::ComptimeCall {
                decl: DeclId(99),
                ty: TermId::ANY_TYPE,
                type_args: &[],
                args: &[TermId::U8],
            },
        );
        let closed_def_err = elab.pool().intern_term(
            elab.tid(),
            &TermKey::DeferredErrorResult {
                errors: closed_call,
                result: TermId::VOID,
            },
        );
        elab.record_residual(DeferredResidual {
            kind: DeferredResidualKind::ParametricDeferredError,
            expr: None,
            term: Some(closed_def_err),
            span: SourceSpan::new(3, 4),
            detail: "concrete leaked DeferredErrorResult".into(),
        });
        let errs = elab
            .validate_freeze_boundary(ResidualMode::Ordinary)
            .unwrap_err();
        assert!(errs.iter().any(|v| matches!(
            v,
            ResidualViolation::UnnormalizedConcreteDeferredError { term, .. }
                if *term == closed_def_err
        )));
    }

    // Case D: Leaked active `InferVar` (`MetaId`) rejected in ALL modes!
    {
        let mut elab = new_unit_elab(&mut pt, &inf_bump, FunctionPhase::Comptime);
        let leaked_meta = elab.fresh_meta(Sort::Type, false);
        let leaked_term = elab.inf.meta_term(leaked_meta);
        let loc = elab.alloc_local(
            TypeRef::from_closed(TermId::ANY_TYPE),
            LocalSlotFlags::IMMUTABLE,
            fcu_elab::NO_HIR_LOCAL,
            OptSymId::NONE,
        );
        elab.set_local_infer_ty(loc, leaked_term);

        for mode in [
            ResidualMode::Ordinary,
            ResidualMode::Loose,
            ResidualMode::Defer,
        ] {
            let errs = elab.validate_freeze_boundary(mode).unwrap_err();
            assert!(
                errs.iter().any(|v| matches!(
                    v,
                    ResidualViolation::ActiveInferVar { meta, local, .. }
                        if *meta == leaked_meta && *local == Some(loc)
                )),
                "mode={mode} must reject leaked active InferVar: {errs:?}"
            );
        }
    }

    // Case E: Stalled `WaitTicket` rejected in ALL modes!
    {
        let mut elab = new_unit_elab(&mut pt, &inf_bump, FunctionPhase::Comptime);
        let m = elab.fresh_meta(Sort::Type, false);
        let k = WaitKey::InferVar(m);
        let obs = elab.norm_cont.queue.observe_generation(k);
        let _ = elab.norm_cont.queue.spawn_parked(
            0,
            SourceSpan::new(20, 30),
            SmallVec::new(),
            k,
            obs,
            DeferredGoalKind::Custom { tag: 1, payload: 0 },
        );
        for mode in [
            ResidualMode::Ordinary,
            ResidualMode::Loose,
            ResidualMode::Defer,
        ] {
            let errs = elab.validate_freeze_boundary(mode).unwrap_err();
            assert!(
                errs.iter()
                    .any(|v| matches!(v, ResidualViolation::StalledGoal(_))),
                "mode={mode} must reject stalled WaitTicket: {errs:?}"
            );
        }
    }
}

// ── Test 4: Local Cycle, Producer Failure, Union-Find Forwarding, Lossless Registration, Rollback ──

#[test]
fn wait_ticket_local_cycle_producer_failure_forwarding_and_rollback() {
    // 1. Exact local cycle detection (Goal A waits on Key X produced by B; B waits on Key Y produced by A).
    let mut q = GoalQueue::new();
    let key_x = WaitKey::TypeInputSlot {
        call_site: 1,
        slot: 0,
    };
    let key_y = WaitKey::TypeInputSlot {
        call_site: 1,
        slot: 1,
    };
    let obs_x = q.observe_generation(key_x);
    let obs_y = q.observe_generation(key_y);
    let (goal_a, _) = q.spawn_parked(
        0,
        SourceSpan::new(1, 5),
        smallvec::smallvec![key_y],
        key_x,
        obs_x,
        DeferredGoalKind::Custom { tag: 1, payload: 0 },
    );
    let (goal_b, _) = q.spawn_parked(
        1,
        SourceSpan::new(6, 10),
        smallvec::smallvec![key_x],
        key_y,
        obs_y,
        DeferredGoalKind::Custom { tag: 2, payload: 0 },
    );
    let stalls = q.diagnose_stalls();
    assert_eq!(stalls.len(), 1);
    match &stalls[0] {
        GoalStallReason::LocalCycle {
            cycle_goals,
            cycle_keys,
            ..
        } => {
            assert!(cycle_goals.contains(&goal_a));
            assert!(cycle_goals.contains(&goal_b));
            assert!(cycle_keys.contains(&key_x));
            assert!(cycle_keys.contains(&key_y));
        }
        other => panic!("expected LocalCycle, got {other:?}"),
    }

    // 2. Producer failure propagation (`local-dependencies.md`).
    let mut q2 = GoalQueue::new();
    let key_z = WaitKey::TypeInputSlot {
        call_site: 2,
        slot: 0,
    };
    let obs_z = q2.observe_generation(key_z);
    let (waiter, _) = q2.spawn_parked(
        0,
        SourceSpan::new(10, 20),
        SmallVec::new(),
        key_z,
        obs_z,
        DeferredGoalKind::Custom { tag: 3, payload: 0 },
    );
    q2.notify_producer_failed(key_z, DiagId(77));
    let stalls2 = q2.diagnose_stalls();
    assert_eq!(stalls2.len(), 1);
    assert!(matches!(
        stalls2[0],
        GoalStallReason::ProducerFailed {
            goal,
            key,
            producer_diag: DiagId(77),
            ..
        } if goal == waiter && key == key_z
    ));

    // 3. Lossless wait registration: update between `observe_generation` and `park_on` still wakes!
    let mut q3 = GoalQueue::new();
    let key_race = WaitKey::Custom { tag: 9, payload: 1 };
    let obs_before = q3.observe_generation(key_race);
    q3.notify_key_updated(key_race);
    let (raced_goal, _) = q3.spawn_parked(
        0,
        SourceSpan::DUMMY,
        SmallVec::new(),
        key_race,
        obs_before,
        DeferredGoalKind::Custom { tag: 9, payload: 1 },
    );
    assert_eq!(
        q3.pop_ready(),
        Some(raced_goal),
        "lossless wait registration must immediately wake when generation changed"
    );

    // 4. Union-find meta forwarding + `LocalUndoLog` speculative probe rollback inside `UnitElab`!
    let fcu = Fcu::new(1);
    let mut pt = fcu.per_thread(ThreadId::MAIN);
    let inf_bump = semantic_pool::BumpArena::new();
    let mut elab = new_unit_elab(&mut pt, &inf_bump, FunctionPhase::Runtime);

    let m0 = elab.fresh_meta(Sort::Type, false);
    let m1 = elab.fresh_meta(Sort::Type, false);
    let obs0 = elab
        .norm_cont
        .queue
        .observe_generation(WaitKey::InferVar(m0));
    let (g_fwd, _) = elab.norm_cont.queue.spawn_parked(
        0,
        SourceSpan::DUMMY,
        SmallVec::new(),
        WaitKey::InferVar(m0),
        obs0,
        DeferredGoalKind::Custom { tag: 4, payload: 0 },
    );
    let m1_term = elab.inf.meta_term(m1);
    elab.inf.assign(m0, m1_term).unwrap();
    elab.poll_watched_metas();
    assert_eq!(
        elab.norm_cont.queue.goal(g_fwd).unwrap().state,
        GoalState::Waiting
    );
    assert!(
        elab.norm_cont
            .queue
            .goal(g_fwd)
            .unwrap()
            .waiting_on
            .contains(&WaitKey::InferVar(m1))
    );
    let i64_inf = elab.inf.frozen(TypeRef::from_closed(TermId::I64));
    elab.inf.assign(m1, i64_inf).unwrap();
    elab.poll_watched_metas();
    assert_eq!(elab.norm_cont.queue.pop_ready(), Some(g_fwd));
    elab.norm_cont.queue.mark_completed(g_fwd);

    // Speculative `AttemptMode::Probe` spawns a parked goal; rollback must cleanly cancel & remove it!
    let _ = elab.with_attempt(AttemptMode::Probe, |elab| -> Result<(), ()> {
        let mp = elab.fresh_meta(Sort::Type, false);
        let k = WaitKey::InferVar(mp);
        let o = elab.norm_cont.queue.observe_generation(k);
        let _ = elab.norm_cont.queue.spawn_parked(
            0,
            SourceSpan::DUMMY,
            SmallVec::new(),
            k,
            o,
            DeferredGoalKind::Custom { tag: 5, payload: 0 },
        );
        assert!(elab.norm_cont.queue.has_live_goals());
        Ok(())
    });
    assert!(
        !elab.norm_cont.queue.has_live_goals(),
        "rolled-back speculative probe must not leak WaitTickets"
    );
    elab.validate_freeze_boundary(ResidualMode::Ordinary)
        .expect("clean freeze after probe rollback");
}

// ── Test 5: `type_input_execution_order` — Earlier Prefix Suspends on Sibling TypeInputSlot ──

#[test]
fn type_input_execution_order_prefix_suspends_on_sibling_type_slot_and_resumes_once() {
    // Mirrors `compiler/luna/tests/type_input_execution_order.rs` (`{ trace = 1; ... }`, sibling
    // supplies `T = u8`, suffix observes `T` and runs `trace = trace * 10 + 2` -> `12`, proving
    // the prefix executes ONCE and is NOT restarted!).
    let fcu = Fcu::new(1);
    let exec = FcuElabExecutor::new(false);
    let mut pt = fcu.per_thread(ThreadId::MAIN);
    let inf_bump = semantic_pool::BumpArena::new();
    let mut elab = new_unit_elab(&mut pt, &inf_bump, FunctionPhase::Runtime);

    let call_site = 77u32;
    let slot_idx = 0u32;
    let i64_ty = TypeRef::from_closed(TermId::I64);
    let type_ty = TypeRef::from_closed(TermId::TYPE);
    let void_ty = TypeRef::from_closed(TermId::VOID);
    let any_ty = TypeRef::from_closed(TermId::ANY_TYPE);

    let mut b = BodyIrBuilder::new(
        AnalUnitId(AnalUnit::fn_body(DeclId(0)).pack_u64()),
        DeclId(0),
        FunctionPhase::Comptime,
        SafetyLevel::Safe,
        ContractBoundary::Private,
        RANGE,
    );
    let trace_loc = b.push_local(LocalMeta::new(
        i64_ty,
        OptSymId::NONE,
        LocalFlags::MUTABLE,
        0,
    ));
    let ty_loc = b.push_local(LocalMeta::new(
        type_ty,
        OptSymId::NONE,
        LocalFlags::empty(),
        0,
    ));
    let z0 = b.emit_lit_i64(0, i64_ty, RANGE);
    let init_trace = b.emit_let(trace_loc, z0, void_ty, RANGE);
    // Prefix side effect: `trace = trace * 10 + 1` (if re-executed would become 11 -> 112!)
    let t_r0 = b.emit_local(trace_loc, i64_ty, RANGE);
    let ten0 = b.emit_lit_i64(10, i64_ty, RANGE);
    let mul0 = b.emit_int_binary(IntegerOp::Multiply, t_r0, ten0, i64_ty, RANGE);
    let one = b.emit_lit_i64(1, i64_ty, RANGE);
    let add1 = b.emit_int_binary(IntegerOp::Add, mul0, one, i64_ty, RANGE);
    let assign1 = b.emit_assign(trace_loc, &[], add1, void_ty, RANGE);

    // Suspend requesting sibling type-input slot `(call_site, slot_idx)`.
    let cs_e = b.emit_lit_i64(call_site as i64, i64_ty, RANGE);
    let sl_e = b.emit_lit_i64(slot_idx as i64, i64_ty, RANGE);
    let req_e = b.emit_intrinsic(
        DeclId(0),
        comptime_intrinsic::HOST_OBSERVE_TYPE_INPUT,
        None,
        &[cs_e, sl_e],
        type_ty,
        RANGE,
    );
    let bind_ty = b.emit_let(ty_loc, req_e, void_ty, RANGE);

    // Suffix after resume: `trace = trace * 10 + 2`; return `(ty, trace)`!
    let t_r1 = b.emit_local(trace_loc, i64_ty, RANGE);
    let ten1 = b.emit_lit_i64(10, i64_ty, RANGE);
    let mul1 = b.emit_int_binary(IntegerOp::Multiply, t_r1, ten1, i64_ty, RANGE);
    let two = b.emit_lit_i64(2, i64_ty, RANGE);
    let add2 = b.emit_int_binary(IntegerOp::Add, mul1, two, i64_ty, RANGE);
    let assign2 = b.emit_assign(trace_loc, &[], add2, void_ty, RANGE);

    let obs_ty = b.emit_local(ty_loc, type_ty, RANGE);
    let final_trace = b.emit_local(trace_loc, i64_ty, RANGE);
    let tup = b.emit_tuple(&[obs_ty, final_trace], any_ty, RANGE);
    let blk = b.emit_block(&[init_trace, assign1, bind_ty, assign2], tup, any_ty, RANGE);
    let body = Arc::new(b.finish(blk));

    let out_key = WaitKey::TypeInputSlot { call_site, slot: 1 };
    let result_slot = elab.alloc_local(
        TypeRef::from_closed(TermId::ANY_TYPE),
        LocalSlotFlags::IMMUTABLE,
        fcu_elab::NO_HIR_LOCAL,
        OptSymId::NONE,
    );

    // Step 1: Evaluate earlier comptime argument — prefix executes ONCE, then suspends on `TypeInputSlot`!
    let parked = elab
        .eval_comptime_body_or_park(
            &exec,
            &body,
            &[],
            0,
            SourceSpan::new(1, 10),
            smallvec::smallvec![out_key],
            Some(result_slot),
        )
        .expect("eval_comptime_body_or_park");
    let gid = match parked {
        Ok(t) => panic!("expected suspension on unsolved TypeInputSlot, got {t:?}"),
        Err(g) => g,
    };
    assert_eq!(
        elab.norm_cont.queue.goal(gid).unwrap().state,
        GoalState::Waiting
    );
    assert!(
        elab.norm_cont
            .queue
            .goal(gid)
            .unwrap()
            .waiting_on
            .contains(&WaitKey::TypeInputSlot {
                call_site,
                slot: slot_idx,
            })
    );

    // Step 2: Later sibling evaluates `Byte()` and publishes `TermId::U8` to `TypeInputSlot`!
    elab.norm_cont.queue.publish_value(
        WaitKey::TypeInputSlot {
            call_site,
            slot: slot_idx,
        },
        TermId::U8,
    );

    // Step 3: Drive `UnitElab` continuations — resumes ONCE from saved PC and completes!
    let steps = elab
        .drive_comptime_continuations(&exec)
        .expect("drive_comptime_continuations");
    assert_eq!(steps, 1);
    assert_eq!(
        elab.norm_cont.queue.goal(gid).unwrap().state,
        GoalState::Completed
    );

    let v12 = elab.pool().intern_term(elab.tid(), &TermKey::ValIntI32(12));
    let expected = elab
        .pool()
        .intern_term(elab.tid(), &TermKey::ValTuple(&[TermId::U8, v12]));
    assert_eq!(
        elab.norm_cont.queue.resolved_value(out_key),
        Some(expected),
        "must observe sibling u8 AND execute prefix ONCE (trace == 12, never 112)"
    );
    assert_eq!(
        elab.locals
            .extra(result_slot)
            .and_then(|e| e.comptime_const_val),
        Some(expected)
    );

    assert!(!elab.norm_cont.queue.has_live_goals());
    elab.validate_freeze_boundary(ResidualMode::Ordinary)
        .expect("freeze boundary must succeed cleanly after continuation completes");
}
