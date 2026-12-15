//! Scalar half-precision operations that require a single destination rounding.
use super::*;

impl ActiveModule {
    /// The product of two finite halves is exact in binary64, including
    /// bf16 subnormals. TwoSum represents the unrounded sum as two doubles.
    /// Round to odd at binary32 precision before the final nearest-even
    /// rounding so even a very small residual breaks a midpoint tie.
    pub(super) fn half_fma(
        &self,
        format: IeeeFormat,
        operands: [LLVMValueRef; 3],
        name: *const c_char,
    ) -> LLVMValueRef {
        let sym = &self.engine.sym;
        let builder = self.builder;
        unsafe {
            let ft = (sym.type_of)(operands[0]);
            let wide = (sym.double_type_in_context)(self.context);
            let single = (sym.float_type_in_context)(self.context);
            let i32_ty = (sym.int_type_in_context)(self.context, 32);
            let i16_ty = (sym.int_type_in_context)(self.context, 16);
            let int = |n| (sym.const_int)(i32_ty, n, 0);
            let bitcast = |x, ty| (sym.build_bit_cast)(builder, x, ty, c"fma.bits".as_ptr());
            let add = |x, y| (sym.build_fadd)(builder, x, y, c"fma.add".as_ptr());
            let sub = |x, y| (sym.build_fsub)(builder, x, y, c"fma.sub".as_ptr());
            let [a, b, c] = operands.map(|x| {
                let v = if format == IeeeFormat::Bf16 {
                    // Expanding the encoding also preserves subnormal inputs on
                    // targets whose native bf16 operations flush them to zero.
                    let raw =
                        (sym.build_zext)(builder, bitcast(x, i16_ty), i32_ty, c"bf.raw".as_ptr());
                    bitcast(
                        (sym.build_shl)(builder, raw, int(16), c"bf.wide".as_ptr()),
                        single,
                    )
                } else {
                    x
                };
                (sym.build_fp_ext)(builder, v, wide, c"fma.wide".as_ptr())
            });
            let product = (sym.build_fmul)(builder, a, b, c"fma.product".as_ptr());
            let sum = add(product, c);
            let z = sub(sum, product);
            let residual = add(sub(product, sub(sum, z)), sub(c, z));

            // If the rounded single is even and inexact, move one binary32
            // step toward the exact result. This makes the discarded tail
            // sticky without disturbing exactly representable midpoints.
            let nearest = (sym.build_fp_trunc)(builder, sum, single, c"fma.nearest".as_ptr());
            let restored = (sym.build_fp_ext)(builder, nearest, wide, c"fma.restored".as_ptr());
            let error = add(sub(sum, restored), residual);
            let raw = bitcast(nearest, i32_ty);
            let zero = (sym.const_real)(wide, 0.0);
            let positive =
                (sym.build_fcmp)(builder, LLVM_REAL_OGT, error, zero, c"fma.up".as_ptr());
            let negative =
                (sym.build_icmp)(builder, LLVM_INT_SLT, raw, int(0), c"fma.neg".as_ptr());
            let increase = (sym.build_xor)(builder, positive, negative, c"fma.inc".as_ptr());
            let delta = (sym.build_select)(
                builder,
                increase,
                int(1),
                int(u64::MAX),
                c"fma.delta".as_ptr(),
            );
            let adjacent = (sym.build_add)(builder, raw, delta, c"fma.adjacent".as_ptr());
            let low = (sym.build_and)(builder, raw, int(1), c"fma.low".as_ptr());
            let even = (sym.build_icmp)(builder, LLVM_INT_EQ, low, int(0), c"fma.even".as_ptr());
            let inexact =
                (sym.build_fcmp)(builder, LLVM_REAL_ONE, error, zero, c"fma.inexact".as_ptr());
            let adjust = (sym.build_and)(builder, even, inexact, c"fma.adjust".as_ptr());
            let odd = (sym.build_select)(builder, adjust, adjacent, raw, c"fma.odd".as_ptr());

            let rounded = if format == IeeeFormat::Bf16 {
                // RNE on the high word. Keep tiny results on targets where
                // conversion instructions discard all bf16 subnormals.
                let high = (sym.build_lshr)(builder, odd, int(16), c"bf.high".as_ptr());
                let lsb = (sym.build_and)(builder, high, int(1), c"bf.lsb".as_ptr());
                let bias = (sym.build_add)(builder, int(0x7fff), lsb, c"bf.bias".as_ptr());
                let biased = (sym.build_add)(builder, odd, bias, c"bf.biased".as_ptr());
                let result = (sym.build_lshr)(builder, biased, int(16), c"bf.round".as_ptr());
                (sym.build_trunc)(builder, result, i16_ty, c"bf.short".as_ptr())
            } else {
                bitcast(
                    (sym.build_fp_trunc)(builder, bitcast(odd, single), ft, c"hf.round".as_ptr()),
                    i16_ty,
                )
            };
            let nan = (sym.build_fcmp)(builder, LLVM_REAL_UNO, sum, sum, c"fma.nan".as_ptr());
            let quiet = (sym.const_int)(i16_ty, format.quiet_nan(), 0);
            let bits = (sym.build_select)(builder, nan, quiet, rounded, c"fma.result".as_ptr());
            (sym.build_bit_cast)(builder, bits, ft, name)
        }
    }
}
