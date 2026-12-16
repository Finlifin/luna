//! Zero-`SemanticPool`-pollution semantic operations over 64-bit [`ComptimeVal`] +
//! evaluation-local reclaimable [`ComptimeArena`] (`03-body-ir-and-comptime.md` §三.2–§三.3).
//!
//! Invoked identically by BOTH Tier 0 (direct `&BodyIr`) and Tier 1 (`ComptimeBc`), and matched
//! bit-for-bit by the Tier-2 `x86_64` Baseline + Loop-OSR JIT!
//!
//! Hard invariant: ZERO calls to `SemanticPool::intern_term` or `SemanticPool::intern_sym`
//! inside any arithmetic, comparison, conversion, string, list, tuple, struct, enum, bitvec,
//! optional, or error-result operation!

use std::borrow::Cow;
use std::cmp::Ordering;

use smallvec::SmallVec;

use body_ir::{ErrorConversion, FloatOp, IntegerOp, UnaryConvOp};
use comptime_runtime::{
    Integer,
    bitvec::BitVec,
    decimal::DecimalValue,
    float16::{Float16Format, Float16Op},
    ieee::IeeeFormat,
    machine::MachineInteger,
};
use semantic_pool::{
    DeclId, OptDeclId, Primitive, SemanticPool, SymId, TargetData, TermData, TermId,
};

use crate::arena::{ArenaObj, ComptimeArena};
use crate::error::{VmBudget, VmError, VmResult};
use crate::value::{ArenaObjKind, ComptimeVal, NarrowKind};

/// Common integer domains fit in Format-R's sub field. Other machine widths
/// use the source expression's type and are evaluated by the checked VM path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IntDomain {
    BigInt,
    I8,
    I16,
    I32,
    I64,
    I128,
    Isize,
    U8,
    U16,
    U32,
    U64,
    U128,
    Usize,
    Sized { signed: bool, width: u8 },
}

impl IntDomain {
    const INLINE: [Self; 13] = [
        Self::BigInt,
        Self::I8,
        Self::I16,
        Self::I32,
        Self::I64,
        Self::I128,
        Self::Isize,
        Self::U8,
        Self::U16,
        Self::U32,
        Self::U64,
        Self::U128,
        Self::Usize,
    ];

    pub fn bytecode_sub(self) -> u8 {
        Self::INLINE
            .iter()
            .position(|d| *d == self)
            .unwrap_or(Self::INLINE.len()) as u8
    }

    #[inline]
    pub fn inline_domain(raw: u8) -> Option<Self> {
        Self::INLINE.get(raw as usize).copied()
    }

    #[inline]
    pub fn from_type_term(pool: &SemanticPool, ty: TermId) -> Self {
        match pool.view(ty) {
            TermData::Primitive(Primitive::SizedInt { signed, width }) => {
                Self::Sized { signed, width }
            }
            TermData::Primitive(Primitive::I8) => Self::I8,
            TermData::Primitive(Primitive::I16) => Self::I16,
            TermData::Primitive(Primitive::I32) => Self::I32,
            TermData::Primitive(Primitive::I64) => Self::I64,
            TermData::Primitive(Primitive::I128) => Self::I128,
            TermData::Primitive(Primitive::Isize) => Self::Isize,
            TermData::Primitive(Primitive::U8) => Self::U8,
            TermData::Primitive(Primitive::U16) => Self::U16,
            TermData::Primitive(Primitive::U32) => Self::U32,
            TermData::Primitive(Primitive::U64) => Self::U64,
            TermData::Primitive(Primitive::U128) => Self::U128,
            TermData::Primitive(Primitive::Usize) => Self::Usize,
            _ => Self::BigInt,
        }
    }

    #[inline]
    pub fn layout(
        self,
        target: TargetData,
        target_sensitive: &mut bool,
    ) -> Option<(bool, u32, bool)> {
        match self {
            Self::BigInt => None,
            Self::Sized { signed, width } => Some((signed, width.into(), false)),
            Self::I8 => Some((true, 8, false)),
            Self::I16 => Some((true, 16, false)),
            Self::I32 => Some((true, 32, false)),
            Self::I64 => Some((true, 64, false)),
            Self::I128 => Some((true, 128, false)),
            Self::Isize => {
                *target_sensitive = true;
                Some((true, target.pointer_bits(), true))
            }
            Self::U8 => Some((false, 8, false)),
            Self::U16 => Some((false, 16, false)),
            Self::U32 => Some((false, 32, false)),
            Self::U64 => Some((false, 64, false)),
            Self::U128 => Some((false, 128, false)),
            Self::Usize => {
                *target_sensitive = true;
                Some((false, target.pointer_bits(), true))
            }
        }
    }
}

/// Float domain encoded into Format-R `sub[6:0]` for float arithmetic instructions.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FloatDomain {
    Auto = 0,
    F64 = 1,
    F32 = 2,
    F16 = 3,
    Bf16 = 4,
    Decimal = 5,
}

impl FloatDomain {
    #[inline(always)]
    pub const fn from_u8(raw: u8) -> Self {
        match raw {
            1 => Self::F64,
            2 => Self::F32,
            3 => Self::F16,
            4 => Self::Bf16,
            5 => Self::Decimal,
            _ => Self::Auto,
        }
    }

    #[inline]
    pub fn from_type_term(pool: &SemanticPool, ty: TermId) -> Self {
        match pool.view(ty) {
            TermData::Primitive(Primitive::F64) => Self::F64,
            TermData::Primitive(Primitive::F32) => Self::F32,
            TermData::Primitive(Primitive::F16) => Self::F16,
            TermData::Primitive(Primitive::Bf16) => Self::Bf16,
            TermData::Primitive(Primitive::Float) => Self::Decimal,
            _ => Self::Auto,
        }
    }
}

// ============================================================================
// Integer Arithmetic & Comparisons (Zero SemanticPool Pollution!)
// ============================================================================

#[inline]
pub fn eval_int_neg_val(
    arena: &mut ComptimeArena,
    pool: &SemanticPool,
    target: TargetData,
    budget: &mut VmBudget,
    target_sensitive: &mut bool,
    operand: ComptimeVal,
    domain: IntDomain,
) -> VmResult<ComptimeVal> {
    if let Some((signed, width, is_ptr)) = domain.layout(target, target_sensitive) {
        budget.charge(1)?;
        if let Some(v) = arena.read_i128(pool, operand) {
            let neg = v.checked_neg().ok_or(VmError::IntegerOverflow)?;
            if signed {
                let m = MachineInteger::from_signed(neg, width as u16)?;
                let s = m.signed_value().ok_or(VmError::IntegerOverflow)?;
                return arena.from_machine_int(true, width, is_ptr, s, 0);
            } else {
                let u = u128::try_from(neg).map_err(|_| VmError::IntegerOverflow)?;
                let m = MachineInteger::from_unsigned(u, width as u16)?;
                return arena.from_machine_int(false, width, is_ptr, 0, m.bits());
            }
        }
        let int = arena.read_integer(pool, operand)?;
        let negated = budget.with_runtime_budget(|b| int.negate(b))?;
        if signed {
            let v = negated.to_i128().map_err(|_| VmError::IntegerOverflow)?;
            let m = MachineInteger::from_signed(v, width as u16)?;
            let s = m.signed_value().ok_or(VmError::IntegerOverflow)?;
            return arena.from_machine_int(true, width, is_ptr, s, 0);
        } else {
            let v = negated.to_u128().map_err(|_| VmError::IntegerOverflow)?;
            let m = MachineInteger::from_unsigned(v, width as u16)?;
            return arena.from_machine_int(false, width, is_ptr, 0, m.bits());
        }
    }

    let int = arena.read_integer(pool, operand)?;
    let negated = budget.with_runtime_budget(|b| int.negate(b))?;
    arena.alloc_bigint(&negated)
}

