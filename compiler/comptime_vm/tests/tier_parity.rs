//! Tier-0 (`eval_body_tier0`) vs Tier-1 (`eval_body_tier1`) bit-exact `TermId` parity tests
//! covering loops, recursion, match plans, optionals, error results, records, lists, bitvecs,
//! floats, closures, algebraic effects, normal forms, and budget exhaustion.

use std::sync::Arc;

use body_ir::{
    BodyFlags, BodyIr, BodyIrBuilder, CompactDagNode, CompactMatchPlan, ContractBoundary,
    EffectAbi, EffectHandlerInput, EffectOp, ErrorConversion, FloatOp, FunctionPhase, IntegerOp,
    LocalFlags, LocalMeta, MatchArmRef, MatchPlanFlags, RawOp, SafetyLevel, SourceRange, TypeRef,
};
use comptime_vm::{
    ComptimeServices, ComptimeVm, EmittedDiagnostic, ExecutionTier, FcuComptimeHost,
    StagedSynthDefs, VmBudget, VmError, VmVal, compile_body_ir,
};
use fcu::{
    AnalUnit, ContractBoundary as FcuBoundary, DeclFlags, DeclKind, DeclMeta, ElabError,
    ElabResult, Fcu, FileId, ModuleId, PackageId, PerThread, StableDefHash128, ThreadId,
    UnitExecutor,
};
use parking_lot::RwLock;
use rustc_hash::FxHashMap;
use semantic_pool::{
    DeclId, ExtraSlice, OptDeclId, OptSymId, OptTermId, Primitive, TermId, TermKey,
};

const SPAN: SourceRange = SourceRange { start: 0, end: 1 };

#[derive(Default)]
struct BodyMapExec {
    bodies: RwLock<FxHashMap<DeclId, Arc<BodyIr>>>,
}

impl BodyMapExec {
    fn register(&self, fcu: &Fcu, decl: DeclId, body: Arc<BodyIr>) {
        let handle = fcu.body_store.insert(Arc::clone(&body));
        fcu.decls.bodies.set(decl.0, handle);
        self.bodies.write().insert(decl, body);
    }
}

impl UnitExecutor for BodyMapExec {
    fn execute_unit(&self, pt: &mut PerThread<'_>, unit: AnalUnit) -> ElabResult<u32> {
        let decl = DeclId(unit.id);
        let handle = pt.fcu.decls.bodies.get(decl.0);
        if handle.is_live() {
            return Ok(handle.0);
        }
        Err(ElabError::MissingData(unit))
    }
}

fn alloc_fn_decl(fcu: &Fcu, name: &str, pure: bool) -> DeclId {
    let sym = fcu.pool.intern_sym(ThreadId::MAIN, name);
    let mut flags = DeclFlags::IS_COMPTIME;
    if pure {
        flags |= DeclFlags::IS_PURE;
    }
    fcu.decls.alloc_static_decl(DeclMeta {
        pkg: PackageId(0),
        kind: DeclKind::Function,
        boundary: FcuBoundary::Public,
        file: FileId(0),
        module: ModuleId(0),
        flags,
        hir_item: 0,
        name: sym,
        parent: OptDeclId::NONE,
        stable_hash: StableDefHash128::ZERO,
    })
}

fn eval_both_tiers(
    fcu: &Fcu,
    exec: &BodyMapExec,
    body: &Arc<BodyIr>,
    args: &[VmVal],
) -> [comptime_vm::VmResult<TermId>; 2] {
    let services = ComptimeServices::new();

    // Tier 0
    let t0 = {
        let mut pt = fcu.per_thread(ThreadId::MAIN);
        let mut host = FcuComptimeHost::with_services(&mut pt, exec, &services);
        let mut staged = StagedSynthDefs::new(AnalUnit::NONE, PackageId(0), FileId(0), ModuleId(0));
        let mut diags: Vec<EmittedDiagnostic> = Vec::new();
        let mut vm = ComptimeVm::new(
            &mut host,
            AnalUnit::NONE,
            VmBudget::default(),
            &mut staged,
            &mut diags,
        )
        .with_tier(ExecutionTier::Tier0Only);
        vm.eval_body_tier0(body, args)
    };

    // Tier 1
    let t1 = {
        let bc = compile_body_ir(Arc::clone(body), &fcu.pool, ThreadId::MAIN)
            .expect("Tier 1 compile failed");
        let mut pt = fcu.per_thread(ThreadId::MAIN);
        let mut host = FcuComptimeHost::with_services(&mut pt, exec, &services);
        let mut staged = StagedSynthDefs::new(AnalUnit::NONE, PackageId(0), FileId(0), ModuleId(0));
        let mut diags: Vec<EmittedDiagnostic> = Vec::new();
        let mut vm = ComptimeVm::new(
            &mut host,
            AnalUnit::NONE,
            VmBudget::default(),
            &mut staged,
            &mut diags,
        )
        .with_tier(ExecutionTier::Tier1Only);
        vm.eval_body_tier1(&bc, args)
    };

    [t0, t1]
}

fn assert_tier_parity(
    fcu: &Fcu,
    exec: &BodyMapExec,
    body: &Arc<BodyIr>,
    args: &[VmVal],
    expected: TermId,
) {
    let [t0, t1] = eval_both_tiers(fcu, exec, body, args);
    let t0 = t0.expect("Tier 0 eval failed");
    let t1 = t1.expect("Tier 1 eval failed");
    assert_eq!(t0, expected, "Tier 0 result mismatch");
    assert_eq!(t1, expected, "Tier 1 result mismatch");
    assert_eq!(t0, t1, "Tier 0 vs Tier 1 TermId divergence!");
}

#[test]
fn parity_loop_sum_with_break_and_continue() {
    let fcu = Fcu::new(1);
    let exec = BodyMapExec::default();
    let decl = alloc_fn_decl(&fcu, "sum_even", true);

    // Sum even numbers in 1..=10 using Loop + Continue (for odd) + Break (at > 10) => 30
    let mut b = BodyIrBuilder::new(
        body_ir::AnalUnitId(0),
        decl,
        FunctionPhase::Comptime,
        SafetyLevel::Safe,
        ContractBoundary::Public,
        SPAN,
    );
    b.header.flags |= BodyFlags::HAS_LOOPS | BodyFlags::PURE;
    let i_loc = b.push_local(LocalMeta::new(
        TypeRef::from_closed(TermId::I64),
        OptSymId::NONE,
        LocalFlags::MUTABLE,
        0,
    ));
    let acc_loc = b.push_local(LocalMeta::new(
        TypeRef::from_closed(TermId::I64),
        OptSymId::NONE,
        LocalFlags::MUTABLE,
        0,
    ));
    let lbl = b.push_local(LocalMeta::new(
        TypeRef::from_closed(TermId::UNIT),
        OptSymId::NONE,
        LocalFlags::LOOP_LABEL,
        0,
    ));

    let zero = b.emit_lit_i64(0, TypeRef::from_closed(TermId::I64), SPAN);
    let init_i = b.emit_let(i_loc, zero, TypeRef::from_closed(TermId::UNIT), SPAN);
    let init_acc = b.emit_let(acc_loc, zero, TypeRef::from_closed(TermId::UNIT), SPAN);

    // Inside loop: i = i + 1; if i > 10 { break }; if i % 2 != 0 { continue }; acc = acc + i;
    let read_i1 = b.emit_local(i_loc, TypeRef::from_closed(TermId::I64), SPAN);
    let one = b.emit_lit_i64(1, TypeRef::from_closed(TermId::I64), SPAN);
    let i_plus_1 = b.emit_int_binary(
        IntegerOp::Add,
        read_i1,
        one,
        TypeRef::from_closed(TermId::I64),
        SPAN,
    );
    let inc_i = b.emit_assign(
        i_loc,
        &[],
        i_plus_1,
        TypeRef::from_closed(TermId::UNIT),
        SPAN,
    );

    let read_i2 = b.emit_local(i_loc, TypeRef::from_closed(TermId::I64), SPAN);
    let ten = b.emit_lit_i64(10, TypeRef::from_closed(TermId::I64), SPAN);
    let gt_10 = b.emit_int_binary(
        IntegerOp::Greater,
        read_i2,
        ten,
        TypeRef::from_closed(TermId::BOOL),
        SPAN,
    );
    let do_break = b.emit_break(lbl, TypeRef::from_closed(TermId::UNIT), SPAN);
    let if_break = b.emit_if(
        gt_10,
        do_break,
        body_ir::ExprId::NONE,
        TypeRef::from_closed(TermId::UNIT),
        SPAN,
    );

    let read_i3 = b.emit_local(i_loc, TypeRef::from_closed(TermId::I64), SPAN);
    let two = b.emit_lit_i64(2, TypeRef::from_closed(TermId::I64), SPAN);
    let rem = b.emit_int_binary(
        IntegerOp::RemainderTrunc,
        read_i3,
        two,
        TypeRef::from_closed(TermId::I64),
        SPAN,
    );
    let is_odd = b.emit_int_binary(
        IntegerOp::NotEqual,
        rem,
        zero,
        TypeRef::from_closed(TermId::BOOL),
        SPAN,
    );
    let do_cont = b.emit_continue(lbl, TypeRef::from_closed(TermId::UNIT), SPAN);
    let if_odd = b.emit_if(
        is_odd,
        do_cont,
        body_ir::ExprId::NONE,
        TypeRef::from_closed(TermId::UNIT),
        SPAN,
    );

    let read_acc = b.emit_local(acc_loc, TypeRef::from_closed(TermId::I64), SPAN);
    let read_i4 = b.emit_local(i_loc, TypeRef::from_closed(TermId::I64), SPAN);
    let next_acc = b.emit_int_binary(
        IntegerOp::Add,
        read_acc,
        read_i4,
        TypeRef::from_closed(TermId::I64),
        SPAN,
    );
    let set_acc = b.emit_assign(
        acc_loc,
        &[],
        next_acc,
        TypeRef::from_closed(TermId::UNIT),
        SPAN,
    );

    let loop_body = b.emit_block(
        &[inc_i, if_break, if_odd, set_acc],
        body_ir::ExprId::NONE,
        TypeRef::from_closed(TermId::UNIT),
        SPAN,
    );
    let lp = b.emit_loop(lbl, loop_body, TypeRef::from_closed(TermId::UNIT), SPAN);
    let final_acc = b.emit_local(acc_loc, TypeRef::from_closed(TermId::I64), SPAN);
    let root = b.emit_block(
        &[init_i, init_acc, lp],
        final_acc,
        TypeRef::from_closed(TermId::I64),
        SPAN,
    );
    let body = Arc::new(b.finish(root));

    let expected = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::ValIntI32(30));
    assert_tier_parity(&fcu, &exec, &body, &[], expected);
}

