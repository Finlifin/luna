//! Soundness regression tests for Wave 17 `fcu_verify` fixes:
//! - Issue 0180: `ExprView::DynCall` MUST enforce the trait method's `requires separated(...)`
//!   contract (`E7307`) across BOTH `(arg_i, arg_j)` AND `(self, arg_j)` on `dyn Trait` and
//!   `%c dyn Trait`, for both default and bodyless trait methods:
//!   - Vector 1: `d.run(x.ref, x.ref)` (`p0` vs `p1` alias) -> E7307
//!   - Vector 2: `d.touch_self(a.v.ref)` (`self` vs `p0` alias on `a.ref.dyn(SepOp)`) -> E7307
//!   - Vector 3: bodyless trait method `requires separated(self, p0)` -> E7307 (and summary preserves `separated_pairs`)
//!   - Vector 4: `%c dyn SepOp` contextual trait object `d.touch_self(a.v.ref)` -> E7307
//!   - Vector 5: by-value `w.dyn(SepOp)` where `w` carries `x.ref` calling `d.touch_self(x.ref)` -> E7307
//!   - Vector 6: first-class `fn` pointer erasure of a `requires separated(...)` function -> E7307
//!   - Vector 7: trait `impl` adding `requires separated(...)` not declared by the trait method -> E7307
//!   - Positive controls: disjoint `d.run(x.ref, y.ref)`, disjoint `d.touch_self(y.ref)` on both
//!     `a.ref.dyn(SepOp)` and by-value `a.dyn(SepOp)`, and pure `DynCall` -> `MemoryEffect::ReadOnly`.

use std::sync::Arc;

