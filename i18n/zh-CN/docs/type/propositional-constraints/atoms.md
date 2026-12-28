# PTC 原子与性质目录

**语言：** [English](../../../../../docs/type/propositional-constraints/atoms.md) · 简体中文

## Intro

在 PTC 中，**原子（Atom）**指一个不可再通过布尔连接词（`and`、`or`、`not` 等）继续拆分的基本检查关系。将类型检查需求细化到原子与观察项的组合，是构建清晰且可扩展求解器的关键：

- **关系与观察分离**：例如，“类型 `A` 等于类型 `B`”是一个原子关系（相等），而“结构体 `S` 的字段 `x` 的类型”则是一个**观察结果项（observation term）**。于是，查询“字段 `x` 的类型等于 `u32`”并不需要引入一个全新的“字段类型为某类型”专用原子，而是由“字段存在（原子）+ 字段类型观察（项）+ 类型相等（原子）”共同表达。
- **精细的冲突追踪与回溯**：将检查关系拆解至原子粒度后，求解器可以独立记录每个基本事实的依赖来源与推理链条，从而在发生冲突时精准构造最小冲突子句并执行确定性回溯。
- **公开查询可扩展而核心保持稳定**：当语言或标准库新增一个公开的类型或布局查询名称时，只需将其展开为已有观察项与核心原子的组合，而不必为每个新名字重复实现一套相等判定、整数比较或布尔推理逻辑。

## 语法

公开的类型与值性质在源码中使用普通的编译时调用语法与布尔模式匹配语法表达：

~~~text
application -> expr(argument*)
bool_matches -> expr matches pattern
~~~

例如，`Type.predicates.is_tuple` 与 `Type.predicates.is_not_sized` 都是公开的类型性质查询入口。

> **编号约定**：本文档后半部分列出的 `A01`–`A19` 是编译器实现说明中的核心原子模式编号，仅用于划分求解器内部职责与不变量审计，绝不是公开的 Flurry 函数名，也不引入任何新的源码语法。

## 正式定义

### 性质的解释边界

所有接入 PTC 的公开性质查询都必须满足以下四项语义边界，防止求解器在边界输入上产生失真推理：

1. **确定的输入域与清晰含义**：每个公开查询都必须明确其参数 sort 与适用前提。超出定义域的输入不能静默返回某个默认布尔值。
2. **严格的否定语义**：对一个良定义查询取 `not`，表达的是逻辑否定（即该性质在当前输入上确实不成立）。搜索超时、前提缺失、参数未确定或尚未完成查询，绝不能冒充逻辑否定。
3. **带前提观察的良定义保护**：诸如字段类型、布局大小、对齐、偏移、列表首尾或限定载荷等结构与布局观察，都附带明确的前置条件（例如“该字段存在”“该类型拥有合法运行时表示”“该序列非空”）。当前提尚未确立时，观察项不得形成，也不得被赋予一个任意的自由符号值来继续参与等式或大小比较。
4. **多轴正交的类型分类**：类型的分类沿多个彼此独立的维度展开，包括结构类别、标量类别、限定形态与物理表示性质。这些维度**不构成**一个扁平的互斥枚举：
   - 无符号定宽整数同时属于“无符号整数”和“整数”分类；
   - 一个 `struct` 既属于结构体结构类别，也可以同时满足固定大小表示性质；
   - `newtype` 建立独立名义身份，绝不因为其底层表示是 `u32` 就自动获得整数分类或整数接口。
5. **固定大小（`NotSized`）的准确定义**：固定大小属于表示性质，取决于类型定义与目标配置（target）。对于拥有合法运行时表示的类型，`is_not_sized(T)` 为真意味着确定该类型实例的物理大小除了类型本身与目标配置之外，还需要依赖运行时值相关信息（例如动态大小切片或尾部动态大小结构）。必须严格区分以下三种情形：
   - 类型参数 `T` 尚未实例化、或其编译期长度参数 `N` 尚未求出具体数值：这属于**信息未知**，不能推出 `is_not_sized(T)` 为真；
   - 大小在目标配置与已知类型下仍需依赖运行时值信息：`is_not_sized(T)` 在适用域内为真；
   - `T` 是纯编译时类型（comptime-only）或存在非法按值递归布局环：这属于**不适用或非法表示的前提错误（`IllFormed`）**，绝不能通过把 `is_not_sized(T)` 判为 `true` 或 `false` 来掩盖前提错误。

