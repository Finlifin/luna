# Inline 与 quote fn

**语言：** [English](../../../../docs/functions/inline-and-quote.md) · 简体中文

## 概述

有时调用者希望将被调用计算直接展开到当前调用位置，以消除函数调用边界、暴露局部控制流或实现参数化的代码复用。Flurry 严格区分两类不同语义强度的展开机制：

- **`inline fn`**：表达代码生成与中端优化的**内联意向**。它本质上仍是普通函数；在满足中端展开与封闭 direct effect 消除条件时，编译器将其函数体展开到调用点；当遇到递归声明、深度界限、预算耗尽、开放类型选择或间接调用时，安全保留合法的普通 runtime 调用。
- **`quote fn`**：将参数化代码接入作为本次函数应用**必须完成的编译时工作**。每一次 `quote fn` 调用都必须在编译期完成展开接入，绝不能退化为一条普通的 `quote fn` runtime 调用；无法完成接入或耗尽编译资源时，直接报编译错误。

无论采用 `inline fn` 还是 `quote fn`，**展开仍然是一种遵循完整参数接口的计算，而不是原始文本替换**。普通 runtime 实参严格按源码调用顺序先求值取得一次，再绑定到新鲜形参槽供展开主体使用——绝不因为形参在主体中出现多次而把实参复制成多次执行，也不因为主体未引用某个形参就悄悄省去该实参的副作用。

完整的代码值类别、单洞（single-hole）计数与上下文替换规则见 [CMTT](../cmtt/index.md)；普通值跨阶段的 `lift` 与 splice 机制见[跨阶段值传递](../comptime/quoting-and-splicing.md)。

## 语法

~~~text
inline_function -> inline fn id(parameter*) (-> result)? clauses? (block | (= expr))
quote_function -> quote fn id(parameter*) (-> result)? clauses? (block | (= expr))
implicit_quote_parameter -> implicit quote parameter
application -> expr(argument*)
~~~

### 语法要点

- **`inline fn` 与 `quote fn` 声明**：两者均复用完整函数签名语法，包括普通锚定参数、命名可选参数、默认值、`comptime` 参数、`where` 类型/值子句与程序契约。
- **普通调用语法统一**：`quote fn` 的普通调用沿用 `expr(argument*)` 语法；需要向展开主体注入调用点或模板作用域中的 runtime 绑定时，在参数列表中使用 `implicit quote` 声明 contextual 输入。
- **与函数级模式结合**：`quote fn` 可配合 `case pattern` 参数表达 CMTT 中的 quoted `arm`，详见[函数级模式与分散定义](pattern-functions.md)。

## 正式定义

### 容器值参数的捕获

定义在带值参数的结构体或 trait 上的 `quote` 方法，可以直接读取所属类型或 trait 已完成的值参数。代码展开时按声明严格区分 `Type` 输入与值输入；依赖域先替换前面的类型参数，再检查后续值参数。

```flurry
struct Switch where enabled: bool {
    pub quote fn choose(value: bool) -> bool {
        enabled and value
    }
}

fn run() -> bool {
    Switch<true>.choose(true) and not Switch<false>.choose(true)
}
```

上例的结果为 `true`，其关键语义约束如下：

1. **必须展开且普通实参单次求值**：两次 `choose` 都必须完成代码展开。普通实参 `value` 仍各求值一次——即使 `enabled` 为 `false`，传入 `choose(...)` 的实参表达式也已在进入展开主体前求值，绝不能借短路逻辑省去实参自身的副作用。
2. **Trait 默认方法与接口契约保持**：trait 的默认 `quote` 方法读取当前所选 trait 实例的值参数；具体实现中的 `quote` 方法展开后，仍必须完整检查公开接口声明的前置条件和后置条件，绝不能因为调用边界被展开而丢失契约检查。
3. **未确定值与范式头保护**：尚未确定的编译时值不能被视作已知常量，展开过程也绝不展开 normal-form 的头。
4. **已完成整数捕获的契约推导与域边界**：已完成的整数值参数可以参与程序契约的范围与多项式推导。例如在 `amount: u8 = 3` 的实例中，可以根据前提 `value <= 252` 证明 `value <= 255 - amount`：

```flurry
struct ClampedAdd where amount: u8 {
    pub quote fn add(value: u8) -> u8
    where requires value <= 255 - amount {
        value + amount
    }
}

fn checked_call(x: u8) -> u8
where requires x <= 252 {
    ClampedAdd<3>.add(x)
}
```

   在进入证明前，编译器仍严格核验整数的声明域：例如 `u8` 域的 `256` 或 `i8` 域的 `-129` 属于非法输入，绝不能作为合法事实参与推导。任意精度整数同样受证明器的计算步数与数值大小预算约束；**预算耗尽不表示契约成立**。

### 自身的值子句

除捕获外层容器的值参数外，`quote fn` 也可以声明自己的 `where` 值子句。值子句既可以从普通实参的类型身份自动推导，也可以在应用点显式填写；依赖前面输入的默认子句在先行输入确定后再求值取得。

```flurry
struct Flag where enabled: bool {}

quote fn read(value: Flag<flag>) -> bool
where flag: bool, .fallback: bool = flag {
    fallback
}

fn run() -> bool {
    read(Flag<true>{}) and not read(Flag<false>{})
        and read<false, .fallback = true>(Flag<false>{})
}
```

**逐步求值说明**：
- `read(Flag<true>{})`：从实参类型 `Flag<true>` 推导 `flag = true`，随后 `.fallback` 默认取得 `true`，展开后返回 `true`；
- `read(Flag<false>{})`：推导 `flag = false`，`.fallback` 默认取得 `false`，展开后返回 `false`；
- `read<false, .fallback = true>(Flag<false>{})`：显式供应 `flag = false` 与 `.fallback = true`，展开后返回 `true`；
- 三次 `read` 都在接入时完全展开，不留下对 `read` 的 runtime 调用；
- 值子句仍严格检查声明域；**接受值子句并不使 `quote fn` 成为 `comptime fn`**。

### 三种不同工作

