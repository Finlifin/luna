# Issue 0067: `std.simd.Simd` Safe `pure fn` `div`/`rem`/`shl`/`shr` Emit Unchecked LLVM UB (`SIGFPE` at `-O0` vs Garbage at `-O2`) and `Simd`/`bitcast` Allow Invalid `char` Forgery & LLVM Verifier ICEs

- **Severity**: Critical (Safe `pure fn` LLVM UB & O0-vs-O2 Miscompilation + Safe Invalid-`char` Forgery + LLVM Verifier ICEs)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: Open (`dev@84a05d05`)
- **Affected Subsystem**:
  - `library/std/simd/vec.fl` (L28-30 `Simd` struct, L72 `impl Simd<T, N>`, L197-199 `bitcast`, L214-220 `div`/`rem`, L300+ `shl`/`shr`)
  - `compiler/luna/src/host/llvm_capi_builder.rs` (LLVM vector `sdiv`/`udiv`/`srem`/`urem`/`shl`/`lshr`/`ashr`/`bitcast` intrinsic emission)
- **Authoritative `docs/` Citations**:
  - [`docs/resource-management/runtime-purity.md`](../docs/resource-management/runtime-purity.md) (`pure fn` and safe Flurry must NEVER trigger hardware faults / LLVM `poison`/`undef` UB)
  - [`docs/type/primitive-types.md`](../docs/type/primitive-types.md) (`char` must be a valid Unicode Scalar Value; `bool` must be `0`/`1`; pointers cannot be forged from integers in safe code)
  - Commit `6b14e358` & Issue 0037 (safe integer division/remainder must guard against divide-by-zero and signed `INT_MIN / -1` traps rather than emitting bare LLVM `sdiv`/`srem` UB)

---

## Summary

Two severe soundness defects exist in `std.simd.Simd<T, N>` and its LLVM lowering:

### Defect A: Safe `pure fn` `Simd.{div, rem, shl, shr}` emit bare unchecked LLVM vector instructions (LLVM UB & O0-vs-O2 miscompilation)
- `Simd<i32, 4>.div(zero)`, `Simd<i32, 4>.rem(zero)`, and `Simd<i32, 4>.splat(i32.MIN).div(Simd<i32, 4>.splat(-1i32))` emit bare LLVM `sdiv`/`srem` with **no zero-divisor check and no signed `INT_MIN / -1` check**.
  - Result: **Traps with `SIGFPE` (`rc = -8`) at `-O0`**, while **`-O2` treats the instruction as LLVM UB (`poison`/`undef`) and silently returns garbage exit code `232`**!
- `Simd<i32, 4>.splat(1i32).shl(Simd<i32, 4>.splat(40i32))` emits bare LLVM `shl <4 x i32>` with shift count `40 >= 32` (**LLVM `poison`!**) without masking or bounds-checking.
  - Result: **`-O0` returns `0`**, while **`-O2` returns garbage exit code `232`**!

### Defect B: `Simd<T, N>` and `Simd.bitcast` lack `is_simd_lane`, `is_valid_lane_count`, and equal-byte-size constraints
- `library/std/simd/vec.fl:28, 72` constrains `Simd<T, N>` only with `where T :- Copy, N: usize`, completely omitting `requires is_simd_lane(T)` and `requires is_valid_lane_count(N)` (even though `vec.fl:25` literally imports `is_simd_lane` and `is_valid_lane_count`!).
- `vec.fl:197-199`:
  ```flurry
  pub pure fn bitcast(self, comptime U: Type, comptime M: usize) -> Simd<U, M> {
      Simd<U, M> { raw: LlvmSimd.simd_bitcast'intrinsic(self.raw).as(SimdStorage<U, M>) }
  }
  ```
  omits BOTH `requires is_simd_lane(U)` AND `requires Type.size_of(T) * N == Type.size_of(U) * M`!
- Result:
  1. **Safe invalid-`char` forgery**: `Simd<u32, 4>.splat(0xD800u32).bitcast(char, 4usize)` passes `luna check` and runs at `-O0` and `-O2`, forging a UTF-16 surrogate `char` (`0xD800`) in 100% safe Flurry!
  2. **LLVM module verification ICEs after `luna check` exits 0**:
     - `Simd<usize, 2>.splat(0x1234usize).bitcast(*i32, 2usize)` → `check rc=0`, crashes backend with `Invalid bitcast: %intr = bitcast <2 x i64> %fld to <2 x ptr>`.
     - `Simd<u8, 16>.splat(2u8).bitcast(bool, 16usize)` → `check rc=0`, crashes backend with `Invalid bitcast: %intr = bitcast <16 x i8> %fld to <16 x i1>`.
     - `Simd<u8, 16>.splat(1u8).bitcast(u64, 8usize)` (16B → 64B mismatch!) → `check rc=0`, crashes backend with `Invalid bitcast: %intr = bitcast <16 x i8> %fld to <8 x i64>`.
  3. **`Simd<u8, 0>.splat(1u8)`** (0 lanes!) passes `luna check` despite `is_valid_lane_count(0) == false`.

---

## Formal Counterexample (Z3 4.16.0)

