//! Power-of-two scaling with bounded shifts and one final subnormal rounding.
use super::Float16Format;

impl Float16Format {
    /// Scale by 2^power, nearest-even, without constructing that power. The
    /// entire i32 exponent range takes constant work, including extreme inputs.
    pub fn scale_pow2(self, bits: u16, power: i32) -> u16 {
        crate::ieee::IeeeFormat::from(self).scale_pow2(u64::from(bits), power) as u16
    }
}
