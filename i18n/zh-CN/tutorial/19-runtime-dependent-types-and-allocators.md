# 19. 运行时依赖类型与 Allocator 范式

**语言：** [English](../../../tutorial/19-runtime-dependent-types-and-allocators.md) · 简体中文

系统编程经常需要把紧凑的值——例如 32 位表索引或 3 字宽的向量头——绑定到特定的运行时上下文（如 arena、SoA 表或自定义分配器）。若在每个值里都塞入一份上下文指针，会白白浪费内存；若在每次方法调用时手动传入上下文，又容易出现把缓冲区释放到错误分配器的错配缺陷。

Flurry 通过运行时依赖的 `quote` 参数将**逻辑关联**与**物理存储**解耦：类型负责记录值归属于*哪一个*运行时对象，值本体只存放自身的数据字段，而编译器沿着受检的环境交付计划自动把活跃上下文对象送达每个方法与 `Drop`。

## 运行时依赖的 `quote` 参数

`where` 子句可以用 `quote name: lift *Target` 接收某个运行时对象的身份：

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

    -- `a` 与 `b` 各自仅占 4 字节（`Type.size_of(u32)`），
    -- 但即便两个存储内容完全相同，它们的类型依然彼此区分。
    let v = a.value() match {
        n? => n,
        null => 0,
    }
    println("value={}", v);
}
```

运行时依赖类型遵循四条规则：

1. **零内嵌指针开销**：`Type.size_of(NodeIndex<first_storage.ref>) == Type.size_of(u32)`。包含 1,024 个 `NodeIndex<first_storage.ref>` 的数组仅占 4,096 字节，不会复制 1,024 份指针。
2. **按身份判等，而非按值判等**：即便两个 `NodeStorage` 实例里的字节完全一致，`NodeIndex<first_storage.ref>` 与 `NodeIndex<second_storage.ref>` 依然是不同类型。
3. **不窥探编译期内容**：`quote storage` 只追踪身份与环境交付——绝不在编译期读取 `storage` 的运行时字段，也不会延长 `storage` 的生命周期。
4. **稳定路径要求**：运行时 `quote` 实参必须来自静态稳定路径：不可变 `let` 绑定、全局/静态常量（如 `DefaultAllocator.default`）、外层 `quote` 参数或 `owner.ref`（存储槽的固定地址）。可重绑定的 `var p`（以及 `p.ref.*`）会被拒绝，因为改绑 `p` 会割裂创建时的身份与后续方法及 `Drop` 的调用身份；如需使用，先用 `let snap = p;` 定格快照。

当某个 `trait` 实现依赖了未出现在主体类型中的开放 `quote` 参数时，调用方通过 `value.as(Trait)<.dep = obj>.method()` 在实现视图上显式绑定它。而当依赖已经编码在主体类型中时（例如 `NodeIndex<storage>` 或 `Vec<T, .A = A, .allocator = alloc>`），编译器会直接从类型中自动恢复，调用点无需重复传参。

## `std.mem.Allocator` 协议

Flurry 在 `library/std/mem/allocator.fl` 中定义的标准分配协议是一个返回 `RawBlock` 与 `AllocErr` 的 `unsafe trait`：

```flurry
-- 摘自 library/std/mem/allocator.fl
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

实现 `Allocator` 需要写成 `unsafe impl Allocator for MyAlloc`，以承担如下不变量：返回的 `RawBlock` 有效、独占、满足对齐要求，且字节大小不小于所请求的布局。

### `DefaultAllocator.default` 与零开销

`std.mem.DefaultAllocator` 是 `SystemAllocator` 的类型别名，对外只暴露一个编译期常量句柄：

```flurry
pub struct SystemAllocator {
    const GLOBAL: SystemAllocator = SystemAllocator {}
    pub const default: *SystemAllocator = GLOBAL.ref;
}

pub typealias DefaultAllocator = SystemAllocator;
```

标准容器（`Box`、`Vec`、`VecDeque`、`String`、`HashMap`）全部采用一致的可选运行时依赖签名：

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

当你写 `Vec<u32>` 时，`.A` 默认取 `DefaultAllocator`，`.allocator` 默认取 `DefaultAllocator.default`。由于 `DefaultAllocator.default` 是全局固定常量，`Vec<u32>` 不占用**任何**分配器存储字节，也承担**零**运行时传参开销。

### 自定义分配器：`FixedBufferAllocator` 与 `ArenaAllocator`

`std.mem` 提供了开箱即用、实现了 `Allocator` 的自定义分配器：

- **`FixedBufferAllocator`**：基于调用方提供的数组或切片的非拥有型线性碰撞分配器（`FixedBufferAllocator.from_array(buf.ref)` 或 `.from_slice(buf)`）。支持 `mark()` / `unsafe { rewind(saved) }` / `unsafe { reset() }`，支持尾部原位回收，并在缓冲区耗尽时返回 `AllocErr.OutOfMemory`。
- **`ArenaAllocator`**：几何增长的块链表 arena（`ArenaAllocator.new()`，并可按需参数化其自身的 `.Backing` 底层分配器），支持高速线性分配、`mark()` / `rewind()`，以及在 `Drop` 时自动将全部块归还给底层分配器。

