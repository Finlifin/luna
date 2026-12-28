# Comptime 块与 inline 控制流

**语言：** [English](../../../../docs/comptime/inlining-comptime-code.md) · 简体中文

## Intro

许多高性能程序具有典型的“两层结构”：决定采用哪一条执行路径、按什么结构展开循环的条件在编译时就已经确定，而分支与循环体内部处理的数据要到运行时才存在。如果使用普通控制流，编译器可能被迫在运行时反复判断常量分支，或者无法让不同分支／迭代各自拥有不同的静态类型；反之，如果把整段代码都放进编译期求值，又无法操作运行时的输入数据。

Flurry 用两组互补机制解决这一矛盾：

- **`inline` 控制流（`inline if`、`inline when`、`inline if ... is ...`、`inline for`）**：把“编译时选择或展开结构”与“运行时处理数据”清晰地拆开——条件判断、模式匹配或结构迭代在编译期确定，选中分支或每次展开迭代中留下的运行时操作进入生成的目标代码。
- **`comptime` 块（`comptime { ... }`）**：在任意函数或表达式位置划出一块编译时计算作用域，直接执行块内的编译时计算，不读取也不依赖尚不存在的运行时数据。

## 语法

以下产生式仅列出本章涉及的控制流与块形式；`expr`、`pattern`、`label`、`block`、`case_arm` 复用[全局语法](../../../../docs/grammar/syntax)：

```text
comptime_block -> comptime { (definition | statement)* }
inline_if -> inline if expr block (else block)?
inline_when -> inline when { condition_arm* else_arm? }
inline_if_is -> inline if expr is pattern do block (else block)?
inline_if_match -> inline if expr is do { case_arm* }
inline_for -> inline for label? pattern in expr block
condition_arm -> expr => (block | statement)
else_arm -> else => (block | statement)
```

一般列表项使用逗号分隔，语句使用分号结束；以 `}` 结束的语句（如块绑定与控制流语句）省略其后分号。普通运行时控制流规则见[基本控制流](../control-flow/basic.md)。

| 构造 | 编译时负责的工作 | 留给运行时的工作 |
| --- | --- | --- |
| `comptime { ... }` | 在 `loose` 强度下执行整块编译时计算 | 仅在结果流入 runtime 数据流时按 `Splice` 规则交付 |
| `inline if` / `inline when` | 求值编译时布尔条件，选出唯一目标分支 | 仅执行选中分支内的 runtime 操作 |
| `inline if expr is pat do ...` / `inline if expr is do { ... }` | 求值编译时主语、匹配模式与守卫，按常量交付成功绑定 | 仅执行选中分支体内的 runtime 操作 |
| `inline for pat in expr { ... }` | 按编译期范围或元组结构逐项展开迭代并绑定编译期结构信息 | 按展开顺序执行每轮留下的 runtime 循环体 |

## 正式定义

### `comptime` 块

`comptime { ... }` 为在表达式或语句位置执行局部编译时计算提供显式边界。其核心语义如下：

1. **阶段与检查强度**：`comptime { ... }` 内的计算属于 `comptime` 阶段，采用 `loose` 检查强度。
2. **嵌套隔离**：`comptime` 块可以合法出现在普通 runtime 函数体内，但绝不改变外层 runtime 函数的 `ordinary` 检查强度；反之，若在 `comptime` 块内部再定义一个 runtime 函数，该内部 runtime 函数依然采用 `ordinary` 检查强度。
3. **跨阶段结果边界**：`comptime` 块的求值结果可以直接参与后续编译时计算（如类型注解、常量初始化、`inline` 条件）；当它流入 runtime 数据流时，按[跨阶段值传递](./quoting-and-splicing.md)的 `Splice` 规则处理。块内的 `comptime` 关键字绝不授予读取外层 runtime 参数实际值的权限。
4. **控制流边界**：块内的 `return`、`break` 或 `continue` 仅作用于块内自身允许的控制流目标，绝不能从编译期 `comptime` 块内部直接跳转出外层 runtime 函数或 runtime 循环。

### `inline` 分支

`inline if`、`inline when` 以及 `inline` 模式分支把“编译期决定走哪条路径”与“运行期执行所选路径中的操作”解耦开来。相比普通 `if` / `when` / `match`，它的核心区别在于：**分支条件必须在编译期确定，因此未选中分支不仅不会在运行时执行，甚至不会生成任何运行时目标代码；同时，不同分支在满足外层上下文要求时，可依据各自路径事实接受更精确的静态检查**。

1. **编译时选择、运行时执行**：`inline if`、`inline when` 以及 `inline` 模式分支在编译时确定被选中的唯一分支；选中分支中仍属于 runtime 的操作进入生成的目标代码，未选中分支不生成运行时代码。
2. **`ordinary` 定义端全分支检查**：在 `ordinary` 上下文中，normalization 阶段**必须检查所有分支**中的操作合法性，而不是等到某次具体实例化恰好选中某个分支时才开始检查。
3. **条件命题提取（Occurrence Typing）**：`inline` 条件可以是任意类型为 `bool` 的编译时表达式。
   - 当编译器能从条件中提取出良定义 PTC 命题时，将肯定命题注入 `then` 分支、否定命题注入 `else` 分支参与检查；
   - 当条件无法提取出良定义命题时，按“未知 `bool`”保守检查各分支，不凭空制造额外路径事实。
   - **重要边界**：条件未知绝不等同于条件为 `false`，也绝不意味着编译器可以提前求值两侧分支的副作用。

#### 普通控制流与 `inline` 控制流对照

| 维度 | 普通 `if` / `when` / `match` / `for` | `inline if` / `inline when` / `inline match` / `inline for` |
| --- | --- | --- |
| 条件／迭代结构的求值阶段 | runtime（可由优化器在保持语义前提下折叠常量） | **强制 comptime**（输入绑定后仍无法求值即编译报错） |
| 未选分支是否进入目标代码 | 是（除非后端死代码消除） | **否**（未选分支不发射运行时代码） |
| 定义端是否检查所有分支（`ordinary`） | 是 | **是**（含类型、阶段与纯度检查；未选分支绝不跳过定义端检查） |
| 循环每轮迭代是否允许不同静态类型 | 否（循环变量具有单一静态类型） | **是**（如 `'tuple_enumerate` / `'tuple_indexed` 按各字段静态类型分别展开） |
| 展开语义承诺 | 无强制展开承诺（即使边界为常量） | **强制按结构展开**（闭合 `comptime fn` 中可由 VM 直接执行） |
4. **闭合类型 `comptime fn` 中的编译期受检控制流**：在闭合类型的 `comptime fn` 函数体内，普通形参与可变局部变量（`var`）均由本次 `comptime invocation` 动态供应。因此，其中的 `inline if`、`inline when` 与 `inline` 模式分支可以保留为 `ComptimeVm` 内的受检控制流——分支选择发生在每次调用执行期间，无需在定义检查时就提前知道实参，也不把普通形参改成某种特殊 ABI 参数：

