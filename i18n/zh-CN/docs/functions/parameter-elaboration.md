# 参数 elaboration

**语言：** [English](../../../../docs/functions/parameter-elaboration.md) · 简体中文

## Intro

函数参数不仅声明了“期望什么类型的值”，其中一部分参数角色还直接规定了**调用点上的源码应当如何被解释与接入**。例如，`lambda` 标记为简写闭包（`tactic lambda`）与尾随 `post do` 划定语法与绑定边界；`implicit` 参数声明某个可省略的输入在调用处应由协议自动供应；`quote` 与 `catch` 则分别标示代码上下文接入与 continuation 绑定角色。

参数 elaboration 的核心职责，是将这些面向人体工程学与协议扩展的调用语法无歧义地规约到确定的参数接口上。需要强调的是：elaboration 只负责建立绑定边界、完成路由与协议展开，而绝不发明脱离语言主干的“特权语义”——接入完成之后产生的任何闭包、值或代码表达式，仍必须完全遵守普通的类型检查、编译／运行阶段隔离与资源管理规则。

## 语法

~~~text
lambda_param -> lambda parameter
implicit_param -> implicit parameter
quote_param -> quote parameter
catch_param -> catch parameter
post_lambda -> expr do (lambda | block | expr)
named_arg -> .id = expr
lambda -> |anchored_parameter*| (-> expr)? expr
~~~

`tactic lambda` 在带有 `lambda` 标记的实参位置使用 `_0`、`_1` 等下标占位符。下标从 `0` 开始编号，分别按位置引用该参数所对应目标闭包类型的第 0 个、第 1 个、……参数。

四种参数角色修饰符的定位对比如下：

| 修饰符 | 作用阶段 | 核心职责 | 备注 |
|---|---|---|---|
| `lambda` | 调用点 elaboration | 为 `post do` 提供优先路由目标，并启用 `tactic lambda` 占位符边界 | 属于语法角色，不是新的执行阶段 |
| `implicit` | 调用点 elaboration（可叠加 `comptime` / `quote`） | 允许调用点省略该实参并交由协议供应，也允许用 `.name = expr` 显式覆盖 | 不是词法作用域中的任意按类型搜索 |
| `quote` | 代码阶段与上下文接入 | 将输入作为代码描述或 contextual 绑定处理 | 详见[Inline 与 quote fn](inline-and-quote.md) |
| `catch` | 效应处理入口绑定 | 绑定 `builtin.Continuation` 类型的 continuation | 与普通 `lambda` 不是同一种角色 |

## 正式定义

### Lambda 标记与 post do

尾随 `post do` 语法（`callee(...) do ...`）为高阶函数与控制流构造提供清晰的块状调用写法。其目标路由遵循严格且唯一的优先规则：

1. **优先路由至 `lambda` 标记参数**：若被调函数签名中存在带有 `lambda` 标记的参数，则 `post do` 优先接入该参数。
2. **回退至最后一个锚定参数**：若签名中不存在任何 `lambda` 标记参数，则 `post do` 接入最后一个普通锚定参数（`anchored_parameter`）。
3. **严格拒绝歧义与冲突**：若不存在合法目标、签名中存在多个可行的 `lambda` 标记目标（无法唯一确定路由），或者目标参数已经被前面的位置实参／具名实参供应，则编译器直接拒绝该调用，绝不任意挑选其一或静默覆盖先前实参。

围绕 `lambda` 标记与 `post do`，必须明确以下两条关键边界：

- **路由归属 ≠ 表达式类别 ≠ `tactic lambda` 资格**：`post do` 路由只决定跟在 `do` 后面的正文交给哪一个参数位置。该正文最终形成闭包还是代码值，仍由目标参数的实际类型决定；而且，一个没有 `lambda` 标记的末尾锚定参数虽然能被 `post do` 路由命中，但并**不会**因此自动获得 `tactic lambda` 的占位符解析能力。
- **`lambda` 不是独立调用阶段**：`lambda` 仅仅是形参的语法角色。带有 `lambda` 标记的参数既可以接收 `tactic lambda`、显式 `|...| ...` 闭包或 `post do`，也可以照常接收已有的普通函数值。调用者提供闭包时，**创建闭包环境**发生在调用准备的实参求值期间，而**执行闭包主体**发生在被调函数实际调用该闭包之时。

不同回调写法与边界行为的对应关系如下表所示：

| 输入写法 | 如何找到边界 | 主体何时执行 |
|---|---|---|
| 普通函数值 | 已有值直接交付目标 | 接收者调用它时 |
| 显式 lambda | 竖线 `\|...\|` 明确给出参数表及主体 | 接收者调用它时 |
| `post do` | `lambda` 标记优先，否则回退到最后锚定参数 | 依据目标参数类型是闭包还是代码接口 |
| `tactic lambda` | 当前 `lambda` 标记位置建立占位符边界 | 形成闭包后，接收者调用它时 |

#### `post do` 路由的精确决策步骤

编译器处理形如 `callee(args...) do body` 的调用时，严格按以下四步决策：

1. **扫描 `lambda` 标记参数**：在被调签名（含开放签名的粗 HIR 签名）中收集所有带有 `lambda` 标记的形参。
   - 若恰好存在 **1 个** `lambda` 标记参数，则将其选为 `post do` 目标。
   - 若存在 **2 个及以上** `lambda` 标记参数，则因无法唯一确定接入目标而直接报 `post do` 歧义错误。
2. **回退到最后一个锚定参数**：若签名中没有任何 `lambda` 标记参数，则选取参数列表中的最后一个锚定参数（不包含 `implicit`、`optional` 命名槽位或独立属性包入口）作为目标。若不存在合法锚定参数，则直接报错。
3. **核验冲突与重复供应**：检查选定目标是否已经在前面的位置实参、具名实参或展开包中被供应；若已被供应，则直接报告重复供应错误，绝不静默覆盖。
4. **按目标参数类型与角色解释 `body`**：
   - 若目标参数带有 `lambda` 标记，则 `do { ... }` 或 `do expr` 可按 `tactic lambda` 启用 `_0`、`_1` 占位符边界；若写为 `do |x| ...`，则按显式 lambda 检查。
   - 若目标参数没有 `lambda` 标记，则 `do |x| ...` 仍可作为显式闭包接入，但绝不允许使用 `_0`、`_1` 占位符；若目标参数是 `quote` 代码参数，则 `body` 按代码接口规则接入。

| 签名形态 | `post do` 路由目标 | 能否在 `do` 块内使用 `_0` |
|---|---|---|
| `fn f(lambda cb: fn(u32) -> u32, x: u32)` | `cb`（优先命中 `lambda` 标记） | 允许（由 `lambda` 标记启用边界） |
| `fn f(x: u32, cb: fn(u32) -> u32)` | `cb`（回退至最后锚定参数） | **禁止**（缺少 `lambda` 标记） |
| `fn f(lambda a: fn(u32) -> u32, lambda b: fn(u32) -> u32)` | 歧义（多个 `lambda` 标记） | 拒绝调用 |
| `fn f(x: u32, .opt: u32 = 0)`（`x` 已供应） | 冲突（唯一锚定参数 `x` 已被供应） | 拒绝调用 |

### Tactic lambda

在带有 `lambda` 标记的实参位置上，调用者可以直接写出包含 `_0`、`_1` 等占位符的表达式，由 elaboration 将其规约为对应签名的匿名闭包。该机制遵守以下精确规则：

1. **目标签名决定完整参数表**：生成闭包的参数个数与各参数类型完全由目标参数的可调用签名决定，而**不是**由表达式中出现的最大占位符下标反推。例如，对于目标类型 `fn(u32, u32) -> bool`，表达式 `_0 == _0` 依然生成一个二元闭包，只不过它未使用第二个参数，并不会把形参数目缩短为一元。
2. **重复占位符共享同一参数值**：同一占位符（如 `_0 + _0`）在主体中出现多次时，它们引用的是**同一个**已经传入闭包的参数绑定，绝不会重新执行调用点外部的实参表达式来制造第二份值。如果该参数属于非 `Copy` 类型，多次按值消耗同一占位符会按资源管理规则被静态拒绝。
3. **词法边界与嵌套隔离**：
   - 普通子表达式（如算术、成员访问、普通函数调用的普通实参）继承当前外层的占位符边界。
   - 嵌套的另一个带 `lambda` 标记的实参位置，以及显式 `|...| ...` lambda 表达式，都会**建立全新的占位符边界**。
   - 内层占位符绝不隐式跨过这些新边界去引用外层闭包的参数。当内层主体确实需要同时引用外层参数时，必须使用具名的普通 lambda（如 `|outer| ... |inner| ...`），由显式名称完成跨层捕获。
