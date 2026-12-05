//! End-to-end real-sysroot (`--sysroot library`) tests for WL-04 Primitives,
//! Fixed Numerics, Extended Math Intrinsics, Unicode 16.0 `char`, `Array`/`Slice`,
//! and `builtin.mem` (volatile, unaligned, carriers).

use std::fs;
use std::path::PathBuf;
use std::process::{Command as ProcessCommand, Output};
use std::sync::atomic::{AtomicU64, Ordering};

struct NativeCase(PathBuf);

impl NativeCase {
    fn new(source: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "luna-wl04-prim-math-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        fs::write(path.join("main.fl"), source).unwrap();
        Self(path)
    }

    fn library_dir() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../library")
    }

    fn check(&self) -> Output {
        ProcessCommand::new(env!("CARGO_BIN_EXE_luna"))
            .current_dir(&self.0)
            .args([
                "check",
                "main.fl",
                "--build-target",
                "x86_64",
                "linux",
                "64",
                "--fuel",
                "10000000",
                "--sysroot",
            ])
            .arg(Self::library_dir())
            .output()
            .unwrap()
    }

    fn build(&self, opt_level: &str) -> Output {
        ProcessCommand::new(env!("CARGO_BIN_EXE_luna"))
            .current_dir(&self.0)
            .args([
                "build",
                "main.fl",
                "--entry",
                "run",
                "--output",
                "program",
                "--opt-level",
                opt_level,
                "--fuel",
                "10000000",
                "--sysroot",
            ])
            .arg(Self::library_dir())
            .output()
            .unwrap()
    }

    fn run_binary(&self) -> Output {
        ProcessCommand::new(self.0.join("program"))
            .current_dir(&self.0)
            .output()
            .unwrap()
    }
}

