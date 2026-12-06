# Flurry 演进手记 (069)：连元组都是一个类型函数——深入 `Tuple` 与变参 Normal-Form 头

在上一篇中，我们揭示了 Flurry 最核心的一条类型论规则：**`pure comptime fn Name<...> -> Type` 拥有 Normal-Form Head（正规形式头部），它的尖括号应用本身就是一个保留头与实参的终态类型，绝不展开函数体。**

就在你以为这只是用来造 `Tensor<T, ...>` 或自定义泛型容器的机制时，你翻开了 Flurry 的 `builtin` 核心库定义，突然看到了这样一行让你瞳孔地震的常量类型签名：

```text
Tuple : pure comptime fn<...Es: meta.List<Type>> -> Type
```

等等——**连元组（`Tuple`）都不是编译器写死的特殊语法糖，而是一个在 `builtin` 中通过集中绑定导出的普通变参 Normal-Form 类型函数？**

在我们的边缘端神经网络推理引擎中，非但张量的维度是变长的，模型的输入和输出也经常是**多分支异构元组（Multi-Input / Multi-Output Tuple）**：
- 一个目标检测头同时输出 `Tuple<Tensor<f32, 80>, Tensor<f32, 4>>`（类别概率 + 边界框回归）；
- 一个流水线串联器 `Pipeline` 需要把前一个算子的输出元组 `Tuple<.Es = outs>`，严丝合缝地拼接到下一个算子的输入参数列表里；
- 我们甚至希望在编译期写一个类型级函数，把多个异构类型组合成一个新元组类型。

如果在传统语言里，元组 `(A, B)`、`Tuple<A, B, C>` 是硬编码在语法解析器里的不同特种怪物，想对元组的元素列表做编程，你就得写 `Tuple1`、`Tuple2`……一直宏展开到 `Tuple16`。
今天，我们就来看看 Flurry 是如何用 `Tuple: pure comptime fn<...Es: meta.List<Type>> -> Type` 这一套完全通用的变参 Normal-Form 机制，把“异构元组”统一进 2LTT 类型计算体系的。

---

## 传统语言里的“元组特种兵”困境

假设我们在设计神经网络的算子组合器（Layer Combinator）。
有的层输出 2 个张量，有的层输出 3 个张量，有的残差块甚至要把前向特征与旁路特征打包成任意长度的元组：

```flurry
-- 💭 传统语言思维下的 传统困境：
-- 如果元组不是统一的类型列表函数，我们怎么表示“任意个类型组成的元组”？
struct LayerOutput2 where A, B {
    first: A,
    second: B,
}

struct LayerOutput3 where A, B, C {
    first: A,
    second: B,
    third: C,
}
```

如果元组在语言底层是按固定槽位硬编码的：
1. 你没法写一个统一的容器去接受“任意元素类型列表 `meta.List<Type>`”并生成对应的元组类型；
2. 当你想在编译期把两个输出类型列表 `[Tensor<f32, 4>, Tensor<f32, 8>]` 和 `[bool]` 拼成一个三元组类型时，你根本无从下手；
3. 更糟的是，有些语言为了支持元组计算，把元组直接当成匿名结构列表（Structural List）展开，导致自定义包装类型和原始元组混作一谈，丢失了 Normal-Form 头部身份。

---

## 揭秘 `Tuple` 的真实签名——变参收集与 Normal-Form 头

在 Flurry 中，元组类型没有特设的语言后门。它在 `builtin` 核心库中通过具名绑定提供，类型签名为：

```text
Tuple : pure comptime fn<...Es: meta.List<Type>> -> Type
```

（注意：`Tuple` 不需要也不应当用递归源码函数体来伪造定义；它在 `builtin` 的集中绑定层导出后，与用户自定义的 Normal-Form 类型函数遵循**完全相同**的解析、绑定、参数收集与类型身份规则。）

让我们把这行签名拆开来细品它的每一处设计：

1. **`pure comptime fn<...> -> Type`**：
   说明 `Tuple` 是一个返回 `Type` 的纯编译期 Normal-Form 头。根据我们在第 068 篇学到的规则，`Tuple` 本身保留自己的 **Normal-Form Head（正规形式头部）**，绝不展开。
