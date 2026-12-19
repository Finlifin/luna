# Issue 0079: `HashMap.entry()` Survives `clear()` / `remove()` / Rehash — 100% Safe Double-`Drop` and Corrupted-Slot UAF

- **Severity**: Critical (Sev-0 Double-Free / Heap UAF)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: Open (verified on `dev@84a05d05`)
- **Affected Subsystem**: `library/std/collections/hash_map.fl`
  - `HashMap.entry` (`L724–737`)
  - `impl AsCell for OccupiedEntry` (`L755–768`), `VacantEntry` (`L836`), `Entry` (`L898`)
  - `OccupiedEntry.{key, get, get_mut, into_mut, insert, remove}` (`L781–819`)
- **Authoritative Spec Citations**:
  - `docs/resource-management/memory-views.md` (views referencing a container's backing buffer must depend on `self.buffer()`, not just the container descriptor `self`)
  - `docs/resource-management/once-clone-copy.md` (`Drop` must execute at most once per value)

---

## Summary

`HashMap.entry(*self, key: K)` (`library/std/collections/hash_map.fl:724`) returns an `Entry<K, V>` containing `OccupiedEntry { map: self, slot: usize }` with reachability annotation **`&self`** instead of **`&self.buffer()`** (and `impl AsCell for OccupiedEntry` / `VacantEntry` / `Entry` likewise return `self.map` instead of `self.map.buffer()`):

```flurry
pub fn entry(*self, key: K) -> &self Entry<K, V, .S = S, .A = A, .allocator = alloc>
```

Because `HashMap.clear()`, `HashMap.remove()`, and `HashMap.insert()` (rehash) invalidate `self.buffer()` (`outcomes kill(self.buffer())`) rather than killing the `HashMap` descriptor itself:

1. **100% Safe Double-`Drop` & Double-Free**:
   - Acquiring `let e = m.entry(1i32);` (yielding `.occupied(occ)` with `slot`), calling `m.clear()` (which drops the stored `Tracked` or `Vec<i32>` in `slot`), and then calling `occ.remove()` (or `occ.insert(...)`) passes `luna check` with **zero errors** and reads + drops the **exact same value a SECOND time** (`c.drops == 2` at both `--opt-level 0` and `--opt-level 2`)!
2. **100% Safe Rehash Stale-Slot Corruption**:
   - Acquiring `let e = m.entry(1i32);` and inserting 500 more keys forces `HashMap` to reallocate and rehash its table to a larger capacity; `occ.slot` now points to a completely unrelated / empty slot in the new table, causing `occ.get()` to read wrong/uninitialized data (`run O0/O2: rc=99`)!

---

## Minimal Self-Contained Repros

### Repro 1: Safe Double-`Drop` via `m.clear()` + `occ.remove()`
File: `tmp/formals/deep-audit/round-84a05d05/w6_probes/hashmap_entry_double_remove_drop.fl`
```flurry
use std.collections.HashMap;

struct Counter { drops: i32 }
struct Tracked { ctr: *Counter }
impl Drop for Tracked {
    fn drop(*self) {
        self.ctr.*.drops.* = self.ctr.*.drops.* + 1i32;
    }
}

pub fn main() -> i32 {
    var c = Counter { drops: 0i32 };
    var m = HashMap<i32, Tracked>.new();
    let _ = m.insert(1i32, Tracked { ctr: c.ref });
    let e = m.entry(1i32);
    -- Drop Tracked #1 via `m.clear()` while `e` is STILL `.occupied`!
    m.clear();
    -- Now `occ.remove()` reads and drops the EXACT SAME Tracked a SECOND time!
    e match {
        .occupied(occ) => {
            let dup = occ.remove();
            let _ = dup;
        },
        .vacant(_) => {},
    };
    c.drops
}
```

### Repro 2: Safe Rehash Stale-Slot Read (`hashmap_entry_rehash_uaf.fl`)
File: `tmp/formals/deep-audit/round-84a05d05/w6_probes/hashmap_entry_rehash_uaf.fl`
```flurry
use std.collections.HashMap;

pub fn main() -> i32 {
    var m = HashMap<i32, i32>.new();
    let _ = m.insert(1i32, 42i32);
    let e = m.entry(1i32);
    var i: i32 = 2i32;
    while i < 500i32 {
        let _ = m.insert(i, i * 10i32);
        i = i + 1i32;
    }
    e match {
        .occupied(occ) => {
            let p = occ.get();
            if p.* == 42i32 { 0i32 } else { 99i32 }
        },
        .vacant(_) => 1i32,
    }
}
```

### Formal Z3 Counterexample
Script: `tmp/formals/deep-audit/round-84a05d05/verify_w6_soundness.py`
```text
[Issue 0079: HashMap.entry survives clear/rehash -> safe double-drop] sat [clear_kills_buffer = True,
 slot_already_dropped = True,
 entry_dep_is_buffer = False]
```

---

## Expected vs Actual Output

Commands run with `tmp/formals/deep-audit/luna-current` (`dev@84a05d05`) and clean sysroot `tmp/formals/deep-audit/round-84a05d05/library`:

- **Expected**:
  - Both Repro 1 and Repro 2 MUST be rejected by `luna check` with `[E7302] use of invalidated memory view: backing storage of local 'm' may have been reallocated or killed`.
- **Actual**:
  - Repro 1 (`hashmap_entry_double_remove_drop.fl`): `luna check` exits **`0`**; `run O0` exits **`2`**, `run O2` exits **`2`** (double-`Drop`!).
  - Repro 2 (`hashmap_entry_rehash_uaf.fl`): `luna check` exits **`0`**; `run O0` exits **`99`**, `run O2` exits **`99`** (reads wrong/empty slot after rehash!).

---

## Root Cause & Recommended Fix

1. Change `HashMap.entry(*self, key: K)` (`hash_map.fl:724`) from `-> &self Entry<...>` to **`-> &self.buffer() Entry<...>`**.
2. Change `impl AsCell` for `OccupiedEntry` (`L766`), `VacantEntry` (`L846`), and `Entry` (`L908`) to return **`self.map.buffer()`** (instead of `self.map`).
3. Ensure `HashMap.remove`, `HashMap.clear`, `HashMap.insert`, `HashMap.reserve`, `HashMap.shrink_to_fit`, and `OccupiedEntry.remove` ALL declare `outcomes kill(self.buffer())` so any mutation to the table structure invalidates all previously created `Entry` / `OccupiedEntry` / `VacantEntry` handles (note: `OccupiedEntry` should also depend on Issue 0073's `AsCell` view-tracking fix so `OccupiedEntry` is never stripped by `type_may_carry_view`, and note that even with `&self.buffer()`, calling `m.remove(other_key)` must invalidate any `Entry` holding a raw `slot` index or `OccupiedEntry` must validate the control byte/generation!).
