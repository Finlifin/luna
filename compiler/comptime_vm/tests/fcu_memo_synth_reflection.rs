//! Integration tests for:
//! - Cross-thread `SemanticPool` `MemoizedCall` deduplication + `DepGraph` dependency replay.
//! - Direct `meta.*` reflection (`StructFieldTypes`, `TypeLayout`, `TypeId`, `BoundedStackBytes`).
//! - Transactional `StagedSynthDefs` (`BuildStruct`/`BuildEnum`/`BuildNewtype`) commit vs rollback.
//! - CMTT (`QuoteExpr`, `validate_runtime_interface`, pure-local `splice_body_fragment`).
//! - `DecideAllocErr`-style conditional error-row evaluation returning `TermId::EMPTY_ROW`
//!   vs `[AllocErr]` with ZERO `nir::Package`!

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use body_ir::{
    BodyFlags, BodyFragment, BodyIrBuilder, BuildNominalKind, ContractBoundary,
    FragmentContextEntry, FragmentPortEntry, FunctionPhase, IntegerOp, LocalFlags, LocalIdx,
    LocalMeta, PortBinding, ReflectUnaryOp, SafetyLevel, SourceRange, TypeKindQuery,
    TypeLayoutQuery, TypeRef,
};
use comptime_vm::{
    ComptimeServices, ComptimeVm, CustomEqBucketKey, CustomEqMemoTable, ExecutionTier,
    FcuComptimeHost, StagedSynthDefs, SynthFieldSpec, VmBudget, VmError, VmVal,
    encode_synth_fields, splice_body_fragment, validate_runtime_interface,
};
use fcu::{
    AnalUnit, ContractBoundary as FcuBoundary, DeclFlags, DeclKind, DeclMeta, Dependee, ElabError,
    ElabResult, Fcu, FileId, GlobalRuntimeOrigin, ModuleId, NominalHeaderData, PackageId,
    PerThread, StableDefHash128, StackBoundKind, SummaryInput, ThreadId, UnitExecutor,
};
use semantic_pool::{
    DeclId, ExtraSlice, GlobalRuntimeId, OptDeclId, OptSymId, OptTermId, Sort, TermData, TermId,
    TermKey,
};

const SPAN: SourceRange = SourceRange { start: 0, end: 1 };

struct CountingExec {
    body_fetches: AtomicUsize,
}

impl Default for CountingExec {
    fn default() -> Self {
        Self {
            body_fetches: AtomicUsize::new(0),
        }
    }
}

impl UnitExecutor for CountingExec {
    fn execute_unit(&self, pt: &mut PerThread<'_>, unit: AnalUnit) -> ElabResult<u32> {
        let decl = DeclId(unit.id);
        match unit.kind {
            fcu::AnalUnitKind::FnBody => {
                self.body_fetches.fetch_add(1, Ordering::Relaxed);
                let h = pt.fcu.decls.bodies.get(decl.0);
                if h.is_live() {
                    Ok(h.0)
                } else {
                    Err(ElabError::MissingData(unit))
                }
            }
            fcu::AnalUnitKind::NominalHeader => {
                if pt.fcu.decls.nominals.get(decl.0).is_some() {
                    Ok(decl.0)
                } else {
                    Err(ElabError::MissingData(unit))
                }
            }
            fcu::AnalUnitKind::FnVerify => {
                if let Some(&sum_id) = pt.fcu.decls.verify_summaries.get(decl.0) {
                    Ok(sum_id.0)
                } else {
                    Err(ElabError::MissingData(unit))
                }
            }
            fcu::AnalUnitKind::ConstVal => {
                if pt.fcu.decls.consts.get(decl.0).is_some() {
                    Ok(decl.0)
                } else {
                    Err(ElabError::MissingData(unit))
                }
            }
            _ => Err(ElabError::MissingData(unit)),
        }
    }
}

fn alloc_decl(fcu: &Fcu, name: &str, kind: DeclKind, flags: DeclFlags) -> DeclId {
    fcu.decls.alloc_static_decl(DeclMeta {
        pkg: PackageId(0),
        kind,
        boundary: FcuBoundary::Public,
        file: FileId(0),
        module: ModuleId(0),
        flags,
        hir_item: 0,
        name: fcu.pool.intern_sym(ThreadId::MAIN, name),
        parent: OptDeclId::NONE,
        stable_hash: StableDefHash128::ZERO,
    })
}

