//! Comprehensive tests for per-`MonoKey` `BodyIr` → `IirUnit` lowering, ABI-shared
//! `PhysicalCodegenKey` (`DefaultAllocator` zero-`AllocErr` split vs custom allocator sharing),
//! error vs algebraic effect ABI separation, cleanup drop injection, and strict negative
//! validation (`verify_iir_unit`).

use body_ir::{
    AnalUnitId, BitSelection, BodyIrBuilder, CaptureSpec, ContractBoundary as BodyBoundary,
    EffectAbi, EffectHandlerInput, EffectOp, ErrorConversion, ExprId, FunctionPhase, IntegerOp,
    IntrinsicBinding, IntrinsicSigKind, LocalFlags, LocalMeta, MatchArmRef, MatchPlanIdx, OptSymId,
    PredicateKind, PredicateRole, SafetyLevel as BodySafety, SourceRange,
};
use fcu::{
    ContractBoundary, DeclAttrBits, DeclFlags, DeclId, DeclKind, DeclMeta, DeclSigData, ExtraSlice,
    Fcu, FileId, FnVerificationSummary, MemoryEffect, ModuleId, OptDeclId, PackageId, PurityTier,
    SafetyLevel, Sort, StableDefHash128, SummaryInput, TermId, ThreadId, TypeRef, VerifyFlags,
};
use fcu_iir::{
    AffineParamDisposition, CleanupActionKind, DropGlueRoot, EnvAbiKind, EnvDeliverySource,
    IirInstView, IirOp, IirUnitDisplay, IirVerifyError, MonoKey, MonoWorklist,
    ParamContractsSummary, PointerParamAttrs, RuntimeEnvShape, RuntimeEnvShapeId,
    SummaryCleanupPlan, SummaryCleanupSite, decode_cleanup_plan, decode_param_contracts,
    encode_cleanup_plan, encode_cleanup_sites, encode_flow_elisions, encode_param_contracts,
    intern_runtime_env_shape, lower_mono_unit, lower_mono_unit_with_shape, verify_iir_unit,
};
use semantic_pool::{EffectOpRef, RuntimeAtom, TermKey};

fn span(s: u32, e: u32) -> SourceRange {
    SourceRange::new(s, e)
}

fn register_fn_decl(
    fcu: &Fcu,
    pkg: PackageId,
    module: ModuleId,
    name: &str,
    path: &str,
    kind: DeclKind,
    attrs: DeclAttrBits,
) -> DeclId {
    let sym = fcu.pool.intern_sym(ThreadId::MAIN, name);
    let mut stable = [0u8; 16];
    let digest = flurry_hash::Sha256::digest(path.as_bytes());
    stable.copy_from_slice(&digest[..16]);
    let decl = fcu.decls.alloc_static_decl(DeclMeta {
        pkg,
        kind,
        boundary: ContractBoundary::Public,
        file: FileId(0),
        module,
        flags: DeclFlags::IS_PUBLIC,
        hir_item: 0,
        name: sym,
        parent: OptDeclId::NONE,
        stable_hash: StableDefHash128(stable),
    });
    fcu.cold_meta.set_decl_path(decl, path.to_string());
    fcu.decls.sigs.publish(
        decl.0,
        DeclSigData {
            sig: TermId::VOID,
            type_params: ExtraSlice::EMPTY,
            normal_params: ExtraSlice::EMPTY,
            param_domains: ExtraSlice::EMPTY,
            capabilities: ExtraSlice::EMPTY,
            requirements: ExtraSlice::EMPTY,
            result_guarantees: ExtraSlice::EMPTY,
            defaults: ExtraSlice::EMPTY,
            lexical_plan_id: 0,
            safety_level: SafetyLevel::Safe,
            attrs,
        },
    );
    decl
}

fn publish_summary(fcu: &Fcu, input: SummaryInput<'_>) -> FnVerificationSummary {
    let id = fcu.summaries.publish(&input);
    *fcu.summaries.get(id).expect("published summary")
}

#[test]
fn comptime_float_is_consumed_before_lowering_runtime_operations() {
    let fcu = Fcu::new(1);
    let decl = register_fn_decl(
        &fcu,
        PackageId(0),
        ModuleId(0),
        "compare",
        "app.math.compare",
        DeclKind::Function,
        DeclAttrBits::empty(),
    );
    let summary = publish_summary(&fcu, SummaryInput::default());
    let mut pt = fcu.per_thread(ThreadId::MAIN);
    let float = TypeRef::from_closed(TermId::FLOAT);
    let range = span(0, 10);
    for case in 0..4 {
        let mut b = BodyIrBuilder::new(
            AnalUnitId::ZERO,
            decl,
            FunctionPhase::Runtime,
            BodySafety::Safe,
            BodyBoundary::Public,
            range,
        );
        let value = b.emit_lit_f64(1.5f64.to_bits(), float, range);
        let root = match case {
            0 => {
                let other = b.emit_lit_f64(2.0f64.to_bits(), float, range);
                b.emit_int_binary(
                    IntegerOp::Less,
                    value,
                    other,
                    TypeRef::from_closed(TermId::BOOL),
                    range,
                )
            }
            1 => b.emit_unary_conv(
                body_ir::UnaryConvOp::PrimitiveConvert,
                value,
                TypeRef::from_closed(TermId::F64),
                range,
            ),
            2 => value,
            _ => {
                let concrete = TypeRef::from_closed(TermId::F32);
                let param = b.push_param(concrete, OptSymId::NONE, false);
                let other = b.emit_local(param, concrete, range);
                b.emit_int_binary(
                    IntegerOp::GreaterEqual,
                    other,
                    value,
                    TypeRef::from_closed(TermId::BOOL),
                    range,
                )
            }
        };
        let body = b.finish(root);
        let result = lower_mono_unit(&mut pt, MonoKey::monomorphic(decl), body.as_ref(), &summary);
        if case == 2 {
            assert!(
                result.is_err(),
                "a bare Float cannot become a machine literal"
            );
            continue;
        }
        let unit = result.unwrap();
        verify_iir_unit(&fcu, &unit).unwrap();
        let root = unit.inst_view(unit.root);
        if case == 0 {
            assert!(matches!(root, Some(IirInstView::LitBool(true))));
        } else if case == 1 {
            assert!(matches!(root, Some(IirInstView::LitF64(bits)) if bits == 1.5f64.to_bits()));
        } else {
            let Some(IirInstView::IntBinary { right, .. }) = root else {
                panic!("mixed comparison must read the runtime operand");
            };
            assert!(
                matches!(unit.inst_view(right), Some(IirInstView::LitF32(bits)) if bits == 1.5f32.to_bits())
            );
        }
    }
}
#[test]
fn loop_and_flow_check_elision_roundtrip() {
    let fcu = Fcu::new(1);
    let decl = register_fn_decl(
        &fcu,
        PackageId(0),
        ModuleId(0),
        "count_down",
        "app.math.count_down",
        DeclKind::Function,
        DeclAttrBits::empty(),
    );

    let mut b = BodyIrBuilder::new(
        AnalUnitId::ZERO,
        decl,
        FunctionPhase::Runtime,
        BodySafety::Safe,
        BodyBoundary::Public,
        span(0, 100),
    );
    let p_n = b.push_param(TypeRef::from_closed(TermId::U32), OptSymId::NONE, true);
    let loop_lbl = b.push_local(LocalMeta::new(
        TypeRef::from_closed(TermId::VOID),
        OptSymId::NONE,
        LocalFlags::LOOP_LABEL,
        1,
    ));

    let cur = b.emit_local(p_n, TypeRef::from_closed(TermId::U32), span(10, 12));
    let zero = b.emit_lit_u64(0, TypeRef::from_closed(TermId::U32), span(13, 14));
    let is_zero = b.emit_int_binary(
        IntegerOp::Equal,
        cur,
        zero,
        TypeRef::from_closed(TermId::BOOL),
        span(10, 14),
    );
    let brk = b.emit_break(loop_lbl, TypeRef::from_closed(TermId::NEVER), span(20, 25));

    // Emit two Check predicates: first proven elided in flow_elisions, second retained!
    let one = b.emit_lit_u64(1, TypeRef::from_closed(TermId::U32), span(30, 31));
    let gt_zero = b.emit_int_binary(
        IntegerOp::Greater,
        cur,
        zero,
        TypeRef::from_closed(TermId::BOOL),
        span(28, 32),
    );
    let elided_chk = b.emit_predicate(
        PredicateKind::Check,
        Some(PredicateRole::Assert),
        gt_zero,
        TypeRef::from_closed(TermId::VOID),
        span(33, 40),
    );
    let kept_chk = b.emit_predicate(
        PredicateKind::Check,
        Some(PredicateRole::Assert),
        gt_zero,
        TypeRef::from_closed(TermId::VOID),
        span(41, 48),
    );
    let dec = b.emit_int_binary(
        IntegerOp::Subtract,
        cur,
        one,
        TypeRef::from_closed(TermId::U32),
        span(50, 55),
    );
    let upd = b.emit_assign(
        p_n,
        &[],
        dec,
        TypeRef::from_closed(TermId::VOID),
        span(50, 56),
    );
    let step_blk = b.emit_block(
        &[elided_chk, kept_chk, upd],
        ExprId::NONE,
        TypeRef::from_closed(TermId::VOID),
        span(28, 60),
    );
    let branch = b.emit_if(
        is_zero,
        brk,
        step_blk,
        TypeRef::from_closed(TermId::VOID),
        span(10, 62),
    );
    let lp = b.emit_loop(
        loop_lbl,
        branch,
        TypeRef::from_closed(TermId::VOID),
        span(5, 65),
    );
    let ret_val = b.emit_local(p_n, TypeRef::from_closed(TermId::U32), span(70, 72));
    let root = b.emit_block(
        &[lp],
        ret_val,
        TypeRef::from_closed(TermId::U32),
        span(0, 80),
    );
    let body = b.finish(root);

    let elisions = encode_flow_elisions(&[elided_chk.0]);
    let summary = publish_summary(
        &fcu,
        SummaryInput {
            flags: VerifyFlags::EMPTY
                .with(VerifyFlags::IS_PURE)
                .with(VerifyFlags::NO_FREE)
                .with(VerifyFlags::NO_SYNC),
            safety_level: SafetyLevel::Safe,
            purity_tier: PurityTier::P4,
            memory_effect: MemoryEffect::None,
            boundary: ContractBoundary::Public,
            flow_elisions: &elisions,
            ..SummaryInput::default()
        },
    );

    let mut pt = fcu.per_thread(ThreadId::MAIN);
    let unit = lower_mono_unit(&mut pt, MonoKey::monomorphic(decl), body.as_ref(), &summary)
        .expect("loop lowering must succeed");
    verify_iir_unit(&fcu, &unit).expect("loop IirUnit must pass verification");

    // Verify proven check became Discard, unelided check became RuntimeCheck!
    let discard_count = unit
        .ops
        .iter()
        .filter(|&&op| op == IirOp::Discard.raw())
        .count();
    let check_count = unit
        .ops
        .iter()
        .filter(|&&op| op == IirOp::RuntimeCheck.raw())
        .count();
    assert_eq!(discard_count, 1, "elided check must lower to Discard");
    assert_eq!(
        check_count, 1,
        "non-elided check must lower to RuntimeCheck"
    );

    // Verify deterministic S-expression dump contains balanced parens and loop structure.
    let sexpr = IirUnitDisplay(&fcu, &unit).to_string();
    assert!(sexpr.contains("(loop %1"));
    assert!(sexpr.contains("(break %1)"));
    assert!(sexpr.contains("(discard "));
    assert!(sexpr.contains("(runtime-check "));
    let opens = sexpr.chars().filter(|&c| c == '(').count();
    let closes = sexpr.chars().filter(|&c| c == ')').count();
    assert_eq!(opens, closes, "S-expression parens must be balanced");
}

