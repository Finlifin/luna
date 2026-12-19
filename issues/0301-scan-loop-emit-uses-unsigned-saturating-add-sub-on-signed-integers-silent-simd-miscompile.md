# Issue 0301: `scan_loop_emit.rs` Evaluates Signed `saturating_sub` / `saturating_add` as Unsigned, Silently Miscompiling Both SIMD and Scalar-Tail Byte-Scan Loops at `-O0` and `-O2`

- **Severity**: **Sev-0** (100%-safe silent wrong-code miscompilation at **both `-O0` and `-O2`** across **every input length**, because `all_stops_pure_break` replaces BOTH the `<16 x i8>` SIMD loop AND the scalar tail with the inverted `stop_set`)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490) via `f9e2bf73`. Originally: `Open` (reproduced on `luna-s1-astra3` / `dev@d4ad5121` with `--sysroot library-s1-astra3`)
- **Affected Subsystem**:
  - `compiler/fcu_iir/src/scan_loop_emit.rs:1227-1261` (`ScanIirEval::eval_intrinsic`: `"sub_sat" | "saturating_sub" | "add_sat" | "saturating_add"` ignore signedness `rs`)

## Authoritative `docs/` Citations

- `docs/data-types/primitive-types.md` & `library/builtin/numeric/math_intrinsics.fl:513-551`: `builtin.math.saturating_add` (`target.Scalar.add_sat`) and `builtin.math.saturating_sub` (`target.Scalar.sub_sat`) perform **signed** saturating arithmetic (`@llvm.sadd.sat` / `@llvm.ssub.sat`) on signed integer types (`i8`, `i16`, `i32`, `i64`, `i128`, `isize`), clamping to `[-(1<<(w-1)), (1<<(w-1))-1]`.
- `docs/control-flow/loops.md`: The mechanical `<16 x i8>` SIMD byte-scan lifter (`scan_loop_emit.rs`) is an as-if optimization and MUST compute the exact `stop_set` matching scalar execution.

## Root Cause Analysis

In `compiler/fcu_iir/src/scan_loop_emit.rs:1240-1258`, `ScanIirEval::eval_intrinsic` extracts `(rw, rs)` (`rs = signed`), **but unconditionally executes unsigned `u128` saturating arithmetic regardless of `rs`**:

```rust
let (rw, rs) = self.int_width_signed(ret_ty).unwrap_or((*width, *signed));
let am = mask_width(*a, rw);
let bm = mask_width(*b, rw);
let res = match op_short {
    "bit_and" | "and" => am & bm,
    "bit_or" | "or" => am | bm,
    "bit_xor" | "xor" => am ^ bm,
    "sub_sat" | "saturating_sub" => am.saturating_sub(bm),
    "add_sat" | "saturating_add" => {
        am.saturating_add(bm).min(mask_width(u128::MAX, rw))
    }
    _ => unreachable!(),
};
EvalFlow::Normal(EvalVal::Int {
    bits: mask_width(res, rw),
    width: rw,
    signed: rs,
})
```

For signed integers (`rs == true`), this produces completely wrong bit patterns and signs:
- `builtin.math.saturating_sub(0i8, 1i8)`: exact `@llvm.ssub.sat.i8(0, 1) == -1i8 < 0i8`; `scan_loop_emit.rs` evaluates `0u128.saturating_sub(1) == 0i8 >= 0i8`!
- `builtin.math.saturating_add(100i8, 50i8)`: exact `@llvm.sadd.sat.i8(100, 50) == 127i8 > 0i8`; `scan_loop_emit.rs` evaluates `100u128.saturating_add(50).min(255) == 150 = -106i8 < 0i8`!
- `builtin.math.saturating_sub(-100i8, 50i8)`: exact `-128i8 < 0i8`; `scan_loop_emit.rs` evaluates `156u128.saturating_sub(50) == 106i8 > 0i8`!

Worse still, when the resulting miscomputed `stop_set` satisfies `all_stops_pure_break == true` (as verified in the LLVM IR dump below), `scan_loop_emit.rs` replaces **both** the 16-byte SIMD scan (`simd_scan_vec_26`) **and** the scalar tail (`simd_tail_ld_33: %sb_uge = icmp uge i8 %sc_tail_b, 1`), silently deleting the original scalar loop body for **every** input length (including `< 16` bytes)!

## Minimal Self-Contained Repro

File: `tmp/formals/deep-audit/round-84a05d05/w90_wave30/w90_9b_scan_loop_signed_sat.fl`

