# 代数效应与限定 continuation

**语言：** [English](../../../../docs/algebraic-effect-and-delimited-continuation/index.md) · 简体中文

## Intro

在系统与通用编程中，函数往往不仅计算返回值，还需要与外部运行环境交互：读取配置、产出日志、报告失败、暂停并交出控制权，或派生异步子工作。传统做法通常迫使开发者在不同维度上选用彼此割裂的机制——用显式上下文指针传递环境、用回调或状态机切分控制流、用特定语言的异步语法改造整条调用链，或依赖隐式的线程局部状态绕过签名检查。

Flurry 将“计算需要什么外部能力”与“调用环境如何兑现这些能力”统一到**代数效应（algebraic effects）与限定 continuation（delimited continuations）**体系中。函数在自身类型签名中通过效应行声明可能发出的操作请求，函数体只关心请求的输入与结果；调用方在具体安装位置提供 handler，决定这一次计算如何响应每一个请求。更进一步，获得捕获许可的操作还允许 handler 截获从请求点到指定处理边界之间的剩余计算（即限定 continuation），将其立即恢复、暂存到队列，或在满足可达性契约的前提下延迟继续执行。

阅读本组规范建议遵循由浅入深的顺序：**先理解同步请求如何交付结果并回到调用点，再理解剩余计算如何在限定边界内被保存、恢复或清理**。错误结果（`!E T`）也在本主题中介绍，因为它与效应共享统一的“结果与控制”设计视图，并共同构成 Flurry 处理非正常路径的基础设施；但错误结果拥有完全独立的数据表示和传播 ABI，既不构造 continuation，也不混入效应行。

## 语法

本组规范涉及的核心表面语法如下（完整词法与产生式定义见[全局语法](../../../../docs/grammar/syntax)）：

~~~text
algebraic_effect -> async? inline? effect id(parameter*) (-> result)? clauses?
effect_enum -> effect enum id clauses? { effect_variant* }
effect_variant -> attribute* async? inline? id(parameter*) (-> result)?
effect_qualified_type -> #expr expr
effect_handle -> expr# { case_arm* }
perform_effect -> expr#
handler_bind -> pattern handles expr
handler_application -> expr.use(expr)
resume_statement -> resume expr? (while expr)?
~~~

各语法构造的书写约定与边界如下：

| 语法产生式 | 表面形式示例 | 语义定位与边界说明 |
|---|---|---|
| `algebraic_effect` | `effect read_number() -> u32;` | 声明单个独立效应操作；无函数体，以分号结束；省略返回类型时结果为 `void` |
| `effect_enum` | `effect enum Report { count() -> u32, message(text: str), }` | 将一组逻辑相关操作组织为命名操作组；各项以逗号分隔，可拥有完全不同的参数列表与返回类型 |
| `effect_qualified_type` | `#[read_number] u32`、`#Report u32` | 为计算结果类型附加允许的效应行；支持单个操作、操作组或行组合 |
| `perform_effect` | `read_number()#`、`Report.count()#` | 在函数体中发起一次效应操作请求，要求当前静态允许行包含对应操作入口 |
| `effect_handle` | `expr# { read_number() => 6u32, }` | 为被处理表达式安装局部 handler，拦截并消去相应操作 occurrence |
| `handler_bind` | `let h handles LimitErr = ...` | 在绑定模式上声明该对象提供的处理能力，多项能力以 `and` 连接 |
| `handler_application` | `expr.use(pool)`、`expr.use(runtime)` | 将具名处理对象、栈池实例或运行时实例通过处理协议接入计算 |
| `resume_statement` | `resume value;`、`resume;` | 在 handler 分支内提前向请求点交付操作结果 `Y` 并结束当前分支；在捕获分支中提供尾恢复保证 |

独立操作声明以分号结束；`effect enum` 内部的各个操作项以逗号分隔。操作的参数列表、属性标注、`where` 子句以及分支匹配模式均复用全局语言语法，不另造一套私有的参数或模式子语言。

## 正式定义

### 从结果到控制的五级光谱

Flurry 将“向外部交互并取得结果或转交控制”的能力按运行时开销与控制强度划分为五个清晰层次。下表从左到右呈现每一种形式在调用点取得的对象以及决定控制流何时继续的主体：