#[test]
fn parity_recursive_fibonacci() {
    let fcu = Fcu::new(1);
    let exec = BodyMapExec::default();
    let fib_decl = alloc_fn_decl(&fcu, "fib", true);

    // fib(n) = if n <= 1 { n } else { fib(n - 1) + fib(n - 2) }
    let mut b = BodyIrBuilder::new(
        body_ir::AnalUnitId(0),
        fib_decl,
        FunctionPhase::Comptime,
        SafetyLevel::Safe,
        ContractBoundary::Public,
        SPAN,
    );
    b.header.flags |= BodyFlags::PURE;
    b.header.param_count = 1;
    let n_loc = b.push_local(LocalMeta::new(
        TypeRef::from_closed(TermId::I64),
        OptSymId::NONE,
        LocalFlags::PARAM,
        0,
    ));

    let n1 = b.emit_local(n_loc, TypeRef::from_closed(TermId::I64), SPAN);
    let one = b.emit_lit_i64(1, TypeRef::from_closed(TermId::I64), SPAN);
    let two = b.emit_lit_i64(2, TypeRef::from_closed(TermId::I64), SPAN);
    let cond = b.emit_int_binary(
        IntegerOp::LessEqual,
        n1,
        one,
        TypeRef::from_closed(TermId::BOOL),
        SPAN,
    );

    let n_then = b.emit_local(n_loc, TypeRef::from_closed(TermId::I64), SPAN);

    let f1 = b.emit_function(fib_decl, TypeRef::from_closed(TermId::ANY_TYPE), SPAN);
    let n_m1 = b.emit_int_binary(
        IntegerOp::Subtract,
        n1,
        one,
        TypeRef::from_closed(TermId::I64),
        SPAN,
    );
    let c1 = b.emit_call_simple(f1, &[n_m1], TypeRef::from_closed(TermId::I64), SPAN);

    let f2 = b.emit_function(fib_decl, TypeRef::from_closed(TermId::ANY_TYPE), SPAN);
    let n_m2 = b.emit_int_binary(
        IntegerOp::Subtract,
        n1,
        two,
        TypeRef::from_closed(TermId::I64),
        SPAN,
    );
    let c2 = b.emit_call_simple(f2, &[n_m2], TypeRef::from_closed(TermId::I64), SPAN);

    let sum = b.emit_int_binary(
        IntegerOp::Add,
        c1,
        c2,
        TypeRef::from_closed(TermId::I64),
        SPAN,
    );
    let root = b.emit_if(cond, n_then, sum, TypeRef::from_closed(TermId::I64), SPAN);
    let body = Arc::new(b.finish(root));
    exec.register(&fcu, fib_decl, Arc::clone(&body));

    let arg = VmVal::term(
        fcu.pool
            .intern_term(ThreadId::MAIN, &TermKey::ValIntI32(10)),
    );
    let expected = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::ValIntI32(55));
    assert_tier_parity(&fcu, &exec, &body, &[arg], expected);
}

#[test]
fn parity_optionals_error_results_and_match_plan_dag() {
    let fcu = Fcu::new(1);
    let exec = BodyMapExec::default();
    let decl = alloc_fn_decl(&fcu, "opt_err_match", true);
    let err_decl = fcu.decls.alloc_static_decl(DeclMeta {
        pkg: PackageId(0),
        kind: DeclKind::Enum,
        boundary: FcuBoundary::Public,
        file: FileId(0),
        module: ModuleId(0),
        flags: DeclFlags::empty(),
        hir_item: 0,
        name: fcu.pool.intern_sym(ThreadId::MAIN, "ParseErr"),
        parent: OptDeclId::NONE,
        stable_hash: StableDefHash128::ZERO,
    });
    let err_ty = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Nominal {
            decl: err_decl,
            args: &[],
        },
    );
    let err_res_ty = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::ErrorResult {
            errors: &[err_ty],
            result: TermId::I64,
        },
    );
    let opt_i64_ty = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Optional(TermId::I64));

    // Build a body that matches an Optional using a flat CompactMatchPlan DAG,
    // wraps the result in an ErrorResult(Success), then matches the ErrorResult!
    let mut b = BodyIrBuilder::new(
        body_ir::AnalUnitId(0),
        decl,
        FunctionPhase::Comptime,
        SafetyLevel::Safe,
        ContractBoundary::Public,
        SPAN,
    );
    b.header.param_count = 1;
    let opt_param = b.push_local(LocalMeta::new(
        TypeRef::from_closed(opt_i64_ty),
        OptSymId::NONE,
        LocalFlags::PARAM,
        0,
    ));
    let inner_loc = b.push_local(LocalMeta::new(
        TypeRef::from_closed(TermId::I64),
        OptSymId::NONE,
        LocalFlags::empty(),
        0,
    ));
    let ok_loc = b.push_local(LocalMeta::new(
        TypeRef::from_closed(TermId::I64),
        OptSymId::NONE,
        LocalFlags::empty(),
        0,
    ));

    // CompactMatchPlan DAG for Optional:
    // node 0: Switch(Optional, place=[], on_null=1, on_present=2)
    // node 1: Leaf(arm 0, no bindings)
    // node 2: Leaf(arm 1, no bindings)
    let mut dag_extra = Vec::new();
    let place_empty = body_ir::ExtraIdx::from_usize(dag_extra.len());
    dag_extra.push(0); // 0 steps
    let sw_cases = body_ir::ExtraIdx::from_usize(dag_extra.len());
    dag_extra.push(1); // on_null -> node 1
    dag_extra.push(2); // on_present -> node 2
    let plan = CompactMatchPlan {
        scrutinee_ty: TypeRef::from_closed(opt_i64_ty),
        flags: MatchPlanFlags::EXHAUSTIVE,
        dag_root: 0,
        dag_nodes: vec![
            CompactDagNode::switch(
                body_ir::switch_tag::OPTIONAL,
                place_empty,
                sw_cases,
                u32::MAX,
            ),
            CompactDagNode::leaf(0, body_ir::ExtraIdx(0), 0),
            CompactDagNode::leaf(1, body_ir::ExtraIdx(0), 0),
        ],
        dag_extra,
        list_views: Vec::new(),
        view_calls: Vec::new(),
        case_views: Vec::new(),
        unreachable_arms: Vec::new(),
    };
    let plan_idx = b.push_match_plan(plan);

    let p_absent = b.pat_optional_absent(SPAN);
    let p_bind = b.pat_binding(inner_loc, body_ir::PatId::NONE, SPAN);
    let p_present = b.pat_optional_present(p_bind, SPAN);

    let err_val = b.emit_variant(err_decl, 0, &[], TypeRef::from_closed(err_ty), SPAN);
    let fail_arm = b.emit_error_convert(
        ErrorConversion::Failure,
        err_val,
        TypeRef::from_closed(err_res_ty),
        SPAN,
    );

    let read_inner = b.emit_local(inner_loc, TypeRef::from_closed(TermId::I64), SPAN);
    let ten = b.emit_lit_i64(10, TypeRef::from_closed(TermId::I64), SPAN);
    let plus_ten = b.emit_int_binary(
        IntegerOp::Add,
        read_inner,
        ten,
        TypeRef::from_closed(TermId::I64),
        SPAN,
    );
    let ok_arm = b.emit_error_convert(
        ErrorConversion::Success,
        plus_ten,
        TypeRef::from_closed(err_res_ty),
        SPAN,
    );

    let read_opt = b.emit_local(opt_param, TypeRef::from_closed(opt_i64_ty), SPAN);
    let matched_err = b.emit_match(
        read_opt,
        plan_idx,
        &[
            MatchArmRef {
                pattern: p_absent,
                guard: body_ir::ExprId::NONE,
                body: fail_arm,
            },
            MatchArmRef {
                pattern: p_present,
                guard: body_ir::ExprId::NONE,
                body: ok_arm,
            },
        ],
        TypeRef::from_closed(err_res_ty),
        SPAN,
    );

    // Match the ErrorResult: Success(v) => v * 2, Failure(ParseErr) => -1
    let p_ok_bind = b.pat_binding(ok_loc, body_ir::PatId::NONE, SPAN);
    let p_ok = b.pat_error_result(OptTermId::NONE, p_ok_bind, SPAN);
    let p_err = b.pat_error_result(err_ty.some(), body_ir::PatId::NONE, SPAN);

    let read_ok = b.emit_local(ok_loc, TypeRef::from_closed(TermId::I64), SPAN);
    let two = b.emit_lit_i64(2, TypeRef::from_closed(TermId::I64), SPAN);
    let doubled = b.emit_int_binary(
        IntegerOp::Multiply,
        read_ok,
        two,
        TypeRef::from_closed(TermId::I64),
        SPAN,
    );
    let neg_one = b.emit_lit_i64(-1, TypeRef::from_closed(TermId::I64), SPAN);

    let root = b.emit_match(
        matched_err,
        body_ir::MatchPlanIdx::NONE,
        &[
            MatchArmRef {
                pattern: p_ok,
                guard: body_ir::ExprId::NONE,
                body: doubled,
            },
            MatchArmRef {
                pattern: p_err,
                guard: body_ir::ExprId::NONE,
                body: neg_one,
            },
        ],
        TypeRef::from_closed(TermId::I64),
        SPAN,
    );
    let body = Arc::new(b.finish(root));

    // Present(7) -> (7 + 10) * 2 = 34
    let present_7 = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::ValOptional {
            ty: opt_i64_ty,
            value: Some(fcu.pool.intern_term(ThreadId::MAIN, &TermKey::ValIntI32(7))),
        },
    );
    assert_tier_parity(
        &fcu,
        &exec,
        &body,
        &[VmVal::term(present_7)],
        fcu.pool
            .intern_term(ThreadId::MAIN, &TermKey::ValIntI32(34)),
    );

    // A stale candidate for the absent arm must not be executed for
    // a present value. Tier 0 must recover the same bindings as Tier 1.
    let mut stale = body.as_ref().clone();
    stale.match_plans[plan_idx.index()].dag_root = 1;
    assert_tier_parity(
        &fcu,
        &exec,
        &Arc::new(stale),
        &[VmVal::term(present_7)],
        fcu.pool
            .intern_term(ThreadId::MAIN, &TermKey::ValIntI32(34)),
    );

    // Absent -> -1
    let absent = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::ValOptional {
            ty: opt_i64_ty,
            value: None,
        },
    );
    assert_tier_parity(
        &fcu,
        &exec,
        &body,
        &[VmVal::term(absent)],
        TermId::VAL_INT_NEG1,
    );
}

