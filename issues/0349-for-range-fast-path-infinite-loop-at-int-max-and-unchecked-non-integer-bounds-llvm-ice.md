# Issue 0349 · `for pat in start..=end` fast path loops infinitely at `T.MAX` (`u8::MAX`/`i8::MAX`) and `for pat in start..end` accepts non-integer (`*i32`/`str`) and mismatched literal bounds

- **Severity**: Sev-0 (Silent runtime miscompilation / infinite loop & signed-overflow UB on valid inclusive integer ranges `..=T.MAX`, plus `CHECK=0` LLVM pre-opt verifier ICEs on non-integer ranges)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490) via `e8c9a978`. Originally: Open (reproduced on `luna-s1-astra4` / `dev@f9e2bf73`)
- **Affected Subsystem**: `compiler/fcu_elab/src/exprs.rs:27223-27342` (`elaborate_for_impl` `OwnedExprKind::Range` fast path)
- **Authoritative Spec**:
  - `docs/control-flow/basic.md` & `library/builtin/range.fl`: an inclusive range `a..=b` over fixed-width integers (including `b == u8.MAX`, `i8.MAX`, `u32.MAX`, `i32.MAX`, `usize.MAX`) must yield `a, a+1, ..., b` and terminate cleanly after yielding `b`; non-integer ranges must either use the `IntoIterator`/`Iterator` protocol or be rejected with a type error.

---

## Root Cause Analysis

In [`compiler/fcu_elab/src/exprs.rs:27223-27342`](../compiler/fcu_elab/src/exprs.rs#L27223-L27342), `elaborate_for_impl` intercepts ANY `OwnedExprKind::Range { start: Some(s_id), end: Some(e_id), inclusive }` before checking whether `start`/`end` are integers:

1. **Infinite loop / overflow on `start..=T.MAX` (`exprs.rs:27260-27295`)**:
   ```rust
   // Inside loop:
   // if !(idx <= end) { break; }
   // let cur = idx;
   // idx = idx + 1;
   ```
   When `inclusive == true` and `end == T.MAX` (e.g., `253u8..=255u8` or `125i8..=127i8`):
   - On the iteration `idx == 255u8` (`127i8`), `idx <= end` is `true`.
   - `idx = idx + 1` wraps `255u8 -> 0u8` (and wraps `127i8 -> -128i8` with signed overflow)!
   - On the next iteration, `0u8 <= 255u8` (`-128i8 <= 127i8`) is STILL `true`, so the loop **never terminates**!

2. **No integer-type check on `idx_ty` (`exprs.rs:27234-27295`)**:
   - The fast path unconditionally emits `IntegerOp::Less` / `LessEqual` and `IntegerOp::Add(idx, 1)` on `idx_ty` without verifying that `idx_ty` is an integer type!
   - Thus `for p in x.ref..y.ref { ... }` (`*i32`) and `for s in "a".."z" { ... }` (`str`) pass `luna check` (`CHECK=0`) and crash LLVM's pre-opt verifier (`Integer arithmetic operators only work with integral types!`).

3. **No unification between `start` and `end` (`exprs.rs:27234-27242`)**:
   - `let (ee, _) = elaborate_expr(..., *e_id, Some(ty))?;` discards `end`'s elaborated type without calling `unify_expected`, silently accepting `for i in 0u64..10i32` and `for i in 0u8..10u64` (`CHECK=0`)!
   - Similarly, line 27319 (`guard_res`) discards the guard's type without unifying against `TermId::BOOL`.

---

## Minimal Self-Contained Repros & Observed Output

### Repro 1: `for i in 253u8..=255u8` & `for i in 125i8..=127i8` Infinite Loop (`w102_2e_for_range_u8_max_infinite.fl` & `w102_3e_for_range_i8_max_ub.fl`)
```flurry
fn main() -> i32 {
    var count: i32 = 0;
    for i in 253u8..=255u8 {  // also reproduces with: 125i8..=127i8
        count = count + 1;
        if count > 10 {
            return 99;
        }
    }
    count
}
```
- **Expected**: Runs 3 iterations (`253, 254, 255` / `125, 126, 127`) and exits with code **`3`**.
- **Actual (`luna-s1-astra4`)**:
  - `253u8..=255u8`: `CHECK=0 | B0=0 B2=0 | O0_RC=99 | O2_RC=99` (wraps to `0u8`, loops forever without the `count > 10` breaker!).
  - `125i8..=127i8`: `CHECK=0 | B0=0 B2=0 | O0_RC=99 | O2_RC=99` (wraps to `-128i8`, loops forever!).

### Repro 2: Non-Integer Range Bounds (`*i32`, `str`) Pass `luna check`, Crash LLVM Verifier (`w102_2f_for_range_ptr_ice.fl` & `w102_3i_for_range_str_ice.fl`)
```flurry
fn main() -> i32 {
    let x: i32 = 1;
    let y: i32 = 2;
    for p in x.ref..y.ref { let _ = p; }
    0
}
```
- **Expected**: Compile-time type error (`*i32` / `str` is not an integer range).
- **Actual (`luna-s1-astra4`)**: `CHECK=0`, `luna build` (`-O0` & `-O2`) crashes LLVM pre-opt verifier:
  - `*i32`: `Integer arithmetic operators only work with integral types! %ibin3 = add ptr %load_22, null`
  - `str`: `Invalid operand types for ICmp instruction: %ibin = icmp slt { ptr, i64 } %load_0, %load_1`

### Repro 3: Mismatched Literal Bound Types Accepted (`w102_2g_for_range_type_mismatch.fl` & `w102_3j_for_range_u8_lit_u64.fl`)
- `for i in 0u64..10i32` & `for i in 0u8..10u64`: **`CHECK=0 | B0=0 B2=0 | O0_RC=10 | O2_RC=10`**.

---

## Z3 Formal Proof

Verified in `tmp/formals/deep-audit/round-84a05d05/w102_wave42/verify_w102_soundness.py`:
- `0349-A`: **SAT** witnesses in BV8 (`idx=255, end=255 => ULE(0, 255)=True` and `idx_s=127, end_s=127 => -128 <= 127`); **UNSAT** when inclusive loop tests `cur == end` before incrementing.
- `0349-B`: **SAT** witness (`is_int_bound=False => emits_int_add=True`); **UNSAT** with integer bound check.

---

## Recommended Fix

In `compiler/fcu_elab/src/exprs.rs:27223-27342`:
1. Unify `start` and `end` types via `unify_expected`, and verify `is_integer_type(elab.pool(), idx_ty.core)` (otherwise fall back to general iterator protocol or emit `E2237`/`E2202`).
2. For `inclusive == true`, guard against `T.MAX` wraparound by using a `done: bool` flag (`if done { break; } ... if cur == end { done = true; } else { idx = cur + 1; }`) and checking `start <= end` once before entering the loop.
3. Unify `guard` (if present) against `TermId::BOOL` and elaborate it BEFORE the loop body.
