# 在编译时组装有限程序

**语言：** [English](../../../../docs/cmtt/program-construction.md) · 简体中文

## 引言

编译时代码生成器的典型工作流分为两个清晰步骤：先在编译时依据配置、语法规则或数据表计算出程序所需的有限结构，再把这一结构组装成实际执行的 runtime 代码。虽然 CMTT 对**每一份单独的 quote** 施加了单洞（single-hole）约束，但这一约束限定的是单次引用的接入形态，而**绝不限制**生成器能够构造多少层语句、多少条分支或多少个状态转移。

有限状态自动机是展示这一能力的代表性场景：生成器在编译时把有限个状态与转移边组织为分派代码，而运行时只需围绕这份有限分派体运行循环，即可针对任意长度的输入流反复经过这些状态。

## 语法

```text
contextual_expr_type -> unsafe? < runtime_binding* |- expr >
quote_expr -> '(expr) | '[ substitution* ] (expr)
splice_expr -> ~<expr> | ~[ substitution* ] <expr>
```

生成器完全复用普通的 `comptime fn`、编译时循环（`for` / `while`）、`var` 代码累加器、定长数组与上下文代码值，无需为每一条生成的控制分支额外注册一个顶层 open code 规则。

## 正式定义

### 单洞链可以构造任意多步程序

“单洞”只意味着每一份源码 `'(...)` 内部至多出现一个 `~<...>` 接入点。通过编译时循环或有限递归，生成器可以在每一轮迭代中把上一轮已经构造完成的完整代码接入当前这层的唯一一个洞中，同时在本层包裹新的语句、条件守卫或局部计算：

1. **初始种子（基例）**：以一份零洞的基础代码作为累加器起点（例如空动作 `'(())` 或默认失败支 `'(null)`）。
2. **逐层包裹（归纳步）**：每一轮取出当前累加器 `const previous = code;`，构造一份仅包含一个洞 `~<previous>` 的新 quote，并赋回可变编译时变量 `code`。
3. **单点接入（交付）**：循环结束后，将最终代码值在目标 runtime 函数中一次性接入并完成上下文替换。

在这一链式组装过程中，有两项关键的语义保障：

- **增量保留已检见证**：每一次迭代接入 `~<previous>` 时，编译器都完整保留先前代码已经通过的类型、上下文与封闭控制检查结果；代码值始终是有类型的程序见证，绝不是未经检查的原始 AST 文本或字符串拼接。
- **双接口并发组合必须走显式协议**：如果某项构造在语义上确实需要两份彼此独立的上下文接口同时参与（例如把两棵独立子树合并进同一个表达式节点），它必须由具备明确输入输出契约的组合操作或模板协议来承担。绝不允许在同一个 quote 中强行写下两个 splice，再寄望优化器在展开后删除其中一个。

下表总结了常见的程序组装模式与单洞合规性：

| 组装模式 | 构造方式 | 单层洞数 | 合规性与说明 |
|---|---|---|---|
| **顺序语句链** | 循环中用 `'(do { ~<previous>; step(); })` 累加 | 1 | 合法；每轮追加一个 runtime 动作，最终形成线性语句序列。 |
| **优先级决策链** | 逆序遍历规则，用 `'(if cond { act } else { ~<previous> })` 包裹 | 1 | 合法；保持原列表从前到后的匹配优先级，无冗余分支。 |
| **守卫过滤流水线** | 逐层包裹前置校验与早退错误返回，正常路径接入 `~<previous>` | 1 | 合法；可将错误行 `!E` 一致汇合至最终返回类型。 |
| **同层双分支拼接** | 在同一份 quote 中写 `'(if c { ~<left> } else { ~<right> })` | 2 | **拒绝**；互斥分支同属一份 quote 的 runtime 主体，违反单洞规则。 |
| **同层二元运算符拼接** | 在同一份 quote 中写 `'(~<left> + ~<right>)` | 2 | **拒绝**；须拆分为外层 runtime 绑定或交由显式组合协议处理。 |

