# Issue 0204: `builtin.math` Half-Float (`f16`/`bf16`) `nextafter` Broken, `fma` Double-Rounds, and Comptime Math Diverges from Runtime

- **Severity**: Sev-1 (Silent IEEE-754 arithmetic corruption + Z3-proven FMA double-rounding + comptime-vs-runtime divergence)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490) via `e79036ea`, `b07626f2`. Originally: Open on `dev@ba924ba9` (`luna-s1-wave18`)
- **Affected Subsystem**:
  - `compiler/luna/src/host/llvm_capi_builder.rs:6693-6736` (`nextafter` promotes `f16`/`bf16` to `f32` and calls `nextafterf`)
  - `library/builtin/numeric/math_intrinsics.fl:95-105` (`fma` widens `f16`/`bf16` through `f32`)
  - `library/builtin/numeric/math_ext.fl:199-285` (`fdim`/`nextafter`/`erf`/`erfc`/`tgamma`/`lgamma`/`remquo` pass `f16`/`bf16` directly to backend)
  - `compiler/comptime_vm/src/vm.rs:5222-5326` (`ldexp`, `fma`, `minimumnum`, `maximumnum`, `isnormal`, `issubnormal`)

## Authoritative Contract

- `library/builtin/numeric/math_intrinsics.fl:8`:
  > `fma performs one fused rounding; it is not a multiply followed by an add.`
- `library/builtin/numeric/math_intrinsics.fl:443-444`:
  > `LLVM minimumNumber/maximumNumber: any single NaN yields to a number. Signed zeros are ordered -0.0 < +0.0.`
- `library/builtin/numeric/math_intrinsics.fl:497-506`:
  > `isnormal`: Positive or negative normal values; excludes zero, subnormals, infinity and NaNs.
  > `issubnormal`: Positive or negative subnormal values, without treating them as zero.
- IEEE-754 `nextafter(x, y)` must return the next representable value of type `T` after `x` in the direction of `y` (for `x != y` and finite `x`, `nextafter(x, y) != x`).
- Pure comptime evaluation must agree with runtime IEEE-754 semantics for the operand's actual float type `T`.

## Three Confirmed Bugs

### Bug A: `builtin.math.nextafter` on `f16` and `bf16` returns `x` unchanged for every finite normal value
In `compiler/luna/src/host/llvm_capi_builder.rs:6693-6736`, `"nextafter"` is grouped with `"atan2" | "hypot" | "fdim"` and promotes `LLVM_HALF_TYPE_KIND | LLVM_BFLOAT_TYPE_KIND` to `f32`, calls C `nextafterf(f32(x), f32(y))`, and truncates back to `f16`/`bf16`:
- Stepping `1.0f16` (`0x3C00`) by 1 `f32` ULP (`2^-23`) gives `1.0 + 2^-23`, which is `2^-13` of an `f16` ULP (`2^-10`). Truncating back to `f16` rounds straight back to **`1.0f16` (`0x3C00`)**!
- Same for `bf16`: `nextafter(1.0bf16, 2.0bf16)` returns **`1.0bf16` (`0x3F80`)** instead of **`0x3F81`** (`1.0 + 2^-7`).
- Every finite normal `f16` and `bf16` value with `x != y` returns `x` unchanged!

### Bug B: `builtin.math.fma` on `f16` and `bf16` violates single-rounding via `f32` double-rounding (Z3 SAT)
`library/builtin/numeric/math_intrinsics.fl:100-101` computes:
```flurry
inline if T == f16 or T == bf16 {
    unsafe { target.Scalar.fma'intrinsic(a.as(f32), b.as(f32), c.as(f32)).as(f32).as(T) }
}
```
Because `f32` has only 24 significand bits (while `a * b + c` can land near a halfway tie of `f16`/`bf16` after an intermediate `f32` rounding), this **double-rounds** and produces the wrong bit pattern.

Z3 IEEE-754 FP counterexamples (`tmp/formals/deep-audit/round-84a05d05/w63_wave3/verify_w63_soundness.py`):
- **`f16`**: `a = 0x1838`, `b = 0x83cb`, `c = 0x1000` -> exact IEEE-754 `fma_f16 = 0x0fff`, actual `via_f32 = 0x1000`.
- **`bf16`**: `a = 0xd9d6`, `b = 0x000c`, `c = 0x8080` -> exact IEEE-754 `fma_bf16 = 0x9921`, actual `via_f32 = 0x9920`.

### Bug C: `comptime_vm` widens all floats to `f64` before `issubnormal`/`isnormal`/`ldexp`/`fma`, diverging from runtime
In `compiler/comptime_vm/src/vm.rs:5222-5326`:
1. **`issubnormal` / `isnormal` (`vm.rs:5315-5322`)**: Calls `read_f64(self, 0)` (widening `f16`/`bf16`/`f32` to `f64`) BEFORE calling `x.is_subnormal()` / `x.is_normal()`. Because every `f32`, `f16`, and `bf16` subnormal is a **normal** `f64`, comptime returns `issubnormal == false` and `isnormal == true`, directly contradicting runtime (`true` / `false`)!
2. **`ldexp` (`vm.rs:5222-5226`)**: Computes `a * (2.0f64).powi(e)`. For `a = 1.0e-300f64, e = 1500`, `(2.0f64).powi(1500)` overflows to `+Inf`, returning `+Inf` in comptime while runtime `ldexp` returns finite `~3.5e+151` (and symmetrically underflows to `0.0` for `a = 1.0e300f64, e = -1500`).
3. **`fma` (`vm.rs:5232-5237`)**: Computes `f64::mul_add` then narrows to `f32`/`f16`/`bf16`, double-rounding `f32` FMA compared to runtime `llvm.fma.f32`.
4. **`minimumnum` / `maximumnum` (`vm.rs:5293-5302`)**: Uses Rust `f64::min` / `f64::max`, which does not guarantee IEEE 754-2019 signed-zero ordering `-0.0 < +0.0` (Rust `f64::min` leaves `min(+0.0, -0.0)` unspecified).

