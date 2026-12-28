# 成员投影与来源

**语言：** [English](../../../../docs/type/member-projection.md) · 简体中文

## Intro

点号投影（`expr.id`）用于从类型或值上取得字段、关联项、固有方法或接口成员。对于具体类型上的简单调用，成员查找看起来只需要回答“这个名字存在吗”；但在参数化代码、多接口实现和两阶段（`comptime` / `runtime`）编程中，真正决定语义正确性的核心问题是：**这个名字究竟由哪一份接口或声明提供？**

Flurry 在定义端检查阶段即固定选定的成员来源（source stability）。后续实例化负责为该已选定来源兑现具体的实现入口、关联类型与依赖环境，而**绝不允许**同一段已经通过类型检查的参数化代码，仅仅因为实例化后的具体类型碰巧多出另一个同名方法，就悄悄改派到另一份接口。这种来源稳定性保障了泛型与高阶抽象在定义端与所有实例化点之间具有严格一致的语义。

## 语法

与成员投影、显式实现视角及方法调用直接相关的局部产生式如下：

~~~text
projection -> expr.id
as_expr -> expr.as(expr)
application -> expr(argument*)
~~~

模块与声明路径沿用点分隔投影语法（如 `std.io.IoErr`）。反身代词 `Self` / `Itself` / `itself` 的绑定规则见[Self、Itself 与 itself](self-reference.md)，自动解引用、取址与视角顺序见[接收者适配与隐式转换](receiver-adaptation.md)。

## 正式定义

### 类型侧与值侧的查找层次

成员投影根据左操作数 `expr` 是类型值还是普通值，遵循不同的查找层次，同时不破坏统一的词法命名空间原则：

| 查找方向 | 查找顺序与候选来源 | 关键边界 |
|---|---|---|
| **类型侧查找**（如 `MyType.member`） | 1. 该类型自身的成员容器与静态再导出；<br>2. 相应合法的 `impl` / trait 实现来源 | “类型成员容器”不表示将类型名与值名拆分成两套割裂的词法命名空间；名称遮蔽与路径解析遵循[作用域与路径](../code-organization/scope-and-paths.md)，公开入口遵循[导入与再导出](../code-organization/imports-and-reexports.md) |
| **值侧查找**（如 `value.member`） | 1. 当前命题上下文（`where` 约束、精化与已确立能力）提供的 trait 能力；<br>2. 结构体字段与类型自身固有成员（配合接收者适配顺序） | 选定的成员来源在实例化时锁定；字段存在、字段可见、方法来源唯一与调用合法四者彼此独立 |

### 来源稳定性与独立前提

1. **定义端固定来源，实例化只兑现不改派**：在参数化定义中，一旦编译器根据当前上下文证据选定了某个成员来源（例如通过 `where T :- WireCode` 选定 `WireCode.code`），该来源即作为定义语义契约固定下来。即使后续以同时实现了 `WireCode` 与 `DisplayCode` 的具体类型 `Status` 实例化，实例化器也只会兑现 `WireCode for Status` 的具体实现及其关联项，绝不会在 `Status` 上重新运行一次允许 `DisplayCode.code` 竞争或产生歧义的名称查找。
2. **四项独立检查条件**：以下四个问题各自独立，必须分别核验：
   - **字段存在**：目标结构体是否声明了该字段名；
   - **字段可见**：当前模块作用域是否具备读取/写入该字段的可见性权限；
   - **方法来源唯一**：在当前阶段的适用优先级内，是否存在唯一无歧义的成员来源；
   - **调用合法**：接收者形态、实参类型、资源所有权、安全等级、错误/效应行与依赖环境是否全部满足签名要求。
   PTC 中仅表达存在性的原子事实（例如“某类型具有某名称的槽位”或“实现了某 trait”）**绝不能**替代完整的成员选择与调用检查。
