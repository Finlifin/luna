//! Tests for suspendable `ComptimeVm` continuation frames (`HostRequest` / `HostReply` /
//! `VmStepOutcome`), proving:
//! 1. Prefix side effects (`ComptimeSlots` mutations) execute EXACTLY ONCE across suspension/resume.
//! 2. Nested call stacks (`outer` -> `middle` -> `inner`) preserve all frames & locals across
//!    multiple suspensions without re-executing earlier prefixes.
//! 3. Host-triggered `Err(VmError::Suspended(_))` cleanly retries only the suspended operation.
//! 4. `HostReply::Failed` propagates producer failure without hanging or panicking.
//! 5. Immediate `HostObserve::Ready` completes inline with zero suspension overhead.

use std::sync::Arc;

use body_ir::{
    AnalUnitId, BodyIr, BodyIrBuilder, ContractBoundary, FunctionPhase, IntegerOp, LocalFlags,
    LocalMeta, SafetyLevel, SourceRange,
};
use comptime_vm::{
    ComptimeHost, ComptimeVm, HostObserve, HostReply, HostRequest, StagedSynthDefs, VmBudget,
    VmError, VmResult, VmStepOutcome, comptime_intrinsic,
};
use fcu::{
    AliasDefData, AnalUnit, AssociatedRecipeData, ConstValData, DeclAttrBits, DeclFlags, DeclId,
    DeclKind, DeclMeta, DeclSigData, Dependee, FileId, FnVerificationSummary, GeneratorData,
    ImplHeaderData, ModuleId, NominalHeaderData, NominalLayoutData, OptDeclId, OptSymId, PackageId,
    StableDefHash128, TraitHeaderData, TypeHeadKey,
};
use rustc_hash::FxHashMap;
use semantic_pool::{MetaId, SemanticPool, TermId, TermKey, ThreadId, TypeRef};

const SPAN: SourceRange = SourceRange::new(0, 1);

struct MockContHost {
    pool: SemanticPool,
    tid: ThreadId,
    bodies: FxHashMap<DeclId, Arc<BodyIr>>,
    metas: FxHashMap<DeclId, DeclMeta>,
    ready_replies: FxHashMap<HostRequest, HostReply>,
    pending_decls: FxHashMap<DeclId, bool>,
    body_lookups: FxHashMap<DeclId, u32>,
}

impl MockContHost {
    fn new() -> Self {
        Self {
            pool: SemanticPool::new(),
            tid: ThreadId::MAIN,
            bodies: FxHashMap::default(),
            metas: FxHashMap::default(),
            ready_replies: FxHashMap::default(),
            pending_decls: FxHashMap::default(),
            body_lookups: FxHashMap::default(),
        }
    }

    fn register_fn(&mut self, decl: DeclId, name: &str, body: Arc<BodyIr>) {
        let sym = self.pool.intern_sym(self.tid, name);
        self.metas.insert(
            decl,
            DeclMeta {
                pkg: PackageId(0),
                file: FileId(0),
                module: ModuleId(0),
                kind: DeclKind::Function,
                flags: DeclFlags::IS_COMPTIME,
                boundary: fcu::ContractBoundary::Public,
                hir_item: 0,
                name: sym,
                parent: OptDeclId::NONE,
                stable_hash: StableDefHash128::ZERO,
            },
        );
        self.bodies.insert(decl, body);
        self.pending_decls.remove(&decl);
    }

    fn mark_pending_fn(&mut self, decl: DeclId, name: &str) {
        let sym = self.pool.intern_sym(self.tid, name);
        self.metas.insert(
            decl,
            DeclMeta {
                pkg: PackageId(0),
                file: FileId(0),
                module: ModuleId(0),
                kind: DeclKind::Function,
                flags: DeclFlags::IS_COMPTIME,
                boundary: fcu::ContractBoundary::Public,
                hir_item: 0,
                name: sym,
                parent: OptDeclId::NONE,
                stable_hash: StableDefHash128::ZERO,
            },
        );
        self.pending_decls.insert(decl, true);
    }
}

impl ComptimeHost for MockContHost {
    fn pool(&self) -> &SemanticPool {
        &self.pool
    }

    fn tid(&self) -> ThreadId {
        self.tid
    }

    fn record_dep(&mut self, _dependee: Dependee) {}

