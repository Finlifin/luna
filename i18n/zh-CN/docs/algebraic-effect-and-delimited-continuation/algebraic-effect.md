# 操作声明与直接处理

**语言：** [English](../../../../docs/algebraic-effect-and-delimited-continuation/algebraic-effect.md) · 简体中文

## Intro

效应操作（effect operation）为计算过程留出一个可由外部调用环境回答的“接口空位”。函数在执行期间可以请求一个配置数值、提交一条审计记录，或委托外部完成某项 I/O 动作，而无需将具体实现写死在函数体内；具体的响应方式则由安装在调用链外围的 handler 决定。

本篇聚焦于代数效应体系中最基础、也最常用的形态——**操作声明与同步直接处理（direct handling）**。在直接处理模式下，handler 分支计算并交回操作签名规定的结果 `Y`，被处理主体随即从请求点之后继续执行。由于分支自身运行在当前 handler 的外层环境中，它可以继续请求外层效应（包括同名效应），从而将多层处理逻辑以可组合的方式串联起来。本篇同时详细规定部分处理与转发规则、handler 借用外围指针来源的资源稳定性边界，以及 `inline effect` 的联合展开与物化消除契约。

## 语法

~~~text
algebraic_effect -> async? inline? effect id(parameter*) (-> result)? clauses?
effect_enum -> effect enum id clauses? { effect_variant* }
effect_variant -> attribute* async? inline? id(parameter*) (-> result)?
effect_type -> #expr expr
perform_effect -> expr#
effect_handle -> expr# { case_arm* }
case_arm -> pattern => (block | statement)
resume_statement -> resume expr? (while expr)?
~~~

书写规则与语法边界如下：

- **独立声明**：`algebraic_effect` 不包含函数体，必须以分号 `;` 结尾；省略 `-> result` 时，该操作的结果类型 `Y` 为 `void`。
- **操作组声明**：`effect_enum` 使用花括号包裹多个 `effect_variant`，各项之间以逗号 `,` 分隔。与普通 `enum` 声明数据载荷变体不同，`effect enum` 中的每一项都是一个完整的操作签名，可拥有各自独立的参数列表、返回类型以及 `async` / `inline` / 自定义属性修饰。
- **调用与安装**：发起操作请求采用后缀 `#`（如 `read_number()#` 或 `Report.count()#`）；安装 handler 采用后缀 `# { ... }`，分支沿用通用模式匹配语法 `pattern => (block | statement)`，并支持前置 guard 与局部绑定。

## 正式定义

### 操作、操作组与允许行

效应声明在类型系统中引入具名操作身份，其核心规则如下：

1. **独立操作与操作组展开**：每个独立操作实例构成效应行中的一个独立标签。`effect enum` 将一组相关操作打包为逻辑分组：`E.v` 精确指代组 `E` 中的单个操作 `v`，而直接书写 `E` 则表示请求整组操作所构成的行集合。即便以组名 `E` 声明允许行，编译器在每个请求点与 handler 分支处仍分别按单个操作 `E.v` 的签名严格检查实参类型与返回类型 `Y`。
2. **参数化操作的完整实例身份**：带有 `where` 类型参数或编译期值参数的效应操作按**完整实例**区分身份。两个请求是否指向同一个操作标签，取决于其声明身份与全部类型/值实参的语义等价性，绝不能仅凭源码标识符名称做表面比对。例如 `effect emit(x: T) where T;` 在 `T = u32` 与 `T = str` 下代表两个不同的操作实例，可以同时出现在同一效应行中并分别被不同 handler 拦截。
3. **允许行与多次请求**：函数签名中的允许行（如 `-> #[read_number] u32`）声明主体**可能**请求哪些操作入口，而非强制要求执行次数。主体完全可以发出零次、一次、两次或在循环中发出任意多次请求；同一函数体内的顺序组合在共同允许环境下检查，**不会因为多次调用同一个操作而复制效应行中的标签**。

下表汇总了声明形态、行引用方式与标签身份判定的完整对应关系：

| 声明形态 | 示例 | 允许行写法 | 身份唯一性判定依据 |
|---|---|---|---|
| **单态独立操作** | `effect tick() -> u64;` | `#tick` 或 `#[tick]` | 定义包 + 声明身份 |
| **参数化独立操作** | `effect emit(value: T) where T;` | `#[emit<u32>, emit<str>]` | 定义包 + 声明身份 + 归一化后的全部类型/值实参 |
| **操作组单项** | `effect enum Log { info(msg: str), warn(msg: str), }` | `#Log.info` 或 `#[Log.info]` | 组声明身份 + 变体身份 + 组实参（若有） |
| **操作组整组** | `effect enum Log { ... }` | `#Log` | 展开为该组全部变体完整实例的集合 |

#### 同名 Occurrence 的层级顺序规则

与错误行（无重复集合语义）不同，效应行是有序的多重层视图——同一操作标签可以嵌套安装多个 handler，每一层形成一个独立的 **occurrence**：

- 最内层 `expr# { op(...) => ... }` 拦截主体中发出的 `op(...)#`（记作 occurrence 0）；
- 该 handler 分支体内部若再次发出 `op(...)#`，因为分支体位于当前 handler 的**外层环境**，请求自动路由到紧邻的外层 `op`（记作 occurrence 1）；
- 若高阶函数 `apply(f: fn() -> #E u32)` 在内部安装了 `op` 的处理器，而调用方把 `#op` 实例代入开放行参数 `E`，`f()` 中发出的 `op()#` 仍按调用方交付的词法 evidence 路由至调用方外层，**绝不被 `apply` 内部同名处理器意外劫持**（详见 [Handler 的类型与恢复契约](../type/handlers.md)）。

