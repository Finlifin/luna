# Normalization 与 instantiation

**语言：** [English](../../../../docs/comptime/normalization-and-instantiation.md) · 简体中文

## Intro

在静态类型语言的设计空间中，泛型与编译时参数化代码的检查策略往往落向两个极端：一端是延迟到实例化点才检查（例如非受约束模板的鸭子类型替换），定义端难以捕获拼写或契约错误，诊断往往深入多层展开内部；另一端是要求定义端用静态 trait bound 一次性描述所有能力，遇到依赖编译时数值计算、形状广播或格式串解析的场景则难以下手。

Flurry 采用**两阶段契约检查（two-stage checking）**方案，在 `normalization` 与 `instantiation` 之间建立精确分工：

- **Normalization（归一化与定义端检查）**：在尚未获知具体实参时，编译器利用参数约束、当前控制流路径命题以及操作自身的前置／后置契约，完成所有定义端能做的合法性检查；同时，立即求值那些输入已经具备、且当前要求完成的编译时计算。
- **Instantiation（实例化）**：当具体类型、子句参数或 `comptime` 实参绑定后，继续执行被合法推迟的编译时计算、验证依赖具体输入的谓词条件，并产出最终的 runtime 实例或 comptime 调用结果。

这一设计的核心洞见在于：**推迟一个具体值的计算，绝不意味着放弃对后续代码的合法性检查**。只要知道某个未知结果满足什么契约（例如“它一定是一个元组类型”或“两张量形状满足可广播关系”），编译器就足以在定义端把下游操作校验清楚。

## 语法

以下是本章涉及的局部语法形式；`expr`、`parameter`、`decl_clause`、`block` 等复用[全局语法](../../../../docs/grammar/syntax)：

```text
comptime_block -> comptime { (definition | statement)* }
defer_expr -> defer expr
requires_clause -> requires expr
ensures_clause -> ensures expr
assumes_statement -> assumes expr
comptime_predicate -> comptime predicate id(parameter*) block
optional_decl_clause -> .id : expr = expr
```

各构造在两阶段检查中的职责如下：

| 语法形式 | 所属层次 | 主要用途 |
| --- | --- | --- |
| `comptime_block` | 执行阶段与检查强度 | 在任意函数体中引入 `comptime` 阶段与 `loose` 检查强度的局部块 |
| `defer_expr` | 计算时机控制 | 显式声明某表达式（常见于延迟类型计算、可选子句默认值）无需在当前 normalization 求出具体值 |
| `requires_clause` / `ensures_clause` | PTC 操作契约 | 声明操作的前置要求与结果保证，供定义端推演使用 |
| `assumes_statement` | PTC 定义端假设 + 实例化检验 | 在定义端引入命题事实供后续检查使用，并在实例化时实际执行校验 |
| `comptime_predicate` | PTC 可执行谓词 | 定义具有明确可执行语义的编译期类型命题 |
| `optional_decl_clause` | 可选子句参数 | `.id: T = default` 声明带默认值的编译时子句参数 |

`defer_expr` 是普通表达式语法，可用于需要延迟的类型位置与可选子句参数默认值。PTC 的 `requires`、`ensures` 与 `assumes` 使用具有明确逻辑与可执行语义的编译期命题。

## 正式定义

### 为什么需要两阶段分离：工程动机分析

在大型代码库与泛型库生态中，仅靠单一阶段检查都会暴露难以接受的工程缺陷：

1. **纯实例化端检查的痛点**：若泛型体完全不做定义端检查，库作者发布一个从未在本地测试覆盖到某个分支的泛型函数时，内部拼写错误或契约漏写会被隐藏，直到下游用户传入特定类型后，在数层嵌套展开内部爆出难以理解的报错。
2. **纯静态 trait bound 检查的痛点**：若只允许传统 trait bound，许多真实系统编程需求（如编译期格式字符串解析、静态张量广播形状推导、基于编译期参数的条件布局构造）要么被迫退回不安全的运行时检查，要么只能用复杂的类型级 Peano 算术去勉强编码。
3. **Flurry 的两阶段协同**：
   - 在 **normalization** 阶段，依托 `ordinary` 契约与 PTC 命题，把“逻辑契约是否完备”提前锁定在定义处，确保库发布前就能发现定义缺陷；
   - 在 **instantiation** 阶段，依托真实 `ComptimeVm` 求值与 `assumes` 检验，把“具体参数值是否满足前提”推迟到具体调用点精确验证。

### 定义端与实例化端：正交于执行阶段

normalization 与 instantiation 是两个**编译过程**，而不是两个执行阶段：

