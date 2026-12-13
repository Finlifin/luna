//! Tests for strict no-pointer `ComptimeSlots` value-reference semantics (`AGENTS.md` §5):
//! - Nested struct & list in-place mutation via comptime `self` (`ComptimeReference` &
//!   `ComptimeReferenceNoRebind`) without any runtime `Copy`/`Clone` requirement.
//! - Rejection of whole-slot rebind on `ComptimeReferenceNoRebind`.
//! - Unconditional rejection of ALL runtime pointer opcodes in both Tier 0 and Tier 1.
//! - Strict rejection of escaped `SlotRef` and `Code` handles on `freeze_to_term`.

use std::sync::Arc;

use body_ir::{
    ArgumentPassing, BodyFlags, BodyIr, BodyIrBuilder, CallArgument, ContractBoundary, FieldOwner,
    FunctionPhase, IntegerOp, LocalFlags, LocalIdx, LocalMeta, PlaceField, SafetyLevel,
    SourceRange, TypeRef,
};
use comptime_vm::{
    CellState, CodeHandleId, ComptimeSlots, ComptimeVm, ExecutionTier, FcuComptimeHost,
    FieldPathSeg, FreezeMode, StagedSynthDefs, VmBudget, VmError, VmVal, comptime_intrinsic,
};
use fcu::{
    AnalUnit, ContractBoundary as FcuBoundary, DeclFlags, DeclKind, DeclMeta, ElabError,
    ElabResult, Fcu, FileId, ModuleId, PackageId, PerThread, StableDefHash128, ThreadId,
    UnitExecutor,
};
use semantic_pool::{DeclId, OptDeclId, OptSymId, TermData, TermId, TermKey};

const SPAN: SourceRange = SourceRange { start: 0, end: 1 };

struct StoredBodyExec;

impl UnitExecutor for StoredBodyExec {
    fn execute_unit(&self, pt: &mut PerThread<'_>, unit: AnalUnit) -> ElabResult<u32> {
        let decl = DeclId(unit.id);
        let handle = pt.fcu.decls.bodies.get(decl.0);
        if handle.is_live() {
            Ok(handle.0)
        } else {
            Err(ElabError::MissingData(unit))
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
fn comptime_self_nested_struct_and_list_in_place_mutation_without_copy_clone() {
    let fcu = Fcu::new(1);
    let inner_decl = alloc_decl(&fcu, "Inner", DeclKind::Struct, DeclFlags::empty());
    let outer_decl = alloc_decl(&fcu, "Outer", DeclKind::Struct, DeclFlags::empty());
    let mutate_method = alloc_decl(
        &fcu,
        "Outer.bump_and_push",
        DeclKind::Method,
        DeclFlags::IS_COMPTIME,
    );
    let driver_fn = alloc_decl(&fcu, "driver", DeclKind::Function, DeclFlags::IS_COMPTIME);

    let inner_ty = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Nominal {
            decl: inner_decl,
            args: &[],
        },
    );
    let outer_ty = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Nominal {
            decl: outer_decl,
            args: &[],
        },
    );
    let list_ty = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Tuple(&[TermId::I64]));

    // Method: comptime fn bump_and_push(self: Outer [ComptimeReferenceNoRebind], delta: i64)
    //   self.inner.count = self.inner.count + delta;
    //   list_push(self.items, self.inner.count);
    let mut mb = BodyIrBuilder::new(
        body_ir::AnalUnitId(0),
        mutate_method,
        FunctionPhase::Comptime,
        SafetyLevel::Safe,
        ContractBoundary::Public,
        SPAN,
    );
    mb.header.param_count = 2;
    let self_loc = mb.push_local(LocalMeta::new(
        TypeRef::from_closed(outer_ty),
        OptSymId::NONE,
        LocalFlags::PARAM | LocalFlags::COMPTIME_REF | LocalFlags::NO_REBIND,
        0,
    ));
    let delta_loc = mb.push_local(LocalMeta::new(
        TypeRef::from_closed(TermId::I64),
        OptSymId::NONE,
        LocalFlags::PARAM,
        0,
    ));

    // Read self.inner.count
    let s1 = mb.emit_local(self_loc, TypeRef::from_closed(outer_ty), SPAN);
    let f_inner = mb.emit_field(
        s1,
        outer_decl.some(),
        0,
        TypeRef::from_closed(inner_ty),
        SPAN,
    );
    let f_count = mb.emit_field(
        f_inner,
        inner_decl.some(),
        0,
        TypeRef::from_closed(TermId::I64),
        SPAN,
    );
    let d1 = mb.emit_local(delta_loc, TypeRef::from_closed(TermId::I64), SPAN);
    let next_count = mb.emit_int_binary(
        IntegerOp::Add,
        f_count,
        d1,
        TypeRef::from_closed(TermId::I64),
        SPAN,
    );

    // Assign self.0.0 = next_count (in-place through SlotRef!)
    let set_count = mb.emit_assign(
        self_loc,
        &[
            PlaceField {
                owner: FieldOwner::Nominal(outer_decl),
                index: 0,
            },
            PlaceField {
                owner: FieldOwner::Nominal(inner_decl),
                index: 0,
            },
        ],
        next_count,
        TypeRef::from_closed(TermId::UNIT),
        SPAN,
    );