#[test]
fn parity_records_lists_bitvecs_floats_and_closures() {
    let fcu = Fcu::new(1);
    let exec = BodyMapExec::default();
    let decl = alloc_fn_decl(&fcu, "mixed_ops", true);

    let x_sym = fcu.pool.intern_sym(ThreadId::MAIN, "x");
    let y_sym = fcu.pool.intern_sym(ThreadId::MAIN, "y");
    let rec_ty = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Record(&[(x_sym, TermId::I64), (y_sym, TermId::I64)]),
    );
    let list_ty = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Tuple(&[TermId::I64]));

    let mut b = BodyIrBuilder::new(
        body_ir::AnalUnitId(0),
        decl,
        FunctionPhase::Comptime,
        SafetyLevel::Safe,
        ContractBoundary::Public,
        SPAN,
    );
    let cap_loc = b.push_local(LocalMeta::new(
        TypeRef::from_closed(TermId::I64),
        OptSymId::NONE,
        LocalFlags::empty(),
        0,
    ));
    let param_loc = b.push_local(LocalMeta::new(
        TypeRef::from_closed(TermId::I64),
        OptSymId::NONE,
        LocalFlags::PARAM,
        0,
    ));

    // Build anonymous record { x: 12, y: 8 }, read named field .x
    let e12 = b.emit_lit_i64(12, TypeRef::from_closed(TermId::I64), SPAN);
    let e8 = b.emit_lit_i64(8, TypeRef::from_closed(TermId::I64), SPAN);
    let rec = b.emit_anon_record(&[e12, e8], TypeRef::from_closed(rec_ty), SPAN);
    let rx = b.emit_named_field(rec, x_sym, TypeRef::from_closed(TermId::I64), SPAN);

    // Concat two lists [rx] ++ [e8], index [1] => 8
    let l1 = b.emit_array(&[rx], TypeRef::from_closed(list_ty), SPAN);
    let l2 = b.emit_array(&[e8], TypeRef::from_closed(list_ty), SPAN);
    let cat = b.emit_binary(
        RawOp::LIST_CONCAT,
        l1,
        l2,
        TypeRef::from_closed(list_ty),
        SPAN,
    );
    let idx1 = b.emit_lit_i64(1, TypeRef::from_closed(TermId::USIZE), SPAN);
    let elem = b.emit_binary(
        RawOp::TYPE_LIST_INDEX,
        cat,
        idx1,
        TypeRef::from_closed(TermId::I64),
        SPAN,
    );

    // Bind capture = elem (8), create closure |p| p + capture, invoke with 3 => 11
    let init_cap = b.emit_let(cap_loc, elem, TypeRef::from_closed(TermId::UNIT), SPAN);
    let p_read = b.emit_local(param_loc, TypeRef::from_closed(TermId::I64), SPAN);
    let c_read = b.emit_local(cap_loc, TypeRef::from_closed(TermId::I64), SPAN);
    let cl_body = b.emit_int_binary(
        IntegerOp::Add,
        p_read,
        c_read,
        TypeRef::from_closed(TermId::I64),
        SPAN,
    );
    let cl = b.emit_closure(
        &[param_loc],
        &[body_ir::CaptureSpec {
            binding: cap_loc,
            ty: TypeRef::from_closed(TermId::I64),
            initializer: body_ir::ExprId::NONE,
        }],
        cl_body,
        TypeRef::from_closed(TermId::ANY_TYPE),
        SPAN,
    );
    let e3 = b.emit_lit_i64(3, TypeRef::from_closed(TermId::I64), SPAN);
    let cl_res = b.emit_call_simple(cl, &[e3], TypeRef::from_closed(TermId::I64), SPAN);

    // BitVec concat: 0b1010 (4b) ++ 0b0101 (4b) => 0b1010_0101 (8b), slice [2..6] => 0b1001 (9)
    let bv4_ty = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Primitive(Primitive::BitVec(4)));
    let bv_hi = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::ValBitVec {
            width: 4,
            words: &[0b1010],
        },
    );
    let bv_lo = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::ValBitVec {
            width: 4,
            words: &[0b0101],
        },
    );
    let e_hi = b.emit_lit_term(bv_hi, TypeRef::from_closed(bv4_ty), SPAN);
    let e_lo = b.emit_lit_term(bv_lo, TypeRef::from_closed(bv4_ty), SPAN);
    let bv8 = b.emit_binary(
        RawOp::BIT_CONCAT,
        e_hi,
        e_lo,
        TypeRef::from_closed(TermId::BV8),
        SPAN,
    );
    let sliced = b.emit_bit_slice(bv8, 2, 6, TypeRef::from_closed(bv4_ty), SPAN);

    // Float f64: 1.5 + 2.5 = 4.0
    let f1 = b.emit_lit_f64(1.5f64.to_bits(), TypeRef::from_closed(TermId::F64), SPAN);
    let f2 = b.emit_lit_f64(2.5f64.to_bits(), TypeRef::from_closed(TermId::F64), SPAN);
    let fsum = b.emit_float_binary(
        FloatOp::Add,
        f1,
        f2,
        TypeRef::from_closed(TermId::F64),
        SPAN,
    );

    let tup = b.emit_tuple(
        &[cl_res, sliced, fsum],
        TypeRef::from_closed(TermId::ANY_TYPE),
        SPAN,
    );
    let root = b.emit_block(
        &[init_cap],
        tup,
        TypeRef::from_closed(TermId::ANY_TYPE),
        SPAN,
    );
    let body = Arc::new(b.finish(root));

    let exp_bv = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::ValBitVec {
            width: 4,
            words: &[0b1001],
        },
    );
    let exp_f = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::ValFloat64(4.0f64.to_bits()));
    let expected = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::ValTuple(&[
            fcu.pool
                .intern_term(ThreadId::MAIN, &TermKey::ValIntI32(11)),
            exp_bv,
            exp_f,
        ]),
    );
    assert_tier_parity(&fcu, &exec, &body, &[], expected);
}

