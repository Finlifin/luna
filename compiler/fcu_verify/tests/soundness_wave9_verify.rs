//! Soundness regression tests for Wave 9 `fcu_verify` fixes:
//! - Issue 0145: Nested pattern destructuring of custom-`Drop` structs
//!   (`let (Guard { b, tag: _ }, _) = (g, 0);`) MUST enforce `E7408` and NEVER silently skip
//!   `Drop.drop(*self)`, while non-destructuring bindings (`let (g2, _) = (g, 0);`) pass.
//! - Issue 0146: `callable_borrows_of_expr` walks `Match`, `EffectHandle`, `CallPrep`, etc.
//!   so `let f = tag match { 1 => id_u8, _ => dummy }; with_cstr(f)` emits `E7304`.
//! - Issue 0148: Inter-procedural `NOCAPTURE` propagation: calling `ptr_addr` or any callee
//!   lacking `PointerParamAttrs::NOCAPTURE` marks the caller's parameter captured so LLVM never
//!   emits false `captures(none)`, while calls to private `NOCAPTURE` helpers retain `NOCAPTURE`.
//! - Issue 0152: By-value `self` `DynCall` is rejected (`E7407`) on borrowed `x.ref.dyn(Trait)`
//!   and non-owning `dyn Trait` parameters/fields/returns unless the trait implies `Copy`, while
//!   `*self` calls and local owned `x.dyn(Trait).consume()` continue to pass.
//! - Issue 0153: Impure `DynCall` records `FootprintKind::Kill(Param(p), Interior)` so wrapping
//!   `m.mutate()` in a private helper enforces `E7302` in callers and an unannotated `pub fn`
//!   helper enforces `E7301`, while `pure` trait methods do not invalidate caller views.

use std::sync::Arc;

use body_ir::{
    AnalUnitId, BodyIrBuilder, ContractBoundary as BodyBoundary, EffectAbi, EffectHandlerInput,
    EffectOp, ExprId, FunctionPhase, LocalFlags, LocalMeta, MatchArmRef, MatchPlanIdx, PatId,
    PatInlineLit, SafetyLevel as BodySafety, SourceRange,
};
use fcu::decl_table::SignatureGuarantee;
use fcu::{
    AnalUnit, ContractBoundary, DeclAttrBits, DeclFlags, DeclId, DeclKind, DeclMeta, DeclSigData,
    ExtraSlice, Fcu, FileId, ImplHeaderData, ImplPhase, ModuleId, NominalHeaderData,
    NominalLayoutData, OptDeclId, OptSymId, OptTermId, PackageId, SafetyLevel, StableDefHash128,
    TermId, ThreadId, TraitHeaderData, TypeHeadKey, TypeRef, VerifyKey,
};
use fcu_verify::{
    FcuVerifyProvider, FootprintKind, FootprintRootKind, PointerParamAttrs, decode_footprint,
    decode_param_contracts, diag_code, verify_unit,
};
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

fn attach_body(fcu: &Fcu, decl: DeclId, body: body_ir::BodyIr) {
    let handle = fcu.body_store.insert(Arc::new(body));
    fcu.decls.bodies.set(decl.0, handle);
}

fn diag_codes_for(fcu: &Fcu, decl: DeclId) -> Vec<u32> {
    let unit = AnalUnit::fn_verify(VerifyKey::Decl(decl));
    fcu.diags
        .sorted_diagnostics()
        .into_iter()
        .filter(|d| d.unit == unit)
        .filter_map(|d| d.code)
        .collect()
}

