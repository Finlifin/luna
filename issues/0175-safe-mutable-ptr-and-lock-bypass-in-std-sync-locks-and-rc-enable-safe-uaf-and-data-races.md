# Issue 0175: Safe lock-bypass and shared-mutable-`*T` APIs in `std.sync.locks` and `std.mem.Rc` enable 100%-safe heap UAF, lock-exclusivity breach, and data races

- **Severity**: **Sev-0** (100%-safe single-threaded heap use-after-free via `Rc`, 100%-safe lock-exclusivity breach on `Mutex` and `RwLock`, 100%-safe mutation through shared `RwLockReadGuard`, `OnceLock`, and `LazyLock`, and cross-thread data races / UAF)
- **Status**: Resolved on branch `swarm/fix-stdlib` (commit `fc32081f`, merged to `dev@59fa191b`) — gated raw-pointer / lock-bypassing APIs on `Rc`, `Mutex.get_mut`, `RwLock.get_mut`, `RwLockReadGuard.as_ptr`, `OnceLock`, and `LazyLock` behind `pub unsafe fn` with safe read-only/consuming alternatives.
- **Affected Subsystem**:
  - `library/std/mem/rc.fl:122-130` (`Rc.as_ptr(*self) -> *T`, `Rc.with_ref(*self, f: %c fn(*T) -> R)`)
  - `library/std/sync/locks.fl:121-123` (`Mutex.get_mut(*self) -> &self.data *T`)
  - `library/std/sync/locks.fl:318-320` (`RwLock.get_mut(*self) -> &self.data *T`)
  - `library/std/sync/locks.fl:328-331` (`RwLockReadGuard.as_ptr(*self) -> &self *T`)
  - `library/std/sync/locks.fl:621-744` (`OnceLock.take(*self)`, `OnceLock.with_ref(*self, ...)`, `OnceLock.get(*self) -> ?*T`, `OnceLock.get_or_init(*self, ...) -> *T`, `OnceLock.get_or_try_init(*self, ...) -> !E *T`)
  - `library/std/sync/locks.fl:800-848` (`LazyLock.force(*self) -> *T`, `LazyLock.with_ref(*self, ...)`, `LazyLock.get(*self) -> ?*T`)

## Authoritative `docs/` & Precedent Citations

- `docs/memory/index.md` & `docs/safety/index.md`: Flurry `*T` pointers permit both reads and writes (Flurry does not distinguish `&T` vs `&mut T` at the pointer type level). Any safe library API that exposes a `*T` to shared state without guaranteeing exclusive access breaks memory safety and data-race freedom.
- **Direct precedent already established in `library/std/mem/arc.fl:13-20, 216-285`**:
  > *"Because Flurry `*T` permits mutation, `ArcRef<T>` intentionally withholds direct `*T` access in safe code and exposes only read-only value operations (`get`, `clone_value`, `Eq`, `Debug`, `Display`). Escaping to a raw `*T` requires `unsafe { view.as_ptr() }` with caller-verified synchronization."*
  `Arc<T>` accordingly exposes:
  - safe read-only `ArcRef<T>` (`as_ref`, `with_view`, `get` for `Copy`, `clone_inner` for `Clone`),
  - safe `get_mut(*self) -> ?*T` ONLY when `strong_count() == 1`, and
  - `pub unsafe fn as_ptr(*self)` and `pub unsafe fn with_ref(*self, ...)`.

## Summary & Root Cause Analysis

Unlike `Arc<T>`, both `Rc<T>` and the synchronization primitives in `library/std/sync/locks.fl` still expose safe writable `*T` pointers (or destructive `*self` operations) on shared state:

1. **`Rc<T>.as_ptr(*self) -> &self.pointee() *T` & `Rc<T>.with_ref(*self, f: %c fn(*T) -> R)` (`rc.fl:122-130`)**:
   - Returns a writable `*T` even when `strong_count() > 1`.
   - Cloned `Rc` handles (`rc1` and `rc2 = rc1.clone()`) are distinct locals whose memory views are not connected by the borrow/view checker (`E7302`).
   - Deriving `let p: *i32 = rc1.as_ptr().bx.as_ptr()` and mutating `rc2.as_ptr().* = ...` drops and frees the old `Box<i32>` while `p` remains live and dereferenced in **100% safe single-threaded Flurry** -> live heap use-after-free!

