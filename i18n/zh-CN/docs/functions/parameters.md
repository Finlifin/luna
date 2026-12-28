# 参数与默认值

**语言：** [English](../../../../docs/functions/parameters.md) · 简体中文

## Intro

参数声明规定一个输入怎样来到函数中。最直接的锚定参数按位置接收一个实参；可选参数（`optional`）在调用点未显式提供输入时执行缺省计算；位置变参（`vararg`）与拓展变参（属性收集）把多个分散输入组合成一个结构化的参数值；隐式参数（`implicit`）则允许由 elaboration 协议在调用准备阶段自动供应上下文输入。

可以省略一个输入，并不表示该输入在语义上不存在。在控制流正式进入函数主体之前，签名所声明的每一个必需参数都必须通过某种合法途径取得确定的运行时值、编译时常量或符号绑定。省略实参只是把“谁负责供应这个输入”的职责，从调用点的位置列表转交给默认表达式、收集协议或 `implicit` 供应协议。

从工程设计角度看，Flurry 将参数绑定、命名覆盖、默认值求值、变参收集和隐式供应统一纳入同一套确定性的调用准备模型，以同时满足四项核心要求：

1. **来源唯一性**：每个形参在一次具体调用中只能有一个最终供应来源，显式供应、缺省计算、收集协议与隐式供应之间严格互斥，杜绝静默覆盖或双重构造。
2. **求值次序确定性**：调用点显式实参严格按源码从左到右求值，缺省输入按形参声明依赖次序补齐，从而让副作用、失败路径与资源清理边界完全可预测。
3. **默认计算可控性**：runtime 默认表达式受限于 **P3 稳定观测与有限完成** 契约，避免隐藏的外部写入、I/O 输出或不可终止计算在省略实参的调用点悄然发生。
4. **类型与资源保真性**：位置收集与属性收集保留每一项原本的静态类型、字段名称与按值移动／复制责任，不退化为无类型可变参数列表或强制同质化容器。

## 语法

~~~text
anchored_parameter -> id | id : expr
optional_param -> .id : expr = expr
vararg_param -> ...id : expr
implicit_param -> implicit parameter
comptime_param -> comptime parameter
named_arg -> .id = expr
extend_arg -> ...expr
extended_application -> expr { (property | extend_arg | expr)* }
property -> id : expr
~~~

变参收集位置输入，拓展变参收集属性输入；参数声明与相应协议共同确定调用入口。两者都以**整个收集结果的类型**约束传入项，而不是把声明中的类型注解误解释为单个元素的公共类型。修饰符能够组合的范围由参数声明的种类与外层声明形态共同决定，不能任意堆叠。

### 语法要素说明

| 产生式 | 表面形式 | 所属位置 | 语义角色与约束 |
|---|---|---|---|
| `anchored_parameter` | `id` 或 `id : expr` | 函数、方法或 lambda 形参表 | 普通位置形参；函数声明通常给出显式类型，lambda 可按上下文推导类型 |
| `optional_param` | `.id : expr = expr` | 函数或方法形参表 | 带前导点号的可选形参，必须同时给出类型与默认表达式 |
| `vararg_param` | `...id : expr` | 函数或方法形参表 | 收集型形参；按声明与协议充当位置变参或属性拓展变参，`expr` 为整个收集结果的类型 |
| `implicit_param` | `implicit parameter` | 函数或方法形参表 | 声明由 elaboration 协议自动供应的形参，同时也允许调用点使用 `.id = expr` 显式覆盖 |
| `comptime_param` | `comptime parameter` | 函数或方法形参表 | 将对应形参固定在编译期阶段；求值与规范化受编译期策略约束 |
| `named_arg` | `.id = expr` | 调用点实参列表 | 显式命名供应；直接提供目标形参的完整值，绕过该位置的缺省或收集路径 |
| `extend_arg` | `...expr` | 普通调用或扩展调用实参列表 | 位置展开实参；将元组表达式的各元素按原次序展开为位置输入 |
| `extended_application` | `expr { ... }` | 扩展调用表达式 | 以花括号承载属性项（`id : expr`）、位置展开（`...expr`）与普通位置表达式 |
| `property` | `id : expr` | 扩展调用花括号内 | 命名属性输入，路由至拓展变参的属性收集入口，与 `.id = expr` 语义不同 |

### 参数修饰与角色组合边界

修饰符的合法组合受声明种类制约：

| 声明载体 | 锚定参数 | `optional` | 位置变参 | 拓展变参 | `implicit` | `comptime` |
|---|---|---|---|---|---|---|
| 普通 `fn` / 方法 | 支持 | 支持 | 支持 | 支持 | 支持 | 支持 |
| `comptime fn` | 支持 | 支持 | 支持 | 支持 | 支持 | 遵循阶段规则 |
| `lambda`（`\|...\|`） | 仅支持此类 | 不支持 | 不支持 | 不支持 | 不支持 | 不支持 |

除上述基本种类外，`quote`、`lambda`、`case`、`catch` 与方法接收者各自具有专门的语法与 elaboration 角色，不通过任意叠加普通参数修饰符来拼装。

## 正式定义

### 参数类别

| 类别 | 输入关系 | 缺省或接入方式 |
|---|---|---|
| 锚定 | 一个参数对应一个实参 | 必须取得该实参；lambda 的调用参数只有此类 |
| optional | 一个可省略输入 | 必须有默认表达式 |
| 变参 | 多个位置输入组成一个值 | 默认收集成元组，可由 trait 协议定制 |
| 拓展变参 | 多个属性输入组成一个值 | 默认收集成匿名结构体，可由 trait 协议定制 |
| implicit | 自动供应一个输入 | 由 elaboration 协议供应，也可显式按名提供 |

各参数类别的正式行为如下：

1. **锚定参数（Anchored）**：一对一映射一个位置实参。调用点必须提供对应实参；缺少输入即触发静态签名不匹配错误。lambda 表达式（`|a, b| ...`）的调用形参仅允许锚定参数，确保闭包调用接口具有统一且简洁的位置调用约定。
2. **可选参数（`optional`）**：形参名前带点号（`.name: T = default_expr`），允许在调用点省略。声明语法强制要求提供默认表达式；不存在“未指定默认值的可选参数”。当调用点未给出 `.name = expr` 时，在调用准备阶段按依赖次序计算 `default_expr`。
3. **位置变参（Vararg）**：将调用点传入的零个或多个位置输入聚合成单个形参绑定。默认策略按实参出现次序将它们收集为异质元组（`Tuple<...>`），也可以通过 trait 协议自定义收集目标与收集步骤。
4. **拓展变参（Extended Vararg）**：在扩展调用 `callee { ... }` 中将零个或多个 `name: value` 属性输入聚合成单个形参绑定。默认策略将属性收集为保留字段名与各字段独立类型的匿名结构体，同样支持通过 trait 协议定制收集过程。
5. **隐式参数（`implicit`）**：调用点省略该参数时，由参数 elaboration 协议根据上下文自动解析并供应输入；若调用点需要显式指定特定实例或覆盖上下文默认来源，可使用 `.name = expr` 直接按名供应。

`comptime` 指定参数所属的计算阶段；`quote`、`lambda`、`case`、`catch` 与方法接收者各有独立角色，详见[参数阶段](comptime_fn.md)和[参数 elaboration](parameter-elaboration.md)。这些正交维度各自解决阶段、代码接入或控制流协议问题，不扩大闭包形参所允许的类别范围。

### 显式命名供应

变参、拓展变参、`implicit` 和 `optional` 四类参数都接受调用点的显式命名供应形式 `.name = expr`。当调用点写出 `.name = expr` 时，表达式直接提供该参数的**完整值**，不再执行该位置原本的默认表达式、自动供应协议或逐项收集协议。

跳过缺省供应或收集协议，并不意味着跳过语言核心检查。显式提供的 `expr` 依然必须完整通过以下所有检查：

1. **类型检查**：表达式结果类型须与形参声明类型一致，或通过合法的类型约束与推导建立匹配。
2. **阶段检查**：若目标形参带有 `comptime` 修饰，则 `expr` 必须具备合法的编译期求值依据，不能用普通 runtime 值替代。
3. **适配与资源检查**：按值交付的移动／复制责任、必要的合法接收者或类型适配以及异常退出清理均正常适用。
4. **契约检查**：参数值必须满足被调函数签名上的 `requires` 及相关行为契约。

关于显式命名供应的硬性边界规则：

- **禁止二次包装**：直接将一个元组值通过 `.items = tuple_value` 提供给位置变参时，该元组直接作为 `items` 的完整值，**绝不会**被额外包装为只含一个元组元素的单元素外层元组。同理，直接将一个结构体或记录值通过 `.props = record_value` 提供给拓展变参时，即使该记录恰好只有一个字段，也直接按完整属性包供应，不再执行属性收集。
- **禁止重复供应**：同一个形参位置在一次调用中不得出现两次 `.name = ...` 赋值；不存在“后者覆盖前者”的宽容语义。
- **禁止混合供应**：对于收集型参数（位置变参或拓展变参），不得在同一调用中既通过 `.name = pack` 提供完整包，又通过位置实参或属性项向同一包追加元素。直接包供应与收集模式严格互斥。
- **禁止未知名称**：`.unknown = expr` 不会静默忽略，也不会自动创建额外参数或隐式转入属性包，必须作为静态错误拒绝。
- **普通锚定参数不自动升级**：普通锚定参数（不带 `.` 前缀）不会因为语言存在 `.name = expr` 语法就自动成为可按名提供的可选参数。

调用表面形式与供应来源应严格区分阅读：

| 调用处写法 | 接入对象 | 是否执行该位置的缺省处理 | 说明与易混点 |
|---|---|---|---|
| 位置表达式（`expr`） | 锚定参数，或位置收集的一个输入 | 依据位置映射 | 按顺序先填锚定参数，再由位置变参收集 |
| `.limit = expression` | 名为 `limit` 的 `optional`／`implicit` 等合法入口 | 不执行该位置默认或自动供应 | 跳过默认值或 implicit 解析，但仍走类型、阶段与契约检查 |
| `.items = tuple_value` | 收集参数的完整值 | 不再收集，不再多包一层元组 | 与位置收集互斥，不能同时再传位置收集项 |
| 扩展调用中的 `name: value` | 属性输入 | 由对应属性收集入口处理 | 与 `.name = expr` 分属不同机制，后者提供完整包，前者提供单个属性项 |

命名实参中的前导点与等号（`.name = expr`），与扩展调用属性中的冒号（`name: value`）承担完全不同的语义工作。即使属性包中字段数恰好为一，直接提供完整属性包也必须使用 `.name = expr`，而提供单个待收集属性项则使用 `name: value`。

下表进一步对照在扩展调用场景下两种语法的差异：