#[test]
fn closure_with_captures_lowers_and_verifies() {
    let fcu = Fcu::new(1);
    let decl = register_fn_decl(
        &fcu,
        PackageId(0),
        ModuleId(0),
        "make_adder",
        "app.closures.make_adder",
        DeclKind::Function,
        DeclAttrBits::empty(),
    );

    let mut b = BodyIrBuilder::new(
        AnalUnitId::ZERO,
        decl,
        FunctionPhase::Runtime,
        BodySafety::Safe,
        BodyBoundary::Public,
        span(0, 60),
    );
    let p_bias = b.push_param(TypeRef::from_closed(TermId::I32), OptSymId::NONE, false);
    let p_input = b.push_local(LocalMeta::new(
        TypeRef::from_closed(TermId::I32),
        OptSymId::NONE,
        LocalFlags::PARAM,
        1,
    ));
    let cap_bias = b.push_local(LocalMeta::new(
        TypeRef::from_closed(TermId::I32),
        OptSymId::NONE,
        LocalFlags::CAPTURE,
        1,
    ));

    let e_in = b.emit_local(p_input, TypeRef::from_closed(TermId::I32), span(20, 25));
    let e_cap = b.emit_local(cap_bias, TypeRef::from_closed(TermId::I32), span(28, 32));
    let body_sum = b.emit_int_binary(
        IntegerOp::Add,
        e_in,
        e_cap,
        TypeRef::from_closed(TermId::I32),
        span(20, 32),
    );
    let cap_init = b.emit_local(p_bias, TypeRef::from_closed(TermId::I32), span(10, 14));

    let fn_sig = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Function {
            params: &[semantic_pool::ParamSpec {
                ty: TermId::I32,
                sort: Sort::Runtime,
            }],
            result: TermId::I32,
        },
    );
    let closure_ty = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Closure {
            environment: &[TermId::I32],
            signature: fn_sig,
        },
    );
    let root = b.emit_closure(
        &[p_input],
        &[CaptureSpec {
            binding: cap_bias,
            ty: TypeRef::from_closed(TermId::I32),
            initializer: cap_init,
        }],
        body_sum,
        TypeRef::from_closed(closure_ty),
        span(15, 35),
    );
    let body = b.finish(root);

    let summary = publish_summary(
        &fcu,
        SummaryInput {
            flags: VerifyFlags::EMPTY
                .with(VerifyFlags::TERMINATES)
                .with(VerifyFlags::NO_TRAP_OR_UNWIND),
            ..SummaryInput::default()
        },
    );

    let mut pt = fcu.per_thread(ThreadId::MAIN);
    let unit = lower_mono_unit(&mut pt, MonoKey::monomorphic(decl), body.as_ref(), &summary)
        .expect("closure lowering must succeed");
    verify_iir_unit(&fcu, &unit).expect("closure IirUnit must verify");

    match unit.inst_view(unit.root).expect("root view") {
        IirInstView::Closure {
            params, captures, ..
        } => {
            assert_eq!(params.len(), 1);
            assert_eq!(captures.len(), 1);
            assert_eq!(captures[0].binding, cap_bias);
            assert_eq!(captures[0].ty.core, TermId::I32);
        }
        other => panic!("expected Closure root, got {other:?}"),
    }
}

