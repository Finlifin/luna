//! Soundness regression tests for Wave 15 `fcu_verify` fixes:
//! - Issue 0171: `finalize_param_contracts` MUST NOT certify LLVM `ptr noalias`
//!   (`PointerParamAttrs::NOALIAS`) on a regular pointer parameter when any other unseparated
//!   pointer- or view-bearing parameter exists — including `quote` runtime-dependent `env_params`
//!   (`quote .env_q: lift *i32`), struct/aggregate parameters carrying `*T` (`Holder { q: *i32 }`),
//!   dynamic calls, or effects — while preserving `NOALIAS` when `p` is the sole pointer/view
//!   parameter or proven `separated(p, q)`.

use std::sync::Arc;

use body_ir::{
    AnalUnitId, BodyIrBuilder, ContractBoundary as BodyBoundary, FunctionPhase, IntegerOp,
    LocalFlags, LocalMeta, SafetyLevel as BodySafety, SourceRange,
};
use fcu::decl_table::SignatureGuarantee;
use fcu::{
    AnalUnit, ContractBoundary, DeclAttrBits, DeclFlags, DeclId, DeclKind, DeclMeta, DeclSigData,
    ExtraSlice, Fcu, FileId, ModuleId, NominalHeaderData, NominalLayoutData, OptDeclId, OptSymId,
    OptTermId, PackageId, SafetyLevel, StableDefHash128, TermId, ThreadId, TypeRef, VerifyKey,
};
use fcu_verify::{FcuVerifyProvider, PointerParamAttrs, decode_param_contracts, verify_unit};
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

