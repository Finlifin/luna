//! Soundness regression tests for Wave 8 `fcu_verify` fixes:
//! - Issue 0135: Diverging `EffectHandle` `computation` (e.g. `runtime_abort()`) MUST NOT leave
//!   `state.diverged = true` when a `Capturing` handler arm returns normally; subsequent `E7306`,
//!   `E7401`, `E7409`, and `ScopeExitDrop` cleanup sites remain fully enforced.
//! - Issue 0139: Recursive and mutually recursive private functions passed as `fn` pointers
//!   (`apply(fact, n - 1)`, `apply(fb, n - 1)`) are included in Tarjan private SCC discovery and
//!   verify without `E9001` cycle crashes.
//! - Issue 0140: Callee runtime `requires` preconditions are checked at call sites: statically
//!   false calls emit `E7504` in both `verified` and `safe` callers; unproven calls emit `E7504`
//!   in `verified` callers and clear `NO_TRAP_OR_UNWIND` in `safe` callers; proven calls pass.
//! - Issue 0142: Unannotated non-`unsafe` `pub fn` calling a mutator that kills a parameter's
//!   interior buffer (e.g. `v.push(...)`) is rejected with `E7301`, forcing explicit `outcomes`.

use std::sync::Arc;

use body_ir::{
    AnalUnitId, AtomicMemoryEffectKind, BodyIrBuilder, ContractBoundary as BodyBoundary, EffectAbi,
    EffectHandlerInput, EffectOp, ExprId, FunctionPhase, IntegerOp, LocalFlags, LocalMeta,
    MatchArmRef, PatId, SafetyLevel as BodySafety, SourceRange,
};
use fcu::decl_table::SignatureGuarantee;
use fcu::{
    AnalUnit, ContractBoundary, ContractData, DeclAttrBits, DeclFlags, DeclId, DeclKind, DeclMeta,
    DeclSigData, ExtraSlice, Fcu, FileId, ImplHeaderData, ImplPhase, ModuleId, NominalHeaderData,
    NominalLayoutData, OptDeclId, OptSymId, OptTermId, PackageId, SafetyLevel, StableDefHash128,
    TermId, ThreadId, TypeHeadKey, TypeRef, VerifyFlags, VerifyKey,
};
use fcu_verify::{CleanupAction, FcuVerifyProvider, decode_cleanup_plan, diag_code, verify_unit};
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
    safety_level: SafetyLevel,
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
            attrs: if safety_level == SafetyLevel::Verified {
                DeclAttrBits::VERIFIED
            } else {
                DeclAttrBits::empty()
            },
        },
    );
    fn_ty
}