#### 单洞链构造的循环不变式

用编译时循环逐步累加代码值时，生成器维护一条清晰的类型与接口不变式，使编译器无需先展开整棵代码树就能在线性时间内完成局部检查：

1. **基例不变式（迭代 `k = 0`）**：累加器 `code` 持有类型为 `< Ψ |- R >` 的零洞代码见证（例如 `'(())` 或 `'(null)`），不包含任何悬空端口或未决洞。
2. **归纳步不变式（迭代 `k -> k + 1`）**：当前轮次把上一轮见证冻结为不可变局部 `const previous = code;`，并构造一份单洞 quote。该新 quote 的唯一洞 `~<previous>` 消费与外层一致的上下文接口 `Ψ`，新包裹分支的结果类型与 `R` 汇合，因此新代码见证的类型依然精确保持为 `< Ψ |- R >`。
3. **单调预算与无别名污染**：每轮迭代的编译时数据（如 `edge.source`、`edge.byte`、`edge.target`）当场冻结并物化为目标常量，不保留对循环变量 `remaining` 或宿主数组切片的引用；同时每轮构造单调计入编译时构造预算。
4. **交付不变式（循环结束）**：最终交付给 runtime 函数的代码值是一个深度为 `E`、节点数 `O(E)`、上下文接口仍为 `< Ψ |- R >` 的有限程序见证，外层只需在接入处执行一次替换即可。

### 编译时生成图与运行时执行图

理解有限程序组装的关键，是严格区分**编译时生成图**与**运行时执行图**：

| 维度 | 编译时生成图（Generator） | 运行时执行图（Generated Program） |
|---|---|---|
| **节点与边的规模** | 状态数与转移边数在编译时必须有限且已知。 | 静态指令数固定，由有限状态与边决定。 |
| **是否存在环（回边）** | 生成过程必须终止，不能沿自动机回边做无限展开。 | 允许任意回边，由普通 runtime `while` / `for` 驱动。 |
| **与输入长度 `L` 的关系** | 完全独立于运行时输入长度。 | 执行步数随输入长度 `L` 增长，但代码体积保持常数（相对于 `L`）。 |
| **失败与预算语义** | 消耗编译时构造预算，超限立即报编译错误。 | 按生成的失败路径在运行时返回 `false`、`null` 或 `!Err`。 |

自动机在运行时存在自环或状态回边（例如 `a[bc]*d` 在状态 1 上反复匹配 `b` 或 `c`），完全不要求生成器顺着该回边把循环无限展开成无穷大的代码树。生成器只需交付一份**有限的单步分派体**（或有限状态转移表），再配合外层普通的 runtime 循环即可处理任意长度的输入。

最终代码体积只取决于编译时生成结构，不随运行时输入长度膨胀。具体分派布局既可以是条件链，也可以是决策树、跳转表或查表索引；算法复杂度与代码体积之间的权衡由生成器作者依据业务场景自主决定。

#### 常见有限分派布局与工程权衡

| 分派布局 | 单字节转移时间 | 目标代码／表体积 | 重叠边优先级保证 | 适用场景 |
|---|---|---|---|---|
| **线性条件链（`if / else if`）** | `O(E)` | `O(E)` 指令 | 逆序单洞包裹自然维持原列表优先级 | 边数较少（如小型词法／协议状态机），编译开销最低 |
| **按状态分组的条件分派** | `O(deg(s))` | `O(S + E)` 指令 | 在各状态内部维持出边顺序 | 状态较多但每个状态出度稀疏的自动机 |
| **稠密二维转移表** | `O(1)` | `O(S × \|Σ\|)` 只读数据 | 建表时按优先级填充，后项不覆盖先项 | 热点词法扫描器与固定字符集（如 ASCII）高速匹配 |
| **压缩等价类查表** | `O(1)`（两次查表） | `O(\|Σ\| + S × C)` 只读数据 | 编译时先计算字节等价类 `C`，再建表 | 字符集较大（如 UTF-8 字节类）且需控制缓存占用的场景 |

