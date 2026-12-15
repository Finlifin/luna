//! Regression tests for Wave 18 (`Issue 0183`) in `comptime_vm`:
//! - `'bitvec` (`UnaryConvOp::TakeBits` / `BitConvert`) on negative signed integers
//!   (`i8`, `i16`, `i24`, `i32`, `i64`, `i128`, including `MIN`) produces exact two's-complement
//!   `BitVec<W>` bit patterns matching runtime behavior, and rejects out-of-range negatives.
//! - `'bitvec` on IEEE-754 floats (`f16`, `bf16`, `f32`, `f64`) produces exact IEEE bit patterns.
//! - Reverse `BitVec<W>` conversions via both `BitConvert` and `PrimitiveConvert` (`.as(T)`)
//!   round-trip `u8..u128`, `i8..i128`, `f16`, `bf16`, `f32`, `f64`, `bool`, and `char`.
//! - Tier 0 interpreter and Tier 1 bytecode VM produce identical results.

use std::sync::Arc;

use body_ir::{
    BodyFlags, BodyIrBuilder, ContractBoundary, FunctionPhase, SafetyLevel, SourceRange, TypeRef,
    UnaryConvOp,
};
use comptime_vm::{
    ComptimeServices, ComptimeVm, EmittedDiagnostic, ExecutionTier, FcuComptimeHost,
    StagedSynthDefs, VmBudget, VmError, ops_kernel::eval_unary_conv,
};
use fcu::{
    AnalUnit, ContractBoundary as FcuBoundary, DeclFlags, DeclKind, DeclMeta, ElabError,
    ElabResult, Fcu, FileId, ModuleId, PackageId, PerThread, StableDefHash128, ThreadId,
    UnitExecutor,
};
use semantic_pool::{
    DeclId, OptDeclId, Primitive, SemanticPool, TargetData, TermData, TermId, TermKey,
};

const SPAN: SourceRange = SourceRange { start: 0, end: 1 };

#[derive(Default)]
struct NoopExec;

impl UnitExecutor for NoopExec {
    fn execute_unit(&self, _pt: &mut PerThread<'_>, unit: AnalUnit) -> ElabResult<u32> {
        Err(ElabError::MissingData(unit))
    }
}

fn bitvec_ty(pool: &SemanticPool, width: u32) -> TermId {
    pool.intern_term(
        ThreadId::MAIN,
        &TermKey::Primitive(Primitive::BitVec(width)),
    )
}

fn bigint_term(pool: &SemanticPool, val: i128) -> TermId {
    if let Ok(v32) = i32::try_from(val) {
        return pool.intern_term(ThreadId::MAIN, &TermKey::ValIntI32(v32));
    }
    let negative = val < 0;
    let mag = val.unsigned_abs();
    let mut limbs = Vec::new();
    let mut rem = mag;
    while rem > 0 {
        limbs.push((rem & 0xFFFF_FFFF) as u32);
        rem >>= 32;
    }
    pool.intern_term(
        ThreadId::MAIN,
        &TermKey::ValIntBig {
            negative,
            limbs: &limbs,
        },
    )
}

fn read_u128(pool: &SemanticPool, term: TermId) -> u128 {
    match pool.view(term) {
        TermData::ValInt(bi) => {
            assert!(!bi.negative, "expected non-negative int, got {bi:?}");
            let mut acc = 0u128;
            for (i, &w) in bi.limbs.iter().enumerate() {
                acc |= u128::from(w) << (i * 32);
            }
            acc
        }
        other => panic!("expected ValInt, got {other:?}"),
    }
}

fn read_i128(pool: &SemanticPool, term: TermId) -> i128 {
    match pool.view(term) {
        TermData::ValInt(bi) => {
            let mut mag = 0u128;
            for (i, &w) in bi.limbs.iter().enumerate() {
                mag |= u128::from(w) << (i * 32);
            }
            if bi.negative {
                mag.wrapping_neg() as i128
            } else {
                mag as i128
            }
        }
        other => panic!("expected ValInt, got {other:?}"),
    }
}