| 构造 | 编译期必须完成的工作 | 运行时主体与调用形态 |
|---|---|---|
| 普通 fn / `inline fn` | 按接口完成类型、效果与契约检查；`inline` 提供内联意向 | 可保留合法普通调用；内联优化必须严格保持源行为 |
| `comptime fn` | 在编译时完成完整求值并产出编译时结果 | 绝不能留下运行时补算调用 |
| `quote fn` | 参数化代码接入（展开、卫生重命名与上下文替换）必须完成 | 接入完成后，按生成代码执行主体中的 runtime 操作 |

**核心区分原则**：
- **`quote fn` 不属于 `comptime fn`**：所有 quoted code 本身是 comptime 值，但它所描述的计算仍可以是 runtime 计算。返回一个代码描述值的 `comptime fn` 与在调用点保证直接展开接入的 `quote fn` 具有不同的应用规则。
- **三个正交机制**：`inline if` 等编译时控制流构造负责在实例化时静态选择代码分支。因此**函数展开**、**编译时分支选择**与**运行时求值**是三件独立的事情：
  - 一个普通 `fn` 内部可以包含 `inline if`，但对外依然保留普通 runtime 调用；
  - 一个 `quote fn` 接入到调用点的代码也可以包含普通 runtime `if`，其分支走向留待运行时条件决定。

### `inline fn` 的声明意向、中端展开与效应消除

#### 1. 意向保留与 `BodyIr` 中端内联管线

`inline fn` 的声明意向从解析、HIR 一直保留到 `BodyIr`/FCU 与具体 IIR 实例，在 IR dump 中以 `(inline true)` 表示。泛型实例、带 `comptime` 实参的实例、延迟签名实例以及已选定的 trait 方法均完整保留各自原始定义的意向；`pure` 与 `comptime` 阶段仍分别检查。

| 场景类别 | 默认 / 中端内联处理规则 | 失败、递归或开放边界行为 |
|---|---|---|
| 非 staged 普通 runtime 直接调用 | 前端默认保留普通调用；中端 `BodyIr` pass 展开直接调用并复用卫生重命名、默认参数、契约与返回边界降码 | 候选展开失败时原子撤销全部代码与元数据修改，安全保留普通调用 |
| 复制主体中的嵌套 `inline` 调用链 | 同一中端 pass 继续传递展开非递归 `inline` 调用链 | 遇当前展开链中重复声明（递归）、达到深度界限或预算耗尽时，停止展开并保留剩余普通调用 |
| 带 `comptime` 实参的 `inline` 调用 | 等待 `comptime` 输入完成并物化绑定后重试展开；其主体中的直接/泛型/具体 trait 调用可继续展开 | 递归遇同一声明或达深度界限时保留普通调用，**不获得 `quote fn` 的强制展开语义** |
| 具体 trait 方法调用 | 经受检实现选择取得 `inline` 方法体，合并公开接口程序契约后展开 | 尚含开放类型输入的选择与间接调用保留原调用 |
| 展开完成后的调用者函数 | 重新运行完整的资源验证（`fcu_verify`）与清理计划发布 | 验证失败时阻止非法转换并按真实契约报告诊断 |

#### 2. Trait 方法契约合并与关联类型规范化

展开具体 trait 的 `inline` 方法时，必须准确合并公开接口契约并规范化关联类型：
- **契约去重与放宽守卫**：在具体实现的参数、结果和入口快照绑定下，与公开接口完全相同的已继承谓词不重复插入；当实现放宽入口前置条件时，能够识别以入口快照为守卫的已继承后置保证，而实现自行声明的不同谓词仍分别检查。
- **实现选择缓存键**：同一轮转换按“接口、成员、Self、接口实参及方法实参”的完整语义表示复用实现选择结果，**绝不展开 opaque head 来制造缓存命中**。
- **关联类型注解规范化**：泛型模板的类型实参完成后，展开候选按已检查的实现规范化签名、主体、默认值与契约中的关联类型注解——例如当 `T.as(Producer).Item` 选定为 `bool` 后，将 `emit<T.as(Producer).Item>` 与调用处的 `emit<bool>` 对齐。这一步严格遵守三条底线：
  1. 不调用类型函数；
  2. 不展开 normal-form 头；
  3. 不把仍开放的投影当作已完成实例。

#### 3. 封闭 Direct Inline Effect 的消除

当 `inline` callee 展开后，若其代数效应请求落在一个封闭的 direct inline handler 边界内（详见[代数效应](../algebraic-effect-and-delimited-continuation/algebraic-effect.md)），编译器可将效应请求与 handler 分支一并降码为局部 `match` 模式匹配：

| 控制流与效应要素 | 消除后的语义保持规则 |
|---|---|
| 请求实参求值与分支顺序 | 保留请求实参单次求值、handler 分支匹配顺序以及所有局部清理边界 |
| 显式 `resume` | 使用请求私有的结果交付边界，交付结果后回到原请求点；请求参数自身的 `return` 留在边界外 |
| Handler 分支中的 `return` | 保持原外层函数的返回目标，跨过展开 callee 退出时仍执行沿途局部清理 |
| Handler 分支中的 `break`/`continue` | 保持 handler 安装位置的词法循环目标，跨过展开 callee 时仍执行相应清理 |
| Handler 局部循环 | 为每份展开代码分配新循环身份；其中已展开的 `inline`/`quote` 调用连同结果槽清理证据一并复制 |
| 不含效应的闭包 | 保留自身调用与 `return` 边界，捕获身份随新绑定重建；拥有型捕获与指针来源在转换后重新核验 |
| 独立封闭的嵌套安装 | 先展开内部再展开外部；callee 的效应行可以是当前行的子集或采用不同顺序，逐层按槽映射核对完整操作身份 |
| 内层分支直接请求外层 effect | 先按安装位置的外层行规范化 handler，再把主体中的外层槽位映射回该行；向外请求同一操作不会重入当前 handler，使多层 map/filter 风格安装逐层消除 |
| 部分（Partial）Direct Handler | 在原候选之后生成最后一个外层请求分支，按已检查的 fallback 槽位转发原载荷；匹配或守卫失败的候选先撤销、实参绝不重求值；外层返回后后续请求仍经原内层候选 |
| 带效应闭包 / 未展开 effectful callee | 保留相应安装的普通执行路径；更一般的联合控制流转换仍未完成 |