#[test]
fn runtime_dependent_allocator_abi_sharing_vs_default_allocator_zero_alloc_err_split() {
    let fcu = Fcu::new(1);
    let alloc_err_decl = register_fn_decl(
        &fcu,
        PackageId(0),
        ModuleId(0),
        "AllocErr",
        "std.mem.AllocErr",
        DeclKind::Enum,
        DeclAttrBits::empty(),
    );
    let vec_push_decl = register_fn_decl(
        &fcu,
        PackageId(0),
        ModuleId(0),
        "push",
        "std.collections.Vec.push",
        DeclKind::Method,
        DeclAttrBits::empty(),
    );

    let alloc_err_ty = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Nominal {
            decl: alloc_err_decl,
            args: &[],
        },
    );
    let hole_t = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Hole {
            index: 0,
            sort: Sort::Type,
        },
    );
    let err_res_ty = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::ErrorResult {
            errors: &[alloc_err_ty],
            result: hole_t,
        },
    );
    let bound_env = fcu
        .pool
        .intern_env(ThreadId::MAIN, &[RuntimeAtom::bound(0, 0)]);

    // Build generic `Vec<T, quote .allocator>.push(val: T) -> !DecideAllocErr(allocator) T`
    let mut b = BodyIrBuilder::new(
        AnalUnitId::ZERO,
        vec_push_decl,
        FunctionPhase::Runtime,
        BodySafety::Safe,
        BodyBoundary::Public,
        span(0, 80),
    );
    let p_val = b.push_param(TypeRef::new(hole_t, bound_env), OptSymId::NONE, false);
    let _p_alloc = b.push_env_param(
        DeclId(99),
        0,
        TypeRef::from_closed(TermId::TY_PTR_VOID),
        OptSymId::NONE,
    );
    let ok_val = b.emit_local(p_val, TypeRef::new(hole_t, bound_env), span(10, 15));
    let ok_wrap = b.emit_error_convert(
        ErrorConversion::Success,
        ok_val,
        TypeRef::new(err_res_ty, bound_env),
        span(10, 16),
    );
    let err_val = b.emit_variant(
        alloc_err_decl,
        0,
        &[],
        TypeRef::from_closed(alloc_err_ty),
        span(20, 30),
    );
    let err_wrap = b.emit_error_convert(
        ErrorConversion::Failure,
        err_val,
        TypeRef::new(err_res_ty, bound_env),
        span(20, 31),
    );
    let cond = b.emit_lit_bool(true, TypeRef::from_closed(TermId::BOOL), span(5, 9));
    let root = b.emit_if(
        cond,
        ok_wrap,
        err_wrap,
        TypeRef::new(err_res_ty, bound_env),
        span(5, 35),
    );
    let body = b.finish(root);

    let summary = publish_summary(
        &fcu,
        SummaryInput {
            flags: VerifyFlags::EMPTY.with(VerifyFlags::MAY_ABORT_OOM),
            error_row: alloc_err_ty,
            effect_row: TermId::EMPTY_ROW,
            ..SummaryInput::default()
        },
    );

    let args_u8 = fcu.pool.alloc_term_slice(ThreadId::MAIN, &[TermId::U8]);

    // Case 1: Custom allocator A (logical_identity = 101)
    let shape_a = RuntimeEnvShape::custom_allocator_ptr(101, TermId::TY_PTR_VOID);
    let shape_a_id = intern_runtime_env_shape(shape_a.clone());
    let key_a = MonoKey::new(vec_push_decl, args_u8, shape_a_id);

    // Case 2: Distinct custom allocator B (logical_identity = 202)
    let shape_b = RuntimeEnvShape::custom_allocator_ptr(202, TermId::TY_PTR_VOID);
    let shape_b_id = intern_runtime_env_shape(shape_b.clone());
    let key_b = MonoKey::new(vec_push_decl, args_u8, shape_b_id);

    // Case 3: DefaultAllocator (zero-size static env, eliminates AllocErr -> `![] u8` = `u8`!)
    let shape_default = RuntimeEnvShape::default_allocator(Some(alloc_err_ty));
    let shape_def_id = intern_runtime_env_shape(shape_default.clone());
    let key_default = MonoKey::new(vec_push_decl, args_u8, shape_def_id);

    assert_ne!(
        key_a, key_b,
        "alloc_a and alloc_b must have distinct logical MonoKeys"
    );
    assert_ne!(key_a, key_default);

    let mut pt = fcu.per_thread(ThreadId::MAIN);
    let unit_a = lower_mono_unit_with_shape(&mut pt, key_a, &shape_a, body.as_ref(), &summary)
        .expect("custom alloc_a lowering");
    let unit_b = lower_mono_unit_with_shape(&mut pt, key_b, &shape_b, body.as_ref(), &summary)
        .expect("custom alloc_b lowering");
    let unit_def = lower_mono_unit_with_shape(
        &mut pt,
        key_default,
        &shape_default,
        body.as_ref(),
        &summary,
    )
    .expect("DefaultAllocator lowering");

    // 1. Custom alloc_a and alloc_b MUST share the EXACT SAME PhysicalCodegenKey & mangled symbol!
    assert_eq!(
        unit_a.physical_key.canonicalize(&fcu.pool),
        unit_b.physical_key.canonicalize(&fcu.pool),
        "custom alloc_a and alloc_b must share ONE compiled physical function!"
    );
    assert_eq!(unit_a.symbol, unit_b.symbol);
    assert_eq!(
        unit_a.physical_key.env_abi_kind,
        EnvAbiKind::UniformEnvPointer {
            count: 1,
            has_alloc_err: true
        }
    );
    assert_eq!(
        unit_a.env_params.len(),
        1,
        "custom allocator passes 1 physical env pointer"
    );
    assert_eq!(
        unit_a.error_row, alloc_err_ty,
        "custom allocator retains AllocErr"
    );

    // 2. DefaultAllocator MUST have a DISTINCT PhysicalCodegenKey, ZERO physical env_params,
    //    EMPTY error_row (`![] u8` -> `u8`), and lower OOM failure to `IirOp::AbortOom`!
    assert_ne!(
        unit_def.physical_key.canonicalize(&fcu.pool),
        unit_a.physical_key.canonicalize(&fcu.pool),
        "DefaultAllocator (![] T) MUST NOT share PhysicalCodegenKey with custom allocator (![AllocErr] T)!"
    );
    assert_ne!(unit_def.symbol, unit_a.symbol);
    assert_eq!(
        unit_def.physical_key.env_abi_kind,
        EnvAbiKind::DefaultAllocatorZeroAllocErr
    );
    assert_eq!(
        unit_def.env_params.len(),
        0,
        "DefaultAllocator must incur ZERO physical env parameter overhead"
    );
    assert_eq!(unit_def.error_row, TermId::EMPTY_ROW);
    assert_eq!(unit_def.return_ty.core, TermId::U8);
    assert!(
        unit_def
            .env_delivery_plan
            .entries
            .iter()
            .any(|e| e.source == EnvDeliverySource::DefaultAllocatorZeroSize)
    );
    assert!(
        unit_def.ops.iter().any(|&op| op == IirOp::AbortOom.raw()),
        "DefaultAllocator OOM path must lower to IirOp::AbortOom"
    );
}

#[test]
fn error_handling_and_direct_effect_handling_preserve_strict_abi_separation() {
    let fcu = Fcu::new(1);
    let err_decl = register_fn_decl(
        &fcu,
        PackageId(0),
        ModuleId(0),
        "InputErr",
        "app.InputErr",
        DeclKind::Enum,
        DeclAttrBits::empty(),
    );
    let eff_op_decl = register_fn_decl(
        &fcu,
        PackageId(0),
        ModuleId(0),
        "read_number",
        "app.read_number",
        DeclKind::EffectOp,
        DeclAttrBits::empty(),
    );
    let fn_decl = register_fn_decl(
        &fcu,
        PackageId(0),
        ModuleId(0),
        "combined_demo",
        "app.combined_demo",
        DeclKind::Function,
        DeclAttrBits::empty(),
    );

    let err_ty = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Nominal {
            decl: err_decl,
            args: &[],
        },
    );
    let err_res_u32 = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::ErrorResult {
            errors: &[err_ty],
            result: TermId::U32,
        },
    );
    let eff_comp_u32 = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Computation {
            effects: &[EffectOpRef {
                decl: eff_op_decl,
                args: &[],
            }],
            result: TermId::U32,
        },
    );

    let mut b = BodyIrBuilder::new(
        AnalUnitId::ZERO,
        fn_decl,
        FunctionPhase::Runtime,
        BodySafety::Safe,
        BodyBoundary::Public,
        span(0, 120),
    );
    // 1. Direct algebraic effect request inside `expr# { read_number() => 7u32 }`
    let eff_req = b.emit_effect_request(
        EffectOp {
            declaration: eff_op_decl,
            arguments: ExtraSlice::EMPTY,
        },
        EffectAbi::Direct,
        0,
        TypeRef::from_closed(TermId::U32),
        &[],
        TypeRef::from_closed(TermId::U32),
        span(10, 25),
    );
    let eff_comp = b.emit_effect_computation(
        &[EffectOp {
            declaration: eff_op_decl,
            arguments: ExtraSlice::EMPTY,
        }],
        eff_req,
        TypeRef::from_closed(eff_comp_u32),
        span(10, 26),
    );
    let wild_pat = b.pat_wild(span(30, 31));
    let seven = b.emit_lit_u64(7, TypeRef::from_closed(TermId::U32), span(35, 36));
    let handled = b.emit_effect_handle(
        eff_comp,
        &[EffectHandlerInput {
            operation: EffectOp {
                declaration: eff_op_decl,
                arguments: ExtraSlice::EMPTY,
            },
            abi: EffectAbi::Direct,
            is_inline: false,
            fallback: None,
            signature: TypeRef::from_closed(TermId::U32),
            arms: &[MatchArmRef {
                pattern: wild_pat,
                guard: ExprId::NONE,
                body: seven,
            }],
        }],
        &[],
        TypeRef::from_closed(TermId::U32),
        span(10, 40),
    );

    // 2. Error transport `ErrorConvert(Success)` + error elimination `expr! { ... }`
    let wrapped = b.emit_error_convert(
        ErrorConversion::Success,
        handled,
        TypeRef::from_closed(err_res_u32),
        span(45, 55),
    );
    let ok_pat = b.pat_error_result(fcu::OptTermId::NONE, wild_pat, span(60, 65));
    let err_pat = b.pat_error_result(err_ty.some(), wild_pat, span(70, 75));
    let zero = b.emit_lit_u64(0, TypeRef::from_closed(TermId::U32), span(80, 81));
    let root = b.emit_match(
        wrapped,
        MatchPlanIdx::NONE,
        &[
            MatchArmRef {
                pattern: ok_pat,
                guard: ExprId::NONE,
                body: seven,
            },
            MatchArmRef {
                pattern: err_pat,
                guard: ExprId::NONE,
                body: zero,
            },
        ],
        TypeRef::from_closed(TermId::U32),
        span(45, 90),
    );
    let body = b.finish(root);

    let summary = publish_summary(
        &fcu,
        SummaryInput {
            flags: VerifyFlags::EMPTY
                .with(VerifyFlags::TERMINATES)
                .with(VerifyFlags::NO_TRAP_OR_UNWIND),
            error_row: TermId::EMPTY_ROW,
            effect_row: TermId::EMPTY_ROW,
            ..SummaryInput::default()
        },
    );

    let mut pt = fcu.per_thread(ThreadId::MAIN);
    let unit = lower_mono_unit(
        &mut pt,
        MonoKey::monomorphic(fn_decl),
        body.as_ref(),
        &summary,
    )
    .expect("error + direct effect lowering must succeed");
    verify_iir_unit(&fcu, &unit).expect("unit must pass strict ABI separation checks");

    assert!(unit.ops.contains(&IirOp::EffectRequest.raw()));
    assert!(unit.ops.contains(&IirOp::EffectHandle.raw()));
    assert!(unit.ops.contains(&IirOp::ErrorWrap.raw()));
    assert!(unit.ops.contains(&IirOp::ErrorElim.raw()));
}

