# Trait 与 implementation

**语言：** [English](../../../../docs/traits/index.md) · 简体中文

## Intro

Trait 是 Flurry 的名义接口抽象机制，吸收了 Haskell 类型类与 Rust trait 的设计经验，并进一步与 Flurry 的编译期求值、归一化类型系统、运行时依赖类型和资源契约融为一体。与依赖“对象恰好拥有同名方法”的结构化类型匹配（duck typing）不同，名义接口要求实现者显式声明“某个类型兑现了某个接口”。这种显式归属让编译器在泛型定义端就能独立验证接口契约，而无需等到某个具体调用点实例化后才暴露不兼容错误。

在工程实践中，泛型函数往往只需要操作参数提供的某一组能力（例如读取传感器数值、格式化输出或分配内存），而不应耦合到参数的具体数据表示。Trait 负责把这种能力要求写成具名、可检查、可组合的接口契约；implementation（`impl`）则负责声明某个具体类型或类型族如何兑现该接口，并把对应的关联项、方法实现与必要依赖交付给编译器。

对于熟悉 C 语言的开发者，可以先将 trait 理解为一组带有唯一身份和严格契约的操作集合，但它与 C 中手写“结构体 + 函数指针表”的常见模式有本质区别：在 Flurry 中，使用接口并不意味着每个对象都必须在运行时携带一张函数指针表。当主体类型与接口实现在编译期已经确定时，编译器直接把接口调用解析为静态直接调用，不产生逐对象分派开销；只有当程序确实需要在运行时擦除具体类型、处理异构集合或跨越插件边界时，才通过显式的动态接口（`dyn Trait`）承载运行时分派信息与必要环境。

## 语法

~~~text
trait_def -> (pure comptime)? trait id (:- expr)? clauses? { (assoc_decl | definition | statement)* }
impl_trait_def -> comptime? impl expr for expr clauses? { (assoc_decl | definition | statement)* }
impl_def -> comptime? impl expr clauses? { (definition | statement)* }
derive_def -> comptime? derive (':' id)? expr (',' expr)* ','? for expr clauses?
trait_bound_decl_clause -> id :- expr
type_cast -> expr.as(expr)
dyn_cast -> expr.dyn(expr)
~~~

`expr`、参数与子句沿用[全局语法](../../../../docs/grammar/syntax)（更完整的修饰符组合，如 `unsafe`、`final`、负实现 `not` 及具名实现 `impl:name` / `impl use`，详见对应分章）。各核心语法形式在接口体系中的职责如下：

| 产生式 | 语法角色 | 典型写法与边界 |
|---|---|---|
| `trait_def` | 声明名义接口 | `trait Reading { ... }`、`pure comptime trait ComptimeEq { ... }`；父接口写在 `:-` 右侧，参数与约束写在 `where` 子句中 |
| `impl_trait_def` | 为主体类型兑现接口 | `impl Reading for Gauge { ... }`；`comptime impl` 用于兑现 comptime phase |
| `impl_def` | 为类型声明固有实现 | `impl Gauge { ... }`；不引入外部接口身份，归属主体名义类型的定义包 |
| `derive_def` | 通过策略派生实现 | `derive Copy, Eq for Point;` 或 `derive FormatLabel<.json>.use(json_label) for Record;` |
| `trait_bound_decl_clause` | 声明并约束泛型参数 | `where T :- Reading` 或 `where T :- Reading + Named` |
| `type_cast` | 显式指定接口视角或关联项来源 | `value.as(Reading)`、`Self.as(SampleSource).Element` |
| `dyn_cast` | 构造动态接口视图或封装 | `gauge.ref.dyn(Reading)`，隐藏具体类型并保留合法分派入口与环境 |

`where T :- Reading` 声明类型参数 `T` 并要求它必须提供 `Reading` 实现；`value.as(Reading)` 明确选择成员或关联项的接口来源，避免不同接口提供同名方法时产生歧义。

父 trait 与 trait bound 都允许使用 `+` 组合多个正向接口要求，形如 `A + B + C`，例如 `trait Report :- Reading + Named` 和 `where T :- Reading + Named`。这里每一项都可以是带完整实参的 trait 表达式，而不仅限于单个标识符。否定要求不能放进这两处的正向能力组合，必须写在 `where` 子句的 `requires` 命题中，例如 `requires not (T :- Disabled)`。这一划分明确区分了“为作用域引入正向能力证据”与“向类型命题求解器提交排除条件”两类不同的语义义务。

## 正式定义

