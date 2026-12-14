//! Soundness regression tests for Wave 10 `fcu_verify` fixes:
//! - Issue 0155: Escaping `builtin.Continuation` accessing outer locals after suspension
//!   (`ExprView::Local` / `AssignLocal` / `AssignPlace` / `BitAssign` / `BitUpdate`) MUST be
//!   rejected with `E7306` (function escape) or `E7302` (inner-block local outlived by outer
//!   continuation), while self-contained continuations with inner locals and pre-suspension
//!   argument reads (`spawn_one(id)`) pass cleanly.
//! - Issue 0156: `ExprView::DynCall` MUST verify trait method `requires` preconditions (aligning
//!   `[receiver, arg_0, ...]` with param slots `0..`) and handle contract-only bodyless trait
//!   method `BodyIr`s (`root = ExprId::NONE`): `verified fn` rejects statically false/unproven
//!   calls with `E7504` and accepts proven calls; `safe fn` rejects statically false calls with
//!   `E7504` and clears `NO_TRAP_OR_UNWIND` on dynamic calls.
//! - Issue 0157: Recursive `Bound` substitution in `provider.rs` (`BoundEnv` + `subst_term`) and
//!   `affine_cleanup.rs` detects `Linear` (`E7409`) and `Drop` (`ScopeExitDrop`) through compound
//!   generic wrappers (`OptWrap<T>`, `TupWrap<T>`, `RecWrap<T>`, `EnumWrap<T>`, multi-level
//!   `OuterWrap<T>`, and constrained `HeapLike<T, A>` wrapping `VecLike<T, A>` with
//!   `impl Drop where requires A :- AllocTrait`).

use std::sync::Arc;

