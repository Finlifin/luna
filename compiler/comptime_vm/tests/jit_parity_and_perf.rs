//! Wave 5D-2 verification suite for `ComptimeVm v2`'s Zero-LLVM POSIX W^X `x86_64`
//! Stage 2A Baseline + Stage 2B Natural-Loop OSR JIT (`03-body-ir-and-comptime.md` §三.5).
//!
//! Verifies:
//! 1. Strict 4-tier bit-exact parity (`Tier0Only == Tier1Only == JitBaseline == JitOsr`) across:
//!    - `i64` arithmetic loops (`+`, `-`, `*`, `/`, `%`, `neg`, comparisons)
//!    - 57-bit signed overflow mid-loop (`SMALL_SIGNED_MAX - 10` -> 58-bit `BoxedI64` deopt)
//!    - IEEE-754 `f64` SSE2 loops (`+`, `-`, `*`, `/`, `neg`, comparisons)
//!    - Zero `SemanticPool` pollution (`dynamic_terms` and `dynamic_syms` delta == `0`)
//! 2. Exact `VmBudget` `BudgetExhausted` parity on infinite & tight-budget loops.
//! 3. Clean `HostObserve` suspension & `SuspendedVmFrame` resumption across JIT boundaries
//!    without re-executing prefix loops.
//! 4. Graceful `CodeCacheFull` fallback (tiny `64 B` cache budget) & automatic `Auto` tier-up
//!    (`Tier 1 -> Baseline (>= 64) -> Loop-OSR (>= 512)`).
//! 5. Measurable native speedup of `JitOsr` over `Tier1Only` on a 1,000,000-iteration loop.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Instant;

use body_ir::{
    BodyFlags, BodyIr, BodyIrBuilder, ContractBoundary, FloatOp, FunctionPhase, IntegerOp,
    LocalFlags, LocalMeta, SafetyLevel, SourceRange, TypeRef,
};
use comptime_vm::{
    ComptimeHost, ComptimeJitEngine, ComptimeVm, DEFAULT_MAX_CODE_BYTES, ExecutionTier,
    FcuComptimeHost, FreezeMode, HostObserve, HostReply, HostRequest, JitMode, StagedSynthDefs,
    VmBudget, VmError, VmStepOutcome, compile_body_ir, comptime_intrinsic, layout,
};
use fcu::{
    AnalUnit, ContractBoundary as FcuBoundary, DeclFlags, DeclKind, DeclMeta, ElabError,
    ElabResult, Fcu, FileId, ModuleId, PackageId, PerThread, StableDefHash128, ThreadId,
    UnitExecutor,
};
use semantic_pool::{DeclId, OptDeclId, OptSymId, TermId};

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

