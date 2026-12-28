# 参数化、Any 与上下文检查

**语言：** [English](../../../../docs/type/comptime-gradual-dependent-type.md) · 简体中文

## Intro

编写参数化函数或泛型抽象时，作者在定义端先声明操作所需的最小前提（类型参数、编译期配置、能力约束或精化条件），再由各个调用点提供具体类型与值。信息在从定义端流向实例化点的过程中逐步变得精确，但有一条底线始终不变：**任何一次操作都绝不能在缺少明确依据的情况下自行成立。**

为了在精确的静态类型描述与高度通用的编译期抽象之间取得平衡，Flurry 引入了两个渐进式（gradual）未知描述：

- **`Any`**：表示任意类型（描述一个尚未具体化的类型位置）；
- **`any`**：表示任意编译期值（描述一个尚未具体化的 comptime 值位置）。

`Any` 与 `any` 是纯粹参与编译期计算与静态类型检查的描述工具；将一个参数或表达式描述放宽到 `Any`，**绝不会**在运行时自动创建动态分派虚表或堆装箱（boxing）对象。这种渐进式依赖类型（gradual dependent typing）设计允许程序在保持完整静态检查可靠性的前提下，自然地表达跨阶段依赖签名、延迟计算的参数域以及高阶通用转发。

## 语法

与参数化声明、`where` 子句约束和范式头应用直接相关的局部产生式如下：

~~~text
fn_def -> fn id(parameter*) (-> expr)? clauses? { statement* }
clauses -> where clause*
type_decl_clause -> id
type_bound_decl_clause -> id : expr
trait_bound_decl_clause -> id :- expr
requires_clause -> requires expr
normal_form_head_application -> expr<argument*>
~~~

参数前缀（如 `comptime`、`quote`、`defer`）、函数修饰符与其他子句的完整语法见[函数与闭包](../functions/index.md)、[纯性与范式](../comptime/purity-and-normal-form.md)及[全局语法](../../../../docs/grammar/syntax)。

## 正式定义

### 信息边界、相容性与调用点单态化

在参数化与渐进检查体系中，必须严格守住以下四条基础边界：

1. **相容不等于相等，且不具备传递合并能力**：`Any` 描述任意类型，`any` 描述任意 comptime 值。相容关系（compatibility）允许检查器在需要未知描述的位置接纳具体类型或值，但**绝不**把与 `Any` 分别相容的两个具体类型（例如 `u32` 与 `bool`）合并为同一个类型。
2. **裸类型参数不附带隐式额外事实**：仅知道 `T: Type`（或 `where T`），**绝不**自动授予 `T` 固定内存大小、任何 trait 能力（如 `Copy` / `Eq`）或任何字段/方法。后续操作所需要的每一条事实，都必须明确来源于声明签名、当前作用域的精化/约束要求、合法的结构观察或 PTC 证明。没有显式写出某条要求，并不禁止编译器从已有前提中推导出它；但只要没有推导出该依据，编译器就绝不能默认其为真。
3. **调用点单态化不放宽定义端检查**：包含 `Any`（或延迟域 `defer`）的 runtime 参数在调用点按具体实参进行实例化（单态化），取得具体输入之后继续完成剩余类型检查、布局计算与资源核验。然而，**调用点单态化绝不授权定义端在缺少依据时任意调用未知成员**（例如不能在定义端对无约束的 `T` 或 `Any` 直接写 `value.len()`）。
4. **`ordinary` 与 `loose` 的分层纪律**：普通 runtime 定义体默认遵循 `ordinary` normalization（定义端即要求全部操作依据成立），而 `comptime` 函数与块采用 `loose` normalization；两者的精确分界与交付底线见[normalization 与 instantiation](../comptime/normalization-and-instantiation.md)。

### 延迟域（`defer`）与后续 `comptime` 参数

当一个函数同时包含 `comptime` 参数与 `runtime` 参数，并且某些参数或返回值的类型需要通过调用 `comptime` 函数来计算（即延迟域 `defer expr`）时，Flurry 建立了一套严格保序、分阶段推进的参数域形成与推断机制。以下按十个渐进层次完整刻画其规范与边界。

#### 1. 交错排列的 `defer` runtime 域与后置 `comptime` 参数

一个 runtime 参数的类型计算在定义端尚未完成，**不会**吞掉它在参数列表中的原始位置，也**不要求**排在它后面的所有参数都退化为 runtime 参数。当前语言与实现完整支持在 `defer` runtime 域之后继续声明域已知的 `comptime` 参数，并用这些后置 `comptime` 参数形成后续输入与返回结果的类型：

```flurry
comptime fn Pick(flag: bool) -> Type {
    if flag { bool } else { u8 }
}

fn select(
    comptime first: bool,
    unused: defer Pick(first),
    comptime second: bool,
    value: defer Pick(second)
) -> defer Pick(second) {
    value
}

fn run() -> bool {
    let flag = select(false, 7, true, true);
    let byte = select(true, false, false, 9);
    flag and byte == 9
}
```

这一机制遵循三条严格不变量：

- **原始位置完整保留**：后置的 `comptime T: Type`、`comptime` 默认参数以及依赖这些输入的类型约束，在签名槽位表中严格保持其原始声明位置，不发生压缩移位。
- **未知 runtime 域不可被 comptime 读取**：类型计算只能捕获域已经确定的 `comptime` 输入；尚未形成的 runtime 参数域绝不是某种可传入计算的“占位类型”，其对应的 runtime 参数值也绝不能被编译期计算读取。
- **输入齐备后必须闭环验证约束**：调用端在所有必需输入到达后，必须完整证明全部类型约束，绝不能将尚未取得输入的约束直接视为已成立。

#### 2. `comptime` 参数自身使用 `defer` 域

不仅是 runtime 参数，`comptime` 参数自身的类型域也可以使用 `defer` 延迟计算。调用端严格按形参声明顺序先形成前序域，再按所得类型检查并求值该 `comptime` 实参——**绝不能**因为某个参数带有 `comptime` 前缀就跳过它的域类型检查：

```flurry
fn staged(comptime flag: bool,
          comptime value: defer Pick(flag)) -> defer Pick(flag) {
    value
}

fn flag_value() -> bool { staged(true, true) }
fn byte_value() -> u8 { staged(false, 9) }
```

这里沿用前文的 `Pick`。同样地，参数默认值也严格按照当前实例形成后的域进行检查，显式传入的实参覆盖默认值。在域计算完成后：

- 若所得域类型为 `Type`，则完成后的签名将该参数记为 **`Type` 输入**；
- 若所得域类型为其他合法类型（如 `bool` 或 `u8`），则记为 **`comptime` 值输入**；
- 在域尚未形成之前，编译器只能保留该参数的阶段标记与槽位位置，**既不能**提前假定它是 `Type`，**也不能**把它捕获进已经检查冻结的 comptime 代码中。

#### 3. 串联依赖与直接引用前置输入 `defer T`

下游参数与返回域可以直接通过 `defer T` 引用此前一个域同样延迟的 `comptime` 输入 `T`，形成多级依赖链：

```flurry
comptime fn Domain(flag: bool) -> Type {
    if flag { Type } else { bool }
}

fn deliver(comptime flag: bool,
           comptime T: defer Domain(flag),
           value: defer T) -> defer T {
    value
}

fn delivered() -> bool { deliver(true, bool, true) }
```

调用 `deliver` 的分步检查顺序如下：

1. 读取 `flag` 并求值 `Domain(flag)`，形成 `T` 的参数域；
2. 按所得域检查并求值 `T`；
3. 核验 `T` 的求值结果确实是一个 `Type` 值，随后用 `T` 形成 `value` 的域与函数返回域。

