# Combinator 代数与流融合合成

## Intro

迭代与数据流管线常以组合子链表达，例如对数据源连续施加 `map`、`filter`、`filter_map`、`take`、`skip`、`flat_map` 后再经 `fold` 或 `collect` 汇聚结果。若把每个组合子都物化为独立中间集合或堆分配状态机，既会带来额外内存分配，又会破坏数据局部性。

**组合子融合（deforestation）的目标，是在严格保持元素序、副作用轨迹、短路时机与 `Once`/`Drop` 资源守恒的前提下，将多层组合子管线等价归约为单遍无中间分配的执行计划；任何无法证明等价或超出预算的情形，必须无条件保留合法基准执行。**

本文定义 Flurry 组合子代数的双正交语言机制、流 IR、等价融合重写律、资源清理契约及 `Unknown` 安全回退边界，衔接[运行时纯度](../resource-management/runtime-purity.md)、[代数效应与直接传值](../algebraic-effect-and-delimited-continuation/direct-passing.md)、[自动清理](../resource-management/drop-elaboration.md)与 [CMTT 模式与臂组合](../cmtt/patterns-and-arms.md)。

---

## Flurry 中的双正交融合机制

Flurry 不引入特设的流上下文子类型系统，而是通过两套正交的通用语言机制实现零开销组合子融合：

1. **机制 A：`inline fn` + 推送式单次效应 `#emit_item<T>`**
   - 依托 `builtin.protocols.iterator` 中的 `#emit_item<Item>` 与 `inline fn` direct passing：上游通过 `emit_item<T>(val)#` 向内联处理器逐元素推送，下游在 `expr# { emit_item<T>(x) => ... }` 中同帧处理。
   - 经内联与融合优化后，整条管线压平为单重循环与局部状态变量，无中间 `Vec`、无堆闭包、无虚表分派。
2. **机制 B：CMTT 配对模式与表达式组合子（`meta.patterns` + `meta.code`）**
   - 利用模式代码 `< T -| Ψ >` 与表达式代码 `< Ψ |- U >` 在编译期按单洞规则拼装单一内层 `match` 骨架，支撑阶段化过滤-映射及 Tier 2 解析组合子（如 `parser_protocol`）。

---

## 流组合子 IR

编译器合成层（`bitvec_opt::combinator_fusion`）将静态可分析的流管线表示为纯结构化 DAG / 管线 IR（`CombinatorExpr`），涵盖以下 10 类算子，并统一提供确定性的 Lisp S-expression `Display`：

| 算子 | 语义角色 | 阶段与结构说明 |
|---|---|---|
| `Source(id, elem_ty)` | 有界元素输入源 | 管线起点，产生确定序列 $[x_0, x_1, \dots, x_{n-1}]$ |
| `Map(f, s)` | 逐元素变换 | 对上游每个元素施加 `f`，按原顺序发射 |
| `Filter(p, s)` | 条件保留 | 仅当 `p(x) == true` 时向下游发射 `x`；否则丢弃并执行清理 |
| `FilterMap(fm, s)` | 融合转换与过滤 | 对 `x` 求值 `fm(x): ?Out`；`y?` 发射 `y`，`null` 跳过 |
| `Take(n, s)` | 前缀截断 | 最多放行前 `n` 个上游元素，达到 `n` 后立即短路终止上游 |
| `Skip(n, s)` | 前缀跳过 | 丢弃前 `n` 个上游元素（含必要的 `Once`/`Drop` 清理），后续元素原样透传 |
| `Zip(a, b)` | 同步配对 | 逐对拉取 `(a_i, b_i)`，任一侧耗尽即停并清理未消费侧 |
| `FlatMap(f, s)` | 嵌套展平 | 对每个上游元素展开内层流 `f(x)` 并按序拼接 |
| `Fold(init, step, s)` | 终端单遍折叠 | 从初始状态 `init` 开始逐元素更新累加器并返回终值 |
| `Collect(s)` | 终端收集 | 将流中全部输出元素按序收集为目标序列 |

典型 S-expression 输出格式：

```text
(combinator-pipeline
  (source "xs")
  (stages
    (take 8)
    (filter-map (compose-filter-map (add 1) (gt 0)))
    (fold (init 0) (op sum))))
```

---

## 已验证的融合重写律（CF-R1 .. CF-R6）

每一条融合律均附带显式证明证书（`CombinatorJustification`），并严格守卫**副作用顺序、短路语义与 `Once`/`Drop` 清理**：