```flurry
comptime fn choose(flag: bool) -> bool {
    inline if flag { true } else { false }
}

comptime fn check_choices() -> bool {
    var flag = true;
    let first = choose(flag);
    flag = false;
    first and not choose(flag)
}
```

上例两次调用 `choose` 各自读取当时的 `flag` 值；条件仅按真实控制流求值，未选分支不执行。所有分支在定义端依然完整接受类型与阶段检查，绝不允许在未选分支中调用仅供 runtime 使用的函数。另一方面，涉及 quoted runtime 代码或需要为 runtime 函数生成特化残余的开放实例，仍走相应的 `inline` 特化展开路径。

### `inline` 循环

1. **结构编译期确定，元素值可留运行时**：`inline for` 在编译期决定迭代次数与每次迭代的结构形态。例如遍历异构元组（`values'tuple_enumerate` 或 `values'tuple_indexed`）时，每个元素的静态位置与类型在编译期用于选择不同的方法实例或代码分支，而元素自身的值完全可以来自运行时。
2. **不免除循环体操作契约**：展开循环并不自动赋予元素未知能力。知道某轮迭代元素的类型，不等于证明它实现了某个 trait；循环体中的每个操作仍须满足对应约束与契约。
3. **与普通 `for` 的语义界限**：普通 `for` 循环即便起止边界恰好都是编译期常量（如 `for i in 0..3`），也绝不等同于 `inline for`——普通 `for` 没有强制编译期展开的语义承诺，也不能在每次迭代中产生不同的静态类型。
4. **闭合类型 `comptime fn` 中的有界 `Integer` 范围循环**：在闭合类型的 `comptime fn` 中，有界 `Integer` 范围的起止端可以由普通形参在调用时供应，整个循环直接由 `ComptimeVm` 执行，无需在定义端复制循环体：

```flurry
comptime fn sum_before(end: Integer) -> Integer {
    var sum: Integer = 0;
    inline for index in 0..end {
        sum = sum + index;
    }
    sum
}
```

该执行遵循严格的求值与边界语义：
- 起止边界按源码从左到右的顺序各求值一次；
- 每轮迭代绑定不可变的索引变量，随后依次执行模式观察、guard 判断与循环体；
- guard 失败或执行 `continue` 跳入下一轮，带标签的 `break` / `continue` 仍准确指向对应外层循环；
- `..=` 包含末端值；空范围完全不执行模式观察、guard 或循环体，但循环体在定义端依然完整参与类型与阶段检查；
- 边界与游标全部采用精确 `Integer` 算术，总执行步数受 `ComptimeVm` 预算约束；这一闭合执行优化不改变生成 runtime 残余时 `inline for` 的强制展开语义。

### 失败边界与精细语义契约

必须在编译时确定的分支条件或循环展开结构，当全部所需编译期输入都已绑定却依然无法合法求值时，直接构成编译错误；需要依赖运行时值的条件请使用对应的普通 runtime 控制流。未选分支不会进入具体实例的 runtime 代码，但绝不免除它在 `ordinary` normalization 阶段承担的类型、阶段与纯度检查。

以下各小节详细规定 `inline` 控制流在分支求值、纯度验证、复合表达式位置、模式匹配、元组遍历、完成性（`Never`）分析与参数包展开中的完整行为契约。

#### `inline if` / `inline when` 求值次序与纯开放函数行为证据（P4）

- **短路求值与默认结果**：普通 runtime 函数的 `comptime bool` 参数可在实例化入口驱动 `inline if` 与 `inline when` 分支选择，分支内部的 runtime 参数与计算保留到运行时。`inline when` 严格按源码自上而下依次求值条件，命中首个为 `true` 的条件臂后立即停止，**绝不再求值后续条件**；末尾的 `else` 臂作为兜底 fallback；若所有条件均为 `false` 且没有 `else` 臂，则整体结果为 `Void`。嵌套在未选分支中的内层 `inline` 控制流仍接受定义端操作检查，但其条件不会被调用。
- **纯开放定义的 P4 行为 IR 证据**：对签名输入与结果类型已经确立的 `pure` 开放定义，编译器额外构造一份覆盖普通分支的**行为 IR** 交给 P4 纯度分析器验证（该证据仅用于静态纯度校验，不进入最终可执行产物）：
  1. **开放递归与互递归**：已知签名的 `pure` 开放函数之间的调用在行为证据中保留指向开放定义本身的调用边与原阶段标记，不递归要求展开实例化，使 P4 分析器得以校验自递归与互递归（带类型子句的调用同样保留对应绑定）。实际运行代码仍走正常实例化；纯递归不因此自动获得 P3 有限完成（终止性）保证。
  2. **抽象输入替代已验证的 comptime 选择器**：已完成阶段检查的普通布尔选择器在行为证据中以保留类型的抽象输入表示，避免误把 comptime 调用计作 runtime 行为；而向分支提供类型事实的条件保留原有检查路径。
  3. **`inline match` 的主语、guard 与模式变换**：`inline match` 的主语同样作为保留类型的抽象输入进入行为证据（支持 comptime 调用产生的主语与绑定）；定义端主语与模式程序按 comptime 阶段检查，各分支主体仍按 runtime 阶段检查。模式中的 guard 与 `and ... is ...` 变换先保留原程序完成阶段检查、分支类型事实提取与覆盖性检查，再在纯度证据中递归替换为保留类型的抽象输入（覆盖嵌套模式与 `or` 模式的绑定重映射），绝不提前调用这些计算，也不凭某次实际求值结果跳过任一分支主体的纯度检查。
  4. **未选分支与空 `inline for` 主体**：未选分支以及空范围／恒假 guard 的 `inline for` 主体同样完整参与纯度验证；循环索引在行为证据中保留为抽象输入（不能用某次具体迭代值替代）；循环边界已在 staged `ordinary` 检查中确认，构造 runtime 行为证据时不再重建或调用边界中的 comptime 计算。
  5. **未闭合边界**：含暂缓（`defer`）类型签名的 `pure` 开放定义仍保留明确诊断；其他尚无法建立完整行为证据的组合，绝不能仅凭某次选中实例通过就放行。

#### 纯开放定义 P4 行为 IR 构造速查表

对声明为 `pure` 的开放定义，编译器在定义端额外构造一份用于 P4 纯度校验的行为 IR（不进入最终可执行文件），按以下映射规则防止“未选分支隐藏副作用”或“comptime 计算误判为 runtime 副作用”：