#[test]
fn parity_normal_form_head_never_unfolds_and_effects_work() {
    let fcu = Fcu::new(1);
    let exec = BodyMapExec::default();
    let id_head = alloc_fn_decl(&fcu, "Identity", true);
    let eff_op = alloc_fn_decl(&fcu, "Ask", false);

    // 1. NormalForm head Identity<u32> != u32 (`AGENTS.md` §5)
    let mut b = BodyIrBuilder::new(
        body_ir::AnalUnitId(0),
        id_head,
        FunctionPhase::Comptime,
        SafetyLevel::Safe,
        ContractBoundary::Public,
        SPAN,
    );
    let u32_ty = b.emit_type_value(
        TypeRef::from_closed(TermId::U32),
        TypeRef::from_closed(TermId::TYPE),
        SPAN,
    );
    let nf = b.emit_normal_form_type(
        id_head,
        &[body_ir::NormalFormArgumentInput::Value(u32_ty)],
        None,
        TypeRef::from_closed(TermId::TYPE),
        SPAN,
    );
    let eq = b.emit_type_equal(nf, u32_ty, TypeRef::from_closed(TermId::BOOL), SPAN);
    let body = Arc::new(b.finish(eq));
    assert_tier_parity(&fcu, &exec, &body, &[], TermId::VAL_FALSE);

    // 2. Algebraic effect handle/request/resume in comptime
    let mut eb = BodyIrBuilder::new(
        body_ir::AnalUnitId(0),
        eff_op,
        FunctionPhase::Comptime,
        SafetyLevel::Safe,
        ContractBoundary::Public,
        SPAN,
    );
    let req_arg_loc = eb.push_local(LocalMeta::new(
        TypeRef::from_closed(TermId::I64),
        OptSymId::NONE,
        LocalFlags::empty(),
        0,
    ));
    let e5 = eb.emit_lit_i64(5, TypeRef::from_closed(TermId::I64), SPAN);
    let req = eb.emit_effect_request(
        EffectOp {
            declaration: eff_op,
            arguments: ExtraSlice::EMPTY,
        },
        EffectAbi::Direct,
        0,
        TypeRef::from_closed(TermId::I64),
        &[e5],
        TypeRef::from_closed(TermId::I64),
        SPAN,
    );
    let comp = eb.emit_effect_computation(
        &[EffectOp {
            declaration: eff_op,
            arguments: ExtraSlice::EMPTY,
        }],
        req,
        TypeRef::from_closed(TermId::I64),
        SPAN,
    );
    let pat = eb.pat_binding(req_arg_loc, body_ir::PatId::NONE, SPAN);
    let r_arg = eb.emit_local(req_arg_loc, TypeRef::from_closed(TermId::I64), SPAN);
    let e100 = eb.emit_lit_i64(100, TypeRef::from_closed(TermId::I64), SPAN);
    let sum = eb.emit_int_binary(
        IntegerOp::Add,
        r_arg,
        e100,
        TypeRef::from_closed(TermId::I64),
        SPAN,
    );
    let resume = eb.emit_effect_resume(sum, TypeRef::from_closed(TermId::I64), SPAN);
    let handled = eb.emit_effect_handle(
        comp,
        &[EffectHandlerInput {
            operation: EffectOp {
                declaration: eff_op,
                arguments: ExtraSlice::EMPTY,
            },
            abi: EffectAbi::Direct,
            is_inline: false,
            fallback: None,
            signature: TypeRef::from_closed(TermId::I64),
            arms: &[MatchArmRef {
                pattern: pat,
                guard: body_ir::ExprId::NONE,
                body: resume,
            }],
        }],
        &[],
        TypeRef::from_closed(TermId::I64),
        SPAN,
    );
    let eff_body = Arc::new(eb.finish(handled));
    let expected = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::ValIntI32(105));
    assert_tier_parity(&fcu, &exec, &eff_body, &[], expected);
}

#[test]
fn parity_budget_exhaustion_infinite_loop() {
    let fcu = Fcu::new(1);
    let exec = BodyMapExec::default();
    let decl = alloc_fn_decl(&fcu, "inf", true);

    let mut b = BodyIrBuilder::new(
        body_ir::AnalUnitId(0),
        decl,
        FunctionPhase::Comptime,
        SafetyLevel::Safe,
        ContractBoundary::Public,
        SPAN,
    );
    b.header.flags |= BodyFlags::HAS_LOOPS;
    let lbl = b.push_local(LocalMeta::new(
        TypeRef::from_closed(TermId::UNIT),
        OptSymId::NONE,
        LocalFlags::LOOP_LABEL,
        0,
    ));
    let unit = b.emit_unit(TypeRef::from_closed(TermId::UNIT), SPAN);
    let lp = b.emit_loop(lbl, unit, TypeRef::from_closed(TermId::UNIT), SPAN);
    let body = Arc::new(b.finish(lp));

    for tier in [ExecutionTier::Tier0Only, ExecutionTier::Tier1Only] {
        let mut pt = fcu.per_thread(ThreadId::MAIN);
        let mut host = FcuComptimeHost::new(&mut pt, &exec);
        let mut staged = StagedSynthDefs::new(AnalUnit::NONE, PackageId(0), FileId(0), ModuleId(0));
        let mut diags = Vec::new();
        let mut vm = ComptimeVm::new(
            &mut host,
            AnalUnit::NONE,
            VmBudget::with_steps(200),
            &mut staged,
            &mut diags,
        )
        .with_tier(tier);
        let err = vm.eval_body(&body, &[]).unwrap_err();
        assert_eq!(err, VmError::BudgetExhausted);
    }
}

#[test]
fn parity_deep_recursion_and_auto_tier_up() {
    let fcu = Fcu::new(1);
    let exec = BodyMapExec::default();
    let decl = alloc_fn_decl(&fcu, "sum_down", true);

    // sum_down(n) = if n <= 0 { 0 } else { n + sum_down(n - 1) }
    let mut b = BodyIrBuilder::new(
        body_ir::AnalUnitId(0),
        decl,
        FunctionPhase::Comptime,
        SafetyLevel::Safe,
        ContractBoundary::Public,
        SPAN,
    );
    b.header.flags |= BodyFlags::PURE;
    b.header.param_count = 1;
    let n_loc = b.push_local(LocalMeta::new(
        TypeRef::from_closed(TermId::I64),
        OptSymId::NONE,
        LocalFlags::PARAM,
        0,
    ));

    let n1 = b.emit_local(n_loc, TypeRef::from_closed(TermId::I64), SPAN);
    let zero = b.emit_lit_i64(0, TypeRef::from_closed(TermId::I64), SPAN);
    let one = b.emit_lit_i64(1, TypeRef::from_closed(TermId::I64), SPAN);
    let cond = b.emit_int_binary(
        IntegerOp::LessEqual,
        n1,
        zero,
        TypeRef::from_closed(TermId::BOOL),
        SPAN,
    );
    let f_ref = b.emit_function(decl, TypeRef::from_closed(TermId::ANY_TYPE), SPAN);
    let n_m1 = b.emit_int_binary(
        IntegerOp::Subtract,
        n1,
        one,
        TypeRef::from_closed(TermId::I64),
        SPAN,
    );
    let rec = b.emit_call_simple(f_ref, &[n_m1], TypeRef::from_closed(TermId::I64), SPAN);
    let add = b.emit_int_binary(
        IntegerOp::Add,
        n1,
        rec,
        TypeRef::from_closed(TermId::I64),
        SPAN,
    );
    let root = b.emit_if(cond, zero, add, TypeRef::from_closed(TermId::I64), SPAN);
    let body = Arc::new(b.finish(root));
    exec.register(&fcu, decl, Arc::clone(&body));

    // Depth 40 -> 40 * 41 / 2 = 820 in BOTH Tier 0 and Tier 1!
    let arg_40 = VmVal::term(
        fcu.pool
            .intern_term(ThreadId::MAIN, &TermKey::ValIntI32(40)),
    );
    let expected = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::ValIntI32(820));
    assert_tier_parity(&fcu, &exec, &body, &[arg_40], expected);

    // Auto tier-up: `sum_down(10)` was already memoized during `sum_down(40)`, whereas
    // `sum_down(45)` must evaluate 45 -> 44 -> 43 -> 42 -> 41 before hitting the memoized `40`,
    // crossing `tier1_threshold: 3` and caching Tier-1 bytecode once in `services.bytecode_cache`!
    let services = ComptimeServices::new();
    let arg_45 = VmVal::term(
        fcu.pool
            .intern_term(ThreadId::MAIN, &TermKey::ValIntI32(45)),
    );
    let expected_45 = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::ValIntI32(1035));
    {
        let mut pt = fcu.per_thread(ThreadId::MAIN);
        let mut host = FcuComptimeHost::with_services(&mut pt, &exec, &services);
        let mut staged = StagedSynthDefs::new(AnalUnit::NONE, PackageId(0), FileId(0), ModuleId(0));
        let mut diags = Vec::new();
        let mut vm = ComptimeVm::new(
            &mut host,
            AnalUnit::NONE,
            VmBudget::default(),
            &mut staged,
            &mut diags,
        )
        .with_tier(ExecutionTier::Auto { tier1_threshold: 3 });
        let out = vm.call_decl(decl, &[arg_45]).expect("auto tier-up failed");
        assert_eq!(out, expected_45);
    }
    assert_eq!(
        services.bytecode_cache.len(),
        1,
        "Auto tier-up should cache Tier-1 bytecode once for decl"
    );

    // Recursion limit exceeded cleanly reported in both tiers on an unmemoized input!
    let arg_70 = VmVal::term(
        fcu.pool
            .intern_term(ThreadId::MAIN, &TermKey::ValIntI32(70)),
    );
    let mut cfg = comptime_vm::VmBudgetConfig::default();
    cfg.max_call_depth = 8;
    for tier in [ExecutionTier::Tier0Only, ExecutionTier::Tier1Only] {
        let mut pt = fcu.per_thread(ThreadId::MAIN);
        let mut host = FcuComptimeHost::new(&mut pt, &exec);
        let mut staged = StagedSynthDefs::new(AnalUnit::NONE, PackageId(0), FileId(0), ModuleId(0));
        let mut diags = Vec::new();
        let mut vm = ComptimeVm::new(
            &mut host,
            AnalUnit::NONE,
            VmBudget::from_config(cfg),
            &mut staged,
            &mut diags,
        )
        .with_tier(tier);
        let err = vm.eval_body(&body, &[arg_70]).unwrap_err();
        assert!(matches!(err, VmError::CallDepthExceeded { limit: 8 }));
    }
}

