# 引用代码与控制生成阶段

**语言：** [English](../../../../docs/cmtt/quotation-and-stages.md) · 简体中文

## 引言

引用（quote）一个表达式会捕获它的带类型程序结构作为编译时代码值，而不是立即执行它。编译时生成器可以读取配置、在多个代码片段之间做静态选择、逐层组合逻辑，最后在接入（splice）完成后把成品代码交付给运行时，由运行时针对真实的 runtime 输入执行相应操作。

这种两阶段分离机制使程序结构能够在编译时完全确定，同时清晰保留 runtime 值、副作用、代数效应与资源生命周期真正发生的时间与空间边界。

## 语法

```text
contextual_expr_type -> unsafe? < runtime_binding* |- expr >
quote_expr -> '(expr) | '[ substitution* ] (expr)
splice_expr -> ~<expr> | ~[ substitution* ] <expr>
quote_function -> quote fn id(parameter*) (-> result)? clauses? (block | (= expr))?
```

在 `contextual_expr_type` 中，可选前缀 `unsafe` 标明代码主体内部使用了需要不安全上下文的操作；`< runtime_binding* |- expr >` 分别声明主体所需的有序 runtime 上下文接口 `Ψ` 以及求值后交付的 runtime 结果类型 `T`。

## 正式定义

### 引用保存什么

上下文表达式类型 `< Ψ |- T >` 描述一份编译时代码值：当 `Ψ` 中的全部 runtime 绑定都得到合法供应时，该表达式主体在 runtime 求值并交付类型为 `T` 的结果。这一类型包含以下核心语义边界：

- **空上下文 `<>` 不保证代码纯洁**：`Ψ` 为空（`< |- T >`）仅表示主体不依赖局部开放绑定，**绝不**保证主体没有全局状态访问、没有 I/O 或没有代数效应。
- **固定声明来源与词法绑定身份**：构造 quote 时，代码中已经解析的声明来源（provenance）与外层绑定关系立即被固定下来。接入点之后出现的同名局部遮蔽不会劫持已记录的绑定身份。
- **允许保留尚待实例化的义务**：一份 quote 可以保留合法的泛型参数、trait 约束或尚未单态化的接口义务，但在交付目标 runtime IR 之前，本次实际接入所需的全部检查与义务都必须完全兑现。

#### 封闭控制边界与 `unsafe` 能力传播（DR-0019）

普通表达式 quote（`'(...)`）严格遵循**封闭控制边界**（DR-0019 选项 1）：

- **禁止逃逸控制转移**：禁止在 quote 主体内部书写未在 quote 内部闭合的 `return`、`break`、`continue` 或 `resume`，也禁止指向外层函数的错误传播（`!`）或可选传播（`?`）。
- **保留内部局部控制目标**：在 quote 主体内部自行声明的函数、闭包、循环与效应处理器各自保有自己的内部控制目标，不受外部边界影响。
- **完整保留错误行与代数效应行**：quote 内部产生且未在内部处理的错误行 `!E` 与代数效应行 `#Eff` 不会被静默吞没，而是完整体现在代码结果类型中（例如 `< Ψ |- !E #Eff T >`），并在 splice 接入点按常规错误与效应规则接受检查。
- **`unsafe` 能力自动传播**：若 quote 主体内部包含 `unsafe { ... }` 或其他要求不安全上下文的操作，其代码类型自动携带 `unsafe` 标记（`unsafe < Ψ |- T >`），且对应的 splice 接入点必须处于 `unsafe` 函数或 `unsafe { ... }` 块内。普通的 `safe` 编译时生成器不得借由 quote 将 `unsafe` 操作静默注入安全的 runtime 函数。

| `'(...)` 内部构造 | 在 `< Ψ \|- T >` 中的表示方式 | 接入点（splice）要求 |
|---|---|---|
| quote 内部自建循环的 `break` / `continue` | 合法，指向内部循环边界 | 常规 runtime 控制流 |
| 未在 quote 内闭合的 `return` / `break` / `continue` / `resume` | 构造 quote 时直接拒绝 | 不适用（封闭控制边界） |
| 内部未处理的错误传播 `!E` | 完整记录在结果类型 `< Ψ \|- !E T >` 中 | 接入点所在函数须声明 `!E` 或在接入处用 `! { ... }` 消除 |
| 内部未处理的代数效应 `#Eff` | 完整记录在结果类型 `< Ψ \|- #Eff T >` 中 | 接入点所在上下文须声明 `#Eff` 或用 `# { ... }` 处理 |
| 内部使用 `unsafe { ... }` 或调用 `unsafe fn` | 自动传播为 `unsafe < Ψ \|- T >` | 接入点必须位于 `unsafe` 函数或 `unsafe { ... }` 块内 |