#[test]
fn cross_thread_memoized_call_dedup_and_dep_graph_recording() {
    let fcu = Arc::new(Fcu::new(4));
    let services = Arc::new(ComptimeServices::new());
    let exec = Arc::new(CountingExec::default());

    let pure_fn = alloc_decl(
        &fcu,
        "pure_square",
        DeclKind::Function,
        DeclFlags::IS_COMPTIME | DeclFlags::IS_PURE,
    );
    let mut b = BodyIrBuilder::new(
        body_ir::AnalUnitId(0),
        pure_fn,
        FunctionPhase::Comptime,
        SafetyLevel::Safe,
        ContractBoundary::Public,
        SPAN,
    );
    b.header.flags |= BodyFlags::PURE;
    b.header.param_count = 1;
    let x = b.push_local(LocalMeta::new(
        TypeRef::from_closed(TermId::I64),
        OptSymId::NONE,
        LocalFlags::PARAM,
        0,
    ));
    let r1 = b.emit_local(x, TypeRef::from_closed(TermId::I64), SPAN);
    let r2 = b.emit_local(x, TypeRef::from_closed(TermId::I64), SPAN);
    let sq = b.emit_int_binary(
        IntegerOp::Multiply,
        r1,
        r2,
        TypeRef::from_closed(TermId::I64),
        SPAN,
    );
    let body = Arc::new(b.finish(sq));
    let h = fcu.body_store.insert(body);
    fcu.decls.bodies.set(pure_fn.0, h);

    let arg_val = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::ValIntI32(12));
    let expected = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::ValIntI32(144));

    // Caller unit 1 runs on thread 0 -> populates SemanticPool MemoizedCall + DepGraph!
    let caller_decl_1 = alloc_decl(&fcu, "caller_1", DeclKind::Function, DeclFlags::empty());
    let caller_decl_2 = alloc_decl(&fcu, "caller_2", DeclKind::Function, DeclFlags::empty());
    let caller_unit_1 = AnalUnit::fn_body(caller_decl_1);
    let caller_unit_2 = AnalUnit::fn_body(caller_decl_2);

    // Drive caller_unit_1 via PerThread::drive_unit so LocalDepSink flushes into Fcu.deps!
    let exec_for_1 = Arc::clone(&exec);
    let services_for_1 = Arc::clone(&services);
    {
        let mut pt = fcu.per_thread(ThreadId(0));
        let res = pt.drive_unit(caller_unit_1, &|pt: &mut PerThread<'_>, u: AnalUnit| {
            let mut host = FcuComptimeHost::with_services(pt, exec_for_1.as_ref(), &services_for_1);
            let mut staged = StagedSynthDefs::new(u, PackageId(0), FileId(0), ModuleId(0));
            let mut diags = Vec::new();
            let mut vm =
                ComptimeVm::new(&mut host, u, VmBudget::default(), &mut staged, &mut diags);
            let out = vm.call_decl(pure_fn, &[VmVal::term(arg_val)]).unwrap();
            assert_eq!(out, expected);
            Ok(out.0)
        });
        assert_eq!(res.unwrap(), expected.0);
    }
    assert!(fcu.pool.stats().memo_entries >= 1);

    // Now run 3 worker threads concurrently hitting the memoized call!
    std::thread::scope(|s| {
        for tid_raw in 1..4u16 {
            let fcu_c = Arc::clone(&fcu);
            let services_c = Arc::clone(&services);
            let exec_c = Arc::clone(&exec);
            s.spawn(move || {
                let mut pt = fcu_c.per_thread(ThreadId(tid_raw));
                let mut host =
                    FcuComptimeHost::with_services(&mut pt, exec_c.as_ref(), &services_c);
                let mut staged =
                    StagedSynthDefs::new(AnalUnit::NONE, PackageId(0), FileId(0), ModuleId(0));
                let mut diags = Vec::new();
                let mut vm = ComptimeVm::new(
                    &mut host,
                    AnalUnit::NONE,
                    VmBudget::default(),
                    &mut staged,
                    &mut diags,
                );
                let out = vm.call_decl(pure_fn, &[VmVal::term(arg_val)]).unwrap();
                assert_eq!(out, expected);
                // Deterministic fuel is deducted even on memo cache hit!
                assert!(vm.budget.steps_spent > 0);
            });
        }
    });

    // Caller unit 2 hits memo cache on thread 0 AND receives replayed transitive Dependee!
    {
        let mut pt = fcu.per_thread(ThreadId(0));
        let res = pt.drive_unit(caller_unit_2, &|pt: &mut PerThread<'_>, u: AnalUnit| {
            let mut host = FcuComptimeHost::with_services(pt, exec.as_ref(), &services);
            let mut staged = StagedSynthDefs::new(u, PackageId(0), FileId(0), ModuleId(0));
            let mut diags = Vec::new();
            let mut vm =
                ComptimeVm::new(&mut host, u, VmBudget::default(), &mut staged, &mut diags);
            let out = vm.call_decl(pure_fn, &[VmVal::term(arg_val)]).unwrap();
            assert_eq!(out, expected);
            Ok(out.0)
        });
        assert_eq!(res.unwrap(), expected.0);
    }

    // Verify DepGraph recorded `Dependee::SrcBodyHash(pure_fn)` on BOTH caller units!
    let dependers = fcu.deps.dependers_of(Dependee::SrcBodyHash(pure_fn));
    let slot1 = fcu.units.get_or_alloc(caller_unit_1);
    let slot2 = fcu.units.get_or_alloc(caller_unit_2);
    assert!(dependers.contains(&slot1));
    assert!(dependers.contains(&slot2));
    // And the body was only fetched once!
    assert_eq!(exec.body_fetches.load(Ordering::Relaxed), 1);

    // Also verify CustomEqMemoTable reentrancy guard works cleanly.
    let custom_table = CustomEqMemoTable::new();
    let ckey = CustomEqBucketKey {
        func: pure_fn,
        target_tag: 0,
        custom_hash: 0xDEAD_BEEF,
    };
    let _guard = custom_table.try_enter_forming(ckey.clone()).unwrap();
    assert!(custom_table.try_enter_forming(ckey).is_err());
}