因此，`deliver(false, true, true)` 虽然为 `T` 提供了符合 `Domain(false) == bool` 的合法布尔值 `true`，但随后在形成 `defer T` 时必然因 `true` 不是 `Type` 而被静态拒绝。这种依赖链可以串联多个 `comptime` 输入并适用于默认值，但**严禁**引用 runtime 输入或排在后面的参数。

#### 4. 延迟注解中的 `comptime` 调用与源码挂起恢复

下游 `defer` 位置也可以包含对编译期函数的调用。例如，将上例中的两处 `defer T` 改为 `defer Identity(T)`，其中 `Identity` 定义为：

```flurry
pure comptime fn Identity(value: Type) -> Type { value }
```

此时定义端与调用端的职责划分如下：

| 阶段 | 执行动作与允许范围 | 禁止事项 |
|---|---|---|
| **定义端描述检查** | 按 `ordinary` 描述语义检查该类型表达式的良构性；当输入尚不完整时，保存**可恢复的源码位置与局部环境描述** | 绝不放行 `T.missing` 之类明显缺少依据的操作；绝不把含未知域的输入捕获到已冻结代码中 |
| **调用端恢复执行** | 在取得所有前置域与值之后，恢复挂起位置的 elaboration，并执行通过检查的类型计算 | 不得跳过完整实参、阶段与穷尽性复检 |

当前挂起恢复路径完整覆盖：**普通 `comptime` 调用、嵌套调用、`if` / `when` 分支、`match` 表达式以及带局部绑定的 `block`**；并且未知域参数不仅限于 `Type`，也可以是 `bool` 等普通 `comptime` 值。对于挂起的 `match` 表达式，其受检值与 pattern 仍必须在定义端具备合法匹配依据，带 `guard` 的匹配仍须满足穷尽性检查——挂起分支结果绝不取消这些基础语言要求。

#### 5. 待定结构注解（函数类型、指针、可选、命名类型）与前向形成

普通函数类型、指针类型、可选类型与已解析的命名类型都可以直接出现在待定 `defer` 注解中，例如在 `comptime U: defer Domain(flag)` 之后声明 `callback: defer fn(U) -> T`：

- **定义端逐项交付 `Type` 核验**：定义端分别检查函数类型的参数域与结果域表达式是否必须交付 `Type`，同时允许 `U` 的具体值保持待定。诸如 `fn(true) -> T`、`fn(U) -> true` 以及 `fn(U.missing) -> T` 都会在定义端直接拒绝，绝不会借待定路径蒙混过关。
- **指针、可选与命名类型嵌套**：指针与可选类型同样逐项要求内部表达式交付 `Type`，并可在待定函数域中任意嵌套（如 `fn(*U) -> T`、`fn(?U) -> T`、`fn(*?U) -> T`）。其中可选类型 `?U` 仍要求编译器驱动已绑定有效的 `Optional` 声明协议，未知描述绝不替代该协议。结构中还可引用已解析且不带待应用子句的命名类型（如 `fn(U, T) -> Result` 中的别名 `Result`）；恢复时由常规类型表达式检查器解析，且别名指向 normal form 时严格保留其头身份（`Identity<Byte>` 不因函数体返回 `Byte` 而等于 `Byte`）。
- **类型描述不等于可调用许可**：当前覆盖普通位置参数的函数类型构造；这提供的是构造结果的 `Type` 描述，**并不**允许定义体把域仍未知的 `callback` 直接当作已知可调用值调用。

具体调用中，调用端可以按如下顺序前向形成参数域，并从结构类型中提取泛型推断证据：

```flurry
comptime fn Domain(flag: bool) -> Type {
    if flag { Type } else { bool }
}
fn number(value: bool) -> Byte { if value { 9 } else { 7 } }
fn accepts(comptime flag: bool, comptime U: defer Domain(flag),
    callback: defer fn(U) -> T, value: defer U) -> bool where T {
    false
}
let accepted = accepts(true, bool, number, true);
```

上例只检查参数交付（定义端 `callback` 的完整域未知，函数体不能直接调用它）。在调用 `accepts(true, bool, number, true)` 时：

1. 先准备 `flag = true`，执行不依赖未决声明参数的 `Domain(true)`，确认 `U` 的域为 `Type`；
2. 取得 `U = bool` 后，前向形成 `callback` 的域 `fn(bool) -> T`；
3. 由实参 `number` 的类型 `fn(bool) -> Byte` 推断出声明参数 `T = Byte`；
4. 复用已形成的参数域，最终替换所有声明参数并检查全部实参。

即使在 `U` 之前插入一个无关且依赖 `T` 的延迟 runtime 参数（例如 `earlier: defer Select(flag, T)`），该参数也可以继续保持待定，让后面的 `U` 与 `callback` 先形成并推断出 `T`，随后再回头完成 `earlier` 的域形成与实参检查。注解恢复始终使用**保持原始槽位位置的可选域表**，既不压缩未知参数，也不填充伪造占位类型。

前向形成遵守严格的约束门禁：普通描述检查绝不提前执行这些待定计算；任何提前形成操作都要求全部已经就绪的相关类型义务先行证明（例如更早的 `comptime S: Type` 若带有 `requires S == bool`，则先取得 `S` 并证明该约束，不成立直接拒绝且绝不执行后续待定注解计算）。仍然提及未决声明参数 `T` 的义务继续等待，绝不借定义端假设自证。参与前向形成计算本身必须已通过检查且不实际引用未决声明参数；当前悬挂源码恢复覆盖简单函数、指针及可选类型结构，对含未知声明参数的类型计算**不做逆向求解**，带复杂约束或更深层待定结构的组合仍持续完善中。

#### 6. 返回域前向形成与目标上下文优先于数字默认化

同样的前向形成规则也适用于函数返回域，并且会在实参触发整数默认类型（如默认 `i32`）**之前**优先利用调用点的期望返回目标：

```flurry
fn factory(comptime flag: bool, comptime U: defer Domain(flag),
    callback: defer fn(U) -> T) -> defer fn(U) -> T where T {
    callback
}
fn make() -> fn(bool) -> Byte {
    factory(true, bool, |value| if value { 9 } else { 7 })
}
```

在这个调用中，返回目标 `fn(bool) -> Byte` 先与前向形成的返回域 `fn(bool) -> T` 对齐，确定 `T = Byte`，然后再将 `fn(bool) -> Byte` 作为期望类型传入 lambda，指导 `value` 与字面量 `9` / `7` 按 `Byte` 检查。如果把 lambda 改成返回 `bool` 或超出 `Byte` 范围的整数，编译器仍会准确拒绝——绝不能先把字面量草率默认成 `i32`，再假装整个函数类型可以隐式转换。不同结果目标会产出各自独立且正确的实例，新形成的返回域同样随调用准备结果复用。

#### 7. 泛型 `comptime` 调用的描述推断与类型子句默认值

在延迟注解中调用泛型 `comptime` 函数时（例如 `comptime fn identity(value: T) -> T where T { value }` 出现在 `defer identity(T)` 中），由于 `defer` 位置明确要求交付 `Type`，检查器可以据此向内推断 `identity` 的泛型输入类型：

- **未知实参不伪装成名为 `Any` 的具体类型**：尚未确定域的实参在描述推断中保持为未决描述，绝不能当作具体类型参与求解；
- **区分可重试的“缺少上下文”与立即报错的“类型/约束冲突”**：嵌套调用因缺少上下文信息而暂时无法确定时允许等待其他实参；一旦出现真实的类型冲突或约束违背，必须直接报错，绝不盲目重试；
- **具体调用全量复检**：具体调用点仍须重新检查所有实参与泛型约束。当前该描述推断路径覆盖已形成签名中的普通位置参数、普通默认参数、类型子句默认值和已知显式类型实参（与更复杂依赖签名的完整组合仍待完善）。

对于类型子句默认值（例如 `.U: Type = Identity(T)`），复用普通泛型调用的依赖求解规则：

