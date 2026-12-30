//! Comprehensive unit & multi-threaded integration tests for `fcu_verify` (`FnVerify`).
//!
//! Covers:
//! 1. Affine `Once` moves, use-after-move / double-move rejection, move-while-borrowed,
//!    scope-released borrows, partial field moves, conditional moves + dynamic drop flags,
//!    and loop move rules (`E7401`–`E7408`).
//! 2. Two-graph memory effects propagation across private helpers, local storage hiding,
//!    P4 `pure fn` vs `system()` rejection (direct, transitive private, and implicit `Drop`),
//!    explicit `outcomes` upper bounds, `separated(a, b)` LLVM `noalias` certification,
//!    `&r T` reachability tracking, local address escape, use-after-kill, enum `LayoutStable`
//!    invalidation, and strict public/interface signature isolation (`E7301`–`E7308`).
//! 3. Flow / check-elision (`flow_elisions` bitset), bounded stack estimation (`stack_bytes` /
//!    `StackBoundKind`), O(1) gated text provenance, error vs effect row separation, and
//!    128-bit `flurry_hash::Sha256` `summary_hash` verification.
//! 4. Local Tarjan SCC fixed-point on mutually recursive private functions (`f <-> g`)
//!    under both 1 and 8 threads (zero deadlock, `TERMINATES = false`, converged effects).
//! 5. Streaming `BodyIr` drop test verifying `BodyIrBudget::in_flight_bytes()` drops to 0
//!    after `check_mode = true` verifies 100 functions in parallel across 8 threads, with
//!    100% bit-identical `FnVerificationSummary` hashes for `threads = 1` vs `threads = 8`!

use std::sync::Arc;

use body_ir::{
    AnalUnitId, AtomicMemoryEffectKind, BodyFlags, BodyIrBuilder, ContractBoundary as BodyBoundary,
    ExprId, FunctionPhase, IntegerOp, LocalFlags, LocalMeta, MatchArmRef, MatchPlanIdx,
    PredicateKind, ReachabilityEntry, SafetyLevel as BodySafety, SourceRange,
};
use fcu::{
    AnalUnit, ContractBoundary, DeclAttrBits, DeclFlags, DeclId, DeclKind, DeclMeta, DeclSigData,
    ExtraSlice, Fcu, FileId, MemoryEffect, ModuleId, NominalHeaderData, NominalLayoutData,
    OptDeclId, OptSymId, OptTermId, PackageId, PurityTier, SafetyLevel, StableDefHash128,
    StackBoundKind, TermId, ThreadId, TypeRef, VerifyFlags, VerifyKey, WeightedUnit,
};
use fcu_verify::{
    CleanupAction, FcuVerifyProvider, FlowElisionBitset, FootprintKind, FootprintRootKind,
    PointerParamAttrs, ReachSourceKind, SeparatedPair, VerifyExecutor, compute_summary_hash_sha256,
    decode_cleanup_plan, decode_footprint, decode_param_contracts, decode_reachability,
    decode_text_regions, diag_code, verify_unit,
};
use semantic_pool::{EffectOpRef, ParamSpec, Sort, TermKey};

const SPAN: SourceRange = SourceRange { start: 1, end: 10 };

fn tr(ty: TermId) -> TypeRef {
    TypeRef::from_closed(ty)
}