#[test]
fn reflected_field_entries_preserve_exact_domains_in_both_tiers() {
    let fcu = Fcu::new(1);
    let exec = BodyMapExec::default();
    let tid = ThreadId::MAIN;
    let op = fcu.pool.intern_sym(tid, "comptime_field_entry");
    let seven = fcu.pool.intern_term(tid, &TermKey::ValIntI32(7));
    for builtin in [false, true] {
        for name in ["flag", "__flurry_reserved"] {
            let key = fcu.pool.intern_sym(tid, name);
            let decl = alloc_fn_decl(&fcu, "field_entry", true);
            let mut b = BodyIrBuilder::new(
                body_ir::AnalUnitId(0),
                decl,
                FunctionPhase::Comptime,
                SafetyLevel::Safe,
                ContractBoundary::Public,
                SPAN,
            );
            let object = TypeRef::from_closed(TermId::OBJECT);
            let rec = fcu
                .pool
                .intern_term(tid, &TermKey::ValRecord(&[(key, seven)]));
            let rec_ty = fcu
                .pool
                .intern_term(tid, &TermKey::Record(&[(key, TermId::I32)]));
            let source = b.emit_lit_term(rec, TypeRef::from_closed(rec_ty), SPAN);
            let field = b.emit_lit_sym(key, TypeRef::from_closed(TermId::SYMBOL), SPAN);
            let domain = b.emit_type_value(
                TypeRef::from_closed(TermId::I32),
                TypeRef::from_closed(TermId::TYPE),
                SPAN,
            );
            let entry = if builtin {
                b.emit_intrinsic(
                    DeclId(0x4249_4C54),
                    op.0,
                    None,
                    &[source, field, domain],
                    object,
                    SPAN,
                )
            } else {
                b.emit_comptime_field_entry(source, field, domain, object, SPAN)
            };
            let body = Arc::new(b.finish(entry));
            if name == "flag" {
                let expected = fcu
                    .pool
                    .intern_term(tid, &TermKey::ValTypedRecord(&[(key, TermId::I32, seven)]));
                assert_tier_parity(&fcu, &exec, &body, &[], expected);
            } else {
                for result in eval_both_tiers(&fcu, &exec, &body, &[]) {
                    assert!(
                        matches!(result, Err(VmError::InvalidOperation(msg)) if msg.contains("reserved attribute key"))
                    );
                }
            }
        }
    }
}

#[test]
fn parity_comptime_integer_div_rem_and_named_intrinsics() {
    let fcu = Fcu::new(1);
    let exec = BodyMapExec::default();
    let decl = alloc_fn_decl(&fcu, "named_intrinsics_parity", true);
    let bilt = DeclId(0x4249_4C54);

    let mut b = BodyIrBuilder::new(
        body_ir::AnalUnitId(0),
        decl,
        FunctionPhase::Comptime,
        SafetyLevel::Safe,
        ContractBoundary::Public,
        SPAN,
    );

    // 1. Arbitrary-precision (>128-bit) comptime_integer_div_trunc & comptime_integer_rem_trunc
    //    (2^140 + 17) / 5 = (2^140 + 17) div 5, rem 2 (since 2^140 mod 5 = 1, 1 + 17 = 18 -> rem 3)
    //    Also test negative truncation toward zero: (-17) div_trunc 5 = -3, (-17) rem_trunc 5 = -2.
    let big_num_bi = semantic_pool::BigIntData {
        negative: false,
        limbs: smallvec::smallvec![17, 0, 0, 0, 1 << 12], // 2^140 + 17
    };
    let big_num_t = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::ValIntBig {
            negative: big_num_bi.negative,
            limbs: &big_num_bi.limbs,
        },
    );
    let five_t = fcu.pool.intern_term(ThreadId::MAIN, &TermKey::ValIntI32(5));
    let neg17_t = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::ValIntI32(-17));

    let e_big = b.emit_lit_term(big_num_t, TypeRef::from_closed(TermId::INTEGER), SPAN);
    let e_five = b.emit_lit_term(five_t, TypeRef::from_closed(TermId::INTEGER), SPAN);
    let e_neg17 = b.emit_lit_term(neg17_t, TypeRef::from_closed(TermId::INTEGER), SPAN);

    let div_sym = fcu
        .pool
        .intern_sym(ThreadId::MAIN, "comptime_integer_div_trunc");
    let rem_sym = fcu
        .pool
        .intern_sym(ThreadId::MAIN, "comptime_integer_rem_trunc");
    let str_from_char_sym = fcu.pool.intern_sym(ThreadId::MAIN, "str_from_char");
    let sym_len_sym = fcu.pool.intern_sym(ThreadId::MAIN, "symbol_byte_length");
    let sym_byte_sym = fcu.pool.intern_sym(ThreadId::MAIN, "symbol_byte");
    let tup_len_sym = fcu.pool.intern_sym(ThreadId::MAIN, "tuple_len");

    let big_rem = b.emit_intrinsic(
        bilt,
        rem_sym.0,
        None,
        &[e_big, e_five],
        TypeRef::from_closed(TermId::INTEGER),
        SPAN,
    );
    let neg_div = b.emit_intrinsic(
        bilt,
        div_sym.0,
        None,
        &[e_neg17, e_five],
        TypeRef::from_closed(TermId::INTEGER),
        SPAN,
    );
    let neg_rem = b.emit_intrinsic(
        bilt,
        rem_sym.0,
        None,
        &[e_neg17, e_five],
        TypeRef::from_closed(TermId::INTEGER),
        SPAN,
    );

    // 2. str_from_char('A') == "A"
    let ch_a = b.emit_lit_char('A', TypeRef::from_closed(TermId::CHAR), SPAN);
    let str_a = b.emit_intrinsic(
        bilt,
        str_from_char_sym.0,
        None,
        &[ch_a],
        TypeRef::from_closed(TermId::STR),
        SPAN,
    );

    // 3. symbol_byte_length(.hello) == 5, symbol_byte(.hello, 1) == b'e'
    let hello_sym = fcu.pool.intern_sym(ThreadId::MAIN, "hello");
    let e_hello = b.emit_lit_sym(hello_sym, TypeRef::from_closed(TermId::SYMBOL), SPAN);
    let e_one = b.emit_lit_i64(1, TypeRef::from_closed(TermId::INTEGER), SPAN);
    let s_len = b.emit_intrinsic(
        bilt,
        sym_len_sym.0,
        None,
        &[e_hello],
        TypeRef::from_closed(TermId::INTEGER),
        SPAN,
    );
    let opt_u8_ty = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Optional(TermId::U8));
    let s_b1 = b.emit_intrinsic(
        bilt,
        sym_byte_sym.0,
        None,
        &[e_hello, e_one],
        TypeRef::from_closed(opt_u8_ty),
        SPAN,
    );

    // 4. tuple_len(Tuple<i32, bool, str>) == 3
    let tup3_ty = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Tuple(&[TermId::I32, TermId::BOOL, TermId::STR]),
    );
    let e_tup3 = b.emit_type_value(
        TypeRef::from_closed(tup3_ty),
        TypeRef::from_closed(TermId::TYPE),
        SPAN,
    );
    let opt_int_ty = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Optional(TermId::INTEGER));
    let t_len = b.emit_intrinsic(
        bilt,
        tup_len_sym.0,
        None,
        &[e_tup3],
        TypeRef::from_closed(opt_int_ty),
        SPAN,
    );

    let root = b.emit_tuple(
        &[big_rem, neg_div, neg_rem, str_a, s_len, s_b1, t_len],
        TypeRef::from_closed(TermId::ANY_TYPE),
        SPAN,
    );
    let body = Arc::new(b.finish(root));

    let exp_str_a = fcu.pool.intern_sym(ThreadId::MAIN, "A");
    let exp_e_byte = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::ValIntI32(b'e' as i32));
    let exp_opt_e = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::ValOptional {
            ty: opt_u8_ty,
            value: Some(exp_e_byte),
        },
    );
    let exp_3 = fcu.pool.intern_term(ThreadId::MAIN, &TermKey::ValIntI32(3));
    let exp_opt_3 = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::ValOptional {
            ty: opt_int_ty,
            value: Some(exp_3),
        },
    );
    let expected = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::ValTuple(&[
            exp_3,
            fcu.pool
                .intern_term(ThreadId::MAIN, &TermKey::ValIntI32(-3)),
            fcu.pool
                .intern_term(ThreadId::MAIN, &TermKey::ValIntI32(-2)),
            fcu.pool
                .intern_term(ThreadId::MAIN, &TermKey::ValString(exp_str_a)),
            fcu.pool.intern_term(ThreadId::MAIN, &TermKey::ValIntI32(5)),
            exp_opt_e,
            exp_opt_3,
        ]),
    );
    assert_tier_parity(&fcu, &exec, &body, &[], expected);
}

