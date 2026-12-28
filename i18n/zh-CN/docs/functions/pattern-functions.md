# 函数级模式与分散定义

**语言：** [English](../../../../docs/functions/pattern-functions.md) · 简体中文

## 概述

当一个操作面对多种不同输入形态时，既可以在单一函数体内部编写集中式 `match`，也可以把每个分支主体直接写在对应的参数模式旁。对调用者而言，接口始终保持唯一且不变；模式匹配成功后，对应分支主体直接使用这次匹配解构出来的绑定。

在编译器 pass、指令解释器或协议路由等大型系统中，单一操作往往包含数十种输入形态。函数级模式（function-level patterns）允许在**所属 package 内部**将这些处理分支按功能域分散到不同模块文件中，同时保留包级封闭性与完整的覆盖性检查。

更进一步，代码生成不仅需要复用表达式代码，还需要复用“输入模式 + 成功绑定 + 分支主体”这一整体规则单元。Flurry 通过 `quote fn` 结合函数级 `case` 参数，为 [CMTT 模式与 arm](../cmtt/patterns-and-arms.md) 提供了 **quoted arm** 的表面载体，确保分散定义的规则能够安全地保留绑定方向并组装到目标匹配结构中。

## 语法

~~~text
function -> pure? comptime? inline? (unsafe | spec | verified | atomic)? fn id(parameter*) (-> result)? clauses? (block | (= expr))?
quote_function -> quote fn id(parameter*) (-> result)? clauses? (block | (= expr))?
case_param -> case pattern
template_quote_signature -> template quote fn id(parameter*) (-> result)? clauses?
~~~

### 语法要点

- **复用全局模式语法**：`case_param` 中的 `pattern` 直接复用[全局语法](../../../../docs/grammar/syntax)的完整模式产生式（枚举变体、结构体解构、可选值 `null` / `x?`、字面量、通配符 `_` 及守卫等）。
- **包内封闭的 open fn**：本文中 **open fn** 指在所属 package 内封闭、由一条无主体公共签名（以 `;` 结尾）与若干带 `case` 参数的分支定义共同组成的函数级定义集合。它直接复用已有 `fn` 或 `quote fn` 签名及 `case` 参数，**不另引入新的函数修饰关键字**。
- **混合普通锚定参数与 `case` 参数**：同一函数签名中可以既有普通锚定参数（在所有分支中同名可见），也有一个或多个 `case` 模式参数；每个分支定义的参数列表位置必须与公共签名严格对齐。

## 正式定义

### 公共接口与分支定义

1. **公共签名的唯一契约权威**
   公共签名规定该函数的参数类型、返回类型、函数修饰以及前置/后置契约与效应上界。
   - 带 `case` 的参数在对应锚定位置上描述解构模式；
   - **`case` 不增加额外的 runtime 参数**，也**不把该位置变成可选输入**；调用方按完全标准的普通调用语法传递实参。

2. **统一实参求值与分支绑定隔离**
   调用函数级模式函数时，执行分为严格有序的两个阶段：
   - **第一阶段（实参准备）**：完全按普通函数调用规则，按源码顺序一次性求值并准备全部实参，不因分支数量多而重复求值实参；
   - **第二阶段（模式分派与主体执行）**：对已准备好的实参执行匹配分派，仅进入命中的分支主体。
   - **绑定局部性**：模式成功产生的绑定**仅在该分支主体内有效**；该分支主体必须独立兑现公共签名规定的返回类型与全部契约；
   - **失败路径隔离**：匹配失败的分支绝不交付任何成功绑定，也不能把某条成功路径中解构出的值或所有权带到其他分支。

3. **多参数组合覆盖**
   当函数在多个参数位置上同时使用 `case` 模式时，每条分支定义匹配的是**整组输入参数的组合**。
   - 某个参数位置上所有分支出现过的模式合起来覆盖了该参数类型，**并不意味着整组多参数组合已经覆盖所有合法调用**；
   - 覆盖性检查必须在所有 `case` 参数的联合乘积空间上进行，遗漏任何组合形态都必须报错。

