//! Single shared semantic op kernel invoked identically by BOTH Tier 0 (`eval_body_ir`)
//! and Tier 1 (`exec_bytecode`) to guarantee **zero semantic divergence** (`TermId` bit-exact
//! parity across all operations).
//!
//! Strictly enforces `AGENTS.md` §5:
//! - Comptime has NO pointers: any pointer opcode returns `VmError::PhaseMismatch`.
//! - `NormalForm` heads NEVER unfold (`Identity<T> != T`); ZERO special-casing for `Tuple`
//!   or `meta.List<Type>`.
//! - Optional and ErrorResult remain strictly separate types and ABIs.
//! - Exact arbitrary-precision `Integer` / `DecimalValue` / `Float16Format` / `BitVec` /
//!   checked `MachineInteger` arithmetic via `comptime_runtime`.

use std::cmp::Ordering;

use body_ir::{
    CompactDagNodeView, CompactMatchPlanRef, CompactPlaceStep, CompactSwitchView,
    CompactVariantTag, ErrorConversion, FloatOp, IntegerOp, PatId, PatInlineLit, PatView,
    PatternStoreRef, RawOp, TypeUnaryOp, UnaryConvOp,
};
use comptime_runtime::{
    Integer,
    bitvec::BitVec,
    decimal::{DecimalLiteral, DecimalValue},
    float16::{Float16Format, Float16Op},
    ieee::IeeeFormat,
    machine::MachineInteger,
};
use semantic_pool::{
    DeclId, ParamSpec, Primitive, SemanticPool, Sort, SymId, TargetData, TermData, TermDisplay,
    TermId, TermKey, ThreadId,
};
use smallvec::SmallVec;

use crate::error::{VmBudget, VmError, VmResult};
use crate::reflection::{extract_sym, flatten_list_term, intern_usize_term, term_to_usize};

/// Unconditionally reject runtime pointer opcodes in `ComptimeVm` (`AGENTS.md` §5).
#[inline]
pub fn reject_pointer_op(op: RawOp) -> VmError {
    VmError::PhaseMismatch {
        op: op.mnemonic(),
        detail: "comptime has no pointers",
    }
}

// ============================================================================
// Integer Conversion & Arithmetic (comptime_runtime::Integer & MachineInteger)
// ============================================================================

pub fn term_to_integer(pool: &SemanticPool, term: TermId) -> VmResult<Integer> {
    match pool.view(term) {
        TermData::ValInt(big) => Ok(Integer::from_sign_and_limbs(
            big.negative,
            big.limbs.to_vec(),
        )),
        other => Err(VmError::TypeMismatch {
            expected: "integer value",
            detail: format!("got {other:?}"),
        }),
    }
}

pub fn integer_to_term(pool: &SemanticPool, tid: ThreadId, value: &Integer) -> TermId {
    if value.is_zero() {
        return TermId::VAL_INT_0;
    }
    if let Ok(i) = value
        .to_i128()
        .and_then(|v| i32::try_from(v).map_err(|_| comptime_runtime::Error::OutOfRange))
    {
        return pool.intern_term(tid, &TermKey::ValIntI32(i));
    }
    pool.intern_term(
        tid,
        &TermKey::ValIntBig {
            negative: value.is_negative(),
            limbs: value.limbs(),
        },
    )
}

fn integer_layout_for_ty(
    pool: &SemanticPool,
    ty: TermId,
    target: TargetData,
    target_sensitive: &mut bool,
) -> Option<(bool, u32)> {
    match pool.view(ty) {
        TermData::Primitive(p @ (Primitive::Isize | Primitive::Usize)) => {
            *target_sensitive = true;
            target.integer_layout(p)
        }
        TermData::Primitive(p) => p.fixed_integer_layout(),
        _ => None,
    }
}

/// The source integer's numeric value already encodes sign extension.
/// Only explicit primitive casts discard high bits at the destination.
pub(crate) fn truncate_integer(bits: u128, signed: bool, width: u32) -> VmResult<MachineInteger> {
    let mask = integer_mask(width)?;
    Ok(MachineInteger::from_bits(
        bits & mask,
        width as u16,
        signed,
    )?)
}

fn integer_mask(width: u32) -> VmResult<u128> {
    match width {
        1..=128 => Ok(u128::MAX >> (128 - width)),
        _ => Err(VmError::IntegerOverflow),
    }
}

fn primitive_to_machine_int(
    pool: &SemanticPool,
    budget: &mut VmBudget,
    operand: TermId,
    signed: bool,
    width: u32,
) -> VmResult<MachineInteger> {
    let float = match pool.view(operand) {
        TermData::ValInt(big) => {
            // Only the low 128 bits contribute, even for arbitrary precision
            // inputs. Apply the sign before masking to the target width.
            let magnitude = big
                .limbs
                .iter()
                .take(4)
                .rev()
                .fold(0u128, |n, &word| (n << 32) | u128::from(word));
            return truncate_integer(
                if big.negative {
                    magnitude.wrapping_neg()
                } else {
                    magnitude
                },
                signed,
                width,
            );
        }
        TermData::ValDecimal(_) => {
            // Truncate the exact coefficient before saturation. Rounding through
            // f64 first would change whole numbers at and above 2^53.
            let value = decimal_from_term(pool, operand, budget)?;
            let digits = value.digits();
            let negative = value.is_negative();
            if digits == "0" || (negative && !signed) {
                return truncate_integer(0, signed, width);
            }
            let exp = value.exponent();
            let power = exp.to_i128().unwrap_or_else(|_| {
                if exp.is_negative() {
                    i128::MIN
                } else {
                    i128::MAX
                }
            });
            let whole = (digits.len() as i128).saturating_add(power);
            // u128 has at most 39 decimal digits. Bound the work independently
            // of the exponent, including exponents too large to materialize.
            let magnitude = if whole <= 0 {
                0
            } else if whole > 39 {
                u128::MAX
            } else {
                digits
                    .bytes()
                    .chain(std::iter::repeat(b'0'))
                    .take(whole as usize)
                    .fold(0u128, |n, digit| {
                        n.saturating_mul(10)
                            .saturating_add(u128::from(digit - b'0'))
                    })
            };
            let mask = integer_mask(width)?;
            let max = if signed { mask >> 1 } else { mask };
            let bits = if negative {
                magnitude.min(max + 1).wrapping_neg()
            } else {
                magnitude.min(max)
            };
            return truncate_integer(bits, signed, width);
        }
        TermData::ValBool(v) => return truncate_integer(u128::from(v), signed, width),
        TermData::ValChar(c) => return truncate_integer(c as u128, signed, width),
        TermData::ValFloat16(bits) => f16_bits_to_f64(bits),
        TermData::ValBFloat16(bits) => bf16_bits_to_f64(bits),
        TermData::ValFloat32(bits) => f64::from(f32::from_bits(bits)),
        TermData::ValFloat64(bits) => f64::from_bits(bits),
        other => {
            return Err(VmError::TypeMismatch {
                expected: "primitive numeric, boolean or character value",
                detail: format!("got {other:?}"),
            });
        }
    };
    // Rust float casts truncate toward zero, map NaN to zero and saturate
    // at 128 bits. Clamp in integer space to avoid rounding the destination
    // bounds to a neighboring float (e.g. u64::MAX rounds up to 2^64).
    let mask = integer_mask(width)?;
    if signed {
        let max = (mask >> 1) as i128;
        Ok(MachineInteger::from_signed(
            (float as i128).clamp(!max, max),
            width as u16,
        )?)
    } else {
        Ok(MachineInteger::from_unsigned(
            (float as u128).min(mask),
            width as u16,
        )?)
    }
}

fn to_machine_int(
    pool: &SemanticPool,
    term: TermId,
    signed: bool,
    width: u32,
) -> VmResult<MachineInteger> {
    let int = term_to_integer(pool, term)?;
    if signed {
        let v = int.to_signed(width)?;
        Ok(MachineInteger::from_signed(v, width as u16)?)
    } else {
        let v = int.to_unsigned(width)?;
        Ok(MachineInteger::from_unsigned(v, width as u16)?)
    }
}

fn machine_int_to_term(pool: &SemanticPool, tid: ThreadId, m: MachineInteger) -> TermId {
    if let Some(s) = m.signed_value() {
        let int = Integer::from_i128(s);
        integer_to_term(pool, tid, &int)
    } else {
        let int = Integer::from_u128(m.bits());
        integer_to_term(pool, tid, &int)
    }
}

/// Evaluate `0x3F INT_NEG` with checked machine-integer bounds when `result_ty` is fixed-width,
/// or exact arbitrary-precision `Integer` otherwise.
pub fn eval_int_neg(
    pool: &SemanticPool,
    tid: ThreadId,
    target: TargetData,
    budget: &mut VmBudget,
    target_sensitive: &mut bool,
    operand: TermId,
    result_ty: TermId,
) -> VmResult<TermId> {
    let int = term_to_integer(pool, operand)?;
    let negated = budget.with_runtime_budget(|b| int.negate(b))?;
    if let Some((signed, width)) = integer_layout_for_ty(pool, result_ty, target, target_sensitive)
    {
        let m = if signed {
            let v = negated.to_i128().map_err(|_| VmError::IntegerOverflow)?;
            MachineInteger::from_signed(v, width as u16)?
        } else {
            let v = negated.to_u128().map_err(|_| VmError::IntegerOverflow)?;
            MachineInteger::from_unsigned(v, width as u16)?
        };
        return Ok(machine_int_to_term(pool, tid, m));
    }
    Ok(integer_to_term(pool, tid, &negated))
}

/// Evaluate `0x40..=0x4A INT_*` binary arithmetic and comparisons.
#[allow(clippy::too_many_arguments)]
pub fn eval_int_binary(
    pool: &SemanticPool,
    tid: ThreadId,
    target: TargetData,
    budget: &mut VmBudget,
    target_sensitive: &mut bool,
    op: IntegerOp,
    left: TermId,
    right: TermId,
    result_ty: TermId,
) -> VmResult<TermId> {
    if op.is_comparison() {
        budget.charge(1)?;
        if matches!(op, IntegerOp::Equal | IntegerOp::NotEqual)
            && (!matches!(pool.view(left), TermData::ValInt(_))
                || !matches!(pool.view(right), TermData::ValInt(_)))
        {
            let eq = eval_scalar_eq(pool, budget, left, right)?;
            let is_eq = eq == TermId::VAL_TRUE;
            let res = if op == IntegerOp::Equal {
                is_eq
            } else {
                !is_eq
            };
            return Ok(if res {
                TermId::VAL_TRUE
            } else {
                TermId::VAL_FALSE
            });
        }
        let l = term_to_integer(pool, left)?;
        let r = term_to_integer(pool, right)?;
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
        return Ok(if res {
            TermId::VAL_TRUE
        } else {
            TermId::VAL_FALSE
        });
    }

    if let Some((signed, width)) = integer_layout_for_ty(pool, result_ty, target, target_sensitive)
    {
        let lm = to_machine_int(pool, left, signed, width)?;
        let rm = to_machine_int(pool, right, signed, width)?;
        if op.is_wrapping() {
            budget.charge(1)?;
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
                let int = Integer::from_i128(res_s);
                return Ok(integer_to_term(pool, tid, &int));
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
                let int = Integer::from_u128(res_u);
                return Ok(integer_to_term(pool, tid, &int));
            }
        }
        let res = budget.with_runtime_budget(|b| match op {
            IntegerOp::Add => lm.add(rm, b),
            IntegerOp::Subtract => lm.subtract(rm, b),
            IntegerOp::Multiply => lm.multiply(rm, b),
            IntegerOp::DivideTrunc => lm.div_rem_trunc(rm, b).map(|(q, _)| q),
            IntegerOp::RemainderTrunc => lm.div_rem_trunc(rm, b).map(|(_, r)| r),
            _ => unreachable!(),
        })?;
        return Ok(machine_int_to_term(pool, tid, res));
    }

    if op.is_wrapping() {
        return Err(VmError::InvalidOperation(
            "wrapping arithmetic requires a fixed-width integer type".into(),
        ));
    }

    let l = term_to_integer(pool, left)?;
    let r = term_to_integer(pool, right)?;
    let res = budget.with_runtime_budget(|b| match op {
        IntegerOp::Add => l.add(&r, b),
        IntegerOp::Subtract => l.subtract(&r, b),
        IntegerOp::Multiply => l.multiply(&r, b),
        IntegerOp::DivideTrunc => l.div_rem_trunc(&r, b).map(|(q, _)| q),
        IntegerOp::RemainderTrunc => l.div_rem_trunc(&r, b).map(|(_, rem)| rem),
        _ => unreachable!(),
    })?;
    Ok(integer_to_term(pool, tid, &res))
}