#[test]
fn parity_bridged_match_break_and_continue_inside_loop() {
    let fcu = Fcu::new(1);
    let exec = BodyMapExec::default();
    let decl = alloc_fn_decl(&fcu, "bridged_break_continue", true);

    // var i = 0; var acc = 0;
    // loop {
    //   let cur = if i < 6 { Some(i) } else { None };
    //   i = i + 1;
    //   match cur {
    //     v? => { if v == 2 { continue; } acc = acc + v; }
    //     null => break,
    //   }
    // }
    // acc  // 0 + 1 + 3 + 4 + 5 = 13
    let opt_i64 = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Optional(TermId::I64));
    let mut b = BodyIrBuilder::new(
        body_ir::AnalUnitId(0),
        decl,
        FunctionPhase::Comptime,
        SafetyLevel::Safe,
        ContractBoundary::Public,
        SPAN,
    );
    b.header.flags |= BodyFlags::HAS_LOOPS;

    let i_loc = b.push_local(LocalMeta::new(
        TypeRef::from_closed(TermId::I64),
        OptSymId::NONE,
        LocalFlags::empty(),
        0,
    ));
    let acc_loc = b.push_local(LocalMeta::new(
        TypeRef::from_closed(TermId::I64),
        OptSymId::NONE,
        LocalFlags::empty(),
        0,
    ));
    let v_loc = b.push_local(LocalMeta::new(
        TypeRef::from_closed(TermId::I64),
        OptSymId::NONE,
        LocalFlags::empty(),
        0,
    ));
    let lbl = b.push_local(LocalMeta::new(
        TypeRef::from_closed(TermId::UNIT),
        OptSymId::NONE,
        LocalFlags::LOOP_LABEL,
        0,
    ));

    let z0 = b.emit_lit_i64(0, TypeRef::from_closed(TermId::I64), SPAN);
    let z1 = b.emit_lit_i64(0, TypeRef::from_closed(TermId::I64), SPAN);
    let init_i = b.emit_let(i_loc, z0, TypeRef::from_closed(TermId::UNIT), SPAN);
    let init_acc = b.emit_let(acc_loc, z1, TypeRef::from_closed(TermId::UNIT), SPAN);

    let ri1 = b.emit_local(i_loc, TypeRef::from_closed(TermId::I64), SPAN);
    let six = b.emit_lit_i64(6, TypeRef::from_closed(TermId::I64), SPAN);
    let lt = b.emit_int_binary(
        IntegerOp::Less,
        ri1,
        six,
        TypeRef::from_closed(TermId::BOOL),
        SPAN,
    );
    let ri2 = b.emit_local(i_loc, TypeRef::from_closed(TermId::I64), SPAN);
    let some_i = b.emit_optional_present(ri2, TypeRef::from_closed(opt_i64), SPAN);
    let none_i = b.emit_optional_absent(TypeRef::from_closed(opt_i64), SPAN);
    let cur = b.emit_if(lt, some_i, none_i, TypeRef::from_closed(opt_i64), SPAN);

    let ri3 = b.emit_local(i_loc, TypeRef::from_closed(TermId::I64), SPAN);
    let one = b.emit_lit_i64(1, TypeRef::from_closed(TermId::I64), SPAN);
    let inc = b.emit_int_binary(
        IntegerOp::Add,
        ri3,
        one,
        TypeRef::from_closed(TermId::I64),
        SPAN,
    );
    let step_i = b.emit_assign(i_loc, &[], inc, TypeRef::from_closed(TermId::UNIT), SPAN);

    // Match arm 0: v? => { if v == 2 { continue; } acc = acc + v; }
    let pat_v = b.pat_binding(v_loc, body_ir::PatId::NONE, SPAN);
    let pat_some = b.pat_optional_present(pat_v, SPAN);
    let rv1 = b.emit_local(v_loc, TypeRef::from_closed(TermId::I64), SPAN);
    let two = b.emit_lit_i64(2, TypeRef::from_closed(TermId::I64), SPAN);
    let is_two = b.emit_int_binary(
        IntegerOp::Equal,
        rv1,
        two,
        TypeRef::from_closed(TermId::BOOL),
        SPAN,
    );
    let cont = b.emit_continue(lbl, TypeRef::from_closed(TermId::NEVER), SPAN);
    let skip_two = b.emit_if(
        is_two,
        cont,
        body_ir::ExprId::NONE,
        TypeRef::from_closed(TermId::UNIT),
        SPAN,
    );
    let racc = b.emit_local(acc_loc, TypeRef::from_closed(TermId::I64), SPAN);
    let rv2 = b.emit_local(v_loc, TypeRef::from_closed(TermId::I64), SPAN);
    let new_acc = b.emit_int_binary(
        IntegerOp::Add,
        racc,
        rv2,
        TypeRef::from_closed(TermId::I64),
        SPAN,
    );
    let store_acc = b.emit_assign(
        acc_loc,
        &[],
        new_acc,
        TypeRef::from_closed(TermId::UNIT),
        SPAN,
    );
    let some_body = b.emit_block(
        &[skip_two],
        store_acc,
        TypeRef::from_closed(TermId::UNIT),
        SPAN,
    );

    // Match arm 1: null => break
    let pat_none = b.pat_optional_absent(SPAN);
    let brk = b.emit_break(lbl, TypeRef::from_closed(TermId::NEVER), SPAN);

    let arms = [
        MatchArmRef {
            pattern: pat_some,
            guard: body_ir::ExprId::NONE,
            body: some_body,
        },
        MatchArmRef {
            pattern: pat_none,
            guard: body_ir::ExprId::NONE,
            body: brk,
        },
    ];
    let m = b.emit_match(
        cur,
        body_ir::MatchPlanIdx::NONE,
        &arms,
        TypeRef::from_closed(TermId::UNIT),
        SPAN,
    );
    let loop_body = b.emit_block(&[step_i], m, TypeRef::from_closed(TermId::UNIT), SPAN);
    let lp = b.emit_loop(lbl, loop_body, TypeRef::from_closed(TermId::UNIT), SPAN);
    let out = b.emit_local(acc_loc, TypeRef::from_closed(TermId::I64), SPAN);
    let root = b.emit_block(
        &[init_i, init_acc, lp],
        out,
        TypeRef::from_closed(TermId::I64),
        SPAN,
    );
    let body = Arc::new(b.finish(root));

    let expected = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::ValIntI32(13));
    assert_tier_parity(&fcu, &exec, &body, &[], expected);
}

#[test]
fn parity_intrinsic_layout_uses_padded_storage_and_logical_width() {
    use comptime_vm::comptime_intrinsic;

    let fcu = Fcu::new(1);
    let exec = BodyMapExec::default();
    let tid = ThreadId::MAIN;
    let decl = alloc_fn_decl(&fcu, "layout", true);
    let trio = fcu
        .pool
        .intern_term(tid, &TermKey::Tuple(&[TermId::U64; 3]));
    for (bits, bytes) in [(256, 32), (257, 48), (384, 48), (385, 64)] {
        let wide = fcu
            .pool
            .intern_term(tid, &TermKey::Primitive(Primitive::BitVec(bits)));
        for (query, ty, expected) in [
            (comptime_intrinsic::TYPE_SIZE_OF, trio, 24),
            (comptime_intrinsic::TYPE_SIZE_OF, wide, bytes),
            (comptime_intrinsic::TYPE_ALIGN_OF, wide, 16),
            (comptime_intrinsic::TYPE_STRIDE_OF, wide, bytes),
            (comptime_intrinsic::TYPE_BIT_WIDTH_OF, wide, bits as i32),
        ] {
            let mut b = BodyIrBuilder::new(
                body_ir::AnalUnitId(0),
                decl,
                FunctionPhase::Comptime,
                SafetyLevel::Safe,
                ContractBoundary::Public,
                SPAN,
            );
            let input = b.emit_type_value(
                TypeRef::from_closed(ty),
                TypeRef::from_closed(TermId::TYPE),
                SPAN,
            );
            let root = b.emit_intrinsic(
                DeclId(0),
                query,
                None,
                &[input],
                TypeRef::from_closed(TermId::USIZE),
                SPAN,
            );
            let body = Arc::new(b.finish(root));
            let expected = fcu.pool.intern_term(tid, &TermKey::ValIntI32(expected));
            assert_tier_parity(&fcu, &exec, &body, &[], expected);
        }
    }
}