#### 4. 尾调用局部函数别名接回

在 `inline` 展开链内部，立即用于尾部调用的局部函数别名可以接回已知直接目标，效应调用的行映射包装同样保留：

```flurry
inline fn leaf(item: u32) -> u32 { item + 1 }

fn dispatch_alias(item: u32) -> u32 {
    let first = leaf;
    let action = first;
    action(item)
}
```

**严格前提条件**：此转换要求取得别名与调用点之间没有任何其他操作，且实参表达式既不读取、不改写也不捕获该绑定。一旦存在此类观察，必须保留原调用：

```flurry
fn leaf_a(item: u32) -> u32 { item + 1 }
fn leaf_b(item: u32) -> u32 { item + 2 }

fn preserve_order(item: u32) -> u32 {
    var action: fn(u32) -> u32 = leaf_a;
    -- 必须先取得原 callee（leaf_a），再执行实参里的赋值；绝不能改写为调用 leaf_b。
    action(do { action = leaf_b; item })
}
```

#### 5. 展开返回边界与模式 Guard 中的观察展开

1. **展开主体的返回边界规则**
   - 当展开主体没有针对当前函数的词法 `return` 时，尾表达式直接交付结果，保留普通块作用域和清理；
   - 当函数没有后置条件时，位于尾位置的显式 `return`（包括尾位置 `if`/`match` 分支中的 `return`）也可直接交付；
   - 跨越后续语句的早退仍需要生成私有返回值存储槽与退出边界；
   - 带后置条件（`ensures`）的显式返回必须保留退出边界，确保后置条件检查严格发生在局部清理之前；
   - 闭包主体的 `return` 属于闭包自身，而捕获初始化表达式仍属于外层。

2. **模式 Guard 中的受检观察展开**
   这一返回边界划分使仅含受检观察的 `inline fn` 可以在模式 guard 中展开，默认实参仍只求值一次，跨越后续语句的早退通过生成的私有局部返回槽完成交付：

   ```flurry
   inline fn accepts(value: bool) -> bool {
       if value { return true; }
       false
   }

   fn select(input: bool) -> bool {
       input match {
           value if accepts(value) => true,
           _ => false,
       }
   }
   ```

   启用普通函数展开时，`accepts` 的早退 `return true` 只结束本次 `accepts` 调用；guard 为 `false` 时继续尝试下一候选。返回槽与参数绑定均为展开产生的新身份，默认参数与返回代码指针按同一求值与交付顺序处理。

   展开函数内部的局部计算模式、带 guard 的绑定、`or` 导出绑定与 `let-else` 也使用普通匹配及清理计划。例如可将上例中的 `accepts` 替换为：

   ```flurry
   inline fn accepts(value: bool) -> bool {
       let ready if ready = value else { return false; };
       ready
   }
   ```

   这里的 `return false` 只结束展开的 `accepts` 调用。成功候选导出的标量或 `Copy` 代码绑定可继续参与局部计算，`var` 绑定可在本区域内更新；重命名来源必须是本候选实际导出的绑定，目标绝不能覆盖调用者现有变量。

3. **观察区准入规则矩阵**
   guard 验证检查观察区域的局部绑定、循环目标和每个实际调用的观察契约，再用普通资源分析发布清理计划；它绝不因此获得修改调用者变量、写入指针或转移调用者资源的权限。普通观察块与生成返回区域共用一套检查：

   | 观察区要素 | 当前准入状态与验证要求 |
   |---|---|
   | 标量与满足 `Copy` 的代码值 | 允许；代码字段保留具体来源，不凭函数类型假定未知回调不拒绝 |
   | 无数据指针、且固定 `Drop` 证明不拒绝的拥有型局部值 | 允许；责任取得时检查前提，实际退出按普通清理计划处理（含嵌套字段、枚举分支、替换旧值与早退） |
   | 观察区内对象 `Drop` 内部创建并清理局部对象 | 允许；沿本次选中的具体 `Drop` 实现递归检查，泛型按实际类型实参检查；递归依赖或预算耗尽则拒绝（不进 PTC） |
   | 已知工厂调用 / 具备完整候选依据的 `Copy` 函数指针工厂 | 允许；工厂调用与返回对象清理均须具备不拒绝证据，不得消耗观察区外原有所有者 |
   | 辅助调用接收区内拥有型实参 / 返回 `void` | 允许；责任按普通调用交付一次，默认实参可读已准备参数标量字段但不得消耗须交付实参；`void` 调用仍须满足观察契约，候选失败不撤销已执行调用 |
   | 已知恒真的前后置条件 | 保留检查位置并允许 |
   | 调用者拥有型输入交付、带环境闭包、含指针的拥有型局部值、可能拒绝的条件 | 仍待接入（需失败路径资源转移或对应支持） |

   **示例一：展开函数内的无指针拥有型局部值与 `Drop`**：

   ```flurry
   struct Scratch {}
   impl Drop for Scratch {
       fn drop(*self) {}
   }

   inline fn accepts(value: bool) -> bool {
       let scratch = Scratch {};
       if value { return true; }
       false
   }
   ```

   局部对象 `scratch` 在每次 `accepts` 调用结束时清理；guard 失败后转向下一候选，也不能丢掉本次清理。相同的局部责任也可直接写在 guard 的 `do` 块中，无需生成私有返回槽：

   ```flurry
   fn select(input: bool) -> bool {
       input match {
           value if do {
               let scratch = Scratch {};
               value
           } => true,
           _ => false,
       }
   }
   ```

   **示例二：已知工厂取得局部对象**：

   ```flurry
   fn make_scratch() -> Scratch { Scratch {} }

   fn select_from_factory(input: bool) -> bool {
       input match {
           value if do {
               let scratch = make_scratch();
               value
           } => true,
           _ => false,
       }
   }
   ```

   工厂结果可先绑定、投影字段或替换已有局部值（替换先求新值，再清理旧值）；候选失败时先清理本次取得的结果，再尝试下一候选，展开工厂调用必须保留全部顺序。未知来源的函数目标不会仅因返回类型满足布局要求而获准调用。

   **示例三：辅助函数消耗区内拥有型对象与默认实参**：

   ```flurry
   fn inspect_scratch(scratch: Scratch, .selected: bool = true) -> bool {
       selected
   }

   fn select_with_helper(input: bool) -> bool {
       input match {
           value if do {
               let scratch = make_scratch();
               inspect_scratch(scratch, .selected = value)
           } => true,
           _ => false,
       }
   }
   ```

   `scratch` 的责任移交给 `inspect_scratch` 并在该调用退出时清理；guard 得到 `false` 时不会再次清理；局部值一旦移动，后续读取或再次传参仍属错误。默认表达式本身仍须满足稳定性和终止性要求。

   **示例四：泛型工厂与拒绝分析缓存身份**：

   ```flurry
   struct Box where T { value: T }
   fn wrap(value: T) -> Box<T> where T { Box<T> { value: value } }

   fn select_generic(input: bool) -> bool {
       input match {
           value if do {
               let boxed = wrap(value);
               boxed.value
           } => true,
           _ => false,
       }
   }
   ```

   - 拒绝分析的缓存身份同时包含**声明与完整类型实参**：即使两个泛型实例具有相同字段布局，它们也可能选择不同的 `Drop`，不能仅按声明复用结论；
   - 嵌套泛型调用逐层替换实参，normal-form 头保持身份；替换和递归分析受预算约束，耗尽时不发布成功证据；缓存分析结论绝不减少工厂的实际运行调用次数；
   - 空析构可取得不拒绝证据；若改为可能失败的检查，观察验证必须保留拒绝义务，不能因为 `scratch` 未被显式读取就删除它；
   - 观察区域检查、拒绝分析和内存摘要共用有限的控制流事实：常量条件选定的分支、布尔短路以及必定退出后的块后缀按实际可达性处理；返回表达式本身和已求值的默认实参仍接受完整检查，未知条件下可能继续执行的路径保留其读取、写入与拒绝义务。