2. **`<...Es: meta.List<Type>>`**：
   这里的 `...Es` 是位于 `<>` 中的**变参子句参数（Variadic Clause Parameter）**，按普通 comptime 值规则接收 `meta.List<Type>`——`meta.List<Type>` 并不享有任何特殊参数槽位或特例规则。当你写下 `Tuple<i32, bool>` 时，编译器会把尖括号里的多个类型实参 `i32, bool` 自动收集为一个编译期的类型列表值 `[i32, bool]`，绑定给参数 `Es`。

```
+-------------------------------------------------------------------------+
|  当你写下 Tuple<i32, bool> 时发生了什么？                      |
|                                                                         |
|  源码调用写法：                                                         |
|      Tuple<i32, bool>                                                   |
|            │     │                                                      |
|            └──┬──┘  变参子句参数 ...Es 自动收集为 meta.List<Type>       |
|               ▼                                                         |
|  Normal-Form 类型值（U1 宇宙中的终态表示）：                            |
|  +-------------------------------------------------------------------+  |
|  | Head: Tuple                                                       |  |
|  | Args: ( Es = [i32, bool] : meta.List<Type> )                      |  |
|  +-------------------------------------------------------------------+  |
|                                                                         |
|  • 空元组：Tuple<>   ===>  Head: Tuple, Args: ( Es = [] )               |
|  • 单元组：Tuple<u8> ===>  Head: Tuple, Args: ( Es = [u8] )             |
|  • 二元组：Tuple<i32, bool> ===> Head: Tuple, Args: ( Es = [i32, bool] )|
+-------------------------------------------------------------------------+
```

> **💡 核心心智模型：Normal-Form 身份与内部结构视图的分离**
> 也许你会问：“既然 `Tuple` 是一个不展开函数体的 Normal-Form 头，那为什么我还能对 `Tuple<i32, bool>` 的值做解构（`let (a, b) = pair;`）和静态遍历（`'tuple_enumerate` / `'tuple_indexed`），编译器也知道它的内存布局？”
>
> 答案是：**类型身份（Type Identity）与结构视图（Structural View）各司其职。**
> - 在**类型等价判断与 trait 匹配**时，`Tuple<i32, bool>` 的身份严格由它的 Normal-Form 头 `Tuple` 和规范化参数 `[i32, bool]` 决定；它绝不坍缩成某个无头的匿名结构。
> - 在**元素访问、模式解构与内存布局计算**时，编译器会查询 `Tuple<[i32, bool]>` 对应的内部结构元素视图，但这个内部视图**不会替代** `Tuple` 作为 Normal-Form 头的通用绑定与类型身份规则。

正因为 `Tuple` 遵守严格的 Normal-Form 头部等价规则，先看合法的元组构造与模式解构：

```flurry
fn accept_pair(pair: Tuple<i32, bool>) -> i32 {
    let (first, _) = pair;
    first
}

test {
    let ok_pair: Tuple<i32, bool> = (42, true);
    let n = accept_pair(ok_pair);
    assumes n == 42;
}
```

如果把元素顺序调换，传入 `Tuple<bool, i32>`，编译器会直接拒绝：

```flurry
fn accept_pair(pair: Tuple<i32, bool>) -> i32 {
    let (first, _) = pair;
    first
}

fn bad_tuple_identity() {
    let wrong_order: Tuple<bool, i32> = (true, 42);
    -- ❌ 编译期直接报错。
    -- 期望类型：Tuple<[i32, bool]>
    -- 实际类型：Tuple<[bool, i32]>
    -- 规范化参数列表 [i32, bool] 与 [bool, i32] 在第 0 个元素处不等价。
    let _ = accept_pair(wrong_order);
}
```

---

## 具名赋值 `.Es = elements`、列表展开 `...elements` 与自定义变参头

既然 `Tuple` 的签名接收一个普通的 `Es: meta.List<Type>`，那当我们在编译期操纵类型列表时，有两条最核心的实战用法：
1. **已有完整 `meta.List<Type>` 时，优先使用具名赋值 `Tuple<.Es = elements>`**，不必先把现成列表用 `...elements` 拆散再重新收集一遍；
2. **需要把前置元素与剩余列表拼接时（例如 `Tuple<A, ...elements>`）**，再使用 `...elements` 展开语义，并且我们自己也能定义同样接收 `...elements: meta.List<Type>` 的变参 Normal-Form 类型构造器。

