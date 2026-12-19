# Issue 0191: `Box.leak(self)` and `Box.into_raw(self)` Return Bare `*T` Without `&alloc` Reachability, Enabling 100%-Safe Stack & Heap UAF with Local Allocators

- **Severity**: Sev-0 (Critical Memory-Safety Unsoundness in `std.mem.Box`: 100%-safe functions using a local `ArenaAllocator` / `FixedBufferAllocator` / `ScratchAllocator` return dangling `*T` pointers that dereference freed heap/stack memory)
- **Status**: Resolved on branch `swarm/fix-verify` (`codec::ReachabilityEdge::from_guarantee` decodes `SignatureGuarantee::ReachEnv(u32)` to `ReachSourceKind::EnvParam`, completing end-to-end `&alloc *T` enforcement on `Box.leak` and `Box.into_raw` alongside `fcu`/`fcu_elab` (`f67129ce`) and `library/std/mem/boxed.fl` (`dbfb9fb3`)).
- **Affected Subsystem**:
  - `library/std/mem/boxed.fl:82-86` (`pub fn into_raw(self) -> *T`)
  - `library/std/mem/boxed.fl:100-102` (`pub fn leak(self) -> *T`)

## Authoritative Specification Citations
- `docs/resource-management/reachability.md`:
  - Any safe function returning a pointer `*T` whose backing storage lives inside an allocator `alloc` MUST declare reachability tying the returned pointer to `alloc` (`&alloc *T`), so that global static allocators (`DefaultAllocator.default`) produce global-lifetime pointers while local allocators (`ArenaAllocator`, `ScratchAllocator`, `FixedBufferAllocator`, `PoolAllocator`) cannot leak dangling pointers past `alloc`'s lifetime (`E7306`).

## Minimal Self-Contained Repro (`w55_1b_box_leak_arena_uaf.fl`)
```flurry
use std.prelude.*;
use std.mem.Box;
use std.mem.ArenaAllocator;
use std.mem.AllocErr;

-- Vector 1: 100%-SAFE Heap Use-After-Free via `Box.leak()` with a local `ArenaAllocator`!
^attrs.compilation.inline_never
fn dangle_arena_box_leak() -> !AllocErr *i32 {
    var arena = ArenaAllocator.new();
    let b = Box<i32, .A = ArenaAllocator, .allocator = arena.ref>.new(12345)!;
    b.leak()
}

-- Vector 2: 100%-SAFE Heap Use-After-Free via `Box.into_raw()` with a local `ArenaAllocator`!
^attrs.compilation.inline_never
fn dangle_arena_box_into_raw() -> !AllocErr *i32 {
    var arena = ArenaAllocator.new();
    let b = Box<i32, .A = ArenaAllocator, .allocator = arena.ref>.new(54321)!;
    b.into_raw()
}

fn run_uaf() -> !AllocErr i32 {
    let p1 = dangle_arena_box_leak()!;
    let p2 = dangle_arena_box_into_raw()!;
    -- Reclaim freed arena chunks with fresh arenas & overwrite memory!
    var poison1 = ArenaAllocator.new();
    var poison2 = ArenaAllocator.new();
    let _b1 = Box<i32, .A = ArenaAllocator, .allocator = poison1.ref>.new(9999)!;
    let _b2 = Box<i32, .A = ArenaAllocator, .allocator = poison2.ref>.new(8888)!;
    -- Dereference FREED arena memory in 100%-safe code!
    let v1 = p1.*;
    let v2 = p2.*;
    var hits: i32 = 0;
    if v1 != 12345 { hits = hits + 1; }
    if v2 != 54321 { hits = hits + 2; }
    if hits > 0 { return hits; }
    77
}

fn main() -> i32 {
    run_uaf() match {
        error _ => 99,
        v! => v,
    }
}
```

## Expected vs Actual Output
- **Expected**: `luna check` MUST reject BOTH `dangle_arena_box_leak` and `dangle_arena_box_into_raw` with `E7306` (local address `arena` escapes function scope), while still permitting `Box<i32>.new(42).leak()` with the global `DefaultAllocator.default`!
- **Actual (`luna-s1-wave17` @ `caae69a5`)**:
  - `luna check`: exit **`0`** (zero errors!)
  - `luna build --opt-level 0` & `--opt-level 2`: exit **`0`**
  - Native execution: **`O0 = 3 | O2 = 3`** (`1 + 2`: BOTH `p1.*` and `p2.*` read poisoned freed arena memory!).

## Formal Verification (Z3)
`tmp/formals/deep-audit/round-84a05d05/w55/verify_w55_soundness.py`:
- `[0191] Z3 SAT (Box.leak / into_raw escapes local ArenaAllocator -> UAF): [sig_has_alloc_reach = False, alloc_is_local = True]`

## Root Cause Analysis
In `library/std/mem/boxed.fl:82-102`:
```flurry
pub fn into_raw(self) -> *T { ... }
pub fn leak(self) -> *T { self.into_raw() }
```
Because `Box<T, .A = A, .allocator = alloc>` is allocator-parametric (including non-global, stack/arena-backed allocators whose memory is bulk-freed when `alloc` is dropped!), returning bare `*T` without `&alloc` reachability discards the lifetime tie to `alloc`. The returned `*T` has zero provenance in `fcu_verify`, so it freely escapes `alloc`'s scope and dereferences freed arena/stack memory in 100%-safe code.

## Recommended Fix
1. Annotate `Box.into_raw` and `Box.leak` in `library/std/mem/boxed.fl` with `&alloc` (or `&A.as(Allocator).alloc_state_view(alloc)`) reachability:
   ```flurry
   pub fn into_raw(self) -> &alloc *T { ... }
   pub fn leak(self) -> &alloc *T { self.into_raw() }
   ```
   - When `alloc` is `DefaultAllocator.default` (a static global), `&alloc` resolves to static/global provenance so `Box<T>.new(x).leak()` can still escape any function freely.
   - When `alloc` is a local `ArenaAllocator` / `FixedBufferAllocator` / `ScratchAllocator`, `&alloc` ties the leaked `*T` to `alloc`'s stack frame and rejects escaping `alloc`'s scope (`E7306`) as well as dereferencing after `alloc` drops (`E7302`)!
2. Verify that `fcu_verify/src/memory_effects.rs` properly resolves `&alloc` when `alloc` is a `quote` runtime-dependent `EnvParam` (if `&alloc` on an `EnvParam` isn't yet lowered to a `ReachSourceKind::EnvParam` edge in `fcu_verify`, wire that edge in `fcu_verify` at the same time!).
