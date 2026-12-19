# Issue 0174: Safe bulk `reset` / `reset_retain` / `rewind` methods on `std.mem` allocators enable 100%-safe arbitrary pointer forgery, type confusion, and heap UAF (`SIGSEGV`)

- **Severity**: **Sev-0** (100%-safe arbitrary pointer forgery, live typed-allocation aliasing / type confusion, heap use-after-free, double-free, and deterministic `SIGSEGV` at both `-O0` and `-O2`)
- **Status**: Resolved on branch `swarm/fix-stdlib` (commit `dbfb9fb3`, merged to `dev@59fa191b`, DR-0012) — gated bulk `reset`/`reset_retain`/`rewind` across `std.mem` bump/pool/scratch/cursor allocators behind `pub unsafe fn`.
- **Affected Subsystem**:
  - `library/std/mem/arena.fl:107-117` (`FixedBufferAllocator.rewind(*self, saved)`, `FixedBufferAllocator.reset(*self)`)
  - `library/std/mem/arena.fl:455-599` (`ArenaAllocator.rewind(*self, saved)`, `ArenaAllocator.reset_retain(*self)`, `ArenaAllocator.reset(*self)`)
  - `library/std/mem/pool.fl:127-196` (`PoolAllocator.reset_retain(*self)`, `PoolAllocator.reset(*self)`)
  - `library/std/mem/scratch.fl:61-69` (`ScratchAllocator.rewind(*self, saved)`, `ScratchAllocator.reset(*self)`)
  - `library/std/mem/cursor.fl:20-22` (`CursorAllocator.reset(*self)`)

## Authoritative `docs/` & Design Citations

- `docs/memory/index.md` / `docs/safety/index.md`: Safe Flurry code (without `unsafe` blocks) MUST uphold memory safety and type safety; arbitrary pointer forgery, aliasing live typed heap allocations of distinct types at the same address, and heap use-after-free are strictly forbidden in safe code.
- `library/std/mem/allocator.fl`: `Allocator.deallocate(*self, block)` and `Allocator.reallocate(*self, block, new_layout)` are explicitly `unsafe fn` because reclaiming or invalidating backing memory while callers may still hold live pointers/containers referencing that memory is a memory-safety precondition that `*self` alone cannot statically guarantee.
- `AGENTS.md` §5 (Allocator Design Paradigm): Runtime-dependent containers (`Box<T, .A = ArenaAllocator, .allocator = arena.ref>`, `Vec`, etc.) bind the allocator by runtime identity (`quote .allocator: lift *A`) so `Drop` and methods route to the right allocator, without holding an exclusive borrow that prevents calling `*self` methods on `arena`.

## Summary & Root Cause Analysis

All five arena/bump/pool allocators in `library/std/mem/` expose bulk deallocation / cursor-rewind methods as **safe** `pub fn` taking `*self`:

| Allocator | Safe (`pub fn`) bulk-invalidation methods | Effect on live allocations |
|---|---|---|
| `ArenaAllocator` (`arena.fl:455, 502, 574`) | `rewind(*self, saved)`, `reset_retain(*self)`, `reset(*self)` | `reset`/`rewind` deallocate slabs back to backing allocator (immediate UAF + double-free on `Box`/`Vec` drop); `reset_retain`/`rewind` reset bump cursor to `data_start` so subsequent allocations alias live typed boxes at the exact same address! |
| `PoolAllocator<T>` (`pool.fl:127, 168`) | `reset_retain(*self)`, `reset(*self)` | `reset` frees slabs; `reset_retain` resets slot cursor / freelist so subsequent `Box<T>` allocations alias live `Box<T>` values at the exact same address! |
| `FixedBufferAllocator` (`arena.fl:107, 114`) | `rewind(*self, saved)`, `reset(*self)` | Resets bump `offset` to `0` / `saved.offset` while live allocations remain accessible! |
| `ScratchAllocator` (`scratch.fl:61, 67`) | `rewind(*self, saved)`, `reset(*self)` | Resets bump `cursor` to `base` / `saved.cursor` while live allocations remain accessible! |
| `CursorAllocator` (`cursor.fl:20`) | `reset(*self)` | Resets `pos` to `base` while live allocations remain accessible! |

Because `ArenaAllocator.new()` and `PoolAllocator<T>.new()` are also completely safe constructors, a 14-line **zero-`unsafe`** Flurry program can:
1. Allocate a `Box<*i32, .A = ArenaAllocator, .allocator = arena.ref>` pointing to a valid `i32`.
2. Call `arena.reset_retain()` (safe!).
3. Allocate a `Box<u64, .A = ArenaAllocator, .allocator = arena.ref>` initialized to `0x4141414141414141u64`, which lands at the **exact same memory address** as `b_ptr`.
4. Read `b_ptr.get().*`, dereferencing the forged arbitrary address `0x4141414141414141` -> immediate `SIGSEGV` (or arbitrary read/write of any address in the process)!

Furthermore, `ArenaAllocator.reset()` / `PoolAllocator.reset()` frees the underlying slabs back to `DefaultAllocator`, causing immediate heap UAF when the still-live `Box` is read and invalid memory access / corruption when it is dropped.

## Formal Z3 Counterexample (`tmp/formals/deep-audit/round-84a05d05/w47/verify_w47_soundness.py`)

Modeled bump-allocator cursor state `c0 -> alloc1(addr1=c0, ty1=*i32, live1=True) -> safe reset(c1=c0) -> alloc2(addr2=c1, ty2=u64, live2=True)`. Z3 yields **SAT** violating disjointness of live typed allocations (`addr1 == addr2 == 0x1000`, `ty1 != ty2`, `live1 && live2`).