| 形式 | 调用点取得什么 | 谁决定何时继续 | 是否涉及 continuation 捕获 | 典型使用场景 |
|---|---|---|---|---|
| **错误限定结果（`!E T`）** | 成功值或错误载荷（独立返回 ABI） | 普通结果分支（`! { ... }` / `match`）与早返回传播（`!`） | 否；失败即退出当前计算路径 | 可预期失败、解析校验、资源分配失败、重试循环 |
| **同步直接处理（Direct）** | 操作签名规定的结果 `Y` | handler 分支返回或 `resume` 后，调用点立即继续 | 否；按环境+入口直接调用并返回 | 日志、计数、状态读写、可替换依赖接口 |
| **显式捕获（Capturing）** | 恢复后取得操作签名规定的结果 `Y` | 持有一次性恢复权 `builtin.Continuation` 的代码 | 是；仅捕获到所选限定边界 | 生成器、协作协程、暂停/恢复、用户态调度器 |
| **异步处理（Async）** | 代表本次子工作的 `Future` | 调用者继续执行；等待点（`.await`）通过协议挂起并由调度器恢复 | 是；挂起与唤醒由 runtime 通过效应控制协议驱动 | 并发子任务、扇出/扇入、结构化并发 |
| **直接传值（Direct Passing）** | 安装 handler 时已经求值并保存的值 | 普通传值读取，不重复执行 handler 提供分支 | 否；无请求时调用开销 | 只读配置、作用域局部覆盖、隐式上下文参数 |

这一光谱的一个核心原则是**按需付费且契约严格分离**：

- 使用 `!E T` 错误结果时，完全不涉及效应证据传递或栈切换；
- 使用同步直接处理或 direct passing 时，主体中出现 `#effect` 绝不意味着堆分配或栈复制；
- 只有真正声明了捕获许可（`catch` 参数）或经由 `async` 挂起点暂停时，控制后端才会介入保存与恢复剩余计算。

### 效应行、Occurrence 顺序与处理能力协议

效应系统在类型层与 elaboration 层的核心不变量如下：

1. **完整操作实例与 Occurrence 顺序**：效应行记录计算允许请求的完整操作实例（包括参数化操作的实际类型/值实参），并严格保留同名处理层的 **occurrence 顺序**（从内到外）。当内层 handler 拦截了某个操作 `op`，而在其分支体内再次发出 `op()#` 时，该请求路由至外层的 `op` occurrence，而不会无限递归进入自身。
2. **多次请求不膨胀行层数**：主体中对同一操作发起零次、一次还是多次请求，都在同一共同允许环境下检查，**不因调用次数增加效应行中的处理层数**。
3. **处理能力由 Trait 协议配合 Elaboration 提供**：对象的处理能力（`handles`）与 `.use(...)` 安装语法并非硬编码在编译器中的特殊魔法类型，而是通过统一的 trait 协议与 elaboration 规则接线。找到一个 trait 实现只表示取得了入口候选；处理分支自身可能抛出的错误、发起的外层效应、借用与资源移动行为，仍须按完整语言规则独立检查。

### 单次恢复权、可达性逃逸与资源清理

当计算进入显式捕获领域，Flurry 强制执行**单次恢复（one-shot）与结构化清理**模型：

1. **严格单次使用（Affine / One-Shot）**：显式捕获获得的 `builtin.Continuation` 仅携带**一次恢复权**，既不可 `Copy` 也不提供 `Clone`，杜绝多发恢复（multi-shot）导致资源被重复释放或线性/仿射状态分叉的未定义行为。恢复后的计算如果再次触发挂起，会产生一个全新的 continuation 对象。
2. **基于可达性的逃逸判定**：continuation 能否逃逸出原 handler 的词法安装作用域，不是由死板的词法作用域一刀切禁止，而是由 Flurry 的**实际可达性依赖（`&e`）**静态判定。只要它所依赖的执行栈存储、捕获环境对象和外部引用在恢复前持续有效，continuation 就可以被移入队列、转交给调度器或跨函数传递。
3. **重装内层、重绑外层**：调用恢复时，系统会重新安装被捕获计算内部原有的全部 handler（deep handler 语义），同时从**恢复点**的当前上下文重新取得外层效应入口。
4. **线程内恢复与放弃清理**：已经挂起的计算严格在**原线程内恢复**，不得跨越 OS 线程边界恢复已挂起的栈链。如果持有者决定不恢复而丢弃 continuation，系统必须沿一条与用户 `!E T` 隔离的隐藏中止通道进入挂起计算，按逆序执行全部活跃局部资源的 `Drop` 清理，直到限定边界停止。

