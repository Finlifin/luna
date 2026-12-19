# Issue 0330: Safe `BoundedStackPool<128usize>.new(1)` + `.use(pool)` Triggers Unguarded Heap Stack-Buffer Overflow (`SIGSEGV`) & `GuardedStackPool` Silently Drops Guard Pages on Custom Allocators

- **Severity**: Sev-0 (100% safe heap stack-buffer overflow smashing `SlabHeader` / adjacent heap slots -> `SIGSEGV` at both `-O0` and `-O2`; plus silent removal of `PROT_NONE` guard pages in `GuardedStackPool` on custom allocators / non-x86_64-Linux)
- **Status**: Resolved (upgraded `StackPool` to `pub unsafe trait StackPool` with `&self` reachability on `acquire_stack`, gated unguarded `BoundedStackPool.{new, new_default_slab}` behind `unsafe fn` per DR-0018 Option 1a, and made `GuardedStackPool.{new, acquire_stack}` fail explicitly with `StackPoolErr.GuardPageSetupFailed` whenever hardware guard pages cannot be established per DR-0018 Option 1b)
- **Affected Subsystem**:
  - `library/std/runtime/stack_pool.fl:299-315,408-473` (`BoundedStackPool<slot_bytes>.new` is a 100%-safe constructor allocating contiguous heap slabs with **zero** guard pages, preceded directly by `SlabHeader`)
  - `library/std/runtime/stack_pool.fl:620-719` (`GuardedStackPool.acquire_stack` silently drops `mmap` + `mprotect(PROT_NONE)` guard pages whenever `!is_default_allocator(alloc)` or target is not Linux x86-64, falling back to unguarded `alloc.allocate(layout)` while still reporting `pool.guard_bytes() == 4096`)
  - `compiler/fcu_elab/src/exprs.rs:9690-9760` (`.use(pool)` elaboration accepts `BoundedStackPool<slot_bytes>` for arbitrary recursive / unbounded computations without enforcing `bounded_stack_bytes(comp) <= slot_bytes`)

## Authoritative Specification

- `docs/algebraic-effect-and-delimited-continuation/effect-abi.md:180`:
  > 栈槽耗尽或溢出必须走后端已经声明的失败路径，不能覆盖相邻槽。
- `docs/program-verification/safety.md`:
  - 100% safe Flurry code MUST NOT cause silent heap corruption, smash adjacent allocator metadata (`SlabHeader`), or crash via unguarded stack-buffer overflow.

## Minimal Self-Contained Repro

### Repro A — 100% safe `BoundedStackPool<128usize>` heap stack overflow -> `SIGSEGV` at both `-O0` and `-O2` (`w97_13a_safe_bounded_stack_pool_heap_smash_sigsegv.fl`)

```flurry
use std.runtime.{BoundedStackPool, StackPool}

effect yield_one(x: i32, catch k: Continuation) -> i32;

fn deep_work(n: i32) -> #yield_one i32 {
    var frame_buf: Array<u64, 32> = [
        1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16,
        17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31, 32,
    ];
    if n <= 0 {
        let _ = yield_one(frame_buf[0].*.as(i32))#;
        return frame_buf[31].*.as(i32);
    }
    return deep_work(n - 1) + frame_buf[0].*.as(i32);
}

fn main() -> i32 {
    let pool = BoundedStackPool<128usize>.new(1usize)! {
        _ => return 1,
    };
    let r: i32 = (deep_work(50)# {
        yield_one(x, _k) => resume x,
    }).use(pool);
    return r;
}
```

### Repro B — `GuardedStackPool` silent guard-page removal (`library/std/runtime/stack_pool.fl:621-719`)

In `GuardedStackPool.acquire_stack`, when a user passes any custom allocator (e.g. `ArenaAllocator` / `BumpAllocator`) or builds for any non-Linux-x86_64 target:
- `GuardedStackPool.new(...)` still initializes `self.guard_bytes = 4096`.
- `acquire_stack` takes the `else` branch (`stack_pool.fl:691-719`), sets `align_unit = 16usize`, calls `alloc.allocate(layout)` directly with **0 bytes of guard page** and **no `mprotect(PROT_NONE)`**, and returns an unguarded heap chunk as if it were a guarded stack!

## Expected vs Actual Output