#[test]
fn parity_issue_0031_bitvec_literal_and_bit_index() {
    let fcu = Fcu::new(1);
    let exec = BodyMapExec::default();
    let tid = ThreadId::MAIN;
    let decl = alloc_fn_decl(&fcu, "bv_index_parity", true);
    let bv4 = fcu
        .pool
        .intern_term(tid, &TermKey::Primitive(Primitive::BitVec(4)));
    let bv1 = fcu
        .pool
        .intern_term(tid, &TermKey::Primitive(Primitive::BitVec(1)));
    let bv2 = fcu
        .pool
        .intern_term(tid, &TermKey::Primitive(Primitive::BitVec(2)));

    // 1. `let b: BitVec<4> = 0b1010; b[1]` typed as `bool` -> `true` (and `b[0]` -> `false`).
    for (idx, exp_bool) in [(0u64, false), (1, true), (2, false), (3, true)] {
        let mut b = BodyIrBuilder::new(
            body_ir::AnalUnitId(0),
            decl,
            FunctionPhase::Comptime,
            SafetyLevel::Safe,
            ContractBoundary::Public,
            SPAN,
        );
        let lit = b.emit_lit_u64(0b1010, TypeRef::from_closed(bv4), SPAN);
        let i = b.emit_lit_u64(idx, TypeRef::from_closed(TermId::U64), SPAN);
        let root = b.emit_binary(
            body_ir::RawOp::BIT_INDEX,
            lit,
            i,
            TypeRef::from_closed(TermId::BOOL),
            SPAN,
        );
        let body = Arc::new(b.finish(root));
        let expected = fcu.pool.intern_term(tid, &TermKey::ValBool(exp_bool));
        assert_tier_parity(&fcu, &exec, &body, &[], expected);
    }

    // 2. `b[1]` typed as `BitVec<1>` -> `ValBitVec { width: 1, words: [1] }`.
    {
        let mut b = BodyIrBuilder::new(
            body_ir::AnalUnitId(0),
            decl,
            FunctionPhase::Comptime,
            SafetyLevel::Safe,
            ContractBoundary::Public,
            SPAN,
        );
        let lit = b.emit_lit_u64(0b1010, TypeRef::from_closed(bv4), SPAN);
        let i = b.emit_lit_u64(1, TypeRef::from_closed(TermId::U64), SPAN);
        let root = b.emit_binary(
            body_ir::RawOp::BIT_INDEX,
            lit,
            i,
            TypeRef::from_closed(bv1),
            SPAN,
        );
        let body = Arc::new(b.finish(root));
        let expected = fcu.pool.intern_term(
            tid,
            &TermKey::ValBitVec {
                width: 1,
                words: &[1],
            },
        );
        assert_tier_parity(&fcu, &exec, &body, &[], expected);
    }

    // 3. `b[1..3]` -> `ValBitVec { width: 2, words: [0b01] }`.
    {
        let mut b = BodyIrBuilder::new(
            body_ir::AnalUnitId(0),
            decl,
            FunctionPhase::Comptime,
            SafetyLevel::Safe,
            ContractBoundary::Public,
            SPAN,
        );
        let lit = b.emit_lit_u64(0b1010, TypeRef::from_closed(bv4), SPAN);
        let root = b.emit_bit_slice(lit, 1, 3, TypeRef::from_closed(bv2), SPAN);
        let body = Arc::new(b.finish(root));
        let expected = fcu.pool.intern_term(
            tid,
            &TermKey::ValBitVec {
                width: 2,
                words: &[0b01],
            },
        );
        assert_tier_parity(&fcu, &exec, &body, &[], expected);
    }
}

#[test]
fn issue_0085_separate_comptime_lambdas_do_not_alias_and_reject_active_self_ref() {
    let fcu = Fcu::new(1);
    let tid = ThreadId::MAIN;
    let exec = BodyMapExec::default();
    let decl = alloc_fn_decl(&fcu, "issue_0085_closure_isolation", true);
    let i32_ty = TypeRef::from_closed(TermId::I32);
    let void_ty = TypeRef::from_closed(TermId::VOID);
    let fn_ty = TypeRef::from_closed(fcu.pool.intern_term(
        tid,
        &TermKey::Function {
            params: &[],
            result: TermId::I32,
        },
    ));

    // 1. Two separate lambdas capturing `var x = 10`:
    //    `f1` increments its own capture (`11`); `f2` created AFTER `f1` (and called after `f1()`)
    //    MUST still read `10` (never clobbering `f1` or sharing `f1`'s cell!).
    //    Calling `f1()` a second time returns `12` -> `11 * 100 + 10 * 10 + 12 == 1212`.
    {
        let mut b = BodyIrBuilder::new(
            body_ir::AnalUnitId(0),
            decl,
            FunctionPhase::Comptime,
            SafetyLevel::Safe,
            ContractBoundary::Public,
            SPAN,
        );
        let x_loc = b.push_local(LocalMeta {
            ty: i32_ty,
            flags: LocalFlags::MUTABLE,
            name: OptSymId::NONE,
            scope_depth: 0,
        });
        let f1_loc = b.push_local(LocalMeta {
            ty: fn_ty,
            flags: LocalFlags::empty(),
            name: OptSymId::NONE,
            scope_depth: 0,
        });
        let f2_loc = b.push_local(LocalMeta {
            ty: fn_ty,
            flags: LocalFlags::empty(),
            name: OptSymId::NONE,
            scope_depth: 0,
        });
        let a_loc = b.push_local(LocalMeta {
            ty: i32_ty,
            flags: LocalFlags::empty(),
            name: OptSymId::NONE,
            scope_depth: 0,
        });
        let b_loc = b.push_local(LocalMeta {
            ty: i32_ty,
            flags: LocalFlags::empty(),
            name: OptSymId::NONE,
            scope_depth: 0,
        });

        let init_x = b.emit_lit_i64(10, i32_ty, SPAN);
        let let_x = b.emit_let(x_loc, init_x, void_ty, SPAN);

        // f1 = || { x = x + 1; x }
        let x_r1 = b.emit_local(x_loc, i32_ty, SPAN);
        let one = b.emit_lit_i64(1, i32_ty, SPAN);
        let inc = b.emit_int_binary(IntegerOp::Add, x_r1, one, i32_ty, SPAN);
        let assign_x = b.emit_assign(x_loc, &[], inc, void_ty, SPAN);
        let x_r2 = b.emit_local(x_loc, i32_ty, SPAN);
        let f1_body = b.emit_block(&[assign_x], x_r2, i32_ty, SPAN);
        let cap1_init = b.emit_local(x_loc, i32_ty, SPAN);
        let f1_expr = b.emit_closure(
            &[],
            &[body_ir::CaptureSpec {
                binding: x_loc,
                ty: i32_ty,
                initializer: cap1_init,
            }],
            f1_body,
            fn_ty,
            SPAN,
        );
        let let_f1 = b.emit_let(f1_loc, f1_expr, void_ty, SPAN);

        // let a = f1();  -> 11
        let f1_ref1 = b.emit_local(f1_loc, fn_ty, SPAN);
        let call_f1_a = b.emit_call_simple(f1_ref1, &[], i32_ty, SPAN);
        let let_a = b.emit_let(a_loc, call_f1_a, void_ty, SPAN);

        // f2 = || { x } (created AFTER calling f1() — must neither read 11 nor clobber f1!)
        let f2_body = b.emit_local(x_loc, i32_ty, SPAN);
        let cap2_init = b.emit_local(x_loc, i32_ty, SPAN);
        let f2_expr = b.emit_closure(
            &[],
            &[body_ir::CaptureSpec {
                binding: x_loc,
                ty: i32_ty,
                initializer: cap2_init,
            }],
            f2_body,
            fn_ty,
            SPAN,
        );
        let let_f2 = b.emit_let(f2_loc, f2_expr, void_ty, SPAN);

        // let b = f2();  -> 10
        let f2_ref = b.emit_local(f2_loc, fn_ty, SPAN);
        let call_f2 = b.emit_call_simple(f2_ref, &[], i32_ty, SPAN);
        let let_b = b.emit_let(b_loc, call_f2, void_ty, SPAN);

        // let c = f1();  -> 12 (f1's cell was NOT clobbered back to 10 by creating f2!)
        let f1_ref2 = b.emit_local(f1_loc, fn_ty, SPAN);
        let call_f1_c = b.emit_call_simple(f1_ref2, &[], i32_ty, SPAN);

        let a_val = b.emit_local(a_loc, i32_ty, SPAN);
        let b_val = b.emit_local(b_loc, i32_ty, SPAN);
        let k100 = b.emit_lit_i64(100, i32_ty, SPAN);
        let k10 = b.emit_lit_i64(10, i32_ty, SPAN);
        let t1 = b.emit_int_binary(IntegerOp::Multiply, a_val, k100, i32_ty, SPAN);
        let t2 = b.emit_int_binary(IntegerOp::Multiply, b_val, k10, i32_ty, SPAN);
        let s1 = b.emit_int_binary(IntegerOp::Add, t1, t2, i32_ty, SPAN);
        let s2 = b.emit_int_binary(IntegerOp::Add, s1, call_f1_c, i32_ty, SPAN);
        let root = b.emit_block(&[let_x, let_f1, let_a, let_f2, let_b], s2, i32_ty, SPAN);
        let body = Arc::new(b.finish(root));

        let expected = fcu.pool.intern_term(tid, &TermKey::ValIntI32(1212));
        assert_tier_parity(&fcu, &exec, &body, &[], expected);
    }

    // 2. Capturing an active `SlotRef` (`self` value-ref) in a comptime closure MUST be
    //    rejected with `VmError::EscapedValueReference` in BOTH Tier 0 and Tier 1!
    {
        let mut b = BodyIrBuilder::new(
            body_ir::AnalUnitId(0),
            decl,
            FunctionPhase::Comptime,
            SafetyLevel::Safe,
            ContractBoundary::Public,
            SPAN,
        );
        let self_loc = b.push_param(i32_ty, OptSymId::NONE, true);
        let cl_body = b.emit_local(self_loc, i32_ty, SPAN);
        let cap_init = b.emit_local(self_loc, i32_ty, SPAN);
        let root = b.emit_closure(
            &[],
            &[body_ir::CaptureSpec {
                binding: self_loc,
                ty: i32_ty,
                initializer: cap_init,
            }],
            cl_body,
            fn_ty,
            SPAN,
        );
        let body = Arc::new(b.finish(root));

        let services = ComptimeServices::new();
        for tier in [ExecutionTier::Tier0Only, ExecutionTier::Tier1Only] {
            let mut pt = fcu.per_thread(tid);
            let mut host = FcuComptimeHost::with_services(&mut pt, &exec, &services);
            let mut staged = StagedSynthDefs::new(
                AnalUnit::const_val(decl),
                PackageId(0),
                FileId(0),
                ModuleId(0),
            );
            let mut diags: Vec<EmittedDiagnostic> = Vec::new();
            let mut vm = ComptimeVm::new(
                &mut host,
                AnalUnit::const_val(decl),
                VmBudget::default(),
                &mut staged,
                &mut diags,
            )
            .with_tier(tier);
            let cell = vm
                .slots
                .alloc_cell_val(
                    comptime_vm::ComptimeVal::term(
                        fcu.pool.intern_term(tid, &TermKey::ValIntI32(10)),
                    ),
                    i32_ty,
                    0,
                    1,
                )
                .expect("alloc cell");
            let slot_ref = vm.slots.make_root_ref(cell, false);
            let res = vm.eval_body(&body, &[VmVal::slot_ref(slot_ref)]);
            assert!(
                matches!(res, Err(VmError::EscapedValueReference)),
                "tier {tier:?}: capturing active SlotRef must fail with EscapedValueReference, got {res:?}"
            );
        }
    }
}

