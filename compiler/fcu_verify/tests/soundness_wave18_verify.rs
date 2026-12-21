//! Soundness regression tests for Wave 18 `fcu_verify` fixes:
//! - Issue 0182: `classify_static_read` MUST NOT classify writable Flurry `static` declarations
//!   as `Immutable` / `P4` pure (until `DR-0016` introduces a genuinely non-writable read-only
//!   `static` form):
//!   - Vector 1: `pure fn read_g_pure()` reading initialized `static G: i32 = 10` (`is_mut: false`) -> E7501
//!   - Vector 2: non-pure `fn read_g()` reading `static G` achieves `PurityTier::P3` + `MemoryEffect::ReadOnly`;
//!     calling `read_g()` from `pure fn caller()` -> E7501
//!   - Vector 3: `^attrs.purity.p4` and `^attrs.purity.p5` functions reading `static G` -> E7501
//!   - Vector 4: `volatile` static read still downgrades to `P0` + `MemoryEffect::Unknown` + clears `NO_SYNC`
//!   - Positive controls: `pure fn` reading a `const` literal (`P5`, `MemoryEffect::None`) and
//!     `pure fn` reading `MemoryRootKind::Constant` rodata (`>= P4`) MUST pass.

use std::sync::Arc;

use body_ir::{
    AnalUnitId, BodyFlags, BodyIrBuilder, ContractBoundary as BodyBoundary, FunctionPhase,
    MemoryRootKind, SafetyLevel as BodySafety, SourceRange,
};
use fcu::{
    AnalUnit, ContractBoundary, DeclAttrBits, DeclFlags, DeclId, DeclKind, DeclMeta, DeclSigData,
    ExtraSlice, Fcu, FileId, MemoryEffect, ModuleId, OptDeclId, PackageId, PurityTier, SafetyLevel,
    StableDefHash128, StaticData, TermId, ThreadId, TypeRef, VerifyFlags, VerifyKey,
};
use fcu_verify::{FcuVerifyProvider, diag_code, verify_unit};
use semantic_pool::{ParamSpec, Sort, TermKey};

const SPAN: SourceRange = SourceRange { start: 1, end: 10 };

fn tr(ty: TermId) -> TypeRef {
    TypeRef::from_closed(ty)
}

fn alloc_decl(
    fcu: &Fcu,
    kind: DeclKind,
    name: &str,
    boundary: ContractBoundary,
    flags: DeclFlags,
) -> DeclId {
    let sym = fcu.pool.intern_sym(ThreadId::MAIN, name);
    fcu.decls.alloc_static_decl(DeclMeta {
        pkg: PackageId(0),
        kind,
        boundary,
        file: FileId(0),
        module: ModuleId(0),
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
    attrs: DeclAttrBits,
) -> TermId {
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
            safety_level: SafetyLevel::Safe,
            attrs,
        },
    );
    fn_ty
}

fn new_builder(decl: DeclId, boundary: BodyBoundary) -> BodyIrBuilder {
    BodyIrBuilder::new(
        AnalUnitId(AnalUnit::fn_verify(VerifyKey::Decl(decl)).pack_u64()),
        decl,
        FunctionPhase::Runtime,
        BodySafety::Safe,
        boundary,
        SPAN,
    )
}

fn publish_body(fcu: &Fcu, decl: DeclId, body: body_ir::BodyIr) {
    let h = fcu.body_store.insert(Arc::new(body));
    fcu.decls.bodies.set(decl.0, h);
}

fn diag_codes(fcu: &Fcu, decl: DeclId) -> Vec<u32> {
    let unit = AnalUnit::fn_verify(VerifyKey::Decl(decl));
    fcu.diags
        .sorted_diagnostics()
        .into_iter()
        .filter(|d| d.unit == unit)
        .filter_map(|d| d.code)
        .collect()
}

