# Handler 的类型与恢复契约

**语言：** [English](../../../../docs/type/handlers.md) · 简体中文

## Intro

Handler 规定当一段计算发生错误或请求外部效应操作时，控制流应当如何拦截、转换并继续执行。这一机制源自代数效应（algebraic effects）与限定 continuation 理论：它将“计算需要什么能力”与“该能力在调用栈外围如何兑现”彻底解耦，使错误处理、状态管理、依赖注入与协作式并发都能在统一的类型系统下获得结构化抽象。

要准确理解并正确设计 handler 的类型规则，最关键的是**分清三个截然不同的结果类型**（操作返回值 `Y`、主体正常结果 `A` 与整个 handler 最终输出 `B`），同时区分三种本质不同的控制流形态：

1. **错误分支处理（`!`）**：错误一旦发生即中止主体剩余计算，分支产生的结果直接作为整个处理块的输出 `B`，不存在“交回失败点继续执行”的恢复路径；
2. **直接返回的效应处理（`#` 无显式恢复）**：处理分支算出操作返回值 `Y` 后直接交回效应调用点，主体在原 handler 保护下继续执行，可零分配地降码为普通函数调用；
3. **可恢复的 deep handler（显式单次 continuation）**：处理分支显式获得一次性恢复权 `k`，既可以选择放弃剩余计算提前交付 `B`，也可以把 `Y` 交给 `k` 重新安装当前 handler 并继续主体，甚至按可达性契约在栈池边界内暂存或转交 `k`。

因此，绝不能把所有 handler 都粗糙地理解成“从行里删掉一个名字”。本篇系统规定上述三类 handler 的完整类型契约、转发与路由规则、栈池安全边界及运行时执行语义。

## 语法

表面源码中，错误处理器与效应处理器分别使用后缀 `! { ... }` 与 `# { ... }` 语法：

~~~text
error_handle -> expr! { error_arm* }
effect_handle -> expr# { case_arm* }
case_arm -> pattern => (block | statement)
~~~

后文正式定义与运行时执行模型中使用的 `k`、`Comp`、`Error`、`Return`、`Request` 与 `Handle` 均为说明内部类型规则与操作语义的**理论/内部记号**，并不在源码层定义公开的 continuation API 或新的正常完成分支语法。

## 正式定义

