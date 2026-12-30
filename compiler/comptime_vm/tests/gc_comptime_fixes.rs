//! Regression tests for Grand Challenge Comptime VM / CMTT fixes:
//! 1. issue 0438: mark-and-sweep GC reclaims dead intermediate lists & strings while
//!    keeping retained snapshots intact under tight `max_arena_bytes`.
//! 2. issue 0439: default trait methods calling sibling trait methods on narrow
//!    scalars (`u32`, `u8`, `i32`, `f32`) resolve concrete impls via `infer_vm_val_type` &
//!    `trait_self_stack`.
//! 3. issue 0440: positional `T: Type` parameters constrained by
//!    `requires T :- Trait<X>` dispatch both qualified `TraitMethod` and `NamedField` (`T.accepts`)
//!    to the matching `comptime impl` with the full interface arguments.
//! 4. issue 0437: `materialize_captured_comptime_locals` aligns mirrored fragment
//!    locals accurately even when `enclosing_body.locals` contains skipped unreachable synthetic
//!    loop temporaries.

use std::sync::Arc;

use body_ir::{
    AnalUnitId, BodyFragment, BodyIr, BodyIrBuilder, ContractBoundary, FragmentCaptureEntry,
    FragmentContextEntry, FragmentPortEntry, FunctionPhase, IntegerOp, LocalFlags, LocalIdx,
    LocalMeta, RawOp, SafetyLevel, SourceRange, TypeRef,
};
use comptime_vm::{
    ComptimeArena, ComptimeVal, ComptimeVm, ExecutionTier, FcuComptimeHost, StagedSynthDefs,
    VmBudget,
};
use fcu::{
    AnalUnit, ContractBoundary as FcuBoundary, DeclAttrBits, DeclFlags, DeclKind, DeclMeta,
    DeclSigData, ElabResult, ExtraSlice, Fcu, FileId, ImplHeaderData, ImplPhase, ModuleId,
    PackageId, PerThread, Sort, StableDefHash128, ThreadId, TraitHeaderData, UnitExecutor,
};
use semantic_pool::{DeclId, OptDeclId, OptSymId, ParamSpec, TermData, TermId, TermKey};

const SPAN: SourceRange = SourceRange { start: 0, end: 1 };

struct DummyExec;

impl UnitExecutor for DummyExec {
    fn execute_unit(&self, _pt: &mut PerThread<'_>, _unit: AnalUnit) -> ElabResult<u32> {
        Ok(0)
    }
}

fn alloc_decl(
    fcu: &Fcu,
    kind: DeclKind,
    flags: DeclFlags,
    name: &str,
    parent: OptDeclId,
) -> DeclId {
    fcu.decls.alloc_static_decl(DeclMeta {
        pkg: PackageId(0),
        kind,
        boundary: FcuBoundary::Public,
        file: FileId(0),
        module: ModuleId(0),
        flags,
        hir_item: 0,
        name: fcu.pool.intern_sym(ThreadId::MAIN, name),
        parent,
        stable_hash: StableDefHash128::ZERO,
    })
}

fn publish_body(fcu: &Fcu, decl: DeclId, body: BodyIr) {
    let handle = fcu.body_store.insert(Arc::new(body));
    fcu.decls.bodies.set(decl.0, handle);
}

