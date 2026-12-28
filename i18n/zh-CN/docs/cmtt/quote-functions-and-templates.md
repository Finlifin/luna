# 参数化代码、模板与规则接入

**语言：** [English](../../../../docs/cmtt/quote-functions-and-templates.md) · 简体中文

## 引言

`quote fn` 把一份 runtime 表达式代码抽象为可带参数复用的代码单元。在调用点应用它时，编译器先按顺序把普通实参各自求值一次并建立新鲜绑定，再将函数体强制接入（splice）到调用位置。这使开发者能够确定性地复用运行时代码片段、消除函数调用边界，而不必把正确性或性能押注于后端优化器是否决定内联。

与之互补，模板（`template`）提供两个层次的声明式复用：**简单模板**只复用函数签名，统一多份实现的对外接口契约；**高级模板**则借助 `quote lambda` 参数为使用者正文建立带类型的上下文环境与控制骨架。此外，带 arm 接入属性的 `template quote fn` 支持把分散定义的模式规则组合成受控的 `match` 分派集合。这两组机制分别解决“接口重复”与“控制／上下文代码重复”两类工程问题。

## 语法

```text
quote_function -> quote fn id(parameter*) (-> result)? clauses? (block | (= expr))?
contextual_parameter -> implicit quote parameter
body_parameter -> quote lambda parameter
template_signature -> template fn id(parameter*) (-> result)? clauses?
template_quote_signature -> template quote fn id(parameter*) (-> result)? clauses?
template_instance -> fn id use expr block
    | quote fn id use expr block
    | quote fn id(parameter*) use expr block
arm_import -> use expr
```

语法约定补充如下：

- **模板签名终结符**：不带函数体的纯签名模板（`template_signature` 与 `template_quote_signature`）以分号 `;` 结束；带正文的模板（如高级 `template fn`）则跟随块主体。
- **规则接入位置**：`arm_import`（`use expr`）出现在支持规则聚合的 `match` 表达式内部，与其他分支项之间用逗号 `,` 分隔；`expr` 所指向的目标必须提供合法的 arm 接入协议（例如标注了 `^attrs.quote_fn_template.for_match_arms` 的模板引用）。

## 正式定义

### 函数类别与执行阶段

`quote fn` **不属于** `comptime fn`。理解两者的根本差异是正确设计代码生成架构的前提：

- **`quote fn`**：其函数体描述的是在 **runtime** 执行的代码，调用时必须在编译期强制接入到调用点；而 `quote fn` 本身的代码描述可以在编译时被保存、传递与组织。
- **返回代码值的 `comptime fn`**：其函数体在 **comptime** 执行计算与结构组装，返回一个上下文代码值（如 `< Ψ |- T >`），再由使用处显式通过 `~<...>` 接入。

下表对比 Flurry 中四类主要函数的阶段与语义契约：

| 函数类别 | 主体执行阶段 | 调用点必须展开接入？ | 处于 `'(...)` 内是否计单洞？ | `return` 边界 | 支持 `implicit quote`？ |
|---|---|---|---|---|---|
| `fn` | runtime | 否（常规调用） | 否（普通 runtime 调用） | 本函数返回 | 否 |
| `inline fn` | runtime | 语义提示／优化内联，不构成 CMTT 强制接入契约 | 否 | 本函数返回 | 否 |
| `quote fn` | runtime（在调用点接入） | **是**（无法接入则编译报错，绝不回退为 runtime 调用） | **是**（计 1 个隐式接入点） | 本次 `quote fn` 应用的逻辑完成边界 | **是** |
| `comptime fn` | comptime | 在编译时求值；若返回代码值则由 `~<...>` 显式接入 | 若在 `~<...>` 操作数内则属 comptime 计算，外层 `~<...>` 计 1 洞 | 本 `comptime fn` 返回 | 否（可显式接收 `< Ψ \|- T >`） |

