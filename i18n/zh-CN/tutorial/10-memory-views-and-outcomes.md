# 10. 内存视图与 outcomes 行为契约

**语言：** [English](../../../tutorial/10-memory-views-and-outcomes.md) · 简体中文

当公开函数接收指针或容器时，调用方需要在不查看函数体的前提下，明确知道这次调用会读取、写入还是重分配哪些内存区域。如果某个方法只更新 `counters.right`，持有 `counters.left` 指针的调用方理应能在调用之后继续安全使用它。

本章构成 Flurry 渐进式契约模型的**第 1 阶段**：在指针和容器方法上阅读并编写日常的 `MemoryView` 抽象与 `where outcomes ...` 子句。后续你会在[第 20 章](20-building-an-allocator-aware-container.md)中结合自定义分配器容器继续运用 `outcomes`，并在[第 30 章](30-progressive-contracts-and-verified-code.md)深入完整的形式化 `verified` 证明。

## 什么是 `MemoryView`？

`MemoryView`（定义在 `verification` 中，并经 `verification.prelude` 默认导入）纯粹在**规格层**刻画一片存储区域。构造或组合 `MemoryView` 在运行时不产生任何内存读取，不给运行时类型增加任何字节开销，本身也不额外授予访问权限。

Flurry 通过后缀取视图原语构造具体视图：

| 表达式 | 指代的区域 |
|---|---|
| `place'cell` | 可寻址位置（局部变量、静态量、字段、数组元素）的单个存储槽 |
| `ptr'refcell` | `ptr: *T` 所指向的单个元素槽 |
| `ptr'refcell(i)` | 距 `ptr: *T` 偏移 `i: usize` 处的元素槽 |
| `ptr'refcell(begin..end)` | 从 `ptr: *T` 起始的半开连续元素区间 `[begin..end)` |
| `value'reach` | 通过 `value` 可达的所有外部存储区域（不含 `value` 自身槽位） |

注意，像 `(a + b)` 这样的纯右值临时表达式没有可寻址存储槽，因此 `(a + b)'cell` 会触发编译期错误。

## `AsCell` 默认视图规则

编写大多数指针契约时，无需手动反复书写 `'refcell`。只要表达式出现在期望 `MemoryView` 的位置——例如 `read(e)`、`write(e)`、`modify(e)`、`separated(a, b)` 或 `&e T`——编译器都会自动应用一步 `AsCell` 适配：

- **`*T`** 适配为 `ptr'refcell`（指向目标槽位，而非指针变量自身的槽位）。
- **`str`** 与 **`Slice<T>`** 适配为其底层字符或元素缓冲区。
- **`MemoryView`** 适配为自身。

按设计，**普通标量**（如 `u32`）和**拥有所有权的堆容器**（如 `Vec<T>` 与 `String`）都**不**实现 `AsCell`，编译器也不会静默回退到 `'cell`：

- 对于全局标量 `static var total: i32`，必须显式写 `total'cell`。
- 对于指针变量 `p: *i32`，`write(p)` 指写入所指的 `i32`（`p'refcell`），而 `write(p'cell)` 指修改保存指针地址本身的局部或静态槽位。
- 对于 `Vec<T>` 这类所有权容器，在 `*self` 方法中 `self` 类型为 `*Vec<T>`，适配后指代**描述符槽位**（`self'refcell`）；其堆上元素区域则通过具名 `spec fn` 视图（如 `self.buffer()` 或 `self.at_view(i)`）指明。

## 日常 `outcomes` 子句

`verification` prelude 以 `spec fn` 形式导出一组核心内存效果构造器：

| `spec fn` 效果 | 含义 |
|---|---|
| `read(v1, ...)` | 读取列出的 `MemoryView` 区域 |
| `write(v1, ...)` | 写入列出的 `MemoryView` 区域（同时作废重叠视图上的过时内容事实） |
| `modify(v1, ...)` | `read(v1, ...) and write(v1, ...)` 的简写 |
| `kill(v1, ...)` | 终结所列区域的代次生命周期（如重分配或释放） |
| `system()` | 产生外部可观察的宿主或 I/O 副作用 |

在 `where outcomes ...` 子句中用 `and` 组合多项效果。

### 字段级精度保留兄弟字段视图

