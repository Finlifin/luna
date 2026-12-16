//! Unit & integration tests for Wave 2F (`CMP-05-01`, `ROB-05`):
//! 1. Sound interval + difference-bound (DBM) linear arithmetic prover (`arith_prover`).
//! 2. Well-founded loop & direct self-recursion `decreases` termination prover.
//! 3. `formal/` Lean 4.36.0 OSL certificate exporter, structure validation, and optional checker.
//! 4. S-expression `Display` completeness across `fcu_verify` public types.

use std::path::PathBuf;
use std::sync::Arc;

use body_ir::{
    AnalUnitId, BodyIrBuilder, ContractBoundary as BodyBoundary, ExprId, FunctionPhase, IntegerOp,
    LocalFlags, LocalMeta, PredicateKind, PredicateRole, SafetyLevel as BodySafety, SourceRange,
};
use fcu::{
    AnalUnit, ContractBoundary, DeclAttrBits, DeclFlags, DeclId, DeclKind, DeclMeta, DeclSigData,
    ExtraSlice, Fcu, FileId, MemoryEffect, ModuleId, NominalHeaderData, NominalLayoutData,
    OptDeclId, OptSymId, OptTermId, PackageId, PurityTier, SafetyLevel, StableDefHash128,
    StackBoundKind, TermId, ThreadId, TypeRef, VerifyFlags, VerifyKey,
};
use fcu_verify::{
    ArithEnv, Bound, FcuVerifyProvider, Interval, Lean4CheckResult, LinExpr, OslCmd,
    OslFindingStatus, OslGradualSite, OslObligation, OslShare, check_certificate_with_lean4,
    extract_osl_certificate, primitive_int_domain, prove_lex_strict_decrease,
    prove_measures_well_founded, verify_affine_and_cleanup, verify_flow_and_certify_summary,
    verify_memory_effects, verify_unit,
};
use semantic_pool::{ParamSpec, Sort, TermKey};

const SPAN: SourceRange = SourceRange { start: 1, end: 10 };

fn tr(ty: TermId) -> TypeRef {
    TypeRef::from_closed(ty)
}

fn alloc_fn_decl(
    fcu: &Fcu,
    module: ModuleId,
    name: &str,
    boundary: ContractBoundary,
    flags: DeclFlags,
) -> DeclId {
    let sym = fcu.pool.intern_sym(ThreadId::MAIN, name);
    fcu.decls.alloc_static_decl(DeclMeta {
        pkg: PackageId(0),
        kind: DeclKind::Function,
        boundary,
        file: FileId(0),
        module,
        flags,
        hir_item: 0,
        name: sym,
        parent: OptDeclId::NONE,
        stable_hash: StableDefHash128::ZERO,
    })
}

fn publish_fn_sig(
    fcu: &Fcu,
    decl: DeclId,
    param_tys: &[TermId],
    ret_ty: TermId,
    safety_level: SafetyLevel,
    attrs: DeclAttrBits,
) {
    let params: Vec<ParamSpec> = param_tys
        .iter()
        .map(|&ty| ParamSpec {
            ty,
            sort: Sort::Runtime,
        })
        .collect();
    let fn_ty = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Function {
            params: &params,
            result: ret_ty,
        },
    );
    fcu.decls.sigs.publish(
        decl.0,
        DeclSigData {
            sig: fn_ty,
            type_params: ExtraSlice::EMPTY,
            normal_params: ExtraSlice::EMPTY,
            param_domains: ExtraSlice::EMPTY,
            capabilities: ExtraSlice::EMPTY,
            requirements: ExtraSlice::EMPTY,
            result_guarantees: ExtraSlice::EMPTY,
            defaults: ExtraSlice::EMPTY,
            lexical_plan_id: 0,
            safety_level,
            attrs,
        },
    );
}

fn attach_body(fcu: &Fcu, decl: DeclId, body: body_ir::BodyIr) {
    let handle = fcu.body_store.insert(Arc::new(body));
    fcu.decls.bodies.set(decl.0, handle);
}

fn new_builder(decl: DeclId, safety: BodySafety, boundary: BodyBoundary) -> BodyIrBuilder {
    BodyIrBuilder::new(
        AnalUnitId(AnalUnit::fn_verify(VerifyKey::Decl(decl)).pack_u64()),
        decl,
        FunctionPhase::Runtime,
        safety,
        boundary,
        SPAN,
    )
}

fn intern_ptr(fcu: &Fcu, inner: TermId) -> TermId {
    fcu.pool
        .intern_term(ThreadId::MAIN, &TermKey::Pointer(inner))
}

fn alloc_drop_nominal(fcu: &Fcu, name: &str) -> (DeclId, TermId) {
    let sym = fcu.pool.intern_sym(ThreadId::MAIN, name);
    let decl = fcu.decls.alloc_static_decl(DeclMeta {
        pkg: PackageId(0),
        kind: DeclKind::Struct,
        boundary: ContractBoundary::Public,
        file: FileId(0),
        module: ModuleId(0),
        flags: DeclFlags::IS_PUBLIC,
        hir_item: 0,
        name: sym,
        parent: OptDeclId::NONE,
        stable_hash: StableDefHash128::ZERO,
    });
    fcu.decls.nominals.publish(
        decl.0,
        NominalHeaderData {
            kind: DeclKind::Struct,
            packed_mode: 0,
            is_sized: true,
            is_comptime_only: false,
            align_override: 0,
            type_params: ExtraSlice::EMPTY,
            fields: ExtraSlice::EMPTY,
            variants: ExtraSlice::EMPTY,
            nf_result_ty: OptTermId::NONE,
        },
    );
    fcu.decls.layouts.publish(
        decl.0,
        NominalLayoutData {
            size_bytes: 8,
            align_bytes: 8,
            field_offsets: ExtraSlice::EMPTY,
            bit_packed_valid: false,
            is_formed_nullary: true,
        },
    );
    let ty = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Nominal { decl, args: &[] });
    (decl, ty)
}