#[test]
fn gc_list_budget_reclaims_dead_lists_and_preserves_snapshots() {
    let fcu = Fcu::new(1);
    let tid = ThreadId::MAIN;

    // 1. Direct arena mark-and-sweep unit test with strings + lists + free-list reuse.
    let mut arena = ComptimeArena::new(4096);
    let snap_elem = arena.from_i64(77).unwrap();
    let snap = arena.alloc_list(TermId::ANY_TYPE, vec![snap_elem]).unwrap();
    let keep_str = arena.alloc_str("retained_snapshot").unwrap();
    let mut cur = snap;
    for step in 0..80i64 {
        let mut elems = Vec::with_capacity(16);
        for k in 0..16i64 {
            elems.push(arena.from_i64(step * 16 + k).unwrap());
        }
        let _dead_str = match arena.alloc_str("ephemeral_garbage_string_payload_for_compaction") {
            Ok(s) => s,
            Err(_) => {
                let reclaimed = arena.collect_garbage(&[snap, keep_str, cur]);
                assert!(reclaimed > 0);
                arena
                    .alloc_str("ephemeral_garbage_string_payload_for_compaction")
                    .unwrap()
            }
        };
        cur = match arena.alloc_list(TermId::ANY_TYPE, elems.clone()) {
            Ok(l) => l,
            Err(_) => {
                let reclaimed = arena.collect_garbage(&[snap, keep_str, cur]);
                assert!(reclaimed > 0);
                arena.alloc_list(TermId::ANY_TYPE, elems).unwrap()
            }
        };
    }
    let _ = arena.collect_garbage(&[snap, keep_str, cur]);
    assert!(arena.live_bytes() < 512, "live={}", arena.live_bytes());
    assert_eq!(
        arena.read_str(&fcu.pool, keep_str),
        Some("retained_snapshot")
    );
    let frozen_snap = arena
        .freeze_val_to_term(&fcu.pool, tid, snap, false)
        .unwrap();
    match fcu.pool.view(frozen_snap) {
        TermData::ValListConcat { parts, .. } => {
            assert_eq!(parts.len(), 1);
            assert_eq!(
                arena.read_i128(&fcu.pool, ComptimeVal::term(parts[0])),
                Some(77)
            );
        }
        other => panic!("expected ValListConcat, got {other:?}"),
    }

    // 2. End-to-end Tier-1 VM loop with `ListConcat` under a tight 8 KiB budget (total alloc >> 8 KiB).
    let fn_decl = alloc_decl(
        &fcu,
        DeclKind::Function,
        DeclFlags::IS_COMPTIME,
        "list_gc_loop",
        OptDeclId::NONE,
    );
    let mut b = BodyIrBuilder::new(
        AnalUnitId(1),
        fn_decl,
        FunctionPhase::Comptime,
        SafetyLevel::Safe,
        ContractBoundary::Public,
        SPAN,
    );
    b.header.flags |= body_ir::BodyFlags::HAS_LOOPS;
    let i_ty = TypeRef::from_closed(TermId::I64);
    let b_ty = TypeRef::from_closed(TermId::BOOL);
    let u_ty = TypeRef::from_closed(TermId::VOID);
    let l_ty = TypeRef::from_closed(TermId::ANY_TYPE);

    let cnt = b.push_local(LocalMeta::new(i_ty, OptSymId::NONE, LocalFlags::MUTABLE, 0));
    let lst = b.push_local(LocalMeta::new(l_ty, OptSymId::NONE, LocalFlags::MUTABLE, 0));
    let saved = b.push_local(LocalMeta::new(l_ty, OptSymId::NONE, LocalFlags::empty(), 0));

    let zero = b.emit_lit_i64(0, i_ty, SPAN);
    let one = b.emit_lit_i64(1, i_ty, SPAN);
    let limit = b.emit_lit_i64(200, i_ty, SPAN);
    let seed = b.emit_lit_i64(42, i_ty, SPAN);
    let init_list = b.emit_array(&[seed], l_ty, SPAN);
    let s1 = b.emit_let(cnt, zero, u_ty, SPAN);
    let s2 = b.emit_let(lst, init_list, u_ty, SPAN);
    let read_init = b.emit_local(lst, l_ty, SPAN);
    let s3 = b.emit_let(saved, read_init, u_ty, SPAN);

    let r_cnt = b.emit_local(cnt, i_ty, SPAN);
    let cond = b.emit_binary(RawOp::INT_LT, r_cnt, limit, b_ty, SPAN);
    let brk = b.emit_break(LocalIdx(0), u_ty, SPAN);
    let single = b.emit_array(&[r_cnt], l_ty, SPAN);
    let c2 = b.emit_binary(RawOp::LIST_CONCAT, single, single, l_ty, SPAN);
    let c4 = b.emit_binary(RawOp::LIST_CONCAT, c2, c2, l_ty, SPAN);
    let c8 = b.emit_binary(RawOp::LIST_CONCAT, c4, c4, l_ty, SPAN);
    let c16 = b.emit_binary(RawOp::LIST_CONCAT, c8, c8, l_ty, SPAN);
    let st_l = b.emit_assign(lst, &[], c16, u_ty, SPAN);
    let inc = b.emit_int_binary(IntegerOp::Add, r_cnt, one, i_ty, SPAN);
    let st_c = b.emit_assign(cnt, &[], inc, u_ty, SPAN);
    let step_blk = b.emit_block(&[st_l, st_c], zero, i_ty, SPAN);
    let br = b.emit_if(cond, step_blk, brk, u_ty, SPAN);
    let lp = b.emit_loop(LocalIdx(0), br, u_ty, SPAN);

    let r_saved = b.emit_local(saved, l_ty, SPAN);
    let r_lst = b.emit_local(lst, l_ty, SPAN);
    let fifteen = b.emit_lit_i64(15, i_ty, SPAN);
    let snap0 = b.emit_binary(RawOp::TYPE_LIST_INDEX, r_saved, zero, i_ty, SPAN);
    let last15 = b.emit_binary(RawOp::TYPE_LIST_INDEX, r_lst, fifteen, i_ty, SPAN);
    let sum = b.emit_int_binary(IntegerOp::Add, snap0, last15, i_ty, SPAN);
    let root = b.emit_block(&[s1, s2, s3, lp], sum, i_ty, SPAN);
    let body = Arc::new(b.finish(root));

    let exec = DummyExec;
    let mut pt = fcu.per_thread(tid);
    let mut host = FcuComptimeHost::new(&mut pt, &exec);
    let mut staged = StagedSynthDefs::new(
        AnalUnit::fn_body(fn_decl),
        PackageId(0),
        FileId(0),
        ModuleId(0),
    );
    let mut diags = Vec::new();
    let budget = VmBudget::default().with_arena_bytes(8192);
    let mut vm = ComptimeVm::new(
        &mut host,
        AnalUnit::fn_body(fn_decl),
        budget,
        &mut staged,
        &mut diags,
    );
    vm.tier = ExecutionTier::Tier1Only;
    let result = vm
        .eval_body(&body, &[])
        .expect("GC should keep live bytes under 8 KiB");
    assert_eq!(
        vm.arena.read_i128(&fcu.pool, ComptimeVal::term(result)),
        Some(42 + 199)
    );
}

