# Issue 0070: `std.sync` Locks (`Mutex`, `RwLock`, `OnceLock`, `LazyLock`) Permit Safe Use-After-Unlock, Lockless Mutation, Heap UAF, and `!Send` Closure Escape

- **Severity**: Critical
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: Open (verified on `dev@84a05d05`)
- **Affected Subsystem**: `library/std/sync/locks.fl`
  - `Mutex.get_mut` (`L121–123`), `Mutex.unlock_raw` (`L125–129`), `MutexGuard.as_ptr` (`L137–140`)
  - `RwLock.get_mut` (`L311–313`), `RwLockReadGuard.as_ptr` (`L321–324`), `RwLockWriteGuard.as_ptr` (`L346–349`)
  - `OnceLock.take` (`L600–617`), `OnceLock.get` (`L630–635`), `OnceLock.get_or_init` (`L637–670`)
  - `LazyLock.force` (`L763–791`), `LazyLock.get` (`L801–803`), `impl Send/Sync for LazyLock<T, c>` (`L822–832`)
- **Authoritative Spec Citations**:
  - `docs/resource-management/pointers.md` (Flurry `*T` permits mutation; read-only or synchronized shared access cannot hand out raw writable `*T` in safe code)
  - `docs/resource-management/reachability.md` & `docs/resource-management/memory-views.md` (borrowed views must not outlive the guard/resource upholding their invariant)
  - `docs/resource-management/bindings.md` (`let` does not freeze object contents; shared `*T` is writable)
  - `docs/type/qualified-types/closure-type.md` (contextual closure `Send`/`Sync` depends on captured environment `c`)

---

## Summary

Multiple synchronization primitives in `library/std/sync/locks.fl` violate mutual exclusion, lifetime safety, and `Send`/`Sync` soundness in **100% safe Flurry code** (zero `unsafe` blocks):

1. **Defect A — Guard Use-After-Unlock (`MutexGuard.as_ptr` / `RwLockWriteGuard.as_ptr`)**:
   - `MutexGuard.as_ptr(*self)` (`L137`) and `RwLockWriteGuard.as_ptr(*self)` (`L346`) are annotated `-> &self.lock.* *T` instead of `-> &self *T`.
   - Because reachability is tied to the underlying `Mutex`/`RwLock` rather than the `Guard` handle, the returned writable `*T` escapes the guard's scope and remains usable **after `Guard.drop` has unlocked the lock**, permitting unlocked writes and data races.
2. **Defect B — Safe Lockless Mutation & Arbitrary Unlock (`Mutex.get_mut`, `Mutex.unlock_raw`, `RwLock.get_mut`, `RwLockReadGuard.as_ptr`)**:
   - `Mutex.get_mut(*self) -> &self.data *T` (`L121`) and `RwLock.get_mut(*self) -> &self.data *T` (`L311`) are safe `pub fn`s taking a shared `*self` (Flurry has no exclusive `&mut self` reference guarantee), allowing unsynchronized concurrent writes without acquiring the lock.
   - `Mutex.unlock_raw(*self)` (`L125`) is a safe `pub fn` allowing any caller to unlock a `Mutex` out from under a live `MutexGuard`, enabling two simultaneous `MutexGuard`s.
   - `RwLockReadGuard.as_ptr(*self) -> &self.lock.* *T` (`L321`) returns a **writable `*T`** from a shared read guard (and also uses `&self.lock.*` instead of `&self`), allowing concurrent mutation through shared read guards.
3. **Defect C — `OnceLock.get` + `OnceLock.take` Safe Heap UAF & Unsynchronized Shared Writes**:
   - `OnceLock.get(*self) -> &self.value ?*T` (`L630`) returns a live `*T` while `OnceLock.take(*self) -> ?T` (`L600`) can move `T` out of `self.value` and drop it on the same or another thread — immediately dangling the live `*T` in 100% safe single-threaded code!
   - Furthermore, `OnceLock.get`, `OnceLock.get_or_init`, `LazyLock.get`, and `LazyLock.force` all return writable `*T` from `Sync` types (`impl Sync for OnceLock<T>`, `impl Sync for LazyLock<T, c>`), permitting unsynchronized concurrent writes across threads.
