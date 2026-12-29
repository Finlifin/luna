//! Soundness regression tests for Wave 3–4 `fcu_verify` fixes:
//! - Issue 0073: protocol-based `AsCell` / `MemoryView` / `AsRange` view carrier classification
//!   (eliminating hardcoded `m.name == "Slice"` so `ArcRef`-like / `CStr`-like / custom `AsCell`
//!   views preserve `ViewDep`s across return, block escape, clone, and by-value consumption).
//! - Issue 0076: match-guard fallthrough state propagation across all three verifier passes
//!   (`affine_cleanup`, `memory_effects`, `flow_behavior`), plus rejecting moves of non-`Copy`
//!   pattern bindings inside match guards.
//! - Issue 0077: `memory_effects` short-circuit `And` / `Or` branching and joining so diverging
//!   or reassigning RHS expressions never leak `state.diverged` or phantom strong updates.

use std::sync::Arc;

use body_ir::{
    AnalUnitId, AtomicMemoryEffectKind, BodyIrBuilder, ContractBoundary as BodyBoundary, ExprId,
    FunctionPhase, IntegerOp, LocalFlags, LocalMeta, MatchArmRef, MatchPlanIdx, PatId,
    PatInlineLit, RawOp, ReachabilityEntry, SafetyLevel as BodySafety, SourceRange,
};
use fcu::decl_table::SignatureGuarantee;
use fcu::{
    AnalUnit, ContractBoundary, DeclAttrBits, DeclFlags, DeclId, DeclKind, DeclMeta, DeclSigData,
    ExtraSlice, Fcu, FileId, ModuleId, NominalHeaderData, NominalLayoutData, OptDeclId, OptSymId,
    OptTermId, PackageId, SafetyLevel, StableDefHash128, TermId, ThreadId, TypeHeadKey, TypeRef,
    VerifyFlags, VerifyKey,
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

fn register_trait_impl(fcu: &Fcu, trait_decl: DeclId, target_decl: DeclId, target_ty: TermId) {
    let imp_decl = alloc_decl(
        fcu,
        DeclKind::Impl,
        ModuleId(0),
        "impl",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    fcu.decls.impls.publish(
        imp_decl.0,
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
        TypeHeadKey::nominal(target_decl),
        vec![imp_decl],
    );
}

// ============================================================================
// Issue 0073 — Protocol-Based AsCell / MemoryView / AsRange View Classification
// ============================================================================

#[test]
fn issue_0073_ascell_raw_addr_view_rejects_return_escape_and_block_uaf() {
    let fcu = Fcu::new(1);
    let provider = FcuVerifyProvider::new();
    let mut pt = fcu.per_thread(ThreadId::MAIN);

    let as_cell_trait = alloc_trait(&fcu, "AsCell");
    let copy_trait = alloc_trait(&fcu, "Copy");
    let (arc_decl, arc_ty) = alloc_nominal_struct(&fcu, "FakeArc", &[("raw_addr", TermId::USIZE)]);
    // Struct is intentionally NOT named "Slice" and holds only `raw_addr: usize` (like `ArcRef<T>`).
    let (view_decl, view_ty) =
        alloc_nominal_struct(&fcu, "CustomArcRef", &[("raw_addr", TermId::USIZE)]);
    register_trait_impl(&fcu, as_cell_trait, view_decl, view_ty);
    register_trait_impl(&fcu, copy_trait, view_decl, view_ty);

    let ptr_arc_ty = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Pointer(arc_ty));
    let ptr_view_ty = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Pointer(view_ty));

    // `pub fn as_ref(self: *FakeArc) -> &self CustomArcRef { CustomArcRef { raw_addr: 0 } }`
    let as_ref_fn = alloc_fn_decl(
        &fcu,
        "as_ref",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    publish_fn_sig_with_guarantees(
        &fcu,
        as_ref_fn,
        &[ptr_arc_ty],
        view_ty,
        SafetyLevel::Safe,
        DeclAttrBits::empty(),
        &[SignatureGuarantee::Reach(0, &[])],
    );
    {
        let mut b = new_builder(as_ref_fn, BodySafety::Safe, BodyBoundary::Public);
        let p_self = b.push_param(tr(ptr_arc_ty), OptSymId::NONE, false);
        let reach_v = b.emit_local(p_self, tr(ptr_arc_ty), SPAN);
        b.set_result_reachability(&[ReachabilityEntry {
            view: reach_v,
            source: SPAN,
            success_only: false,
        }]);
        let z0 = b.emit_lit_i64(0, tr(TermId::USIZE), SPAN);
        let res = b.emit_record(view_decl, &[z0], tr(view_ty), SPAN);
        attach_body(&fcu, as_ref_fn, b.finish(res));
    }

    // `pub fn clone_view(self: *CustomArcRef) -> &self.* CustomArcRef { self.* }`
    let clone_fn = alloc_fn_decl(
        &fcu,
        "clone_view",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    publish_fn_sig_with_guarantees(
        &fcu,
        clone_fn,
        &[ptr_view_ty],
        view_ty,
        SafetyLevel::Safe,
        DeclAttrBits::empty(),
        &[SignatureGuarantee::ReachDeref(0, &[])],
    );
    {
        let mut b = new_builder(clone_fn, BodySafety::Safe, BodyBoundary::Public);
        let p_self = b.push_param(tr(ptr_view_ty), OptSymId::NONE, false);
        let reach_p = b.emit_local(p_self, tr(ptr_view_ty), SPAN);
        let reach_deref = b.emit_read_ptr(reach_p, tr(view_ty), SPAN);
        b.set_result_reachability(&[ReachabilityEntry {
            view: reach_deref,
            source: SPAN,
            success_only: false,
        }]);
        let p_rd = b.emit_local(p_self, tr(ptr_view_ty), SPAN);
        let deref = b.emit_read_ptr(p_rd, tr(view_ty), SPAN);
        attach_body(&fcu, clone_fn, b.finish(deref));
    }

    // `pub fn get_val(self: CustomArcRef) -> i32 { 42 }`
    let get_fn = alloc_fn_decl(
        &fcu,
        "get_val",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    publish_fn_sig(
        &fcu,
        get_fn,
        &[view_ty],
        TermId::I32,
        SafetyLevel::Safe,
        DeclAttrBits::empty(),
    );
    {
        let mut b = new_builder(get_fn, BodySafety::Safe, BodyBoundary::Public);
        let _p_self = b.push_param(tr(view_ty), OptSymId::NONE, false);
        let c42 = b.emit_lit_i64(42, tr(TermId::I32), SPAN);
        attach_body(&fcu, get_fn, b.finish(c42));
    }

    let as_ref_sig = fcu.decls.sigs.get(as_ref_fn.0).unwrap().sig;
    let clone_sig = fcu.decls.sigs.get(clone_fn.0).unwrap().sig;
    let get_sig = fcu.decls.sigs.get(get_fn.0).unwrap().sig;

    // 1. Direct return of `CustomArcRef` borrowing local `FakeArc` MUST fail with E7306!
    let ret_escape = alloc_fn_decl(
        &fcu,
        "return_local_ascell_view",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    publish_fn_sig(
        &fcu,
        ret_escape,
        &[],
        view_ty,
        SafetyLevel::Safe,
        DeclAttrBits::empty(),
    );
    {
        let mut b = new_builder(ret_escape, BodySafety::Safe, BodyBoundary::Public);
        let a_loc = b.push_local(LocalMeta::new(
            tr(arc_ty),
            OptSymId::NONE,
            LocalFlags::empty(),
            0,
        ));
        let z0 = b.emit_lit_i64(0, tr(TermId::USIZE), SPAN);
        let mk_a = b.emit_record(arc_decl, &[z0], tr(arc_ty), SPAN);
        let let_a = b.emit_let(a_loc, mk_a, tr(TermId::VOID), SPAN);
        let a_use = b.emit_local(a_loc, tr(arc_ty), SPAN);
        let a_ref = b.emit_address_of(a_use, tr(ptr_arc_ty), SPAN);
        let callee = b.emit_function(as_ref_fn, tr(as_ref_sig), SPAN);
        let call = b.emit_call_simple(callee, &[a_ref], tr(view_ty), SPAN);
        let root = b.emit_block(&[let_a], call, tr(view_ty), SPAN);
        attach_body(&fcu, ret_escape, b.finish(root));
    }
    let err_esc = verify_unit(&mut pt, VerifyKey::Decl(ret_escape), &provider)
        .expect_err("returning AsCell view referencing local FakeArc MUST fail E7306");
    assert_eq!(
        fcu.diags.get(err_esc).unwrap().code,
        Some(diag_code::LOCAL_ADDRESS_ESCAPE)
    );

    // 2. Block escape + clone (`DEREF_VALUE_PROVENANCE_FIELD`) + by-value `get_val(escaped)` MUST fail E7302!
    let block_uaf = alloc_fn_decl(
        &fcu,
        "block_escape_cloned_ascell_view",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    publish_fn_sig(
        &fcu,
        block_uaf,
        &[],
        TermId::I32,
        SafetyLevel::Safe,
        DeclAttrBits::empty(),
    );
    {
        let mut b = new_builder(block_uaf, BodySafety::Safe, BodyBoundary::Public);
        let escaped_loc = b.push_local(LocalMeta::new(
            tr(view_ty),
            OptSymId::NONE,
            LocalFlags::MUTABLE,
            0,
        ));
        let inner_a = b.push_local(LocalMeta::new(
            tr(arc_ty),
            OptSymId::NONE,
            LocalFlags::empty(),
            0,
        ));
        let inner_v = b.push_local(LocalMeta::new(
            tr(view_ty),
            OptSymId::NONE,
            LocalFlags::empty(),
            0,
        ));

        let z0 = b.emit_lit_i64(0, tr(TermId::USIZE), SPAN);
        let init_v = b.emit_record(view_decl, &[z0], tr(view_ty), SPAN);
        let let_esc = b.emit_let(escaped_loc, init_v, tr(TermId::VOID), SPAN);

        let z1 = b.emit_lit_i64(1, tr(TermId::USIZE), SPAN);
        let mk_a = b.emit_record(arc_decl, &[z1], tr(arc_ty), SPAN);
        let let_a = b.emit_let(inner_a, mk_a, tr(TermId::VOID), SPAN);
        let a_use = b.emit_local(inner_a, tr(arc_ty), SPAN);
        let a_ref = b.emit_address_of(a_use, tr(ptr_arc_ty), SPAN);
        let c_as_ref = b.emit_function(as_ref_fn, tr(as_ref_sig), SPAN);
        let v_call = b.emit_call_simple(c_as_ref, &[a_ref], tr(view_ty), SPAN);
        let let_v = b.emit_let(inner_v, v_call, tr(TermId::VOID), SPAN);
        let v_use = b.emit_local(inner_v, tr(view_ty), SPAN);
        let v_ref = b.emit_address_of(v_use, tr(ptr_view_ty), SPAN);
        let c_clone = b.emit_function(clone_fn, tr(clone_sig), SPAN);
        let cloned = b.emit_call_simple(c_clone, &[v_ref], tr(view_ty), SPAN);
        let assign_esc = b.emit_assign(escaped_loc, &[], cloned, tr(TermId::VOID), SPAN);
        let u_inner = b.emit_unit(tr(TermId::UNIT), SPAN);
        let inner_blk = b.emit_block(&[let_a, let_v, assign_esc], u_inner, tr(TermId::UNIT), SPAN);

        let esc_use = b.emit_local(escaped_loc, tr(view_ty), SPAN);
        let c_get = b.emit_function(get_fn, tr(get_sig), SPAN);
        let get_call = b.emit_call_simple(c_get, &[esc_use], tr(TermId::I32), SPAN);
        let root = b.emit_block(&[let_esc, inner_blk], get_call, tr(TermId::I32), SPAN);
        attach_body(&fcu, block_uaf, b.finish(root));
    }
    let err_uaf = verify_unit(&mut pt, VerifyKey::Decl(block_uaf), &provider)
        .expect_err("using cloned AsCell view after owner block exits MUST fail E7302");
    assert_eq!(
        fcu.diags.get(err_uaf).unwrap().code,
        Some(diag_code::USE_AFTER_KILL)
    );
}

#[test]
fn issue_0073_plain_struct_named_slice_without_ascell_not_hardcoded() {
    let fcu = Fcu::new(1);
    let provider = FcuVerifyProvider::new();
    let mut pt = fcu.per_thread(ThreadId::MAIN);

    // Plain value struct literally named "Slice", with NO AsCell / MemoryView / AsRange impl.
    let (fake_slice_decl, fake_slice_ty) =
        alloc_nominal_struct(&fcu, "Slice", &[("tag", TermId::I32)]);
    let ptr_i32 = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Pointer(TermId::I32));

    // `pub fn make_tag(p: *i32) -> Slice { Slice { tag: p.* } }`
    let make_tag = alloc_fn_decl(
        &fcu,
        "make_tag",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    publish_fn_sig(
        &fcu,
        make_tag,
        &[ptr_i32],
        fake_slice_ty,
        SafetyLevel::Safe,
        DeclAttrBits::empty(),
    );
    {
        let mut b = new_builder(make_tag, BodySafety::Safe, BodyBoundary::Public);
        let p0 = b.push_param(tr(ptr_i32), OptSymId::NONE, false);
        let p_use = b.emit_local(p0, tr(ptr_i32), SPAN);
        let rd = b.emit_read_ptr(p_use, tr(TermId::I32), SPAN);
        let rec = b.emit_record(fake_slice_decl, &[rd], tr(fake_slice_ty), SPAN);
        attach_body(&fcu, make_tag, b.finish(rec));
    }
    let make_tag_sig = fcu.decls.sigs.get(make_tag.0).unwrap().sig;

    // Caller passes `&local` and returns the plain `Slice { tag: i32 }`: must succeed cleanly!
    let caller = alloc_fn_decl(
        &fcu,
        "return_plain_slice_named_value",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    publish_fn_sig(
        &fcu,
        caller,
        &[],
        fake_slice_ty,
        SafetyLevel::Safe,
        DeclAttrBits::empty(),
    );
    {
        let mut b = new_builder(caller, BodySafety::Safe, BodyBoundary::Public);
        let x_loc = b.push_local(LocalMeta::new(
            tr(TermId::I32),
            OptSymId::NONE,
            LocalFlags::empty(),
            0,
        ));
        let c7 = b.emit_lit_i64(7, tr(TermId::I32), SPAN);
        let let_x = b.emit_let(x_loc, c7, tr(TermId::VOID), SPAN);
        let x_use = b.emit_local(x_loc, tr(TermId::I32), SPAN);
        let x_ref = b.emit_address_of(x_use, tr(ptr_i32), SPAN);
        let callee = b.emit_function(make_tag, tr(make_tag_sig), SPAN);
        let call = b.emit_call_simple(callee, &[x_ref], tr(fake_slice_ty), SPAN);
        let root = b.emit_block(&[let_x], call, tr(fake_slice_ty), SPAN);
        attach_body(&fcu, caller, b.finish(root));
    }
    verify_unit(&mut pt, VerifyKey::Decl(caller), &provider).expect(
        "plain struct named Slice without AsCell/MemoryView/AsRange must NOT be treated as a view",
    );
}

// ============================================================================
// Issue 0076 — Match-Guard Fallthrough Across All Three Verifier Passes
// ============================================================================

#[test]
fn issue_0076_affine_match_guard_fallthrough_rejects_outer_drop_and_linear_moves() {
    let mut fcu = Fcu::new(1);
    let drop_trait = alloc_trait(&fcu, "Drop");
    let linear_trait = alloc_trait(&fcu, "Linear");
    fcu.protocols.drop_trait = Some(drop_trait);
    fcu.protocols.linear_trait = Some(linear_trait);

    let (tracked_decl, tracked_ty) = alloc_nominal_struct(&fcu, "Tracked", &[("id", TermId::I32)]);
    register_trait_impl(&fcu, drop_trait, tracked_decl, tracked_ty);

    let (ticket_decl, ticket_ty) = alloc_nominal_struct(&fcu, "Ticket", &[("val", TermId::I32)]);
    register_trait_impl(&fcu, linear_trait, ticket_decl, ticket_ty);

    // `fn consume_tracked(t: Tracked) -> bool { false }`
    let consume_tracked = alloc_fn_decl(
        &fcu,
        "consume_tracked",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    publish_fn_sig(
        &fcu,
        consume_tracked,
        &[tracked_ty],
        TermId::BOOL,
        SafetyLevel::Safe,
        DeclAttrBits::empty(),
    );
    {
        let mut b = new_builder(consume_tracked, BodySafety::Safe, BodyBoundary::Public);
        let _p = b.push_param(tr(tracked_ty), OptSymId::NONE, false);
        let f_lit = b.emit_lit_bool(false, tr(TermId::BOOL), SPAN);
        attach_body(&fcu, consume_tracked, b.finish(f_lit));
    }
    let consume_tracked_sig = fcu.decls.sigs.get(consume_tracked.0).unwrap().sig;

    // `fn spend_ticket(t: Ticket) -> bool { false }` (signature-only consumer)
    let spend_ticket = alloc_fn_decl(
        &fcu,
        "spend_ticket",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    publish_fn_sig(
        &fcu,
        spend_ticket,
        &[ticket_ty],
        TermId::BOOL,
        SafetyLevel::Safe,
        DeclAttrBits::empty(),
    );
    let spend_ticket_sig = fcu.decls.sigs.get(spend_ticket.0).unwrap().sig;

    let provider = FcuVerifyProvider::new();
    let mut pt = fcu.per_thread(ThreadId::MAIN);

    // 1. Outer Drop local moved in arm 0 guard, then moved again in arm 1 -> E7401/E7402!
    let drop_repro = alloc_fn_decl(
        &fcu,
        "match_guard_outer_drop_double_move",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    publish_fn_sig(
        &fcu,
        drop_repro,
        &[TermId::I32],
        TermId::I32,
        SafetyLevel::Safe,
        DeclAttrBits::empty(),
    );
    {
        let mut b = new_builder(drop_repro, BodySafety::Safe, BodyBoundary::Public);
        let p_k = b.push_param(tr(TermId::I32), OptSymId::NONE, false);
        let t_loc = b.push_local(LocalMeta::new(
            tr(tracked_ty),
            OptSymId::NONE,
            LocalFlags::empty(),
            0,
        ));
        let c7 = b.emit_lit_i64(7, tr(TermId::I32), SPAN);
        let mk_t = b.emit_record(tracked_decl, &[c7], tr(tracked_ty), SPAN);
        let let_t = b.emit_let(t_loc, mk_t, tr(TermId::VOID), SPAN);

        let k_use = b.emit_local(p_k, tr(TermId::I32), SPAN);
        let pat_one = b.pat_lit_inline(PatInlineLit::I32(1), SPAN);
        let t_g = b.emit_local(t_loc, tr(tracked_ty), SPAN);
        let c_cons1 = b.emit_function(consume_tracked, tr(consume_tracked_sig), SPAN);
        let guard0 = b.emit_call_simple(c_cons1, &[t_g], tr(TermId::BOOL), SPAN);
        let body0 = b.emit_lit_i64(10, tr(TermId::I32), SPAN);

        let pat_wild = b.pat_wild(SPAN);
        let t_a1 = b.emit_local(t_loc, tr(tracked_ty), SPAN);
        let c_cons2 = b.emit_function(consume_tracked, tr(consume_tracked_sig), SPAN);
        let call2 = b.emit_call_simple(c_cons2, &[t_a1], tr(TermId::BOOL), SPAN);
        let disc2 = b.emit_discard(call2, tr(TermId::VOID), SPAN);
        let c20 = b.emit_lit_i64(20, tr(TermId::I32), SPAN);
        let body1 = b.emit_block(&[disc2], c20, tr(TermId::I32), SPAN);

        let m = b.emit_match(
            k_use,
            MatchPlanIdx::NONE,
            &[
                MatchArmRef {
                    pattern: pat_one,
                    guard: guard0,
                    body: body0,
                },
                MatchArmRef {
                    pattern: pat_wild,
                    guard: ExprId::NONE,
                    body: body1,
                },
            ],
            tr(TermId::I32),
            SPAN,
        );
        let root = b.emit_block(&[let_t], m, tr(TermId::I32), SPAN);
        attach_body(&fcu, drop_repro, b.finish(root));
    }
    let err_drop = verify_unit(&mut pt, VerifyKey::Decl(drop_repro), &provider)
        .expect_err("outer Drop local moved in arm 0 guard and reused in arm 1 MUST fail");
    let code_drop = fcu.diags.get(err_drop).unwrap().code;
    assert!(
        code_drop == Some(diag_code::USE_AFTER_MOVE) || code_drop == Some(diag_code::DOUBLE_MOVE),
        "expected E7401/E7402, got {code_drop:?}"
    );

    // 2. Outer Linear local consumed in arm 0 guard, then consumed again in arm 1 -> E7401/E7402!
    let lin_repro = alloc_fn_decl(
        &fcu,
        "match_guard_outer_linear_double_consume",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    publish_fn_sig(
        &fcu,
        lin_repro,
        &[TermId::I32],
        TermId::I32,
        SafetyLevel::Safe,
        DeclAttrBits::empty(),
    );
    {
        let mut b = new_builder(lin_repro, BodySafety::Safe, BodyBoundary::Public);
        let p_k = b.push_param(tr(TermId::I32), OptSymId::NONE, false);
        let tok_loc = b.push_local(LocalMeta::new(
            tr(ticket_ty),
            OptSymId::NONE,
            LocalFlags::empty(),
            0,
        ));
        let c42 = b.emit_lit_i64(42, tr(TermId::I32), SPAN);
        let mk_tok = b.emit_record(ticket_decl, &[c42], tr(ticket_ty), SPAN);
        let let_tok = b.emit_let(tok_loc, mk_tok, tr(TermId::VOID), SPAN);

        let k_use = b.emit_local(p_k, tr(TermId::I32), SPAN);
        let pat_one = b.pat_lit_inline(PatInlineLit::I32(1), SPAN);
        let tok_g = b.emit_local(tok_loc, tr(ticket_ty), SPAN);
        let c_sp1 = b.emit_function(spend_ticket, tr(spend_ticket_sig), SPAN);
        let guard0 = b.emit_call_simple(c_sp1, &[tok_g], tr(TermId::BOOL), SPAN);
        let body0 = b.emit_lit_i64(0, tr(TermId::I32), SPAN);

        let pat_wild = b.pat_wild(SPAN);
        let tok_a1 = b.emit_local(tok_loc, tr(ticket_ty), SPAN);
        let c_sp2 = b.emit_function(spend_ticket, tr(spend_ticket_sig), SPAN);
        let call2 = b.emit_call_simple(c_sp2, &[tok_a1], tr(TermId::BOOL), SPAN);
        let disc2 = b.emit_discard(call2, tr(TermId::VOID), SPAN);
        let c1 = b.emit_lit_i64(1, tr(TermId::I32), SPAN);
        let body1 = b.emit_block(&[disc2], c1, tr(TermId::I32), SPAN);

        let m = b.emit_match(
            k_use,
            MatchPlanIdx::NONE,
            &[
                MatchArmRef {
                    pattern: pat_one,
                    guard: guard0,
                    body: body0,
                },
                MatchArmRef {
                    pattern: pat_wild,
                    guard: ExprId::NONE,
                    body: body1,
                },
            ],
            tr(TermId::I32),
            SPAN,
        );
        let root = b.emit_block(&[let_tok], m, tr(TermId::I32), SPAN);
        attach_body(&fcu, lin_repro, b.finish(root));
    }
    let err_lin = verify_unit(&mut pt, VerifyKey::Decl(lin_repro), &provider)
        .expect_err("outer Linear local consumed in arm 0 guard and again in arm 1 MUST fail");
    let code_lin = fcu.diags.get(err_lin).unwrap().code;
    assert!(
        code_lin == Some(diag_code::USE_AFTER_MOVE) || code_lin == Some(diag_code::DOUBLE_MOVE),
        "expected E7401/E7402, got {code_lin:?}"
    );
}

#[test]
fn issue_0076_affine_scrutinee_pattern_binding_guard_move_vs_borrow() {
    let mut fcu = Fcu::new(1);
    let drop_trait = alloc_trait(&fcu, "Drop");
    fcu.protocols.drop_trait = Some(drop_trait);

    let (owned_decl, owned_ty) = alloc_nominal_struct(&fcu, "OwnedBuf", &[("ptr", TermId::USIZE)]);
    register_trait_impl(&fcu, drop_trait, owned_decl, owned_ty);
    let opt_owned_ty = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Optional(owned_ty));
    let ptr_owned_ty = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Pointer(owned_ty));

    let drop_and_fail = alloc_fn_decl(
        &fcu,
        "drop_and_fail",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    publish_fn_sig(
        &fcu,
        drop_and_fail,
        &[owned_ty],
        TermId::BOOL,
        SafetyLevel::Safe,
        DeclAttrBits::empty(),
    );
    let drop_and_fail_sig = fcu.decls.sigs.get(drop_and_fail.0).unwrap().sig;

    let peek_and_fail = alloc_fn_decl(
        &fcu,
        "peek_and_fail",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC | DeclFlags::IS_PURE,
    );
    publish_fn_sig(
        &fcu,
        peek_and_fail,
        &[ptr_owned_ty],
        TermId::BOOL,
        SafetyLevel::Safe,
        DeclAttrBits::PURITY_P4,
    );
    let peek_and_fail_sig = fcu.decls.sigs.get(peek_and_fail.0).unwrap().sig;

    let provider = FcuVerifyProvider::new();
    let mut pt = fcu.per_thread(ThreadId::MAIN);

    // 1. Negative: `opt match { x? if drop_and_fail(x) => 0, y? => { drop_and_fail(y); 1 }, null => 2 }`
    //    MUST fail E7401 because non-Copy pattern binding `x` is moved inside a match guard!
    let bad_scrut = alloc_fn_decl(
        &fcu,
        "scrutinee_guard_move_bad",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    publish_fn_sig(
        &fcu,
        bad_scrut,
        &[opt_owned_ty],
        TermId::I32,
        SafetyLevel::Safe,
        DeclAttrBits::empty(),
    );
    {
        let mut b = new_builder(bad_scrut, BodySafety::Safe, BodyBoundary::Public);
        let p_opt = b.push_param(tr(opt_owned_ty), OptSymId::NONE, false);
        let x_loc = b.push_local(LocalMeta::new(
            tr(owned_ty),
            OptSymId::NONE,
            LocalFlags::empty(),
            0,
        ));
        let y_loc = b.push_local(LocalMeta::new(
            tr(owned_ty),
            OptSymId::NONE,
            LocalFlags::empty(),
            0,
        ));

        let opt_use = b.emit_local(p_opt, tr(opt_owned_ty), SPAN);
        let pat_x_bind = b.pat_binding(x_loc, PatId::NONE, SPAN);
        let pat_x = b.pat_optional_present(pat_x_bind, SPAN);
        let x_g = b.emit_local(x_loc, tr(owned_ty), SPAN);
        let c_df = b.emit_function(drop_and_fail, tr(drop_and_fail_sig), SPAN);
        let guard0 = b.emit_call_simple(c_df, &[x_g], tr(TermId::BOOL), SPAN);
        let body0 = b.emit_lit_i64(0, tr(TermId::I32), SPAN);

        let pat_y_bind = b.pat_binding(y_loc, PatId::NONE, SPAN);
        let pat_y = b.pat_optional_present(pat_y_bind, SPAN);
        let y_u = b.emit_local(y_loc, tr(owned_ty), SPAN);
        let c_df2 = b.emit_function(drop_and_fail, tr(drop_and_fail_sig), SPAN);
        let call_y = b.emit_call_simple(c_df2, &[y_u], tr(TermId::BOOL), SPAN);
        let disc_y = b.emit_discard(call_y, tr(TermId::VOID), SPAN);
        let c1 = b.emit_lit_i64(1, tr(TermId::I32), SPAN);
        let body1 = b.emit_block(&[disc_y], c1, tr(TermId::I32), SPAN);

        let pat_null = b.pat_optional_absent(SPAN);
        let body2 = b.emit_lit_i64(2, tr(TermId::I32), SPAN);

        let m = b.emit_match(
            opt_use,
            MatchPlanIdx::NONE,
            &[
                MatchArmRef {
                    pattern: pat_x,
                    guard: guard0,
                    body: body0,
                },
                MatchArmRef {
                    pattern: pat_y,
                    guard: ExprId::NONE,
                    body: body1,
                },
                MatchArmRef {
                    pattern: pat_null,
                    guard: ExprId::NONE,
                    body: body2,
                },
            ],
            tr(TermId::I32),
            SPAN,
        );
        attach_body(&fcu, bad_scrut, b.finish(m));
    }
    let err_bad = verify_unit(&mut pt, VerifyKey::Decl(bad_scrut), &provider)
        .expect_err("moving non-Copy pattern binding inside match guard MUST fail E7401");
    assert_eq!(
        fcu.diags.get(err_bad).unwrap().code,
        Some(diag_code::USE_AFTER_MOVE)
    );

    // 2. Positive control: `opt match { x? if peek_and_fail(x.ref) => { drop_and_fail(x); 0 }, y? => { drop_and_fail(y); 1 }, null => 2 }`
    //    MUST pass cleanly because `x` is only borrowed in the guard, never moved!
    let ok_scrut = alloc_fn_decl(
        &fcu,
        "scrutinee_guard_borrow_ok",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    publish_fn_sig(
        &fcu,
        ok_scrut,
        &[opt_owned_ty],
        TermId::I32,
        SafetyLevel::Safe,
        DeclAttrBits::empty(),
    );
    {
        let mut b = new_builder(ok_scrut, BodySafety::Safe, BodyBoundary::Public);
        let p_opt = b.push_param(tr(opt_owned_ty), OptSymId::NONE, false);
        let x_loc = b.push_local(LocalMeta::new(
            tr(owned_ty),
            OptSymId::NONE,
            LocalFlags::empty(),
            0,
        ));
        let y_loc = b.push_local(LocalMeta::new(
            tr(owned_ty),
            OptSymId::NONE,
            LocalFlags::empty(),
            0,
        ));

        let opt_use = b.emit_local(p_opt, tr(opt_owned_ty), SPAN);
        let pat_x_bind = b.pat_binding(x_loc, PatId::NONE, SPAN);
        let pat_x = b.pat_optional_present(pat_x_bind, SPAN);
        let x_g = b.emit_local(x_loc, tr(owned_ty), SPAN);
        let x_ref = b.emit_address_of(x_g, tr(ptr_owned_ty), SPAN);
        let c_pk = b.emit_function(peek_and_fail, tr(peek_and_fail_sig), SPAN);
        let guard0 = b.emit_call_simple(c_pk, &[x_ref], tr(TermId::BOOL), SPAN);
        let x_b = b.emit_local(x_loc, tr(owned_ty), SPAN);
        let c_df1 = b.emit_function(drop_and_fail, tr(drop_and_fail_sig), SPAN);
        let call_x = b.emit_call_simple(c_df1, &[x_b], tr(TermId::BOOL), SPAN);
        let disc_x = b.emit_discard(call_x, tr(TermId::VOID), SPAN);
        let c0 = b.emit_lit_i64(0, tr(TermId::I32), SPAN);
        let body0 = b.emit_block(&[disc_x], c0, tr(TermId::I32), SPAN);

        let pat_y_bind = b.pat_binding(y_loc, PatId::NONE, SPAN);
        let pat_y = b.pat_optional_present(pat_y_bind, SPAN);
        let y_u = b.emit_local(y_loc, tr(owned_ty), SPAN);
        let c_df2 = b.emit_function(drop_and_fail, tr(drop_and_fail_sig), SPAN);
        let call_y = b.emit_call_simple(c_df2, &[y_u], tr(TermId::BOOL), SPAN);
        let disc_y = b.emit_discard(call_y, tr(TermId::VOID), SPAN);
        let c1 = b.emit_lit_i64(1, tr(TermId::I32), SPAN);
        let body1 = b.emit_block(&[disc_y], c1, tr(TermId::I32), SPAN);

        let pat_null = b.pat_optional_absent(SPAN);
        let body2 = b.emit_lit_i64(2, tr(TermId::I32), SPAN);

        let m = b.emit_match(
            opt_use,
            MatchPlanIdx::NONE,
            &[
                MatchArmRef {
                    pattern: pat_x,
                    guard: guard0,
                    body: body0,
                },
                MatchArmRef {
                    pattern: pat_y,
                    guard: ExprId::NONE,
                    body: body1,
                },
                MatchArmRef {
                    pattern: pat_null,
                    guard: ExprId::NONE,
                    body: body2,
                },
            ],
            tr(TermId::I32),
            SPAN,
        );
        attach_body(&fcu, ok_scrut, b.finish(m));
    }
    verify_unit(&mut pt, VerifyKey::Decl(ok_scrut), &provider)
        .expect("borrowing non-Copy pattern binding in match guard must remain valid");
}

#[test]
fn issue_0076_memory_effects_guard_kill_propagates_to_later_arm() {
    let fcu = Fcu::new(1);
    let provider = FcuVerifyProvider::new();
    let mut pt = fcu.per_thread(ThreadId::MAIN);

    let ptr_i32 = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Pointer(TermId::I32));

    // `fn kill_and_fail(p: *i32) -> bool { kill(p); false }`
    let kill_fn = alloc_fn_decl(
        &fcu,
        "kill_and_fail",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    publish_fn_sig(
        &fcu,
        kill_fn,
        &[ptr_i32],
        TermId::BOOL,
        SafetyLevel::Safe,
        DeclAttrBits::empty(),
    );
    {
        let mut b = new_builder(kill_fn, BodySafety::Safe, BodyBoundary::Private);
        let p0 = b.push_param(tr(ptr_i32), OptSymId::NONE, false);
        let p_k = b.emit_local(p0, tr(ptr_i32), SPAN);
        let kill_e = b.emit_mem_effect_atomic(
            AtomicMemoryEffectKind::Kill,
            p_k,
            ExprId::NONE,
            tr(TermId::MEMORY_EFFECT),
            SPAN,
        );
        let f_lit = b.emit_lit_bool(false, tr(TermId::BOOL), SPAN);
        let root = b.emit_block(&[kill_e], f_lit, tr(TermId::BOOL), SPAN);
        attach_body(&fcu, kill_fn, b.finish(root));
    }
    let kill_sig = fcu.decls.sigs.get(kill_fn.0).unwrap().sig;

    // `fn guard_kill_uaf(k: i32, p: *i32) -> i32 { k match { 1 if kill_and_fail(p) => 0, _ => p.* } }`
    // MUST fail E7302 because arm 0's guard kills `p` before falling through to arm 1!
    let caller = alloc_fn_decl(
        &fcu,
        "guard_kill_uaf",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    publish_fn_sig(
        &fcu,
        caller,
        &[TermId::I32, ptr_i32],
        TermId::I32,
        SafetyLevel::Safe,
        DeclAttrBits::empty(),
    );
    {
        let mut b = new_builder(caller, BodySafety::Safe, BodyBoundary::Private);
        let p_k = b.push_param(tr(TermId::I32), OptSymId::NONE, false);
        let p_ptr = b.push_param(tr(ptr_i32), OptSymId::NONE, false);

        let k_use = b.emit_local(p_k, tr(TermId::I32), SPAN);
        let pat_one = b.pat_lit_inline(PatInlineLit::I32(1), SPAN);
        let p_g = b.emit_local(p_ptr, tr(ptr_i32), SPAN);
        let c_kill = b.emit_function(kill_fn, tr(kill_sig), SPAN);
        let guard0 = b.emit_call_simple(c_kill, &[p_g], tr(TermId::BOOL), SPAN);
        let body0 = b.emit_lit_i64(0, tr(TermId::I32), SPAN);

        let pat_wild = b.pat_wild(SPAN);
        let p_r = b.emit_local(p_ptr, tr(ptr_i32), SPAN);
        let body1 = b.emit_read_ptr(p_r, tr(TermId::I32), SPAN);

        let m = b.emit_match(
            k_use,
            MatchPlanIdx::NONE,
            &[
                MatchArmRef {
                    pattern: pat_one,
                    guard: guard0,
                    body: body0,
                },
                MatchArmRef {
                    pattern: pat_wild,
                    guard: ExprId::NONE,
                    body: body1,
                },
            ],
            tr(TermId::I32),
            SPAN,
        );
        attach_body(&fcu, caller, b.finish(m));
    }
    let err = verify_unit(&mut pt, VerifyKey::Decl(caller), &provider)
        .expect_err("view killed in arm 0 guard and read in arm 1 MUST fail E7302");
    assert_eq!(
        fcu.diags.get(err).unwrap().code,
        Some(diag_code::USE_AFTER_KILL)
    );
}

#[test]
fn issue_0076_flow_behavior_guard_mutation_invalidates_divisor_and_pure_irrefutable_refines() {
    let fcu = Fcu::new(1);
    let provider = FcuVerifyProvider::new();
    let mut pt = fcu.per_thread(ThreadId::MAIN);

    // 1. Negative: `verified fn` where arm 0 guard mutates `d = 0` and returns `false`,
    //    then arm 1 divides `100 / d` -> MUST fail E7503 (UNPROVEN_PREDICATE)!
    let bad_div = alloc_fn_decl(
        &fcu,
        "match_guard_mutate_divisor_verified",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    publish_fn_sig(
        &fcu,
        bad_div,
        &[TermId::I32],
        TermId::I32,
        SafetyLevel::Verified,
        DeclAttrBits::empty(),
    );
    {
        let mut b = new_builder(bad_div, BodySafety::Verified, BodyBoundary::Public);
        let p_k = b.push_param(tr(TermId::I32), OptSymId::NONE, false);
        let d_loc = b.push_local(LocalMeta::new(
            tr(TermId::I32),
            OptSymId::NONE,
            LocalFlags::MUTABLE,
            0,
        ));
        let c10 = b.emit_lit_i64(10, tr(TermId::I32), SPAN);
        let let_d = b.emit_let(d_loc, c10, tr(TermId::VOID), SPAN);

        let k_use = b.emit_local(p_k, tr(TermId::I32), SPAN);
        let pat_one = b.pat_lit_inline(PatInlineLit::I32(1), SPAN);
        let c0 = b.emit_lit_i64(0, tr(TermId::I32), SPAN);
        let set_d0 = b.emit_assign(d_loc, &[], c0, tr(TermId::VOID), SPAN);
        let f_lit = b.emit_lit_bool(false, tr(TermId::BOOL), SPAN);
        let guard0 = b.emit_block(&[set_d0], f_lit, tr(TermId::BOOL), SPAN);
        let body0 = b.emit_lit_i64(0, tr(TermId::I32), SPAN);

        let pat_wild = b.pat_wild(SPAN);
        let c100 = b.emit_lit_i64(100, tr(TermId::I32), SPAN);
        let d_use = b.emit_local(d_loc, tr(TermId::I32), SPAN);
        let body1 = b.emit_int_binary(IntegerOp::DivideTrunc, c100, d_use, tr(TermId::I32), SPAN);

        let m = b.emit_match(
            k_use,
            MatchPlanIdx::NONE,
            &[
                MatchArmRef {
                    pattern: pat_one,
                    guard: guard0,
                    body: body0,
                },
                MatchArmRef {
                    pattern: pat_wild,
                    guard: ExprId::NONE,
                    body: body1,
                },
            ],
            tr(TermId::I32),
            SPAN,
        );
        let root = b.emit_block(&[let_d], m, tr(TermId::I32), SPAN);
        attach_body(&fcu, bad_div, b.finish(root));
    }
    let err = verify_unit(&mut pt, VerifyKey::Decl(bad_div), &provider)
        .expect_err("divisor zeroed in arm 0 guard MUST fail in verified fn");
    assert_eq!(
        fcu.diags.get(err).unwrap().code,
        Some(diag_code::UNPROVEN_DIV_BY_ZERO)
    );

    // 2. Positive control: `verified fn` with pure irrefutable arm `_ if d == 0 => 0, _ => 100 / d`
    //    MUST succeed with `NO_TRAP_OR_UNWIND` (dividend `100 != INT_MIN` and `d != 0` proven on fallthrough)!
    let good_div = alloc_fn_decl(
        &fcu,
        "match_guard_pure_irrefutable_refines",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    publish_fn_sig(
        &fcu,
        good_div,
        &[TermId::I32],
        TermId::I32,
        SafetyLevel::Verified,
        DeclAttrBits::empty(),
    );
    {
        let mut b = new_builder(good_div, BodySafety::Verified, BodyBoundary::Public);
        let p_d = b.push_param(tr(TermId::I32), OptSymId::NONE, false);

        let d_scrut = b.emit_local(p_d, tr(TermId::I32), SPAN);
        let pat_w0 = b.pat_wild(SPAN);
        let d_g = b.emit_local(p_d, tr(TermId::I32), SPAN);
        let c0 = b.emit_lit_i64(0, tr(TermId::I32), SPAN);
        let guard0 = b.emit_int_binary(IntegerOp::Equal, d_g, c0, tr(TermId::BOOL), SPAN);
        let body0 = b.emit_lit_i64(0, tr(TermId::I32), SPAN);

        let pat_w1 = b.pat_wild(SPAN);
        let c100 = b.emit_lit_i64(100, tr(TermId::I32), SPAN);
        let d_use = b.emit_local(p_d, tr(TermId::I32), SPAN);
        let body1 = b.emit_int_binary(IntegerOp::DivideTrunc, c100, d_use, tr(TermId::I32), SPAN);

        let m = b.emit_match(
            d_scrut,
            MatchPlanIdx::NONE,
            &[
                MatchArmRef {
                    pattern: pat_w0,
                    guard: guard0,
                    body: body0,
                },
                MatchArmRef {
                    pattern: pat_w1,
                    guard: ExprId::NONE,
                    body: body1,
                },
            ],
            tr(TermId::I32),
            SPAN,
        );
        attach_body(&fcu, good_div, b.finish(m));
    }
    let sid = verify_unit(&mut pt, VerifyKey::Decl(good_div), &provider)
        .expect("pure irrefutable guard `d == 0` should refine `d != 0` in arm 1");
    assert!(
        fcu.summaries
            .get(sid)
            .unwrap()
            .flags
            .contains(VerifyFlags::NO_TRAP_OR_UNWIND)
    );
}

// ============================================================================
// Issue 0077 — `memory_effects` Short-Circuit `And` / `Or` Soundness
// ============================================================================

#[test]
fn issue_0077_shortcircuit_and_or_diverging_rhs_preserves_escape_check() {
    let fcu = Fcu::new(1);
    let provider = FcuVerifyProvider::new();
    let mut pt = fcu.per_thread(ThreadId::MAIN);

    let ptr_i32 = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Pointer(TermId::I32));

    for (name, op) in [
        ("shortcircuit_and_diverge_escape", RawOp::AND),
        ("shortcircuit_or_diverge_escape", RawOp::OR),
    ] {
        // `fn f(flag: bool, fallback: *i32) -> &fallback *i32 { let _ = flag (and|or) { return fallback; }; var local: i32 = 42; local.ref }`
        let decl = alloc_fn_decl(&fcu, name, ContractBoundary::Public, DeclFlags::IS_PUBLIC);
        publish_fn_sig(
            &fcu,
            decl,
            &[TermId::BOOL, ptr_i32],
            ptr_i32,
            SafetyLevel::Safe,
            DeclAttrBits::empty(),
        );
        let mut b = new_builder(decl, BodySafety::Safe, BodyBoundary::Public);
        let p_flag = b.push_param(tr(TermId::BOOL), OptSymId::NONE, false);
        let p_fb = b.push_param(tr(ptr_i32), OptSymId::NONE, false);
        let reach_fb = b.emit_local(p_fb, tr(ptr_i32), SPAN);
        b.set_result_reachability(&[ReachabilityEntry {
            view: reach_fb,
            source: SPAN,
            success_only: false,
        }]);
        let local_x = b.push_local(LocalMeta::new(
            tr(TermId::I32),
            OptSymId::NONE,
            LocalFlags::MUTABLE,
            0,
        ));

        let lhs = b.emit_local(p_flag, tr(TermId::BOOL), SPAN);
        let fb_val = b.emit_local(p_fb, tr(ptr_i32), SPAN);
        let rhs_ret = b.emit_return(fb_val, tr(TermId::NEVER), SPAN);
        let sc = b.emit_binary(op, lhs, rhs_ret, tr(TermId::BOOL), SPAN);
        let disc_sc = b.emit_discard(sc, tr(TermId::VOID), SPAN);

        let c42 = b.emit_lit_i64(42, tr(TermId::I32), SPAN);
        let let_x = b.emit_let(local_x, c42, tr(TermId::VOID), SPAN);
        let x_use = b.emit_local(local_x, tr(TermId::I32), SPAN);
        let x_ref = b.emit_address_of(x_use, tr(ptr_i32), SPAN);
        let root = b.emit_block(&[disc_sc, let_x], x_ref, tr(ptr_i32), SPAN);
        attach_body(&fcu, decl, b.finish(root));

        let err = verify_unit(&mut pt, VerifyKey::Decl(decl), &provider)
            .expect_err("short-circuit and/or with diverging RHS MUST NOT disable E7306");
        assert_eq!(
            fcu.diags.get(err).unwrap().code,
            Some(diag_code::LOCAL_ADDRESS_ESCAPE),
            "case {name} expected E7306"
        );
    }
}

#[test]
fn issue_0077_shortcircuit_and_rhs_reassign_does_not_erase_dead_dep() {
    let fcu = Fcu::new(1);
    let provider = FcuVerifyProvider::new();
    let mut pt = fcu.per_thread(ThreadId::MAIN);

    let ptr_i32 = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Pointer(TermId::I32));

    // `fn f(flag: bool) -> i32 {
    //     var safe = 1;
    //     var p = safe.ref;
    //     do {
    //         var dead = 2;
    //         p = dead.ref;
    //         let _ = flag and do { p = safe.ref; true };
    //     };
    //     p.*
    // }`
    // When `flag == false`, RHS never runs, so `p` STILL points to `dead` after the block -> MUST fail E7302!
    let decl = alloc_fn_decl(
        &fcu,
        "shortcircuit_and_phantom_strong_update",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    publish_fn_sig(
        &fcu,
        decl,
        &[TermId::BOOL],
        TermId::I32,
        SafetyLevel::Safe,
        DeclAttrBits::empty(),
    );
    {
        let mut b = new_builder(decl, BodySafety::Safe, BodyBoundary::Public);
        let p_flag = b.push_param(tr(TermId::BOOL), OptSymId::NONE, false);
        let safe_loc = b.push_local(LocalMeta::new(
            tr(TermId::I32),
            OptSymId::NONE,
            LocalFlags::MUTABLE,
            0,
        ));
        let p_loc = b.push_local(LocalMeta::new(
            tr(ptr_i32),
            OptSymId::NONE,
            LocalFlags::MUTABLE,
            0,
        ));
        let dead_loc = b.push_local(LocalMeta::new(
            tr(TermId::I32),
            OptSymId::NONE,
            LocalFlags::MUTABLE,
            0,
        ));

        let c1 = b.emit_lit_i64(1, tr(TermId::I32), SPAN);
        let let_safe = b.emit_let(safe_loc, c1, tr(TermId::VOID), SPAN);
        let safe_u1 = b.emit_local(safe_loc, tr(TermId::I32), SPAN);
        let safe_ref1 = b.emit_address_of(safe_u1, tr(ptr_i32), SPAN);
        let let_p = b.emit_let(p_loc, safe_ref1, tr(TermId::VOID), SPAN);

        let c2 = b.emit_lit_i64(2, tr(TermId::I32), SPAN);
        let let_dead = b.emit_let(dead_loc, c2, tr(TermId::VOID), SPAN);
        let dead_u = b.emit_local(dead_loc, tr(TermId::I32), SPAN);
        let dead_ref = b.emit_address_of(dead_u, tr(ptr_i32), SPAN);
        let assign_dead = b.emit_assign(p_loc, &[], dead_ref, tr(TermId::VOID), SPAN);

        let lhs = b.emit_local(p_flag, tr(TermId::BOOL), SPAN);
        let safe_u2 = b.emit_local(safe_loc, tr(TermId::I32), SPAN);
        let safe_ref2 = b.emit_address_of(safe_u2, tr(ptr_i32), SPAN);
        let assign_safe = b.emit_assign(p_loc, &[], safe_ref2, tr(TermId::VOID), SPAN);
        let t_lit = b.emit_lit_bool(true, tr(TermId::BOOL), SPAN);
        let rhs_blk = b.emit_block(&[assign_safe], t_lit, tr(TermId::BOOL), SPAN);
        let sc = b.emit_binary(RawOp::AND, lhs, rhs_blk, tr(TermId::BOOL), SPAN);
        let disc_sc = b.emit_discard(sc, tr(TermId::VOID), SPAN);
        let u_inner = b.emit_unit(tr(TermId::UNIT), SPAN);
        let inner_blk = b.emit_block(
            &[let_dead, assign_dead, disc_sc],
            u_inner,
            tr(TermId::UNIT),
            SPAN,
        );

        let p_u = b.emit_local(p_loc, tr(ptr_i32), SPAN);
        let rd = b.emit_read_ptr(p_u, tr(TermId::I32), SPAN);
        let root = b.emit_block(&[let_safe, let_p, inner_blk], rd, tr(TermId::I32), SPAN);
        attach_body(&fcu, decl, b.finish(root));
    }

    let err = verify_unit(&mut pt, VerifyKey::Decl(decl), &provider).expect_err(
        "short-circuit `and` RHS reassignment MUST NOT erase dead dep (must fail E7302)",
    );
    assert_eq!(
        fcu.diags.get(err).unwrap().code,
        Some(diag_code::USE_AFTER_KILL)
    );
}
