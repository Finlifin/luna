//! Soundness regression tests for Wave 13 `fcu_verify` fixes:
//! - Issue 0162: Never certify LLVM `ptr readonly` or `ptr writeonly` (`PointerParamAttrs`) on
//!   captured pointer parameters (`cap == true`), pointer parameters passed to indirect `fn` /
//!   closure `%c fn` / `dyn Trait` calls (both pure and impure), or pointer parameters passed to
//!   `EffectRequest` (nor unsound `MemoryEffect::ArgMemRead` on effectful functions), while
//!   preserving `READONLY | NOCAPTURE` and `WRITEONLY | NOCAPTURE` on clean non-captured helpers.
//! - Issue 0163: `KillInterior(0)` (`outcomes kill(self.*)`) on a `*ViewCarrier` local (e.g.
//!   `var s = v.as_slice(); s.fill_with(...)`) MUST propagate `interior_generation` invalidation
//!   onto `s`'s carried container backing (`v_node`) so sibling views borrowed directly from `v`
//!   (`let p = v.get_ref(0)`) are rejected with `E7302`, while keeping `s` and `v` themselves
//!   valid for subsequent reads (`s.get(0)`, `v.get(0)`).

use std::sync::Arc;

use body_ir::{
    AnalUnitId, BodyIrBuilder, CallArgument, ContractBoundary as BodyBoundary, EffectAbi, EffectOp,
    FunctionPhase, LocalFlags, LocalMeta, SafetyLevel as BodySafety, SourceRange,
};
use fcu::decl_table::SignatureGuarantee;
use fcu::{
    AnalUnit, ContractBoundary, DeclAttrBits, DeclFlags, DeclId, DeclKind, DeclMeta, DeclSigData,
    ExtraSlice, Fcu, FileId, MemoryEffect, ModuleId, NominalHeaderData, NominalLayoutData,
    OptDeclId, OptSymId, OptTermId, PackageId, SafetyLevel, StableDefHash128, TermId, ThreadId,
    TraitHeaderData, TypeRef, VerifyKey,
};
use fcu_verify::{
    FcuVerifyProvider, PointerParamAttrs, decode_param_contracts, diag_code, verify_unit,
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

fn param0_attrs(fcu: &Fcu, sum_id: fcu::FnSummaryId) -> PointerParamAttrs {
    let sum = fcu.summaries.get(sum_id).expect("summary");
    let decoded = decode_param_contracts(fcu.summaries.extra_slice(sum.param_contracts));
    decoded
        .params
        .first()
        .map_or(PointerParamAttrs::empty(), |p| p.ptr_attrs)
}

// ── Issue 0162: No false LLVM `readonly` / `writeonly` ──────────────────────

#[test]
fn issue_0162_no_false_readonly_or_writeonly_on_captured_dynamic_and_effect_ptrs() {
    let fcu = Fcu::new(1);
    let provider = FcuVerifyProvider::new();

    let ptr_i32 = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Pointer(TermId::I32));
    let cb_fn_ty = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Function {
            params: &[ParamSpec {
                ty: ptr_i32,
                sort: Sort::Runtime,
            }],
            result: TermId::I32,
        },
    );
    let pure_cb_fn_ty = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::PureFunction(cb_fn_ty));

    let ptr_addr_decl = alloc_fn_decl(
        &fcu,
        "ptr_addr",
        ContractBoundary::Public,
        DeclFlags::empty(),
    );

    // Sub-case A: `fn call_wo(p: *i32, f: fn(*i32) -> i32) -> i32 { let r = f(p); p.* = 99; r }`
    // MUST NOT certify WRITEONLY, READONLY, or NOCAPTURE on `p`!
    {
        let f_decl = alloc_fn_decl(
            &fcu,
            "call_wo",
            ContractBoundary::Private,
            DeclFlags::empty(),
        );
        publish_fn_sig(&fcu, f_decl, &[ptr_i32, cb_fn_ty], TermId::I32, &[]);
        let mut b = new_builder(f_decl, BodyBoundary::Private);
        let lp = b.push_param(tr(ptr_i32), OptSymId::NONE, false);
        let lf = b.push_param(tr(cb_fn_ty), OptSymId::NONE, false);
        let lr = b.push_local(LocalMeta::new(
            tr(TermId::I32),
            OptSymId::NONE,
            LocalFlags::empty(),
            1,
        ));
        let fe = b.emit_local(lf, tr(cb_fn_ty), SPAN);
        let pe1 = b.emit_local(lp, tr(ptr_i32), SPAN);
        let call = b.emit_call_simple(fe, &[pe1], tr(TermId::I32), SPAN);
        let let_r = b.emit_let(lr, call, tr(TermId::VOID), SPAN);
        let pe2 = b.emit_local(lp, tr(ptr_i32), SPAN);
        let n99 = b.emit_lit_i64(99, tr(TermId::I32), SPAN);
        let wr = b.emit_write_ptr(pe2, n99, tr(TermId::VOID), SPAN);
        let re = b.emit_local(lr, tr(TermId::I32), SPAN);
        let root = b.emit_block(&[let_r, wr], re, tr(TermId::I32), SPAN);
        publish_body(&fcu, f_decl, b.finish(root));

        let mut pt = fcu.per_thread(ThreadId::MAIN);
        let sid = verify_unit(&mut pt, VerifyKey::Decl(f_decl), &provider).expect("verify call_wo");
        let attrs = param0_attrs(&fcu, sid);
        assert!(
            !attrs.contains(PointerParamAttrs::WRITEONLY)
                && !attrs.contains(PointerParamAttrs::READONLY)
                && !attrs.contains(PointerParamAttrs::NOCAPTURE),
            "indirect call_wo MUST NOT certify WRITEONLY/READONLY/NOCAPTURE, got {attrs:?}"
        );
    }

    // Sub-case B: `pure fn(*i32) -> i32` passed `p`, followed by `p.* = 99` -> MUST NOT certify WRITEONLY!
    {
        let f_decl = alloc_fn_decl(
            &fcu,
            "call_pure_cb_then_write",
            ContractBoundary::Private,
            DeclFlags::empty(),
        );
        publish_fn_sig(&fcu, f_decl, &[ptr_i32, pure_cb_fn_ty], TermId::I32, &[]);
        let mut b = new_builder(f_decl, BodyBoundary::Private);
        let lp = b.push_param(tr(ptr_i32), OptSymId::NONE, false);
        let lf = b.push_param(tr(pure_cb_fn_ty), OptSymId::NONE, false);
        let lr = b.push_local(LocalMeta::new(
            tr(TermId::I32),
            OptSymId::NONE,
            LocalFlags::empty(),
            1,
        ));
        let fe = b.emit_local(lf, tr(pure_cb_fn_ty), SPAN);
        let pe1 = b.emit_local(lp, tr(ptr_i32), SPAN);
        let call = b.emit_call_simple(fe, &[pe1], tr(TermId::I32), SPAN);
        let let_r = b.emit_let(lr, call, tr(TermId::VOID), SPAN);
        let pe2 = b.emit_local(lp, tr(ptr_i32), SPAN);
        let n99 = b.emit_lit_i64(99, tr(TermId::I32), SPAN);
        let wr = b.emit_write_ptr(pe2, n99, tr(TermId::VOID), SPAN);
        let re = b.emit_local(lr, tr(TermId::I32), SPAN);
        let root = b.emit_block(&[let_r, wr], re, tr(TermId::I32), SPAN);
        publish_body(&fcu, f_decl, b.finish(root));

        let mut pt = fcu.per_thread(ThreadId::MAIN);
        let sid = verify_unit(&mut pt, VerifyKey::Decl(f_decl), &provider)
            .expect("verify call_pure_cb_then_write");
        let attrs = param0_attrs(&fcu, sid);
        assert!(
            !attrs.contains(PointerParamAttrs::WRITEONLY)
                && !attrs.contains(PointerParamAttrs::READONLY),
            "pure callback reading `p` + write MUST NOT certify WRITEONLY/READONLY, got {attrs:?}"
        );
    }

    // Sub-case C: captured pointer (`ptr_addr(p)`) + direct read `p.*` -> MUST NOT certify READONLY!
    {
        let f_decl = alloc_fn_decl(
            &fcu,
            "captured_then_read",
            ContractBoundary::Private,
            DeclFlags::empty(),
        );
        publish_fn_sig(&fcu, f_decl, &[ptr_i32], TermId::I32, &[]);
        let mut b = new_builder(f_decl, BodyBoundary::Private);
        let lp = b.push_param(tr(ptr_i32), OptSymId::NONE, false);
        let pe1 = b.emit_local(lp, tr(ptr_i32), SPAN);
        let esc = b.emit_intrinsic(ptr_addr_decl, 0, None, &[pe1], tr(TermId::USIZE), SPAN);
        let disc = b.emit_discard(esc, tr(TermId::VOID), SPAN);
        let pe2 = b.emit_local(lp, tr(ptr_i32), SPAN);
        let rd = b.emit_read_ptr(pe2, tr(TermId::I32), SPAN);
        let root = b.emit_block(&[disc], rd, tr(TermId::I32), SPAN);
        publish_body(&fcu, f_decl, b.finish(root));

        let mut pt = fcu.per_thread(ThreadId::MAIN);
        let sid = verify_unit(&mut pt, VerifyKey::Decl(f_decl), &provider)
            .expect("verify captured_then_read");
        let attrs = param0_attrs(&fcu, sid);
        assert!(
            !attrs.contains(PointerParamAttrs::READONLY)
                && !attrs.contains(PointerParamAttrs::NOCAPTURE),
            "captured pointer read MUST NOT certify READONLY/NOCAPTURE, got {attrs:?}"
        );
    }

    // Sub-case D: captured pointer (`ptr_addr(p)`) + direct write `p.* = 99` -> MUST NOT certify WRITEONLY!
    {
        let f_decl = alloc_fn_decl(
            &fcu,
            "captured_then_write",
            ContractBoundary::Private,
            DeclFlags::empty(),
        );
        publish_fn_sig(&fcu, f_decl, &[ptr_i32], TermId::VOID, &[]);
        let mut b = new_builder(f_decl, BodyBoundary::Private);
        let lp = b.push_param(tr(ptr_i32), OptSymId::NONE, false);
        let pe1 = b.emit_local(lp, tr(ptr_i32), SPAN);
        let esc = b.emit_intrinsic(ptr_addr_decl, 0, None, &[pe1], tr(TermId::USIZE), SPAN);
        let disc = b.emit_discard(esc, tr(TermId::VOID), SPAN);
        let pe2 = b.emit_local(lp, tr(ptr_i32), SPAN);
        let n99 = b.emit_lit_i64(99, tr(TermId::I32), SPAN);
        let wr = b.emit_write_ptr(pe2, n99, tr(TermId::VOID), SPAN);
        let root = b.emit_block(&[disc], wr, tr(TermId::VOID), SPAN);
        publish_body(&fcu, f_decl, b.finish(root));

        let mut pt = fcu.per_thread(ThreadId::MAIN);
        let sid = verify_unit(&mut pt, VerifyKey::Decl(f_decl), &provider)
            .expect("verify captured_then_write");
        let attrs = param0_attrs(&fcu, sid);
        assert!(
            !attrs.contains(PointerParamAttrs::WRITEONLY)
                && !attrs.contains(PointerParamAttrs::NOCAPTURE),
            "captured pointer write MUST NOT certify WRITEONLY/NOCAPTURE, got {attrs:?}"
        );
    }

    // Sub-case E: `DynCall` (both pure and impure) receiving `p` + `p.* = 99` -> MUST NOT certify WRITEONLY!
    {
        let reader_trait = alloc_decl(
            &fcu,
            DeclKind::Trait,
            "Reader",
            ContractBoundary::Public,
            DeclFlags::empty(),
            OptDeclId::NONE,
        );
        let dyn_reader = fcu.pool.intern_term(
            ThreadId::MAIN,
            &TermKey::TraitObject {
                interface: reader_trait,
                args: &[],
            },
        );
        let ptr_dyn_reader = fcu
            .pool
            .intern_term(ThreadId::MAIN, &TermKey::Pointer(dyn_reader));
        let impure_m = alloc_decl(
            &fcu,
            DeclKind::Function,
            "read_it",
            ContractBoundary::TraitMethod,
            DeclFlags::empty(),
            OptDeclId::some(reader_trait),
        );
        let pure_m = alloc_decl(
            &fcu,
            DeclKind::Function,
            "pure_read_it",
            ContractBoundary::TraitMethod,
            DeclFlags::IS_PURE,
            OptDeclId::some(reader_trait),
        );
        publish_fn_sig(&fcu, impure_m, &[ptr_dyn_reader, ptr_i32], TermId::I32, &[]);
        publish_fn_sig(&fcu, pure_m, &[ptr_dyn_reader, ptr_i32], TermId::I32, &[]);
        fcu.decls.traits.publish(
            reader_trait.0,
            TraitHeaderData {
                self_param: TermId::ANY_TYPE,
                type_params: ExtraSlice::EMPTY,
                members: fcu
                    .pool
                    .alloc_extra(ThreadId::MAIN, &[impure_m.0, pure_m.0]),
                member_phases: ExtraSlice::EMPTY,
                super_capabilities: ExtraSlice::EMPTY,
            },
        );

        for (label, member) in [("dyn_impure_wo", impure_m), ("dyn_pure_wo", pure_m)] {
            let f_decl = alloc_fn_decl(&fcu, label, ContractBoundary::Private, DeclFlags::empty());
            publish_fn_sig(&fcu, f_decl, &[ptr_i32, ptr_dyn_reader], TermId::I32, &[]);
            let mut b = new_builder(f_decl, BodyBoundary::Private);
            let lp = b.push_param(tr(ptr_i32), OptSymId::NONE, false);
            let lr_dyn = b.push_param(tr(ptr_dyn_reader), OptSymId::NONE, false);
            let lres = b.push_local(LocalMeta::new(
                tr(TermId::I32),
                OptSymId::NONE,
                LocalFlags::empty(),
                1,
            ));
            let recv = b.emit_local(lr_dyn, tr(ptr_dyn_reader), SPAN);
            let pe1 = b.emit_local(lp, tr(ptr_i32), SPAN);
            let dc = b.emit_dyn_call(
                recv,
                reader_trait,
                ExtraSlice::EMPTY,
                member,
                false,
                &[CallArgument::value_arg(1, pe1)],
                &[],
                tr(TermId::I32),
                SPAN,
            );
            let let_res = b.emit_let(lres, dc, tr(TermId::VOID), SPAN);
            let pe2 = b.emit_local(lp, tr(ptr_i32), SPAN);
            let n99 = b.emit_lit_i64(99, tr(TermId::I32), SPAN);
            let wr = b.emit_write_ptr(pe2, n99, tr(TermId::VOID), SPAN);
            let out = b.emit_local(lres, tr(TermId::I32), SPAN);
            let root = b.emit_block(&[let_res, wr], out, tr(TermId::I32), SPAN);
            publish_body(&fcu, f_decl, b.finish(root));

            let mut pt = fcu.per_thread(ThreadId::MAIN);
            let sid = verify_unit(&mut pt, VerifyKey::Decl(f_decl), &provider).expect(label);
            let attrs = param0_attrs(&fcu, sid);
            assert!(
                !attrs.contains(PointerParamAttrs::WRITEONLY)
                    && !attrs.contains(PointerParamAttrs::READONLY),
                "{label} MUST NOT certify WRITEONLY/READONLY on `p`, got {attrs:?}"
            );
        }
    }

    // Sub-case F: `EffectRequest` (`eff_ro` and `eff_wo`) -> MUST NOT certify READONLY/WRITEONLY/NOCAPTURE
    // and MUST set `MemoryEffect::Unknown`!
    {
        let eff_op = alloc_fn_decl(
            &fcu,
            "mutate_or_inspect",
            ContractBoundary::Public,
            DeclFlags::empty(),
        );
        publish_fn_sig(&fcu, eff_op, &[ptr_i32], TermId::I32, &[]);

        // eff_ro: `let b = p.*; mutate_or_inspect(p)#; b`
        {
            let f_decl = alloc_fn_decl(
                &fcu,
                "eff_ro",
                ContractBoundary::Private,
                DeclFlags::empty(),
            );
            publish_fn_sig(&fcu, f_decl, &[ptr_i32], TermId::I32, &[]);
            let mut b = new_builder(f_decl, BodyBoundary::Private);
            let lp = b.push_param(tr(ptr_i32), OptSymId::NONE, false);
            let lb = b.push_local(LocalMeta::new(
                tr(TermId::I32),
                OptSymId::NONE,
                LocalFlags::empty(),
                1,
            ));
            let pe1 = b.emit_local(lp, tr(ptr_i32), SPAN);
            let rd = b.emit_read_ptr(pe1, tr(TermId::I32), SPAN);
            let let_b = b.emit_let(lb, rd, tr(TermId::VOID), SPAN);
            let pe2 = b.emit_local(lp, tr(ptr_i32), SPAN);
            let req = b.emit_effect_request(
                EffectOp {
                    declaration: eff_op,
                    arguments: ExtraSlice::EMPTY,
                },
                EffectAbi::Direct,
                0,
                tr(TermId::VOID),
                &[pe2],
                tr(TermId::I32),
                SPAN,
            );
            let disc = b.emit_discard(req, tr(TermId::VOID), SPAN);
            let out = b.emit_local(lb, tr(TermId::I32), SPAN);
            let root = b.emit_block(&[let_b, disc], out, tr(TermId::I32), SPAN);
            publish_body(&fcu, f_decl, b.finish(root));

            let mut pt = fcu.per_thread(ThreadId::MAIN);
            let sid = verify_unit(&mut pt, VerifyKey::Decl(f_decl), &provider).expect("eff_ro");
            let sum = fcu.summaries.get(sid).expect("summary");
            let attrs = param0_attrs(&fcu, sid);
            assert!(
                !attrs.contains(PointerParamAttrs::READONLY)
                    && !attrs.contains(PointerParamAttrs::WRITEONLY)
                    && !attrs.contains(PointerParamAttrs::NOCAPTURE),
                "eff_ro MUST NOT certify READONLY/WRITEONLY/NOCAPTURE, got {attrs:?}"
            );
            assert_eq!(
                sum.memory_effect,
                MemoryEffect::Unknown as u8,
                "eff_ro with impure EffectRequest MUST have MemoryEffect::Unknown"
            );
        }

        // eff_wo: `let r = mutate_or_inspect(p)#; p.* = 99; r`
        {
            let f_decl = alloc_fn_decl(
                &fcu,
                "eff_wo",
                ContractBoundary::Private,
                DeclFlags::empty(),
            );
            publish_fn_sig(&fcu, f_decl, &[ptr_i32], TermId::I32, &[]);
            let mut b = new_builder(f_decl, BodyBoundary::Private);
            let lp = b.push_param(tr(ptr_i32), OptSymId::NONE, false);
            let lr = b.push_local(LocalMeta::new(
                tr(TermId::I32),
                OptSymId::NONE,
                LocalFlags::empty(),
                1,
            ));
            let pe1 = b.emit_local(lp, tr(ptr_i32), SPAN);
            let req = b.emit_effect_request(
                EffectOp {
                    declaration: eff_op,
                    arguments: ExtraSlice::EMPTY,
                },
                EffectAbi::Direct,
                0,
                tr(TermId::VOID),
                &[pe1],
                tr(TermId::I32),
                SPAN,
            );
            let let_r = b.emit_let(lr, req, tr(TermId::VOID), SPAN);
            let pe2 = b.emit_local(lp, tr(ptr_i32), SPAN);
            let n99 = b.emit_lit_i64(99, tr(TermId::I32), SPAN);
            let wr = b.emit_write_ptr(pe2, n99, tr(TermId::VOID), SPAN);
            let out = b.emit_local(lr, tr(TermId::I32), SPAN);
            let root = b.emit_block(&[let_r, wr], out, tr(TermId::I32), SPAN);
            publish_body(&fcu, f_decl, b.finish(root));

            let mut pt = fcu.per_thread(ThreadId::MAIN);
            let sid = verify_unit(&mut pt, VerifyKey::Decl(f_decl), &provider).expect("eff_wo");
            let attrs = param0_attrs(&fcu, sid);
            assert!(
                !attrs.contains(PointerParamAttrs::WRITEONLY)
                    && !attrs.contains(PointerParamAttrs::READONLY)
                    && !attrs.contains(PointerParamAttrs::NOCAPTURE),
                "eff_wo MUST NOT certify WRITEONLY/READONLY/NOCAPTURE, got {attrs:?}"
            );
        }
    }

    // Sub-case G (Positive controls): clean non-captured `readonly` & `writeonly` helpers retain attrs!
    {
        let ro_decl = alloc_fn_decl(
            &fcu,
            "clean_ro",
            ContractBoundary::Private,
            DeclFlags::empty(),
        );
        publish_fn_sig(&fcu, ro_decl, &[ptr_i32], TermId::I32, &[]);
        let mut b = new_builder(ro_decl, BodyBoundary::Private);
        let lp = b.push_param(tr(ptr_i32), OptSymId::NONE, false);
        let pe = b.emit_local(lp, tr(ptr_i32), SPAN);
        let rd = b.emit_read_ptr(pe, tr(TermId::I32), SPAN);
        publish_body(&fcu, ro_decl, b.finish(rd));

        let mut pt = fcu.per_thread(ThreadId::MAIN);
        let sid = verify_unit(&mut pt, VerifyKey::Decl(ro_decl), &provider).expect("clean_ro");
        let attrs = param0_attrs(&fcu, sid);
        assert!(
            attrs.contains(PointerParamAttrs::READONLY)
                && attrs.contains(PointerParamAttrs::NOCAPTURE),
            "clean_ro MUST retain READONLY | NOCAPTURE, got {attrs:?}"
        );
    }
    {
        let wo_decl = alloc_fn_decl(
            &fcu,
            "clean_wo",
            ContractBoundary::Private,
            DeclFlags::empty(),
        );
        publish_fn_sig(&fcu, wo_decl, &[ptr_i32], TermId::VOID, &[]);
        let mut b = new_builder(wo_decl, BodyBoundary::Private);
        let lp = b.push_param(tr(ptr_i32), OptSymId::NONE, false);
        let pe = b.emit_local(lp, tr(ptr_i32), SPAN);
        let n42 = b.emit_lit_i64(42, tr(TermId::I32), SPAN);
        let wr = b.emit_write_ptr(pe, n42, tr(TermId::VOID), SPAN);
        publish_body(&fcu, wo_decl, b.finish(wr));

        let mut pt = fcu.per_thread(ThreadId::MAIN);
        let sid = verify_unit(&mut pt, VerifyKey::Decl(wo_decl), &provider).expect("clean_wo");
        let attrs = param0_attrs(&fcu, sid);
        assert!(
            attrs.contains(PointerParamAttrs::WRITEONLY)
                && attrs.contains(PointerParamAttrs::NOCAPTURE),
            "clean_wo MUST retain WRITEONLY | NOCAPTURE, got {attrs:?}"
        );
    }
}