此外，带有 `where` 子句参数的泛型定义必须区分两个层次：外层带子句的参数化定义属于编译时实例化入口，实例化后得到的具体 `quote fn` 再按上述规则在调用点接入。普通 runtime 参数、`comptime` 参数与 `implicit quote` 上下文参数各自恪守所属阶段——绝不能仅仅因为 `quote fn` 的展开发生在编译时，就试图在编译时读取普通 runtime 实参的未来运行时内容。

### 普通实参、隐式参数与 `implicit quote` 上下文输入

`quote fn` 与模板签名中的五类参数各自承担明确职责：

| 参数语法 | 角色与阶段 | 求值与绑定语义 |
|---|---|---|
| `x: T` | 普通 runtime 参数 | 按调用处从左到右顺序**各求值一次**，建立新鲜绑定；形参多次出现不重算实参，形参未使用也不删除实参的副作用与清理。 |
| `comptime k: T` | 编译时值参数 | 在编译时求值并冻结，参与分支选择或类型计算，不进入 runtime 绑定。 |
| `implicit ctx: T` | 普通隐式参数 | 按 Flurry 常规隐式供应协议解析，遵循普通参数阶段与传递语义。 |
| `implicit quote v: T` | runtime contextual 输入 | 按合法绑定对应直接接入上下文 `Ψ`，保持原对象身份、别名关系与运行时依赖，不要求额外建立一个普通按值拷贝的参数槽。 |
| `quote lambda body: < Ψ \|- R >` | 模板正文参数 | 在高级模板中承接实例提供的代码块，按明确声明的上下文接口 `Ψ` 授予局部绑定并接入。 |

关于 `quote fn` 应用的展开契约：

- **强制接入，禁止静默降级**：每一次 `quote fn` 应用都必须在编译时成功完成接入；若因上下文缺失、类型不匹配、递归超预算或阶段冲突导致无法接入，编译器必须报告明确的编译错误，**绝不**静默退回成一个普通的 runtime 函数调用。
- **内部普通调用与递归终止**：`quote fn` 的主体内部完全可以调用普通的 runtime `fn`（这些普通调用在生成代码中保留为常规调用）。如果 `quote fn` 递归调用自身，其展开过程必须在有限步内实际终止且不超出编译时构造预算；标明 `quote fn` 并不意味着编译器允许无限展开。

### 逻辑完成边界（Logical Completion Boundary）

尽管 `quote fn` 在调用点完成接入而不必保留真实的机器调用栈帧，它在语义上依然保有严格的**逻辑完成边界**：

1. **`return` 仅完成本次 `quote fn` 应用**：在 `quote fn` 主体中执行 `return expr;`，会立即结束本次 `quote fn` 应用并将 `expr` 交付给该应用表达式的求值结果位置，**绝不会**直接令外层调用者函数返回。编译器在 IR 层面可用一个局部结果汇合出口（join block）来表达这层逻辑边界，既无需函数调用开销，又保持清晰的局部控制流。
2. **局部生命周期与清理不因展开而改变**：实参求值产生的临时量、主体内部声明的局部对象、错误传播（`!`）与早退路径上的 `Drop` 清理都严格遵守该逻辑完成边界。接入展开既不会把主体内部局部对象的寿命错误延长到外层调用者作用域，也不会跳过任何应执行的资源清理（参见[临时量](../resource-management/temporaries.md)与[清理展开](../resource-management/drop-elaboration.md)）。
3. **与裸 quote `'(...)` 封闭控制边界的区分**：裸表达式 `'(...)` 内部禁止未闭合的 `return`（DR-0019），因为裸 quote 没有自己的函数级返回边界；而 `quote fn` 自身声明了明确的函数返回签名与逻辑完成边界，因此主体内的 `return` 是完全闭合在本次 `quote fn` 应用内部的合法控制出口。

#### `quote fn` 应用展开的语义等价模型

