# PTC 组合、证明与诊断

**语言：** [English](../../../../../docs/type/propositional-constraints/solver-protocol.md) · 简体中文

## Intro

在真实的类型检查任务中，单个约束往往同时横跨多个语义领域：例如一次泛型调用可能同时依赖类型身份等价（`EUF`）、数组或列表的整数长度边界（`INT`、`SEQ`）、以及某个 trait 实例在当前包环境中的存在性（`TRAIT`）。单独的 theory 求解器只能理解自己负责的那部分约束，必须有一套严谨的**组合协议**来协调多个求解器如何交换事实、何时可以结束搜索，以及如何向用户给出诚实且可复现的诊断。

整个组合协议中最核心、最容易被忽视的可靠性边界是：

> **没有发现矛盾，不等于已经构造出符合源程序语义的合法反例。**

一个求解器在抽象布尔赋值下返回“可满足（SAT）”，只说明在当前的抽象视角下尚未找到冲突；在将它报告为 `NotEntailed` 并向用户呈现反例之前，协议必须经过联合模型验证，确认这组赋值确实能够对应到源程序语义中合法、可构造且自洽的输入。

## 语法

本篇规范 Flurry 编译器内部的组合证明协议与诊断契约，不新增任何 Flurry 源码语法。文中出现的 `Γ`、`Q`、`SAT`、`UNSAT`、`activation guard`、有限域析取以及下方的伪代码，均仅作为内部算法规格记号。

## 正式定义

### 1. 蕴含归约与反例验证边界

检查当前环境事实 `Γ` 是否逻辑蕴含目标命题 `Q`（记作 `Γ ⊢ Q`），在逻辑上等价于检查合取公式 `Γ AND NOT Q` 是否不可满足（`UNSAT`）：

- **不可满足（`UNSAT`）方向**：只要所有参与推理的抽象规则与 theory 传播规则都是可靠（sound）的，一份完整的 `UNSAT` 证明就足以可靠地确立 `Γ ⊢ Q` 为 `Entailed`。
- **可满足（`SAT`）方向**：布尔层与各 theory 共同得出的一组“完整抽象赋值”，最初仅仅是一个**候选抽象模型**。协议必须继续检验该模型能否代表源语言语义中的真实合法输入：
  - 若联合验证通过并构造出源语义见证，返回 `NotEntailed(witness)`；
  - 若联合验证发现隐藏的跨理论矛盾或非法约束，将其提取为带解释的引理（lemma）加回布尔层继续求解；
  - 若因存在未解释函数调用、超出判定片段或缺失信息而无法验证，返回 `Unknown`，严禁将抽象占位值冒充真实反例输出。

### 2. 查询结果、阶段处理与作用域有效性

四种查询结果（`Entailed`、`NotEntailed`、`Unknown`、`IllFormed`）的定义以及 `ordinary`/`loose`/`assumes` 的阶段处置规则，完整沿用[PTC 总览](index.md)。

此外，每一条局部结论只在**其全部支持前提与外部依赖保持有效**的范围内成立：

- 当控制流离开所在分支或模式匹配臂时，依赖该路径 guard 的结论失效；
- 当具体实例化绑定改变、目标平台配置（`target`）改变、或可见 trait 实现环境（`world`）发生变化时，不得无条件复用旧缓存中的证明或否定结果。

### 3. `ensures` 契约的支撑与兑现义务

用户函数声明的 `ensures` 后置条件可以作为合法事实进入调用方环境，用于支撑 normalization 与后续操作的类型检查，但绝不是免检公理：

1. **调用前先证 `requires`，调用后才用 `ensures`**：只有前置条件被满足的合法调用，才允许把对应的结果保证加入已知事实集合。
2. **最终交付前必须完成兑现**：一条 `ensures` 要么在函数定义端通过静态证明确立，要么在语言阶段规则允许的范围内，在具体实例化求值时通过实际执行验证。
3. **未兑现保证阻断依赖实例交付**：如果定义端证明与获准的具体验证均失败，不仅该函数实例自身失败，**所有在检查过程中依赖了该未兑现 `ensures` 的下游实例都不得交付**。

## 常见示例

### 示例 1：有限域结果保证（`ensures`）进入下游前置约束（`requires`）

以下程序定义一个仅有两个变体的枚举 `StorageKind` 与一个类型工厂 `StorageType`。工厂通过 `ensures` 保证其返回值必为 `u32` 或 `f32`，而下游 `supported_size` 恰好依赖这一析取作为前提：