#[test]
fn gc_fm_comptime_ord_default_trait_method_dispatches_on_narrow_u32() {
    let fcu = Fcu::new(1);
    let tid = ThreadId::MAIN;

    let trait_decl = alloc_decl(
        &fcu,
        DeclKind::Trait,
        DeclFlags::IS_COMPTIME,
        "ComptimeOrd",
        OptDeclId::NONE,
    );
    let cmp_trait_member = alloc_decl(
        &fcu,
        DeclKind::Method,
        DeclFlags::IS_COMPTIME,
        "cmp",
        OptDeclId::some(trait_decl),
    );
    let lt_trait_member = alloc_decl(
        &fcu,
        DeclKind::Method,
        DeclFlags::IS_COMPTIME,
        "lt",
        OptDeclId::some(trait_decl),
    );
    let impl_decl = alloc_decl(
        &fcu,
        DeclKind::Impl,
        DeclFlags::IS_COMPTIME,
        "impl_ord_u32",
        OptDeclId::NONE,
    );
    let u32_cmp_decl = alloc_decl(
        &fcu,
        DeclKind::Method,
        DeclFlags::IS_COMPTIME,
        "cmp",
        OptDeclId::some(impl_decl),
    );

    let self_rigid = fcu.pool.intern_term(
        tid,
        &TermKey::Rigid {
            decl: trait_decl,
            sort: Sort::Type,
        },
    );
    let members_slice = fcu
        .pool
        .alloc_extra(tid, &[cmp_trait_member.0, lt_trait_member.0]);
    fcu.decls.traits.publish(
        trait_decl.0,
        TraitHeaderData {
            self_param: self_rigid,
            type_params: ExtraSlice::EMPTY,
            super_capabilities: ExtraSlice::EMPTY,
            members: members_slice,
            member_phases: ExtraSlice::EMPTY,
        },
    );
    let impl_methods = fcu.pool.alloc_extra(tid, &[u32_cmp_decl.0]);
    fcu.decls.impls.publish(
        impl_decl.0,
        ImplHeaderData {
            trait_decl,
            subject: TermId::U32,
            type_params: ExtraSlice::EMPTY,
            clauses: ExtraSlice::EMPTY,
            methods: impl_methods,
            assoc_recipes: ExtraSlice::EMPTY,
            named_impl: OptSymId::NONE,
            phase: ImplPhase::Comptime,
        },
    );
    let head = comptime_vm::type_head_key_for_term(&fcu.pool, TermId::U32);
    fcu.impl_index
        .publish_bucket(trait_decl, head, vec![impl_decl]);

    // `u32.cmp(self, other) -> bool`: returns `self < other`.
    {
        let mut b = BodyIrBuilder::new(
            AnalUnitId(2),
            u32_cmp_decl,
            FunctionPhase::Comptime,
            SafetyLevel::Safe,
            ContractBoundary::Public,
            SPAN,
        );
        let u32_tr = TypeRef::from_closed(TermId::U32);
        let bool_tr = TypeRef::from_closed(TermId::BOOL);
        let p0 = b.push_param(u32_tr, OptSymId::NONE, false);
        let p1 = b.push_param(u32_tr, OptSymId::NONE, false);
        let l0 = b.emit_local(p0, u32_tr, SPAN);
        let l1 = b.emit_local(p1, u32_tr, SPAN);
        let res = b.emit_binary(RawOp::INT_LT, l0, l1, bool_tr, SPAN);
        publish_body(&fcu, u32_cmp_decl, b.finish(res));
    }

    // Default `ComptimeOrd.lt(self, other)` calls `Self.as(ComptimeOrd).cmp(self, other)` with `subject = Rigid(trait_decl)`.
    {
        let mut b = BodyIrBuilder::new(
            AnalUnitId(3),
            lt_trait_member,
            FunctionPhase::Comptime,
            SafetyLevel::Safe,
            ContractBoundary::Public,
            SPAN,
        );
        let self_tr = TypeRef::from_closed(self_rigid);
        let bool_tr = TypeRef::from_closed(TermId::BOOL);
        let p0 = b.push_param(self_tr, OptSymId::NONE, false);
        let p1 = b.push_param(self_tr, OptSymId::NONE, false);
        let l0 = b.emit_local(p0, self_tr, SPAN);
        let l1 = b.emit_local(p1, self_tr, SPAN);
        let callee = b.emit_trait_method(
            trait_decl,
            cmp_trait_member,
            ExtraSlice::EMPTY,
            ExtraSlice::EMPTY,
            self_tr,
            TypeRef::from_closed(TermId::ANY_TYPE),
            SPAN,
        );
        let call = b.emit_call_simple(callee, &[l0, l1], bool_tr, SPAN);
        publish_body(&fcu, lt_trait_member, b.finish(call));
    }

    // Caller passes narrow `ComptimeVal::from_u32(1)` and `ComptimeVal::from_u32(2)` to `ComptimeOrd.lt`.
    let caller_decl = alloc_decl(
        &fcu,
        DeclKind::Function,
        DeclFlags::IS_COMPTIME,
        "caller",
        OptDeclId::NONE,
    );
    let mut cb = BodyIrBuilder::new(
        AnalUnitId(4),
        caller_decl,
        FunctionPhase::Comptime,
        SafetyLevel::Safe,
        ContractBoundary::Public,
        SPAN,
    );
    let u32_tr = TypeRef::from_closed(TermId::U32);
    let bool_tr = TypeRef::from_closed(TermId::BOOL);
    let a = cb.emit_lit_u64(1, u32_tr, SPAN);
    let b_val = cb.emit_lit_u64(2, u32_tr, SPAN);
    let lt_callee = cb.emit_trait_method(
        trait_decl,
        lt_trait_member,
        ExtraSlice::EMPTY,
        ExtraSlice::EMPTY,
        u32_tr,
        TypeRef::from_closed(TermId::ANY_TYPE),
        SPAN,
    );
    let call = cb.emit_call_simple(lt_callee, &[a, b_val], bool_tr, SPAN);
    let caller_body = Arc::new(cb.finish(call));

    for tier in [ExecutionTier::Tier0Only, ExecutionTier::Tier1Only] {
        let exec = DummyExec;
        let mut pt = fcu.per_thread(tid);
        let mut host = FcuComptimeHost::new(&mut pt, &exec);
        let mut staged = StagedSynthDefs::new(
            AnalUnit::fn_body(caller_decl),
            PackageId(0),
            FileId(0),
            ModuleId(0),
        );
        let mut diags = Vec::new();
        let mut vm = ComptimeVm::new(
            &mut host,
            AnalUnit::fn_body(caller_decl),
            VmBudget::default(),
            &mut staged,
            &mut diags,
        );
        vm.tier = tier;
        let out = vm
            .eval_body(&caller_body, &[])
            .expect("narrow u32 default trait dispatch should succeed");
        assert_eq!(out, TermId::VAL_TRUE);
    }
}