- `.U` 等到其依赖的 `T` 完成推断之后才计算，再把所得 `U` 代入后续实参检查；
- 若调用者显式覆盖该槽位（例如 `keep<.T = Type>(value)`），则**绝不执行**被覆盖的默认表达式——哪怕被覆盖的默认表达式本身是一个不会终止的无限递归，也不得求值；
- 绝不能仅仅因为 `T` 与 `U` 最终碰巧具有相同的底层结构，就跳过默认 invocation 或展开 normal-form 头。

#### 8. 带 `defer` 注解与类型子句的 runtime 函数及显式/隐式声明实参

带 `defer` 注解的 runtime 函数同样可以声明 `where` 类型子句，既支持通过尖括号显式传入声明类型实参，也支持在证据充分时省略声明实参由调用上下文自动推断。

##### 显式声明类型实参与抽象转发

```flurry
typealias Byte = u8;

comptime fn Select(flag: bool, T: Type) -> Type {
    if flag { T } else { bool }
}

fn choose(comptime flag: bool, value: defer Select(flag, T))
    -> defer Select(flag, T) where T {
    value
}

fn byte() -> Byte { choose<Byte>(true, 9) }
fn boolean() -> bool { choose<bool>(true, true) }
fn alternate() -> bool { choose<Byte>(false, true) }

fn forward(value: T) -> T where T { choose<T>(true, value) }
```

规则要点：

1. 类型子句先通过普通参数与约束检查，再用于形成各个延迟注解（类型子句默认值与显式覆盖均适用）；已知域中的 `T`、函数主体以及输出类型约束必须共享同一份替换表。
2. **实例身份包含全部声明参数与普通 `comptime` 输入**：绝不能仅仅因为两次调用的 `flag` 都是 `true` 就混用 `choose<Byte>` 与 `choose<bool>` 的实例。
3. **抽象 `T` 的保真转发**：从 `forward<T>` 转发调用 `choose<T>(true, value)` 时，`T` 保持为调用方的抽象 `Type` 绑定，而不是某个猜测出的具体类型；类型计算与生成的 runtime 模板分别保留该绑定，留待后续具体实例化时替换，全程不展开 normal-form 头。（当前实现已接通上述显式声明参数路径；抽象声明值捕获、方法与完整高阶组合仍待持续完善。）

##### 从已形成参数域、结果域与 `comptime` 实参自动推断声明参数

当调用方上下文已提供足够的类型证据时，可以省略 `<...>` 声明实参：

```flurry
fn from_input(comptime flag: bool, value: T)
    -> defer Select(flag, T) where T { value }

fn from_result(comptime flag: bool, value: defer Select(flag, T))
    -> T where T { value }

fn inferred() -> Byte {
    let n: Byte = 9;
    from_input(true, n)
}

fn contextual() -> Byte { from_result(true, 9) }
```

`from_input(true, n)` 从已形成域的参数 `n: Byte` 推断 `T = Byte`；`from_result(true, 9)` 从期望结果目标 `Byte` 推断 `T = Byte`，然后再形成 `value` 的域并检查字面量 `9`。普通数字默认类型只在其他一切证据均无法继续推进时才启用；已经检查过的实参直接保留进入调用准备，且 runtime 实参仍严格按源码从左到右顺序求值一次。

已形成域的 `comptime` 实参同样可以提供类型推断证据，但**阶段检查绝不放宽**：

```flurry
comptime fn number() -> Byte { 9 }

fn staged_value(comptime flag: bool, comptime value: T,
                comptime .other: T = value)
    -> defer Select(flag, T) where T { other }

fn staged_byte() -> Byte { staged_value(true, number()) }
fn staged_bool() -> bool { staged_value(true, true, .other = false) }
```

推断先从 `number()` 取得类型 `Byte` 确定 `T`，随后参数准备完成 `number()` 的 comptime 求值并形成输出域；已检查的实参表达式直接转交下一步，不重复 elaboration 同一实参；默认参数 `.other` 使用本次调用准备的 `value`，显式 `.other = false` 则覆盖它。若把 `number` 改为 runtime 函数或直接传入 runtime 变量，仍会因阶段不合法而被拒绝。

需要注意，**待定域绝不充当具体类型参与求解，也不通过逆向执行 `Select` 反猜 `T`**——因此前面的 `choose(true, true)`（参数域与结果域均为待定 `Select(flag, T)`）仍必须显式提供 `T`。

##### 先准备显式/默认 staged 输入再由替换后的已知域推断

当某个已形成的参数域依赖先前的普通 `comptime` 输入时，具体调用可以先准备显式提供且域已知的输入，再用替换后的域完成声明参数推断：

```flurry
fn apply(comptime U: Type, comptime flag: bool, f: fn(U) -> T, value: U)
    -> defer Select(flag, T) where T {
    f(value)
}

fn number(value: bool) -> Byte { if value { 9 } else { 7 } }
-- 先取得 U = bool，再由 fn(bool) -> Byte 推断 T = Byte。
let n = apply(bool, true, number, true);
```

该路径遵循以下精确细则：

- 这一步准备好的 `comptime` 值与符号直接被最终调用复用，**绝不**重新调用输入供应函数；runtime 值不能用来完成这些 staged 输入，错误的函数参数域也绝不能借替换蒙混过关。
- 当已形成域所需的 staged 输入被省略时，也可以准备其默认值（例如将上例改为 `comptime .U: Type = bool`），同样复用结果且在显式 `.U` 覆盖时不执行默认供应函数。
- **递归依赖准备链**：默认表达式读取的更早输入会递归纳入准备过程（例如 `.seed: bool = true` -> `.Base: Type = Domain(seed)` -> `.U: Type = Base`）；链中值的域也可依赖更早的 `Type` 输入（例如 `S: Type` -> `seed: S` -> `.U: Type = TypeOf(seed)`），先取得 `S`、检查并准备 `seed` 后再执行默认供应函数。依赖集合严格提取自已检查表达式的局部引用与类型引用，被显式覆盖的默认表达式不贡献任何依赖。
- 默认输入自身的域及所读取输入必须具备明确依据；排在前面但无关的待定 runtime 域不阻塞准备过程，默认值作用域完整保留这些参数的原始位置与未知域空位。取得声明参数后，仍须回来完成这些待定域并检查实参，不能放过错误输入。
- 仍坚持不从待定注解逆推输入；需要在推断途中执行待定注解及与定义端未知描述的完整组合尚在持续完善中，遇复杂场景可先使用显式声明参数。

#### 9. 从已检查的独立默认值与开放转发中提取或挂起证据

##### 未被覆盖的独立默认表达式类型描述

当调用者省略某个带默认值的普通参数时，该默认表达式在定义端已经通过检查且独立于未决 `T` 的类型描述，可作为推断 `T` 的合法证据：

```flurry
fn default_bool(comptime flag: bool, .value: T = true)
    -> defer Select(flag, T) where T, requires T == bool {
    value
}

fn default_result() -> bool { default_bool(true) }
```

使用默认值类型证据必须满足五条严格限制：

1. 仅在整个函数定义检查通过后才保存该证据，且仅用于本次调用中**未被显式实参覆盖**的槽位；
2. 仍包含同一未确定 `T` 的默认值类型不能循环反证 `T`；
3. 若默认值引用了此前普通参数（例如 `comptime U: Type`、`comptime seed: U`、`comptime .value: T = seed` 配合 `requires T == U`），先用本次准备好的符号替换，再作为证据推断 `T`（尚未取得的绑定继续等待，且无需读取普通参数的 runtime 值）；
4. 支撑该默认值的约束（如 `T == bool` 或 `T == U`）必须在定义端验证，并在调用端替换普通输入后再次证明；显式提供不同类型的实参绝不能绕过它；
5. **推断过程绝不执行默认供应函数**：即使 comptime 默认供应函数不会终止，显式覆盖时也绝不执行它；如果其类型仅仅是未确定的 `T`，省略实参时必须报告缺少推断证据，绝不能试着运行默认函数来碰运气。