2. **`Mutex<T>.get_mut(*self) -> &self.data *T` (`locks.fl:121-123`) & `RwLock<T>.get_mut(*self) -> &self.data *T` (`locks.fl:318-320`)**:
   - In Rust, `Mutex::get_mut(&mut self)` is safe ONLY because `&mut self` statically guarantees no other reference or lock guard exists.
   - In Flurry, `*self` is NOT exclusive: a caller (or another thread sharing a `Sync` `Mutex`/`RwLock`) can call `m.get_mut().* = ...` or `rw.get_mut().* = ...` **without acquiring any lock**, even while a `MutexGuard` or `RwLockWriteGuard` is actively held!

3. **`RwLockReadGuard<T>.as_ptr(*self) -> &self *T` (`locks.fl:328-331`)**:
   - Multiple concurrent readers (on the same thread or across threads) simultaneously hold `RwLockReadGuard<T>`.
   - Returning a writable `*T` in safe code lets any reader mutate the lock-protected value concurrently with other readers -> immediate 100%-safe read-lock breach and cross-thread data race!

4. **`OnceLock<T>` (`locks.fl:621-744`) & `LazyLock<T, c>` (`locks.fl:800-848`)**:
   - Both implement `Sync` (`T :- Send + Sync`).
   - Safe `OnceLock.{get, get_or_init, get_or_try_init, with_ref}` and `LazyLock.{force, get, with_ref}` all hand out writable `*T` to unlimited concurrent callers -> 100%-safe mutation of shared `Sync` state and cross-thread data races!
   - Worse, **`OnceLock.take(*self) -> ?T` (`locks.fl:621-647`)** takes shared `*self`, transitions `state` `2 -> 1 -> 0`, and moves `T` out via `assume_init_read()` even while concurrent threads hold pointers from `get()` -> 100%-safe cross-thread heap UAF / double-drop!

## Formal Z3 Counterexamples (`tmp/formals/deep-audit/round-84a05d05/w47/verify_w47_soundness.py`)

- **UAF Witness**: Two aliased handles `h1, h2` where `h1` holds a derived pointer into a `Box` and `h2` can safely write through `*T` -> drops `Box` (`heap_live_t1 = False`) while `h1_holds_ptr = True` (SAT).
- **Lock-Exclusivity Witness**: `lock_state == -1` (write/mutex locked by `writer_a`) while `writer_b` writes via safe `get_mut(*self)` without acquiring the lock (SAT).

## Minimal Self-Contained Repros (100% Safe Flurry — ZERO `unsafe`)

### Repro A: 100%-safe single-threaded Heap UAF via `Rc.as_ptr()` (`tmp/formals/deep-audit/round-84a05d05/w47/w47_3c_rc_clone_uaf.fl`)

```flurry
use std.mem.{Box, Rc};

struct PoisonBox {
    bx: Box<i32>,
}

impl Drop for PoisonBox {
    fn drop(*self) {
        self.bx.as_ptr().* = 99;
    }
}

pub fn main() -> i32 {
    let rc1 = Rc<PoisonBox>.new(PoisonBox { bx: Box<i32>.new(11) });
    let rc2 = rc1.clone();
    let p: *i32 = rc1.as_ptr().bx.as_ptr();
    -- Mutate through cloned alias rc2 -> drops old PoisonBox, poisoning & freeing its Box<i32>!
    rc2.as_ptr().* = PoisonBox { bx: Box<i32>.new(22) };
    -- Dereference dangling heap pointer `p` in 100% safe Flurry!
    p.*
}
```

### Repro B: 5 live 100%-safe lock-bypass & shared-mutation breaches in `std.sync.locks` (`tmp/formals/deep-audit/round-84a05d05/w47/w47_3e_locks_safe_breach.fl`)

```flurry
use std.sync.{Mutex, RwLock, OnceLock, LazyLock};

fn test_mutex_lock_bypass() -> i32 {
    let m = Mutex<i32>.new(10);
    let g = m.lock();
    m.get_mut().* = 77;
    if g.as_ptr().* == 77 { 1 } else { 0 }
}

fn test_rwlock_lock_bypass() -> i32 {
    let rw = RwLock<i32>.new(10);
    let w = rw.write();
    rw.get_mut().* = 66;
    if w.as_ptr().* == 66 { 2 } else { 0 }
}

fn test_rwlock_read_guard_mutate() -> i32 {
    let rw = RwLock<i32>.new(10);
    let r1 = rw.read();
    let r2 = rw.read();
    r2.as_ptr().* = 88;
    if r1.as_ptr().* == 88 { 4 } else { 0 }
}

fn test_oncelock_shared_mutate() -> i32 {
    let cell = OnceLock<i32>.new();
    cell.set(10) match { _! => {}, error _ => return 0 };
    let p1 = cell.get() match { q? => q, null => return 0 };
    let p2 = cell.get() match { q? => q, null => return 0 };
    p2.* = 55;
    if p1.* == 55 { 8 } else { 0 }
}

fn test_lazylock_shared_mutate() -> i32 {
    let cell = LazyLock<i32, _>.new(|| 10);
    let p1 = cell.force();
    let p2 = cell.force();
    p2.* = 44;
    if p1.* == 44 { 16 } else { 0 }
}

pub fn main() -> i32 {
    test_mutex_lock_bypass()
        + test_rwlock_lock_bypass()
        + test_rwlock_read_guard_mutate()
        + test_oncelock_shared_mutate()
        + test_lazylock_shared_mutate()
}
```

