# Flurry 演进手记 (076)：在编译期透视任何类型的骨骼——Type.size_of、结构反射与内存布局查询

在上一回（075）中，我们用 `comptime { ... }` 块、`inline if` 与 `inline for`（配合 `'tuple_enumerate` 与 `'tuple_indexed`）在编译期摊平了分支与循环，将异构元组遍历无缝织入了张量算子。

现在，我们的张量引擎来到了与硬件零拷贝 DMA（Direct Memory Access）控制器的交界处。DMA 控制器可不懂什么高雅的 `Type` 或 `SamplePair`——它只认冷酷的物理事实：
1. 一个数据元素的底层存储究竟占多少字节（`size_of`）？
2. 某个结构体或枚举的底层编码长什么样（`repr_of`）？
3. 当我们为一个张量元素挂上链表指针或动态切片视图时，哪些类型的大小在编译期是确定的，哪些又依赖于运行期信息？

如果像 C/C++ 那样混用宏和手写 `sizeof` 偏移计算，非但容易在跨平台时踩中对齐（Alignment）与字段重排的暗坑，还会破坏类型身份的边界。今天，我们就来揭开 Flurry **结构反射（Structural Reflection）与内存布局查询（Layout Queries）** 的面纱，看看如何在 `U_1` 编译期宇宙里安全、精确地透视任何类型的骨骼。

---

## 一、 问题背景与设计思路：为什么禁止将“类型结构”和“物理字节”混为一谈？

在设计张量 DMA 缓冲描述符时，最容易犯的第一个直觉错误，就是假定“只要我知道一个 `struct` 有哪些字段，我就天然知道它在内存里占几个字节、字段按什么顺序排列”：

```flurry
-- ❌ 编译期直接报错：不能把类型级查询当成普通值方法去调用 `header.size_of()`
struct DmaHeader {
    flags: u8,
    payload_len: u32,
    tag: u8,
}

fn bad_dma_bytes(header: DmaHeader) -> usize {
    -- ❌ 问题 1：在值上写 header.size_of() 会被当作查找结构体成员/方法，
    --   与类型级布局查询的边界混为一谈，编译器直接拒绝。
    -- ❌ 问题 2：也不能硬编码 1 + 4 + 1 = 6，默认布局允许编译器为了对齐插入填充或重排字段。
    header.size_of()
}
```

### 1.1 为什么 Flurry 要把反射与布局分成两层观察能力？

在 Flurry 的类型系统中，编译期对一个类型的观察严格区分为两个层次：

```
+-------------------------------------------------------------------------+
|                   Flurry 编译期类型观察的两大层次                         |
+-------------------------------------------------------------------------+
|                                                                         |
|  第 1 层：结构观察 (Structural Observation)                              |
|  • 回答："这个类型由什么组成？身份是谁？"                                 |
|  • 包含：字段列表、枚举分支、变参元素、Type 相等性、Normal-Form 头        |
|  • 依赖：仅依赖类型定义本身，与目标机器（Target）指针字长无关              |
|                                                                         |
|  ------------------------ [ 物理具象化边界 ] ---------------------------  |
|                                                                         |
|  第 2 层：布局观察 (Layout Observation)                                  |
|  • 回答："落到具体硬件内存里占多少字节？怎么编码？"                       |
|  • 包含：Type.size_of(T)、对齐要求、字段物理偏移、Type.repr_of(T)         |
|  • 依赖：要求所有影响布局的参数已具体化，且依赖当前编译目标的布局配置     |
+-------------------------------------------------------------------------+
```

为什么要把这两层拆开？
- 当你写一个泛型元编程函数去遍历结构体字段生成序列化代码时，你只需要**第 1 层（结构观察）**——此时哪怕某些字段的具体目标平台大小还没定下来，结构逻辑依然完全成立。
- 只有当你真正向编译器提问 `Type.size_of(T)` 或 `Type.repr_of(T)` 时，才会跨越边界进入**第 2 层（布局观察）**。而且，除非你显式配置了底层布局属性（我们将在下一篇 `077` 详解），默认结构体布局**不承诺**按源码书写顺序排放字段。

---

## 二、 升级：`Type.size_of`、`Type.repr_of` 与 `value'type` 视图

