# Issue 0071: `Rc<T>.as_ptr`/`with_ref` Safe Single-Threaded Heap UAF and `Arc<T>.get_mut` + `clone()` Safe Data Race

- **Severity**: Critical
- **Status**: Resolved on branch `swarm/fix-stdlib` (commit `fc32081f`, merged to `dev@59fa191b`) — gated `Rc.{as_ptr, with_ref}` behind `pub unsafe fn`, added safe `RcRef<T>`/`as_ref`/`with_view`/`clone_inner`/`get_mut` and `kill(self.pointee())` on `Rc.clone`.
- **Affected Subsystem**:
  - `library/std/mem/rc.fl` (`Rc.as_ptr` `L122–125`, `Rc.with_ref` `L127–130`)
  - `library/std/mem/arc.fl` (`Arc.get_mut` `L240–250`)
- **Authoritative Spec Citations**:
  - `docs/resource-management/pointers.md` (Flurry `*T` allows direct mutation; shared ownership handles cannot expose safe writable `*T` without exclusivity)
  - `docs/resource-management/memory-views.md` & `docs/resource-management/reachability.md` (view invalidation and aliasing soundness)

---

## Summary

Commit `0e10d851` previously hardened `Arc<T>.as_ptr` to `unsafe` because Flurry `*T` permits mutation, preventing unsynchronized shared writes. However, two closely related safe soundness holes remain in `std.mem`:

1. **Defect A — `Rc<T>.as_ptr(*self) -> &self.pointee() *T` & `Rc<T>.with_ref(*self, f: %c fn(*T) -> R)` (`rc.fl:122–130`)**:
   - `Rc<T>` still exposes safe writable `*T` pointers to its shared reference-counted payload.
   - Even in **single-threaded 100% safe code**, cloning `let r2 = r1.clone();` creates two independent handles to the same `Vec<i32>`. Because `r1` and `r2` are distinct local variables, Flurry's reachability/memory-effect checker sees `elem` (from `r1.as_ptr().get_ref(0)`) as derived from `r1`, while `r2.as_ptr().clear()` + `r2.as_ptr().push(...)` reallocates and **frees** the underlying `Vec` buffer through `r2` without invalidating `elem`.
   - Reading `elem.*` reads freed heap memory in 100% safe single-threaded Flurry (`run O0: rc=99`).
2. **Defect B — `Arc<T>.get_mut(*self) -> &self.pointee() ?*T` (`arc.fl:240–250`)**:
   - `Arc.get_mut` checks `strong.load(acquire) == 1usize` at the moment of the call and returns a safe writable `*T` tied to `&self.pointee()`.
   - Because Flurry's `*self` is NOT an exclusive borrow (`&mut self`), the caller can immediately call `let a2 = a.clone();` **while `p: *T` is still live**, send `a2` to another thread via `thread.spawn`, and concurrently write `p.* = 55i32` while the spawned thread reads `a2.get()` — a 100% safe cross-thread data race (and via `Vec<i32>`, a safe cross-thread heap UAF).

---

## Minimal Self-Contained Repros

### Repro A: `Rc<Vec<i32>>` Safe Single-Threaded Heap UAF via `as_ptr()`
File: `tmp/formals/deep-audit/round-84a05d05/w4_more/rc_shared_mutable_vec_uaf2.fl`
```flurry
use std.mem.Rc;
use std.collections.Vec;

pub fn main() -> i32 {
    var v = Vec<i32>.new();
    v.push(42i32);
    let r1 = Rc<Vec<i32>>.new(v);
    let r2 = r1.clone();
    let elem? = r1.as_ptr().get_ref(0usize) else { return 1i32; };
    -- Reallocate & FREE the underlying Vec buffer through aliased clone `r2`!
    r2.as_ptr().clear();
    var i: i32 = 0i32;
    while i < 1000i32 {
        r2.as_ptr().push(i + 100i32);
        i = i + 1i32;
    }
    -- `elem` now points into the FREED old Vec buffer (100% SAFE single-threaded heap UAF)!
    if elem.* == 42i32 { 0i32 } else { 99i32 }
}
```

### Repro B: `Arc<i32>.get_mut()` + `clone()` Safe Cross-Thread Data Race
File: `tmp/formals/deep-audit/round-84a05d05/w4_locks/arc_get_mut_clone_race.fl`
```flurry
use std.mem.Arc;
use std.sync.thread;

pub fn main() -> i32 {
    let a = Arc<i32>.new(10i32);
    let p? = a.get_mut() else { return 1i32; };
    -- Clone Arc while writable `p: *i32` is STILL live!
    let a2 = a.clone();
    let h = thread.spawn(|| -> i32 {
        a2.get()
    })! {
        _ => return 2i32,
    };
    -- Concurrent unsynchronized write to shared Arc payload!
    p.* = 55i32;
    let _ = h.join();
    a.get()
}
```

### Formal Z3 Counterexample
Script: `tmp/formals/deep-audit/round-84a05d05/verify_w4_soundness.py`
```text
[Issue 0071: Arc.get_mut + clone race counterexample] sat [strong_count_at_get_mut = 1,
 p_still_live = True,
 strong_count_after_clone = 2]
```

---

## Expected vs Actual Output

Commands run with `tmp/formals/deep-audit/luna-current` (`dev@84a05d05`) and clean sysroot `tmp/formals/deep-audit/round-84a05d05/library`:

- **Expected**:
  - `Rc<T>` must NOT expose safe writable `*T` (`as_ptr`/`with_ref` must be `unsafe` or replaced with a read-only `RcRef<T>` / `get` / `clone_value` API, mirroring `Arc<T>`).
  - `Arc<T>.get_mut(*self)` cannot uphold unique ownership across subsequent `a.clone()` calls with only a shared `*self` receiver; either make it `unsafe`, or use a consuming/scoped unique-access protocol (e.g. `with_unique_mut(self, f: %c fn(*T) -> R) -> Tuple<Self, ?R>` that consumes `self` while `f` runs so `self` cannot be cloned during mutation!).
- **Actual**:
  - Repro A (`rc_shared_mutable_vec_uaf2.fl`): `luna check` exits `0`; `build --opt-level 0` & run exits **`99`** (reading corrupted freed heap memory previously holding `42i32`).
  - Repro B (`arc_get_mut_clone_race.fl`): `luna check` exits `0`; `build --opt-level 0` & run exits **`55`** (concurrent unsynchronized write while cloned `Arc` is read on spawned thread).

---

## Root Cause & Recommended Fix

1. **`Rc<T>` (`library/std/mem/rc.fl`)**:
   - Mark `as_ptr` as `pub unsafe fn as_ptr(*self) -> &self.pointee() *T`.
   - Remove safe `with_ref(*self, f: %c fn(*T) -> R)` (or expose a read-only `RcRef<T>` view analogous to `ArcRef<T>`, paired with Issue 0073's compiler fix for `AsCell` reachability), plus safe `get(*self) -> T where T :- Copy` and `clone_value(*self) -> T where T :- Clone`.
2. **`Arc<T>.get_mut` (`library/std/mem/arc.fl`)**:
   - Because Flurry has no exclusive `&mut self` borrow that blocks `self.clone()` while a returned `*T` is live, checking `strong == 1` inside `get_mut(*self)` is a classic TOCTOU soundness bug.
   - Either mark `get_mut` as `pub unsafe fn` with a caller-enforced no-clone precondition, or replace it with a by-value scoped API (`with_unique_mut(self, ...)`) where owning `self` by value makes `a.clone()` statically impossible during the callback (and ensures `*T` cannot escape the callback).