4. **禁止无标记启用与猜测签名**：没有 `lambda` 标记的普通参数位置，即便参数类型是函数／闭包类型，也只能接收显式闭包或函数值，不能独立启用 `tactic lambda`。若出现越界下标（例如二元目标中出现 `_2`），或者目标参数的可调用参数表尚无法确定，编译器直接报错拒绝，绝不猜测一个新的可调用类型。

下表汇总不同语法子表达式对当前 `tactic lambda` 占位符边界的继承与重置规则：

| 子表达式形态 | 是否继承外层 `_0` / `_1` 边界 | 语义行为 |
|---|---|---|
| 算术、比较、逻辑、成员投影、下标访问 | 继承 | `_k` 引用当前外层闭包第 `k` 个参数 |
| 普通函数调用中的普通实参（无 `lambda` 标记） | 继承 | 如 `apply(3, double(_0) + 1)` 中的 `_0` 仍属外层 `apply` |
| 嵌套调用中带 `lambda` 标记的实参位置 | **建立新边界** | 内层 `_0` 引用内层闭包参数，不跨层访问外层 `_0` |
| 显式 `\|a, b\| ...` 匿名闭包 | **建立新边界** | 显式闭包内部不隐式借用外层下标占位符 |
| 块 `{ ... }` 与 `if` / `match` 分支体（位于同一 `lambda` 位置内） | 继承 | 属于同一闭包主体的控制流，继续引用同一组参数 |

此外，带有 `lambda` 标记的参数始终保持对普通函数值与显式闭包的完全兼容：

~~~flurry
fn inc(value: u32) -> u32 {
    value + 1
}

fn transform(value: u32, lambda step: fn(u32) -> u32) -> u32 {
    step(value)
}

test {
    let a = transform(10, inc);             -- 普通具名函数值
    let b = transform(10, |v| v + 2);       -- 显式 lambda
    let c = transform(10, _0 + 3);          -- tactic lambda 简写
    let d = transform(10) do { _0 + 4 };    -- post do + tactic lambda
    println("{} {} {} {}", a, b, c, d);
}
~~~

四次调用均合法，依次输出 `11 12 13 14`。这清楚展示了 `lambda` 标记只是在实参位置开启简写与 `post do` 路由，而不是排斥普通可调用值的独立类型。

#### 开放签名中的 `lambda` 标记与依赖目标类型

在包含尚未供应的 `comptime` 参数或 `defer` 依赖类型的开放签名中，`lambda` 标记遵循完全一致的边界。调用处先结合同次调用中的其他实参形成回调的完整可调用类型，再按完整参数表检查 `tactic lambda`：

~~~flurry
comptime fn Select(flag: bool, T: Type) -> Type {
    if flag { T } else { bool }
}

fn apply(comptime flag: bool, lambda action: defer fn(T) -> T, value: T)
    -> defer Select(flag, T)
where T
{
    action(value)
}

fn run() -> bool {
    apply(true, false) do { not _0 }
}
~~~

在此例中，`value` 实参 `false` 为本次调用提供 `T = bool` 的类型依据；`action` 的可调用类型 `fn(bool) -> bool` 形成后，编译器再检查 `do { not _0 }` 中 `_0` 的合法性与类型。

关于开放签名 `lambda` 路由的边界细节：

- 同一位置依然可以接收普通函数值或显式 lambda；嵌套的 `lambda` 标记继续建立各自独立的占位符边界。
- 普通 runtime 实参仍恰好求值一次，并在进入被调函数主体前完成调用准备。
- 目标不明、占位符越界、重复供应目标参数以及 `post do` 存在多个可行目标的歧义情况均被严格拒绝。
- 当前接通的是直接开放调用的 `lambda` 路由；`implicit` 在开放签名上的缺省协议供应仍未实现。

#### 计算型位置参数包与 `post do` 的组合

计算型位置参数包（`...do { ... }`）可以与 `post do` 无缝组合，而且 `lambda` 标记入口不必位于函数签名末尾：

~~~flurry
fn apply_packet(comptime flag: bool, lambda action: fn(bool) -> bool, value: bool) -> bool {
    inline if flag { action(value) } else { false }
}

fn forward(comptime flag: bool) -> bool {
    apply_packet(...(flag,), ...do { (false,) }) do { not _0 }
}
~~~

其路由与检查顺序严格如下：

1. **先锚定 `post do` 目标**：路由先将尾随 `do { not _0 }` 锚定到 `lambda` 参数 `action`。
2. **再划定位置包范围**：扣除已锚定的 `action` 之后，位置参数槽位只剩下 `flag` 与 `value`，因此第二个计算型包 `...do { (false,) }` 唯一且精确地展开为一个 runtime `bool`。
3. **泛型与早退一致性**：这一路由规则同样适用于带显式或推断类型子句的开放调用。即便前面的计算型包在 runtime 提前退出（导致永远不会调用 callback），编译器仍必须静态检查 callback 的类型、占位符下标范围与阶段合法性；此外，采用尾随 `post do` 语法不会取消 `lambda` 标记对 `tactic lambda` 的要求。

### Implicit 与显式供应

`implicit` 参数声明该输入可以在调用处省略，在 elaboration 期间由选定的参数协议自动供应。`implicit` 角色可以进一步与 `comptime` 或 `quote` 组合：

- 供应决策发生在编译期 elaboration 阶段，但这**不意味着**协议生成的 runtime 输入计算也在编译期执行——生成出来的 runtime 表达式仍遵循普通调用的运行时准备计划。
- 显式具名实参 `.name = expr` 可以直接供应任意 `implicit` 位置，此时完全绕过缺省供应协议，并按该形参原本的阶段、类型与契约正常检查 `expr`。
- `implicit quote` 将输入作为 contextual 代码绑定处理，详见[Inline 与 quote fn](inline-and-quote.md)；不能仅仅因为参数写了 `implicit` 就自动对 runtime 对象执行解引用或内容读取。

#### 开放签名中的显式 `implicit` 供应

开放签名同样支持通过 `.name = expr` 显式供应 `implicit` 参数，包括显式提供 `comptime` 输入以形成后续的 `defer` 依赖域：

~~~flurry
fn identity(implicit comptime T: Type, value: defer T) -> defer T {
    value
}

fn use_identity() -> bool {
    identity(true, .T = bool)
}
~~~

在 `use_identity` 中，`.T = bool` 显式供应 `implicit comptime T`，使 `value` 与返回类型 `defer T` 均确定为 `bool`。

#### 计算型参数包与 `implicit` 槽位的隔离

位置实参以及计算型元组展开包（`...do { ... }`）**绝不占用** `implicit` 参数的命名槽位，即便该 `implicit` 是尚待调用时供应的 `comptime implicit` 输入也是如此：

~~~flurry
fn choose_packet(implicit comptime flag: bool, value: bool, implicit bias: bool) -> bool {
    inline if flag { value and not bias } else { false }
}

fn forward_packet(comptime flag: bool) -> bool {
    choose_packet(.flag = flag, ...do { (true,) }, .bias = false)
}
~~~

关于 `implicit` 显式供应与参数包、默认值的交互，必须遵守以下全部规则：

| 交互情形 | 规范行为 |
|---|---|
| 显式供应与展开包的相对位置 | 显式 `.name = expr` 可以写在展开包之前或之后；所有 runtime 表达式的实际求值严格按源码书写顺序执行 |
| 与 `post do` 及默认值的协作 | 显式 `implicit` 供应、`post do` 与依赖前序输入的 `optional` 默认值共用同一份调用准备计划；默认值在显式输入之后准备，显式覆盖则跳过默认计算 |
| 后续默认值复用已供应输入 | 排在后面的默认值可以引用前面已显式供应的 `implicit` 参数，但仍须满足默认值的稳定性与资源所有权要求 |
| 槽位隔离与缺失处理 | 固定位置输入和元组展开都不会占用 `implicit` 命名槽位；缺少供应时直接报错“缺少 implicit 输入”，绝不以包中位置元素或当前作用域的同名局部变量补位 |
| 拒绝边界 | 漏供、重复供应、类型错误，以及试图用 runtime 表达式供应 `implicit comptime` 位置，都会被静态拒绝；当前尚未实现的缺省自动供应协议绝不会退化为同名局部变量查找 |

#### 开放函数返回 runtime 闭包并立即调用的组合

显式供应路径同样完整支持“调用开放函数工厂以返回 runtime 闭包，随后立即调用该闭包”的组合模式，同时严格守住阶段与调用次序边界：

