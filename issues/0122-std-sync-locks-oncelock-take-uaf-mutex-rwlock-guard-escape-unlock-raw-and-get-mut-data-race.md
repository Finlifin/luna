# Issue 0122: `std.sync.locks` Soundness Failures — `OnceLock.take` Safe Heap UAF, `MutexGuard`/`RwLockGuard.as_ptr` Escape Past Unlock, Safe `Mutex.unlock_raw`, and Shared `get_mut` Lock Bypass

- **Severity**: Sev-0 (100% Safe Heap UAF + Lock-Free Data Race / Mutual-Exclusion Violation)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: Open (reproduced on `sound/fixes@24530a89` / `luna-s1-w34` + `library-s1-w34`)
- **Affected Subsystem**:
  - `library/std/sync/locks.fl:600-635` (`OnceLock<T>.take(*self)` omits `outcomes kill(self.value)` and takes shared `*self` on a `Sync` type!)
  - `library/std/sync/locks.fl:137-149, 321-355` (`MutexGuard.as_ptr`, `RwLockReadGuard.as_ptr`, `RwLockWriteGuard.as_ptr` return `&self.lock.* *T` instead of `&self *T`; `with_ref` omits `&self` reachability)
  - `library/std/sync/locks.fl:121-129, 311-314` (`Mutex.unlock_raw(*self)` is `pub fn` safe; `Mutex.get_mut(*self)` and `RwLock.get_mut(*self)` take shared `*self` without exclusivity)
  - `library/std/sync/locks.fl:793-832` (`LazyLock.with_ref` omits `&self`; `impl Send/Sync for LazyLock<T, c>` ignores captured closure env `c`)

## Authoritative `docs/` Citation

- [`docs/memory/reachability.md`](../docs/memory/reachability.md): Methods that destroy or move out backing storage observed by earlier views MUST invalidate those views via `outcomes kill(...)`, and guard-scoped views MUST be anchored to the guard (`&self`), not the outer lock (`&self.lock.*`).
- [`docs/memory/unsafe.md`](../docs/memory/unsafe.md): Synchronization primitives (`Mutex`, `RwLock`, `OnceLock`) must not permit safe callers to violate mutual exclusion, unlock held guards arbitrarily, or dereference moved-out/freed inner values.

## Minimal Self-Contained Repro (`locks_uaf.fl`)

```flurry
use std.sync.{Mutex, OnceLock};
use std.mem.Box;

fn oncelock_take_uaf() -> i32 {
    var cell = OnceLock<Box<i32>>.new();
    let _ = cell.set(Box<i32>.new(11));
    let p_box = cell.get() match {
        p? => p,
        null => builtin.control.runtime_abort(),
    };
    let p_val = p_box.as_ptr();
    -- take() moves out & drops Box<i32> while p_box and p_val are STILL LIVE!
    if true {
        let taken = cell.take();
        let _ = taken;
    }
    -- Reclaim freed Box<i32> slab!
    let _reuse = Box<i32>.new(88);
    p_val.*
}

fn mutex_guard_escape_uaf() -> i32 {
    var m = Mutex<i32>.new(42);
    var escaped: ?*i32 = null;
    if true {
        let g = m.lock();
        escaped = g.as_ptr();
        -- g is DROPPED & MUTEX IS UNLOCKED right here!
    }
    -- Re-lock (or mutate concurrently from another thread) while `escaped` is STILL LIVE!
    let g2 = m.lock();
    g2.as_ptr().* = 77;
    escaped match {
        p? => p.*,
        null => 0,
    }
}

pub fn main() -> i32 {
    let a = oncelock_take_uaf();
    let b = mutex_guard_escape_uaf();
    a + b
}
```

## Expected vs Actual Output

Command executed with `tmp/formals/deep-audit/luna-current` (`sound/fixes@24530a89`, `--sysroot tmp/formals/deep-audit/library-s1-w34`):
```bash
tmp/formals/deep-audit/luna-current build tmp/formals/deep-audit/round-84a05d05/w21/locks_uaf.fl --opt-level 0 -o ...
tmp/formals/deep-audit/luna-current build tmp/formals/deep-audit/round-84a05d05/w21/locks_uaf.fl --opt-level 2 -o ...
```
- **Expected**: `luna check` MUST reject BOTH `oncelock_take_uaf` (`E7302` invalidated view on `cell.value`) AND `mutex_guard_escape_uaf` (`E7302` pointer escapes dropped guard `g`).
- **Actual**: **`luna check` exits 0**, **`LOCKS_O0=165`**, **`LOCKS_O2=165`** (`88` from freed `Box<i32>` UAF + `77` from post-unlock escaped `MutexGuard` pointer!).