##### 三种开放定义的转发路径

在开放泛型定义体内调用带 `defer` 签名的函数时，按已知信息程度分为三条精确路径：

1. **已知类型描述的隐式转发（`forward_inferred`）**：
   ```flurry
   fn forward_inferred(comptime flag: bool, value: T)
       -> defer Select(flag, T) where T {
       from_input(flag, value)
   }
   ```
   定义端直接从 `value` 的已知描述 `T` 推断被调方 `from_input` 的声明参数，无需执行 `flag` 或提前形成待定返回域。`T` 保持抽象，被调方约束必须由当前定义端证据证明，runtime 值仍不可传入 `comptime` 参数；仅有裸 `Any` 而无其他已形成证据时，绝不凭空指定声明参数。

2. **未知域操作数作为明确来源的挂起转发（`forward_unknown`）**：
   ```flurry
   fn forward_unknown(comptime flag: bool, value: defer Pick(flag))
       -> defer Pick(flag) {
       from_input(true, value)
   }
   ```
   此处 `from_input` 的形参域直接是 `T`，因此 `T` 明确等待 `value` 的实际类型（本质上不同于逆向求解 `Select(flag, T)`）。定义端既不猜 `T`，也不冻结活动求解器状态；待具体调用形成 `value` 的域后再重新完成泛型调用。由该 `T` 决定的类型子句默认值可随之等待，但无来源的 Phantom 参数及默认值依赖环绝不能借此获批。
   **当前挂起路径的严格门禁**：要求被调方没有任何类型约束或 capability 义务，且全部未确定参数均有上述明确来源；其余实参仍须逐项检查（绝不能把无效成员访问藏在待定参数域后面）；与未确定参数无关的已知结果类型（如 `bool`）仍完整保留，待定结果则不提供任意成员操作依据。

3. **自身带待定参数域的显式转发（`forward_deferred`）**：
   ```flurry
   fn forward_deferred(comptime flag: bool, value: defer Select(flag, T))
       -> defer Select(flag, T) where T {
       choose<T>(flag, value)
   }
   ```
   定义端按显式 `<T>` 替换被调方的已知类型描述，待定参数域与结果保持待定而不执行依赖 `flag` 的 `Select`。被调方的类型约束（如 `T == bool`）仍须由定义端证据支持，未受约束的转发定义不能假设其成立；待定结果同样不授予 `.missing` 等成员操作依据。

此外，普通参数默认值始终保留声明端绑定（如 `comptime fn keep(value: T, .other: T = value) -> T where T { other }` 中的 `other` 引用本次调用的 `value`）；描述检查复用已检查的默认表达式，同样禁止含未决声明绑定的类型自证，也不为补充类型信息而执行被显式 `.other` 覆盖的默认表达式。

##### 后置 `Type` 参数的 trait 约束与类型构造器默认参数

- **后置 `Type` 配合 trait 约束**：后置 `Type` 参数同样支持 `requires T :- Source`，并用于 trait 方法调用或关联类型投影 `T.as(Source).Item`。定义端依赖声明的 trait 证据，调用端取得具体实现；实例化后参数与结果使用该实现给出的关联类型视图，绝不把不同实例的关联类型合并。检查局部代码片段时，即使省略了未知 runtime 域，也必须同步重映射类型引用及其契约，绝不改变后置 `Type` 的身份。
- **类型构造器默认参数的 comptime invocation**：例如 `Tagged<T, .Other: Type = Identity(T)>` 的默认值使用调用者提供的 `T` 计算，即便 `T` 之前存在未知 runtime 参数也不会丢失其绑定位置。展开默认参数时，自由名字严格按声明位置词法解析，而代入的类型输入保留调用者作用域，嵌套默认参数持续携带该环境；默认输入求值**绝不**展开 `Tagged` 自身的 normal-form 头，也不会令其与返回相同类型的其他构造器相等。

#### 10. 无约束泛型转发、挂起块内控制流与 comptime 局部闭包

##### 无约束 runtime 泛型调用（带目标与无目标转发）

当 runtime 泛型函数不含类型命题或 capability 约束时，支持以下两种描述转发：

- **由结果目标向内推断**：
  ```flurry
  fn identity(value: T) -> T where T { value }

  fn choose(comptime flag: bool, value: defer Pick(flag)) -> bool {
      identity(identity(value))
  }
  ```
  定义检查可由返回目标 `bool` 向内推断两层 `identity` 的类型参数，同时保持 `value` 为未知描述。具体调用中 `choose(true, true)` 合法执行，而 `choose(false, 9)` 因 `u8` 不能交付 `bool` 被拒绝。注意：当前 runtime 描述推断仅覆盖无类型命题与 capability 约束的普通泛型签名；带约束的调用仍要求定义端已知实参域，绝不能把期望结果目标当作未知实参满足某 trait 的证据。

- **无结果目标时的 `Any` 描述转发**：
  ```flurry
  fn forward(comptime flag: bool, value: defer Pick(flag)) -> defer Pick(flag) {
      let saved = identity(value);
      identity(saved)
  }
  ```
  定义端 `saved` 保持 `Any` 描述，不授予字段、算术或 trait 操作依据；若泛型函数返回与未知参数无关的已知类型（如 `bool`），则保留该描述以供后续分支条件使用。仅与未知实参关联的泛型参数可以暂缓，既无实参依据也无目标或默认值依据的额外类型参数依然报歧义。定义端保存的仅是描述，而非带活动推断变量的类型或 `BodyIr` 调用；具体实例化时重新完整执行泛型推断、实参检查与资源检查。

##### 挂起 comptime 类型计算中的无约束转发与默认值依赖

同样的无约束泛型转发适用于挂起的 `comptime` 类型计算块：

```flurry
comptime fn identity(value: T) -> T where T { value }

fn choose(comptime flag: bool, comptime seed: defer Domain(flag),
          value: defer do { let saved = identity(seed); identity(saved) })
    -> defer do { let saved = identity(seed); identity(saved) } {
    value
}
```

定义端在 `seed` 域尚未形成时令 `saved` 保持未知描述；调用端完成 `seed` 的域与值后，重新检查并执行整个块。若传入 `flag = false` 使得 `seed` 为 `bool` 值，该块未必产出 `Type`，具体调用仍会准确拒绝。runtime 输入、错误阶段的函数调用、未知值的成员访问以及带类型或 trait 约束的未决泛型调用均不得借此路径跳过检查。

默认类型同样可以作为待恢复的推导来源：例如 `where T, .U: Type = Identity(T), .V: Type = Identity(U)` 中，当 `T` 等待未知实参的域时，`U` 与 `V` 可沿依赖链一同等待，而不报无来源泛型参数错。这一步仅做依赖来源分析（消耗 elaboration 预算），**既不**提前执行默认 invocation，也**不**建立 `U`、`V` 与 `T` 的类型相等关系；具体调用时仍须完整计算所需默认值（即使某个默认类型未出现在返回结果中也不能省略），而独立无来源的泛型参数仍被拒绝。

##### 挂起 comptime 块内的局部变量、`match`、`var`、循环与局部闭包

在挂起的 `comptime` 类型计算块内，凡是**已检查且来源明确的局部值**都可以在同阶段正常参与运算与控制流，同时严守阶段隔离边界：