#[test]
fn arith_env_transitive_dbm_and_contradiction() {
    let a = body_ir::LocalIdx::new(0);
    let b = body_ir::LocalIdx::new(1);
    let c = body_ir::LocalIdx::new(2);

    let mut env = ArithEnv::new();
    env.seed_local_type(a, Interval::finite(i32::MIN as i128, i32::MAX as i128));
    env.seed_local_type(b, Interval::finite(i32::MIN as i128, i32::MAX as i128));
    env.seed_local_type(c, Interval::finite(i32::MIN as i128, i32::MAX as i128));

    // a < b  (a - b <= -1)  and  b < c  (b - c <= -1)
    env.add_diff_upper(a, b, -1);
    env.add_diff_upper(b, c, -1);

    assert!(!env.is_unreachable());
    assert_eq!(env.diff_bound(a, c), Some(-2));
    // Prove `a <= c - 2`, i.e., `a - c + 2 <= 0`.
    let diff = LinExpr::var(a)
        .sub(&LinExpr::var(c))
        .unwrap()
        .add(&LinExpr::constant(2))
        .unwrap();
    assert_eq!(env.prove_lin_le_zero(&diff), Some(true));
    // `a` upper bound tightened by `c <= i32::MAX` => `a <= i32::MAX - 2`.
    assert_eq!(env.interval_of(a).hi, Bound::Finite(i32::MAX as i128 - 2));

    // Adding contradiction `c <= a` (`c - a <= 0`) triggers negative cycle -> unreachable!
    env.add_diff_upper(c, a, 0);
    assert!(env.is_unreachable());
}

#[test]
fn arith_env_lexicographic_well_founded_measures() {
    let m1_prev = body_ir::LocalIdx::new(10);
    let m2_prev = body_ir::LocalIdx::new(11);
    let m1_cur = body_ir::LocalIdx::new(0);
    let m2_cur = body_ir::LocalIdx::new(1);

    let mut env = ArithEnv::new();
    env.seed_local_type(m1_prev, Interval::finite(0, 100));
    env.seed_local_type(m2_prev, Interval::finite(0, 100));
    env.seed_local_type(m1_cur, Interval::finite(0, 100));
    env.seed_local_type(m2_cur, Interval::finite(0, 100));

    // Case 1: m1 stays equal, m2 strictly decreases -> lex decrease proven!
    env.add_diff_upper(m1_cur, m1_prev, 0);
    env.add_diff_upper(m2_cur, m2_prev, -1);

    let before = vec![LinExpr::var(m1_prev), LinExpr::var(m2_prev)];
    let after = vec![LinExpr::var(m1_cur), LinExpr::var(m2_cur)];
    assert!(prove_measures_well_founded(&env, &before));
    assert!(prove_lex_strict_decrease(&env, &before, &after));

    // Case 2: m1 increases by 1 while m2 decreases -> lex decrease MUST FAIL!
    let mut bad_env = ArithEnv::new();
    bad_env.seed_local_type(m1_prev, Interval::finite(0, 100));
    bad_env.seed_local_type(m2_prev, Interval::finite(0, 100));
    bad_env.seed_local_type(m1_cur, Interval::finite(0, 100));
    bad_env.seed_local_type(m2_cur, Interval::finite(0, 100));
    bad_env.add_diff_upper(m1_cur, m1_prev, 1);
    bad_env.add_diff_upper(m2_cur, m2_prev, -1);
    assert!(!prove_lex_strict_decrease(&bad_env, &before, &after));
}

#[test]
fn primitive_int_domains_unsigned_nonneg_and_signed_bounds() {
    let fcu = Fcu::new(1);
    assert_eq!(
        primitive_int_domain(&fcu, TermId::U32),
        Some(Interval::finite(0, u32::MAX as i128))
    );
    assert_eq!(
        primitive_int_domain(&fcu, TermId::USIZE),
        Some(Interval::finite(0, u64::MAX as i128))
    );
    assert_eq!(
        primitive_int_domain(&fcu, TermId::I32),
        Some(Interval::finite(i32::MIN as i128, i32::MAX as i128))
    );
    assert_eq!(primitive_int_domain(&fcu, TermId::BOOL), None);
}

