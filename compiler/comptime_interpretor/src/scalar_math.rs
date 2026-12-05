//! Checked scalar operations for the comptime pipeline. Runtime tags are rejected.
use super::*;
use nir::intrinsics::Operation as Op;

unsafe extern "C" {
    fn erff(x: f32) -> f32;

    fn erf(x: f64) -> f64;

    fn erfcf(x: f32) -> f32;

    fn erfc(x: f64) -> f64;

    fn tgammaf(x: f32) -> f32;

    fn tgamma(x: f64) -> f64;

    fn lgammaf_r(x: f32, signp: *mut i32) -> f32;

    fn lgamma_r(x: f64, signp: *mut i32) -> f64;

    fn remquof(x: f32, y: f32, quo: *mut i32) -> f32;

    fn remquo(x: f64, y: f64, quo: *mut i32) -> f64;
}

fn eval_erf_f32(x: f32) -> f32 {
    unsafe { erff(x) }
}

fn eval_erf_f64(x: f64) -> f64 {
    unsafe { erf(x) }
}

fn eval_erfc_f32(x: f32) -> f32 {
    unsafe { erfcf(x) }
}

fn eval_erfc_f64(x: f64) -> f64 {
    unsafe { erfc(x) }
}

fn eval_tgamma_f32(x: f32) -> f32 {
    unsafe { tgammaf(x) }
}

fn eval_tgamma_f64(x: f64) -> f64 {
    unsafe { tgamma(x) }
}

fn eval_lgamma_f32(x: f32) -> (f32, i32) {
    let mut sign: i32 = 0;
    let val = unsafe { lgammaf_r(x, &mut sign) };
    (val, sign)
}

fn eval_lgamma_f64(x: f64) -> (f64, i32) {
    let mut sign: i32 = 0;
    let val = unsafe { lgamma_r(x, &mut sign) };
    (val, sign)
}

fn eval_remquo_f32(x: f32, y: f32) -> (f32, i32) {
    let mut quo: i32 = 0;
    let rem = unsafe { remquof(x, y, &mut quo) };
    (rem, quo)
}

fn eval_remquo_f64(x: f64, y: f64) -> (f64, i32) {
    let mut quo: i32 = 0;
    let rem = unsafe { remquo(x, y, &mut quo) };
    (rem, quo)
}

impl Interpreter<'_> {
    pub(super) fn eval_scalar_math(
        &mut self,
        expr: &Expr,
        environment: &mut Environment,
    ) -> Result<Flow, Error> {
        let K::Intrinsic {
            binding: Some(binding),
            ..
        } = &expr.kind
        else {
            return Err(self.failure(ErrorKind::Unsupported, Some(expr.source)));
        };
        if !binding.is_comptime() {
            return Err(self.failure(ErrorKind::Unsupported, Some(expr.source)));
        }
        let binding = nir::intrinsics::checked(expr)
            .map_err(|_| self.failure(ErrorKind::Type, Some(expr.source)))?;
        let K::Intrinsic { inputs, .. } = &expr.kind else {
            unreachable!()
        };
        let mut values = Vec::with_capacity(inputs.len());
        for input in inputs {
            match self.eval(input, environment)? {
                Flow::Value(value) => values.push(value),
                flow => return Ok(flow),
            }
        }
        self.scalar_math_values(binding, &values, expr.source)
            .map(Flow::Value)
    }

    pub(super) fn scalar_math_values(
        &mut self,
        binding: &nir::intrinsics::Checked,
        values: &[Value],
        source: SourceRange,
    ) -> Result<Value, Error> {
        for value in values {
            Self::concrete_value(value, source)?;
        }
        if binding.operation() == Op::FusedMultiplyAdd {
            use comptime_runtime::float16::Float16Format as F;
            let half = match values {
                [Value::Float16(a), Value::Float16(b), Value::Float16(c)] => {
                    Some((F::Binary16, *a, *b, *c))
                }
                [Value::BFloat16(a), Value::BFloat16(b), Value::BFloat16(c)] => {
                    Some((F::BFloat16, *a, *b, *c))
                }
                _ => None,
            };
            if let Some((format, a, b, c)) = half {
                let bits = self.integer_operation(Some(source), |budget| {
                    format.fused_multiply_add(a, b, c, budget)
                })?;
                return Ok(if format == F::Binary16 {
                    Value::Float16(bits)
                } else {
                    Value::BFloat16(bits)
                });
            }
        }
        let result = scalar(
            binding.operation(),
            values,
            binding.width_for_target(self.target),
        );
        result.ok_or_else(|| self.failure(ErrorKind::Type, Some(source)))
    }
}