    // Push updated self.inner.count onto self.items (field 1) via LIST_PUSH intrinsic
    let s2 = mb.emit_local(self_loc, TypeRef::from_closed(outer_ty), SPAN);
    let f_items = mb.emit_field(
        s2,
        outer_decl.some(),
        1,
        TypeRef::from_closed(list_ty),
        SPAN,
    );
    let s3 = mb.emit_local(self_loc, TypeRef::from_closed(outer_ty), SPAN);
    let f_inner2 = mb.emit_field(
        s3,
        outer_decl.some(),
        0,
        TypeRef::from_closed(inner_ty),
        SPAN,
    );
    let f_count2 = mb.emit_field(
        f_inner2,
        inner_decl.some(),
        0,
        TypeRef::from_closed(TermId::I64),
        SPAN,
    );
    let push_call = mb.emit_intrinsic(
        DeclId(0),
        comptime_intrinsic::LIST_PUSH,
        None,
        &[f_items, f_count2],
        TypeRef::from_closed(TermId::UNIT),
        SPAN,
    );
    let m_root = mb.emit_block(
        &[set_count, push_call],
        body_ir::ExprId::NONE,
        TypeRef::from_closed(TermId::UNIT),
        SPAN,
    );
    let method_body = Arc::new(mb.finish(m_root));
    let m_handle = fcu.body_store.insert(method_body);
    fcu.decls.bodies.set(mutate_method.0, m_handle);

    // Driver:
    //   let mut o = Outer { inner: Inner { count: 10 }, items: [] };
    //   o.bump_and_push(5);   // count=15, items=[15]
    //   o.bump_and_push(20);  // count=35, items=[15, 35]
    //   (o.inner.count, o.items)
    let mut db = BodyIrBuilder::new(
        body_ir::AnalUnitId(0),
        driver_fn,
        FunctionPhase::Comptime,
        SafetyLevel::Safe,
        ContractBoundary::Public,
        SPAN,
    );
    let o_loc = db.push_local(LocalMeta::new(
        TypeRef::from_closed(outer_ty),
        OptSymId::NONE,
        LocalFlags::MUTABLE,
        0,
    ));
    let e10 = db.emit_lit_i64(10, TypeRef::from_closed(TermId::I64), SPAN);
    let inner_val = db.emit_record(inner_decl, &[e10], TypeRef::from_closed(inner_ty), SPAN);
    let empty_list = db.emit_array(&[], TypeRef::from_closed(list_ty), SPAN);
    let outer_val = db.emit_record(
        outer_decl,
        &[inner_val, empty_list],
        TypeRef::from_closed(outer_ty),
        SPAN,
    );
    let init_o = db.emit_let(o_loc, outer_val, TypeRef::from_closed(TermId::UNIT), SPAN);

    let callee1 = db.emit_function(mutate_method, TypeRef::from_closed(TermId::ANY_TYPE), SPAN);
    let o_ref1 = db.emit_local(o_loc, TypeRef::from_closed(outer_ty), SPAN);
    let e5 = db.emit_lit_i64(5, TypeRef::from_closed(TermId::I64), SPAN);
    let call1 = db.emit_call(
        callee1,
        &[
            CallArgument {
                passing: ArgumentPassing::ComptimeReferenceNoRebind,
                is_default: false,
                parameter: 0,
                value: o_ref1,
            },
            CallArgument::value_arg(1, e5),
        ],
        &[],
        &[],
        TypeRef::from_closed(TermId::UNIT),
        SPAN,
    );

    let callee2 = db.emit_function(mutate_method, TypeRef::from_closed(TermId::ANY_TYPE), SPAN);
    let o_ref2 = db.emit_local(o_loc, TypeRef::from_closed(outer_ty), SPAN);
    let e20 = db.emit_lit_i64(20, TypeRef::from_closed(TermId::I64), SPAN);
    let call2 = db.emit_call(
        callee2,
        &[
            CallArgument {
                passing: ArgumentPassing::ComptimeReferenceNoRebind,
                is_default: false,
                parameter: 0,
                value: o_ref2,
            },
            CallArgument::value_arg(1, e20),
        ],
        &[],
        &[],
        TypeRef::from_closed(TermId::UNIT),
        SPAN,
    );

    let o_read = db.emit_local(o_loc, TypeRef::from_closed(outer_ty), SPAN);
    let o_inner = db.emit_field(
        o_read,
        outer_decl.some(),
        0,
        TypeRef::from_closed(inner_ty),
        SPAN,
    );
    let final_cnt = db.emit_field(
        o_inner,
        inner_decl.some(),
        0,
        TypeRef::from_closed(TermId::I64),
        SPAN,
    );
    let final_items = db.emit_field(
        o_read,
        outer_decl.some(),
        1,
        TypeRef::from_closed(list_ty),
        SPAN,
    );
    let res_tup = db.emit_tuple(
        &[final_cnt, final_items],
        TypeRef::from_closed(TermId::ANY_TYPE),
        SPAN,
    );
    let d_root = db.emit_block(
        &[init_o, call1, call2],
        res_tup,
        TypeRef::from_closed(TermId::ANY_TYPE),
        SPAN,
    );
    let driver_body = Arc::new(db.finish(d_root));