为清晰界定求值次序、临时量析构与早退清理，一次调用 `qfn(arg_1, arg_2)`（带有普通参数 `p_1, p_2` 与上下文参数 `implicit quote ctx`）在接入点按如下等价步骤展开：

1. **按序求值普通实参**：从左到右依次求值 `arg_1`、`arg_2`，每个实参恰好求值一次，并绑定到具有全新内部身份的局部绑定 `p_1'`、`p_2'`（不因主体多次引用而重算，也不因未使用而省略求值）。
2. **绑定上下文输入**：将 `ctx` 直接解析为接入点已有的合法绑定身份，不额外构造按值副本，保留原对象别名与依赖关系。
3. **进入逻辑完成块**：执行 `quote fn` 主体；主体内部创建的局部对象按声明顺序登记清理责任。
4. **结果汇合与局部清理**：若主体执行 `return expr;` 或自然到达尾部表达式，均先求值结果表达式，随后按逆序对主体内部局部对象及新鲜形参绑定 `p_2'`、`p_1'` 执行 `Drop` 清理，最后把结果交付给外层调用表达式。

### 模板的两层复用

模板通过显式接口分离“签名契约”与“主体骨架”两个抽象层次（另见[函数模板](../functions/templates.md)）：

- **第一层：简单模板（签名复用）**：以 `template fn name(...) -> R;` 或 `template quote fn name(...) -> R;` 声明可复用的签名契约。使用者通过 `fn impl_name use template_name { ... }`、`inline fn impl_name use template_name { ... }` 或 `quote fn impl_name use template_name { ... }` 提供具体主体。实例严格保留自身声明的函数类别（普通 `fn` 仍是普通调用，`quote fn` 仍须强制接入），且不允许用 `comptime fn` 冒充 runtime 模板实例。
- **第二层：高级模板（上下文与控制骨架复用）**：高级 `template fn` 在参数列表中声明 `quote lambda body: < Ψ |- R >`（以及 `template test` 通过唯一锚定子句参数绑定测试正文），由模板自身搭建前置初始化、局部环境、资源托管或后置收尾逻辑，再在精确的上下文接口 `Ψ` 下通过 `~<body>` 接入使用者正文。**接口白名单原则**：模板正文能够看到哪些局部绑定，完全由 `quote lambda` 类型中的 `Ψ` 显式规定；模板内部未列入 `Ψ` 的其他局部变量对实例正文严格不可见，不会被隐式泄露。

#### 模板与规则接入形态全景对比

| 模板声明形态 | 复用内容 | 实例声明方式 | 上下文授予机制 | 最终调用／接入形态 |
|---|---|---|---|---|
| `template fn f(...) -> R;` | 仅函数签名契约 | `fn g use f { ... }` / `inline fn` / `quote fn` | 仅签名形参 | 保留实例自身类别（普通调用、内联或强制接入） |
| `template quote fn f(...) -> R;` | `quote fn` 签名契约 | `quote fn g use f { ... }` | 签名形参与 `implicit quote` | 在调用点强制完成接入 |
| 高级 `template fn`（含 `quote lambda`） | 签名 + 控制骨架 + 受控上下文 | `fn g use tpl { ... }` | 严格按 `quote lambda` 的 `< Ψ \|- R >` 白名单授予 | 模板体接入实例正文，生成完整函数体 |
| `template test`（唯一锚定子句参数） | 测试夹具与受控测试环境 | 测试实例引用模板 | 由模板约定的测试上下文接口授予 | 作为独立测试入口实例化执行 |
| 带 `for_match_arms` 的 `template quote fn` | 规则输入／输出签名与分派协议 | `quote fn r(case pat) use tpl { ... }` | `implicit quote` 先接外层接口，模式绑定归属各自主体 | 在 `match` 中通过 `use tpl` 按协议聚合为分支 |

### Quoted Arm 与 Open Code 规则接入

当大量互斥或分组的模式分支需要模块化维护（例如编译器 pass、字节码分派或事件处理器）时，可以通过带 arm 接入属性的 `template quote fn` 把每条规则定义为独立的函数级声明，再在目标 `match` 表达式中按协议集中接入：

