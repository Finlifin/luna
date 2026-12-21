# Issue 0350 · `std.collections.Vec.eq` and `VecDeque.eq` short-circuit `addr_a == addr_b` to `true`, violating IEEE-754 `NaN != NaN` and `Eq` referential transparency

- **Severity**: Sev-1 (Standard library semantic bug breaking `Eq` contract for `NaN` / non-reflexive element types in `Vec` and `VecDeque`)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490) via `e8c9a978`. Originally: Open (reproduced on `luna-s1-astra4` / `dev@f9e2bf73`)
- **Affected Subsystem**:
  - `library/std/collections/vec.fl:943-956` (`impl Eq for Vec<T, ...>`)
  - `library/std/collections/vec_deque.fl:514-531` (`impl Eq for VecDeque<T, ...>`)
- **Authoritative Spec**:
  - `library/builtin/numeric/comparison.fl` & IEEE-754 floating-point semantics: equality on containers must hold iff lengths match and every element pair satisfies `T.as(Eq).eq(a_i, b_i)`. Short-circuiting by buffer pointer identity produces `v.eq(v) == true` even when `v` contains an element `x` with `x.eq(x) == false` (such as IEEE-754 `NaN`), breaking referential transparency (`v1.eq(v1) != v1.eq(v1.clone())`).

---

## Root Cause Analysis

Both `Vec.eq` ([`library/std/collections/vec.fl:947-949`](../library/std/collections/vec.fl#L947-L949)) and `VecDeque.eq` ([`library/std/collections/vec_deque.fl:518-520`](../library/std/collections/vec_deque.fl#L518-L520)) perform an unsound pointer-identity fast path before comparing elements:

```flurry
// library/std/collections/vec.fl:947-949
let addr_a = self.raw_addr.*;
let addr_b = other.raw_addr.*;
return true while addr_a != 0usize and addr_a == addr_b;

// library/std/collections/vec_deque.fl:518-520
let left_addr = self.raw_addr.*;
let right_addr = other.raw_addr.*;
return true while left_addr != 0usize and left_addr == right_addr;
```

Because `T :- Eq` does NOT guarantee reflexivity (e.g., IEEE-754 float wrappers where `NaN == NaN` is `false`, or any user `Eq` type with non-reflexive elements), comparing a container against itself (`v.as(Eq).eq(v.ref)`) skips the elementwise loop and returns `true`, whereas comparing it against an identical copy at a different heap address returns `false`.

---

## Minimal Self-Contained Repros & Observed Output

### Repro 1: `Vec<Float64>` Containing `NaN` Returns `true` for `v.as(Eq).eq(v.ref)` (`w102_4i_vec_nan_self_eq_bug.fl`)
```flurry
use std.collections.Vec;

struct Float64 { v: f64 }
derive Clone, Copy for Float64;

impl Eq for Float64 {
    fn eq(*self, other: *Self) -> bool {
        self.v.* == other.v.*
    }
}

fn main() -> i32 {
    var v = Vec<Float64>.new();
    let nan = Float64 { v: 0.0 / 0.0 };
    v.push(nan);
    if v.as(Eq).eq(v.ref) { 42 } else { 0 }
}
```
- **Expected**: Returns `0` (`false`, because `nan.eq(nan)` is `false`).
- **Actual (`luna-s1-astra4`)**: `CHECK=0 | B0=0 B2=0 | O0_RC=42 | O2_RC=42` (returns `true`!).

### Repro 2: `VecDeque<Float64>` Containing `NaN` Returns `true` for `dq.as(Eq).eq(dq.ref)` (`w102_4j_vecdeque_nan_self_eq_bug.fl`)
- Same setup with `VecDeque<Float64>.new(); dq.push_back(nan); dq.as(Eq).eq(dq.ref)`:
  - **Expected**: `0` (`false`).
  - **Actual (`luna-s1-astra4`)**: `CHECK=0 | B0=0 B2=0 | O0_RC=42 | O2_RC=42` (returns `true`!).

---

## Z3 Formal Proof

Verified in `tmp/formals/deep-audit/round-84a05d05/w102_wave42/verify_w102_soundness.py`:
- `0350`: **SAT** witness (`addr_a=4096, addr_b=4096, elem_eq_self=False => buggy_eq=True != elementwise_eq=False`); **UNSAT** when the address short-circuit is removed.

---

## Recommended Fix

Remove the `addr_a == addr_b` / `left_addr == right_addr` short-circuit lines in `library/std/collections/vec.fl:949` and `library/std/collections/vec_deque.fl:520` (unless guarded by a future reflexive-equality marker trait `EqRefl` / `TotalEq`).
