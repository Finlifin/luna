# 精化要求

**语言：** [English](../../../../docs/type/refined-type.md) · 简体中文

## Intro

在编写泛型或编译期计算代码时，一个类型描述往往只给出了部分轮廓（例如只知道它是 `Any`、只知道某个参数是 `Type` 或 `Integer`）。**精化要求（refinement）**允许程序把“使用该类型或该值时必须成立的性质”明确写进签名和类型标注中，从而让编译器在尚未知道具体类型或具体运行时数值之前，就能够有理有据地验证后续操作。

理解 Flurry 中精化机制的第一条底线是：**精化只增加已知事实，不制造新实体**。它不会凭空为类型变出不存在的字段、方法或运行时包装层，也不会在底层自动插入一个带标签的封装结构体。精化仅仅宣告“当前对象已经满足某项性质”；所有实际操作仍然必须沿着合法的成员来源、可见性规则与表示契约执行。

## 语法

与精化类型、前提/后置子句及模式匹配谓词相关的局部产生式如下：

~~~text
refinement_type -> refines { expr } expr
requires_clause -> requires expr
ensures_clause -> ensures expr
bool_matches -> expr matches pattern
~~~

精化谓词与契约公式的写法遵循以下约定：

- 布尔连接词使用关键字 `and`、`or`、`not`；量词表达式同样属于布尔公式。
- 精化花括号 `{ expr }` 内指代受检类型与受检值的反身代词 `Self`、`Itself`、`itself` 的精确绑定规则见[Self、Itself 与 itself](self-reference.md)。
- 能够进入编译期证明的谓词原子与理论范围见 [PTC 总览](propositional-constraints/index.md) 与 [原子目录](propositional-constraints/atoms.md)。

## 正式定义

### 精化类型的构成与检查契约

一个精化类型 `refines { predicate } Base` 由两部分构成：

1. **主体类型描述（`Base`）**：说明受检对象所属的基础类型或未知描述（如 `Any`、`Type`、`Integer`、`u32`）。
2. **受检谓词（`predicate`）**：关于局部受检对象（通过 `Itself` 或 `itself` 引用）的布尔性质公式。

检查一个对象是否满足该精化类型时，编译器首先验证该对象符合主体类型描述 `Base`，随后在局部受检对象栈中绑定 `Itself`（以及存在实际值对象时的 `itself`），并验证 `predicate` 成立。**只有已经建立并证明成立的事实**才能进入当前路径的事实集合，用来支持后续操作；求解结果为 `Unknown` 或未覆盖的路径不能当作已成立使用。

### `requires` 前提与 `ensures` 结果保证

函数、类型构造器或协议接口可以通过 `where` 子句附加前提条件（`requires`）与后置结果保证（`ensures`）：

- **`requires expr`（前提）**：调用方在进入该操作前必须向编译器提供成立依据；在被调函数体内部，该前提成为可安全使用的已知事实。
- **`ensures expr`（结果保证）**：合法调用完成之后，向调用方提供的关于返回值（通常借助具名结果如 `-> result: Integer`）与输入之间关系的事实。

围绕 `requires` 与 `ensures` 存在两条不可逾越的健全性红线：

1. **严禁循环倒证**：绝不允许使用同一次调用尚未获准的 `ensures` 结果保证，反过来去证明该次调用自己的 `requires` 前提。证明顺序必须是严格单向的：先由调用前已成立的事实证明 `requires`，调用获准后才可将 `ensures` 注入后续上下文。
2. **严禁免检公理**：用户声明的任何 `ensures` 结果保证都必须由函数定义体经过静态证明，或在语言明确准许的阶段通过具体执行完成验证后方可交付；**绝不能**把未经验证的用户 `ensures` 当作无条件公理直接喂给求解器。

### 事实的能力边界：它支持什么，不替代什么

在类型系统中，已建立的精化事实与程序其余正交检查层之间存在明确分工。下表列出常见精化事实能够支持的检查以及它们**不能**顺带免除的独立前提：

| 已建立的精化要求 | 直接支持的检查 | 仍然需要独立满足的前提 |
|---|---|---|
| 结构分类（如 `is_tuple(Itself)`） | 该分类本身许可的通用观察 | 具体元素个数、各元素类型或特定字段存在性 |
| 字段存在及其类型 | 该结构操作所需的类型前提 | 字段的模块可见性、有效存储与实际访问许可 |
| trait 实例满足（`T :- Trait`） | 该 trait 声明的方法能力与关联项 | 具体实例化时的合法全局实现与所需环境交付 |
| 长度与下标关系（如 `0 <= i and i < len`） | 带边界前提的序列/索引操作 | 容器本身的访问契约、所有权与活跃内存状态 |
| 可执行的编译期 predicate | 该命题本身的真假及语言准入的推导 | 任意非可判定公式的完备符号求解能力 |

### 成员来源隔离与程序验证边界

