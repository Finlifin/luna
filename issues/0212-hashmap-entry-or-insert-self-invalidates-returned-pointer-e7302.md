# Issue 0212: `HashMap.entry(k).or_insert(v)` Self-Invalidates Its Own Returned `*V` Pointer With False `E7302`

- **Severity**: Sev-1 (Canonical `std.collections.HashMap` Entry API is completely unusable — every dereference of the returned `*V` is falsely rejected with `E7302`)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490) via `261c87c6`, `abeba842`, `6a91a7ac`. Originally: Open on `dev@ba924ba9` (`luna-s1-wave18`)
- **Affected Subsystem**:
  - `compiler/fcu_verify/src/memory_effects.rs` (post-call return view inherits pre-call `self.buffer()` generation instead of post-`kill(self.buffer())` generation)
  - `library/std/collections/hash_map.fl:972-1115` (`VacantEntry.try_insert`, `VacantEntry.insert`, `Entry.try_or_insert`, `Entry.or_insert`, `Entry.try_or_insert_with`, `Entry.or_insert_with`)

## Authoritative Contract

- `docs/resource-management/memory-views.md` & `docs/resource-management/memory-effects.md`: When a method both mutates/reallocates a container's backing buffer (`kill(self.buffer())`) and returns a fresh view into that newly valid buffer (`-> &self.buffer() *V`), the returned view MUST be stamped with the **post-call** buffer generation (invalidating *prior* views into the old buffer, while keeping the *newly returned* view valid!).

## Minimal Self-Contained Repro

File: `tmp/formals/deep-audit/round-84a05d05/w65_wave5/w65_2g_hashmap_entry_false_reject.fl`

```flurry
use std.collections.HashMap;

pub fn main() -> i32 {
    var m = HashMap<i32, i32>.new();
    let p = m.entry(1).or_insert(42);
    p.*
}
```

## Exact Expected vs Actual Output

Command:
```bash
tmp/formals/deep-audit/luna-s1-wave18 check tmp/formals/deep-audit/round-84a05d05/w65_wave5/w65_2g_hashmap_entry_false_reject.fl --sysroot tmp/formals/deep-audit/library-s1-wave18
```

- **Expected**: `CHECK=0` (builds and exits `42`).
- **Actual**: **`CHECK=1`**:
  ```text
  [E7302] Error: use of invalidated memory view: backing storage of local `m` may have been reallocated or killed
     ╭─[ w65_2g_hashmap_entry_false_reject.fl:6:5 ]
     │
   5 │     let p = m.entry(1).or_insert(42);
     │             ─────┬──────┬───────────
     │                  ╰──────────────────── memory view into local `m` created here
     │                         │
     │                         ╰───────────── backing storage of local `m` may be reallocated or cleared here
   6 │     p.*
     │     ─┬─
     │      ╰─── backing storage of local `m` may have been reallocated or killed
  ```

## Root Cause Analysis

1. `m.entry(1)` creates an `Entry` carrying a `ViewDep` into `m.buffer()` at pre-call interior generation `g`.
2. `Entry.or_insert(self, 42)` declares BOTH `outcomes ... kill(self.buffer())` AND return reachability `&self.buffer() *V` (`hash_map.fl:1079-1087`).
3. During call verification in `fcu_verify/src/memory_effects.rs`, `kill(self.buffer())` bumps `m`'s interior generation from `g` to `g + 1`, invalidating all pre-existing views. However, the return value `p: *V` copies `self`'s pre-call `ViewDep` with the stale generation `g` instead of refreshing the returned `&self.buffer()` dependency to the post-kill generation `g + 1`.
4. As a result, `p` is born already invalidated (`g != g + 1`) and can NEVER be read or written (`p.*` always fails with `E7302`).

## Z3 Formal Proof

Verified in `tmp/formals/deep-audit/round-84a05d05/w65_wave5/verify_w65_soundness.py`.

## Recommended Fix

In `compiler/fcu_verify/src/memory_effects.rs`, when computing the `ViewDep`s attached to a call's return value from explicit `&param...` return reachability annotations, stamp any dependency targeting a node whose interior generation was bumped by that very call's `outcomes kill(...)` with the **post-call** generation (`state.nodes[nid].interior_generation`), while leaving all pre-existing caller views at the old generation so they remain properly invalidated.