#[test]
fn gc_matroid_comptime_positional_type_param_qualified_and_named_field_dispatch() {
    let fcu = Fcu::new(1);
    let tid = ThreadId::MAIN;

    let trait_decl = alloc_decl(
        &fcu,
        DeclKind::Trait,
        DeclFlags::IS_COMPTIME,
        "Choice",
        OptDeclId::NONE,
    );
    let accepts_member = alloc_decl(
        &fcu,
        DeclKind::Method,
        DeclFlags::IS_COMPTIME,
        "accepts",
        OptDeclId::some(trait_decl),
    );
    let positive_decl = alloc_decl(
        &fcu,
        DeclKind::Struct,
        DeclFlags::empty(),
        "Positive",
        OptDeclId::NONE,
    );
    let positive_ty = fcu.pool.intern_term(
        tid,
        &TermKey::Nominal {
            decl: positive_decl,
            args: &[],
        },
    );
    let other_impl = alloc_decl(
        &fcu,
        DeclKind::Impl,
        DeclFlags::IS_COMPTIME,
        "other_choice",
        OptDeclId::NONE,
    );
    let ct_impl = alloc_decl(
        &fcu,
        DeclKind::Impl,
        DeclFlags::IS_COMPTIME,
        "ct_choice",
        OptDeclId::NONE,
    );
    let ct_accepts = alloc_decl(
        &fcu,
        DeclKind::Method,
        DeclFlags::IS_COMPTIME,
        "accepts",
        OptDeclId::some(ct_impl),
    );

    let self_rigid = fcu.pool.intern_term(
        tid,
        &TermKey::Rigid {
            decl: trait_decl,
            sort: Sort::Type,
        },
    );
    let tr_members = fcu.pool.alloc_extra(tid, &[accepts_member.0]);
    fcu.decls.traits.publish(
        trait_decl.0,
        TraitHeaderData {
            self_param: self_rigid,
            type_params: fcu.pool.alloc_extra(
                tid,
                &[
                    Sort::Type.as_u32(),
                    TermId::TYPE.0,
                    TermId::ANY_TYPE.0,
                    OptSymId::NONE.0,
                ],
            ),
            super_capabilities: ExtraSlice::EMPTY,
            members: tr_members,
            member_phases: ExtraSlice::EMPTY,
        },
    );
    // Put a distinct Choice<u32> before Choice<u8> in the same bucket.
    fcu.decls.impls.publish(
        other_impl.0,
        ImplHeaderData {
            trait_decl,
            subject: positive_ty,
            type_params: ExtraSlice::EMPTY,
            clauses: fcu.pool.alloc_extra(tid, &[1, TermId::U32.0]),
            methods: ExtraSlice::EMPTY,
            assoc_recipes: ExtraSlice::EMPTY,
            named_impl: OptSymId::NONE,
            phase: ImplPhase::Comptime,
        },
    );
    let ct_methods = fcu.pool.alloc_extra(tid, &[ct_accepts.0]);
    fcu.decls.impls.publish(
        ct_impl.0,
        ImplHeaderData {
            trait_decl,
            subject: positive_ty,
            type_params: ExtraSlice::EMPTY,
            clauses: fcu.pool.alloc_extra(tid, &[1, TermId::U8.0]),
            methods: ct_methods,
            assoc_recipes: ExtraSlice::EMPTY,
            named_impl: OptSymId::NONE,
            phase: ImplPhase::Comptime,
        },
    );
    let head = comptime_vm::type_head_key_for_term(&fcu.pool, positive_ty);
    fcu.impl_index
        .publish_bucket(trait_decl, head, vec![other_impl, ct_impl]);

    // `comptime impl Choice<u8> for Positive { pure comptime fn accepts(x: u8) -> bool = x > 0u8; }`
    {
        let mut b = BodyIrBuilder::new(
            AnalUnitId(10),
            ct_accepts,
            FunctionPhase::Comptime,
            SafetyLevel::Safe,
            ContractBoundary::Public,
            SPAN,
        );
        let u8_tr = TypeRef::from_closed(TermId::U8);
        let bool_tr = TypeRef::from_closed(TermId::BOOL);
        let px = b.push_param(u8_tr, OptSymId::NONE, false);
        let lx = b.emit_local(px, u8_tr, SPAN);
        let zero = b.emit_lit_u64(0, u8_tr, SPAN);
        let gt = b.emit_binary(RawOp::INT_GT, lx, zero, bool_tr, SPAN);
        publish_body(&fcu, ct_accepts, b.finish(gt));
    }

    // Build `evaluate(T: Type, x: X) where X, requires T :- Choice<X>` for both qualified & method forms.
    for use_named_field in [false, true] {
        let eval_decl = alloc_decl(
            &fcu,
            DeclKind::Function,
            DeclFlags::IS_COMPTIME,
            if use_named_field {
                "eval_method"
            } else {
                "eval_qualified"
            },
            OptDeclId::NONE,
        );
        let bound_x = fcu.pool.intern_term(
            tid,
            &TermKey::Bound {
                depth: 0,
                index: 0,
                sort: Sort::Type,
            },
        );
        let bound_t = fcu.pool.intern_term(
            tid,
            &TermKey::Bound {
                depth: 0,
                index: 1,
                sort: Sort::Type,
            },
        );
        let fn_inner = fcu.pool.intern_term(
            tid,
            &TermKey::Function {
                params: &[
                    ParamSpec {
                        ty: TermId::TYPE,
                        sort: Sort::Type,
                    },
                    ParamSpec {
                        ty: bound_x,
                        sort: Sort::Runtime,
                    },
                ],
                result: TermId::BOOL,
            },
        );
        let fn_sig_term = fcu
            .pool
            .intern_term(tid, &TermKey::ComptimeFunction(fn_inner));
        // 1 clause type param `X` (4 words), capability `TRAIT_BOUND(2, Bound(0,1), Choice, 1, Bound(0,0))`.
        let tp_slice = fcu.pool.alloc_extra(
            tid,
            &[
                Sort::Type.as_u32(),
                TermId::TYPE.0,
                TermId::ANY_TYPE.0,
                OptSymId::NONE.0,
            ],
        );
        let cap_slice = fcu
            .pool
            .alloc_extra(tid, &[2, bound_t.0, trait_decl.0, 1, bound_x.0]);
        fcu.decls.sigs.publish(
            eval_decl.0,
            DeclSigData {
                sig: fn_sig_term,
                type_params: tp_slice,
                normal_params: ExtraSlice::EMPTY,
                param_domains: ExtraSlice::EMPTY,
                capabilities: cap_slice,
                requirements: ExtraSlice::EMPTY,
                result_guarantees: ExtraSlice::EMPTY,
                defaults: ExtraSlice::EMPTY,
                lexical_plan_id: 0,
                safety_level: fcu::SafetyLevel::Safe,
                attrs: DeclAttrBits::PURE_COMPTIME,
            },
        );

        let mut eb = BodyIrBuilder::new(
            AnalUnitId(11),
            eval_decl,
            FunctionPhase::Comptime,
            SafetyLevel::Safe,
            ContractBoundary::Public,
            SPAN,
        );
        let p_t = eb.push_param(TypeRef::from_closed(TermId::TYPE), OptSymId::NONE, false);
        let p_x = eb.push_param(TypeRef::from_closed(TermId::U8), OptSymId::NONE, false);
        let l_x = eb.emit_local(p_x, TypeRef::from_closed(TermId::U8), SPAN);
        let callee = if use_named_field {
            let l_t = eb.emit_local(p_t, TypeRef::from_closed(TermId::TYPE), SPAN);
            let sym = fcu.pool.intern_sym(tid, "accepts");
            eb.emit_named_field(l_t, sym, TypeRef::from_closed(TermId::ANY_TYPE), SPAN)
        } else {
            eb.emit_trait_method(
                trait_decl,
                accepts_member,
                fcu.pool.alloc_term_slice(tid, &[bound_x]),
                ExtraSlice::EMPTY,
                TypeRef::from_closed(TermId::TYPE),
                TypeRef::from_closed(TermId::ANY_TYPE),
                SPAN,
            )
        };
        let call = eb.emit_call_simple(callee, &[l_x], TypeRef::from_closed(TermId::BOOL), SPAN);
        let eval_body = Arc::new(eb.finish(call));

        for tier in [ExecutionTier::Tier0Only, ExecutionTier::Tier1Only] {
            let exec = DummyExec;
            let mut pt = fcu.per_thread(tid);
            let mut host = FcuComptimeHost::new(&mut pt, &exec);
            let mut staged = StagedSynthDefs::new(
                AnalUnit::fn_body(eval_decl),
                PackageId(0),
                FileId(0),
                ModuleId(0),
            );
            let mut diags = Vec::new();
            let mut vm = ComptimeVm::new(
                &mut host,
                AnalUnit::fn_body(eval_decl),
                VmBudget::default(),
                &mut staged,
                &mut diags,
            );
            vm.tier = tier;
            vm.push_call_type_args(eval_decl, smallvec::smallvec![TermId::U8]);
            let out = vm
                .eval_body(
                    &eval_body,
                    &[ComptimeVal::term(positive_ty), ComptimeVal::from_u8(1)],
                )
                .expect("positional Type param trait dispatch should succeed");
            vm.pop_call_type_args();
            assert_eq!(out, TermId::VAL_TRUE);
        }
    }
}

