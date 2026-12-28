# 17. 偏特化、结构精度与一致性

**语言：** [English](../../../tutorial/17-specialization-and-coherence.md) · 简体中文

泛型库常常需要提供一个面向所有类型的统一接口——例如序列化器、网络编解码器或克隆桥接——同时为字节切片、定宽整数等具体结构提供更高效或更紧凑的实现。与此同时，开放的包生态必须阻止两个互不相关的包为同一类型注册相互冲突的实现。

Flurry 将这两项需求统一在三套机制之下：**结构精度（structural specificity）**（确定性地为重叠特化排序）、**包归属与一致性（coherence）**（保证跨包实现唯一无歧义）以及**健全的负约束**（无需依赖脆弱的开放世界假设即可排除某个 trait）。

## 基于结构精度的偏特化

假设有一个协议编解码器 `Encode`，它可以逐元素编码任意 `Buffer<T>`，同时为 `Buffer<u8>` 特化出单趟拷贝原始字节的快速路径：

```flurry
trait Encode {
    fn encode_tag(*self) -> str;
}

struct Buffer
where
    T,
{
    len: usize,
}

-- 面向任意类型 `T` 的通用回退（结构精度 0）。
impl Encode for T
where
    T,
{
    fn encode_tag(*self) -> str { "generic" }
}

-- 面向任意 `Buffer<T>` 的结构偏特化（结构精度 1）。
impl Encode for Buffer<T>
where
    T,
{
    fn encode_tag(*self) -> str { "buffer_loop" }
}

-- 面向 `Buffer<u8>` 的具体快速路径（结构精度 2）。
impl Encode for Buffer<u8> {
    fn encode_tag(*self) -> str { "raw_bytes_fast_path" }
}

test encode_specialization {
    let raw = Buffer<u8> { len: 64 }
    let ints = Buffer<u32> { len: 16 }
    let scalar: u32 = 7;

    println("{}", raw.encode_tag());    -- "raw_bytes_fast_path"
    println("{}", ints.encode_tag());   -- "buffer_loop"
    println("{}", scalar.encode_tag()); -- "generic"
}
```

Flurry 从不依赖源码声明顺序、导入顺序或手动优先级数字来决定胜者。它通过对归一化后的实现头执行逐层统一展开来计算**结构精度**——一旦当前前沿上任意一个同层位置遇到开放类型参数（下表记作 `◇`），展开即停止：

| 实现头 | 结构键 | 结构精度 | 原因 |
|---|---|---:|---|
| `T` | `◇` | 0 | 深度 0 即遇到开放参数 |
| `Buffer<T>` | `Buffer<◇>` | 1 | 具体构造子 `Buffer`，子位置 `T` 开放 |
| `Buffer<u8>` | `Buffer<u8>` | 2 | 具体构造子 `Buffer` 与具体叶子 `u8` |
| `Pair<Buffer<T>, U>` | `Pair<◇, ◇>` | 1 | 同层 `U` 在深度 1 开放，封顶了整棵头的展开深度 |
| `Pair<Buffer<T>, u32>` | `Pair<Buffer<◇>, u32>` | 2 | 右侧具体叶子 `u32` 允许深度 2 展开 `Buffer<◇>` |

### 结构精度与 `requires` 适用性

两条规则确保特化行为完全可预测：

1. **结构精度决定排序；`requires` 只过滤适用性。** 添加更多约束（例如 `where T :- Copy + Eq`）或重复出现同一类型变量（`Pair<T, T>`）从不提高实现的结构精度。
2. **同精度重叠即冲突；互斥实现头可共存。** 处于同一结构精度的两份实现，只有当它们的完整实现头或约束的交集为空时才允许共存。