- **普遍适用**：这两个过程同时适用于 runtime 函数与 comptime 函数。一个 `comptime fn` 同样先在定义处经历 normalization，再在每次具体调用处经历 instantiation 与执行。
- **就地求值**：如果定义体内部的某个调用已经具备所需的全部编译时输入，且不受未决分支控制流阻挡，相关编译时计算可以在 normalization 阶段直接就地完成，无需等待外层定义被实例化。

### `ordinary` 与 `loose` 检查强度

Flurry 将“检查何时必须完成（`ordinary` vs `loose`）”与“代码何时执行（`comptime` vs `runtime`）”作为两个完全正交的维度分别建模：

| 上下文 | 检查强度 | 检查规则 |
| --- | --- | --- |
| `ordinary` 上下文 | 严格定义端检查 | 所有规定的操作合法性检查（trait 约束、类型匹配、PTC requirement 等）必须在 normalization 阶段完成 |
| `loose` 上下文 | 延迟约束检查 | 允许将依赖未决输入的指定约束检查推迟到 instantiation 阶段；但当前上下文中已经可确定的错误（语法、词法绑定、明显类型冲突、阶段违规等）仍须在定义端立即报错 |
| `comptime fn` 函数体或 `comptime { ... }` 块 | `loose` | 面向元编程与代码构造，允许以更灵活的方式组合尚未完全特化的编译期计算 |
| 位于 `loose` 内部的 runtime `fn` | **`ordinary`** | 进入 `loose` 环境**绝不**向内部定义的 runtime 函数传染宽松检查；该 runtime 函数自身仍严格执行 `ordinary` 检查 |
| 其他所有顶层或局部 runtime 代码 | 默认 `ordinary` | 保证泛型 runtime 库在定义端即具备可靠的契约完备性 |

关于 `loose` 内嵌 runtime 函数对外部环境的捕获：当 `loose` 上下文（例如一个 `comptime fn` 或 `comptime` 块）内部定义了一个 runtime 函数，且该 runtime 函数引用了包围它的外层 comptime 绑定时，这些跨环境引用按 `defer` 延迟依赖处理；但该 runtime 函数自身的函数体依然必须依靠当前可用契约完成 `ordinary` 检查。

#### 四象限正交矩阵

为避免将“检查强度”与“执行阶段”混淆，下表完整列出两个维度组合出的四种合法情境：

| 执行阶段 \ 检查强度 | `ordinary`（严格定义端检查） | `loose`（延迟指定约束检查） |
| --- | --- | --- |
| **`runtime`** | 所有顶层 runtime 函数、方法，以及嵌套在 `comptime` 块内的 runtime 函数（**默认且唯一允许**） | 不适用：runtime 函数体绝不因外层处于 `loose` 就降低为 `loose` |
| **`comptime`** | 在 `ordinary` runtime 函数体内出现的局部 `const` 初始化式、类型表达式与 `inline` 条件（按当前路径契约检查） | `comptime fn` 函数体、`comptime { ... }` 块 |

理解这张矩阵的关键在于：**检查强度随嵌套语法边界独立重置**。例如在一个 `comptime` 块（`loose`）内部声明了一个局部 runtime 函数 `fn helper(...)`（重置为 `ordinary`），而 `helper` 内部又嵌套了一个 `comptime { ... }`（再次进入 `loose`）——每一层只由其自身语法构造决定，绝不隐式向下稀释 `ordinary` 边界。

### PTC：命题类型约束（Propositional Type Constraints）

PTC 是 Flurry 用于在具体值尚未算出时，支撑 `ordinary` 定义端检查的命题系统。每一项操作都可以用“前置要求（requirement）”和“结果保证（result contract）”来刻画：

1. **前置核验**：调用或执行某项操作前，当前上下文中已知的路径事实与参数约束必须足以证明该操作的 `requires` 条件。
2. **结果反哺**：一旦前置核验通过，该操作的 `ensures` 结果契约立即加入当前上下文的事实集合，可供后续语句和表达式继续推演。
3. **契约先于求值**：使用这些命题事实**不要求操作本身已经算出具体结果**。

例如，若一个返回类型为 `R` 的编译期类型生产者带有契约 `where ensures Type.predicates.is_tuple(R)`，即使输入尚未确定导致 `R` 的具体成员未知，定义端依然已经证明“$R$ 必然是一个元组类型”。这一事实足以满足 `values'tuple_enumerate` 对容器种类的要求——但需注意精确边界：知道“$R$ 是元组”，并不同时给出元组的长度、各元素的具体类型，或各元素是否实现了某个 trait；若后续代码要调用元素的某个方法，仍需对应约束支持。