### 显式栈池与 Runtime 的职责分层

在控制存储的供给模型上，Flurry 将**栈存储管理**与**并发任务调度**清晰解耦，并允许按需组合：

| 接入方式 | 安装写法 | 谁提供执行栈存储 | 谁负责调度与等待 | 适用场景 |
|---|---|---|---|---|
| **独立同步栈池** | `expr.use(pool)` | 使用者显式选择的栈池实例 `pool` | 无调度器；由用户代码直接控制 `resume` 或显式恢复 | 生成器、迭代器、同步状态机、无异步运行时环境 |
| **封装栈池的 Runtime** | `expr.use(runtime)` | `runtime` 内部封装并经协议供应的栈池 | `runtime` 统一提供任务派生、`.await` 挂起与完成唤醒 | `async effect`、结构化并发、I/O 多路复用 |

无论通过哪种方式接入，**每段已分配的栈槽都永久记录其来源栈池实例**，且在完成所有恢复或清理工作后归还给该来源池，而非归还给恢复点当前恰好激活的另一个池。这使得同步 continuation 与异步运行时既可共享同一底层控制后端，又彼此不强绑定依赖。

### 阅读路线

本组七篇子文档依次覆盖从表面语法、能力协议、错误机制到低层 ABI 与运行时后端的完整规范：

| 文档 | 核心主题与解决的问题 |
|---|---|
| [操作与处理](algebraic-effect.md) | 独立操作与 `effect enum` 声明、直接返回分支、借用稳定性、部分处理转发以及 `inline effect` 联合展开 |
| [处理能力](handling-capability.md) | Trait 协议、`handles` 绑定注解与 `.use(...)` 安装语法如何将有状态对象接入效应与错误处理环境 |
| [错误结果与 catch](error-handling.md) | 独立错误返回 ABI、`!` 传播与 `! { ... }` 消去、前置/后置 `catch` 的执行顺序与显式重试 |
| [直接传值](direct-passing.md) | `^attrs.effects.direct_passing` 安装时求值契约、隐式传值接口、局部覆盖与恢复时的外层重绑 |
| [限定 continuation](multi-prompt-delimited-continuation.md) | `catch` 捕获许可、`Y`/`A`/`B` 三种结果契约、尾恢复与非尾恢复、单次消费、可达性逃逸与放弃清理 |
| [异步效应](async-algebraic-effect.md) | `async effect` 子工作派生、`Future` 与 `.await` 协议、显式 `.use(runtime)`、结构化退出与协作取消 |
| [ABI 与运行时协议](effect-abi.md) | 线性资源跨界约束、evidence 与动态路由、显式栈池实例、`StackPool` 安全契约、Zero-TLS 与 OSDCU 展开、C ABI 边界 |

类型系统层面的行运算与形式化规则见[效应限定类型](../type/qualified-types/effect-type.md)、[错误限定类型](../type/qualified-types/error-type.md)与 [Handler 的类型与恢复契约](../type/handlers.md)。

## 常见示例

### 示例一：同步直接处理——多次请求返回操作结果并继续主体

下面的程序声明了一个返回 `u32` 的效应操作 `next_number`。函数 `total` 在返回类型中声明 `#[next_number] u32`，并在函数体内连续发起两次请求：

~~~flurry
effect next_number() -> u32;

fn total() -> #[next_number] u32 {
    let first = next_number()#;
    let second = next_number()#;
    first + second
}

test direct_effect_total {
    let result = total()# {
        next_number() => 6u32,
    };
    println("{}", result);
}
~~~

执行输出 `12`。逐行追踪其语义行为：