| 场景 | 正确写法 | 语义效果 | 常见误用 |
|---|---|---|---|
| 逐项提供属性并由协议收集 | `f { host: "local", port: 8080 }` | 触发拓展变参的属性收集协议 | 误用 `.host = "local"` 试图填充属性字段 |
| 直接提供已构造的完整属性包 | `f(.options = saved_options)` | 跳过属性收集，直接将 `saved_options` 绑定到 `options` | 误把单字段包写进 `{ options: saved_options }` 导致再包一层字段 |
| 在圆括号调用中同时显式供应 `optional` 参数与完整属性包 | `f(.timeout = 30, .options = saved_options)` | `timeout` 与 `options` 均按具名实参直接供应（跳过属性收集） | 误将 `.timeout = 30` 写进扩展调用花括号 `{ ... }` 内（花括号内仅接受属性项、展开项与位置表达式） |

下面的示例对照了单元素元组／单字段属性包的直接供应与逐项收集，以及对锚定参数误用命名供应的拒绝边界：

```flurry
fn wrap_one(...item: Tuple<u32>) -> u32 {
    let (value,) = item;
    value
}

fn wrap_nested(...item: Tuple<Tuple<u32>>) -> u32 {
    let ((value,),) = item;
    value
}

fn plain_add(left: u32, right: u32) -> u32 {
    left + right
}

test {
    -- 直接整包供应：不再把 (7u32,) 二次包装成 ((7u32,),)。
    let a = wrap_one(.item = (7u32,));
    -- 位置收集：传入一个元组实参，由变参收集成外层单元素元组 ((7u32,),)。
    let b = wrap_nested((7u32,));
    println("{} {}", a, b);
}
```

```flurry
-- 拒绝：普通锚定参数 left、right 不因存在 .name = expr 语法而自动变成具名参数。
fn invalid_named_anchored() -> u32 {
    plain_add(.left = 1, .right = 2)
}

-- 拒绝：直接提供 Tuple<u32> 给要求 Tuple<Tuple<u32>> 的位置变参，不会自动外包一层。
fn invalid_no_rewrap() -> u32 {
    wrap_nested(.item = (7u32,))
}
```

对于仅含单个字段的属性包，同样严格区分“整包直供”与“属性收集”：

```flurry
fn accept_single(...cfg: T) -> T where T { cfg }

test {
    let pack = accept_single { retries: 3u32 };
    -- 字段数恰好为一时，直接供应完整属性包仍须使用 .cfg = pack。
    let forwarded = accept_single(.cfg = pack);
    println("{}", forwarded.retries);
}
```

### 可选默认值

可选参数的默认表达式不仅是一个简单的字面量回退，而是与作用域解析、求值次序、阶段分离（`comptime`／`runtime`）、纯度与有限性证明（P3）、闭包捕获以及资源清理深度耦合的完整机制。以下分项给出全部规范规则。

#### 定义作用域解析与缺省补齐次序

默认表达式在**函数定义所在的作用域**中完成名称解析与类型检查，而不是在调用点动态查找标识符。它可以直接引用同一参数列表中**在它之前已经声明**的形参（包括锚定参数、前序可选参数、前序 `comptime` 参数等），但不能引用尚未声明的后序参数。

求值时机遵循两段式规则：

1. **仅在缺省时求值**：只有当调用点没有为该可选参数提供 `.name = expr` 显式实参时，才会执行其默认表达式。若调用点提供了显式实参，该默认表达式在本次运行时完全不执行。
2. **显式在前、缺省按依赖在后**：调用准备阶段先按源码从左到右的顺序求值并取得全部显式实参，随后按形参在声明中的依赖次序逐个补齐所有缺失的可选参数。因此，即使调用点以逆序书写命名实参（例如先写 `.count = 5` 再写 `.start = 20`），显式实参仍按源码顺序求值，且缺省项总能读取到前序形参在本次调用中的最终绑定值。

#### runtime 默认值的 P3 稳定观测与有限完成契约

对于在 runtime 阶段计算的默认表达式，语言施加严格的行为契约：**必须达到 P3 稳定观测，并在所有合法入口下有限完成**。

这一契约的工程动机在于：调用者在省略一个可选参数时，应当能够确信“未写出这个实参”不会暗中篡改可观察的外部世界、产生意外 I/O 或导致调用准备阶段无限挂起。具体边界如下：

| 行为类别 | 是否允许在 runtime 默认计算中出现 | 原因与约束 |
|---|---|---|
| 读取前序形参值及有效前序指针指向的 Copy 内容 | 允许 | 属于本次调用准备期间的稳定观测 |
| 调用经证明满足 P3 且有限完成的纯辅助函数／开放函数实例 | 允许 | 完整调用图检查覆盖被调函数的所有分支 |
| 构造结构体、枚举或使用工厂函数交付私有拥有型结果 | 允许（需满足清理依据） | 构造与交付本身不产生外部可观察副作用 |
| 修改外部可观察状态（如写入指针目标、修改 `static var`） | 拒绝 | 违反 P3 稳定观测，产生隐含副作用 |
| 执行 I/O 输出（如 `println`）或交付新的可观察外部资源身份 | 拒绝 | 副作用只能出现在调用点显式实参或函数主体中 |
| 未证明有限的递归调用、带回边且无终止证明的循环 | 拒绝 | 违反合法入口下有限完成契约 |
| 隐式类型适配与默认计算期间产生的临时值清理（`Drop`） | 计入默认计算范围 | 适配代码与析构函数同样必须通过 P3 与有限性检查 |

显式覆盖的严格边界：**在调用点通过 `.name = expr` 覆盖某个默认参数，只会跳过该次调用的默认求值，绝不取消默认表达式定义本身的合法性要求。** 即使一个函数的所有现有调用点都显式传入了该参数，甚至该函数从未被调用，只要其默认表达式违反了类型、阶段、稳定性、有限性或清理契约，定义本身仍须被编译器拒绝。

#### 开放函数、comptime 形参转发与 staged 依赖分析

开放函数（即包含尚未实例化的 `comptime` 参数或类型子句的函数）中的 runtime 默认值同样采用**完整调用图**检查 P3，不局限于字面量或局部简单表达式。例如，`pure fn invert(value: bool) -> bool { not value }` 可以为前序 `bool` 参数提供 `invert(value)` 默认值。

当默认表达式调用的是一个已经形成的开放函数实例时，保留 `comptime` 形参本身不构成拒绝理由：

- **阶段检查**独立验证在调用点实际传入的 `comptime` 输入是否具备合法的编译期可用性；
- **P3 行为检查**则负责检查实际参数计算过程以及开放实例的主体行为。

当前 P3 检查同时接受两类编译期依据：

1. **已完成的规范常量**（例如字面量、已求值的 `const` 绑定）；
2. **依赖当前声明中 `comptime` 形参的实参计算**，例如 `mode`、`not mode`、`mode == false` 或块内经由这些参数推导出的局部绑定。这类值在具体调用点才获得确定值，不要求在函数定义侧提前获知具体常量值。

不过，这种 staged 依赖放宽有明确边界：

- 参与计算的自由绑定必须具备合法的 staged（编译期参数）依据；
- 计算本身仍须完整通过有限性与副作用检查；
- 行为检查必须覆盖被调开放函数的所有可能分支，而不能假设某条分支不会被选中；
- 普通 runtime 局部变量绝不能借此途径取得 `comptime` 资格；
- 依赖其他尚未确认输入的计算，仍需额外提供可用性依据；
- 未证明有限的递归调用与无限循环依然被拒绝。

例如，普通调用中的 runtime 默认值可以直接转发前序 `comptime` 形参：

```flurry
fn invert(comptime mode: bool, value: bool) -> bool {
    if mode { not value } else { value }
}
fn take(comptime mode: bool, value: bool, .next: bool = invert(mode, value)) -> bool {
    next
}
fn check() -> bool {
    take(true, false) and not take(false, false)
}
```

在上例中，两次调用 `take` 分别供应 `mode = true` 与 `mode = false`，默认值内部的 `invert(mode, value)` 取得本次调用中已完成的 `comptime` 输入；但这一过程不会把 runtime 的 `value` 提前放到编译期执行。若存在后续链式默认值，它们仍读取前序参数在本次调用中实际供应的值。

对于参数域与结果域已经明确的供应函数，也可以在主体中使用 `inline if` 根据该 `comptime` 输入展开分支：

1. 在**定义侧**，编译器先检查 `inline if` 的**所有分支**的类型正确性、P3 稳定性与有限性；
2. 在**调用点**，取得实际 `comptime` 输入后再选择并展开对应分支。

需要特别区分：定义侧保留的这份描述仅用于行为与类型检查，本身并不直接构成可直接执行的机器函数。无论默认值是否在全部调用点都被显式覆盖，也无论该定义是否已被调用，非法分支仍必须被拒绝，而合法定义在无调用点时也能通过检查。

下面是典型的拒绝反例，用于标明阶段与有限性边界：

```flurry
-- 拒绝：普通 runtime 参数 mode 不能充当被调函数的 comptime 输入。
fn invalid_stage_forward(mode: bool, value: bool, .next: bool = invert(mode, value)) -> bool {
    next
}

-- 拒绝：未证明有限完成的递归函数不能用于 runtime 默认计算。
fn spin(n: u32) -> u32 {
    if n == 0 { 0 } else { spin(n) }
}
fn invalid_non_terminating(n: u32, .fallback: u32 = spin(n)) -> u32 {
    fallback
}
```

#### 默认表达式中的 `inline` 控制流与模式转换

默认表达式不仅能调用内部含 `inline if` 的辅助函数，还可以**直接包含 `inline` 控制流**。编译器在进行 staged 依赖分析时，必须全面扫描所有可能携带编译期依赖的位置：依赖不仅来自 `inline if` 的 subject（被匹配对象），也来自 **pattern（模式）** 与 **guard（守卫条件）**。即使 subject 本身是一个编译期字面量常量，模式中仍可能引用本次调用才供应的 `comptime` 参数：

```flurry
fn take(comptime mode: bool, value: bool,
    .next: bool = inline if true is do {
        'mode => not value,
        _ => value,
    }) -> bool {
    next
}
fn check() -> bool {
    take(true, false) and not take(false, false)
}
```

在这段代码中，`'mode` 在模式位置读取前序 `comptime` 参数的值。`take(true, false)` 命中第一个分支并计算 `not value`（得到 `true`），`take(false, false)` 命中通配分支并计算 `value`（得到 `false`）；两个分支中的 `value` 依然保持 runtime 阶段。依赖扫描器不能因为看到 subject 是常量 `true` 就在定义检查阶段贸然执行整个匹配；同样，若 staged 输入经过合法的局部绑定转交，其编译期依赖标记也不能丢失。反过来，普通 runtime 参数不会因为出现在 `inline` 选择器中就自动获得 `comptime` 提升——将其用于 `inline` 选择仍是非法代码。

