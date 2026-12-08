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

fn assert_tier_parity(
    fcu: &Fcu,
    exec: &BodyMapExec,
    body: &Arc<BodyIr>,
    args: &[VmVal],
    expected: TermId,
) {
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
        vm.eval_body_tier0(body, args).expect("Tier 0 eval failed")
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
        vm.eval_body_tier1(&bc, args).expect("Tier 1 eval failed")
    };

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
