# Issue 0133: `HashMap` SwissTable `Entry` API Missing `kill(self.map.buffer())` Causes Safe Heap UAF, Stale-Slot Uninitialized `Box` Read (SIGSEGV), and Duplicate Keys

- **Severity**: **Sev-0 (Critical Memory-Safety Soundness Bug — Safe SIGSEGV & Heap UAF)**
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: `Open` on `sound/fixes@99431fc7` (`luna-s1-w5`, `--sysroot library-s1-w5`)
- **Affected Subsystem**:
  - `library/std/collections/hash_map.fl`:
    - `OccupiedEntry.insert(*self, value: V)` (L880–891)
    - `VacantEntry.insert_raw(self, value: V)` / `try_insert` / `insert` (L944–960)
    - `Entry.try_or_insert` / `or_insert` / `try_or_insert_with` / `or_insert_with` (L1023–1046)

## Authoritative `docs/` Citations
- `docs/resource-management/memory-views.md` & `docs/resource-management/memory-effects.md`: Any method that reallocates, moves, drops, or overwrites elements in a container's backing buffer MUST declare `outcomes ... and kill(<buffer_view>)` so that `fcu_verify` (`E7302`) invalidates all live pointers, entries, and views referencing the container's buffer before the mutation.
- `library/std/collections/hash_map.fl:593–766`: `HashMap.try_insert`, `HashMap.insert`, `HashMap.remove`, `HashMap.clear`, and `OccupiedEntry.remove` (L895) all properly declare `kill(self.buffer())` / `kill(self.map.buffer())` — the remaining `Entry` mutation methods omitted this contract.

## Summary
The `HashMap` SwissTable `Entry` API omits `outcomes ... kill(self.map.buffer())` (and `modify(self.map)`) on **every** mutating method except `OccupiedEntry.remove`. Because `Entry`, `OccupiedEntry`, and `VacantEntry` store a raw `map: *HashMap<...>` pointer and cached bucket index `slot: usize`, omitting `kill(self.map.buffer())` triggers **four** distinct safe soundness failures (zero `unsafe`):

1. **Defect A — `OccupiedEntry.insert` Safe Heap UAF (`hash_map.fl:880–891`)**:
   `OccupiedEntry.insert(*self, value: V) -> V` reads and replaces the slot value with `raw_read`/`raw_write` without declaring `kill(self.map.buffer())`. Dropping the returned old `Box<i32>` frees its heap payload while a pointer `p_val = occ.get().as_ptr()` remains statically valid (`E7302` never fires) -> reads reclaimed heap sentinel **`88`** at both `-O0` and `-O2`.
2. **Defect B — `VacantEntry.insert` / `Entry.or_insert` Rehash Safe Heap UAF (`hash_map.fl:944–1046`)**:
   `VacantEntry.insert_raw` calls `m.insert_at_new_slot(...)` -> `grow_and_rehash(...)`, freeing the entire old SwissTable allocation. Because `VacantEntry.{insert_raw, try_insert, insert}` and `Entry.{try_or_insert, or_insert, try_or_insert_with, or_insert_with}` omit `kill(self.map.buffer())`, a live pointer `p = m.get_ptr(k1.ref)` survives rehash and dereferences reclaimed heap memory -> reads **`88`** at `-O0` and `-O2`.
3. **Defect C — Stale `OccupiedEntry` Slot After `or_insert` Rehash -> Instant Safe SIGSEGV (`t6c_hashmap_stale_occ_uninit.fl`)**:
   Holding `e = m.entry(1)` (capturing `OccupiedEntry { map, slot: S }` in a 16-bucket table) and inserting keys via `m.entry(k).or_insert(...)` triggers a rehash without killing `e`. Subsequently matching `e` and calling `occ.get()` indexes `S` in the **new** table:
   - If slot `S` is now **EMPTY** in the new table, `occ.get()` returns a `*Box<i32>` pointing to **uninitialized heap memory**, causing an **instant `SIGSEGV` (exit `-11`)** at both `-O0` and `-O2`!
   - If slot `S` now holds a different key, `occ.get()` silently returns the **wrong key's value** (`77` instead of `10`)!
4. **Defect D — Duplicate Keys via Concurrent `VacantEntry`s (`t9_hashmap_dup_vacant.fl`)**:
   Creating `e1 = m.entry(42)` and `e2 = m.entry(42)` yields two `VacantEntry` values for the same key. Because `e1.or_insert(10)` does not kill `m.buffer()`, `e2.or_insert(20)` remains valid and unconditionally calls `insert_at_new_slot`, inserting a **duplicate key `42`** into the SwissTable (`m.len() == 2`).

## Minimal Self-Contained Repros

### Repro A: `OccupiedEntry.insert` Safe Heap UAF (`t4_hashmap_occ_insert_uaf.fl`)
```flurry
use std.prelude.*;
use std.collections.HashMap;

fn main() -> i32 {
    var m = HashMap<i32, Box<i32>>.new();
    let _ = m.insert(1, Box<i32>.new(10));
    var e = m.entry(1);
    e match {
        .occupied(occ) => {
            var o = occ;
            let p_box = o.get();
            let p_val = p_box.as_ptr();
            let _ = o.insert(Box<i32>.new(22));
            let s1 = Box<i32>.new(88);
            let s2 = Box<i32>.new(88);
            let s3 = Box<i32>.new(88);
            let s4 = Box<i32>.new(88);
            let got = p_val.*;
            let _ = s1.as_ptr().* + s2.as_ptr().* + s3.as_ptr().* + s4.as_ptr().*;
            got
        },
        .vacant(_) => 1,
    }
}
```

