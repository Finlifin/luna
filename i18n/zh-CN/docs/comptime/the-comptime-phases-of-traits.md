# Trait 的 comptime/runtime 两相

**语言：** [English](../../../../docs/comptime/the-comptime-phases-of-traits.md) · 简体中文

## Intro

在 Flurry 中，同一个类型往往既会出现在编译时计算中（参与类型变换、配置解析、常量求值、模式展开与 query 缓存键比较），也会出现在运行时程序中（参与真实数据结构操作与硬件计算）。然而，同一接口在两个执行阶段所需的具体实现、数据访问方式甚至关联类型并不总是相同——例如运行时比较可能操作指针引用与机器指令，而编译时比较则必须在无指针的值引用语义下由 `ComptimeVm` 完成。

为了在保持单一且一致的名义类型系统的同时支持两阶段协议，Flurry 将两个维度清晰解耦：

1. **Trait 成员的 phase 归属（`runtime phase` vs `comptime phase`）**：决定该成员是由普通 `impl` / `derive` 兑现，还是由 `comptime impl` / `comptime derive` 兑现。普通 `trait` 使用成员属性 `^attrs.comptime_phase` 区分两相；`pure comptime trait` 则将整份接口限定为仅包含 `comptime phase` 成员。
2. **函数自身的执行阶段（`fn` vs `comptime fn`）**：决定该函数在调用时于哪个执行阶段运行，以及其各个形参是否携带 `comptime` 标注。

因此，检查任何一次 trait 成员调用时，编译器都必须同时验证两件事：所需成员属于哪一相并已由对应的 `impl` 或 `comptime impl` 兑现，以及被调函数和实参满足各自的执行阶段契约。

## 语法

以下产生式复用[全局语法](../../../../docs/grammar/syntax)中的定义、属性、参数、子句与关联项：

~~~text
trait_def -> (pure comptime)? trait id (:- expr)? clauses? { (assoc_decl | definition | statement)* }
impl_trait_def -> comptime? impl expr for expr clauses? { (assoc_decl | definition | statement)* }
derive_def -> comptime? derive expr for expr clauses?
attr_def -> ^expr definition
function -> pure? comptime? inline? (unsafe | spec | verified | atomic)? fn id ( parameter* ) (-> result)? clauses? (block | (= expr))?
~~~

各语法标记的精确含义如下：

| 语法形式 | 含义与归属 |
| --- | --- |
| 普通 `trait T { ... }` 中无属性成员 | 默认属于 **runtime phase**，由普通 `impl` / `derive` 兑现 |
| 普通 `trait T { ... }` 中带 `^attrs.comptime_phase` 成员 | 属于 **comptime phase**，由 `comptime impl` / `comptime derive` 兑现（经 `use attrs.comptime_phase;` 导入后可简写为 `^comptime_phase`） |
| `pure comptime trait T { ... }` | 将整份接口限定为仅含 **comptime phase** 成员；所有成员只能由 `comptime impl` / `comptime derive` 兑现 |
| `impl` / `derive` | 兑现目标 trait 的 **runtime phase** |
| `comptime impl` / `comptime derive` | 兑现目标 trait 的 **comptime phase** |

关于 `pure comptime trait` 中 `pure` 关键字的词义边界：这里的 `pure` 表示 **only（仅限）**，即“该 trait 仅包含 comptime phase”，**绝不是函数纯度（`pure comptime fn`）或无副作用承诺**。该修饰只用于 `pure comptime trait` 组合，不引入单独的 `comptime trait` 或 `pure trait` 声明语法。

## 正式定义

### 为什么同时支持“单 trait 两相”与“双轨 `pure comptime trait`”

在设计标准库与编译器协议时，仅靠其中一种方案都会导致明显的工程摩擦：

1. **为什么需要双轨 `pure comptime trait`**：对于用户会直接以同名调用的核心操作（如 `x.eq(y)`、`x.hash()`、`opt.is_some()`、`res.is_ok()`），同一个类型（如 `bool`、`str`、`?T`、`!E T`）既会在 runtime 中调用，也会在 comptime 中调用。如果强行塞进同一份 trait，同一成员表内无法同时用相同的名字注册两个不同签名／不同接收者（`*self` vs `self`）的方法，结果就会被迫发明丑陋的 `comptime_is_some`、`comptime_eq` 等带前缀方法名。使用独立的 `pure comptime trait` 配合 comptime 语境优先层规则，让用户在两个阶段都自然书写同一个干净的方法名，同时保持两份接口身份与契约彻底独立。
2. **为什么仍保留单 trait 两相（`^attrs.comptime_phase`）**：对于编译器内部协议（例如模式视图、变参收集器、定制反射钩子等方法并不由用户直接按同名调用的协议），把一套协议强行拆成两份毫无关联的 trait 反而会让协议定义与一致性检查碎片化。通过在同一 trait 内对 comptime 成员标注 `^attrs.comptime_phase`，既能共享只读签名级关联类型，又能在统一的 coherence 体系内保证两相实现保持严格互补。

### Phase 归属与函数执行阶段的正交性