### 实参只执行一次

1. **单次求值与副作用保真**：普通 runtime 实参严格遵守源码调用顺序，各求值一次并建立新鲜形参绑定。主体多次引用形参不重算实参；主体不引用某个形参也不自动省去该实参的副作用。
2. **绑定身份新鲜，目标对象身份不变**：新鲜的是局部形参绑定身份，不是指针所指目标的身份。替换参数时，必须完整保留实参之间已有的依赖、别名和资源关系。
3. **普通参数与 contextual 输入不可互换**：普通参数取得本次调用交付的值；contextual 输入对应生成代码在目标处要使用的绑定。代码接入复制的是受检代码结构，绝不是任意复制捕获资源或所指对象（pointee）。
4. **控制流与退出责任守恒**：接入必须完整保持函数接口所要求的结果、错误传播、控制流与局部清理。展开既不赋予局部地址更长的生存期，也不取消任何错误传播或退出责任。

### Contextual 输入

`implicit quote` 将输入声明为 **runtime contextual 变量**：
- 它通过合法的上下文对应接入；普通用途下借助 implicit substitution 自动匹配，无需在每次 splice 手写替换表；
- 对应关系必须严格保留绑定身份、类型与依赖，**绝不能仅凭标识符同名就随便抓取外围对象**；
- 显式命名供应（`.name = binding`）也必须交付正确的符号或绑定位置，不能把读取后的纯数值结果冒充成 contextual 变量；
- 编译时接入只描述访问关系，真正的 runtime 读取与写入仍发生在生成后的运行时程序中。

### 代码接入边界

CMTT 代码采用 **rank-1、两阶段、runtime-only 上下文** 规则：
1. **单洞计数规则**：每段 `quote` 中至多允许一个 splice（接入点）；`quote` 中的一次 `quote fn` 应用计作一个隐式接入点。普通 runtime 函数体不自动视为一段 `quote`，可以自由包含多个独立的 `quote fn` 应用。
2. **经过 `Any`/`any`、容器或别名传递**：代码值仍完整保留其原始类别、上下文和单洞接入限制；在接口尚未恢复之前，绝不能假定其可作为普通 runtime 函数指针调用。
3. **强制展开与编译失败**：`quote fn` 必须完成展开，语言不保证任意编译时代码生成过程一定终止。无法完成必须的接入或耗尽编译资源时，**必须编译失败**，绝不能悄悄退回一条普通 `quote fn` runtime 调用；主体中对普通 `fn` 的调用则可正常保留。

| 位置 | 接入点如何计算 | 判定 |
|---|---|---|
| 一段 `quote` 中无 splice 且无 `quote fn` 应用 | 0 个接入点（零洞） | 允许 |
| 一段 `quote` 中恰好一个显式 splice `~<...>` | 1 个接入点 | 允许 |
| 一段 `quote` 中恰好一个 `quote fn` 应用 | 1 个隐式接入点 | 允许 |
| 同一 `quote` 的两个 runtime 分支各有一次接入 | 2 个接入点（不能以分支互斥豁免） | **拒绝** |
| 普通 runtime 函数体中两次独立 `quote fn` 应用 | 不把整个函数体视为一个 `quote`；两次分别检查 | 允许 |

4. **三类代码载体**：`expr` 代码使用上下文；`pattern` 代码在成功匹配后提供绑定；`arm` 保存模式与成功主体的定向对应。`quote fn` 与[函数级模式](pattern-functions.md)共同提供 `arm` 的表面载体，不能把三类代码载体混同为普通无环境函数值接入。

## 常见示例

### 内联意向与必须接入

~~~flurry
inline fn smaller(left: u32, right: u32) -> u32 {
    if left < right {
        left
    } else {
        right
    }
}

quote fn smaller_code(left: u32, right: u32) -> u32 {
    if left < right {
        left
    } else {
        right
    }
}

test {
    println("{} {}", smaller(8, 3), smaller_code(8, 3));
}
~~~

输出 `3 3`。两者的数值行为一致，但前者表达内联意向，后者的代码接入必须完成。展开 `smaller_code` 不要求在 comptime 已知 `left`、`right` 的值；生成的比较仍是普通 runtime 比较。

### 重复使用参数不重复计算实参

~~~flurry
quote fn twice(value: u32) -> u32 {
    value + value
}