- **Expected**:
  1. `(deep_work(50)# { ... }).use(BoundedStackPool<128usize>)` MUST either be rejected at compile time (because `deep_work` is recursive / its machine stack bound exceeds `128` bytes) OR install a hardware guard / declared failure path before overflowing adjacent heap memory.
  2. `GuardedStackPool` MUST NEVER silently disable hardware guard pages when given a custom allocator or unsupported platform — it must either fail with `StackPoolErr.GuardPageSetupFailed`, restrict safe construction to OS-mappable targets, or mark unguarded fallback `unsafe`.
- **Actual** (verified on `tmp/formals/deep-audit/luna-current` -> `luna-s1-perf2`, `--sysroot library`):
  - `w97_13a_safe_bounded_stack_pool_heap_smash_sigsegv.fl`:
    - `luna check`: **`exit 0`** (0 diagnostics!)
    - `luna build --opt-level 0`: **`exit 0`**, run: **`exit 139` (`SIGSEGV`)** — 50 recursive frames (~16 KiB) smash straight downward past the 128-byte heap slot, overwriting `SlabHeader` and adjacent heap memory!
    - `luna build --opt-level 2`: **`exit 0`**, run: **`exit 139` (`SIGSEGV`)**!

## Root Cause Analysis

1. `BoundedStackPool<slot_bytes>` (`library/std/runtime/stack_pool.fl:340-389`) packs `slots` contiguous stacks of `slot_bytes` (down to `128usize`) into a single heap slab with `SlabHeader` directly below slot 0 and **zero** `PROT_NONE` guard pages.
2. Although `stack_pool.fl:18-20` advertises compile-time `meta.runtime.bounded_stack_bytes` verification (`require_bounded_stack_bytes`), `.use(pool)` in `compiler/fcu_elab/src/exprs.rs:9690-9760` **never invokes or enforces any stack-bound proof** when attaching a `BoundedStackPool<slot_bytes>` to a capturing computation! Even worse, `stack_pool_vtable_acquire` (`stack_pool.fl:114-121`) uses `ctx.slot_capacity_bytes()` (`128usize`) whenever `req_bytes == 0usize`, handing out a 128-byte unguarded slab slot to an unbounded recursive computation.
3. In `GuardedStackPool.acquire_stack` (`stack_pool.fl:645-719`), the `else` branch for custom allocators / non-Linux-x86_64 silently drops guard pages instead of returning `StackPoolErr.GuardPageSetupFailed` or disallowing unguarded safe construction.
4. Note: see also `tmp/flurry-design-review/DR-0018-stack-pool-safe-trait-and-bounded-stack-enforcement.md` for the deeper language-design contract (including `unsafe trait StackPool`, `&self` reachability on `StackSlot`, and why IIR-only stack estimates cannot sound-bound LLVM machine register spills without either backend-proven bounds or hardware guard pages).

## Formal Z3 Verification

Proven in `tmp/formals/deep-audit/round-84a05d05/w97_wave37/verify_w97_soundness.py` (`T3a`/`T3b`/`T3c`):
- `T3a` (`SAT`): `slot_bytes=128, guard_bytes=0, static_bound_checked=False, actual_stack_used=16384` violates the `effect-abi.md:180` overflow safety invariant.
- `T3b` (`SAT`): `GuardedStackPool` with `is_default_alloc=False` yields `actual_hw_guard=0 < 4096` while reporting `reported_guard=4096`.
- `T3c` (`UNSAT`): requiring `(guard_bytes >= 4096) \/ (static_bound_checked /\ actual_stack_used <= slot_bytes)` makes silent slab overwrite unsatisfiable.

## Recommended Fix

1. Enforce static stack-bound verification in `.use(pool)` for `BoundedStackPool<slot_bytes>` (rejecting recursive / dynamically dispatched / unknown-bound / over-budget computations unless a conservative machine-level bound `<= slot_bytes` is proven, or gating unguarded `BoundedStackPool` behind `unsafe` / guard pages).
2. In `GuardedStackPool.acquire_stack` (`library/std/runtime/stack_pool.fl:691-719`), NEVER silently fall back to an unguarded heap allocation when `mprotect(PROT_NONE)` cannot be established — return `StackPoolErr.GuardPageSetupFailed` (or require page-aligned `mmap` / explicit `unsafe` opt-out for unguarded custom allocators).
