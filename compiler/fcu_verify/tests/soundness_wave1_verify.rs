//! Soundness regression tests for Wave 1 `fcu_verify` fixes:
//! - Issue 0058: loop `decreases` prefix conditional `continue` & non-noop `leading_guard`,
//!   short-circuit `and`/`or` RHS mutation propagation, `EffectHandle` handler-arm mutation
//!   invalidation, and signed `INT_MIN / -1` / `INT_MIN % -1` `NO_TRAP_OR_UNWIND` / `Verified` safety.
//! - Issue 0061: by-value `x.dyn(Trait)` lexical-block/loop-iteration stack escape (`E7306`),
//!   `DynCast` `env_arguments` tracking (`E7306`), by-value `Linear` erasure rejection (`E7409`),
//!   and `DynCall` `!by_value_receiver` borrow preserving `ScopeExitDrop` for `dyn Trait` and `%c dyn Trait`.

use std::sync::Arc;

use body_ir::{
    AnalUnitId, BodyIrBuilder, ContractBoundary as BodyBoundary, EffectAbi, EffectHandlerInput,
    EffectOp, ExprId, FunctionPhase, IntegerOp, LocalFlags, LocalMeta, MatchArmRef, PredicateKind,
    PredicateRole, RawOp, SafetyLevel as BodySafety, SourceRange,
};
use fcu::{
    AnalUnit, ContractBoundary, DeclAttrBits, DeclFlags, DeclId, DeclKind, DeclMeta, DeclSigData,
    ExtraSlice, Fcu, FcuConfig, FileId, ModuleId, NominalHeaderData, NominalLayoutData, OptDeclId,
    OptSymId, OptTermId, PackageId, SafetyLevel, StableDefHash128, TermId, ThreadId, TypeRef,
    VerifyFlags, VerifyKey,
};
use fcu_verify::{
    CleanupAction, FcuVerifyProvider, FlowElisionBitset, decode_cleanup_plan,
    default_needs_drop_type, diag_code, primitive_int_domain, primitive_safe_arith_domain,
    verify_unit,
};
use semantic_pool::{ParamSpec, Sort, TermKey};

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

fn publish_fn_sig(
    fcu: &Fcu,
    decl: DeclId,
    param_tys: &[TermId],
    ret_ty: TermId,
    safety_level: SafetyLevel,
    attrs: DeclAttrBits,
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
            safety_level,
            attrs,
        },
    );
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

fn publish_test_impl(
    fcu: &Fcu,
    trait_decl: DeclId,
    target_decl: DeclId,
    target_ty: TermId,
    impl_decl: DeclId,
) {
    fcu.decls.impls.publish(
        impl_decl.0,
        fcu::ImplHeaderData {
            trait_decl,
            subject: target_ty,
            type_params: ExtraSlice::EMPTY,
            clauses: ExtraSlice::EMPTY,
            phase: fcu::ImplPhase::Runtime,
            named_impl: OptSymId::NONE,
            assoc_recipes: ExtraSlice::EMPTY,
            methods: ExtraSlice::EMPTY,
        },
    );
    fcu.impl_index.publish_bucket(
        trait_decl,
        fcu::TypeHeadKey::nominal(target_decl),
        vec![impl_decl],
    );
}

// ============================================================================
// Issue 0058 — Arith/Termination Prover Soundness
// ============================================================================

#[test]
fn issue_0058_prefix_conditional_continue_rejects_decreases_and_terminates() {
    let fcu = Fcu::new(1);
    let provider = FcuVerifyProvider::new();
    let mut pt = fcu.per_thread(ThreadId::MAIN);

    // Helper building:
    //   var i: i32 = n;
    //   while i > 0 {
    //       if i == 5 { continue; }
    //       decreases i;
    //       i = i - 1;
    //   }
    //   i
    let build_fn = |fcu: &Fcu, name: &str, safety: BodySafety| -> DeclId {
        let decl = alloc_fn_decl(fcu, name, ContractBoundary::Public, DeclFlags::IS_PUBLIC);
        publish_fn_sig(
            fcu,
            decl,
            &[TermId::I32],
            TermId::I32,
            match safety {
                BodySafety::Verified => SafetyLevel::Verified,
                _ => SafetyLevel::Safe,
            },
            DeclAttrBits::empty(),
        );
        let mut b = new_builder(decl, safety, BodyBoundary::Public);
        let p_n = b.push_param(tr(TermId::I32), OptSymId::NONE, false);
        let i_loc = b.push_local(LocalMeta::new(
            tr(TermId::I32),
            OptSymId::NONE,
            LocalFlags::MUTABLE,
            0,
        ));
        let lbl = b.push_local(LocalMeta::new(
            tr(TermId::VOID),
            OptSymId::NONE,
            LocalFlags::LOOP_LABEL,
            0,
        ));
        let n_val = b.emit_local(p_n, tr(TermId::I32), SPAN);
        let init_i = b.emit_let(i_loc, n_val, tr(TermId::VOID), SPAN);

        // Leading while guard: `if !(i > 0) { break; }`
        let i_g = b.emit_local(i_loc, tr(TermId::I32), SPAN);
        let z0 = b.emit_lit_i64(0, tr(TermId::I32), SPAN);
        let gt0 = b.emit_int_binary(IntegerOp::Greater, i_g, z0, tr(TermId::BOOL), SPAN);
        let not_gt0 = b.emit_not(gt0, tr(TermId::BOOL), SPAN);
        let brk = b.emit_break(lbl, tr(TermId::NEVER), SPAN);
        let u1 = b.emit_unit(tr(TermId::UNIT), SPAN);
        let guard_if = b.emit_if(not_gt0, brk, u1, tr(TermId::UNIT), SPAN);

        // Prefix conditional continue: `if i == 5 { continue; }`
        let i_c = b.emit_local(i_loc, tr(TermId::I32), SPAN);
        let five = b.emit_lit_i64(5, tr(TermId::I32), SPAN);
        let eq5 = b.emit_int_binary(IntegerOp::Equal, i_c, five, tr(TermId::BOOL), SPAN);
        let cont = b.emit_continue(lbl, tr(TermId::NEVER), SPAN);
        let u2 = b.emit_unit(tr(TermId::UNIT), SPAN);
        let prefix_cont_if = b.emit_if(eq5, cont, u2, tr(TermId::UNIT), SPAN);

        // `decreases i;`
        let i_dec = b.emit_local(i_loc, tr(TermId::I32), SPAN);
        let dec = b.emit_predicate(
            PredicateKind::Check,
            Some(PredicateRole::LoopDecreases),
            i_dec,
            tr(TermId::VOID),
            SPAN,
        );

        // `i = i - 1;`
        let i_sub = b.emit_local(i_loc, tr(TermId::I32), SPAN);
        let one = b.emit_lit_i64(1, tr(TermId::I32), SPAN);
        let dec_val = b.emit_int_binary(IntegerOp::Subtract, i_sub, one, tr(TermId::I32), SPAN);
        let assign_i = b.emit_assign(i_loc, &[], dec_val, tr(TermId::VOID), SPAN);

        let u3 = b.emit_unit(tr(TermId::UNIT), SPAN);
        let loop_blk = b.emit_block(
            &[guard_if, prefix_cont_if, dec, assign_i],
            u3,
            tr(TermId::UNIT),
            SPAN,
        );
        let lp = b.emit_loop(lbl, loop_blk, tr(TermId::VOID), SPAN);
        let ret_i = b.emit_local(i_loc, tr(TermId::I32), SPAN);
        let root = b.emit_block(&[init_i, lp], ret_i, tr(TermId::I32), SPAN);
        attach_body(fcu, decl, b.finish(root));
        decl
    };

    // 1. Verified mode MUST reject with E7504 (`UNPROVEN_PREDICATE`).
    let ver_decl = build_fn(&fcu, "inf_prefix_continue_verified", BodySafety::Verified);
    let err = verify_unit(&mut pt, VerifyKey::Decl(ver_decl), &provider)
        .expect_err("prefix conditional continue before decreases MUST fail in verified fn");
    assert_eq!(
        fcu.diags.get(err).unwrap().code,
        Some(diag_code::UNPROVEN_PREDICATE)
    );

    // 2. Safe mode MUST NOT certify `VerifyFlags::TERMINATES`.
    let safe_decl = build_fn(&fcu, "inf_prefix_continue_safe", BodySafety::Safe);
    let sid = verify_unit(&mut pt, VerifyKey::Decl(safe_decl), &provider)
        .expect("safe fn should produce summary without TERMINATES");
    let s = fcu.summaries.get(sid).unwrap();
    assert!(
        !s.flags.contains(VerifyFlags::TERMINATES),
        "infinite loop with prefix conditional continue MUST NOT certify TERMINATES"
    );
}