#[test]
fn integer_relations_stop_at_other_domains_including_float_round_trips() {
    use body_ir::{RawOp, UnaryConvOp};
    use fcu_verify::{EvalMode, eval_bool_predicate, eval_expr_arith, refine_env_with_expr};

    let fcu = Fcu::new(1);
    let mut b = new_builder(DeclId(1), BodySafety::Verified, BodyBoundary::Private);
    let input = b.push_param(tr(TermId::I32), OptSymId::NONE, false);
    let x = b.emit_local(input, tr(TermId::I32), SPAN);
    let cast = UnaryConvOp::PrimitiveConvert;
    let wide = b.emit_unary_conv(cast, x, tr(TermId::I64), SPAN);
    let float = b.emit_unary_conv(cast, x, tr(TermId::F32), SPAN);
    let integer = b.emit_unary_conv(cast, float, tr(TermId::I32), SPAN);
    let other = b.emit_lit_i64(16777216, tr(TermId::I32), SPAN);
    let rounded = b.emit_unary_conv(cast, other, tr(TermId::F32), SPAN);
    let eq = b.emit_binary(RawOp::SCALAR_EQ, float, rounded, tr(TermId::BOOL), SPAN);
    let nan = b.emit_lit_f32(f32::NAN.to_bits(), tr(TermId::F32), SPAN);
    let unordered = [
        RawOp::SCALAR_EQ,
        RawOp::SCALAR_LE,
        RawOp::SCALAR_GE,
        RawOp::SCALAR_LT,
        RawOp::SCALAR_GT,
    ]
    .map(|op| b.emit_binary(op, nan, nan, tr(TermId::BOOL), SPAN));
    let body = b.finish(eq);
    let body = body.as_ref();
    let mut env = ArithEnv::new();
    env.tighten_interval(input, Interval::exact(16777217));
    for mode in [EvalMode::RuntimeChecked, EvalMode::GhostMath] {
        let widening = eval_expr_arith(&fcu, body, &env, wide, mode);
        assert_eq!(widening.lin, Some(LinExpr::var(input)));
        let f = eval_expr_arith(&fcu, body, &env, float, mode);
        assert_eq!(f.interval, Interval::TOP);
        assert!(f.lin.is_none() && !f.is_nonzero);
        let i = eval_expr_arith(&fcu, body, &env, integer, mode);
        assert_eq!(i.interval, primitive_int_domain(&fcu, TermId::I32).unwrap());
        assert!(i.lin.is_none());
    }
    for cmp in [eq].into_iter().chain(unordered) {
        assert_eq!(eval_bool_predicate(&fcu, body, &env, cmp), None);
        for truth in [true, false] {
            let mut branch = env.clone();
            refine_env_with_expr(&fcu, body, &mut branch, cmp, truth);
            assert!(!branch.is_unreachable());
            assert_eq!(branch.interval_of(input), Interval::exact(16777217));
        }
    }
}

