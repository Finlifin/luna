//! Soundness regression tests for Wave 12 `fcu_verify` fixes:
//! - Issue 0161 (Liskov dual of `0158`): `flow_behavior.rs` MUST verify trait-declared `ensures`
//!   postconditions against EVERY reachable return path of any `impl` method implementing that
//!   trait member (`E7504` when omitted or weakened `impl` returns a violating or unproven value),
//!   while accepting `impl` methods whose return paths provably satisfy the trait's `ensures`
//!   (including relational postconditions like `ensures result > x`).

use std::sync::Arc;

use body_ir::{
    AnalUnitId, BodyIrBuilder, ContractBoundary as BodyBoundary, ExprId, FunctionPhase, IntegerOp,
    LocalFlags, LocalMeta, SafetyLevel as BodySafety, SourceRange,
};
use fcu::{
    AnalUnit, ContractBoundary, ContractData, DeclAttrBits, DeclFlags, DeclId, DeclKind, DeclMeta,
    DeclSigData, ExtraSlice, Fcu, FileId, ImplHeaderData, ImplPhase, ModuleId, NominalHeaderData,
    NominalLayoutData, OptDeclId, OptSymId, OptTermId, PackageId, SafetyLevel, StableDefHash128,
    TermId, ThreadId, TraitHeaderData, TypeHeadKey, TypeRef, VerifyKey,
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

fn publish_fn_sig(
    fcu: &Fcu,
    decl: DeclId,
    param_tys: &[TermId],
    ret_ty: TermId,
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
            attrs: DeclAttrBits::empty(),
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

fn alloc_empty_struct(fcu: &Fcu, name: &str) -> (DeclId, TermId) {
    let decl = alloc_decl(
        fcu,
        DeclKind::Struct,
        name,
        ContractBoundary::Public,
        DeclFlags::empty(),
        OptDeclId::NONE,
    );
    fcu.decls.nominals.publish(
        decl.0,
        NominalHeaderData {
            kind: DeclKind::Struct,
            packed_mode: 0,
            is_sized: true,
            is_comptime_only: false,
            align_override: 0,
            type_params: ExtraSlice::EMPTY,
            fields: ExtraSlice::EMPTY,
            variants: ExtraSlice::EMPTY,
            nf_result_ty: OptTermId::NONE,
        },
    );
    fcu.decls.layouts.publish(
        decl.0,
        NominalLayoutData {
            size_bytes: 0,
            align_bytes: 1,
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
fn issue_0161_impl_method_verifies_inherited_trait_ensures_postconditions() {
    let fcu = Fcu::new(1);
    let provider = FcuVerifyProvider::new();

    // `trait PosOut { verified fn get_pos(*self) -> result: i32 where ensures result > 0; }`
    let pos_trait = alloc_decl(
        &fcu,
        DeclKind::Trait,
        "PosOut",
        ContractBoundary::Public,
        DeclFlags::empty(),
        OptDeclId::NONE,
    );
    let dyn_pos = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::TraitObject {
            interface: pos_trait,
            args: &[],
        },
    );
    let ptr_dyn_pos = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Pointer(dyn_pos));

    let trait_get_pos = alloc_decl(
        &fcu,
        DeclKind::Function,
        "get_pos",
        ContractBoundary::TraitMethod,
        DeclFlags::empty(),
        OptDeclId::some(pos_trait),
    );
    publish_fn_sig(
        &fcu,
        trait_get_pos,
        &[ptr_dyn_pos],
        TermId::I32,
        SafetyLevel::Verified,
    );
    let post_word = fcu.pool.alloc_extra(ThreadId::MAIN, &[1]);
    fcu.decls.contracts.publish(
        trait_get_pos.0,
        ContractData {
            preconditions: ExtraSlice::EMPTY,
            postconditions: post_word,
            decreases: ExtraSlice::EMPTY,
            outcomes: ExtraSlice::EMPTY,
            safety_level: SafetyLevel::Verified,
            boundary: ContractBoundary::TraitMethod,
        },
    );
    fcu.decls.traits.publish(
        pos_trait.0,
        TraitHeaderData {
            self_param: TermId::ANY_TYPE,
            type_params: ExtraSlice::EMPTY,
            members: fcu.pool.alloc_extra(ThreadId::MAIN, &[trait_get_pos.0]),
            member_phases: ExtraSlice::EMPTY,
            super_capabilities: ExtraSlice::EMPTY,
        },
    );
    // Contract-only BodyIr (`root = ExprId::NONE`) for trait method `get_pos(*self) -> result: i32 where ensures result > 0`.
    {
        let mut b = new_builder(
            trait_get_pos,
            BodySafety::Verified,
            BodyBoundary::TraitMethod,
        );
        let sym_self = fcu.pool.intern_sym(ThreadId::MAIN, "self");
        let sym_res = fcu.pool.intern_sym(ThreadId::MAIN, "result");
        let _loc_self = b.push_param(tr(ptr_dyn_pos), OptSymId::some(sym_self), false);
        let loc_res = b.push_local(LocalMeta::new(
            tr(TermId::I32),
            OptSymId::some(sym_res),
            LocalFlags::empty(),
            0,
        ));
        let r = b.emit_local(loc_res, tr(TermId::I32), SPAN);
        let zero = b.emit_lit_i64(0, tr(TermId::I32), SPAN);
        let gt = b.emit_int_binary(IntegerOp::Greater, r, zero, tr(TermId::BOOL), SPAN);
        b.set_postconditions(&[gt]);
        publish_body(&fcu, trait_get_pos, b.finish(ExprId::NONE));
    }

    let make_impl = |struct_name: &str, ret_const: i64, with_ge0_ensures: bool| -> DeclId {
        let (s_decl, s_ty) = alloc_empty_struct(&fcu, struct_name);
        let ptr_s = fcu
            .pool
            .intern_term(ThreadId::MAIN, &TermKey::Pointer(s_ty));
        let imp_decl = alloc_decl(
            &fcu,
            DeclKind::Impl,
            &format!("impl_PosOut_{struct_name}"),
            ContractBoundary::Public,
            DeclFlags::empty(),
            OptDeclId::NONE,
        );
        let m_decl = alloc_decl(
            &fcu,
            DeclKind::Function,
            "get_pos",
            ContractBoundary::Public,
            DeclFlags::empty(),
            OptDeclId::some(imp_decl),
        );
        publish_fn_sig(&fcu, m_decl, &[ptr_s], TermId::I32, SafetyLevel::Verified);
        fcu.decls.contracts.publish(
            m_decl.0,
            ContractData {
                preconditions: ExtraSlice::EMPTY,
                postconditions: if with_ge0_ensures {
                    post_word
                } else {
                    ExtraSlice::EMPTY
                },
                decreases: ExtraSlice::EMPTY,
                outcomes: ExtraSlice::EMPTY,
                safety_level: SafetyLevel::Verified,
                boundary: ContractBoundary::Public,
            },
        );
        fcu.decls.impls.publish(
            imp_decl.0,
            ImplHeaderData {
                trait_decl: pos_trait,
                subject: s_ty,
                type_params: ExtraSlice::EMPTY,
                clauses: ExtraSlice::EMPTY,
                phase: ImplPhase::Runtime,
                named_impl: OptSymId::NONE,
                assoc_recipes: ExtraSlice::EMPTY,
                methods: fcu.pool.alloc_extra(ThreadId::MAIN, &[m_decl.0]),
            },
        );
        let mut bucket = fcu
            .impl_index
            .lookup_bucket(pos_trait, TypeHeadKey::nominal(s_decl));
        bucket.push(imp_decl);
        fcu.impl_index
            .publish_bucket(pos_trait, TypeHeadKey::nominal(s_decl), bucket);

        let mut b = new_builder(m_decl, BodySafety::Verified, BodyBoundary::Public);
        let sym_self = fcu.pool.intern_sym(ThreadId::MAIN, "self");
        let _loc_self = b.push_param(tr(ptr_s), OptSymId::some(sym_self), false);
        if with_ge0_ensures {
            let sym_res = fcu.pool.intern_sym(ThreadId::MAIN, "result");
            let loc_res = b.push_local(LocalMeta::new(
                tr(TermId::I32),
                OptSymId::some(sym_res),
                LocalFlags::empty(),
                0,
            ));
            let r = b.emit_local(loc_res, tr(TermId::I32), SPAN);
            let zero = b.emit_lit_i64(0, tr(TermId::I32), SPAN);
            let ge = b.emit_int_binary(IntegerOp::GreaterEqual, r, zero, tr(TermId::BOOL), SPAN);
            b.set_postconditions(&[ge]);
        }
        let val = b.emit_lit_i64(ret_const, tr(TermId::I32), SPAN);
        publish_body(&fcu, m_decl, b.finish(val));
        m_decl
    };

    // Sub-case A (Repro A `so0158b`): impl omits `ensures` and returns `-5` -> E7504!
    {
        let m = make_impl("BadNeg", -5, false);
        let mut pt = fcu.per_thread(ThreadId::MAIN);
        assert!(verify_unit(&mut pt, VerifyKey::Decl(m), &provider).is_err());
        assert!(
            diag_codes(&fcu, m).contains(&diag_code::UNPROVEN_PREDICATE),
            "expected E7504 when impl omits ensures and returns -5, got {:?}",
            diag_codes(&fcu, m)
        );
    }

    // Sub-case B (Repro B `so0158d`): impl weakens `ensures` to `result >= 0` and returns `0` -> E7504!
    {
        let m = make_impl("BadZero", 0, true);
        let mut pt = fcu.per_thread(ThreadId::MAIN);
        assert!(verify_unit(&mut pt, VerifyKey::Decl(m), &provider).is_err());
        assert!(
            diag_codes(&fcu, m).contains(&diag_code::UNPROVEN_PREDICATE),
            "expected E7504 when impl weakens ensures to >= 0 and returns 0, got {:?}",
            diag_codes(&fcu, m)
        );
    }

    // Sub-case C (Positive): impl returns `42` (satisfies trait `ensures result > 0`) -> PASSES!
    {
        let m = make_impl("GoodPos", 42, true);
        let mut pt = fcu.per_thread(ThreadId::MAIN);
        verify_unit(&mut pt, VerifyKey::Decl(m), &provider)
            .expect("impl returning 42 satisfies trait `ensures result > 0` and MUST pass");
    }
}

#[test]
fn issue_0161_impl_method_verifies_relational_trait_ensures_against_params() {
    let fcu = Fcu::new(1);
    let provider = FcuVerifyProvider::new();

    // `trait IncOp { verified fn inc(*self, x: i32) -> result: i32 where requires x < 100 and ensures result > x; }`
    let inc_trait = alloc_decl(
        &fcu,
        DeclKind::Trait,
        "IncOp",
        ContractBoundary::Public,
        DeclFlags::empty(),
        OptDeclId::NONE,
    );
    let dyn_inc = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::TraitObject {
            interface: inc_trait,
            args: &[],
        },
    );
    let ptr_dyn_inc = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Pointer(dyn_inc));

    let trait_inc = alloc_decl(
        &fcu,
        DeclKind::Function,
        "inc",
        ContractBoundary::TraitMethod,
        DeclFlags::empty(),
        OptDeclId::some(inc_trait),
    );
    publish_fn_sig(
        &fcu,
        trait_inc,
        &[ptr_dyn_inc, TermId::I32],
        TermId::I32,
        SafetyLevel::Verified,
    );
    let word = fcu.pool.alloc_extra(ThreadId::MAIN, &[1]);
    fcu.decls.contracts.publish(
        trait_inc.0,
        ContractData {
            preconditions: word,
            postconditions: word,
            decreases: ExtraSlice::EMPTY,
            outcomes: ExtraSlice::EMPTY,
            safety_level: SafetyLevel::Verified,
            boundary: ContractBoundary::TraitMethod,
        },
    );
    fcu.decls.traits.publish(
        inc_trait.0,
        TraitHeaderData {
            self_param: TermId::ANY_TYPE,
            type_params: ExtraSlice::EMPTY,
            members: fcu.pool.alloc_extra(ThreadId::MAIN, &[trait_inc.0]),
            member_phases: ExtraSlice::EMPTY,
            super_capabilities: ExtraSlice::EMPTY,
        },
    );
    {
        let mut b = new_builder(trait_inc, BodySafety::Verified, BodyBoundary::TraitMethod);
        let sym_self = fcu.pool.intern_sym(ThreadId::MAIN, "self");
        let sym_x = fcu.pool.intern_sym(ThreadId::MAIN, "x");
        let sym_res = fcu.pool.intern_sym(ThreadId::MAIN, "result");
        let _loc_self = b.push_param(tr(ptr_dyn_inc), OptSymId::some(sym_self), false);
        let loc_x = b.push_param(tr(TermId::I32), OptSymId::some(sym_x), false);
        let loc_res = b.push_local(LocalMeta::new(
            tr(TermId::I32),
            OptSymId::some(sym_res),
            LocalFlags::empty(),
            0,
        ));
        let rx0 = b.emit_local(loc_x, tr(TermId::I32), SPAN);
        let hundred = b.emit_lit_i64(100, tr(TermId::I32), SPAN);
        let pre = b.emit_int_binary(IntegerOp::Less, rx0, hundred, tr(TermId::BOOL), SPAN);
        b.set_preconditions(&[pre]);
        let rr = b.emit_local(loc_res, tr(TermId::I32), SPAN);
        let rx1 = b.emit_local(loc_x, tr(TermId::I32), SPAN);
        let post = b.emit_int_binary(IntegerOp::Greater, rr, rx1, tr(TermId::BOOL), SPAN);
        b.set_postconditions(&[post]);
        publish_body(&fcu, trait_inc, b.finish(ExprId::NONE));
    }

    let make_inc_impl = |struct_name: &str, delta: i64| -> DeclId {
        let (s_decl, s_ty) = alloc_empty_struct(&fcu, struct_name);
        let ptr_s = fcu
            .pool
            .intern_term(ThreadId::MAIN, &TermKey::Pointer(s_ty));
        let imp_decl = alloc_decl(
            &fcu,
            DeclKind::Impl,
            &format!("impl_IncOp_{struct_name}"),
            ContractBoundary::Public,
            DeclFlags::empty(),
            OptDeclId::NONE,
        );
        let m_decl = alloc_decl(
            &fcu,
            DeclKind::Function,
            "inc",
            ContractBoundary::Public,
            DeclFlags::empty(),
            OptDeclId::some(imp_decl),
        );
        publish_fn_sig(
            &fcu,
            m_decl,
            &[ptr_s, TermId::I32],
            TermId::I32,
            SafetyLevel::Verified,
        );
        fcu.decls.contracts.publish(
            m_decl.0,
            ContractData {
                preconditions: word,
                postconditions: ExtraSlice::EMPTY,
                decreases: ExtraSlice::EMPTY,
                outcomes: ExtraSlice::EMPTY,
                safety_level: SafetyLevel::Verified,
                boundary: ContractBoundary::Public,
            },
        );
        fcu.decls.impls.publish(
            imp_decl.0,
            ImplHeaderData {
                trait_decl: inc_trait,
                subject: s_ty,
                type_params: ExtraSlice::EMPTY,
                clauses: ExtraSlice::EMPTY,
                phase: ImplPhase::Runtime,
                named_impl: OptSymId::NONE,
                assoc_recipes: ExtraSlice::EMPTY,
                methods: fcu.pool.alloc_extra(ThreadId::MAIN, &[m_decl.0]),
            },
        );
        let mut bucket = fcu
            .impl_index
            .lookup_bucket(inc_trait, TypeHeadKey::nominal(s_decl));
        bucket.push(imp_decl);
        fcu.impl_index
            .publish_bucket(inc_trait, TypeHeadKey::nominal(s_decl), bucket);

        let mut b = new_builder(m_decl, BodySafety::Verified, BodyBoundary::Public);
        let sym_self = fcu.pool.intern_sym(ThreadId::MAIN, "self");
        let sym_x = fcu.pool.intern_sym(ThreadId::MAIN, "x");
        let _loc_self = b.push_param(tr(ptr_s), OptSymId::some(sym_self), false);
        let loc_x = b.push_param(tr(TermId::I32), OptSymId::some(sym_x), false);
        let rx0 = b.emit_local(loc_x, tr(TermId::I32), SPAN);
        let hundred = b.emit_lit_i64(100, tr(TermId::I32), SPAN);
        let pre = b.emit_int_binary(IntegerOp::Less, rx0, hundred, tr(TermId::BOOL), SPAN);
        b.set_preconditions(&[pre]);
        let rx1 = b.emit_local(loc_x, tr(TermId::I32), SPAN);
        let d = b.emit_lit_i64(delta, tr(TermId::I32), SPAN);
        let sum = b.emit_int_binary(IntegerOp::Add, rx1, d, tr(TermId::I32), SPAN);
        publish_body(&fcu, m_decl, b.finish(sum));
        m_decl
    };

    // Sub-case A: `x + 0` violates relational trait `ensures result > x` -> E7504!
    {
        let m = make_inc_impl("BadNoInc", 0);
        let mut pt = fcu.per_thread(ThreadId::MAIN);
        assert!(verify_unit(&mut pt, VerifyKey::Decl(m), &provider).is_err());
        assert!(diag_codes(&fcu, m).contains(&diag_code::UNPROVEN_PREDICATE));
    }

    // Sub-case B: `x + 1` (under `requires x < 100`, overflow-free) satisfies `ensures result > x` -> PASSES!
    {
        let m = make_inc_impl("GoodInc", 1);
        let mut pt = fcu.per_thread(ThreadId::MAIN);
        verify_unit(&mut pt, VerifyKey::Decl(m), &provider)
            .expect("x + 1 under `requires x < 100` satisfies relational `ensures result > x`");
    }
}
