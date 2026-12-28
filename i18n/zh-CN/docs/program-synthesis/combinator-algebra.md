# Combinator 代数与流融合合成

**语言：** [English](../../../../docs/program-synthesis/combinator-algebra.md) · 简体中文

## Intro

迭代与数据流处理在系统与业务代码中广泛以组合子链（combinator pipeline）的形式表达：开发者从数据源出发，依次串联 `map`、`filter`、`filter_map`、`take`、`skip`、`zip`、`flat_map` 等中间变换算子，最后通过 `fold` 或 `collect` 汇聚出终值或集合。如果编译器按源码中的每一层算子边界机械执行，将每个中间阶段物化为独立的临时集合或堆分配状态机，不仅会造成反复的堆分配与拷贝开销，还会破坏 CPU 缓存局部性。

**组合子融合（deforestation）的核心目标，是在严格保持元素产出顺序、副作用事件轨迹、短路终止时机以及 `Once`/`Drop` 资源守恒的前提下，将多层组合子管线等价归约为单遍、无中间分配的执行计划；任何无法证明语义等价或超出优化预算的情形，必须无条件保留合法的基准执行路径。**

本文规范定义 Flurry 组合子代数的双正交语言机制、流组合子 IR、经验证的融合重写律（`CF-R1` .. `CF-R6`）、非法变换反例清单、资源清理守恒契约以及 `Unknown` 安全回退边界，并与[运行时纯度](../resource-management/runtime-purity.md)、[代数效应与直接传值](../algebraic-effect-and-delimited-continuation/direct-passing.md)、[自动清理](../resource-management/drop-elaboration.md)及 [CMTT 模式与臂组合](../cmtt/patterns-and-arms.md)协同衔接。

---

## Flurry 中的双正交融合机制

Flurry 不为数据流引入特设的流上下文子类型系统或硬编码编译器魔术迭代器接口，而是借助两套正交的通用语言机制自然达成零开销组合子融合：

### 机制 A：`inline fn` + 推送式单次效应 `#emit_item<T>`

- **协议依托**：依托 `builtin.protocols.iterator`（以及 `builtin.iterator.emit_item`）提供的推送式元素效应 `#emit_item<Item>` 与 `inline fn` 的直接传值（direct passing）能力。
- **执行模型**：上游生产者（producer）在遍历源数据时，通过 `emit_item<T>(val)#` 向内联处理器逐元素推送元素；下游组合子或终端消费者在 `expr# { emit_item<T>(x) => ... }` 处理器臂中**同栈帧**接收并处理元素。
- **压平效果**：由于 `#emit_item<T>` 属于单次直接恢复（one-shot direct passing）效应，经过内联与融合重写后，整条多层管线被彻底压平为单重循环与若干栈上局部状态变量——**无中间 `Vec` 分配、无堆分配闭包、无虚表动态分派**。

### 机制 B：CMTT 配对模式与表达式组合子（`meta.patterns` + `meta.code`）

- **协议依托**：利用上下文模态类型理论（CMTT）提供的模式代码 `< T -| Ψ >` 与表达式代码 `< Ψ |- U >`（见 [CMTT 模式与臂组合](../cmtt/patterns-and-arms.md)）。
- **编译期拼装**：在编译期按照单洞（single-hole）拼接规则，将多层结构化匹配、解构与转换直接拼装为单一内层 `match` 骨架。
- **适用领域**：支撑阶段化的过滤-映射管线以及 Tier 2 解析组合子协议（例如 `parser_protocol`），在生成目标代码前消除所有组合子包装层。

### 双机制对比与协作分工

| 维度 | 机制 A（`inline fn` + `#emit_item<T>`） | 机制 B（CMTT 模式/表达式组合子） |
|---|---|---|
| 核心语言机制 | 内联函数 + 单次直接传值代数效应 | 模式代码 `< T -\| Ψ >` + 表达式代码 `< Ψ \|- U >` |
| 融合发生时机 | 内联展开 + `combinator_fusion` 中端重写 | 编译期代码拼装（staged metaprogramming） |
| 控制流形态 | 单重循环 + 栈上局部计数器/累加器 | 拼装后的单一内层 `match` 骨架 |
| 典型场景 | 集合/范围/流式遍历、`map`/`filter`/`take`/`fold` | 协议/语法解析组合子（`parser_protocol`）、阶段化模式分派 |
| 资源与清理保障 | `Once`/`Drop` 在处理器臂正常与早退路径精确触发 | 拼装后的单一 `match` 直接接受常规移动与清理检查 |