成员的 trait phase 归属与函数自身的执行阶段是两个彼此独立、分别检查的属性：

1. **Trait phase 归属**：
   - 在普通 `trait` 中，未标注 `^attrs.comptime_phase` 的关联项与方法归属于 `runtime phase`；标注了 `^attrs.comptime_phase` 的关联项与方法归属于 `comptime phase`。
   - 在 `pure comptime trait` 中，所有接口成员（包括方法、关联项与默认成员）天然全部归属于 `comptime phase`。
2. **函数执行阶段**：
   - 方法签名前的 `comptime fn` 与普通 `fn` 独立决定该函数体的执行阶段；参数前的 `comptime` 独立决定单个形参的阶段。
   - **默认 runtime phase 方法完全可以包含 `comptime` 参数**——例如 `Splice.splice(comptime data: Self)`、`LiteralInto.literal_into` 或 `ConcatPatternView.concat_pattern_view_prefix`——也可以在需要时声明为在编译时求值的辅助函数。编译器绝不会因为某个方法带有 `comptime` 参数或 `comptime` 关键字，就暗自将其从 runtime phase 改归到 comptime phase。

两相的兑现彼此严格独立：
- 一个类型可以只提供 `impl`（仅支持 runtime phase）、只提供 `comptime impl`（仅支持 comptime phase），或者同时提供两者。
- **未实现的相绝不会因为另一相已存在就被视作可用**，编译器也绝不把“尝试执行某相失败”当作“悄悄改选另一相”的触发条件。

下表汇总了 phase 归属与函数执行阶段的合法配合关系：

| 声明位置与标注 | Trait phase 归属 | 兑现入口 | 典型用途 |
| --- | --- | --- | --- |
| 普通 `trait` 中普通 `fn m(*self, x: T)` | runtime phase | `impl` / `derive` | 常规运行时多态接口 |
| 普通 `trait` 中普通 `fn m(*self, comptime idx: usize)` | runtime phase | `impl` / `derive` | 依赖编译期结构参数的运行时方法（如 `Splice`、模式视图） |
| 普通 `trait` 中 `^attrs.comptime_phase comptime fn m(self)` | comptime phase | `comptime impl` / `comptime derive` | 编译器协议（如单 trait 两相模式视图、变参收集器）的编译期侧 |
| `pure comptime trait` 中 `comptime fn m(self)` | comptime phase | `comptime impl` / `comptime derive` | 用户在编译期直接调用的同名方法协议（如 `ComptimeEq`、`ComptimeHash`、`ComptimeOptionalOps`） |

### 仅含 comptime phase 的接口（`pure comptime trait`）

`pure comptime trait` 为只在编译期提供的协议建立独立、明确的名义身份，遵守以下规则：

1. **全员归属 comptime phase**：其所有方法、关联项与默认实现自动归入 comptime phase，无需逐项重复书写 `^attrs.comptime_phase`；若仍显式重复标注该属性，语义保持不变。
2. **禁止混入 runtime phase 成员**：无法通过任何属性或语法向 `pure comptime trait` 添加 runtime phase 成员。
3. **显式 `comptime impl` / `comptime derive` 兑现**：实现必须显式使用 `comptime impl`，派生必须显式使用 `comptime derive`。普通 `impl` 或 `derive` 不能为 `pure comptime trait` 建立“空的 runtime 相”，也不会被编译器自动改写为 `comptime impl`。
4. **父接口要求保持阶段严密**：当 `pure comptime trait Sub :- Super` 声明父接口时，所需父接口证据必须在 comptime phase 下取得；编译器绝不会因为普通父 trait `Super` 被 `pure comptime trait` 引用，就自动为 `Super` 凭空补出一份 comptime 实现。
5. **不隐式改写函数执行阶段或纯度**：
   - `pure comptime trait` 不会隐式把接口内的普通 `fn` 改写成 `comptime fn`；要在编译期执行的方法，仍须在签名中显式写出 `comptime fn`。
   - 参数阶段、无指针值引用语义、资源约束以及实际编译期副作用均按函数签名本身照常检查。
   - `pure comptime trait` 绝不给方法隐式附加 `pure` 承诺，不要求方法或实现无副作用，更不会使其调用结果自动进入缓存。
6. **与普通两相 trait 共存**：引入 `pure comptime trait` 并不废除普通 `trait` 的两相机制；对于编译器协议等方法不直接由用户按同名调用的混合接口，仍推荐采用单 trait 两相策略。

### 同名方法的 comptime 来源优先级

当同一个类型同时存在于 runtime 与 comptime 两个世界、且用户会以**完全相同的方法名**调用操作（例如 `eq`、`ne`、`hash`，以及可选类型 `?T`、错误限定类型 `!E T` 和 `str` 的常用方法）时，Flurry 的标准组织方式是**双轨独立 trait 策略**：

- 分别定义一份普通 runtime `trait` 与一份独立的 `pure comptime trait`，两者提供相同的方法名（**不添加 `comptime_` 前缀**），也不在同一个 trait 的成员表中用两个 phase 注册同名方法。
- 两份 trait 的名义身份、关联项与契约彼此完全独立；可选类型和错误限定类型的两阶段同名方法采用这一组织方式，而不是为它们建立同名的跨阶段固有方法。