```flurry
use std.prelude.*;

^attrs.compilation.inline_never
fn scan_signed_sub_sat(sl: Slice<u8>) -> usize {
    let len = sl.len();
    var i: usize = 0usize;
    while i < len {
        let b = sl.get(i) match {
            v? => v,
            null => break,
        };
        -- Exact signed `saturating_sub(0i8, 1i8)` == `-1i8 < 0i8` (ALWAYS TRUE -> MUST break at i == 0!).
        if builtin.math.saturating_sub(0i8, 1i8) < 0i8 {
            break;
        }
        if b == 0u8 {
            break;
        }
        i = i + 1usize;
    }
    i
}

^attrs.compilation.inline_never
fn scan_signed_add_sat(sl: Slice<u8>) -> usize {
    let len = sl.len();
    var i: usize = 0usize;
    while i < len {
        let b = sl.get(i) match {
            v? => v,
            null => break,
        };
        -- Exact signed `saturating_add(100i8, 50i8)` == `127i8 > 0i8` (ALWAYS TRUE -> MUST break at i == 0!).
        if builtin.math.saturating_add(100i8, 50i8) > 0i8 {
            break;
        }
        if b == 0u8 {
            break;
        }
        i = i + 1usize;
    }
    i
}

fn main() -> i32 {
    var v_short = Vec<u8>.new();
    var k: usize = 0usize;
    while k < 8usize { v_short.push(65u8); k = k + 1usize; }

    var v_long = Vec<u8>.new();
    k = 0usize;
    while k < 16usize { v_long.push(65u8); k = k + 1usize; }

    let c1 = scan_signed_sub_sat(v_short.as_slice()); -- expected 0, actual 8!
    let c2 = scan_signed_add_sat(v_short.as_slice()); -- expected 0, actual 8!
    let b1 = scan_signed_sub_sat(v_long.as_slice());  -- expected 0, actual 16!
    let b2 = scan_signed_add_sat(v_long.as_slice());  -- expected 0, actual 16!
    (c1 + c2 + b1 + b2).as(i32)
}
```

Control confirmation (`w90_10_signed_sat_direct.fl`): outside a lifted scan loop, `builtin.math.saturating_sub(0i8, 1i8) == -1i8` and `builtin.math.saturating_add(100i8, 50i8) == 127i8` emit `@llvm.ssub.sat.i8` / `@llvm.sadd.sat.i8` and pass (`O0=0 | O2=0`).

## Exact Expected vs Actual Output

Commands:
```bash
LUNA=tmp/formals/deep-audit/luna-s1-astra3
SYS=tmp/formals/deep-audit/library-s1-astra3
CACHE=tmp/formals/deep-audit/cache-s1-astra3
$LUNA build tmp/formals/deep-audit/round-84a05d05/w90_wave30/w90_9b_scan_loop_signed_sat.fl --sysroot $SYS --cache-dir $CACHE --opt-level 0 -o /tmp/w90_9b_o0 && timeout 2 /tmp/w90_9b_o0
$LUNA build tmp/formals/deep-audit/round-84a05d05/w90_wave30/w90_9b_scan_loop_signed_sat.fl --sysroot $SYS --cache-dir $CACHE --opt-level 2 -o /tmp/w90_9b_o2 && timeout 2 /tmp/w90_9b_o2
```

- **Expected**: `check_rc=0`, `O0_RC=0`, `O2_RC=0`
- **Actual**: `W90_9B_CHECK=0`, **`W90_9B_O0=48`**, **`W90_9B_O2=48`** (`8 + 8 + 16 + 16 = 48`!)
- **Emitted LLVM IR (`scan_signed_sub_sat`)**:
  ```llvm
  simd_scan_vec_26:
    %sc_vec = load <16 x i8>, ptr %sc_bptr, align 1
    %sc_eq = icmp eq <16 x i8> %sc_vec, zeroinitializer
    %sc_mask = bitcast <16 x i1> %sc_eq to i16
    ...
  simd_tail_ld_33:
    %sc_tail_b = load i8, ptr %sc1_ptr, align 1
    %sb_uge = icmp uge i8 %sc_tail_b, 1
    br i1 %sb_uge, label %simd_tail_adv_34, label %simd_scan_exit_30
  ```

## Formal Z3 Verification

Verified in `tmp/formals/deep-audit/round-84a05d05/w90_wave30/verify_w90_soundness.py`:
```text
[PASS] 0301a (signed sub_sat evaluated as unsigned): SAT a=-50, b=-17
[PASS] 0301b (signed add_sat evaluated as unsigned): SAT a=65, b=-55
[PASS] 0301 fix soundness (signed saturating add/sub clamping): UNSAT
```

## Fix Guidance

In `ScanIirEval::eval_intrinsic` (`compiler/fcu_iir/src/scan_loop_emit.rs:1240-1258`):
When `rs` is `true` for `"sub_sat" | "saturating_sub" | "add_sat" | "saturating_add"`, sign-extend both operands (`sign_extend(*a, rw)` and `sign_extend(*b, rw)`), perform saturating signed arithmetic in `i128`, clamp to `[min_signed(rw), max_signed(rw)]`, and mask back to `rw` bits (`mask_width(clamped as u128, rw)`).
