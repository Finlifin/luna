//! Soundness regression tests for Wave 6 `fcu_verify` fixes:
//! - Issue 0117: `ExprView::AddressOf(rvalue_temp)` validates and preserves `inner_deps` (`E7302`).
//! - Issue 0113: `PatView::ErrorResult` wildcard (`error _`, `_!`) and `let pat = tmp else { ... }`
//!   reject discarding `Linear` payloads (`E7409`).
//! - Issue 0126: `ExprView::WritePtr` overwriting a `Drop`-owning or unconstrained generic value
//!   records `FootprintKind::Kill(INTERIOR_SUBVIEW_FIELD)` on `Param` targets (`E7302` in callers,
//!   `E7301` on unannotated `pub fn`).
//! - Issue 0120: overridable generic/blanket trait `impl` methods never leak private body
//!   `MemoryEffect::None` / `NO_TRAP_OR_UNWIND` / `TERMINATES` into callers.
//! - Issue 0095: `builtin.Continuation` captured inside an enclosing `EffectHandle` depends on
//!   enclosing handler frame lifetimes (`E7306` on function escape, `E7302` on post-handler use).
//! - Issue 0087: `EffectAbi::Async` handler arms wrapped in `ExprView::Closure` propagate outer
//!   buffer kills (`E7302`), reject unsynchronized writes/kills to captured outer storage (`E7405`),
//!   and reject `!Sync` shared pointer captures (`E7405`).

use std::sync::Arc;

use body_ir::{
    AnalUnitId, BodyIrBuilder, CaptureSpec, ContractBoundary as BodyBoundary, EffectAbi,
    EffectHandlerInput, EffectOp, ExprId, FunctionPhase, LocalFlags, LocalMeta, MatchArmRef,
    MatchPlanIdx, PatId, SafetyLevel as BodySafety, SourceRange,
};
use fcu::decl_table::SignatureGuarantee;
use fcu::{
    AnalUnit, ContractBoundary, DeclAttrBits, DeclFlags, DeclId, DeclKind, DeclMeta, DeclSigData,
    ExtraSlice, Fcu, FileId, ImplHeaderData, ImplPhase, MemoryEffect, ModuleId, NominalHeaderData,
    NominalLayoutData, OptDeclId, OptSymId, OptTermId, PackageId, SafetyLevel, StableDefHash128,
    TermId, ThreadId, TraitHeaderData, TypeHeadKey, TypeRef, VerifyFlags, VerifyKey,
};
use fcu_verify::{FcuVerifyProvider, diag_code, verify_unit};
use semantic_pool::{ParamSpec, Sort, TermKey};

const SPAN: SourceRange = SourceRange { start: 1, end: 10 };

fn tr(ty: TermId) -> TypeRef {
    TypeRef::from_closed(ty)
}

fn alloc_decl(
    fcu: &Fcu,
    pkg: PackageId,
    kind: DeclKind,
    module: ModuleId,
    name: &str,
    boundary: ContractBoundary,
    flags: DeclFlags,
    parent: OptDeclId,
) -> DeclId {
    let sym = fcu.pool.intern_sym(ThreadId::MAIN, name);
    fcu.decls.alloc_static_decl(DeclMeta {
        pkg,
        kind,
        boundary,
        file: FileId(0),
        module,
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
        PackageId(0),
        DeclKind::Function,
        ModuleId(0),
        name,
        boundary,
        flags,
        OptDeclId::NONE,
    )
}

fn publish_fn_sig_with_guarantees(
    fcu: &Fcu,
    decl: DeclId,
    param_tys: &[TermId],
    ret_ty: TermId,
    safety_level: SafetyLevel,
    attrs: DeclAttrBits,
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
            safety_level,
            attrs,
        },
    );
    fn_ty
}