#[test]
fn gc_cmtt_branch_materializes_captured_local_past_skipped_synthetic_temps() {
    let fcu = Fcu::new(1);
    let tid = ThreadId::MAIN;
    let fn_decl = alloc_decl(
        &fcu,
        DeclKind::Function,
        DeclFlags::IS_COMPTIME,
        "make_branch",
        OptDeclId::NONE,
    );
    let frame_sym = fcu.pool.intern_sym(tid, "frame");
    let tag_sym = fcu.pool.intern_sym(tid, "tag");
    let usize_tr = TypeRef::from_closed(TermId::USIZE);
    let bool_tr = TypeRef::from_closed(TermId::BOOL);
    let void_tr = TypeRef::from_closed(TermId::VOID);

    // Build quoted fragment whose locals mirror ONLY reachable outer locals (`frame` port 0,
    // followed by `tag` at local 1) — skipping two unnamed synthetic loop temporaries in outer!
    let mut fb = BodyIrBuilder::new(
        AnalUnitId(20),
        fn_decl,
        FunctionPhase::Runtime,
        SafetyLevel::Safe,
        ContractBoundary::Private,
        SPAN,
    );
    let frag_frame = fb.push_param(usize_tr, OptSymId::some(frame_sym), false);
    let frag_tag = fb.push_local(LocalMeta::new(
        usize_tr,
        OptSymId::some(tag_sym),
        LocalFlags::empty(),
        0,
    ));
    let l_frame = fb.emit_local(frag_frame, usize_tr, SPAN);
    let l_tag = fb.emit_local(frag_tag, usize_tr, SPAN);
    let eq_e = fb.emit_binary(RawOp::INT_EQ, l_frame, l_tag, bool_tr, SPAN);
    let frag = BodyFragment {
        result_ty: bool_tr,
        context: vec![FragmentContextEntry {
            local: frag_frame,
            ty: usize_tr,
        }]
        .into_boxed_slice(),
        ports: vec![FragmentPortEntry {
            name: frame_sym,
            fragment_local: frag_frame,
            default_caller_local: LocalIdx::NONE,
        }]
        .into_boxed_slice(),
        capture_outer_locals: vec![FragmentCaptureEntry {
            fragment_local: frag_tag,
            outer_local: LocalIdx(2),
        }]
        .into_boxed_slice(),
        ir: fb.finish(eq_e),
    };

    // Enclosing body has 2 unnamed synthetic temporaries BEFORE `tag` (local 2)!
    let mut eb = BodyIrBuilder::new(
        AnalUnitId(21),
        fn_decl,
        FunctionPhase::Comptime,
        SafetyLevel::Safe,
        ContractBoundary::Public,
        SPAN,
    );
    let _synth0 = eb.push_local(LocalMeta::new(
        usize_tr,
        OptSymId::NONE,
        LocalFlags::empty(),
        0,
    ));
    let _synth1 = eb.push_local(LocalMeta::new(
        usize_tr,
        OptSymId::NONE,
        LocalFlags::empty(),
        0,
    ));
    let outer_tag = eb.push_local(LocalMeta::new(
        usize_tr,
        OptSymId::some(tag_sym),
        LocalFlags::empty(),
        0,
    ));
    let frag_idx = eb.push_quote_fragment(frag);
    let seven = eb.emit_lit_u64(7, usize_tr, SPAN);
    let init_tag = eb.emit_let(outer_tag, seven, void_tr, SPAN);
    let code_ty = fcu.pool.intern_term(
        tid,
        &TermKey::CodeExpr {
            context: &[(frame_sym, TermId::USIZE)],
            result: TermId::BOOL,
        },
    );
    let q_e = eb.emit_quote_expr(frag_idx, &[], TypeRef::from_closed(code_ty), SPAN);
    let root = eb.emit_block(&[init_tag], q_e, TypeRef::from_closed(code_ty), SPAN);
    let body = Arc::new(eb.finish(root));

    for tier in [ExecutionTier::Tier0Only, ExecutionTier::Tier1Only] {
        let exec = DummyExec;
        let mut pt = fcu.per_thread(tid);
        let mut host = FcuComptimeHost::new(&mut pt, &exec);
        let mut staged = StagedSynthDefs::new(
            AnalUnit::fn_body(fn_decl),
            PackageId(0),
            FileId(0),
            ModuleId(0),
        );
        let mut diags = Vec::new();
        let mut vm = ComptimeVm::new(
            &mut host,
            AnalUnit::fn_body(fn_decl),
            VmBudget::default(),
            &mut staged,
            &mut diags,
        );
        vm.tier = tier;
        let code_val = vm
            .eval_body_val(&body, &[])
            .expect("quote eval should succeed");
        let handle = code_val.as_code().expect("expected Code handle");
        let mat_frag = vm.code_store.get_expr(handle).expect("valid code handle");
        // Verify `tag` was baked as a literal constant (no dangling `Local(frag_tag)` reference!).
        let has_dangling_tag = (0..mat_frag.ir.ops.len()).any(|raw| {
            matches!(
                mat_frag.ir.expr_view(body_ir::ExprId(raw as u32)),
                body_ir::ExprView::Local(loc)
                    if mat_frag.ir.locals.get(loc.index()).and_then(|m| m.name.get()) == Some(tag_sym)
            )
        });
        assert!(
            !has_dangling_tag,
            "captured local `tag` must be materialized past skipped synthetic temps"
        );
    }
}