fn new_builder(decl: DeclId, safety: BodySafety, boundary: BodyBoundary) -> BodyIrBuilder {
    BodyIrBuilder::new(
        AnalUnitId(AnalUnit::fn_verify(VerifyKey::Decl(decl)).pack_u64()),
        decl,
        FunctionPhase::Runtime,
        safety,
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

fn make_struct(fcu: &Fcu, name: &str, fields: &[(&str, TermId)]) -> (DeclId, TermId) {
    let decl = alloc_decl(
        fcu,
        DeclKind::Struct,
        name,
        ContractBoundary::Public,
        DeclFlags::empty(),
        OptDeclId::NONE,
    );
    let mut field_words = Vec::with_capacity(fields.len() * 2);
    for &(fname, fty) in fields {
        let fsym = fcu.pool.intern_sym(ThreadId::MAIN, fname);
        field_words.push(fsym.0);
        field_words.push(fty.0);
    }
    let field_slice = if field_words.is_empty() {
        ExtraSlice::EMPTY
    } else {
        fcu.pool.alloc_extra(ThreadId::MAIN, &field_words)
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

fn make_linear_struct(fcu: &Fcu, name: &str) -> (DeclId, TermId) {
    let linear_trait = alloc_decl(
        fcu,
        DeclKind::Trait,
        "Linear",
        ContractBoundary::Public,
        DeclFlags::empty(),
        OptDeclId::NONE,
    );
    let (decl, ty) = make_struct(fcu, name, &[("id", TermId::I32)]);
    let imp_decl = alloc_decl(
        fcu,
        DeclKind::Impl,
        "impl_linear",
        ContractBoundary::Public,
        DeclFlags::empty(),
        OptDeclId::NONE,
    );
    fcu.decls.impls.publish(
        imp_decl.0,
        ImplHeaderData {
            trait_decl: linear_trait,
            subject: ty,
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
        .lookup_bucket(linear_trait, TypeHeadKey::nominal(decl));
    existing.push(imp_decl);
    fcu.impl_index
        .publish_bucket(linear_trait, TypeHeadKey::nominal(decl), existing);
    (linear_trait, ty)
}

// ============================================================================
// Issue 0135: Diverging `EffectHandle` computation + returning `Capturing` arm
// ============================================================================

fn emit_diverging_handle_returning_zero(
    b: &mut BodyIrBuilder,
    fail_op: DeclId,
    abort_decl: DeclId,
    abort_fn_ty: TermId,
    extra_pre_stmt: Option<ExprId>,
) -> ExprId {
    let req = b.emit_effect_request(
        EffectOp {
            declaration: fail_op,
            arguments: ExtraSlice::EMPTY,
        },
        EffectAbi::Capturing,
        0,
        tr(TermId::VOID),
        &[],
        tr(TermId::UNIT),
        SPAN,
    );
    let abort_ref = b.emit_function(abort_decl, tr(abort_fn_ty), SPAN);
    let abort_call = b.emit_call_simple(abort_ref, &[], tr(TermId::NEVER), SPAN);
    let mut comp_stmts = Vec::new();
    if let Some(s) = extra_pre_stmt {
        comp_stmts.push(s);
    }
    comp_stmts.push(req);
    let comp = b.emit_block(&comp_stmts, abort_call, tr(TermId::NEVER), SPAN);

    let k_loc = b.push_local(LocalMeta::new(
        tr(TermId::CONTINUATION),
        OptSymId::NONE,
        LocalFlags::empty(),
        1,
    ));
    let p_k = b.pat_binding(k_loc, PatId::NONE, SPAN);
    let zero = b.emit_lit_i64(0, tr(TermId::I32), SPAN);
    b.emit_effect_handle(
        comp,
        &[EffectHandlerInput {
            operation: EffectOp {
                declaration: fail_op,
                arguments: ExtraSlice::EMPTY,
            },
            abi: EffectAbi::Capturing,
            is_inline: false,
            fallback: None,
            signature: tr(TermId::VOID),
            arms: &[MatchArmRef {
                pattern: p_k,
                guard: ExprId::NONE,
                body: zero,
            }],
        }],
        &[],
        tr(TermId::I32),
        SPAN,
    )
}

#[test]
fn issue_0135_diverging_effect_handle_preserves_e7306_e7401_e7409_and_drops() {
    let mut fcu = Fcu::new(1);
    let mut provider = FcuVerifyProvider::new();

    let fail_op = alloc_fn_decl(&fcu, "fail", ContractBoundary::Public, DeclFlags::empty());
    let abort_decl = alloc_fn_decl(
        &fcu,
        "runtime_abort",
        ContractBoundary::Public,
        DeclFlags::empty(),
    );
    let abort_fn_ty = publish_fn_sig(&fcu, abort_decl, &[], TermId::NEVER, &[], SafetyLevel::Safe);

    let (own_decl, own_ty) = make_struct(&fcu, "Own", &[("id", TermId::I32)]);
    provider.non_copy_types.insert(own_ty);
    provider.drop_types.insert(own_ty);

    let consume_decl = alloc_fn_decl(
        &fcu,
        "consume",
        ContractBoundary::Public,
        DeclFlags::empty(),
    );
    let consume_fn_ty = publish_fn_sig(
        &fcu,
        consume_decl,
        &[own_ty],
        TermId::UNIT,
        &[],
        SafetyLevel::Safe,
    );

    let ptr_i32 = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Pointer(TermId::I32));

    // Sub-test A: E7306 local stack pointer escape AFTER diverging EffectHandle.
    let f_e7306 = alloc_fn_decl(
        &fcu,
        "f_e7306",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    publish_fn_sig(&fcu, f_e7306, &[], ptr_i32, &[], SafetyLevel::Safe);
    {
        let mut b = new_builder(f_e7306, BodySafety::Safe, BodyBoundary::Private);
        let x_loc = b.push_local(LocalMeta::new(
            tr(TermId::I32),
            OptSymId::NONE,
            LocalFlags::empty(),
            1,
        ));
        let init_x = b.emit_lit_i64(42, tr(TermId::I32), SPAN);
        let s_let = b.emit_let(x_loc, init_x, tr(TermId::UNIT), SPAN);
        let s_handle =
            emit_diverging_handle_returning_zero(&mut b, fail_op, abort_decl, abort_fn_ty, None);
        let x_e = b.emit_local(x_loc, tr(TermId::I32), SPAN);
        let x_ref = b.emit_address_of(x_e, tr(ptr_i32), SPAN);
        let root = b.emit_block(&[s_let, s_handle], x_ref, tr(ptr_i32), SPAN);
        attach_body(&fcu, f_e7306, b.finish(root));
    }

    // Sub-test B1: E7401 double-move AFTER diverging EffectHandle.
    let f_e7401 = alloc_fn_decl(
        &fcu,
        "f_e7401",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    publish_fn_sig(
        &fcu,
        f_e7401,
        &[own_ty],
        TermId::UNIT,
        &[],
        SafetyLevel::Safe,
    );
    {
        let mut b = new_builder(f_e7401, BodySafety::Safe, BodyBoundary::Private);
        let a_loc = b.push_param(tr(own_ty), OptSymId::NONE, false);
        let s_handle =
            emit_diverging_handle_returning_zero(&mut b, fail_op, abort_decl, abort_fn_ty, None);
        let cf1 = b.emit_function(consume_decl, tr(consume_fn_ty), SPAN);
        let a1 = b.emit_local(a_loc, tr(own_ty), SPAN);
        let c1 = b.emit_call_simple(cf1, &[a1], tr(TermId::UNIT), SPAN);
        let cf2 = b.emit_function(consume_decl, tr(consume_fn_ty), SPAN);
        let a2 = b.emit_local(a_loc, tr(own_ty), SPAN);
        let c2 = b.emit_call_simple(cf2, &[a2], tr(TermId::UNIT), SPAN);
        let root = b.emit_block(&[s_handle, c1], c2, tr(TermId::UNIT), SPAN);
        attach_body(&fcu, f_e7401, b.finish(root));
    }

    // Sub-test B2: Move BEFORE `perform fail(); runtime_abort();`, then use AFTER handle -> E7401!
    let f_e7401_pre = alloc_fn_decl(
        &fcu,
        "f_e7401_pre",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    publish_fn_sig(
        &fcu,
        f_e7401_pre,
        &[own_ty],
        TermId::UNIT,
        &[],
        SafetyLevel::Safe,
    );
    {
        let mut b = new_builder(f_e7401_pre, BodySafety::Safe, BodyBoundary::Private);
        let a_loc = b.push_param(tr(own_ty), OptSymId::NONE, false);
        let cf1 = b.emit_function(consume_decl, tr(consume_fn_ty), SPAN);
        let a1 = b.emit_local(a_loc, tr(own_ty), SPAN);
        let c1 = b.emit_call_simple(cf1, &[a1], tr(TermId::UNIT), SPAN);
        let s_handle = emit_diverging_handle_returning_zero(
            &mut b,
            fail_op,
            abort_decl,
            abort_fn_ty,
            Some(c1),
        );
        let cf2 = b.emit_function(consume_decl, tr(consume_fn_ty), SPAN);
        let a2 = b.emit_local(a_loc, tr(own_ty), SPAN);
        let c2 = b.emit_call_simple(cf2, &[a2], tr(TermId::UNIT), SPAN);
        let root = b.emit_block(&[s_handle], c2, tr(TermId::UNIT), SPAN);
        attach_body(&fcu, f_e7401_pre, b.finish(root));
    }

    // Sub-test C: Live `Drop` local declared before diverging EffectHandle MUST still emit ScopeExitDrop!
    let f_drop = alloc_fn_decl(
        &fcu,
        "f_drop",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    publish_fn_sig(&fcu, f_drop, &[], TermId::I32, &[], SafetyLevel::Safe);
    {
        let mut b = new_builder(f_drop, BodySafety::Safe, BodyBoundary::Private);
        let d_loc = b.push_local(LocalMeta::new(
            tr(own_ty),
            OptSymId::NONE,
            LocalFlags::empty(),
            1,
        ));
        let field_v = b.emit_lit_i64(7, tr(TermId::I32), SPAN);
        let rec = b.emit_record(own_decl, &[field_v], tr(own_ty), SPAN);
        let s_let = b.emit_let(d_loc, rec, tr(TermId::UNIT), SPAN);
        let s_handle =
            emit_diverging_handle_returning_zero(&mut b, fail_op, abort_decl, abort_fn_ty, None);
        let ret_v = b.emit_lit_i64(99, tr(TermId::I32), SPAN);
        let root = b.emit_block(&[s_let, s_handle], ret_v, tr(TermId::I32), SPAN);
        attach_body(&fcu, f_drop, b.finish(root));
    }

    // Sub-test D: Unconsumed `Linear` local after diverging EffectHandle -> E7409!
    let (linear_trait, lin_ty) = make_linear_struct(&fcu, "Ticket");
    fcu.protocols.linear_trait = Some(linear_trait);
    provider.non_copy_types.insert(lin_ty);
    let f_e7409 = alloc_fn_decl(
        &fcu,
        "f_e7409",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    publish_fn_sig(
        &fcu,
        f_e7409,
        &[lin_ty],
        TermId::I32,
        &[],
        SafetyLevel::Safe,
    );
    {
        let mut b = new_builder(f_e7409, BodySafety::Safe, BodyBoundary::Private);
        let _t_loc = b.push_param(tr(lin_ty), OptSymId::NONE, false);
        let s_handle =
            emit_diverging_handle_returning_zero(&mut b, fail_op, abort_decl, abort_fn_ty, None);
        let ret_v = b.emit_lit_i64(1, tr(TermId::I32), SPAN);
        let root = b.emit_block(&[s_handle], ret_v, tr(TermId::I32), SPAN);
        attach_body(&fcu, f_e7409, b.finish(root));
    }

    let mut pt = fcu.per_thread(ThreadId::MAIN);

    assert!(verify_unit(&mut pt, VerifyKey::Decl(f_e7306), &provider).is_err());
    assert!(
        diag_codes_for(&fcu, f_e7306).contains(&diag_code::LOCAL_ADDRESS_ESCAPE),
        "expected E7306 after diverging EffectHandle, got {:?}",
        diag_codes_for(&fcu, f_e7306)
    );

    assert!(verify_unit(&mut pt, VerifyKey::Decl(f_e7401), &provider).is_err());
    assert!(
        diag_codes_for(&fcu, f_e7401).contains(&diag_code::DOUBLE_MOVE),
        "expected E7401 after diverging EffectHandle, got {:?}",
        diag_codes_for(&fcu, f_e7401)
    );

    assert!(verify_unit(&mut pt, VerifyKey::Decl(f_e7401_pre), &provider).is_err());
    assert!(
        diag_codes_for(&fcu, f_e7401_pre).contains(&diag_code::USE_AFTER_MOVE),
        "expected E7401 (USE_AFTER_MOVE) for pre-perform move before diverging EffectHandle, got {:?}",
        diag_codes_for(&fcu, f_e7401_pre)
    );

    let sid = verify_unit(&mut pt, VerifyKey::Decl(f_drop), &provider)
        .expect("f_drop should verify cleanly");
    let sum = fcu.summaries.get(sid).expect("published summary");
    let plan = decode_cleanup_plan(fcu.summaries.extra_slice(sum.cleanup_sites));
    assert!(
        plan.sites
            .iter()
            .any(|s| s.action == CleanupAction::ScopeExitDrop && s.drop_ty == own_ty),
        "expected ScopeExitDrop for live Drop local after diverging EffectHandle, got {:?}",
        plan.sites
    );

    assert!(verify_unit(&mut pt, VerifyKey::Decl(f_e7409), &provider).is_err());
    assert!(
        diag_codes_for(&fcu, f_e7409).contains(&diag_code::LINEAR_NOT_CONSUMED),
        "expected E7409 for unconsumed Linear after diverging EffectHandle, got {:?}",
        diag_codes_for(&fcu, f_e7409)
    );
}

// ============================================================================
// Issue 0139: Recursive / mutually recursive private fn passed as fn pointer
// ============================================================================

#[test]
fn issue_0139_recursive_fn_passed_as_fn_pointer_no_e9001_cycle() {
    let fcu = Fcu::new(1);
    let provider = FcuVerifyProvider::new();

    let unary_fn_ty = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Function {
            params: &[ParamSpec {
                ty: TermId::I32,
                sort: Sort::Runtime,
            }],
            result: TermId::I32,
        },
    );

    // `apply(f: fn(i32) -> i32, x: i32) -> i32 { f(x) }`
    let apply_decl = alloc_fn_decl(&fcu, "apply", ContractBoundary::Private, DeclFlags::empty());
    let apply_ty = publish_fn_sig(
        &fcu,
        apply_decl,
        &[unary_fn_ty, TermId::I32],
        TermId::I32,
        &[],
        SafetyLevel::Safe,
    );
    {
        let mut b = new_builder(apply_decl, BodySafety::Safe, BodyBoundary::Private);
        let f_loc = b.push_param(tr(unary_fn_ty), OptSymId::NONE, false);
        let x_loc = b.push_param(tr(TermId::I32), OptSymId::NONE, false);
        let fe = b.emit_local(f_loc, tr(unary_fn_ty), SPAN);
        let xe = b.emit_local(x_loc, tr(TermId::I32), SPAN);
        let call = b.emit_call_simple(fe, &[xe], tr(TermId::I32), SPAN);
        attach_body(&fcu, apply_decl, b.finish(call));
    }

    // Direct self-recursion via fn-pointer: `fact(n) { apply(fact, n) }`
    let fact_decl = alloc_fn_decl(&fcu, "fact", ContractBoundary::Private, DeclFlags::empty());
    publish_fn_sig(
        &fcu,
        fact_decl,
        &[TermId::I32],
        TermId::I32,
        &[],
        SafetyLevel::Safe,
    );
    {
        let mut b = new_builder(fact_decl, BodySafety::Safe, BodyBoundary::Private);
        let n_loc = b.push_param(tr(TermId::I32), OptSymId::NONE, false);
        let apply_ref = b.emit_function(apply_decl, tr(apply_ty), SPAN);
        let fact_ref = b.emit_function(fact_decl, tr(unary_fn_ty), SPAN);
        let ne = b.emit_local(n_loc, tr(TermId::I32), SPAN);
        let call = b.emit_call_simple(apply_ref, &[fact_ref, ne], tr(TermId::I32), SPAN);
        attach_body(&fcu, fact_decl, b.finish(call));
    }

    // Mutual recursion via fn-pointer: `fa(n) { apply(fb, n) }`, `fb(n) { apply(fa, n) }`
    let fa_decl = alloc_fn_decl(&fcu, "fa", ContractBoundary::Private, DeclFlags::empty());
    let fb_decl = alloc_fn_decl(&fcu, "fb", ContractBoundary::Private, DeclFlags::empty());
    publish_fn_sig(
        &fcu,
        fa_decl,
        &[TermId::I32],
        TermId::I32,
        &[],
        SafetyLevel::Safe,
    );
    publish_fn_sig(
        &fcu,
        fb_decl,
        &[TermId::I32],
        TermId::I32,
        &[],
        SafetyLevel::Safe,
    );
    for (self_d, other_d) in [(fa_decl, fb_decl), (fb_decl, fa_decl)] {
        let mut b = new_builder(self_d, BodySafety::Safe, BodyBoundary::Private);
        let n_loc = b.push_param(tr(TermId::I32), OptSymId::NONE, false);
        let apply_ref = b.emit_function(apply_decl, tr(apply_ty), SPAN);
        let other_ref = b.emit_function(other_d, tr(unary_fn_ty), SPAN);
        let ne = b.emit_local(n_loc, tr(TermId::I32), SPAN);
        let call = b.emit_call_simple(apply_ref, &[other_ref, ne], tr(TermId::I32), SPAN);
        attach_body(&fcu, self_d, b.finish(call));
    }

    let mut pt = fcu.per_thread(ThreadId::MAIN);
    assert!(
        verify_unit(&mut pt, VerifyKey::Decl(fact_decl), &provider).is_ok(),
        "self-recursive fn passed as fn pointer must not crash with E9001: {:?}",
        fcu.diags.sorted_diagnostics()
    );
    assert!(
        verify_unit(&mut pt, VerifyKey::Decl(fa_decl), &provider).is_ok(),
        "mutually recursive fn passed as fn pointer must not crash with E9001: {:?}",
        fcu.diags.sorted_diagnostics()
    );
    assert!(
        verify_unit(&mut pt, VerifyKey::Decl(fb_decl), &provider).is_ok(),
        "mutually recursive fn partner must verify cleanly"
    );
}

// ============================================================================
// Issue 0140: Callee runtime `requires` preconditions checked at call sites
// ============================================================================

#[test]
fn issue_0140_callee_requires_preconditions_enforced() {
    let fcu = Fcu::new(1);
    let provider = FcuVerifyProvider::new();

    // `verified fn safe_div(x: i32, d: i32) -> i32 where requires d != 0 and d != -1 { x / d }`
    let safe_div = alloc_fn_decl(
        &fcu,
        "safe_div",
        ContractBoundary::Public,
        DeclFlags::empty(),
    );
    let safe_div_ty = publish_fn_sig(
        &fcu,
        safe_div,
        &[TermId::I32, TermId::I32],
        TermId::I32,
        &[],
        SafetyLevel::Verified,
    );
    let pre_slice = fcu.pool.alloc_extra(ThreadId::MAIN, &[0]);
    fcu.decls.contracts.publish(
        safe_div.0,
        ContractData {
            preconditions: pre_slice,
            postconditions: ExtraSlice::EMPTY,
            decreases: ExtraSlice::EMPTY,
            outcomes: ExtraSlice::EMPTY,
            safety_level: SafetyLevel::Verified,
            boundary: ContractBoundary::Public,
        },
    );
    {
        let mut b = new_builder(safe_div, BodySafety::Verified, BodyBoundary::Public);
        let x_loc = b.push_param(tr(TermId::I32), OptSymId::NONE, false);
        let d_loc = b.push_param(tr(TermId::I32), OptSymId::NONE, false);
        let d0 = b.emit_local(d_loc, tr(TermId::I32), SPAN);
        let zero = b.emit_lit_i64(0, tr(TermId::I32), SPAN);
        let ne0 = b.emit_int_binary(IntegerOp::NotEqual, d0, zero, tr(TermId::BOOL), SPAN);
        let d1 = b.emit_local(d_loc, tr(TermId::I32), SPAN);
        let neg1 = b.emit_lit_i64(-1, tr(TermId::I32), SPAN);
        let nen1 = b.emit_int_binary(IntegerOp::NotEqual, d1, neg1, tr(TermId::BOOL), SPAN);
        b.set_preconditions(&[ne0, nen1]);
        let xe = b.emit_local(x_loc, tr(TermId::I32), SPAN);
        let de = b.emit_local(d_loc, tr(TermId::I32), SPAN);
        let div = b.emit_int_binary(IntegerOp::DivideTrunc, xe, de, tr(TermId::I32), SPAN);
        attach_body(&fcu, safe_div, b.finish(div));
    }

    // `verified fn ordered(a: i32, b: i32) -> i32 where requires a < b { a }`
    let ordered = alloc_fn_decl(
        &fcu,
        "ordered",
        ContractBoundary::Public,
        DeclFlags::empty(),
    );
    let ordered_ty = publish_fn_sig(
        &fcu,
        ordered,
        &[TermId::I32, TermId::I32],
        TermId::I32,
        &[],
        SafetyLevel::Verified,
    );
    fcu.decls.contracts.publish(
        ordered.0,
        ContractData {
            preconditions: pre_slice,
            postconditions: ExtraSlice::EMPTY,
            decreases: ExtraSlice::EMPTY,
            outcomes: ExtraSlice::EMPTY,
            safety_level: SafetyLevel::Verified,
            boundary: ContractBoundary::Public,
        },
    );
    {
        let mut b = new_builder(ordered, BodySafety::Verified, BodyBoundary::Public);
        let a_loc = b.push_param(tr(TermId::I32), OptSymId::NONE, false);
        let b_loc = b.push_param(tr(TermId::I32), OptSymId::NONE, false);
        let ae = b.emit_local(a_loc, tr(TermId::I32), SPAN);
        let be = b.emit_local(b_loc, tr(TermId::I32), SPAN);
        let lt = b.emit_int_binary(IntegerOp::Less, ae, be, tr(TermId::BOOL), SPAN);
        b.set_preconditions(&[lt]);
        let ret = b.emit_local(a_loc, tr(TermId::I32), SPAN);
        attach_body(&fcu, ordered, b.finish(ret));
    }

    // 1. `verified fn v_bad_zero()` calling `safe_div(10, 0)` -> E7504!
    let v_bad_zero = alloc_fn_decl(
        &fcu,
        "v_bad_zero",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    publish_fn_sig(
        &fcu,
        v_bad_zero,
        &[],
        TermId::I32,
        &[],
        SafetyLevel::Verified,
    );
    {
        let mut b = new_builder(v_bad_zero, BodySafety::Verified, BodyBoundary::Private);
        let callee = b.emit_function(safe_div, tr(safe_div_ty), SPAN);
        let a0 = b.emit_lit_i64(10, tr(TermId::I32), SPAN);
        let a1 = b.emit_lit_i64(0, tr(TermId::I32), SPAN);
        let call = b.emit_call_simple(callee, &[a0, a1], tr(TermId::I32), SPAN);
        attach_body(&fcu, v_bad_zero, b.finish(call));
    }

    // 2. `verified fn v_bad_unproven(d: i32)` calling `safe_div(10, d)` -> E7504!
    let v_bad_unproven = alloc_fn_decl(
        &fcu,
        "v_bad_unproven",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    publish_fn_sig(
        &fcu,
        v_bad_unproven,
        &[TermId::I32],
        TermId::I32,
        &[],
        SafetyLevel::Verified,
    );
    {
        let mut b = new_builder(v_bad_unproven, BodySafety::Verified, BodyBoundary::Private);
        let d_loc = b.push_param(tr(TermId::I32), OptSymId::NONE, false);
        let callee = b.emit_function(safe_div, tr(safe_div_ty), SPAN);
        let a0 = b.emit_lit_i64(10, tr(TermId::I32), SPAN);
        let a1 = b.emit_local(d_loc, tr(TermId::I32), SPAN);
        let call = b.emit_call_simple(callee, &[a0, a1], tr(TermId::I32), SPAN);
        attach_body(&fcu, v_bad_unproven, b.finish(call));
    }

    // 3. `verified fn v_ok_proven(x: i32, y: i32) where requires x < y { ordered(x, y) }` -> OK!
    let v_ok_proven = alloc_fn_decl(
        &fcu,
        "v_ok_proven",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    publish_fn_sig(
        &fcu,
        v_ok_proven,
        &[TermId::I32, TermId::I32],
        TermId::I32,
        &[],
        SafetyLevel::Verified,
    );
    {
        let mut b = new_builder(v_ok_proven, BodySafety::Verified, BodyBoundary::Private);
        let x_loc = b.push_param(tr(TermId::I32), OptSymId::NONE, false);
        let y_loc = b.push_param(tr(TermId::I32), OptSymId::NONE, false);
        let xp = b.emit_local(x_loc, tr(TermId::I32), SPAN);
        let yp = b.emit_local(y_loc, tr(TermId::I32), SPAN);
        let pre = b.emit_int_binary(IntegerOp::Less, xp, yp, tr(TermId::BOOL), SPAN);
        b.set_preconditions(&[pre]);
        let callee = b.emit_function(ordered, tr(ordered_ty), SPAN);
        let xa = b.emit_local(x_loc, tr(TermId::I32), SPAN);
        let ya = b.emit_local(y_loc, tr(TermId::I32), SPAN);
        let call = b.emit_call_simple(callee, &[xa, ya], tr(TermId::I32), SPAN);
        attach_body(&fcu, v_ok_proven, b.finish(call));
    }

    // 4. Non-verified `safe fn s_bad_zero()` calling `safe_div(10, 0)` -> E7504!
    let s_bad_zero = alloc_fn_decl(
        &fcu,
        "s_bad_zero",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    publish_fn_sig(&fcu, s_bad_zero, &[], TermId::I32, &[], SafetyLevel::Safe);
    {
        let mut b = new_builder(s_bad_zero, BodySafety::Safe, BodyBoundary::Private);
        let callee = b.emit_function(safe_div, tr(safe_div_ty), SPAN);
        let a0 = b.emit_lit_i64(10, tr(TermId::I32), SPAN);
        let a1 = b.emit_lit_i64(0, tr(TermId::I32), SPAN);
        let call = b.emit_call_simple(callee, &[a0, a1], tr(TermId::I32), SPAN);
        attach_body(&fcu, s_bad_zero, b.finish(call));
    }

    // 5. Non-verified `safe fn s_dyn_unproven(d: i32)` calling `safe_div(10, d)` -> OK, clears NO_TRAP_OR_UNWIND!
    let s_dyn_unproven = alloc_fn_decl(
        &fcu,
        "s_dyn_unproven",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    publish_fn_sig(
        &fcu,
        s_dyn_unproven,
        &[TermId::I32],
        TermId::I32,
        &[],
        SafetyLevel::Safe,
    );
    {
        let mut b = new_builder(s_dyn_unproven, BodySafety::Safe, BodyBoundary::Private);
        let d_loc = b.push_param(tr(TermId::I32), OptSymId::NONE, false);
        let callee = b.emit_function(safe_div, tr(safe_div_ty), SPAN);
        let a0 = b.emit_lit_i64(10, tr(TermId::I32), SPAN);
        let a1 = b.emit_local(d_loc, tr(TermId::I32), SPAN);
        let call = b.emit_call_simple(callee, &[a0, a1], tr(TermId::I32), SPAN);
        attach_body(&fcu, s_dyn_unproven, b.finish(call));
    }

    let mut pt = fcu.per_thread(ThreadId::MAIN);
    assert!(verify_unit(&mut pt, VerifyKey::Decl(safe_div), &provider).is_ok());
    assert!(verify_unit(&mut pt, VerifyKey::Decl(ordered), &provider).is_ok());

    assert!(verify_unit(&mut pt, VerifyKey::Decl(v_bad_zero), &provider).is_err());
    assert!(diag_codes_for(&fcu, v_bad_zero).contains(&diag_code::UNPROVEN_PREDICATE));

    assert!(verify_unit(&mut pt, VerifyKey::Decl(v_bad_unproven), &provider).is_err());
    assert!(diag_codes_for(&fcu, v_bad_unproven).contains(&diag_code::UNPROVEN_PREDICATE));

    assert!(
        verify_unit(&mut pt, VerifyKey::Decl(v_ok_proven), &provider).is_ok(),
        "proven relational precondition must pass: {:?}",
        fcu.diags.sorted_diagnostics()
    );

    assert!(verify_unit(&mut pt, VerifyKey::Decl(s_bad_zero), &provider).is_err());
    assert!(diag_codes_for(&fcu, s_bad_zero).contains(&diag_code::UNPROVEN_PREDICATE));

    let sid = verify_unit(&mut pt, VerifyKey::Decl(s_dyn_unproven), &provider)
        .expect("dynamic unproven precondition in safe fn relies on runtime guard");
    let sum = fcu.summaries.get(sid).expect("published summary");
    assert!(
        !sum.flags.contains(VerifyFlags::NO_TRAP_OR_UNWIND),
        "safe fn calling precondition-guarded callee with unproven args must NOT certify NO_TRAP_OR_UNWIND"
    );
}

// ============================================================================
// Issue 0142: Unannotated `pub fn` calling mutator with `kill` -> E7301
// ============================================================================

#[test]
fn issue_0142_unannotated_pub_fn_calling_kill_mutator_rejected_e7301() {
    let fcu = Fcu::new(1);
    let mut provider = FcuVerifyProvider::new();

    let (_, vec_ty) = make_struct(&fcu, "FakeVec", &[("len", TermId::USIZE)]);
    provider.non_copy_types.insert(vec_ty);
    provider.drop_types.insert(vec_ty);
    let ptr_vec = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Pointer(vec_ty));

    // `pub fn vec_push(v: *FakeVec) where outcomes kill(v.buffer())`
    let vec_push = alloc_fn_decl(
        &fcu,
        "vec_push",
        ContractBoundary::Public,
        DeclFlags::empty(),
    );
    let vec_push_ty = publish_fn_sig(
        &fcu,
        vec_push,
        &[ptr_vec],
        TermId::UNIT,
        &[SignatureGuarantee::KillInterior(0)],
        SafetyLevel::Safe,
    );
    let out_slice = fcu.pool.alloc_extra(ThreadId::MAIN, &[0]);
    fcu.decls.contracts.publish(
        vec_push.0,
        ContractData {
            preconditions: ExtraSlice::EMPTY,
            postconditions: ExtraSlice::EMPTY,
            decreases: ExtraSlice::EMPTY,
            outcomes: out_slice,
            safety_level: SafetyLevel::Safe,
            boundary: ContractBoundary::Public,
        },
    );

    // 1. Unannotated `pub fn grow_bad(v: *FakeVec) { vec_push(v); }` -> E7301!
    let grow_bad = alloc_fn_decl(
        &fcu,
        "grow_bad",
        ContractBoundary::Public,
        DeclFlags::empty(),
    );
    publish_fn_sig(
        &fcu,
        grow_bad,
        &[ptr_vec],
        TermId::UNIT,
        &[],
        SafetyLevel::Safe,
    );
    {
        let mut b = new_builder(grow_bad, BodySafety::Safe, BodyBoundary::Public);
        let v_loc = b.push_param(tr(ptr_vec), OptSymId::NONE, false);
        let callee = b.emit_function(vec_push, tr(vec_push_ty), SPAN);
        let ve = b.emit_local(v_loc, tr(ptr_vec), SPAN);
        let call = b.emit_call_simple(callee, &[ve], tr(TermId::UNIT), SPAN);
        attach_body(&fcu, grow_bad, b.finish(call));
    }

    // 2. Annotated `pub fn grow_ok(v: *FakeVec) where outcomes read(v) and write(v) and kill(v)` -> OK!
    let grow_ok = alloc_fn_decl(
        &fcu,
        "grow_ok",
        ContractBoundary::Public,
        DeclFlags::empty(),
    );
    publish_fn_sig(
        &fcu,
        grow_ok,
        &[ptr_vec],
        TermId::UNIT,
        &[SignatureGuarantee::KillInterior(0)],
        SafetyLevel::Safe,
    );
    fcu.decls.contracts.publish(
        grow_ok.0,
        ContractData {
            preconditions: ExtraSlice::EMPTY,
            postconditions: ExtraSlice::EMPTY,
            decreases: ExtraSlice::EMPTY,
            outcomes: out_slice,
            safety_level: SafetyLevel::Safe,
            boundary: ContractBoundary::Public,
        },
    );
    {
        let mut b = new_builder(grow_ok, BodySafety::Safe, BodyBoundary::Public);
        let v_loc = b.push_param(tr(ptr_vec), OptSymId::NONE, false);
        let v_eff_r = b.emit_local(v_loc, tr(ptr_vec), SPAN);
        let read_eff = b.emit_mem_effect_atomic(
            AtomicMemoryEffectKind::Read,
            v_eff_r,
            ExprId::NONE,
            tr(TermId::MEMORY_EFFECT),
            SPAN,
        );
        let v_eff_w = b.emit_local(v_loc, tr(ptr_vec), SPAN);
        let write_eff = b.emit_mem_effect_atomic(
            AtomicMemoryEffectKind::Write,
            v_eff_w,
            ExprId::NONE,
            tr(TermId::MEMORY_EFFECT),
            SPAN,
        );
        let v_eff_k = b.emit_local(v_loc, tr(ptr_vec), SPAN);
        let kill_eff = b.emit_mem_effect_atomic(
            AtomicMemoryEffectKind::Kill,
            v_eff_k,
            ExprId::NONE,
            tr(TermId::MEMORY_EFFECT),
            SPAN,
        );
        let rw = b.emit_mem_effect_join(read_eff, write_eff, tr(TermId::MEMORY_EFFECT), SPAN);
        let rwk = b.emit_mem_effect_join(rw, kill_eff, tr(TermId::MEMORY_EFFECT), SPAN);
        b.set_outcomes_unconditional(rwk, SPAN);
        let callee = b.emit_function(vec_push, tr(vec_push_ty), SPAN);
        let ve = b.emit_local(v_loc, tr(ptr_vec), SPAN);
        let call = b.emit_call_simple(callee, &[ve], tr(TermId::UNIT), SPAN);
        attach_body(&fcu, grow_ok, b.finish(call));
    }

    let mut pt = fcu.per_thread(ThreadId::MAIN);
    assert!(verify_unit(&mut pt, VerifyKey::Decl(grow_bad), &provider).is_err());
    assert!(
        diag_codes_for(&fcu, grow_bad).contains(&diag_code::OUTCOME_FOOTPRINT_EXCEEDED),
        "unannotated pub fn calling kill mutator must emit E7301, got {:?}",
        diag_codes_for(&fcu, grow_bad)
    );
    assert!(
        verify_unit(&mut pt, VerifyKey::Decl(grow_ok), &provider).is_ok(),
        "annotated pub fn with outcomes kill must pass: {:?}",
        fcu.diags.sorted_diagnostics()
    );
}