#[allow(clippy::too_many_arguments)]
pub fn eval_int_binary_val(
    arena: &mut ComptimeArena,
    pool: &SemanticPool,
    target: TargetData,
    budget: &mut VmBudget,
    target_sensitive: &mut bool,
    op: IntegerOp,
    left: ComptimeVal,
    right: ComptimeVal,
    domain: IntDomain,
) -> VmResult<ComptimeVal> {
    if op.is_comparison() {
        budget.charge(1)?;
        if let (Some(l), Some(r)) = (arena.read_i128(pool, left), arena.read_i128(pool, right)) {
            let res = match op {
                IntegerOp::Equal => l == r,
                IntegerOp::NotEqual => l != r,
                IntegerOp::Less => l < r,
                IntegerOp::LessEqual => l <= r,
                IntegerOp::Greater => l > r,
                IntegerOp::GreaterEqual => l >= r,
                _ => unreachable!(),
            };
            return Ok(ComptimeVal::bool(res));
        }
        if matches!(op, IntegerOp::Equal | IntegerOp::NotEqual) {
            let l_is_int = is_integer_val(arena, pool, left);
            let r_is_int = is_integer_val(arena, pool, right);
            if !l_is_int || !r_is_int {
                let eq = eval_scalar_eq_val(arena, pool, budget, left, right)?;
                let is_eq = eq == ComptimeVal::TRUE;
                return Ok(ComptimeVal::bool(if op == IntegerOp::Equal {
                    is_eq
                } else {
                    !is_eq
                }));
            }
        } else if matches!(
            op,
            IntegerOp::Less | IntegerOp::LessEqual | IntegerOp::Greater | IntegerOp::GreaterEqual
        ) {
            let l_is_int = is_integer_val(arena, pool, left);
            let r_is_int = is_integer_val(arena, pool, right);
            if !l_is_int || !r_is_int {
                return eval_scalar_cmp_val(arena, pool, budget, op, left, right);
            }
        }
        let l = arena.read_integer(pool, left)?;
        let r = arena.read_integer(pool, right)?;
        let ord = l.cmp(&r);
        let res = match op {
            IntegerOp::Equal => ord == Ordering::Equal,
            IntegerOp::NotEqual => ord != Ordering::Equal,
            IntegerOp::Less => ord == Ordering::Less,
            IntegerOp::LessEqual => ord != Ordering::Greater,
            IntegerOp::Greater => ord == Ordering::Greater,
            IntegerOp::GreaterEqual => ord != Ordering::Less,
            _ => unreachable!(),
        };
        return Ok(ComptimeVal::bool(res));
    }

    if let Some((signed, width, is_ptr)) = domain.layout(target, target_sensitive) {
        if op.is_wrapping() {
            budget.charge(1)?;
            let lm = to_machine_int_val(arena, pool, left, signed, width)?;
            let rm = to_machine_int_val(arena, pool, right, signed, width)?;
            let mask: u128 = if width >= 128 {
                u128::MAX
            } else {
                (1u128 << width) - 1
            };
            let lb = lm.bits() & mask;
            let rb = rm.bits() & mask;
            if signed {
                let min_s: i128 = if width >= 128 {
                    i128::MIN
                } else {
                    -(1i128 << (width - 1))
                };
                let ls = lm.signed_value().unwrap_or(lb as i128);
                let rs = rm.signed_value().unwrap_or(rb as i128);
                let res_s: i128 = match op {
                    IntegerOp::WrappingAdd
                    | IntegerOp::WrappingSubtract
                    | IntegerOp::WrappingMultiply => {
                        let raw = match op {
                            IntegerOp::WrappingAdd => lb.wrapping_add(rb),
                            IntegerOp::WrappingSubtract => lb.wrapping_sub(rb),
                            _ => lb.wrapping_mul(rb),
                        } & mask;
                        let sign_bit = 1u128 << (width - 1);
                        if (raw & sign_bit) != 0 {
                            (raw | (!mask)) as i128
                        } else {
                            raw as i128
                        }
                    }
                    IntegerOp::WrappingDivideTrunc => {
                        if rs == 0 {
                            return Err(VmError::DivisionByZero);
                        }
                        if ls == min_s && rs == -1 {
                            min_s
                        } else {
                            ls / rs
                        }
                    }
                    _ => unreachable!(),
                };
                return arena.from_machine_int(true, width, is_ptr, res_s, 0);
            } else {
                let res_u: u128 = match op {
                    IntegerOp::WrappingAdd => lb.wrapping_add(rb) & mask,
                    IntegerOp::WrappingSubtract => lb.wrapping_sub(rb) & mask,
                    IntegerOp::WrappingMultiply => lb.wrapping_mul(rb) & mask,
                    IntegerOp::WrappingDivideTrunc => {
                        if rb == 0 {
                            return Err(VmError::DivisionByZero);
                        }
                        lb / rb
                    }
                    _ => unreachable!(),
                };
                return arena.from_machine_int(false, width, is_ptr, 0, res_u);
            }
        }
        // Signed division and remainder must both validate the quotient at
        // the source width. Widened checked_rem alone accepts MIN % -1.
        let signed_div_rem =
            signed && matches!(op, IntegerOp::DivideTrunc | IntegerOp::RemainderTrunc);
        if width <= 64 && !signed_div_rem {
            if let (Some(li), Some(ri)) =
                (arena.read_i128(pool, left), arena.read_i128(pool, right))
            {
                budget.charge(1)?;
                if signed {
                    let min = -(1i128 << (width - 1));
                    let max = (1i128 << (width - 1)) - 1;
                    if li < min || li > max || ri < min || ri > max {
                        return Err(VmError::IntegerOverflow);
                    }
                    let res = match op {
                        IntegerOp::Add => li.checked_add(ri).ok_or(VmError::IntegerOverflow)?,
                        IntegerOp::Subtract => {
                            li.checked_sub(ri).ok_or(VmError::IntegerOverflow)?
                        }
                        IntegerOp::Multiply => {
                            li.checked_mul(ri).ok_or(VmError::IntegerOverflow)?
                        }
                        _ => unreachable!(),
                    };
                    if res < min || res > max {
                        return Err(VmError::IntegerOverflow);
                    }
                    return arena.from_machine_int(true, width, is_ptr, res, 0);
                } else {
                    let max = if width == 64 {
                        u64::MAX as u128
                    } else {
                        (1u128 << width) - 1
                    };
                    if li < 0 || ri < 0 {
                        return Err(VmError::IntegerOverflow);
                    }
                    let lu = li as u128;
                    let ru = ri as u128;
                    if lu > max || ru > max {
                        return Err(VmError::IntegerOverflow);
                    }
                    let res = match op {
                        IntegerOp::Add => lu.checked_add(ru).ok_or(VmError::IntegerOverflow)?,
                        IntegerOp::Subtract => {
                            lu.checked_sub(ru).ok_or(VmError::IntegerOverflow)?
                        }
                        IntegerOp::Multiply => {
                            lu.checked_mul(ru).ok_or(VmError::IntegerOverflow)?
                        }
                        IntegerOp::DivideTrunc => {
                            if ru == 0 {
                                return Err(VmError::DivisionByZero);
                            }
                            lu / ru
                        }
                        IntegerOp::RemainderTrunc => {
                            if ru == 0 {
                                return Err(VmError::DivisionByZero);
                            }
                            lu % ru
                        }
                        _ => unreachable!(),
                    };
                    if res > max {
                        return Err(VmError::IntegerOverflow);
                    }
                    return arena.from_machine_int(false, width, is_ptr, 0, res);
                }
            }
        }

        // Shared checked machine arithmetic for all operand representations.
        let lm = to_machine_int_val(arena, pool, left, signed, width)?;
        let rm = to_machine_int_val(arena, pool, right, signed, width)?;
        let res = budget.with_runtime_budget(|b| match op {
            IntegerOp::Add => lm.add(rm, b),
            IntegerOp::Subtract => lm.subtract(rm, b),
            IntegerOp::Multiply => lm.multiply(rm, b),
            IntegerOp::DivideTrunc => lm.div_rem_trunc(rm, b).map(|(q, _)| q),
            IntegerOp::RemainderTrunc => lm.div_rem_trunc(rm, b).map(|(_, r)| r),
            _ => unreachable!(),
        })?;
        return if let Some(s) = res.signed_value() {
            arena.from_machine_int(true, width, is_ptr, s, 0)
        } else {
            arena.from_machine_int(false, width, is_ptr, 0, res.bits())
        };
    }

    if op.is_wrapping() {
        return Err(VmError::InvalidOperation(
            "wrapping arithmetic requires a fixed-width integer type".into(),
        ));
    }

    // Exact arbitrary-precision `Integer` — result goes into `ComptimeArena::BigInt`
    // (recycled limb pool, ZERO `SemanticPool` writes!)
    let l = arena.read_integer(pool, left)?;
    let r = arena.read_integer(pool, right)?;
    let res = budget.with_runtime_budget(|b| match op {
        IntegerOp::Add => l.add(&r, b),
        IntegerOp::Subtract => l.subtract(&r, b),
        IntegerOp::Multiply => l.multiply(&r, b),
        IntegerOp::DivideTrunc => l.div_rem_trunc(&r, b).map(|(q, _)| q),
        IntegerOp::RemainderTrunc => l.div_rem_trunc(&r, b).map(|(_, rem)| rem),
        _ => unreachable!(),
    })?;
    arena.alloc_bigint(&res)
}

