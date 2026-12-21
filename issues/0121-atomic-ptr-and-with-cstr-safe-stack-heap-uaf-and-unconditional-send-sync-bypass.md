# Issue 0121: `std.sync.atomics.AtomicPtr<T>` and `std.ffi.with_cstr` Erase Pointer Provenance via `raw_ptr` — Safe Stack/Heap UAF and Unconditional `Send`/`Sync` Data-Race Bypass

- **Severity**: Sev-0 (100% Safe Stack & Heap Use-After-Free + Cross-Thread `Send`/`Sync` Bypass on `!Send`/`!Sync` Types)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: Open (reproduced on `sound/fixes@24530a89` / `luna-s1-w34` + `library-s1-w34`)
- **Affected Subsystem**:
  - `library/std/sync/atomics.fl:369-435` (`AtomicPtr<T>`: safe `new`, `load`, `store`, `swap`, `compare_exchange`, `compare_exchange_weak` erase provenance via `ptr_addr`/`raw_ptr` and unconditionally implement `Send`/`Sync` for all `T`)
  - `library/std/ffi/c_str.fl:218-243` (`with_cstr`: converts local `stack_buf.as_mut_ptr()` via `ptr_addr` → `raw_ptr`, severing reachability from `stack_buf` even after `0103`!)

## Authoritative `docs/` Citation

- [`docs/memory/reachability.md`](../docs/memory/reachability.md): Every safe pointer (`*T`) returned or passed across an API boundary must preserve memory-view reachability to its backing storage so dangling stack/heap dereferences are statically rejected (`E7302`/`E7306`).
- [`docs/memory/unsafe.md`](../docs/memory/unsafe.md): Safe wrappers around `unsafe { builtin.mem.raw_ptr(...) }` must uphold memory safety and thread safety for all safe callers.
- [`docs/traits/declarations.md`](../docs/traits/declarations.md) & `std.sync.marker`: Types providing safe cross-thread shared access (`*T`) must not implement `Send`/`Sync` for `!Send`/`!Sync` `T` (such as `Rc<T>`).

## Minimal Self-Contained Repros

### Repro 1 — Safe Heap & Stack UAF via `AtomicPtr<T>` (`atomic_ptr_uaf.fl`)

```flurry
use std.sync.atomics.{AtomicPtr, AtomicOrdering};
use std.mem.Box;

fn leak_stack_ptr() -> *i32 {
    var x: i32 = 42;
    let ap = AtomicPtr<i32>.new(x.ref);
    ap.load(AtomicOrdering.relaxed)
}

fn leak_box_ap() -> AtomicPtr<i32> {
    let b = Box<i32>.new(11);
    AtomicPtr<i32>.new(b.as_ptr())
    -- b is DROPPED & FREED on return!
}

pub fn main() -> i32 {
    let ap = leak_box_ap();
    let _reuse = Box<i32>.new(88);
    let p = ap.load(AtomicOrdering.relaxed);
    let sp = leak_stack_ptr();
    let _ = sp.*;
    p.*
}
```

### Repro 2 — Safe `Send`/`Sync` Bypass on `!Send`/`!Sync` `Rc<i32>` (`atomic_ptr_send_race.fl`)

```flurry
use std.sync.atomics.{AtomicPtr, AtomicOrdering};
use std.sync.{Send, Sync};
use std.mem.Rc;

fn require_send(x: T) -> i32 where T :- Send { let _ = x; 1 }
fn require_sync(x: T) -> i32 where T :- Sync { let _ = x; 2 }

pub fn main() -> i32 {
    var r = Rc<i32>.new(42);
    let ap = AtomicPtr<Rc<i32>>.new(r.ref);
    let a = require_send(ap);
    let ap2 = AtomicPtr<Rc<i32>>.new(r.ref);
    let b = require_sync(ap2);
    a + b
}
```

### Repro 3 — Safe Stack UAF & Live Stack Overwrite via `std.ffi.with_cstr` (`with_cstr_uaf.fl`)

```flurry
use std.ffi.with_cstr;

fn leak_stack_cstr() -> *u8 {
    let p! = with_cstr("AAAAAAAAAAAAAAAA", |p: *u8| -> *u8 { p }) else {
        builtin.control.runtime_abort()
    };
    p
}

fn clobber_stack() -> i32 {
    var buf: Array<u8, 4096> = [90u8, 90u8, 90u8, 90u8];
    var i: usize = 0usize;
    while i < 4096usize {
        buf[i].* = 90u8;
        i = i + 1usize;
    }
    buf[0usize].*.as(i32)
}

pub fn main() -> i32 {
    let p = leak_stack_cstr();
    let _ = clobber_stack();
    -- Original string starts with 'A' (65); stack clobber overwrites freed stack_buf with 'Z' (90)!
    p.*.as(i32)
}
```