### 公开性质覆盖地图

下表列出 PTC 面向语言与标准库所覆盖的公开性质分组、观察范围及它们与底层原子的接合方式。表中的中文名称用于指代语义对象，不另行强制规定某个具体标准库 API 的拼写。

| 性质组 | 观察范围 | 与底层原子的接合方式 |
|---|---|---|
| 标量 | `bool`、整数、有符号／无符号整数、浮点、`Symbol`；位宽与精度类别 | 类型分类（`Kind`）及参数等式（`Eq`） |
| 结构 | `Tuple`、`struct`、`enum`、`union`、`newtype`、函数类型、指针、模块类型 | 分类（`Kind`）与带前提的合法结构观察 |
| 类型描述 | `Type`、`Any`、`any` 及语言已定义的描述对象 | 宇宙归属（`InUniverse`）、等式（`Eq`）与相容（`Compatible`） |
| 参数化 | 保留的 normal-form 头、实参位置、实参间关系 | 头形状（`HasHeadShape`）、模式匹配（`Matches`）与等式（`Eq`） |
| 限定 | `optional`（`?T`）、`error`（`!E T`）、`effect`（`#E T`）、`closure`（`%c T`）、`reachability` | 限定原子（`Qualified`）及各自载荷观察项 |
| 字段与变体 | 存在性、数量、成员类型、声明位置、元组元素位置 | 槽存在（`HasSlot`）、序列（`SEQ`）与等式（`Eq`） |
| 类型关系 | 语义相等、模式匹配、部分信息相容、子类型、trait 实例满足 | 各自独立的核心关系原子，互不混用 |
| 函数 | 参数数量与参数类型、结果类型、阶段标记、错误／效应行及闭包环境 | 带前提的合法函数签名观察项 |
| 表示 | 固定大小与否、大小、对齐、字段偏移、位宽、表示种类 | 布局观察项、`NotSized` 与整数关系（`INT`） |
| 形状 | 长度、首尾、元素访问、拼接以及广播等高阶形状契约 | 序列理论（`SEQ`）、整数关系（`INT`）与 `predicate` |
| 行 | 标签成员、标签缺失（lacks）、行相等、错误行包含与不相交 | 行理论（`ROW`）；效应处理路由由操作证据另行交付 |
| 位模式 | 固定位、掩码、范围、模式相交与编码域覆盖 | 位向量理论（`BV`）与布尔组合查询 |
| 阶段交界 | 宇宙归属、已定义 proxy、`Splice` 实例及其前提 | 类型／宇宙观察与 trait 实现证据 |
| 行为能力 | `Copy`、`Clone`、`Drop`、`Deref`、`Reference` 等既有语言接口 | 对应 trait 实现原子（`Implements`）与操作契约 |

> **语义来源红线**：诸如“该类型可按位安全复制”“所有位串都构成合法编码”“与某种外部 ABI 兼容”等重要保证，必须首先由语言规范中的表示契约或资源契约正式定义。实现绝不能从“大小已知”自动推导出“可按位复制”，也不得借一个通用的 `PredicateCall` 节点凭空编造语言规范里不存在的规则。

## 常见示例

### 示例 1：组合类型等式、分类、表示性质与布局观察

以下示例在一个指令操作数结构体上同时验证别名等价、名义区分、结构分类、固定大小以及指针大小：

~~~flurry
typealias Word = u32;
newtype RegisterId = u32;

struct InstructionOperands {
    destination: RegisterId,
    sources: Tuple<u32, u32>,
}