fn produce() -> u32 {
    println("produce");
    21
}

test {
    println("{}", twice(produce()));
}
~~~

依次输出 `produce`、`42`。其参数交付行为可由下面的独立测试等价表示：

~~~flurry
test {
    let result = do {
        let argument = produce();
        argument + argument
    }
    println("{}", result);
}
~~~

两个测试展示同一种行为。实际接入使用卫生的新鲜绑定，绝不会意外捕获调用者作用域中碰巧同名的 `argument`。

### 没使用的普通实参仍执行

~~~flurry
quote fn constant(value: u32) -> u32 {
    5
}

test {
    println("{}", constant(produce()));
}
~~~

依次输出 `produce`、`5`。把函数体展开后直接删掉 `produce()` 会改变源程序的可观察行为，因此必须保留实参求值。

### Contextual 变量保留实际对象

~~~flurry
struct Context {
    base: u32,
}

quote fn shifted(value: u32, implicit quote context: *Context) -> u32 {
    value + context.base.*
}

test {
    let state = Context { base: 10 }
    let context = state.ref;
    let first = shifted(1, .context = context);
    state.base = 20;
    let second = shifted(1, .context = context);
    println("{} {}", first, second);
}
~~~

输出 `11 21`。上下文接入保存指向同一对象 `state` 的绑定对应，没有在 comptime 读取或冻结 `base`。显式 `.context` 展示供应来源，省略时由 implicit substitution 自动提供合法对应。

### 从模板的已知上下文自动接入

~~~flurry
quote fn read_current(implicit quote current: *u32) -> u32 {
    current.*
}

template fn with_current(
    value: u32,
    quote lambda body: < current: *u32 |- u32 >,
) -> u32 {
    let stored = value;
    let current = stored.ref;
    ~<body>
}

fn selected_value use with_current {
    read_current()
}

test {
    println("{}", selected_value(7));
}
~~~

输出 `7`。`body` 的接口已经提供 `current`，`read_current()` 在该 contextual 对应下自动接入，调用处无需再次手写替换表。`stored` 是本次调用建立的 runtime 对象，`read_current` 的代码接入不会在 comptime 读取它。详细模板流程见[基于 CMTT 的正文复用](templates.md#基于-cmtt-的正文复用)。

### 新鲜参数绑定保留真实别名

~~~flurry
quote fn store_then_read(target: *u32, source: *u32) -> u32 {
    target.* = 9;
    source.*
}

test {
    let value: u32 = 3;
    let result = store_then_read(value.ref, value.ref);
    println("{} {}", result, value);
}
~~~

输出 `9 9`。`target` 与 `source` 是两个不同的新鲜形参绑定，却指向同一个底层对象 `value`。展开与优化绝不能把它们视作两个互不干扰的独立存储，也不能把 `source.*` 的读取提前到 `target.* = 9` 之前。

### 普通函数体中的多个接入与单洞拒绝例

~~~flurry
fn combine(left: u32, right: u32) -> u32 {
    let first = twice(left);
    let second = twice(right);
    first + second
}

test {
    println("{}", combine(2, 3));
}
~~~

输出 `10`。`combine` 是普通 runtime 函数体，不因使用 `quote fn` 而受到“一段 quote 只有一个接入点”的计数约束。

相反，如果把两次 `quote fn` 应用放入同一段 `quote` 字面量（即便分属互斥的 runtime 分支），则违反单洞限制并被拒绝：

~~~flurry
-- 拒绝：同一段 quote 中出现两个隐式接入点，不能以 runtime 分支互斥豁免。
comptime fn invalid_multi_hole() -> < flag: bool, x: u32 |- u32 > {
    '(if flag { twice(x) } else { twice(x + 1) })
}
~~~

### 代码展开仍保留局部清理

~~~flurry
struct Trace {
    id: u32,
}

impl Drop for Trace {
    fn drop(*self) {
        println("drop {}", self.id.*);
    }
}

quote fn observed(value: u32) -> u32 {
    let trace = Trace { id: value }
    value
}

test {
    let result = observed(7);
    println("result {}", result);
}
~~~

输出 `drop 7`、`result 7`。`trace` 属于本次接入主体的语义作用域，必须在交付 `result` 时完成清理。不能把它的清理推迟到整个测试块退出，也不能因为返回值不读取 `trace` 就删除带有输出的 `Drop`。

### 实参准备顺序与两层清理顺序

接续 `Trace`，观察命名实参与临时父对象的求值及清理边界：

~~~flurry
struct BoxedTrace {
    inner: Trace,
    code: u32,
}

fn make_boxed(id: u32, code: u32) -> BoxedTrace {
    println("make {}", id);
    BoxedTrace { inner: Trace { id: id }, code: code }
}

quote fn combine_codes(.first: u32 = 0, .second: u32 = 0) -> u32 {
    let local = Trace { id: 99 }
    first + second
}

test {
    let sum = combine_codes(
        .second = make_boxed(2, 20).code,
        .first = make_boxed(1, 10).code,
    );
    println("sum {}", sum);
}
~~~

输出顺序严格遵守：
1. 按命名实参书写顺序先求值 `.second`（`make 2`）再求值 `.first`（`make 1`），两个临时 `BoxedTrace` 父对象在所属调用表达式期间保持存活；
2. 进入 `combine_codes` 展开主体创建 `local`（`id = 99`），计算结果 `30`，随后在 callee 逻辑退出边界先清理 `local`（`drop 99`）；
3. 退出该调用表达式边界时，按逆序清理调用者侧临时父对象（`drop 1`、`drop 2`），最后输出 `sum 30`。

### Trait `inline` 方法展开、契约去重与关联类型规范化

当泛型函数内部调用具体 trait 的 `inline` 方法且类型实参完成后，中端内联器先通过受检实现选择取得方法体，再合并公开接口契约，并按已选实现规范化关联类型注解：

~~~flurry
trait Producer {
    assoc Item: Type;

    inline fn produce(*self) -> Self.Item;
}

struct FlagSource {
    flag: bool,
}

impl Producer for FlagSource {
    assoc Item: Type = bool;

    inline fn produce(*self) -> bool {
        self.flag.*
    }
}

inline fn emit(value: T) -> T
where T {
    value
}

fn forward_item(source: *T) -> T.as(Producer).Item
where T, requires T :- Producer {
    emit<T.as(Producer).Item>(source.produce())
}

test {
    let src = FlagSource { flag: true }
    println("{}", forward_item(src.ref));
}
~~~

**逐步展开与规范化轨迹**：
1. 在 `forward_item` 针对 `T = FlagSource` 实例化后，实现选择确定 `FlagSource` 的 `Producer` 实现，其关联类型 `Item` 规范化为 `bool`；
2. 展开候选将主体、签名与契约中的 `T.as(Producer).Item` 规范化为 `bool`，使 `emit<T.as(Producer).Item>` 与调用处的 `emit<bool>` 对齐（整个过程既不调用类型函数，也不展开任何 normal-form 头）；
3. `source.produce()` 经受检实现选择取得 `FlagSource.produce` 的 `inline` 方法体，合并 `Producer.produce` 的公开契约（相同谓词在参数、结果与入口快照绑定下不重复插入）并展开，随后继续展开 `emit<bool>`；
4. 展开完成后对调用者重新执行 `fcu_verify` 与清理计划发布。

### 封闭 Direct Inline Effect 的展开消除与局部控制流

当 `inline fn` 发起的代数效应请求落在一个封闭的 direct inline handler 内时，展开 callee 后可将请求与 handler 分支一并降码为局部模式匹配。下面的示例展示请求实参单次求值、显式 `resume` 交付以及 handler 早退时的局部清理：

~~~flurry
inline effect yield_value(v: u32) -> u32;

inline fn run_steps(base: u32) -> #yield_value u32 {
    let trace = Trace { id: base }
    let a = yield_value(base + 1)#;
    let b = yield_value(a + 1)#;
    let _ = trace;
    b
}

