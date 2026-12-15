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

#[test]
fn binary_conversions_round_once_at_normal_and_subnormal_boundaries() {
    use IeeeFormat::*;
    for (dst, midpoint, even, half_min) in [
        (F16, 1.0 + 2f64.powi(-11), 0x3c00, -25),
        (Bf16, 1.0 + 2f64.powi(-8), 0x3f80, -134),
        (F32, 1.0 + 2f64.powi(-24), 0x3f800000, -150),
    ] {
        let mid = midpoint.to_bits();
        let tiny = 2f64.powi(half_min).to_bits();
        for sign in [0, F64.sign_mask()] {
            let convert = |bits| F64.convert(bits | sign, dst);
            let s = if sign == 0 { 0 } else { dst.sign_mask() };
            assert_eq!(convert(mid), s | even);
            assert_eq!(convert(mid + 1), s | (even + 1));
            assert_eq!(convert(tiny), s);
            assert_eq!(convert(tiny + 1), s | 1);
            assert_eq!(convert(F64.infinity()), s | dst.infinity());
            assert_eq!(convert(F64.infinity() | 1), s | dst.quiet_nan());
        }
    }
    for bits in [
        0x47ef_ffff_efff_ffff,
        0x47ef_ffff_f000_0000,
        0x380f_ffff_e000_0000,
    ] {
        assert_eq!(
            F64.convert(bits, F32),
            (f64::from_bits(bits) as f32).to_bits() as u64
        );
    }
}

#[test]
fn all_half_encodings_survive_exact_widening_and_narrowing() {
    use IeeeFormat::*;
    for src in [F16, Bf16] {
        for bits in 0..=u64::from(u16::MAX) {
            assert_eq!(src.convert(bits, src), bits);
            for dst in [F32, F64] {
                let wider = src.convert(bits, dst);
                if src.classify(bits) == FpCategory::Nan {
                    assert_eq!(dst.classify(wider), FpCategory::Nan);
                } else {
                    assert_eq!(dst.convert(wider, src), bits);
                    if src == Bf16 && dst == F32 {
                        assert_eq!(wider, bits << 16);
                    }
                }
            }
        }
    }
}