### 三个对象

阅读和实现 Flurry 的 trait 系统时，必须严格区分以下三个语义对象，不能把它们混为一谈：

| 对象 | 例子 | 含义与唯一性决定因素 |
|---|---|---|
| Trait 声明 | `Reading`、`Encode` | 接口的声明身份（定义包 + 声明项）、参数签名、父接口关系与成员契约 |
| 完整接口实例 | `Reading`、`Encode<.json>` | Trait 声明身份及其全部已确定的语义实参（包括类型实参与值实参） |
| Implementation 实例 | `Reading for Gauge`、`Encode<.json> for Record` | 某归一化主体类型兑现指定完整接口实例的实现声明、参数替换与关联项映射 |

这三层对象之间的边界决定了若干关键规范性质：

1. **名义身份隔离**：两个 trait 声明即使成员名称、签名和契约完全一致，也不因此成为同一个接口。为 `Gauge` 实现 `ReadingA` 绝不自动满足对 `ReadingB` 的要求。
2. **参数区分接口实例**：同一个参数化 trait 声明在传入不同语义实参时构成不同的完整接口实例。例如 `Encode<.json>` 与 `Encode<.cbor>` 是两个独立的完整接口实例，同一类型可以同时为两者提供互不冲突的实现。
3. **实现适用不等于依赖已交付**：一次实现查询确定的是“哪一条 `impl` 声明适用以及其参数替换是什么”，这并不自动意味着该实现在运行时所需的一切依赖对象（例如特定 allocator 或句柄环境）都已在调用点就绪。编译器先通过实现查询固定声明与替换，随后再依据[替换与依赖交付](../type/substitution-inference.md)的规则从显式输入和作用域环境中建立依赖取得计划。
4. **阶段正交性**：同一个完整接口实例可以在 runtime phase 与 comptime phase 分别拥有对应的实现成员；两相之间的选择与一致性边界由[Trait 两相](../comptime/the-comptime-phases-of-traits.md)统一规定。

### 阅读路线

本组文档按从声明契约、静态解析到动态封装与语言协议的顺序组织。下表列出各项核心问题及其规范所在章节：

| 问题 | 章节 |
|---|---|
| 怎样声明接口、关联项、默认方法和父接口要求？ | [接口声明与契约](declarations.md) |
| 多份实现怎样检索和选择？ | [实现选择与结构索引](implementation-resolution.md) |
| 哪个包可以添加实现，哪些重叠会冲突？ | [包归属与一致性](coherence.md) |
| 实现依赖运行时对象时怎样绑定和传递？ | [替换与依赖交付](../type/substitution-inference.md) |
| 成员怎样选择来源和适配接收者？ | [成员投影](../type/member-projection.md)、[接收者适配](../type/receiver-adaptation.md) |
| Trait 两相、pure comptime trait 与同名方法的阶段优先级是什么？ | [Trait 两相](../comptime/the-comptime-phases-of-traits.md) |
| 怎样定义、指定和检查派生策略？ | [派生与策略](derivation.md) |
| 怎样隐藏具体类型并保留可调用接口？ | [动态接口](dynamic-interfaces.md) |
| 运算、字面量和 handler 怎样使用 trait？ | [语法协议与能力入口](protocols.md) |

从系统架构视角，这七章可以归纳为四个逻辑层：

1. **契约与边界层**：[接口声明与契约](declarations.md)定义 trait、关联项、默认方法、父接口合取、`unsafe trait` 不变量与行为替换边界。
2. **解析与全局一致性层**：[实现选择与结构索引](implementation-resolution.md)与[包归属与一致性](coherence.md)共同规定候选检索、统一深度结构精度、特化隔离、孤儿归属与负实现一致性。
3. **构造与复用层**：[派生与策略](derivation.md)规定编译期策略如何为类型生成受普通一致性检查约束的实现。
4. **运行时分派与语言入口层**：[动态接口](dynamic-interfaces.md)规定类型擦除后的调用表示与环境交付；[语法协议与能力入口](protocols.md)将运算符、字面量后缀、解引用与错误/效应 handler 统一接入 trait 解析管线。

### 调用保证

Trait 系统的核心不变量是**可替换性（substitutability）与来源稳定性（source stability）**，具体分解为以下四条规范：

