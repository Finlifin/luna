# Issue 0084: `static` Allows 100% Safe Unsynchronized Cross-Thread Mutation, Data Races, and `!Send` `Rc<T>` Teleportation Across `thread.spawn`

- **Severity**: Critical (Sev-0 Concurrency Soundness & `Send`/`Sync` Bypass)
- **Status**: Resolved (DR-0016 implemented: default `static id: T = init` is immutable and enforces `T :- std.sync.Sync` (`E2237`), forbids direct and pointer-deref writes in safe code (`E2262`), and explicit `static var` / uninitialized statics require `unsafe` for reads, writes, and `.ref` (`E2262`))
- **Affected Subsystem**:
  - `compiler/fcu_elab/src/exprs.rs` (`DeclKind::Static` reads `L19472–19482` and assignments `L19924–19980`)
  - `compiler/fcu_verify/src/memory_effects.rs` (missing `unsafe` / `Sync` enforcement on mutable/process-shared `static` accesses)
- **Authoritative Spec Citations**:
  - `docs/resource-management/bindings.md` (`L45`: "对可变或进程共享 `static` 的读写带有外部状态效应，不满足运行时 `pure`（P4）要求，且**跨线程共享访问须受同步协议或 `unsafe` 边界约束**")
  - `docs/program-verification/safety.md` (safe code must prevent unsynchronized concurrent data races and `!Send` cross-thread sharing)

---

## Summary

`docs/resource-management/bindings.md:45` explicitly mandates that cross-thread shared access to mutable/process-shared `static` storage must be guarded by a synchronization protocol or an `unsafe` boundary.

In the current compiler (`dev@84a05d05`):
1. `static` declarations require **no `Sync` bound** (`static TELEPORT: ?Rc<i32> = null;` is accepted even though `Rc<i32>` is neither `Send` nor `Sync`!).
2. Reading and **mutating** (`G = 42i32;`, `SHARED_OPT = null;`, `TELEPORT = null;`) ANY `static` variable is allowed in **100% safe code** — both in `main` and inside `thread.spawn(|| { ... })` closures — without requiring `unsafe` or any synchronization primitive!
3. Because accessing a `static` inside `thread.spawn(|| { ... })` does **not** capture the `static` in the closure's environment, `thread.spawn`'s `(%c fn() -> T) :- Send` bound is **completely bypassed**:
   - Arbitrary `!Send` types (`Rc<i32>`, `*i32`, etc.) can be teleported to another OS thread via a `static` slot and mutated/cloned/dropped concurrently (data race on non-atomic `Rc` refcount → heap UAF / double-free).
   - Mutable `static G: i32 = 0` and `static SHARED_OPT: ?Vec<i32> = null` can be concurrently overwritten on two OS threads in 100% safe code (classic data race & concurrent `Vec` double-free!).

---

## Minimal Self-Contained Repros

### Repro 1: Safe Concurrent Data Race on `static G: i32`
File: `tmp/formals/deep-audit/round-84a05d05/w8_probes/static_safe_thread_data_race.fl`
```flurry
use std.sync.thread;

static G: i32 = 0i32;

pub fn main() -> i32 {
    let h = thread.spawn(|| -> i32 {
        G = 42i32;
        G
    })! { _ => return 1i32 };
    G = 99i32;
    let _ = h.join();
    G
}
```

### Repro 2: Safe Cross-Thread Overwrite / Double-Free Race on `static SHARED_OPT: ?Vec<i32>`
File: `tmp/formals/deep-audit/round-84a05d05/w8_probes/static_bypasses_send_and_races_vec.fl`
```flurry
use std.sync.thread;
use std.collections.Vec;

static SHARED_OPT: ?Vec<i32> = null;

pub fn main() -> i32 {
    var v = Vec<i32>.new();
    v.push(42i32);
    SHARED_OPT = v;
    let h = thread.spawn(|| -> i32 {
        SHARED_OPT = null;
        0i32
    })! { _ => return 1i32 };
    SHARED_OPT = null;
    let _ = h.join();
    0i32
}
```

### Repro 3: Teleporting `!Send` `Rc<i32>` Across `thread.spawn` via `static`
File: `tmp/formals/deep-audit/round-84a05d05/w8_probes/static_teleports_not_send_rc_across_threads.fl`
```flurry
use std.sync.thread;
use std.mem.Rc;

static TELEPORT: ?Rc<i32> = null;

pub fn main() -> i32 {
    let r = Rc<i32>.new(42i32);
    let r2 = r.clone();
    TELEPORT = r2;
    let h = thread.spawn(|| -> i32 {
        TELEPORT = null;
        0i32
    })! { _ => return 1i32 };
    let _ = r.clone();
    let _ = h.join();
    0i32
}
```

### Formal Z3 Counterexample
Script: `tmp/formals/deep-audit/round-84a05d05/verify_w8_soundness.py`
```text
[Issue 0084: Static safe cross-thread race & !Send Rc teleportation] sat [static_rw_requires_sync_or_unsafe = False,
 closure_captures_rc = False,
 rc_is_send = False]
```

---

## Expected vs Actual Output

Commands run with `tmp/formals/deep-audit/luna-current` (`dev@84a05d05`) and clean sysroot `tmp/formals/deep-audit/round-84a05d05/library`:

- **Expected**:
  - Direct reads/writes/address-of to mutable `static` storage (and any `static` whose type is not `Sync` or that allows unsynchronized mutation) MUST require an `unsafe` block/function (just like Rust's `static mut`), OR require a `Sync` synchronization wrapper (`Atomic*` / `Mutex` / `OnceLock`) with no direct safe whole-slot reassignment `G = ...`!
- **Actual**:
  - All 3 repros pass `luna check` (`rc=0`), compile cleanly at `--opt-level 0` and `--opt-level 2`, and execute unsynchronized cross-thread mutations & `!Send` `Rc<i32>` cross-thread sharing in 100% safe code!

---

## Root Cause & Recommended Fix

Per `docs/resource-management/bindings.md:45`:
1. **Require `unsafe` for direct read/write of mutable `static` storage** (and forbid safe whole-slot assignment `S = rhs` or safe mutable `.ref` on process-global `static` in safe code unless synchronized, e.g. immutable `static` of a `Sync` type whose interior mutability is encapsulated by `Atomic*` / `Mutex` / `RwLock` / `OnceLock` — tying into `DR-0009` for the read-only access rule).
2. **Require `T :- Sync` on any `static` accessible from safe code** (rejecting `static TELEPORT: ?Rc<i32>` from safe access, and disallowing safe `static` writes altogether outside `unsafe { ... }`).
3. Note: also ensure `library/std/mem/allocator.fl`'s private static `DefaultAllocator.default` (`*SystemAllocator`) remains sound (`SystemAllocator` is a ZST `Sync` handle with no writable state).