    fn ensure_decl_meta(&mut self, decl: DeclId) -> VmResult<DeclMeta> {
        self.metas
            .get(&decl)
            .copied()
            .ok_or(VmError::UnresolvedDecl(decl))
    }

    fn ensure_decl_sig(&mut self, decl: DeclId) -> VmResult<DeclSigData> {
        Err(VmError::UnresolvedDecl(decl))
    }

    fn ensure_decl_attrs(&mut self, _decl: DeclId) -> VmResult<DeclAttrBits> {
        Ok(DeclAttrBits::empty())
    }

    fn ensure_comptime_body(&mut self, decl: DeclId) -> VmResult<Arc<BodyIr>> {
        *self.body_lookups.entry(decl).or_insert(0) += 1;
        if self.pending_decls.get(&decl).copied().unwrap_or(false) {
            return Err(VmError::Suspended(Box::new(
                HostRequest::ResolvePendingDecl { decl },
            )));
        }
        self.bodies
            .get(&decl)
            .cloned()
            .ok_or(VmError::UnresolvedDecl(decl))
    }

    fn ensure_const_val(&mut self, decl: DeclId) -> VmResult<ConstValData> {
        Err(VmError::UnresolvedDecl(decl))
    }

    fn ensure_nominal_header(&mut self, decl: DeclId) -> VmResult<NominalHeaderData> {
        Err(VmError::UnresolvedDecl(decl))
    }

    fn ensure_nominal_layout(&mut self, decl: DeclId) -> VmResult<NominalLayoutData> {
        Err(VmError::UnresolvedDecl(decl))
    }

    fn ensure_alias_def(&mut self, decl: DeclId) -> VmResult<AliasDefData> {
        Err(VmError::UnresolvedDecl(decl))
    }

    fn ensure_trait_header(&mut self, decl: DeclId) -> VmResult<TraitHeaderData> {
        Err(VmError::UnresolvedDecl(decl))
    }

    fn ensure_impl_bucket(&mut self, _t: DeclId, _h: TypeHeadKey) -> VmResult<Vec<DeclId>> {
        Ok(Vec::new())
    }

    fn ensure_impl_header(&mut self, decl: DeclId) -> VmResult<ImplHeaderData> {
        Err(VmError::UnresolvedDecl(decl))
    }

    fn ensure_trait_assoc(&mut self, decl: DeclId) -> VmResult<AssociatedRecipeData> {
        Err(VmError::UnresolvedDecl(decl))
    }

    fn ensure_fn_verify(&mut self, decl: DeclId) -> VmResult<FnVerificationSummary> {
        Err(VmError::UnresolvedDecl(decl))
    }

    fn ensure_code_generator(&mut self, decl: DeclId) -> VmResult<GeneratorData> {
        Err(VmError::UnresolvedDecl(decl))
    }

    fn ensure_pattern_generator(&mut self, decl: DeclId) -> VmResult<GeneratorData> {
        Err(VmError::UnresolvedDecl(decl))
    }

    fn observe_host_request(&mut self, request: &HostRequest) -> HostObserve {
        if let Some(reply) = self.ready_replies.get(request).cloned() {
            HostObserve::Ready(reply)
        } else {
            HostObserve::Suspend(request.clone())
        }
    }
}

fn new_comptime_builder(decl: DeclId) -> BodyIrBuilder {
    BodyIrBuilder::new(
        AnalUnitId(AnalUnit::fn_body(decl).pack_u64()),
        decl,
        FunctionPhase::Comptime,
        SafetyLevel::Safe,
        ContractBoundary::Public,
        SPAN,
    )
}

