# Elaboration 与上下文检查

**语言：** [English](../../../../docs/compilation/elaboration.md) · 简体中文

## Intro

在静态类型语言中，一段表达式往往无法仅凭自身孤立地确定全部语义信息，而需要借助周围上下文提供的类型线索才能完成检查。一个最常见的例子是未标注参数类型的 lambda（如 `|item| item + 1`）：缺少显式参数标注并不意味着编译器应当立即盲目猜测 `item` 是某个默认整数类型，而应当让接收该 lambda 的函数签名、外围期望类型以及同一次调用中的其他实参共同协作提供类型依据。

**Elaboration（精细化与上下文检查）** 正是负责把这些分散在签名、外围期望与兄弟实参之间的合法线索汇集起来，落实为确定的变量绑定、完整类型、静态或动态调用目标以及隐式/代码接入计划，同时严格保持源程序本来规定的运行时求值行为与求值顺序。

---

## 语法

```text
lambda -> |anchored_parameter*| (-> expr)? expr
anchored_parameter -> id | id : expr
application -> expr(argument*)
post_lambda -> expr do (lambda | block | expr)
comptime_param -> comptime parameter
implicit_param -> implicit parameter
quote_param -> quote parameter
```

上述语法形式构成了 elaboration 最核心的上下文协作入口：

- **`lambda` 与 `anchored_parameter`**：允许省略参数类型与返回类型，等待外围函数签名或期望类型注入具体参数类型后再检查主体。
- **`application` 与 `post_lambda`**：将显式实参与后置 `do` 子句路由到目标形参槽位，建立同一次调用内的共享约束环境。
- **`comptime_param`、`implicit_param`、`quote_param`**：为形参赋予编译期求值、协议隐式供应或代码/依赖引用角色，使实参准备与类型检查沿各自协议展开。

完整的形参角色分类、接入优先级与组合禁止规则见[参数 elaboration](../functions/parameter-elaboration.md)。需要说明的是，编译器内部使用的推断元变量（inference metavariables）属于求解器内部机制，不引入任何源语言占位符语法。

---

## 正式定义

### 双向取得信息

Flurry 的 elaboration 采用**双向类型检查（bidirectional type checking）**与同调用约束传播相结合的策略：

1. **综合（Synthesis）与检查（Checking）协同**：表达式既可以从自身结构向上综合出类型（例如字面量 `41i32` 或已标注类型的局部变量），也可以在已知外围期望类型的前提下向下接受检查（例如未标注 lambda 或枚举缩略变体 `.empty`）。
2. **同一次调用内的跨实参协作**：对于同一次调用 `callee(arg_1, ..., arg_n)`，被调函数的完整签名、调用点外围的合法期望类型，以及所有实参所提供的合法类型信息，共同约束本次调用新建的推断变量。排在后面的实参完全可以为排在前面的未标注 lambda 或泛型构造提供缺失的类型信息。
3. **严格的词法与前提边界**：跨实参类型信息流绝不破坏词法作用域规则——前面的实参不能引用在后面才声明或绑定的局部变量名；同样，某条分支中通过条件或模式匹配局部引入的事实假设，绝不能跨出该分支泄漏到不满足前提的其他位置。
4. **相容性与调度次序无关性**：来自不同渠道的约束必须彼此相容；先被观察到的信息不拥有覆盖后续冲突信息的特权（冲突即报错）。在输入信息集合不变的前提下，改变局部检查任务的合法调度顺序，**绝不允许改变最终确立的类型、实现选择结果或生成程序的语义行为**。

### 刚性参数与可求解变量

Elaboration 必须严格区分三类表面看似“未知”、实则语义完全不同的项：