// ── Issue 0163: `KillInterior` on `*Slice` invalidates sibling container views ──

#[test]
fn issue_0163_interior_kill_on_slice_invalidates_sibling_container_view_without_breaking_slice() {
    let fcu = Fcu::new(1);
    let provider = FcuVerifyProvider::new();

    let ptr_i32 = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Pointer(TermId::I32));
    let sym_ptr = fcu.pool.intern_sym(ThreadId::MAIN, "ptr");

    // `struct FakeVec { ptr: *i32 }` and `struct FakeSlice { ptr: *i32 }`
    let mk_struct = |name: &str| -> (DeclId, TermId) {
        let d = alloc_decl(
            &fcu,
            DeclKind::Struct,
            name,
            ContractBoundary::Public,
            DeclFlags::empty(),
            OptDeclId::NONE,
        );
        let fields = fcu
            .pool
            .alloc_extra(ThreadId::MAIN, &[sym_ptr.0, ptr_i32.0]);
        fcu.decls.nominals.publish(
            d.0,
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
            d.0,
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
            .intern_term(ThreadId::MAIN, &TermKey::Nominal { decl: d, args: &[] });
        (d, ty)
    };
    let (_vec_d, vec_ty) = mk_struct("FakeVec");
    let (_sl_d, sl_ty) = mk_struct("FakeSlice");
    let ptr_vec = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Pointer(vec_ty));
    let ptr_sl = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Pointer(sl_ty));

    let vec_get_ref = alloc_fn_decl(
        &fcu,
        "vec_get_ref",
        ContractBoundary::Public,
        DeclFlags::empty(),
    );
    let vec_get_ref_ty = publish_fn_sig(
        &fcu,
        vec_get_ref,
        &[ptr_vec],
        ptr_i32,
        &[
            SignatureGuarantee::Read(0, &[]),
            SignatureGuarantee::Reach(0, &[]),
        ],
    );

    let vec_as_slice = alloc_fn_decl(
        &fcu,
        "vec_as_slice",
        ContractBoundary::Public,
        DeclFlags::empty(),
    );
    let vec_as_slice_ty = publish_fn_sig(
        &fcu,
        vec_as_slice,
        &[ptr_vec],
        sl_ty,
        &[
            SignatureGuarantee::Read(0, &[]),
            SignatureGuarantee::Reach(0, &[]),
        ],
    );

    let slice_fill = alloc_fn_decl(
        &fcu,
        "slice_fill",
        ContractBoundary::Public,
        DeclFlags::empty(),
    );
    let slice_fill_ty = publish_fn_sig(
        &fcu,
        slice_fill,
        &[ptr_sl],
        TermId::VOID,
        &[
            SignatureGuarantee::Read(0, &[]),
            SignatureGuarantee::Write(0, &[]),
            SignatureGuarantee::KillInterior(0),
        ],
    );

    let slice_get = alloc_fn_decl(
        &fcu,
        "slice_get",
        ContractBoundary::Public,
        DeclFlags::empty(),
    );
    let slice_get_ty = publish_fn_sig(
        &fcu,
        slice_get,
        &[ptr_sl],
        TermId::I32,
        &[SignatureGuarantee::Read(0, &[])],
    );

    let vec_get = alloc_fn_decl(
        &fcu,
        "vec_get",
        ContractBoundary::Public,
        DeclFlags::empty(),
    );
    let vec_get_ty = publish_fn_sig(
        &fcu,
        vec_get,
        &[ptr_vec],
        TermId::I32,
        &[SignatureGuarantee::Read(0, &[])],
    );

    // Sub-case A (Negative): `let p = vec_get_ref(v.ref); var s = vec_as_slice(v.ref); slice_fill(s.ref); p.*` -> E7302!
    {
        let f_decl = alloc_fn_decl(
            &fcu,
            "sibling_view_killed_by_slice_fill",
            ContractBoundary::Private,
            DeclFlags::empty(),
        );
        publish_fn_sig(&fcu, f_decl, &[vec_ty], TermId::I32, &[]);
        let mut b = new_builder(f_decl, BodyBoundary::Private);
        let lv = b.push_param(tr(vec_ty), OptSymId::NONE, true);
        let lp = b.push_local(LocalMeta::new(
            tr(ptr_i32),
            OptSymId::NONE,
            LocalFlags::empty(),
            1,
        ));
        let ls = b.push_local(LocalMeta::new(
            tr(sl_ty),
            OptSymId::NONE,
            LocalFlags::MUTABLE,
            1,
        ));
        let ve1 = b.emit_local(lv, tr(vec_ty), SPAN);
        let vref1 = b.emit_address_of(ve1, tr(ptr_vec), SPAN);
        let fn_gr = b.emit_function(vec_get_ref, tr(vec_get_ref_ty), SPAN);
        let c_gr = b.emit_call_simple(fn_gr, &[vref1], tr(ptr_i32), SPAN);
        let let_p = b.emit_let(lp, c_gr, tr(TermId::VOID), SPAN);

        let ve2 = b.emit_local(lv, tr(vec_ty), SPAN);
        let vref2 = b.emit_address_of(ve2, tr(ptr_vec), SPAN);
        let fn_sl = b.emit_function(vec_as_slice, tr(vec_as_slice_ty), SPAN);
        let c_sl = b.emit_call_simple(fn_sl, &[vref2], tr(sl_ty), SPAN);
        let let_s = b.emit_let(ls, c_sl, tr(TermId::VOID), SPAN);

        let se = b.emit_local(ls, tr(sl_ty), SPAN);
        let sref = b.emit_address_of(se, tr(ptr_sl), SPAN);
        let fn_fill = b.emit_function(slice_fill, tr(slice_fill_ty), SPAN);
        let c_fill = b.emit_call_simple(fn_fill, &[sref], tr(TermId::VOID), SPAN);

        let pe = b.emit_local(lp, tr(ptr_i32), SPAN);
        let rd_p = b.emit_read_ptr(pe, tr(TermId::I32), SPAN);
        let root = b.emit_block(&[let_p, let_s, c_fill], rd_p, tr(TermId::I32), SPAN);
        publish_body(&fcu, f_decl, b.finish(root));

        let mut pt = fcu.per_thread(ThreadId::MAIN);
        assert!(
            verify_unit(&mut pt, VerifyKey::Decl(f_decl), &provider).is_err(),
            "reading sibling `p = v.get_ref()` after `s.fill()` MUST fail with E7302"
        );
        assert!(
            diag_codes(&fcu, f_decl).contains(&diag_code::USE_AFTER_KILL),
            "expected E7302 USE_AFTER_KILL, got {:?}",
            diag_codes(&fcu, f_decl)
        );
    }

    // Sub-case B (Positive): `var s = vec_as_slice(v.ref); slice_fill(s.ref); slice_get(s.ref); vec_get(v.ref)` -> PASSES!
    {
        let f_decl = alloc_fn_decl(
            &fcu,
            "slice_and_vec_still_valid_after_fill",
            ContractBoundary::Private,
            DeclFlags::empty(),
        );
        publish_fn_sig(&fcu, f_decl, &[vec_ty], TermId::I32, &[]);
        let mut b = new_builder(f_decl, BodyBoundary::Private);
        let lv = b.push_param(tr(vec_ty), OptSymId::NONE, true);
        let ls = b.push_local(LocalMeta::new(
            tr(sl_ty),
            OptSymId::NONE,
            LocalFlags::MUTABLE,
            1,
        ));
        let ve1 = b.emit_local(lv, tr(vec_ty), SPAN);
        let vref1 = b.emit_address_of(ve1, tr(ptr_vec), SPAN);
        let fn_sl = b.emit_function(vec_as_slice, tr(vec_as_slice_ty), SPAN);
        let c_sl = b.emit_call_simple(fn_sl, &[vref1], tr(sl_ty), SPAN);
        let let_s = b.emit_let(ls, c_sl, tr(TermId::VOID), SPAN);

        let se1 = b.emit_local(ls, tr(sl_ty), SPAN);
        let sref1 = b.emit_address_of(se1, tr(ptr_sl), SPAN);
        let fn_fill = b.emit_function(slice_fill, tr(slice_fill_ty), SPAN);
        let c_fill = b.emit_call_simple(fn_fill, &[sref1], tr(TermId::VOID), SPAN);

        let se2 = b.emit_local(ls, tr(sl_ty), SPAN);
        let sref2 = b.emit_address_of(se2, tr(ptr_sl), SPAN);
        let fn_sget = b.emit_function(slice_get, tr(slice_get_ty), SPAN);
        let c_sget = b.emit_call_simple(fn_sget, &[sref2], tr(TermId::I32), SPAN);
        let disc_sget = b.emit_discard(c_sget, tr(TermId::VOID), SPAN);

        let ve2 = b.emit_local(lv, tr(vec_ty), SPAN);
        let vref2 = b.emit_address_of(ve2, tr(ptr_vec), SPAN);
        let fn_vget = b.emit_function(vec_get, tr(vec_get_ty), SPAN);
        let c_vget = b.emit_call_simple(fn_vget, &[vref2], tr(TermId::I32), SPAN);

        let root = b.emit_block(&[let_s, c_fill, disc_sget], c_vget, tr(TermId::I32), SPAN);
        publish_body(&fcu, f_decl, b.finish(root));

        let mut pt = fcu.per_thread(ThreadId::MAIN);
        verify_unit(&mut pt, VerifyKey::Decl(f_decl), &provider)
            .expect("s.get() and v.get() after in-place s.fill() MUST pass");
    }

    // Sub-case C (Positive regression for `fcu_diagnostics_e2e`):
    // Pushing a borrowed view (`s.as_str()`) into `Vec<str>` connects `s` into `local_deps[v]`
    // with `from_connect = true`; mutating `v` via `v.push("other")` (`KillInterior(0)`) MUST NOT
    // bump `s`'s `interior_generation` or invalidate a copied `str` view `r = v.get(0)`!
    {
        let vec_push_str = alloc_fn_decl(
            &fcu,
            "vec_push_str",
            ContractBoundary::Public,
            DeclFlags::empty(),
        );
        let vec_push_str_ty = publish_fn_sig(
            &fcu,
            vec_push_str,
            &[ptr_vec, TermId::STR],
            TermId::VOID,
            &[
                SignatureGuarantee::Read(0, &[]),
                SignatureGuarantee::Write(0, &[]),
                SignatureGuarantee::KillInterior(0),
                SignatureGuarantee::Connect(1, 0),
            ],
        );
        let str_as_str = alloc_fn_decl(
            &fcu,
            "str_as_str",
            ContractBoundary::Public,
            DeclFlags::empty(),
        );
        let str_as_str_ty = publish_fn_sig(
            &fcu,
            str_as_str,
            &[ptr_vec],
            TermId::STR,
            &[
                SignatureGuarantee::Read(0, &[]),
                SignatureGuarantee::Reach(0, &[]),
            ],
        );
        let str_len = alloc_fn_decl(
            &fcu,
            "str_len",
            ContractBoundary::Public,
            DeclFlags::empty(),
        );
        let str_len_ty = publish_fn_sig(
            &fcu,
            str_len,
            &[TermId::STR],
            TermId::I32,
            &[SignatureGuarantee::Read(0, &[])],
        );

        let vec_new = alloc_fn_decl(
            &fcu,
            "vec_new",
            ContractBoundary::Public,
            DeclFlags::empty(),
        );
        let vec_new_ty = publish_fn_sig(&fcu, vec_new, &[], vec_ty, &[]);

        let f_decl = alloc_fn_decl(
            &fcu,
            "vec_str_push_preserves_copied_str_view",
            ContractBoundary::Private,
            DeclFlags::empty(),
        );
        publish_fn_sig(&fcu, f_decl, &[], TermId::I32, &[]);
        let mut b = new_builder(f_decl, BodyBoundary::Private);
        let lv = b.push_local(LocalMeta::new(
            tr(vec_ty),
            OptSymId::NONE,
            LocalFlags::MUTABLE,
            1,
        ));
        let ls = b.push_local(LocalMeta::new(
            tr(vec_ty),
            OptSymId::NONE,
            LocalFlags::MUTABLE,
            1,
        ));
        let lr = b.push_local(LocalMeta::new(
            tr(TermId::STR),
            OptSymId::NONE,
            LocalFlags::empty(),
            1,
        ));
        let fn_nv1 = b.emit_function(vec_new, tr(vec_new_ty), SPAN);
        let c_nv1 = b.emit_call_simple(fn_nv1, &[], tr(vec_ty), SPAN);
        let let_v = b.emit_let(lv, c_nv1, tr(TermId::VOID), SPAN);
        let fn_nv2 = b.emit_function(vec_new, tr(vec_new_ty), SPAN);
        let c_nv2 = b.emit_call_simple(fn_nv2, &[], tr(vec_ty), SPAN);
        let let_s = b.emit_let(ls, c_nv2, tr(TermId::VOID), SPAN);
        // `let r = str_as_str(s.ref);`
        let se = b.emit_local(ls, tr(vec_ty), SPAN);
        let sref = b.emit_address_of(se, tr(ptr_vec), SPAN);
        let fn_as = b.emit_function(str_as_str, tr(str_as_str_ty), SPAN);
        let c_as = b.emit_call_simple(fn_as, &[sref], tr(TermId::STR), SPAN);
        let let_r = b.emit_let(lr, c_as, tr(TermId::VOID), SPAN);

        // `vec_push_str(v.ref, r);` (connects `s` into `v`, AND kills `v`'s interior!)
        let ve1 = b.emit_local(lv, tr(vec_ty), SPAN);
        let vref1 = b.emit_address_of(ve1, tr(ptr_vec), SPAN);
        let re1 = b.emit_local(lr, tr(TermId::STR), SPAN);
        let fn_p1 = b.emit_function(vec_push_str, tr(vec_push_str_ty), SPAN);
        let c_p1 = b.emit_call_simple(fn_p1, &[vref1, re1], tr(TermId::VOID), SPAN);

        // `vec_push_str(v.ref, "other");` (second push kills `v`'s interior — must NOT kill `s`!)
        let ve2 = b.emit_local(lv, tr(vec_ty), SPAN);
        let vref2 = b.emit_address_of(ve2, tr(ptr_vec), SPAN);
        let lit_s = b.emit_lit_str(
            fcu.pool.intern_sym(ThreadId::MAIN, "other"),
            tr(TermId::STR),
            SPAN,
        );
        let fn_p2 = b.emit_function(vec_push_str, tr(vec_push_str_ty), SPAN);
        let c_p2 = b.emit_call_simple(fn_p2, &[vref2, lit_s], tr(TermId::VOID), SPAN);

        // `str_len(r)` -> MUST PASS!
        let re2 = b.emit_local(lr, tr(TermId::STR), SPAN);
        let fn_len = b.emit_function(str_len, tr(str_len_ty), SPAN);
        let c_len = b.emit_call_simple(fn_len, &[re2], tr(TermId::I32), SPAN);

        let root = b.emit_block(
            &[let_v, let_s, let_r, c_p1, c_p2],
            c_len,
            tr(TermId::I32),
            SPAN,
        );
        publish_body(&fcu, f_decl, b.finish(root));

        let mut pt = fcu.per_thread(ThreadId::MAIN);
        verify_unit(&mut pt, VerifyKey::Decl(f_decl), &provider)
            .expect("mutating Vec<str> via push MUST NOT invalidate copied str view `r` from `s`");
    }
}
