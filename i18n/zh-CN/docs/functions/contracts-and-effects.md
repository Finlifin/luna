# 函数契约与效果

**语言：** [English](../../../../docs/functions/contracts-and-effects.md) · 简体中文

## Intro

函数签名规定一个计算对外接收什么参数、交付什么结果类型；函数契约则进一步界定这些值在什么入口前提下合法、函数执行期间被允许改变哪些可观察状态，以及在函数正常返回、错误传播或提前退出之后调用方仍然可以信赖哪些事实。

在系统编程中，仅靠静态类型一致远远不足以保证调用安全：一个返回值类型完全正确的函数，仍可能经由已经失效的指针读取陈旧或悬空内存、对无符号整数执行溢出算术、在未满足前置条件时触发未定义或异常分支，或者重复消耗一个仅允许使用一次的仿射资源。在 Flurry 的设计中，类型系统与程序契约共同构成函数接口的完整边界——两者各司其职，彼此协作，但它们各自提供的静态或动态证据绝不能互相冒充。

具体而言，函数契约与效果体系同时解决四个相互关联的工程问题：

1. **入口与出口分离**：通过 `requires`、`ensures` 与 `decreases` 把调用前必须兑现的责任、正常完成后交付的承诺以及终止度量清晰地固化在接口上。
2. **行为上界与具体内容分离**：通过 `outcomes` 约束函数允许触碰的内存区域与外部效应上界，同时允许通过 `ensures` 与状态关系描述精确的值变换。
3. **可恢复失败与可恢复效应显式化**：通过结果类型上的错误限定（`!E T`）与效应限定（`#Eff T`），把失败路径与挂起请求直接纳入接口类型，而不是隐藏在未声明的全局异常或隐式副作用之中。
4. **类型命题与程序验证分层**：将编译期类型约束（PTC）与运行时值／内存／资源程序验证彻底分层，避免求解器越界、语义回退模糊或信任边界被破坏。

## 语法

~~~text
result -> (id :)? expr
verification_clause -> requires expr
    | ensures expr
    | decreases expr
outcome_clause -> outcomes expr
assumes_statement -> assumes expr
error_qualified_type -> !expr expr
effect_qualified_type -> #expr expr
program_predicate -> predicate id(parameter*) (-> expr)? clauses? block
~~~

