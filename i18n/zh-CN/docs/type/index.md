# 类型系统

**语言：** [English](../../../../docs/type/index.md) · 简体中文

## Intro

类型决定一个值可以怎样使用，也决定程序需要准备怎样的表示。在 Flurry 中，类型既是编译期参与一等计算的普通值（属于 `Type` 宇宙），也是静态验证操作合法性、成员来源、资源所有权边界以及二进制交付计划的正式契约载体。编译器在检查一段参数化或依赖性程序时，无需等到每个类型参数都被求值为具体类型之后才开始检验；相反，只要当前上下文中存在来自声明、精化要求、命题类型约束（PTC）、合法实现或结构观察的依据，编译器即可在定义端就地验证操作，并将尚未具体化的计算义务准确保留到实例化与交付点。

从 C 等显式内存布局语言过渡到 Flurry 时，最关键的概念切分是把以下三个彼此关联却各自独立的问题分开审视：

1. **身份问题（Identity）**：两个描述指向的是不是同一个语义类型？两个拥有完全相同字段、相同位宽与相同对齐的结构体，只要源自不同声明或不同 `newtype`，它们仍然是彼此隔离的不同类型。
2. **操作与接纳问题（Operations & Acceptance）**：某个值能否交给某个函数、字段访问或方法调用？一次调用能够接受某个值，可能是因为两者语义相等，也可能是因为存在合法的显式/隐式适配、可选注入、错误行嵌入或实现视角；这不反过来证明源类型与目标类型相等。
3. **表示与交付问题（Representation & Delivery）**：这个值在运行时需要怎样的存储、对齐、环境与路由？一个指针本体的位宽在编译期即可确定为 `usize`，即使它所指向的对象布局仍依赖尚未具体化的参数或运行时状态；一个携带运行时依赖类型的句柄本体可以仅占一个 `u32` 槽位，而不必为每个实例复制指向外部存储的指针。

将这三个维度解耦，使 Flurry 能够同时支持名义类型隔离、编译期类型构造、渐进式类型检查、运行时依赖对象建模与零额外开销的底层表示交付。

## 语法

以下是类型系统全章的核心语法入口，各机制的完整局部产生式在对应分篇中给出；其中 `expr`、`parameter`、`clauses` 等公共非终结符遵循[全局语法](../../../../docs/grammar/syntax)。

~~~text
typealias_def -> typealias id (<parameter*>)? = expr
newtype_def -> newtype id (<parameter*>)? = expr
pointer_type -> *expr
optional_type -> ?expr
error_type -> !expr expr
effect_type -> #expr expr
closure_type -> %expr expr
refinement_type -> refines { expr } expr
~~~

各核心构造在类型语法中的角色与语义归属如下表所示：

| 产生式 | 表面形式示例 | 语义归属与说明 |
|---|---|---|
| `typealias_def` | `typealias ScreenPosition = Position;` | 透明类型别名，不引入新的名义身份；可选尖括号参数用于参数化别名 |
| `newtype_def` | `newtype WorldPosition = Position;` | 独立名义包装类型，建立全新身份并保持底层类型的直接表示契约 |
| `pointer_type` | `*Position`、`*u32` | 指向给定类型存储位置的运行时指针类型；指针本体大小固定与 `usize` 相同 |
| `optional_type` | `?ScreenPosition`、`??u32` | 原生可选类型，独立于四类模态类型表达逐层存在与缺失（`null`），嵌套时严格保持层次 |
| `error_type` | `![IoErr] usize`、`!IoErr usize` | 原生错误模态类型，在唯一标签错误行上记录可能的失败分支及成功载荷 |
| `effect_type` | `#[read_number] u32`、`#ask<T> R` | 原生效应模态类型，在保留同标签层次的效应行上声明所需外部处理入口 |
| `closure_type` | `%{offset: i32} fn(i32) -> i32` | 原生闭包模态类型，以显式环境或环境参数 `%c` 刻画捕获依赖与可调用性 |
| `refinement_type` | `refines { Type.predicates.is_tuple(Itself) } Any` | 在主体类型描述上附加编译期精化谓词，约束受检类型或受检值满足指定性质 |