1. **不可变局部绑定与嵌套块**：
   ```flurry
   fn choose(comptime flag: bool, comptime seed: defer Domain(flag),
             value: defer do {
                 let condition = flag;
                 if not condition { bool } else { seed }
             }) -> defer do {
                 let condition = flag;
                 if not condition { bool } else { seed }
             } {
       value
   }
   ```
   `condition` 继承了 `flag` 的 `bool` 域与 `comptime` 阶段来源，因此 `not condition` 合法。嵌套块与已检查的解构绑定同样保留来源并在退出作用域时恢复外层环境；描述检查仅把被引用的已知局部值放入临时验证环境，绝不将其变成可冻结代码的捕获授权。未知域局部值仍不可用于布尔运算，runtime 输入也不能通过绑定到局部别名偷渡进 comptime；具体实例化时仍检查整个类型表达式，绝不因某分支条件为假就放过另一分支里的类型错误。
2. **`match` 模式绑定**：如 `flag match { condition => if not condition { bool } else { seed } }` 中，先验证受检值 `flag` 的阶段，模式绑定才继承该来源（嵌套匹配与元组解构同样适用，绑定仅限当前 arm）。`guard` 仍经历完整模式程序验证，禁止夹带 runtime 参数，且穷尽性要求不放宽。
3. **同阶段可变局部变量 `var`**：允许如 `var saved = seed; saved = identity(seed); saved` 转发未知域的值。赋值目标必须是在该阶段建立的 `var` 局部绑定（`let` 仍禁止重赋值）；定义描述不猜测 `saved` 的具体类型，实例化时按局部变量的真实类型检查每次写入——例如当 `seed` 的域为 `Type` 时，`saved = bool` 合法更新结果类型为 `bool`，而 `saved = true` 报类型错误。阶段来源只说明值建立于哪个阶段，绝不替代类型或操作证据。
4. **循环体与赋值右侧的依赖发现**：例如 `defer do { var saved = bool; while flag { saved = seed; break; } saved }` 中，即便未知域输入 `seed` 只出现在循环体内部，依赖分析器也能准确发现并等待其域形成；`saved` 的已知域为 `Type`，具体实例化时再验证 `seed` 确实交付 `Type`。局部更新、`continue` 与命名 `break` 保留常规控制流语义，循环体未执行绝不使循环内部的类型错误合法。
5. **挂起块内的局部闭包与无 comptime 指针原则**：挂起块可以创建并调用捕获了已知域 comptime 值的局部闭包。按值捕获在创建时固化值快照，后续修改外层局部变量不影响已捕获快照；嵌套闭包工厂逐层保持捕获环境；runtime 参数绝不能经闭包渗入 comptime 计算。同时重申：**comptime 阶段没有源语言指针类型**——需要原地更新局部状态时通过 comptime 方法的 `self` 值引用语义完成，活动值引用既不能冻结为常量，也不能逃逸进闭包快照（见[编译时计算](../comptime/index.md)）。

### 分支汇合与目标上下文（双向检查）

分支表达式（`if` / `when` / `match`）的类型检查严格区分**无目标推导（synthesis）**与**带目标检查（checking）**两种模式：

| 检查模式 | 分支类型情况 | 汇合结果与契约 |
|---|---|---|
| **无目标推导** | 所有正常完成分支类型相同（可证明相等） | 汇合为该共同类型 |
| **无目标推导** | 存在正常完成分支类型不同（或未能证明相等） | 汇合为 **`Any`**；Flurry **不会**自动合成一般 union 类型或公共父类型 |
| **含发散（diverging）分支** | 某分支确定不正常完成（例如执行 `return`） | 该分支不参与正常汇合，不把另一条正常路径的结果放宽到 `Any`；此控制流规则**不建立** `NoReturn == ResultType` 的类型等式；`void` 仍是正常完成结果，绝不能按发散路径忽略 |
| **带明确目标类型** | 上下文已给出目标类型 `Target` | 先将 `Target` 向下传播至每个分支，按各自已定义的合法转换分别检查，再核验交付；目标类型提供检查方向，**绝不是**允许任意强制转换的开关 |

关于返回描述中出现 `Any`：函数签名或返回描述允许出现 `Any`，但最终是否合法取决于各个具体实例能否在交付点兑现完整的类型、操作来源与内存表示——编译器既不会仅仅看到 `Any` 名字就直接拒绝，也绝不会因为允许写 `Any` 就暗中假设存在万能运行时装箱表示。

### 不同适配分别处理（绝不混为一谈）

下表列出涉及渐进描述、可选类型与错误限定类型的六种典型输入/目标组合，每一种都遵循独立、不可互代的检查规则：

| 输入与目标组合 | 必须独立核验的检查要点 |
|---|---|
| 普通值 `T` 进入 `?T` | 按目标执行单层可选**成功注入** |
| 已有可选值 `?T` 进入外层 `??T` | 完整保留源 `?T` 值作为整体，再包裹一层外层成功状态（不拍平两层） |
| 无具体源类型的 `null` 进入 `?T` | 直接构造目标可选类型最外层的缺失值 |
| 普通成功值 `T` 进入 `!E T` | 执行错误限定类型的**成功注入**（零标签） |
| 已有错误值 `!E1 T` 进入更宽错误行 `!E2 T` | 需要独立的行包含证明、行嵌入映射与必要的载荷/判别重编码 |
| 带成员要求的 `Any` | 除满足相容性外，所用操作仍需具备合法的成员来源、签名与阶段依据 |

**可接受性检查与实际值转换必须同时成立**：仅仅证明某个静态性质（如“源类型满足某谓词”或“两类型相容”），绝不会自动生成在运行时传递该值所需的表示与转换方案。

## 常见示例

### 泛型 `identity` 与调用点实例化的 `pass_through`

先对比通过 `where T` 显式建立输入/输出相等关系的函数，与采用 `Any` 渐进描述在调用点实例化的函数：

~~~flurry
fn identity(value: T) -> T
where T
{
    value
}

fn pass_through(value: Any) -> Any {
    value
}

test {
    let integer: u32 = identity(7);
    let flag: bool = identity(true);
    let forwarded_integer: u32 = pass_through(integer);
    let forwarded_flag: bool = pass_through(flag);

    println("integer: {}", forwarded_integer);
    println("flag: {}", forwarded_flag);
}
~~~

运行输出 `integer: 7` 与 `flag: true`。`identity` 在定义端即通过 `T` 明确约束了输入输出同型；`pass_through` 在两个调用点分别按 `u32` 与 `bool` 实例化并直接交付各自具体类型，全程无需把整数和布尔值塞进统一的运行时装箱对象。

### 目标上下文引导分支检查（双向类型检查）

下面的函数利用明确返回目标 `?u32` 引导两个分支分别完成成功注入与缺失值构造：

~~~flurry
fn selected_limit(enabled: bool) -> ?u32 {
    if enabled {
        8
    } else {
        null
    }
}

test {
    selected_limit(true) match {
        limit? => println("limit: {}", limit),
        null => println("disabled"),
    }

    selected_limit(false) match {
        limit? => println("limit: {}", limit),
        null => println("disabled"),
    }
}
~~~

运行输出 `limit: 8` 与 `disabled`。在检查 `if` 表达式时，返回目标 `?u32` 已经向下传入两条分支：真分支的整数 `8` 按 `?u32` 解析为 `u32` 并执行成功注入，假分支的 `null` 构造 `?u32` 的缺失态。切忌把这一结果误解为“任何异型分支都会自动合成一个 optional”。

### 拒绝示例：裸泛型 `T` 与 `Any` 均不授予未知成员调用依据

以下函数在定义端缺少 `len` 方法的能力契约，无论参数类型写作 `T` 还是 `Any` 都会被静态拒绝：

~~~flurry
-- 拒绝例：仅有 where T（或改写为 value: Any）均不提供 len() 的来源与签名依据。
fn unspecified_length(value: T) -> usize
where T
{
    value.len() -- 编译错误：类型 T 缺少成员 len 的来源与能力依据
}
~~~