fn handle_closed(seed: u32) -> u32 {
    run_steps(seed)# {
        yield_value(v) => {
            if v > 10 {
                return 0;
            }
            resume v * 2
        },
    }
}
~~~

**消除后的控制流与清理不变量**：
1. 展开 `run_steps(seed)` 后，两次 `yield_value(...)#` 各自按源顺序对载荷表达式求值一次，进入对应的局部匹配分支；
2. 当 `v <= 10` 时，`resume v * 2` 通过本次请求私有的结果交付边界将 `v * 2` 送回原请求点，继续计算下一语句；
3. 当 `v > 10` 时，handler 分支中的 `return 0` 保持外层函数 `handle_closed` 的返回目标——跨越展开后的 `run_steps` 退出时，仍严格清理已经创建的 `trace`（执行 `Trace.drop`），绝不因效应消除而泄漏局部资源；
4. 若存在外层同效应或不同效应的嵌套安装，先展开内层再展开外层；若内层是部分（partial）direct handler（例如仅匹配 `v == 5`），则在原候选之后自动生成一条按已检查 fallback 槽位转发原始载荷的外层请求分支，匹配失败时撤销候选状态且绝不重新求值载荷实参。

### 嵌套 Direct Handler 消除与部分 Handler 转发

多层 map/filter 风格的 direct inline handler 安装可以逐层消除。下面的例子展示了内层 handler 仅拦截特定载荷值，其余载荷经 fallback 转发给外层 handler，且内层向外重新发起同一效应请求时**绝不重入当前内层 handler**：

~~~flurry
inline effect send(v: u32) -> u32;

inline fn emit_pair(x: u32) -> #send u32 {
    let a = send(x)#;
    let b = send(x + 1)#;
    a + b
}

inline fn filtered_emit(seed: u32) -> #send u32 {
    -- 部分 direct handler：仅处理偶数载荷，并向安装位置的外层行再次发起 send；
    -- 奇数载荷自动落入末尾生成的 fallback 分支，按已检查外层槽位原样转发。
    emit_pair(seed)# {
        send(v) if v % 2 == 0 => {
            let outer_res = send(v * 10)#;
            resume outer_res + 1
        },
    }
}

fn layered_handlers(seed: u32) -> u32 {
    filtered_emit(seed)# {
        send(v) => resume v + 100,
    }
}
~~~

**消除步骤拆解**：
1. 先按安装位置的外层效应行规范化内层 handler，并将主体与分支中的外层槽位映射回外层行；
2. 展开 `emit_pair(seed)`，将两次 `send(...)#` 降为内层局部匹配：
   - 请求实参 `x`（或 `x + 1`）先求值一次存入局部载荷槽；
   - 检验守卫 `v % 2 == 0`：若成立，执行分支主体，其中 `send(v * 10)#` 直接指向外层 handler（不重入内层），收到外层结果后再 `resume outer_res + 1`；
   - 若守卫失败，撤销候选状态且**绝不重算请求实参**，进入自动生成的末尾 fallback 分支，将原始载荷 `v` 转发给外层 handler；外层返回后，下一次请求 `x + 1` 仍然先经过原内层候选；
3. 内层消除完成后，继续将指向外层 handler 的请求一并展开为局部匹配，从而逐层消去整个效应分派开销。

### 带 `comptime` 参数的 `inline fn` 重试展开与递归边界

当 `inline fn` 包含 `comptime` 参数时，编译器在前端等待 `comptime` 输入完成绑定后重试中端展开，其主体内部出现的普通 `inline` 直接调用、泛型调用和具体 trait 方法调用均可继续传递展开：

~~~flurry
inline fn scale(comptime factor: u32, value: u32) -> u32 {
    value * factor
}

inline fn scale_and_inc(comptime factor: u32, value: u32) -> u32 {
    scale(factor, value) + 1
}

inline fn countdown(n: u32) -> u32 {
    if n == 0 {
        0
    } else {
        -- 递归链遇到同一声明 countdown，停止继续展开并安全保留普通 runtime 调用。
        countdown(n - 1)
    }
}

test {
    println("{} {}", scale_and_inc(4, 5), countdown(3));
}
~~~

输出 `21 0`。`scale_and_inc(4, 5)` 在绑定 `factor = 4` 后展开，并继续传递展开内部的 `scale(4, value)`；而 `countdown(3)` 作为 `inline fn` 遇到自身递归声明时安全保留普通调用，不会像 `quote fn` 那样因强制展开耗尽预算而报编译失败。