use body_ir::{
    AnalUnitId, BodyIrBuilder, CallArgument, ContractBoundary as BodyBoundary, EffectAbi,
    EffectHandlerInput, EffectOp, ExprId, FunctionPhase, IntegerOp, LocalFlags, LocalMeta,
    MatchArmRef, PatId, SafetyLevel as BodySafety, SourceRange,
};
use fcu::decl_table::SignatureGuarantee;
use fcu::{
    AnalUnit, ContractBoundary, ContractData, DeclAttrBits, DeclFlags, DeclId, DeclKind, DeclMeta,
    DeclSigData, ExtraSlice, Fcu, FileId, ImplHeaderData, ImplPhase, ModuleId, NominalHeaderData,
    NominalLayoutData, OptDeclId, OptSymId, OptTermId, PackageId, SafetyLevel, StableDefHash128,
    TermId, ThreadId, TraitHeaderData, TypeHeadKey, TypeRef, VerifyFlags, VerifyKey,
};
use fcu_verify::{
    CleanupAction, FcuVerifyProvider, decode_cleanup_plan, default_is_linear_type,
    default_is_linear_type_with_tid, default_needs_drop_type, default_needs_drop_type_with_tid,
    diag_code, verify_unit,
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
    safety_level: SafetyLevel,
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

fn register_protocol_traits(fcu: &mut Fcu) -> (DeclId, DeclId, DeclId) {
    let copy_trait = alloc_decl(
        fcu,
        DeclKind::Trait,
        "Copy",
        ContractBoundary::Public,
        DeclFlags::empty(),
        OptDeclId::NONE,
    );
    let linear_trait = alloc_decl(
        fcu,
        DeclKind::Trait,
        "Linear",
        ContractBoundary::Public,
        DeclFlags::empty(),
        OptDeclId::NONE,
    );
    let drop_trait = alloc_decl(
        fcu,
        DeclKind::Trait,
        "Drop",
        ContractBoundary::Public,
        DeclFlags::empty(),
        OptDeclId::NONE,
    );
    fcu.protocols.copy_trait = Some(copy_trait);
    fcu.protocols.linear_trait = Some(linear_trait);
    fcu.protocols.drop_trait = Some(drop_trait);
    (copy_trait, linear_trait, drop_trait)
}

fn register_impl(
    fcu: &Fcu,
    name: &str,
    trait_decl: DeclId,
    subject: TermId,
    type_head: TypeHeadKey,
    clauses: ExtraSlice,
) -> DeclId {
    let impl_decl = alloc_decl(
        fcu,
        DeclKind::Impl,
        name,
        ContractBoundary::Public,
        DeclFlags::empty(),
        OptDeclId::NONE,
    );
    fcu.decls.impls.publish(
        impl_decl.0,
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
    let mut existing = fcu.impl_index.lookup_bucket(trait_decl, type_head);
    existing.push(impl_decl);
    fcu.impl_index
        .publish_bucket(trait_decl, type_head, existing);
    impl_decl
}

fn publish_nominal_struct(fcu: &Fcu, decl: DeclId, fields: ExtraSlice) {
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
}

// ── Issue 0155: Escaping `Continuation` capturing outer stack locals ──────────

#[test]
fn issue_0155_escaping_continuation_with_outer_local_rejected_and_self_contained_passes() {
    let fcu = Fcu::new(1);
    let provider = FcuVerifyProvider::new();
    let opt_cont = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Optional(TermId::CONTINUATION));

    let ping_op = alloc_fn_decl(&fcu, "ping", ContractBoundary::Public, DeclFlags::empty());
    publish_fn_sig(&fcu, ping_op, &[], TermId::I32, SafetyLevel::Safe, &[]);

    // Sub-case A: outer `var local_x: i32` mutated after `ping()#` in escaping continuation -> E7306.
    {
        let f_decl = alloc_fn_decl(
            &fcu,
            "escape_k_mut_var",
            ContractBoundary::Private,
            DeclFlags::empty(),
        );
        publish_fn_sig(&fcu, f_decl, &[], opt_cont, SafetyLevel::Safe, &[]);

        let mut b = new_builder(f_decl, BodySafety::Safe, BodyBoundary::Private);
        let sym_x = fcu.pool.intern_sym(ThreadId::MAIN, "local_x");
        let sym_r = fcu.pool.intern_sym(ThreadId::MAIN, "r");
        let sym_k = fcu.pool.intern_sym(ThreadId::MAIN, "k");
        let loc_x = b.push_local(LocalMeta::new(
            tr(TermId::I32),
            OptSymId::some(sym_x),
            LocalFlags::MUTABLE,
            1,
        ));
        let loc_r = b.push_local(LocalMeta::new(
            tr(TermId::I32),
            OptSymId::some(sym_r),
            LocalFlags::empty(),
            2,
        ));
        let loc_k = b.push_local(LocalMeta::new(
            tr(TermId::CONTINUATION),
            OptSymId::some(sym_k),
            LocalFlags::empty(),
            2,
        ));

        let ten = b.emit_lit_i64(10, tr(TermId::I32), SPAN);
        let let_x = b.emit_let(loc_x, ten, tr(TermId::VOID), SPAN);

        let req = b.emit_effect_request(
            EffectOp {
                declaration: ping_op,
                arguments: ExtraSlice::EMPTY,
            },
            EffectAbi::Capturing,
            0,
            tr(TermId::VOID),
            &[],
            tr(TermId::I32),
            SPAN,
        );
        let let_r = b.emit_let(loc_r, req, tr(TermId::VOID), SPAN);
        let rx = b.emit_local(loc_x, tr(TermId::I32), SPAN);
        let rr = b.emit_local(loc_r, tr(TermId::I32), SPAN);
        let sum = b.emit_int_binary(IntegerOp::Add, rx, rr, tr(TermId::I32), SPAN);
        let assign_x = b.emit_assign(loc_x, &[], sum, tr(TermId::VOID), SPAN);
        let null_v = b.emit_optional_absent(tr(opt_cont), SPAN);
        let comp = b.emit_block(&[let_r, assign_x], null_v, tr(opt_cont), SPAN);

        let pat_k = b.pat_binding(loc_k, PatId::NONE, SPAN);
        let k_use = b.emit_local(loc_k, tr(TermId::CONTINUATION), SPAN);
        let k_opt = b.emit_optional_present(k_use, tr(opt_cont), SPAN);
        let handle = b.emit_effect_handle(
            comp,
            &[EffectHandlerInput {
                operation: EffectOp {
                    declaration: ping_op,
                    arguments: ExtraSlice::EMPTY,
                },
                abi: EffectAbi::Capturing,
                is_inline: false,
                fallback: None,
                signature: tr(TermId::VOID),
                arms: &[MatchArmRef {
                    pattern: pat_k,
                    guard: ExprId::NONE,
                    body: k_opt,
                }],
            }],
            &[],
            tr(opt_cont),
            SPAN,
        );
        let root = b.emit_block(&[let_x], handle, tr(opt_cont), SPAN);
        publish_body(&fcu, f_decl, b.finish(root));

        let mut pt = fcu.per_thread(ThreadId::MAIN);
        let res = verify_unit(&mut pt, VerifyKey::Decl(f_decl), &provider);
        assert!(
            res.is_err(),
            "escaping continuation mutating outer `var` MUST fail verification"
        );
        let codes = diag_codes(&fcu, f_decl);
        assert!(
            codes.contains(&diag_code::LOCAL_ADDRESS_ESCAPE),
            "expected E7306 LOCAL_ADDRESS_ESCAPE, got {codes:?}"
        );
    }

    // Sub-case B: outer immutable `let local_x: i32` read after `ping()#` in escaping continuation -> E7306.
    {
        let f_decl = alloc_fn_decl(
            &fcu,
            "escape_k_read_let",
            ContractBoundary::Private,
            DeclFlags::empty(),
        );
        publish_fn_sig(&fcu, f_decl, &[], opt_cont, SafetyLevel::Safe, &[]);

        let mut b = new_builder(f_decl, BodySafety::Safe, BodyBoundary::Private);
        let sym_x = fcu.pool.intern_sym(ThreadId::MAIN, "local_x");
        let sym_r = fcu.pool.intern_sym(ThreadId::MAIN, "r");
        let sym_y = fcu.pool.intern_sym(ThreadId::MAIN, "y");
        let sym_k = fcu.pool.intern_sym(ThreadId::MAIN, "k");
        let loc_x = b.push_local(LocalMeta::new(
            tr(TermId::I32),
            OptSymId::some(sym_x),
            LocalFlags::empty(),
            1,
        ));
        let loc_r = b.push_local(LocalMeta::new(
            tr(TermId::I32),
            OptSymId::some(sym_r),
            LocalFlags::empty(),
            2,
        ));
        let loc_y = b.push_local(LocalMeta::new(
            tr(TermId::I32),
            OptSymId::some(sym_y),
            LocalFlags::empty(),
            2,
        ));
        let loc_k = b.push_local(LocalMeta::new(
            tr(TermId::CONTINUATION),
            OptSymId::some(sym_k),
            LocalFlags::empty(),
            2,
        ));

        let ten = b.emit_lit_i64(10, tr(TermId::I32), SPAN);
        let let_x = b.emit_let(loc_x, ten, tr(TermId::VOID), SPAN);
        let req = b.emit_effect_request(
            EffectOp {
                declaration: ping_op,
                arguments: ExtraSlice::EMPTY,
            },
            EffectAbi::Capturing,
            0,
            tr(TermId::VOID),
            &[],
            tr(TermId::I32),
            SPAN,
        );
        let let_r = b.emit_let(loc_r, req, tr(TermId::VOID), SPAN);
        let rx = b.emit_local(loc_x, tr(TermId::I32), SPAN);
        let rr = b.emit_local(loc_r, tr(TermId::I32), SPAN);
        let sum = b.emit_int_binary(IntegerOp::Add, rx, rr, tr(TermId::I32), SPAN);
        let let_y = b.emit_let(loc_y, sum, tr(TermId::VOID), SPAN);
        let null_v = b.emit_optional_absent(tr(opt_cont), SPAN);
        let comp = b.emit_block(&[let_r, let_y], null_v, tr(opt_cont), SPAN);

        let pat_k = b.pat_binding(loc_k, PatId::NONE, SPAN);
        let k_use = b.emit_local(loc_k, tr(TermId::CONTINUATION), SPAN);
        let k_opt = b.emit_optional_present(k_use, tr(opt_cont), SPAN);
        let handle = b.emit_effect_handle(
            comp,
            &[EffectHandlerInput {
                operation: EffectOp {
                    declaration: ping_op,
                    arguments: ExtraSlice::EMPTY,
                },
                abi: EffectAbi::Capturing,
                is_inline: false,
                fallback: None,
                signature: tr(TermId::VOID),
                arms: &[MatchArmRef {
                    pattern: pat_k,
                    guard: ExprId::NONE,
                    body: k_opt,
                }],
            }],
            &[],
            tr(opt_cont),
            SPAN,
        );
        let root = b.emit_block(&[let_x], handle, tr(opt_cont), SPAN);
        publish_body(&fcu, f_decl, b.finish(root));

        let mut pt = fcu.per_thread(ThreadId::MAIN);
        let res = verify_unit(&mut pt, VerifyKey::Decl(f_decl), &provider);
        assert!(
            res.is_err(),
            "escaping continuation reading outer `let` after suspension MUST fail verification"
        );
        let codes = diag_codes(&fcu, f_decl);
        assert!(
            codes.contains(&diag_code::LOCAL_ADDRESS_ESCAPE),
            "expected E7306 LOCAL_ADDRESS_ESCAPE, got {codes:?}"
        );
    }

    // Sub-case C: inner-block `var inner_x` captured by `k` stored into outer `var saved` -> E7302.
    {
        let f_decl = alloc_fn_decl(
            &fcu,
            "inner_var_outlived_by_outer_k",
            ContractBoundary::Private,
            DeclFlags::empty(),
        );
        publish_fn_sig(&fcu, f_decl, &[], TermId::VOID, SafetyLevel::Safe, &[]);

        let mut b = new_builder(f_decl, BodySafety::Safe, BodyBoundary::Private);
        let sym_saved = fcu.pool.intern_sym(ThreadId::MAIN, "saved");
        let sym_ix = fcu.pool.intern_sym(ThreadId::MAIN, "inner_x");
        let sym_r = fcu.pool.intern_sym(ThreadId::MAIN, "r");
        let sym_k = fcu.pool.intern_sym(ThreadId::MAIN, "k");
        let loc_saved = b.push_local(LocalMeta::new(
            tr(opt_cont),
            OptSymId::some(sym_saved),
            LocalFlags::MUTABLE,
            1,
        ));
        let loc_ix = b.push_local(LocalMeta::new(
            tr(TermId::I32),
            OptSymId::some(sym_ix),
            LocalFlags::MUTABLE,
            2,
        ));
        let loc_r = b.push_local(LocalMeta::new(
            tr(TermId::I32),
            OptSymId::some(sym_r),
            LocalFlags::empty(),
            3,
        ));
        let loc_k = b.push_local(LocalMeta::new(
            tr(TermId::CONTINUATION),
            OptSymId::some(sym_k),
            LocalFlags::empty(),
            3,
        ));

        let init_null = b.emit_optional_absent(tr(opt_cont), SPAN);
        let let_saved = b.emit_let(loc_saved, init_null, tr(TermId::VOID), SPAN);

        let ten = b.emit_lit_i64(10, tr(TermId::I32), SPAN);
        let let_ix = b.emit_let(loc_ix, ten, tr(TermId::VOID), SPAN);
        let req = b.emit_effect_request(
            EffectOp {
                declaration: ping_op,
                arguments: ExtraSlice::EMPTY,
            },
            EffectAbi::Capturing,
            0,
            tr(TermId::VOID),
            &[],
            tr(TermId::I32),
            SPAN,
        );
        let let_r = b.emit_let(loc_r, req, tr(TermId::VOID), SPAN);
        let rix = b.emit_local(loc_ix, tr(TermId::I32), SPAN);
        let rr = b.emit_local(loc_r, tr(TermId::I32), SPAN);
        let sum = b.emit_int_binary(IntegerOp::Add, rix, rr, tr(TermId::I32), SPAN);
        let assign_ix = b.emit_assign(loc_ix, &[], sum, tr(TermId::VOID), SPAN);
        let null_v = b.emit_optional_absent(tr(opt_cont), SPAN);
        let comp = b.emit_block(&[let_r, assign_ix], null_v, tr(opt_cont), SPAN);

        let pat_k = b.pat_binding(loc_k, PatId::NONE, SPAN);
        let k_use = b.emit_local(loc_k, tr(TermId::CONTINUATION), SPAN);
        let k_opt = b.emit_optional_present(k_use, tr(opt_cont), SPAN);
        let handle = b.emit_effect_handle(
            comp,
            &[EffectHandlerInput {
                operation: EffectOp {
                    declaration: ping_op,
                    arguments: ExtraSlice::EMPTY,
                },
                abi: EffectAbi::Capturing,
                is_inline: false,
                fallback: None,
                signature: tr(TermId::VOID),
                arms: &[MatchArmRef {
                    pattern: pat_k,
                    guard: ExprId::NONE,
                    body: k_opt,
                }],
            }],
            &[],
            tr(opt_cont),
            SPAN,
        );
        let store_saved = b.emit_assign(loc_saved, &[], handle, tr(TermId::VOID), SPAN);
        let inner_blk = b.emit_block(&[let_ix, store_saved], ExprId::NONE, tr(TermId::VOID), SPAN);
        let root = b.emit_block(
            &[let_saved, inner_blk],
            ExprId::NONE,
            tr(TermId::VOID),
            SPAN,
        );
        publish_body(&fcu, f_decl, b.finish(root));

        let mut pt = fcu.per_thread(ThreadId::MAIN);
        let res = verify_unit(&mut pt, VerifyKey::Decl(f_decl), &provider);
        assert!(
            res.is_err(),
            "outer continuation outliving captured inner-block `var` MUST fail verification"
        );
        let codes = diag_codes(&fcu, f_decl);
        assert!(
            codes.contains(&diag_code::USE_AFTER_KILL),
            "expected E7302 USE_AFTER_KILL, got {codes:?}"
        );
    }

    // Sub-case D (Positive): self-contained continuation declaring `var inner_x` INSIDE computation -> PASSES.
    {
        let f_decl = alloc_fn_decl(
            &fcu,
            "self_contained_cont",
            ContractBoundary::Private,
            DeclFlags::empty(),
        );
        publish_fn_sig(&fcu, f_decl, &[], opt_cont, SafetyLevel::Safe, &[]);

        let mut b = new_builder(f_decl, BodySafety::Safe, BodyBoundary::Private);
        let sym_ix = fcu.pool.intern_sym(ThreadId::MAIN, "inner_x");
        let sym_r = fcu.pool.intern_sym(ThreadId::MAIN, "r");
        let sym_k = fcu.pool.intern_sym(ThreadId::MAIN, "k");
        let loc_ix = b.push_local(LocalMeta::new(
            tr(TermId::I32),
            OptSymId::some(sym_ix),
            LocalFlags::MUTABLE,
            2,
        ));
        let loc_r = b.push_local(LocalMeta::new(
            tr(TermId::I32),
            OptSymId::some(sym_r),
            LocalFlags::empty(),
            2,
        ));
        let loc_k = b.push_local(LocalMeta::new(
            tr(TermId::CONTINUATION),
            OptSymId::some(sym_k),
            LocalFlags::empty(),
            2,
        ));

        let ten = b.emit_lit_i64(10, tr(TermId::I32), SPAN);
        let let_ix = b.emit_let(loc_ix, ten, tr(TermId::VOID), SPAN);
        let req = b.emit_effect_request(
            EffectOp {
                declaration: ping_op,
                arguments: ExtraSlice::EMPTY,
            },
            EffectAbi::Capturing,
            0,
            tr(TermId::VOID),
            &[],
            tr(TermId::I32),
            SPAN,
        );
        let let_r = b.emit_let(loc_r, req, tr(TermId::VOID), SPAN);
        let rix = b.emit_local(loc_ix, tr(TermId::I32), SPAN);
        let rr = b.emit_local(loc_r, tr(TermId::I32), SPAN);
        let sum = b.emit_int_binary(IntegerOp::Add, rix, rr, tr(TermId::I32), SPAN);
        let assign_ix = b.emit_assign(loc_ix, &[], sum, tr(TermId::VOID), SPAN);
        let null_v = b.emit_optional_absent(tr(opt_cont), SPAN);
        let comp = b.emit_block(&[let_ix, let_r, assign_ix], null_v, tr(opt_cont), SPAN);

        let pat_k = b.pat_binding(loc_k, PatId::NONE, SPAN);
        let k_use = b.emit_local(loc_k, tr(TermId::CONTINUATION), SPAN);
        let k_opt = b.emit_optional_present(k_use, tr(opt_cont), SPAN);
        let handle = b.emit_effect_handle(
            comp,
            &[EffectHandlerInput {
                operation: EffectOp {
                    declaration: ping_op,
                    arguments: ExtraSlice::EMPTY,
                },
                abi: EffectAbi::Capturing,
                is_inline: false,
                fallback: None,
                signature: tr(TermId::VOID),
                arms: &[MatchArmRef {
                    pattern: pat_k,
                    guard: ExprId::NONE,
                    body: k_opt,
                }],
            }],
            &[],
            tr(opt_cont),
            SPAN,
        );
        publish_body(&fcu, f_decl, b.finish(handle));

        let mut pt = fcu.per_thread(ThreadId::MAIN);
        verify_unit(&mut pt, VerifyKey::Decl(f_decl), &provider)
            .expect("self-contained continuation with only inner locals MUST pass");
    }

    // Sub-case E (Positive): `spawn_one(id: i32) -> ?Continuation` reading `id` strictly BEFORE call -> PASSES.
    {
        let coro_decl = alloc_fn_decl(
            &fcu,
            "tiny_coro",
            ContractBoundary::Private,
            DeclFlags::empty(),
        );
        let coro_fn_ty = publish_fn_sig(
            &fcu,
            coro_decl,
            &[TermId::I32],
            opt_cont,
            SafetyLevel::Safe,
            &[],
        );

        let spawn_decl = alloc_fn_decl(
            &fcu,
            "spawn_one",
            ContractBoundary::Private,
            DeclFlags::empty(),
        );
        publish_fn_sig(
            &fcu,
            spawn_decl,
            &[TermId::I32],
            opt_cont,
            SafetyLevel::Safe,
            &[],
        );

        let mut b = new_builder(spawn_decl, BodySafety::Safe, BodyBoundary::Private);
        let sym_id = fcu.pool.intern_sym(ThreadId::MAIN, "id");
        let sym_k = fcu.pool.intern_sym(ThreadId::MAIN, "k");
        let loc_id = b.push_param(tr(TermId::I32), OptSymId::some(sym_id), false);
        let loc_k = b.push_local(LocalMeta::new(
            tr(TermId::CONTINUATION),
            OptSymId::some(sym_k),
            LocalFlags::empty(),
            2,
        ));

        let callee = b.emit_function(coro_decl, tr(coro_fn_ty), SPAN);
        let id_arg = b.emit_local(loc_id, tr(TermId::I32), SPAN);
        let call = b.emit_call_simple(callee, &[id_arg], tr(opt_cont), SPAN);
        let pat_k = b.pat_binding(loc_k, PatId::NONE, SPAN);
        let k_use = b.emit_local(loc_k, tr(TermId::CONTINUATION), SPAN);
        let k_opt = b.emit_optional_present(k_use, tr(opt_cont), SPAN);
        let handle = b.emit_effect_handle(
            call,
            &[EffectHandlerInput {
                operation: EffectOp {
                    declaration: ping_op,
                    arguments: ExtraSlice::EMPTY,
                },
                abi: EffectAbi::Capturing,
                is_inline: false,
                fallback: None,
                signature: tr(TermId::VOID),
                arms: &[MatchArmRef {
                    pattern: pat_k,
                    guard: ExprId::NONE,
                    body: k_opt,
                }],
            }],
            &[],
            tr(opt_cont),
            SPAN,
        );
        publish_body(&fcu, spawn_decl, b.finish(handle));

        let mut pt = fcu.per_thread(ThreadId::MAIN);
        verify_unit(&mut pt, VerifyKey::Decl(spawn_decl), &provider)
            .expect("spawn_one reading param `id` strictly before suspension MUST pass");
    }
}

// ── Issue 0156: `DynCall` enforces trait method `requires` preconditions ──────

#[test]
fn issue_0156_dyn_call_verifies_requires_preconditions_with_contract_only_trait_body() {
    let fcu = Fcu::new(1);
    let provider = FcuVerifyProvider::new();

    let div_trait = alloc_decl(
        &fcu,
        DeclKind::Trait,
        "DivOp",
        ContractBoundary::Public,
        DeclFlags::empty(),
        OptDeclId::NONE,
    );
    let dyn_div = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::TraitObject {
            interface: div_trait,
            args: &[],
        },
    );
    let ptr_dyn_div = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Pointer(dyn_div));

    let div_pos = alloc_decl(
        &fcu,
        DeclKind::Function,
        "div_pos",
        ContractBoundary::TraitMethod,
        DeclFlags::empty(),
        OptDeclId::some(div_trait),
    );
    publish_fn_sig(
        &fcu,
        div_pos,
        &[ptr_dyn_div, TermId::I32],
        TermId::I32,
        SafetyLevel::Verified,
        &[],
    );
    let pre_word = fcu.pool.alloc_extra(ThreadId::MAIN, &[1]);
    fcu.decls.contracts.publish(
        div_pos.0,
        ContractData {
            preconditions: pre_word,
            postconditions: ExtraSlice::EMPTY,
            decreases: ExtraSlice::EMPTY,
            outcomes: ExtraSlice::EMPTY,
            safety_level: SafetyLevel::Verified,
            boundary: ContractBoundary::TraitMethod,
        },
    );
    fcu.decls.traits.publish(
        div_trait.0,
        TraitHeaderData {
            self_param: TermId::ANY_TYPE,
            type_params: ExtraSlice::EMPTY,
            members: fcu.pool.alloc_extra(ThreadId::MAIN, &[div_pos.0]),
            member_phases: ExtraSlice::EMPTY,
            super_capabilities: ExtraSlice::EMPTY,
        },
    );

    // Publish contract-only BodyIr (`root = ExprId::NONE`) for bodyless trait method `div_pos(*self, d: i32) where requires d > 0`.
    {
        let mut b = new_builder(div_pos, BodySafety::Verified, BodyBoundary::TraitMethod);
        let sym_self = fcu.pool.intern_sym(ThreadId::MAIN, "self");
        let sym_d = fcu.pool.intern_sym(ThreadId::MAIN, "d");
        let _loc_self = b.push_param(tr(ptr_dyn_div), OptSymId::some(sym_self), false);
        let loc_d = b.push_param(tr(TermId::I32), OptSymId::some(sym_d), false);
        let rd = b.emit_local(loc_d, tr(TermId::I32), SPAN);
        let zero = b.emit_lit_i64(0, tr(TermId::I32), SPAN);
        let gt = b.emit_int_binary(IntegerOp::Greater, rd, zero, tr(TermId::BOOL), SPAN);
        b.set_preconditions(&[gt]);
        publish_body(&fcu, div_pos, b.finish(ExprId::NONE));
    }

    // Sub-case A: verifying the bodyless contract-only trait method itself succeeds cleanly!
    {
        let mut pt = fcu.per_thread(ThreadId::MAIN);
        verify_unit(&mut pt, VerifyKey::Decl(div_pos), &provider)
            .expect("contract-only bodyless trait method MUST verify via interface signature");
    }

    let make_dyn_caller = |name: &str, safety: SafetyLevel, arg_const: Option<i64>| -> DeclId {
        let f_decl = alloc_fn_decl(&fcu, name, ContractBoundary::Private, DeclFlags::empty());
        let body_safety = if safety == SafetyLevel::Verified {
            BodySafety::Verified
        } else {
            BodySafety::Safe
        };
        let params: Vec<TermId> = if arg_const.is_some() {
            vec![ptr_dyn_div]
        } else {
            vec![ptr_dyn_div, TermId::I32]
        };
        publish_fn_sig(&fcu, f_decl, &params, TermId::I32, safety, &[]);
        fcu.decls.contracts.publish(
            f_decl.0,
            ContractData {
                preconditions: ExtraSlice::EMPTY,
                postconditions: ExtraSlice::EMPTY,
                decreases: ExtraSlice::EMPTY,
                outcomes: ExtraSlice::EMPTY,
                safety_level: safety,
                boundary: ContractBoundary::Private,
            },
        );

        let mut b = new_builder(f_decl, body_safety, BodyBoundary::Private);
        let sym_d = fcu.pool.intern_sym(ThreadId::MAIN, "d");
        let loc_recv = b.push_param(tr(ptr_dyn_div), OptSymId::some(sym_d), false);
        let arg_expr = if let Some(c) = arg_const {
            b.emit_lit_i64(c, tr(TermId::I32), SPAN)
        } else {
            let sym_n = fcu.pool.intern_sym(ThreadId::MAIN, "n");
            let loc_n = b.push_param(tr(TermId::I32), OptSymId::some(sym_n), false);
            b.emit_local(loc_n, tr(TermId::I32), SPAN)
        };
        let recv_expr = b.emit_local(loc_recv, tr(ptr_dyn_div), SPAN);
        let call = b.emit_dyn_call(
            recv_expr,
            div_trait,
            ExtraSlice::EMPTY,
            div_pos,
            false,
            &[CallArgument::value_arg(1, arg_expr)],
            &[],
            tr(TermId::I32),
            SPAN,
        );
        publish_body(&fcu, f_decl, b.finish(call));
        f_decl
    };

    // Sub-case B: `verified fn` calling `d.div_pos(0)` -> E7504.
    {
        let f = make_dyn_caller("v_false", SafetyLevel::Verified, Some(0));
        let mut pt = fcu.per_thread(ThreadId::MAIN);
        assert!(verify_unit(&mut pt, VerifyKey::Decl(f), &provider).is_err());
        assert!(diag_codes(&fcu, f).contains(&diag_code::UNPROVEN_PREDICATE));
    }

    // Sub-case C: `verified fn` calling `d.div_pos(n)` (unproven `n`) -> E7504.
    {
        let f = make_dyn_caller("v_unproven", SafetyLevel::Verified, None);
        let mut pt = fcu.per_thread(ThreadId::MAIN);
        assert!(verify_unit(&mut pt, VerifyKey::Decl(f), &provider).is_err());
        assert!(diag_codes(&fcu, f).contains(&diag_code::UNPROVEN_PREDICATE));
    }

    // Sub-case D: `verified fn` calling `d.div_pos(42)` -> PASSES!
    {
        let f = make_dyn_caller("v_proven", SafetyLevel::Verified, Some(42));
        let mut pt = fcu.per_thread(ThreadId::MAIN);
        verify_unit(&mut pt, VerifyKey::Decl(f), &provider)
            .expect("verified fn calling d.div_pos(42) with proven requires MUST pass");
    }

    // Sub-case E: `safe fn` calling `d.div_pos(0)` (statically false) -> E7504.
    {
        let f = make_dyn_caller("s_false", SafetyLevel::Safe, Some(0));
        let mut pt = fcu.per_thread(ThreadId::MAIN);
        assert!(verify_unit(&mut pt, VerifyKey::Decl(f), &provider).is_err());
        assert!(diag_codes(&fcu, f).contains(&diag_code::UNPROVEN_PREDICATE));
    }

    // Sub-case F: `safe fn` calling `d.div_pos(n)` (dynamic) -> PASSES and clears NO_TRAP_OR_UNWIND!
    {
        let f = make_dyn_caller("s_dynamic", SafetyLevel::Safe, None);
        let mut pt = fcu.per_thread(ThreadId::MAIN);
        let sum_id = verify_unit(&mut pt, VerifyKey::Decl(f), &provider)
            .expect("safe fn calling d.div_pos(n) MUST pass (relies on runtime check guard)");
        let summary = fcu.summaries.get(sum_id).expect("summary");
        assert!(
            !summary.flags.contains(VerifyFlags::NO_TRAP_OR_UNWIND),
            "safe fn DynCall with unproven requires MUST clear NO_TRAP_OR_UNWIND"
        );
    }
}