修正方向有两条：如果操作面向运行时多态接口，应当在 `where` 子句中提供明确的能力约束（如 `where T :- HasLen`）；如果操作面向编译期结构观察，则采用合法的编译期反射或类型模式。把参数改名为 `Any` 绝不会凭空补出成员契约。

### 更多 `defer`、渐进检查与双向汇合的边界与拒绝示例

#### 1. `defer` 延迟域的完整调用准备与前向形成流水线

理解前文十条 `defer` 细则如何协同工作，可以沿着一个综合调用点的执行顺序逐步审视编译器执行的七个阶段：

```text
输入调用：callee<explicit_type_args?>(arg_1, arg_2, ..., arg_k)，期望返回目标 Target?

阶段 1：位置保留与显式声明参数检查
  - 为所有形参分配保持原始索引位置的槽位表（不压缩未知 runtime 域，不填充伪造类型）。
  - 若提供显式 <...>，先按普通参数与约束规则检查并填入声明参数替换表。

阶段 2：就绪前置义务与已知域 staged 输入准备
  - 若存在不依赖未决声明参数的前置 comptime 参数（显式提供或递归依赖默认值），按依赖顺序准备其值与符号。
  - 若存在涉及这些已就绪参数的 requires 约束（例如 requires S == bool），立即先行证明；不成立即刻拒绝，绝不继续求值后续待定注解。
  - 被显式实参覆盖的默认值（包括可能不终止的 comptime 供应函数）绝不执行，也不贡献依赖。

阶段 3：返回域与参数域的前向形成
  - 对仅依赖已就绪输入的 defer 返回域与参数域（含 fn(...)->...、*U、?U 及已解析命名类型）执行前向形成。
  - 先用调用点的期望返回目标 Target 约束新形成的返回域（优先于整数字面量默认化！）。

阶段 4：多渠道收集声明类型参数推断证据
  - 从已形成参数域对应的实参（含已检查的 runtime 与 comptime 实参，不重复 elaboration）、
    已形成返回域与 Target 的对齐、以及定义端已通过检查且未被覆盖的独立默认值类型描述收集证据。
  - 绝不对待定 Select(flag, T) 等计算做逆向求解；绝不执行默认供应函数来探测类型。

阶段 5：类型子句默认值求解与剩余延迟域形成
  - 当依赖的 T 确定后，求值 .U: Type = Identity(T) 等类型子句默认值（保留 normal-form 头不展开）。
  - 用完整的声明参数替换表，恢复此前挂起的全部剩余 defer 注解（如 earlier: defer Select(flag, T)）。

阶段 6：全量实参、约束、阶段与资源复检
  - 按源码从左到右顺序确认所有 runtime 实参单次求值语义，核验每个实参与最终形成域的一致性。
  - 再次证明全部 requires / trait 约束（绝不借定义端假设自证）。

阶段 7：构造唯一实例身份并交付
  - 实例键同时涵盖所有声明类型参数与普通 comptime 输入（如 choose<Byte>(true, ...) 与 choose<bool>(true, ...) 严格分离）。
  - 将已准备好的 comptime 值与符号直接复用至最终调用，不重复 invocation 任何供应函数。
```

#### 2. 拒绝示例：串联 `defer T` 接收到符合前置域但并非 `Type` 的值

接续前文的 `Domain` 与 `deliver` 定义：

```flurry
-- 拒绝例：Domain(false) 返回 bool，因此 T = true 符合第二参的 bool 域，
-- 但第三参的 defer T 要求 T 的值必须是一个 Type，故在具体调用处被静态拒绝。
fn bad_deliver_non_type() -> bool {
    deliver(false, true, true) -- 编译错误：true 的类型为 bool，不能作为 defer T 中的类型域
}
```

#### 3. 拒绝示例：待定函数类型注解中的非法域表达式与未就绪调用

接续前文的 `Domain` 与 `accepts` 定义，以下三类错误在定义端即被拦截，绝不会借 `defer` 延迟到调用端才发现：

```flurry
-- 拒绝例 A：fn(true) -> T 中参数域 true 不是 Type，定义端立即拒绝。
fn bad_fn_param_domain(comptime flag: bool, cb: defer fn(true) -> T) -> bool where T {
    false
}

-- 拒绝例 B：fn(U.missing) -> T 对未知域 U 访问不存在的成员，定义端立即拒绝。
fn bad_fn_member_access(comptime flag: bool, comptime U: defer Domain(flag),
                        cb: defer fn(U.missing) -> T) -> bool where T {
    false
}

-- 拒绝例 C：待定函数类型仅提供构造结果的 Type 描述，不授权定义体直接调用未知域的 callback。
fn bad_call_pending_cb(comptime flag: bool, comptime U: defer Domain(flag),
                       cb: defer fn(U) -> T, value: defer U) -> T where T {
    cb(value) -- 编译错误：定义端 callback 完整域未形成，不可直接按已知可调用值调用
}
```

#### 4. 拒绝示例：被覆盖的默认供应函数不得执行，无依据的默认值不得猜测执行

```flurry
pure comptime fn diverge_type() -> Type {
    diverge_type()
}

fn keep_with_default(value: T) -> T
where
    T,
    .U: Type = diverge_type(),
{
    value
}

-- 合法：显式覆盖 .U = bool 时，绝不执行 diverge_type()，正常编译通过。
fn override_skips_divergent_default() -> u32 {
    keep_with_default<u32, .U = bool>(7)
}
```

相对地，如果一个默认参数的类型在定义端仅是尚未确定的 `T`（而非独立于 `T` 的 `bool`），调用方又省略了该实参且无其他来源推导 `T`，编译器必须明确报告“缺少推断 `T` 的证据”，**绝不能**尝试执行默认供应函数去碰运气寻找答案。

#### 5. 挂起 `comptime` 块内控制流、可变 `var` 与局部闭包的完整对照

下面用完整代码片段集中展示挂起 `defer do { ... }` 块中哪些同阶段操作合法、哪些跨阶段操作必须拒绝：

```flurry
-- 合法例 A：match 模式绑定继承已验证的 comptime 阶段来源
fn staged_match_domain(comptime flag: bool, comptime seed: defer Domain(flag),
                       value: defer do {
                           flag match {
                               condition => if not condition { bool } else { seed },
                           }
                       }) -> bool {
    true
}

-- 合法例 B：同阶段 var 局部重赋值与 while 循环内的未知域依赖发现
fn staged_loop_domain(comptime flag: bool, comptime seed: defer Domain(flag),
                      value: defer do {
                          var saved: Type = bool;
                          while flag {
                              saved = seed;
                              break;
                          }
                          saved
                      }) -> defer do {
                          var saved: Type = bool;
                          while flag {
                              saved = seed;
                              break;
                          }
                          saved
                      } {
    value
}

-- 合法例 C：按值捕获已知域 comptime 值的局部闭包（保留创建时快照）
fn staged_closure_domain(comptime flag: bool,
                         value: defer do {
                             var choice = flag;
                             let pick = || if choice { u8 } else { bool };
                             choice = not choice; -- 修改外层 choice 不影响 pick 已捕获的快照
                             pick()
                         }) -> bool {
    true
}
```

再对照三类在挂起块内严格禁止的错误写法：

```flurry
-- 拒绝例 1：试图把 runtime 参数先绑定给局部名字再带入 comptime 延迟域
fn bad_runtime_alias_in_defer(flag: bool, value: defer do {
    let local_flag = flag; -- 编译错误：runtime 参数 flag 不能进入 comptime 类型计算
    if local_flag { u8 } else { bool }
}) -> bool {
    true
}

-- 拒绝例 2：对未知域局部值 seed 直接执行布尔取反
fn bad_op_on_unknown_seed(comptime flag: bool, comptime seed: defer Domain(flag),
                          value: defer do {
                              if not seed { u8 } else { bool } -- 编译错误：定义端 seed 域未知，无 bool 依据
                          }) -> bool {
    true
}

-- 拒绝例 3：在挂起块中对不可变 let 绑定重赋值
fn bad_reassign_let(comptime flag: bool, comptime seed: defer Domain(flag),
                    value: defer do {
                        let saved = seed;
                        saved = bool; -- 编译错误：let 绑定不可重赋值，须使用 var
                        saved
                    }) -> bool {
    true
}
```