### 严格两阶段模型

Flurry 的 CMTT 代码生成采用严格的**两阶段（two-stage）**分层：

1. **编译时阶段（`comptime`）**：代码生成器、上下文代码值（`< Ψ |- T >`、`< T -| Ψ >`）、类型值（`Type`）以及组合元信息完全存活于编译时。
2. **运行时阶段（`runtime`）**：被接入的代码主体在运行时针对真实的 runtime 对象、内存与效应执行。

当 `~<operand>` 出现在 runtime 位置（或 runtime quote 主体中）时，其操作数 `operand` 回到 `comptime` 阶段计算并取得一份代码值，随后将该代码主体接入外层 `runtime` 位置。即使 `operand` 调用的生成器内部再次构造另一份 quote，整个系统仍然只有**编译时**与**运行时**两个阶段，不存在由 runtime 代码动态生成第三阶段代码的机制。

这一架构导出三项刚性限制：

- 不存在通用的 runtime quote 值，也没有运行时动态解释/编译 CMTT 代码的机制。
- 不能通过将 `Type` 或引用代码值放宽到 `Any`，就把它装入 runtime 结构体字段或作为 runtime 函数返回值交付。把 `Type` 或代码值用作编译时参数，与真正交付为 runtime 字段，属于完全不同的阶段要求。
- **普通数据 `Splice` 协议与代码接入分离**：普通编译时数据通过 `Splice` 协议物化为运行时常量值（参见[跨阶段值传递](../comptime/quoting-and-splicing.md)），而 CMTT 代码 splice 接入的是程序主体与上下文绑定关系。为某种普通数据类型实现 `Splice`，绝不会自动赋予它代码类别、上下文接口或控制边界的合法性。

#### 两阶段交互边界矩阵

下表汇总了 Flurry 中五类常见语法区域在两阶段模型中的精确职责与跨阶段限制：

| 语法区域 | 所属执行阶段 | 可读取哪些绑定 | 副作用发生时机 | 能否交付给 runtime 字段或返回值 |
|---|---|---|---|---|
| `comptime fn` 普通函数体 | `comptime` | 编译时参数、常量、`Type`、代码值 | 编译时（受 `pure` 约束） | 仅合法实现 `Splice` 的普通数据可物化；代码值与 `Type` 不可 |
| 表达式 quote 主体 `'(...)` | 构造在 `comptime`，主体在 `runtime` | 上下文 `Ψ` 绑定、固定外层 runtime 绑定、已物化编译时常量 | 延迟至接入后的 runtime | 不能直接作为 runtime 值，须先通过 `~<...>` 接入 |
| 接入操作数 `~<operand>` 内部 | 回到 `comptime` | 当前作用域可见的编译时绑定与生成器 | 编译时求值取得代码见证 | 交付展开后的 runtime 程序主体，而非代码值本身 |
| 普通 runtime `fn` 函数体 | `runtime` | runtime 形参、局部变量、已物化编译时常量 | 运行时 | 交付普通 runtime 值；不能返回 `< Ψ \|- T >` |
| 普通数据跨阶段提升（`Splice`） | `comptime -> runtime` | 编译时完成态数据（标量、定长数组、`struct` 等） | 编译时物化为静态常量表示 | 可以作为 runtime 常量值，但不提供代码主体或上下文接口 |

### Rank-1 上下文多态

上下文参数的多态量化仅限于生成器或模板的最外层（**rank-1**）。每次调用或实例化确定了本次使用的上下文接口后，函数体内的代码参数即固定指向这次实例化的上下文。用内部规范记号表示如下：

```text
允许：   forall Ψ, T. Expr(Ψ, T) -> Expr(Ψ, T)
不提供： 把 (forall Ψ. Expr(Ψ, T)) 作为普通参数传入，在函数体内部按任意不同的 Ψ 多次实例化
```

Rank-1 约束的实践边界如下：

