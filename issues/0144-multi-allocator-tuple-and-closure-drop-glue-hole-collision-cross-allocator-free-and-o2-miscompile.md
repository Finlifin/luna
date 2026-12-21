# Issue 0144: Multi-Allocator `Tuple` & `Closure` Drop Glue Collides `Hole(0)`, Causing Safe Cross-Allocator Free and O0-vs-O2 Miscompilation (Second-Order Bypass of `0088`)

- **Severity**: **Sev-0 (Critical Memory-Safety Soundness Bug — Safe Cross-Allocator Free & O0-vs-O2 Miscompilation)**
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: `Open` on `sound/fixes@90d3e8f2` (`luna-s1-w7`, `--sysroot library-s1-w7`)
- **Affected Subsystem**:
  - `compiler/fcu_iir/src/lower.rs:7484–7510` (`lower_seq_op` + `Closure` env merging)
  - `compiler/luna/src/fcu_driver.rs:3596–3616` (`PtrAnonField` drop glue passes the single shared `ptr_env` to every tuple/closure field without per-field hole shifting / slicing!)
  - `compiler/fcu_elab` (`Tuple` & `Closure` `TypeRef` runtime hole numbering when multiple elements carry independent runtime-dependent allocators)

## Authoritative `docs/` Citations
- `docs/compilation/fcu-architecture/01-semantic-pool.md:586` & `docs/style/performance-patterns.md:142`:
  > *"身份级类型安全：不同运行时实例（如两个独立 `ArenaAllocator`）通过 `quote .allocator` 的身份在类型层区分，杜绝跨分配器混放与错误释放。"*
- Each field of a `Tuple` `(b1, b2)` or `Closure` capturing `(b1, b2)` where `b1` is allocated from `a1` and `b2` is allocated from `a2` MUST retain its OWN runtime allocator identity and invoke `a1.deallocate` on `b1` and `a2.deallocate` on `b2`!

## Summary
Wave 7 fixed single-allocator `0088` tuples/closures. However, when a `Tuple` `(b1, b2)` OR a `Closure` `|| { b1.as_ptr().* + b2.as_ptr().* }` holds **two containers backed by two distinct runtime allocator instances `a1` and `a2` of the same allocator type `TagAlloc`**:
1. Both `b1`'s type (`Box<i32, TagAlloc, Hole(0)>`) and `b2`'s type (`Box<i32, TagAlloc, Hole(0)>`) reference **`Hole(0)`** instead of shifted hole indices (`Hole(0)` for `a1`, `Hole(1)` for `a2`).
2. During `fcu_iir` lowering (`lower_seq_op`, `Closure`) and synthesized drop glue (`fcu_driver.rs:3596–3616`), `b2`'s allocator `a2` overwrites `Hole(0)` (and `PtrAnonField` passes the same `ptr_env` to both fields!).
3. **Result (100% safe, zero `unsafe`)**:
   - **Cross-allocator free on direct tuple drop (`so088c`)**: **`a1.dealloc_sum == 0`, `a2.dealloc_sum == 20`** (`O0=20 | O2=20`, expected `42` with `a1=1, a2=10`) — **`b1` (allocated by `a1`) was freed into `a2`!!**
   - **Cross-allocator free on closure capture drop (`so088e`)**: **`a1.dealloc_sum == 0`, `a2.dealloc_sum == 20`** (`O0=20 | O2=20`, expected `42`) — **`b1` was freed into `a2`!!**
   - **Cross-allocator free AND O0-vs-O2 miscompilation on destructured tuple (`so088b`)**: `let pair = (b1, b2); let (x1, x2) = pair;` exits **`O0=20 | O2=0`** (expected `42`! At `-O0`, both `x1` and `x2` are freed by `a2`; at `-O2`, neither or corrupt dealloc runs -> `0`!).
   - *(Control: user struct `struct Both where quote a1, quote a2` in `so088f` passes with `O0=42 | O2=42` because user struct type params explicitly allocate distinct `Hole(0)` and `Hole(1)`!)*

## Minimal Self-Contained Repros