#[inline]
pub fn is_integer_val(_arena: &ComptimeArena, pool: &SemanticPool, val: ComptimeVal) -> bool {
    if val.as_inline_i128().is_some() {
        return true;
    }
    if let Some((kind, _)) = val.as_arena_handle() {
        return matches!(
            kind,
            ArenaObjKind::BoxedI64
                | ArenaObjKind::BoxedU64
                | ArenaObjKind::BoxedIsize
                | ArenaObjKind::BoxedUsize
                | ArenaObjKind::BoxedI128
                | ArenaObjKind::BoxedU128
                | ArenaObjKind::BigInt
        );
    }
    if let Some(t) = val.as_term() {
        return matches!(pool.view(t), TermData::ValInt(_));
    }
    false
}

fn to_machine_int_val(
    arena: &ComptimeArena,
    pool: &SemanticPool,
    val: ComptimeVal,
    signed: bool,
    width: u32,
) -> VmResult<MachineInteger> {
    if signed && let Some(value) = arena.read_i128(pool, val) {
        return Ok(MachineInteger::from_signed(value, width as u16)?);
    }
    let int = arena.read_integer(pool, val)?;
    if signed {
        let v = int.to_signed(width)?;
        Ok(MachineInteger::from_signed(v, width as u16)?)
    } else {
        let v = int.to_unsigned(width)?;
        Ok(MachineInteger::from_unsigned(v, width as u16)?)
    }
}

// ============================================================================
// Float & Exact Decimal Arithmetic (Zero SemanticPool Pollution!)
// ============================================================================

enum DecodedFloat {
    F64(u64),
    F32(u32),
    F16(u16),
    Bf16(u16),
    Decimal(DecimalValue),
}

fn decode_float_val(
    arena: &ComptimeArena,
    pool: &SemanticPool,
    budget: &mut VmBudget,
    val: ComptimeVal,
) -> VmResult<DecodedFloat> {
    if let Some((fmt, bits)) = read_machine_float(arena, pool, val) {
        return Ok(match fmt {
            IeeeFormat::F64 => DecodedFloat::F64(bits),
            IeeeFormat::F32 => DecodedFloat::F32(bits as u32),
            IeeeFormat::F16 => DecodedFloat::F16(bits as u16),
            IeeeFormat::Bf16 => DecodedFloat::Bf16(bits as u16),
        });
    }
    if let Some(ArenaObj::DecimalFloat(d)) = arena.get(val) {
        return Ok(DecodedFloat::Decimal(d.clone()));
    }
    if let Some(t) = val.as_term() {
        return match pool.view(t) {
            TermData::ValDecimal(d) => {
                let digits = pool.sym_str(d.digits);
                let exp = Integer::from_sign_and_limbs(d.exp_negative, d.exp_limbs.to_vec());
                let exp_str = budget.with_runtime_budget(|b| exp.to_decimal_literal(b))?;
                let mut spelling = String::new();
                if d.negative {
                    spelling.push('-');
                }
                spelling.push_str(digits);
                spelling.push_str(".0e");
                spelling.push_str(&exp_str);
                let dec =
                    budget.with_runtime_budget(|b| DecimalValue::parse_literal(&spelling, b))?;
                Ok(DecodedFloat::Decimal(dec))
            }
            other => Err(VmError::TypeMismatch {
                expected: "floating-point value",
                detail: format!("got {other:?}"),
            }),
        };
    }
    Err(VmError::TypeMismatch {
        expected: "floating-point value",
        detail: format!("got {val}"),
    })
}

/// Preserve the actual scalar format, including in generic functions whose
/// declared return type is bool and whose operand type is still a binder.
pub(crate) fn machine_float_bits(
    arena: &ComptimeArena,
    pool: &SemanticPool,
    val: ComptimeVal,
) -> VmResult<(IeeeFormat, u64)> {
    read_machine_float(arena, pool, val).ok_or_else(|| VmError::TypeMismatch {
        expected: "machine float",
        detail: format!("got {val}"),
    })
}

fn read_machine_float(
    arena: &ComptimeArena,
    pool: &SemanticPool,
    val: ComptimeVal,
) -> Option<(IeeeFormat, u64)> {
    if let Some(term) = val.as_term() {
        return crate::ops_kernel::term_float_bits(pool, term);
    }
    if let Some((kind, bits)) = val.as_narrow() {
        let fmt = match kind {
            NarrowKind::F16 => IeeeFormat::F16,
            NarrowKind::Bf16 => IeeeFormat::Bf16,
            NarrowKind::F32 => IeeeFormat::F32,
            _ => return None,
        };
        return Some((fmt, bits.into()));
    }
    arena
        .read_f64_bits(pool, val)
        .map(|bits| (IeeeFormat::F64, bits))
}

pub(crate) fn machine_float_value(
    arena: &mut ComptimeArena,
    format: IeeeFormat,
    bits: u64,
) -> VmResult<ComptimeVal> {
    match format {
        IeeeFormat::F64 => arena.from_f64_bits(bits),
        IeeeFormat::F32 => Ok(ComptimeVal::from_f32_bits(bits as u32)),
        IeeeFormat::F16 => Ok(ComptimeVal::from_f16_bits(bits as u16)),
        IeeeFormat::Bf16 => Ok(ComptimeVal::from_bf16_bits(bits as u16)),
    }
}

pub fn eval_float_neg_val(
    arena: &mut ComptimeArena,
    pool: &SemanticPool,
    budget: &mut VmBudget,
    operand: ComptimeVal,
) -> VmResult<ComptimeVal> {
    budget.charge(1)?;
    match decode_float_val(arena, pool, budget, operand)? {
        DecodedFloat::F64(bits) => arena.from_f64_bits(bits ^ (1u64 << 63)),
        DecodedFloat::F32(bits) => Ok(ComptimeVal::from_f32_bits(bits ^ (1u32 << 31))),
        DecodedFloat::F16(bits) => Ok(ComptimeVal::from_f16_bits(bits ^ (1u16 << 15))),
        DecodedFloat::Bf16(bits) => Ok(ComptimeVal::from_bf16_bits(bits ^ (1u16 << 15))),
        DecodedFloat::Decimal(d) => {
            let neg = budget.with_runtime_budget(|b| d.negate(b))?;
            arena.alloc_decimal(neg)
        }
    }
}