#[test]
fn issue_0182_writable_static_reads_rejected_in_pure_fn_while_const_passes() {
    let fcu = Fcu::new(1);
    let provider = FcuVerifyProvider::new();
    let ptr_i32 = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Pointer(TermId::I32));

    // `static var G: i32 = 10;` (DR-0016 mutable static: `IS_MUTABLE_STATIC` + `is_mut: true`).
    let static_g = alloc_decl(
        &fcu,
        DeclKind::Static,
        "G",
        ContractBoundary::Private,
        DeclFlags::IS_MUTABLE_STATIC,
    );
    let val_10 = TermId::I32;
    fcu.decls.statics.publish(
        static_g.0,
        StaticData {
            ty: TermId::I32,
            init: val_10,
            is_mut: true,
            volatile: false,
        },
    );

    // `static IMM: i32 = 10;` (DR-0016 pure immutable static: `!is_mut`, `!volatile`, pure `i32`).
    let static_imm = alloc_decl(
        &fcu,
        DeclKind::Static,
        "IMM",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    fcu.decls.statics.publish(
        static_imm.0,
        StaticData {
            ty: TermId::I32,
            init: val_10,
            is_mut: false,
            volatile: false,
        },
    );

    // `^attrs.mem.volatile static V: i32 = 10;`
    let static_v = alloc_decl(
        &fcu,
        DeclKind::Static,
        "V",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    fcu.decls.statics.publish(
        static_v.0,
        StaticData {
            ty: TermId::I32,
            init: val_10,
            is_mut: true,
            volatile: true,
        },
    );

    // ── Vector 1: `pure fn read_g_pure() -> i32 { G }` MUST fail with E7501 ──
    let read_g_pure = alloc_decl(
        &fcu,
        DeclKind::Function,
        "read_g_pure",
        ContractBoundary::Private,
        DeclFlags::IS_PURE,
    );
    publish_fn_sig(&fcu, read_g_pure, &[], TermId::I32, DeclAttrBits::empty());
    {
        let mut b = new_builder(read_g_pure, BodyBoundary::Private);
        b.header.flags |= BodyFlags::PURE;
        let addr = b.emit_static_address(static_g, tr(ptr_i32), SPAN);
        let val = b.emit_read_ptr(addr, tr(TermId::I32), SPAN);
        publish_body(&fcu, read_g_pure, b.finish(val));
    }
    {
        let mut pt = fcu.per_thread(ThreadId::MAIN);
        let _ = verify_unit(&mut pt, VerifyKey::Decl(read_g_pure), &provider);
    }
    assert!(
        diag_codes(&fcu, read_g_pure).contains(&diag_code::PURE_VIOLATION),
        "Vector 1 (`pure fn` reading initialized writable `static G`) MUST fail E7501, got: {:?}",
        diag_codes(&fcu, read_g_pure)
    );

    // ── Vector 2: non-pure `fn read_g() -> i32 { G }` achieves P3 + ReadOnly,
    //    and calling it from `pure fn caller_pure()` MUST fail with E7501 ─────
    let read_g = alloc_decl(
        &fcu,
        DeclKind::Function,
        "read_g",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    let read_g_ty = publish_fn_sig(&fcu, read_g, &[], TermId::I32, DeclAttrBits::empty());
    {
        let mut b = new_builder(read_g, BodyBoundary::Private);
        let addr = b.emit_static_address(static_g, tr(ptr_i32), SPAN);
        let val = b.emit_read_ptr(addr, tr(TermId::I32), SPAN);
        publish_body(&fcu, read_g, b.finish(val));
    }
    let read_g_sid = {
        let mut pt = fcu.per_thread(ThreadId::MAIN);
        verify_unit(&mut pt, VerifyKey::Decl(read_g), &provider)
            .expect("non-pure `fn read_g()` reading `static G` should verify")
    };
    let read_g_sum = fcu.summaries.get(read_g_sid).expect("published summary");
    assert_eq!(
        read_g_sum.purity_tier_enum(),
        PurityTier::P3,
        "non-pure static read MUST downgrade to P3 (never P4/P5)"
    );
    assert_eq!(read_g_sum.memory_effect_enum(), MemoryEffect::ReadOnly);

    let caller_pure = alloc_decl(
        &fcu,
        DeclKind::Function,
        "caller_pure",
        ContractBoundary::Private,
        DeclFlags::IS_PURE,
    );
    publish_fn_sig(&fcu, caller_pure, &[], TermId::I32, DeclAttrBits::empty());
    {
        let mut b = new_builder(caller_pure, BodyBoundary::Private);
        b.header.flags |= BodyFlags::PURE;
        let callee = b.emit_function(read_g, tr(read_g_ty), SPAN);
        let call = b.emit_call_simple(callee, &[], tr(TermId::I32), SPAN);
        publish_body(&fcu, caller_pure, b.finish(call));
    }
    {
        let mut pt = fcu.per_thread(ThreadId::MAIN);
        let _ = verify_unit(&mut pt, VerifyKey::Decl(caller_pure), &provider);
    }
    assert!(
        diag_codes(&fcu, caller_pure).contains(&diag_code::PURE_VIOLATION),
        "Vector 2 (`pure fn` calling helper reading `static G`) MUST fail E7501, got: {:?}",
        diag_codes(&fcu, caller_pure)
    );

    // ── Vector 3: `^attrs.purity.p4` reading `static G` MUST fail with E7501 ─
    let p4_read_g = alloc_decl(
        &fcu,
        DeclKind::Function,
        "p4_read_g",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    publish_fn_sig(&fcu, p4_read_g, &[], TermId::I32, DeclAttrBits::PURITY_P4);
    {
        let mut b = new_builder(p4_read_g, BodyBoundary::Private);
        let addr = b.emit_static_address(static_g, tr(ptr_i32), SPAN);
        let val = b.emit_read_ptr(addr, tr(TermId::I32), SPAN);
        publish_body(&fcu, p4_read_g, b.finish(val));
    }
    {
        let mut pt = fcu.per_thread(ThreadId::MAIN);
        let _ = verify_unit(&mut pt, VerifyKey::Decl(p4_read_g), &provider);
    }
    assert!(
        diag_codes(&fcu, p4_read_g).contains(&diag_code::PURE_VIOLATION),
        "Vector 3 (`^attrs.purity.p4` reading `static G`) MUST fail E7501, got: {:?}",
        diag_codes(&fcu, p4_read_g)
    );

    // ── Vector 4: `volatile` static read remains P0 + Unknown + clears NO_SYNC ─
    let read_v = alloc_decl(
        &fcu,
        DeclKind::Function,
        "read_v",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    publish_fn_sig(&fcu, read_v, &[], TermId::I32, DeclAttrBits::empty());
    {
        let mut b = new_builder(read_v, BodyBoundary::Private);
        let addr = b.emit_static_address(static_v, tr(ptr_i32), SPAN);
        let val = b.emit_read_ptr(addr, tr(TermId::I32), SPAN);
        publish_body(&fcu, read_v, b.finish(val));
    }
    let read_v_sid = {
        let mut pt = fcu.per_thread(ThreadId::MAIN);
        verify_unit(&mut pt, VerifyKey::Decl(read_v), &provider)
            .expect("non-pure volatile static read should verify")
    };
    let read_v_sum = fcu.summaries.get(read_v_sid).expect("published summary");
    assert_eq!(read_v_sum.purity_tier_enum(), PurityTier::P0);
    assert_eq!(read_v_sum.memory_effect_enum(), MemoryEffect::Unknown);
    assert!(!read_v_sum.flags.contains(VerifyFlags::NO_SYNC));

    // ── Positive 1: `pure fn read_const() -> i32 { C }` (`LitI64`) -> P5 PASS ─
    let read_const = alloc_decl(
        &fcu,
        DeclKind::Function,
        "read_const",
        ContractBoundary::Private,
        DeclFlags::IS_PURE,
    );
    publish_fn_sig(&fcu, read_const, &[], TermId::I32, DeclAttrBits::empty());
    {
        let mut b = new_builder(read_const, BodyBoundary::Private);
        b.header.flags |= BodyFlags::PURE;
        let c = b.emit_lit_i64(10, tr(TermId::I32), SPAN);
        publish_body(&fcu, read_const, b.finish(c));
    }
    let read_const_sid = {
        let mut pt = fcu.per_thread(ThreadId::MAIN);
        verify_unit(&mut pt, VerifyKey::Decl(read_const), &provider)
            .expect("Positive 1 (`pure fn` returning `const` literal) MUST pass")
    };
    let read_const_sum = fcu
        .summaries
        .get(read_const_sid)
        .expect("published summary");
    assert_eq!(read_const_sum.purity_tier_enum(), PurityTier::P5);
    assert_eq!(read_const_sum.memory_effect_enum(), MemoryEffect::None);
    assert!(diag_codes(&fcu, read_const).is_empty());

    // ── Positive 2: `pure fn read_rodata() -> i32` (`MemoryRootKind::Constant`) -> PASS ─
    let read_rodata = alloc_decl(
        &fcu,
        DeclKind::Function,
        "read_rodata",
        ContractBoundary::Private,
        DeclFlags::IS_PURE,
    );
    publish_fn_sig(&fcu, read_rodata, &[], TermId::I32, DeclAttrBits::empty());
    {
        let mut b = new_builder(read_rodata, BodyBoundary::Private);
        b.header.flags |= BodyFlags::PURE;
        let root = b.emit_memory_view_root(MemoryRootKind::Constant, tr(ptr_i32), SPAN);
        let val = b.emit_read_ptr(root, tr(TermId::I32), SPAN);
        publish_body(&fcu, read_rodata, b.finish(val));
    }
    let read_rodata_sid = {
        let mut pt = fcu.per_thread(ThreadId::MAIN);
        verify_unit(&mut pt, VerifyKey::Decl(read_rodata), &provider)
            .expect("Positive 2 (`pure fn` reading `MemoryRootKind::Constant`) MUST pass")
    };
    let read_rodata_sum = fcu
        .summaries
        .get(read_rodata_sid)
        .expect("published summary");
    assert!(
        (read_rodata_sum.purity_tier as u8) >= (PurityTier::P4 as u8),
        "MemoryRootKind::Constant read must achieve >= P4"
    );
    assert!(diag_codes(&fcu, read_rodata).is_empty());

    // ── Positive 3: `pure fn read_imm_pure() -> i32 { IMM }` (DR-0016 immutable static) -> P5 ─
    let read_imm_pure = alloc_decl(
        &fcu,
        DeclKind::Function,
        "read_imm_pure",
        ContractBoundary::Private,
        DeclFlags::IS_PURE,
    );
    publish_fn_sig(&fcu, read_imm_pure, &[], TermId::I32, DeclAttrBits::empty());
    {
        let mut b = new_builder(read_imm_pure, BodyBoundary::Private);
        b.header.flags |= BodyFlags::PURE;
        let addr = b.emit_static_address(static_imm, tr(ptr_i32), SPAN);
        let val = b.emit_read_ptr(addr, tr(TermId::I32), SPAN);
        publish_body(&fcu, read_imm_pure, b.finish(val));
    }
    let read_imm_sid = {
        let mut pt = fcu.per_thread(ThreadId::MAIN);
        verify_unit(&mut pt, VerifyKey::Decl(read_imm_pure), &provider)
            .expect("Positive 3 (`pure fn` reading pure immutable `static IMM`) MUST pass")
    };
    assert_eq!(
        fcu.summaries.get(read_imm_sid).unwrap().purity_tier_enum(),
        PurityTier::P5
    );

    // ── Vector 5: writing immutable `static IMM` MUST fail E7305 ──────────────
    let write_imm = alloc_decl(
        &fcu,
        DeclKind::Function,
        "write_imm",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    publish_fn_sig(&fcu, write_imm, &[], TermId::VOID, DeclAttrBits::empty());
    {
        let mut b = new_builder(write_imm, BodyBoundary::Private);
        let addr = b.emit_static_address(static_imm, tr(ptr_i32), SPAN);
        let v = b.emit_lit_i64(42, tr(TermId::I32), SPAN);
        let st = b.emit_write_ptr(addr, v, tr(TermId::VOID), SPAN);
        publish_body(&fcu, write_imm, b.finish(st));
    }
    {
        let mut pt = fcu.per_thread(ThreadId::MAIN);
        let _ = verify_unit(&mut pt, VerifyKey::Decl(write_imm), &provider);
    }
    assert!(
        diag_codes(&fcu, write_imm).contains(&diag_code::LOCAL_REACHABILITY_VIOLATION),
        "Vector 5 (mutating immutable `static IMM`) MUST fail E7305, got: {:?}",
        diag_codes(&fcu, write_imm)
    );
}
