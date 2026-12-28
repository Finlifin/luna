# 两层类型与阶段边界

**语言：** [English](../../../../docs/type/2-level-type.md) · 简体中文

## Intro

Flurry 将程序清晰地划分为两个层次：**编译时（`comptime`）**负责计算类型、构造静态数据结构与验证契约，**运行时（`runtime`）**负责执行由这些类型约束的实际计算与内存操作。一个类型可以依赖某个运行时对象的身份（例如指出某个索引归属于哪一块存储，或某个容器绑定到哪一个分配器），但这绝不意味着编译器因此获得了“预知并读取未来内存内容”的能力。

理解两层模型的核心，是严格区分两个正交维度：

- **层次归属（Universe / 类型所属宇宙）**：一个值的类型本身属于编译时宇宙（如 `Type`、`meta.List<Type>`）、运行时宇宙，还是两阶段通用类型（如 `u32`、`bool`、`str`）？
- **执行阶段（Execution Stage / 表达式求值时机）**：当前这段表达式是在编译期求值，还是生成代码留待运行时执行？

编译时表达式可以构造并描述一段运行时程序，但“描述程序”与“运行程序”是截然不同的两件事。这种分层架构借鉴了多阶段编程（multi-stage programming）的思想：它在类型系统层面防止编译期元数据意外泄漏到运行时二进制表示中，同时防止尚未发生的运行时状态污染编译期求值，从而在保持确定性与安全性的前提下实现类型安全的代码生成与类型构造。

## 语法

与阶段划分和跨阶段描述直接相关的局部产生式如下：

~~~text
comptime_block -> comptime { (definition | statement)* }
quote_param -> quote parameter
lift_type -> lift expr
~~~

普通跨阶段值传递（例如在运行时函数中使用一个已求值的编译期 `u32` 常量）不要求统一的显式 `splice` 表达式语法，而是遵循跨阶段物化规则自动衔接。

各语法形式在两层模型中的边界如下：

| 语法形式 | 所属阶段角色 | 核心契约 |
|---|---|---|
| `comptime { ... }` | 编译时求值块 | 块内定义与语句在编译期执行，采用 `loose` normalization 检查策略 |
| `quote parameter` | 参数级跨阶段描述 | 保留传入实参的表达式描述或运行时依赖身份，不提前求值其未来运行时内容 |
| `lift expr` | 依赖域提升标注 | 在类型或子句中声明所依赖对象的运行时类型域，建立身份关联而不读取对象值 |
| `Type` / `Any` / `any` | 普通编译期值名 | 沿用普通表达式语法；`Type` 为类型宇宙，`Any` 为任意类型描述，`any` 为任意 comptime 值描述 |

上述形式的精确跨阶段操作契约（包括常量物化、quoted code 构造与拼接条件）见[跨阶段值传递](../comptime/quoting-and-splicing.md)；本篇聚焦于两层划分与类型检查、宇宙判断及义务兑现之间的关系。

## 正式定义

### 类型值与宇宙边界

`Type` 是描述所有类型值的类型，其值属于纯粹的 **comptime-only 宇宙**。`Type` 不是一个可以在运行时自动装箱、存入结构体字段或通过函数返回值跨 ABI 传递的通用运行时类型描述符（RTTI 对象）；因此，`Type` 不存在将自身隐式送入运行时的通用 proxy。

在编译时宇宙内部，类型表达式拥有完整的计算能力：

1. 类型表达式可以引用编译期常量、泛型类型参数以及具备 `Type` 域的 `comptime` 形参。
2. 类型表达式可以调用合法的编译期函数（如 `pure comptime fn` 类型工厂），按普通控制流与数据结构计算并返回新的 `Type` 值。
3. 当一个类型表达式因依赖未知输入而尚未能算出最终具体类型时，编译器不必立即报错或停滞，而是可以依据该表达式的已知返回类型（如已知返回 `Type`）以及合法的结果契约（如 `ensures` 谓词或保留的 normal-form 头）继续检查后续代码。

### 描述与执行