| 源码构造 | 行为 IR 中的抽象表示 | 关键防错不变量 |
| --- | --- | --- |
| 已知签名的 `pure` 开放函数调用 | 指向开放定义本身的调用边 + 原阶段标记与类型子句绑定 | 支持 P4 验证自递归与互递归，但绝不授予 P3 有限完成保证 |
| 已完成阶段检查的普通 `inline` 布尔条件 | 保留 `bool` 类型的抽象输入 | 避免把编译期条件计算当作 runtime 行为；提供类型事实的条件仍走原路径 |
| `inline match` 主语与模式 | 主语转为保留类型的抽象输入；模式按 comptime 检查，分支主体按 runtime 检查 | 覆盖 comptime 调用产生的主语与模式绑定，不跳过任一分支主体纯度检查 |
| 模式 guard 与 `and ... is ...` 变换 | 先原样完成阶段、类型事实与覆盖性检查，再递归替换为保留类型的抽象输入（含嵌套与 `or` 模式重映射） | 绝不提前调用计算，绝不凭某次 guard 返回 `false` 跳过分支纯度校验 |
| 空 `inline for` 或恒假 guard 循环体 | 循环索引保持抽象输入，循环体完整进入纯度检查；边界不再在行为 IR 中重建或重调 | 恒假 guard 或空范围绝不能掩盖循环体内的不纯运行时副作用 |
| 含 `defer` 延迟类型签名的 `pure` 开放定义 | 保留明确诊断，无法建立完整证据的组合直接拒绝 | 绝不因为某次具体实例碰巧通过就放行开放定义的纯度承诺 |

#### 复合表达式位置中的 `inline` 选择

`inline` 控制流不仅可以作为独立语句出现，还可以嵌入多种复合表达式位置参与类型检查与实例化：

| 复合表达式位置 | 典型写法 | 定义端与实例化语义边界 |
| --- | --- | --- |
| 解引用或 `tag_name` 接收者 | `do { inline if flag { left(p) } else { right(q) } }.*` | 定义端按合并后的操作数类型检查解引用／标签查询；实例仅保留所选指针或枚举值，不调用未选分支，不以类型检查替代真实内存访问 |
| 复合赋值右侧 | `x += do { inline if flag { a() } else { b() } };` | 沿用普通目标准备、运算协议与范围校验；无算术协议时向分支传播目标期望类型，已绑定协议时保留协议对右操作数类型的决定权 |
| 指针及其字段写入右侧 | `p.* = do { inline if flag { yes() } else { no() } };` | 定义端仅形成目标写入地址以取得存储类型，**不为写入额外读取旧值**；实例按顺序各求值一次目标地址与所选右值，保留全部资源、内存与纯度检查 |
| 解构绑定初始化式 | `let (a, b) = do { inline if flag { left() } else { right() } };` | 定义端先检查所有分支并确立结果类型，再校验解构模式；实例只求值所选初始化式一次，保留可反驳性、`let` 不可重绑定与 `let-else` 发散检查 |
| 普通 `match` 主语 | `do { inline if flag { e1() } else { e2() } } match { ... }` | 定义端复用主语类型检查全部模式、覆盖性与分支；实例只求值所选主语一次；若外层是 `inline match`，抽象主语保留已验证 comptime 阶段而分支主体仍属 runtime，绝不能借嵌套选择把 runtime 参数提升为 comptime |
| 其他已接通复合位置 | 局部变量及字段赋值右侧、`'bitvec` 视图与显式转换输入、索引／切片／字段投影接收者、调用实参、元组元素、一元 `not`/负号、BitVec 拼接、算术／比较／`and`/`or` 操作数 | 定义端递归检查这些位置，实例化时再选择 `inline` 分支；普通布尔 `and`/`or` 短路仍保留在 runtime 执行（其他尚未完全接通的复合位置属于实现阶段限制，不缩小语言规范契约） |

#### `inline` 模式分支、类型元组模式与范式头模式

1. **求值与匹配契约**：`inline` 模式分支的主语只求值一次，随后严格按源码顺序逐条尝试候选臂（arm）：
   - 嵌套 guard 与 `and ... is ...` 模式变换按匹配顺序通过 required invocation 执行；
   - 若某候选臂的 guard 失败，立即回退该臂已产生的绑定并继续尝试下一候选臂；一旦某臂匹配成功，**绝不再调用后续候选臂的 guard 或模式变换**；
   - 成功导出的不可变模式绑定作为编译期常量交付给选中的 runtime 分支体；所有臂在定义端依然完整接受类型与覆盖性检查；
   - 若模式绑定结果无法冻结为受支持的不可变值，必须给出明确诊断，严禁静默跳过该候选臂。
2. **`inline` 类型元组模式**：读取已绑定 `Tuple` 协议的元素视图，支持任意层嵌套与元素数量核对（内部结构元组遵循完全相同规则）。模式导出的 `Type` 与类型列表直接作为编译期常量交付给选中分支体，不产生任何 runtime 存储：

```flurry
typealias Pair = Tuple<bool, Tuple<bool, bool>>;

fn has_expected_elements() -> bool {
    inline if Pair is do {
        (A, (B, C)) if A == bool and B == bool and C == bool => true,
        _ => false,
    }
}
```

上例中的类型相等比较全部在编译期 guard 中完成，最终生成的 runtime 函数体只剩下一个布尔常量 `true`。确定的非元组类型可以合法落入通配 fallback；但面对缺少元组视图的未知 normal-form 头时，编译器必须保留明确诊断，**绝不得展开其函数体，也不得把 `Unknown` 当作“匹配失败”而滑入后续候选臂**。

3. **范式头模式的身份判定边界**：normal-form 头模式只比对保留的头部声明身份：
   - 当主语是确定的原始类型（primitive）、指针、函数类型、结构元组、普通名义类型或另一个已知的不同 normal-form 头时，可确定判定为不匹配，合法跳过该臂及其 guard；
   - 当主语是尚未确定的泛型 `Type` 参数、类型洞或未解析的关联类型查询时，**不能将其当作否定匹配证据**；
   - 同一个 normal-form 头但实参数量损坏（arity mismatch）属于结构错误，**绝不能当作普通不匹配来尝试下一候选臂**。
4. **精确 `Integer` / `Float` 模式绑定**：从 `inline` 模式绑定取得的精确 `Integer` / `Float` 字面量继续保持为编译期常量，可直接参与分支体内嵌套的 `inline` 条件计算；即便绑定未被使用，也不要求为其分配 runtime 存储。这不改变精确数值的阶段边界：直接把 `Integer` 或 `Float` 作为普通 runtime 函数的结果仍被拒绝，聚合值与指针的重建及资源检查照常保留。

#### 范式头模式匹配的三值判定表

