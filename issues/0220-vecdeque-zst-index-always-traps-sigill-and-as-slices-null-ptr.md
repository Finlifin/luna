# Issue 0220: `VecDeque<Zst>[idx]` Unconditionally Traps with `SIGILL` (`assumes cap > 0usize`) and `as_slices()` Forges NULL `Slice<Zst>`

- **Severity**: Sev-1 (100% of valid `d[idx]` indexing operations on any ZST `VecDeque<Zst>` crash at runtime with `SIGILL`; `as_slices()` violates non-null slice pointer invariant)
- **Status**: Resolved on branch `swarm/fix-stdlib` (commit `e4a1cde1`, merged to `dev@59fa191b`) — fixed `VecDeque<Zst>` indexing `assumes` bounds and used `Type.align_of(T)` dangling pointer in `as_slices`.
- **Affected Subsystem**:
  - `library/std/collections/vec_deque.fl`:
    - line 724 (`impl Index<usize> for VecDeque`: `assumes idx < len and cap > 0usize;`)
    - line 652 (`VecDeque.as_slices`: `Slice<T>.from_raw_parts(0usize, len)` passes NULL address `0usize` instead of `Type.align_of(T)`)

## Authoritative Semantics (`docs/`)
- `docs/types/zst.md` & `library/std/collections/vec_deque.fl:11-12`: `VecDeque<T>` supports zero-sized types (`T` with `Type.size_of(T) == 0usize`) with `raw_cap == 0usize` (no heap allocation). Indexing `d[idx]` for `0 <= idx < d.len()` must return a valid, aligned non-null `*T` pointer (matching `slot_address(T, ..., ...)` which returns `Type.align_of(T)`).
- `Slice<T>` requires a non-null, aligned base pointer even for ZST elements (matching `Vec.as_slice` and `Slice.empty`).

## Root Cause Analysis

1. **`Index<usize>.index` contradicts `VecDeque`'s ZST invariant (`vec_deque.fl:119-122, 158-161, 721-727`)**:
   - In `try_with_capacity` (lines 119–122) and `try_reserve` (lines 158–161), when `Type.size_of(T) == 0usize`, `VecDeque` intentionally performs no allocation and leaves `self.raw_cap.* == 0usize` forever.
   - Yet `impl Index<usize> for VecDeque` writes:
     ```flurry
     fn index(*self, idx: usize) -> *T {
         let len = self.raw_len.*;
         let cap = self.raw_cap.*;
         assumes idx < len and cap > 0usize;
         let slot = ring_index(self.raw_head.*, idx, cap);
         unsafe { builtin.mem.raw_ptr(T, slot_address(T, self.raw_addr.*, slot)) }
     }
     ```
   - Because `cap == 0usize` for all ZSTs, `cap > 0usize` is ALWAYS `false`, so `assumes` executes `@llvm.trap()` (`ud2` -> `SIGILL`, exit `132`) on every single valid `d[0]` access!

2. **`as_slices()` constructs a NULL `Slice<T>` for ZSTs (`vec_deque.fl:651-653`)**:
   ```flurry
   if Type.size_of(T) == 0usize {
       return VecDequeSlice<T> { first_part: unsafe { Slice<T>.from_raw_parts(0usize, len) }, second_part: Slice<T>.empty() }
   }
   ```
   Passes `0usize` (NULL) instead of `Type.align_of(T)`, violating the non-null aligned pointer invariant of `Slice<T>`!

## Formal Verification (Z3 SMT Proof)
Script: `tmp/formals/deep-audit/round-84a05d05/w68_wave8/verify_w68_soundness.py`
```text
[PASS] 0220 (VecDeque<Zst>[idx] assumes cap > 0): UNSAT -> 100% of valid ZST indices trap with SIGILL!
```

## Minimal Self-Contained Repro (100% Safe Flurry)
File: `tmp/formals/deep-audit/round-84a05d05/w68_wave8/w68_3c_vecdeque_zst_index_assumes.fl`
```flurry
use std.collections.VecDeque;

^attrs.compilation.inline_never
fn index_zst_deque() -> i32 {
    var d = VecDeque<void>.new();
    d.push_back(());
    let _p: *void = d[0usize];
    42
}

pub fn main() -> i32 {
    index_zst_deque()
}
```

## Exact Observed vs Expected Output
Command run against `tmp/formals/deep-audit/luna-s1-wave18 --sysroot tmp/formals/deep-audit/library-s1-wave18`:
- **Expected**: Exit code `42` (`d.len() == 1`, `idx == 0 < 1` is in-bounds).
- **Actual**: **`CHECK=0 | O0=132 (SIGILL) | O2=132 (SIGILL)`**.

## Recommended Fix
1. In `library/std/collections/vec_deque.fl:724`:
   ```flurry
   assumes idx < len and (Type.size_of(T) == 0usize or cap > 0usize);
   ```
   (Since `slot_address(T, ...)` already returns `Type.align_of(T)` when `Type.size_of(T) == 0usize`.)
2. In `library/std/collections/vec_deque.fl:652`: replace `0usize` with `Type.align_of(T)`:
   ```flurry
   return VecDequeSlice<T> { first_part: unsafe { Slice<T>.from_raw_parts(Type.align_of(T), len) }, second_part: Slice<T>.empty() }
   ```
