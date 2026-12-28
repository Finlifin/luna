# 28. 零开销效应：Direct Passing 与 `inline effect`

**语言：** [English](../../../tutorial/28-zero-overhead-effects-direct-passing-and-inline.md) · 简体中文

普通的直接效应已经解耦了调用方与被调方，但有两类高频系统场景对运行开销提出了更苛刻的要求：一是把只读环境上下文沿深层调用图向下传递，希望每次读取都不触发处理器调用；二是在迭代器等紧凑热循环内部，彻底消除效应分派。

Flurry 用两种正交机制分别解决这两个问题：`^attrs.effects.direct_passing` 在安装处理器时对无参供应分支只求值一次，并将所得值隐式沿调用链传递；`inline effect` 则让编译器把生产者、适配器与处理分支联合内联为普通的局部控制流。

## 安装时求值的环境上下文：`^attrs.effects.direct_passing`

在**零参数**效应上附着 `^attrs.effects.direct_passing`，会把该操作从“按请求回调”变为“安装时值槽”。这是一项语言语义契约，而非单纯的优化提示：

1. **安装时单次求值**：供应分支在被处理主体开始执行之前，于外层环境中恰好运行**一次**。
2. **缓存直读**：主体内每次调用 `op()#` 都直接读取已安装的值，不再重新执行供应分支。
3. **及早可观测性**：由于安装发生在主体启动之前，只要供应分支包含可观察副作用（或通过 `!` 返回错误），即便主体从未调用过 `op()#`，供应分支仍会执行；若供应分支因错误提前退出，主体根本不会启动。

```flurry
use std.prelude.*;

^attrs.effects.direct_passing
effect max_retries() -> u32;

fn retry_budget() -> #[max_retries] u32 {
    let first = max_retries()#;
    let second = max_retries()#;
    first + second
}

test direct_passing_runs_once {
    var installs = 0u32;
    let slot = installs.ref;
    let total = retry_budget()# {
        max_retries() => {
            slot.* += 1u32;
            4u32
        },
    }
    -- 尽管 retry_budget 读取了两次，供应分支在安装时只运行了一次。
    assumes total == 8u32 and installs == 1u32;
}
```

将 `^attrs.effects.direct_passing` 标注在 `effect enum` 的各个变体上，即可获得细粒度投影和单字段作用域覆盖，无需复制或重建一整份配置结构体：

```flurry
effect enum RenderCfg {
    ^attrs.effects.direct_passing
    width() -> u32,
    ^attrs.effects.direct_passing
    height() -> u32,
}

fn twice_width() -> #RenderCfg.width u32 {
    RenderCfg.width()# * 2u32
}

fn viewport_area() -> #RenderCfg u32 {
    RenderCfg.width()# * RenderCfg.height()#
}

test partial_projection_and_override {
    let doubled = twice_width()# {
        RenderCfg.width() => 6u32,
    }

    let combined = (do {
        let base = viewport_area();
        let wide = viewport_area()# {
            RenderCfg.width() => RenderCfg.width()# * 2u32,
        }
        base + wide
    })# {
        RenderCfg.width() => 5u32,
        RenderCfg.height() => 4u32,
    }

    -- doubled = 12；combined = (5 * 4) + (10 * 4) = 60。
    assumes doubled == 12u32 and combined == 60u32;
}
```

由于 `twice_width` 只声明了 `#RenderCfg.width`，调用方只需供应 `width`。在嵌套覆盖中，`RenderCfg.width()` 在安装时读取一次外层的 `5u32` 并安装 `10u32`，而 `RenderCfg.height()` 继续读取外层的 `4u32`。

Direct passing 绝不会削弱所有权规则：`Copy` 值与受可达性追踪的指针（如 `*Config`）可以反复读取，而仅可移动的 `Once` 值不能被移出两次。以下非法形态会在编译期直接被静态拒绝：

