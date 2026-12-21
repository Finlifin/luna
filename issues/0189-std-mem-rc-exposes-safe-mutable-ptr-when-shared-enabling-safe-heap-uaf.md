# Issue 0189: `std.mem.Rc` Exposes Safe Mutable `*T` via `as_ptr` / `with_ref` While Shared (`strong_count > 1`), Enabling 6-Line 100%-Safe Heap Use-After-Free

- **Severity**: Sev-0 (Critical Memory-Safety Unsoundness in `std`: 100%-safe heap use-after-free on `Rc<Box<T>>` and `Rc<Vec<T>>`)
- **Status**: Resolved on branch `swarm/fix-stdlib` (commit `fc32081f`, merged to `dev@59fa191b`) — gated `Rc.as_ptr`/`with_ref` behind `pub unsafe fn` and introduced safe read-only `RcRef<T>` and unique-owner `get_mut`.
- **Affected Subsystem**:
  - `library/std/mem/rc.fl:58-80` (`impl Clone for Rc`: missing `outcomes ... kill(self.pointee())`)
  - `library/std/mem/rc.fl:122-130` (`Rc.as_ptr(*self) -> *T` and `Rc.with_ref(*self, fn(*T) -> R)` exposing mutable `*T` in safe code even when `strong_count() > 1`)

## Authoritative Specification Citations
- `docs/resource-management/pointers.md` & `docs/resource-management/memory-effects.md`:
  - In Flurry, `*T` permits mutation (`p.* = new_val` drops the previous `T` and writes the new value).
  - Safe standard library abstractions wrapping `unsafe` raw pointers MUST uphold memory safety (no use-after-free).
- Compare `library/std/mem/arc.fl:13-20, 50-60, 152-160, 220-258` (fixed in Issue `0175`):
  > Because Flurry `*T` permits mutation, `ArcRef<T>` intentionally withholds direct `*T` access in safe code and exposes only read-only value operations (`get`, `clone_value`, `Eq`, `Debug`, `Display`). Escaping to a raw `*T` requires `unsafe { view.as_ptr() }`...
  > `Arc.get_mut(*self)` checks `strong == 1` and `Arc.clone(*self)` declares `outcomes ... kill(self.pointee())`.
  `std.mem.Rc` was NOT given the same protection!

## Minimal Self-Contained Repro (`w54_3a_rc_safe_uaf.fl`)
```flurry
use std.prelude.*;
use std.mem.Rc;
use std.mem.Box;
use std.collections.Vec;

-- Vector 1: 100%-SAFE Heap Use-After-Free via `Rc.as_ptr()` on `Rc<Box<i32>>`!
fn test_rc_box_uaf() -> i32 {
    let r1 = Rc<Box<i32>>.new(Box<i32>.new(111));
    let r2 = r1.ref.clone();
    -- Borrow inner heap pointer through r1
    let dangling: *i32 = r1.ref.as_ptr().as_ptr();
    -- Mutate the SAME shared RcBox through r2, dropping & freeing the old Box<i32>!
    r2.ref.as_ptr().* = Box<i32>.new(222);
    -- Reclaim and poison freed heap slot
    let _p1 = Box<i32>.new(999);
    let _p2 = Box<i32>.new(888);
    let _p3 = Box<i32>.new(777);
    let _p4 = Box<i32>.new(666);
    -- Read freed memory in 100%-safe code!
    dangling.*
}

-- Vector 2: 100%-SAFE Heap Use-After-Free via `Rc.as_ptr()` on `Rc<Vec<i32>>`!
fn test_rc_vec_uaf() -> i32 {
    var v = Vec<i32>.new();
    v.ref.push(42);
    let r1 = Rc<Vec<i32>>.new(v);
    let r2 = r1.ref.clone();
    let sl = r1.ref.as_ptr().as_slice();
    let elem: *i32 = sl[0usize];
    var i: i32 = 0;
    while i < 128 {
        r2.ref.as_ptr().push(i + 1000);
        i = i + 1;
    }
    elem.*
}

fn main() -> i32 {
    let a = test_rc_box_uaf();
    let b = test_rc_vec_uaf();
    if a != 111 or b != 42 { return 77; }
    42
}
```

## Expected vs Actual Output
- **Expected**: Safe code MUST NOT be able to obtain a mutable `*T` to a shared `Rc<T>` (`strong_count > 1`) and drop/reallocate the payload while another handle (`r1`) holds live interior pointers into it.
- **Actual (`luna-s1-wave17` @ `caae69a5`)**:
  - `luna check`: exit **`0`** (zero errors!)
  - `luna build --opt-level 0` & `--opt-level 2`: exit **`0`**
  - Native execution: **`O0 = 77 | O2 = 77`** (`dangling.*` and `elem.*` read poisoned/freed heap memory!).

## Formal Verification (Z3)
`tmp/formals/deep-audit/round-84a05d05/w54/verify_w54_soundness.py`:
- `[0189] Z3 SAT (100%-safe Rc<Box<T>> heap UAF): [r1_local_id = 1, r2_local_id = 0, strong_count = 2, r2_addr = 0, r1_addr = 0, exposes_mut_ptr_when_shared = True]`

## Root Cause Analysis
In `library/std/mem/rc.fl:122-130`:
```flurry
pub fn as_ptr(*self) -> &self.pointee() *T {
    let box_ptr = unsafe { builtin.mem.raw_ptr(RcBox<T>, self.raw_addr.*) };
    box_ptr.value
}
pub fn with_ref(*self, f: %c fn(*T) -> R) -> &self.pointee() R where R, c: Type.vars.Closure {
    let box_ptr = unsafe { builtin.mem.raw_ptr(RcBox<T>, self.raw_addr.*) };
    f(box_ptr.value)
}
```
1. Because Flurry `*T` is mutable, calling `as_ptr()` or `with_ref()` on two clones `r1` and `r2` (`strong_count == 2`) yields two aliased mutable `*T` pointers to the SAME `RcBox<T>.value`, whose static memory views (`r1.pointee()` vs `r2.pointee()`) are anchored on distinct locals `r1` and `r2`.
2. Overwriting `r2.as_ptr().* = Box.new(222)` or pushing into `r2.as_ptr()` drops/reallocates the inner heap buffer while `r1`'s derived pointers remain statically alive -> instant 100%-safe heap UAF!
3. Furthermore, `Rc.clone(*self)` (`rc.fl:65-79`) lacks `outcomes ... kill(self.pointee())`, so even a unique-owner `get_mut()` would survive `Rc.clone()` if added without `kill(self.pointee())`.

## Recommended Fix
Mirror the sound design already used by `library/std/mem/arc.fl` (from Issue `0175`):
1. Introduce a read-only `RcRef<T>` view (exposing only read-only operations: `get` for `Copy`, `clone_value` for `Clone`, `Eq`, `Debug`, `Display`, and `unsafe fn as_ptr`), and replace safe `Rc.as_ptr(*self) -> *T` / `Rc.with_ref(*self, fn(*T) -> R)` with safe `as_ref(*self) -> &self.pointee() RcRef<T>` / `with_view(*self, fn(RcRef<T>) -> R)` (or mark raw `*T` escape `unsafe`).
2. Add safe `Rc.get_mut(*self) -> &self.pointee() ?*T` gated on `box_ptr.strong.* == 1usize`, AND add `outcomes ... kill(self.pointee())` to `impl Clone for Rc` (matching `Arc.clone` at `arc.fl:152-160`).
3. Note: in `Rc`'s `Debug` impl (`rc.fl:178`), use `self.as_ref()` / `RcRef.write_debug` rather than exposing `*T`.