1. **保留工厂阶段信息**：若工厂函数的参数域与结果域已经完整建立，定义检查会保留该工厂的普通调用形态及阶段信息，**不会**为了急于取得外层调用的 `callee` 而提前强行求值工厂的 `comptime` 实参。
2. **支持外层 `inline` 转发与具名 `implicit`**：外层 `inline` 选择可以继续向该工厂转发尚未确定的 `comptime` 输入，同时按名交付 runtime `implicit` 输入；直到实际实例化阶段才最终选定工厂主体。
3. **运行时严格顺序**：在 runtime 执行时，依然严格按照“先执行显式供应表达式 → 再执行所选工厂取得闭包 → 最后准备闭包调用的输入并执行闭包”的顺序运行。
4. **组合显式类型子句与计算型包**：例如 `factory<T>(flag, ...packet(value))` 形式中，若 `T` 已完成则直接复用该类型实参，`flag` 仍可等待外层调用方供应，`packet(value)` 在 runtime 恰好执行一次。固定参数入口与元组变参入口均保留这一规则；连续多次调用采用不同类型实参时，各次类型替换完全独立、互不污染。
5. **未建立依赖签名的边界**：尚未建立完成的依赖签名不会被误当作已完成签名处理；自动 `implicit` 供应协议仍未实现。

下面的示例具体演示开放工厂函数结合显式 `implicit` 供应、外层 `comptime` 转发与立即调用返回闭包的执行边界：

~~~flurry
fn make_filter(comptime keep_true: bool, implicit bias: bool) -> %{ bias: bool } fn(bool) -> bool {
    inline if keep_true {
        |input: bool| input and bias
    } else {
        |input: bool| (not input) and bias
    }
}

fn run_filter(comptime keep_true: bool, value: bool) -> bool {
    -- 定义检查阶段保留 make_filter 的开放调用形态与 keep_true 的阶段依赖，
    -- 不提前求值 keep_true；运行时先准备 .bias = true，再调用所选工厂得到闭包，
    -- 最后以 value 调用该闭包。
    make_filter(keep_true, .bias = true)(value)
}
~~~

若进一步结合显式类型子句与计算型参数包（例如 `factory<T>(flag, ...packet(value))(arg)`），只要 `T` 在调用处已完成，编译器即复用该类型实参，继续保留 `flag` 的阶段转发依赖，并保证 `packet(value)` 在运行时恰好执行一次；连续两次使用不同类型实参调用同一工厂时，各自的类型替换相互独立。

总而言之，`implicit` **绝不是**“在词法作用域里随便挑一个类型相同的变量”。自动供应必须由所选协议或代码接口提供唯一且确定的来源；候选缺失、来源歧义以及供应产物不满足目标契约均属于编译失败。显式 `.name = expr` 可以跳过来源查找，但绝不能绕过阶段或类型错误。

### 协议的局部边界

参数 elaboration 与类型推断在单次调用范围内双向协作，但严格受限于上下文可见性与阶段边界：

1. **单次调用内的双向约束**：在同一次调用中，`callee` 签名、外围期望结果类型以及各个实参的合法类型信息可以共同约束本次调用的推断变量——包括排在后面的实参为前面的未标注 lambda 提供参数类型依据。然而，分支前提、阶段（`phase`）与候选事务状态依然严格限制事实的可见范围；而且类型检查的先后顺序绝不改变 runtime 实参的源码求值次序（具体算法见[Elaboration 与上下文检查](../compilation/elaboration.md)）。
2. **协议职责分离**：`implicit`、变参收集（`...items`）和拓展属性收集均可通过 trait 定制 elaboration。每个协议只负责自身对应的参数入口；外层调用统一拥有实参路由映射、求值次序与资源清理计划。

#### 默认属性收集协议与开放签名

默认属性收集协议同样适用于开放签名：

- **多变参入口分流**：当签名中同时存在多个变参收集入口时，已知为 tuple 域的入口与已知为 record 属性域的入口分别路由；域尚未形成的入口保留为候选，编译器绝不为了急于选择入口而提前求值未就绪的编译期表达式。若无法唯一确定属性收集入口，直接报告歧义错误。
- **冒号属性与具名实参的严格区分**：花括号中的冒号属性 `flag: value` 构成属性包字段，**不等同于** `.flag = value` 的具名实参，因此也不能借由 `flag: value` 去供应 `implicit` 槽位。属性包、位置输入、展开输入与尾随 `post do` 共同纳入按源码顺序排列的统一调用准备计划。
- **开放结果类型不抹去已知输入域**：即便函数的返回类型依赖尚未求值的 `comptime` 参数，已经静态确定的输入参数域依然完整生效。例如展开 `do { (1, 2) }` 或条件表达式产生的 tuple 时，已确定的位置参数类型（如 `u8`）会直接向包内提供预期类型上下文，使数字字面量按 `u8` 检查而非先默认落到 `i32`。若属性入口已经由显式类型子句确定，其余 tuple 入口同样复用这份上下文；相反，尚未求解的子句参数或依赖输入不会被当作已确定类型强加给包表达式，准备阶段也不会因此提前执行延迟类型计算。越界、类型不匹配与元素数量错误均照常严格检查。

#### 开放定义检查：转发未知 `comptime` 输入与 runtime 参数包

定义检查明确区分“向被调函数转发尚未供应的 `comptime` 输入”与“静态检查 runtime 参数包”这两件事：

~~~flurry
fn select(comptime flag: bool, first: bool, second: bool) -> bool {
    inline if flag { first } else { second }
}

fn middle(comptime flag: bool) -> bool {
    select(flag, ...do { (true, false) })
}

fn outer(comptime flag: bool) -> bool {
    middle(flag)
}
~~~

在检查 `middle` 的函数体时，编译器无需先取得 `flag` 的具体布尔值：计算型包 `do { (true, false) }` 中的两个元素直接按 `select` 目标形参的 `bool` 域检查，而 `select` 的分支选择留待实际实例化时完成。`outer` 经由 `middle` 传递 `flag` 的阶段依赖，不会因为 `middle` 声明了普通 `bool` 返回类型而丢失该依赖。

这条开放定义检查路径的完整行为边界总结如下：

| 方面 | 规范规则 |
|---|---|
| 已支持的入口类型 | 支持已知参数域、固定位置参数、`optional` 参数以及已知 tuple 域变参入口中的 runtime 展开包 |
| 未知 `comptime` 输入 | 作为调用阶段依赖原样保留，绝不伪造替代常量去糊弄检查 |
| 包求值与早退 | 包 producer 与其他实参按源码顺序执行，且包只求值一次；包内部发生提前 `return` 时，后续 producer 与 `callee` 均不执行 |
| `defer` 返回域中的 `return` | 当外层函数返回域仍为 `defer` 时，定义检查允许函数体内出现 `return` 并检查其表达式操作与阶段，待实际实例化完成返回域后再按具体返回域复检；**绝不**从某条 `return` 提前推导或固定整个函数的返回类型。嵌套闭包仍自行推导返回域；参数默认值内仍禁止 `return` |
| `Never` 类型包 producer | 当参数包 producer 的结果类型确定为 `Never`（必定提前退出）时，整个调用表达式的类型也为 `Never`，此时无需把永不执行的 `callee` 返回类型去匹配外层结果域。但这**不放宽**输入检查：后续实参的类型、展开宽度与字段类型仍必须合法；若 producer 仅有部分分支提前返回（非 `Never`），则仍正常检查 `callee` 结果。固定域调用、函数值调用、显式泛型调用、属性收集与枚举构造共用同一条准备规则 |
| 当前尚未完整覆盖的组合 | 包本身供应未知 staged 输入，以及完成参数包检查之后泛型证据仍不足的组合，尚未由这条路径完整支持 |

下面通过一个聚焦示例说明 `Never` 类型参数包 producer 的静态检查边界：

~~~flurry
fn consume_pair(first: u8, second: bool) -> u32 {
    if second { first.as(u32) } else { 0 }
}

fn early_exit_packet() -> bool {
    -- 第一个包必定提前返回 true，其类型为 Never；
    -- 因此整个 consume_pair(...) 调用的类型也是 Never，
    -- 无需把 consume_pair 的返回类型 u32 去匹配 early_exit_packet 的返回类型 bool。
    -- 但后续实参 true 仍必须满足 second: bool 的类型检查。
    consume_pair(...do { return true; }, true)
}
~~~

若将上面后续的实参 `true` 改成类型错误的整数，即便该位置运行时永远不可达，编译器依然拒绝：

~~~flurry
-- 拒绝：Never 包不放宽后续实参检查；99 不能满足 second: bool。
fn invalid_unreachable_arg() -> bool {
    consume_pair(...do { return true; }, 99)
}
~~~

#### 显式类型子句与字面包／计算型包混用

当显式类型子句及其默认子句已经确定时，可以直接用于上述开放定义检查，无需先等待被转发的 `comptime` 实参求值：