~~~flurry
enum StorageKind {
    integer,
    real,
}

pure comptime fn StorageType(kind: StorageKind) -> result: Type
where ensures result == u32 or result == f32
{
    kind match {
        .integer => u32,
        .real => f32,
    }
}

pure comptime fn supported_size(T: Type) -> usize
where requires T == u32 or T == f32
{
    Type.size_of(T)
}

pure comptime fn selected_size(kind: StorageKind) -> usize {
    let Selected = StorageType(kind);
    supported_size(Selected)
}

test {
    const INTEGER_SIZE = selected_size(.integer);
    const REAL_SIZE = selected_size(.real);
    println("integer size: {}", INTEGER_SIZE);
    println("real size: {}", REAL_SIZE);
}
~~~

运行测试输出两个具体类型在当前目标平台上的字节大小（例如 `integer size: 4` 与 `real size: 4`）。

让我们拆解检查 `selected_size` 时组合协议的工作过程：

1. 调用 `StorageType(kind)` 无额外 `requires`，合法通过后向环境注入保证：`Selected == u32 or Selected == f32`；
2. 内部调用 `supported_size(Selected)` 提交目标 `Q := (Selected == u32 or Selected == f32)`；
3. 求解器构造 `Γ AND NOT Q`，即同时要求已有有限域析取与目标否定成立：

~~~text
已有事实：Selected = u32 OR Selected = f32
候选反例：Selected != u32 AND Selected != f32
联合结果：冲突（UNSAT -> Entailed）
~~~

这个例子揭示了组合层的一个关键陷阱：**如果实现仅仅把 `Selected`、`u32`、`f32` 作为普通项登记到 EUF 等式表，却丢弃了布尔层中的有限域析取 `Selected = u32 OR Selected = f32`**，那么仅凭两个不等式 `Selected != u32` 和 `Selected != f32`，EUF 模块会认为没有冲突！然而，这绝不能被当成源程序反例，因为 `StorageType` 的两个匹配分支已经穷举了 `StorageKind`，根本不存在产生第三种类型的执行路径。

同时，工厂自身必须对两个分支分别兑现 `ensures`：
- `.integer` 分支返回 `u32`，满足 `u32 == u32 or u32 == f32`；
- `.real` 分支返回 `f32`，满足 `f32 == u32 or f32 == f32`。

### 示例 2：错误的 `ensures` 不是可随意填写的公理

为了对比，下面有意构造一个违背自身 `ensures` 承诺的类型工厂：

~~~flurry
-- 拒绝：.real 分支返回 bool，违反 ensures (result == u32 or result == f32)
pure comptime fn BrokenStorageType(kind: StorageKind) -> result: Type
where ensures result == u32 or result == f32
{
    kind match {
        .integer => u32,
        .real => bool,
    }
}
~~~

该错误的检查与阻断遵循两条严格规则：

1. 定义端检查 `.real` 分支时，直接发现 `bool == u32 or bool == f32` 不成立；
2. 即使在允许延迟具体验证的阶段规则下，当任何具体调用触发 `BrokenStorageType(.real)` 时，验证仍必须失败；并且任何在检查过程中曾消费过 `BrokenStorageType` 之 `ensures` 契约的下游实例，都绝对不能进入最终产物交付。

### 示例 3：未解释调用的抽象模型不是合法反例

与 `BrokenStorageType(.real)` 这种完全可复现的具体失败相反，考虑一个包含未解释纯函数调用 `f(x)` 的符号查询：

~~~flurry
pure comptime fn opaque_size_hint(seed: Integer) -> Integer {
    -- 假设该函数体超出基础静态片段，求解器在符号层将其视为未解释项
    seed * seed + 1
}

pure comptime fn requires_positive_hint(seed: Integer) -> Integer
where requires opaque_size_hint(seed) > 0
{
    seed
}
~~~

如果在符号 `seed` 上直接询问 `Γ ⊢ opaque_size_hint(seed) > 0`：

- 求解器在抽象建模时，可能为未解释项 `opaque_size_hint(seed)` 分配一个任意抽象占位返回值 `v0 = -1`，从而在抽象层同时满足 `Γ` 与 `NOT Q`（`-1 <= 0`）；
- 但在联合模型验证阶段，组合层检验第 4 条（未解释调用能否由合法源计算实现）时发现：`seed * seed + 1` 在任何数学整数输入上都无法产生 `-1`，抽象模型无法证实对应合法源执行；
- 此时协议必须保留 `Unknown`，而**绝不能**把这个虚构的占位值 `v0 = -1` 打印进用户诊断消息，冒充一个真实存在的反例实参。