### 直接分支的返回与执行边界

设某效应操作的签名为接收参数 `X` 并返回结果 `Y`。当某个 handler 分支以直接形式处理该请求时，必须遵守以下四条控制与类型契约：

| 规则维度 | 规范要求 | 说明与常见误区 |
|---|---|---|
| **结果交付（`Y`）** | 直接分支不取得 continuation，必须以类型为 `Y` 的值结束 | 分支块的最终表达式值返回至主体请求点；分支内部也可使用 `resume expr;`（或对 `void` 操作写 `resume;`）提前交付 `Y` 并立即结束当前分支 |
| **外层环境执行** | 分支体在当前 handler **安装位置的外层效应环境**中执行 | 若分支体内部再次发起同名请求（如处理 `read_number` 的分支再次调用 `read_number()#`），请求会路由到更外层 handler，**绝不会重新进入当前 handler 自身** |
| **深层持续有效** | 主体在请求点取得 `Y` 并恢复执行后，仍处于**同一个当前 handler** 的覆盖范围内 | 处理完第一次请求不会卸载该 handler；主体随后发起的第二、第三次请求依然交由同一 handler 拦截 |
| **显式非局部控制** | 分支内合法词法作用域中的 `return`、`break`、`continue` 保留各自的词法目标 | 当目标要求退出正在被处理的主体（例如跳出安装者外围的循环或直接从安装函数返回）时，必须经由控制后端执行对应的退出与资源清理协议，**绝不能**将 `return`/`break`/`continue` 静默重写为一次普通操作返回 `Y` |

#### 直接分支内四种控制结束方式精确对照

为了避免混淆 `resume`、普通块尾表达式、`return` 与 `break`/`continue`，下表列出它们在直接分支内的精确效果：

| 分支内结束形式 | 交付值类型 | 被处理主体是否继续 | 清理与控制流目标 |
|---|---|---|---|
| **块尾表达式 `expr`** | 操作结果 `Y` | 是，从请求点继续执行 | 仅清理当前分支局部资源，把 `Y` 写回请求点 |
| **`resume expr;` / `resume;`** | 操作结果 `Y` | 是，从请求点继续执行 | 立即提前结束当前分支并清理分支局部资源，把 `Y` 写回请求点 |
| **`return expr;`** | 安装函数的返回类型 | 否，主体被中止退出 | 依次清理分支局部资源、主体内尚存资源及安装函数局部资源，直接从安装函数返回 |
| **`break lbl;` / `continue lbl;`** | 循环目标契约类型（或 `void`） | 否，主体被中止退出 | 依次清理分支局部资源、主体及被跨越的中间处理层资源，跳转至词法外围循环 `lbl` |

### 借用外围指针来源与安装期稳定性

在系统编程中，直接 handler 分支常常需要读写安装者作用域中的局部状态。当前资源检查明确支持直接分支借用安装者的已知指针来源，同时将**指针槽的稳定性约束精确限定在处理器生效期间**——安装之前或 handler 完成之后对该指针变量执行直接改绑（rebinding）是完全合法的：

```flurry
effect touch() -> bool;

fn example() -> bool {
    var left = false;
    var right = false;
    var target = left.ref;
    let result = touch()# {
        touch() => do { target.* = true; target.* },
    };
    target = right.ref;
    target.* = true;
    result and left and right
}
```

上例中：
- 在 `touch()# { ... }` 生效期间，`target` 稳定指向 `left`，分支通过 `target.* = true` 写入 `left` 并读回 `true`；
- 在 handler 结束后，将 `var target` 改绑为 `right.ref` 并写入 `right` 不违反安装期稳定性，最终 `result and left and right` 求值为 `true`。

关于指针槽稳定性、聚合更新与别名暴露的精确边界如下：

| 场景 | 是否允许 | 判定规则与依据 |
|---|---|---|
| **安装前改绑指针槽**（如 `target = a.ref;` 后再安装） | 允许 | 稳定性窗口尚未开始，安装时锁定进入窗口那一刻的已知来源 |
| **安装完成后改绑指针槽**（如 handler 返回后 `target = right.ref;`） | 允许 | 稳定性窗口已关闭，后续改绑不影响已结束的 handler 环境 |
| **安装期间写入指针指向的标量**（如 `target.* = true;`） | 允许 | 指针槽自身指向不变，写入目标满足常规借用与存活检查 |
| **安装期间更新聚合中非指针/非代码的数据字段** | 允许 | 不改变相邻指针字段的来源追踪信息 |
| **安装期间直接改绑指针槽或整体覆写含指针槽的聚合** | 拒绝 | 依赖尚未完善的 handler 环境写回契约，可能破坏活动处理器的来源一致性 |
| **取得捕获指针槽自身的地址（如 `target.ref`）** | 受外围地址暴露检查约束 | 可能留下跨越安装边界的间接别名写通道，不能跳过外围作用域别名检查 |

1. **安装期间禁止替换指针槽**：在 handler 仍处于生效期间，直接替换指针槽本身或整体替换包含该指针槽的聚合值，依赖尚未完善的 handler 环境写回契约，当前规范予以拒绝；但仅仅更新聚合中**不含指针且不含代码对象**的普通数据字段，不会替换相邻指针字段的来源，因此是允许的。
2. **外围地址暴露检查保持严格**：如果程序取得了捕获指针槽自身的地址（例如 `target.ref`），可能产生跨越 handler 安装边界的间接别名写路径，因此检查器继续对其执行外围作用域地址暴露检查。
3. **来源追踪与目标存活正交**：来源稳定性检查与目标生命周期存活检查彼此独立；把稳定性要求精确收敛到安装区间，**绝不意味着**放松局部地址逃逸检查。