#### 6. 双向检查：发散分支 vs `void` 正常分支 vs 无目标异型汇合

下表与代码示例清晰区分三种最容易写错的分支汇合边界：

```flurry
-- 场景 1：发散分支（return）不把正常分支的 u32 放宽到 Any
fn non_zero_or_early(x: u32) -> u32 {
    let val = if x == 0 {
        return 1; -- 确定不正常完成，不参与正常汇合
    } else {
        x         -- 正常完成分支类型为 u32
    };
    -- val 的推导类型为 u32（不是 Any），可以直接参与整数加法
    val + 1
}

-- 场景 2：无目标上下文中，void 与 u32 都是正常完成结果，汇合为 Any（不能忽略 void）
fn join_void_and_u32(flag: bool) {
    let mixed = if flag {
        println("side effect"); -- 正常完成，类型为 void
    } else {
        42u32                   -- 正常完成，类型为 u32
    };
    -- mixed 的无目标汇合类型为 Any，不能当作 u32 参与算术运算
}
```

| 分支组合（无明确目标上下文） | 汇合类型 | 说明 |
|---|---|---|
| `u32` 与 `u32` | `u32` | 同型正常分支保持该类型 |
| `u32` 与 `bool` | `Any` | 异型正常分支汇合为 `Any`，不合成匿名 union |
| `u32` 与 `return ...`（发散） | `u32` | 仅考虑正常完成路径；不建立 `NoReturn == u32` 等式 |
| `u32` 与 `void` | `Any` | `void` 是正常完成结果，不能按发散分支忽略 |
| 符号类型 `T` 与 `U`（未证相等） | `Any` | 未证明相等时绝不伪装为同型 |

#### 7. `??T` 嵌套可选注入与错误行嵌入的独立边界

```flurry
-- 嵌套可选注入：已有 ?u32 进入 ??u32 时保留原值整体，再包一层外层成功态
fn wrap_optional(inner: ?u32) -> ??u32 {
    inner -- 若 inner 为 null，结果为 (null)?（外层有值、内层为空），而非最外层 null！
}

fn outer_missing() -> ??u32 {
    null -- 无具体源类型的 null 直接构造目标 ??u32 的最外层缺失值
}
```

这再次印证了规则 3（不同适配分别处理）：`?u32` 进入 `??u32` 保留了“明确设置为清空”与“未提供更新”两层语义差异，绝不会将两层可选静默拍平为一层；同理，已有 `!ParseErr u32` 进入 `![ParseErr, IoErr] u32` 必须执行独立的行嵌入与判别映射，而不是走普通值的零标签成功注入。

#### 8. 延迟域当前支持范围与待完善边界速查

为便于开发者与编译器贡献者准确把握规范与当前实现的边界，下表汇总各子能力的当前覆盖状态：

| 子能力 | 当前明确覆盖路径 | 仍在持续完善的组合边界 |
|---|---|---|
| **交错 `defer` 与后置 `comptime` 参数** | 支持在未知 runtime 域后声明已知域 `comptime` 参数、默认值及 trait 约束 | 抽象声明值捕获、方法接收者与完整高阶组合 |
| **挂起源码恢复** | 普通/嵌套 `comptime` 调用、`if`/`when`/`match`、块内 `let`/`var`/循环/局部闭包、简单 `fn`/指针/可选/已解析命名类型 | 带复杂约束的待定结构、在推断途中执行待定注解 |
| **无约束泛型描述转发** | 无类型命题和 capability 约束的普通 runtime 与挂起 `comptime` 泛型转发、默认类型依赖链等待 | 带约束的未决泛型调用仍要求定义端已知实参域 |
| **类型计算逆向求解** | 明确**不做**含未知声明参数的类型计算逆向求解（如不逆解 `Select(flag, T)`） | 属于长期语义边界：需从已形成域、目标或显式 `<T>` 取得依据 |

## 与 Rust / Zig / C / C++ 的关键差异