需要注意的是，上述构造右侧均为普通 `expr` 位置，这是因为类型值在 Flurry 中属于一等编译期表达式。任何返回 `Type` 的合法编译期表达式都可以直接出现在这些位置，而无需引入一套独立于表达式之外的“类型级微型语言”。

## 正式定义

### 阅读地图

类型系统各专题按职责边界组织如下。建议先阅读两层模型、类型身份与参数化检查，再按需求深入约束求解、数据声明、限定行或运行时依赖：

| 要回答的问题 | 章节 | 核心交付契约 |
|---|---|---|
| 类型怎样参与计算，与运行时怎样交界？ | [两层类型与阶段边界](2-level-type.md) | 区分 `comptime` / `runtime` 宇宙与执行阶段，`Type` 不隐式跨入运行时 |
| 声明、别名、工厂产生的类型怎样比较？ | [类型身份与类型关系](type-identity.md) | 声明身份、`typealias`/`newtype`、纯工厂结果与不透明 normal-form 头 |
| 跨会话、跨包、跨版本的 ABI 类型哈希身份怎样定义？ | [Type ID（不稳定）](type_id.md) | 128 位 Merkle 摘要、布局与依赖指纹、`attrs.stable_since` 锚定 |
| `Any`、参数化与分支汇合怎样检查？ | [参数化、Any 与上下文检查](comptime-gradual-dependent-type.md) | 双向检查、延迟域 `defer`、无目标汇合与调用点单态化 |
| 约束能够提供哪些事实？ | [精化要求](refined-type.md)、[PTC](propositional-constraints/index.md) | `refines`、`requires`/`ensures` 与命题类型约束框架 |
| 编译器具体能证明什么？ | [原子目录](propositional-constraints/atoms.md)、[理论求解器](propositional-constraints/theory-solvers.md)、[组合与诊断](propositional-constraints/solver-protocol.md) | 可判定理论片段、三值结果（成立/否定/Unknown）与预算诊断 |
| 类型模式能够观察什么？ | [类型模式](type-patterns.md)、[出现位置事实](propositional-constraints/occurrence-typing.md) | 保留范式头解构、单引号表达式匹配、流敏感事实细化 |
| 字段、大小与表示怎样查询？ | [类型反射与布局](reflection-and-layout.md) | 结构查询图与表示查询图分离、事务性构造、按值环检测 |
| 成员从哪里来，三个反身代词指什么？ | [成员投影与来源](member-projection.md)、[Self / Itself / itself](self-reference.md) | 定义端来源固定、`pure comptime trait` 优先级与三代词精确指称 |
| 为什么有些调用会自动取址或转换？ | [接收者适配与隐式转换](receiver-adaptation.md) | 视角—解引用—实现精度三层次序、字段指针与 `Copy` 目标引导读取 |
| 实现参数如何恢复，运行时依赖如何交付？ | [替换与运行时依赖交付](substitution-inference.md)、[Trait 总览](../traits/index.md) | 替换来源一致性、开放实现视角绑定与环境取得计划 |
| 怎样定义数据？ | [struct](user-defined-types/structs.md)、[enum](user-defined-types/enums.md)、[union](user-defined-types/unions.md)、[newtype 与 alias](user-defined-types/newtype-and-typealias.md) | 名义记录、标签联合、无标签联合及表示透明/隔离包装 |
| 缺失、失败与效应怎样进入类型？ | [optional](qualified-types/optional-type.md)、[错误模态类型](qualified-types/error-type.md)、[效应模态类型](qualified-types/effect-type.md)、[两类行](rows.md)、[handler 类型契约](handlers.md) | 唯一标签错误行、分层作用域效应行与 deep handler 控制流 |
| 值依赖运行时对象时怎样传递？ | [运行时依赖类型](runtime-dependent-type.md)、[闭包模态类型](qualified-types/closure-type.md) | `quote` 运行时依赖身份、本体与环境分离及跨边界环境交付 |

### 四条贯穿全章的规则

以下四条公理式原则约束着 Flurry 类型系统的所有子系统。任何具体规则在遇到边界情形时，都必须回到这四条原则核验一致性：