fn scale_ieee_pow2(bits: u64, power: i32, fraction: u32, exp_bits: u32) -> u64 {
    let total_bits = 1 + exp_bits + fraction;
    let sign_bit = 1u64 << (total_bits - 1);
    let exp_mask = ((1u64 << exp_bits) - 1) << fraction;
    let mant_mask = (1u64 << fraction) - 1;
    let sign = bits & sign_bit;
    let magnitude = bits & (sign_bit - 1);
    if magnitude >= exp_mask {
        return if magnitude == exp_mask {
            bits
        } else {
            bits | (1u64 << (fraction - 1))
        };
    }
    if magnitude == 0 {
        return bits;
    }
    let bias = ((1u64 << (exp_bits - 1)) - 1) as i64;
    let raw_exp = magnitude >> fraction;
    let (mantissa, exponent) = if raw_exp == 0 {
        (magnitude, 1 - bias - i64::from(fraction))
    } else {
        (
            (1u64 << fraction) | (magnitude & mant_mask),
            raw_exp as i64 - bias - i64::from(fraction),
        )
    };
    let exponent = exponent + i64::from(power);
    let leading = 63 - mantissa.leading_zeros();
    let normalized = exponent + i64::from(leading);
    if normalized > bias {
        return sign | exp_mask;
    }
    if normalized >= 1 - bias {
        let significand = mantissa << (fraction - leading);
        return sign | (((normalized + bias) as u64) << fraction) | (significand & mant_mask);
    }
    let shift = 1 - bias - i64::from(fraction) - exponent;
    if shift <= 0 {
        return sign | (mantissa << (-shift));
    }
    if shift > i64::from(leading) + 1 {
        return sign;
    }
    let quotient = mantissa >> shift;
    let remainder = mantissa & ((1u64 << shift) - 1);
    let halfway = 1u64 << (shift - 1);
    let increment = remainder > halfway || (remainder == halfway && quotient & 1 != 0);
    sign | (quotient + u64::from(increment))
}

fn scale_f32(bits: u32, power: i32) -> u32 {
    scale_ieee_pow2(u64::from(bits), power, 23, 8) as u32
}

fn scale_f64(bits: u64, power: i32) -> u64 {
    scale_ieee_pow2(bits, power, 52, 11)
}