```flurry
-- 编译期错误 1：direct_passing 效应必须是零参数的。
^attrs.effects.direct_passing
effect bad_param(key: u32) -> u32;

-- 编译期错误 2：direct_passing 不能捕获延续（continuation）。
^attrs.effects.direct_passing
effect bad_capture(catch k: builtin.Continuation) -> u32;

-- 编译期错误 3：direct_passing 为同步安装时语义，不能与 async 混用。
^attrs.effects.direct_passing
async effect bad_async() -> u32;
```

读取 `direct_passing` 值槽既不会挂起也不会中止，因此在持有未消费 `Linear` 资源时调用 `op()#` 也是合法的。

## 无全局状态的依赖注入与结构化日志

在 Flurry 的三种环境传递工具之间做选择，主要看求值时机以及请求是否需要携带参数：

| 机制 | 求值时机 | 是否携带请求参数 | 作用域动态覆盖 |
|---|---|---|---|
| `^attrs.effects.direct_passing` | 处理器安装时求值一次 | 否（严格零参数） | 支持（`expr# { op() => ... }`） |
| 普通 `effect op(...) -> Y;` | 每次 `op(...)#` 请求时求值 | 是（且可附带 `catch`） | 支持（`expr# { op(...) => ... }`） |
| `implicit` 函数参数 | 按参数协议在调用点传递 | 不适用（属于普通参数） | 词法参数绑定 |

在生产服务中，`direct_passing` 与普通直接效应配合非常顺手：前者传递只读的请求上下文元数据（`TraceCtx`），后者接收逐条事件日志（`Log`），内层作用域可以按需过滤、补充字段或静默丢弃，全程不依赖全局状态：

```flurry
struct TraceCtx {
    request_id: u64,
    min_level: u8,
}

^attrs.effects.direct_passing
effect trace_ctx() -> *TraceCtx;

effect enum Log {
    emit(request_id: u64, level: u8, tag: str),
}

fn write_log(level: u8, tag: str) -> #[trace_ctx, Log] void {
    let ctx = trace_ctx()#;
    if level >= ctx.min_level.* {
        Log.emit(ctx.request_id.*, level, tag)#;
    }
}

fn handle_request() -> #[trace_ctx, Log] void {
    write_log(0u8, "debug_skip");
    write_log(2u8, "request_ok");
}

test structured_logging_without_globals {
    let ctx = TraceCtx { request_id: 42u64, min_level: 1u8 }
    var recorded = 0u32;
    let count = recorded.ref;

    (handle_request()# {
        trace_ctx() => ctx.ref,
    })# {
        Log.emit(req_id, _level, _tag) => {
            if req_id == 42u64 {
                count.* += 1u32;
            }
        },
    }

    assumes recorded == 1u32;
}
```

`trace_ctx()` 隐式传递 `ctx.ref`，每次读取零处理器调用开销；`Log.emit` 则把事件直接送往调用方的接收端——只需替换一个处理器块，就能切换为计数器、环形缓冲区或测试记录器。

## 通过 `inline effect` 实现处理器融合

在独立效应（`inline effect ...`）或 `effect enum` 的单个变体上添加 `inline`，表示显式的**处理器融合（handler fusion）**意图：当 `inline fn` 或 `quote fn` 生产者被封闭的直接处理器包裹时，编译器可以将生产者联合内联，并把每次请求卫生重命名（hygienic rename）后改写为请求点处的局部模式匹配，彻底消除动态处理器分派。

```flurry
inline effect visit(value: u32) -> bool;

inline fn emit_range(limit: u32) -> #visit u32 {
    var i = 0u32;
    while i < limit {
        let keep_going = visit(i)#;
        if not keep_going {
            return i;
        }
        i += 1u32;
    }
    limit
}

test fused_inline_effect {
    var sum = 0u32;
    let acc = sum.ref;
    let stopped_at = emit_range(10u32)# {
        visit(n) => {
            if n == 4u32 {
                resume false;
            }
            acc.* += n;
            true
        },
    }
    -- 累加 0 + 1 + 2 + 3 = 6，并在 n == 4 时停止。
    assumes stopped_at == 4u32 and sum == 6u32;
}
```

