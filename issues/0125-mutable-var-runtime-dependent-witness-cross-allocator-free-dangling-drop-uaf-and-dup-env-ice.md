# Issue 0125: Mutable `var` Witness in Runtime-Dependent Types Enables Safe Cross-Allocator Deallocation & Dangling-Allocator UAF on `Drop`, and Duplicate Immutable Witness Crashes `fcu_iir`

- **Severity**: Sev-0 (100% Safe Cross-Allocator Free / Heap Corruption + Safe Dangling-Allocator UAF at `Drop` + Compiler ICE on Valid `requires Id<x> == Id<y>`)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: Open (reproduced on `sound/fixes@24530a89` / `luna-s1-w34`)
- **Affected Subsystem**:
  - `compiler/fcu_elab/src/exprs.rs` (`RuntimeAtomKind::Local { owner, slot }` accepts mutable `var` locals without immutability / freeze enforcement)
  - `compiler/fcu_verify/src/memory_effects.rs` (`exit_top_scope_with_dropck` does not reject reassignment of locals referenced as live runtime-dependent type witnesses AND does not validate runtime-env pointer liveness when executing hidden `Drop` env delivery!)
  - `compiler/fcu_iir/src/lower.rs:691-698` (`build_env_delivery_plan` vs `RuntimeEnvShape::physical_env_param_count` arity mismatch when the same immutable `let` witness is passed for two `quote` parameters)

## Authoritative `docs/` Citation

