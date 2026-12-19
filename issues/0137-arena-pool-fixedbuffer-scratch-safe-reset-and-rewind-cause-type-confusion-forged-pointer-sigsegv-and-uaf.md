# Issue 0137: `ArenaAllocator`, `PoolAllocator`, `FixedBufferAllocator`, and `ScratchAllocator` Expose Safe `reset`/`reset_retain`/`rewind`, Enabling 100%-Safe Type Confusion, Forged-Pointer `SIGSEGV`, and Heap UAF

- **Severity**: **Sev-0 (Critical Memory-Safety Soundness Bug — 100%-Safe Arbitrary Pointer Forgery & Type Confusion)**
- **Status**: Resolved on branch `swarm/fix-stdlib` (commit `dbfb9fb3`, merged to `dev@59fa191b`, DR-0012) — gated bulk `reset`/`reset_retain`/`rewind` on `ArenaAllocator`, `FixedBufferAllocator`, `PoolAllocator`, and `ScratchAllocator` behind `pub unsafe fn` and marked `Allocator` `pub unsafe trait`.
- **Affected Subsystem**:
  - `library/std/mem/arena.fl`:
    - `FixedBufferAllocator.rewind` (L107), `FixedBufferAllocator.reset` (L114)
    - `ArenaAllocator.rewind` (L455), `ArenaAllocator.reset_retain` (L502), `ArenaAllocator.reset` (L574)
  - `library/std/mem/pool.fl`:
    - `PoolAllocator.reset_retain` (L127), `PoolAllocator.reset` (L168)
  - `library/std/mem/scratch.fl`:
    - `ScratchAllocator.rewind` (L61), `ScratchAllocator.reset` (L67)
  - `library/std/mem/cursor.fl`:
    - `CursorAllocator.reset` (L20)

## Authoritative `docs/` Citations
- `docs/resource-management/memory-views.md` & `docs/resource-management/memory-effects.md`: Safe Flurry code MUST NOT deallocate, reuse, or alias memory backing live owned containers (`Box`, `Vec`, `String`, `HashMap`, etc.) or live pointers/views. Any bulk reclamation operation that invalidates previously handed-out allocations without statically proving all dependent allocations are dead MUST either be `pub unsafe fn` or be statically coupled to container validity via `kill(...)` + dependency edges (`E7302`).
- `docs/style/performance-patterns.md:142`: Runtime-dependent allocator identity (`quote .allocator: lift *A`) is explicitly designed to guarantee memory safety across custom allocators like `ArenaAllocator`.

## Summary
`ArenaAllocator.{reset, reset_retain, rewind}`, `PoolAllocator.{reset, reset_retain}`, `FixedBufferAllocator.{reset, rewind}`, `ScratchAllocator.{reset, rewind}`, and `CursorAllocator.reset` are all exposed as **safe `pub fn`** methods with **no `outcomes kill(...)`** (and containers like `Box<T, .A = ArenaAllocator, .allocator = arena.ref>` are not invalidated by calling them).

As a result, 100% safe Flurry code (zero `unsafe`) can:
1. **Forge an arbitrary raw pointer and trigger `SIGSEGV` via full Type Confusion (`t_arena_forged_ptr_crash.fl`)**:
   - Allocate `b1: Box<Box<i32>, .A = ArenaAllocator, .allocator = arena.ref>` (containing an inner `Box<i32>`).
   - Call safe **`arena.reset_retain()`** (resetting the arena bump cursor to `0` while `b1` remains live!).
   - Allocate `b2: Box<u64, .A = ArenaAllocator, .allocator = arena.ref>.new(0x4141414141414141u64)` at the **EXACT SAME ADDRESS** as `b1`, overwriting `b1`'s inner `Box<i32>` pointer with `0x4141414141414141`!
   - Dereference `b1.as_ptr().as_ptr().*` -> **arbitrary-address read/write primitive (`SIGSEGV`, exit `-11` at both `-O0` and `-O2`)**!
2. **In-place aliasing & corruption via `ArenaAllocator.reset_retain()` (`O0/O2=88`), `ArenaAllocator.rewind(mark)` (`O0/O2=77`), and `PoolAllocator.reset_retain()` (`O0/O2=88`)**:
   - Live `b1` holding `10` is silently overwritten in-place by newly allocated `b2` (`88` / `77`).
3. **Chunk-level Heap Use-After-Free via `ArenaAllocator.reset()` / `PoolAllocator.reset()`**:
   - `arena.reset()` deallocates every arena chunk back to `.backing` while `b1` remains live and dereferenceable (`b1.as_ptr().*`) and runs `Box.drop` on freed memory at scope exit!

## Minimal Self-Contained Repros

### Repro 1: 100%-Safe Type Confusion & Forged-Pointer `SIGSEGV` (`t_arena_forged_ptr_crash.fl`)
```flurry
use std.prelude.*;
use std.mem.ArenaAllocator;

fn main() -> i32 {
    var arena = ArenaAllocator.with_initial_capacity(4096usize);
    let b1! = Box<Box<i32>, .A = ArenaAllocator, .allocator = arena.ref>.new(Box<i32>.new(10)) else { return 1; };
    arena.reset_retain();
    let b2! = Box<u64, .A = ArenaAllocator, .allocator = arena.ref>.new(0x4141414141414141u64) else { return 2; };
    let _ = b2.as_ptr().*;
    -- `b1` now points to forged address 0x4141414141414141 -> SIGSEGV!
    b1.as_ptr().as_ptr().*
}
```