同样地，模式转换（pattern transformation）也可以把 `inline` 分支嵌入默认计算中，而不需要整个被解构的 runtime 值在编译期已知：

```flurry
fn transform(comptime mode: bool, value: bool, .next: bool = do {
    let (first and (inline if mode { not first } else { first }) is result) = value;
    result
}) -> bool {
    next
}
```

执行与检查职责在这里清晰分离：

- `mode` 在编译期决定将要展开哪一条转换表达式；
- `first` 在 runtime 绑定来自调用点的 `value`；
- 转换表达式的计算结果再于 runtime 绑定到 `result`。

定义检查器进入 `let` 的 pattern 时，绝不能立即尝试求值其中的 `inline` 选择器，也不能只检查某一个分支而跳过未选分支的类型与行为检查。若将 `mode` 从 `comptime mode: bool` 改为普通 runtime 参数 `mode: bool`，该 `inline` 选择器会因缺少编译期依据而被静态拒绝：

```flurry
-- 拒绝：mode 为普通 runtime 参数，不能作为模式转换中 inline if 的选择器。
fn invalid_runtime_inline_transform(mode: bool, value: bool, .next: bool = do {
    let (first and (inline if mode { not first } else { first }) is result) = value;
    result
}) -> bool {
    next
}
```

#### 默认块内的数据 `const`、`guard`／`else` 与有限循环证据

默认表达式如果以块（`do { ... }`）形式书写，块内部的无条件数据 `const` 绑定也可以依赖前序 `comptime` 参数：

```flurry
fn take(comptime mode: bool, value: bool, .next: bool = do {
    const selected = not mode;
    invert(selected, value)
}) -> bool {
    next
}
```

在定义检查阶段，编译器保留经过完整类型与行为检查的常量表达式及模式导出信息，不提前尝试求值；等到具体调用点提供了 `mode` 的实际值后，再按实际输入物化常量 `selected`。在这一延迟物化过程中，连续的 `const` 别名、元组解构、已知的 `Type` 常量以及指向普通函数声明的常量都会完整保留各自的静态信息，不会退化为无类型的黑盒表达式。

带有 `guard` 与 `else` 分支的条件数据 `const` 同样遵循“先在定义侧完整检查，再在调用点按实际 `comptime` 输入选择”的策略：

```flurry
fn take(comptime mode: bool, .next: bool = do {
    var selected = false;
    while true {
        const found if mode = true else { break; };
        selected = found;
        break;
    }
    selected
}) -> bool {
    next
}
fn run() -> bool {
    take(true) and not take(false)
}
```

带 `guard`／`else` 的数据 `const` 必须严格遵守以下五项语义约束：

1. **全编译期前提**：`const` 的初始化表达式（initializer）、模式内部的计算表达式以及 `guard` 条件三者都必须具备编译期依据。
2. **guard 的可见范围**：`guard` 表达式可以读取本次模式匹配所产生的候选绑定（例如模式中的 `found`）。
3. **else 分支的阶段与发散性**：`else` 分支在外层的 **runtime 作用域** 中执行；它不能访问该条 `const` 只有在匹配且 guard 成功后才会导出的名称，并且 `else` 块**必须发散**（如 `break`、`return` 等），以保证控制流落入 `const` 之后时导出绑定必然已初始化。上例中的 `break` 仅退出默认表达式内部的 `while` 循环，不会越界退出调用者所在外层循环。
4. **延后物化与闭包环境**：只有在具体调用点确认选择成功之后，才会物化导出值；若 `guard` 涉及编译期闭包环境的修改，该修改不能在定义侧被提前冻结。
5. **类型结构证据延续**：如果该 `const` 导出的是已知的 `Type` 常量，其结构证据可供块内后续的类型注解与检查使用。

关于上例中 `while true` 循环为何能通过有限性检查：观察循环体可知，无论 `mode` 为 `true`（经 `selected = found; break;`）还是为 `false`（经 `else { break; }`），每一条控制流路径都会退出循环，不会落穿回到下一次迭代。

| 循环控制流形态 | 当前有限性检查结果 | 说明 |
|---|---|---|
| 循环体每条路径均终止／跳出，且不存在指向本循环的 `continue` | 接受（仍逐项检查体内所有操作、调用与嵌套循环） | 保证最多执行一轮，无需额外终止度量即可证明有限 |
| 存在落穿到循环尾部的路径或指向本循环的 `continue`（形成回边） | 拒绝 | 当前有限性分析无法凭结构直接证明终止 |
| 内部嵌套了无限子循环或未证明终止的递归调用 | 拒绝 | 即使外层循环无回边，内部非有限行为仍破坏整体有限完成 |

需要说明的是，上述“无回边循环结构检查”是当前有限性证据的一种具体实现，**并不代表语言契约将一般有限循环永久排除在外**；随着更通用的终止度量（如 `decreases`）与验证证据接入，更一般的已证明有限循环将统一纳入同一有限完成契约。

下表汇总默认表达式内四类 staged 构造在“定义检查阶段”与“调用点物化阶段”的职责划分：

| 构造形态 | 定义检查阶段完成的检查 | 调用点物化阶段完成的动作 |
|---|---|---|
| `inline if`（函数体内或默认表达式内） | 校验条件／模式／guard 的 staged 依据，检查**所有分支**的类型、P3 稳定观测与有限性 | 读取本次 `comptime` 实参，仅选择并展开命中分支 |
| 模式转换中的 `inline if` | 不提前求值 `inline` 选择器，检查所有转换分支与绑定类型 | 按 `comptime` 实参展开选定转换，再于 runtime 解构 `value` |
| 无条件数据 `const` | 检查常量表达式与模式导出类型、保留 `Type`／函数声明常量信息，不提前求值 | 依据本次 `comptime` 实参物化常量值供后续表达式使用 |
| 带 `guard`／`else` 的数据 `const` | 校验 initializer／pattern／guard 的编译期依据，验证 `else` 位于 runtime 作用域、不引用导出名且必然发散 | 仅在 guard 成功后物化导出值；失败时走 `else` 发散路径，不提前冻结闭包环境修改 |

以下为带 `guard`／`else` 与循环有限性的典型拒绝反例：

```flurry
-- 拒绝：const 的 else 分支未发散，控制流可能落穿到未物化的 found。
fn invalid_const_non_diverging(comptime mode: bool, .next: bool = do {
    const found if mode = true else { false };
    found
}) -> bool {
    next
}

-- 拒绝：else 分支位于外层 runtime 作用域，不能引用 const 成功后才导出的 found。
fn invalid_const_else_scope(comptime mode: bool, .next: bool = do {
    var out = false;
    while true {
        const found if mode = true else {
            out = found;
            break;
        };
        out = found;
        break;
    }
    out
}) -> bool {
    next
}

-- 拒绝：默认计算中的循环存在指向本循环的 continue 回边，未通过当前有限性检查。
fn invalid_loop_backedge(limit: u8, .next: bool = do {
    var n = limit;
    while n > 0 {
        n -= 1;
        continue;
    }
    true
}) -> bool {
    next
}
```

#### 开放函数值保存为 `const` 与子句实例化

当一个开放函数声明的签名已经完全明确、且不需要额外实例化 `where` 子句参数时，可以在默认块（或其他合法位置）中将其保存为 `const` 函数值，随后在调用时再提供普通的 `comptime` 形参：

```flurry
fn invert(comptime mode: bool, value: bool) -> bool {
    inline if mode { not value } else { value }
}
fn take(comptime mode: bool, value: bool, .next: bool = do {
    const operation = invert;
    const selected = not mode;
    operation(selected, value)
}) -> bool {
    next
}
```

这里 `operation` 保存的是函数声明的身份信息与签名；直到调用点执行 `operation(selected, value)` 时，才依据本次的 `selected` 值实例化具体函数体。这里存在三项重要边界：

- 声明身份元数据与函数值标签本身**不提供可执行主体**，必须通过合法的调用实例化才能生成执行体；
- 将函数保存为函数值，**不会**自动为该函数值赋予尚未实现的 `optional`／`implicit` 等参数调用协议；
- 签名本身尚待形成的开放函数值仍属于独立的实现缺口，不能当作已明确签名的开放函数值使用。

如果目标函数带有 `where` 子句参数（类型子句或值子句），则可以先显式实例化子句参数，或由显式标注的函数类型上下文自动确定类型子句：

```flurry
fn choose(comptime mode: bool, first: T, second: T) -> T where T {
    inline if mode { first } else { second }
}
fn run() -> bool {
    const explicit = choose<bool>;
    const contextual: fn(comptime bool, bool, bool) -> bool = choose;
    explicit(true, true, false) and contextual(false, false, true)
}
```

在上述两种写法中，子句实参（`<bool>` 或从目标函数类型推导出的 `T = bool`）归属于所保存的函数身份本身；而普通 `comptime` 形参（`mode: bool`）仍保持未绑定状态，留待实际调用处供应，并且不能用 runtime 值代替。对于值子句（如 `where flip: bool`），显式实例化时按其声明域严格校验——例如可以接受布尔值 `true`，但必须拒绝传入类型值 `bool`：

```flurry
fn maybe_flip(value: bool) -> bool where flip: bool {
    inline if flip { not value } else { value }
}

fn valid_value_clause(value: bool, .out: bool = do {
    const op = maybe_flip<true>;
    op(value)
}) -> bool {
    out
}

-- 拒绝：值子句 flip 声明域为 bool，不能以类型值 bool 实例化。
fn invalid_value_clause_type_arg(value: bool) -> bool {
    const op = maybe_flip<bool>;
    op(value)
}
```

#### 指针读取稳定性、稳定范围与资源内存边界

P3 稳定观测中的“稳定”只在**取得分析依据的作用域范围内**成立。同一个指针在两次不同调用之间指向的内存内容可能已被外部代码改写，因此：

- 默认值**绝不能**仅仅依据指针的位值（地址值）做跨调用的永久结果缓存；
- 默认计算的纯度要求**绝不授权**复制非 `Copy` 的资源责任。

当前实现支持在 runtime 默认计算中检查经由普通指针读取 `Copy` 类型的内存内容，包括指针上的字段投影以及满足有限完成条件的辅助函数调用。这一稳定性的确切范围是**本次单次默认求值过程**：

1. 行为分析器沿整段默认计算以及所有已知被调函数展开检查；
2. 一旦发现通过指针写入存储、调用行为未知的函数、或进入未证明有限的递归／循环，立即拒绝；
3. 实际解引用读取的内存位置是否合法存活、是否拥有可读权限，仍由资源与内存验证层独立确认。

需要明确区分“满足 P3 默认计算检查”与“`pure fn`（P4）”之间的边界：