#[test]
fn cleanup_drop_injection_and_transitive_worklist_discovery() {
    let fcu = Fcu::new(1);
    let res_struct = register_fn_decl(
        &fcu,
        PackageId(0),
        ModuleId(0),
        "FileHandle",
        "std.io.FileHandle",
        DeclKind::Struct,
        DeclAttrBits::empty(),
    );
    let helper_fn = register_fn_decl(
        &fcu,
        PackageId(0),
        ModuleId(0),
        "helper",
        "app.helper",
        DeclKind::Function,
        DeclAttrBits::empty(),
    );
    let main_fn = register_fn_decl(
        &fcu,
        PackageId(0),
        ModuleId(0),
        "use_file",
        "app.use_file",
        DeclKind::Function,
        DeclAttrBits::empty(),
    );

    let handle_ty = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Nominal {
            decl: res_struct,
            args: &[],
        },
    );

    let mut b = BodyIrBuilder::new(
        AnalUnitId::ZERO,
        main_fn,
        FunctionPhase::Runtime,
        BodySafety::Safe,
        BodyBoundary::Public,
        span(0, 100),
    );
    let loc_file = b.push_local(LocalMeta::new(
        TypeRef::from_closed(handle_ty),
        OptSymId::NONE,
        LocalFlags::empty(),
        0,
    ));
    let bv_loc = b.push_local(LocalMeta::new(
        TypeRef::from_closed(TermId::BV8),
        OptSymId::NONE,
        LocalFlags::MUTABLE,
        0,
    ));

    let callee_ref = b.emit_function(helper_fn, TypeRef::from_closed(TermId::VOID), span(5, 11));
    let call_helper = b.emit_call_simple(
        callee_ref,
        &[],
        TypeRef::from_closed(TermId::U32),
        span(5, 13),
    );

    // Also include a BitUpdate with BitSelection + a concrete Intrinsic!
    let bit_one = b.emit_lit_u64(1, TypeRef::from_closed(TermId::BV1), span(15, 16));
    let bit_upd = b.emit_bit_update(
        bv_loc,
        &[],
        TypeRef::from_closed(TermId::BV8),
        &[BitSelection::Static { start: 0, end: 1 }],
        bit_one,
        TypeRef::from_closed(TermId::VOID),
        span(15, 25),
    );
    let intr = b.emit_intrinsic(
        DeclId(7),
        1,
        Some(IntrinsicBinding {
            comptime: false,
            operation_id: 42,
            sig_kind: IntrinsicSigKind::Concrete,
            sig_term: TermId::U32,
        }),
        &[call_helper],
        TypeRef::from_closed(TermId::U32),
        span(26, 40),
    );
    let root = b.emit_block(
        &[bit_upd],
        intr,
        TypeRef::from_closed(TermId::U32),
        span(0, 50),
    );
    let body = b.finish(root);

    let cleanup_words = encode_cleanup_sites(&[SummaryCleanupSite {
        guard_root: false,
        body_expr_id: root.0,
        action: CleanupActionKind::InvokeDrop,
        field_index: None,
        local: loc_file,
        payload: handle_ty.0,
    }]);
    let summary = publish_summary(
        &fcu,
        SummaryInput {
            flags: VerifyFlags::EMPTY
                .with(VerifyFlags::AFFINE_ONCE_VERIFIED)
                .with(VerifyFlags::NEEDS_DROP_GLUE),
            cleanup_sites: &cleanup_words,
            ..SummaryInput::default()
        },
    );

    let mut pt = fcu.per_thread(ThreadId::MAIN);
    let unit = lower_mono_unit(
        &mut pt,
        MonoKey::monomorphic(main_fn),
        body.as_ref(),
        &summary,
    )
    .expect("cleanup + bitvec + intrinsic lowering");
    verify_iir_unit(&fcu, &unit).expect("unit must verify");

    // Verify CleanupScope + DropCall injected and transitive MonoKey + DropGlueRoot collected!
    assert_eq!(unit.cleanup_sites.len(), 1);
    assert_eq!(unit.drop_glues.len(), 1);
    assert_eq!(
        unit.drop_glues[0],
        DropGlueRoot::new(handle_ty, RuntimeEnvShapeId::EMPTY)
    );
    assert_eq!(unit.callees.len(), 1);
    assert_eq!(unit.callees[0].decl, helper_fn);
    assert!(unit.ops.contains(&IirOp::CleanupScope.raw()));
    assert!(unit.ops.contains(&IirOp::DropCall.raw()));
    assert!(unit.ops.contains(&IirOp::BitUpdate.raw()));
    assert!(unit.ops.contains(&IirOp::Intrinsic.raw()));

    // Feed discovered roots into MonoWorklist and verify deduplication!
    let mut wl = MonoWorklist::new();
    for &c in &unit.callees {
        assert!(wl.enqueue_mono(&fcu.pool, c));
        assert!(
            !wl.enqueue_mono(&fcu.pool, c),
            "duplicate callee must be deduplicated"
        );
    }
    for &dg in &unit.drop_glues {
        assert!(wl.record_drop_glue(&fcu.pool, dg));
        assert!(!wl.record_drop_glue(&fcu.pool, dg));
    }
    assert_eq!(wl.pending_len(), 1);
    assert_eq!(wl.drop_glues().len(), 1);
}

#[test]
fn drop_worklist_uses_linkage_origin_classes_without_merging_alias_patterns() {
    let fcu = Fcu::new(1);
    let root = |ids: [u64; 3]| {
        let mut shape = RuntimeEnvShape::empty();
        for (hole, id) in ids.into_iter().enumerate() {
            shape
                .slots
                .push(fcu_iir::RuntimeEnvSlotSpec::custom_allocator_ptr(
                    hole as u32,
                    id,
                    TermId::TY_PTR_VOID,
                ));
        }
        DropGlueRoot::new(TermId::TY_PTR_VOID, intern_runtime_env_shape(shape))
    };
    let original = root([71, 0, 71]);
    let renamed = root([0, 1, 0]);
    let independent = root([0, 1, 2]);
    let symbol = |r| fcu_iir::mangle_drop_glue_symbol(&fcu, &r);
    assert_ne!(original, renamed);
    assert_eq!(symbol(original), symbol(renamed));
    assert_ne!(symbol(original), symbol(independent));
    let mut work = MonoWorklist::new();
    assert!(work.record_drop_glue(&fcu.pool, original));
    assert!(!work.record_drop_glue(&fcu.pool, renamed));
    assert!(work.record_drop_glue(&fcu.pool, independent));
    assert_eq!(work.drop_glues(), &[renamed, independent]);
}