### 定义集合的边界

1. **Package 内封闭性（Package-Closed）**
   open fn 的定义集合严格封闭在声明公共签名的所属 package 之内。
   - 允许将分支分散在当前 package 的不同模块与源文件中，便于按领域拆分大型分派；
   - **外部依赖包绝不能向该 open fn 添加新分支**。这保证了每个 package 在编译自身时都能掌握全部定义分支，完成完备的覆盖性检查与决策树生成；
   - 名称解析、可见性以及声明来源身份统一遵循[代码组织](../code-organization/index.md)规则，umbrella 组织方式也不扩大此封闭边界。

2. **文件扫描次序无关性**
   由于分支可以分布在不同源文件中，**文件扫描次序不提供程序可以依赖的模式优先级**。
   - 分散定义的各分支应当构成互斥且完整的输入分区，不依赖重叠分支的隐式书写先后；
   - 模式守卫条件和匹配效果仍须满足[模式匹配](../control-flow/pattern-matching/index.md)规则；“尝试测试一个分支的模式”绝不能被解释为“已经执行了该分支的成功主体”，未命中分支的移动或副作用不得提前提交。

### Quoted Arm 的绑定方向

在 CMTT 代码系统中，quoted code 明确区分为 `expr`、`pattern` 与 `arm` 三种类别，各自在“消费绑定”与“产出绑定”的方向上截然不同：

| 代码类别 | 对绑定的使用与方向 | 接入目标后必须检查的部分 |
|---|---|---|
| `expr` | **消费方**：使用 contextual 接口提供的外部绑定 `Γ \|- e : T` | 表达式结果类型、内存/代数效果及资源交付 |
| `pattern` | **生产方**：匹配成功后向下游提供新绑定 `p : T => Δ` | 输入类型匹配、成功绑定产出上下文 `Δ`、失败路径清理 |
| `arm` | **关联体**：将一个模式与消费其成功绑定的主体配对 `Γ; p => Δ; Γ, Δ \|- body : R` | 输入模式、成功绑定定向对应、分支结果、以及主体引用的外部上下文 `Γ` |

**规范细则**：
- **表面载体**：`arm` 直接通过 `quote fn` 加函数级 `case` 模式表达，**不另增独立的 `quote arm` 表面语法**。具体的模式输出上下文、定向类型检查与接合算法见 [CMTT 模式与 arm](../cmtt/patterns-and-arms.md)。
- **同名绑定身份隔离**：两条分支即便都在模式中写出名为 `value` 或 `slot` 的绑定，它们仍然分别属于各自的匹配作用域；**变量拼写相同绝不使它们共享同一个对象身份或存储槽位**。

### 模板与 Open Code

将模板与函数级模式结合，可形成面向多入口规则集合的 **open code** 架构：