### Repro 1: Multi-Allocator Tuple Direct Drop Cross-Allocator Free (`so088c_two_distinct_allocs_tuple_direct_drop.fl`)
```flurry
use std.prelude.*;
use std.mem.{Allocator, AllocErr, DefaultAllocator, Layout, RawBlock};

struct TagAlloc {
    id: i32,
    dealloc_sum: i32,
}
impl Allocator for TagAlloc {
    fn allocate(*self, layout: Layout) -> !AllocErr RawBlock {
        DefaultAllocator.default.allocate(layout)
    }
    fn allocate_zeroed(*self, layout: Layout) -> !AllocErr RawBlock {
        DefaultAllocator.default.allocate_zeroed(layout)
    }
    unsafe fn deallocate(*self, block: RawBlock) {
        self.dealloc_sum.* = self.dealloc_sum.* + self.id.*;
        DefaultAllocator.default.deallocate(block);
    }
    unsafe fn reallocate(*self, block: RawBlock, new_layout: Layout) -> !AllocErr RawBlock {
        DefaultAllocator.default.reallocate(block, new_layout)
    }
}

fn work(a1: *TagAlloc, a2: *TagAlloc) -> i32 {
    let b1! = Box<i32, .A = TagAlloc, .allocator = a1>.new(10) else { return 1; };
    let b2! = Box<i32, .A = TagAlloc, .allocator = a2>.new(20) else { return 2; };
    let pair = (b1, b2);
    let _ = pair;
    30
}

fn main() -> i32 {
    var a1 = TagAlloc { id: 1, dealloc_sum: 0 };
    var a2 = TagAlloc { id: 10, dealloc_sum: 0 };
    let r = work(a1.ref, a2.ref);
    -- Expected: a1.dealloc_sum == 1, a2.dealloc_sum == 10 -> exit 42!
    if r == 30 and a1.dealloc_sum == 1 and a2.dealloc_sum == 10 { 42 } else { a1.dealloc_sum * 10 + a2.dealloc_sum }
}
```

### Repro 2: Multi-Allocator Tuple Destructure Cross-Allocator Free + O0-vs-O2 Miscompile (`so088b_two_distinct_allocs_tuple.fl`)
Same `TagAlloc`, with `work`:
```flurry
fn work(a1: *TagAlloc, a2: *TagAlloc) -> i32 {
    let b1! = Box<i32, .A = TagAlloc, .allocator = a1>.new(10) else { return 1; };
    let b2! = Box<i32, .A = TagAlloc, .allocator = a2>.new(20) else { return 2; };
    let pair = (b1, b2);
    let (x1, x2) = pair;
    x1.as_ptr().* + x2.as_ptr().*
}
```

### Repro 3: Multi-Allocator Closure Capture Drop Cross-Allocator Free (`so088e_two_distinct_allocs_closure.fl`)
Same `TagAlloc`, with `work`:
```flurry
fn work(a1: *TagAlloc, a2: *TagAlloc) -> i32 {
    let b1! = Box<i32, .A = TagAlloc, .allocator = a1>.new(10) else { return 1; };
    let b2! = Box<i32, .A = TagAlloc, .allocator = a2>.new(20) else { return 2; };
    let f = || -> i32 { b1.as_ptr().* + b2.as_ptr().* };
    f()
}
```

## Exact Expected vs Actual Output
Commands run against `tmp/formals/deep-audit/luna-current` (`luna-s1-w7`, `sound/fixes@90d3e8f2`) with `--sysroot tmp/formals/deep-audit/library-s1-w7`:

| Repro | Expected | Actual `check` | Actual `-O0` run | Actual `-O2` run |
|---|---|---|---|---|
| `so088c_two_distinct_allocs_tuple_direct_drop.fl` | `42` (`a1=1, a2=10`) | exit 0 | **exit 20** (`a1=0, a2=20` cross-alloc free!) | **exit 20** |
| `so088e_two_distinct_allocs_closure.fl` | `42` (`a1=1, a2=10`) | exit 0 | **exit 20** (`a1=0, a2=20` cross-alloc free!) | **exit 20** |
| `so088b_two_distinct_allocs_tuple.fl` | `42` (`a1=1, a2=10`) | exit 0 | **exit 20** (`a1=0, a2=20`) | **exit 0** (O0-vs-O2 divergence!) |
| `so088f_two_distinct_allocs_struct.fl` (control) | `42` | exit 0 | **exit 42** | **exit 42** |

## Formal Verification (Z3)
Modeled in `tmp/formals/deep-audit/round-84a05d05/w32/verify_w32_soundness.py`:
- `0144 Multi-allocator Tuple/Closure Hole(0) collision -> cross-allocator free`: **SAT** (`dealloc_b1 = 10 != alloc_b1 = 1`).
- `0144 Fixed per-field shifted env slots guarantee exact allocator match`: **UNSAT**.

## Root Cause & Recommended Fix
1. When constructing a `Tuple`, `AnonRecord`, `Array`, or `Closure` type whose elements/captures contain runtime holes (`Hole(0..k_i)`), **alpha-shift each element `i`'s `Hole(h)` indices** to a disjoint slice `[offset_i .. offset_i + k_i)` in the aggregate's `TermId` core and concatenate their `RuntimeEnvId` argument lists `[env_0 ++ env_1 ++ ...]`.
2. When projecting field `i` (`Tuple` destructuring `let (x1, x2) = pair`, `AnonField`, or `PtrAnonField` in `fcu_driver.rs:3596`), slice the aggregate's `RuntimeEnvId` back to `[offset_i .. offset_i + k_i)` and unshift `Hole(h + offset_i) -> Hole(h)` so every element/capture receives its own exact runtime allocator witness!