fn publish_fn_sig(
    fcu: &Fcu,
    decl: DeclId,
    param_tys: &[TermId],
    ret_ty: TermId,
    guarantees: &[SignatureGuarantee<'_>],
) -> TermId {
    publish_fn_sig_with_guarantees(
        fcu,
        decl,
        param_tys,
        ret_ty,
        SafetyLevel::Safe,
        DeclAttrBits::empty(),
        guarantees,
    )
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

fn alloc_struct_type(
    fcu: &Fcu,
    pkg: PackageId,
    name: &str,
    field_tys: &[TermId],
) -> (DeclId, TermId) {
    let decl = alloc_decl(
        fcu,
        pkg,
        DeclKind::Struct,
        ModuleId(0),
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

fn setup_drop_and_linear_traits(fcu: &mut Fcu) -> (DeclId, DeclId) {
    let drop_trait = alloc_decl(
        fcu,
        PackageId(0),
        DeclKind::Trait,
        ModuleId(0),
        "Drop",
        ContractBoundary::Public,
        DeclFlags::empty(),
        OptDeclId::NONE,
    );
    let linear_trait = alloc_decl(
        fcu,
        PackageId(0),
        DeclKind::Trait,
        ModuleId(0),
        "Linear",
        ContractBoundary::Public,
        DeclFlags::empty(),
        OptDeclId::NONE,
    );
    fcu.protocols.drop_trait = Some(drop_trait);
    fcu.protocols.linear_trait = Some(linear_trait);
    (drop_trait, linear_trait)
}

fn register_concrete_trait_impl(
    fcu: &Fcu,
    trait_decl: DeclId,
    subj_decl: DeclId,
    subj_ty: TermId,
) -> DeclId {
    let imp_decl = alloc_decl(
        fcu,
        PackageId(0),
        DeclKind::Impl,
        ModuleId(0),
        "impl_concrete",
        ContractBoundary::Public,
        DeclFlags::empty(),
        OptDeclId::NONE,
    );
    fcu.decls.impls.publish(
        imp_decl.0,
        ImplHeaderData {
            trait_decl,
            subject: subj_ty,
            type_params: ExtraSlice::EMPTY,
            clauses: ExtraSlice::EMPTY,
            phase: ImplPhase::Runtime,
            named_impl: OptSymId::NONE,
            assoc_recipes: ExtraSlice::EMPTY,
            methods: ExtraSlice::EMPTY,
        },
    );
    let mut existing = fcu
        .impl_index
        .lookup_bucket(trait_decl, TypeHeadKey::nominal(subj_decl));
    existing.push(imp_decl);
    fcu.impl_index
        .publish_bucket(trait_decl, TypeHeadKey::nominal(subj_decl), existing);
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
// Issue 0117: AddressOf(rvalue_temp) preserves & validates inner_deps
// ============================================================================

#[test]
fn issue_0117_addressof_rvalue_temp_preserves_stale_view_deps_e7302() {
    let mut fcu = Fcu::new(1);
    let (drop_trait, _) = setup_drop_and_linear_traits(&mut fcu);
    let provider = FcuVerifyProvider::new();

    let (vec_decl, vec_ty) = alloc_struct_type(&fcu, PackageId(0), "VecI32", &[TermId::USIZE]);
    register_concrete_trait_impl(&fcu, drop_trait, vec_decl, vec_ty);
    let vec_ptr_ty = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Pointer(vec_ty));
    let i32_ptr_ty = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Pointer(TermId::I32));
    let (_, slice_ty) = alloc_struct_type(&fcu, PackageId(0), "SliceI32", &[i32_ptr_ty]);
    let slice_ptr_ty = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Pointer(slice_ty));

    let vec_new = alloc_fn_decl(
        &fcu,
        "vec_new",
        ContractBoundary::Public,
        DeclFlags::empty(),
    );
    let vec_new_sig = publish_fn_sig(&fcu, vec_new, &[], vec_ty, &[]);

    let as_slice = alloc_fn_decl(
        &fcu,
        "vec_as_slice",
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

    let vec_push = alloc_fn_decl(
        &fcu,
        "vec_push",
        ContractBoundary::Public,
        DeclFlags::empty(),
    );
    let vec_push_sig = publish_fn_sig(
        &fcu,
        vec_push,
        &[vec_ptr_ty, TermId::I32],
        TermId::VOID,
        &[SignatureGuarantee::KillInterior(0)],
    );

    let slice_index = alloc_fn_decl(
        &fcu,
        "slice_index",
        ContractBoundary::Public,
        DeclFlags::IS_PURE,
    );
    let slice_index_sig = publish_fn_sig(
        &fcu,
        slice_index,
        &[slice_ptr_ty, TermId::USIZE],
        i32_ptr_ty,
        &[SignatureGuarantee::Reach(0, &[])],
    );

    // Negative case: `let sl = v.as_slice(); v.push(99); slice_index((if true { sl } else { sl }).ref, 0).*`
    let bad_fn = alloc_fn_decl(
        &fcu,
        "bad_rvalue_temp_uaf",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    publish_fn_sig(&fcu, bad_fn, &[], TermId::I32, &[]);
    let mut b = new_builder(bad_fn, ContractBoundary::Private);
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

    let new_ref = b.emit_function(vec_new, tr(vec_new_sig), SPAN);
    let v_init = b.emit_call_simple(new_ref, &[], tr(vec_ty), SPAN);
    let s1 = b.emit_let(v_loc, v_init, tr(TermId::VOID), SPAN);

    let v_e1 = b.emit_local(v_loc, tr(vec_ty), SPAN);
    let v_addr1 = b.emit_address_of(v_e1, tr(vec_ptr_ty), SPAN);
    let as_sl_ref = b.emit_function(as_slice, tr(as_slice_sig), SPAN);
    let sl_init = b.emit_call_simple(as_sl_ref, &[v_addr1], tr(slice_ty), SPAN);
    let s2 = b.emit_let(sl_loc, sl_init, tr(TermId::VOID), SPAN);

    let v_e2 = b.emit_local(v_loc, tr(vec_ty), SPAN);
    let v_addr2 = b.emit_address_of(v_e2, tr(vec_ptr_ty), SPAN);
    let val99 = b.emit_lit_i64(99, tr(TermId::I32), SPAN);
    let push_ref = b.emit_function(vec_push, tr(vec_push_sig), SPAN);
    let s3 = b.emit_call_simple(push_ref, &[v_addr2, val99], tr(TermId::VOID), SPAN);

    // Rvalue temporary `if true { sl } else { sl }` wrapped in `AddressOf`!
    let cond = b.emit_lit_bool(true, tr(TermId::BOOL), SPAN);
    let sl_then = b.emit_local(sl_loc, tr(slice_ty), SPAN);
    let sl_else = b.emit_local(sl_loc, tr(slice_ty), SPAN);
    let if_sl = b.emit_if(cond, sl_then, sl_else, tr(slice_ty), SPAN);
    let addr_if = b.emit_address_of(if_sl, tr(slice_ptr_ty), SPAN);
    let idx0 = b.emit_lit_i64(0, tr(TermId::USIZE), SPAN);
    let idx_ref = b.emit_function(slice_index, tr(slice_index_sig), SPAN);
    let elem_ptr = b.emit_call_simple(idx_ref, &[addr_if, idx0], tr(i32_ptr_ty), SPAN);
    let tail = b.emit_read_ptr(elem_ptr, tr(TermId::I32), SPAN);
    let root = b.emit_block(&[s1, s2, s3], tail, tr(TermId::I32), SPAN);
    attach_body(&fcu, bad_fn, b.finish(root));

    let mut pt = fcu.per_thread(ThreadId::MAIN);
    let _ = verify_unit(&mut pt, VerifyKey::Decl(bad_fn), &provider);
    let codes = diag_codes(&fcu);
    assert!(
        codes.contains(&diag_code::USE_AFTER_KILL),
        "0117: AddressOf(if true {{ sl }} else {{ sl }}) after push must emit E7302, got {:?}",
        codes
    );

    // Positive case: without `vec_push`, `(if true { sl } else { sl })[0].*` must pass!
    let ok_fn = alloc_fn_decl(
        &fcu,
        "ok_rvalue_temp_live",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    publish_fn_sig(&fcu, ok_fn, &[], TermId::I32, &[]);
    let mut b2 = new_builder(ok_fn, ContractBoundary::Private);
    let v_loc2 = b2.push_local(LocalMeta::new(
        tr(vec_ty),
        OptSymId::NONE,
        LocalFlags::MUTABLE,
        1,
    ));
    let sl_loc2 = b2.push_local(LocalMeta::new(
        tr(slice_ty),
        OptSymId::NONE,
        LocalFlags::empty(),
        1,
    ));
    let new_ref2 = b2.emit_function(vec_new, tr(vec_new_sig), SPAN);
    let v_init2 = b2.emit_call_simple(new_ref2, &[], tr(vec_ty), SPAN);
    let s1_2 = b2.emit_let(v_loc2, v_init2, tr(TermId::VOID), SPAN);
    let v_e2a = b2.emit_local(v_loc2, tr(vec_ty), SPAN);
    let v_addr2a = b2.emit_address_of(v_e2a, tr(vec_ptr_ty), SPAN);
    let as_sl_ref2 = b2.emit_function(as_slice, tr(as_slice_sig), SPAN);
    let sl_init2 = b2.emit_call_simple(as_sl_ref2, &[v_addr2a], tr(slice_ty), SPAN);
    let s2_2 = b2.emit_let(sl_loc2, sl_init2, tr(TermId::VOID), SPAN);
    let cond2 = b2.emit_lit_bool(true, tr(TermId::BOOL), SPAN);
    let sl_t2 = b2.emit_local(sl_loc2, tr(slice_ty), SPAN);
    let sl_e2 = b2.emit_local(sl_loc2, tr(slice_ty), SPAN);
    let if_sl2 = b2.emit_if(cond2, sl_t2, sl_e2, tr(slice_ty), SPAN);
    let addr_if2 = b2.emit_address_of(if_sl2, tr(slice_ptr_ty), SPAN);
    let idx0_2 = b2.emit_lit_i64(0, tr(TermId::USIZE), SPAN);
    let idx_ref2 = b2.emit_function(slice_index, tr(slice_index_sig), SPAN);
    let elem_ptr2 = b2.emit_call_simple(idx_ref2, &[addr_if2, idx0_2], tr(i32_ptr_ty), SPAN);
    let tail2 = b2.emit_read_ptr(elem_ptr2, tr(TermId::I32), SPAN);
    let root2 = b2.emit_block(&[s1_2, s2_2], tail2, tr(TermId::I32), SPAN);
    attach_body(&fcu, ok_fn, b2.finish(root2));

    let res_ok = verify_unit(&mut pt, VerifyKey::Decl(ok_fn), &provider);
    assert!(
        res_ok.is_ok(),
        "0117: valid live AddressOf(if true {{ sl }} else {{ sl }}) must pass, got {:?}",
        res_ok
    );
}

// ============================================================================
// Issue 0113: ErrorResult wildcard match & let-else Linear discard (`E7409`)
// ============================================================================

#[test]
fn issue_0113_error_result_wildcard_and_let_else_reject_linear_discard_e7409() {
    let mut fcu = Fcu::new(1);
    let (_, linear_trait) = setup_drop_and_linear_traits(&mut fcu);
    let provider = FcuVerifyProvider::new();

    let (lin_err_decl, lin_err_ty) =
        alloc_struct_type(&fcu, PackageId(0), "LinErr", &[TermId::I32]);
    register_concrete_trait_impl(&fcu, linear_trait, lin_err_decl, lin_err_ty);
    let err_res_ty = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::ErrorResult {
            errors: &[lin_err_ty],
            result: TermId::I32,
        },
    );

    let fail_fn = alloc_fn_decl(
        &fcu,
        "fail_lin",
        ContractBoundary::Public,
        DeclFlags::empty(),
    );
    let fail_sig = publish_fn_sig(&fcu, fail_fn, &[], err_res_ty, &[]);

    let consume_fn = alloc_fn_decl(
        &fcu,
        "consume_lin",
        ContractBoundary::Public,
        DeclFlags::empty(),
    );
    let consume_sig = publish_fn_sig(&fcu, consume_fn, &[lin_err_ty], TermId::I32, &[]);

    // Case 1: `fail_lin() match { v! => v, error _ => 10 }` -> must emit E7409!
    let bad_match = alloc_fn_decl(
        &fcu,
        "bad_err_wild",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    publish_fn_sig(&fcu, bad_match, &[], TermId::I32, &[]);
    let mut b = new_builder(bad_match, ContractBoundary::Private);
    let v_loc = b.push_local(LocalMeta::new(
        tr(TermId::I32),
        OptSymId::NONE,
        LocalFlags::empty(),
        1,
    ));
    let fail_ref = b.emit_function(fail_fn, tr(fail_sig), SPAN);
    let scrut = b.emit_call_simple(fail_ref, &[], tr(err_res_ty), SPAN);
    let p_v = b.pat_binding(v_loc, PatId::NONE, SPAN);
    let p_ok = b.pat_error_result(OptTermId::NONE, p_v, SPAN);
    let b_ok = b.emit_local(v_loc, tr(TermId::I32), SPAN);
    let p_wild = b.pat_wild(SPAN);
    let p_err_wild = b.pat_error_result(OptTermId::some(TermId::ANY_TYPE), p_wild, SPAN);
    let b_err = b.emit_lit_i64(10, tr(TermId::I32), SPAN);
    let root = b.emit_match(
        scrut,
        MatchPlanIdx(0),
        &[
            MatchArmRef {
                pattern: p_ok,
                guard: ExprId::NONE,
                body: b_ok,
            },
            MatchArmRef {
                pattern: p_err_wild,
                guard: ExprId::NONE,
                body: b_err,
            },
        ],
        tr(TermId::I32),
        SPAN,
    );
    attach_body(&fcu, bad_match, b.finish(root));

    let mut pt = fcu.per_thread(ThreadId::MAIN);
    let _ = verify_unit(&mut pt, VerifyKey::Decl(bad_match), &provider);
    assert!(
        diag_codes(&fcu).contains(&diag_code::LINEAR_NOT_CONSUMED),
        "0113: temporary `fail_lin() match {{ error _ => 10 }}` must emit E7409, got {:?}",
        diag_codes(&fcu)
    );

    // Case 2: `let v! = fail_lin() else { return 0; }; v` -> must emit E7409!
    let mut fcu2 = Fcu::new(1);
    let (_, lin_tr2) = setup_drop_and_linear_traits(&mut fcu2);
    let (le_decl2, le_ty2) = alloc_struct_type(&fcu2, PackageId(0), "LinErr", &[TermId::I32]);
    register_concrete_trait_impl(&fcu2, lin_tr2, le_decl2, le_ty2);
    let er_ty2 = fcu2.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::ErrorResult {
            errors: &[le_ty2],
            result: TermId::I32,
        },
    );
    let fail2 = alloc_fn_decl(
        &fcu2,
        "fail_lin",
        ContractBoundary::Public,
        DeclFlags::empty(),
    );
    let fail2_sig = publish_fn_sig(&fcu2, fail2, &[], er_ty2, &[]);

    let bad_let_else = alloc_fn_decl(
        &fcu2,
        "bad_let_else",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    publish_fn_sig(&fcu2, bad_let_else, &[], TermId::I32, &[]);
    let mut b2 = new_builder(bad_let_else, ContractBoundary::Private);
    let v2 = b2.push_local(LocalMeta::new(
        tr(TermId::I32),
        OptSymId::NONE,
        LocalFlags::empty(),
        1,
    ));
    let fref2 = b2.emit_function(fail2, tr(fail2_sig), SPAN);
    let call2 = b2.emit_call_simple(fref2, &[], tr(er_ty2), SPAN);
    let pv2 = b2.pat_binding(v2, PatId::NONE, SPAN);
    let pok2 = b2.pat_error_result(OptTermId::NONE, pv2, SPAN);
    let zero2 = b2.emit_lit_i64(0, tr(TermId::I32), SPAN);
    let ret0 = b2.emit_return(zero2, tr(TermId::NEVER), SPAN);
    let lp = b2.emit_let_pattern(pok2, call2, ExprId::NONE, ret0, tr(TermId::VOID), SPAN);
    let tail2 = b2.emit_local(v2, tr(TermId::I32), SPAN);
    let root2 = b2.emit_block(&[lp], tail2, tr(TermId::I32), SPAN);
    attach_body(&fcu2, bad_let_else, b2.finish(root2));

    let mut pt2 = fcu2.per_thread(ThreadId::MAIN);
    let _ = verify_unit(&mut pt2, VerifyKey::Decl(bad_let_else), &provider);
    assert!(
        diag_codes(&fcu2).contains(&diag_code::LINEAR_NOT_CONSUMED),
        "0113: `let v! = fail_lin() else {{ return 0; }}` must emit E7409, got {:?}",
        diag_codes(&fcu2)
    );

    // Case 3 (Positive): `fail_lin() match { v! => v, error e => consume_lin(e) }` must PASS!
    let ok_match = alloc_fn_decl(
        &fcu,
        "ok_err_consume",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    publish_fn_sig(&fcu, ok_match, &[], TermId::I32, &[]);
    let mut b3 = new_builder(ok_match, ContractBoundary::Private);
    let v3 = b3.push_local(LocalMeta::new(
        tr(TermId::I32),
        OptSymId::NONE,
        LocalFlags::empty(),
        1,
    ));
    let e3 = b3.push_local(LocalMeta::new(
        tr(lin_err_ty),
        OptSymId::NONE,
        LocalFlags::empty(),
        1,
    ));
    let fref3 = b3.emit_function(fail_fn, tr(fail_sig), SPAN);
    let scrut3 = b3.emit_call_simple(fref3, &[], tr(err_res_ty), SPAN);
    let pv3 = b3.pat_binding(v3, PatId::NONE, SPAN);
    let pok3 = b3.pat_error_result(OptTermId::NONE, pv3, SPAN);
    let bok3 = b3.emit_local(v3, tr(TermId::I32), SPAN);
    let pe3 = b3.pat_binding(e3, PatId::NONE, SPAN);
    let perr3 = b3.pat_error_result(OptTermId::some(lin_err_ty), pe3, SPAN);
    let cref3 = b3.emit_function(consume_fn, tr(consume_sig), SPAN);
    let e_use = b3.emit_local(e3, tr(lin_err_ty), SPAN);
    let berr3 = b3.emit_call_simple(cref3, &[e_use], tr(TermId::I32), SPAN);
    let root3 = b3.emit_match(
        scrut3,
        MatchPlanIdx(0),
        &[
            MatchArmRef {
                pattern: pok3,
                guard: ExprId::NONE,
                body: bok3,
            },
            MatchArmRef {
                pattern: perr3,
                guard: ExprId::NONE,
                body: berr3,
            },
        ],
        tr(TermId::I32),
        SPAN,
    );
    attach_body(&fcu, ok_match, b3.finish(root3));

    assert!(
        verify_unit(&mut pt, VerifyKey::Decl(ok_match), &provider).is_ok(),
        "0113: consuming linear error payload via `error e => consume_lin(e)` must pass"
    );
}

// ============================================================================
// Issue 0126: Indirect WritePtr through pointer Param records Kill (`E7302`/`E7301`)
// ============================================================================

#[test]
fn issue_0126_indirect_write_ptr_helper_and_generic_replace_invalidate_views() {
    let mut fcu = Fcu::new(1);
    let (drop_trait, _) = setup_drop_and_linear_traits(&mut fcu);
    let provider = FcuVerifyProvider::new();

    let (box_decl, box_ty) = alloc_struct_type(&fcu, PackageId(0), "BoxI32", &[TermId::USIZE]);
    register_concrete_trait_impl(&fcu, drop_trait, box_decl, box_ty);
    let box_ptr_ty = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Pointer(box_ty));
    let i32_ptr_ty = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Pointer(TermId::I32));

    let box_new = alloc_fn_decl(
        &fcu,
        "box_new",
        ContractBoundary::Public,
        DeclFlags::empty(),
    );
    let box_new_sig = publish_fn_sig(&fcu, box_new, &[TermId::I32], box_ty, &[]);

    let box_as_ptr = alloc_fn_decl(
        &fcu,
        "box_as_ptr",
        ContractBoundary::Public,
        DeclFlags::IS_PURE,
    );
    let box_as_ptr_sig = publish_fn_sig(
        &fcu,
        box_as_ptr,
        &[box_ptr_ty],
        i32_ptr_ty,
        &[SignatureGuarantee::Reach(0, &[])],
    );

    // Private helper: `fn replace_box(pb: *BoxI32) { pb.* = box_new(22); }`
    let replace_box = alloc_fn_decl(
        &fcu,
        "replace_box",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    let replace_box_sig = publish_fn_sig(&fcu, replace_box, &[box_ptr_ty], TermId::VOID, &[]);
    let mut rb = new_builder(replace_box, ContractBoundary::Private);
    let pb_param = rb.push_param(tr(box_ptr_ty), OptSymId::NONE, false);
    let bn_ref = rb.emit_function(box_new, tr(box_new_sig), SPAN);
    let v22 = rb.emit_lit_i64(22, tr(TermId::I32), SPAN);
    let new_box = rb.emit_call_simple(bn_ref, &[v22], tr(box_ty), SPAN);
    let pb_e = rb.emit_local(pb_param, tr(box_ptr_ty), SPAN);
    let wp = rb.emit_write_ptr(pb_e, new_box, tr(TermId::VOID), SPAN);
    attach_body(&fcu, replace_box, rb.finish(wp));

    // Caller: `var b = box_new(11); let p = box_as_ptr(b.ref); replace_box(b.ref); p.*` -> E7302!
    let caller = alloc_fn_decl(
        &fcu,
        "caller_uaf",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    publish_fn_sig(&fcu, caller, &[], TermId::I32, &[]);
    let mut cb = new_builder(caller, ContractBoundary::Private);
    let b_loc = cb.push_local(LocalMeta::new(
        tr(box_ty),
        OptSymId::NONE,
        LocalFlags::MUTABLE,
        1,
    ));
    let p_loc = cb.push_local(LocalMeta::new(
        tr(i32_ptr_ty),
        OptSymId::NONE,
        LocalFlags::empty(),
        1,
    ));

    let bn_r = cb.emit_function(box_new, tr(box_new_sig), SPAN);
    let v11 = cb.emit_lit_i64(11, tr(TermId::I32), SPAN);
    let b_init = cb.emit_call_simple(bn_r, &[v11], tr(box_ty), SPAN);
    let s1 = cb.emit_let(b_loc, b_init, tr(TermId::VOID), SPAN);

    let b_e1 = cb.emit_local(b_loc, tr(box_ty), SPAN);
    let b_addr1 = cb.emit_address_of(b_e1, tr(box_ptr_ty), SPAN);
    let ap_ref = cb.emit_function(box_as_ptr, tr(box_as_ptr_sig), SPAN);
    let p_init = cb.emit_call_simple(ap_ref, &[b_addr1], tr(i32_ptr_ty), SPAN);
    let s2 = cb.emit_let(p_loc, p_init, tr(TermId::VOID), SPAN);

    let b_e2 = cb.emit_local(b_loc, tr(box_ty), SPAN);
    let b_addr2 = cb.emit_address_of(b_e2, tr(box_ptr_ty), SPAN);
    let rep_ref = cb.emit_function(replace_box, tr(replace_box_sig), SPAN);
    let s3 = cb.emit_call_simple(rep_ref, &[b_addr2], tr(TermId::VOID), SPAN);

    let p_e = cb.emit_local(p_loc, tr(i32_ptr_ty), SPAN);
    let tail = cb.emit_read_ptr(p_e, tr(TermId::I32), SPAN);
    let root = cb.emit_block(&[s1, s2, s3], tail, tr(TermId::I32), SPAN);
    attach_body(&fcu, caller, cb.finish(root));

    let mut pt = fcu.per_thread(ThreadId::MAIN);
    let _ = verify_unit(&mut pt, VerifyKey::Decl(caller), &provider);
    assert!(
        diag_codes(&fcu).contains(&diag_code::USE_AFTER_KILL),
        "0126: calling helper `replace_box(b.ref)` must invalidate `p = b.as_ptr()` with E7302, got {:?}",
        diag_codes(&fcu)
    );

    // Generic helper: `fn replace_gen<T>(p: *T, v: T) { p.* = v; }` must publish Kill on Param(0)!
    let t_rigid = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Rigid {
            decl: DeclId(77),
            sort: Sort::Type,
        },
    );
    let t_ptr = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Pointer(t_rigid));
    let replace_gen = alloc_fn_decl(
        &fcu,
        "replace_gen",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    publish_fn_sig(&fcu, replace_gen, &[t_ptr, t_rigid], TermId::VOID, &[]);
    let mut gb = new_builder(replace_gen, ContractBoundary::Private);
    let gp = gb.push_param(tr(t_ptr), OptSymId::NONE, false);
    let gv = gb.push_param(tr(t_rigid), OptSymId::NONE, false);
    let gp_e = gb.emit_local(gp, tr(t_ptr), SPAN);
    let gv_e = gb.emit_local(gv, tr(t_rigid), SPAN);
    let gwp = gb.emit_write_ptr(gp_e, gv_e, tr(TermId::VOID), SPAN);
    attach_body(&fcu, replace_gen, gb.finish(gwp));

    let gen_sid = verify_unit(&mut pt, VerifyKey::Decl(replace_gen), &provider)
        .expect("generic replace_gen should verify cleanly");
    let gen_sum = fcu.summaries.get(gen_sid).unwrap();
    let gen_fps = fcu_verify::codec::decode_footprint(fcu.summaries.extra_slice(gen_sum.footprint));
    assert!(
        gen_fps
            .iter()
            .any(|fp| fp.kind == fcu_verify::codec::FootprintKind::Read
                && fp.root_kind == fcu_verify::codec::FootprintRootKind::Param
                && fp.slot == 0),
        "0243: a generic overwrite may need to read the old value during drop: {gen_fps:?}"
    );
    assert!(
        gen_fps
            .iter()
            .any(|fp| fp.kind == fcu_verify::codec::FootprintKind::Kill
                && fp.root_kind == fcu_verify::codec::FootprintRootKind::Param
                && fp.slot == 0),
        "0126: generic `replace_gen<T>(p: *T, v: T)` must record FootprintKind::Kill on Param(0), got {:?}",
        gen_fps
    );

    // Unannotated `pub fn pub_replace_box(pb: *BoxI32) { pb.* = box_new(22); }` must emit E7301!
    let mut fcu_pub = Fcu::new(1);
    let (dt_p, _) = setup_drop_and_linear_traits(&mut fcu_pub);
    let (bd_p, bt_p) = alloc_struct_type(&fcu_pub, PackageId(0), "BoxI32", &[TermId::USIZE]);
    register_concrete_trait_impl(&fcu_pub, dt_p, bd_p, bt_p);
    let bp_p = fcu_pub
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Pointer(bt_p));
    let bn_p = alloc_fn_decl(
        &fcu_pub,
        "box_new",
        ContractBoundary::Public,
        DeclFlags::empty(),
    );
    let bn_p_sig = publish_fn_sig(&fcu_pub, bn_p, &[TermId::I32], bt_p, &[]);
    let pub_rep = alloc_fn_decl(
        &fcu_pub,
        "pub_replace_box",
        ContractBoundary::Public,
        DeclFlags::empty(),
    );
    publish_fn_sig(&fcu_pub, pub_rep, &[bp_p], TermId::VOID, &[]);
    let mut prb = new_builder(pub_rep, ContractBoundary::Public);
    let ppb = prb.push_param(tr(bp_p), OptSymId::NONE, false);
    let bn_pr = prb.emit_function(bn_p, tr(bn_p_sig), SPAN);
    let v22p = prb.emit_lit_i64(22, tr(TermId::I32), SPAN);
    let nb_p = prb.emit_call_simple(bn_pr, &[v22p], tr(bt_p), SPAN);
    let ppb_e = prb.emit_local(ppb, tr(bp_p), SPAN);
    let pwp = prb.emit_write_ptr(ppb_e, nb_p, tr(TermId::VOID), SPAN);
    attach_body(&fcu_pub, pub_rep, prb.finish(pwp));

    let mut pt_pub = fcu_pub.per_thread(ThreadId::MAIN);
    let _ = verify_unit(&mut pt_pub, VerifyKey::Decl(pub_rep), &provider);
    assert!(
        diag_codes(&fcu_pub).contains(&diag_code::OUTCOME_FOOTPRINT_EXCEEDED),
        "0126: unannotated `pub fn` overwriting `*BoxI32` must emit E7301, got {:?}",
        diag_codes(&fcu_pub)
    );
}

// ============================================================================
// Issue 0120: Overridable blanket trait impl must NOT leak memory(none)/willreturn
// ============================================================================

#[test]
fn issue_0120_blanket_trait_impl_does_not_leak_memory_none_to_caller() {
    let fcu = Fcu::new(1);
    let provider = FcuVerifyProvider::new();

    // `trait Act { fn run() -> u64; }`
    let act_trait = alloc_decl(
        &fcu,
        PackageId(0),
        DeclKind::Trait,
        ModuleId(0),
        "Act",
        ContractBoundary::Public,
        DeclFlags::empty(),
        OptDeclId::NONE,
    );
    let trait_run = alloc_decl(
        &fcu,
        PackageId(0),
        DeclKind::Function,
        ModuleId(0),
        "run",
        ContractBoundary::TraitMethod,
        DeclFlags::empty(),
        OptDeclId::some(act_trait),
    );
    publish_fn_sig(&fcu, trait_run, &[], TermId::U64, &[]);
    let tr_members = fcu.pool.alloc_extra(ThreadId::MAIN, &[trait_run.0]);
    fcu.decls.traits.publish(
        act_trait.0,
        TraitHeaderData {
            self_param: TermId::ANY_TYPE,
            type_params: ExtraSlice::EMPTY,
            members: tr_members,
            member_phases: ExtraSlice::EMPTY,
            super_capabilities: ExtraSlice::EMPTY,
        },
    );

    // Blanket impl: `impl Act for T where T: Type { fn run() -> u64 { 0u64 } }`
    let t_bound = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Bound {
            depth: 0,
            index: 0,
            sort: Sort::Type,
        },
    );
    let blanket_impl = alloc_decl(
        &fcu,
        PackageId(0),
        DeclKind::Impl,
        ModuleId(0),
        "impl_act_blanket",
        ContractBoundary::Private,
        DeclFlags::empty(),
        OptDeclId::NONE,
    );
    let blanket_run = alloc_decl(
        &fcu,
        PackageId(0),
        DeclKind::Function,
        ModuleId(0),
        "run",
        ContractBoundary::Private,
        DeclFlags::empty(),
        OptDeclId::some(blanket_impl),
    );
    let blanket_run_sig = publish_fn_sig(&fcu, blanket_run, &[], TermId::U64, &[]);
    fcu.decls.impls.publish(
        blanket_impl.0,
        ImplHeaderData {
            trait_decl: act_trait,
            subject: t_bound,
            type_params: ExtraSlice::EMPTY,
            clauses: ExtraSlice::EMPTY,
            phase: ImplPhase::Runtime,
            named_impl: OptSymId::NONE,
            assoc_recipes: ExtraSlice::EMPTY,
            methods: fcu.pool.alloc_extra(ThreadId::MAIN, &[blanket_run.0]),
        },
    );
    let mut rb = new_builder(blanket_run, ContractBoundary::Private);
    let zero = rb.emit_lit_i64(0, tr(TermId::U64), SPAN);
    attach_body(&fcu, blanket_run, rb.finish(zero));

    // Caller `fn call_act<T>() -> u64 { blanket_run() }`
    let call_act = alloc_fn_decl(
        &fcu,
        "call_act",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    publish_fn_sig(&fcu, call_act, &[], TermId::U64, &[]);
    let mut cb = new_builder(call_act, ContractBoundary::Private);
    let br_ref = cb.emit_function(blanket_run, tr(blanket_run_sig), SPAN);
    let call_e = cb.emit_call_simple(br_ref, &[], tr(TermId::U64), SPAN);
    attach_body(&fcu, call_act, cb.finish(call_e));

    let mut pt = fcu.per_thread(ThreadId::MAIN);
    let sid =
        verify_unit(&mut pt, VerifyKey::Decl(call_act), &provider).expect("call_act should verify");
    let sum = fcu.summaries.get(sid).unwrap();
    assert_eq!(
        sum.memory_effect_enum(),
        MemoryEffect::Unknown,
        "0120: call_act calling overridable blanket impl must NOT inherit MemoryEffect::None"
    );
    assert!(
        !sum.flags.contains(VerifyFlags::NO_TRAP_OR_UNWIND),
        "0120: call_act calling overridable blanket impl must NOT inherit NO_TRAP_OR_UNWIND"
    );
    assert!(
        !sum.flags.contains(VerifyFlags::TERMINATES),
        "0120: call_act calling overridable blanket impl must NOT inherit TERMINATES"
    );
}

// ============================================================================
// Issue 0095: Continuation escaping enclosing EffectHandle frame (`E7306`/`E7302`)
// ============================================================================

#[test]
fn issue_0095_continuation_escaping_enclosing_handler_frame_rejected() {
    let fcu = Fcu::new(1);
    let provider = FcuVerifyProvider::new();

    let opt_cont_ty = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Optional(TermId::CONTINUATION));
    let outer_op = alloc_decl(
        &fcu,
        PackageId(0),
        DeclKind::Effect,
        ModuleId(0),
        "outer_op",
        ContractBoundary::Public,
        DeclFlags::empty(),
        OptDeclId::NONE,
    );
    let inner_op = alloc_decl(
        &fcu,
        PackageId(0),
        DeclKind::Effect,
        ModuleId(0),
        "inner_op",
        ContractBoundary::Public,
        DeclFlags::empty(),
        OptDeclId::NONE,
    );

    // Negative case: `var saved: ?Continuation; { { inner_op()#; outer_op()# } handle { inner_op() catch k => { saved = k; 0 } } } handle { outer_op() => 10 }; saved` -> E7306!
    let escape_fn = alloc_fn_decl(
        &fcu,
        "make_escaped_cont",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    publish_fn_sig(&fcu, escape_fn, &[], opt_cont_ty, &[]);
    let mut b = new_builder(escape_fn, ContractBoundary::Private);
    let saved_loc = b.push_local(LocalMeta::new(
        tr(opt_cont_ty),
        OptSymId::NONE,
        LocalFlags::MUTABLE,
        1,
    ));
    let k_loc = b.push_local(LocalMeta::new(
        tr(TermId::CONTINUATION),
        OptSymId::NONE,
        LocalFlags::empty(),
        3,
    ));

    let null_e = b.emit_optional_absent(tr(opt_cont_ty), SPAN);
    let s1 = b.emit_let(saved_loc, null_e, tr(TermId::VOID), SPAN);

    let req_inner = b.emit_effect_request(
        EffectOp {
            declaration: inner_op,
            arguments: ExtraSlice::EMPTY,
        },
        EffectAbi::Capturing,
        0,
        tr(TermId::VOID),
        &[],
        tr(TermId::I32),
        SPAN,
    );
    let req_outer = b.emit_effect_request(
        EffectOp {
            declaration: outer_op,
            arguments: ExtraSlice::EMPTY,
        },
        EffectAbi::Direct,
        0,
        tr(TermId::VOID),
        &[],
        tr(TermId::I32),
        SPAN,
    );
    let inner_comp = b.emit_block(&[req_inner], req_outer, tr(TermId::I32), SPAN);

    let p_k = b.pat_binding(k_loc, PatId::NONE, SPAN);
    let k_use = b.emit_local(k_loc, tr(TermId::CONTINUATION), SPAN);
    let k_some = b.emit_optional_present(k_use, tr(opt_cont_ty), SPAN);
    let assign_saved = b.emit_assign(saved_loc, &[], k_some, tr(TermId::VOID), SPAN);
    let z0 = b.emit_lit_i64(0, tr(TermId::I32), SPAN);
    let inner_arm_body = b.emit_block(&[assign_saved], z0, tr(TermId::I32), SPAN);
    let inner_handle = b.emit_effect_handle(
        inner_comp,
        &[EffectHandlerInput {
            operation: EffectOp {
                declaration: inner_op,
                arguments: ExtraSlice::EMPTY,
            },
            abi: EffectAbi::Capturing,
            is_inline: false,
            fallback: None,
            signature: tr(TermId::VOID),
            arms: &[MatchArmRef {
                pattern: p_k,
                guard: ExprId::NONE,
                body: inner_arm_body,
            }],
        }],
        &[],
        tr(TermId::I32),
        SPAN,
    );

    let p_wild = b.pat_wild(SPAN);
    let ten = b.emit_lit_i64(10, tr(TermId::I32), SPAN);
    let outer_handle = b.emit_effect_handle(
        inner_handle,
        &[EffectHandlerInput {
            operation: EffectOp {
                declaration: outer_op,
                arguments: ExtraSlice::EMPTY,
            },
            abi: EffectAbi::Direct,
            is_inline: false,
            fallback: None,
            signature: tr(TermId::VOID),
            arms: &[MatchArmRef {
                pattern: p_wild,
                guard: ExprId::NONE,
                body: ten,
            }],
        }],
        &[],
        tr(TermId::I32),
        SPAN,
    );

    let ret_saved = b.emit_local(saved_loc, tr(opt_cont_ty), SPAN);
    let root = b.emit_block(&[s1, outer_handle], ret_saved, tr(opt_cont_ty), SPAN);
    attach_body(&fcu, escape_fn, b.finish(root));

    let mut pt = fcu.per_thread(ThreadId::MAIN);
    let _ = verify_unit(&mut pt, VerifyKey::Decl(escape_fn), &provider);
    assert!(
        diag_codes(&fcu).contains(&diag_code::LOCAL_ADDRESS_ESCAPE),
        "0095: returning continuation captured inside enclosing handler must emit E7306, got {:?}",
        diag_codes(&fcu)
    );

    // Positive case: standalone single-op `handle { inner_op() catch k => { saved = k; 0 } }` (NO enclosing handler) must PASS!
    let fcu_ok = Fcu::new(1);
    let opt_cont_ok = fcu_ok
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Optional(TermId::CONTINUATION));
    let inner_op_ok = alloc_decl(
        &fcu_ok,
        PackageId(0),
        DeclKind::Effect,
        ModuleId(0),
        "inner_op",
        ContractBoundary::Public,
        DeclFlags::empty(),
        OptDeclId::NONE,
    );
    let ok_fn = alloc_fn_decl(
        &fcu_ok,
        "valid_standalone_cont",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    publish_fn_sig(&fcu_ok, ok_fn, &[], opt_cont_ok, &[]);
    let mut b2 = new_builder(ok_fn, ContractBoundary::Private);
    let s_loc2 = b2.push_local(LocalMeta::new(
        tr(opt_cont_ok),
        OptSymId::NONE,
        LocalFlags::MUTABLE,
        1,
    ));
    let k_loc2 = b2.push_local(LocalMeta::new(
        tr(TermId::CONTINUATION),
        OptSymId::NONE,
        LocalFlags::empty(),
        2,
    ));
    let n2 = b2.emit_optional_absent(tr(opt_cont_ok), SPAN);
    let st1 = b2.emit_let(s_loc2, n2, tr(TermId::VOID), SPAN);
    let req2 = b2.emit_effect_request(
        EffectOp {
            declaration: inner_op_ok,
            arguments: ExtraSlice::EMPTY,
        },
        EffectAbi::Capturing,
        0,
        tr(TermId::VOID),
        &[],
        tr(TermId::I32),
        SPAN,
    );
    let pk2 = b2.pat_binding(k_loc2, PatId::NONE, SPAN);
    let ku2 = b2.emit_local(k_loc2, tr(TermId::CONTINUATION), SPAN);
    let ks2 = b2.emit_optional_present(ku2, tr(opt_cont_ok), SPAN);
    let as2 = b2.emit_assign(s_loc2, &[], ks2, tr(TermId::VOID), SPAN);
    let z2 = b2.emit_lit_i64(0, tr(TermId::I32), SPAN);
    let arm2 = b2.emit_block(&[as2], z2, tr(TermId::I32), SPAN);
    let h2 = b2.emit_effect_handle(
        req2,
        &[EffectHandlerInput {
            operation: EffectOp {
                declaration: inner_op_ok,
                arguments: ExtraSlice::EMPTY,
            },
            abi: EffectAbi::Capturing,
            is_inline: false,
            fallback: None,
            signature: tr(TermId::VOID),
            arms: &[MatchArmRef {
                pattern: pk2,
                guard: ExprId::NONE,
                body: arm2,
            }],
        }],
        &[],
        tr(TermId::I32),
        SPAN,
    );
    let ret2 = b2.emit_local(s_loc2, tr(opt_cont_ok), SPAN);
    let root2 = b2.emit_block(&[st1, h2], ret2, tr(opt_cont_ok), SPAN);
    attach_body(&fcu_ok, ok_fn, b2.finish(root2));

    let mut pt_ok = fcu_ok.per_thread(ThreadId::MAIN);
    assert!(
        verify_unit(&mut pt_ok, VerifyKey::Decl(ok_fn), &provider).is_ok(),
        "0095: standalone continuation without enclosing handler must pass, got {:?}",
        diag_codes(&fcu_ok)
    );
}

// ============================================================================
// Issue 0087: async effect Closure arm propagates kills (E7302) & rejects races (E7405)
// ============================================================================

#[test]
fn issue_0087_async_effect_closure_propagates_kills_and_rejects_unsync_races() {
    let mut fcu = Fcu::new(1);
    let (drop_trait, _) = setup_drop_and_linear_traits(&mut fcu);
    let provider = FcuVerifyProvider::new();

    // Register canonical `Sync` trait in PackageId(1) (`std`).
    let sync_trait = alloc_decl(
        &fcu,
        PackageId(1),
        DeclKind::Trait,
        ModuleId(0),
        "Sync",
        ContractBoundary::Public,
        DeclFlags::empty(),
        OptDeclId::NONE,
    );
    let default_alloc = alloc_decl(
        &fcu,
        PackageId(1),
        DeclKind::Struct,
        ModuleId(0),
        "DefaultAllocator",
        ContractBoundary::Public,
        DeclFlags::empty(),
        OptDeclId::NONE,
    );
    fcu.protocols.default_allocator_decl = Some(default_alloc);

    let (vec_decl, vec_ty) = alloc_struct_type(&fcu, PackageId(1), "VecI32", &[TermId::USIZE]);
    register_concrete_trait_impl(&fcu, drop_trait, vec_decl, vec_ty);
    register_concrete_trait_impl(&fcu, sync_trait, vec_decl, vec_ty);
    let vec_ptr_ty = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Pointer(vec_ty));
    let i32_ptr_ty = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Pointer(TermId::I32));
    let (_, slice_ty) = alloc_struct_type(&fcu, PackageId(0), "SliceI32", &[i32_ptr_ty]);
    let slice_ptr_ty = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Pointer(slice_ty));

    // `!Sync` std type (`RcI32` in PackageId(1) with NO `impl Sync`).
    let (_, rc_ty) = alloc_struct_type(&fcu, PackageId(1), "RcI32", &[TermId::USIZE]);
    let rc_ptr_ty = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Pointer(rc_ty));

    let vec_new = alloc_fn_decl(
        &fcu,
        "vec_new",
        ContractBoundary::Public,
        DeclFlags::empty(),
    );
    let vec_new_sig = publish_fn_sig(&fcu, vec_new, &[], vec_ty, &[]);
    let as_slice = alloc_fn_decl(
        &fcu,
        "vec_as_slice",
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
    let vec_push = alloc_fn_decl(
        &fcu,
        "vec_push",
        ContractBoundary::Public,
        DeclFlags::empty(),
    );
    let vec_push_sig = publish_fn_sig(
        &fcu,
        vec_push,
        &[vec_ptr_ty, TermId::I32],
        TermId::VOID,
        &[SignatureGuarantee::KillInterior(0)],
    );
    let slice_len = alloc_fn_decl(
        &fcu,
        "slice_len",
        ContractBoundary::Public,
        DeclFlags::IS_PURE,
    );
    let slice_len_sig = publish_fn_sig(&fcu, slice_len, &[slice_ptr_ty], TermId::USIZE, &[]);

    let grow_op = alloc_decl(
        &fcu,
        PackageId(0),
        DeclKind::Effect,
        ModuleId(0),
        "grow",
        ContractBoundary::Public,
        DeclFlags::IS_ASYNC_EFFECT,
        OptDeclId::NONE,
    );

    // Repro 1 + 2: `async grow() => || { vp.push(1); 0 }` while parent holds `sl = v.as_slice()` across `grow()#`
    let bad_async = alloc_fn_decl(
        &fcu,
        "bad_async_kill",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    publish_fn_sig(&fcu, bad_async, &[], TermId::USIZE, &[]);
    let mut b = new_builder(bad_async, ContractBoundary::Private);
    let v_loc = b.push_local(LocalMeta::new(
        tr(vec_ty),
        OptSymId::NONE,
        LocalFlags::MUTABLE,
        1,
    ));
    let vp_loc = b.push_local(LocalMeta::new(
        tr(vec_ptr_ty),
        OptSymId::NONE,
        LocalFlags::empty(),
        1,
    ));
    let sl_loc = b.push_local(LocalMeta::new(
        tr(slice_ty),
        OptSymId::NONE,
        LocalFlags::empty(),
        2,
    ));
    let cap_vp = b.push_local(LocalMeta::new(
        tr(vec_ptr_ty),
        OptSymId::NONE,
        LocalFlags::empty(),
        3,
    ));

    let vn_ref = b.emit_function(vec_new, tr(vec_new_sig), SPAN);
    let v_init = b.emit_call_simple(vn_ref, &[], tr(vec_ty), SPAN);
    let s1 = b.emit_let(v_loc, v_init, tr(TermId::VOID), SPAN);

    let v_e1 = b.emit_local(v_loc, tr(vec_ty), SPAN);
    let v_a1 = b.emit_address_of(v_e1, tr(vec_ptr_ty), SPAN);
    let s2 = b.emit_let(vp_loc, v_a1, tr(TermId::VOID), SPAN);

    let v_e2 = b.emit_local(v_loc, tr(vec_ty), SPAN);
    let v_a2 = b.emit_address_of(v_e2, tr(vec_ptr_ty), SPAN);
    let as_r = b.emit_function(as_slice, tr(as_slice_sig), SPAN);
    let sl_init = b.emit_call_simple(as_r, &[v_a2], tr(slice_ty), SPAN);
    let c1 = b.emit_let(sl_loc, sl_init, tr(TermId::VOID), SPAN);

    let req_grow = b.emit_effect_request(
        EffectOp {
            declaration: grow_op,
            arguments: ExtraSlice::EMPTY,
        },
        EffectAbi::Async,
        0,
        tr(TermId::VOID),
        &[],
        tr(TermId::I32),
        SPAN,
    );
    let sl_use = b.emit_local(sl_loc, tr(slice_ty), SPAN);
    let sl_addr = b.emit_address_of(sl_use, tr(slice_ptr_ty), SPAN);
    let sl_len_r = b.emit_function(slice_len, tr(slice_len_sig), SPAN);
    let c3 = b.emit_call_simple(sl_len_r, &[sl_addr], tr(TermId::USIZE), SPAN);
    let comp = b.emit_block(&[c1, req_grow], c3, tr(TermId::USIZE), SPAN);

    // Closure-wrapped async arm body capturing `vp`:
    let cap_init = b.emit_local(vp_loc, tr(vec_ptr_ty), SPAN);
    let cap_use = b.emit_local(cap_vp, tr(vec_ptr_ty), SPAN);
    let one = b.emit_lit_i64(1, tr(TermId::I32), SPAN);
    let push_r = b.emit_function(vec_push, tr(vec_push_sig), SPAN);
    let arm_push = b.emit_call_simple(push_r, &[cap_use, one], tr(TermId::VOID), SPAN);
    let z0 = b.emit_lit_i64(0, tr(TermId::I32), SPAN);
    let inner_body = b.emit_block(&[arm_push], z0, tr(TermId::I32), SPAN);
    let arm_clos = b.emit_closure(
        &[],
        &[CaptureSpec {
            binding: cap_vp,
            ty: tr(vec_ptr_ty),
            initializer: cap_init,
        }],
        inner_body,
        tr(TermId::ANY_TYPE),
        SPAN,
    );
    let p_wild = b.pat_wild(SPAN);
    let handle_e = b.emit_effect_handle(
        comp,
        &[EffectHandlerInput {
            operation: EffectOp {
                declaration: grow_op,
                arguments: ExtraSlice::EMPTY,
            },
            abi: EffectAbi::Async,
            is_inline: false,
            fallback: None,
            signature: tr(TermId::VOID),
            arms: &[MatchArmRef {
                pattern: p_wild,
                guard: ExprId::NONE,
                body: arm_clos,
            }],
        }],
        &[],
        tr(TermId::USIZE),
        SPAN,
    );
    let root = b.emit_block(&[s1, s2], handle_e, tr(TermId::USIZE), SPAN);
    attach_body(&fcu, bad_async, b.finish(root));

    let mut pt = fcu.per_thread(ThreadId::MAIN);
    let _ = verify_unit(&mut pt, VerifyKey::Decl(bad_async), &provider);
    let codes = diag_codes(&fcu);
    assert!(
        codes.contains(&diag_code::USE_AFTER_KILL),
        "0087: async Closure arm reallocating Vec must propagate E7302 to parent slice, got {:?}",
        codes
    );
    assert!(
        codes.contains(&diag_code::MUTABLE_BORROW_CONFLICT),
        "0087: async arm mutating captured outer Vec must also emit E7405, got {:?}",
        codes
    );

    // Repro 3: capturing `!Sync` `*RcI32` inside async arm must emit E7405!
    let rc_new = alloc_fn_decl(&fcu, "rc_new", ContractBoundary::Public, DeclFlags::empty());
    let rc_new_sig = publish_fn_sig(&fcu, rc_new, &[], rc_ty, &[]);
    let bad_rc = alloc_fn_decl(
        &fcu,
        "bad_async_rc_capture",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    publish_fn_sig(&fcu, bad_rc, &[], TermId::I32, &[]);
    let mut b2 = new_builder(bad_rc, ContractBoundary::Private);
    let r_loc = b2.push_local(LocalMeta::new(
        tr(rc_ty),
        OptSymId::NONE,
        LocalFlags::empty(),
        1,
    ));
    let rp_loc = b2.push_local(LocalMeta::new(
        tr(rc_ptr_ty),
        OptSymId::NONE,
        LocalFlags::empty(),
        1,
    ));
    let cap_rp = b2.push_local(LocalMeta::new(
        tr(rc_ptr_ty),
        OptSymId::NONE,
        LocalFlags::empty(),
        3,
    ));

    let rn_r = b2.emit_function(rc_new, tr(rc_new_sig), SPAN);
    let r_init = b2.emit_call_simple(rn_r, &[], tr(rc_ty), SPAN);
    let st1 = b2.emit_let(r_loc, r_init, tr(TermId::VOID), SPAN);
    let r_e = b2.emit_local(r_loc, tr(rc_ty), SPAN);
    let r_a = b2.emit_address_of(r_e, tr(rc_ptr_ty), SPAN);
    let st2 = b2.emit_let(rp_loc, r_a, tr(TermId::VOID), SPAN);

    let comp2 = b2.emit_effect_request(
        EffectOp {
            declaration: grow_op,
            arguments: ExtraSlice::EMPTY,
        },
        EffectAbi::Async,
        0,
        tr(TermId::VOID),
        &[],
        tr(TermId::I32),
        SPAN,
    );
    let cap_rp_init = b2.emit_local(rp_loc, tr(rc_ptr_ty), SPAN);
    let inner_ok = b2.emit_lit_i64(42, tr(TermId::I32), SPAN);
    let arm_clos2 = b2.emit_closure(
        &[],
        &[CaptureSpec {
            binding: cap_rp,
            ty: tr(rc_ptr_ty),
            initializer: cap_rp_init,
        }],
        inner_ok,
        tr(TermId::ANY_TYPE),
        SPAN,
    );
    let pw2 = b2.pat_wild(SPAN);
    let h2 = b2.emit_effect_handle(
        comp2,
        &[EffectHandlerInput {
            operation: EffectOp {
                declaration: grow_op,
                arguments: ExtraSlice::EMPTY,
            },
            abi: EffectAbi::Async,
            is_inline: false,
            fallback: None,
            signature: tr(TermId::VOID),
            arms: &[MatchArmRef {
                pattern: pw2,
                guard: ExprId::NONE,
                body: arm_clos2,
            }],
        }],
        &[],
        tr(TermId::I32),
        SPAN,
    );
    let root2 = b2.emit_block(&[st1, st2], h2, tr(TermId::I32), SPAN);
    attach_body(&fcu, bad_rc, b2.finish(root2));

    let res_rc = verify_unit(&mut pt, VerifyKey::Decl(bad_rc), &provider);
    assert!(
        res_rc.is_err() && diag_codes(&fcu).contains(&diag_code::MUTABLE_BORROW_CONFLICT),
        "0087: capturing `!Sync` `*RcI32` in async handler arm must emit E7405, got {:?}",
        diag_codes(&fcu)
    );

    // Positive case: read-only async arm capturing user struct `*Boxed { v: i32 }` (structurally Sync) must PASS!
    let (_, boxed_ty) = alloc_struct_type(&fcu, PackageId(0), "Boxed", &[TermId::I32]);
    let boxed_ptr_ty = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Pointer(boxed_ty));
    let boxed_new = alloc_fn_decl(
        &fcu,
        "boxed_new",
        ContractBoundary::Public,
        DeclFlags::empty(),
    );
    let boxed_new_sig = publish_fn_sig(&fcu, boxed_new, &[], boxed_ty, &[]);
    let ok_async = alloc_fn_decl(
        &fcu,
        "ok_async_readonly_boxed",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    publish_fn_sig(&fcu, ok_async, &[], TermId::I32, &[]);
    let mut b3 = new_builder(ok_async, ContractBoundary::Private);
    let bx_loc = b3.push_local(LocalMeta::new(
        tr(boxed_ty),
        OptSymId::NONE,
        LocalFlags::empty(),
        1,
    ));
    let bxp_loc = b3.push_local(LocalMeta::new(
        tr(boxed_ptr_ty),
        OptSymId::NONE,
        LocalFlags::empty(),
        1,
    ));
    let cap_bxp = b3.push_local(LocalMeta::new(
        tr(boxed_ptr_ty),
        OptSymId::NONE,
        LocalFlags::empty(),
        3,
    ));

    let bn3 = b3.emit_function(boxed_new, tr(boxed_new_sig), SPAN);
    let bx_i = b3.emit_call_simple(bn3, &[], tr(boxed_ty), SPAN);
    let st3a = b3.emit_let(bx_loc, bx_i, tr(TermId::VOID), SPAN);
    let bx_e = b3.emit_local(bx_loc, tr(boxed_ty), SPAN);
    let bx_a = b3.emit_address_of(bx_e, tr(boxed_ptr_ty), SPAN);
    let st3b = b3.emit_let(bxp_loc, bx_a, tr(TermId::VOID), SPAN);
    let comp3 = b3.emit_effect_request(
        EffectOp {
            declaration: grow_op,
            arguments: ExtraSlice::EMPTY,
        },
        EffectAbi::Async,
        0,
        tr(TermId::VOID),
        &[],
        tr(TermId::I32),
        SPAN,
    );
    let cap3_init = b3.emit_local(bxp_loc, tr(boxed_ptr_ty), SPAN);
    let inner3 = b3.emit_lit_i64(7, tr(TermId::I32), SPAN);
    let clos3 = b3.emit_closure(
        &[],
        &[CaptureSpec {
            binding: cap_bxp,
            ty: tr(boxed_ptr_ty),
            initializer: cap3_init,
        }],
        inner3,
        tr(TermId::ANY_TYPE),
        SPAN,
    );
    let pw3 = b3.pat_wild(SPAN);
    let h3 = b3.emit_effect_handle(
        comp3,
        &[EffectHandlerInput {
            operation: EffectOp {
                declaration: grow_op,
                arguments: ExtraSlice::EMPTY,
            },
            abi: EffectAbi::Async,
            is_inline: false,
            fallback: None,
            signature: tr(TermId::VOID),
            arms: &[MatchArmRef {
                pattern: pw3,
                guard: ExprId::NONE,
                body: clos3,
            }],
        }],
        &[],
        tr(TermId::I32),
        SPAN,
    );
    let root3 = b3.emit_block(&[st3a, st3b], h3, tr(TermId::I32), SPAN);
    attach_body(&fcu, ok_async, b3.finish(root3));

    assert!(
        verify_unit(&mut pt, VerifyKey::Decl(ok_async), &provider).is_ok(),
        "0087: read-only async arm capturing structurally Sync `*Boxed` must pass"
    );
}

#[test]
fn issue_0113_local_scrutinee_clear_drop_flag_attached_to_consuming_arm_not_scrutinee() {
    let mut fcu = Fcu::new(1);
    let (drop_trait, _) = setup_drop_and_linear_traits(&mut fcu);
    let provider = FcuVerifyProvider::new();

    let (drop_err_decl, drop_err_ty) =
        alloc_struct_type(&fcu, PackageId(0), "DropErr", &[TermId::I32]);
    register_concrete_trait_impl(&fcu, drop_trait, drop_err_decl, drop_err_ty);
    let err_res_ty = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::ErrorResult {
            errors: &[drop_err_ty],
            result: TermId::I32,
        },
    );
    let fail_fn = alloc_fn_decl(
        &fcu,
        "fail_drop",
        ContractBoundary::Public,
        DeclFlags::empty(),
    );
    let fail_sig = publish_fn_sig(&fcu, fail_fn, &[], err_res_ty, &[]);

    // `let res = fail_drop(); res match { v! => v, error _ => 10 }`
    let fn_decl = alloc_fn_decl(
        &fcu,
        "match_local_err",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    publish_fn_sig(&fcu, fn_decl, &[], TermId::I32, &[]);
    let mut b = new_builder(fn_decl, ContractBoundary::Private);
    let res_loc = b.push_local(LocalMeta::new(
        tr(err_res_ty),
        OptSymId::NONE,
        LocalFlags::empty(),
        1,
    ));
    let v_loc = b.push_local(LocalMeta::new(
        tr(TermId::I32),
        OptSymId::NONE,
        LocalFlags::empty(),
        2,
    ));
    let fref = b.emit_function(fail_fn, tr(fail_sig), SPAN);
    let init = b.emit_call_simple(fref, &[], tr(err_res_ty), SPAN);
    let s1 = b.emit_let(res_loc, init, tr(TermId::VOID), SPAN);
    let scrut = b.emit_local(res_loc, tr(err_res_ty), SPAN);
    let p_v = b.pat_binding(v_loc, PatId::NONE, SPAN);
    let p_ok = b.pat_error_result(OptTermId::NONE, p_v, SPAN);
    let b_ok = b.emit_local(v_loc, tr(TermId::I32), SPAN);
    let p_wild = b.pat_wild(SPAN);
    let p_err_wild = b.pat_error_result(OptTermId::some(TermId::ANY_TYPE), p_wild, SPAN);
    let b_err = b.emit_lit_i64(10, tr(TermId::I32), SPAN);
    let m = b.emit_match(
        scrut,
        MatchPlanIdx(0),
        &[
            MatchArmRef {
                pattern: p_ok,
                guard: ExprId::NONE,
                body: b_ok,
            },
            MatchArmRef {
                pattern: p_err_wild,
                guard: ExprId::NONE,
                body: b_err,
            },
        ],
        tr(TermId::I32),
        SPAN,
    );
    let root = b.emit_block(&[s1], m, tr(TermId::I32), SPAN);
    attach_body(&fcu, fn_decl, b.finish(root));

    let mut pt = fcu.per_thread(ThreadId::MAIN);
    let sid = verify_unit(&mut pt, VerifyKey::Decl(fn_decl), &provider)
        .expect("match_local_err should verify cleanly");
    let sum = fcu.summaries.get(sid).unwrap();
    let plan = fcu_verify::codec::decode_cleanup_plan(fcu.summaries.extra_slice(sum.cleanup_sites));
    let clear_sites: Vec<u32> = plan
        .sites
        .iter()
        .filter(|s| {
            s.local == res_loc && s.action == fcu_verify::codec::CleanupAction::ClearDropFlag
        })
        .map(|s| s.expr_id)
        .collect();
    assert!(
        !clear_sites.contains(&scrut.0),
        "0113: ClearDropFlag(res) must NOT be attached to pre-branch scrutinee `value` ({}), got {:?}",
        scrut.0,
        clear_sites
    );
    assert!(
        clear_sites.contains(&b_ok.0),
        "0113: ClearDropFlag(res) must be attached to consuming arm body ({}), got {:?}",
        b_ok.0,
        clear_sites
    );
}
