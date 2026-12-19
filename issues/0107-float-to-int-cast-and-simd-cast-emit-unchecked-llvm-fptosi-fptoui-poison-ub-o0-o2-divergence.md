# Issue 0107: Safe Float-to-Int `.as(Int)` and `Simd.cast` Emit Unchecked LLVM `fptosi`/`fptoui`, Triggering Immediate `poison` UB and O0-vs-O2 Miscompilation (`O0=22 | O2=232`)

- **Severity**: Sev-0 (100%-safe LLVM Undefined Behavior / `poison` miscompilation with O0-vs-O2 divergence across scalar `f32`/`f64` `.as(i*/u*)` casts and `Simd<f32/f64, N>.cast(i*/u*)`)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: Open on `dev@84a05d05` and verified still open on `luna-s1-w34` (`sound/fixes@24530a89`)
- **Affected Subsystem**:
  - `compiler/luna/src/host/llvm_capi_builder.rs:4788-4798` (scalar float-to-int `LLVMBuildFPToUI` / `LLVMBuildFPToSI`)
  - `compiler/luna/src/host/llvm_capi_builder.rs:7760-7780` (`simd_cast` float-to-int `LLVMBuildFPToUI` / `LLVMBuildFPToSI`)
  - `library/std/simd/vec.fl:192-194` (`Simd.cast` safe `pub pure fn`)

## Authoritative Specification

- `docs/program-verification/safety.md` & `docs/basics/operators.md`:
  - Safe Flurry operations (including scalar `.as(...)` numeric conversions and `pub pure fn Simd.cast`) must never produce LLVM `poison` or Undefined Behavior for any legal runtime input (including IEEE-754 `NaN`, `+Inf`, `-Inf`, negative floats cast to unsigned integers, and finite out-of-range floats such as `1e20.as(i32)`).
  - By LLVM LangRef (`fptosi` / `fptoui`), converting any `NaN`, `±Inf`, or out-of-range floating-point value produces a **`poison` value**; branching on `poison` is **immediate Undefined Behavior**.
  - LLVM provides total, poison-free saturating intrinsics `llvm.fptosi.sat.<int>.<fp>` and `llvm.fptoui.sat.<int>.<fp>` (which work identically on scalars and vectors: `NaN -> 0`, `<= MIN -> MIN`, `>= MAX -> MAX`, matching modern safe systems languages like Rust RFC 2607).

## Minimal Self-Contained Repros

### Repro A — Scalar `f64` NaN to `i32` (`0067_bypass_scalar_f64_nan.fl`)

```flurry
fn f2i(x: f64) -> i32 { x.as(i32) }

pub fn main() -> i32 {
    let z: f64 = 0.0;
    let r = f2i(z / z);
    if r == 0 { 11 } else { 22 }
}
```

### Repro B — Scalar Negative `f64` to `u32` (`0067_bypass_scalar_f64_neg_u32.fl`)

```flurry
fn f2u(x: f64) -> u32 { x.as(u32) }

pub fn main() -> i32 {
    let neg: f64 = -1.0;
    let r = f2u(neg);
    if r == 0u32 { 11 } else { 22 }
}
```

### Repro C — `Simd<f32, 4>.cast(i32)` on NaN (`0067_bypass_simd_cast_nan.fl`)

```flurry
use std.simd.Simd;

fn do_cast(v: Simd<f32, 4>) -> Simd<i32, 4> { v.cast(i32) }

pub fn main() -> i32 {
    let z: f32 = 0.0f32;
    let v = Simd<f32, 4>.splat(z / z);
    let r = do_cast(v).get(0usize) match { x? => x, null => 1 };
    if r == 0 { 11 } else { 22 }
}
```

## Expected vs Actual Output

- **Expected**: Every program mathematically branches `if r == 0 { 11 } else { 22 }`, so it MUST return either `11` or `22` identically at `-O0` and `-O2` (with saturating semantics, `NaN -> 0` and `-1.0 -> 0u32` return `11` at both `-O0` and `-O2`; or if trapping semantics were chosen, trap deterministically at both `-O0` and `-O2`).
- **Actual** (verified on `tmp/formals/deep-audit/luna-current` = `luna-s1-w34`, `--sysroot tmp/formals/deep-audit/library-s1-w34`):
  - `0067_bypass_scalar_f64_nan.fl`: `O0=22` vs **`O2=232`** (LLVM `-O2` folds `fptosi double NaN to i32` to `poison`, collapses `br i1 poison` to `unreachable`, and returns garbage register value `232`!)
  - `0067_bypass_scalar_f64_neg_u32.fl`: `O0=22` vs **`O2=232`**
  - `u3_f64_inf_to_i32.fl` (`1.0 / 0.0` cast to `i32`): `O0=22` vs **`O2=232`**
  - `0067_bypass_simd_cast_nan.fl`: `O0=22` vs **`O2=232`**
  - `u4b_simd_cast_neg_u32.fl`: `O0=22` vs **`O2=232`**
  - Generated pre-opt LLVM IR for `f2i`:
    ```llvm
    define fastcc i32 @...f2i...(double %0) #0 {
    entry:
      ...
      %conv = fptosi double %load_0 to i32
      ret i32 %conv
    }
    attributes #0 = { nofree nosync nounwind willreturn memory(none) ... }
    ```
  - Formal Z3 IEEE-754 floating-point proof in `tmp/formals/deep-audit/round-84a05d05/verify_w16_soundness.py` (T1, T2, T3 PASS).

## Root Cause Analysis

1. `compiler/luna/src/host/llvm_capi_builder.rs:4794-4796` lowers scalar float-to-int conversions directly via `(sym.build_fp_to_ui)` / `(sym.build_fp_to_si)`.
2. `compiler/luna/src/host/llvm_capi_builder.rs:7761-7779` lowers `LlvmSimd.simd_cast'intrinsic` float-to-int conversions directly via `(sym.build_fp_to_ui)` / `(sym.build_fp_to_si)`.
3. Neither site guards against `NaN`, `±Inf`, or out-of-range values, and both run inside functions marked `willreturn memory(none)`, so LLVM `-O2` immediately exploits `poison` to delete control flow and emit arbitrary UB.

## Recommended Fix

Lower safe scalar float-to-int `.as(...)` (`llvm_capi_builder.rs:4793-4797`) and `simd_cast` float-to-int (`llvm_capi_builder.rs:7760-7780`) through LLVM's total, poison-free saturating intrinsics:
- `llvm.fptoui.sat.<dst_ty>.<src_ty>` for unsigned destination integers/vectors,
- `llvm.fptosi.sat.<dst_ty>.<src_ty>` for signed destination integers/vectors.
(This guarantees `O0 == O2` deterministic behavior with zero LLVM `poison` and native hardware lowering on x86-64/ARM64.)