在 `inline if T is do { Head<...> => ..., _ => ... }` 中，将主语类型与范式头模式 `Head<...>` 比对时，必须严格区分“匹配成功”“确定不匹配”与“未决／损坏诊断”三种状态：

| 主语类型形态 | 与范式头模式 `Head<...>` 的比对结果 | 编译器动作 |
| --- | --- | --- |
| 同一声明身份 `Head` 且实参数量合法 | 进入实参子模式与 guard 匹配 | 绑定导出的 `Type` 与值常量，继续检查 guard |
| 确定的原始类型（`bool`/`i32`）、指针、`fn`、结构元组、普通名义 `struct`/`enum` | **确定不匹配** | 合法跳过该臂及其 guard，尝试下一候选臂 |
| 另一个已知的不同范式头 `OtherHead<...>` | **确定不匹配** | 合法跳过该臂及其 guard，尝试下一候选臂 |
| 尚未确定的泛型 `Type` 参数、类型洞、关联类型查询 | **不可作为否定证据** | 等待具体化或保留诊断，绝不视作不匹配而滑向 `_` |
| 同一声明身份 `Head` 但实参数量损坏（arity mismatch） | **结构错误（诊断）** | 立即报错，绝不当作普通不匹配跳到下一候选臂 |
| 缺少元组视图的未知范式头去匹配元组模式 `(A, B)` | **诊断（未知视图）** | 保留诊断，绝不展开 `Head` 函数体，也不把 `Unknown` 当作不匹配 |

#### 有界 `Integer` 范围与模式计算的 `inline for`

`inline for` 支持有界 `Integer` 范围（半开区间 `..` 与闭区间 `..=`），起止边界可以来自函数的 `comptime` 参数，并支持经覆盖性分析证明不可反驳的模式（简单绑定、通配 `_`、`_ as index` 以及各支绑定一致的 `or` 模式）：

- **展开与清理边界**：每次展开仅保留对应的 runtime 循环体，索引值以编译期常量替换，支持内部普通控制流、可变状态更新、嵌套循环、带标签的 `break`/`continue` 以及 `return`。展开生成的迭代包装作用域与源码循环体分别保持独立的资源清理边界：实际构造出的局部资源在正常结束轮次、`continue`、`break` 与 `return` 时均按作用域逆序精确清理；被 guard 过滤掉的迭代既不构造也不析构资源。
- **空范围与未选分支**：空范围仍完整检查循环体的类型与阶段，但**绝不调用**循环体内部嵌套的 `inline` 条件、边界或 guard；位于未选外层 `inline` 分支内部的范围同样绝不求值其边界表达式。展开总步数受编译预算上限保护。
- **模式守卫与顺序绑定计算**：不可反驳模式可附带编译期 guard（如 `inline for i if keep(i) in 0..count { ... }`）以及 `and ... is ...` 顺序编译期绑定计算：

```flurry
pure comptime fn increment(value: Integer) -> Integer { value + 1 }
fn visit() {}

fn run() {
    inline for (index and increment(index) is next) if next != 2 in 0..4 {
        inline if next == index + 1 { visit(); }
    }
}
```

每轮先绑定 `index`，再在编译期计算 `increment(index)` 绑定 `next`，最后判断 `next != 2`；上例最终仅展开留下三次 runtime `visit()` 调用，模式中的 `increment` 计算绝不会留到运行时重做。在开放函数中，定义端检查模式类型、覆盖性与阶段而不提前调用计算；每次实际展开时才绑定索引并求值；空范围不调用模式中的计算，但也绝不能借空展开掩盖把 runtime 参数传入 comptime 计算的阶段错误。`pure` 开放函数的定义端检查保留抽象主体，恒假 guard 绝不能用来隐藏未选轮次中的副作用。

#### 元组结构遍历：`'tuple_enumerate` 与 `'tuple_indexed`

Flurry 为异构元组的编译期按字段展开提供两种标准视图（所有 view kind 详见[视图获取（view-taking）](../others/view-taking.md)）：

| 视图形式 | HIR 节点 | 迭代模式绑定 | 适用场景 |
| --- | --- | --- | --- |
| `values'tuple_enumerate` | `(take-tuple-enumerate (value ...))` | 直接绑定当前元素 `element`（不包装为二元组） | 只需逐个访问异构元组各字段时 |
| `values'tuple_indexed` | `(take-tuple-indexed (value ...))` | 绑定 `(index_pat, element_pat)` 或 `_`；其中 `index_pat` 为从零递增的 `comptime Integer` 常量，`element_pat` 保留原字段静态类型与所有权 | 需要同时利用编译期字段下标计算 `comptime` 参数、类型或分支时 |

元组遍历遵守以下六条核心规则：

1. **合法元组证据**：操作数必须具有结构上已知的元组类型，或由 PTC 明确证明 `Type.predicates.is_tuple(T)`（例如来自声明了 `where ensures Type.predicates.is_tuple(R)` 的类型生产者，或来自 `requires`、`refines`、`assumes`）。编译器**绝不窥探**类型生产函数的函数体去猜测其返回头；对非元组值直接给出明确诊断。
2. **异构类型独立保留**：每次展开按各个字段自身的静态类型独立检查并留在 runtime，**绝不把异构元素合并为单一公共类型**。主语表达式只求值一次，原 `Tuple` 的 normal-form 头身份保持不变。
3. **开放定义与空元组**：支持具体元组、泛型元组（含字段类型仍为泛型参数的 `Tuple<A, B>`）、空元组 `()` 以及抽象已证明元组。空元组执行零次迭代，但在定义端仍按严谨的抽象元素类型完成一次循环体类型、阶段与纯度检查。guard 为 `false` 的轮次同样完成类型与纯度检查，但不发射其 runtime 操作或求值嵌套 `inline` 计算。
4. **泛型字段与独立 trait 约束**：字段类型无需提前是具体机器类型——`Tuple<A, B>` 可以逐字段展开，各轮分别使用 `A`、`B` 的泛型参数与 trait 约束，待实例化后各自解析到不同实现（通过 `requires T == Tuple<A, B>` 或 `requires Type.predicates.is_tuple(T)` 建立的证据同样有效）：

```flurry
fn last(values: Tuple<bool, bool>) -> bool {
    var result = false;
    inline for value in values'tuple_enumerate {
        result = value;
    }
    result
}
```

```flurry
trait Ready { fn ready(self) -> bool; }

fn last_ready(values: Tuple<A, B>) -> bool where A :- Ready, B :- Ready {
    var answer = false;
    inline for element in values'tuple_enumerate {
        answer = element.ready();
    }
    answer
}
```

5. **模式变换组合**：`'tuple_enumerate` 同样支持在迭代模式中使用 `and ... is ...` 对当前元素执行顺序变换：

