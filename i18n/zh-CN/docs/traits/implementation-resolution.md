# 实现选择与结构索引

**语言：** [English](../../../../docs/traits/implementation-resolution.md) · 简体中文

## Intro

当同一个接口在同一实现世界中存在多份可能适用的 implementation 时，语言必须提供一套完全确定、与书写顺序无关的选择规则。Flurry 采用**结构精度（structural precision）**作为唯一优先级依据：实现头中暴露出的归一化类型结构越具体，优先级越高。这种排序完全由类型结构本身决定，不依赖声明在源码中的先后位置、模块导入顺序或额外的权重注解。

借助结构精度，作者既可以为整个泛型类型族（如 `Sample<T>`）编写通用实现，也可以为其中某种具体形态（如 `Sample<i32>`）提供更精确的特化实现。在这一模型中，**类型结构**与**逻辑要求**职责分明：已暴露的归一化类型结构负责决定候选优先级，而 `where` / `requires` 约束只负责判定某个候选是否适用。

因此，更长、更严格的 `requires` 子句不会提高实现的优先级；同样，编译器先找到一个已经满足条件的通用实现，也绝不意味着它可以跳过那些尚未被排除的更高精度候选。

## 语法

~~~text
impl_trait_def -> comptime? unsafe? final? impl not? expr for expr clauses? { (assoc_decl | definition | statement)* }
impl_def -> comptime? impl expr clauses? { (definition | statement)* }
requires_clause -> requires expr
normal_form_head_application -> expr<argument*>
~~~

## 正式定义

### 匹配与适用性

一次实现查询由四要素组成：**归一化主体类型**、**完整 trait 实例**（允许含待求解推断变量）、**所需 phase**（runtime 或 comptime）以及**合法实现世界**。查询按两步检验每个候选：首先将候选的实现头与查询主体的已知归一化形态进行结构匹配，随后在匹配出的替换下检查参数关系、`requires` 约束以及父接口义务。

在匹配过程中，必须区分两类变量的刚性：
- **定义端量化参数（刚性）**：外层泛型定义所引入的类型或值参数在定义端检查时保持刚性，查询绝不能为了凑合某个实现而擅自把泛型参数 `T` 绑定成 `i32`。
- **本次查询推断变量（可求解）**：当前查询在调用点或接口实参位置新建的元变量允许通过匹配与约束求解获得赋值，但每个候选的试探性赋值必须彼此隔离。

匹配过程严格遵守以下四条边界规则：

