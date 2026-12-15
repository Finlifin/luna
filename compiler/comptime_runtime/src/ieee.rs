//! IEEE scalar storage and operations that depend on the original format.
//! Bit patterns occupy the low `width()` bits of a u64.

use crate::float16::Float16Format;
use std::num::FpCategory;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IeeeFormat {
    F16,
    Bf16,
    F32,
    F64,
}

impl From<Float16Format> for IeeeFormat {
    fn from(format: Float16Format) -> Self {
        match format {
            Float16Format::Binary16 => Self::F16,
            Float16Format::BFloat16 => Self::Bf16,
        }
    }
}

impl IeeeFormat {
    pub const fn width(self) -> u32 {
        match self {
            Self::F16 | Self::Bf16 => 16,
            Self::F32 => 32,
            Self::F64 => 64,
        }
    }

    const fn fraction_bits(self) -> u32 {
        match self {
            Self::F16 => 10,
            Self::Bf16 => 7,
            Self::F32 => 23,
            Self::F64 => 52,
        }
    }

    pub const fn fraction_mask(self) -> u64 {
        (1u64 << self.fraction_bits()) - 1
    }

    pub const fn sign_mask(self) -> u64 {
        1u64 << (self.width() - 1)
    }

    pub const fn infinity(self) -> u64 {
        (self.sign_mask() - 1) ^ self.fraction_mask()
    }

    pub const fn quiet_nan(self) -> u64 {
        self.infinity() | (1 << (self.fraction_bits() - 1))
    }

    pub fn classify(self, bits: u64) -> FpCategory {
        let exp = bits & self.infinity();
        let fraction = bits & self.fraction_mask();
        match (exp, fraction) {
            (0, 0) => FpCategory::Zero,
            (0, _) => FpCategory::Subnormal,
            (e, 0) if e == self.infinity() => FpCategory::Infinite,
            (e, _) if e == self.infinity() => FpCategory::Nan,
            _ => FpCategory::Normal,
        }
    }

    /// Step one representable value toward `to`, including the destination's
    /// zero sign on equality. Magnitude is monotone on each side of zero.
    pub fn next_after(self, from: u64, to: u64) -> u64 {
        let sign = self.sign_mask();
        let x = from & (sign - 1);
        let y = to & (sign - 1);
        if x > self.infinity() || y > self.infinity() {
            self.quiet_nan()
        } else if from == to || (x == 0 && y == 0) {
            to
        } else if x == 0 {
            (to & sign) | 1
        } else if (from ^ to) & sign != 0 || x > y {
            from - 1
        } else {
            from + 1
        }
    }

    /// Convert the original binary significand directly, including when
    /// the destination is subnormal. An identity cast preserves every bit.
    pub fn convert(self, bits: u64, dst: Self) -> u64 {
        if self == dst {
            return bits;
        }
        self.convert_scaled(bits, dst, 0)
    }

    pub fn scale_pow2(self, bits: u64, power: i32) -> u64 {
        self.convert_scaled(bits, self, power)
    }

    fn convert_scaled(self, bits: u64, dst: Self, power: i32) -> u64 {
        let sign = if bits & self.sign_mask() != 0 {
            dst.sign_mask()
        } else {
            0
        };
        let src_frac = self.fraction_bits();
        let dst_frac = dst.fraction_bits();
        let fraction = bits & self.fraction_mask();
        let exponent = (bits & self.infinity()) >> src_frac;
        let src_max = self.infinity() >> src_frac;
        let dst_max = dst.infinity() >> dst_frac;
        if exponent == src_max {
            if fraction == 0 {
                return sign | dst.infinity();
            }
            // Align the high payload bits and quiet a signaling NaN.
            let payload = (fraction << (63 - src_frac)) >> (63 - dst_frac);
            return sign | dst.quiet_nan() | payload;
        }
        let mantissa = fraction | (u64::from(exponent != 0) << src_frac);
        if mantissa == 0 {
            return sign;
        }
        // Exact magnitude = mantissa * 2^scale. Use i64 for extreme powers.
        let scale =
            exponent.max(1) as i64 - (src_max >> 1) as i64 - i64::from(src_frac) + i64::from(power);
        let leading = i64::from(63 - mantissa.leading_zeros());
        let biased = scale + leading + (dst_max >> 1) as i64;
        if biased >= dst_max as i64 {
            return sign | dst.infinity();
        }
        // Clamp the exponent before rounding to avoid double rounding
        // when the result has no implicit leading bit.
        let discard = leading - i64::from(dst_frac) + (1 - biased).max(0);
        let rounded = if discard <= 0 {
            mantissa << -discard
        } else if discard > leading + 1 {
            return sign;
        } else {
            let quotient = mantissa >> discard;
            let remainder = mantissa & ((1 << discard) - 1);
            let halfway = 1 << (discard - 1);
            let increment = remainder > halfway || (remainder == halfway && quotient & 1 != 0);
            quotient + u64::from(increment)
        };
        // Add the implicit bit back into the exponent. Carries encode
        // the smallest normal or infinity without a second rounding step.
        sign | ((((biased.max(1) - 1) as u64) << dst_frac) + rounded)
    }
}