~~~flurry
fn select(comptime flag: bool, first: T, second: T) -> T where T {
    inline if flag { first } else { second }
}

fn choose(comptime flag: bool) -> u8 {
    select<u8>(...(flag,), ...do { (7, 9) })
}
~~~

在此例中，显式类型实参 `<u8>` 使 `7` 和 `9` 直接按 `u8` 检查，而 `flag` 仍等待调用 `choose` 时由调用方供应。围绕字面包（literal packet）与计算型包（computed packet）的混用规则：

1. **字面包逐元素路由**：`...(flag,)` 是字面元组展开，编译器逐元素直接路由，不会先把 `(flag,)` 物化成一个 runtime tuple；因此它可以与计算型 runtime 包、空字面包 `...()` 以及普通实参自由混用。
2. **阶段提升禁令**：只有计算型包的 producer 才需要做整体阶段检查；绝不能借由混合展开把一个普通 runtime 输入悄悄提升为 `comptime` 输入。
3. **显式子句来源与隔离**：显式子句中的类型实参也可以来自调用方自身的类型变量，所需 trait 约束仍须由调用方提供证据；不同调用点之间的类型替换相互隔离、绝不泄漏。
4. **空字面包与包内 `inline` 选择**：空字面包可与计算型包混用；计算型包内部若包含 `inline` 分支选择，则各分支共享同一元素类型上下文，并且仍必须静态检查所有分支的合法操作。

#### 省略显式类型子句：结果上下文与同级 runtime 实参上下文

当调用点省略显式类型子句时，编译器依次利用**外围结果上下文**与**同级已知类型实参**为计算型包建立上下文，且定义检查与实际实例化严格共用同一套推导规则（避免定义端按 `u8` 检查、实例化端却重新退回 `i32` 的语义撕裂）：

~~~flurry
fn choose_inferred(comptime flag: bool) -> u8 {
    select(...(flag,), ...do { (7, 9) })
}
~~~

即便被调函数的返回类型完全不提及泛型变量 `T`，同级的已知类型 runtime 实参同样可以为计算型包内的未标注闭包或字面量提供上下文：

~~~flurry
fn seed() -> u8 { 3 }

fn accept(comptime flag: bool, value: T, callback: fn(T) -> T) -> bool where T {
    inline if flag {
        let ignored = callback(value);
        true
    } else {
        false
    }
}

fn with_peer(comptime flag: bool) -> bool {
    accept(flag, seed(), ...do { (|value| value,) })
}
~~~

这里 `seed()` 的已知类型 `u8` 约束 `T = u8`，进而为包内未标注闭包 `|value| value` 提供了参数与返回域 `fn(u8) -> u8`。这一推导机制的精确边界如下：

1. **推断顺序无关源码顺序**：同级实参既可以写在包之前，也可以写在包之后；类型推断的先后顺序绝不改变 runtime 求值顺序。
2. **统一准备计划防重复求值**：预检查阶段产生的实参代码直接进入统一调用准备计划，runtime 只执行一次；若前面的包提前返回，后续 producer 不会执行。阶段实参（`comptime`）不参与这轮 runtime 预检查，仍按原有阶段规则检查与交付。
3. **关联类型投影延迟求解**：若某输入域是 `T.as(Source).Element` 这样的关联类型投影，相关等式可等待同次调用中的后续实参先确定主体类型 `T`；取得 `T` 后，参数与返回域再按与普通调用一致的关联类型视图检查。候选完成时必须解决所有关联类型义务，绝不能仅凭一个 `Element` 类型去反推某个不唯一的主体类型 `T`。
4. **拥有型同级实参的资源规则**：拥有型（非 `Copy`）同级实参进入准备计划后遵循标准移动与清理规则——在包提前退出之前已经初始化的值恰好清理一次，尚未执行的 producer 不会创建资源。
5. **`defer` 返回域与结果提示冲突回退**：当 `callee` 返回域仍为 `defer` 时，返回域不参与此步上下文推导，而包内已具备独立类型（如 `bool`）的字段仍可用于推断；整个过程绝不调用依赖未知实参的类型计算，也不会把 `callee` 内部的值绑定索引错当作调用方的类型证据。默认子句、trait 约束与各实参阶段在子句完成后继续检查。当初步参数上下文推导与外围预期结果类型发生冲突时，编译器可在不重复执行源码的前提下撤销结果提示并重建候选——这只是为了获得准确诊断或正确处理 `Never` 包，而**不是**接受类型不匹配：能正常完成的调用最终仍必须满足外围结果类型；必然退出的 `Never` 包不要求交付 `callee` 结果，但后续实参的类型与 trait 义务仍必须全部检查，不能借不可达性绕过声明契约。

#### 显式子句、冻结包读取、阶段标记保留与单未定收集入口

显式类型子句及其默认子句同样先为普通开放调用中的计算型展开包建立上下文：

~~~flurry
typealias Byte = u8;
comptime fn Select(flag: bool, T: Type) -> Type { T }

fn first(comptime flag: bool, a: T, b: U) -> defer Select(flag, T)
    where T, .U: Type = T
{
    a
}

fn use_packet() -> Byte {
    first<Byte>(true, ...do { (1, 2) })
}
~~~

在 `use_packet` 中，默认子句 `U` 取 `T` 即 `Byte`，因此包内 `1` 和 `2` 均按 `Byte` 检查。关于多包与阶段边界：

- 包中的 runtime producer 仍按源码顺序执行一次；若包提前返回，`callee` 不执行。
- 当单个 `comptime` 包同时供应多个 staged 输入时，类型形成从**同一份已冻结包值**读取各元素，不会为每个字段单独重复求值临时绑定。
- 包含 runtime 调用的包不能借由混合展开来供应 `comptime` 参数。
- 即使排在后面的依赖输入域尚待形成，固定参数的阶段标记依然被严格保留——**“类型尚未知”不等于 “runtime”**：

~~~flurry
comptime fn Select(flag: bool, T: Type) -> Type { T }
fn produce() -> bool { true }

fn identity(comptime flag: bool, comptime T: Type,
            value: defer Select(flag, T)) -> defer Select(flag, T) {
    value
}

fn separate_packets() -> bool {
    identity(...do { (true, bool) }, ...do { (produce(),) })
}
~~~

上例中，第一个包在编译期供应阶段依赖 `(true, bool)`，第二个包随后在 runtime 执行 `produce()`。此外：

1. **部分结构上下文独立传递**：阶段检查与包内部分结构上下文分别传递——同一个包中某个尚未确定类型的元素域，不会抹去同包内其他元素或同次调用其他包的已知上下文（已知 `u8` 字段仍按 `u8` 检查，未知字段继续推断，`do` 与条件分支完整沿用该上下文）。
2. **保留 `Tuple` 的 normal-form 身份**：绑定语言定义的 `Tuple` 时，调用准备按其通用协议描述识别字段与生产者，并严格保留原 normal-form 类型身份，绝不因为另一个不透明类型在底层内存上形似元组就擅自解构它。
3. **基于宽度证据的唯一未定收集入口路由**：当收集域尚待推导时，如果签名中**仅有一个**未确定的收集入口，且所有展开包都具备静态宽度证据，则扣除固定锚点及其他已知入口后，剩余位置唯一归属该收集入口：

~~~flurry
fn collect(comptime flag: bool, ...items: Args, tail: bool) -> Args where Args {
    items
}

fn forward(comptime flag: bool) -> Tuple<bool, bool> {
    collect(flag, ...do { (true, false) }, true)
}
~~~

这里 `flag` 与 `tail` 是固定锚点，展开包中的两个字段构成 `Args` 的收集值。需要注意：

- 宽度证据**只用于确定路由**，实际展开出的包字段仍须参与泛型类型推导及最终域检查；绝不能靠猜测分区来替代正式路由。存在多个未确定入口或缺少包宽度证据的情况仍需进一步协议支持。
- 即使被调函数返回 `bool` 而非 `Args`，正常完成的展开包仍可独立提供整个收集域的类型证据。
- 必定提前退出的 producer 类型为 `Never`，没有完成字段类型；此时必须从其他输入或外围结果上下文取得收集域证据，不能借助不可达的尾部表达式虚构类型。后续实参为前方提供静态类型证据，绝不意味着提前执行该后续实参。

#### 已知 tuple 域收集入口与具名实参穿插

已知 tuple 域的收集入口与普通锚点共用同一条展开路径。收集到同一个变参入口的元素甚至可以被具名实参隔开；运行时求值次序依然严格按源码排列，而**不是**按最终归属的形参分组重排：

~~~flurry
fn first() -> bool { true }
fn last() -> bool { false }
fn bias() -> bool { true }

