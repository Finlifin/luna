# 19. Runtime-Dependent Types and the Allocator Pattern

**Languages:** English · [简体中文](../i18n/zh-CN/tutorial/19-runtime-dependent-types-and-allocators.md)

Systems code routinely pairs compact values — a 32-bit table index or a 3-word vector header — with a specific runtime context such as an arena, a Structure-of-Arrays (SoA) table, or a custom allocator. Storing a context pointer inside every value wastes memory; passing the context manually to every method invites mismatches such as freeing a buffer into the wrong allocator.

Flurry decouples **logical association** from **physical storage** using runtime-dependent `quote` parameters. The type records *which* runtime object a value belongs to, the value itself stores only its own data fields, and the compiler delivers the live context object automatically along verified environment plans.

## Runtime-Dependent `quote` Parameters

A `where` clause can accept a runtime object's identity with `quote name: lift *Target`:

```flurry
struct NodeStorage {
    values: Array<u32, 3>,
    left_indices: Array<u32, 3>,
}

struct NodeIndex
where
    quote storage: lift *NodeStorage,
{
    index: u32,
}

impl NodeIndex<storage>
where
    quote storage: lift *NodeStorage,
{
    pub fn value(*self) -> ?u32 {
        let idx = self.index.*;
        return null while idx >= 3;
        storage.values[idx.as(usize)].*
    }
}

test runtime_dependent_handles {
    let first_storage = NodeStorage {
        values: [10, 20, 30],
        left_indices: [3, 0, 1],
    }
    let second_storage = NodeStorage {
        values: [10, 20, 30],
        left_indices: [3, 0, 1],
    }

    let a = NodeIndex<first_storage.ref> { index: 2 }
    let b = NodeIndex<second_storage.ref> { index: 2 }

    -- `a` and `b` occupy only 4 bytes each (`Type.size_of(u32)`),
    -- yet have distinct types even though both storages hold identical arrays.
    let v = a.value() match {
        n? => n,
        null => 0,
    }
    println("value={}", v);
}
```

Four rules govern runtime-dependent types:

1. **Zero embedded pointer overhead**: `Type.size_of(NodeIndex<first_storage.ref>) == Type.size_of(u32)`. An array of 1,024 `NodeIndex<first_storage.ref>` values stores 4,096 bytes, not 1,024 duplicated pointers.
2. **Identity equality, not value equality**: `NodeIndex<first_storage.ref>` and `NodeIndex<second_storage.ref>` are distinct types even when both `NodeStorage` instances contain identical bytes.
3. **No compile-time content peeking**: `quote storage` tracks identity and environment delivery — it never reads `storage`'s runtime fields at compile time, and it never extends `storage`'s lifetime.
4. **Stable-path requirement**: A runtime `quote` argument must come from a statically stable path: an immutable `let` binding, a global/static constant (such as `DefaultAllocator.default`), an enclosing `quote` parameter, or `owner.ref` (the fixed address of a storage slot). A reassignable `var p` (or `p.ref.*`) is rejected because rebinding `p` would split creation identity from later method and `Drop` calls; snapshot it into `let snap = p;` first.

When a `trait` implementation depends on an open `quote` parameter that does not appear in the subject type, callers bind it explicitly on the implementation view with `value.as(Trait)<.dep = obj>.method()`. When the dependency *is* encoded in the subject type (as with `NodeIndex<storage>` or `Vec<T, .A = A, .allocator = alloc>`), the compiler recovers it automatically from the type without repeating it at call sites.

## The `std.mem.Allocator` Protocol

Flurry's standard allocation protocol in `library/std/mem/allocator.fl` is an `unsafe trait` returning `RawBlock` values and `AllocErr` errors:

```flurry
-- Excerpt from library/std/mem/allocator.fl
pub enum AllocErr {
    OutOfMemory,
    InvalidLayout,
}

pub unsafe trait Allocator {
    spec fn alloc_state_view(*self) -> MemoryView {
        self
    }

    fn allocate(*self, layout: Layout) -> !AllocErr RawBlock
    where
        outcomes modify(Self.alloc_state_view(self)) and heap_effect();

    fn allocate_zeroed(*self, layout: Layout) -> !AllocErr RawBlock
    where
        outcomes modify(Self.alloc_state_view(self)) and heap_effect();

    unsafe fn deallocate(*self, block: RawBlock)
    where
        outcomes modify(Self.alloc_state_view(self)) and heap_effect();

    unsafe fn reallocate(*self, block: RawBlock, new_layout: Layout) -> !AllocErr RawBlock
    where
        outcomes modify(Self.alloc_state_view(self)) and heap_effect();
}
```

Implementing `Allocator` requires `unsafe impl Allocator for MyAlloc`, assuming the invariant that returned `RawBlock` values are valid, exclusively owned, properly aligned, and at least the requested layout size.

### `DefaultAllocator.default` and Zero Overhead

`std.mem.DefaultAllocator` is a type alias for `SystemAllocator`, which exposes a single compile-time constant handle:

```flurry
pub struct SystemAllocator {
    const GLOBAL: SystemAllocator = SystemAllocator {}
    pub const default: *SystemAllocator = GLOBAL.ref;
}

pub typealias DefaultAllocator = SystemAllocator;
```

Standard containers (`Box`, `Vec`, `VecDeque`, `String`, `HashMap`) all adopt the same optional runtime-dependent signature:

```flurry
pub struct Vec
where
    T,
    .A: Type = DefaultAllocator,
    requires A :- Allocator,
    quote .allocator: lift *A = DefaultAllocator.default,
{
    raw_addr: usize,
    raw_len: usize,
    raw_cap: usize,
}
```

When you write `Vec<u32>`, `.A` defaults to `DefaultAllocator` and `.allocator` defaults to `DefaultAllocator.default`. Because `DefaultAllocator.default` is a globally fixed constant, `Vec<u32>` stores **zero** allocator bytes and pays **zero** runtime parameter-passing overhead.

### Custom Allocators: `FixedBufferAllocator` and `ArenaAllocator`

`std.mem` provides ready-to-use custom allocators implementing `Allocator`:

- **`FixedBufferAllocator`**: Non-owning bump allocator over a caller-supplied array or slice (`FixedBufferAllocator.from_array(buf.ref)` or `.from_slice(buf)`). Supports `mark()` / `unsafe { rewind(saved) }` / `unsafe { reset() }`, reclaims tail allocations in place, and returns `AllocErr.OutOfMemory` when the buffer fills up.
- **`ArenaAllocator`**: Geometric-growth chunk-linked arena (`ArenaAllocator.new()`, optionally parameterized by its own `.Backing` allocator) with fast bump allocation, `mark()` / `rewind()`, and automatic `Drop` that frees every chunk back to its backing allocator.

Pass any custom allocator to a standard container by naming `.A` and `.allocator`:

```flurry
use std.collections.Vec;
use std.mem.{AllocErr, ArenaAllocator, FixedBufferAllocator}

fn collect_in_arena() -> !AllocErr usize {
    var arena = ArenaAllocator.new();
    var items = Vec<u32, .A = ArenaAllocator, .allocator = arena.ref>.new();
    items.push(10)!;
    items.push(20)!;
    items.len()
    -- `items` drops first (releasing to `arena`), then `arena` drops all chunks.
}

fn collect_in_fixed_buffer() -> !AllocErr usize {
    var backing = Array<u8, 256>.from_repeat(0u8);
    var bump = FixedBufferAllocator.from_array(backing.ref);
    var items = Vec<u32, .A = FixedBufferAllocator, .allocator = bump.ref>.try_with_capacity(8)!;
    items.push(1)!;
    items.push(2)!;
    items.len()
}
```

Because `items` carries `arena.ref` (or `bump.ref`) in its type, its `Drop` implementation automatically deallocates into the exact same allocator — mixing buffers across allocators is a compile-time error. Three safety boundaries govern custom allocators:

1. **Trust boundary**: `Allocator` is `unsafe trait` and `RawBlock.from_raw_parts` is `unsafe fn`.
2. **Bulk-reset boundary**: `reset()` and `rewind()` on arenas and bump allocators invalidate all live allocations drawn from them and are gated as `unsafe fn` (modeled in the contract layer as `kill(self.alloc_state_view())`).
3. **Leaked-pointer reachability**: `Box.leak(self) -> &alloc *T` binds the leaked pointer to `&alloc`. Leaking a `DefaultAllocator.default` box yields a global pointer that can escape freely; leaking a local arena box is bounded by `&arena` and rejected if it tries to outlive `arena`.

## Zero `AllocErr` on the Default Allocator

Every allocator can fail in principle, yet propagating `!AllocErr` on every `Vec.push` or `String` append in ordinary application code using the global allocator would add unnecessary noise. Flurry solves this at compile time using four helpers in `library/std/mem/allocator.fl`:

```flurry
-- Exact signatures from library/std/mem/allocator.fl
pub struct Id where quote value: lift Type.vars.Any {}

pub pure comptime fn is_default_allocator(quote allocator: lift Type.vars.Any) -> bool {
    Id<allocator> == Id<DefaultAllocator.default>
}

pub pure comptime fn DecideAllocErr(quote allocator: lift Type.vars.Any) -> meta.List<Type> {
    if Id<allocator> == Id<DefaultAllocator.default> { [] } else { [AllocErr] }
}

pub fn deliver_alloc(result: !AllocErr T) -> &result !DecideAllocErr(allocator) T
where
    quote allocator: lift Type.vars.Any,
    T: Type,
    outcomes empty_effect(),
{
    inline if is_default_allocator(allocator) {
        result match {
            value! => value,
            error _ => builtin.control.runtime_abort(),
        }
    } else {
        result
    }
}
```

For operations that also return a domain error `D`, `deliver_domain_alloc<allocator>(D, result)` produces `!DecideAllocErr(allocator) !D T` (`!D T` on the default allocator; `![AllocErr, D] T` on custom allocators).

Look at the result at call sites:

| Allocator | `DecideAllocErr(alloc)` | `vec.push(x)` Return Type | Caller Syntax | OOM Behavior |
|---|---|---|---|---|
| `DefaultAllocator.default` | `[]` | `![] void` (equals `void`) | `vec.push(x);` (no `!`) | `builtin.control.runtime_abort()` |
| `arena.ref` / `bump.ref` | `[AllocErr]` | `!AllocErr void` | `vec.push(x)!;` or `vec.push(x)! { ... }` | Returns `error AllocErr.OutOfMemory` |

Standard containers also expose explicit `try_*` counterparts (`try_push`, `try_with_capacity`, `try_reserve`) that always return `!AllocErr ...` when even default-allocator callers want to recover from out-of-memory errors.

## Summary

- `where quote ctx: lift *Ctx` binds a runtime object's identity into a type with zero per-value storage overhead; arguments must be statically stable paths (`let`, static, `quote` param, or `owner.ref`).
- `std.mem.Allocator` is an `unsafe trait`; `DefaultAllocator.default` provides zero-overhead global allocation, while `FixedBufferAllocator` and `ArenaAllocator` provide scoped and arena allocation.
- `Id<allocator>`, `is_default_allocator(allocator)`, `DecideAllocErr(allocator)`, and `deliver_alloc<allocator>(res)` eliminate `AllocErr` from the error row on the default allocator while enforcing explicit `AllocErr` handling on every custom allocator.

---

- **Previous:** [18. Closures, Higher-Order Functions, and dyn Trait](18-closures-higher-order-functions-and-dyn.md)
- **Index:** [Tutorial Index](README.md)
- **Next:** [20. Practice: Building an Allocator-Aware Container](20-building-an-allocator-aware-container.md)
- **Authoritative Docs:** [Runtime-Dependent Types](../docs/type/runtime-dependent-type.md) · [Substitution and Runtime Dependency Delivery](../docs/type/substitution-inference.md) · [std.mem.allocator](../library/std/mem/allocator.fl) · [std.mem.arena](../library/std/mem/arena.fl)
