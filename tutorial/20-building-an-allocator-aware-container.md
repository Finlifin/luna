# 20. Practice: Building an Allocator-Aware Container

**Languages:** English · [简体中文](../i18n/zh-CN/tutorial/20-building-an-allocator-aware-container.md)

This chapter combines all of Part 3 by building a self-contained, allocator-parametric ring buffer (`RingBuf<T, .A, .allocator>`) following the exact idioms of `std.collections.Vec` and `std.collections.VecDeque`. It also introduces **Stage 2 of Flurry's progressive `outcomes` model**: named `spec fn` views and conditional `outcomes` clauses with labeled `case:` branches.

## Step 1: Layout, `derive`, and `quote .allocator`

Plain telemetry values use `derive` directly, while the owning container itself is affine (`Once`) with a custom `Drop` and an optional runtime-dependent allocator clause:

```flurry
use builtin.fmt.Debug;
use builtin.mem.{drop_in_place, stride_of}
use std.mem.{AllocErr, Allocator, DecideAllocErr, DefaultAllocator, FixedBufferAllocator, Layout, RawBlock, deliver_alloc, realloc_effect}

pub struct RingStats {
    pub len: usize,
    pub cap: usize,
    pub head: usize,
}

derive Clone, Copy, Eq, Debug for RingStats;

pub struct RingBuf
where
    T,
    .A: Type = DefaultAllocator,
    requires A :- Allocator,
    quote .allocator: lift *A = DefaultAllocator.default,
{
    raw_addr: usize,
    raw_head: usize,
    raw_len: usize,
    raw_cap: usize,
}
```

`RingBuf<T>` stores only four `usize` words — no allocator pointer is embedded in the struct. Its `A` and `allocator` identity travel in the type and are delivered via the compiler's environment plan to every method and to `Drop`.

## Step 2: Address Helpers and Deterministic `Drop`

Add small pure slot-address helpers and wire `Drop` so every initialized element is dropped in reverse order before releasing the backing `RawBlock` to the exact same `alloc`:

```flurry
pure fn slot_addr(comptime T: Type, base: usize, index: usize) -> usize {
    return Type.align_of(T) while Type.size_of(T) == 0usize;
    base +% (index *% stride_of(T))
}

pure fn ring_slot(head: usize, offset: usize, cap: usize) -> usize {
    return 0usize while cap == 0usize or head >= cap or offset >= cap;
    let rem = cap - head;
    if offset < rem { head + offset } else { offset - rem }
}

fn ring_layout(comptime T: Type, cap: usize) -> ?Layout {
    let count_u64? = builtin.compiler.try_int_cast<u64>(cap) else { return null; }
    let layout? = Layout.array(T, count_u64) else { return null; }
    let _? = layout.byte_size_usize() else { return null; }
    layout
}

fn retire_ring(addr: usize, head: usize, len: usize, cap: usize) where T {
    inline if T :- Copy {
        return;
    } else {
        var idx = len;
        while idx > 0usize {
            idx -= 1usize;
            let slot = ring_slot(head, idx, cap);
            unsafe { drop_in_place(builtin.mem.raw_ptr(T, slot_addr(T, addr, slot))); }
        }
    }
}

impl Drop for RingBuf<T, .A = A, .allocator = alloc>
where
    T,
    A: Type,
    requires A :- Allocator,
    quote alloc: lift *A,
{
    fn drop(*self) {
        let addr = self.raw_addr.*;
        let head = self.raw_head.*;
        let len = self.raw_len.*;
        let cap = self.raw_cap.*;
        self.raw_addr.* = 0usize;
        self.raw_head.* = 0usize;
        self.raw_len.* = 0usize;
        self.raw_cap.* = 0usize;
        retire_ring<T>(addr, head, len, cap);
        return while Type.size_of(T) == 0usize or cap == 0usize or addr == 0usize;
        let layout? = ring_layout(T, cap) else { return; }
        unsafe { alloc.deallocate(RawBlock.from_raw_parts(addr, layout)); }
    }
}
```

When `T` is `Copy`, `inline if T :- Copy` eliminates the element-drop loop completely at specialization time.

## Step 3: Progressive `outcomes` Stage 2 — Named Views and Conditional Cases

In [10. Memory Views and Everyday outcomes Contracts](10-memory-views-and-outcomes.md) (Stage 1), functions declared unconditional footprints like `outcomes read(self)`. Heap containers need finer precision: pushing into spare capacity writes only the new tail slot, whereas growing reallocates the buffer and invalidates (`kill`s) every pointer into the old storage.

**Stage 2** expresses that split using two tools:

1. **Named `spec fn` views and effect combinators**: Declare specification helpers (`length`, `cap`, `buffer`, `slot_view`, `tail_slot`, `grow_effect`) on the container, reusing `std.mem.realloc_effect(self, self.buffer(), allocator)` (`modify(self, A.as(Allocator).alloc_state_view(allocator)) and kill(self.buffer()) and heap_effect()`).
2. **Conditional `outcomes` with labeled `case:` arms**: Separate the fast path (`case:within_cap`) from reallocation (`case:need_realloc else => ...`). Callers who have already proven `ring.length() < ring.cap()` know statically that `push_back` does not `kill(self.buffer())`, keeping existing element views valid.

```flurry
impl RingBuf<T, .A = A, .allocator = alloc>
where
    T,
    A: Type,
    requires A :- Allocator,
    quote alloc: lift *A,
{
    pub spec fn length(*self) -> usize { self.raw_len.* }
    pub spec fn cap(*self) -> usize { self.raw_cap.* }
    pub spec fn buffer(*self) -> MemoryView { ptr_from_addr<T>(self.raw_addr.*)'refcell }
    pub spec fn slot_view(*self, slot: usize) -> MemoryView { ptr_from_addr<T>(self.raw_addr.*)'refcell(slot) }

    pub spec fn tail_slot(*self) -> usize {
        if self.raw_cap.* == 0usize {
            0usize
        } else {
            let rem = self.raw_cap.* - self.raw_head.*;
            if self.raw_len.* < rem { self.raw_head.* + self.raw_len.* } else { self.raw_len.* - rem }
        }
    }

    pub spec fn grow_effect(*self, allocator: *A) -> MemoryEffect {
        realloc_effect(self, self.buffer(), allocator)
    }

    pub pure fn new() -> Self {
        RingBuf<T, .A = A, .allocator = alloc> { raw_addr: 0usize, raw_head: 0usize, raw_len: 0usize, raw_cap: 0usize }
    }

    pub fn stats(*self) -> RingStats
    where
        outcomes read(self),
    {
        RingStats { len: self.raw_len.*, cap: self.raw_cap.*, head: self.raw_head.* }
    }

    pub fn try_with_capacity(capacity: usize) -> !AllocErr Self {
        return Self.new() while capacity == 0usize or Type.size_of(T) == 0usize;
        let layout? = ring_layout(T, capacity) else { return error AllocErr.InvalidLayout; }
        let block = alloc.allocate(layout)!;
        RingBuf<T, .A = A, .allocator = alloc> { raw_addr: block.address(), raw_head: 0usize, raw_len: 0usize, raw_cap: capacity }
    }

    pub fn with_capacity(capacity: usize) -> !DecideAllocErr(alloc) Self {
        deliver_alloc<alloc>(Self.try_with_capacity(capacity))
    }

    fn grow_slow(*self, required: usize) -> !AllocErr void {
        let cap = self.raw_cap.*;
        let doubled = if cap == 0usize { 4usize } else { builtin.mem.checked_mul_usize(cap, 2usize).unwrap_or(required) }
        let target_cap = if doubled > required { doubled } else { required }
        let new_layout? = ring_layout(T, target_cap) else { return error AllocErr.InvalidLayout; }
        let block = alloc.allocate(new_layout)!;
        let new_addr = block.address();
        let old_addr = self.raw_addr.*;
        let head = self.raw_head.*;
        let len = self.raw_len.*;
        var i: usize = 0usize;
        while i < len {
            let src = slot_addr(T, old_addr, ring_slot(head, i, cap));
            let dst = slot_addr(T, new_addr, i);
            unsafe { builtin.mem.raw_write(dst, builtin.mem.raw_read(T, src)); }
            i += 1usize;
        }
        if cap > 0usize and old_addr != 0usize {
            let old_layout? = ring_layout(T, cap) else { return error AllocErr.InvalidLayout; }
            unsafe { alloc.deallocate(RawBlock.from_raw_parts(old_addr, old_layout)); }
        }
        self.raw_addr.* = new_addr;
        self.raw_head.* = 0usize;
        self.raw_cap.* = target_cap;
    }

    pub fn try_push_back(*self, value: T) -> !AllocErr void
    where
        outcomes
            case:within_cap Type.size_of(T) != 0usize and self.length() < self.cap() =>
                modify(self) and write(self.slot_view(self.tail_slot())),
            case:need_realloc else => self.grow_effect(alloc),
    {
        let len = self.raw_len.*;
        let cap = self.raw_cap.*;
        if Type.size_of(T) != 0usize and len >= cap {
            let req? = builtin.mem.checked_add_usize(len, 1usize) else { return error AllocErr.InvalidLayout; }
            self.grow_slow(req)!;
        }
        let slot = ring_slot(self.raw_head.*, len, self.raw_cap.*);
        unsafe { builtin.mem.raw_write(slot_addr(T, self.raw_addr.*, slot), value); }
        self.raw_len.* = len +% 1usize;
    }

    pub fn push_back(*self, value: T) -> !DecideAllocErr(alloc) void
    where
        outcomes
            case:within_cap Type.size_of(T) != 0usize and self.length() < self.cap() =>
                modify(self) and write(self.slot_view(self.tail_slot())),
            case:need_realloc else => self.grow_effect(alloc),
    {
        deliver_alloc<alloc>(self.try_push_back(value))
    }

    pub fn pop_front(*self) -> ?T
    where
        outcomes modify(self) and kill(self.slot_view(self.raw_head.*)) and heap_effect(),
    {
        let len = self.raw_len.*;
        return null while len == 0usize;
        let head = self.raw_head.*;
        let cap = self.raw_cap.*;
        self.raw_head.* = if head + 1usize < cap { head + 1usize } else { 0usize }
        self.raw_len.* = len - 1usize;
        unsafe { builtin.mem.raw_read(T, slot_addr(T, self.raw_addr.*, head)) }
    }
}
```

