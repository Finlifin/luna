# Issue 0190: Moving/Dropping a Local Allocator Referenced by a Live Value's Runtime-Dependent `quote` Environment Passes `luna check`, Causing 100%-Safe Heap UAF and Use-After-Drop in `Drop.drop`

- **Severity**: Sev-0 (Critical Memory-Safety Unsoundness in Flurry's core runtime-dependent allocator paradigm: 100%-safe heap UAF on `ArenaAllocator`-backed `Box`/`Vec` AND 100%-safe use-after-move/use-after-free inside `Drop.drop` calling `Allocator.deallocate` on an already-moved-and-dropped allocator!)
- **Status**: Resolved on branch `swarm/fix-verify` (`affine_cleanup` pins locals referenced by a bound value's `TypeRef.env` `HAS_LOCAL` atoms via `env_borrows` until the value is moved/overwritten/dropped, rejecting moving or overwriting the allocator with `E7403`).
- **Affected Subsystem**:
  - `compiler/fcu_verify/src/affine_cleanup.rs:2198-2202, 2379-2382` (releases `temp_borrows` for `env_arguments` immediately after constructor call instead of pinning locals referenced by the bound value's `TypeRef.env`)
  - `compiler/fcu_verify/src/memory_effects.rs:1969-2044` (`check_dropck_for_local` checks `state.nodes[env_node]` liveness, which is only killed at `KillReason::ScopeExit` and NEVER when the allocator local is moved by value!)

## Authoritative Specification Citations
- `docs/resource-management/drop-elaboration.md:7, 44-47`:
  > 清理可以输出、释放分配或读取其他对象。因此，程序需要知道清理的确切次序，**也要让清理使用的环境活到清理完成。**
  > Drop 所需的实现和环境证据在责任建立时固定，并随移动传递。销毁现场不会重新按名称搜索另一个 allocator 或操作环境。
- `docs/resource-management/moves-and-initialization.md:25-27`:
  > 移动要求源持有满足类型契约的值。成功交付后，目标取得值、实际依赖及可转移责任，而源的相应位置变成已移出。... 程序不能继续把它作为仍持有该值的位置使用。

## Minimal Self-Contained Repro (`w55_1g_uaf_in_box_drop_env_heap.fl`)
```flurry
use std.prelude.*;
use std.mem.{Allocator, AllocErr, Box, Layout, RawBlock, ArenaAllocator};

static DEALLOC_SAW_FREED_STATE: i32 = 0;

struct HeapTrackedAlloc {
    magic: Box<i32>,
}

impl Allocator for HeapTrackedAlloc {
    fn allocate(*self, layout: Layout) -> !AllocErr RawBlock {
        std.mem.DefaultAllocator.default.allocate(layout)
    }

    fn allocate_zeroed(*self, layout: Layout) -> !AllocErr RawBlock {
        std.mem.DefaultAllocator.default.allocate_zeroed(layout)
    }

    unsafe fn deallocate(*self, block: RawBlock) {
        -- Reads `self.magic.get()` from MOVED-FROM `HeapTrackedAlloc` whose `magic: Box<i32>` was ALREADY FREED!
        if self.magic.get() != 123456 {
            DEALLOC_SAW_FREED_STATE = DEALLOC_SAW_FREED_STATE + 1;
        }
        std.mem.DefaultAllocator.default.deallocate(block);
    }

    unsafe fn reallocate(*self, block: RawBlock, new_layout: Layout) -> !AllocErr RawBlock {
        std.mem.DefaultAllocator.default.reallocate(block, new_layout)
    }
}

fn consume_alloc(a: HeapTrackedAlloc) { let _ = a; }
fn consume_arena(a: ArenaAllocator) { let _ = a; }

-- Vector 1: Move & drop `a` BEFORE `_b` drops!
-- `consume_alloc(a)` frees `a.magic`; poison allocations reclaim that heap slot;
-- then at scope exit `_b.drop()` invokes `HeapTrackedAlloc.deallocate(a.ref, ...)`
-- on the MOVED-FROM stack slot `a` -> dereferences FREED `a.magic`!
fn test_dealloc_on_moved_dropped_allocator() -> !AllocErr i32 {
    DEALLOC_SAW_FREED_STATE = 0;
    do {
        var a = HeapTrackedAlloc { magic: Box<i32>.new(123456) };
        let _b = Box<i32, .A = HeapTrackedAlloc, .allocator = a.ref>.new(42)!;
        consume_alloc(a);
        let _p1 = Box<i32>.new(999999);
        let _p2 = Box<i32>.new(888888);
        let _p3 = Box<i32>.new(777777);
        let _p4 = Box<i32>.new(666666);
    };
    DEALLOC_SAW_FREED_STATE
}

-- Vector 2: ArenaAllocator dropped while `Box` & `p = b.ref.as_ptr()` are still live -> Heap UAF!
fn test_arena_drop_heap_uaf() -> !AllocErr i32 {
    var arena = ArenaAllocator.new();
    let b = Box<i32, .A = ArenaAllocator, .allocator = arena.ref>.new(12345)!;
    let p: *i32 = b.ref.as_ptr();
    consume_arena(arena);
    var poison = ArenaAllocator.new();
    let _p = Box<i32, .A = ArenaAllocator, .allocator = poison.ref>.new(99999)!;
    let v = p.*;
    if v != 12345 { 1 } else { 0 }
}

fn run_all() -> !AllocErr i32 {
    let r1 = test_dealloc_on_moved_dropped_allocator()!;
    let r2 = test_arena_drop_heap_uaf()!;
    var hits: i32 = 0;
    if r1 > 0 { hits = hits + 1; }
    if r2 > 0 { hits = hits + 2; }
    if hits > 0 { return hits; }
    42
}

fn main() -> i32 {
    run_all() match {
        error _ => 99,
        v! => v,
    }
}
```

## Expected vs Actual Output
- **Expected**: `luna check` MUST reject BOTH `consume_alloc(a)` and `consume_arena(arena)` with `E7403` (cannot move local `a` / `arena` while actively borrowed by live runtime-dependent value `_b` / `b`) and/or `E7302` (in `check_dropck_for_local` when `_b`/`b` drops using moved/dead env local `a`/`arena`, and when `p.*` dereferences freed arena storage).
- **Actual (`luna-s1-wave17` @ `caae69a5`)**:
  - `luna check`: exit **`0`** (zero errors!)
  - `luna build --opt-level 0` & `--opt-level 2`: exit **`0`**
  - Native execution: **`O0 = 3 | O2 = 3`** (`1 + 2`: Vector 1 observed `DEALLOC_SAW_FREED_STATE == 1` inside `_b.drop()` dereferencing freed `a.magic`, AND Vector 2 observed `p.* != 12345` reading poisoned freed arena memory!).

## Formal Verification (Z3)
`tmp/formals/deep-audit/round-84a05d05/w55/verify_w55_soundness.py`:
- `[0190] Z3 SAT (UAF in Box.drop on moved-from allocator env): [b_has_env_ref_to_a = True, affine_keeps_env_borrow = False, a_scope_exited = False, a_moved_and_dropped = True]`

## Root Cause Analysis
Two complementary gaps in `fcu_verify`:
1. **`compiler/fcu_verify/src/affine_cleanup.rs:2198-2202, 2379-2382`**:
   During `Box<T, .allocator = a.ref>.new(42)`, `a.ref` is passed as an `env_argument` and recorded in `temp_borrows`, which is **immediately released** at `L2379-2382` as soon as `.new()` returns! When `let _b = ...` binds a local whose `TypeRef.env` contains `RuntimeAtom::Local(a)` (with `RuntimeEnvFlags::HAS_LOCAL`), `affine_cleanup.rs` does NOT hold a borrow on `a` for the lifetime of `_b` (nor check at `_b`'s scheduled drop sites that `a` is still `InitState::Live`!).
2. **`compiler/fcu_verify/src/memory_effects.rs:1969-2044`**:
   `check_dropck_for_local` DOES inspect `meta.ty.env` (`has_local_env`) and calls `self.check_dep_valid(state, dep, site_expr)` on `a`'s `ResourceNode` — **HOWEVER**, `memory_effects.rs` only marks a local's `ResourceNode` as dead via `state.kill_node(nid, exit_expr, KillReason::ScopeExit)` at lexical scope exit (`L2038`), **NEVER** when a non-`Copy` local is moved out by value (`consume_alloc(a)` / `consume_arena(arena)` / `let a2 = a;`)! Furthermore, `p = b.ref.as_ptr()` does not inherit `b`'s `TypeRef.env` dependency on `arena`, so even if `arena` were killed on move, `p.*` would also need `b`'s env deps propagated!

## Recommended Fix
1. In `compiler/fcu_verify/src/affine_cleanup.rs`:
   - When a local `b` is bound with a `TypeRef.env` referencing local `RuntimeAtom`s (`HAS_LOCAL`), register a borrow on each referenced env local `a` that remains active until `b` is moved or dropped (rejecting `consume(a)` / `a = new_a` with `E7403`), AND at every scheduled drop of `b` verify every env local `a` is still `InitState::Live` (`E7401`/`E7402`)!
2. In `compiler/fcu_verify/src/memory_effects.rs`:
   - Whenever a non-`Copy` local `a` is moved out by value (passing `Local(a)` to a call / `let` / return / struct constructor), mark `a`'s `ResourceNode` dead (or bump its generation / `kill_node` with `ExplicitKill`) so BOTH `check_dropck_for_local` AND any view `p` derived from `a` or from containers parameterized by `a.ref` are invalidated (`E7302`)!
   - Propagate `b`'s `TypeRef.env` local deps (`collect_runtime_env_deps`) into views derived from `b` (such as `b.ref.as_ptr()`, `v.ref.as_slice()`) so pointers into arena-backed containers cannot outlive the arena!