fn choose(comptime flag: bool, ...items: Tuple<bool, bool>, .bias: bool = false) -> bool {
    let (a, b) = items;
    inline if flag { a and bias } else { b }
}

fn forward(comptime flag: bool) -> bool {
    choose(flag, ...do { (first(),) }, .bias = bias(), ...do { (last(),) })
}
~~~

在 `forward` 中，运行时严格按 `first()` → `bias()` → `last()` 的源码顺序依次求值，再进入 `choose`，每个 producer 恰好执行一次。边界规则如下：

- 若第二个展开包提前返回，先前已经完成的 `first()` 与 `bias()` 保持原有资源清理责任，后续输入与 `choose` 不执行；即便如此，所有字段数量、类型与阶段要求仍须通过静态检查。
- 当通过 `.items = value` 显式供应完整收集值时，路由先保留整个 `items` 入口，再将位置包分配给其余锚点。
- 尾随 `post do` 的 callback 锚点同样先行保留，不占用收集包的字段。

#### 属性包目标域依赖显式 `comptime` 输入

属性包的目标记录域（record domain）可以依赖同次调用中显式供应的 `comptime` 输入：

~~~flurry
comptime fn schema(...properties: T) -> T where T {
    properties
}

const SAMPLE = schema { flag: true };
typealias Options = SAMPLE'type;

fn collect(comptime T: Type, ...properties: defer T) -> defer T {
    properties
}

fn use_properties() -> bool {
    let result = collect { Options, flag: true };
    result.flag
}
~~~

此处先由 `Options` 形成 `properties` 的目标域，再逐字段检查属性包 `flag: true`；字段类型错误、缺失必需字段，或目标域并非合法 record 类型都会被拒绝。进一步地：

- 带显式类型子句实例化的开放调用同样完整支持属性包与 `post do`，照常检查子句约束与各输入阶段，不要求先把开放函数降级成普通函数值。
- 属性入口选择使用显式子句及其默认子句**完成之后**的域——例如签名声明了两个变参入口 `T` 与 `U`，调用指定 `T` 为 tuple、`U` 为 record 时，属性包唯一路由进入 `U`。该实例化结果贯穿展开准备与最终调用，绝不重复计算类型子句；若两个入口实例化后同为 record 或同为 tuple，默认属性协议无法选出唯一入口并报告歧义。

#### 协议行为总则

无论采用内置默认协议还是用户通过 trait 定制的 elaboration 协议，都必须遵守两条总则：

1. **禁止篡改普通实参语义**：协议绝不能隐式重排、重复求值或静默吞掉其他实参，也不能把普通参数的求值悄悄变成可任意重复执行的源码宏替换。确实需要保留未求值代码时，必须显式使用 `quote` 或 `lambda` 参数角色。
2. **产物须经完整契约复核**：协议生成的结果必须满足目标位置的阶段、类型、资源责任与行为契约。名称查找与源码分析可以在编译期完成，但协议产出的 runtime 副作用表达式仍必须纳入统一调用计划并恰好执行一次。

### Catch

`catch` 参数用于在效应处理接口中绑定 continuation，其类型为 `builtin.Continuation`。它与普通 `lambda` 参数属于完全不同的参数角色：continuation 的捕获、恢复与丢弃合法性依赖于专门的内建操作与效应契约，绝不能套用普通闭包规则去推断任意复制、多次恢复或直接销毁都是安全的。

接口声明中可直接看到 `catch` 绑定角色：

~~~flurry
trait OperationHandler {
    fn handle(*self, value: u32, catch continuation: builtin.Continuation) -> u32;
}
~~~

需要明确当前规范与实现边界：

- 当前实现已在 HIR 中保留 `catch` 参数的独立角色；由于函数签名的 continuation 绑定尚未接通，elaboration 阶段目前会明确拒绝该绑定，而**不会**将其错误降级为可用普通实参调用的常规参数。
- 在上述接口声明中，`value` 是普通输入参数，`continuation` 由对应效应处理入口自动绑定。该声明并未赋予用户普通构造器、普通函数调用方法或任意多次恢复的许可。错误与效应的处理能力由 trait 协议配合 elaboration 接入；完整的恢复关系与线性／多恢复契约见[handler 契约](../type/handlers.md)。

下表对比 `lambda`、`quote` 与 `catch` 三种面向代码或控制流的参数角色，明确它们各自不可混用的语义边界：

| 维度 | `lambda` 参数 | `quote` 参数 | `catch` 参数 |
|---|---|---|---|
| 目标语义对象 | 可调用函数值或捕获闭包 | 未求值代码片段或 contextual 绑定 | `builtin.Continuation` 续体句柄 |
| 供应来源 | 调用点显式传入、简写 `tactic lambda` 或 `post do` | 调用点代码表达式或 `implicit quote` 上下文 | 仅由对应效应处理入口绑定，禁止按普通实参手动构造 |
| 调用／恢复能力 | 依闭包环境与资源契约调用 0、1 或多次 | 按 `quote fn` / CMTT 阶段规则展开接入 | 严格受效应与 handler 契约约束（一次／多次／丢弃均须明示） |
| 能否用普通闭包或 `_0` 占位符替代 | 支持 | 不适用（按代码而非闭包处理） | **禁止**（二者不是同一种角色） |

因此，试图将带有 `catch` 参数的签名当作普通回调接口、由调用点直接传入匿名闭包或普通参数，属于非法的角色错配：

~~~flurry
-- 拒绝：catch continuation 不是普通实参位置，
-- 不能降级为由调用点传入普通闭包或数值的参数。
fn invalid_direct_catch(value: u32, catch k: builtin.Continuation) -> u32 {
    value
}
~~~

在当前前端中，这类未接通 continuation 绑定的函数签名在 elaboration 阶段就会被明确拦截，从而防止 `catch` 被错误解释成常规位置参数。

## 常见示例

### 一个标记，同时服务两种调用写法

带有 `lambda` 标记的参数同时支持 `tactic lambda` 占位符简写与尾随 `post do` 写法：

~~~flurry
fn compare_pair(first: u32, second: u32, lambda compare: fn(u32, u32) -> bool) -> bool {
    compare(first, second)
}

test {
    let ordered = compare_pair(2, 3, _0 < _1);
    let same_first = compare_pair(2, 3, _0 == _0);
    let explicit = compare_pair(2, 3) do |first, second| first < second;
    println("{} {} {}", ordered, same_first, explicit);
}
~~~

输出 `true true true`。三个调用的细节对比如下：

1. `compare_pair(2, 3, _0 < _1)` 利用 `lambda` 标记启用 `tactic lambda`，生成二元闭包 `|_0, _1| _0 < _1`。
2. `compare_pair(2, 3, _0 == _0)` 依然根据目标签名 `fn(u32, u32) -> bool` 生成二元闭包，仅仅是未使用 `_1`，参数个数并未缩减为 1。
3. `compare_pair(2, 3) do |first, second| first < second` 由 `post do` 路由命中带 `lambda` 标记的 `compare`。

### 标记可以位于最后一个锚定参数之前

`lambda` 标记不必排在参数列表末尾，依然能被 `post do` 优先路由：

~~~flurry
fn inspect_with(lambda inspect: fn(u32) -> bool, value: u32, .fallback: bool = false) -> bool {
    if value == 0 {
        fallback
    } else {
        inspect(value)
    }
}

test {
    let accepted = inspect_with(7) do |value| value < 10;
    let absent = inspect_with(0, .fallback = true) do |value| value < 10;
    println("{} {}", accepted, absent);
}
~~~

输出 `true true`。两次调用中，`post do` 均优先接入首位的 `lambda inspect`，位置实参供应 `value`，可选具名实参 `.fallback = true` 覆盖默认值。第二次调用进入 `value == 0` 分支直接返回 `fallback`，根本没有调用 `inspect` 的主体——这再次印证闭包的构造（在实参准备期）与调用（在函数主体内）是两个独立时刻。

### 没有标记时仍可使用显式 lambda

缺少 `lambda` 标记的普通高阶参数仍接受显式闭包，且作为最后一个锚定参数时仍可接收 `post do` 路由：

~~~flurry
fn apply_plain(value: u32, action: fn(u32) -> u32) -> u32 {
    action(value)
}

test {
    let first = apply_plain(5, |value| value + 1);
    let second = apply_plain(5) do |value| value + 2;
    println("{} {}", first, second);
}
~~~

输出 `6 7`。在第二次调用中，签名里没有 `lambda` 标记，`post do` 按回退规则接到最后一个锚定参数 `action`。

然而，由于 `action` 没有 `lambda` 标记，试图在该位置使用 `tactic lambda` 会被拒绝：

