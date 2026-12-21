//! Soundness regression tests for Wave 5A `fcu_verify` fixes:
//! - Issue 0091: conditional `Copy` / `Linear` / `Drop` impl resolution checking generic type
//!   arguments and `where` bounds (`Reverse<i32>` Copy vs `Reverse<Owned>` non-Copy; `Boxy<i32>`
//!   affine vs `Boxy<Tok>` Linear).
//! - Issue 0086: `pub` ↔ `pub` and `pub` ↔ `private` same-package mutual recursion SCC cycle
//!   detection denying `P5` (`E7501`), `TERMINATES`, and `StackBoundKind::Bounded`.
//! - Issue 0089: `WritePtr` overwriting `Drop` containers bumps `interior_generation` (`E7302`),
//!   and rebinding a `Drop`-owning allocator invalidates live runtime-dependent handles (`E7302`).
//! - Issue 0100: `DynCall` propagates return reachability (`E7306`) and invalidates mutable
//!   pointer arguments (`E7302`).
//! - Issue 0101: closure `cap.binding.ref` return escape (`E7306`) and indirect `fn(*Vec) -> Slice`
//!   anchoring `interior_generation` (`E7302`).
//! - Issue 0102: container-write provenance propagation to `Param` targets (`E7306`) and
//!   `dst_slot >= 1` local containers (`E7302`).
//! - Issue 0103: generic `Rigid`/`Bound` `Sort::Type` parameters treated as potentially
//!   view-carrying in HOFs (`with_inner` `E7306`, `call_thunk` `E7302`).

use std::sync::Arc;

use body_ir::{
    AnalUnitId, AtomicMemoryEffectKind, BodyIrBuilder, CallArgument, CaptureSpec,
    ContractBoundary as BodyBoundary, ExprId, FunctionPhase, IntegerOp, LocalFlags, LocalMeta,
    SafetyLevel as BodySafety, SourceRange,
};
use fcu::decl_table::SignatureGuarantee;
use fcu::{
    AnalUnit, ContractBoundary, DeclAttrBits, DeclFlags, DeclId, DeclKind, DeclMeta, DeclSigData,
    ExtraSlice, Fcu, FileId, ImplHeaderData, ImplPhase, ModuleId, NominalHeaderData,
    NominalLayoutData, OptDeclId, OptSymId, OptTermId, PackageId, SafetyLevel, StableDefHash128,
    StackBoundKind, TermId, ThreadId, TypeHeadKey, TypeRef, VerifyFlags, VerifyKey,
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
    module: ModuleId,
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
        module,
        flags,
        hir_item: 0,
        name: sym,
        parent: OptDeclId::NONE,
        stable_hash: StableDefHash128::ZERO,
    })
}

fn alloc_fn_decl(fcu: &Fcu, name: &str, boundary: ContractBoundary, flags: DeclFlags) -> DeclId {
    alloc_decl(fcu, DeclKind::Function, ModuleId(0), name, boundary, flags)
}