#[test]
fn bounded_stack_reflection_records_the_switch_abi_and_omits_unknown_values() {
    use comptime_vm::ComptimeHost;

    let query = |arch: &str| {
        let fcu = Fcu::with_config(fcu::FcuConfig {
            target_arch: arch.into(),
            target_os: "linux".into(),
            target_pointer_bits: 64,
            ..Default::default()
        });
        let decl = alloc_decl(&fcu, "worker", DeclKind::Function, DeclFlags::empty());
        let sid = fcu.summaries.publish(&SummaryInput {
            stack_bound_kind: StackBoundKind::Unbounded,
            ..SummaryInput::default()
        });
        fcu.decls.verify_summaries.publish(decl.0, sid);
        let mut pt = fcu.per_thread(ThreadId::MAIN);
        let exec = CountingExec::default();
        let mut host = FcuComptimeHost::new(&mut pt, &exec);
        let staged = StagedSynthDefs::new(AnalUnit::NONE, PackageId(0), FileId(0), ModuleId(0));
        let mut sensitive = false;
        let worker = fcu
            .pool
            .intern_term(ThreadId::MAIN, &TermKey::ValFunction { decl, args: &[] });
        let value = comptime_vm::reflection::eval_reflect_unary(
            &mut host,
            &staged,
            &mut VmBudget::default(),
            &mut sensitive,
            ReflectUnaryOp::BoundedStackBytes,
            worker,
            TermId::TY_OPT_USIZE,
        )
        .unwrap();
        assert!(sensitive);
        assert!(matches!(
            fcu.pool.view(value),
            TermData::ValOptional { value: None, .. }
        ));
        host.target_tag()
    };
    assert_ne!(query("x86_64"), query("aarch64"));
}

#[test]
fn direct_reflection_layout_type_id_and_bounded_stack_bytes_zero_package() {
    let fcu = Fcu::new(1);
    let exec = CountingExec::default();

    // Register a nominal struct `Point { x: u32, y: u64 }` directly in Fcu (ZERO nir::Package!).
    let point_decl = alloc_decl(&fcu, "Point", DeclKind::Struct, DeclFlags::empty());
    let x_sym = fcu.pool.intern_sym(ThreadId::MAIN, "x");
    let y_sym = fcu.pool.intern_sym(ThreadId::MAIN, "y");
    let fields_slice = encode_synth_fields(
        &fcu.pool,
        ThreadId::MAIN,
        &[
            SynthFieldSpec {
                name: x_sym,
                ty: TermId::U32,
            },
            SynthFieldSpec {
                name: y_sym,
                ty: TermId::U64,
            },
        ],
    );
    fcu.decls.nominals.publish(
        point_decl.0,
        NominalHeaderData {
            kind: DeclKind::Struct,
            packed_mode: 0,
            is_sized: true,
            is_comptime_only: false,
            align_override: 0,
            type_params: ExtraSlice::EMPTY,
            fields: fields_slice,
            variants: ExtraSlice::EMPTY,
            nf_result_ty: OptTermId::NONE,
        },
    );
    let point_ty = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Nominal {
            decl: point_decl,
            args: &[],
        },
    );

    // Register a verified function with BoundedStackBytes = 128 bytes.
    let worker_fn = alloc_decl(&fcu, "worker", DeclKind::Function, DeclFlags::empty());
    let sum_input = SummaryInput {
        stack_bytes: 128,
        stack_bound_kind: StackBoundKind::ExactBounded,
        ..SummaryInput::default()
    };
    let sum_id = fcu.summaries.publish(&sum_input);
    fcu.decls.verify_summaries.publish(worker_fn.0, sum_id);

    // Build a comptime body querying:
    // (size_of(Point), align_of(Point), is_struct(Point), field_types(Point), type_id(Point), bounded_stack(worker))
    let q_decl = alloc_decl(
        &fcu,
        "reflect_all",
        DeclKind::Function,
        DeclFlags::IS_COMPTIME,
    );
    let mut b = BodyIrBuilder::new(
        body_ir::AnalUnitId(0),
        q_decl,
        FunctionPhase::Comptime,
        SafetyLevel::Safe,
        ContractBoundary::Public,
        SPAN,
    );
    let p_ty_e = b.emit_type_value(
        TypeRef::from_closed(point_ty),
        TypeRef::from_closed(TermId::TYPE),
        SPAN,
    );
    let sz = b.emit_type_layout(
        TypeLayoutQuery::SizeOf,
        p_ty_e,
        TypeRef::from_closed(TermId::USIZE),
        SPAN,
    );
    let al = b.emit_type_layout(
        TypeLayoutQuery::AlignOf,
        p_ty_e,
        TypeRef::from_closed(TermId::USIZE),
        SPAN,
    );
    let is_st = b.emit_type_kind(
        TypeKindQuery::NominalStruct,
        p_ty_e,
        TypeRef::from_closed(TermId::BOOL),
        SPAN,
    );
    let ftys = b.emit_reflect_unary(
        ReflectUnaryOp::StructFieldTypes,
        p_ty_e,
        TypeRef::from_closed(TermId::ANY_TYPE),
        SPAN,
    );
    let tid_e = b.emit_reflect_unary(
        ReflectUnaryOp::TypeId,
        p_ty_e,
        TypeRef::from_closed(TermId::U128),
        SPAN,
    );
    let w_fn = b.emit_function(worker_fn, TypeRef::from_closed(TermId::ANY_TYPE), SPAN);
    let stack_b = b.emit_reflect_unary(
        ReflectUnaryOp::BoundedStackBytes,
        w_fn,
        TypeRef::from_closed(TermId::TY_OPT_USIZE),
        SPAN,
    );
    let root = b.emit_tuple(
        &[sz, al, is_st, ftys, tid_e, stack_b],
        TypeRef::from_closed(TermId::ANY_TYPE),
        SPAN,
    );
    let body = Arc::new(b.finish(root));

    let mut pt = fcu.per_thread(ThreadId::MAIN);
    let mut host = FcuComptimeHost::new(&mut pt, &exec);
    let mut staged = StagedSynthDefs::new(AnalUnit::NONE, PackageId(0), FileId(0), ModuleId(0));
    let mut diags = Vec::new();
    let mut vm = ComptimeVm::new(
        &mut host,
        AnalUnit::NONE,
        VmBudget::default(),
        &mut staged,
        &mut diags,
    );
    let res = vm.eval_body(&body, &[]).expect("reflection eval failed");
    assert!(
        vm.is_target_sensitive(),
        "layout/type_id must mark target_sensitive"
    );

    let TermData::ValTuple(items) = fcu.pool.view(res) else {
        panic!("expected 6-tuple");
    };
    assert_eq!(
        items[0],
        fcu.pool
            .intern_term(ThreadId::MAIN, &TermKey::ValIntI32(16))
    ); // size_of({u32, u64}) = 16
    assert_eq!(
        items[1],
        fcu.pool.intern_term(ThreadId::MAIN, &TermKey::ValIntI32(8))
    ); // align_of = 8
    assert_eq!(items[2], TermId::VAL_TRUE);
    assert_eq!(
        items[3],
        fcu.pool.intern_term(
            ThreadId::MAIN,
            &TermKey::ValListConcat {
                ty: TermId::ANY_TYPE,
                parts: &[TermId::U32, TermId::U64],
            }
        )
    );
    // Non-zero u128 TypeId
    match fcu.pool.view(items[4]) {
        TermData::ValInt(big) => assert!(!big.limbs.is_empty()),
        other => panic!("expected u128 TypeId, got {other:?}"),
    }
    // Optional<usize> = Some(128)
    assert_eq!(
        items[5],
        fcu.pool.intern_term(
            ThreadId::MAIN,
            &TermKey::ValOptional {
                ty: TermId::TY_OPT_USIZE,
                value: Some(
                    fcu.pool
                        .intern_term(ThreadId::MAIN, &TermKey::ValIntI32(128))
                ),
            }
        )
    );
}