## Formal Z3 Proof

Verified via `python3 tmp/formals/deep-audit/round-84a05d05/verify_w21_soundness.py`:
- `[PASS 3]` `OnceLock.take` UAF proven: `epoch_at_get == epoch_after_take` (0 == 0) while backing `Box<i32>` is already freed.
- `[PASS 4]` `MutexGuard.as_ptr` escape witness: `t_unlock = 5 < t_access = 6 <= t_lock_drop = 20`.

## Root Cause Analysis

1. **`OnceLock<T>.take(*self)` (`locks.fl:600-617`)**:
   - Reads and moves out `self.value` via `unsafe { self.value.assume_init_read() }` WITHOUT declaring `outcomes kill(self.value)` — so single-threaded views returned by `cell.get()` / `cell.get_or_init()` remain valid after `take()` drops `T` (safe heap UAF on `OnceLock<Box<T>>`).
   - Worse, `OnceLock<T>` implements `Sync` (`locks.fl:734`), and `*self` in Flurry does NOT guarantee unique/exclusive ownership across threads — so Thread B can safely call `cell.take()` while Thread A holds a live `*T` from `cell.get()`, causing an unpreventable cross-thread UAF! (In Rust, `OnceLock::take(&mut self)` requires `&mut self` exclusively; in Flurry without unique borrows, `take(*self)` is fundamentally unsound as a safe method on a `Sync` `OnceLock` and should be `into_inner(self)` by value or `unsafe fn take(*self)` with `outcomes kill(self.value)`!)
2. **Guard pointer provenance anchored to outer lock instead of guard (`locks.fl:137, 321, 346`)**:
   - `MutexGuard.as_ptr(*self) -> &self.lock.* *T`, `RwLockReadGuard.as_ptr(*self) -> &self.lock.* *T`, and `RwLockWriteGuard.as_ptr(*self) -> &self.lock.* *T` declare reachability on `self.lock.*` (the outer `Mutex`/`RwLock`) instead of `self` (the guard). Thus the returned `*T` stays valid after `guard.drop()` unlocks the lock!
   - Likewise, `MutexGuard.with_ref`, `RwLockWriteGuard.with_ref`, `OnceLock.with_ref`, and `LazyLock.with_ref` return `R` without scoping/anchor restrictions.
3. **Safe `Mutex.unlock_raw(*self)` (`locks.fl:125`) and shared `Mutex.get_mut(*self)` / `RwLock.get_mut(*self)` (`locks.fl:121, 311`)**:
   - `unlock_raw` is `pub fn` (not private or `unsafe fn`), allowing any thread to clear `self.state` to `0` while another thread holds `MutexGuard<T>`.
   - `Mutex.get_mut(*self)` and `RwLock.get_mut(*self)` are `pub fn` taking shared `*self` (no exclusivity in Flurry!), allowing lock-free concurrent mutation of `self.data` on a `Sync` `Mutex`/`RwLock` while other threads hold locks.
4. **`LazyLock<T, c>` (`locks.fl:820-832`)**:
   - Unconditionally implements `Send` and `Sync` without requiring captured closure environment `c` to be `Send` (already marked with a TODO comment, allowing `!Send` captures like `Rc<T>` to cross threads).

## Recommended Fix

1. Anchor `MutexGuard.as_ptr`, `RwLockReadGuard.as_ptr`, and `RwLockWriteGuard.as_ptr` to **`&self *T`** (the guard, NOT `&self.lock.*`), so pointers cannot outlive the guard's drop/unlock.
2. Make `Mutex.unlock_raw` private (or `pub unsafe fn`), and make `Mutex.get_mut` / `RwLock.get_mut` `pub unsafe fn` (or replace with by-value `into_inner(self)`), since `*self` is not an exclusive borrow across threads.
3. Replace safe `OnceLock.take(*self)` with by-value `pub fn into_inner(self) -> ?T` (and if `take(*self)` is kept, mark it `pub unsafe fn` with `outcomes kill(self.value)`).
4. Audit `with_ref` on `MutexGuard`/`RwLockWriteGuard`/`OnceLock`/`LazyLock` alongside `0103`, and gate `LazyLock<T, c>` `Send`/`Sync` on closure-capture `Send`.