```flurry
fn choose(value: bool) -> bool {
    if value { true } else { false }
}

fn visit(values: Tuple<bool, bool>) {
    inline for (value and choose(value) is selected) in values'tuple_enumerate {
        let result = selected;
    }
}
```

6. **逐元素所有权与提前退出清理**：主语取得后，元组内每个元素各自保留独立所有权与轮次作用域（展开不会让不同轮次的同名绑定互相覆盖）。正常结束本轮、被 guard 过滤或执行 `continue` 时，在轮次结束处清理本轮尚未交付的资源；执行 `break`、`return` 或跨层标签退出时，**同步清理所有剩余尚未访问的后续元素**（已经移动交付给被调函数的元素则由接收方负责清理）。

#### `'tuple_indexed` 带编译期下标遍历异构元组示例

当每一轮展开既需要当前字段的运行时值，又需要编译期从零递增的 `Integer` 常量下标（例如将其作为 `comptime` 参数传入辅助函数或用于 `inline if` 分支选择）时，使用 `'tuple_indexed`：

```flurry
fn tag_at(comptime idx: Integer, value: bool) -> i32 {
    inline if idx == 0 {
        if value { 10 } else { 0 }
    } else {
        if value { 1 } else { 0 }
    }
}

fn score_pair(values: Tuple<bool, bool>) -> i32 {
    var total: i32 = 0;
    inline for (idx, elem) in values'tuple_indexed {
        total = total + tag_at(idx, elem);
    }
    total
}
```

上例中，`idx` 在第 0 轮为编译期常量 `0`、第 1 轮为编译期常量 `1`，因此可直接传给要求 `comptime idx: Integer` 的 `tag_at`；同时 `elem` 保留对应字段的静态类型与所有权。若某轮不需要使用下标或元素，模式也可以直接写为 `_` 或 `(_, elem)`。

#### `'tuple_enumerate` 提前 `break` 时的逐元素所有权与清理示例

考虑携带独占资源的异构元组在提前 `break` 时的清理顺序：

```flurry
fn consume_until_stop(values: Tuple<A, B>) -> bool
where A :- Ready, B :- Ready
{
    inline for element in values'tuple_enumerate {
        if element.ready() {
            return true;
        }
    }
    false
}
```

假设 `A` 与 `B` 均为带 `Drop` 析构的非 `Copy` 资源类型：
- 在第 0 轮展开中，`values.0` 的所有权移交给了 `element.ready()`（由 `ready` 消费并清理）；若 `ready()` 返回 `true` 并触发提前 `return`，循环体尚未访问的剩余字段 `values.1` **必须在 `return` 离开函数前由迭代作用域精确清理**，绝不发生资源泄漏；
- 若第 0 轮返回 `false`，第 1 轮继续消费 `values.1`，两轮各自保持独立的绑定作用域与清理链。

#### 开放定义中的完成性（`Never`）与控制流退出分析

在包含 `inline` 展开与普通控制流的开放定义中，编译器在定义端与具体 FCU/`BodyIr` 中采用一致且保守的完成性判断规则：

1. **确定非空且无过滤的元组遍历**：在开放定义中，若元组遍历已具体确定字段数且非空、没有过滤 guard，且每个字段的主体均不正常完成（发散为 `Never`）且不存在可达的本轮 `break` / `continue`，则整个 `inline for` 表达式本身发散，循环之后无需补充多余返回值：

```flurry
fn first(comptime checked: bool, values: Tuple<bool, bool>) -> bool {
    inline for element in values'tuple_enumerate {
        return element;
    }
}
```

反之，空元组 `()`、仅靠 `Type.predicates.is_tuple(T)` 证明而字段数未知的元组，以及带有过滤 guard 的 `inline for`，均存在执行零次迭代的可能，因此**不得**仅凭循环体内的 `return` 省略循环之后的返回路径。内层循环自己的 `break` 不构成外层元组迭代的退出；带标签指向外层本轮的退出才参与外层检查。

2. **常量布尔与短路保守完成性**：开放定义检查与具体 FCU/`BodyIr` 对字面量 `bool`、`not`、`and`、`or` 采用一致的保守完成性分析（例如 `if not false { return value; }` 与 `(not true) or do { return value; }` 均判定为不正常继续）。该分析绝不调用函数，也不读取某次实例的 `comptime` 参数；所有分支仍完整检查类型，仅在计算可达延续与循环退出目标时排除确定不可达的分支。`when` 按条件顺序保留此规则，未知条件保留后续可能路径。
3. **普通 `match` 与 `while` 的完成性**：
   - 对已知字面量主语（包括 `bool` 与结构元组）及不执行观察代码的模式，普通 `match` 可按顺序判定必选候选，保留该候选的 `Never` 并排除其他候选的循环退出；遇到未知主语、guard 或顺序计算模式则保守保留全部候选（覆盖性与全部候选的类型检查始终先完成）。`break`/`continue` 复用同一控制流分析，严格保留短路、求值次序与闭包创建环境边界。
   - 普通 `while` 在开放定义中按循环身份严格区分 `break` 与 `continue`：只有可达且指向本循环的 `break` 才能使无条件循环正常结束，`continue`、常量不可达分支内的 `break`、`return` 之后的 `break` 以及内层循环自己的 `break` 都不会制造外层出口；未知条件仍保留正常结束的可能；`while` 条件本身发散（如直接 `return`）时，循环之后无需额外交付返回值。这纯属静态控制流检查，绝不把 `while` 改写为 `inline` 展开。
4. **调用实参、聚合构造与绑定初始化式的完成性传递**：
   - **函数调用实参**：严格按源码求值顺序传递完成性——若前序实参为 `Never`，后续实参仍完整执行类型检查，但不再向调用点贡献实际不会发生的循环退出，整个调用保持 `Never`。命名实参按源码书写顺序保留证据，绝不按形参声明顺序重排；泛型推断需要重试检查实参时，各次成功输入的退出证据独立保存，最后仍按路由的源码顺序合并。提前返回路径中已经准备好的前置实参资源仍准确清理一次，且不调用被调函数。非短路二元运算同样在左操作数为 `Never` 后停止收集右操作数的退出证据（普通类型检查保留）。
   - **聚合构造**：tuple、struct、匿名记录、枚举载荷与类型列表均按实际字段求值顺序传递完成性；在首个 `Never` 字段之后停止收集控制流退出（后续字段仍做类型检查），且已经构造完成的字段按部分构造规则精确清理，未求值字段绝不触发清理。
   - **`let`/`var` 与 `if` 条件**：普通 `let`/`var` 初始化式与 `if` 条件中的 `Never` 完整向上保留，绝不会被外层绑定或条件语法静默抹平为 `Void`；后续不可达代码仍完整执行类型检查，不以提前返回掩盖非法调用。

#### 完成性（`Never`）与退出证据传递规则速查表

