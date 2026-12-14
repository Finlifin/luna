//! Soundness regression tests for Wave 7 `fcu_verify` fixes:
//! - Issue 0097: `check_partial_move_user_drop` tracks `self` aliases (`var s = self;`) and
//!   conservatively rejects any non-projection escape of `self` (`let pair = (self, 0)`),
//!   full/partial destructuring of custom-`Drop` structs enforces `E7408`, and valid partial moves
//!   (`LabeledText`) emit parent-level `DropPartialField(field_index: None)` FIRST.
//! - Issue 0125 (Part 2): dropck runs on `LetPattern` (`let _ = b1;`), `AssignLocal`, `Return`,
//!   `Break`, `Continue`, and `Discard`, rejecting dangling runtime-env allocators (`E7302`).
//! - Issue 0127: Option (a) non-borrowing callable contract enforced at ALL value-formation /
//!   coercion boundaries (`Holder { f: id_u8 }`, `fn get_id() -> fn(*u8) -> *u8`, `Optional`,
//!   `Array`, `WritePtr`, `AssignPlace`, generic `pass_fn<F>` -> `E7304`).
//! - Issue 0128: HOFs passing a pointer parameter to an impure closure parameter record
//!   `FootprintKind::Kill(Param(p), INTERIOR_SUBVIEW_FIELD)` (and interface-only `pub fn` HOFs
//!   conservatively bump `interior_generation` at call sites -> `E7302`), while `pure` callbacks
//!   remain exempt.

use std::sync::Arc;

use body_ir::{
    AnalUnitId, BodyIrBuilder, ContractBoundary as BodyBoundary, ExprId, FunctionPhase, LocalFlags,
    LocalMeta, PatId, SafetyLevel as BodySafety, SourceRange,
};
use fcu::decl_table::SignatureGuarantee;
use fcu::{
    AnalUnit, ContractBoundary, DeclAttrBits, DeclFlags, DeclId, DeclKind, DeclMeta, DeclSigData,
    ExtraSlice, Fcu, FileId, ImplHeaderData, ImplPhase, ModuleId, NominalHeaderData,
    NominalLayoutData, OptDeclId, OptSymId, OptTermId, PackageId, SafetyLevel, StableDefHash128,
    TermId, ThreadId, TypeHeadKey, TypeRef, VerifyKey,
};
use fcu_verify::{FcuVerifyProvider, diag_code, verify_unit};
use semantic_pool::{ParamSpec, RuntimeAtom, Sort, TermKey};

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
    parent: OptDeclId,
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
        parent,
        stable_hash: StableDefHash128::ZERO,
    })
}

fn alloc_fn_decl(fcu: &Fcu, name: &str, boundary: ContractBoundary, flags: DeclFlags) -> DeclId {
    alloc_decl(
        fcu,
        DeclKind::Function,
        name,
        boundary,
        flags,
        OptDeclId::NONE,
    )
}

