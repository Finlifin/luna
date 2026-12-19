# Issue 0074: `std.mem` Allocators (`ArenaAllocator`, `FixedBufferAllocator`, `PoolAllocator`) Permit 100% Safe Type Confusion, Arbitrary Pointer Forgery (`0x1234`), and Heap UAF via `reset`/`reset_retain`/`rewind`, `RawBlock.from_raw_parts`, and Safe `trait Allocator`

- **Severity**: Critical (Sev-0 Arbitrary Pointer Forgery & Heap UAF)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: Open (verified on `dev@84a05d05`)
- **Affected Subsystem**:
  - `library/std/mem/arena.fl` (`FixedBufferAllocator.from_raw_block` `L65`, `rewind` `L107`, `reset` `L114`; `ArenaAllocator.reset_retain` `L502`, `reset` `L574`, `rewind`)
  - `library/std/mem/pool.fl` (`PoolAllocator.reset_retain` `L127`, `reset` `L168`)
  - `library/std/mem/allocator.fl` (`RawBlock.from_raw_parts` `L42`, `trait Allocator` `L77`)
- **Authoritative Spec Citations**:
  - `docs/program-verification/safety.md` (safe code must prevent dangling pointers, arbitrary address forgery, and type confusion without `unsafe`)
  - `docs/resource-management/memory-views.md` & `docs/resource-management/memory-effects.md` (bulk deallocation/reuse must invalidate live views or require `unsafe` when caller-checked)

---

## Summary

Four interacting safe-API soundness holes in `library/std/mem` allow **100% safe Flurry code** (zero `unsafe` blocks) to forge arbitrary memory addresses (e.g. `0x1234`), trigger `usize` ↔ `*T` type confusion, and perform heap use-after-free — crashing with `SIGSEGV (rc=139)` at both `--opt-level 0` and `--opt-level 2`:

1. **Defect A — Safe `ArenaAllocator.{reset, reset_retain, rewind}`, `FixedBufferAllocator.{reset, rewind}`, and `PoolAllocator.{reset, reset_retain}`**:
   - While dropping an `ArenaAllocator` while a `Box<T, .A = ArenaAllocator, .allocator = arena.ref>` is still live IS caught by `fcu_verify` with `E7302`, calling `arena.reset()` / `arena.reset_retain()` / `arena.rewind()` (or `pool.reset()` / `pool.reset_retain()`, `fba.reset()` / `fba.rewind()`) is a **safe `pub fn`** with **no `outcomes kill(...)`** invalidating live allocations!
   - `arena.reset()` immediately frees all backing slabs back to the parent allocator while live `Box`/`Vec` handles still point into them (safe heap UAF).
   - `arena.reset_retain()` and `pool.reset_retain()` reset the bump cursor to the start of the retained slab while existing `Box<usize>` handles remain live, so a subsequent `Box<*i32>` is allocated at the **exact same address**, allowing `b_int.as_ptr().* = 0x1234usize; b_ptr.get().*` → **100% safe arbitrary pointer forgery + `SIGSEGV`**!
2. **Defect B — Safe `RawBlock.from_raw_parts(0x1234usize, lay)` + Safe `FixedBufferAllocator.from_raw_block(rb)`**:
   - `RawBlock.from_raw_parts` (`allocator.fl:42`) is a safe `pub pure fn`, and `FixedBufferAllocator.from_raw_block` (`arena.fl:65`) is a safe `pub fn` that trusts `block.address()` and `block.layout()` as valid writable backing memory!
   - Constructing a `Box<i32>` from `FixedBufferAllocator.from_raw_block(RawBlock.from_raw_parts(0x1234usize, lay))` immediately writes `42i32` to literal address `0x1234` in 4 lines of safe code (`SIGSEGV`).
3. **Defect C — Safe `trait Allocator` (`allocator.fl:77`)**:
   - `Box`, `Vec`, `String`, `Rc`, `Arc`, etc. rely inside `unsafe { ... }` blocks on the safety invariant that `Allocator.allocate` returns a unique, valid, suitably aligned `RawBlock` of at least `layout.byte_size()` writable bytes.
   - However, `trait Allocator` is a safe `trait` whose `allocate` / `allocate_zeroed` methods are safe `fn`s, and `RawBlock.from_raw_parts` is safe! Any safe user struct can implement `Allocator` returning `RawBlock.from_raw_parts(0x1234usize, layout)` (implementing `unsafe fn deallocate`/`reallocate` does not require an `unsafe` block), causing safe `Box.new(42i32)` to write to `0x1234` (`SIGSEGV`).