| 法则编号 | 融合变换 | 必须满足的形式化前提与资源边界 |
|---|---|---|
| **CF-R1**（`map-map` 融合） | `Map(g, Map(f, s))` $\to$ `Map(g ∘ f, s)` | 在推送式单次直接恢复（one-shot direct passing）下恒成立：逐元素执行 `let t = f(x); g(t)` 与未融合的推送轨迹完全一致，严格保留每步 `f` 紧跟 `g` 的副作用顺序与中间值 `t` 的所有权移交 |
| **CF-R2**（`filter-filter` 融合） | `Filter(q, Filter(p, s))` $\to$ `Filter(p && q, s)` | 依赖短路合取 `p(x) and q(x)`：当 `p(x)` 为 `false` 时绝不求值 `q(x)`，确保 `q` 的副作用与前置条件只在 `p(x)` 成立时触发 |
| **CF-R3**（`map-filter` / `filter-map` 融合） | `Filter(p, Map(f, s))` $\to$ `FilterMap(x => let y = f(x); if p(y) { y? } else { null }, s)`；`Map(g, FilterMap(fm, s))` $\to$ `FilterMap(x => fm(x) match { y? => g(y)?, null => null }, s)`；`Filter(p, FilterMap(fm, s))` $\to$ `FilterMap(x => fm(x) match { y? if p(y) => y?, _ => null }, s)` | 当 `y = f(x)` 被 `p(y)` 拒绝且 `y` 含 `Once`/`Drop` 资源时，融合后的 `null` 分支**必须插入完整 `Drop` 析构**，不得泄漏或重复释放 |
| **CF-R4**（`take` / `skip` 融合与交换） | `Take(n, Map(f, s))` $\to$ `Map(f, Take(n, s))`；`Take(m, Take(n, s))` $\to$ `Take(min(m, n), s)`；`Skip(0, s)` $\to$ `s`；`Skip(m, Skip(n, s))` $\to$ `Skip(m + n, s)`；`Take(0, s)` 满足无须拉取副作用源时直接返回空流 | **关键边界**：`Take(n, Map(f, s))` 仅在 `Map` 之后无滤除操作且 `Take` 置于 `Map` 外侧时才可内推为 `Map(f, Take(n, s))`——因为原语义最多只对前 `n` 个元素求值 `f`！相反，**绝不可**将 `Take(n, Filter(p, s))` 错推为 `Filter(p, Take(n, s))`（二者语义不等价） |
| **CF-R5**（单遍 `Fold` / `Collect` 去森林化） | `Fold(init, step, stages(Source))` $\to$ `FusedLoop(Source, stages, Fold(init, step))`（`Collect` 同理） | 将多层 `Map`/`Filter`/`FilterMap`/`Take`/`Skip`/`FlatMap` 折叠进单一状态机循环，零中间集合；`Take(n)` 与 `Skip(k)` 维护精确计数寄存器并在达到上限时立即 `break` |
| **CF-R6**（短路退出与 `Once` 清理守恒） | 下游在 `#emit_item` 处理臂中 `break`、`return`、`!` 传播错误或 `Take(n)` 提前结束 | 上游生产者与被跳过/过滤的中间值在每条正常与提前退出路径上，按逆构造次序执行精确清理；含 `Once` 元素的流禁止复制或二次消费同一项 |

### 禁止的非法变换（反例清单）

- **禁止 `Take` 越过 `Filter`**：`Take(2, Filter(is_even, [1, 2, 3, 4]))` 产出 `[2, 4]`，而 `Filter(is_even, Take(2, [1, 2, 3, 4]))` 仅产出 `[2]`。
- **禁止 `Skip` 越过 `Filter`**：`Skip(1, Filter(is_even, [1, 2, 4]))` 产出 `[4]`，而 `Filter(is_even, Skip(1, [1, 2, 4]))` 产出 `[2, 4]`。
- **禁止改变 `Map` 副作用与 `Take(0)` 的求值语义**：当源产生器本身具有可见初始化副作用时，融合不得静默删除源头建立步骤。
- **禁止对含不可证明纯度/多发恢复（multi-shot）的效应处理器执行线性直通合并**：一旦处理器不满足单次 direct-passing 或纯度前提，必须退出融合。

---

## 等价验证与 `Unknown` 安全回退

组合子融合器对每个候选融合计划验证四项不变量：

1. **输出值等价**：融合计划与未融合参考求值器产出的元素序列或折叠终值逐项相等；
2. **可观察事件轨迹等价**：对每个谓词/变换函数记录的副作用事件序列（调用对象、次数与先后顺序）严格逐事件一致；
3. **截断与跳过精确性**：`Take(n)`、`Skip(k)` 与 `Zip` 在空流、越界长度、长度不等及提前终止时触发完全相同的拉取次数；
4. **资源守恒**：每个 `Once` 元素恰好被转移给下游或析构一次，净泄漏与二次消费计数恒为 0。

当满足以下任意条件时，融合器返回 `CombinatorFusionOutcome::FallbackBaseline(reason)` 并保留未融合的合法基准计划：

- 超过 `CombinatorBudget`（重写步数或管线深度上限）；
- 含非单次恢复处理器、不透明外部效应或未证明终止的 `FlatMap` 嵌套边界；
- 差分或结构证明检查未通过（报告反例输入并拒绝候选）。

---

## Flurry 语言接口与正反例

### 正例：推送式 `#emit_item` 单遍融合管线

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
                out? => emit_item<Out>(out)#;,
                null => {},
            }
        },
    }
}
```

内联展开后，上游 `producer` 的元素循环与 `transform` 的过滤映射合并为单一栈帧内的单遍循环；若 `item` 或中间值携带 `Once`/`Drop` 资源，在 `null` 分支自动触发析构。

### 负例：违反 `Once` 单次消费契约（编译期拒绝）

```flurry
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
            -- 编译错误：`owned` 具有仿射 `Once` 契约，移出后禁止再次消费
            emit_item<String>(owned)#;
        },
    }
}
```