`quote` 与 `lift` 机制解决的是“在编译期谈论尚未发生的运行时对象或代码片段”的问题。它们所保留的是**代码结构**或**运行时对象的绑定身份（identity）**，而绝不是把运行时对象此刻或未来的内存内容偷换成编译期常量。

当编译期构造的代码或静态常量需要接回运行时程序时，必须通过合法的跨阶段接入（物化或 `splice`）完成。某项产物能否被接入运行时，取决于其所属机制的显式契约与类型是否具备合法的运行时表示，不能凭“编译期里已经算出来了”就默认可交付给运行时。

下表总结了在两层模型中哪些推论是合法的，哪些推论必须禁止：

| 已有信息 | 合法的结论 | 禁止的越界推论 |
|---|---|---|
| 参数 `T` 的类型是 `Type` | `T` 是一个编译期类型值，可用于类型位置与类型比较 | 不能自动推出 `T` 固定大小、可复制、具备运行时表示或实现某个 trait |
| `T` 的结构事实已成立（如精化或模式证明） | 可以使用该事实明确许可的结构观察或操作 | 不能擅自访问未被事实覆盖的字段、方法或假定内存偏移 |
| 某个 runtime 对象具有可引用的稳定 identity | 可将该 identity 纳入类型依赖或实现环境计划 | 不能在编译期读取该对象的字段值，也不能假定其运行时地址为编译期常量 |
| 某个类型 `T` 能够描述合法的 runtime 值（如 `u32`） | `u32` 的值可以在运行时存储、传递与运算 | 不意味着 `u32` 这个 `Type` 值本身可以作为 runtime 数据字段传递 |

### 宇宙判断与执行阶段的正交性

编译器必须将**宇宙判断（类型性质）**与**执行阶段（表达式求值上下文）**作为两个独立维度分别检查，绝不混为一谈：

- **宇宙判断**回答“类型 `T` 是否允许拥有运行时存储与 ABI 表示”。例如 `Type`、`meta.List<Type>` 属于 comptime-only 类型；`u32`、`bool` 属于两阶段共享类型；裸指针 `*u32` 仅存在于 runtime 宇宙（comptime 阶段没有指针类型，详见[编译时计算](../comptime/index.md)）。
- **执行阶段**回答“当前表达式正在编译期求值，还是正在构造运行时函数体”。

两者的交集决定了诊断的精确性：例如，若对一个 comptime-only 类型（如 `Type` 本身）发起面向运行时的布局查询（如查询其运行时字节大小），编译器应当明确报告“该类型不属于运行时宇宙，布局查询前提不成立”，而**绝不能**返回一个误导性的“非固定大小（`is_not_sized`）”结果。同样，在 `comptime` 块内编写的运行时函数定义，其函数体依然处在 runtime 执行阶段，不能因为外围包裹了 `comptime { ... }` 就放行非法操作。

### 检查策略与义务兑现

两层类型系统与 [normalization 与 instantiation](../comptime/normalization-and-instantiation.md) 紧密协作，针对不同阶段采用分层的检查严格度：

| 构造语境 | 默认检查策略 | 未决义务的处理方式 | 最终交付底线 |
|---|---|---|---|
| 普通 `runtime` 函数体 | `ordinary` normalization | 所有操作必须在定义端具备明确依据（声明、约束、实现或已知结构） | 交付前必须完成全部单态化、布局核验与环境绑定 |
| `comptime fn` 与 `comptime { ... }` 块 | `loose` normalization | 允许按规则将依赖未知输入的计算与部分验证义务保留至实例化 | 实例化代入具体输入后必须全部求值并证成 |
| `comptime` 块内生成的 `runtime` 函数 | 仍按 `ordinary` 检查其主体 | 仅在外层类型参数尚未具体化时保留受控依赖，不放宽主体操作依据 | 严禁交付含有任何未兑现必要义务的运行时实例 |

实例化（instantiation）将调用点提供的具体编译期输入与稳定运行时身份代入保留的模板，继续推进之前挂起的计算与证明。无论定义端采用 `ordinary` 还是 `loose`，**交付底线完全一致**：任何进入代码生成与二进制产出的实例，其全部必要类型、布局、成员来源、阶段边界与约束义务都必须已经彻底兑现。