- [`docs/compilation/runtime-dependent-types.md`](../docs/compilation/runtime-dependent-types.md#L25-L31):
  > 两个对象具有相同类型、相同当前内容或相似取得路径，都不足以证明它们是同一个依赖。**依赖一经固定，不能为了匹配另一个接口而任意改绑。**
  > 知道依赖身份，与在某个使用点能够取得它，是两项要求。跨调用、返回或捕获边界时，必须保留合法交付方式。**依赖参数不自动延长被依赖对象的有效期。**
- [`docs/type/runtime-dependent-type.md`](../docs/type/runtime-dependent-type.md#L27-L29):
  > **依赖对象必须在需要它的操作处可取得，并满足相应资源有效性要求。** 捕获依赖不会自动延长对象或底层分配的生命。
  > 同一声明中两个依赖参数是否相等，按其 identity 契约判断；两个对象内容相同不够。**对象移动、赋值和失效由资源契约约束**，类型比较不能擅自用地址或当前内容代替。

## Minimal Self-Contained Repros

### Repro 1 — Safe Cross-Allocator Deallocation (`ALLOC_ID == 1`, `DEALLOC_ID == 2`) (`id_alloc_swap4.fl`)

```flurry
use std.mem.{Allocator, AllocErr, Layout, RawBlock, SystemAllocator, Box};
use std.sync.atomics.{AtomicU64, AtomicOrdering, static_atomic_u64};

static ALLOC_ID: AtomicU64 = static_atomic_u64(0u64);
static DEALLOC_ID: AtomicU64 = static_atomic_u64(0u64);

struct TagAlloc { id: u64, inner: SystemAllocator }
impl Allocator for TagAlloc {
    fn allocate(*self, layout: Layout) -> !AllocErr RawBlock {
        ALLOC_ID.store(self.id.*, AtomicOrdering.relaxed);
        self.inner.as(Allocator).allocate(layout)
    }
    fn allocate_zeroed(*self, layout: Layout) -> !AllocErr RawBlock {
        ALLOC_ID.store(self.id.*, AtomicOrdering.relaxed);
        self.inner.as(Allocator).allocate_zeroed(layout)
    }
    unsafe fn deallocate(*self, block: RawBlock) {
        DEALLOC_ID.store(self.id.*, AtomicOrdering.relaxed);
        self.inner.as(Allocator).deallocate(block);
    }
    unsafe fn reallocate(*self, block: RawBlock, new_layout: Layout) -> !AllocErr RawBlock {
        self.inner.as(Allocator).reallocate(block, new_layout)
    }
}

pub fn main() -> i32 {
    var a1 = TagAlloc { id: 1u64, inner: SystemAllocator {} };
    var a2 = TagAlloc { id: 2u64, inner: SystemAllocator {} };
    var p: *TagAlloc = a1.ref;
    if true {
        -- Allocated by a1 (ALLOC_ID = 1)!
        let b1 = Box<i32, .A = TagAlloc, .allocator = p>.new(42) match {
            ok! => ok,
            error _ => builtin.control.runtime_abort(),
        };
        -- Reassign mutable witness `p` to `a2` BEFORE `b1` drops!
        p = a2.ref;
        let _ = b1;
        -- `b1` drops here -> calls `a2.deallocate(block_from_a1)`!!
    }
    ALLOC_ID.load(AtomicOrdering.relaxed).as(i32) * 10
        + DEALLOC_ID.load(AtomicOrdering.relaxed).as(i32)
}
```

### Repro 2 — Safe Dangling-Allocator UAF Inside `Box.drop` (`FREED_ON_DROPPED_ALLOC == 99`) (`id_pool_corrupt.fl`)

```flurry
use std.mem.{Allocator, AllocErr, Layout, RawBlock, SystemAllocator, Box};
use std.sync.atomics.{AtomicU64, AtomicOrdering, static_atomic_u64};

static FREED_ON_DROPPED_ALLOC: AtomicU64 = static_atomic_u64(0u64);

struct SentinelAlloc { alive: u64, inner: SystemAllocator }
impl Drop for SentinelAlloc {
    fn drop(*self) { self.alive.* = 0xDEADu64; }
}
impl Allocator for SentinelAlloc {
    fn allocate(*self, layout: Layout) -> !AllocErr RawBlock { self.inner.as(Allocator).allocate(layout) }
    fn allocate_zeroed(*self, layout: Layout) -> !AllocErr RawBlock { self.inner.as(Allocator).allocate_zeroed(layout) }
    unsafe fn deallocate(*self, block: RawBlock) {
        if self.alive.* == 0xDEADu64 {
            FREED_ON_DROPPED_ALLOC.store(99u64, AtomicOrdering.relaxed);
        }
        self.inner.as(Allocator).deallocate(block);
    }
    unsafe fn reallocate(*self, block: RawBlock, new_layout: Layout) -> !AllocErr RawBlock {
        self.inner.as(Allocator).reallocate(block, new_layout)
    }
}

pub fn main() -> i32 {
    var a1 = SentinelAlloc { alive: 1u64, inner: SystemAllocator {} };
    var p: *SentinelAlloc = a1.ref;
    if true {
        let b1 = Box<i32, .A = SentinelAlloc, .allocator = p>.new(42) match {
            ok! => ok,
            error _ => builtin.control.runtime_abort(),
        };
        if true {
            var inner = SentinelAlloc { alive: 2u64, inner: SystemAllocator {} };
            p = inner.ref;
            -- `inner` DROPS HERE (sets inner.alive = 0xDEAD)!
        }
        let _ = b1;
        -- `b1` drops here using `p` -> calls `deallocate()` ON DROPPED `inner`!!
    }
    FREED_ON_DROPPED_ALLOC.load(AtomicOrdering.relaxed).as(i32)
}
```

### Repro 3 — Cross-Arena Type Confusion (`var x = b1; x = b2;`) (`id_alloc_swap3.fl`)

```flurry
use std.mem.{ArenaAllocator, Box};

pub fn main() -> i32 {
    var arena1 = ArenaAllocator.new();
    var arena2 = ArenaAllocator.new();
    var p: *ArenaAllocator = arena1.ref;
    let b1 = Box<i32, .A = ArenaAllocator, .allocator = p>.new(11) match { ok! => ok, error _ => builtin.control.runtime_abort() };
    p = arena2.ref;
    let b2 = Box<i32, .A = ArenaAllocator, .allocator = p>.new(22) match { ok! => ok, error _ => builtin.control.runtime_abort() };
    var x = b1;
    x = b2;
    x.as_ptr().*
}
```

### Repro 4 — Valid Immutable `let k` Passed for Two `quote` Params Crashes `fcu_iir` (`id_same_let_ice.fl`)

```flurry
use std.mem.Id;

struct Tag where quote v: lift i32 { n: i32 }

fn require_same(a: Tag<x>, b: Tag<y>) -> i32
where
    quote x: lift i32,
    quote y: lift i32,
    requires Id<x> == Id<y>,
{
    a.n + b.n
}

pub fn main() -> i32 {
    let k: i32 = 1;
    let t1: Tag<k> = Tag<k> { n: 10 };
    let t2: Tag<k> = Tag<k> { n: 32 };
    require_same(t1, t2)
}
```

## Expected vs Actual Output

Commands executed with `tmp/formals/deep-audit/luna-current` (`sound/fixes@24530a89`, `--sysroot tmp/formals/deep-audit/library-s1-w34`):

| Repro | Expected | Actual |
|---|---|---|
| `id_alloc_swap4.fl` (`p = a2.ref` before `b1` drops) | Compile error (mutable `var` witness forbidden / frozen while live `TypeRef` depends on it) | **`SWAP4_CHECK=0`**, **`SWAP4_O0=12`**, **`SWAP4_O2=12`** (`ALLOC_ID=1`, `DEALLOC_ID=2` — cross-allocator free!) |
| `id_pool_corrupt.fl` (`p = inner.ref` where `inner` drops before `b1`) | Compile error (`E7302` / witness immutability) | **`POOL_CHECK=0`**, **`POOL_O0=99`** (`Box.drop` invokes `deallocate` on dropped `inner` with `alive == 0xDEAD`!) |
| `id_alloc_swap3.fl` (`var x = b1; x = b2;`) | Compile error (distinct allocators cannot share type identity) | **`SWAP3_CHECK=0`**, **`SWAP3_O0=22`** (equates `arena1` and `arena2` `Box`es!) |
| `id_same_let_ice.fl` (valid immutable `let k = 1`) | Compiles & returns `42` | **`SAME_LET_CHECK=0`**, **`luna build` ICE**: `runtime environment arity mismatch: caller delivers 1 argument(s), body requires 2` |

## Formal Z3 Proof

Verified via `python3 tmp/formals/deep-audit/round-84a05d05/verify_w23_soundness.py` (3/3 PASS):
- `[PASS 1]` Cross-allocator deallocation proven: `type_atom(b1) == type_atom(b2) == Local(p)` yet `alloc_id(1) != dealloc_id(2)`.
- `[PASS 2]` Dangling allocator UAF at `Drop` proven: `t_b1_drop(3) > t_inner_drop(2)` with unchecked hidden `Drop` env delivery.
- `[PASS 3]` Duplicate immutable witness ICE proven: `caller_delivered(1) != callee_required(2)`.

## Root Cause Analysis

1. **Mutable `var` locals are accepted as `RuntimeAtomKind::Local { owner, slot }` without stability/immutability enforcement**:
   - `RuntimeAtomKind::Local { owner, slot }` identifies a runtime-dependent witness solely by its lexical `LocalIdx` slot, assuming that slot refers to the same immutable object throughout its scope.
   - Neither `fcu_elab` nor `fcu_verify` forbids mutating (`p = ...`) a `var` local while values whose `TypeRef.env` contains `RuntimeAtomKind::Local { slot: p }` are live (or forbids mutable `var` locals as runtime-dependent witnesses altogether, analogous to Scala DOT path-dependent types requiring `val` / immutable paths!).
   - Consequently:
     - Reassigning `p = a2.ref` silently rebinds the allocator of all live `Box<..., .allocator = p>` values, causing `Box.drop` to free `a1`'s allocation on `a2` (`SWAP4_O0/O2=12`), and falsely equating `b1` (from `arena1`) with `b2` (from `arena2`) (`SWAP3_O0=22`).
     - Reassigning `p = inner.ref` where `inner` drops before `b1` ALSO bypasses `E7302` during `exit_top_scope_with_dropck`, because hidden `Drop` env delivery reads `p` without checking `check_dep_valid(p)` at `b1`'s drop point (`POOL_O0=99`)!
2. **Duplicate witness arity mismatch in `fcu_iir/src/lower.rs:691-698`**:
   - When the same immutable `let k` is bound to two distinct `quote` parameters (`quote x`, `quote y`), caller-side `RuntimeEnvShape` deduplicates physical slots to 1 (`expected = 1`), whereas callee-side `build_env_delivery_plan` emits 2 `env_params` (one per `quote` param), failing the assertion at `fcu_iir/src/lower.rs:693-697`.

## Recommended Fix

1. **Enforce witness stability (immutability / freeze) for runtime-dependent types (`fcu_elab` + `fcu_verify`)**:
   - Reject mutable `var` bindings (and any reassignment / mutable field-store / address-taken mutation to a binding) used as a `RuntimeAtomKind::Local` witness in a runtime-dependent type (or freeze the witness local for the entire lifetime of any live value referencing it in `TypeRef.env`, rejecting `p = ...` with an error!).
   - Additionally, in `fcu_verify/src/memory_effects.rs` (`exit_top_scope_with_dropck`), always call `check_dep_valid` on every local referenced by a dropped value's `TypeRef.env` so hidden `Drop` env delivery can never dereference a killed/dangling witness!
2. **Align duplicate-witness `RuntimeEnvShape` delivery (`fcu_iir/src/lower.rs:691-698`)**:
   - Ensure `RuntimeEnvShape` and `build_env_delivery_plan` agree on whether duplicate caller witnesses are passed per formal `quote` slot or mapped by `hole_id` to a shared physical env param.