#[test]
fn loop_provable_count_up_and_halving_certify_terminates_and_p5() {
    let fcu = Fcu::new(1);
    let provider = FcuVerifyProvider::new();

    // Function 1: `while i < n { decreases n - i; i = i + 1; }`
    let decl_up = alloc_fn_decl(
        &fcu,
        ModuleId(0),
        "count_up",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    publish_fn_sig(
        &fcu,
        decl_up,
        &[TermId::I32],
        TermId::I32,
        SafetyLevel::Verified,
        DeclAttrBits::PURITY_P5,
    );

    let mut b = new_builder(decl_up, BodySafety::Verified, BodyBoundary::Public);
    let n_loc = b.push_param(tr(TermId::I32), OptSymId::NONE, false);
    let i_loc = b.push_local(LocalMeta::new(
        tr(TermId::I32),
        OptSymId::NONE,
        LocalFlags::MUTABLE,
        0,
    ));
    let lbl = b.push_local(LocalMeta::new(
        tr(TermId::VOID),
        OptSymId::NONE,
        LocalFlags::LOOP_LABEL,
        0,
    ));

    let zero = b.emit_lit_i64(0, tr(TermId::I32), SPAN);
    let init_i = b.emit_let(i_loc, zero, tr(TermId::VOID), SPAN);

    let i_e1 = b.emit_local(i_loc, tr(TermId::I32), SPAN);
    let n_e1 = b.emit_local(n_loc, tr(TermId::I32), SPAN);
    let cond_lt = b.emit_int_binary(IntegerOp::Less, i_e1, n_e1, tr(TermId::BOOL), SPAN);
    let not_cond = b.emit_not(cond_lt, tr(TermId::BOOL), SPAN);
    let brk = b.emit_break(lbl, tr(TermId::NEVER), SPAN);
    let guard = b.emit_if(not_cond, brk, ExprId::NONE, tr(TermId::VOID), SPAN);

    let n_e2 = b.emit_local(n_loc, tr(TermId::I32), SPAN);
    let i_e2 = b.emit_local(i_loc, tr(TermId::I32), SPAN);
    let metric = b.emit_int_binary(IntegerOp::Subtract, n_e2, i_e2, tr(TermId::I32), SPAN);
    let dec = b.emit_predicate(
        PredicateKind::Check,
        Some(PredicateRole::LoopDecreases),
        metric,
        tr(TermId::I32),
        SPAN,
    );

    let i_e3 = b.emit_local(i_loc, tr(TermId::I32), SPAN);
    let one = b.emit_lit_i64(1, tr(TermId::I32), SPAN);
    let inc = b.emit_int_binary(IntegerOp::Add, i_e3, one, tr(TermId::I32), SPAN);
    let assign_i = b.emit_assign(i_loc, &[], inc, tr(TermId::VOID), SPAN);

    let lbody = b.emit_block(
        &[guard, dec, assign_i],
        ExprId::NONE,
        tr(TermId::VOID),
        SPAN,
    );
    let lp = b.emit_loop(lbl, lbody, tr(TermId::VOID), SPAN);
    let ret_i = b.emit_local(i_loc, tr(TermId::I32), SPAN);
    let root = b.emit_block(&[init_i, lp], ret_i, tr(TermId::I32), SPAN);
    attach_body(&fcu, decl_up, b.finish(root));

    let mut pt = fcu.per_thread(ThreadId::MAIN);
    let sid = verify_unit(&mut pt, VerifyKey::Decl(decl_up), &provider)
        .expect("provable count_up loop must verify as verified + P5");
    let sum = fcu.summaries.get(sid).expect("summary exists");
    assert!(
        sum.flags.contains(VerifyFlags::TERMINATES),
        "count_up with proven `decreases n - i` must set TERMINATES"
    );
    assert!(
        sum.flags.contains(VerifyFlags::NO_TRAP_OR_UNWIND),
        "count_up with proven `decreases n - i` must set NO_TRAP_OR_UNWIND"
    );
    assert_eq!(sum.purity_tier_enum(), PurityTier::P5);

    // Function 2: `while n > 0u32 { decreases n; n = n / 2u32; }`
    let decl_half = alloc_fn_decl(
        &fcu,
        ModuleId(0),
        "halve_u32",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    publish_fn_sig(
        &fcu,
        decl_half,
        &[TermId::U32],
        TermId::U32,
        SafetyLevel::Verified,
        DeclAttrBits::PURITY_P5,
    );

    let mut b2 = new_builder(decl_half, BodySafety::Verified, BodyBoundary::Public);
    let n2 = b2.push_param(tr(TermId::U32), OptSymId::NONE, true);
    let lbl2 = b2.push_local(LocalMeta::new(
        tr(TermId::VOID),
        OptSymId::NONE,
        LocalFlags::LOOP_LABEL,
        0,
    ));

    let n_a = b2.emit_local(n2, tr(TermId::U32), SPAN);
    let z_u = b2.emit_lit_u64(0, tr(TermId::U32), SPAN);
    let gt0 = b2.emit_int_binary(IntegerOp::Greater, n_a, z_u, tr(TermId::BOOL), SPAN);
    let not_gt0 = b2.emit_not(gt0, tr(TermId::BOOL), SPAN);
    let brk2 = b2.emit_break(lbl2, tr(TermId::NEVER), SPAN);
    let guard2 = b2.emit_if(not_gt0, brk2, ExprId::NONE, tr(TermId::VOID), SPAN);

    let n_m = b2.emit_local(n2, tr(TermId::U32), SPAN);
    let dec2 = b2.emit_predicate(
        PredicateKind::Check,
        Some(PredicateRole::LoopDecreases),
        n_m,
        tr(TermId::U32),
        SPAN,
    );

    let n_d = b2.emit_local(n2, tr(TermId::U32), SPAN);
    let two_u = b2.emit_lit_u64(2, tr(TermId::U32), SPAN);
    let div2 = b2.emit_int_binary(IntegerOp::DivideTrunc, n_d, two_u, tr(TermId::U32), SPAN);
    let assign_n = b2.emit_assign(n2, &[], div2, tr(TermId::VOID), SPAN);

    let lbody2 = b2.emit_block(
        &[guard2, dec2, assign_n],
        ExprId::NONE,
        tr(TermId::VOID),
        SPAN,
    );
    let lp2 = b2.emit_loop(lbl2, lbody2, tr(TermId::VOID), SPAN);
    let ret_n = b2.emit_local(n2, tr(TermId::U32), SPAN);
    let root2 = b2.emit_block(&[lp2], ret_n, tr(TermId::U32), SPAN);
    attach_body(&fcu, decl_half, b2.finish(root2));

    let sid2 = verify_unit(&mut pt, VerifyKey::Decl(decl_half), &provider)
        .expect("provable halving loop must verify as verified + P5");
    let sum2 = fcu.summaries.get(sid2).expect("summary exists");
    assert!(sum2.flags.contains(VerifyFlags::TERMINATES));
    assert_eq!(sum2.purity_tier_enum(), PurityTier::P5);
}

#[test]
fn loop_overflow_unsafe_step_must_not_certify_terminates() {
    let fcu = Fcu::new(1);
    let provider = FcuVerifyProvider::new();

    // `while i < n { decreases n - i; i = i + 2; }` with arbitrary `n: i32` can overflow i32!
    let decl = alloc_fn_decl(
        &fcu,
        ModuleId(0),
        "unsafe_step2",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    publish_fn_sig(
        &fcu,
        decl,
        &[TermId::I32],
        TermId::I32,
        SafetyLevel::Safe,
        DeclAttrBits::empty(),
    );

    let mut b = new_builder(decl, BodySafety::Safe, BodyBoundary::Public);
    let n_loc = b.push_param(tr(TermId::I32), OptSymId::NONE, false);
    let i_loc = b.push_local(LocalMeta::new(
        tr(TermId::I32),
        OptSymId::NONE,
        LocalFlags::MUTABLE,
        0,
    ));
    let lbl = b.push_local(LocalMeta::new(
        tr(TermId::VOID),
        OptSymId::NONE,
        LocalFlags::LOOP_LABEL,
        0,
    ));

    let zero = b.emit_lit_i64(0, tr(TermId::I32), SPAN);
    let init_i = b.emit_let(i_loc, zero, tr(TermId::VOID), SPAN);

    let i_e1 = b.emit_local(i_loc, tr(TermId::I32), SPAN);
    let n_e1 = b.emit_local(n_loc, tr(TermId::I32), SPAN);
    let cond_lt = b.emit_int_binary(IntegerOp::Less, i_e1, n_e1, tr(TermId::BOOL), SPAN);
    let not_cond = b.emit_not(cond_lt, tr(TermId::BOOL), SPAN);
    let brk = b.emit_break(lbl, tr(TermId::NEVER), SPAN);
    let guard = b.emit_if(not_cond, brk, ExprId::NONE, tr(TermId::VOID), SPAN);

    let n_e2 = b.emit_local(n_loc, tr(TermId::I32), SPAN);
    let i_e2 = b.emit_local(i_loc, tr(TermId::I32), SPAN);
    let metric = b.emit_int_binary(IntegerOp::Subtract, n_e2, i_e2, tr(TermId::I32), SPAN);
    let dec = b.emit_predicate(
        PredicateKind::Check,
        Some(PredicateRole::LoopDecreases),
        metric,
        tr(TermId::I32),
        SPAN,
    );

    let i_e3 = b.emit_local(i_loc, tr(TermId::I32), SPAN);
    let two = b.emit_lit_i64(2, tr(TermId::I32), SPAN);
    let inc2 = b.emit_int_binary(IntegerOp::Add, i_e3, two, tr(TermId::I32), SPAN);
    let assign_i = b.emit_assign(i_loc, &[], inc2, tr(TermId::VOID), SPAN);

    let lbody = b.emit_block(
        &[guard, dec, assign_i],
        ExprId::NONE,
        tr(TermId::VOID),
        SPAN,
    );
    let lp = b.emit_loop(lbl, lbody, tr(TermId::VOID), SPAN);
    let ret_i = b.emit_local(i_loc, tr(TermId::I32), SPAN);
    let root = b.emit_block(&[init_i, lp], ret_i, tr(TermId::I32), SPAN);
    attach_body(&fcu, decl, b.finish(root));

    let mut pt = fcu.per_thread(ThreadId::MAIN);
    let sid = verify_unit(&mut pt, VerifyKey::Decl(decl), &provider).expect("safe fn verifies");
    let sum = fcu.summaries.get(sid).expect("summary exists");
    assert!(
        !sum.flags.contains(VerifyFlags::TERMINATES),
        "overflow-unsafe step `i = i + 2` with arbitrary `n: i32` MUST NOT certify TERMINATES"
    );
}

#[test]
fn direct_self_recursion_proven_vs_unproven_decreases() {
    let fcu = Fcu::new(1);
    let provider = FcuVerifyProvider::new();

    // 1. Private self-recursive function with proven `decreases n`: `if n <= 0 { 0 } else { f(n - 1) }`
    let decl_ok = alloc_fn_decl(
        &fcu,
        ModuleId(0),
        "rec_ok",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    publish_fn_sig(
        &fcu,
        decl_ok,
        &[TermId::I32],
        TermId::I32,
        SafetyLevel::Verified,
        DeclAttrBits::PURITY_P5,
    );

    let mut b = new_builder(decl_ok, BodySafety::Verified, BodyBoundary::Private);
    let n = b.push_param(tr(TermId::I32), OptSymId::NONE, false);
    let dec_n = b.emit_local(n, tr(TermId::I32), SPAN);
    b.set_decreases(&[dec_n]);

    let n_c = b.emit_local(n, tr(TermId::I32), SPAN);
    let z = b.emit_lit_i64(0, tr(TermId::I32), SPAN);
    let le0 = b.emit_int_binary(IntegerOp::LessEqual, n_c, z, tr(TermId::BOOL), SPAN);
    let base = b.emit_lit_i64(0, tr(TermId::I32), SPAN);
    let callee = b.emit_function(decl_ok, tr(TermId::ANY_TYPE), SPAN);
    let n_r = b.emit_local(n, tr(TermId::I32), SPAN);
    let one = b.emit_lit_i64(1, tr(TermId::I32), SPAN);
    let sub1 = b.emit_int_binary(IntegerOp::Subtract, n_r, one, tr(TermId::I32), SPAN);
    let call = b.emit_call_simple(callee, &[sub1], tr(TermId::I32), SPAN);
    let root = b.emit_if(le0, base, call, tr(TermId::I32), SPAN);
    attach_body(&fcu, decl_ok, b.finish(root));

    let mut pt = fcu.per_thread(ThreadId::MAIN);
    let sid = verify_unit(&mut pt, VerifyKey::Decl(decl_ok), &provider)
        .expect("provable self-recursion must verify as verified + P5");
    let sum = fcu.summaries.get(sid).expect("summary exists");
    assert!(sum.flags.contains(VerifyFlags::TERMINATES));
    assert_eq!(sum.purity_tier_enum(), PurityTier::P5);
    assert_eq!(
        sum.stack_bound_kind_enum(),
        StackBoundKind::Unbounded,
        "recursion stack remains Unbounded even when termination is proven"
    );

    // 2. Private self-recursive function calling `f(n)` (no decrease) MUST fail `verified fn`!
    let decl_bad = alloc_fn_decl(
        &fcu,
        ModuleId(0),
        "rec_bad",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    publish_fn_sig(
        &fcu,
        decl_bad,
        &[TermId::I32],
        TermId::I32,
        SafetyLevel::Verified,
        DeclAttrBits::empty(),
    );

    let mut b2 = new_builder(decl_bad, BodySafety::Verified, BodyBoundary::Private);
    let n2 = b2.push_param(tr(TermId::I32), OptSymId::NONE, false);
    let dec_n2 = b2.emit_local(n2, tr(TermId::I32), SPAN);
    b2.set_decreases(&[dec_n2]);

    let n_c2 = b2.emit_local(n2, tr(TermId::I32), SPAN);
    let z2 = b2.emit_lit_i64(0, tr(TermId::I32), SPAN);
    let le0_2 = b2.emit_int_binary(IntegerOp::LessEqual, n_c2, z2, tr(TermId::BOOL), SPAN);
    let base2 = b2.emit_lit_i64(0, tr(TermId::I32), SPAN);
    let callee2 = b2.emit_function(decl_bad, tr(TermId::ANY_TYPE), SPAN);
    let n_same = b2.emit_local(n2, tr(TermId::I32), SPAN);
    let call2 = b2.emit_call_simple(callee2, &[n_same], tr(TermId::I32), SPAN);
    let root2 = b2.emit_if(le0_2, base2, call2, tr(TermId::I32), SPAN);
    attach_body(&fcu, decl_bad, b2.finish(root2));

    let res_bad = verify_unit(&mut pt, VerifyKey::Decl(decl_bad), &provider);
    assert!(
        res_bad.is_err(),
        "non-decreasing self-recursion MUST be rejected in verified fn"
    );
}

struct DummyOracle;
impl fcu_verify::CalleeOracle for DummyOracle {
    fn resolve_callee(
        &mut self,
        pt: &mut fcu::PerThread<'_>,
        _caller_module: ModuleId,
        callee: DeclId,
    ) -> Result<fcu_verify::CalleeContractView, fcu::DiagId> {
        let meta = pt.fcu.decls.meta(callee);
        let sig = pt.fcu.decls.sigs.get(callee.0).copied();
        Ok(fcu_verify::CalleeContractView::from_interface_signature(
            pt.fcu,
            meta.copied(),
            sig,
            None,
        ))
    }
    fn resolve_drop_glue(
        &mut self,
        pt: &mut fcu::PerThread<'_>,
        _ty: TermId,
    ) -> Result<fcu_verify::CalleeContractView, fcu::DiagId> {
        Ok(fcu_verify::CalleeContractView::from_interface_signature(
            pt.fcu, None, None, None,
        ))
    }
    fn suppress_diagnostics(&self) -> bool {
        false
    }
    fn is_in_cyclic_scc(&self) -> bool {
        false
    }
}

fn extract_test_body(fcu: &Fcu, decl: DeclId, body: body_ir::BodyIr) -> fcu_verify::OslCertificate {
    let mut pt = fcu.per_thread(ThreadId::MAIN);
    let mut oracle = DummyOracle;
    let provider = FcuVerifyProvider::new();
    let unit = AnalUnit::fn_verify(VerifyKey::Decl(decl));
    let body = body.as_ref();
    let affine = verify_affine_and_cleanup(&mut pt, unit, FileId(0), body, &provider, &mut oracle);
    let mem = verify_memory_effects(
        &mut pt,
        unit,
        FileId(0),
        ModuleId(0),
        ContractBoundary::Private,
        false,
        body,
        &affine,
        &provider,
        &mut oracle,
    );
    let (draft, _) = verify_flow_and_certify_summary(
        &mut pt,
        unit,
        FileId(0),
        ContractBoundary::Private,
        SafetyLevel::Safe,
        false,
        false,
        None,
        body,
        affine.clone(),
        mem.clone(),
        &provider,
        &oracle,
    );
    extract_osl_certificate(fcu, decl, body, &affine, &mem, &draft)
}

#[test]
fn formal_osl_binds_dynamic_writes_and_skips_dead_branches() {
    let fcu = Fcu::new(1);
    let decl = alloc_fn_decl(
        &fcu,
        ModuleId(0),
        "copy_cell",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    let mut b = new_builder(decl, BodySafety::Safe, BodyBoundary::Private);
    let ty = tr(intern_ptr(&fcu, TermId::U32));
    let p = b.push_param(ty, OptSymId::NONE, false);
    let ptr = b.emit_local(p, ty, SPAN);
    let read = b.emit_read_ptr(ptr, tr(TermId::U32), SPAN);
    let dead = b.emit_unsafe_scope(read, tr(TermId::U32), SPAN);
    let boolean = tr(TermId::BOOL);
    let yes = b.emit_lit_bool(true, boolean, SPAN);
    let skipped = b.emit_unsafe_scope(yes, boolean, SPAN);
    let cond = b.emit_binary(body_ir::RawOp::OR, yes, skipped, boolean, SPAN);
    let value = b.emit_if(cond, read, dead, tr(TermId::U32), SPAN);
    let root = b.emit_write_ptr(ptr, value, tr(TermId::VOID), SPAN);
    let cert = extract_test_body(&fcu, decl, b.finish(root));
    assert!(cert.is_complete(), "{cert}");
    let OslCmd::Bind { var, first, next } = &cert.cmd else {
        panic!("{cert}")
    };
    assert!(matches!(**first, OslCmd::Read { slot: 0, .. }));
    assert!(matches!(next.as_ref(), OslCmd::WriteVar { slot: 0, var: v, .. } if v == var));
    assert!(cert.obligations.contains(&OslObligation::WritePermission {
        slot: 0,
        generation: 0
    }));
    assert!(
        cert.render_lean4()
            .contains(&format!(".write ⟨0, c0.generation⟩ {var}"))
    );
    check_generated_lean(&cert);
}

fn check_generated_lean(cert: &fcu_verify::OslCertificate) {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../formal");
    let result = check_certificate_with_lean4(cert, &dir);
    eprintln!("Lean check for {} {result}", cert.module_name);
    assert!(
        !matches!(result, Lean4CheckResult::Failed { .. }),
        "{result}"
    );
}

#[test]
fn formal_osl_tracks_each_evaluated_child_in_source_order() {
    use body_ir::{
        EffectAbi, EffectHandlerInput, EffectOp, FieldOwner, MatchArmRef, MatchPlanIdx, PlaceField,
    };
    let fcu = Fcu::new(1);
    let decl = alloc_fn_decl(
        &fcu,
        ModuleId(0),
        "nested_checks",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    let mut b = new_builder(decl, BodySafety::Safe, BodyBoundary::Private);
    let boolean = tr(TermId::BOOL);
    let void = tr(TermId::VOID);
    let ty = tr(intern_ptr(&fcu, TermId::BOOL));
    let loc = b.push_param(ty, OptSymId::NONE, false);
    let pair_ty = tr(fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Tuple(&[TermId::BOOL, TermId::BOOL]),
    ));
    let pair = b.push_param(pair_ty, OptSymId::NONE, true);
    let ptr = b.emit_local(loc, ty, SPAN);
    let yes = b.emit_lit_bool(true, boolean, SPAN);
    let no = b.emit_lit_bool(false, boolean, SPAN);
    let [
        condition,
        predicate,
        scrutinee,
        guard,
        provider_guard,
        provider_body,
        rhs,
        item,
        field,
    ] = std::array::from_fn(|_| b.emit_unsafe_scope(yes, boolean, SPAN));
    let branch = b.emit_if(condition, yes, no, boolean, SPAN);
    let check = b.emit_predicate(
        PredicateKind::Check,
        Some(PredicateRole::Assert),
        predicate,
        void,
        SPAN,
    );
    let wild = b.pat_wild(SPAN);
    let fallback = MatchArmRef {
        pattern: wild,
        guard: ExprId::NONE,
        body: no,
    };
    let select = b.emit_match(
        scrutinee,
        MatchPlanIdx::NONE,
        &[
            MatchArmRef {
                pattern: wild,
                guard,
                body: yes,
            },
            fallback,
        ],
        boolean,
        SPAN,
    );
    let handler = EffectHandlerInput {
        operation: EffectOp {
            declaration: decl,
            arguments: ExtraSlice::EMPTY,
        },
        abi: EffectAbi::DirectPassing,
        is_inline: false,
        fallback: None,
        signature: boolean,
        arms: &[
            MatchArmRef {
                pattern: wild,
                guard: provider_guard,
                body: provider_body,
            },
            fallback,
        ],
    };
    let effect = b.emit_effect_handle(yes, &[handler], &[], boolean, SPAN);
    let write = b.emit_write_ptr(ptr, rhs, void, SPAN);
    let tuple = b.emit_tuple(&[item, no], pair_ty, SPAN);
    let assign = b.emit_assign(
        pair,
        &[PlaceField {
            owner: FieldOwner::Anonymous,
            index: 0,
        }],
        field,
        void,
        SPAN,
    );
    let root = b.emit_block(
        &[branch, check, select, effect, write, tuple, assign],
        yes,
        boolean,
        SPAN,
    );
    let cert = extract_test_body(&fcu, decl, b.finish(root));
    assert!(!cert.is_complete());
    let ids: Vec<_> = cert
        .gaps
        .iter()
        .filter(|g| g.construct == "UnsafeScope")
        .map(|g| g.expr_id)
        .collect();
    assert_eq!(
        ids,
        [
            condition,
            predicate,
            scrutinee,
            guard,
            provider_guard,
            provider_body,
            rhs,
            item,
            field
        ]
        .map(|e| e.0)
    );
    assert!(cert.gaps.iter().any(|g| g.construct == "AssignPlace"));
    assert!(cert.gaps.iter().any(|g| g.construct == "Aggregate"));
    let cmd = cert.cmd.to_string();
    assert!(cmd.contains("(install "));
    assert!(cmd.find(&format!(":expr {} ", predicate.0)).unwrap() < cmd.find("(check ").unwrap());
    assert!(cmd.contains("(if-zero "));
    check_generated_lean(&cert);
}

#[test]
fn formal_osl_certificate_exports_aligned_lean4_and_reports_gaps() {
    let fcu = Fcu::new(1);
    let provider = FcuVerifyProvider::new();

    // Case A: single read-only `*u32` parameter -> `Half` share, `Read`, `read_rule`, complete fragment!
    let ptr_u32 = intern_ptr(&fcu, TermId::U32);
    let decl_read = alloc_fn_decl(
        &fcu,
        ModuleId(0),
        "read_cell",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    publish_fn_sig(
        &fcu,
        decl_read,
        &[ptr_u32],
        TermId::U32,
        SafetyLevel::Verified,
        DeclAttrBits::empty(),
    );

    let mut b = new_builder(decl_read, BodySafety::Verified, BodyBoundary::Private);
    let p_loc = b.push_param(tr(ptr_u32), OptSymId::NONE, false);
    let p_e = b.emit_local(p_loc, tr(ptr_u32), SPAN);
    let rd = b.emit_read_ptr(p_e, tr(TermId::U32), SPAN);
    let body = b.finish(rd);

    let mut pt = fcu.per_thread(ThreadId::MAIN);
    let mut oracle = DummyOracle;
    let unit = AnalUnit::fn_verify(VerifyKey::Decl(decl_read));
    let affine = verify_affine_and_cleanup(
        &mut pt,
        unit,
        FileId(0),
        body.as_ref(),
        &provider,
        &mut oracle,
    );
    let mem = verify_memory_effects(
        &mut pt,
        unit,
        FileId(0),
        ModuleId(0),
        ContractBoundary::Private,
        false,
        body.as_ref(),
        &affine,
        &provider,
        &mut oracle,
    );
    let (draft, err) = verify_flow_and_certify_summary(
        &mut pt,
        unit,
        FileId(0),
        ContractBoundary::Private,
        SafetyLevel::Verified,
        false,
        false,
        fcu.decls.sigs.get(decl_read.0).copied(),
        body.as_ref(),
        affine.clone(),
        mem.clone(),
        &provider,
        &oracle,
    );
    assert!(
        err.is_none(),
        "read_cell must verify cleanly: affine_err={:?} mem_err={:?} diag={:?}",
        affine.first_error,
        mem.first_error,
        err.and_then(|id| fcu.diags.get(id))
    );

    let cert = extract_osl_certificate(&fcu, decl_read, body.as_ref(), &affine, &mem, &draft);
    assert!(
        cert.is_complete(),
        "scalar read_cell has zero extraction gaps"
    );
    assert_eq!(cert.slots.len(), 1);
    assert_eq!(cert.slots[0].share, OslShare::Half);
    assert_eq!(
        cert.cmd,
        OslCmd::Read {
            slot: 0,
            generation: 0
        }
    );
    assert!(cert.obligations.contains(&OslObligation::ReadPermission {
        slot: 0,
        generation: 0
    }));

    let lean_src = cert.render_lean4();
    assert!(lean_src.contains("import Flurry"));
    assert!(lean_src.contains("open Flurry"));
    assert!(lean_src.contains("owns 0 (.half c0)"));
    assert!(lean_src.contains(".step (.read ⟨0, c0.generation⟩)"));
    assert!(lean_src.contains("read_rule 0 c0"));
    assert!(lean_src.contains("theorem framedSafety"));
    assert!(lean_src.contains("def vcSafetyObligation"));
    assert!(
        !lean_src.contains("sorry"),
        "generated Lean 4 MUST NOT contain sorry"
    );
    assert!(
        !lean_src.contains("axiom"),
        "generated Lean 4 MUST NOT contain axiom"
    );

    // Check optional Lean 4 runner behaves cleanly (Unavailable in offline sandbox or Verified if lean installed).
    let formal_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("formal");
    let check_res = check_certificate_with_lean4(&cert, &formal_dir);
    assert!(
        matches!(
            check_res,
            Lean4CheckResult::Unavailable { .. } | Lean4CheckResult::Verified { .. }
        ),
        "optional Lean 4 check returned unexpected failure: {check_res}"
    );

    // Case B: droppable affine local + predicate + loop -> emits `scope` kills, gradual check site, and explicit `Loop` gap!
    let (_drop_decl, drop_ty) = alloc_drop_nominal(&fcu, "OwnedRes");
    let decl_gap = alloc_fn_decl(
        &fcu,
        ModuleId(0),
        "with_loop_and_assert",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    let mut b2 = new_builder(decl_gap, BodySafety::Safe, BodyBoundary::Public);
    let _res_loc = b2.push_param(tr(drop_ty), OptSymId::NONE, false);
    let lbl = b2.push_local(LocalMeta::new(
        tr(TermId::VOID),
        OptSymId::NONE,
        LocalFlags::LOOP_LABEL,
        0,
    ));
    let cond = b2.emit_lit_bool(true, tr(TermId::BOOL), SPAN);
    let pred = b2.emit_predicate(
        PredicateKind::Check,
        Some(PredicateRole::Assert),
        cond,
        tr(TermId::VOID),
        SPAN,
    );
    let brk = b2.emit_break(lbl, tr(TermId::NEVER), SPAN);
    let lp = b2.emit_loop(lbl, brk, tr(TermId::VOID), SPAN);
    let ret0 = b2.emit_lit_u64(0, tr(TermId::U32), SPAN);
    let root2 = b2.emit_block(&[pred, lp], ret0, tr(TermId::U32), SPAN);
    let body2 = b2.finish(root2);

    let unit2 = AnalUnit::fn_verify(VerifyKey::Decl(decl_gap));
    let affine2 = verify_affine_and_cleanup(
        &mut pt,
        unit2,
        FileId(0),
        body2.as_ref(),
        &provider,
        &mut oracle,
    );
    let mem2 = verify_memory_effects(
        &mut pt,
        unit2,
        FileId(0),
        ModuleId(0),
        ContractBoundary::Public,
        false,
        body2.as_ref(),
        &affine2,
        &provider,
        &mut oracle,
    );
    let (draft2, _) = verify_flow_and_certify_summary(
        &mut pt,
        unit2,
        FileId(0),
        ContractBoundary::Public,
        SafetyLevel::Safe,
        false,
        false,
        None,
        body2.as_ref(),
        affine2.clone(),
        mem2.clone(),
        &provider,
        &oracle,
    );

    let cert2 = extract_osl_certificate(&fcu, decl_gap, body2.as_ref(), &affine2, &mem2, &draft2);
    assert!(
        !cert2.is_complete(),
        "Loop must be explicitly reported as an extraction gap"
    );
    assert!(cert2.gaps.iter().any(|g| g.construct == "Loop"));
    assert!(cert2.obligations.iter().any(|o| matches!(
        o,
        OslObligation::GradualCheck {
            site: OslGradualSite::Asserts,
            status: OslFindingStatus::Proved,
            ..
        }
    )));
    let lean2 = cert2.render_lean4();
    assert!(lean2.contains("Extraction gaps"));
    assert!(lean2.contains("checkSite_"));
    assert!(!lean2.contains("sorry"));

    // Display formatting coverage check (`ROB-05-04`).
    assert!(format!("{cert}").starts_with("(osl-cert"));
    assert!(format!("{draft}").starts_with("(summary-draft"));
    assert!(format!("{affine}").starts_with("(affine-cleanup"));
    assert!(format!("{mem}").starts_with("(memory-effect-output"));
    assert!(format!("{provider}").starts_with("(fcu-verify-provider"));
    assert_eq!(format!("{}", MemoryEffect::None as u8), "0");
}