## 常见示例

### 类型工厂：编译时构造类型，运行时使用其值

下面的类型工厂在编译时接收一个类型参数 `T`，动态构造并返回一个保存两个同型值的结构体。调用者将工厂结果命名为普通类型别名，随后在运行时构造并使用该结构体的值：

~~~flurry
pure comptime fn PairOf(T: Type) -> Type {
    struct Pair {
        first: T,
        second: T,
    }

    Pair
}

typealias Samples = PairOf(u32);

fn show_samples(first: u32, second: u32) {
    let samples = Samples { first: first, second: second }
    println("samples: {}, {}", samples.first, samples.second);
}

test {
    show_samples(12, 18);
}
~~~

运行输出为 `samples: 12, 18`。在这个例子中，两层边界清晰可见：

- `PairOf(u32)` 在编译时求值，决定 `Samples` 的两个字段均为 `u32`；
- 传入 `show_samples` 的 `12` 与 `18` 是运行时数据，在运行时填充字段并打印；
- 运行时内存中的 `samples` 只包含两个 `u32` 字段，不需要携带 `PairOf` 工厂对象，也不存在隐藏的 `Type` 元数据槽。

### 组合编译期类型常量与类型工厂

同一个编译期类型值可以先绑定为常量、再起别名，并作为输入驱动另一个类型工厂的构造：

~~~flurry
const Word: Type = u32;
typealias Counter = Word;
typealias CounterPair = PairOf(Counter);

test {
    let counters = CounterPair { first: 3, second: 9 }
    println("counters: {}, {}", counters.first, counters.second);
}
~~~

运行输出为 `counters: 3, 9`。这里 `Word` 保存一个编译期 `Type` 常量，`Counter` 为该类型建立透明别名，`CounterPair` 则是调用纯类型工厂 `PairOf` 的编译期结果（由于 `Counter == u32`，纯调用缓存直接复用与 `Samples` 相同的语义类型）。这三种声明全部在编译期消解，没有任何一份类型描述会渗入 `counters` 的运行时内存表示。

### 跨阶段值传递与运行时依赖分离

下面展示编译期计算出的常量如何合法地物化到运行时，同时运行时数值绝不会回流污染编译期类型计算：

~~~flurry
pure comptime fn buffer_capacity(lanes: usize) -> usize {
    lanes * 4
}

fn measure_batch(count: u32) {
    const CAP: usize = buffer_capacity(2);
    println("capacity: {}, runtime count: {}", CAP, count);
}

test {
    measure_batch(5);
}
~~~

运行输出为 `capacity: 8, runtime count: 5`。`buffer_capacity(2)` 在编译期求得 `usize` 常量 `8`；由于 `usize` 属于两阶段共享类型且具备合法的运行时表示，该常量可直接物化并供运行时 `println` 使用。

### 拒绝示例 1：将 `Type` 作为运行时字段交付

以下结构体试图把属于 comptime-only 宇宙的 `Type` 放进运行时函数返回的结构体中，编译器必须在需要其运行时表示的位置静态拒绝：

~~~flurry
-- 拒绝例：Type 属于 comptime-only 宇宙，没有通用的运行时存储表示。
struct RuntimeTypeBox {
    stored_type: Type,
}

fn make_type_box() -> RuntimeTypeBox {
    RuntimeTypeBox { stored_type: u32 }
}
~~~

被拒绝的根本原因在于 `Type` 缺少运行时交付契约，编译器绝不允许私自把内部编译期类型指针塞进结构体蒙混过关。如果程序的真实需求是让结构体根据类型参数持有不同字段，应当使用前文的 `PairOf(T)` 类型工厂；如果确实需要在 ABI 边界传递跨会话类型摘要，应采用具有独立契约的机制（参见 [Type ID（不稳定）](type_id.md)）。

### 拒绝示例 2：在编译期类型计算中读取运行时变量

以下函数试图把普通运行时参数直接送入编译期类型工厂，跨越了“未来值不可在编译期读取”的红线：

