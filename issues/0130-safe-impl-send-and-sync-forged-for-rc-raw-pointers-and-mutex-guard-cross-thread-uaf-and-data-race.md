# Issue 0130: Safe `impl Send` / `impl Sync` Can Be Forged Without `unsafe` for `Rc<Local>`, `*Local`, `MutexGuard<Local>`, and Struct Wrappers Around `!Send` Fields — 100% Safe Cross-Thread Data Race & Stack UAF

- **Severity**: Sev-0 (Total Collapse of Thread Safety: 100% Safe Cross-Thread `Rc` Data Race / Double-Free, Cross-Thread Stack Pointer UAF, and Cross-Thread `MutexGuard` Unlock UB)
- **Status**: Resolved on branch `swarm/fix-stdlib` (commit `7f448b35`, merged to `dev@59fa191b`, DR-0014) — marked `std.sync.{Send, Sync}` as `pub unsafe trait` and migrated all stdlib, package, and test implementations to `unsafe impl`.
- **Affected Subsystem**:
  - `library/std/sync/marker.fl:33-35` (`pub trait Send {}` and `pub trait Sync {}` are safe marker traits, with no `unsafe` requirement)
  - `compiler/fcu_elab/src/sigs.rs` (`impl Send` / `impl Sync` performs zero structural field verification — unlike `impl Copy`, which checks all fields — and allows downstream user packages to implement `Send`/`Sync` for `*Local`, `Rc<Local>`, `MutexGuard<Local>`, and structs containing `Rc<i32>` or `*i32`!)

## Authoritative `docs/` Citation