1. **阶段隔离与合法依赖原则**：类型值属于编译时（`comptime`）宇宙。计算类型可以观察编译时输入，也可以通过 `quote` / `lift` 保留对运行时对象身份的依赖；但保留依赖仅意味着记录“关联的是哪一个对象”，不等于编译器可以读取该对象在未来的运行时内存内容，也不意味着 `Type` 值本身可以作为普通数据直接存入运行时结构体。
2. **证据充分与三值诚实原则**：任何操作（字段访问、方法分派、类型转换、数组索引、行嵌入或布局查询）所需的事实都必须有明确依据。依据可以来自声明签名、当前作用域内已成立的精化要求、类型结构观察、合法 trait 实现或已验证契约；当信息不足或求解预算耗尽时，结果保持“未知（Unknown）”，编译器不自行将其补全为肯定（放行操作）或否定（断言永不成立）。
3. **关系正交原则**：类型相等（`==`）、模式匹配（`matches` / `is`）、渐进相容（compatibility）、方向性子类型（subtyping）与实际值转换（coercion / cast）各自拥有独立的正式定义，互不替代。某次函数调用成功接受了一个值，只说明在该调用点上存在合法的接纳或转换路径，不因此证明源类型与目标类型相等，也不自动推出两者可以互换存储布局或共享 trait 实现。
4. **交付兑现原则**：当程序实例到达代码生成与表示交付点时，所有必要的类型、操作来源、内存布局、运行时依赖环境、错误/效应路由以及阶段义务都必须完整兑现。编译器在定义端保留未知信息（如抽象类型参数、开放行尾部或延迟注解 `defer`），是为了支持模块化检查与参数多态，并不授予程序在运行时动态猜测缺失类型或伪造万能装箱对象的能力。

### 跨章专题与正交契约边界

两篇专题示例从实战角度串联了类型系统的多项机制：

- 定宽编码与位级互斥验证见 [ADD/SUB 定宽枚举示例](user-defined-types/fixed-width-enum-example.md)，展示如何从具体位表推导变体互斥性与覆盖完整性。
- 编译期形状计算与静态契约验证见 [静态形状张量](../comptime/static-shaped-tensors.md)，展示参数化类型计算、维度不变量与运行时零开销交付的协同工作。

同时，必须明确类型系统与语言其他正交安全层之间的职责边界：

| 机制层 | 关注的核心问题 | 与类型系统的协作方式 | 不可越权替代的事项 |
|---|---|---|---|
| **类型系统与 PTC** | 类型身份、结构与能力前提、静态成员来源、行代数与布局合法性 | 为资源、验证与 trait 求解提供精确的类型项、依赖身份与编译期事实 | 仅存在一个合法类型描述，不能自动证明内存有效或无悬垂指针 |
| **资源与内存契约** | `Once` 仿射移动、初始化状态、可达性 `&e`、`MemoryView` 与自动清理 | 消费类型系统提供的运行时依赖身份与字段结构，跟踪值状态演进 | 类型相等或 `Cast` 合法不自动证明原存储有效或允许重复消耗 |
| **安全等级契约** | `unsafe` / `verified` / `atomic` 边界与信任义务隔离 | 通过函数签名和 trait 声明传递安全等级要求 | 静态类型匹配成功不免除调用 `unsafe` 操作所需的安全块或证明 |
| **Trait 实现选择** | 全局一致性（coherence）、特化精度与实现证据构造 | 依托类型身份、约束求解和成员来源固定来唯一确定实现 | 仅知道“存在某个实现”的布尔事实不足以替代完整实现证据与环境计划 |

## 常见示例

### 声明身份、别名、newtype 与原生可选类型

下面的完整程序同时演示声明身份、透明别名、`newtype` 显式转换、命名字段构造以及原生可选类型 `?T`。屏幕坐标与世界坐标在底层具有完全相同的直接内存表示，但接口通过 `newtype` 有意将二者隔离，防止调用者意外混用两套坐标系：

~~~flurry
struct Position {
    x: i32,
    y: i32,
}

typealias ScreenPosition = Position;
newtype WorldPosition = Position;