| 机制选择 | 适用场景 | 表面形式 | 核心特点 |
|---|---|---|---|
| 普通函数 + 块内 `match` | 逻辑集中、分支数量适中 | `fn f(x: T) { x match { ... } }` | 全部逻辑位于单处，最直观 |
| 简单签名模板 | 多个独立函数共享签名与契约 | `template fn sig(...);` + `fn a use sig { ... }` | 见[签名抽象](templates.md#签名抽象) |
| 函数级模式（open fn） | 单一接口的大量分支在包内跨文件组织 | `fn f(x: T);` + 多处 `fn f(case ...)` | 包内封闭、调用方接口统一、自动覆盖检查 |
| 模板 + `quote fn` open code | 编译器 pass、路由集合等需将分散规则接入目标匹配结构 | `template quote fn ...` + 多处 `quote fn ... (case ...)` | 保留外部上下文与 quoted arm，目标处统一装配验证 |

**组合后的完整验证义务**：
- 规则组合必须端到端保留每条规则的**输入模式、外部 runtime 依赖、成功绑定与分支主体**；
- 目标位置在组装规则后仍须执行完整的**类型检查、控制流分析、模式覆盖性检查及资源/清理检查**——代码生成绝不免除任何静态安全义务；
- quoted code 本身是 **comptime 值**，而组合完成后执行匹配与分支计算的是生成出来的 **runtime 程序**。

## 常见示例

### 按命令形态分派

~~~flurry
enum Command {
    idle,
    read { slot: u32 },
    write { slot: u32, value: u32 },
}

fn describe(command: Command) -> ?u32;

fn describe(case .idle) -> ?u32 {
    println("idle");
    null
}

fn describe(case .read { slot }) -> ?u32 {
    println("read {}", slot);
    slot
}

fn describe(case .write { slot, value }) -> ?u32 {
    println("write {} = {}", slot, value);
    slot
}

test {
    let target = describe(Command.write { slot: 2, value: 7 });
    target match {
        null => println("no target"),
        slot? => println("target {}", slot),
    }
}
~~~

输出 `write 2 = 7`、`target 2`。调用仍只交付一个 `Command`；`.write` 分支从中解构出 `slot` 和 `value`，再计算公共接口要求的 `?u32`；`.read` 与 `.idle` 的主体均没有执行。

### 对照普通 `match` 的绑定关系

接续 `Command`，下面将相同的处理写在一个函数主体中：

~~~flurry
fn describe_local(command: Command) -> ?u32 {
    command match {
        .idle => {
            println("idle");
            null
        },
        .read { slot } => {
            println("read {}", slot);
            slot
        },
        .write { slot, value } => {
            println("write {} = {}", slot, value);
            slot
        },
    }
}
~~~

两个版本都只在成功分支中提供相应解构字段。函数级写法把各个主体分开组织，没有给调用者增加另一套传参方法。

### 混合普通锚定参数与 `case` 参数

普通锚定参数在所有分支中保持可用，而 `case` 解构绑定仍严格局限于对应分支。接续 `Command`：

~~~flurry
fn describe_tagged(prefix: u32, command: Command) -> u32;

fn describe_tagged(prefix: u32, case .idle) -> u32 {
    prefix
}

fn describe_tagged(prefix: u32, case .read { slot }) -> u32 {
    prefix + slot
}

fn describe_tagged(prefix: u32, case .write { slot, value }) -> u32 {
    prefix + slot + value
}

test {
    println("{} {}",
        describe_tagged(100, Command.idle),
        describe_tagged(100, Command.write { slot: 2, value: 7 }),
    );
}
~~~

输出 `100 109`。实参 `prefix` 与 `command` 按源码顺序各求值一次，命中分支同时访问公共参数 `prefix` 与本分支解构出的字段。

### 多参数模式覆盖整个组合

~~~flurry
fn smaller_present(first: ?u32, second: ?u32) -> u32;

fn smaller_present(case null, case null) -> u32 {
    0
}

fn smaller_present(case first?, case null) -> u32 {
    first
}

fn smaller_present(case null, case second?) -> u32 {
    second
}

fn smaller_present(case first?, case second?) -> u32 {
    if first < second {
        first
    } else {
        second
    }
}

test {
    println("{}", smaller_present(null, null));
    println("{}", smaller_present(7, null));
    println("{}", smaller_present(null, 9));
    println("{}", smaller_present(7, 9));
}
~~~

输出 `0`、`7`、`9`、`7`。四个组合分别覆盖“缺失 / 存在”的两维输入乘积空间；最后一个主体同时获得两个已解包的 `u32`。

如果删去最后一个分支，即使两个单维参数各自都出现过 `null` 与 `x?`，仍会留下 `(first?, second?)` 未覆盖输入并被编译期拒绝：

~~~flurry
-- 拒绝：缺少 (first?, second?) 组合分支，多参数模式覆盖不完整。
fn incomplete_smaller(first: ?u32, second: ?u32) -> u32;

fn incomplete_smaller(case null, case null) -> u32 { 0 }
fn incomplete_smaller(case first?, case null) -> u32 { first }
fn incomplete_smaller(case null, case second?) -> u32 { second }
~~~

### 拥有型载荷在分支中的移动与清理

当 `case` 模式解构包含非 `Copy`（实现 `Drop`）载荷的枚举时，每条分支独立管理自身绑定的清理责任：

~~~flurry
struct Payload {
    id: u32,
}

impl Drop for Payload {
    fn drop(*self) {
        println("drop payload {}", self.id.*);
    }
}

enum Packet {
    empty,
    single { item: Payload },
    pair { left: Payload, right: Payload },
}

fn consume_payload(item: Payload) -> u32 {
    item.id
}

fn process(packet: Packet) -> u32;

fn process(case .empty) -> u32 {
    0
}

fn process(case .single { item }) -> u32 {
    consume_payload(item)
}

fn process(case .pair { left, right }) -> u32 {
    let keep = consume_payload(left);
    -- right 未被移出，在本分支退出时按局部作用域清理。
    keep
}

test {
    println("res {}", process(Packet.pair {
        left: Payload { id: 1 },
        right: Payload { id: 2 },
    }));
}
~~~

输出 `drop payload 1`、`drop payload 2`、`res 1`。在 `.pair` 分支中，`left` 在 `consume_payload(left)` 返回前销毁，`right` 留在该分支作用域内并在分支退出时清理；其他未命中分支的绑定作用域根本未进入。

### 绑定只在自己的分支内存在（拒绝例）

接续 `Command`，以下是独立拒绝例：

~~~flurry
-- 拒绝：.idle 分支模式未产出 slot，不能引用其他分支的同名绑定。
fn invalid(command: Command) -> u32;

fn invalid(case .idle) -> u32 {
    slot
}

fn invalid(case .read { slot }) -> u32 {
    slot
}

fn invalid(case .write { slot, value: _ }) -> u32 {
    slot
}
~~~

`.idle` 分支没有产生 `slot`。另两个分支声明了同名绑定，不为 `.idle` 提供任何输入；绝不能从其他规则的局部名字推导这里存在一个可读值。

同样，分支定义不能篡改公共签名的参数个数或位置：

~~~flurry
-- 拒绝：case 分支不得比公共签名增加额外的 runtime 参数。
fn invalid_arity(command: Command) -> u32;

fn invalid_arity(case .idle, extra: u32) -> u32 {
    extra
}
~~~

### `quote fn` 保留模式与成功主体

~~~flurry
quote fn value_or_zero(value: ?u32) -> u32;

quote fn value_or_zero(case null) -> u32 {
    0
}

quote fn value_or_zero(case value?) -> u32 {
    value
}

fn input() -> ?u32 {
    println("input");
    7
}

test {
    println("{}", value_or_zero(input()));
}
~~~

输出 `input`、`7`。

**接入与绑定要点**：
- `value_or_zero` 是 `quote fn`，代码接入必须在编译期完成，且实参 `input()` 严格按普通实参规则**只求值一次**（打印一次 `input`）；
- `case value?` 分支主体中的 `value` 指向本次成功匹配交付的绑定；接入时必须同时保存模式与主体对它的定向引用，绝不能先把主体当作无上下文表达式拿走，再期待调用处碰巧有同名局部变量补齐它；
- 该例将完整分支集合用于一个 `quote fn` 接口；若分散规则需要接入到外部目标匹配结构中，还须由模板接口交付所需的外部上下文，并在目标处完成覆盖性、效果和资源检查。

### Quoted Arm 的上下文流向与绑定对应示意

为了更直观地把握 `expr`、`pattern` 与 `arm` 的差异，考虑将多条分散定义的 `quote fn` 分支接入一个携带外部上下文 `scale: u32` 的目标分派场景：

~~~flurry
enum Metric {
    zero,
    single { count: u32 },
    delta { base: u32, diff: u32 },
}

quote fn evaluate_metric(metric: Metric, implicit quote scale: u32) -> u32;

quote fn evaluate_metric(case .zero, implicit quote scale: u32) -> u32 {
    0
}

quote fn evaluate_metric(case .single { count }, implicit quote scale: u32) -> u32 {
    count * scale
}

quote fn evaluate_metric(case .delta { base, diff }, implicit quote scale: u32) -> u32 {
    (base + diff) * scale
}

test {
    let scale: u32 = 3;
    let total = evaluate_metric(Metric.delta { base: 4, diff: 6 }, .scale = scale);
    println("total {}", total);
}
~~~

输出 `total 30`。三条分支分别展示了不同的上下文组合方式：
1. `.zero` 分支：模式不产出局部绑定（`Δ = ∅`），主体也不消费 `scale`；
2. `.single { count }` 分支：模式产出 `Δ = { count: u32 }`，主体在合并上下文 `Γ, Δ = { scale: u32, count: u32 }` 下检查；
3. `.delta { base, diff }` 分支：模式产出 `Δ = { base: u32, diff: u32 }`，主体同时使用外部 contextual 绑定 `scale` 与本分支解构绑定 `base`、`diff`。

接入完成后，实参 `Metric.delta { base: 4, diff: 6 }` 仅求值一次，外部绑定 `scale` 按合法绑定对应直连调用点作用域中的 `scale`，而三条分支的局部解构绑定彼此完全隔离。

### 跨 Package 附加分支与未匹配守卫的边界（规则说明）

1. **禁止跨包扩展 open fn**：
   假设 `pkg_a` 定义了 `pub fn classify(code: u32) -> u32;` 及其内部分支，外部依赖包 `pkg_b` 导入 `pkg_a.classify` 后，绝不允许在 `pkg_b` 中追加新的 `fn pkg_a.classify(case ...) -> u32`。若 `pkg_b` 需要面向不同输入扩展行为，应通过 trait 或高阶接口组合，而非破坏 `pkg_a` 的包封闭覆盖保证。
2. **模式守卫失败不污染后续分支**：
   当某条函数级分支的模式附带守卫条件（如 `case n if n > 10`）时，守卫只在观察契约下检验；若守卫求值为 `false`，该分支的主体绝不执行，本分支尝试匹配过程中产生的临时局部状态先行清理，随后决策结构继续尝试满足条件的互斥分支。

   ~~~flurry
   fn bucket(value: u32) -> u32;

   fn bucket(case n if n == 0) -> u32 {
       0
   }

   fn bucket(case n if n > 0 and n <= 10) -> u32 {
       1
   }

   fn bucket(case n if n > 10) -> u32 {
       2
   }

   test {
       println("{} {} {}", bucket(0), bucket(5), bucket(42));
   }
   ~~~

   输出 `0 1 2`。三条带守卫的分支构成互斥且完整的 `u32` 值域划分，不依赖各分支在包内的文件扫描顺序。若缺少兜底区间（例如去掉 `n > 10` 分支），覆盖性检查将因无法证明所有 `u32` 值均有命中分支而报错。

## 与 Rust / Zig / C / C++ 的关键差异

| 维度 | Flurry | Rust | Zig | C / C++ |
|---|---|---|---|---|
| 函数级按值形态分派 | 包内封闭的 `case` 参数分支直接把输入模式与独立主体绑定 | 在函数体内使用 `match` 表达式集中分派 | 在函数体内使用 `switch` 表达式分派 | 在函数体内用 `switch`/`if` 分派后调用辅助函数；C++ 函数重载仅依据静态类型而非运行时值形态 |
| 跨文件组织与穷举保证 | 允许在所属 package 内跨文件分散定义分支，同时对外封闭以做完整覆盖检查 | `match` 分支集中于同一处；跨模块扩展使用 trait 分派 | `switch` 集中于函数体，要求穷举所有标签 | 无跨文件模式穷举检查 |
| 代码生成层 `arm` 载体 | `quote fn` + `case` 直接表达带定向绑定证明的 CMTT quoted arm | 宏操作 token 流，展开后由类型检查器事后报错 | comptime 反射可生成分支代码，无独立 quoted arm 类型类别 | 预处理宏仅文本替换，无绑定方向保证 |

具体参考：
- Rust 可在函数体中使用 `match`，C、C++ 和 Zig 可在函数体中分派输入，再调用对应辅助函数。Flurry 的函数级模式直接将输入模式与各个主体关联；它也不同于仅依据静态参数类型选择函数的重载。[Rust match](https://doc.rust-lang.org/reference/expressions/match-expr.html)、[Zig switch](https://ziglang.org/documentation/master/#switch)。模板层的对照见[函数模板](templates.md#与-rust--zig--c--c-的关键差异)。

## 运行时实现设计引导

1. **决策结构降码与单次求值守恒**
   普通函数级分支在检查完成后降码为一个统一的匹配决策结构（决策树或匹配自动机）：
   - 先按源码顺序一次性取得整次调用的全部实参；
   - 再依据决策结构观察所需标签（tag）与载荷字段，仅进入并执行命中的成功主体；
   - 允许多个分支共享公共判别测试步骤，但**绝不能重复计算源实参**，也**绝不能把仅属于成功路径的移动操作提前到仍可能匹配失败的位置**。

2. **公共结果槽与分路径清理**
   - 各分支主体的结果统一交付到公共结果位置；
   - 每条分支路径各自跟踪解构绑定与剩余局部责任，在路径退出时精确执行逆序清理，未命中分支的绑定与清理绝不介入；
   - `quote fn` 的函数级模式在接入后消去独立调用边界，但生成程序中仍必须完整保留同一套实参准备、决策分派、控制流汇合与责任清理关系。

## 编译器实现引导

1. **接口归属与包内聚合**：确定公共接口身份及其所属 package，在同一 package 范围内收集归属于该接口的全部函数级分支定义，拒绝外部包添加分支。
2. **签名对齐与类型供给**：以公共签名为每个 `case` 参数提供输入类型，核验 `case` 参数与锚定位置一一对应，不引入多余参数或非法形态。
3. **分支独立检查**：对每条分支建立彼此隔离的成功绑定环境，在该环境下检查主体以及是否兑现公共结果类型、效果和后置契约。
4. **联合模式覆盖检查**：将所有分支的参数模式组合整体送入模式匹配检查器，记录覆盖情况、失败路径与分支入口事实，保证分派不依赖文件扫描顺序。
5. **Quoted Arm 一致性替换**：对 `quote fn` 的 quoted arm 同时保存模式、外部上下文、成功绑定、主体和来源；接入目标时执行一致的卫生重命名与上下文替换。
6. **目标组合复核**：在组合后的目标函数或目标匹配结构上重新核对最终结果、效果、资源状态和退出清理。
7. **决策结构代码生成**：生成最终匹配决策结构及调用或接入实现，严格保持原始实参求值次数与清理顺序。

### 复杂度与诊断矩阵

- **基础成本**：分支登记与归组的基础成本按声明数量线性增长（`O(n)`）；模式覆盖矩阵分析、守卫条件证明与代码接入成本按具体规模另计。
- **核心禁忌**：不能以文件枚举顺序代替未交付的分派依据，也不能因为两个分支的解构环境字段数恰好相同就复用同一组成功绑定身份。

| 诊断类别 | 报错必须包含的定位与说明 |
|---|---|
| 分支所属接口无法确定 / 跨包扩展 | 指向分支声明位置；若为跨包附加，指出公共接口所属 package 与包封闭规则 |
| `case` 与锚定位置不符 | 同时指出公共签名参数位置与分支中不匹配的参数位置 |
| 成功绑定缺失 | 指出分支主体中未定义的标识符及当前分支模式实际产出的绑定集合 |
| 结果不满足公共要求 | 指出分支主体出口与公共签名返回类型或后置契约的冲突 |
| 输入组合未覆盖 | 同时保留聚合接口位置与具体遗漏的输入形态反例（含多参数组合） |
| 规则上下文无法接入目标 | 同时保留分支规则源码位置与目标匹配聚合位置，指明缺失或不兼容的外部上下文绑定 |