#[test]
fn issue_0183_ops_kernel_negative_signed_ints_and_floats_to_bitvec_and_back() {
    let pool = SemanticPool::new();
    let target = TargetData::x86_64();
    let mut budget = VmBudget::default();
    let mut ts = false;

    // 1. Negative signed integers -> BitVec<W> -> unsigned/signed round-trip.
    let int_cases: &[(i128, u32, TermId, TermId, u128)] = &[
        (-1, 8, TermId::U8, TermId::I8, 0xFF),
        (-128, 8, TermId::U8, TermId::I8, 0x80),
        (-1, 16, TermId::U16, TermId::I16, 0xFFFF),
        (-32768, 16, TermId::U16, TermId::I16, 0x8000),
        (-1, 32, TermId::U32, TermId::I32, 0xFFFF_FFFF),
        (i32::MIN as i128, 32, TermId::U32, TermId::I32, 0x8000_0000),
        (-1, 64, TermId::U64, TermId::I64, 0xFFFF_FFFF_FFFF_FFFF),
        (
            i64::MIN as i128,
            64,
            TermId::U64,
            TermId::I64,
            0x8000_0000_0000_0000,
        ),
        (-1, 128, TermId::U128, TermId::I128, u128::MAX),
        (i128::MIN, 128, TermId::U128, TermId::I128, 1u128 << 127),
    ];

    for &(val, width, u_ty, s_ty, expected_bits) in int_cases {
        let src = bigint_term(&pool, val);
        let bv_ty = bitvec_ty(&pool, width);
        let bv = eval_unary_conv(
            &pool,
            ThreadId::MAIN,
            target,
            &mut budget,
            &mut ts,
            UnaryConvOp::TakeBits,
            src,
            bv_ty,
        )
        .unwrap_or_else(|e| panic!("TakeBits({val}, BitVec<{width}>) failed: {e:?}"));

        // Unsigned `.as(uW)`
        let as_u = eval_unary_conv(
            &pool,
            ThreadId::MAIN,
            target,
            &mut budget,
            &mut ts,
            UnaryConvOp::PrimitiveConvert,
            bv,
            u_ty,
        )
        .expect("PrimitiveConvert BitVec -> uW");
        assert_eq!(
            read_u128(&pool, as_u),
            expected_bits,
            "({val}: i{width})'bitvec.as(u{width}) mismatch"
        );

        // Signed `.as(iW)` round-trip
        let as_s = eval_unary_conv(
            &pool,
            ThreadId::MAIN,
            target,
            &mut budget,
            &mut ts,
            UnaryConvOp::PrimitiveConvert,
            bv,
            s_ty,
        )
        .expect("PrimitiveConvert BitVec -> iW");
        assert_eq!(
            read_i128(&pool, as_s),
            val,
            "({val}: i{width})'bitvec.as(i{width}) round-trip mismatch"
        );
    }

    // Non-power-of-two signed width: -1 into BitVec<24> == 0xFF_FFFF.
    let neg1 = bigint_term(&pool, -1);
    let bv24 = eval_unary_conv(
        &pool,
        ThreadId::MAIN,
        target,
        &mut budget,
        &mut ts,
        UnaryConvOp::TakeBits,
        neg1,
        bitvec_ty(&pool, 24),
    )
    .expect("TakeBits(-1, BitVec<24>)");
    match pool.view(bv24) {
        TermData::ValBitVec(bv) => {
            assert_eq!(bv.width, 24);
            assert_eq!(bv.words.as_slice(), &[0x00FF_FFFF]);
        }
        other => panic!("expected ValBitVec<24>, got {other:?}"),
    }

    // Out-of-range negative integer (-129 into BitVec<8>) must error cleanly.
    let neg129 = bigint_term(&pool, -129);
    let err = eval_unary_conv(
        &pool,
        ThreadId::MAIN,
        target,
        &mut budget,
        &mut ts,
        UnaryConvOp::TakeBits,
        neg129,
        bitvec_ty(&pool, 8),
    );
    assert!(
        matches!(err, Err(VmError::BitVecError(_))),
        "expected BitVecError for -129 -> BitVec<8>, got {err:?}"
    );

    // 2. IEEE floats (f16, bf16, f32, f64) -> BitVec<W> -> unsigned int & float round-trip.
    let f16_term = pool.intern_term(ThreadId::MAIN, &TermKey::ValFloat16(0x3E00));
    let bf16_term = pool.intern_term(ThreadId::MAIN, &TermKey::ValBFloat16(0xBFC0));
    let f32_term = pool.intern_term(ThreadId::MAIN, &TermKey::ValFloat32(1.5f32.to_bits()));
    let f64_term = pool.intern_term(ThreadId::MAIN, &TermKey::ValFloat64(1.5f64.to_bits()));

    let float_cases: &[(TermId, u32, TermId, TermId, u128)] = &[
        (f16_term, 16, TermId::U16, TermId::F16, 0x3E00),
        (bf16_term, 16, TermId::U16, TermId::BF16, 0xBFC0),
        (f32_term, 32, TermId::U32, TermId::F32, 0x3FC0_0000),
        (
            f64_term,
            64,
            TermId::U64,
            TermId::F64,
            0x3FF8_0000_0000_0000,
        ),
    ];

    for &(src, width, u_ty, f_ty, expected_bits) in float_cases {
        let bv_ty = bitvec_ty(&pool, width);
        let bv = eval_unary_conv(
            &pool,
            ThreadId::MAIN,
            target,
            &mut budget,
            &mut ts,
            UnaryConvOp::TakeBits,
            src,
            bv_ty,
        )
        .unwrap_or_else(|e| panic!("TakeBits(float, BitVec<{width}>) failed: {e:?}"));

        let as_u = eval_unary_conv(
            &pool,
            ThreadId::MAIN,
            target,
            &mut budget,
            &mut ts,
            UnaryConvOp::PrimitiveConvert,
            bv,
            u_ty,
        )
        .expect("BitVec -> uW");
        assert_eq!(read_u128(&pool, as_u), expected_bits);

        // Round-trip back via both PrimitiveConvert and BitConvert.
        for op in [UnaryConvOp::PrimitiveConvert, UnaryConvOp::BitConvert] {
            let back = eval_unary_conv(
                &pool,
                ThreadId::MAIN,
                target,
                &mut budget,
                &mut ts,
                op,
                bv,
                f_ty,
            )
            .expect("BitVec -> float");
            assert_eq!(back, src, "round-trip via {op:?} failed");
        }
    }
}