4. **Defect D — `LazyLock<T, c>` Unconditional `Send`/`Sync` Ignores Closure Captures `c`**:
   - `locks.fl:822–832` implements `Send` and `Sync` for `LazyLock<T, c>` with no `requires (%c fn() -> T) :- Send` bound, allowing a `!Send` closure capturing a raw `*i32` (or `Rc<T>`) to cross `thread.spawn` safely.

---

## Minimal Self-Contained Repros

### Repro A: `MutexGuard.as_ptr()` Use-After-Unlock
File: `tmp/formals/deep-audit/round-84a05d05/w4_locks/mutex_guard_use_after_unlock.fl`
```flurry
use std.sync.Mutex;

pub fn main() -> i32 {
    var m = Mutex<i32>.new(10i32);
    let escaped_ptr: *i32 = do {
        let g = m.lock();
        g.as_ptr()
    };
    -- Mutex `m` is NOW UNLOCKED, yet `escaped_ptr` safely mutates protected data!
    escaped_ptr.* = 99i32;
    let g2 = m.lock();
    let v = g2.as_ptr().*;
    v
}
```

### Repro B1: Safe `Mutex.unlock_raw()` + `Mutex.get_mut()` Lock Bypass
File: `tmp/formals/deep-audit/round-84a05d05/w4_locks/mutex_safe_unlocked_write_and_unlock_raw.fl`
```flurry
use std.sync.Mutex;

pub fn main() -> i32 {
    var m = Mutex<i32>.new(10i32);
    let g = m.lock();
    m.unlock_raw();
    let g2 = m.lock();
    m.get_mut().* = 77i32;
    let v = g.as_ptr().*;
    let _ = g2;
    v
}
```

### Repro B2: Safe Mutation Through Shared `RwLockReadGuard`
File: `tmp/formals/deep-audit/round-84a05d05/w4_locks/rwlock_read_guard_safe_write.fl`
```flurry
use std.sync.RwLock;

pub fn main() -> i32 {
    var rw = RwLock<i32>.new(10i32);
    let r1 = rw.read();
    let r2 = rw.read();
    r1.as_ptr().* = 88i32;
    let v = r2.as_ptr().*;
    v
}
```

### Repro C: `OnceLock.get()` + `OnceLock.take()` Safe Single-Threaded Heap UAF
File: `tmp/formals/deep-audit/round-84a05d05/w4_locks/oncelock_get_take_safe_uaf.fl`
```flurry
use std.sync.OnceLock;
use std.collections.Vec;

pub fn main() -> i32 {
    var cell = OnceLock<Vec<i32>>.new();
    var v = Vec<i32>.new();
    v.push(42i32);
    let _ = cell.set(v);
    let p? = cell.get() else { return 1i32; };
    do {
        let taken? = cell.take() else { return 2i32; };
        let _ = taken;
    };
    -- `p` now points to moved-out / freed Vec storage!
    p.len().as(i32)
}
```

### Repro D: `LazyLock<T, c>` Sends `!Send` Raw Pointer Capture Across `thread.spawn`
File: `tmp/formals/deep-audit/round-84a05d05/w4_more/lazylock_send_bypass_raw_ptr.fl`
```flurry
use std.sync.LazyLock;
use std.sync.thread;

fn wrap_lazy(f: %c fn() -> T) -> LazyLock<T, c>
where T: Type, c: Type.vars.Closure
{
    LazyLock<T, c>.new(f)
}

pub fn main() -> i32 {
    var x: i32 = 42i32;
    let p: *i32 = x.ref;
    let lazy = wrap_lazy(|| -> i32 { p.* });
    let h = thread.spawn(|| -> i32 {
        lazy.force().*
    })! {
        _ => return 1i32,
    };
    let r = h.join()! { _ => return 2i32 };
    if r == 42i32 { 0i32 } else { r }
}
```