macro_rules! float_math {
    (
        $kind:ident,
        $float:ty,
        $values:ident,
        $op:ident,
        $scale:ident,
        $erf:ident,
        $erfc:ident,
        $tgamma:ident,
        $lgamma:ident,
        $remquo:ident
    ) => {{
        let read = |index| match $values.get(index)? {
            Value::$kind(bits) => Some(<$float>::from_bits(*bits)),
            _ => None,
        };
        let a_bits = match $values.first()? {
            Value::$kind(bits) => *bits,
            _ => return None,
        };
        let a = <$float>::from_bits(a_bits);
        let predicate = match $op {
            Op::IsNan => Some(a.is_nan()),
            Op::IsInfinite => Some(a.is_infinite()),
            Op::IsFinite => Some(a.is_finite()),
            Op::IsNormal => Some(a.is_normal()),
            Op::IsSubnormal => Some(a.is_subnormal()),
            Op::SignBit => Some(a.is_sign_negative()),
            _ => None,
        };
        if let Some(value) = predicate {
            return Some(Value::Bool(value));
        }
        if $op == Op::LgammaSign {
            let (_, sign) = $lgamma(a);
            return Some(Value::SignedInteger(i128::from(sign)));
        }
        if $op == Op::RemQuoQuo {
            let (_, quo) = $remquo(a, read(1)?);
            return Some(Value::SignedInteger(i128::from(quo)));
        }
        if $op == Op::ScaleByPowerOfTwo {
            let Some(Value::SignedInteger(n)) = $values.get(1) else {
                return None;
            };
            return Some(Value::$kind($scale(a_bits, i32::try_from(*n).ok()?)));
        }
        let value: $float = match $op {
            Op::FusedMultiplyAdd => a.mul_add(read(1)?, read(2)?),
            Op::SquareRoot => a.sqrt(),
            Op::CopySign => a.copysign(read(1)?),
            Op::Floor => a.floor(),
            Op::Ceiling => a.ceil(),
            Op::Truncate => a.trunc(),
            Op::RoundEven => a.round_ties_even(),
            Op::RoundAway => a.round(),
            Op::AbsoluteValue => a.abs(),
            Op::Sine => a.sin(),
            Op::Cosine => a.cos(),
            Op::Tan => a.tan(),
            Op::Asin => a.asin(),
            Op::Acos => a.acos(),
            Op::Atan => a.atan(),
            Op::Atan2 => a.atan2(read(1)?),
            Op::Sinh => a.sinh(),
            Op::Cosh => a.cosh(),
            Op::Tanh => a.tanh(),
            Op::Asinh => a.asinh(),
            Op::Acosh => a.acosh(),
            Op::Atanh => a.atanh(),
            Op::Cbrt => a.cbrt(),
            Op::Hypot => a.hypot(read(1)?),
            Op::Expm1 => a.exp_m1(),
            Op::Log1p => a.ln_1p(),
            Op::Fdim => {
                let b = read(1)?;
                if a.is_nan() || b.is_nan() {
                    a + b
                } else if a > b {
                    a - b
                } else {
                    0.0
                }
            }
            Op::NextAfter => {
                let b = read(1)?;
                if a.is_nan() || b.is_nan() {
                    a + b
                } else if a == b {
                    b
                } else if a < b {
                    a.next_up()
                } else {
                    a.next_down()
                }
            }
            Op::Erf => $erf(a),
            Op::Erfc => $erfc(a),
            Op::Tgamma => $tgamma(a),
            Op::Lgamma => $lgamma(a).0,
            Op::RemQuoRem => $remquo(a, read(1)?).0,
            Op::Exponential => a.exp(),
            Op::Exponential2 => a.exp2(),
            Op::NaturalLog => a.ln(),
            Op::Log2 => a.log2(),
            Op::Log10 => a.log10(),
            Op::Power => a.powf(read(1)?),
            Op::IntegerPower => {
                let Some(Value::SignedInteger(n)) = $values.get(1) else {
                    return None;
                };
                a.powi(i32::try_from(*n).ok()?)
            }
            Op::Minimum | Op::Maximum | Op::MinimumNumber | Op::MaximumNumber => {
                let b = read(1)?;
                let minimum = matches!($op, Op::Minimum | Op::MinimumNumber);
                let propagate = matches!($op, Op::Minimum | Op::Maximum);
                if a.is_nan() {
                    if propagate || b.is_nan() { a + 0.0 } else { b }
                } else if b.is_nan() {
                    if propagate { b + 0.0 } else { a }
                } else if a == b {
                    if minimum {
                        if a.is_sign_negative() { a } else { b }
                    } else if a.is_sign_positive() {
                        a
                    } else {
                        b
                    }
                } else if (a < b) == minimum {
                    a
                } else {
                    b
                }
            }
            _ => return None,
        };
        Some(Value::$kind(value.to_bits()))
    }};
}