comptime {
    assumes Word == u32;
    assumes RegisterId != u32;
    assumes Type.predicates.is_tuple(Tuple<u32, u32>);
    assumes not Type.predicates.is_tuple(u32);
    assumes not Type.predicates.is_not_sized(InstructionOperands);
    assumes Type.size_of(*InstructionOperands) == Type.size_of(usize);
}

test {
    let operands = InstructionOperands {
        destination: 1u32.as(RegisterId),
        sources: (2u32, 3u32),
    }
    let (left, right) = operands.sources;
    println("sources: {}, {}", left, right);
    println("operand storage: {}", Type.size_of(InstructionOperands));
}
~~~

测试输出源寄存器 `2`、`3` 以及当前目标平台下 `InstructionOperands` 的存储大小。在 `comptime` 块中，六条检查分别映射到以下内部原子与观察项的组合：

| 源码检查 | 内部原子与观察项结构 | 说明 |
|---|---|---|
| `Word == u32` | 类型域 `Eq(Type, Word, u32)` | `typealias` 不创建新身份，直接与目标相等 |
| `RegisterId != u32` | `not Eq(Type, RegisterId, u32)` | `newtype` 具有独立名义身份，虽同为 32 位但类型不等 |
| `is_tuple(Tuple<u32, u32>)` | `Kind(Tuple<u32, u32>, tuple)` | 保留 `Tuple` 结构形态的类型分类为真 |
| `not is_tuple(u32)` | `not Kind(u32, tuple)` | 标量整数与元组结构分类正式互斥 |
| `not is_not_sized(InstructionOperands)` | `not NotSized(InstructionOperands, target)` | `InstructionOperands` 拥有合法固定运行时表示 |
| `size_of(*InstructionOperands) == size_of(usize)` | `Eq(Int, size_of(*InstructionOperands), size_of(usize))` | 两个带前提的布局观察项通过普通数值等式比较，无需独立新原子 |

注意最后一项：`size_of` 是一个观察项而非原子；“两个类型大小相等”由两个 `size_of` 观察项与通用 `Eq` 原子组合完成。

### 示例 2：通过可执行 `predicate` 接入用户约束

用户可以通过 `comptime predicate` 将复用的边界条件命名，并直接用于 `requires` 与 `assumes`：

~~~flurry
comptime predicate valid_slot(index: Integer, length: Integer) {
    0 <= index and index < length
}

pure comptime fn select_slot(index: Integer, length: Integer) -> Integer
where requires valid_slot(index, length)
{
    index
}

comptime {
    assumes select_slot(2, 4) == 2;
    assumes not valid_slot(4, 4);
}
~~~

在本例中，`valid_slot` 不需要求解器为它注册新的核心原子种类：

- `valid_slot(index, length)` 在核心层表示为 `PredicateCall`（A19）；
- 前提满足时，求解器按其稳定定义展开为 `0 <= index and index < length`，交由布尔层与 `INT` 理论处理；
- 第二条断言 `not valid_slot(4, 4)` 之所以为真，是因为代入后 `4 < 4` 在整数理论中明确为假，而绝不是因为“搜索没有找到使它为真的证据”。

### 示例 3：前提非法、信息未知与 `newtype` 分类隔离

以下三类边界示例分别演示 `IllFormed` 诊断、未知参数的残余保留以及 `newtype` 不继承底层分类的规范要求：

~~~flurry
newtype Meter = u32;

-- 边界 1（newtype 分类隔离）：
-- Meter 的底层表示是 u32，但它具有独立名义身份，
-- 绝不自动继承 u32 的整数分类、算术方法或 trait 实现。
comptime {
    assumes Meter != u32;
    assumes Type.size_of(Meter) == Type.size_of(u32);
    assumes not Type.predicates.is_not_sized(Meter);
}