---

## 流组合子 IR

编译器合成层（Rust 内部模块 `bitvec_opt::combinator_fusion`）将静态可分析的流管线抽象为纯结构化 DAG / 管线 IR（`CombinatorExpr`）。该 IR 覆盖以下 10 类基础算子，并为所有节点提供确定性的 Lisp S-expression `Display` 输出，便于编译器测试、调试与回归比对：

| 算子 | 语义角色 | 阶段与结构说明 |
|---|---|---|
| `Source(id, elem_ty)` | 有界元素输入源 | 管线起点，按确定顺序产生序列 `[x₀, x₁, …, xₙ₋₁]` |
| `Map(f, s)` | 逐元素变换 | 对上游发射的每个元素施加 `f`，按原顺序发射结果 |
| `Filter(p, s)` | 条件保留 | 仅当 `p(x) == true` 时向下游发射 `x`；否则丢弃并触发必要清理 |
| `FilterMap(fm, s)` | 融合转换与过滤 | 对 `x` 求值 `fm(x): ?Out`；命中 `y?` 发射 `y`，`null` 跳过并清理 |
| `Take(n, s)` | 前缀截断 | 最多放行前 `n` 个上游元素，达到上限 `n` 后立即短路终止上游 |
| `Skip(n, s)` | 前缀跳过 | 丢弃前 `n` 个上游元素（含完整的 `Once`/`Drop` 清理），后续元素原样透传 |
| `Zip(a, b)` | 同步配对 | 逐对同步拉取 `(a_i, b_i)`，任一侧耗尽即停，并妥善清理未消费侧资源 |
| `FlatMap(f, s)` | 嵌套展平 | 对每个上游元素展开内层子流 `f(x)` 并按序顺序拼接发射 |
| `Fold(init, step, s)` | 终端单遍折叠 | 从初始状态 `init` 开始逐元素更新累加器并返回最终累加值 |
| `Collect(s)` | 终端收集 | 将流中全部输出元素按产出顺序收集为目标容器序列 |

### S-expression 规范化表示

管线节点按确定的外层到内层顺序打印为 S-expression，方便做快照验证与缓存指纹比对：

```text
(combinator-pipeline
  (source "xs")
  (stages
    (take 8)
    (filter-map (compose-filter-map (add 1) (gt 0)))
    (fold (init 0) (op sum))))
```

### IR 准入与行为隔离边界

在将一段程序提取进 `CombinatorExpr` 之前，编译器必须先完成以下前置确认：

1. **单次恢复确认**：流内全部 `#emit_item` 处理器均满足单次直接传值（one-shot direct passing），不捕获多发分隔延续；
2. **源边界明确**：上游 `Source` 的初始化阶段与逐元素产出阶段清晰分离，避免初始化副作用被下游截断算子误删；
3. **异常与错误路径可追踪**：算子内部出现的 `!` 错误传播、`break` 或 `return` 均记录为显式早退边，以便融合循环为每条早退路径补齐逆序 `Drop` 清理。

---

## 已验证的融合重写律（CF-R1 .. CF-R6）

每一条融合重写规则在应用时都必须附带显式的形式化证明证书（`CombinatorJustification`），严格守卫**副作用顺序、短路终止语义与 `Once`/`Drop` 资源清理守恒**。前提不满足时，严禁触发对应重写。