1. **接口契约兑现**：只要调用者满足 trait 声明所规定的全部前提条件、参数契约与效应/错误处理义务，就应当能够合法调用该接口的任意成员。具体实现不得擅自增加接口未要求调用者提供的前提条件、额外的错误分支或未声明的代数效应处理要求，也不得削弱接口承诺的结果保证、纯度或安全边界。若实现体内部需要额外依赖（例如辅助状态或分配器），该依赖必须要么在实现内部合法封闭，要么通过接口签名已经表达的环境关系合法取得。
2. **成员来源在定义端固定**：当泛型函数体在定义端完成类型检查时，每次方法调用或关联项投影所绑定的 trait 来源即被永久固定。后续单态化或实例化阶段只负责为该已固定来源查明具体实现、代入关联项并验证具体约束，绝不重新搜索作用域并改选另一个恰好同名且签名碰巧兼容的接口。这确保泛型代码的行为不会因为调用点或下游包新增了无关的同名 trait 而发生静默劫持。
3. **结构精度不跨接口竞争**：[实现选择与结构索引](implementation-resolution.md)中定义的结构精度排序，只在同一完整接口实例的候选实现集合内部决定胜者。当一个类型同时实现了两个不同 trait 且两者都声明了同名方法时，即便其中一个实现头写得更具体（例如针对具体类型而非泛型参数），也不能按结构精度替调用者选出赢家；调用者必须通过 `.as(TraitExpr)` 显式消歧。
4. **未限定 comptime 成员查找的阶段优先级**：在 comptime 上下文中进行未限定的成员查找时，存在一条独立的声明级阶段规则：优先考察 `pure comptime trait` 提供的合法实现来源，且仅当该层内来源唯一时才选定；仅当该优先层既无合法来源也无未决竞争者时，再回退考察普通 trait 的合法来源。这条规则属于跨阶段分层，不改变显式 `.as(...)` 接口查询的语义，也不允许在同层的两个不同 trait 之间按结构精度裁决胜者。完整细则见[Trait 两相](../comptime/the-comptime-phases-of-traits.md)。

## 常见示例

### 基础静态分派

两个具体设备类型各自兑现同一读取接口，泛型调用方仅依赖 `Reading` 契约，不感知具体实现细节：

~~~flurry
trait Reading {
    fn read(*self) -> u32;
}

struct Gauge {
    value: u32,
}

struct FixedReading {}

impl Reading for Gauge {
    fn read(*self) -> u32 {
        self.value.*
    }
}

impl Reading for FixedReading {
    fn read(*self) -> u32 {
        100
    }
}

fn show_reading(value: *T)
where T :- Reading
{
    println("reading: {}", value.read());
}

test {
    let gauge = Gauge { value: 27 }
    let fixed = FixedReading {}
    show_reading(gauge.ref);
    show_reading(fixed.ref);
}
~~~

程序输出 `reading: 27` 与 `reading: 100`。`show_reading` 的函数体完全在定义端依据 `Reading` 契约完成检查；实例化时，编译器分别为 `Gauge` 与 `FixedReading` 绑定对应的静态实现入口。整个调用链路直接指向具体方法，无需把设备转换成动态接口，也不要求 `Gauge` 或 `FixedReading` 在内存中保留虚函数表指针。

### 同名接口的显式来源消歧

当同一个类型实现了多个包含同名方法的 trait 时，成员名称本身不足以证明调用者意图使用哪一份契约。此时必须通过 `.as(TraitExpr)` 明确固定来源：

~~~flurry
-- 接续上例的 Reading 与 Gauge 声明。
trait RawSensor {
    fn read(*self) -> u32;
}

impl RawSensor for Gauge {
    fn read(*self) -> u32 {
        self.value.* * 10
    }
}

test {
    let gauge = Gauge { value: 27 }
    let scaled = gauge.as(RawSensor).read();
    let plain = gauge.as(Reading).read();
    println("plain={} scaled={}", plain, scaled);
}
~~~

输出 `plain=27 scaled=270`。虽然 `Reading.read` 与 `RawSensor.read` 的方法名与签名完全相同，但它们代表两份独立的名义契约。若在上述作用域中直接写 `gauge.read()` 而不加限定，编译器将拒绝该调用并报告成员来源歧义：

~~~flurry
-- 拒绝：Reading 与 RawSensor 同层竞争 read，不按导入顺序或结构精度裁决。
fn ambiguous_read(gauge: *Gauge) -> u32 {
    gauge.read()
}
~~~

### 正向能力合取与否定约束

多个正向接口要求通过 `+` 直接组合在父 trait 或 `where` 约束中，否定约束则写在 `requires` 子句中：

~~~flurry
-- 接续上例的 Reading 声明。
trait Named {
    fn name(*self) -> str;
}