| 属性 | 通过本次默认计算的指针读取检查（P3） | 声明为 `pure fn`（P4） |
|---|---|---|
| 允许读取入参指针指向的 `Copy` 内容 | 允许（在本次默认求值范围内无写入干扰） | 仅允许符合 P4 规则的不可变／私有来源 |
| 自动将辅助读取函数提升为 `pure fn` | 否 | 不适用 |
| 授权跨调用复用相同指针地址的读取结果 | 否（每次调用必须重新读取当前版本） | 仅当结果仅依赖按值参数且无外部可变依赖 |
| 要求已证明合法入口下有限完成 | 是 | 否（P4 本身不承诺终止） |

下面的示例展示了两次调用读取同一指针在不同时刻的内容：

```flurry
fn observed(pointer: *bool, .value: bool = pointer.*) -> bool {
    value
}

fn example() -> bool {
    var flag = false;
    let first = observed(flag.ref);
    flag = true;
    let second = observed(flag.ref);
    not first and second
}
```

执行 `example()` 时，第一次调用 `observed(flag.ref)` 在默认求值时读取到 `false`；随后外层代码执行 `flag = true;`；第二次调用 `observed(flag.ref)` 在其默认求值时读取到 `true`；最终 `not first and second` 为 `true`。写入发生在两次默认求值之间，因此两次默认计算各自满足本次求值范围内的稳定观测。如果把对 `pointer.*` 的写入放进默认表达式内部，就会破坏稳定观测要求而被拒绝。

#### 立即调用闭包、代码身份快照与聚合／枚举／循环不动点

runtime 默认表达式及高阶纯度分析对闭包、局部回调和嵌套数据结构中的代码身份采取精细的**构造期快照**与**按路径追踪**策略。

**1. 立即构造并调用的闭包（IIFE）**

默认表达式可以直接构造并立即调用捕获了可确认 `Copy` 值的闭包，例如 `(|| pointer.* and enabled)()`。分析按以下顺序进行：

- 在闭包构造点取得其捕获环境的快照；
- 随后沿着实际调用检查闭包主体；
- 若捕获列表中包含指针（如 `pointer`），该指针捕获仍指向原来的受检内存位置，不会因为被装进闭包环境而丢失其内存依赖与有效性约束。

这一支持有明确边界：它**不赋予闭包类型 `Copy` 能力**，也不会把来自未知参数的闭包当作已知的纯计算。立即调用还可以显式传入具有已知行为依据的回调实参；纯度分析与内存检查分别负责确认回调行为以及真实指针来源。更一般的跨作用域环境传递仍需完整的闭包捕获契约支持。

**2. 局部回调的代码身份快照与行为缓存键**

当闭包捕获的是一个已经具备代码身份依据的局部回调变量时，行为分析会在**闭包构造时刻**保存该回调的候选快照：

- 构造闭包之后，如果原局部回调变量被重新赋值为其他函数，**不会更改**先前已构造闭包所捕获的回调身份；
- 若捕获时刻该变量存在多个可能的代码候选，则**每一个候选**都必须满足闭包调用点的行为要求；
- 行为分析的缓存必须区分同一闭包定义在不同代码捕获环境下的实例，不能仅仅依据函数签名或闭包源码文本复用证明结论；
- 资源层对捕获环境的交付与清理仍单独核验。

下面的示例展示立即调用闭包（IIFE）捕获指针与可复制值，以及局部回调重赋值不改变既有闭包快照的规则：

```flurry
-- 合法：立即构造并调用的闭包捕获 Copy 标志与受检指针，本次默认求值内只读且有限完成。
fn read_gated(pointer: *bool, enabled: bool,
    .value: bool = (|| pointer.* and enabled)()
) -> bool {
    value
}

-- 拒绝：即使包装在立即调用闭包内部，指针写入仍破坏 P3 稳定观测契约。
fn invalid_iife_write(pointer: *bool,
    .value: bool = (|| do { pointer.* = true; true })()
) -> bool {
    value
}
```

```flurry
typealias Toggle = fn(bool) -> bool;
impl Copy for Toggle {}

fn keep_val(v: bool) -> bool { v }
fn flip_val(v: bool) -> bool { not v }

-- 合法：闭包构造时已锁定 callback = keep_val 的快照；后续将外部变量改写为未知回调不影响该闭包。
fn snapshot_preserved(unknown_cb: Toggle, flag: bool, .out: bool = do {
    var callback: Toggle = keep_val;
    let frozen = |x: bool| callback(x);
    callback = unknown_cb;
    frozen(flag)
}) -> bool {
    out
}
```

**3. 跨工厂、结构体与元组的字段路径传递**

代码身份快照可以跨越工厂函数的返回边界：工厂函数把回调捕获进闭包后，再经由其他转发函数交付给调用者，调用者依然能够依据实际候选集合验证其行为。嵌套的代码捕获逐层携带依据，但“返回一个闭包”这个动作本身并不构成对闭包调用行为的纯度承诺。

当回调被存入结构体字段或元组槽位时，代码身份依据按**精确的字段路径**传递：

- 结构体投影、模式解构与工厂返回不能把同一结构体中两个相同类型的字段（例如 `ops.on_open` 与 `ops.on_close`）的回调候选混为一谈；
- 该路径追踪**只针对拥有型字段（owned fields）**，不能据此穿透指针读取去假设指针目标字段中保存的代码身份。

例如，runtime P4 检查可以沿着 `Ops.action` 精确进入 `make` 的捕获环境，再检查返回闭包的实际调用：

```flurry
typealias Action = fn(bool) -> bool;
impl Copy for Action {}
struct Ops { action: Action }

fn invert(value: bool) -> bool { not value }
fn make(ops: Ops) -> %{ops: Ops} fn(bool) -> bool {
    |value| ops.action(value)
}
pure fn run() -> bool {
    let action = make(Ops { action: invert });
    action(false)
}
```

**4. 分支合流、字段更新与循环不动点求解**

- **分支合流**：如果 `if` 或 `match` 的不同分支可能交付不同的回调，合流后的候选集合包含所有可达分支的候选，且每个候选都必须满足调用点要求。
- **字段更新**：对结构体字段写入新回调后，必须使该字段先前的证明失效，不能继续沿用旧候选的纯度或有限性结论。
- **循环中的整块聚合替换**：对于循环体内反复覆盖局部聚合变量（结构体、元组等）的情形，分析器按**拥有型字段**求解候选集合的不动点，覆盖局部别名、结构解构以及工厂返回等传播路径。在验证第一轮循环体之前，就必须把后续迭代可能写入的所有回调候选全部纳入集合，而不能只检查循环入口处的初始值。
- **未知来源保守原则**：任何未知来源的回调始终保持“未知”状态；缺少代码身份依据直接导致证明失败，绝不以字段的函数类型签名代替行为依据。对于 P3 默认计算，Copy 约束、稳定观测与有限完成三项要求仍独立适用。

**5. 枚举代码字段的变体前提与 `or` 模式**

枚举变体中携带的代码字段额外关联着**变体前提（variant precondition）**，这一区分在分析中至关重要：

| 枚举字段状态 | 语义含义 | 匹配后对证明的影响 |
|---|---|---|
| 变体缺失（例如 `.none`） | 该路径根本不存在 `.some(action)` 中的回调 | 只要未进入 `.some` 变体，就不会因该变体缺席而污染其他路径 |
| 变体存在但身份未知（例如来自未知入参的 `.some(action)`） | 回调实际存在，但行为不可知 | 匹配 `.some(action)` 后无法为 `action` 建立 P3/P4 行为证明 |
| 变体存在且身份已知（例如 `.some(invert)`） | 回调存在且绑定到已知候选集合 | 匹配 `.some(action)` 时将具体候选依据传递给 `action` |

构造、分支合流、函数传参与闭包捕获都必须完整保留“变体缺失”与“变体存在但未知”之间的区别。具体规则包括：

- 只有当控制流实际匹配 `.some(action)` 时，才把该变体字段的代码依据交付给绑定 `action`；
- `or` 模式合并所有可达匹配分支的候选集合，绝不能只取第一个模式分支；
- 内层枚举某个变体缺席，不能据此忽略外层已经存在的值（如外层并列字段）的行为；
- 循环内的变体切换、模式解构重组以及具名转发同样遵守上述变体前提；
- 在循环不动点迭代过程中，“当前迭代尚未求得候选”只是一个暂时状态，**不是变体缺席的证明**，因此不能提前把未收敛的空集合导出给工厂输入或闭包捕获；而来自循环外部的未知输入则始终保持未知。

下表总结上述各类回调与结构载体在代码身份分析中的追踪规则：

| 载体形态 | 追踪粒度与语义 | 导致证明失败（拒绝）的典型情形 |
|---|---|---|
| 立即调用闭包（IIFE） | 构造点捕获快照 + 立即验证调用体；指针捕获保持原受检位置 | 闭包体写入外部指针目标、依赖未知参数闭包或未证明有限 |
| 局部回调变量重赋值 | 闭包构造时锁定候选快照；外部变量后续重赋值不影响旧闭包 | 构造前变量已合并入未知来源，或缓存错误忽略不同捕获环境 |
| 结构体 / 元组拥有型字段 | 按精确字段路径（如 `ops.primary` vs `ops.fallback`）独立传播 | 穿透指针读取字段假设代码身份、字段更新后未使旧证明失效 |
| 循环聚合整块替换 | 首轮检查前对拥有型字段求解候选不动点 | 后续迭代写入未知回调或带副作用函数 |
| 枚举变体代码字段 | 区分“变体缺席”与“变体存在但未知”；`or` 模式合并所有可达分支 | 未收敛空集合被提前导出为缺席、或 `or` 任一可达分支含未知来源 |

以下示例分别展示结构体按字段路径独立追踪，以及枚举变体前提与 `or` 模式的合法／拒绝边界：

```flurry
typealias Unary = fn(bool) -> bool;
impl Copy for Unary {}

fn id_bool(v: bool) -> bool { v }
fn flip_bool(v: bool) -> bool { not v }

struct PairOps {
    primary: Unary,
    secondary: Unary,
}

-- 合法：primary 与 secondary 按独立字段路径追踪，互不混淆。
fn use_primary(unknown_cb: Unary, flag: bool, .out: bool = do {
    let ops = PairOps { primary: flip_bool, secondary: unknown_cb };
    ops.primary(flag)
}) -> bool {
    out
}

-- 拒绝：调用了持有未知来源的 secondary 字段，不能借 primary 的已知身份通过证明。
fn invalid_use_secondary(unknown_cb: Unary, flag: bool, .out: bool = do {
    let ops = PairOps { primary: flip_bool, secondary: unknown_cb };
    ops.secondary(flag)
}) -> bool {
    out
}
```