| 法则编号 | 融合变换 | 必须满足的形式化前提与资源边界 |
|---|---|---|
| **CF-R1**（`map-map` 融合） | `Map(g, Map(f, s))` → `Map(g ∘ f, s)` | 在推送式单次直接恢复（one-shot direct passing）下恒成立：逐元素执行 `let t = f(x); g(t)` 与未融合时的逐项推送轨迹完全一致，严格保留每一步 `f` 紧跟 `g` 的副作用顺序，以及中间值 `t` 的所有权移交与析构时机 |
| **CF-R2**（`filter-filter` 融合） | `Filter(q, Filter(p, s))` → `Filter(p && q, s)` | 严格依赖短路合取 `p(x) and q(x)`：当 `p(x)` 返回 `false` 时**绝不**求值 `q(x)`，确保 `q` 的副作用、内存访问前提与前置条件仅在 `p(x)` 成立时触发 |
| **CF-R3**（`map-filter` / `filter-map` 融合） | `Filter(p, Map(f, s))` → `FilterMap(x => let y = f(x); if p(y) { y } else { null }, s)`；`Map(g, FilterMap(fm, s))` → `FilterMap(x => fm(x) match { y? => g(y), null => null }, s)`；`Filter(p, FilterMap(fm, s))` → `FilterMap(x => fm(x) match { y? if p(y) => y, _ => null }, s)` | 当中间产物 `y = f(x)` 被谓词 `p(y)` 拒绝、且 `y` 携带 `Once`/`Drop` 资源时，融合后进入 `null` 的分支**必须插入完整 `Drop` 析构**，严禁内存/句柄泄漏或重复释放 |
| **CF-R4**（`take` / `skip` 融合与交换） | `Take(n, Map(f, s))` → `Map(f, Take(n, s))`；`Take(m, Take(n, s))` → `Take(min(m, n), s)`；`Skip(0, s)` → `s`；`Skip(m, Skip(n, s))` → `Skip(m + n, s)`；`Take(0, s)` 在确认无需拉取含初始化副作用的源时直接返回空流 | **关键边界**：`Take(n, Map(f, s))` 仅在 `Map` 之后无滤除操作且 `Take` 位于 `Map` 外侧时才可内推为 `Map(f, Take(n, s))`——因为原推送语义最多只对前 `n` 个元素求值 `f`；**绝不可**将 `Take(n, Filter(p, s))` 错推为 `Filter(p, Take(n, s))`（二者语义不等价） |
| **CF-R5**（单遍 `Fold` / `Collect` 去森林化） | `Fold(init, step, stages(Source))` → `FusedLoop(Source, stages, Fold(init, step))`（`Collect` 同理） | 将多层 `Map`/`Filter`/`FilterMap`/`Take`/`Skip`/`FlatMap` 折叠进单一状态机循环，完全消除中间集合分配；`Take(n)` 与 `Skip(k)` 维护精确计数寄存器，并在 `Take` 达到上限时立即 `break` 退出上游循环 |
| **CF-R6**（短路退出与 `Once` 清理守恒） | 下游在 `#emit_item` 处理臂中触发 `break`、`return`、`!` 错误传播或 `Take(n)` 提前结束 | 上游生产者持有状态、当前被跳过或过滤掉的中间元素以及未消费资源，必须在**每一条正常退出与提前退出路径**上按逆构造次序执行精确清理；携带 `Once` 契约的流元素禁止复制或二次消费 |

### 关键规则的工程推导说明

#### 1. 为何 `CF-R1` 在推送式模型下天然保持副作用顺序

在传统批处理（先物化数组 A 再映射为数组 B）模型中，把 `Map(g, Map(f, s))` 合并成单遍循环会改变全部 `f` 与 `g` 的交错次序（从 `f(x0), f(x1), g(y0), g(y1)` 变成 `f(x0), g(y0), f(x1), g(y1)`），一旦 `f` 或 `g` 带副作用就会破坏语义等价性。

而在 Flurry 的推送式 `#emit_item` 模型中，**基准执行本身就是逐元素同步推送的**：上游每产出一个 `x_i`，立刻流经 `f` 再紧接流经 `g`，之后才进入 `x_{i+1}`。因此，`CF-R1` 无需假定 `f`/`g` 无副作用即可保持逐事件轨迹完全一致。

#### 2. `CF-R3` 的早弃资源析构路径

考虑 `Filter(p, Map(f, s))`：若 `f(x)` 分配并返回一个拥有堆内存的 `String`（受 `Once` + `Drop` 约束），随后 `p(y)` 返回 `false` 决定丢弃该元素，则融合生成的 `FilterMap` 在走入 `null` 分支前，必须先对 `y` 执行完整的 `Drop` 析构。消去中间载体绝不能省略任何被过滤元素的生命周期终点。

#### 3. `CF-R4` 中 `Skip` 合并的溢出防护

在应用 `Skip(m, Skip(n, s))` → `Skip(m + n, s)` 时，两项跳过计数的加法必须避免无符号整数回绕（否则极大跳过量可能回绕成极小值，导致错误放行元素）。实现须采用饱和加法或静态无溢出证明；若无法保证，应保留两级独立计数寄存器或回退基准。

### 禁止的非法变换（反例清单）

以下四类变换表面上看似能简化管线，实则破坏输出等价性或内存/控制流安全，属于**严格禁止项**：