fn alloc_fn_decl(fcu: &Fcu, name: &str, boundary: ContractBoundary) -> DeclId {
    alloc_decl(fcu, DeclKind::Function, name, boundary, DeclFlags::empty())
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

fn param_attrs(fcu: &Fcu, sum_id: fcu::FnSummaryId, idx: usize) -> PointerParamAttrs {
    let sum = fcu.summaries.get(sum_id).expect("summary");
    let decoded = decode_param_contracts(fcu.summaries.extra_slice(sum.param_contracts));
    decoded
        .params
        .get(idx)
        .map_or(PointerParamAttrs::empty(), |p| p.ptr_attrs)
}

#[test]
fn issue_0171_no_false_noalias_with_quote_env_param_or_pointer_aggregate_and_separated_passes() {
    let fcu = Fcu::new(1);
    let provider = FcuVerifyProvider::new();

    let ptr_i32 = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Pointer(TermId::I32));
    let lift_ptr_i32 = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Lift(ptr_i32));
    let lift_i32 = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Lift(TermId::I32));

    // Sub-case A (`w45_5e`): `fn env_aliases_param(p: *i32) where quote .env_q: lift *i32`
    // MUST NOT certify `PointerParamAttrs::NOALIAS` on `p`!
    {
        let f_decl = alloc_fn_decl(&fcu, "env_aliases_param", ContractBoundary::Private);
        publish_fn_sig(&fcu, f_decl, &[ptr_i32], TermId::I32, &[]);
        let mut b = new_builder(f_decl, BodyBoundary::Private);
        let lp = b.push_param(tr(ptr_i32), OptSymId::NONE, false);
        let lenv = b.push_env_param(f_decl, 0, tr(lift_ptr_i32), OptSymId::NONE);
        let la = b.push_local(LocalMeta::new(
            tr(TermId::I32),
            OptSymId::NONE,
            LocalFlags::empty(),
            1,
        ));
        let pe1 = b.emit_local(lp, tr(ptr_i32), SPAN);
        let r1 = b.emit_read_ptr(pe1, tr(TermId::I32), SPAN);
        let let_a = b.emit_let(la, r1, tr(TermId::VOID), SPAN);

        let eq = b.emit_local(lenv, tr(ptr_i32), SPAN);
        let ae1 = b.emit_local(la, tr(TermId::I32), SPAN);
        let n32 = b.emit_lit_i64(32, tr(TermId::I32), SPAN);
        let sum32 = b.emit_int_binary(IntegerOp::Add, ae1, n32, tr(TermId::I32), SPAN);
        let wr = b.emit_write_ptr(eq, sum32, tr(TermId::VOID), SPAN);

        let pe2 = b.emit_local(lp, tr(ptr_i32), SPAN);
        let r2 = b.emit_read_ptr(pe2, tr(TermId::I32), SPAN);
        let ae2 = b.emit_local(la, tr(TermId::I32), SPAN);
        let total = b.emit_int_binary(IntegerOp::Add, ae2, r2, tr(TermId::I32), SPAN);
        let root = b.emit_block(&[let_a, wr], total, tr(TermId::I32), SPAN);
        publish_body(&fcu, f_decl, b.finish(root));

        let mut pt = fcu.per_thread(ThreadId::MAIN);
        let sid =
            verify_unit(&mut pt, VerifyKey::Decl(f_decl), &provider).expect("env_aliases_param");
        let attrs = param_attrs(&fcu, sid, 0);
        assert!(
            !attrs.contains(PointerParamAttrs::NOALIAS),
            "regular pointer param alongside `quote .env_q: lift *i32` MUST NOT certify NOALIAS, got {attrs:?}"
        );
    }

    // Sub-case B: `fn holder_aliases_param(p: *i32, h: Holder { q: *i32 }) -> i32`
    // MUST NOT certify `PointerParamAttrs::NOALIAS` on `p`!
    {
        let holder_d = alloc_decl(
            &fcu,
            DeclKind::Struct,
            "Holder",
            ContractBoundary::Public,
            DeclFlags::empty(),
        );
        let sym_q = fcu.pool.intern_sym(ThreadId::MAIN, "q");
        let fields = fcu.pool.alloc_extra(ThreadId::MAIN, &[sym_q.0, ptr_i32.0]);
        fcu.decls.nominals.publish(
            holder_d.0,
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
            holder_d.0,
            NominalLayoutData {
                size_bytes: 8,
                align_bytes: 8,
                field_offsets: ExtraSlice::EMPTY,
                bit_packed_valid: false,
                is_formed_nullary: true,
            },
        );
        let holder_ty = fcu.pool.intern_term(
            ThreadId::MAIN,
            &TermKey::Nominal {
                decl: holder_d,
                args: &[],
            },
        );

        let f_decl = alloc_fn_decl(&fcu, "holder_aliases_param", ContractBoundary::Private);
        publish_fn_sig(&fcu, f_decl, &[ptr_i32, holder_ty], TermId::I32, &[]);
        let mut b = new_builder(f_decl, BodyBoundary::Private);
        let lp = b.push_param(tr(ptr_i32), OptSymId::NONE, false);
        let lh = b.push_param(tr(holder_ty), OptSymId::NONE, false);
        let pe1 = b.emit_local(lp, tr(ptr_i32), SPAN);
        let a = b.emit_read_ptr(pe1, tr(TermId::I32), SPAN);
        let he = b.emit_local(lh, tr(holder_ty), SPAN);
        let hq = b.emit_field(he, OptDeclId::some(holder_d), 0, tr(ptr_i32), SPAN);
        let n42 = b.emit_lit_i64(42, tr(TermId::I32), SPAN);
        let wr = b.emit_write_ptr(hq, n42, tr(TermId::VOID), SPAN);
        let pe2 = b.emit_local(lp, tr(ptr_i32), SPAN);
        let r2 = b.emit_read_ptr(pe2, tr(TermId::I32), SPAN);
        let sum = b.emit_int_binary(IntegerOp::Add, a, r2, tr(TermId::I32), SPAN);
        let root = b.emit_block(&[wr], sum, tr(TermId::I32), SPAN);
        publish_body(&fcu, f_decl, b.finish(root));

        let mut pt = fcu.per_thread(ThreadId::MAIN);
        let sid =
            verify_unit(&mut pt, VerifyKey::Decl(f_decl), &provider).expect("holder_aliases_param");
        let attrs = param_attrs(&fcu, sid, 0);
        assert!(
            !attrs.contains(PointerParamAttrs::NOALIAS),
            "regular pointer param alongside pointer-carrying struct `Holder` MUST NOT certify NOALIAS, got {attrs:?}"
        );
    }

    // Sub-case C (Positive): single pointer param + scalar `quote .tag: lift i32` STILL certifies `NOALIAS`!
    {
        let f_decl = alloc_fn_decl(&fcu, "single_ptr_scalar_env", ContractBoundary::Private);
        publish_fn_sig(&fcu, f_decl, &[ptr_i32], TermId::I32, &[]);
        let mut b = new_builder(f_decl, BodyBoundary::Private);
        let lp = b.push_param(tr(ptr_i32), OptSymId::NONE, false);
        let lenv = b.push_env_param(f_decl, 0, tr(lift_i32), OptSymId::NONE);
        let pe = b.emit_local(lp, tr(ptr_i32), SPAN);
        let v = b.emit_read_ptr(pe, tr(TermId::I32), SPAN);
        let te = b.emit_local(lenv, tr(TermId::I32), SPAN);
        let sum = b.emit_int_binary(IntegerOp::Add, v, te, tr(TermId::I32), SPAN);
        publish_body(&fcu, f_decl, b.finish(sum));

        let mut pt = fcu.per_thread(ThreadId::MAIN);
        let sid = verify_unit(&mut pt, VerifyKey::Decl(f_decl), &provider)
            .expect("single_ptr_scalar_env");
        let attrs = param_attrs(&fcu, sid, 0);
        assert!(
            attrs.contains(PointerParamAttrs::NOALIAS),
            "sole pointer param with non-pointer scalar `quote .tag: lift i32` SHOULD still certify NOALIAS, got {attrs:?}"
        );
    }

    // Sub-case D (Positive): two pointer params explicitly proven `separated(0, 1)` STILL certify `NOALIAS`!
    {
        let f_decl = alloc_fn_decl(&fcu, "separated_two_ptrs", ContractBoundary::Public);
        publish_fn_sig(
            &fcu,
            f_decl,
            &[ptr_i32, ptr_i32],
            TermId::I32,
            &[SignatureGuarantee::Separated(0, 1)],
        );
        let mut b = new_builder(f_decl, BodyBoundary::Public);
        let lp = b.push_param(tr(ptr_i32), OptSymId::NONE, false);
        let lq = b.push_param(tr(ptr_i32), OptSymId::NONE, false);
        let pe = b.emit_local(lp, tr(ptr_i32), SPAN);
        let v = b.emit_read_ptr(pe, tr(TermId::I32), SPAN);
        let qe = b.emit_local(lq, tr(ptr_i32), SPAN);
        let wr = b.emit_write_ptr(qe, v, tr(TermId::VOID), SPAN);
        let pe2 = b.emit_local(lp, tr(ptr_i32), SPAN);
        let r2 = b.emit_read_ptr(pe2, tr(TermId::I32), SPAN);
        let root = b.emit_block(&[wr], r2, tr(TermId::I32), SPAN);
        publish_body(&fcu, f_decl, b.finish(root));

        let mut pt = fcu.per_thread(ThreadId::MAIN);
        let sid =
            verify_unit(&mut pt, VerifyKey::Decl(f_decl), &provider).expect("separated_two_ptrs");
        assert!(
            param_attrs(&fcu, sid, 0).contains(PointerParamAttrs::NOALIAS)
                && param_attrs(&fcu, sid, 1).contains(PointerParamAttrs::NOALIAS),
            "explicitly separated pointer params MUST retain NOALIAS"
        );
    }
}
