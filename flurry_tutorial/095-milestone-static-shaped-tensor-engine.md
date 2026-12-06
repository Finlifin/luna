# Flurry 演进手记 (095)：第四卷里程碑：构建编译期形状安全的迷你张量引擎

> **阅读指南**：本篇是《Flurry 演进手记》第四卷（066–095）的阶段性综合实战。在前面的章节中，我们学习了 **编译期计算与类型系统（2LTT、一等类型值、Normal-Form 相等性、精化类型 `refines`、命题类型检查器 PTC、行类型、位向量视图与编译期展开）**。本篇将这些特性组合起来，实现一个静态形状张量示例（Static-Shaped Tensor Engine），并为第五卷（Trait、一致性与派生系统）做好铺垫。

---

## 一、 架构概览：2LTT、PTC 与 `inline for` 的协同

下面先梳理该静态形状张量示例的四个组成层次：

```text
┌──────────────────────────────────────────────────────────────────────────────┐
│                     迷你静态形状张量引擎 (Mini Tensor Engine)                │
├──────────────────────────────────────────────────────────────────────────────┤
│                                                                              │
│  1. 构建配置层 (094)                                                         │
│     const TRACE_SHAPES: bool = build.mode matches .debug;                    │
│     └─▶ 结合可选参数决定是否输出形状跟踪信息                                 │
│                                                                              │
│  2. 形状契约与 PTC 求解层 (077–087, 091–092)                                 │
│     • comptime predicate valid_shape(s)         ──▶ 禁止 d == 0 的退化轴     │
│     • comptime predicate broadcastable(s1, s2)  ──▶ 从右向左校验广播兼容性   │
│     • pure comptime fn broadcast_shape(s1, s2)  ──▶ 编译期计算输出张量形状   │
│     • pure comptime fn flat_element_count(s)    ──▶ 编译期计算底层缓冲区总长 │
│                                                                              │
│  3. 类型构造与分支收窄层 (066–076, 085–086, 090–091)                         │
│     • pure comptime fn Tensor<T, ...dims> -> Type                            │
│       ├─ dims 为空 [] ──▶ 退化为标量 T (Rank-0 等价)                         │
│       └─ dims 非空       ──▶ Normal-Form 结构体，内嵌 Array<T, total_len>      │
│     • Occurrence Typing + 类型模式 ──▶ 静态提取张量的阶数与形状              │
│                                                                              │
│  4. 步长预计算与展开层 (093)                                                 │
│     • row_major_strides(s) + broadcast_strides(s_src, s_dst)                 │
│     • inline for axis in 0 .. rank ──▶ 编译期展开多维寻址计算                │
└──────────────────────────────────────────────────────────────────────────────┘
```

---

## 二、 核心实现：组装迷你张量引擎

### 模块一：形状谓词、总元素数与广播形状推导

首先定义合法形状校验 `valid_shape`、计算底层一维连续数组长度的 `flat_element_count`，以及从右向左推导的广播函数 `broadcast_shape`：