1. `total` 调用两次 `next_number()#`，但签名中的效应行仍只需声明一次 `#[next_number]`；
2. 每次请求都会调用 `next_number() => 6u32` 分支，将结果 `6u32` 交付回请求点，随后 `total` 在原 handler 保护下继续执行；
3. 整个过程不涉及 continuation 捕获，也不需要 `.use(pool)` 接入栈池。

### 示例二：错误限定结果——失败即中止后续计算

将同样的数值需求改写为可能失败的错误限定结果 `!InputErr u32` 时，控制流呈现截然不同的语义：

~~~flurry
enum InputErr {
    Missing,
}

fn require_number(present: bool) -> !InputErr u32 {
    if present { 6u32 } else { error InputErr.Missing }
}

fn doubled(present: bool) -> !InputErr u32 {
    let number = require_number(present)!;
    number * 2u32
}

test error_elimination_fallback {
    let result = doubled(false)! {
        .Missing => 0u32,
    };
    println("{}", result);
}
~~~

执行输出 `0`。对照示例一可以清晰看出二者本质区别：

- 当 `present` 为 `false` 时，`require_number` 返回携带 `InputErr.Missing` 的错误限定值；
- `doubled` 中的后缀 `!` 在观测到错误后立即中止乘法运算 `number * 2u32`，将错误直接传播给调用方；
- 调用方的 `! { .Missing => 0u32, }` 处理的是**已经从 `doubled` 返回的错误结果**，最终直接产出 `0u32`，而不是向失败的 `require_number(false)` 注入 `0u32` 再恢复执行 `0u32 * 2u32`。

### 示例三：对比“恢复继续”与“失败中止”的语义边界

若函数既可能请求配置，又可能因业务校验失败而返回错误，效应行与错误行在签名中正交组合，各自遵循独立契约：

~~~flurry
enum RangeErr {
    TooSmall,
}

effect threshold() -> u32;

fn validate(value: u32) -> #[threshold] !RangeErr u32 {
    let min = threshold()#;
    if value < min {
        return error RangeErr.TooSmall;
    }
    value
}

test orthogonal_effect_and_error {
    let checked = validate(5u32)# {
        threshold() => 10u32,
    };
    let final_value = checked! {
        .TooSmall => 10u32,
    };
    println("{}", final_value);
}
~~~

这里 `# { ... }` 先消去效应 `threshold`，得到类型为 `!RangeErr u32` 的值 `checked`；随后 `! { ... }` 再消去 `RangeErr`，得到 `10u32`。两种限定彼此正交、互不混淆。

### 示例四：反例——错误结果与效应行边界不可混用

以下片段展示两种典型非法跨界用法，编译器会在类型检查阶段直接拒绝：

~~~flurry
enum InputErr {
    Missing,
}

effect read_u32() -> u32;

-- 非法示例 1：操作声明返回 u32，处理器分支不能返回错误限定值
fn invalid_error_from_effect() -> u32 {
    read_u32()# {
        read_u32() => error InputErr.Missing,
    }
}

-- 非法示例 2：错误消去块 ! { ... } 只能作用于 !E T，不能用来处理 #[read_u32] u32
fn invalid_error_elim_on_effect() -> u32 {
    read_u32()#! {
        InputErr.Missing => 0u32,
    }
}
~~~

两条边界原因清晰：
1. 若希望效应操作返回可能失败的值，必须在操作签名中显式写作 `effect read_u32() -> !InputErr u32;`；
2. 错误消去 `! { ... }` 与效应处理 `# { ... }` 各自服务独立的行与 ABI，绝不互相代偿。

## 与 Rust / Zig / C / C++ 的关键差异