### Repro B: `Entry.or_insert` Rehash Safe Heap UAF (`t5b_hashmap_or_insert_rehash_uaf.fl`)
```flurry
use std.prelude.*;
use std.collections.HashMap;

fn main() -> i32 {
    var m = HashMap<i32, i32>.new();
    let _ = m.insert(1, 10);
    let p? = m.get_ptr(1.ref) else { return 1; };
    var k: i32 = 2;
    while k < 200 {
        let _ = m.entry(k).or_insert(k);
        k = k + 1;
    }
    var m1 = HashMap<i32, i32>.new();
    var m2 = HashMap<i32, i32>.new();
    var m3 = HashMap<i32, i32>.new();
    var x: i32 = 1;
    while x <= 10 {
        let _ = m1.insert(x, 88);
        let _ = m2.insert(x, 88);
        let _ = m3.insert(x, 88);
        x = x + 1;
    }
    let got = p.*;
    let _ = m1.len() + m2.len() + m3.len();
    got
}
```

### Repro C: Stale `OccupiedEntry` Slot After Rehash -> Safe `SIGSEGV` (`t6c_hashmap_stale_occ_uninit.fl`)
```flurry
use std.prelude.*;
use std.collections.HashMap;

fn main() -> i32 {
    var m = HashMap<i32, Box<i32>>.new();
    let _ = m.insert(1, Box<i32>.new(10));
    let e = m.entry(1);
    var k: i32 = 2;
    while k < 16 {
        let _ = m.entry(k).or_insert(Box<i32>.new(77));
        k = k + 1;
    }
    e match {
        .occupied(occ) => {
            let p = occ.get();
            p.as_ptr().*
        },
        .vacant(_) => 2,
    }
}
```

### Repro D: Concurrent `VacantEntry` Duplicate Key Corruption (`t9_hashmap_dup_vacant.fl`)
```flurry
use std.prelude.*;
use std.collections.HashMap;

fn main() -> i32 {
    var m = HashMap<i32, i32>.new();
    let e1 = m.entry(42);
    let e2 = m.entry(42);
    let _ = e1.or_insert(10);
    let _ = e2.or_insert(20);
    if m.len() == 2usize { 99 } else { 1 }
}
```

## Exact Expected vs Actual Output
Commands run against `tmp/formals/deep-audit/luna-current` (`luna-s1-w5`) with `--sysroot tmp/formals/deep-audit/library-s1-w5 --cache-dir tmp/formals/deep-audit/cache-s1-w5`:

| Repro | Expected | Actual `check` | Actual `-O0` run | Actual `-O2` run |
|---|---|---|---|---|
| `t4_hashmap_occ_insert_uaf.fl` | `E7302` on `p_val.*` | **exit 0** | **exit 88** (reclaimed heap UAF) | **exit 88** (reclaimed heap UAF) |
| `t5b_hashmap_or_insert_rehash_uaf.fl` | `E7302` on `p.*` | **exit 0** | **exit 88** (reclaimed table UAF) | **exit 88** (reclaimed table UAF) |
| `t6b_hashmap_stale_occ_box.fl` | `E7302` on `e` | **exit 0** | **exit 77** (wrong key's Box; expected 10) | **exit 77** |
| `t6c_hashmap_stale_occ_uninit.fl` | `E7302` on `e` | **exit 0** | **exit -11 (`SIGSEGV`)** (uninit `Box`!) | **exit -11 (`SIGSEGV`)** |
| `t9_hashmap_dup_vacant.fl` | `E7302` on `e2` | **exit 0** | **exit 99** (`m.len() == 2` dup key!) | **exit 99** |

## Formal Verification (Z3)
Modeled in `tmp/formals/deep-audit/round-84a05d05/w28/verify_w28_soundness.py`:
- `0133 HashMap Entry missing kill -> stale OccupiedEntry reads uninit slot (SIGSEGV)`: **SAT**.
- `0133 Fixed HashMap Entry with kill(self.map.buffer()) rejects stale OccupiedEntry/ptr`: **UNSAT**.

## Root Cause & Recommended Fix
Add explicit `outcomes` clauses matching `OccupiedEntry.remove` (`hash_map.fl:895`) and `HashMap.try_insert` (`hash_map.fl:595`):
1. `OccupiedEntry.insert(*self, value: V)`: add `outcomes modify(self.map) and read(.heap) and write(.heap) and kill(self.map.buffer()) and kill(.heap) and system()`.
2. `VacantEntry.{insert_raw, try_insert, insert}`: add `outcomes modify(self.map, A.as(Allocator).alloc_state_view(alloc)) and read(.heap) and write(.heap) and kill(self.map.buffer()) and kill(.heap) and system()`.
3. `Entry.{try_or_insert, or_insert, try_or_insert_with, or_insert_with}`: add `outcomes modify(self, A.as(Allocator).alloc_state_view(alloc)) and read(.heap) and write(.heap) and kill(self.buffer()) and kill(.heap) and system()` (and verify `fcu_verify` maps `kill(self.buffer())` through `Entry.as_cell`/`entry` provenance back to `m.buffer()` so both `p = m.get_ptr(...)` and sibling `e2 = m.entry(...)` are invalidated by `E7302`!).
4. Also audit `Entry.and_modify` (L1048): if `f: %c fn(*V)` mutates `*V`, `and_modify` should likewise kill `self.buffer()` so existing interior pointers to `V` (e.g. `*Box<i32>`) cannot outlive an in-place replacement inside `and_modify`.
