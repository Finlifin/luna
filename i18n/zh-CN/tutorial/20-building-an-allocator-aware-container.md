# 20. 实战：编写支持自定义分配器的容器

**语言：** [English](../../../tutorial/20-building-an-allocator-aware-container.md) · 简体中文

本章综合运用第三部分的全部知识，严格参照 `std.collections.Vec` 与 `std.collections.VecDeque` 的工程范式，从零构建一个自包含、分配器参数化的环形缓冲区（`RingBuf<T, .A, .allocator>`）。同时，本章引入 **Flurry 渐进式 `outcomes` 模型的第二阶段**：具名 `spec fn` 视图与带 `case:` 标签的条件 `outcomes` 分支。

## 第一步：内存布局、`derive` 与 `quote .allocator`

纯状态快照结构直接通过 `derive` 派生标准协议；拥有堆存储的容器本体则是仿射类型（`Once`），配备自定义 `Drop` 与可选的运行时依赖分配器子句：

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

`RingBuf<T>` 仅占用四个 `usize` 字长——结构体内不嵌入任何分配器指针。`A` 与 `allocator` 的身份随类型传播，并由编译器通过环境交付计划自动送达每个方法与 `Drop`。

## 第二步：地址辅助函数与确定性 `Drop`

先编写小巧纯粹的槽位地址计算函数，再接通 `Drop`，确保在向同一个 `alloc` 归还底层 `RawBlock` 之前，按逆序原地析构每一个已初始化的元素：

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

当 `T` 满足 `Copy` 时，`inline if T :- Copy` 会在特化期把整个元素析构循环彻底消除。

## 第三步：渐进式 `outcomes` 第二阶段——具名视图与条件分支

在[10. 内存视图与 outcomes 行为契约](10-memory-views-and-outcomes.md)（第一阶段）中，函数声明的是诸如 `outcomes read(self)` 的无条件内存足迹。堆容器需要更精细的刻画：在剩余容量内尾插只会写入新的尾部槽位，而扩容则会重新分配缓冲区并使指向旧存储的全部指针失效（`kill`）。

**第二阶段**通过两项工具表达这种分流：

1. **具名 `spec fn` 视图与效果组合子**：在容器上声明规格辅助函数（`length`、`cap`、`buffer`、`slot_view`、`tail_slot`、`grow_effect`），并复用 `std.mem.realloc_effect(self, self.buffer(), allocator)`（即 `modify(self, A.as(Allocator).alloc_state_view(allocator)) and kill(self.buffer()) and heap_effect()`）。
2. **带 `case:` 标签的条件 `outcomes` 分支**：将不扩容的快速路径（`case:within_cap`）与扩容路径（`case:need_realloc else => ...`）分开。已经证明 `ring.length() < ring.cap()` 的调用方能够静态确认 `push_back` 不会触发 `kill(self.buffer())`，从而保持已有元素视图继续有效。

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

## 第四步：双接口纪律（无错时不得对 `!DecideAllocErr` 加 `!`）

调用 `push_back` 与 `try_push_back` 时，务必注意错误行形态的差别：

- **默认分配器**：`!DecideAllocErr(DefaultAllocator.default) void` 求值为 `![] void`（即 `void`）。调用 `ring.push_back(10);` 时**不要**加 `!`——写 `ring.push_back(10)!;` 会在编译期报错，因为 `void` 不含错误行。
- **自定义分配器**：`!DecideAllocErr(bump.ref) void` 求值为 `!AllocErr void`，因此必须用 `ring.push_back(10)!;` 向上传播，或用 `ring.push_back(10)! { ... }` 现场处理。
- **对任意 `alloc` 泛型的辅助函数**：当 `alloc` 是泛型参数时，不要直接对 `!DecideAllocErr(alloc) void` 的调用加 `!`（因为它可能被实例化为 `DefaultAllocator.default`）。正确做法是在返回 `!AllocErr` 的内部辅助函数中调用 `try_push_back(item)!`，再在公开边界统一用 `deliver_alloc<alloc>(...)` 交付一次：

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

## 第五步：同时测试默认分配器与固定缓冲区分配器

```flurry
test ring_buf_default_and_fixed {
    -- 1. 默认分配器：签名零 `AllocErr`，无需加 `!`。
    var global_ring = RingBuf<u32>.with_capacity(4);
    global_ring.push_back(10);
    global_ring.push_back(20);
    let first = global_ring.pop_front() match {
        v? => v,
        null => 0,
    }
    println("default first={} len={}", first, global_ring.stats().len);

    -- 2. FixedBufferAllocator：自定义分配器要求显式处理 `AllocErr`。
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

至此，你已经掌握了 L2 抽象层的完整工具箱：`where` 泛型、trait 派生与设计、结构精度偏特化与一致性、带环境类型的闭包与 `dyn Trait`、运行时依赖 `quote` 分配器以及第二阶段条件 `outcomes`。第四部分将打开 Flurry 的编译期编程层。

---

- **上一章：** [19. 运行时依赖类型与 Allocator 范式](19-runtime-dependent-types-and-allocators.md)
- **目录：** [教程目录](README.md)
- **下一章：** [21. 编译期计算与阶段分层](21-compile-time-computation-and-staging.md)
- **权威文档：** [内存效果](../docs/resource-management/memory-effects.md) · [运行时依赖类型](../docs/type/runtime-dependent-type.md) · [std.collections.Vec](../../../library/std/collections/vec.fl) · [std.collections.VecDeque](../../../library/std/collections/vec_deque.fl)