#[test]
fn verify_iir_unit_rejects_unresolved_hole_pending_comptime_dangling_env_and_abi_violations() {
    let fcu = Fcu::new(1);
    let decl = register_fn_decl(
        &fcu,
        PackageId(0),
        ModuleId(0),
        "bad_fn",
        "app.bad_fn",
        DeclKind::Function,
        DeclAttrBits::empty(),
    );

    // Start from a valid base IirUnit, then mutate copies to verify every negative rule!
    let mut b = BodyIrBuilder::new(
        AnalUnitId::ZERO,
        decl,
        FunctionPhase::Runtime,
        BodySafety::Safe,
        BodyBoundary::Public,
        span(0, 20),
    );
    let lit = b.emit_lit_u64(42, TypeRef::from_closed(TermId::U32), span(0, 2));
    let body = b.finish(lit);
    let summary = publish_summary(&fcu, SummaryInput::default());
    let mut pt = fcu.per_thread(ThreadId::MAIN);
    let valid_base = lower_mono_unit(&mut pt, MonoKey::monomorphic(decl), body.as_ref(), &summary)
        .expect("valid base");

    // 1. Unresolved Hole MUST be rejected!
    let hole = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Hole {
            index: 0,
            sort: Sort::Type,
        },
    );
    let mut bad_hole = valid_base.clone();
    bad_hole.return_ty = TypeRef::from_closed(hole);
    let errs = verify_iir_unit(&fcu, &bad_hole).expect_err("unresolved Hole must be rejected");
    assert!(
        errs.iter()
            .any(|e| matches!(e, IirVerifyError::UnresolvedHole { index: 0, .. }))
    );

    // 2. Pending DeferredErrorResult MUST be rejected!
    let pending_def_err = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::DeferredErrorResult {
            errors: hole,
            result: TermId::U32,
        },
    );
    let mut bad_deferred = valid_base.clone();
    bad_deferred.tys[0] = TypeRef::from_closed(pending_def_err);
    let errs = verify_iir_unit(&fcu, &bad_deferred)
        .expect_err("pending DeferredErrorResult must be rejected");
    assert!(errs.iter().any(|e| matches!(
        e,
        IirVerifyError::PendingComptimeComputation {
            kind: "DeferredErrorResult",
            ..
        }
    )));

    // 3. Pending ComptimeCall MUST be rejected!
    let pending_call = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::ComptimeCall {
            decl: DeclId(10),
            ty: TermId::TYPE,
            type_args: &[],
            args: &[],
        },
    );
    let mut bad_ct_call = valid_base.clone();
    bad_ct_call.return_ty = TypeRef::from_closed(pending_call);
    let errs =
        verify_iir_unit(&fcu, &bad_ct_call).expect_err("pending ComptimeCall must be rejected");
    assert!(errs.iter().any(|e| matches!(
        e,
        IirVerifyError::PendingComptimeComputation {
            kind: "ComptimeCall",
            ..
        }
    )));

    // 4. Dangling RuntimeEnvId (referencing non-existent local slot 99) MUST be rejected!
    let dangling_env = fcu
        .pool
        .intern_env(ThreadId::MAIN, &[RuntimeAtom::local(decl.0, 99)]);
    let mut bad_env = valid_base.clone();
    bad_env.tys[0] = TypeRef::new(TermId::U32, dangling_env);
    let errs = verify_iir_unit(&fcu, &bad_env).expect_err("dangling RuntimeEnv must be rejected");
    assert!(
        errs.iter()
            .any(|e| matches!(e, IirVerifyError::DanglingRuntimeEnv { .. }))
    );

    // 5. Invalid Break loop target (no enclosing Loop) MUST be rejected!
    let mut bad_break = valid_base.clone();
    let lbl = body_ir::LocalIdx(0);
    bad_break.locals.push(fcu_iir::IirLocalMeta {
        ty: TypeRef::from_closed(TermId::VOID),
        name: OptSymId::NONE,
        flags: LocalFlags::LOOP_LABEL,
        scope_depth: 0,
    });
    let brk_id = bad_break.push_inst(
        IirOp::Break,
        lbl.0 as u64,
        TypeRef::from_closed(TermId::NEVER),
        span(1, 5),
    );
    bad_break.root = brk_id;
    let errs =
        verify_iir_unit(&fcu, &bad_break).expect_err("stray Break outside Loop must be rejected");
    assert!(
        errs.iter()
            .any(|e| matches!(e, IirVerifyError::InvalidLoopTarget { .. }))
    );

    // 6. Error vs Effect ABI cross-contamination MUST be rejected!
    let comp_ty = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Computation {
            effects: &[EffectOpRef {
                decl: DeclId(55),
                args: &[],
            }],
            result: TermId::U32,
        },
    );
    let mut bad_abi = valid_base.clone();
    bad_abi.error_row = comp_ty;
    let errs = verify_iir_unit(&fcu, &bad_abi)
        .expect_err("Computation in error_row must be rejected as ABI contamination");
    assert!(
        errs.iter()
            .any(|e| matches!(e, IirVerifyError::ErrorEffectAbiContamination { .. }))
    );

    // 7. Legitimate closed NormalForm (`Identity<u32>`) MUST be ACCEPTED (never unfolded or rejected)!
    let nf_term = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::NormalForm {
            head: DeclId(77),
            sort: Sort::Type,
            args: &[TermId::U32],
        },
    );
    let mut valid_nf = valid_base;
    valid_nf.return_ty = TypeRef::from_closed(nf_term);
    verify_iir_unit(&fcu, &valid_nf)
        .expect("closed NormalForm with concrete args MUST be accepted by verify_iir_unit");
}

#[test]
fn supplemental_drop_roots_are_lane_independent_without_reordering_cleanup() {
    let lower = |swap: bool| {
        let fcu = Fcu::new(2);
        let register = |name: &str, kind| {
            register_fn_decl(
                &fcu,
                PackageId(0),
                ModuleId(0),
                name,
                name,
                kind,
                DeclAttrBits::empty(),
            )
        };
        let nominal = |name: &str, lane| {
            let decl = register(name, DeclKind::Struct);
            fcu.pool
                .intern_term(ThreadId(lane), &TermKey::Nominal { decl, args: &[] })
        };
        let first = nominal("First", 0);
        let last = nominal("Last", 0);
        let a = nominal("GuardA", u16::from(swap));
        let b = nominal("GuardB", u16::from(!swap));
        assert_eq!(a > b, swap);
        let decl = register("caller", DeclKind::Function);
        let mut body = BodyIrBuilder::new(
            AnalUnitId::ZERO,
            decl,
            FunctionPhase::Runtime,
            BodySafety::Safe,
            BodyBoundary::Public,
            span(0, 10),
        );
        let mut sites = [first, last].map(|ty| SummaryCleanupSite {
            guard_root: false,
            body_expr_id: 0,
            action: CleanupActionKind::ScopeExitDrop,
            field_index: None,
            local: body.push_local(LocalMeta::new(
                TypeRef::from_closed(ty),
                OptSymId::NONE,
                LocalFlags::empty(),
                0,
            )),
            payload: ty.0,
        });
        let root = body.emit_lit_u64(0, TypeRef::from_closed(TermId::U32), span(2, 3));
        let body = body.finish(root);
        for site in &mut sites {
            site.body_expr_id = root.0;
        }
        let mut roots = [first, last, a, b, b];
        roots.sort_unstable();
        let words = encode_cleanup_plan(&sites, &roots);
        let summary = publish_summary(
            &fcu,
            SummaryInput {
                flags: VerifyFlags::EMPTY.with(VerifyFlags::NEEDS_DROP_GLUE),
                cleanup_sites: &words,
                ..SummaryInput::default()
            },
        );
        let mut pt = fcu.per_thread(ThreadId::MAIN);
        let unit = lower_mono_unit(&mut pt, MonoKey::monomorphic(decl), body.as_ref(), &summary)
            .expect("lowering with supplemental roots");
        assert_eq!(unit.cleanup_sites.len(), 2);
        assert_eq!(unit.drop_glues.len(), 4);
        for (i, expected) in sites.iter().rev().enumerate() {
            let site = unit.cleanup_sites[i];
            assert_eq!(site.local, expected.local);
            assert_eq!(site.drop_glue_idx, Some(i as u32));
            assert_eq!(unit.drop_glues[i].ty.0, expected.payload);
        }
        assert!(unit.drop_glues[2..].iter().any(|r| r.ty == a));
        assert!(unit.drop_glues[2..].iter().any(|r| r.ty == b));
        (
            unit.symbol,
            unit.link_digest,
            unit.physical_key.drop_and_dispatch_hash,
            unit.content_hash,
        )
    };
    assert_eq!(lower(false), lower(true));
}