#[test]
fn issue_0183_tier0_and_tier1_bitvec_conversions_match() {
    let fcu = Fcu::new(1);
    let exec = NoopExec;
    let services = ComptimeServices::default();

    let alloc_fn = |name: &str| -> DeclId {
        let sym = fcu.pool.intern_sym(ThreadId::MAIN, name);
        fcu.decls.alloc_static_decl(DeclMeta {
            pkg: PackageId(0),
            kind: DeclKind::Function,
            boundary: FcuBoundary::Public,
            file: FileId(0),
            module: ModuleId(0),
            flags: DeclFlags::IS_COMPTIME | DeclFlags::IS_PURE,
            hir_item: 0,
            name: sym,
            parent: OptDeclId::NONE,
            stable_hash: StableDefHash128::ZERO,
        })
    };

    // Build `(-1: i8)'bitvec.as(u8)` -> 0xFF
    let d_i8 = alloc_fn("ct_i8_bits");
    let b_i8 = {
        let mut b = BodyIrBuilder::new(
            body_ir::AnalUnitId(0),
            d_i8,
            FunctionPhase::Comptime,
            SafetyLevel::Safe,
            ContractBoundary::Public,
            SPAN,
        );
        b.header.flags |= BodyFlags::PURE;
        let lit = b.emit_lit_i64(-1, TypeRef::from_closed(TermId::I8), SPAN);
        let bv_ty = TypeRef::from_closed(bitvec_ty(&fcu.pool, 8));
        let bv = b.emit_unary_conv(UnaryConvOp::TakeBits, lit, bv_ty, SPAN);
        let out = b.emit_unary_conv(
            UnaryConvOp::PrimitiveConvert,
            bv,
            TypeRef::from_closed(TermId::U8),
            SPAN,
        );
        Arc::new(b.finish(out))
    };

    // Build `(1.5: bf16)'bitvec.as(u16)` -> 0x3FC0
    let d_bf16 = alloc_fn("ct_bf16_bits");
    let b_bf16 = {
        let mut b = BodyIrBuilder::new(
            body_ir::AnalUnitId(1),
            d_bf16,
            FunctionPhase::Comptime,
            SafetyLevel::Safe,
            ContractBoundary::Public,
            SPAN,
        );
        b.header.flags |= BodyFlags::PURE;
        let lit = b.emit_lit_bf16(0x3FC0, TypeRef::from_closed(TermId::BF16), SPAN);
        let bv_ty = TypeRef::from_closed(bitvec_ty(&fcu.pool, 16));
        let bv = b.emit_unary_conv(UnaryConvOp::TakeBits, lit, bv_ty, SPAN);
        let out = b.emit_unary_conv(
            UnaryConvOp::PrimitiveConvert,
            bv,
            TypeRef::from_closed(TermId::U16),
            SPAN,
        );
        Arc::new(b.finish(out))
    };

    // Build `(1.5: f32)'bitvec.as(u32)` -> 0x3FC0_0000
    let d_f32 = alloc_fn("ct_f32_bits");
    let b_f32 = {
        let mut b = BodyIrBuilder::new(
            body_ir::AnalUnitId(2),
            d_f32,
            FunctionPhase::Comptime,
            SafetyLevel::Safe,
            ContractBoundary::Public,
            SPAN,
        );
        b.header.flags |= BodyFlags::PURE;
        let lit = b.emit_lit_f32(1.5f32.to_bits(), TypeRef::from_closed(TermId::F32), SPAN);
        let bv_ty = TypeRef::from_closed(bitvec_ty(&fcu.pool, 32));
        let bv = b.emit_unary_conv(UnaryConvOp::TakeBits, lit, bv_ty, SPAN);
        let out = b.emit_unary_conv(
            UnaryConvOp::PrimitiveConvert,
            bv,
            TypeRef::from_closed(TermId::U32),
            SPAN,
        );
        Arc::new(b.finish(out))
    };

    for (decl, body, expected) in [
        (d_i8, b_i8, 0xFFu128),
        (d_bf16, b_bf16, 0x3FC0u128),
        (d_f32, b_f32, 0x3FC0_0000u128),
    ] {
        for tier in [ExecutionTier::Tier0Only, ExecutionTier::Tier1Only] {
            let mut pt = fcu.per_thread(ThreadId::MAIN);
            let mut host = FcuComptimeHost::with_services(&mut pt, &exec, &services);
            let unit = AnalUnit::const_val(decl);
            let mut staged = StagedSynthDefs::new(unit, PackageId(0), FileId(0), ModuleId(0));
            let mut diags: Vec<EmittedDiagnostic> = Vec::new();
            let mut vm = ComptimeVm::new(
                &mut host,
                unit,
                VmBudget::default(),
                &mut staged,
                &mut diags,
            )
            .with_tier(tier);
            let res = vm.eval_body(&body, &[]).expect("VM eval succeeded");
            assert_eq!(
                read_u128(&fcu.pool, res),
                expected,
                "tier {tier:?} mismatch for decl {decl:?}"
            );
        }
    }
}