## Minimal Self-Contained Repros

### Repro 1 (`nextafter` & `fma` on `f16`/`bf16`): `w63_3d_half_nextafter_fma.fl`
```flurry
pub fn main() -> i32 {
    var bugs = 0;

    let na16 = builtin.math.f16_to_bits(builtin.math.nextafter(1.0f16, 2.0f16));
    if na16 == 0x3C00u16 { bugs = bugs + 1; }
    let nab16 = builtin.math.bf16_to_bits(builtin.math.nextafter(1.0bf16, 2.0bf16));
    if nab16 == 0x3F80u16 { bugs = bugs + 2; }

    let fma16 = builtin.math.f16_to_bits(builtin.math.fma(
        builtin.math.f16_from_bits(0x1838u16),
        builtin.math.f16_from_bits(0x83CBu16),
        builtin.math.f16_from_bits(0x1000u16),
    ));
    if fma16 != 0x0FFFu16 { bugs = bugs + 4; }
    let fmab16 = builtin.math.bf16_to_bits(builtin.math.fma(
        builtin.math.bf16_from_bits(0xD9D6u16),
        builtin.math.bf16_from_bits(0x000Cu16),
        builtin.math.bf16_from_bits(0x8080u16),
    ));
    if fmab16 != 0x9921u16 { bugs = bugs + 8; }

    bugs
}
```

### Repro 2 (Comptime vs Runtime divergence): `w63_3e_comptime_math_diverge.fl`
```flurry
const CT_F32_SUB: bool = unsafe { builtin.math.target.Scalar.issubnormal'intrinsic(1.0e-40f32).as(bool) };
const CT_F32_NORM: bool = unsafe { builtin.math.target.Scalar.isnormal'intrinsic(1.0e-40f32).as(bool) };
const CT_F16_SUB: bool = unsafe { builtin.math.target.Scalar.issubnormal'intrinsic(1.0e-6f16).as(bool) };
const CT_LDEXP_FIN: bool = unsafe { builtin.math.target.Scalar.isfinite'intrinsic(
    builtin.math.target.Scalar.ldexp'intrinsic(1.0e-300f64, 1500).as(f64)
).as(bool) };

fn rt_f32_sub(x: f32) -> bool { builtin.math.issubnormal(x) }
fn rt_f32_norm(x: f32) -> bool { builtin.math.isnormal(x) }
fn rt_f16_sub(x: f16) -> bool { builtin.math.issubnormal(x) }
fn rt_ldexp_fin(x: f64, e: i32) -> bool { builtin.math.isfinite(builtin.math.ldexp(x, e)) }

pub fn main() -> i32 {
    var mask = 0;
    if CT_F32_SUB != rt_f32_sub(1.0e-40f32) { mask = mask + 1; }
    if CT_F32_NORM != rt_f32_norm(1.0e-40f32) { mask = mask + 2; }
    if CT_F16_SUB != rt_f16_sub(1.0e-6f16) { mask = mask + 4; }
    if CT_LDEXP_FIN != rt_ldexp_fin(1.0e-300f64, 1500) { mask = mask + 16; }
    mask
}
```

## Exact Expected vs Actual Output

- **`w63_3d_half_nextafter_fma.fl`**:
  - Expected: `O0=0`, `O2=0`
  - Actual: **`O0=15`** (`1+2+4+8`), **`O2=15`** (all 4 fail!)
- **`w63_3e_comptime_math_diverge.fl`** (including `minimumnum` bit 8 from Issue 0203):
  - Expected: `O0=0`, `O2=0`
  - Actual: **`O0=31`**, **`O2=23`** (`1+2+4+16` all diverge between comptime and runtime!)

## Recommended Fix

1. **`nextafter` on `f16` / `bf16`**: Implement native 16-bit integer-representation ULP stepping (handle NaN, `x == y`, `x == ±0.0 -> ±0x0001`, magnitude increment/decrement on the `u16` IEEE-754 representation) in `llvm_capi_builder.rs` (or directly in `library/builtin/numeric/math_ext.fl` via `f16_to_bits`/`bf16_to_bits`), NEVER via `nextafterf`!
2. **`fma` on `f16` / `bf16`**: Emit native single-rounding FMA (either `@llvm.fma.f16` where supported, or exact-product + sticky-bit round-to-odd in `f64` before final rounding to `f16`/`bf16`, which is mathematically proven free of double-rounding for all `f16` and `bf16` triples).
3. **`comptime_vm/src/vm.rs`**: Dispatch `isnormal` / `issubnormal` on the operand's actual float type's bit representation (`f16`/`bf16`/`f32`/`f64`, matching `llvm_capi_builder.rs:6558-6570`), implement `ldexp` via exponent-split / libm `ldexp` (never `a * 2.0f64.powi(e)`), dispatch `fma` at native precision (`f32::mul_add` for `f32`, single-rounded for `f16`/`bf16`), and enforce `-0.0 < +0.0` explicitly in `minimumnum`/`maximumnum`.