#[test]
fn gc_cmtt_explicit_capture_disambiguates_shadowed_duplicate_locals() {
    let fcu = Fcu::new(1);
    let tid = ThreadId::MAIN;
    let fn_decl = alloc_decl(
        &fcu,
        DeclKind::Function,
        DeclFlags::IS_COMPTIME,
        "make_shadowed_branch",
        OptDeclId::NONE,
    );
    let frame_sym = fcu.pool.intern_sym(tid, "frame");
    let tag_sym = fcu.pool.intern_sym(tid, "tag");
    let usize_tr = TypeRef::from_closed(TermId::USIZE);
    let bool_tr = TypeRef::from_closed(TermId::BOOL);
    let void_tr = TypeRef::from_closed(TermId::VOID);

    // Enclosing body has THREE live, initialized outer locals with the EXACT SAME `(name, ty)`
    // (`tag: usize` at slots 1, 2, 3 holding 111, 222, 333) plus a boolean condition param at slot 0.
    // Branch `cond == true` quotes slot 1 (111); branch `cond == false` quotes slot 2 (222) —
    // even though slot 3 (333) is also initialized and has identical `(name, ty)`.
    // Any `(name, ty)` subsequence heuristic would be ambiguous; explicit `capture_outer_locals`
    // resolves each branch to its exact outer slot!
    let make_frag = |outer_slot: u32| -> BodyFragment {
        let mut fb = BodyIrBuilder::new(
            AnalUnitId(30 + outer_slot as u64),
            fn_decl,
            FunctionPhase::Runtime,
            SafetyLevel::Safe,
            ContractBoundary::Private,
            SPAN,
        );
        let frag_frame = fb.push_param(usize_tr, OptSymId::some(frame_sym), false);
        let frag_tag = fb.push_local(LocalMeta::new(
            usize_tr,
            OptSymId::some(tag_sym),
            LocalFlags::empty(),
            0,
        ));
        let l_frame = fb.emit_local(frag_frame, usize_tr, SPAN);
        let l_tag = fb.emit_local(frag_tag, usize_tr, SPAN);
        let eq_e = fb.emit_binary(RawOp::INT_EQ, l_frame, l_tag, bool_tr, SPAN);
        BodyFragment {
            result_ty: bool_tr,
            context: vec![FragmentContextEntry {
                local: frag_frame,
                ty: usize_tr,
            }]
            .into_boxed_slice(),
            ports: vec![FragmentPortEntry {
                name: frame_sym,
                fragment_local: frag_frame,
                default_caller_local: LocalIdx::NONE,
            }]
            .into_boxed_slice(),
            capture_outer_locals: vec![FragmentCaptureEntry {
                fragment_local: frag_tag,
                outer_local: LocalIdx(outer_slot),
            }]
            .into_boxed_slice(),
            ir: fb.finish(eq_e),
        }
    };

    let mut eb = BodyIrBuilder::new(
        AnalUnitId(39),
        fn_decl,
        FunctionPhase::Comptime,
        SafetyLevel::Safe,
        ContractBoundary::Public,
        SPAN,
    );
    let cond_param = eb.push_param(bool_tr, OptSymId::NONE, false);
    let outer_tag_1 = eb.push_local(LocalMeta::new(
        usize_tr,
        OptSymId::some(tag_sym),
        LocalFlags::empty(),
        0,
    ));
    let outer_tag_2 = eb.push_local(LocalMeta::new(
        usize_tr,
        OptSymId::some(tag_sym),
        LocalFlags::empty(),
        1,
    ));
    let outer_tag_3 = eb.push_local(LocalMeta::new(
        usize_tr,
        OptSymId::some(tag_sym),
        LocalFlags::empty(),
        2,
    ));
    let frag_idx_1 = eb.push_quote_fragment(make_frag(outer_tag_1.0));
    let frag_idx_2 = eb.push_quote_fragment(make_frag(outer_tag_2.0));

    let v111 = eb.emit_lit_u64(111, usize_tr, SPAN);
    let v222 = eb.emit_lit_u64(222, usize_tr, SPAN);
    let v333 = eb.emit_lit_u64(333, usize_tr, SPAN);
    let s1 = eb.emit_let(outer_tag_1, v111, void_tr, SPAN);
    let s2 = eb.emit_let(outer_tag_2, v222, void_tr, SPAN);
    let s3 = eb.emit_let(outer_tag_3, v333, void_tr, SPAN);
    let code_ty = fcu.pool.intern_term(
        tid,
        &TermKey::CodeExpr {
            context: &[(frame_sym, TermId::USIZE)],
            result: TermId::BOOL,
        },
    );
    let code_tr = TypeRef::from_closed(code_ty);
    let q1 = eb.emit_quote_expr(frag_idx_1, &[], code_tr, SPAN);
    let q2 = eb.emit_quote_expr(frag_idx_2, &[], code_tr, SPAN);
    let cond_e = eb.emit_local(cond_param, bool_tr, SPAN);
    let branch = eb.emit_if(cond_e, q1, q2, code_tr, SPAN);
    let root = eb.emit_block(&[s1, s2, s3], branch, code_tr, SPAN);
    let body = Arc::new(eb.finish(root));

    for (cond_val, expected_lit) in [(true, 111u64), (false, 222u64)] {
        for tier in [ExecutionTier::Tier0Only, ExecutionTier::Tier1Only] {
            let exec = DummyExec;
            let mut pt = fcu.per_thread(tid);
            let mut host = FcuComptimeHost::new(&mut pt, &exec);
            let mut staged = StagedSynthDefs::new(
                AnalUnit::fn_body(fn_decl),
                PackageId(0),
                FileId(0),
                ModuleId(0),
            );
            let mut diags = Vec::new();
            let mut vm = ComptimeVm::new(
                &mut host,
                AnalUnit::fn_body(fn_decl),
                VmBudget::default(),
                &mut staged,
                &mut diags,
            );
            vm.tier = tier;
            let code_val = vm
                .eval_body_val(&body, &[ComptimeVal::bool(cond_val)])
                .expect("shadowed quote eval should succeed");
            let handle = code_val.as_code().expect("expected Code handle");
            let mat_frag = vm.code_store.get_expr(handle).expect("valid code handle");
            assert!(
                mat_frag.capture_outer_locals.is_empty(),
                "materialized fragment must clear capture_outer_locals"
            );
            let has_expected_const = (0..mat_frag.ir.ops.len()).any(|raw| {
                match mat_frag.ir.expr_view(body_ir::ExprId(raw as u32)) {
                    body_ir::ExprView::LitU64(v) => v == expected_lit,
                    body_ir::ExprView::LitI64(v) => v == expected_lit as i64,
                    body_ir::ExprView::LitTerm(t) => {
                        matches!(fcu.pool.view(t), TermData::ValInt(big) if big.to_u64() == Some(expected_lit))
                    }
                    _ => false,
                }
            });
            assert!(
                has_expected_const,
                "cond={cond_val} tier={tier:?}: expected baked literal {expected_lit}, got ops={:?}",
                mat_frag.ir.ops
            );
        }
    }
}