### 示例 4：逐步追踪 `prove(context, goal)` 的完整执行轨迹

回到示例 1 的 `selected_size(kind)`，将内部调用 `supported_size(Selected)` 展开为组合协议的逐步状态转移，可以清楚看到布尔层与 EUF 如何协作：

| 步骤 | 协议动作 | 布尔层状态 | EUF / Theory 状态 |
|---|---|---|---|
| 1 | `check_well_formed` | 确认 `Selected`、`u32`、`f32` 均为合法 `Type` 项 | 无异常，进入求解 |
| 2 | 构造 `Γ AND NOT Q` | 子句 C1: `(p1 OR p2)`，C2: `NOT p1`，C3: `NOT p2`（其中 `p1 := (Selected == u32)`，`p2 := (Selected == f32)`） | 登记 `Selected`、`u32`、`f32` |
| 3 | `propagate_boolean_literals` | 由单位子句 C2、C3 推得 `p1 = false`、`p2 = false` | 等待接收文字 |
| 4 | 单位传播检查 C1 | `p1 = false` 且 `p2 = false` 使 C1 变为空子句 -> **基决策层冲突** | 甚至无需额外决策分支 |
| 5 | `conflict_at_query_base` | 返回 `Entailed(proof)`，证明引用 `StorageType` 的 `ensures` 契约 | 交付合法调用证据 |

如果把目标换成另一个需要跨理论协作的查询，例如已知 `Selected == u32 or Selected == f32` 且要求证明 `Type.size_of(Selected) == 4`（在 `u32` 与 `f32` 均为 4 字节的目标上）：
1. 布尔层分别在两个决策分支尝试 `p1 = true`（推 `Selected == u32`）与 `p2 = true`（推 `Selected == f32`）；
2. 在分支 1 中，EUF 通过同余传播 `size_of(Selected) == size_of(u32)`，LAYOUT 提供 `size_of(u32) == 4`，与目标否定 `size_of(Selected) != 4` 产生冲突，学习带 guard 子句 `NOT p1` 并回退；
3. 布尔层单位传播迫使 `p2 = true`，在分支 2 中同理经 `f32` 产生冲突，学习 `NOT p2`；
4. 两条学习子句与有限域析取 `(p1 OR p2)` 在基决策层矛盾，协议最终返回 `Entailed(proof)`。

## 与 Rust / Zig / C / C++ 的关键差异

本篇规定的内容属于 Flurry 编译器内部的命题证明与组合协议，在 C、C++、Rust 或 Zig 中并不存在一条一一对应的源码级语法构造。它们在工程上对应的机制分别是：

| 对比维度 | Rust / C++ / Zig / C 的实践 | Flurry PTC 组合协议的要求 |
|---|---|---|
| 泛型约束检查 | Rust trait solver、C++ concepts 规范化、Zig `comptime` 按实例求值 | 统一的 CDCL(T) 协调层驱动多领域 theory 协作，明确分离 `Entailed` / `NotEntailed` / `Unknown` / `IllFormed` |
| 反例与诊断可信度 | 依赖各自类型推导或模板展开报错 | 抽象 SAT 仅作候选模型，必须通过联合源语义验证才能报告反例 |
| 后端状态隔离 | 取决于具体编译器实现 | 不得把任何外部或内部 SAT 求解器的原始返回状态直接当作语言层的接受或拒绝规则 |

## 运行时实现设计引导

1. **优化删除运行时检查的合法性边界**：如果某项静态证明用于支撑后端消除运行时检查（例如消除越界检查或不可达判别分支），编译器必须先确认“消除该检查”本身就属于原操作语义契约所允许的优化，且该证明所依赖的目标配置（`target`）、对象环境与调用来源在代码生成完成之前均未失效。
2. **禁止链接或交付半成品实例**：编译期验证失败（包括 `assumes` 失败或 `ensures` 兑现失败）不得在产物目录或内存中残留任何可链接的半成品实例。
3. **实例缓存区分“检查中”与“已交付”**：实例缓存必须显式区分正在检查中的条目（in-progress）与已经完成全部验证并获准交付的条目（delivered），防止在相互递归或循环依赖的场景中，下游错误地消费了尚未兑现的 `ensures` 保证。