trait Disabled {}

trait Report :- Reading + Named {
    fn format_line(*self) -> str {
        self.as(Named).name()
    }
}

fn emit_enabled(item: *T)
where T :- Reading + Named,
    requires not (T :- Disabled)
{
    println("{}: {}", item.as(Named).name(), item.as(Reading).read());
}
~~~

`emit_enabled` 要求调用方同时提供 `T :- Reading`、`T :- Named` 两项正向实现证据，以及 `not (T :- Disabled)` 的合法否定证明（其引入规则见[接口声明与契约](declarations.md#父接口与契约替换)）。

### 拒绝：在定义端访问接口未承诺的成员

因为泛型函数在定义端按 trait 契约独立检查，以下写法即使所有已知调用点都传入 `Gauge` 也会被立即拒绝：

~~~flurry
-- 拒绝：Reading 未承诺存在 value 字段，泛型定义端不能绕过接口访问具体结构。
fn leak_field(item: *T) -> u32
where T :- Reading
{
    item.value.*
}
~~~

### 参数化接口与完整接口实例

同一个 trait 声明在传入不同的编译期实参时构成彼此独立的完整接口实例。下例中 `Encode<.json>` 与 `Encode<.text>` 为同一结构体提供两份互不冲突的实现：

~~~flurry
trait Encode
where format: Symbol
{
    fn encode(*self) -> str;
}

struct Metric {
    value: u32,
}

impl Encode<.json> for Metric {
    fn encode(*self) -> str {
        "{\"value\":27}"
    }
}

impl Encode<.text> for Metric {
    fn encode(*self) -> str {
        "value=27"
    }
}

test {
    let m = Metric { value: 27 }
    println("{}", m.as(Encode<.json>).encode());
    println("{}", m.as(Encode<.text>).encode());
}
~~~

此处两份实现共享同一个 trait 声明 `Encode`，但各自对应的完整接口实例不同，因此不会产生一致性冲突；调用端通过完整接口实参（或简写 `m.encode<.json>()`，详见[语法协议与能力入口](protocols.md)）明确锁定目标实例。

### 静态分派与动态接口的选择边界

在架构设计中，何时使用静态泛型约束（`where T :- Trait`）、何时使用动态接口（`dyn Trait`），取决于调用点在编译期能否唯一确定具体主体类型：

| 维度 | 静态分派（`where T :- Trait`） | 动态接口（`*dyn Trait` / 拥有型容器） |
|---|---|---|
| 实现解析时机 | 编译期单态化或静态解析确定唯一入口 | 封装构造时刻锁定实现证据与分派表 |
| 对象内存开销 | 无逐对象虚表指针；零大小类型证据完全消去 | 借用视图 `*dyn Trait` 固定占 2 个 `usize` |
| 环境依赖承载 | 随替换与依赖交付计划在调用点静态传入 | 非空环境推导为 `%c *dyn Trait` 随对象一同交付 |
| `Self` 返回与参数 | 直接按具体主体类型展开，无额外限制 | 返回 `Self` 需显式存储并再封闭；`Self` 参数要求同一隐藏身份证明 |
| 优化空间 | 直接内联与过程间优化 | 仅当编译器证明具体入口唯一时允许去虚化 |

## 与 Rust / Zig / C / C++ 的关键差异

下表客观对照 Flurry 的 trait/implementation 体系与常见系统语言的对应机制：

| 语言 | 对应机制与设计差异 |
|---|---|
| Rust | `trait`/`impl` 是最直接的对应物；Flurry 在此基础上支持携带运行时依赖的实现、基于归一化类型结构的统一深度结构精度选择，以及同 trait 两相 / `pure comptime trait` 分层。[Rust trait](https://doc.rust-lang.org/reference/items/traits.html) |
| Zig | 通过 `comptime` 参数与声明检查组织泛型接口，不设独立的名义 trait 实现注册与全局一致性体系；Flurry 采用名义接口，在泛型定义端即可完成契约验证。[Zig comptime](https://ziglang.org/documentation/master/#comptime) |
| C | 无内建名义接口机制；通常通过结构体携带函数指针表与显式上下文指针表达运行时多态，静态分派由开发者手动组织。Flurry 将静态分派与动态接口统一在同一名义契约模型下。[C11 草案 §6.7.6.3](https://www.open-std.org/jtc1/sc22/wg14/www/docs/n1570.pdf) |
| C++ | 使用 concepts 约束模板参数、模板特化组织静态分派、继承与虚函数组织动态多态；Flurry 将接口契约与数据类型定义分离，通过独立的 `impl` 声明兑现名义接口，并由统一深度精度与包归属规则管理多实现协作。[C++ constraints](https://eel.is/c++draft/temp.constr)、[virtual](https://eel.is/c++draft/class.virtual) |

## 运行时实现设计引导

一次通过类型与契约检查的接口调用，在运行时视角下至少需要三类信息：实际可执行的入口地址、完成适配后的接收者值（或指针），以及该方法所依赖的运行时环境。围绕这三类信息，运行时与代码生成需遵守以下边界：

1. **静态直接调用与零成本事实**：当实现声明、泛型实参与关联项均已在编译期确定时，方法调用直接降码为普通静态函数调用。仅服务于静态检查的证据——如零大小实现见证、关联类型、`requires` 类型命题证明——在最终运行时布局中不必占据任何字节。
2. **动态分派的显式承载**：当具体主体类型被擦除为 `dyn Trait` 时，动态接口封装必须连同主体数据一起交付合法的分派入口表、必要的清理入口以及实现依赖的环境，详见[动态接口](dynamic-interfaces.md)。
3. **无逐对象 vtable 不等于无依赖参数**：Flurry 不强制为每个实现 trait 的对象附带虚表指针，但这并不意味着所有静态 trait 调用都只接收 `self` 与显式实参。如果所选实现本身携带运行时依赖（例如依赖某个具身份的 `allocator` 或共享存储句柄），该依赖必须按照替换与环境交付计划在使用点可取得，并在需要时作为隐藏环境参数传入被调入口。

## 编译器实现引导

无论调用来源于普通方法投影、显式 `.as(TraitExpr)` 视角、动态封装还是语法协议，编译器中的接口使用都沿同一条六步检查管线传递语义证据：

1. **解析声明与完整接口实例**：解析目标 trait 声明及其全部显式与待推断语义实参，确定归一化主体形态与本次查询所需的执行阶段（runtime phase 或 comptime phase）。
2. **检索合法实现世界中的候选**：在当前可见依赖图与静态作用域构成的合法实现世界中，通过[结构索引](implementation-resolution.md)检索所有可能匹配的候选实现，完整保留每个候选的归一化主体头、开放参数与 `requires` 义务。
3. **隔离推断并按结构精度裁决**：为每个候选建立独立的推断回退点，检查主体用户实现资格与类型命题要求，将候选分为“已适用 / 已排除 / 未决”三类，按结构精度从高到低裁决唯一胜者，并严谨处理未决阻塞与同精度冲突。
4. **校验关联项、默认成员与接口契约**：代入选定实现的 `Self`、接口实参与关联项映射，补齐未覆盖的默认成员，验证签名、安全边界、纯度、错误行、效应行以及前置/后置契约均合法兑现接口要求。
5. **固定来源、替换与环境交付计划**：将选定的接口来源、实现身份与参数替换固化到已检查 IR 中，并为实现所需的全部运行时依赖生成环境取得与验证计划。
6. **执行接收者适配与资源校验并降码**：按[接收者适配](../type/receiver-adaptation.md)规则检查解引用/取址与移动/借用权限，确认调用点与退出路径上的资源有效性及清理责任，最后降码为静态直接调用或动态分派指令。

在整个管线中，实现证据必须作为结构化语义记录保留以下五项内容，并分别服务于不同的下游编译阶段：

| 证据字段 | 保存内容 | 主要下游消费者 |
|---|---|---|
| 声明身份 | 选定 `impl` 声明的稳定全局标识 | 一致性校验、增量缓存失效与诊断溯源 |
| 完整接口实例 | 含全部已解实参的归一化 trait 实例 | 关联项投影、方法来源固定与动态分派表构造 |
| 参数替换 | 实现头量化参数到当前查询上下文的映射 | 默认方法实例化、关联值初始化与泛型单态化 |
| 要求依据 | 父接口证据、否定证明及子句类型命题见证 | 证据重放、特化可覆盖性隔离与跨包校验 |
| 环境关系 | 运行时依赖绑定来源、闭包限定与可达性约束 | 环境参数传递、动态接口 `%c *dyn Trait` 推导与自动 `Drop` |

仅返回一个表示“是否实现了该 trait”的布尔值，无法支撑关联项投影、默认方法体实例化、动态接口重封装、特化摘要隔离或自动 `Drop` 清理；前端与中间表示不得将实现证据退化为布尔标志。