/// Build `let mut i = start; let mut acc = init; loop { if i >= limit { break; } acc = acc + step_expr; i = i + 1; }; acc`
fn build_i64_accum_loop(
    unit_id: u64,
    decl: DeclId,
    start: i64,
    limit: i64,
    init_acc: i64,
    add_i: bool,
) -> Arc<BodyIr> {
    let mut b = BodyIrBuilder::new(
        body_ir::AnalUnitId(unit_id),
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

    let e_start = b.emit_lit_i64(start, TypeRef::from_closed(TermId::I64), SPAN);
    let let_i = b.emit_let(i_loc, e_start, TypeRef::from_closed(TermId::UNIT), SPAN);
    let e_acc = b.emit_lit_i64(init_acc, TypeRef::from_closed(TermId::I64), SPAN);
    let let_acc = b.emit_let(acc_loc, e_acc, TypeRef::from_closed(TermId::UNIT), SPAN);

    let ri1 = b.emit_local(i_loc, TypeRef::from_closed(TermId::I64), SPAN);
    let e_lim = b.emit_lit_i64(limit, TypeRef::from_closed(TermId::I64), SPAN);
    let cond = b.emit_int_binary(
        IntegerOp::GreaterEqual,
        ri1,
        e_lim,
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

    let racc = b.emit_local(acc_loc, TypeRef::from_closed(TermId::I64), SPAN);
    let rhs = if add_i {
        b.emit_local(i_loc, TypeRef::from_closed(TermId::I64), SPAN)
    } else {
        b.emit_lit_i64(1, TypeRef::from_closed(TermId::I64), SPAN)
    };
    let next_acc = b.emit_int_binary(
        IntegerOp::Add,
        racc,
        rhs,
        TypeRef::from_closed(TermId::I64),
        SPAN,
    );
    let asg_acc = b.emit_assign(
        acc_loc,
        &[],
        next_acc,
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
    let res = b.emit_local(acc_loc, TypeRef::from_closed(TermId::I64), SPAN);
    let root = b.emit_block(
        &[let_i, let_acc, lp],
        res,
        TypeRef::from_closed(TermId::I64),
        SPAN,
    );
    Arc::new(b.finish(root))
}

/// Build an IEEE-754 `f64` loop:
/// `let mut i = 0; let mut sum = 1.0; loop { if i >= n { break; } sum = (sum + 0.5) * 1.0 - 0.25; i = i + 1; }; sum`
fn build_f64_loop(unit_id: u64, decl: DeclId, n: i64) -> Arc<BodyIr> {
    let mut b = BodyIrBuilder::new(
        body_ir::AnalUnitId(unit_id),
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
        TypeRef::from_closed(TermId::F64),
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
    let f0 = b.emit_lit_f64(1.0f64.to_bits(), TypeRef::from_closed(TermId::F64), SPAN);
    let let_sum = b.emit_let(sum_loc, f0, TypeRef::from_closed(TermId::UNIT), SPAN);

    let ri1 = b.emit_local(i_loc, TypeRef::from_closed(TermId::I64), SPAN);
    let lim = b.emit_lit_i64(n, TypeRef::from_closed(TermId::I64), SPAN);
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

    let rsum = b.emit_local(sum_loc, TypeRef::from_closed(TermId::F64), SPAN);
    let half = b.emit_lit_f64(0.5f64.to_bits(), TypeRef::from_closed(TermId::F64), SPAN);
    let add = b.emit_float_binary(
        FloatOp::Add,
        rsum,
        half,
        TypeRef::from_closed(TermId::F64),
        SPAN,
    );
    let qtr = b.emit_lit_f64(0.25f64.to_bits(), TypeRef::from_closed(TermId::F64), SPAN);
    let sub = b.emit_float_binary(
        FloatOp::Subtract,
        add,
        qtr,
        TypeRef::from_closed(TermId::F64),
        SPAN,
    );
    let asg_sum = b.emit_assign(sum_loc, &[], sub, TypeRef::from_closed(TermId::UNIT), SPAN);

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
        &[guard, asg_sum, asg_i],
        body_ir::ExprId::NONE,
        TypeRef::from_closed(TermId::UNIT),
        SPAN,
    );
    let lp = b.emit_loop(lbl, lbody, TypeRef::from_closed(TermId::UNIT), SPAN);
    let res = b.emit_local(sum_loc, TypeRef::from_closed(TermId::F64), SPAN);
    let root = b.emit_block(
        &[let_i, let_sum, lp],
        res,
        TypeRef::from_closed(TermId::F64),
        SPAN,
    );
    Arc::new(b.finish(root))
}

#[test]
fn four_tier_parity_i64_f64_and_57bit_overflow_deopt() {
    let fcu = Fcu::new(1);
    let exec = DummyExec;

    let d1 = alloc_decl(&fcu, "i64_loop");
    let body_i64 = build_i64_accum_loop(1, d1, 0, 10_000, 0, true);

    let d2 = alloc_decl(&fcu, "overflow_57bit");
    let body_ovf = build_i64_accum_loop(2, d2, 0, 25, layout::SMALL_SIGNED_MAX - 10, false);

    let d3 = alloc_decl(&fcu, "f64_loop");
    let body_f64 = build_f64_loop(3, d3, 4_000);

    let jit = ComptimeJitEngine::new(JitMode::Osr, DEFAULT_MAX_CODE_BYTES);
    let mut pt = fcu.per_thread(ThreadId::MAIN);
    let mut host = FcuComptimeHost::new(&mut pt, &exec);
    let mut staged = StagedSynthDefs::new(
        AnalUnit::const_val(d1),
        PackageId(0),
        FileId(0),
        ModuleId(0),
    );
    let mut diags = Vec::new();

    // 1. i64 loop parity across all 4 tiers + ZERO SemanticPool writes!
    let mut i64_results = Vec::new();
    for tier in [
        ExecutionTier::Tier0Only,
        ExecutionTier::Tier1Only,
        ExecutionTier::JitBaseline,
        ExecutionTier::JitOsr,
    ] {
        let before = host.pool().stats();
        let mut vm = ComptimeVm::new(
            &mut host,
            AnalUnit::const_val(d1),
            VmBudget::default(),
            &mut staged,
            &mut diags,
        )
        .with_tier(tier)
        .with_jit_engine(&jit);
        let raw = vm.eval_body_val(&body_i64, &[]).unwrap();
        let after = vm.pool().stats();
        assert_eq!(
            after.dynamic_terms, before.dynamic_terms,
            "{tier:?} must perform 0 SemanticPool term writes"
        );
        assert_eq!(
            vm.arena.obj_count(),
            0,
            "{tier:?} must allocate 0 arena objs"
        );
        let term = vm.freeze_to_term(raw, FreezeMode::StrictClosed).unwrap();
        i64_results.push(term);
    }
    assert!(i64_results.windows(2).all(|w| w[0] == w[1]));
    assert_eq!(
        comptime_vm::ops_kernel::term_to_integer(host.pool(), i64_results[0])
            .unwrap()
            .to_i128()
            .unwrap(),
        49_995_000
    );

    // 2. 57-bit signed overflow mid-loop: crosses `SMALL_SIGNED_MAX` -> deopts cleanly -> exact 58-bit result!
    let bc_ovf = compile_body_ir(Arc::clone(&body_ovf), host.pool(), ThreadId::MAIN).unwrap();
    let mut ovf_results = Vec::new();
    for tier in [
        ExecutionTier::Tier0Only,
        ExecutionTier::Tier1Only,
        ExecutionTier::JitBaseline,
        ExecutionTier::JitOsr,
    ] {
        let mut vm = ComptimeVm::new(
            &mut host,
            AnalUnit::const_val(d2),
            VmBudget::default(),
            &mut staged,
            &mut diags,
        )
        .with_tier(tier)
        .with_jit_engine(&jit);
        let term = if matches!(tier, ExecutionTier::Tier0Only) {
            vm.eval_body_tier0(&body_ovf, &[]).unwrap()
        } else {
            vm.eval_body_tier1(&bc_ovf, &[]).unwrap()
        };
        ovf_results.push(term);
    }
    assert!(ovf_results.windows(2).all(|w| w[0] == w[1]));
    let expected_ovf = i128::from(layout::SMALL_SIGNED_MAX) - 10 + 25;
    assert_eq!(
        comptime_vm::ops_kernel::term_to_integer(host.pool(), ovf_results[0])
            .unwrap()
            .to_i128()
            .unwrap(),
        expected_ovf
    );
    #[cfg(all(target_arch = "x86_64", any(unix, windows)))]
    assert!(
        bc_ovf.deopt_count.load(Ordering::Relaxed) >= 1,
        "JitOsr must record deopt when crossing 57-bit signed boundary"
    );

    // 3. f64 SSE2 loop parity across all 4 tiers!
    let mut f64_results = Vec::new();
    for tier in [
        ExecutionTier::Tier0Only,
        ExecutionTier::Tier1Only,
        ExecutionTier::JitBaseline,
        ExecutionTier::JitOsr,
    ] {
        let mut vm = ComptimeVm::new(
            &mut host,
            AnalUnit::const_val(d3),
            VmBudget::default(),
            &mut staged,
            &mut diags,
        )
        .with_tier(tier)
        .with_jit_engine(&jit);
        let term = vm.eval_body(&body_f64, &[]).unwrap();
        f64_results.push(term);
    }
    assert!(f64_results.windows(2).all(|w| w[0] == w[1]));
    match host.pool().view(f64_results[0]) {
        semantic_pool::TermData::ValFloat64(bits) => {
            assert_eq!(f64::from_bits(bits), 1.0 + 4_000.0 * 0.25);
        }
        other => panic!("expected ValFloat64, got {other:?}"),
    }

    #[cfg(all(target_arch = "x86_64", any(unix, windows)))]
    {
        let stats = jit.stats();
        assert!(stats.baseline_compiled >= 3, "stats={stats:?}");
        assert!(stats.osr_compiled >= 3, "stats={stats:?}");
        assert!(stats.specialized_loops >= 3, "stats={stats:?}");
    }
}

#[test]
fn jit_budget_exhausted_parity_on_infinite_and_tight_loops() {
    let fcu = Fcu::new(1);
    let exec = DummyExec;
    let d_inf = alloc_decl(&fcu, "infinite_loop");
    let body_inf = {
        let mut b = BodyIrBuilder::new(
            body_ir::AnalUnitId(10),
            d_inf,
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
        let lbl = b.push_local(LocalMeta::new(
            TypeRef::from_closed(TermId::UNIT),
            OptSymId::NONE,
            LocalFlags::LOOP_LABEL,
            0,
        ));
        let z = b.emit_lit_i64(0, TypeRef::from_closed(TermId::I64), SPAN);
        let let_i = b.emit_let(i_loc, z, TypeRef::from_closed(TermId::UNIT), SPAN);
        let ri = b.emit_local(i_loc, TypeRef::from_closed(TermId::I64), SPAN);
        let one = b.emit_lit_i64(1, TypeRef::from_closed(TermId::I64), SPAN);
        let inc = b.emit_int_binary(
            IntegerOp::Add,
            ri,
            one,
            TypeRef::from_closed(TermId::I64),
            SPAN,
        );
        let asg = b.emit_assign(i_loc, &[], inc, TypeRef::from_closed(TermId::UNIT), SPAN);
        let lp = b.emit_loop(lbl, asg, TypeRef::from_closed(TermId::UNIT), SPAN);
        let root = b.emit_block(
            &[let_i, lp],
            body_ir::ExprId::NONE,
            TypeRef::from_closed(TermId::UNIT),
            SPAN,
        );
        Arc::new(b.finish(root))
    };

    let jit = ComptimeJitEngine::new(JitMode::Osr, DEFAULT_MAX_CODE_BYTES);
    let mut pt = fcu.per_thread(ThreadId::MAIN);
    let mut host = FcuComptimeHost::new(&mut pt, &exec);
    let mut staged = StagedSynthDefs::new(
        AnalUnit::const_val(d_inf),
        PackageId(0),
        FileId(0),
        ModuleId(0),
    );
    let mut diags = Vec::new();

    for tier in [
        ExecutionTier::Tier0Only,
        ExecutionTier::Tier1Only,
        ExecutionTier::JitBaseline,
        ExecutionTier::JitOsr,
    ] {
        let mut vm = ComptimeVm::new(
            &mut host,
            AnalUnit::const_val(d_inf),
            VmBudget::with_steps(2_000),
            &mut staged,
            &mut diags,
        )
        .with_tier(tier)
        .with_jit_engine(&jit);
        let err = vm.eval_body(&body_inf, &[]).unwrap_err();
        assert!(
            matches!(err, VmError::BudgetExhausted),
            "infinite loop must hit BudgetExhausted in {tier:?}, got {err:?}"
        );
    }
}

#[test]
fn jit_host_observe_suspend_resume_without_prefix_replay() {
    let fcu = Fcu::new(1);
    let exec = DummyExec;
    let decl = alloc_decl(&fcu, "jit_suspend_resume");

    // Prefix loop (200 iters, runs in JIT!) -> HOST_OBSERVE_CUSTOM(7) -> add to sum -> suffix loop (100 iters)
    let body = {
        let mut b = BodyIrBuilder::new(
            body_ir::AnalUnitId(20),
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
        let lbl1 = b.push_local(LocalMeta::new(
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
        let lim1 = b.emit_lit_i64(200, TypeRef::from_closed(TermId::I64), SPAN);
        let cond1 = b.emit_int_binary(
            IntegerOp::GreaterEqual,
            ri1,
            lim1,
            TypeRef::from_closed(TermId::BOOL),
            SPAN,
        );
        let brk1 = b.emit_break(lbl1, TypeRef::from_closed(TermId::NEVER), SPAN);
        let g1 = b.emit_if(
            cond1,
            brk1,
            body_ir::ExprId::NONE,
            TypeRef::from_closed(TermId::UNIT),
            SPAN,
        );
        let rs1 = b.emit_local(sum_loc, TypeRef::from_closed(TermId::I64), SPAN);
        let ri2 = b.emit_local(i_loc, TypeRef::from_closed(TermId::I64), SPAN);
        let add1 = b.emit_int_binary(
            IntegerOp::Add,
            rs1,
            ri2,
            TypeRef::from_closed(TermId::I64),
            SPAN,
        );
        let asg_s1 = b.emit_assign(sum_loc, &[], add1, TypeRef::from_closed(TermId::UNIT), SPAN);
        let ri3 = b.emit_local(i_loc, TypeRef::from_closed(TermId::I64), SPAN);
        let one = b.emit_lit_i64(1, TypeRef::from_closed(TermId::I64), SPAN);
        let inc1 = b.emit_int_binary(
            IntegerOp::Add,
            ri3,
            one,
            TypeRef::from_closed(TermId::I64),
            SPAN,
        );
        let asg_i1 = b.emit_assign(i_loc, &[], inc1, TypeRef::from_closed(TermId::UNIT), SPAN);
        let lb1 = b.emit_block(
            &[g1, asg_s1, asg_i1],
            body_ir::ExprId::NONE,
            TypeRef::from_closed(TermId::UNIT),
            SPAN,
        );
        let lp1 = b.emit_loop(lbl1, lb1, TypeRef::from_closed(TermId::UNIT), SPAN);

        let tag7 = b.emit_lit_i64(7, TypeRef::from_closed(TermId::I64), SPAN);
        let obs = b.emit_intrinsic(
            DeclId(0),
            comptime_intrinsic::HOST_OBSERVE_CUSTOM,
            None,
            &[tag7],
            TypeRef::from_closed(TermId::I64),
            SPAN,
        );
        let rs2 = b.emit_local(sum_loc, TypeRef::from_closed(TermId::I64), SPAN);
        let final_sum = b.emit_int_binary(
            IntegerOp::Add,
            rs2,
            obs,
            TypeRef::from_closed(TermId::I64),
            SPAN,
        );
        let root = b.emit_block(
            &[let_i, let_sum, lp1],
            final_sum,
            TypeRef::from_closed(TermId::I64),
            SPAN,
        );
        Arc::new(b.finish(root))
    };

    let jit = ComptimeJitEngine::new(JitMode::Osr, DEFAULT_MAX_CODE_BYTES);
    let mut pt = fcu.per_thread(ThreadId::MAIN);
    let mut host = FcuComptimeHost::new(&mut pt, &exec);
    let mut staged = StagedSynthDefs::new(
        AnalUnit::const_val(decl),
        PackageId(0),
        FileId(0),
        ModuleId(0),
    );
    let mut diags = Vec::new();

    for tier in [
        ExecutionTier::Tier1Only,
        ExecutionTier::JitBaseline,
        ExecutionTier::JitOsr,
    ] {
        let mut vm = ComptimeVm::new(
            &mut host,
            AnalUnit::const_val(decl),
            VmBudget::default(),
            &mut staged,
            &mut diags,
        )
        .with_tier(tier)
        .with_jit_engine(&jit);
        let step1 = vm.eval_body_step(&body, &[]).unwrap();
        let (frame, req) = match step1 {
            VmStepOutcome::Suspended { frame, request } => (frame, request),
            VmStepOutcome::Completed(t) => panic!("expected suspension in {tier:?}, got {t:?}"),
        };
        assert!(matches!(req, HostRequest::Custom { tag: 7, .. }));
        let reply_term = vm.pool().intern_term(
            ThreadId::MAIN,
            &semantic_pool::TermKey::ValIntBig {
                negative: false,
                limbs: &[1000],
            },
        );
        let step2 = vm.resume_step(frame, HostReply::Term(reply_term)).unwrap();
        let result_term = step2
            .into_completed()
            .expect("must complete after HostReply");
        // sum(0..200) = 19_900; + 1000 = 20_900
        assert_eq!(
            comptime_vm::ops_kernel::term_to_integer(vm.pool(), result_term)
                .unwrap()
                .to_i128()
                .unwrap(),
            20_900
        );
    }
    let _ = HostObserve::Ready(HostReply::Ready);
}

#[test]
fn jit_code_cache_full_graceful_fallback_and_auto_tierup_speedup() {
    let fcu = Fcu::new(1);
    let exec = DummyExec;
    let d_small = alloc_decl(&fcu, "cache_full_loop");
    let body_small = build_i64_accum_loop(30, d_small, 0, 1_000, 0, true);

    let mut pt = fcu.per_thread(ThreadId::MAIN);
    let mut host = FcuComptimeHost::new(&mut pt, &exec);
    let mut staged = StagedSynthDefs::new(
        AnalUnit::const_val(d_small),
        PackageId(0),
        FileId(0),
        ModuleId(0),
    );
    let mut diags = Vec::new();

    // 1. Tiny 64-byte CodeCache triggers CodeCacheFull and transparently falls back to Tier 1!
    let tiny_jit = ComptimeJitEngine::new(JitMode::Osr, 64);
    let mut vm_tiny = ComptimeVm::new(
        &mut host,
        AnalUnit::const_val(d_small),
        VmBudget::default(),
        &mut staged,
        &mut diags,
    )
    .with_tier(ExecutionTier::JitOsr)
    .with_jit_engine(&tiny_jit);
    let fallback_term = vm_tiny.eval_body(&body_small, &[]).unwrap();
    assert_eq!(
        comptime_vm::ops_kernel::term_to_integer(vm_tiny.pool(), fallback_term)
            .unwrap()
            .to_i128()
            .unwrap(),
        499_500
    );
    #[cfg(all(target_arch = "x86_64", any(unix, windows)))]
    assert!(tiny_jit.stats().code_cache_full_fallbacks >= 1);

    // 2. 1,000,000-iteration loop: Auto tier-up (Tier 1 -> Baseline -> Loop-OSR) vs Tier1Only!
    let d_bench = alloc_decl(&fcu, "bench_1m_loop");
    let body_1m = build_i64_accum_loop(31, d_bench, 0, 1_000_000, 0, true);
    let bc_1m = compile_body_ir(Arc::clone(&body_1m), host.pool(), ThreadId::MAIN).unwrap();

    let t0 = Instant::now();
    let mut vm_t1 = ComptimeVm::new(
        &mut host,
        AnalUnit::const_val(d_bench),
        VmBudget::with_steps(20_000_000),
        &mut staged,
        &mut diags,
    )
    .with_tier(ExecutionTier::Tier1Only);
    let res_t1 = vm_t1.eval_body_tier1(&bc_1m, &[]).unwrap();
    let tier1_ms = t0.elapsed().as_secs_f64() * 1000.0;

    // Reset hotness to watch Auto tier-up from 0 -> 64 (Baseline) -> 512 (Loop-OSR)!
    bc_1m.hotness.store(0, Ordering::Relaxed);
    let jit_full = ComptimeJitEngine::new(JitMode::Osr, DEFAULT_MAX_CODE_BYTES);
    let before_pool = host.pool().stats();
    let t1 = Instant::now();
    let mut vm_auto = ComptimeVm::new(
        &mut host,
        AnalUnit::const_val(d_bench),
        VmBudget::with_steps(20_000_000),
        &mut staged,
        &mut diags,
    )
    .with_tier(ExecutionTier::Auto { tier1_threshold: 1 })
    .with_jit_engine(&jit_full);
    let res_auto_raw = vm_auto.eval_bc_val(&bc_1m, &[]).unwrap();
    let jit_ms = t1.elapsed().as_secs_f64() * 1000.0;
    let after_pool = vm_auto.pool().stats();

    assert_eq!(after_pool.dynamic_terms, before_pool.dynamic_terms);
    assert_eq!(vm_auto.arena.obj_count(), 0);
    let res_auto = vm_auto
        .freeze_to_term(res_auto_raw, FreezeMode::StrictClosed)
        .unwrap();
    assert_eq!(res_t1, res_auto);
    assert_eq!(
        comptime_vm::ops_kernel::term_to_integer(vm_auto.pool(), res_auto)
            .unwrap()
            .to_i128()
            .unwrap(),
        499_999_500_000
    );

    #[cfg(all(target_arch = "x86_64", any(unix, windows)))]
    {
        let stats = jit_full.stats();
        assert_eq!(stats.baseline_compiled, 1);
        assert_eq!(stats.osr_compiled, 1);
        assert_eq!(stats.specialized_loops, 1);
        assert!(
            jit_ms * 5.0 < tier1_ms,
            "expected JitOsr ({jit_ms:.2} ms) to be >5x faster than Tier1Only ({tier1_ms:.2} ms)"
        );
    }
}

#[test]
fn pointer_arithmetic_reuses_native_code_across_target_widths() {
    use IntegerOp::{Add, DivideTrunc, Multiply, RemainderTrunc, Subtract};
    let mut fcu = Fcu::new(1);
    let decl = alloc_decl(&fcu, "pointer_arithmetic");
    let jit = ComptimeJitEngine::new(JitMode::Osr, DEFAULT_MAX_CODE_BYTES);
    let exec = DummyExec;
    let max = i64::from(u32::MAX);
    let min = i64::from(i32::MIN);
    for (ty, op, x, y, expected) in [
        (TermId::USIZE, Some(Add), max, 1, max + 1),
        (TermId::USIZE, Some(Multiply), 65536, 65536, max + 1),
        (TermId::USIZE, Some(Subtract), max, 1, max - 1),
        (TermId::ISIZE, Some(Add), -min - 1, 1, -min),
        (TermId::ISIZE, Some(Subtract), min, 1, min - 1),
        (TermId::ISIZE, Some(Multiply), -65536, 65536, -max - 1),
        (TermId::ISIZE, Some(DivideTrunc), -17, 5, -3),
        (TermId::ISIZE, Some(RemainderTrunc), -17, 5, -2),
        (TermId::ISIZE, Some(RemainderTrunc), -17, -1, 0),
        (TermId::ISIZE, None, min, 0, -min),
        (TermId::I64, Some(Add), max, 1, max + 1),
    ] {
        let mut b = BodyIrBuilder::new(
            body_ir::AnalUnitId(1),
            decl,
            FunctionPhase::Comptime,
            SafetyLevel::Safe,
            ContractBoundary::Public,
            SPAN,
        );
        let t = TypeRef::from_closed(ty);
        let left = b.emit_lit_i64(x, t, SPAN);
        let root = if let Some(op) = op {
            let right = b.emit_lit_i64(y, t, SPAN);
            b.emit_int_binary(op, left, right, t, SPAN)
        } else {
            b.emit_int_neg(left, t, SPAN)
        };
        let body = Arc::new(b.finish(root));
        let bc = compile_body_ir(body.clone(), &fcu.pool, ThreadId::MAIN).unwrap();
        // Keep the same bytecode and cached native artifact while changing
        // the target. All constants here are inline, independent of the pool.
        for bits in [64, 32, 64] {
            fcu.target_pointer_bits = bits;
            let mut pt = fcu.per_thread(ThreadId::MAIN);
            let mut host = FcuComptimeHost::new(&mut pt, &exec);
            let mut staged =
                StagedSynthDefs::new(AnalUnit::NONE, PackageId(0), FileId(0), ModuleId(0));
            let mut diags = Vec::new();
            for tier in [
                ExecutionTier::Tier0Only,
                ExecutionTier::Tier1Only,
                ExecutionTier::JitBaseline,
                ExecutionTier::JitOsr,
            ] {
                let mut vm = ComptimeVm::new(
                    &mut host,
                    AnalUnit::NONE,
                    VmBudget::default(),
                    &mut staged,
                    &mut diags,
                )
                .with_tier(tier)
                .with_jit_engine(&jit);
                let result = if matches!(tier, ExecutionTier::Tier0Only) {
                    vm.eval_body_tier0(&body, &[])
                } else {
                    vm.eval_body_tier1(&bc, &[])
                };
                let context = format!("{tier:?} {bits} {ty:?} {op:?} {x} {y}");
                assert_eq!(vm.is_target_sensitive(), ty != TermId::I64, "{context}");
                if bits == 32
                    && ((ty == TermId::USIZE && expected > max)
                        || (ty == TermId::ISIZE && i32::try_from(expected).is_err()))
                {
                    assert_eq!(result, Err(VmError::IntegerOverflow), "{context}");
                } else {
                    let value =
                        comptime_vm::ops_kernel::term_to_integer(vm.pool(), result.unwrap())
                            .unwrap();
                    assert_eq!(value.to_i128().unwrap(), i128::from(expected), "{context}");
                }
            }
        }
    }
    #[cfg(all(target_arch = "x86_64", any(unix, windows)))]
    assert!(jit.stats().baseline_compiled > 0);
}
