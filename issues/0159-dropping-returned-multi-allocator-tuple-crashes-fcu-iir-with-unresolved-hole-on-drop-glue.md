# Issue 0159: Dropping a Returned Multi-Allocator `Tuple` (or `!Err Tuple`) from a `quote`-Parameterized Function Crashes `fcu_iir` With `(iir-error unresolved-hole "drop_glue[0].ty" (index 0) (sort runtime))`

- **Severity**: **High** (Compiler backend ICE on valid, well-typed multi-allocator runtime-dependent code returning a `Tuple` or `!AllocErr Tuple` — follow-up to Issue `0144`)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: `Open` (reproduced on `sound/fixes@f3d83c0b` / `luna-s1-w9`, `--sysroot library-s1-w9`)
- **Affected Subsystem**:
  - `compiler/fcu_iir/src/lower.rs` (call-return `TypeRef` / `RuntimeEnvId` propagation into `DropGlueRoot.env_shape` when dropping a returned multi-allocator `Tuple` directly or unwrapping `!AllocErr Tuple` in `match`)
  - `compiler/fcu_iir/src/verify.rs:476-484` (`drop_glues` verification sees `dg.ty` containing `Hole(0)` / `Hole(1)` while `dg.env_shape` has `shape_slots == 0`)

---

## Authoritative Semantics

- **`docs/types/runtime-dependent-types.md` & `docs/resource-management/drop-elaboration.md`**:
  - A `quote`-parameterized function returning `Tuple<Box<i32, .A = TrackAlloc, .allocator = a1>, Box<i32, .A = TrackAlloc, .allocator = a2>>` (or `!AllocErr Tuple<...>`) must preserve both runtime allocator bindings `[a1.ref, a2.ref]` at the call site so dropping the returned tuple directly (`let pair = make_pair<a1.ref, a2.ref>(); let _ = pair;`) or matching out of `!AllocErr` frees element 0 into `a1` and element 1 into `a2` cleanly.

---

## Minimal Self-Contained Repros

### Repro A: Direct Return Dropped Without Destructuring (`check=0`, `build` ICE!)
Saved at `tmp/formals/deep-audit/round-84a05d05/w37b/b6g_direct_quote_returned_tuple_no_destr.fl`:

```flurry
use std.mem.{AllocErr, Allocator, Box, Layout, RawBlock, DefaultAllocator};

struct TrackAlloc { dealloc_sum: i32, tag: i32 }
impl Allocator for TrackAlloc {
    fn allocate(*self, layout: Layout) -> !AllocErr RawBlock { DefaultAllocator.default.allocate(layout) }
    fn allocate_zeroed(*self, layout: Layout) -> !AllocErr RawBlock { DefaultAllocator.default.allocate_zeroed(layout) }
    unsafe fn deallocate(*self, block: RawBlock) {
        self.dealloc_sum.* = self.dealloc_sum.* + self.tag.*;
        DefaultAllocator.default.deallocate(block);
    }
    unsafe fn reallocate(*self, block: RawBlock, new_layout: Layout) -> !AllocErr RawBlock { DefaultAllocator.default.reallocate(block, new_layout) }
}

fn make_pair() -> Tuple<Box<i32, .A = TrackAlloc, .allocator = a1>, Box<i32, .A = TrackAlloc, .allocator = a2>>
where
    quote a1: lift *TrackAlloc,
    quote a2: lift *TrackAlloc,
{
    let b1 = Box<i32, .A = TrackAlloc, .allocator = a1>.new(10) match { b! => b, error _ => builtin.control.runtime_abort() };
    let b2 = Box<i32, .A = TrackAlloc, .allocator = a2>.new(32) match { b! => b, error _ => builtin.control.runtime_abort() };
    (b1, b2)
}

fn main() -> i32 {
    var a1 = TrackAlloc { dealloc_sum: 0, tag: 10 };
    var a2 = TrackAlloc { dealloc_sum: 0, tag: 32 };
    if true {
        let pair = make_pair<a1.ref, a2.ref>();
        let _ = pair;
    }
    if a1.dealloc_sum == 10 and a2.dealloc_sum == 32 { 42 } else { 100 + a1.dealloc_sum }
}
```