PTC 遵守以下四条核心语义边界：

- **与程序验证谓词严格分离**：`comptime predicate` 属于 PTC 类型检查层，用于表达类型命题；它与程序验证层（`program-verification`）的运行时 `predicate` 分属两套不同体系，即使两者共享部分表面语法。PTC 谓词必须具有明确的编译期可执行语义。
- **良定义与拒绝未知冒充**：`requires` 与 `ensures` 中的命题必须满足 PTC 的良定义要求。在 `ordinary` 上下文中，任何必检证明义务若求解器返回“未知（Unknown）”，均视为**未满足**并直接报编译错误，绝不能把“未知”放行当作“成立”。
- **`inline` 条件的命题提取**：`inline if` / `inline when` 的条件可以是任意 comptime `bool` 表达式；当条件能提取出良定义 PTC 命题时，分支体获得相应路径事实，详见[Comptime 块与 inline 控制流](./inlining-comptime-code.md)。
- **特化中的关联类型归一化（DR-0013 B1）**：在 `ordinary` 归一化阶段，只要某份通配实现或低精度 `impl` 仍存在被更高精度实现覆盖的可能，其**未标注 `final`** 的 `assoc` 关联类型必须保持为抽象投影符号 `T.as(Tr).Assoc`，**绝不得提前归约为通配体中的默认或具体定义**，直到具体实例化完成最终的 impl 选择后才能替换为选中实现的关联类型。只有标注了 `final` 的实现成员才允许在归一化期安全锁定其关联类型等价关系。

### `assumes` 语句

`assumes expr;` 在定义端检查与实例化校验之间架起一座受控桥梁：

1. **定义端作用**：在 normalization 中，`assumes P;` 将良定义命题 $P$ 纳入当前路径的已知事实集合，使后续的 `ordinary` 操作检查可以合法依赖 $P$。
2. **实例化端兑现**：在 instantiation 中，编译器**必须实际执行该 `assumes` 语句对应的编译期命题求值**。若在具体实参下 $P$ 求值为 `false`，直接触发实例化编译错误。
3. **非公理边界**：`assumes` 绝不是绕过检查的“永不验证公理”；无论在 PTC 还是程序验证层，Flurry 都不向用户开放任意无条件公理。任何 `assumes` 都必须在实例化时通过真实计算兑现。

### `defer` 延迟求值

`defer expr` 允许一个编译时表达式在当前 normalization 阶段不立即求得具体值，但它**绝不自动豁免**下游代码对结果的合法性检查：

| 使用位置 | 推迟到实例化执行的计算 | `ordinary` 阶段依然必须完成的工作 |
| --- | --- | --- |
| 参数或局部变量的延迟类型 | 计算出该绑定的具体 `Type` | 将该值视为 `Any` 叠加已知 refinement 约束，检查对其执行的所有操作 |
| 含延迟参数类型的函数调用 | 根据已提供的 comptime 输入就地计算并替换参数类型 | 输入具备时立即求值并检查实参；输入未具备时验证调用结构与前置契约 |
| 可选子句参数默认值 | 求出默认表达式的具体值 | 保留该参数自身的类型与约束要求；待实参绑定且省略该项时再求值并检查结果 |

围绕 `defer` 必须牢记三条硬边界：

1. **未知延迟类型的保守视图**：当一个延迟类型尚未具体化时，对应的值在 `ordinary` 检查中按 `Any` 及当前已知的 refinement 事实参与检查。任何字段投影、view 获取或方法调用都必须有明确契约支撑；“以后实例化时会是某个具体结构体”不能作为定义端放行的理由。
2. **Refinement 命题提取**：延迟类型上附带的 refinement 中，能够提取为 PTC 良定义命题的部分可用于当前检查，并在 instantiation 阶段执行校验；无法提取的部分不向定义端提供任何额外证明事实。
3. **绝不读取未来运行时值**：`defer` 推迟的是编译时计算对“尚未绑定的编译时输入”的求值，而不是读取运行时数据。例如格式化输出调用同时接收 comptime 格式串和 runtime 实参：编译器在 comptime 依据格式串推导出形参类型，这与运行时读取实参内存字节是两条完全不同的数据依赖。

### `requires`、`ensures`、`assumes` 与 `defer` 的协作对照

这四个构造共同构成 Flurry 两阶段检查的契约骨架，它们在定义端与实例化端各自承担清晰的分工：