fn locate_marker(visible: bool) -> ?ScreenPosition {
    if visible {
        ScreenPosition { x: 12, y: 8 }
    } else {
        null
    }
}

fn show_world_position(position: WorldPosition) {
    let raw = position.as(Position);
    println("world position: ({}, {})", raw.x, raw.y);
}

fn show_marker(visible: bool) {
    locate_marker(visible) match {
        position? => {
            show_world_position(position.as(WorldPosition));
        },
        null => println("marker hidden"),
    }
}

test {
    show_marker(true);
    show_marker(false);
}
~~~

运行测试输出两行：`world position: (12, 8)` 与 `marker hidden`。逐项观察本例体现的类型规则：

- `ScreenPosition` 是 `Position` 的 `typealias`，二者共享同一语义身份，因此可以用 `ScreenPosition { x: 12, y: 8 }` 直接构造 `Position` 值，并无损进入 `?ScreenPosition`（等价于 `?Position`）。
- `WorldPosition` 是独立的 `newtype`，拥有全新身份，因此不能把 `position` 直接传给 `show_world_position`，而必须显式调用 `position.as(WorldPosition)`；同样，在 `show_world_position` 内部访问 `x`、`y` 字段前，先通过 `position.as(Position)` 回到原始类型。这里约定两套坐标的数值映射为恒等，`as` 转换仅改变名义身份视角，不会隐式执行平移或缩放计算。
- `locate_marker` 的返回目标 `?ScreenPosition` 引导分支检查：真分支中的结构值按目标执行成功注入，假分支中的 `null` 构造缺失值；匹配处的 `position?` 解包出完整的坐标值。整个过程既无需把 `Type` 存入对象，也无需用哨兵坐标（如 `(-1, -1)`）伪装缺失状态。

### 拒绝示例：混淆结构相同与身份相同

以下代码独立阅读，展示 Flurry 拒绝隐式跨越名义边界与跳过原生错误/可选解包的行为：

~~~flurry
-- 拒绝例：两个独立 struct 即使字段完全相同，也不自动相等或互换。
struct GridCoord {
    x: i32,
    y: i32,
}

struct PixelCoord {
    x: i32,
    y: i32,
}

fn draw_pixel(p: PixelCoord) {
    println("pixel: ({}, {})", p.x, p.y);
}

fn bad_mix(g: GridCoord) {
    draw_pixel(g); -- 编译错误：GridCoord 与 PixelCoord 是不同名义类型
}
~~~

即使 `GridCoord` 与 `PixelCoord` 的字段名、字段类型和字节大小完全一致，直接传参仍被静态拒绝。这种隔离正是规则 3（表示相同不等于类型相等）的直接体现。

### 串联示例：编译期计算类型、原生错误行与受检转换协同

下面的短程序展示类型系统多条主线的协同：通过编译期类型函数决定字段类型，通过原生错误模态类型 `!DecodeErr` 表达失败边界，并通过 `where` 约束在定义端检查泛型操作，全程不引入 `Option` 或 `Result` 包装枚举：

~~~flurry
enum DecodeErr {
    OutOfRange(u32),
}

pure comptime fn TaggedSlot(T: Type) -> Type {
    struct Slot {
        tag: u8,
        payload: T,
    }

    Slot
}

typealias WordSlot = TaggedSlot(u32);

fn parse_slot(tag: u8, raw: u32) -> ![DecodeErr] WordSlot {
    if raw <= 1024 {
        WordSlot { tag: tag, payload: raw }
    } else {
        error DecodeErr.OutOfRange(raw)
    }
}

test {
    parse_slot(1, 512) match {
        slot! => println("slot {}: {}", slot.tag, slot.payload),
        error .OutOfRange(bad) => println("rejected: {}", bad),
    }

    parse_slot(2, 4096) match {
        slot! => println("slot {}: {}", slot.tag, slot.payload),
        error .OutOfRange(bad) => println("rejected: {}", bad),
    }
}
~~~

运行输出 `slot 1: 512` 与 `rejected: 4096`。在这个例子中：

