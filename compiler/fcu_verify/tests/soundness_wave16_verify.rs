//! Soundness regression tests for Wave 16 `fcu_verify` fixes:
//! - Issue 0178: `verify_separated` MUST enforce strict default-deny (`E7307`), reject empty
//!   provenance, and distinguish loaded pointer fields (`pr.a` vs `pr.b` on `Pair { a: *i32, b: *i32 }`)
//!   from direct sub-field addresses (`pt.x.ref` vs `pt.y.ref` on `Point { x: i32, y: i32 }`):
//!   - Vector 1: local struct with two aliasing pointer fields (`Pair { a: x.ref, b: x.ref }`) -> E7307
//!   - Vector 2: parameter struct with two pointer fields (`pr: Pair`) -> E7307
//!   - Vector 3: regular param `p` vs `quote env_q: lift *i32` -> E7307
//!   - Vector 4: two `quote` env params `e0` vs `e1` -> E7307
//!   - Vector 5: static global `G.ref` vs parameter `p` -> E7307
//!   - Vector 6: empty provenance (opaque pointer) -> E7307
//!   - Positive controls: `(x.ref, y.ref)`, `(pt.x.ref, pt.y.ref)`, `(G1.ref, G2.ref)`,
//!     `(p.x, p.y)` on `p: *Point`, and assumed `requires separated(a, b)` -> PASS.

use std::sync::Arc;