- **规则级封装**：标注了 `^attrs.quote_fn_template.for_match_arms` 的 `template quote fn` 规定了共享的输入目标与结果契约；每条实例规则通过 `quote fn rule_name(case pattern) use template_name { body }` 同时声明模式与成功主体。
- **作用域隔离与上下文一致性**：每条规则的 `pattern` 所绑定的模式变量（如 `left`、`right`）仅归属于该规则自身的成功主体，互不干扰。若模板带有 `implicit quote` 等 contextual 输入，这些输入先统一连接到 `match` 所在的外层接口，再一致地同时供应给规则的模式、结果类型与成功主体。
- **单条非穷尽与聚合后穷尽**：配合 `^attrs.quote_fn_template.allow_non_exhaustive_instance`，单条规则可以只覆盖枚举或值域的一个子集；但在最终的 `match` 表达式中，经由 `use template_name` 接入的全部规则与手写分支合并之后，**仍然必须整体穷尽**或提供合法的默认／失败分支。
- **确定性选择协议**：哪些规则参与本次 `use` 聚合以及它们之间的分派顺序，完全由该模板关联的 arm 接入协议确定，**绝不能**依赖源文件扫描顺序、模块编译顺序或链接顺序做隐式推导。
- **专用协议边界**：`match` 中的 `use expr` 只消费实现了 arm 接入协议的目标，绝不把任意编译时数组或普通 comptime 容器自动当作可展开的规则集合。

## 常见示例

### 普通实参在主体中出现两次，但只求值一次

```flurry
quote fn twice(value: i32) -> i32 { value + value }

fn produce_number() -> i32 {
    println("produce");
    21i32
}

test { println("{}", twice(produce_number())); }
```

依次输出 `produce`、`42`。接入时先对 `produce_number()` 求值一次并绑定到新鲜局部变量，再在加法中两次读取该绑定，不会重复调用 `produce_number()`。

### 未使用的普通实参依然保留求值副作用

```flurry
quote fn discard_after_eval(unused: i32, keep: i32) -> i32 {
    keep
}

fn log_and_return() -> i32 {
    println("side effect");
    99i32
}

test { println("{}", discard_after_eval(log_and_return(), 42i32)); }
```

依次输出 `side effect`、`42`。即使 `unused` 在 `discard_after_eval` 主体中未被读取，普通实参仍按调用顺序求值一次，其副作用与资源清理契约绝不被自动删去。

### `return` 只完成本次 `quote fn` 应用，不返回外层调用者

```flurry
quote fn clamp(value: u32) -> u32 {
    if value > 8u32 { return 8u32; }
    value
}

fn caller(value: u32) -> u32 {
    let bounded = clamp(value);
    bounded + 1u32
}

test { println("{} {}", caller(20u32), caller(3u32)); }
```

输出 `9 4`。当 `value` 为 `20u32` 时，`clamp` 内部的 `return 8u32;` 仅结束本次 `clamp` 应用并将 `8u32` 赋给 `bounded`，随后 `caller` 继续执行 `bounded + 1u32` 返回 `9u32`，而不是直接让 `caller` 提前返回 `8u32`。

### 简单模板复用签名而不改变实例自身类别

```flurry
template fn unary(value: i32) -> i32;
fn ordinary use unary { value * 2i32 }
quote fn generated use unary { value * 2i32 }

test { println("{} {}", ordinary(21i32), generated(21i32)); }
```

两个调用的结果都是 `42`。虽然两者复用同一份签名模板 `unary`，但 `ordinary` 依然是普通 runtime 函数调用，而 `generated` 保留 `quote fn` 类别，在调用点强制完成接入。

### 高级模板向正文与 `implicit quote` 供应上下文变量

