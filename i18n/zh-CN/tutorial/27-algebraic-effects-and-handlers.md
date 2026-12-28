# 27. 代数效应与处理器

**语言：** [English](../../../tutorial/27-algebraic-effects-and-handlers.md) · 简体中文

系统编程中反复出现同一个耦合难题：核心业务逻辑需要某项外部能力——读取时钟、上报结构化观测数据、加载配置或查询存储——但如果直接硬编码全局单例，测试就会变得脆弱；如果在调用链的每一层签名里手工透传回调函数，整个调用图又会被样板参数淹没。

Flurry 的代数效应（algebraic effect）系统将计算“**请求什么**”与调用方“**如何满足该请求**”彻底解耦。函数在返回类型的效应行中声明所需操作（`#[op1, op2] T` 或 `#Group T`），通过后缀 `#` 发起请求，并把具体实现交由外围处理器（`expr# { ... }` 或 `expr.use(handler)`）决定。本章讲解效应声明、直接处理器、外层转发、可复用处理器对象，以及效应与错误结果之间的严格边界。

## 声明与触发效应

效应操作只声明签名、不写函数体，并以分号结束；省略返回类型时默认为 `void`。一组相关操作可以归入 `effect enum`，每个变体保留各自独立的参数列表与返回类型：

```flurry
effect next_id() -> u32;

effect enum Telemetry {
    log(level: u8, message: str),
    sample_rate() -> u32,
}

fn record_event(name: str) -> #[next_id, Telemetry] u32 {
    let id = next_id()#;
    let rate = Telemetry.sample_rate()#;
    if id % rate == 0u32 {
        Telemetry.log(1u8, name)#;
    }
    id
}
```

发起效应请求时，在操作调用后附带后缀 `#`（如 `next_id()#`、`Telemetry.log(1u8, name)#`）。效应行的组合遵循三条规则：

- **完整实例化身份**：泛型效应遵循常规 `where` 子句（例如 `effect emit(value: T) where T;`）。不同实参的实例化（如 `emit<u32>` 与 `emit<bool>`）在效应行中是彼此独立的效应标签，不会仅凭操作名混为一谈。
- **幂等重数**：函数体内调用零次、一次或十次 `next_id()#`，在效应行中都只记为一项 `next_id` 需求。
- **细粒度操作组投影**：`#Telemetry` 许可 `Telemetry` 下的全部变体，而 `#Telemetry.log` 仅许可 `Telemetry.log`。只需处理 `#Telemetry.log` 的调用方不必为 `Telemetry.sample_rate` 提供实现。

## 直接处理器、`resume` 与外层环境

最简洁的处理形式是通过后缀 `expr# { ... }` 安装**直接处理器（direct handler）**。当分支返回操作声明的结果类型 `Y` 时，控制流立即回到请求点继续执行，当前处理器保持安装状态：

```flurry
use std.prelude.*;

effect scale(value: u32) -> u32;

fn sum_scaled() -> #[scale] u32 {
    let a = scale(0u32)#;
    let b = scale(4u32)#;
    a + b
}

test direct_handler_and_resume {
    var calls = 0u32;
    let counter = calls.ref;
    let total = sum_scaled()# {
        scale(value) => {
            counter.* += 1u32;
            if value == 0u32 {
                resume 1u32;
            }
            value * 2u32
        },
    }
    assumes total == 9u32 and calls == 2u32;
}
```

这段示例展示了直接处理器的四项核心行为：

1. **持续安装**：响应 `scale(0u32)#` 不会卸载处理器；随后的 `scale(4u32)#` 仍进入同一个处理器，并将 `calls` 递增至 `2u32`。
2. **用 `resume` 提前结束单次分支**：`resume 1u32;`（返回 `void` 的操作则写 `resume;`）向请求点交付 `1u32` 并仅退出本次分支调用，处理器对后续请求继续生效。
3. **借用调用方局部状态**：直接处理器分支可通过 `.ref` 指针修改调用方局部变量（`counter.* += 1u32;`）。在处理器激活期间，编译器禁止对被捕获的指针变量本身重新绑定，但在安装之前或完成之后重新绑定是允许的。
4. **词法作用域的 `return`、`break` 与 `continue`**：处理器分支内的控制流跳转指向安装点所在的外层函数或外层循环，并在退出前按确定顺序对被放弃的被调方执行 `Drop` 清理。

