//! Regression tests for Wave 15 (`Issue 0172`) in `comptime_vm`:
//! - Enforces `body.contracts.postconditions` (`ensures`) across Tier 0, Tier 1, and step-mode
//!   (`eval_body_val_step`), binding `body.header.result_local` (and fallback uninit local).
//! - Ensures pure call memoization NEVER publishes an entry when `ensures` fails.
//! - Propagates evaluation faults (`DivisionByZero`, etc.) inside `requires` preconditions instead
//!   of swallowing them via `if let Ok(...)`.

use std::sync::Arc;

use body_ir::{
    BodyFlags, BodyIr, BodyIrBuilder, ContractBoundary, FunctionPhase, IntegerOp, LocalFlags,
    LocalMeta, SafetyLevel, SourceRange, TypeRef,
};
use comptime_vm::{
    ComptimeServices, ComptimeVm, EmittedDiagnostic, ExecutionTier, FcuComptimeHost,
    StagedSynthDefs, VmBudget, VmError, VmStepOutcome, VmVal,
};
use fcu::{
    AnalUnit, ContractBoundary as FcuBoundary, DeclFlags, DeclKind, DeclMeta, ElabError,
    ElabResult, Fcu, FileId, ModuleId, PackageId, PerThread, StableDefHash128, ThreadId,
    UnitExecutor,
};
use parking_lot::RwLock;
use rustc_hash::FxHashMap;
use semantic_pool::{DeclId, OptDeclId, OptSymId, TermId};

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

fn alloc_pure_comptime_fn(fcu: &Fcu, name: &str) -> DeclId {
    let sym = fcu.pool.intern_sym(ThreadId::MAIN, name);
    fcu.decls.alloc_static_decl(DeclMeta {
        pkg: PackageId(0),
        kind: DeclKind::Function,
        boundary: FcuBoundary::Public,
        file: FileId(0),
        module: ModuleId(0),
        flags: DeclFlags::IS_COMPTIME | DeclFlags::IS_PURE,
        hir_item: 0,
        name: sym,
        parent: OptDeclId::NONE,
        stable_hash: StableDefHash128::ZERO,
    })
}

/// Build `pure comptime fn lie_pos(x: i32) -> result: i32 where ensures result > 0 { x - 100 }`.
fn build_lie_pos_body(fcu: &Fcu, decl: DeclId) -> Arc<BodyIr> {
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
    let x_sym = fcu.pool.intern_sym(ThreadId::MAIN, "x");
    let res_sym = fcu.pool.intern_sym(ThreadId::MAIN, "result");
    let x_loc = b.push_local(LocalMeta::new(
        TypeRef::from_closed(TermId::I32),
        OptSymId::some(x_sym),
        LocalFlags::PARAM,
        0,
    ));
    let res_loc = b.push_local(LocalMeta::new(
        TypeRef::from_closed(TermId::I32),
        OptSymId::some(res_sym),
        LocalFlags::empty(),
        0,
    ));
    b.header.result_local = res_loc;

    let res_ref = b.emit_local(res_loc, TypeRef::from_closed(TermId::I32), SPAN);
    let zero = b.emit_lit_i64(0, TypeRef::from_closed(TermId::I32), SPAN);
    let post = b.emit_int_binary(
        IntegerOp::Greater,
        res_ref,
        zero,
        TypeRef::from_closed(TermId::BOOL),
        SPAN,
    );
    b.set_postconditions(&[post]);

    let x_ref = b.emit_local(x_loc, TypeRef::from_closed(TermId::I32), SPAN);
    let hundred = b.emit_lit_i64(100, TypeRef::from_closed(TermId::I32), SPAN);
    let root = b.emit_int_binary(
        IntegerOp::Subtract,
        x_ref,
        hundred,
        TypeRef::from_closed(TermId::I32),
        SPAN,
    );
    Arc::new(b.finish(root))
}

/// Build `pure comptime fn bad_req(d: i32) -> i32 where requires (10 / d) == 5 { 42 }`.
fn build_div_requires_body(fcu: &Fcu, decl: DeclId) -> Arc<BodyIr> {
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
    let d_sym = fcu.pool.intern_sym(ThreadId::MAIN, "d");
    let d_loc = b.push_local(LocalMeta::new(
        TypeRef::from_closed(TermId::I32),
        OptSymId::some(d_sym),
        LocalFlags::PARAM,
        0,
    ));

    let ten = b.emit_lit_i64(10, TypeRef::from_closed(TermId::I32), SPAN);
    let d_ref = b.emit_local(d_loc, TypeRef::from_closed(TermId::I32), SPAN);
    let quot = b.emit_int_binary(
        IntegerOp::DivideTrunc,
        ten,
        d_ref,
        TypeRef::from_closed(TermId::I32),
        SPAN,
    );
    let five = b.emit_lit_i64(5, TypeRef::from_closed(TermId::I32), SPAN);
    let pre = b.emit_int_binary(
        IntegerOp::Equal,
        quot,
        five,
        TypeRef::from_closed(TermId::BOOL),
        SPAN,
    );
    b.set_preconditions(&[pre]);

    let root = b.emit_lit_i64(42, TypeRef::from_closed(TermId::I32), SPAN);
    Arc::new(b.finish(root))
}