当用户在 **comptime 上下文**中发起**未显式指定接口**的方法调用（例如 `value.is_some()`）时，编译器按以下四条确定性规则消解 trait 成员来源：

1. **两层来源分桶**：按普通词法可见性、泛型约束能力、接收者主体类型与完整接口实例，收集所有合法的候选 trait 成员来源。
   - **优先层**：所有来自 `pure comptime trait` 的可用实现；
   - **后续层**：所有来自普通 trait（非 `pure comptime trait`）的可用实现。
   - 分层**仅**取决于 trait 声明是否为 `pure comptime trait`，绝不依赖 trait 名称、是否以 `Comptime` 开头、导入先后顺序或源码定义顺序。
2. **层内唯一性与歧义保护**：
   - 若优先层恰好有**唯一**合法来源，立即固定该来源及其完整接口实例；
   - 若优先层中存在**两个及以上**不同的 trait 来源，直接报告**歧义错误**，要求调用方通过 `.as(Trait)` 显式指定视角或补充足够的类型证据。**不同 trait 之间绝不比较 implementation 结构精度来强行消歧。**
3. **未决竞争者等待，禁止把未知当作不存在**：
   - 若优先层中存在尚未决的竞争者（例如涉及未实例化泛型参数、查询状态为 `Unknown`、资源预算耗尽或尚未完成的实例化），本次成员查找必须等待或传播对应错误，**严禁把未决状态当作“优先层无候选”而滑落到后续层**。
   - 仅当优先层确定没有任何合法来源且不存在任何未决竞争者时，才按原有普通规则继续考察后续层。
4. **选定来源后不跨 trait 回退**：
   - 来源一旦确定，在该 trait 内部仍按统一的结构精度与 coherence 规则选择最精确实现。
   - 若随后发现该来源缺少所需 phase、方法签名不匹配、契约校验失败或执行失败，必须直接针对该选定来源报错，**绝不允许回退到普通 trait 的同名方法试图让调用通过**。

围绕上述优先级规则，必须严守五条关键边界：

- **定位准确**：这是针对**非限定 trait 成员来源**的确定性分层规则，不是跨 trait 的实现特化，也不改变字段访问、类型固有方法与词法名称的既有查找优先级。普通 trait 中逐项标注 `^attrs.comptime_phase` 的成员**不会**自动升入优先层。
- **显式视角与具名绑定跳过竞争**：`value.as(Trait).method()` 已显式指定来源，不参加两层优先级竞争（但仍须检查其 phase 与函数执行阶段合法）。同样，`T :- Trait` 约束、父 trait 要求、具名关联项投影 `T.as(Trait).Assoc` 以及绑定到具体接口的语法协议，均严格保持原接口名义身份，绝不暗中替换为另一份同名协议。缓存 `Eq`/`Hash`、运算符等编译器入口如需使用 comptime 接口，必须显式绑定对应完整 trait，绝不凭方法名字自动配对两份接口。
- **上下文由当前表达式求值阶段决定**：判定是否处于 comptime 查找上下文，看的是**当前表达式的实际求值阶段**，而非最外层函数头。runtime 函数体内的 `comptime { ... }` 或 `const` 初始化子表达式按 comptime 规则查找；反之，在 comptime 函数中经 `'(...)` 引用的、留待 runtime 执行的代码片段仍按 runtime 规则查找其成员调用。在 runtime 上下文中，成员查找**绝不使用** `pure comptime trait` 来填补缺失能力。
- **泛型定义端来源锁定**：泛型定义只使用定义点合法可见、已知或待完成的能力。成员来源一旦在定义端固定，后续所有具体实例化都必须忠实兑现该固定来源——绝不能因为某个具体类型实参后来暴露了另一份 `pure comptime trait` 实现，就回头重新解释已经检查完毕的调用。

#### 非限定方法查找状态决策表（comptime 上下文）

在 comptime 表达式中解析未显式指定接口的 `receiver.method(...)` 时，trait 成员来源消歧遵循下表所示的完备决策矩阵：

| 优先层（`pure comptime trait`）状态 | 后续层（普通 `trait`）状态 | 编译器动作 |
| --- | --- | --- |
| 恰好 1 个合法来源，且无未决竞争者 | 任意 | **固定优先层唯一来源**，在该 trait 内按结构精度选择 impl |
| $\ge 2$ 个不同的合法来源 | 任意 | **立即报歧义错误**，要求 `.as(Trait)` 显式消歧（不跨 trait 比精度） |
| 存在 $\ge 1$ 个未决竞争者（`Unknown` / 待实例化 / 预算未决） | 任意 | **挂起等待或传播错误**；严禁将其当作“不存在”而滑落到后续层 |
| 0 个合法来源，且 0 个未决竞争者 | 恰好 1 个合法来源 | 选定后续层该普通 trait 来源，再检查所需 comptime phase 与函数阶段 |
| 0 个合法来源，且 0 个未决竞争者 | $\ge 2$ 个不同来源 | 报普通 trait 查找歧义错误 |
| 0 个合法来源，且 0 个未决竞争者 | 0 个合法来源 | 报未找到对应方法错误 |