#[test]
fn transactional_staged_synth_defs_commit_vs_rollback_and_inline_reflection() {
    let fcu = Fcu::new(1);
    let exec = CountingExec::default();
    let owner = AnalUnit::comptime_block(DeclId(7));

    // Build a comptime body that synthesizes `struct Generated { a: u16, b: u16 }`
    // and IMMEDIATELY reflects `size_of(Generated)` == 4 within the same VM run!
    let decl = alloc_decl(
        &fcu,
        "build_and_measure",
        DeclKind::Function,
        DeclFlags::IS_COMPTIME,
    );
    let mut b = BodyIrBuilder::new(
        body_ir::AnalUnitId(0),
        decl,
        FunctionPhase::Comptime,
        SafetyLevel::Safe,
        ContractBoundary::Public,
        SPAN,
    );
    let name_sym = fcu.pool.intern_sym(ThreadId::MAIN, "Generated");
    let a_sym = fcu.pool.intern_sym(ThreadId::MAIN, "a");
    let b_sym = fcu.pool.intern_sym(ThreadId::MAIN, "b");

    let e_name = b.emit_lit_sym(name_sym, TypeRef::from_closed(TermId::SYMBOL), SPAN);
    let e_a = b.emit_lit_sym(a_sym, TypeRef::from_closed(TermId::SYMBOL), SPAN);
    let e_b = b.emit_lit_sym(b_sym, TypeRef::from_closed(TermId::SYMBOL), SPAN);
    let e_u16 = b.emit_type_value(
        TypeRef::from_closed(TermId::U16),
        TypeRef::from_closed(TermId::TYPE),
        SPAN,
    );
    let f1 = b.emit_tuple(&[e_a, e_u16], TypeRef::from_closed(TermId::ANY_TYPE), SPAN);
    let f2 = b.emit_tuple(&[e_b, e_u16], TypeRef::from_closed(TermId::ANY_TYPE), SPAN);
    let fields = b.emit_array(&[f1, f2], TypeRef::from_closed(TermId::ANY_TYPE), SPAN);
    let pkt = b.emit_tuple(
        &[e_name, fields],
        TypeRef::from_closed(TermId::ANY_TYPE),
        SPAN,
    );

    let synth_ty = b.emit_build_nominal(
        BuildNominalKind::Struct,
        pkt,
        TypeRef::from_closed(TermId::TYPE),
        SPAN,
    );
    let sz = b.emit_type_layout(
        TypeLayoutQuery::SizeOf,
        synth_ty,
        TypeRef::from_closed(TermId::USIZE),
        SPAN,
    );
    let body = Arc::new(b.finish(sz));

    let decls_before = fcu.decls.decl_count();

    // 1. Speculative probe + rollback: Fcu must stay 100% clean!
    {
        let mut pt = fcu.per_thread(ThreadId::MAIN);
        let mut host = FcuComptimeHost::new(&mut pt, &exec);
        let mut staged = StagedSynthDefs::new(owner, PackageId(0), FileId(0), ModuleId(0));
        let cp = staged.checkpoint();
        let mut diags = Vec::new();
        let mut vm = ComptimeVm::new(
            &mut host,
            owner,
            VmBudget::default(),
            &mut staged,
            &mut diags,
        );
        let sz_val = vm.eval_body(&body, &[]).expect("build+measure failed");
        assert_eq!(
            sz_val,
            fcu.pool.intern_term(ThreadId::MAIN, &TermKey::ValIntI32(4))
        );
        assert!(
            !vm.is_memoize_allowed(),
            "BuildNominal must disable pure memo"
        );
        drop(vm);
        assert_eq!(staged.total_staged(), 1);

        // Rollback speculative probe!
        staged.rollback(cp);
        assert!(staged.is_empty());
        assert_eq!(
            fcu.decls.decl_count(),
            decls_before,
            "rollback polluted Fcu!"
        );
    }

    // 2. Real run + atomic commit + idempotent re-commit with same SynthDeclKey!
    let commit1 = {
        let mut pt = fcu.per_thread(ThreadId::MAIN);
        let mut host = FcuComptimeHost::new(&mut pt, &exec);
        let mut staged = StagedSynthDefs::new(owner, PackageId(0), FileId(0), ModuleId(0));
        let mut diags = Vec::new();
        let mut vm = ComptimeVm::new(
            &mut host,
            owner,
            VmBudget::default(),
            &mut staged,
            &mut diags,
        );
        let _ = vm.eval_body(&body, &[]).unwrap();
        staged.commit_to_fcu(&fcu, ThreadId::MAIN)
    };
    assert_eq!(commit1.committed.len(), 1);
    let committed_decl = commit1.committed[0].1;
    assert!(fcu.decls.nominals.get(committed_decl.0).is_some());

    // Re-committing same provenance key must be idempotent (exact same DeclId!).
    let commit2 = {
        let mut pt = fcu.per_thread(ThreadId::MAIN);
        let mut host = FcuComptimeHost::new(&mut pt, &exec);
        let mut staged = StagedSynthDefs::new(owner, PackageId(0), FileId(0), ModuleId(0));
        let mut diags = Vec::new();
        let mut vm = ComptimeVm::new(
            &mut host,
            owner,
            VmBudget::default(),
            &mut staged,
            &mut diags,
        );
        let _ = vm.eval_body(&body, &[]).unwrap();
        staged.commit_to_fcu(&fcu, ThreadId::MAIN)
    };
    assert_eq!(commit2.committed[0].1, committed_decl);
}