#[test]
fn supplemental_drop_roots_reject_unknown_handles_and_unresolved_types() {
    let fcu = Fcu::new(1);
    let decl = register_fn_decl(
        &fcu,
        PackageId(0),
        ModuleId(0),
        "reject",
        "app.reject",
        DeclKind::Function,
        DeclAttrBits::empty(),
    );
    let mut body = BodyIrBuilder::new(
        AnalUnitId::ZERO,
        decl,
        FunctionPhase::Runtime,
        BodySafety::Safe,
        BodyBoundary::Public,
        span(0, 10),
    );
    let root = body.emit_lit_u64(0, TypeRef::from_closed(TermId::U32), span(2, 3));
    let body = body.finish(root);
    let hole = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Hole {
            index: 0,
            sort: Sort::Type,
        },
    );
    let mut pt = fcu.per_thread(ThreadId::MAIN);
    for invalid in [
        TermId(u32::MAX),
        TermId(0x00ff_ffff),
        TermId::from_lane_idx(128, 0),
        hole,
    ] {
        let words = encode_cleanup_plan(&[], &[TermId::U32, invalid]);
        let summary = publish_summary(
            &fcu,
            SummaryInput {
                flags: VerifyFlags::EMPTY.with(VerifyFlags::NEEDS_DROP_GLUE),
                cleanup_sites: &words,
                ..SummaryInput::default()
            },
        );
        assert!(
            lower_mono_unit(&mut pt, MonoKey::monomorphic(decl), body.as_ref(), &summary).is_err()
        );
    }
}

#[test]
fn fcu_verify_wire_codec_cleanup_plan_and_param_contracts_roundtrip() {
    let fcu = Fcu::new(1);
    let res_a = register_fn_decl(
        &fcu,
        PackageId(0),
        ModuleId(0),
        "OwnedBuf",
        "std.mem.OwnedBuf",
        DeclKind::Struct,
        DeclAttrBits::empty(),
    );
    let res_b = register_fn_decl(
        &fcu,
        PackageId(0),
        ModuleId(0),
        "ExtraGuard",
        "std.mem.ExtraGuard",
        DeclKind::Struct,
        DeclAttrBits::empty(),
    );
    let fn_decl = register_fn_decl(
        &fcu,
        PackageId(0),
        ModuleId(0),
        "transfer_buf",
        "app.transfer_buf",
        DeclKind::Function,
        DeclAttrBits::empty(),
    );

    let ty_a = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Nominal {
            decl: res_a,
            args: &[],
        },
    );
    let ty_b = fcu.pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Nominal {
            decl: res_b,
            args: &[],
        },
    );

    let mut b = BodyIrBuilder::new(
        AnalUnitId::ZERO,
        fn_decl,
        FunctionPhase::Runtime,
        BodySafety::Safe,
        BodyBoundary::Public,
        span(0, 60),
    );
    let p0 = b.push_param(
        TypeRef::from_closed(TermId::TY_PTR_U8),
        OptSymId::NONE,
        false,
    );
    let p1 = b.push_param(
        TypeRef::from_closed(TermId::TY_PTR_U8),
        OptSymId::NONE,
        false,
    );
    let loc_buf = b.push_local(LocalMeta::new(
        TypeRef::from_closed(ty_a),
        OptSymId::NONE,
        LocalFlags::empty(),
        0,
    ));
    let _ = (p0, p1);
    let root = b.emit_lit_u64(0, TypeRef::from_closed(TermId::U32), span(10, 11));
    let body = b.finish(root);

    // Encode `fcu_verify`-compatible cleanup plan with both sites and trailing `drop_glue_roots`
    let plan = SummaryCleanupPlan {
        sites: vec![
            SummaryCleanupSite {
                guard_root: false,
                body_expr_id: root.0,
                action: CleanupActionKind::ScopeExitDrop,
                field_index: None,
                local: loc_buf,
                payload: ty_a.0,
            },
            SummaryCleanupSite {
                guard_root: false,
                body_expr_id: root.0,
                action: CleanupActionKind::ConditionalDrop,
                field_index: None,
                local: loc_buf,
                payload: ty_a.0,
            },
        ],
        drop_glue_roots: vec![ty_b],
    };
    let cleanup_words = encode_cleanup_plan(&plan.sites, &plan.drop_glue_roots);
    let decoded_plan = decode_cleanup_plan(&cleanup_words);
    assert_eq!(decoded_plan, plan);

    let mut guarded = plan.sites[1];
    guarded.guard_root = true;
    guarded.field_index = Some(3);
    let words = encode_cleanup_sites(&[guarded]);
    assert_eq!(words[3], (4 << 8) | 0x80 | 1);
    assert_eq!(decode_cleanup_plan(&words).sites, [guarded]);

    // Encode `fcu_verify`-compatible param contracts (with separated pair + pointer attrs)
    let contracts = ParamContractsSummary {
        params: vec![
            (
                PointerParamAttrs::NOALIAS
                    | PointerParamAttrs::NO_CAPTURE
                    | PointerParamAttrs::NONNULL
                    | PointerParamAttrs::DEREFERENCEABLE,
                AffineParamDisposition::BorrowRead,
            ),
            (
                PointerParamAttrs::READONLY | PointerParamAttrs::NONNULL,
                AffineParamDisposition::BorrowRead,
            ),
        ],
        separated_pairs: vec![(0, 1)],
    };
    let param_words = encode_param_contracts(&contracts);
    let decoded_contracts = decode_param_contracts(&param_words);
    assert_eq!(decoded_contracts, contracts);

    let summary = publish_summary(
        &fcu,
        SummaryInput {
            flags: VerifyFlags::EMPTY
                .with(VerifyFlags::AFFINE_ONCE_VERIFIED)
                .with(VerifyFlags::NEEDS_DROP_GLUE)
                .with(VerifyFlags::TERMINATES)
                .with(VerifyFlags::NO_TRAP_OR_UNWIND),
            cleanup_sites: &cleanup_words,
            param_contracts: &param_words,
            ..SummaryInput::default()
        },
    );

    let mut pt = fcu.per_thread(ThreadId::MAIN);
    let unit = lower_mono_unit(
        &mut pt,
        MonoKey::monomorphic(fn_decl),
        body.as_ref(),
        &summary,
    )
    .expect("fcu_verify wire-format lowering must succeed");
    verify_iir_unit(&fcu, &unit).expect("lowered unit must verify");

    // Both the site drop type (`ty_a`) AND the explicit summary `drop_glue_root` (`ty_b`)
    // must be registered on `unit.drop_glues`!
    assert_eq!(unit.cleanup_sites.len(), 2);
    assert!(
        unit.drop_glues
            .contains(&DropGlueRoot::new(ty_a, RuntimeEnvShapeId::EMPTY))
    );
    assert!(
        unit.drop_glues
            .contains(&DropGlueRoot::new(ty_b, RuntimeEnvShapeId::EMPTY))
    );

    // Param pointer attributes + `separated_pairs` must propagate onto `unit.params`!
    assert!(
        unit.params[0]
            .ptr_attrs
            .contains(PointerParamAttrs::NOALIAS)
    );
    assert!(
        unit.params[0]
            .ptr_attrs
            .contains(PointerParamAttrs::NO_CAPTURE)
    );
    assert!(
        unit.params[0]
            .ptr_attrs
            .contains(PointerParamAttrs::NONNULL)
    );
    assert!(
        unit.params[0]
            .ptr_attrs
            .contains(PointerParamAttrs::DEREFERENCEABLE)
    );
    // Issue 0177: `separated_pairs` is preserved on `unit.separated_params`, but pairwise
    // separation must NOT unilaterally promote Param 1 to function-wide `NOALIAS` when
    // `fcu_verify` did not certify `PointerParamAttrs::NOALIAS` on Param 1!
    assert_eq!(unit.separated_params, vec![(0, 1)]);
    assert!(
        !unit.params[1]
            .ptr_attrs
            .contains(PointerParamAttrs::NOALIAS)
    );
    assert!(
        unit.params[1]
            .ptr_attrs
            .contains(PointerParamAttrs::READONLY)
    );
    assert!(
        unit.params[1]
            .ptr_attrs
            .contains(PointerParamAttrs::NONNULL)
    );
}