让我们在神经网络流水线里亲手试试看：

```flurry
-- 1. 已有完整类型列表 elements 时，优先具名赋值 Tuple<.Es = elements>！
pure comptime fn WithFlagTuple(T: Type) -> Type {
    let elements: meta.List<Type> = [T, bool];
    -- 直接把完整列表绑定给命名变参参数 .Es，其规范化结果等价于 Tuple<T, bool>
    Tuple<.Es = elements>
}

-- 2. 自定义带变参类型列表的 Normal-Form 类型构造器。
-- 这里需要把固定主输出 A 与任意个辅助输出 ...elements 拼到一起，适合使用 ... 展开。
pure comptime fn MultiHeadPack<A, ...elements: meta.List<Type>> -> Type {
    Tuple<A, ...elements>
}

typealias FlaggedI32 = WithFlagTuple(i32);

test {
    let sample: FlaggedI32 = (7, true);
    let (v, ok) = sample;
    assumes v == 7 and ok;
}
```

让我们看看当我们在代码中使用 `MultiHeadPack` 时，Normal-Form 的参数收集是怎么工作的：

```flurry
pure comptime fn MultiHeadPack<A, ...elements: meta.List<Type>> -> Type {
    Tuple<A, ...elements>
}

-- 调用时：第一个类型参数绑定给 A，后续所有类型参数自动收集进 elements: meta.List<Type>。
-- MultiHeadPack<f32, u32, bool>
-- 规范化为：
--   Head: MultiHeadPack
--   Args: ( A = f32, elements = [u32, bool] )
typealias DetectionHead = MultiHeadPack<f32, u32, bool>;

const HEAD_SELF_EQ: bool = DetectionHead == MultiHeadPack<f32, u32, bool>;

test {
    assumes HEAD_SELF_EQ;
}
```

甚至，变参子句参数还可以和编译期值参数、可选默认参数组合在一起。比如：

```flurry
-- T 是类型参数，value 是编译期值参数，.copy 是带默认值的可选子句参数，
-- 最后的 ...elements 收集剩余的所有类型参数。
pure comptime fn CopiedPack<
    T,
    value: T,
    .copy: T = value,
    ...elements: meta.List<Type>> -> Type {
    Tuple<T, ...elements>
}

typealias PackedSample = CopiedPack<i32, 4, u8, bool>;
```

当你写下 `CopiedPack<i32, 4, u8, bool>` 时，编译器在规范化阶段就会精准完成匹配：
- `T = i32`
- `value = 4`
- `.copy` 未显式指定，自动填入默认值 `4`
- 剩余的 `u8, bool` 全部收集进变参列表 `elements = [u8, bool]`。

---

## 关键辨析：`[T, bool]`（类型列表）与 `(T, bool)`（类型元组）千万别混

初学者在写 $U_1$ 编译期类型计算时，最容易犯的一个错误就是混淆方括号 `[T, bool]` 和圆括号 `(T, bool)`：

```
+-------------------------------------------------------------------------+
|  方括号列表 vs 圆括号元组 vs Tuple<...> 类型                   |
|                                                                         |
|  1. [i32, bool]                                                         |
|     • 它是：编译期列表值（元素都是 Type）                               |
|     • 它的类型是：meta.List<Type>                                       |
|     • 用途：优先通过 Tuple<.Es = list> 具名传入，或在拼接时用 ...list    |
|                                                                         |
|  2. (i32, bool)                                                         |
|     • 它是：两个 Type 值组成的二元组值（Value Tuple of Types）          |
|     • 它的类型是：Tuple<Type, Type>                                     |
|     • 注意：它本身是一个装了两个 Type 的元组值，不是描述运行时 (1, true)|
|             的那个类型                                                  |
|                                                                         |
|  3. Tuple<i32, bool>                                                    |
|     • 它是：Normal-Form 类型值（用来标注运行时变量 `let x: Tuple<...>`）|
|     • 它的类型是：Type                                                  |
|     • 运行时值 `(42, true)` 的类型正是 `Tuple<i32, bool>`               |
+-------------------------------------------------------------------------+
```