#[test]
fn nested_builder_fields_commit_their_nominal_identities() {
    let fcu = Fcu::new(1);
    let tid = ThreadId::MAIN;
    let owner = alloc_decl(&fcu, "make", DeclKind::Function, DeclFlags::IS_COMPTIME);
    let mut staged = StagedSynthDefs::new(
        AnalUnit::fn_body(owner),
        PackageId(0),
        FileId(0),
        ModuleId(0),
    );
    let name = |s| fcu.pool.intern_sym(tid, s);
    let ty = |decl| {
        fcu.pool
            .intern_term(tid, &TermKey::Nominal { decl, args: &[] })
    };
    let inner = staged
        .stage_struct(
            &fcu.pool,
            name("Inner"),
            vec![SynthFieldSpec {
                name: name("value"),
                ty: TermId::U8,
            }],
            semantic_pool::PackedMode::None,
            32,
            false,
            2,
        )
        .unwrap();
    let outer = staged
        .stage_newtype(&fcu.pool, name("Outer"), ty(inner), 0, false, 2)
        .unwrap();
    let commit = staged.commit_to_fcu(&fcu, tid);
    let actual = commit.staged_to_committed[&outer];
    let expected = ty(commit.staged_to_committed[&inner]);
    let header = fcu.decls.nominals.get(actual.0).unwrap();
    assert_eq!(header.nf_result_ty.get(), Some(expected));
    assert_eq!(fcu.pool.extra_slice(header.fields)[1], expected.0);
}

