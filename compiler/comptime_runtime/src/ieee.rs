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

    /// Scale by 2^power, rounding once at the subnormal boundary. Never
    /// materialize a power or shift by the unbounded source exponent.
    pub fn scale_pow2(self, bits: u64, power: i32) -> u64 {
        let sign = bits & self.sign_mask();
        let magnitude = bits & (self.sign_mask() - 1);
        let fraction = self.fraction_bits();
        if magnitude > self.infinity() {
            return bits | (1 << (fraction - 1));
        }
        if magnitude == 0 || magnitude == self.infinity() {
            return bits;
        }
        let exp = (magnitude >> fraction) as i64;
        let mantissa = (magnitude & self.fraction_mask()) | (u64::from(exp != 0) << fraction);
        let leading = 63 - mantissa.leading_zeros();
        // Use biased exponents. A subnormal has the same scale as exponent 1
        // but lacks the implicit leading bit.
        let scaled = exp.max(1) + i64::from(power);
        let shift = fraction - leading;
        let normalized = scaled - i64::from(shift);
        if normalized >= (self.infinity() >> fraction) as i64 {
            return sign | self.infinity();
        }
        if normalized > 0 {
            return sign
                | ((normalized as u64) << fraction)
                | ((mantissa << shift) & self.fraction_mask());
        }
        if scaled >= 1 {
            return sign | (mantissa << (scaled - 1));
        }
        let discard = 1 - scaled;
        if discard > i64::from(leading) + 1 {
            return sign;
        }
        let quotient = mantissa >> discard;
        let remainder = mantissa & ((1 << discard) - 1);
        let halfway = 1 << (discard - 1);
        let increment = remainder > halfway || (remainder == halfway && quotient & 1 != 0);
        // A carry from a rounded subnormal gives the minimum normal encoding.
        sign | (quotient + u64::from(increment))
    }
}