### Repro B: `!AllocErr Tuple<...>` Return Matched in `main()` (`check=0`, `build` ICE!)
Saved at `tmp/formals/deep-audit/round-84a05d05/w37b/b6d_valid_quote_returned_tuple.fl`:
- `fn make_pair() -> !AllocErr Tuple<Box<..., a1>, Box<..., a2>>` matched with `let pair = make_pair<a1.ref, a2.ref>() match { p! => p, error _ => return 1 }; let (x1, x2) = pair;` -> passes `luna check` (rc=0) and crashes `luna build` with the exact same `unresolved-hole` ICE!

(Contrast: destructuring a direct non-error return `let (x1, x2) = make_pair<a1.ref, a2.ref>();` (`b6f`) compiles and runs cleanly `O0=42 | O2=42`!)

---

## Expected vs Actual Output

### Expected
- Both Repro A (`b6g`) and Repro B (`b6d`) MUST compile cleanly and return **`42`** (`a1.dealloc_sum == 10 && a2.dealloc_sum == 32`) at both `--opt-level 0` and `--opt-level 2`.

### Actual (on `luna-s1-w9` / `sound/fixes@f3d83c0b`)
```text
$ luna check b6g_direct_quote_returned_tuple_no_destr.fl --sysroot library-s1-w9
(exit code 0)

$ luna build --opt-level 0 b6g_direct_quote_returned_tuple_no_destr.fl --sysroot library-s1-w9
luna: error: fcu_iir lowering failed for `b6g_direct_quote_returned_tuple_no_destr.main`: (iir-error unresolved-hole "drop_glue[0].ty" (index 0) (sort runtime))
(exit code 1)
```

Identical ICE on `b6d_valid_quote_returned_tuple.fl`.

---

## Z3 Formal Proof

Verified in `tmp/formals/deep-audit/round-84a05d05/w37b/verify_w37b_soundness.py`:
- **SAT (broken invariant)**: `num_ty_holes = 2`, `shape_slots = 0` violates `shape_slots >= num_ty_holes` in `fcu_iir/src/verify.rs:476-484`.
- **UNSAT (fixed)**: propagating the call-return `RuntimeEnvId` (`[a1.ref, a2.ref]`) onto `pair`'s `local_env` and `DropGlueRoot.env_shape` guarantees `shape_slots == num_ty_holes`.

---

## Root Cause Analysis

1. For a locally constructed multi-allocator tuple `let pair = (b1, b2);` (fixed in Wave 9 `0144`), `lower.rs` merges `[a1.ref, a2.ref]` directly from the tuple literal's element operands and attaches the resulting `RuntimeEnvShapeId` to `DropGlueRoot`.
2. When `pair` instead comes from a **`quote`-parameterized function call** (`make_pair<a1.ref, a2.ref>()`), or is matched out of an `!AllocErr Tuple<...>` return value (`b6d`), `DropGlueRoot` is registered for `dg.ty = Tuple<Box<..., Hole(0)>, Box<..., Hole(1)>>` with `dg.env_shape = RuntimeEnvShapeId::EMPTY` (`shape_slots == 0`)!
3. `fcu_iir/src/verify.rs:476-484` immediately catches the invariant violation and aborts lowering with `(iir-error unresolved-hole "drop_glue[0].ty" (index 0) (sort runtime))`.

---

## Recommended Fix

1. **Propagate call-return `RuntimeEnvId` into `local_env` and `DropGlueRoot.env_shape` in `compiler/fcu_iir/src/lower.rs`**:
   - When binding a `Let` / temporary / `Match` scrutinee from a `Call` / `CallSimple` whose result `TypeRef` carries a non-empty `RuntimeEnvId` (e.g., instantiated from `quote` call arguments `[a1.ref, a2.ref]`), preserve that `RuntimeEnvId` on the local slot (`local_envs`) and compute the matching non-empty `RuntimeEnvShapeId` when registering `DropGlueRoot` for `Tuple`, `ErrorResult`, `Optional`, or `Nominal` drop glues!
2. **Regression tests**:
   - `-O0` & `-O2` execution tests for both `b6g_direct_quote_returned_tuple_no_destr.fl` (`42`) and `b6d_valid_quote_returned_tuple.fl` (`42`), verifying `a1.dealloc_sum == 10` and `a2.dealloc_sum == 32`.