#[test]
fn cmtt_quote_validation_and_pure_local_splicing() {
    let fcu = Fcu::new(1);
    let exec = CountingExec::default();
    let port_sym = fcu.pool.intern_sym(ThreadId::MAIN, "x");

    // 1. Valid runtime fragment: `quote(x + 1)` where `x: i64`
    let mut fb = BodyIrBuilder::new(
        body_ir::AnalUnitId(0),
        DeclId(0),
        FunctionPhase::Runtime,
        SafetyLevel::Safe,
        ContractBoundary::Private,
        SPAN,
    );
    let fx = fb.push_local(LocalMeta::new(
        TypeRef::from_closed(TermId::I64),
        port_sym.some(),
        LocalFlags::PARAM,
        0,
    ));
    let rx = fb.emit_local(fx, TypeRef::from_closed(TermId::I64), SPAN);
    let one = fb.emit_lit_i64(1, TypeRef::from_closed(TermId::I64), SPAN);
    let add = fb.emit_int_binary(
        IntegerOp::Add,
        rx,
        one,
        TypeRef::from_closed(TermId::I64),
        SPAN,
    );
    let valid_frag = BodyFragment {
        ir: fb.finish(add),
        context: Box::new([]),
        ports: Box::new([FragmentPortEntry {
            name: port_sym,
            fragment_local: fx,
            default_caller_local: LocalIdx::NONE,
        }]),
        result_ty: TypeRef::from_closed(TermId::I64),
    };

    // Validate runtime interface directly against FcuComptimeHost (ZERO nir::Package!)
    {
        let mut pt = fcu.per_thread(ThreadId::MAIN);
        let mut host = FcuComptimeHost::new(&mut pt, &exec);
        let staged = StagedSynthDefs::new(AnalUnit::NONE, PackageId(0), FileId(0), ModuleId(0));
        validate_runtime_interface(&mut host, &staged, &valid_frag)
            .expect("i64 fragment must pass runtime interface validation");

        // Invalid fragment returning comptime-only `Type` MUST be rejected!
        let bad_frag = BodyFragment {
            ir: valid_frag.ir.clone(),
            context: Box::new([FragmentContextEntry {
                local: fx,
                ty: TypeRef::from_closed(TermId::TYPE),
            }]),
            ports: Box::new([]),
            result_ty: TypeRef::from_closed(TermId::TYPE),
        };
        assert!(matches!(
            validate_runtime_interface(&mut host, &staged, &bad_frag),
            Err(VmError::CmttError(_))
        ));
    }

    // Splice into a target function builder with pure-local `LocalIdx` rebasing!
    let mut target = BodyIrBuilder::new(
        body_ir::AnalUnitId(0),
        DeclId(1),
        FunctionPhase::Comptime,
        SafetyLevel::Safe,
        ContractBoundary::Public,
        SPAN,
    );
    let caller_x = target.push_local(LocalMeta::new(
        TypeRef::from_closed(TermId::I64),
        port_sym.some(),
        LocalFlags::empty(),
        0,
    ));
    let e41 = target.emit_lit_i64(41, TypeRef::from_closed(TermId::I64), SPAN);
    let init_x = target.emit_let(caller_x, e41, TypeRef::from_closed(TermId::UNIT), SPAN);
    let spliced = splice_body_fragment(
        &mut target,
        &valid_frag,
        &[PortBinding {
            port: port_sym,
            local: caller_x,
        }],
        SPAN,
    )
    .expect("splice failed");
    let root = target.emit_block(&[init_x], spliced, TypeRef::from_closed(TermId::I64), SPAN);
    let final_body = Arc::new(target.finish(root));

    let mut pt = fcu.per_thread(ThreadId::MAIN);
    let mut host = FcuComptimeHost::new(&mut pt, &exec);
    let mut staged = StagedSynthDefs::new(AnalUnit::NONE, PackageId(0), FileId(0), ModuleId(0));
    let mut diags = Vec::new();
    let mut vm = ComptimeVm::new(
        &mut host,
        AnalUnit::NONE,
        VmBudget::default(),
        &mut staged,
        &mut diags,
    );
    let out = vm.eval_body(&final_body, &[]).unwrap();
    assert_eq!(
        out,
        fcu.pool
            .intern_term(ThreadId::MAIN, &TermKey::ValIntI32(42))
    );
}

