# Issue 0240: Public Safe `builtin.mem.VariadicArrayBuffer` Allows 100%-Safe Arbitrary Pointer Forgery (`SIGSEGV`), `Vec` Double-Free / Heap UAF, and Silent `Drop` Leaks

- **Severity**: **Sev-0 (Critical Memory-Safety Soundness in `builtin`)**
- **Status**: Resolved on branch `swarm/fix-stdlib` (commit `f25f2f72`, merged to `dev@59fa191b`) — replaced arbitrary-index `VariadicArrayBuffer.write_slot` with sequential `push` and consuming `into_array(self) -> &self Array<T, N>` with `move`/`read` outcomes and partial-init `Drop` cleanup.
- **Affected Subsystem**:
  - `library/builtin/mem/array.fl:61-96` (`pub struct VariadicArrayBuffer` and its `pub fn` methods)
  - `library/builtin/mem/mod.fl:2` (`pub use array.{Array, ArrayIter, VariadicArrayBuffer};`)

## Authoritative `docs/` Citations

- `docs/safety/unsafe.md` & `docs/resource-management/ownership-and-linearity.md`: Safe (`pub fn`) APIs in `builtin` must never allow uninitialized memory reads, pointer forgery, bitwise duplication of affine (`!Copy`) values, double-free, or skipped destructors without an `unsafe` block.

## Root Cause Analysis

`builtin.mem.VariadicArrayBuffer<T, N>` is publicly exported (`library/builtin/mem/mod.fl:2`) as a scratch buffer for `VariadicCollector`, yet **all four of its methods are safe `pub fn`** (`library/builtin/mem/array.fl:70-96`):

```flurry
pub struct VariadicArrayBuffer where T, N: usize {
    initialized: usize,
    storage: MaybeUninit<Array<T, N>>,
}

impl VariadicArrayBuffer<T, N> where T, N: usize {
    pub fn uninit() -> VariadicArrayBuffer<T, N> { ... }

    pub fn write_slot(*self, idx: usize, elem: T) {
        assumes idx < N;
        let base = unsafe { self.storage.as_mut_ptr().cast_ptr(T) };
        unsafe { raw.write(raw.ptr_add(base, idx), elem) };
        self.initialized.* = idx + 1;
    }

    pub fn as_slice(*self) -> &self Slice<T> { ... }

    pub fn into_array(*self) -> Array<T, N> {
        assumes self.initialized.* == N;
        self.initialized.* = 0;
        unsafe { raw.read(self.storage.as_ptr()) }
    }
}
```

This API violates memory safety in **four** independent ways in 100% safe code:

1. **Out-of-order `write_slot` skips initialization while arming `initialized == N` -> arbitrary pointer forgery (`SIGSEGV`)**:
   `write_slot` only checks `assumes idx < N` and blindly sets `self.initialized.* = idx + 1`. Calling `buf.write_slot(1usize, valid_ptr)` on a `VariadicArrayBuffer<*u64, 2>` leaves slot `0` **completely uninitialized** while setting `initialized = 2 == N`. Subsequent `buf.into_array()` passes `assumes self.initialized.* == N` and returns `[forged_ptr, valid_ptr]`, where `forged_ptr` contains attacker-controlled stack bytes (e.g. `0x4141414141414141`) from a prior call frame — immediate `SIGSEGV` on safe dereference! (Similarly, dropping `buf` without `into_array()` runs `drop_in_place` on uninitialized slot `0`!)
2. **`into_array(*self)` takes `*self` instead of `self` by value -> universal 100%-safe bitwise cloner & `Vec<u64>` heap UAF / double-free**:
   After `write_slot(0, v1); write_slot(1, v2); let a1 = buf.into_array();`, `buf.initialized` is reset to `0`, **but `storage` still contains the moved-out raw bytes of `v1` at slot 0**. Calling `buf.write_slot(1usize, v3)` sets `initialized = 2 == N` without touching slot 0, and calling `let a2 = buf.into_array()` reads `v1` a **second time**. Both `a1[0]` and `a2[0]` now own the same `Vec<u64>` heap buffer -> live heap UAF corruption and double-free!
3. **Overwriting an already-initialized slot leaks `Drop` values**:
   Calling `write_slot(0usize, d1)` followed by `write_slot(0usize, d2)` calls `raw.write` over `d1` without dropping `d1`, silently skipping `d1`'s `Drop.drop`.
4. **`as_slice(*self)` exposes uninitialized slots `0..idx-1`** after `write_slot(idx, elem)` when `idx > 0`.

## Minimal Self-Contained Repros

### Repro 1: 100%-Safe Arbitrary Pointer Forgery -> `SIGSEGV` (`w75_1c_vab_ptr_segv.fl`)