-- 边界 2（前提非法 -> IllFormed）：
-- 若对不具备运行时内存表示的纯编译时类型（例如 Type 本身）执行运行时布局大小查询，
-- 编译器必须先报告观察前提错误，不能让 is_not_sized 的真假掩盖前提错误。

-- 边界 3（参数未知 -> Unknown / 残余，而非 NotSized 为真）：
pure comptime fn check_unknown_size(T: Type) -> bool {
    -- T 未知时，无法在定义端判定 not Type.predicates.is_not_sized(T) 为真，
    -- 也不能因为 T 未知就将 Type.predicates.is_not_sized(T) 判为真。
    not Type.predicates.is_not_sized(T)
}
~~~

在边界 1 中，`Meter` 虽然与 `u32` 大小相同且同样具备固定大小表示，但在类型域等式与分类轴上严格区分；在边界 2 中，非法布局观察触发 `IllFormed`；在边界 3 中，未知类型参数 `T` 保持未决状态，直到 `T` 绑定具体类型或由上游 `requires` 提供明确前提。

### 示例 4：观察项前提与原子的组合拆解

为了说明“为何不需要为每一种公开性质新增核心原子”，下表列出四个常见高级查询如何无损展开为核心原子与观察项的组合：

| 高级源码查询意图 | 前置良定义义务 | 展开后的核心原子与观察项组合 |
|---|---|---|
| 结构体 `S` 的字段 `x` 类型为 `u32` | `HasSlot(S, field("x"))`（A05） | `Eq(Type, field_type(S, "x"), u32)`（A01） |
| 指针 `*T` 与 `usize` 大小相同 | `target` 已知指针表示合法 | `Eq(Int, size_of(*T, target), size_of(usize, target))`（A01） |
| 错误行 `R` 不含 `IoErr` 且包含于 `S` | `R`、`S` 为合法 error 行 | `not RowContains(error, R, IoErr)`（A16）`and RowSubset(error, R, S)`（A17） |
| 序列 `xs` 非空且首元素为 `u32` | `IntLe(1, seq_len(xs))`（A12） | `Eq(Type, seq_head(xs), u32)`（A01） |

可以看到，所有“带前缀条件的属性比对”都遵循同一模式：**先确立前置原子，再构造观察项，最后用通用 `Eq` 或数值／行原子完成断言**。一旦前置原子未确立，观察项不会进入 `EUF` 等式表，彻底消除了非法自由符号污染模型的问题。

## 与 Rust / Zig / C / C++ 的关键差异