- [`library/std/sync/marker.fl`](../library/std/sync/marker.fl#L21-L35):
  > - `Send`: ownership can be transferred safely across thread boundaries.
  > - `Sync`: shared access via `*T` is safe across threads.
  > `builtin.Continuation`, `TypedContinuation`, lock guards, raw pointers `*T`, and `builtin.Slice<T>` intentionally do NOT implement `Send` or `Sync`.
- [`docs/memory/unsafe.md`](../docs/memory/unsafe.md): Safe code MUST NOT be able to forge thread-safety proofs for `!Send`/`!Sync` types (non-atomic `Rc<T>`, raw pointers `*T`, `MutexGuard<T>`, `builtin.Continuation`).

## Minimal Self-Contained Repros

### Repro 1 — Safe `impl Send` / `impl Sync` on Structs Wrapping `Rc<i32>` & `*i32` (`safe_send_struct_wrap.fl`)

```flurry
use std.mem.Rc;
use std.sync.{Send, Sync};
use std.sync.thread;

struct Bad { r: Rc<i32> }
impl Send for Bad {}
impl Sync for Bad {}

struct BadPtr { p: *i32 }
impl Send for BadPtr {}

fn spawn_dangling_stack() -> i32 {
    var local: i32 = 42;
    let bp = BadPtr { p: local.ref };
    -- Sends stack pointer `*i32` across OS thread boundary in 100% SAFE code!
    let h! = thread.spawn(|| -> i32 { bp.p.* }) else { return 1; };
    let v! = h.join() else { return 2; };
    v
}

pub fn main() -> i32 {
    let r = Rc<i32>.new(10);
    let b = Bad { r: r.clone() };
    -- Shares non-atomic Rc<i32> across two OS threads in 100% SAFE code!
    let h! = thread.spawn(|| -> i32 { b.r.as_ptr().* }) else { return 3; };
    let v! = h.join() else { return 4; };
    v + spawn_dangling_stack()
}
```

### Repro 2 — Safe `impl Send` / `impl Sync` Directly on `Rc<Local>`, `*Local`, and `MutexGuard<Local>` (`safe_send_rc_thread.fl`)

```flurry
use std.mem.Rc;
use std.sync.{Send, Sync, MutexGuard};
use std.sync.thread;

struct Local { x: i32 }
impl Send for Rc<Local> {}
impl Sync for Rc<Local> {}
impl Send for *Local {}
impl Send for MutexGuard<Local> {}

pub fn main() -> i32 {
    let r = Rc<Local>.new(Local { x: 42 });
    let r2 = r.clone();
    let h! = thread.spawn(|| -> i32 { r2.as_ptr().x.* }) else { return 1; };
    let v! = h.join() else { return 2; };
    var loc = Local { x: 10 };
    let h2! = thread.spawn_with(loc.ref, |p: *Local| -> i32 { p.x.* }) else { return 3; };
    let v2! = h2.join() else { return 4; };
    v + v2
}
```

## Expected vs Actual Output

Commands executed with `tmp/formals/deep-audit/luna-current` (`sound/fixes@99431fc7` / `luna-s1-w5`, `--sysroot tmp/formals/deep-audit/library-s1-w5`):

- **`safe_send_struct_wrap.fl`**:
  - Expected: Compile error rejecting safe `impl Send for Bad` (`r: Rc<i32>` is `!Send`), `impl Sync for Bad` (`Rc<i32>` is `!Sync`), and `impl Send for BadPtr` (`p: *i32` is `!Send`).
  - Actual: **`SSW_CHECK=0`**, **`SSW_O0=52`** (spawns real OS threads with non-atomic `Rc<i32>` and stack pointer `*i32` in 100% safe code!).
- **`safe_send_rc_thread.fl`**:
  - Expected: Compile error rejecting safe `impl Send`/`Sync` on `Rc<Local>`, `*Local`, and `MutexGuard<Local>`.
  - Actual: **`SSRT_CHECK=0`**, **`SSRT_O0=52`** (spawns real OS threads with `Rc<Local>` and `*Local` in 100% safe code!).

## Formal Z3 Proof

Verified via `python3 tmp/formals/deep-audit/round-84a05d05/verify_w26_soundness.py` (`[PASS 1]`):
- `¬Send(Rc) ∧ ¬Send(*T) ∧ safe_impl_send_allowed` is SAT — any user code can trivially forge `Send`/`Sync` for arbitrary `!Send`/`!Sync` types.

## Root Cause Analysis

1. `std.sync.marker.Send` and `std.sync.marker.Sync` (`library/std/sync/marker.fl:33-35`) are plain safe traits (`pub trait Send {}`, `pub trait Sync {}`).
2. Unlike `Copy` (for which `compiler/fcu_elab/src/sigs.rs` actively verifies that every field is `Copy` and non-`Drop`), `fcu_elab` enforces **no structural field check** and **no `unsafe` gate** on user `impl Send for T` / `impl Sync for T`.
3. Worse, because `docs/traits/coherence.md:33-42` permits implementing an external trait `Send` for `Foreign<Local>` (e.g. `Rc<Local>`, `*Local`, `MutexGuard<Local>`), any user package can even directly attach `Send`/`Sync` to stdlib `!Send` wrappers around a local type!

## Recommended Fix

1. **Compiler structural verification on safe `impl Send` / `impl Sync` (or `unsafe impl Send/Sync` + auto-derivation)**:
   - Either require `unsafe` for manual `impl Send` / `impl Sync` (with safe compiler auto-derivation / `derive Send, Sync` checking that EVERY field recursively satisfies `Send` / `Sync` — identical to Rust's `unsafe auto trait Send/Sync`), OR enforce in `fcu_elab/src/sigs.rs` that a safe `impl Send for S` / `impl Sync for S` is ONLY legal when `S` is a local nominal `struct`/`enum`/`newtype` whose **every field** satisfies `Send` / `Sync`!
2. **Forbid user `impl Send`/`Sync` on foreign `!Send` wrappers (`*T`, `Rc<T>`, `MutexGuard<T>`, `RwLockReadGuard<T>`, `RwLockWriteGuard<T>`, `Slice<T>`, `builtin.Continuation`)** via negative impls / `unsafe trait` / builtin marker-trait rules.