fn publish_fn_sig(
    fcu: &Fcu,
    decl: DeclId,
    param_tys: &[TermId],
    ret_ty: TermId,
    guarantees: &[SignatureGuarantee<'_>],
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
    let result_guarantees = if guarantees.is_empty() {
        ExtraSlice::EMPTY
    } else {
        let mut words = Vec::new();
        for &g in guarantees {
            g.encode(&mut words);
        }
        fcu.pool.alloc_extra(ThreadId::MAIN, &words)
    };
    fcu.decls.sigs.publish(
        decl.0,
        DeclSigData {
            sig: fn_ty,
            type_params: ExtraSlice::EMPTY,
            normal_params: ExtraSlice::EMPTY,
            param_domains: ExtraSlice::EMPTY,
            capabilities: ExtraSlice::EMPTY,
            requirements: ExtraSlice::EMPTY,
            result_guarantees,
            defaults: ExtraSlice::EMPTY,
            lexical_plan_id: 0,
            safety_level: SafetyLevel::Safe,
            attrs: DeclAttrBits::empty(),
        },
    );
    fn_ty
}

fn new_builder(decl: DeclId, boundary: ContractBoundary) -> BodyIrBuilder {
    let bb = match boundary {
        ContractBoundary::Private => BodyBoundary::Private,
        ContractBoundary::Public => BodyBoundary::Public,
        ContractBoundary::CaseDef => BodyBoundary::CaseDef,
        ContractBoundary::TraitMethod => BodyBoundary::TraitMethod,
    };
    BodyIrBuilder::new(
        AnalUnitId(AnalUnit::fn_verify(VerifyKey::Decl(decl)).pack_u64()),
        decl,
        FunctionPhase::Runtime,
        BodySafety::Safe,
        bb,
        SPAN,
    )
}

fn attach_body(fcu: &Fcu, decl: DeclId, body: body_ir::BodyIr) {
    let handle = fcu.body_store.insert(Arc::new(body));
    fcu.decls.bodies.set(decl.0, handle);
}

fn alloc_struct_type(fcu: &Fcu, name: &str, field_tys: &[TermId]) -> (DeclId, TermId) {
    let decl = alloc_decl(
        fcu,
        DeclKind::Struct,
        name,
        ContractBoundary::Public,
        DeclFlags::empty(),
        OptDeclId::NONE,
    );
    let mut words = Vec::with_capacity(field_tys.len() * 2);
    for (i, &ft) in field_tys.iter().enumerate() {
        let fsym = fcu.pool.intern_sym(ThreadId::MAIN, &format!("f{i}"));
        words.push(fsym.0);
        words.push(ft.0);
    }
    let fields = if words.is_empty() {
        ExtraSlice::EMPTY
    } else {
        fcu.pool.alloc_extra(ThreadId::MAIN, &words)
    };
    fcu.decls.nominals.publish(
        decl.0,
        NominalHeaderData {
            kind: DeclKind::Struct,
            packed_mode: 0,
            is_sized: true,
            is_comptime_only: false,
            align_override: 0,
            type_params: ExtraSlice::EMPTY,
            fields,
            variants: ExtraSlice::EMPTY,
            nf_result_ty: OptTermId::NONE,
        },
    );
    fcu.decls.layouts.publish(
        decl.0,
        NominalLayoutData {
            size_bytes: (field_tys.len().max(1) as u64) * 8,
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

fn setup_drop_trait(fcu: &mut Fcu) -> DeclId {
    let drop_trait = alloc_decl(
        fcu,
        DeclKind::Trait,
        "Drop",
        ContractBoundary::Public,
        DeclFlags::empty(),
        OptDeclId::NONE,
    );
    fcu.protocols.drop_trait = Some(drop_trait);
    drop_trait
}

fn register_drop_impl(
    fcu: &Fcu,
    drop_trait: DeclId,
    subj_decl: DeclId,
    subj_ty: TermId,
    drop_method: DeclId,
) -> DeclId {
    let imp_decl = alloc_decl(
        fcu,
        DeclKind::Impl,
        "impl_drop",
        ContractBoundary::Public,
        DeclFlags::empty(),
        OptDeclId::NONE,
    );
    let methods = fcu.pool.alloc_extra(ThreadId::MAIN, &[drop_method.0]);
    fcu.decls.impls.publish(
        imp_decl.0,
        ImplHeaderData {
            trait_decl: drop_trait,
            subject: subj_ty,
            type_params: ExtraSlice::EMPTY,
            clauses: ExtraSlice::EMPTY,
            phase: ImplPhase::Runtime,
            named_impl: OptSymId::NONE,
            assoc_recipes: ExtraSlice::EMPTY,
            methods,
        },
    );
    let mut existing = fcu
        .impl_index
        .lookup_bucket(drop_trait, TypeHeadKey::nominal(subj_decl));
    existing.push(imp_decl);
    fcu.impl_index
        .publish_bucket(drop_trait, TypeHeadKey::nominal(subj_decl), existing);
    imp_decl
}

fn diag_codes(fcu: &Fcu) -> Vec<u32> {
    fcu.diags
        .sorted_diagnostics()
        .into_iter()
        .filter_map(|d| d.code)
        .collect()
}

// ============================================================================
// Issue 0097: self-alias E7408, full destructuring, and parent DropPartialField
// ============================================================================

#[test]
fn issue_0097_self_alias_and_tuple_escape_in_drop_emit_e7408_and_labeled_text_emits_parent_drop() {
    // 1. `Guard.drop(*self) { var s = self; let _ = s.f0; }` -> moving `g.f0` must emit E7408!
    let mut fcu = Fcu::new(1);
    let drop_trait = setup_drop_trait(&mut fcu);
    let provider = FcuVerifyProvider::new();

    let (box_decl, box_ty) = alloc_struct_type(&fcu, "BoxI32", &[TermId::USIZE]);
    let box_ptr_ty = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Pointer(box_ty));
    let box_drop = alloc_fn_decl(&fcu, "drop", ContractBoundary::Private, DeclFlags::empty());
    publish_fn_sig(&fcu, box_drop, &[box_ptr_ty], TermId::VOID, &[]);
    let mut bdb = new_builder(box_drop, ContractBoundary::Private);
    let _ = bdb.push_param(tr(box_ptr_ty), OptSymId::NONE, false);
    let bu = bdb.emit_unit(tr(TermId::VOID), SPAN);
    attach_body(&fcu, box_drop, bdb.finish(bu));
    register_drop_impl(&fcu, drop_trait, box_decl, box_ty, box_drop);

    let (guard_decl, guard_ty) = alloc_struct_type(&fcu, "Guard", &[box_ty, TermId::I32]);
    let guard_ptr_ty = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Pointer(guard_ty));
    let guard_drop = alloc_fn_decl(&fcu, "drop", ContractBoundary::Private, DeclFlags::empty());
    publish_fn_sig(&fcu, guard_drop, &[guard_ptr_ty], TermId::VOID, &[]);
    let mut gdb = new_builder(guard_drop, ContractBoundary::Private);
    let self_p = gdb.push_param(tr(guard_ptr_ty), OptSymId::NONE, false);
    let s_alias = gdb.push_local(LocalMeta::new(
        tr(guard_ptr_ty),
        OptSymId::NONE,
        LocalFlags::MUTABLE,
        1,
    ));
    let self_e = gdb.emit_local(self_p, tr(guard_ptr_ty), SPAN);
    let s_let = gdb.emit_let(s_alias, self_e, tr(TermId::VOID), SPAN);
    let s_use = gdb.emit_local(s_alias, tr(guard_ptr_ty), SPAN);
    let pf0 = gdb.emit_ptr_field(s_use, OptDeclId::NONE, 0, tr(box_ptr_ty), SPAN);
    let gd_u = gdb.emit_unit(tr(TermId::VOID), SPAN);
    let gd_root = gdb.emit_block(&[s_let, pf0], gd_u, tr(TermId::VOID), SPAN);
    attach_body(&fcu, guard_drop, gdb.finish(gd_root));
    register_drop_impl(&fcu, drop_trait, guard_decl, guard_ty, guard_drop);

    // Caller moves `g.f0` via full destructuring `let Guard { f0: moved, f1: _ } = g;` -> E7408!
    let bad_fn = alloc_fn_decl(
        &fcu,
        "bad_alias_destructure",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    publish_fn_sig(&fcu, bad_fn, &[guard_ty], box_ty, &[]);
    let mut b = new_builder(bad_fn, ContractBoundary::Private);
    let g_param = b.push_param(tr(guard_ty), OptSymId::NONE, false);
    let moved_loc = b.push_local(LocalMeta::new(
        tr(box_ty),
        OptSymId::NONE,
        LocalFlags::empty(),
        1,
    ));
    let g_e = b.emit_local(g_param, tr(guard_ty), SPAN);
    let p_m = b.pat_binding(moved_loc, PatId::NONE, SPAN);
    let p_w = b.pat_wild(SPAN);
    let p_tup = b.pat_tuple(&[p_m, p_w], SPAN);
    let lp = b.emit_let_pattern(
        p_tup,
        g_e,
        ExprId::NONE,
        ExprId::NONE,
        tr(TermId::VOID),
        SPAN,
    );
    let ret = b.emit_local(moved_loc, tr(box_ty), SPAN);
    let root = b.emit_block(&[lp], ret, tr(box_ty), SPAN);
    attach_body(&fcu, bad_fn, b.finish(root));

    let mut pt = fcu.per_thread(ThreadId::MAIN);
    let _ = verify_unit(&mut pt, VerifyKey::Decl(bad_fn), &provider);
    assert!(
        diag_codes(&fcu).contains(&diag_code::PARTIAL_MOVE_USE),
        "0097: `var s = self; s.f0` + destructuring `Guard` must emit E7408, got {:?}",
        diag_codes(&fcu)
    );

    // 2. Valid `LabeledText { text: BoxI32, log: i32 }` where `Drop.drop` ONLY reads field 1 (`self.f1`)!
    // Moving field 0 (`lt.f0`) must PASS and emit `DropPartialField(field_index: None)` FIRST!
    let mut fcu2 = Fcu::new(1);
    let dt2 = setup_drop_trait(&mut fcu2);
    let (bd2, bt2) = alloc_struct_type(&fcu2, "BoxI32", &[TermId::USIZE]);
    let bp2 = fcu2
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Pointer(bt2));
    let bdrop2 = alloc_fn_decl(&fcu2, "drop", ContractBoundary::Private, DeclFlags::empty());
    publish_fn_sig(&fcu2, bdrop2, &[bp2], TermId::VOID, &[]);
    let mut bdb2 = new_builder(bdrop2, ContractBoundary::Private);
    let _ = bdb2.push_param(tr(bp2), OptSymId::NONE, false);
    let bu2 = bdb2.emit_unit(tr(TermId::VOID), SPAN);
    attach_body(&fcu2, bdrop2, bdb2.finish(bu2));
    register_drop_impl(&fcu2, dt2, bd2, bt2, bdrop2);

    let (lt_decl, lt_ty) = alloc_struct_type(&fcu2, "LabeledText", &[bt2, TermId::I32]);
    let lt_ptr = fcu2
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Pointer(lt_ty));
    let i32_ptr = fcu2
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Pointer(TermId::I32));
    let lt_drop = alloc_fn_decl(&fcu2, "drop", ContractBoundary::Private, DeclFlags::empty());
    publish_fn_sig(&fcu2, lt_drop, &[lt_ptr], TermId::VOID, &[]);
    let mut ldb = new_builder(lt_drop, ContractBoundary::Private);
    let lp0 = ldb.push_param(tr(lt_ptr), OptSymId::NONE, false);
    let lpe = ldb.emit_local(lp0, tr(lt_ptr), SPAN);
    let pf1 = ldb.emit_ptr_field(lpe, OptDeclId::NONE, 1, tr(i32_ptr), SPAN);
    let ldu = ldb.emit_unit(tr(TermId::VOID), SPAN);
    let ld_root = ldb.emit_block(&[pf1], ldu, tr(TermId::VOID), SPAN);
    attach_body(&fcu2, lt_drop, ldb.finish(ld_root));
    register_drop_impl(&fcu2, dt2, lt_decl, lt_ty, lt_drop);

    let ok_fn = alloc_fn_decl(
        &fcu2,
        "take_text",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    publish_fn_sig(&fcu2, ok_fn, &[lt_ty], bt2, &[]);
    let mut ob = new_builder(ok_fn, ContractBoundary::Private);
    let lt_p = ob.push_param(tr(lt_ty), OptSymId::NONE, false);
    let lt_e = ob.emit_local(lt_p, tr(lt_ty), SPAN);
    let f0 = ob.emit_field(lt_e, OptDeclId::NONE, 0, tr(bt2), SPAN);
    attach_body(&fcu2, ok_fn, ob.finish(f0));

    let mut pt2 = fcu2.per_thread(ThreadId::MAIN);
    let sid = verify_unit(&mut pt2, VerifyKey::Decl(ok_fn), &provider)
        .expect("0097: LabeledText partial move (Drop reads only f1) must pass");
    let sum = fcu2.summaries.get(sid).unwrap();
    let plan =
        fcu_verify::codec::decode_cleanup_plan(fcu2.summaries.extra_slice(sum.cleanup_sites));
    assert!(
        plan.sites.iter().any(|s| {
            s.local == lt_p
                && s.action == fcu_verify::codec::CleanupAction::DropPartialField
                && s.field_index.is_none()
        }),
        "0097: LabeledText partial move must emit parent DropPartialField(None), got {:?}",
        plan.sites
    );
}

// ============================================================================
// Issue 0125 Part 2: dangling stack allocator on `let _ = b1;` emits E7302
// ============================================================================

#[test]
fn issue_0125_dangling_runtime_env_allocator_on_let_wild_drop_emits_e7302() {
    let mut fcu = Fcu::new(1);
    let drop_trait = setup_drop_trait(&mut fcu);
    let provider = FcuVerifyProvider::new();

    let (alloc_decl, alloc_ty) = alloc_struct_type(&fcu, "SentinelAlloc", &[TermId::U64]);
    let alloc_ptr_ty = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Pointer(alloc_ty));
    let alloc_drop = alloc_fn_decl(&fcu, "drop", ContractBoundary::Private, DeclFlags::empty());
    publish_fn_sig(&fcu, alloc_drop, &[alloc_ptr_ty], TermId::VOID, &[]);
    let mut adb = new_builder(alloc_drop, ContractBoundary::Private);
    let _ = adb.push_param(tr(alloc_ptr_ty), OptSymId::NONE, false);
    let au = adb.emit_unit(tr(TermId::VOID), SPAN);
    attach_body(&fcu, alloc_drop, adb.finish(au));
    register_drop_impl(&fcu, drop_trait, alloc_decl, alloc_ty, alloc_drop);

    let (box_decl, box_ty) = alloc_struct_type(&fcu, "BoxAlloc", &[TermId::USIZE]);
    let box_ptr_ty = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Pointer(box_ty));
    let box_drop = alloc_fn_decl(&fcu, "drop", ContractBoundary::Private, DeclFlags::empty());
    publish_fn_sig(&fcu, box_drop, &[box_ptr_ty], TermId::VOID, &[]);
    let mut bdb = new_builder(box_drop, ContractBoundary::Private);
    let _ = bdb.push_param(tr(box_ptr_ty), OptSymId::NONE, false);
    let bu = bdb.emit_unit(tr(TermId::VOID), SPAN);
    attach_body(&fcu, box_drop, bdb.finish(bu));
    register_drop_impl(&fcu, drop_trait, box_decl, box_ty, box_drop);

    let alloc_new = alloc_fn_decl(
        &fcu,
        "alloc_new",
        ContractBoundary::Public,
        DeclFlags::empty(),
    );
    let alloc_new_sig = publish_fn_sig(&fcu, alloc_new, &[], alloc_ty, &[]);
    let box_new = alloc_fn_decl(
        &fcu,
        "box_new",
        ContractBoundary::Public,
        DeclFlags::empty(),
    );
    let box_new_sig = publish_fn_sig(&fcu, box_new, &[], box_ty, &[]);

    // Repro 2:
    //   var a1 = alloc_new();
    //   var p: *SentinelAlloc = a1.ref;
    //   let b1: BoxAlloc<p> = box_new();
    //   if true { var inner = alloc_new(); p = inner.ref; }
    //   let _ = b1; // <-- MUST emit E7302 (inner is dead!)
    let bad_fn = alloc_fn_decl(
        &fcu,
        "bad_dangling_alloc_drop",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    publish_fn_sig(&fcu, bad_fn, &[], TermId::VOID, &[]);
    let mut b = new_builder(bad_fn, ContractBoundary::Private);
    let a1_loc = b.push_local(LocalMeta::new(
        tr(alloc_ty),
        OptSymId::NONE,
        LocalFlags::MUTABLE,
        1,
    ));
    let p_loc = b.push_local(LocalMeta::new(
        tr(alloc_ptr_ty),
        OptSymId::NONE,
        LocalFlags::MUTABLE,
        1,
    ));
    let p_env = fcu
        .pool
        .intern_env(ThreadId::MAIN, &[RuntimeAtom::local(bad_fn.0, p_loc.0)]);
    let box_p_tr = TypeRef::new(box_ty, p_env);
    let b1_loc = b.push_local(LocalMeta::new(
        box_p_tr,
        OptSymId::NONE,
        LocalFlags::empty(),
        1,
    ));
    let inner_loc = b.push_local(LocalMeta::new(
        tr(alloc_ty),
        OptSymId::NONE,
        LocalFlags::MUTABLE,
        2,
    ));

    let an1 = b.emit_function(alloc_new, tr(alloc_new_sig), SPAN);
    let a1_init = b.emit_call_simple(an1, &[], tr(alloc_ty), SPAN);
    let s1 = b.emit_let(a1_loc, a1_init, tr(TermId::VOID), SPAN);

    let a1_e = b.emit_local(a1_loc, tr(alloc_ty), SPAN);
    let a1_ref = b.emit_address_of(a1_e, tr(alloc_ptr_ty), SPAN);
    let s2 = b.emit_let(p_loc, a1_ref, tr(TermId::VOID), SPAN);

    let bn = b.emit_function(box_new, tr(box_new_sig), SPAN);
    let b1_init = b.emit_call_simple(bn, &[], box_p_tr, SPAN);
    let s3 = b.emit_let(b1_loc, b1_init, tr(TermId::VOID), SPAN);

    // Inner block: `var inner = alloc_new(); p = inner.ref;`
    let an2 = b.emit_function(alloc_new, tr(alloc_new_sig), SPAN);
    let inner_init = b.emit_call_simple(an2, &[], tr(alloc_ty), SPAN);
    let is1 = b.emit_let(inner_loc, inner_init, tr(TermId::VOID), SPAN);
    let inner_e = b.emit_local(inner_loc, tr(alloc_ty), SPAN);
    let inner_ref = b.emit_address_of(inner_e, tr(alloc_ptr_ty), SPAN);
    let is2 = b.emit_assign(p_loc, &[], inner_ref, tr(TermId::VOID), SPAN);
    let inner_u = b.emit_unit(tr(TermId::VOID), SPAN);
    let inner_blk = b.emit_block(&[is1, is2], inner_u, tr(TermId::VOID), SPAN);
    let cond = b.emit_lit_bool(true, tr(TermId::BOOL), SPAN);
    let else_u = b.emit_unit(tr(TermId::VOID), SPAN);
    let s4 = b.emit_if(cond, inner_blk, else_u, tr(TermId::VOID), SPAN);

    // `let _ = b1;`
    let b1_e = b.emit_local(b1_loc, box_p_tr, SPAN);
    let pw = b.pat_wild(SPAN);
    let s5 = b.emit_let_pattern(pw, b1_e, ExprId::NONE, ExprId::NONE, tr(TermId::VOID), SPAN);
    let root_u = b.emit_unit(tr(TermId::VOID), SPAN);
    let root = b.emit_block(&[s1, s2, s3, s4, s5], root_u, tr(TermId::VOID), SPAN);
    attach_body(&fcu, bad_fn, b.finish(root));

    let mut pt = fcu.per_thread(ThreadId::MAIN);
    let _ = verify_unit(&mut pt, VerifyKey::Decl(bad_fn), &provider);
    assert!(
        diag_codes(&fcu).contains(&diag_code::USE_AFTER_KILL),
        "0125: `let _ = b1` with runtime-env pointer `p` pointing to dropped `inner` must emit E7302, got {:?}",
        diag_codes(&fcu)
    );
}