函数、子句、`pure`、`spec` 和 `verified` 的完整语法产生式详见[全局语法](../../../../docs/grammar/syntax)。错误限定与效应限定在语法和类型系统上均隶属于函数的结果类型；具体的错误处理与效应处理能力则由 [trait 协议配合 elaboration](../traits/protocols.md#处理能力) 提供。

### 语法要素角色说明

| 产生式 | 表面形式 | 所属位置 | 语义职责与边界 |
|---|---|---|---|
| `result` | `T` 或 `result: T` | 函数返回箭头 `->` 之后 | 声明返回类型；可选具名结果标识符仅供后置契约（如 `ensures`）引用，不在函数入口创建已初始化局部变量 |
| `verification_clause` | `requires expr` / `ensures expr` / `decreases expr` | `where` 子句列表中 | 分别声明入口前置条件、正常出口后置条件以及递归／循环终止度量 |
| `outcome_clause` | `outcomes expr` | `where` 子句列表中 | 声明函数允许产生的内存读写、副作用或行为上界与规格条件 |
| `assumes_statement` | `assumes expr;` | 语句位置 | 在依赖动作之前插入受检查的前提断言，将可判定的运行时事实纳入后续路径证明 |
| `error_qualified_type` | `!E T` 或 `![E1, E2] T` | 结果类型位置 | 声明函数正常返回 `T` 或沿错误行传播错误 `E`；无错误行为 `![] T` 即普通 `T` |
| `effect_qualified_type` | `#Eff T` 或 `#[Eff1, Eff2] T` | 结果类型位置 | 声明计算在交付 `T` 之前可能向外部 handler 发起的代数效应操作行 |
| `program_predicate` | `predicate name(...) ... { ... }` | 声明位置 | 声明可用于 `safe` 规格的可执行程序谓词，不需要 `comptime` 前缀 |

需要区分三类常见语法位置：

- **声明子句（`where ...`）**：承载类型命题（如 `T :- Flip`、`T == U`）、程序前提（`requires`）、结果后置（`ensures`）、终止度量（`decreases`）与行为上界（`outcomes`）；
- **结果类型限定（`!E T`、`#Eff T`）**：直接构成函数返回类型的一部分，随调用表达式、高阶传递与泛型推导传播；
- **过程内受检前提（`assumes expr;`）**：位于执行路径上的具体语句，用于弥合静态自动证明与调用点动态条件之间的缺口。

## 正式定义

### 调用方取得的四类信息

当调用方审查一个函数声明时，需要从接口中完整取得四类互补信息，每一类都有明确的职责边界，且不能替代其他维度的检查：

| 信息 | 作用 | 不能替代的检查 |
|---|---|---|
| `requires` | 调用前必须成立的入口条件 | 不能推迟到危险操作执行之后再补检查 |
| `ensures` | 相应正常完成路径交付的结果与状态保证 | 不表示函数必定终止，也不表示必然走正常成功路径 |
| `outcomes` | 函数允许触碰的行为范围与规格条件上界 | 不单独保证读写先后次序、独占所有权或最终写入的具体值 |
| 结果及环境依赖 | 返回值依赖哪些外部对象、状态版本与资源责任 | 不因返回类型在语法上可表示，就自动延长局部存储的生命期 |

关于 `outcomes` 推导与显式声明的双向规则：

- **未显式写出 `outcomes`**：编译器依据函数主体及所有被调用操作（含隐式适配与清理 `Drop`）的契约自动推导行为摘要；
- **显式写出 `outcomes` 上界**：函数实现必须严格收敛在所声明的上界以内。编译器绝不能为了让实现通过检查，而悄悄把实现体中遗漏的写入或副作用补进对外接口声明中——接口上界是对调用方的稳定承诺。

#### 按实际控制路径组合入口与出口

入口前提与出口保证必须严格沿着函数的**实际控制流路径**进行组合，而不能将函数体视作单一的“单入口—单出口”黑盒。以下四类控制流事件都会改变退出位置及其携带的契约状态：

| 退出路径类别 | 触发方式 | `ensures` 是否适用 | 清理与状态义务 |
|---|---|---|---|
| 正常返回 | 块尾表达式或显式 `return expr;` 交付正常结果 | 适用（须在该路径上逐条证明） | 交付结果责任及依赖，清理仍留在局部作用域的其余资源 |
| 错误传播 | `error e` 或 `expr!` 沿错误行提前退出 | 不适用（正常结果未交付） | 仅应用错误路径契约，清理已取得责任的局部资源 |
| 效应早退 | 外部 handler 未恢复 continuation 而执行词法 `return` | 不适用（挂起计算未正常完成） | 按 handler 所属外层函数的返回契约检查，沿实际路径清理 |
| 调用准备失败 | 某实参求值失败、默认值失败或 `requires` 失败 | 不适用（未进入被调函数体） | 放弃后续实参求值，仅清理准备阶段已经取得的临时资源 |

任何未正常交付函数结果的控制路径，都**绝不能**引用或假定该函数正常出口的 `ensures` 保证。

下面的示例对比了“正常出口保证”与“错误提前退出路径”的分离：

```flurry
enum ParseErr {
    EmptyInput,
}

fn parse_nonzero(flag: bool) -> result: !ParseErr u32
where ensures result > 0
{
    if not flag {
        -- 错误路径提前退出：此处不交付 u32，也不承诺正常出口的 result > 0。
        error ParseErr.EmptyInput
    } else {
        1u32
    }
}

fn consume(flag: bool) -> u32 {
    let val = parse_nonzero(flag)! {
        -- 处理分支返回的 0 由调用点决定，不自动继承 parse_nonzero 的 ensures result > 0。
        ParseErr.EmptyInput => 0u32,
    };
    val
}
```

如果调用者在 `ParseErr.EmptyInput => 0u32` 之后试图声称 `val > 0`，程序验证器必须拒绝该推导，因为 `ensures result > 0` 仅覆盖 `parse_nonzero` 的正常成功出口，而不覆盖错误分支的替代值。

### 值参数与指针参数

函数接口对按值参数和指针参数给出截然不同的所有权与状态承诺：

1. **按值参数（By-Value）**：
   - 若参数类型满足 `Copy`，调用点交付一份独立副本，函数体内对参数槽位的修改完全私有；
   - 若参数类型是非 `Copy` 的仿射资源（`Once`），调用点将对应责任完整转移给被调函数，调用后原位置不再持有该资源。
2. **指针参数（Pointer）**：
   - 指针参数仅交付访问某个对象的能力及其实际内存依赖；
   - 它**不隐含**对所指对象（pointee）的独占所有权；
   - 它也**不隐含**在整个函数调用期间，该对象的内容不会经由别名或外部操作发生变化。

`read`、`write` 等 memory effect 仅刻画函数在执行期间可能触碰哪些内存位置（footprint）。至于函数返回的结果是否继续依赖输入指针、哪些内存区域在调用前后保持内容不变、哪些资源责任被移出或保留，必须由相应的状态关系与资源契约共同表达。

最典型的反例是**操作顺序对结果的决定性影响**：通过同一个指针“先写后读”和“先读后写”，拥有完全相同的行为上界 `outcomes read<target> and write<target>`，但交付的结果值截然不同：

```flurry
fn write_then_read(target: *u32, next: u32) -> result: u32
where outcomes read<target> and write<target>,
    ensures result == next and target.* == next
{
    target.* = next;
    target.*
}

fn read_then_write(target: *u32, next: u32) -> result: u32
where outcomes read<target> and write<target>,
    ensures result == target.*'old and target.* == next
{
    let old = target.*;
    target.* = next;
    old
}
```

可见，`outcomes` 给出的是“允许触碰哪些位置”的保守上界，而精确的读写顺序与最终值关系必须通过 `ensures` 表达。

下表汇总四类常见参数形态在所有权、别名可变性、内存效果和调用后事实保持上的区别：

| 参数形态 | 交付给被调函数的能力 | 调用期间外部可变性 | 所需 `outcomes` 声明 | 调用后调用者侧事实状态 |
|---|---|---|---|---|
| 按值 `Copy` 参数 | 独立副本；函数体内修改完全私有 | 与外部完全隔离 | 无需外部内存 effect | 调用者原变量不受影响 |
| 按值非 `Copy`（`Once`）参数 | 完整资源所有权与清理责任 | 转移后原位置不可再访问 | 清理或内部操作按实际主体计入 | 调用者原位置已移出，不再有效 |
| 指针参数（只读上界） | 访问目标对象的能力及其依赖 | 仅凭指针本身不隐含独占或全局不变 | `outcomes read<p>` | 无写入冲突时保持内容版本；有并发／别名风险仍按可达性判定 |
| 指针参数（读写上界） | 读取与写入目标对象的能力 | 可能经本指针或别名发生内容版本变更 | `outcomes read<p> and write<p>` | 目标及潜在别名位置旧事实失效，改由 `ensures` 建立新事实 |

### 两类规格系统

Flurry 将**类型命题（PTC，Propositional Type Constraints）**与**程序验证（Program Verification）**严格分为两套独立系统。之所以必须分层，是因为二者的判定算法、阶段归属以及可信计算基（TCB）边界截然不同：

| 维度 | 类型命题（PTC） | 程序验证层（Program Verification） |
|---|---|---|
| 典型命题内容 | trait 实现约束（`T :- Copy`）、类型相等（`T == U`）、类型结构与种类条件 | 运行时下标范围、整数算术不溢出、内存存活／读写权限、关联标量比较、回调行为影响 |
| 求解阶段与职责 | 类型检查与 elaboration 期间决定类型形成、重载与实现选择 | normalized IR（`safe`）与 instantiated IR（`verified`）上证明程序状态安全 |
| 失败语义 | 编译期类型／约束错误，绝不回退为运行时检查 | 缺少静态证明时可借助受检 `assumes`（`safe`），或在 `verified` 中拒绝交付 |
| 求解器隔离 | 仅接收类型命题，绝不吸收运行时状态或 `assumes` 事实 | 接收内存状态、运行时数值、路径事实与关联标量观察身份 |

虽然两者可以在源码表面共同出现在 `where requires ...` 子句中，但编译器在**证明之前**就必须依据声明种类完成明确分类，绝不允许混用求解器，更不允许在类型命题证明失败后静默回退到程序验证去“另作解释”。

#### 程序 `predicate` 与内存效果规格的语义边界

- 程序 `predicate` 可以直接用于 `safe` 规格中，**不需要**添加 `comptime` 前缀；
- 用于计算运行时布尔真值的**可执行规格**（例如 `index < length`），与用于声明内存访问许可的**memory effect 规格构造**（例如 `outcomes read<target>`）具有不同语义：在契约中写出 `read<target>` 只是声明允许读取该位置，**绝不等于**在检查契约时立即解引用读取该地址。

#### 值依赖的深层扫描与 normal-form 类型索引隔离

判断一条 `requires` 约束属于 PTC 还是程序验证，不能只看最外层的运算符，因为值依赖可能嵌套在条件分支或局部块内部：

~~~flurry
fn checked(flag: bool) -> bool
    where requires do { let selected = flag; selected } {
    true
}
~~~

尽管该条件最外层是 `do { ... }` 块，但其内部依赖了普通函数值参数 `flag`，因此这条前置条件归属于**程序验证**：当传入 `false` 时，入口检查会拒绝进入函数主体。

分类规则同时包含两条精细边界：

1. **调用表达式实参参与分类，但不赋予任意函数判定器资格**：如果 `requires` 中的函数调用传入了值实参，该约束归入程序谓词；但这并不意味着任意普通函数调用都已经自动具备合法的运行时判定器（例如含副作用或不可终止的函数仍不能充当合法程序判定器）。
2. **normal-form 类型的 comptime 值索引不污染外层类型约束**：如果一个类型参数或 trait 约束内部出现了带 comptime 值索引的 normal-form 类型（例如 `Holder<enabled> :- Flags<enabled>` 或 `T == Tagged<enabled>`），该 comptime 值索引**不会**使包围它的 trait 约束或类型相等命题退化为程序谓词——类型形成仍由类型系统独立检查，类型身份继续保留其原本的 normal-form 头。

下表总结 `where requires ...` 中常见表面形式在**证明启动之前**的静态分类规则：

| 表面约束形式 | 分类结果 | 负责系统 | 证明失败时的处理 |
|---|---|---|---|
| `T :- SomeTrait`、`Holder<n> :- Flags<n>` | 类型命题 | PTC | 静态类型错误；不回退为程序条件 |
| `T == U`、`A.as(Spec).Out == B.as(Spec).Out`（`Out: Type`） | 类型命题 | PTC | 静态类型错误；不回退为程序条件 |
| `x < length`、`do { let s = flag; s }` | 程序条件 | 程序验证层 | 需静态证明或受检 `assumes` |
| `A.as(Spec).limit == B.as(Spec).limit`（`limit: u8`） | 程序条件 | 程序验证层 | 依据声明标量类型分类，不加入 PTC 类型假设 |
| `Holder<false>.as(Flags<false>).flag`（无普通形参） | 程序条件 | 程序验证层 | 仍归程序验证与调用检查，不成为 PTC 类型假设 |

#### 关联标量比较、关联常量读取与 `assumes` 事实传递

**1. 关联标量相等 vs 关联类型相等**

两个关联标量之间的 `==` 或 `!=` 同样属于**程序条件**，即便表达式中完全没有引用任何普通函数参数。编译器严格依据关联成员的**声明类型**区分“关联标量相等”与“关联 `Type` 相等”：

- 若成员声明为值类型（如 `assoc flag: bool` 或 `assoc bound: u8`），其比较进入**程序验证**；
- 若成员声明为 `Type`（如 `assoc Item: Type`），其比较属于 **PTC 类型命题**。

分类完全在证明启动之前依据声明确定，绝不以“先试着当 PTC 证明，失败后再回退为程序条件”的方式决定语义。

下面的对照示例展示了两种表面相似的 `==` 约束如何进入截然不同的规格系统：

```flurry
trait Spec {
    assoc Out: Type;
    assoc limit: u8;
}

-- 类型命题（PTC）：Out 声明为 Type，因此 A.as(Spec).Out == B.as(Spec).Out 在类型层求解。
fn same_output(x: A.as(Spec).Out) -> B.as(Spec).Out
where A :- Spec, B :- Spec, requires A.as(Spec).Out == B.as(Spec).Out
{
    x
}

-- 程序条件（Program Verification）：limit 声明为 u8 标量，即使未引用普通函数参数，
-- A.as(Spec).limit == B.as(Spec).limit 仍归入程序验证，而非 PTC 类型假设。
fn aligned_limits() -> bool
where A :- Spec, B :- Spec, requires A.as(Spec).limit == B.as(Spec).limit
{
    true
}
```

**2. 程序谓词读取已检查的关联常量**

程序谓词可以直接读取已经过类型检查的 trait 关联常量。该关联常量的初始化器仍遵循正常的 `comptime` invocation 规则；允许谓词读取关联常量，并不意味着允许在谓词中直接调用任意函数：

~~~flurry
comptime fn invert(value: bool) -> bool { not value }
trait Flags where enabled: bool { assoc flag: bool = invert(enabled); }
struct Holder where enabled: bool {}
impl Flags<enabled> for Holder<enabled> where enabled: bool {}

comptime fn checked(value: bool) -> bool
    where requires value or Holder<false>.as(Flags<false>).flag
{
    true
}
fn decide(comptime value: bool) -> bool { value }
fn example() -> bool { decide(checked(true)) }
~~~

在此过程中，编译器遵守三项关键机制：

- **依赖闭包完整性**：在构建必需的 `comptime` invocation 时，前置条件（`requires`）与后置条件（`ensures`）所引用的关联常量初始化器及其辅助函数（如上例的 `invert`）都会一并纳入依赖闭包；
- **未完成初始化器的保守范围**：在程序分析阶段，对尚未完成求值的关联常量只保留其静态类型范围，绝不提前猜测其初始化结果；
- **短路分支合流与失效关系丢弃**：对于 `or`／`and` 短路逻辑合流之后的程序状态，如果某个局部观察的身份已经在某条分支上失效，分析器只保留最终的布尔结果范围，同时丢弃已经失效的旧关系，不能继续利用失效证明推导后续条件。

**3. 无普通形参的纯关联条件与受检 `assumes`**

程序条件不必依赖任何普通函数形参。接续上例中的 `Flags` 与 `Holder` 声明，下面的无参函数同样合法地携带程序前置条件：

~~~flurry
comptime fn guarded() -> bool
    where requires Holder<false>.as(Flags<false>).flag
{
    true
}
~~~

无论是直接写该关联条件，还是对其施加 `not`、与布尔字面量比较、包裹在局部块或条件分支中，都统一保留为程序前置条件。其真假完全由程序验证与调用检查处理，**不会**被偷偷加入 PTC 的类型假设集合中；并且再次强调，分类发生在证明之前，失败的类型相等或 trait 证明绝不会改按程序条件解释。

当调用点尚无法静态证明该关联条件成立时，可以先通过受检查的 `assumes` 语句建立事实：

~~~flurry
fn staged() -> bool {
    decide(do {
        assumes Holder<false>.as(Flags<false>).flag;
        guarded()
    })
}
~~~

程序验证器使用三元组 **`(接口实例, 成员, Self)`** 作为关联标量的唯一观察身份，并在通过 `assumes` 或 `ensures` 建立事实后，将该同一常量的事实精确传递给后续被调用者：

- 只要接口参数（如 `Flags<true>` vs `Flags<false>`）、成员名或 `Self` 类型中**任意一项不同**，就属于不同的观察身份，**绝不能**复用已有事实；
- 这里的 `assumes` 依然是**受实际检查的断言**：如果该关联常量在运行时／求值时实际为 `false`，该次 invocation 会直接按断言失败中止，而不是将其变成一条无条件的类型假设。

下面的拒绝例标明了 `(接口实例, 成员, Self)` 三元组身份的严格边界：

```flurry
-- 拒绝：assumes 建立的是 Flags<true> 的事实，接口参数与 guarded() 所需的 Flags<false> 不同，
-- 不能跨接口实例复用关联标量事实。
fn invalid_cross_instance() -> bool {
    decide(do {
        assumes Holder<true>.as(Flags<true>).flag;
        guarded()
    })
}
```

**4. 关联整数上界与跨调用的后置条件传递**

相同的观察身份规则完整适用于关联整数上界。下面是一段独立示例，展示生产者 `produce` 的后置条件如何直接满足消费者 `checked` 的前置条件：

~~~flurry
typealias Byte = u8;
comptime fn keep(value: Byte) -> Byte { value }
trait Limits where maximum: Byte { assoc bound: Byte = keep(maximum); }
struct Holder where maximum: Byte {}
impl Limits<maximum> for Holder<maximum> where maximum: Byte {}

comptime fn produce() -> result: Byte
    where ensures result < Holder<9>.as(Limits<9>).bound
{
    let value: Byte = 8;
    assumes value < Holder<9>.as(Limits<9>).bound;
    value
}
comptime fn checked(value: Byte) -> Byte
    where requires value < Holder<9>.as(Limits<9>).bound { value }
fn decide(comptime value: Byte) -> Byte { value }
fn example() -> Byte { decide(checked(produce())) }
~~~

在这一事实传递过程中，以下四条边界严格成立：

1. 关联常量本身的观察身份不会因普通函数调用而失效；
2. 可修改的局部变量依然受版本控制：如果调用方在拿到返回值之后修改了该变量，修改前建立的范围证明立即失效，不能继续沿用；
3. 后置条件传递的是**已经证明的符号关系**，程序分析器不会为了传递关系而在分析期间重新执行关联常量的初始化器；
4. 证明了 `x < Holder<9>.as(Limits<9>).bound`，绝不能据此推断 `x < Holder<8>.as(Limits<8>).bound` 或其他任何不同实例具有相同上界。

```flurry
-- 拒绝：修改局部变量 v 使其进入新版本，此前由 produce() 后置条件建立的
-- v < Holder<9>.as(Limits<9>).bound 证明已随版本变更失效，不能再满足 checked(v)。
comptime fn invalid_after_mutation() -> Byte {
    var v = produce();
    v = 9;
    checked(v)
}
```

**5. 泛型成员契约中的延后实现证明**

泛型容器的成员函数可以在其程序契约中直接引用由 `impl` 提供的关联值，而无需在成员自己的 `where` 子句中重复书写编译器已能从实现表中证明的 trait 约束：

```flurry
typealias Byte = u8;
trait Bounds where limit: Byte { assoc bound: Byte = limit; }
struct Holder where limit: Byte {
    pub comptime fn checked(value: Byte) -> result: Byte
        where requires value < Self.as(Bounds<limit>).bound,
              ensures result < Self.as(Bounds<limit>).bound
    {
        value
    }
}
impl Bounds<limit> for Holder<limit> where limit: Byte {}
```

这一延后验证机制遵循五项精确规则：

1. **先保留身份、后证明实现**：成员契约中的关联读取先完整保留其 `(接口实例, 成员, Self)` 身份；待实现表检查完成后，再回到该成员的声明上下文中证明所需接口成立。
2. **声明顺序无关**：`impl Bounds<limit> for Holder<limit>` 写在 `struct Holder` 之前或之后，对验证结果完全没有影响；trait 默认方法与显式实现方法均适用此规则。
3. **字面量初始化器同样保持观察身份**：即使关联常量的初始化器只是一个简单字面量或直接转发 `limit`，调用处的关联标量读取仍保持同一观察身份，受检查的 `assumes` 仍可据此向方法契约传递事实。
4. **不增加隐式公开约束，也不姑息缺失实现**：这一延后检查不会为成员签名暗中注入额外的公开 `where` 约束，也不会在检查契约时先假定实现成立——即使该成员从未被任何调用点调用，只要缺少必需的 `impl`，整个声明仍会被静态拒绝。
5. **子接口继承必须显式满足子接口**：当通过子接口读取继承自父接口的关联成员时，必须证明所请求的**子接口**成立，仅存在父接口的实现不足以通过检查。

```flurry
trait ParentBound where limit: u8 { assoc bound: u8 = limit; }
trait ChildBound :- ParentBound<limit> where limit: u8 {}

struct OnlyParent where limit: u8 {
    -- 拒绝：虽然存在 ParentBound 实现，但契约通过子接口 ChildBound<limit> 读取，
    -- 缺少 ChildBound<limit> for OnlyParent<limit> 实现时，即使该方法从未被调用也会拒绝。
    pub comptime fn bad(value: u8) -> u8
        where requires value < Self.as(ChildBound<limit>).bound
    {
        value
    }
}
impl ParentBound<limit> for OnlyParent<limit> where limit: u8 {}
```

**6. 容器不可变值参数在普通方法契约中的符号身份**

泛型容器声明的不可变值参数（如 `struct Limit where maximum: u8`）可以直接出现在其普通方法的 `requires` 与 `ensures` 契约中：

```flurry
struct Limit where maximum: u8 {
    pub fn keep(value: u8) -> result: u8
        where requires value <= maximum,
              ensures result <= maximum
    {
        value
    }

    pub fn forward(value: u8) -> result: u8
        where requires value <= maximum,
              ensures result <= maximum
    {
        Self.keep(value)
    }
}
```

规则细节如下：

- **独立符号身份**：定义检查阶段为每个已声明的容器标量捕获分配独立的符号身份，绝不把未知的 `maximum` 猜测为某个具体常量；
- **按种类替换与事实联合传递**：调用时严格按照形参的 `Type`／值种类对契约进行替换，并将调用点仍有效的捕获事实与实参事实一并传给被调方法。例如 `Limit<10>.forward(9)` 满足 `9 <= 10` 通过检查，而 `Limit<10>.forward(11)` 则因违反 `requires` 而被拒绝；
- **不同捕获参数互不混淆**：若容器同时声明 `where left: u8, right: u8`，两者拥有独立符号身份；仅凭 `value <= left` 绝不能推导出 `value <= right`；
- **控制流一致性**：短路条件运算符（`and` / `or`）两侧共享同一捕获参数的符号身份，条件分支与函数返回均延续已经证明的关系；
- **依赖域不变性**：复用声明自身的值绑定时，其依赖域（declared domain）必须保持不变；如果在前面替换了某个 `Type` 输入导致依赖域发生变化，绝不能把旧域下的符号值冒充为新域中的值。

下面的示例展示两个不同容器值参数保持独立符号身份的边界：

```flurry
struct TwoBounds where left: u8, right: u8 {
    pub fn require_right(value: u8) -> u8
        where requires value <= right
    {
        value
    }

    -- 拒绝：left 与 right 拥有独立符号身份，仅凭 value <= left 不能证明 value <= right。
    pub fn invalid_mix(value: u8) -> u8
        where requires value <= left
    {
        Self.require_right(value)
    }
}
```

### 受检前提与证明

Flurry 通过 `safe` 与 `verified` 两个不同层次，在工程可用性与形式化保证之间提供清晰的渐进路径：

| 维度 | `safe` 检查模式（默认） | `verified fn` 验证模式 | `unsafe fn` 边界 |
|---|---|---|---|
| 主要检查 IR 层级 | normalized IR | instantiated IR（实现证明） | 由调用方显式 `unsafe` 块承担契约责任 |
| 自动证明不足时的处理 | 若条件具备合法运行时判定器，可在依赖动作前写 `assumes expr;` 建立受检事实 | 必须完成对应的形式化实现证明，禁止带着未通过的证明交付程序 | 不由自动证明器补齐，由开发者审计保证 |
| 调用传染性 | 默认上下文 | 调用 `verified fn` **不会**把调用者整体改成 `verified`；调用方按普通声明契约检查自身调用 | 须在显式 `unsafe` 上下文中调用 |
| 运行时检查边界 | `assumes` 只能证明它**实际检查的条件**，绝不能复活已移出的资源责任或已失效的指针 | 证明已覆盖的前提可静态消除冗余检查，未消除部分仍遵循契约语义 | 跳过受控安全边界，错误将导致未定义行为 |

交付程序之前的强制门禁：无论调用方自身是普通 `safe` 函数还是 `verified` 函数，只要程序依赖了某个 `verified fn`，在最终生成／链接可执行产物之前，该 `verified fn` 的实现证明依赖必须全部成立；禁止把证明失败的 `verified` 实现链接进交付产物。

以下示例说明 `assumes` 的能力边界——它只能建立关于有效值的受检布尔事实，绝不能绕过所有权移动检查：

```flurry
struct Resource { id: u32 }
fn consume_res(r: Resource) -> u32 { r.id }

-- 拒绝：assumes 不能复活已经移出的资源责任。
fn invalid_resurrect(r: Resource) -> u32 {
    let first = consume_res(r);
    assumes first == first;
    consume_res(r)
}
```

### 函数修饰的不同承诺

不同函数修饰符各自表达正交的行为承诺，读者和编译器都不能把一种修饰符误解为附带另一种未声明的保证：

| 形式 | 本篇关注的承诺 | 明确不包含的承诺 |
|---|---|---|
| 普通 `fn` | 按实际契约（`requires` / `ensures` / `outcomes`）检查行为；可包含内存读写、外部状态修改和 I/O 输出 | 不承诺引用透明，不承诺自动终止 |
| runtime `pure fn` | 承诺 **P4 值确定计算**（相同输入产生相同结果，无外部可观察副作用） | **不自动保证终止**（允许未证有限的循环或递归）；不能直接用作 runtime 默认值而跳过有限性证明 |
| 可执行 `spec fn` | 承诺 **P3 稳定观测、确定性及合法入口下全定义（有限完成）** | 不允许任意修改外部状态或发散 |
| `verified fn` | 对其声明的 `requires`／`ensures` 等契约在 instantiated IR 承担完整实现证明 | 不把调用方强制升级为 `verified` |
| `unsafe fn` | 契约中存在超出安全检查自动验证范围的前提，由显式 `unsafe` 调用边界承担责任 | 不免除类型检查或接口签名一致性 |
| `comptime pure fn` | 编译时纯性遵循其独立的编译期可信承诺与规范化政策 | 不直接套用 runtime P3／P4 的内存与副作用模型 |

完整的纯度等级（P0–P4）定义详见[运行时纯度](../resource-management/runtime-purity.md)。此外，ABI 属性（例如 `^attrs.abi(.c)`）与 `inline` 修饰符只影响调用约定或代码展开策略，**绝不代替**上述任何行为、纯度或验证承诺。

## 常见示例

以下示例覆盖契约与效果的核心工程场景；标有 `-- 拒绝：` 的代码块均独立于合法程序，用于标明静态拒绝边界。

### 除法前提与正常结果

~~~flurry
fn quotient(numerator: u32, denominator: u32) -> result: u32
where requires denominator != 0,
    ensures result <= numerator
{
    numerator / denominator
}

fn checked_quotient(numerator: u32, denominator: u32) -> u32 {
    assumes denominator != 0;
    quotient(numerator, denominator)
}

test {
    println("{}", checked_quotient(20, 3));
}
~~~

输出 `6`。逐条剖析其契约流：

1. `quotient` 在签名上声明了入口前提 `requires denominator != 0` 以及正常结果保证 `ensures result <= numerator`，其中 `result` 是规格专用的具名返回结果绑定，函数体直接返回 `numerator / denominator` 即可；
2. `checked_quotient` 对任意传入的 `denominator` 尚不能静态证明其非零，因此在调用 `quotient` 之前显式写入 `assumes denominator != 0;`；
3. 如果运行时传入 `denominator == 0`，受检失败路径会在 `assumes` 处拦截并退出，根本不会进入 `quotient` 或执行除零指令。

```flurry
-- 拒绝：既没有静态证明 denominator != 0，也没有在调用前通过 assumes 建立受检事实。
fn unchecked_quotient(numerator: u32, denominator: u32) -> u32 {
    quotient(numerator, denominator)
}
```

### 效应完成后的结果保证

当函数返回类型带有代数效应限定 `#Eff T` 时，具名结果 `result` 绑定的是**整个 computation 正常完成之后最终交付的 `T` 值**，而不是中途某次效应操作由 handler 回复的响应值。

~~~flurry
effect poll() -> bool;

fn keep(flag: bool) -> result: #poll bool
    where ensures result == flag'old
{
    poll()#;
    flag
}

fn checked_keep() -> result: bool where ensures result {
    keep(true)# { poll() => false, }
}
~~~

`checked_keep` 返回 `true`，并满足 `ensures result`。这里需要准确把握四条边界规则：

1. **操作响应与函数结果分离**：`poll()#` 从 handler 收到响应 `false`，但该响应仅是本次效应操作的返回值，不会替代 `keep` 的最终返回值 `flag`（`true`）；
2. **私有按值参数免受 handler 篡改，共享状态则必须失效**：`keep` 的按值参数 `flag` 属于当前帧私有存储，外部 handler 执行期间无法暗中改写它，因此 `flag == flag'old` 可跨越 `poll()#` 保持成立；但凡是可以被 handler 写入的词法变量、已经暴露地址的局部存储以及相关外部内存观测，在效应挂起并恢复之后都**必须失效**，绝不能沿用挂起前的旧事实；
3. **`quote fn` 与 handler 词法 `return`**：上述规则完全适用于 `quote fn` 的确定性展开。如果某个 handler 分支没有恢复 computation，而是直接执行了词法 `return`，此时检查的是该 handler **所属外层函数**的返回契约；尚未正常完成的 computation 绝不对外提供其 `ensures` 保证；
4. **逐路径证明**：后置条件仍须在函数的每一条正常返回路径上分别证明；无法静态自动证明时，须按既有的受检前提规则处理。

下面的对比说明了“私有按值参数跨效应保持事实”与“外部可达指针跨效应必须失效”的边界：

```flurry
-- 拒绝：target 指向的外部存储可能在 poll()# 挂起期间被 handler 修改，
-- 不能在 poll()# 返回后继续依赖挂起前建立的 target.* == 1 事实。
fn invalid_stale_across_effect(target: *u32) -> result: #poll u32
    where requires target.* == 1,
          ensures result == 1
{
    poll()#;
    target.*
}
```

当 handler 分支执行词法 `return` 提前退出外层函数时，检查的是外层函数自身的后置条件，而不是尚未完成的 `keep` 的 `ensures`：

```flurry
fn early_exit_handler() -> result: bool
    where ensures not result
{
    -- poll() 分支直接以词法 return 退出 early_exit_handler：
    -- keep(true) 未正常完成，因此不提供其 ensures result == true；
    -- 此处仅需满足外层函数 early_exit_handler 的 ensures not result。
    let _ = keep(true)# {
        poll() => return false,
    };
    false
}
```

#### 开放函数在完整效应行内的定义检查

当一个开放函数（携带 `comptime` 参数）在其返回类型中已经给出了**完整的效应行**时，定义检查器同样会在该效应行内直接检查整个函数主体。`comptime` 参数只决定后续调用点的实例化分支选择，**绝不能**让尚未选中的分支绕过效应行资格检查：

~~~flurry
effect read() -> bool;

fn selected(comptime enabled: bool) -> #read bool {
    inline if enabled { read()# } else { false }
}

fn forward(comptime enabled: bool) -> #read bool {
    let value = selected(enabled);
    if value { true } else { false }
}