而在 **runtime 表达式**上下文中，优先层根本不参与非限定成员查找——`pure comptime trait` 绝不用于填补运行时缺失的能力。

### 两种组织策略的工程选型对照

在设计标准库与第三方包接口时，可按以下决策表快速决定采用“双轨 `pure comptime trait`”还是“单 trait 两相”：

| 判断条件 | 推荐策略 | 代表案例 |
| --- | --- | --- |
| 用户会在 comptime 与 runtime 中直接以**相同方法名**调用（且接收者形态可能不同，如 `*self` vs `self`） | **双轨独立 trait**（普通 `trait` + `pure comptime trait`，方法名不加 `comptime_` 前缀） | `builtin.Eq` / `meta.ComptimeEq`、`builtin.Hash` / `meta.ComptimeHash`、`OptionalOps` / `ComptimeOptionalOps` |
| 方法主要作为编译器协议钩子由语法脱糖调用，不需要用户以同名直接调用 | **单 trait 两相**（同一 trait 上用 `^attrs.comptime_phase` 标注 comptime 成员，`impl` 与 `comptime impl` 互补兑现） | 自定义混合模式视图、变参收集器、跨相共享只读关联类型的协议 |
| 接口仅服务于编译期反射、元编程或构建配置，在 runtime 完全没有对应含义 | **单独的 `pure comptime trait`** | 仅编译期元数据检查协议、编译期诊断格式化接口 |
| 接口仅服务于运行时计算或外部 I/O，即使其中某些方法接收 `comptime` 参数 | **普通 runtime `trait`**（不加 `^attrs.comptime_phase`） | `Splice`、`LiteralInto`、常规运行时集合与 I/O trait |

### 关联项与跨相共享

Trait 中的关联项（关联类型 `assoc Name: Type` 与关联常量）同样根据是否标注 `^attrs.comptime_phase` 区分所属 phase：

1. **只读签名级跨相引用**：在普通两相 trait 中，默认 runtime phase 声明的只读签名级关联依赖（例如关联类型或编译时关联常量）可以被同一 trait 中 `comptime phase` 成员的签名直接引用。
2. **互补实现一致性**：当同一个主体类型与完整 trait 实例同时提供 `impl` 与 `comptime impl` 时，所有跨相共享的关联项必须给出完全一致的解析结果；不一致直接报编译错误。
3. **共享关联项不打破阶段隔离**：共享签名级关联依赖绝不会让另一相的方法自动变得可调用，也不会把运行时对象的字段内容变成编译时常量。
4. **独立关联项互不干扰**：当两相分别需要不同类型（例如 runtime 侧产出机器元素类型 `Element`，comptime 侧产出编译期类型 `ElementComptime`）时，在 comptime 侧关联项显式标注 `^attrs.comptime_phase`，即可由 `comptime impl` 独立指定。

### 共同实现关系与共享 Coherence

在同一个普通两相 trait 内部，runtime phase 与 comptime phase 并非两套割裂的实现表，而是**共享同一个实现世界、同一套结构精度偏序与同一套[一致性检查（coherence）](../traits/coherence.md)**：

