# 04. 原生可选类型与错误结果

**语言：** [English](../../../tutorial/04-optionals-and-error-handling.md) · 简体中文

Flurry 直接在类型系统中原生建模“值可能缺失”和“可恢复失败”，而不借助标准库中的 `Option` 或 `Result` 枚举：

- **`?T`** 表示可能缺失（`null`）的 `T` 类型值。
- **`!E T`** 与 **`![E1, E2] T`** 表示要么成功产出 `T`，要么返回错误行中某一种带类型错误的结果。

两者在类型侧都采用前缀类型构造器，在值侧都采用后缀传播与消除运算符（`?`、`!`、`! { ... }`）。本章介绍如何清晰地构造、传播、匹配与消除这两种原生限定类型。

## 原生可选类型（`?T`）

类型为 `?T` 的值要么是一个存在的 `T`，要么是 `null`。

- **存在值：** 当周围上下文（返回类型、函数参数、结构体字段或类型标注）期望 `?T` 时，任意类型为 `T` 的表达式都会直接注入 `?T`。后缀 `?` **仅**用于传播和模式匹配，绝不用于构造存在的可选值。
- **缺失值：** `null` 在期望的 `?T` 类型的最外层构造一个缺失值。脱离目标类型上下文的裸 `let x = null;` 会被编译器拒绝。

```flurry
fn retry_limit(profile: str) -> ?u32 {
    profile match {
        "fast" => 0u32,      -- 0 是合法的存在值，与 null 明确区分
        "standard" => 3u32,
        _ => null,
    }
}

-- 编译期错误：无法从裸 `null` 推断 `?T` 中的 `T`
-- let unknown = null;
```

### 嵌套可选类型绝不自动扁平化

每一层 `?` 都是独立可区分的。当一个具体类型为 `?T` 的表达式传入期望 `??T` 的位置时，整个 `?T` 值会被包裹进外层的存在层。这使三态更新模型无需额外包装枚举即可清晰表达：

```flurry
fn describe_patch(patch: ??u32) -> str {
    patch match {
        null => "no change",
        inner? => inner match {
            null => "clear setting",
            limit? => if limit == 0u32 { "disable retries" } else { "set limit" },
        },
    }
}

fn demo_nested() -> Tuple<str, str, str> {
    let clear_limit: ?u32 = null;
    let set_limit: ?u32 = 5u32;
    (
        describe_patch(null),         -- "no change"（外层为 null）
        describe_patch(clear_limit),  -- "clear setting"（外层存在，内层为 null）
        describe_patch(set_limit),    -- "set limit"（外层存在，内层为 5）
    )
}
```

### 传播与消除 `?T`

日常处理 `?T` 主要有四种方式：

1. **后缀传播（`expr?`）：** 在返回 `?U` 的函数内，`expr?` 若有值则解包得到 `T`，若为 `null` 则立即返回 `null`。
2. **可失败绑定（`let v? = expr else { ... }` 或 `if expr is v? do { ... }`）：** 在局部提取值，并显式给出回退或提前退出路径。
3. **穷尽 `match`：** 同时匹配 `v?` 与 `null`。
4. **辅助方法（`OptionalOps`）：** `.unwrap_or(fallback)`、`.unwrap_or_else(|| ...)`、`.map(...)`、`.and_then(...)`、`.is_some()`、`.is_none()` 以及 `.contains(expected)`。

```flurry
fn total_attempts(profile: str) -> ?u32 {
    let retries = retry_limit(profile)?; -- 未知 profile 时直接返回 null
    retries + 1u32
}

fn effective_retries(profile: str) -> u32 {
    retry_limit(profile).unwrap_or(1u32)
}
```

## 原生错误结果（`!E T` 与 `![E1, E2] T`）

可恢复错误以带标签的值沿常规调用栈返回，既不展开栈异常，也不捕获延续。

### 声明错误类型与构造错误值

错误类型就是普通的 `enum` 声明（Flurry 没有 `error Foo {}` 声明语法）。按照 Flurry 命名规范：