| 语法构造 | 何时整体判定为 `Never`（不正常完成） | 后续不可达代码是否仍做类型检查 | 资源清理要求 |
| --- | --- | --- | --- |
| 非空、无过滤、定宽 `'tuple_enumerate` / `'tuple_indexed` | 每一轮展开体均发散且无可达本轮 `break`/`continue` | 是 | 已移动元素由接收方清理，未访问元素由迭代作用域清理 |
| 空元组 `()` / 未知宽度 `is_tuple` / 带 guard 的 `inline for` | **不判定**（可能执行 0 次） | 是 | 循环之后仍须提供合法返回路径 |
| 常量布尔 `if not false { return ... }`、`when` | 确定执行的分支发散（保守分析，不调函数、不读实例 comptime 实参） | 是（排除不可达分支的循环退出） | 按实际执行路径清理 |
| 字面量主语普通 `match`（无观察副作用） | 按顺序命中的必选候选发散 | 是（覆盖性与全部候选先检查） | 保留短路、求值顺序与闭包环境边界 |
| 普通 `while` | 条件本身发散，或无条件循环体无可达本循环 `break`（`continue` 与内层 `break` 不提供出口） | 是 | 不把 `while` 改写为 `inline` 展开 |
| 函数调用实参列表 | 任意前序实参为 `Never`（按源码顺序，命名实参不重排） | 是（停止收集后续实参的循环退出） | 提前返回时已准备的前序实参清理一次，不调用被调函数 |
| 聚合构造（tuple/struct/record/enum/list） | 首个 `Never` 字段出现时（按实际字段求值顺序） | 是（停止收集后续字段退出） | 已构造字段按部分构造规则清理，未求值字段不清理 |
| `let`/`var` 初始化式与 `if` 条件 | 内部表达式为 `Never` 时完整向上保留，不抹成 `Void` | 是 | 按所在作用域正常清理已初始化前置绑定 |

#### 开放函数调用与展开实参包（Spread Arguments）中的 `inline` 选择

开放函数调用已确立签名的普通函数（含泛型目标、默认参数与显式命名覆盖）时，支持具有明确元组结构的展开实参 `...values`：

```flurry
fn second(first: bool, second: bool) -> bool { second }

pure fn choose(comptime enabled: bool, values: Tuple<bool, bool>) -> bool {
    inline if enabled {}
    second(...values)
}
```

展开实参与 `inline` 选择协作遵循以下契约：
- **统一参数包路由**：复用普通调用的参数包路由、期望元素类型上下文与准备计划：参数包本身只求值一次，缺失的默认参数在显式输入之后准备，显式覆盖则跳过对应默认计算；拥有型字段各交付一次，`pure` 定义继续验证完整调用行为。`Any` 不提供包结构，形状、宽度或字段类型不符直接拒绝。
- **字面元组包按元素分阶段**：开放目标接收字面元组参数包时，编译器按元素保留源码表达式并分别套用目标参数槽位的阶段与类型上下文。因此同一个字面参数包可以同时转发 `comptime` 参数与供应 `runtime` 值，无需先把整包物化为 runtime 元组；多个字面包、空包与普通位置实参可自由组合，经局部别名与多层函数的 `comptime` 转发也会正确传播实例化需求。
- **计算参数包与上下文向下传播**：计算所得的参数包可调用 staged 输入已完备的开放目标（含已形成的延迟参数／结果类型）；尚未知的 `comptime` 输入不能借此提前调用。展开包内部允许使用依赖 `comptime` 参数的 `inline` 选择：定义端先取得目标参数上下文再检查各分支，因此分支内未标注类型的闭包可直接从目标参数获得推断类型，泛型调用也能结合其他元素与返回上下文协同推断：

```flurry
typealias Callback = fn(bool) -> bool;
fn apply(f: Callback, value: bool) -> bool { f(value) }

fn choose_callback(comptime flag: bool) -> bool {
    apply(...do {
        inline if flag { (|x| x, true) }
        else { (|x| not x, true) }
    })
}
```

若多个展开包内的 `inline` 分支共享相同元组宽度，布局分析可以利用该共同宽度向各包向下传递期望类型上下文（布局分析绝不提前执行选择条件，也不拿单一分支的宽度冒充所有分支）。命名实参中的 `inline` 选择同样接收其对应形参的期望类型上下文。

### 展开实参包与 `inline` 选择的完整规则对照

在开放函数调用中组合使用字面元组参数包、计算参数包与 `inline` 选择时，编译器按以下规则保证类型推导、阶段分离与求值次序的一致性：

| 展开实参形态 | 阶段与上下文行为 | 边界与限制 |
| --- | --- | --- |
| 具有明确元组类型的变量 `...values` | 参数包本身只求值一次；按目标形参表路由各元素，缺省参数在显式输入之后准备，显式命名覆盖跳过对应默认计算 | `Any` 不提供元组包结构；宽度或字段类型不符直接拒绝；拥有型字段各交付一次 |
| 字面元组参数包 `...(ct_arg, rt_val)` | 编译器按元素保留源码表达式，分别套用目标参数槽位的阶段与类型上下文 | 允许同一包内同时转发 `comptime` 参数与供应 `runtime` 值，无需先物化为 runtime 元组；支持多字面包、空包与普通位置实参混用 |
| 含 `inline if` 的展开包 `...do { inline if flag { ... } else { ... } }` | 定义检查先从目标函数签名取得期望参数上下文，再检查所有分支（包内未标注类型的闭包可据此自动推导参数类型） | 多个展开包的 `inline` 分支共有相同宽度时，布局分析可借共同宽度传递上下文，但绝不提前执行选择条件 |
| 命名实参中的 `inline` 选择 `.cb = do { inline if flag { ... } else { ... } }` | 同样接收对应命名形参的期望类型上下文 | 命名实参仍按源码书写顺序保留完成性（`Never`）证据，绝不按形参声明顺序重排 |
| 计算所得参数包调用开放目标 | 当目标所需的 staged 输入已经完备（含已形成的延迟参数／结果类型）时，复用普通实例化、泛型推断与参数准备路径 | 仍未知的 `comptime` 输入不能借此提前调用 |

### `inline` 控制的闭合执行 vs 残余特化对照

容易混淆的是：同一套 `inline if` / `inline when` / `inline for` 语法，在“闭合类型的 `comptime fn`”与“需要交付 runtime 残余的函数”中为什么呈现不同的实现路径？下表阐明两者的精确异同：