### Guard 观察区中的 `void` 辅助调用与有限控制流事实

模式 guard 观察区允许调用返回 `void` 的受检辅助函数（包括来源已知的 `Copy` 函数指针），并利用常量条件、布尔短路及必定退出后的不可达块后缀来精确裁剪分析路径：

~~~flurry
fn noop_observe(flag: bool) {
    if false {
        -- 常量条件选定的不可达分支不向观察区引入额外读写或拒绝义务。
    }
}

fn select_with_void_helper(input: bool) -> bool {
    input match {
        value if do {
            noop_observe(value);
            value and true
        } => true,
        _ => false,
    }
}
~~~

**关键语义提醒**：
- 省略返回类型（返回 `void`）绝不意味着调用没有副作用：`noop_observe` 仍必须通过完整的观察契约核验，来源未知或可能拒绝的 `void` 调用会被直接拒绝；
- 若某条匹配候选在调用完 `noop_observe(value)` 后 guard 最终求值为 `false`，已执行的辅助调用不会被撤销；如果下一条候选的 guard 再次调用 `noop_observe`，属于另一次独立执行，展开前后必须严格保持执行次数与先后顺序；
- 尽管常量假分支和必定退出后的后缀按不可达裁剪，但返回表达式本身以及已经求值的默认实参仍接受完整检查；在运行时未知条件下可能继续执行的路径保留其全部读取、写入与拒绝义务。

### 展开链中的早退、后置条件与观察区边界（正例与拒绝例）

1. **带后置条件的函数保留退出边界**：

~~~flurry
inline fn clamped_inc(value: u32) -> result: u32
where ensures result >= value {
    let trace = Trace { id: value }
    if value == 100 {
        return 100;
    }
    let _ = trace;
    value + 1
}
~~~

   由于 `clamped_inc` 带有后置条件 `ensures result >= value`，即使 `return 100` 位于早退分支或尾位置，展开时也必须保留私有返回边界，确保在执行 `trace` 的局部清理之前完成对 `result >= value` 的契约核验。

2. **`quote fn` 无限递归必须编译失败（拒绝例）**：

~~~flurry
-- 拒绝：quote fn 必须在编译期完成展开，递归耗尽预算时必须报错，绝不退回 runtime 调用。
quote fn endless(n: u32) -> u32 {
    if n == 0 {
        0
    } else {
        endless(n - 1)
    }
}
~~~

   上例中 `n` 是普通 runtime 参数，展开 `endless(n)` 时不能在编译期决定 `if n == 0` 的静态分支走向，因此会持续递归展开 `endless(n - 1)` 直至耗尽展开深度/规模预算并报编译错误（同时指出应用点与生成来源）。如果希望保留 runtime 递归调用边界，应将其声明为普通 `fn` 或 `inline fn`（`inline fn` 在递归遇到自身声明时自动停止展开并保留普通调用）。

3. **不能把读取后的纯数值冒充 `implicit quote` contextual 变量（拒绝例）**：

~~~flurry
quote fn add_ctx(value: u32, implicit quote ctx: *Context) -> u32 {
    value + ctx.base.*
}

-- 拒绝：上下文参数要求交付合法绑定或对应符号，不能传入类型不匹配的纯数值字段读取结果。
fn invalid_ctx_supply() -> u32 {
    let state = Context { base: 10 }
    add_ctx(1, .ctx = state.base)
}
~~~

4. **模式 Guard 观察区不得修改调用者变量（拒绝例）**：

~~~flurry
-- 拒绝：guard 观察展开不授予写入调用者局部变量的权限。
fn invalid_guard_mutation(input: bool) -> bool {
    var count: u32 = 0;
    let p = count.ref;
    input match {
        value if do {
            p.* += 1;
            value
        } => true,
        _ => false,
    }
}
~~~

### 展开前后语义守恒验证清单

| 检查项 | 展开前（语义参考） | 展开后（必须保持） |
|---|---|---|
| 普通实参求值次数 | 按源码顺序严格各求值一次 | 恰好一个求值节点，复用同一新鲜形参绑定 |
| 未使用实参的副作用 | 仍完整执行 | 绝不因主体未引用形参而删除实参求值 |
| 实参别名与指针身份 | 指向同一对象的两个指针保持别名 | 新鲜的是形参绑定身份，目标对象 identity 与别名完全保持 |
| 局部拥有型对象清理 | 随 callee 语义作用域退出逆序清理 | 保留 callee 逻辑退出边界，先于调用者实参临时对象清理 |
| 命名实参顺序 vs 清理顺序 | 按书写顺序求值，按形参声明逆序清理 | 准备帧与进入主体两层边界严格分离，不混淆清理顺序 |
| 错误与可选传播 | 仅清理沿途已初始化对象 | 准备期失败仅清理已取得输入；主体期失败先清理 callee 再清理 caller 临时对象 |
| 单洞限制 | 源码每段 `quote` 至多一个接入点 | 按源码来源计数，不因优化死代码消除回溯放行 |

## 与 Rust / Zig / C / C++ 的关键差异

| 维度 | Flurry | C++ | Zig | C |
|---|---|---|---|---|
| 内联意向 vs 强制展开 | `inline fn` 表达内联意向；`quote fn` 强制要求代码接入并保留上下文接口 | `inline` 主要提供 ODR 链接语义与优化建议，不强制调用点展开 | `inline fn` 将展开纳入调用与 comptime 求值 | `inline` 仅为建议；强制展开需借助预处理宏 |
| 实参求值保证 | 普通实参按源码顺序严格求值一次 | 普通函数调用求值一次 | 普通调用规则 | 函数式宏（`#define`）按文本重复展开实参，求值次数需作者手动防护 |
| 绑定卫生与阶段接口 | 基于 CMTT 提供类型化 runtime 上下文、卫生绑定与单洞约束 | 函数调用卫生；预处理宏不卫生 | 作用域卫生，无独立 CMTT 上下文类型类别 | 预处理宏无作用域卫生与类型检查 |