下面给出一个展示安装期间聚合纯数据字段更新合法、而安装期间改绑指针槽被拒绝的边界示例：

```flurry
effect touch() -> bool;

struct State {
    count: u32,
    flag_ptr: *bool,
}

fn valid_data_field_update() -> bool {
    var flag = false;
    var state = State { count: 0u32, flag_ptr: flag.ref };
    let ok = touch()# {
        touch() => do {
            state.count += 1u32;
            state.flag_ptr.* = true;
            state.flag_ptr.*
        },
    };
    ok and flag and (state.count == 1u32)
}
```

在 `valid_data_field_update` 中，`state.count` 是普通标量字段，更新它不会替换 `state.flag_ptr` 的指针来源，因此检查通过。相反，若在 `touch()` 分支中直接执行 `state.flag_ptr = other.ref;` 或整体替换 `state = ...`，则会在安装期稳定性检查中被拒绝。

### 闭包内部安装处理器与跨闭包效应边界

闭包内部同样可以安装直接处理器，并访问闭包捕获值或实参指向的 `Copy` 标量存储（包括聚合输入中的指针字段）。其检查规则分为两层：

1. **闭包定义端与调用端分工**：闭包体按条件输入完成局部检查；调用者在每次调用闭包时再结合实际传入或捕获的目标核验完整内存访问与目标存活。形成一个闭包本身并不构成“其捕获指针目标永远存活”的证明。处理器既不取得这些外部目标的所有权，也不会在退出时析构它们。若在两次闭包调用之间改绑了捕获指针变量，下一次调用安装处理器时会观察到更新后的新来源；但这种**调用间更新**不等于允许在**同一次安装生效期间**改绑指针槽。
2. **封闭闭包隔离外层效应行**：跨闭包调用边界的效应借用要求完全由**闭包自身的向外效应行**决定。即使外围函数允许某些额外效应，只要该闭包自身不向外请求这些效应，就不会无端提高该闭包对捕获值和指针实参的借用要求；同理，在闭包内部已经完整处理掉的效应也不会向外传播到调用者。目标存活检查依然严格执行，而真正向外声明并发出效应请求的闭包仍须遵守对应的 handler 借用契约。

```flurry
effect touch() -> bool;

fn closure_example() -> bool {
    var flag = false;
    let target = flag.ref;
    let callback = || {
        touch()# { touch() => do { target.* = true; target.* }, }
    };
    let result = callback();
    result and flag
}
```

在 `closure_example` 中，`touch` 已在 `callback` 内部完全消去，`callback` 对外的效应行为空，因此调用方无需为 `touch` 提供任何处理环境，同时 `target.* = true` 对 `flag` 的修改在调用点完成完整存活与访问核验。

### 错误值属于操作结果契约

代数效应与错误限定类型（`!E T`）遵循严格的契约正交性：

- **合法嵌套**：效应操作完全可以将 `!E T` 声明为自身的结果类型 `Y`（例如 `effect try_read() -> !InputErr u32;`）。在此契约下，handler 分支返回 `error InputErr.Missing` 属于一次**完全正常的操作结果交付**；随后由主体在请求点按普通错误语义自行决定使用 `!` 传播或 `! { ... }` / `match` 消去。
- **严禁越界混淆**：如果操作声明的结果类型 `Y` 是普通类型 `u32`（不含 `!InputErr`），handler 分支绝不能返回 `error InputErr.Missing` 并期望外层函数自动接收该错误。安装效应处理器不会使错误值绕过操作的结果类型检查，也绝不会把错误标签混入效应行中。

### 部分处理与向外转发

当一个 handler 仅匹配某个操作的部分输入模式，或包含可能求值为 `false` 的匹配 guard 时，即构成**部分处理（partial handling）**：

1. **必须存在合法外层入口**：未被当前 handler 覆盖的请求（无论因模式未匹配还是 guard 失败）必须转发至外层合法入口。如果当前位置的外层效应行不提供对应操作，编译器必须静态拒绝该程序，**绝不能**把“没有匹配分支”当作隐式成功或静默返回默认值。
2. **转发保留深层重装关系**：被转发的请求在外层处理完毕并交付 `Y` 后，主体在请求点之后恢复执行时，**仍然处于当前内层 handler 的保护下**。一次转发不会卸载内层 handler；主体后续发出的下一次请求依然优先由内层 handler 尝试匹配。
3. **候选失败与载荷所有权**：当内层某个分支的模式或 guard 失败时，必须先撤销该候选引入的局部绑定，再将原始请求载荷完整转发给外层入口，既不能重复求值请求实参，也不能为了转发而隐式将拥有型（owned）载荷变成 `Copy`。

### Inline Effect 与联合展开

`inline effect` 声明表达内联优化意向：编译器可以联合展开调用方、被调用计算与 handler，将效应请求直接消解为调用点内的局部控制流与模式匹配；当由于动态边界、递归或展开预算无法完成内联时，程序必须无缝回退到兼容的普通 evidence 路径。**`inline` 仅影响执行表示，绝不改变捕获许可、`async` 子工作归属、`direct_passing` 的安装时求值契约，也不改变任何可观察的求值次数与析构顺序。**