#[test]
fn issue_0172_ensures_checked_across_tier0_tier1_step_and_never_memoized() {
    let fcu = Fcu::new(1);
    let exec = BodyMapExec::default();
    let decl = alloc_pure_comptime_fn(&fcu, "lie_pos");
    let body = build_lie_pos_body(&fcu, decl);
    exec.register(&fcu, decl, Arc::clone(&body));
    let services = ComptimeServices::new();

    for tier in [ExecutionTier::Tier0Only, ExecutionTier::Tier1Only] {
        // Violation: lie_pos(1) = -99 violates `ensures result > 0`.
        let mut pt = fcu.per_thread(ThreadId::MAIN);
        let mut host = FcuComptimeHost::with_services(&mut pt, &exec, &services);
        let mut staged = StagedSynthDefs::new(AnalUnit::NONE, PackageId(0), FileId(0), ModuleId(0));
        let mut diags: Vec<EmittedDiagnostic> = Vec::new();
        let mut vm = ComptimeVm::new(
            &mut host,
            AnalUnit::NONE,
            VmBudget::default(),
            &mut staged,
            &mut diags,
        )
        .with_tier(tier);

        let err = vm
            .call_decl(decl, &[VmVal::from_i32(1)])
            .expect_err("violated `ensures` must fail");
        assert!(
            matches!(err, VmError::CompileError(ref msg) if msg.contains("ensures")),
            "expected ensures CompileError on {tier:?}, got {err:?}"
        );
        // Second call with the same args must STILL fail (never memoized!).
        let err2 = vm
            .call_decl(decl, &[VmVal::from_i32(1)])
            .expect_err("failed `ensures` must never be memoized");
        assert!(matches!(err2, VmError::CompileError(_)));

        // Valid call: lie_pos(142) = 42 satisfies `ensures result > 0`.
        let ok = vm
            .call_decl(decl, &[VmVal::from_i32(142)])
            .expect("valid `ensures` must succeed");
        let expected = fcu
            .pool
            .intern_term(ThreadId::MAIN, &semantic_pool::TermKey::ValIntI32(42));
        assert_eq!(ok, expected);
    }

    // Step-mode (`eval_body_val_step`) must ALSO enforce `ensures`.
    {
        let mut pt = fcu.per_thread(ThreadId::MAIN);
        let mut host = FcuComptimeHost::with_services(&mut pt, &exec, &services);
        let mut staged = StagedSynthDefs::new(AnalUnit::NONE, PackageId(0), FileId(0), ModuleId(0));
        let mut diags: Vec<EmittedDiagnostic> = Vec::new();
        let mut vm = ComptimeVm::new(
            &mut host,
            AnalUnit::NONE,
            VmBudget::default(),
            &mut staged,
            &mut diags,
        );
        let err = vm
            .eval_body_val_step(&body, &[VmVal::from_i32(1)])
            .expect_err("step-mode must reject violated `ensures`");
        assert!(matches!(err, VmError::CompileError(ref msg) if msg.contains("ensures")));

        let ok = vm
            .eval_body_val_step(&body, &[VmVal::from_i32(142)])
            .expect("step-mode must accept satisfied `ensures`");
        assert!(matches!(ok, VmStepOutcome::Completed(_)));
    }
}

#[test]
fn issue_0172_requires_div_zero_propagated_across_tier0_tier1_and_step() {
    let fcu = Fcu::new(1);
    let exec = BodyMapExec::default();
    let decl = alloc_pure_comptime_fn(&fcu, "bad_req");
    let body = build_div_requires_body(&fcu, decl);
    exec.register(&fcu, decl, Arc::clone(&body));
    let services = ComptimeServices::new();

    for tier in [ExecutionTier::Tier0Only, ExecutionTier::Tier1Only] {
        let mut pt = fcu.per_thread(ThreadId::MAIN);
        let mut host = FcuComptimeHost::with_services(&mut pt, &exec, &services);
        let mut staged = StagedSynthDefs::new(AnalUnit::NONE, PackageId(0), FileId(0), ModuleId(0));
        let mut diags: Vec<EmittedDiagnostic> = Vec::new();
        let mut vm = ComptimeVm::new(
            &mut host,
            AnalUnit::NONE,
            VmBudget::default(),
            &mut staged,
            &mut diags,
        )
        .with_tier(tier);

        // d = 0: `10 / 0` MUST propagate DivisionByZero instead of being swallowed!
        let err = vm
            .call_decl(decl, &[VmVal::from_i32(0)])
            .expect_err("div-by-zero in `requires` must NOT be swallowed");
        assert!(
            matches!(err, VmError::DivisionByZero),
            "expected DivisionByZero on {tier:?}, got {err:?}"
        );

        // d = 5: `(10 / 5) == 5` is false -> precondition violated.
        let err_false = vm
            .call_decl(decl, &[VmVal::from_i32(5)])
            .expect_err("false `requires` must fail");
        assert!(matches!(err_false, VmError::CompileError(ref msg) if msg.contains("requires")));

        // d = 2: `(10 / 2) == 5` is true -> returns 42.
        let ok = vm
            .call_decl(decl, &[VmVal::from_i32(2)])
            .expect("satisfied `requires` must succeed");
        let expected = fcu
            .pool
            .intern_term(ThreadId::MAIN, &semantic_pool::TermKey::ValIntI32(42));
        assert_eq!(ok, expected);
    }

    // Step-mode must ALSO propagate DivisionByZero from `requires`.
    {
        let mut pt = fcu.per_thread(ThreadId::MAIN);
        let mut host = FcuComptimeHost::with_services(&mut pt, &exec, &services);
        let mut staged = StagedSynthDefs::new(AnalUnit::NONE, PackageId(0), FileId(0), ModuleId(0));
        let mut diags: Vec<EmittedDiagnostic> = Vec::new();
        let mut vm = ComptimeVm::new(
            &mut host,
            AnalUnit::NONE,
            VmBudget::default(),
            &mut staged,
            &mut diags,
        );
        let err = vm
            .eval_body_val_step(&body, &[VmVal::from_i32(0)])
            .expect_err("step-mode must propagate DivisionByZero in `requires`");
        assert!(matches!(err, VmError::DivisionByZero));
    }
}