3. **显式视角与参数化接口消歧**：当多个候选能力指向不同来源时，先应用当前阶段的来源优先规则（见下节）；若同一优先层内仍存在多个竞争来源，必须通过显式实现视角（`.as(Trait)`）或更精确的精化要求消歧。`.as(...)` 的参数是普通编译期表达式，因而可以直接写出完整的参数化 trait 实例（例如 `value.as(Serialize<.json>)`）。

### comptime-only 接口的来源选择

在两阶段类型系统中，部分类型（例如 `str`、原生可选类型 `?T`、错误限定类型 `!E T` 以及两阶段基础类型）同时存在于 runtime 与 comptime。为了让用户在两个阶段都可以调用自然且同名的操作（如 `Eq`、`Hash`、`OptionalOps`）而不必发明冗长的 `comptime_` 前缀，Flurry 提供了声明级的 `pure comptime trait` 机制：

- **`pure` 的含义**：在 `pure comptime trait` 中，`pure` 表示 **only**（即该 trait 仅包含 comptime phase 成员，专用于 comptime 阶段），并不表示其中的方法没有编译期可变状态或副作用。
- **两阶段分置策略**：对于同时存在于 runtime 与 comptime 的类型，其 runtime 同名方法与 comptime 同名方法可以分别通过普通 trait 与 `pure comptime trait` 的实现提供。
- **未限定 comptime 查找的优先层规则**：
  1. 在原有成员查找允许的 trait 来源范围内，当表达式实际处于 **comptime 执行阶段**且未通过显式视角限定来源时，编译器优先考虑 `pure comptime trait` 的合法实现来源。
  2. 普通 trait 中仅靠成员级属性（如 `^attrs.comptime_phase`）标记的 comptime 方法**不取得**这一声明级优先权。
  3. 同一优先层内若存在两个不同的 `pure comptime trait` 提供同名方法，仍然构成同级歧义并报错。
  4. **未决竞争者等待原则**：若高优先层（`pure comptime trait` 层）中存在尚未解决的候选竞争者（例如依赖未知参数），编译器必须等待求解推进，**严禁**把求解未决、约束不满足或调用检查失败当作信号自动回退到普通 trait 层。
- **不参与重新选择的边界**：以下四类场景不受上述优先层重新选择影响：
  - 已经通过 `.as(Trait)` 显式限定接口来源的投影；
  - 在参数化定义端已经固定下来的成员来源；
  - 绑定到特定协议接口的语言语法协议（如模式视图、变参收集器等单 trait 两相协议）；
  - 字段、固有成员与词法名称的既有查找层次。
- **按表达式实际阶段判定**：判断某次投影是否适用 comptime 来源优先层时，依据的是**该投影所在表达式的实际求值阶段**，而不能粗糙地只看外围函数或块声明里是否出现了 `comptime` 关键字（例如 `comptime` 块内构造的 runtime 函数体仍属于 runtime 阶段）。