```flurry
trait Classify {
    fn kind(*self) -> u32;
}

struct Pair
where
    A, B,
{
    first: A,
    second: B,
}

-- 编译期错误（一致性冲突）：
-- `Pair<T, T>` 与 `Pair<A, B>` 的结构键均为 `Pair<◇, ◇>`（结构精度 1），
-- 且两者同时适用于 `Pair<i32, i32>`。重复 `T` 只增加了等式约束，不增加结构深度。
-- impl Classify for Pair<T, T> where T { fn kind(*self) -> u32 { 1 } }
-- impl Classify for Pair<A, B> where A, B { fn kind(*self) -> u32 { 2 } }
```

相反，`impl Classify for Pair<Buffer<u8>, U> where U` 与 `impl Classify for Pair<Buffer<bool>, U> where U` 虽然都停在结构键 `Pair<◇, ◇>`（结构精度 1），但完整实现头可证明彼此互斥（`u8 != bool`），因此能够安全共存。

### 未决候选与 `final` 关联类型

在泛型函数 `fn inspect(buf: *Buffer<U>) where U` 内部，编译器虽然看到 `Buffer<U>` 匹配 `Buffer<T>`（结构精度 1），但更高精度的 `Buffer<u8>`（结构精度 2）仍处于**未决（Pending）**状态，因为 `U` 后续仍可能被实例化为 `u8`。只要还有更高精度的候选处于未决状态，Flurry 绝不会提前提交低精度候选，而是等到 `U` 实例化后再敲定最终分派。

这条机制同样保护关联类型免受特化不健全问题的影响：

```flurry
trait WireRepr {
    assoc Word: Type;
}

impl WireRepr for Buffer<T>
where
    T,
{
    -- 可覆盖：在面向 `Buffer<U>` 的泛型代码中，`Buffer<U>.as(WireRepr).Word`
    -- 保持抽象，不会过早归约为 `u64`。
    assoc Word: Type = u64;
}

impl WireRepr for Buffer<u8> {
    assoc Word: Type = u8;
}
```

因为 `Buffer<u8>` 将 `Word` 覆写为 `u8`，对 `U` 参数化的泛型代码不能假定 `Buffer<U>.as(WireRepr).Word == u64`——除非通用实现显式用 `final assoc Word: Type = u64;` 将其封死（此后特化便不得再修改 `Word`）。同理，多态调用方只依赖 `trait` 自身声明的契约，绝不依赖从可覆盖回退实现体中偶然推断出的隐式纯度或内存摘要。

## 包归属（孤儿规则）与一致性

每个 `struct`、`enum`、`union`、`newtype` 和 `trait` 都归属于唯一的**定义包**：

- 固有 `impl Subject` 块只能写在 `Subject` 自己的定义包中。
- `impl Trait for Subject` 始终允许写在 `Trait` 的定义包中。
- 当 `Trait` 属于**外部包**时，Flurry 执行**有序本地身份规则**：先遍历归一化后的**主体类型**，再按**从左到右**（从外到内）的顺序遍历 **trait 实参**；遍历必须在遇到任何可自由替换的类型参数**之前**，命中一个归当前包所有的名义类型。

假设 `Label`、`Convert<Target>` 和 `Pair<A, B>` 均来自外部包，而 `Local` 定义在当前包中：

| 实现头 | 从左到右遍历序列 | 判定结果 | 原因 |
|---|---|---|---|
| `impl Label for Local<T> where T` | `Local`（本地） | 通过 | 立即命中本地头，内部允许开放参数 `T` |
| `impl Label for Pair<Local, T> where T` | `Pair` -> `Local`（本地） -> `T` | 通过 | 在开放参数 `T` 之前命中了 `Local` |
| `impl Label for Pair<T, Local> where T` | `Pair` -> `T`（开放） | 拒绝 | 开放参数 `T` 出现在 `Local` 之前 |
| `impl Convert<Local> for u32` | `u32` -> 实参 1：`Local`（本地） | 通过 | 具体主体不含开放参数，实参命中 `Local` |
| `impl Convert<Local> for T where T` | `T`（开放） | 拒绝 | 先检查主体再检查 trait 实参 |
| `impl Label for T where T, requires T == Local` | `T`（开放） | 拒绝 | `requires` 等式无法补救开放的实现头 |