pub fn eval_float_binary_val(
    arena: &mut ComptimeArena,
    pool: &SemanticPool,
    budget: &mut VmBudget,
    op: FloatOp,
    left: ComptimeVal,
    right: ComptimeVal,
) -> VmResult<ComptimeVal> {
    budget.charge(1)?;
    // Ultra-fast f64 inline path (matches Tier-2 JIT SSE2 path!)
    if let (Some(lb), Some(rb)) = (
        arena.read_f64_bits(pool, left),
        arena.read_f64_bits(pool, right),
    ) {
        let a = f64::from_bits(lb);
        let b = f64::from_bits(rb);
        let r = match op {
            FloatOp::Add => a + b,
            FloatOp::Subtract => a - b,
            FloatOp::Multiply => a * b,
            FloatOp::Divide => a / b,
            FloatOp::Remainder => a % b,
        };
        return arena.from_f64(r);
    }

    match (
        decode_float_val(arena, pool, budget, left)?,
        decode_float_val(arena, pool, budget, right)?,
    ) {
        (DecodedFloat::F32(lb), DecodedFloat::F32(rb)) => {
            let a = f32::from_bits(lb);
            let b = f32::from_bits(rb);
            let r = match op {
                FloatOp::Add => a + b,
                FloatOp::Subtract => a - b,
                FloatOp::Multiply => a * b,
                FloatOp::Divide => a / b,
                FloatOp::Remainder => a % b,
            };
            Ok(ComptimeVal::from_f32_bits(r.to_bits()))
        }
        (DecodedFloat::F16(lb), DecodedFloat::F16(rb)) => {
            let f16_op = match op {
                FloatOp::Add => Float16Op::Add,
                FloatOp::Subtract => Float16Op::Subtract,
                FloatOp::Multiply => Float16Op::Multiply,
                FloatOp::Divide => Float16Op::Divide,
                FloatOp::Remainder => Float16Op::Remainder,
            };
            let bits = budget
                .with_runtime_budget(|b| Float16Format::Binary16.arithmetic(f16_op, lb, rb, b))?;
            Ok(ComptimeVal::from_f16_bits(bits))
        }
        (DecodedFloat::Bf16(lb), DecodedFloat::Bf16(rb)) => {
            let f16_op = match op {
                FloatOp::Add => Float16Op::Add,
                FloatOp::Subtract => Float16Op::Subtract,
                FloatOp::Multiply => Float16Op::Multiply,
                FloatOp::Divide => Float16Op::Divide,
                FloatOp::Remainder => Float16Op::Remainder,
            };
            let bits = budget
                .with_runtime_budget(|b| Float16Format::BFloat16.arithmetic(f16_op, lb, rb, b))?;
            Ok(ComptimeVal::from_bf16_bits(bits))
        }
        (DecodedFloat::Decimal(l), DecodedFloat::Decimal(r)) => {
            let res = budget.with_runtime_budget(|b| match op {
                FloatOp::Add => l.add(&r, b),
                FloatOp::Subtract => l.subtract(&r, b),
                FloatOp::Multiply => l.multiply(&r, b),
                FloatOp::Divide | FloatOp::Remainder => Err(comptime_runtime::Error::OutOfRange),
            })?;
            arena.alloc_decimal(res)
        }
        _ => Err(VmError::TypeMismatch {
            expected: "matching floating-point operands",
            detail: format!("left={left}, right={right}"),
        }),
    }
}

// ============================================================================
// Scalar Comparisons, Equality & BitVec Operations (Zero SemanticPool Pollution!)
// ============================================================================

pub fn eval_scalar_cmp_val(
    arena: &ComptimeArena,
    pool: &SemanticPool,
    budget: &mut VmBudget,
    op: IntegerOp,
    left: ComptimeVal,
    right: ComptimeVal,
) -> VmResult<ComptimeVal> {
    budget.charge(1)?;
    if let (Some(l), Some(r)) = (arena.read_i128(pool, left), arena.read_i128(pool, right)) {
        return Ok(ComptimeVal::bool(cmp_ord(op, l.cmp(&r))));
    }
    if let (Some(lb), Some(rb)) = (
        arena.read_f64_bits(pool, left),
        arena.read_f64_bits(pool, right),
    ) {
        let ord = f64::from_bits(lb).partial_cmp(&f64::from_bits(rb));
        return Ok(ComptimeVal::bool(cmp_partial_ord(op, ord)));
    }
    if let (Some(a), Some(b)) = (arena.read_bool(pool, left), arena.read_bool(pool, right)) {
        return Ok(ComptimeVal::bool(cmp_ord(op, a.cmp(&b))));
    }
    if let (Some(a), Some(b)) = (read_char_val(pool, left), read_char_val(pool, right)) {
        return Ok(ComptimeVal::bool(cmp_ord(op, a.cmp(&b))));
    }
    if let (Some(a), Some(b)) = (arena.read_str(pool, left), arena.read_str(pool, right)) {
        return Ok(ComptimeVal::bool(cmp_ord(op, a.cmp(b))));
    }
    if is_integer_val(arena, pool, left) && is_integer_val(arena, pool, right) {
        let l = arena.read_integer(pool, left)?;
        let r = arena.read_integer(pool, right)?;
        return Ok(ComptimeVal::bool(cmp_ord(op, l.cmp(&r))));
    }
    if let (Ok(lf), Ok(rf)) = (
        decode_float_val(arena, pool, budget, left),
        decode_float_val(arena, pool, budget, right),
    ) {
        let ord = match (lf, rf) {
            (DecodedFloat::F32(a), DecodedFloat::F32(b)) => {
                f32::from_bits(a).partial_cmp(&f32::from_bits(b))
            }
            (DecodedFloat::F16(a), DecodedFloat::F16(b)) => Float16Format::Binary16.compare(a, b),
            (DecodedFloat::Bf16(a), DecodedFloat::Bf16(b)) => Float16Format::BFloat16.compare(a, b),
            (DecodedFloat::Decimal(a), DecodedFloat::Decimal(b)) => {
                Some(budget.with_runtime_budget(|bud| a.compare(&b, bud))?)
            }
            _ => None,
        };
        return Ok(ComptimeVal::bool(cmp_partial_ord(op, ord)));
    }
    Err(VmError::TypeMismatch {
        expected: "ordered scalar operands",
        detail: format!("left={left}, right={right}"),
    })
}

pub fn eval_scalar_eq_val(
    arena: &ComptimeArena,
    pool: &SemanticPool,
    budget: &mut VmBudget,
    left: ComptimeVal,
    right: ComptimeVal,
) -> VmResult<ComptimeVal> {
    // Equal handles can still contain NaN. Keep one cursor per nesting
    // level so short-circuiting a list doesn't queue every remaining pair.
    let mut pending = SmallVec::<[(Fields<'_>, Fields<'_>, usize); 2]>::new();
    let (mut l, mut r) = (left, right);
    loop {
        budget.charge(1)?;
        match (
            aggregate_parts(arena, pool, l),
            aggregate_parts(arena, pool, r),
        ) {
            (Some((lk, ls)), Some((rk, rs))) if lk == rk && ls.len() == rs.len() => {
                if !ls.is_empty() {
                    (l, r) = (ls[0], rs[0]);
                    if ls.len() > 1 {
                        pending.push((ls, rs, 1));
                    }
                    continue;
                }
            }
            (None, None) => {
                if scalar_leaf_eq(arena, pool, budget, l, r)? != ComptimeVal::TRUE {
                    return Ok(ComptimeVal::FALSE);
                }
            }
            _ => return Ok(ComptimeVal::FALSE),
        }
        let Some((ls, rs, i)) = pending.pop() else {
            return Ok(ComptimeVal::TRUE);
        };
        (l, r) = (ls[i], rs[i]);
        if i + 1 < ls.len() {
            pending.push((ls, rs, i + 1));
        }
    }
}

#[derive(PartialEq)]
enum AggregateKind {
    Optional,
    Tuple,
    List(TermId),
    Nominal(TermId, Option<u32>),
    Error(TermId, Option<TermId>),
    Record(SmallVec<[Option<SymId>; 4]>),
}

type Fields<'a> = Cow<'a, [ComptimeVal]>;

// Object freezing spells positional keys as `_0`, `_1`, ... . Compare
// those keys without interning symbols in the evaluation path.
fn record_key(pool: &SemanticPool, index: usize, name: SymId) -> Option<SymId> {
    let text = pool.sym_str(name);
    if text.starts_with('_') && text == format!("_{index}") {
        None
    } else {
        Some(name)
    }
}