为了让“类型级查询”与“运行期实例方法调用”在视觉和语义上泾渭分明，Flurry 规定：**布局与反射查询直接作为 `Type` 命名空间上的纯编译期函数来调用**，例如 `Type.size_of(T)` 与 `Type.repr_of(T)`。

那如果我们手里拿到的是一个变量或表达式 `value`，想查它所属类型的大小怎么办？用我们在第 005 回见过的值视图后缀——`value'type`。

让我们写出 `SamplePair` 的结构反射（`meta.struct_field_types`）与零开销布局查询（`Type.size_of`、`Type.repr_of`、`value'type`）：

```flurry
use std.prelude.*;

struct SamplePair {
    left: u32,
    right: u32,
}

const PAIR_SIZE: usize = Type.size_of(SamplePair);
const POINTER_SIZE: usize = Type.size_of(*SamplePair);
const WORD_SIZE: usize = Type.size_of(usize);

-- Type.repr_of(T) 返回结构化的编译期枚举 meta.TypeRepr（如 .standard / .byte_packed / .transparent(...)）
const PAIR_IS_STANDARD: bool = Type.repr_of(SamplePair) match {
    .standard => true,
    _ => false,
}

-- 第 1 层结构观察：meta.struct_field_types(T) 按声明顺序返回字段类型列表 meta.List<Type>
const PAIR_FIELDS: meta.List<Type> = meta.struct_field_types(SamplePair);
const FIRST_FIELD_IS_U32: bool = PAIR_FIELDS[0] == u32;

test {
    let pair = SamplePair { left: 4, right: 9 }

    -- 1. value'type 取出静态类型，与 SamplePair 完全相等
    const PAIR_TY_OK: bool = pair'type == SamplePair;
    assumes PAIR_TY_OK;

    -- 2. 直接通过 Type.size_of / Type.repr_of / meta.struct_field_types 观察布局与结构
    assumes PAIR_SIZE == 8;
    assumes POINTER_SIZE == WORD_SIZE;
    assumes PAIR_IS_STANDARD;
    assumes FIRST_FIELD_IS_U32;
    println("pair size={}, ptr size={}", PAIR_SIZE, POINTER_SIZE);
}
```

如果希望把“观察任意表达式类型的大小”封装成工具函数，规范（`docs/type/reflection-and-layout.md`）还支持用 `quote value: Any` 接住表达式而不消费运行时值：

```flurry
struct SamplePair {
    left: u32,
    right: u32,
}

-- 借助 quote 参数：只观察传入表达式的编译期语法/类型描述，不消费也不搬移运行期值。
pure comptime fn storage_bytes(quote value: Any) -> usize {
    Type.size_of(value'type)
}

fn describe_storage(pair: SamplePair) -> usize {
    const BYTES: usize = storage_bytes(pair);
    BYTES
}
```

> **🔍 语法小贴士：为什么 `storage_bytes` 要用 `quote value: Any`？**
> 回顾第 073 回，如果参数写成普通运行期参数 `value: T`，调用 `storage_bytes(pair)` 就会涉及到运行期值的传递或所有权移动；而写成 `quote value: Any` 时，`storage_bytes` 是一个 `pure comptime fn`，它在编译期接住 `pair` 的绑定描述，通过 `value'type` 提取出它的静态类型 `SamplePair`，直接算出 `8` 替换在调用点，运行期零开销。

---

## 三、 指针、递归结构与 `is_not_sized` 的真相

在构建张量计算图（Computation Graph）或链式 DMA 描述符（Scatter-Gather List）时，我们经常会写出包含自引用的结构体。这时候，初学者最容易对“什么结构能算出 `size_of`”产生困惑。

### 3.1 指针截断 vs 值内联死循环

为什么链表节点 `struct Link` 可以顺利算出 `Type.size_of(Link)`，而把指针去掉的 `struct InvalidLink` 却会被编译器当场拦下？

让我们画一张内存骨骼透视图：

```
  [ 合法：通过指针间接引用 (struct Link) ]
  +------------------+------------------+
  | value: u32 (4B)  | next: ?*Link (8B)| ---> 指针本身大小固定等于 usize。
  +------------------+------------------+      无需展开目标 Link 的大小即可封顶。

  [ 非法：按值直接内联自引用 (struct InvalidLink) ]
  +-------------------------------------+
  | next: InvalidLink                   |
  |   +---------------------------------+
  |   | next: InvalidLink               | ---> 俄罗斯套娃无穷无尽。
  |   |   +-----------------------------+      物理布局方程 Size(X) = Size(X) + ...
  |   |   | ...                         |      无有界解，编译期直接判定为非法布局环。
```