    let expected_list = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::ValListConcat {
            ty: list_ty,
            parts: &[
                fcu.pool
                    .intern_term(ThreadId::MAIN, &TermKey::ValIntI32(15)),
                fcu.pool
                    .intern_term(ThreadId::MAIN, &TermKey::ValIntI32(35)),
            ],
        },
    );
    let expected = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::ValTuple(&[
            fcu.pool
                .intern_term(ThreadId::MAIN, &TermKey::ValIntI32(35)),
            expected_list,
        ]),
    );

    for tier in [ExecutionTier::Tier0Only, ExecutionTier::Tier1Only] {
        let mut pt = fcu.per_thread(ThreadId::MAIN);
        let mut host = FcuComptimeHost::new(&mut pt, &StoredBodyExec);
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
        let got = vm
            .eval_body(&driver_body, &[])
            .expect("in-place self mutation failed");
        assert_eq!(got, expected, "mismatch in tier {tier:?}");
    }
}

#[test]
fn no_rebind_reference_rejects_whole_reassignment_but_allows_field_write() {
    let fcu = Fcu::new(1);
    let s_decl = alloc_decl(&fcu, "Boxed", DeclKind::Struct, DeclFlags::empty());
    let s_ty = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Nominal {
            decl: s_decl,
            args: &[],
        },
    );
    let init_val = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::ValNominal {
            ty: s_ty,
            variant: None,
            fields: &[TermId::VAL_INT_1],
        },
    );
    let replacement = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::ValNominal {
            ty: s_ty,
            variant: None,
            fields: &[fcu
                .pool
                .intern_term(ThreadId::MAIN, &TermKey::ValIntI32(99))],
        },
    );

    let mut arena = comptime_vm::ComptimeArena::default();
    let mut slots = ComptimeSlots::new();
    let cell = slots
        .alloc_cell(
            CellState::Frozen(init_val),
            TypeRef::from_closed(s_ty),
            0,
            128,
        )
        .unwrap();
    let no_rebind_ref = slots.make_root_ref(cell, false);

    // Whole rebind MUST be rejected!
    let err = slots
        .write_ref_val(
            &mut arena,
            &fcu.pool,
            no_rebind_ref,
            &[],
            VmVal::term(replacement),
            LocalIdx(0),
        )
        .unwrap_err();
    assert_eq!(err, VmError::NoRebindAllowed(LocalIdx(0)));

    // Nested field write through the same NoRebind reference MUST succeed in-place!
    let forty_two = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::ValIntI32(42));
    slots
        .write_ref_val(
            &mut arena,
            &fcu.pool,
            no_rebind_ref,
            &[FieldPathSeg::nominal(s_decl, 0)],
            VmVal::term(forty_two),
            LocalIdx(0),
        )
        .expect("field write should succeed");

    let frozen = slots
        .read_cell_term(&arena, &fcu.pool, ThreadId::MAIN, cell, LocalIdx(0))
        .unwrap();
    match fcu.pool.view(frozen) {
        TermData::ValNominal { fields, .. } => assert_eq!(fields.as_slice(), &[forty_two]),
        other => panic!("unexpected frozen term: {other:?}"),
    }
}

#[test]
fn freeze_to_term_strictly_rejects_escaped_slot_ref_and_code_handle() {
    let fcu = Fcu::new(1);
    let arena = comptime_vm::ComptimeArena::default();
    let mut slots = ComptimeSlots::new();
    let cell = slots
        .alloc_cell(
            CellState::Frozen(TermId::VAL_INT_1),
            TypeRef::from_closed(TermId::I64),
            0,
            128,
        )
        .unwrap();
    let r = slots.make_root_ref(cell, true);

    // Strict freeze rejects escaped SlotRef!
    assert_eq!(
        slots.freeze_to_term(
            &arena,
            &fcu.pool,
            ThreadId::MAIN,
            VmVal::slot_ref(r),
            FreezeMode::StrictClosed
        ),
        Err(VmError::EscapedValueReference)
    );
    // Strict freeze rejects escaped CMTT Code handle!
    assert_eq!(
        slots.freeze_to_term(
            &arena,
            &fcu.pool,
            ThreadId::MAIN,
            VmVal::code(CodeHandleId(0)),
            FreezeMode::StrictClosed
        ),
        Err(VmError::EscapedCodeHandle)
    );
    // Materializing read succeeds and returns canonical TermId.
    assert_eq!(
        slots.freeze_to_term(
            &arena,
            &fcu.pool,
            ThreadId::MAIN,
            VmVal::slot_ref(r),
            FreezeMode::MaterializeClosed
        ),
        Ok(TermId::VAL_INT_1)
    );
}