| 比较维度 | 闭合类型 `comptime fn` 内部 | 带 `comptime` 参数的 runtime 函数内部 |
| --- | --- | --- |
| 供应条件的输入来源 | 可来自普通形参或可变局部变量 `var`（按每次 invocation 动态供应） | 必须来自编译期已知输入（如 `comptime` 参数、局部 `const`、泛型子句） |
| 执行方式 | `inline if`/`when`/`for` 可直接保留为 `ComptimeVm` 受检控制流执行 | 必须在实例化阶段静态选定唯一分支或按结构展开为多份 runtime 残余体 |
| 未选分支与空范围检查 | 所有分支与循环体仍完整接受类型与阶段检查（禁止调用 runtime-only 函数） | 所有分支与循环体在 `ordinary` normalization 完整接受类型、阶段与 P4 纯度检查 |
| 副作用与求值次数 | 按实际控制流求值一次，未选分支与空范围不执行 | 条件按源码顺序求值，选中后不调用后续条件／guard；未选分支与空范围不调用嵌套 `inline` 计算 |
| 资源预算 | 受 `ComptimeVm` invocation 步数与内存预算约束 | 展开规模 $O(nB)$ 受编译器展开预算约束，超限时明确报错 |

### `inline for` 有界范围上的模式形式与资源清理边界

在 `inline for pat in start..end`（或 `start..=end`）中，以下经覆盖分析证明不可反驳的模式均受支持，且各具明确语义：

```flurry
fn range_patterns(comptime n: Integer) -> i32 {
    var acc: i32 = 0;

    -- 1. 简单绑定 + guard 过滤
    inline for i if i != 1 in 0..n {
        acc = acc + 1;
    }

    -- 2. 通配别名 _ as idx
    inline for _ as idx in 0..=2 {
        inline if idx == 2 {
            acc = acc + 10;
        }
    }

    -- 3. 绑定一致的 or 模式
    inline for (0 as k or k) in 0..2 {
        inline if k == 0 {
            acc = acc + 100;
        }
    }

    acc
}
```

对于每轮展开生成的运行时作用域：
- 外层“迭代包装作用域”与内层“源码循环体作用域”分别保持独立的清理边界；
- 在某轮循环体内部构造的非 `Copy` 局部资源，无论本轮是正常结束、命中 `continue`、命中 `break` 还是触发 `return`，都会严格按构造逆序执行清理；
- 被 `if guard` 过滤掉的轮次不会生成循环体代码，因此既不构造资源也不触发析构。

## 常见示例

### 编译时选择分支、运行时处理数据

```flurry
fn signed_value(comptime negate: bool, value: i32) -> i32 {
    inline if negate {
        -value
    } else {
        value
    }
}
```

`negate` 在实例化阶段决定生成哪一条分支，`value` 保留为普通运行时参数。生成的实例中不会包含任何运行时 `if` 分支判断。

### 多路编译期分派（`inline when`）

```flurry
fn mark(comptime kind: Integer, value: i32) {
    inline when {
        kind == 0 => println("plain: {}", value),
        kind == 1 => println("marked: {}", value),
        else => println("other: {}", value),
    }
}
```

选择哪一条格式分支在编译期完成，实际格式化与终端输出在运行时执行。

### 局部 `comptime` 块求值

```flurry
fn print_area() {
    const AREA = comptime {
        12 * 12
    }
    println("{}", AREA);
}
```

块尾表达式 `12 * 12` 在编译时求值并初始化局部常量 `AREA`；以 `}` 结束的绑定后不加分号。

### 编译期固定范围展开

```flurry
fn print_indices() {
    inline for i in 0 .. 3 {
        println("{}", i);
    }
}
```

展开后在目标代码中按顺序生成三次 `println` 调用，分别传入编译期常量 `0`、`1`、`2`；打印动作本身留在运行时执行，绝不会因为写在 `inline for` 中就在编译期执行。

### `inline when` 短路与 `inline match` 范式头模式示例

以下两个示例分别演示 `inline when` 的严格源码顺序短路求值（含无匹配无 `else` 时返回 `Void`）以及范式头模式对确定非范式类型的否定匹配与未决泛型参数的边界：

```flurry
pure comptime fn is_small(n: Integer) -> bool { n < 10 }
pure comptime fn is_medium(n: Integer) -> bool { n < 100 }

fn classify(comptime n: Integer) -> i32 {
    inline when {
        is_small(n) => 1,
        -- 当 n == 3 时，首条命中后直接选定 1，is_medium(n) 绝不被调用
        is_medium(n) => 2,
        else => 3,
    }
}
```

```flurry
pure comptime fn Wrapped<T: Type> -> Type { T }

fn is_wrapped_u32(comptime Candidate: Type) -> bool {
    inline if Candidate is do {
        Wrapped<Inner> if Inner == u32 => true,
        _ => false,
    }
}

test test_nf_pattern {
    -- 1. Wrapped<u32> 命中头身份与 guard -> true
    let a = is_wrapped_u32(Wrapped<u32>);
    -- 2. Wrapped<bool> 命中头身份但 guard 失败，回退绑定后进入 _ -> false
    let b = is_wrapped_u32(Wrapped<bool>);
    -- 3. u32 为确定的原始类型，构成对 Wrapped<...> 的确定不匹配，跳过 guard 直接进入 _ -> false
    let c = is_wrapped_u32(u32);
    let _ = a and not b and not c;
}
```

如果将上述模式写成匹配未知的开放类型参数 `T`（且 `T` 尚未具体化），编译器在定义端不会把未决的 `T` 误判为“不匹配 `Wrapped<...>`”，而是保留该选择直到具体实例化输入 `Candidate` 绑定后再执行判定。

### 复合表达式位置内嵌 `inline if` 的综合示例

下面的示例汇总了指针写入右侧、解构初始化式以及解引用操作数中嵌入 `inline if` 的典型用法：

```flurry
fn pick_left(p: *i32) -> *i32 { p }
fn pick_right(q: *i32) -> *i32 { q }

fn update_and_read(comptime use_left: bool, p: *i32, q: *i32) -> i32 {
    -- 1. 解构初始化式包含 inline 选择：实例仅执行选中分支一次
    let (delta, scale) = do {
        inline if use_left { (1, 2) } else { (3, 4) }
    };

    -- 2. 指针写入右侧包含 inline 选择：不为写入额外读取旧值
    p.* = do {
        inline if use_left { delta * scale } else { delta + scale }
    };

    -- 3. inline 选择结果直接作为解引用 .* 的操作数
    do {
        inline if use_left { pick_left(p) } else { pick_right(q) }
    }.*
}
```

### 明确的拒绝边界

以下四类常见错误在定义端或实例化端会被立即拦截：