// ============================================================================
// Float & Exact Decimal Arithmetic
// ============================================================================

fn decimal_from_term(
    pool: &SemanticPool,
    term: TermId,
    budget: &mut VmBudget,
) -> VmResult<DecimalValue> {
    match pool.view(term) {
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
            Ok(budget.with_runtime_budget(|b| DecimalValue::parse_literal(&spelling, b))?)
        }
        other => Err(VmError::TypeMismatch {
            expected: "comptime Float decimal",
            detail: format!("got {other:?}"),
        }),
    }
}

fn decimal_to_term(pool: &SemanticPool, tid: ThreadId, val: &DecimalValue) -> TermId {
    let digits = pool.intern_sym(tid, val.digits());
    let exp = val.exponent();
    pool.intern_term(
        tid,
        &TermKey::ValDecimal {
            digits,
            negative: val.is_negative(),
            exp_negative: exp.is_negative(),
            exp_limbs: exp.limbs(),
        },
    )
}

/// Evaluate `0x4B FLOAT_NEG`.
pub fn eval_float_neg(
    pool: &SemanticPool,
    tid: ThreadId,
    budget: &mut VmBudget,
    operand: TermId,
) -> VmResult<TermId> {
    budget.charge(1)?;
    match pool.view(operand) {
        TermData::ValFloat16(bits) => {
            Ok(pool.intern_term(tid, &TermKey::ValFloat16(bits ^ 0x8000)))
        }
        TermData::ValBFloat16(bits) => {
            Ok(pool.intern_term(tid, &TermKey::ValBFloat16(bits ^ 0x8000)))
        }
        TermData::ValFloat32(bits) => {
            Ok(pool.intern_term(tid, &TermKey::ValFloat32(bits ^ 0x8000_0000)))
        }
        TermData::ValFloat64(bits) => {
            Ok(pool.intern_term(tid, &TermKey::ValFloat64(bits ^ 0x8000_0000_0000_0000)))
        }
        TermData::ValDecimal(_) => {
            let dec = decimal_from_term(pool, operand, budget)?;
            let neg = budget.with_runtime_budget(|b| dec.negate(b))?;
            Ok(decimal_to_term(pool, tid, &neg))
        }
        other => Err(VmError::TypeMismatch {
            expected: "floating-point value",
            detail: format!("FloatNeg on {other:?}"),
        }),
    }
}

/// Evaluate `0x4C..=0x50 FLOAT_*`.
pub fn eval_float_binary(
    pool: &SemanticPool,
    tid: ThreadId,
    budget: &mut VmBudget,
    op: FloatOp,
    left: TermId,
    right: TermId,
) -> VmResult<TermId> {
    budget.charge(1)?;
    let f16_op = match op {
        FloatOp::Add => Float16Op::Add,
        FloatOp::Subtract => Float16Op::Subtract,
        FloatOp::Multiply => Float16Op::Multiply,
        FloatOp::Divide => Float16Op::Divide,
        FloatOp::Remainder => Float16Op::Remainder,
    };
    match (pool.view(left), pool.view(right)) {
        (TermData::ValFloat16(a), TermData::ValFloat16(b)) => {
            let res = budget
                .with_runtime_budget(|bud| Float16Format::Binary16.arithmetic(f16_op, a, b, bud))?;
            Ok(pool.intern_term(tid, &TermKey::ValFloat16(res)))
        }
        (TermData::ValBFloat16(a), TermData::ValBFloat16(b)) => {
            let res = budget
                .with_runtime_budget(|bud| Float16Format::BFloat16.arithmetic(f16_op, a, b, bud))?;
            Ok(pool.intern_term(tid, &TermKey::ValBFloat16(res)))
        }
        (TermData::ValFloat32(a), TermData::ValFloat32(b)) => {
            let fa = f32::from_bits(a);
            let fb = f32::from_bits(b);
            let r = match op {
                FloatOp::Add => fa + fb,
                FloatOp::Subtract => fa - fb,
                FloatOp::Multiply => fa * fb,
                FloatOp::Divide => fa / fb,
                FloatOp::Remainder => fa % fb,
            };
            Ok(pool.intern_term(tid, &TermKey::ValFloat32(r.to_bits())))
        }
        (TermData::ValFloat64(a), TermData::ValFloat64(b)) => {
            let fa = f64::from_bits(a);
            let fb = f64::from_bits(b);
            let r = match op {
                FloatOp::Add => fa + fb,
                FloatOp::Subtract => fa - fb,
                FloatOp::Multiply => fa * fb,
                FloatOp::Divide => fa / fb,
                FloatOp::Remainder => fa % fb,
            };
            Ok(pool.intern_term(tid, &TermKey::ValFloat64(r.to_bits())))
        }
        (TermData::ValDecimal(_), TermData::ValDecimal(_)) => {
            let la = decimal_from_term(pool, left, budget)?;
            let rb = decimal_from_term(pool, right, budget)?;
            let res = budget.with_runtime_budget(|bud| match op {
                FloatOp::Add => la.add(&rb, bud),
                FloatOp::Subtract => la.subtract(&rb, bud),
                FloatOp::Multiply => la.multiply(&rb, bud),
                FloatOp::Divide | FloatOp::Remainder => Err(comptime_runtime::Error::OutOfRange),
            })?;
            Ok(decimal_to_term(pool, tid, &res))
        }
        (l, r) => Err(VmError::TypeMismatch {
            expected: "matching floating-point operands",
            detail: format!("FloatBinary({op}) on ({l:?}, {r:?})"),
        }),
    }
}

// ============================================================================
// Scalar / Template / Type Equality & Ordering
// ============================================================================

/// Evaluate `0x51 SCALAR_EQ`, `0x53..=0x56 SCALAR_{LE,LT,GT,GE}`.
pub fn eval_scalar_cmp(
    pool: &SemanticPool,
    budget: &mut VmBudget,
    left: TermId,
    right: TermId,
) -> VmResult<Option<Ordering>> {
    budget.charge(1)?;
    match (pool.view(left), pool.view(right)) {
        (TermData::ValBool(a), TermData::ValBool(b)) => Ok(Some(a.cmp(&b))),
        (TermData::ValChar(a), TermData::ValChar(b)) => Ok(Some(a.cmp(&b))),
        (TermData::ValInt(_), TermData::ValInt(_)) => {
            let a = term_to_integer(pool, left)?;
            let b = term_to_integer(pool, right)?;
            Ok(Some(a.cmp(&b)))
        }
        (TermData::ValFloat16(a), TermData::ValFloat16(b)) => {
            Ok(Float16Format::Binary16.compare(a, b))
        }
        (TermData::ValBFloat16(a), TermData::ValBFloat16(b)) => {
            Ok(Float16Format::BFloat16.compare(a, b))
        }
        (TermData::ValFloat32(a), TermData::ValFloat32(b)) => {
            Ok(f32::from_bits(a).partial_cmp(&f32::from_bits(b)))
        }
        (TermData::ValFloat64(a), TermData::ValFloat64(b)) => {
            Ok(f64::from_bits(a).partial_cmp(&f64::from_bits(b)))
        }
        (TermData::ValDecimal(_), TermData::ValDecimal(_)) => {
            let a = decimal_from_term(pool, left, budget)?;
            let b = decimal_from_term(pool, right, budget)?;
            let ord = budget.with_runtime_budget(|bud| a.compare(&b, bud))?;
            Ok(Some(ord))
        }
        (TermData::ValString(a), TermData::ValString(b))
        | (TermData::ValSymbol(a), TermData::ValSymbol(b)) => {
            Ok(Some(pool.sym_str(a).cmp(pool.sym_str(b))))
        }
        (TermData::ValBitVec(a), TermData::ValBitVec(b)) => {
            if a.width != b.width {
                return Err(VmError::BitVecError(
                    "bitvec comparison width mismatch".into(),
                ));
            }
            let ord = a.words.iter().rev().cmp(b.words.iter().rev());
            Ok(Some(ord))
        }
        (TermData::ValUnit, TermData::ValUnit) => Ok(Some(Ordering::Equal)),
        _ => {
            if left == right {
                Ok(Some(Ordering::Equal))
            } else {
                Ok(None)
            }
        }
    }
}

/// Evaluate `0x51 SCALAR_EQ`.
pub fn eval_scalar_eq(
    pool: &SemanticPool,
    budget: &mut VmBudget,
    left: TermId,
    right: TermId,
) -> VmResult<TermId> {
    let eq = match eval_scalar_cmp(pool, budget, left, right)? {
        Some(Ordering::Equal) => true,
        Some(_) => false,
        None => match (pool.view(left), pool.view(right)) {
            // NaN != NaN for IEEE floats.
            (TermData::ValFloat16(_), TermData::ValFloat16(_))
            | (TermData::ValBFloat16(_), TermData::ValBFloat16(_))
            | (TermData::ValFloat32(_), TermData::ValFloat32(_))
            | (TermData::ValFloat64(_), TermData::ValFloat64(_)) => false,
            _ => left == right,
        },
    };
    Ok(if eq {
        TermId::VAL_TRUE
    } else {
        TermId::VAL_FALSE
    })
}

/// Evaluate `0x75 TYPE_EQUAL` and `0x52 TEMPLATE_EQ`.
///
/// Crucially:
/// - `SemanticPool` canonical interning guarantees `TermId` equality IS exact structural
///   type/identity equality (with unexpanded `NormalForm` heads so `Identity<T> != T`!).
/// - `RuntimeGlobal(DefaultAllocator)` vs `Hole(0, Runtime)` have distinct `TermId`s,
///   supporting `Id<allocator> == Id<DefaultAllocator.default>` for `DecideAllocErr`!
#[inline]
pub fn eval_type_equal(left: TermId, right: TermId) -> TermId {
    if left == right {
        TermId::VAL_TRUE
    } else {
        TermId::VAL_FALSE
    }
}

/// Evaluate `0x57 BIT_EQ`.
pub fn eval_bit_eq(pool: &SemanticPool, left: TermId, right: TermId) -> VmResult<TermId> {
    match (pool.view(left), pool.view(right)) {
        (TermData::ValBitVec(a), TermData::ValBitVec(b)) => {
            if a.width != b.width {
                return Err(VmError::BitVecError("BitEq width mismatch".into()));
            }
            Ok(if a.words == b.words {
                TermId::VAL_TRUE
            } else {
                TermId::VAL_FALSE
            })
        }
        _ => Ok(if left == right {
            TermId::VAL_TRUE
        } else {
            TermId::VAL_FALSE
        }),
    }
}

// ============================================================================
// Pending Literals & Unary Conversions (`0x0C`, `0x5B`)
// ============================================================================