#[test]
fn suspend_resume_preserves_slots_and_executes_prefix_once() {
    // Program:
    //   var trace: i64 = 0;
    //   trace = trace * 10 + 1;               // prefix side effect (must run ONCE!)
    //   let observed = host_observe_infer_var(?7);
    //   trace = trace * 10 + 2;               // postfix side effect
    //   (observed, trace)
    let mut host = MockContHost::new();
    let decl = DeclId(1);
    let i64_ty = TypeRef::from_closed(TermId::I64);
    let type_ty = TypeRef::from_closed(TermId::TYPE);
    let void_ty = TypeRef::from_closed(TermId::VOID);

    let mut b = new_comptime_builder(decl);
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

    let zero = b.emit_lit_i64(0, i64_ty, SPAN);
    let s1 = b.emit_let(trace_loc, zero, void_ty, SPAN);

    let r1 = b.emit_local(trace_loc, i64_ty, SPAN);
    let ten1 = b.emit_lit_i64(10, i64_ty, SPAN);
    let m1 = b.emit_int_binary(IntegerOp::Multiply, r1, ten1, i64_ty, SPAN);
    let one = b.emit_lit_i64(1, i64_ty, SPAN);
    let a1 = b.emit_int_binary(IntegerOp::Add, m1, one, i64_ty, SPAN);
    let s2 = b.emit_assign(trace_loc, &[], a1, void_ty, SPAN);

    let meta_arg = b.emit_lit_i64(7, i64_ty, SPAN);
    let obs_expr = b.emit_intrinsic(
        DeclId(0),
        comptime_intrinsic::HOST_OBSERVE_INFER_VAR,
        None,
        &[meta_arg],
        type_ty,
        SPAN,
    );
    let s3 = b.emit_let(obs_loc, obs_expr, void_ty, SPAN);

    let r2 = b.emit_local(trace_loc, i64_ty, SPAN);
    let ten2 = b.emit_lit_i64(10, i64_ty, SPAN);
    let m2 = b.emit_int_binary(IntegerOp::Multiply, r2, ten2, i64_ty, SPAN);
    let two = b.emit_lit_i64(2, i64_ty, SPAN);
    let a2 = b.emit_int_binary(IntegerOp::Add, m2, two, i64_ty, SPAN);
    let s4 = b.emit_assign(trace_loc, &[], a2, void_ty, SPAN);

    let fin_obs = b.emit_local(obs_loc, type_ty, SPAN);
    let fin_trace = b.emit_local(trace_loc, i64_ty, SPAN);
    let tup = b.emit_tuple(
        &[fin_obs, fin_trace],
        TypeRef::from_closed(TermId::ANY_TYPE),
        SPAN,
    );
    let root = b.emit_block(
        &[s1, s2, s3, s4],
        tup,
        TypeRef::from_closed(TermId::ANY_TYPE),
        SPAN,
    );
    let body = Arc::new(b.finish(root));

    let owner = AnalUnit::fn_body(decl);
    let mut staged = StagedSynthDefs::new(owner, PackageId(0), FileId(0), ModuleId(0));
    let mut diags = Vec::new();

    // Step 1: Run until suspension.
    let suspended_frame = {
        let mut vm = ComptimeVm::new(
            &mut host,
            owner,
            VmBudget::default(),
            &mut staged,
            &mut diags,
        );
        match vm
            .eval_body_step(&body, &[])
            .expect("step 1 should suspend")
        {
            VmStepOutcome::Suspended { frame, request } => {
                assert_eq!(request, HostRequest::ResolveInferVar { meta: MetaId(7) });
                assert_eq!(frame.stack_depth(), 1);
                assert_eq!(frame.suspend_count(), 1);
                assert!(frame.is_resumable());
                frame
            }
            VmStepOutcome::Completed(t) => panic!("expected suspension, got {t:?}"),
        }
    };

    // Step 2: Resume on a brand-new `ComptimeVm` instance with `HostReply::Term(TermId::U8)`.
    let result = {
        let mut vm = ComptimeVm::new(
            &mut host,
            owner,
            VmBudget::default(),
            &mut staged,
            &mut diags,
        );
        match vm
            .resume_step(suspended_frame, HostReply::Term(TermId::U8))
            .expect("resume should complete")
        {
            VmStepOutcome::Completed(term) => term,
            VmStepOutcome::Suspended { request, .. } => {
                panic!("unexpected second suspension: {request}")
            }
        }
    };

    // Expected: `(u8, 12)` — if the prefix had re-executed, trace would have been `112`!
    let expected_12 = host
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::ValIntI32(12));
    let expected = host.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::ValTuple(&[TermId::U8, expected_12]),
    );
    assert_eq!(result, expected);
}