fn scalar(op: Op, values: &[Value], width: Option<u32>) -> Option<Value> {
    if values.len() != op.operand_count() {
        return None;
    }
    match values.first()? {
        Value::Float16(_) => half_scalar(op, values, false),
        Value::BFloat16(_) => half_scalar(op, values, true),
        Value::Float32(_) => float_math!(
            Float32,
            f32,
            values,
            op,
            scale_f32,
            eval_erf_f32,
            eval_erfc_f32,
            eval_tgamma_f32,
            eval_lgamma_f32,
            eval_remquo_f32
        ),
        Value::Float64(_) => float_math!(
            Float64,
            f64,
            values,
            op,
            scale_f64,
            eval_erf_f64,
            eval_erfc_f64,
            eval_tgamma_f64,
            eval_lgamma_f64,
            eval_remquo_f64
        ),
        Value::SignedInteger(_) | Value::UnsignedInteger(_) => integer(op, values, width?),
        _ => None,
    }
}

fn u128_mul_high(a: u128, b: u128) -> u128 {
    let a_lo = a & 0xffff_ffff_ffff_ffff;
    let a_hi = a >> 64;
    let b_lo = b & 0xffff_ffff_ffff_ffff;
    let b_hi = b >> 64;
    let p0 = a_lo * b_lo;
    let p1 = a_lo * b_hi;
    let p2 = a_hi * b_lo;
    let p3 = a_hi * b_hi;
    let mid = (p0 >> 64) + (p1 & 0xffff_ffff_ffff_ffff) + (p2 & 0xffff_ffff_ffff_ffff);
    p3 + (p1 >> 64) + (p2 >> 64) + (mid >> 64)
}

fn i128_mul_high(a: i128, b: i128) -> i128 {
    let ua = a as u128;
    let ub = b as u128;
    let mut hi = u128_mul_high(ua, ub);
    if a < 0 {
        hi = hi.wrapping_sub(ub);
    }
    if b < 0 {
        hi = hi.wrapping_sub(ua);
    }
    hi as i128
}