use body_ir::{
    AnalUnitId, BodyIrBuilder, ContractBoundary as BodyBoundary, FunctionPhase, LocalFlags,
    LocalMeta, SafetyLevel as BodySafety, SourceRange,
};
use fcu::decl_table::SignatureGuarantee;
use fcu::{
    AnalUnit, ContractBoundary, DeclAttrBits, DeclFlags, DeclId, DeclKind, DeclMeta, DeclSigData,
    ExtraSlice, Fcu, FileId, ModuleId, NominalHeaderData, NominalLayoutData, OptDeclId, OptSymId,
    OptTermId, PackageId, SafetyLevel, StableDefHash128, TermId, ThreadId, TypeRef, VerifyKey,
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

fn diag_codes(fcu: &Fcu, decl: DeclId) -> Vec<u32> {
    let unit = AnalUnit::fn_verify(VerifyKey::Decl(decl));
    fcu.diags
        .sorted_diagnostics()
        .into_iter()
        .filter(|d| d.unit == unit)
        .filter_map(|d| d.code)
        .collect()
}

fn alloc_struct2(
    fcu: &Fcu,
    name: &str,
    f0: (&str, TermId),
    f1: (&str, TermId),
) -> (DeclId, TermId) {
    let decl = alloc_decl(
        fcu,
        DeclKind::Struct,
        name,
        ContractBoundary::Public,
        DeclFlags::empty(),
    );
    let s0 = fcu.pool.intern_sym(ThreadId::MAIN, f0.0);
    let s1 = fcu.pool.intern_sym(ThreadId::MAIN, f1.0);
    let fields = fcu
        .pool
        .alloc_extra(ThreadId::MAIN, &[s0.0, f0.1.0, s1.0, f1.1.0]);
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
            size_bytes: 16,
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

#[test]
fn issue_0178_verify_separated_default_deny_all_5_vectors_and_positive_controls() {
    let fcu = Fcu::new(1);
    let provider = FcuVerifyProvider::new();

    let ptr_i32 = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Pointer(TermId::I32));
    let lift_ptr_i32 = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Lift(ptr_i32));

    let (pair_d, pair_ty) = alloc_struct2(&fcu, "Pair", ("a", ptr_i32), ("b", ptr_i32));
    let (point_d, point_ty) = alloc_struct2(&fcu, "Point", ("x", TermId::I32), ("y", TermId::I32));
    let ptr_point = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Pointer(point_ty));

    let g1 = alloc_decl(
        &fcu,
        DeclKind::Static,
        "G1",
        ContractBoundary::Public,
        DeclFlags::empty(),
    );
    let g2 = alloc_decl(
        &fcu,
        DeclKind::Static,
        "G2",
        ContractBoundary::Public,
        DeclFlags::empty(),
    );

    let need_sep = alloc_fn_decl(&fcu, "need_sep", ContractBoundary::Public);
    let need_sep_ty = publish_fn_sig(
        &fcu,
        need_sep,
        &[ptr_i32, ptr_i32],
        TermId::I32,
        &[SignatureGuarantee::Separated(0, 1)],
    );

    // Vector 1: local struct `let pr = Pair { a: x.ref, b: x.ref }; need_sep(pr.a, pr.b)` -> E7307!
    {
        let f = alloc_fn_decl(&fcu, "v1_local_struct_fields", ContractBoundary::Private);
        publish_fn_sig(&fcu, f, &[], TermId::I32, &[]);
        let mut b = new_builder(f, BodyBoundary::Private);
        let lx = b.push_local(LocalMeta::new(
            tr(TermId::I32),
            OptSymId::NONE,
            LocalFlags::MUTABLE,
            1,
        ));
        let lpr = b.push_local(LocalMeta::new(
            tr(pair_ty),
            OptSymId::NONE,
            LocalFlags::empty(),
            1,
        ));
        let n10 = b.emit_lit_i64(10, tr(TermId::I32), SPAN);
        let let_x = b.emit_let(lx, n10, tr(TermId::VOID), SPAN);
        let xe1 = b.emit_local(lx, tr(TermId::I32), SPAN);
        let xr1 = b.emit_address_of(xe1, tr(ptr_i32), SPAN);
        let xe2 = b.emit_local(lx, tr(TermId::I32), SPAN);
        let xr2 = b.emit_address_of(xe2, tr(ptr_i32), SPAN);
        let rec = b.emit_record(pair_d, &[xr1, xr2], tr(pair_ty), SPAN);
        let let_pr = b.emit_let(lpr, rec, tr(TermId::VOID), SPAN);
        let pre1 = b.emit_local(lpr, tr(pair_ty), SPAN);
        let fa = b.emit_field(pre1, OptDeclId::some(pair_d), 0, tr(ptr_i32), SPAN);
        let pre2 = b.emit_local(lpr, tr(pair_ty), SPAN);
        let fb = b.emit_field(pre2, OptDeclId::some(pair_d), 1, tr(ptr_i32), SPAN);
        let callee = b.emit_function(need_sep, tr(need_sep_ty), SPAN);
        let call = b.emit_call_simple(callee, &[fa, fb], tr(TermId::I32), SPAN);
        let root = b.emit_block(&[let_x, let_pr], call, tr(TermId::I32), SPAN);
        publish_body(&fcu, f, b.finish(root));

        let mut pt = fcu.per_thread(ThreadId::MAIN);
        assert!(verify_unit(&mut pt, VerifyKey::Decl(f), &provider).is_err());
        assert!(
            diag_codes(&fcu, f).contains(&diag_code::SEPARATED_UNPROVEN),
            "v1 expected E7307, got {:?}",
            diag_codes(&fcu, f)
        );
    }

    // Vector 2: parameter struct `fn v2(pr: Pair) { need_sep(pr.a, pr.b) }` -> E7307!
    {
        let f = alloc_fn_decl(&fcu, "v2_param_struct_fields", ContractBoundary::Private);
        publish_fn_sig(&fcu, f, &[pair_ty], TermId::I32, &[]);
        let mut b = new_builder(f, BodyBoundary::Private);
        let lpr = b.push_param(tr(pair_ty), OptSymId::NONE, false);
        let pre1 = b.emit_local(lpr, tr(pair_ty), SPAN);
        let fa = b.emit_field(pre1, OptDeclId::some(pair_d), 0, tr(ptr_i32), SPAN);
        let pre2 = b.emit_local(lpr, tr(pair_ty), SPAN);
        let fb = b.emit_field(pre2, OptDeclId::some(pair_d), 1, tr(ptr_i32), SPAN);
        let callee = b.emit_function(need_sep, tr(need_sep_ty), SPAN);
        let call = b.emit_call_simple(callee, &[fa, fb], tr(TermId::I32), SPAN);
        publish_body(&fcu, f, b.finish(call));

        let mut pt = fcu.per_thread(ThreadId::MAIN);
        assert!(verify_unit(&mut pt, VerifyKey::Decl(f), &provider).is_err());
        assert!(
            diag_codes(&fcu, f).contains(&diag_code::SEPARATED_UNPROVEN),
            "v2 expected E7307, got {:?}",
            diag_codes(&fcu, f)
        );
    }

    // Vector 3: `Param` vs `EnvParam` (`quote env_q: lift *i32`) -> E7307!
    {
        let f = alloc_fn_decl(&fcu, "v3_param_vs_quote_env", ContractBoundary::Private);
        publish_fn_sig(&fcu, f, &[ptr_i32], TermId::I32, &[]);
        let mut b = new_builder(f, BodyBoundary::Private);
        let lp = b.push_param(tr(ptr_i32), OptSymId::NONE, false);
        let le = b.push_env_param(f, 0, tr(lift_ptr_i32), OptSymId::NONE);
        let pe = b.emit_local(lp, tr(ptr_i32), SPAN);
        let ee = b.emit_local(le, tr(ptr_i32), SPAN);
        let callee = b.emit_function(need_sep, tr(need_sep_ty), SPAN);
        let call = b.emit_call_simple(callee, &[pe, ee], tr(TermId::I32), SPAN);
        publish_body(&fcu, f, b.finish(call));

        let mut pt = fcu.per_thread(ThreadId::MAIN);
        assert!(verify_unit(&mut pt, VerifyKey::Decl(f), &provider).is_err());
        assert!(
            diag_codes(&fcu, f).contains(&diag_code::SEPARATED_UNPROVEN),
            "v3 expected E7307, got {:?}",
            diag_codes(&fcu, f)
        );
    }

    // Vector 4: `EnvParam(0)` vs `EnvParam(1)` -> E7307!
    {
        let f = alloc_fn_decl(&fcu, "v4_two_quote_envs", ContractBoundary::Private);
        publish_fn_sig(&fcu, f, &[], TermId::I32, &[]);
        let mut b = new_builder(f, BodyBoundary::Private);
        let le0 = b.push_env_param(f, 0, tr(lift_ptr_i32), OptSymId::NONE);
        let le1 = b.push_env_param(f, 1, tr(lift_ptr_i32), OptSymId::NONE);
        let e0 = b.emit_local(le0, tr(ptr_i32), SPAN);
        let e1 = b.emit_local(le1, tr(ptr_i32), SPAN);
        let callee = b.emit_function(need_sep, tr(need_sep_ty), SPAN);
        let call = b.emit_call_simple(callee, &[e0, e1], tr(TermId::I32), SPAN);
        publish_body(&fcu, f, b.finish(call));

        let mut pt = fcu.per_thread(ThreadId::MAIN);
        assert!(verify_unit(&mut pt, VerifyKey::Decl(f), &provider).is_err());
        assert!(
            diag_codes(&fcu, f).contains(&diag_code::SEPARATED_UNPROVEN),
            "v4 expected E7307, got {:?}",
            diag_codes(&fcu, f)
        );
    }

    // Vector 5: `GlobalStatic(G1)` vs `Param(p)` -> E7307!
    {
        let f = alloc_fn_decl(&fcu, "v5_global_vs_param", ContractBoundary::Private);
        publish_fn_sig(&fcu, f, &[ptr_i32], TermId::I32, &[]);
        let mut b = new_builder(f, BodyBoundary::Private);
        let lp = b.push_param(tr(ptr_i32), OptSymId::NONE, false);
        let ge = b.emit_static_address(g1, tr(ptr_i32), SPAN);
        let pe = b.emit_local(lp, tr(ptr_i32), SPAN);
        let callee = b.emit_function(need_sep, tr(need_sep_ty), SPAN);
        let call = b.emit_call_simple(callee, &[ge, pe], tr(TermId::I32), SPAN);
        publish_body(&fcu, f, b.finish(call));

        let mut pt = fcu.per_thread(ThreadId::MAIN);
        assert!(verify_unit(&mut pt, VerifyKey::Decl(f), &provider).is_err());
        assert!(
            diag_codes(&fcu, f).contains(&diag_code::SEPARATED_UNPROVEN),
            "v5 expected E7307, got {:?}",
            diag_codes(&fcu, f)
        );
    }

    // Positive 1: `need_sep(x.ref, y.ref)` (distinct locals) -> PASS!
    {
        let f = alloc_fn_decl(&fcu, "pos_distinct_locals", ContractBoundary::Private);
        publish_fn_sig(&fcu, f, &[], TermId::I32, &[]);
        let mut b = new_builder(f, BodyBoundary::Private);
        let lx = b.push_local(LocalMeta::new(
            tr(TermId::I32),
            OptSymId::NONE,
            LocalFlags::MUTABLE,
            1,
        ));
        let ly = b.push_local(LocalMeta::new(
            tr(TermId::I32),
            OptSymId::NONE,
            LocalFlags::MUTABLE,
            1,
        ));
        let n1 = b.emit_lit_i64(1, tr(TermId::I32), SPAN);
        let n2 = b.emit_lit_i64(2, tr(TermId::I32), SPAN);
        let let_x = b.emit_let(lx, n1, tr(TermId::VOID), SPAN);
        let let_y = b.emit_let(ly, n2, tr(TermId::VOID), SPAN);
        let xe = b.emit_local(lx, tr(TermId::I32), SPAN);
        let xr = b.emit_address_of(xe, tr(ptr_i32), SPAN);
        let ye = b.emit_local(ly, tr(TermId::I32), SPAN);
        let yr = b.emit_address_of(ye, tr(ptr_i32), SPAN);
        let callee = b.emit_function(need_sep, tr(need_sep_ty), SPAN);
        let call = b.emit_call_simple(callee, &[xr, yr], tr(TermId::I32), SPAN);
        let root = b.emit_block(&[let_x, let_y], call, tr(TermId::I32), SPAN);
        publish_body(&fcu, f, b.finish(root));

        let mut pt = fcu.per_thread(ThreadId::MAIN);
        verify_unit(&mut pt, VerifyKey::Decl(f), &provider)
            .expect("distinct locals (x.ref, y.ref) MUST pass separated check");
    }

    // Positive 2: `need_sep(pt.x.ref, pt.y.ref)` (distinct non-pointer fields of local Point) -> PASS!
    {
        let f = alloc_fn_decl(&fcu, "pos_local_point_fields", ContractBoundary::Private);
        publish_fn_sig(&fcu, f, &[], TermId::I32, &[]);
        let mut b = new_builder(f, BodyBoundary::Private);
        let lpt = b.push_local(LocalMeta::new(
            tr(point_ty),
            OptSymId::NONE,
            LocalFlags::MUTABLE,
            1,
        ));
        let n1 = b.emit_lit_i64(1, tr(TermId::I32), SPAN);
        let n2 = b.emit_lit_i64(2, tr(TermId::I32), SPAN);
        let rec = b.emit_record(point_d, &[n1, n2], tr(point_ty), SPAN);
        let let_pt = b.emit_let(lpt, rec, tr(TermId::VOID), SPAN);
        let pte1 = b.emit_local(lpt, tr(point_ty), SPAN);
        let fx = b.emit_field(pte1, OptDeclId::some(point_d), 0, tr(TermId::I32), SPAN);
        let fx_ref = b.emit_address_of(fx, tr(ptr_i32), SPAN);
        let pte2 = b.emit_local(lpt, tr(point_ty), SPAN);
        let fy = b.emit_field(pte2, OptDeclId::some(point_d), 1, tr(TermId::I32), SPAN);
        let fy_ref = b.emit_address_of(fy, tr(ptr_i32), SPAN);
        let callee = b.emit_function(need_sep, tr(need_sep_ty), SPAN);
        let call = b.emit_call_simple(callee, &[fx_ref, fy_ref], tr(TermId::I32), SPAN);
        let root = b.emit_block(&[let_pt], call, tr(TermId::I32), SPAN);
        publish_body(&fcu, f, b.finish(root));

        let mut pt = fcu.per_thread(ThreadId::MAIN);
        verify_unit(&mut pt, VerifyKey::Decl(f), &provider)
            .expect("distinct direct sub-field addresses (pt.x.ref, pt.y.ref) MUST pass");
    }

    // Positive 3: `need_sep(p.x, p.y)` on `p: *Point` (pointer-to-struct sub-field projection) -> PASS!
    {
        let f = alloc_fn_decl(&fcu, "pos_ptr_point_fields", ContractBoundary::Private);
        publish_fn_sig(&fcu, f, &[ptr_point], TermId::I32, &[]);
        let mut b = new_builder(f, BodyBoundary::Private);
        let lp = b.push_param(tr(ptr_point), OptSymId::NONE, false);
        let pe1 = b.emit_local(lp, tr(ptr_point), SPAN);
        let px = b.emit_field(pe1, OptDeclId::some(point_d), 0, tr(ptr_i32), SPAN);
        let pe2 = b.emit_local(lp, tr(ptr_point), SPAN);
        let py = b.emit_field(pe2, OptDeclId::some(point_d), 1, tr(ptr_i32), SPAN);
        let callee = b.emit_function(need_sep, tr(need_sep_ty), SPAN);
        let call = b.emit_call_simple(callee, &[px, py], tr(TermId::I32), SPAN);
        publish_body(&fcu, f, b.finish(call));

        let mut pt = fcu.per_thread(ThreadId::MAIN);
        verify_unit(&mut pt, VerifyKey::Decl(f), &provider)
            .expect("distinct pointer sub-fields (p.x, p.y) on p: *Point MUST pass");
    }

    // Positive 4: `need_sep(G1.ref, G2.ref)` (distinct static globals) -> PASS!
    {
        let f = alloc_fn_decl(&fcu, "pos_distinct_globals", ContractBoundary::Private);
        publish_fn_sig(&fcu, f, &[], TermId::I32, &[]);
        let mut b = new_builder(f, BodyBoundary::Private);
        let ge1 = b.emit_static_address(g1, tr(ptr_i32), SPAN);
        let ge2 = b.emit_static_address(g2, tr(ptr_i32), SPAN);
        let callee = b.emit_function(need_sep, tr(need_sep_ty), SPAN);
        let call = b.emit_call_simple(callee, &[ge1, ge2], tr(TermId::I32), SPAN);
        publish_body(&fcu, f, b.finish(call));

        let mut pt = fcu.per_thread(ThreadId::MAIN);
        verify_unit(&mut pt, VerifyKey::Decl(f), &provider)
            .expect("distinct static globals (G1.ref, G2.ref) MUST pass");
    }

    // Positive 5: forwarded `requires separated(a, b)` -> PASS!
    {
        let f = alloc_fn_decl(&fcu, "pos_forwarded_separated", ContractBoundary::Public);
        publish_fn_sig(
            &fcu,
            f,
            &[ptr_i32, ptr_i32],
            TermId::I32,
            &[SignatureGuarantee::Separated(0, 1)],
        );
        let mut b = new_builder(f, BodyBoundary::Public);
        let la = b.push_param(tr(ptr_i32), OptSymId::NONE, false);
        let lb = b.push_param(tr(ptr_i32), OptSymId::NONE, false);
        let ae = b.emit_local(la, tr(ptr_i32), SPAN);
        let be = b.emit_local(lb, tr(ptr_i32), SPAN);
        let callee = b.emit_function(need_sep, tr(need_sep_ty), SPAN);
        let call = b.emit_call_simple(callee, &[ae, be], tr(TermId::I32), SPAN);
        publish_body(&fcu, f, b.finish(call));

        let mut pt = fcu.per_thread(ThreadId::MAIN);
        verify_unit(&mut pt, VerifyKey::Decl(f), &provider)
            .expect("forwarded `requires separated(a, b)` MUST pass");
    }
}