fn run() -> bool {
    forward(true)# { read() => true, }
}
~~~

在 `forward` 中：

- `selected(enabled)` 在 `forward` 允许的 `#read` 行内直接执行并交付 `bool` 给局部变量 `value`，同时效应需求保留在 `forward` 对外的 `#read bool` 接口上；
- 函数声明的效应行**只覆盖函数主体**，**不自动授权**该函数的参数默认值或 `comptime` 选择条件去发出效应请求；
- 如果开放函数返回闭包（开放闭包工厂），同样遵循清晰边界：工厂构造阶段触发的效应、外层安装的 handler 以及后续对返回闭包的调用各自保持原有的执行边界，而闭包中的拥有型捕获仍沿实际完成路径或提前退出路径严格清理一次。

```flurry
effect log_msg() -> ();

-- 拒绝：selected 的返回行仅包含 #read，即使 enabled == false 时未选该分支，
-- 定义检查仍拒绝在未声明的分支中发起未授权的 log_msg() 效应请求。
fn invalid_branch_effect(comptime enabled: bool) -> #read bool {
    inline if enabled {
        log_msg()#;
        read()#
    } else {
        false
    }
}
```

#### 泛型效应调用在已声明行内的类型推断

当泛型函数调用在已声明的效应行内执行时，外层期望的结果上下文约束的是**调用完成之后交付的值类型**，而不是把整个 `#Eff T` computation 类型与普通值类型 `T` 错误地判为相等：

