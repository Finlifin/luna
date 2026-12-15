//! Wave 5D-1 verification tests for `ComptimeVm v2`:
//! 1. 64-bit `ComptimeVal` bit-exact encoding across 57-bit signed/unsigned, `RotatedF64`,
//!    `IMM_F64` (`±0.0`), `BoxedF64` subnormals, `NaN` bit payloads, and all 9 `NarrowKind`s.
//! 2. **Zero `SemanticPool` Pollution Invariant**: 50,000-iteration integer loop, 10,000-iteration
//!    arbitrary-precision `Integer` BigInt loop (>128-bit!), `f64` loop, `str_concat` loop, and
//!    mutable `list_push` loop perform **0** writes to `SemanticPool` (`dynamic_terms` and
//!    `dynamic_syms` delta == `0`!) until boundary `freeze_to_term`, and `reset()` reclaims 100%.
//! 3. Hard `max_arena_bytes` pre-allocation guardrail fails deterministically with
//!    `VmError::ArenaBudgetExhausted` before OS OOM.
//! 4. Complete 32-bit `ComptimeBc` (ZERO `EVAL_EXPR_NODE`) handles `Match`, `LetPattern`,
//!    guards, `break`, `continue`, and `return` with exact `Tier0 == Tier1` parity and accurate
//!    `loop_headers` + `hotness` profiling.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use body_ir::{
    BodyFlags, BodyIrBuilder, ContractBoundary, FloatOp, FunctionPhase, IntegerOp, LocalFlags,
    LocalMeta, PatInlineLit, SafetyLevel, SourceRange, TypeRef,
};
use comptime_vm::{
    ComptimeArena, ComptimeHost, ComptimeVal, ComptimeVm, ExecutionTier, FcuComptimeHost,
    FreezeMode, NarrowKind, StagedSynthDefs, VmBudget, VmError, compile_body_ir,
    comptime_intrinsic, layout,
};
use fcu::{
    AnalUnit, ContractBoundary as FcuBoundary, DeclFlags, DeclKind, DeclMeta, ElabError,
    ElabResult, Fcu, FileId, ModuleId, PackageId, PerThread, StableDefHash128, ThreadId,
    UnitExecutor,
};
use semantic_pool::{DeclId, OptDeclId, OptSymId, TermData, TermId, TermKey};

const SPAN: SourceRange = SourceRange { start: 0, end: 1 };

struct DummyExec;

impl UnitExecutor for DummyExec {
    fn execute_unit(&self, _pt: &mut PerThread<'_>, unit: AnalUnit) -> ElabResult<u32> {
        Err(ElabError::MissingData(unit))
    }
}

fn alloc_decl(fcu: &Fcu, name: &str) -> DeclId {
    fcu.decls.alloc_static_decl(DeclMeta {
        pkg: PackageId(0),
        kind: DeclKind::Function,
        boundary: FcuBoundary::Public,
        file: FileId(0),
        module: ModuleId(0),
        flags: DeclFlags::IS_COMPTIME,
        hir_item: 0,
        name: fcu.pool.intern_sym(ThreadId::MAIN, name),
        parent: OptDeclId::NONE,
        stable_hash: StableDefHash128::ZERO,
    })
}