## Minimal Self-Contained Repros (100% Safe Flurry — ZERO `unsafe`)

### Repro A: 14-line 100%-safe arbitrary pointer forgery -> `SIGSEGV` (`tmp/formals/deep-audit/round-84a05d05/w47/w47_3b_segv.fl`)

```flurry
use std.mem.{ArenaAllocator, Box};

pub fn main() -> i32 {
    var arena = ArenaAllocator.new();
    let x: i32 = 42;
    let b_ptr = Box<*i32, .A = ArenaAllocator, .allocator = arena.ref>.try_new(x.ref) match {
        v! => v,
        error _ => return 1,
    };
    arena.reset_retain();
    let b_u64 = Box<u64, .A = ArenaAllocator, .allocator = arena.ref>.try_new(0x4141414141414141u64) match {
        v! => v,
        error _ => return 2,
    };
    b_ptr.get().*
}
```

### Repro B: Multi-allocator live aliasing witness (`tmp/formals/deep-audit/round-84a05d05/w47/w47_3g_arena_and_pool_reset.fl`)

```flurry
use std.mem.{ArenaAllocator, PoolAllocator, Box};

fn test_arena_reset_retain() -> i32 {
    var a = ArenaAllocator.new();
    let x: i32 = 1;
    let bp = Box<*i32, .A = ArenaAllocator, .allocator = a.ref>.try_new(x.ref) match { v! => v, error _ => return 0 };
    a.reset_retain();
    let bu = Box<u64, .A = ArenaAllocator, .allocator = a.ref>.try_new(0x4141414141414141u64) match { v! => v, error _ => return 0 };
    if bp.address() == bu.address() { 1 } else { 0 }
}

fn test_arena_rewind() -> i32 {
    var a = ArenaAllocator.new();
    let mark = a.mark();
    let x: i32 = 1;
    let bp = Box<*i32, .A = ArenaAllocator, .allocator = a.ref>.try_new(x.ref) match { v! => v, error _ => return 0 };
    a.rewind(mark);
    let bu = Box<u64, .A = ArenaAllocator, .allocator = a.ref>.try_new(0x4141414141414141u64) match { v! => v, error _ => return 0 };
    if bp.address() == bu.address() { 2 } else { 0 }
}

fn test_pool_reset_retain() -> i32 {
    var a = PoolAllocator<u64>.new();
    let b1 = Box<u64, .A = PoolAllocator<u64>, .allocator = a.ref>.try_new(111u64) match { v! => v, error _ => return 0 };
    a.reset_retain();
    let b2 = Box<u64, .A = PoolAllocator<u64>, .allocator = a.ref>.try_new(222u64) match { v! => v, error _ => return 0 };
    if b1.address() == b2.address() and b1.get() == 222u64 { 4 } else { 0 }
}

pub fn main() -> i32 {
    test_arena_reset_retain() + test_arena_rewind() + test_pool_reset_retain()
}
```

## Exact Expected vs Actual Output

Command (`luna-s1-wave15` @ `3cfbb86c`, `--sysroot library-s1-wave15`):
```bash
tmp/formals/deep-audit/luna-s1-wave15 build tmp/formals/deep-audit/round-84a05d05/w47/w47_3b_segv.fl \
  --sysroot tmp/formals/deep-audit/library-s1-wave15 --opt-level 0 -o /tmp/w47_3b_segv_o0
timeout 3 /tmp/w47_3b_segv_o0
```

- **Expected**: Safe code MUST be rejected by the compiler (calling bulk `reset` / `reset_retain` / `rewind` requires `unsafe` because it invalidates all outstanding allocations from the allocator, just like `Allocator.deallocate`).
- **Actual**:
  - Repro A (`w47_3b_segv.fl`): `luna check` exits **0** (0 diagnostics); both `-O0` and `-O2` binaries crash with **`EXIT=139` (`Segmentation fault`)** dereferencing `0x4141414141414141`!
  - Repro B (`w47_3g_arena_and_pool_reset.fl`): `luna check` exits **0**; both `-O0` and `-O2` exit **`7`** (`1 + 2 + 4`, confirming `ArenaAllocator.reset_retain`, `ArenaAllocator.rewind`, and `PoolAllocator.reset_retain` all create live aliased typed `Box`es at identical addresses).

## Recommended Fix

Mark all bulk-invalidation `*self` methods that reclaim/rewind memory potentially referenced by live allocations as **`pub unsafe fn`** (matching `Allocator.deallocate` and documenting the exact safety invariant: *no live allocations or pointers issued by this allocator—or after `saved` for `rewind`—may remain accessible or be dropped afterwards*):
1. `ArenaAllocator`: `pub unsafe fn reset(*self)`, `pub unsafe fn reset_retain(*self)`, `pub unsafe fn rewind(*self, saved: ArenaMark)`.
2. `FixedBufferAllocator`: `pub unsafe fn reset(*self)`, `pub unsafe fn rewind(*self, saved: FixedBufferMark)`.
3. `PoolAllocator<T>`: `pub unsafe fn reset(*self)`, `pub unsafe fn reset_retain(*self)`.
4. `ScratchAllocator`: `pub unsafe fn reset(*self)`, `pub unsafe fn rewind(*self, saved: ScratchMark)`.
5. `CursorAllocator`: `pub unsafe fn reset(*self)`.

Also audit any internal callers inside `library/` and tests to ensure they uphold the safety invariant (dropping all allocations from the allocator before resetting) and wrap the reset call in an explicit `unsafe { ... }` block.