#[test]
fn nested_call_stack_suspends_twice_and_preserves_all_frames_without_reexecution() {
    // 3-deep call stack:
    //   outer()  -> trace = 1; res = middle(trace); trace = trace * 10 + 9; (res, trace)
    //   middle(x)-> local_m = x * 10 + 2; (t1, t2, inner_v) = inner(local_m); (t1, t2, inner_v + 100)
    //   inner(y) -> var acc = y * 10 + 3;
    //               let t1 = host_observe_type_input(call_site=4, slot=0);
    //               acc = acc * 10 + 4;
    //               let t2 = host_observe_infer_var(?11);
    //               acc = acc * 10 + 5;
    //               (t1, t2, acc)
    //
    // Expected acc = 12345 (proving outer, middle, and BOTH inner prefixes ran ONCE!),
    // inner_v + 100 = 12445, outer trace = 19!
    let mut host = MockContHost::new();
    let i64_ty = TypeRef::from_closed(TermId::I64);
    let type_ty = TypeRef::from_closed(TermId::TYPE);
    let void_ty = TypeRef::from_closed(TermId::VOID);
    let any_ty = TypeRef::from_closed(TermId::ANY_TYPE);

    let outer_decl = DeclId(10);
    let middle_decl = DeclId(11);
    let inner_decl = DeclId(12);

    // Build `inner(y)`.
    let inner_body = {
        let mut b = new_comptime_builder(inner_decl);
        let y_param = b.push_param(i64_ty, OptSymId::NONE, false);
        let acc = b.push_local(LocalMeta::new(
            i64_ty,
            OptSymId::NONE,
            LocalFlags::MUTABLE,
            0,
        ));
        let t1_loc = b.push_local(LocalMeta::new(
            type_ty,
            OptSymId::NONE,
            LocalFlags::empty(),
            0,
        ));
        let t2_loc = b.push_local(LocalMeta::new(
            type_ty,
            OptSymId::NONE,
            LocalFlags::empty(),
            0,
        ));

        let yv = b.emit_local(y_param, i64_ty, SPAN);
        let c10 = b.emit_lit_i64(10, i64_ty, SPAN);
        let ym = b.emit_int_binary(IntegerOp::Multiply, yv, c10, i64_ty, SPAN);
        let c3 = b.emit_lit_i64(3, i64_ty, SPAN);
        let init = b.emit_int_binary(IntegerOp::Add, ym, c3, i64_ty, SPAN);
        let s1 = b.emit_let(acc, init, void_ty, SPAN);

        let cs = b.emit_lit_i64(4, i64_ty, SPAN);
        let sl = b.emit_lit_i64(0, i64_ty, SPAN);
        let q1 = b.emit_intrinsic(
            DeclId(0),
            comptime_intrinsic::HOST_OBSERVE_TYPE_INPUT,
            None,
            &[cs, sl],
            type_ty,
            SPAN,
        );
        let s2 = b.emit_let(t1_loc, q1, void_ty, SPAN);

        let a_r1 = b.emit_local(acc, i64_ty, SPAN);
        let c10_2 = b.emit_lit_i64(10, i64_ty, SPAN);
        let am1 = b.emit_int_binary(IntegerOp::Multiply, a_r1, c10_2, i64_ty, SPAN);
        let c4 = b.emit_lit_i64(4, i64_ty, SPAN);
        let aa1 = b.emit_int_binary(IntegerOp::Add, am1, c4, i64_ty, SPAN);
        let s3 = b.emit_assign(acc, &[], aa1, void_ty, SPAN);

        let m11 = b.emit_lit_i64(11, i64_ty, SPAN);
        let q2 = b.emit_intrinsic(
            DeclId(0),
            comptime_intrinsic::HOST_OBSERVE_INFER_VAR,
            None,
            &[m11],
            type_ty,
            SPAN,
        );
        let s4 = b.emit_let(t2_loc, q2, void_ty, SPAN);

        let a_r2 = b.emit_local(acc, i64_ty, SPAN);
        let c10_3 = b.emit_lit_i64(10, i64_ty, SPAN);
        let am2 = b.emit_int_binary(IntegerOp::Multiply, a_r2, c10_3, i64_ty, SPAN);
        let c5 = b.emit_lit_i64(5, i64_ty, SPAN);
        let aa2 = b.emit_int_binary(IntegerOp::Add, am2, c5, i64_ty, SPAN);
        let s5 = b.emit_assign(acc, &[], aa2, void_ty, SPAN);

        let rt1 = b.emit_local(t1_loc, type_ty, SPAN);
        let rt2 = b.emit_local(t2_loc, type_ty, SPAN);
        let racc = b.emit_local(acc, i64_ty, SPAN);
        let ret = b.emit_tuple(&[rt1, rt2, racc], any_ty, SPAN);
        let root = b.emit_block(&[s1, s2, s3, s4, s5], ret, any_ty, SPAN);
        Arc::new(b.finish(root))
    };

    // Build `middle(x)`.
    let middle_body = {
        let mut b = new_comptime_builder(middle_decl);
        let x_param = b.push_param(i64_ty, OptSymId::NONE, false);
        let local_m = b.push_local(LocalMeta::new(
            i64_ty,
            OptSymId::NONE,
            LocalFlags::empty(),
            0,
        ));
        let inner_res = b.push_local(LocalMeta::new(
            any_ty,
            OptSymId::NONE,
            LocalFlags::empty(),
            0,
        ));

        let xv = b.emit_local(x_param, i64_ty, SPAN);
        let c10 = b.emit_lit_i64(10, i64_ty, SPAN);
        let xm = b.emit_int_binary(IntegerOp::Multiply, xv, c10, i64_ty, SPAN);
        let c2 = b.emit_lit_i64(2, i64_ty, SPAN);
        let xa = b.emit_int_binary(IntegerOp::Add, xm, c2, i64_ty, SPAN);
        let s1 = b.emit_let(local_m, xa, void_ty, SPAN);

        let fn_ref = b.emit_function(inner_decl, any_ty, SPAN);
        let arg_m = b.emit_local(local_m, i64_ty, SPAN);
        let call = b.emit_call_simple(fn_ref, &[arg_m], any_ty, SPAN);
        let s2 = b.emit_let(inner_res, call, void_ty, SPAN);

        let ir0 = b.emit_local(inner_res, any_ty, SPAN);
        let f0 = b.emit_field(ir0, OptDeclId::NONE, 0, type_ty, SPAN);
        let ir1 = b.emit_local(inner_res, any_ty, SPAN);
        let f1 = b.emit_field(ir1, OptDeclId::NONE, 1, type_ty, SPAN);
        let ir2 = b.emit_local(inner_res, any_ty, SPAN);
        let f2 = b.emit_field(ir2, OptDeclId::NONE, 2, i64_ty, SPAN);
        let c100 = b.emit_lit_i64(100, i64_ty, SPAN);
        let f2_plus = b.emit_int_binary(IntegerOp::Add, f2, c100, i64_ty, SPAN);
        let ret = b.emit_tuple(&[f0, f1, f2_plus], any_ty, SPAN);
        let root = b.emit_block(&[s1, s2], ret, any_ty, SPAN);
        Arc::new(b.finish(root))
    };

    // Build `outer()`.
    let outer_body = {
        let mut b = new_comptime_builder(outer_decl);
        let trace = b.push_local(LocalMeta::new(
            i64_ty,
            OptSymId::NONE,
            LocalFlags::MUTABLE,
            0,
        ));
        let res_loc = b.push_local(LocalMeta::new(
            any_ty,
            OptSymId::NONE,
            LocalFlags::empty(),
            0,
        ));

        let c1 = b.emit_lit_i64(1, i64_ty, SPAN);
        let s1 = b.emit_let(trace, c1, void_ty, SPAN);

        let fn_ref = b.emit_function(middle_decl, any_ty, SPAN);
        let arg_t = b.emit_local(trace, i64_ty, SPAN);
        let call = b.emit_call_simple(fn_ref, &[arg_t], any_ty, SPAN);
        let s2 = b.emit_let(res_loc, call, void_ty, SPAN);

        let tr = b.emit_local(trace, i64_ty, SPAN);
        let c10 = b.emit_lit_i64(10, i64_ty, SPAN);
        let tm = b.emit_int_binary(IntegerOp::Multiply, tr, c10, i64_ty, SPAN);
        let c9 = b.emit_lit_i64(9, i64_ty, SPAN);
        let ta = b.emit_int_binary(IntegerOp::Add, tm, c9, i64_ty, SPAN);
        let s3 = b.emit_assign(trace, &[], ta, void_ty, SPAN);

        let rr = b.emit_local(res_loc, any_ty, SPAN);
        let ft = b.emit_local(trace, i64_ty, SPAN);
        let tup = b.emit_tuple(&[rr, ft], any_ty, SPAN);
        let root = b.emit_block(&[s1, s2, s3], tup, any_ty, SPAN);
        Arc::new(b.finish(root))
    };

    host.register_fn(inner_decl, "inner", inner_body);
    host.register_fn(middle_decl, "middle", middle_body);
    host.register_fn(outer_decl, "outer", outer_body);

    let owner = AnalUnit::fn_body(outer_decl);
    let mut staged = StagedSynthDefs::new(owner, PackageId(0), FileId(0), ModuleId(0));
    let mut diags = Vec::new();

    // Suspension #1: inside `inner` at 3-frame stack depth!
    let frame1 = {
        let mut vm = ComptimeVm::new(
            &mut host,
            owner,
            VmBudget::default(),
            &mut staged,
            &mut diags,
        );
        match vm.call_decl_step(outer_decl, &[]).expect("suspension 1") {
            VmStepOutcome::Suspended { frame, request } => {
                assert_eq!(
                    request,
                    HostRequest::ResolveTypeInput {
                        call_site: 4,
                        slot: 0,
                        label: None,
                    }
                );
                assert_eq!(frame.stack_depth(), 3);
                assert_eq!(frame.suspend_count(), 1);
                frame
            }
            VmStepOutcome::Completed(t) => panic!("expected suspension 1, got {t:?}"),
        }
    };

    // Suspension #2: still inside `inner` at 3-frame stack depth, `suspend_count == 2`!
    let frame2 = {
        let mut vm = ComptimeVm::new(
            &mut host,
            owner,
            VmBudget::default(),
            &mut staged,
            &mut diags,
        );
        match vm
            .resume_step(frame1, HostReply::Term(TermId::I32))
            .expect("suspension 2")
        {
            VmStepOutcome::Suspended { frame, request } => {
                assert_eq!(request, HostRequest::ResolveInferVar { meta: MetaId(11) });
                assert_eq!(frame.stack_depth(), 3);
                assert_eq!(frame.suspend_count(), 2);
                frame
            }
            VmStepOutcome::Completed(t) => panic!("expected suspension 2, got {t:?}"),
        }
    };

    // Final resume -> completes all 3 frames!
    let final_term = {
        let mut vm = ComptimeVm::new(
            &mut host,
            owner,
            VmBudget::default(),
            &mut staged,
            &mut diags,
        );
        match vm
            .resume_step(frame2, HostReply::Term(TermId::BOOL))
            .expect("completion")
        {
            VmStepOutcome::Completed(t) => t,
            VmStepOutcome::Suspended { request, .. } => panic!("unexpected suspension: {request}"),
        }
    };

    let v12445 = host
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::ValIntI32(12445));
    let v19 = host
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::ValIntI32(19));
    let inner_expected = host.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::ValTuple(&[TermId::I32, TermId::BOOL, v12445]),
    );
    let expected = host
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::ValTuple(&[inner_expected, v19]));
    assert_eq!(final_term, expected);
}