看代码中的正反对比：

```flurry
struct SamplePair {
    left: u32,
    right: u32,
}

struct Link {
    value: u32,
    next: ?*Link,
}

-- 指针的物理大小只取决于目标平台的地址宽度（与 usize 相同），不递归展开被指向类型
const PTR_EQUALS_WORD: bool = Type.size_of(*SamplePair) == Type.size_of(usize);
-- 因此包含 ?*Link 的结构体拥有完全确定的编译期大小
const LINK_GE_U32: bool = Type.size_of(Link) >= Type.size_of(u32);

test {
    assumes PTR_EQUALS_WORD;
    assumes LINK_GE_U32;
}
```

如果有人偶有疏忽漏写了 `*`，试图按值内联自身：

```flurry
-- ❌ 编译期直接报错：按值递归包含自身，形成无法收敛的非法物理布局环（Layout Cycle）
struct InvalidLink {
    next: InvalidLink,
}
```

### 3.2 `Type.predicates.is_not_sized(T)` 到底是什么意思？

在查阅 `Type.predicates` 时，你会看到一个谓词叫 `Type.predicates.is_not_sized(T)`。千万切勿按字面把它误解成“这个类型坏掉了”或者“编译器还没来得及算它的大小”。

> **💡 核心心智模型：`is_not_sized` = 大小依赖运行期信息**
> 在 Flurry 中，`Type.predicates.is_not_sized(T)` 的精确语义是：**该类型的完整物理大小取决于运行期值信息（Runtime Value Information），因此不存在单一的、与运行期实例无关的编译期常数大小**（例如长度由运行期变量决定的动态视图类型）。
> - 对于 `SamplePair`、`u32`、`*SamplePair`、`Link` 这类编译期大小固定的类型，`Type.predicates.is_not_sized(T)` 为 `false`。
> - 对于非法递归的 `InvalidLink`，它根本不是合法的类型定义，直接报错，而非返回 `is_not_sized == true`。

```flurry
struct SamplePair {
    left: u32,
    right: u32,
}

const PAIR_IS_SIZED: bool = not Type.predicates.is_not_sized(SamplePair);
const PTR_IS_SIZED: bool = not Type.predicates.is_not_sized(*SamplePair);

test {
    assumes PAIR_IS_SIZED;
    assumes PTR_IS_SIZED;
}
```

---

## 四、 进阶：名义类型身份、`typealias`、`newtype` 与纯类型工厂

当我们在张量引擎里用反射检查两个通道的类型是否相同时，必须搞清楚：**在 Flurry 的 `Type` 宇宙里，什么时候 `A == B` 为真？**

Flurry 对 `struct` / `enum` / `union` 采用严格的**名义类型身份（Nominal Type Identity）**，同时提供了三种迥然各异的类型复用与构造手段：

1. **`typealias`（透明别名）**：不创建新身份，也不改变布局。`CustomerId == UserId` 为 `true`。
2. **`newtype`（独立身份包装）**：复用底层物理表示（`Type.size_of` 与底层类型一致，`Type.repr_of` 返回 `TypeRepr.transparent(底层类型)`），但**创立全新的类型身份**。`ArchivedUserId != UserId`。
3. **`pure comptime fn` 类型工厂**：由于纯编译期函数具有确定性记忆化（Memoization），用**相同输入**调用同一个纯类型工厂，得到的 `Type` 具有**完全相同的类型身份**；用不同输入调用则产生不同类型。

下面我们把这三条核心规则放在一起验证：

