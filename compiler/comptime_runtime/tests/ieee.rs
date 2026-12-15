use comptime_runtime::{float16::Float16Format, ieee::IeeeFormat};
use std::{cmp::Ordering, num::FpCategory};

#[test]
fn every_half_encoding_steps_to_an_adjacent_value_in_both_directions() {
    for half in [Float16Format::Binary16, Float16Format::BFloat16] {
        let format = IeeeFormat::from(half);
        let high = format.infinity();
        let low = high | format.sign_mask();
        for bits in 0..=u16::MAX {
            let x = u64::from(bits);
            let up = format.next_after(x, high);
            let down = format.next_after(x, low);
            if half.compare(bits, bits).is_none() {
                assert_eq!(format.classify(up), FpCategory::Nan);
                assert_eq!(format.classify(down), FpCategory::Nan);
                continue;
            }
            assert_eq!(format.next_after(x, x), x);
            if x != high {
                assert_eq!(half.compare(bits, up as u16), Some(Ordering::Less));
                assert_eq!(
                    half.compare(bits, format.next_after(up, low) as u16),
                    Some(Ordering::Equal)
                );
            }
            if x != low {
                assert_eq!(half.compare(bits, down as u16), Some(Ordering::Greater));
                assert_eq!(
                    half.compare(bits, format.next_after(down, high) as u16),
                    Some(Ordering::Equal)
                );
            }
        }
    }
}

#[test]
fn scaling_rounds_at_the_destination_boundary_and_handles_extreme_powers() {
    for fmt in [
        IeeeFormat::F16,
        IeeeFormat::Bf16,
        IeeeFormat::F32,
        IeeeFormat::F64,
    ] {
        let inf = fmt.infinity();
        let sign = fmt.sign_mask();
        let normal = fmt.fraction_mask() + 1;
        assert_eq!(fmt.scale_pow2(1, -1), 0);
        assert_eq!(fmt.scale_pow2(sign | 1, -1), sign);
        assert_eq!(fmt.scale_pow2(3, -1), 2);
        assert_eq!(fmt.scale_pow2(5, -1), 2);
        assert_eq!(fmt.scale_pow2(2 * normal - 1, -1), normal);
        assert_eq!(fmt.scale_pow2(inf - 1, 1), inf);
        assert_eq!(fmt.scale_pow2(sign | 1, i32::MAX), sign | inf);
        assert_eq!(fmt.scale_pow2(sign | (inf - 1), i32::MIN), sign);
        assert_eq!(fmt.scale_pow2(sign, i32::MAX), sign);
        assert_eq!(fmt.scale_pow2(inf, i32::MIN), inf);
        assert_eq!(fmt.classify(fmt.scale_pow2(inf | 1, 0)), FpCategory::Nan);
    }
    assert_eq!(IeeeFormat::F64.scale_pow2(1, 1074), 1.0f64.to_bits());
    assert_eq!(IeeeFormat::F64.scale_pow2(1.0f64.to_bits(), -1074), 1);
    assert_eq!(
        IeeeFormat::F32.scale_pow2(1, 149),
        u64::from(1.0f32.to_bits())
    );
}
