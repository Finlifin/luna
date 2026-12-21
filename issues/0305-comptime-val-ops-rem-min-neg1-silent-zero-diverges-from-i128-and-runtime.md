# Issue 0305: Comptime `val_ops` `width <= 64` Fast Path Silently Evaluates Signed `INT_MIN % -1` to `0`, Diverging from `i128` Comptime and Runtime Trap

- **Severity**: Sev-1 (Silent comptime-vs-runtime and `i8`/`i16`/`i32`/`i64`-vs-`i128` semantic contradiction on signed `RemainderTrunc` overflow)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490) via `f9e2bf73`. Originally: Open on `luna-s1-upstream1` (`dev@6db02240`)
- **Affected Subsystem**:
  - `compiler/comptime_vm/src/val_ops.rs:346-383` (`eval_int_binary_val` `width <= 64` signed fast path evaluates `IntegerOp::RemainderTrunc` via `i128::checked_rem`, returning `Some(0)` for `i8`/`i16`/`i32`/`i64` `MIN % -1`)
  - Contrast with `compiler/comptime_vm/src/val_ops.rs:427-443` (`width == 128` path delegates to `MachineInteger::div_rem_trunc`, which rejects `i128::MIN % -1i128` with `VmError::IntegerOverflow`)

## Authoritative Specification
- `docs/type-system/primitives.md` & `docs/comptime/index.md`:
  - Signed integer division and remainder (`/` and `%`) on `INT_MIN` and `-1` overflow across all fixed-width signed integer types (`i8`, `i16`, `i32`, `i64`, `i128`, `isize`): comptime MUST reject with `E2503` (matching `i128::MIN % -1i128`), and runtime traps (`SIGILL` / overflow panic).

## Minimal Self-Contained Repro (`w91_2_ct_rem_min_i8_i64.fl` vs `w91_2b_ct_rem_min_i128.fl` & `w91_2c_rt_rem_min_i32.fl`)
```flurry
-- w91_2_ct_rem_min_i8_i64.fl: ALL FOUR silently pass check and evaluate to 0!
const CT_I8: i8 = (-127i8 - 1i8) % -1i8;
const CT_I16: i16 = (-32767i16 - 1i16) % -1i16;
const CT_I32: i32 = (-2147483647i32 - 1i32) % -1i32;
const CT_I64: i64 = (-9223372036854775807i64 - 1i64) % -1i64;

fn main() -> i32 {
    if CT_I8 == 0i8 and CT_I16 == 0i16 and CT_I32 == 0i32 and CT_I64 == 0i64 {
        return 42;
    }
    return 1;
}
```
Control 1 (`w91_2b_ct_rem_min_i128.fl`):
```flurry
const CT_I128: i128 = (-170141183460469231731687303715884105727i128 - 1i128) % -1i128;
fn main() -> i32 { return 0; }
```
Control 2 (`w91_2c_rt_rem_min_i32.fl`):
```flurry
fn rem_i32(a: i32, b: i32) -> i32 { return a % b; }
fn main() -> i32 { return rem_i32(-2147483647i32 - 1i32, -1i32); }
```

## Exact Expected vs Actual Output (`luna-s1-upstream1`, `dev@6db02240`)
- **`w91_2_ct_rem_min_i8_i64.fl`**:
  - `LUNA_COMPTIME_JIT=off luna-s1-upstream1 check`: **exit `0`** (silent false accept!)
  - `LUNA_COMPTIME_JIT=auto luna-s1-upstream1 check`: **exit `0`** (silent false accept!)
  - `-O0` & `-O2` execution: **exit `42`** (`CT_I8 == 0`, `CT_I16 == 0`, `CT_I32 == 0`, `CT_I64 == 0`).
- **`w91_2b_ct_rem_min_i128.fl`**:
  - `luna-s1-upstream1 check`: **exit `1`** (`[E2503] Error: const evaluation failed for CT_I128: integer overflow during comptime evaluation`).
- **`w91_2c_rt_rem_min_i32.fl`**:
  - `-O0` execution: **exit `132` (`SIGILL`)** — runtime traps on `i32::MIN % -1i32`.
- **Expected**: `w91_2_ct_rem_min_i8_i64.fl` MUST fail `luna check` with `[E2503]` (`VmError::IntegerOverflow`) identically to `CT_I128` and runtime `rem_i32`.

## Root Cause Analysis
In `compiler/comptime_vm/src/val_ops.rs:346-382`:
```rust
if width <= 64 {
    ...
    if signed {
        let min = -(1i128 << (width - 1));
        let max = (1i128 << (width - 1)) - 1;
        ...
        IntegerOp::RemainderTrunc => {
            if ri == 0 {
                return Err(VmError::DivisionByZero);
            }
            li.checked_rem(ri).ok_or(VmError::IntegerOverflow)?
        }
    }
    if res < min || res > max {
        return Err(VmError::IntegerOverflow);
    }
```
1. Because `li` and `ri` are widened to `i128`, `(-2147483648i128).checked_rem(-1i128)` evaluates to `Some(0i128)` without overflowing `i128` (unlike `(-2147483648i128).checked_div(-1i128)` which produces `2147483648i128 > max` and gets caught by `res > max` on line 379!).
2. `res == 0` trivially passes `res < min || res > max`, so `INT_MIN % -1` silently returns `0` for every signed width `<= 64` (`i8`, `i16`, `i32`, `i64`, `isize`), directly contradicting `width == 128` (`MachineInteger::div_rem_trunc` on line 435) and runtime trap semantics.
3. **Fix**: Check `if li == min && ri == -1 { return Err(VmError::IntegerOverflow); }` in `IntegerOp::RemainderTrunc` (and `DivideTrunc`) on the `width <= 64` signed fast path.

## Formal Verification (`verify_w91_soundness.py`)
- **SAT (bug)**: For every `width in {8, 16, 32, 64}`, `li = -2^(width-1), ri = -1` overflows in spec/runtime/`i128`, yet `val_ops` fast path yields `0` within `[min, max]`.
- **UNSAT (fix)**: Adding `if li == min && ri == -1 { return Err(VmError::IntegerOverflow); }` restores exact parity across all widths and phases.