#### 部分 Direct Handler 的内联与转发语义

如下例所示，内层 `filtered` 只拦截 `ask(true)` 并返回 `false`，其余请求（如 `ask(false)`）转发给外层 `entry`。一次转发绝不卸载内层，因此第三次 `ask(true)#` 仍由 `filtered` 回答：

```flurry
inline effect ask(value: bool) -> bool;

inline fn produce() -> #ask bool {
    let a = ask(true)#;
    let b = ask(false)#;
    let c = ask(true)#;
    not a and b and not c
}

inline fn filtered() -> #ask bool {
    produce()# { ask(true) => false, }
}

fn entry() -> bool {
    filtered()# { ask(value) => not value, }
}
```

`entry()` 的结果为 `true`（`a = false`、`b = true`、`c = false`）。当前可选展开器将此类部分 direct handler 降码为有序模式匹配链与末尾的外层转发分支：候选失败先撤销绑定，转发交付原载荷，既不重跑请求实参也不将拥有型载荷悄悄变为 `Copy`。若内层或外层分支对安装者外围循环执行 `break` / `continue`，仍严格按原词法目标依次清理被退出的生产者和全部中间处理层。

#### 封闭 Direct Inline Effect 的优化展开规则

当前可选优化入口（命令行通过 `--interpret entry --inline-functions --copy-protocol Copy --drop-protocol Drop` 显式启用，其中协议名按实际源定义填写）已完整支持**封闭的 direct inline effect**，其转换管线遵守以下不变量：

1. 先展开普通的 `inline` 被调用者，再将效应请求替换为经**卫生重命名（hygienic renaming）**的局部 `match`；
2. 每次请求严格保留**一次**参数求值；handler 分支可正常读写安装位置的外层局部绑定；
3. 显式 `resume` 通过该请求私有的结果边界提前交付 `Y`，只结束当前分支，不影响后续请求继续由同一 handler 响应；
4. `return`、`break` 与 `continue` 各自保持原函数或外围词法循环目标，**绝不被 `resume` 的结果边界误捕**；
5. handler 自身的局部循环，以及分支体内已展开的 `inline`/`quote` 调用，均保留各自独立的局部退出与清理边界；不含效应的闭包保留独立调用边界及捕获责任；
6. 转换完成后必须重新执行完整资源检查，并重新发布析构清理计划。

#### Staged `quote` 与带 `comptime` 参数的 `inline fn` 物化消除

在含编译期分阶段的程序中，早期 elaboration（`BodyIr`）尚未完成主体展开，因此物化阶段会在 staged 输入与具体类型就绪后再次尝试封闭 direct inline handler 的消除：

| 场景 | 物化阶段的展开与回滚契约 |
|---|---|
| **带 `comptime` 参数的 `quote` 调用** | 无需依赖外部 `--inline-functions` 入口；在 staged 输入、quote 主体与具体类型物化完成后直接尝试消除封闭 direct inline handler。请求与 handler 共同替换为局部控制流，新生成的返回存储进入实例图，随后执行资源检查与清理规划。嵌套 staged `quote` 中的部分 handler 可继续转发到外层安装；展开后的提前 `return` 严格按 **Sink → 载荷 → Producer → 转发层 → 调用者** 的顺序离开资源作用域。若计算中仍调用未展开的普通效应函数，则保留完整安装与该函数调用。任何失败候选新增的返回存储、源码标记与身份分配必须全部回滚，绝不污染生成图。验收必须同时验证物化 IR 中已无安装/请求节点以及优化前后析构事件顺序完全一致——**仅检查运行返回值不足以证明调度已消除**。 |
| **带 `comptime` 参数的普通 `inline fn`** | 在 `comptime` 输入绑定完成后重试主体展开，再由同一物化过程消除封闭的 inline handler。普通 runtime 实参仍按调用规则求值一次且先于前置条件检查；展开后完整保留前后置条件、trait 接口契约及拥有型参数的清理责任。嵌套的 staged inline 调用，以及其主体内的普通 inline 直接调用、泛型调用和具体 trait 方法调用均可继续展开（方法展开合并接口与实现契约，并维持接收者及载荷清理次序）。普通 `inline fn` 保留普通函数身份：遇到直接递归、相互递归或达到展开深度上限时，保留已完成输入绑定的 runtime 调用（这与 `quote` 函数要求必须展开的语义明确区分）；若该递归调用仍包含效应，相应 handler 也随之保留合法执行路径。 |

下面是一个带 `comptime` 参数的 `inline fn` 配合 `inline effect` 物化消除的典型示例：

```flurry
inline effect deliver(value: bool) -> bool;

inline fn produce(comptime enabled: bool, value: bool) -> #deliver bool {
    if enabled { return deliver(value)#; }
    false
}

fn entry() -> bool {
    produce(true, true)# {
        deliver(value) => do { resume value; },
    }
}
```

这里先完成 `enabled = true` 的编译期绑定，再将 `produce` 的主体接入调用点，最后把 `deliver(value)#` 与 handler 联合消解为局部结果交付。该物化补全限定于 staged inline 展开链；其他普通调用仍由前述可选优化入口处理。

#### Runtime 分支选择已知 Inline 候选

在 staged inline 主体中，被调用的普通 `inline` 目标甚至可以由 runtime 的 `if`、`when`、`match` 或代码块动态选出。选择条件仍在 runtime 执行，但物化阶段会分别展开各个已知候选，再尝试消除外层 handler。沿用上面的 `deliver`：