| 语言机制 | 对应能力 | 与 Flurry 参数化、`Any` 与上下文检查的关键差异 |
|---|---|---|
| Rust 泛型参数与 trait bound | 在定义端按显式约束检查泛型函数体 | 与 Flurry 的“定义端必须具备操作依据”理念高度契合；Flurry 进一步提供编译期可计算的 `defer` 延迟参数域、`Any`/`any` 渐进描述及基于 PTC 的细粒度约束。[Rust 泛型](https://doc.rust-lang.org/reference/items/generics.html) |
| C++ 约束模板（Concepts） | 按概念约束检查模板实参 | C++ 模板体中大量依赖名推迟到实例化期重新做 ADL 查找；Flurry 在定义端即检查并固定已知成员来源，即使在 `defer` 挂起路径中也不放行缺少依据的成员访问 |
| Zig `anytype` | 在调用点根据实参推导参数类型并单态化 | Zig 的 `anytype` 与 Flurry 的调用点单态化有相似之处，但 Flurry 具备明确的 `ordinary` 定义端检查、双向分支汇合规则（异型汇合为 `Any` 而非强制报错或编译期类型提升）与 `defer` 前向域形成机制。[基础对照](index.md#与-rust--zig--c--c-的关键差异) |
| C `void*` 指针 | 通过擦除类型指针传递任意数据 | `void*` 依赖程序员手工维护外部协议与强制类型转换，不能对应 Flurry 编译期静态单态化的 `Any` 与受检交付契约 |

## 运行时实现设计引导

对每一个完成实例化的函数，后端必须能够明确确定所有参数和返回值的主体内存表示以及所需依赖环境：

1. **单态化消除 `Any`**：绝大多数经过具体调用点实例化的 `Any` 与 `defer` 参数在进入代码生成前都已化简为确切的具体类型，运行时享有与手写具体类型函数完全等价的零开销表示。
2. **异型运行时分支必须有显式统一交付方式**：如果在完成实例化之后，某条运行时控制流汇合点依然存在异型分支（其汇合类型为 `Any`），编译器必须核验后续消费路径是否具备已正式定义的统一交付方案（例如显式标签联合、显式动态接口封装或无需观察结果的丢弃）。
3. **禁止由能力布尔事实伪造动态装箱**：例如，即使两条异型运行时分支碰巧都满足某一个“可显示（Display）”约束，这也只解决了操作能力的静态存在性——运行时仍然需要知道具体的调用入口、接收者适配路径以及值的传递布局。实现**严禁**仅仅凭一条布尔能力事实就擅自生成未经规范定义的隐藏动态盒子对象。

## 编译器实现引导

实现支持 `Any`、双向类型检查与 `defer` 延迟域的前端检查器时，建议将**无目标推导（Synthesis）**与**带目标检查（Checking）**组织为两个清晰入口，底层共享同一套语义规则、转换表与 PTC 求解器。

核心执行流水线如下：

1. **目标向下传播**：在带目标检查模式下，先将已知目标类型向下传播至分支、lambda 与字面量等子表达式（优先于默认数值类型选择），引导上下文推断与受控转换。
2. **分支独立检查与显式转换记录**：在各自独立的控制流事实环境（含 occurrence typing 细化事实）下检查每条分支，并将分支所需的具体转换动作（成功注入、行嵌入、`Copy` 读取等）显式记录下来。
3. **诚实的无目标汇合**：无目标汇合严格遵循“已证同型 -> 保持该类型；异型或相等未决 -> `Any`”以及“发散路径不拖宽正常结果、`void` 不可忽略”的规则；绝不把未证明相等的两个符号类型伪装成同型。
4. **事实汇合独立于类型汇合**：分支汇合之后可供后续语句使用的 PTC 事实，必须由**所有可达的正常前驱路径**共同支持；类型成功汇合为同一类型或 `Any`，绝不替代事实集合的交集汇合。
5. **实例化边界替换与来源锁定**：在调用点或实例化边界用具体实参替换抽象参数与延迟域，同时完整保留定义端已经锁定的成员来源与阶段契约，绝不冻结活动推断变量或候选事务。
6. **交付前全量核验**：在向 IIR 与代码生成交付之前，逐项验证所有主体布局、运行时依赖环境、调用入口与结果契约均已闭环兑现。

### 精准诊断区分

前端报错时，必须清晰区分两类经常同时出现在 `Any` 或 `defer` 附近的完全不同的错误，给出针对性修复指导：

- **操作缺乏事实依据**：例如在定义端对无约束的 `T` 或 `Any` 调用 `.len()`，或对未知域局部值做布尔运算——修复方式是补充 `where` 能力约束、精化谓词或类型模式；
- **已知分支缺少交付表示**：例如两条具体分支分别返回 `u32` 与 `bool` 汇合为 `Any` 后试图交付给需要具体存储布局的运行时槽位——修复方式是显式使用 `enum` 标签联合、统一分支返回类型或明确动态接口封装。

### 参数化、`Any` 与 `defer` 延迟域完整验收矩阵

为确保前端 elaboration、双向类型检查与实例化单态化在所有组合下均保持健全性与诊断清晰度，编译器测试套件应独立覆盖以下十二类核心场景：

| 编号 | 验收场景 | 核心验证不变量 |
|---|---|---|
| 1 | 裸 `where T` 与 `Any` 在定义端访问未知成员 | 均在定义端直接拒绝，不因调用点单态化而延迟放行 |
| 2 | 交错 `defer` runtime 域与后置 `comptime` 参数（`select`） | 保持原始槽位位置，不压缩未知域，后置 comptime 与默认值正常求值 |
| 3 | `comptime` 参数自身使用 `defer` 域及串联 `defer T`（`staged` / `deliver`） | 按声明顺序形成域；`deliver(false, true, true)` 因 `true` 非 `Type` 拒绝 |
| 4 | 待定结构注解 `defer fn(U) -> T`、`*U`、`?U` 与前向推断（`accepts`） | 定义端拒绝 `fn(true) -> T` 与 `fn(U.missing) -> T`；调用端前向形成并推断 `T` |
| 5 | 返回域前向形成与目标优先于数字默认化（`factory` / `make`） | 返回目标先定 `T = Byte`，指导 lambda 与字面量检查，绝不先默认 `i32` |
| 6 | 显式声明参数、隐式推断与 staged 默认依赖链（`choose` / `apply`） | 实例身份含声明参数与 comptime 输入；复用已准备值且不执行被覆盖的发散默认函数 |
| 7 | 未被覆盖的独立默认值类型证据（`default_bool`） | 仅在定义检查通过后保存；禁止循环自证 `T`；绝不执行默认供应函数探测类型 |
| 8 | 开放转发三路径（`forward_inferred` / `forward_unknown` / `forward_deferred`） | 保持抽象 `T`、不逆解 `Select`、不冻结活动推断变量、约束仍需定义端证据 |
| 9 | 后置 `Type` 配合 `requires T :- Source` 与构造器默认 `Tagged<T, .Other = Identity(T)>` | 不同实例关联类型不合并；默认展开按声明词法解析自由名，不展开 `Tagged` 头 |
| 10 | 挂起块内局部 `let`/`var`/`match`/循环/按值闭包与无 comptime 指针约束 | 拒绝 runtime 参数借别名或闭包渗入；具体实例复检全部死分支与循环体 |
| 11 | 双向分支汇合（同型、异型 `Any`、发散 `return`、`void` 与明确目标 `?u32`） | 发散分支不拖宽正常结果，`void` 不被忽略，目标向下引导注入而非任意强转 |
| 12 | 嵌套可选 `??T` 注入与错误行嵌入 | `?T` 进入 `??T` 保留整体不拍平；`!E1 T` 进入 `!E2 T` 走独立行嵌入与重映射 |

### 增量编译与冻结边界约束

在支持增量编译（FCU）的架构下，处理延迟域与渐进类型描述必须遵守两条不可逾越的工程边界：

1. **绝不冻结活动求解器状态**：定义端遇到未决 `defer` 或无约束泛型转发时，只能把**静态不可变的描述与可恢复源码锚点**写入中间产物；任何带有活动推断元变量、挂起等待者或未提交候选事务的瞬态求解器对象都严禁冻结进共享语义池。
2. **复用已准备输入而不重放副作用**：调用端为推断声明参数而提前准备好的 `comptime` 值、符号与已检查实参表达式，必须通过结构化的调用准备记录直接传递给最终实例化与代码生成阶段，确保编译期供应函数与运行时实参均严格保持确定性的单次求值语义。

### 完整综合示例：后置 `Type` 参数配合 trait 约束与类型构造器默认参数

下面的综合示例同时演示了“未知 runtime 域之后的后置 `Type` 参数”、“`where T :- Source` 能力约束与关联类型投影 `T.as(Source).Item`”以及“保留范式头的类型构造器默认参数”：

```flurry
trait Source {
    assoc Item: Type;
    fn read(*self) -> Self.as(Source).Item;
}

struct ByteSource {
    value: u8,
}

impl Source for ByteSource {
    assoc Item: Type = u8;

    fn read(*self) -> u8 {
        self.value.*
    }
}

pure comptime fn Tagged<T: Type, .Other: Type = Identity(T)> -> Type {
    struct BoxedTag {
        inner: T,
    }

    BoxedTag
}

fn read_after_deferred(
    comptime flag: bool,
    unused: defer Pick(flag),
    src: *T,
) -> T.as(Source).Item
where
    T :- Source,
{
    src.read()
}

test {
    let source = ByteSource { value: 19 }
    let byte: u8 = read_after_deferred(false, 3, source.ref);
    println("read: {}", byte);
}
```

运行输出 `read: 19`。结合本例可以核验以下五条关键契约：

1. **槽位保持与类型重映射**：`unused: defer Pick(flag)` 位于 `src: *T` 之前，在定义端其域尚未形成，但后置类型参数 `T` 及其约束 `T :- Source` 依然保留原始位置与完整身份；即使局部检查跳过未知 runtime 域，类型引用与 trait 契约也同步重映射，不破坏 `T` 的语义身份。
2. **定义端依赖声明证据**：`src.read()` 在定义端依据 `T :- Source` 唯一锁定来源为 `Source.read`，返回类型投影为 `T.as(Source).Item`；调用端以 `ByteSource` 实例化后，该关联类型视图解析为 `u8`，绝不与其他 `Source` 实例的关联类型混并。
3. **构造器默认参数的作用域卫生与范式头保留**：当实例化 `Tagged<u8>` 时，默认参数 `.Other: Type = Identity(T)` 中的自由名 `Identity` 按 `Tagged` 的声明位置解析，而代入的 `T = u8` 保留调用者作用域；求值默认参数不会展开 `Tagged` 自身的 normal-form 头，也不会因为另一构造器恰好返回相同结构就与之判等。
4. **嵌套默认依赖继续携带环境**：若后续再增加 `.Third: Type = Identity(Other)`，每一层默认参数都沿同一词法/调用双作用域链传递环境并消耗受控 elaboration 预算，绝不静默跳过求值或制造依赖环。
5. **运行时零开销交付**：完成实例化后，`read_after_deferred` 的具体实例直接接收 `(unused: u8, src: *ByteSource) -> u8`，全部 `comptime` 配置、`Type` 参数与关联类型投影均在编译期消去。