~~~flurry
effect obtain() -> T where T;

fn fetch(comptime enabled: bool) -> #obtain<T> T where T {
    inline if enabled { obtain<T>()# } else { obtain<T>()# }
}

fn fetch_flag(comptime enabled: bool) -> #obtain<bool> bool {
    fetch(enabled)
}
~~~

这里的类型推导与行校验分两步完成：

1. **依据值结果域与实参推导泛型参数**：`fetch_flag` 声明的交付结果域 `bool` 已足以将本次 `fetch(enabled)` 的泛型参数 `T` 推导为 `bool`；如果调用还包含普通实参或计算型元组包，它们也会共同提供推导依据。
2. **精确核验实例化后的效应操作与允许行**：推导得到 `T = bool` 后，编译器仍必须核验实际产生的效应操作 `obtain<bool>` 是否属于 `fetch_flag` 声明的允许行 `#obtain<bool>`——绝不能用 `obtain<char>` 或另一个恰好也返回 `bool` 的不同效应操作去冒充 `obtain<bool>`。

此外，如果上下文显式要求一个**完整的 computation 类型**（而非行内执行并取得交付值），编译器保留完整的 `#Eff T` 类型，不套用上述行内结果交付的推导规则。需要说明当前实现边界：这一类型规则并不表示编译器已经完整支持一等 computation 存储——当前将 computation 作为一等局部值保存并在稍后恢复执行的解释／IIR 路径尚未完整接通。

```flurry
effect alt_obtain() -> bool;

-- 拒绝：alt_obtain() 与 obtain<bool>() 即使结果类型同为 bool，
-- 仍属于不同的效应操作，不能在 #obtain<bool> 行中互相替代。
fn invalid_effect_substitution() -> #obtain<bool> bool {
    alt_obtain()#
}
```

### 通过普通结果表达可恢复失败

当某种边界输入（例如除数为零）属于调用者需要正常感知并恢复的业务失败、而不希望将其作为入口契约失败中止程序时，应当把该失败建模为函数返回类型上的错误限定（`!DivideErr u32`）：

~~~flurry
enum DivideErr {
    ZeroDivisor,
}

fn divide(numerator: u32, denominator: u32) -> !DivideErr u32 {
    if denominator == 0 {
        error DivideErr.ZeroDivisor
    } else {
        numerator / denominator
    }
}

fn half_quotient(numerator: u32, denominator: u32) -> !DivideErr u32 {
    let value = divide(numerator, denominator)!;
    value / 2
}

test {
    let first = half_quotient(20, 2)! {
        DivideErr.ZeroDivisor => 0,
    }
    let second = half_quotient(20, 0)! {
        DivideErr.ZeroDivisor => 0,
    }
    println("{} {}", first, second);
}
~~~

输出 `5 0`。第二次调用在 `divide(20, 0)` 中返回 `error DivideErr.ZeroDivisor`，`half_quotient` 中的传播算子 `!` 立即中止当前函数，不再执行 `value / 2`，将错误沿错误行交还给调用点；调用点在 `! { ... }` 处理器中给出替代值 `0`。错误行与成功返回类型属于被调函数的静态接口，而如何从错误恢复则完全由调用方的处理位置决定。

下表对比 `requires`（入口契约）与 `!E T`（错误限定类型）的适用场景：

| 选择 | 建模方式 | 违规／失败语义 | 典型适用场景 |
|---|---|---|---|
| 入口契约 `requires` | `fn f(d: u32) -> u32 where requires d != 0` | 调用方义务；须静态证明或在调用前经 `assumes` 受检建立 | 内部不变量、数组边界、底层算术安全前提 |
| 错误限定 `!E T` | `fn f(d: u32) -> !DivideErr u32` | 正常可恢复的控制分支；由调用方用 `!` 传播或 `! { ... }` 处理 | 外部输入解析、I/O 错误、配额不足、可预期业务失败 |

### 允许修改的范围与结果内容分别表达

~~~flurry
fn replace(target: *u32, next: u32) -> previous: u32
where outcomes read<target> and write<target>,
    ensures target.* == next
{
    let saved = target.*;
    target.* = next;
    saved
}

test {
    let current: u32 = 4;
    let previous = replace(current.ref, 9);
    println("{} {}", previous, current);
}
~~~

输出 `4 9`。这里两个子句各司其职：

- `outcomes read<target> and write<target>` 授予函数读写 `target` 指向位置的权限上界；
- `ensures target.* == next` 承诺函数正常完成后 `target` 所指位置必然存放着 `next`；
- 返回值 `previous` 来自写入之前读取的副本 `saved`。

如果签名只写了 `outcomes read<target> and write<target>` 而省略了 `ensures target.* == next`，那么调用方只知道 `replace` **可能**改写 `target`，但无法在调用后静态推导出 `current` 一定等于 `9`。

反过来，若接口声明了更严格的行为上界（例如只读），函数体中任何越界写入都必须被编译器静态拒绝：

~~~flurry
-- 拒绝：只读上界不允许主体中的写入。
fn invalid_read_only(target: *u32)
where outcomes read<target>
{
    target.* = 0;
}
~~~

此外，`outcomes` 上界同时约束函数体退出时由编译器隐式触发的 `Drop` 清理操作：

~~~flurry
struct WriteOnDrop {
    slot: *u32,
}
impl Drop for WriteOnDrop {
    fn drop(*self) {
        self.slot.* = 0;
    }
}

-- 拒绝：函数体表面只做了读取，但局部变量 guard 离开作用域时隐式调用 Drop 写入 target，
-- 超出了显式声明的 outcomes read<target> 上界。
fn invalid_hidden_drop_write(target: *u32) -> u32
where outcomes read<target>
{
    let guard = WriteOnDrop { slot: target };
    target.*
}
~~~