Script: [`tmp/formals/deep-audit/round-84a05d05/verify_w3_soundness.py`](../tmp/formals/deep-audit/round-84a05d05/verify_w3_soundness.py)

```text
[Issue 0067: SIMD lane div/rem/shl LLVM UB counterexample] sat [b = 0, sh = 32, a = 2147483648]
```

---

## Minimal Self-Contained Repros & Observed Output

Files:
- [`tmp/formals/deep-audit/round-84a05d05/w3_probes/simd_div_by_zero_ub.fl`](../tmp/formals/deep-audit/round-84a05d05/w3_probes/simd_div_by_zero_ub.fl)
- [`tmp/formals/deep-audit/round-84a05d05/w3_extra/simd_rem_by_zero_ub.fl`](../tmp/formals/deep-audit/round-84a05d05/w3_extra/simd_rem_by_zero_ub.fl)
- [`tmp/formals/deep-audit/round-84a05d05/w3_extra/simd_div_min_neg1_ub.fl`](../tmp/formals/deep-audit/round-84a05d05/w3_extra/simd_div_min_neg1_ub.fl)
- [`tmp/formals/deep-audit/round-84a05d05/w3_extra2/simd_shl_overshift_ub.fl`](../tmp/formals/deep-audit/round-84a05d05/w3_extra2/simd_shl_overshift_ub.fl)
- [`tmp/formals/deep-audit/round-84a05d05/w3_probes/simd_bitcast_invalid_char.fl`](../tmp/formals/deep-audit/round-84a05d05/w3_probes/simd_bitcast_invalid_char.fl)
- [`tmp/formals/deep-audit/round-84a05d05/w3_probes/simd_bitcast_ptr_forgery.fl`](../tmp/formals/deep-audit/round-84a05d05/w3_probes/simd_bitcast_ptr_forgery.fl)
- [`tmp/formals/deep-audit/round-84a05d05/w3_probes/simd_bitcast_size_mismatch.fl`](../tmp/formals/deep-audit/round-84a05d05/w3_probes/simd_bitcast_size_mismatch.fl)

```flurry
use std.simd.Simd;

pub pure fn bad_simd_div() -> i32 {
    let a = Simd<i32, 4>.splat(10i32);
    let b = Simd<i32, 4>.zero();
    let c = a.div(b);
    let x? = c.get(0usize) else { return 1i32; };
    x
}
```

- **Observed Output (`dev@84a05d05`)**:
  - `simd_div_by_zero_ub`: `check rc=0`; **`-O0` `SIGFPE` (`-8`)** vs **`-O2` garbage `232`**!
  - `simd_rem_by_zero_ub`: `check rc=0`; **`-O0` `SIGFPE` (`-8`)** vs **`-O2` garbage `232`**!
  - `simd_div_min_neg1_ub`: `check rc=0`; **`-O0` `SIGFPE` (`-8`)** vs **`-O2` garbage `232`**!
  - `simd_shl_overshift_ub`: `check rc=0`; **`-O0` `0`** vs **`-O2` garbage `232`**!
  - `simd_bitcast_invalid_char`: `check rc=0`; **`-O0` and `-O2` exit `42`** (forged `char(0xD800)`)!
  - `simd_bitcast_ptr_forgery` / `simd_bitcast_size_mismatch` / `simd_bitcast_invalid_bool`: `check rc=0`; **`build` crashes LLVM verifier**!

---

## Root Cause Analysis & Recommended Fix

1. **SIMD integer division/remainder/shift safety (`llvm_capi_builder.rs` & `library/std/simd/vec.fl`)**:
   - In `llvm_capi_builder.rs` (for integer `simd_div` / `simd_rem`): emit a lane-wise trap guard checking `any(rhs == 0)` (and for signed lanes, `any(lhs == INT_MIN && rhs == -1)`) branching to `llvm.trap` (matching scalar division in `llvm_emit.rs:6446-6486`!), so integer SIMD `div`/`rem` NEVER invoke LLVM `sdiv`/`udiv`/`srem`/`urem` UB; also mark integer `simd_div`/`simd_rem` as `may_trap` in `llvm_emit.rs::scan_emit_safety` so `willreturn` cannot delete trapping SIMD divisions!
   - For `simd_shl` / `simd_shr`: either mask shift amounts modulo lane bit width (`shift & (W - 1)`) or trap/zero out-of-range lanes consistently at both `-O0` and `-O2`, never feeding `shift >= W` into bare LLVM `shl`/`lshr`/`ashr`.
2. **Enforce lane type, lane count, and byte-size invariants (`library/std/simd/vec.fl`)**:
   - Add `requires is_simd_lane(T), requires is_valid_lane_count(N)` on `struct Simd` and `impl Simd<T, N>` (restricting `T` strictly to numeric scalar lanes `i8..i64`, `u8..u64`, `f32`, `f64`, NOT `*T`, `bool`, `char`, or structs).
   - Add `requires is_simd_lane(U), requires is_valid_lane_count(M), requires Type.size_of(T) * N == Type.size_of(U) * M` on `Simd.bitcast` (and `requires is_simd_lane(U)` on `Simd.cast`).
   - Also validate `simd_bitcast` operands in `fcu_iir` / `llvm_capi_builder` with a structured error rather than emitting invalid LLVM IR.