fn integer(op: Op, values: &[Value], width: u32) -> Option<Value> {
    if !(1..=128).contains(&width) {
        return None;
    }
    let mask = u128::MAX >> (128 - width);
    let lo = i128::MIN >> (128 - width);
    let hi = i128::MAX >> (128 - width);
    let signed = matches!(values.first()?, Value::SignedInteger(_));
    let read = |index| match values.get(index)? {
        Value::SignedInteger(value) if signed && *value >= lo && *value <= hi => {
            Some(*value as u128 & mask)
        }
        Value::UnsignedInteger(value) if !signed && *value <= mask => Some(*value),
        _ => None,
    };
    let a = read(0)?;
    let extend = |value: u128| ((value << (128 - width)) as i128) >> (128 - width);
    let sa = extend(a);
    if matches!(op, Op::WrappingShl | Op::WrappingShr) {
        let shift_raw = match values.get(1)? {
            Value::UnsignedInteger(v) if *v <= u128::from(u32::MAX) => *v as u32,
            _ => return None,
        };
        let amount = shift_raw % width;
        let bits = match op {
            Op::WrappingShl => (a << amount) & mask,
            Op::WrappingShr => {
                if signed {
                    (sa >> amount) as u128 & mask
                } else {
                    a >> amount
                }
            }
            _ => unreachable!(),
        };
        return Some(if signed {
            Value::SignedInteger(extend(bits))
        } else {
            Value::UnsignedInteger(bits)
        });
    }
    let b = if values.len() > 1 { read(1)? } else { 0 };
    let sb = extend(b);
    if matches!(op, Op::AddOverflow | Op::SubOverflow | Op::MulOverflow) {
        let overflow = match op {
            Op::AddOverflow => {
                if signed {
                    if width == 128 {
                        sa.overflowing_add(sb).1
                    } else {
                        let sum = sa + sb;
                        sum < lo || sum > hi
                    }
                } else if width == 128 {
                    a.overflowing_add(b).1
                } else {
                    a + b > mask
                }
            }
            Op::SubOverflow => {
                if signed {
                    if width == 128 {
                        sa.overflowing_sub(sb).1
                    } else {
                        let diff = sa - sb;
                        diff < lo || diff > hi
                    }
                } else {
                    a < b
                }
            }
            Op::MulOverflow => {
                if signed {
                    if width == 128 {
                        sa.overflowing_mul(sb).1
                    } else {
                        sa.checked_mul(sb).is_none_or(|p| p < lo || p > hi)
                    }
                } else if width == 128 {
                    a.overflowing_mul(b).1
                } else {
                    a.checked_mul(b).is_none_or(|p| p > mask)
                }
            }
            _ => unreachable!(),
        };
        return Some(Value::Bool(overflow));
    }
    let bits = match op {
        Op::BitAnd => a & b,
        Op::BitOr => a | b,
        Op::BitXor => a ^ b,
        Op::BitReverse => a.reverse_bits() >> (128 - width),
        Op::ByteSwap if width % 16 == 0 => a.swap_bytes() >> (128 - width),
        Op::PopulationCount => a.count_ones() as u128,
        Op::LeadingZeros => (a.leading_zeros() - (128 - width)) as u128,
        Op::TrailingZeros => a.trailing_zeros().min(width) as u128,
        Op::FunnelShiftLeft | Op::FunnelShiftRight => {
            let amount = (read(2)? % width as u128) as u32;
            if amount == 0 {
                if op == Op::FunnelShiftLeft { a } else { b }
            } else if op == Op::FunnelShiftLeft {
                (a << amount) | (b >> (width - amount))
            } else {
                (b >> amount) | (a << (width - amount))
            }
        }
        Op::IntegerMinimum => {
            if signed {
                sa.min(sb) as u128
            } else {
                a.min(b)
            }
        }
        Op::IntegerMaximum => {
            if signed {
                sa.max(sb) as u128
            } else {
                a.max(b)
            }
        }
        Op::WrappingAbsoluteValue if signed => sa.wrapping_abs() as u128,
        Op::WrappingAdd => a.wrapping_add(b),
        Op::WrappingSub => a.wrapping_sub(b),
        Op::WrappingMul => a.wrapping_mul(b),
        Op::MulHigh => {
            if signed {
                if width == 128 {
                    i128_mul_high(sa, sb) as u128
                } else {
                    ((sa * sb) >> width) as u128
                }
            } else if width == 128 {
                u128_mul_high(a, b)
            } else {
                (a * b) >> width
            }
        }
        Op::SaturatingAdd => {
            if signed {
                sa.saturating_add(sb).clamp(lo, hi) as u128
            } else {
                a.saturating_add(b).min(mask)
            }
        }
        Op::SaturatingSubtract => {
            if signed {
                sa.saturating_sub(sb).clamp(lo, hi) as u128
            } else {
                a.saturating_sub(b)
            }
        }
        _ => return None,
    } & mask;
    Some(if signed {
        Value::SignedInteger(extend(bits))
    } else {
        Value::UnsignedInteger(bits)
    })
}

fn f16_bits_to_f32(bits: u16) -> f32 {
    let sign = u32::from(bits & 0x8000) << 16;
    let exp = u32::from((bits >> 10) & 0x1f);
    let frac = u32::from(bits & 0x03ff);
    let out = if exp == 0 {
        if frac == 0 {
            sign
        } else {
            let mut m = frac;
            let mut e: i32 = -14;
            while (m & 0x0400) == 0 {
                m <<= 1;
                e -= 1;
            }
            m &= 0x03ff;
            sign | (((e + 127) as u32) << 23) | (m << 13)
        }
    } else if exp == 0x1f {
        if frac == 0 {
            sign | 0x7f80_0000
        } else {
            sign | 0x7fc0_0000 | (frac << 13)
        }
    } else {
        sign | ((exp + 112) << 23) | (frac << 13)
    };
    f32::from_bits(out)
}