fn aggregate_parts<'a>(
    arena: &'a ComptimeArena,
    pool: &SemanticPool,
    val: ComptimeVal,
) -> Option<(AggregateKind, Fields<'a>)> {
    use AggregateKind::*;
    if val.is_null() {
        return Some((Optional, Cow::Borrowed(&[])));
    }
    if let Some(t) = val.as_term() {
        let terms = |values: SmallVec<[TermId; 4]>| {
            Cow::Owned(values.into_iter().map(ComptimeVal::term).collect())
        };
        return Some(match pool.view(t) {
            TermData::ValTuple(items) => (Tuple, terms(items)),
            TermData::ValListConcat { ty, parts } => (List(ty), terms(parts)),
            TermData::ValNominal {
                ty,
                variant,
                fields,
            } => (Nominal(ty, variant), terms(fields)),
            TermData::ValOptional { value, .. } => (
                Optional,
                Cow::Owned(value.into_iter().map(ComptimeVal::term).collect()),
            ),
            TermData::ValError { ty, label, value } => {
                (Error(ty, label), Cow::Owned(vec![ComptimeVal::term(value)]))
            }
            TermData::ValRecord(items) => {
                let (names, fields) = items
                    .into_iter()
                    .enumerate()
                    .map(|(i, (name, v))| (record_key(pool, i, name), ComptimeVal::term(v)))
                    .unzip();
                (Record(names), Cow::Owned(fields))
            }
            _ => return None,
        });
    }
    Some(match arena.get(val)? {
        ArenaObj::Tuple { elems } => (Tuple, Cow::Borrowed(elems)),
        ArenaObj::List { ty, elems } => (List(*ty), Cow::Borrowed(elems)),
        ArenaObj::Struct { ty, fields, .. } => (Nominal(*ty, None), Cow::Borrowed(fields)),
        ArenaObj::Enum {
            ty,
            variant,
            fields,
            ..
        } => (Nominal(*ty, Some(*variant)), Cow::Borrowed(fields)),
        ArenaObj::Optional { inner, .. } => (Optional, Cow::Borrowed(inner.as_slice())),
        ArenaObj::ErrorResult { ty, label, payload } => (
            Error(*ty, *label),
            Cow::Borrowed(std::slice::from_ref(payload)),
        ),
        ArenaObj::AnonRecord { names, fields } => (
            Record(
                names
                    .iter()
                    .enumerate()
                    .map(|(i, &name)| record_key(pool, i, name))
                    .collect(),
            ),
            Cow::Borrowed(fields),
        ),
        ArenaObj::Object { names, fields } => (
            Record(
                (0..fields.len())
                    .map(|i| {
                        names
                            .get(i)
                            .copied()
                            .flatten()
                            .and_then(|name| record_key(pool, i, name))
                    })
                    .collect(),
            ),
            Cow::Borrowed(fields),
        ),
        _ => return None,
    })
}

fn scalar_leaf_eq(
    arena: &ComptimeArena,
    pool: &SemanticPool,
    budget: &mut VmBudget,
    left: ComptimeVal,
    right: ComptimeVal,
) -> VmResult<ComptimeVal> {
    if let (Some(lb), Some(rb)) = (
        arena.read_f64_bits(pool, left),
        arena.read_f64_bits(pool, right),
    ) {
        return Ok(ComptimeVal::bool(f64::from_bits(lb) == f64::from_bits(rb)));
    }
    if left == right {
        if let Some((NarrowKind::F32, bits)) = left.as_narrow() {
            return Ok(ComptimeVal::bool(!f32::from_bits(bits).is_nan()));
        }
        if let Some((NarrowKind::F16, bits)) = left.as_narrow() {
            return Ok(ComptimeVal::bool(
                Float16Format::Binary16.compare(bits as u16, bits as u16) == Some(Ordering::Equal),
            ));
        }
        if let Some((NarrowKind::Bf16, bits)) = left.as_narrow() {
            return Ok(ComptimeVal::bool(
                Float16Format::BFloat16.compare(bits as u16, bits as u16) == Some(Ordering::Equal),
            ));
        }
        if let Some(t) = left.as_term() {
            return match pool.view(t) {
                TermData::ValFloat32(bits) => Ok(ComptimeVal::bool(!f32::from_bits(bits).is_nan())),
                TermData::ValFloat16(bits) => Ok(ComptimeVal::bool(
                    Float16Format::Binary16.compare(bits, bits) == Some(Ordering::Equal),
                )),
                TermData::ValBFloat16(bits) => Ok(ComptimeVal::bool(
                    Float16Format::BFloat16.compare(bits, bits) == Some(Ordering::Equal),
                )),
                _ => Ok(ComptimeVal::TRUE),
            };
        }
        return Ok(ComptimeVal::TRUE);
    }
    if let (Some(l), Some(r)) = (arena.read_i128(pool, left), arena.read_i128(pool, right)) {
        return Ok(ComptimeVal::bool(l == r));
    }
    if let (Some(a), Some(b)) = (arena.read_bool(pool, left), arena.read_bool(pool, right)) {
        return Ok(ComptimeVal::bool(a == b));
    }
    if let (Some(a), Some(b)) = (read_char_val(pool, left), read_char_val(pool, right)) {
        return Ok(ComptimeVal::bool(a == b));
    }
    if let (Some(a), Some(b)) = (arena.read_str(pool, left), arena.read_str(pool, right)) {
        return Ok(ComptimeVal::bool(a == b));
    }
    if is_integer_val(arena, pool, left) && is_integer_val(arena, pool, right) {
        let l = arena.read_integer(pool, left)?;
        let r = arena.read_integer(pool, right)?;
        return Ok(ComptimeVal::bool(l == r));
    }
    if (left.is_unit() || left.as_term() == Some(TermId::VAL_UNIT))
        && (right.is_unit() || right.as_term() == Some(TermId::VAL_UNIT))
    {
        return Ok(ComptimeVal::TRUE);
    }
    if let (Ok(lf), Ok(rf)) = (
        decode_float_val(arena, pool, budget, left),
        decode_float_val(arena, pool, budget, right),
    ) {
        let eq = match (lf, rf) {
            (DecodedFloat::F32(a), DecodedFloat::F32(b)) => f32::from_bits(a) == f32::from_bits(b),
            (DecodedFloat::F16(a), DecodedFloat::F16(b)) => {
                Float16Format::Binary16.compare(a, b) == Some(Ordering::Equal)
            }
            (DecodedFloat::Bf16(a), DecodedFloat::Bf16(b)) => {
                Float16Format::BFloat16.compare(a, b) == Some(Ordering::Equal)
            }
            (DecodedFloat::Decimal(a), DecodedFloat::Decimal(b)) => {
                budget.with_runtime_budget(|bud| a.compare(&b, bud))? == Ordering::Equal
            }
            _ => false,
        };
        return Ok(ComptimeVal::bool(eq));
    }
    if let (Some(l_bv), Some(r_bv)) = (
        try_read_bitvec_val(arena, pool, left),
        try_read_bitvec_val(arena, pool, right),
    ) {
        return Ok(ComptimeVal::bool(l_bv == r_bv));
    }
    Ok(ComptimeVal::FALSE)
}

#[inline]
pub fn eval_bit_eq_val(
    arena: &ComptimeArena,
    pool: &SemanticPool,
    left: ComptimeVal,
    right: ComptimeVal,
) -> VmResult<ComptimeVal> {
    if let (Some(lb), Some(rb)) = (
        arena.read_f64_bits(pool, left),
        arena.read_f64_bits(pool, right),
    ) {
        return Ok(ComptimeVal::bool(lb == rb));
    }
    if left == right {
        return Ok(ComptimeVal::TRUE);
    }
    if let (Some(a), Some(b)) = (
        try_read_bitvec_val(arena, pool, left),
        try_read_bitvec_val(arena, pool, right),
    ) {
        return Ok(ComptimeVal::bool(a == b));
    }
    if let (Some(l), Some(r)) = (arena.read_i128(pool, left), arena.read_i128(pool, right)) {
        return Ok(ComptimeVal::bool(l == r));
    }
    Ok(ComptimeVal::FALSE)
}

#[inline]
pub fn eval_not_val(
    arena: &ComptimeArena,
    pool: &SemanticPool,
    val: ComptimeVal,
) -> VmResult<ComptimeVal> {
    match arena.read_bool(pool, val) {
        Some(b) => Ok(ComptimeVal::bool(!b)),
        None => Err(VmError::TypeMismatch {
            expected: "bool",
            detail: format!("got {val}"),
        }),
    }
}