#[test]
fn runtime_pointer_ops_unconditionally_rejected_in_both_tiers() {
    let fcu = Fcu::new(1);
    let decl = alloc_decl(&fcu, "bad_ptr", DeclKind::Function, DeclFlags::IS_COMPTIME);

    let make_ptr_bodies = || -> Vec<Arc<BodyIr>> {
        let mut bodies = Vec::new();
        // 1. AddressOf
        {
            let mut b = BodyIrBuilder::new(
                body_ir::AnalUnitId(0),
                decl,
                FunctionPhase::Comptime,
                SafetyLevel::Safe,
                ContractBoundary::Public,
                SPAN,
            );
            b.header.flags |= BodyFlags::HAS_LOOPS; // also exercise auto tier 1
            let x = b.emit_lit_i64(1, TypeRef::from_closed(TermId::I64), SPAN);
            let p = b.emit_address_of(x, TypeRef::from_closed(TermId::TY_PTR_U8), SPAN);
            bodies.push(Arc::new(b.finish(p)));
        }
        // 2. ReadPtr
        {
            let mut b = BodyIrBuilder::new(
                body_ir::AnalUnitId(0),
                decl,
                FunctionPhase::Comptime,
                SafetyLevel::Safe,
                ContractBoundary::Public,
                SPAN,
            );
            let x = b.emit_lit_i64(0, TypeRef::from_closed(TermId::TY_PTR_U8), SPAN);
            let r = b.emit_read_ptr(x, TypeRef::from_closed(TermId::U8), SPAN);
            bodies.push(Arc::new(b.finish(r)));
        }
        // 3. WritePtr
        {
            let mut b = BodyIrBuilder::new(
                body_ir::AnalUnitId(0),
                decl,
                FunctionPhase::Comptime,
                SafetyLevel::Safe,
                ContractBoundary::Public,
                SPAN,
            );
            let p = b.emit_lit_i64(0, TypeRef::from_closed(TermId::TY_PTR_U8), SPAN);
            let v = b.emit_lit_i64(1, TypeRef::from_closed(TermId::U8), SPAN);
            let w = b.emit_write_ptr(p, v, TypeRef::from_closed(TermId::UNIT), SPAN);
            bodies.push(Arc::new(b.finish(w)));
        }
        // 4. StaticAddress
        {
            let mut b = BodyIrBuilder::new(
                body_ir::AnalUnitId(0),
                decl,
                FunctionPhase::Comptime,
                SafetyLevel::Safe,
                ContractBoundary::Public,
                SPAN,
            );
            let sa = b.emit_static_address(decl, TypeRef::from_closed(TermId::TY_PTR_U8), SPAN);
            bodies.push(Arc::new(b.finish(sa)));
        }
        // 5. PtrField
        {
            let mut b = BodyIrBuilder::new(
                body_ir::AnalUnitId(0),
                decl,
                FunctionPhase::Comptime,
                SafetyLevel::Safe,
                ContractBoundary::Public,
                SPAN,
            );
            let p = b.emit_lit_i64(0, TypeRef::from_closed(TermId::TY_PTR_U8), SPAN);
            let pf = b.emit_ptr_field(
                p,
                OptDeclId::NONE,
                0,
                TypeRef::from_closed(TermId::TY_PTR_U8),
                SPAN,
            );
            bodies.push(Arc::new(b.finish(pf)));
        }
        bodies
    };

    for body in make_ptr_bodies() {
        for tier in [ExecutionTier::Tier0Only, ExecutionTier::Tier1Only] {
            let mut pt = fcu.per_thread(ThreadId::MAIN);
            let mut host = FcuComptimeHost::new(&mut pt, &StoredBodyExec);
            let mut staged =
                StagedSynthDefs::new(AnalUnit::NONE, PackageId(0), FileId(0), ModuleId(0));
            let mut diags = Vec::new();
            let mut vm = ComptimeVm::new(
                &mut host,
                AnalUnit::NONE,
                VmBudget::default(),
                &mut staged,
                &mut diags,
            )
            .with_tier(tier);
            let err = vm.eval_body(&body, &[]).unwrap_err();
            match err {
                VmError::PhaseMismatch { detail, .. } => {
                    assert_eq!(detail, "comptime has no pointers");
                }
                other => panic!("expected PhaseMismatch in {tier:?}, got {other:?}"),
            }
        }
    }
}