use body_ir::{
    AnalUnitId, ArgumentPassing, BodyIrBuilder, CallArgument, ContractBoundary as BodyBoundary,
    FunctionPhase, LocalFlags, LocalMeta, SafetyLevel as BodySafety, SourceRange,
};
use fcu::decl_table::{ImplPhase, SignatureGuarantee};
use fcu::{
    AnalUnit, ContractBoundary, DeclAttrBits, DeclFlags, DeclId, DeclKind, DeclMeta, DeclSigData,
    ExtraSlice, Fcu, FileId, ImplHeaderData, MemoryEffect, ModuleId, NominalHeaderData,
    NominalLayoutData, OptDeclId, OptSymId, OptTermId, PackageId, SafetyLevel, StableDefHash128,
    TermId, ThreadId, TraitHeaderData, TypeRef, VerifyKey,
};
use fcu_verify::{
    FcuVerifyProvider, SeparatedPair, decode_param_contracts, diag_code, verify_unit,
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

fn alloc_fn_decl(fcu: &Fcu, name: &str, boundary: ContractBoundary) -> DeclId {
    alloc_decl(
        fcu,
        DeclKind::Function,
        name,
        boundary,
        DeclFlags::empty(),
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

fn alloc_struct1(fcu: &Fcu, name: &str, f0: (&str, TermId)) -> (DeclId, TermId) {
    let decl = alloc_decl(
        fcu,
        DeclKind::Struct,
        name,
        ContractBoundary::Public,
        DeclFlags::empty(),
        OptDeclId::NONE,
    );
    let s0 = fcu.pool.intern_sym(ThreadId::MAIN, f0.0);
    let fields = fcu.pool.alloc_extra(ThreadId::MAIN, &[s0.0, f0.1.0]);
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
            size_bytes: 8,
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

type MethodSpec = (
    &'static str,
    DeclFlags,
    Vec<TermId>,
    TermId,
    Vec<SignatureGuarantee<'static>>,
);

fn build_trait_with_methods(
    fcu: &Fcu,
    trait_name: &str,
    methods: &[MethodSpec],
) -> (DeclId, TermId, Vec<DeclId>) {
    let trait_decl = alloc_decl(
        fcu,
        DeclKind::Trait,
        trait_name,
        ContractBoundary::Public,
        DeclFlags::empty(),
        OptDeclId::NONE,
    );
    let mut member_ids = Vec::new();
    let mut raw_members = Vec::new();
    for (name, flags, param_tys, ret_ty, guarantees) in methods {
        let m_decl = alloc_decl(
            fcu,
            DeclKind::Function,
            name,
            ContractBoundary::TraitMethod,
            *flags,
            OptDeclId::some(trait_decl),
        );
        publish_fn_sig(fcu, m_decl, param_tys, *ret_ty, guarantees);
        member_ids.push(m_decl);
        raw_members.push(m_decl.0);
    }
    let members_slice = fcu.pool.alloc_extra(ThreadId::MAIN, &raw_members);
    fcu.decls.traits.publish(
        trait_decl.0,
        TraitHeaderData {
            self_param: TermId::ANY_TYPE,
            type_params: ExtraSlice::EMPTY,
            members: members_slice,
            member_phases: ExtraSlice::EMPTY,
            super_capabilities: ExtraSlice::EMPTY,
        },
    );
    let dyn_ty = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::TraitObject {
            interface: trait_decl,
            args: &[],
        },
    );
    (trait_decl, dyn_ty, member_ids)
}

#[test]
fn issue_0180_dyncall_enforces_separated_and_pure_effect() {
    let fcu = Fcu::new(1);
    let provider = FcuVerifyProvider::new();
    let ptr_i32 = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Pointer(TermId::I32));
    let (adder_decl, adder_ty) = alloc_struct1(&fcu, "Adder", ("v", TermId::I32));
    let ptr_adder = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Pointer(adder_ty));
    let (wrap_decl, wrap_ty) = alloc_struct1(&fcu, "Wrapper", ("p", ptr_i32));

    let (sep_trait, dyn_sep, members) = build_trait_with_methods(
        &fcu,
        "SepOp",
        &[
            (
                "run",
                DeclFlags::empty(),
                vec![ptr_adder, ptr_i32, ptr_i32],
                TermId::I32,
                vec![
                    SignatureGuarantee::Separated(0, 1),
                    SignatureGuarantee::Separated(0, 2),
                    SignatureGuarantee::Separated(1, 2),
                ],
            ),
            (
                "touch_self",
                DeclFlags::empty(),
                vec![ptr_adder, ptr_i32],
                TermId::I32,
                vec![SignatureGuarantee::Separated(0, 1)],
            ),
            (
                "read_pure",
                DeclFlags::IS_PURE,
                vec![ptr_adder],
                TermId::I32,
                vec![],
            ),
        ],
    );
    let run_member = members[0];
    let touch_self_member = members[1];
    let read_pure_member = members[2];

    let ctx_dyn_sep = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::ContextualClosure {
            signature: dyn_sep,
            context: TermId::UNIT,
        },
    );

    // Give `run` a trivial default body so both default-body and bodyless (`touch_self`) trait
    // methods are covered.
    {
        let mut b = new_builder(run_member, BodyBoundary::TraitMethod);
        let _p0 = b.push_param(tr(ptr_adder), OptSymId::NONE, false);
        let _p1 = b.push_param(tr(ptr_i32), OptSymId::NONE, false);
        let _p2 = b.push_param(tr(ptr_i32), OptSymId::NONE, false);
        let z = b.emit_lit_i64(0, tr(TermId::I32), SPAN);
        publish_body(&fcu, run_member, b.finish(z));
    }

    // Verify bodyless `touch_self` summary preserves `separated_pairs` (`driver.rs` fix!).
    let touch_sid = {
        let mut pt = fcu.per_thread(ThreadId::MAIN);
        verify_unit(&mut pt, VerifyKey::Decl(touch_self_member), &provider)
            .expect("bodyless trait method verification should succeed")
    };
    let touch_summary = fcu.summaries.get(touch_sid).expect("published summary");
    let touch_pc = decode_param_contracts(fcu.summaries.extra_slice(touch_summary.param_contracts));
    assert!(
        touch_pc.separated.contains(&SeparatedPair {
            param_a: 0,
            param_b: 1,
        }),
        "bodyless trait method summary MUST preserve `separated(0, 1)`, got: {:?}",
        touch_pc.separated
    );

    // ── Vector 1: `d.run(x.ref, x.ref)` -> E7307 (`p0` vs `p1` alias) ────────
    let v1_fn = alloc_fn_decl(&fcu, "v1_dyn_arg_alias", ContractBoundary::Private);
    publish_fn_sig(&fcu, v1_fn, &[], TermId::I32, &[]);
    {
        let mut b = new_builder(v1_fn, BodyBoundary::Private);
        let x_loc = b.push_local(LocalMeta::new(
            tr(TermId::I32),
            OptSymId::NONE,
            LocalFlags::MUTABLE,
            1,
        ));
        let a_loc = b.push_local(LocalMeta::new(
            tr(adder_ty),
            OptSymId::NONE,
            LocalFlags::MUTABLE,
            1,
        ));
        let d_loc = b.push_local(LocalMeta::new(
            tr(dyn_sep),
            OptSymId::NONE,
            LocalFlags::empty(),
            1,
        ));
        let x_init = b.emit_lit_i64(10, tr(TermId::I32), SPAN);
        let s1 = b.emit_let(x_loc, x_init, tr(TermId::VOID), SPAN);
        let v_init = b.emit_lit_i64(1, tr(TermId::I32), SPAN);
        let a_init = b.emit_record(adder_decl, &[v_init], tr(adder_ty), SPAN);
        let s2 = b.emit_let(a_loc, a_init, tr(TermId::VOID), SPAN);
        let a_l = b.emit_local(a_loc, tr(adder_ty), SPAN);
        let a_ref = b.emit_address_of(a_l, tr(ptr_adder), SPAN);
        let d_cast = b.emit_dyn_cast(
            a_ref,
            sep_trait,
            ExtraSlice::EMPTY,
            tr(adder_ty),
            true,
            &[],
            &[],
            tr(dyn_sep),
            SPAN,
        );
        let s3 = b.emit_let(d_loc, d_cast, tr(TermId::VOID), SPAN);
        let d_use = b.emit_local(d_loc, tr(dyn_sep), SPAN);
        let xl1 = b.emit_local(x_loc, tr(TermId::I32), SPAN);
        let xp1 = b.emit_address_of(xl1, tr(ptr_i32), SPAN);
        let xl2 = b.emit_local(x_loc, tr(TermId::I32), SPAN);
        let xp2 = b.emit_address_of(xl2, tr(ptr_i32), SPAN);
        let call = b.emit_dyn_call(
            d_use,
            sep_trait,
            ExtraSlice::EMPTY,
            run_member,
            false,
            &[
                CallArgument {
                    parameter: 1,
                    passing: ArgumentPassing::Value,
                    is_default: false,
                    value: xp1,
                },
                CallArgument {
                    parameter: 2,
                    passing: ArgumentPassing::Value,
                    is_default: false,
                    value: xp2,
                },
            ],
            &[],
            tr(TermId::I32),
            SPAN,
        );
        let blk = b.emit_block(&[s1, s2, s3], call, tr(TermId::I32), SPAN);
        publish_body(&fcu, v1_fn, b.finish(blk));
    }
    {
        let mut pt = fcu.per_thread(ThreadId::MAIN);
        let _ = verify_unit(&mut pt, VerifyKey::Decl(v1_fn), &provider);
    }
    assert!(
        diag_codes(&fcu, v1_fn).contains(&diag_code::SEPARATED_UNPROVEN),
        "Vector 1 (`d.run(x.ref, x.ref)`) MUST fail with E7307, got: {:?}",
        diag_codes(&fcu, v1_fn)
    );

    // ── Vector 2 & 3: `d.touch_self(a.v.ref)` on bodyless trait method -> E7307 ─
    let v2_fn = alloc_fn_decl(&fcu, "v2_dyn_self_alias", ContractBoundary::Private);
    publish_fn_sig(&fcu, v2_fn, &[], TermId::I32, &[]);
    {
        let mut b = new_builder(v2_fn, BodyBoundary::Private);
        let a_loc = b.push_local(LocalMeta::new(
            tr(adder_ty),
            OptSymId::NONE,
            LocalFlags::MUTABLE,
            1,
        ));
        let d_loc = b.push_local(LocalMeta::new(
            tr(dyn_sep),
            OptSymId::NONE,
            LocalFlags::empty(),
            1,
        ));
        let v_init = b.emit_lit_i64(10, tr(TermId::I32), SPAN);
        let a_init = b.emit_record(adder_decl, &[v_init], tr(adder_ty), SPAN);
        let s1 = b.emit_let(a_loc, a_init, tr(TermId::VOID), SPAN);
        let a_l = b.emit_local(a_loc, tr(adder_ty), SPAN);
        let a_ref = b.emit_address_of(a_l, tr(ptr_adder), SPAN);
        let d_cast = b.emit_dyn_cast(
            a_ref,
            sep_trait,
            ExtraSlice::EMPTY,
            tr(adder_ty),
            true,
            &[],
            &[],
            tr(dyn_sep),
            SPAN,
        );
        let s2 = b.emit_let(d_loc, d_cast, tr(TermId::VOID), SPAN);
        let d_use = b.emit_local(d_loc, tr(dyn_sep), SPAN);
        let a_l2 = b.emit_local(a_loc, tr(adder_ty), SPAN);
        let a_v = b.emit_field(a_l2, OptDeclId::some(adder_decl), 0, tr(TermId::I32), SPAN);
        let a_v_ref = b.emit_address_of(a_v, tr(ptr_i32), SPAN);
        let call = b.emit_dyn_call(
            d_use,
            sep_trait,
            ExtraSlice::EMPTY,
            touch_self_member,
            false,
            &[CallArgument {
                parameter: 1,
                passing: ArgumentPassing::Value,
                is_default: false,
                value: a_v_ref,
            }],
            &[],
            tr(TermId::I32),
            SPAN,
        );
        let blk = b.emit_block(&[s1, s2], call, tr(TermId::I32), SPAN);
        publish_body(&fcu, v2_fn, b.finish(blk));
    }
    {
        let mut pt = fcu.per_thread(ThreadId::MAIN);
        let _ = verify_unit(&mut pt, VerifyKey::Decl(v2_fn), &provider);
    }
    assert!(
        diag_codes(&fcu, v2_fn).contains(&diag_code::SEPARATED_UNPROVEN),
        "Vector 2 (`d.touch_self(a.v.ref)` on bodyless trait method) MUST fail with E7307, got: {:?}",
        diag_codes(&fcu, v2_fn)
    );

    // ── Vector 4: `%c dyn SepOp` contextual trait object `d.touch_self(a.v.ref)` -> E7307 ─
    let v4_fn = alloc_fn_decl(&fcu, "v4_ctx_dyn_self_alias", ContractBoundary::Private);
    publish_fn_sig(&fcu, v4_fn, &[], TermId::I32, &[]);
    {
        let mut b = new_builder(v4_fn, BodyBoundary::Private);
        let a_loc = b.push_local(LocalMeta::new(
            tr(adder_ty),
            OptSymId::NONE,
            LocalFlags::MUTABLE,
            1,
        ));
        let d_loc = b.push_local(LocalMeta::new(
            tr(ctx_dyn_sep),
            OptSymId::NONE,
            LocalFlags::empty(),
            1,
        ));
        let v_init = b.emit_lit_i64(10, tr(TermId::I32), SPAN);
        let a_init = b.emit_record(adder_decl, &[v_init], tr(adder_ty), SPAN);
        let s1 = b.emit_let(a_loc, a_init, tr(TermId::VOID), SPAN);
        let a_l = b.emit_local(a_loc, tr(adder_ty), SPAN);
        let a_ref = b.emit_address_of(a_l, tr(ptr_adder), SPAN);
        let d_cast = b.emit_dyn_cast(
            a_ref,
            sep_trait,
            ExtraSlice::EMPTY,
            tr(adder_ty),
            true,
            &[],
            &[],
            tr(ctx_dyn_sep),
            SPAN,
        );
        let s2 = b.emit_let(d_loc, d_cast, tr(TermId::VOID), SPAN);
        let d_use = b.emit_local(d_loc, tr(ctx_dyn_sep), SPAN);
        let a_l2 = b.emit_local(a_loc, tr(adder_ty), SPAN);
        let a_v = b.emit_field(a_l2, OptDeclId::some(adder_decl), 0, tr(TermId::I32), SPAN);
        let a_v_ref = b.emit_address_of(a_v, tr(ptr_i32), SPAN);
        let call = b.emit_dyn_call(
            d_use,
            sep_trait,
            ExtraSlice::EMPTY,
            touch_self_member,
            false,
            &[CallArgument {
                parameter: 1,
                passing: ArgumentPassing::Value,
                is_default: false,
                value: a_v_ref,
            }],
            &[],
            tr(TermId::I32),
            SPAN,
        );
        let blk = b.emit_block(&[s1, s2], call, tr(TermId::I32), SPAN);
        publish_body(&fcu, v4_fn, b.finish(blk));
    }
    {
        let mut pt = fcu.per_thread(ThreadId::MAIN);
        let _ = verify_unit(&mut pt, VerifyKey::Decl(v4_fn), &provider);
    }
    assert!(
        diag_codes(&fcu, v4_fn).contains(&diag_code::SEPARATED_UNPROVEN),
        "Vector 4 (`%c dyn SepOp` `d.touch_self(a.v.ref)`) MUST fail with E7307, got: {:?}",
        diag_codes(&fcu, v4_fn)
    );

    // ── Vector 5: by-value `w.dyn(SepOp)` carrying `x.ref` calling `d.touch_self(x.ref)` -> E7307 ─
    let v5_fn = alloc_fn_decl(
        &fcu,
        "v5_byval_dyn_carried_alias",
        ContractBoundary::Private,
    );
    publish_fn_sig(&fcu, v5_fn, &[], TermId::I32, &[]);
    {
        let mut b = new_builder(v5_fn, BodyBoundary::Private);
        let x_loc = b.push_local(LocalMeta::new(
            tr(TermId::I32),
            OptSymId::NONE,
            LocalFlags::MUTABLE,
            1,
        ));
        let w_loc = b.push_local(LocalMeta::new(
            tr(wrap_ty),
            OptSymId::NONE,
            LocalFlags::empty(),
            1,
        ));
        let d_loc = b.push_local(LocalMeta::new(
            tr(dyn_sep),
            OptSymId::NONE,
            LocalFlags::empty(),
            1,
        ));
        let x_init = b.emit_lit_i64(10, tr(TermId::I32), SPAN);
        let s1 = b.emit_let(x_loc, x_init, tr(TermId::VOID), SPAN);
        let x_l1 = b.emit_local(x_loc, tr(TermId::I32), SPAN);
        let x_r1 = b.emit_address_of(x_l1, tr(ptr_i32), SPAN);
        let w_init = b.emit_record(wrap_decl, &[x_r1], tr(wrap_ty), SPAN);
        let s2 = b.emit_let(w_loc, w_init, tr(TermId::VOID), SPAN);
        let w_l = b.emit_local(w_loc, tr(wrap_ty), SPAN);
        let d_cast = b.emit_dyn_cast(
            w_l,
            sep_trait,
            ExtraSlice::EMPTY,
            tr(wrap_ty),
            false,
            &[],
            &[],
            tr(dyn_sep),
            SPAN,
        );
        let s3 = b.emit_let(d_loc, d_cast, tr(TermId::VOID), SPAN);
        let d_use = b.emit_local(d_loc, tr(dyn_sep), SPAN);
        let x_l2 = b.emit_local(x_loc, tr(TermId::I32), SPAN);
        let x_r2 = b.emit_address_of(x_l2, tr(ptr_i32), SPAN);
        let call = b.emit_dyn_call(
            d_use,
            sep_trait,
            ExtraSlice::EMPTY,
            touch_self_member,
            false,
            &[CallArgument {
                parameter: 1,
                passing: ArgumentPassing::Value,
                is_default: false,
                value: x_r2,
            }],
            &[],
            tr(TermId::I32),
            SPAN,
        );
        let blk = b.emit_block(&[s1, s2, s3], call, tr(TermId::I32), SPAN);
        publish_body(&fcu, v5_fn, b.finish(blk));
    }
    {
        let mut pt = fcu.per_thread(ThreadId::MAIN);
        let _ = verify_unit(&mut pt, VerifyKey::Decl(v5_fn), &provider);
    }
    assert!(
        diag_codes(&fcu, v5_fn).contains(&diag_code::SEPARATED_UNPROVEN),
        "Vector 5 (by-value `w.dyn(SepOp)` carrying `x.ref`) MUST fail with E7307, got: {:?}",
        diag_codes(&fcu, v5_fn)
    );

    // ── Vector 6: first-class `fn` pointer erasure of `requires separated` function -> E7307 ─
    let sep_callee = alloc_fn_decl(&fcu, "sep_callee_fn", ContractBoundary::Public);
    let sep_callee_ty = publish_fn_sig(
        &fcu,
        sep_callee,
        &[ptr_i32, ptr_i32],
        TermId::I32,
        &[SignatureGuarantee::Separated(0, 1)],
    );
    let v6_fn = alloc_fn_decl(&fcu, "v6_fn_ptr_erasure", ContractBoundary::Private);
    publish_fn_sig(&fcu, v6_fn, &[], TermId::I32, &[]);
    {
        let mut b = new_builder(v6_fn, BodyBoundary::Private);
        let x_loc = b.push_local(LocalMeta::new(
            tr(TermId::I32),
            OptSymId::NONE,
            LocalFlags::MUTABLE,
            1,
        ));
        let f_loc = b.push_local(LocalMeta::new(
            tr(sep_callee_ty),
            OptSymId::NONE,
            LocalFlags::empty(),
            1,
        ));
        let x_init = b.emit_lit_i64(10, tr(TermId::I32), SPAN);
        let s1 = b.emit_let(x_loc, x_init, tr(TermId::VOID), SPAN);
        let fn_val = b.emit_function(sep_callee, tr(sep_callee_ty), SPAN);
        let s2 = b.emit_let(f_loc, fn_val, tr(TermId::VOID), SPAN);
        let f_use = b.emit_local(f_loc, tr(sep_callee_ty), SPAN);
        let xl1 = b.emit_local(x_loc, tr(TermId::I32), SPAN);
        let xp1 = b.emit_address_of(xl1, tr(ptr_i32), SPAN);
        let xl2 = b.emit_local(x_loc, tr(TermId::I32), SPAN);
        let xp2 = b.emit_address_of(xl2, tr(ptr_i32), SPAN);
        let call = b.emit_call_simple(f_use, &[xp1, xp2], tr(TermId::I32), SPAN);
        let blk = b.emit_block(&[s1, s2], call, tr(TermId::I32), SPAN);
        publish_body(&fcu, v6_fn, b.finish(blk));
    }
    {
        let mut pt = fcu.per_thread(ThreadId::MAIN);
        let _ = verify_unit(&mut pt, VerifyKey::Decl(v6_fn), &provider);
    }
    assert!(
        diag_codes(&fcu, v6_fn).contains(&diag_code::SEPARATED_UNPROVEN),
        "Vector 6 (erasing `requires separated` fn to `fn` pointer) MUST fail with E7307, got: {:?}",
        diag_codes(&fcu, v6_fn)
    );

    // ── Vector 7: trait `impl` strengthening `requires separated(self, p0)` not on trait -> E7307 ─
    let (sneaky_trait, _dyn_sneaky, _sneaky_members) = build_trait_with_methods(
        &fcu,
        "SneakyOp",
        &[(
            "op",
            DeclFlags::empty(),
            vec![ptr_adder, ptr_i32],
            TermId::I32,
            vec![], // Trait does NOT declare `separated(self, p0)`!
        )],
    );
    let impl_decl = alloc_decl(
        &fcu,
        DeclKind::Impl,
        "impl_SneakyOp_Adder",
        ContractBoundary::Public,
        DeclFlags::empty(),
        OptDeclId::NONE,
    );
    let impl_op = alloc_decl(
        &fcu,
        DeclKind::Function,
        "op",
        ContractBoundary::TraitMethod,
        DeclFlags::empty(),
        OptDeclId::some(impl_decl),
    );
    publish_fn_sig(
        &fcu,
        impl_op,
        &[ptr_adder, ptr_i32],
        TermId::I32,
        &[SignatureGuarantee::Separated(0, 1)], // Illegal strengthening!
    );
    let impl_methods = fcu.pool.alloc_extra(ThreadId::MAIN, &[impl_op.0]);
    fcu.decls.impls.publish(
        impl_decl.0,
        ImplHeaderData {
            trait_decl: sneaky_trait,
            subject: adder_ty,
            type_params: ExtraSlice::EMPTY,
            clauses: ExtraSlice::EMPTY,
            phase: ImplPhase::Runtime,
            named_impl: OptSymId::NONE,
            assoc_recipes: ExtraSlice::EMPTY,
            methods: impl_methods,
        },
    );
    {
        let mut b = new_builder(impl_op, BodyBoundary::TraitMethod);
        let _p0 = b.push_param(tr(ptr_adder), OptSymId::NONE, false);
        let _p1 = b.push_param(tr(ptr_i32), OptSymId::NONE, false);
        let z = b.emit_lit_i64(0, tr(TermId::I32), SPAN);
        publish_body(&fcu, impl_op, b.finish(z));
    }
    {
        let mut pt = fcu.per_thread(ThreadId::MAIN);
        let _ = verify_unit(&mut pt, VerifyKey::Decl(impl_op), &provider);
    }
    assert!(
        diag_codes(&fcu, impl_op).contains(&diag_code::SEPARATED_UNPROVEN),
        "Vector 7 (trait impl adding undeclared `requires separated`) MUST fail with E7307, got: {:?}",
        diag_codes(&fcu, impl_op)
    );

    // ── Positive 1: disjoint `d.run(x.ref, y.ref)` with distinct `a`, `x`, `y` -> PASS ─
    let pos1_fn = alloc_fn_decl(&fcu, "pos1_dyn_disjoint_run", ContractBoundary::Private);
    publish_fn_sig(&fcu, pos1_fn, &[], TermId::I32, &[]);
    {
        let mut b = new_builder(pos1_fn, BodyBoundary::Private);
        let x_loc = b.push_local(LocalMeta::new(
            tr(TermId::I32),
            OptSymId::NONE,
            LocalFlags::MUTABLE,
            1,
        ));
        let y_loc = b.push_local(LocalMeta::new(
            tr(TermId::I32),
            OptSymId::NONE,
            LocalFlags::MUTABLE,
            1,
        ));
        let a_loc = b.push_local(LocalMeta::new(
            tr(adder_ty),
            OptSymId::NONE,
            LocalFlags::MUTABLE,
            1,
        ));
        let d_loc = b.push_local(LocalMeta::new(
            tr(dyn_sep),
            OptSymId::NONE,
            LocalFlags::empty(),
            1,
        ));
        let x_init = b.emit_lit_i64(10, tr(TermId::I32), SPAN);
        let s1 = b.emit_let(x_loc, x_init, tr(TermId::VOID), SPAN);
        let y_init = b.emit_lit_i64(20, tr(TermId::I32), SPAN);
        let s2 = b.emit_let(y_loc, y_init, tr(TermId::VOID), SPAN);
        let v_init = b.emit_lit_i64(1, tr(TermId::I32), SPAN);
        let a_init = b.emit_record(adder_decl, &[v_init], tr(adder_ty), SPAN);
        let s3 = b.emit_let(a_loc, a_init, tr(TermId::VOID), SPAN);
        let a_l = b.emit_local(a_loc, tr(adder_ty), SPAN);
        let a_ref = b.emit_address_of(a_l, tr(ptr_adder), SPAN);
        let d_cast = b.emit_dyn_cast(
            a_ref,
            sep_trait,
            ExtraSlice::EMPTY,
            tr(adder_ty),
            true,
            &[],
            &[],
            tr(dyn_sep),
            SPAN,
        );
        let s4 = b.emit_let(d_loc, d_cast, tr(TermId::VOID), SPAN);
        let d_use = b.emit_local(d_loc, tr(dyn_sep), SPAN);
        let xl = b.emit_local(x_loc, tr(TermId::I32), SPAN);
        let xp = b.emit_address_of(xl, tr(ptr_i32), SPAN);
        let yl = b.emit_local(y_loc, tr(TermId::I32), SPAN);
        let yp = b.emit_address_of(yl, tr(ptr_i32), SPAN);
        let call = b.emit_dyn_call(
            d_use,
            sep_trait,
            ExtraSlice::EMPTY,
            run_member,
            false,
            &[
                CallArgument {
                    parameter: 1,
                    passing: ArgumentPassing::Value,
                    is_default: false,
                    value: xp,
                },
                CallArgument {
                    parameter: 2,
                    passing: ArgumentPassing::Value,
                    is_default: false,
                    value: yp,
                },
            ],
            &[],
            tr(TermId::I32),
            SPAN,
        );
        let blk = b.emit_block(&[s1, s2, s3, s4], call, tr(TermId::I32), SPAN);
        publish_body(&fcu, pos1_fn, b.finish(blk));
    }
    {
        let mut pt = fcu.per_thread(ThreadId::MAIN);
        verify_unit(&mut pt, VerifyKey::Decl(pos1_fn), &provider)
            .expect("Positive 1 (disjoint `d.run(x.ref, y.ref)`) MUST pass");
    }
    assert!(diag_codes(&fcu, pos1_fn).is_empty());

    // ── Positive 2: disjoint by-value `a.dyn(SepOp)` calling `d.touch_self(y.ref)` -> PASS ─
    let pos2_fn = alloc_fn_decl(&fcu, "pos2_byval_dyn_disjoint", ContractBoundary::Private);
    publish_fn_sig(&fcu, pos2_fn, &[], TermId::I32, &[]);
    {
        let mut b = new_builder(pos2_fn, BodyBoundary::Private);
        let a_loc = b.push_local(LocalMeta::new(
            tr(adder_ty),
            OptSymId::NONE,
            LocalFlags::empty(),
            1,
        ));
        let y_loc = b.push_local(LocalMeta::new(
            tr(TermId::I32),
            OptSymId::NONE,
            LocalFlags::MUTABLE,
            1,
        ));
        let d_loc = b.push_local(LocalMeta::new(
            tr(dyn_sep),
            OptSymId::NONE,
            LocalFlags::empty(),
            1,
        ));
        let v_init = b.emit_lit_i64(1, tr(TermId::I32), SPAN);
        let a_init = b.emit_record(adder_decl, &[v_init], tr(adder_ty), SPAN);
        let s1 = b.emit_let(a_loc, a_init, tr(TermId::VOID), SPAN);
        let y_init = b.emit_lit_i64(20, tr(TermId::I32), SPAN);
        let s2 = b.emit_let(y_loc, y_init, tr(TermId::VOID), SPAN);
        let a_l = b.emit_local(a_loc, tr(adder_ty), SPAN);
        let d_cast = b.emit_dyn_cast(
            a_l,
            sep_trait,
            ExtraSlice::EMPTY,
            tr(adder_ty),
            false,
            &[],
            &[],
            tr(dyn_sep),
            SPAN,
        );
        let s3 = b.emit_let(d_loc, d_cast, tr(TermId::VOID), SPAN);
        let d_use = b.emit_local(d_loc, tr(dyn_sep), SPAN);
        let yl = b.emit_local(y_loc, tr(TermId::I32), SPAN);
        let yp = b.emit_address_of(yl, tr(ptr_i32), SPAN);
        let call = b.emit_dyn_call(
            d_use,
            sep_trait,
            ExtraSlice::EMPTY,
            touch_self_member,
            false,
            &[CallArgument {
                parameter: 1,
                passing: ArgumentPassing::Value,
                is_default: false,
                value: yp,
            }],
            &[],
            tr(TermId::I32),
            SPAN,
        );
        let blk = b.emit_block(&[s1, s2, s3], call, tr(TermId::I32), SPAN);
        publish_body(&fcu, pos2_fn, b.finish(blk));
    }
    {
        let mut pt = fcu.per_thread(ThreadId::MAIN);
        verify_unit(&mut pt, VerifyKey::Decl(pos2_fn), &provider).expect(
            "Positive 2 (disjoint by-value `a.dyn(SepOp)` calling `touch_self(y.ref)`) MUST pass",
        );
    }
    assert!(diag_codes(&fcu, pos2_fn).is_empty());

    // ── Positive 3: pure `DynCall` certifies `MemoryEffect::ReadOnly` (not `ArgMemRead`) ─
    // Use `dp: *dyn SepOp` directly as receiver so `has_any_direct_ptr_param == true` and there
    // is no `DropGlue(dyn SepOp)`, proving `DynCall` itself emits `MemoryEffect::ReadOnly`
    // rather than `ArgMemRead`.
    let ptr_dyn_sep = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Pointer(dyn_sep));
    let pos3_fn = alloc_fn_decl(
        &fcu,
        "pos3_pure_dyncall_readonly",
        ContractBoundary::Private,
    );
    publish_fn_sig(&fcu, pos3_fn, &[ptr_dyn_sep], TermId::I32, &[]);
    {
        let mut b = new_builder(pos3_fn, BodyBoundary::Private);
        let dp_loc = b.push_param(tr(ptr_dyn_sep), OptSymId::NONE, false);
        let dp_use = b.emit_local(dp_loc, tr(ptr_dyn_sep), SPAN);
        let call = b.emit_dyn_call(
            dp_use,
            sep_trait,
            ExtraSlice::EMPTY,
            read_pure_member,
            false,
            &[],
            &[],
            tr(TermId::I32),
            SPAN,
        );
        publish_body(&fcu, pos3_fn, b.finish(call));
    }
    let pos3_sid = {
        let mut pt = fcu.per_thread(ThreadId::MAIN);
        verify_unit(&mut pt, VerifyKey::Decl(pos3_fn), &provider)
            .expect("Positive 3 (pure DynCall) MUST pass")
    };
    let pos3_summary = fcu.summaries.get(pos3_sid).expect("published summary");
    assert_eq!(
        MemoryEffect::from_u8(pos3_summary.memory_effect),
        Some(MemoryEffect::ReadOnly),
        "pure DynCall MUST record `MemoryEffect::ReadOnly`, not `ArgMemRead`"
    );
}