/// Convert an IEEE-754 binary16 (`f16`) bit pattern losslessly to `f64`.
#[inline]
pub(crate) fn f16_bits_to_f64(bits: u16) -> f64 {
    let sign = u64::from(bits >> 15) << 63;
    let exp = ((bits >> 10) & 0x1F) as u32;
    let frac = u64::from(bits & 0x03FF);
    if exp == 0 {
        if frac == 0 {
            return f64::from_bits(sign);
        }
        let msb = 31 - (frac as u32).leading_zeros();
        let exp64 = (1023 + msb as i32 - 24) as u64;
        let frac64 = ((frac << (10 - msb)) & 0x03FF) << 42;
        return f64::from_bits(sign | (exp64 << 52) | frac64);
    }
    if exp == 31 {
        if frac == 0 {
            return f64::from_bits(sign | (0x7FFu64 << 52));
        }
        return f64::from_bits(sign | (0x7FFu64 << 52) | (1u64 << 51) | (frac << 42));
    }
    let exp64 = u64::from(exp) + (1023 - 15);
    f64::from_bits(sign | (exp64 << 52) | (frac << 42))
}

/// Convert an IEEE-754 `bf16` bit pattern losslessly to `f64`.
#[inline]
pub(crate) fn bf16_bits_to_f64(bits: u16) -> f64 {
    f32::from_bits(u32::from(bits) << 16) as f64
}

fn f64_to_narrow_ieee16(v: f64, exp_bits: u32, frac_bits: u32) -> u16 {
    let bits = v.to_bits();
    let sign = ((bits >> 63) as u16) << 15;
    let exp64 = ((bits >> 52) & 0x7FF) as i32;
    let frac64 = bits & 0x000F_FFFF_FFFF_FFFF;
    let max_exp = (1i32 << exp_bits) - 1;
    let bias = (1i32 << (exp_bits - 1)) - 1;
    if exp64 == 0x7FF {
        if frac64 != 0 {
            return sign | ((max_exp as u16) << frac_bits) | (1u16 << (frac_bits - 1));
        }
        return sign | ((max_exp as u16) << frac_bits);
    }
    if exp64 == 0 {
        return sign;
    }
    let target_exp = (exp64 - 1023) + bias;
    if target_exp >= max_exp {
        return sign | ((max_exp as u16) << frac_bits);
    }
    if target_exp > 0 {
        let shift = 52 - frac_bits;
        let trunc = frac64 >> shift;
        let rem = frac64 & ((1u64 << shift) - 1);
        let half = 1u64 << (shift - 1);
        let round_up = rem > half || (rem == half && (trunc & 1) == 1);
        let mut out = ((target_exp as u16) << frac_bits) | (trunc as u16);
        if round_up {
            out = out.wrapping_add(1);
        }
        return sign | out;
    }
    let shift_sub = (1 - target_exp) as u32;
    let total_shift = (52 - frac_bits) + shift_sub;
    if total_shift > 53 {
        return sign;
    }
    let sig = (1u64 << 52) | frac64;
    let trunc = sig >> total_shift;
    let rem = sig & ((1u64 << total_shift) - 1);
    let half = 1u64 << (total_shift - 1);
    let round_up = rem > half || (rem == half && (trunc & 1) == 1);
    let mut out = trunc as u16;
    if round_up {
        out = out.wrapping_add(1);
    }
    sign | out
}

/// Round an `f64` directly to IEEE-754 binary16 (`f16`) bits with round-to-nearest-even.
#[inline]
pub(crate) fn f64_to_f16_bits(v: f64) -> u16 {
    f64_to_narrow_ieee16(v, 5, 10)
}

/// Round an `f64` directly to `bf16` bits with round-to-nearest-even.
#[inline]
pub(crate) fn f64_to_bf16_bits(v: f64) -> u16 {
    f64_to_narrow_ieee16(v, 8, 7)
}

/// Materialize `0x0C LIT_PENDING_NUM` using exact `comptime_runtime` parsing.
pub fn eval_pending_num(
    pool: &SemanticPool,
    tid: ThreadId,
    budget: &mut VmBudget,
    is_float: bool,
    negative: bool,
    spelling: SymId,
    target_ty: TermId,
) -> VmResult<TermId> {
    let text = pool.sym_str(spelling);
    if !is_float {
        let mut int = budget.with_runtime_budget(|b| Integer::parse_literal(text, b))?;
        if negative {
            int = int.negated();
        }
        if let TermData::Primitive(Primitive::BitVec(w)) = pool.view(target_ty) {
            let bv = budget.with_runtime_budget(|b| int.to_bitvec(w as usize, b))?;
            return Ok(bitvec_to_term(pool, tid, &bv));
        }
        return Ok(integer_to_term(pool, tid, &int));
    }
    let lit = budget.with_runtime_budget(|b| DecimalLiteral::parse(text, b))?;
    let lit = if negative { lit.negated() } else { lit };
    match pool.view(target_ty) {
        TermData::Primitive(Primitive::F16) => {
            let bits = budget.with_runtime_budget(|b| lit.to_f16_bits(b))?;
            Ok(pool.intern_term(tid, &TermKey::ValFloat16(bits)))
        }
        TermData::Primitive(Primitive::Bf16) => {
            let bits = budget.with_runtime_budget(|b| lit.to_bf16_bits(b))?;
            Ok(pool.intern_term(tid, &TermKey::ValBFloat16(bits)))
        }
        TermData::Primitive(Primitive::F32) => {
            let bits = budget.with_runtime_budget(|b| lit.to_f32_bits(b))?;
            Ok(pool.intern_term(tid, &TermKey::ValFloat32(bits)))
        }
        TermData::Primitive(Primitive::F64) => {
            let bits = budget.with_runtime_budget(|b| lit.to_f64_bits(b))?;
            Ok(pool.intern_term(tid, &TermKey::ValFloat64(bits)))
        }
        _ => {
            let dec = budget.with_runtime_budget(|b| lit.exact_value(b))?;
            Ok(decimal_to_term(pool, tid, &dec))
        }
    }
}

/// Convert a signed or unsigned `Integer` into its exact `width`-bit two's-complement `BitVec`.
fn int_to_twos_complement_bitvec(
    int: &Integer,
    width: usize,
    budget: &mut VmBudget,
) -> VmResult<BitVec> {
    if !int.is_negative() {
        return Ok(budget.with_runtime_budget(|b| int.to_bitvec(width, b))?);
    }
    if width == 0 {
        return Err(VmError::BitVecError(
            "negative integer cannot fit in BitVec<0>".into(),
        ));
    }
    let power_of_two = |exp: usize| -> Integer {
        let word_idx = exp / 32;
        let bit_idx = exp % 32;
        let mut limbs = vec![0u32; word_idx + 1];
        limbs[word_idx] = 1u32 << bit_idx;
        Integer::from_sign_and_limbs(false, limbs)
    };
    let min_signed = power_of_two(width - 1).negated();
    if int < &min_signed {
        return Err(VmError::BitVecError(format!(
            "negative integer out of signed range for BitVec<{width}>"
        )));
    }
    let modulus = power_of_two(width);
    let twos = budget.with_runtime_budget(|b| modulus.add(int, b))?;
    Ok(budget.with_runtime_budget(|b| twos.to_bitvec(width, b))?)
}