#[inline]
pub fn read_char_val(pool: &SemanticPool, val: ComptimeVal) -> Option<char> {
    if let Some(c) = val.as_char() {
        return Some(c);
    }
    if let Some(t) = val.as_term() {
        if let TermData::ValChar(c) = pool.view(t) {
            return Some(c);
        }
    }
    None
}

#[inline]
pub fn read_usize_val(
    arena: &ComptimeArena,
    pool: &SemanticPool,
    val: ComptimeVal,
) -> VmResult<usize> {
    if let Some(v) = val.as_usize_small() {
        return Ok(v);
    }
    if let Some(v) = arena.read_i128(pool, val) {
        return usize::try_from(v).map_err(|_| VmError::IntegerOverflow);
    }
    let int = arena.read_integer(pool, val)?;
    let u = int.to_u128().map_err(|_| VmError::IntegerOverflow)?;
    usize::try_from(u).map_err(|_| VmError::IntegerOverflow)
}

#[inline]
fn cmp_ord(op: IntegerOp, ord: Ordering) -> bool {
    match op {
        IntegerOp::Equal => ord == Ordering::Equal,
        IntegerOp::NotEqual => ord != Ordering::Equal,
        IntegerOp::Less => ord == Ordering::Less,
        IntegerOp::LessEqual => ord != Ordering::Greater,
        IntegerOp::Greater => ord == Ordering::Greater,
        IntegerOp::GreaterEqual => ord != Ordering::Less,
        _ => false,
    }
}

#[inline]
fn cmp_partial_ord(op: IntegerOp, ord: Option<Ordering>) -> bool {
    match (op, ord) {
        (IntegerOp::Equal, Some(Ordering::Equal)) => true,
        (IntegerOp::NotEqual, Some(Ordering::Equal)) => false,
        (IntegerOp::NotEqual, _) => true,
        (IntegerOp::Less, Some(Ordering::Less)) => true,
        (IntegerOp::LessEqual, Some(Ordering::Less | Ordering::Equal)) => true,
        (IntegerOp::Greater, Some(Ordering::Greater)) => true,
        (IntegerOp::GreaterEqual, Some(Ordering::Greater | Ordering::Equal)) => true,
        _ => false,
    }
}

// ============================================================================
// BitVec Operations (Zero SemanticPool Pollution!)
// ============================================================================

pub fn try_read_bitvec_val(
    arena: &ComptimeArena,
    pool: &SemanticPool,
    val: ComptimeVal,
) -> Option<BitVec> {
    let mut b = comptime_runtime::Budget {
        steps: usize::MAX,
        max_limbs: 4096,
    };
    if let Some(ArenaObj::BitVec { width, words }) = arena.get(val) {
        return BitVec::from_words(*width as usize, words, &mut b).ok();
    }
    if let Some(t) = val.as_term() {
        if let TermData::ValBitVec(bv) = pool.view(t) {
            return BitVec::from_words(bv.width as usize, &bv.words, &mut b).ok();
        }
    }
    None
}

pub fn read_bitvec_val(
    arena: &ComptimeArena,
    pool: &SemanticPool,
    val: ComptimeVal,
) -> VmResult<BitVec> {
    try_read_bitvec_val(arena, pool, val).ok_or_else(|| VmError::TypeMismatch {
        expected: "BitVec",
        detail: format!("got {val}"),
    })
}

pub fn bitvec_from_u64(width: u32, value: u64, budget: &mut VmBudget) -> VmResult<BitVec> {
    let w = width as usize;
    if (w == 0 && value != 0) || (w > 0 && w < 64 && (value >> w) != 0) {
        return Err(VmError::InvalidOperation(format!(
            "literal {value} does not fit in BitVec<{width}>"
        )));
    }
    let word_count = w / 32 + usize::from(w % 32 != 0);
    let mut words = vec![0u32; word_count];
    if word_count >= 1 {
        words[0] = value as u32;
    }
    if word_count >= 2 {
        words[1] = (value >> 32) as u32;
    }
    Ok(budget.with_runtime_budget(|b| BitVec::from_words(w, &words, b))?)
}

pub fn eval_bit_index_val(
    arena: &mut ComptimeArena,
    pool: &SemanticPool,
    budget: &mut VmBudget,
    val: ComptimeVal,
    idx_val: ComptimeVal,
    as_bool: bool,
) -> VmResult<ComptimeVal> {
    let bv = read_bitvec_val(arena, pool, val)?;
    let idx = read_usize_val(arena, pool, idx_val)?;
    let bit = budget.with_runtime_budget(|b| bv.bit(idx, b))?;
    if as_bool {
        let is_set = bit.words().first().copied().unwrap_or(0) & 1 != 0;
        Ok(ComptimeVal::bool(is_set))
    } else {
        arena.alloc_bitvec(&bit)
    }
}

pub fn eval_bit_concat_val(
    arena: &mut ComptimeArena,
    pool: &SemanticPool,
    budget: &mut VmBudget,
    left: ComptimeVal,
    right: ComptimeVal,
) -> VmResult<ComptimeVal> {
    let l = read_bitvec_val(arena, pool, left)?;
    let r = read_bitvec_val(arena, pool, right)?;
    let out = budget.with_runtime_budget(|b| l.concat(&r, b))?;
    arena.alloc_bitvec(&out)
}

pub fn eval_bit_slice_val(
    arena: &mut ComptimeArena,
    pool: &SemanticPool,
    budget: &mut VmBudget,
    val: ComptimeVal,
    start: u32,
    end: u32,
) -> VmResult<ComptimeVal> {
    let bv = read_bitvec_val(arena, pool, val)?;
    let out = budget.with_runtime_budget(|b| bv.slice(start as usize, end as usize, b))?;
    arena.alloc_bitvec(&out)
}

fn check_bit_range(limit: usize, start: usize, end: usize, width: usize) -> VmResult<()> {
    if end > limit || end.checked_sub(start) != Some(width) {
        return Err(VmError::BitVecError(format!(
            "expected {width} bits within BitVec<{limit}>, got {start}..{end}"
        )));
    }
    Ok(())
}

pub(crate) fn checked_bit_update_offset(
    pool: &SemanticPool,
    base: TermId,
    rhs: TermId,
    selections: body_ir::BitSelectionsIter<'_>,
    offsets: &[usize],
) -> VmResult<usize> {
    use body_ir::BitSelection;
    let (TermData::ValBitVec(storage), TermData::ValBitVec(payload)) =
        (pool.view(base), pool.view(rhs))
    else {
        return Err(VmError::BitVecError(
            "expected BitVec storage and payload".into(),
        ));
    };
    let mut limit = storage.width as usize;
    let mut total = 0;
    let mut inputs = offsets.iter().copied();
    let mut next = || {
        inputs
            .next()
            .ok_or_else(|| VmError::BitVecError("missing bit offset".into()))
    };
    for selection in selections {
        let (start, end, width) = match selection {
            BitSelection::Static { start, end } => (
                start as usize,
                end as usize,
                end.saturating_sub(start) as usize,
            ),
            BitSelection::Index(_) => {
                let index = next()?;
                (
                    index,
                    index.checked_add(1).ok_or(VmError::IntegerOverflow)?,
                    1,
                )
            }
            BitSelection::Window { width, .. } => (next()?, next()?, width as usize),
        };
        check_bit_range(limit, start, end, width)?;
        total += start;
        limit = width;
    }
    if limit != payload.width as usize {
        return Err(VmError::BitVecError(format!(
            "expected {limit} bits for assignment, got {}",
            payload.width
        )));
    }
    Ok(total)
}

pub fn eval_bit_window_val(
    arena: &mut ComptimeArena,
    pool: &SemanticPool,
    budget: &mut VmBudget,
    val: ComptimeVal,
    start_val: ComptimeVal,
    end_val: ComptimeVal,
    result_type: TermId,
) -> VmResult<ComptimeVal> {
    let bv = read_bitvec_val(arena, pool, val)?;
    let start = read_usize_val(arena, pool, start_val)?;
    let end = read_usize_val(arena, pool, end_val)?;
    let TermData::Primitive(Primitive::BitVec(width)) = pool.view(result_type) else {
        return Err(VmError::BitVecError(
            "bit window requires a BitVec result".into(),
        ));
    };
    check_bit_range(bv.width(), start, end, width as usize)?;
    let out = budget.with_runtime_budget(|b| bv.slice(start, end, b))?;
    arena.alloc_bitvec(&out)
}