```flurry
-- 078 & 091 篇：静态形状的每一根轴长度必须严格大于 0
pure comptime fn valid_shape(shape: meta.List<usize>) -> bool {
    var i: Integer = 0;
    let n = shape.length();
    while i < n {
        if shape[i] == 0 {
            return false;
        }
        i = i + 1;
    }
    true
}

-- 计算任意合法形状对应的底层一维连续存储总元素个数
pure comptime fn flat_element_count(shape: meta.List<usize>) -> usize {
    var total: usize = 1;
    var i: Integer = 0;
    let n = shape.length();
    while i < n {
        total = total * shape[i];
        i = i + 1;
    }
    total
}

-- 092 篇：单轴广播兼容性与广播结果维度
pure comptime fn axis_compatible(d1: usize, d2: usize) -> bool {
    d1 == d2 or d1 == 1 or d2 == 1
}

pure comptime fn broadcast_axis(d1: usize, d2: usize) -> usize {
    if d1 == 1 { d2 } else { d1 }
}

pure comptime fn broadcastable(
    s1: meta.List<usize>,
    s2: meta.List<usize>,
) -> bool {
    let r1 = s1.length();
    let r2 = s2.length();
    let common = if r1 < r2 { r1 } else { r2 }

    var offset: Integer = 1;
    while offset <= common {
        if not axis_compatible(s1[r1 - offset], s2[r2 - offset]) {
            return false;
        }
        offset = offset + 1;
    }
    true
}

pure comptime fn broadcast_shape(
    s1: meta.List<usize>,
    s2: meta.List<usize>,
) -> meta.List<usize> {
    let r1 = s1.length();
    let r2 = s2.length();
    let max_rank = if r1 > r2 { r1 } else { r2 }

    var out: meta.List<usize> = [];
    var idx: Integer = 0;
    while idx < max_rank {
        let offset = max_rank - idx;
        let d1 = if offset <= r1 { s1[r1 - offset] } else { 1 }
        let d2 = if offset <= r2 { s2[r2 - offset] } else { 1 }
        out.append(broadcast_axis(d1, d2));
        idx = idx + 1;
    }
    out
}

pure comptime fn verify_module_one() -> bool {
    valid_shape([2, 3])
        and not valid_shape([2, 0])
        and flat_element_count([2, 3]) == 6
        and broadcastable([256, 1, 64], [32, 64])
        and broadcast_shape([256, 1, 64], [32, 64]) == [256, 32, 64]
}

test {
    assumes verify_module_one();
}
```

### 模块二：`Tensor` 类型构造器、步长计算与类型模式提取

接下来写出 `row_major_strides`、底层定长存储 `TensorStorage<T, len>` 与 Normal-Form 类型构造器 `Tensor<T, ...dims>`：

```flurry
pure comptime fn flat_element_count(shape: meta.List<usize>) -> usize {
    var total: usize = 1;
    var i: Integer = 0;
    let n = shape.length();
    while i < n {
        total = total * shape[i];
        i = i + 1;
    }
    total
}

-- 093 篇：编译期预计算行优先连续步长
pure comptime fn row_major_strides(shape: meta.List<usize>) -> meta.List<usize> {
    let rank = shape.length();
    var strides: meta.List<usize> = [];
    var running: usize = 1;

    var rev_idx: Integer = 0;
    while rev_idx < rank {
        let axis = rank - 1 - rev_idx;
        strides.prepend(running);
        running = running * shape[axis];
        rev_idx = rev_idx + 1;
    }
    strides
}

struct TensorStorage
where
    T: Type,
    len: usize,
{
    data: Array<T, len>,
}

-- 071, 085 & 091 篇：Normal-Form 类型构造器与 Rank-0 标量退化
pure comptime fn Tensor<T: Type, ...dims: meta.List<usize>> -> Type {
    if dims.is_empty() {
        T
    } else {
        TensorStorage<T, flat_element_count(dims)>
    }
}

-- 083 篇：利用类型模式匹配提取底层 Array<f64, len> 的元素长度
pure comptime fn f64_buffer_len(T: Type) -> ?usize {
    T match {
        Array<'f64, len> => len,
        _ => null,
    }
}

pure comptime fn verify_module_two() -> bool {
    row_major_strides([2, 3]) == [3, 1]
        and Tensor<f64, 2, 3> == Tensor<f64, .dims = [2, 3]>
        and (f64_buffer_len(Array<f64, 6>) match { n? => n == 6, null => false })
}

test {
    assumes verify_module_two();
}
```

### 模块三：多维寻址展开与端到端测试

利用 `inline for` 与 `'tuple_indexed` 将二维坐标 `(row, col)` 的寻址在编译期展开为常量步长乘加，并完成端到端运行时验收测试：