#[test]
fn issue_0058_non_noop_leading_guard_then_branch_rejects_decreases() {
    let fcu = Fcu::new(1);
    let provider = FcuVerifyProvider::new();
    let mut pt = fcu.per_thread(ThreadId::MAIN);

    // loop {
    //     if i > 0 { if i == 5 { continue; } } else { break; }
    //     decreases i;
    //     i = i - 1;
    // }
    let decl = alloc_fn_decl(
        &fcu,
        "non_noop_leading_guard_then",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    publish_fn_sig(
        &fcu,
        decl,
        &[TermId::I32],
        TermId::I32,
        SafetyLevel::Verified,
        DeclAttrBits::empty(),
    );
    let mut b = new_builder(decl, BodySafety::Verified, BodyBoundary::Public);
    let p_n = b.push_param(tr(TermId::I32), OptSymId::NONE, false);
    let i_loc = b.push_local(LocalMeta::new(
        tr(TermId::I32),
        OptSymId::NONE,
        LocalFlags::MUTABLE,
        0,
    ));
    let lbl = b.push_local(LocalMeta::new(
        tr(TermId::VOID),
        OptSymId::NONE,
        LocalFlags::LOOP_LABEL,
        0,
    ));
    let n_val = b.emit_local(p_n, tr(TermId::I32), SPAN);
    let init_i = b.emit_let(i_loc, n_val, tr(TermId::VOID), SPAN);

    let i_g = b.emit_local(i_loc, tr(TermId::I32), SPAN);
    let z0 = b.emit_lit_i64(0, tr(TermId::I32), SPAN);
    let gt0 = b.emit_int_binary(IntegerOp::Greater, i_g, z0, tr(TermId::BOOL), SPAN);

    // Non-noop `then_branch` containing conditional `continue`!
    let i_c = b.emit_local(i_loc, tr(TermId::I32), SPAN);
    let five = b.emit_lit_i64(5, tr(TermId::I32), SPAN);
    let eq5 = b.emit_int_binary(IntegerOp::Equal, i_c, five, tr(TermId::BOOL), SPAN);
    let cont = b.emit_continue(lbl, tr(TermId::NEVER), SPAN);
    let u_inner = b.emit_unit(tr(TermId::UNIT), SPAN);
    let then_br = b.emit_if(eq5, cont, u_inner, tr(TermId::UNIT), SPAN);
    let else_br = b.emit_break(lbl, tr(TermId::NEVER), SPAN);
    let leading_if = b.emit_if(gt0, then_br, else_br, tr(TermId::UNIT), SPAN);

    let i_dec = b.emit_local(i_loc, tr(TermId::I32), SPAN);
    let dec = b.emit_predicate(
        PredicateKind::Check,
        Some(PredicateRole::LoopDecreases),
        i_dec,
        tr(TermId::VOID),
        SPAN,
    );
    let i_sub = b.emit_local(i_loc, tr(TermId::I32), SPAN);
    let one = b.emit_lit_i64(1, tr(TermId::I32), SPAN);
    let sub = b.emit_int_binary(IntegerOp::Subtract, i_sub, one, tr(TermId::I32), SPAN);
    let assign_i = b.emit_assign(i_loc, &[], sub, tr(TermId::VOID), SPAN);

    let u_end = b.emit_unit(tr(TermId::UNIT), SPAN);
    let loop_blk = b.emit_block(&[leading_if, dec, assign_i], u_end, tr(TermId::UNIT), SPAN);
    let lp = b.emit_loop(lbl, loop_blk, tr(TermId::VOID), SPAN);
    let ret_i = b.emit_local(i_loc, tr(TermId::I32), SPAN);
    let root = b.emit_block(&[init_i, lp], ret_i, tr(TermId::I32), SPAN);
    attach_body(&fcu, decl, b.finish(root));

    let err = verify_unit(&mut pt, VerifyKey::Decl(decl), &provider)
        .expect_err("non-noop then_branch in leading else-break guard MUST NOT bypass decreases");
    assert_eq!(
        fcu.diags.get(err).unwrap().code,
        Some(diag_code::UNPROVEN_PREDICATE)
    );
}

#[test]
fn issue_0058_shortcircuit_and_or_propagates_rhs_mutation() {
    let fcu = Fcu::new(1);
    let provider = FcuVerifyProvider::new();
    let mut pt = fcu.per_thread(ThreadId::MAIN);

    // Build:
    //   var x: i32 = 1;
    //   let _ = <lhs_const> <AND|OR> do { x = 0; true };
    //   asserts x == 1;
    //   10 / x
    let build_sc =
        |fcu: &Fcu, name: &str, is_and: bool, safety: BodySafety| -> (DeclId, ExprId, ExprId) {
            let decl = alloc_fn_decl(fcu, name, ContractBoundary::Public, DeclFlags::IS_PUBLIC);
            publish_fn_sig(
                fcu,
                decl,
                &[],
                TermId::I32,
                match safety {
                    BodySafety::Verified => SafetyLevel::Verified,
                    _ => SafetyLevel::Safe,
                },
                DeclAttrBits::empty(),
            );
            let mut b = new_builder(decl, safety, BodyBoundary::Public);
            let x_loc = b.push_local(LocalMeta::new(
                tr(TermId::I32),
                OptSymId::NONE,
                LocalFlags::MUTABLE,
                0,
            ));
            let one = b.emit_lit_i64(1, tr(TermId::I32), SPAN);
            let init_x = b.emit_let(x_loc, one, tr(TermId::VOID), SPAN);

            let lhs = b.emit_lit_bool(is_and, tr(TermId::BOOL), SPAN);
            let zero = b.emit_lit_i64(0, tr(TermId::I32), SPAN);
            let set_zero = b.emit_assign(x_loc, &[], zero, tr(TermId::VOID), SPAN);
            let r_true = b.emit_lit_bool(true, tr(TermId::BOOL), SPAN);
            let rhs = b.emit_block(&[set_zero], r_true, tr(TermId::BOOL), SPAN);
            let sc = b.emit_binary(
                if is_and { RawOp::AND } else { RawOp::OR },
                lhs,
                rhs,
                tr(TermId::BOOL),
                SPAN,
            );
            let disc = b.emit_discard(sc, tr(TermId::VOID), SPAN);

            let x_chk = b.emit_local(x_loc, tr(TermId::I32), SPAN);
            let one_chk = b.emit_lit_i64(1, tr(TermId::I32), SPAN);
            let eq1 = b.emit_int_binary(IntegerOp::Equal, x_chk, one_chk, tr(TermId::BOOL), SPAN);
            let assert_e = b.emit_predicate(
                PredicateKind::Check,
                Some(PredicateRole::Assert),
                eq1,
                tr(TermId::VOID),
                SPAN,
            );

            let ten = b.emit_lit_i64(10, tr(TermId::I32), SPAN);
            let x_div = b.emit_local(x_loc, tr(TermId::I32), SPAN);
            let div_e =
                b.emit_int_binary(IntegerOp::DivideTrunc, ten, x_div, tr(TermId::I32), SPAN);
            let root = b.emit_block(&[init_x, disc, assert_e], div_e, tr(TermId::I32), SPAN);
            attach_body(fcu, decl, b.finish(root));
            (decl, assert_e, div_e)
        };

    // 1. `true and do { x = 0; true }` in verified fn MUST fail (asserts x == 1 is statically false!).
    let (and_ver, _, _) = build_sc(&fcu, "stale_and_verified", true, BodySafety::Verified);
    let err_and = verify_unit(&mut pt, VerifyKey::Decl(and_ver), &provider)
        .expect_err("short-circuit `and` RHS mutation MUST invalidate x == 1");
    assert_eq!(
        fcu.diags.get(err_and).unwrap().code,
        Some(diag_code::UNPROVEN_PREDICATE)
    );

    // 2. `false or do { x = 0; true }` in verified fn MUST fail!
    let (or_ver, _, _) = build_sc(&fcu, "stale_or_verified", false, BodySafety::Verified);
    let err_or = verify_unit(&mut pt, VerifyKey::Decl(or_ver), &provider)
        .expect_err("short-circuit `or` RHS mutation MUST invalidate x == 1");
    assert_eq!(
        fcu.diags.get(err_or).unwrap().code,
        Some(diag_code::UNPROVEN_PREDICATE)
    );

    // 3. Unknown-LHS short-circuit `cond and do { x = 0; true }` in safe fn MUST NOT elide `asserts x == 1`
    //    and MUST NOT certify `NO_TRAP_OR_UNWIND` on `10 / x`.
    let sc_safe = alloc_fn_decl(
        &fcu,
        "stale_and_unknown_lhs_safe",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    publish_fn_sig(
        &fcu,
        sc_safe,
        &[TermId::BOOL],
        TermId::I32,
        SafetyLevel::Safe,
        DeclAttrBits::empty(),
    );
    let mut b = new_builder(sc_safe, BodySafety::Safe, BodyBoundary::Public);
    let p_cond = b.push_param(tr(TermId::BOOL), OptSymId::NONE, false);
    let x_loc = b.push_local(LocalMeta::new(
        tr(TermId::I32),
        OptSymId::NONE,
        LocalFlags::MUTABLE,
        0,
    ));
    let one = b.emit_lit_i64(1, tr(TermId::I32), SPAN);
    let init_x = b.emit_let(x_loc, one, tr(TermId::VOID), SPAN);
    let lhs = b.emit_local(p_cond, tr(TermId::BOOL), SPAN);
    let zero = b.emit_lit_i64(0, tr(TermId::I32), SPAN);
    let set_zero = b.emit_assign(x_loc, &[], zero, tr(TermId::VOID), SPAN);
    let r_true = b.emit_lit_bool(true, tr(TermId::BOOL), SPAN);
    let rhs = b.emit_block(&[set_zero], r_true, tr(TermId::BOOL), SPAN);
    let sc = b.emit_binary(RawOp::AND, lhs, rhs, tr(TermId::BOOL), SPAN);
    let disc = b.emit_discard(sc, tr(TermId::VOID), SPAN);
    let x_chk = b.emit_local(x_loc, tr(TermId::I32), SPAN);
    let one_chk = b.emit_lit_i64(1, tr(TermId::I32), SPAN);
    let eq1 = b.emit_int_binary(IntegerOp::Equal, x_chk, one_chk, tr(TermId::BOOL), SPAN);
    let assert_e = b.emit_predicate(
        PredicateKind::Check,
        Some(PredicateRole::Assert),
        eq1,
        tr(TermId::VOID),
        SPAN,
    );
    let ten = b.emit_lit_i64(10, tr(TermId::I32), SPAN);
    let x_div = b.emit_local(x_loc, tr(TermId::I32), SPAN);
    let div_e = b.emit_int_binary(IntegerOp::DivideTrunc, ten, x_div, tr(TermId::I32), SPAN);
    let root = b.emit_block(&[init_x, disc, assert_e], div_e, tr(TermId::I32), SPAN);
    attach_body(&fcu, sc_safe, b.finish(root));

    let sid = verify_unit(&mut pt, VerifyKey::Decl(sc_safe), &provider)
        .expect("safe fn should verify with conservative flags");
    let s = fcu.summaries.get(sid).unwrap();
    let elisions = fcu.summaries.extra_slice(s.flow_elisions);
    assert!(
        !FlowElisionBitset::slice_contains(elisions, assert_e.0),
        "asserts x == 1 after mutating short-circuit `and` MUST NOT be elided"
    );
    assert!(
        !FlowElisionBitset::slice_contains(elisions, div_e.0),
        "10 / x after mutating short-circuit `and` MUST NOT elide div-by-zero check"
    );
    assert!(
        !s.flags.contains(VerifyFlags::NO_TRAP_OR_UNWIND),
        "mutating short-circuit `and` followed by `10 / x` MUST clear NO_TRAP_OR_UNWIND"
    );

    // 4. Infinite loop via short-circuit `and` mutation (`i = i + 1` inside RHS, then `i = i - 1`)
    //    MUST NOT certify `TERMINATES`!
    let sc_loop = alloc_fn_decl(
        &fcu,
        "shortcircuit_and_infinite_loop",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    publish_fn_sig(
        &fcu,
        sc_loop,
        &[TermId::I32],
        TermId::I32,
        SafetyLevel::Safe,
        DeclAttrBits::empty(),
    );
    let mut b = new_builder(sc_loop, BodySafety::Safe, BodyBoundary::Public);
    let p_n = b.push_param(tr(TermId::I32), OptSymId::NONE, false);
    let i_loc = b.push_local(LocalMeta::new(
        tr(TermId::I32),
        OptSymId::NONE,
        LocalFlags::MUTABLE,
        0,
    ));
    let lbl = b.push_local(LocalMeta::new(
        tr(TermId::VOID),
        OptSymId::NONE,
        LocalFlags::LOOP_LABEL,
        0,
    ));
    let n_v = b.emit_local(p_n, tr(TermId::I32), SPAN);
    let init_i = b.emit_let(i_loc, n_v, tr(TermId::VOID), SPAN);
    let i_g = b.emit_local(i_loc, tr(TermId::I32), SPAN);
    let z0 = b.emit_lit_i64(0, tr(TermId::I32), SPAN);
    let gt0 = b.emit_int_binary(IntegerOp::Greater, i_g, z0, tr(TermId::BOOL), SPAN);
    let not_gt0 = b.emit_not(gt0, tr(TermId::BOOL), SPAN);
    let brk = b.emit_break(lbl, tr(TermId::NEVER), SPAN);
    let u0 = b.emit_unit(tr(TermId::UNIT), SPAN);
    let guard = b.emit_if(not_gt0, brk, u0, tr(TermId::UNIT), SPAN);
    let i_d = b.emit_local(i_loc, tr(TermId::I32), SPAN);
    let dec = b.emit_predicate(
        PredicateKind::Check,
        Some(PredicateRole::LoopDecreases),
        i_d,
        tr(TermId::VOID),
        SPAN,
    );
    let t_lit = b.emit_lit_bool(true, tr(TermId::BOOL), SPAN);
    let i_inc = b.emit_local(i_loc, tr(TermId::I32), SPAN);
    let one1 = b.emit_lit_i64(1, tr(TermId::I32), SPAN);
    let add1 = b.emit_int_binary(IntegerOp::Add, i_inc, one1, tr(TermId::I32), SPAN);
    let set_inc = b.emit_assign(i_loc, &[], add1, tr(TermId::VOID), SPAN);
    let t2 = b.emit_lit_bool(true, tr(TermId::BOOL), SPAN);
    let rhs_inc = b.emit_block(&[set_inc], t2, tr(TermId::BOOL), SPAN);
    let sc_e = b.emit_binary(RawOp::AND, t_lit, rhs_inc, tr(TermId::BOOL), SPAN);
    let disc_e = b.emit_discard(sc_e, tr(TermId::VOID), SPAN);
    let i_sub = b.emit_local(i_loc, tr(TermId::I32), SPAN);
    let one2 = b.emit_lit_i64(1, tr(TermId::I32), SPAN);
    let sub1 = b.emit_int_binary(IntegerOp::Subtract, i_sub, one2, tr(TermId::I32), SPAN);
    let set_sub = b.emit_assign(i_loc, &[], sub1, tr(TermId::VOID), SPAN);
    let u1 = b.emit_unit(tr(TermId::UNIT), SPAN);
    let lblk = b.emit_block(&[guard, dec, disc_e, set_sub], u1, tr(TermId::UNIT), SPAN);
    let lp = b.emit_loop(lbl, lblk, tr(TermId::VOID), SPAN);
    let ret_i = b.emit_local(i_loc, tr(TermId::I32), SPAN);
    let root = b.emit_block(&[init_i, lp], ret_i, tr(TermId::I32), SPAN);
    attach_body(&fcu, sc_loop, b.finish(root));

    let sid_loop = verify_unit(&mut pt, VerifyKey::Decl(sc_loop), &provider).unwrap();
    let s_loop = fcu.summaries.get(sid_loop).unwrap();
    assert!(
        !s_loop.flags.contains(VerifyFlags::TERMINATES),
        "loop mutated by short-circuit `and` RHS MUST NOT certify TERMINATES"
    );
}

#[test]
fn issue_0058_effect_handle_arm_mutation_invalidates_stale_facts() {
    let fcu = Fcu::new(1);
    let provider = FcuVerifyProvider::new();
    let mut pt = fcu.per_thread(ThreadId::MAIN);

    let ping_op = alloc_decl(
        &fcu,
        DeclKind::EffectOp,
        ModuleId(0),
        "ping",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC | DeclFlags::IS_DIRECT_PASSING,
    );
    publish_fn_sig(
        &fcu,
        ping_op,
        &[],
        TermId::UNIT,
        SafetyLevel::Safe,
        DeclAttrBits::empty(),
    );
    let ping_sig = fcu.decls.sigs.get(ping_op.0).unwrap().sig;

    // 1. Inside handled computation: `var x = 1; do { ping()#; asserts x == 1; 10 / x }# { ping() => { x = 0; () } }`
    //    MUST fail in `verified fn` (E7504 on `asserts x == 1` / E7503 on `10 / x`).
    let ver_fn = alloc_fn_decl(
        &fcu,
        "handler_verified_div0",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    publish_fn_sig(
        &fcu,
        ver_fn,
        &[],
        TermId::I32,
        SafetyLevel::Verified,
        DeclAttrBits::empty(),
    );
    let mut b = new_builder(ver_fn, BodySafety::Verified, BodyBoundary::Public);
    let x_loc = b.push_local(LocalMeta::new(
        tr(TermId::I32),
        OptSymId::NONE,
        LocalFlags::MUTABLE,
        0,
    ));
    let one = b.emit_lit_i64(1, tr(TermId::I32), SPAN);
    let init_x = b.emit_let(x_loc, one, tr(TermId::VOID), SPAN);

    let op = EffectOp {
        declaration: ping_op,
        arguments: ExtraSlice::EMPTY,
    };
    let req = b.emit_effect_request(
        op,
        EffectAbi::DirectPassing,
        0,
        tr(ping_sig),
        &[],
        tr(TermId::UNIT),
        SPAN,
    );
    let req_disc = b.emit_discard(req, tr(TermId::VOID), SPAN);
    let x_a = b.emit_local(x_loc, tr(TermId::I32), SPAN);
    let one_a = b.emit_lit_i64(1, tr(TermId::I32), SPAN);
    let eq1 = b.emit_int_binary(IntegerOp::Equal, x_a, one_a, tr(TermId::BOOL), SPAN);
    let assert_in = b.emit_predicate(
        PredicateKind::Check,
        Some(PredicateRole::Assert),
        eq1,
        tr(TermId::VOID),
        SPAN,
    );
    let ten = b.emit_lit_i64(10, tr(TermId::I32), SPAN);
    let x_d = b.emit_local(x_loc, tr(TermId::I32), SPAN);
    let div_in = b.emit_int_binary(IntegerOp::DivideTrunc, ten, x_d, tr(TermId::I32), SPAN);
    let comp = b.emit_block(&[req_disc, assert_in], div_in, tr(TermId::I32), SPAN);

    let zero = b.emit_lit_i64(0, tr(TermId::I32), SPAN);
    let set_x0 = b.emit_assign(x_loc, &[], zero, tr(TermId::VOID), SPAN);
    let u_arm = b.emit_unit(tr(TermId::UNIT), SPAN);
    let arm_body = b.emit_block(&[set_x0], u_arm, tr(TermId::UNIT), SPAN);
    let pat = b.pat_wild(SPAN);
    let arm = MatchArmRef {
        pattern: pat,
        guard: ExprId::NONE,
        body: arm_body,
    };
    let handler = EffectHandlerInput {
        operation: op,
        abi: EffectAbi::DirectPassing,
        is_inline: false,
        fallback: None,
        signature: tr(ping_sig),
        arms: &[arm],
    };
    let handle_e = b.emit_effect_handle(comp, &[handler], &[], tr(TermId::I32), SPAN);
    let root = b.emit_block(&[init_x], handle_e, tr(TermId::I32), SPAN);
    attach_body(&fcu, ver_fn, b.finish(root));

    let err = verify_unit(&mut pt, VerifyKey::Decl(ver_fn), &provider).expect_err(
        "handler arm mutating x = 0 MUST reject asserts x == 1 / 10 / x in verified fn",
    );
    assert!(
        matches!(
            fcu.diags.get(err).unwrap().code,
            Some(diag_code::UNPROVEN_PREDICATE) | Some(diag_code::UNPROVEN_DIV_BY_ZERO)
        ),
        "expected E7504 or E7503, got {:?}",
        fcu.diags.get(err).unwrap().code
    );

    // 2. Post-`EffectHandle` stale fact check in safe fn:
    //    `var x = 1; do { ping()#; () }# { ping() => { x = 0; () } }; asserts x == 1; 0`
    //    MUST NOT elide `asserts x == 1`!
    let post_fn = alloc_fn_decl(
        &fcu,
        "handler_post_assert_not_elided",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    publish_fn_sig(
        &fcu,
        post_fn,
        &[],
        TermId::I32,
        SafetyLevel::Safe,
        DeclAttrBits::empty(),
    );
    let mut b = new_builder(post_fn, BodySafety::Safe, BodyBoundary::Public);
    let x_loc = b.push_local(LocalMeta::new(
        tr(TermId::I32),
        OptSymId::NONE,
        LocalFlags::MUTABLE,
        0,
    ));
    let one = b.emit_lit_i64(1, tr(TermId::I32), SPAN);
    let init_x = b.emit_let(x_loc, one, tr(TermId::VOID), SPAN);
    let req = b.emit_effect_request(
        op,
        EffectAbi::DirectPassing,
        0,
        tr(ping_sig),
        &[],
        tr(TermId::UNIT),
        SPAN,
    );
    let zero = b.emit_lit_i64(0, tr(TermId::I32), SPAN);
    let set_x0 = b.emit_assign(x_loc, &[], zero, tr(TermId::VOID), SPAN);
    let u_arm = b.emit_unit(tr(TermId::UNIT), SPAN);
    let arm_body = b.emit_block(&[set_x0], u_arm, tr(TermId::UNIT), SPAN);
    let pat = b.pat_wild(SPAN);
    let arm = MatchArmRef {
        pattern: pat,
        guard: ExprId::NONE,
        body: arm_body,
    };
    let handler = EffectHandlerInput {
        operation: op,
        abi: EffectAbi::DirectPassing,
        is_inline: false,
        fallback: None,
        signature: tr(ping_sig),
        arms: &[arm],
    };
    let handle_e = b.emit_effect_handle(req, &[handler], &[], tr(TermId::UNIT), SPAN);
    let disc_h = b.emit_discard(handle_e, tr(TermId::VOID), SPAN);
    let x_post = b.emit_local(x_loc, tr(TermId::I32), SPAN);
    let one_post = b.emit_lit_i64(1, tr(TermId::I32), SPAN);
    let eq_post = b.emit_int_binary(IntegerOp::Equal, x_post, one_post, tr(TermId::BOOL), SPAN);
    let assert_post = b.emit_predicate(
        PredicateKind::Check,
        Some(PredicateRole::Assert),
        eq_post,
        tr(TermId::VOID),
        SPAN,
    );
    let ret0 = b.emit_lit_i64(0, tr(TermId::I32), SPAN);
    let root = b.emit_block(&[init_x, disc_h, assert_post], ret0, tr(TermId::I32), SPAN);
    attach_body(&fcu, post_fn, b.finish(root));

    let sid = verify_unit(&mut pt, VerifyKey::Decl(post_fn), &provider).unwrap();
    let s = fcu.summaries.get(sid).unwrap();
    assert!(
        !FlowElisionBitset::slice_contains(
            fcu.summaries.extra_slice(s.flow_elisions),
            assert_post.0
        ),
        "asserts x == 1 after EffectHandle mutating x = 0 MUST NOT be elided"
    );
}

#[test]
fn issue_0058_signed_div_rem_min_neg1_requires_overflow_proof() {
    let fcu = Fcu::new(1);
    let provider = FcuVerifyProvider::new();
    let mut pt = fcu.per_thread(ThreadId::MAIN);

    // 1. `verified fn div_neg1(x: i64) -> i64 { x / -1i64 }` MUST fail E7503.
    let div_neg1 = alloc_fn_decl(
        &fcu,
        "verified_div_neg1",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    publish_fn_sig(
        &fcu,
        div_neg1,
        &[TermId::I64],
        TermId::I64,
        SafetyLevel::Verified,
        DeclAttrBits::empty(),
    );
    let mut b = new_builder(div_neg1, BodySafety::Verified, BodyBoundary::Public);
    let px = b.push_param(tr(TermId::I64), OptSymId::NONE, false);
    let x1 = b.emit_local(px, tr(TermId::I64), SPAN);
    let neg1 = b.emit_lit_i64(-1, tr(TermId::I64), SPAN);
    let div_e = b.emit_int_binary(IntegerOp::DivideTrunc, x1, neg1, tr(TermId::I64), SPAN);
    attach_body(&fcu, div_neg1, b.finish(div_e));
    let err = verify_unit(&mut pt, VerifyKey::Decl(div_neg1), &provider)
        .expect_err("signed `x / -1` without `x != MIN` MUST fail verified fn");
    assert_eq!(
        fcu.diags.get(err).unwrap().code,
        Some(diag_code::UNPROVEN_DIV_BY_ZERO)
    );

    // 2. `verified fn rem_neg1(x: i64) -> i64 { x % -1i64 }` MUST fail E7503.
    let rem_neg1 = alloc_fn_decl(
        &fcu,
        "verified_rem_neg1",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    publish_fn_sig(
        &fcu,
        rem_neg1,
        &[TermId::I64],
        TermId::I64,
        SafetyLevel::Verified,
        DeclAttrBits::empty(),
    );
    let mut b = new_builder(rem_neg1, BodySafety::Verified, BodyBoundary::Public);
    let px = b.push_param(tr(TermId::I64), OptSymId::NONE, false);
    let x1 = b.emit_local(px, tr(TermId::I64), SPAN);
    let neg1 = b.emit_lit_i64(-1, tr(TermId::I64), SPAN);
    let rem_e = b.emit_int_binary(IntegerOp::RemainderTrunc, x1, neg1, tr(TermId::I64), SPAN);
    attach_body(&fcu, rem_neg1, b.finish(rem_e));
    let err = verify_unit(&mut pt, VerifyKey::Decl(rem_neg1), &provider)
        .expect_err("signed `x % -1` without `x != MIN` MUST fail verified fn");
    assert_eq!(
        fcu.diags.get(err).unwrap().code,
        Some(diag_code::UNPROVEN_DIV_BY_ZERO)
    );

    // 3. Safe `x / -1i64` MUST NOT set `NO_TRAP_OR_UNWIND` or `flow_elisions`.
    let safe_neg1 = alloc_fn_decl(
        &fcu,
        "safe_div_neg1",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    publish_fn_sig(
        &fcu,
        safe_neg1,
        &[TermId::I64],
        TermId::I64,
        SafetyLevel::Safe,
        DeclAttrBits::empty(),
    );
    let mut b = new_builder(safe_neg1, BodySafety::Safe, BodyBoundary::Public);
    let px = b.push_param(tr(TermId::I64), OptSymId::NONE, false);
    let x1 = b.emit_local(px, tr(TermId::I64), SPAN);
    let neg1 = b.emit_lit_i64(-1, tr(TermId::I64), SPAN);
    let div_s = b.emit_int_binary(IntegerOp::DivideTrunc, x1, neg1, tr(TermId::I64), SPAN);
    attach_body(&fcu, safe_neg1, b.finish(div_s));
    let sid = verify_unit(&mut pt, VerifyKey::Decl(safe_neg1), &provider).unwrap();
    let s = fcu.summaries.get(sid).unwrap();
    assert!(
        !s.flags.contains(VerifyFlags::NO_TRAP_OR_UNWIND),
        "safe signed `x / -1` MUST NOT certify NO_TRAP_OR_UNWIND"
    );
    assert!(
        !FlowElisionBitset::slice_contains(fcu.summaries.extra_slice(s.flow_elisions), div_s.0),
        "safe signed `x / -1` MUST NOT elide trap check"
    );

    // 4. `verified fn div_only_nonzero(x: i64, y: i64) requires y != 0 { x / y }` MUST fail E7503.
    let only_nz = alloc_fn_decl(
        &fcu,
        "verified_signed_only_nonzero",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    publish_fn_sig(
        &fcu,
        only_nz,
        &[TermId::I64, TermId::I64],
        TermId::I64,
        SafetyLevel::Verified,
        DeclAttrBits::empty(),
    );
    let mut b = new_builder(only_nz, BodySafety::Verified, BodyBoundary::Public);
    let px = b.push_param(tr(TermId::I64), OptSymId::NONE, false);
    let py = b.push_param(tr(TermId::I64), OptSymId::NONE, false);
    let y_p = b.emit_local(py, tr(TermId::I64), SPAN);
    let z0 = b.emit_lit_i64(0, tr(TermId::I64), SPAN);
    let ne0 = b.emit_int_binary(IntegerOp::NotEqual, y_p, z0, tr(TermId::BOOL), SPAN);
    b.set_preconditions(&[ne0]);
    let xu = b.emit_local(px, tr(TermId::I64), SPAN);
    let yu = b.emit_local(py, tr(TermId::I64), SPAN);
    let dv = b.emit_int_binary(IntegerOp::DivideTrunc, xu, yu, tr(TermId::I64), SPAN);
    attach_body(&fcu, only_nz, b.finish(dv));
    let err = verify_unit(&mut pt, VerifyKey::Decl(only_nz), &provider)
        .expect_err("signed `x / y` with only `y != 0` MUST fail verified fn");
    assert_eq!(
        fcu.diags.get(err).unwrap().code,
        Some(diag_code::UNPROVEN_DIV_BY_ZERO)
    );

    // 5. Positive control A: `requires x != i64::MIN { x / -1i64 }` MUST PASS with NO_TRAP_OR_UNWIND!
    let ok_not_min = alloc_fn_decl(
        &fcu,
        "verified_div_not_min",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    publish_fn_sig(
        &fcu,
        ok_not_min,
        &[TermId::I64],
        TermId::I64,
        SafetyLevel::Verified,
        DeclAttrBits::empty(),
    );
    let mut b = new_builder(ok_not_min, BodySafety::Verified, BodyBoundary::Public);
    let px = b.push_param(tr(TermId::I64), OptSymId::NONE, false);
    let x_p = b.emit_local(px, tr(TermId::I64), SPAN);
    let min_l = b.emit_lit_i64(i64::MIN, tr(TermId::I64), SPAN);
    let ne_min = b.emit_int_binary(IntegerOp::NotEqual, x_p, min_l, tr(TermId::BOOL), SPAN);
    b.set_preconditions(&[ne_min]);
    let x1 = b.emit_local(px, tr(TermId::I64), SPAN);
    let neg1 = b.emit_lit_i64(-1, tr(TermId::I64), SPAN);
    let dv = b.emit_int_binary(IntegerOp::DivideTrunc, x1, neg1, tr(TermId::I64), SPAN);
    attach_body(&fcu, ok_not_min, b.finish(dv));
    let sid = verify_unit(&mut pt, VerifyKey::Decl(ok_not_min), &provider)
        .expect("signed `x / -1` with `requires x != i64::MIN` MUST pass");
    assert!(
        fcu.summaries
            .get(sid)
            .unwrap()
            .flags
            .contains(VerifyFlags::NO_TRAP_OR_UNWIND)
    );

    // 6. Positive control B: `requires y != 0 and y != -1 { x / y }` MUST PASS with NO_TRAP_OR_UNWIND!
    let ok_ne0_ne_neg1 = alloc_fn_decl(
        &fcu,
        "verified_div_ne0_and_ne_neg1",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    publish_fn_sig(
        &fcu,
        ok_ne0_ne_neg1,
        &[TermId::I64, TermId::I64],
        TermId::I64,
        SafetyLevel::Verified,
        DeclAttrBits::empty(),
    );
    let mut b = new_builder(ok_ne0_ne_neg1, BodySafety::Verified, BodyBoundary::Public);
    let px = b.push_param(tr(TermId::I64), OptSymId::NONE, false);
    let py = b.push_param(tr(TermId::I64), OptSymId::NONE, false);
    let y1 = b.emit_local(py, tr(TermId::I64), SPAN);
    let z0 = b.emit_lit_i64(0, tr(TermId::I64), SPAN);
    let ne0 = b.emit_int_binary(IntegerOp::NotEqual, y1, z0, tr(TermId::BOOL), SPAN);
    let y2 = b.emit_local(py, tr(TermId::I64), SPAN);
    let n1 = b.emit_lit_i64(-1, tr(TermId::I64), SPAN);
    let ne_n1 = b.emit_int_binary(IntegerOp::NotEqual, y2, n1, tr(TermId::BOOL), SPAN);
    b.set_preconditions(&[ne0, ne_n1]);
    let xu = b.emit_local(px, tr(TermId::I64), SPAN);
    let yu = b.emit_local(py, tr(TermId::I64), SPAN);
    let dv = b.emit_int_binary(IntegerOp::DivideTrunc, xu, yu, tr(TermId::I64), SPAN);
    attach_body(&fcu, ok_ne0_ne_neg1, b.finish(dv));
    let sid = verify_unit(&mut pt, VerifyKey::Decl(ok_ne0_ne_neg1), &provider)
        .expect("signed `x / y` with `requires y != 0, y != -1` MUST pass");
    assert!(
        fcu.summaries
            .get(sid)
            .unwrap()
            .flags
            .contains(VerifyFlags::NO_TRAP_OR_UNWIND)
    );

    // 7. Positive control C: unsigned `u64` division with only `y != 0` MUST PASS!
    let ok_u64 = alloc_fn_decl(
        &fcu,
        "verified_u64_div_nonzero",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    publish_fn_sig(
        &fcu,
        ok_u64,
        &[TermId::U64, TermId::U64],
        TermId::U64,
        SafetyLevel::Verified,
        DeclAttrBits::empty(),
    );
    let mut b = new_builder(ok_u64, BodySafety::Verified, BodyBoundary::Public);
    let px = b.push_param(tr(TermId::U64), OptSymId::NONE, false);
    let py = b.push_param(tr(TermId::U64), OptSymId::NONE, false);
    let y1 = b.emit_local(py, tr(TermId::U64), SPAN);
    let z0 = b.emit_lit_u64(0, tr(TermId::U64), SPAN);
    let ne0 = b.emit_int_binary(IntegerOp::NotEqual, y1, z0, tr(TermId::BOOL), SPAN);
    b.set_preconditions(&[ne0]);
    let xu = b.emit_local(px, tr(TermId::U64), SPAN);
    let yu = b.emit_local(py, tr(TermId::U64), SPAN);
    let dv = b.emit_int_binary(IntegerOp::DivideTrunc, xu, yu, tr(TermId::U64), SPAN);
    attach_body(&fcu, ok_u64, b.finish(dv));
    let sid = verify_unit(&mut pt, VerifyKey::Decl(ok_u64), &provider)
        .expect("unsigned `u64` div with `y != 0` MUST pass");
    assert!(
        fcu.summaries
            .get(sid)
            .unwrap()
            .flags
            .contains(VerifyFlags::NO_TRAP_OR_UNWIND)
    );

    // 8. Target pointer width: 32-bit Fcu uses 32-bit bounds for `isize`/`usize`.
    let mut cfg32 = FcuConfig::default();
    cfg32.target_pointer_bits = 32;
    let fcu32 = Fcu::with_config(cfg32);
    assert_eq!(
        primitive_int_domain(&fcu32, TermId::ISIZE),
        Some(fcu_verify::Interval::finite(
            i32::MIN as i128,
            i32::MAX as i128
        ))
    );
    assert_eq!(
        primitive_safe_arith_domain(&fcu32, TermId::USIZE),
        Some(fcu_verify::Interval::finite(0, u32::MAX as i128))
    );
}

// ============================================================================
// Issue 0061 — By-Value `x.dyn(Trait)` Escape, Linear Erasure, & Drop Ownership
// ============================================================================

#[test]
fn issue_0061_dyn_cast_by_value_return_and_contextual_return_rejected_e7306() {
    let fcu = Fcu::new(1);
    let provider = FcuVerifyProvider::new();
    let mut pt = fcu.per_thread(ThreadId::MAIN);

    let reader_trait = alloc_decl(
        &fcu,
        DeclKind::Trait,
        ModuleId(0),
        "Reader",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    let (_boxed_decl, boxed_ty) = alloc_nominal_struct(&fcu, "Boxed", &[("val", TermId::I64)]);
    let dyn_reader = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::TraitObject {
            interface: reader_trait,
            args: &[],
        },
    );

    // 1. Returning by-value `g.dyn(Reader)` MUST fail E7306 (`LOCAL_ADDRESS_ESCAPE`).
    let make_reader = alloc_fn_decl(
        &fcu,
        "make_reader",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    publish_fn_sig(
        &fcu,
        make_reader,
        &[],
        dyn_reader,
        SafetyLevel::Safe,
        DeclAttrBits::empty(),
    );
    let mut b = new_builder(make_reader, BodySafety::Safe, BodyBoundary::Public);
    let g_loc = b.push_local(LocalMeta::new(
        tr(boxed_ty),
        OptSymId::NONE,
        LocalFlags::empty(),
        0,
    ));
    let v10 = b.emit_lit_i64(10, tr(TermId::I64), SPAN);
    let mk_g = b.emit_record(_boxed_decl, &[v10], tr(boxed_ty), SPAN);
    let init_g = b.emit_let(g_loc, mk_g, tr(TermId::VOID), SPAN);
    let g_use = b.emit_local(g_loc, tr(boxed_ty), SPAN);
    let cast = b.emit_dyn_cast(
        g_use,
        reader_trait,
        ExtraSlice::EMPTY,
        tr(boxed_ty),
        false,
        &[],
        &[],
        tr(dyn_reader),
        SPAN,
    );
    let root = b.emit_block(&[init_g], cast, tr(dyn_reader), SPAN);
    attach_body(&fcu, make_reader, b.finish(root));

    let err = verify_unit(&mut pt, VerifyKey::Decl(make_reader), &provider)
        .expect_err("returning stack-backed by-value `g.dyn(Reader)` MUST fail E7306");
    assert_eq!(
        fcu.diags.get(err).unwrap().code,
        Some(diag_code::LOCAL_ADDRESS_ESCAPE)
    );

    // 2. Returning contextual `%c dyn Reader` wrapping by-value `g.dyn(Reader)` MUST also fail E7306.
    let ctx_rigid = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Rigid {
            decl: DeclId(77),
            sort: Sort::Type,
        },
    );
    let ctx_dyn_reader = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::ContextualClosure {
            signature: dyn_reader,
            context: ctx_rigid,
        },
    );
    assert!(
        default_needs_drop_type(&fcu, ctx_dyn_reader),
        "%c dyn Trait MUST require drop tracking"
    );

    let make_ctx_reader = alloc_fn_decl(
        &fcu,
        "make_ctx_reader",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    publish_fn_sig(
        &fcu,
        make_ctx_reader,
        &[],
        ctx_dyn_reader,
        SafetyLevel::Safe,
        DeclAttrBits::empty(),
    );
    let mut b = new_builder(make_ctx_reader, BodySafety::Safe, BodyBoundary::Public);
    let g_loc = b.push_local(LocalMeta::new(
        tr(boxed_ty),
        OptSymId::NONE,
        LocalFlags::empty(),
        0,
    ));
    let v10 = b.emit_lit_i64(10, tr(TermId::I64), SPAN);
    let mk_g = b.emit_record(_boxed_decl, &[v10], tr(boxed_ty), SPAN);
    let init_g = b.emit_let(g_loc, mk_g, tr(TermId::VOID), SPAN);
    let g_use = b.emit_local(g_loc, tr(boxed_ty), SPAN);
    let cast = b.emit_dyn_cast(
        g_use,
        reader_trait,
        ExtraSlice::EMPTY,
        tr(boxed_ty),
        false,
        &[],
        &[],
        tr(ctx_dyn_reader),
        SPAN,
    );
    let root = b.emit_block(&[init_g], cast, tr(ctx_dyn_reader), SPAN);
    attach_body(&fcu, make_ctx_reader, b.finish(root));

    let err = verify_unit(&mut pt, VerifyKey::Decl(make_ctx_reader), &provider)
        .expect_err("returning contextual `%c dyn Reader` from by-value DynCast MUST fail E7306");
    assert_eq!(
        fcu.diags.get(err).unwrap().code,
        Some(diag_code::LOCAL_ADDRESS_ESCAPE)
    );
}

#[test]
fn issue_0061_dyn_cast_by_value_loop_escape_rejected_e7306() {
    let fcu = Fcu::new(1);
    let provider = FcuVerifyProvider::new();
    let mut pt = fcu.per_thread(ThreadId::MAIN);

    let reader_trait = alloc_decl(
        &fcu,
        DeclKind::Trait,
        ModuleId(0),
        "Reader",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    let (boxed_decl, boxed_ty) = alloc_nominal_struct(&fcu, "Boxed", &[("val", TermId::I64)]);
    let dyn_reader = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::TraitObject {
            interface: reader_trait,
            args: &[],
        },
    );

    // Outer `var d1: dyn Reader = g1.dyn(Reader);`
    // loop {
    //     let tmp = Boxed { val: 100 };
    //     let d = tmp.dyn(Reader);
    //     d1 = d;   // <-- ESCAPES loop iteration stack slot! MUST fail E7306!
    //     break;
    // }
    let decl = alloc_fn_decl(
        &fcu,
        "dyn_loop_escape",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    publish_fn_sig(
        &fcu,
        decl,
        &[],
        TermId::I32,
        SafetyLevel::Safe,
        DeclAttrBits::empty(),
    );
    let mut b = new_builder(decl, BodySafety::Safe, BodyBoundary::Public);
    let g1_loc = b.push_local(LocalMeta::new(
        tr(boxed_ty),
        OptSymId::NONE,
        LocalFlags::empty(),
        0,
    ));
    let d1_loc = b.push_local(LocalMeta::new(
        tr(dyn_reader),
        OptSymId::NONE,
        LocalFlags::MUTABLE,
        0,
    ));
    let tmp_loc = b.push_local(LocalMeta::new(
        tr(boxed_ty),
        OptSymId::NONE,
        LocalFlags::empty(),
        1,
    ));
    let d_loc = b.push_local(LocalMeta::new(
        tr(dyn_reader),
        OptSymId::NONE,
        LocalFlags::empty(),
        1,
    ));
    let lbl = b.push_local(LocalMeta::new(
        tr(TermId::VOID),
        OptSymId::NONE,
        LocalFlags::LOOP_LABEL,
        0,
    ));

    let v10 = b.emit_lit_i64(10, tr(TermId::I64), SPAN);
    let mk_g1 = b.emit_record(boxed_decl, &[v10], tr(boxed_ty), SPAN);
    let init_g1 = b.emit_let(g1_loc, mk_g1, tr(TermId::VOID), SPAN);
    let g1_use = b.emit_local(g1_loc, tr(boxed_ty), SPAN);
    let cast1 = b.emit_dyn_cast(
        g1_use,
        reader_trait,
        ExtraSlice::EMPTY,
        tr(boxed_ty),
        false,
        &[],
        &[],
        tr(dyn_reader),
        SPAN,
    );
    let init_d1 = b.emit_let(d1_loc, cast1, tr(TermId::VOID), SPAN);

    let v100 = b.emit_lit_i64(100, tr(TermId::I64), SPAN);
    let mk_tmp = b.emit_record(boxed_decl, &[v100], tr(boxed_ty), SPAN);
    let init_tmp = b.emit_let(tmp_loc, mk_tmp, tr(TermId::VOID), SPAN);
    let tmp_use = b.emit_local(tmp_loc, tr(boxed_ty), SPAN);
    let cast_loop = b.emit_dyn_cast(
        tmp_use,
        reader_trait,
        ExtraSlice::EMPTY,
        tr(boxed_ty),
        false,
        &[],
        &[],
        tr(dyn_reader),
        SPAN,
    );
    let init_d = b.emit_let(d_loc, cast_loop, tr(TermId::VOID), SPAN);
    let d_use = b.emit_local(d_loc, tr(dyn_reader), SPAN);
    let assign_d1 = b.emit_assign(d1_loc, &[], d_use, tr(TermId::VOID), SPAN);
    let brk = b.emit_break(lbl, tr(TermId::NEVER), SPAN);
    let lblk = b.emit_block(&[init_tmp, init_d, assign_d1], brk, tr(TermId::NEVER), SPAN);
    let lp = b.emit_loop(lbl, lblk, tr(TermId::VOID), SPAN);
    let ret0 = b.emit_lit_i64(0, tr(TermId::I32), SPAN);
    let root = b.emit_block(&[init_g1, init_d1, lp], ret0, tr(TermId::I32), SPAN);
    attach_body(&fcu, decl, b.finish(root));

    let err = verify_unit(&mut pt, VerifyKey::Decl(decl), &provider).expect_err(
        "assigning loop-iteration by-value `dyn Trait` into outer `var` MUST fail E7306",
    );
    assert_eq!(
        fcu.diags.get(err).unwrap().code,
        Some(diag_code::LOCAL_ADDRESS_ESCAPE)
    );
}

#[test]
fn issue_0061_dyn_cast_env_arguments_local_escape_rejected_e7306() {
    let fcu = Fcu::new(1);
    let provider = FcuVerifyProvider::new();
    let mut pt = fcu.per_thread(ThreadId::MAIN);

    let reader_trait = alloc_decl(
        &fcu,
        DeclKind::Trait,
        ModuleId(0),
        "Reader",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    let (_boxed_decl, boxed_ty) = alloc_nominal_struct(&fcu, "Boxed", &[("val", TermId::I64)]);
    let ptr_boxed = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Pointer(boxed_ty));
    let ptr_i64 = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Pointer(TermId::I64));
    let dyn_reader = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::TraitObject {
            interface: reader_trait,
            args: &[],
        },
    );

    // Borrowed `param_ptr.dyn(Reader)` with `env_arguments = [local_ctx.ref]` returned from fn
    // MUST walk `env_arguments` and reject escaping local address with E7306!
    let decl = alloc_fn_decl(
        &fcu,
        "dyn_cast_env_escape",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    publish_fn_sig(
        &fcu,
        decl,
        &[ptr_boxed],
        dyn_reader,
        SafetyLevel::Safe,
        DeclAttrBits::empty(),
    );
    let mut b = new_builder(decl, BodySafety::Safe, BodyBoundary::Public);
    let p_ptr = b.push_param(tr(ptr_boxed), OptSymId::NONE, false);
    let ctx_loc = b.push_local(LocalMeta::new(
        tr(TermId::I64),
        OptSymId::NONE,
        LocalFlags::empty(),
        0,
    ));
    let v99 = b.emit_lit_i64(99, tr(TermId::I64), SPAN);
    let init_ctx = b.emit_let(ctx_loc, v99, tr(TermId::VOID), SPAN);
    let ctx_use = b.emit_local(ctx_loc, tr(TermId::I64), SPAN);
    let ctx_ref = b.emit_address_of(ctx_use, tr(ptr_i64), SPAN);
    let p_use = b.emit_local(p_ptr, tr(ptr_boxed), SPAN);
    let cast = b.emit_dyn_cast(
        p_use,
        reader_trait,
        ExtraSlice::EMPTY,
        tr(boxed_ty),
        true,
        &[ctx_ref],
        &[tr(ptr_i64)],
        tr(dyn_reader),
        SPAN,
    );
    let root = b.emit_block(&[init_ctx], cast, tr(dyn_reader), SPAN);
    attach_body(&fcu, decl, b.finish(root));

    let err = verify_unit(&mut pt, VerifyKey::Decl(decl), &provider)
        .expect_err("DynCast capturing local pointer via env_arguments MUST fail E7306 on return");
    assert_eq!(
        fcu.diags.get(err).unwrap().code,
        Some(diag_code::LOCAL_ADDRESS_ESCAPE)
    );
}

#[test]
fn issue_0061_dyn_cast_by_value_linear_rejected_e7409() {
    let mut fcu = Fcu::new(1);
    let provider = FcuVerifyProvider::new();

    let lin_trait = alloc_decl(
        &fcu,
        DeclKind::Trait,
        ModuleId(0),
        "Linear",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    fcu.protocols.linear_trait = Some(lin_trait);
    let mut pt = fcu.per_thread(ThreadId::MAIN);

    let ping_trait = alloc_decl(
        &fcu,
        DeclKind::Trait,
        ModuleId(0),
        "Ping",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    let (must_close_decl, must_close_ty) =
        alloc_nominal_struct(&fcu, "MustClose", &[("id", TermId::I32)]);
    let lin_impl = alloc_fn_decl(
        &fcu,
        "impl_linear_must_close",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    publish_test_impl(&fcu, lin_trait, must_close_decl, must_close_ty, lin_impl);
    let dyn_ping = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::TraitObject {
            interface: ping_trait,
            args: &[],
        },
    );

    // 1. By-value `m.dyn(Ping)` on `Linear` `MustClose` MUST fail E7409 (`LINEAR_NOT_CONSUMED`).
    let bad_fn = alloc_fn_decl(
        &fcu,
        "linear_by_val_dyn_cast",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    publish_fn_sig(
        &fcu,
        bad_fn,
        &[must_close_ty],
        TermId::I32,
        SafetyLevel::Safe,
        DeclAttrBits::empty(),
    );
    let mut b = new_builder(bad_fn, BodySafety::Safe, BodyBoundary::Public);
    let pm = b.push_param(tr(must_close_ty), OptSymId::NONE, false);
    let d_loc = b.push_local(LocalMeta::new(
        tr(dyn_ping),
        OptSymId::NONE,
        LocalFlags::empty(),
        0,
    ));
    let m_use = b.emit_local(pm, tr(must_close_ty), SPAN);
    let cast = b.emit_dyn_cast(
        m_use,
        ping_trait,
        ExtraSlice::EMPTY,
        tr(must_close_ty),
        false,
        &[],
        &[],
        tr(dyn_ping),
        SPAN,
    );
    let init_d = b.emit_let(d_loc, cast, tr(TermId::VOID), SPAN);
    let ret0 = b.emit_lit_i64(0, tr(TermId::I32), SPAN);
    let root = b.emit_block(&[init_d], ret0, tr(TermId::I32), SPAN);
    attach_body(&fcu, bad_fn, b.finish(root));

    let err = verify_unit(&mut pt, VerifyKey::Decl(bad_fn), &provider)
        .expect_err("by-value DynCast erasing `Linear` type MUST fail E7409");
    assert_eq!(
        fcu.diags.get(err).unwrap().code,
        Some(diag_code::LINEAR_NOT_CONSUMED)
    );

    // 2. Borrowed `m.ref.dyn(Ping)` followed by explicitly returning (consuming) `m` MUST PASS!
    let ptr_must_close = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Pointer(must_close_ty));
    let ok_fn = alloc_fn_decl(
        &fcu,
        "linear_by_ptr_dyn_cast_then_consume",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    publish_fn_sig(
        &fcu,
        ok_fn,
        &[must_close_ty],
        must_close_ty,
        SafetyLevel::Safe,
        DeclAttrBits::empty(),
    );
    let mut b = new_builder(ok_fn, BodySafety::Safe, BodyBoundary::Public);
    let pm = b.push_param(tr(must_close_ty), OptSymId::NONE, false);
    let d_loc = b.push_local(LocalMeta::new(
        tr(dyn_ping),
        OptSymId::NONE,
        LocalFlags::empty(),
        0,
    ));
    let m_ref_target = b.emit_local(pm, tr(must_close_ty), SPAN);
    let m_ref = b.emit_address_of(m_ref_target, tr(ptr_must_close), SPAN);
    let cast = b.emit_dyn_cast(
        m_ref,
        ping_trait,
        ExtraSlice::EMPTY,
        tr(must_close_ty),
        true,
        &[],
        &[],
        tr(dyn_ping),
        SPAN,
    );
    let init_d = b.emit_let(d_loc, cast, tr(TermId::VOID), SPAN);
    let m_ret = b.emit_local(pm, tr(must_close_ty), SPAN);
    let root = b.emit_block(&[init_d], m_ret, tr(must_close_ty), SPAN);
    attach_body(&fcu, ok_fn, b.finish(root));

    verify_unit(&mut pt, VerifyKey::Decl(ok_fn), &provider)
        .expect("borrowed `.ref.dyn(Ping)` on Linear followed by explicit consumption MUST pass");
}

#[test]
fn issue_0061_dyn_call_borrow_preserves_scope_exit_drop_for_trait_object() {
    let mut fcu = Fcu::new(1);
    let provider = FcuVerifyProvider::new();

    let drop_trait = alloc_decl(
        &fcu,
        DeclKind::Trait,
        ModuleId(0),
        "Drop",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    fcu.protocols.drop_trait = Some(drop_trait);
    let mut pt = fcu.per_thread(ThreadId::MAIN);

    let ping_trait = alloc_decl(
        &fcu,
        DeclKind::Trait,
        ModuleId(0),
        "Ping",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    let id_method = alloc_fn_decl(&fcu, "id", ContractBoundary::Public, DeclFlags::IS_PUBLIC);
    let dyn_ping = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::TraitObject {
            interface: ping_trait,
            args: &[],
        },
    );

    // `fn take_owned(p: dyn Ping) -> i32 { let _ = p.id(); p.id() }`
    // With `!by_value_receiver`, calling `p.id()` borrows `p` without moving it:
    //   1. Calling `p.id()` twice MUST succeed (no E7401 use-after-move!).
    //   2. `p` MUST receive a `ScopeExitDrop` cleanup site with `drop_ty == dyn_ping`
    //      so owned `x.dyn(Ping)` drops once at scope exit and borrowed `x.ref.dyn(Ping)` is a no-op.
    let take_owned = alloc_fn_decl(
        &fcu,
        "take_owned",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    publish_fn_sig(
        &fcu,
        take_owned,
        &[dyn_ping],
        TermId::I32,
        SafetyLevel::Safe,
        DeclAttrBits::empty(),
    );
    let mut b = new_builder(take_owned, BodySafety::Safe, BodyBoundary::Private);
    let pp = b.push_param(tr(dyn_ping), OptSymId::NONE, false);
    let p1 = b.emit_local(pp, tr(dyn_ping), SPAN);
    let call1 = b.emit_dyn_call(
        p1,
        ping_trait,
        ExtraSlice::EMPTY,
        id_method,
        false,
        &[],
        &[],
        tr(TermId::I32),
        SPAN,
    );
    let disc1 = b.emit_discard(call1, tr(TermId::VOID), SPAN);
    let p2 = b.emit_local(pp, tr(dyn_ping), SPAN);
    let call2 = b.emit_dyn_call(
        p2,
        ping_trait,
        ExtraSlice::EMPTY,
        id_method,
        false,
        &[],
        &[],
        tr(TermId::I32),
        SPAN,
    );
    let root = b.emit_block(&[disc1], call2, tr(TermId::I32), SPAN);
    attach_body(&fcu, take_owned, b.finish(root));

    let sid = verify_unit(&mut pt, VerifyKey::Decl(take_owned), &provider)
        .expect("calling `*self` method twice on `p: dyn Ping` MUST pass");
    let s = fcu.summaries.get(sid).unwrap();
    let plan = decode_cleanup_plan(fcu.summaries.extra_slice(s.cleanup_sites));
    assert!(
        plan.sites
            .iter()
            .any(|site| site.action == CleanupAction::ScopeExitDrop
                && site.local == pp
                && site.drop_ty == dyn_ping),
        "expected ScopeExitDrop for `p: dyn Ping`, got sites: {:?}",
        plan.sites
    );
    assert!(
        plan.drop_glue_roots.contains(&dyn_ping),
        "expected `dyn Ping` in drop_glue_roots, got: {:?}",
        plan.drop_glue_roots
    );

    // Non-escaping local `let d = t.dyn(Ping); d.id()` in the same block MUST PASS and schedule
    // `ScopeExitDrop` for `d` (NOT for moved `t`)!
    let (tracked_decl, tracked_ty) = alloc_nominal_struct(&fcu, "Tracked", &[("id", TermId::I32)]);
    let drop_impl = alloc_fn_decl(
        &fcu,
        "impl_drop_tracked",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    publish_test_impl(&fcu, drop_trait, tracked_decl, tracked_ty, drop_impl);

    let local_use = alloc_fn_decl(
        &fcu,
        "local_non_escaping_dyn_drop",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    publish_fn_sig(
        &fcu,
        local_use,
        &[],
        TermId::I32,
        SafetyLevel::Safe,
        DeclAttrBits::empty(),
    );
    let mut b = new_builder(local_use, BodySafety::Safe, BodyBoundary::Public);
    let t_loc = b.push_local(LocalMeta::new(
        tr(tracked_ty),
        OptSymId::NONE,
        LocalFlags::empty(),
        0,
    ));
    let d_loc = b.push_local(LocalMeta::new(
        tr(dyn_ping),
        OptSymId::NONE,
        LocalFlags::empty(),
        0,
    ));
    let v7 = b.emit_lit_i64(7, tr(TermId::I32), SPAN);
    let mk_t = b.emit_record(tracked_decl, &[v7], tr(tracked_ty), SPAN);
    let init_t = b.emit_let(t_loc, mk_t, tr(TermId::VOID), SPAN);
    let t_use = b.emit_local(t_loc, tr(tracked_ty), SPAN);
    let cast = b.emit_dyn_cast(
        t_use,
        ping_trait,
        ExtraSlice::EMPTY,
        tr(tracked_ty),
        false,
        &[],
        &[],
        tr(dyn_ping),
        SPAN,
    );
    let init_d = b.emit_let(d_loc, cast, tr(TermId::VOID), SPAN);
    let d_use = b.emit_local(d_loc, tr(dyn_ping), SPAN);
    let call = b.emit_dyn_call(
        d_use,
        ping_trait,
        ExtraSlice::EMPTY,
        id_method,
        false,
        &[],
        &[],
        tr(TermId::I32),
        SPAN,
    );
    let root = b.emit_block(&[init_t, init_d], call, tr(TermId::I32), SPAN);
    attach_body(&fcu, local_use, b.finish(root));

    let sid = verify_unit(&mut pt, VerifyKey::Decl(local_use), &provider)
        .expect("non-escaping local `t.dyn(Ping)` in same block MUST pass");
    let s = fcu.summaries.get(sid).unwrap();
    let plan = decode_cleanup_plan(fcu.summaries.extra_slice(s.cleanup_sites));
    assert!(
        plan.sites
            .iter()
            .any(|site| site.action == CleanupAction::ScopeExitDrop
                && site.local == d_loc
                && site.drop_ty == dyn_ping),
        "expected ScopeExitDrop on `d: dyn Ping`, got: {:?}",
        plan.sites
    );
    assert!(
        !plan.sites.iter().any(|site| site.local == t_loc),
        "moved `t: Tracked` MUST NOT also be dropped (zero double-drop!), got: {:?}",
        plan.sites
    );
}

// ============================================================================
// Issue 0068 — DirectPassing `break`/`continue` Linear Bypass & Early Exit Drop
// ============================================================================

#[test]
fn issue_0068_dp_break_and_continue_linear_bypass_rejected_e7409() {
    let mut fcu = Fcu::new(1);
    let provider = FcuVerifyProvider::new();

    let lin_trait = alloc_decl(
        &fcu,
        DeclKind::Trait,
        ModuleId(0),
        "Linear",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    fcu.protocols.linear_trait = Some(lin_trait);
    let mut pt = fcu.per_thread(ThreadId::MAIN);

    let (must_close_decl, must_close_ty) =
        alloc_nominal_struct(&fcu, "MustClose", &[("id", TermId::I32)]);
    let lin_impl = alloc_fn_decl(
        &fcu,
        "impl_linear_must_close_dp",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    publish_test_impl(&fcu, lin_trait, must_close_decl, must_close_ty, lin_impl);

    let eff_a = alloc_decl(
        &fcu,
        DeclKind::EffectOp,
        ModuleId(0),
        "eff_a",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC | DeclFlags::IS_DIRECT_PASSING,
    );
    publish_fn_sig(
        &fcu,
        eff_a,
        &[],
        must_close_ty,
        SafetyLevel::Safe,
        DeclAttrBits::empty(),
    );
    let eff_a_sig = fcu.decls.sigs.get(eff_a.0).unwrap().sig;
    let op_a = EffectOp {
        declaration: eff_a,
        arguments: ExtraSlice::EMPTY,
    };

    // Helper building:
    //   loop {
    //       do {
    //           if cond { <break|continue>; }
    //           let m = eff_a()#;
    //           let _ = consume(m);
    //       }# { eff_a() => MustClose { id: 7 } }
    //       break;
    //   }
    let consume_fn = alloc_fn_decl(
        &fcu,
        "consume_linear",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    publish_fn_sig(
        &fcu,
        consume_fn,
        &[must_close_ty],
        TermId::I32,
        SafetyLevel::Safe,
        DeclAttrBits::empty(),
    );
    {
        let mut cb = new_builder(consume_fn, BodySafety::Safe, BodyBoundary::Public);
        let pm = cb.push_param(tr(must_close_ty), OptSymId::NONE, false);
        let m_v = cb.emit_local(pm, tr(must_close_ty), SPAN);
        let pat = cb.pat_wild(SPAN);
        // Move `m` into return or local consumption: return `m`? Easier: just consume via field/return
        // Actually make `consume_fn` an opaque external/imported signature (no body -> Move param)!
        let _ = (m_v, pat);
    }

    let build_loop_jump = |fcu: &Fcu, name: &str, is_break: bool| -> DeclId {
        let decl = alloc_fn_decl(fcu, name, ContractBoundary::Public, DeclFlags::IS_PUBLIC);
        publish_fn_sig(
            fcu,
            decl,
            &[TermId::BOOL],
            TermId::I32,
            SafetyLevel::Safe,
            DeclAttrBits::empty(),
        );
        let mut b = new_builder(decl, BodySafety::Safe, BodyBoundary::Public);
        let p_cond = b.push_param(tr(TermId::BOOL), OptSymId::NONE, false);
        let lbl = b.push_local(LocalMeta::new(
            tr(TermId::VOID),
            OptSymId::NONE,
            LocalFlags::LOOP_LABEL,
            0,
        ));
        let cond_v = b.emit_local(p_cond, tr(TermId::BOOL), SPAN);
        let jump = if is_break {
            b.emit_break(lbl, tr(TermId::NEVER), SPAN)
        } else {
            b.emit_continue(lbl, tr(TermId::NEVER), SPAN)
        };
        let u0 = b.emit_unit(tr(TermId::UNIT), SPAN);
        let if_jump = b.emit_if(cond_v, jump, u0, tr(TermId::UNIT), SPAN);
        let req = b.emit_effect_request(
            op_a,
            EffectAbi::DirectPassing,
            0,
            tr(eff_a_sig),
            &[],
            tr(must_close_ty),
            SPAN,
        );
        let fn_ref = b.emit_function(
            consume_fn,
            tr(fcu.decls.sigs.get(consume_fn.0).unwrap().sig),
            SPAN,
        );
        let call_c = b.emit_call_simple(fn_ref, &[req], tr(TermId::I32), SPAN);
        let comp = b.emit_block(&[if_jump], call_c, tr(TermId::I32), SPAN);

        let v7 = b.emit_lit_i64(7, tr(TermId::I32), SPAN);
        let mk_m = b.emit_record(must_close_decl, &[v7], tr(must_close_ty), SPAN);
        let pat = b.pat_wild(SPAN);
        let arm = MatchArmRef {
            pattern: pat,
            guard: ExprId::NONE,
            body: mk_m,
        };
        let handler = EffectHandlerInput {
            operation: op_a,
            abi: EffectAbi::DirectPassing,
            is_inline: false,
            fallback: None,
            signature: tr(eff_a_sig),
            arms: &[arm],
        };
        let handle_e = b.emit_effect_handle(comp, &[handler], &[], tr(TermId::I32), SPAN);
        let disc_h = b.emit_discard(handle_e, tr(TermId::VOID), SPAN);
        let brk_end = b.emit_break(lbl, tr(TermId::NEVER), SPAN);
        let lblk = b.emit_block(&[disc_h], brk_end, tr(TermId::NEVER), SPAN);
        let lp = b.emit_loop(lbl, lblk, tr(TermId::VOID), SPAN);
        let ret42 = b.emit_lit_i64(42, tr(TermId::I32), SPAN);
        let root = b.emit_block(&[lp], ret42, tr(TermId::I32), SPAN);
        attach_body(fcu, decl, b.finish(root));
        decl
    };

    // 1. `break` exiting `do { ... }#` with unconsumed Linear `eff_a` MUST fail E7409.
    let brk_fn = build_loop_jump(&fcu, "dp_break_linear_bypass", true);
    let err = verify_unit(&mut pt, VerifyKey::Decl(brk_fn), &provider)
        .expect_err("break exiting DirectPassing Linear handler MUST fail E7409");
    assert_eq!(
        fcu.diags.get(err).unwrap().code,
        Some(diag_code::LINEAR_NOT_CONSUMED)
    );

    // 2. `continue` exiting `do { ... }#` with unconsumed Linear `eff_a` MUST fail E7409.
    let cont_fn = build_loop_jump(&fcu, "dp_continue_linear_bypass", false);
    let err = verify_unit(&mut pt, VerifyKey::Decl(cont_fn), &provider)
        .expect_err("continue exiting DirectPassing Linear handler MUST fail E7409");
    assert_eq!(
        fcu.diags.get(err).unwrap().code,
        Some(diag_code::LINEAR_NOT_CONSUMED)
    );

    // 3. Positive control: `break` inside a loop ENCLOSED BY `do { loop { break; }; consume(eff_a()#) }#`
    //    stays inside the handler scope and consumes `eff_a` after the loop -> MUST PASS!
    let ok_outer = alloc_fn_decl(
        &fcu,
        "dp_outer_handler_inner_loop_break_ok",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    publish_fn_sig(
        &fcu,
        ok_outer,
        &[],
        TermId::I32,
        SafetyLevel::Safe,
        DeclAttrBits::empty(),
    );
    let mut b = new_builder(ok_outer, BodySafety::Safe, BodyBoundary::Public);
    let lbl = b.push_local(LocalMeta::new(
        tr(TermId::VOID),
        OptSymId::NONE,
        LocalFlags::LOOP_LABEL,
        0,
    ));
    let brk = b.emit_break(lbl, tr(TermId::NEVER), SPAN);
    let lp = b.emit_loop(lbl, brk, tr(TermId::VOID), SPAN);
    let req = b.emit_effect_request(
        op_a,
        EffectAbi::DirectPassing,
        0,
        tr(eff_a_sig),
        &[],
        tr(must_close_ty),
        SPAN,
    );
    let fn_ref = b.emit_function(
        consume_fn,
        tr(fcu.decls.sigs.get(consume_fn.0).unwrap().sig),
        SPAN,
    );
    let call_c = b.emit_call_simple(fn_ref, &[req], tr(TermId::I32), SPAN);
    let comp = b.emit_block(&[lp], call_c, tr(TermId::I32), SPAN);
    let v7 = b.emit_lit_i64(7, tr(TermId::I32), SPAN);
    let mk_m = b.emit_record(must_close_decl, &[v7], tr(must_close_ty), SPAN);
    let pat = b.pat_wild(SPAN);
    let arm = MatchArmRef {
        pattern: pat,
        guard: ExprId::NONE,
        body: mk_m,
    };
    let handler = EffectHandlerInput {
        operation: op_a,
        abi: EffectAbi::DirectPassing,
        is_inline: false,
        fallback: None,
        signature: tr(eff_a_sig),
        arms: &[arm],
    };
    let root = b.emit_effect_handle(comp, &[handler], &[], tr(TermId::I32), SPAN);
    attach_body(&fcu, ok_outer, b.finish(root));

    verify_unit(&mut pt, VerifyKey::Decl(ok_outer), &provider).expect(
        "break inside loop enclosed by DirectPassing handler (consumed after loop) MUST pass",
    );

    // 4. Shadowed `Linear` `DirectPassing` slot on `return`: outer `eff_a` unconsumed while
    //    inner shadowed `eff_a` IS consumed, then `return 0` -> MUST fail E7409!
    let shadow_fn = alloc_fn_decl(
        &fcu,
        "dp_shadowed_linear_return_bypass",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    publish_fn_sig(
        &fcu,
        shadow_fn,
        &[],
        TermId::I32,
        SafetyLevel::Safe,
        DeclAttrBits::empty(),
    );
    let mut b = new_builder(shadow_fn, BodySafety::Safe, BodyBoundary::Public);
    let req_in = b.emit_effect_request(
        op_a,
        EffectAbi::DirectPassing,
        0,
        tr(eff_a_sig),
        &[],
        tr(must_close_ty),
        SPAN,
    );
    let fn_ref = b.emit_function(
        consume_fn,
        tr(fcu.decls.sigs.get(consume_fn.0).unwrap().sig),
        SPAN,
    );
    let call_in = b.emit_call_simple(fn_ref, &[req_in], tr(TermId::I32), SPAN);
    let ret_early = b.emit_return(call_in, tr(TermId::NEVER), SPAN);
    let v1 = b.emit_lit_i64(1, tr(TermId::I32), SPAN);
    let mk_in = b.emit_record(must_close_decl, &[v1], tr(must_close_ty), SPAN);
    let pat_in = b.pat_wild(SPAN);
    let arm_in = MatchArmRef {
        pattern: pat_in,
        guard: ExprId::NONE,
        body: mk_in,
    };
    let h_in = EffectHandlerInput {
        operation: op_a,
        abi: EffectAbi::DirectPassing,
        is_inline: false,
        fallback: None,
        signature: tr(eff_a_sig),
        arms: &[arm_in],
    };
    let inner_handle = b.emit_effect_handle(ret_early, &[h_in], &[], tr(TermId::I32), SPAN);
    let v2 = b.emit_lit_i64(2, tr(TermId::I32), SPAN);
    let mk_out = b.emit_record(must_close_decl, &[v2], tr(must_close_ty), SPAN);
    let pat_out = b.pat_wild(SPAN);
    let arm_out = MatchArmRef {
        pattern: pat_out,
        guard: ExprId::NONE,
        body: mk_out,
    };
    let h_out = EffectHandlerInput {
        operation: op_a,
        abi: EffectAbi::DirectPassing,
        is_inline: false,
        fallback: None,
        signature: tr(eff_a_sig),
        arms: &[arm_out],
    };
    let root = b.emit_effect_handle(inner_handle, &[h_out], &[], tr(TermId::I32), SPAN);
    attach_body(&fcu, shadow_fn, b.finish(root));

    let err = verify_unit(&mut pt, VerifyKey::Decl(shadow_fn), &provider)
        .expect_err("returning after consuming only inner shadowed Linear DP slot MUST fail E7409");
    assert_eq!(
        fcu.diags.get(err).unwrap().code,
        Some(diag_code::LINEAR_NOT_CONSUMED)
    );
}

#[test]
fn issue_0068_dp_multi_arm_diverging_and_early_return_drop_records_drop_roots() {
    let mut fcu = Fcu::new(1);
    let provider = FcuVerifyProvider::new();

    let lin_trait = alloc_decl(
        &fcu,
        DeclKind::Trait,
        ModuleId(0),
        "Linear",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    let drop_trait = alloc_decl(
        &fcu,
        DeclKind::Trait,
        ModuleId(0),
        "Drop",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    fcu.protocols.linear_trait = Some(lin_trait);
    fcu.protocols.drop_trait = Some(drop_trait);
    let mut pt = fcu.per_thread(ThreadId::MAIN);

    let (must_close_decl, must_close_ty) =
        alloc_nominal_struct(&fcu, "MustClose", &[("id", TermId::I32)]);
    let lin_impl = alloc_fn_decl(
        &fcu,
        "impl_lin_mc_marm",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    publish_test_impl(&fcu, lin_trait, must_close_decl, must_close_ty, lin_impl);

    let (tracked_decl, tracked_ty) = alloc_nominal_struct(&fcu, "Tracked", &[("id", TermId::I32)]);
    let drop_impl = alloc_fn_decl(
        &fcu,
        "impl_drop_tracked_marm",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    publish_test_impl(&fcu, drop_trait, tracked_decl, tracked_ty, drop_impl);

    let eff_lin = alloc_decl(
        &fcu,
        DeclKind::EffectOp,
        ModuleId(0),
        "eff_lin",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC | DeclFlags::IS_DIRECT_PASSING,
    );
    publish_fn_sig(
        &fcu,
        eff_lin,
        &[],
        must_close_ty,
        SafetyLevel::Safe,
        DeclAttrBits::empty(),
    );
    let eff_lin_sig = fcu.decls.sigs.get(eff_lin.0).unwrap().sig;

    let eff_drop = alloc_decl(
        &fcu,
        DeclKind::EffectOp,
        ModuleId(0),
        "eff_drop",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC | DeclFlags::IS_DIRECT_PASSING,
    );
    publish_fn_sig(
        &fcu,
        eff_drop,
        &[],
        tracked_ty,
        SafetyLevel::Safe,
        DeclAttrBits::empty(),
    );
    let eff_drop_sig = fcu.decls.sigs.get(eff_drop.0).unwrap().sig;

    let eff_b = alloc_decl(
        &fcu,
        DeclKind::EffectOp,
        ModuleId(0),
        "eff_b",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC | DeclFlags::IS_DIRECT_PASSING,
    );
    publish_fn_sig(
        &fcu,
        eff_b,
        &[],
        TermId::I32,
        SafetyLevel::Safe,
        DeclAttrBits::empty(),
    );
    let eff_b_sig = fcu.decls.sigs.get(eff_b.0).unwrap().sig;

    // 1. Multi-arm handler: arm 0 installs Linear `eff_lin`, arm 1 returns early -> MUST fail E7409!
    let bad_multi = alloc_fn_decl(
        &fcu,
        "dp_multi_arm_linear_then_return",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    publish_fn_sig(
        &fcu,
        bad_multi,
        &[],
        TermId::I32,
        SafetyLevel::Safe,
        DeclAttrBits::empty(),
    );
    let mut b = new_builder(bad_multi, BodySafety::Safe, BodyBoundary::Public);
    let comp_z = b.emit_lit_i64(0, tr(TermId::I32), SPAN);
    let v1 = b.emit_lit_i64(1, tr(TermId::I32), SPAN);
    let mk_mc = b.emit_record(must_close_decl, &[v1], tr(must_close_ty), SPAN);
    let p0 = b.pat_wild(SPAN);
    let arm0 = MatchArmRef {
        pattern: p0,
        guard: ExprId::NONE,
        body: mk_mc,
    };
    let h0 = EffectHandlerInput {
        operation: EffectOp {
            declaration: eff_lin,
            arguments: ExtraSlice::EMPTY,
        },
        abi: EffectAbi::DirectPassing,
        is_inline: false,
        fallback: None,
        signature: tr(eff_lin_sig),
        arms: &[arm0],
    };
    let v42 = b.emit_lit_i64(42, tr(TermId::I32), SPAN);
    let ret42 = b.emit_return(v42, tr(TermId::NEVER), SPAN);
    let p1 = b.pat_wild(SPAN);
    let arm1 = MatchArmRef {
        pattern: p1,
        guard: ExprId::NONE,
        body: ret42,
    };
    let h1 = EffectHandlerInput {
        operation: EffectOp {
            declaration: eff_b,
            arguments: ExtraSlice::EMPTY,
        },
        abi: EffectAbi::DirectPassing,
        is_inline: false,
        fallback: None,
        signature: tr(eff_b_sig),
        arms: &[arm1],
    };
    let root = b.emit_effect_handle(comp_z, &[h0, h1], &[], tr(TermId::I32), SPAN);
    attach_body(&fcu, bad_multi, b.finish(root));

    let err = verify_unit(&mut pt, VerifyKey::Decl(bad_multi), &provider)
        .expect_err("second DP arm returning early after installing Linear arm 0 MUST fail E7409");
    assert_eq!(
        fcu.diags.get(err).unwrap().code,
        Some(diag_code::LINEAR_NOT_CONSUMED)
    );

    // 2. Multi-arm handler: arm 0 installs Drop `eff_drop` (`Tracked`), arm 1 returns early ->
    //    MUST pass verification AND record `Tracked` in `drop_glue_roots`!
    let drop_multi = alloc_fn_decl(
        &fcu,
        "dp_multi_arm_drop_then_return",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    publish_fn_sig(
        &fcu,
        drop_multi,
        &[],
        TermId::I32,
        SafetyLevel::Safe,
        DeclAttrBits::empty(),
    );
    let mut b = new_builder(drop_multi, BodySafety::Safe, BodyBoundary::Public);
    let comp_z = b.emit_lit_i64(0, tr(TermId::I32), SPAN);
    let v1 = b.emit_lit_i64(1, tr(TermId::I32), SPAN);
    let mk_tr = b.emit_record(tracked_decl, &[v1], tr(tracked_ty), SPAN);
    let p0 = b.pat_wild(SPAN);
    let arm0 = MatchArmRef {
        pattern: p0,
        guard: ExprId::NONE,
        body: mk_tr,
    };
    let h0 = EffectHandlerInput {
        operation: EffectOp {
            declaration: eff_drop,
            arguments: ExtraSlice::EMPTY,
        },
        abi: EffectAbi::DirectPassing,
        is_inline: false,
        fallback: None,
        signature: tr(eff_drop_sig),
        arms: &[arm0],
    };
    let v42 = b.emit_lit_i64(42, tr(TermId::I32), SPAN);
    let ret42 = b.emit_return(v42, tr(TermId::NEVER), SPAN);
    let p1 = b.pat_wild(SPAN);
    let arm1 = MatchArmRef {
        pattern: p1,
        guard: ExprId::NONE,
        body: ret42,
    };
    let h1 = EffectHandlerInput {
        operation: EffectOp {
            declaration: eff_b,
            arguments: ExtraSlice::EMPTY,
        },
        abi: EffectAbi::DirectPassing,
        is_inline: false,
        fallback: None,
        signature: tr(eff_b_sig),
        arms: &[arm1],
    };
    let root = b.emit_effect_handle(comp_z, &[h0, h1], &[], tr(TermId::I32), SPAN);
    attach_body(&fcu, drop_multi, b.finish(root));

    let sid = verify_unit(&mut pt, VerifyKey::Decl(drop_multi), &provider)
        .expect("multi-arm Drop DP handler with diverging second arm MUST pass verification");
    let s = fcu.summaries.get(sid).unwrap();
    let plan = decode_cleanup_plan(fcu.summaries.extra_slice(s.cleanup_sites));
    assert!(
        plan.drop_glue_roots.contains(&tracked_ty),
        "expected Tracked in drop_glue_roots for diverging multi-arm Drop DP handler, got: {:?}",
        plan.drop_glue_roots
    );
}