#[test]
fn comptime_reference_rebind_and_list_pop_len_set_in_place() {
    let fcu = Fcu::new(1);
    let replace_fn = alloc_decl(
        &fcu,
        "replace_int",
        DeclKind::Function,
        DeclFlags::IS_COMPTIME,
    );
    let driver_fn = alloc_decl(
        &fcu,
        "driver_rebind_list",
        DeclKind::Function,
        DeclFlags::IS_COMPTIME,
    );
    let list_ty = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Tuple(&[TermId::I64]));

    // replace_int(x: ComptimeReference i64, v: i64) { x = v; }
    let mut rb = BodyIrBuilder::new(
        body_ir::AnalUnitId(0),
        replace_fn,
        FunctionPhase::Comptime,
        SafetyLevel::Safe,
        ContractBoundary::Public,
        SPAN,
    );
    rb.header.param_count = 2;
    let rx = rb.push_local(LocalMeta::new(
        TypeRef::from_closed(TermId::I64),
        OptSymId::NONE,
        LocalFlags::PARAM | LocalFlags::COMPTIME_REF,
        0,
    ));
    let rv = rb.push_local(LocalMeta::new(
        TypeRef::from_closed(TermId::I64),
        OptSymId::NONE,
        LocalFlags::PARAM,
        0,
    ));
    let rv_e = rb.emit_local(rv, TypeRef::from_closed(TermId::I64), SPAN);
    let do_assign = rb.emit_assign(rx, &[], rv_e, TypeRef::from_closed(TermId::UNIT), SPAN);
    let r_body = Arc::new(rb.finish(do_assign));
    let rh = fcu.body_store.insert(r_body);
    fcu.decls.bodies.set(replace_fn.0, rh);

    // Driver:
    //   let mut x = 1;
    //   replace_int(ref x, 77); // ComptimeReference rebind succeeds -> x == 77
    //   let mut xs = [10, 20];
    //   list_push(xs, x);       // [10, 20, 77]
    //   list_set(xs, 1, 99);    // [10, 99, 77]
    //   let popped = list_pop(xs); // Some(77), xs == [10, 99]
    //   let len = list_len(xs); // 2
    //   (x, len, popped, xs)
    let mut db = BodyIrBuilder::new(
        body_ir::AnalUnitId(0),
        driver_fn,
        FunctionPhase::Comptime,
        SafetyLevel::Safe,
        ContractBoundary::Public,
        SPAN,
    );
    let x_loc = db.push_local(LocalMeta::new(
        TypeRef::from_closed(TermId::I64),
        OptSymId::NONE,
        LocalFlags::MUTABLE,
        0,
    ));
    let xs_loc = db.push_local(LocalMeta::new(
        TypeRef::from_closed(list_ty),
        OptSymId::NONE,
        LocalFlags::MUTABLE,
        0,
    ));
    let e1 = db.emit_lit_i64(1, TypeRef::from_closed(TermId::I64), SPAN);
    let e77 = db.emit_lit_i64(77, TypeRef::from_closed(TermId::I64), SPAN);
    let init_x = db.emit_let(x_loc, e1, TypeRef::from_closed(TermId::UNIT), SPAN);
    let callee = db.emit_function(replace_fn, TypeRef::from_closed(TermId::ANY_TYPE), SPAN);
    let x_arg = db.emit_local(x_loc, TypeRef::from_closed(TermId::I64), SPAN);
    let call_rebind = db.emit_call(
        callee,
        &[
            CallArgument {
                passing: ArgumentPassing::ComptimeReference,
                is_default: false,
                parameter: 0,
                value: x_arg,
            },
            CallArgument::value_arg(1, e77),
        ],
        &[],
        &[],
        TypeRef::from_closed(TermId::UNIT),
        SPAN,
    );

    let e10 = db.emit_lit_i64(10, TypeRef::from_closed(TermId::I64), SPAN);
    let e20 = db.emit_lit_i64(20, TypeRef::from_closed(TermId::I64), SPAN);
    let init_arr = db.emit_array(&[e10, e20], TypeRef::from_closed(list_ty), SPAN);
    let init_xs = db.emit_let(xs_loc, init_arr, TypeRef::from_closed(TermId::UNIT), SPAN);

    let xs1 = db.emit_local(xs_loc, TypeRef::from_closed(list_ty), SPAN);
    let xr1 = db.emit_local(x_loc, TypeRef::from_closed(TermId::I64), SPAN);
    let push_st = db.emit_intrinsic(
        DeclId(0),
        comptime_intrinsic::LIST_PUSH,
        None,
        &[xs1, xr1],
        TypeRef::from_closed(TermId::UNIT),
        SPAN,
    );

    let xs2 = db.emit_local(xs_loc, TypeRef::from_closed(list_ty), SPAN);
    let idx1 = db.emit_lit_i64(1, TypeRef::from_closed(TermId::USIZE), SPAN);
    let e99 = db.emit_lit_i64(99, TypeRef::from_closed(TermId::I64), SPAN);
    let set_st = db.emit_intrinsic(
        DeclId(0),
        comptime_intrinsic::LIST_SET,
        None,
        &[xs2, idx1, e99],
        TypeRef::from_closed(TermId::UNIT),
        SPAN,
    );

    let opt_i64_ty = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Optional(TermId::I64));
    let xs3 = db.emit_local(xs_loc, TypeRef::from_closed(list_ty), SPAN);
    let pop_e = db.emit_intrinsic(
        DeclId(0),
        comptime_intrinsic::LIST_POP,
        None,
        &[xs3],
        TypeRef::from_closed(opt_i64_ty),
        SPAN,
    );
    let pop_loc = db.push_local(LocalMeta::new(
        TypeRef::from_closed(opt_i64_ty),
        OptSymId::NONE,
        LocalFlags::empty(),
        0,
    ));
    let init_pop = db.emit_let(pop_loc, pop_e, TypeRef::from_closed(TermId::UNIT), SPAN);

    let xs4 = db.emit_local(xs_loc, TypeRef::from_closed(list_ty), SPAN);
    let len_e = db.emit_intrinsic(
        DeclId(0),
        comptime_intrinsic::LIST_LEN,
        None,
        &[xs4],
        TypeRef::from_closed(TermId::USIZE),
        SPAN,
    );

    let xr_final = db.emit_local(x_loc, TypeRef::from_closed(TermId::I64), SPAN);
    let pop_final = db.emit_local(pop_loc, TypeRef::from_closed(opt_i64_ty), SPAN);
    let xs_final = db.emit_local(xs_loc, TypeRef::from_closed(list_ty), SPAN);
    let res = db.emit_tuple(
        &[xr_final, len_e, pop_final, xs_final],
        TypeRef::from_closed(TermId::ANY_TYPE),
        SPAN,
    );
    let root = db.emit_block(
        &[init_x, call_rebind, init_xs, push_st, set_st, init_pop],
        res,
        TypeRef::from_closed(TermId::ANY_TYPE),
        SPAN,
    );
    let driver_body = Arc::new(db.finish(root));

    let v77 = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::ValIntI32(77));
    let v2 = fcu.pool.intern_term(ThreadId::MAIN, &TermKey::ValIntI32(2));
    let opt77 = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::ValOptional {
            ty: opt_i64_ty,
            value: Some(v77),
        },
    );
    let final_xs = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::ValListConcat {
            ty: list_ty,
            parts: &[
                fcu.pool
                    .intern_term(ThreadId::MAIN, &TermKey::ValIntI32(10)),
                fcu.pool
                    .intern_term(ThreadId::MAIN, &TermKey::ValIntI32(99)),
            ],
        },
    );
    let expected = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::ValTuple(&[v77, v2, opt77, final_xs]),
    );

    for tier in [ExecutionTier::Tier0Only, ExecutionTier::Tier1Only] {
        let mut pt = fcu.per_thread(ThreadId::MAIN);
        let mut host = FcuComptimeHost::new(&mut pt, &StoredBodyExec);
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
        let got = vm
            .eval_body(&driver_body, &[])
            .expect("rebind + list ops failed");
        assert_eq!(got, expected, "mismatch in {tier:?}");
    }
}