底层处理能力由[trait 协议配合 elaboration](../traits/protocols.md#处理能力)接入类型系统。以下正式类型关系严格约束接入后的结果交付、行消去、恢复路径与转发行为。

### 三个彼此独立的结果类型

在检查任意 handler 时，必须将以下三个结果类型严格区分，切忌混用：

| 记号 | 精确语义角色 | 典型类型示例 |
|---|---|---|
| `Y` | 单次效应操作返回给**效应调用点**的结果类型（由 `effect` 操作签名固定） | 如 `effect read_number() -> u32;` 中的 `u32` |
| `A` | 被处理主体**正常完成**（未因未恢复中断退出）时交付的结果类型 | 如 `both_small()` 返回的 `bool` |
| `B` | 整个 handler 表达式**最终交付给外层**的结果类型 | 默认 `B = A`；显式提供正常完成转换时可与 `A` 不同 |

默认情况下，handler 透明保留主体正常结果，即 `B = A`。若希望将正常结果从 `A` 变换为另一个类型 `B`，必须明确提供正常完成路径的转换规则，**绝不能**仅通过修改某个 effect 分支的返回类型就擅自改变 `B`。无论 `A` 与 `B` 如何变换，操作签名中规定的返回值类型 `Y` 始终保持不变。

### 错误处理（Error Handler）的类型契约

检查错误处理表达式 `expr! { ... }` 时，先通过行拆解将主体类型拆分为 `Error(⟨e:P | ρ⟩, A)`，其中 `P` 为被处理错误 `e` 的载荷类型，且必须满足唯一标签前提 **`Lacks(ρ, e)`**。完整类型关系如下：

~~~text
success : A -> Error(σ, B)
on_e    : P -> Error(σ, B)
forward : EmbedError(ρ, σ)
result  : Error(σ, B)
~~~

逐条解读其语义边界：

- **正常路径 `success`**：主体未发生错误时，正常结果 `A` 经由 `success` 进入最终类型 `Error(σ, B)`；
- **拦截路径 `on_e`**：主体抛出错误 `e` 时，剩余主体代码不再执行，载荷 `P` 交给处理分支 `on_e` 并直接产出整个处理块的结果 `Error(σ, B)`；
- **余行转发 `forward`**：主体产生的其余未处理错误 `ρ` 保持各自完整错误身份与载荷，按 `EmbedError(ρ, σ)` 确定性嵌入输出错误行 `σ`；
- **输出行 `σ` 的独立性**：`σ` 独立于被剥离后的余行 `ρ`——处理分支 `on_e` 完全可以产生新的错误类型，甚至重新抛出一个同类型的 `e`，只要它们全部合法包含于最终输出行 `σ` 中即可。

### 直接返回的效应处理（Direct-Returning Effect Handler）

当效应操作签名为 `X -> Y`，且处理分支属于直接返回形式（不需要中止主体或暂存恢复权）时，分支类型为：

- `on_a : X -> Comp(ε, Y)`

语义要点如下：

1. **分支在当前 handler 边界之外执行**：处理分支自身如果发起了任何效应请求（包括与当前被处理效应**同名**的效应），该请求绝不会回落到当前 handler 自身，而是在外层允许行 `ε` 中取得处理入口。
2. **返回调用点继续执行**：分支计算得到类型为 `Y` 的结果后，直接交回主体中触发该效应的调用点，主体在当前 handler 保护下继续执行后续语句。
3. **零 continuation 分配开销**：这种最常见的直接返回形式无需在源码暴露 continuation，后端可直接降码为普通环境参数与函数调用/返回（见[直接传递](../algebraic-effect-and-delimited-continuation/direct-passing.md)）。函数类型中出现 `#effect` 绝不意味着每次调用都必须分配堆上栈帧或恢复对象。

### 可恢复的 Deep Handler 与栈池安全契约

当处理机制需要显式操作延续控制流（中断、延迟恢复或非尾恢复）时，遵循 **deep handler** 的完整类型规则：

~~~text
body        : Comp(⟨a | ε⟩, A)
on_return   : A -> Comp(ε, B)
operation a : X -> Y
resume k    : Y -> Comp(ε, B)
on_a        : (X, k) -> Comp(ε, B)
result      : Comp(ε, B)
~~~

深入剖析其中的六条核心契约：

1. **外边界执行与深层重装（Deep Re-installation）**：处理分支 `on_a` 位于当前 handler 边界之外执行；一旦调用 `resume k(y)` 恢复主体，系统会自动把**当前 handler 重新安装**在恢复后的主体之上，因此主体后续再次发出的同一层 `a` 请求仍由当前 handler 拦截处理。
2. **允许同名外层共存（无 `Lacks` 要求）**：与错误行不同，外层效应行 `ε` 完全可以继续包含同标签 `a`，**不要求** `Lacks(ε, a)`。当前 handler 仅消去所选中的那一层 occurrence，更外层的同名效应层依然完整保留。
3. **单次恢复（One-Shot）与仿射性**：恢复权 `k` 严格为**单次使用（one-shot）**且**不可复制**；如果恢复后的主体再次挂起，会产生一个全新的 continuation，绝不能对同一个 `k` 调用两次恢复。
4. **可达性与栈池逃逸约束（DR-0018）**：continuation 能否逃逸出原 handler 安装位置，由实际可达性依赖（`&e`）静态判定——只要其运行所需的栈存储与捕获环境保持有效，continuation 可以跨越原安装作用域被保存或转交。当通过 `.use(pool)` 绑定显式栈池时（DR-0018）：
   - `std.runtime.StackPool` 为 `pub unsafe trait`；
   - `acquire_stack(*self, min_bytes: usize) -> &self !StackPoolErr StackSlot` 的返回类型携带 `&self` 可达性依赖，从类型系统层面**静态阻止**逃逸的 continuation 活过其来源栈池的生命周期；
   - 栈溢出保护及 `BoundedStackPool` / `GuardedStackPool` 的具体安全契约见[效应 ABI](../algebraic-effect-and-delimited-continuation/effect-abi.md#stackpool-安全与栈界契约dr-0018-选项-1)。
5. **恢复点环境供应与放弃清理**：调用恢复时，系统重新安装内部处理关系，并从**恢复点**的当前上下文供应外层效应入口；与此同时，主体中已保存的普通局部变量值与固定对象身份保持不变。若处理分支选择放弃（drop）continuation 而不恢复，系统通过一条**隐藏中止通道**沿挂起栈帧逆序执行所有尚存责任的清理（`Drop`），该清理通道与用户可见的 `!E T` 错误结果 ABI 完全独立。
6. **尾恢复与原始 `builtin.Continuation` 边界**：语言级 `resume` 保证尾恢复语义；显式非尾恢复则保留等待最终结果 `B` 的后继上下文。底层 `builtin.Continuation` 不带公开类型参数，对它执行的原始显式操作必须严格履行 `unsafe` 契约，绝不能仅仅因为它们共享统一的底层类型名 `builtin.Continuation` 就推导任意类型载荷都可安全恢复。完整多提示（multi-prompt）语义见[多提示限定 continuation](../algebraic-effect-and-delimited-continuation/multi-prompt-delimited-continuation.md)。

### 部分处理、词法路由与向外转发

在含开放效应行的高阶组合器与部分处理场景中，必须守住以下四条路由健全性规则：

| 场景 | 正确路由与类型契约 | 禁止的错误行为 |
|---|---|---|
| **高阶组合器内部安装同名处理器** | 开放效应行参数的处理入口由调用者按词法环境交付；组合器自身发起的请求走内部处理器，而传入回调仍使用调用者交付的入口 | 即使行参数实例化后包含与内部处理器同名的操作，也**绝不能**被组合器内部最近安装的处理器劫持 |
| **显式向外转发** | 必须保留跨越了哪一层的精确路由证据 | 仅知道目标外层行“包含该操作”不足以决定唯一路由 |
| **缺失分支或 guard 未覆盖** | 未被当前 handler 匹配覆盖的请求必须具备合法的向外转发证据，且输出效应行必须保留该可能逃逸的标签 | 当外层缺少对应处理入口时必须静态拒绝，不可静默丢弃 |
| **转发后的恢复包装** | 当转发请求到达外层并由外层提供 `Y` 后，被挂起的主体仍应在**当前内层 handler** 保护下继续执行 | 转发携带的恢复路径必须重新包裹当前 handler，**绝不能**只传递裸 continuation 导致后续请求脱离当前 handler |

此外，handler 本身的构造表达式、安装动作以及各个处理分支体内部的行为（内存访问、错误、自身效应）必须分别在它们各自所处的表达式环境中独立检查，**绝不**因为该 handler 能够处理主体的某个标签，就提前擦除 handler 自身在构造或分支体中触发的同类标签。

## 常见示例

### 区分 `Y`、`A`、`B` 与同名效应的内外嵌套路由

下面的程序有意令单次操作返回值 `Y` 为 `u32`，而主体正常完成结果 `A`（以及默认保留的 `B`）为 `bool`，使三者在类型上清晰区分，同时验证内层分支向外请求同名效应的精确执行顺序：

~~~flurry
effect read_number() -> u32;

fn both_small() -> #[read_number] bool {
    let first = read_number()#;
    let second = read_number()#;
    first < 10 and second < 10
}

fn checked_with_outer_input() -> #[read_number] bool {
    both_small()# {
        read_number() => {
            println("inner request");
            let outside = read_number()#;
            outside / 2
        },
    }
}