#[test]
fn decide_alloc_err_conditional_error_row_default_vs_custom_allocator() {
    let fcu = Fcu::new(2);
    let services = ComptimeServices::new();
    let exec = CountingExec::default();

    // Canonical global singleton: `std.mem.DefaultAllocator.default` (`GlobalRuntimeId(0)`)
    let default_alloc_origin: GlobalRuntimeId = fcu
        .runtime_origins
        .get_or_intern(GlobalRuntimeOrigin::DefaultAllocator);
    let default_alloc_id = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::RuntimeGlobal(default_alloc_origin),
    );
    // Canonicalized custom local allocator: `Hole(0, Runtime)`
    let custom_alloc_id = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Hole {
            index: 0,
            sort: Sort::Runtime,
        },
    );

    let alloc_err_decl = alloc_decl(&fcu, "AllocErr", DeclKind::Enum, DeclFlags::empty());
    let alloc_err_ty = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Nominal {
            decl: alloc_err_decl,
            args: &[],
        },
    );
    let alloc_err_row = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::ValListConcat {
            ty: TermId::ERROR_ROW_TYPE,
            parts: &[alloc_err_ty],
        },
    );

    // `pure comptime fn DecideAllocErr(allocator_id) -> ErrorRow`:
    //   if Id(allocator) == Id(DefaultAllocator.default) { EMPTY_ROW } else { [AllocErr] }
    let decide_decl = alloc_decl(
        &fcu,
        "std.mem.DecideAllocErr",
        DeclKind::Function,
        DeclFlags::IS_COMPTIME | DeclFlags::IS_PURE,
    );
    let mut b = BodyIrBuilder::new(
        body_ir::AnalUnitId(0),
        decide_decl,
        FunctionPhase::Comptime,
        SafetyLevel::Safe,
        ContractBoundary::Public,
        SPAN,
    );
    b.header.flags |= BodyFlags::PURE;
    b.header.param_count = 1;
    let alloc_param = b.push_local(LocalMeta::new(
        TypeRef::from_closed(TermId::ANY_TYPE),
        OptSymId::NONE,
        LocalFlags::PARAM,
        0,
    ));

    let p = b.emit_local(alloc_param, TypeRef::from_closed(TermId::ANY_TYPE), SPAN);
    let def_val = b.emit_comptime_value(
        TypeRef::from_closed(default_alloc_id),
        TypeRef::from_closed(TermId::ANY_TYPE),
        SPAN,
    );
    let is_def = b.emit_type_equal(p, def_val, TypeRef::from_closed(TermId::BOOL), SPAN);
    let empty_row = b.emit_comptime_value(
        TypeRef::from_closed(TermId::EMPTY_ROW),
        TypeRef::from_closed(TermId::ERROR_ROW_TYPE),
        SPAN,
    );
    let err_row = b.emit_comptime_value(
        TypeRef::from_closed(alloc_err_row),
        TypeRef::from_closed(TermId::ERROR_ROW_TYPE),
        SPAN,
    );
    let root = b.emit_if(
        is_def,
        empty_row,
        err_row,
        TypeRef::from_closed(TermId::ERROR_ROW_TYPE),
        SPAN,
    );
    let body = Arc::new(b.finish(root));
    let handle = fcu.body_store.insert(body);
    fcu.decls.bodies.set(decide_decl.0, handle);

    for tier in [ExecutionTier::Tier0Only, ExecutionTier::Tier1Only] {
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
        .with_tier(tier);

        // Default allocator -> TermId::EMPTY_ROW (zero AllocErr!)
        let r_def = vm
            .call_decl(decide_decl, &[VmVal::term(default_alloc_id)])
            .unwrap();
        assert_eq!(r_def, TermId::EMPTY_ROW);

        // Custom allocator -> [AllocErr]!
        let r_cust = vm
            .call_decl(decide_decl, &[VmVal::term(custom_alloc_id)])
            .unwrap();
        assert_eq!(r_cust, alloc_err_row);
        assert_ne!(r_def, r_cust);
    }

    // Both outcomes are memoized in SemanticPool across calls (zero nir::Package!).
    assert!(fcu.pool.stats().memo_entries >= 2);
}