通过具名传入 `.A` 与 `.allocator`，即可让任意标准容器使用自定义分配器：

```flurry
use std.collections.Vec;
use std.mem.{AllocErr, ArenaAllocator, FixedBufferAllocator}

fn collect_in_arena() -> !AllocErr usize {
    var arena = ArenaAllocator.new();
    var items = Vec<u32, .A = ArenaAllocator, .allocator = arena.ref>.new();
    items.push(10)!;
    items.push(20)!;
    items.len()
    -- `items` 先析构（归还给 `arena`），随后 `arena` 释放全部内存块。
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

由于 `items` 在类型中携带了 `arena.ref`（或 `bump.ref`），其 `Drop` 会自动将内存归还给同一个分配器——混用不同分配器的缓冲区会在编译期直接报错。自定义分配器由三条安全边界守卫：

1. **信任边界**：`Allocator` 为 `unsafe trait`，`RawBlock.from_raw_parts` 为 `unsafe fn`。
2. **批量复位边界**：arena 与碰撞分配器的 `reset()` 和 `rewind()` 会让所有从中分出的活跃块同时失效，因此受 `unsafe fn` 门禁保护（在契约层建模为 `kill(self.alloc_state_view())`）。
3. **泄漏指针可达性**：`Box.leak(self) -> &alloc *T` 将泄漏出的指针绑定到 `&alloc`。泄漏 `DefaultAllocator.default` 的 `Box` 会得到可自由逃逸的全局指针；泄漏局部 arena 的 `Box` 则受 `&arena` 约束，试图逃出 `arena` 生命周期时会被静态拒绝。

## 默认分配器上的零 `AllocErr` 范式

原则上任何分配器都可能失败，但在普通应用代码使用全局分配器时，如果每次 `Vec.push` 或 `String` 追加都要传播 `!AllocErr`，只会带来大量冗余噪声。Flurry 通过 `library/std/mem/allocator.fl` 中的四个编译期/泛型辅助工具优雅地解决了这一矛盾：

```flurry
-- 摘自 library/std/mem/allocator.fl 的精确签名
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

对于同时可能返回领域错误 `D` 的操作，`deliver_domain_alloc<allocator>(D, result)` 生成 `!DecideAllocErr(allocator) !D T`（默认分配器下化简为 `!D T`，自定义分配器下保留为 `![AllocErr, D] T`）。

调用点的实际效果一目了然：

| 分配器 | `DecideAllocErr(alloc)` | `vec.push(x)` 返回类型 | 调用方写法 | OOM 行为 |
|---|---|---|---|---|
| `DefaultAllocator.default` | `[]` | `![] void`（等价于 `void`） | `vec.push(x);`（不写 `!`） | 调用 `builtin.control.runtime_abort()` |
| `arena.ref` / `bump.ref` | `[AllocErr]` | `!AllocErr void` | `vec.push(x)!;` 或 `vec.push(x)! { ... }` | 返回 `error AllocErr.OutOfMemory` |

标准容器同时也暴露显式的 `try_*` 对应方法（`try_push`、`try_with_capacity`、`try_reserve`），它们始终返回 `!AllocErr ...`，供即便使用默认分配器也希望从 OOM 恢复的调用方使用。

## 小结

- `where quote ctx: lift *Ctx` 以零逐值存储开销将运行时对象的身份绑定到类型上；实参必须是静态稳定路径（`let`、静态常量、`quote` 参数或 `owner.ref`）。
- `std.mem.Allocator` 是 `unsafe trait`；`DefaultAllocator.default` 提供零开销全局分配，`FixedBufferAllocator` 与 `ArenaAllocator` 提供局部缓冲区与 arena 分配。
- `Id<allocator>`、`is_default_allocator(allocator)`、`DecideAllocErr(allocator)` 与 `deliver_alloc<allocator>(res)` 在默认分配器路径消去错误行中的 `AllocErr`，同时在所有自定义分配器路径上强制显式处理 `AllocErr`。

---

- **上一章：** [18. 闭包、高阶函数与动态接口 dyn](18-closures-higher-order-functions-and-dyn.md)
- **目录：** [教程目录](README.md)
- **下一章：** [20. 实战：编写支持自定义分配器的容器](20-building-an-allocator-aware-container.md)
- **权威文档：** [运行时依赖类型](../docs/type/runtime-dependent-type.md) · [替换与运行时依赖交付](../docs/type/substitution-inference.md) · [std.mem.allocator](../../../library/std/mem/allocator.fl) · [std.mem.arena](../../../library/std/mem/arena.fl)