test {
    let accepted = checked_with_outer_input()# {
        read_number() => {
            println("outer request");
            12
        },
    }
    println("accepted: {}", accepted);
}
~~~

运行输出顺序严格如下：

~~~text
inner request
outer request
inner request
outer request
accepted: true
~~~

逐步验证其中的类型与控制流契约：

- 内层每个 `read_number()` 分支计算 `outside / 2` 返回 `6`，这就是交回 `both_small` 调用点的 **`Y: u32`**。
- `both_small` 先后取得 `first = 6` 与 `second = 6`，最终正常完成并产出 `true`，这就是主体的 **`A: bool`**。
- 两层 handler 均采用默认正常返回保留，因此最终交付给 `accepted` 的 **`B`** 也是 `bool`。
- 两次交替打印 `inner request` 与 `outer request` 证明了两点：（1）`both_small` 在第一次请求返回后依然运行在内层 deep handler 的保护下，所以第二次请求再次命中内层；（2）内层分支本身运行在自身边界之外，其发出的 `read_number()#` 准确路由至外层处理器，绝不会递归调用自己。

### 对照错误 handler：中止剩余主体并直接交付替代结果 `B`

对比下面的错误 handler：一旦发生错误，控制流立即跳出 `process_input` 剩余语句，由错误分支直接产出整个表达式的最终结果：