/// Evaluate `0x5B UNARY_CONV`.
#[allow(clippy::too_many_arguments)]
pub fn eval_unary_conv(
    pool: &SemanticPool,
    tid: ThreadId,
    target: TargetData,
    budget: &mut VmBudget,
    target_sensitive: &mut bool,
    op: UnaryConvOp,
    operand: TermId,
    result_ty: TermId,
) -> VmResult<TermId> {
    budget.charge(1)?;
    if let Some(dst) = cast_format(pool, op, result_ty)
        && let Some((src, bits)) = term_float_bits(pool, operand)
    {
        let result = src.convert(bits, dst);
        let key = match dst {
            IeeeFormat::F16 => TermKey::ValFloat16(result as u16),
            IeeeFormat::Bf16 => TermKey::ValBFloat16(result as u16),
            IeeeFormat::F32 => TermKey::ValFloat32(result as u32),
            IeeeFormat::F64 => TermKey::ValFloat64(result),
        };
        return Ok(pool.intern_term(tid, &key));
    }
    match op {
        UnaryConvOp::Snapshot => Ok(operand),
        UnaryConvOp::NewtypeConvert => match pool.view(operand) {
            TermData::ValNominal {
                variant: None,
                fields,
                ..
            } if fields.len() == 1 && !matches!(pool.view(result_ty), TermData::Nominal { .. }) => {
                Ok(fields[0])
            }
            _ if matches!(pool.view(result_ty), TermData::Nominal { .. }) => Ok(pool.intern_term(
                tid,
                &TermKey::ValNominal {
                    ty: result_ty,
                    variant: None,
                    fields: &[operand],
                },
            )),
            _ => Ok(operand),
        },
        UnaryConvOp::BitConvert | UnaryConvOp::TakeBits => match pool.view(result_ty) {
            TermData::Primitive(Primitive::BitVec(width)) => match pool.view(operand) {
                TermData::ValBitVec(bv) => {
                    let rt_bv = budget.with_runtime_budget(|b| {
                        BitVec::from_words(bv.width as usize, &bv.words, b)
                    })?;
                    let widened = budget.with_runtime_budget(|b| rt_bv.widen(width as usize, b))?;
                    Ok(bitvec_to_term(pool, tid, &widened))
                }
                TermData::ValInt(_) => {
                    let int = term_to_integer(pool, operand)?;
                    let bv = int_to_twos_complement_bitvec(&int, width as usize, budget)?;
                    Ok(bitvec_to_term(pool, tid, &bv))
                }
                TermData::ValFloat16(bits) => {
                    if width != 16 {
                        return Err(VmError::BitVecError(format!(
                            "BitConvert width mismatch: f16 (16 bits) vs BitVec<{width}>"
                        )));
                    }
                    let bv = budget
                        .with_runtime_budget(|b| BitVec::from_words(16, &[u32::from(bits)], b))?;
                    Ok(bitvec_to_term(pool, tid, &bv))
                }
                TermData::ValBFloat16(bits) => {
                    if width != 16 {
                        return Err(VmError::BitVecError(format!(
                            "BitConvert width mismatch: bf16 (16 bits) vs BitVec<{width}>"
                        )));
                    }
                    let bv = budget
                        .with_runtime_budget(|b| BitVec::from_words(16, &[u32::from(bits)], b))?;
                    Ok(bitvec_to_term(pool, tid, &bv))
                }
                TermData::ValFloat32(bits) => {
                    if width != 32 {
                        return Err(VmError::BitVecError(format!(
                            "BitConvert width mismatch: f32 (32 bits) vs BitVec<{width}>"
                        )));
                    }
                    let bv = budget.with_runtime_budget(|b| BitVec::from_words(32, &[bits], b))?;
                    Ok(bitvec_to_term(pool, tid, &bv))
                }
                TermData::ValFloat64(bits) => {
                    if width != 64 {
                        return Err(VmError::BitVecError(format!(
                            "BitConvert width mismatch: f64 (64 bits) vs BitVec<{width}>"
                        )));
                    }
                    let words = [bits as u32, (bits >> 32) as u32];
                    let bv = budget.with_runtime_budget(|b| BitVec::from_words(64, &words, b))?;
                    Ok(bitvec_to_term(pool, tid, &bv))
                }
                TermData::ValChar(ch) => {
                    if width != 32 {
                        return Err(VmError::BitVecError(format!(
                            "BitConvert width mismatch: char (32 bits) vs BitVec<{width}>"
                        )));
                    }
                    let bv =
                        budget.with_runtime_budget(|b| BitVec::from_words(32, &[ch as u32], b))?;
                    Ok(bitvec_to_term(pool, tid, &bv))
                }
                TermData::ValBool(flag) => {
                    let w = u32::from(flag);
                    let bv = budget
                        .with_runtime_budget(|b| BitVec::from_words(width as usize, &[w], b))?;
                    Ok(bitvec_to_term(pool, tid, &bv))
                }
                other => Err(VmError::TypeMismatch {
                    expected: "BitVec/integer/float/char/bool",
                    detail: format!("BitConvert to BitVec<{width}> from {other:?}"),
                }),
            },
            TermData::Primitive(p) => {
                if let TermData::ValBitVec(bv) = pool.view(operand) {
                    let w0 = bv.words.first().copied().unwrap_or(0);
                    let w1 = bv.words.get(1).copied().unwrap_or(0);
                    let raw64 = u64::from(w0) | (u64::from(w1) << 32);
                    match p {
                        Primitive::F16 => {
                            if bv.width != 16 {
                                return Err(VmError::BitVecError(format!(
                                    "BitConvert width mismatch: {} vs 16",
                                    bv.width
                                )));
                            }
                            return Ok(pool.intern_term(tid, &TermKey::ValFloat16(w0 as u16)));
                        }
                        Primitive::Bf16 => {
                            if bv.width != 16 {
                                return Err(VmError::BitVecError(format!(
                                    "BitConvert width mismatch: {} vs 16",
                                    bv.width
                                )));
                            }
                            return Ok(pool.intern_term(tid, &TermKey::ValBFloat16(w0 as u16)));
                        }
                        Primitive::F32 => {
                            if bv.width != 32 {
                                return Err(VmError::BitVecError(format!(
                                    "BitConvert width mismatch: {} vs 32",
                                    bv.width
                                )));
                            }
                            return Ok(pool.intern_term(tid, &TermKey::ValFloat32(w0)));
                        }
                        Primitive::F64 => {
                            if bv.width != 64 {
                                return Err(VmError::BitVecError(format!(
                                    "BitConvert width mismatch: {} vs 64",
                                    bv.width
                                )));
                            }
                            return Ok(pool.intern_term(tid, &TermKey::ValFloat64(raw64)));
                        }
                        Primitive::Bool => {
                            if bv.width != 1 {
                                return Err(VmError::BitVecError(format!(
                                    "BitConvert width mismatch: {} vs 1",
                                    bv.width
                                )));
                            }
                            return Ok(pool.intern_term(tid, &TermKey::ValBool((w0 & 1) != 0)));
                        }
                        Primitive::Char => {
                            if bv.width != 32 {
                                return Err(VmError::BitVecError(format!(
                                    "BitConvert width mismatch: {} vs 32",
                                    bv.width
                                )));
                            }
                            let ch = char::from_u32(w0).ok_or(VmError::IntegerOverflow)?;
                            return Ok(pool.intern_term(tid, &TermKey::ValChar(ch)));
                        }
                        Primitive::Integer => {
                            let rt_bv = budget.with_runtime_budget(|b| {
                                BitVec::from_words(bv.width as usize, &bv.words, b)
                            })?;
                            let int =
                                budget.with_runtime_budget(|b| Integer::from_bitvec(&rt_bv, b))?;
                            return Ok(integer_to_term(pool, tid, &int));
                        }
                        _ => {}
                    }
                    if let Some((signed, width)) =
                        integer_layout_for_ty(pool, result_ty, target, target_sensitive)
                    {
                        if bv.width != width {
                            return Err(VmError::BitVecError(format!(
                                "BitConvert width mismatch: {} vs {width}",
                                bv.width
                            )));
                        }
                        let mut bits = 0u128;
                        for (i, &w) in bv.words.iter().take(4).enumerate() {
                            bits |= u128::from(w) << (i * 32);
                        }
                        let m = MachineInteger::from_bits(bits, width as u16, signed)?;
                        return Ok(machine_int_to_term(pool, tid, m));
                    }
                }
                Ok(operand)
            }
            _ => Ok(operand),
        },
        UnaryConvOp::IntegerRepresentation
        | UnaryConvOp::ComptimeIntegerConvert
        | UnaryConvOp::PrimitiveConvert => {
            if let TermData::ValBitVec(ref bv) = pool.view(operand) {
                let w0 = bv.words.first().copied().unwrap_or(0);
                let w1 = bv.words.get(1).copied().unwrap_or(0);
                let w2 = bv.words.get(2).copied().unwrap_or(0);
                let w3 = bv.words.get(3).copied().unwrap_or(0);
                let raw64 = u64::from(w0) | (u64::from(w1) << 32);
                match pool.view(result_ty) {
                    TermData::Primitive(Primitive::F16) => {
                        return Ok(pool.intern_term(tid, &TermKey::ValFloat16(w0 as u16)));
                    }
                    TermData::Primitive(Primitive::Bf16) => {
                        return Ok(pool.intern_term(tid, &TermKey::ValBFloat16(w0 as u16)));
                    }
                    TermData::Primitive(Primitive::F32) => {
                        return Ok(pool.intern_term(tid, &TermKey::ValFloat32(w0)));
                    }
                    TermData::Primitive(Primitive::F64) => {
                        return Ok(pool.intern_term(tid, &TermKey::ValFloat64(raw64)));
                    }
                    TermData::Primitive(Primitive::Bool) => {
                        return Ok(pool.intern_term(tid, &TermKey::ValBool((w0 & 1) != 0)));
                    }
                    TermData::Primitive(Primitive::Integer) => {
                        let rt_bv = budget.with_runtime_budget(|b| {
                            BitVec::from_words(bv.width as usize, &bv.words, b)
                        })?;
                        let int =
                            budget.with_runtime_budget(|b| Integer::from_bitvec(&rt_bv, b))?;
                        return Ok(integer_to_term(pool, tid, &int));
                    }
                    _ => {
                        if let Some((signed, width)) =
                            integer_layout_for_ty(pool, result_ty, target, target_sensitive)
                        {
                            let hi64 = u64::from(w2) | (u64::from(w3) << 32);
                            let raw128 = u128::from(raw64) | (u128::from(hi64) << 64);
                            let m = MachineInteger::from_bits(raw128, width as u16, signed)?;
                            return Ok(machine_int_to_term(pool, tid, m));
                        }
                    }
                }
            }
            if let Some((signed, width)) =
                integer_layout_for_ty(pool, result_ty, target, target_sensitive)
            {
                let m = if op == UnaryConvOp::PrimitiveConvert {
                    primitive_to_machine_int(pool, budget, operand, signed, width)?
                } else {
                    to_machine_int(pool, operand, signed, width)?
                };
                return Ok(machine_int_to_term(pool, tid, m));
            }
            match pool.view(result_ty) {
                TermData::Primitive(Primitive::Integer) => {
                    let int = term_to_integer(pool, operand)?;
                    Ok(integer_to_term(pool, tid, &int))
                }
                TermData::Primitive(Primitive::F16) => {
                    let dec = to_decimal_for_conv(pool, operand, budget)?;
                    let bits = budget.with_runtime_budget(|b| dec.to_f16_bits(b))?;
                    Ok(pool.intern_term(tid, &TermKey::ValFloat16(bits)))
                }
                TermData::Primitive(Primitive::Bf16) => {
                    let dec = to_decimal_for_conv(pool, operand, budget)?;
                    let bits = budget.with_runtime_budget(|b| dec.to_bf16_bits(b))?;
                    Ok(pool.intern_term(tid, &TermKey::ValBFloat16(bits)))
                }
                TermData::Primitive(Primitive::F32) => {
                    let dec = to_decimal_for_conv(pool, operand, budget)?;
                    let bits = budget.with_runtime_budget(|b| dec.to_f32_bits(b))?;
                    Ok(pool.intern_term(tid, &TermKey::ValFloat32(bits)))
                }
                TermData::Primitive(Primitive::F64) => {
                    let dec = to_decimal_for_conv(pool, operand, budget)?;
                    let bits = budget.with_runtime_budget(|b| dec.to_f64_bits(b))?;
                    Ok(pool.intern_term(tid, &TermKey::ValFloat64(bits)))
                }
                TermData::Primitive(Primitive::Char) => {
                    let int = term_to_integer(pool, operand)?;
                    let code = int
                        .to_u128()
                        .ok()
                        .and_then(|v| u32::try_from(v).ok())
                        .and_then(char::from_u32)
                        .ok_or(VmError::IntegerOverflow)?;
                    Ok(pool.intern_term(tid, &TermKey::ValChar(code)))
                }
                TermData::Primitive(Primitive::Str) => {
                    if let TermData::ValSymbol(sym) = pool.view(operand) {
                        return Ok(pool.intern_term(tid, &TermKey::ValString(sym)));
                    }
                    Ok(operand)
                }
                _ => Ok(operand),
            }
        }
        UnaryConvOp::ComptimeFloatConvert => {
            let dec = to_decimal_for_conv(pool, operand, budget)?;
            match pool.view(result_ty) {
                TermData::Primitive(Primitive::F16) => {
                    let bits = budget.with_runtime_budget(|b| dec.to_f16_bits(b))?;
                    Ok(pool.intern_term(tid, &TermKey::ValFloat16(bits)))
                }
                TermData::Primitive(Primitive::Bf16) => {
                    let bits = budget.with_runtime_budget(|b| dec.to_bf16_bits(b))?;
                    Ok(pool.intern_term(tid, &TermKey::ValBFloat16(bits)))
                }
                TermData::Primitive(Primitive::F32) => {
                    let bits = budget.with_runtime_budget(|b| dec.to_f32_bits(b))?;
                    Ok(pool.intern_term(tid, &TermKey::ValFloat32(bits)))
                }
                TermData::Primitive(Primitive::F64) => {
                    let bits = budget.with_runtime_budget(|b| dec.to_f64_bits(b))?;
                    Ok(pool.intern_term(tid, &TermKey::ValFloat64(bits)))
                }
                _ => Ok(decimal_to_term(pool, tid, &dec)),
            }
        }
        UnaryConvOp::TryIntegerConvert => {
            let TermData::Optional(inner_ty) = pool.view(result_ty) else {
                return eval_unary_conv(
                    pool,
                    tid,
                    target,
                    budget,
                    target_sensitive,
                    UnaryConvOp::ComptimeIntegerConvert,
                    operand,
                    result_ty,
                );
            };
            let converted = if let Some((signed, width)) =
                integer_layout_for_ty(pool, inner_ty, target, target_sensitive)
            {
                to_machine_int(pool, operand, signed, width)
                    .ok()
                    .map(|m| machine_int_to_term(pool, tid, m))
            } else {
                Some(operand)
            };
            Ok(pool.intern_term(
                tid,
                &TermKey::ValOptional {
                    ty: result_ty,
                    value: converted,
                },
            ))
        }
    }
}

pub(crate) fn cast_format(pool: &SemanticPool, op: UnaryConvOp, ty: TermId) -> Option<IeeeFormat> {
    if !matches!(
        op,
        UnaryConvOp::PrimitiveConvert | UnaryConvOp::ComptimeFloatConvert
    ) {
        return None;
    }
    Some(match pool.view(ty) {
        TermData::Primitive(Primitive::F16) => IeeeFormat::F16,
        TermData::Primitive(Primitive::Bf16) => IeeeFormat::Bf16,
        TermData::Primitive(Primitive::F32) => IeeeFormat::F32,
        TermData::Primitive(Primitive::F64) => IeeeFormat::F64,
        _ => return None,
    })
}

pub(crate) fn term_float_bits(pool: &SemanticPool, term: TermId) -> Option<(IeeeFormat, u64)> {
    Some(match pool.view(term) {
        TermData::ValFloat16(bits) => (IeeeFormat::F16, bits.into()),
        TermData::ValBFloat16(bits) => (IeeeFormat::Bf16, bits.into()),
        TermData::ValFloat32(bits) => (IeeeFormat::F32, bits.into()),
        TermData::ValFloat64(bits) => (IeeeFormat::F64, bits),
        _ => return None,
    })
}