| 语言 | 对应查询手段 | 与 Flurry PTC 原子体系的差异 |
|---|---|---|
| Rust | `Sized` 自动 trait 与编译期类型约束 | Rust 为大多数泛型类型参数默认附加隐式 `Sized` 约束；Flurry 将固定大小作为显式表示性质交由 PTC 处理，并明确区分“参数未知”与“值相关动态大小”（参考 [Rust Sized](https://doc.rust-lang.org/reference/special-types-and-traits.html#sized)） |
| C++ | `<type_traits>` 一元／二元类型特征模板 | C++ 通过模板特化提供丰富的编译期类型谓词，但不将其纳入带依赖追踪与反例验证的统一命题求解框架（参考 [C++ type traits](https://eel.is/c++draft/meta.unary.prop)） |
| Zig | `@typeInfo`、`@sizeOf` 等内建反射函数 | 在 `comptime` 求值阶段直接检查具体类型结构；不在定义端区分原子关系与观察项的符号推理前提 |
| C | `sizeof`、`_Alignof` 与 `_Static_assert` | 面向具体类型的静态布局与常量断言，无多轴类型分类与符号命题目录 |

因此，在编写 Flurry 泛型或实现编译器时，不能将 Rust 对泛型参数默认添加 `Sized` 约束的习惯直接照搬到 Flurry 中。

## 运行时实现设计引导

1. **静态事实可消去，布局观察须绑定上下文**：纯分类与逻辑等式事实在证明完成后可以完全消去；但 `size_of`、`align_of`、`offset_of` 等布局观察的结果会直接驱动内存分配、结构体字段寻址和函数调用约定（ABI）。因此，这些结果必须绑定对应的目标平台配置（target）以及必要的运行时依赖环境，禁止跨目标或忽略对象依赖错误复用。
2. **存在性命题不等于访问入口**：
   - `HasSlot(T, s)` 为真只表示该字段或变体存在，并不自动给出其物理偏移或可读地址；
   - `RowContains(effect, R, l)` 为真只表示当前效应行包含标签 `l`，并不等同于指向对应 handler 的运行时入口指针；
   - `Implements(x, t, world)` 为真只确立实例存在，实际调用必须携带经实现选择产出的具体方法入口与替换表。
   所有需要运行时执行信息的操作，都必须同步携带并传递实际的操作证据。

## 编译器实现引导

### 核心原子模式全集（A01–A19）

下表列出 PTC 求解器的全部 19 种核心原子模式。表中的参数名均为内部逻辑记号：`Eq` 的 `sort` 仅区分内部逻辑域，不新增 Flurry 语言宇宙；`world` 表示查询所依赖的合法实现环境。

| 编号 | 原子模式 | 具体含义与主责 theory | 否定、残余与错误边界 |
|---|---|---|---|
| `A01` | `Eq(sort, a, b)` | 指定逻辑域内的语义相等；主责 `EUF` 及各专门理论 | 语法节点或句柄不同不等于语义值不同 |
| `A02` | `Kind(T, k)` | 语言已定义的类型分类归属；主责 `TYPE` | 仅正式定义为互斥的类别才能互相排除 |
| `A03` | `InUniverse(T, u)` | 既有类型宇宙归属；主责 `TYPE` | 不默认任意两个宇宙之间互为否定 |
| `A04` | `Qualified(T, q)` | 规范类型描述带有指定限定；主责 `TYPE` | 限定载荷另作观察项；仅适用该限定的消去规则 |
| `A05` | `HasSlot(T, s)` | 指定字段、元组位置或变体存在；主责 `TYPE`/`SEQ` | `s` 明确区分选择器种类；开放或未知信息不得判为缺失 |
| `A06` | `HasHeadShape(n, h)` | 保留的 normal-form 对象 `n` 具有来源头 `h`；主责 `MATCH` | 不是任意工厂函数的逆运算；不得沿语义等式盲目传递 |
| `A07` | `Matches(d, x, p)` | 在域 `d` 中对象 `x` 满足模式 `p`；主责 `MATCH`/`SEQ`/`BV` | 成功绑定通过操作证据另给；否定绝不产生绑定 |
| `A08` | `Compatible(d, a, b)` | 类型或值域内的部分信息相容；主责 `REL` | 不是等式，绝不取传递闭包 |
| `A09` | `Subtype(A, B)` | 语言已定义的方向性类型关系；主责 `REL` | 不从显式转换推导，也不自动生成容器协变 |
| `A10` | `Implements(x, t, world)` | 主体在环境 `world` 中满足指定 trait 实例 `t`；主责 `TRAIT` | 否定必须具备完整且有效的候选空间排除依据 |
| `A11` | `NotSized(T, target)` | 适用表示在 `target` 上依赖值信息决定大小；主责 `LAYOUT` | 未知输入不得判为真；非法或不适用表示报 `IllFormed` |
| `A12` | `IntLe(a, b)` | 数学整数上的小于等于关系；主责 `INT` | 与可能溢出的机器定宽整数语义严格分开 |
| `A13` | `IntCongruent(a, r, m)` | 正常数模数 `m` 下的同余关系；主责 `INT` | 未知或非正 `m` 不在定义域内；可降为带整数见证的线性等式 |
| `A14` | `BVUnsignedLe(a, b, w)` | 已知正宽度 `w` 的同宽无符号比较；主责 `BV` | 宽度未知或操作契约不足时保留残余 |
| `A15` | `BVSignedLe(a, b, w)` | 已知正宽度 `w` 的同宽有符号比较；主责 `BV` | 严禁与无符号解释混用 |
| `A16` | `RowContains(k, R, l)` | 种类为 `k` 的行 `R` 包含标签 `l`；主责 `ROW` | 开放尾部未知时不得判为缺失；自身不提供 handler 路由 |
| `A17` | `RowSubset(error, R, S)` | 唯一错误行之间的包含关系；主责 `ROW` | 不自行产生值转换；绝不用于通用效应嵌入 |
| `A18` | `RowDisjoint(error, R, S)` | 唯一错误行之间没有共同标签；主责 `ROW` | 可选派生关系；不用于决定 handler 处理层次 |
| `A19` | `PredicateCall(def, args, deps)` | 稳定且准入的可执行命题调用；主责 `PRED` | 可凭已知事实、定义展开或阶段求值推进；缺乏规则不等于假 |

**目录设计的两项补充说明**：

- `A13`（同余）与 `A18`（错误行不相交）在逻辑上均可归约到其他核心公式；将它们列入目录是为了稳定实现接口与职责边界，而不是宣称它们在逻辑上不可由其余原子定义。
- `A17` 仅适用于具有唯一标签集合语义的 **error 行**，绝不可套用于 scoped **effect 行**作为通用子集公理；效应行的嵌入必须保留同标签 occurrence 顺序与处理层路由。

### 按逻辑域分组的原子依赖与缓存键边界

为了避免增量编译和分支切换时复用失效结论，每组原子在内部必须显式绑定对应的外部语义依赖：

| 原子分组 | 包含编号 | 必选外部依赖键 | 禁止跨键复用示例 |
|---|---|---|---|
| 通用相等 | `A01` | 逻辑 `sort`、作用域 guard | 禁止将某分支局部相等跨分支复用 |
| 类型结构与宇宙 | `A02`–`A05` | 类型声明身份、泛型替换表 | 禁止忽略外层容器实例环境复用内部槽信息 |
| 形态匹配与方向关系 | `A06`–`A09` | 保留头来源、局部绑定作用域 | 禁止沿 `Eq` 无条件传播 `HasHeadShape` |
| Trait 实现 | `A10` | 可见实现环境 `world`、完整 trait 实参 | 新增或修改可见 `impl` 后必须失效旧结果 |
| 物理布局 | `A11` | 目标平台 `target`、布局属性配置 | 禁止将 64 位目标下的固定大小／尺寸结论复用到 32 位目标 |
| 数学整数与定宽位向量 | `A12`–`A15` | 精确宽度 `w`（BV）、无溢出桥接前提 | 禁止混淆有符号 `A15` 与无符号 `A14` 比较 |
| 行类型 | `A16`–`A18` | 行种类 `k`（error vs effect）、开放尾部绑定 | 禁止在开放尾部未闭合时缓存缺失结论 |
| 可执行谓词 | `A19` | 谓词定义 `def`、完整实参 `args`、语义依赖 `deps` | 禁止为依赖可变状态的普通 bool 注册 `A19` 缓存键 |

### 项与操作的职责区分

为避免求解器内部职责混杂，必须明确区分**原子**、**项**与**操作**三类实体：

| 类别 | 典型代表 | 核心约束 |
|---|---|---|
| 原子 | `Eq`、`Kind`、`HasSlot`、`IntLe` 等 A01–A19 | 表达可参与布尔推理与冲突解释的基本命题 |
| 项（Term） | 字段类型、布局大小／对齐、列表长度、限定载荷、关联类型 | 其形成必须先满足各自前提；唯有合法形成之后才能进入 `Eq` 或其他原子 |
| 操作（Operation） | trait 实现选择、接收者适配、值构造、行 `split`、效应 `embedding` | 除可能产出布尔事实外，还必须返回具体来源、类型替换、载荷映射或路由表，绝不能只留下 `true`/`false` |

下表进一步细化常见观察项的形成前提与非法行为边界：

| 观察项 | 必须先确立的形成前提 | 前提缺失时的正确处置 |
|---|---|---|
| `field_type(T, name)` | `HasSlot(T, field(name))` 为 `Entailed` | 拒绝形成观察项，报告 `IllFormed` 或保留前置义务 |
| `tuple_elem_type(T, idx)` | `Kind(T, tuple)` 且 `0 <= idx < tuple_len(T)` | 不得产出自由类型项参与 `Eq` |
| `size_of(T, target)` / `align_of(T, target)` | `T` 具备合法固定运行时表示且无按值布局环 | 纯编译时类型或布局环报 `IllFormed`；`NotSized` 报无固定大小错误 |
| `seq_head(s)` / `seq_index(s, i)` | 序列非空（`len(s) >= 1`）或 `0 <= i < len(s)` | 越界报 `IllFormed`，符号长度未确立时保留前提义务 |
| `assoc_type(x, trait_app, name)` | `Implements(x, trait_app, world)` 且选定唯一实现来源 | 携带来源与替换；来源未决时不按同名合并 |

### 原子注册与审计规范

求解器架构应采用受控的原子注册表。每一种核心原子在登记时，必须完整记录以下八项元数据：

1. **Sort 签名**：各操作数所属的逻辑域；
2. **良定义域（Well-formedness Domain）**：形成该原子前必须确立的前提条件；
3. **具体解释（Concrete Semantics）**：全部输入确定时的精确真值定义；
4. **正负传播规则**：当该原子被赋为正文字或负文字时，可以可靠推出的推论；
5. **依赖身份（Dependency Identity）**：参与增量缓存键与失效判定的外部依赖（如 `target`、`world`）；
6. **冲突解释格式**：发生矛盾时如何构造最小且可审计的前提子句；
7. **覆盖片段**：在哪些输入范围内保证完备决策；
8. **残余条件**：何种情况下必须停止推进并输出 `Unknown` 及残余摘要。

当语言新增公开谓词时，应当**优先尝试将其展开到已有观察项与核心原子公式**；只有当新语义确实需要独立的理论关系、传播规则或冲突解释机制时，才允许向核心目录新增原子类别。

以下示例展示了新增公开查询时的审计决策路径：

| 候选新查询 | 推荐实现方式 | 理由 |
|---|---|---|
| `is_same_size(A, B)` | 展开为 `Eq(Int, size_of(A, target), size_of(B, target))` | 直接复用 `A01` 与带前提布局观察项，不膨胀核心目录 |
| `is_byte_aligned(T)` | 展开为 `Eq(Int, align_of(T, target), 1)` | 直接复用 `A01` 与对齐观察项 |
| `is_even(n)` | 展开为 `IntCongruent(n, 0, 2)` | 直接复用 `A13` 正常数模数同余原子 |
| 全新独立理论关系（如新行种类） | 经语言规范审计后登记新原子编号与全部八项元数据 | 已有原子无法无损表达其专属传播与冲突解释规则 |

### 最低验收矩阵

任何原子类别的实现都不得仅靠一条“正例通过”的测试来宣称可靠。每个原子至少应通过以下六类测试覆盖：

| 验收维度 | 验证目标 | 典型边界用例示例 |
|---|---|---|
| 正例（Positive） | 在充分前提下可靠推导为 `Entailed` 并给出有效解释 | `Word == u32`、`is_tuple(Tuple<u32, u32>)` |
| 负例（Negative） | 在存在合法源语义反例时给出 `NotEntailed` 或在矛盾时给出冲突解释 | `RegisterId == u32`、`valid_slot(4, 4)` |
| 输入不足（Insufficient Input） | 参数或尾部开放时保持残余／`Unknown`，不误判为假 | 未知泛型 `T` 上查询 `HasSlot(T, field("x"))` 或 `NotSized(T, target)` |
| 前提非法（Ill-Formed） | 越出定义域或前提不成立时报告 `IllFormed`，不被否定号掩盖 | 对纯编译时类型调用 `size_of` 或对未知模数 `m <= 0` 调用同余 |
| 作用域变化（Scope Change） | 切换分支、实现环境 `world` 或目标平台 `target` 时不复用失效结论 | 32 位与 64 位目标之间切换指针大小缓存；新增 `impl` 后重验 `A10` |
| 回退恢复（Backtracking） | 在 CDCL(T) 决策回溯后完整恢复等价类、索引表与队列状态 | 某分支假设 `T == u32` 导致冲突并回退后，原等价类不残留合并边 |

### 常见语义误区速查

在设计标准库公开谓词或审查编译器 PR 时，以下五条常见误区必须严格排查：

1. **误把“大小已知”当作“可按位复制（`Copy`）”**：固定大小是表示性质（`A11`），`Copy` 是资源行为能力（`A10`）；一个持有堆句柄的 `struct` 同样具有固定大小，却绝非可按位复制。
2. **误把“开放尾部未见标签”当作“标签缺失”**：对含开放行变量的 `RowContains(k, R, l)`，只能保留残余，不能推出 `not RowContains`。
3. **误把“语法节点不同”当作“语义不等”**：两个不同名字的 `typealias` 或泛型实参表达式可能指向同一语义类型，必须由 `EUF` 依据规范身份判断。
4. **误把“`newtype` 底层是整数”当作“具备整数分类”**：`newtype` 独立于底层类型的标量分类轴。
5. **误把“实现搜索暂无结果”当作“`not Implements`”**：只有封闭且完整排除候选空间后才能建立 trait 否定。

### 错误行原子与效应行原子的边界对比

`A16`、`A17`、`A18` 都归属 `ROW` 理论，但在 `error` 行与 `effect` 行上的适用范围存在硬性边界：

| 原子编号与模式 | 适用于 `error` 行？ | 适用于 `effect` 行？ | 核心语义边界 |
|---|---|---|---|
| `A16`：`RowContains(k, R, l)` | 适用 | 适用 | 开放尾部未知时不得判缺失；在 `effect` 行上绝不替代 handler 路由证据 |
| `A17`：`RowSubset(error, R, S)` | 适用 | **禁止** | 仅表达唯一错误行的集合包含；不自动产生值转换，绝不可作为 scoped effect 行的通用子集公理 |
| `A18`：`RowDisjoint(error, R, S)` | 适用（可选派生） | **禁止** | 仅表达唯一错误行无共同标签；不用于决定多层效应 handler 的作用域层次 |

同理，在位向量比较原子 `A14`（`BVUnsignedLe`）与 `A15`（`BVSignedLe`）中，同一个 8 位位串 `0xFF` 在无符号解释下大于 `0x01`，在二补码有符号解释下则等于 `-1` 而小于 `0x01`；两者在注册表中具有完全独立的语义解释，绝不允许交叉复用传播结论。

### 原子目录与其余 PTC 章节的衔接

- 若需了解每个原子所属 theory 模块（`EUF`、`TYPE`、`MATCH/REL`、`TRAIT`、`LAYOUT`、`INT`、`SEQ`、`ROW`、`BV`、`PRED`）的具体传播算法、复杂度与残余策略，请继续阅读[PTC 理论求解器](theory-solvers.md)；
- 若需了解这些原子如何经由 CDCL(T) 协调层、activation guard 与联合模型验证组合成最终的四值查询结果，请阅读[PTC 组合、证明与诊断](solver-protocol.md)；
- 若需了解控制流分支如何在不同出现位置注入和恢复原子事实，请阅读[出现位置与分支事实](occurrence-typing.md)；
- 若需查阅四值结果（`Entailed` / `NotEntailed` / `Unknown` / `IllFormed`）与阶段检查总览，请返回[PTC 总览](index.md)。

维护原子目录时，任何新增核心原子类别都必须同步更新上述四篇规范中的职责映射与验收测试矩阵，确保实现与文档保持一致。