~~~flurry
enum InputErr {
    Missing,
}

fn require_input(present: bool) -> ![InputErr] u32 {
    if present {
        5
    } else {
        error InputErr.Missing
    }
}

fn process_input(present: bool) -> ![InputErr] u32 {
    let value = require_input(present)!;
    println("after input");
    value * 2
}

test {
    let value = process_input(false)! {
        .Missing => 0,
    }
    println("result: {}", value);
}
~~~

这里**只输出** `result: 0`，`"after input"` 根本不会打印。处理分支产出的 `0` 是整个失败计算的最终替代结果 `B`，而不是交回 `require_input(present)` 调用点让 `value * 2` 继续执行的 `Y`。

### 拒绝示例：在效应直接返回分支中返回主体结果类型 `A` 而非操作结果类型 `Y`

接续上文的 `read_number` 与 `both_small` 声明，下面的代码试图在直接返回分支里返回 `bool`（`A`）而非 `u32`（`Y`），应在编译期拒绝：

~~~flurry
-- 拒绝例：read_number() 签名规定操作返回值 Y 为 u32，直接返回分支必须交付 u32 而非 bool。
fn bad_arm_type() -> bool {
    both_small()# {
        read_number() => true, -- 编译错误：期望操作返回值类型 u32，得到 bool
    }
}
~~~

以上效应示例使用直接返回分支，无需在源码显式暴露恢复参数；涉及显式一次性恢复、栈池绑定及逃逸可达性的底层规则遵循本篇“正式定义”与“运行时实现设计引导”，不能从直接返回分支反向推导 continuation 的逃逸许可。

### 部分错误处理与剩余错误行转发示例

当一段计算可能产生多种错误，而当前 handler 只决定拦截其中一种错误时，其余未处理的错误必须保留各自完整身份与载荷并按 `EmbedError(ρ, σ)` 转发至外层错误行 `σ`；同时处理分支本身还可以引入全新的错误类型：

~~~flurry
enum ParseErr {
    EmptyInput,
}

enum RangeErr {
    TooLarge(u32),
}

enum FallbackErr {
    Unavailable,
}

fn parse_and_check(raw: u32, present: bool) -> ![ParseErr, RangeErr] u32 {
    if not present {
        error ParseErr.EmptyInput
    } else if raw > 100 {
        error RangeErr.TooLarge(raw)
    } else {
        raw
    }
}

fn recover_parse_only(raw: u32, present: bool) -> ![RangeErr, FallbackErr] u32 {
    parse_and_check(raw, present)! {
        ParseErr.EmptyInput => error FallbackErr.Unavailable,
    }
}