```flurry
enum MaybeOp {
    none,
    some(Unary),
}

-- 合法：.none 变体不携带未知回调，匹配 .some(op) 仅汇入已知的 id_bool / flip_bool。
fn run_maybe(flag: bool, .out: bool = do {
    let chosen = if flag { MaybeOp.some(flip_bool) } else { MaybeOp.none };
    chosen match {
        MaybeOp.some(op) => op(flag),
        MaybeOp.none => flag,
    }
}) -> bool {
    out
}

-- 拒绝：分支合流引入了未知来源的 .some(unknown_cb)，匹配后无法证明 op 满足 P3 有限完成。
fn invalid_run_maybe(unknown_cb: Unary, flag: bool, .out: bool = do {
    let chosen = if flag { MaybeOp.some(flip_bool) } else { MaybeOp.some(unknown_cb) };
    chosen match {
        MaybeOp.some(op) => op(flag),
        MaybeOp.none => flag,
    }
}) -> bool {
    out
}
```

#### 计算模式与观察块

Flurry 的计算模式 `first and expr is next` 允许在模式匹配过程中对已绑定的值执行观察计算并继续匹配结果。其行为分析按严格从左到右的顺序依次检查 `first`、`expr` 和 `next`：

1. **新结果的独立身份**：`expr` 所产生的代码身份归属于新结果 `next`，绝不能从原被匹配值 `first` 借用代码身份。
2. **失败候选的行为归属**：模式内部的函数调用、guard 条件以及最终匹配失败的候选分支，全部属于所在外层表达式的行为范围；后序结构匹配失败不能抹掉前面已经实际执行过的计算及其副作用／有限性要求。
3. **当前支持范围**：当前实现支持标量以及具备 `Copy` 依据的无捕获环境代码值，因此默认参数也可以借助计算模式取得已知且有限完成的回调。
4. **循环与链式绑定方程**：循环内的计算模式为每一段计算分别建立基于其自身结果的绑定方程；链式计算模式可以引用前段已确立的绑定；`or` 候选内部的局部绑定与匹配成功后对外统一的绑定分别保留，避免互相串扰。
5. **观察块的私有边界**：观察块（`do { ... }`）内部允许建立和改写块内私有的 `Copy` 代码局部变量，但严禁借此修改任何外部资源。带有拥有型资源的计算结果以及可能拒绝（失败退出）的观察调用，仍需独立的失败路径资源交付支持。

下面的示例展示了循环内的计算模式如何在每轮构造新的 `next` 并交付给下一轮迭代：

```flurry
trait Copy {}
typealias Action = fn(bool) -> bool;
impl Copy for Action {}

fn invert(value: bool) -> bool { not value }
fn forward(action: Action) -> Action { action }

pure fn run() -> bool {
    var action = invert;
    var remaining: u8 = 2;
    while remaining > 0 {
        action = false match {
            _ and do {
                var local = invert;
                local = forward(action);
                local
            } is next => next
        };
        remaining -= 1;
    }
    action(false)
}
```

上述循环中，`forward(action)` 在每次匹配尝试中恰好执行一次。行为分析检查该观察表达式是否合法调用 `forward`，这只是静态证明步骤，既不会在运行时造成第二次执行，也不会生成第二套资源清理计划。如果将块内的 `local` 改写为一个来自未知参数的回调，那么原有的 `invert` 身份依据立即失效，不能继续证明最终的 `action(false)` 调用满足纯净要求。

#### 具体 trait 实现证据、前置条件顺序与 comptime／子句默认值分离

当默认表达式中调用了一个**目标实现已具体确定**的 trait 方法时，编译器可以从选中的具体实现主体中提取默认计算所需的 P3 稳定性与有限完成证据——即使该 trait 接口本身声明了程序前置条件（`requires`）或后置条件（`ensures`）。

此时“实现选择”与“接口契约”的职责严格分离：

- **选中的实现主体**仅用于行为分析（证明稳定观测与有限完成）；
- **原始 trait 接口调用**仍承担完整的程序契约（前置条件、后置条件与必要的运行时检查）。

```flurry
typealias Byte = u8;
trait Next {
    fn next(value: Byte) -> Byte where requires value < 255;
}
impl Next for Byte {
    fn next(value: Byte) -> Byte { value + 1 }
}
fn take(value: Byte,
    .next: Byte = if value < 255 { Byte.as(Next).next(value) } else { value }
) -> Byte { next }
```

在上例中：

- `if value < 255` 分支在调用点之前提供了满足 `requires value < 255` 的路径前提；
- `impl Next for Byte` 的有限主体 `{ value + 1 }` 提供了 P3 与有限完成的行为证据；
- 如果去掉 `if value < 255` 保护分支，对于未知的 `value` 无法满足接口前置条件，即使实现体本身简单有限也不能让调用合法；
- 接口声明的后置条件以及所有必要的运行时检查同样完整保留；
- 该行为分析**不会自动提供**指针访问所需的内存 footprint；带有程序谓词的 trait 接口仍须另外完成内存契约组合；
- 当 trait 含有值参数（例如 `where limit: u8`）并参与实现选择与行为分析时，必须保留其声明的值域，绝不能按 `Type` 参数处理。

关于运行时前提检查与阶段分离的两条铁律：

1. **总性不消除前提检查**：运行时检查失败属于调用准备阶段的合法失败路径；即使实现主体在数学上总能终止，也不能以“函数是全函数／有限完成”为由删除原本需要的前置条件检查。
2. **comptime 与子句默认值的独立策略**：`comptime` 形参和 `where` 子句参数的默认值遵循[编译时求值政策](../comptime/purity-and-normal-form.md)，**不套用** runtime 默认值的 P3 限制。

下表对照 runtime 默认值与 `comptime`／子句默认值在检查策略上的核心差异：

| 维度 | runtime `optional` 默认值 | `comptime` 形参 / `where` 子句默认值 |
|---|---|---|
| 求值阶段 | 调用准备阶段的 runtime 执行 | 编译期规范化（normalization）或按需实例化 |
| 行为约束政策 | P3 稳定观测 + 合法入口下有限完成 | 遵循[编译时求值政策](../comptime/purity-and-normal-form.md) |
| 可访问的前序输入 | 前序 runtime 参数及已具 staged 依据的 `comptime` 参数 | 前序 `comptime` 形参与子句参数（不可读取普通 runtime 值） |
| 典型用途 | 依赖前序实参的配置回退、轻量只读观测、工厂构造 | 默认类型实参（如默认分配器 `std.mem.DefaultAllocator`）、编译期常量配置 |

普通辅助函数只要满足上述 P3 与有限性要求，就可以直接用于 runtime 默认值，供应动作仍发生在 runtime；显式覆盖某个可选参数会跳过其默认表达式，但后续依赖它的默认值会读取本次被覆盖后的新值：

~~~flurry
fn opposite(value: bool) -> bool { not value }

fn choose(
    first: bool,
    .second: bool = opposite(first),
    .third: bool = opposite(second),
) -> Tuple<bool, bool> {
    (second, third)
}

test {
    let (second, third) = choose(true, .second = true);
    println("{} {}", second, third);
}
~~~

程序输出 `true false`，全过程只调用一次 `opposite`（即计算 `.third` 时执行 `opposite(true)`）。

**默认值求值与被调函数前置条件的先后顺序**：所有默认表达式的求值都发生在被调函数入口前置条件（`requires`）检查**之前**。因此，默认表达式**不能**假定被调函数自己的 `requires` 已经成立并用它来证明默认表达式内部的另一次调用合法；如果默认表达式内部需要调用带前置条件的辅助函数，必须在默认表达式内部先行建立所需前提（如上文 `Next` 示例中的 `if value < 255`）。

```flurry
-- 拒绝：默认值求值在 guarded 的 requires 检查之前，不能假定 divisor != 0 已成立。
fn div_exact(a: u32, b: u32) -> u32 where requires b != 0 { a / b }

fn invalid_precondition_order(
    total: u32,
    divisor: u32,
    .quot: u32 = div_exact(total, divisor),
) -> u32
where requires divisor != 0
{
    quot
}
```

### 收集

收集机制为位置变参和拓展变参建立清晰、强类型且无隐式强转的打包语义：

1. **异质类型保真**：
   - 默认**位置收集**保留每一个输入表达式原本的静态类型和源码出现次序，收集结果为 `Tuple<T1, T2, ...>`；
   - 默认**属性收集**保留每一个属性项的字段名称及其各自的静态类型，收集结果为匿名结构体，绝不会把不同字段强制统一转换为某种公共元素类型或动态装箱类型。
2. **定制协议的隔离边界**：
   - 通过 trait 协议定制的收集器**只能决定如何构造并供应它自己绑定的那个收集形参**；
   - 定制协议无权改写同一函数签名中的其他形参，也不能任意重排外层调用中其他实参的求值顺序。完整协议边界见[elaboration](parameter-elaboration.md)。
3. **按值交付与单一绑定语义**：
   - 收集过程完整保留每一个输入项的按值交付（move / copy）语义。收集一个非 `Copy` 资源值时，所有权责任从调用点实参转移进正在构造的收集包；当完整包作为整体再次交付给后续函数或返回值时，按整个包的实际资源能力（`Once`／`Copy`／`Drop`）处理。
   - 一个收集形参在函数体内部最终**只对应一个具名绑定**（例如 `items` 或 `properties`）。函数体不会为调用点传入的每一个原始位置实参或属性字段自动生成一组同名的独立局部变量。

下表对照默认位置收集与默认属性收集的核心差异：

| 维度 | 默认位置收集（`...items: T`） | 默认属性收集（`...props: T`） |
|---|---|---|
| 调用点输入形式 | 位置实参 `expr` 及位置展开 `...tuple_expr` | 扩展调用中的属性项 `name: expr` |
| 默认聚合形态 | 异质元组（`Tuple<...>`） | 匿名结构体（带具名异质字段） |
| 顺序与字段映射 | 按实参出现序号映射到元组槽位 | 按属性名称映射到目标字段，与书写顺序解耦 |
| 整包显式供应 | `.items = tuple_value` | `.props = record_value` |
| 函数体内访问方式 | 解构 `let (a, b) = items;` 或索引访问 | 字段投影 `props.field` 或结构体解构 |

下面的示例展示收集非 `Copy`（仿射 `Once`）资源值时的责任转移与单一绑定语义：

```flurry
struct Handle { id: u32 }

fn consume_pair(...handles: Tuple<Handle, Handle>) -> u32 {
    -- 函数体内只有一个收集绑定 handles，需要显式解构以分别取得内部元素责任。
    let (first, second) = handles;
    first.id + second.id
}

test {
    let a = Handle { id: 10 };
    let b = Handle { id: 20 };
    -- a 与 b 的所有权依次移入收集包，再整体交付给 consume_pair。
    println("{}", consume_pair(a, b));
}
```

```flurry
-- 拒绝：a 已在位置收集时移入包中，后续不能再次使用已移动的仿射值。
fn invalid_reuse_after_collect() -> u32 {
    let a = Handle { id: 10 };
    let b = Handle { id: 20 };
    let total = consume_pair(a, b);
    total + a.id
}
```