### 接口保留效应请求

~~~flurry
effect read_number() -> u32;

fn bounded_input() -> #[read_number] u32 {
    let value = read_number()#;
    if value > 10 {
        10
    } else {
        value
    }
}

test {
    let value = bounded_input()# {
        read_number() => 12,
    }
    println("{}", value);
}
~~~

输出 `10`。处理分支 `read_number() => 12` 响应的是操作本身要求的类型 `u32`；恢复执行后，`bounded_input` 继续运行截断逻辑 `if value > 10 { 10 } else { value }`，再将最终结果 `10` 交付给整个 `# { ... }` handler 表达式。需要注意区分三个不同位置的类型要求：

1. **操作响应类型**：由 `effect read_number() -> u32` 规定；
2. **被处理主体结果类型**：由 `bounded_input` 声明的交付类型 `u32` 规定；
3. **整个 handler 表达式结果类型**：由正常完成分支与所有非恢复退出分支共同确定。

更复杂的恢复次数、多发 continuation 与资源清理规则见[handler 的类型与恢复契约](../type/handlers.md)。

### Pure 允许内部计算，spec 用于可执行规格

~~~flurry
pure fn smaller(left: u32, right: u32) -> u32 {
    var result = left;
    if right < result {
        result = right;
    }
    result
}

spec fn within(index: usize, length: usize) -> bool {
    index < length
}

test {
    println("{}", smaller(8, 3));
    assumes within(2usize, 4usize);
}
~~~

输出 `3`。`pure fn`（P4）并不禁止函数体内部使用可变局部变量（`var result`）或命令式控制流来组织计算——纯度约束的是函数对外的**可观察行为与结果确定性**，而不是强迫实现写成无局部状态的函数式风格。`spec fn`（P3）则强调稳定观测、确定性与合法入口下有限完成，适合充当访问前建立规格事实的可执行谓词（如 `within`）。再次强调：`pure fn` 不会自动给予任意递归函数类似 `spec fn` 的有限完成保证。

### 调用 verified 实现

~~~flurry
verified fn increment(value: u32) -> result: u32
where requires value < 4294967295u32,
    ensures result == value + 1
{
    value + 1
}

fn next(value: u32) -> u32 {
    assumes value < 4294967295u32;
    increment(value)
}

test {
    println("{}", next(41));
}
~~~

输出 `42`。这个例子体现了 `safe` 与 `verified` 的解耦协作：

- 调用者 `next` 仍是普通 `safe` 函数，它通过 `assumes value < 4294967295u32;` 兑现 `increment` 的入口前提即可合法调用；
- `increment` 自身标注了 `verified fn`，因此编译器必须在 instantiated IR 上证明：对于所有满足 `value < 4294967295u32` 的输入，其实现体既不溢出且必满足 `result == value + 1`；
- 如果把 `increment` 的函数体错误改成直接返回原 `value`，那么即便 `next` 侧的前提检查完全合法，程序依然因 `increment` 的实现证明失败而无法交付。

### Trait 方法中的纯度承诺

在 trait 接口中声明的 runtime `pure fn` 对所有实现施加 **P4 承诺**：

- 具体 `impl` 中即使省略了 `pure` 关键字拼写，其实现体也**必须兑现**接口声明的 P4 纯度承诺；
- trait 默认方法以及被覆盖后的实现方法同样遵守该约束；
- 泛型函数可以完全依据已建立的 trait 约束（例如 `where T :- Flip`）在定义处组合纯度证明，而无需提前选定具体实现类型。

~~~flurry
trait Flip {
    pure fn flip(self) -> Self;
}

impl Flip for bool {
    fn flip(self) -> Self { not self }
}

pure fn flipped(value: T) -> T
where T :- Flip
{
    value.flip()
}

test { println("{}", flipped(false)); }
~~~

输出 `true`。此处有两条不可逾越的反向边界：

1. **不能由单一实现反推泛型纯度**：如果 `Flip` 接口本身声明的是普通 `fn flip(self) -> Self`（未带 `pure`），即便 `impl Flip for bool` 自身恰好是纯的，也绝不能据此证明泛型函数 `pure fn flipped(value: T) -> T where T :- Flip` 对任意 `T` 都是纯的；
2. **接口的 P4 不附带终止性**：即便 `Flip.flip` 在接口上声明了 `pure fn`，把 `value.flip()` 放进 runtime 默认参数值中时，仍需额外证明该具体调用能在合法入口下有限完成。

```flurry
trait UnspecifiedFlip {
    fn flip(self) -> Self;
}
impl UnspecifiedFlip for bool {
    pure fn flip(self) -> Self { not self }
}

-- 拒绝：接口 UnspecifiedFlip.flip 未承诺 pure，不能仅凭 bool 实现纯就证明泛型调用为 P4。
pure fn invalid_generic_flip(value: T) -> T
where T :- UnspecifiedFlip
{
    value.flip()
}
```

## 与 Rust / Zig / C / C++ 的关键差异

不同语言各自提供了保护运行时前提、表达可恢复错误和限定函数行为的手段：

| 设计维度 | Flurry | C / C++ | Rust | Zig |
|---|---|---|---|---|
| 入口前提与后置保证 | 语言内置 `requires`／`ensures`／`decreases`，与 `assumes`、`safe` 与 `verified` 集成 | 依赖 `assert`、显式条件分支或外部静态分析工具／契约提案 | 依赖 `assert!`／`debug_assert!`、新类型包装或外部验证工具 | 依赖 `std.debug.assert`、`if` 守卫与编译期检查 |
| 内存与行为效果组合 | 通过 `outcomes` 参与访问权限、内存版本失效与资源责任组合 | 无内建效果上界系统（依赖 `const`、别名规则与人工约定） | 借用检查器静态保证独占／共享可变性，无通用可组合内存 effect 行 | 无内建借用或 effect 行系统 |
| 可恢复错误与代数效应 | 原生错误限定 `!E T` 与代数效应限定 `#Eff T` 统一在结果类型上 | 返回码、异常或 `std::expected` | `Result<T, E>` 与 `?` 算子 | 原生错误联合类型 `!T` 与 `try`／`catch` |
| 类型命题与程序验证边界 | 显式区分 PTC（类型命题）与程序验证层，禁止求解器混用 | 模板约束（C++ concepts）与运行时断言分离 | Trait bound 与运行时值检查分离 | `comptime` 条件与运行时断言分离 |