#[test]
fn evidence_order_survives_decl_renumbering_and_deep_computation_rows() {
    fn signature(names: [&str; 2]) -> Vec<(String, u64)> {
        let fcu = Fcu::new(1);
        let [first, second] = names.map(|name| {
            register_fn_decl(
                &fcu,
                PackageId(0),
                ModuleId(0),
                name,
                &format!("app.{name}"),
                DeclKind::EffectOp,
                DeclAttrBits::empty(),
            )
        });
        let mut result = TermId::U32;
        for n in 0..12 {
            result = fcu.pool.intern_term(
                ThreadId::MAIN,
                &TermKey::Computation {
                    effects: &[EffectOpRef {
                        decl: if n == 0 { first } else { second },
                        args: &[TermId::U32],
                    }],
                    result,
                },
            );
        }
        let slots = fcu_iir::unit::collect_evidence_slots(&fcu, result);
        assert_eq!(slots.len(), 2);
        let args = fcu.pool.alloc_term_slice(ThreadId::MAIN, &[TermId::U32]);
        let key = fcu_iir::unit::hash_effect_op_args(&fcu, args);
        slots
            .into_iter()
            .map(|slot| {
                assert_eq!(slot.op_args_hash, key);
                (
                    fcu.cold_meta.decl_path(slot.op_decl).unwrap().to_string(),
                    slot.op_args_hash,
                )
            })
            .collect()
    }
    assert_eq!(signature(["askα", "askβ"]), signature(["askβ", "askα"]));
}

#[test]
fn execution_context_follows_deep_value_storage_but_not_pointees() {
    let fcu = Fcu::new(1);
    let mut term = TermId::CONTINUATION;
    for _ in 0..64 {
        term = fcu
            .pool
            .intern_term(ThreadId::MAIN, &TermKey::Optional(term));
    }
    let ptr = fcu
        .pool
        .intern_term(ThreadId::MAIN, &TermKey::Pointer(term));
    assert!(fcu_iir::unit::type_carries_continuation(&fcu, term));
    assert!(!fcu_iir::unit::type_carries_continuation(&fcu, ptr));
}

#[test]
fn value_environment_rejects_missing_and_pointer_carriers_before_llvm() {
    let fcu = Fcu::new(1);
    let decl = register_fn_decl(
        &fcu,
        PackageId(0),
        ModuleId(0),
        "read_key",
        "app.read_key",
        DeclKind::Function,
        DeclAttrBits::empty(),
    );
    let mut b = BodyIrBuilder::new(
        AnalUnitId::ZERO,
        decl,
        FunctionPhase::Runtime,
        BodySafety::Safe,
        BodyBoundary::Public,
        span(0, 10),
    );
    let ty = TypeRef::from_closed(TermId::U32);
    let key = b.push_env_param(decl, 0, ty, OptSymId::NONE);
    let root = b.emit_local(key, ty, span(4, 7));
    let body = b.finish(root);
    let summary = publish_summary(&fcu, SummaryInput::default());
    let mut pt = fcu.per_thread(ThreadId::MAIN);
    let mut lower = |shape| {
        lower_mono_unit(
            &mut pt,
            MonoKey::new(decl, ExtraSlice::EMPTY, shape),
            body.as_ref(),
            &summary,
        )
    };
    assert!(lower(RuntimeEnvShapeId::EMPTY).is_err());
    assert!(lower(RuntimeEnvShapeId::CUSTOM_ALLOCATOR_PTR).is_err());
    let mut shape = RuntimeEnvShape::empty();
    shape.slots.push(fcu_iir::RuntimeEnvSlotSpec::runtime_value(
        0,
        0,
        TermId::U32,
    ));
    let unit = lower(intern_runtime_env_shape(shape)).unwrap();
    assert_eq!(unit.env_params[0].ty, ty);
}

#[test]
fn issue_0310_continuation_storage_follows_instantiated_fields_and_array_length() {
    use fcu_iir::unit::type_carries_continuation;
    let fcu = Fcu::new(1);
    let tid = ThreadId::MAIN;
    let decl = |name, path, kind| {
        register_fn_decl(
            &fcu,
            PackageId(0),
            ModuleId(0),
            name,
            path,
            kind,
            DeclAttrBits::empty(),
        )
    };
    let field = |name, path, ty: TermId| {
        let id = decl(name, path, DeclKind::Struct);
        let fields = fcu
            .pool
            .alloc_extra(tid, &[fcu.pool.intern_sym(tid, "value").0, ty.0]);
        fcu.decls.nominals.publish(
            id.0,
            fcu::NominalHeaderData {
                kind: DeclKind::Struct,
                packed_mode: 0,
                is_sized: true,
                is_comptime_only: false,
                align_override: 0,
                type_params: ExtraSlice::EMPTY,
                fields,
                variants: ExtraSlice::EMPTY,
                nf_result_ty: fcu::OptTermId::NONE,
            },
        );
        id
    };
    let bound = fcu.pool.intern_term(
        tid,
        &TermKey::Bound {
            depth: 0,
            index: 0,
            sort: Sort::Type,
        },
    );
    let optional = fcu.pool.intern_term(tid, &TermKey::Optional(bound));
    let inner = field("Inner", "app.Inner", optional);
    let apply = |decl, arg| {
        fcu.pool
            .intern_term(tid, &TermKey::Nominal { decl, args: &[arg] })
    };
    let outer = field("Outer", "app.Outer", apply(inner, bound));
    let carries = |ty| type_carries_continuation(&fcu, ty);
    let k = TermId::CONTINUATION;
    let ptr = fcu.pool.intern_term(tid, &TermKey::Pointer(k));
    assert!(carries(apply(outer, k)));
    assert!(!carries(apply(outer, ptr)));
    assert!(!carries(apply(outer, TermId::U32)));
    let array = |head, n| {
        let len = fcu.pool.intern_term(tid, &TermKey::ValIntI32(n));
        fcu.pool.intern_term(
            tid,
            &TermKey::NormalForm {
                head,
                sort: Sort::Type,
                args: &[apply(outer, k), len],
            },
        )
    };
    let builtin = decl("Array", "builtin.Array", DeclKind::NormalFormHead);
    let user = decl("Array", "app.Array", DeclKind::NormalFormHead);
    assert!(carries(array(builtin, 2)));
    assert!(!carries(array(builtin, 0)));
    assert!(!carries(array(user, 2)));
}