```flurry
use std.prelude.*;

pure comptime fn valid_shape(shape: meta.List<usize>) -> bool {
    var i: Integer = 0;
    let n = shape.length();
    while i < n {
        if shape[i] == 0 {
            return false;
        }
        i = i + 1;
    }
    true
}

pure comptime fn flat_element_count(shape: meta.List<usize>) -> usize {
    var total: usize = 1;
    var i: Integer = 0;
    let n = shape.length();
    while i < n {
        total = total * shape[i];
        i = i + 1;
    }
    total
}

pure comptime fn axis_compatible(d1: usize, d2: usize) -> bool {
    d1 == d2 or d1 == 1 or d2 == 1
}

pure comptime fn broadcast_axis(d1: usize, d2: usize) -> usize {
    if d1 == 1 { d2 } else { d1 }
}

pure comptime fn broadcastable(s1: meta.List<usize>, s2: meta.List<usize>) -> bool {
    let r1 = s1.length();
    let r2 = s2.length();
    let common = if r1 < r2 { r1 } else { r2 }
    var offset: Integer = 1;
    while offset <= common {
        if not axis_compatible(s1[r1 - offset], s2[r2 - offset]) {
            return false;
        }
        offset = offset + 1;
    }
    true
}

pure comptime fn broadcast_shape(s1: meta.List<usize>, s2: meta.List<usize>) -> meta.List<usize> {
    let r1 = s1.length();
    let r2 = s2.length();
    let max_rank = if r1 > r2 { r1 } else { r2 }
    var out: meta.List<usize> = [];
    var idx: Integer = 0;
    while idx < max_rank {
        let offset = max_rank - idx;
        let d1 = if offset <= r1 { s1[r1 - offset] } else { 1 }
        let d2 = if offset <= r2 { s2[r2 - offset] } else { 1 }
        out.append(broadcast_axis(d1, d2));
        idx = idx + 1;
    }
    out
}

pure comptime fn row_major_strides(shape: meta.List<usize>) -> meta.List<usize> {
    let rank = shape.length();
    var strides: meta.List<usize> = [];
    var running: usize = 1;
    var rev_idx: Integer = 0;
    while rev_idx < rank {
        let axis = rank - 1 - rev_idx;
        strides.prepend(running);
        running = running * shape[axis];
        rev_idx = rev_idx + 1;
    }
    strides
}

struct TensorStorage
where
    T: Type,
    len: usize,
{
    data: Array<T, len>,
}

-- 090 & 093 篇：用 inline for + 'tuple_indexed 将 2D 坐标寻址在编译期展开为 row * c + col * 1
fn get_2d(
    mat: *TensorStorage<f64, len>,
    row: usize,
    col: usize,
    .trace: bool = false,
) -> f64
where
    r: usize,
    c: usize,
    len: usize,
{
    const STRIDES: meta.List<usize> = row_major_strides([r, c]);

    var linear_idx: usize = 0;
    inline for (axis, coord) in (row, col)'tuple_indexed {
        const S: usize = STRIDES[axis];
        linear_idx = linear_idx + coord * S;
    }

    if trace {
        println("accessing ({}, {}) -> flat index {}", row, col, linear_idx);
    }

    mat.data[linear_idx].*
}

pure comptime fn verify_static_shapes() -> bool {
    valid_shape([2, 3])
        and broadcastable([256, 1, 64], [32, 64])
        and broadcast_shape([256, 1, 64], [32, 64]) == [256, 32, 64]
        and row_major_strides([2, 3]) == [3, 1]
        and flat_element_count([2, 3]) == 6
}

test {
    assumes verify_static_shapes();

    let mat = TensorStorage<f64, 6> {
        data: [
            1.0, 2.0, 3.0,
            4.0, 5.0, 6.0,
        ],
    }

    let val = get_2d<2, 3, 6>(mat.ref, 1, 2, .trace = true);
    if val != 6.0 { std.process.panic("unexpected element"); }
    println("mat[1, 2] = {}", val);
}
```

---

## 三、 负向拦截测试：编译期拒绝不相容广播

再看违约调用如何被编译期直接拒绝：