- **同名成员不代表同一来源**：如果多个精化事实或能力要求分别引入了同名成员，但指向不同来源（例如两个不同的 trait 各自声明了 `len` 方法），不能因为名字相同就自动合并。必须通过显式实现视角 `.as(Trait)` 或更精确的约束确定唯一来源（参见[成员投影与来源](member-projection.md)）。
- **类型精化与内存程序验证分层**：本篇所讨论的精化要求与 PTC 专注于类型层面的静态性质（类型分类、结构关系、编译期数学整数、行成员、trait 能力等），**不会**自动建立关于任意运行时可变内存状态演化的完整程序验证逻辑；涉及堆内存修改、别名可达性与所有权状态迁移的规格由程序验证与资源管理层负责（参见[程序验证与合约](../resource-management/contracts-and-verification.md)）。

## 常见示例

### 类型分类精化：接纳任意形状的元组

下面的函数为参数 `value` 施加了“必须属于元组分类”的精化要求，因此可以接纳不同长度和不同元素类型的元组，同时拒绝非元组输入：

~~~flurry
fn accept_tuple(value: refines {
    Type.predicates.is_tuple(Itself)
} Any) -> bool {
    true
}

test {
    println("pair: {}", accept_tuple((1u32, true)));
    println("triple: {}", accept_tuple((1u32, 2u32, 3u32)));
}
~~~

运行输出两行：`pair: true` 与 `triple: true`。需要留意的是，精化谓词 `Type.predicates.is_tuple(Itself)` 仅仅建立了“参数类型是元组”的分类事实：它没有限制元组的长度，也没有授予函数体访问第 0 个或第 2 个元素的依据。

接续该定义，传入普通整数会在调用点被静态拒绝：

~~~flurry
-- 拒绝例：u32 不满足 Type.predicates.is_tuple(Itself)。
test {
    let _ = accept_tuple(1u32); -- 编译错误：精化前提未满足
}
~~~

### 结合 `requires` 与 `ensures` 构建编译期契约链

前提与结果保证可以在多个编译期函数之间串联成一条由 PTC 自动验证的证明链：

~~~flurry
pure comptime fn next_index(index: Integer) -> result: Integer
where ensures result == index + 1
{
    index + 1
}

pure comptime fn checked_index(index: Integer, length: Integer) -> Integer
where requires 0 <= index and index < length
{
    index
}

pure comptime fn next_checked_index(index: Integer, length: Integer) -> Integer
where requires 0 <= index and index + 1 < length
{
    let next = next_index(index);
    checked_index(next, length)
}

test {
    const NEXT: usize = next_checked_index(2, 4).as(usize);
    println("next index: {}", NEXT);
}
~~~

运行输出 `next index: 3`。观察证明链如何一步步闭合：

1. `next_checked_index` 入口处已知调用前提 `0 <= index` 与 `index + 1 < length`。
2. 调用 `next_index(index)` 后，其 `ensures` 子句向当前事实集合注入 `next == index + 1`。
3. 调用 `checked_index(next, length)` 需要证明 `0 <= next` 且 `next < length`。PTC 整数理论结合前两步事实推出 `0 <= index + 1`（因 `0 <= index`）以及 `index + 1 < length`，证明成功。
4. 特别注意：这里使用的是无溢出边界的编译期数学整数 `Integer`，而不是定宽机器整数（如 `u32`）。推理绝不偷用可能发生回绕溢出的机器整数运算等式。

### 拒绝示例：边界越界与禁止循环倒证

接续上文定义，下面的调用因 `3 + 1 < 4` 为假而被静态拒绝：

~~~flurry
-- 拒绝例：index = 3, length = 4 不满足 index + 1 < length。
test {
    const BAD: usize = next_checked_index(3, 4).as(usize); -- 编译错误：requires 前提被证伪
}
~~~

同样，下面的自相矛盾函数试图依靠 `checked_index` 的存在来反向假设输入合法，也会在定义端直接被拒绝：

~~~flurry
-- 拒绝例：缺少证明 index < length 的前提，不能倒证调用合法。
pure comptime fn bad_unchecked(index: Integer, length: Integer) -> Integer
where requires 0 <= index
{
    checked_index(index, length) -- 编译错误：无法证明 index < length
}
~~~

### 组合精化：逻辑连接词 `and` / `or` / `not` 与出现位置细化

精化谓词可以通过 `and`、`or`、`not` 组合多个可证明性质，并与条件分支协同收窄当前路径上的已知事实：

~~~flurry
pure comptime fn bounded_step(index: Integer, length: Integer) -> Integer
where requires 0 <= index and index < length
{
    if index + 1 < length {
        -- 此分支内同时已知 0 <= index、index < length 与 index + 1 < length
        next_checked_index(index, length)
    } else {
        -- 到达上界时安全停留在当前合法位置
        checked_index(index, length)
    }
}

test {
    const STEP_A: usize = bounded_step(1, 4).as(usize);
    const STEP_B: usize = bounded_step(3, 4).as(usize);
    println("steps: {}, {}", STEP_A, STEP_B);
}
~~~