```flurry
inline fn positive(value: bool) -> #deliver bool { deliver(value)# }
inline fn negative(value: bool) -> #deliver bool { deliver(not value)# }

inline fn choose(comptime enabled: bool, flag: bool, value: bool) -> #deliver bool {
    if not enabled { return false; }
    let action = if flag { positive } else { negative };
    action(value)
}

fn run(flag: bool) -> bool {
    choose(true, flag, true)# {
        deliver(value) => do { resume value; },
    }
}
```

`run(true)` 返回 `true`，`run(false)` 返回 `false`。其关键语义边界如下：
- 仅当**全部已知候选**均可合法展开时，生成图才能同时消除函数调用与外层 handler 调度，并在运行时只执行被选中的分支；
- 选择作用域内部的局部资源先于实参求值完成清理，实参严格只求值一次；handler 的 `resume` 与提前 `return` 各自维持原有退出目标与析构次序；
- 若候选集合中只要有**哪怕一个**仍是普通非 inline 效应函数，就必须保留完整 handler 与必要调用，绝不能因为某次运行恰好走了可展开分支就删去另一分支所需的处理能力。

#### 嵌套封闭安装与槽位子集重排映射

对于嵌套的 inline handler，展开器采取**自内向外**的策略：可独立封闭的内层安装先完成展开，再尝试展开外层安装。例如下例中，内层虽然位于允许 `poll` 的词法环境中，但实际只请求自己处理的 `read`，因此内外两层都可以完全展开：

```flurry
inline effect read() -> bool;
inline effect poll() -> bool;

inline fn nested() -> #poll bool {
    let inside = read()# { read() => true, };
    inside and (poll()#)
}

fn entry() -> bool {
    nested()# { poll() => true, }
}
```

展开过程中必须核对内层的完整效应行、槽位编号及操作身份。若内层实际请求了外层操作，或需要经由未展开 callee 的动态效应路由，则保留相应安装；已独立成功的内层展开结果可以保留，外层尝试失败仅回滚外层本次产生的代码与元数据，绝不撤销有效的内层展开结果。

同样，被调用者可以只使用调用方效应行的一个子集，或以不同顺序列出这些操作：

```flurry
inline fn only_poll() -> #poll bool { poll()# }
inline fn wider() -> #[read, poll] bool { only_poll() }

fn mapped_entry() -> bool {
    wider()# { read() => false, poll() => true, }
}
```

在 `only_poll` 中，槽 0 对应的是 `poll` 而非 `wider` 的槽 0（`read`）。展开器逐层组合 `EffectRun` 槽位映射表，并严格核对操作声明身份与类型实参，确认无误后才选择对应的 handler 模板。子集映射、顺序重排以及 `resume` 均不改变普通实参的求值次数和析构清理次序；一旦检测到错误槽位或不匹配的操作身份，该次安装尝试立即整体回滚，不发布任何半成品代码。

#### Inline 展开能力矩阵与回滚判定表

下表总结当前优化入口与物化阶段对各类 `inline effect` 形态的处理边界与原子回滚策略：

| 形态类别 | 是否执行联合展开 | 关键保留不变量 | 失败或超预算行为 |
|---|---|---|---|
| **封闭 direct `inline effect`**（经 `--inline-functions` 启用） | 是 | 参数单次求值、卫生重命名、局部 `match`、`resume` 私有边界、`return`/`break`/`continue` 词法目标、资源重检与析构计划重发布 | 整段安装回退至普通 evidence 路径，回滚全部局部身份与来源记录 |
| **带 `comptime` 参数的 `quote` 调用中的封闭 direct `inline effect`** | 是（物化阶段自动尝试，不依赖普通内联开关） | 嵌套部分 handler 转发与精确析构顺序（**Sink → 载荷 → Producer → 转发层 → 调用者**）；验收须检查物化 IR 无残留安装/请求节点 | 回滚候选新增的返回存储、源码标记与身份分配，生成图零污染 |
| **带 `comptime` 参数的 `inline fn` 展开链** | 是（含嵌套 staged inline、普通 inline 直接调用、泛型调用与具体 trait 方法调用） | 普通实参单次求值先于前置条件、合并接口与实现契约、直接/相互递归或超深度界限时保留普通 runtime 调用身份 | 保留已完成输入绑定的 runtime 调用与对应 handler |
| **Staged inline 内 runtime 选择的已知 inline 候选**（`if`/`when`/`match`/块） | 仅当全部候选均可展开时联合消除 | runtime 仍执行选择条件；选择作用域资源先于实参清理；实参只求值一次 | 只要存在任一非 inline 效应候选，整体保留完整 handler 与必要调用 |
| **嵌套封闭安装与子集/重排槽位** | 自内向外逐层展开并组合 `EffectRun` 槽映射 | 核对操作声明身份与类型实参；内层成功结果独立保留，不因外层失败被连带撤销 | 外层失败仅回滚外层代码与元数据；槽位/身份不匹配立即回滚 |
| **含未展开 effectful callee、外层效应行依赖、direct passing / capturing / async 或带效应闭包** | 否（当前实现范围之外） | 保持完整语言级语义契约不变 | 无损保留普通执行路径 |

> **当前实现范围说明**：当前可选转换尚未覆盖含外层效应行依赖的复杂展开、跨越未展开 effectful callee 的边界、direct passing / capturing / async 路径以及带效应闭包或复杂嵌套效应的统一消除；遇到这些情形或候选展开预算耗尽时，整段安装完整保留普通执行路径，并回滚已尝试生成的局部身份与来源记录。这属于当前优化器的实现范围限制，不改变上述任何语言级语义契约。