fn to_decimal_for_conv(
    pool: &SemanticPool,
    operand: TermId,
    budget: &mut VmBudget,
) -> VmResult<DecimalValue> {
    match pool.view(operand) {
        TermData::ValDecimal(_) => decimal_from_term(pool, operand, budget),
        TermData::ValInt(_) => {
            let int = term_to_integer(pool, operand)?;
            Ok(budget.with_runtime_budget(|b| DecimalValue::from_integer(&int, b))?)
        }
        TermData::ValFloat16(bits) => {
            Ok(budget.with_runtime_budget(|b| Float16Format::Binary16.to_exact(bits, b))?)
        }
        TermData::ValBFloat16(bits) => {
            Ok(budget.with_runtime_budget(|b| Float16Format::BFloat16.to_exact(bits, b))?)
        }
        TermData::ValFloat32(bits) => {
            let f = f32::from_bits(bits);
            if !f.is_finite() {
                return Err(VmError::IntegerOverflow);
            }
            let s = format!("{f:?}");
            Ok(budget.with_runtime_budget(|b| DecimalValue::parse_literal(&s, b))?)
        }
        TermData::ValFloat64(bits) => {
            let f = f64::from_bits(bits);
            if !f.is_finite() {
                return Err(VmError::IntegerOverflow);
            }
            let s = format!("{f:?}");
            Ok(budget.with_runtime_budget(|b| DecimalValue::parse_literal(&s, b))?)
        }
        other => Err(VmError::TypeMismatch {
            expected: "numeric value",
            detail: format!("cannot convert {other:?} to decimal"),
        }),
    }
}

// ============================================================================
// BitVec Operations (`0x5C..=0x62`)
// ============================================================================

pub fn term_to_bitvec(
    pool: &SemanticPool,
    term: TermId,
    budget: &mut VmBudget,
) -> VmResult<BitVec> {
    match pool.view(term) {
        TermData::ValBitVec(bv) => {
            Ok(budget
                .with_runtime_budget(|b| BitVec::from_words(bv.width as usize, &bv.words, b))?)
        }
        other => Err(VmError::TypeMismatch {
            expected: "BitVec",
            detail: format!("got {other:?}"),
        }),
    }
}

pub fn bitvec_to_term(pool: &SemanticPool, tid: ThreadId, bv: &BitVec) -> TermId {
    pool.intern_term(
        tid,
        &TermKey::ValBitVec {
            width: bv.width() as u32,
            words: bv.words(),
        },
    )
}

pub fn eval_bit_index(
    pool: &SemanticPool,
    tid: ThreadId,
    budget: &mut VmBudget,
    val: TermId,
    idx: TermId,
) -> VmResult<TermId> {
    let bv = term_to_bitvec(pool, val, budget)?;
    let index = term_to_usize(pool, idx)?;
    let res = budget.with_runtime_budget(|b| bv.bit(index, b))?;
    Ok(bitvec_to_term(pool, tid, &res))
}

pub fn eval_bit_concat(
    pool: &SemanticPool,
    tid: ThreadId,
    budget: &mut VmBudget,
    left: TermId,
    right: TermId,
) -> VmResult<TermId> {
    let l = term_to_bitvec(pool, left, budget)?;
    let r = term_to_bitvec(pool, right, budget)?;
    let res = budget.with_runtime_budget(|b| l.concat(&r, b))?;
    Ok(bitvec_to_term(pool, tid, &res))
}

pub fn eval_bit_slice(
    pool: &SemanticPool,
    tid: ThreadId,
    budget: &mut VmBudget,
    val: TermId,
    start: u32,
    end: u32,
) -> VmResult<TermId> {
    let bv = term_to_bitvec(pool, val, budget)?;
    let res = budget.with_runtime_budget(|b| bv.slice(start as usize, end as usize, b))?;
    Ok(bitvec_to_term(pool, tid, &res))
}

pub fn eval_bit_window(
    pool: &SemanticPool,
    tid: ThreadId,
    budget: &mut VmBudget,
    val: TermId,
    start: TermId,
    end: TermId,
) -> VmResult<TermId> {
    let s = term_to_usize(pool, start)? as u32;
    let e = term_to_usize(pool, end)? as u32;
    eval_bit_slice(pool, tid, budget, val, s, e)
}

pub fn eval_bit_replace(
    pool: &SemanticPool,
    tid: ThreadId,
    budget: &mut VmBudget,
    base: TermId,
    start: usize,
    rhs: TermId,
) -> VmResult<TermId> {
    let bv = term_to_bitvec(pool, base, budget)?;
    let rhs_bv = term_to_bitvec(pool, rhs, budget)?;
    let updated = budget.with_runtime_budget(|b| bv.replaced(start, &rhs_bv, b))?;
    Ok(bitvec_to_term(pool, tid, &updated))
}

// ============================================================================
// Optional & ErrorResult Operations (`0x12..=0x14`)
// ============================================================================

#[inline]
pub fn eval_optional_present(
    pool: &SemanticPool,
    tid: ThreadId,
    ty: TermId,
    inner: TermId,
) -> TermId {
    pool.intern_term(
        tid,
        &TermKey::ValOptional {
            ty,
            value: Some(inner),
        },
    )
}

#[inline]
pub fn eval_optional_absent(pool: &SemanticPool, tid: ThreadId, ty: TermId) -> TermId {
    pool.intern_term(tid, &TermKey::ValOptional { ty, value: None })
}

/// Evaluate `0x14 ERROR_CONVERT` (`Success`, `Failure`, `Embed`, `Product`), keeping
/// Flurry's error-result semantics strictly distinct from Optionals.
pub fn eval_error_convert(
    pool: &SemanticPool,
    tid: ThreadId,
    conversion: ErrorConversion,
    value: TermId,
    result_ty: TermId,
) -> VmResult<TermId> {
    // If `result_ty` is a collapsed empty-error-row type (not `ErrorResult`), Success/Embed
    // passes the underlying value directly!
    let target_is_err = matches!(
        pool.view(result_ty),
        TermData::ErrorResult { .. } | TermData::DeferredErrorResult { .. }
    );

    match conversion {
        ErrorConversion::Success => {
            if !target_is_err {
                return Ok(value);
            }
            Ok(pool.intern_term(
                tid,
                &TermKey::ValError {
                    ty: result_ty,
                    label: None,
                    value,
                },
            ))
        }
        ErrorConversion::Failure => {
            let err_label = infer_error_label(pool, value, result_ty);
            Ok(pool.intern_term(
                tid,
                &TermKey::ValError {
                    ty: result_ty,
                    label: Some(err_label),
                    value,
                },
            ))
        }
        ErrorConversion::Embed => match pool.view(value) {
            TermData::ValError {
                label,
                value: inner,
                ..
            } => {
                if !target_is_err && label.is_none() {
                    Ok(inner)
                } else {
                    Ok(pool.intern_term(
                        tid,
                        &TermKey::ValError {
                            ty: result_ty,
                            label,
                            value: inner,
                        },
                    ))
                }
            }
            _ => {
                if !target_is_err {
                    Ok(value)
                } else {
                    Ok(pool.intern_term(
                        tid,
                        &TermKey::ValError {
                            ty: result_ty,
                            label: None,
                            value,
                        },
                    ))
                }
            }
        },
        ErrorConversion::Product => match pool.view(value) {
            TermData::ValError {
                label: None,
                value: inner,
                ..
            } => Ok(inner),
            TermData::ValError {
                label: Some(lbl),
                value: inner,
                ..
            } => Ok(pool.intern_term(
                tid,
                &TermKey::ValError {
                    ty: result_ty,
                    label: Some(lbl),
                    value: inner,
                },
            )),
            _ => Ok(value),
        },
    }
}

fn infer_error_label(pool: &SemanticPool, value: TermId, result_ty: TermId) -> TermId {
    match pool.view(value) {
        TermData::ValNominal { ty, .. } => ty,
        TermData::ValError {
            label: Some(lbl), ..
        } => lbl,
        _ => match pool.view(result_ty) {
            TermData::ErrorResult { errors, .. } if errors.len() == 1 => errors[0],
            _ => TermId::ANY_TYPE,
        },
    }
}

// ============================================================================
// Aggregates, Lists, Tuples, Records, Nominals & Field Projection
// ============================================================================

pub fn eval_field_read(
    pool: &SemanticPool,
    value: TermId,
    index: u32,
    expected_decl: Option<DeclId>,
) -> VmResult<TermId> {
    let idx = index as usize;
    if let Some(mut items) = pool.flat_list_elements(value) {
        let len = items.len();
        return items
            .nth(idx)
            .ok_or(VmError::FieldOutOfBounds { index, len });
    }
    match pool.view(value) {
        TermData::ValNominal { ty, fields, .. } => {
            if let Some(exp) = expected_decl {
                if let TermData::Nominal { decl, .. } = pool.view(ty) {
                    if decl != exp {
                        return Err(VmError::FieldOwnerMismatch {
                            expected: Some(exp),
                            found: Some(decl),
                        });
                    }
                }
            }
            fields.get(idx).copied().ok_or(VmError::FieldOutOfBounds {
                index,
                len: fields.len(),
            })
        }
        TermData::ValRecord(entries) => {
            entries
                .get(idx)
                .map(|&(_, v)| v)
                .ok_or(VmError::FieldOutOfBounds {
                    index,
                    len: entries.len(),
                })
        }
        TermData::ValTuple(items) => items.get(idx).copied().ok_or(VmError::FieldOutOfBounds {
            index,
            len: items.len(),
        }),
        TermData::ValListConcat { .. } => {
            let mut flat = Vec::new();
            flatten_list_term(pool, value, &mut flat)?;
            flat.get(idx).copied().ok_or(VmError::FieldOutOfBounds {
                index,
                len: flat.len(),
            })
        }
        other => Err(VmError::TypeMismatch {
            expected: "aggregate with fields",
            detail: format!("Field({index}) on {other:?}"),
        }),
    }
}

pub fn eval_named_field_read(
    pool: &SemanticPool,
    value: TermId,
    name: SymId,
    nominal_field_names: Option<&[SymId]>,
) -> VmResult<TermId> {
    match pool.view(value) {
        TermData::ValRecord(entries) => entries
            .iter()
            .rev()
            .find(|&&(k, _)| k == name)
            .map(|&(_, v)| v)
            .ok_or(VmError::UnknownField(name)),
        TermData::ValNominal { fields, .. } => {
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
            detail: format!("NamedField on {other:?}"),
        }),
    }
}

pub fn eval_type_list_index(
    pool: &SemanticPool,
    list: TermId,
    idx_term: TermId,
) -> VmResult<TermId> {
    let idx = term_to_usize(pool, idx_term)?;
    crate::reflection::list_item_at(pool, list, idx)
}

pub fn eval_list_concat(
    pool: &SemanticPool,
    tid: ThreadId,
    left: TermId,
    right: TermId,
    result_ty: TermId,
) -> VmResult<TermId> {
    if result_ty == TermId::STR {
        let fmt_term = |t: TermId| -> Option<String> {
            if let Ok(int) = term_to_integer(pool, t) {
                return Some(int.to_string());
            }
            match pool.view(t) {
                TermData::ValString(sym) | TermData::ValSymbol(sym) => {
                    Some(pool.sym_str(sym).to_owned())
                }
                TermData::ValBool(b) => Some(b.to_string()),
                TermData::ValChar(c) => Some(c.to_string()),
                _ => None,
            }
        };
        if let (Some(a), Some(b)) = (fmt_term(left), fmt_term(right)) {
            let mut combined = String::with_capacity(a.len() + b.len());
            combined.push_str(&a);
            combined.push_str(&b);
            let sym = pool.intern_sym(tid, &combined);
            return Ok(pool.intern_term(tid, &TermKey::ValString(sym)));
        }
    }
    let mut flat = Vec::new();
    flatten_list_term(pool, left, &mut flat)?;
    flatten_list_term(pool, right, &mut flat)?;
    Ok(pool.intern_term(
        tid,
        &TermKey::ValListConcat {
            ty: result_ty,
            parts: &flat,
        },
    ))
}