| 构造 | 在 Normalization 阶段的角色 | 在 Instantiation 阶段的角色 | 典型误用与防错 |
| --- | --- | --- | --- |
| `requires P` | 被调方将其作为前置条件；调用方在 `ordinary` 下**必须证明 $P$ 成立** | 若 $P$ 已在定义端通过契约证明则无需重复放宽；涉及具体实参的延迟约束此时核验 | 不能在求解返回 `Unknown` 时放行 |
| `ensures Q` | 被调方需兑现；调用方在调用后立即将 $Q$ 收入当前路径事实集 | 随具体实参代入保持成立，继续支撑后续检查 | 仅通过 `ensures` 暴露事实，不靠窥探函数体推导 |
| `assumes P` | 直接将良定义命题 $P$ 注入当前路径事实集，供定义端后续操作使用 | **强制在编译期求值执行 $P$**；求值为 `false` 则该实例化报错 | 绝非免检公理；不接受无可执行语义的命题 |
| `defer expr` | 延迟求取 `expr` 的具体值；下游按 `Any` + 已知 refinement 照常做 `ordinary` 检查 | 所需 comptime 输入就绪后求值 `expr`，完成类型替换与后续检查 | 不读取未来 runtime 值；不豁免定义端合法性检查 |

### 开放定义与 `loose` 内的局部实现

在 `loose` 上下文（如 `comptime` 块或 `comptime fn`）内部编写 `impl` 或 `derive` 时，遵循以下可见性与一致性边界：

- **线性可见性**：`loose` 环境内部生成的 `impl` 与 `derive` 在该块内按源码先后顺序具备线性可见性。
- **整体实例化时的 coherence 核验**：当外层 `loose` 环境实例化并生成具体定义时，所有生成的实现必须与所属静态作用域中已经完成检查的定义合并接受统一的[一致性检查（coherence）](../traits/coherence.md)。若出现重叠或孤儿违规，则该次实例化整体失败。
- **禁止嵌套自参数化开放分散定义**：`loose` 内部不允许再声明自身带有子句参数的开放分散定义（open scattered definitions）。
- **静态作用域起点**：名称解析的静态作用域锚点来自满足“无子句参数”限制的 `mod`、`struct`、`enum`、`union` 定义；模块间的完整可见性由模块系统统一规定。

### 错误归属矩阵

两阶段检查的核心优势之一是把“定义本身写错了”与“调用者传错实参了”清晰分开：

| 失败情形 | 错误阶段与归属 |
| --- | --- |
| `ordinary` 中必检的操作要求无法由当前契约证明 | **normalization 编译错误**，直接指向定义内部违规操作 |
| `defer` 延迟计算在取得具体输入后求值失败或类型不匹配 | **instantiation 编译错误**，同时指向触发调用与延迟表达式 |
| PTC `assumes` 在实例化阶段求值为不满足 | **instantiation 编译错误**，指向触发调用与对应 `assumes` 语句 |
| `loose` 生成的开放定义未能通过 coherence 检查 | **对应实例化失败**，报告冲突实现来源 |
| 必需的 comptime 求值耗尽执行预算 | **编译失败**，报告求值调用链与资源预算上下文 |

## 常见示例

### 计算完成与检查完成可以不同步

```flurry
fn keep(value: T) -> T where T {
    value
}

fn use_keep() {
    let value: i32 = keep(23);
    println("{}", value);
}
```

检查 `keep` 的定义时完全不需要知道 `T` 最终会被实例化为什么具体类型：输入与输出的同类型关系已由签名直接确立。当 `use_keep` 传入 `23` 时，编译器在实例化端绑定具体类型 `i32` 并生成对应实例。

### 定义端引入假设，实例化端直接执行 PTC 谓词

```flurry
comptime predicate is_enabled(flag: bool) {
    flag
}

fn require_enabled(comptime enabled: bool) {
    assumes is_enabled(enabled);
}

fn use_enabled() {
    require_enabled(true);
}
```

`is_enabled` 是自定义的 PTC 谓词，以可执行布尔表达式表达条件。`use_enabled` 传入 `true`，在实例化执行 `assumes is_enabled(true)` 时通过校验；若调用 `require_enabled(false)`，则在实例化阶段立即因 `assumes` 失败而报错。

### 延迟计算格式字符串对应的参数类型

格式化函数的参数类型可以用 `defer std.fmt.Parse(format)` 描述。当调用点的格式字符串在编译期确定后，编译器就地执行 `std.fmt.Parse` 求出预期参数类型列表，再检查紧随其后的运行时实参：

```flurry
fn show_name(name: str) {
    println("Hello, {}!", name);
}
```