fn f32_to_f16_bits(value: f32) -> u16 {
    let bits = value.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exp = ((bits >> 23) & 0xff) as i32;
    let frac = bits & 0x007f_ffff;
    if exp == 0xff {
        return if frac == 0 {
            sign | 0x7c00
        } else {
            sign | 0x7e00 | ((frac >> 13) as u16)
        };
    }
    let unbiased = exp - 127;
    if unbiased > 15 {
        return sign | 0x7c00;
    }
    if unbiased >= -14 {
        let h_exp = ((unbiased + 15) as u16) << 10;
        let h_frac = (frac >> 13) as u16;
        let rem = frac & 0x1fff;
        let round_up = rem > 0x1000 || (rem == 0x1000 && (h_frac & 1) != 0);
        return sign | (h_exp + h_frac + u16::from(round_up));
    }
    if unbiased < -25 {
        return sign;
    }
    let sig = 0x0080_0000 | frac;
    let shift = (-14 - unbiased) as u32 + 13;
    let q = (sig >> shift) as u16;
    let rem_mask = (1u32 << shift) - 1;
    let rem = sig & rem_mask;
    let half = 1u32 << (shift - 1);
    let round_up = rem > half || (rem == half && (q & 1) != 0);
    sign | (q + u16::from(round_up))
}

fn bf16_bits_to_f32(bits: u16) -> f32 {
    f32::from_bits(u32::from(bits) << 16)
}

fn f32_to_bf16_bits(value: f32) -> u16 {
    let bits = value.to_bits();
    if (bits & 0x7fff_ffff) > 0x7f80_0000 {
        return ((bits >> 16) as u16) | 0x0040;
    }
    let lsb = (bits >> 16) & 1;
    let rounded = bits.wrapping_add(0x7fff + lsb);
    (rounded >> 16) as u16
}

fn half_nextafter(
    format: comptime_runtime::float16::Float16Format,
    a: u16,
    b: u16,
    infinity: u16,
    quiet: u16,
) -> Option<u16> {
    let a_nan = (a & 0x7fff) > infinity;
    let b_nan = (b & 0x7fff) > infinity;
    if a_nan {
        return Some(a | quiet);
    }
    if b_nan {
        return Some(b | quiet);
    }
    let ord = format.compare(a, b)?;
    Some(match ord {
        std::cmp::Ordering::Equal => b,
        std::cmp::Ordering::Less => {
            if (a & 0x7fff) == 0 {
                0x0001
            } else if (a & 0x8000) == 0 {
                a + 1
            } else {
                a - 1
            }
        }
        std::cmp::Ordering::Greater => {
            if (a & 0x7fff) == 0 {
                0x8001
            } else if (a & 0x8000) != 0 {
                a + 1
            } else {
                a - 1
            }
        }
    })
}

// Classify the representation directly: widening changes subnormal classes.
fn half_predicate(op: Op, bits: u16, exponent_mask: u16) -> Option<Value> {
    let magnitude = bits & 0x7fff;
    let exponent = bits & exponent_mask;
    Some(Value::Bool(match op {
        Op::IsNan => magnitude > exponent_mask,
        Op::IsInfinite => magnitude == exponent_mask,
        Op::IsFinite => exponent != exponent_mask,
        Op::IsNormal => exponent != 0 && exponent != exponent_mask,
        Op::IsSubnormal => exponent == 0 && magnitude != 0,
        Op::SignBit => bits & 0x8000 != 0,
        _ => return None,
    }))
}