~~~flurry
-- 拒绝：apply_plain 的 action 没有 lambda 标记，不能启用 tactic lambda。
fn invalid_tactic() -> u32 {
    apply_plain(5, _0 + 1)
}
~~~

### 显式覆盖 implicit 供应

调用点可以使用具名实参直接为 `implicit` 参数提供值，从而跳过自动协议供应：

~~~flurry
fn shifted(value: u32, implicit bias: u32) -> u32 {
    value + bias
}

test {
    println("{}", shifted(5, .bias = 3));
}
~~~

输出 `8`。本次调用显式供应了 `bias`，无需为 `u32` 运行自动供应协议。若省略 `.bias`，调用点则必须具备合法且唯一可确定的供应依据；仅仅在局部作用域里定义一个同名变量 `let bias: u32 = 3;` 并不会自动满足 `implicit bias`。

以下独立反例明确了 `implicit` 不会退化为同名局部变量查找，也不会从位置参数包中悄悄补位：

~~~flurry
-- 拒绝：局部绑定 bias 与参数同名，但不会自动供应 implicit bias。
fn invalid_lexical_fallback() -> u32 {
    let bias: u32 = 3;
    shifted(5)
}
~~~

~~~flurry
-- 拒绝：位置参数包不会占用 implicit 槽位，缺少 .bias 依然报错。
fn invalid_packet_for_implicit() -> u32 {
    shifted(...do { (5, 3) })
}
~~~

这两类调用都在 elaboration 阶段被明确拒绝，从而保证 `implicit` 输入来源始终清晰、确定、可追溯。

### 转发隐式输入与规定输入阶段

`implicit` 可以与 `comptime` 叠加，用来传递必须编译期就绪的隐式配置：

~~~flurry
fn choose_mode(first: u32, second: u32, implicit comptime use_first: bool) -> u32 {
    inline if use_first {
        first
    } else {
        second
    }
}

fn selected(first: u32, second: u32, implicit comptime use_first: bool) -> u32 {
    choose_mode(first, second, .use_first = use_first)
}

test {
    println("{}", selected(4, 9, .use_first = false));
}
~~~

输出 `9`。`selected` 将自己已经取得的 `comptime` 输入显式转发给 `choose_mode`，这一层不会重新触发缺省协议供应。由于形参带有 `comptime` 阶段限定，`use_first` 在编译期即决定 `inline if` 的实例化分支，绝不能把 runtime 才确定的 `bool` 传入该位置——自动供应机制改变的是“由谁供应”，而绝不会放宽或改变目标位置要求的阶段。

### 重复占位符不重复外部计算

在 `tactic lambda` 中多次使用同一下标占位符，只会多次读取闭包自身的参数，而不会重新执行外部调用实参：

~~~flurry
fn produce() -> u32 {
    println("produce");
    6
}

fn apply(value: u32, lambda action: fn(u32) -> u32) -> u32 {
    action(value)
}

test {
    println("{}", apply(produce(), _0 + _0));
}
~~~

输出依次为 `produce`、`12`。`produce()` 在调用 `apply` 准备第一个实参时恰好执行一次并得到 `6`，闭包主体 `_0 + _0` 两次读取的是已传入的 `u32` 参数（`Copy` 类型）。

相对地，如果目标参数是非 `Copy` 的移动语义类型，重复按值消耗同一下标占位符会被资源检查拒绝：

~~~flurry
-- 拒绝：Token 为非 Copy 资源，不能在同一 tactic lambda 中两次按值移走 _0。
struct Token { id: u32 }

fn consume_pair(a: Token, b: Token) -> u32 {
    a.id + b.id
}

fn apply_token(tok: Token, lambda action: fn(Token) -> u32) -> u32 {
    action(tok)
}

fn invalid_double_move(tok: Token) -> u32 {
    apply_token(tok, consume_pair(_0, _0))
}
~~~

### 嵌套 tactic lambda 各有自己的参数

接续上面的 `apply` 函数，观察嵌套 `lambda` 标记位置建立的独立占位符边界：

~~~flurry
test {
    let result = apply(3, apply(_0, _0 + _0));
    println("{}", result);
}
~~~

输出 `6`。边界归属关系严格如下：

- 外层 `apply` 的第二个实参位置带有 `lambda` 标记，建立外层占位符边界（绑定外层参数 `outer = 3`）。
- 内层 `apply` 的第一个实参 `_0` 位于普通实参位置，继承外层边界，因此引用 `outer`。
- 内层 `apply` 的第二个实参 `_0 + _0` 位于内层 `lambda` 标记位置，建立全新的内层边界（绑定内层参数 `inner`），其中两次 `_0` 均引用 `inner`。

上述嵌套写法的精确绑定语义完全等价于下面使用显式具名参数的独立测试：

~~~flurry
test {
    let result = apply(3, |outer| apply(outer, |inner| inner + inner));
    println("{}", result);
}
~~~

如果内层闭包主体需要同时引用外层参数与内层参数（例如 `outer + inner`），就必须写出具名闭包 `|outer| ... |inner| outer + inner`，并让回调类型（如 `%c fn(...)`）保留真实捕获环境。下标占位符专门用于单层简写，不承担跨边界词法查找的职责。

### 目标参数表决定合法下标

接续前文的 `compare_pair`，以下独立代码演示越界占位符被拒绝的情形：

~~~flurry
-- 拒绝：compare 签名为 fn(u32, u32) -> bool，合法下标仅为 _0 与 _1。
fn invalid_index() -> bool {
    compare_pair(2, 3, _2 == 0)
}
~~~

`compare` 的目标签名只有两个参数，合法下标仅限 `0` 和 `1`。编译器绝不会因为表达式里出现了 `_2` 就擅自把目标签名扩充为三元函数，也不会因为 `_0`、`_1` 未出现就把它们从参数表中移除。

### 开放签名中 `post do`、歧义与 `implicit` 覆盖的拒绝边界

以下独立示例集中展示了参数 elaboration 在开放签名、多 `lambda` 标记及 `implicit` 位置上的明确拒绝边界：

~~~flurry
-- 拒绝：签名中存在两个 lambda 标记参数，post do 无法唯一确定接入目标。
fn ambiguous_two(
    lambda first: fn(u32) -> u32,
    lambda second: fn(u32) -> u32,
    value: u32,
) -> u32 {
    second(first(value))
}

fn invalid_ambiguous_post_do() -> u32 {
    ambiguous_two(|x| x + 1, 10) do |x| x * 2
}
~~~

~~~flurry
-- 拒绝：唯一 lambda 目标已在位置实参中供应，后置 post do 构成重复供应。
fn apply_once(value: u32, lambda action: fn(u32) -> u32) -> u32 {
    action(value)
}

fn invalid_duplicate_supply() -> u32 {
    apply_once(5, _0 + 1) do |x| x + 2
}
~~~

~~~flurry
-- 拒绝：花括号中的冒号属性 bias: 3 属于属性包字段，不能供应 implicit 槽位。
fn shifted_with_props(value: u32, implicit bias: u32) -> u32 {
    value + bias
}

fn invalid_prop_for_implicit() -> u32 {
    shifted_with_props { 5, bias: 3 }
}
~~~

~~~flurry
-- 拒绝：runtime 变量不能通过显式具名供应传入 implicit comptime 位置。
fn mode_pick(a: u32, b: u32, implicit comptime use_a: bool) -> u32 {
    inline if use_a { a } else { b }
}

fn invalid_runtime_to_implicit_comptime(flag: bool) -> u32 {
    mode_pick(1, 2, .use_a = flag)
}
~~~

这些拒绝例共同体现了一条核心原则：elaboration 负责消除合理的语法冗余，却绝不在存在歧义、重复供应、协议角色错配或阶段越界时做隐式猜测。

## 与 Rust / Zig / C / C++ 的关键差异

不同语言对回调简写、隐式参数传递与调用点语法接入的设计取舍各不相同：

| 机制维度 | Flurry | Rust | C++ | C / Zig |
|---|---|---|---|---|
| 回调与简写闭包 | `lambda` 参数角色在调用点提供 `post do` 优先路由与 `tactic lambda`（`_0`、`_1`）单层占位符边界 | 仅有显式 `\|args\| body` 闭包语法，无参数级 `lambda` 占位符边界 | 仅有显式 `[captures](args) { ... }` lambda 语法 | C 显式传递函数指针；Zig 显式传递函数或通过 `comptime` 组织静态接口 |
| 参数协议扩展 | `implicit`、变参收集与属性收集通过 trait 定制 elaboration，并受统一的源码求值次序与阶段边界约束 | 无通用调用点参数 elaboration 协议（主要依赖宏展开） | 无同名调用点参数协议（依赖默认实参与模板特化） | 无同名参数 elaboration 协议 |
| 隐式供应边界 | 明确区分确定性协议供应与显式 `.name = expr` 覆盖，拒绝按词法作用域随意抓取同名／同类型变量 | 不适用 | 不适用 | 不适用 |