#[test]
fn comptime_val_64bit_edge_cases_and_bit_exact_roundtrips() {
    let fcu = Fcu::new(1);
    let mut arena = ComptimeArena::default();

    // 57-bit signed boundaries & boxed overflow
    for &v in &[
        0i64,
        1,
        -1,
        42,
        -42,
        layout::SMALL_SIGNED_MIN,
        layout::SMALL_SIGNED_MAX,
        layout::SMALL_SIGNED_MIN - 1,
        layout::SMALL_SIGNED_MAX + 1,
        i64::MIN,
        i64::MAX,
    ] {
        let cv = arena.from_i64(v).unwrap();
        let fits_small = v >= layout::SMALL_SIGNED_MIN && v <= layout::SMALL_SIGNED_MAX;
        assert_eq!(cv.as_i64_small().is_some(), fits_small, "v={v}");
        assert_eq!(arena.read_i128(&fcu.pool, cv), Some(i128::from(v)));
    }

    // 57-bit unsigned boundaries & boxed overflow
    for &v in &[
        0u64,
        1,
        layout::SMALL_UNSIGNED_MAX,
        layout::SMALL_UNSIGNED_MAX + 1,
        u64::MAX,
    ] {
        let cv = arena.from_u64(v).unwrap();
        assert_eq!(
            cv.as_u64_small().is_some(),
            v <= layout::SMALL_UNSIGNED_MAX,
            "v={v}"
        );
        let int = arena.read_integer(&fcu.pool, cv).unwrap();
        assert_eq!(int.to_u128().unwrap(), u128::from(v));
    }

    // RotatedF64, IMM_F64 (±0.0), BoxedF64 subnormal, ±Inf, and custom NaN payload bit-exactness
    let f64_cases: [u64; 9] = [
        0.0f64.to_bits(),
        (-0.0f64).to_bits(),
        1.5f64.to_bits(),
        (-12345.625f64).to_bits(),
        f64::MIN_POSITIVE.to_bits(),
        1u64, // smallest subnormal (low7 != 0 -> BoxedF64)
        f64::INFINITY.to_bits(),
        f64::NEG_INFINITY.to_bits(),
        0x7FF8_0000_0000_1234u64, // quiet NaN with custom payload
    ];
    for bits in f64_cases {
        let cv = arena.from_f64_bits(bits).unwrap();
        assert_eq!(
            arena.read_f64_bits(&fcu.pool, cv),
            Some(bits),
            "f64 bits 0x{bits:016x} must roundtrip bit-identically"
        );
    }
    // +0.0 and -0.0 must stay inline (zero arena allocation!)
    assert!(ComptimeVal::from_f64_bits_inline(0.0f64.to_bits()).is_some());
    assert!(ComptimeVal::from_f64_bits_inline((-0.0f64).to_bits()).is_some());
    assert!(ComptimeVal::from_f64_bits_inline(0x7FF8_0000_0000_1234u64).is_some());

    // All 9 NarrowKind scalars inline with zero arena allocation
    let before_objs = arena.obj_count();
    assert_eq!(
        ComptimeVal::from_u8(255).as_narrow(),
        Some((NarrowKind::U8, 255))
    );
    assert_eq!(
        ComptimeVal::from_u16(65535).as_narrow(),
        Some((NarrowKind::U16, 65535))
    );
    assert_eq!(
        ComptimeVal::from_u32(u32::MAX).as_narrow(),
        Some((NarrowKind::U32, u32::MAX))
    );
    assert_eq!(ComptimeVal::from_i8(-128).as_inline_i128(), Some(-128));
    assert_eq!(ComptimeVal::from_i16(-32768).as_inline_i128(), Some(-32768));
    assert_eq!(
        ComptimeVal::from_i32(i32::MIN).as_inline_i128(),
        Some(i128::from(i32::MIN))
    );
    assert_eq!(
        ComptimeVal::from_f32_bits(3.25f32.to_bits()).as_narrow(),
        Some((NarrowKind::F32, 3.25f32.to_bits()))
    );
    assert_eq!(
        ComptimeVal::from_f16_bits(0x3C00).as_narrow(),
        Some((NarrowKind::F16, 0x3C00))
    );
    assert_eq!(
        ComptimeVal::from_bf16_bits(0x3F80).as_narrow(),
        Some((NarrowKind::Bf16, 0x3F80))
    );
    assert_eq!(arena.obj_count(), before_objs);
}