```flurry
-- 拒绝 1：试图用运行时参数作为 inline if 的条件
fn bad_runtime_inline(flag: bool, x: i32) -> i32 {
    inline if flag { x } else { -x }
}

-- 拒绝 2：在 ordinary 上下文中，未选分支内的类型错误不能因条件为常量而被跳过
fn bad_untaken_branch(x: i32) -> i32 {
    inline if true {
        x
    } else {
        "not an i32"
    }
}

-- 拒绝 3：空范围的 inline for 不能用来掩盖把 runtime 参数送入 comptime 条件的阶段错误
fn bad_empty_range_stage(runtime_flag: bool) {
    inline for i in 0..0 {
        inline if runtime_flag {}
    }
}

-- 拒绝 4：带过滤 guard 的 inline for 可能执行零次，不能仅靠循环体内 return 省略循环后返回值
fn bad_guarded_return(values: Tuple<bool, bool>) -> bool {
    inline for v if v in values'tuple_enumerate {
        return v;
    }
}
```

## 与 Rust / Zig / C / C++ 的关键差异

| 对照语言 | 对应机制与差异 |
| --- | --- |
| Rust | `const { ... }` 块用于编译期常量求值；核心语句语法中无直接对等的异构 `inline for` 展开，结构重复通常依赖声明宏或过程宏表达。[Rust 常量上下文](https://doc.rust-lang.org/reference/const_eval.html#const-context)、[宏重复](https://doc.rust-lang.org/reference/macros-by-example.html#repetitions) |
| Zig | 同样提供 `inline for` 与编译期分支选择，编译期已知条件下会跳过未选分支分析；Flurry 的 `ordinary` 上下文还要求在定义端依据契约检查全部受检分支。[Zig 参考](https://ziglang.org/documentation/master/#Compile-Time-Parameters) |
| C11 | `#if` 在词法预处理阶段裁剪源码文本，不理解类型系统，也不向分支传播类型契约或命题。[C11 草案 §6.10.1](https://www.open-std.org/jtc1/sc22/wg14/www/docs/n1570.pdf) |
| C++ | `if constexpr` 对 discarded statement 适用模板实例化阶段的特殊丢弃规则；Flurry 的 `inline` 分支统一服从 `ordinary` / `loose` 契约与 PTC 命题提取规则。[C++ constexpr if](https://eel.is/c++draft/stmt.if) |

## 运行时实现设计引导

面向目标代码生成与执行器的交付边界如下：

1. **单分支落盘**：对已完成选择的 `inline` 分支，目标代码仅生成被选中分支中的 runtime 操作；未选分支不留任何指令或死分支判断。
2. **展开体线性落盘**：对包含 $n$ 个有效展开项的 `inline for` 循环，按迭代顺序生成 $n$ 份对应 runtime 主体，每份绑定各自编译期确定的常量索引、类型或投影，并维护独立的资源作用域清理边界。
3. **保留普通运行时控制流**：展开体内部嵌套的普通 `if`、`while`、`match` 与函数调用完整保留其运行时控制流与数据依赖。
4. **避免重复求值 `comptime` 块**：已求值完毕的 `comptime` 块不生成重复计算代码；其结果跨越到 runtime 时仅执行必要的 `Splice` 转换或常量物化。

**代码体积与预算边界**：设单次循环体 IR 规模为 $B$，展开 $n$ 项直接产生的代码规模可达 $O(nB)$。后端可以施以保持语义的合并或优化，但绝不能把未执行的 runtime 副作用提前到编译期；当展开规模超过编译器资源预算时，必须明确报告编译失败，严禁静默截断。

## 编译器实现引导

### `inline` 分支的检查与选择流程

1. **建立前置事实环境**：在 normalization 中收集进入分支前的类型绑定、约束与 PTC 路径事实。
2. **分析条件与提取命题**：核验条件表达式属于 `comptime` 阶段且结果为 `bool`；若能提取出良定义 PTC 命题，分别为各分支构造对应的路径事实环境（`then` 持肯定事实，`else` 持否定事实；`inline when` 后续臂可累加前序条件的否定事实）。
3. **全分支定义端检查**：在 `ordinary` 模式下检查所有分支操作；条件无法提取命题时保守检查，绝不捏造额外事实；同时按前述规则为 `pure` 开放定义构造行为 IR 供 P4 验证。
4. **按控制依赖求值条件**：仅当所需编译期输入就绪且外层控制依赖允许到达该处时，求值条件并选定该实例的唯一分支。
5. **残余实例化**：对选中分支继续实例化，交付其中的 runtime 操作并丢弃未选分支的代码生成。

**核心不变量**：检查某条分支绝不等于执行该分支。遍历 IR 做定义端类型、覆盖性或纯度检查时，绝不得触发任何未选分支的编译期求值副作用。

### `inline for` 的检查与展开流程

1. **验证遍历前置契约**：检查被遍历对象满足对应迭代形态的 requirement（有界精确 `Integer` 范围、结构已知元组，或经 PTC 证明的 `Type.predicates.is_tuple(T)`）。
2. **提取阶段合法的结构信息**：对结构已知而元素值留待运行时的对象（如异构 runtime 元组），仅提取编译期允许的字段数量、字段静态类型与位置下标，绝不尝试读取 runtime 元素值来反推类型。
3. **逐项绑定、过滤与实例化**：按顺序为每一项绑定编译期索引／元素结构信息，执行模式变换与编译期 guard；仅对通过过滤的项实例化循环体并接入独立资源清理边界。
4. **控制流合并与标签修复**：按原始迭代次序拼接各份展开主体的 runtime 控制流，精确维护嵌套循环与带标签 `break` / `continue` / `return` 的跳转目标与清理链。

### 编译器实现自检清单

在实现或扩展 `inline` 控制流与开放定义分析时，可按以下六条核心不变量逐项验收：

| 核查点 | 必须满足的不变量 |
| --- | --- |
| 检查与执行分离 | 遍历 IR 做类型、覆盖性、完成性或 P4 纯度检查时，绝不提前执行分支条件、guard 或未选分支的副作用 |
| `inline when` 短路与兜底 | 按源码顺序求值条件，命中首个 `true` 即停止；全部失败且无 `else` 时产出 `Void` |
| 范式头与元组模式安全 | 未知范式头缺少元组视图时保留诊断；同头 arity 损坏直接报错，绝不当作普通不匹配跳过 |
| 精确数值常量边界 | `inline` 模式绑定的 `Integer` / `Float` 保持编译期常量且不占 runtime 存储，但仍禁止直接作为 runtime 返回值 |
| 完成性保守一致 | 开放定义检查与具体 FCU/`BodyIr` 在字面量布尔、普通 `match`/`while`、调用实参与聚合构造上采用一致的保守 `Never` 传播 |
| 展开预算与诊断溯源 | 超过展开预算或出现非法阶段提升时立即终止并同时指出原始模板与触发实例，绝不静默截断 |

**禁止混淆**：元组结构遍历绝不能退化为先读取 runtime 值再做动态类型分派；普通 `for` 循环也绝不能仅因为上下界恰好是编译期常量就强行按 `inline for` 语义展开。