## 常见示例

### 示例一：用同一主体连接两种不同处理方式

主体函数只声明对 `read_number` 的抽象需求，完全不耦合具体数据来源：

~~~flurry
effect read_number() -> u32;

fn twice_input() -> #[read_number] u32 {
    let number = read_number()#;
    number * 2u32
}

test swap_handlers {
    let first = twice_input()# { read_number() => 7u32, };
    let second = twice_input()# { read_number() => 11u32, };
    println("{} {}", first, second);
}
~~~

输出 `14 22`。无需修改 `twice_input` 的任何一行代码，测试、硬件驱动或配置文件都可以为其供应不同的处理行为。

### 示例二：操作组中各项拥有独立签名

`effect enum` 将一组相关操作组织在同一命名空间下，同时允许每个变体独立规定参数与返回值：

~~~flurry
effect enum Report {
    count() -> u32,
    message(text: str),
}

fn report_twice() -> #Report u32 {
    Report.message("begin")#;
    let count = Report.count()#;
    Report.message("end")#;
    count * 2u32
}

test effect_enum_group {
    let result = report_twice()# {
        Report.count() => 4u32,
        Report.message(text) => println("{}", text),
    };
    println("{}", result);
}
~~~

依次输出 `begin`、`end`、`8`。`message` 返回 `void`，`count` 返回 `u32`；操作组本身不要求所有操作共享相同的载荷或返回类型。

### 示例三：同名请求向外传递而不递归自身

由于分支体在当前 handler 的外层环境中执行，装饰器模式可以自然地拦截、变换并委托给外层同名 handler：

~~~flurry
effect read_number() -> u32;

fn twice_input() -> #[read_number] u32 {
    let number = read_number()#;
    number * 2u32
}

fn with_halved_input() -> #[read_number] u32 {
    twice_input()# {
        read_number() => {
            let original = read_number()#;
            original / 2u32
        },
    }
}

test same_name_outer_forwarding {
    let result = with_halved_input()# { read_number() => 12u32, };
    println("{}", result);
}
~~~

输出 `12`。内层分支向更外层发出 `read_number()#` 取得 `12u32`，将其减半得到 `6u32` 交付给 `twice_input`，随后 `twice_input` 乘以 2 返回 `12`。内层分支绝不会递归调用自身。

### 示例四：使用 `resume` 提前交付操作结果

在直接分支中，`resume` 仅提前结束本次请求的处理分支并把 `Y` 交回请求点，主体仍在同一 handler 保护下继续运行：

~~~flurry
effect scale(value: u32) -> u32;

fn use_scale() -> #[scale] u32 {
    let first = scale(0u32)#;
    let second = scale(4u32)#;
    first + second
}

test early_resume_in_direct_arm {
    let result = use_scale()# {
        scale(value) => {
            if value == 0u32 { resume 1u32; }
            value * 2u32
        },
    };
    println("{}", result);
}
~~~

输出 `9`（第一次请求命中 `resume 1u32;` 交付 `1`，第二次请求执行 `4u32 * 2u32` 交付 `8`）。若将上例中的 `resume 1u32;` 替换为 `return 1u32;`，则会直接从 `early_resume_in_direct_arm` 函数返回（而不是向 `first` 交付 `1`），二者的词法与控制流语义严格区分。

### 示例五：操作返回一个错误限定值（与非法错误返回对照）

当操作签名显式将 `!InputErr u32` 声明为结果 `Y` 时，handler 返回 `error InputErr.Missing` 完全合法，错误处理责任归属主体调用点：

~~~flurry
enum InputErr { Missing, }
effect try_read() -> !InputErr u32;

fn read_or_zero() -> #[try_read] u32 {
    let input = try_read()#;
    input! { .Missing => 0u32, }
}

test effect_returning_error_value {
    let result = read_or_zero()# {
        try_read() => error InputErr.Missing,
    };
    println("{}", result);
}
~~~

输出 `0`。这里 `try_read` 成功向主体交付了一个类型为 `!InputErr u32` 的值，随后由 `input! { ... }` 消去其中的错误。

**反例（编译器拒绝）**：若将操作签名改为不含错误限定的 `effect plain_read() -> u32;`，而 handler 分支仍尝试返回错误值：

~~~flurry
-- 非法示例：plain_read 承诺返回 u32，分支不能交付 !InputErr u32
effect plain_read() -> u32;

fn bad_handler() -> u32 {
    plain_read()# {
        plain_read() => error InputErr.Missing, -- 类型错误：期望 u32
    }
}
~~~

编译器直接拒绝该分支：效应安装不会隐式把 `InputErr` 注入外层错误行，也不会把错误值当作 `u32` 放行。

### 示例六：未覆盖分支且缺少外层供应（编译器拒绝）

部分处理必须依赖合法外层供应。若在封闭顶层环境中对某个操作仅覆盖部分输入且未提供兜底分支：

~~~flurry
effect check(flag: bool) -> u32;

fn incomplete_handler() -> u32 {
    -- 非法示例：flag == false 时无外层 check 入口可转发
    check(false)# {
        check(true) => 1u32,
    }
}
~~~

由于 `incomplete_handler` 的外层效应行不包含 `check`，当 `flag` 为 `false` 时缺少转发证据，编译器在静态检查阶段即拒绝该程序。

### 示例七：参数化操作按完整类型实例分流路由

带有 `where` 类型参数的效应操作按实例化后的完整类型标签区分身份，同一函数可以同时请求 `emit<u32>` 与 `emit<bool>` 并由各自独立的处理器拦截：