#[test]
fn issue_0329_entry_binding_survives_parameter_assignment_in_both_tiers() {
    let fcu = Fcu::new(1);
    let exec = BodyMapExec::default();
    let decl = alloc_fn_decl(&fcu, "overwrite", true);
    let mut b = BodyIrBuilder::new(
        body_ir::AnalUnitId(0),
        decl,
        FunctionPhase::Comptime,
        SafetyLevel::Safe,
        ContractBoundary::Public,
        SPAN,
    );
    let ty = TypeRef::from_closed(TermId::BOOL);
    let param = b.push_param(ty, OptSymId::NONE, true);
    let cp = b.checkpoint();
    let reserve = |builder: &mut BodyIrBuilder| {
        let local = builder.push_local(LocalMeta::new(ty, OptSymId::NONE, LocalFlags::empty(), 0));
        builder.add_entry_snapshot(param, local);
        local
    };
    reserve(&mut b);
    b.rollback(cp);
    assert_eq!(b.entry_snapshot_for(param), None);
    let old = reserve(&mut b);
    let prior = b.emit_local(old, ty, SPAN);
    let current = b.emit_local(param, ty, SPAN);
    let was_false = b.emit_not(prior, ty, SPAN);
    b.set_postconditions(&[was_false, current]);
    let yes = b.emit_lit_bool(true, ty, SPAN);
    let set = b.emit_assign(param, &[], yes, TypeRef::from_closed(TermId::VOID), SPAN);
    let root = b.emit_block(&[set], current, ty, SPAN);
    let body = Arc::new(b.finish(root));
    assert_tier_parity(
        &fcu,
        &exec,
        &body,
        &[VmVal::term(TermId::VAL_FALSE)],
        TermId::VAL_TRUE,
    );
}

#[test]
fn issue_0215_checked_bit_windows_in_both_tiers() {
    let fcu = Fcu::new(1);
    let exec = BodyMapExec::default();
    let tid = ThreadId::MAIN;
    let decl = alloc_fn_decl(&fcu, "checked_windows", true);
    let word = TypeRef::from_closed(TermId::BV8);
    let pair = TypeRef::from_closed(
        fcu.pool
            .intern_term(tid, &TermKey::Primitive(Primitive::BitVec(2))),
    );
    let unit = TypeRef::from_closed(TermId::UNIT);
    for write in [false, true] {
        for end in [Some(5), Some(4), Some(9), None] {
            let mut b = BodyIrBuilder::new(
                body_ir::AnalUnitId(0),
                decl,
                FunctionPhase::Comptime,
                SafetyLevel::Safe,
                ContractBoundary::Public,
                SPAN,
            );
            let bits = b.emit_lit_u64(0xA5, word, SPAN);
            let lo = b.emit_lit_u64(3, TypeRef::from_closed(TermId::U64), SPAN);
            let hi = match end {
                Some(n) => b.emit_lit_u64(n, TypeRef::from_closed(TermId::U64), SPAN),
                None => {
                    // Returning from the upper bound must skip the selection itself.
                    let early = b.emit_lit_u64(1, if write { word } else { pair }, SPAN);
                    b.emit_return(early, TypeRef::from_closed(TermId::NEVER), SPAN)
                }
            };
            let root = if write {
                let loc =
                    b.push_local(LocalMeta::new(word, OptSymId::NONE, LocalFlags::MUTABLE, 0));
                let init = b.emit_let(loc, bits, unit, SPAN);
                let rhs = b.emit_lit_u64(3, pair, SPAN);
                let update = b.emit_bit_update(
                    loc,
                    &[],
                    word,
                    &[body_ir::BitSelection::Window {
                        start: lo,
                        end: hi,
                        width: 2,
                    }],
                    rhs,
                    unit,
                    SPAN,
                );
                let result = b.emit_local(loc, word, SPAN);
                b.emit_block(&[init, update], result, word, SPAN)
            } else {
                b.emit_bit_window(bits, lo, hi, pair, SPAN)
            };
            let body = Arc::new(b.finish(root));
            if end == Some(5) || end.is_none() {
                let (width, value) = if write { (8, 0xBD) } else { (2, 0) };
                let value = if end.is_none() { 1 } else { value };
                let expected = fcu.pool.intern_term(
                    tid,
                    &TermKey::ValBitVec {
                        width,
                        words: &[value],
                    },
                );
                assert_tier_parity(&fcu, &exec, &body, &[], expected);
            } else {
                for result in eval_both_tiers(&fcu, &exec, &body, &[]) {
                    assert!(
                        matches!(result, Err(VmError::BitVecError(_))),
                        "write={write} end={end:?}: {result:?}"
                    );
                }
            }
        }
    }
}

#[test]
fn deferred_predicates_preserve_the_entire_symbol_lane_in_both_tiers() {
    for lane in [16, 31, 32, 127] {
        let fcu = Fcu::new(usize::from(lane) + 1);
        let exec = BodyMapExec::default();
        let decl = alloc_fn_decl(&fcu, "predicate", true);
        let sym = fcu
            .pool
            .intern_sym(ThreadId(u16::from(lane)), "type_predicate_is_optional");
        assert_eq!(sym.lane(), lane);
        let optional = fcu
            .pool
            .intern_term(ThreadId::MAIN, &TermKey::Optional(TermId::U32));
        for (subject, expected) in [
            (optional, TermId::VAL_TRUE),
            (TermId::U32, TermId::VAL_FALSE),
        ] {
            let mut b = BodyIrBuilder::new(
                body_ir::AnalUnitId(0),
                decl,
                FunctionPhase::Comptime,
                SafetyLevel::Safe,
                ContractBoundary::Public,
                SPAN,
            );
            let input = b.emit_type_value(
                TypeRef::from_closed(subject),
                TypeRef::from_closed(TermId::TYPE),
                SPAN,
            );
            let root = b.emit_intrinsic(
                DeclId(u32::MAX - 1),
                sym.0,
                None,
                &[input],
                TypeRef::from_closed(TermId::BOOL),
                SPAN,
            );
            assert_tier_parity(&fcu, &exec, &Arc::new(b.finish(root)), &[], expected);
        }
    }
}