运行输出 `steps: 2, 3`。进入 `if` 真分支后，条件表达式 `index + 1 < length` 作为新的路径事实自动并入当前 PTC 上下文，恰好补齐了调用 `next_checked_index(index, length)` 所需的全部 `requires` 前提；在 `else` 分支中，虽然 `index + 1 < length` 不成立，但入口前提 `0 <= index and index < length` 依然足以支持 `checked_index(index, length)`。

### 精化三值判定结果对照

PTC 在检验任意精化谓词时严格返回三值之一，各结果的语义处理如下表所示：

| 求解结果 | 语义含义 | 编译器动作 |
|---|---|---|
| **成立（Proven）** | 当前上下文事实经合法推理可证该谓词恒为真 | 放行操作，并将该谓词及衍生模式绑定加入后续路径事实集 |
| **证伪（Refuted）** | 当前上下文事实可证该谓词必然为假（如 `3 + 1 < 4`） | 立即报告精化前提违背错误，指出冲突事实来源 |
| **未知（Unknown）** | 缺乏足够依据或触及理论/预算边界，既不能证真也不能证伪 | 在 `ordinary` 或交付点拒绝（绝不自动补真或插入隐式运行时断言）；在 `loose` 上下文按规则保留残余待实例化复验 |

## 与 Rust / Zig / C / C++ 的关键差异

| 语言机制 | 对应用途 | 与 Flurry 精化要求的差异 |
|---|---|---|
| C++ Concepts / `requires` 约束 | 检查模板参数的语法与语义能力要求 | C++ 约束侧重表达式良构性与概念包含；Flurry 通过 PTC 统一组合类型分类、结构性质、编译期数学整数、行关系与 trait 能力，并具备显式的 `ensures` 结果事实传播。[C++ 约束](https://eel.is/c++draft/temp.constr) |
| Rust Trait Bounds | 约束泛型类型必须实现指定 trait | Trait bound 表达接口能力，类似于 Flurry 的 `T :- Trait`；Flurry 在此基础上以统一的 `refines` / `requires` / `ensures` 机制支持值与类型上的逻辑谓词精化。[Rust bound](https://doc.rust-lang.org/reference/trait-bounds.html) |
| Zig `comptime` 断言与 `@compileError` | 在实例化期间执行任意编译期检查 | Zig 在具体实例化时运行检查代码；Flurry 的精化要求允许在定义端对未知参数直接以 PTC 证明契约链闭合，而不必等到所有调用点都单态化后才发现定义体逻辑漏洞 |
| C | 依赖注释文档、断言宏与显式校验协议 | 缺乏语言级精化谓词与静态结果保证传播 |

## 运行时实现设计引导

精化要求在编译期完成验证后，属于纯静态事实，**不要求**在运行时构造或传递额外的“证据对象（proof witness）”。但是，操作本身运行所必需的实际产物（如环境句柄、trait 实现入口、handler 路由以及值主体表示）仍必须完整交付。

此外，必须严格区分**静态精化证明**与**运行时防御检查**：

- 当一条精化要求或 `requires` 前提静态证明失败（或结果为 `Unknown`）时，编译器**严禁**默默将其降级改写为一条运行时 `assert` 或 `abort` 来“让程序编过”。
- 如果开发者希望在运行时对动态输入进行校验并在失败时返回错误或中止，必须在源码中通过显式条件分支、错误处理（`!E T`）或带有明确运行时契约的校验函数表达。

## 编译器实现引导

处理每条精化类型或 `requires` / `ensures` 契约时，建议按以下六步流水线实现：

1. **判定受检类别并压入代词绑定**：先确定受检对象是类型值还是普通值，向局部受检对象栈压入 `Itself`（及值要求时的 `itself`），保持词法 `Self` 栈不变。
2. **检验谓词良定义性**：按普通类型与阶段规则检查谓词表达式本身是否良构；如果谓词内部包含部分观察（例如只有先证明是结构体或数组才能读取的性质），必须先证明该观察的前提，防止对非法对象执行未定义查询。
3. **规约至 PTC 并保留溯源**：将准入的谓词公式规约为 PTC 原子与逻辑连接，完整保留事实来源、符号依赖集合与执行阶段标记。
4. **建立路径事实与模式绑定**：在验证成功的控制流路径（或函数体入口）中注入已建立的事实；若精化包含 `matches` 模式谓词，仅在匹配成功的分支内引入相应绑定。
5. **独立保存成员与适配证据**：精化验证通过后，实际执行成员访问或方法调用时，仍须独立记录成员来源、签名匹配、关联项替换与接收者适配动作，不可仅用一条精化布尔事实替代。
6. **按阶段策略处理残余义务**：在 `ordinary` 上下文中对未决证明义务立即报错或等待合法依赖；在 `loose` 上下文中保留受控残余并在实例化与最终交付前全部兑现。

实现缓存与嵌套作用域时需特别注意两点：第一，嵌套的 `refines { ... }` 只能刷新局部受检对象栈，绝不能覆盖词法 `Self`；第二，PTC 证明缓存的键必须包含**实际的受检对象绑定身份**与上下文事实指纹——两处源码中写出完全相同的谓词文本（例如都是 `itself > 0`），只要作用于不同参数或不同上下文，就绝不是同一次查询。