impl Drop for NativeCase {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn assert_success(output: &Output) {
    assert!(
        output.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn run_native_u64_zero(source: &str, opt_levels: &[&str]) {
    for opt in opt_levels {
        let case = NativeCase::new(source);
        assert_success(&case.build(opt));
        let out = case.run_binary();
        assert_success(&out);
        assert_eq!(
            String::from_utf8_lossy(&out.stdout).trim(),
            "(unsigned-integer 0)",
            "opt_level={opt} returned non-zero failure mask"
        );
    }
}

#[test]
fn float_literal_suffixes_and_overflow_rejections_e2e() {
    let source = r#"
        const C_F32: f32 = 0.3127f32;
        const C_F16: f16 = 0.5f16;
        const C_BF16: bf16 = 1.25bf16;
        const C_F64: f64 = 3.141592653589793f64;
        const C_INT_F32: f32 = 42f32;
        const C_ZERO_F32: f32 = 0f32;

        fn run() -> u64 {
            var fail: u64 = 0;
            let a = 0.3127f32;
            let neg_a = -0.3127f32;
            let h = 0.5f16;
            let h_max = 65504.0f16;
            let h_min = -65504.0f16;
            let b = 1.25bf16;
            let d = 3.141592653589793f64;
            let z = 0f32;
            let i_f = 42f64;

            if a != C_F32 { fail = fail + 1; }
            if (a + neg_a) != 0.0f32 { fail = fail + 2; }
            if h != C_F16 { fail = fail + 4; }
            if (h_max + h_min) != 0.0f16 { fail = fail + 8; }
            if b != C_BF16 { fail = fail + 16; }
            if d != C_F64 { fail = fail + 32; }
            if z != C_ZERO_F32 or C_INT_F32 != 42.0f32 { fail = fail + 64; }
            if i_f != 42.0f64 { fail = fail + 128; }
            fail
        }
    "#;
    run_native_u64_zero(source, &["0", "3"]);

    // Overflowing float suffixes must be rejected at compile time.
    for bad in [
        "fn run() -> f16 { 70000.0f16 }",
        "fn run() -> f32 { 1.0e40f32 }",
        "fn run() -> f64 { 1.0e400f64 }",
    ] {
        let case = NativeCase::new(bad);
        let out = case.check();
        assert!(
            !out.status.success(),
            "expected compile-time overflow rejection for `{bad}`, but succeeded"
        );
    }
}

#[test]
fn primitive_bool_symbol_and_integers_native_e2e() {
    let source = r#"
        enum TinyErr {
            Failed,
        }

        fn run() -> u64 {
            var fail: u64 = 0;

            -- bool methods
            if not (true.then_some(7u32) matches 7u32?) { fail = fail + 1; }
            if not (false.then_some(7u32) matches null) { fail = fail + 2; }
            if not (true.then(|| -> u32 { 9u32 }) matches 9u32?) { fail = fail + 4; }
            if not (false.then(|| -> u32 { 9u32 }) matches null) { fail = fail + 8; }
            if not (true.ok_or(TinyErr.Failed) matches ()!) { fail = fail + 16; }
            if not (false.ok_or(TinyErr.Failed) matches error TinyErr.Failed) { fail = fail + 32; }
            if true.select(10u32, 20u32) != 10u32 or false.select(10u32, 20u32) != 20u32 { fail = fail + 64; }
            if true.to_u8() != 1u8 or false.to_u8() != 0u8 { fail = fail + 128; }

            -- Symbol methods
            if .hello.len() != 5usize or .hello.is_empty() { fail = fail + 256; }

            -- u8 / u32 / u128 / usize bit ops & byte conversions
            if 0b10110010u8.count_ones() != 4u32 or 0b10110010u8.count_zeros() != 4u32 { fail = fail + 512; }
            if 0b11100000u8.leading_ones() != 3u32 or 0b00000111u8.trailing_ones() != 3u32 { fail = fail + 1024; }
            if 0x12u8.swap_bytes() != 0x12u8 or 0x12345678u32.swap_bytes() != 0x78563412u32 { fail = fail + 2048; }
            let le4 = 0x04030201u32.to_le_bytes();
            let be4 = 0x04030201u32.to_be_bytes();
            if u32.from_le_bytes(le4) != 0x04030201u32 or u32.from_be_bytes(be4) != 0x04030201u32 { fail = fail + 4096; }
            if le4[0].* != 1u8 or be4[0].* != 4u8 { fail = fail + 8192; }
            let u_val: usize = 0x11223344usize;
            if usize.from_le_bytes(u_val.to_le_bytes()) != u_val or usize.from_be_bytes(u_val.to_be_bytes()) != u_val {
                fail = fail + 16384;
            }

            -- Overflowing / checked / wrapping / saturating / multi-precision unsigned
            let (wa, oa) = 250u8.overflowing_add(10u8);
            if wa != 4u8 or not oa { fail = fail + 32768; }
            if not (250u8.checked_add(10u8) matches null) { fail = fail + 65536; }
            if 250u8.saturating_mul(2u8) != 255u8 { fail = fail + 131072; }
            let (c_sum, c_out) = 255u8.carrying_add(0u8, true);
            if c_sum != 0u8 or not c_out { fail = fail + 262144; }
            let (b_diff, b_out) = 0u8.borrowing_sub(0u8, true);
            if b_diff != 255u8 or not b_out { fail = fail + 524288; }
            let (w_lo, w_hi) = 0xFFFF_FFFFu32.widening_mul(0xFFFF_FFFFu32);
            if w_lo != 1u32 or w_hi != 0xFFFF_FFFEu32 { fail = fail + 1048576; }
            let (cm_lo, cm_hi) = 200u8.carrying_mul(200u8, 100u8);
            -- 200 * 200 + 100 = 40100 = 156 * 256 + 164
            if cm_lo != 164u8 or cm_hi != 156u8 { fail = fail + 2097152; }

            -- Powers, roots, logs, powers of two, midpoint, div_ceil, next_multiple_of
            if 2u32.pow(10u32) != 1024u32 or not (2u8.checked_pow(8u32) matches null) { fail = fail + 4194304; }
            if 1024u32.ilog2() != 10u32 or 1000u32.ilog10() != 3u32 or 81u32.ilog(3u32) != 4u32 { fail = fail + 8388608; }
            if 1000000000000000000000000u128.isqrt() != 1000000000000u128 { fail = fail + 16777216; }
            if not 64u32.is_power_of_two() or 63u32.is_power_of_two() or 63u32.next_power_of_two() != 64u32 {
                fail = fail + 33554432;
            }
            if 7u32.div_ceil(3u32) != 3u32 or 16u32.next_multiple_of(5u32) != 20u32 { fail = fail + 67108864; }
            if 250u8.midpoint(254u8) != 252u8 { fail = fail + 134217728; }

            -- Signed methods (i8, i32, i128, isize)
            let min8: i8 = -128i8;
            let max8: i8 = 127i8;
            if not (min8.checked_abs() matches null) or min8.saturating_abs() != max8 or min8.unsigned_abs() != 128u8 {
                fail = fail + 268435456;
            }
            if (-7i32).div_euclid(4i32) != -2i32 or (-7i32).rem_euclid(4i32) != 1i32 { fail = fail + 536870912; }
            if (-7i32).div_ceil(3i32) != -2i32 or (-7i32).div_floor(3i32) != -3i32 { fail = fail + 1073741824; }
            if min8.midpoint(max8) != 0i8 or (-4i8).midpoint(-1i8) != -2i8 { fail = fail + 2147483648; }
            let (sc_sum, sc_ov) = min8.carrying_add(-1i8, true);
            if sc_sum != min8 or sc_ov { fail = fail + 4294967296; }
            let (sw_lo, sw_hi) = (-10i8).widening_mul(20i8);
            -- -200 = -1 * 256 + 56
            if sw_lo != 56u8 or sw_hi != -1i8 { fail = fail + 8589934592; }
            if not (10u8.checked_add_signed(-3i8) matches 7u8?) or not (2u8.checked_add_signed(-3i8) matches null) {
                fail = fail + 17179869184;
            }
            if not ((-128i8).checked_add_unsigned(255u8) matches 127i8?) or not ((-127i8).checked_add_unsigned(255u8) matches null) {
                fail = fail + 34359738368;
            }
            if (-5i32).signum() != -1i32 or not (-5i32).is_negative() or not 5i32.is_positive() {
                fail = fail + 68719476736;
            }
            let s_val: isize = -123456isize;
            if isize.from_be_bytes(s_val.to_be_bytes()) != s_val { fail = fail + 137438953472; }
            fail
        }
    "#;
    run_native_u64_zero(source, &["0", "3"]);
}

#[test]
fn float_methods_and_extended_math_intrinsics_native_e2e() {
    let source = r#"
        fn approx_f64(a: f64, b: f64, eps: f64) -> bool {
            (a - b).abs() <= eps
        }

        fn approx_f32(a: f32, b: f32, eps: f32) -> bool {
            (a - b).abs() <= eps
        }

        fn run() -> u64 {
            var fail: u64 = 0;

            -- Classification & IEEE total_cmp & bits/bytes
            let nan64 = f64.from_bits(9221120237041090560u64);
            let inf64 = f64.from_bits(9218868437227405312u64);
            let ninf64 = f64.from_bits(18442240474082181120u64);
            let sub64 = f64.from_bits(1u64);
            let nz64 = f64.from_bits(9223372036854775808u64);
            let pz64 = 0.0f64;

            if not (nan64.classify() matches .nan) { fail = fail + 1; }
            if not (inf64.classify() matches .infinite) { fail = fail + 2; }
            if not (pz64.classify() matches .zero) { fail = fail + 4; }
            if not (sub64.classify() matches .subnormal) { fail = fail + 8; }
            if not (1.5f64.classify() matches .normal) { fail = fail + 16; }
            if not (nz64.total_cmp(pz64) matches .less) or not (inf64.total_cmp(nan64) matches .less) {
                fail = fail + 32;
            }
            if f32.from_be_bytes(1.5f32.to_be_bytes()) != 1.5f32 { fail = fail + 64; }

            -- next_up / next_down across f16, bf16, f32, f64
            if pz64.next_up().to_bits() != 1u64 { fail = fail + 128; }
            if pz64.next_down().to_bits() != (9223372036854775808u64 + 1u64) { fail = fail + 256; }
            if 1.0f16.next_up().to_bits() != (1.0f16.to_bits() + 1u16) { fail = fail + 512; }
            if 1.0bf16.next_up().to_bits() != (1.0bf16.to_bits() + 1u16) { fail = fail + 1024; }

            -- Trig, hyperbolic, special functions on f64 & f32
            if not approx_f64(0.7853981633974483f64.tan(), 1.0f64, 1.0e-12f64) { fail = fail + 2048; }
            if not approx_f64(0.5f64.asin(), 0.5235987755982989f64, 1.0e-12f64) { fail = fail + 4096; }
            if not approx_f64(0.5f64.acos(), 1.0471975511965979f64, 1.0e-12f64) { fail = fail + 8192; }
            if not approx_f64(1.0f64.atan(), 0.7853981633974483f64, 1.0e-12f64) { fail = fail + 16384; }
            if not approx_f64(1.0f64.atan2(1.0f64), 0.7853981633974483f64, 1.0e-12f64) { fail = fail + 32768; }
            let (s_val, c_val) = 0.0f64.sin_cos();
            if s_val != 0.0f64 or c_val != 1.0f64 { fail = fail + 65536; }
            if not approx_f64(1.0f64.sinh().asinh(), 1.0f64, 1.0e-12f64) { fail = fail + 131072; }
            if not approx_f64(2.0f64.cosh().acosh(), 2.0f64, 1.0e-12f64) { fail = fail + 262144; }
            if not approx_f64(0.5f64.tanh().atanh(), 0.5f64, 1.0e-12f64) { fail = fail + 524288; }
            if not approx_f64(27.0f64.cbrt(), 3.0f64, 1.0e-12f64) { fail = fail + 1048576; }
            if not approx_f64(3.0f64.hypot(4.0f64), 5.0f64, 1.0e-12f64) { fail = fail + 2097152; }
            if not approx_f64(1.0e-8f64.expm1(), 1.0e-8f64, 1.0e-14f64) { fail = fail + 4194304; }
            if not approx_f64(1.0e-8f64.log1p(), 1.0e-8f64, 1.0e-14f64) { fail = fail + 8388608; }
            if 5.0f64.fdim(2.0f64) != 3.0f64 or 2.0f64.fdim(5.0f64) != 0.0f64 { fail = fail + 16777216; }
            if not approx_f64(1.0f64.erf() + 1.0f64.erfc(), 1.0f64, 1.0e-12f64) { fail = fail + 33554432; }
            if not approx_f64(5.0f64.tgamma(), 24.0f64, 1.0e-11f64) { fail = fail + 67108864; }
            let (lg_val, lg_sign) = 5.0f64.lgamma();
            if not approx_f64(lg_val, 24.0f64.ln(), 1.0e-11f64) or lg_sign != 1i32 { fail = fail + 134217728; }
            let (rq_rem, rq_quo) = 10.0f64.remquo(3.0f64);
            if not approx_f64(rq_rem, 1.0f64, 1.0e-12f64) or rq_quo != 3i32 { fail = fail + 268435456; }

            -- Degrees / radians (exercises builtin.numeric.consts), lerp, clamp, midpoint, div/rem_euclid
            if not approx_f64(180.0f64.to_radians().to_degrees(), 180.0f64, 1.0e-12f64) { fail = fail + 536870912; }
            if not approx_f32(0.0f32.lerp(10.0f32, 0.25f32), 2.5f32, 1.0e-6f32) { fail = fail + 1073741824; }
            if 10.0f32.clamp(0.0f32, 5.0f32) != 5.0f32 { fail = fail + 2147483648; }
            if (-7.0f64).div_euclid(4.0f64) != -2.0f64 or (-7.0f64).rem_euclid(4.0f64) != 1.0f64 {
                fail = fail + 4294967296;
            }
            let max_mid = 1.7976931348623157e+308f64.midpoint(1.7976931348623157e+308f64);
            if not max_mid.is_finite() { fail = fail + 8589934592; }

            -- f16 & bf16 widened math intrinsics (sin, powf, powi, tan, exp)
            let h_sin = 0.0f16.sin();
            let h_pow = 2.0f16.powi(3i32);
            let h_powf = 4.0f16.powf(0.5f16);
            let b_exp = 0.0bf16.exp();
            let b_tan = 0.0bf16.tan();
            if h_sin != 0.0f16 or h_pow != 8.0f16 or h_powf != 2.0f16 or b_exp != 1.0bf16 or b_tan != 0.0bf16 {
                fail = fail + 17179869184;
            }
            if ninf64.is_finite() { fail = fail + 34359738368; }
            fail
        }
    "#;
    run_native_u64_zero(source, &["0", "3"]);
}

#[test]
fn comptime_math_intrinsics_and_half_float_parity_e2e() {
    let source = r#"
        pure comptime fn ct_sin_f16(x: f16) -> f16 {
            meta.math.sin<f16>(x)
        }

        pure comptime fn ct_powi_bf16(x: bf16, n: i32) -> bf16 {
            meta.math.powi<bf16>(x, n)
        }

        pure comptime fn ct_cbrt_f64(x: f64) -> f64 {
            unsafe { meta.math.target.Scalar.cbrt'intrinsic(x).as(f64) }
        }

        pure comptime fn ct_hypot_f64(a: f64, b: f64) -> f64 {
            unsafe { meta.math.target.Scalar.hypot'intrinsic(a, b).as(f64) }
        }

        pure comptime fn ct_tgamma_f64(x: f64) -> f64 {
            unsafe { meta.math.target.Scalar.tgamma'intrinsic(x).as(f64) }
        }

        pure comptime fn ct_remquo_quo(x: f64, y: f64) -> i32 {
            unsafe { meta.math.target.Scalar.remquo_quo'intrinsic(x, y).as(i32) }
        }

        pure comptime fn ct_nextafter_f16(x: f16, y: f16) -> f16 {
            unsafe { meta.math.target.Scalar.nextafter'intrinsic(x, y).as(f16) }
        }

        pure comptime fn ct_u32_mul_high(a: u32, b: u32) -> u32 {
            unsafe { meta.math.target.Scalar.mul_high'intrinsic(a, b).as(u32) }
        }

        pure comptime fn ct_u8_add_ov(a: u8, b: u8) -> bool {
            unsafe { meta.math.target.Scalar.add_overflow'intrinsic(a, b).as(bool) }
        }

        pure comptime fn ct_u8_wadd(a: u8, b: u8) -> u8 {
            unsafe { meta.math.target.Scalar.wrapping_add'intrinsic(a, b).as(u8) }
        }

        pure comptime fn ct_u32_wshl(a: u32, s: u32) -> u32 {
            unsafe { meta.math.target.Scalar.wrapping_shl'intrinsic(a, s).as(u32) }
        }

        const CT_SIN_H: f16 = ct_sin_f16(0.0f16);
        const CT_POWI_B: bf16 = ct_powi_bf16(2.0bf16, 4i32);
        const CT_CBRT: f64 = ct_cbrt_f64(27.0f64);
        const CT_HYPOT: f64 = ct_hypot_f64(3.0f64, 4.0f64);
        const CT_TGAMMA: f64 = ct_tgamma_f64(5.0f64);
        const CT_QUO: i32 = ct_remquo_quo(10.0f64, 3.0f64);
        const CT_NEXT_H: f16 = ct_nextafter_f16(1.0f16, 2.0f16);
        const CT_MUL_HI: u32 = ct_u32_mul_high(0xFFFF_FFFFu32, 0xFFFF_FFFFu32);
        const CT_OV: bool = ct_u8_add_ov(250u8, 10u8);
        const CT_WADD: u8 = ct_u8_wadd(250u8, 10u8);
        const CT_WSHL: u32 = ct_u32_wshl(1u32, 33u32);

        fn run() -> u64 {
            var fail: u64 = 0;
            if CT_SIN_H != 0.0f16.sin() { fail = fail + 1; }
            if CT_POWI_B != 2.0bf16.powi(4i32) { fail = fail + 2; }
            if (CT_CBRT - 27.0f64.cbrt()).abs() > 1.0e-12f64 { fail = fail + 4; }
            if (CT_HYPOT - 3.0f64.hypot(4.0f64)).abs() > 1.0e-12f64 { fail = fail + 8; }
            if (CT_TGAMMA - 5.0f64.tgamma()).abs() > 1.0e-11f64 { fail = fail + 16; }
            let (_, rt_quo) = 10.0f64.remquo(3.0f64);
            if CT_QUO != rt_quo or CT_QUO != 3i32 { fail = fail + 32; }
            if CT_NEXT_H.to_bits() != 1.0f16.next_up().to_bits() { fail = fail + 64; }
            let (_, rt_hi) = 0xFFFF_FFFFu32.widening_mul(0xFFFF_FFFFu32);
            if CT_MUL_HI != rt_hi or CT_MUL_HI != 0xFFFF_FFFEu32 { fail = fail + 128; }
            let (rt_sum, rt_ov) = 250u8.overflowing_add(10u8);
            if CT_OV != rt_ov or CT_WADD != rt_sum { fail = fail + 256; }
            if CT_WSHL != 1u32.wrapping_shl(33u32) or CT_WSHL != 2u32 { fail = fail + 512; }
            fail
        }
    "#;
    run_native_u64_zero(source, &["0", "3"]);
}

#[test]
fn char_unicode16_methods_encoding_and_iterators_native_e2e() {
    let source = r#"
        fn run() -> u64 {
            var fail: u64 = 0;

            -- len_utf16 and digits
            let emoji = char.from_u32(0x1F600u32) match { c? => c, null => 'A' };
            if 'A'.len_utf16() != 1usize or emoji.len_utf16() != 2usize { fail = fail + 1; }
            if not ('f'.to_digit(16u32) matches 15u32?) or 'g'.is_digit(16u32) { fail = fail + 2; }
            if not (char.from_digit(15u32, 16u32) matches 'f'?) or not (char.from_digit(16u32, 16u32) matches null) {
                fail = fail + 4;
            }

            -- Unicode 16.0 properties
            let nbsp = char.from_u32(0x00A0u32) match { c? => c, null => 'a' };
            let ideog_sp = char.from_u32(0x3000u32) match { c? => c, null => 'a' };
            let sharp_s = char.from_u32(0x00DFu32) match { c? => c, null => 'a' };
            let omega_upper = char.from_u32(0x03A9u32) match { c? => c, null => 'a' };
            let cjk_char = char.from_u32(0x4E2Du32) match { c? => c, null => '0' };
            let half_num = char.from_u32(0x00BDu32) match { c? => c, null => 'a' };
            let c1_ctrl = char.from_u32(0x0085u32) match { c? => c, null => 'a' };

            if not '\0'.is_control() or not c1_ctrl.is_control() or 'A'.is_control() { fail = fail + 8; }
            if not nbsp.is_whitespace() or not ideog_sp.is_whitespace() or 'A'.is_whitespace() { fail = fail + 16; }
            if not sharp_s.is_lowercase() or not sharp_s.is_alphabetic() { fail = fail + 32; }
            if not omega_upper.is_uppercase() or not cjk_char.is_alphabetic() { fail = fail + 64; }
            if not half_num.is_numeric() or not half_num.is_alphanumeric() { fail = fail + 128; }

            -- 1-to-many to_uppercase ('ß' -> "SS") and to_lowercase ('Ω' -> 'ω')
            var upper_count: usize = 0;
            var upper_all_s = true;
            for ch in sharp_s.to_uppercase() {
                if ch != 'S' { upper_all_s = false; }
                upper_count = upper_count + 1usize;
            }
            if upper_count != 2usize or not upper_all_s { fail = fail + 256; }

            var lower_code: u32 = 0u32;
            for ch in omega_upper.to_lowercase() {
                lower_code = ch.as_u32();
            }
            if lower_code != 0x03C9u32 { fail = fail + 512; }

            -- encode_utf8 (4-byte emoji + BufferTooSmall) & encode_utf16 (surrogate pair)
            var utf8_buf: Array<u8, 4> = [0u8, 0u8, 0u8, 0u8];
            let enc8_ok = emoji.encode_utf8(utf8_buf.as_slice()) match {
                s! => s.byte_length() == 4u64 and utf8_buf[0].* == 0xF0u8 and utf8_buf[3].* == 0x80u8,
                error _ => false,
            };
            if not enc8_ok { fail = fail + 1024; }
            var tiny_buf: Array<u8, 2> = [0u8, 0u8];
            let enc8_err = emoji.encode_utf8(tiny_buf.as_slice()) match {
                _! => false,
                error .BufferTooSmall => true,
            };
            if not enc8_err { fail = fail + 2048; }

            var utf16_buf: Array<u16, 2> = [0u16, 0u16];
            let enc16_ok = emoji.encode_utf16(utf16_buf.as_slice()) match {
                sl! => sl.len() == 2usize and utf16_buf[0].* == 0xD83Du16 and utf16_buf[1].* == 0xDE00u16,
                error _ => false,
            };
            if not enc16_ok { fail = fail + 4096; }

            -- escape_unicode / escape_default / escape_debug iterators
            var esc_u_len: usize = 0;
            for _ch in 'A'.escape_unicode() {
                esc_u_len = esc_u_len + 1usize;
            }
            -- "\u{41}" has 6 chars
            if esc_u_len != 6usize { fail = fail + 8192; }

            var esc_d_len: usize = 0;
            for _ch in '\n'.escape_default() {
                esc_d_len = esc_d_len + 1usize;
            }
            -- "\n" has 2 chars
            if esc_d_len != 2usize { fail = fail + 16384; }

            var esc_dbg_len: usize = 0;
            for _ch in '\0'.escape_debug() {
                esc_dbg_len = esc_dbg_len + 1usize;
            }
            -- "\0" has 2 chars
            if esc_dbg_len != 2usize { fail = fail + 32768; }
            fail
        }
    "#;
    run_native_u64_zero(source, &["0", "3"]);
}

#[test]
fn array_extensions_and_list_pattern_view_native_e2e() {
    let source = r#"
        enum MapErr {
            Boom,
        }

        struct DropBox {
            tag: u32,
            counter: *u32,
        }

        impl Drop for DropBox {
            fn drop(*self) {
                let p = self.counter.*;
                unsafe {
                    let cur = builtin.mem.read<u32>(p);
                    builtin.mem.write<u32>(p, cur + 1u32);
                }
            }
        }

        fn run() -> u64 {
            var fail: u64 = 0;

            -- swap, reverse, fill, fill_with, each_ref
            var xs: Array<u32, 4> = [1u32, 2u32, 3u32, 4u32];
            let _ = xs.swap(0usize, 3usize);
            if xs[0].* != 4u32 or xs[3].* != 1u32 { fail = fail + 1; }
            xs.reverse();
            if xs[0].* != 1u32 or xs[1].* != 3u32 or xs[2].* != 2u32 or xs[3].* != 4u32 { fail = fail + 2; }

            let refs = xs.each_ref();
            if unsafe { builtin.mem.read<u32>(refs[0].*) != 1u32 or builtin.mem.read<u32>(refs[3].*) != 4u32 } {
                fail = fail + 4;
            }

            xs.fill(9u32);
            if xs[0].* != 9u32 or xs[3].* != 9u32 { fail = fail + 8; }
            var seq: u32 = 10u32;
            xs.fill_with(|| -> u32 {
                let v = seq;
                seq = seq + 1u32;
                v
            });
            if xs[0].* != 10u32 or xs[3].* != 13u32 { fail = fail + 16; }

            -- map, zip, split_at, try_from_fn
            let doubled = xs.map(|v: u32| -> u32 { v * 2u32 });
            if doubled[0].* != 20u32 or doubled[3].* != 26u32 { fail = fail + 32; }

            let rhs_arr: Array<u32, 4> = [1u32, 2u32, 3u32, 4u32];
            let zipped = xs.zip(rhs_arr);
            var zip_sum: u32 = 0u32;
            for pair in zipped {
                let (za, zb) = pair;
                zip_sum = zip_sum + (za * zb);
            }
            -- 10*1 + 11*2 + 12*3 + 13*4 = 10 + 22 + 36 + 52 = 120
            if zip_sum != 120u32 { fail = fail + 64; }

            let (left, right) = xs.split_at<2, 2>();
            if left.len() != 2usize or right.len() != 2usize or left[1].* != 11u32 or right[0].* != 12u32 {
                fail = fail + 128;
            }

            -- try_map affine early-error drop safety (0 leaks, 0 double-drops)
            var src_drops: u32 = 0u32;
            var dst_drops: u32 = 0u32;
            let sp = src_drops.ref;
            let dp = dst_drops.ref;
            let affine_arr: Array<DropBox, 4> = [
                DropBox { tag: 0u32, counter: sp },
                DropBox { tag: 1u32, counter: sp },
                DropBox { tag: 2u32, counter: sp },
                DropBox { tag: 3u32, counter: sp },
            ];
            let err_hit = affine_arr.try_map(|item: DropBox| -> !MapErr DropBox {
                if item.tag == 2u32 {
                    return error MapErr.Boom;
                }
                DropBox { tag: item.tag + 10u32, counter: dp }
            }) match {
                _! => false,
                error .Boom => true,
            };
            -- All 4 source items dropped (0, 1, 2 inside closure; 3 by ArrayIter.drop),
            -- and 2 already-mapped dst items (0, 1) dropped by VariadicArrayBuffer.drop.
            if not err_hit or src_drops != 4u32 or dst_drops != 2u32 { fail = fail + 256; }

            -- try_from_fn early-error drop safety
            var fn_drops: u32 = 0u32;
            let fp = fn_drops.ref;
            let fn_err = Array<DropBox, 4>.try_from_fn(|i: usize| -> !MapErr DropBox {
                if i == 2usize {
                    return error MapErr.Boom;
                }
                DropBox { tag: 1u32, counter: fp }
            }) match {
                _! => false,
                error .Boom => true,
            };
            if not fn_err or fn_drops != 2u32 { fail = fail + 512; }

            -- ListPatternView on Array<i32, 4>
            let pat_arr: Array<i32, 4> = [10i32, 20i32, 30i32, 40i32];
            let pat_ok = pat_arr match {
                [10, second, ...rest] => second == 20i32 and rest.len() == 2usize and (rest.get(1usize) matches 40i32?),
                _ => false,
            };
            if not pat_ok { fail = fail + 1024; }
            fail
        }
    "#;
    run_native_u64_zero(source, &["0", "3"]);

    // Invalid split_at lengths must fail at compile time.
    let bad_split = r#"
        fn run() -> u32 {
            let xs: Array<u32, 5> = [1u32, 2u32, 3u32, 4u32, 5u32];
            let (l, _r) = xs.split_at<2, 2>();
            l[0].*
        }
    "#;
    let case = NativeCase::new(bad_split);
    let out = case.check();
    assert!(
        !out.status.success(),
        "expected compile-time rejection for Array.split_at length mismatch"
    );
}

#[test]
fn slice_algorithms_iterators_sorting_and_memory_view_native_e2e() {
    let source = r#"
        struct Pair {
            key: i32,
            order_id: i32,
        }

        impl Clone for Pair {
            fn clone(*self) -> Self {
                Pair { key: self.key.*, order_id: self.order_id.* }
            }
        }

        impl Copy for Pair {}

        fn run() -> u64 {
            var fail: u64 = 0;

            -- iter, chunks, chunks_exact, rchunks, rchunks_exact, windows
            var data: Array<i32, 5> = [1i32, 2i32, 3i32, 4i32, 5i32];
            let s = data.as_slice();
            var sum: i32 = 0i32;
            for p in s.iter() {
                sum = sum + p.*;
            }
            if sum != 15i32 { fail = fail + 1; }

            let sf_ok = s.split_first() match {
                pair? => {
                    let (h, t) = pair;
                    h.* == 1i32 and t.len() == 4usize
                },
                null => false,
            };
            let sl_ok = s.split_last() match {
                pair? => {
                    let (last, init) = pair;
                    last.* == 5i32 and init.len() == 4usize
                },
                null => false,
            };
            if not sf_ok or not sl_ok { fail = fail + 2; }

            var chunk_cnt: usize = 0;
            s.chunks(2usize) match {
                it? => {
                    for _c in it { chunk_cnt = chunk_cnt + 1usize; }
                },
                null => { fail = fail + 4; },
            }
            if chunk_cnt != 3usize { fail = fail + 4; }

            let exact_ok = s.chunks_exact(2usize) match {
                it? => {
                    let rem = it.remainder();
                    var cnt: usize = 0;
                    for _c in it { cnt = cnt + 1usize; }
                    cnt == 2usize and rem.len() == 1usize and (rem.get(0usize) matches 5i32?)
                },
                null => false,
            };
            if not exact_ok { fail = fail + 8; }

            var win_sum: i32 = 0i32;
            s.windows(3usize) match {
                it? => {
                    for w in it {
                        win_sum = win_sum + (w.get(0usize) match { v? => v, null => 0i32 });
                    }
                },
                null => { fail = fail + 16; },
            }
            -- windows of 3: [1,2,3], [2,3,4], [3,4,5] -> first elements sum = 6
            if win_sum != 6i32 { fail = fail + 16; }

            -- starts_with / ends_with / contains (distinct buffers -> value equality!)
            let prefix: Array<i32, 2> = [1i32, 2i32];
            let suffix: Array<i32, 2> = [4i32, 5i32];
            let target: i32 = 3i32;
            if not s.starts_with(prefix.as_slice()) or not s.ends_with(suffix.as_slice()) or not s.contains(target.ref) {
                fail = fail + 32;
            }

            -- binary_search, binary_search_by_key, partition_point
            let k4: i32 = 4i32;
            let k6: i32 = 6i32;
            if not (s.binary_search(k4.ref) matches .found(3usize)) { fail = fail + 64; }
            if not (s.binary_search(k6.ref) matches .not_found(5usize)) { fail = fail + 128; }
            if s.partition_point(|x: *i32| -> bool { x.* < 4i32 }) != 3usize { fail = fail + 256; }

            -- rotate_left, rotate_right, reverse, swap_with_slice, copy_from_slice
            s.rotate_left(2usize);
            -- [3, 4, 5, 1, 2]
            if data[0].* != 3i32 or data[4].* != 2i32 { fail = fail + 512; }
            s.rotate_right(2usize);
            -- back to [1, 2, 3, 4, 5]
            if data[0].* != 1i32 or data[4].* != 5i32 { fail = fail + 1024; }

            var other: Array<i32, 5> = [10i32, 20i32, 30i32, 40i32, 50i32];
            let os = other.as_slice();
            if not (s.swap_with_slice(os.ref) matches ()?) or data[0].* != 10i32 or other[0].* != 1i32 {
                fail = fail + 2048;
            }
            -- Overlapping swap_with_slice must return null
            if not (s.swap_with_slice(s.ref) matches null) { fail = fail + 4096; }

            var dst: Array<i32, 5> = [0i32, 0i32, 0i32, 0i32, 0i32];
            let ds = dst.as_slice();
            let copy_ok = ds.copy_from_slice(os) match {
                ()! => dst[4].* == 5i32,
                error _ => false,
            };
            if not copy_ok { fail = fail + 8192; }

            -- Stable sort_by_key preserves relative order of equal keys!
            var pairs: Array<Pair, 6> = [
                Pair { key: 2i32, order_id: 1i32 },
                Pair { key: 1i32, order_id: 1i32 },
                Pair { key: 2i32, order_id: 2i32 },
                Pair { key: 1i32, order_id: 2i32 },
                Pair { key: 2i32, order_id: 3i32 },
                Pair { key: 0i32, order_id: 1i32 },
            ];
            let ps = pairs.as_slice();
            ps.sort_by_key(|p: *Pair| -> i32 { p.key.* });
            if pairs[0].*.key != 0i32
                or pairs[1].*.key != 1i32 or pairs[1].*.order_id != 1i32
                or pairs[2].*.key != 1i32 or pairs[2].*.order_id != 2i32
                or pairs[3].*.key != 2i32 or pairs[3].*.order_id != 1i32
                or pairs[4].*.key != 2i32 or pairs[4].*.order_id != 2i32
                or pairs[5].*.key != 2i32 or pairs[5].*.order_id != 3i32
            {
                fail = fail + 16384;
            }

            -- sort_unstable & select_nth_unstable & Ord for Slice
            var unsorted: Array<i32, 7> = [9i32, 2i32, 7i32, 1i32, 5i32, 8i32, 3i32];
            let us = unsorted.as_slice();
            let kth_ok = us.select_nth_unstable(3usize) match {
                triple? => {
                    let (_, pivot, _) = triple;
                    pivot.* == 5i32
                },
                null => false,
            };
            if not kth_ok { fail = fail + 32768; }
            us.sort_unstable();
            if unsorted[0].* != 1i32 or unsorted[3].* != 5i32 or unsorted[6].* != 9i32 {
                fail = fail + 65536;
            }
            let a_arr: Array<i32, 3> = [1i32, 2i32, 3i32];
            let b_arr: Array<i32, 3> = [1i32, 2i32, 4i32];
            if not (a_arr.as_slice() < b_arr.as_slice()) { fail = fail + 131072; }
            fail
        }
    "#;
    run_native_u64_zero(source, &["0", "3"]);
}

#[test]
fn builtin_mem_volatile_unaligned_and_carriers_native_e2e() {
    let source = r#"
        use builtin.mem.{Align, Layout, ManuallyDrop, MaybeUninit, NonNull, ptr_addr, target};
        use std.hash.DefaultHasher;

        fn run() -> u64 {
            var fail: u64 = 0;

            -- Align & Layout extensions (of, new_unchecked, Eq, Hash)
            let a1 = Align.of<u64>();
            let a2 = unsafe { Align.new_unchecked(Type.align_of(u64)) };
            if a1 != a2 or a1.as_usize() != Type.align_of(u64) { fail = fail + 1; }

            let l1 = Layout.of<u64>() match { v? => v, null => return 2 };
            let l2 = Layout.new(8u64, 8u64) match { v? => v, null => return 2 };
            var h1 = DefaultHasher.new();
            var h2 = DefaultHasher.new();
            l1.hash(h1.ref);
            l2.hash(h2.ref);
            if l1 != l2 or h1.finish() != h2.finish() { fail = fail + 4; }

            -- NonNull (addr, as_ref, offset)
            var nums: Array<u32, 3> = [10u32, 20u32, 30u32];
            let nn0 = unsafe { NonNull<u32>.new(nums.as_mut_ptr()) } match {
                p? => p,
                null => return 8,
            };
            let nn2 = unsafe { nn0.offset(2isize) };
            let nn1 = unsafe { nn2.offset(-1isize) };
            if nn0.addr() == 0usize or unsafe { nn1.as_ref().* != 20u32 } or unsafe { nn2.read() != 30u32 } {
                fail = fail + 16;
            }

            -- ManuallyDrop.as_ptr
            var md = ManuallyDrop<u32>.new(77u32);
            if unsafe { md.as_ptr().* != 77u32 } { fail = fail + 32; }
            if ManuallyDrop<u32>.into_inner(md) != 77u32 { fail = fail + 64; }

            -- MaybeUninit.uninit_array & array_assume_init
            var uninit_arr = unsafe { MaybeUninit<u32>.uninit_array<4>() };
            var i: usize = 0;
            while i < 4usize {
                let slot = uninit_arr.get_ref(i) match { p? => p, null => return 128 };
                unsafe { let _ = slot.write((i * 10usize)'bitvec[0..32].as(u32)); }
                i = i + 1usize;
            }
            let init_arr = unsafe { MaybeUninit<u32>.array_assume_init<4>(uninit_arr) };
            if init_arr[0].* != 0u32 or init_arr[3].* != 30u32 { fail = fail + 256; }

            -- Volatile read / write via host memory intrinsic
            var mmio_slot: u32 = 0x12345678u32;
            let mmio_addr = unsafe { ptr_addr<u32>(mmio_slot.ref) };
            unsafe { target.Memory.volatile_write'intrinsic(mmio_addr, 0xCAFEBABEu32); }
            let v_read = unsafe { target.Memory.volatile_read'intrinsic(mmio_addr).as(u32) };
            if v_read != 0xCAFEBABEu32 { fail = fail + 512; }

            -- Unaligned read / write at odd byte offset +1 in a byte array
            var raw_bytes: Array<u8, 8> = [0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8];
            let odd_addr = unsafe { ptr_addr<u8>(raw_bytes.as_mut_ptr()) } + 1usize;
            unsafe { target.Memory.write_unaligned'intrinsic(odd_addr, 0xA1B2C3D4u32); }
            let u_read = unsafe { target.Memory.read_unaligned'intrinsic(odd_addr).as(u32) };
            if u_read != 0xA1B2C3D4u32 { fail = fail + 1024; }
            fail
        }
    "#;
    run_native_u64_zero(source, &["0", "3"]);
}