## Step 4: Dual API Discipline (No `!` on `!DecideAllocErr` When Infallible)

Pay close attention to calling `push_back` versus `try_push_back`:

- **Default allocator**: `!DecideAllocErr(DefaultAllocator.default) void` evaluates to `![] void` (`void`). Call `ring.push_back(10);` **without** `!` — writing `ring.push_back(10)!;` is a compile-time error because `void` has no error row.
- **Custom allocator**: `!DecideAllocErr(bump.ref) void` evaluates to `!AllocErr void`, so you propagate with `ring.push_back(10)!;` or handle errors with `ring.push_back(10)! { ... }`.
- **Generic helpers over any `alloc`**: Never apply `!` directly to a `!DecideAllocErr(alloc) void` call when `alloc` is generic (it might instantiate to `DefaultAllocator.default`). Call `try_push_back(item)!` inside a `!AllocErr` helper and wrap once at the public boundary with `deliver_alloc<alloc>(...)`:

```flurry
fn try_push_pair(ring: *RingBuf<T, .A = A, .allocator = alloc>, first: T, second: T) -> !AllocErr void
where
    T,
    A: Type,
    requires A :- Allocator,
    quote alloc: lift *A,
{
    ring.try_push_back(first)!;
    ring.try_push_back(second)
}

pub fn push_pair(ring: *RingBuf<T, .A = A, .allocator = alloc>, first: T, second: T) -> !DecideAllocErr(alloc) void
where
    T,
    A: Type,
    requires A :- Allocator,
    quote alloc: lift *A,
    outcomes ring.grow_effect(alloc),
{
    deliver_alloc<alloc>(try_push_pair(ring, first, second))
}
```

## Step 5: Testing Both Default and Fixed-Buffer Allocators

```flurry
test ring_buf_default_and_fixed {
    -- 1. Default allocator: zero `AllocErr` in signatures, no `!` needed.
    var global_ring = RingBuf<u32>.with_capacity(4);
    global_ring.push_back(10);
    global_ring.push_back(20);
    let first = global_ring.pop_front() match {
        v? => v,
        null => 0,
    }
    println("default first={} len={}", first, global_ring.stats().len);

    -- 2. FixedBufferAllocator: explicit `AllocErr` handling required by custom allocators.
    var storage = Array<u8, 16>.from_repeat(0u8);
    var bump = FixedBufferAllocator.from_array(storage.ref);
    var bounded = RingBuf<u32, .A = FixedBufferAllocator, .allocator = bump.ref>.with_capacity(4)! {
        AllocErr.OutOfMemory => return,
        AllocErr.InvalidLayout => return,
    }
    push_pair(bounded.ref, 1, 2)! {
        AllocErr.OutOfMemory => println("buffer full"),
        AllocErr.InvalidLayout => println("invalid layout"),
    }
    println("bounded len={}", bounded.stats().len);
}
```

You now have the complete L2 abstraction toolkit: `where` generics, trait derivation and design, structural specialization and coherence, environment-typed closures and `dyn Trait`, runtime-dependent `quote` allocators, and Stage 2 conditional `outcomes`. Part 4 opens Flurry's compile-time programming layer.

---

- **Previous:** [19. Runtime-Dependent Types and the Allocator Pattern](19-runtime-dependent-types-and-allocators.md)
- **Index:** [Tutorial Index](README.md)
- **Next:** [21. Compile-Time Computation and Stage Separation](21-compile-time-computation-and-staging.md)
- **Authoritative Docs:** [Memory Effects](../docs/resource-management/memory-effects.md) · [Runtime-Dependent Types](../docs/type/runtime-dependent-type.md) · [std.collections.Vec](../library/std/collections/vec.fl) · [std.collections.VecDeque](../library/std/collections/vec_deque.fl)