1. `TaggedSlot(u32)` 在编译期求值得到具名结构类型，运行时 `WordSlot` 只保存 `tag` 与 `payload`，不携带任何 `Type` 对象；
2. `![DecodeErr] WordSlot` 在类型层记录唯一错误分支与成功载荷，成功路径零标签注入、失败路径携带 `DecodeErr.OutOfRange(raw)` 载荷；
3. 错误枚举名 `DecodeErr` 与错误变体 `OutOfRange` 遵循 `PascalCase` 错误类型命名规范，调用方以 `match` 穷尽解包成功值与错误分支。

### 拒绝示例 2：裸泛型参数不能在定义端假设未知成员

~~~flurry
-- 拒绝例：where T 仅声明 T 是编译期类型值，不自动授予 size 或 len 方法。
fn bad_unconstrained(item: T) -> usize
where T
{
    item.len() -- 编译错误：缺少成员 len 的来源与能力依据
}
~~~

按照规则 2（证据充分原则），若需要在定义端调用 `.len()`，必须显式提供相应的能力约束（如 `where T :- HasLen`）或可证明的精化谓词；不能指望在调用点单态化时再碰运气检查。

### 按任务导向继续阅读

可沿下列具体代码目标跳转到对应章节的完整示例：

| 想实际写出的程序 | 示例入口 |
|---|---|
| 用编译时输入生成字段类型，再构造运行时值 | [PairOf 类型工厂](2-level-type.md#常见示例) |
| 查询数组头参数并取得长度 | [类型模式](type-patterns.md#常见示例) |
| 为索引调用建立可证明的边界 | [PTC 契约链](propositional-constraints/index.md#常见示例) |
| 从原始指令字绑定寄存器编号 | [ADD/SUB 解码](user-defined-types/fixed-width-enum-example.md#常见示例) |
| 区分没有修改、清除配置与设置配置 | [嵌套 optional](qualified-types/optional-type.md#常见示例) |
| 观察同名效应的内外处理顺序 | [handler](handlers.md#常见示例) |
| 用整数索引访问指定存储的一列 | [NodeIndex](runtime-dependent-type.md#常见示例) |

## 与 Rust / Zig / C / C++ 的关键差异

不同系统语言在名义身份、编译期类型计算与约束检查上各有取舍。阅读 Flurry 类型系统文档时，可按以下对照校准预期：

| 对照机制 | 阅读 Flurry 时需要调整的预期 |
|---|---|
| C 的声明类型、`typedef` 和显式数据表示 | C 的 `typedef` 与 Flurry 的 `typealias` 都提供透明别名，但不要把 Flurry 的编译期类型计算理解成预处理器文本替换；类型工厂的输入与输出都完整参与语义类型检查与缓存。[C11 草案 §6.7](https://www.open-std.org/jtc1/sc22/wg14/www/docs/n1570.pdf) |
| Rust 的名义数据类型与泛型 | 声明身份可以类比 Rust 的名义 `struct`/`enum`；但 Flurry 的 `T: Type` 参数本身不附带 `Sized` 等隐式布局事实或默认 trait 约束，且原生提供 `?T` 与 `!E T` 而非标准库包装枚举。[Rust 类型](https://doc.rust-lang.org/reference/types.html) |
| Zig 的编译时 `type` 值 | 类型作为一等编译期值参与函数计算这一点非常接近；此外 Flurry 还在定义端输入未知的情况下，依据精化要求、PTC 事实与结果契约提前检查操作，而不把全部检查都推迟到单态化实例化。[Zig 0.15.2：comptime](https://ziglang.org/documentation/0.15.2/#comptime) |
| C++ 模板与约束（Concepts） | 约束作为能力前提是有用的类比；但 Flurry 的 PTC 定义了明确的三值语义（成立/否定/Unknown）、具体理论原子与阶段兑现规则，且定义端固定的成员来源不会在实例化时因具体类型恰好存在其他同名成员而悄悄改派。[C++ 约束](https://eel.is/c++draft/temp.constr) |

## 运行时实现设计引导

运行时程序只需要交付确切的值表示、函数入口与操作所需的环境数据，**不需要**把完整的 `Type` 描述对象或 PTC 求解器带入最终可执行文件。类型系统在编译期完成证明与选择后，其静态证据应当被彻底消去。

在代码生成与 ABI 降低阶段，应当为每一个值交付位置建立一份显式的**交付清单（Delivery Checklist）**：

| 清单项目 | 需要明确的内容 | 禁止的妥协做法 |
|---|---|---|
| **主体表示** | 尺寸、对齐、字段偏移、判别值与合法位编码（包括零大小类型优化） | 不能以未定义的通用动态盒子替代无法确定布局的类型 |
| **所需环境** | 运行时依赖对象、闭包捕获槽、实现证据携带的外部环境来源 | 不能在运行时按局部名字重新搜索或猜测外部对象 |
| **调用入口** | 静态单态化函数符号、已选定的 trait 实现方法或显式动态接口分派表 | 不能退化为按方法名字符串进行的全局动态查找 |
| **实际转换** | 显式 `as` 转换、接收者解引用/取址步骤、可选/错误成功注入与载荷重编码 | 不能跳过具有运行时语义动作的转换，也不能把无转换依据的位重解释当作合法 |
| **错误与效应路由** | 错误行判别标签映射（`0` 为成功，非零为错误身份）与效应处理层入口映射 | 不能忽略同标签效应的处理层次，或遗漏未处理错误的转发分支 |

关于依赖环境的内存组织，**零额外环境**（如默认全局分配器 `DefaultAllocator.default`）、**共享外层环境**（如容器与所有索引共享同一外层存储句柄）和**逐值内嵌环境**（如逃逸的闭包或独立封装对象）是三种截然不同的布局选择。后端优化可以消除同一作用域内的冗余环境存储或隐藏参数传递，但必须严格保持相同的值语义、运行时对象依赖关系和处理器路由，不得因此改变类型区分或截断依赖对象的有效覆盖范围。

## 编译器实现引导

为保证类型检查器在引入编译期求值、精化约束、运行时依赖与增量编译后仍保持清晰与可维护，建议将前端类型检查组织为以下六个职责单一、可独立验证的契约层次：

1. **项构造与身份锚定**：为每个声明、别名、范式头应用与复合类型构造规范的类型项与声明身份，显式区分需要后续实例化的抽象参数与当前作用域的推断元变量。
2. **带来源的事实收集**：从词法作用域、参数声明、控制流出现位置（occurrence typing）和 `requires`/`ensures` 子句中收集带明确溯源的事实集合；对每个操作按需提出精确的证明目标，而非一次性展开全部推导。
3. **显式记录选择与转换证据**：对每次成员投影、关联类型读取、实现选择和隐式适配，完整记录成员来源、trait 实现证据、替换表及实际转换动作；禁止将这些结构化信息压扁成一个仅表示“兼容与否”的布尔返回值。
4. **交织推进计算与约束求解**：将 elaboration、comptime 求值与 PTC 求解按依赖图交织推进；对于因缺少输入或超出预算而暂未决定的项，准确保留其阶段、词法作用域、依赖集合与诊断锚点，不冻结活动推断变量或候选事务。
5. **实例化替换与义务续验**：在调用点或模板实例化边界，用调用方提供的具体实参或稳定依赖身份进行无捕获替换，同时锁定定义端已选定的成员来源，继续推进剩余类型计算与证明义务。
6. **交付点核验与表示计划输出**：在代码生成与 ABI 交付边界，完整核验主体布局、环境取得计划、资源状态与错误/效应路由，最终输出无未决义务的可执行表示计划（IIR / LayoutPlan）。

诊断系统必须清晰区分不同层次的失败原因，使开发者能够直接定位修复方向：

- **类型不相等**：两个已知类型项拥有冲突的身份或构造头（应指出具体声明位置与别名展开路径）。
- **要求未证明 / 证据缺失**：某操作缺少必要的能力、精化谓词或成员来源依据（应展示缺失的具体前提，而非笼统报错）。
- **布局或阶段非法**：如将 `Type` 交付至运行时字段、按值递归形成无限大小或跨阶段非法读取运行时值。
- **求解预算耗尽或输入未决**：明确提示属于“未知（Unknown）”而非“已证伪”，指出阻塞在哪个符号参数、展开深度或约束原子上。