这里 `"Hello, {}!"` 是 comptime 输入，`name` 是 runtime 参数。解析格式字符串以确定需要一个可格式化实参，完全不需要读取 `name` 的运行时字符内容。至于 `Parse` 返回的具体类型形态与不匹配时的错误文案，由格式库契约规定。

### 嵌套 `loose` 与 `ordinary` 检查强度的隔离示例

下面的例子演示 `comptime` 块内定义的 runtime 函数如何重置为 `ordinary` 检查强度，同时合法地通过延迟依赖引用外层 `comptime` 绑定：

```flurry
comptime fn make_scale_checker(comptime factor: i32) {
    -- 外层属于 comptime fn（loose）
    fn checked_scale(x: i32) -> i32 {
        -- 内层是 runtime fn，检查强度独立重置为 ordinary：
        -- 对 x 与 factor 的算术操作必须在定义端按已知类型 i32 验证通过
        x * factor
    }

    let _ = checked_scale;
}
```

即使外层 `make_scale_checker` 采用 `loose` 检查，内部 `checked_scale` 函数体中若出现非法操作（例如把 `i32` 当作布尔值传给 `if` 条件，或对无约束泛型参数调用未声明的方法），仍会在定义端 normalization 直接被拒绝，而不会拖延到某次外部调用时才暴露。

### `defer` 延迟类型与保守 `ordinary` 检查边界

当局部绑定或形参的类型通过 `defer` 延迟计算时，定义端将其视作 `Any` 叠加已知 refinement 事实：

```flurry
comptime fn resolve_slot_type(flag: bool) -> Type {
    if flag { i32 } else { u64 }
}

-- 合法：仅按 Any 传递值，不假设其具备特定字段或未约束方法
fn forward_deferred(comptime flag: bool, value: defer resolve_slot_type(flag))
    -> defer resolve_slot_type(flag)
{
    value
}
```

```flurry
-- 拒绝：在 ordinary 定义端，defer resolve_slot_type(flag) 尚未具体化，
-- 没有相应约束支持 .bit_count() 调用，不能以“将来实例化时会支持”为由放行
fn bad_deferred_method(comptime flag: bool, value: defer resolve_slot_type(flag)) -> u32 {
    value.bit_count()
}
```

### 明确的拒绝边界：`ordinary` 检查与 `final` 关联类型边界

```flurry
trait Codec {
    assoc Wire: Type;
    fn zero_wire() -> Wire;
}

-- 通配实现未标记 final，后续可能被更精确的 impl 覆盖
impl Codec for T where T {
    assoc Wire: Type = u8;
    fn zero_wire() -> u8 { 0 }
}

-- 拒绝（DR-0013 B1）：在 ordinary 归一化中，T.as(Codec).Wire 必须保持抽象，
-- 不能提前归约为通配体中的 u8
fn bad_assume_u8() -> u8 where T :- Codec {
    let w: T.as(Codec).Wire = T.as(Codec).zero_wire();
    w
}
```

同样，在 `ordinary` 泛型函数体内对无约束 `T` 直接访问字段（如 `x.len`）会在定义端 normalization 立即被拒绝，而不会留到某个碰巧拥有 `len` 字段的实例化调用点才放行。

## 与 Rust / Zig / C / C++ 的关键差异