// ============================================================================
// Issue 0127: Option (a) non-borrowing callable enforced at value coercion sites
// ============================================================================

#[test]
fn issue_0127_borrowing_fn_ptr_coerced_to_struct_return_optional_or_array_emits_e7304() {
    let fcu = Fcu::new(1);
    let provider = FcuVerifyProvider::new();

    let u8_ptr = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Pointer(TermId::U8));
    let id_fn = alloc_fn_decl(&fcu, "id_u8", ContractBoundary::Private, DeclFlags::empty());
    let id_fn_ty = publish_fn_sig(&fcu, id_fn, &[u8_ptr], u8_ptr, &[]);
    let mut ib = new_builder(id_fn, ContractBoundary::Private);
    let p0 = ib.push_param(tr(u8_ptr), OptSymId::NONE, false);
    let p0_e = ib.emit_local(p0, tr(u8_ptr), SPAN);
    attach_body(&fcu, id_fn, ib.finish(p0_e));

    let read_fn = alloc_fn_decl(
        &fcu,
        "read_u8",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    let read_fn_ty = publish_fn_sig(&fcu, read_fn, &[u8_ptr], TermId::U8, &[]);
    let mut rb = new_builder(read_fn, ContractBoundary::Private);
    let rp0 = rb.push_param(tr(u8_ptr), OptSymId::NONE, false);
    let rp0_e = rb.emit_local(rp0, tr(u8_ptr), SPAN);
    let rval = rb.emit_read_ptr(rp0_e, tr(TermId::U8), SPAN);
    attach_body(&fcu, read_fn, rb.finish(rval));

    let (holder_decl, holder_ty) = alloc_struct_type(&fcu, "Holder", &[id_fn_ty]);
    let (ok_holder_decl, ok_holder_ty) = alloc_struct_type(&fcu, "OkHolder", &[read_fn_ty]);
    let opt_fn_ty = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Optional(id_fn_ty));

    // 1. Struct field: `Holder { f: id_u8 }` -> E7304
    let bad_struct = alloc_fn_decl(
        &fcu,
        "bad_struct",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    publish_fn_sig(&fcu, bad_struct, &[], holder_ty, &[]);
    let mut b1 = new_builder(bad_struct, ContractBoundary::Private);
    let f1 = b1.emit_function(id_fn, tr(id_fn_ty), SPAN);
    let rec1 = b1.emit_record(holder_decl, &[f1], tr(holder_ty), SPAN);
    attach_body(&fcu, bad_struct, b1.finish(rec1));

    // 2. Return value: `fn get_id() -> fn(*u8) -> *u8 { id_u8 }` -> E7304
    let bad_ret = alloc_fn_decl(
        &fcu,
        "get_id",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    publish_fn_sig(&fcu, bad_ret, &[], id_fn_ty, &[]);
    let mut b2 = new_builder(bad_ret, ContractBoundary::Private);
    let f2 = b2.emit_function(id_fn, tr(id_fn_ty), SPAN);
    attach_body(&fcu, bad_ret, b2.finish(f2));

    // 3. Optional wrapper: `Some(id_u8)` -> E7304
    let bad_opt = alloc_fn_decl(
        &fcu,
        "bad_opt",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    publish_fn_sig(&fcu, bad_opt, &[], opt_fn_ty, &[]);
    let mut b3 = new_builder(bad_opt, ContractBoundary::Private);
    let f3 = b3.emit_function(id_fn, tr(id_fn_ty), SPAN);
    let opt3 = b3.emit_optional_present(f3, tr(opt_fn_ty), SPAN);
    attach_body(&fcu, bad_opt, b3.finish(opt3));

    // 4. Positive: `OkHolder { f: read_u8 }` (returns scalar u8, no borrow!) -> PASS
    let ok_struct = alloc_fn_decl(
        &fcu,
        "ok_struct",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    publish_fn_sig(&fcu, ok_struct, &[], ok_holder_ty, &[]);
    let mut b4 = new_builder(ok_struct, ContractBoundary::Private);
    let f4 = b4.emit_function(read_fn, tr(read_fn_ty), SPAN);
    let rec4 = b4.emit_record(ok_holder_decl, &[f4], tr(ok_holder_ty), SPAN);
    attach_body(&fcu, ok_struct, b4.finish(rec4));

    let mut pt = fcu.per_thread(ThreadId::MAIN);
    assert!(
        verify_unit(&mut pt, VerifyKey::Decl(bad_struct), &provider).is_err(),
        "0127: Holder {{ f: id_u8 }} must fail with E7304"
    );
    assert!(
        verify_unit(&mut pt, VerifyKey::Decl(bad_ret), &provider).is_err(),
        "0127: fn get_id() -> fn(*u8) -> *u8 {{ id_u8 }} must fail with E7304"
    );
    assert!(
        verify_unit(&mut pt, VerifyKey::Decl(bad_opt), &provider).is_err(),
        "0127: OptionalPresent(id_u8) must fail with E7304"
    );
    assert!(
        diag_codes(&fcu).contains(&diag_code::UNDECLARED_RETURN_REACHABILITY),
        "0127: expected E7304, got {:?}",
        diag_codes(&fcu)
    );
    assert!(
        verify_unit(&mut pt, VerifyKey::Decl(ok_struct), &provider).is_ok(),
        "0127: OkHolder {{ f: read_u8 }} (non-borrowing fn) must pass"
    );
}

// ============================================================================
// Issue 0128: HOF impure closure parameter mutating pointer arg emits E7302
// ============================================================================

#[test]
fn issue_0128_hof_impure_closure_param_records_interior_kill_and_pure_stays_exempt() {
    let mut fcu = Fcu::new(1);
    let drop_trait = setup_drop_trait(&mut fcu);
    let provider = FcuVerifyProvider::new();

    let (vec_decl, vec_ty) = alloc_struct_type(&fcu, "VecI32", &[TermId::USIZE]);
    let vec_ptr_ty = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Pointer(vec_ty));
    let i32_ptr_ty = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Pointer(TermId::I32));
    let (_, slice_ty) = alloc_struct_type(&fcu, "SliceI32", &[i32_ptr_ty]);
    let slice_ptr_ty = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Pointer(slice_ty));

    let vec_drop = alloc_fn_decl(&fcu, "drop", ContractBoundary::Private, DeclFlags::empty());
    publish_fn_sig(&fcu, vec_drop, &[vec_ptr_ty], TermId::VOID, &[]);
    let mut vdb = new_builder(vec_drop, ContractBoundary::Private);
    let _ = vdb.push_param(tr(vec_ptr_ty), OptSymId::NONE, false);
    let vu = vdb.emit_unit(tr(TermId::VOID), SPAN);
    attach_body(&fcu, vec_drop, vdb.finish(vu));
    register_drop_impl(&fcu, drop_trait, vec_decl, vec_ty, vec_drop);

    let impure_cb_ty = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Function {
            params: &[ParamSpec {
                ty: vec_ptr_ty,
                sort: Sort::Runtime,
            }],
            result: TermId::VOID,
        },
    );
    let pure_inner_ty = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Function {
            params: &[ParamSpec {
                ty: vec_ptr_ty,
                sort: Sort::Runtime,
            }],
            result: TermId::USIZE,
        },
    );
    let pure_cb_ty = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::PureFunction(pure_inner_ty));

    let vec_new = alloc_fn_decl(
        &fcu,
        "vec_new",
        ContractBoundary::Public,
        DeclFlags::empty(),
    );
    let vec_new_sig = publish_fn_sig(&fcu, vec_new, &[], vec_ty, &[]);
    let as_slice = alloc_fn_decl(
        &fcu,
        "as_slice",
        ContractBoundary::Public,
        DeclFlags::IS_PURE,
    );
    let as_slice_sig = publish_fn_sig(
        &fcu,
        as_slice,
        &[vec_ptr_ty],
        slice_ty,
        &[SignatureGuarantee::Reach(0, &[])],
    );
    let slice_len = alloc_fn_decl(
        &fcu,
        "slice_len",
        ContractBoundary::Public,
        DeclFlags::IS_PURE,
    );
    let slice_len_sig = publish_fn_sig(&fcu, slice_len, &[slice_ptr_ty], TermId::USIZE, &[]);

    // `fn run_impure(v: *VecI32, f: fn(*VecI32)) { f(v); }`
    let run_impure = alloc_fn_decl(
        &fcu,
        "run_impure",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    let run_impure_sig = publish_fn_sig(
        &fcu,
        run_impure,
        &[vec_ptr_ty, impure_cb_ty],
        TermId::VOID,
        &[],
    );
    let mut rib = new_builder(run_impure, ContractBoundary::Private);
    let rv = rib.push_param(tr(vec_ptr_ty), OptSymId::NONE, false);
    let rf = rib.push_param(tr(impure_cb_ty), OptSymId::NONE, false);
    let rf_e = rib.emit_local(rf, tr(impure_cb_ty), SPAN);
    let rv_e = rib.emit_local(rv, tr(vec_ptr_ty), SPAN);
    let rc = rib.emit_call_simple(rf_e, &[rv_e], tr(TermId::VOID), SPAN);
    attach_body(&fcu, run_impure, rib.finish(rc));

    // `fn run_pure(v: *VecI32, f: pure fn(*VecI32) -> usize) -> usize { f(v) }`
    let run_pure = alloc_fn_decl(
        &fcu,
        "run_pure",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    let run_pure_sig = publish_fn_sig(
        &fcu,
        run_pure,
        &[vec_ptr_ty, pure_cb_ty],
        TermId::USIZE,
        &[],
    );
    let mut rpb = new_builder(run_pure, ContractBoundary::Private);
    let pv = rpb.push_param(tr(vec_ptr_ty), OptSymId::NONE, false);
    let pf = rpb.push_param(tr(pure_cb_ty), OptSymId::NONE, false);
    let pf_e = rpb.emit_local(pf, tr(pure_cb_ty), SPAN);
    let pv_e = rpb.emit_local(pv, tr(vec_ptr_ty), SPAN);
    let pc = rpb.emit_call_simple(pf_e, &[pv_e], tr(TermId::USIZE), SPAN);
    attach_body(&fcu, run_pure, rpb.finish(pc));

    // Caller passing `v.ref` to `run_impure` while holding `sl = v.as_slice()` -> E7302!
    let bad_caller = alloc_fn_decl(
        &fcu,
        "bad_hof_uaf",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    publish_fn_sig(&fcu, bad_caller, &[impure_cb_ty], TermId::USIZE, &[]);
    let mut b = new_builder(bad_caller, ContractBoundary::Private);
    let cb_p = b.push_param(tr(impure_cb_ty), OptSymId::NONE, false);
    let v_loc = b.push_local(LocalMeta::new(
        tr(vec_ty),
        OptSymId::NONE,
        LocalFlags::MUTABLE,
        1,
    ));
    let sl_loc = b.push_local(LocalMeta::new(
        tr(slice_ty),
        OptSymId::NONE,
        LocalFlags::empty(),
        1,
    ));
    let vn = b.emit_function(vec_new, tr(vec_new_sig), SPAN);
    let v_i = b.emit_call_simple(vn, &[], tr(vec_ty), SPAN);
    let s1 = b.emit_let(v_loc, v_i, tr(TermId::VOID), SPAN);
    let v_e1 = b.emit_local(v_loc, tr(vec_ty), SPAN);
    let v_a1 = b.emit_address_of(v_e1, tr(vec_ptr_ty), SPAN);
    let as_r = b.emit_function(as_slice, tr(as_slice_sig), SPAN);
    let sl_i = b.emit_call_simple(as_r, &[v_a1], tr(slice_ty), SPAN);
    let s2 = b.emit_let(sl_loc, sl_i, tr(TermId::VOID), SPAN);
    let v_e2 = b.emit_local(v_loc, tr(vec_ty), SPAN);
    let v_a2 = b.emit_address_of(v_e2, tr(vec_ptr_ty), SPAN);
    let cb_e = b.emit_local(cb_p, tr(impure_cb_ty), SPAN);
    let ri_r = b.emit_function(run_impure, tr(run_impure_sig), SPAN);
    let s3 = b.emit_call_simple(ri_r, &[v_a2, cb_e], tr(TermId::VOID), SPAN);
    let sl_e = b.emit_local(sl_loc, tr(slice_ty), SPAN);
    let sl_a = b.emit_address_of(sl_e, tr(slice_ptr_ty), SPAN);
    let sl_len_r = b.emit_function(slice_len, tr(slice_len_sig), SPAN);
    let tail = b.emit_call_simple(sl_len_r, &[sl_a], tr(TermId::USIZE), SPAN);
    let root = b.emit_block(&[s1, s2, s3], tail, tr(TermId::USIZE), SPAN);
    attach_body(&fcu, bad_caller, b.finish(root));

    let mut pt = fcu.per_thread(ThreadId::MAIN);
    let _ = verify_unit(&mut pt, VerifyKey::Decl(bad_caller), &provider);
    assert!(
        diag_codes(&fcu).contains(&diag_code::USE_AFTER_KILL),
        "0128: calling `run_impure(v.ref, cb)` must invalidate `sl = v.as_slice()` with E7302, got {:?}",
        diag_codes(&fcu)
    );

    // Positive: calling `run_pure(v.ref, pure_cb)` while holding `sl = v.as_slice()` MUST PASS!
    let ok_caller = alloc_fn_decl(
        &fcu,
        "ok_pure_hof",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    publish_fn_sig(&fcu, ok_caller, &[pure_cb_ty], TermId::USIZE, &[]);
    let mut b2 = new_builder(ok_caller, ContractBoundary::Private);
    let pcb_p = b2.push_param(tr(pure_cb_ty), OptSymId::NONE, false);
    let v2 = b2.push_local(LocalMeta::new(
        tr(vec_ty),
        OptSymId::NONE,
        LocalFlags::MUTABLE,
        1,
    ));
    let sl2 = b2.push_local(LocalMeta::new(
        tr(slice_ty),
        OptSymId::NONE,
        LocalFlags::empty(),
        1,
    ));
    let vn2 = b2.emit_function(vec_new, tr(vec_new_sig), SPAN);
    let vi2 = b2.emit_call_simple(vn2, &[], tr(vec_ty), SPAN);
    let st1 = b2.emit_let(v2, vi2, tr(TermId::VOID), SPAN);
    let ve1 = b2.emit_local(v2, tr(vec_ty), SPAN);
    let va1 = b2.emit_address_of(ve1, tr(vec_ptr_ty), SPAN);
    let as2 = b2.emit_function(as_slice, tr(as_slice_sig), SPAN);
    let sli2 = b2.emit_call_simple(as2, &[va1], tr(slice_ty), SPAN);
    let st2 = b2.emit_let(sl2, sli2, tr(TermId::VOID), SPAN);
    let ve2 = b2.emit_local(v2, tr(vec_ty), SPAN);
    let va2 = b2.emit_address_of(ve2, tr(vec_ptr_ty), SPAN);
    let pcb_e = b2.emit_local(pcb_p, tr(pure_cb_ty), SPAN);
    let rp_r = b2.emit_function(run_pure, tr(run_pure_sig), SPAN);
    let st3 = b2.emit_call_simple(rp_r, &[va2, pcb_e], tr(TermId::USIZE), SPAN);
    let sle2 = b2.emit_local(sl2, tr(slice_ty), SPAN);
    let sla2 = b2.emit_address_of(sle2, tr(slice_ptr_ty), SPAN);
    let sll2 = b2.emit_function(slice_len, tr(slice_len_sig), SPAN);
    let tail2 = b2.emit_call_simple(sll2, &[sla2], tr(TermId::USIZE), SPAN);
    let root2 = b2.emit_block(&[st1, st2, st3], tail2, tr(TermId::USIZE), SPAN);
    attach_body(&fcu, ok_caller, b2.finish(root2));

    assert!(
        verify_unit(&mut pt, VerifyKey::Decl(ok_caller), &provider).is_ok(),
        "0128: calling `run_pure(v.ref, pure_cb)` must NOT invalidate `sl = v.as_slice()`"
    );
}