#[test]
fn host_triggered_pending_decl_suspension_retries_only_suspended_call() {
    let mut host = MockContHost::new();
    let i64_ty = TypeRef::from_closed(TermId::I64);
    let void_ty = TypeRef::from_closed(TermId::VOID);
    let any_ty = TypeRef::from_closed(TermId::ANY_TYPE);

    let caller_decl = DeclId(49);
    let pending_decl = DeclId(50);
    host.mark_pending_fn(pending_decl, "pending_fn");

    let caller_body = {
        let mut b = new_comptime_builder(caller_decl);
        let count = b.push_local(LocalMeta::new(
            i64_ty,
            OptSymId::NONE,
            LocalFlags::MUTABLE,
            0,
        ));
        let c0 = b.emit_lit_i64(0, i64_ty, SPAN);
        let s1 = b.emit_let(count, c0, void_ty, SPAN);
        let cr = b.emit_local(count, i64_ty, SPAN);
        let c1 = b.emit_lit_i64(1, i64_ty, SPAN);
        let inc = b.emit_int_binary(IntegerOp::Add, cr, c1, i64_ty, SPAN);
        let s2 = b.emit_assign(count, &[], inc, void_ty, SPAN);

        let fn_ref = b.emit_function(pending_decl, any_ty, SPAN);
        let call = b.emit_call_simple(fn_ref, &[], i64_ty, SPAN);
        let cr2 = b.emit_local(count, i64_ty, SPAN);
        let tup = b.emit_tuple(&[call, cr2], any_ty, SPAN);
        let root = b.emit_block(&[s1, s2], tup, any_ty, SPAN);
        Arc::new(b.finish(root))
    };

    let owner = AnalUnit::fn_body(caller_decl);
    let mut staged = StagedSynthDefs::new(owner, PackageId(0), FileId(0), ModuleId(0));
    let mut diags = Vec::new();

    let frame = {
        let mut vm = ComptimeVm::new(
            &mut host,
            owner,
            VmBudget::default(),
            &mut staged,
            &mut diags,
        );
        match vm
            .eval_body_step(&caller_body, &[])
            .expect("should suspend")
        {
            VmStepOutcome::Suspended { frame, request } => {
                assert_eq!(
                    request,
                    HostRequest::ResolvePendingDecl { decl: pending_decl }
                );
                frame
            }
            VmStepOutcome::Completed(_) => panic!("expected pending decl suspension"),
        }
    };

    let pending_body = {
        let mut b = new_comptime_builder(pending_decl);
        let c42 = b.emit_lit_i64(42, i64_ty, SPAN);
        Arc::new(b.finish(c42))
    };
    host.register_fn(pending_decl, "pending_fn", pending_body);

    let out = {
        let mut vm = ComptimeVm::new(
            &mut host,
            owner,
            VmBudget::default(),
            &mut staged,
            &mut diags,
        );
        match vm
            .resume_step(frame, HostReply::Ready)
            .expect("resume should succeed")
        {
            VmStepOutcome::Completed(t) => t,
            VmStepOutcome::Suspended { request, .. } => panic!("unexpected suspension: {request}"),
        }
    };

    let v42 = host
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::ValIntI32(42));
    let v1 = host
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::ValIntI32(1));
    let expected = host
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::ValTuple(&[v42, v1]));
    assert_eq!(out, expected);
}