### 捕获是额外的结果接口

当模式识别或自动机需要的不只是布尔判定（接受／拒绝），还要向外返回**捕获（captures）**时，生成器必须把捕获视为额外的显式结果接口进行设计：

- **显式定义槽位与失败路径**：生成器必须确定捕获槽的布局、匹配成功时的结果交付方式，以及匹配失败时的回退或空结果路径。
- **捕获视图的可达性绑定真实输入**：如果捕获以指向输入缓冲区的切片或视图形式返回，其内存可达性与生命周期必须关联到**真实的 runtime 输入对象**（参见[可达性](../resource-management/reachability.md)与[内存视图](../resource-management/memory-views.md)）。编译时知道捕获槽的数量或名字，绝不意味着捕获数据在匹配发生前就已经存在。
- **失败不泄露未初始化槽位**：quoted pattern 或 quoted arm 可以在匹配成功路径上把捕获结果安全地接入使用者的局部绑定；在失败路径上绝不能暴露未初始化的捕获槽或悬空视图。
- **策略归属库契约而非语言核心**：具体的正则方言（如贪婪与懒惰量词）、重复捕获组的覆盖策略（首次匹配还是末次匹配）以及具体的返回结构体类型，均属于对应正则／解析库自身的 API 契约，不由 CMTT 语言规范统一硬编码规定。

## 常见示例

### 重复生成三条输出语句

借助循环与单洞链，生成器按编译时给定的次数 `count` 累加顺序语句块：

```flurry
pure comptime fn repeated_message(count: usize) -> < |- void > {
    var code: < |- void > = '(());
    for index in 0usize..count {
        const previous = code;
        code = '(do {
            ~<previous>;
            println("tick");
        });
    }
    code
}

fn three_messages() { ~<repeated_message(3usize)>; }

test { three_messages(); }
```

输出三行 `tick`。循环完全在编译时执行并构造三层代码；最终交付给 runtime 的 `three_messages` 中不再包含用于控制生成次数的 `count` 或循环变量 `index`。每一次迭代的 `'(do { ... })` 都只接入 `previous` 一次，严格遵守单洞规则。

### 从转移描述构造状态分派代码

下面用 `u32` 表示自动机状态，用单字节 `u8` 表示输入符号。`build_step` 接收编译时已知的有限转移数组 `edges`，返回一份开放表达式代码——它的 runtime 上下文接口只有 `state: u32` 与 `byte: u8`，结果类型为原生可选类型 `?u32`（存在合法后继状态时返回目标状态编号，否则返回 `null`）：

```flurry
struct Transition {
    source: u32,
    byte: u8,
    target: u32,
}

pure comptime fn build_step(edges: Array<Transition, n>)
    -> < state: u32, byte: u8 |- ?u32 >
where n: usize
{
    var code: < state: u32, byte: u8 |- ?u32 > = '(null);
    var remaining = n;
    while remaining > 0usize {
        remaining -= 1usize;
        const edge = edges[remaining];
        const previous = code;
        code = '(if state == edge.source and byte == edge.byte {
            edge.target
        } else {
            ~<previous>
        });
    }
    code
}

fn step(state: u32, byte: u8) -> ?u32 {
    const edges: Array<Transition, 4> = [
        Transition { source: 0u32, byte: 97u8, target: 1u32 },
        Transition { source: 1u32, byte: 98u8, target: 1u32 },
        Transition { source: 1u32, byte: 99u8, target: 1u32 },
        Transition { source: 1u32, byte: 100u8, target: 2u32 },
    ];
    const dispatch = build_step(edges);
    ~[state = state, byte = byte]<dispatch>
}
```

设计要点解析：