#[test]
fn extract_comptime_arg_uses_unified_comptime_vm_for_pure_comptime_fn_and_struct_field() {
    use semantic_pool::ParamSpec;
    use std::sync::Arc;

    let fcu = Fcu::new(1);
    let tid = ThreadId::MAIN;

    let publish_sig = |decl: DeclId, sig: TermId, attrs: DeclAttrBits| {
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
                attrs,
            },
        );
    };

    // 1. Register `pure comptime fn next_width(w: usize) -> usize { bit_shr(w, 1usize) }`.
    let nw_sym = fcu.pool.intern_sym(tid, "next_width");
    let mut nw_hash = [0u8; 16];
    nw_hash.copy_from_slice(&flurry_hash::Sha256::digest(b"app.next_width")[..16]);
    let next_width_decl = fcu.decls.alloc_static_decl(DeclMeta {
        pkg: PackageId(0),
        kind: DeclKind::Function,
        boundary: ContractBoundary::Public,
        file: FileId(0),
        module: ModuleId(0),
        flags: DeclFlags::IS_PUBLIC | DeclFlags::IS_COMPTIME | DeclFlags::IS_PURE,
        hir_item: 0,
        name: nw_sym,
        parent: OptDeclId::NONE,
        stable_hash: StableDefHash128(nw_hash),
    });
    fcu.cold_meta
        .set_decl_path(next_width_decl, "app.next_width".to_string());
    let nw_fn_ty = fcu.pool.intern_term(
        tid,
        &TermKey::Function {
            params: &[ParamSpec {
                ty: TermId::USIZE,
                sort: Sort::ComptimeValue,
            }],
            result: TermId::USIZE,
        },
    );
    let nw_ct_ty = fcu
        .pool
        .intern_term(tid, &TermKey::ComptimeFunction(nw_fn_ty));
    publish_sig(next_width_decl, nw_ct_ty, DeclAttrBits::PURE_COMPTIME);

    let mut nw_b = BodyIrBuilder::new(
        AnalUnitId::ZERO,
        next_width_decl,
        FunctionPhase::Comptime,
        BodySafety::Safe,
        BodyBoundary::Public,
        span(0, 60),
    );
    let usize_tr = TypeRef::from_closed(TermId::USIZE);
    let p_w = nw_b.push_param(usize_tr, OptSymId::NONE, false);
    let w_local = nw_b.emit_local(p_w, usize_tr, span(1, 2));
    let one_lit = nw_b.emit_lit_u64(1, usize_tr, span(3, 4));
    let bit_shr_sym = fcu.pool.intern_sym(tid, "wrapping_shr");
    let shifted = nw_b.emit_intrinsic(
        DeclId(0x494E_5452),
        bit_shr_sym.0,
        None,
        &[w_local, one_lit],
        usize_tr,
        span(5, 15),
    );
    let nw_body = nw_b.finish(shifted);
    let nw_handle = fcu.body_store.insert(Arc::new(nw_body));
    fcu.decls.bodies.set(next_width_decl.0, nw_handle);

    // 2. Register `struct Config { width: usize }` and `fn descend(comptime width: usize, rem: usize) -> usize`.
    let cfg_decl = register_fn_decl(
        &fcu,
        PackageId(0),
        ModuleId(0),
        "Config",
        "app.Config",
        DeclKind::Struct,
        DeclAttrBits::empty(),
    );
    let width_sym = fcu.pool.intern_sym(tid, "width");
    let cfg_fields = fcu.pool.alloc_extra(tid, &[width_sym.0, TermId::USIZE.0]);
    fcu.decls.nominals.publish(
        cfg_decl.0,
        fcu::NominalHeaderData {
            kind: DeclKind::Struct,
            packed_mode: 0,
            is_sized: true,
            is_comptime_only: false,
            align_override: 0,
            type_params: ExtraSlice::EMPTY,
            fields: cfg_fields,
            variants: ExtraSlice::EMPTY,
            nf_result_ty: fcu::OptTermId::NONE,
        },
    );
    let cfg_ty = fcu.pool.intern_term(
        tid,
        &TermKey::Nominal {
            decl: cfg_decl,
            args: &[],
        },
    );

    let descend_sym = fcu.pool.intern_sym(tid, "descend");
    let mut desc_hash = [0u8; 16];
    desc_hash.copy_from_slice(&flurry_hash::Sha256::digest(b"app.descend")[..16]);
    let descend_decl = fcu.decls.alloc_static_decl(DeclMeta {
        pkg: PackageId(0),
        kind: DeclKind::Function,
        boundary: ContractBoundary::Public,
        file: FileId(0),
        module: ModuleId(0),
        flags: DeclFlags::IS_PUBLIC,
        hir_item: 0,
        name: descend_sym,
        parent: OptDeclId::NONE,
        stable_hash: StableDefHash128(desc_hash),
    });
    fcu.cold_meta
        .set_decl_path(descend_decl, "app.descend".to_string());
    let descend_sig = fcu.pool.intern_term(
        tid,
        &TermKey::Function {
            params: &[
                ParamSpec {
                    ty: TermId::USIZE,
                    sort: Sort::ComptimeValue,
                },
                ParamSpec {
                    ty: TermId::USIZE,
                    sort: Sort::Runtime,
                },
            ],
            result: TermId::USIZE,
        },
    );
    publish_sig(descend_decl, descend_sig, DeclAttrBits::empty());

    // Caller `run(comptime cfg: Config, rem: usize) -> usize`:
    //   descend(next_width(cfg.width), rem)
    let run_sym = fcu.pool.intern_sym(tid, "run");
    let mut run_hash = [0u8; 16];
    run_hash.copy_from_slice(&flurry_hash::Sha256::digest(b"app.run")[..16]);
    let run_decl = fcu.decls.alloc_static_decl(DeclMeta {
        pkg: PackageId(0),
        kind: DeclKind::Function,
        boundary: ContractBoundary::Public,
        file: FileId(0),
        module: ModuleId(0),
        flags: DeclFlags::IS_PUBLIC,
        hir_item: 0,
        name: run_sym,
        parent: OptDeclId::NONE,
        stable_hash: StableDefHash128(run_hash),
    });
    fcu.cold_meta.set_decl_path(run_decl, "app.run".to_string());
    let run_sig = fcu.pool.intern_term(
        tid,
        &TermKey::Function {
            params: &[
                ParamSpec {
                    ty: cfg_ty,
                    sort: Sort::ComptimeValue,
                },
                ParamSpec {
                    ty: TermId::USIZE,
                    sort: Sort::Runtime,
                },
            ],
            result: TermId::USIZE,
        },
    );
    publish_sig(run_decl, run_sig, DeclAttrBits::empty());

    let mut b = BodyIrBuilder::new(
        AnalUnitId::ZERO,
        run_decl,
        FunctionPhase::Runtime,
        BodySafety::Safe,
        BodyBoundary::Public,
        span(0, 80),
    );
    let p_cfg = b.push_param(TypeRef::from_closed(cfg_ty), OptSymId::NONE, false);
    let p_rem = b.push_param(usize_tr, OptSymId::NONE, false);
    let cfg_e = b.emit_local(p_cfg, TypeRef::from_closed(cfg_ty), span(1, 4));
    let cfg_w = b.emit_field(cfg_e, OptDeclId::some(cfg_decl), 0, usize_tr, span(1, 10));
    let nw_fn_e = b.emit_function(
        next_width_decl,
        TypeRef::from_closed(nw_ct_ty),
        span(11, 21),
    );
    let next_w = b.emit_call_simple(nw_fn_e, &[cfg_w], usize_tr, span(11, 32));
    let rem_e = b.emit_local(p_rem, usize_tr, span(34, 37));
    let desc_fn_e = b.emit_function(
        descend_decl,
        TypeRef::from_closed(descend_sig),
        span(40, 47),
    );
    let call_desc = b.emit_call_simple(desc_fn_e, &[next_w, rem_e], usize_tr, span(40, 60));
    let mut run_body = b.finish(call_desc);
    run_body.locals[p_cfg.index()].flags |= LocalFlags::COMPTIME_REF;

    let val_64 = fcu.pool.intern_term(tid, &TermKey::ValIntI32(64));
    let val_32 = fcu.pool.intern_term(tid, &TermKey::ValIntI32(32));
    let cfg_val = fcu.pool.intern_term(
        tid,
        &TermKey::ValNominal {
            ty: cfg_ty,
            variant: None,
            fields: &[val_64],
        },
    );
    let type_args = fcu.pool.alloc_term_slice(tid, &[cfg_val]);
    let mono_key = MonoKey::new(run_decl, type_args, RuntimeEnvShapeId::EMPTY);
    let summary = FnVerificationSummary::zeroed();
    let mut pt = fcu.per_thread(tid);
    let unit = lower_mono_unit(&mut pt, mono_key, run_body.as_ref(), &summary)
        .expect("lowering call with pure comptime fn + bitwise op + struct field must succeed");

    assert_eq!(unit.callees.len(), 1);
    let discovered = unit.callees[0];
    assert_eq!(discovered.decl, descend_decl);
    let callee_args: Vec<TermId> = fcu
        .pool
        .extra_slice(discovered.type_args)
        .iter()
        .map(|&raw| TermId(raw))
        .collect();
    assert_eq!(
        callee_args,
        vec![val_32],
        "ComptimeVm must evaluate next_width(cfg.width) = bit_shr(64, 1) -> 32"
    );
}