实际开发中需牢记两条边界：

- **`typealias` 与 `newtype`**：`typealias` 保留底层外部类型的原始身份，不授予包归属权。若要为外部类型适配外部 trait，应定义本地 `newtype LocalWord = u32;`，为 `LocalWord` 实现该 trait，再通过 `word.as(LocalWord)` 显式转换视角。
- **用 `impl use` 模块化挂载**：在同一个包内部，你可以把不带 `pub` 的包私有具名实现（`impl:gauge_reading Reading for Gauge`）放到子模块中，再于模块作用域或 `Gauge` 定义体内写 `impl use detail.gauge_reading;` 将其升级为规范实现。挂载后它参与完整的一致性检查，不能重复挂载，也不能通过 `.as(gauge_reading)` 调用。

## 负约束与 `impl not`

正向 trait 约束使用 `:-`（`where T :- Eq`）。负约束作为布尔类型命题写在 `requires` 中：

```flurry
where
    T,
    requires not (T :- Restricted),
```

Flurry **禁止开放世界下的失败即否定（negation-as-failure）**：仅仅没有找到 `impl Restricted for T` 绝不构成 `not (T :- Restricted)` 的证明，因为其他包完全可能在之后合法地补充这份实现。否定证据只能来自三类在开放世界下保持稳定的来源：

1. **显式负实现（`impl not`）**：`impl not Send for LocalCell<T> where T {}` 遵循与正向 `impl` 完全相同的孤儿归属规则，并且严禁与**任意结构精度**下的**任何正向 `impl`** 重叠。下游包无法伪造 `unsafe impl Send for LocalCell<MyData> {}`，哪怕 `LocalCell<MyData>` 结构精度更高也不行。
2. **本地闭合对（closed local orphan pair）**：当当前包同时拥有 `T` 与 `C` 两者的定义包归属时，任何下游包都无法补充 `impl C for T`；因此只要当前包内没有正向 `impl C for T`，`not (T :- C)` 即健全成立。
3. **语言内建排除**：包括 `Linear` 与 `Copy` 互斥、闭包类型禁止作为用户 `impl` 主体，以及标准库为 `*T`、`Rc<T>`、`MutexGuard<T>`、`Continuation` 和 `Slice<T>` 声明的 `impl not Send` / `impl not Sync`。

```flurry
-- 在定义包中：
pub unsafe trait Send {}

pub struct RawHandle
where
    T,
{
    addr: usize,
}

-- 永久禁止 `RawHandle<T>` 的所有实例化实现 `Send`，
-- 阻断下游任何更高精度的正向 `impl`。
impl not Send for RawHandle<T>
where
    T,
{}
```

## 小结

- **结构精度**按统一深度的归一化实现头结构为重叠实现排序；`requires` 子句和重复类型变量只影响适用性。
- **可覆盖特化**使非 `final` 关联类型保持抽象，并在最终具体选定之前向泛型调用方隔离实现体摘要。
- **孤儿规则**先检查归一化主体，再从左到右检查 trait 实参，要求在任何开放类型参数之前命中本地名义身份（`newtype` 创造新身份，`typealias` 不会）。
- **负约束（`requires not (T :- Tr)`）** 必须具备开放世界稳定的证据：显式 `impl not`、本地闭合对或语言内建排除。

---

- **上一章：** [16. Trait、实现与 derive](16-traits-impls-and-derivation.md)
- **目录：** [教程目录](README.md)
- **下一章：** [18. 闭包、高阶函数与动态接口 dyn](18-closures-higher-order-functions-and-dyn.md)
- **权威文档：** [实现选择与结构索引](../docs/traits/implementation-resolution.md) · [包归属与实现一致性](../docs/traits/coherence.md)