- **允许跨调用复用**：同一个多态生成器可以在调用点 A 接收 `< x: i32 |- i32 >`，在调用点 B 接收 `< a: bool, b: u64 |- u64 >`，两次调用各自独立实例化 `Ψ`。
- **禁止单次调用内高秩重实例化**：不能把“对所有上下文多态的代码方案”当作一等参数传给函数，再由被调函数在体内用多个不相关的上下文去反复实例化它。
- **禁止伪造固定对象身份**：上下文多态不授予被调函数在单次调用内部凭空篡改已固定外部 runtime 对象身份的能力。
- **`any` 不是新的上下文量化变量**：使用 `Any` 或 `any` 不会隐式引入高秩上下文量化变量。

### 单洞约束（Single-Hole Restriction）

每一份 quote（`'(...)` 或 `'<...>`）的 runtime 主体内部**至多允许存在一个**代码接入点。下表给出各类语法构造对单洞预算的计数规则：

| quote 主体内部的构造 | 是否计入当前 quote 的单洞预算 | 规范规则 |
|---|---|---|
| 显式表达式接入 `~<e>` / `~[...]<e>` | 是（`+1`） | 出现在 runtime 主体任意位置均计一次。 |
| 显式模式接入 `~<p>` / `~[...]<p>` | 是（`+1`） | 与表达式接入共享同一单洞配额。 |
| 在 quote 内部调用 `quote fn` | 是（`+1`，隐式接入） | 计为外层 quote 的一个接入点；被调 `quote fn` 的自身主体另行独立检查。 |
| 带 arm 接入协议的 `use` 规则聚合 | 是（`+1`，按一次聚合计） | 无论聚合协议最终展开出多少条 match arm，整体仅计一次接入。 |
| 运行时互斥分支各写一次接入（`if c { ~<a> } else { ~<b> }`） | 是（合计 `+2`，**拒绝**） | 两个分支同属该 quote 的 runtime 主体；运行时互斥不合并静态洞数。 |
| 两次接入同一个代码变量（`~<a> + ~<a>`） | 是（合计 `+2`，**拒绝**） | 重复引用同一份代码值不抵消接入次数。 |
| 嵌套块或 quote 内部 runtime lambda 中的接入 | 是（各自 `+1`） | quote 内部的块与 runtime lambda 仍属于该 quote 的 runtime 主体。 |
| `~<...>` 操作数内部的 comptime 计算（如 `~<compose(a, b)>`） | 否（属于 comptime 操作数子树） | 仅最外层的 `~<...>` 计入一个洞；操作数内部运行于编译时阶段。 |
| 普通 runtime `fn` 函数体中的多个接入 | 不适用（普通函数不是 quote） | 普通 runtime 函数体不受单洞限制，可以包含任意多个独立接入点。 |

**禁止以事后优化豁免单洞违例**：即使展开后的常量折叠或死分支消除能够删除其中一个 splice 节点，也绝不能补救源码中原本包含两个洞的 quote。单洞约束是每份源码 quote 的局部静态良构性质，使编译器能够在线性时间内独立检查每一份 quote，无需先把整棵生成树完全展开。

需要强调的是，单洞约束限制的是**单次引用**的接入形态，并不限制生成器能构造多深、多复杂的程序：通过循环或递归将上一轮构造的完整代码接入下一层的单个洞中，可以构造任意多层语句、条件链或有限状态机（参见[在编译时组装有限程序](program-construction.md)）。

## 常见示例

### 引用输出动作不会在编译时提前输出

引用表达式把副作用推迟到接入后的 runtime 执行阶段：

```flurry
pure comptime fn greeting_code() -> < |- void > {
    '(println("hello"))
}

fn greet() { ~<greeting_code()>; }

test {
    println("before");
    greet();
    println("after");
}
```

运行时依次输出 `before`、`hello`、`after`。求值 `greeting_code()` 仅在编译时构造代码值而不会执行 `println`，因此生成器声明为 `pure comptime fn` 与生成主体内部存在 runtime I/O 动作毫不矛盾（参见[纯性与规范形式](../comptime/purity-and-normal-form.md)）。

### 通过单个洞逐层叠加计算

每次构造只占用一个洞来包装既有开放代码，同时完整保留其上下文接口 `x: i32`：

```flurry
pure comptime fn add_one(code: < x: i32 |- i32 >)
    -> < x: i32 |- i32 >
{
    '(~<code> + 1i32)
}

fn add_two(value: i32) -> i32 {
    const original: < x: i32 |- i32 > = '(x + 1i32);
    const combined = add_one(original);
    ~[x = value]<combined>
}

test { println("{}", add_two(40i32)); }
```