### Repro 2: Safe `ArenaAllocator.reset_retain()` Aliasing (`t_arena_type_confusion.fl`)
```flurry
use std.prelude.*;
use std.mem.ArenaAllocator;

fn main() -> i32 {
    var arena = ArenaAllocator.with_initial_capacity(4096usize);
    let b1! = Box<i32, .A = ArenaAllocator, .allocator = arena.ref>.new(10) else { return 1; };
    arena.reset_retain();
    let b2! = Box<i32, .A = ArenaAllocator, .allocator = arena.ref>.new(88) else { return 2; };
    let got = b1.as_ptr().*;
    let _ = b2.as_ptr().*;
    got
}
```

### Repro 3: Safe `ArenaAllocator.rewind(mark)` Aliasing (`t_arena_rewind_type_confusion.fl`)
```flurry
use std.prelude.*;
use std.mem.ArenaAllocator;

fn main() -> i32 {
    var arena = ArenaAllocator.with_initial_capacity(4096usize);
    let m = arena.mark();
    let b1! = Box<i32, .A = ArenaAllocator, .allocator = arena.ref>.new(10) else { return 1; };
    arena.rewind(m);
    let b2! = Box<i32, .A = ArenaAllocator, .allocator = arena.ref>.new(77) else { return 2; };
    let got = b1.as_ptr().*;
    let _ = b2.as_ptr().*;
    got
}
```

### Repro 4: Safe `PoolAllocator.reset_retain()` Aliasing (`t_pool_reset_type_confusion.fl`)
```flurry
use std.prelude.*;
use std.mem.PoolAllocator;

fn main() -> i32 {
    var pool = PoolAllocator<i32>.new();
    let b1! = Box<i32, .A = PoolAllocator<i32>, .allocator = pool.ref>.new(10) else { return 1; };
    pool.reset_retain();
    let b2! = Box<i32, .A = PoolAllocator<i32>, .allocator = pool.ref>.new(88) else { return 2; };
    let got = b1.as_ptr().*;
    let _ = b2.as_ptr().*;
    got
}
```

## Exact Expected vs Actual Output
Commands run against `tmp/formals/deep-audit/luna-current` (`luna-s1-w6`, `sound/fixes@f43fa7a2`) with `--sysroot tmp/formals/deep-audit/library-s1-w6 --cache-dir tmp/formals/deep-audit/cache-s1-w6`:

| Repro | Expected | Actual `check` | Actual `-O0` run | Actual `-O2` run |
|---|---|---|---|---|
| `t_arena_forged_ptr_crash.fl` | `E2262` (`unsafe fn`) or `E7302` invalidating `b1` | **exit 0** | **exit -11 (`SIGSEGV`)** | **exit -11 (`SIGSEGV`)** |
| `t_arena_type_confusion.fl` | Compile error | **exit 0** | **exit 88** (overwrote `b1`; expected `10`) | **exit 88** |
| `t_arena_rewind_type_confusion.fl` | Compile error | **exit 0** | **exit 77** (overwrote `b1`; expected `10`) | **exit 77** |
| `t_pool_reset_type_confusion.fl` | Compile error | **exit 0** | **exit 88** (overwrote `b1`; expected `10`) | **exit 88** |
| `t_arena_reset_uaf.fl` | Compile error | **exit 0** | **exit 10** (dereferenced freed chunk!) | **exit 10** |

## Formal Verification (Z3)
Modeled in `tmp/formals/deep-audit/round-84a05d05/w29/verify_w29_soundness.py`:
- `0137 Safe Arena.reset_retain() aliases Box<Box<i32>> and Box<u64> (type confusion)`: **SAT**.

## Root Cause & Recommended Fix
Two clean, complementary fix paths (Option A is immediate and strictly sound; Option B is the full Flurry view-based safe reset if desired):
- **Option A (Immediate & Unconditionally Sound)**: Mark all bulk-reclamation methods that invalidate outstanding allocations — `ArenaAllocator.{reset, reset_retain, rewind}`, `FixedBufferAllocator.{reset, rewind}`, `PoolAllocator.{reset, reset_retain}`, `ScratchAllocator.{reset, rewind}`, and `CursorAllocator.reset` — as **`pub unsafe fn`** with clear `# Safety` preconditions ("caller must ensure no live allocations or pointers obtained from this allocator — or after `saved` for `rewind` — will be dereferenced or dropped after reset/rewind").
- **Option B (Safe View-Tracked Bulk Reset)**: If `reset`/`reset_retain` is intended to remain safe for bump-allocated containers, then (1) EVERY container parameterized by `quote .allocator: lift *A` MUST carry a memory-view dependency on `A.as(Allocator).alloc_state_view(allocator)` (including inside `Drop`!), AND (2) `reset`/`reset_retain` MUST declare `outcomes modify(self) and kill(Self.as(Allocator).alloc_state_view(self))` AND (3) `fcu_verify` MUST reject calling `reset`/`reset_retain` while any live container with `.allocator = arena.ref` is still in scope (since even `Box.drop` at scope exit would run on freed/reused memory!). Note that `rewind(mark)` STILL cannot be made sound by whole-allocator `kill` alone without per-mark epochs, so `rewind` MUST remain `unsafe fn` (or use a scoped closure API `arena.with_scope(|sub| ...)`).