完整两相协议与优先级规范见 [Trait 的编译时阶段](../comptime/the-comptime-phases-of-traits.md#同名方法的-comptime-来源优先级)。

### 参数化接口成员与开放实现绑定

当方法来源于一个带参数的 trait，或者来源于一个带开放依赖参数的 `impl` 时，Flurry 使用已有的语法构件清晰区分三个层次的参数，绝不混用：

| 参数层次 | 绑定写法示例 | 绑定对象与检查规则 |
|---|---|---|
| **接口（trait）参数** | `student.serialize<.json>()` 或 `student.as(Serialize<.json>).serialize()` | 尖括号补齐 trait 自身的形参（如 `format`）；方法本体 `serialize()` 仍执行普通调用 |
| **开放实现（impl）参数** | `value.as(Trait)<.space = space>.method()` | 尖括号紧跟在 `.as(Trait)` 实现视角后，封闭该 `impl` 自身声明的开放依赖或参数 |
| **方法自身实参** | `.method(arg1, arg2)` | 普通圆括号传入方法签名声明的参数 |

关于“先投影成员再补齐接口参数”（如 `student.serialize<.json>()`）的限制条件：

- 这种写法完全由既有的成员投影（`student.serialize`）、范式应用（`<.json>`）与普通调用（`()`）组合而成，没有新增特设语法。
- 传入的接口参数必须能唯一归属于一个**已经唯一确定**的开放接口来源。如果当前上下文中存在多个接口都声明了同名方法 `serialize`，编译器**绝不**通过逐个试填 `<.json>` 参数来反猜或筛选接口来源；调用者必须通过显式实现视角 `student.as(Serialize<.json>).serialize()` 消除来源歧义。
- 开放 `impl` 自身的依赖绑定（如 `value.as(Trait)<.space = space>.method()`）与接口实参、方法实参分别独立检查，完整机制见[替换与运行时依赖交付](substitution-inference.md)。

## 常见示例

### 显式实现视角消歧与泛型定义端来源固定

下面的程序定义了两个都提供 `code(*self) -> u32` 方法的独立 trait：`WireCode` 用于设备协议编码，`DisplayCode` 用于界面展示编号。结构体 `Status` 同时实现了二者：

~~~flurry
trait WireCode {
    fn code(*self) -> u32;
}

trait DisplayCode {
    fn code(*self) -> u32;
}

struct Status {
    value: u32,
}

impl WireCode for Status {
    fn code(*self) -> u32 {
        self.value.*
    }
}

impl DisplayCode for Status {
    fn code(*self) -> u32 {
        self.value.* + 100
    }
}

fn protocol_code(status: *T) -> u32
where T :- WireCode
{
    status.code()
}

test {
    let status = Status { value: 7 }

    println("wire: {}", status.as(WireCode).code());
    println("display: {}", status.as(DisplayCode).code());
    println("generic wire: {}", protocol_code(status.ref));
}
~~~

运行输出三行：`wire: 7`、`display: 107` 与 `generic wire: 7`。

- 直接在 `status` 上调用时，由于 `Status` 同时具备 `WireCode` 与 `DisplayCode` 两份同层来源，作者通过 `status.as(WireCode)` 与 `status.as(DisplayCode)` 明确指定接口来源。
- 在泛型函数 `protocol_code` 中，定义端已知的唯一能力约束是 `T :- WireCode`，因此 `status.code()` 在定义检查时即锁定来源为 `WireCode.code`。当以 `Status` 实例化 `protocol_code(status.ref)` 时，即便 `Status` 同时也实现了 `DisplayCode`，也不会产生任何歧义或改派。

### 拒绝示例：多来源同名方法不可凭返回类型相同或猜测消歧

接续上文的 `WireCode`、`DisplayCode` 与 `Status`，以下代码未提供显式实现视角，在编译期应报同级歧义错误：

~~~flurry
-- 拒绝例：WireCode.code 与 DisplayCode.code 同处一优先层，必须显式消歧。
fn ambiguous_code(status: *Status) -> u32 {
    status.code() -- 编译错误：成员 code 在 WireCode 与 DisplayCode 之间存在来源歧义
}

-- 拒绝例：泛型上下文同时引入两个同名能力而不指定视角同样歧义。
fn ambiguous_generic(status: *T) -> u32
where
    T :- WireCode,
    T :- DisplayCode,
{
    status.code() -- 编译错误：无法在 WireCode.code 与 DisplayCode.code 之间自动抉择
}
~~~

即使两个方法的参数列表与返回类型 `u32` 完全相同，编译器也绝不任选其一。修正方式始终是写出显式视角 `status.as(WireCode).code()` 或 `status.as(DisplayCode).code()`。

### 关联类型的来源隔离

同样的来源隔离与显式视角规则也完整适用于关联类型（`assoc`）：

~~~flurry
trait Deref {
    assoc Target: Type;
    fn deref(*self) -> *Self.as(Deref).Target;
}

fn target_size() -> usize
where
    P :- Deref,
{
    Type.size_of(P.as(Deref).Target)
}
~~~

在已知 `MyPtr :- Deref` 的环境中，`MyPtr.as(Deref).Target` 唯一指向 `Deref` 实例的关联类型；如果 `MyPtr` 同时实现了另一个恰好也声明了 `assoc Target: Type;` 的 trait，两个同名的关联类型绝不会自动合并或相互覆盖。

### 两阶段同名方法与 `pure comptime trait` 优先层示例

下面的示例直观展示当同一个类型在 runtime 与 comptime 两个阶段都提供同名 `tag` 方法时，`pure comptime trait` 如何在未限定 comptime 上下文中获得声明级优先权，而显式视角与 runtime 阶段保持各自边界：

~~~flurry
trait RuntimeTag {
    fn tag(*self) -> u32;
}

pure comptime trait ComptimeTag {
    fn tag(self) -> u32;
}

struct Packet {
    kind: u32,
}

impl RuntimeTag for Packet {
    fn tag(*self) -> u32 {
        self.kind.*
    }
}

comptime impl ComptimeTag for Packet {
    fn tag(self) -> u32 {
        self.kind + 1000
    }
}

comptime fn static_tag() -> u32 {
    let p = Packet { kind: 7 }
    -- 未限定 comptime 查找优先命中 pure comptime trait ComptimeTag
    p.tag()
}

test {
    let p = Packet { kind: 7 }
    const CT_TAG: u32 = static_tag();
    -- runtime 阶段查找命中普通 trait RuntimeTag
    println("runtime: {}, comptime: {}", p.tag(), CT_TAG);
}
~~~

运行输出 `runtime: 7, comptime: 1007`。注意两点细节：

1. 在 `comptime impl ComptimeTag for Packet` 中，comptime 方法的接收者写作 `self`（采用值引用语义），**绝不**使用 `*self`（comptime 阶段没有源语言指针）；
2. 在 `static_tag()` 中，`p.tag()` 处在 comptime 执行阶段且未写显式视角，因此优先选择 `ComptimeTag.tag`；而在 `test` 的 runtime 语句中，`p.tag()` 处在 runtime 执行阶段，自然命中 `RuntimeTag.tag`。若再增加第二个同名的 `pure comptime trait AltComptimeTag` 并为 `Packet` 实现，则 `static_tag()` 中的 `p.tag()` 会在优先层内部发生同级歧义并报错，不会静默回退到 `RuntimeTag`。

### 参数化接口成员与开放实现绑定的语法分辨

下表总结四种常见点投影与尖括号组合的精确解析归属，帮助读者快速定位参数去向：

| 调用表达式 | 成员来源 | 尖括号 `<...>` 绑定对象 | 是否存在跨接口试填猜源 |
|---|---|---|---|
| `student.serialize<.json>()` | 唯一确定的参数化 trait `Serialize` | 补齐 `Serialize` 的接口参数 | 否：若存在多个同名 `serialize` 接口则直接报歧义 |
| `student.as(Serialize<.json>).serialize()` | 显式视角锁定 `Serialize<.json>` | 构造完整 trait 实例 | 否：显式视角排除了其他同名接口 |
| `value.as(Trait)<.space = space>.method()` | 显式视角锁定 `Trait` 的对应 `impl` | 封闭该 `impl` 的开放依赖参数 `.space` | 否：与 trait 参数、方法参数严格分层 |
| `value.as(Trait<.json>)<.space = space>.method(arg)` | 显式视角锁定参数化 `Trait<.json>` 的开放 `impl` | 第一组补齐 trait 参数，第二组封闭 `impl` 开放参数 | 否：三层参数各自独立检查 |

## 与 Rust / Zig / C / C++ 的关键差异

| 语言机制 | 对应能力 | 与 Flurry 成员投影与来源规则的关键差异 |
|---|---|---|
| Rust 限定路径（UFCS）与方法查找 | `<T as Trait>::method(x)` 消歧、`<T as Deref>::Target` 读取关联类型 | Rust 的方法查找与 UFCS 是理解 Flurry 来源稳定性的好参照；Flurry 统一采用点语法 `x.as(Trait).method()` 与 `T.as(Trait).Assoc`，并额外引入了面向两阶段类型的 `pure comptime trait` 声明级优先级以及开放实现的 `value.as(Trait)<.dep = obj>` 环境绑定。[Rust 限定路径](https://doc.rust-lang.org/reference/paths.html#qualified-paths)、[Rust 方法查找](https://doc.rust-lang.org/reference/expressions/method-call-expr.html) |
| C++ 限定名与模板两阶段名称查找 | 通过 `Base::f()` 消歧，模板内部区分依赖名与非依赖名 | C++ 模板中的依赖名在实例化点执行 ADL 重新查找，可能被实例化环境中的新声明劫持；Flurry 在定义端即固定成员来源，实例化绝不改选其他同名接口 |
| C 与 Zig | C 使用显式函数名或函数指针表，Zig 使用显式命名空间或结构体声明函数 | 二者均不存在基于 trait 能力上下文的隐式成员来源固定机制与 `pure comptime trait` 分层选择规则 |

## 运行时实现设计引导

1. **静态来源直接降为选定入口**：当成员来源与具体 `impl` 在编译期唯一确定时，后端直接调用选定实现对应的单态化函数符号，不产生运行时名称分派开销。
2. **动态或依赖环境按来源交付证据**：若调用通过动态接口或携带运行时依赖的 `impl` 进行，则必须严格交付对应来源的证据包（vtable 指针或环境取得计划）；**严禁**仅凭方法名称字符串在运行时执行全局动态查找。
3. **关联类型静态消去与 ABI 对齐**：关联类型在代码生成前静态消去为具体类型，但其决定的参数类型、返回值布局以及调用约定必须与所选实现入口使用的完全是同一份实现证据，防止出现声明视图与入口签名不一致的 ABI 错位。

## 编译器实现引导

成员投影解析产出的结果绝不能压缩成“是否存在”的布尔值，而应当是一个结构化的 `MemberResolution` 记录，至少包含以下字段：

- **主体与接收者形态**：原始主体、选定视角与适配后形态；
- **来源种类与声明身份**：字段、固有成员、普通 trait 成员或 `pure comptime trait` 成员及其精确 `DefId`；
- **完整实例参数与替换表**：trait 实例实参、开放 `impl` 绑定与关联项替换；
- **签名与未决义务**：方法签名、阶段契约、`requires` 前提以及接收者取址/解引用动作；
- **运行时环境计划**：当涉及运行时依赖时，附带对应的实现证据与环境取得计划。

建议按以下六步流水线执行成员投影解析：

1. **收集候选来源**：依据当前是类型侧还是值侧查找，收集规则允许的全部候选来源（字段、固有成员、当前作用域及上下文能力中的 trait 成员）。
2. **核验可用性与上下文证据**：结合词法作用域可见性与 PTC 能力事实，筛选具备合法依据的候选集合。
3. **应用阶段优先层与唯一性判断**：对于未限定的 comptime trait 查找，先筛选 `pure comptime trait` 优先层；若该层存在未决竞争者则挂起等待（不回退普通层）；确定唯一来源或在同层存在多个合法来源时报告精确歧义。其余来源沿用常规查找顺序。
4. **固定成员来源并生成调用义务**：将选定来源写入定义端语义表示，生成实参类型、资源、效应与约束检查义务。
5. **实例化定向兑现**：实例化阶段仅针对已固定的来源查找并兑现具体 `impl` 与关联项，严禁触发跨接口的重新竞争。
6. **证据一致性校验**：在代码生成前核验关联类型展开结果与最终调用入口指向同一份实现证据。

切忌以 `HasSlot` 或 `Implements` 的单个 `bool` 标志替代上述完整解析结果。发生歧义时，诊断信息应当并排展示所有冲突来源的完整路径、声明位置及各自所属优先层，并直接给出 `.as(Trait)` 显式视角的修复建议。
