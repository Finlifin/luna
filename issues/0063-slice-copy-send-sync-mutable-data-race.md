# Issue 0063: `std.sync.marker` Grants `Send` and `Sync` to `Copy` + Safe-Mutable `Slice<T>` (Safe Data Race UB)

- **Severity**: Critical (Concurrency Memory Safety — Unsynchronized Data Race in 100% Safe Flurry)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: Open (`dev@84a05d05`)
- **Affected Subsystem**:
  - `library/std/sync/marker.fl` (L130-131: `impl Send for Slice<T> where T :- Sync {}`, `impl Sync for Slice<T> where T :- Sync {}`)
  - `library/builtin/mem/slice.fl` (L82: `impl Copy for Slice<T> where T {}`, L431 `ptr() -> *T`, L446 `get_ref() -> ?*T`, L743 `swap`, L811 `fill`, L841 `copy_from_slice`, L971 `sort_unstable`)
- **Authoritative `docs/` Citations**:
  - [`library/std/sync/marker.fl`](../library/std/sync/marker.fl#L22-L26) (“`Send`: ownership can be transferred safely across thread boundaries. `Sync`: shared access via `*T` is safe across threads.”)
  - [`docs/resource-management/pointers.md`](../docs/resource-management/pointers.md) (Flurry pointers `*T` permit mutation through `p.* = v`; unlike Rust `&[T]`, `builtin.Slice<T>` is a writable slice handle)

---

## Summary

`library/std/sync/marker.fl:130-131` implements both `Send` and `Sync` for `Slice<T>` whenever `T :- Sync`:

```flurry
impl Send for Slice<T> where T :- Sync {}
impl Sync for Slice<T> where T :- Sync {}
```

This rule was copied from Rust's immutable `&[T]` (`&[T]: Send + Sync where T: Sync`), **ignoring that `builtin.Slice<T>` in Flurry is simultaneously**:
1. **`Copy`** (`library/builtin/mem/slice.fl:82`: `impl Copy for Slice<T> where T {}`), AND
2. **Safe-mutable** (`fill`, `swap`, `swap_with_slice`, `reverse`, `rotate_left`, `rotate_right`, `copy_from_slice`, `clone_from_slice`, `sort_unstable`, plus safe `ptr() -> *T` / `get_ref(i) -> ?*T` returning writable `*T` pointers!).

Because `Slice<i32>` (`i32 :- Sync`) is `Copy + Send` and safely writable, 100% safe Flurry code can copy a `Slice<i32>`, send one copy to a spawned OS thread via `std.sync.thread.spawn`, and concurrently write through both copies on two threads with zero synchronization — producing a **guaranteed data race (UB)**!

(In addition, sending a `Slice<i32>` backed by a local `Vec<i32>` to a detached `thread.spawn` causes a safe cross-thread heap Use-After-Free when the `Vec` drops on return; see [`DR-0008`](../tmp/flurry-design-review/DR-0008-thread-spawn-missing-static-reachability-bound.md) for the broader missing `'static` / zero-local-dependency reachability boundary on `thread.spawn`.)

---

## Formal Counterexample (Z3 4.16.0)

Script: [`tmp/formals/deep-audit/round-84a05d05/verify_dr0008_and_w2.py`](../tmp/formals/deep-audit/round-84a05d05/verify_dr0008_and_w2.py)

```text
[Issue 0063: Safe data race on Slice<i32>] sat [synchronized = False,
 t2_writes_buf = True,
 slice_is_copy = True,
 slice_safe_mut = True,
 t1_writes_buf = True,
 slice_is_send = True]
```

---

## Minimal Self-Contained Repro & Observed Output

File: [`tmp/formals/deep-audit/round-84a05d05/send_sync2/slice_send_mutable_data_race.fl`](../tmp/formals/deep-audit/round-84a05d05/send_sync2/slice_send_mutable_data_race.fl)

```flurry
use std.collections.Vec;
use std.collections.Slice;
use std.sync.thread;

fn spawn_race() -> i32 {
    var v = Vec<i32>.new();
    v.push(1i32);
    v.push(2i32);
    let s: Slice<i32> = v.as_slice();
    let s2: Slice<i32> = s; -- Copy!
    let h = thread.spawn(|| -> i32 {
        s.fill(42i32);      -- Concurrent unsynchronized write on worker thread!
        0i32
    })! {
        _ => return 1i32,
    };
    s2.fill(77i32);         -- Concurrent unsynchronized write on main thread!
    let _ = h.join();
    0i32
}

pub fn main() -> i32 {
    spawn_race()
}
```

- **Command**:
  ```bash
  tmp/formals/deep-audit/luna-current check tmp/formals/deep-audit/round-84a05d05/send_sync2/slice_send_mutable_data_race.fl \
    --sysroot tmp/formals/deep-audit/round-84a05d05/library --no-ansi
  ```
- **Expected**: Compile-time rejection (`Slice<i32>` cannot be both `Copy` + safely mutable and `Send` / `Sync`; just like raw `*T`, a `Copy` writable view pointer MUST NOT implement `Send` or `Sync`).
- **Actual (`dev@84a05d05`)**: `luna check` **exits `0`** with 0 diagnostics!

---

## Root Cause Analysis & Recommended Fix

1. Remove `impl Send for Slice<T> where T :- Sync {}` and `impl Sync for Slice<T> where T :- Sync {}` from `library/std/sync/marker.fl:130-131` (matching `*T`, which intentionally does not implement `Send` or `Sync` in Flurry because `*T` is `Copy` and writable).
2. If read-only cross-thread slices are desired in the future, they must be a separate **read-only** slice type (analogous to `ArcRef<T>` introduced in `0e10d851`) that exposes no mutation methods or writable `*T` in safe code, and whose cross-thread lifetime is bounded (see `DR-0008`).