- **错误类型名**采用 `PascalCase` 且以 `Err` 结尾（如 `ParseErr`、`IoErr`、`ConfigErr`）。
- **错误枚举变体**采用 `PascalCase`（如 `EmptyInput`、`OutOfRange`、`NotFound`），在视觉上与采用 `snake_case` 的普通枚举变体清晰区分。

使用 `error expr` 构造错误结果；成功路径直接返回普通 `T` 值即可：

```flurry
enum InputErr {
    Missing,
}

enum ParseErr {
    InvalidDigit,
    OutOfRange,
}

fn parse_port(raw: ?str) -> ![InputErr, ParseErr] u16 {
    let text? = raw else {
        return error InputErr.Missing;
    }
    return error ParseErr.InvalidDigit while text.is_empty();
    let parsed = text.parse<u16>()! {
        _ => return error ParseErr.InvalidDigit,
    }
    return error ParseErr.OutOfRange while parsed == 0u16;
    parsed
}
```

### 传播错误（`expr!`）

后缀 `!` 对 `expr` 求值一次：成功时产出解包后的 `T`；失败时立即退出当前函数，并将错误嵌入当前函数的返回错误行中（例如 `!ParseErr u16` 可以自然嵌入 `![InputErr, ParseErr] u16`）。

> **条件表达式语法提示：** 由于 `! { ... }` 会开启错误消除块，当 `if` 条件以 `!` 结尾时，务必加上圆括号：
> ```flurry
> if (is_ready()!) {
>     start();
> }
> ```
> 若写成 `if is_ready()! { ... }`，`! { ... }` 会被解析为附着在 `is_ready()` 上的错误消除块。

### 局部错误消除（`expr! { ... }`）

使用后缀 `expr! { ... }` 可以在局部处理错误，同时让成功值 `T` 零样板地直接穿透。有两条关键规则必须牢记：

1. **普通分支直接匹配解包后的错误载荷**——在 `! { ... }` 的分支模式前**不要**写 `error` 前缀。
2. **部分消除会自动传播剩余错误：** 若输入错误行中的某种错误未被分支覆盖（且没有后置 `catch`），该剩余错误会继续向外传播至当前函数的返回错误行。

```flurry
fn parse_port_default_missing(raw: ?str) -> !ParseErr u16 {
    -- 在局部消化 InputErr；剩余的 ParseErr 继续向外传播
    parse_port(raw)! {
        InputErr.Missing => 8080u16,
    }
}

fn parse_port_or_fallback(raw: ?str) -> u16 {
    -- 消除 ![InputErr, ParseErr] 中的全部错误，结果退化为普通 u16
    parse_port(raw)! {
        InputErr.Missing => 8080u16,
        ParseErr.InvalidDigit => 8080u16,
        ParseErr.OutOfRange => 443u16,
    }
}
```

处理分支本身也可以返回或转译为新的错误（如 `error ServiceErr.BadConfig`）；`! { ... }` 的输出错误行等于“未覆盖的输入错误”与“各分支新产生的错误”的并集。

### 前置与后置 `catch` 分支

在 `expr! { ... }` 内部（并且**仅**在 `! { ... }` 内部——不存在独立的后缀 `catch {}` 或 `.catch(...)`），你可以在普通分支之前至多写**一个前置 `catch`**，在普通分支之后至多写**一个后置 `catch`**。

两种 `catch` 绑定的都是**完整的原始错误限定值**（`!E T`），并且都**仅在错误路径**上执行（成功路径绝不触发）：

| 位置 | 触发时机 | 典型用途 |
|---|---|---|
| **前置 `catch`**（位于普通分支之前） | 在测试普通分支之前，对**所有**错误优先执行 | 统一日志记录、指标上报或提前退出（`return` / `break`） |
| **普通分支** | 按源码顺序匹配解包后的错误载荷 | 针对性错误恢复；首个命中的分支即完成消除 |
| **后置 `catch`**（位于普通分支之后，或作为唯一分支） | **仅当没有任何普通分支匹配时**才执行 | 兜底回退、重试 `continue` 或原样向上返回 |