~~~flurry
effect emit(value: T) -> void where T;

fn emit_both() -> #[emit<u32>, emit<bool>] void {
    emit(42u32)#;
    emit(true)#;
}

test parameterized_effect_instances {
    (emit_both()# {
        emit<u32>(n) => println("u32: {}", n),
    })# {
        emit<bool>(b) => println("bool: {}", b),
    };
}
~~~

依次输出 `u32: 42` 与 `bool: true`。内层处理器仅消去 `emit<u32>`，对 `emit<bool>` 透明放行到外层处理器，两者绝不会因为共用源码名 `emit` 而混淆路由。

### 示例八：直接分支中的非局部 `break` 与词法循环目标清理

当直接分支内部使用 `break` 跳出安装者外围的带标签循环时，被处理主体剩余代码不再执行，且主体内已构造的局部资源按逆序完成析构：

~~~flurry
effect stop_if_zero(value: u32) -> u32;

struct ScopeGuard {}

impl Drop for ScopeGuard {
    fn drop(*self) {
        println("guard dropped");
    }
}

fn step(n: u32) -> #[stop_if_zero] u32 {
    let guard = ScopeGuard {};
    let v = stop_if_zero(n)#;
    v + 1u32
}

test nonlocal_break_cleans_body {
    var acc = 0u32;
    for :scan item in 0u32..3u32 {
        let next = step(item)# {
            stop_if_zero(0u32) => {
                break scan;
            },
            stop_if_zero(v) => v * 2u32,
        };
        acc += next;
    }
    println("acc = {}", acc);
}
~~~

当 `item == 0u32` 时，分支执行 `break scan;` 中止 `step(0u32)` 的剩余加法计算，控制后端先沿退出清理路径执行 `guard` 的 `Drop` 输出 `guard dropped`，随后跳出 `scan` 循环并输出 `acc = 0`。

### 示例九：部分处理中的 Guard 失败不消费载荷并保持内层有效

~~~flurry
effect transform(x: u32) -> u32;

fn run_twice() -> #[transform] u32 {
    let a = transform(2u32)#;
    let b = transform(10u32)#;
    a + b
}

fn filter_large() -> #[transform] u32 {
    run_twice()# {
        transform(x) if x >= 5u32 => x * 10u32,
    }
}

test guard_forward_preserves_inner_handler {
    let total = filter_large()# {
        transform(x) => x + 1u32,
    };
    println("{}", total);
}
~~~

执行轨迹如下：
1. 第一次请求 `transform(2u32)#` 命中 `filter_large` 的分支模式，但 guard `x >= 5u32` 求值为 `false`，请求带着原始载荷 `2u32` 转发到外层处理器，得到 `2u32 + 1u32 = 3u32`；
2. 主体恢复后仍处于 `filter_large` 保护下，第二次请求 `transform(10u32)#` 满足 guard `10u32 >= 5u32`，直接由内层返回 `100u32`；
3. 最终输出 `103`。

## 与 Rust / Zig / C / C++ 的关键差异

Rust、Zig、C 与 C++ 均没有语言内置的通用操作效应行与作用域化 handler 安装机制。在工程实践中：