| 对照语言 | 对应机制与差异 |
| --- | --- |
| Rust | 泛型函数体通过 trait bounds 在定义端完成全部类型检查；Flurry 在保留定义端检查的同时，还通过 PTC 可执行命题将延迟计算结果与实例化验证衔接起来。[Rust bounds](https://doc.rust-lang.org/reference/trait-bounds.html) |
| Zig | `comptime` 参数与泛型采用实例化期的编译时结构检查（compile-time duck typing）；Flurry 的 `ordinary` 上下文要求在输入尚未知时即依据操作契约完成定义端检查。[Zig comptime 参数](https://ziglang.org/documentation/master/#Compile-Time-Parameters) |
| C11 | 无对等的开放泛型定义检查机制；宏先做文本／token 替换再检查展开后的具体代码，编译期条件检验通常借助 `_Static_assert`。[C11 草案 §6.7.10、§6.10](https://www.open-std.org/jtc1/sc22/wg14/www/docs/n1570.pdf) |
| C++ | C++20 constraints 负责控制重载／模板适用性，`static_assert` 负责在实例化点断言；Flurry 的 PTC `assumes` 不仅在实例化期执行断言，还在定义端为后续操作检查提供可用命题事实。[C++ constraints](https://eel.is/c++draft/temp.constr)、[static_assert](https://eel.is/c++draft/dcl.pre) |

## 运行时实现设计引导

所有两阶段检查必须在对应 runtime 实例交付给后端代码生成之前完全闭合：

1. **类型与布局完全确定**：确认该实例涉及的所有运行时类型、内存布局、对齐及目标调用签名已完全解析。
2. **实例化编译期检查全部通过**：确认所有依赖具体输入的延迟类型计算、分支选择及 `assumes` 谓词求值均已成功完成。
3. **擦除纯编译期成分**：从残余函数中擦除所有 `comptime` 形参以及已经兑现的 PTC 检查语句，仅保留 runtime 参数、局部变量与运行时操作。
4. **纯运行时执行**：目标程序按残余实例的运行时控制流直接执行，绝不在运行期重新触发类型构造、范式归约或 PTC 命题求解。

**核心不变量**：任何失败的实例化都必须终止编译，绝不允许以“降级成运行时动态检查或运行时 panic”的形式静默通过（这当然不限制开发者在业务逻辑中主动编写显式运行时检查）。同时，普通 `Splice` 方法实例中保留的运行时构造操作仍须完整执行。

## 编译器实现引导

### Query 图的输入、冻结与状态机

normalization 的核心产物是 **query 计算图**：节点代表单项类型检查、命题求解或编译时求值，有向边代表数据或契约依赖。Elaboration 与 comptime 求值双向交织——求值可以触发新的 query，query 也可以按需触发 comptime 求值。

- **冻结边界**：进入持久缓存的产物只能包含稳定的声明绑定、已确立契约以及语言允许的残余计算；活动推断变量、等待者队列（waiter registry）、候选事务状态与解释器 continuation 绝不直接进入持久化缓存。每次实例化都从冻结产物建立独立的局部工作状态（详见[两阶段计算与冻结](../compilation/staging-and-freezing.md)）。
- **两类依赖边**：实现必须严格区分**值依赖**（需要前置节点算出具体 comptime 值）与**契约依赖**（只需前置节点已证明的结果命题即可推进下游检查）。
- **节点状态分离**：以下为编译器内部实现状态（非源语言关键字）：`等待输入（Waiting）`、`可处理（Ready）`、`已完成（Completed）`、`失败（Failed）`。每个节点的**合法性检查状态**与**具体求值状态**必须分开记录——合法性检查完成并不等于具体值已经算出。

### Query 状态转移与冻结边界速查

为便于实现者核对增量编译中的 query 生命周期，下表列出单个 query 节点从 normalization 到 instantiation 的完整状态转移与冻结约束：

| 实现状态 | 进入条件 | 离开条件 | 是否允许写入持久冻结缓存 |
| --- | --- | --- | --- |
| `Waiting`（等待输入） | 依赖至少一个尚未就绪的 comptime 输入或上游 query | 全部所需值依赖或契约依赖变为就绪 | 仅冻结为稳定残余依赖描述；**禁止**缓存活动等待者指针或 continuation |
| `Ready`（可处理） | 所需输入／契约已满足，进入工作队列 | 调度器派发求值或检查 | 否（瞬态调度状态） |
| `Completed`（已完成） | 检查通过，且（若需值）已求得可冻结结果 | 上游依赖失效时重建 | 是（稳定绑定、已确立契约、冻结值与关联诊断） |
| `Failed`（失败） | 必检义务失败、`assumes` 求值为 `false`、coherence 冲突或预算耗尽 | 源码变更触发重新编译 | 仅作为可重放失败诊断记录；**严禁**当作成功结果复用或降级回退 |

### Normalization 算法

1. **静态标记检查强度**：在 HIR 上严格按语法构造为每个作用域标记 `ordinary` 或 `loose`；类型推导的进展绝不得静默改变某个区域的检查强度。
2. **构建初始事实环境**：收集参数声明、局部变量绑定、子句约束、路径事实及可见操作契约。
3. **核验 `ordinary` 操作**：遇到 `ordinary` 操作时，向 PTC 求解器提交其 `requires` 证明义务。通过后将适用的 `ensures` 结果命题注入后续上下文；必检义务失败或返回 `Unknown` 时立即报告编译错误。
4. **分流普通调用与范式应用**：对可执行且输入与控制依赖均就绪的普通 comptime 调用执行求值；对范式头应用保留头身份与实参，绝不展开函数体。特别注意：**检查分支时绝不能提前执行尚未确定会走到的分支副作用**。
5. **登记合法延迟节点**：遇到 `defer` 或输入未决的合法延迟位置，在 query 图中保存残余求值节点。仅需契约的下游节点立即继续检查，需要具体值的下游节点挂起等待。
6. **处理 `assumes` 语句**：将良定义命题加入当前路径的可用事实集，并在残余 IR 中保留该语句供实例化阶段执行。
7. **嵌套定义独立定级**：进入嵌套定义（如 `comptime` 块内定义的 runtime `fn`）时，重新依据该嵌套构造自身确定检查强度，绝不把父级 `loose` 强度继承给内部 runtime 函数。
8. **产出冻结残余**：输出已完成的检查结果、可用契约及剩余计算依赖（允许实现用多趟不动点迭代完成收敛）。

### Instantiation 算法

1. **绑定具体实参**：代入调用点提供的具体类型、子句参数与 `comptime` 输入，建立本次实例化的独立局部环境。
2. **激活就绪计算**：唤醒所有输入已经齐备的延迟求值节点，并将新产出的具体值沿依赖边传播给等待节点。
3. **执行实例化检查**：求值到达 PTC `assumes` 或 refinement 校验点时实际执行对应谓词；任意一项求值为 `false` 立即中止依赖该检查的实例化并报错。
4. **完成类型替换与控制特化**：完成延迟类型替换、`inline` 分支选择、`inline for` 展开以及对被调用泛型定义的递归实例化。
5. **核验生成定义的 coherence**：若本次实例化涉及 `loose` 块内生成的开放 `impl` / `derive`，将其与所属静态作用域定义合并执行 coherence 检查。
6. **交付成品**：仅当实例所需的全部编译时计算与检查均成功闭合后，才输出对应的 runtime 实例 IIR 或 comptime 返回值。

具体实例的 IIR 已完全消除类型中的 comptime 未决部分，但仍可保留合法的运行时依赖类型与高级控制结构，无需先降级为 SSA；保留不透明的合法范式头是正常终态，不代表尚欠普通求值（见[IIR 与代码交付](../compilation/iir-and-codegen.md)）。

在控制流依赖尚未确定前，绝不因为外层参数已经替换就盲目执行所有分支。执行过程中动态发现的新依赖必须交回同一调度器管理，严禁拿未计算节点的占位值冒充真实结果。

### 两种执行载体

Flurry 编译器采用两类互补的 comptime 执行载体：

| 执行载体 | 适用场景与职责 |
| --- | --- |
| **comptime interpretation** | 在 runtime 函数定义、类型表达式、属性求值等混合场景中，就地解释执行相关的 HIR / IR 片段 |
| **comptime invocation** | 将独立的 `comptime fn` 编译为 `ComptimeVm` 字节码，在调用点以高效字节码执行器运行 |

**语义一致性契约**：两者必须严格遵守同一套求值顺序、类型检查、无指针值引用及副作用语义。两者可以配置不同的资源预算——因此某个高开销计算可能在 invocation 预算内成功而在 interpretation 预算内触顶失败——但绝不能据此把两者视作两个不同的语言子集。

### 两种执行载体的典型触发场景对照

下表帮助开发者和编译器维护者快速识别给定源码片段由哪一种执行载体求值：

| 源码构造 | 典型执行载体 | 预算与语义说明 |
| --- | --- | --- |
| 独立声明的 `comptime fn` 被调用（如 `square(12)`、`broadcast_shape(A, B)`） | **`comptime invocation`**（字节码 VM） | 预先降码为字节码，支持多轮复用、局部变量槽位与无指针 `self` 值引用 |
| runtime 函数体内的 `const` 初始化式、`inline if` 条件、`^expr` 属性求值、`defer` 延迟类型计算 | **`comptime interpretation`**（就地 IR 解释） | 直接解释相关 IR，并在内部遇到独立 `comptime fn` 调用时无缝切入 invocation |
| `assumes P` 中的 `comptime predicate` 实例化校验 | **`comptime invocation` / `interpretation`** | 严格遵守同一套类型、预算与求值语义；差异仅在可配置的资源预算上限 |

### 开放定义与 `loose` 环境 coherence 核验边界示例

```flurry
trait Marker {
    fn id(*self) -> u32;
}

struct LocalItem {
    v: u32,
}

comptime fn build_checked_block() {
    -- 在 loose 环境内生成的实现按线性可见性使用，
    -- 并在整体实例化时与所属静态作用域内已有实现共同接受 coherence 检查
    impl Marker for LocalItem {
        fn id(*self) -> u32 {
            self.v.*
        }
    }
}
```

需要注意两条关于 `loose` 内开放定义的硬边界：
1. `loose` 内部**不允许**再声明自身带有 `where` 子句参数的开放分散定义（open scattered definitions）；
2. 如果所属静态作用域中已经为 `LocalItem` 提供了另一份 `impl Marker for LocalItem`，那么 `build_checked_block` 实例化时会因 coherence 重叠冲突而直接失败，绝不以“位于 `comptime` 块内”为由放行重复实现。

### PTC 与 `final` 特化关联类型示例（DR-0013 B1）

```flurry
trait Storage {
    assoc Word: Type;
    fn default_word() -> Word;
}

-- 1. 标注 final 的实现成员允许在归一化期安全锁定关联类型 Word == u32
final impl Storage for u32 {
    assoc Word: Type = u32;
    fn default_word() -> u32 { 0 }
}

-- 2. 通配实现未标注 final，可能被更精确实现覆盖
impl Storage for T where T {
    assoc Word: Type = u64;
    fn default_word() -> u64 { 0 }
}

-- 合法：具体类型 u32 的实现已锁定为 final，可直接依赖 u32.as(Storage).Word == u32
fn read_u32_word() -> u32 {
    u32.as(Storage).default_word()
}
```

对于通用泛型参数 `T :- Storage`，只要存在被更高精度实现覆盖的可能，未标 `final` 的 `T.as(Storage).Word` 在 `ordinary` 归一化阶段就必须保持为抽象关联投影符号，直到具体实参确定并完成最终实现选择后才可归约。

### 编译器诊断与边界核对清单

| 核查项目 | 规范要求 | 禁止行为 |
| --- | --- | --- |
| `ordinary` 求解返回 `Unknown` | 立即判定证明失败并报 normalization 错误 | 禁止把 `Unknown` 视为成功或推迟到运行时 |
| `assumes` 在实例化求值为 `false` | 立即报 instantiation 错误，指向调用链与 `assumes` 位置 | 禁止跳过执行或将 `assumes` 视作无条件公理 |
| `defer` 延迟类型上的无约束操作 | 按 `Any` + 已知 refinement 拒绝未受约束的字段／方法访问 | 禁止假设将来实例化后一定具备该成员 |
| `loose` 内部嵌套 runtime `fn` | 独立重置为 `ordinary` 检查强度 | 禁止将外层 `loose` 强度向下继承给 runtime 函数 |
| 持久化 query 缓存冻结 | 仅写入稳定绑定、契约、冻结值与关联诊断 | 禁止写入活动推断变量、等待者队列或 continuation |
| 依赖环与预算耗尽 | 检测循环或耗尽预算后立即终止并报告完整调用链 | 禁止用“假设成功”打破循环或把“正在求值”当作已证明事实 |

### 核心不变量、复杂度与失败溯源

- **路径作用域隔离**：契约依赖必须严格绑定到产生它的词法与控制流上下文，严禁把某个 `if` 分支或 `assumes` 之后的局部命题泄漏到不相关的兄弟路径。
- **缓存与纯性边界**：缓存命中时不仅要恢复结果值，还须恢复相关的编译期诊断；包含不纯操作的 query 不能仅仅因为接入了统一 query 接口就被当作可跨调用缓存的纯查询。
- **调度复杂度**：对于规模为 $V$ 个节点、$E$ 条边的固定有限无环依赖图（DAG），工作队列拓扑调度本身的时间复杂度为 $O(V + E)$；该上界不包含 PTC 谓词求解、字节码／IR 解释执行以及递归实例化扩展的实际开销。
- **循环与终止保护**：comptime 支持一般递归且不承诺停机，任何预算耗尽都必须清晰报告。检测到依赖环时必须直接报错，严禁用“假设成功”打破循环，更不能把“正在求值中”当作已证明的事实。
- **双源失败溯源**：实例化阶段的诊断必须同时保留“触发本次实例化的调用链”与“原始定义中的声明／契约位置”，让开发者一眼分辨错误源自调用方实参不合规还是定义本身存在缺陷。

### 与相关规范的衔接

| 关联规范 | 衔接内容 |
| --- | --- |
| [Comptime 函数、纯性与范式](./purity-and-normal-form.md) | 范式头保留原则、`pure` 承诺与可选子句默认值的 `defer` 规则 |
| [Comptime 块与 inline 控制流](./inlining-comptime-code.md) | `inline` 条件命题提取、开放定义完成性检查与 P4 纯度行为 IR |
| [两阶段计算与冻结](../compilation/staging-and-freezing.md) | query 图持久化冻结边界与活动推断状态隔离 |
| [IIR 与代码交付](../compilation/iir-and-codegen.md) | 实例化产出的 IIR 不变量（comptime 闭合、保留合法 runtime 依赖与范式头） |
| [Trait 一致性检查](../traits/coherence.md) | `loose` 环境生成的开放实现与静态作用域实现的统一 coherence 核验 |