```flurry
quote fn add_current(value: u32, implicit quote current: u32) -> u32 {
    value + current
}

template fn with_current(
    value: u32,
    quote lambda body: < current: u32 |- u32 >,
) -> u32 {
    let current = value;
    ~<body>
}

fn adjusted use with_current { add_current(2u32) }

test { println("{}", adjusted(40u32)); }
```

输出 `42`。实例 `adjusted` 的正文在模板授予的上下文 `< current: u32 |- u32 >` 中接受检查；正文内调用 `add_current(2u32)` 时，`implicit quote current: u32` 直接通过合法默认对应接入同一个 `current` 绑定，全程无需读取编译时并不存在的 runtime 值。

### 将多入口规则经由 `use` 接入 `match`

下面是编译器规则分派的一个精简片段。模板 `evaluate_rule` 的接入集合包含独立定义的 `add_rule` 与 `multiply_rule`；两条规则的模式彼此互斥，不依赖规则收集顺序：

```flurry
enum Operation {
    literal(u32),
    add(u32, u32),
    multiply(u32, u32),
}

^attrs.quote_fn_template.for_match_arms
^attrs.quote_fn_template.allow_non_exhaustive_instance
template quote fn evaluate_rule(operation: Operation) -> u32;

quote fn add_rule(case .add(left, right)) use evaluate_rule {
    left + right
}

quote fn multiply_rule(case .multiply(left, right)) use evaluate_rule {
    left * right
}

fn evaluate(operation: Operation) -> u32 {
    operation match {
        use evaluate_rule,
        .literal(value) => value,
    }
}

test { println("{}", evaluate(Operation.multiply(6u32, 7u32))); }
```

输出 `42`。单条规则无需覆盖 `Operation` 的全部变体；经由 `use evaluate_rule` 与手写分支 `.literal(value) => value` 组合后，三个变体完整覆盖。`add_rule` 与 `multiply_rule` 中的 `left`、`right` 各自只属于自己的成功主体。

### 规则接入协同 `implicit quote` 上下文输入

当多条模式规则共同依赖外层环境中的某个 runtime 对象（例如只读偏移量或求值上下文）时，可以在模板签名中声明 `implicit quote` 输入；该上下文输入先统一连接到外层 `match` 作用域，再一致地供应给每条规则的模式、结果与成功主体：

```flurry
enum DeltaOp {
    keep,
    add_const(u32),
    sub_const(u32),
}

^attrs.quote_fn_template.for_match_arms
^attrs.quote_fn_template.allow_non_exhaustive_instance
template quote fn delta_rule(op: DeltaOp, implicit quote base: u32) -> u32;

quote fn add_const_rule(case .add_const(k)) use delta_rule {
    base + k
}

quote fn sub_const_rule(case .sub_const(k)) use delta_rule {
    if base >= k { base - k } else { 0u32 }
}

fn apply_delta(op: DeltaOp, base: u32) -> u32 {
    op match {
        use delta_rule,
        .keep => base,
    }
}

test {
    println("{} {}", apply_delta(DeltaOp.add_const(2u32), 40u32), apply_delta(DeltaOp.keep, 42u32));
}
```

输出 `42 42`。外层形参 `base` 通过合法绑定对应同时满足 `add_const_rule` 与 `sub_const_rule` 的 `implicit quote base: u32` 需求，无需在每个分支里手动搬运上下文参数。

### 模板后续普通语句不是 `finally`

以下示例展示高级模板中正文早退与后续普通语句的关系：

```flurry
enum StepErr {
    Aborted,
}

template fn with_step(
    flag: bool,
    quote lambda body: < active: bool |- !StepErr u32 >,
) -> !StepErr u32 {
    let active = flag;
    let value = ~<body>!;
    println("completed");
    value
}

fn run_step use with_step {
    if active {
        42u32
    } else {
        error StepErr.Aborted
    }
}

test {
    let ok = run_step(true)! { StepErr.Aborted => 0u32 };
    let err = run_step(false)! { StepErr.Aborted => 1u32 };
    println("{} {}", ok, err);
}
```