- **C** 通常显式传递函数指针与 `void*` 上下文结构体；
- **Rust / C++** 通常通过泛型闭包参数或 trait 对象 / 虚接口对象传递回调（参见 [Rust 闭包](https://doc.rust-lang.org/reference/types/closure.html)）；
- **Zig** 常通过函数参数或 `comptime` 接口结构传递依赖。

这些手段都可以实现基础的“请求/响应”解耦，但它们都需要沿整条调用链显式转发上下文参数，并且不会自动提供**按操作 occurrence 区分同名内外层**、**分支自动在外层环境执行**以及**部分处理保留深层重装关系的透明转发**。具体闭包类型携带的捕获环境也不等价于可组合、可按需消去的效应行。

## 运行时实现设计引导

### 直接入口调用与逻辑上下文切换

直接处理的运行时入口可抽象为“处理函数指针 + 捕获环境指针”的二元组。发起请求时，调用方先按普通参数求值顺序准备好全部操作实参，再通过选定 evidence 入口发起调用；分支完成后，将类型为 `Y` 的结果写入请求点的返回槽或寄存器。

进入 handler 分支时，运行时只需将逻辑处理上下文切换到安装时的外层上下文，分支返回主体后再恢复原上下文——**这一逻辑边界切换不要求每次请求都切换物理执行栈**。但需要注意：如果直接分支体内部向外请求了一个**可捕获（capturing）**的外层操作，则整条跨越直接分支的调用链仍须遵守可挂起调用的栈帧与保存约定。

### 部分处理、顺序计算模式与 Guard 清理契约

部分处理在运行时依次检验各分支的模式与 guard 条件；当所有候选均未覆盖时，将原始实参转交给外层入口。实现上必须保证：**失败的匹配候选绝不能消费后续入口仍需使用的所有权载荷，转发后也绝不能丢失恢复主体时重新激活当前内层 handler 的关系。**

针对 handler 的 guard 表达式与参数中的顺序计算模式（sequential evaluation patterns），运行时与清理系统遵循以下精确规则：

1. **普通候选观察规则**：guard 与参数中的计算模式可调用具名标量函数，也可通过工厂函数、局部计算模式或 `match` 取得已知 `Copy` 代码对象后再调用。
2. **内存摘要与清理归属**：它们的内存读取足迹记入**安装函数**的内存摘要；局部赋值、临时资源以及调用清理边界均归属当前 handler 的运行环境。
3. **失败不重放且不混为前置条件**：一旦某候选的 guard 求值为 `false`，该候选计算期间已经完成的局部资源清理**绝不重放**；请求转交外层后，主体恢复时仍处于原内层 handler 之下。清理发布器必须单独遍历这些模式计算，**不能**把它们错误地归类为函数前置条件（precondition）。
4. **联合展开时的等价保持**：对封闭的 direct inline effect，联合展开会把上述候选改写为每个请求点私有的局部 `match`。参数中的计算模式及 guard 内部绑定都必须经过卫生重命名，确保生产函数与回调的求值次数、候选检验顺序、临时资源与请求参数的析构顺序与未展开前完全一致（无论是普通分支返回还是 `resume` 均须遵守）。此外，**展开本身绝不构成“不拒绝（no-reject）”的证明依据**：若工厂函数或其返回的目标可能拒绝/失败，展开后的代码仍须通过完全相同的失败路径资源检查。

### 逻辑上下文切换与析构顺序模型

在直接处理的典型嵌套调用中，当最内层主体请求被转发至外层且外层分支触发提前 `return` 时，资源释放必须严格按栈帧与所有权层次逆序展开：

~~~text
安装者 (Caller)
  └── 转发层 Handler (Forwarder)
        └── 生产者主体 (Producer)
              └── 请求载荷 (Payload)
                    └── 最终接收分支 (Sink)

提前 return 时的确定性析构次序：
Sink 局部资源 ─► 请求载荷 ─► Producer 局部资源 ─► Forwarder 局部资源 ─► 返回至 Caller
~~~

无论是未经展开的 evidence 路径，还是经过 staged `quote` / `inline fn` 物化消除后的局部控制流，都必须产生完全一致的析构事件序列。

## 编译器实现引导

编译器实现操作声明与直接处理管线时，应严格按以下七项阶段性职责推进：

1. **操作组展开与投影保留**：将 `effect enum` 展开为一组独立操作身份供类型检查与行运算使用，同时保留操作组投影关系以支持整组引用（`#Report`）、成员查找与精确诊断信息。
2. **请求实参与结果类型检查**：按普通函数调用参数规则检验 `perform` 的实参求值与类型匹配，产出操作签名规定的结果类型 `Y`。
3. **允许行合并与 Occurrence 保序**：在同一函数体或代码块内的共同允许环境下检查任意次请求，同时严格维护同名操作在不同安装层之间的 occurrence 次序。
4. **分支模式、结果与外层环境校验**：独立检查每个分支的模式绑定、guard、返回类型 `Y` 以及分支体内的外层效应、错误与内存借用；确保错误值仅按错误限定类型规则与 `Y` 接合，不污染效应行。
5. **转发证据与非局部退出后继**：为未完全覆盖的 handler 构建指向外层合法入口的转发证据，为跨越主体边界的 `return`/`break`/`continue` 生成携带完整资源清理路径的控制后继。
6. **受控的 `inline effect` 联合展开**：依据 `inline` 意向、staged 物化条件与展开预算尝试联合展开，并在失败时原子回滚所有临时节点、返回存储与身份分配，无缝保持原 ABI 与行为。
7. **终态完整性验证**：在降码前验证生成的 IR 中不存在缺失处理入口、错位 occurrence 槽号或未兑现的结果交付路径。

### 诊断与成本核算清单

为确保报错精确且性能模型透明，编译器还应遵守以下工程准则：

- **精确失败归因**：区分“操作不在允许行中”、“参数/结果类型 `Y` 不匹配”、“部分处理缺少外层转发证据”、“安装期指针槽改绑违规”与“错误值误作操作普通结果返回”五类独立诊断，不把它们合并为模糊的类型错误；
- **分项复杂度度量**：在性能建模与编译统计中，必须将**证据路由成本**、**参数传递成本**、**分支模式/guard 匹配成本**与**实际处理逻辑成本**分开度量：静态 evidence 消除了动态链式查找，但并不意味着任意复杂分支或外层调用都是零成本的；
- **内联消除验证指标**：针对 `inline effect` 的回归验收必须同时校验两项证据——（1）物化/优化后的 IR 中已不存在对应的安装与请求节点，（2）所有资源析构事件序列与未优化版本逐条一致。

#### Staged Inline 与普通调用展开决策流

以下伪代码刻画物化阶段对封闭 direct `inline effect` 的原子尝试与回滚决策逻辑：

~~~text
try_eliminate_closed_direct_inline(install_node):
    snapshot = capture_ir_and_identity_checkpoint()
    if not is_closed_direct_inline_candidate(install_node):
        return KEEP_ORIGINAL
    for callee in collect_inline_chain(install_node.body):
        if not can_expand_within_budget(callee):
            rollback(snapshot)
            return KEEP_ORIGINAL
        expand_with_hygienic_renaming_and_slot_map(callee)
    if has_remaining_unexpanded_effectful_call(install_node.body):
        rollback(snapshot)
        return KEEP_ORIGINAL
    rewrite_performs_to_local_match_preserving_resume_and_exits(install_node)
    if not recheck_resources_and_publish_drop_plan(install_node):
        rollback(snapshot)
        return KEEP_ORIGINAL
    commit(install_node)
    return ELIMINATED
~~~

只要上述流程中的任意一步触发不匹配、超预算或资源校验失败，整个检查点即原子回滚，确保生成图不会夹带半成品节点、泄漏的返回存储或损坏的源码位置标记。