test {
    recover_parse_only(50, false) match {
        val! => println("ok: {}", val),
        error RangeErr.TooLarge(n) => println("range: {}", n),
        error FallbackErr.Unavailable => println("fallback unavailable"),
    }

    recover_parse_only(250, true) match {
        val! => println("ok: {}", val),
        error RangeErr.TooLarge(n) => println("range: {}", n),
        error FallbackErr.Unavailable => println("fallback unavailable"),
    }
}
~~~

运行输出两行：`fallback unavailable` 与 `range: 250`。对照错误处理的形式规则：

- 输入拆解为 `e = ParseErr`、余行 `ρ = [RangeErr]`，满足 `Lacks(ρ, ParseErr)`；
- `on_e` 分支将 `ParseErr.EmptyInput` 转换为新错误 `FallbackErr.Unavailable`；
- 输出错误行 `σ = [RangeErr, FallbackErr]` 独立于 `ρ`，并通过 `EmbedError([RangeErr], [RangeErr, FallbackErr])` 原样保留 `RangeErr.TooLarge(250)` 的载荷与身份。

### 不同标签效应的穿透转发与恢复后保持内层保护

当主体同时请求两个不同的效应 `read_number` 与 `log_value`，而内层 handler 只处理 `read_number` 时，`log_value` 请求会穿过内层 handler 向外转发；外层处理完 `log_value` 并交回结果后，主体后续再次发出的 `read_number` 请求**仍然**受到内层 handler 保护：

~~~flurry
effect read_number() -> u32;
effect log_value(n: u32) -> void;

fn read_log_and_read() -> #[read_number, log_value] u32 {
    let a = read_number()#;
    log_value(a)#;
    let b = read_number()#;
    a + b
}

test {
    let total = (read_log_and_read()# {
        read_number() => 7,
    })# {
        log_value(n) => {
            println("logged: {}", n);
        },
    }
    println("total: {}", total);
}
~~~

运行输出 `logged: 7` 与 `total: 14`。这里的关键在于：`log_value(a)#` 转发到外层时，附带的恢复上下文依然包裹着内层的 `read_number` handler，因此 `log_value` 返回后第二次 `read_number()#` 仍精确命中内层的 `7`。

### 高阶组合器词法路由隔离原则

当高阶函数接收一个带有开放效应行的回调 `cb` 时，即使该高阶函数内部自己安装了某个同名 handler，回调中原本由调用方供应的效应也绝不会被高阶函数内部的新 handler 意外劫持：

| 请求来源 | 路由目标 | 原因 |
|---|---|---|
| 高阶组合器自身函数体发起的 `read_number()#` | 组合器内部安装的 `read_number` handler | 词法上直接落在该内部 handler 作用域内 |
| 调用方传入的回调 `cb()` 发起的 `read_number()#` | 调用方在传入 `cb` 处交付的外层处理入口 | 开放效应行参数的入口由调用者按词法环境交付，即使实例化后与内部 handler 同名也不改派 |

### 三类 Handler 控制流与类型契约总对照

下表横向比较三类 handler 在输入行要求、正常返回转换、延续能力、资源清理与运行时代价上的全部差异：

| 对比维度 | 错误 Handler（`!`） | 直接返回效应 Handler（`#`） | 可恢复 Deep Handler |
|---|---|---|---|
| **拆解是否要求 `Lacks`** | 是（`Lacks(ρ, e)`，错误行唯一标签） | 否（`ε` 可含同名外层 `a`） | 否（`ε` 可含同名外层 `a`） |
| **处理分支返回类型** | `Error(σ, B)`（直接替代整个块结果） | `Comp(ε, Y)`（交回调用点继续主体） | `Comp(ε, B)`（可调用 `k(y)` 或放弃直接交付 `B`） |
| **分支执行边界** | 当前 handler 外部 | 当前 handler 外部（自身请求走 `ε`） | 当前 handler 外部（恢复时重装当前 handler） |
| **主体剩余代码** | 失败点之后永不执行 | 拿到 `Y` 后在当前 handler 下继续 | 调用 `resume k(y)` 后继续；放弃 `k` 则走隐藏中止清理 |
| **典型运行时降码** | 判别标签分支与载荷映射 | 零分配环境参数 + 普通函数调用 | 限定边界 + 单次 continuation（显式栈池由 `&self` 守卫） |