// ── Issue 0157: Recursive `Bound` substitution for `Linear` & `Drop` ────────

#[test]
fn issue_0157_recursive_bound_substitution_for_linear_and_drop_generic_wrappers() {
    let mut fcu = Fcu::new(1);
    let (_copy_trait, linear_trait, drop_trait) = register_protocol_traits(&mut fcu);
    let provider = FcuVerifyProvider::new();

    let b0 = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Bound {
            depth: 0,
            index: 0,
            sort: Sort::Type,
        },
    );
    let b1 = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Bound {
            depth: 0,
            index: 1,
            sort: Sort::Type,
        },
    );

    // 1. Concrete `Lin` (`impl Linear`), `DropItem` (`impl Drop`), `AllocTrait`, `DefaultAlloc`.
    let lin_decl = alloc_decl(
        &fcu,
        DeclKind::Struct,
        "Lin",
        ContractBoundary::Public,
        DeclFlags::empty(),
        OptDeclId::NONE,
    );
    let lin_ty = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Nominal {
            decl: lin_decl,
            args: &[],
        },
    );
    publish_nominal_struct(&fcu, lin_decl, ExtraSlice::EMPTY);
    register_impl(
        &fcu,
        "impl_Linear_Lin",
        linear_trait,
        lin_ty,
        TypeHeadKey::nominal(lin_decl),
        ExtraSlice::EMPTY,
    );

    let drop_decl = alloc_decl(
        &fcu,
        DeclKind::Struct,
        "DropItem",
        ContractBoundary::Public,
        DeclFlags::empty(),
        OptDeclId::NONE,
    );
    let drop_ty = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Nominal {
            decl: drop_decl,
            args: &[],
        },
    );
    publish_nominal_struct(&fcu, drop_decl, ExtraSlice::EMPTY);
    register_impl(
        &fcu,
        "impl_Drop_DropItem",
        drop_trait,
        drop_ty,
        TypeHeadKey::nominal(drop_decl),
        ExtraSlice::EMPTY,
    );

    let alloc_trait = alloc_decl(
        &fcu,
        DeclKind::Trait,
        "AllocTrait",
        ContractBoundary::Public,
        DeclFlags::empty(),
        OptDeclId::NONE,
    );
    let def_alloc_decl = alloc_decl(
        &fcu,
        DeclKind::Struct,
        "DefaultAlloc",
        ContractBoundary::Public,
        DeclFlags::empty(),
        OptDeclId::NONE,
    );
    let def_alloc_ty = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Nominal {
            decl: def_alloc_decl,
            args: &[],
        },
    );
    publish_nominal_struct(&fcu, def_alloc_decl, ExtraSlice::EMPTY);
    register_impl(
        &fcu,
        "impl_AllocTrait_DefaultAlloc",
        alloc_trait,
        def_alloc_ty,
        TypeHeadKey::nominal(def_alloc_decl),
        ExtraSlice::EMPTY,
    );

    // 2. `struct VecLike<T, A> { ptr: *T }` + conditional `impl Drop for VecLike<T, A> where requires A :- AllocTrait`.
    let vec_decl = alloc_decl(
        &fcu,
        DeclKind::Struct,
        "VecLike",
        ContractBoundary::Public,
        DeclFlags::IS_GENERIC,
        OptDeclId::NONE,
    );
    let sym_ptr = fcu.pool.intern_sym(ThreadId::MAIN, "ptr");
    let ptr_b0 = fcu.pool.intern_term(ThreadId::MAIN, &TermKey::Pointer(b0));
    let vec_fields = fcu.pool.alloc_extra(ThreadId::MAIN, &[sym_ptr.0, ptr_b0.0]);
    publish_nominal_struct(&fcu, vec_decl, vec_fields);
    let vec_open_ty = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Nominal {
            decl: vec_decl,
            args: &[b0, b1],
        },
    );
    // ClauseItem::TraitBound { subject: b1, trait_id: alloc_trait, trait_args: [] }:
    // tag 2, subject, trait_id, arg_count=0.
    let alloc_clause = fcu
        .pool
        .alloc_extra(ThreadId::MAIN, &[2, b1.0, alloc_trait.0, 0]);
    register_impl(
        &fcu,
        "impl_Drop_VecLike",
        drop_trait,
        vec_open_ty,
        TypeHeadKey::nominal(vec_decl),
        alloc_clause,
    );

    // 3. Generic compound wrappers:
    //    - `OptWrap<T> { inner: ?T }`
    //    - `TupWrap<T> { pair: (T, i32) }`
    //    - `RecWrap<T> { rec: { a: T, b: i32 } }`
    //    - `EnumWrap<T> { one(?T), none }`
    //    - `OuterWrap<T> { mid: OptWrap<T> }`
    //    - `HeapLike<T, A> { data: VecLike<T, A> }`
    let sym_inner = fcu.pool.intern_sym(ThreadId::MAIN, "inner");
    let sym_a = fcu.pool.intern_sym(ThreadId::MAIN, "a");
    let sym_b = fcu.pool.intern_sym(ThreadId::MAIN, "b");
    let sym_one = fcu.pool.intern_sym(ThreadId::MAIN, "one");
    let sym_none = fcu.pool.intern_sym(ThreadId::MAIN, "none");

    let opt_b0 = fcu.pool.intern_term(ThreadId::MAIN, &TermKey::Optional(b0));
    let tup_b0 = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Tuple(&[b0, TermId::I32]));
    let rec_b0 = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Record(&[(sym_a, b0), (sym_b, TermId::I32)]),
    );

    let make_struct_wrap = |name: &str, field_ty: TermId| -> DeclId {
        let d = alloc_decl(
            &fcu,
            DeclKind::Struct,
            name,
            ContractBoundary::Public,
            DeclFlags::IS_GENERIC,
            OptDeclId::NONE,
        );
        let fields = fcu
            .pool
            .alloc_extra(ThreadId::MAIN, &[sym_inner.0, field_ty.0]);
        publish_nominal_struct(&fcu, d, fields);
        d
    };

    let opt_wrap = make_struct_wrap("OptWrap", opt_b0);
    let tup_wrap = make_struct_wrap("TupWrap", tup_b0);
    let rec_wrap = make_struct_wrap("RecWrap", rec_b0);

    let enum_wrap = alloc_decl(
        &fcu,
        DeclKind::Enum,
        "EnumWrap",
        ContractBoundary::Public,
        DeclFlags::IS_GENERIC,
        OptDeclId::NONE,
    );
    let enum_variants = fcu.pool.alloc_extra(
        ThreadId::MAIN,
        &[2, sym_one.0, 0, 1, sym_inner.0, opt_b0.0, sym_none.0, 1, 0],
    );
    fcu.decls.nominals.publish(
        enum_wrap.0,
        NominalHeaderData {
            kind: DeclKind::Enum,
            packed_mode: 0,
            is_sized: true,
            is_comptime_only: false,
            align_override: 0,
            type_params: ExtraSlice::EMPTY,
            fields: ExtraSlice::EMPTY,
            variants: enum_variants,
            nf_result_ty: OptTermId::NONE,
        },
    );
    fcu.decls.layouts.publish(
        enum_wrap.0,
        NominalLayoutData {
            size_bytes: 16,
            align_bytes: 8,
            field_offsets: ExtraSlice::EMPTY,
            bit_packed_valid: false,
            is_formed_nullary: true,
        },
    );

    let opt_wrap_b0 = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Nominal {
            decl: opt_wrap,
            args: &[b0],
        },
    );
    let outer_wrap = make_struct_wrap("OuterWrap", opt_wrap_b0);
    let heap_like = make_struct_wrap("HeapLike", vec_open_ty);

    let inst1 = |decl: DeclId, arg: TermId| -> TermId {
        fcu.pool
            .intern_term(ThreadId::MAIN, &TermKey::Nominal { decl, args: &[arg] })
    };
    let inst2 = |decl: DeclId, a0: TermId, a1: TermId| -> TermId {
        fcu.pool.intern_term(
            ThreadId::MAIN,
            &TermKey::Nominal {
                decl,
                args: &[a0, a1],
            },
        )
    };

    // Check `&Fcu` (`BoundEnv`) AND `PerThread` (`subst_term`) classification parity across every wrapper!
    let mut pt = fcu.per_thread(ThreadId::MAIN);
    for (label, decl) in [
        ("OptWrap", opt_wrap),
        ("TupWrap", tup_wrap),
        ("RecWrap", rec_wrap),
        ("EnumWrap", enum_wrap),
        ("OuterWrap", outer_wrap),
    ] {
        let lin_w = inst1(decl, lin_ty);
        assert!(
            default_is_linear_type(pt.fcu, lin_w),
            "{label}<Lin> MUST be linear via BoundEnv"
        );
        assert!(
            default_is_linear_type_with_tid(&mut pt, lin_w, &[]),
            "{label}<Lin> MUST be linear via subst_term"
        );

        let drop_w = inst1(decl, drop_ty);
        assert!(
            default_needs_drop_type(pt.fcu, drop_w),
            "{label}<DropItem> MUST need drop via BoundEnv"
        );
        assert!(
            default_needs_drop_type_with_tid(&mut pt, drop_w),
            "{label}<DropItem> MUST need drop via subst_term"
        );

        let i32_w = inst1(decl, TermId::I32);
        assert!(
            !default_is_linear_type(pt.fcu, i32_w),
            "{label}<i32> MUST NOT be linear"
        );
        assert!(
            !default_needs_drop_type(pt.fcu, i32_w),
            "{label}<i32> MUST NOT need drop via BoundEnv"
        );
        assert!(
            !default_needs_drop_type_with_tid(&mut pt, i32_w),
            "{label}<i32> MUST NOT need drop via subst_term"
        );
    }

    let heap_i32 = inst2(heap_like, TermId::I32, def_alloc_ty);
    assert!(
        default_needs_drop_type(pt.fcu, heap_i32),
        "HeapLike<i32, DefaultAlloc> wrapping VecLike<T, A> MUST need drop via BoundEnv"
    );
    assert!(
        default_needs_drop_type_with_tid(&mut pt, heap_i32),
        "HeapLike<i32, DefaultAlloc> wrapping VecLike<T, A> MUST need drop via subst_term"
    );
    drop(pt);

    // End-to-end `verify_unit` check 1: unconsumed `OuterWrap<Lin>` parameter MUST emit E7409!
    {
        let outer_lin = inst1(outer_wrap, lin_ty);
        let f_decl = alloc_fn_decl(
            &fcu,
            "drop_outer_lin",
            ContractBoundary::Private,
            DeclFlags::empty(),
        );
        publish_fn_sig(
            &fcu,
            f_decl,
            &[outer_lin],
            TermId::VOID,
            SafetyLevel::Safe,
            &[],
        );
        let mut b = new_builder(f_decl, BodySafety::Safe, BodyBoundary::Private);
        let sym_w = fcu.pool.intern_sym(ThreadId::MAIN, "w");
        let _loc_w = b.push_param(tr(outer_lin), OptSymId::some(sym_w), false);
        let unit = b.emit_block(&[], ExprId::NONE, tr(TermId::VOID), SPAN);
        publish_body(&fcu, f_decl, b.finish(unit));

        let mut pt = fcu.per_thread(ThreadId::MAIN);
        assert!(
            verify_unit(&mut pt, VerifyKey::Decl(f_decl), &provider).is_err(),
            "dropping unconsumed OuterWrap<Lin> MUST fail verification"
        );
        assert!(
            diag_codes(&fcu, f_decl).contains(&diag_code::LINEAR_NOT_CONSUMED),
            "expected E7409 LINEAR_NOT_CONSUMED, got {:?}",
            diag_codes(&fcu, f_decl)
        );
    }

    // End-to-end `verify_unit` check 2: `HeapLike<i32, DefaultAlloc>` leaving scope MUST schedule `ScopeExitDrop`!
    {
        let f_decl = alloc_fn_decl(
            &fcu,
            "drop_heap_like",
            ContractBoundary::Private,
            DeclFlags::empty(),
        );
        publish_fn_sig(
            &fcu,
            f_decl,
            &[heap_i32],
            TermId::VOID,
            SafetyLevel::Safe,
            &[],
        );
        let mut b = new_builder(f_decl, BodySafety::Safe, BodyBoundary::Private);
        let sym_h = fcu.pool.intern_sym(ThreadId::MAIN, "h");
        let _loc_h = b.push_param(tr(heap_i32), OptSymId::some(sym_h), false);
        let unit = b.emit_block(&[], ExprId::NONE, tr(TermId::VOID), SPAN);
        publish_body(&fcu, f_decl, b.finish(unit));

        let mut pt = fcu.per_thread(ThreadId::MAIN);
        let sum_id = verify_unit(&mut pt, VerifyKey::Decl(f_decl), &provider)
            .expect("HeapLike<i32, DefaultAlloc> scope exit drop must verify");
        let summary = fcu.summaries.get(sum_id).expect("summary");
        let plan = decode_cleanup_plan(fcu.summaries.extra_slice(summary.cleanup_sites));
        assert!(
            plan.sites
                .iter()
                .any(|c| c.action == CleanupAction::ScopeExitDrop && c.local.0 == 0),
            "expected ScopeExitDrop for HeapLike<i32, DefaultAlloc>, got {plan:?}"
        );
    }
}