来看一个编译器静态拦截的负例：

```flurry
pure comptime fn BadTupleReturn(T: Type) -> Type {
    -- ❌ 编译期直接报错。
    -- (T, bool) 是把两个 Type 值装进了一个二元组里，所以 (T, bool) 的类型是 Tuple<Type, Type>，
    -- 而非 Type。函数签名要求返回 Type。
    (T, bool)
}
```

而正确构造 `Type` 的写法是调用 `Tuple<T, bool>`：

```flurry
pure comptime fn GoodTupleReturn(T: Type) -> Type {
    -- ✅ 正确。Tuple<T, bool> 调用了 Tuple，返回的类型值本身属于 Type。
    Tuple<T, bool>
}

typealias GoodPair = GoodTupleReturn(i32);

test {
    let pair: GoodPair = (10, true);
    let (n, flag) = pair;
    assumes n == 10 and flag;
}
```

> **🔍 语法小贴士：`Tuple` 的三条核心原则**
> 1. **统一绑定与签名**：`Tuple` 的类型为 `pure comptime fn<...Es: meta.List<Type>> -> Type`，所有元组类型都是对这个 Normal-Form 头的通用应用，无任何特设编译器规则。
> 2. **具名赋值优先于展开**：已有完整 `meta.List<Type>` 时优先写 `Tuple<.Es = list>`；需要逐项拼接（如 `Tuple<A, ...list>`）时再使用 `...list` 展开。
> 3. **值与类型区分**：运行时元组值用圆括号 `(42, true)` 构造，它的类型是 `Tuple<i32, bool>`；而在编译期写 `(i32, bool)` 得到的是类型为 `Tuple<Type, Type>` 的编译期二元组，禁止直接当成 `Type` 返回。

---

## 本篇小结

| 维度 | 核心设计 | 工程价值 |
| :--- | :--- | :--- |
| **`Tuple` 的本质** | `builtin` 导出的 Normal-Form 头，类型为 `pure comptime fn<...Es: meta.List<Type>> -> Type` | 无需为不同长度的元组硬编码语法特例，所有元组的类型语义完全统一 |
| **变参子句收集 `...Es`** | 将 `<A, B, C>` 中的变长类型实参自动收集为普通的 `meta.List<Type>`（`[A, B, C]`） | 支持在编译期用列表操作处理异构元组元素类型，并优先用 `.Es = list` 具名传递 |
| **Normal-Form 身份保持** | `Tuple` 始终保持 Normal-Form 头身份，内部结构视图仅服务于解构、遍历与布局 | 既保留了元组的操作便利性，又完好保留了 Normal-Form 类型等价系统的严密性 |
| **自定义变参类型构造器** | 开发者也可定义带 `...Es: meta.List<Type>` 的 `pure comptime fn ... -> Type` | 轻松构建多输入/多输出神经网络算子包、异构管道等高级泛型抽象 |

---

### 下一篇预告

在刚才的代码里，你一定注意到了一个有趣的细节：
- 当我们定义返回类型的函数 `MultiHeadPack<A, ...Es: meta.List<Type>>` 时，类型参数写在了名字后面的 `<...>` 里；
- 但在前几篇我们写普通函数或 `struct` 时，类型参数和维度参数却常常写在右边的 **`where` 子句**里，比如 `fn dot(a: Tensor<T, n>, b: Tensor<T, n>) -> T where T, n: usize`。

为什么 Flurry 鼓励把普通函数的类型参数、编译期值参数、trait 约束、甚至可选默认类型参数统统写进 `where` 子句？
在 `where T :- Copy, n: usize, .Acc: Type = T, requires n > 0usize` 这样一行子句里，各个参数之间到底按照什么**阶段依赖顺序（Stage Dependency Order）**来求值和推导？

下一篇 **`070-where-clauses-and-parameter-stage-dependencies.md`**，我们将拆解 Flurry 颇具特色的 `where` 子句体系与参数阶段依赖图。