// ============================================================================
// Type Constructors & Generic Normal Forms (ZERO Tuple / meta.List Special-Casing!)
// ============================================================================

pub fn eval_type_unary(
    pool: &SemanticPool,
    tid: ThreadId,
    op: TypeUnaryOp,
    operand: TermId,
) -> VmResult<TermId> {
    match op {
        TypeUnaryOp::OptionalType => Ok(pool.intern_term(tid, &TermKey::Optional(operand))),
        TypeUnaryOp::PointerType => Ok(pool.intern_term(tid, &TermKey::Pointer(operand))),
        TypeUnaryOp::BitVecType => {
            let w = term_to_usize(pool, operand)? as u32;
            Ok(pool.intern_term(tid, &TermKey::Primitive(Primitive::BitVec(w))))
        }
    }
}

pub fn eval_function_type(
    pool: &SemanticPool,
    tid: ThreadId,
    comptime: bool,
    comptime_params: &[bool],
    param_tys: &[TermId],
    result_ty: TermId,
) -> TermId {
    let params: SmallVec<[ParamSpec; 8]> = param_tys
        .iter()
        .enumerate()
        .map(|(i, &ty)| {
            let is_ct = comptime_params.get(i).copied().unwrap_or(false);
            let sort = if ty == TermId::TYPE {
                Sort::Type
            } else if is_ct {
                Sort::ComptimeValue
            } else {
                Sort::Runtime
            };
            ParamSpec { ty, sort }
        })
        .collect();
    let fn_ty = pool.intern_term(
        tid,
        &TermKey::Function {
            params: &params,
            result: result_ty,
        },
    );
    if comptime {
        pool.intern_term(tid, &TermKey::ComptimeFunction(fn_ty))
    } else {
        fn_ty
    }
}

/// Construct a generic unexpanded normal-form type (`Identity<T> != T`, no `Tuple` / `meta.List`
/// special-casing!).
#[inline]
pub fn eval_normal_form_type(
    pool: &SemanticPool,
    tid: ThreadId,
    head: DeclId,
    args: &[TermId],
) -> TermId {
    pool.intern_term(
        tid,
        &TermKey::NormalForm {
            head,
            sort: Sort::Type,
            args,
        },
    )
}

// ============================================================================
// Pattern Matching (All 20 `PatView` Variants + Flat `CompactMatchPlan` DAG!)
// ============================================================================

/// Match a closed `TermId` scrutinee against any pattern node in `PatternStoreRef`,
/// collecting bound `(LocalIdx, TermId)` pairs on match (leaving `bindings` untouched on miss).
///
/// Guard & `Then` sub-expressions invoke `eval_expr` so BOTH Tier 0 and Tier 1 share the
/// exact same pattern semantics.
pub fn match_pattern<F>(
    pool: &SemanticPool,
    tid: ThreadId,
    budget: &mut VmBudget,
    patterns: PatternStoreRef<'_>,
    pat_id: PatId,
    scrutinee: TermId,
    bindings: &mut SmallVec<[(body_ir::LocalIdx, TermId); 8]>,
    eval_expr: &mut F,
) -> VmResult<bool>
where
    F: FnMut(body_ir::ExprId, &[(body_ir::LocalIdx, TermId)]) -> VmResult<TermId>,
{
    budget.charge(1)?;
    let mark = bindings.len();
    let matched = match patterns.view(pat_id) {
        PatView::Wild => true,
        PatView::Unit => matches!(pool.view(scrutinee), TermData::ValUnit),
        PatView::OptionalAbsent => {
            matches!(
                pool.view(scrutinee),
                TermData::ValOptional { value: None, .. }
            )
        }
        PatView::OptionalPresent(inner_pat) => match pool.view(scrutinee) {
            TermData::ValOptional {
                value: Some(inner), ..
            } => match_pattern(
                pool, tid, budget, patterns, inner_pat, inner, bindings, eval_expr,
            )?,
            TermData::ValOptional { value: None, .. } => false,
            _ => match_pattern(
                pool, tid, budget, patterns, inner_pat, scrutinee, bindings, eval_expr,
            )?,
        },
        PatView::Binding { local, inner } | PatView::Observe { local, inner } => {
            bindings.push((local, scrutinee));
            if inner.is_none() {
                true
            } else {
                match_pattern(
                    pool, tid, budget, patterns, inner, scrutinee, bindings, eval_expr,
                )?
            }
        }
        PatView::ErrorResult { label, inner } => match pool.view(scrutinee) {
            TermData::ValError {
                label: val_label,
                value,
                ..
            } => {
                let tag_matches = match (label.get(), val_label) {
                    (None, None) => true,
                    (Some(expected), Some(actual)) => {
                        expected == TermId::ANY_TYPE || expected == actual
                    }
                    _ => false,
                };
                if tag_matches {
                    if inner.is_none() {
                        true
                    } else {
                        match_pattern(
                            pool, tid, budget, patterns, inner, value, bindings, eval_expr,
                        )?
                    }
                } else {
                    false
                }
            }
            // Collapsed empty error-row success value matches success branch (`label == NONE`).
            _ if label.is_none() => {
                if inner.is_none() {
                    true
                } else {
                    match_pattern(
                        pool, tid, budget, patterns, inner, scrutinee, bindings, eval_expr,
                    )?
                }
            }
            _ => false,
        },
        PatView::LitInline(lit) => match_inline_lit(pool, lit, scrutinee),
        PatView::LitTerm(lit_term) => {
            eval_scalar_eq(pool, budget, scrutinee, lit_term)? == TermId::VAL_TRUE
        }
        PatView::LitPending {
            is_float,
            negative,
            spelling,
        } => {
            let lit_term = eval_pending_num(
                pool,
                tid,
                budget,
                is_float,
                negative,
                spelling,
                TermId::ANY_TYPE,
            )?;
            eval_scalar_eq(pool, budget, scrutinee, lit_term)? == TermId::VAL_TRUE
        }
        PatView::VariantUnit { declaration, index } => match pool.view(scrutinee) {
            TermData::ValNominal {
                ty,
                variant: Some(v_idx),
                ..
            } => {
                let decl_ok = match pool.view(ty) {
                    TermData::Nominal { decl, .. } => decl == declaration,
                    _ => true,
                };
                decl_ok && v_idx == index
            }
            _ => false,
        },
        PatView::Variant {
            declaration,
            index,
            fields: field_pats,
        } => match pool.view(scrutinee) {
            TermData::ValNominal {
                ty,
                variant: Some(v_idx),
                fields,
            } => {
                let decl_ok = match pool.view(ty) {
                    TermData::Nominal { decl, .. } => decl == declaration,
                    _ => true,
                };
                if !decl_ok || v_idx != index || fields.len() != field_pats.len() {
                    false
                } else {
                    let mut all = true;
                    for (fp, &fv) in field_pats.iter().zip(fields.iter()) {
                        if !match_pattern(pool, tid, budget, patterns, fp, fv, bindings, eval_expr)?
                        {
                            all = false;
                            break;
                        }
                    }
                    all
                }
            }
            _ => false,
        },
        PatView::Record {
            declaration,
            fields: field_pats,
        } => match pool.view(scrutinee) {
            TermData::ValNominal {
                ty,
                variant: None,
                fields,
            } => {
                let decl_ok = match pool.view(ty) {
                    TermData::Nominal { decl, .. } => decl == declaration,
                    _ => true,
                };
                if !decl_ok || fields.len() != field_pats.len() {
                    false
                } else {
                    let mut all = true;
                    for (fp, &fv) in field_pats.iter().zip(fields.iter()) {
                        if !match_pattern(pool, tid, budget, patterns, fp, fv, bindings, eval_expr)?
                        {
                            all = false;
                            break;
                        }
                    }
                    all
                }
            }
            _ => false,
        },
        PatView::AnonRecord(field_pats) => match pool.view(scrutinee) {
            TermData::ValRecord(entries) => {
                let mut all = true;
                for (name, fp) in field_pats.iter() {
                    let Some(&(_, fv)) = entries.iter().rev().find(|&&(k, _)| k == name) else {
                        all = false;
                        break;
                    };
                    if !match_pattern(pool, tid, budget, patterns, fp, fv, bindings, eval_expr)? {
                        all = false;
                        break;
                    }
                }
                all
            }
            _ => false,
        },
        PatView::Tuple(field_pats) => match pool.view(scrutinee) {
            TermData::ValTuple(items) if items.len() == field_pats.len() => {
                let mut all = true;
                for (fp, &fv) in field_pats.iter().zip(items.iter()) {
                    if !match_pattern(pool, tid, budget, patterns, fp, fv, bindings, eval_expr)? {
                        all = false;
                        break;
                    }
                }
                all
            }
            TermData::ValNominal {
                variant: None,
                fields,
                ..
            } if fields.len() == field_pats.len() => {
                let mut all = true;
                for (fp, &fv) in field_pats.iter().zip(fields.iter()) {
                    if !match_pattern(pool, tid, budget, patterns, fp, fv, bindings, eval_expr)? {
                        all = false;
                        break;
                    }
                }
                all
            }
            _ => false,
        },
        PatView::TypeTuple(field_pats) => {
            let items: Option<SmallVec<[TermId; 8]>> = match pool.view(scrutinee) {
                TermData::Tuple(it) if it.len() == field_pats.len() => {
                    Some(it.into_iter().collect())
                }
                TermData::ValListConcat { parts, .. } if parts.len() == field_pats.len() => {
                    Some(parts.into_iter().collect())
                }
                TermData::ValTuple(it) if it.len() == field_pats.len() => {
                    Some(it.into_iter().collect())
                }
                TermData::ValNominal {
                    variant: None,
                    fields,
                    ..
                } if fields.len() == field_pats.len() => Some(fields.into_iter().collect()),
                _ => None,
            };
            if let Some(items) = items {
                let mut all = true;
                for (fp, fv) in field_pats.iter().zip(items.into_iter()) {
                    if !match_pattern(pool, tid, budget, patterns, fp, fv, bindings, eval_expr)? {
                        all = false;
                        break;
                    }
                }
                all
            } else {
                false
            }
        }
        PatView::NominalType {
            declaration,
            fields: arg_pats,
        } => match pool.view(scrutinee) {
            TermData::Nominal { decl, args }
                if decl == declaration && args.len() == arg_pats.len() =>
            {
                let mut all = true;
                for (ap, &av) in arg_pats.iter().zip(args.iter()) {
                    if !match_pattern(pool, tid, budget, patterns, ap, av, bindings, eval_expr)? {
                        all = false;
                        break;
                    }
                }
                all
            }
            _ => false,
        },
        PatView::NormalForm {
            head,
            arguments: arg_pats,
        } => match pool.view(scrutinee) {
            TermData::NormalForm {
                head: s_head, args, ..
            } if s_head == head && args.len() == arg_pats.len() => {
                let mut all = true;
                for (ap, &av) in arg_pats.iter().zip(args.iter()) {
                    if !match_pattern(pool, tid, budget, patterns, ap, av, bindings, eval_expr)? {
                        all = false;
                        break;
                    }
                }
                all
            }
            _ => false,
        },
        PatView::Or(alts) => {
            let mut matched_any = false;
            for alt in alts.iter() {
                if match_pattern(
                    pool, tid, budget, patterns, alt, scrutinee, bindings, eval_expr,
                )? {
                    matched_any = true;
                    break;
                }
            }
            matched_any
        }
        PatView::Guard { pattern, condition } => {
            if match_pattern(
                pool, tid, budget, patterns, pattern, scrutinee, bindings, eval_expr,
            )? {
                let cond_val = eval_expr(condition, bindings)?;
                cond_val == TermId::VAL_TRUE
            } else {
                false
            }
        }
        PatView::Then { first, value, next } => {
            if match_pattern(
                pool, tid, budget, patterns, first, scrutinee, bindings, eval_expr,
            )? {
                let next_val = eval_expr(value, bindings)?;
                match_pattern(
                    pool, tid, budget, patterns, next, next_val, bindings, eval_expr,
                )?
            } else {
                false
            }
        }
        PatView::Remap {
            pattern,
            bindings: remap_pairs,
        } => {
            let sub_start = bindings.len();
            if match_pattern(
                pool, tid, budget, patterns, pattern, scrutinee, bindings, eval_expr,
            )? {
                for (from, to) in remap_pairs.iter() {
                    if let Some(&(_, v)) = bindings[sub_start..]
                        .iter()
                        .rev()
                        .find(|&&(l, _)| l == from)
                    {
                        bindings.push((to, v));
                    }
                }
                true
            } else {
                false
            }
        }
        PatView::CodeEvidence(_) | PatView::Unknown(..) => false,
    };

    if !matched {
        bindings.truncate(mark);
    }
    Ok(matched)
}