~~~flurry
-- 拒绝例：运行时参数 flag 的值在编译期不存在，不能参与类型计算。
pure comptime fn PickWord(wide: bool) -> Type {
    if wide { u64 } else { u32 }
}

fn bad_stage_leak(flag: bool) -> u32 {
    typealias DynamicWord = PickWord(flag); -- 编译错误：comptime 参数不能接收 runtime 值
    0
}
~~~

修正方式是将 `flag` 显式声明为 `comptime flag: bool`（使调用方在编译期提供该布尔值），或使用普通运行时分支结构而不把分支选择编码到返回类型中。

### 拒绝示例 3：在 `comptime` 块内构造的运行时函数仍遵守 `ordinary` 检查

虽然 `comptime { ... }` 块本身采用 `loose` normalization，但在其内部定义的 runtime 函数体仍然属于运行时阶段，不能借外围 `comptime` 关键字在定义端跳过成员来源检查：

~~~flurry
-- 拒绝例：comptime 块内生成的 runtime 函数体仍按 ordinary normalization 检查。
comptime {
    fn bad_inner_runtime(x: T) -> u32
    where T
    {
        x.missing_field -- 编译错误：ordinary 检查下，裸泛型 T 没有 missing_field 的依据
    }
}
~~~

### 两阶段宇宙与阶段交互速查矩阵

下表汇总常见实体在宇宙归属、允许求值阶段与跨阶段交付能力上的精确边界：

| 实体或类型示例 | 所属宇宙 | 允许在 `comptime` 计算 | 允许作为 `runtime` 存储/值 | 典型跨阶段交付方式 |
|---|---|---|---|---|
| `Type`、`meta.List<Type>` | `ComptimeOnly` | 是 | 否（无通用 proxy） | 编译期消解为静态类型、布局与特化代码 |
| `u32`、`bool`、`str`、`Array<u32, 4>` | `Both`（两阶段共享） | 是 | 是 | 编译期常量可直接物化为运行时只读数据或立即数 |
| `*u32`、`?*Node` | `RuntimeOnly` | 否（comptime 无指针） | 是 | 仅在 runtime 使用；comptime 中通过 `quote`/`lift` 引用其身份 |
| `pure comptime fn PairOf(T: Type) -> Type` | `ComptimeOnly`（工厂） | 是 | 否 | 求值得到具体 `struct` 类型，其值实例进入 runtime |
| `quote storage: lift *NodeStorage` | 依赖描述（跨阶段桥） | 仅保留身份，不可读内容 | 是（作为运行时环境交付） | 按环境取得计划从外层聚合、隐藏参数或全局位置取得 |

## 与 Rust / Zig / C / C++ 的关键差异

不同语言处理编译期类型构造与阶段隔离的方式各有侧重：