具体参考：
- C++ `inline` 不要求实现必须以调用展开替代普通调用；Zig `inline fn` 将内联要求纳入函数调用处理。Flurry 的 `quote fn` 还保留代码上下文与阶段接口，不能只等同于优化提示或 token 宏。[C++ inline](https://eel.is/c++draft/dcl.inline)、[Zig inline functions](https://ziglang.org/documentation/master/#inline-fn)
- C 的函数式宏可能重复展开实参文本；保持求值次数要由宏作者另行保证。`quote fn` 的普通实参则按调用规则取得一次。[C11 §6.10.3](https://www.open-std.org/jtc1/sc22/wg14/www/docs/n1570.pdf)

## 运行时实现设计引导

1. **实参准备帧与两层清理边界**
   生成程序中先按源码顺序计算全部普通实参并准备责任，全部准备完成后，再按**形参声明顺序**将责任交付给接入主体的新鲜参数槽。默认实参从准备帧中读取先行输入。参数槽可以在后续优化中消除，但实参求值次数、对象身份以及“准备阶段 / 进入主体”两层边界必须在分析中完整保持：
   - **准备阶段失败**：只清理已取得的输入和调用者临时对象；
   - **进入主体后失败或退出**：先清理 callee 的局部对象及参数槽，再清理调用者的实参临时对象；
   - **禁止混层**：不能因为展开后在 IR 中都表现为局部绑定，就把这两层责任混在同一取得顺序里。命名实参的书写顺序影响求值顺序，绝不改变形参进入 callee 后的清理顺序。

2. **实参内部临时对象与 `CallPreparation`**
   实参的内部临时对象完整保留原调用的表达式生命周期。例如将工厂结果的标量字段传给函数时，取得字段并不意味着立即清理其父对象：后续实参和 callee 仍按普通调用顺序执行，临时父对象随后在所属表达式边界清理。展开时绝不能把每个参数绑定改成独立的完整表达式，从而把 `Drop` 提前到后续实参之前。当前展开使用 `CallPreparation` 保存这层关系，并为生成的绑定分配独立位置，避免与原实参的投影、临时值清理位置发生冲突。模式候选失败后，仍先完成本次观察的清理，再尝试下一候选。

3. **Contextual 绑定与逻辑调用退出**
   - contextual 输入直接对应已有存储位置，不要求为每个名字复制一个 runtime 对象；目标存储的访问资格与内容版本仍按实际执行更新。
   - 对比普通调用，虽然 `quote fn` 消除了调用指令，但必须完整保留相同的实参准备与逻辑退出：先取得输入，执行接入主体，交付结果，结束该次应用的局部责任，再继续 caller。调用边界被展开绝不意味着语义作用域被合并。

## 编译器实现引导

1. **确定定义类别与参数实例**：识别普通 `fn`、`inline fn` 或 `quote fn` 及本次类型/值子句实例，严格区分普通输入与 `implicit quote` contextual 输入。
2. **核验接口、阶段与单洞计数**：检查代码类别、阶段与接入点计数；未解析的来源保留待检义务，绝不先记为零。
3. **构造卫生实参准备帧**：为普通实参建立按源码排序的新鲜绑定，完整保留未使用实参的副作用及 `CallPreparation` 临时对象边界。
4. **执行绑定层上下文替换**：取得合法上下文替换，检查依赖与对象 identity，在绑定层替换主体。
5. **交付验证与清理发布**：将展开后的完整控制流、结果边界与资源契约交付 FCU elaboration 与 `fcu_verify` 检查，处理退出清理。
6. **确认 `quote fn` 展开闭合**：确认所有 `quote fn` 应用在语义阶段已完成接入；后续优化仅改变合法实现，绝不补做语义上未完成的展开。

### 关键不变量与防错底线

- **源码级单洞计数**：计数针对每份源码代码来源，绝不以展开后优化删除了节点为由绕过单洞限制。
- **展开链与预算管理**：接入链代价由实际生成规模决定；维护展开链、循环检测与预算，超限或失败报错时**同时指明应用点与生成来源**。
- **反文本替换三大不变量**：每次展开必须验证以下三条核心不变量：
  1. 同一普通实参在生成代码中**只有一个求值节点**；
  2. 同一原始 runtime 对象在替换后**严格保持对象 identity**；
  3. 每份局部责任**只有一个与实际出口精确对应的清理路径**。
- **`Any`/`any` 恢复前提**：对经过 `Any`/`any` 传递的代码，必须先恢复实际类别、上下文及结果接口，再进行上述全部检查；相容类型描述本身不提供一段可直接展开的代码。

### 诊断要素矩阵

| 违例或边界场景 | 诊断必须指明的关键信息 |
|---|---|
| `quote fn` 无法完成展开或递归预算耗尽 | 同时标注调用应用点与生成来源声明，说明当前展开链及超限原因（不退回 runtime 调用） |
| 同一段 `quote` 超过单洞限制 | 指向该段 `quote` 的源码边界以及全部冲突的显式 splice / `quote fn` 隐式接入点 |
| `implicit quote` 上下文不匹配或传入纯值 | 指明期望的 contextual 绑定名与类型、接入点可用上下文以及实际传入表达式 |
| 未恢复接口的 `Any`/`any` 代码值尝试展开或调用 | 指出代码值仍处于擦除态，缺少已恢复的代码类别、上下文或结果接口 |
| 容器/子句整数值参数越出声明域 | 指出声明域（如 `u8`/`i8`）与越界整数值，拒绝将其引入契约证明 |
| 模式 guard 观察区违例（写入外围、循环 `Drop` 或未知目标） | 指出违例调用/写入点、不满足观察契约的具体原因（或递归 `Drop` 依赖环 / 预算耗尽） |

### 机制选型速查

- 仅希望消除普通函数调用开销、允许编译器在递归或代码体积受限时安全回退为普通调用：使用 **`inline fn`**；
- 要求每次应用都在编译期确定性展开、并可能需要通过 `implicit quote` 访问调用点 runtime 绑定：使用 **`quote fn`**；
- 要求整个函数体在编译期求值并交付编译时类型或常量值：使用 **`comptime fn`**；
- 需要共享骨架并将用户正文接入明确上下文接口：使用[函数模板与测试模板](templates.md)。