| 类别 | 来源 | Elaboration 中的求解权限 |
|---|---|---|
| **刚性参数（Rigid Parameter）** | 定义端量化声明的泛型参数（如 `where T`） | **只读契约**：严格按其 `where` 约束检查，绝不能为了使函数体中的某条运算合法而将 `T` 反向固定为 `i32` 等具体类型 |
| **运行时依赖 Identity** | 带有稳定对象身份的 `quote` 运行时依赖参数 | **不可改绑**：一旦与特定对象绑定，绝不能因为另一个对象碰巧拥有相同静态类型就将其静默改绑到另一对象 |
| **可求解推断变量（Metavariable）** | 单次具体调用或表达式检查中临时新建的未知槽位 | **按约束求解**：可在本次调用的实参、期望类型与协议约束共同确立的合法范围内求得唯一解 |

此外，**范式头应用（normal-form head application）**在 elaboration 期间始终保持其头身份与实参列表；仅仅为了观察函数签名或对类型进行分类，绝不授权编译器擅自展开范式头对应的函数体。

### 角色接入与执行顺序

一次函数调用往往同时交织多种实参角色，elaboration 必须将“静态检查调度”与“运行时求值计划”彻底解耦：

1. **先分流角色，再逐位校验**：显式位置/具名实参归属、post `do` 路由、`implicit` 协议供应、变参列表收集以及 `quote` 依赖或代码接入，首先明确各自负责的目标形参位置。无论一个实参是源码直接写出还是由协议自动补全，其最终交付物都必须满足该形参位置的类型、阶段（comptime/runtime）、资源所有权与效果契约。
2. **求值顺序与检查顺序彻底解耦**：普通运行时实参严格按源语言既定的调用规则求值一次。编译器为了推断类型而先检查第 2 个实参、暂停并稍后再检查第 1 个实参，**绝不意味着生成的程序会先执行第 2 个实参**。同时，捕获 lambda 环境发生在创建闭包值的源码位置，而执行 lambda 主体则发生在实际调用闭包之时，两者严格分离。
3. **候选隔离与提交门禁**：当调用涉及多个 trait 实现或重载候选的试探时，试探过程产生的中间类型赋值和局部事实必须严格隔离在候选事务内部；唯有在唯一候选满足提交规则后，才将其选定的证据与调用计划向外围发布。任何不可安全重放的 comptime 执行均受[候选求解与提交](candidate-solving.md)约束。

### 检查强度与证据边界

- **禁止静默降级检查强度**：一段定义属于 `ordinary` 还是 `loose` 由源构造本身明确决定。在 `ordinary` 定义检查中遇到暂时缺失的信息时，编译器可以请求合法的编译期计算、借助已有显式契约推进，或保留语言规则允许延迟的义务（如 `defer`），但**绝不能将 `ordinary` 自动降级为 `loose`** 来逃避定义端检查。
- **`Any` 相容不授予具体能力**：仅仅知道某个类型描述与 `Any` 相容，不足以将两个不同类型合并为同一类型，也不足以据此查找到某个具体类型上的方法或字段。
- **验证分层**：PTC（命题类型约束求解器）仅负责处理类型命题与编译期类型关系；涉及内存视图、运行时可达性与程序状态不变量的规格统一交由程序验证层处理，不混入 PTC 求解路径。

---

## 常见示例

### 后面的实参给前面的 lambda 提供类型

```flurry
use std.prelude.*;

fn apply_first(function: fn(T) -> U, value: T) -> U
where T, U
{
    function(value)
}

test trailing_arg_informs_lambda {
    let result = apply_first(|item| item + 1i32, 41i32);
    println("{}", result);
}
```

运行输出 `42`。检查 `apply_first(|item| item + 1i32, 41i32)` 时，编译器不必在刚看到 `|item|` 的瞬间就猜测 `item` 的默认整数类型。各信息源协同工作的关系如下表所示：