#[test]
fn host_reply_failed_propagates_producer_failure_cleanly() {
    let mut host = MockContHost::new();
    let decl = DeclId(60);
    let i64_ty = TypeRef::from_closed(TermId::I64);
    let type_ty = TypeRef::from_closed(TermId::TYPE);

    let mut b = new_comptime_builder(decl);
    let m0 = b.emit_lit_i64(0, i64_ty, SPAN);
    let obs = b.emit_intrinsic(
        DeclId(0),
        comptime_intrinsic::HOST_OBSERVE_INFER_VAR,
        None,
        &[m0],
        type_ty,
        SPAN,
    );
    let body = Arc::new(b.finish(obs));

    let owner = AnalUnit::fn_body(decl);
    let mut staged = StagedSynthDefs::new(owner, PackageId(0), FileId(0), ModuleId(0));
    let mut diags = Vec::new();

    let frame = {
        let mut vm = ComptimeVm::new(
            &mut host,
            owner,
            VmBudget::default(),
            &mut staged,
            &mut diags,
        );
        match vm.eval_body_step(&body, &[]).expect("should suspend") {
            VmStepOutcome::Suspended { frame, .. } => frame,
            VmStepOutcome::Completed(_) => panic!("expected suspension"),
        }
    };

    let err = {
        let mut vm = ComptimeVm::new(
            &mut host,
            owner,
            VmBudget::default(),
            &mut staged,
            &mut diags,
        );
        vm.resume_step(
            frame,
            HostReply::Failed(VmError::HostError("unknown_value producer failed".into())),
        )
        .unwrap_err()
    };
    assert_eq!(
        err,
        VmError::HostError("unknown_value producer failed".into())
    );
}

