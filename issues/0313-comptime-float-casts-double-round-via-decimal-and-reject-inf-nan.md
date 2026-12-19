# Issue 0313: Comptime Float-to-Float Casts Route Through `format!("{f:?}") -> DecimalValue`, Causing IEEE-754 Double-Rounding Corruption and False Rejection of `Inf`/`NaN`

- **Severity**: Sev-0 (Silent IEEE-754 comptime-vs-runtime divergence on basic finite casts like `(1.0f64 + 1.0f64 / 16777216.0f64).as(f32)` and `f32::MAX + 0.5 ULP` -> finite vs `+inf`, plus false comptime `E2503` rejection of every `Inf`/`NaN` float cast)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490) via `f9e2bf73`. Originally: Open on `luna-s1-upstream1` (`dev@6db02240`)
- **Affected Subsystem**:
  - `compiler/comptime_vm/src/ops_kernel.rs:1002-1021` (`eval_unary_conv` for `PrimitiveConvert` to `F16`/`Bf16`/`F32`/`F64` unconditionally converts through `to_decimal_for_conv`)
  - `compiler/comptime_vm/src/ops_kernel.rs:1101-1134` (`to_decimal_for_conv` rejects `!f.is_finite()` with `VmError::IntegerOverflow` and converts finite `f32`/`f64` via `format!("{f:?}")` -> `DecimalValue::parse_literal`)

## Authoritative Specification
- `docs/type-system/primitives.md` & `docs/comptime/index.md` & IEEE 754-2008 §5.4.1 (`convertFormat`):
  - Machine float-to-float conversions (`f64.as(f32)`, `f32.as(f64)`, `f64.as(f16)`, `f32.as(bf16)`, etc.) MUST perform a single IEEE-754 round-to-nearest-even conversion, preserve `±0.0`, `±inf`, and `NaN`, and agree bit-for-bit between comptime and runtime.

## Minimal Self-Contained Repros

### Repro 1 (`w93_13e_clean_double_round.fl` — Silent Comptime-vs-Runtime Divergence via Double-Rounding)
```flurry
-- 1.0 + 2^-24 is the exact midpoint between 1.0f32 (even) and 1.0 + 2^-23 (odd).
-- IEEE-754 f64->f32 round-to-nearest-even MUST give 1.0f32 (0x3f800000)!
const CT_MID: f32 = (1.0f64 + 1.0f64 / 16777216.0f64).as(f32);

-- f32::MAX + 0.5 ULP (0x47effffff0000000) MUST round to +inf (0x7f800000) in IEEE-754 f64->f32!
const CT_MAX_HALF: f32 = ((0x47effffff0000000u64'bitvec).as(f64)).as(f32);

^attrs.compilation.inline_never
fn rt_mid(x: f64) -> f32 {
    x.as(f32)
}

^attrs.compilation.inline_never
fn rt_max_half(u: u64) -> f32 {
    ((u'bitvec).as(f64)).as(f32)
}

fn main() -> i32 {
    let r1 = rt_mid(1.0f64 + 1.0f64 / 16777216.0f64);
    let r2 = rt_max_half(0x47effffff0000000u64);
    var bad: i32 = 0;
    if CT_MID != r1 and r1 == 1.0f32 { bad = bad + 1; }
    if CT_MAX_HALF != r2 and r2 > 1.0e38f32 and CT_MAX_HALF < r2 { bad = bad + 2; }
    bad
}
```

### Repro 2 (`w93_13a2_ct_float_inf_nan_cast.fl` — False Comptime Rejection of `Inf` and `NaN` Casts)
```flurry
const CT_INF: f64 = (1.0f32 / 0.0f32).as(f64);
const CT_NAN: f32 = (0.0f64 / 0.0f64).as(f32);
fn main() -> i32 {
    if CT_INF > 1.0e300f64 and CT_NAN != CT_NAN { 0 } else { 1 }
}
```

## Exact Expected vs Actual Output (`luna-s1-upstream1`, `dev@6db02240`)
- **Repro 1 (`w93_13e_clean_double_round.fl`)**:
  - `luna check`: exit `0`
  - **Expected**: exit `0` (`CT_MID == r1 == 1.0f32` and `CT_MAX_HALF == r2 == +inf`).
  - **Actual**: **`-O0` exit `3`, `-O2` exit `3`** — BOTH diverge!
    - `CT_MID` evaluates to `1.0000001f32` (`0x3f800001`) while `rt_mid` evaluates to `1.0f32` (`0x3f800000`).
    - `CT_MAX_HALF` evaluates to finite `f32::MAX` (`0x7f7fffff`) while `rt_max_half` evaluates to `+inf` (`0x7f800000`).
- **Repro 2 (`w93_13a2_ct_float_inf_nan_cast.fl`)**:
  - **Expected**: `luna check` exit `0`, runtime exit `0`.
  - **Actual**: `luna check` fails with exit `1`:
    ```text
    [E2503] Error: const evaluation failed for `CT_INF`: integer overflow during comptime evaluation
    [E2503] Error: const evaluation failed for `CT_NAN`: integer overflow during comptime evaluation
    ```

## Root Cause Analysis
In `compiler/comptime_vm/src/ops_kernel.rs:1002-1021` and `1113-1128`:
```rust
TermData::ValFloat64(bits) => {
    let f = f64::from_bits(bits);
    if !f.is_finite() {
        return Err(VmError::IntegerOverflow);
    }
    let s = format!("{f:?}");
    Ok(budget.with_runtime_budget(|b| DecimalValue::parse_literal(&s, b))?)
}
```
1. Converting an IEEE binary float (`f64`/`f32`/`f16`/`bf16`) to another IEEE binary float via `format!("{f:?}") -> DecimalValue::parse_literal -> to_f32_bits` introduces a **lossy shortest-decimal intermediate rounding step**.
2. For `x = 1.0 + 2^-24 = 1.000000059604644775390625` (exact binary32 midpoint with even lower neighbor `1.0`), `format!("{x:?}")` produces `"1.0000000596046448"` (strictly greater than the midpoint), causing `DecimalValue::to_f32_bits` to round UP to `0x3f800001` instead of DOWN to `0x3f800000`!
3. Similarly, for `f32::MAX + 0.5 ULP` (`0x47effffff0000000`), `format!("{x:?}")` produces `"3.4028235677973366e38"` (strictly below the exact midpoint `3.40282356779733661637...e38`), rounding DOWN to finite `f32::MAX` instead of `+inf`!
4. And because `to_decimal_for_conv` rejects `!f.is_finite()` with `VmError::IntegerOverflow`, every comptime `Inf`/`NaN` float-to-float cast fails with a bogus integer-overflow error.
5. **Fix**: Handle IEEE binary float-to-float conversions directly in binary (`f32::from_bits(b) as f64`, `f64::from_bits(b) as f32`, `Float16Format::from_f64`/`to_f64`, etc.) without going through `DecimalValue` (reserve `to_decimal_for_conv` strictly for exact arbitrary-precision `Float` decimals and integers).

## Formal Verification (`verify_w93_soundness.py`)
- **SAT (bug)**: In Z3 exact rational arithmetic, `x_exact = 1 + 2^-24 == midpoint` (rounds DOWN to even `1.0`), while decimal intermediate `10000000596046448 / 10^16 > midpoint` (rounds UP to `1.0 + 2^-23`).
- **UNSAT (fix)**: Using Z3 `FPSort` (`Float64`, `Float32`), direct `fpToFP(RNE(), x, Float32())` matches runtime `fptrunc` across all `2^64` bit patterns (finite, subnormal, `±0.0`, `±inf`, `NaN`).
