# Issue 0210: `std.mem.Rc` Exposes Safe Mutable `as_ptr` & `with_ref`, Enabling 100%-Safe Heap Use-After-Free and Live Heap Corruption

- **Severity**: Sev-0 (100%-safe heap use-after-free & silent corruption of unrelated live heap allocations in single-threaded code)
- **Status**: Resolved on branch `swarm/fix-stdlib` (commit `fc32081f`, merged to `dev@59fa191b`) — gated `Rc.as_ptr` and `Rc.with_ref` behind `pub unsafe fn` and added safe `Rc.as_ref`/`with_view`/`clone_inner`.
- **Affected Subsystem**:
  - `library/std/mem/rc.fl:122-130` (`pub fn as_ptr(*self) -> &self.pointee() *T`, `pub fn with_ref(*self, f: %c fn(*T) -> R)`)

## Authoritative Contract

- `docs/program-verification/safety.md` & `docs/resource-management/memory-views.md`: Safe code must never cause heap use-after-free or corrupt unrelated live allocations.
- `library/std/mem/arc.fl:13-20, 261-284` already documents and enforces this exact invariant for `Arc`:
  > `Because Flurry *T permits mutation, ArcRef<T> intentionally withholds direct *T access in safe code ... pub unsafe fn as_ptr(*self) -> &self.pointee() *T`

## Minimal Self-Contained Repro

File: `tmp/formals/deep-audit/round-84a05d05/w65_wave5/w65_1b2_rc_corrupt_live_box.fl`

```flurry
use std.mem.{Box, Rc};

pub fn main() -> i32 {
    -- 100%-safe heap UAF + silent corruption of an unrelated live `Box<i32>` via `Rc.as_ptr()`!
    let r1 = Rc<Box<i32>>.new(Box<i32>.new(1111));
    let r2 = r1.clone();
    let dangling: *i32 = r1.as_ptr().as_ptr();
    -- Overwrite through `r2`: drops & frees the original `Box<i32>` while `dangling` is live!
    r2.as_ptr().* = Box<i32>.new(2222);
    -- Allocate an unrelated live `Box<i32>` (reuses the freed heap chunk)
    let victim = Box<i32>.new(7777);
    -- Write through `dangling` -> silently corrupts `victim` from 7777 to 42!
    dangling.* = 42;
    victim.get()
}
```

## Exact Expected vs Actual Output

Commands:
```bash
LUNA=tmp/formals/deep-audit/luna-s1-wave18
SYS=tmp/formals/deep-audit/library-s1-wave18
$LUNA check tmp/formals/deep-audit/round-84a05d05/w65_wave5/w65_1b2_rc_corrupt_live_box.fl --sysroot $SYS
$LUNA build tmp/formals/deep-audit/round-84a05d05/w65_wave5/w65_1b2_rc_corrupt_live_box.fl --sysroot $SYS --opt-level 0 -o /tmp/w65_1b2_o0 && /tmp/w65_1b2_o0; echo "O0=$?"
$LUNA build tmp/formals/deep-audit/round-84a05d05/w65_wave5/w65_1b2_rc_corrupt_live_box.fl --sysroot $SYS --opt-level 2 -o /tmp/w65_1b2_o2 && /tmp/w65_1b2_o2; echo "O2=$?"
```

- **Expected**: Compile-time rejection (safe code cannot obtain a mutable `*T` to a shared `Rc<T>` without unique ownership).
- **Actual**:
  - `CHECK=0`
  - **`O0=42`**, **`O2=42`** — `victim` was initialized to `7777` and never written to, yet `victim.get()` returns **`42`** because `dangling.* = 42` wrote into `victim`'s reused heap chunk via 100%-safe heap UAF!

## Root Cause Analysis

`library/std/mem/rc.fl:122-130` exposes safe mutable `as_ptr(*self) -> &self.pointee() *T` and `with_ref(*self, f: %c fn(*T) -> R)`. Because `r1` and `r2 = r1.clone()` are distinct local bindings sharing the same `RcBox<T>` heap address, mutating `r2.as_ptr().*` drops/reallocates/overwrites the inner `Box<i32>` (or `Vec<T>`, `String`, `enum`) without invalidating pointers borrowed from `r1.as_ptr()`.

## Z3 Formal Proof

Verified in `tmp/formals/deep-audit/round-84a05d05/w65_wave5/verify_w65_soundness.py`: safe aliased mutation via `r2` yields `SAT` UAF; restricting safe mutation to `get_mut` (`strong_count == 1`) with read-only `RcRef<T>` makes aliased UAF `UNSAT`.

## Recommended Fix

Mirror `library/std/mem/arc.fl` for `library/std/mem/rc.fl`:
1. Introduce read-only `RcRef<T>` (with `get`, `clone_value`, `Eq`, `Debug`, `Display`, and `unsafe fn as_ptr`), `Rc.as_ref(*self) -> &self.pointee() RcRef<T>`, and `Rc.with_view`.
2. Provide safe `Rc.get_mut(*self) -> &self.pointee() ?*T` (returning `null` when `strong_count != 1`), with `Rc.clone` declaring `kill(self.pointee())` (just like `arc.fl:158`).
3. Mark `Rc.as_ptr` and `Rc.with_ref` as `unsafe fn`.