### 参数依赖与缺省路径

参数列表从左到右构成一条有向无环的静态依赖链，具体规则如下：

1. **单向合法依赖**：后序可选参数的默认表达式可以读取前面已经声明的任意形参（无论该前序形参在本次调用中是显式提供的、经由收集得到的、经由 `implicit` 供应的，还是经由更早的默认表达式计算得到的）。
2. **禁止前向引用**：默认表达式严禁引用参数列表中位于它之后的任何参数，即使后序参数自身有默认值也不允许。
3. **显式覆盖的局部关闭效果**：在调用点用 `.name = expr` 显式提供某个可选参数，**仅仅关闭该参数自身的缺省计算路径**；位于它之后且未被覆盖的其他可选参数仍正常执行各自的默认表达式，并读取本次显式覆盖后绑定到 `name` 的新值。
4. **定义作用域解析与调用时求值的区别**：默认表达式中的自由名称完全由**定义作用域**决定其绑定目标，绝不在调用者所在作用域的局部变量中重新查找同名标识符。然而，其 runtime 读操作发生在**每次实际省略该参数的调用准备阶段**。“定义处解析（lexically scoped at definition）”并不等于“定义时只计算一次（evaluated once at definition）”。

下面以作用域遮蔽为例说明“定义处解析”原则：

```flurry
const BASE: u32 = 10;

fn add_with_base(x: u32, .offset: u32 = BASE) -> u32 {
    x + offset
}

test {
    let BASE: u32 = 999;
    -- 输出 15，而非 1004：默认表达式中的 BASE 绑定到定义作用域的常量 10。
    println("{}", add_with_base(5));
}
```

### 父级值参数与普通 comptime 输入

定义在泛型容器（如 `struct` 或 `impl`）内部的方法，可以同时捕获外层容器的**值参数**（例如 `where enabled: bool`），并在自身普通参数列表中接收 `comptime Type` 输入。在调用约束检查与类型替换期间，编译器严格区分并保持每个参数原本声明的种类（值参数 vs 类型参数）：

- 捕获的布尔值或整数值参数不会因为与 `Type` 实参一同参与替换而被错误提升或解释为类型；
- 类型命题中的相等性约束（如 `requires T == Tagged<enabled>`）依据真实的值索引与名义类型头进行判定。

```flurry
struct Tagged where enabled: bool { flag: bool }
struct Holder where enabled: bool {
    pub fn keep(comptime T: Type, value: T) -> T
        where requires T == Tagged<enabled>
    {
        value
    }
}
fn check() -> bool {
    let result = Holder<true>.keep(Tagged<true>, Tagged<true> { flag: true });
    result.flag
}
```

在上例中，`Holder<true>.keep` 要求 `T == Tagged<true>`，因而接受 `Tagged<true>`；如果换用 `Holder<false>.keep(Tagged<true>, ...)`，则会因类型命题 `Tagged<true> == Tagged<false>` 不成立而被静态拒绝。

这一种类保持与命题语义在以下场景中完全一致：

- 方法之间的相互转调；
- trait 默认方法中的调用；
- staged 调用中的 `inline` 展开。

在所有这些情形中，普通 runtime 实参依然只求值一次。需要特别注意：`requires T == Tagged<enabled>` 是一条纯粹的 **PTC 类型命题**，所捕获的 `enabled` 仅充当名义类型 `Tagged<enabled>` 的编译期索引，**并不因此成为一条程序状态假设**。

## 常见示例

以下示例均为独立说明片段；凡标注 `-- 拒绝：` 的代码块均独立于合法程序之外，用于展示静态检查的精确边界。

### 默认值依赖前面的参数

~~~flurry
fn select_limit(requested: u32, .limit: u32 = requested) -> u32 {
    limit
}

test {
    println("{} {}", select_limit(12), select_limit(12, .limit = 7));
}
~~~

输出 `12 7`。第一次调用省略了 `.limit`，调用准备阶段先绑定位置参数 `requested = 12`，再按依赖顺序求值默认表达式 `requested` 得到 `limit = 12`。第二次调用显式提供了 `.limit = 7`，直接跳过默认表达式，绑定 `limit = 7`。

### 分页接口中的连续依赖

~~~flurry
fn page_bounds(
    total: u32,
    .start: u32 = 0,
    .count: u32 = total - start,
) -> Tuple<u32, u32>
where requires start <= total and count <= total - start
{
    (start, start + count)
}

test {
    let (first_start, first_end) = page_bounds(100);
    let (tail_start, tail_end) = page_bounds(100, .start = 80);
    let (part_start, part_end) = page_bounds(100, .count = 5, .start = 20);
    println("{}..{}", first_start, first_end);
    println("{}..{}", tail_start, tail_end);
    println("{}..{}", part_start, part_end);
}
~~~

输出依次为 `0..100`、`80..100`、`20..25`。三次调用的准备过程清晰体现了“显式按源码次序、缺省按依赖次序”的规则：

| 调用写法 | 第一步：显式实参求值（源码顺序） | 第二步：缺省参数补齐（声明依赖顺序） | 最终绑定 `(total, start, count)` |
|---|---|---|---|
| `page_bounds(100)` | `total = 100` | `start = 0`，再求 `count = 100 - 0 = 100` | `(100, 0, 100)` |
| `page_bounds(100, .start = 80)` | `total = 100`，`start = 80` | 仅补齐 `count = 100 - 80 = 20` | `(100, 80, 20)` |
| `page_bounds(100, .count = 5, .start = 20)` | `total = 100`，先求 `5` 绑 `count`，再求 `20` 绑 `start` | 无缺省项，两个默认值均不执行 | `(100, 20, 5)` |

同时需要注意 `requires` 与无符号算术之间的关系：`requires start <= total and count <= total - start` 同时约束逻辑区间与机器算术安全。如果调用者传入 `total < start`（例如 `page_bounds(10, .start = 20)`）且省略 `.count`，绝不能先执行可能下溢的无符号减法 `total - start` 再用结果去检查范围——默认计算自身依赖的算术前提必须在减法执行前就已具备。

~~~flurry
-- 拒绝：first 的默认表达式引用后序参数 second。
fn invalid_dependency(.first: u32 = second, .second: u32 = 1) -> u32 {
    first
}
~~~

### 默认读取本次状态

~~~flurry
struct Limit {
    value: u32,
}

fn read_limit(source: *Limit, .limit: u32 = source.value.*) -> u32 {
    limit
}

test {
    let source = Limit { value: 1 }
    let first = read_limit(source.ref);
    source.value = 2;
    let second = read_limit(source.ref);
    let supplied = read_limit(source.ref, .limit = 9);
    println("{} {} {}", first, second, supplied);
}
~~~

输出 `1 2 9`。`let source` 限制的是对绑定名 `source` 做整值重赋值，不阻止通过合法对象契约更新 `source.value`。前两次调用均省略 `.limit`，各自在本次调用准备阶段读取 `source.value.*` 当下的有效内容版本（分别为 `1` 和 `2`）；第三次显式提供 `.limit = 9`，跳过指针解引用读取。

### 位置收集与完整供应

~~~flurry
fn volume(...shape: Tuple<u32, u32, u32>) -> u32 {
    let (width, height, depth) = shape;
    width * height * depth
}

test {
    let collected = volume(2, 3, 4);
    let supplied = volume(.shape = (2, 3, 4));
    println("{} {}", collected, supplied);
}
~~~

输出 `24 24`。`shape` 是包含三个 `u32` 元素的单个元组形参，而不是三次独立形参声明。第二次调用通过 `.shape = (2, 3, 4)` 直接交付完整元组，跳过收集路径且不产生嵌套单元素元组。

位置变参同样支持异质类型输入，并可通过泛型参数保留完整元组类型：

~~~flurry
fn keep_inputs(...items: T) -> T
where T
{
    items
}

test {
    let (number, enabled, label) = keep_inputs(7u32, true, "ready");
    println("{} {} {}", number, enabled, label);
}
~~~

输出 `7 true ready`。`items` 的三个槽位分别保留 `u32`、`bool` 和 `str` 类型；函数将整个收集结果原样返回，无需将各元素转换为统一的公共类型。

~~~flurry
-- 拒绝：同一收集参数既收到位置输入，又收到完整包。
fn invalid_volume_call() {
    volume(2, 3, 4, .shape = (5, 6, 7));
}
~~~

### 属性收集与完整供应

~~~flurry
fn keep_properties(...properties: T) -> T
where T
{
    properties
}

test {
    let collected = keep_properties {
        width: 2u32,
        height: 3u32,
    }
    let supplied = keep_properties(.properties = collected);
    println("{} {}", supplied.width, supplied.height);
}
~~~

输出 `2 3`。第一次扩展调用将 `width` 与 `height` 两个属性项收集为匿名结构体；第二次调用通过 `.properties = collected` 直接交付整个结构体包。函数签名既不要求两个字段同类型，也不在函数体中对未知泛型 `T` 的具体字段做硬编码依赖。

同一属性收集接口可以自然承载不同类型字段的配置记录（接续上文 `keep_properties` 定义）：

~~~flurry
test {
    let config = keep_properties {
        limit: 8u32,
        enabled: true,
        label: "worker",
    }
    println("{} {} {}", config.limit, config.enabled, config.label);
}
~~~

输出 `8 true worker`。位置收集产生的顺序元组槽位与属性收集产生的具名结构体字段是两种不同的数据形态，消费端必须依照实际取得的类型进行解构或字段访问。

### 位置展开与属性交错

在扩展调用 `callee { ... }` 中，位置展开实参 `...expr` 依然向**位置收集入口**供应位置输入，绝不会把元组误解释为属性包。被展开的元组表达式恰好求值一次，其内部各元素按元组原有次序逐项交付；与此同时，属性项继续由属性收集入口处理。

~~~flurry
fn collect(...items: Tuple<u32, bool>, ...properties: T) -> Tuple<Tuple<u32, bool>, T>
where T
{
    (items, properties)
}

fn inputs() -> Tuple<u32, bool> { (7u32, true) }

test {
    let ((count, ready), options) = collect {
        label: "worker",
        ...inputs(),
        enabled: true,
    };
    println("{} {} {} {}", count, ready, options.label, options.enabled);
}
~~~

输出 `7 true worker true`。注意求值顺序与归属的分离：

1. 求值次序严格遵循源码书写顺序：先求 `label` 的值 `"worker"`，再调用 `inputs()` 取得 `(7u32, true)`，最后求 `enabled` 的值 `true`。
2. 即使展开的是一个产生空元组 `()` 的表达式，该生产表达式也**必须实际执行**，不能因为结果元素个数为零而跳过其副作用或失败路径。
3. 若任一表达式（属性求值或展开元组生产表达式）发生提前退出（例如错误传播或控制转移），则其后所有尚未求值的实参、默认值以及被调函数主体均不再执行，并仅清理已经取得责任的临时值。
4. 展开与收集全过程遵循实际元素的移动（`Once`）与复制（`Copy`）能力，非 `Copy` 元组展开时按元素移出责任。