输出 `42`。`original` 包含 0 个洞，`add_one` 内部的 quote 包含 1 个洞，二者各自满足单洞规则，而最终生成的 runtime 程序仍然包含两次加法 `((value + 1i32) + 1i32)`。

### 编译时条件选择代码分支

当分支条件属于编译时参数时，生成器在编译时决定选用哪一份 quote，未被选中的分支根本不进入目标 runtime 代码：

```flurry
pure comptime fn chosen_code(first: bool) -> < |- u32 > {
    if first { '(11u32) } else { '(22u32) }
}

fn selected(comptime first: bool) -> u32 {
    ~<chosen_code(first)>
}

test { println("{} {}", selected(true), selected(false)); }
```

输出 `11 22`。如果 `first` 是普通的 runtime 输入，生成器不能在编译时提前读取它，而应当生成一份包含 runtime `if` 表达式的代码。

### 跨阶段保留错误行与 `unsafe` 能力边界

未处理的错误行与 `unsafe` 能力都直接体现在上下文代码类型中，并在接入点接受严格核验：

```flurry
enum ParseErr {
    Empty,
}

pure comptime fn check_non_empty() -> < len: usize |- !ParseErr usize > {
    '(if len == 0usize { error ParseErr.Empty } else { len })
}

fn require_len(len: usize) -> !ParseErr usize {
    const body = check_non_empty();
    ~[len = len]<body>
}

unsafe fn deref_generated(ptr: *u32) -> u32 {
    const load: unsafe < p: *u32 |- u32 > = '(unsafe { p.* });
    ~[p = ptr]<load>
}
```

在 `require_len` 中，`< len: usize |- !ParseErr usize >` 携带的错误行 `!ParseErr` 与外层函数返回类型一致；在 `deref_generated` 中，由于外层函数本身标记为 `unsafe`，接入 `unsafe < p: *u32 |- u32 >` 获得许可。

### quote 内部自建循环的局部 `break` 与 `continue` 合法

封闭控制边界只禁止**逃逸到 quote 外部**的控制转移；在 quote 内部自行声明的循环、闭包与函数各自保有合法的局部控制目标：

```flurry
pure comptime fn sum_until_zero_code() -> < limit: u32 |- u32 > {
    '(do {
        var total = 0u32;
        var current = limit;
        while current > 0u32 {
            if current == 2u32 {
                current -= 1u32;
                continue;
            }
            total += current;
            if total > 10u32 { break; }
            current -= 1u32;
        }
        total
    })
}

fn run_loop(limit: u32) -> u32 {
    const body = sum_until_zero_code();
    ~[limit = limit]<body>
}

test { println("{}", run_loop(5u32)); }
```

输出 `12`（累加 `5 + 4 + 3`，跳过 `2` 并在总和超过 `10` 时局部跳出）。这里的 `continue` 与 `break` 全部闭合在 quote 内部的 `while` 循环中，完全符合 DR-0019 封闭控制边界。

### 拒绝例：同一 quote 内部出现两个洞

以下为独立拒绝例：

```flurry
pure comptime fn invalid_sum(left: < |- i32 >, right: < |- i32 >)
    -> < |- i32 >
{
    '(~<left> + ~<right>)
}
```

同样，把两个 splice 分别放进运行时互斥分支，或两次接入同一份代码值，也全部违反单洞约束并被拒绝：

```flurry
pure comptime fn invalid_branches(
    left: < |- i32 >,
    right: < |- i32 >,
) -> < cond: bool |- i32 > {
    '(if cond { ~<left> } else { ~<right> })
}

pure comptime fn invalid_duplicate(item: < |- i32 >) -> < |- i32 > {
    '(~<item> + ~<item>)
}
```

以上三种写法各自在同一份 quote 的 runtime 主体内包含 2 个接入点，即使把代码值先放宽到 `Any` 再接入，也不会改变洞数计数。当两份独立代码接口确实需要共同参与构造时，必须通过具备明确输入输出契约的组合协议或模板来承担，不能寄望于事后优化消除其中一个洞。

### 拒绝例：未闭合控制转移逃逸出 quote

以下为独立拒绝例：

```flurry
fn escaping_return(flag: bool) -> i32 {
    const bad = '(if flag { return 1i32; } else { 0i32 });
    ~<bad>
}
```