## Expected vs Actual Output

Commands executed with `tmp/formals/deep-audit/luna-current` (`sound/fixes@24530a89`, `--sysroot tmp/formals/deep-audit/library-s1-w34`):

1. **`atomic_ptr_uaf.fl`**:
   - Expected: Compile-time rejection (safe API must not permit dangling stack/heap `*i32` dereference).
   - Actual: **`luna check` exits 0**, **`AP_O0=88`**, **`AP_O2=88`** (reads `88` from reclaimed heap memory originally allocated for `Box<i32>.new(11)` and dereferences dangling stack pointer `sp`!).
2. **`atomic_ptr_send_race.fl`**:
   - Expected: Compile-time error (`AtomicPtr<Rc<i32>>` must NOT satisfy `Send`/`Sync` if safe `load()` returns dereferenceable `*Rc<i32>`).
   - Actual: **`SEND_CHECK=0`**, **`SEND_O0=3`** (`AtomicPtr<Rc<i32>>` passes both `Send` and `Sync` while offering safe `load() -> *Rc<i32>`!).
3. **`with_cstr_uaf.fl`**:
   - Expected: Compile-time `E7306` rejecting escape of pointer to local `stack_buf`.
   - Actual: **`luna check` exits 0**, **`WITH_CSTR_O0=65`**, **`WITH_CSTR_O2=90`** (live stack clobber: `'A'` overwritten with `'Z'`!).

## Formal Z3 Proof

Verified via `python3 tmp/formals/deep-audit/round-84a05d05/verify_w21_soundness.py`:
- `[PASS 1]` Provenance-erasure UAF witness: `t_drop = 10`, `t_deref = 11` (dereference after drop/free).
- `[PASS 2]` `Send`/`Sync` violation witness: `Sync(AtomicPtr<Rc>) ∧ safe_load ∧ ¬Sync(Rc)` is SAT.

## Root Cause Analysis

1. **`library/std/sync/atomics.fl:369-435`**:
   - Unlike Rust's `AtomicPtr<T>` (which stores and returns raw `*mut T` whose dereference is `unsafe`), Flurry's `*T` is a **safe** dereferenceable pointer.
   - `AtomicPtr<T>` converts any `*T` (stack or heap) to `usize` via `ptr_addr`, stores it in `Atomic<usize>`, and reconstructs an untracked `*T` via `unsafe { builtin.mem.raw_ptr(T, ...) }` in **safe** `load`, `swap`, `compare_exchange`, and `compare_exchange_weak`!
   - Furthermore, lines 377-378 declare unconditional `impl Send for AtomicPtr<T> where T: Type {}` and `impl Sync for AtomicPtr<T> where T: Type {}` with zero bounds on `T`.
2. **`library/std/ffi/c_str.fl:226-237`**:
   - `with_cstr` creates `var stack_buf = MaybeUninit<Array<u8, 4096>>.uninit()`, erases its provenance via `let dst = ptr_addr(stack_buf.as_mut_ptr())`, and passes `let ptr = unsafe { raw_ptr(u8, dst) }` to `f(ptr)`.
   - Because `raw_ptr(u8, dst)` has an empty `DepSet`, even after `0103` fixes generic `R` view-freeness in `fcu_verify`, `f(ptr)` STILL has no dependency on `stack_buf` and escapes freely!

## Recommended Fix

1. **`AtomicPtr<T>` (`library/std/sync/atomics.fl`)**:
   - Either store/return an explicit raw/FFI pointer type (`c.Ptr<T>` / `?c.Ptr<T>` or `usize` address whose dereference is `unsafe`), OR mark `load`/`swap`/`compare_exchange`/`compare_exchange_weak` (or `new`/`store`) as `unsafe fn` AND require appropriate `Send`/`Sync` bounds if safe `*T` is ever exposed.
2. **`with_cstr` (`library/std/ffi/c_str.fl`)**:
   - Derive the `*u8` passed to `f` directly from `stack_buf` (preserving `MemoryView` provenance on `stack_buf`, e.g. via a `&stack_buf` view helper or `borrow_ptr` tied to `stack_buf`), AND ensure the `owned = CString.new(text)!` fallback branch also preserves `&owned.buffer()` provenance so `0103` rejects escaping pointers in both branches.