关于验证分层与错误类型的更详细对照，见[契约与验证](../resource-management/contracts-and-verification.md#与-rust--zig--c--c-的关键差异)和[错误类型](../type/qualified-types/error-type.md)。

## 运行时实现设计引导

运行时执行模型按以下五个有序阶段落实现有契约与效果语义：

1. **调用准备与前提兑现**：按调用准备顺序逐项取得显式实参与缺省输入；在每一个可能触发危险动作（如除法、越界索引、解引用）之前兑现相应前提。
2. **消除已证检查，保留必要判定**：将在静态分析（`safe` 或 `verified`）中已经证明必然成立的检查消除；对超出静态自动证明范围但具备合法判定器的条件（如受检 `assumes` 或动态边界检查），保留轻量高效的运行时判断。
3. **分叉成功边与失败边**：在检查的成功分支上向后续基本块发布新确立的事实；在失败分支上转入实际失败路径，并严格清理截至该检查点已经取得责任的局部与临时资源。
4. **执行主体并按出口路径演化状态**：执行函数体，分别沿正常返回、错误传播（`!`）、效应挂起与恢复（`#`）以及提前退出路径应用各自的状态与资源变换。
5. **交付结果并收敛局部责任**：将结果值及其环境／资源依赖交付给调用点，仅清理仍然留在本函数作用域内的剩余责任，杜绝泄漏或双重清理。

关于运行时开销与优化边界的两条核心准则：

- **零额外契约对象开销**：语言规格从不要求在每次函数调用时分配或构造一个“运行时契约对象”；实际落到目标代码中的运行时检查数量，完全取决于静态已证事实与动态验证配置。
- **基于内容版本的读取优化约束**：后端在对内存读取做公共子表达式消除（CSE）或缓存复用时，必须严格遵守内存内容版本规则——**同一个指针地址绝不证明两次读取得到相同的结果**；凡是跨越了可能写入该地址的赋值、未知函数调用或效应挂起，旧版本读取事实必须失效。

下表汇总运行时代码生成在契约检查消除与内存版本优化上的精确边界：

| 场景 | 静态证据状态 | 运行时代码生成动作 | 优化器允许／禁止的变换 |
|---|---|---|---|
| 入口 `requires` 或数组边界已由前序分支／`assumes`／`ensures` 证明 | 静态完全成立 | 消除冗余运行时分支与检查指令 | 允许将已证事实向下游基本块传播 |
| 超出自动证明能力但存在合法判定器的 `assumes expr;` | 需运行时确认 | 在依赖动作前发出实际检查；成功边发布事实，失败边触发清理退出 | 禁止把检查挪到危险动作之后，禁止在失败边跳过清理 |
| 同一指针连续两次读取，中间无任何可能写入或未知调用／效应 | 内容版本未变 | 可按目标内存模型安全复用有效读取 | 允许在同版本区间内合并冗余检查 |
| 同一指针两次读取之间存在未知调用、潜在别名写入或效应挂起 `#` | 内容版本已递增 | 必须重新加载并验证新版本内容 | 严禁仅凭指针地址相等而跨调用／效应复用旧值 |

## 编译器实现引导

### 签名登记、调用检查流水线与多领域边界

在函数签名检查阶段，编译器必须将 `where` 子句中的**类型要求（PTC）**与**程序要求（Program Verification）**分别登记到各自的符号表与约束槽中。对于具名返回值（`-> result: T`），为其建立专用的结果绑定，并将函数体内**所有正常结果出口**统一映射到该绑定；**严禁**将 `result` 登记为函数入口时就已经初始化的普通局部变量：

```flurry
-- 拒绝：具名返回结果 result 仅绑定正常返回出口供 ensures 引用，
-- 不是函数入口处已初始化的局部变量，不能在主体中直接读取。
fn invalid_read_result(x: u32) -> result: u32
where ensures result >= x
{
    result + x
}
```

为每个调用点生成调用检查时，依次执行以下五步流水线：

1. **建立对象对应**：将形参、闭包捕获环境以及调用者处的实际对象／存储位置建立精确映射。
2. **检查当前状态下的入口要求**：验证被调函数的 `requires` 契约，且必须计入调用准备期间实参求值与默认值计算对可见对象造成的状态变化。
3. **组合行为摘要并使受影响旧事实失效**：将 callee 的 `outcomes`／行为摘要合并到当前上下文，并依据存储可达性使所有可能被 callee 修改的旧事实失效。
4. **按实际出口引入新状态**：针对正常返回、错误传播、效应处理或提前退出等不同出口，分别引入对应的 `ensures` 结果关系、剩余错误／效应行以及更新后的资源责任状态。
5. **保留跨定义证明依赖**：记录对 `verified fn` 等跨定义证明目标的依赖关系；在链接与程序交付门禁处，严禁允许任何依赖失败证明的程序被交付。

#### 核心分析边界与验收清单

- **`outcomes` 覆盖隐式操作**：`outcomes` 检查不仅覆盖源码显式书写的表达式，还必须完整纳入编译器插入的**隐式类型适配**以及退出作用域／覆盖赋值触发的 **`Drop` 清理调用**。
- **PTC 与程序验证严格隔离**：PTC 求解器仅接收类型命题；程序验证层接收内存状态、运行时数值与路径事实。
- **`safe` 算术推导片段与预算**：`safe` 模式的自动算术推导严格遵守**总次数不超过三次的多元多项式片段**及固定资源预算；一旦超出片段能力或计算预算，编译器必须如实报告缺少的关系（提示补充简化推导或受检 `assumes`），**绝不允许伪造证明**。

例如，二次与三次以内的有界算术关系可落入 `safe` 自动推导片段，而更高次或非线性超越关系则必须通过中间引理或受检 `assumes` 补足：

```flurry
fn bounded_cube(x: u32) -> result: u32
where requires x <= 10u32,
      ensures result <= 1000u32
{
    x * x * x
}

fn high_degree_guarded(x: u32, bound: u32) -> u32
where requires x <= 10u32
{
    let fourth = x * x * x * x;
    -- 超出三次多项式自动推导片段时，编译器如实报告缺失关系；
    -- 在依赖动作前使用受检 assumes 建立合法判定即可继续。
    assumes fourth <= bound;
    fourth
}
```

编译器验收测试套件必须独立覆盖以下五类核心防线：

| 验收防线 | 必须捕获的错误形态 |
|---|---|
| 后置条件反例 | 入口 `requires` 成立，但某条正常返回路径违背 `ensures` |
| 隐式清理漏报 | 显式 `outcomes` 上界遗漏了隐式 `Drop` 清理内部执行的内存写入 |
| 错误路径污染 | 错误传播路径或早退路径错误复用了正常出口才成立的 `ensures` 事实 |
| 跨调用版本陈旧 | 函数调用修改了指针目标后，调用方仍继续沿用调用前缓存的旧版本读取事实 |
| `verified` 交付门禁 | 被调 `verified fn` 自身实现证明失败，但调用方程序仍被错误链接并交付 |

下表展示编译器在单个调用点执行五步检查流水线时，内部抽象状态（路径事实、内存版本、资源责任、剩余行）的演进过程：

| 流水线步骤 | 路径事实集合变化 | 内存版本与别名状态 | 资源与责任状态 | 错误／效应行状态 |
|---|---|---|---|---|
| 1. 建立对象对应 | 保持调用前事实 | 绑定实参指针与调用者存储区域 | 记录待交付实参与捕获环境 | 读取外层允许行 |
| 2. 检查入口 `requires` | 叠加实参求值产生的事实并校验 `requires` | 纳入实参求值期间发生的版本递增 | 若准备失败，触发增量回滚清理 | 若实参传播错误，转错误出口 |
| 3. 组合 `outcomes` 并失效 | 保留不可达私有栈槽事实，丢弃受影响事实 | 对 `outcomes` 写集可达区域递增版本 | 按值非 `Copy` 实参责任移交 callee | 校验 callee 行是否属于外层允许行 |
| 4. 按实际出口引入新状态 | 正常出口引入 `ensures`；错误／早退出口不引入 | 正常出口记录 `ensures` 确立的新内存事实 | 接收返回值责任，清理调用点临时量 | 合并剩余未处理错误／效应行 |
| 5. 记录跨定义证明依赖 | 无变化 | 无变化 | 无变化 | 登记 `verified` 目标到链接前验证表 |

### 具体 trait 实现的行为证据提取

当某个 trait 方法调用的目标实现已经在当前上下文中**具体确定**时，编译器可以从选中的具体实现主体提取比 trait 接口声明更强的行为证据。例如，下面的 `Flip` 接口并未要求所有实现都满足 `pure`，但针对 `bool` 的具体实现及其默认方法调用链 `twice -> flip -> flip` 可以被证明既值稳定又有限完成，因此能够合法供应 runtime 默认值：

```flurry
trait Flip {
    fn flip(self) -> Self;
    fn twice(self) -> Self { self.flip().flip() }
}
impl Flip for bool {
    fn flip(self) -> Self { not self }
}
fn choose(value: bool, .same: bool = value.as(Flip).twice()) -> bool {
    same
}
fn run() -> bool { choose(true) }
```

该证据提取路径遵守三条硬性约束：

1. 直接复用常规调用的 trait 实现选择与类型实参替换机制，并且**依然检查** trait 接口声明的全部调用前置条件；
2. 绝不能将某个具体类型（如 `bool`）的实现证据推广给尚未确定具体实现的泛型调用；
3. 即使 trait 接口声明了 `pure`，也不能仅凭 `pure` 推定其内部循环或递归必然终止。

### `pure fn` 中的 `Copy` 协议与仿射值清理（`Drop`）

#### 1. 表示复制（`Copy`）的资源协议约束

`pure fn` 中的值复制同样受资源协议严格约束。当驱动显式绑定了 `Copy`／`Drop` 语言项协议后，编译器可以直接复用资源验证器提供的表示证据：

```flurry
trait Copy {}
trait Drop { fn drop(*self); }
struct Flag { value: bool }
impl Copy for Flag {}

pure fn duplicate(value: Flag) -> Tuple<Flag, Flag> {
    (value, value)
}
```

表示复制检查包含四条关键边界：

- **递归结构校验**：仅有外层 `impl Copy` 远远不够；结构体的所有嵌套字段以及枚举的所有变体载荷都必须满足复制条件；
- **禁止复制自定义或未确定析构责任**：`Copy` 绝不允许复制携带自定义 `Drop` 或析构行为尚未确定的类型；
- **协议身份由驱动绑定**：该规则依赖编译器驱动绑定的正式语言项协议，用户代码中恰好定义了名为 `Copy` 或 `Drop` 的普通同名 trait 不会自动启用这些语义；
- **清理纯度不解除 `Copy` 限制，也不混淆 `Clone`**：即便某个用户自定义 `Drop` 通过实现体证明了清理本身是纯的，也绝不会解除 `Copy` 对自定义析构责任的禁令，更不会把用户级的 `Clone` 方法等同于按位表示复制。

#### 2. 仿射值的平凡清理（无自定义 `Drop`）

“离开作用域时清理值”不等同于“复制值”。在绑定 `Drop` 协议后，如果资源验证器能够确定一个聚合值及其全部嵌套字段、枚举分支**均不存在自定义析构函数**，那么退出作用域仅仅结束这些存储槽位的构造责任，不执行任何用户代码，因此完全可以用于 `pure fn`，同时该类型继续保持仿射（非 `Copy`）属性：

```flurry
struct Owned { value: bool }
struct Pair { first: Owned, second: Owned }

pure fn first(value: Pair) -> bool {
    value.first.value
}
```

上例中 `Owned` 与 `Pair` 都没有实现 `Copy`，但 `first` 依然满足 `pure fn`。编译器依据已绑定的 `Drop` 协议确认 `value.second` 及外壳的剩余清理不触发自定义析构代码。特别注意：**部分移动（partial move）之后的外壳也必须参与检查**——绝不能因为聚合内部的某些载荷已经被移出，就忽略外壳类型自身可能绑定的自定义 `Drop`。

#### 3. 含自定义 `Drop` 实现的纯度检查

当剩余责任确实会触发自定义 `Drop` 时，编译器不会仅凭函数签名上有没有写 `pure` 修饰符做简单放行或拒绝，而是沿已选定的析构实现及其完整调用链展开行为分析：

```flurry
struct Ticket {}
impl Drop for Ticket {
    fn drop(*self) { finish() }
}
fn finish() {
    var complete = false;
    complete = true;
}
pure fn retire(value: Ticket) {}
```

在此例中，`Ticket` 的 `drop` 调用了 `finish()`，而 `finish()` 只修改其函数帧内的私有局部变量 `complete`，因此整条清理链可以证明满足 P4。同时存在以下边界：

- 泛型析构函数必须按照当前具体选中的类型实参实例化后再展开分析；
- 聚合类型的嵌套字段与枚举变体清理必须逐一满足同等纯度要求；
- P4 依然**不保证终止**；
- 析构函数内部的内存访问权限、调用前置条件以及运行时环境取得，仍由资源验证层独立核验；
- **当前分析边界**：当前行为分析尚不能把通过析构接收者 `*self` 读写字段识别为纯私有资源操作，因此这类直接解引用 `*self` 读写字段的自定义 `Drop` 仍可能被保守拒绝。

下面的拒绝例展示了自定义析构包含外部写入或部分移动外壳触发副作用 `Drop` 时的拦截边界：

```flurry
struct Guard { flag: bool }
impl Drop for Guard {
    fn drop(*self) {
        -- 触发外部可观察输出，违反 P4。
        println("dropping guard");
    }
}

-- 拒绝：即使 Guard.flag 已被读取，退出作用域时仍须执行 Guard 的自定义 Drop。
pure fn invalid_retire_side_effect(g: Guard) -> bool {
    g.flag
}
```

### 高阶回调的代码身份传播与匿名闭包

#### 1. 具名函数身份的跨层转发

高阶函数的行为证明不必局限于“回调参数声明为 `pure fn`”的僵硬模式——编译器可以依据实际传入的**具体代码身份**为本次高阶调用建立证明。例如，下面的 `apply` 接收普通函数值 `fn(bool) -> bool`，接口本身并不承诺对任意回调都纯；但由于调用点实际传入了已知的 `invert`，本次调用仍可证明满足 P4：

```flurry
fn invert(value: bool) -> bool { not value }
fn apply(callback: fn(bool) -> bool, value: bool) -> bool {
    callback(value)
}
pure fn run() -> bool {
    let action = invert;
    apply(action, false)
}
```

这一代码身份分析体系的通用能力与边界如下：

- **统一前提与缓存区分**：具名函数身份可经由局部别名和多层函数参数转发，行为检查与资源检查共享同一组代码前提；证明缓存必须区分实际传入的具体回调，**绝不能**仅仅依据高阶函数的参数类型签名复用证明结果；
- **向默认值延伸**：如果高阶调用及其供应链还能进一步证明有限完成，则这种基于已知回调的高阶调用同样可以合法用于 runtime 默认值；
- **未知来源与重赋值合并**：未知来源的回调依然必须通过显式行为契约约束；当局部回调变量被重新赋值时，必须合并所有可能的代码来源候选，不能继续沿用唯一的旧身份；
- **循环候选闭包**：循环中的代码赋值按入口值、循环内所有赋值来源及局部别名计算有预算的候选闭包，未知来源始终保持 `Unknown`；
- **支持的闭包与工厂载体**：无捕获匿名闭包保留完整代码身份及参数前提；按值捕获内建可复制值及其结构聚合且只读使用的环境可参与 P4 证明；仿射资源捕获也可在传递、消费与清理证据齐全时使用；拥有的按值环境可在资源验证通过后更新自身标量槽位与字段；函数返回的代码身份则可依据后文所述的工厂摘要恢复。

#### 2. 无捕获匿名闭包

```flurry
fn apply(callback: fn(bool) -> bool, value: bool) -> bool {
    callback(value)
}
pure fn run() -> bool {
    let action = |value: bool| not value;
    apply(action, false)
}
fn choose(.value: bool = apply(|value| not value, false)) -> bool {
    value
}
```

匿名闭包遵守四项检查原则：

1. 匿名函数体是在**实际被调用时**展开行为检查的——仅仅构造出一个函数值或闭包，并不等于执行了它的主体；
2. 匿名回调自身也可以接收已经确定身份的代码参数；
3. 匿名闭包主体内部创建的临时资源，其清理仍须完整经过资源分析，绝不能借闭包边界隐藏带副作用的 `Drop`；
4. 用在 runtime 默认值中的闭包调用必须额外提供有限完成证据，`pure` 的 P4 承诺仍不提供终止性。

#### 3. 按值只读捕获快照闭包

```flurry
fn twice(callback: %{flag: bool} fn() -> bool) -> bool {
    callback() and callback()
}
pure fn snapshot() -> bool {
    var flag = true;
    let action = || flag;
    flag = false;
    twice(action) and not flag
}
```

上述示例刻画了值捕获环境的四项核心契约：

- **快照隔离**：`action` 在构造时按值保存了 `flag`（`true`）的快照，之后外层执行 `flag = false;` 绝不会改变 `action` 捕获环境中的值；
- **可重复调用与资源入口验证**：只读的值捕获环境可被安全重复调用（如 `twice` 中的两次调用），但环境本身的传递与清理仍需资源证据，因此当前实现须通过已绑定 `Copy`／`Drop` 协议的检查入口完成验证；
- **指针捕获仅得表示**：捕获一个指针值只代表取得了该指针的位表示，**不能据此授权**在 P4 纯函数中任意读取目标外部存储的状态；
- **拥有环境的私有可变边界与默认值缺口**：按值构造或按值交付的拥有型环境，可以更新自身的标量捕获槽位及其标量字段，但这份私有性**绝不延伸**到被捕获指针所指向的外部存储；环境的交付、别名和清理仍由资源验证器负责。带捕获环境的闭包用于 runtime 默认值供应时，仍需后续的有限完成与资源证明衔接。

```flurry
-- 拒绝：捕获指针 p 只取得其位表示，不能据此授权在 pure fn 中经闭包读取或改写外部存储。
pure fn invalid_pointer_capture_read(p: *bool) -> bool {
    let reader = || p.*;
    reader()
}
```

### 代码工厂摘要与分支／`match` 候选合并

#### 1. 工厂函数摘要与分离检查

返回函数值或闭包的“代码工厂”必须把**工厂自身的执行行为**与**所返回代码的调用行为**分开验证：

```flurry
fn factory() -> fn(bool) -> bool {
    |value| not value
}
pure fn run() -> bool {
    let action = factory();
    action(false) and factory()(false)
}
fn choose(.value: bool = factory()(false)) -> bool { value }
```

代码工厂摘要（callable summary）的工作机制如下：

1. 当工厂的 callable 摘要能够确定其所有可能返回的代码候选集合时，纯度分析器恢复每个候选的定义与类型实参，并继续验证后续调用；
2. 合法的返回候选包括：具名函数、无捕获闭包、已支持的只读值捕获闭包，以及从工厂自身代码参数原样转发的函数值；
3. **工厂本身必须先通过行为检查**；如果工厂调用出现在 runtime 默认值中，则**工厂本身**与**返回代码**两者都必须证明有限完成；
4. 摘要中的 `Unknown` 或“无正常返回路径”绝不能被当作已知安全代码放行；
5. 当返回的是多候选集合时，必须保留集合中的全部候选并**逐一完成证明**，绝不能只挑选其中一个满足条件的代码身份代替整个集合。

#### 2. 条件分支与 `match` 的候选集合合并

由 `if` 分支或 `match` 表达式汇流得到的代码值同样以完整候选集合交给高阶调用：

```flurry
fn keep(value: bool) -> bool { value }
fn invert(value: bool) -> bool { not value }
fn apply(callback: fn(bool) -> bool, value: bool) -> bool { callback(value) }

pure fn select(flag: bool) -> bool {
    let action = if flag { keep } else { invert };
    apply(action, flag)
}
```

由于 `keep` 与 `invert` 两个候选均满足 P4，整个 `apply(action, flag)` 通过证明；若将其用于 runtime 默认值，则必须分别证明 `keep` 与 `invert` 均能有限完成。具名函数、无捕获闭包以及已支持的只读值捕获闭包可以自由组合成同一候选集合；资源分析器同步保留每个候选各自的环境证据并检查各自的环境清理。一旦任意可达分支产生 `Unknown`，整个集合即失去完整代码证据——即便所有分支拥有完全相同的函数签名，签名相等也绝不能替代缺失的实现身份。

```flurry
-- 拒绝：else 分支引入未知回调 unknown_cb，即使另一分支是已知的 keep 且两者签名相同，
-- 合并后的候选集合包含 Unknown，无法通过 P4 证明。
pure fn invalid_mixed_branch(flag: bool, unknown_cb: fn(bool) -> bool) -> bool {
    let action = if flag { keep } else { unknown_cb };
    apply(action, flag)
}
```

### 循环中的回调不变性、存储可达性失效与循环重绑定

#### 1. 循环不变回调

循环体可以反复调用在整个循环期间保持不变的代码身份，但必须牢记 P4 纯度承诺仍不保证循环必然终止：

```flurry
fn repeat(callback: fn(bool) -> bool, value: bool, count: u8) -> bool {
    var remaining = count;
    var result = value;
    while remaining > 0 {
        result = callback(result);
        remaining = remaining - 1;
    }
    result
}
pure fn run() -> bool { repeat(|value| not value, true, 2) }
```

循环不变性检查覆盖嵌套循环、内部条件分支以及调用参数准备阶段可能发生的赋值；绝不能因为某个回调变量在第一轮迭代开始时还未被修改，就把它的初始身份草率套用到所有后续迭代。循环不变证据同样支持具名函数与匿名闭包的候选集合，但**不提供** runtime 默认值供应所需的有限完成证明。

#### 2. 基于存储可达性的调用后事实失效

调用一个函数（哪怕是行为未知的回调）之后，程序验证器对既有程序事实采取**按存储可达性精准失效**的策略，而不是粗暴地清空全部已知事实：

| 局部存储类别 | 跨越未知函数／回调调用后的事实状态 | 工程后果 |
|---|---|---|
| 从未暴露过地址的按值标量局部变量（如上例 `remaining`） | **保持有效**（未知回调在语义上不可达该私有栈槽） | 上例中 `remaining > 0` 跨越 `callback(result)` 仍成立，可直接证明 `remaining - 1` 无下溢，且不要求 `callback` 声明为 `pure` |
| 已经取过地址（`.ref`）并暴露给外部的局部变量 | **立即失效** | 防止忽略别名写入，保留必需检查 |
| 指针绑定指向的目标存储与外部内存观测 | **立即失效** | 绝不借错误的跨调用缓存消除本应保留的运行时检查 |

#### 3. 循环内重绑定回调与候选不动点

当循环体在迭代过程中重新给回调变量赋值时，P4 依然可以通过候选集合不动点求解完成证明：

```flurry
pure fn alternate() -> bool {
    var action = |value: bool| value;
    var remaining: u8 = 2;
    var value = false;
    while remaining > 0 {
        value = action(value);
        action = |value: bool| not value;
        remaining = remaining - 1;
    }
    value
}
```

循环重绑定分析按以下四个步骤执行：

1. 在检查第一轮循环体之前，先将循环入口的初始代码身份与循环体内所有可能的赋值来源合并；
2. 沿所有局部别名传播，迭代计算直至达到不动点；
3. 对不动点候选集合中的**每一个候选**逐一执行行为验证——覆盖循环内所有调用位置以及提前退出路径，绝不只记录语法顺序上“最后一次赋值”；
4. 当前支持的赋值来源包括：直接代码字面量／函数名、局部别名、条件／`match` 表达式、块结果，以及返回摘要完整的具名工厂调用（工厂本身也可以来自已知函数参数或候选集合）。凡无法确定的来源一律保持 `Unknown`。

需要明确：该静态不动点分析**不会**象征性地展开或执行循环，也**不提供**终止性证明。

#### 4. 循环更新中的代码工厂调用

```flurry
fn next(previous: fn(bool) -> bool, keep: bool) -> fn(bool) -> bool {
    if keep { previous } else { |value| not value }
}
pure fn rotate() -> bool {
    var action = |value: bool| value;
    var remaining: u8 = 2;
    var value = false;
    while remaining > 0 {
        value = action(value);
        action = next(action, false);
        remaining = remaining - 1;
    }
    value
}
```

在候选闭包求解阶段，分析器仅提取工厂 `next` 可能返回的代码候选集合（此处为“原样转发的 `previous`”与 `|value| not value`）；随后仍完整验证工厂主体 `next`、调用实参求值以及每个返回代码候选的行为。分析器既不会提前求值工厂函数，也不会把未知代码参数臆测为某个已知实现；如果遇到尚未建立前提的递归代码定义，则保守地阻止证明通过。

### 拥有型资源捕获、私有环境可变状态与仿射字段替换

#### 1. 拥有型（非 `Copy`）资源的闭包捕获

闭包捕获的资源不需要实现 `Copy`。下面的示例将仿射资源 `Token` 捕获进闭包环境，并在一次调用中将其所有权完整转交给返回值：

```flurry
struct Token { flag: bool }
fn make(token: Token) -> %{token: Token} fn() -> Token { || token }
fn invoke(action: %{token: Token} fn() -> Token) -> Token { action() }

pure fn run() -> bool {
    let action = make(Token { flag: true });
    invoke(action).flag
}
```

此模式在已绑定资源协议下协同工作：

- 纯度检查器直接复用资源验证器对**环境交付**、**捕获消费**以及**剩余清理**的完整证据；
- 不会因为捕获类型 `Token` 不是 `Copy` 就拒绝 P4 证明；
- 反过来，也绝不会因为闭包通过了 P4 检查，就允许第二次调用并重复消费已被移出的同一资源；
- 当仅部分移走聚合捕获中的某些字段时，剩余字段与聚合外壳的清理仍必须通过验证；任何带副作用的析构函数都不能借闭包环境封装绕过纯度审查。

```flurry
-- 拒绝：虽然 action 满足 P4，但捕获的 Token 是仿射资源；
-- 第一次调用 action() 已将其消费移出，不能第二次调用同一闭包。
pure fn invalid_double_consume() -> bool {
    let action = make(Token { flag: true });
    let first = action();
    let second = action();
    first.flag and second.flag
}
```

#### 2. 拥有型捕获槽位的私有可变更新

```flurry
fn twice(callback: %{flag: bool} fn() -> bool) -> bool {
    let first = callback();
    let second = callback();
    first and not second
}
pure fn toggle() -> bool {
    var flag = false;
    let action = || do { flag = not flag; flag };
    twice(action) and not flag
}
```

在资源协议检查通过的前提下：

- `action` 内部执行的 `flag = not flag` 修改的是**闭包自己拥有的私有捕获槽位**，外层栈帧中的 `flag` 依然保持 `false`；
- `twice` 按值取得 `action` 的闭包环境，其内部两次调用连续操作该环境的更新后状态（第一次返回 `true`，第二次返回 `false`，因而 `first and not second` 为 `true`）；
- 每次分别构造出的闭包环境各自拥有彼此隔离的私有槽位；
- 拥有型结构体捕获中的**标量字段**同样允许按此规则私有更新；
- 至于替换一般仿射字段、通过借用环境修改状态，以及经由捕获指针写入外部目标存储，则仍分别需要独立的资源与内存契约证据，不能仅凭捕获槽位自身私有就跳过检查。

#### 3. 拥有型仿射字段的覆盖替换与赋值清理顺序

拥有型结构体的仿射字段同样可以在 `pure fn` 中被覆盖替换，前提是**旧值的退休清理**与**新值的合法交付**都通过资源与行为检查：

```flurry
struct Token { flag: bool }
impl Drop for Token { fn drop(*self) {} }
struct State { item: Token }

pure fn update(state: State) -> bool {
    state.item = Token { flag: true };
    state.item.flag
}
```

在已绑定的资源协议下，空析构 `impl Drop for Token` 的行为可以证明满足 P4；若将该析构体改为包含外部内存写入或 I/O，则 `update` 立即失去 P4 资格。覆盖赋值的资源与控制流顺序严格遵守五条边界：

1. **先求右侧，再退休旧值**：赋值必须先完整求值右侧表达式并取得新值临时责任，然后再对目标槽位中尚存的旧值执行退休清理（`Drop`）；
2. **右侧提前返回不触发替换清理**：如果右侧表达式求值期间发生提前返回或错误传播，则根本不发生覆盖替换清理，目标槽位原有的旧值责任继续留给退出路径统一清理；
3. **自赋值不重复析构**：对于 `value = value` 这类自赋值，先将值移出再重新安装回原位，绝不能在中间额外对已被转移的同一值执行析构；
4. **丢弃语句同样审计清理**：显式丢弃拥有型值的语句（如分号丢弃表达式或 `_ = expr;`）同样触发对其 `Drop` 行为的纯度与资源检查；
5. **`never` 语句不凭空要求 `Copy`**：发散的 `never` 类型语句不会产生正常落穿值，因此不需要也不应被分析器凭空要求具备 `Copy` 能力。

下表对照覆盖赋值 `state.item = rhs` 在四种执行情形下的精确清理顺序：

| 赋值情形 | 右侧求值结果 | 旧值 `state.item` 清理时机 | 新值安装与最终归属 |
|---|---|---|---|
| 常规覆盖赋值 | 正常交付新 `Token` | 右侧完成后、新值安装前退休旧值 | 新 `Token` 写入 `state.item`，离开作用域时清理 |
| 右侧提前退出（`return` / `!`） | 未交付新值 | **不发生替换清理**；旧值留在 `state` 中随退出路径清理 | 不执行写入，无新值需清理 |
| 自赋值（`x = x`） | 先移出原值 | **不执行额外析构** | 将移出的原值重新装回 `x` |
| 丢弃语句（`_ = expr;`） | 正常交付拥有型值 | 立即按已绑定 `Drop` 协议审计并清理 | 无目标槽位保留 |

下面的示例展示右侧表达式通过错误行提前退出时，旧字段不发生“替换清理”，而是由退出路径统一按原责任清理：

```flurry
enum BuildErr {
    Rejected,
}

fn try_token(ok: bool) -> !BuildErr Token {
    if ok {
        Token { flag: true }
    } else {
        error BuildErr.Rejected
    }
}

fn replace_or_abort(state: State, ok: bool) -> !BuildErr bool {
    -- 当 ok == false 时，try_token(ok)! 提前沿错误行退出：
    -- 此处不触发覆盖赋值的替换清理，state.item 原有的 Token 责任在退出作用域时仅清理一次。
    state.item = try_token(ok)!;
    state.item.flag
}

pure fn self_reinstall(state: State) -> bool {
    -- 自赋值先移出原值再装回原槽位，不对其执行额外 Drop。
    state.item = state.item;
    state.item.flag
}
```

### `BitVec` 动态索引、切片与私有写回

位向量视图（`'bitvec`）的动态索引、位切片读取以及私有存储上的原地位写回，同样完整纳入纯度与契约分析体系：

```flurry
typealias Word = u16;
typealias Byte = u8;

pure fn insert_nibble(word: Word, offset: Byte) -> Word
    where requires offset <= 12
{
    word'bitvec[offset..(offset + 4)] = 0b1010;
    word
}

fn take(.word: Word = insert_nibble(0x1234, 4)) -> Word { word }
```

`BitVec` 行为与求值语义遵循以下精确规则：

1. **私有写回适用范围**：上例修改的是按值传入的私有参数存储 `word`；拥有型结构体字段以及闭包拥有的私有捕获槽位同样适用该规则，但它们的交付与清理仍须完整通过资源检查。
2. **全层独立行为审计**：每一层动态索引或切片的端点表达式、赋值右侧表达式以及其中调用的任何辅助函数，都必须独立满足所在上下文的行为要求（P4 或 P3），绝不能借位视图语法隐藏外部状态访问或副作用。
3. **位宽、边界与前提独立验证**：程序验证器依然严格核查位宽匹配（例如 `0b1010` 对应 4 位切片）、动态区间边界（`offset + 4 <= 16`，由 `requires offset <= 12` 保证）以及所有调用前置条件；标注 `pure` 绝不自动提供这些算术与边界事实。
4. **读取与写回的严格求值次序**：
   - **读取**：先取得被视图对象的值快照，再按源码顺序依次求值各动态端点；
   - **写回**：先固定目标存储位置，再按顺序求值动态端点与右侧值，最后仅更新目标存储对应的位区间，同时保留右侧求值过程中对同一存储其余位的合法修改；若端点或右侧表达式发生提前返回或错误传播，则**不执行写回**。

下表对照 `'bitvec` 动态切片读取与写回在求值顺序、提前退出及局部并存修改上的语义差异：

| 操作形态 | 步骤 1 | 步骤 2 | 步骤 3 | 提前返回／错误传播后果 |
|---|---|---|---|---|
| 位切片读取 `val'bitvec[lo..hi]` | 取得 `val` 的当前值快照 | 按源码顺序求值 `lo`、再求值 `hi` 并校验位宽与边界 | 从步骤 1 的值快照提取 `[lo..hi]` 位区间 | 中止表达式，不产生位切片值 |
| 位切片写回 `place'bitvec[lo..hi] = rhs` | 固定目标存储位置 `place` | 按源码顺序求值 `lo`、`hi` 与右侧 `rhs`（校验边界与位宽） | 仅将 `rhs` 写入 `place` 的 `[lo..hi]` 位，保留 `rhs` 对其余位的合法修改 | **不执行位区间写回**，按退出路径清理已求得临时值 |

5. **默认值有限性与指针位视图边界**：有限完成的纯位运算（如上例 `insert_nibble`）可以直接供应 runtime 默认参数；但包含未证有限循环的 P4 函数仍不自动获得默认参数所需的有限完成证明。此外，通过指针访问外部目标存储的位视图（`ptr.*'bitvec[...]`）**不能**仅凭指针槽位本身私有就取得 P4 证据，仍受常规外部内存读取／写入契约约束。

```flurry
-- 拒绝：虽然 pointer 自身是按值传入的私有指针槽位，但 pointer.*'bitvec[...] 写入的是外部目标存储，
-- 不能借指针槽位私有取得 P4 纯度证据。
pure fn invalid_pointer_bitvec_write(pointer: *Word, offset: Byte)
    where requires offset <= 12
{
    pointer.*'bitvec[offset..(offset + 4)] = 0b1010;
}
```

下表汇总编译器行为分析在各高阶与资源特性上的当前能力与明确边界：

| 特性场景 | P4（`pure fn`）支持边界 | P3 runtime 默认值附加要求 | 明确拒绝／尚未接通边界 |
|---|---|---|---|
| 具体 trait 实现体证据 | 复用实现选择与替换，不推广到未解析泛型 | 实现调用链须额外证明有限完成 | 接口 `pure` 不推导循环／递归终止 |
| 仿射值无自定义 `Drop` 清理 | 已绑定 `Drop` 协议下通过（含部分移动外壳检查） | 须与默认计算有限性兼容 | 未绑定协议时不可凭同名 trait 放行 |
| 自定义 `Drop` 清理 | 析构体及调用链仅改私有局部值时可证 P4 | 须额外满足有限完成 | 通过 `*self` 读写字段的析构当前保守拒绝 |
| 具名回调 / 无捕获闭包 / 工厂摘要 | 追踪候选集合与字段路径，全部候选逐一证明 | 工厂与所有返回候选均须有限完成 | 任一 `Unknown` 分支即失去完整证据 |
| 只读值捕获 / 拥有型捕获 / 私有可变捕获 | 在已绑定资源协议下验证交付、消费与清理 | 带环境默认值仍需后续有限与资源证明衔接 | 指针捕获不授权读取目标；借用环境与指针写入需独立内存证据 |
| `BitVec` 动态索引与私有写回 | 私有按值存储／拥有字段／拥有捕获槽位可证 P4 | 仅限有限位运算，不含未证有限循环 | 经指针访问外部目标的位视图不能凭私有指针槽位取得 P4 |