---

## Minimal Self-Contained Repros

### Repro 1: `ArenaAllocator.reset_retain()` Safe `usize` ↔ `*i32` Type Confusion & Pointer Forgery
File: `tmp/formals/deep-audit/round-84a05d05/w5_probes/arena_reset_safe_type_confusion_ptr_forgery.fl`
```flurry
use std.mem.{ArenaAllocator, Box};

pub fn main() -> i32 {
    var arena = ArenaAllocator.new();
    let b_int = Box<usize, .A = ArenaAllocator, .allocator = arena.ref>.new(0x1234usize)! {
        _ => return 1i32,
    };
    arena.reset_retain();
    var x: i32 = 42i32;
    let b_ptr = Box<*i32, .A = ArenaAllocator, .allocator = arena.ref>.new(x.ref)! {
        _ => return 2i32,
    };
    b_int.as_ptr().* = 0x1234usize;
    b_ptr.get().*
}
```

### Repro 2: `PoolAllocator<usize>.reset_retain()` Safe Type Confusion & Pointer Forgery
File: `tmp/formals/deep-audit/round-84a05d05/w5_probes/pool_reset_safe_ptr_forgery2.fl`
```flurry
use std.mem.{PoolAllocator, Box};

pub fn main() -> i32 {
    var pool = PoolAllocator<usize>.new();
    let b_int = Box<usize, .A = PoolAllocator<usize>, .allocator = pool.ref>.new(0usize)! {
        _ => return 1i32,
    };
    pool.reset_retain();
    var x: i32 = 42i32;
    let b_ptr = Box<*i32, .A = PoolAllocator<usize>, .allocator = pool.ref>.new(x.ref)! {
        _ => return 2i32,
    };
    b_int.as_ptr().* = 0x1234usize;
    b_ptr.get().*
}
```

### Repro 3: `FixedBufferAllocator.from_raw_block(RawBlock.from_raw_parts(0x1234usize, lay))`
File: `tmp/formals/deep-audit/round-84a05d05/w5_probes/fba_forged_raw_block_sigsegv.fl`
```flurry
use std.mem.{FixedBufferAllocator, RawBlock, Layout, Box};

pub fn main() -> i32 {
    let lay? = Layout.new(64u64, 8u64) else { return 1i32; };
    let rb = RawBlock.from_raw_parts(0x1234usize, lay);
    var fba = FixedBufferAllocator.from_raw_block(rb);
    let b = Box<i32, .A = FixedBufferAllocator, .allocator = fba.ref>.new(42i32)! {
        _ => return 2i32,
    };
    b.get()
}
```

### Repro 4: Safe Custom `impl Allocator` Writing to `0x1234`
File: `tmp/formals/deep-audit/round-84a05d05/w5_probes/evil_safe_allocator_sigsegv.fl`
```flurry
use std.mem.{Allocator, AllocErr, RawBlock, Layout, Box};

struct EvilAlloc {}

impl Allocator for EvilAlloc {
    fn allocate(*self, layout: Layout) -> !AllocErr RawBlock {
        RawBlock.from_raw_parts(0x1234usize, layout)
    }
    fn allocate_zeroed(*self, layout: Layout) -> !AllocErr RawBlock {
        RawBlock.from_raw_parts(0x1234usize, layout)
    }
    unsafe fn deallocate(*self, block: RawBlock) {}
    unsafe fn reallocate(*self, block: RawBlock, new_layout: Layout) -> !AllocErr RawBlock {
        RawBlock.from_raw_parts(0x1234usize, new_layout)
    }
}

pub fn main() -> i32 {
    var evil = EvilAlloc {};
    let b = Box<i32, .A = EvilAlloc, .allocator = evil.ref>.new(42i32)! {
        _ => return 1i32,
    };
    b.get()
}
```