fn match_inline_lit(pool: &SemanticPool, lit: PatInlineLit, scrutinee: TermId) -> bool {
    match (lit, pool.view(scrutinee)) {
        (PatInlineLit::Bool(a), TermData::ValBool(b)) => a == b,
        (PatInlineLit::Char(a), TermData::ValChar(b)) => a == b,
        (PatInlineLit::Float16(a), TermData::ValFloat16(b)) => {
            Float16Format::Binary16.compare(a, b) == Some(Ordering::Equal)
        }
        (PatInlineLit::BFloat16(a), TermData::ValBFloat16(b)) => {
            Float16Format::BFloat16.compare(a, b) == Some(Ordering::Equal)
        }
        (PatInlineLit::Float32(a), TermData::ValFloat32(b)) => {
            f32::from_bits(a) == f32::from_bits(b)
        }
        (PatInlineLit::I32(a), TermData::ValInt(big)) => big.to_i32() == Some(a),
        (PatInlineLit::U32(a), TermData::ValInt(big)) => big.to_u64() == Some(u64::from(a)),
        _ => false,
    }
}

/// Select a candidate arm for an unguarded match. A plan carries names,
/// not lexical local indices. PatternStore owns all binding and guard work.
/// Return None when a decision needs the sequential pattern interpreter.
pub(crate) fn eval_match_plan_dag<H: crate::world::ComptimeHost + ?Sized>(
    host: &mut H,
    staged: &crate::synth::StagedSynthDefs,
    budget: &mut VmBudget,
    plan: CompactMatchPlanRef<'_>,
    scrutinee: TermId,
) -> VmResult<Option<u32>> {
    let tid = host.tid();
    let mut node_idx = plan.dag_root;
    loop {
        budget.charge(1)?;
        match plan.node_view(node_idx) {
            CompactDagNodeView::Fail | CompactDagNodeView::GuardCheck { .. } => return Ok(None),
            CompactDagNodeView::Leaf { arm_index, .. } => return Ok(Some(arm_index)),
            CompactDagNodeView::Bind { next, .. } => node_idx = next,
            CompactDagNodeView::Switch { place_extra, kind } => {
                let Some(val) =
                    project_dag_place(host, staged, budget, plan, place_extra, scrutinee)?
                else {
                    return Ok(None);
                };
                let pool = host.pool();
                let next = match kind {
                    CompactSwitchView::Bool { on_false, on_true } => match pool.view(val) {
                        TermData::ValBool(true) => Some(on_true),
                        TermData::ValBool(false) => Some(on_false),
                        _ => None,
                    },
                    CompactSwitchView::Optional {
                        on_null,
                        on_present,
                    } => match pool.view(val) {
                        TermData::ValOptional { value: Some(_), .. } => Some(on_present),
                        TermData::ValOptional { value: None, .. } => Some(on_null),
                        _ => None,
                    },
                    CompactSwitchView::Error {
                        on_ok, default_err, ..
                    } => match pool.view(val) {
                        TermData::ValError { label: None, .. } => Some(on_ok),
                        TermData::ValError {
                            label: Some(lbl), ..
                        } => {
                            let lbl_sym = match pool.view(lbl) {
                                TermData::ValSymbol(s) => Some(s),
                                _ => None,
                            };
                            let mut found = None;
                            if let (Some(sym), Some(cases)) = (lbl_sym, kind.error_cases()) {
                                for (case_sym, target) in cases {
                                    if case_sym == sym {
                                        found = Some(target);
                                        break;
                                    }
                                }
                            }
                            found.or(default_err)
                        }
                        _ => Some(on_ok),
                    },
                    CompactSwitchView::Enum { default, .. } => match pool.view(val) {
                        TermData::ValNominal {
                            ty,
                            variant: Some(v_idx),
                            ..
                        } => {
                            let TermData::Nominal { decl, .. } = pool.view(ty) else {
                                return Ok(None);
                            };
                            let Some(cases) = kind.enum_cases() else {
                                return Ok(None);
                            };
                            let name = if cases
                                .clone()
                                .any(|(tag, _)| matches!(tag, CompactVariantTag::Named(_)))
                            {
                                let variants =
                                    crate::reflection::resolve_enum_variants(host, staged, decl)?;
                                let Some(variant) = variants.get(v_idx as usize) else {
                                    return Ok(None);
                                };
                                Some(variant.name)
                            } else {
                                None
                            };
                            let mut found = None;
                            for (tag, target) in cases {
                                let hit = match tag {
                                    CompactVariantTag::Discrete(d) => d == i128::from(v_idx),
                                    CompactVariantTag::Named(sym) => {
                                        let Some(actual) = name else { return Ok(None) };
                                        let pool = host.pool();
                                        if let Some((owner, member)) =
                                            pool.sym_str(sym).rsplit_once('.')
                                        {
                                            let Some(path) = host.decl_path(decl) else {
                                                return Ok(None);
                                            };
                                            if path != owner
                                                && path.rsplit('.').next() != Some(owner)
                                            {
                                                return Ok(None);
                                            }
                                            member == pool.sym_str(actual)
                                        } else {
                                            sym == actual
                                        }
                                    }
                                };
                                if hit {
                                    found = Some(target);
                                    break;
                                }
                            }
                            found.or(default)
                        }
                        _ => None,
                    },
                    CompactSwitchView::Int {
                        cases_raw, default, ..
                    } => {
                        let int = term_to_integer(pool, val)?;
                        let mut found = None;
                        for chunk in cases_raw.chunks_exact(15) {
                            let lo_ok = if chunk[0] == 0 {
                                true
                            } else {
                                let lo = decode_compact_finite_int(&chunk[1..7]);
                                int >= lo
                            };
                            let hi_ok = if chunk[7] == 0 {
                                true
                            } else {
                                let hi = decode_compact_finite_int(&chunk[8..14]);
                                int <= hi
                            };
                            if lo_ok && hi_ok {
                                found = Some(chunk[14]);
                                break;
                            }
                        }
                        found.or(default)
                    }
                    CompactSwitchView::Char { default, .. } => match pool.view(val) {
                        TermData::ValChar(ch) => {
                            let mut found = None;
                            if let Some(cases) = kind.char_cases() {
                                for c in cases {
                                    if ch >= c.lo && ch <= c.hi {
                                        found = Some(c.target);
                                        break;
                                    }
                                }
                            }
                            found.or(default)
                        }
                        _ => default,
                    },
                    CompactSwitchView::ListLen { default, .. } => {
                        let mut flat = Vec::new();
                        flatten_list_term(pool, val, &mut flat)?;
                        let len = flat.len() as u32;
                        let mut found = None;
                        if let Some(cases) = kind.list_len_cases() {
                            for c in cases {
                                let hi_ok = c.max_inclusive.is_none_or(|m| len <= m);
                                if len >= c.min && hi_ok {
                                    found = Some(c.target);
                                    break;
                                }
                            }
                        }
                        found.or(default)
                    }
                    CompactSwitchView::BitSlice {
                        lo, hi, default, ..
                    } => {
                        let slice_term = eval_bit_slice(pool, tid, budget, val, lo, hi)?;
                        let TermData::ValBitVec(bv) = pool.view(slice_term) else {
                            return Ok(None);
                        };
                        let mut found = None;
                        if let Some(cases) = kind.bit_slice_cases() {
                            for c in cases {
                                let ge_lo = cmp_u32_le(&bv.words, c.lo_words_u32) != Ordering::Less;
                                let le_hi =
                                    cmp_u32_le(&bv.words, c.hi_words_u32) != Ordering::Greater;
                                if ge_lo && le_hi {
                                    found = Some(c.target);
                                    break;
                                }
                            }
                        }
                        found.or(default)
                    }
                    CompactSwitchView::Case { .. } => None,
                    CompactSwitchView::Unknown(_) => None,
                };
                match next {
                    Some(n) => node_idx = n,
                    None => return Ok(None),
                }
            }
            CompactDagNodeView::Unknown(_) => return Ok(None),
        }
    }
}

fn project_dag_place<H: crate::world::ComptimeHost + ?Sized>(
    host: &mut H,
    staged: &crate::synth::StagedSynthDefs,
    budget: &mut VmBudget,
    plan: CompactMatchPlanRef<'_>,
    place_extra: body_ir::ExtraIdx,
    mut cur: TermId,
) -> VmResult<Option<TermId>> {
    let tid = host.tid();
    for step in plan.place_steps(place_extra) {
        let pool = host.pool();
        cur = match step {
            CompactPlaceStep::TupleField(idx) => eval_field_read(pool, cur, idx, None)?,
            CompactPlaceStep::RecordField(field)
            | CompactPlaceStep::VariantRecordField { field, .. } => match pool.view(cur) {
                TermData::ValNominal { ty, variant, .. } => {
                    let names: SmallVec<[SymId; 8]> = if let Some(index) = variant {
                        let TermData::Nominal { decl, .. } = pool.view(ty) else {
                            return Ok(None);
                        };
                        let variants =
                            crate::reflection::resolve_enum_variants(host, staged, decl)?;
                        let Some(variant) = variants.get(index as usize) else {
                            return Ok(None);
                        };
                        variant.fields.iter().map(|f| f.name).collect()
                    } else {
                        crate::reflection::nominal_or_record_fields(host, staged, ty)?
                            .into_iter()
                            .map(|f| f.name)
                            .collect()
                    };
                    eval_named_field_read(host.pool(), cur, field, Some(&names))?
                }
                _ => eval_named_field_read(pool, cur, field, None)?,
            },
            CompactPlaceStep::OptionalInner => match pool.view(cur) {
                TermData::ValOptional { value: Some(v), .. } => v,
                _ => return Err(VmError::NonExhaustiveMatch),
            },
            CompactPlaceStep::ErrorOkInner => match pool.view(cur) {
                TermData::ValError {
                    label: None, value, ..
                } => value,
                TermData::ValError { label: Some(_), .. } => {
                    return Err(VmError::NonExhaustiveMatch);
                }
                _ => cur,
            },
            CompactPlaceStep::ErrorErrInner => match pool.view(cur) {
                TermData::ValError {
                    label: Some(_),
                    value,
                    ..
                } => value,
                _ => return Err(VmError::NonExhaustiveMatch),
            },
            CompactPlaceStep::VariantTupleField { index, .. } => {
                eval_field_read(pool, cur, index, None)?
            }
            CompactPlaceStep::ListElem(idx) => {
                let mut flat = Vec::new();
                flatten_list_term(pool, cur, &mut flat)?;
                flat.get(idx as usize)
                    .copied()
                    .ok_or(VmError::IndexOutOfBounds {
                        index: i128::from(idx),
                        len: flat.len(),
                    })?
            }
            CompactPlaceStep::ListRest(from) => {
                let ty = match pool.view(cur) {
                    TermData::ValListConcat { ty, .. } => ty,
                    _ => TermId::ANY_TYPE,
                };
                let mut flat = Vec::new();
                flatten_list_term(pool, cur, &mut flat)?;
                let start = (from as usize).min(flat.len());
                pool.intern_term(
                    tid,
                    &TermKey::ValListConcat {
                        ty,
                        parts: &flat[start..],
                    },
                )
            }
            CompactPlaceStep::BitSlice { lo, hi } => {
                eval_bit_slice(pool, tid, budget, cur, lo, hi)?
            }
            CompactPlaceStep::CasePayload(_) => return Ok(None),
        };
    }
    Ok(Some(cur))
}

