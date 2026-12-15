use body_ir::UnaryConvOp;
use comptime_vm::{
    ComptimeArena, ComptimeVal as Val, VmBudget, ops_kernel::eval_unary_conv,
    val_ops::eval_unary_conv_val,
};
use semantic_pool::{Primitive, SemanticPool, TargetData, TermData, TermId, TermKey, ThreadId};

#[test]
fn primitive_casts_agree_for_arena_and_frozen_values() {
    let pool = SemanticPool::new();
    let mut arena = ComptimeArena::new(1 << 20);
    let tid = ThreadId::MAIN;
    let i24 = pool.intern_term(
        tid,
        &TermKey::Primitive(Primitive::SizedInt {
            signed: true,
            width: 24,
        }),
    );
    let mut budget = VmBudget::default();
    for (input, dst, expected) in [
        (Val::from_i8(-1), TermId::U64, u64::MAX as i128),
        (Val::from_u32(300), TermId::U8, 44),
        (Val::from_u8(255), TermId::I8, -1),
        (Val::from_u32(0xff_ffff), i24, -1),
        (arena.from_u128(u128::MAX).unwrap(), TermId::I128, -1),
        (Val::from_char('🦀'), TermId::U32, 0x1f980),
        (Val::term(TermId::VAL_TRUE), TermId::I32, 1),
        (Val::term(TermId::VAL_FALSE), TermId::I32, 0),
        (Val::from_f16_bits(0xbe00), TermId::I8, -1),
        (Val::from_bf16_bits(0x4020), TermId::U8, 2),
        (Val::from_f32_bits(42.9f32.to_bits()), TermId::I32, 42),
        (arena.from_f64(-42.9).unwrap(), TermId::I32, -42),
        (arena.from_f64(f64::NAN).unwrap(), TermId::I64, 0),
        (
            arena.from_f64(f64::INFINITY).unwrap(),
            TermId::U64,
            u64::MAX as i128,
        ),
        (
            arena.from_f64(f64::NEG_INFINITY).unwrap(),
            TermId::I128,
            i128::MIN,
        ),
        (arena.from_f64(-1.5).unwrap(), TermId::U32, 0),
        (arena.from_f64(9_000_000.0).unwrap(), i24, 0x7f_ffff),
    ] {
        let term = arena.freeze_val_to_term(&pool, tid, input, false).unwrap();
        let op = UnaryConvOp::PrimitiveConvert;
        let target = TargetData::x86_64();
        let mut sensitive = false;
        let frozen = eval_unary_conv(
            &pool,
            tid,
            target,
            &mut budget,
            &mut sensitive,
            op,
            term,
            dst,
        )
        .unwrap();
        let live = eval_unary_conv_val(
            &mut arena,
            &pool,
            tid,
            target,
            &mut budget,
            &mut sensitive,
            op,
            input,
            dst,
        )
        .unwrap();
        assert_eq!(
            arena.read_i128(&pool, Val::term(frozen)),
            Some(expected),
            "{input:?} to {dst:?}"
        );
        assert_eq!(
            arena.read_i128(&pool, live),
            Some(expected),
            "{input:?} to {dst:?}"
        );
        assert!(!sensitive);
    }
}

#[test]
fn target_width_and_checked_conversion_are_independent() {
    let pool = SemanticPool::new();
    let mut arena = ComptimeArena::new(1 << 20);
    let tid = ThreadId::MAIN;
    let mut budget = VmBudget::default();
    for bits in [32, 64, 128] {
        let mut sensitive = false;
        let target = TargetData::new(bits).unwrap();
        let value = eval_unary_conv_val(
            &mut arena,
            &pool,
            tid,
            target,
            &mut budget,
            &mut sensitive,
            UnaryConvOp::PrimitiveConvert,
            Val::from_i8(-1),
            TermId::USIZE,
        )
        .unwrap();
        assert!(sensitive);
        assert_eq!(
            arena.read_integer(&pool, value).unwrap().to_u128().unwrap(),
            u128::MAX >> (128 - bits)
        );
    }
    let operand = pool.intern_term(tid, &TermKey::ValIntI32(300));
    let target = TargetData::x86_64();
    let mut sensitive = false;
    assert!(
        eval_unary_conv(
            &pool,
            tid,
            target,
            &mut budget,
            &mut sensitive,
            UnaryConvOp::ComptimeIntegerConvert,
            operand,
            TermId::U8
        )
        .is_err()
    );
    let optional = pool.intern_term(tid, &TermKey::Optional(TermId::U8));
    let result = eval_unary_conv(
        &pool,
        tid,
        target,
        &mut budget,
        &mut sensitive,
        UnaryConvOp::TryIntegerConvert,
        operand,
        optional,
    )
    .unwrap();
    assert!(matches!(
        pool.view(result),
        TermData::ValOptional { value: None, .. }
    ));
}