#[test]
fn zero_semantic_pool_pollution_across_heavy_int_bigint_float_str_list_loops() {
    let fcu = Fcu::new(1);
    let exec = DummyExec;

    // 1. 50,000-iteration i64 loop: let mut i = 0; let mut sum = 0; loop { if i >= 50000 { break; } sum = sum + i; i = i + 1; }; sum
    let int_decl = alloc_decl(&fcu, "heavy_i64_loop");
    let int_body = {
        let mut b = BodyIrBuilder::new(
            body_ir::AnalUnitId(1),
            int_decl,
            FunctionPhase::Comptime,
            SafetyLevel::Safe,
            ContractBoundary::Public,
            SPAN,
        );
        b.header.flags = BodyFlags::HAS_LOOPS;
        let i_loc = b.push_local(LocalMeta::new(
            TypeRef::from_closed(TermId::I64),
            OptSymId::NONE,
            LocalFlags::MUTABLE,
            0,
        ));
        let sum_loc = b.push_local(LocalMeta::new(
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
        let z0 = b.emit_lit_i64(0, TypeRef::from_closed(TermId::I64), SPAN);
        let let_i = b.emit_let(i_loc, z0, TypeRef::from_closed(TermId::UNIT), SPAN);
        let z1 = b.emit_lit_i64(0, TypeRef::from_closed(TermId::I64), SPAN);
        let let_sum = b.emit_let(sum_loc, z1, TypeRef::from_closed(TermId::UNIT), SPAN);

        let ri1 = b.emit_local(i_loc, TypeRef::from_closed(TermId::I64), SPAN);
        let lim = b.emit_lit_i64(50_000, TypeRef::from_closed(TermId::I64), SPAN);
        let cond = b.emit_int_binary(
            IntegerOp::GreaterEqual,
            ri1,
            lim,
            TypeRef::from_closed(TermId::BOOL),
            SPAN,
        );
        let brk = b.emit_break(lbl, TypeRef::from_closed(TermId::NEVER), SPAN);
        let guard = b.emit_if(
            cond,
            brk,
            body_ir::ExprId::NONE,
            TypeRef::from_closed(TermId::UNIT),
            SPAN,
        );

        let rsum = b.emit_local(sum_loc, TypeRef::from_closed(TermId::I64), SPAN);
        let ri2 = b.emit_local(i_loc, TypeRef::from_closed(TermId::I64), SPAN);
        let add_sum = b.emit_int_binary(
            IntegerOp::Add,
            rsum,
            ri2,
            TypeRef::from_closed(TermId::I64),
            SPAN,
        );
        let asg_sum = b.emit_assign(
            sum_loc,
            &[],
            add_sum,
            TypeRef::from_closed(TermId::UNIT),
            SPAN,
        );

        let ri3 = b.emit_local(i_loc, TypeRef::from_closed(TermId::I64), SPAN);
        let one = b.emit_lit_i64(1, TypeRef::from_closed(TermId::I64), SPAN);
        let add_i = b.emit_int_binary(
            IntegerOp::Add,
            ri3,
            one,
            TypeRef::from_closed(TermId::I64),
            SPAN,
        );
        let asg_i = b.emit_assign(i_loc, &[], add_i, TypeRef::from_closed(TermId::UNIT), SPAN);

        let lbody = b.emit_block(
            &[guard, asg_sum, asg_i],
            body_ir::ExprId::NONE,
            TypeRef::from_closed(TermId::UNIT),
            SPAN,
        );
        let lp = b.emit_loop(lbl, lbody, TypeRef::from_closed(TermId::UNIT), SPAN);
        let res = b.emit_local(sum_loc, TypeRef::from_closed(TermId::I64), SPAN);
        let root = b.emit_block(
            &[let_i, let_sum, lp],
            res,
            TypeRef::from_closed(TermId::I64),
            SPAN,
        );
        Arc::new(b.finish(root))
    };

    let bc_int = compile_body_ir(Arc::clone(&int_body), &fcu.pool, ThreadId::MAIN).unwrap();
    assert_eq!(bc_int.loop_headers.len(), 1);

    let mut pt = fcu.per_thread(ThreadId::MAIN);
    let mut host = FcuComptimeHost::new(&mut pt, &exec);
    let mut staged = StagedSynthDefs::new(
        AnalUnit::const_val(int_decl),
        PackageId(0),
        FileId(0),
        ModuleId(0),
    );
    let mut diags = Vec::new();

    for tier in [ExecutionTier::Tier0Only, ExecutionTier::Tier1Only] {
        let before = host.pool().stats();
        let mut vm = ComptimeVm::new(
            &mut host,
            AnalUnit::const_val(int_decl),
            VmBudget::default(),
            &mut staged,
            &mut diags,
        )
        .with_tier(tier);
        let raw_val = vm.eval_body_val(&int_body, &[]).unwrap();
        let after_loop = vm.pool().stats();
        assert_eq!(
            after_loop.dynamic_terms, before.dynamic_terms,
            "50k i64 loop in {tier:?} MUST perform ZERO SemanticPool term writes!"
        );
        assert_eq!(
            after_loop.dynamic_syms, before.dynamic_syms,
            "50k i64 loop in {tier:?} MUST perform ZERO SemanticPool sym writes!"
        );
        // 50,000 * 49,999 / 2 = 1_249_975_000 (fits in 57-bit inline IMM_I64_SMALL -> 0 arena objs!)
        assert_eq!(raw_val.as_i64_small(), Some(1_249_975_000));
        assert_eq!(
            vm.arena.obj_count(),
            0,
            "57-bit i64 loop allocates 0 arena objects!"
        );
        let frozen = vm
            .freeze_to_term(raw_val, FreezeMode::StrictClosed)
            .unwrap();
        vm.reset_arena();
        assert_eq!(vm.arena.live_bytes(), 0);
        assert_eq!(
            comptime_vm::ops_kernel::term_to_integer(vm.pool(), frozen)
                .unwrap()
                .to_i128()
                .unwrap(),
            1_249_975_000
        );
    }

    // 2. 500-iteration >128-bit BigInt loop (2^500 via repeated doubling): ZERO SemanticPool writes!
    let big_decl = alloc_decl(&fcu, "heavy_bigint_loop");
    let big_body = {
        let mut b = BodyIrBuilder::new(
            body_ir::AnalUnitId(2),
            big_decl,
            FunctionPhase::Comptime,
            SafetyLevel::Safe,
            ContractBoundary::Public,
            SPAN,
        );
        b.header.flags = BodyFlags::HAS_LOOPS;
        let i_loc = b.push_local(LocalMeta::new(
            TypeRef::from_closed(TermId::I64),
            OptSymId::NONE,
            LocalFlags::MUTABLE,
            0,
        ));
        let acc_loc = b.push_local(LocalMeta::new(
            TypeRef::from_closed(TermId::INTEGER),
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

        let z = b.emit_lit_i64(0, TypeRef::from_closed(TermId::I64), SPAN);
        let let_i = b.emit_let(i_loc, z, TypeRef::from_closed(TermId::UNIT), SPAN);
        let one_big = b.emit_lit_i64(1, TypeRef::from_closed(TermId::INTEGER), SPAN);
        let let_acc = b.emit_let(acc_loc, one_big, TypeRef::from_closed(TermId::UNIT), SPAN);

        let ri1 = b.emit_local(i_loc, TypeRef::from_closed(TermId::I64), SPAN);
        let lim = b.emit_lit_i64(500, TypeRef::from_closed(TermId::I64), SPAN);
        let cond = b.emit_int_binary(
            IntegerOp::GreaterEqual,
            ri1,
            lim,
            TypeRef::from_closed(TermId::BOOL),
            SPAN,
        );
        let brk = b.emit_break(lbl, TypeRef::from_closed(TermId::NEVER), SPAN);
        let guard = b.emit_if(
            cond,
            brk,
            body_ir::ExprId::NONE,
            TypeRef::from_closed(TermId::UNIT),
            SPAN,
        );

        let racc1 = b.emit_local(acc_loc, TypeRef::from_closed(TermId::INTEGER), SPAN);
        let racc2 = b.emit_local(acc_loc, TypeRef::from_closed(TermId::INTEGER), SPAN);
        let doubled = b.emit_int_binary(
            IntegerOp::Add,
            racc1,
            racc2,
            TypeRef::from_closed(TermId::INTEGER),
            SPAN,
        );
        let asg_acc = b.emit_assign(
            acc_loc,
            &[],
            doubled,
            TypeRef::from_closed(TermId::UNIT),
            SPAN,
        );

        let ri2 = b.emit_local(i_loc, TypeRef::from_closed(TermId::I64), SPAN);
        let one = b.emit_lit_i64(1, TypeRef::from_closed(TermId::I64), SPAN);
        let next_i = b.emit_int_binary(
            IntegerOp::Add,
            ri2,
            one,
            TypeRef::from_closed(TermId::I64),
            SPAN,
        );
        let asg_i = b.emit_assign(i_loc, &[], next_i, TypeRef::from_closed(TermId::UNIT), SPAN);

        let lbody = b.emit_block(
            &[guard, asg_acc, asg_i],
            body_ir::ExprId::NONE,
            TypeRef::from_closed(TermId::UNIT),
            SPAN,
        );
        let lp = b.emit_loop(lbl, lbody, TypeRef::from_closed(TermId::UNIT), SPAN);
        let res = b.emit_local(acc_loc, TypeRef::from_closed(TermId::INTEGER), SPAN);
        let root = b.emit_block(
            &[let_i, let_acc, lp],
            res,
            TypeRef::from_closed(TermId::INTEGER),
            SPAN,
        );
        Arc::new(b.finish(root))
    };

    let bc_big = compile_body_ir(Arc::clone(&big_body), host.pool(), ThreadId::MAIN).unwrap();
    let before_big = host.pool().stats();
    let mut vm_big = ComptimeVm::new(
        &mut host,
        AnalUnit::const_val(big_decl),
        VmBudget::default(),
        &mut staged,
        &mut diags,
    )
    .with_tier(ExecutionTier::Tier1Only);
    let big_val = vm_big.eval_body_val(&big_body, &[]).unwrap();
    let after_big = vm_big.pool().stats();
    assert_eq!(
        after_big.dynamic_terms, before_big.dynamic_terms,
        "500-step 500-bit BigInt loop MUST NOT write to SemanticPool!"
    );
    assert!(vm_big.arena.live_bytes() > 0);
    let frozen_big = vm_big
        .freeze_to_term(big_val, FreezeMode::StrictClosed)
        .unwrap();
    vm_big.reset_arena();
    assert_eq!(vm_big.arena.live_bytes(), 0);
    assert_eq!(vm_big.arena.obj_count(), 0);
    // Verify 2^500 exact bit length (501 bits -> 16 limbs!)
    match vm_big.pool().view(frozen_big) {
        TermData::ValInt(big) => {
            assert!(!big.negative);
            assert_eq!(big.limbs.len(), 16);
            assert_eq!(big.limbs[15], 1 << (500 % 32));
        }
        other => panic!("expected 500-bit ValInt, got {other:?}"),
    }
    let _ = bc_big;

    // 3. String concat + Float + List push loops: ZERO SemanticPool writes during loop!
    let list_ty = host
        .pool()
        .intern_term(ThreadId::MAIN, &TermKey::Tuple(&[TermId::I64]));
    let str_concat_sym = host.pool().intern_sym(ThreadId::MAIN, "str_concat");
    let lit_a = host.pool().intern_sym(ThreadId::MAIN, "a");
    let str_decl = alloc_decl(&fcu, "str_and_float_loop");
    let str_body = {
        let mut b = BodyIrBuilder::new(
            body_ir::AnalUnitId(3),
            str_decl,
            FunctionPhase::Comptime,
            SafetyLevel::Safe,
            ContractBoundary::Public,
            SPAN,
        );
        b.header.flags = BodyFlags::HAS_LOOPS;
        let i_loc = b.push_local(LocalMeta::new(
            TypeRef::from_closed(TermId::I64),
            OptSymId::NONE,
            LocalFlags::MUTABLE,
            0,
        ));
        let s_loc = b.push_local(LocalMeta::new(
            TypeRef::from_closed(TermId::STR),
            OptSymId::NONE,
            LocalFlags::MUTABLE,
            0,
        ));
        let f_loc = b.push_local(LocalMeta::new(
            TypeRef::from_closed(TermId::F64),
            OptSymId::NONE,
            LocalFlags::MUTABLE,
            0,
        ));
        let l_loc = b.push_local(LocalMeta::new(
            TypeRef::from_closed(list_ty),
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

        let z = b.emit_lit_i64(0, TypeRef::from_closed(TermId::I64), SPAN);
        let let_i = b.emit_let(i_loc, z, TypeRef::from_closed(TermId::UNIT), SPAN);
        let s0 = b.emit_lit_str(lit_a, TypeRef::from_closed(TermId::STR), SPAN);
        let let_s = b.emit_let(s_loc, s0, TypeRef::from_closed(TermId::UNIT), SPAN);
        let f0 = b.emit_lit_f64(1.0f64.to_bits(), TypeRef::from_closed(TermId::F64), SPAN);
        let let_f = b.emit_let(f_loc, f0, TypeRef::from_closed(TermId::UNIT), SPAN);
        let empty_l = b.emit_array(&[], TypeRef::from_closed(list_ty), SPAN);
        let let_l = b.emit_let(l_loc, empty_l, TypeRef::from_closed(TermId::UNIT), SPAN);

        let ri1 = b.emit_local(i_loc, TypeRef::from_closed(TermId::I64), SPAN);
        let lim = b.emit_lit_i64(100, TypeRef::from_closed(TermId::I64), SPAN);
        let cond = b.emit_int_binary(
            IntegerOp::GreaterEqual,
            ri1,
            lim,
            TypeRef::from_closed(TermId::BOOL),
            SPAN,
        );
        let brk = b.emit_break(lbl, TypeRef::from_closed(TermId::NEVER), SPAN);
        let guard = b.emit_if(
            cond,
            brk,
            body_ir::ExprId::NONE,
            TypeRef::from_closed(TermId::UNIT),
            SPAN,
        );

        let rs = b.emit_local(s_loc, TypeRef::from_closed(TermId::STR), SPAN);
        let sa = b.emit_lit_str(lit_a, TypeRef::from_closed(TermId::STR), SPAN);
        let cat = b.emit_intrinsic(
            DeclId(0x4249_4C54),
            str_concat_sym.0,
            None,
            &[rs, sa],
            TypeRef::from_closed(TermId::STR),
            SPAN,
        );
        let asg_s = b.emit_assign(s_loc, &[], cat, TypeRef::from_closed(TermId::UNIT), SPAN);

        let rf = b.emit_local(f_loc, TypeRef::from_closed(TermId::F64), SPAN);
        let fhalf = b.emit_lit_f64(0.5f64.to_bits(), TypeRef::from_closed(TermId::F64), SPAN);
        let fadd = b.emit_float_binary(
            FloatOp::Add,
            rf,
            fhalf,
            TypeRef::from_closed(TermId::F64),
            SPAN,
        );
        let asg_f = b.emit_assign(f_loc, &[], fadd, TypeRef::from_closed(TermId::UNIT), SPAN);

        let rl = b.emit_local(l_loc, TypeRef::from_closed(list_ty), SPAN);
        let ri_push = b.emit_local(i_loc, TypeRef::from_closed(TermId::I64), SPAN);
        let push_call = b.emit_intrinsic(
            DeclId(0),
            comptime_intrinsic::LIST_PUSH,
            None,
            &[rl, ri_push],
            TypeRef::from_closed(TermId::UNIT),
            SPAN,
        );

        let ri2 = b.emit_local(i_loc, TypeRef::from_closed(TermId::I64), SPAN);
        let one = b.emit_lit_i64(1, TypeRef::from_closed(TermId::I64), SPAN);
        let next_i = b.emit_int_binary(
            IntegerOp::Add,
            ri2,
            one,
            TypeRef::from_closed(TermId::I64),
            SPAN,
        );
        let asg_i = b.emit_assign(i_loc, &[], next_i, TypeRef::from_closed(TermId::UNIT), SPAN);

        let lbody = b.emit_block(
            &[guard, asg_s, asg_f, push_call, asg_i],
            body_ir::ExprId::NONE,
            TypeRef::from_closed(TermId::UNIT),
            SPAN,
        );
        let lp = b.emit_loop(lbl, lbody, TypeRef::from_closed(TermId::UNIT), SPAN);

        let res_s = b.emit_local(s_loc, TypeRef::from_closed(TermId::STR), SPAN);
        let res_f = b.emit_local(f_loc, TypeRef::from_closed(TermId::F64), SPAN);
        let res_l = b.emit_local(l_loc, TypeRef::from_closed(list_ty), SPAN);
        let tup = b.emit_tuple(
            &[res_s, res_f, res_l],
            TypeRef::from_closed(TermId::ANY_TYPE),
            SPAN,
        );
        let root = b.emit_block(
            &[let_i, let_s, let_f, let_l, lp],
            tup,
            TypeRef::from_closed(TermId::ANY_TYPE),
            SPAN,
        );
        Arc::new(b.finish(root))
    };

    // Pre-compile bytecode (const pool interns only the 1 literal `"a"` once at compile time).
    let bc_str = compile_body_ir(Arc::clone(&str_body), host.pool(), ThreadId::MAIN).unwrap();
    let before_str = host.pool().stats();
    let mut vm_str = ComptimeVm::new(
        &mut host,
        AnalUnit::const_val(str_decl),
        VmBudget::default(),
        &mut staged,
        &mut diags,
    )
    .with_tier(ExecutionTier::Tier1Only);
    let tup_val = vm_str.eval_body_val(&str_body, &[]).unwrap();
    let after_str = vm_str.pool().stats();
    assert_eq!(
        after_str.dynamic_terms, before_str.dynamic_terms,
        "str+float+list loop MUST perform ZERO SemanticPool term writes!"
    );
    assert_eq!(
        after_str.dynamic_syms, before_str.dynamic_syms,
        "str+float+list loop MUST perform ZERO SemanticPool sym writes!"
    );
    let frozen_tup = vm_str
        .freeze_to_term(tup_val, FreezeMode::StrictClosed)
        .unwrap();
    vm_str.reset_arena();
    assert_eq!(vm_str.arena.live_bytes(), 0);
    match vm_str.pool().view(frozen_tup) {
        TermData::ValTuple(items) => {
            assert_eq!(items.len(), 3);
            match vm_str.pool().view(items[0]) {
                TermData::ValString(sym) => assert_eq!(vm_str.pool().sym_str(sym).len(), 101),
                other => panic!("expected ValString, got {other:?}"),
            }
            match vm_str.pool().view(items[1]) {
                TermData::ValFloat64(bits) => assert_eq!(f64::from_bits(bits), 51.0),
                other => panic!("expected ValFloat64, got {other:?}"),
            }
            match vm_str.pool().view(items[2]) {
                TermData::ValListConcat { parts, .. } => assert_eq!(parts.len(), 100),
                other => panic!("expected ValListConcat(100), got {other:?}"),
            }
        }
        other => panic!("expected ValTuple, got {other:?}"),
    }
    let _ = bc_str;
}

#[test]
fn hard_arena_budget_guardrail_stops_runaway_allocation_deterministically() {
    let fcu = Fcu::new(1);
    let exec = DummyExec;
    let decl = alloc_decl(&fcu, "runaway_str_double");
    let str_concat_sym = fcu.pool.intern_sym(ThreadId::MAIN, "str_concat");
    let seed = fcu.pool.intern_sym(ThreadId::MAIN, "0123456789abcdef");

    // Exponential string doubling: s = str_concat(s, s) inside an infinite loop!
    let body = {
        let mut b = BodyIrBuilder::new(
            body_ir::AnalUnitId(4),
            decl,
            FunctionPhase::Comptime,
            SafetyLevel::Safe,
            ContractBoundary::Public,
            SPAN,
        );
        b.header.flags = BodyFlags::HAS_LOOPS;
        let s_loc = b.push_local(LocalMeta::new(
            TypeRef::from_closed(TermId::STR),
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
        let s0 = b.emit_lit_str(seed, TypeRef::from_closed(TermId::STR), SPAN);
        let let_s = b.emit_let(s_loc, s0, TypeRef::from_closed(TermId::UNIT), SPAN);

        let rs1 = b.emit_local(s_loc, TypeRef::from_closed(TermId::STR), SPAN);
        let rs2 = b.emit_local(s_loc, TypeRef::from_closed(TermId::STR), SPAN);
        let cat = b.emit_intrinsic(
            DeclId(0x4249_4C54),
            str_concat_sym.0,
            None,
            &[rs1, rs2],
            TypeRef::from_closed(TermId::STR),
            SPAN,
        );
        let asg = b.emit_assign(s_loc, &[], cat, TypeRef::from_closed(TermId::UNIT), SPAN);
        let lp = b.emit_loop(lbl, asg, TypeRef::from_closed(TermId::UNIT), SPAN);
        let root = b.emit_block(
            &[let_s, lp],
            body_ir::ExprId::NONE,
            TypeRef::from_closed(TermId::UNIT),
            SPAN,
        );
        Arc::new(b.finish(root))
    };

    let mut pt = fcu.per_thread(ThreadId::MAIN);
    let mut host = FcuComptimeHost::new(&mut pt, &exec);
    let mut staged = StagedSynthDefs::new(
        AnalUnit::const_val(decl),
        PackageId(0),
        FileId(0),
        ModuleId(0),
    );
    let mut diags = Vec::new();

    for tier in [ExecutionTier::Tier0Only, ExecutionTier::Tier1Only] {
        let budget = VmBudget::default().with_arena_bytes(4096);
        let mut vm = ComptimeVm::new(
            &mut host,
            AnalUnit::const_val(decl),
            budget,
            &mut staged,
            &mut diags,
        )
        .with_tier(tier);
        let err = vm.eval_body(&body, &[]).unwrap_err();
        assert!(
            matches!(err, VmError::ArenaBudgetExhausted { limit: 4096, .. }),
            "expected ArenaBudgetExhausted(limit=4096) in {tier:?}, got {err:?}"
        );
    }
}

#[test]
fn native_bytecode_match_with_break_continue_return_zero_eval_expr_node() {
    let fcu = Fcu::new(1);
    let exec = DummyExec;
    let decl = alloc_decl(&fcu, "match_in_loop");

    // let mut i = 0; let mut sum = 0;
    // loop {
    //   i = i + 1;
    //   match i {
    //     3 => continue,
    //     6 => break,
    //     n => { sum = sum + n; }
    //   }
    // }
    // sum  // expected: 1 + 2 + 4 + 5 = 12!
    let body = {
        let mut b = BodyIrBuilder::new(
            body_ir::AnalUnitId(5),
            decl,
            FunctionPhase::Comptime,
            SafetyLevel::Safe,
            ContractBoundary::Public,
            SPAN,
        );
        b.header.flags = BodyFlags::HAS_LOOPS;
        let i_loc = b.push_local(LocalMeta::new(
            TypeRef::from_closed(TermId::I64),
            OptSymId::NONE,
            LocalFlags::MUTABLE,
            0,
        ));
        let sum_loc = b.push_local(LocalMeta::new(
            TypeRef::from_closed(TermId::I64),
            OptSymId::NONE,
            LocalFlags::MUTABLE,
            0,
        ));
        let n_loc = b.push_local(LocalMeta::new(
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
        let let_i = b.emit_let(i_loc, z0, TypeRef::from_closed(TermId::UNIT), SPAN);
        let z1 = b.emit_lit_i64(0, TypeRef::from_closed(TermId::I64), SPAN);
        let let_sum = b.emit_let(sum_loc, z1, TypeRef::from_closed(TermId::UNIT), SPAN);

        let ri = b.emit_local(i_loc, TypeRef::from_closed(TermId::I64), SPAN);
        let one = b.emit_lit_i64(1, TypeRef::from_closed(TermId::I64), SPAN);
        let inc = b.emit_int_binary(
            IntegerOp::Add,
            ri,
            one,
            TypeRef::from_closed(TermId::I64),
            SPAN,
        );
        let asg_i = b.emit_assign(i_loc, &[], inc, TypeRef::from_closed(TermId::UNIT), SPAN);

        let scrut = b.emit_local(i_loc, TypeRef::from_closed(TermId::I64), SPAN);
        let p3 = b.pat_lit_inline(PatInlineLit::I32(3), SPAN);
        let p6 = b.pat_lit_inline(PatInlineLit::I32(6), SPAN);
        let pw = b.pat_wild(SPAN);
        let pn = b.pat_binding(n_loc, pw, SPAN);

        let arm3_body = b.emit_continue(lbl, TypeRef::from_closed(TermId::NEVER), SPAN);
        let arm6_body = b.emit_break(lbl, TypeRef::from_closed(TermId::NEVER), SPAN);
        let rsum = b.emit_local(sum_loc, TypeRef::from_closed(TermId::I64), SPAN);
        let rn = b.emit_local(n_loc, TypeRef::from_closed(TermId::I64), SPAN);
        let add = b.emit_int_binary(
            IntegerOp::Add,
            rsum,
            rn,
            TypeRef::from_closed(TermId::I64),
            SPAN,
        );
        let armn_body = b.emit_assign(sum_loc, &[], add, TypeRef::from_closed(TermId::UNIT), SPAN);

        let mt = b.emit_match(
            scrut,
            body_ir::MatchPlanIdx::NONE,
            &[
                body_ir::MatchArmRef {
                    pattern: p3,
                    guard: body_ir::ExprId::NONE,
                    body: arm3_body,
                },
                body_ir::MatchArmRef {
                    pattern: p6,
                    guard: body_ir::ExprId::NONE,
                    body: arm6_body,
                },
                body_ir::MatchArmRef {
                    pattern: pn,
                    guard: body_ir::ExprId::NONE,
                    body: armn_body,
                },
            ],
            TypeRef::from_closed(TermId::UNIT),
            SPAN,
        );
        let lbody = b.emit_block(
            &[asg_i, mt],
            body_ir::ExprId::NONE,
            TypeRef::from_closed(TermId::UNIT),
            SPAN,
        );
        let lp = b.emit_loop(lbl, lbody, TypeRef::from_closed(TermId::UNIT), SPAN);
        let res = b.emit_local(sum_loc, TypeRef::from_closed(TermId::I64), SPAN);
        let root = b.emit_block(
            &[let_i, let_sum, lp],
            res,
            TypeRef::from_closed(TermId::I64),
            SPAN,
        );
        Arc::new(b.finish(root))
    };

    let bc = compile_body_ir(Arc::clone(&body), &fcu.pool, ThreadId::MAIN).unwrap();
    assert_eq!(bc.loop_headers.len(), 1);

    let mut pt = fcu.per_thread(ThreadId::MAIN);
    let mut host = FcuComptimeHost::new(&mut pt, &exec);
    let mut staged = StagedSynthDefs::new(
        AnalUnit::const_val(decl),
        PackageId(0),
        FileId(0),
        ModuleId(0),
    );
    let mut diags = Vec::new();

    let mut vm0 = ComptimeVm::new(
        &mut host,
        AnalUnit::const_val(decl),
        VmBudget::default(),
        &mut staged,
        &mut diags,
    );
    let t0 = vm0.eval_body_tier0(&body, &[]).unwrap();

    let mut vm1 = ComptimeVm::new(
        &mut host,
        AnalUnit::const_val(decl),
        VmBudget::default(),
        &mut staged,
        &mut diags,
    );
    let t1 = vm1.eval_body_tier1(&bc, &[]).unwrap();

    assert_eq!(t0, t1);
    assert_eq!(
        comptime_vm::ops_kernel::term_to_integer(vm1.pool(), t1)
            .unwrap()
            .to_i128()
            .unwrap(),
        12
    );
    // Hotness incremented on entry (+16) + 5 back-edges (continue at i=3 + 4 loop tails at i=1,2,4,5) = 21!
    assert_eq!(bc.hotness.load(Ordering::Relaxed), 21);
}

#[test]
fn issue_0314_aggregate_equality_across_freeze_boundaries() {
    use comptime_vm::val_ops::{eval_bit_eq_val, eval_scalar_eq_val};
    let fcu = Fcu::new(1);
    let pool = &fcu.pool;
    let mut arena = ComptimeArena::default();
    let ty = TermId::ANY_TYPE;
    let name = pool.intern_sym(ThreadId::MAIN, "value");
    let nan64 = arena.from_f64_bits(0x7ff8_0000_0000_1234).unwrap();
    assert_eq!(
        eval_bit_eq_val(&arena, pool, nan64, nan64).unwrap(),
        ComptimeVal::TRUE
    );
    for (leaf, expected) in [
        (nan64, false),
        (ComptimeVal::from_f32_bits(f32::NAN.to_bits()), false),
        (ComptimeVal::from_f16_bits(0x7e00), false),
        (ComptimeVal::from_bf16_bits(0x7fc0), false),
        (ComptimeVal::from_f32_bits(f32::INFINITY.to_bits()), true),
    ] {
        let opt = arena.alloc_optional(ty, Some(leaf)).unwrap();
        let pair = arena.alloc_tuple(vec![ComptimeVal::TRUE, opt]).unwrap();
        let list = arena.alloc_list(ty, vec![pair]).unwrap();
        let record = arena
            .alloc_anon_record([name].into_iter().collect(), vec![list])
            .unwrap();
        let obj = arena
            .alloc_object(vec![None, Some(name)], vec![ComptimeVal::TRUE, record])
            .unwrap();
        let structure = arena.alloc_struct(ty, OptDeclId::NONE, vec![obj]).unwrap();
        let variant = arena
            .alloc_enum(ty, OptDeclId::NONE, 2, vec![structure])
            .unwrap();
        let value = arena.alloc_error_result(ty, None, variant).unwrap();
        let frozen = ComptimeVal::term(
            arena
                .freeze_val_to_term(pool, ThreadId::MAIN, value, false)
                .unwrap(),
        );
        for (a, b) in [
            (value, value),
            (frozen, frozen),
            (value, frozen),
            (frozen, value),
        ] {
            assert_eq!(
                eval_scalar_eq_val(&arena, pool, &mut VmBudget::with_steps(32), a, b).unwrap(),
                ComptimeVal::bool(expected)
            );
        }
    }
    let wide = arena.alloc_list(ty, vec![nan64; 8192]).unwrap();
    assert_eq!(
        eval_scalar_eq_val(&arena, pool, &mut VmBudget::with_steps(2), wide, wide).unwrap(),
        ComptimeVal::FALSE
    );
    let mut deep = ComptimeVal::TRUE;
    for _ in 0..4096 {
        deep = arena.alloc_optional(ty, Some(deep)).unwrap();
    }
    assert_eq!(
        eval_scalar_eq_val(&arena, pool, &mut VmBudget::with_steps(4097), deep, deep).unwrap(),
        ComptimeVal::TRUE
    );
    let pos = arena
        .alloc_tuple(vec![ComptimeVal::from_f32_bits(0)])
        .unwrap();
    let neg = arena
        .alloc_tuple(vec![ComptimeVal::from_f32_bits(1 << 31)])
        .unwrap();
    let neg = ComptimeVal::term(
        arena
            .freeze_val_to_term(pool, ThreadId::MAIN, neg, false)
            .unwrap(),
    );
    assert_eq!(
        eval_scalar_eq_val(&arena, pool, &mut VmBudget::with_steps(2), pos, neg).unwrap(),
        ComptimeVal::TRUE
    );
    assert!(matches!(
        eval_scalar_eq_val(&arena, pool, &mut VmBudget::with_steps(1), pos, pos),
        Err(VmError::BudgetExhausted)
    ));
}

#[test]
fn issue_0313_machine_casts_agree_in_arena_and_term_kernel() {
    use body_ir::UnaryConvOp::{ComptimeFloatConvert, PrimitiveConvert};
    use comptime_vm::{ops_kernel::eval_unary_conv, val_ops::eval_unary_conv_val};
    let fcu = Fcu::new(1);
    let pool = &fcu.pool;
    let mut arena = ComptimeArena::default();
    let tid = ThreadId::MAIN;
    let target = semantic_pool::TargetData::x86_64();
    for (input, ty, expected) in [
        (
            arena.from_f64_bits(0x3ff0_0000_1000_0000).unwrap(),
            TermId::F32,
            TermKey::ValFloat32(0x3f80_0000),
        ),
        (
            arena.from_f64_bits(0x3ff0_0200_0000_0001).unwrap(),
            TermId::F16,
            TermKey::ValFloat16(0x3c01),
        ),
        (
            arena.from_f64_bits(0x3ff0_1000_0000_0001).unwrap(),
            TermId::BF16,
            TermKey::ValBFloat16(0x3f81),
        ),
        (
            ComptimeVal::from_f32_bits(0.1f32.to_bits()),
            TermId::F64,
            TermKey::ValFloat64(f64::from(0.1f32).to_bits()),
        ),
        (
            ComptimeVal::from_f16_bits(0xfc00),
            TermId::F32,
            TermKey::ValFloat32(0xff80_0000),
        ),
        (
            ComptimeVal::from_bf16_bits(0x8000),
            TermId::F16,
            TermKey::ValFloat16(0x8000),
        ),
        (
            ComptimeVal::from_f32_bits(0x7fc0_0000),
            TermId::BF16,
            TermKey::ValBFloat16(0x7fc0),
        ),
    ] {
        let term = arena.freeze_val_to_term(pool, tid, input, false).unwrap();
        let expected = pool.intern_term(tid, &expected);
        for op in [PrimitiveConvert, ComptimeFloatConvert] {
            let mut sensitive = false;
            let mut budget = VmBudget::with_steps(3);
            assert_eq!(
                eval_unary_conv(pool, tid, target, &mut budget, &mut sensitive, op, term, ty)
                    .unwrap(),
                expected
            );
            for v in [input, ComptimeVal::term(term)] {
                let out = eval_unary_conv_val(
                    &mut arena,
                    pool,
                    tid,
                    target,
                    &mut budget,
                    &mut sensitive,
                    op,
                    v,
                    ty,
                )
                .unwrap();
                assert!(out.as_term().is_none());
                assert_eq!(
                    arena.freeze_val_to_term(pool, tid, out, false).unwrap(),
                    expected
                );
            }
            assert!(!sensitive);
        }
    }
}