1. **逆序包裹维持正向优先级**：生成器从数组末尾向前遍历并逐层包裹 `if ... else { ~<previous> }`，因此原数组 `edges` 中位置更靠前的转移在最终代码里最先被测试。
2. **每层单洞且常量物化**：每层 `if` 的 `then` 分支直接物化该层编译时常量 `edge.target`，`else` 分支仅包含唯一一个洞 `~<previous>`。
3. **外层一次显式映射**：整个分派链共享同一对开放端口 `state` 与 `byte`，因此在 `step` 中只需在最外层写一次 `~[state = state, byte = byte]<dispatch>`，无需为每条转移重复替换。

针对这四条转移边，生成出的 runtime 程序在语义上完全等价于：

```flurry
fn step_expanded(state: u32, byte: u8) -> ?u32 {
    if state == 0u32 and byte == 97u8 { 1u32 }
    else if state == 1u32 and byte == 98u8 { 1u32 }
    else if state == 1u32 and byte == 99u8 { 1u32 }
    else if state == 1u32 and byte == 100u8 { 2u32 }
    else { null }
}
```

### 带回边的有限自动机匹配程序

接续上面的 `step`：状态 0 读入 `'a'`（`97u8`）转入状态 1；状态 1 读入 `'b'`（`98u8`）或 `'c'`（`99u8`）时沿着回边停留在状态 1；状态 1 读入 `'d'`（`100u8`）转入唯一接受状态 2。该程序识别 ASCII 子集上的正则语言 `a[bc]*d`，并要求完整消费整个输入数组：

```flurry
fn matches_input(input: Array<u8, n>) -> bool
where n: usize
{
    var position = 0usize;
    var state = 0u32;
    while position < n {
        let next? = step(state, input[position]) else { return false; }
        state = next;
        position += 1usize;
    }
    state == 2u32
}

test {
    println("{}", matches_input([97u8, 100u8]));
    println("{}", matches_input([97u8, 98u8, 99u8, 100u8]));
    println("{}", matches_input([97u8, 98u8, 99u8]));
    println("{}", matches_input([97u8, 100u8, 100u8]));
}
```

测试依次输出 `true`、`true`、`false`、`false`，分别对应输入 `ad`、`abcd`、`abc`、`add`。运行时可以在状态 1 的回边上循环任意多次，而编译时生成器始终只处理四条有限转移边。

本例完整展示了从编译时转移表到 runtime 代码的组装方法，并未规定一套通用正则解析 API。完整的正则库可以先在编译时把模式串解析并确定化为同类有限自动机结构，再按需选择查表、决策树或条件链等分派布局以及相应的捕获结果接口。

### 带显式捕获槽位的成功／失败交付边界

若需要记录特定区段（例如 `a[bc]*d` 中间 `[bc]*` 子串的起止下标），可将捕获槽作为明确的 runtime 结构体返回，仅在完整到达接受状态时交付有效区间，失败时返回 `null`，绝不泄露半初始化的捕获状态：

```flurry
struct CaptureSpan {
    start: usize,
    end: usize,
}

fn match_middle_span(input: Array<u8, n>) -> ?CaptureSpan
where n: usize
{
    var position = 0usize;
    var state = 0u32;
    var span_start = 0usize;
    var span_end = 0usize;
    while position < n {
        let next? = step(state, input[position]) else { return null; }
        if state == 0u32 and next == 1u32 {
            span_start = position + 1usize;
            span_end = span_start;
        } else if state == 1u32 and next == 1u32 {
            span_end = position + 1usize;
        }
        state = next;
        position += 1usize;
    }
    if state == 2u32 {
        CaptureSpan { start: span_start, end: span_end }
    } else {
        null
    }
}
```

这里 `CaptureSpan` 仅在 `state == 2u32` 时构造并返回；中途转移失败或最终未停在接受状态时直接返回 `null`。

### 守卫校验链与错误行 `!E` 的编译时组装