```flurry
use std.prelude.*;

fn load_port_logged(raw: ?str) -> u16 {
    parse_port(raw)! {
        catch _ => eprintln("port parse failed"),    -- 前置：任意错误都会先执行
        InputErr.Missing => 8080u16,                 -- 命中 Missing 后跳过后置 catch
        catch _ => 443u16,                           -- 后置：仅在所有普通分支都未命中时执行
    }
}
```

跟踪 `load_port_logged` 的三种输入：
- `raw = "9000"`：直接返回 `9000u16`，前置/后置 `catch` 与普通分支均不执行。
- `raw = null`（`InputErr.Missing`）：打印 `"port parse failed"`，命中 `InputErr.Missing`，返回 `8080u16`。后置 `catch` **不会**执行。
- `raw = "abc"`（`ParseErr.InvalidDigit`）：打印 `"port parse failed"`，未命中 `InputErr.Missing`，随后执行后置 `catch` 并返回 `443u16`。

```flurry
-- 编译期错误：
-- 1. 将 catch 放在普通分支之间：
-- parse_port(raw)! {
--     InputErr.Missing => 8080u16,
--     catch _ => 0u16,
--     ParseErr.InvalidDigit => 80u16,
-- }
-- 2. 在不返回错误的函数中留下未覆盖的错误：
-- fn bad_uncovered(raw: ?str) -> u16 {
--     parse_port(raw)! { InputErr.Missing => 8080u16 } -- ParseErr 未覆盖
-- }
```

此外需要注意资源安全：如果错误携带非 `Copy` 载荷，在前置 `catch` 中将其按值移走、而后续普通分支或后置 `catch` 仍需要观察该错误时，编译器会静态拒绝——此时应使用 `_` 或借用指针进行观测。

### 使用 `match` 同时处理成功与失败

当成功分支与错误分支都需要把结果转换为另一种类型时，使用普通后缀 `match`，并用 `val!` 匹配成功值、`error pat` 匹配错误（对单错误 `!E T` 也可以使用 `ErrorResultOps<T, E>` 提供的 `.is_ok()`、`.is_err()`、`.ok()`、`.err()`、`.unwrap_or(...)`、`.contains(...)`、`.contains_err(...)` 等辅助方法）：

```flurry
fn format_status(raw: ?str) -> str {
    parse_port(raw) match {
        port! => if port == 443u16 { "https" } else { "custom" },
        error InputErr.Missing => "missing",
        error ParseErr.InvalidDigit => "bad syntax",
        error ParseErr.OutOfRange => "port zero",
    }
}
```

## 本章要点

- `?T` 与 `!E T` / `![E1, E2] T` 是原生限定类型，Flurry 不提供 `Option` 或 `Result` 枚举。
- `null` 依赖目标 `?T` 上下文；`??T` 层级绝不扁平化；后缀 `x?` 用于传播缺失，`pat?` 用于匹配存在值。
- 错误枚举采用 `PascalCase` 且以 `Err` 结尾的类型名和 `PascalCase` 变体名；用 `error E.Variant` 构造、`x!` 传播、`expr! { ... }` 局部消除。
- 在 `expr! { ... }` 内部，普通分支直接匹配解包后的载荷（不带 `error` 前缀）；前置 `catch` 对每个错误先执行；后置 `catch` **仅**在无普通分支匹配时执行。
- 在 `match` 中需要同时对成功与失败分支变换类型时，使用 `val!` 与 `error pat`。

---

**上一章：** [03. 控制流、后缀匹配与跳转守卫](03-control-flow-and-pattern-matching.md) · **目录：** [教程首页](README.md) · **下一章：** [05. 数组、切片、动态数组与文本](05-slices-arrays-vectors-and-strings.md)

**权威参考：** [可选类型](../docs/type/qualified-types/optional-type.md) · [错误结果、传播与 `catch`](../docs/algebraic-effect-and-delimited-continuation/error-handling.md) · [错误行与效应行](../docs/type/rows.md) · [惯用代码风格](../docs/style/idiomatic-code.md)