## 编译器实现引导

### 1. 布尔协调层（CDCL(T) / DPLL(T) 架构）

PTC 采用经典的 **CDCL(T) / DPLL(T)** 分工架构：布尔核心负责变量决策、单位传播（unit propagation）、冲突分析与子句学习；各个领域的 theory 求解器负责接收与其相关的文字赋值、基于领域知识传播新文字，并在检测到领域矛盾时构造精确的冲突解释。

CDCL(T) 源自自动定理证明与 SMT 领域，其核心工程优势在于将通用命题搜索与领域专用推理解耦，使编译器可以模块化地接入或升级不同 theory 而不改动搜索框架。需要强调的是，采用这一分工**并不要求**把整门 Flurry 语言编码后外包给某个现成的外部 SMT 求解器产品（理论背景参考 [DPLL(T) 原始论文](https://homepage.cs.uiowa.edu/~tinelli/papers/NieOT-JACM-06.pdf)）。

核心证明循环的参考伪代码如下：

~~~text
prove(context, goal):
    check_well_formed(context, goal)
    scoped_formula := context AND NOT goal
    initialize_boolean_abstraction(scoped_formula)

    loop:
        propagate_boolean_literals()
        distribute_new_literals_to_theories()
        collect_explained_propagations_and_conflicts()

        if conflict:
            learn_guarded_clause()
            if conflict_at_query_base:
                return Entailed(proof)
            backtrack_all_modules()
            continue

        if budget_exhausted:
            return Unknown(residual, dependency_summary)

        if assignment_complete:
            joint := validate_joint_model()
            if joint.is_source_witness:
                return NotEntailed(joint.witness)
            if joint.has_explained_conflict:
                add_lemma(joint.explanation)
                continue
            return Unknown(joint.missing_interpretations)

        make_boolean_decision()
~~~

关于启动阶段的 `check_well_formed(context, goal)`：

- 良定义检查本身可能生成前置义务（例如确认字段存在后再形成字段类型观察项）；
- 若发现明确不适用或非法的操作，立即报告 `IllFormed` 并终止本次求解；
- 若良定义前提因为输入尚未确定而暂时未决，须按语言允许的延期规则保留义务，绝不能先构造出一个非法项并将其混入抽象模型。

### 2. 每个 Theory 求解器的标准接口与不变量

所有接入 CDCL(T) 协调层的 theory 模块（EUF、TYPE、MATCH/REL、TRAIT、LAYOUT、INT、SEQ、ROW、BV、PRED 等）必须严格兑现以下七项接口职责与不变量：

| 接口职责 | 必须维持的核心不变量 |
|---|---|
| 登记项与文字 | 每个登记项的 `sort`、良定义前提与语义身份必须完全明确，不得隐式跨 sort 混用 |
| 接受赋值 | 正文字与负文字的语义必须对称严谨；严禁把负文字简化为“正向查询失败” |
| 传播（Propagation） | 每一条推导出并回传给布尔层的新文字，必须附带可审计的最小支持前提 |
| 冲突解释（Conflict Explanation） | 返回的冲突前提集合在当前部分赋值下必须确实构成领域逻辑矛盾，供冲突分析生成学习子句 |
| 决策层回退（Backtracking） | 回退到指定决策层时，等价类状态、索引表、待传播队列、解释森林与模块局部缓存必须完全一致恢复 |
| 模型片段（Model Fragment） | 在完整赋值下输出本域的模型片段时，必须显式标注哪些值拥有完整具体解释，哪些只是抽象占位符号 |
| 残余报告（Residual Report） | 无法推进时须清楚记录原始操作、缺失的前提、超出的受限片段以及已消耗的确定性预算 |

**Activation Guard 与子句学习**：在任何局部作用域（如 `if` 分支或 `match` 臂）内学习到的冲突子句，都必须附带该作用域对应的 activation guard。离开分支时只需停用该 guard，即可阻止局部学习子句在外部生效，同时不必丢弃全局有效的学习成果；如果遗漏 guard，局部前提就会通过学习子句悄然泄漏到其他分支，破坏类型系统可靠性。

### 3. 跨理论通信、显式桥接表与联合模型验证

多理论协作必须遵循严格的边界，避免错误套用不成立的组合完备性假设：

1. **共享等式严格限于同一语义域**：等式只能在相同的逻辑 `sort` 之间通过 EUF 交换。数学整数与定宽机器位向量、类型语义相等与保留头形状（`HasHeadShape`）、错误行包含关系与运行时值重编码之间，均存在语义鸿沟，必须通过显式的桥接契约连接，绝不能直接合并为同一等价类：

| 源域 <-> 目标域 | 允许的显式桥接方式 | 禁止的隐式混淆 |
|---|---|---|
| 机器定宽整数（`BV`）<-> 数学整数（`INT`） | 在操作契约确立无溢出／明确范围边界后执行有前提桥接 | 禁止把可能回绕的 `u32` 加法直接当作永不溢出的数学整数加法 |
| 类型语义相等（`EUF`）<-> 保留头形状（`MATCH`） | 仅由已知构造来源或单射构造子建立头形状 | 禁止因为语义类型相等就盲目反推出同一构造来源头 |
| 错误行包含（`ROW`）<-> 值重编码（降码操作） | 由 `RowSubset` 证明配合显式标签重编码证据 | 禁止把 `RowSubset` 直接当作通用容器子类型或隐式值转换 |
| 布局大小观察（`LAYOUT`）<-> 整数比较（`INT`） | 先验证合法固定表示前提，再把 `size_of` 结果作为整数项交由 `INT` | 禁止对 `NotSized` 或纯编译时类型构造任意自由整数项 |
| 序列长度观察（`SEQ`）<-> 整数边界（`INT`） | 仅在序列结构确立后注入非负长度 `len(s) >= 0` 与拼接和法则 | 禁止用拼接长度结果倒推非法索引操作前提成立 |

2. **有限域穷尽析取交由布尔层**：经典 Nelson-Oppen 组合定理依赖“稳定无限（stably infinite）”等前提；而定宽位向量（`BV`）、有限枚举、`bool` 等有限域不满足无限域假设，开放行（`ROW`）、参数化类型构造与序列（`SEQ`）同样不能仅凭共享接口相似就宣称满足某种组合完备性定理。对有限域问题，必须将必要的穷尽析取（如 `x == c1 OR x == c2`）显式提交给布尔层参与分支搜索。
3. **联合模型验证的六项必检清单**：当布尔层找到一组完整赋值（`assignment_complete`）时，`validate_joint_model()` 至少必须逐项检查：
   1. **共享项解释一致**：每个跨模块出现的共享项在所有涉及的 theory 中拥有一致的值解释；
   2. **部分函数前提成立**：所有带前提的观察项与部分函数（如字段类型、布局大小、序列索引、除法）在当前模型下满足各自的定义域前提；
   3. **有限域合法性**：所有落在有限域或受限编码域中的元素均满足其合法编码约束（例如 `char` 标量值或定宽 `enum` 合法位模式）；
   4. **未解释调用可实现**：模型中为未解释函数或未展开 `predicate` 赋予的结果，确实能够由合法的源程序执行产生；
   5. **量词与见证覆盖**：全称与存在量词所依赖的见证真正覆盖所声称的范围，而非只检验了几个偶然样本；
   6. **外部身份与环境一致**：运行时依赖对象 identity、trait 实现环境（`world`）、目标配置（`target`）与编译阶段输入完全一致。

只要上述六项中有任何必要项无法验证，联合验证就不得输出 `NotEntailed`，而应返回 `Unknown` 并列明缺失的解释。牢记对称原则：**抽象 `UNSAT`（在规则可靠前提下）构成有效证明，而抽象 `SAT` 永远只是待验证的候选模型。**

### 4. 契约兑现、交付隔离与增量缓存

PTC 的查询缓存与实例化交付状态必须与语言的增量编译模型精确对齐：

- **完整缓存键**：缓存键必须完整纳入待证目标 `Q`、实际支撑该查询的必要前提、有效绑定集合、目标配置（`target`）、检查阶段、可见实现环境（`world`）及其他语义依赖。
- **缓存依赖证明而非裸布尔值**：缓存条目中应保存结构化的依赖证明摘要（支持前提与推理步骤），而不能只存一个孤立的 `true`/`false`，以便上游变更时精确判定失效。
- **`Unknown` 的缓存语义**：`Unknown` 仅表示“在当前配置、前提与预算下未能完成”，绝不是永久否定；当调用点提供更多前提或提升预算时，应允许重新求解。
- **环境变化必须重验**：已证明的 `Entailed` 结论只有在全部支撑前提与环境依赖保持不变时才可复用；一旦 `world`（例如新增或变更了某个 `impl`）或 `target` 改变，所有依赖它们的结果都必须重新验证。
- **交付状态机与循环保护**：每个待检查实例在缓存中区分以下三种状态，防止递归或相互依赖场景误用尚未兑现的 `ensures` 保证：

| 实例缓存状态 | 下游是否可引用其 `ensures` | 是否允许链接与交付 | 状态转换与级联规则 |
|---|---|---|---|
| `Checking`（检查中） | 仅允许登记待验证依赖边，下游进入待兑现状态 | 严禁交付 | 进入函数体与契约验证时创建 |
| `Verified`（已兑现） | 允许直接复用并缓存支撑证明 | 允许交付 | 自身全部 `requires`/`ensures`/`assumes` 及全部上游依赖均已兑现 |
| `Failed`（验证失败） | 拒绝复用；级联将所有曾依赖该条目的下游标为 `Failed` | 严禁交付（不留半成品） | 任一定义端或实例化契约校验失败 |

- **契约检查次序**：调用前先证明 `requires`；调用后才使用合法 `ensures`；`assumes` 严格按规定阶段执行；具体结果验证失败时，所有曾依赖该未兑现保证的实例均不得交付。

### 5. Activation Guard 在多分支学习中的工作示例

考虑函数体内先后出现两个互斥分支 `if c { ... } else { ... }`：

1. 进入 `then` 分支时，协调层分配 `guard_1`，引入 `guard_1 => P`。分支内部求解时学到冲突子句 `guard_1 => (NOT A OR B)`；
2. 退出 `then` 分支时，协调层仅需停用 `guard_1`（置 `guard_1 = false`），该学习子句立即自动变为恒真（不再施加约束），而全局无 guard 的学习子句（如 `NOT C OR D`）得以保留复用；
3. 进入 `else` 分支时分配新的 `guard_2`，引入 `guard_2 => NOT P`，彻底杜绝 `then` 分支中的 `P` 或其派生物泄漏到 `else` 分支中。

### 6. 联合模型验证拒收伪反例的完整示例

下面对比两类常见的抽象 SAT 候选模型，演示 `validate_joint_model()` 如何将它们分别导向引理精化（`add_lemma`）或诚实返回 `Unknown`：

#### 场景 A：有理数松弛产生分数候选，通过整数割引理继续求解

设查询要求在数学整数域上证明 `Γ = { 2 * x == 1 } ⊢ Q`（任意目标 `Q`，即证明前提本身矛盾）：

~~~text
1. 布尔层产生完整赋值：2 * x == 1 为 true，Q 为 false。
2. INT 有理数松弛返回候选模型片段：x = 1/2（标为非整数松弛解）。
3. validate_joint_model() 检查“有限域／整数域合法性”，发现 x = 1/2 不是合法 Integer。
4. 构造可靠整数分割引理：add_lemma(x <= 0 OR x >= 1)，返回主循环继续搜索。
5. 布尔层分别探索 x <= 0 与 x >= 1，两支均在 INT 中冲突。
6. 基决策层冲突 -> 返回 Entailed(proof)，绝不把 x = 1/2 当作反例输出。
~~~

#### 场景 B：未解释调用缺失源执行见证，诚实返回 `Unknown`

设查询包含未展开的高阶编译期调用 `h(k)`，布尔层与 EUF 在抽象赋值下给出 `k = 5, h(5) = 99` 且使 `NOT Q` 成立：

~~~text
1. validate_joint_model() 核对第 4 项（未解释调用能否由合法源计算实现）。
2. 若当前阶段禁止执行 h 或 h 为未知抽象参数，无法证实源语言中确实存在 h(5) == 99 的执行路径。
3. joint.is_source_witness 为 false，joint.has_explained_conflict 为 false。
4. 协议返回 Unknown(missing_interpretations = [h(5)])，并附带完整依赖摘要。
~~~

### 7. 相互递归依赖与未兑现 `ensures` 的级联拦截

假设函数 `F` 声明了有误的 `ensures`，而函数 `G` 在其函数体中调用了 `F` 并依赖该 `ensures` 满足后续某项 `requires`：

~~~flurry
-- 示意：若 F 的 ensures 在具体验证中失败，依赖该保证的 G 实例同样不得交付
pure comptime fn F(n: Integer) -> result: Integer
where ensures result > 0
{
    -- 实际在 n == 0 时返回 0，违反 ensures
    n
}

pure comptime fn G(n: Integer) -> Integer
where requires 0 <= n
{
    -- 依赖 F(n) 的 ensures (result > 0) 支撑下游前提
    checked_positive_stub(F(n))
}
~~~

在实例缓存中：
1. 检查 `G(0)` 时记录依赖边 `G(0) -> F(0).ensures`；
2. 当 `F(0)` 实际求值得到 `0` 并判定 `0 > 0` 失败时，`F(0)` 的状态由 `Checking` 转为 `Failed`；
3. 缓存协调器沿依赖边将 `G(0)` 同步级联标记为 `Failed`，确保既不会输出 `F(0)` 也不会链接交付任何依赖该失效保证的 `G(0)` 实例。

### 8. 诊断分类、验收矩阵与确定性预算

面向用户的诊断必须按根本原因清晰分类，避免把不同层次的问题混为一谈：

| 诊断类别 | 触发原因 | 诊断必须包含的关键信息 |
|---|---|---|
| 非法观察（`IllFormed`） | 越出观察项定义域或缺少形成前提 | 违规观察项源码位置、缺失的定义域前提 |
| 源语义反例（`NotEntailed`） | 联合模型验证通过，存在满足前提但违反目标的合法输入 | 经验证的具体源语义变量赋值、被违反的目标子句 |
| 缺少前提 | 上下文未提供调用或操作所需的关键约束 | 需求来源（被调用函数 `requires`）、当前已知上下文摘要 |
| 未支持片段（`Unknown`） | 约束落入非线性算术、一般递归或开放结构等无完备承诺的片段 | 触发残余的具体运算或谓词、所属受限片段说明 |
| 预算耗尽（`Unknown`） | 在确定性资源上限内未得出最终结论 | 触及的具体预算计数器（项数／决策数／深度等）及当前残余 |
| 非法布局环（`IllFormed`） | 类型定义存在直接或间接的按值递归布局环 | 完整循环字段路径（如 `A.next -> B.head -> A`） |
| 具体契约失败 | 实例化或编译期执行 `assumes` / `ensures` 校验未通过 | 实例化实参、实际求值结果与期望契约表达式 |

尤其需要注意：**递归求值不终止**（执行阶段触发求值深度／步数错误）与**递归 `predicate` 未能在静态层面证明目标**（命题求解返回 `Unknown`）属于两种完全不同的错误，诊断信息必须明确区分。

下表列出组合协议的九项核心回归验收案例，任何实现都必须保持对应结果：

| 验收案例 | 必须保持的检查结果 |
|---|---|
| `a = b` 且 `f(a) != f(b)`，且 `f` 满足同余契约 | 检测到冲突，并给出完整的等式与同余链解释 |
| `A ≈ Any` 且 `Any ≈ B` | 绝不因部分相容关系传递合并 `A` 与 `B` |
| 整数约束 `2x = 1` | 绝不交付有理数 `1/2` 作为合法整数反例模型 |
| 指向未知布局类型的指针 `*T` | 指针本体的大小与对齐仍可依目标配置正常求知 |
| 两个带有开放尾部的行类型 | 绝不凭借当前已见的标签集合宣称完整的行包含关系 |
| 两个位模式掩码兼容但附带未决 guard | 绝不宣称完整模式必然相交 |
| 对全称量词仅抽样测试了少量具体实例 | 绝不据此宣称全称命题在全域上成立 |
| 尝试把一个分支内的局部结论跨分支复用 | 缺少有效 activation guard 时必须拒绝复用 |
| 某函数的 `ensures` 在具体验证阶段失败 | 任何依赖该保证的下游实例均不得交付 |

**确定性资源预算**：求解器的预算控制必须建立在**可重复的确定性计数器**之上，包括最大项数、最大量词实例化次数、最大布尔决策数、最大传播步数以及最大递归展开深度。墙钟时间限制（wall-clock timeout）仅可作为外部保护性补充，绝不能成为使同一份代码在不同机器负载下时而通过、时而拒绝的随机接受策略。

推荐在诊断报告与编译器追踪日志中显式输出触发耗尽的预算维度（如 `decisions_limit`、`instantiation_limit` 或 `term_limit`），以便开发者通过重构谓词、拆分前置约束或提供更具体的中间引理来稳定消除 `Unknown` 残余。