单洞链不仅适用于返回 `?T` 的状态分派，同样适用于在编译时根据规则表生成带错误行 `!E` 的多级守卫校验链，再在 runtime 接入点通过 `expr! { ... }` 统一处理错误（参见[错误类型](../type/qualified-types/error-type.md)）：

```flurry
enum BoundErr {
    BelowMin,
    AboveMax,
}

struct GuardRule {
    limit: u32,
    is_lower: bool,
}

pure comptime fn build_validator(rules: Array<GuardRule, n>)
    -> < val: u32 |- !BoundErr u32 >
where n: usize
{
    var code: < val: u32 |- !BoundErr u32 > = '(val);
    var remaining = n;
    while remaining > 0usize {
        remaining -= 1usize;
        const rule = rules[remaining];
        const previous = code;
        code = if rule.is_lower {
            '(if val < rule.limit { error BoundErr.BelowMin } else { ~<previous> })
        } else {
            '(if val > rule.limit { error BoundErr.AboveMax } else { ~<previous> })
        };
    }
    code
}

fn validate_port(port: u32) -> !BoundErr u32 {
    const rules: Array<GuardRule, 2> = [
        GuardRule { limit: 1024u32, is_lower: true },
        GuardRule { limit: 65535u32, is_lower: false },
    ];
    const checker = build_validator(rules);
    ~[val = port]<checker>
}

fn port_or_default(port: u32) -> u32 {
    validate_port(port)! {
        BoundErr.BelowMin => 8080u32,
        BoundErr.AboveMax => 65535u32,
    }
}

test {
    println("{} {} {}", port_or_default(80u32), port_or_default(4430u32), port_or_default(70000u32));
}
```

输出 `8080 4430 65535`。注意在 `build_validator` 的循环体中，`if rule.is_lower` 本身是**编译时分支**：两个编译时分支各自构造了一份仅包含 1 个洞 `~<previous>` 的独立 quote，因此在最终代码里不会生成多余的 `is_lower` 运行时判断，同时完整保持了 `!BoundErr` 错误行契约。

### 拒绝例：在单份 quote 内拼接两棵独立决策子树

以下为独立拒绝例：

```flurry
pure comptime fn invalid_split(
    pivot: u8,
    low: < byte: u8 |- ?u32 >,
    high: < byte: u8 |- ?u32 >,
) -> < byte: u8 |- ?u32 > {
    '(if byte < pivot { ~<low> } else { ~<high> })
}
```

尽管运行时每次执行只会进入 `if` 的其中一个分支，但 `~<low>` 与 `~<high>` 同属于这一份 quote 的 runtime 主体，合计占用了 2 个洞，违反单洞约束而被直接拒绝。构造多路决策结构时，应当通过单洞链逐层累加，或使用具备显式多分支契约的模板／arm 接入协议。

### 拒绝例：试图用运行时长度驱动编译时循环构造

以下为独立拒绝例：

```flurry
fn dynamic_unroll(runtime_count: usize) {
    ~<repeated_message(runtime_count)>;
}
```

`repeated_message` 要求编译时已知的有限迭代次数 `count`。`runtime_count` 在运行时才确定，不能作为编译时构造循环的边界；处理动态长度重复必须由生成后的 runtime 循环承担。

### 拒绝例：沿运行时回边无限递归展开生成图

以下为独立拒绝例：

```flurry
pure comptime fn infinite_unroll(state: u32) -> < byte: u8 |- bool > {
    -- 试图在编译时沿状态 1 的自环无限递归展开，没有有限终止界
    const next = infinite_unroll(state);
    '(if byte == 98u8 { ~<next> } else { false })
}
```

尽管运行时自动机可以在状态 1 上反复匹配任意多个 `'b'`，但编译时生成过程本身必须有限终止。上述生成器没有递减的编译时终止度量，会触发编译时构造预算溢出并立即报错拒绝。正确做法是将有限转移关系组装成单步分派函数，把循环迭代交给运行时控制流。