1. **仅观察合法归一化形态与已证明关系**：普通类型工厂函数按其实际求值后的结果类型参与匹配，绝不会因为源码中出现了某个函数名，就把普通工厂当成可逆、单射的数据构造子来反推参数。
2. **不展开范式头**：在 normal-form 主体（例如由 `pure comptime fn Head<...> -> Type` 构造的类型）上查询方法时，不要求先证明或展开其底层存储结构。即使尚未取得该类型的结构视图，编译器仍以原有的范式头及其参数直接查询适用实现，并检验该实现的适用性；既不能把未知视图当作类型相等，也不能偷偷展开函数体来继承其返回类型的成员。这条规则对静态方法与按值接收者均成立。只有当操作本身确实需要字段偏移布局、原始指针读写或特定资源权限时，才要求另行提供对应的证明。
3. **范式头固有实现的归属边界**：normal-form 类型的固有 `impl` 归该范式头的声明包所有——例如 `meta` 包可以声明 `impl List<T> where T`。将本地类型作为参数传入外部包声明的范式头，不授予为该外部范式头添加固有实现的权限，也不能借展开工厂函数体来窃取返回类型的固有成员。
4. **主体用户实现资格**：候选的适用性首先受[接口声明](declarations.md#身份与参数)规定的用户实现主体范围约束。若替换后的最终主体属于禁止用户实现的类型（如闭包类型、CMTT 类型或嵌入层类型），该用户候选立即被排除；若主体仍为未知泛型参数，则保留资格义务，绝不能凭一份通配实现 `impl Tr for T where T` 就无条件宣称所有类型都具备该接口。语言为特殊类型内建的能力由各自专门规则处理，不经由被禁止的用户实现绕行。

基于上述检查，每个候选在查询中恰好落入三种适用性状态之一：

| 适用性状态 | 语义含义 | 对后续裁决的影响 |
|---|---|---|
| 已适用（applicable） | 头匹配成功、主体资格成立且全部要求均已证明为真 | 进入当前精度层的竞争集合 |
| 已排除（excluded） | 头不匹配、主体禁止用户实现，或至少一项要求已被证明为假 | 退出竞争，不再阻挡低精度候选 |
| 仍未决（pending） | 存在尚未确定值的参数或尚未完成证明的要求 | 阻挡同精度及所有更低精度候选的最终提交 |

需要强调：**没有找到某个要求的证明，绝不等于证明该要求为假**。此外，对于头部或成员携带开放运行时依赖的实现，查询判定“已适用”后，仍必须完成[替换与依赖交付](../type/substitution-inference.md)中的环境绑定，才能用于实际调用。

### 结构精度

结构精度定义在 **normalized 类型 IR 的统一深度分解（uniform-depth decomposition）** 之上。每次将分解深度加 1，都同时展开当前层所有尚未到达具体叶子的复合结构节点，而已经到达的具体叶子（具体名义类型、具体常量值等）保持不变。实现头中出现的未知量化参数会截断整棵结构树能够统一展开到的最大深度。

下面使用元符号 `◇` 表示分析阶段的通配槽（它不是源语言中的 `Any` 类型），展示若干典型实现头的结构键与精度值：

~~~text
实现头                         结构键                         精度
T                              ◇                              0
Box<T>                         Box<◇>                         1
Box<Pair<T, U>>                 Box<Pair<◇, ◇>>                 2
Box<Pair<i32, u32>>             Box<Pair<i32, u32>>             3
Pair<Box<T>, U>                 Pair<◇, ◇>                     1
Pair<Box<T>, i32>               Pair<Box<◇>, i32>               2
~~~

从表中可以清晰看到统一深度精度的核心性质：
- **声明身份与参数位置保真**：`Box`、`Pair` 等构造子在结构键中保留其真实声明身份与参数位序，具体值叶子（例如 `true`、`4`、`.json`）同样按其合法语义身份保留。
- **最浅未知槽封顶**：比较最后两行——`Pair<Box<T>, U>` 的第二个参数 `U` 在深度 1 即遇到未知槽，因此整棵头的统一深度精度被限制为 1（结构键为 `Pair<◇, ◇>`），左分支更深的 `Box<T>` 不能越过右分支的未知槽单独拉高整棵头的精度；而当右分支固定为具体叶子 `i32` 时，`Pair<Box<T>, i32>` 直到深度 2 才遇到未知参数 `T`，因而取得精度 2（结构键为 `Pair<Box<◇>, i32>`）。
- **逻辑附加条件不改变结构精度**：重复出现的类型变量、逻辑精化类型（`refines`）以及额外的 `where` / `requires` trait 约束均不增加结构精度。因此 `Pair<T, T>` 与 `Pair<T, U>` 具有完全相同的结构键 `Pair<◇, ◇>` 与精度 1；前者多出的等式约束 `A == B` 只影响适用性，不赋予它高于后者的优先级。

下表进一步扩展了常见头形态的结构键、精度值以及是否影响优先级的判定对照：

| 实现头与约束 | 结构键 | 精度 | 说明 |
|---|---|---|---|
| `T`（无约束或带 `T :- Eq`） | `◇` | 0 | 附加 trait bound 不提高结构精度 |
| `refines { x > 0 } i32` | `i32` | 1 | 逻辑精化属于适用性条件，不额外增加精度层数 |
| `Pair<T, T>` 与 `Pair<A, B>` | `Pair<◇, ◇>` | 1 | 重复变量引入 `A == B` 适用性等式，两者同精度 |
| `Pair<Box<T>, U>` | `Pair<◇, ◇>` | 1 | 右分支深度 1 遇到未知 `U`，整棵头精度被封顶为 1 |
| `Pair<Box<T>, i32>` | `Pair<Box<◇>, i32>` | 2 | 右分支为具体叶子 `i32`，可统一展开到深度 2 |
| `Pair<Box<i32>, i32>` | `Pair<Box<i32>, i32>` | 3 | 全封闭具体头，最大叶子距离为 2，故精度为 `2 + 1 = 3` |
| `OpaqueHead<i32>`（不透明范式头） | `OpaqueHead<i32>` | 2 | 保留范式头身份，不展开其函数体内部结构 |

### 选择与冲突

对同一个归一化主体与同一个完整接口实例，实现选择遵循三条严格裁决规则：

1. **最高精度胜出与同精度冲突**：在全部已适用候选中，选择结构精度严格最高者。若同一精度层存在两份或更多独立实现，只要它们在当前实现世界中存在共同适用的合法实例，即构成冲突并拒绝；反之，若两份实现虽落入同一结构键桶，但其完整实现头在深层结构上彼此互斥（例如 `Pair<Box<T>, U>` 与 `Pair<Vec<T>, U>` 同属 `Pair<◇, ◇>` 桶，但 `Box` 与 `Vec` 是不同名义构造子），则共同适用域为空，可以合法共存。
2. **未决阻塞低层提交**：只要存在任意一个结构精度**高于**当前已适用候选的候选仍处于“未决”状态，编译器就绝不能提交当前的低精度候选；同样，当前精度层中的所有其他候选也必须全部被明确排除或完成冲突判定后，才能提交唯一胜者。关于 `ordinary` 与 `loose` 检查阶段对未决选择的延迟边界，沿用[归一化与实例化](../comptime/normalization-and-instantiation.md)的规定：允许在泛型定义端延迟，但绝不允许最终交付的代码留下未决的实现选择。
3. **接口实参推断隔离**：当查询的完整接口实例本身仍包含未决的推断变量（例如根据上下文推断 `Add<.Rhs = ?R>` 或 `LiteralInto<.px, ?R>` 的目标参数）时，必须把各个候选针对接口实参的替换分开在独立分支中求解。不同完整接口实例之间的推断歧义属于“调用上下文无法唯一确定目标接口”，它与“同一完整接口实例内部发生实现冲突”是两类截然不同的诊断；编译器绝不能让第一个试探候选永久锁死接口实参，从而错误地把其他合法解排除在外。

下表以决策矩阵形式精确刻画“按精度从高到低逐层扫描”时的每一种状态转移结果：

| 更高精度层状态 | 当前精度层“已适用”数 | 当前精度层“未决”数 | 裁决动作 |
|---|---|---|---|
| 存在至少 1 个“未决”候选 | 任意 | 任意 | **阻塞提交（返回未决）**；禁止向下提交低精度候选 |
| 全部“已排除” | `>= 2` | 任意 | **立即报错（同精度冲突）**；展示共同适用实例 |
| 全部“已排除” | `1` | `>= 1` | **阻塞提交（返回未决）**；同层未决候选可能与已适用者冲突 |
| 全部“已排除” | `1` | `0` | **唯一提交该候选**；生成实现证据并终止向下扫描 |
| 全部“已排除” | `0` | `>= 1` | **阻塞提交（返回未决）**；不得跳过当前未决层去提交更低层 |
| 全部“已排除” | `0` | `0` | 继续扫描下一更低精度层；全部精度层耗尽仍无适用者则报“未实现” |

### 特化可覆盖性与摘要隔离（DR-0013 B1）

引入基于结构精度的特化后，低精度实现或通配实现（其主体尚未闭合，在下游包或后续具体实例化时仍可能被更高精度实现覆盖）面临两类经典的健全性风险：类型归约失效与优化/验证摘要失真。为此，Flurry 强制执行以下两条隔离规则（DR-0013 B1）：

1. **关联类型保持符号化**：除非该实现整体或其对应的 `assoc` 成员显式标注了 `final`（或者实现主体本身已达到最大精度、完全闭合且不可能再被进一步特化），否则在泛型定义端的 `ordinary` 归一化中，可覆盖实现的关联类型必须保持为抽象符号 `T.as(Tr).Assoc`，严禁提前归约为通配实现体中写出的右端类型。只有当具体实例化使特化选择最终提交后，才将该关联类型展开为最终选中实现的定义。如果提前把 `T.as(Tr).Assoc` 归约成通配实现的 `u32`，而下游特化为 `Sample<i32>` 覆盖成了 `bool`，泛型函数就会出现严重的跨类型伪造漏洞。
2. **禁止继承可覆盖实现体的隐式摘要**：多态调用点与跨包接口边界只能依赖 `trait` 声明本身显式承诺的契约（显式标注的 `pure`、效应行、内存效果声明与 `ensures` 结果保证），或者在单态化后依据最终提交且不可覆盖的具体特化体重新计算优化与验证摘要。编译器绝不能把低精度通配实现体“碰巧满足”的隐式纯度、`memory(none)` 或 `willreturn` 摘要泄漏给可能被特化覆盖的调用方——因为更高精度的特化实现完全合法地可以在接口允许范围内执行内存写入或非平凡循环。

### 名称来源

结构精度只在**接口来源已经固定**的前提下比较候选实现。当两个不同的 trait 都提供了同名方法时，即使其中一份实现头写得更加具体，也绝不按结构精度替调用者选出赢家；跨 trait 同名消歧始终要求显式 `.as(TraitExpr)` 视角。

对于未限定的 comptime 成员查找，编译器先依据[pure comptime 来源优先级](../comptime/the-comptime-phases-of-traits.md#同名方法的-comptime-来源优先级)确定接口来源：这是一条跨来源的阶段分层规则，先在 `pure comptime trait` 层寻找唯一来源，绝不会把较粗的 `pure comptime trait` 实现头与另一普通 trait 的较精确实现头混进同一个结构精度排序中比较。一旦接口来源通过该阶段规则固定下来，本章关于未决阻塞、缺相检查与同精度冲突的全部规则照常适用。关于接收者视角切换与自动解引用路径的次序，见[接收者适配](../type/receiver-adaptation.md)。

## 常见示例

### 类型族通配实现与更精确的特化实现

整个 `Sample<T>` 类型族提供一份默认描述实现，同时为 `Sample<i32>` 提供更高精度的特化实现：

~~~flurry
trait Describe {
    fn describe(*self) -> str;
}

struct Sample
where T
{
    value: T,
}

impl Describe for Sample<T>
where T
{
    fn describe(*self) -> str {
        "sample"
    }
}

impl Describe for Sample<i32> {
    fn describe(*self) -> str {
        "signed sample"
    }
}

test {
    let signed = Sample<i32> { value: 7 }
    let flag = Sample<bool> { value: true }
    println("{}", signed.describe());
    println("{}", flag.describe());
}
~~~

输出 `signed sample` 与 `sample`。第一份实现的结构键为 `Sample<◇>`（精度 1），第二份实现保留了具体叶子 `i32`，结构键为 `Sample<i32>`（精度 2），因此在查询 `Sample<i32>` 时后者严格胜出。两份实现均位于 `Describe` 的定义包中，包归属不构成障碍。

### `final` 关联类型与可覆盖关联类型的区别（DR-0013 B1）

下面的对比展示了何时允许在泛型定义端把关联类型提前归约：

~~~flurry
trait Payload {
    assoc Out: Type;
    fn read(*self) -> Out;
}

struct Envelope
where T
{
    data: T,
}

impl Payload for Envelope<T>
where T
{
    final assoc Out: Type = u32;
    fn read(*self) -> u32 { 0 }
}

-- 合法：Out 已标记 final，任何针对 Envelope<i32> 的更高精度特化都不允许改变 Out，
-- 因此泛型定义端可将 Envelope<T>.as(Payload).Out 安全归约为 u32。
fn read_as_u32(env: *Envelope<T>) -> u32
where T
{
    env.read()
}
~~~

若移除 `final` 关键字，则下游或同包内仍可能为 `Envelope<i32>` 提供 `assoc Out: Type = bool;` 的特化实现；此时 `Envelope<T>.as(Payload).Out` 在 `read_as_u32` 的定义端保持抽象符号，直接要求返回 `u32` 将被拒绝。

### 拒绝：重复类型变量不提高结构精度

下例独立展示因同精度重叠而被拒绝的声明对：

~~~flurry
trait Classify {
    fn classification(*self) -> u32;
}

struct Pair
where A, B
{
    first: A,
    second: B,
}

impl Classify for Pair<T, T>
where T
{
    fn classification(*self) -> u32 {
        1
    }
}

impl Classify for Pair<A, B>
where A, B
{
    fn classification(*self) -> u32 {
        2
    }
}
~~~

两份实现头均归入精度 1 的结构键 `Pair<◇, ◇>`，且共同实例 `Pair<i32, i32>` 同时满足两者。重复使用同一类型变量 `T` 只引入了 `A == B` 的适用性约束，不增加统一深度结构精度，因此两份声明不能共存。编译器诊断必须向用户展示具体共同实例（如 `Pair<i32, i32>`），而不能只笼统报告“两份实现落入同一索引桶”。

### 拒绝：额外 `requires` 约束不提高结构精度

同理，增加额外的 trait 约束也不能压过同精度的无约束实现：

~~~flurry
-- 接续上例的 Sample 声明。
trait Printable {}
trait Format {
    fn format(*self) -> str;
}

impl Format for Sample<T>
where T
{
    fn format(*self) -> str { "generic" }
}

-- 拒绝：与上一份实现同属 Sample<◇>（精度 1），额外约束 Printable 不提高优先级，
-- 对任何满足 Printable 的具体类型均产生同精度冲突。
impl Format for Sample<T>
where T :- Printable
{
    fn format(*self) -> str { "printable" }
}
~~~

### 同结构键桶内真实头互斥的合法共存

两个实现即使因为浅层未知参数而被归入同一个结构键桶，只要它们在完整实现头上的深层名义构造子互斥，共同适用实例集合为空，就可以完全合法地共存：

~~~flurry
trait TagKind {
    fn kind_name(*self) -> str;
}

struct WrapA where T { inner: T }
struct WrapB where T { inner: T }
struct Pair where L, R { left: L, right: R }

-- 两份实现因右分支均为未知参数 U，结构键同为 Pair<◇, ◇>（精度 1），
-- 但左分支的 WrapA 与 WrapB 拥有不同名义身份，共同适用域为空，故合法共存。
impl TagKind for Pair<WrapA<T>, U>
where T, U
{
    fn kind_name(*self) -> str { "wrap-a" }
}

impl TagKind for Pair<WrapB<T>, U>
where T, U
{
    fn kind_name(*self) -> str { "wrap-b" }
}

test {
    let a = Pair<WrapA<i32>, bool> { left: WrapA<i32> { inner: 1 }, right: true }
    let b = Pair<WrapB<i32>, bool> { left: WrapB<i32> { inner: 2 }, right: false }
    println("{} {}", a.kind_name(), b.kind_name());
}
~~~

输出 `wrap-a wrap-b`。一致性检查器在 `Pair<◇, ◇>` 桶内配对检查这两份声明时，由于 `WrapA<T> == WrapB<T'>` 不可满足，直接判定互斥并放行。

### 泛型定义端未决高精候选阻止提前提交

接续前文的 `Describe`、`Sample<T>` 与 `Sample<i32>`，考虑以下泛型函数：

~~~flurry
fn describe_sample(s: *Sample<T>) -> str
where T
{
    s.describe()
}
~~~

在 `describe_sample` 的定义端，`T` 是刚性量化参数。查询 `Describe for Sample<T>` 时：
- 精度 2 候选 `Sample<i32>` 的匹配结果为**未决**（`T` 未来实例化时可能是 `i32`，也可能是 `bool`）；
- 精度 1 候选 `Sample<T>` 虽然在结构上已经匹配，但因存在更高精度的未决候选，编译器在定义端**绝不能**提前将 `s.describe()` 永久绑定死到 `Sample<T>` 的 `"sample"` 实现；
- 该调用点在 `ordinary` 阶段保持“实现选择延迟到实例化”，待 `describe_sample<i32>` 实例化时选中 `"signed sample"`，待 `describe_sample<bool>` 实例化时排除 `Sample<i32>` 后再提交 `"sample"`。

### 禁止在多态边界继承可覆盖实现的隐式摘要（DR-0013 B1）

下面的对比直观说明为什么通配实现体碰巧没有副作用也不构成多态调用方的纯度依据：

~~~flurry
trait Step {
    -- 接口未声明 pure fn，因此允许特化实现执行可观察副作用。
    fn step(*self) -> u32;
}

impl Step for Sample<T>
where T
{
    -- 碰巧是无副作用的常量返回，但该通配实现可被更高精度实现覆盖。
    fn step(*self) -> u32 { 0 }
}

impl Step for Sample<i32> {
    fn step(*self) -> u32 {
        println("specialized step");
        1
    }
}
~~~

对于泛型函数 `fn run_step(s: *Sample<T>) -> u32 where T { s.step() }`，优化器与验证器在多态层面绝不能因为 `Sample<T>` 的通配体“碰巧无副作用”就推断 `run_step` 具有 `memory(none)` 或消除对 `s.step()` 的重复调用——因为当 `T = i32` 时，真正执行的是会产生输出的 `Sample<i32>` 特化体。

### 不展开范式头的方法查询与禁止主体过滤

查询 normal-form 主体的方法时，直接以范式头及其参数匹配实现，不展开工厂函数体：

~~~flurry
pure comptime fn OpaqueId<T: Type> -> Type { T }

trait Marker {
    fn mark(*self) -> u32;
}

impl Marker for OpaqueId<T>
where T
{
    fn mark(*self) -> u32 { 7 }
}
~~~

即使 `OpaqueId<u32>` 的函数体返回 `u32`，查询 `OpaqueId<u32>` 的 `Marker` 实现时仍保持 `OpaqueId<u32>` 的范式头身份，不会因为展开函数体而继承 `u32` 的固有方法或 trait 实现。同理，如果某处声明了通配实现 `impl Marker for T where T { ... }`，当查询主体是闭包类型（如 `%{x: u32} fn() -> u32`）时，因为闭包类型禁止作为用户 `impl` 的主体，该通配候选会被主体资格检查直接排除。

### 接口实参推断歧义与同实例实现冲突的区分

以下示例展示当目标接口实参本身带有待求解推断变量 `?R` 时，各候选必须在独立分支中求解，而不会把两个合法接口实例误判为实现冲突：

~~~flurry
trait Convert
where R
{
    fn convert(*self) -> R;
}

struct Token {
    raw: u32,
}

impl Convert<u32> for Token {
    fn convert(*self) -> u32 { self.raw.* }
}

impl Convert<bool> for Token {
    fn convert(*self) -> bool { self.raw.* != 0 }
}

fn use_converted(tok: *Token) -> u32 {
    -- 目标返回类型提供 R = u32，隔离试探后唯一选中 Convert<u32> for Token。
    tok.convert()
}
~~~

在上述代码中，`Convert<u32>` 与 `Convert<bool>` 是两个完全不同的完整接口实例，在实现世界中合法共存。如果在无期望类型的上下文中直接写 `let x = tok.convert();`，编译器应报告“接口实参 `R` 存在推断歧义（`u32` 与 `bool` 均可行）”，而不是错误报告实现冲突，更不能让先试探到的 `Convert<u32>` 永久锁死 `?R`。

### 含推断变量主体查询的后代键完整性

接续前文的 `Describe`、`Sample<T>` 与 `Sample<i32>`，假设某处存在尚未确定元素类型的推断变量 `?T`，并对 `Sample<?T>` 发起 `Describe` 查询：

~~~flurry
fn make_sample(v: T) -> Sample<T> where T {
    Sample<T> { value: v }
}
~~~

在 `?T` 尚未获解的中间时刻，如果结构索引只向上查询祖先键 `Sample<◇>` 与 `◇`，就会漏掉处于更细后代键 `Sample<i32>` 中的特化实现，从而在 `?T` 最终被后续约束求解为 `i32` 之前错误地过早提交了通用实现 `Sample<T>`。正因如此，规范要求含推断变量的查询必须同时检索与未知槽兼容的后代键，确保更高精度候选始终处于求解器视野内并正确阻塞提前提交。

## 与 Rust / Zig / C / C++ 的关键差异

Rust 的稳定 trait 实现体系要求彻底避免重叠实现，特化机制长期处于严格受限的实验演进中；Flurry 在语言核心规范中明确建立了统一深度结构精度偏序，并配套 `final` 与摘要隔离（DR-0013 B1）保障特化健全性。C++ 的类模板偏特化与 concepts 约束包含偏序同样提供多候选选择，但 C++ 基于约束蕴含关系的偏序并不等同于 Flurry 的统一深度结构精度。[Rust implementations](https://doc.rust-lang.org/reference/items/implementations.html)、[C++ constraints](https://eel.is/c++draft/temp.constr)

C 没有内建实现选择机制，需要显式分发函数或借助代码生成；Zig 则把类型分支逻辑直接写在 `comptime` 函数体内部。Flurry 将多实现选择收拢为语言统一、静态确定的解析规则，避免调用者在多库协作中手动拼装分派逻辑。[C11 §6.5.2.2](https://www.open-std.org/jtc1/sc22/wg14/www/docs/n1570.pdf)、[Zig comptime](https://ziglang.org/documentation/master/#comptime)

## 运行时实现设计引导

1. **静态选择零运行时枚举**：所有已在编译期完成选择的静态调用直接降码为目标实现入口，运行时绝不进行候选列表遍历或动态匹配。
2. **前提不可降级为运行时回退**：如果某份实现的 `requires` 子句属于实例化前提，它必须在对应的静态检查边界完整兑现，绝不能悄悄降码成“运行时条件不满足就尝试下一个低精度 `impl`”的动态分支。
3. **运行时内容不影响实现身份**：实现依赖的运行时对象内容可以决定方法执行的数据结果，但绝不能在运行过程中改变已选定的 implementation 身份。

## 编译器实现引导

### 建立结构键

结构索引只对已准入的归一化类型结构执行截断计算。以下伪代码给出 `cut` 与 `index_depth` 的规范定义：

~~~text
cut(term, depth):
    if depth == 0: return ◇
    if term is unresolved parameter: return ◇
    if term is concrete leaf: return term.identity
    return term.head(cut(child, depth - 1) for child in term.children)

index_depth(head):
    if head contains unresolved parameters:
        return minimum root distance of any unresolved parameter
    return maximum root distance of concrete leaves + 1
~~~

构建索引时遵守以下细节：
- 对于包含未知参数的实现头，只生成 `cut(head, index_depth(head))` 作为其最精确的统一深度键；同时完整保存原始归一化头，供后续真实匹配与冲突判定使用。
- 对于完全封闭（不含任何未知参数）的实现头，若相邻深度产生的末端键完全相同，应当去重。
- 已知但依据封装规则不可进一步展开观察的项（如不透明范式头），直接作为具有独立身份的叶子节点处理，绝不能擅自穿透展开其私有内部结构。

### 查询完整性

以具体嵌套类型 `Tuple<Vec<Tuple<i32, i32>>, i32>` 为例，其各深度层的结构键分解链如下：

~~~text
Tuple<Vec<Tuple<i32, i32>>, i32>

0  ◇
1  Tuple<◇, ◇>
2  Tuple<Vec<◇>, i32>
3  Tuple<Vec<Tuple<◇, ◇>>, i32>
4  Tuple<Vec<Tuple<i32, i32>>, i32>
~~~

注意第 2 层必须保留右分支中已经到达的较浅具体叶子 `i32`。如果错误地把右分支也抹成 `◇`，那么头为 `Tuple<Vec<T>, i32>` 的实现键将不会出现在该查询链中，直接导致漏检。

不同形态的查询采用不同的检索策略：
- **具体查询**：依次检索其 `0..=max_depth` 全部深度键以及全类型通配候选。
- **含推断变量的查询**：除检索祖先键外，还必须同时检索所有与未知槽位置兼容的更细后代键。例如查询 `Sample<?T>` 时，既要看到 `Sample<◇>`，也必须看到 `Sample<i32>`。仅检索祖先键可用于辅助发现成员，但绝不足以排除尚未确定的更高精度特化实现。
- **全类型目标与开放 trait 头**：全类型目标（精度 0 的 `◇`）不应全部塞进一个全局桶，而应按接口声明、成员名等已知维度建立二级索引；当查询的 trait 头本身仍处于开放/未知状态时，还需配合开放 trait 候选的补充索引，防止因缺少具体 trait 键而发生漏检。

索引设计必须死守**完整性不变量**：对于任意合法替换 σ，只要某份实现的真实头在 σ 下可适用于本次查询，索引返回的候选集合就必须包含该实现。索引允许出于近似而**多取**（再由后续真实匹配过滤），但绝对不允许**少取**。

### 候选检查与提交

取得候选集后，求解器按以下六步执行检查与提交：

1. **按接口实例分组与建回退点**：将候选按接口实例约束分组，为每个候选建立完全独立的推断变量回退点，避免跨候选污染。
2. **头匹配、资格检查与 PTC 提交**：执行完整头匹配并求解允许赋值的查询推断变量；检验替换后最终主体的用户实现资格；向 PTC 提交类型等式与类型命题要求。若主体资格仍无法确定，则保留资格义务，绝不将通配实现视作自动适用。
3. **记录三态结果并回退试探**：记录每个候选属于“已适用 / 已排除 / 未决”及具体原因（用于诊断与依赖追踪），随后立即回退所有未提交的试探性推断赋值。
4. **按精度降序分层裁决**：严格按照结构精度从高到低依次处理各层；只有当所有更高精度层的候选全部处于“已排除”状态时，才允许进入下一层。
5. **唯一性提交与未决阻塞**：仅当当前层存在唯一一个“已适用”候选且同层其余候选全部“已排除”时，才允许正式提交该选择；任何更高层或同层的“未决”候选都会阻塞最终提交。
6. **产出并共享实现证据**：生成包含声明身份、完整接口实例、参数替换、要求依据与环境关系的结构化实现证据；后续关联项归一化与成员调用必须共享同一份来源与替换。

验证分层必须保持清晰：内存效果、运行时可达关系与程序状态规格统一交给程序验证层检查，即使它们随类型或接口一同交付，也绝不作为类型命题混入 PTC。

#### 已绑定 `Tuple` 头的类型列表推导

对于已集中绑定为内置范式头的 `Tuple`，实现头可以从具体主体直接推导出整个类型列表参数：

~~~flurry
trait SingleBool {}
impl SingleBool for Tuple<.Es = Es>
where Es: meta.List<Type>, requires Tuple<.Es = Es> == Tuple<bool>
{}

fn only(value: T) -> T where T :- SingleBool { value }
~~~

当查询主体为 `Tuple<bool>` 时，`Es` 的候选绑定为 `[bool]`，它在类型系统中仍是一个普通的 `meta.List<Type>` 列表值参数。匹配后编译器仍必须完整验证原始 `Tuple` 类型关系、列表的声明域以及 `requires` 约束，绝不能因为成功收集了元素列表就跳过附加条件；因此 `Tuple<>` 或 `Tuple<bool, bool>` 都不满足这份实现。此项推导严格依赖已绑定的 `Tuple` 表示契约，既不会推广到任意不透明范式头，也不会把 `Tuple` 头展开成裸结构类型。

实现选择与证据重放都依赖对应的 `meta.List<Type>` 表示元数据：缺失、被撤销或重复的元数据绝不能授权列表实参，且元数据一旦变更必须使旧的实现选择缓存立即失效。同时，包归属检查完全独立于参数推导——本地类型工厂名或成功的参数推导绝不会把外部 trait 的实现权私自授予调用者。

#### 环检测与搜索预算

递归实现查询必须以“查询目标 + 替换状态”为键检测推理环。重复回到同一目标绝不是成功证明，而应按环路规则处理；持续生成新目标的深层搜索受显式步数预算控制，预算耗尽时返回“未决”或明确诊断，绝不能把搜索超限伪装成“类型未实现该接口”的否定结论。

下表区分递归实现查询中的三类终止边界：

| 搜索终止情形 | 判定状态 | 规范后果 |
|---|---|---|
| 遇到 `(目标主体, 完整接口实例, 替换状态)` 完全相同的在途祖先 | 无进展推理环 | 不能作为成功证据；停止展开并按环路规则诊断或回退 |
| 不断生成更深的新目标且触发步数/深度预算上限 | 预算耗尽 | 返回**未决**或预算诊断；严禁翻转为“未实现该 trait”的否定证明 |
| 所有子目标均以有限步骤闭合且唯一胜者确认 | 合法证明完成 | 产出完整结构化实现证据并允许下游重放 |

### 成本与缓存

为保证大规模代码库中的解析吞吐，编译器应围绕结构键与缓存失效建立以下工程约束：
- **共享子树与分层查询**：预计算结构键时采用不可变共享子树与哈希驻留，避免在每层 `cut` 时重复拷贝整棵类型树。一次具体查询只需访问 O(h) 个深度层及对应桶内的 k 个候选（具体头匹配与 PTC 求解成本另计）；含未知推断变量的查询可能需要扫描兼容后代键，最坏情况可退化为全候选检查。
- **缓存键与精确失效**：候选集合缓存与最终选择缓存依赖不同的上下文维度，下表列出了两级缓存的键组成与精确失效触发条件：

| 缓存层级 | 缓存键核心维度 | 必须触发失效的事件 |
|---|---|---|
| 候选集合缓存 | 实现世界版本、目标 trait 声明（或开放标记）、归一化主体结构键 | 新增/移除 `impl` 或 `impl use` 挂载、新增 `derive` 产物、`meta.List<Type>` 表示元数据变化 |
| 实现选择缓存 | 完整归一化接口实例、目标 phase、主体形态、上下文类型等式与 `requires` 约束、替换状态 | 上述全部事件、关联项定义变更、查询推断变量获得新赋值、特化可覆盖性状态改变 |

- **结构哈希不替代逻辑相等**：缓存查表可以使用 `Eq`/`Hash` 加速定位，但绝不能用语法或哈希相等替代类型系统定义的逻辑等式判定。

### 泛型调用者的值参数与 inherent 方法

固有（inherent）方法的实现选择同样依据调用者值参数的声明域工作。调用者处的值参数与实现头中的值参数各自拥有独立的声明身份；匹配过程建立本次查询的局部替换，并在替换后检验参数值域是否一致，而不要求两者必须指向同一个源声明。依赖类型域（值参数的域本身是类型参数 `T`）同样遵循该规则：

~~~flurry
struct Tagged where T, tag: T {}
impl Tagged<T, tag> where T, tag: T {
    fn read() -> T { tag }
}
struct Caller where U, value: U {
    pub fn forward() -> U { Tagged<U, value>.read() }
}
fn example() -> bool { Caller<bool, true>.forward() }
~~~

在此例中，`Tagged` 实现头要求的值域经替换后为 `U`，与 `Caller` 处 `value: U` 的声明域完全一致，因此匹配成功。如果缺少域证据或替换后的域不匹配，则不得选择该实现。成员名仍然先行限定固有实现候选集合；将方法作为函数值取出与直接调用它，两者保留完全相同的参数实例身份。需要明确：值域证据本身不会凭空赋予类型额外成员，也不会把固有方法变成 trait 实现。

### 由类型等式建立值域相容性

当值参数的声明域依赖类型参数时，只要当前泛型定义的类型上下文已经证明了类型等式 `T == U`，声明为 `value: U` 的值参数就可以合法传入要求 `tag: T` 的 trait 查询中：

~~~flurry
trait Read where T, tag: T { fn read() -> T; }
struct Tagged where T, tag: T {}
impl Read<T, tag> for Tagged<T, tag> where T, tag: T {
    fn read() -> T { tag }
}
struct Caller where T, U, value: U, requires T == U {
    pub fn forward() -> T { Tagged<U, value>.as(Read<T, value>).read() }
}
fn example() -> bool { Caller<bool, bool, true>.forward() }
~~~

此处被证明的是两个 `Type` 域之间的相等性（`T == U`），而值 `value` 本身仍严格保留其原有声明身份。在缺少等式证据、类型求解结果仍未确定或求解预算耗尽的情况下，编译器绝不能把两个域当作相同。在后续阶段重放匹配证据时，必须在相应上下文中重新确立该域等式；此外，值域相等绝不自动证明两个不同声明的值索引本身相等。

### 带符号字段的记录索引

当 trait 参数是编译期记录类型时，泛型定义中的记录索引允许包含尚未取得具体值的符号字段，只要每个字段各自的声明域已在定义端确定：

~~~flurry
comptime fn settings(...properties: T) -> T where T { properties }
typealias Settings = (settings {enabled: true})'type;
trait Read where mode: Settings { fn read() -> bool; }
struct Host {}
impl Read<(settings {enabled: flag})> for Host where flag: bool {
    fn read() -> bool { flag }
}
struct Caller where enabled: bool {
    pub fn forward() -> bool {
        Host.as(Read<(settings {enabled: enabled})>).read()
    }
}
fn example() -> bool {
    Caller<true>.forward() and not Caller<false>.forward()
}
~~~

除了在实现头中按字段解构外，实现也可以直接将整个记录绑定为 `mode: Settings`，再在方法体中读取 `mode.enabled`。两种写法都严格检查记录形状、字段名称与各字段的声明域，绝不会仅凭记录形状一致就误认为符号字段已经拥有具体常量值。涉及未知符号字段的重复索引关系（例如实现头两次引用同一参数）在字段值未定之前可能保持待决，而同一字段声明的重复引用则保留同一身份。

另一方面，记录中的**部分未知字段不妨碍编译器利用已经确定的冲突进行提前排除**。例如，假设两份记录的 `enabled` 字段均尚未知，但它们的另一已知标签字段分别为 `true` 与 `false`，那么编译器可以直接判定这两份记录不可能相等，从而立即排除要求“两处重复使用同一记录索引”的实现头。只有当全部差异都落在未知字段或尚未证明的 `Type` 关系上时，查询才应保持待决；同样，检查预算耗尽绝不能被当作两份记录不相等的排除证据。

下表总结了带符号字段记录索引在重复索引匹配时的四类判定结果：

| 记录索引对比情形 | 字段比较结果 | 匹配状态 |
|---|---|---|
| 两处引用同一声明参数 `enabled` 且其余已知字段一致 | 结构与声明身份完全一致 | **匹配成立** |
| 两处出现不同未知参数 `a`、`b`，其余已知字段一致 | 未知参数值可能相等也可能不等 | **保持待决（pending）** |
| 两处含未知参数 `a`、`b`，但某已知字段分别为 `true` 与 `false` | 已知字段直接冲突，整体记录必不相等 | **立即排除（excluded）** |
| 字段域或记录等式求解超过步数预算 | 求解未完成，无不相等证明 | **保持待决或诊断（绝不视为已排除）** |

以下片段直观展示“部分未知字段 + 已知标签冲突”如何立即排除重复索引候选而不阻塞求解：

~~~flurry
comptime fn cfg(...properties: T) -> T where T { properties }
typealias Cfg = (cfg { enabled: true, strict: true })'type;

trait MatchSame where a: Cfg, b: Cfg {
    fn same_tag() -> bool;
}

struct PairHost {}

impl MatchSame<m, m> for PairHost where m: Cfg {
    fn same_tag() -> bool { true }
}

-- 尽管 enabled 字段在定义端尚未知，但 strict 分别为 true 与 false，
-- 编译器立即排除 MatchSame<m, m> 候选并直接拒绝该查询，无须等待 enabled 具体化：
struct DistinctCaller where flag: bool {
    pub fn check() -> bool {
        -- 拒绝：两份记录的 strict 字段已明确冲突，不可能满足重复索引 MatchSame<m, m>。
        PairHost
            .as(MatchSame<(cfg { enabled: flag, strict: true }), (cfg { enabled: flag, strict: false })>)
            .same_tag()
    }
}
~~~

与之对照，若两份记录均写成 `strict: true`，而 `enabled` 分别取两个不同的未知参数 `a: bool` 与 `b: bool`，则当前上下文无法排除 `a == b` 也无法证明 `a == b`，因此 `MatchSame<m, m>` 必须保持**待决**而非立即排除；只有在具体实例化阶段确定 `a` 与 `b` 的值（或在定义上下文中已显式证明 `a == b`）后，才能完成最终匹配或排除。