每个处理器分支都在安装点所处的**外层**效应环境中执行。如果内层 `scale` 处理器在自己的分支体内再次调用 `scale(...)#`，该请求会路由给更外一层的 `scale` 处理器，绝不会递归回环到自身：

```flurry
fn with_offset() -> #[scale] u32 {
    sum_scaled()# {
        scale(value) => {
            let base = scale(value)#;
            base + 1u32
        },
    }
}

test layered_forwarding {
    let result = with_offset()# {
        scale(value) => value * 2u32,
    }
    -- 第一次请求：(0 * 2) + 1 = 1；第二次请求：(4 * 2) + 1 = 9。
    assumes result == 10u32;
}
```

由于内层分支在外层环境中调用了 `scale(value)#`，`with_offset` 的返回类型仍须声明 `#[scale] u32`。类型系统精确追踪嵌套层级的出现顺序（occurrence order），保证遮蔽与转发始终确定。

## 部分处理、守卫与自动转发

处理器分支可以使用模式和 `if` 守卫只拦截部分请求。当没有任何分支匹配——或守卫求值为 `false`——该请求会原样转发给更外一层处理器，且不会卸载内层处理器：

```flurry
effect adjust(value: u32) -> u32;

fn three_requests() -> #[adjust] u32 {
    let a = adjust(2u32)#;
    let b = adjust(9u32)#;
    let c = adjust(4u32)#;
    a + b + c
}

fn boost_small() -> #[adjust] u32 {
    three_requests()# {
        adjust(v) if v < 5u32 => v * 10u32,
    }
}

test guarded_partial_handler {
    let total = boost_small()# {
        adjust(v) => v + 1u32,
    }
    -- 20（内层拦截）+ 10（转发至外层）+ 40（仍由内层拦截）= 70。
    assumes total == 70u32;
}
```

部分处理**仅在**外层存在可接手剩余请求的处理器时才合法。若未覆盖的请求在外层没有供应方，编译器直接报错拒绝：

```flurry
-- 编译期错误：`adjust` 存在未被覆盖的请求，且没有外层处理器接手。
fn missing_outer_handler() -> u32 {
    adjust(2u32)# {
        adjust(0u32) => 10u32,
    }
}

-- 编译期错误：调用了 `adjust`，但返回类型未声明 `#adjust`。
fn undeclared_effect() -> u32 {
    adjust(1u32)#
}
```

## 通过 `handles` 与 `.use(handler)` 封装可复用处理器

内联 `# { ... }` 代码块适合表达局部策略；而携带状态的可复用处理器、测试替身策略、栈池以及异步运行时，则封装为实现 `builtin.HandleEffect`、`builtin.HandleError` 等能力 trait 的普通类型。

绑定处的 `handles` 注解用于约束并标明该对象具备哪些处理能力，后缀 `.use(handler)` 则把该具体实例显式接入目标计算：

```flurry
use builtin.HandleError;

enum LimitErr {
    TooLarge(u32),
}

struct ClampTo {
    limit: u32,
}

impl HandleError<LimitErr, u32> for ClampTo {
    fn handle_error(*self, err: LimitErr) -> u32 {
        err match {
            .TooLarge(_) => self.limit.*,
        }
    }
}

fn checked_count(value: u32) -> !LimitErr u32 {
    if value <= 8u32 { value } else { error LimitErr.TooLarge(value) }
}

test explicit_use_installation {
    let policy handles LimitErr = ClampTo { limit: 8u32 }
    let clamped = checked_count(12u32).use(policy);
    assumes clamped == 8u32;
}
```

声明 `let policy handles LimitErr = ...` **绝不会**把 `policy` 全局或隐式安装到周围语句中；安装严格发生在 `.use(policy)` 处。多项能力可用 `and` 组合（`let h handles CapA and CapB = ...`），各入口共享同一个处理器实例，并在离开作用域时统一清理一次。