fn alloc_fn_decl(
    fcu: &Fcu,
    module: ModuleId,
    name: &str,
    boundary: ContractBoundary,
    flags: DeclFlags,
) -> DeclId {
    let sym = fcu.pool.intern_sym(ThreadId::MAIN, name);
    fcu.decls.alloc_static_decl(DeclMeta {
        pkg: PackageId(0),
        kind: DeclKind::Function,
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

fn alloc_nominal_type(fcu: &Fcu, kind: DeclKind, name: &str, size_bytes: u64) -> (DeclId, TermId) {
    let sym = fcu.pool.intern_sym(ThreadId::MAIN, name);
    let decl = fcu.decls.alloc_static_decl(DeclMeta {
        pkg: PackageId(0),
        kind,
        boundary: ContractBoundary::Public,
        file: FileId(0),
        module: ModuleId(0),
        flags: DeclFlags::IS_PUBLIC,
        hir_item: 0,
        name: sym,
        parent: OptDeclId::NONE,
        stable_hash: StableDefHash128::ZERO,
    });
    fcu.decls.nominals.publish(
        decl.0,
        NominalHeaderData {
            kind,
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
            size_bytes,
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

fn intern_ptr(fcu: &Fcu, inner: TermId) -> TermId {
    fcu.pool
        .intern_term(ThreadId::MAIN, &TermKey::Pointer(inner))
}

fn attach_body(fcu: &Fcu, decl: DeclId, body: body_ir::BodyIr) {
    let handle = fcu.body_store.insert(Arc::new(body));
    fcu.decls.bodies.set(decl.0, handle);
}

fn body_boundary(b: ContractBoundary) -> BodyBoundary {
    match b {
        ContractBoundary::Private => BodyBoundary::Private,
        ContractBoundary::Public => BodyBoundary::Public,
        ContractBoundary::CaseDef => BodyBoundary::CaseDef,
        ContractBoundary::TraitMethod => BodyBoundary::TraitMethod,
    }
}

fn new_builder(decl: DeclId, boundary: ContractBoundary) -> BodyIrBuilder {
    BodyIrBuilder::new(
        AnalUnitId(AnalUnit::fn_verify(VerifyKey::Decl(decl)).pack_u64()),
        decl,
        FunctionPhase::Runtime,
        BodySafety::Safe,
        body_boundary(boundary),
        SPAN,
    )
}

// ============================================================================
// 1. Affine `Once`, Move / Borrow Checking & `CleanupPlan` Tests
// ============================================================================

#[test]
fn affine_single_move_succeeds_and_double_move_rejected() {
    let fcu = Fcu::new(1);
    let mut provider = FcuVerifyProvider::new();
    let (_, owned_ty) = alloc_nominal_type(&fcu, DeclKind::Struct, "OwnedHandle", 16);
    provider.mark_affine_drop(owned_ty);

    // Case A: valid single move (`let y = x; y`) -> zero drop sites on `x` (moved), succeeds!
    let ok_fn = alloc_fn_decl(
        &fcu,
        ModuleId(0),
        "ok_move",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    let mut b = new_builder(ok_fn, ContractBoundary::Private);
    let p_x = b.push_param(tr(owned_ty), OptSymId::NONE, false);
    let l_y = b.push_local(LocalMeta::new(
        tr(owned_ty),
        OptSymId::NONE,
        LocalFlags::empty(),
        1,
    ));
    let use_x = b.emit_local(p_x, tr(owned_ty), SPAN);
    let let_y = b.emit_let(l_y, use_x, tr(TermId::UNIT), SPAN);
    let ret_y = b.emit_local(l_y, tr(owned_ty), SPAN);
    let root = b.emit_block(&[let_y], ret_y, tr(owned_ty), SPAN);
    attach_body(&fcu, ok_fn, b.finish(root));

    let mut pt = fcu.per_thread(ThreadId::MAIN);
    let sid = verify_unit(&mut pt, VerifyKey::Decl(ok_fn), &provider).expect("valid affine move");
    let summary = fcu.summaries.get(sid).expect("summary exists");
    assert!(summary.flags.contains(VerifyFlags::AFFINE_ONCE_VERIFIED));
    let cleanup = decode_cleanup_plan(fcu.summaries.extra_slice(summary.cleanup_sites));
    assert!(
        cleanup.sites.is_empty(),
        "both x and y were moved out, so no cleanup sites needed"
    );

    // Case B: double-move (`let y = x; let z = x;`) -> rejected with E7402 DOUBLE_MOVE!
    let bad_fn = alloc_fn_decl(
        &fcu,
        ModuleId(0),
        "bad_double_move",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    let mut b = new_builder(bad_fn, ContractBoundary::Private);
    let p_x = b.push_param(tr(owned_ty), OptSymId::NONE, false);
    let l_y = b.push_local(LocalMeta::new(
        tr(owned_ty),
        OptSymId::NONE,
        LocalFlags::empty(),
        1,
    ));
    let l_z = b.push_local(LocalMeta::new(
        tr(owned_ty),
        OptSymId::NONE,
        LocalFlags::empty(),
        1,
    ));
    let move1 = b.emit_local(p_x, tr(owned_ty), SPAN);
    let let_y = b.emit_let(l_y, move1, tr(TermId::UNIT), SPAN);
    let move2 = b.emit_local(p_x, tr(owned_ty), SourceRange { start: 20, end: 25 });
    let let_z = b.emit_let(l_z, move2, tr(TermId::UNIT), SPAN);
    let unit = b.emit_unit(tr(TermId::UNIT), SPAN);
    let root = b.emit_block(&[let_y, let_z], unit, tr(TermId::UNIT), SPAN);
    attach_body(&fcu, bad_fn, b.finish(root));

    let err_diag = verify_unit(&mut pt, VerifyKey::Decl(bad_fn), &provider)
        .expect_err("double-move must be rejected");
    let diag = fcu.diags.get(err_diag).expect("diagnostic recorded");
    assert_eq!(diag.code, Some(diag_code::DOUBLE_MOVE));
}

#[test]
fn move_while_borrowed_rejected_and_post_scope_move_accepted() {
    let fcu = Fcu::new(1);
    let mut provider = FcuVerifyProvider::new();
    let (_, owned_ty) = alloc_nominal_type(&fcu, DeclKind::Struct, "Buf", 24);
    let ptr_owned = intern_ptr(&fcu, owned_ty);
    provider.mark_affine_drop(owned_ty);

    // Case A: `let p = x.ref; let y = x;` -> rejected with E7403 MOVE_WHILE_BORROWED!
    let bad_fn = alloc_fn_decl(
        &fcu,
        ModuleId(0),
        "move_while_borrowed",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    let mut b = new_builder(bad_fn, ContractBoundary::Private);
    let p_x = b.push_param(tr(owned_ty), OptSymId::NONE, false);
    let l_p = b.push_local(LocalMeta::new(
        tr(ptr_owned),
        OptSymId::NONE,
        LocalFlags::empty(),
        1,
    ));
    let l_y = b.push_local(LocalMeta::new(
        tr(owned_ty),
        OptSymId::NONE,
        LocalFlags::empty(),
        1,
    ));
    let x_ref_inner = b.emit_local(p_x, tr(owned_ty), SPAN);
    let addr = b.emit_address_of(x_ref_inner, tr(ptr_owned), SPAN);
    let let_p = b.emit_let(l_p, addr, tr(TermId::UNIT), SPAN);
    let move_x = b.emit_local(p_x, tr(owned_ty), SPAN);
    let let_y = b.emit_let(l_y, move_x, tr(TermId::UNIT), SPAN);
    let unit = b.emit_unit(tr(TermId::UNIT), SPAN);
    let root = b.emit_block(&[let_p, let_y], unit, tr(TermId::UNIT), SPAN);
    attach_body(&fcu, bad_fn, b.finish(root));

    let mut pt = fcu.per_thread(ThreadId::MAIN);
    let err = verify_unit(&mut pt, VerifyKey::Decl(bad_fn), &provider)
        .expect_err("move while borrowed must fail");
    assert_eq!(
        fcu.diags.get(err).unwrap().code,
        Some(diag_code::MOVE_WHILE_BORROWED)
    );

    // Case B: `{ let p = x.ref; }; let y = x; y` -> inner block ends borrow, move succeeds!
    let ok_fn = alloc_fn_decl(
        &fcu,
        ModuleId(0),
        "move_after_borrow_scope",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    let mut b = new_builder(ok_fn, ContractBoundary::Private);
    let p_x = b.push_param(tr(owned_ty), OptSymId::NONE, false);
    let l_p = b.push_local(LocalMeta::new(
        tr(ptr_owned),
        OptSymId::NONE,
        LocalFlags::empty(),
        2,
    ));
    let l_y = b.push_local(LocalMeta::new(
        tr(owned_ty),
        OptSymId::NONE,
        LocalFlags::empty(),
        1,
    ));
    let x_inner = b.emit_local(p_x, tr(owned_ty), SPAN);
    let addr = b.emit_address_of(x_inner, tr(ptr_owned), SPAN);
    let let_p = b.emit_let(l_p, addr, tr(TermId::UNIT), SPAN);
    let u1 = b.emit_unit(tr(TermId::UNIT), SPAN);
    let inner_blk = b.emit_block(&[let_p], u1, tr(TermId::UNIT), SPAN);
    let move_x = b.emit_local(p_x, tr(owned_ty), SPAN);
    let let_y = b.emit_let(l_y, move_x, tr(TermId::UNIT), SPAN);
    let ret_y = b.emit_local(l_y, tr(owned_ty), SPAN);
    let root = b.emit_block(&[inner_blk, let_y], ret_y, tr(owned_ty), SPAN);
    attach_body(&fcu, ok_fn, b.finish(root));

    verify_unit(&mut pt, VerifyKey::Decl(ok_fn), &provider)
        .expect("moving after borrow scope ends must succeed");
}

#[test]
fn conditional_move_emits_drop_flags_and_conditional_cleanup_site() {
    let fcu = Fcu::new(1);
    let mut provider = FcuVerifyProvider::new();
    let (_, res_ty) = alloc_nominal_type(&fcu, DeclKind::Struct, "FileHandle", 8);
    provider.mark_affine_drop(res_ty);

    // `fn cond_drop(flag: bool, h: FileHandle) { if flag { let _taken = h; }; () }`
    // `h` is moved ONLY on the `then` branch -> must emit SetDropFlag + ClearDropFlag + DropConditional!
    let decl = alloc_fn_decl(
        &fcu,
        ModuleId(0),
        "cond_drop",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    let mut b = new_builder(decl, ContractBoundary::Private);
    let p_flag = b.push_param(tr(TermId::BOOL), OptSymId::NONE, false);
    let p_h = b.push_param(tr(res_ty), OptSymId::NONE, false);
    let l_taken = b.push_local(LocalMeta::new(
        tr(res_ty),
        OptSymId::NONE,
        LocalFlags::empty(),
        2,
    ));

    let cond = b.emit_local(p_flag, tr(TermId::BOOL), SPAN);
    let h_val = b.emit_local(p_h, tr(res_ty), SPAN);
    let let_taken = b.emit_let(l_taken, h_val, tr(TermId::UNIT), SPAN);
    let u_then = b.emit_unit(tr(TermId::UNIT), SPAN);
    let then_blk = b.emit_block(&[let_taken], u_then, tr(TermId::UNIT), SPAN);
    let else_blk = b.emit_unit(tr(TermId::UNIT), SPAN);
    let if_expr = b.emit_if(cond, then_blk, else_blk, tr(TermId::UNIT), SPAN);
    let u_end = b.emit_unit(tr(TermId::UNIT), SPAN);
    let root = b.emit_block(&[if_expr], u_end, tr(TermId::UNIT), SPAN);
    attach_body(&fcu, decl, b.finish(root));

    let mut pt = fcu.per_thread(ThreadId::MAIN);
    let sid = verify_unit(&mut pt, VerifyKey::Decl(decl), &provider)
        .expect("conditional move is valid with dynamic drop flag");
    let summary = fcu.summaries.get(sid).unwrap();
    assert!(summary.flags.contains(VerifyFlags::AFFINE_ONCE_VERIFIED));
    assert!(summary.flags.contains(VerifyFlags::NEEDS_DROP_GLUE));

    let plan = decode_cleanup_plan(fcu.summaries.extra_slice(summary.cleanup_sites));
    assert!(
        plan.sites
            .iter()
            .any(|s| s.local == p_h && s.action == CleanupAction::SetDropFlag),
        "expected SetDropFlag for conditionally moved param p_h, got {:?}",
        plan.sites
    );
    assert!(
        plan.sites
            .iter()
            .any(|s| s.local == p_h && s.action == CleanupAction::ClearDropFlag),
        "expected ClearDropFlag for conditionally moved param p_h, got {:?}",
        plan.sites
    );
    assert!(
        plan.sites
            .iter()
            .any(|s| s.local == p_h && s.action == CleanupAction::DropConditional),
        "expected DropConditional at scope exit for p_h, got {:?}",
        plan.sites
    );
    assert!(plan.drop_glue_roots.contains(&res_ty));
}

#[test]
fn loop_move_without_reinit_rejected_and_partial_field_move_tracked() {
    let fcu = Fcu::new(1);
    let mut provider = FcuVerifyProvider::new();
    let (_, item_ty) = alloc_nominal_type(&fcu, DeclKind::Struct, "AffineItem", 16);
    let (_, pair_ty) = alloc_nominal_type(&fcu, DeclKind::Struct, "AffinePair", 32);
    provider.mark_affine_drop(item_ty);
    provider.mark_affine_drop(pair_ty);

    // Case A: moving outer affine local inside a loop without reinitializing -> E7406 LOOP_MOVE_VIOLATION!
    let loop_bad = alloc_fn_decl(
        &fcu,
        ModuleId(0),
        "loop_move_bad",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    let mut b = new_builder(loop_bad, ContractBoundary::Private);
    let p_x = b.push_param(tr(item_ty), OptSymId::NONE, false);
    let l_lbl = b.push_local(LocalMeta::new(
        tr(TermId::UNIT),
        OptSymId::NONE,
        LocalFlags::LOOP_LABEL,
        0,
    ));
    let l_tmp = b.push_local(LocalMeta::new(
        tr(item_ty),
        OptSymId::NONE,
        LocalFlags::empty(),
        2,
    ));
    let x_use = b.emit_local(p_x, tr(item_ty), SPAN);
    let let_tmp = b.emit_let(l_tmp, x_use, tr(TermId::UNIT), SPAN);
    let u = b.emit_unit(tr(TermId::UNIT), SPAN);
    let body = b.emit_block(&[let_tmp], u, tr(TermId::UNIT), SPAN);
    let lp = b.emit_loop(l_lbl, body, tr(TermId::UNIT), SPAN);
    attach_body(&fcu, loop_bad, b.finish(lp));

    let mut pt = fcu.per_thread(ThreadId::MAIN);
    let err = verify_unit(&mut pt, VerifyKey::Decl(loop_bad), &provider)
        .expect_err("loop move without reinit must fail");
    assert_eq!(
        fcu.diags.get(err).unwrap().code,
        Some(diag_code::LOOP_MOVE_VIOLATION)
    );

    // Case B: partial field move (`let a = pair.0;`) emits `DropPartialField` on exit;
    // subsequent whole-pair use rejected with E7408!
    let partial_ok = alloc_fn_decl(
        &fcu,
        ModuleId(0),
        "partial_ok",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    let mut b = new_builder(partial_ok, ContractBoundary::Private);
    let p_pair = b.push_param(tr(pair_ty), OptSymId::NONE, false);
    let l_a = b.push_local(LocalMeta::new(
        tr(item_ty),
        OptSymId::NONE,
        LocalFlags::empty(),
        1,
    ));
    let pair_expr = b.emit_local(p_pair, tr(pair_ty), SPAN);
    let f0 = b.emit_field(pair_expr, OptDeclId::NONE, 0, tr(item_ty), SPAN);
    let let_a = b.emit_let(l_a, f0, tr(TermId::UNIT), SPAN);
    let ret_a = b.emit_local(l_a, tr(item_ty), SPAN);
    let root = b.emit_block(&[let_a], ret_a, tr(item_ty), SPAN);
    attach_body(&fcu, partial_ok, b.finish(root));

    let sid = verify_unit(&mut pt, VerifyKey::Decl(partial_ok), &provider)
        .expect("partial field move with remaining fields dropped must succeed");
    let plan = decode_cleanup_plan(
        fcu.summaries
            .extra_slice(fcu.summaries.get(sid).unwrap().cleanup_sites),
    );
    assert!(
        plan.sites
            .iter()
            .any(|s| s.local == p_pair && s.action == CleanupAction::DropPartialField),
        "expected DropPartialField for partially moved pair"
    );

    let partial_bad = alloc_fn_decl(
        &fcu,
        ModuleId(0),
        "partial_bad",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    let mut b = new_builder(partial_bad, ContractBoundary::Private);
    let p_pair = b.push_param(tr(pair_ty), OptSymId::NONE, false);
    let l_a = b.push_local(LocalMeta::new(
        tr(item_ty),
        OptSymId::NONE,
        LocalFlags::empty(),
        1,
    ));
    let pair_e1 = b.emit_local(p_pair, tr(pair_ty), SPAN);
    let f0 = b.emit_field(pair_e1, OptDeclId::NONE, 0, tr(item_ty), SPAN);
    let let_a = b.emit_let(l_a, f0, tr(TermId::UNIT), SPAN);
    let whole_use = b.emit_local(p_pair, tr(pair_ty), SPAN);
    let root = b.emit_block(&[let_a], whole_use, tr(pair_ty), SPAN);
    attach_body(&fcu, partial_bad, b.finish(root));

    let err2 = verify_unit(&mut pt, VerifyKey::Decl(partial_bad), &provider)
        .expect_err("using whole struct after partial field move must fail");
    assert_eq!(
        fcu.diags.get(err2).unwrap().code,
        Some(diag_code::PARTIAL_MOVE_USE)
    );
}

// ============================================================================
// 2. Two-Graph Memory Effects, Reachability `&r T`, `separated` & Boundaries
// ============================================================================

#[test]
fn private_helper_memory_effect_propagation_and_local_hiding() {
    let fcu = Fcu::new(1);
    let provider = FcuVerifyProvider::new();
    let ptr_i32 = intern_ptr(&fcu, TermId::I32);

    // Private helper: `fn write_param(p: *i32) { p.* = 42; }` -> ArgMemReadWrite
    let helper = alloc_fn_decl(
        &fcu,
        ModuleId(0),
        "write_param",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    let mut b = new_builder(helper, ContractBoundary::Private);
    let p0 = b.push_param(tr(ptr_i32), OptSymId::NONE, false);
    let p_expr = b.emit_local(p0, tr(ptr_i32), SPAN);
    let val = b.emit_lit_i64(42, tr(TermId::I32), SPAN);
    let wr = b.emit_write_ptr(p_expr, val, tr(TermId::UNIT), SPAN);
    attach_body(&fcu, helper, b.finish(wr));

    // Caller 1: forwards param `q` to `write_param(q)` -> inherits `ArgMemReadWrite` & Write(Param 0)!
    let caller_ext = alloc_fn_decl(
        &fcu,
        ModuleId(0),
        "caller_ext",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    let mut b = new_builder(caller_ext, ContractBoundary::Private);
    let q0 = b.push_param(tr(ptr_i32), OptSymId::NONE, false);
    let callee = b.emit_function(helper, tr(TermId::UNIT), SPAN);
    let q_expr = b.emit_local(q0, tr(ptr_i32), SPAN);
    let call = b.emit_call_simple(callee, &[q_expr], tr(TermId::UNIT), SPAN);
    attach_body(&fcu, caller_ext, b.finish(call));

    // Caller 2: passes `local.ref` to `write_param(local.ref)` -> local write hidden (`MemoryEffect::None`)!
    let caller_local = alloc_fn_decl(
        &fcu,
        ModuleId(0),
        "caller_local",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    let mut b = new_builder(caller_local, ContractBoundary::Private);
    let l_num = b.push_local(LocalMeta::new(
        tr(TermId::I32),
        OptSymId::NONE,
        LocalFlags::MUTABLE,
        1,
    ));
    let init = b.emit_lit_i64(1, tr(TermId::I32), SPAN);
    let let_num = b.emit_let(l_num, init, tr(TermId::UNIT), SPAN);
    let num_ref = b.emit_local(l_num, tr(TermId::I32), SPAN);
    let addr = b.emit_address_of(num_ref, tr(ptr_i32), SPAN);
    let callee = b.emit_function(helper, tr(TermId::UNIT), SPAN);
    let call = b.emit_call_simple(callee, &[addr], tr(TermId::UNIT), SPAN);
    let res = b.emit_local(l_num, tr(TermId::I32), SPAN);
    let root = b.emit_block(&[let_num, call], res, tr(TermId::I32), SPAN);
    attach_body(&fcu, caller_local, b.finish(root));

    let mut pt = fcu.per_thread(ThreadId::MAIN);
    let sid_ext = verify_unit(&mut pt, VerifyKey::Decl(caller_ext), &provider).unwrap();
    let s_ext = fcu.summaries.get(sid_ext).unwrap();
    assert_eq!(s_ext.memory_effect_enum(), MemoryEffect::ArgMemReadWrite);
    let fp_ext = decode_footprint(fcu.summaries.extra_slice(s_ext.footprint));
    assert!(fp_ext.iter().any(|e| e.kind == FootprintKind::Write
        && e.root_kind == FootprintRootKind::Param
        && e.slot == 0));

    let sid_loc = verify_unit(&mut pt, VerifyKey::Decl(caller_local), &provider).unwrap();
    let s_loc = fcu.summaries.get(sid_loc).unwrap();
    assert_eq!(s_loc.memory_effect_enum(), MemoryEffect::None);
    assert!(decode_footprint(fcu.summaries.extra_slice(s_loc.footprint)).is_empty());
}

#[test]
fn pure_fn_performing_system_rejected_and_separated_certifies_noalias() {
    let fcu = Fcu::new(1);
    let provider = FcuVerifyProvider::new();
    let ptr_i32 = intern_ptr(&fcu, TermId::I32);

    // Case A: `pure fn bad_pure()` invoking `system()` -> rejected with E7501 PURE_VIOLATION!
    let bad_pure = alloc_fn_decl(
        &fcu,
        ModuleId(0),
        "bad_pure",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC | DeclFlags::IS_PURE,
    );
    let mut b = new_builder(bad_pure, ContractBoundary::Public);
    b.header.flags |= BodyFlags::PURE;
    let sys_op = b.emit_mem_effect_atomic(
        AtomicMemoryEffectKind::System,
        ExprId::NONE,
        ExprId::NONE,
        tr(TermId::MEMORY_EFFECT),
        SPAN,
    );
    let u = b.emit_unit(tr(TermId::UNIT), SPAN);
    let root = b.emit_block(&[sys_op], u, tr(TermId::UNIT), SPAN);
    attach_body(&fcu, bad_pure, b.finish(root));

    let mut pt = fcu.per_thread(ThreadId::MAIN);
    let err = verify_unit(&mut pt, VerifyKey::Decl(bad_pure), &provider)
        .expect_err("pure fn performing system() must be rejected");
    assert_eq!(
        fcu.diags.get(err).unwrap().code,
        Some(diag_code::PURE_VIOLATION)
    );

    // Case B: `fn copy_val(src: *i32, dst: *i32) where requires separated(src, dst)` ->
    // certifies `SeparatedPair(0, 1)`, `NOALIAS` on both params, `READONLY` on param 0, `WRITEONLY` on param 1!
    let sep_fn = alloc_fn_decl(
        &fcu,
        ModuleId(0),
        "copy_val",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    let mut b = new_builder(sep_fn, ContractBoundary::Public);
    let p_src = b.push_param(tr(ptr_i32), OptSymId::NONE, false);
    let p_dst = b.push_param(tr(ptr_i32), OptSymId::NONE, false);
    let pre_src = b.emit_local(p_src, tr(ptr_i32), SPAN);
    let pre_dst = b.emit_local(p_dst, tr(ptr_i32), SPAN);
    let sep = b.emit_mem_separated(pre_src, pre_dst, tr(TermId::BOOL), SPAN);
    let req = b.emit_predicate(PredicateKind::Require, None, sep, tr(TermId::UNIT), SPAN);
    b.set_preconditions(&[req]);

    let r_src = b.emit_local(p_src, tr(ptr_i32), SPAN);
    let loaded = b.emit_read_ptr(r_src, tr(TermId::I32), SPAN);
    let w_dst = b.emit_local(p_dst, tr(ptr_i32), SPAN);
    let root = b.emit_write_ptr(w_dst, loaded, tr(TermId::UNIT), SPAN);
    attach_body(&fcu, sep_fn, b.finish(root));

    let sid = verify_unit(&mut pt, VerifyKey::Decl(sep_fn), &provider)
        .expect("separated pointer copy must verify");
    let summary = fcu.summaries.get(sid).unwrap();
    let pc = decode_param_contracts(fcu.summaries.extra_slice(summary.param_contracts));
    assert_eq!(
        pc.separated,
        vec![SeparatedPair {
            param_a: 0,
            param_b: 1
        }]
    );
    assert!(
        pc.params[0]
            .ptr_attrs
            .contains(PointerParamAttrs::NOALIAS | PointerParamAttrs::READONLY)
    );
    assert!(
        pc.params[1]
            .ptr_attrs
            .contains(PointerParamAttrs::NOALIAS | PointerParamAttrs::WRITEONLY)
    );
}

#[test]
fn reachability_public_enforcement_local_escape_and_enum_layout_invalidation() {
    let fcu = Fcu::new(1);
    let provider = FcuVerifyProvider::new();
    let ptr_i32 = intern_ptr(&fcu, TermId::I32);

    // Case A: `pub fn missing_reach(p: *i32) -> *i32 { p }` without `&p` -> E7304!
    let pub_missing = alloc_fn_decl(
        &fcu,
        ModuleId(0),
        "missing_reach",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    let mut b = new_builder(pub_missing, ContractBoundary::Public);
    let p0 = b.push_param(tr(ptr_i32), OptSymId::NONE, false);
    let ret = b.emit_local(p0, tr(ptr_i32), SPAN);
    attach_body(&fcu, pub_missing, b.finish(ret));

    let mut pt = fcu.per_thread(ThreadId::MAIN);
    let err = verify_unit(&mut pt, VerifyKey::Decl(pub_missing), &provider)
        .expect_err("public fn returning param pointer without &p must fail");
    assert_eq!(
        fcu.diags.get(err).unwrap().code,
        Some(diag_code::UNDECLARED_RETURN_REACHABILITY)
    );

    // Case B: `pub fn declared_reach(p: *i32) -> &p *i32 { p }` -> succeeds with ReachabilityEdge(Param 0)!
    let pub_ok = alloc_fn_decl(
        &fcu,
        ModuleId(0),
        "declared_reach",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    let mut b = new_builder(pub_ok, ContractBoundary::Public);
    let p0 = b.push_param(tr(ptr_i32), OptSymId::NONE, false);
    let reach_view = b.emit_local(p0, tr(ptr_i32), SPAN);
    b.set_result_reachability(&[ReachabilityEntry {
        view: reach_view,
        source: SPAN,
        success_only: false,
    }]);
    let ret = b.emit_local(p0, tr(ptr_i32), SPAN);
    attach_body(&fcu, pub_ok, b.finish(ret));

    let sid = verify_unit(&mut pt, VerifyKey::Decl(pub_ok), &provider)
        .expect("public fn with declared &p must pass");
    let reach = decode_reachability(
        fcu.summaries
            .extra_slice(fcu.summaries.get(sid).unwrap().reachability),
    );
    assert!(
        reach
            .iter()
            .any(|e| e.source_kind == ReachSourceKind::Param && e.param_slot == 0)
    );

    // Case C: returning local address `local.ref` -> E7306 LOCAL_ADDRESS_ESCAPE!
    let escape_fn = alloc_fn_decl(
        &fcu,
        ModuleId(0),
        "escape_local",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    let mut b = new_builder(escape_fn, ContractBoundary::Private);
    let l_x = b.push_local(LocalMeta::new(
        tr(TermId::I32),
        OptSymId::NONE,
        LocalFlags::empty(),
        1,
    ));
    let lit = b.emit_lit_i64(7, tr(TermId::I32), SPAN);
    let let_x = b.emit_let(l_x, lit, tr(TermId::UNIT), SPAN);
    let x_e = b.emit_local(l_x, tr(TermId::I32), SPAN);
    let addr = b.emit_address_of(x_e, tr(ptr_i32), SPAN);
    let root = b.emit_block(&[let_x], addr, tr(ptr_i32), SPAN);
    attach_body(&fcu, escape_fn, b.finish(root));

    let err_esc = verify_unit(&mut pt, VerifyKey::Decl(escape_fn), &provider)
        .expect_err("local address escape must fail");
    assert_eq!(
        fcu.diags.get(err_esc).unwrap().code,
        Some(diag_code::LOCAL_ADDRESS_ESCAPE)
    );

    // Case D: Enum `LayoutStable` invalidation -> E7303 LAYOUT_INVALIDATED!
    let (enum_decl, enum_ty) = alloc_nominal_type(&fcu, DeclKind::Enum, "ValueEnum", 16);
    let enum_fn = alloc_fn_decl(
        &fcu,
        ModuleId(0),
        "enum_layout_bad",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    let mut b = new_builder(enum_fn, ContractBoundary::Private);
    let l_v = b.push_local(LocalMeta::new(
        tr(enum_ty),
        OptSymId::NONE,
        LocalFlags::MUTABLE,
        1,
    ));
    let l_n = b.push_local(LocalMeta::new(
        tr(TermId::I32),
        OptSymId::NONE,
        LocalFlags::PATTERN_OBSERVE,
        2,
    ));
    let l_p = b.push_local(LocalMeta::new(
        tr(ptr_i32),
        OptSymId::NONE,
        LocalFlags::empty(),
        1,
    ));

    let init_val = b.emit_lit_i64(42, tr(TermId::I32), SPAN);
    let init_enum = b.emit_variant(enum_decl, 0, &[init_val], tr(enum_ty), SPAN);
    let let_v = b.emit_let(l_v, init_enum, tr(TermId::UNIT), SPAN);

    let v_scrut = b.emit_local(l_v, tr(enum_ty), SPAN);
    let pat_w = b.pat_wild(SPAN);
    let pat_obs = b.pat_observe(l_n, pat_w, SPAN);
    let pat_var = b.pat_variant(enum_decl, 0, &[pat_obs], SPAN);
    let n_expr = b.emit_local(l_n, tr(TermId::I32), SPAN);
    let n_ref = b.emit_address_of(n_expr, tr(ptr_i32), SPAN);
    let match_e = b.emit_match(
        v_scrut,
        MatchPlanIdx::NONE,
        &[MatchArmRef {
            pattern: pat_var,
            guard: ExprId::NONE,
            body: n_ref,
        }],
        tr(ptr_i32),
        SPAN,
    );
    let let_p = b.emit_let(l_p, match_e, tr(TermId::UNIT), SPAN);
    // Overwrite `v = ValueEnum.other()` -> invalidates `LayoutStable` pointer `p`!
    let new_enum = b.emit_variant(enum_decl, 1, &[], tr(enum_ty), SPAN);
    let assign_v = b.emit_assign(l_v, &[], new_enum, tr(TermId::UNIT), SPAN);
    let p_use = b.emit_local(l_p, tr(ptr_i32), SPAN);
    let deref = b.emit_read_ptr(p_use, tr(TermId::I32), SPAN);
    let root = b.emit_block(&[let_v, let_p, assign_v], deref, tr(TermId::I32), SPAN);
    attach_body(&fcu, enum_fn, b.finish(root));

    let err_layout = verify_unit(&mut pt, VerifyKey::Decl(enum_fn), &provider)
        .expect_err("reading variant payload pointer after enum overwrite must fail");
    assert_eq!(
        fcu.diags.get(err_layout).unwrap().code,
        Some(diag_code::LAYOUT_INVALIDATED)
    );
}

// ============================================================================
// 3. Flow Elision, Stack Bound, Text Provenance & Error/Effect Separation
// ============================================================================

#[test]
fn suspension_uses_target_stack_images_and_checked_payload_slots() {
    use body_ir::{EffectAbi, EffectOp};

    let estimate = |arch: &str, abi: EffectAbi, local_bytes: u64, result: TermId| {
        let fcu = Fcu::with_config(fcu::FcuConfig {
            target_arch: arch.into(),
            target_os: "linux".into(),
            target_pointer_bits: 64,
            ..Default::default()
        });
        let mut provider = FcuVerifyProvider::new();
        let (_, ty) = alloc_nominal_type(&fcu, DeclKind::Struct, "Live", local_bytes);
        provider.mark_copy(ty);
        let entry = alloc_fn_decl(
            &fcu,
            ModuleId(0),
            "entry",
            ContractBoundary::Private,
            DeclFlags::empty(),
        );
        let op = alloc_fn_decl(
            &fcu,
            ModuleId(0),
            "yield_value",
            ContractBoundary::Public,
            DeclFlags::IS_PUBLIC,
        );
        let mut body = new_builder(entry, ContractBoundary::Private);
        body.push_param(tr(ty), OptSymId::NONE, false);
        let root = body.emit_effect_request(
            EffectOp {
                declaration: op,
                arguments: ExtraSlice::EMPTY,
            },
            abi,
            0,
            tr(TermId::ANY_TYPE),
            &[],
            tr(result),
            SPAN,
        );
        attach_body(&fcu, entry, body.finish(root));
        let mut pt = fcu.per_thread(ThreadId::MAIN);
        let id = verify_unit(&mut pt, VerifyKey::Decl(entry), &provider).unwrap();
        let summary = fcu.summaries.get(id).unwrap();
        (summary.stack_bytes, summary.stack_bound_kind_enum())
    };
    for abi in [EffectAbi::Capturing, EffectAbi::Async] {
        // 320 bytes of locals plus 64 bytes of frame space are live at the
        // switch. The same 512-byte slot cannot accommodate both targets.
        assert_eq!(
            estimate("x86_64", abi, 320, TermId::VOID),
            (480, StackBoundKind::UpperBounded)
        );
        assert_eq!(
            estimate("aarch64", abi, 320, TermId::VOID),
            (592, StackBoundKind::UpperBounded)
        );
        assert_eq!(
            estimate("aarch64", abi, 320, TermId::U32),
            (608, StackBoundKind::UpperBounded)
        );
        assert_eq!(
            estimate("riscv64", abi, 0, TermId::VOID),
            (0, StackBoundKind::Unbounded)
        );
        assert_eq!(
            estimate("x86_64", abi, 0, TermId::ANY_TYPE),
            (0, StackBoundKind::Unbounded)
        );
        // Rounding a slot, adding the frame, and adding the switch can
        // overflow independently. No saturated value can be a certificate.
        for oversized in [u32::MAX as u64, u32::MAX as u64 - 15, u32::MAX as u64 - 127] {
            assert_eq!(
                estimate("x86_64", abi, oversized, TermId::VOID),
                (0, StackBoundKind::Unbounded)
            );
        }
    }
    assert_eq!(
        estimate("x86_64", EffectAbi::Direct, 320, TermId::VOID),
        (320, StackBoundKind::ExactBounded)
    );
}

#[test]
fn stack_size_rejects_unknown_locals_and_counts_ordinary_cleanup() {
    let fcu = Fcu::new(1);
    let mut provider = FcuVerifyProvider::new();
    let mut pt = fcu.per_thread(ThreadId::MAIN);
    let (_, guard) = alloc_nominal_type(&fcu, DeclKind::Struct, "Guard", 8);
    provider.mark_affine_drop(guard);
    let drop_decl = alloc_fn_decl(
        &fcu,
        ModuleId(0),
        "cleanup",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    let mut cleanup = new_builder(drop_decl, ContractBoundary::Private);
    for _ in 0..80 {
        cleanup.push_param(tr(TermId::U64), OptSymId::NONE, false);
    }
    let ret = cleanup.emit_unit(tr(TermId::VOID), SPAN);
    provider.register_drop_glue_body(guard, fcu.body_store.insert(Arc::new(cleanup.finish(ret))));
    for (ty, expected) in [
        (guard, (648, StackBoundKind::ExactBounded)),
        (TermId::ANY_TYPE, (0, StackBoundKind::Unbounded)),
    ] {
        let entry = alloc_fn_decl(
            &fcu,
            ModuleId(0),
            "entry",
            ContractBoundary::Private,
            DeclFlags::empty(),
        );
        let mut body = new_builder(entry, ContractBoundary::Private);
        body.push_param(tr(ty), OptSymId::NONE, false);
        let root = body.emit_unit(tr(TermId::VOID), SPAN);
        attach_body(&fcu, entry, body.finish(root));
        let id = verify_unit(&mut pt, VerifyKey::Decl(entry), &provider).unwrap();
        let summary = fcu.summaries.get(id).unwrap();
        assert_eq!(
            (summary.stack_bytes, summary.stack_bound_kind_enum()),
            expected
        );
    }
}

#[test]
fn flow_elision_stack_bound_text_gate_and_row_separation() {
    let fcu = Fcu::new(1);
    let provider = FcuVerifyProvider::new();

    // `if d != 0 { a / d } else { 0 }` -> division check elided in `flow_elisions`, NO_TRAP_OR_UNWIND preserved!
    let div_fn = alloc_fn_decl(
        &fcu,
        ModuleId(0),
        "safe_div",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    let mut b = new_builder(div_fn, ContractBoundary::Private);
    let p_a = b.push_param(tr(TermId::I64), OptSymId::NONE, false);
    let p_d = b.push_param(tr(TermId::I64), OptSymId::NONE, false);
    let d1 = b.emit_local(p_d, tr(TermId::I64), SPAN);
    let zero = b.emit_lit_i64(0, tr(TermId::I64), SPAN);
    let cond = b.emit_int_binary(IntegerOp::Greater, d1, zero, tr(TermId::BOOL), SPAN);
    let a1 = b.emit_local(p_a, tr(TermId::I64), SPAN);
    let d2 = b.emit_local(p_d, tr(TermId::I64), SPAN);
    let div_expr = b.emit_int_binary(IntegerOp::DivideTrunc, a1, d2, tr(TermId::I64), SPAN);
    let fallback = b.emit_lit_i64(0, tr(TermId::I64), SPAN);
    let root = b.emit_if(cond, div_expr, fallback, tr(TermId::I64), SPAN);
    attach_body(&fcu, div_fn, b.finish(root));

    // Attach signature with distinct error_row and effect_row to verify strict separation!
    let err_ty = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::ErrorResult {
            errors: &[TermId::U32],
            result: TermId::I64,
        },
    );
    let eff_op = alloc_fn_decl(
        &fcu,
        ModuleId(0),
        "LogOp",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    let comp_ty = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Computation {
            effects: &[EffectOpRef {
                decl: eff_op,
                args: &[],
            }],
            result: err_ty,
        },
    );
    let fn_sig = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Function {
            params: &[
                ParamSpec {
                    ty: TermId::I64,
                    sort: Sort::Runtime,
                },
                ParamSpec {
                    ty: TermId::I64,
                    sort: Sort::Runtime,
                },
            ],
            result: comp_ty,
        },
    );
    fcu.decls.sigs.publish(
        div_fn.0,
        DeclSigData {
            sig: fn_sig,
            type_params: ExtraSlice::EMPTY,
            normal_params: ExtraSlice::EMPTY,
            param_domains: ExtraSlice::EMPTY,
            capabilities: ExtraSlice::EMPTY,
            requirements: ExtraSlice::EMPTY,
            result_guarantees: ExtraSlice::EMPTY,
            defaults: ExtraSlice::EMPTY,
            lexical_plan_id: 0,
            safety_level: SafetyLevel::Safe,
            attrs: DeclAttrBits::empty(),
        },
    );

    let mut pt = fcu.per_thread(ThreadId::MAIN);
    let sid = verify_unit(&mut pt, VerifyKey::Decl(div_fn), &provider).unwrap();
    let s = fcu.summaries.get(sid).unwrap();

    // Proven check elision + NO_TRAP_OR_UNWIND + TERMINATES + ExactBounded stack!
    assert!(FlowElisionBitset::slice_contains(
        fcu.summaries.extra_slice(s.flow_elisions),
        div_expr.0
    ));
    assert!(s.flags.contains(VerifyFlags::NO_TRAP_OR_UNWIND));
    assert!(s.flags.contains(VerifyFlags::TERMINATES));
    assert!(!s.flags.contains(VerifyFlags::HAS_TEXT_PROVENANCE));
    assert_eq!(s.stack_bound_kind_enum(), StackBoundKind::ExactBounded);
    assert_eq!(s.stack_bytes, 16); // two i64 params = 16 bytes
    // Strictly separated error_row vs effect_row!
    assert_eq!(s.error_row, err_ty);
    assert_eq!(s.effect_row, comp_ty);
    assert_ne!(s.error_row, s.effect_row);

    // Verify 128-bit SHA-256 summary_hash matches standalone `compute_summary_hash_sha256`!
    let expected_hash = compute_summary_hash_sha256(
        s.flags,
        s.safety_level_enum(),
        s.purity_tier_enum(),
        s.memory_effect_enum(),
        s.boundary_enum(),
        s.stack_bytes,
        s.stack_bound_kind_enum(),
        s.error_row,
        s.effect_row,
        fcu.summaries.extra_slice(s.footprint),
        fcu.summaries.extra_slice(s.reachability),
        fcu.summaries.extra_slice(s.param_contracts),
        fcu.summaries.extra_slice(s.cleanup_sites),
        fcu.summaries.extra_slice(s.flow_elisions),
        fcu.summaries.extra_slice(s.text_regions),
        fcu.summaries.extra_slice(s.callsite_behaviors),
    );
    assert_eq!(s.summary_hash, expected_hash);

    // Text provenance test: function returning a `str` literal sets `HAS_TEXT_PROVENANCE`!
    let str_fn = alloc_fn_decl(
        &fcu,
        ModuleId(0),
        "greet",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    let mut b = new_builder(str_fn, ContractBoundary::Private);
    let hello = fcu.pool.intern_sym(ThreadId::MAIN, "hello");
    let lit_s = b.emit_lit_str(hello, tr(TermId::STR), SPAN);
    attach_body(&fcu, str_fn, b.finish(lit_s));

    let str_sid = verify_unit(&mut pt, VerifyKey::Decl(str_fn), &provider).unwrap();
    let str_s = fcu.summaries.get(str_sid).unwrap();
    assert!(str_s.flags.contains(VerifyFlags::HAS_TEXT_PROVENANCE));
    assert!(!decode_text_regions(fcu.summaries.extra_slice(str_s.text_regions)).is_empty());
}

// ============================================================================
// 4. Local Tarjan SCC Fixed-Point on Mutually Recursive Private Functions
// ============================================================================

fn build_mutual_recursion_world(
    num_threads: usize,
    check_mode: bool,
) -> (Fcu, DeclId, DeclId, FcuVerifyProvider) {
    let fcu = Fcu::new(num_threads);
    let provider = FcuVerifyProvider::new().with_check_mode(check_mode);
    let ptr_i32 = intern_ptr(&fcu, TermId::I32);

    let f_decl = alloc_fn_decl(
        &fcu,
        ModuleId(0),
        "even_step",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    let g_decl = alloc_fn_decl(
        &fcu,
        ModuleId(0),
        "odd_step",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );

    // `f(n: i32, p: *i32)`: if n == 0 { 0 } else { g(n - 1, p) }
    {
        let mut b = new_builder(f_decl, ContractBoundary::Private);
        let p_n = b.push_param(tr(TermId::I32), OptSymId::NONE, false);
        let p_ptr = b.push_param(tr(ptr_i32), OptSymId::NONE, false);
        let n1 = b.emit_local(p_n, tr(TermId::I32), SPAN);
        let zero = b.emit_lit_i64(0, tr(TermId::I32), SPAN);
        let cond = b.emit_int_binary(IntegerOp::Equal, n1, zero, tr(TermId::BOOL), SPAN);
        let then_e = b.emit_lit_i64(0, tr(TermId::I32), SPAN);
        let g_fn = b.emit_function(g_decl, tr(TermId::UNIT), SPAN);
        let n2 = b.emit_local(p_n, tr(TermId::I32), SPAN);
        let one = b.emit_lit_i64(1, tr(TermId::I32), SPAN);
        let dec = b.emit_int_binary(IntegerOp::Subtract, n2, one, tr(TermId::I32), SPAN);
        let ptr_arg = b.emit_local(p_ptr, tr(ptr_i32), SPAN);
        let call_g = b.emit_call_simple(g_fn, &[dec, ptr_arg], tr(TermId::I32), SPAN);
        let root = b.emit_if(cond, then_e, call_g, tr(TermId::I32), SPAN);
        attach_body(&fcu, f_decl, b.finish(root));
    }

    // `g(n: i32, p: *i32)`: p.* = n; if n == 0 { 1 } else { f(n - 1, p) }
    {
        let mut b = new_builder(g_decl, ContractBoundary::Private);
        let p_n = b.push_param(tr(TermId::I32), OptSymId::NONE, false);
        let p_ptr = b.push_param(tr(ptr_i32), OptSymId::NONE, false);
        let ptr_w = b.emit_local(p_ptr, tr(ptr_i32), SPAN);
        let n_w = b.emit_local(p_n, tr(TermId::I32), SPAN);
        let wr = b.emit_write_ptr(ptr_w, n_w, tr(TermId::UNIT), SPAN);
        let n1 = b.emit_local(p_n, tr(TermId::I32), SPAN);
        let zero = b.emit_lit_i64(0, tr(TermId::I32), SPAN);
        let cond = b.emit_int_binary(IntegerOp::Equal, n1, zero, tr(TermId::BOOL), SPAN);
        let then_e = b.emit_lit_i64(1, tr(TermId::I32), SPAN);
        let f_fn = b.emit_function(f_decl, tr(TermId::UNIT), SPAN);
        let n2 = b.emit_local(p_n, tr(TermId::I32), SPAN);
        let one = b.emit_lit_i64(1, tr(TermId::I32), SPAN);
        let dec = b.emit_int_binary(IntegerOp::Subtract, n2, one, tr(TermId::I32), SPAN);
        let ptr_arg = b.emit_local(p_ptr, tr(ptr_i32), SPAN);
        let call_f = b.emit_call_simple(f_fn, &[dec, ptr_arg], tr(TermId::I32), SPAN);
        let if_e = b.emit_if(cond, then_e, call_f, tr(TermId::I32), SPAN);
        let root = b.emit_block(&[wr], if_e, tr(TermId::I32), SPAN);
        attach_body(&fcu, g_decl, b.finish(root));
    }

    (fcu, f_decl, g_decl, provider)
}

#[test]
fn tarjan_scc_mutual_recursion_converges_without_deadlock_1t_vs_8t() {
    let (fcu_1t, f1, g1, prov_1t) = build_mutual_recursion_world(1, true);
    let exec_1t = VerifyExecutor::new(&prov_1t);
    fcu_1t.run_units(
        vec![
            WeightedUnit::new(AnalUnit::fn_verify(VerifyKey::Decl(g1)), 10),
            WeightedUnit::new(AnalUnit::fn_verify(VerifyKey::Decl(f1)), 10),
        ],
        &exec_1t,
    );

    let (fcu_8t, f8, g8, prov_8t) = build_mutual_recursion_world(8, true);
    let exec_8t = VerifyExecutor::new(&prov_8t);
    fcu_8t.run_units(
        vec![
            WeightedUnit::new(AnalUnit::fn_verify(VerifyKey::Decl(g8)), 10),
            WeightedUnit::new(AnalUnit::fn_verify(VerifyKey::Decl(f8)), 10),
        ],
        &exec_8t,
    );

    assert!(
        !fcu_1t.diags.has_errors(),
        "1t diags: {}",
        fcu_1t.diags.render_sorted_sexpr()
    );
    assert!(
        !fcu_8t.diags.has_errors(),
        "8t diags: {}",
        fcu_8t.diags.render_sorted_sexpr()
    );

    let sf1 = fcu_1t
        .summaries
        .get(*fcu_1t.decls.verify_summaries.get(f1.0).unwrap())
        .unwrap();
    let sg1 = fcu_1t
        .summaries
        .get(*fcu_1t.decls.verify_summaries.get(g1.0).unwrap())
        .unwrap();
    let sf8 = fcu_8t
        .summaries
        .get(*fcu_8t.decls.verify_summaries.get(f8.0).unwrap())
        .unwrap();
    let sg8 = fcu_8t
        .summaries
        .get(*fcu_8t.decls.verify_summaries.get(g8.0).unwrap())
        .unwrap();

    // Soundness invariants: cyclic SCC MUST have TERMINATES = false, Unbounded stack, purity <= P4,
    // AND `f` MUST inherit `g`'s `ArgMemReadWrite` footprint through Kleene fixed-point!
    assert!(!sf1.flags.contains(VerifyFlags::TERMINATES));
    assert!(!sg1.flags.contains(VerifyFlags::TERMINATES));
    assert_eq!(sf1.stack_bound_kind_enum(), StackBoundKind::Unbounded);
    assert_eq!(sg1.stack_bound_kind_enum(), StackBoundKind::Unbounded);
    assert!(sf1.purity_tier <= PurityTier::P4 as u8);
    assert_eq!(sf1.memory_effect_enum(), MemoryEffect::ArgMemReadWrite);
    assert_eq!(sg1.memory_effect_enum(), MemoryEffect::ArgMemReadWrite);

    // 100% bit-identical hashes across 1 thread vs 8 threads!
    assert_eq!(sf1.summary_hash, sf8.summary_hash);
    assert_eq!(sg1.summary_hash, sg8.summary_hash);

    // Streaming drop reclaimed all BodyIr bytes!
    assert_eq!(fcu_1t.body_store.in_flight_bytes(), 0);
    assert_eq!(fcu_8t.body_store.in_flight_bytes(), 0);
}

// ============================================================================
// 5. Streaming `BodyIr` Drop & 100-Function Parallel Determinism (1T vs 8T)
// ============================================================================

fn build_100_function_workload(num_threads: usize) -> (Fcu, Vec<DeclId>, FcuVerifyProvider) {
    let fcu = Fcu::new(num_threads);
    let mut provider = FcuVerifyProvider::new().with_check_mode(true);
    let ptr_i32 = intern_ptr(&fcu, TermId::I32);
    let (_, owned_ty) = alloc_nominal_type(&fcu, DeclKind::Struct, "TaskObj", 16);
    provider.mark_affine_drop(owned_ty);

    let mut decls = Vec::with_capacity(100);
    for i in 0..100u32 {
        let boundary = if i % 10 == 0 {
            ContractBoundary::Public
        } else {
            ContractBoundary::Private
        };
        let flags = if boundary == ContractBoundary::Public {
            DeclFlags::IS_PUBLIC
        } else {
            DeclFlags::empty()
        };
        decls.push(alloc_fn_decl(
            &fcu,
            ModuleId(0),
            &format!("fn_{i:03}"),
            boundary,
            flags,
        ));
    }

    for i in 0..100usize {
        let decl = decls[i];
        let boundary = fcu.decls.meta(decl).unwrap().boundary;
        let mut b = new_builder(decl, boundary);

        match i % 5 {
            0 => {
                // Pure arithmetic + guarded division check elision.
                let pa = b.push_param(tr(TermId::I64), OptSymId::NONE, false);
                let pb = b.push_param(tr(TermId::I64), OptSymId::NONE, false);
                let b1 = b.emit_local(pb, tr(TermId::I64), SPAN);
                let z = b.emit_lit_i64(0, tr(TermId::I64), SPAN);
                let cond = b.emit_int_binary(IntegerOp::NotEqual, b1, z, tr(TermId::BOOL), SPAN);
                let a1 = b.emit_local(pa, tr(TermId::I64), SPAN);
                let b2 = b.emit_local(pb, tr(TermId::I64), SPAN);
                let div = b.emit_int_binary(IntegerOp::DivideTrunc, a1, b2, tr(TermId::I64), SPAN);
                let fb = b.emit_lit_i64(i as i64, tr(TermId::I64), SPAN);
                let root = b.emit_if(cond, div, fb, tr(TermId::I64), SPAN);
                attach_body(&fcu, decl, b.finish(root));
            }
            1 => {
                // Pointer read/write leaf.
                let pp = b.push_param(tr(ptr_i32), OptSymId::NONE, false);
                let p1 = b.emit_local(pp, tr(ptr_i32), SPAN);
                let v = b.emit_read_ptr(p1, tr(TermId::I32), SPAN);
                let c = b.emit_lit_i64(i as i64, tr(TermId::I32), SPAN);
                let sum = b.emit_int_binary(IntegerOp::Add, v, c, tr(TermId::I32), SPAN);
                let p2 = b.emit_local(pp, tr(ptr_i32), SPAN);
                let root = b.emit_write_ptr(p2, sum, tr(TermId::UNIT), SPAN);
                attach_body(&fcu, decl, b.finish(root));
            }
            2 => {
                // Private helper calling function `i - 1` (chain dependency!).
                let pp = b.push_param(tr(ptr_i32), OptSymId::NONE, false);
                let target = decls[i - 1];
                let callee = b.emit_function(target, tr(TermId::UNIT), SPAN);
                let arg = b.emit_local(pp, tr(ptr_i32), SPAN);
                let root = b.emit_call_simple(callee, &[arg], tr(TermId::UNIT), SPAN);
                attach_body(&fcu, decl, b.finish(root));
            }
            3 => {
                // Conditional affine move emitting dynamic drop flags + DropConditional.
                let pf = b.push_param(tr(TermId::BOOL), OptSymId::NONE, false);
                let po = b.push_param(tr(owned_ty), OptSymId::NONE, false);
                let l_tmp = b.push_local(LocalMeta::new(
                    tr(owned_ty),
                    OptSymId::NONE,
                    LocalFlags::empty(),
                    2,
                ));
                let cond = b.emit_local(pf, tr(TermId::BOOL), SPAN);
                let mv = b.emit_local(po, tr(owned_ty), SPAN);
                let let_tmp = b.emit_let(l_tmp, mv, tr(TermId::UNIT), SPAN);
                let u1 = b.emit_unit(tr(TermId::UNIT), SPAN);
                let then_b = b.emit_block(&[let_tmp], u1, tr(TermId::UNIT), SPAN);
                let else_b = b.emit_unit(tr(TermId::UNIT), SPAN);
                let if_e = b.emit_if(cond, then_b, else_b, tr(TermId::UNIT), SPAN);
                let u2 = b.emit_unit(tr(TermId::UNIT), SPAN);
                let root = b.emit_block(&[if_e], u2, tr(TermId::UNIT), SPAN);
                attach_body(&fcu, decl, b.finish(root));
            }
            _ => {
                // Mutually recursive pair with `i + 1` if `i == 4`, else simple str constant.
                if i == 4 {
                    // Self-recursive private function -> 1-node cyclic SCC!
                    let pn = b.push_param(tr(TermId::I32), OptSymId::NONE, false);
                    let n1 = b.emit_local(pn, tr(TermId::I32), SPAN);
                    let z = b.emit_lit_i64(0, tr(TermId::I32), SPAN);
                    let cond = b.emit_int_binary(IntegerOp::Equal, n1, z, tr(TermId::BOOL), SPAN);
                    let base = b.emit_lit_i64(1, tr(TermId::I32), SPAN);
                    let self_fn = b.emit_function(decl, tr(TermId::UNIT), SPAN);
                    let n2 = b.emit_local(pn, tr(TermId::I32), SPAN);
                    let one = b.emit_lit_i64(1, tr(TermId::I32), SPAN);
                    let dec =
                        b.emit_int_binary(IntegerOp::Subtract, n2, one, tr(TermId::I32), SPAN);
                    let rec = b.emit_call_simple(self_fn, &[dec], tr(TermId::I32), SPAN);
                    let root = b.emit_if(cond, base, rec, tr(TermId::I32), SPAN);
                    attach_body(&fcu, decl, b.finish(root));
                } else {
                    let sym = fcu.pool.intern_sym(ThreadId::MAIN, &format!("txt_{i}"));
                    let lit = b.emit_lit_str(sym, tr(TermId::STR), SPAN);
                    attach_body(&fcu, decl, b.finish(lit));
                }
            }
        }
    }

    (fcu, decls, provider)
}

#[test]
fn streaming_body_drop_100_functions_8_threads_bit_identical_to_1_thread() {
    let (fcu_1t, decls_1t, prov_1t) = build_100_function_workload(1);
    assert_eq!(fcu_1t.body_store.live_count(), 100);
    assert!(fcu_1t.body_store.in_flight_bytes() > 0);

    let roots_1t: Vec<WeightedUnit> = decls_1t
        .iter()
        .enumerate()
        .map(|(i, &d)| WeightedUnit::new(AnalUnit::fn_verify(VerifyKey::Decl(d)), (100 - i) as u32))
        .collect();
    let exec_1t = VerifyExecutor::new(&prov_1t);
    fcu_1t.run_units(roots_1t, &exec_1t);

    assert!(
        !fcu_1t.diags.has_errors(),
        "1t diags: {}",
        fcu_1t.diags.render_sorted_sexpr()
    );
    assert_eq!(
        fcu_1t.body_store.in_flight_bytes(),
        0,
        "1t in_flight_bytes must drop to 0"
    );
    assert_eq!(fcu_1t.body_store.live_count(), 0);
    assert_eq!(fcu_1t.body_store.dropped_count(), 100);

    let (fcu_8t, decls_8t, prov_8t) = build_100_function_workload(8);
    assert_eq!(fcu_8t.body_store.live_count(), 100);
    assert!(fcu_8t.body_store.in_flight_bytes() > 0);

    let roots_8t: Vec<WeightedUnit> = decls_8t
        .iter()
        .enumerate()
        .map(|(i, &d)| WeightedUnit::new(AnalUnit::fn_verify(VerifyKey::Decl(d)), (i + 1) as u32))
        .collect();
    let exec_8t = VerifyExecutor::new(&prov_8t);
    fcu_8t.run_units(roots_8t, &exec_8t);

    assert!(
        !fcu_8t.diags.has_errors(),
        "8t diags: {}",
        fcu_8t.diags.render_sorted_sexpr()
    );
    assert_eq!(
        fcu_8t.body_store.in_flight_bytes(),
        0,
        "8t BodyIrBudget::in_flight_bytes() must drop back to 0 in check_mode"
    );
    assert_eq!(fcu_8t.body_store.live_count(), 0);
    assert_eq!(fcu_8t.body_store.dropped_count(), 100);

    // Every single one of the 100 summaries MUST have bit-identical summary_hash across 1T vs 8T!
    for i in 0..100usize {
        let id1 = *fcu_1t
            .decls
            .verify_summaries
            .get(decls_1t[i].0)
            .expect("1t summary published");
        let id8 = *fcu_8t
            .decls
            .verify_summaries
            .get(decls_8t[i].0)
            .expect("8t summary published");
        let s1 = fcu_1t.summaries.get(id1).expect("1t summary");
        let s8 = fcu_8t.summaries.get(id8).expect("8t summary");
        assert_eq!(
            s1.summary_hash, s8.summary_hash,
            "summary_hash mismatch for fn_{i:03} between threads=1 and threads=8"
        );
        assert_eq!(s1.flags, s8.flags);
        assert_eq!(s1.memory_effect, s8.memory_effect);
        assert_eq!(s1.purity_tier, s8.purity_tier);
        assert_eq!(s1.stack_bytes, s8.stack_bytes);
        assert_eq!(s1.stack_bound_kind, s8.stack_bound_kind);
    }
}

#[test]
fn outcomes_violation_use_after_kill_drop_system_and_public_boundary_isolation() {
    let fcu = Fcu::new(1);
    let mut provider = FcuVerifyProvider::new();
    let ptr_i32 = intern_ptr(&fcu, TermId::I32);

    // 1. Explicit `outcomes read(p)` violated by `p.* = 0` -> E7301 OUTCOME_FOOTPRINT_EXCEEDED!
    let bad_outcomes = alloc_fn_decl(
        &fcu,
        ModuleId(0),
        "wrong_read_only",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    let mut b = new_builder(bad_outcomes, ContractBoundary::Public);
    let p0 = b.push_param(tr(ptr_i32), OptSymId::NONE, false);
    let view_p = b.emit_local(p0, tr(ptr_i32), SPAN);
    let read_eff = b.emit_mem_effect_atomic(
        AtomicMemoryEffectKind::Read,
        view_p,
        ExprId::NONE,
        tr(TermId::MEMORY_EFFECT),
        SPAN,
    );
    b.set_outcomes_unconditional(read_eff, SPAN);
    let w_p = b.emit_local(p0, tr(ptr_i32), SPAN);
    let z = b.emit_lit_i64(0, tr(TermId::I32), SPAN);
    let wr = b.emit_write_ptr(w_p, z, tr(TermId::UNIT), SPAN);
    attach_body(&fcu, bad_outcomes, b.finish(wr));

    let mut pt = fcu.per_thread(ThreadId::MAIN);
    let err_out = verify_unit(&mut pt, VerifyKey::Decl(bad_outcomes), &provider)
        .expect_err("write must exceed read-only outcomes bound");
    assert_eq!(
        fcu.diags.get(err_out).unwrap().code,
        Some(diag_code::OUTCOME_FOOTPRINT_EXCEEDED)
    );

    // 2. Explicit `kill(p)` followed by `p.*` -> E7302 USE_AFTER_KILL!
    let uak_fn = alloc_fn_decl(
        &fcu,
        ModuleId(0),
        "use_after_kill",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    let mut b = new_builder(uak_fn, ContractBoundary::Private);
    let p0 = b.push_param(tr(ptr_i32), OptSymId::NONE, false);
    let p_k = b.emit_local(p0, tr(ptr_i32), SPAN);
    let kill_e = b.emit_mem_effect_atomic(
        AtomicMemoryEffectKind::Kill,
        p_k,
        ExprId::NONE,
        tr(TermId::MEMORY_EFFECT),
        SPAN,
    );
    let p_r = b.emit_local(p0, tr(ptr_i32), SPAN);
    let rd = b.emit_read_ptr(p_r, tr(TermId::I32), SPAN);
    let root = b.emit_block(&[kill_e], rd, tr(TermId::I32), SPAN);
    attach_body(&fcu, uak_fn, b.finish(root));

    let err_uak = verify_unit(&mut pt, VerifyKey::Decl(uak_fn), &provider)
        .expect_err("reading killed view must fail with E7302");
    assert_eq!(
        fcu.diags.get(err_uak).unwrap().code,
        Some(diag_code::USE_AFTER_KILL)
    );

    // 3. Implicit `Drop` performing `system()` inside a `pure fn` -> rejected with E7501 PURE_VIOLATION!
    let (_, trace_ty) = alloc_nominal_type(&fcu, DeclKind::Struct, "TraceDrop", 8);
    let drop_decl = alloc_fn_decl(
        &fcu,
        ModuleId(0),
        "trace_drop",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    let mut db = new_builder(drop_decl, ContractBoundary::Private);
    let sys_e = db.emit_mem_effect_atomic(
        AtomicMemoryEffectKind::System,
        ExprId::NONE,
        ExprId::NONE,
        tr(TermId::MEMORY_EFFECT),
        SPAN,
    );
    let du = db.emit_unit(tr(TermId::UNIT), SPAN);
    let droot = db.emit_block(&[sys_e], du, tr(TermId::UNIT), SPAN);
    let drop_handle = fcu.body_store.insert(Arc::new(db.finish(droot)));
    provider.register_drop_glue_body(trace_ty, drop_handle);

    let quiet_pure = alloc_fn_decl(
        &fcu,
        ModuleId(0),
        "quiet_pure_body",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC | DeclFlags::IS_PURE,
    );
    let mut b = new_builder(quiet_pure, ContractBoundary::Public);
    b.header.flags |= BodyFlags::PURE;
    let _p_t = b.push_param(tr(trace_ty), OptSymId::NONE, false);
    let u = b.emit_unit(tr(TermId::UNIT), SPAN);
    attach_body(&fcu, quiet_pure, b.finish(u));

    let err_drop_pure = verify_unit(&mut pt, VerifyKey::Decl(quiet_pure), &provider)
        .expect_err("implicit Drop performing system() must violate pure fn");
    assert_eq!(
        fcu.diags.get(err_drop_pure).unwrap().code,
        Some(diag_code::PURE_VIOLATION)
    );

    // 4. Public interface boundary isolation: calling a `pub pure fn` in another module with NO body
    //    succeeds strictly from its declared `DeclSig`, inheriting `P4` / `IS_PURE`!
    let ext_pub = alloc_fn_decl(
        &fcu,
        ModuleId(1),
        "ext_pure_api",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC | DeclFlags::IS_PURE,
    );
    let ext_sig = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::PureFunction(fcu.pool.intern_term(
            ThreadId::MAIN,
            &TermKey::Function {
                params: &[ParamSpec {
                    ty: TermId::I32,
                    sort: Sort::Runtime,
                }],
                result: TermId::I32,
            },
        )),
    );
    fcu.decls.sigs.publish(
        ext_pub.0,
        DeclSigData {
            sig: ext_sig,
            type_params: ExtraSlice::EMPTY,
            normal_params: ExtraSlice::EMPTY,
            param_domains: ExtraSlice::EMPTY,
            capabilities: ExtraSlice::EMPTY,
            requirements: ExtraSlice::EMPTY,
            result_guarantees: ExtraSlice::EMPTY,
            defaults: ExtraSlice::EMPTY,
            lexical_plan_id: 0,
            safety_level: SafetyLevel::Safe,
            attrs: DeclAttrBits::empty(),
        },
    );

    let caller_pure = alloc_fn_decl(
        &fcu,
        ModuleId(0),
        "caller_of_ext_pure",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC | DeclFlags::IS_PURE,
    );
    let mut b = new_builder(caller_pure, ContractBoundary::Public);
    b.header.flags |= BodyFlags::PURE;
    let p_n = b.push_param(tr(TermId::I32), OptSymId::NONE, false);
    let callee = b.emit_function(ext_pub, tr(TermId::UNIT), SPAN);
    let arg = b.emit_local(p_n, tr(TermId::I32), SPAN);
    let call = b.emit_call_simple(callee, &[arg], tr(TermId::I32), SPAN);
    attach_body(&fcu, caller_pure, b.finish(call));

    let sid_caller = verify_unit(&mut pt, VerifyKey::Decl(caller_pure), &provider)
        .expect("calling body-less pub pure fn must verify strictly from DeclSig");
    let s_caller = fcu.summaries.get(sid_caller).unwrap();
    assert!(s_caller.flags.contains(VerifyFlags::IS_PURE));
    assert_eq!(s_caller.memory_effect_enum(), MemoryEffect::None);
    // Confirm `ext_pub` was NEVER verified as an FnVerify unit!
    assert!(fcu.decls.verify_summaries.get(ext_pub.0).is_none());
}

fn alloc_nominal_struct_with_fields(
    fcu: &Fcu,
    name: &str,
    fields: &[(&str, TermId)],
) -> (DeclId, TermId) {
    let sym = fcu.pool.intern_sym(ThreadId::MAIN, name);
    let decl = fcu.decls.alloc_static_decl(DeclMeta {
        pkg: PackageId(0),
        kind: DeclKind::Struct,
        boundary: ContractBoundary::Public,
        file: FileId(0),
        module: ModuleId(0),
        flags: DeclFlags::IS_PUBLIC,
        hir_item: 0,
        name: sym,
        parent: OptDeclId::NONE,
        stable_hash: StableDefHash128::ZERO,
    });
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

fn alloc_nominal_enum_with_variants(
    fcu: &Fcu,
    name: &str,
    variants: &[(&str, &[(&str, TermId)])],
) -> (DeclId, TermId) {
    let sym = fcu.pool.intern_sym(ThreadId::MAIN, name);
    let decl = fcu.decls.alloc_static_decl(DeclMeta {
        pkg: PackageId(0),
        kind: DeclKind::Enum,
        boundary: ContractBoundary::Public,
        file: FileId(0),
        module: ModuleId(0),
        flags: DeclFlags::IS_PUBLIC,
        hir_item: 0,
        name: sym,
        parent: OptDeclId::NONE,
        stable_hash: StableDefHash128::ZERO,
    });
    // Encoding: `[variant_count, (name_sym, shape, field_count, (fname, fty)*)*]`.
    let mut words = vec![variants.len() as u32];
    for &(vname, fields) in variants {
        let vsym = fcu.pool.intern_sym(ThreadId::MAIN, vname);
        words.push(vsym.0);
        words.push(if fields.is_empty() { 0 } else { 1 });
        words.push(fields.len() as u32);
        for &(fname, fty) in fields {
            let fsym = fcu.pool.intern_sym(ThreadId::MAIN, fname);
            words.push(fsym.0);
            words.push(fty.0);
        }
    }
    let variants_slice = fcu.pool.alloc_extra(ThreadId::MAIN, &words);
    fcu.decls.nominals.publish(
        decl.0,
        NominalHeaderData {
            kind: DeclKind::Enum,
            packed_mode: 0,
            is_sized: true,
            is_comptime_only: false,
            align_override: 0,
            type_params: ExtraSlice::EMPTY,
            fields: ExtraSlice::EMPTY,
            variants: variants_slice,
            nf_result_ty: OptTermId::NONE,
        },
    );
    fcu.decls.layouts.publish(
        decl.0,
        NominalLayoutData {
            size_bytes: 24,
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
fn issue_0020_error_payload_reachability_and_escape_checks() {
    use body_ir::ErrorConversion;

    let fcu = Fcu::new(1);
    let provider = FcuVerifyProvider::new();
    let ptr_i32 = intern_ptr(&fcu, TermId::I32);

    let (ptr_err_decl, ptr_err_ty) =
        alloc_nominal_enum_with_variants(&fcu, "PtrErr", &[("Leaked", &[("0", ptr_i32)])]);
    let (code_err_decl, code_err_ty) =
        alloc_nominal_enum_with_variants(&fcu, "CodeErr", &[("Bad", &[("0", TermId::I32)])]);

    let err_ptr_i32 = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::ErrorResult {
            errors: &[ptr_err_ty],
            result: TermId::I32,
        },
    );
    let err_code_i32 = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::ErrorResult {
            errors: &[code_err_ty],
            result: TermId::I32,
        },
    );

    let mut pt = fcu.per_thread(ThreadId::MAIN);

    // 1. Tail `error PtrErr.Leaked(x.ref)` escaping local pointer -> E7306.
    let esc_tail = alloc_fn_decl(
        &fcu,
        ModuleId(0),
        "err_escape_tail",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    let mut b = new_builder(esc_tail, ContractBoundary::Private);
    let l_x = b.push_local(LocalMeta::new(
        tr(TermId::I32),
        OptSymId::NONE,
        LocalFlags::empty(),
        1,
    ));
    let lit = b.emit_lit_i64(42, tr(TermId::I32), SPAN);
    let let_x = b.emit_let(l_x, lit, tr(TermId::UNIT), SPAN);
    let x_e = b.emit_local(l_x, tr(TermId::I32), SPAN);
    let x_ref = b.emit_address_of(x_e, tr(ptr_i32), SPAN);
    let err_v = b.emit_variant(ptr_err_decl, 0, &[x_ref], tr(ptr_err_ty), SPAN);
    let err_conv = b.emit_error_convert(ErrorConversion::Failure, err_v, tr(err_ptr_i32), SPAN);
    let root = b.emit_block(&[let_x], err_conv, tr(err_ptr_i32), SPAN);
    attach_body(&fcu, esc_tail, b.finish(root));

    let diag = verify_unit(&mut pt, VerifyKey::Decl(esc_tail), &provider)
        .expect_err("local pointer escaping via error payload must fail with E7306");
    assert_eq!(
        fcu.diags.get(diag).unwrap().code,
        Some(diag_code::LOCAL_ADDRESS_ESCAPE)
    );

    // 2. Explicit `return error PtrErr.Leaked(x.ref)` (Return node typed NEVER) -> E7306.
    let esc_ret = alloc_fn_decl(
        &fcu,
        ModuleId(0),
        "err_escape_explicit_return",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    let mut b = new_builder(esc_ret, ContractBoundary::Private);
    let l_x = b.push_local(LocalMeta::new(
        tr(TermId::I32),
        OptSymId::NONE,
        LocalFlags::empty(),
        1,
    ));
    let lit = b.emit_lit_i64(42, tr(TermId::I32), SPAN);
    let let_x = b.emit_let(l_x, lit, tr(TermId::UNIT), SPAN);
    let x_e = b.emit_local(l_x, tr(TermId::I32), SPAN);
    let x_ref = b.emit_address_of(x_e, tr(ptr_i32), SPAN);
    let err_v = b.emit_variant(ptr_err_decl, 0, &[x_ref], tr(ptr_err_ty), SPAN);
    let err_conv = b.emit_error_convert(ErrorConversion::Failure, err_v, tr(err_ptr_i32), SPAN);
    let ret_e = b.emit_return(err_conv, tr(TermId::NEVER), SPAN);
    let root = b.emit_block(&[let_x], ret_e, tr(TermId::NEVER), SPAN);
    attach_body(&fcu, esc_ret, b.finish(root));

    let diag = verify_unit(&mut pt, VerifyKey::Decl(esc_ret), &provider)
        .expect_err("explicit return error leaking local pointer must fail with E7306");
    assert_eq!(
        fcu.diags.get(diag).unwrap().code,
        Some(diag_code::LOCAL_ADDRESS_ESCAPE)
    );

    // 3. `pub fn fail_with(p: *i32) -> !PtrErr i32` without `&p` -> E7304.
    let pub_err_missing = alloc_fn_decl(
        &fcu,
        ModuleId(0),
        "pub_fail_missing",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    let mut b = new_builder(pub_err_missing, ContractBoundary::Public);
    let p0 = b.push_param(tr(ptr_i32), OptSymId::NONE, false);
    let p0_e = b.emit_local(p0, tr(ptr_i32), SPAN);
    let err_v = b.emit_variant(ptr_err_decl, 0, &[p0_e], tr(ptr_err_ty), SPAN);
    let err_conv = b.emit_error_convert(ErrorConversion::Failure, err_v, tr(err_ptr_i32), SPAN);
    attach_body(&fcu, pub_err_missing, b.finish(err_conv));

    let diag = verify_unit(&mut pt, VerifyKey::Decl(pub_err_missing), &provider)
        .expect_err("pub fn returning param pointer via error payload without &p must fail");
    assert_eq!(
        fcu.diags.get(diag).unwrap().code,
        Some(diag_code::UNDECLARED_RETURN_REACHABILITY)
    );

    // 4. `pub fn fail_with(p: *i32) -> &p !PtrErr i32` with `&p` -> passes & publishes Param(0).
    let pub_err_ok = alloc_fn_decl(
        &fcu,
        ModuleId(0),
        "pub_fail_declared",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    let mut b = new_builder(pub_err_ok, ContractBoundary::Public);
    let p0 = b.push_param(tr(ptr_i32), OptSymId::NONE, false);
    let reach_view = b.emit_local(p0, tr(ptr_i32), SPAN);
    b.set_result_reachability(&[ReachabilityEntry {
        view: reach_view,
        source: SPAN,
        success_only: false,
    }]);
    let p0_e = b.emit_local(p0, tr(ptr_i32), SPAN);
    let err_v = b.emit_variant(ptr_err_decl, 0, &[p0_e], tr(ptr_err_ty), SPAN);
    let err_conv = b.emit_error_convert(ErrorConversion::Failure, err_v, tr(err_ptr_i32), SPAN);
    attach_body(&fcu, pub_err_ok, b.finish(err_conv));

    let sid = verify_unit(&mut pt, VerifyKey::Decl(pub_err_ok), &provider)
        .expect("pub fn declaring &p on !PtrErr i32 must pass");
    let reach = decode_reachability(
        fcu.summaries
            .extra_slice(fcu.summaries.get(sid).unwrap().reachability),
    );
    assert!(
        reach
            .iter()
            .any(|e| e.source_kind == ReachSourceKind::Param && e.param_slot == 0)
    );

    // 5. Ordinary scalar error `!CodeErr i32` returning `error CodeErr.Bad(p.*)` -> passes cleanly.
    let pub_scalar_err = alloc_fn_decl(
        &fcu,
        ModuleId(0),
        "pub_scalar_err_ok",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    let mut b = new_builder(pub_scalar_err, ContractBoundary::Public);
    let p0 = b.push_param(tr(ptr_i32), OptSymId::NONE, false);
    let p0_e = b.emit_local(p0, tr(ptr_i32), SPAN);
    let rd = b.emit_read_ptr(p0_e, tr(TermId::I32), SPAN);
    let err_v = b.emit_variant(code_err_decl, 0, &[rd], tr(code_err_ty), SPAN);
    let err_conv = b.emit_error_convert(ErrorConversion::Failure, err_v, tr(err_code_i32), SPAN);
    attach_body(&fcu, pub_scalar_err, b.finish(err_conv));

    verify_unit(&mut pt, VerifyKey::Decl(pub_scalar_err), &provider)
        .expect("scalar error payload must not trigger false E7304/E7306");
}

#[test]
fn issue_0021_closure_call_callee_deps_and_wrapped_closure_escape() {
    use body_ir::CaptureSpec;

    let fcu = Fcu::new(1);
    let provider = FcuVerifyProvider::new();
    let ptr_i32 = intern_ptr(&fcu, TermId::I32);
    let fn_i32 = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Function {
            params: &[],
            result: TermId::I32,
        },
    );
    let clos_ptr_ty = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Closure {
            environment: &[ptr_i32],
            signature: fn_i32,
        },
    );
    let clos_copy_ty = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Closure {
            environment: &[TermId::I32],
            signature: fn_i32,
        },
    );
    let (wrap_struct_decl, wrap_struct_ty) =
        alloc_nominal_struct_with_fields(&fcu, "WrapStruct", &[("f", clos_ptr_ty)]);
    let (wrap_enum_decl, wrap_enum_ty) =
        alloc_nominal_enum_with_variants(&fcu, "WrapEnum", &[("cb", &[("0", clos_ptr_ty)])]);

    let mut pt = fcu.per_thread(ThreadId::MAIN);

    // 1. Closure escaping inner block and invoked directly (`f()`) -> E7302 USE_AFTER_KILL.
    let call_dead_clos = alloc_fn_decl(
        &fcu,
        ModuleId(0),
        "call_dead_closure",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    let mut b = new_builder(call_dead_clos, ContractBoundary::Private);
    let l_f = b.push_local(LocalMeta::new(
        tr(clos_ptr_ty),
        OptSymId::NONE,
        LocalFlags::empty(),
        1,
    ));
    let l_x = b.push_local(LocalMeta::new(
        tr(TermId::I32),
        OptSymId::NONE,
        LocalFlags::empty(),
        2,
    ));
    let l_cap = b.push_local(LocalMeta::new(
        tr(ptr_i32),
        OptSymId::NONE,
        LocalFlags::empty(),
        3,
    ));
    let lit = b.emit_lit_i64(7, tr(TermId::I32), SPAN);
    let let_x = b.emit_let(l_x, lit, tr(TermId::UNIT), SPAN);
    let x_e = b.emit_local(l_x, tr(TermId::I32), SPAN);
    let x_ref = b.emit_address_of(x_e, tr(ptr_i32), SPAN);
    let cap_e = b.emit_local(l_cap, tr(ptr_i32), SPAN);
    let cap_rd = b.emit_read_ptr(cap_e, tr(TermId::I32), SPAN);
    let clos_e = b.emit_closure(
        &[],
        &[CaptureSpec {
            binding: l_cap,
            ty: tr(ptr_i32),
            initializer: x_ref,
        }],
        cap_rd,
        tr(clos_ptr_ty),
        SPAN,
    );
    let inner_blk = b.emit_block(&[let_x], clos_e, tr(clos_ptr_ty), SPAN);
    let let_f = b.emit_let(l_f, inner_blk, tr(TermId::UNIT), SPAN);
    let f_e = b.emit_local(l_f, tr(clos_ptr_ty), SPAN);
    let call_f = b.emit_call_simple(f_e, &[], tr(TermId::I32), SPAN);
    let root = b.emit_block(&[let_f], call_f, tr(TermId::I32), SPAN);
    attach_body(&fcu, call_dead_clos, b.finish(root));

    let diag = verify_unit(&mut pt, VerifyKey::Decl(call_dead_clos), &provider)
        .expect_err("calling closure with dead captured pointer must fail with E7302");
    assert_eq!(
        fcu.diags.get(diag).unwrap().code,
        Some(diag_code::USE_AFTER_KILL)
    );

    // 2. Closure capturing enum variant payload pointer invoked after enum overwrite -> E7303.
    let (val_enum_decl, val_enum_ty) = alloc_nominal_enum_with_variants(
        &fcu,
        "Val",
        &[("num", &[("0", TermId::I32)]), ("empty", &[])],
    );
    let call_layout_clos = alloc_fn_decl(
        &fcu,
        ModuleId(0),
        "call_layout_invalidated_closure",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    let mut b = new_builder(call_layout_clos, ContractBoundary::Private);
    let l_v = b.push_local(LocalMeta::new(
        tr(val_enum_ty),
        OptSymId::NONE,
        LocalFlags::MUTABLE,
        1,
    ));
    let l_n = b.push_local(LocalMeta::new(
        tr(TermId::I32),
        OptSymId::NONE,
        LocalFlags::PATTERN_OBSERVE,
        2,
    ));
    let l_p = b.push_local(LocalMeta::new(
        tr(ptr_i32),
        OptSymId::NONE,
        LocalFlags::empty(),
        1,
    ));
    let l_f = b.push_local(LocalMeta::new(
        tr(clos_ptr_ty),
        OptSymId::NONE,
        LocalFlags::empty(),
        1,
    ));
    let l_cap = b.push_local(LocalMeta::new(
        tr(ptr_i32),
        OptSymId::NONE,
        LocalFlags::empty(),
        3,
    ));
    let init_lit = b.emit_lit_i64(42, tr(TermId::I32), SPAN);
    let init_v = b.emit_variant(val_enum_decl, 0, &[init_lit], tr(val_enum_ty), SPAN);
    let let_v = b.emit_let(l_v, init_v, tr(TermId::UNIT), SPAN);
    let v_scrut = b.emit_local(l_v, tr(val_enum_ty), SPAN);
    let pw = b.pat_wild(SPAN);
    let p_obs = b.pat_observe(l_n, pw, SPAN);
    let p_var = b.pat_variant(val_enum_decl, 0, &[p_obs], SPAN);
    let n_e = b.emit_local(l_n, tr(TermId::I32), SPAN);
    let n_ref = b.emit_address_of(n_e, tr(ptr_i32), SPAN);
    let match_e = b.emit_match(
        v_scrut,
        MatchPlanIdx::NONE,
        &[MatchArmRef {
            pattern: p_var,
            guard: ExprId::NONE,
            body: n_ref,
        }],
        tr(ptr_i32),
        SPAN,
    );
    let let_p = b.emit_let(l_p, match_e, tr(TermId::UNIT), SPAN);
    let p_e = b.emit_local(l_p, tr(ptr_i32), SPAN);
    let cap_e = b.emit_local(l_cap, tr(ptr_i32), SPAN);
    let cap_rd = b.emit_read_ptr(cap_e, tr(TermId::I32), SPAN);
    let clos_e = b.emit_closure(
        &[],
        &[CaptureSpec {
            binding: l_cap,
            ty: tr(ptr_i32),
            initializer: p_e,
        }],
        cap_rd,
        tr(clos_ptr_ty),
        SPAN,
    );
    let let_f = b.emit_let(l_f, clos_e, tr(TermId::UNIT), SPAN);
    let new_v = b.emit_variant(val_enum_decl, 1, &[], tr(val_enum_ty), SPAN);
    let assign_v = b.emit_assign(l_v, &[], new_v, tr(TermId::UNIT), SPAN);
    let f_e = b.emit_local(l_f, tr(clos_ptr_ty), SPAN);
    let call_f = b.emit_call_simple(f_e, &[], tr(TermId::I32), SPAN);
    let root = b.emit_block(
        &[let_v, let_p, let_f, assign_v],
        call_f,
        tr(TermId::I32),
        SPAN,
    );
    attach_body(&fcu, call_layout_clos, b.finish(root));

    let diag = verify_unit(&mut pt, VerifyKey::Decl(call_layout_clos), &provider)
        .expect_err("calling closure capturing overwritten enum payload must fail with E7303");
    assert_eq!(
        fcu.diags.get(diag).unwrap().code,
        Some(diag_code::LAYOUT_INVALIDATED)
    );

    // 3. Returning `WrapStruct { f: || local.ref.* }` -> E7306.
    let esc_struct = alloc_fn_decl(
        &fcu,
        ModuleId(0),
        "escape_struct_closure",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    let mut b = new_builder(esc_struct, ContractBoundary::Private);
    let l_x = b.push_local(LocalMeta::new(
        tr(TermId::I32),
        OptSymId::NONE,
        LocalFlags::empty(),
        1,
    ));
    let l_cap = b.push_local(LocalMeta::new(
        tr(ptr_i32),
        OptSymId::NONE,
        LocalFlags::empty(),
        2,
    ));
    let lit = b.emit_lit_i64(42, tr(TermId::I32), SPAN);
    let let_x = b.emit_let(l_x, lit, tr(TermId::UNIT), SPAN);
    let x_e = b.emit_local(l_x, tr(TermId::I32), SPAN);
    let x_ref = b.emit_address_of(x_e, tr(ptr_i32), SPAN);
    let cap_e = b.emit_local(l_cap, tr(ptr_i32), SPAN);
    let cap_rd = b.emit_read_ptr(cap_e, tr(TermId::I32), SPAN);
    let clos_e = b.emit_closure(
        &[],
        &[CaptureSpec {
            binding: l_cap,
            ty: tr(ptr_i32),
            initializer: x_ref,
        }],
        cap_rd,
        tr(clos_ptr_ty),
        SPAN,
    );
    let rec = b.emit_record(wrap_struct_decl, &[clos_e], tr(wrap_struct_ty), SPAN);
    let root = b.emit_block(&[let_x], rec, tr(wrap_struct_ty), SPAN);
    attach_body(&fcu, esc_struct, b.finish(root));

    let diag = verify_unit(&mut pt, VerifyKey::Decl(esc_struct), &provider)
        .expect_err("struct-wrapped closure capturing local ptr must fail with E7306");
    assert_eq!(
        fcu.diags.get(diag).unwrap().code,
        Some(diag_code::LOCAL_ADDRESS_ESCAPE)
    );

    // 4. Returning `WrapEnum.cb(|| local.ref.*)` -> E7306.
    let esc_enum = alloc_fn_decl(
        &fcu,
        ModuleId(0),
        "escape_enum_closure",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    let mut b = new_builder(esc_enum, ContractBoundary::Private);
    let l_x = b.push_local(LocalMeta::new(
        tr(TermId::I32),
        OptSymId::NONE,
        LocalFlags::empty(),
        1,
    ));
    let l_cap = b.push_local(LocalMeta::new(
        tr(ptr_i32),
        OptSymId::NONE,
        LocalFlags::empty(),
        2,
    ));
    let lit = b.emit_lit_i64(42, tr(TermId::I32), SPAN);
    let let_x = b.emit_let(l_x, lit, tr(TermId::UNIT), SPAN);
    let x_e = b.emit_local(l_x, tr(TermId::I32), SPAN);
    let x_ref = b.emit_address_of(x_e, tr(ptr_i32), SPAN);
    let cap_e = b.emit_local(l_cap, tr(ptr_i32), SPAN);
    let cap_rd = b.emit_read_ptr(cap_e, tr(TermId::I32), SPAN);
    let clos_e = b.emit_closure(
        &[],
        &[CaptureSpec {
            binding: l_cap,
            ty: tr(ptr_i32),
            initializer: x_ref,
        }],
        cap_rd,
        tr(clos_ptr_ty),
        SPAN,
    );
    let var = b.emit_variant(wrap_enum_decl, 0, &[clos_e], tr(wrap_enum_ty), SPAN);
    let root = b.emit_block(&[let_x], var, tr(wrap_enum_ty), SPAN);
    attach_body(&fcu, esc_enum, b.finish(root));

    let diag = verify_unit(&mut pt, VerifyKey::Decl(esc_enum), &provider)
        .expect_err("enum-wrapped closure capturing local ptr must fail with E7306");
    assert_eq!(
        fcu.diags.get(diag).unwrap().code,
        Some(diag_code::LOCAL_ADDRESS_ESCAPE)
    );

    // 5. Positive: closure capturing a Copy `i32` by value escaping block and invoked -> passes!
    let copy_clos_ok = alloc_fn_decl(
        &fcu,
        ModuleId(0),
        "copy_closure_ok",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    let mut b = new_builder(copy_clos_ok, ContractBoundary::Private);
    let l_f = b.push_local(LocalMeta::new(
        tr(clos_copy_ty),
        OptSymId::NONE,
        LocalFlags::empty(),
        1,
    ));
    let l_x = b.push_local(LocalMeta::new(
        tr(TermId::I32),
        OptSymId::NONE,
        LocalFlags::empty(),
        2,
    ));
    let l_cap = b.push_local(LocalMeta::new(
        tr(TermId::I32),
        OptSymId::NONE,
        LocalFlags::empty(),
        3,
    ));
    let lit = b.emit_lit_i64(7, tr(TermId::I32), SPAN);
    let let_x = b.emit_let(l_x, lit, tr(TermId::UNIT), SPAN);
    let x_e = b.emit_local(l_x, tr(TermId::I32), SPAN);
    let cap_e = b.emit_local(l_cap, tr(TermId::I32), SPAN);
    let clos_e = b.emit_closure(
        &[],
        &[CaptureSpec {
            binding: l_cap,
            ty: tr(TermId::I32),
            initializer: x_e,
        }],
        cap_e,
        tr(clos_copy_ty),
        SPAN,
    );
    let inner_blk = b.emit_block(&[let_x], clos_e, tr(clos_copy_ty), SPAN);
    let let_f = b.emit_let(l_f, inner_blk, tr(TermId::UNIT), SPAN);
    let f_e = b.emit_local(l_f, tr(clos_copy_ty), SPAN);
    let call_f = b.emit_call_simple(f_e, &[], tr(TermId::I32), SPAN);
    let root = b.emit_block(&[let_f], call_f, tr(TermId::I32), SPAN);
    attach_body(&fcu, copy_clos_ok, b.finish(root));

    verify_unit(&mut pt, VerifyKey::Decl(copy_clos_ok), &provider)
        .expect("Copy-capturing escaping closure must pass cleanly");
}

#[test]
fn value_receiver_summary_preserves_physical_read() {
    let fcu = Fcu::new(1);
    let provider = FcuVerifyProvider::new();
    let receiver = intern_ptr(&fcu, TermId::I32);
    let decl = alloc_fn_decl(
        &fcu,
        ModuleId(0),
        "observe",
        ContractBoundary::TraitMethod,
        DeclFlags::IS_PURE,
    );
    let sig = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Function {
            params: &[ParamSpec {
                ty: receiver,
                sort: Sort::Runtime,
            }],
            result: TermId::I32,
        },
    );
    fcu.decls.sigs.publish(
        decl.0,
        DeclSigData {
            sig,
            type_params: ExtraSlice::EMPTY,
            normal_params: ExtraSlice::EMPTY,
            param_domains: ExtraSlice::EMPTY,
            capabilities: ExtraSlice::EMPTY,
            requirements: ExtraSlice::EMPTY,
            result_guarantees: ExtraSlice::EMPTY,
            defaults: ExtraSlice::EMPTY,
            lexical_plan_id: 0,
            safety_level: SafetyLevel::Safe,
            attrs: DeclAttrBits::VALUE_RECEIVER,
        },
    );
    let mut b = new_builder(decl, ContractBoundary::TraitMethod);
    let param = b.push_param(tr(receiver), OptSymId::NONE, false);
    let address = b.emit_local(param, tr(receiver), SPAN);
    let read = b.emit_read_ptr(address, tr(TermId::I32), SPAN);
    attach_body(&fcu, decl, b.finish(read));
    let mut pt = fcu.per_thread(ThreadId::MAIN);
    let sid = verify_unit(&mut pt, VerifyKey::Decl(decl), &provider).unwrap();
    let summary = fcu.summaries.get(sid).unwrap();
    assert!(summary.flags.contains(VerifyFlags::IS_PURE));
    assert!(summary.purity_tier >= PurityTier::P4 as u8);
    assert_eq!(summary.memory_effect_enum(), MemoryEffect::ArgMemRead);
    let reads = decode_footprint(fcu.summaries.extra_slice(summary.footprint));
    assert_eq!(reads.len(), 1);
    assert_eq!(reads[0].kind, FootprintKind::Read);
    assert_eq!(reads[0].root_kind, FootprintRootKind::Param);
    assert_eq!(reads[0].slot, 0);
}

#[test]
fn issue_0032_nested_pointer_deref_and_issue_0037_abort_terminates() {
    let fcu = Fcu::new(1);
    let provider = FcuVerifyProvider::new();
    let ptr_i32 = intern_ptr(&fcu, TermId::I32);
    let ptr_ptr_i32 = intern_ptr(&fcu, ptr_i32);
    let mut pt = fcu.per_thread(ThreadId::MAIN);

    // 1. Direct pointer write: `fn direct_write(p: *i32) { p.* = 7; }` -> ArgMemReadWrite.
    let direct_decl = alloc_fn_decl(
        &fcu,
        ModuleId(0),
        "direct_write",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    let mut b = new_builder(direct_decl, ContractBoundary::Private);
    let p0 = b.push_param(tr(ptr_i32), OptSymId::NONE, false);
    let p_e = b.emit_local(p0, tr(ptr_i32), SPAN);
    let lit = b.emit_lit_i64(7, tr(TermId::I32), SPAN);
    let wr = b.emit_write_ptr(p_e, lit, tr(TermId::UNIT), SPAN);
    attach_body(&fcu, direct_decl, b.finish(wr));
    let sid_direct = verify_unit(&mut pt, VerifyKey::Decl(direct_decl), &provider)
        .expect("direct_write must verify");
    let sum_direct = fcu.summaries.get(sid_direct).unwrap();
    assert_eq!(
        sum_direct.memory_effect_enum(),
        MemoryEffect::ArgMemReadWrite
    );

    // 2. Nested double-pointer write: `fn nested_write(pp: **i32) { pp.*.* = 7; }` -> Unknown!
    let nested_decl = alloc_fn_decl(
        &fcu,
        ModuleId(0),
        "nested_write",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    let mut b = new_builder(nested_decl, ContractBoundary::Private);
    let pp0 = b.push_param(tr(ptr_ptr_i32), OptSymId::NONE, false);
    let pp_e = b.emit_local(pp0, tr(ptr_ptr_i32), SPAN);
    let loaded_p = b.emit_read_ptr(pp_e, tr(ptr_i32), SPAN);
    let lit = b.emit_lit_i64(7, tr(TermId::I32), SPAN);
    let wr = b.emit_write_ptr(loaded_p, lit, tr(TermId::UNIT), SPAN);
    attach_body(&fcu, nested_decl, b.finish(wr));
    let sid_nested = verify_unit(&mut pt, VerifyKey::Decl(nested_decl), &provider)
        .expect("nested_write must verify");
    let sum_nested = fcu.summaries.get(sid_nested).unwrap();
    assert_eq!(
        sum_nested.memory_effect_enum(),
        MemoryEffect::Unknown,
        "Issue 0032: nested `pp.*.* = 7` MUST NOT be classified as ArgMemReadWrite"
    );

    // 3. Nested double-pointer read: `fn nested_read(pp: **i32) -> i32 { pp.*.* }` -> ReadOnly!
    let nested_rd_decl = alloc_fn_decl(
        &fcu,
        ModuleId(0),
        "nested_read",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    let mut b = new_builder(nested_rd_decl, ContractBoundary::Private);
    let pp0 = b.push_param(tr(ptr_ptr_i32), OptSymId::NONE, false);
    let pp_e = b.emit_local(pp0, tr(ptr_ptr_i32), SPAN);
    let loaded_p = b.emit_read_ptr(pp_e, tr(ptr_i32), SPAN);
    let rd = b.emit_read_ptr(loaded_p, tr(TermId::I32), SPAN);
    attach_body(&fcu, nested_rd_decl, b.finish(rd));
    let sid_rd = verify_unit(&mut pt, VerifyKey::Decl(nested_rd_decl), &provider)
        .expect("nested_read must verify");
    let sum_rd = fcu.summaries.get(sid_rd).unwrap();
    assert_eq!(
        sum_rd.memory_effect_enum(),
        MemoryEffect::ReadOnly,
        "Issue 0032: nested `pp.*.*` read MUST be promoted to ReadOnly (not ArgMemRead)"
    );

    // 4. Issue 0037: `NoReturn` / trap intrinsic MUST NOT set `VerifyFlags::TERMINATES`!
    let trap_sym = fcu.pool.intern_sym(ThreadId::MAIN, "trap");
    let trap_decl = alloc_fn_decl(
        &fcu,
        ModuleId(0),
        "do_abort",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    let mut b = new_builder(trap_decl, ContractBoundary::Private);
    let trap_e = b.emit_intrinsic(
        DeclId(0x4249_4C54),
        trap_sym.0,
        None,
        &[],
        tr(TermId::NEVER),
        SPAN,
    );
    attach_body(&fcu, trap_decl, b.finish(trap_e));
    let sid_trap =
        verify_unit(&mut pt, VerifyKey::Decl(trap_decl), &provider).expect("do_abort must verify");
    let sum_trap = fcu.summaries.get(sid_trap).unwrap();
    assert!(
        !sum_trap.flags.contains(VerifyFlags::TERMINATES),
        "Issue 0037: abort/trap/NoReturn function MUST NOT be marked TERMINATES (willreturn)"
    );
    assert!(
        !sum_trap.flags.contains(VerifyFlags::NO_TRAP_OR_UNWIND),
        "Issue 0037: abort/trap function MUST NOT be marked NO_TRAP_OR_UNWIND"
    );
}

#[test]
fn issue_0022_connect_and_closure_escape_unit() {
    let fcu = Fcu::new(1);
    let provider = FcuVerifyProvider::new();
    let ptr_i32 = intern_ptr(&fcu, TermId::I32);
    let ptr_ptr_i32 = intern_ptr(&fcu, ptr_i32);
    let mut pt = fcu.per_thread(ThreadId::MAIN);

    // 1. Private `fn stash(out: **i32, p: *i32) { out.* = p; }` MUST record `FootprintKind::Connect`
    //    and mark `p` captured (no NOCAPTURE).
    let stash_priv = alloc_fn_decl(
        &fcu,
        ModuleId(0),
        "stash_priv",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    let mut b = new_builder(stash_priv, ContractBoundary::Private);
    let p_out = b.push_param(tr(ptr_ptr_i32), OptSymId::NONE, false);
    let p_val = b.push_param(tr(ptr_i32), OptSymId::NONE, false);
    let out_e = b.emit_local(p_out, tr(ptr_ptr_i32), SPAN);
    let val_e = b.emit_local(p_val, tr(ptr_i32), SPAN);
    let wr = b.emit_write_ptr(out_e, val_e, tr(TermId::UNIT), SPAN);
    attach_body(&fcu, stash_priv, b.finish(wr));
    let sid_stash = verify_unit(&mut pt, VerifyKey::Decl(stash_priv), &provider)
        .expect("private stash must verify");
    let sum_stash = fcu.summaries.get(sid_stash).unwrap();
    let fps = decode_footprint(fcu.summaries.extra_slice(sum_stash.footprint));
    assert!(
        fps.iter().any(|fp| fp.kind == FootprintKind::Connect
            && fp.root_kind == FootprintRootKind::Param
            && fp.slot == 1
            && fp.field_or_target == fcu_verify::Projection::ConnectTarget(0)),
        "expected Connect(Param(1) -> Param(0)) in stash_priv footprint, got: {fps:?}"
    );

    // 2. Public `pub fn stash_pub(out: **i32, p: *i32) { out.* = p; }` without `outcomes` -> E7301.
    let stash_pub = alloc_fn_decl(
        &fcu,
        ModuleId(0),
        "stash_pub",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    let mut b = new_builder(stash_pub, ContractBoundary::Public);
    let p_out = b.push_param(tr(ptr_ptr_i32), OptSymId::NONE, false);
    let p_val = b.push_param(tr(ptr_i32), OptSymId::NONE, false);
    let out_e = b.emit_local(p_out, tr(ptr_ptr_i32), SPAN);
    let val_e = b.emit_local(p_val, tr(ptr_i32), SPAN);
    let wr = b.emit_write_ptr(out_e, val_e, tr(TermId::UNIT), SPAN);
    attach_body(&fcu, stash_pub, b.finish(wr));
    let err = verify_unit(&mut pt, VerifyKey::Decl(stash_pub), &provider)
        .expect_err("unannotated pub fn performing Connect MUST fail with E7301");
    assert_eq!(
        fcu.diags.get(err).unwrap().code,
        Some(diag_code::OUTCOME_FOOTPRINT_EXCEEDED)
    );
}

#[test]
fn issue_0040d_nested_assign_place_linear_and_drop() {
    let mut fcu = Fcu::new(1);
    let mut provider = FcuVerifyProvider::new();

    // Register a `Linear` trait and `impl Linear for Tok`.
    let lin_sym = fcu.pool.intern_sym(ThreadId::MAIN, "Linear");
    let lin_trait = fcu.decls.alloc_static_decl(DeclMeta {
        pkg: PackageId(0),
        kind: DeclKind::Trait,
        boundary: ContractBoundary::Public,
        file: FileId(0),
        module: ModuleId(0),
        flags: DeclFlags::IS_PUBLIC,
        hir_item: 0,
        name: lin_sym,
        parent: OptDeclId::NONE,
        stable_hash: StableDefHash128::ZERO,
    });
    fcu.protocols.linear_trait = Some(lin_trait);

    let (tok_decl, tok_ty) = alloc_nominal_struct_with_fields(&fcu, "Tok", &[("id", TermId::I32)]);
    let lin_impl = alloc_fn_decl(
        &fcu,
        ModuleId(0),
        "impl_linear_tok",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    fcu.decls.impls.publish(
        lin_impl.0,
        fcu::ImplHeaderData {
            trait_decl: lin_trait,
            subject: tok_ty,
            type_params: ExtraSlice::EMPTY,
            clauses: ExtraSlice::EMPTY,
            phase: fcu::ImplPhase::Runtime,
            named_impl: OptSymId::NONE,
            assoc_recipes: ExtraSlice::EMPTY,
            methods: ExtraSlice::EMPTY,
        },
    );
    fcu.impl_index.publish_bucket(
        lin_trait,
        fcu::TypeHeadKey::nominal(tok_decl),
        vec![lin_impl],
    );

    let (inner_lin_decl, inner_lin_ty) =
        alloc_nominal_struct_with_fields(&fcu, "InnerLin", &[("tok", tok_ty)]);
    let (outer_lin_decl, outer_lin_ty) =
        alloc_nominal_struct_with_fields(&fcu, "OuterLin", &[("inner", inner_lin_ty)]);

    // 1. Overwriting nested `o.inner.tok = new_tok` on a live `Linear` field -> E7409.
    let bad_nested_lin = alloc_fn_decl(
        &fcu,
        ModuleId(0),
        "bad_nested_linear_overwrite",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    let mut b = new_builder(bad_nested_lin, ContractBoundary::Private);
    let p_o = b.push_param(tr(outer_lin_ty), OptSymId::NONE, true);
    let p_t = b.push_param(tr(tok_ty), OptSymId::NONE, false);
    let t_e = b.emit_local(p_t, tr(tok_ty), SPAN);
    let assign_nested = b.emit_assign(
        p_o,
        &[
            body_ir::PlaceField {
                owner: body_ir::FieldOwner::Nominal(outer_lin_decl),
                index: 0,
            },
            body_ir::PlaceField {
                owner: body_ir::FieldOwner::Nominal(inner_lin_decl),
                index: 0,
            },
        ],
        t_e,
        tr(TermId::UNIT),
        SPAN,
    );
    let o_ret = b.emit_local(p_o, tr(outer_lin_ty), SPAN);
    let root = b.emit_block(&[assign_nested], o_ret, tr(outer_lin_ty), SPAN);
    attach_body(&fcu, bad_nested_lin, b.finish(root));

    let mut pt = fcu.per_thread(ThreadId::MAIN);
    let err = verify_unit(&mut pt, VerifyKey::Decl(bad_nested_lin), &provider)
        .expect_err("overwriting live nested Linear field o.inner.tok must fail with E7409");
    assert_eq!(
        fcu.diags.get(err).unwrap().code,
        Some(diag_code::LINEAR_NOT_CONSUMED)
    );

    // 2. Overwriting nested `o.inner.t = new_trace` on a live `Drop` field emits `DropPartialField`.
    let (_, trace_ty) = alloc_nominal_struct_with_fields(&fcu, "Trace", &[("id", TermId::I32)]);
    provider.mark_affine_drop(trace_ty);
    let (inner_d_decl, inner_d_ty) =
        alloc_nominal_struct_with_fields(&fcu, "InnerDrop", &[("t", trace_ty)]);
    provider.mark_affine_drop(inner_d_ty);
    let (outer_d_decl, outer_d_ty) =
        alloc_nominal_struct_with_fields(&fcu, "OuterDrop", &[("inner", inner_d_ty)]);
    provider.mark_affine_drop(outer_d_ty);

    let ok_nested_drop = alloc_fn_decl(
        &fcu,
        ModuleId(0),
        "ok_nested_drop_overwrite",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    let mut b = new_builder(ok_nested_drop, ContractBoundary::Private);
    let p_od = b.push_param(tr(outer_d_ty), OptSymId::NONE, true);
    let p_td = b.push_param(tr(trace_ty), OptSymId::NONE, false);
    let td_e = b.emit_local(p_td, tr(trace_ty), SPAN);
    let assign_d = b.emit_assign(
        p_od,
        &[
            body_ir::PlaceField {
                owner: body_ir::FieldOwner::Nominal(outer_d_decl),
                index: 0,
            },
            body_ir::PlaceField {
                owner: body_ir::FieldOwner::Nominal(inner_d_decl),
                index: 0,
            },
        ],
        td_e,
        tr(TermId::UNIT),
        SPAN,
    );
    let ret_unit = b.emit_unit(tr(TermId::UNIT), SPAN);
    let root = b.emit_block(&[assign_d], ret_unit, tr(TermId::UNIT), SPAN);
    attach_body(&fcu, ok_nested_drop, b.finish(root));

    let sid = verify_unit(&mut pt, VerifyKey::Decl(ok_nested_drop), &provider)
        .expect("nested Drop overwrite must verify cleanly");
    let sum = fcu.summaries.get(sid).unwrap();
    let plan = decode_cleanup_plan(fcu.summaries.extra_slice(sum.cleanup_sites));
    assert!(
        plan.sites.iter().any(|s| s.expr_id == assign_d.0
            && s.action == CleanupAction::DropPartialField
            && s.local == p_od
            && s.drop_ty == trace_ty),
        "expected DropPartialField cleanup site on nested AssignPlace for Trace, got: {:?}",
        plan.sites
    );
}

#[test]
fn issue_0043a_capturing_tail_resume_emits_arm_cleanup_site() {
    let fcu = Fcu::new(1);
    let mut provider = FcuVerifyProvider::new();
    let (trace_decl, trace_ty) =
        alloc_nominal_struct_with_fields(&fcu, "ArmTrace", &[("id", TermId::I32)]);
    provider.mark_affine_drop(trace_ty);

    let ask_sym = fcu.pool.intern_sym(ThreadId::MAIN, "ask");
    let ask_decl = fcu.decls.alloc_static_decl(DeclMeta {
        pkg: PackageId(0),
        kind: DeclKind::EffectOp,
        boundary: ContractBoundary::Public,
        file: FileId(0),
        module: ModuleId(0),
        flags: DeclFlags::IS_PUBLIC,
        hir_item: 0,
        name: ask_sym,
        parent: OptDeclId::NONE,
        stable_hash: StableDefHash128::ZERO,
    });
    let fn_decl = alloc_fn_decl(
        &fcu,
        ModuleId(0),
        "capturing_tail_resume_cleanup",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    let mut b = new_builder(fn_decl, ContractBoundary::Private);
    let p_init = b.push_param(tr(trace_ty), OptSymId::NONE, false);
    let l_k = b.push_local(LocalMeta::new(
        tr(TermId::CONTINUATION),
        OptSymId::NONE,
        LocalFlags::empty(),
        2,
    ));
    let l_arm = b.push_local(LocalMeta::new(
        tr(trace_ty),
        OptSymId::NONE,
        LocalFlags::empty(),
        2,
    ));
    let comp_lit = b.emit_lit_i64(0, tr(TermId::I32), SPAN);
    let p_k = b.pat_binding(l_k, body_ir::PatId::NONE, SPAN);
    let init_e = b.emit_local(p_init, tr(trace_ty), SPAN);
    // Keep p_init consumed outside by constructing an arm-local inside arm via param copy/lit:
    // use a dedicated `let l_arm = <record>` so outer `p_init` is not moved in repeatable arm!
    let _ = init_e;
    let id_lit = b.emit_lit_i64(1, tr(TermId::I32), SPAN);
    let arm_val = b.emit_record(trace_decl, &[id_lit], tr(trace_ty), SPAN);
    let let_arm = b.emit_let(l_arm, arm_val, tr(TermId::UNIT), SPAN);
    let ten = b.emit_lit_i64(10, tr(TermId::I32), SPAN);
    let resume_e = b.emit_effect_resume(ten, tr(TermId::I32), SPAN);
    let arm_body = b.emit_block(&[let_arm], resume_e, tr(TermId::I32), SPAN);
    let handle_e = b.emit_effect_handle(
        comp_lit,
        &[body_ir::EffectHandlerInput {
            operation: body_ir::EffectOp {
                declaration: ask_decl,
                arguments: ExtraSlice::EMPTY,
            },
            abi: body_ir::EffectAbi::Capturing,
            is_inline: false,
            fallback: None,
            signature: tr(TermId::VOID),
            arms: &[MatchArmRef {
                pattern: p_k,
                guard: ExprId::NONE,
                body: arm_body,
            }],
        }],
        &[],
        tr(TermId::I32),
        SPAN,
    );
    attach_body(&fcu, fn_decl, b.finish(handle_e));

    let mut pt = fcu.per_thread(ThreadId::MAIN);
    let sid = verify_unit(&mut pt, VerifyKey::Decl(fn_decl), &provider)
        .expect("capturing tail resume with arm-local Drop must verify cleanly");
    let sum = fcu.summaries.get(sid).unwrap();
    let plan = decode_cleanup_plan(fcu.summaries.extra_slice(sum.cleanup_sites));
    let arm_drops: Vec<_> = plan
        .sites
        .iter()
        .filter(|s| s.local == l_arm && s.action == CleanupAction::ScopeExitDrop)
        .collect();
    assert_eq!(
        arm_drops.len(),
        1,
        "expected exactly one ScopeExitDrop for arm_local on EffectResume (no leak, no double-drop), got: {:?}",
        plan.sites
    );
    assert_eq!(
        arm_drops[0].expr_id, resume_e.0,
        "arm_local drop must be scheduled on EffectResume expr e{}, got e{}",
        resume_e.0, arm_drops[0].expr_id
    );
}

#[test]
fn issue_0057_continuation_not_copy_and_emits_drop_glue() {
    let fcu = Fcu::new(1);
    let provider = FcuVerifyProvider::default();

    let opt_cont = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Optional(TermId::CONTINUATION));
    let tup_cont = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Tuple(&[TermId::CONTINUATION, TermId::I32]),
    );
    let err_cont = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::ErrorResult {
            errors: &[TermId::I32],
            result: TermId::CONTINUATION,
        },
    );
    let (_, hold_k_ty) = alloc_nominal_struct_with_fields(&fcu, "HoldK", &[("k", opt_cont)]);

    // Issue 0057: `Primitive::Continuation` and all composites containing it are non-Copy and
    // require drop glue (so `cont_drop_abort` runs when an unconsumed continuation leaves scope).
    assert!(!fcu_verify::default_is_copy_type(
        &fcu,
        TermId::CONTINUATION
    ));
    assert!(!fcu_verify::default_is_copy_type(&fcu, opt_cont));
    assert!(!fcu_verify::default_is_copy_type(&fcu, tup_cont));
    assert!(!fcu_verify::default_is_copy_type(&fcu, err_cont));
    assert!(!fcu_verify::default_is_copy_type(&fcu, hold_k_ty));

    assert!(fcu_verify::default_needs_drop_type(
        &fcu,
        TermId::CONTINUATION
    ));
    assert!(fcu_verify::default_needs_drop_type(&fcu, opt_cont));
    assert!(fcu_verify::default_needs_drop_type(&fcu, tup_cont));
    assert!(fcu_verify::default_needs_drop_type(&fcu, err_cont));
    assert!(fcu_verify::default_needs_drop_type(&fcu, hold_k_ty));

    // Sub-case A: copying `?Continuation` twice in safe code must fail with `E7402`.
    let bad_copy_decl = alloc_fn_decl(
        &fcu,
        ModuleId(0),
        "copy_opt_cont",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    let mut b_bad = new_builder(bad_copy_decl, ContractBoundary::Private);
    let p_opt = b_bad.push_param(tr(opt_cont), OptSymId::NONE, false);
    let l_k1 = b_bad.push_local(LocalMeta::new(
        tr(opt_cont),
        OptSymId::NONE,
        LocalFlags::empty(),
        1,
    ));
    let l_k2 = b_bad.push_local(LocalMeta::new(
        tr(opt_cont),
        OptSymId::NONE,
        LocalFlags::empty(),
        1,
    ));
    let r1 = b_bad.emit_local(p_opt, tr(opt_cont), SPAN);
    let s1 = b_bad.emit_let(l_k1, r1, tr(TermId::UNIT), SPAN);
    let r2 = b_bad.emit_local(p_opt, tr(opt_cont), SPAN);
    let s2 = b_bad.emit_let(l_k2, r2, tr(TermId::UNIT), SPAN);
    let unit_val = b_bad.emit_unit(tr(TermId::UNIT), SPAN);
    let blk_bad = b_bad.emit_block(&[s1, s2], unit_val, tr(TermId::UNIT), SPAN);
    attach_body(&fcu, bad_copy_decl, b_bad.finish(blk_bad));

    let mut pt = fcu.per_thread(ThreadId::MAIN);
    let err = verify_unit(&mut pt, VerifyKey::Decl(bad_copy_decl), &provider)
        .expect_err("copying `?Continuation` twice must fail with E7402");
    assert_eq!(
        fcu.diags.get(err).unwrap().code,
        Some(diag_code::DOUBLE_MOVE)
    );

    // Sub-case B: an unmoved `saved: ?Continuation` leaving scope must emit `ScopeExitDrop`
    // and register `opt_cont` in `drop_glue_roots`.
    let drop_decl = alloc_fn_decl(
        &fcu,
        ModuleId(0),
        "drop_opt_cont",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    let mut b_drop = new_builder(drop_decl, ContractBoundary::Private);
    let p_saved = b_drop.push_param(tr(opt_cont), OptSymId::NONE, false);
    let l_local = b_drop.push_local(LocalMeta::new(
        tr(opt_cont),
        OptSymId::NONE,
        LocalFlags::empty(),
        1,
    ));
    let mv = b_drop.emit_local(p_saved, tr(opt_cont), SPAN);
    let st = b_drop.emit_let(l_local, mv, tr(TermId::UNIT), SPAN);
    let ret = b_drop.emit_lit_i64(42, tr(TermId::I32), SPAN);
    let blk_drop = b_drop.emit_block(&[st], ret, tr(TermId::I32), SPAN);
    attach_body(&fcu, drop_decl, b_drop.finish(blk_drop));

    let sid = verify_unit(&mut pt, VerifyKey::Decl(drop_decl), &provider)
        .expect("single move of `?Continuation` followed by scope exit drop must verify");
    let sum = fcu.summaries.get(sid).unwrap();
    let plan = decode_cleanup_plan(fcu.summaries.extra_slice(sum.cleanup_sites));
    assert!(
        plan.sites
            .iter()
            .any(|s| s.local == l_local && s.action == CleanupAction::ScopeExitDrop),
        "expected ScopeExitDrop for unmoved `?Continuation` local, got: {:?}",
        plan.sites
    );
    assert!(
        plan.drop_glue_roots.contains(&opt_cont),
        "expected `?Continuation` in drop_glue_roots, got: {:?}",
        plan.drop_glue_roots
    );
}

// ============================================================================
// Wave 1D Soundness, Purity, Escape, De-specialization & Determinism Tests
// ============================================================================

#[test]
fn snd_05_01_syntactic_decreases_never_grants_terminates_or_p5() {
    let fcu = Fcu::new(1);
    let provider = FcuVerifyProvider::new();
    let mut pt = fcu.per_thread(ThreadId::MAIN);

    // Case A: Divergent loop with syntactic `decreases 1` MUST NOT get `TERMINATES` or `P5`.
    let spin_decl = alloc_fn_decl(
        &fcu,
        ModuleId(0),
        "spin_with_fake_decreases",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    let mut b = new_builder(spin_decl, ContractBoundary::Public);
    let one = b.emit_lit_i64(1, tr(TermId::I32), SPAN);
    let dec = b.emit_predicate(
        PredicateKind::Check,
        Some(body_ir::PredicateRole::LoopDecreases),
        one,
        tr(TermId::I32),
        SPAN,
    );
    let lp = b.emit_loop(body_ir::LocalIdx(0), dec, tr(TermId::UNIT), SPAN);
    let ret = b.emit_lit_i64(0, tr(TermId::I32), SPAN);
    let root = b.emit_block(&[lp], ret, tr(TermId::I32), SPAN);
    attach_body(&fcu, spin_decl, b.finish(root));

    let sid = verify_unit(&mut pt, VerifyKey::Decl(spin_decl), &provider)
        .expect("non-verified loop with decreases should verify without ICE");
    let sum = fcu.summaries.get(sid).unwrap();
    assert!(
        !sum.flags.contains(VerifyFlags::TERMINATES),
        "SND-05-01: unproven syntactic `decreases` on loop MUST NOT set TERMINATES (willreturn UB)"
    );
    assert!(
        (sum.purity_tier as u8) <= (PurityTier::P4 as u8),
        "SND-05-01: unproven loop must be capped at <= P4, got {:?}",
        sum.purity_tier
    );

    // Case B: Direct self-recursion with function-level `decreases n` MUST NOT get `TERMINATES`.
    let rec_decl = alloc_fn_decl(
        &fcu,
        ModuleId(0),
        "rec_with_fake_decreases",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    let mut b = new_builder(rec_decl, ContractBoundary::Public);
    let p_n = b.push_param(tr(TermId::I32), OptSymId::NONE, false);
    let dec_n = b.emit_local(p_n, tr(TermId::I32), SPAN);
    b.set_decreases(&[dec_n]);
    let fn_ref = b.emit_function(rec_decl, tr(TermId::VOID), SPAN);
    let arg_n = b.emit_local(p_n, tr(TermId::I32), SPAN);
    let call = b.emit_call_simple(fn_ref, &[arg_n], tr(TermId::I32), SPAN);
    attach_body(&fcu, rec_decl, b.finish(call));

    let sid_rec = verify_unit(&mut pt, VerifyKey::Decl(rec_decl), &provider)
        .expect("self-recursive fn with syntactic decreases should verify");
    let sum_rec = fcu.summaries.get(sid_rec).unwrap();
    assert!(
        !sum_rec.flags.contains(VerifyFlags::TERMINATES),
        "SND-05-01: unproven syntactic `decreases` on self-recursion MUST NOT set TERMINATES"
    );
    assert!(
        (sum_rec.purity_tier as u8) <= (PurityTier::P4 as u8),
        "SND-05-01: unproven self-recursion must be capped at <= P4, got {:?}",
        sum_rec.purity_tier
    );
}

#[test]
fn snd_05_02_text_origin_joins_later_branches_and_mutable_locals() {
    let fcu = Fcu::new(1);
    let provider = FcuVerifyProvider::new();
    let mut pt = fcu.per_thread(ThreadId::MAIN);

    let make_str_decl = alloc_fn_decl(
        &fcu,
        ModuleId(0),
        "buf_to_str",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    let u8_ptr = intern_ptr(&fcu, TermId::U8);
    let sig_ty = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Function {
            params: &[ParamSpec {
                ty: u8_ptr,
                sort: Sort::Runtime,
            }],
            result: TermId::STR,
        },
    );
    fcu.decls.sigs.publish(
        make_str_decl.0,
        DeclSigData {
            sig: sig_ty,
            type_params: ExtraSlice::EMPTY,
            normal_params: ExtraSlice::EMPTY,
            param_domains: ExtraSlice::EMPTY,
            capabilities: ExtraSlice::EMPTY,
            requirements: ExtraSlice::EMPTY,
            result_guarantees: ExtraSlice::EMPTY,
            defaults: ExtraSlice::EMPTY,
            lexical_plan_id: 0,
            safety_level: SafetyLevel::Safe,
            attrs: DeclAttrBits::empty(),
        },
    );

    // Case A: `if cond { "ok" } else { local_s }` — constant first branch must NOT mask local buffer.
    let if_decl = alloc_fn_decl(
        &fcu,
        ModuleId(0),
        "if_later_branch_escape",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    let mut b = new_builder(if_decl, ContractBoundary::Private);
    b.header.flags |= BodyFlags::MENTIONS_STR;
    let p_cond = b.push_param(tr(TermId::BOOL), OptSymId::NONE, false);
    let l_buf = b.push_local(LocalMeta::new(
        tr(TermId::U8),
        OptSymId::NONE,
        LocalFlags::empty(),
        1,
    ));
    let l_s = b.push_local(LocalMeta::new(
        tr(TermId::STR),
        OptSymId::NONE,
        LocalFlags::empty(),
        1,
    ));
    let byte_lit = b.emit_lit_u64(65, tr(TermId::U8), SPAN);
    let arr = b.emit_array(&[byte_lit], tr(TermId::U8), SPAN);
    let let_buf = b.emit_let(l_buf, arr, tr(TermId::UNIT), SPAN);
    let buf_local = b.emit_local(l_buf, tr(TermId::U8), SPAN);
    let buf_addr = b.emit_address_of(buf_local, tr(u8_ptr), SPAN);
    let mk_ref = b.emit_function(make_str_decl, tr(sig_ty), SPAN);
    let mk_call = b.emit_call_simple(mk_ref, &[buf_addr], tr(TermId::STR), SPAN);
    let let_s = b.emit_let(l_s, mk_call, tr(TermId::UNIT), SPAN);
    let ok_sym = fcu.pool.intern_sym(ThreadId::MAIN, "ok");
    let lit_ok = b.emit_lit_str(ok_sym, tr(TermId::STR), SPAN);
    let s_use = b.emit_local(l_s, tr(TermId::STR), SPAN);
    let cond_use = b.emit_local(p_cond, tr(TermId::BOOL), SPAN);
    let if_e = b.emit_if(cond_use, lit_ok, s_use, tr(TermId::STR), SPAN);
    let root = b.emit_block(&[let_buf, let_s], if_e, tr(TermId::STR), SPAN);
    attach_body(&fcu, if_decl, b.finish(root));

    let err = verify_unit(&mut pt, VerifyKey::Decl(if_decl), &provider)
        .expect_err("SND-05-02: if else-branch local buffer str escape must fail E7505");
    assert_eq!(
        fcu.diags.get(err).unwrap().code,
        Some(diag_code::TEXT_REGION_ESCAPE)
    );

    // Case B: `var s = local_s; if cond { s = "ok"; } s` — branch reassignment must NOT erase LocalBuffer.
    let assign_decl = alloc_fn_decl(
        &fcu,
        ModuleId(0),
        "assign_branch_escape",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    let mut b = new_builder(assign_decl, ContractBoundary::Private);
    b.header.flags |= BodyFlags::MENTIONS_STR;
    let p_cond = b.push_param(tr(TermId::BOOL), OptSymId::NONE, false);
    let l_buf = b.push_local(LocalMeta::new(
        tr(TermId::U8),
        OptSymId::NONE,
        LocalFlags::empty(),
        1,
    ));
    let l_s = b.push_local(LocalMeta::new(
        tr(TermId::STR),
        OptSymId::NONE,
        LocalFlags::MUTABLE,
        1,
    ));
    let byte_lit = b.emit_lit_u64(66, tr(TermId::U8), SPAN);
    let arr = b.emit_array(&[byte_lit], tr(TermId::U8), SPAN);
    let let_buf = b.emit_let(l_buf, arr, tr(TermId::UNIT), SPAN);
    let buf_local = b.emit_local(l_buf, tr(TermId::U8), SPAN);
    let buf_addr = b.emit_address_of(buf_local, tr(u8_ptr), SPAN);
    let mk_ref = b.emit_function(make_str_decl, tr(sig_ty), SPAN);
    let mk_call = b.emit_call_simple(mk_ref, &[buf_addr], tr(TermId::STR), SPAN);
    let let_s = b.emit_let(l_s, mk_call, tr(TermId::UNIT), SPAN);
    let lit_ok = b.emit_lit_str(ok_sym, tr(TermId::STR), SPAN);
    let set_ok = b.emit_assign(l_s, &[], lit_ok, tr(TermId::UNIT), SPAN);
    let cond_use = b.emit_local(p_cond, tr(TermId::BOOL), SPAN);
    let if_e = b.emit_if(cond_use, set_ok, ExprId::NONE, tr(TermId::UNIT), SPAN);
    let s_ret = b.emit_local(l_s, tr(TermId::STR), SPAN);
    let root = b.emit_block(&[let_buf, let_s, if_e], s_ret, tr(TermId::STR), SPAN);
    attach_body(&fcu, assign_decl, b.finish(root));

    let err = verify_unit(&mut pt, VerifyKey::Decl(assign_decl), &provider).expect_err(
        "SND-05-02: conditional overwrite to constant must not erase LocalBuffer escape",
    );
    assert_eq!(
        fcu.diags.get(err).unwrap().code,
        Some(diag_code::TEXT_REGION_ESCAPE)
    );
}

#[test]
fn snd_05_03_field_level_volatile_downgrades_purity_and_memory_effect() {
    let fcu = Fcu::new(1);
    let mut provider = FcuVerifyProvider::new();
    let mut pt = fcu.per_thread(ThreadId::MAIN);

    let (mixed_decl, mixed_ty) = alloc_nominal_struct_with_fields(
        &fcu,
        "MixedVolatile",
        &[("normal", TermId::I32), ("mmio", TermId::I32)],
    );
    provider.mark_copy(mixed_ty);
    // Only field 1 (`mmio`) is volatile!
    let vol_fields = fcu.pool.alloc_extra(ThreadId::MAIN, &[1u32]);
    fcu.decls
        .nominal_volatile_fields
        .publish(mixed_decl.0, vol_fields);

    // 1. Reading field 1 (`mmio`) on a local struct MUST downgrade to P0, !NO_SYNC, MemoryEffect::Unknown.
    let read_vol_decl = alloc_fn_decl(
        &fcu,
        ModuleId(0),
        "read_vol_field",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    let mut b = new_builder(read_vol_decl, ContractBoundary::Private);
    let l_m = b.push_local(LocalMeta::new(
        tr(mixed_ty),
        OptSymId::NONE,
        LocalFlags::empty(),
        1,
    ));
    let z0 = b.emit_lit_i64(0, tr(TermId::I32), SPAN);
    let z1 = b.emit_lit_i64(7, tr(TermId::I32), SPAN);
    let rec = b.emit_record(mixed_decl, &[z0, z1], tr(mixed_ty), SPAN);
    let let_m = b.emit_let(l_m, rec, tr(TermId::UNIT), SPAN);
    let m_ref = b.emit_local(l_m, tr(mixed_ty), SPAN);
    let fld = b.emit_field(m_ref, OptDeclId::some(mixed_decl), 1, tr(TermId::I32), SPAN);
    let root = b.emit_block(&[let_m], fld, tr(TermId::I32), SPAN);
    attach_body(&fcu, read_vol_decl, b.finish(root));

    let sid = verify_unit(&mut pt, VerifyKey::Decl(read_vol_decl), &provider)
        .expect("non-pure volatile field read should verify");
    let sum = fcu.summaries.get(sid).unwrap();
    assert_eq!(sum.purity_tier_enum(), PurityTier::P0);
    assert!(!sum.flags.contains(VerifyFlags::NO_SYNC));
    assert_eq!(
        sum.memory_effect_enum(),
        MemoryEffect::Unknown,
        "SND-05-03: volatile field read MUST downgrade SummaryDraft.memory_effect to Unknown"
    );

    // 2. Marking the same volatile field read `pure fn` MUST fail with E7501.
    let bad_pure_vol = alloc_fn_decl(
        &fcu,
        ModuleId(0),
        "bad_pure_vol_field",
        ContractBoundary::Private,
        DeclFlags::IS_PURE,
    );
    let mut b = new_builder(bad_pure_vol, ContractBoundary::Private);
    b.header.flags |= BodyFlags::PURE;
    let l_m = b.push_local(LocalMeta::new(
        tr(mixed_ty),
        OptSymId::NONE,
        LocalFlags::empty(),
        1,
    ));
    let z0 = b.emit_lit_i64(0, tr(TermId::I32), SPAN);
    let z1 = b.emit_lit_i64(7, tr(TermId::I32), SPAN);
    let rec = b.emit_record(mixed_decl, &[z0, z1], tr(mixed_ty), SPAN);
    let let_m = b.emit_let(l_m, rec, tr(TermId::UNIT), SPAN);
    let m_ref = b.emit_local(l_m, tr(mixed_ty), SPAN);
    let fld = b.emit_field(m_ref, OptDeclId::some(mixed_decl), 1, tr(TermId::I32), SPAN);
    let root = b.emit_block(&[let_m], fld, tr(TermId::I32), SPAN);
    attach_body(&fcu, bad_pure_vol, b.finish(root));

    let err = verify_unit(&mut pt, VerifyKey::Decl(bad_pure_vol), &provider)
        .expect_err("SND-05-03: pure fn reading volatile field must fail E7501");
    assert_eq!(
        fcu.diags.get(err).unwrap().code,
        Some(diag_code::PURE_VIOLATION)
    );

    // 3. Reading non-volatile sibling field 0 (`normal`) remains pure P5 / MemoryEffect::None.
    let ok_normal_decl = alloc_fn_decl(
        &fcu,
        ModuleId(0),
        "ok_normal_sibling_field",
        ContractBoundary::Private,
        DeclFlags::IS_PURE,
    );
    let mut b = new_builder(ok_normal_decl, ContractBoundary::Private);
    b.header.flags |= BodyFlags::PURE;
    let l_m = b.push_local(LocalMeta::new(
        tr(mixed_ty),
        OptSymId::NONE,
        LocalFlags::empty(),
        1,
    ));
    let z0 = b.emit_lit_i64(42, tr(TermId::I32), SPAN);
    let z1 = b.emit_lit_i64(7, tr(TermId::I32), SPAN);
    let rec = b.emit_record(mixed_decl, &[z0, z1], tr(mixed_ty), SPAN);
    let let_m = b.emit_let(l_m, rec, tr(TermId::UNIT), SPAN);
    let m_ref = b.emit_local(l_m, tr(mixed_ty), SPAN);
    let fld = b.emit_field(m_ref, OptDeclId::some(mixed_decl), 0, tr(TermId::I32), SPAN);
    let root = b.emit_block(&[let_m], fld, tr(TermId::I32), SPAN);
    attach_body(&fcu, ok_normal_decl, b.finish(root));

    let sid_ok = verify_unit(&mut pt, VerifyKey::Decl(ok_normal_decl), &provider)
        .expect("reading non-volatile sibling field in pure fn must pass");
    let sum_ok = fcu.summaries.get(sid_ok).unwrap();
    assert_eq!(sum_ok.purity_tier_enum(), PurityTier::P5);
    assert_eq!(sum_ok.memory_effect_enum(), MemoryEffect::None);
    assert!(sum_ok.flags.contains(VerifyFlags::NO_SYNC));
}

#[test]
fn div_05_04_global_static_decl_id_zero_and_mutability_distinction() {
    let fcu = Fcu::new(1);
    let provider = FcuVerifyProvider::new();
    let mut pt = fcu.per_thread(ThreadId::MAIN);

    // Allocate the VERY FIRST declaration so it gets `DeclId(0)` (same raw value as `MemoryRootKind::Constant`)!
    let mut_static_sym = fcu.pool.intern_sym(ThreadId::MAIN, "MUT_GLOBAL_ZERO");
    let mut_static_decl = fcu.decls.alloc_static_decl(DeclMeta {
        pkg: PackageId(0),
        kind: DeclKind::Static,
        boundary: ContractBoundary::Private,
        file: FileId(0),
        module: ModuleId(0),
        flags: DeclFlags::empty(),
        hir_item: 0,
        name: mut_static_sym,
        parent: OptDeclId::NONE,
        stable_hash: StableDefHash128::ZERO,
    });
    assert_eq!(mut_static_decl, DeclId(0), "must test DeclId(0) collision");
    fcu.decls.statics.publish(
        mut_static_decl.0,
        fcu::StaticData {
            ty: TermId::I32,
            init: TermId::I32,
            is_mut: true,
            volatile: false,
        },
    );

    let imm_static_sym = fcu.pool.intern_sym(ThreadId::MAIN, "IMM_GLOBAL");
    let imm_static_decl = fcu.decls.alloc_static_decl(DeclMeta {
        pkg: PackageId(0),
        kind: DeclKind::Static,
        boundary: ContractBoundary::Private,
        file: FileId(0),
        module: ModuleId(0),
        flags: DeclFlags::empty(),
        hir_item: 0,
        name: imm_static_sym,
        parent: OptDeclId::NONE,
        stable_hash: StableDefHash128::ZERO,
    });
    fcu.decls.statics.publish(
        imm_static_decl.0,
        fcu::StaticData {
            ty: TermId::I32,
            init: TermId::I32,
            is_mut: false,
            volatile: false,
        },
    );

    let i32_ptr = intern_ptr(&fcu, TermId::I32);

    // 1. Reading mutable `DeclId(0)` static in non-pure fn yields `P3` + `MemoryEffect::ReadOnly`.
    let read_mut_decl = alloc_fn_decl(
        &fcu,
        ModuleId(0),
        "read_mut_static_zero",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    let mut b = new_builder(read_mut_decl, ContractBoundary::Private);
    let addr = b.emit_static_address(mut_static_decl, tr(i32_ptr), SPAN);
    let load = b.emit_read_ptr(addr, tr(TermId::I32), SPAN);
    attach_body(&fcu, read_mut_decl, b.finish(load));

    let sid_mut = verify_unit(&mut pt, VerifyKey::Decl(read_mut_decl), &provider)
        .expect("reading mutable static in non-pure fn verifies");
    let sum_mut = fcu.summaries.get(sid_mut).unwrap();
    assert_eq!(
        sum_mut.purity_tier_enum(),
        PurityTier::P3,
        "DIV-05-04: mutable static DeclId(0) must NOT be confused with MemoryRootKind::Constant"
    );
    assert_eq!(sum_mut.memory_effect_enum(), MemoryEffect::ReadOnly);

    // 2. Reading mutable `DeclId(0)` static in `pure fn` MUST fail with E7501.
    let bad_pure_mut = alloc_fn_decl(
        &fcu,
        ModuleId(0),
        "bad_pure_mut_static",
        ContractBoundary::Private,
        DeclFlags::IS_PURE,
    );
    let mut b = new_builder(bad_pure_mut, ContractBoundary::Private);
    b.header.flags |= BodyFlags::PURE;
    let addr = b.emit_static_address(mut_static_decl, tr(i32_ptr), SPAN);
    let load = b.emit_read_ptr(addr, tr(TermId::I32), SPAN);
    attach_body(&fcu, bad_pure_mut, b.finish(load));

    let err = verify_unit(&mut pt, VerifyKey::Decl(bad_pure_mut), &provider)
        .expect_err("DIV-05-04: pure fn reading mutable static DeclId(0) must fail E7501");
    assert_eq!(
        fcu.diags.get(err).unwrap().code,
        Some(diag_code::PURE_VIOLATION)
    );

    // 3. DR-0016 / Issue 0182: Pure initialized immutable `static` (`is_mut: false`, non-volatile,
    //    no interior mutability) is P4/P5 pure on read, while writing to it fails with E7305.
    let ok_pure_imm_static = alloc_fn_decl(
        &fcu,
        ModuleId(0),
        "ok_pure_imm_static",
        ContractBoundary::Private,
        DeclFlags::IS_PURE,
    );
    let mut b = new_builder(ok_pure_imm_static, ContractBoundary::Private);
    b.header.flags |= BodyFlags::PURE;
    let addr = b.emit_static_address(imm_static_decl, tr(i32_ptr), SPAN);
    let load = b.emit_read_ptr(addr, tr(TermId::I32), SPAN);
    attach_body(&fcu, ok_pure_imm_static, b.finish(load));

    let sid_imm = verify_unit(&mut pt, VerifyKey::Decl(ok_pure_imm_static), &provider)
        .expect("DR-0016: pure fn reading immutable non-interior-mutable static must pass");
    assert_eq!(
        fcu.summaries.get(sid_imm).unwrap().purity_tier_enum(),
        PurityTier::P5
    );

    let bad_write_imm_static = alloc_fn_decl(
        &fcu,
        ModuleId(0),
        "bad_write_imm_static",
        ContractBoundary::Private,
        DeclFlags::empty(),
    );
    let mut b = new_builder(bad_write_imm_static, ContractBoundary::Private);
    let addr = b.emit_static_address(imm_static_decl, tr(i32_ptr), SPAN);
    let val = b.emit_lit_i64(42, tr(TermId::I32), SPAN);
    let store = b.emit_write_ptr(addr, val, tr(TermId::VOID), SPAN);
    attach_body(&fcu, bad_write_imm_static, b.finish(store));

    let err_write = verify_unit(&mut pt, VerifyKey::Decl(bad_write_imm_static), &provider)
        .expect_err("DR-0016: mutating immutable static must fail E7305");
    assert_eq!(
        fcu.diags.get(err_write).unwrap().code,
        Some(diag_code::LOCAL_REACHABILITY_VIOLATION)
    );

    // 4. Reading immutable `MemoryRootKind::Constant` (rodata / `const`) in `pure fn` STILL passes (>= P4).
    let ok_pure_const_root = alloc_fn_decl(
        &fcu,
        ModuleId(0),
        "ok_pure_const_root",
        ContractBoundary::Private,
        DeclFlags::IS_PURE,
    );
    let mut b = new_builder(ok_pure_const_root, ContractBoundary::Private);
    b.header.flags |= BodyFlags::PURE;
    let root = b.emit_memory_view_root(body_ir::MemoryRootKind::Constant, tr(i32_ptr), SPAN);
    let load = b.emit_read_ptr(root, tr(TermId::I32), SPAN);
    attach_body(&fcu, ok_pure_const_root, b.finish(load));

    let sid_const = verify_unit(&mut pt, VerifyKey::Decl(ok_pure_const_root), &provider)
        .expect("pure fn reading MemoryRootKind::Constant must pass");
    let sum_const = fcu.summaries.get(sid_const).unwrap();
    assert!(
        (sum_const.purity_tier as u8) >= (PurityTier::P4 as u8),
        "MemoryRootKind::Constant read must achieve >= P4, got {:?}",
        sum_const.purity_tier
    );
}

#[test]
fn div_05_01_canonical_clone_protocol_ignores_unrelated_trait_named_clone() {
    let mut fcu = Fcu::new(1);
    let real_clone_sym = fcu.pool.intern_sym(ThreadId::MAIN, "Clone");
    let real_clone_trait = fcu.decls.alloc_static_decl(DeclMeta {
        pkg: PackageId(0),
        kind: DeclKind::Trait,
        boundary: ContractBoundary::Public,
        file: FileId(0),
        module: ModuleId(0),
        flags: DeclFlags::IS_PUBLIC,
        hir_item: 0,
        name: real_clone_sym,
        parent: OptDeclId::NONE,
        stable_hash: StableDefHash128::ZERO,
    });
    fcu.protocols.clone_trait = Some(real_clone_trait);

    let fake_clone_trait = fcu.decls.alloc_static_decl(DeclMeta {
        pkg: PackageId(0),
        kind: DeclKind::Trait,
        boundary: ContractBoundary::Public,
        file: FileId(0),
        module: ModuleId(0),
        flags: DeclFlags::IS_PUBLIC,
        hir_item: 0,
        name: real_clone_sym, // Same name "Clone", different DeclId!
        parent: OptDeclId::NONE,
        stable_hash: StableDefHash128::ZERO,
    });

    let self_ptr = intern_ptr(&fcu, TermId::I32);
    let clone_sig_ty = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Function {
            params: &[ParamSpec {
                ty: self_ptr,
                sort: Sort::Runtime,
            }],
            result: TermId::I32,
        },
    );
    let mut gwords = Vec::new();
    fcu::decl_table::SignatureGuarantee::Reach(0, &[]).encode(&mut gwords);
    let guarantees = fcu.pool.alloc_extra(ThreadId::MAIN, &gwords);

    let clone_method_sym = fcu.pool.intern_sym(ThreadId::MAIN, "clone");
    let sig_data = DeclSigData {
        sig: clone_sig_ty,
        type_params: ExtraSlice::EMPTY,
        normal_params: ExtraSlice::EMPTY,
        param_domains: ExtraSlice::EMPTY,
        capabilities: ExtraSlice::EMPTY,
        requirements: ExtraSlice::EMPTY,
        result_guarantees: guarantees,
        defaults: ExtraSlice::EMPTY,
        lexical_plan_id: 0,
        safety_level: SafetyLevel::Safe,
        attrs: DeclAttrBits::empty(),
    };

    let real_meta = DeclMeta {
        pkg: PackageId(0),
        kind: DeclKind::Function,
        boundary: ContractBoundary::TraitMethod,
        file: FileId(0),
        module: ModuleId(0),
        flags: DeclFlags::IS_PUBLIC,
        hir_item: 0,
        name: clone_method_sym,
        parent: OptDeclId::some(real_clone_trait),
        stable_hash: StableDefHash128::ZERO,
    };
    let fake_meta = DeclMeta {
        parent: OptDeclId::some(fake_clone_trait),
        ..real_meta
    };

    let real_view = fcu_verify::CalleeContractView::from_interface_signature(
        &fcu,
        Some(real_meta),
        Some(sig_data),
        None,
    );
    let fake_view = fcu_verify::CalleeContractView::from_interface_signature(
        &fcu,
        Some(fake_meta),
        Some(sig_data),
        None,
    );

    assert_eq!(real_view.reachability.len(), 1);
    assert_eq!(
        real_view.reachability[0].field_index,
        fcu_verify::Projection::DerefValue,
        "canonical `fcu.protocols.clone_trait` method should use DerefValue provenance"
    );
    assert_eq!(fake_view.reachability.len(), 1);
    assert_eq!(
        fake_view.reachability[0].field_index,
        fcu_verify::Projection::Whole,
        "unrelated user trait named `Clone` MUST NOT receive string-matched DerefValue rewrite"
    );
}

#[test]
fn div_05_01_loop_fixpoint_catches_three_hop_pointer_rotation_and_widens() {
    for max_loop_rounds in [8usize, 2usize] {
        let fcu = Fcu::new(1);
        let mut provider = FcuVerifyProvider::new();
        provider.options.max_loop_rounds = max_loop_rounds;
        let mut pt = fcu.per_thread(ThreadId::MAIN);

        let i32_ptr = intern_ptr(&fcu, TermId::I32);
        let decl = alloc_fn_decl(
            &fcu,
            ModuleId(0),
            "three_hop_loop_escape",
            ContractBoundary::Private,
            DeclFlags::empty(),
        );
        let mut b = new_builder(decl, ContractBoundary::Private);
        let p_safe = b.push_param(tr(i32_ptr), OptSymId::NONE, false);
        let l_a = b.push_local(LocalMeta::new(
            tr(i32_ptr),
            OptSymId::NONE,
            LocalFlags::MUTABLE,
            1,
        ));
        let l_b = b.push_local(LocalMeta::new(
            tr(i32_ptr),
            OptSymId::NONE,
            LocalFlags::MUTABLE,
            1,
        ));
        let l_c = b.push_local(LocalMeta::new(
            tr(i32_ptr),
            OptSymId::NONE,
            LocalFlags::MUTABLE,
            1,
        ));
        let l_inner = b.push_local(LocalMeta::new(
            tr(TermId::I32),
            OptSymId::NONE,
            LocalFlags::empty(),
            2,
        ));

        let s0 = b.emit_local(p_safe, tr(i32_ptr), SPAN);
        let let_a = b.emit_let(l_a, s0, tr(TermId::UNIT), SPAN);
        let s1 = b.emit_local(p_safe, tr(i32_ptr), SPAN);
        let let_b = b.emit_let(l_b, s1, tr(TermId::UNIT), SPAN);
        let s2 = b.emit_local(p_safe, tr(i32_ptr), SPAN);
        let let_c = b.emit_let(l_c, s2, tr(TermId::UNIT), SPAN);

        // Loop body: a = b; b = c; let inner = 1; c = inner.ref;
        let rb = b.emit_local(l_b, tr(i32_ptr), SPAN);
        let set_a = b.emit_assign(l_a, &[], rb, tr(TermId::UNIT), SPAN);
        let rc = b.emit_local(l_c, tr(i32_ptr), SPAN);
        let set_b = b.emit_assign(l_b, &[], rc, tr(TermId::UNIT), SPAN);
        let one = b.emit_lit_i64(1, tr(TermId::I32), SPAN);
        let let_inner = b.emit_let(l_inner, one, tr(TermId::UNIT), SPAN);
        let inner_ref_target = b.emit_local(l_inner, tr(TermId::I32), SPAN);
        let inner_addr = b.emit_address_of(inner_ref_target, tr(i32_ptr), SPAN);
        let set_c = b.emit_assign(l_c, &[], inner_addr, tr(TermId::UNIT), SPAN);
        let unit_v = b.emit_unit(tr(TermId::UNIT), SPAN);
        let lp_body = b.emit_block(
            &[set_a, set_b, let_inner, set_c],
            unit_v,
            tr(TermId::UNIT),
            SPAN,
        );
        let lp = b.emit_loop(body_ir::LocalIdx(0), lp_body, tr(TermId::UNIT), SPAN);

        // After loop: a.* MUST fail with E7302 USE_AFTER_KILL!
        let a_use = b.emit_local(l_a, tr(i32_ptr), SPAN);
        let load_a = b.emit_read_ptr(a_use, tr(TermId::I32), SPAN);
        let root = b.emit_block(&[let_a, let_b, let_c, lp], load_a, tr(TermId::I32), SPAN);
        attach_body(&fcu, decl, b.finish(root));

        let err = verify_unit(&mut pt, VerifyKey::Decl(decl), &provider).expect_err(&format!(
            "SND-05-04: 3-hop loop pointer rotation must fail E7302 (max_loop_rounds={max_loop_rounds})"
        ));
        assert_eq!(
            fcu.diags.get(err).unwrap().code,
            Some(diag_code::USE_AFTER_KILL)
        );
    }
}

#[test]
fn div_05_03_public_callee_is_deterministic_regardless_of_published_summary() {
    fn run_case(verify_callee_first: bool) -> (bool, Option<u32>) {
        let fcu = Fcu::new(1);
        let mut provider = FcuVerifyProvider::new();
        let mut pt = fcu.per_thread(ThreadId::MAIN);

        let (_, res_ty) =
            alloc_nominal_struct_with_fields(&fcu, "AffineBox", &[("v", TermId::I32)]);
        provider.mark_affine_drop(res_ty);

        let cb_sig_ty = fcu.pool.intern_term(
            ThreadId::MAIN,
            &TermKey::Function {
                params: &[],
                result: TermId::UNIT,
            },
        );
        let cb_ty = fcu.pool.intern_term(
            ThreadId::MAIN,
            &TermKey::Closure {
                environment: &[res_ty],
                signature: cb_sig_ty,
            },
        );
        let run_once_sig = fcu.pool.intern_term(
            ThreadId::MAIN,
            &TermKey::Function {
                params: &[ParamSpec {
                    ty: cb_ty,
                    sort: Sort::Runtime,
                }],
                result: TermId::UNIT,
            },
        );

        let callee_decl = alloc_fn_decl(
            &fcu,
            ModuleId(0),
            "pub_run_cb",
            ContractBoundary::Public,
            DeclFlags::IS_PUBLIC,
        );
        // Interface explicitly declares `requires repeatable(cb)` while the body calls `cb`
        // zero times (so the published body summary has `!CALLABLE_MULTI`). A cross-boundary
        // caller must observe the declared `Repeatable(0)` contract deterministically whether
        // or not the callee summary was already published (`DIV-05-03`).
        let mut gwords = Vec::new();
        fcu::decl_table::SignatureGuarantee::Repeatable(0).encode(&mut gwords);
        let result_guarantees = fcu.pool.alloc_extra(ThreadId::MAIN, &gwords);
        fcu.decls.sigs.publish(
            callee_decl.0,
            DeclSigData {
                sig: run_once_sig,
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
        // Body calls `cb` zero times (so published summary has !CALLABLE_MULTI).
        let mut bc = new_builder(callee_decl, ContractBoundary::Public);
        let _p_cb = bc.push_param(tr(cb_ty), OptSymId::NONE, false);
        let u = bc.emit_unit(tr(TermId::UNIT), SPAN);
        attach_body(&fcu, callee_decl, bc.finish(u));

        if verify_callee_first {
            verify_unit(&mut pt, VerifyKey::Decl(callee_decl), &provider).expect("callee verifies");
        }

        // Caller creates a one-shot closure consuming `AffineBox` and passes it to `pub_run_cb`.
        let caller_decl = alloc_fn_decl(
            &fcu,
            ModuleId(1),
            "caller",
            ContractBoundary::Private,
            DeclFlags::empty(),
        );
        let mut b = new_builder(caller_decl, ContractBoundary::Private);
        let p_box = b.push_param(tr(res_ty), OptSymId::NONE, false);
        let cap_local = b.push_local(LocalMeta::new(
            tr(res_ty),
            OptSymId::NONE,
            LocalFlags::empty(),
            2,
        ));
        let sink_local = b.push_local(LocalMeta::new(
            tr(res_ty),
            OptSymId::NONE,
            LocalFlags::empty(),
            2,
        ));
        let cap_use = b.emit_local(cap_local, tr(res_ty), SPAN);
        let consume_in_closure = b.emit_let(sink_local, cap_use, tr(TermId::UNIT), SPAN);
        let cl_unit = b.emit_unit(tr(TermId::UNIT), SPAN);
        let cl_body = b.emit_block(&[consume_in_closure], cl_unit, tr(TermId::UNIT), SPAN);
        let init_cap = b.emit_local(p_box, tr(res_ty), SPAN);
        let cl_e = b.emit_closure(
            &[],
            &[body_ir::CaptureSpec {
                binding: cap_local,
                ty: tr(res_ty),
                initializer: init_cap,
            }],
            cl_body,
            tr(cb_ty),
            SPAN,
        );
        let fn_ref = b.emit_function(callee_decl, tr(run_once_sig), SPAN);
        let call = b.emit_call_simple(fn_ref, &[cl_e], tr(TermId::UNIT), SPAN);
        attach_body(&fcu, caller_decl, b.finish(call));

        match verify_unit(&mut pt, VerifyKey::Decl(caller_decl), &provider) {
            Ok(_) => (true, None),
            Err(d) => (false, fcu.diags.get(d).and_then(|x| x.code)),
        }
    }

    let cold = run_case(false);
    let warm = run_case(true);
    assert_eq!(
        cold, warm,
        "DIV-05-03: Public callee verification MUST be identical regardless of whether callee summary was already published"
    );
    assert_eq!(cold, (false, Some(diag_code::USE_AFTER_MOVE)));
}

#[test]
fn snd_05_05_verified_fn_rejects_unproven_obligations_and_accepts_proven() {
    let fcu = Fcu::new(1);
    let provider = FcuVerifyProvider::new();
    let mut pt = fcu.per_thread(ThreadId::MAIN);

    // 1. `verified fn` with unproven `asserts (x > 0)` MUST fail with E7504.
    let bad_assert = alloc_fn_decl(
        &fcu,
        ModuleId(0),
        "verified_unproven_assert",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    let mut b = BodyIrBuilder::new(
        AnalUnitId(AnalUnit::fn_verify(VerifyKey::Decl(bad_assert)).pack_u64()),
        bad_assert,
        FunctionPhase::Runtime,
        BodySafety::Verified,
        BodyBoundary::Public,
        SPAN,
    );
    let p_x = b.push_param(tr(TermId::I32), OptSymId::NONE, false);
    let x1 = b.emit_local(p_x, tr(TermId::I32), SPAN);
    let zero = b.emit_lit_i64(0, tr(TermId::I32), SPAN);
    let gt = b.emit_int_binary(IntegerOp::Greater, x1, zero, tr(TermId::BOOL), SPAN);
    let asrt = b.emit_predicate(
        PredicateKind::Check,
        Some(body_ir::PredicateRole::Assert),
        gt,
        tr(TermId::VOID),
        SPAN,
    );
    let x2 = b.emit_local(p_x, tr(TermId::I32), SPAN);
    let root = b.emit_block(&[asrt], x2, tr(TermId::I32), SPAN);
    attach_body(&fcu, bad_assert, b.finish(root));

    let err = verify_unit(&mut pt, VerifyKey::Decl(bad_assert), &provider)
        .expect_err("SND-05-05: verified fn with unproven asserts must fail E7504");
    assert_eq!(
        fcu.diags.get(err).unwrap().code,
        Some(diag_code::UNPROVEN_PREDICATE)
    );

    // 2. `verified fn` with unproven `ensures (x > 0)` MUST fail with E7504.
    let bad_ensures = alloc_fn_decl(
        &fcu,
        ModuleId(0),
        "verified_unproven_ensures",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    let mut b = BodyIrBuilder::new(
        AnalUnitId(AnalUnit::fn_verify(VerifyKey::Decl(bad_ensures)).pack_u64()),
        bad_ensures,
        FunctionPhase::Runtime,
        BodySafety::Verified,
        BodyBoundary::Public,
        SPAN,
    );
    let p_x = b.push_param(tr(TermId::I32), OptSymId::NONE, false);
    let x1 = b.emit_local(p_x, tr(TermId::I32), SPAN);
    let zero = b.emit_lit_i64(0, tr(TermId::I32), SPAN);
    let gt = b.emit_int_binary(IntegerOp::Greater, x1, zero, tr(TermId::BOOL), SPAN);
    b.set_postconditions(&[gt]);
    let x2 = b.emit_local(p_x, tr(TermId::I32), SPAN);
    attach_body(&fcu, bad_ensures, b.finish(x2));

    let err = verify_unit(&mut pt, VerifyKey::Decl(bad_ensures), &provider)
        .expect_err("SND-05-05: verified fn with unproven ensures must fail E7504");
    assert_eq!(
        fcu.diags.get(err).unwrap().code,
        Some(diag_code::UNPROVEN_PREDICATE)
    );

    // 3. `verified fn` with `requires b > 0`, `a / b`, `ensures true` MUST succeed!
    let ok_verified = alloc_fn_decl(
        &fcu,
        ModuleId(0),
        "verified_proven_div",
        ContractBoundary::Public,
        DeclFlags::IS_PUBLIC,
    );
    let mut b = BodyIrBuilder::new(
        AnalUnitId(AnalUnit::fn_verify(VerifyKey::Decl(ok_verified)).pack_u64()),
        ok_verified,
        FunctionPhase::Runtime,
        BodySafety::Verified,
        BodyBoundary::Public,
        SPAN,
    );
    let p_a = b.push_param(tr(TermId::I32), OptSymId::NONE, false);
    let p_b = b.push_param(tr(TermId::I32), OptSymId::NONE, false);
    let b_pre = b.emit_local(p_b, tr(TermId::I32), SPAN);
    let zero = b.emit_lit_i64(0, tr(TermId::I32), SPAN);
    let gt = b.emit_int_binary(IntegerOp::Greater, b_pre, zero, tr(TermId::BOOL), SPAN);
    b.set_preconditions(&[gt]);
    let ok_true = b.emit_lit_bool(true, tr(TermId::BOOL), SPAN);
    b.set_postconditions(&[ok_true]);
    let a_use = b.emit_local(p_a, tr(TermId::I32), SPAN);
    let b_use = b.emit_local(p_b, tr(TermId::I32), SPAN);
    let div = b.emit_int_binary(IntegerOp::DivideTrunc, a_use, b_use, tr(TermId::I32), SPAN);
    attach_body(&fcu, ok_verified, b.finish(div));

    verify_unit(&mut pt, VerifyKey::Decl(ok_verified), &provider)
        .expect("SND-05-05: statically proven verified fn must pass");
}

#[test]
fn rob_05_01_iterative_tarjan_handles_deep_linear_private_chain() {
    let fcu = Fcu::new(1);
    let provider = FcuVerifyProvider::new();
    let mut pt = fcu.per_thread(ThreadId::MAIN);

    const DEPTH: usize = 2000;
    let mut decls = Vec::with_capacity(DEPTH);
    for i in 0..DEPTH {
        decls.push(alloc_fn_decl(
            &fcu,
            ModuleId(0),
            &format!("chain_{i}"),
            ContractBoundary::Private,
            DeclFlags::empty(),
        ));
    }
    for i in 0..DEPTH {
        let mut b = new_builder(decls[i], ContractBoundary::Private);
        let root = if i + 1 < DEPTH {
            let fref = b.emit_function(decls[i + 1], tr(TermId::VOID), SPAN);
            b.emit_call_simple(fref, &[], tr(TermId::I32), SPAN)
        } else {
            b.emit_lit_i64(7, tr(TermId::I32), SPAN)
        };
        attach_body(&fcu, decls[i], b.finish(root));
    }

    assert!(
        fcu_verify::discover_private_scc(&mut pt, decls[0], &provider).is_none(),
        "ROB-05-01: 2000-deep acyclic private chain must complete iteratively without stack overflow"
    );
}

#[test]
fn private_scc_excludes_reachable_sibling_cycles_and_public_edges() {
    let fcu = Fcu::new(1);
    let provider = FcuVerifyProvider::new();
    let mut pt = fcu.per_thread(ThreadId::MAIN);
    let ids = ["a", "b", "c", "d", "e", "f", "g"].map(|name| {
        alloc_fn_decl(
            &fcu,
            ModuleId(0),
            name,
            if name == "g" {
                ContractBoundary::Public
            } else {
                ContractBoundary::Private
            },
            DeclFlags::empty(),
        )
    });
    let [a, b, c, d, e, f, g] = ids;
    let edges: [&[DeclId]; 7] = [&[b, c, g], &[a], &[d], &[c], &[e, c], &[a], &[f]];
    for (decl, neighbors) in ids.into_iter().zip(edges) {
        let mut body = new_builder(decl, fcu.decls.meta(decl).unwrap().boundary);
        for &target in neighbors {
            body.emit_function(target, tr(TermId::VOID), SPAN);
        }
        let root = body.emit_lit_i64(0, tr(TermId::I32), SPAN);
        attach_body(&fcu, decl, body.finish(root));
    }
    for (root, expected) in [
        (a, vec![a, b]),
        (b, vec![a, b]),
        (c, vec![c, d]),
        (e, vec![e]),
    ] {
        let scc = fcu_verify::discover_private_scc(&mut pt, root, &provider).unwrap();
        assert_eq!(scc.leader, expected[0]);
        assert_eq!(scc.members, expected);
    }
    for root in [f, g] {
        assert!(fcu_verify::discover_private_scc(&mut pt, root, &provider).is_none());
    }
}

#[test]
fn direct_callee_scan_includes_every_function_value_form_in_declaration_order() {
    let mut b = new_builder(DeclId(0), ContractBoundary::Private);
    let ty = tr(TermId::VOID);
    b.emit_function(DeclId(5), ty, SPAN);
    b.emit_comptime_fn_instance(
        DeclId(3),
        &body_ir::ClauseOperandsInput::default(),
        ty,
        SPAN,
    );
    b.emit_planned_fn_instance(DeclId(4), &[], None, ty, SPAN);
    b.emit_trait_method(
        DeclId(77),
        DeclId(2),
        ExtraSlice::EMPTY,
        ExtraSlice::EMPTY,
        ty,
        ty,
        SPAN,
    );
    b.emit_function_instance(DeclId(1), ExtraSlice::EMPTY, ty, SPAN);
    b.emit_function(DeclId(1), ty, SPAN);
    let root = b.emit_lit_i64(11, tr(TermId::I32), SPAN);
    let ir = b.finish(root);
    assert_eq!(
        fcu_verify::collect_direct_callees(ir.as_ref()),
        vec![DeclId(1), DeclId(2), DeclId(3), DeclId(4), DeclId(5)]
    );
}