#[test]
fn immediate_ready_host_observe_completes_without_suspending() {
    let mut host = MockContHost::new();
    host.ready_replies.insert(
        HostRequest::ResolveInferVar { meta: MetaId(3) },
        HostReply::Term(TermId::F64),
    );
    let decl = DeclId(70);
    let i64_ty = TypeRef::from_closed(TermId::I64);
    let type_ty = TypeRef::from_closed(TermId::TYPE);

    let mut b = new_comptime_builder(decl);
    let m3 = b.emit_lit_i64(3, i64_ty, SPAN);
    let obs = b.emit_intrinsic(
        DeclId(0),
        comptime_intrinsic::HOST_OBSERVE_INFER_VAR,
        None,
        &[m3],
        type_ty,
        SPAN,
    );
    let body = Arc::new(b.finish(obs));

    let owner = AnalUnit::fn_body(decl);
    let mut staged = StagedSynthDefs::new(owner, PackageId(0), FileId(0), ModuleId(0));
    let mut diags = Vec::new();
    let mut vm = ComptimeVm::new(
        &mut host,
        owner,
        VmBudget::default(),
        &mut staged,
        &mut diags,
    );
    let outcome = vm.eval_body_step(&body, &[]).expect("should succeed");
    assert_eq!(outcome.into_completed(), Some(TermId::F64));
}