#[test]
fn staged_build_enum_newtype_and_publish_local_def() {
    let fcu = Fcu::new(1);
    let exec = CountingExec::default();
    let owner = AnalUnit::comptime_block(DeclId(19));

    // Register a template function `const_42() -> i64 { 42 }` to be published via PublishLocalDef.
    let tmpl_decl = alloc_decl(
        &fcu,
        "tmpl_42",
        DeclKind::Function,
        DeclFlags::IS_COMPTIME | DeclFlags::IS_PURE,
    );
    let mut tb = BodyIrBuilder::new(
        body_ir::AnalUnitId(0),
        tmpl_decl,
        FunctionPhase::Comptime,
        SafetyLevel::Safe,
        ContractBoundary::Public,
        SPAN,
    );
    let e42 = tb.emit_lit_i64(42, TypeRef::from_closed(TermId::I64), SPAN);
    let th = fcu.body_store.insert(Arc::new(tb.finish(e42)));
    fcu.decls.bodies.set(tmpl_decl.0, th);

    let driver_decl = alloc_decl(
        &fcu,
        "synth_all_kinds",
        DeclKind::Function,
        DeclFlags::IS_COMPTIME,
    );
    let mut b = BodyIrBuilder::new(
        body_ir::AnalUnitId(0),
        driver_decl,
        FunctionPhase::Comptime,
        SafetyLevel::Safe,
        ContractBoundary::Public,
        SPAN,
    );

    // 1. BuildEnum: enum Color { red, green, blue } + inline VariantCount reflection == 3
    let color_sym = fcu.pool.intern_sym(ThreadId::MAIN, "Color");
    let red_sym = fcu.pool.intern_sym(ThreadId::MAIN, "red");
    let green_sym = fcu.pool.intern_sym(ThreadId::MAIN, "green");
    let blue_sym = fcu.pool.intern_sym(ThreadId::MAIN, "blue");
    let e_color = b.emit_lit_sym(color_sym, TypeRef::from_closed(TermId::SYMBOL), SPAN);
    let empty_f = b.emit_array(&[], TypeRef::from_closed(TermId::ANY_TYPE), SPAN);
    let e_red = b.emit_lit_sym(red_sym, TypeRef::from_closed(TermId::SYMBOL), SPAN);
    let e_green = b.emit_lit_sym(green_sym, TypeRef::from_closed(TermId::SYMBOL), SPAN);
    let e_blue = b.emit_lit_sym(blue_sym, TypeRef::from_closed(TermId::SYMBOL), SPAN);
    let v1 = b.emit_tuple(
        &[e_red, empty_f],
        TypeRef::from_closed(TermId::ANY_TYPE),
        SPAN,
    );
    let v2 = b.emit_tuple(
        &[e_green, empty_f],
        TypeRef::from_closed(TermId::ANY_TYPE),
        SPAN,
    );
    let v3 = b.emit_tuple(
        &[e_blue, empty_f],
        TypeRef::from_closed(TermId::ANY_TYPE),
        SPAN,
    );
    let vars = b.emit_array(&[v1, v2, v3], TypeRef::from_closed(TermId::ANY_TYPE), SPAN);
    let enum_pkt = b.emit_tuple(
        &[e_color, vars],
        TypeRef::from_closed(TermId::ANY_TYPE),
        SPAN,
    );
    let enum_ty = b.emit_build_nominal(
        BuildNominalKind::Enum,
        enum_pkt,
        TypeRef::from_closed(TermId::TYPE),
        SPAN,
    );
    let vpaths = b.emit_enum_structure(
        enum_ty,
        body_ir::EnumStructureQuery::VariantPaths,
        TypeRef::from_closed(TermId::ANY_TYPE),
        SPAN,
    );

    // 2. BuildNewtype: newtype Meter(u64) + inline SizeOf == 8
    let meter_sym = fcu.pool.intern_sym(ThreadId::MAIN, "Meter");
    let e_meter = b.emit_lit_sym(meter_sym, TypeRef::from_closed(TermId::SYMBOL), SPAN);
    let e_u64 = b.emit_type_value(
        TypeRef::from_closed(TermId::U64),
        TypeRef::from_closed(TermId::TYPE),
        SPAN,
    );
    let nt_pkt = b.emit_tuple(
        &[e_meter, e_u64],
        TypeRef::from_closed(TermId::ANY_TYPE),
        SPAN,
    );
    let nt_ty = b.emit_build_nominal(
        BuildNominalKind::Newtype,
        nt_pkt,
        TypeRef::from_closed(TermId::TYPE),
        SPAN,
    );
    let nt_sz = b.emit_type_layout(
        TypeLayoutQuery::SizeOf,
        nt_ty,
        TypeRef::from_closed(TermId::USIZE),
        SPAN,
    );

    // 3. PublishLocalDef: publish tmpl_decl and immediately call the staged local function!
    let pub_fn =
        b.emit_publish_local_def(tmpl_decl, &[], TypeRef::from_closed(TermId::ANY_TYPE), SPAN);
    let called = b.emit_call_simple(pub_fn, &[], TypeRef::from_closed(TermId::I64), SPAN);

    let root = b.emit_tuple(
        &[vpaths, nt_sz, called],
        TypeRef::from_closed(TermId::ANY_TYPE),
        SPAN,
    );
    let body = Arc::new(b.finish(root));

    let mut pt = fcu.per_thread(ThreadId::MAIN);
    let mut host = FcuComptimeHost::new(&mut pt, &exec);
    let mut staged = StagedSynthDefs::new(owner, PackageId(0), FileId(0), ModuleId(0));
    let mut diags = Vec::new();
    let mut vm = ComptimeVm::new(
        &mut host,
        owner,
        VmBudget::default(),
        &mut staged,
        &mut diags,
    );
    let out = vm.eval_body(&body, &[]).expect("synth all kinds failed");
    drop(vm);

    assert_eq!(staged.total_staged(), 3);
    let commit = staged.commit_to_fcu(&fcu, ThreadId::MAIN);
    assert_eq!(commit.committed.len(), 3);

    let red_path = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::ValListConcat {
            ty: TermId::ANY_TYPE,
            parts: &[fcu
                .pool
                .intern_term(ThreadId::MAIN, &TermKey::ValSymbol(red_sym))],
        },
    );
    let green_path = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::ValListConcat {
            ty: TermId::ANY_TYPE,
            parts: &[fcu
                .pool
                .intern_term(ThreadId::MAIN, &TermKey::ValSymbol(green_sym))],
        },
    );
    let blue_path = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::ValListConcat {
            ty: TermId::ANY_TYPE,
            parts: &[fcu
                .pool
                .intern_term(ThreadId::MAIN, &TermKey::ValSymbol(blue_sym))],
        },
    );
    let expected_paths = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::ValListConcat {
            ty: TermId::ANY_TYPE,
            parts: &[red_path, green_path, blue_path],
        },
    );
    let expected = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::ValTuple(&[
            expected_paths,
            fcu.pool.intern_term(ThreadId::MAIN, &TermKey::ValIntI32(8)),
            fcu.pool
                .intern_term(ThreadId::MAIN, &TermKey::ValIntI32(42)),
        ]),
    );
    assert_eq!(out, expected);
}
