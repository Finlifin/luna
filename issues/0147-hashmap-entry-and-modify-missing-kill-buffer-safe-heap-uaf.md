# Issue 0147: `HashMap` `Entry.and_modify` Missing `outcomes kill(self.buffer())` — 100%-Safe Heap UAF (Second-Order Bypass of `0133`)

- **Severity**: **Sev-0 (Critical Memory-Safety Soundness Bug — Safe Heap UAF)**
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: `Open` on `sound/fixes@90d3e8f2` (`luna-s1-w7`, `--sysroot library-s1-w7`)
- **Affected Subsystem**:
  - `library/std/collections/hash_map.fl:1048–1056` (`Entry.and_modify(self, f: %c fn(*V) -> void) -> &self Self`)

## Authoritative `docs/` Citations
- `docs/resource-management/memory-views.md` & `docs/resource-management/memory-effects.md`: Any container method that exposes mutable `*V` access to a callback `f` which may overwrite/drop `V` (`v.* = Box<i32>.new(22)`) MUST declare `outcomes ... and kill(self.buffer())` so previously obtained interior views into the container (`p_val = m.get_ptr(k.ref).as_ptr()`) are invalidated by `E7302`.

## Summary
Wave 7 fixed `0133` for `OccupiedEntry.insert`, `VacantEntry.{insert_raw, try_insert, insert}`, and `Entry.{try_or_insert, or_insert, try_or_insert_with, or_insert_with}`. However, **`Entry.and_modify`** (`library/std/collections/hash_map.fl:1048`) was omitted and still has NO `outcomes kill(self.buffer())` clause:
```flurry
pub fn and_modify(self, f: %c fn(*V) -> void) -> &self Self where c: Type.vars.Closure {
    self match {
        .occupied(entry) => {
            f(entry.get_mut());
            Entry.occupied(entry)
        },
        .vacant(entry) => Entry.vacant(entry),
    }
}
```
Because `and_modify` takes `self: Entry` by value (not `*HashMap`) and omits `outcomes kill(self.buffer())`, calling `m.entry(1).and_modify(|v| { v.* = Box<i32>.new(22); })` frees `Box(10)` without bumping `m`'s generation — letting a previously acquired `p_val = m.get_ptr(1.ref).as_ptr()` dereference reclaimed heap memory (`88` at both `-O0` and `-O2`) in **100% safe Flurry (zero `unsafe`)**!

## Minimal Self-Contained Repro (`so0133_hashmap_and_modify_uaf.fl`)
```flurry
use std.prelude.*;
use std.collections.HashMap;

fn main() -> i32 {
    var m = HashMap<i32, Box<i32>>.new();
    let _ = m.insert(1, Box<i32>.new(10));
    let p_box? = m.get_ptr(1.ref) else { return 1; };
    let p_val = p_box.as_ptr();
    let _ = m.entry(1).and_modify(|v| {
        v.* = Box<i32>.new(22);
    });
    let s1 = Box<i32>.new(88);
    let s2 = Box<i32>.new(88);
    let s3 = Box<i32>.new(88);
    let s4 = Box<i32>.new(88);
    let got = p_val.*;
    let _ = s1.as_ptr().* + s2.as_ptr().* + s3.as_ptr().* + s4.as_ptr().*;
    got
}
```

## Exact Expected vs Actual Output
Commands run against `tmp/formals/deep-audit/luna-current` (`luna-s1-w7`, `sound/fixes@90d3e8f2`) with `--sysroot tmp/formals/deep-audit/library-s1-w7`:
- **Expected**: `luna check` rejects `p_val.*` with **`E7302`**.
- **Actual**:
  - `luna check`: **exit 0**
  - `-O0` run: **exit 88** (reclaimed heap UAF; expected `10`!)
  - `-O2` run: **exit 88**

## Formal Verification (Z3)
Modeled in `tmp/formals/deep-audit/round-84a05d05/w32/verify_w32_soundness.py`:
- `0147 HashMap Entry.and_modify missing kill -> safe Box heap UAF`: **SAT**.

## Root Cause & Recommended Fix
In `library/std/collections/hash_map.fl:1048`:
- Add `outcomes modify(self) and read(.heap) and write(.heap) and kill(self.buffer()) and kill(.heap) and system()` to `Entry.and_modify` (matching `Entry.or_insert` / `OccupiedEntry.insert`)!
- Note: also verify in `fcu_verify` that `and_modify`'s `self` (an `Entry` with `&m.buffer()`) propagates `kill(self.buffer())` back to `m`'s interior generation so `p_val` derived from `m.get_ptr(1.ref)` is invalidated with `E7302`.
