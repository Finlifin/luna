# Issue 0199: Safe `Vec.as_ptr`, `Slice.as_ptr`, and `Slice.as_ptr_range` Return Null, Uninitialized/Freed, and One-Past-The-End `*T` Pointers, Enabling Safe `SIGSEGV`, OOB Write, and Double-Free

- **Severity**: Sev-0 (100%-safe NULL pointer dereference `SIGSEGV`, 100%-safe out-of-bounds stack/heap memory write, and 100%-safe double-drop / double-free)
- **Status**: Resolved on branch `swarm/fix-stdlib` (commit `977ff545`, merged to `dev@59fa191b`) — gated `Vec.as_ptr` and `Slice.{ptr, as_ptr, as_ptr_range}` behind `pub unsafe fn`.
- **Affected Subsystem**:
  - `library/std/collections/vec.fl:148-150` (`pub fn as_ptr(*self) -> &self *T`)
  - `library/builtin/mem/slice.fl:495-504` (`pub fn as_ptr(*self) -> &self.* *T` and `pub fn as_ptr_range(*self) -> &self.* Tuple<*T, *T>`)

## Authoritative `docs/` Citations

- `docs/resource-management/pointers.md`:
  - Flurry's `*T` is a safe, non-null, properly aligned, dereferenceable pointer to a live, initialized value of type `T`; reading (`p.*`) and writing (`p.* = v`, which drops the previous `T`!) require no `unsafe` block.

## Root Cause Analysis

Unlike Rust's `*const T` / `*mut T` raw pointers (whose dereference requires `unsafe`), Flurry's `*T` is directly dereferenceable and writable in **100%-safe code**. Exposing safe `as_ptr` / `as_ptr_range` methods returning bare `*T` violates the `*T` validity invariant in four fatal ways:

1. **Empty `Vec<T>.new().ref.as_ptr()` (`vec.fl:148`)**: For `len == 0` and `raw_addr == 0`, returns a **NULL `*T` (`0x0`)** in safe code; dereferencing `p.*` immediately crashes with hardware **`SIGSEGV` (`O0=139`)** and triggers LLVM null-deref UB at `-O2` (`O2=0`).
2. **Cleared or `with_capacity`-only `Vec<T>.ref.as_ptr()` (`vec.fl:148`)**: When `cap > 0` and `len == 0` (e.g. after `v.ref.clear()` or `Vec.with_capacity(4)`), `raw_addr` is non-null, so `v.ref.as_ptr()` returns a safe `*T` pointing at **uninitialized or already-dropped slot 0**. Writing `p.* = val` invokes `Drop.drop` on the already-dropped/uninitialized `T` — causing **100%-safe double-drop & double-free** on `Vec<TrackBox>`! (Additionally, `Vec.as_ptr` declares `&self *T` instead of `&self.buffer() *T`.)
3. **Empty `Slice<T>.empty().ref.as_ptr()` (`slice.fl:495`)**: Returns a **NULL `*T` (`0x0`)** in safe code; `p.*` crashes with **`SIGSEGV` at both `-O0` (`139`) and `-O2` (`139`)**.
4. **`Slice.as_ptr_range()` (`slice.fl:499-503`)**: Even on a **non-empty** `Slice<T>`, `end = raw_ptr(T, slot_address(T, base, self.raw_len.*))` is a **one-past-the-end out-of-bounds pointer** typed as safe `*T`! Dereferencing or assigning `end.* = val` performs a **100%-safe out-of-bounds stack/heap memory write** past the slice boundary (or into uninitialized `Vec` spare capacity / adjacent stack variables).

## Minimal Self-Contained Repros

### Repro 1: 3-line 100%-safe NULL deref `SIGSEGV` via `Vec.as_ptr()`

File: `tmp/formals/deep-audit/round-84a05d05/w61_vec/w61_1c_vec_empty_as_ptr_sigsegv.fl`

```flurry
use std.collections.Vec;

pub fn main() -> i32 {
    let v = Vec<i32>.new();
    let p: *i32 = v.ref.as_ptr();
    p.*
}
```

### Repro 2: 100%-safe double-drop & double-free via `Vec.clear()` + `Vec.as_ptr()`

File: `tmp/formals/deep-audit/round-84a05d05/w61_vec/w61_1b_vec_as_ptr_null_and_double_free.fl`