参考规范：[Rust closure](https://doc.rust-lang.org/reference/types/closure.html)、[C++ lambda](https://eel.is/c++draft/expr.prim.lambda)、[Zig functions](https://ziglang.org/documentation/master/#Functions)。

## 运行时实现设计引导

参数 elaboration 是一项纯粹的**前端与中端编译期规约**：

1. **零运行时协议分发**：elaboration 的最终产物必须是普通函数调用、标准闭包构造或受类型与卫生性检查的代码接入。运行时绝不遍历任何参数 trait 的候选列表，也不在运行时动态决定源码表达式应当如何解析或路由。
2. **协议产物的统一准备计划**：当 `implicit` 供应协议或属性收集协议生成了一个或多个 runtime 表达式时，编译器必须将它们纳入该调用的缺省／显式输入准备计划：
   - 显式书写的实参（含显式 `.name = expr`、`post do` 与属性包字段）始终排在前面，按源码顺序各求值一次；
   - 由协议自动生成的 `implicit` runtime 输入与缺失的 `optional` 默认值排在显式输入之后，严格按照形参声明依赖顺序求值。
3. **统一的失败与清理路径**：无论是显式输入、`implicit` 协议生成的 runtime 供应表达式，还是变参收集器中的某个字段生产表达式发生提前返回、错误传播或资源交付失败，都沿普通调用准备路径释放此前已经初始化的临时值，绝不泄漏，也绝不重复销毁。

下表总结了各参数角色在 elaboration 结束后的运行时目标表示：

| 源语法角色 | Elaboration 产出物 | 运行时开销特征 |
|---|---|---|
| `post do` 路由 | 绑定至唯一目标形参的普通闭包、函数值或代码输入 | 与直接在目标位置书写实参完全一致 |
| `tactic lambda`（`_0`, `_1`） | 按目标完整签名构造的匿名闭包（绑定替换，不复制外部实参） | 与等价显式 `\|p0, p1\| ...` 闭包完全一致 |
| 显式 `.name = expr` 覆盖 `implicit` | 普通源码顺序准备步骤 | 与常规具名实参完全一致 |
| 协议供应的 `implicit` | 编入缺省输入计划的编译期常量或 runtime 表达式 | 仅保留生成表达式本身的求值成本，无协议查找开销 |
| `...items` 元组／属性包收集 | 按源码顺序求值各 producer 后组装而成的目标收集值 | 无隐式重排或二次求值；就地构造优化不改变清理语义 |

## 编译器实现引导

### 标准六步 Elaboration 管线

编译器对每一次函数调用的参数 elaboration 应当按以下六个阶段有序推进：

1. **读取粗 HIR 参数角色**：从已定位被调定义的粗 HIR 签名读取每个形参的参数角色（`lambda`、`implicit`、`quote`、`catch`、可选默认值、变参／属性收集入口）及阶段标记，此时**不先要求**调用点传入的 lambda 主体已经完成类型检查。
2. **建立实参归属与路由**：完成位置实参、具名实参、展开包、属性包与尾随 `post do` 的归属映射；唯一确定 `post do` 的接入目标，并立即拒绝目标缺失、多目标歧义与重复供应。
3. **建立占位符作用域与完整参数表**：对每个带有 `lambda` 标记且出现占位符的位置建立独立的占位符作用域，并严格依据目标签名建立完整的闭包参数表。
4. **绑定解析与嵌套边界隔离**：对 `tactic lambda` 主体执行绑定解析；任何越界占位符立即报错，嵌套的 `lambda` 标记实参与显式 `|...| ...` lambda 各自建立新作用域并隔离外层占位符。
5. **在候选事务环境中运行参数协议**：在当前候选自己的替换事务环境里运行 `implicit`、变参收集或拓展属性收集协议，检查其产物类型、阶段与依赖关系；一旦协议失败，**原子回退**该候选的全部暂存状态，不得留下半份参数绑定。
6. **完成阶段、类型与验证检查**：汇总所有准备步骤，完成阶段隔离检查、类型求解与程序验证检查，最终形成统一的调用执行计划。

### 复杂度、递归预算与交付记录不变量

在实现上述管线时，必须守住以下四项核心工程不变量：

1. **占位符线性变换**：`tactic lambda` 的占位符替换只重写绑定引用（将 `_k` 指向第 `k` 个合成形参），**绝不复制外部实参语法树**。单次源码遍历即可完成边界登记与占位符绑定，时间复杂度为 `O(s)`（`s` 为该实参表达式的 AST/HIR 节点数）；后续类型推断与参数协议执行的成本另行计入。
2. **递归预算与确定性诊断**：参数协议递归或实例化展开循环必须设置明确的资源／深度预算，并在超限时输出完整的来源链诊断。预算耗尽必须作为明确错误报告，**绝不能**静默视作成功供应，也不能误报为“某个 trait 实现不存在”；失败后不得遗留半份参数绑定或污染外层候选环境。
3. **统一交付记录（Delivery Record）**：参数协议与普通调用应当共用同一结构的交付记录，每条记录至少包含以下字段：

| 字段 | 含义 | 核对要点 |
|---|---|---|
| 目标参数身份 | 对应的唯一形参 ID | 禁止重复交付同一参数或越界交付 |
| 代码／值类别 | 区分已求值数据与未求值代码描述（`quote`） | 禁止把代码描述错认成已求值实参 |
| 输入阶段 | `comptime` / `runtime` / `quote` | 禁止把 runtime 供应悄悄提升到 `comptime` |
| runtime 求值位置 | 在统一调用准备计划中的源码顺序槽位 | 确保显式输入按源码顺序求值一次，缺省输入按依赖顺序求值 |
| 结果类型 | 协议产物的完整语义类型 | 必须与目标形参域（含已替换子句与关联类型）一致 |
| 资源责任 | `Copy`、移动所有权或借用／观察义务 | 纳入调用准备区的初始化追踪与异常退出清理边 |

4. **接收端强制二次核对**：外层调用准备在接收任何参数协议产物时，必须重新核对上述交付记录。任何将代码描述错认成已求值实参、或将 runtime 供应提升至 `comptime` 的企图，都必须作为阶段错误明确拒绝。

### 收集入口内部的逐元素预推导与部分收集域

在泛型与开放调用中，收集入口（`...items`）内部已经具备确定类型的元素同样可以立即为本次调用提供类型推导依据，而**不必等待**整个收集值全部拼装完成：

~~~flurry
typealias Byte = u8;
fn seed() -> Byte { 9 }

fn accept(comptime flag: bool, ...items: Tuple<T, T>) -> bool where T {
    true
}

fn forward(comptime flag: bool) -> bool {
    accept(flag, seed(), ...do { (7,) })
}
~~~

在 `forward` 中：

- `seed()` 具有明确返回类型 `Byte`，立即将泛型参数 `T` 约束为 `Byte`，于是计算型展开包中的字面量 `7` 直接按 `Byte` 检查而非退回默认整数类型。
- 即使把展开包 `...do { (7,) }` 写在 `seed()` 之前，编译器依然可以在收集入口内部利用 `seed()` 的类型依据为前方的 `7` 提供 `Byte` 上下文。
- 预推导阶段已经完成检查的实参结果会原样保留进统一调用准备计划，runtime 依然**只求值一次**且严格按源码书写顺序执行；如果排在前面的包提前返回，排在后面的 `seed()` 绝不会执行。
- 这种“部分收集域”状态只短暂存在于当前类型推导候选中，绝不能把含有未解推断变量的部分收集域写入完成后的 IR。

反序写法同样成立，且严格保持源码运行顺序：

~~~flurry
fn forward_reversed(comptime flag: bool) -> bool {
    -- 类型检查阶段可先利用后面的 seed() 确定 T = Byte，从而按 Byte 检查 7；
    -- 运行时仍严格先求值 do { (7,) }，再求值 seed()。
    accept(flag, ...do { (7,) }, seed())
}
~~~

### 收集值字段证据向未标注闭包与关联类型的传递

收集入口内部逐项积累的类型证据，还会进一步传递到最终泛型调用推导，使**展开包形成的字段绑定**与**显式局部绑定**都能约束同一个收集值里的未标注闭包：

1. **直接泛型参数传递**：例如目标收集域为 `...items: Tuple<T, fn(T) -> U>`，当第一个字段已经确定为 `bool` 且外围调用结果要求 `U = bool` 时，第二个字段的未标注闭包 `|value| not value` 会直接获得 `fn(bool) -> bool` 上下文并完成检查。开放定义检查与实际实例化调用采用完全一致的字段证据规则；若第二个字段被改写成返回整数的闭包，两者都会稳定拒绝。
2. **闭包体反向推导 `U`**：如果 `U` 不受外围结果类型约束，只要闭包参数域已经由前面的收集字段确定为 `T`，编译器就可以在获得参数上下文之后检查闭包体，并由闭包体自然推导出 `U`。
3. **关联类型投影化简**：如果闭包参数域写作 `T.as(Source).Element`，则收集元素确定主体类型 `T` 后，编译器先依据当前作用域已成立的 `Source` trait 实现化简关联类型 `Element`，再用化简后的具体类型去检查闭包体。若缺少对应 trait 实现，或化简后的参数域不支持闭包体内的操作，则直接报错拒绝。

下面给出关联类型投影在收集值中传递上下文的典型模式与拒绝边界：

~~~flurry
trait Source {
    assoc Element: Type;
    fn read(self) -> Self.Element;
}

struct FlagSource {
    bit: bool,
}

impl Source for FlagSource {
    assoc Element: Type = bool;
    fn read(self) -> bool { self.bit }
}

fn pipe(...items: Tuple<T, fn(T.as(Source).Element) -> U>) -> U
where T, U, requires T :- Source
{
    let (src, transform) = items;
    transform(src.read())
}

fn run_pipe() -> bool {
    -- 第一个收集元素 FlagSource { bit: true } 确定 T = FlagSource；
    -- 随后化简 FlagSource.as(Source).Element = bool，
    -- 未标注闭包 |elem| not elem 获得 elem: bool 上下文并推导出 U = bool。
    pipe(FlagSource { bit: true }, |elem| not elem)
}
~~~

相反，若仅凭闭包参数类型 `bool` 却没有任何输入确定主体 `T`，编译器绝不会从 `Element = bool` 反向猜测一个不唯一的 `T`；若 `T` 未实现 `Source`，或闭包体对 `Element` 执行非法操作，均静态拒绝。

### 普通泛型调用的逐元素收集推导

普通泛型调用（非开放函数）同样支持对收集值逐元素迭代推导，不要求调用者先把各个生产表达式拆出来写成局部变量：

~~~flurry
fn seed() -> bool { false }

fn apply(...items: Tuple<T, fn(T) -> U>) -> U where T, U {
    let (value, action) = items;
    action(value)
}

fn run() -> bool {
    apply(seed(), |value| not value)
}
~~~

其内部工作流程如下：

1. 先检查已知类型的元素 `seed()`，将其结果域 `bool` 写入候选约束并保留已检查结果，随即用新约束重新推导其余尚未完成的收集元素（使 `|value| not value` 获得 `value: bool` 上下文，并由 `not value` 推导出 `U = bool`）。
2. **延后数字默认类型**：数字字面量的默认类型（如 `i32`）只在所有独立类型证据都已用尽后才回退选择。因此对于 `(7, seed_byte())`（其中 `seed_byte()` 返回 `u8`），`seed_byte()` 先确定 `T = u8`，随后 `7` 按 `u8` 检查。
3. **零重复求值与源码次序**：从预推导、依赖参数准备到最终调用之间，直接传递已经检查好的实参节点，绝不重复执行生产表达式。当具名实参穿插在收集元素之间时，runtime 仍严格按调用源码顺序求值；某个元素提前退出只阻止后续元素与被调函数运行，绝不免除其余字段的静态类型与契约检查。

### 属性收集的逐字段推导与双阶段一致性

属性收集（record 域变参）遵循与元组收集平行的逐字段推导规则：

- 在目标记录域包含 `value: T` 与 `callback: fn(T) -> U` 时，属性字段 `value: seed()` 先提供 `T` 的类型证据，再为同一属性包中的 `callback: |v| ...` 未标注闭包提供参数上下文。
- 字段名字仍严格按照记录域校验，绝不会因为采用了逐字段推导就把属性包当成按位置匹配的元组。
- 尽管类型检查可以先从排在后面的字段取得类型证据，但所有字段的生产表达式在运行时仍严格按调用源码书写顺序依次求值；任一字段提前退出都会阻止后续字段生产表达式及被调函数运行。
- 这条逐字段推导与准备路径同时适用于 **runtime 调用**与 **`comptime` invocation**。

下面的示例展示了属性收集中的跨字段上下文推导与源码求值次序隔离：

~~~flurry
struct HookProps where T, U {
    value: T,
    callback: fn(T) -> U,
}

fn invoke_hook(...props: HookProps<T, U>) -> U where T, U {
    props.callback(props.value)
}

fn run_hook() -> bool {
    -- 即使 callback 写在 value 之前，value: seed() 仍先提供 T = bool 证据，
    -- 使未标注闭包 |v| not v 按 fn(bool) -> bool 检查；
    -- 运行时仍按源码顺序先构造闭包，再求值 seed()。
    invoke_hook { callback: |v| not v, value: seed() }
}
~~~

若调用方尝试以位置元组的方式传入属性收集字段，或拼错记录字段名，编译器均直接拒绝，绝不把记录属性包静默按位置对齐。

### 开放函数冒号属性、依赖扫描与显式泛型实参分流

对于开放函数（含尚未供应的 `comptime` 参数）上的花括号属性调用与混合收集入口，编译器在前置依赖扫描与定义侧检查阶段遵循以下精确规则：

1. **先按收集入口路由，再做定义侧调用检查**：开放函数调用中的冒号属性（`prop: expr`）先按收集入口完成路由，再进入定义侧调用检查。
2. **依赖扫描区分属性名与具名形参**：前置依赖扫描严格区分冒号属性名 `prop: expr` 与具名形参 `.param = expr`，并准确登记需要转发到被调函数 `comptime` 参数的绑定依赖。
3. **无须执行 producer 即可确定唯一属性入口**：只要签名中仅有一个属性收集入口，或者可由已形成的 tuple／record 域唯一区分出属性收集入口，依赖扫描与路由就无需执行任何 producer 表达式。当位置收集入口与属性收集入口并存时，前置依赖扫描与正式调用检查采用完全同一套入口选择规则；若存在多个仍可能接收属性的入口，则明确保持歧义状态，绝不按形参声明先后任意挑一个。
4. **保护未就绪的 `defer` 返回域**：若开放函数的返回域仍依赖未知的 `comptime` 输入，编译器必须保留该延迟依赖，绝不能为了推导出属性包中某个未标注闭包的参数类型而强行提前求值返回域计算。runtime 属性字段仍逐项提供候选类型证据，待实际实例化时再取得完成后的完整签名。
5. **混合收集域由显式泛型实参分流**：当混合收集入口的域依赖泛型参数时（例如位置入口域为 `T`、属性入口域为 `U`），若调用点给出了显式泛型实参——例如 `apply<Tuple<bool, bool>, Options> { ... }`——编译器先在本次调用的类型替换范围内应用该组显式实参，再据此准确区分 tuple 入口与 record 属性入口。
6. **前置依赖扫描的阶段隔离**：前置依赖扫描绝不为了入口分类而提前执行类型实参计算；即便收集入口在依赖扫描时因泛型尚未分类而暂未定型，位于收集区之前和之后的固定锚点参数依然能够提供确定、完整的 `comptime` 转发依赖。显式调用的阶段检查始终保持不变：普通 runtime 绑定绝不能越阶段供应给 `comptime` 锚点。

下表汇总混合收集入口在开放函数与显式泛型调用中的分流决策矩阵：

| 入口域形态 | 显式泛型实参状态 | 路由结果 | 依赖扫描行为 |
|---|---|---|---|
| 单个属性收集入口 | 无须额外区分 | 唯一路由至该入口 | 不执行 producer，登记固定锚点的 `comptime` 转发依赖 |
| 一个 tuple 域 + 一个 record 域 | 已知或由显式 `<Tuple<...>, Options>` 替换后确定 | 位置参数入 tuple 入口，冒号属性入 record 入口 | 在本次替换范围内分类，不跨调用泄漏 |
| 两个入口替换后同为 record 或同为 tuple | 即使已完成替换仍无法唯一区分 | 明确报告默认属性协议歧义 | 不按声明先后任意挑选其一 |
| 两个未定型泛型入口且无显式实参 | 尚待后续协议或证据 | 保持候选歧义，不提前求值未就绪计算 | 仍准确扫描收集区前后的固定 `comptime` 锚点依赖 |

借助上述分层规则，开放函数定义检查、显式泛型调用、参数包展开与属性收集得以在统一的前端 elaboration 管线内保持完全一致的静态语义与运行时次序。