// ============================================================================
// Aggregates, Lists, Tuples, Optionals & ErrorResults (Zero SemanticPool Pollution!)
// ============================================================================

pub fn eval_field_read_val(
    arena: &ComptimeArena,
    pool: &SemanticPool,
    val: ComptimeVal,
    index: u32,
    expected_decl: Option<DeclId>,
) -> VmResult<ComptimeVal> {
    let idx = index as usize;
    if let Some(obj) = arena.get(val) {
        return match obj {
            ArenaObj::Struct { decl, fields, .. } | ArenaObj::Enum { decl, fields, .. } => {
                if let (Some(exp), Some(actual)) = (expected_decl, decl.get()) {
                    if exp != actual {
                        return Err(VmError::FieldOwnerMismatch {
                            expected: Some(exp),
                            found: Some(actual),
                        });
                    }
                }
                fields.get(idx).copied().ok_or(VmError::FieldOutOfBounds {
                    index,
                    len: fields.len(),
                })
            }
            ArenaObj::AnonRecord { fields, .. } | ArenaObj::Object { fields, .. } => {
                fields.get(idx).copied().ok_or(VmError::FieldOutOfBounds {
                    index,
                    len: fields.len(),
                })
            }
            ArenaObj::Tuple { elems } | ArenaObj::List { elems, .. } => {
                elems.get(idx).copied().ok_or(VmError::FieldOutOfBounds {
                    index,
                    len: elems.len(),
                })
            }
            other => Err(VmError::TypeMismatch {
                expected: "aggregate with fields",
                detail: format!("Field({index}) on arena {other:?}"),
            }),
        };
    }
    if let Some(term) = val.as_term() {
        let t = crate::ops_kernel::eval_field_read(pool, term, index, expected_decl)?;
        return Ok(ComptimeVal::term(t));
    }
    Err(VmError::TypeMismatch {
        expected: "aggregate with fields",
        detail: format!("Field({index}) on {val}"),
    })
}

pub fn eval_named_field_read_val(
    arena: &ComptimeArena,
    pool: &SemanticPool,
    val: ComptimeVal,
    name: SymId,
    nominal_field_names: Option<&[SymId]>,
) -> VmResult<ComptimeVal> {
    if let Some(obj) = arena.get(val) {
        return match obj {
            ArenaObj::AnonRecord { names, fields } => names
                .iter()
                .rposition(|&k| k == name)
                .and_then(|idx| fields.get(idx).copied())
                .ok_or(VmError::UnknownField(name)),
            ArenaObj::Object { names, fields } => names
                .iter()
                .rposition(|&k| k == Some(name))
                .and_then(|idx| fields.get(idx).copied())
                .ok_or(VmError::UnknownField(name)),
            ArenaObj::Struct { fields, .. } | ArenaObj::Enum { fields, .. } => {
                if let Some(names) = nominal_field_names {
                    if let Some(idx) = names.iter().position(|&n| n == name) {
                        return fields.get(idx).copied().ok_or(VmError::FieldOutOfBounds {
                            index: idx as u32,
                            len: fields.len(),
                        });
                    }
                }
                Err(VmError::UnknownField(name))
            }
            other => Err(VmError::TypeMismatch {
                expected: "record or nominal struct",
                detail: format!("NamedField on arena {other:?}"),
            }),
        };
    }
    if let Some(term) = val.as_term() {
        let t = crate::ops_kernel::eval_named_field_read(pool, term, name, nominal_field_names)?;
        return Ok(ComptimeVal::term(t));
    }
    Err(VmError::TypeMismatch {
        expected: "record or nominal struct",
        detail: format!("NamedField on {val}"),
    })
}

pub fn flatten_list_val(
    arena: &ComptimeArena,
    pool: &SemanticPool,
    val: ComptimeVal,
    out: &mut Vec<ComptimeVal>,
) -> VmResult<()> {
    if let Some(obj) = arena.get(val) {
        return match obj {
            ArenaObj::List { elems, .. } | ArenaObj::Tuple { elems } => {
                out.extend_from_slice(elems);
                Ok(())
            }
            other => Err(VmError::TypeMismatch {
                expected: "list or tuple",
                detail: format!("got arena {other:?}"),
            }),
        };
    }
    if let Some(term) = val.as_term() {
        let mut flat = Vec::new();
        crate::reflection::flatten_list_term(pool, term, &mut flat)?;
        out.extend(flat.into_iter().map(ComptimeVal::term));
        return Ok(());
    }
    Err(VmError::TypeMismatch {
        expected: "list or tuple",
        detail: format!("got {val}"),
    })
}

pub fn eval_type_list_index_val(
    arena: &ComptimeArena,
    pool: &SemanticPool,
    list: ComptimeVal,
    idx_val: ComptimeVal,
) -> VmResult<ComptimeVal> {
    let idx = read_usize_val(arena, pool, idx_val)?;
    if let Some(ArenaObj::List { elems, .. } | ArenaObj::Tuple { elems }) = arena.get(list) {
        return elems.get(idx).copied().ok_or(VmError::IndexOutOfBounds {
            index: idx as i128,
            len: elems.len(),
        });
    }
    let mut flat = Vec::new();
    flatten_list_val(arena, pool, list, &mut flat)?;
    flat.get(idx).copied().ok_or(VmError::IndexOutOfBounds {
        index: idx as i128,
        len: flat.len(),
    })
}

fn estimate_list_val_len(arena: &ComptimeArena, pool: &SemanticPool, val: ComptimeVal) -> usize {
    if let Some(obj) = arena.get(val) {
        return match obj {
            ArenaObj::List { elems, .. } | ArenaObj::Tuple { elems } => elems.len(),
            _ => 0,
        };
    }
    if let Some(term) = val.as_term() {
        return estimate_list_term_len_rec(pool, term, 0);
    }
    0
}

pub(crate) fn estimate_list_term_len_rec(pool: &SemanticPool, term: TermId, depth: u32) -> usize {
    if depth > 64 {
        return 1;
    }
    match pool.view(term) {
        TermData::ValListConcat { parts, .. } => {
            let mut sum = 0usize;
            for p in parts {
                sum = sum.saturating_add(estimate_list_term_len_rec(pool, p, depth + 1));
            }
            sum
        }
        TermData::ValNominal { fields, .. } => fields.len(),
        TermData::ValTuple(elems) => elems.len(),
        _ => 1,
    }
}

pub fn eval_list_concat_val(
    arena: &mut ComptimeArena,
    pool: &SemanticPool,
    left: ComptimeVal,
    right: ComptimeVal,
    result_ty: TermId,
) -> VmResult<ComptimeVal> {
    if result_ty == TermId::STR {
        let fmt_part = |v: ComptimeVal| -> Option<String> {
            if let Some(s) = arena.read_str(pool, v) {
                return Some(s.to_owned());
            }
            if let Some(b) = v.as_bool() {
                return Some(b.to_string());
            }
            if let Some(c) = v.as_char() {
                return Some(c.to_string());
            }
            if let Some(i) = v.as_i64_small() {
                return Some(i.to_string());
            }
            if let Some(t) = v.as_term() {
                if let Ok(int) = crate::ops_kernel::term_to_integer(pool, t) {
                    return Some(int.to_string());
                }
                match pool.view(t) {
                    TermData::ValBool(b) => return Some(b.to_string()),
                    TermData::ValChar(c) => return Some(c.to_string()),
                    TermData::ValSymbol(sym) | TermData::ValString(sym) => {
                        return Some(pool.sym_str(sym).to_owned());
                    }
                    _ => {}
                }
            }
            None
        };
        if let (Some(a), Some(b)) = (fmt_part(left), fmt_part(right)) {
            return arena.alloc_str_concat(&a, &b);
        }
    }
    let est_elems = estimate_list_val_len(arena, pool, left)
        .saturating_add(estimate_list_val_len(arena, pool, right));
    let est_bytes = est_elems.saturating_mul(std::mem::size_of::<ComptimeVal>());
    if est_bytes > arena.max_bytes() {
        return Err(VmError::ArenaBudgetExhausted {
            requested: est_bytes,
            live: arena.live_bytes(),
            limit: arena.max_bytes(),
        });
    }
    let mut flat = Vec::with_capacity(est_elems);
    flatten_list_val(arena, pool, left, &mut flat)?;
    flatten_list_val(arena, pool, right, &mut flat)?;
    arena.alloc_list(result_ty, flat)
}