当 `flag` 为 `true` 时输出 `completed` 并返回 `42`；当 `flag` 为 `false` 时，`~<body>!` 触发错误传播并立即退出 `run_step`，模板中位于 `~<body>!` 之后的 `println("completed")` **不会**执行。若需要无论正常返回还是早退都必须执行的清理动作，必须依靠具备 `Drop` 协议的局部资源对象，而不是寄望于模板尾部普通语句。

### 拒绝例：模板正文访问未列入接口 `Ψ` 的内部局部变量

以下为独立拒绝例：

```flurry
template fn scoped_env(
    base: u32,
    quote lambda body: < exposed: u32 |- u32 >,
) -> u32 {
    let secret = base + 100u32;
    let exposed = base + 1u32;
    ~<body>
}

fn leak_attempt use scoped_env {
    exposed + secret
}
```

模板 `scoped_env` 的 `quote lambda` 接口只授予了 `exposed: u32`，并未暴露内部局部变量 `secret`。实例 `leak_attempt` 试图直接读取 `secret` 时，在作用域检查阶段即被拒绝。

### 拒绝例：在 `match` 中对非 arm 协议容器使用 `use` 或遗漏穷尽覆盖

以下为独立拒绝例：

```flurry
fn incomplete_eval(operation: Operation) -> u32 {
    operation match {
        use evaluate_rule,
    }
}
```

即使 `evaluate_rule` 允许单条规则非穷尽，最终的 `match` 表达式仍然必须覆盖全部变体。这里缺少 `.literal(_)` 分支且没有通配兜底分支，编译器在穷尽性检查阶段拒绝该 `match`。同理，若把 `use` 的目标换成普通的编译时数组或未声明 arm 接入协议的函数，编译器也会直接拒绝。

### 拒绝例：单份 quote 内连续两次调用 `quote fn` 触发单洞违例

以下为独立拒绝例：

```flurry
pure comptime fn double_quote_call() -> < x: i32 |- i32 > {
    '(twice(x) + twice(x))
}
```

在 `'(...)` 的 runtime 主体内部，每一次 `quote fn` 应用都计为一个隐式接入点。此处连续两次应用 `twice` 导致当前 quote 出现 2 个洞，违反单洞规则而被拒绝（若在普通 runtime `fn` 中写 `twice(x) + twice(x)` 则完全合法，因为普通函数体不是 quote）。

### 拒绝例：将 `quote fn` 当作 runtime 函数指针传递或无限递归展开

以下为两则独立拒绝例：

```flurry
fn take_runtime_fn(f: fn(i32) -> i32) -> i32 {
    f(21i32)
}

fn invalid_quote_fn_value() -> i32 {
    take_runtime_fn(twice)
}

quote fn infinite_quote(n: u32) -> u32 {
    if n == 0u32 { 0u32 } else { infinite_quote(n - 1u32) + 1u32 }
}
```

第一例被拒绝：`quote fn` 必须在调用点完成编译时接入，不退化为普通的 runtime 函数指针或间接调用目标。第二例中，由于形参 `n` 是普通 runtime 参数，编译器在编译时无法判断 `n == 0u32` 是否终止，`infinite_quote` 的强制展开会触发编译时展开预算溢出而被拒绝；处理运行时动态次数的递归应当使用普通 `fn` 或 runtime 循环。

## 与 Rust / Zig / C / C++ 的关键差异

