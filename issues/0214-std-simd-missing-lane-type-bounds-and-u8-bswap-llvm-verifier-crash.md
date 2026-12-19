# Issue 0214: `std.simd.Simd<T, N>` Missing Lane-Type Bounds & `u8` `swap_bytes()` Emit Invalid LLVM IR (False Accept -> Verifier Crash)

- **Severity**: Sev-1 (100%-safe `std.simd` API passes `luna check` and crashes `luna build` with LLVM module verifier errors)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490) via `0fc107cc`. Originally: Open on `dev@ba924ba9` (`luna-s1-wave18`)
- **Affected Subsystem**:
  - `library/std/simd/vec.fl`:
    - lines 91–457 (`impl Simd<T, N>` places integer-only and float-only methods under a single `requires is_simd_lane(T)` block without `requires is_int_lane(T)` / `requires is_float_lane(T)`)
    - lines 560–570 (`impl Not for Simd<T, N>` allows bitwise `~` on floating-point lanes `f32`/`f64`)
  - `compiler/luna/src/host/llvm_capi_builder.rs`:
    - lines 8181–8192 (`simd_bswap` unconditionally emits `@llvm.bswap.v{N}i8` for `u8`/`i8` lanes, which violates LLVM's requirement that `bswap` bit-width be an even number of bytes `>= 16`)

## Authoritative Semantics (`docs/`)
- Type-checked safe standard library APIs must enforce domain constraints (`is_int_lane(T)` vs `is_float_lane(T)`) during elaboration (`luna check`), never deferring invalid type instantiations to backend LLVM IR verification crashes.
- `Simd<u8, N>.swap_bytes()` / `Simd<i8, N>.swap_bytes()` on 1-byte integer lanes is a valid identity operation (or must be bounded to multi-byte integer lanes `lane_bytes(T) >= 2`).

## Root Cause Analysis

1. **Unspecialized `impl Simd<T, N>` mixes float-only and integer-only methods (`library/std/simd/vec.fl:91-457, 560-570`)**:
   - Integer-only methods (`saturating_add`, `saturating_sub`, `bit_and`, `bit_or`, `bit_xor`, `bit_not`, `andnot`, `shl`, `shr`, `shl_scalar`, `shr_scalar`, `rotate_left`, `rotate_right`, `count_ones`, `leading_zeros`, `trailing_zeros`, `swap_bytes`, `msb_mask`, `reduce_and`, `reduce_or`, `reduce_xor`, plus `impl Not for Simd<T, N>`) are declared under `requires is_simd_lane(T)` instead of `requires is_int_lane(T)` (or `is_signed_int_lane`/`is_unsigned_int_lane`).
   - Float-only methods (`fma`, `mul_add`, `sqrt`, `floor`, `ceil`, `trunc`, `round`) are likewise declared under `requires is_simd_lane(T)` instead of `requires is_float_lane(T)`.
   - When a user calls `Simd<f32, 4>.shl(...)` or `Simd<i32, 4>.sqrt()`, `luna check` accepts the program cleanly, and `llvm_capi_builder.rs` lowers them directly into invalid LLVM IR (`and <4 x float> %fld1, <4 x i0> zeroinitializer`, `shl <4 x float>`, `@llvm.sqrt.v4i32`), crashing `luna build`.

2. **`simd_bswap` emits invalid `@llvm.bswap.v{N}i8` for 8-bit integer lanes (`llvm_capi_builder.rs:8181-8192`)**:
   ```rust
   "simd_ctpop" | "simd_bswap" => {
       let vty = unsafe { (sym.type_of)(vals[0]) };
       let intr = if op == "simd_ctpop" { "llvm.ctpop" } else { "llvm.bswap" };
       ...
       let r = call_llvm_intr(intr, &mut ov, &mut ca, false);
       return self.push_val(r);
   }
   ```
   Even for valid integer lanes `u8` / `i8`, LLVM's `llvm.bswap` intrinsic rejects 8-bit element types (`bswap must be an even number of bytes`).

## Minimal Self-Contained Repros

### Repro 1 (`tmp/formals/deep-audit/round-84a05d05/w66_wave6/w66_5c_simd_wrong_lane_ops.fl`)
```flurry
use std.simd.Simd;

pub fn main() -> i32 {
    let vf = Simd<f32, 4>.splat(4.0f32);
    let vi = Simd<i32, 4>.splat(4);
    let bad1 = vf.shl(vf);
    let bad2 = vi.sqrt();
    let _ = (bad1, bad2);
    0
}
```

### Repro 2 (`tmp/formals/deep-audit/round-84a05d05/w66_wave6/w66_5g_simd_bswap_swizzle.fl`)
```flurry
use std.simd.Simd;

pub fn main() -> i32 {
    let v8 = Simd<u8, 16>.splat(0x12u8);
    let b8 = v8.swap_bytes();
    let _ = b8;
    0
}
```

## Exact Observed vs Expected Output

Commands run against `tmp/formals/deep-audit/luna-s1-wave18 --sysroot tmp/formals/deep-audit/library-s1-wave18`:
- **Repro 1 (`w66_5c`)**:
  - Expected: `luna check` rejects `vf.shl(vf)` and `vi.sqrt()` with trait/predicate errors (`is_int_lane` / `is_float_lane` unsatisfied).
  - Actual: `luna check` exits **`0`** (false accept), and `luna build --opt-level 0` / `--opt-level 2` crashes:
    ```text
    luna: error: CGU `pkg4_mod72_s0` direct LLVM-C emission failed: (emit-error sink "LLVM module verification failed (pre-opt): Both operands to a binary operator are not of the same type!
      %simd_sh_m = and <4 x float> %fld1, <4 x i0> zeroinitializer
    Shifts only work with integral types!
      %intr = shl <4 x float> %fld, %simd_sh_m
    Intrinsic has incorrect return type!
    ptr @llvm.sqrt.v4i32
    ")
    ```
- **Repro 2 (`w66_5g`)**:
  - Expected: `Simd<u8, 16>.swap_bytes()` either compiles as identity (returning `v8`) or is rejected at `luna check` if restricted to `lane_bytes(T) >= 2`.
  - Actual: `luna check` exits **`0`**, and `luna build` crashes:
    ```text
    luna: error: CGU `pkg4_mod72_s0` direct LLVM-C emission failed: (emit-error sink "LLVM module verification failed (pre-opt): bswap must be an even number of bytes
      %intr = call <16 x i8> @llvm.bswap.v16i8(<16 x i8> %fld)
    ")
    ```

## Recommended Fix
1. Split `impl Simd<T, N>` in `library/std/simd/vec.fl` into:
   - Common `impl Simd<T, N> where requires is_simd_lane(T), requires is_valid_lane_count(N)` (load/store, `splat`, `get`, `with`, `cast`, `bitcast`, `add`/`sub`/`mul`/`div`/`rem`, `min`/`max`/`clamp`, comparisons, `select`, `reduce_sum`/`reduce_product`/`reduce_min`/`reduce_max`, `dot`, `swizzle_dyn`, `reverse`, `interleave_*`).
   - Integer-only `impl Simd<T, N> where requires is_int_lane(T), requires is_valid_lane_count(N)` (bitwise ops, shifts, rotates, `saturating_add`/`sub`, `count_ones`/`leading_zeros`/`trailing_zeros`, `swap_bytes`, `msb_mask`, `reduce_and`/`or`/`xor`), and constrain `impl Not for Simd<T, N>` with `requires is_int_lane(T)`. (Also check `neg`/`abs` on unsigned integer lanes.)
   - Float-only `impl Simd<T, N> where requires is_float_lane(T), requires is_valid_lane_count(N)` (`fma`, `mul_add`, `sqrt`, `floor`, `ceil`, `trunc`, `round`).
2. In `compiler/luna/src/host/llvm_capi_builder.rs:8181`, for `"simd_bswap"`, check element integer bit-width: if `w <= 8`, return `vals[0]` directly as a no-op instead of emitting `@llvm.bswap`.
