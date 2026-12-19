# Issue 0291: `comptime_vm` `PrimitiveConvert` (`.as(T)`) Rejects Valid Truncating/Sign-Converting Integer Casts and All Float/Bool/Char-to-Int Casts (Comptime-vs-Runtime Divergence)

- **Severity**: Sev-1 (Pervasive comptime-vs-runtime semantic divergence: valid Flurry `.as(T)` casts that succeed cleanly at runtime fail with `E2503` during `const`/`comptime` evaluation)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490) via `52709122`. Originally: Open on `luna-s1-astra2` (`dev@f5b1ca64`)
- **Affected Subsystem**:
  - `compiler/comptime_vm/src/val_ops.rs:1544-1561` (`eval_unary_conv_val` lumps `UnaryConvOp::PrimitiveConvert` with checked `TryIntegerConvert` / `ComptimeIntegerConvert`)
  - `compiler/comptime_vm/src/ops_kernel.rs:991-996` (`eval_unary_conv` delegates `PrimitiveConvert` to checked `to_machine_int`, which rejects out-of-range ints AND fails with `TypeMismatch` on `ValFloat32`/`ValFloat64`/`ValBool`/`ValChar`)

## Authoritative Specification
- `docs/comptime/index.md` & `docs/type/index.md`:
  - Comptime evaluation of pure primitive `.as(T)` conversions (`UnaryConvOp::PrimitiveConvert`) MUST agree with runtime evaluation:
    - Integer-to-integer `.as(T)` performs two's-complement truncation / sign-or-zero extension (`300u32.as(u8) == 44u8`, `(-1i8).as(u64) == 0xFFFFFFFFFFFFFFFFu64`, `255u8.as(i8) == -1i8`).
    - Finite float-to-integer `.as(T)` truncates toward zero (`(42.9f64).as(i32) == 42i32`, `(42.9f32).as(i32) == 42i32`).
    - `bool.as(Int)` yields `0`/`1`, and `char.as(u32)` yields the Unicode scalar value (`'A'.as(u32) == 65u32`).

## Minimal Self-Contained Repros

### Repro A — Truncating & Sign-Converting Integer `.as(T)` Fails in `const` (`w87_6c_comptime_primitive_as_cast.fl`)
```flurry
const A: u8 = 300u32.as(u8);
const B: u64 = (-1i8).as(u64);
const C: i8 = 255u8.as(i8);

fn main() -> i32 {
    return A.as(i32);
}
```

### Repro B — Float-to-Int `.as(T)` Fails in `const` (`w87_6d_comptime_float_to_int_as_cast.fl`)
```flurry
const F_TO_I: i32 = (42.9f64).as(i32);
const F32_TO_I: i32 = (42.9f32).as(i32);

fn main() -> i32 {
    return F_TO_I + F32_TO_I;
}
```

### Repro C — `bool.as(i32)` and `char.as(u32)` Fail in `const` (`w87_6e_comptime_bool_char_as_cast.fl`)
```flurry
const B_TO_I: i32 = true.as(i32);
const C_TO_U: u32 = 'A'.as(u32);

fn main() -> i32 {
    return B_TO_I + C_TO_U.as(i32);
}
```

## Exact Expected vs Actual
Tested on `tmp/formals/deep-audit/luna-s1-astra2 --sysroot tmp/formals/deep-audit/library-s1-astra2` (`dev@f5b1ca64`):
- **Expected**: All three files pass `luna check` and match runtime semantics (`A == 44u8`, `B == 0xFFFFFFFFFFFFFFFFu64`, `C == -1i8`, `F_TO_I == 42i32`, `F32_TO_I == 42i32`, `B_TO_I == 1i32`, `C_TO_U == 65u32`).
- **Actual**: All three fail `luna check` with `E2503`:
  - Repro A: `[E2503] integer overflow during comptime evaluation` on `300u32.as(u8)`, `(-1i8).as(u64)`, and `255u8.as(i8)`!
  - Repro B: `[E2503] type mismatch (expected integer value): got ValFloat64(...)` / `got ValFloat32(...)`!
  - Repro C: `[E2503] type mismatch (expected integer value): got ValBool(true)` / `got ValChar('A')`!

## Formal Z3 Proof
Verified in `tmp/formals/deep-audit/round-84a05d05/w87_wave27/verify_w87_soundness.py::verify_0291_comptime_runtime_primitive_convert_divergence`:
- Counterexample: `[x = 300, comptime_uses_truncating_convert = False]` (SAT).
- Fix soundness: `comptime_uses_truncating_convert == True` proves comptime/runtime divergence UNSAT.

## Root Cause Analysis
1. In `compiler/comptime_vm/src/val_ops.rs:1544-1561`, `eval_unary_conv_val` merges `UnaryConvOp::PrimitiveConvert` with `TryIntegerConvert` and `ComptimeIntegerConvert`, calling range-checked `MachineInteger::from_signed` / `u128::try_from` / `MachineInteger::from_unsigned` instead of two's-complement truncation/extension (`from_bits`).
2. In `compiler/comptime_vm/src/ops_kernel.rs:991-996`, `eval_unary_conv` likewise routes `PrimitiveConvert` to `to_machine_int`, which only accepts `ValInt` and returns `VmError::TypeMismatch` on `ValFloat16`, `ValBFloat16`, `ValFloat32`, `ValFloat64`, `ValBool`, and `ValChar`.

## Recommended Fix
Separate `UnaryConvOp::PrimitiveConvert` from range-checked `TryIntegerConvert`/`ComptimeIntegerConvert` in both `val_ops.rs:1544` and `ops_kernel.rs:953`:
- For integer -> integer `PrimitiveConvert`: mask/sign-extend two's-complement bits to the target `(signed, width)` (matching LLVM `trunc`/`sext`/`zext`).
- For float -> integer `PrimitiveConvert`: convert `f16`/`bf16`/`f32`/`f64` via truncating-toward-zero (saturating on NaN/out-of-range, matching `0107` target semantics).
- For `bool` -> integer and `char` -> integer `PrimitiveConvert`: map `false/true -> 0/1` and `char -> ch as u32` then apply integer conversion.