```flurry
pure comptime fn valid_shape(shape: meta.List<usize>) -> bool {
    var i: Integer = 0;
    let n = shape.length();
    while i < n {
        if shape[i] == 0 {
            return false;
        }
        i = i + 1;
    }
    true
}

pure comptime fn axis_compatible(d1: usize, d2: usize) -> bool {
    d1 == d2 or d1 == 1 or d2 == 1
}

pure comptime fn broadcast_axis(d1: usize, d2: usize) -> usize {
    assumes axis_compatible(d1, d2);
    if d1 == 1 { d2 } else { d1 }
}

pure comptime fn broadcastable(s1: meta.List<usize>, s2: meta.List<usize>) -> bool {
    let r1 = s1.length();
    let r2 = s2.length();
    let common = if r1 < r2 { r1 } else { r2 }
    var offset: Integer = 1;
    while offset <= common {
        if not axis_compatible(s1[r1 - offset], s2[r2 - offset]) {
            return false;
        }
        offset = offset + 1;
    }
    true
}

pure comptime fn broadcast_shape(s1: meta.List<usize>, s2: meta.List<usize>) -> meta.List<usize> {
    assumes valid_shape(s1) and valid_shape(s2);
    assumes broadcastable(s1, s2);
    let r1 = s1.length();
    let r2 = s2.length();
    let max_rank = if r1 > r2 { r1 } else { r2 }
    var out: meta.List<usize> = [];
    var idx: Integer = 0;
    while idx < max_rank {
        let offset = max_rank - idx;
        let d1 = if offset <= r1 { s1[r1 - offset] } else { 1 }
        let d2 = if offset <= r2 { s2[r2 - offset] } else { 1 }
        out.append(broadcast_axis(d1, d2));
        idx = idx + 1;
    }
    out
}

-- ❌ 编译期直接拒绝：试图将 [2, 3] 与 [4] 做广播，尾轴 3 与 4 既不相等也均不为 1
test {
    const _ = broadcast_shape([2, 3], [4]);
}
```

---

## 四、 第四卷回顾总结表

| 章节模块 | 核心机制与关键字 | 解决的问题 |
| :--- | :--- | :--- |
| **066–070：2LTT 与子句参数** | `comptime`、`const`、`quote`、`Type`、`where` | 统一编译期计算、类型参数与非类型子句参数声明 |
| **071–076：类型构造与反射** | `pure comptime fn` 返回 `Type`、Normal-Form 头、`Type.size_of` | 用纯编译期函数表达泛型与类型构造，保留名义头身份 |
| **077–083：精化与类型模式** | `comptime predicate`、`refines`、`requires` / `ensures`、类型模式 | 将值域约束与结构关系写入签名，支持类型解构 |
| **084–088：PTC 与命题约束** | Occurrence Typing、类型/序列/行/位宽等理论协同求解 | 在分支内收窄类型与事实，检验编译期类型命题 |
| **089–090：精确位宽与视图** | `u5`、`BitVec<n>`、`expr'type`、`expr'bitvec`、`expr'tuple_enumerate`、`expr'tuple_indexed` | 区分逻辑位宽与物理存储，通过 `'view` 切换观察视角 |
| **091–095：静态张量与构建配置** | `Tensor<T, ...dims>`、`broadcast_shape`、`inline for`、`build.mode` | 在编译期完成形状检验、步长展开与包隔离配置读取 |

---

### 下一卷预告

在这个张量示例的基础上，我们自然会希望支持运算符与通用接口：

```text
let c = a + b;
println("result: {}", c);
```

例如：
1. 当元素类型 `T` 支持加法（`Add`）时，为 `Tensor<T, ...dims>` 实现 `+` 运算符并接入编译期广播推导；
2. 当自定义结构体的字段都支持相等比较（`Eq`）、哈希（`Hash`）或格式化时，通过 `derive fn` 生成对应的 Trait 实现。

下一篇 **《096 — Trait 的契约本质：关联项、默认方法与实现边界》** 将开启第五卷：Trait、一致性（Coherence）、接收者自动适配与 `derive fn`。