| 非法变换 | 最小反例与错误结果 | 禁止原因 |
|---|---|---|
| `Take(n, Filter(p, s))` ↛ `Filter(p, Take(n, s))` | `Take(2, Filter(is_even, [1, 2, 3, 4]))` 产出 `[2, 4]`；错推后仅产出 `[2]` | `Take` 计数的是“过滤后留下的元素”，不能提前截断过滤前的原始输入 |
| `Skip(k, Filter(p, s))` ↛ `Filter(p, Skip(k, s))` | `Skip(1, Filter(is_even, [1, 2, 4]))` 产出 `[4]`；错推后错误产出 `[2, 4]` | `Skip` 跳过的是“已满足 `p` 的元素”，提前跳过原始输入会跳过本应被滤掉的项 |
| 无条件删除 `Take(0, s)` 的源头建立 | 当 `Source` 初始化阶段有日志、打开句柄或状态校验副作用时直接消除源头 | 消除元素拉取不等于授权消除数据源自身的构造与初始化副作用 |
| 对多发恢复处理器执行线性直通融合 | 管线中包含可多次 `resume` 的多发分隔延续或不透明外部效应处理器 | 线性单遍状态机无法表达多发回溯分叉，强行合并会破坏状态隔离与资源守恒 |

---

## 等价验证与 `Unknown` 安全回退

组合子融合器对每一个候选融合计划执行四项严格的等价不变量检验：

1. **输出值等价**：融合计划产出的最终元素序列（`Collect`）或折叠终值（`Fold`），与未融合的参考求值器在合法输入上逐项完全相等。
2. **可观察事件轨迹等价**：对管线中每个谓词、变换函数及折叠步记录的副作用事件序列（调用对象身份、调用总次数及严格先后次序），融合前后逐事件完全一致。
3. **截断与跳过精确性**：`Take(n)`、`Skip(k)` 与 `Zip(a, b)` 在空流、`n = 0`、越界长度（`n > len`）、`Zip` 两侧长度不等以及提前终止等全部边界情形下，触发完全相同的上游拉取次数。
4. **资源守恒**：每一个携带 `Once` 契约的元素，在整条管线的正常路径与提前终止路径上，恰好被移交给下游消费者一次或被 `Drop` 析构一次；净泄漏计数与二次消费计数恒为 `0`。

### 安全回退条件（`FallbackBaseline`）

一旦触发以下任意条件，融合器必须返回 `CombinatorFusionOutcome::FallbackBaseline(reason)` 并交付原始未融合的合法基准计划：

| 回退原因类别 | 触发条件 | 编译器行为 |
|---|---|---|
| 预算耗尽 | 重写步数、迭代轮次或管线嵌套深度超过 `CombinatorBudget` | 停止搜索，安全回退至已验证计划或基准计划 |
| 语义前提不满足 | 遇到非单次恢复（multi-shot）处理器、不透明外部效应或无法证明终止/边界的 `FlatMap` 嵌套 | 放弃融合该区域，保留基准执行 |
| 等价核验失败 | 结构证明检查或有界差分检验发现任何反例输入 | 记录反例诊断并拒绝该候选替换，绝不应用非法融合 |

优化器的 `Unknown` 或回退永远不会使一个原本合法的 Flurry 程序编译失败，也不会放松任何语言级类型、效应或资源检查。

---

## Flurry 语言接口与正反例

### 正例 1：推送式 `#emit_item` 单遍融合管线

下面的 `push_filter_map` 展示了 Flurry 标准风格中如何以 `inline fn` 与 `#emit_item` 编写零开销过滤-映射组合子：

```flurry
use builtin.Type;
use builtin.iterator.emit_item;

pub inline fn push_filter_map(
    producer: %c1 fn() -> #emit_item<In> void,
    transform: %c2 fn(In) -> ?Out,
) -> #emit_item<Out> void
where
    In: Type,
    Out: Type,
    c1: Type.vars.Closure,
    c2: Type.vars.Closure,
{
    producer()# {
        emit_item<In>(item) => {
            transform(item) match {
                out? => emit_item<Out>(out)#,
                null => {},
            }
        },
    }
}
```

内联展开后，上游 `producer` 的元素遍历循环与下游 `transform` 的过滤映射被直接合并到同一个栈帧的单遍循环中：