fn decode_compact_finite_int(w: &[u32]) -> Integer {
    let high = ((w[0] as u64) | ((w[1] as u64) << 32)) as i64;
    let low =
        (w[2] as u128) | ((w[3] as u128) << 32) | ((w[4] as u128) << 64) | ((w[5] as u128) << 96);
    if high == 0 {
        return Integer::from_u128(low);
    }
    if high == -1 {
        // Two's complement: (-1) * 2^128 + low = -(2^128 - low)
        if low == 0 {
            return Integer::from_sign_and_limbs(true, vec![0, 0, 0, 0, 1]);
        }
        let neg_mag = (!low).wrapping_add(1);
        let mut limbs = Vec::new();
        let mut rem = neg_mag;
        while rem != 0 {
            limbs.push(rem as u32);
            rem >>= 32;
        }
        return Integer::from_sign_and_limbs(true, limbs);
    }
    // General 192-bit signed two's complement `(high: i64) * 2^128 + low`.
    let negative = high < 0;
    if !negative {
        let mut limbs = vec![w[2], w[3], w[4], w[5], w[0], w[1]];
        while limbs.last() == Some(&0) {
            limbs.pop();
        }
        Integer::from_sign_and_limbs(false, limbs)
    } else {
        // Negate 192-bit two's complement: invert all 6 words and add 1.
        let raw = [w[2], w[3], w[4], w[5], w[0], w[1]];
        let mut limbs = vec![0u32; 6];
        let mut carry = 1u64;
        for i in 0..6 {
            let sum = u64::from(!raw[i]) + carry;
            limbs[i] = sum as u32;
            carry = sum >> 32;
        }
        while limbs.last() == Some(&0) {
            limbs.pop();
        }
        Integer::from_sign_and_limbs(true, limbs)
    }
}

fn cmp_u32_le(a: &[u32], b: &[u32]) -> Ordering {
    let max_len = a.len().max(b.len());
    for i in (0..max_len).rev() {
        let aw = a.get(i).copied().unwrap_or(0);
        let bw = b.get(i).copied().unwrap_or(0);
        match aw.cmp(&bw) {
            Ordering::Equal => continue,
            ord => return ord,
        }
    }
    Ordering::Equal
}

/// Extract a string message from a `CompileError` / `EmitDiagnostic` payload.
pub fn extract_message_text(pool: &SemanticPool, term: TermId) -> String {
    match pool.view(term) {
        TermData::ValString(s) | TermData::ValSymbol(s) => pool.sym_str(s).to_string(),
        TermData::ValRecord(entries) => {
            for (k, v) in entries {
                if pool.sym_str(k) == "message" {
                    return extract_message_text(pool, v);
                }
            }
            format!("{}", TermDisplay(pool, term))
        }
        _ => format!("{}", TermDisplay(pool, term)),
    }
}

/// Parse a `BuildStruct` / `BuildNewtype` / `BuildEnum` packet `TermId` into structured specs.
pub fn parse_build_struct_packet(
    pool: &SemanticPool,
    tid: ThreadId,
    packet: TermId,
) -> VmResult<(
    SymId,
    Vec<crate::synth::SynthFieldSpec>,
    semantic_pool::PackedMode,
    u32,
    bool,
)> {
    let mut name = SymId::EMPTY;
    let mut fields = Vec::new();
    let mut packed = semantic_pool::PackedMode::None;
    let mut align_override = 0u32;
    let mut is_comptime_only = false;

    match pool.view(packet) {
        TermData::ValRecord(entries) => {
            for (k, v) in entries {
                match pool.sym_str(k) {
                    "name" => name = extract_sym(pool, v)?,
                    "fields" => fields = parse_field_list(pool, v)?,
                    "packed" => {
                        if let Ok(s) = extract_sym(pool, v) {
                            packed = match pool.sym_str(s) {
                                "byte" => semantic_pool::PackedMode::Byte,
                                "bit" => semantic_pool::PackedMode::Bit,
                                _ => semantic_pool::PackedMode::None,
                            };
                        }
                    }
                    "align" => {
                        if let Ok(a) = term_to_usize(pool, v) {
                            align_override = a as u32;
                        }
                    }
                    "comptime_only" => is_comptime_only = v == TermId::VAL_TRUE,
                    _ => {}
                }
            }
        }
        TermData::ValTuple(items) if items.len() >= 2 => {
            name = extract_sym(pool, items[0])?;
            fields = parse_field_list(pool, items[1])?;
        }
        other => {
            return Err(VmError::SynthError(format!(
                "invalid BuildStruct packet: {other:?}"
            )));
        }
    }

    if name == SymId::EMPTY {
        name = pool.intern_sym(tid, "SynthStruct");
    }
    Ok((name, fields, packed, align_override, is_comptime_only))
}

pub fn parse_build_newtype_packet(
    pool: &SemanticPool,
    tid: ThreadId,
    packet: TermId,
) -> VmResult<(SymId, TermId, u32, bool)> {
    let mut name = SymId::EMPTY;
    let mut representation = None;
    let mut align_override = 0u32;
    let mut is_comptime_only = false;

    match pool.view(packet) {
        TermData::ValRecord(entries) => {
            for (k, v) in entries {
                match pool.sym_str(k) {
                    "name" => name = extract_sym(pool, v)?,
                    "representation" | "inner" | "ty" => representation = Some(v),
                    "align" => {
                        if let Ok(a) = term_to_usize(pool, v) {
                            align_override = a as u32;
                        }
                    }
                    "comptime_only" => is_comptime_only = v == TermId::VAL_TRUE,
                    _ => {}
                }
            }
        }
        TermData::ValTuple(items) if items.len() == 2 => {
            name = extract_sym(pool, items[0])?;
            representation = Some(items[1]);
        }
        other => {
            return Err(VmError::SynthError(format!(
                "invalid BuildNewtype packet: {other:?}"
            )));
        }
    }

    if name == SymId::EMPTY {
        name = pool.intern_sym(tid, "SynthNewtype");
    }
    let rep = representation.ok_or_else(|| {
        VmError::SynthError("BuildNewtype packet missing `representation` type".into())
    })?;
    Ok((name, rep, align_override, is_comptime_only))
}

pub fn parse_build_enum_packet(
    pool: &SemanticPool,
    tid: ThreadId,
    packet: TermId,
) -> VmResult<(SymId, Vec<crate::synth::SynthVariantSpec>, u32, bool)> {
    let mut name = SymId::EMPTY;
    let mut variants = Vec::new();
    let mut align_override = 0u32;
    let mut is_comptime_only = false;

    match pool.view(packet) {
        TermData::ValRecord(entries) => {
            for (k, v) in entries {
                match pool.sym_str(k) {
                    "name" => name = extract_sym(pool, v)?,
                    "variants" => variants = parse_variant_list(pool, v)?,
                    "align" => {
                        if let Ok(a) = term_to_usize(pool, v) {
                            align_override = a as u32;
                        }
                    }
                    "comptime_only" => is_comptime_only = v == TermId::VAL_TRUE,
                    _ => {}
                }
            }
        }
        TermData::ValTuple(items) if items.len() >= 2 => {
            name = extract_sym(pool, items[0])?;
            variants = parse_variant_list(pool, items[1])?;
        }
        other => {
            return Err(VmError::SynthError(format!(
                "invalid BuildEnum packet: {other:?}"
            )));
        }
    }

    if name == SymId::EMPTY {
        name = pool.intern_sym(tid, "SynthEnum");
    }
    Ok((name, variants, align_override, is_comptime_only))
}

fn parse_field_list(
    pool: &SemanticPool,
    list_term: TermId,
) -> VmResult<Vec<crate::synth::SynthFieldSpec>> {
    let mut flat = Vec::new();
    flatten_list_term(pool, list_term, &mut flat)?;
    let mut out = Vec::with_capacity(flat.len());
    for item in flat {
        match pool.view(item) {
            TermData::ValTuple(pair) if pair.len() == 2 => {
                out.push(crate::synth::SynthFieldSpec {
                    name: extract_sym(pool, pair[0])?,
                    ty: pair[1],
                });
            }
            TermData::ValRecord(entries) => {
                let mut fname = SymId::EMPTY;
                let mut fty = None;
                for (k, v) in entries {
                    match pool.sym_str(k) {
                        "name" => fname = extract_sym(pool, v)?,
                        "ty" | "type" => fty = Some(v),
                        _ => {}
                    }
                }
                let ty = fty.ok_or_else(|| VmError::SynthError("field missing `ty`".into()))?;
                out.push(crate::synth::SynthFieldSpec { name: fname, ty });
            }
            other => {
                return Err(VmError::SynthError(format!(
                    "invalid field spec in BuildStruct: {other:?}"
                )));
            }
        }
    }
    Ok(out)
}

fn parse_variant_list(
    pool: &SemanticPool,
    list_term: TermId,
) -> VmResult<Vec<crate::synth::SynthVariantSpec>> {
    let mut flat = Vec::new();
    flatten_list_term(pool, list_term, &mut flat)?;
    let mut out = Vec::with_capacity(flat.len());
    for item in flat {
        match pool.view(item) {
            TermData::ValSymbol(vname) | TermData::ValString(vname) => {
                out.push(crate::synth::SynthVariantSpec {
                    name: vname,
                    shape: semantic_pool::VariantShape::Unit,
                    fields: SmallVec::new(),
                });
            }
            TermData::ValTuple(pair) if pair.len() == 2 => {
                let vname = extract_sym(pool, pair[0])?;
                let fields = parse_field_list(pool, pair[1])?;
                let shape = if fields.is_empty() {
                    semantic_pool::VariantShape::Unit
                } else if fields.iter().all(|f| f.name == SymId::EMPTY) {
                    semantic_pool::VariantShape::Tuple
                } else {
                    semantic_pool::VariantShape::Struct
                };
                out.push(crate::synth::SynthVariantSpec {
                    name: vname,
                    shape,
                    fields: fields.into_iter().collect(),
                });
            }
            TermData::ValRecord(entries) => {
                let mut vname = SymId::EMPTY;
                let mut fields = Vec::new();
                for (k, v) in entries {
                    match pool.sym_str(k) {
                        "name" => vname = extract_sym(pool, v)?,
                        "fields" => fields = parse_field_list(pool, v)?,
                        _ => {}
                    }
                }
                let shape = if fields.is_empty() {
                    semantic_pool::VariantShape::Unit
                } else if fields.iter().all(|f| f.name == SymId::EMPTY) {
                    semantic_pool::VariantShape::Tuple
                } else {
                    semantic_pool::VariantShape::Struct
                };
                out.push(crate::synth::SynthVariantSpec {
                    name: vname,
                    shape,
                    fields: fields.into_iter().collect(),
                });
            }
            other => {
                return Err(VmError::SynthError(format!(
                    "invalid variant spec in BuildEnum: {other:?}"
                )));
            }
        }
    }
    Ok(out)
}

/// Helper for constructing integer `usize` terms from `ops_kernel`.
pub fn intern_u64_term(pool: &SemanticPool, tid: ThreadId, v: u64) -> TermId {
    intern_usize_term(pool, tid, v)
}