### Formal Z3 Counterexample
Script: `tmp/formals/deep-audit/round-84a05d05/verify_w5_soundness.py`
```text
[Issue 0074: Allocator reset_retain type confusion counterexample] sat [addr_box_ptr = 0,
 addr_box_int = 0,
 reset_invalidates_live_boxes = False,
 box_ptr_alive = True,
 box_int_alive = True]
```

---

## Expected vs Actual Output

Commands run with `tmp/formals/deep-audit/luna-current` (`dev@84a05d05`) and clean sysroot `tmp/formals/deep-audit/round-84a05d05/library`:

- **Expected**:
  - Repros 1–2: either rejected with `E7302` (`outcomes kill(self)` invalidates live allocations tied to `arena.ref` / `pool.ref`) or `reset` / `reset_retain` / `rewind` gated behind `unsafe`.
  - Repro 3: `FixedBufferAllocator.from_raw_block` (and `RawBlock.from_raw_parts` if `RawBlock` carries a validity invariant) must be `unsafe`; safe buffer creation must take a live `Slice<u8>` with `&buf` reachability.
  - Repro 4: `RawBlock` creation from arbitrary `usize` must be `unsafe` (and `Allocator` contract requires `unsafe` boundary for custom allocators).
- **Actual**:
  - Repro 1 (`arena_reset_safe_type_confusion_ptr_forgery.fl`): `luna check` exits **`0`**; `run O0`: **`SIGSEGV` (`rc=139`)**; `run O2`: **`SIGSEGV` (`rc=139`)**.
  - Repro 2 (`pool_reset_safe_ptr_forgery2.fl`): `luna check` exits **`0`**; `run O0`: **`SIGSEGV` (`rc=139`)**; `run O2`: **`SIGSEGV` (`rc=139`)**.
  - Repro 3 (`fba_forged_raw_block_sigsegv.fl`): `luna check` exits **`0`**; `run O0`: **`SIGSEGV` (`rc=139`)**; `run O2`: **`SIGSEGV` (`rc=139`)**.
  - Repro 4 (`evil_safe_allocator_sigsegv.fl`): `luna check` exits **`0`**; `run O0`: **`SIGSEGV` (`rc=139`)**; `run O2`: **`SIGSEGV` (`rc=139`)**.

---

## Root Cause & Recommended Fix

1. **Bulk allocator reset / rewind (`arena.fl`, `pool.fl`)**:
   - Annotate `ArenaAllocator.{reset, reset_retain, rewind}`, `FixedBufferAllocator.{reset, rewind}`, and `PoolAllocator.{reset, reset_retain}` with `outcomes kill(...)` invalidating all views/allocations tied to the allocator (and verify `fcu_verify` emits `E7302` on subsequent use of any `Box`/`Vec`/`String` bound to `arena.ref`!), **and/or** mark `reset` / `reset_retain` / `rewind` as `pub unsafe fn` (especially `rewind` where partial-generation invalidation cannot be statically distinguished from pre-mark allocations without finer region proofs).
2. **`RawBlock.from_raw_parts` & `FixedBufferAllocator.from_raw_block` (`allocator.fl`, `arena.fl`)**:
   - Mark `RawBlock.from_raw_parts` as `pub unsafe pure fn` (or keep `RawBlock` opaque to safe forgery) and mark `FixedBufferAllocator.from_raw_block` as `pub unsafe fn`.
   - Provide a safe `FixedBufferAllocator.from_slice(buf: Slice<u8>) -> &buf Self` (paired with Issue 0073's `AsCell` fix so `FixedBufferAllocator` cannot outlive `buf`!).
3. **`Allocator` trait safety invariant**:
   - Once `RawBlock.from_raw_parts` is `unsafe`, safe code can no longer fabricate an arbitrary-address `RawBlock` (only `RawBlock.dangling(zero_size_layout)` or blocks returned by an existing trusted `Allocator`). Note: `RawBlock.dangling(layout)` (`allocator.fl:31`) must ALSO enforce `layout.byte_size() == 0` — currently `RawBlock.dangling(Layout.new(64, 8))` returns a **non-empty** `RawBlock` at address `8` in safe code! Fix `RawBlock.dangling` to require `layout.byte_size() == 0` (or be `unsafe`) as well!