## Exact Expected vs Actual Output

Tested on `luna-s1-wave15` (`sound/fixes@3cfbb86c`, `--sysroot library-s1-wave15`):
- **Repro A (`w47_3c_rc_clone_uaf.fl`)**:
  - Expected: Rejected at compile time (`Rc.as_ptr` must not return a writable `*T` in safe code when `strong_count() > 1`).
  - Actual: `luna check` exits **0**; `-O0` and `-O2` both execute the heap UAF and return **`0`** (glibc `free()` overwrote the freed chunk's first bytes, clobbering both original `11` and drop-poison `99`).
- **Repro B (`w47_3e_locks_safe_breach.fl`)**:
  - Expected: All 5 lock-bypass / shared-mutable-`*T` operations rejected in safe code.
  - Actual: `luna check` exits **0**; **`O0 EXIT=31 | O2 EXIT=31`** (`1 + 2 + 4 + 8 + 16 = 31` — every single breach succeeds in 100% safe Flurry!).

## Recommended Fix

Apply the exact same sound pattern already used by `Arc<T>` / `ArcRef<T>` in `library/std/mem/arc.fl`:
1. **`Rc<T>` (`library/std/mem/rc.fl`)**:
   - Introduce read-only `RcRef<T>` (mirroring `ArcRef<T>`: safe `get` for `Copy`, `clone_value` for `Clone`, `Eq`, `Debug`, `Display`, and `pub unsafe fn as_ptr`), plus safe `Rc.as_ref(*self) -> &self.pointee() RcRef<T>`, `Rc.with_view`, `Rc.clone_inner` (`T :- Clone`), and `Rc.get_mut(*self) -> &self.pointee() ?*T` (returns `null` unless `strong_count() == 1`).
   - Change `Rc.as_ptr(*self)` and `Rc.with_ref(*self, ...)` to **`pub unsafe fn`** (updating `Debug for Rc` to use `self.as_ref()` just like `Arc`).
2. **`Mutex<T>` & `RwLock<T>` (`library/std/sync/locks.fl`)**:
   - Change `Mutex.get_mut(*self)` and `RwLock.get_mut(*self)` to **`pub unsafe fn get_mut(*self)`** (caller must prove exclusive access with no active guards or concurrent threads; safe exclusive extraction already exists via `into_inner(self)`!).
3. **`RwLockReadGuard<T>` (`library/std/sync/locks.fl`)**:
   - Change `RwLockReadGuard.as_ptr(*self)` to **`pub unsafe fn as_ptr(*self)`**, and provide safe read-only value access (`get(*self) -> T` where `T :- Copy`, `clone_value(*self) -> T` where `T :- Clone`, or a read-only `ReadRef<T>` view mirroring `ArcRef<T>`).
4. **`OnceLock<T>` & `LazyLock<T, c>` (`library/std/sync/locks.fl`)**:
   - Change `OnceLock.{get, get_or_init, get_or_try_init, with_ref}` and `LazyLock.{force, get, with_ref}` to either return a read-only view (e.g. `SharedRef<T>` / `OnceRef<T>` mirroring `ArcRef<T>`, with `get_copy`/`clone_value`/`Eq`/`Debug`/`Display` and `unsafe fn as_ptr`) OR mark the raw `*T`-returning variants `pub unsafe fn` while providing safe read-only value/view accessors (`get_copy` / `clone_value` / `get_or_init_copy` / `force_ref` returning a read-only view).
   - Change **`OnceLock.take(*self) -> ?T`** to either **`pub unsafe fn take(*self) -> ?T`** (requires exclusive access with no concurrent readers) or **`pub fn into_inner(self) -> ?T`** (safe because consuming owned `self` guarantees exclusivity!).