```flurry
fn spray_stack() -> u64 {
    var spray: Array<u64, 32> = [
        0x4141414141414141u64, 0x4141414141414141u64, 0x4141414141414141u64, 0x4141414141414141u64,
        0x4141414141414141u64, 0x4141414141414141u64, 0x4141414141414141u64, 0x4141414141414141u64,
        0x4141414141414141u64, 0x4141414141414141u64, 0x4141414141414141u64, 0x4141414141414141u64,
        0x4141414141414141u64, 0x4141414141414141u64, 0x4141414141414141u64, 0x4141414141414141u64,
        0x4141414141414141u64, 0x4141414141414141u64, 0x4141414141414141u64, 0x4141414141414141u64,
        0x4141414141414141u64, 0x4141414141414141u64, 0x4141414141414141u64, 0x4141414141414141u64,
        0x4141414141414141u64, 0x4141414141414141u64, 0x4141414141414141u64, 0x4141414141414141u64,
        0x4141414141414141u64, 0x4141414141414141u64, 0x4141414141414141u64, 0x4141414141414141u64
    ];
    spray[0usize].*
}

fn forge_and_deref() -> u64 {
    var dummy: u64 = 1u64;
    var buf = builtin.mem.VariadicArrayBuffer<*u64, 2>.uninit();
    buf.write_slot(1usize, dummy.ref);
    let arr = buf.into_array();
    let p = arr[0usize].*;
    p.*
}

fn main() -> i32 {
    let _ = spray_stack();
    forge_and_deref().as(i32)
}
```

### Repro 2: 100%-Safe `Vec<u64>` Bitwise Duplication -> Live Heap UAF (`w75_1b_vab_exploits.fl`)

```flurry
use std.collections.Vec;

fn main() -> i32 {
    var v1 = Vec<u64>.new();
    v1.push(0x1111u64);
    var v2 = Vec<u64>.new();
    var v3 = Vec<u64>.new();
    var buf = builtin.mem.VariadicArrayBuffer<Vec<u64>, 2>.uninit();
    buf.write_slot(0usize, v1);
    buf.write_slot(1usize, v2);
    var a1 = buf.into_array();
    buf.write_slot(1usize, v3);
    var a2 = buf.into_array();
    var i: u64 = 0u64;
    while i < 64u64 {
        a1[0usize].push(0x9999u64 + i);
        i = i + 1u64;
    }
    var poison = Vec<u64>.new();
    poison.push(0x41414141u64);
    poison.push(0x42424242u64);
    poison.push(0x43434343u64);
    poison.push(0x44444444u64);
    let read_val = a2[0usize].get(0usize).unwrap_or(0u64);
    builtin.mem.forget(a2);
    if read_val != 0x1111u64 { 7i32 } else { 3i32 }
}
```

### Repro 3: 100%-Safe `Drop` Overwrite Leak (`w75_1d_vab_uninit_drop_and_leak.fl`)

Calling `buf.write_slot(0usize, DropCount { acc: sum.ref, id: 10i64 })` then `buf.write_slot(0usize, DropCount { acc: sum.ref, id: 20i64 })` leaves `sum == 20` instead of `30`.

## Expected vs Actual Output

Commands executed with `tmp/formals/deep-audit/luna-s1-wave18 --sysroot tmp/formals/deep-audit/library-s1-wave18 --cache-dir tmp/formals/deep-audit/cache-s1-wave18`:

- **`w75_1c_vab_ptr_segv.fl`**: `CHECK=0`, **`O0=139 (SIGSEGV)`**, **`O2=139 (SIGSEGV)`**.
- **`w75_1b_vab_exploits.fl`**: `CHECK=0`, **`O0=7`**, **`O2=7`** (live heap UAF on duplicated `Vec<u64>`).
- **`w75_1d_vab_uninit_drop_and_leak.fl`**: `CHECK=0`, **`O0=7`**, **`O2=7`** (`DropCount(10)` silently leaked).

## Z3 Formal Verification

`tmp/formals/deep-audit/round-84a05d05/w75_wave15/verify_w75_soundness.py` (`check_0240_variadic_array_buffer`) formally proves both reachability of `initialized == N && !slot_live[0]` (`idx = 1`) and double-read re-arming of moved-out slot `0` (`idx2 = 1`).

## Recommended Fix

1. Do not expose raw `write_slot`/`into_array(*self)` as safe public APIs on `VariadicArrayBuffer`:
   - Enforce sequential push semantics (`pub fn push(*self, elem: T)` with `assumes self.initialized.* < N` writing strictly at `self.initialized.*` and incrementing by 1), OR require `assumes idx == self.initialized.*` in `write_slot` (or mark `write_slot` / `into_array` `unsafe` / package-private).
   - Change `into_array(self) -> Array<T, N>` to consume `self` by value (and `forget(self)` after `raw.read`) so `storage` can never be read twice.