#[test]
fn immutable_let_binding_rejects_mutating_comptime_ref_but_allows_reads_and_var_tier1_sync() {
    let fcu = Fcu::new(1);
    let counter_decl = alloc_decl(&fcu, "Counter", DeclKind::Struct, DeclFlags::empty());
    let inc_method = alloc_decl(
        &fcu,
        "Counter.inc",
        DeclKind::Method,
        DeclFlags::IS_COMPTIME,
    );
    let get_method = alloc_decl(
        &fcu,
        "Counter.get",
        DeclKind::Method,
        DeclFlags::IS_COMPTIME,
    );
    let counter_ty = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Nominal {
            decl: counter_decl,
            args: &[],
        },
    );

    // `comptime fn inc(self) -> i64 { self.n = self.n + 1; self.n }`
    let mut ib = BodyIrBuilder::new(
        body_ir::AnalUnitId(100),
        inc_method,
        FunctionPhase::Comptime,
        SafetyLevel::Safe,
        ContractBoundary::Public,
        SPAN,
    );
    ib.header.param_count = 1;
    let self_inc = ib.push_local(LocalMeta::new(
        TypeRef::from_closed(counter_ty),
        OptSymId::NONE,
        LocalFlags::PARAM | LocalFlags::COMPTIME_REF,
        0,
    ));
    let s0 = ib.emit_local(self_inc, TypeRef::from_closed(counter_ty), SPAN);
    let cur_n = ib.emit_field(
        s0,
        OptDeclId::some(counter_decl),
        0,
        TypeRef::from_closed(TermId::I64),
        SPAN,
    );
    let one = ib.emit_lit_i64(1, TypeRef::from_closed(TermId::I64), SPAN);
    let plus1 = ib.emit_int_binary(
        IntegerOp::Add,
        cur_n,
        one,
        TypeRef::from_closed(TermId::I64),
        SPAN,
    );
    let wr = ib.emit_assign(
        self_inc,
        &[PlaceField {
            owner: FieldOwner::Nominal(counter_decl),
            index: 0,
        }],
        plus1,
        TypeRef::from_closed(TermId::UNIT),
        SPAN,
    );
    let s1 = ib.emit_local(self_inc, TypeRef::from_closed(counter_ty), SPAN);
    let out_n = ib.emit_field(
        s1,
        OptDeclId::some(counter_decl),
        0,
        TypeRef::from_closed(TermId::I64),
        SPAN,
    );
    let inc_root = ib.emit_block(&[wr], out_n, TypeRef::from_closed(TermId::I64), SPAN);
    let inc_handle = fcu.body_store.insert(Arc::new(ib.finish(inc_root)));
    fcu.decls.bodies.set(inc_method.0, inc_handle);

    // `comptime fn get(self) -> i64 { self.n }`
    let mut gb = BodyIrBuilder::new(
        body_ir::AnalUnitId(101),
        get_method,
        FunctionPhase::Comptime,
        SafetyLevel::Safe,
        ContractBoundary::Public,
        SPAN,
    );
    gb.header.param_count = 1;
    let self_get = gb.push_local(LocalMeta::new(
        TypeRef::from_closed(counter_ty),
        OptSymId::NONE,
        LocalFlags::PARAM | LocalFlags::COMPTIME_REF,
        0,
    ));
    let gs0 = gb.emit_local(self_get, TypeRef::from_closed(counter_ty), SPAN);
    let g_n = gb.emit_field(
        gs0,
        OptDeclId::some(counter_decl),
        0,
        TypeRef::from_closed(TermId::I64),
        SPAN,
    );
    let get_handle = fcu.body_store.insert(Arc::new(gb.finish(g_n)));
    fcu.decls.bodies.set(get_method.0, get_handle);

    let inc_fn_term = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::ValFunction {
            decl: inc_method,
            args: &[],
        },
    );
    let get_fn_term = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::ValFunction {
            decl: get_method,
            args: &[],
        },
    );

    // Driver A (immutable `let c`): read-only `c.get()` succeeds (returns 10).
    let driver_read_let = {
        let drv = alloc_decl(
            &fcu,
            "drv_read_let",
            DeclKind::Function,
            DeclFlags::IS_COMPTIME,
        );
        let mut db = BodyIrBuilder::new(
            body_ir::AnalUnitId(102),
            drv,
            FunctionPhase::Comptime,
            SafetyLevel::Safe,
            ContractBoundary::Public,
            SPAN,
        );
        let c_loc = db.push_local(LocalMeta::new(
            TypeRef::from_closed(counter_ty),
            OptSymId::NONE,
            LocalFlags::empty(), // immutable `let`
            0,
        ));
        let v10 = db.emit_lit_i64(10, TypeRef::from_closed(TermId::I64), SPAN);
        let rec = db.emit_record(counter_decl, &[v10], TypeRef::from_closed(counter_ty), SPAN);
        let init_c = db.emit_let(c_loc, rec, TypeRef::from_closed(TermId::UNIT), SPAN);
        let callee = db.emit_comptime_value(
            TypeRef::from_closed(get_fn_term),
            TypeRef::from_closed(TermId::ANY_TYPE),
            SPAN,
        );
        let c_ref = db.emit_local(c_loc, TypeRef::from_closed(counter_ty), SPAN);
        let call_get = db.emit_call(
            callee,
            &[CallArgument {
                parameter: 0,
                passing: ArgumentPassing::ComptimeReference,
                is_default: false,
                value: c_ref,
            }],
            &[],
            &[],
            TypeRef::from_closed(TermId::I64),
            SPAN,
        );
        let root = db.emit_block(&[init_c], call_get, TypeRef::from_closed(TermId::I64), SPAN);
        Arc::new(db.finish(root))
    };

    // Driver B (immutable `let c`): field mutation `c.inc()` succeeds and writes back per
    // `docs/comptime/index.md` & `docs/resource-management/bindings.md`, while whole-slot
    // rebind (`self = Counter { n: 99 }`) MUST fail with `NoRebindAllowed` and mutating a
    // frozen `ComptimeValue` (`const C`) MUST fail with `ImmutableSlotWrite`.
    let reset_method = alloc_decl(
        &fcu,
        "Counter.reset",
        DeclKind::Method,
        DeclFlags::IS_COMPTIME,
    );
    let mut rb = BodyIrBuilder::new(
        body_ir::AnalUnitId(105),
        reset_method,
        FunctionPhase::Comptime,
        SafetyLevel::Safe,
        ContractBoundary::Public,
        SPAN,
    );
    rb.header.param_count = 1;
    let self_rst = rb.push_local(LocalMeta::new(
        TypeRef::from_closed(counter_ty),
        OptSymId::NONE,
        LocalFlags::PARAM | LocalFlags::COMPTIME_REF,
        0,
    ));
    let v99 = rb.emit_lit_i64(99, TypeRef::from_closed(TermId::I64), SPAN);
    let rec99 = rb.emit_record(counter_decl, &[v99], TypeRef::from_closed(counter_ty), SPAN);
    let rebind_self = rb.emit_assign(
        self_rst,
        &[],
        rec99,
        TypeRef::from_closed(TermId::UNIT),
        SPAN,
    );
    let s_rst = rb.emit_local(self_rst, TypeRef::from_closed(counter_ty), SPAN);
    let out_rst = rb.emit_field(
        s_rst,
        OptDeclId::some(counter_decl),
        0,
        TypeRef::from_closed(TermId::I64),
        SPAN,
    );
    let rst_root = rb.emit_block(
        &[rebind_self],
        out_rst,
        TypeRef::from_closed(TermId::I64),
        SPAN,
    );
    let rst_handle = fcu.body_store.insert(Arc::new(rb.finish(rst_root)));
    fcu.decls.bodies.set(reset_method.0, rst_handle);
    let reset_fn_term = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::ValFunction {
            decl: reset_method,
            args: &[],
        },
    );

    let driver_rebind_let = {
        let drv = alloc_decl(
            &fcu,
            "drv_rebind_let",
            DeclKind::Function,
            DeclFlags::IS_COMPTIME,
        );
        let mut db = BodyIrBuilder::new(
            body_ir::AnalUnitId(103),
            drv,
            FunctionPhase::Comptime,
            SafetyLevel::Safe,
            ContractBoundary::Public,
            SPAN,
        );
        let c_loc = db.push_local(LocalMeta::new(
            TypeRef::from_closed(counter_ty),
            OptSymId::NONE,
            LocalFlags::empty(), // immutable `let`: field mutation ok, whole rebind forbidden
            0,
        ));
        let v10 = db.emit_lit_i64(10, TypeRef::from_closed(TermId::I64), SPAN);
        let rec = db.emit_record(counter_decl, &[v10], TypeRef::from_closed(counter_ty), SPAN);
        let init_c = db.emit_let(c_loc, rec, TypeRef::from_closed(TermId::UNIT), SPAN);
        let callee = db.emit_comptime_value(
            TypeRef::from_closed(reset_fn_term),
            TypeRef::from_closed(TermId::ANY_TYPE),
            SPAN,
        );
        let c_ref = db.emit_local(c_loc, TypeRef::from_closed(counter_ty), SPAN);
        let call_rst = db.emit_call(
            callee,
            &[CallArgument {
                parameter: 0,
                passing: ArgumentPassing::ComptimeReference,
                is_default: false,
                value: c_ref,
            }],
            &[],
            &[],
            TypeRef::from_closed(TermId::I64),
            SPAN,
        );
        let root = db.emit_block(&[init_c], call_rst, TypeRef::from_closed(TermId::I64), SPAN);
        Arc::new(db.finish(root))
    };

    let const_counter_term = {
        let c10 = fcu
            .pool
            .intern_term(ThreadId::MAIN, &TermKey::ValIntI32(10));
        fcu.pool.intern_term(
            ThreadId::MAIN,
            &TermKey::ValNominal {
                ty: counter_ty,
                variant: None,
                fields: &[c10],
            },
        )
    };
    let driver_mut_const = {
        let drv = alloc_decl(
            &fcu,
            "drv_mut_const",
            DeclKind::Function,
            DeclFlags::IS_COMPTIME,
        );
        let mut db = BodyIrBuilder::new(
            body_ir::AnalUnitId(106),
            drv,
            FunctionPhase::Comptime,
            SafetyLevel::Safe,
            ContractBoundary::Public,
            SPAN,
        );
        let callee = db.emit_comptime_value(
            TypeRef::from_closed(inc_fn_term),
            TypeRef::from_closed(TermId::ANY_TYPE),
            SPAN,
        );
        let c_val = db.emit_comptime_value(
            TypeRef::from_closed(const_counter_term),
            TypeRef::from_closed(counter_ty),
            SPAN,
        );
        let call_inc = db.emit_call(
            callee,
            &[CallArgument {
                parameter: 0,
                passing: ArgumentPassing::ComptimeReference,
                is_default: false,
                value: c_val,
            }],
            &[],
            &[],
            TypeRef::from_closed(TermId::I64),
            SPAN,
        );
        Arc::new(db.finish(call_inc))
    };

    // Driver C (mutable `var c`): overwrite `c` then call `c.inc()` twice in Tier-0 & Tier-1.
    let driver_mut_var = {
        let drv = alloc_decl(
            &fcu,
            "drv_mut_var",
            DeclKind::Function,
            DeclFlags::IS_COMPTIME,
        );
        let mut db = BodyIrBuilder::new(
            body_ir::AnalUnitId(104),
            drv,
            FunctionPhase::Comptime,
            SafetyLevel::Safe,
            ContractBoundary::Public,
            SPAN,
        );
        let c_loc = db.push_local(LocalMeta::new(
            TypeRef::from_closed(counter_ty),
            OptSymId::NONE,
            LocalFlags::MUTABLE,
            0,
        ));
        let v1 = db.emit_lit_i64(1, TypeRef::from_closed(TermId::I64), SPAN);
        let rec1 = db.emit_record(counter_decl, &[v1], TypeRef::from_closed(counter_ty), SPAN);
        let init_c = db.emit_let(c_loc, rec1, TypeRef::from_closed(TermId::UNIT), SPAN);
        let v20 = db.emit_lit_i64(20, TypeRef::from_closed(TermId::I64), SPAN);
        let rec20 = db.emit_record(counter_decl, &[v20], TypeRef::from_closed(counter_ty), SPAN);
        let reassign = db.emit_assign(c_loc, &[], rec20, TypeRef::from_closed(TermId::UNIT), SPAN);

        let callee1 = db.emit_comptime_value(
            TypeRef::from_closed(inc_fn_term),
            TypeRef::from_closed(TermId::ANY_TYPE),
            SPAN,
        );
        let c_ref1 = db.emit_local(c_loc, TypeRef::from_closed(counter_ty), SPAN);
        let call1 = db.emit_call(
            callee1,
            &[CallArgument {
                parameter: 0,
                passing: ArgumentPassing::ComptimeReference,
                is_default: false,
                value: c_ref1,
            }],
            &[],
            &[],
            TypeRef::from_closed(TermId::I64),
            SPAN,
        );
        let callee2 = db.emit_comptime_value(
            TypeRef::from_closed(inc_fn_term),
            TypeRef::from_closed(TermId::ANY_TYPE),
            SPAN,
        );
        let c_ref2 = db.emit_local(c_loc, TypeRef::from_closed(counter_ty), SPAN);
        let call2 = db.emit_call(
            callee2,
            &[CallArgument {
                parameter: 0,
                passing: ArgumentPassing::ComptimeReference,
                is_default: false,
                value: c_ref2,
            }],
            &[],
            &[],
            TypeRef::from_closed(TermId::I64),
            SPAN,
        );
        let c_end = db.emit_local(c_loc, TypeRef::from_closed(counter_ty), SPAN);
        let final_n = db.emit_field(
            c_end,
            OptDeclId::some(counter_decl),
            0,
            TypeRef::from_closed(TermId::I64),
            SPAN,
        );
        let root = db.emit_block(
            &[init_c, reassign, call1, call2],
            final_n,
            TypeRef::from_closed(TermId::I64),
            SPAN,
        );
        Arc::new(db.finish(root))
    };

    let t10 = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::ValIntI32(10));
    let t22 = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::ValIntI32(22));

    for tier in [ExecutionTier::Tier0Only, ExecutionTier::Tier1Only] {
        let mut pt = fcu.per_thread(ThreadId::MAIN);
        let mut host = FcuComptimeHost::new(&mut pt, &StoredBodyExec);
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

        let r_read = vm
            .eval_body(&driver_read_let, &[])
            .expect("read-only method on immutable let must succeed");
        assert_eq!(r_read, t10, "read-only mismatch in {tier:?}");

        let r_rebind = vm.eval_body(&driver_rebind_let, &[]);
        assert!(
            matches!(r_rebind, Err(VmError::NoRebindAllowed(_))),
            "whole-slot rebind on `let` must fail with NoRebindAllowed in {tier:?}, got {r_rebind:?}"
        );

        let r_const = vm.eval_body(&driver_mut_const, &[]);
        assert!(
            matches!(r_const, Err(VmError::ImmutableSlotWrite(_))),
            "mutating a frozen `const` ComptimeValue must fail with ImmutableSlotWrite in {tier:?}, got {r_const:?}"
        );

        let r_var = vm
            .eval_body(&driver_mut_var, &[])
            .expect("mutating method on mutable var must write back");
        assert_eq!(r_var, t22, "var writeback mismatch in {tier:?}");
    }
}