fn alloc_struct(fcu: &Fcu, name: &str, fields: &[(&str, TermId)]) -> (DeclId, TermId) {
    let decl = alloc_decl(
        fcu,
        DeclKind::Struct,
        name,
        ContractBoundary::Public,
        DeclFlags::empty(),
        OptDeclId::NONE,
    );
    let mut words = Vec::with_capacity(fields.len() * 2);
    for &(fname, fty) in fields {
        let sym = fcu.pool.intern_sym(ThreadId::MAIN, fname);
        words.push(sym.0);
        words.push(fty.0);
    }
    let field_slice = if words.is_empty() {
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
            fields: field_slice,
            variants: ExtraSlice::EMPTY,
            nf_result_ty: OptTermId::NONE,
        },
    );
    fcu.decls.layouts.publish(
        decl.0,
        NominalLayoutData {
            size_bytes: (fields.len().max(1) as u64) * 8,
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
) {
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
}

// ============================================================================
// Issue 0145: Nested pattern destructuring of custom-`Drop` structs
// ============================================================================

#[test]
fn issue_0145_nested_pattern_destructuring_custom_drop_rejected_e7408() {
    let mut fcu = Fcu::new(1);
    let drop_trait = setup_drop_trait(&mut fcu);
    let mut provider = FcuVerifyProvider::new();

    let (_, box_ty) = alloc_struct(&fcu, "BoxI32", &[("ptr", TermId::USIZE)]);
    provider.non_copy_types.insert(box_ty);
    provider.drop_types.insert(box_ty);

    // `Guard { b: BoxI32, tag: i32 }` whose `Drop.drop(*self)` reads `self.b` (field 0).
    let (guard_decl, guard_ty) =
        alloc_struct(&fcu, "Guard", &[("b", box_ty), ("tag", TermId::I32)]);
    provider.non_copy_types.insert(guard_ty);
    provider.drop_types.insert(guard_ty);
    let guard_ptr = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Pointer(guard_ty));
    let box_ptr = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Pointer(box_ty));
    let g_drop = alloc_fn_decl(&fcu, "drop", ContractBoundary::Private, DeclFlags::empty());
    publish_fn_sig(&fcu, g_drop, &[guard_ptr], TermId::VOID, &[]);
    {
        let mut b = new_builder(g_drop, BodyBoundary::Private);
        let s = b.push_param(tr(guard_ptr), OptSymId::NONE, false);
        let se = b.emit_local(s, tr(guard_ptr), SPAN);
        let pf0 = b.emit_ptr_field(se, OptDeclId::NONE, 0, tr(box_ptr), SPAN);
        let u = b.emit_unit(tr(TermId::VOID), SPAN);
        let root = b.emit_block(&[pf0], u, tr(TermId::VOID), SPAN);
        attach_body(&fcu, g_drop, b.finish(root));
    }
    register_drop_impl(&fcu, drop_trait, guard_decl, guard_ty, g_drop);

    // `QuietGuard { b: BoxI32, tag: i32 }` whose `Drop.drop(*self)` does NOT read `self.b`.
    let (qguard_decl, qguard_ty) =
        alloc_struct(&fcu, "QuietGuard", &[("b", box_ty), ("tag", TermId::I32)]);
    provider.non_copy_types.insert(qguard_ty);
    provider.drop_types.insert(qguard_ty);
    let qguard_ptr = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Pointer(qguard_ty));
    let qg_drop = alloc_fn_decl(&fcu, "drop", ContractBoundary::Private, DeclFlags::empty());
    publish_fn_sig(&fcu, qg_drop, &[qguard_ptr], TermId::VOID, &[]);
    {
        let mut b = new_builder(qg_drop, BodyBoundary::Private);
        let _s = b.push_param(tr(qguard_ptr), OptSymId::NONE, false);
        let u = b.emit_unit(tr(TermId::VOID), SPAN);
        attach_body(&fcu, qg_drop, b.finish(u));
    }
    register_drop_impl(&fcu, drop_trait, qguard_decl, qguard_ty, qg_drop);

    let tup_guard = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Tuple(&[guard_ty, TermId::I32]));
    let tup_qguard = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Tuple(&[qguard_ty, TermId::I32]));

    // Sub-test A: `let (Guard { b, tag: _ }, _) = (g, 0);` -> E7408!
    let bad_nested = alloc_fn_decl(
        &fcu,
        "bad_nested",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    publish_fn_sig(&fcu, bad_nested, &[guard_ty], box_ty, &[]);
    {
        let mut b = new_builder(bad_nested, BodyBoundary::Private);
        let g = b.push_param(tr(guard_ty), OptSymId::NONE, false);
        let b_loc = b.push_local(LocalMeta::new(
            tr(box_ty),
            OptSymId::NONE,
            LocalFlags::empty(),
            1,
        ));
        let ge = b.emit_local(g, tr(guard_ty), SPAN);
        let z = b.emit_lit_i64(0, tr(TermId::I32), SPAN);
        let pair = b.emit_tuple(&[ge, z], tr(tup_guard), SPAN);
        let pb = b.pat_binding(b_loc, PatId::NONE, SPAN);
        let pw1 = b.pat_wild(SPAN);
        let p_guard = b.pat_record(guard_decl, &[pb, pw1], SPAN);
        let pw2 = b.pat_wild(SPAN);
        let p_tup = b.pat_tuple(&[p_guard, pw2], SPAN);
        let lp = b.emit_let_pattern(
            p_tup,
            pair,
            ExprId::NONE,
            ExprId::NONE,
            tr(TermId::VOID),
            SPAN,
        );
        let ret = b.emit_local(b_loc, tr(box_ty), SPAN);
        let root = b.emit_block(&[lp], ret, tr(box_ty), SPAN);
        attach_body(&fcu, bad_nested, b.finish(root));
    }

    // Sub-test B: `let (QuietGuard { b, tag: _ }, _) = (qg, 0);` -> STILL E7408 (cannot skip Drop)!
    let bad_quiet = alloc_fn_decl(
        &fcu,
        "bad_quiet",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    publish_fn_sig(&fcu, bad_quiet, &[qguard_ty], box_ty, &[]);
    {
        let mut b = new_builder(bad_quiet, BodyBoundary::Private);
        let g = b.push_param(tr(qguard_ty), OptSymId::NONE, false);
        let b_loc = b.push_local(LocalMeta::new(
            tr(box_ty),
            OptSymId::NONE,
            LocalFlags::empty(),
            1,
        ));
        let ge = b.emit_local(g, tr(qguard_ty), SPAN);
        let z = b.emit_lit_i64(0, tr(TermId::I32), SPAN);
        let pair = b.emit_tuple(&[ge, z], tr(tup_qguard), SPAN);
        let pb = b.pat_binding(b_loc, PatId::NONE, SPAN);
        let pw1 = b.pat_wild(SPAN);
        let p_guard = b.pat_record(qguard_decl, &[pb, pw1], SPAN);
        let pw2 = b.pat_wild(SPAN);
        let p_tup = b.pat_tuple(&[p_guard, pw2], SPAN);
        let lp = b.emit_let_pattern(
            p_tup,
            pair,
            ExprId::NONE,
            ExprId::NONE,
            tr(TermId::VOID),
            SPAN,
        );
        let ret = b.emit_local(b_loc, tr(box_ty), SPAN);
        let root = b.emit_block(&[lp], ret, tr(box_ty), SPAN);
        attach_body(&fcu, bad_quiet, b.finish(root));
    }

    // Sub-test C: `let (g2, _) = (g, 0); g2` (whole binding, no destructuring) -> PASSES!
    let ok_bind = alloc_fn_decl(
        &fcu,
        "ok_bind",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    publish_fn_sig(&fcu, ok_bind, &[guard_ty], guard_ty, &[]);
    {
        let mut b = new_builder(ok_bind, BodyBoundary::Private);
        let g = b.push_param(tr(guard_ty), OptSymId::NONE, false);
        let g2 = b.push_local(LocalMeta::new(
            tr(guard_ty),
            OptSymId::NONE,
            LocalFlags::empty(),
            1,
        ));
        let ge = b.emit_local(g, tr(guard_ty), SPAN);
        let z = b.emit_lit_i64(0, tr(TermId::I32), SPAN);
        let pair = b.emit_tuple(&[ge, z], tr(tup_guard), SPAN);
        let pg2 = b.pat_binding(g2, PatId::NONE, SPAN);
        let pw = b.pat_wild(SPAN);
        let p_tup = b.pat_tuple(&[pg2, pw], SPAN);
        let lp = b.emit_let_pattern(
            p_tup,
            pair,
            ExprId::NONE,
            ExprId::NONE,
            tr(TermId::VOID),
            SPAN,
        );
        let ret = b.emit_local(g2, tr(guard_ty), SPAN);
        let root = b.emit_block(&[lp], ret, tr(guard_ty), SPAN);
        attach_body(&fcu, ok_bind, b.finish(root));
    }

    let mut pt = fcu.per_thread(ThreadId::MAIN);
    assert!(verify_unit(&mut pt, VerifyKey::Decl(bad_nested), &provider).is_err());
    assert!(
        diag_codes_for(&fcu, bad_nested).contains(&diag_code::PARTIAL_MOVE_USE),
        "0145: nested destructuring of Guard must emit E7408, got {:?}",
        diag_codes_for(&fcu, bad_nested)
    );

    assert!(verify_unit(&mut pt, VerifyKey::Decl(bad_quiet), &provider).is_err());
    assert!(
        diag_codes_for(&fcu, bad_quiet).contains(&diag_code::PARTIAL_MOVE_USE),
        "0145: nested destructuring of QuietGuard must also emit E7408 so Drop is never skipped, got {:?}",
        diag_codes_for(&fcu, bad_quiet)
    );

    assert!(
        verify_unit(&mut pt, VerifyKey::Decl(ok_bind), &provider).is_ok(),
        "0145: non-destructuring tuple binding `(g2, _) = (g, 0)` must pass: {:?}",
        fcu.diags.sorted_diagnostics()
    );
}

// ============================================================================
// Issue 0146: `Match` & `EffectHandle` preserve `callable_borrows_of_expr`
// ============================================================================

#[test]
fn issue_0146_match_and_effect_handle_preserve_callable_borrows_e7304() {
    let fcu = Fcu::new(1);
    let provider = FcuVerifyProvider::new();

    let ptr_u8 = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Pointer(TermId::U8));
    let cb_ty = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Function {
            params: &[ParamSpec {
                ty: ptr_u8,
                sort: Sort::Runtime,
            }],
            result: ptr_u8,
        },
    );

    // `id_u8(p: *u8) -> *u8 { p }` (borrows param 0)
    let id_u8 = alloc_fn_decl(&fcu, "id_u8", ContractBoundary::Private, DeclFlags::empty());
    publish_fn_sig(&fcu, id_u8, &[ptr_u8], ptr_u8, &[]);
    {
        let mut b = new_builder(id_u8, BodyBoundary::Private);
        let p = b.push_param(tr(ptr_u8), OptSymId::NONE, false);
        let pe = b.emit_local(p, tr(ptr_u8), SPAN);
        attach_body(&fcu, id_u8, b.finish(pe));
    }

    // `dummy(p: *u8) -> *u8` (public extern without reachability -> non-borrowing)
    let dummy = alloc_fn_decl(&fcu, "dummy", ContractBoundary::Public, DeclFlags::empty());
    publish_fn_sig(&fcu, dummy, &[ptr_u8], ptr_u8, &[]);

    // `with_cstr(f: fn(*u8) -> *u8) -> *u8` (passes local buffer to `f` and returns `f`'s result)
    let with_cstr = alloc_fn_decl(
        &fcu,
        "with_cstr",
        ContractBoundary::Public,
        DeclFlags::empty(),
    );
    let with_cstr_ty = publish_fn_sig(&fcu, with_cstr, &[cb_ty], ptr_u8, &[]);

    // Sub-test A: `let f = tag match { 1 => id_u8, _ => dummy }; with_cstr(f)` -> E7304!
    let bad_match = alloc_fn_decl(
        &fcu,
        "bad_match",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    publish_fn_sig(&fcu, bad_match, &[TermId::I32], ptr_u8, &[]);
    {
        let mut b = new_builder(bad_match, BodyBoundary::Private);
        let tag = b.push_param(tr(TermId::I32), OptSymId::NONE, false);
        let f_loc = b.push_local(LocalMeta::new(
            tr(cb_ty),
            OptSymId::NONE,
            LocalFlags::empty(),
            1,
        ));
        let tag_e = b.emit_local(tag, tr(TermId::I32), SPAN);
        let p1 = b.pat_lit_inline(PatInlineLit::I32(1), SPAN);
        let id_e = b.emit_function(id_u8, tr(cb_ty), SPAN);
        let pw = b.pat_wild(SPAN);
        let dum_e = b.emit_function(dummy, tr(cb_ty), SPAN);
        let m = b.emit_match(
            tag_e,
            MatchPlanIdx::NONE,
            &[
                MatchArmRef {
                    pattern: p1,
                    guard: ExprId::NONE,
                    body: id_e,
                },
                MatchArmRef {
                    pattern: pw,
                    guard: ExprId::NONE,
                    body: dum_e,
                },
            ],
            tr(cb_ty),
            SPAN,
        );
        let s_let = b.emit_let(f_loc, m, tr(TermId::VOID), SPAN);
        let wc_ref = b.emit_function(with_cstr, tr(with_cstr_ty), SPAN);
        let f_e = b.emit_local(f_loc, tr(cb_ty), SPAN);
        let call = b.emit_call_simple(wc_ref, &[f_e], tr(ptr_u8), SPAN);
        let root = b.emit_block(&[s_let], call, tr(ptr_u8), SPAN);
        attach_body(&fcu, bad_match, b.finish(root));
    }

    // Sub-test B: `let f = handle { dummy } with { op(k) => id_u8 }; with_cstr(f)` -> E7304!
    let eff_op = alloc_fn_decl(&fcu, "op", ContractBoundary::Public, DeclFlags::empty());
    let bad_handle = alloc_fn_decl(
        &fcu,
        "bad_handle",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    publish_fn_sig(&fcu, bad_handle, &[], ptr_u8, &[]);
    {
        let mut b = new_builder(bad_handle, BodyBoundary::Private);
        let f_loc = b.push_local(LocalMeta::new(
            tr(cb_ty),
            OptSymId::NONE,
            LocalFlags::empty(),
            1,
        ));
        let k_loc = b.push_local(LocalMeta::new(
            tr(TermId::CONTINUATION),
            OptSymId::NONE,
            LocalFlags::empty(),
            1,
        ));
        let dum_e = b.emit_function(dummy, tr(cb_ty), SPAN);
        let id_e = b.emit_function(id_u8, tr(cb_ty), SPAN);
        let pk = b.pat_binding(k_loc, PatId::NONE, SPAN);
        let h = b.emit_effect_handle(
            dum_e,
            &[EffectHandlerInput {
                operation: EffectOp {
                    declaration: eff_op,
                    arguments: ExtraSlice::EMPTY,
                },
                abi: EffectAbi::Capturing,
                is_inline: false,
                fallback: None,
                signature: tr(TermId::VOID),
                arms: &[MatchArmRef {
                    pattern: pk,
                    guard: ExprId::NONE,
                    body: id_e,
                }],
            }],
            &[],
            tr(cb_ty),
            SPAN,
        );
        let s_let = b.emit_let(f_loc, h, tr(TermId::VOID), SPAN);
        let wc_ref = b.emit_function(with_cstr, tr(with_cstr_ty), SPAN);
        let f_e = b.emit_local(f_loc, tr(cb_ty), SPAN);
        let call = b.emit_call_simple(wc_ref, &[f_e], tr(ptr_u8), SPAN);
        let root = b.emit_block(&[s_let], call, tr(ptr_u8), SPAN);
        attach_body(&fcu, bad_handle, b.finish(root));
    }

    // Sub-test C: non-borrowing `match` (`1 => dummy, _ => dummy`) -> PASSES!
    let ok_match = alloc_fn_decl(
        &fcu,
        "ok_match",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    publish_fn_sig(&fcu, ok_match, &[TermId::I32], ptr_u8, &[]);
    {
        let mut b = new_builder(ok_match, BodyBoundary::Private);
        let tag = b.push_param(tr(TermId::I32), OptSymId::NONE, false);
        let f_loc = b.push_local(LocalMeta::new(
            tr(cb_ty),
            OptSymId::NONE,
            LocalFlags::empty(),
            1,
        ));
        let tag_e = b.emit_local(tag, tr(TermId::I32), SPAN);
        let p1 = b.pat_lit_inline(PatInlineLit::I32(1), SPAN);
        let d1 = b.emit_function(dummy, tr(cb_ty), SPAN);
        let pw = b.pat_wild(SPAN);
        let d2 = b.emit_function(dummy, tr(cb_ty), SPAN);
        let m = b.emit_match(
            tag_e,
            MatchPlanIdx::NONE,
            &[
                MatchArmRef {
                    pattern: p1,
                    guard: ExprId::NONE,
                    body: d1,
                },
                MatchArmRef {
                    pattern: pw,
                    guard: ExprId::NONE,
                    body: d2,
                },
            ],
            tr(cb_ty),
            SPAN,
        );
        let s_let = b.emit_let(f_loc, m, tr(TermId::VOID), SPAN);
        let wc_ref = b.emit_function(with_cstr, tr(with_cstr_ty), SPAN);
        let f_e = b.emit_local(f_loc, tr(cb_ty), SPAN);
        let call = b.emit_call_simple(wc_ref, &[f_e], tr(ptr_u8), SPAN);
        let root = b.emit_block(&[s_let], call, tr(ptr_u8), SPAN);
        attach_body(&fcu, ok_match, b.finish(root));
    }

    let mut pt = fcu.per_thread(ThreadId::MAIN);
    assert!(verify_unit(&mut pt, VerifyKey::Decl(bad_match), &provider).is_err());
    assert!(
        diag_codes_for(&fcu, bad_match).contains(&diag_code::UNDECLARED_RETURN_REACHABILITY),
        "0146: match returning id_u8 must emit E7304, got {:?}",
        diag_codes_for(&fcu, bad_match)
    );

    assert!(verify_unit(&mut pt, VerifyKey::Decl(bad_handle), &provider).is_err());
    assert!(
        diag_codes_for(&fcu, bad_handle).contains(&diag_code::UNDECLARED_RETURN_REACHABILITY),
        "0146: EffectHandle returning id_u8 must emit E7304, got {:?}",
        diag_codes_for(&fcu, bad_handle)
    );

    assert!(
        verify_unit(&mut pt, VerifyKey::Decl(ok_match), &provider).is_ok(),
        "0146: match returning only non-borrowing callables must pass: {:?}",
        fcu.diags.sorted_diagnostics()
    );
}

// ============================================================================
// Issue 0148: Inter-procedural `NOCAPTURE` propagation
// ============================================================================

#[test]
fn issue_0148_interprocedural_nocapture_propagation() {
    let fcu = Fcu::new(1);
    let provider = FcuVerifyProvider::new();

    let ptr_i32 = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Pointer(TermId::I32));

    // `pub unsafe fn ptr_addr(p: *i32) -> usize` (public boundary without NOCAPTURE)
    let ptr_addr = alloc_fn_decl(
        &fcu,
        "ptr_addr",
        ContractBoundary::Public,
        DeclFlags::IS_UNSAFE,
    );
    let ptr_addr_ty = publish_fn_sig(
        &fcu,
        ptr_addr,
        &[ptr_i32],
        TermId::USIZE,
        &[SignatureGuarantee::Empty],
    );

    // `fn hide(p: *i32) -> usize { ptr_addr(p) }`
    let hide = alloc_fn_decl(&fcu, "hide", ContractBoundary::Private, DeclFlags::empty());
    let hide_ty = publish_fn_sig(&fcu, hide, &[ptr_i32], TermId::USIZE, &[]);
    {
        let mut b = new_builder(hide, BodyBoundary::Private);
        let p = b.push_param(tr(ptr_i32), OptSymId::NONE, false);
        let callee = b.emit_function(ptr_addr, tr(ptr_addr_ty), SPAN);
        let pe = b.emit_local(p, tr(ptr_i32), SPAN);
        let call = b.emit_call_simple(callee, &[pe], tr(TermId::USIZE), SPAN);
        attach_body(&fcu, hide, b.finish(call));
    }

    // `fn wrap_hide(p: *i32) -> usize { hide(p) }` (transitive private caller!)
    let wrap_hide = alloc_fn_decl(
        &fcu,
        "wrap_hide",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    publish_fn_sig(&fcu, wrap_hide, &[ptr_i32], TermId::USIZE, &[]);
    {
        let mut b = new_builder(wrap_hide, BodyBoundary::Private);
        let p = b.push_param(tr(ptr_i32), OptSymId::NONE, false);
        let callee = b.emit_function(hide, tr(hide_ty), SPAN);
        let pe = b.emit_local(p, tr(ptr_i32), SPAN);
        let call = b.emit_call_simple(callee, &[pe], tr(TermId::USIZE), SPAN);
        attach_body(&fcu, wrap_hide, b.finish(call));
    }

    // Positive control: `fn read_only(p: *i32) -> i32 { p.* }` and `fn call_read(p: *i32) -> i32 { read_only(p) }`
    let read_only = alloc_fn_decl(
        &fcu,
        "read_only",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    let read_only_ty = publish_fn_sig(&fcu, read_only, &[ptr_i32], TermId::I32, &[]);
    {
        let mut b = new_builder(read_only, BodyBoundary::Private);
        let p = b.push_param(tr(ptr_i32), OptSymId::NONE, false);
        let pe = b.emit_local(p, tr(ptr_i32), SPAN);
        let rd = b.emit_read_ptr(pe, tr(TermId::I32), SPAN);
        attach_body(&fcu, read_only, b.finish(rd));
    }
    let call_read = alloc_fn_decl(
        &fcu,
        "call_read",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    publish_fn_sig(&fcu, call_read, &[ptr_i32], TermId::I32, &[]);
    {
        let mut b = new_builder(call_read, BodyBoundary::Private);
        let p = b.push_param(tr(ptr_i32), OptSymId::NONE, false);
        let callee = b.emit_function(read_only, tr(read_only_ty), SPAN);
        let pe = b.emit_local(p, tr(ptr_i32), SPAN);
        let call = b.emit_call_simple(callee, &[pe], tr(TermId::I32), SPAN);
        attach_body(&fcu, call_read, b.finish(call));
    }

    let mut pt = fcu.per_thread(ThreadId::MAIN);

    let hide_sid = verify_unit(&mut pt, VerifyKey::Decl(hide), &provider).expect("hide verifies");
    let hide_pcs = decode_param_contracts(
        fcu.summaries
            .extra_slice(fcu.summaries.get(hide_sid).unwrap().param_contracts),
    );
    assert!(
        !hide_pcs.params[0]
            .ptr_attrs
            .contains(PointerParamAttrs::NOCAPTURE),
        "0148: `hide` calling `ptr_addr` must NOT certify NOCAPTURE, got {:?}",
        hide_pcs.params[0].ptr_attrs
    );

    let wrap_sid =
        verify_unit(&mut pt, VerifyKey::Decl(wrap_hide), &provider).expect("wrap_hide verifies");
    let wrap_pcs = decode_param_contracts(
        fcu.summaries
            .extra_slice(fcu.summaries.get(wrap_sid).unwrap().param_contracts),
    );
    assert!(
        !wrap_pcs.params[0]
            .ptr_attrs
            .contains(PointerParamAttrs::NOCAPTURE),
        "0148: `wrap_hide` calling `hide` must NOT certify NOCAPTURE, got {:?}",
        wrap_pcs.params[0].ptr_attrs
    );

    let cr_sid =
        verify_unit(&mut pt, VerifyKey::Decl(call_read), &provider).expect("call_read verifies");
    let cr_pcs = decode_param_contracts(
        fcu.summaries
            .extra_slice(fcu.summaries.get(cr_sid).unwrap().param_contracts),
    );
    assert!(
        cr_pcs.params[0]
            .ptr_attrs
            .contains(PointerParamAttrs::NOCAPTURE),
        "0148: `call_read` calling private NOCAPTURE `read_only` should retain NOCAPTURE, got {:?}",
        cr_pcs.params[0].ptr_attrs
    );
}

// ============================================================================
// Issue 0152: Borrowed / non-owning `dyn Trait` forbids by-value `self` DynCall
// ============================================================================

#[test]
fn issue_0152_borrowed_dyn_by_value_self_dispatch_rejected_e7407() {
    let mut fcu = Fcu::new(1);
    let mut provider = FcuVerifyProvider::new();

    let copy_trait = alloc_decl(
        &fcu,
        DeclKind::Trait,
        "Copy",
        ContractBoundary::Public,
        DeclFlags::empty(),
        OptDeclId::NONE,
    );
    fcu.protocols.copy_trait = Some(copy_trait);

    let consumer_trait = alloc_decl(
        &fcu,
        DeclKind::Trait,
        "Consumer",
        ContractBoundary::Public,
        DeclFlags::empty(),
        OptDeclId::NONE,
    );
    let consume_m = alloc_decl(
        &fcu,
        DeclKind::Function,
        "consume",
        ContractBoundary::TraitMethod,
        DeclFlags::empty(),
        OptDeclId::some(consumer_trait),
    );
    let read_m = alloc_decl(
        &fcu,
        DeclKind::Function,
        "read",
        ContractBoundary::TraitMethod,
        DeclFlags::empty(),
        OptDeclId::some(consumer_trait),
    );
    fcu.decls.traits.publish(
        consumer_trait.0,
        TraitHeaderData {
            self_param: TermId::ANY_TYPE,
            type_params: ExtraSlice::EMPTY,
            members: fcu
                .pool
                .alloc_extra(ThreadId::MAIN, &[consume_m.0, read_m.0]),
            member_phases: ExtraSlice::EMPTY,
            super_capabilities: ExtraSlice::EMPTY,
        },
    );

    // `CopyConsumer` with `Copy` supertrait: TLV tag=2, subj=ANY_TYPE, trait=copy_trait, arg_len=0
    let copy_consumer_trait = alloc_decl(
        &fcu,
        DeclKind::Trait,
        "CopyConsumer",
        ContractBoundary::Public,
        DeclFlags::empty(),
        OptDeclId::NONE,
    );
    let copy_consume_m = alloc_decl(
        &fcu,
        DeclKind::Function,
        "consume",
        ContractBoundary::TraitMethod,
        DeclFlags::empty(),
        OptDeclId::some(copy_consumer_trait),
    );
    let super_caps = fcu
        .pool
        .alloc_extra(ThreadId::MAIN, &[2, TermId::ANY_TYPE.0, copy_trait.0, 0]);
    fcu.decls.traits.publish(
        copy_consumer_trait.0,
        TraitHeaderData {
            self_param: TermId::ANY_TYPE,
            type_params: ExtraSlice::EMPTY,
            members: fcu.pool.alloc_extra(ThreadId::MAIN, &[copy_consume_m.0]),
            member_phases: ExtraSlice::EMPTY,
            super_capabilities: super_caps,
        },
    );

    let (_, tracked_ty) = alloc_struct(&fcu, "Tracked", &[("id", TermId::I32)]);
    provider.non_copy_types.insert(tracked_ty);
    provider.drop_types.insert(tracked_ty);
    let tracked_ptr = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Pointer(tracked_ty));

    let dyn_consumer_ty = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::TraitObject {
            interface: consumer_trait,
            args: &[],
        },
    );
    let dyn_copy_consumer_ty = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::TraitObject {
            interface: copy_consumer_trait,
            args: &[],
        },
    );

    // Sub-test A: `let d = x.ref.dyn(Consumer); d.consume();` -> E7407!
    let bad_borrowed = alloc_fn_decl(
        &fcu,
        "bad_borrowed",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    publish_fn_sig(&fcu, bad_borrowed, &[tracked_ty], TermId::I32, &[]);
    {
        let mut b = new_builder(bad_borrowed, BodyBoundary::Private);
        let x = b.push_param(tr(tracked_ty), OptSymId::NONE, false);
        let d = b.push_local(LocalMeta::new(
            tr(dyn_consumer_ty),
            OptSymId::NONE,
            LocalFlags::empty(),
            1,
        ));
        let xe = b.emit_local(x, tr(tracked_ty), SPAN);
        let xref = b.emit_address_of(xe, tr(tracked_ptr), SPAN);
        let cast = b.emit_dyn_cast(
            xref,
            consumer_trait,
            ExtraSlice::EMPTY,
            tr(tracked_ty),
            true,
            &[],
            &[],
            tr(dyn_consumer_ty),
            SPAN,
        );
        let s_let = b.emit_let(d, cast, tr(TermId::VOID), SPAN);
        let de = b.emit_local(d, tr(dyn_consumer_ty), SPAN);
        let call = b.emit_dyn_call(
            de,
            consumer_trait,
            ExtraSlice::EMPTY,
            consume_m,
            true,
            &[],
            &[],
            tr(TermId::I32),
            SPAN,
        );
        let root = b.emit_block(&[s_let], call, tr(TermId::I32), SPAN);
        attach_body(&fcu, bad_borrowed, b.finish(root));
    }

    // Sub-test B: helper bypass `fn sneak(d: dyn Consumer) -> i32 { d.consume() }` -> E7407!
    let bad_param = alloc_fn_decl(
        &fcu,
        "bad_param",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    publish_fn_sig(&fcu, bad_param, &[dyn_consumer_ty], TermId::I32, &[]);
    {
        let mut b = new_builder(bad_param, BodyBoundary::Private);
        let d = b.push_param(tr(dyn_consumer_ty), OptSymId::NONE, false);
        let de = b.emit_local(d, tr(dyn_consumer_ty), SPAN);
        let call = b.emit_dyn_call(
            de,
            consumer_trait,
            ExtraSlice::EMPTY,
            consume_m,
            true,
            &[],
            &[],
            tr(TermId::I32),
            SPAN,
        );
        attach_body(&fcu, bad_param, b.finish(call));
    }

    // Sub-test C: `*self` method on borrowed `x.ref.dyn(Consumer)` -> PASSES!
    let ok_borrow_ref = alloc_fn_decl(
        &fcu,
        "ok_borrow_ref",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    publish_fn_sig(&fcu, ok_borrow_ref, &[tracked_ty], TermId::I32, &[]);
    {
        let mut b = new_builder(ok_borrow_ref, BodyBoundary::Private);
        let x = b.push_param(tr(tracked_ty), OptSymId::NONE, false);
        let d = b.push_local(LocalMeta::new(
            tr(dyn_consumer_ty),
            OptSymId::NONE,
            LocalFlags::empty(),
            1,
        ));
        let xe = b.emit_local(x, tr(tracked_ty), SPAN);
        let xref = b.emit_address_of(xe, tr(tracked_ptr), SPAN);
        let cast = b.emit_dyn_cast(
            xref,
            consumer_trait,
            ExtraSlice::EMPTY,
            tr(tracked_ty),
            true,
            &[],
            &[],
            tr(dyn_consumer_ty),
            SPAN,
        );
        let s_let = b.emit_let(d, cast, tr(TermId::VOID), SPAN);
        let de = b.emit_local(d, tr(dyn_consumer_ty), SPAN);
        let call = b.emit_dyn_call(
            de,
            consumer_trait,
            ExtraSlice::EMPTY,
            read_m,
            false,
            &[],
            &[],
            tr(TermId::I32),
            SPAN,
        );
        let root = b.emit_block(&[s_let], call, tr(TermId::I32), SPAN);
        attach_body(&fcu, ok_borrow_ref, b.finish(root));
    }

    // Sub-test D: owned `let d = x.dyn(Consumer); d.consume();` -> PASSES!
    let ok_owned = alloc_fn_decl(
        &fcu,
        "ok_owned",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    publish_fn_sig(&fcu, ok_owned, &[tracked_ty], TermId::I32, &[]);
    {
        let mut b = new_builder(ok_owned, BodyBoundary::Private);
        let x = b.push_param(tr(tracked_ty), OptSymId::NONE, false);
        let d = b.push_local(LocalMeta::new(
            tr(dyn_consumer_ty),
            OptSymId::NONE,
            LocalFlags::empty(),
            1,
        ));
        let xe = b.emit_local(x, tr(tracked_ty), SPAN);
        let cast = b.emit_dyn_cast(
            xe,
            consumer_trait,
            ExtraSlice::EMPTY,
            tr(tracked_ty),
            false,
            &[],
            &[],
            tr(dyn_consumer_ty),
            SPAN,
        );
        let s_let = b.emit_let(d, cast, tr(TermId::VOID), SPAN);
        let de = b.emit_local(d, tr(dyn_consumer_ty), SPAN);
        let call = b.emit_dyn_call(
            de,
            consumer_trait,
            ExtraSlice::EMPTY,
            consume_m,
            true,
            &[],
            &[],
            tr(TermId::I32),
            SPAN,
        );
        let root = b.emit_block(&[s_let], call, tr(TermId::I32), SPAN);
        attach_body(&fcu, ok_owned, b.finish(root));
    }

    // Sub-test E: borrowed `dyn CopyConsumer` (trait implies Copy) calling by-value `consume` -> PASSES!
    let ok_copy_trait = alloc_fn_decl(
        &fcu,
        "ok_copy_trait",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    publish_fn_sig(
        &fcu,
        ok_copy_trait,
        &[dyn_copy_consumer_ty],
        TermId::I32,
        &[],
    );
    {
        let mut b = new_builder(ok_copy_trait, BodyBoundary::Private);
        let d = b.push_param(tr(dyn_copy_consumer_ty), OptSymId::NONE, false);
        let de = b.emit_local(d, tr(dyn_copy_consumer_ty), SPAN);
        let call = b.emit_dyn_call(
            de,
            copy_consumer_trait,
            ExtraSlice::EMPTY,
            copy_consume_m,
            true,
            &[],
            &[],
            tr(TermId::I32),
            SPAN,
        );
        attach_body(&fcu, ok_copy_trait, b.finish(call));
    }

    let mut pt = fcu.per_thread(ThreadId::MAIN);
    assert!(verify_unit(&mut pt, VerifyKey::Decl(bad_borrowed), &provider).is_err());
    assert!(
        diag_codes_for(&fcu, bad_borrowed).contains(&diag_code::MOVE_WHILE_BORROWED),
        "0152: borrowed x.ref.dyn(Consumer).consume() must emit E7407, got {:?}",
        diag_codes_for(&fcu, bad_borrowed)
    );

    assert!(verify_unit(&mut pt, VerifyKey::Decl(bad_param), &provider).is_err());
    assert!(
        diag_codes_for(&fcu, bad_param).contains(&diag_code::MOVE_WHILE_BORROWED),
        "0152: helper fn(d: dyn Consumer) calling d.consume() must emit E7407, got {:?}",
        diag_codes_for(&fcu, bad_param)
    );

    assert!(
        verify_unit(&mut pt, VerifyKey::Decl(ok_borrow_ref), &provider).is_ok(),
        "0152: borrowed *self DynCall must pass: {:?}",
        fcu.diags.sorted_diagnostics()
    );
    assert!(
        verify_unit(&mut pt, VerifyKey::Decl(ok_owned), &provider).is_ok(),
        "0152: local owned x.dyn(Consumer).consume() must pass: {:?}",
        fcu.diags.sorted_diagnostics()
    );
    assert!(
        verify_unit(&mut pt, VerifyKey::Decl(ok_copy_trait), &provider).is_ok(),
        "0152: Copy supertrait dyn CopyConsumer.consume() must pass: {:?}",
        fcu.diags.sorted_diagnostics()
    );
}

// ============================================================================
// Issue 0153: Impure `DynCall` records `FootprintKind::Kill` for Param
// ============================================================================

#[test]
fn issue_0153_impure_dyn_call_records_param_kill_and_enforces_e7302_e7301() {
    let fcu = Fcu::new(1);
    let mut provider = FcuVerifyProvider::new();

    let mutator_trait = alloc_decl(
        &fcu,
        DeclKind::Trait,
        "Mutator",
        ContractBoundary::Public,
        DeclFlags::empty(),
        OptDeclId::NONE,
    );
    let mutate_m = alloc_decl(
        &fcu,
        DeclKind::Function,
        "mutate",
        ContractBoundary::TraitMethod,
        DeclFlags::empty(),
        OptDeclId::some(mutator_trait),
    );
    let pure_read_m = alloc_decl(
        &fcu,
        DeclKind::Function,
        "pure_read",
        ContractBoundary::TraitMethod,
        DeclFlags::IS_PURE,
        OptDeclId::some(mutator_trait),
    );
    let dyn_mut_ty = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::TraitObject {
            interface: mutator_trait,
            args: &[],
        },
    );
    let ptr_i32 = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Pointer(TermId::I32));
    publish_fn_sig(&fcu, mutate_m, &[dyn_mut_ty], TermId::UNIT, &[]);
    publish_fn_sig(&fcu, pure_read_m, &[dyn_mut_ty], TermId::I32, &[]);

    let (_, holder_ty) = alloc_struct(&fcu, "VecHolder", &[("len", TermId::USIZE)]);
    provider.non_copy_types.insert(holder_ty);
    provider.drop_types.insert(holder_ty);
    let holder_ptr = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Pointer(holder_ty));

    // `get_elem(h: *VecHolder) -> &h.buffer() *i32`
    let get_elem = alloc_fn_decl(
        &fcu,
        "get_elem",
        ContractBoundary::Public,
        DeclFlags::IS_PURE,
    );
    let get_elem_ty = publish_fn_sig(
        &fcu,
        get_elem,
        &[holder_ptr],
        ptr_i32,
        &[SignatureGuarantee::Reach(0, &[])],
    );

    // 1. Private helper `fn call_mut(m: dyn Mutator) { m.mutate(); }`
    let call_mut = alloc_fn_decl(
        &fcu,
        "call_mut",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    let call_mut_ty = publish_fn_sig(&fcu, call_mut, &[dyn_mut_ty], TermId::UNIT, &[]);
    {
        let mut b = new_builder(call_mut, BodyBoundary::Private);
        let m = b.push_param(tr(dyn_mut_ty), OptSymId::NONE, false);
        let me = b.emit_local(m, tr(dyn_mut_ty), SPAN);
        let call = b.emit_dyn_call(
            me,
            mutator_trait,
            ExtraSlice::EMPTY,
            mutate_m,
            false,
            &[],
            &[],
            tr(TermId::UNIT),
            SPAN,
        );
        attach_body(&fcu, call_mut, b.finish(call));
    }

    // 2. Unannotated `pub fn call_mut_pub(m: dyn Mutator) { m.mutate(); }` -> E7301!
    let call_mut_pub = alloc_fn_decl(
        &fcu,
        "call_mut_pub",
        ContractBoundary::Public,
        DeclFlags::empty(),
    );
    publish_fn_sig(&fcu, call_mut_pub, &[dyn_mut_ty], TermId::UNIT, &[]);
    {
        let mut b = new_builder(call_mut_pub, BodyBoundary::Public);
        let m = b.push_param(tr(dyn_mut_ty), OptSymId::NONE, false);
        let me = b.emit_local(m, tr(dyn_mut_ty), SPAN);
        let call = b.emit_dyn_call(
            me,
            mutator_trait,
            ExtraSlice::EMPTY,
            mutate_m,
            false,
            &[],
            &[],
            tr(TermId::UNIT),
            SPAN,
        );
        attach_body(&fcu, call_mut_pub, b.finish(call));
    }

    // 3. Caller holding view `p = get_elem(h.ref)` across `call_mut(h.ref.dyn(Mutator))` -> E7302!
    let bad_caller = alloc_fn_decl(
        &fcu,
        "bad_caller",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    publish_fn_sig(&fcu, bad_caller, &[holder_ty], TermId::I32, &[]);
    {
        let mut b = new_builder(bad_caller, BodyBoundary::Private);
        let h = b.push_param(tr(holder_ty), OptSymId::NONE, true);
        let p = b.push_local(LocalMeta::new(
            tr(ptr_i32),
            OptSymId::NONE,
            LocalFlags::empty(),
            1,
        ));
        let d = b.push_local(LocalMeta::new(
            tr(dyn_mut_ty),
            OptSymId::NONE,
            LocalFlags::empty(),
            1,
        ));
        let h1 = b.emit_local(h, tr(holder_ty), SPAN);
        let hr1 = b.emit_address_of(h1, tr(holder_ptr), SPAN);
        let ge_fn = b.emit_function(get_elem, tr(get_elem_ty), SPAN);
        let get_c = b.emit_call_simple(ge_fn, &[hr1], tr(ptr_i32), SPAN);
        let s_p = b.emit_let(p, get_c, tr(TermId::VOID), SPAN);

        let h2 = b.emit_local(h, tr(holder_ty), SPAN);
        let hr2 = b.emit_address_of(h2, tr(holder_ptr), SPAN);
        let cast = b.emit_dyn_cast(
            hr2,
            mutator_trait,
            ExtraSlice::EMPTY,
            tr(holder_ty),
            true,
            &[],
            &[],
            tr(dyn_mut_ty),
            SPAN,
        );
        let s_d = b.emit_let(d, cast, tr(TermId::VOID), SPAN);

        let cm_fn = b.emit_function(call_mut, tr(call_mut_ty), SPAN);
        let de = b.emit_local(d, tr(dyn_mut_ty), SPAN);
        let s_call = b.emit_call_simple(cm_fn, &[de], tr(TermId::UNIT), SPAN);

        let pe = b.emit_local(p, tr(ptr_i32), SPAN);
        let rd = b.emit_read_ptr(pe, tr(TermId::I32), SPAN);
        let root = b.emit_block(&[s_p, s_d, s_call], rd, tr(TermId::I32), SPAN);
        attach_body(&fcu, bad_caller, b.finish(root));
    }

    // 4. Positive control: `fn call_pure(m: dyn Mutator) -> i32 { m.pure_read() }` -> NO Kill!
    let call_pure = alloc_fn_decl(
        &fcu,
        "call_pure",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    publish_fn_sig(&fcu, call_pure, &[dyn_mut_ty], TermId::I32, &[]);
    {
        let mut b = new_builder(call_pure, BodyBoundary::Private);
        let m = b.push_param(tr(dyn_mut_ty), OptSymId::NONE, false);
        let me = b.emit_local(m, tr(dyn_mut_ty), SPAN);
        let call = b.emit_dyn_call(
            me,
            mutator_trait,
            ExtraSlice::EMPTY,
            pure_read_m,
            false,
            &[],
            &[],
            tr(TermId::I32),
            SPAN,
        );
        attach_body(&fcu, call_pure, b.finish(call));
    }

    let mut pt = fcu.per_thread(ThreadId::MAIN);

    let cm_sid =
        verify_unit(&mut pt, VerifyKey::Decl(call_mut), &provider).expect("call_mut verifies");
    let cm_fp = decode_footprint(
        fcu.summaries
            .extra_slice(fcu.summaries.get(cm_sid).unwrap().footprint),
    );
    assert!(
        cm_fp.iter().any(|fp| fp.kind == FootprintKind::Kill
            && fp.root_kind == FootprintRootKind::Param
            && fp.slot == 0),
        "0153: `call_mut` must record FootprintKind::Kill(Param(0)), got {cm_fp:?}"
    );

    assert!(verify_unit(&mut pt, VerifyKey::Decl(call_mut_pub), &provider).is_err());
    assert!(
        diag_codes_for(&fcu, call_mut_pub).contains(&diag_code::OUTCOME_FOOTPRINT_EXCEEDED),
        "0153: unannotated pub fn calling impure DynCall must emit E7301, got {:?}",
        diag_codes_for(&fcu, call_mut_pub)
    );

    assert!(verify_unit(&mut pt, VerifyKey::Decl(bad_caller), &provider).is_err());
    assert!(
        diag_codes_for(&fcu, bad_caller).contains(&diag_code::USE_AFTER_KILL),
        "0153: caller holding view across call_mut(d) must emit E7302, got {:?}",
        diag_codes_for(&fcu, bad_caller)
    );

    let cp_sid =
        verify_unit(&mut pt, VerifyKey::Decl(call_pure), &provider).expect("call_pure verifies");
    let cp_fp = decode_footprint(
        fcu.summaries
            .extra_slice(fcu.summaries.get(cp_sid).unwrap().footprint),
    );
    assert!(
        !cp_fp.iter().any(|fp| fp.kind == FootprintKind::Kill),
        "0153: pure DynCall helper must NOT record FootprintKind::Kill, got {cp_fp:?}"
    );
}