- 命中 `out?` 时，将 `out` 经由外层 `emit_item<Out>(out)#` 直接继续推送给下一个消费者，中间不构造任何临时集合；
- 命中 `null` 时，空块 `{}` 直接结束本次处理臂，并自动对已移入当前作用域的 `item` 或临时中间值执行 `Once`/`Drop` 清理。

### 正例 2：单遍 `Fold` 终端消费组合子（CF-R5）

下游终端消费者同样通过处理 `#emit_item<T>` 在单遍循环内完成累加，零堆分配、无中间容器：

```flurry
use builtin.Type;
use builtin.iterator.emit_item;

pub inline fn push_fold(
    producer: %c1 fn() -> #emit_item<In> void,
    init: Acc,
    step: %c2 fn(Acc, In) -> Acc,
) -> Acc
where
    In: Type,
    Acc: Type,
    c1: Type.vars.Closure,
    c2: Type.vars.Closure,
{
    var acc: Acc = init;
    producer()# {
        emit_item<In>(item) => {
            acc = step(acc, item);
        },
    }
    acc
}
```

### 正例 3：带精确计数的 `push_skip` 组合子（CF-R4 / CF-R6）

`Skip(k)` 在丢弃前 `k` 个元素时，仍按 `Once`/`Drop` 规则正常析构被跳过的元素，不泄漏资源：

```flurry
use builtin.Type;
use builtin.usize;
use builtin.iterator.emit_item;

pub inline fn push_skip(
    count: usize,
    producer: %c fn() -> #emit_item<Item> void,
) -> #emit_item<Item> void
where
    Item: Type,
    c: Type.vars.Closure,
{
    var remaining: usize = count;
    producer()# {
        emit_item<Item>(item) => {
            if remaining > 0 {
                remaining = remaining - 1;
                -- `item` 在此分支末尾按 Drop 规则自动析构
            } else {
                emit_item<Item>(item)#;
            }
        },
    }
}
```

### 负例：违反 `Once` 单次消费契约（编译期拒绝）

推送式组合子融合绝不削弱 Flurry 的默认仿射（`Once`）资源检查。下面试图将同一个拥有堆所有权的 `String` 向下游连续发射两次，会在编译期被移动与初始化检查直接拒绝：

```flurry
use builtin.iterator.emit_item;
use std.string.String;

fn bad_double_emit(
    producer: %c fn() -> #emit_item<String> void,
) -> #emit_item<String> void
where
    c: Type.vars.Closure,
{
    producer()# {
        emit_item<String>(owned) => {
            emit_item<String>(owned)#;
            -- 编译错误：`owned` 具有仿射 `Once` 契约，首次移出后禁止再次消费
            emit_item<String>(owned)#;
        },
    }
}
```

即使将 `bad_double_emit` 标为 `inline fn`，`Once` 移动检查依然在定义与实例化检查中严格生效；融合优化只对通过全部类型、效应与资源检查的合法程序运行。

### 正例 4：端到端串联与融合前后执行轨迹对照

将 `push_skip`、`push_filter_map` 与 `push_fold` 组合为一条三层管线时：

```flurry
use builtin.usize;
use builtin.iterator.emit_item;

pub fn sum_positive_after_skip(
    producer: %c fn() -> #emit_item<i32> void,
) -> i32
where
    c: Type.vars.Closure,
{
    push_fold(
        || push_filter_map(
            || push_skip(2usize, producer),
            |x: i32| -> ?i32 if x > 0 { x * 2 } else { null },
        ),
        0i32,
        |acc: i32, y: i32| -> i32 acc + y,
    )
}
```

融合前后的可观察执行轨迹对比如下：

| 阶段 | 未融合基准概念模型 | 经 `CF-R3` / `CF-R5` / `CF-R6` 融合后的单遍计划 |
|---|---|---|
| 前 2 个元素 | `push_skip` 递减 `remaining` 并丢弃元素，不触发下游回调 | 单重循环内前 2 次迭代仅递减局部寄存器 `remaining` 并 `continue` |
| 后续元素 `x <= 0` | `transform` 返回 `null`，不触发 `step` | 单重循环内跳过累加，直接进入下一轮迭代（含必要 `Drop`） |
| 后续元素 `x > 0` | `transform` 产出非空值 `x * 2`（类型为 `?i32`），`step` 立即累加到 `acc` | 单重循环内直接执行 `acc = acc + (x * 2)`，零中间容器分配 |
| 提前退出或结束 | 按逆构造顺序清理外层与上游状态 | 保持完全一致的提前退出点与逆序清理轨迹 |