fn half_scalar(op: Op, values: &[Value], bfloat: bool) -> Option<Value> {
    use comptime_runtime::float16::Float16Format;
    let bits = |value: &Value| match (bfloat, value) {
        (false, Value::Float16(bits)) | (true, Value::BFloat16(bits)) => Some(*bits),
        _ => None,
    };
    let a = bits(values.first()?)?;
    let (format, infinity, quiet) = if bfloat {
        (Float16Format::BFloat16, 0x7f80, 0x0040)
    } else {
        (Float16Format::Binary16, 0x7c00, 0x0200)
    };
    if op.is_float_predicate() {
        return half_predicate(op, a, infinity);
    }
    use comptime_runtime::float16::IntegralRounding as R;
    let rounding = match op {
        Op::Floor => Some(R::Floor),
        Op::Ceiling => Some(R::Ceiling),
        Op::Truncate => Some(R::Truncate),
        Op::RoundEven => Some(R::NearestEven),
        Op::RoundAway => Some(R::NearestAway),
        _ => None,
    };
    let result = if let Some(mode) = rounding {
        format.round_integral(a, mode)
    } else if op == Op::ScaleByPowerOfTwo {
        let Value::SignedInteger(power) = values.get(1)? else {
            return None;
        };
        format.scale_pow2(a, i32::try_from(*power).ok()?)
    } else if op == Op::SquareRoot {
        format.square_root(a)
    } else if op == Op::AbsoluteValue {
        a & 0x7fff
    } else if op == Op::NextAfter {
        let b = bits(values.get(1)?)?;
        half_nextafter(format, a, b, infinity, quiet)?
    } else if matches!(
        op,
        Op::Sine
            | Op::Cosine
            | Op::Tan
            | Op::Asin
            | Op::Acos
            | Op::Atan
            | Op::Atan2
            | Op::Sinh
            | Op::Cosh
            | Op::Tanh
            | Op::Asinh
            | Op::Acosh
            | Op::Atanh
            | Op::Cbrt
            | Op::Hypot
            | Op::Expm1
            | Op::Log1p
            | Op::Fdim
            | Op::Erf
            | Op::Erfc
            | Op::Tgamma
            | Op::Lgamma
            | Op::LgammaSign
            | Op::RemQuoRem
            | Op::RemQuoQuo
            | Op::Exponential
            | Op::Exponential2
            | Op::NaturalLog
            | Op::Log2
            | Op::Log10
            | Op::Power
            | Op::IntegerPower
    ) {
        let to_f32 = |x: u16| {
            if bfloat {
                bf16_bits_to_f32(x)
            } else {
                f16_bits_to_f32(x)
            }
        };
        let from_f32 = |x: f32| {
            if bfloat {
                f32_to_bf16_bits(x)
            } else {
                f32_to_f16_bits(x)
            }
        };
        let mut wide = Vec::with_capacity(values.len());
        wide.push(Value::Float32(to_f32(a).to_bits()));
        if values.len() > 1 {
            if op == Op::IntegerPower {
                wide.push(values[1].clone());
            } else {
                wide.push(Value::Float32(to_f32(bits(values.get(1)?)?).to_bits()));
            }
        }
        let evaluated = float_math!(
            Float32,
            f32,
            wide,
            op,
            scale_f32,
            eval_erf_f32,
            eval_erfc_f32,
            eval_tgamma_f32,
            eval_lgamma_f32,
            eval_remquo_f32
        )?;
        match evaluated {
            Value::Float32(res_bits) => from_f32(f32::from_bits(res_bits)),
            other => return Some(other),
        }
    } else {
        let b = bits(values.get(1)?)?;
        match op {
            Op::CopySign => (a & 0x7fff) | (b & 0x8000),
            Op::Minimum | Op::Maximum | Op::MinimumNumber | Op::MaximumNumber => {
                let minimum = matches!(op, Op::Minimum | Op::MinimumNumber);
                let propagate = matches!(op, Op::Minimum | Op::Maximum);
                let a_nan = a & 0x7fff > infinity;
                let b_nan = b & 0x7fff > infinity;
                if a_nan {
                    if propagate || b_nan { a | quiet } else { b }
                } else if b_nan {
                    if propagate { b | quiet } else { a }
                } else {
                    match format.compare(a, b)? {
                        std::cmp::Ordering::Equal => {
                            if minimum {
                                a | b
                            } else {
                                a & b
                            }
                        }
                        ordering => {
                            if (ordering == std::cmp::Ordering::Less) == minimum {
                                a
                            } else {
                                b
                            }
                        }
                    }
                }
            }
            _ => return None,
        }
    };
    Some(if bfloat {
        Value::BFloat16(result)
    } else {
        Value::Float16(result)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use nir::intrinsics::{Operation as Op, Registry, Tag};
    use nir::program::{Enum, Variant, VariantShape};

    #[test]
    fn scalar_math_rejects_wrong_arity_types_and_signed_out_of_range() {
        let src = SourceRange { start: 1, end: 2 };
        let fam_id = DeclarationId {
            package: 9,
            local: 1,
        };
        let intrinsic_enum = Enum {
            is_intrinsic: true,
            parameter_types: vec![],
            capabilities: vec![],
            requirements: vec![],
            type_parameters: vec![],
            declaration: fam_id,
            name: "Math".into(),
            variants: vec![
                Variant {
                    name: "fma".into(),
                    shape: VariantShape::Unit,
                    fields: vec![],
                },
                Variant {
                    name: "copysign".into(),
                    shape: VariantShape::Unit,
                    fields: vec![],
                },
                Variant {
                    name: "iabs".into(),
                    shape: VariantShape::Unit,
                    fields: vec![],
                },
            ],
            groups: vec![],
            encoding: None,
            symbol_encoding: None,
        };
        let mut pkg = Package::default();
        pkg.enums.push(intrinsic_enum);
        let reg = Registry::new(
            &pkg,
            &[
                (
                    Tag {
                        family: fam_id,
                        variant: 0,
                    },
                    Op::FusedMultiplyAdd,
                ),
                (
                    Tag {
                        family: fam_id,
                        variant: 1,
                    },
                    Op::CopySign,
                ),
                (
                    Tag {
                        family: fam_id,
                        variant: 2,
                    },
                    Op::WrappingAbsoluteValue,
                ),
            ],
        )
        .unwrap();
        let fma = reg
            .check(
                Tag {
                    family: fam_id,
                    variant: 0,
                },
                &[
                    Term::Primitive(Primitive::F32),
                    Term::Primitive(Primitive::F32),
                    Term::Primitive(Primitive::F32),
                ],
                &Term::Primitive(Primitive::F32),
            )
            .unwrap()
            .for_comptime();
        let copysign = reg
            .check(
                Tag {
                    family: fam_id,
                    variant: 1,
                },
                &[
                    Term::Primitive(Primitive::F32),
                    Term::Primitive(Primitive::F32),
                ],
                &Term::Primitive(Primitive::F32),
            )
            .unwrap()
            .for_comptime();
        let iabs = reg
            .check(
                Tag {
                    family: fam_id,
                    variant: 2,
                },
                &[Term::Primitive(Primitive::I8)],
                &Term::Primitive(Primitive::I8),
            )
            .unwrap()
            .for_comptime();

        let mut vm = Interpreter::for_comptime(&pkg, Budget::default()).unwrap();
        let one = Value::Float32(1.0f32.to_bits());
        assert_eq!(
            vm.scalar_math_values(&fma, &[one.clone(), one.clone()], src)
                .unwrap_err()
                .kind,
            ErrorKind::Type
        );
        assert_eq!(
            vm.scalar_math_values(&fma, &[one.clone(), one.clone(), Value::Bool(false)], src)
                .unwrap_err()
                .kind,
            ErrorKind::Type
        );
        assert_eq!(
            vm.scalar_math_values(&copysign, &[one.clone(), Value::Float64(0)], src)
                .unwrap_err()
                .kind,
            ErrorKind::Type
        );
        assert_eq!(
            vm.scalar_math_values(
                &copysign,
                &[
                    one,
                    Value::AbstractValue {
                        declaration: DeclarationId {
                            package: 9,
                            local: 99,
                        },
                        ty: Term::Primitive(Primitive::F32),
                    }
                ],
                src,
            )
            .unwrap_err()
            .kind,
            ErrorKind::AbstractValueUnresolved
        );
        assert_eq!(
            vm.scalar_math_values(&iabs, &[Value::SignedInteger(200)], src)
                .unwrap_err()
                .kind,
            ErrorKind::Type
        );
    }
}