| 对比维度 | Flurry | Rust / Zig / C / C++ 的常见做法与差异 |
|---|---|---|
| **错误结果** | 原生 `!E T` 错误限定类型与独立返回 ABI | 可与 [Rust `Result`](https://doc.rust-lang.org/std/result/)、Zig error union 或 C 的带标签返回结构对照；均通过显式返回路径传播，不引入隐藏异常展开 |
| **作用域化操作请求** | 效应行 + occurrence 路由 + handler 安装（`# { ... }`） | 这四种语言没有内置的通用效应行与作用域化 handler 路由；实际工程常通过显式上下文参数、函数指针表或闭包逐层传递来模拟 |
| **可恢复控制流** | 限定边界的多提示单次 continuation 与 deep handler | 无直接对等的语言级通用 handler 恢复机制；回调、显式状态机与 [C++ 协程](https://eel.is/c++draft/dcl.fct.def.coroutine)可实现挂起与恢复，但 C++ 协程按函数体单独规定挂起/恢复帧协议，并不提供按效应 occurrence 安装 handler 与跨层动态重装的契约 |
| **栈存储与调度解耦** | 独立 `.use(pool)` 栈池与封装池的 `.use(runtime)` 分层协议 | 协程库或异步运行时通常将任务调度与执行状态存储绑定为一体，较少提供跨同步与异步统一的协议级栈池来源追踪 |

## 运行时实现设计引导

运行时系统在设计上必须守住**“先路由协议、再分派控制、最后闭环资源”**三阶段结构：

1. **按协议确定入口与类别**：安装 handler 时先通过处理协议取得本次请求的入口描述，再依据操作类别采用对应控制策略：
   - **直接处理**：经由函数指针与环境句柄同步调用并交付 `Y`；
   - **Direct passing**：安装阶段一次性求值并写入值槽，请求点只读取或按参数接收该值；
   - **显式捕获**：沿目标限定边界保存执行状态与内部 handler 链，构造单次恢复权交给分支；
   - **Async 处理**：向选定 runtime 登记子工作并返回 `Future`，由 `.await` 协议按需挂起。
2. **维持错误结果的独立数据路径**：错误限定值沿普通函数返回通道（寄存器或返回槽）交付，绝不借道 continuation 的中止通道，也不让中止通道被用户错误分支误捕。
3. **恢复的四元完整性**：一次合法恢复必须同时重建并接入四项要素——**挂起的执行位置**、**内部 handler 环境与恢复点外层入口**、**本次恢复的返回接收位置**以及**资源清理责任链**。
4. **池化存储的归还与职责分离**：池化栈槽只有在关联的 continuation 消费完毕且所有活跃资源清理结束后，才可归还给其**原始来源池**。异步调度器建立在底层控制后端之上，但同步控制后端必须保持独立，不得强制依赖任何事件循环或异步调度器。

## 编译器实现引导

编译器前端、elaboration、资源检查与后端降码按以下七步协作完成整个效应与控制体系的检查与生成：

1. **操作身份与元信息建模**：建立每个独立操作与 `effect enum` 成员的完整身份（包含定义包、参数角色、结果类型 `Y`、捕获许可及 `async`/`inline`/`direct_passing` 等属性）。
2. **允许行与 Occurrence 层次检查**：在函数体与闭包内检查每次 `perform` 的合法性，维护允许行集合及同名处理层的严格 occurrence 顺序，禁止跨高阶回调边界发生同名劫持。
3. **协议解析与 ABI 分类**：通过 trait 协议与 elaboration 取得选定 handler、栈池或 runtime 的入口、环境与 ABI 类别描述。
4. **分门别类的控制流展开**：分别按照直接调用、捕获切换、`async` 子工作或安装时求值（direct passing）的语义契约生成中间表示与控制流图。
5. **错误与非局部控制独立校验**：独立检查 `!E T` 错误行的传播、嵌入与消去，并验证 handler 内部显式 `return`、`break`、`continue` 的词法目标与跨越边界时的退出清理。
6. **可达性、清理路径与恢复重绑规划**：计算 continuation 及捕获环境的实际可达依赖（`&e`）、规划正常完成与隐藏中止两条清理路径，并标记可挂起调用点后必须从恢复点重新取得的外层入口。
7. **协议兼容交付与目标 Pipeline 合规验证**：向下游代码生成交付携带完整 ABI 契约的调用接口，并由目标 pipeline 验证 C ABI 边界、C 帧屏障及栈界等目标特定约束。

**关键类型安全禁令**：不同 ABI 类别的入口（例如直接处理入口、direct passing 槽、捕获入口与 `async` 入口）**绝不能仅因表面返回类型 `Y` 相同就彼此互换**。同样，编译器不得在类型擦除或降码过程中将丢失属性与契约的裸函数指针当作仍携带 handler 或恢复契约的合法入口使用。