| 信息来源 | 对本次调用的具体贡献 |
|---|---|
| `apply_first` 的签名 | 建立 `function: fn(?T) -> ?U`、`value: ?T` 与调用结果 `?U` 之间的统一关联 |
| 第 2 个实参 `41i32` | 综合出确定类型 `i32`，将 `?T` 约束为 `i32` |
| 第 1 个实参 lambda 主体 | 在得知输入参数 `item: i32` 后恢复主体检查，校验 `item + 1i32` 并综合出 `?U = i32` |
| 全局约束相容性核验 | 确认外围期望、所有实参与协议证据同时成立，再统一交付完整调用结果，绝不只保存先成功的一部分 |

### 编译时信息流不重排 runtime 求值

接续上面的 `apply_first` 定义，观察带副作用的实参如何保持严格的源码求值语义：

```flurry
fn produce() -> i32 {
    println("produce");
    41i32
}

test eval_order_preserved {
    let result = apply_first(|item| item + 1i32, produce());
    println("{}", result);
}
```

`produce` 的声明签名 `fn() -> i32` 已经足以确定 `?T = i32`，类型检查阶段既不会提前执行 `produce()`，也不会因为暂停后重试 lambda 检查而生成两次对 `produce()` 的调用。程序在 runtime 执行时按源码规则只打印一次 `produce`，随后将返回值 `41i32` 传入闭包并输出 `42`。

### 拒绝例：定义端不能猜测刚性泛型参数

```flurry
-- 拒绝例：T 是定义端刚性参数，缺少支持 `+` 运算的协议约束
fn invalid_increment(value: T) -> T
where T
{
    value + 1i32
}
```

在 `ordinary` 定义检查中，`T` 是全称量化的刚性参数，签名并未声明 `T` 支持与 `i32` 相加并返回 `T`。即便调用方将来可能只传入 `i32`，也不能使这个开放定义在定义端跳过检查。正确的写法要么是将签名直接限定为具体类型 `fn increment(value: i32) -> i32`，要么依据目标运算的真实 trait 协议在 `where` 子句中显式声明约束。

### 拒绝例：冲突的实参信息不能靠先后顺序覆盖

```flurry
-- 拒绝例：两个实参对同一泛型参数 T 给出互不相容的类型约束
fn pick_left(first: T, second: T) -> T
where T
{
    first
}

fn invalid_conflict() -> i32 {
    pick_left(10i32, true)
}
```

`10i32` 将 `?T` 约束为 `i32`，`true` 将 `?T` 约束为 `bool`。先检查到 `10i32` 不代表它可以把 `true` 强行覆写或静默转换；两个来源冲突时，无论检查顺序如何，编译器都必须报告明确的类型不匹配错误。

### 显式供应 `implicit` 输入

```flurry
use std.prelude.*;

fn shifted(value: i32, implicit bias: i32) -> i32 {
    value + bias
}

test explicit_implicit_supply {
    println("{}", shifted(4i32, .bias = 3i32));
}
```

运行输出 `7`。调用方通过具名实参 `.bias = 3i32` 显式供应 `implicit` 形参，此时 `bias` 的来源立即确立，不需要启动任何隐式协议搜索。需要强调的是，Flurry 中的 `implicit` 自动供应始终由明确的协议机制驱动，绝不是在当前词法作用域里漫无目的地搜索“恰好类型为 `i32` 的某个局部变量”。

### 外围期望类型向下引导枚举缩略与 lambda 检查

双向类型检查不仅发生在同一调用的实参之间，同样发生在函数返回类型、变量类型标注与表达式主体之间：

```flurry
enum Verdict {
    accept,
    reject,
}

fn decide(score: u32) -> Verdict {
    if score >= 60u32 {
        .accept
    } else {
        .reject
    }
}

fn make_adder() -> fn(i32) -> i32 {
    |x| x + 10i32
}
```

在 `decide` 中，函数签名声明的返回类型 `Verdict` 沿检查方向向下传入 `if`/`else` 两个分支，使缩略变体 `.accept` 与 `.reject` 无需重复写出 `Verdict.accept` 即可完成解析与检查；在 `make_adder` 中，返回类型 `fn(i32) -> i32` 向下注入参数类型 `i32` 给未标注 lambda `|x| x + 10i32`，并验证主体产出 `i32`。