标准库在 [`std.time.Clock`](../../../library/std/time/clock.fl) 中采用了完全相同的模式：`Clock` 是一个 `pub effect enum`，包含 `now() -> Instant`、`system_now() -> SystemTime` 与 `sleep(dur: Duration) -> void`，并配套零大小的 `SystemClock` 处理器（以及 `with_system_clock` 辅助函数），让依赖时间的代码在生产环境对接宿主操作系统时钟，在测试中无缝替换为确定性的虚拟时钟。

## 精确边界：效应（`#Eff`）与错误结果（`!E T`）

效应与错误各自解决不同层次的问题，在 Flurry 的类型系统与 ABI 上保持严格分离：

| 机制 | 语法与限定符 | 请求点发生的行为 | 执行与 ABI 模型 |
|---|---|---|---|
| 错误限定结果 | `!E T`、`![E1, E2] T`、`expr!`、`expr! { ... }` | 短路退出，将带标签的错误载荷沿调用栈返回 | 带标签的返回值；零效应行条目，无处理器分派 |
| 直接代数效应 | `#Eff T`、`#[op1, op2] T`、`op(...)#`、`expr# { ... }` | 向外围处理器请求结果值 `Y`，随后在被调方内部继续执行 | 在外层环境中按 evidence 传递调用处理器 |

当函数同时使用两者时，组合限定符的顺序永远是**效应在外、错误在内**：`#Eff !E T`。

```flurry
enum ParseErr {
    Empty,
}

effect read_token() -> str;

fn parse_non_empty() -> #[read_token] !ParseErr str {
    let token = read_token()#;
    if token == "" {
        return error ParseErr.Empty;
    }
    token
}

test compose_effect_and_error {
    let outcome = parse_non_empty()# {
        read_token() => "",
    }
    let resolved = outcome! {
        ParseErr.Empty => "fallback",
    }
    assumes resolved == "fallback";
}
```

上例中，`# { ... }` 先消去 `read_token` 并产出 `!ParseErr str`，随后的 `! { ... }` 再消去 `ParseErr`。效应处理器绝不会静默吞掉 `!E` 错误。

效应操作自身也可以声明带错误限定的返回类型（如 `effect try_read() -> !InputErr u32;`），此时在处理器分支中返回 `error InputErr.Missing` 是对该结果类型 `Y` 的合法交付。反之，若效应声明的是普通返回类型，在分支中返回错误会在编译期被拒绝：

```flurry
enum InputErr {
    Missing,
}

effect plain_read() -> u32;

-- 编译期错误：`plain_read` 期望返回 `u32`，而非 `!InputErr u32`。
fn bad_error_delivery() -> u32 {
    plain_read()# {
        plain_read() => error InputErr.Missing,
    }
}
```

## 本章要点

- 用 `effect op(...) -> R;` 或分组的 `effect enum Name { ... }` 声明效应操作，用 `op(...)#` 发起请求，并用 `expr# { ... }` 或 `expr.use(handler)` 安装处理器。
- 效应行追踪完整实例化后的操作身份（区分 `emit<u32>` 与 `emit<bool>`）、嵌套层级的出现顺序以及幂等重数。
- 处理器分支在安装点的**外层**环境中执行，因此变换型处理器可以向外层转发而不自递归，带守卫的部分处理器也能在保持安装的同时转发未命中请求。
- 保持 `#Eff` 与 `!E T` 的清晰分界：组合类型写作 `#Eff !E T`（效应在外、错误在内），错误结果始终保留零捕获的带标签返回 ABI。

---

**导航：** [← 26. 前端宏与全栈可编程选型指南](26-frontend-macros-and-metaprogramming-map.md) · [教程目录](README.md) · [28. 零开销效应：Direct Passing 与 inline effect →](28-zero-overhead-effects-direct-passing-and-inline.md)

**延伸阅读：** [代数效应总览](../docs/algebraic-effect-and-delimited-continuation/index.md) · [操作声明与直接处理](../docs/algebraic-effect-and-delimited-continuation/algebraic-effect.md) · [处理能力与接口接入](../docs/algebraic-effect-and-delimited-continuation/handling-capability.md) · [错误结果与 `catch`](../docs/algebraic-effect-and-delimited-continuation/error-handling.md)
