# 10. Memory Views and Everyday outcomes Contracts

**Languages:** English · [简体中文](../i18n/zh-CN/tutorial/10-memory-views-and-outcomes.md)

When a public function takes pointers or containers, callers need to know which memory regions the call reads, writes, or reallocates—without inspecting the function's body. If a method updates only `counters.right`, callers holding a pointer to `counters.left` should be able to keep using it across the call.

This chapter is **Stage 1** of Flurry's progressive contract model: reading and writing everyday `MemoryView` abstractions and `where outcomes ...` clauses on pointer and container methods. You will revisit `outcomes` for allocator-aware containers in [Chapter 20](20-building-an-allocator-aware-container.md) and see full formal `verified` proofs in [Chapter 30](30-progressive-contracts-and-verified-code.md).

## What Is a `MemoryView`?

A `MemoryView` (defined in `verification` and imported automatically via `verification.prelude`) describes a region of storage purely at the **specification layer**. Constructing or composing a `MemoryView` performs zero memory reads at runtime, adds zero bytes to runtime types, and grants no extra access permission on its own.

Flurry builds concrete views from postfix take-view primitives:

| Expression | What It Names |
|---|---|
| `place'cell` | The single storage slot of an addressable place (local, static, field, element) |
| `ptr'refcell` | The single element pointed to by `ptr: *T` |
| `ptr'refcell(i)` | The element at offset `i: usize` from `ptr: *T` |
| `ptr'refcell(begin..end)` | The half-open contiguous element interval `[begin..end)` from `ptr: *T` |
| `value'reach` | All external storage regions reachable through `value` (excluding `value`'s own slot) |

Notice that pure rvalue temporaries like `(a + b)` have no addressable storage slot, so `(a + b)'cell` is a compile-time error.

## The `AsCell` Default View Rule

In most pointer contracts, you do not have to write `'refcell` manually. Whenever an expression appears in a `MemoryView` position—such as `read(e)`, `write(e)`, `modify(e)`, `separated(a, b)`, or `&e T`—the compiler applies a single-step `AsCell` adaptation:

- **`*T`** adapts to `ptr'refcell` (the pointee slot, not the pointer variable itself).
- **`str`** and **`Slice<T>`** adapt to their underlying character or element buffer.
- **`MemoryView`** adapts to itself.

By design, **plain scalars** (such as `u32`) and **owning heap containers** (such as `Vec<T>` and `String`) do **not** implement `AsCell`, and the compiler never falls back silently to `'cell`:

- For a global scalar `static var total: i32`, write `total'cell` explicitly.
- For a pointer variable `p: *i32`, `write(p)` refers to the pointed-to `i32` (`p'refcell`), while `write(p'cell)` refers to the local or static slot holding the pointer address itself.
- For an owning container like `Vec<T>`, `self` inside a `*self` method has type `*Vec<T>` and adapts to the **descriptor slot** (`self'refcell`), while its heap elements are named through explicit `spec fn` views such as `self.buffer()` or `self.at_view(i)`.

## Everyday `outcomes` Clauses

The `verification` prelude exports the core memory-effect constructors as `spec fn` functions:

| `spec fn` Effect | Meaning |
|---|---|
| `read(v1, ...)` | Reads from the listed `MemoryView` regions |
| `write(v1, ...)` | Writes to the listed `MemoryView` regions (invalidates stale content facts on overlapping views) |
| `modify(v1, ...)` | Shorthand for `read(v1, ...) and write(v1, ...)` |
| `kill(v1, ...)` | Ends the lifetime generation of the listed regions (e.g., reallocation or deallocation) |
| `system()` | Performs externally observable host or I/O effects |

Combine effects with `and` inside a `where outcomes ...` clause.

### Field-Level Precision Preserves Sibling Views

Because distinct fields of a `struct` occupy disjoint memory regions, declaring a field-level `outcomes` footprint lets callers keep pointers to sibling fields valid across public calls:

```flurry
use std.prelude.*;

struct Counters {
    left: i32,
    right: i32,

    pub fn reset_right(*self)
    where outcomes write(self.right)
    {
        self.right.* = 0i32;
    }

    pub fn increment_right(*self, delta: i32)
    where outcomes modify(self.right)
    {
        self.right.* += delta;
    }
}

fn read_left_across_reset(counters: *Counters) -> i32
where outcomes read(counters.left) and write(counters.right)
{
    let left_ptr = counters.left;
    counters.reset_right();
    -- Valid: `counters.left` and `counters.right` are disjoint struct fields,
    -- so `write(self.right)` leaves `left_ptr` and its content intact.
    left_ptr.*
}
```

If `reset_right` had declared the coarser footprint `outcomes write(self)`, callers would have to assume the entire `Counters` struct could be overwritten, losing field-level precision.

### Visibility Boundary: Private Inference vs. Public Contracts

Just like reachability qualifiers in [Chapter 09](09-pointers-aliasing-and-reachability.md):

- **Package-private functions (`fn`)** infer their `outcomes` summaries automatically from the function body.
- **Public functions (`pub fn`)** and `trait` methods do **not** infer footprints from their bodies; declaring `where outcomes ...` makes the memory contract explicit and SemVer-stable across module boundaries.

## Disjointness (`separated`) and Half-Open Intervals

Two pointer parameters `a: *i32` and `b: *i32` may alias by default. When a function requires non-overlapping regions—or wants to prove that writing to one slot leaves another intact—use `separated(view_a, view_b)` and `sub_view(child, parent)` from `verification.prelude`:

```flurry
use std.prelude.*;

pub fn copy_into(src: *i32, dst: *i32)
where
    requires separated(src, dst),
    outcomes read(src) and write(dst),
{
    dst.* = src.*;
}
```

With `requires separated(src, dst)`, a caller passing two distinct struct fields (`counters.left`, `counters.right`) satisfies the requirement automatically from the struct layout, whereas passing `x.ref` twice is rejected at compile time.

### Disjoint Sub-Intervals in Slices and Arrays

Half-open intervals `[begin..end)` compose cleanly for splitting slices or updating distinct elements:

```flurry
use std.prelude.*;

struct U32Span {
    data: *u32,
    len: usize,
}

pub spec fn prefix_view(s: U32Span, mid: usize) -> MemoryView {
    s.data'refcell(0usize..mid)
}

pub spec fn suffix_view(s: U32Span, mid: usize) -> MemoryView {
    s.data'refcell(mid..s.len)
}

pub fn write_distinct(values: *Array<i32, n>, first: usize, second: usize) -> i32
where
    n: usize,
    requires first < n and second < n and first != second,
    outcomes
        write(values[first])
            and write(values[second])
            and read(values[first]),
{
    values[first].* = 11i32;
    values[second].* = 22i32;
    -- Because `first != second`, the two element cells are separated,
    -- so writing `second` does not disturb `values[first].*`.
    values[first].*
}
```

Notice two important non-separation boundaries:

- Distinct field names inside a **`union`** share the exact same bytes and are **never** considered `separated`.
- Distinct keys (`k1 != k2`) in a general map do not automatically prove disjoint slots unless the container explicitly proves it.

## Writing `spec fn` Views on Containers

Containers separate their stack descriptor fields (`raw_addr`, `raw_len`, `raw_cap`) from their heap element buffer by exposing `spec fn` view methods. Here is the pattern used directly in `std.collections.Vec` ([`library/std/collections/vec.fl`](../library/std/collections/vec.fl)):

```flurry
struct RingSlice {
    data: *u8,
    len: usize,

    pub spec fn storage(*self) -> MemoryView {
        self.data.*'refcell(0usize..self.len.*)
    }

    pub spec fn byte_at(*self, idx: usize) -> MemoryView {
        self.data.*'refcell(idx)
    }

    pub fn length(*self) -> usize
    where outcomes read(self)
    {
        self.len.*
    }

    pub unsafe fn set_byte(*self, idx: usize, value: u8)
    where
        requires idx < self.len.*,
        outcomes read(self) and write(self.byte_at(idx)),
    {
        -- Reads descriptor fields (`read(self)`), writes only element `idx`.
        let slot = self.data.*.padding_add(idx);
        slot.* = value;
    }
}
```

Inside `RingSlice`'s defining module, the verifier unfolds `self.storage()` and `self.byte_at(idx)` to check the implementation. Outside the module, callers treat `buf.storage()` and `buf.byte_at(idx)` as abstract views governed by the container's public contract—so refactoring private fields later does not break downstream callers.

### Entry Snapshot Semantics

Every `requires` and `outcomes` clause is evaluated in the **entry snapshot** before the function body runs:

- If a method writes to `self.at_view(self.length())`, it names the slot at the *entry* length, not the incremented post-call length.
- Reallocating a buffer performs `kill(self.buffer())`, ending the old generation. Views captured before reallocation stay tied to the dead generation and are rejected if read afterward, even if the allocator reuses the same physical address.

### Coarse Origin Roots for External and Heap Operations

When a function performs general heap allocation or OS I/O, `verification` provides coarse upper-bound roots—`.constant`, `.global`, `.immortal`, `.heap`, `.local`, `.tls`, and `.external`—along with reusable helpers like `heap_effect()` and `io_effect()` in [`library/verification/memory.fl`](../library/verification/memory.fl):

```flurry
-- From `library/verification/memory.fl`:
-- pub spec fn heap_effect() -> MemoryEffect {
--     read(.heap) and write(.heap) and kill(.heap) and system()
-- }
```

In everyday `safe` code, you only need to reach for coarse roots when writing low-level container or FFI/I/O wrappers; most domain functions only need `read(...)`, `write(...)`, and `modify(...)` over their pointer parameters and container views.

## Summary

- `MemoryView` describes storage regions at the specification layer with zero runtime cost, built from `'cell`, `'refcell`, `'refcell(i)`, and `'refcell(begin..end)`.
- `AsCell` automatically adapts `*T`, `str`, and `Slice<T>` to their target storage, while scalars and owning containers (`Vec`, `String`) require explicit `'cell` or named `spec fn` views (`self.buffer()`, `self.at_view(i)`).
- Everyday `where outcomes ...` clauses use `read`, `write`, `modify`, and `kill` combined with `and`; field-level and interval-level views let callers preserve disjoint pointers across public calls.
- `separated(a, b)` states non-aliasing explicitly when two pointers or intervals must not overlap.
- `outcomes` and `requires` always evaluate at the function's entry snapshot; full formal postconditions (`ensures`) and `verified fn` proofs build on these same views in [Chapter 30](30-progressive-contracts-and-verified-code.md).

---

**Previous:** [09. Pointers, Sequential Aliasing, and Reachability](09-pointers-aliasing-and-reachability.md) · **Index:** [Tutorial Home](README.md) · **Next:** [11. Runtime Purity Tiers and pure fn](11-runtime-purity-and-pure-functions.md)

**Authoritative References:**
- [Memory Views](../docs/resource-management/memory-views.md)
- [Memory Effects](../docs/resource-management/memory-effects.md)
- [Contracts, Inference, and Verification](../docs/resource-management/contracts-and-verification.md)
- [`library/verification/memory.fl`](../library/verification/memory.fl)
- [`library/std/collections/vec.fl`](../library/std/collections/vec.fl)