### 捕获时机与执行时机分离

```flurry
use std.prelude.*;

fn build_stepper(base: i32) -> %{base: i32} fn(i32) -> i32 {
    |delta| base + delta
}

test capture_then_call {
    let step = build_stepper(100i32);
    println("{}", step(5i32));
    println("{}", step(12i32));
}
```

Elaboration 在 `build_stepper` 的返回表达式处确立闭包的捕获环境 `{ base: i32 }`，而在 `step(5i32)` 与 `step(12i32)` 处分别确立对闭包主体的调用计划。捕获 `base` 发生在 `build_stepper(100i32)` 构造闭包之际，执行 `base + delta` 发生在每次调用 `step(...)` 之际——两者在调用计划与资源检查中严格分开记录。

### 拒绝例：局部条件分支事实不能跨出前提作用域

```flurry
-- 拒绝例：if ... is v? do 引入的非空细化仅在对应分支内有效
fn invalid_branch_leak(maybe: ?u32) -> u32 {
    if maybe is v? do {
        let _ = v;
    }
    -- 此处 maybe 仍为 ?u32，不能当作已拆包的 u32 直接返回
    maybe
}
```

分支前提下建立的类型细化事实（occurrence typing）必须绑定该分支的条件前提。离开 `if maybe is v? do { ... }` 之后，外围作用域不再满足该前提，因此 `maybe` 的类型仍为 `?u32`，直接作为 `u32` 返回必须被拒绝。

### `post do` 路由与带外围期望的双向协作

当高阶函数将回调形参放在列表尾部并允许后置 `do` 写法时，elaboration 先完成 `post do` 实参归属，再与前面普通实参一起参与双向类型推断：

```flurry
use std.prelude.*;

fn transform_value(input: T, work: fn(T) -> U) -> U
where T, U
{
    work(input)
}

test post_do_bidirectional {
    let doubled: i32 = transform_value(21i32) do |n| n * 2i32;
    println("{}", doubled);
}
```

在这一次调用中，elaboration 将后置 `do |n| n * 2i32` 路由到 `work` 槽位，同时读取第 1 个实参 `21i32` 确立 `?T = i32`，并连接外围变量标注 `doubled: i32` 确立期望输出 `?U = i32`。随后 lambda 主体在 `n: i32` 与期望结果 `i32` 的双侧上下文中完成检查，运行输出 `42`。

### 拒绝例：仅仅与 `Any` 相容不授予成员访问或类型合并权限

```flurry
-- 拒绝例：Any 相容仅表示存在某种类型描述，不授权跨不同具体类型合并或调用具体成员
fn invalid_merge_different_types(flag: bool) -> i32 {
    let chosen = if flag {
        10i32
    } else {
        true
    };
    chosen
}
```

在 `if`/`else` 分支汇合处，`10i32`（`i32`）与 `true`（`bool`）虽然各自都与 `Any` 相容，但编译器绝不能据此悄悄把分支结果提升为某种动态 `Any` 来强行合并两者，也不能在 `ordinary` 定义检查中绕过类型相等约束；此类分支不兼容必须在 elaboration 阶段明确报错。

---

## 参数角色在 Elaboration 中的协作矩阵

在一次同时包含多种形参角色的调用中，elaboration 按明确职责协调不同角色的实参接入：

| 形参角色 | 实参来源与归属 | 检查阶段与核心边界 |
|---|---|---|
| **普通位置/具名实参** | 源码显式传入或 `= default` 缺省表达式 | 按源码顺序建立一次性求值计划；支持跨实参双向推断 |
| **`comptime` 参数** | 源码显式编译期常量或可求值表达式 | 必须在实例化前完成编译期求值，禁止传入 runtime 值；最终从 runtime ABI 移除 |
| **`implicit` 参数** | 显式具名覆盖（`.name = expr`）或隐式协议自动供应 | 协议产出仍受形参类型、阶段与资源契约核验；非词法同类型搜索 |
| **`quote` 参数** | 运行时依赖路径或代码引用实参 | 运行时依赖须通过稳定路径校验且不可改绑；不偷读 runtime 对象内容 |
| **变参收集器与 `post do`** | 尾部位置实参收集或后置 `do` lambda/块路由 | 遵循[参数 elaboration](../functions/parameter-elaboration.md)标准六步管线，绝不绕过定义端契约 |