### 拒绝重复或不存在的命名输入

接续上文 `select_limit` 定义，以下两个函数均为独立的静态拒绝例：

~~~flurry
-- 拒绝：为同一可选参数重复提供两份值。
fn repeated_limit() -> u32 {
    select_limit(12, .limit = 3, .limit = 7)
}

-- 拒绝：不存在名为 limti 的可绑定参数。
fn misspelled_limit() -> u32 {
    select_limit(12, .limti = 3)
}
~~~

前者试图为同一个形参位置提供两份冲突值，后者拼错了参数名导致找不到合法目标。两者均在编译期明确报错，绝不采用“后值静默覆盖前值”或“忽略未知配置项”的宽松策略。

### 构造带计算字段的默认值

默认配置不必是简单标量，完全可以由结构体或枚举构造式直接给出，其中的字段表达式可以调用已经证明有限完成且满足 P3 稳定观测的函数：

```flurry
struct Config { enabled: bool }

fn default_enabled(disabled: bool) -> bool { not disabled }

fn select_config(disabled: bool,
    .config: Config = (Config { enabled: default_enabled(disabled) })
) -> bool {
    config.enabled
}

test {
    println("{}", select_config(false));
    println("{}", select_config(false, .config = Config { enabled: false }));
}
```

输出依次为 `true`、`false`。第一次调用在默认求值阶段调用 `default_enabled(false)` 一次并构造 `Config`；第二次调用显式供应 `.config = Config { enabled: false }`，`default_enabled` 完全不执行。构造式内的各字段依然严格按源码顺序求值，最终构造出的拥有型结果按普通参数交付与清理规则转移给 `select_config`——不会因为 `Config` 本身未实现 `Copy` 就错误要求复制它。

**1. 封装为有限、稳定的工厂函数**

上述构造逻辑也可以提取为独立的工厂函数：

```flurry
fn make_config(disabled: bool) -> Config {
    Config { enabled: default_enabled(disabled) }
}

fn select_factory(disabled: bool,
    .config: Config = make_config(disabled)
) -> bool {
    config.enabled
}
```

工厂函数向调用点**交付**拥有型结果，并不等同于在默认计算中**销毁**该结果。当前行为检查支持这类拥有型结果经由调用链、条件分支以及显式 `return` 交付，同时检查已知函数值与闭包的实际主体；对泛型实例则使用具体实例化后的类型实参展开分析。

与之相对，若在默认计算内部把一个拥有型值绑定为局部变量、中途丢弃它，或对临时父对象进行字段投影（从而需要清理剩余兄弟字段），就可能触发析构清理，因此需要额外的清理行为依据；同样地，拥有型结果的非平凡后置条件（`ensures`）如果在运行时检查失败，也可能触发对尚未交付结果的清理，因而需要同等标准的有限、稳定清理依据。整个行为分析严格尊重仿射所有权，绝不会把拥有型值错误推导为 `Copy`。

**2. 绑定清理协议后的私有拥有型局部值与辅助交付**

对于已绑定清理协议的完整工厂函数，上述额外清理依据现可由移动与清理分析直接提供：工厂内部的私有拥有型局部值允许绑定、交付、丢弃、字段投影和覆盖替换，前提是**每一条实际可达清理路径所选中的 `Drop` 实现**都必须通过有限、稳定的 P3 行为检查。

```flurry
fn make_local_config(disabled: bool) -> Config {
    let config = Config { enabled: default_enabled(disabled) };
    config
}
```

这里的 `config` 仍严格按移动语义交付；若在移动后再次使用 `config`，移动检查直接拒绝。工厂还可以将内部创建的私有资源继续传递给有限、稳定的辅助函数或已知回调：

```flurry
fn take_enabled(config: Config) -> bool { config.enabled }

fn default_flag(disabled: bool) -> bool {
    let config = make_local_config(disabled);
    take_enabled(config)
}
```

在此过程中：

- 参数传递的所有权取得与交付责任仍由普通移动检查把关；
- 无论是普通函数、泛型实例、已知函数指针、闭包还是高阶回调，都必须提供实际的函数主体与清理证据，绝不能仅凭签名判定其稳定或有限；
- 默认表达式如果试图直接消费**调用者已有的** `Config` 拥有型实参，依然会被拒绝——此处获准传递与清理的仅限于工厂内部新取得的私有责任；
- 工厂内部调用的闭包所执行的环境清理也会纳入完整资源报告；
- 一旦选中的 `Drop` 实现包含外部存储写入、未证明终止的递归，或缺乏足够的选择依据，就无法获得默认计算所需的保证；
- 该能力接入面向拥有完整参数与资源报告的工厂函数主体，不自动放宽调用点裸默认表达式中任意局部资源操作的限制，也绝不允许消耗调用者原有的拥有型输入。

**3. 工厂内将私有拥有型值移入闭包环境**

工厂函数还可以把私有拥有型局部值移动进局部闭包环境：

```flurry
fn default_through_closure(disabled: bool) -> bool {
    let config = make_local_config(disabled);
    let read_enabled = || config.enabled;
    read_enabled()
}
```

分析器将**捕获**、**调用**与**环境销毁**三个环节分开验证：

1. **捕获**：`config` 移入闭包环境后，外层作用域不能继续使用已移动的 `config`；
2. **调用**：调用 `read_enabled()` 时验证闭包的实际主体行为；
3. **环境销毁**：闭包退出作用域时，验证其捕获环境中剩余责任的清理行为。即使某个闭包在某条路径上从未被调用，它捕获的资源在离开作用域时仍须销毁，因此绝不能通过“不调用闭包”来隐藏带有副作用的 `Drop`。

此外，捕获对象中携带的代码字段保留其具体来源，辅助工厂返回的闭包环境同样遵循同一检查体系。这一机制既不授予闭包 `Copy` 能力，也不放宽调用点默认表达式直接捕获外部拥有型值的限制。

**4. 工厂结果的后置条件与失败清理**

工厂函数还可以为其拥有型返回值声明 `ensures` 后置条件：

```flurry
fn checked_config() -> result: Config where ensures result.enabled {
    Config { enabled: true }
}

fn select_checked(.config: Config = checked_config()) -> bool {
    config.enabled
}
```

在绑定清理协议后，有限行为检查会把“后置条件检查失败时销毁尚未交付的 `result`”纳入完整资源报告，逐一验证实际选中的 `Drop` 实现：

- 后置条件表达式本身仍须满足有限、稳定要求，并遵守原有程序契约规则；
- 后置条件失败就是契约失败路径，**绝不会**被解释为“回退到其他默认值”；
- 失败时按顺序清理尚未交付的结果以及调用者已取得的相关资源，且不会进入接收该默认实参的 callee 主体；
- 具名结果与无名结果、普通返回与展开后的返回全部遵守这一清理顺序；
- 若缺少清理协议依据，或结果清理的 `Drop` 会写入外部状态／发生未证明终止的递归，则无法通过默认计算检查。

**5. 多字段构造与部分构造失败边界**

| 构造情形 | 清理与行为证明要求 | 说明 |
|---|---|---|
| 所有字段均为不携带清理责任的标量计算 | 当前有限行为分析直接支持 | 任一字段失败时不触发前序标量字段的自定义 `Drop` |
| 先取得拥有型字段，再计算后续可能失败的字段 | 必须另行证明部分构造对象的 `Drop` 行为 | 后续字段失败会回滚并析构已构造的前序拥有型字段 |
| 字段表达式中含未知回调、未证有限递归或外部写入 | 直接拒绝 | 表面稳定性不能替代清理依据，也不能掩盖非法字段计算 |

### 输出不能隐藏在默认计算里

~~~flurry
fn announce_limit() -> u32 {
    println("selecting limit");
    8
}

-- 拒绝：默认计算包含输出。
fn invalid_default(.limit: u32 = announce_limit()) -> u32 {
    limit
}
~~~

在调用点需要带副作用的计算来产生实参值时，应当把该调用显式写在调用表达式中，而为函数自身保留纯默认配置：

~~~flurry
fn configured(.limit: u32 = 8) -> u32 {
    limit
}

test {
    println("{}", configured(.limit = announce_limit()));
}
~~~

在这个合法示例中，`println("selecting limit")` 明确归属于调用点的显式实参求值，读者从调用代码即可直接看到副作用的发生位置与时机，而不必猜测被省略的参数背后是否隐藏了 I/O 操作。上述拒绝例与合法例各自独立检查，不把包含非法声明的代码块当作可运行程序的一部分。

## 与 Rust / Zig / C / C++ 的关键差异

不同系统编程语言在可选输入、默认计算与可变参数设计上采取了各自的权衡，下表从工程机制维度进行客观对照：

| 设计维度 | Flurry | C++ | C | Rust / Zig |
|---|---|---|---|---|
| 默认实参前序依赖 | 允许引用同一参数列表中在它之前声明的形参 | 标准禁止默认实参直接求值同一函数的其他形参 | 不支持语言级默认实参 | 不提供语言级默认实参，通常通过配置结构体或构建器组织 |
| runtime 默认计算限制 | 强制 P3 稳定观测与合法入口下有限完成 | 无内置纯度或有限性约束，任意副作用均可出现在默认实参中 | 不适用 | 显式在调用点构造，副作用由调用点直接承担 |
| 可变参数类型模型 | 位置变参默认收集为异质元组，拓展变参收集为具名异质匿名结构体，支持 trait 协议定制 | 模板参数包（编译期展开）或 C 风格 `...` | 省略号 `...` 依赖 `<stdarg.h>` 运行时读取，不保留逐项静态类型 | Rust 通过宏／切片、Zig 通过 `comptime` 元组或结构体字面量表达 |
| 显式命名供应覆盖范围 | 统一覆盖 `optional`、`implicit`、位置变参整包与拓展变参整包 | 仅支持位置顺序的默认实参（无语言级命名实参） | 无语言级命名实参 | 通过具名结构体字面量初始化字段显式表达 |