- **禁止跨相重叠冲突**：不能以“一个是 `impl`、另一个是 `comptime impl`”为由，允许两个同精度实现产生重叠冲突。
- **独立接口互不构成互补**：上述共享互补关系仅限**同一 trait 的两相之间**。一个 `pure comptime trait` 只有 comptime phase，它与另一份普通 trait 中的同名成员分属两套完全独立的接口，彼此不构成互补实现关系，也不要求两份接口的关联项结果相同。
- **互补相合并与缺相禁回退**：归一头（normalized head）和适用条件完全相同的 `impl` 与 `comptime impl` 自动合并为同一条实现关系的互补 phase 部分。查询系统首先按统一的结构精度选出唯一最精确的实现关系，再检查该关系是否提供了调用所需的 phase——**若选中的最精确实现关系缺少所需 phase，必须直接诊断缺相错误，绝不因为缺相而退回到精度更粗的通配实现**。
- **静态作用域与 `loose` 开放定义**：静态作用域内的实现按常规顺序检查；`loose` 环境（如 `comptime` 块）中生成的开放实现遵循线性可见性，并在整体实例化时与所属静态作用域内已有实现一起接受最终 coherence 核验（详见[Normalization 与 instantiation](./normalization-and-instantiation.md#开放定义与-loose-内的局部实现)）。

### `Eq`、`Hash`、`Splice` 与编译器协议的分相策略

下表总结了 Flurry 内置库与编译器协议的两相设计准则：

| 协议类别 | Phase 与阶段安排 | 在编译时计算中的作用与设计理由 |
| --- | --- | --- |
| `builtin.Eq` / `builtin.Hash` 与 `meta.ComptimeEq` / `meta.ComptimeHash` | **双轨独立 trait**：runtime 普通 trait + 独立 `pure comptime trait`（方法名均为 `eq` / `ne` / `hash`，不加 `comptime_` 前缀） | 用户会在两阶段直接以同名调用比较与哈希；编译期 query 缓存键显式绑定 `meta.ComptimeEq` / `meta.ComptimeHash` 的声明身份，`meta.prelude` 默认导出编译时接口 |
| `Splice` | **默认 runtime phase**，方法为 `fn splice(comptime data: Self) -> RuntimeTarget` | 接收 comptime 源值、实例化并返回 runtime 目标值（自动派生边界见[跨阶段值传递](./quoting-and-splicing.md#有限自动派生limited-auto-derivation)） |
| 编译器内部协议（如模式视图、变参收集器等不直接由用户同名调用的协议） | **优先单 trait 两相**：在同一 trait 上用 `^attrs.comptime_phase` 声明 comptime phase 成员，分别用 `impl` 与 `comptime impl` 兑现 | 避免为非用户直调的协议成倍分裂 trait 数量，由编译器按上下文阶段自动路由至 runtime phase 或 comptime phase |

需注意两点额外边界：
- `ComptimeEq` / `ComptimeHash` 服务于编译期值比较与 query 缓存键索引，**不等同于 PTC 的逻辑相等证明**。
- 缓存消费者显式绑定 `meta.ComptimeEq` / `meta.ComptimeHash` 的声明身份；绑定到 runtime 接口 `builtin.Eq` / `builtin.Hash` 不会自动改绑到编译时接口；所绑定成员的 comptime phase、函数执行阶段与实现条件均须完整检查。

## 常见示例

### 双轨同名方法：可选类型在两阶段调用 `is_some`

下面的例子展示了同一类型 `?T` 如何通过普通 `trait` 与 `pure comptime trait` 在两个阶段提供同名方法：

~~~flurry
trait OptionalOps where T {
    fn is_some(self) -> bool;
}

pure comptime trait ComptimeOptionalOps where T {
    comptime fn is_some(self) -> bool;
}

impl OptionalOps<T> for ?T where T {
    fn is_some(self) -> bool = self match {
        _? => true,
        null => false,
    }
}

comptime impl ComptimeOptionalOps<T> for ?T where T {
    comptime fn is_some(self) -> bool = self match {
        _? => true,
        null => false,
    }
}

fn runtime_check(value: ?bool) -> bool { value.is_some() }
comptime fn compiletime_check(value: ?bool) -> bool { value.is_some() }

comptime fn explicit_check(value: ?bool) -> bool {
    value.as(ComptimeOptionalOps<bool>).is_some()
}
~~~

这段代码演示了三类查找路径：
- `runtime_check` 处于 runtime 上下文，非限定调用 `value.is_some()` 仅考察普通 trait，解析到 `OptionalOps`；
- `compiletime_check` 处于 comptime 上下文，优先层包含 `ComptimeOptionalOps`，唯一命中并固定来源；
- `explicit_check` 使用 `.as(ComptimeOptionalOps<bool>)` 直接指定接口身份，完全跳过同名优先级竞争。

即使 `bool` 在两阶段都存在，编译器也绝不会在 comptime 中隐式执行 runtime 的 `OptionalOps.is_some`。此外，如果同一作用域中又引入了另一份同样适用于 `?bool` 的 `pure comptime trait ExtraOptionalOps` 且也定义了 `is_some`，那么 `compiletime_check` 中的非限定调用 `value.is_some()` 会直接报歧义错误——优先层绝不随意任选其一。

### 单 trait 两相与跨相共享关联类型

下面的 `ReadCode` 在同一份 trait 中同时包含默认 runtime phase 成员、标注了 `^comptime_phase` 的 comptime phase 成员，以及跨相共享的只读签名关联类型 `Code`：

~~~flurry
use attrs.comptime_phase;

trait ReadCode {
    assoc Code: Type = u32;

    fn read_code(*self) -> Code;

    ^comptime_phase
    comptime fn static_code(self) -> Code;
}

struct DeviceTag {
    code: u32,
}

impl ReadCode for DeviceTag {
    fn read_code(*self) -> u32 {
        self.code.*
    }
}

comptime impl ReadCode for DeviceTag {
    ^comptime_phase
    comptime fn static_code(self) -> u32 {
        self.code
    }
}

test {
    let runtime_tag = DeviceTag { code: 7 }
    let comptime_tag = comptime {
        let tag = DeviceTag { code: 42 }
        tag.static_code()
    }
    println("{} {}", runtime_tag.read_code(), comptime_tag);
}
~~~

运行测试输出 `7 42`：
- `read_code` 属于默认 runtime phase，由 `impl ReadCode for DeviceTag` 兑现（注意 runtime 方法使用 `*self` 指针接收者与 `self.code.*`）；
- `static_code` 带有 `^comptime_phase` 属性，属于 comptime phase，由 `comptime impl ReadCode for DeviceTag` 兑现（注意 comptime 方法遵循无指针值引用语义，写为 `self` 与 `self.code`）；
- 两份互补实现共享关联类型 `Code = u32`。如果删除 `comptime impl ReadCode for DeviceTag`，编译期调用 `tag.static_code()` 会直接因缺少 comptime phase 实现而报错，不会拿 runtime phase 顶替。

### 两相分别声明不同关联类型与携带 `comptime` 参数的 runtime 方法

当一个混合协议在两个阶段需要各自独立的关联类型时，也可以直接在关联项上标注 `^comptime_phase`。下面是自定义混合协议示例（内置列表模式协议已分别采用 runtime trait 与 `pure comptime trait ComptimeListPatternView`，两者各自使用同名方法与 `Element`）：

~~~flurry
use attrs.comptime_phase;

trait ListPatternView {
    assoc Element: Type;
    fn list_pattern_view_get_len(*self) -> usize;
    fn list_pattern_view_get_element(*self, comptime index: usize) -> Element;

    ^comptime_phase
    assoc ElementComptime: Type;
    ^comptime_phase
    comptime fn list_pattern_view_get_len_comptime(self) -> usize;
    ^comptime_phase
    comptime fn list_pattern_view_get_element_comptime(self, index: usize) -> ElementComptime;
}
~~~

请特别注意 `list_pattern_view_get_element(*self, comptime index: usize) -> Element`：虽然它的第二个形参标了 `comptime`，但该方法**未标注 `^comptime_phase`**，因此它严格属于默认 runtime phase，必须在普通 `impl ListPatternView for ...` 中实现。

### 双轨 `Eq` / `ComptimeEq` 同名调用示例

下面的例子演示自定义结构体如何分别通过 `builtin.Eq`（runtime）与 `meta.ComptimeEq`（`pure comptime trait`）在两阶段提供同名 `eq` 方法，且无需发明 `comptime_eq` 前缀：

~~~flurry
struct VersionKey {
    major: u32,
    minor: u32,
}

impl builtin.Eq for VersionKey {
    fn eq(*self, other: *Self) -> bool {
        self.major.* == other.major.* and self.minor.* == other.minor.*
    }
}

comptime impl meta.ComptimeEq for VersionKey {
    comptime fn eq(self, other: Self) -> bool {
        self.major == other.major and self.minor == other.minor
    }
}

fn runtime_same(a: *VersionKey, b: *VersionKey) -> bool {
    a.eq(b)
}

comptime fn comptime_same(a: VersionKey, b: VersionKey) -> bool {
    -- comptime 上下文中非限定调用优先命中 pure comptime trait meta.ComptimeEq
    a.eq(b)
}
~~~

注意接收者与参数形态的自然差异：runtime 侧 `builtin.Eq.eq` 使用指针 `*self` 与 `*Self`，而 comptime 侧 `meta.ComptimeEq.eq` 遵循无指针值语义使用 `self` 与 `Self`。两份接口拥有各自独立的名义身份与契约，编译期 query 缓存显式绑定 `meta.ComptimeEq` / `meta.ComptimeHash` 而绝不与 `builtin.Eq` 混为一谈。

### 表达式级上下文判定示例：runtime 函数内嵌 `comptime` 块与引用代码

下面的例子展示了“上下文由当前表达式求值阶段决定，而非最外层函数头决定”的精确效果：

~~~flurry
fn mixed_stage(runtime_opt: ?bool) -> bool {
    -- 1. 当前处于 comptime 块内：非限定调用优先选中 ComptimeOptionalOps.is_some
    const COMPTIME_PRESENT = comptime {
        let local_opt: ?bool = true;
        local_opt.is_some()
    };

    -- 2. 当前处于 runtime 表达式内：非限定调用选中普通 trait OptionalOps.is_some
    COMPTIME_PRESENT and runtime_opt.is_some()
}
~~~

反之，若在一个 `comptime fn` 中通过 CMTT 引用 `'(runtime_opt.is_some())` 构造一段供运行时执行的代码值，括号内的表达式面向运行时阶段检查，因此其 `is_some()` 同样解析到普通 runtime trait `OptionalOps`，而非 `ComptimeOptionalOps`。

### 泛型定义端来源锁定示例

~~~flurry
trait Labelled {
    ^attrs.comptime_phase
    comptime fn label(self) -> str;
}

pure comptime trait ComptimeLabelled {
    comptime fn label(self) -> str;
}

comptime fn read_label(value: T) -> str where T :- Labelled {
    -- 定义端仅已知 T :- Labelled，来源在此永久锁定为 Labelled
    value.label()
}
~~~

当具体类型 `Item` 同时实现了 `comptime impl Labelled for Item` 与 `comptime impl ComptimeLabelled for Item` 时，调用 `read_label(item)` 依然忠实调用定义端已锁定的 `Labelled.label`，绝不会因为 `Item` 在调用点额外拥有 `ComptimeLabelled` 实现就事后改绑。

### `pure comptime trait` 与父接口约束示例

当 `pure comptime trait` 声明父接口时，父接口的证据必须在 comptime phase 下由对应的 `comptime impl` 提供：

~~~flurry
pure comptime trait ComptimeNamed {
    comptime fn type_label(self) -> str;
}

pure comptime trait ComptimeDescribe :- ComptimeNamed {
    comptime fn summary(self) -> str;
}

struct MetricDef {
    name: str,
}

comptime impl ComptimeNamed for MetricDef {
    comptime fn type_label(self) -> str { self.name }
}

comptime impl ComptimeDescribe for MetricDef {
    comptime fn summary(self) -> str { self.type_label() }
}
~~~

若 `ComptimeDescribe` 将一个仅实现了普通 runtime `impl` 的普通 trait 写为父接口，编译器不会为该父 trait 自动补出 `comptime impl`，而是要求在 comptime phase 下取得合法的父接口实现证据。

### 跨相共享关联项一致性校验示例

~~~flurry
use attrs.comptime_phase;

trait PacketFormat {
    assoc Header: Type;
    fn read_header(*self) -> Header;

    ^comptime_phase
    comptime fn default_header(self) -> Header;
}

struct Frame { tag: u16 }

impl PacketFormat for Frame {
    assoc Header: Type = u16;
    fn read_header(*self) -> u16 { self.tag.* }
}

-- 合法：comptime impl 与互补的 impl 对共享关联项 Header 给出一致的 u16
comptime impl PacketFormat for Frame {
    assoc Header: Type = u16;
    ^comptime_phase
    comptime fn default_header(self) -> u16 { 0 }
}
~~~

若上例中的 `comptime impl` 将 `assoc Header: Type` 错误地写成 `u32`，编译器在一致性校验阶段会直接拒绝这对互补实现。

### 明确的拒绝边界

以下四类错误写法均在编译期直接拒绝：

~~~flurry
pure comptime trait MetaTag {
    comptime fn tag_name(self) -> str;
}

struct Node { id: u32 }

-- 拒绝 1：不能用普通 impl 实现 pure comptime trait
impl MetaTag for Node {
    comptime fn tag_name(self) -> str { "node" }
}
~~~

~~~flurry
-- 拒绝 2：pure comptime trait 不隐式改写函数执行阶段；
-- 成员若未声明为 comptime fn，在 comptime 上下文中调用它仍会因函数执行阶段不符而失败
pure comptime trait NonComptimeFnTrait {
    fn compute(self) -> u32;
}

comptime impl NonComptimeFnTrait for Node {
    fn compute(self) -> u32 { self.id }
}

-- 编译错误：compute 属于 comptime phase 成员，但本身仍是普通 runtime fn，不能在 comptime 中执行
comptime fn bad_stage_call() -> u32 {
    let n = Node { id: 1 };
    n.compute()
}
~~~

~~~flurry
-- 拒绝 3：两份 pure comptime trait 同时提供同名方法时，非限定调用直接报歧义
pure comptime trait PureA { comptime fn mark(self) -> u32; }
pure comptime trait PureB { comptime fn mark(self) -> u32; }

struct Target { v: u32 }
comptime impl PureA for Target { comptime fn mark(self) -> u32 { 1 } }
comptime impl PureB for Target { comptime fn mark(self) -> u32 { 2 } }

-- 编译错误：优先层中 PureA 与 PureB 同时合法，必须使用 .as(PureA) 或 .as(PureB) 显式指定
comptime fn ambiguous_call() -> u32 {
    let t = Target { v: 0 };
    t.mark()
}
~~~

~~~flurry
-- 拒绝 4：最精确实现缺相时，绝不回退到精度更粗的通配 comptime impl
use attrs.comptime_phase;

trait Inspect {
    fn runtime_id(*self) -> u32;

    ^comptime_phase
    comptime fn static_id(self) -> u32;
}

impl Inspect for T where T {
    fn runtime_id(*self) -> u32 { 0 }
}

comptime impl Inspect for T where T {
    ^comptime_phase
    comptime fn static_id(self) -> u32 { 0 }
}

struct Special { v: u32 }

-- Special 提供了更精确的 runtime impl，但未提供互补的 comptime impl
impl Inspect for Special {
    fn runtime_id(*self) -> u32 { self.v.* }
}

-- 编译错误：选定最精确实现关系 Inspect for Special 后发现缺失 comptime phase，
-- 禁止静默退回到通配的 comptime impl Inspect for T
comptime fn bad_fallback() -> u32 {
    let s = Special { v: 1 };
    s.static_id()
}
~~~

## 与 Rust / Zig / C / C++ 的关键差异

| 对照语言 | 对应机制与差异 |
| --- | --- |
| Rust | trait 可包含方法、关联类型与关联常量，标准语法中无独立的 trait phase 属性与 `comptime impl` 分相兑现机制。[Rust traits](https://doc.rust-lang.org/reference/items/traits.html) |
| Zig | 不设名义 trait 与两相一致性检查体系；接口能力通过 `comptime` 参数与实例化期的编译时结构检查组织。[Zig 参考](https://ziglang.org/documentation/master/#Compile-Time-Parameters) |
| C11 | 无名义 trait 抽象；运行时多态通常以手写函数指针表与约定模拟，类型级元数据另以独立常量或宏维护。[C11 草案 §6.7.6.3](https://www.open-std.org/jtc1/sc22/wg14/www/docs/n1570.pdf) |
| C++ | concepts 表达约束，成员函数可附加 `constexpr`/`consteval` 修饰；Flurry 将“成员的 trait phase 归属（`^comptime_phase` / `pure comptime trait`）”与“函数自身的执行阶段”正交拆分，并使同一 trait 的两相共享统一的 coherence 与结构精度体系。[C++ constraints](https://eel.is/c++draft/temp.constr)、[constexpr](https://eel.is/c++draft/dcl.constexpr) |

## 运行时实现设计引导

目标代码生成与运行时分派层遵守以下三条边界：

1. **Runtime phase 实例交付**：对已通过检查的 runtime phase 方法调用，使用选定实现对应的具体实例与调用约定；擦除仅用于编译期特化的 `comptime` 形参，保留其余 runtime 参数与返回值。
2. **Comptime phase 不进入动态分派表**：所有 `comptime phase` 成员仅供编译期查询与 `ComptimeVm` 求值使用，**绝不进入动态接口（`dyn Trait`）的运行时虚表（vtable）**，也不占用对象运行时布局。
3. **前置编译期确定性**：任何 runtime 方法所依赖的关联常量、类型布局或 `inline` 控制结构，必须在代码生成之前由编译期过程全部确定。

**核心不变量**：不能因为某个 trait 含有 `^comptime_phase` 成员就在运行时引入任何 comptime engine 依赖；也不能因为两相共享同一套 coherence 索引，就假定静态分派与动态接口采用同一种运行时派发方式。

## 编译器实现引导

前端、trait solver 与代码生成按以下六条核心步骤实现两相 trait 体系：

1. **稳定接口元数据记录**：在 trait 声明的稳定元数据中显式记录“是否为 `pure comptime trait`”以及每个成员（方法、关联类型、关联常量、默认实现）的 phase 归属；同时独立记录每个函数成员自身的执行阶段（`comptime fn` 或 `fn`）与参数阶段。这些身份信息必须直接进入持久化冻结接口描述，绝不能靠成员命名约定或临时查询缓存猜测。
2. **分相匹配与完整性核验**：普通 `impl` / `derive` 仅匹配并核验目标 trait 的 runtime phase 成员（若目标是 `pure comptime trait` 则直接报错）；`comptime impl` / `comptime derive` 仅匹配并核验目标 trait 的 comptime phase 成员。
3. **跨相关联依赖校验**：检查 `comptime phase` 签名引用的默认相只读关联项是否合法可见，并在互补的 `impl` 与 `comptime impl` 共存时校验共享关联项解析结果严格一致。
4. **统一索引、结构精度与互补合并**：在统一的 trait 索引与 coherence 引擎中检查两相实现的孤儿规则、包归属、结构精度偏序以及同精度重叠冲突。将归一头与适用条件完全相同的 `impl` 与 `comptime impl` 合并为同一实现关系的互补 phase 槽位；选中最精确实现关系后若缺失所需 phase，直接报错，绝不回退到低精度实现。
5. **两层来源消歧与锁定**：在 comptime 表达式上下文执行非限定成员查找时，严格执行“优先层（`pure comptime trait`）→ 后续层（普通 trait）”的两层分桶算法，保留未决竞争者等待语义，选定后将完整接口身份写回 HIR / 冻结结果；显式 `.as(Trait)`、约束投影与协议绑定跳过该排序。
6. **分阶段下游接线**：为选定的 comptime 成员调用建立 `ComptimeVm` 求值依赖与 query 缓存接线；为选定的 runtime 成员调用建立具体实例化请求、结果契约与代码生成入口。

### 实现自检清单

在编译器中实现或修改两相 trait 的解析与 coherence 时，应逐项核验：

| 检查项 | 必须满足的不变量 |
| --- | --- |
| 冻结接口元数据 | `is_pure_comptime` 与每成员 phase 归属进入持久接口描述，不依赖名称前缀 |
| 父 trait 证据 | `pure comptime trait Sub :- Super` 在 comptime phase 查验 `Super`，绝不自动合成 `comptime impl` |
| 互补相合并 | 仅当归一头与适用条件完全一致时合并为同一实现关系；同精度重叠冲突一律报错 |
| 缺相诊断 | 选中最精确实现关系后发现缺少所需 phase，立即报缺相错误，禁止回退较粗实现 |
| 优先层等待语义 | 优先层含未决竞争者时挂起等待，不把 `Unknown` 或预算耗尽视作“优先层为空” |
| 动态接口隔离 | `dyn Trait` 仅包含 runtime phase 对象安全成员，绝不为 `comptime phase` 成员生成虚表槽位 |

**核心不变量**：缺少所需 phase 的实现即等价于缺少对应能力——编译器绝不允许通过忽略 `^attrs.comptime_phase`、忽略函数执行阶段标记或回退到低精度实现来强行补足缺失能力。`ComptimeEq` / `ComptimeHash` 的缓存接入必须维持完整的比较契约，而 `Splice` 必须始终走普通 runtime 方法实例化路径。