- **C++**：C++ 的 `inline` 说明符主要影响链接规则并向优化器提供提示，并不在语言契约上保证消除调用；C++ 函数模板负责按实参实例化生成独立函数定义（[C++ inline](https://eel.is/c++draft/dcl.inline)、[C++ 函数模板](https://eel.is/c++draft/temp.fct)）。
- **C**：C 预处理宏通过文本／token 替换展开代码，既不保证实参只求值一次，也不维护带类型的上下文接口或逻辑 `return` 边界。
- **Rust 与 Zig**：Rust 宏与 Zig `comptime` 同样支持在编译期控制生成结构与代码复用。
- **Flurry**：`quote fn` 与模板在此基础上提供四项组合契约——调用点必须完成接入、普通实参按序一次求值、通过 `implicit quote` 与 `quote lambda` 维持带身份的 contextual 绑定，以及 `quote fn` 独立的逻辑完成边界。

## 运行时实现设计引导

- **局部边界与临时量清理**：接入后的代码完整保留实参临时量、局部控制出口以及普通资源管理责任。尾部表达式结果直接交付给调用表达式位置；主体中的提前 `return` 跳转至本次应用专属的结果汇合点，并在跳转沿途执行主体内局部对象的 `Drop` 清理。
- **模板后续语句不是 `finally`**：在高级模板中，位于 `~<body>` 之后的普通语句不是异常处理意义上的 `finally` 块。如果实例正文通过合法的错误传播、早退控制流或异常中断提前退出，**只有**由资源管理协议登记的清理动作（`Drop` 等）保证执行；编译器绝不能因为后续代码写在模板定义中，就强行在被跳过的路径上额外执行普通语句。

## 编译器实现引导

实现 `quote fn`、模板与规则接入时，编译器按以下七个有序步骤推进：

1. **分类与编译时实例化**：识别被调目标的真实定义类别（`fn` / `quote fn` / `template`）以及每个参数的角色（普通、`comptime`、`implicit`、`implicit quote`、`quote lambda`），先完成外层子句参数与 `comptime` 参数的合法实例化。
2. **普通实参一次求值与新鲜绑定**：严格按源码实参顺序生成一次求值序列，为每个普通形参分配全新的局部身份，避免重复求值或漏删副作用。
3. **上下文输入接入**：通过合法默认对应或显式替换供应全部 `implicit quote` 输入，完整保持原对象的 runtime 身份、别名与依赖类型约束。
4. **逻辑完成边界与主体接入**：为 `quote fn` 建立独立的结果汇合出口作为逻辑完成边界再接入主体；对高级模板中的 `~<body>`，则严格按模板授予的接口与控制出口接入实例正文。
5. **Arm 规则同步实例化与穷尽性核验**：对 `use` 聚合的每条 arm 规则，同步实例化其模式与成功主体并隔离各自的模式绑定，最后在目标 `match` 处统一执行穷尽性、重叠诊断与分支结果类型汇合。
6. **隐式接入点单洞计数**：若 `quote fn` 应用或 `use` 聚合出现在外层 `'(...)` 内部，须将其计为外层 quote 的 1 个隐式接入点；被调 `quote fn` 的自身主体另行独立检查，绝不能按展开后的最终节点数事后免除单洞限制。
7. **展开后全量核验与展开链诊断**：在展开后的真实目标程序上完成类型、错误行、效应行、移动与清理检查；凡是无法兑现的接入、递归预算溢出或上下文缺失，都必须附带完整的展开链（expansion stack）与原始模板／规则来源位置。

增量编译缓存必须严格区分模板接口签名、具体实例主体、参与聚合的规则集合以及生效的上下文替换映射。不同模板实例或同一 `quote fn` 的两次调用中即便声明了同名的局部变量，也绝不能共享同一个 runtime 绑定身份。

## 相关规范

- [CMTT：带上下文的代码生成](index.md)
- [引用代码与控制生成阶段](quotation-and-stages.md)
- [上下文、绑定身份与替换](contexts-and-substitution.md)
- [在编译时组装有限程序](program-construction.md)
- [内联与引用函数](../functions/inline-and-quote.md)
- [函数模板](../functions/templates.md)
- [编译时函数](../functions/comptime_fn.md)
- [官方属性键](../comptime/official-attribute-keys.md)
- [临时量](../resource-management/temporaries.md)
- [清理展开](../resource-management/drop-elaboration.md)