由于 `struct` 的不同字段位于互不重叠的内存区域，声明字段级的 `outcomes` 足迹可以让调用方在跨公开函数调用后继续保留指向兄弟字段的指针：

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
    -- 合法：`counters.left` 与 `counters.right` 是互不重叠的结构体字段，
    -- `write(self.right)` 不会破坏 `left_ptr` 及其内容。
    left_ptr.*
}
```

如果 `reset_right` 粗粒度地声明了 `outcomes write(self)`，调用方就必须假设整个 `Counters` 结构体都可能被覆写，从而失去字段级精度。

### 可见性边界：私有推导与公开契约

与[第 09 章](09-pointers-aliasing-and-reachability.md)中的可达性限定符一致：

- **包内私有函数（`fn`）** 会由编译器根据函数体自动推导 `outcomes` 摘要。
- **公开函数（`pub fn`）** 与 `trait` 方法**不会**从函数体反推足迹；显式书写 `where outcomes ...` 能让内存契约跨模块边界保持清晰且符合语义化版本稳定要求。

## 分离性（`separated`）与半开区间

两个指针参数 `a: *i32` 和 `b: *i32` 默认允许互为别名。当函数要求两块区域互不重叠，或需要证明写入某槽位不会影响另一槽位时，使用 `verification.prelude` 提供的 `separated(view_a, view_b)` 与 `sub_view(child, parent)`：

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

有了 `requires separated(src, dst)` 后，调用方传入同一个结构体的两个不同字段（`counters.left`、`counters.right`）会依据结构体布局自动通过检查，而将 `x.ref` 同时传给两个参数则会在编译期被拒绝。

### 切片与数组中的不重叠子区间

半开区间 `[begin..end)` 非常适合描述切片切分或不同下标元素的独立更新：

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
    -- 因为 `first != second`，两个元素槽互不重叠，
    -- 写入 `second` 不会干扰 `values[first].*`。
    values[first].*
}
```

需要注意两条不能自动视为分离的边界：

- **`union`** 中不同名字的成员共享同一段字节，永远**不**满足 `separated`。
- 通用映射表中两个不同的键（`k1 != k2`）不会自动证明槽位分离，除非容器显式提供相应证明。

## 为容器编写 `spec fn` 视图

容器通过暴露 `spec fn` 视图方法，将栈上的描述符字段（`raw_addr`、`raw_len`、`raw_cap`）与堆上的元素缓冲区清晰分离。下面是 `std.collections.Vec`（[`library/std/collections/vec.fl`](../../../library/std/collections/vec.fl)）采用的典型写法：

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
        -- 仅读取描述符字段（`read(self)`），并只写入下标 `idx` 处的元素。
        let slot = self.data.*.padding_add(idx);
        slot.* = value;
    }
}
```

在 `RingSlice` 的定义模块内部，验证器会展开 `self.storage()` 和 `self.byte_at(idx)` 来校验实现。而在模块外部，调用方只需将 `buf.storage()` 和 `buf.byte_at(idx)` 视为受公开契约约束的抽象视图——日后重构私有字段也不会破坏下游调用者。

### 入口快照语义

所有 `requires` 与 `outcomes` 子句均在函数体执行前的**入口快照（entry snapshot）**下求值：

- 如果方法声明写入 `self.at_view(self.length())`，它指代的是*入口时刻*长度对应的槽位，而非调用结束递增后的新长度。
- 缓冲区重分配会触发 `kill(self.buffer())`，终结旧代次。重分配前捕获的视图仍绑定在已终结的旧代次上，即使分配器恰好复用了相同的物理地址，后续读取也会被拒绝。

### 外部与堆操作的粗粒度来源根

当函数执行一般堆分配或操作系统 I/O 时，`verification` 提供一组粗粒度上界来源根——`.constant`、`.global`、`.immortal`、`.heap`、`.local`、`.tls`、`.external`——并在 [`library/verification/memory.fl`](../../../library/verification/memory.fl) 中封装了 `heap_effect()`、`io_effect()` 等复用辅助函数：

```flurry
-- 摘自 `library/verification/memory.fl`：
-- pub spec fn heap_effect() -> MemoryEffect {
--     read(.heap) and write(.heap) and kill(.heap) and system()
-- }
```

在日常 `safe` 代码中，只有在编写底层容器或 FFI / I/O 封装时才需要接触粗粒度来源根；绝大多数业务函数只需对指针参数和容器视图使用 `read(...)`、`write(...)` 与 `modify(...)`。

## 小结

- `MemoryView` 在规格层以零运行时开销刻画存储区域，由 `'cell`、`'refcell`、`'refcell(i)` 与 `'refcell(begin..end)` 构造。
- `AsCell` 会自动将 `*T`、`str` 和 `Slice<T>` 适配到其目标存储，而标量和所有权容器（`Vec`、`String`）必须显式使用 `'cell` 或具名 `spec fn` 视图（如 `self.buffer()`、`self.at_view(i)`）。
- 日常 `where outcomes ...` 子句用 `and` 组合 `read`、`write`、`modify` 和 `kill`；字段级与区间级视图使调用方能够跨公开调用安全保留不重叠指针。
- 当两个指针或区间必须互不重叠时，使用 `separated(a, b)` 显式声明。
- `outcomes` 与 `requires` 始终在函数入口快照下求值；更完整的后置条件（`ensures`）与 `verified fn` 形式化证明将在[第 30 章](30-progressive-contracts-and-verified-code.md)基于同一套视图展开。

---

**上一章：** [09. 指针、顺序别名与可达性追踪](09-pointers-aliasing-and-reachability.md) · **目录：** [教程首页](README.md) · **下一章：** [11. 运行时纯度阶梯与 pure fn](11-runtime-purity-and-pure-functions.md)

**权威参考：**
- [内存视图](../docs/resource-management/memory-views.md)
- [内存效果](../docs/resource-management/memory-effects.md)
- [契约、推导与验证](../docs/resource-management/contracts-and-verification.md)
- [`library/verification/memory.fl`](../../../library/verification/memory.fl)
- [`library/std/collections/vec.fl`](../../../library/std/collections/vec.fl)