### Formal Z3 Counterexample
Script: `tmp/formals/deep-audit/round-84a05d05/verify_w4_soundness.py`
```text
[Issue 0070: MutexGuard use-after-unlock counterexample] sat [ptr_valid_by_reachability = True,
 lock_alive = True,
 guard_dropped = True]
[Issue 0070: OnceLock get+take UAF counterexample] sat [take_blocked_by_p = False,
 taken_and_dropped = True,
 p_live = True]
```

---

## Expected vs Actual Output

Commands run with `tmp/formals/deep-audit/luna-current` (built from `dev@84a05d05`) and clean sysroot `tmp/formals/deep-audit/round-84a05d05/library`:

- **Expected**:
  - Repro A: rejected with `E7302` (view invalidated when `MutexGuard` `g` is dropped at scope exit).
  - Repro B1: `unlock_raw` and `get_mut` unavailable in safe code (must be `unsafe` or private).
  - Repro B2: `RwLockReadGuard` must not expose a safe writable `*T` (only read-only view/operations like `ArcRef<T>` or `unsafe fn as_ptr`).
  - Repro C: `OnceLock.take(*self)` must not coexist safely with live borrowed views (`take` requires consuming `self` like `into_inner`, or `unsafe`), and `OnceLock`/`LazyLock` must not hand out safe writable `*T` on `Sync` shared handles.
  - Repro D: rejected by `Send` check because `%c fn() -> i32` captures non-`Send` `*i32`.
- **Actual**:
  - Repro A: `luna check` exits `0`; `build --opt-level 0` & run exits **`99`** (mutated unlocked `Mutex` via escaped pointer).
  - Repro B1: `luna check` exits `0`; `build --opt-level 0` & run exits **`77`** (safe unlock + simultaneous lock + lockless write).
  - Repro B2: `luna check` exits `0`; `build --opt-level 0` & run exits **`88`** (safe write through shared read guard).
  - Repro C: `luna check` exits `0`; `build --opt-level 0` & run exits **`1`** (reads stale `len == 1` of moved-out and freed `Vec<i32>`!).
  - Repro D: `luna check` exits **`0`** (raw `*i32` capture accepted across `thread.spawn`; `build` hits Issue 0072 ICE on `LazyLock` closure lowering).

---

## Root Cause & Recommended Fix

1. **Guards (`MutexGuard`, `RwLockWriteGuard`, `RwLockReadGuard`)**:
   - Change `MutexGuard.as_ptr(*self)` and `RwLockWriteGuard.as_ptr(*self)` return reachability from `&self.lock.* *T` to `&self *T` so the pointer cannot outlive the guard (also ensure `with_ref` does not allow escaping the pointer).
   - For `RwLockReadGuard`, replace safe `as_ptr(*self) -> *T` with a read-only view / copy/clone read methods (`get` where `T :- Copy`, `clone_value` where `T :- Clone`, or read-only `ReadRef<T>` analogous to `ArcRef<T>`, once Issue 0073 fixes `AsCell` reachability) and gate raw `as_ptr` behind `unsafe`.
2. **Lockless escape hatches**:
   - Make `Mutex.unlock_raw` private (or `pub unsafe fn`), and make `Mutex.get_mut` / `RwLock.get_mut` `pub unsafe fn` (since `*self` in Flurry does not statically guarantee exclusivity).
3. **`OnceLock` & `LazyLock`**:
   - Make `OnceLock.take(*self)` `unsafe` (or require by-value `into_inner(self)`), since any live view from `get()`/`get_or_init()` is immediately dangling after `take()` drops the payload.
   - Do not expose safe writable `*T` from `OnceLock.get`, `OnceLock.get_or_init`, `LazyLock.get`, or `LazyLock.force` on `Sync` handles; provide safe read-only views/accessors (`get_copy`/`clone_value`/read-only view) and gate raw `*T` behind `unsafe`.
4. **`LazyLock` `Send`/`Sync` bounds**:
   - Require `(%c fn() -> T) :- Send` on both `impl Send for LazyLock<T, c>` and `impl Sync for LazyLock<T, c>` (matching the closure auto-trait support already wired in `fcu_tyres` for `thread.spawn`).