相关语言规范参考：[C++ default arguments](https://eel.is/c++draft/dcl.fct.default)、[C11 §7.16](https://www.open-std.org/jtc1/sc22/wg14/www/docs/n1570.pdf)、[Zig functions](https://ziglang.org/documentation/master/#Functions)。

## 运行时实现设计引导

运行时调用准备代码生成（code generation / lowering）必须忠实保留参数供应的互斥性、求值顺序、异常清理与布局分离语义。

### 1. 直接供应与缺省供应的严格互斥

调用准备计划必须在运行之前（编译期绑定阶段）就静态确定每一个形参究竟走哪一条路径（显式供应、收集协议、`implicit` 协议或默认表达式）。严禁把带有默认值的参数实现成“总是先计算默认值写入槽位，再用显式值覆盖”的低效且破坏语义的写法——那样不仅浪费计算，更会错误触发本不该发生的默认计算与临时资源构造。

### 2. 收集临时量的增量所有权与失败回滚

在逐项计算位置变参或拓展变参的输入时，运行时必须维护清晰的增量所有权边界：

1. 每成功求值一项实参，就将该项的所有权责任登记到收集暂存区（staging slots）；
2. 若第 $k$ 项实参求值过程中发生错误传播、契约检查失败或提前控制转移，清理路径**只能**按逆序清理已经取得责任的前 $k-1$ 项，不得触碰尚未初始化的第 $k$ 项及后续槽位；
3. 当完整收集包构造完毕并交付给目标形参后，所有权责任一次性转交给被调函数的参数资源契约接管，暂存槽不再保留终结责任。

绝不能出现临时暂存项与最终收集包字段同时各自持有一份析构责任（导致双重 `Drop`）的情况。

下表以一个混合了锚定参数、属性收集、位置展开和依赖默认值的扩展调用为例，给出运行时在每个检查点发生失败（错误传播或契约检查失败）时的精确清理清单：

| 执行检查点 | 已就绪并持有责任的槽位 | 若当前检查点失败，运行时必须执行的清理动作 | 尚未初始化（严禁清理）的槽位 |
|---|---|---|---|
| 1. 求值第 1 个属性 `label: make_label()` | 无 | 仅清理 `make_label()` 内部局部资源 | `label`、展开项、`enabled`、所有默认值 |
| 2. 求值位置展开 `...make_handles()` | `props_staging.label` | 清理 `props_staging.label` | 展开元组各元素、`enabled`、所有默认值 |
| 3. 求值第 2 个属性 `enabled: check_flag()` | `props_staging.label`、`items_staging[0..k]` | 按逆序清理 `items_staging[k-1..0]`，再清理 `props_staging.label` | `enabled`、所有默认值 |
| 4. 补齐依赖默认值 `.limit = compute_limit(...)` | 全部显式参数与已装配收集包 | 清理已绑定的显式拥有型实参与收集包，以及更早完成的前序默认值 | `.limit` 及后序默认值 |
| 5. 检查被调函数 `requires` 前置条件 | 全部形参（显式 + 收集 + 缺省） | 清理全部尚未交付给函数主体的形参责任；不进入被调函数主体 | 无（全部形参已就绪） |

### 3. 缺省值的分阶段顺序求值与生命周期保持

在全部显式实参完成求值并绑定之后，运行时按形参声明的依赖顺序逐一执行阶段合法的默认计算：先将前序缺省结果绑定到位，再计算依赖它的后序默认表达式。即使底层代码生成采用了寄存器传参、拷贝省略（copy elision）或直接构造到目标槽位（in-place construction），也必须保持上述逻辑次序以及每一个临时量和指针观测的有效期。

### 4. 源码求值次序与目标内存布局的解耦

对于收集包（尤其是属性收集生成的匿名结构体或具名记录类型），运行时必须严格区分两个独立维度：

- **源表达式计算次序**：完全由调用点源码从左到右的书写顺序决定；
- **目标包字段内存布局**：完全由目标类型的对齐与布局规则决定。

后端或布局器为了满足对齐要求、减少填充字节而重排结构体字段的内存偏移，**绝不授权**重排调用点属性表达式的求值顺序、I/O 输出、内存写入或提前失败时机。收集暂存槽必须独立追踪哪些字段值已经成功就绪以及哪些责任已移入最终聚合包。

### 5. 属性输入按名称取得目标字段类型上下文

在属性收集过程中，每一个 `name: expr` 属性项必须依据**字段名称 `name`**从目标类型中查得其预期类型上下文，而不能按照该属性在调用花括号中的出现序号去匹配目标字段。

例如，下列代码中调用点先书写 `right: false`、再书写 `left: true`，因此先计算 `right`，再计算 `left`，但最终交付给 `inspect` 的收集包仍严格采用 `Config` 自身的字段布局：

```flurry
comptime fn schema(...fields: T) -> T where T { fields }
const MODEL = schema { left: true, right: false };
typealias Config = MODEL'type;

comptime fn inspect(...fields: Config) -> bool {
    fields.left and not fields.right
}
const answer = inspect { right: false, left: true };
```

需要准确界定这一规则的适用范围：

- 该规则专门作用于**属性收集过程**（扩展调用中的 `name: value`）；
- 它**不意味着**通过 `.fields = existing_record` 直接把已经构造好的记录值供应给形参时，可以跳过常规的类型相等检查或静默重排字段类型；
- 泛型包构造调用（如上例 `schema { ... }` 或直接返回泛型包的调用）仍可以从外层调用上下文获得预期类型，并在构造收集包时直接采用该预期类型的字段布局。

## 编译器实现引导

编译器前端与 elaboration 阶段应当为每一次调用建立一张显式的**“形参 → 供应来源”映射表（Parameter-to-Source Map）**。表中每一条记录至多允许一个最终供应来源：显式实参值、收集计划（位置或属性）、`implicit` 协议输出或默认表达式。

### 推荐编译流水线（7 步法）

1. **签名索引构建**：读取被调函数签名，建立形参名称索引与位置索引，明确区分每个形参的类别（锚定、`optional`、位置变参、拓展变参、`implicit`）以及阶段（`comptime` / `runtime`）与特殊角色。
2. **显式输入绑定**：扫描调用点的位置实参、展开实参、命名实参（`.name = expr`）与属性项（`name: value`）；对命中 `.name = expr` 的收集形参立即登记“直接整包供应”，并关闭该位置的收集入口。
3. **冲突与归属校验**：立即拒绝重复供应同一形参、使用未知参数名、对同一收集形参混用整包供应与逐项收集，以及无法归属到任何合法形参或收集入口的多余输入。
4. **默认表达式定义检查与依赖建图**：在函数定义作用域中对每个 `optional` 参数的默认表达式执行名称解析与类型检查，构建前序形参依赖图并拒绝任何前向或循环依赖。
5. **runtime 默认值行为验证**：对所有 runtime 默认计算执行完整调用图的 P3 稳定观测检查与有限完成检查，涵盖 staged `comptime` 参数依赖、`inline` 控制流、模式转换、数据 `const`、指针观测、回调代码身份快照／循环不动点、具体 trait 实现证据，以及实际发生的隐式适配与资源清理（`Drop`）。
6. **阶段分派与规范化**：依据既定阶段规则执行或保留 `comptime` 输入；对 `where` 子句的默认值执行编译期 normalization／defer 政策，不与 runtime P3 检查混为一谈。
7. **生成调用准备计划**：产出完整的[调用准备计划](calls-and-returns.md)，在计划数据结构中分别保留显式输入的**源码求值次序**与缺省补齐的**形参依赖次序**，供后续资源分析、契约检查与代码生成消费。

### 形参供应唯一性状态机

建议在编译器内部为每个形参槽位显式维护 6 种供应状态，以结构化地保证“至多一个最终供应来源”不变量：

| 状态 | 含义 | 允许的合法转移 | 非法冲突转移（须报错） |
|---|---|---|---|
| `未供应`（Unassigned） | 初始状态，尚未收到任何输入 | → `直接供应`、`收集中`、`待默认`、`待 implicit` | 绑定结束时锚定参数仍处于此状态 |
| `直接供应`（DirectlySupplied） | 已收到唯一位置实参或 `.name = expr` 整包／显式值 | → `已完成`（通过类型／阶段／契约检查后） | 再次收到显式供应，或收到收集项 |
| `收集中`（Collecting） | 正在接收位置输入、展开项或属性项 | → `收集中`（追加项），收集结束后 → `已完成` | 收到同一形参的 `.name = expr` 直接整包供应 |
| `待默认`（PendingDefault） | `optional` 参数未被显式覆盖，等待补齐默认值 | 所有前序依赖进入 `已完成` 后 → `已完成` | 依赖后序未声明参数，或默认计算违反 P3／有限性 |
| `待 implicit`（PendingImplicit） | `implicit` 参数未被显式覆盖，等待协议供应 | elaboration 协议供应成功且校验通过后 → `已完成` | 协议无法唯一解析上下文实例 |
| `已完成`（Resolved） | 供应来源与绑定表达式均已静态确定 | 终态（进入调用准备计划） | 任何后续重复写入 |

静态阶段负责完成状态机转移并唯一确定供应来源；runtime 阶段仅负责按调用准备计划执行已选定来源中的实际计算，不再做任何动态来源分派。

### 复杂度与诊断质量要求

- **时间复杂度**：在未触发自定义 elaboration 收集协议或 `implicit` 搜索的常规调用中，将 $n$ 个调用点输入映射到 $m$ 个形参可以在 $O(n + m)$ 时间内完成；自定义协议执行、trait 选择、循环代码不动点以及 P3／资源证明的成本按各自分析预算单独计费。
- **精确诊断定位**：
  - 当发生供应冲突（重复命名供应、位置收集与整包供应混用）时，诊断信息必须同时指向**两个相互冲突的供应来源**在源码中的具体位置；
  - 当默认表达式未通过 P3 稳定观测、有限完成或清理检查时，诊断必须沿调用链精准指明**违反行为要求的实际操作**（例如具体的外部写入、I/O 调用、未证有限的回边／递归、未知来源的回调调用或带副作用的 `Drop` 实现），而不是仅在函数头报出一个笼统的“默认值不合法”错误。

下表给出核心诊断场景的必备信息契约：

| 违规类别 | 诊断主定位 | 诊断辅助定位与必须说明的事实 |
|---|---|---|
| 重复命名供应（`.x = a, .x = b`） | 第二次 `.x = b` 位置 | 指向第一次 `.x = a` 位置，说明该形参已被唯一供应 |
| 整包供应与收集混用 | 冲突的 `.pack = ...` 或多余收集项 | 同时标出已建立的收集入口与直接整包供应入口，说明两者互斥 |
| 未知命名实参（`.typo = v`） | `.typo` 标识符 | 列出可按名供应的合法形参集合（不含普通锚定参数） |
| 默认表达式前向依赖 | 违法的后序形参引用 | 标出该后序形参的声明位置，说明默认值只能引用前序声明 |
| 默认计算违反 P3 稳定观测 | 实际发生外部写入／I/O 的表达式 | 若经由辅助函数／闭包／`Drop` 触发，展示从默认表达式到违规操作的完整调用链 |
| 默认计算缺少有限完成证据 | 未证明终止的循环回边、递归边或未知回调调用 | 明确指出无法证明有限的具体循环或调用节点，而非仅报告顶层默认值失败 |
| `comptime`／值子句阶段或域不匹配 | 传入非法实参的位置 | 标出目标形参或值子句的声明阶段／值域，区分类型实参与值实参 |