```flurry
typealias UserId = u64;
typealias CustomerId = UserId;
newtype ArchivedUserId = UserId;

-- 即使两个 struct 的字段名和字段类型一模一样，每一次独立声明都会诞生新的名义身份
struct LeftRecord {
    id: UserId,
}

struct RightRecord {
    id: UserId,
}

-- 纯编译期类型工厂：返回一个新构造的 Pair 类型
pure comptime fn PairOf(T: Type) -> Type {
    struct Pair {
        first: T,
        second: T,
    }

    Pair
}

-- 1. typealias 完全透明
const ALIAS_TRANSPARENT: bool = UserId == u64 and CustomerId == UserId;

-- 2. newtype 物理大小与底层一致，Type.repr_of 为 .transparent(u64)，但类型身份独立
const NEWTYPE_SIZE_EQ: bool = Type.size_of(ArchivedUserId) == Type.size_of(UserId);
const NEWTYPE_IS_TRANSPARENT: bool = Type.repr_of(ArchivedUserId) match {
    .transparent(_) => true,
    _ => false,
}

-- 3. 两个独立声明的 struct 各自都是标准布局且物理大小相同，但名义类型身份彼此独立
const RECORDS_SAME_SIZE: bool = Type.size_of(LeftRecord) == Type.size_of(RightRecord);

-- 4. 纯类型工厂产出的类型同样支持直接做布局查询
const PAIR_U32_SIZE_OK: bool = Type.size_of(PairOf(u32)) == 8;

test {
    assumes ALIAS_TRANSPARENT;
    assumes NEWTYPE_SIZE_EQ and NEWTYPE_IS_TRANSPARENT;
    assumes RECORDS_SAME_SIZE;
    assumes PAIR_U32_SIZE_OK;
}
```

这套规则让我们在写张量 DMA 校验器时游刃有余：如果两个张量元素类型是 `ArchivedUserId` 和 `UserId`，类型检查器会阻止它们在业务层混用（`ArchivedUserId != UserId`），但底层 DMA 搬运引擎却可以通过 `Type.repr_of(ArchivedUserId)`（`.transparent(u64)`）和 `Type.size_of` 确认它们共享相同的 8 字节物理骨骼。

---

## 五、 本篇小结

| 观察工具 / 构造 | 所属层次 | 核心语义与契约 | 典型示例 |
| :--- | :--- | :--- | :--- |
| `value'type` | 结构观察 | 提取表达式或绑定的编译期静态类型，不消费运行期值 | `pair'type == SamplePair` |
| `meta.struct_field_types(T)` | 结构观察 | 按声明顺序返回结构体字段类型列表 `meta.List<Type>` | `meta.struct_field_types(SamplePair)` |
| `Type.size_of(T)` | 布局观察 | 查询类型 `T` 在当前目标下的字节大小（要求 `T` 大小编译期确定） | `Type.size_of(SamplePair) == 8` |
| `Type.repr_of(T)` | 布局观察 | 返回结构化的底层表示描述 `meta.TypeRepr`（`.standard`/`.byte_packed`/`.transparent(...)` 等） | `Type.repr_of(ArchivedUserId)` |
| `Type.predicates.is_not_sized(T)` | 布局观察 | 判断 `T` 的物理大小是否依赖运行期值信息（而非编译期常数） | `not Type.predicates.is_not_sized(u32)` |
| `typealias A = B` | 类型身份 | 透明别名，`A == B` 且共享一切结构与布局 | `CustomerId == UserId` |
| `newtype A = B` | 类型身份 | 创立新类型身份（`A != B`），但保留 `B` 的底层物理表示与大小 | `ArchivedUserId != UserId` |
| `pure comptime fn F(T: Type) -> Type` | 类型身份 | 纯类型工厂对相同输入复用同一类型身份，对不同输入返回不同身份 | `PairOf(u32)` |

---

## 六、 下一篇预告

既然默认情况下，编译器为了对齐性能**不承诺** `struct` 字段按源码顺序紧凑排列，那么当我们的张量 DMA 描述符必须严丝合缝地贴合硬件寄存器手册（要求紧凑无填充 `^attrs.packed.byte`、指定最小对齐 `^attrs.layout.align(8)`、或者指定 C ABI 调用约定 `^attrs.abi(.c)`）时，该怎么告诉编译器？

更进一步，在其他语言里，属性（Attribute，如 Rust 的 `#[repr(C)]` 或 C++ 的 `[[...]]`）往往是一套游离在类型系统之外的“特权宏语法”，既无法赋给变量，也很难用普通函数组合。如果**属性本身就是正经的编译期 `Object` 值**呢？

下一回 **《Flurry 演进手记 (077)：元数据也是正经的编译期对象——^expr 属性系统、.id expr 配置与 attrs 包》**，我们将用统一的 `^attrs.*`、`^expr` 与 `.id expr` 为 DMA 硬件描述符与用户自定义元数据构建类型安全的属性系统。