`inline effect` 受两条严格不变量约束：

- **回退语义等价**：若融合无法完成（例如跨越递归、遇到未展开的非 `inline` 被调函数，或面对捕获延续 / 异步处理器），编译器回滚试探性融合，并通过标准 evidence 路径保持完全一致的运行语义。
- **精确求值与清理保序**：请求实参仍只求值一次，非 `Copy` 载荷绝不被提升为 `Copy`，处理器分支内的提前 `return` / `break` 退出依然按确定性的词法逆序执行 `Drop`。

## 实战剖析：基于 `inline effect` 的标准 `Iterator` 协议

Flurry 的标准迭代协议位于 [`library/builtin/protocols/iterator.fl`](../../../library/builtin/protocols/iterator.fl)，正是直接建立在 `inline effect` 之上。它不强迫每条适配器流水线都维护一个外部拉取（pull）状态机，而是为推送式（push）迭代声明了单一泛型内联效应：

```flurry
-- 摘自 library/builtin/protocols/iterator.fl
pub inline effect emit_item(value: T) where T;

pub trait Iterator {
    assoc Item: Type;

    inline fn iterate(self) -> #emit_item<Item> void;

    inline fn foreach(self, f: %c fn(Item))
    where
        c: Type.vars.Closure,
        requires repeatable(f),
    {
        self.iterate()# {
            emit_item(value) => f(value),
        }
    }
}
```

每一个推送适配器——`map`、`filter`、`filter_map`、`map_while`、`flatten`、`chain`、`take`、`enumerate`，以及 `fold`、`nth`、`last` 等消费者——都只需把内层 `iterate()` 包裹在一个内联 `emit_item` 处理器中重新发射变换后的元素（或在满足停止条件时提前 `return`，由 `Drop` 确定性地清理跳过项与剩余源状态）。

```flurry
test inline_iterator_pipeline {
    let first: ?u32 = 10u32;
    let second: ?u32 = 25u32;
    let third: ?u32 = 40u32;

    var total = 0u32;
    let acc = total.ref;
    first.into_iter()
        .chain(second.into_iter())
        .chain(third.into_iter())
        .map(|x| x * 2u32)
        .foreach(|v| do {
            acc.* += v;
        });

    assumes total == 150u32;
}
```

编译时，整条 `chain` -> `map` -> `foreach` 管线会联合展开为嵌套的局部循环与条件分支，不残留任何 `emit_item` 处理器节点。对于必须同步步进两条独立流的锁步操作（如 `zip` 或 `peekable`），`builtin` 将推送式 `Iterator` 与拉取式 `StepIterator` 配套使用。

## 本章要点

- 用 `^attrs.effects.direct_passing` 承载零参环境上下文：供应分支在安装时仅运行**一次**，值沿调用图隐式传递，且 `effect enum` 变体支持单字段投影与作用域覆盖。
- 将 `direct_passing` 上下文槽与普通直接效应组合，即可在不引入全局状态的前提下完成依赖注入与结构化日志。
- 在热路径上对生产者与处理器使用 `inline effect`：编译器将封闭的直接安装融合为局部控制流，同时严格保留求值次数、`Drop` 析构顺序以及无法融合时的无损回退。
- Flurry 标准库的 `Iterator` 协议（`emit_item`）正是这一机制的大规模实践，将多级适配器流水线融合为零逐项动态分派的局部代码。

---

**导航：** [← 27. 代数效应与处理器](27-algebraic-effects-and-handlers.md) · [教程目录](README.md) · [29. 定界延续与协作式异步控制流 →](29-delimited-continuations-and-structured-async.md)

**延伸阅读：** [安装时求值与直接传递](../docs/algebraic-effect-and-delimited-continuation/direct-passing.md) · [操作声明与 `inline effect` 融合](../docs/algebraic-effect-and-delimited-continuation/algebraic-effect.md) · [Builtin Iterator 实现](../../../library/builtin/protocols/iterator.fl) · [Iterator 语义说明](../../../library/builtin/iterator.md)