依据 DR-0019，`return 1i32` 没有被 quote 内部的函数或闭包所闭合，试图直接劫持外层函数的返回控制流。普通表达式 quote 执行封闭控制边界，在构造 `bad` 时直接拒绝这类逃逸的 `return`、`break`、`continue` 或 `resume`。

### 拒绝例：试图把代码值作为 runtime 结果返回（非法第三阶段）

以下为独立拒绝例：

```flurry
fn runtime_quote(value: i32) -> < |- i32 > {
    '(value)
}
```

普通 runtime 函数不能将上下文代码类型 `< |- i32 >` 作为 runtime 返回值交付。代码值只存在于编译时阶段，必须在降码到 runtime 之前完成接入。

## 与 Rust / Zig / C / C++ 的关键差异

- **Zig 与 C++**：Zig 的 `comptime` 与 C++ 模板允许编译时输入参与选择与特化生成结构，遵循各自的单态化与编译时求值规则（[Zig comptime](https://ziglang.org/documentation/master/#comptime)）。
- **C 与 Rust**：C 预处理宏与 Rust 声明宏在编译早期按 token 流或语法片段展开代码（[Rust 声明宏](https://doc.rust-lang.org/reference/macros-by-example.html)）。
- **Flurry CMTT**：在此基础上显式规定了代码值的两阶段身份（编译时值描述运行时主体）、有序 runtime 上下文 `Ψ`、封闭控制边界与 `unsafe` 能力传播、rank-1 上下文多态以及每份 quote 的单洞上限，不能直接将上述语言的宏或模板文本视作 Flurry 的引用代码值。

## 运行时实现设计引导

运行时不存在“求值 quote 操作数”或解释代码对象的步骤：

- 代码完成接入后，目标程序只保留普通的已编译指令序列；被编译时分支排除的代码不进入最终产物，不产生任何运行时开销。
- 生成器上的 `pure comptime fn` 纯性标记只约束编译时构造阶段的无副作用性质，**绝不能**被优化器错误外推用于删除已选定 runtime 主体内部的可观察动作（如 I/O、原子操作或状态修改）。

## 编译器实现引导

检查并降码一份 quote 遵循六个有序步骤：

1. **阶段切分**：准确区分当前 quote 的 runtime 主体，以及嵌套在任意 `~<...>` 操作数内部的 comptime 子树。
2. **虚拟绑定构建与主体检查**：依据目标接口 `Ψ`（或词法捕获推导结果）在局部作用域中建立虚拟 runtime 绑定，检查主体内部的常规操作、封闭控制边界，并收集是否触发了 `unsafe` 能力标记。
3. **接入点计数**：在代码接口分类完成后，统计归属于当前 quote runtime 主体的显式 splice 与隐式 `quote fn` / arm 协议接入点；尚待解析的多态调用须保留计数义务直至实例确定。
4. **阶段与秩核验**：验证 `Ψ` 中只包含合法的 runtime 绑定，且上下文多态按 rank-1 规则实例化；绝不把未知上下文静默退化为空上下文。
5. **代码见证记录**：将声明来源、经检查的主体、绑定身份、固定依赖、安全标记、结果契约（含 `!E` 与 `#Eff`）及未决义务完整存入代码见证。
6. **降码前义务兑现**：接入前取得全部具体证据并兑现所有待决义务，确保降码到 runtime IR 后不残留任何无法实现的第三阶段操作。

单洞计数对每一份源码 quote 的语法树节点按**线性时间**完成，不需要先把嵌套生成的代码全部展开，因为被接入的代码值已经自带检查完成的见证。当单洞规则违例时，诊断信息应当直接定位到第二个接入点及其所属的外层 quote，而不应仅在下游报出晦涩的目标类型不匹配错误。

## 相关规范

- [CMTT：带上下文的代码生成](index.md)
- [上下文、绑定身份与替换](contexts-and-substitution.md)
- [`Any`、`any` 与代码接入的证据](any-and-code-evidence.md)
- [参数化代码、模板与规则接入](quote-functions-and-templates.md)
- [在编译时组装有限程序](program-construction.md)
- [跨阶段值传递](../comptime/quoting-and-splicing.md)
- [纯性与规范形式](../comptime/purity-and-normal-form.md)
- [安全分级与 `unsafe` 边界](../program-verification/safety.md)