## 与 Rust / Zig / C / C++ 的关键差异

- **C / C++ / Rust / Zig**：这些语言都可以通过独立代码生成工具、预处理／过程宏、模板元编程或 `comptime` 来生成有限状态机代码。
- **Flurry CMTT**：在语言核心内直接把开放程序表示为携带上下文类型 `< Ψ |- T >` 的一等编译时值，通过单洞链逐层保留已检查的绑定身份与同时替换关系，而不依赖未类型化的字符串拼接或外部预处理器。以 C 为目标语言的 `re2c` 也展示了自动机代码生成与捕获处理的实用工程模式；不过其具体正则方言或捕获算法不构成 Flurry 必须照搬的语言契约（[re2c 文档](https://re2c.org/manual/manual_c.html)）。

## 运行时实现设计引导

- **时间与空间复杂度**：上述条件链分派结果对每个输入字节至多检查 `E` 条边，因此处理长度为 `L` 的输入耗时 `O(L × E)`，状态编号与输入游标仅占 `O(1)` 额外空间（上例中 `E = 4`）。生成器完全可以改用状态索引表、跳转分派或压缩转移表把单步查找降至 `O(1)`，但在存在重叠转移边时，必须保持与原规格一致的选择优先级契约。
- **失败与接受语义**：转移缺失时立即返回 `false`（或 `null`）；匹配成功要求消费完整个输入并停留在接受状态。
- **捕获算法的独立复杂度**：带捕获、回溯或子匹配消歧的版本必须另行维护其捕获槽位与失败回滚状态，绝不能把纯布尔识别器的 `O(1)` 额外空间结论随意推广到任意捕获算法。

## 编译器实现引导

编译此类有限程序生成器时，编译器按以下六步落实语义与性能保障：

1. **有限集合求值**：执行编译时有限转移集合的构造循环，每一步都保留代码值的真实上下文接口与声明来源。
2. **逐层单洞与结果汇合检查**：对每次循环迭代包裹出的 quote 独立执行单洞检查与分支结果类型汇合；`previous` 必须严格绑定到当前轮次取得的代码值身份。
3. **跨阶段常量物化**：将编译时 `edge` 的各字段（`source`、`byte`、`target`）通过合法的值物化路径转为目标常量，严禁把编译时宿主对象的内存地址或临时句柄带入目标代码。
4. **一致上下文替换**：保持整条链共享的 `state`、`byte` 开放接口，在最终接入点将显式替换表一致作用于整个展开结构。
5. **生成后控制流与资源核验**：对展开后的外层 runtime 循环检查状态更新、数组下标边界、早退出口、错误行与资源／效应规则。
6. **精确增量缓存依赖**：交付有限目标代码时，缓存键必须包含转移集合的全部内容、元素顺序、生成器规则标识与最终上下文接口。

### 构造复杂度与预算控制

对于 `E` 条转移边，生成的条件链目标代码体积为 `O(E)`。编译器内部表示引用代码主体时应当采用**不可变共享节点（persistent / DAG 共享）**：每次单洞包裹只需 O(1) 记录对 `previous` 的结构引用，从而使整条链的构造成本保持在 `O(E)`；如果在每轮迭代中都对先前代码主体执行深拷贝，构造成本会退化到 `O(E²)`。同时，编译时构造预算不能只统计生成器循环迭代次数，必须把最终展开后的节点规模与后续类型／资源验证成本一并计入，防止看似简短的循环构造出指数级爆炸的目标代码。

## 相关规范

- [CMTT：带上下文的代码生成](index.md)
- [引用代码与控制生成阶段](quotation-and-stages.md)
- [上下文、绑定身份与替换](contexts-and-substitution.md)
- [参数化代码、模板与规则接入](quote-functions-and-templates.md)
- [跨阶段值传递](../comptime/quoting-and-splicing.md)
- [可达性](../resource-management/reachability.md)
- [内存视图](../resource-management/memory-views.md)