fn publish_fn_sig_with_guarantees(
    fcu: &Fcu,
    decl: DeclId,
    param_tys: &[TermId],
    ret_ty: TermId,
    safety_level: SafetyLevel,
    attrs: DeclAttrBits,
    guarantees: &[SignatureGuarantee<'_>],
) {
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
}

fn publish_fn_sig(
    fcu: &Fcu,
    decl: DeclId,
    param_tys: &[TermId],
    ret_ty: TermId,
    safety_level: SafetyLevel,
    attrs: DeclAttrBits,
) {
    publish_fn_sig_with_guarantees(fcu, decl, param_tys, ret_ty, safety_level, attrs, &[]);
}

fn attach_body(fcu: &Fcu, decl: DeclId, body: body_ir::BodyIr) {
    let handle = fcu.body_store.insert(Arc::new(body));
    fcu.decls.bodies.set(decl.0, handle);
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

fn alloc_nominal_struct(fcu: &Fcu, name: &str, fields: &[(&str, TermId)]) -> (DeclId, TermId) {
    let decl = alloc_decl(
        fcu,
        DeclKind::Struct,
        ModuleId(0),
        name,
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    let mut words = Vec::with_capacity(fields.len() * 2);
    for &(fname, fty) in fields {
        let fsym = fcu.pool.intern_sym(ThreadId::MAIN, fname);
        words.push(fsym.0);
        words.push(fty.0);
    }
    let fields_slice = fcu.pool.alloc_extra(ThreadId::MAIN, &words);
    fcu.decls.nominals.publish(
        decl.0,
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
    fcu.decls.layouts.publish(
        decl.0,
        NominalLayoutData {
            size_bytes: (fields.len().max(1) * 8) as u64,
            align_bytes: 8,
            field_offsets: ExtraSlice::EMPTY,
            bit_packed_valid: false,
            is_formed_nullary: false,
        },
    );
    let ty = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Nominal { decl, args: &[] });
    (decl, ty)
}

fn alloc_trait(fcu: &Fcu, name: &str) -> DeclId {
    alloc_decl(
        fcu,
        DeclKind::Trait,
        ModuleId(0),
        name,
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    )
}

fn register_impl_with_clauses(
    fcu: &Fcu,
    trait_decl: DeclId,
    target_decl: DeclId,
    subject: TermId,
    clause_words: &[u32],
) {
    let imp_decl = alloc_decl(
        fcu,
        DeclKind::Impl,
        ModuleId(0),
        "impl",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    let clauses = if clause_words.is_empty() {
        ExtraSlice::EMPTY
    } else {
        fcu.pool.alloc_extra(ThreadId::MAIN, clause_words)
    };
    fcu.decls.impls.publish(
        imp_decl.0,
        ImplHeaderData {
            trait_decl,
            subject,
            type_params: ExtraSlice::EMPTY,
            clauses,
            phase: ImplPhase::Runtime,
            named_impl: OptSymId::NONE,
            assoc_recipes: ExtraSlice::EMPTY,
            methods: ExtraSlice::EMPTY,
        },
    );
    let mut existing = fcu
        .impl_index
        .lookup_bucket(trait_decl, TypeHeadKey::nominal(target_decl));
    existing.push(imp_decl);
    fcu.impl_index
        .publish_bucket(trait_decl, TypeHeadKey::nominal(target_decl), existing);
}

// ============================================================================
// Issue 0091 — Conditional Copy / Linear / Drop Checking Type Args & Where Bounds
// ============================================================================

#[test]
fn issue_0091_conditional_copy_and_linear_check_where_bounds() {
    let mut fcu = Fcu::new(1);
    let copy_trait = alloc_trait(&fcu, "Copy");
    let linear_trait = alloc_trait(&fcu, "Linear");
    let drop_trait = alloc_trait(&fcu, "Drop");
    let must_consume = alloc_trait(&fcu, "MustConsume");
    fcu.protocols.copy_trait = Some(copy_trait);
    fcu.protocols.linear_trait = Some(linear_trait);
    fcu.protocols.drop_trait = Some(drop_trait);

    let bound_t = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Bound {
            depth: 0,
            index: 0,
            sort: Sort::Type,
        },
    );

    // `struct Reverse<T> { inner: T }` + `impl Copy for Reverse<T> where T :- Copy {}`
    let (rev_decl, _) = alloc_nominal_struct(&fcu, "Reverse", &[("inner", bound_t)]);
    let rev_of_t = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Nominal {
            decl: rev_decl,
            args: &[bound_t],
        },
    );
    // TLV clause_tag::TRAIT_BOUND = 2: [2, subject, trait_decl, arg_count]
    register_impl_with_clauses(
        &fcu,
        copy_trait,
        rev_decl,
        rev_of_t,
        &[2, bound_t.0, copy_trait.0, 0],
    );

    // Non-Copy `struct Owned { id: i32 }` + `impl Drop for Owned {}`
    let (owned_decl, owned_ty) = alloc_nominal_struct(&fcu, "Owned", &[("id", TermId::I32)]);
    register_impl_with_clauses(&fcu, drop_trait, owned_decl, owned_ty, &[]);

    let rev_owned_ty = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Nominal {
            decl: rev_decl,
            args: &[owned_ty],
        },
    );
    let rev_i32_ty = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Nominal {
            decl: rev_decl,
            args: &[TermId::I32],
        },
    );

    // `struct Boxy<T> { val: T }` + `impl Linear for Boxy<T> where T :- MustConsume {}`
    let (boxy_decl, _) = alloc_nominal_struct(&fcu, "Boxy", &[("val", bound_t)]);
    let boxy_of_t = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Nominal {
            decl: boxy_decl,
            args: &[bound_t],
        },
    );
    register_impl_with_clauses(
        &fcu,
        linear_trait,
        boxy_decl,
        boxy_of_t,
        &[2, bound_t.0, must_consume.0, 0],
    );

    let (tok_decl, tok_ty) = alloc_nominal_struct(&fcu, "Tok", &[("id", TermId::I32)]);
    register_impl_with_clauses(&fcu, must_consume, tok_decl, tok_ty, &[]);

    let boxy_i32_ty = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Nominal {
            decl: boxy_decl,
            args: &[TermId::I32],
        },
    );
    let boxy_tok_ty = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Nominal {
            decl: boxy_decl,
            args: &[tok_ty],
        },
    );

    let provider = FcuVerifyProvider::new();
    let mut pt = fcu.per_thread(ThreadId::MAIN);

    // 1. Double-moving `Reverse<Owned>` MUST fail with E7402 (`DOUBLE_MOVE`).
    let bad_rev = alloc_fn_decl(
        &fcu,
        "double_move_reverse_owned",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    publish_fn_sig(
        &fcu,
        bad_rev,
        &[rev_owned_ty],
        TermId::I32,
        SafetyLevel::Safe,
        DeclAttrBits::empty(),
    );
    {
        let mut b = new_builder(bad_rev, BodySafety::Safe, BodyBoundary::Public);
        let p_r = b.push_param(tr(rev_owned_ty), OptSymId::NONE, false);
        let r1 = b.push_local(LocalMeta::new(
            tr(rev_owned_ty),
            OptSymId::NONE,
            LocalFlags::empty(),
            0,
        ));
        let r2 = b.push_local(LocalMeta::new(
            tr(rev_owned_ty),
            OptSymId::NONE,
            LocalFlags::empty(),
            0,
        ));
        let u1 = b.emit_local(p_r, tr(rev_owned_ty), SPAN);
        let l1 = b.emit_let(r1, u1, tr(TermId::VOID), SPAN);
        let u2 = b.emit_local(p_r, tr(rev_owned_ty), SPAN);
        let l2 = b.emit_let(r2, u2, tr(TermId::VOID), SPAN);
        let z0 = b.emit_lit_i64(0, tr(TermId::I32), SPAN);
        let root = b.emit_block(&[l1, l2], z0, tr(TermId::I32), SPAN);
        attach_body(&fcu, bad_rev, b.finish(root));
    }
    let err_rev = verify_unit(&mut pt, VerifyKey::Decl(bad_rev), &provider)
        .expect_err("Reverse<Owned> is NOT Copy; double-move MUST fail");
    assert_eq!(
        fcu.diags.get(err_rev).unwrap().code,
        Some(diag_code::DOUBLE_MOVE)
    );

    // 2. Double-moving `Reverse<i32>` MUST succeed (`i32 :- Copy`).
    let ok_rev = alloc_fn_decl(
        &fcu,
        "double_move_reverse_i32",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    publish_fn_sig(
        &fcu,
        ok_rev,
        &[rev_i32_ty],
        TermId::I32,
        SafetyLevel::Safe,
        DeclAttrBits::empty(),
    );
    {
        let mut b = new_builder(ok_rev, BodySafety::Safe, BodyBoundary::Public);
        let p_r = b.push_param(tr(rev_i32_ty), OptSymId::NONE, false);
        let r1 = b.push_local(LocalMeta::new(
            tr(rev_i32_ty),
            OptSymId::NONE,
            LocalFlags::empty(),
            0,
        ));
        let r2 = b.push_local(LocalMeta::new(
            tr(rev_i32_ty),
            OptSymId::NONE,
            LocalFlags::empty(),
            0,
        ));
        let u1 = b.emit_local(p_r, tr(rev_i32_ty), SPAN);
        let l1 = b.emit_let(r1, u1, tr(TermId::VOID), SPAN);
        let u2 = b.emit_local(p_r, tr(rev_i32_ty), SPAN);
        let l2 = b.emit_let(r2, u2, tr(TermId::VOID), SPAN);
        let z0 = b.emit_lit_i64(0, tr(TermId::I32), SPAN);
        let root = b.emit_block(&[l1, l2], z0, tr(TermId::I32), SPAN);
        attach_body(&fcu, ok_rev, b.finish(root));
    }
    verify_unit(&mut pt, VerifyKey::Decl(ok_rev), &provider)
        .expect("Reverse<i32> IS Copy and must allow copying");

    // 3. Dropping `Boxy<i32>` MUST succeed (`i32 !:- MustConsume`, so NOT Linear!).
    let ok_boxy = alloc_fn_decl(
        &fcu,
        "drop_boxy_i32_not_linear",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    publish_fn_sig(
        &fcu,
        ok_boxy,
        &[boxy_i32_ty],
        TermId::I32,
        SafetyLevel::Safe,
        DeclAttrBits::empty(),
    );
    {
        let mut b = new_builder(ok_boxy, BodySafety::Safe, BodyBoundary::Public);
        let _p = b.push_param(tr(boxy_i32_ty), OptSymId::NONE, false);
        let z0 = b.emit_lit_i64(0, tr(TermId::I32), SPAN);
        attach_body(&fcu, ok_boxy, b.finish(z0));
    }
    verify_unit(&mut pt, VerifyKey::Decl(ok_boxy), &provider)
        .expect("Boxy<i32> does not satisfy MustConsume so it is NOT Linear");

    // 4. Dropping `Boxy<Tok>` MUST fail with E7409 (`Tok :- MustConsume`, so IS Linear!).
    let bad_boxy = alloc_fn_decl(
        &fcu,
        "drop_boxy_tok_is_linear",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    publish_fn_sig(
        &fcu,
        bad_boxy,
        &[boxy_tok_ty],
        TermId::I32,
        SafetyLevel::Safe,
        DeclAttrBits::empty(),
    );
    {
        let mut b = new_builder(bad_boxy, BodySafety::Safe, BodyBoundary::Public);
        let _p = b.push_param(tr(boxy_tok_ty), OptSymId::NONE, false);
        let z0 = b.emit_lit_i64(0, tr(TermId::I32), SPAN);
        attach_body(&fcu, bad_boxy, b.finish(z0));
    }
    let err_boxy = verify_unit(&mut pt, VerifyKey::Decl(bad_boxy), &provider)
        .expect_err("Boxy<Tok> IS Linear; dropping without consuming MUST fail E7409");
    assert_eq!(
        fcu.diags.get(err_boxy).unwrap().code,
        Some(diag_code::LINEAR_NOT_CONSUMED)
    );
}

// ============================================================================
// Issue 0086 — Public & Cross-Boundary Mutual Recursion Cycle Detection
// ============================================================================

#[test]
fn issue_0086_pub_and_pub_priv_mutual_recursion_denied_p5_and_terminates() {
    let fcu = Fcu::new(1);
    let provider = FcuVerifyProvider::new();
    let mut pt = fcu.per_thread(ThreadId::MAIN);

    let p5_attrs = DeclAttrBits::PURITY_P5;

    // 1. `pub verified fn ping` ↔ `pub verified fn pong` declared P5 -> MUST fail E7501!
    let ping = alloc_fn_decl(
        &fcu,
        "pub_ping",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC | DeclFlags::IS_PURE,
    );
    let pong = alloc_fn_decl(
        &fcu,
        "pub_pong",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC | DeclFlags::IS_PURE,
    );
    publish_fn_sig(
        &fcu,
        ping,
        &[TermId::I32],
        TermId::I32,
        SafetyLevel::Verified,
        p5_attrs,
    );
    publish_fn_sig(
        &fcu,
        pong,
        &[TermId::I32],
        TermId::I32,
        SafetyLevel::Verified,
        p5_attrs,
    );
    let ping_sig = fcu.decls.sigs.get(ping.0).unwrap().sig;
    let pong_sig = fcu.decls.sigs.get(pong.0).unwrap().sig;
    {
        let mut b = new_builder(ping, BodySafety::Verified, BodyBoundary::Public);
        let p = b.push_param(tr(TermId::I32), OptSymId::NONE, false);
        let pv = b.emit_local(p, tr(TermId::I32), SPAN);
        let callee = b.emit_function(pong, tr(pong_sig), SPAN);
        let call = b.emit_call_simple(callee, &[pv], tr(TermId::I32), SPAN);
        attach_body(&fcu, ping, b.finish(call));
    }
    {
        let mut b = new_builder(pong, BodySafety::Verified, BodyBoundary::Public);
        let p = b.push_param(tr(TermId::I32), OptSymId::NONE, false);
        let pv = b.emit_local(p, tr(TermId::I32), SPAN);
        let callee = b.emit_function(ping, tr(ping_sig), SPAN);
        let call = b.emit_call_simple(callee, &[pv], tr(TermId::I32), SPAN);
        attach_body(&fcu, pong, b.finish(call));
    }
    let err_ping = verify_unit(&mut pt, VerifyKey::Decl(ping), &provider)
        .expect_err("pub <-> pub mutual recursion MUST NOT satisfy P5");
    assert_eq!(
        fcu.diags.get(err_ping).unwrap().code,
        Some(diag_code::PURE_VIOLATION)
    );

    // 2. `pub fn entry_pub` ↔ `private fn helper_priv` (non-P5) -> MUST NOT certify TERMINATES
    //    and MUST get `StackBoundKind::Unbounded`!
    let entry_pub = alloc_fn_decl(
        &fcu,
        "entry_pub_nonp5",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    let helper_priv = alloc_fn_decl(
        &fcu,
        "helper_priv_nonp5",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    publish_fn_sig(
        &fcu,
        entry_pub,
        &[TermId::I32],
        TermId::I32,
        SafetyLevel::Safe,
        DeclAttrBits::empty(),
    );
    publish_fn_sig(
        &fcu,
        helper_priv,
        &[TermId::I32],
        TermId::I32,
        SafetyLevel::Safe,
        DeclAttrBits::empty(),
    );
    let ep_sig = fcu.decls.sigs.get(entry_pub.0).unwrap().sig;
    let hp_sig = fcu.decls.sigs.get(helper_priv.0).unwrap().sig;
    {
        let mut b = new_builder(entry_pub, BodySafety::Safe, BodyBoundary::Public);
        let p = b.push_param(tr(TermId::I32), OptSymId::NONE, false);
        let pv = b.emit_local(p, tr(TermId::I32), SPAN);
        let callee = b.emit_function(helper_priv, tr(hp_sig), SPAN);
        let call = b.emit_call_simple(callee, &[pv], tr(TermId::I32), SPAN);
        attach_body(&fcu, entry_pub, b.finish(call));
    }
    {
        let mut b = new_builder(helper_priv, BodySafety::Safe, BodyBoundary::Private);
        let p = b.push_param(tr(TermId::I32), OptSymId::NONE, false);
        let pv = b.emit_local(p, tr(TermId::I32), SPAN);
        let callee = b.emit_function(entry_pub, tr(ep_sig), SPAN);
        let call = b.emit_call_simple(callee, &[pv], tr(TermId::I32), SPAN);
        attach_body(&fcu, helper_priv, b.finish(call));
    }
    let sid_ep = verify_unit(&mut pt, VerifyKey::Decl(entry_pub), &provider).unwrap();
    let s_ep = fcu.summaries.get(sid_ep).unwrap();
    assert!(!s_ep.flags.contains(VerifyFlags::TERMINATES));
    assert_eq!(s_ep.stack_bound_kind, StackBoundKind::Unbounded as u8);

    // 3. Positive control: direct self-recursive `pub verified fn countdown` with `decreases n`
    //    MUST still pass P5 and certify `TERMINATES`!
    let countdown = alloc_fn_decl(
        &fcu,
        "pub_self_rec_decreases_ok",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC | DeclFlags::IS_PURE,
    );
    publish_fn_sig(
        &fcu,
        countdown,
        &[TermId::I32],
        TermId::I32,
        SafetyLevel::Verified,
        p5_attrs,
    );
    let cd_sig = fcu.decls.sigs.get(countdown.0).unwrap().sig;
    {
        let mut b = new_builder(countdown, BodySafety::Verified, BodyBoundary::Public);
        let p_n = b.push_param(tr(TermId::I32), OptSymId::NONE, false);
        let n_dec = b.emit_local(p_n, tr(TermId::I32), SPAN);
        b.set_decreases(&[n_dec]);
        let n_cmp = b.emit_local(p_n, tr(TermId::I32), SPAN);
        let z0 = b.emit_lit_i64(0, tr(TermId::I32), SPAN);
        let le0 = b.emit_int_binary(IntegerOp::LessEqual, n_cmp, z0, tr(TermId::BOOL), SPAN);
        let base_val = b.emit_lit_i64(0, tr(TermId::I32), SPAN);
        let n_sub = b.emit_local(p_n, tr(TermId::I32), SPAN);
        let c1 = b.emit_lit_i64(1, tr(TermId::I32), SPAN);
        let n_m1 = b.emit_int_binary(IntegerOp::Subtract, n_sub, c1, tr(TermId::I32), SPAN);
        let callee = b.emit_function(countdown, tr(cd_sig), SPAN);
        let rec_call = b.emit_call_simple(callee, &[n_m1], tr(TermId::I32), SPAN);
        let branch = b.emit_if(le0, base_val, rec_call, tr(TermId::I32), SPAN);
        attach_body(&fcu, countdown, b.finish(branch));
    }
    let sid_cd = verify_unit(&mut pt, VerifyKey::Decl(countdown), &provider)
        .expect("direct self-recursion with proven decreases MUST pass P5");
    assert!(
        fcu.summaries
            .get(sid_cd)
            .unwrap()
            .flags
            .contains(VerifyFlags::TERMINATES)
    );
}

// ============================================================================
// Issue 0089 — WritePtr Drop Invalidation & Arena Rebind Runtime-Env Invalidation
// ============================================================================

#[test]
fn issue_0089_writeptr_drop_and_arena_rebind_invalidate_live_views() {
    let mut fcu = Fcu::new(1);
    let drop_trait = alloc_trait(&fcu, "Drop");
    fcu.protocols.drop_trait = Some(drop_trait);

    let (box_decl, box_ty) = alloc_nominal_struct(&fcu, "FakeBox", &[("raw_addr", TermId::USIZE)]);
    register_impl_with_clauses(&fcu, drop_trait, box_decl, box_ty, &[]);
    let (arena_decl, arena_ty) =
        alloc_nominal_struct(&fcu, "FakeArena", &[("slab_addr", TermId::USIZE)]);
    register_impl_with_clauses(&fcu, drop_trait, arena_decl, arena_ty, &[]);

    let ptr_box = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Pointer(box_ty));
    let ptr_i32 = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Pointer(TermId::I32));

    // `pub fn as_ptr(*self: *FakeBox) -> &self *i32`
    let as_ptr = alloc_fn_decl(
        &fcu,
        "box_as_ptr",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    publish_fn_sig_with_guarantees(
        &fcu,
        as_ptr,
        &[ptr_box],
        ptr_i32,
        SafetyLevel::Safe,
        DeclAttrBits::empty(),
        &[SignatureGuarantee::Reach(0, &[])],
    );
    let as_ptr_sig = fcu.decls.sigs.get(as_ptr.0).unwrap().sig;

    let provider = FcuVerifyProvider::new();
    let mut pt = fcu.per_thread(ThreadId::MAIN);

    // 1. Defect A: `var b = FakeBox; let p = b.as_ptr(); let bp = b.ref; bp.* = FakeBox; p.*`
    //    MUST fail E7302 (`USE_AFTER_KILL`)!
    let writeptr_uaf = alloc_fn_decl(
        &fcu,
        "writeptr_drop_box_uaf",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    publish_fn_sig(
        &fcu,
        writeptr_uaf,
        &[],
        TermId::I32,
        SafetyLevel::Safe,
        DeclAttrBits::empty(),
    );
    {
        let mut b = new_builder(writeptr_uaf, BodySafety::Safe, BodyBoundary::Public);
        let b_loc = b.push_local(LocalMeta::new(
            tr(box_ty),
            OptSymId::NONE,
            LocalFlags::MUTABLE,
            0,
        ));
        let p_loc = b.push_local(LocalMeta::new(
            tr(ptr_i32),
            OptSymId::NONE,
            LocalFlags::empty(),
            0,
        ));
        let bp_loc = b.push_local(LocalMeta::new(
            tr(ptr_box),
            OptSymId::NONE,
            LocalFlags::empty(),
            0,
        ));

        let z1 = b.emit_lit_i64(1, tr(TermId::USIZE), SPAN);
        let mk1 = b.emit_record(box_decl, &[z1], tr(box_ty), SPAN);
        let let_b = b.emit_let(b_loc, mk1, tr(TermId::VOID), SPAN);

        let b_u1 = b.emit_local(b_loc, tr(box_ty), SPAN);
        let b_r1 = b.emit_address_of(b_u1, tr(ptr_box), SPAN);
        let c_ap = b.emit_function(as_ptr, tr(as_ptr_sig), SPAN);
        let ap_call = b.emit_call_simple(c_ap, &[b_r1], tr(ptr_i32), SPAN);
        let let_p = b.emit_let(p_loc, ap_call, tr(TermId::VOID), SPAN);

        let b_u2 = b.emit_local(b_loc, tr(box_ty), SPAN);
        let b_r2 = b.emit_address_of(b_u2, tr(ptr_box), SPAN);
        let let_bp = b.emit_let(bp_loc, b_r2, tr(TermId::VOID), SPAN);

        let bp_u = b.emit_local(bp_loc, tr(ptr_box), SPAN);
        let z2 = b.emit_lit_i64(2, tr(TermId::USIZE), SPAN);
        let mk2 = b.emit_record(box_decl, &[z2], tr(box_ty), SPAN);
        let wptr = b.emit_write_ptr(bp_u, mk2, tr(TermId::VOID), SPAN);

        let p_u = b.emit_local(p_loc, tr(ptr_i32), SPAN);
        let rd = b.emit_read_ptr(p_u, tr(TermId::I32), SPAN);
        let root = b.emit_block(&[let_b, let_p, let_bp, wptr], rd, tr(TermId::I32), SPAN);
        attach_body(&fcu, writeptr_uaf, b.finish(root));
    }
    let err_wp = verify_unit(&mut pt, VerifyKey::Decl(writeptr_uaf), &provider)
        .expect_err("WritePtr overwriting Drop FakeBox MUST invalidate live view with E7302");
    assert_eq!(
        fcu.diags.get(err_wp).unwrap().code,
        Some(diag_code::USE_AFTER_KILL)
    );

    // 2. Defect B: `var arena = FakeArena; let b: FakeBox<env=arena> = ...; arena = FakeArena; b.as_ptr().*`
    //    MUST fail E7302 (`USE_AFTER_KILL`) because `arena` rebind bumps `interior_generation`!
    let arena_rebind = alloc_fn_decl(
        &fcu,
        "arena_rebind_invalidates_rdep_box",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    publish_fn_sig(
        &fcu,
        arena_rebind,
        &[],
        TermId::I32,
        SafetyLevel::Safe,
        DeclAttrBits::empty(),
    );
    {
        let mut b = new_builder(arena_rebind, BodySafety::Safe, BodyBoundary::Public);
        let arena_loc = b.push_local(LocalMeta::new(
            tr(arena_ty),
            OptSymId::NONE,
            LocalFlags::MUTABLE,
            0,
        ));
        let env_id = fcu
            .pool
            .intern_env(ThreadId::MAIN, &[RuntimeAtom::local(arena_loc.0, 0)]);
        let rdep_box_ty = TypeRef::new(box_ty, env_id);
        let rdep_ptr_box = TypeRef::new(ptr_box, env_id);
        let b_loc = b.push_local(LocalMeta::new(
            rdep_box_ty,
            OptSymId::NONE,
            LocalFlags::empty(),
            0,
        ));

        let z1 = b.emit_lit_i64(1, tr(TermId::USIZE), SPAN);
        let mk_a1 = b.emit_record(arena_decl, &[z1], tr(arena_ty), SPAN);
        let let_a = b.emit_let(arena_loc, mk_a1, tr(TermId::VOID), SPAN);

        let z2 = b.emit_lit_i64(2, tr(TermId::USIZE), SPAN);
        let mk_b = b.emit_record(box_decl, &[z2], rdep_box_ty, SPAN);
        let let_b = b.emit_let(b_loc, mk_b, tr(TermId::VOID), SPAN);

        let z3 = b.emit_lit_i64(3, tr(TermId::USIZE), SPAN);
        let mk_a2 = b.emit_record(arena_decl, &[z3], tr(arena_ty), SPAN);
        let assign_a = b.emit_assign(arena_loc, &[], mk_a2, tr(TermId::VOID), SPAN);

        let b_u = b.emit_local(b_loc, rdep_box_ty, SPAN);
        let b_r = b.emit_address_of(b_u, rdep_ptr_box, SPAN);
        let c_ap = b.emit_function(as_ptr, tr(as_ptr_sig), SPAN);
        let ap_call = b.emit_call_simple(c_ap, &[b_r], tr(ptr_i32), SPAN);
        let rd = b.emit_read_ptr(ap_call, tr(TermId::I32), SPAN);
        let root = b.emit_block(&[let_a, let_b, assign_a], rd, tr(TermId::I32), SPAN);
        attach_body(&fcu, arena_rebind, b.finish(root));
    }
    let err_ar = verify_unit(&mut pt, VerifyKey::Decl(arena_rebind), &provider).expect_err(
        "rebinding Drop ArenaAllocator MUST be rejected with E7403 (env borrow) or E7302 (use-after-kill)",
    );
    assert!(
        matches!(
            fcu.diags.get(err_ar).unwrap().code,
            Some(diag_code::USE_AFTER_KILL | diag_code::MOVE_WHILE_BORROWED)
        ),
        "expected E7302 or E7403, got {:?}",
        fcu.diags.get(err_ar).unwrap().code
    );
}

// ============================================================================
// Issue 0100 — DynCall Return Reachability & Mutable Pointer Arg Invalidation
// ============================================================================

#[test]
fn issue_0100_dyncall_return_escape_and_arg_invalidation() {
    let fcu = Fcu::new(1);
    let provider = FcuVerifyProvider::new();
    let mut pt = fcu.per_thread(ThreadId::MAIN);

    let ptr_i32 = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Pointer(TermId::I32));
    let get_trait = alloc_trait(&fcu, "GetPtr");
    let get_method = alloc_decl(
        &fcu,
        DeclKind::Method,
        ModuleId(0),
        "get_ptr",
        ContractBoundary::TraitMethod,
        DeclFlags::IS_PUBLIC,
    );
    let dyn_get = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::TraitObject {
            interface: get_trait,
            args: &[],
        },
    );
    let ptr_dyn_get = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Pointer(dyn_get));
    publish_fn_sig_with_guarantees(
        &fcu,
        get_method,
        &[ptr_dyn_get],
        ptr_i32,
        SafetyLevel::Safe,
        DeclAttrBits::empty(),
        &[SignatureGuarantee::Reach(0, &[])],
    );

    let (box1_decl, box1_ty) = alloc_nominal_struct(&fcu, "Box1", &[("x", TermId::I32)]);

    // 1. `fn make_dangling() -> *i32 { let b = Box1; let d = b.dyn(GetPtr); d.get_ptr() }`
    //    MUST fail E7306!
    let esc_fn = alloc_fn_decl(
        &fcu,
        "dyncall_escape_local_ptr",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    publish_fn_sig(
        &fcu,
        esc_fn,
        &[],
        ptr_i32,
        SafetyLevel::Safe,
        DeclAttrBits::empty(),
    );
    {
        let mut b = new_builder(esc_fn, BodySafety::Safe, BodyBoundary::Public);
        let d_loc = b.push_local(LocalMeta::new(
            tr(dyn_get),
            OptSymId::NONE,
            LocalFlags::empty(),
            0,
        ));
        let c42 = b.emit_lit_i64(42, tr(TermId::I32), SPAN);
        let mk_b = b.emit_record(box1_decl, &[c42], tr(box1_ty), SPAN);
        let cast = b.emit_dyn_cast(
            mk_b,
            get_trait,
            ExtraSlice::EMPTY,
            tr(box1_ty),
            false,
            &[],
            &[],
            tr(dyn_get),
            SPAN,
        );
        let let_d = b.emit_let(d_loc, cast, tr(TermId::VOID), SPAN);
        let d_u = b.emit_local(d_loc, tr(dyn_get), SPAN);
        let d_r = b.emit_address_of(d_u, tr(ptr_dyn_get), SPAN);
        let call = b.emit_dyn_call(
            d_r,
            get_trait,
            ExtraSlice::EMPTY,
            get_method,
            false,
            &[],
            &[],
            tr(ptr_i32),
            SPAN,
        );
        let root = b.emit_block(&[let_d], call, tr(ptr_i32), SPAN);
        attach_body(&fcu, esc_fn, b.finish(root));
    }
    let err_esc = verify_unit(&mut pt, VerifyKey::Decl(esc_fn), &provider)
        .expect_err("DynCall returning &self *i32 from local dyn Trait MUST fail E7306");
    assert_eq!(
        fcu.diags.get(err_esc).unwrap().code,
        Some(diag_code::LOCAL_ADDRESS_ESCAPE)
    );

    // 2. `d.grow(v.ref)` invalidates live `sl` derived from `v` -> MUST fail E7302!
    let grow_trait = alloc_trait(&fcu, "Grower");
    let grow_method = alloc_decl(
        &fcu,
        DeclKind::Method,
        ModuleId(0),
        "grow",
        ContractBoundary::TraitMethod,
        DeclFlags::IS_PUBLIC,
    );
    let (vec_decl, vec_ty) = alloc_nominal_struct(&fcu, "FakeVec", &[("raw_addr", TermId::USIZE)]);
    let ptr_vec = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Pointer(vec_ty));
    let dyn_grow = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::TraitObject {
            interface: grow_trait,
            args: &[],
        },
    );
    let ptr_dyn_grow = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Pointer(dyn_grow));
    publish_fn_sig(
        &fcu,
        grow_method,
        &[ptr_dyn_grow, ptr_vec],
        TermId::VOID,
        SafetyLevel::Safe,
        DeclAttrBits::empty(),
    );

    let vec_as_ptr = alloc_fn_decl(
        &fcu,
        "vec_as_ptr",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    publish_fn_sig_with_guarantees(
        &fcu,
        vec_as_ptr,
        &[ptr_vec],
        ptr_i32,
        SafetyLevel::Safe,
        DeclAttrBits::empty(),
        &[SignatureGuarantee::Reach(0, &[])],
    );
    let vec_as_ptr_sig = fcu.decls.sigs.get(vec_as_ptr.0).unwrap().sig;

    let arg_kill_fn = alloc_fn_decl(
        &fcu,
        "dyncall_kills_vec_arg",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    publish_fn_sig(
        &fcu,
        arg_kill_fn,
        &[ptr_dyn_grow],
        TermId::I32,
        SafetyLevel::Safe,
        DeclAttrBits::empty(),
    );
    {
        let mut b = new_builder(arg_kill_fn, BodySafety::Safe, BodyBoundary::Public);
        let p_d = b.push_param(tr(ptr_dyn_grow), OptSymId::NONE, false);
        let v_loc = b.push_local(LocalMeta::new(
            tr(vec_ty),
            OptSymId::NONE,
            LocalFlags::MUTABLE,
            0,
        ));
        let sl_loc = b.push_local(LocalMeta::new(
            tr(ptr_i32),
            OptSymId::NONE,
            LocalFlags::empty(),
            0,
        ));
        let z0 = b.emit_lit_i64(0, tr(TermId::USIZE), SPAN);
        let mk_v = b.emit_record(vec_decl, &[z0], tr(vec_ty), SPAN);
        let let_v = b.emit_let(v_loc, mk_v, tr(TermId::VOID), SPAN);
        let v_u1 = b.emit_local(v_loc, tr(vec_ty), SPAN);
        let v_r1 = b.emit_address_of(v_u1, tr(ptr_vec), SPAN);
        let c_ap = b.emit_function(vec_as_ptr, tr(vec_as_ptr_sig), SPAN);
        let ap_call = b.emit_call_simple(c_ap, &[v_r1], tr(ptr_i32), SPAN);
        let let_sl = b.emit_let(sl_loc, ap_call, tr(TermId::VOID), SPAN);

        let d_u = b.emit_local(p_d, tr(ptr_dyn_grow), SPAN);
        let v_u2 = b.emit_local(v_loc, tr(vec_ty), SPAN);
        let v_r2 = b.emit_address_of(v_u2, tr(ptr_vec), SPAN);
        let grow_call = b.emit_dyn_call(
            d_u,
            grow_trait,
            ExtraSlice::EMPTY,
            grow_method,
            false,
            &[CallArgument::value_arg(1, v_r2)],
            &[],
            tr(TermId::VOID),
            SPAN,
        );
        let sl_u = b.emit_local(sl_loc, tr(ptr_i32), SPAN);
        let rd = b.emit_read_ptr(sl_u, tr(TermId::I32), SPAN);
        let root = b.emit_block(&[let_v, let_sl, grow_call], rd, tr(TermId::I32), SPAN);
        attach_body(&fcu, arg_kill_fn, b.finish(root));
    }
    let err_kill = verify_unit(&mut pt, VerifyKey::Decl(arg_kill_fn), &provider)
        .expect_err("impure DynCall passing v.ref MUST invalidate live view with E7302");
    assert_eq!(
        fcu.diags.get(err_kill).unwrap().code,
        Some(diag_code::USE_AFTER_KILL)
    );
}

// ============================================================================
// Issue 0101 — Closure Capture `.ref` Escape & Indirect Call `interior_generation`
// ============================================================================

#[test]
fn issue_0101_closure_cap_ref_escape_and_indirect_call_interior_gen() {
    let fcu = Fcu::new(1);
    let provider = FcuVerifyProvider::new();
    let mut pt = fcu.per_thread(ThreadId::MAIN);

    let ptr_i32 = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Pointer(TermId::I32));
    let fn_ret_ptr = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Function {
            params: &[],
            result: ptr_i32,
        },
    );
    let clos_ty = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Closure {
            signature: fn_ret_ptr,
            environment: &[TermId::I32],
        },
    );

    // 1. Defect A: `fn make_dangling() -> *i32 { var x = 42; let f = || -> *i32 { x.ref }; f() }`
    //    MUST fail E7306!
    let cap_esc = alloc_fn_decl(
        &fcu,
        "closure_cap_binding_ref_escape",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    publish_fn_sig(
        &fcu,
        cap_esc,
        &[],
        ptr_i32,
        SafetyLevel::Safe,
        DeclAttrBits::empty(),
    );
    {
        let mut b = new_builder(cap_esc, BodySafety::Safe, BodyBoundary::Public);
        let x_loc = b.push_local(LocalMeta::new(
            tr(TermId::I32),
            OptSymId::NONE,
            LocalFlags::MUTABLE,
            0,
        ));
        let cap_loc = b.push_local(LocalMeta::new(
            tr(TermId::I32),
            OptSymId::NONE,
            LocalFlags::empty(),
            0,
        ));
        let f_loc = b.push_local(LocalMeta::new(
            tr(clos_ty),
            OptSymId::NONE,
            LocalFlags::empty(),
            0,
        ));
        let c42 = b.emit_lit_i64(42, tr(TermId::I32), SPAN);
        let let_x = b.emit_let(x_loc, c42, tr(TermId::VOID), SPAN);

        let x_init = b.emit_local(x_loc, tr(TermId::I32), SPAN);
        let cap_u = b.emit_local(cap_loc, tr(TermId::I32), SPAN);
        let cap_ref = b.emit_address_of(cap_u, tr(ptr_i32), SPAN);
        let clos = b.emit_closure(
            &[],
            &[CaptureSpec {
                binding: cap_loc,
                ty: tr(TermId::I32),
                initializer: x_init,
            }],
            cap_ref,
            tr(clos_ty),
            SPAN,
        );
        let let_f = b.emit_let(f_loc, clos, tr(TermId::VOID), SPAN);
        let f_u = b.emit_local(f_loc, tr(clos_ty), SPAN);
        let call_f = b.emit_call_simple(f_u, &[], tr(ptr_i32), SPAN);
        let root = b.emit_block(&[let_x, let_f], call_f, tr(ptr_i32), SPAN);
        attach_body(&fcu, cap_esc, b.finish(root));
    }
    let err_cap = verify_unit(&mut pt, VerifyKey::Decl(cap_esc), &provider)
        .expect_err("closure returning cap.binding.ref MUST fail E7306");
    assert_eq!(
        fcu.diags.get(err_cap).unwrap().code,
        Some(diag_code::LOCAL_ADDRESS_ESCAPE)
    );

    // 2. Defect B: `let sl = f(v.ref); kill_interior(v.ref); sl.*` where `f: fn(*FakeVec) -> *i32`
    //    MUST fail E7302 because indirect call anchors `Some(node.interior_generation)`!
    let (vec_decl, vec_ty) = alloc_nominal_struct(&fcu, "FakeVec2", &[("raw_addr", TermId::USIZE)]);
    let ptr_vec = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Pointer(vec_ty));
    let fn_ptr_ty = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Function {
            params: &[ParamSpec {
                ty: ptr_vec,
                sort: Sort::Runtime,
            }],
            result: ptr_i32,
        },
    );
    let kill_buf = alloc_fn_decl(
        &fcu,
        "kill_vec_buf",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    publish_fn_sig_with_guarantees(
        &fcu,
        kill_buf,
        &[ptr_vec],
        TermId::VOID,
        SafetyLevel::Safe,
        DeclAttrBits::empty(),
        &[SignatureGuarantee::KillInterior(0)],
    );
    let kill_buf_sig = fcu.decls.sigs.get(kill_buf.0).unwrap().sig;

    let indir_uaf = alloc_fn_decl(
        &fcu,
        "indirect_fn_ptr_interior_gen_uaf",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    publish_fn_sig(
        &fcu,
        indir_uaf,
        &[fn_ptr_ty],
        TermId::I32,
        SafetyLevel::Safe,
        DeclAttrBits::empty(),
    );
    {
        let mut b = new_builder(indir_uaf, BodySafety::Safe, BodyBoundary::Public);
        let p_f = b.push_param(tr(fn_ptr_ty), OptSymId::NONE, false);
        let v_loc = b.push_local(LocalMeta::new(
            tr(vec_ty),
            OptSymId::NONE,
            LocalFlags::MUTABLE,
            0,
        ));
        let sl_loc = b.push_local(LocalMeta::new(
            tr(ptr_i32),
            OptSymId::NONE,
            LocalFlags::empty(),
            0,
        ));
        let z0 = b.emit_lit_i64(0, tr(TermId::USIZE), SPAN);
        let mk_v = b.emit_record(vec_decl, &[z0], tr(vec_ty), SPAN);
        let let_v = b.emit_let(v_loc, mk_v, tr(TermId::VOID), SPAN);

        let f_u = b.emit_local(p_f, tr(fn_ptr_ty), SPAN);
        let v_u1 = b.emit_local(v_loc, tr(vec_ty), SPAN);
        let v_r1 = b.emit_address_of(v_u1, tr(ptr_vec), SPAN);
        let call_f = b.emit_call_simple(f_u, &[v_r1], tr(ptr_i32), SPAN);
        let let_sl = b.emit_let(sl_loc, call_f, tr(TermId::VOID), SPAN);

        let v_u2 = b.emit_local(v_loc, tr(vec_ty), SPAN);
        let v_r2 = b.emit_address_of(v_u2, tr(ptr_vec), SPAN);
        let c_kill = b.emit_function(kill_buf, tr(kill_buf_sig), SPAN);
        let call_k = b.emit_call_simple(c_kill, &[v_r2], tr(TermId::VOID), SPAN);

        let sl_u = b.emit_local(sl_loc, tr(ptr_i32), SPAN);
        let rd = b.emit_read_ptr(sl_u, tr(TermId::I32), SPAN);
        let root = b.emit_block(&[let_v, let_sl, call_k], rd, tr(TermId::I32), SPAN);
        attach_body(&fcu, indir_uaf, b.finish(root));
    }
    let err_indir = verify_unit(&mut pt, VerifyKey::Decl(indir_uaf), &provider)
        .expect_err("indirect fn(*Vec) -> *i32 MUST anchor interior_generation and fail E7302");
    assert_eq!(
        fcu.diags.get(err_indir).unwrap().code,
        Some(diag_code::USE_AFTER_KILL)
    );
}

// ============================================================================
// Issue 0102 — Container-Write Provenance to `Param` Targets & `dst_slot >= 1`
// ============================================================================

#[test]
fn issue_0102_container_write_provenance_param_target_and_dst_slot_1() {
    let fcu = Fcu::new(1);
    let provider = FcuVerifyProvider::new();
    let mut pt = fcu.per_thread(ThreadId::MAIN);

    let ptr_i32 = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Pointer(TermId::I32));
    let (vec_decl, _) = alloc_nominal_struct(&fcu, "PtrVec", &[("raw_addr", TermId::USIZE)]);
    let vec_ptr_i32 = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Nominal {
            decl: vec_decl,
            args: &[ptr_i32],
        },
    );
    let ptr_vec_ptr = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Pointer(vec_ptr_i32));

    // `pub fn push(dst: *PtrVec<*i32>, item: *i32)` with Write on slot 0.
    let push_slot0 = alloc_fn_decl(
        &fcu,
        "push_slot0",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    publish_fn_sig_with_guarantees(
        &fcu,
        push_slot0,
        &[ptr_vec_ptr, ptr_i32],
        TermId::VOID,
        SafetyLevel::Safe,
        DeclAttrBits::empty(),
        &[SignatureGuarantee::Write(0, &[])],
    );
    let push0_sig = fcu.decls.sigs.get(push_slot0.0).unwrap().sig;

    // `pub fn push_slot1(item: *i32, dst: *PtrVec<*i32>)` with Write on slot 1!
    let push_slot1 = alloc_fn_decl(
        &fcu,
        "push_slot1",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    publish_fn_sig_with_guarantees(
        &fcu,
        push_slot1,
        &[ptr_i32, ptr_vec_ptr],
        TermId::VOID,
        SafetyLevel::Safe,
        DeclAttrBits::empty(),
        &[SignatureGuarantee::Write(1, &[])],
    );
    let push1_sig = fcu.decls.sigs.get(push_slot1.0).unwrap().sig;

    // `pub fn read_holder(h: *PtrVec<*i32>) -> i32`
    let read_holder = alloc_fn_decl(
        &fcu,
        "read_holder",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    publish_fn_sig(
        &fcu,
        read_holder,
        &[ptr_vec_ptr],
        TermId::I32,
        SafetyLevel::Safe,
        DeclAttrBits::empty(),
    );
    let read_holder_sig = fcu.decls.sigs.get(read_holder.0).unwrap().sig;

    // 1. Defect A: `fn leak(out: *PtrVec<*i32>) { var local = 42; push_slot0(out, local.ref); }`
    //    MUST fail E7306 (`LOCAL_ADDRESS_ESCAPE`)!
    let leak_param = alloc_fn_decl(
        &fcu,
        "leak_into_param_vec",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    publish_fn_sig(
        &fcu,
        leak_param,
        &[ptr_vec_ptr],
        TermId::VOID,
        SafetyLevel::Safe,
        DeclAttrBits::empty(),
    );
    {
        let mut b = new_builder(leak_param, BodySafety::Safe, BodyBoundary::Public);
        let p_out = b.push_param(tr(ptr_vec_ptr), OptSymId::NONE, false);
        let x_loc = b.push_local(LocalMeta::new(
            tr(TermId::I32),
            OptSymId::NONE,
            LocalFlags::MUTABLE,
            0,
        ));
        let c42 = b.emit_lit_i64(42, tr(TermId::I32), SPAN);
        let let_x = b.emit_let(x_loc, c42, tr(TermId::VOID), SPAN);
        let out_u = b.emit_local(p_out, tr(ptr_vec_ptr), SPAN);
        let x_u = b.emit_local(x_loc, tr(TermId::I32), SPAN);
        let x_r = b.emit_address_of(x_u, tr(ptr_i32), SPAN);
        let c_p = b.emit_function(push_slot0, tr(push0_sig), SPAN);
        let call = b.emit_call_simple(c_p, &[out_u, x_r], tr(TermId::VOID), SPAN);
        let root = b.emit_block(&[let_x], call, tr(TermId::VOID), SPAN);
        attach_body(&fcu, leak_param, b.finish(root));
    }
    let err_param = verify_unit(&mut pt, VerifyKey::Decl(leak_param), &provider)
        .expect_err("pushing local.ref into parameter *PtrVec<*i32> MUST fail E7306");
    assert_eq!(
        fcu.diags.get(err_param).unwrap().code,
        Some(diag_code::LOCAL_ADDRESS_ESCAPE)
    );

    // 2. Defect B: `var holder = PtrVec; do { var local = 42; push_slot1(local.ref, holder.ref); }; read_holder(holder.ref)`
    //    MUST fail E7302 (`USE_AFTER_KILL`) because `dst_slot == 1` propagates `local`'s dep into `holder`!
    let slot1_uaf = alloc_fn_decl(
        &fcu,
        "push_dst_slot_1_uaf",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    publish_fn_sig(
        &fcu,
        slot1_uaf,
        &[],
        TermId::I32,
        SafetyLevel::Safe,
        DeclAttrBits::empty(),
    );
    {
        let mut b = new_builder(slot1_uaf, BodySafety::Safe, BodyBoundary::Public);
        let h_loc = b.push_local(LocalMeta::new(
            tr(vec_ptr_i32),
            OptSymId::NONE,
            LocalFlags::MUTABLE,
            0,
        ));
        let x_loc = b.push_local(LocalMeta::new(
            tr(TermId::I32),
            OptSymId::NONE,
            LocalFlags::MUTABLE,
            0,
        ));
        let z0 = b.emit_lit_i64(0, tr(TermId::USIZE), SPAN);
        let mk_h = b.emit_record(vec_decl, &[z0], tr(vec_ptr_i32), SPAN);
        let let_h = b.emit_let(h_loc, mk_h, tr(TermId::VOID), SPAN);

        let c42 = b.emit_lit_i64(42, tr(TermId::I32), SPAN);
        let let_x = b.emit_let(x_loc, c42, tr(TermId::VOID), SPAN);
        let x_u = b.emit_local(x_loc, tr(TermId::I32), SPAN);
        let x_r = b.emit_address_of(x_u, tr(ptr_i32), SPAN);
        let h_u1 = b.emit_local(h_loc, tr(vec_ptr_i32), SPAN);
        let h_r1 = b.emit_address_of(h_u1, tr(ptr_vec_ptr), SPAN);
        let c_p1 = b.emit_function(push_slot1, tr(push1_sig), SPAN);
        let call_p1 = b.emit_call_simple(c_p1, &[x_r, h_r1], tr(TermId::VOID), SPAN);
        let u_in = b.emit_unit(tr(TermId::UNIT), SPAN);
        let inner = b.emit_block(&[let_x, call_p1], u_in, tr(TermId::UNIT), SPAN);

        let h_u2 = b.emit_local(h_loc, tr(vec_ptr_i32), SPAN);
        let h_r2 = b.emit_address_of(h_u2, tr(ptr_vec_ptr), SPAN);
        let c_rd = b.emit_function(read_holder, tr(read_holder_sig), SPAN);
        let call_rd = b.emit_call_simple(c_rd, &[h_r2], tr(TermId::I32), SPAN);
        let root = b.emit_block(&[let_h, inner], call_rd, tr(TermId::I32), SPAN);
        attach_body(&fcu, slot1_uaf, b.finish(root));
    }
    let err_s1 = verify_unit(&mut pt, VerifyKey::Decl(slot1_uaf), &provider)
        .expect_err("container write at dst_slot == 1 MUST propagate local dep and fail E7302");
    assert_eq!(
        fcu.diags.get(err_s1).unwrap().code,
        Some(diag_code::USE_AFTER_KILL)
    );
}

// ============================================================================
// Issue 0103 — Generic Rigid/Bound Type Params Treated as Potentially View-Carrying
// ============================================================================

#[test]
fn issue_0103_generic_hof_rigid_return_propagates_local_and_capture_deps() {
    let fcu = Fcu::new(1);
    let provider = FcuVerifyProvider::new();
    let mut pt = fcu.per_thread(ThreadId::MAIN);

    let ptr_i32 = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Pointer(TermId::I32));
    let r_decl = alloc_decl(
        &fcu,
        DeclKind::TypeAlias,
        ModuleId(0),
        "R",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    let r_ty = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Rigid {
            decl: r_decl,
            sort: Sort::Type,
        },
    );
    let c_decl = alloc_decl(
        &fcu,
        DeclKind::TypeAlias,
        ModuleId(0),
        "c",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    let c_ty = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Rigid {
            decl: c_decl,
            sort: Sort::Type,
        },
    );
    let cb_ptr_to_r_sig = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Function {
            params: &[ParamSpec {
                ty: ptr_i32,
                sort: Sort::Runtime,
            }],
            result: r_ty,
        },
    );
    let cb_ptr_to_r = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::ContextualClosure {
            signature: cb_ptr_to_r_sig,
            context: c_ty,
        },
    );

    // 1. Repro A (Option (a) non-borrowing callable contract):
    //    `pub fn with_inner<R>(f: %c fn(*i32) -> R) -> R { var local = 42; f(local.ref) }`
    //    compiles cleanly (like `with_cstr`/`thread.scope`/`peek_with`), while calling it with a
    //    borrowing closure `with_inner(|q: *i32| -> *i32 { q })` (directly OR via `let f = ...`)
    //    MUST fail E7304, and calling it with a non-borrowing closure `|q: *i32| -> i32 { q.* }`
    //    MUST pass cleanly!
    let with_inner = alloc_fn_decl(
        &fcu,
        "with_inner_generic_escape",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    publish_fn_sig(
        &fcu,
        with_inner,
        &[cb_ptr_to_r],
        r_ty,
        SafetyLevel::Safe,
        DeclAttrBits::empty(),
    );
    let with_inner_sig = fcu.decls.sigs.get(with_inner.0).unwrap().sig;
    {
        let mut b = new_builder(with_inner, BodySafety::Safe, BodyBoundary::Public);
        let p_f = b.push_param(tr(cb_ptr_to_r), OptSymId::NONE, false);
        let loc = b.push_local(LocalMeta::new(
            tr(TermId::I32),
            OptSymId::NONE,
            LocalFlags::MUTABLE,
            0,
        ));
        let c42 = b.emit_lit_i64(42, tr(TermId::I32), SPAN);
        let let_l = b.emit_let(loc, c42, tr(TermId::VOID), SPAN);
        let f_u = b.emit_local(p_f, tr(cb_ptr_to_r), SPAN);
        let l_u = b.emit_local(loc, tr(TermId::I32), SPAN);
        let l_r = b.emit_address_of(l_u, tr(ptr_i32), SPAN);
        let call = b.emit_call_simple(f_u, &[l_r], tr(r_ty), SPAN);
        let root = b.emit_block(&[let_l], call, tr(r_ty), SPAN);
        attach_body(&fcu, with_inner, b.finish(root));
    }
    verify_unit(&mut pt, VerifyKey::Decl(with_inner), &provider).expect(
        "scoped callback HOF definition `with_inner` MUST compile cleanly under Option (a)",
    );

    // 1a. Caller passing borrowing closure `with_inner(|q: *i32| -> *i32 { q })` MUST fail E7304!
    let ptr_to_ptr_sig = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Function {
            params: &[ParamSpec {
                ty: ptr_i32,
                sort: Sort::Runtime,
            }],
            result: ptr_i32,
        },
    );
    let ptr_to_ptr_clos = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Closure {
            signature: ptr_to_ptr_sig,
            environment: &[],
        },
    );
    let bad_caller = alloc_fn_decl(
        &fcu,
        "call_with_inner_borrowing_closure",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    publish_fn_sig(
        &fcu,
        bad_caller,
        &[],
        ptr_i32,
        SafetyLevel::Safe,
        DeclAttrBits::empty(),
    );
    {
        let mut b = new_builder(bad_caller, BodySafety::Safe, BodyBoundary::Public);
        let q_param = b.push_local(LocalMeta::new(
            tr(ptr_i32),
            OptSymId::NONE,
            LocalFlags::empty(),
            0,
        ));
        let f_loc = b.push_local(LocalMeta::new(
            tr(ptr_to_ptr_clos),
            OptSymId::NONE,
            LocalFlags::empty(),
            0,
        ));
        let q_u = b.emit_local(q_param, tr(ptr_i32), SPAN);
        let clos = b.emit_closure(&[q_param], &[], q_u, tr(ptr_to_ptr_clos), SPAN);
        let let_f = b.emit_let(f_loc, clos, tr(TermId::VOID), SPAN);
        let f_u = b.emit_local(f_loc, tr(ptr_to_ptr_clos), SPAN);
        let c_wi = b.emit_function(with_inner, tr(with_inner_sig), SPAN);
        let call = b.emit_call_simple(c_wi, &[f_u], tr(ptr_i32), SPAN);
        let root = b.emit_block(&[let_f], call, tr(ptr_i32), SPAN);
        attach_body(&fcu, bad_caller, b.finish(root));
    }
    let err_wi = verify_unit(&mut pt, VerifyKey::Decl(bad_caller), &provider).expect_err(
        "passing borrowing closure `|q| q` to unannotated `with_inner` MUST fail E7304",
    );
    assert_eq!(
        fcu.diags.get(err_wi).unwrap().code,
        Some(diag_code::UNDECLARED_RETURN_REACHABILITY)
    );

    // 1b. Positive control: `with_inner(|q: *i32| -> i32 { q.* })` MUST pass cleanly!
    let ptr_to_i32_sig = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Function {
            params: &[ParamSpec {
                ty: ptr_i32,
                sort: Sort::Runtime,
            }],
            result: TermId::I32,
        },
    );
    let ptr_to_i32_clos = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Closure {
            signature: ptr_to_i32_sig,
            environment: &[],
        },
    );
    let ok_caller = alloc_fn_decl(
        &fcu,
        "call_with_inner_value_closure_ok",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    publish_fn_sig(
        &fcu,
        ok_caller,
        &[],
        TermId::I32,
        SafetyLevel::Safe,
        DeclAttrBits::empty(),
    );
    {
        let mut b = new_builder(ok_caller, BodySafety::Safe, BodyBoundary::Public);
        let q_param = b.push_local(LocalMeta::new(
            tr(ptr_i32),
            OptSymId::NONE,
            LocalFlags::empty(),
            0,
        ));
        let q_u = b.emit_local(q_param, tr(ptr_i32), SPAN);
        let q_rd = b.emit_read_ptr(q_u, tr(TermId::I32), SPAN);
        let clos = b.emit_closure(&[q_param], &[], q_rd, tr(ptr_to_i32_clos), SPAN);
        let c_wi = b.emit_function(with_inner, tr(with_inner_sig), SPAN);
        let call = b.emit_call_simple(c_wi, &[clos], tr(TermId::I32), SPAN);
        attach_body(&fcu, ok_caller, b.finish(call));
    }
    verify_unit(&mut pt, VerifyKey::Decl(ok_caller), &provider)
        .expect("passing non-borrowing closure `|q| q.*` to `with_inner` MUST pass cleanly");

    // 2. Repro B: `pub fn call_thunk<R>(f: %c fn() -> R) -> R { f() }`
    //    Must compile cleanly AND propagate `f`'s capture dep to caller so `kill(x)` invalidates return!
    let cb_thunk_sig = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Function {
            params: &[],
            result: r_ty,
        },
    );
    let cb_thunk = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::ContextualClosure {
            signature: cb_thunk_sig,
            context: c_ty,
        },
    );
    let call_thunk = alloc_fn_decl(
        &fcu,
        "call_thunk",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    publish_fn_sig(
        &fcu,
        call_thunk,
        &[cb_thunk],
        r_ty,
        SafetyLevel::Safe,
        DeclAttrBits::empty(),
    );
    {
        let mut b = new_builder(call_thunk, BodySafety::Safe, BodyBoundary::Public);
        let p_f = b.push_param(tr(cb_thunk), OptSymId::NONE, false);
        let f_u = b.emit_local(p_f, tr(cb_thunk), SPAN);
        let call = b.emit_call_simple(f_u, &[], tr(r_ty), SPAN);
        attach_body(&fcu, call_thunk, b.finish(call));
    }
    verify_unit(&mut pt, VerifyKey::Decl(call_thunk), &provider).expect(
        "call_thunk<R>(f: %c fn() -> R) -> R must verify cleanly with parametric reachability",
    );

    // Caller passes closure capturing `p` (killed after call) to `call_thunk` -> MUST fail E7302!
    let thunk_sig = fcu.decls.sigs.get(call_thunk.0).unwrap().sig;
    let thunk_uaf = alloc_fn_decl(
        &fcu,
        "call_thunk_capture_uaf",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    publish_fn_sig(
        &fcu,
        thunk_uaf,
        &[ptr_i32],
        TermId::I32,
        SafetyLevel::Safe,
        DeclAttrBits::empty(),
    );
    {
        let mut b = new_builder(thunk_uaf, BodySafety::Safe, BodyBoundary::Public);
        let p_x = b.push_param(tr(ptr_i32), OptSymId::NONE, false);
        let cap_p = b.push_local(LocalMeta::new(
            tr(ptr_i32),
            OptSymId::NONE,
            LocalFlags::empty(),
            0,
        ));
        let res_loc = b.push_local(LocalMeta::new(
            tr(ptr_i32),
            OptSymId::NONE,
            LocalFlags::empty(),
            0,
        ));

        let fn_ret_p = fcu.pool.intern_term(
            ThreadId::MAIN,
            &TermKey::Function {
                params: &[],
                result: ptr_i32,
            },
        );
        let clos_p_ty = fcu.pool.intern_term(
            ThreadId::MAIN,
            &TermKey::Closure {
                signature: fn_ret_p,
                environment: &[ptr_i32],
            },
        );
        let p_init = b.emit_local(p_x, tr(ptr_i32), SPAN);
        let cap_body = b.emit_local(cap_p, tr(ptr_i32), SPAN);
        let clos = b.emit_closure(
            &[],
            &[CaptureSpec {
                binding: cap_p,
                ty: tr(ptr_i32),
                initializer: p_init,
            }],
            cap_body,
            tr(clos_p_ty),
            SPAN,
        );
        let c_ct = b.emit_function(call_thunk, tr(thunk_sig), SPAN);
        let call_ct = b.emit_call_simple(c_ct, &[clos], tr(ptr_i32), SPAN);
        let let_res = b.emit_let(res_loc, call_ct, tr(TermId::VOID), SPAN);

        let p_k = b.emit_local(p_x, tr(ptr_i32), SPAN);
        let kill_e = b.emit_mem_effect_atomic(
            AtomicMemoryEffectKind::Kill,
            p_k,
            ExprId::NONE,
            tr(TermId::MEMORY_EFFECT),
            SPAN,
        );
        let res_u = b.emit_local(res_loc, tr(ptr_i32), SPAN);
        let rd = b.emit_read_ptr(res_u, tr(TermId::I32), SPAN);
        let root = b.emit_block(&[let_res, kill_e], rd, tr(TermId::I32), SPAN);
        attach_body(&fcu, thunk_uaf, b.finish(root));
    }
    let err_ct = verify_unit(&mut pt, VerifyKey::Decl(thunk_uaf), &provider)
        .expect_err("call_thunk MUST propagate closure capture dep so kill(p) triggers E7302");
    assert_eq!(
        fcu.diags.get(err_ct).unwrap().code,
        Some(diag_code::USE_AFTER_KILL)
    );
}