```flurry
use std.collections.Vec;
use std.mem.Box;
use std.sync.atomics.{AtomicOrdering, AtomicU32, static_atomic_u32};

static DROPS: AtomicU32 = static_atomic_u32(0u32);

struct TrackBox {
    b: Box<i32>,
}

impl Drop for TrackBox {
    fn drop(*self) {
        let _ = DROPS.fetch_add(1u32, AtomicOrdering.relaxed);
    }
}

pub fn main() -> i32 {
    var v = Vec<TrackBox>.new();
    v.ref.push(TrackBox { b: Box<i32>.new(111) });
    v.ref.clear();
    let d_after_clear = DROPS.load(AtomicOrdering.relaxed);
    let p: *TrackBox = v.ref.as_ptr();
    p.* = TrackBox { b: Box<i32>.new(222) };
    let d_after_overwrite = DROPS.load(AtomicOrdering.relaxed);
    if d_after_clear == 1u32 and d_after_overwrite == 2u32 { 77 } else { 0 }
}
```

### Repro 3: 3-line 100%-safe NULL deref `SIGSEGV` via `Slice.empty().as_ptr()`

File: `tmp/formals/deep-audit/round-84a05d05/w61_vec/w61_1e_slice_empty_as_ptr_sigsegv.fl`

```flurry
pub fn main() -> i32 {
    let s = Slice<i32>.empty();
    let p: *i32 = s.ref.as_ptr();
    p.*
}
```

### Repro 4: 100%-safe out-of-bounds stack & heap write via `Slice.as_ptr_range()`

File: `tmp/formals/deep-audit/round-84a05d05/w61_vec/w61_1d_slice_as_ptr_range_oob.fl`

```flurry
use std.collections.Vec;

fn test_slice_end_oob_write() -> i32 {
    var a: Array<i32, 2> = [10, 20];
    let s = a.ref.as_slice();
    let (left, _) = s.ref.split_at(1usize) match {
        p? => p,
        null => return 0,
    };
    let (_, sub_end) = left.ref.as_ptr_range();
    sub_end.* = 999;
    if a[1usize].* == 999 { 1 } else { 0 }
}

fn test_vec_slice_end_oob_heap() -> i32 {
    var v = Vec<i32>.with_capacity(4usize);
    v.ref.push(11);
    let s = v.ref.as_slice();
    let (_, end) = s.ref.as_ptr_range();
    end.* = 555;
    if end.* == 555 { 2 } else { 0 }
}

pub fn main() -> i32 {
    test_slice_end_oob_write() + test_vec_slice_end_oob_heap()
}
```

## Exact Expected vs Actual Output

On `luna-s1-wave18` (`dev@ba924ba9`):
- **Repro 1 (`w61_1c`)**: `CHECK=0`, **`O0=139` (`SIGSEGV`)**, **`O2=0` (UB)**.
- **Repro 2 (`w61_1b`)**: `CHECK=0`, **`O0=77`**, **`O2=77`** (single `TrackBox` dropped TWICE; freed `Box<i32>` double-freed!).
- **Repro 3 (`w61_1e`)**: `CHECK=0`, **`O0=139` (`SIGSEGV`)**, **`O2=139` (`SIGSEGV`)**.
- **Repro 4 (`w61_1d`)**: `CHECK=0`, **`O0=3`**, **`O2=3`** (both stack sub-slice OOB write and `Vec` spare-capacity OOB write succeeded in 100%-safe code!).

## Z3 Formal Proof Summary

Script: `tmp/formals/deep-audit/round-84a05d05/w62_union/verify_w62_soundness.py` (`check_0199_vec_slice_as_ptr`):
- Z3 confirms both counterexamples against Flurry's safe `*T` validity invariant `addr != 0 ∧ 0 <= idx < len`: empty `Vec`/`Slice` (`len = 0, addr = 0`) and `as_ptr_range().1` (`len = 1, idx = 1`).

## Recommended Fix

1. `Vec.as_ptr(*self)` and `Slice.as_ptr(*self)` must either:
   - Be marked `pub unsafe fn as_ptr(*self)` (with `&self.buffer() *T` on `Vec`), OR
   - Return `&self.buffer() ?*T` / `&self.* ?*T` returning `null` whenever `self.is_empty()` (just like `get_ref(0)` / `first()`), leaving raw address access to `as_addr() -> usize`.
2. `Slice.as_ptr_range(*self)` **cannot** soundly return `Tuple<*T, *T>` in safe code because the end pointer is inherently one-past-the-end (not dereferenceable); mark it `pub unsafe fn as_ptr_range` or return `Tuple<usize, usize>` (`as_addr_range`).