## 与 Rust / Zig / C / C++ 的关键差异

| 语言机制 | 对应控制流用途 | 与 Flurry Handler 契约的关键差异 |
|---|---|---|
| C++ 异常（`try` / `catch`） | 沿调用栈展开并中止失败路径 | C++ 异常属于单向栈展开，类似于 Flurry 的错误 handler 中止语义，但不能给触发点提供一个 `Y` 并恢复后续表达式，也不具备静态行类型追踪。[C++ 异常](https://eel.is/c++draft/except) |
| Rust `Result` / `?` 与 Zig `try` / `catch` | 值级错误传播与分支处理 | 对应 Flurry 的错误限定类型与 `! { ... }` 处理；但不提供带多层作用域路由与限定 continuation 的原生代数效应 handler |
| 代数效应演算（如 Eff / Koka 等理论模型） | Deep / shallow handler 类型系统 | 通用 handler 演算提供了核心理论模型，但 Flurry 特有的单次恢复（one-shot）、隐藏中止清理通道、`StackPool` `&self` 可达性边界与直接传递零分配降低均以 Flurry 正式契约为准。[Handlers tutorial](https://www.eff-lang.org/handlers-tutorial.pdf) |

## 运行时实现设计引导

在操作语义层面，一个已通过类型检查的 deep handler `H`（其正常完成分支记为 `H.return`，针对操作 `a` 的处理分支记为 `H.a`）遵循以下三条标准归约规则：

~~~text
Handle(H, Return(v)):
    execute H.return(v) outside H

Handle(H, Request(a, x, k)) targeting H:
    execute H.a(x, lambda y: Handle(H, k(y))) outside H

Handle(H, Request(b, x, k)) forwarded outward:
    forward Request(b, x, lambda y: Handle(H, k(y)))
~~~

实现运行时与代码生成时，必须牢记以下四条关键细则：

1. **按路由目标而非标签名分派**：第三条转发规则不仅适用于不同标签 `b != a`，同样适用于**与 `a` 同名、但静态路由指向更外层处理器**的请求。运行时绝不能只靠比较 `b == a` 来决定是否由当前 `H` 拦截。
2. **直接处理零开销降码**：若 handler 的所有分支均为直接返回且不捕获可逃逸 continuation，后端可完全免除栈切换与 continuation 分配，直接降低为环境指针传递与普通函数调用。
3. **可恢复处理的边界、单次检查与清理**：需要显式挂起/恢复时，建立限定控制边界（配合显式栈池的 `&self` 可达性校验），确保恢复 token 最多消耗一次；当 continuation 被放弃时，沿隐藏中止通道触发所有活跃局部变量的 `Drop` 清理，确保不泄漏资源。
4. **错误 handler 的完备降码**：错误 handler 可直接降低为判别标签分支与载荷转换；对于未处理错误的转发路径，必须生成合法的输出错误行判别映射，严禁留下未覆盖分支或静默截断载荷。

## 编译器实现引导

前端类型检查器处理每个 handler 表达式时，建议严格按以下八步顺序执行：

1. **检查被处理主体**：在当前上下文下检查主体表达式，取得输入错误行或效应行以及主体正常完成结果类型 `A`。
2. **获取 `Split` 证据**：依据行拆解算法（见[错误行与效应行](rows.md)）精确定位被处理的错误标签（附带 `Lacks`）或目标效应 occurrence（附带交换与路由证据）。
3. **建立分支外部环境**：在当前 handler 边界之外构造分支的允许行 `ε`（或 `σ`）；为可恢复分支的恢复参数 `k` 赋予 `Y -> Comp(ε, B)` 类型，为直接返回分支赋予目标类型 `Y`。
4. **核验正常完成路径**：若存在显式正常返回转换，检查 `A -> B`；若省略，固定 `B = A`。
5. **检查分支体、未覆盖情况与向外路由**：逐一检查所有分支的自身效应/错误行为；对缺失分支或带 guard 未完全覆盖的输入生成向外转发义务，并在缺少外部入口时静态拒绝。
6. **生成深层重装包装**：为所有恢复路径与向外转发路径记录“重新安装当前 handler 边界”的包装语义。
7. **验证资源、可达性与清理契约**：核验恢复权单次使用（`Once`）、逃逸依赖（含 `StackPool` `&self` 可达性约束）、恢复点外层效应供应以及放弃路径上的完整清理义务。
8. **交付最终产物**：输出最终结果行、结果类型 `B` 的表示计划以及精确的入口路由映射表。

### 最低验收测试矩阵

验证 handler 实现正确性时，仅检查“最终返回行里少了一个标签”远远不够。测试套件必须独立覆盖以下八类场景：

1. 主体无请求直接正常返回（含 `B = A` 与显式 `A -> B` 转换）；
2. 直接返回效应的连续多次调用；
3. 同名效应在嵌套 handler 中的内层处理与向更外层请求；
4. 不同标签效应穿过内层 handler 向外转发，且转发返回后继续受内层保护；
5. 可恢复 handler 恢复主体后的第二次及后续请求；
6. 带 guard 的分支未命中时触发向外转发（及无外层时静态拒绝）；
7. 放弃 continuation 时触发主体内部非 `Copy` 局部资源的隐藏中止清理；
8. 试图重复调用同一恢复权 `k` 或让 continuation 逃逸出所属 `StackPool` 生命周期时的静态拒绝。

### 常见诊断归类与修复指引

为了使 handler 类型错误易于定位，前端诊断应按以下五类清晰分开报告：

| 诊断类别 | 典型触发场景 | 修复指引 |
|---|---|---|
| **操作返回值 `Y` 不匹配** | 直接返回分支返回了主体结果 `A` 而非操作签名规定的 `Y` | 将分支表达式调整为交付操作签名声明的类型 `Y` |
| **正常结果转换 `A -> B` 缺失** | 试图仅凭修改 effect 分支返回类型把结果从 `A` 改为 `B` | 保持 `B = A`，或显式提供正常完成路径的 `A -> B` 转换 |
| **缺少外部转发入口** | guard 未全覆盖或省略了某效应分支，但外层行不含该效应 | 补全分支覆盖，或在函数签名/外围补充对应的效应处理器 |
| **恢复权重复使用或资源泄漏** | 试图调用 `k` 两次，或放弃路径未满足清理契约 | 遵循 `Once` 单次恢复语义，避免对同一 continuation 多次 `resume` |
| **栈池可达性逃逸（DR-0018）** | 绑定 `.use(pool)` 的 continuation 试图逃逸出 `pool` 作用域 | 将 continuation 的使用限制在 `pool` 生命周期内，或使用生命期足够长的栈池 |

### 实现自检：避免三类经典语义偏差

1. **勿将效应分支置于当前 handler 内部**：否则内层处理分支向外请求同名效应时会陷入无限自递归，彻底破坏嵌套作用域路由。
2. **勿把转发路径降级为裸 continuation**：外层处理完转发请求并返回 `Y` 后，恢复点必须重新包裹内层 handler `H`，否则主体后续再次触发 `H` 负责的效应将会逃逸。
3. **勿将隐藏中止清理通道混入 `!E T` 错误返回 ABI**：放弃 continuation 触发的是资源清理责任的逆序释放，与用户层可见的错误分支返回完全正交。

进一步阅读见 [效应限定类型](./qualified-types/effect-type.md)、[代数效应](../algebraic-effect-and-delimited-continuation/algebraic-effect.md) 与 [多 Prompt 定界延续](../algebraic-effect-and-delimited-continuation/multi-prompt-delimited-continuation.md)。