---

## 与 Rust / Zig / C / C++ 的关键差异

- **Rust**：`rustc` 同样使用局部推断变量积累跨实参和外围上下文的类型约束（参见 [Rust 类型推断](https://rustc-dev-guide.rust-lang.org/type-inference.html)）。Flurry 在此基础上将其纳入统一的可挂起局部调度与两阶段协议框架，支持 `comptime`、`implicit`、`quote` 与 `post do` 等多角色参数在同一调用内协作。
- **C++**：C++ 模板实参推导在语言规范中硬性区分“参与推导的上下文（deduced context）”与“非推导上下文（non-deduced context）”（参见 [C++ 模板实参推导](https://eel.is/c++draft/temp.deduct)）。不能将 C++ 的这些位置限制照搬到 Flurry：Flurry 明确允许同一次调用中所有合法信息来源进行双向协作。
- **Zig**：Zig 通过显式 `comptime` 类型参数在实例化阶段组织泛型调用，缺少独立的开放定义端双向类型检查模型。
- **C**：C 语言不存在泛型 lambda 与基于上下文的双向类型推断，通常通过显式函数签名和函数指针参数传递回调逻辑。

关于 Flurry 各类参数角色协议与上述语言的进一步对比，参见[参数 elaboration 对照](../functions/parameter-elaboration.md#与-rust--zig--c--c-的关键差异)。

---

## 运行时实现设计引导

Elaboration 的最终输出之一，是一份统一且自包含的**实参准备与调用计划（evaluation & call plan）**，明确记录以下信息：

1. **源码顺序与一次性绑定**：记录每个显式实参在源程序中的求值顺序与位置，以及每个缺省实参或协议补全项的依赖关系；普通运行时值按源码顺序求值一次后存入局部绑定并复用，绝不把包含副作用的源码表达式复制到多个使用点。
2. **值与代码交付角色分离**：普通值实参按值或引用传递协议交付，而 `quote` / 宏 / 编译期代码实参则保留其代码或环境交付角色，不混入普通运行时参数栈帧。
3. **静态求解结果彻底物化**：静态 trait 搜索、推断变量求解与协议候选选择均在编译期全部结束，不进入普通 runtime 调用路径。若调用依赖运行时环境（例如捕获外围变量的闭包、开放接口实现或效应 handler），则仅向运行时交付已经通过静态验证的环境取得关系。

---

## 编译器实现引导

### 合作检查一次调用的标准步骤

```text
elaborate_call(source, context):
    read callee signature and parameter roles
    assign source arguments (positional, named, post-do) to parameter positions
    create fresh metavariables for this call's inferable inputs
    connect return type with the legal outer expectation
    spawn independently resumable work only where required observations are not yet ready
    inspect ready argument types and propagate visible constraints
    check lambda bodies as soon as their required parameter observations become available
    resolve applicable protocols (implicit, variadic collectors, traits) and commit chosen evidence
    build one runtime evaluation plan strictly preserving source order
    return result_type, committed_evidence, evaluation_plan
```

实现这一流程时应注意轻量性：**新建可恢复工作不意味着为 AST/HIR 中的每一个子表达式都分配异步任务对象**。凡是沿当前递归栈即可直接观察并完成的表达式（如字面量、已绑定变量、已有明确类型的函数调用），均走零分配的直接递归快路径返回；只有真正因信息缺失而受阻的子工作（如等待参数类型的未标注 lambda 或等待主体类型的 trait 方法查询），才交由[局部依赖与暂停](local-dependencies.md)进行轻量挂起与唤醒。

### 事实作用域与事务隔离

为了防止试探污染与分支事实泄漏，elaboration 内部保存的每一条语义事实都必须附带五项作用域元数据：

| 元数据维度 | 保护的不变量 |
|---|---|
| **声明或调用来源** | 隔离不同调用点的局部推断变量与诊断归属 |
| **绑定环境（Lexical Env）** | 防止内部块或后序实参的绑定泄漏到非法词法位置 |
| **执行阶段（Phase）** | 防止 comptime 事实与 runtime 事实越界混用 |
| **分支前提（Branch Premise）** | 保证 `if ... is ...` 或 `when` 分支引入的细化事实仅在该前提下生效 |
| **候选事务归属（Candidate Scope）** | 保证未提交候选试探写入的临时约束在失败回退后彻底消失 |

使用统一的共享内存池（例如线程局部 Bump Arena）仅是一种存储优化手段，**绝不授予跨上述五类边界随意读取事实的权利**。当一条已确立的类型关系推动了下游受阻任务重试时，恢复执行前必须再次核对前提仍然有效——绝不能把一个已经失效的候选曾经试探写入的类型当作 lambda 的永久参数上下文。

### 失败归因与成本度量

Elaboration 的错误报告应精准区分五类根因，避免将不同阶段的错误混为一谈：

| 诊断根因类别 | 典型触发条件 | 关联抑制策略 |
|---|---|---|
| **找不到名称** | 词法作用域与导入槽位均无匹配声明 | 标记对应表达式为错误占位，抑制下游连锁“类型未知”噪音 |
| **阶段不符** | 向 `comptime` 参数传入 runtime 值，或在纯编译期语境触发非纯运行时操作 | 明确标出形参要求阶段与实参实际阶段 |
| **实参类型或角色冲突** | 两个合法信息来源对同一推断变量给出互斥约束，或重复供应同一具名槽位 | 同时指出冲突双方源码位置，不因先后次序偏袒先检查方 |
| **协议来源歧义** | 多个同等优先级的 trait 成员或 `implicit` 候选同时适用 | 列出所有竞争候选声明位置，要求显式路径或具名实参消歧 |
| **刚性参数缺少操作依据** | 在 `ordinary` 定义体内对未受约束的泛型参数执行具体运算或成员访问 | 指出参数刚性量化边界，提示补充精确 trait 约束或限定具体类型 |

当某个信息生产者已经明确失败时，依赖该生产者的下游任务（例如等待该实参提供类型的 lambda）必须立即关联该上游失败或抑制二次噪音诊断，而不能无限期挂起或抛出误导性的“无法推断类型”主错误。

在编译器性能观测中，应分别记录**表达式检查次数、实际挂起与唤醒次数、协议求值次数以及候选试探数量**。由于 elaboration 的实际计算量取决于类型计算深度与候选搜索分支而非单纯源码行数，对同一有效上下文内的重复事实观察可以局部缓存，但缓存键必须完整包含前提与上下文边界，绝不跨越未经验证的事务或分支复用。

### Elaboration 回归验收要点

为验证上下文检查引擎在复杂真实代码下的健全性与确定性，验收套件应成对覆盖正例与边界拒绝例：

1. **跨实参双向收敛**：后序实参向未标注 lambda 供给参数类型、外围返回类型向枚举缩略与 lambda 向下注入期望、多步链式 lambda 传递；
2. **求值顺序与副作用保真**：检查顺序重排后，带副作用实参在运行期仍严格按源码顺序求值且仅求值一次；闭包捕获与调用分离；
3. **刚性与身份边界**：`ordinary` 定义体内对刚性参数执行未声明运算必拒绝；运行时依赖 identity 不可改绑；范式头不因签名观察而展开；
4. **作用域与事务隔离**：候选试探回退后零残余赋值；`if ... is ... do` 局部细化不跨分支泄漏；上游生产者失败立即终止下游等待并避免次生噪音诊断。