pub fn eval_tuple_append_val(
    arena: &mut ComptimeArena,
    pool: &SemanticPool,
    tid: semantic_pool::ThreadId,
    tuple: ComptimeVal,
    element: ComptimeVal,
) -> VmResult<ComptimeVal> {
    if let Some(ArenaObj::Tuple { elems }) = arena.get(tuple) {
        let mut next = Vec::with_capacity(elems.len() + 1);
        next.extend_from_slice(elems);
        next.push(element);
        return arena.alloc_tuple(next);
    }
    if let Some(t) = tuple.as_term() {
        match pool.view(t) {
            TermData::ValTuple(items) => {
                let mut next: Vec<ComptimeVal> = items.into_iter().map(ComptimeVal::term).collect();
                next.push(element);
                return arena.alloc_tuple(next);
            }
            _ => {
                let elem_term = arena.freeze_val_to_term(pool, tid, element, false)?;
                let res = crate::ops_kernel::eval_tuple_append(pool, tid, t, elem_term)?;
                return Ok(ComptimeVal::term(res));
            }
        }
    }
    Err(VmError::TypeMismatch {
        expected: "tuple",
        detail: format!("TupleAppend on {tuple}"),
    })
}

pub fn eval_optional_present_val(
    arena: &mut ComptimeArena,
    value: ComptimeVal,
    result_ty: TermId,
) -> VmResult<ComptimeVal> {
    arena.alloc_optional(result_ty, Some(value))
}

pub fn eval_optional_absent_val(
    arena: &mut ComptimeArena,
    result_ty: TermId,
) -> VmResult<ComptimeVal> {
    arena.alloc_optional(result_ty, None)
}

pub fn eval_error_convert_val(
    arena: &mut ComptimeArena,
    pool: &SemanticPool,
    tid: semantic_pool::ThreadId,
    conversion: ErrorConversion,
    value: ComptimeVal,
    result_ty: TermId,
) -> VmResult<ComptimeVal> {
    match conversion {
        ErrorConversion::Success => arena.alloc_error_result(result_ty, None, value),
        ErrorConversion::Failure => {
            let label = infer_error_label_val(arena, pool, value, result_ty);
            arena.alloc_error_result(result_ty, Some(label), value)
        }
        ErrorConversion::Embed | ErrorConversion::Product => {
            if let Some(ArenaObj::ErrorResult { label, payload, .. }) = arena.get(value).cloned() {
                return arena.alloc_error_result(result_ty, label, payload);
            }
            let vt = arena.freeze_val_to_term(pool, tid, value, false)?;
            let res = crate::ops_kernel::eval_error_convert(pool, tid, conversion, vt, result_ty)?;
            Ok(ComptimeVal::term(res))
        }
    }
}

fn infer_error_label_val(
    arena: &ComptimeArena,
    pool: &SemanticPool,
    value: ComptimeVal,
    result_ty: TermId,
) -> TermId {
    if let Some(obj) = arena.get(value) {
        match obj {
            ArenaObj::Struct { ty, .. } | ArenaObj::Enum { ty, .. } => return *ty,
            _ => {}
        }
    }
    if let Some(t) = value.as_term() {
        if let TermData::ValNominal { ty, .. } = pool.view(t) {
            return ty;
        }
    }
    if let TermData::ErrorResult { errors, .. } = pool.view(result_ty) {
        if let Some(&first) = errors.first() {
            return first;
        }
    }
    TermId::ANY_TYPE
}

/// Fast-path unary conversions staying inside `ComptimeVal` / `ComptimeArena` (zero `SemanticPool`
/// interning for integer/float/char/bool/snapshot/newtype conversions!).
pub fn eval_unary_conv_val(
    arena: &mut ComptimeArena,
    pool: &SemanticPool,
    tid: semantic_pool::ThreadId,
    target: TargetData,
    budget: &mut VmBudget,
    target_sensitive: &mut bool,
    op: UnaryConvOp,
    operand: ComptimeVal,
    result_ty: TermId,
) -> VmResult<ComptimeVal> {
    if let Some(dst) = crate::ops_kernel::cast_format(pool, op, result_ty)
        && let Some((src, bits)) = read_machine_float(arena, pool, operand)
    {
        budget.charge(1)?;
        return machine_float_value(arena, dst, src.convert(bits, dst));
    }
    match op {
        UnaryConvOp::Snapshot => Ok(operand),
        UnaryConvOp::PrimitiveConvert
        | UnaryConvOp::TryIntegerConvert
        | UnaryConvOp::ComptimeIntegerConvert => {
            let domain = IntDomain::from_type_term(pool, result_ty);
            if let Some((signed, width, is_ptr)) = domain.layout(target, target_sensitive) {
                // Wider target pointers cannot be represented in host-sized
                // arena slots. Preserve them as exact terms via the kernel.
                if (!is_ptr || width <= usize::BITS)
                    && let Some(v) = arena.read_i128(pool, operand)
                {
                    budget.charge(1)?;
                    if op == UnaryConvOp::PrimitiveConvert {
                        let m = crate::ops_kernel::truncate_integer(v as u128, signed, width)?;
                        return arena.from_machine_int(
                            signed,
                            width,
                            is_ptr,
                            m.signed_value().unwrap_or_default(),
                            m.bits(),
                        );
                    }
                    if signed {
                        let m = MachineInteger::from_signed(v, width as u16)?;
                        let s = m.signed_value().ok_or(VmError::IntegerOverflow)?;
                        return arena.from_machine_int(true, width, is_ptr, s, 0);
                    } else {
                        let u = u128::try_from(v).map_err(|_| VmError::IntegerOverflow)?;
                        let m = MachineInteger::from_unsigned(u, width as u16)?;
                        return arena.from_machine_int(false, width, is_ptr, 0, m.bits());
                    }
                }
            }
            if matches!(
                pool.view(result_ty),
                TermData::Primitive(Primitive::Integer)
            ) && is_integer_val(arena, pool, operand)
            {
                budget.charge(1)?;
                let int = arena.read_integer(pool, operand)?;
                return arena.alloc_bigint(&int);
            }
            if matches!(pool.view(result_ty), TermData::Primitive(Primitive::F64)) {
                if let Some(bits) = arena.read_f64_bits(pool, operand) {
                    budget.charge(1)?;
                    return arena.from_f64_bits(bits);
                }
                if let Some(v) = arena.read_i128(pool, operand) {
                    budget.charge(1)?;
                    return arena.from_f64(v as f64);
                }
            }
            // Fall back to full `ops_kernel::eval_unary_conv` for rare float/bitvec/decimal conversions
            let op_term = arena.freeze_val_to_term(pool, tid, operand, false)?;
            let out = crate::ops_kernel::eval_unary_conv(
                pool,
                tid,
                target,
                budget,
                target_sensitive,
                op,
                op_term,
                result_ty,
            )?;
            Ok(ComptimeVal::term(out))
        }
        _ => {
            let op_term = arena.freeze_val_to_term(pool, tid, operand, false)?;
            let out = crate::ops_kernel::eval_unary_conv(
                pool,
                tid,
                target,
                budget,
                target_sensitive,
                op,
                op_term,
                result_ty,
            )?;
            Ok(ComptimeVal::term(out))
        }
    }
}

/// Helper for nominal struct/enum `OptDeclId` extraction from a `TermId`.
#[inline]
pub fn nominal_decl_of(pool: &SemanticPool, ty: TermId) -> OptDeclId {
    match pool.view(ty) {
        TermData::Nominal { decl, .. } => decl.some(),
        _ => OptDeclId::NONE,
    }
}