| 语言机制 | 相似之处 | 阅读 Flurry 时需注意的关键差异 |
|---|---|---|
| Zig `comptime type` | `type` 同为编译期一等值，可用普通函数构造类型并返回 | Flurry 在参数未知时支持基于精化要求、PTC 与结果契约的定义端检查，并显式区分 `ordinary` 与 `loose` normalization，不能把 Zig 的实例化期全量检查直接套用到 Flurry。[基础对照](index.md#与-rust--zig--c--c-的关键差异) |
| Rust 泛型与常量泛型 | 静态区分类型/常量参数与运行时值，运行时不携带完整类型对象 | Rust 的泛型参数不作为一等 `Type` 值参与任意控制流计算；Flurry 允许任意合法 `comptime` 计算产生类型，同时保留名义身份与不透明范式头。[Rust 泛型参数](https://doc.rust-lang.org/reference/items/generics.html) |
| C++ 模板与 `constexpr` | 通过模板元编程与编译期函数在编译期计算类型和常量 | Flurry 不将类型计算拆成独立的模板特化语言，而是复用统一表达式语法并强制严格的阶段与宇宙隔离，不允许在定义端绕过依据检查 |
| C 宏与外部代码生成 | 通过预处理器或外部脚本生成不同类型声明 | 文本宏不具备类型宇宙检查、作用域卫生或阶段语义，不等同于 Flurry 中受类型系统监管的编译期类型工厂 |

## 运行时实现设计引导

运行时代码只能接收已经完整定义并合法物化的三类实体：**值表示**、**可执行代码入口**以及**受契约约束的环境引用**。在从前端/中端向后端降码的过程中，应当逐一审查每一条跨越 `comptime -> runtime` 边界的数据边，明确标注该边属于以下哪一种合法交付形态：

1. **常量物化（Constant Materialization）**：将两阶段共享类型（如整数、布尔、静态字符串、定长数组等）的编译期计算结果编码为目标平台只读数据或立即数。
2. **代码生成与特化入口（Code Generation / Specialization）**：将编译期确定的类型结构、分支选择和静态派发固化为具体的运行时函数体与指令序列。
3. **显式代理表示（Explicit Proxy）**：仅当某类型通过正式库或语言契约定义了明确的跨阶段表示转换时，才按该契约交付对应代理值。
4. **运行时环境引用（Environment Delivery）**：针对 `quote` / `lift` 保留的运行时对象身份，按环境取得计划从外层聚合、隐藏参数或合法全局位置提供访问路径。

对于 `Type` 的处理，后端与运行时**严禁**兜底为传递某个编译器内部类型描述符地址或未记录的魔数。如果某个运行时特性需要识别类型，该特性必须建立自己独立的、受规范审查的表示契约，而不能因为编译器内部恰好维护了一张类型表就将其暴露给运行时。

## 编译器实现引导

为避免阶段混淆导致的 unsoundness（例如把编译期临时状态漏入运行时，或把未求值的运行时表达式误当成编译期常量），编译器应当为每个中间表示节点（Expression / Term）正交地维护以下五项元数据：

- **宇宙标记（Universe）**：区分 `ComptimeOnly`、`RuntimeOnly` 与 `Both`（两阶段可用）。
- **执行阶段（Stage）**：区分当前上下文是在编译期解释执行还是在构造运行时体。
- **依赖集合（Dependency Set）**：精确记录该项依赖了哪些编译期参数、抽象类型以及运行时对象身份。
- **结果契约（Result Contract）**：记录即使尚未求值也能使用的已知返回类型、normal-form 头和 `ensures` 事实。
- **未决义务（Pending Obligations）**：记录等待后续实例化或约束求解的证明项及其源码锚点。

执行器（Comptime VM / Evaluator）只接受当前阶段明确允许求值的表达式；PTC 求解器只消费带有合法来源的事实。每次处理跨阶段边界操作时，建议严格遵循以下五步流水线：

1. **定义域检查**：验证所有输入值及其宇宙归属确实处于目标操作的定义域内（例如禁止把 `RuntimeOnly` 值送入 `comptime` 求值器，禁止把 `ComptimeOnly` 值送入运行时存储槽）。
2. **契约与转换验证**：检查跨阶段物化、实现证据或合法转换契约是否成立；对 comptime-only 类型的运行时布局查询在此直接拒绝。
3. **身份与作用域保留**：对 `quote` / `lift` 参数保留稳定的绑定身份、词法作用域与依赖边，不提前展开或擦除。
4. **阶段内求值或受控挂起**：当输入齐备且阶段允许时立即求值并缓存结果；当依赖尚未具体化且所在上下文允许保留时，构造携带结果契约的受约束残余项。
5. **交付前复验**：在进入 IIR / 代码生成前，复核所有结果保证均已兑现、所有运行时依赖依然处于有效生命周期内且无残留的 `ComptimeOnly` 值泄漏。

增量编译与求值缓存的键必须覆盖全部影响语义结果的输入，尤其是目标平台配置（target triple / layout）以及每个 `quote` 依赖的规范身份，避免因不同目标架构或不同依赖对象共享缓存而产生错误结果。诊断信息必须清晰区分**阶段不允许的读取**、**宇宙不支持的交付**、**尚未兑现的实例化义务**以及**编译期求值自身失败**四类错误。
