# 编译流水线

**语言：** [English](../../../../docs/compilation/phases.md) · 简体中文

## Intro

编译器逐步将源程序转化为可以执行的具体实例。在这一转化过程中，前端面临的需求并非线性单向推进：编译器有时只需要知道一个值的类型签名或行为契约即可继续向下检查，有时却必须先完成一次编译时计算（例如求出条件分支返回的类型、展开编译期配置或计算定长容器的静态维度），才能继续解析或类型检查后续代码。

正因如此，Flurry 中的 **Elaboration（精细化与上下文类型检查）** 与 **comptime（编译时计算）** 并非彼此割裂的两个串行大阶段，而是按需交织（interleaved）进行的。本章定义的“编译阶段”与“交付边界”，用于明确每一层中间产物必须建立哪些语义不变量、允许合法保留哪些尚待后续输入的工作，而不是强制要求编译器“先对整份程序完成全部类型检查，再集中执行全部编译时求值”。理解这一边界，是理解 Flurry 增量编译、两阶段泛型检查以及高级实例 IR（IIR）设计的前提。

---

## 语法

```text
comptime_function -> pure? comptime fn id(parameter*) (-> result)? clauses? (block | (= expr))
comptime_param -> comptime parameter
defer_expr -> defer expr
normal_form_head_application -> expr<argument*>
attribute -> ^expr
```

上述五种源语言构造直接影响编译器在各阶段之间的切换与产物边界：

- **`comptime_function`**：声明可在编译期执行的函数；带有 `pure` 修饰时满足纯编译期求值契约，并可作为类型层计算或范式头定义的基础。
- **`comptime_param`**：将函数或结构的某个参数标记为编译期输入，使其在调用或实例化点参与类型计算与静态特化，并在最终 runtime 传参列表中被消除。
- **`defer_expr`**：在开放定义中显式延迟某项类型或值的编译期求值，使其作为合法残余计算（residual computation）随定义检查结果冻结，待实例化取得具体输入后再行求值。
- **`normal_form_head_application`**：构造保留函数头与实参身份的范式应用（normal-form application），不会仅因实参全部具体化就自动展开函数体。
- **`attribute`**：通过普通表达式为声明、参数或列表元素附着编译期元数据或投影配置（如布局属性、管线投影属性）。

需要明确的是，**AST、HIR、normalization 结果与 IIR 均属于编译器内部表示**，不会引入任何新的用户可见语法或关键字。完整的源语言文法参见[全局语法](../../../../docs/grammar/syntax)。

---

## 正式定义

### 检查、计算和实例

Flurry 将开放定义的检查与具体调用的落地划分为两个互补且可交织的活动：**Normalization（规范化定义检查）** 与 **Instantiation（实例化）**。

1. **定义端检查（Normalization）**：
   Normalization 严格按照当前构造的 `ordinary` 或 `loose` 检查强度检查定义本身，验证所有在定义端必须成立的契约，并将已建立的类型关系、有效证据与语言允许延迟的残余工作整理为稳定产物。在定义检查过程中，如果遇到需要具体值且全部输入已经具备的子计算，相关 comptime 计算可以就地发生，并将求值结果立即反馈给外围 elaboration。
2. **实例端求值与检查（Instantiation）**：
   Instantiation 将具体调用点或类型应用点提供的实参代入冻结的定义产物中，继续执行合法延迟的编译期计算与剩余语义检查。一次定义检查内部如果出现了参数全部就绪的具体调用，该调用可以直接就地实例化，无需等待整个模块或整个工程的源码全部解析完毕。
3. **检查完成与计算完成正交**：
   某段代码完成了规定检查义务，并不意味着其中的所有表达式都已算出具体编译期常量；反过来，某个编译期计算成功产出了具体值，也绝不授权它跳过该位置应满足的类型约束、阶段要求、可见性规则或资源与效应契约。
4. **同一次调用内的双向信息流与求值顺序分离**：
   对同一次函数调用，callee 签名、外围期望类型以及各个实参提供的合法信息共同约束本次调用的推断变量——包括排在后面的实参为排在前面的未标注 lambda 提供参数类型。这一编译期信息流仅决定检查与推导的依据，绝不改变源程序普通实参在 runtime 时的求值顺序与求值次数。
5. **三类未知或参数项的严格区分**：
   编译器在全流水线中必须将三类概念分开建模，不可混为一谈：
   - **定义端刚性参数（rigid parameters）**：在定义体内按其声明契约参与检查，不能为了迁就函数体里的某个操作而被任意特化为具体类型；
   - **运行时依赖项（runtime dependencies）**：携带具有稳定身份（identity）的 runtime 对象引用，参与类型身份与操作环境交付，但不授权编译器在编译期偷读该对象未来的运行时内容；
   - **本次推断新建的未知项（inference metavariables）**：仅在单次调用或局部推导区域内有效，可由兼容约束求解，绝不泄漏到冻结的跨声明产物中。

### 交付边界

编译流水线由五个核心交付边界组成。每个边界都明确划定了“必须兑现的最低语义契约”与“允许合法向下游保留的内容”：

| 产物 | 必须提供的内容 | 可以保留的内容 |
|---|---|---|
| **AST** | 完整的源码语法结构、表达式与模式的分组范围、嵌套属性附着关系与精确源码来源 | 尚未完成的名称解析、类型推导与语义判断 |
| **HIR** | 明确的构造语义种类（含已分派的 take view 专用节点）、词法与模块绑定依据、待解析目标与检查上下文 | 尚待 elaboration 确定的推断类型、trait 协议选择与编译期计算 |
| **Normalization 结果** | 定义端必检义务（含 `ordinary` 契约）的检查结果、可用证据与前提、稳定具名绑定 | 语言规则明确允许的残余计算（residual）和合法类型/环境依赖 |
| **具体实例 IIR** | 所有类型中 comptime 部分的完整求值结果、确定的实例与调用关系、可供目标管线继续处理的高级操作 | 合法的 runtime 依赖替换、结构化控制流、闭包捕获、代数效应、错误处理及其他高级特征 |
| **后端产物** | 已通过目标能力校验并兑现公开类型接口的可执行代码、对象文件与相关元数据 | 按语言 runtime 接口与 ABI 规定在执行期继续运行的工作 |

关于上述边界，有两项关键原则必须严格遵守：

- **IIR 不以 SSA 为前提**：类型中的 comptime 部分在进入 IIR 前必须全部完成，但这既不要求将合法的 runtime 依赖改写为编译期常量，也不要求在进入 IIR 之前就将结构化循环、模式匹配、闭包或效应处理器全部拆散为底层 SSA 指令。
- **范式头不因具体化而展开**：合法的范式头应用（例如 `Identity<u32>`）是类型计算完成后的正式结果之一。它不会因为所有实参已经具体、结果即将进入 IIR、或者其头函数标注了 `pure`，就自动展开为该函数体的返回表达式。

### 失败边界与错误传播

编译流水线对失败状态实行严格的污染隔离与发布门禁：

- 当必需的编译期计算失败、`ordinary` 定义端的必检义务未能完成、缺少合法的 trait 实现证据、或运行时依赖环境无法在调用点合法交付时，编译器**严禁**将占位类型、默认值或残缺实例冒充为成功产物交给后端代码生成。
- 为了支持 IDE 补全与多错误一次性汇报，前端与局部检查允许构造错误占位（error sentinel），使不依赖该错误的其他函数体或分支继续接受分析；但错误占位必须显式携带失败标志并阻断后端代码生成与成功缓存发布。
- 合法延迟的残余工作可以跨越定义检查边界被安全冻结和持久化，但冻结产物绝对不能直接持有上一轮局部推断器的活动状态（活动推断变量、waiter、局部 continuation 或未提交的试探事务）。冻结与重新激活的完整规范见[两阶段计算与冻结](staging-and-freezing.md)。

### 编译专题阅读路线

本目录其余各篇规范按流水线从前端到后端、从单次检查到增量复用的顺序展开，构成完整的编译语义与工程契约：

| 文档 | 核心主题 | 关键交付与边界 |
|---|---|---|
| [源码准备、解析与 HIR](syntax-and-hir.md) | 输入准备、属性前缀链、外层边界与 take view | 静态容器与源码归属、上下文敏感花括号边界、专用 HIR view 节点 |
| [Elaboration 与上下文检查](elaboration.md) | 双向类型信息、刚性参数、实参角色与调用计划 | 跨实参协作推断、源码顺序求值计划、检查强度与事实作用域 |
| [局部依赖与暂停](local-dependencies.md) | Goal 边界、观察、等待登记、唤醒、失败与取消 | 局部受阻工作挂起、无遗漏版本唤醒、生产者失败传播与取消清理 |
| [候选求解与提交](candidate-solving.md) | 结构索引、PTC 交界、事务隔离与不可重放执行 | 精确实现竞争与延迟提交、试探回退范围、禁止在未提交候选中执行不可重放副作用 |
| [两阶段计算与冻结](staging-and-freezing.md) | Interpretation、invocation、残余计算与实例化 | 两种执行载体等价性、冻结边界校验、多次实例化状态隔离 |
| [运行时依赖类型的表示](runtime-dependent-types.md) | 可 intern 的带洞结构、引用端 substitution 与环境计划 | 共享不可变 `TypeCore`、引用端身份比较、本体布局与操作环境分离 |
| [增量查询与诊断](incremental-queries.md) | 稳定结果、依赖指纹、失效传播、循环检测与错误恢复 | 查询边界划分、配置与候选世界依赖、诊断去重与纯 FCU `.flimg` 持久化 |
| [IIR 与代码交付](iir-and-codegen.md) | 高级实例 IR、类型完成条件、降码契约与目标投影 | IIR 验证器不变量、错误与效应双 ABI 隔离、同步替换转换与产物发布检查 |
| [增量编译加速架构与语言局部性约束](incremental-architecture.md) | 推拉混合调度、五级过滤漏斗与六项语言局部性约束 | Early Cutoff 工程保障、`ExportSlot`/`ImplSlot` 分片、单向包依赖隔离 |
| [DOD 数据布局、同构持久化与并行化架构](dod-and-parallelism.md) | 64B 缓存行 SoA、`1+31` 位置无关句柄与无锁并行 | 内存/磁盘同构 `.flimg` 镜像、线程局部 Bump Arena、函数级无锁并行调度 |

---

## 常见示例

### 在检查一次调用时求出参数类型

下面的示例展示了 `comptime` 参数与 `defer` 如何驱动 elaboration 与编译期求值交织协作：

```flurry
use std.prelude.*;

pure comptime fn SelectType(wide: bool) -> Type {
    if wide {
        i64
    } else {
        i32
    }
}

fn keep_selected(
    comptime wide: bool,
    value: defer SelectType(wide),
) -> defer SelectType(wide) {
    value
}

test select_wide {
    let result = keep_selected(true, 7i64);
    println("{}", result);
}
```

运行输出 `7`。在检查 `keep_selected` 的定义时，函数体仅仅把类型为 `defer SelectType(wide)` 的输入原样返回，不需要在 `wide` 尚未具体化之前对其执行任何依赖具体整数宽度的运算，因此定义端 `ordinary` 检查可以直接通过并将 `SelectType(wide)` 冻结为合法残余计算。当调用点 `keep_selected(true, 7i64)` 传入 `true` 后，编译器立即计算 `SelectType(true)` 得到 `i64`，进而核对 `7i64` 与返回类型要求。

各阶段的实际分工与信息流动如下表所示：

| 工作步骤 | 所属阶段 | 取得并交付的信息 |
|---|---|---|
| 检查 `keep_selected` 定义 | Normalization | 确认 `wide` 是 `comptime bool`；形参 `value` 与返回类型共享同一延迟类型 `defer SelectType(wide)`，函数体满足同型交付 |
| 绑定调用实参 | 调用 Elaboration | 将 `true` 绑定至 `comptime wide`，将 `7i64` 归属至普通形参 `value` |
| 计算延迟类型 | Comptime 求值 | 代入 `wide = true` 执行 `SelectType(true)`，得到具体类型 `i64` |
| 完成调用核对 | 调用 Elaboration | 验证 `7i64` 匹配 `i64`，确定 `result` 的类型为 `i64` |
| 交付实例 | IIR 构造 | 移除已消费的 `comptime wide` 参数，仅保留 `fn(i64) -> i64` 的普通值传递；类型中不再残留待求值的 `SelectType` |

### 拒绝例：向 `comptime` 参数传入 runtime 值

如果将运行期才确定的布尔值传入 `keep_selected` 的 `comptime wide` 形参，阶段检查必须明确拒绝：

```flurry
-- 拒绝例：runtime 值不能满足 comptime 参数的阶段要求
fn invalid_dynamic_select(flag: bool) -> i64 {
    keep_selected(flag, 7i64)
}
```

这里 `flag` 是普通 runtime 参数，在编译期没有确定的布尔值，因此无法在进入 IIR 之前完成 `SelectType(flag)` 的类型计算。编译器不得为这种非法跨阶段调用自动合成某种运行时“类型工厂”或动态类型分支来敷衍过关，而必须在阶段检查边界直接报告阶段不匹配错误。

### 相互递归可以依赖已经给出的签名

普通运行时函数之间的相互递归不需要在编译期展开递归调用链：

```flurry
fn is_even(value: u32) -> bool {
    if value == 0u32 {
        true
    } else {
        is_odd(value - 1u32)
    }
}

fn is_odd(value: u32) -> bool {
    if value == 0u32 {
        false
    } else {
        is_even(value - 1u32)
    }
}
```

在检查 `is_even` 的函数体时，编译器只需要读取 `is_odd` 已经建立的接口签名 `fn(u32) -> bool`，而不要求先检查完 `is_odd` 的函数体，更不要求在编译期求出 `is_odd(value - 1u32)` 的运行值；检查 `is_odd` 时亦然。因此，“函数体之间通过已知签名形成相互引用”属于完全合法的普通递归，而“两项编译期求值各自必须先拿到对方尚未产出的具体值”才是必须拒绝的真实求值环（详见[增量查询与诊断](incremental-queries.md)）。

### 范式头在具体实例中保持身份不展开

```flurry
pure comptime fn Identity<T: Type> -> Type {
    T
}

fn pass_through(x: Identity<u32>) -> Identity<u32> {
    x
}

-- 拒绝例：即便实参 u32 已具体化，Identity<u32> 也不会自动展开为 u32
fn reject_unwrapped(x: u32) -> Identity<u32> {
    x
}
```

即便 `pass_through` 的全部类型输入已经完全具体并准备好进入 IIR，`Identity<u32>` 仍然保留其范式头身份，而不会被编译器擅自替换为 `u32`。因此 `reject_unwrapped` 必须报错，而不能在进入 IIR 时“顺便展开”。

### Elaboration 与 Comptime 的单调用交织过程

下面的示例展示在同一次调用中，编译期类型计算如何与双向实参推断交替推进：

```flurry
use std.prelude.*;

pure comptime fn BucketType(use_wide: bool) -> Type {
    if use_wide {
        u64
    } else {
        u32
    }
}

fn map_bucket(
    comptime use_wide: bool,
    value: defer BucketType(use_wide),
    mapper: fn(defer BucketType(use_wide)) -> defer BucketType(use_wide),
) -> defer BucketType(use_wide) {
    mapper(value)
}

test interleaved_call {
    let out = map_bucket(true, 10u64, |n| n + 5u64);
    println("{}", out);
}
```

在这一次调用中，编译流水线并非机械地先做完整个文件的类型推导再运行 comptime，而是沿以下交织序列收敛：

| 交织步序 | 执行子系统 | 消费的已知事实 | 产出的新事实 |
|---|---|---|---|
| 1 | Elaboration | 读取 `map_bucket` 的冻结定义签名与形参角色 | 绑定 `use_wide = true`，发现 `value` 与 `mapper` 参数依赖 `BucketType(use_wide)` |
| 2 | Comptime 求值 | `use_wide` 已具备具体常量 `true` | 就地求出 `BucketType(true) = u64` |
| 3 | Elaboration | `BucketType(use_wide)` 已收敛为 `u64` | 验证第 2 实参 `10u64` 匹配 `u64`，并向未标注 lambda `\|n\| n + 5u64` 注入参数期望类型 `u64` |
| 4 | Elaboration | `n: u64` 已确立 | 检查 lambda 主体 `n + 5u64` 得到返回类型 `u64`，满足外围签名契约 |
| 5 | Instantiation → IIR | 所有类型 comptime 部分已完成 | 消去 `comptime use_wide`，交付 `fn(u64, fn(u64) -> u64) -> u64` 的具体实例 IIR |

### 错误占位隔离与后端门禁

在交互式编辑或批量编译中，一个模块内可能同时包含合法函数与存在类型错误的函数：

```flurry
fn valid_helper(x: i32) -> i32 {
    x + 1i32
}

-- 拒绝例：返回类型与主体表达式类型冲突
fn broken_caller() -> bool {
    valid_helper(10i32)
}
```

当 `broken_caller` 检查失败时，前端可以为 `broken_caller` 的返回结果生成带失败标志的错误占位，以继续检查同文件中不依赖 `broken_caller` 的其他声明（如 `valid_helper`），从而一次性报告全部独立错误。但只要目标构建闭包中包含任何带有失败标志的必检义务，流水线的 IIR 门禁与产物发布门禁就会严格拦截，绝不允许把带有错误占位的实例送往代码生成。

---

## 与相邻语言子系统的边界交互

编译流水线的交付契约并非孤立存在，而是与 Flurry 的核心语言机制逐一咬合：

| 协作子系统 | 流水线阶段定位 | 核心不变量与责任分工 |
|---|---|---|
| **属性与宏系统** | 输入准备 → AST/HIR | 模板宏与构造宏在进入 HIR 前确定静态展开边界；`^expr` 属性求值接入 comptime 并进入依赖追踪 |
| **Trait 与特化求解** | Elaboration / Instantiation | 候选试探封闭在局部事务内；未决高精度候选阻断提前提交；静态分派证据在进入 IIR 前彻底物化 |
| **运行时依赖类型** | Normalization → IIR → 降码 | `TypeCore` 跨边界共享，引用端 `substitution` 随实例化绑定；环境交付计划保留至代码生成 |
| **资源、效应与错误处理** | Normalization → FnVerify → IIR | 内存效果与可达性在函数级并行单元就地验证；错误值传播与代数效应在 IIR 中保持独立 ABI 边界 |
| **管线投影（Pipeline Projection）** | Normalization（公开接口）→ IIR（目标后端） | 前端仅凭声明签名与属性先确立宿主可见接口；投影后端接收完整 IIR 后独立核验目标依赖与 intrinsic |

---

## 与 Rust / Zig / C / C++ 的关键差异

不同系统语言采用各自适配语言语义的编译分层设计：

- **Rust**：`rustc` 同样使用 HIR 与 MIR 等多级表示分别承载语法去糖后的语义结构与控制流/借用分析所需的中层操作（参见 [Rust HIR](https://rustc-dev-guide.rust-lang.org/hir.html)、[Rust MIR](https://rustc-dev-guide.rust-lang.org/mir/index.html)）。Flurry 的流水线契约在此之外进一步明确区分了三类边界：定义端 `ordinary`/`loose` 契约、可冻结的合法残余计算（residual），以及“类型 comptime 部分已完成但保留高级结构与合法 runtime 依赖”的 IIR；因此不能仅凭命名把 Flurry IIR 简单等同于某种 SSA 化中层 IR。
- **Zig**：Zig 广泛利用 `comptime` 参数在调用点参与类型计算与实例特化，依赖实例化时对函数体的延迟检查。Flurry 同样支持编译期参数驱动的实例化，但为 `ordinary` 定义额外规定了定义端必须依据显式契约完成的检查，并引入了实参具体化后仍不展开函数体的范式头语义。
- **C++**：C++ 模板通过实参推导、替换（SFINAE）与 Concepts 约束组织泛型实例化。Flurry 的两阶段机制在定义端即可区分刚性参数与可延迟残余，并通过统一的 elaboration/comptime 交织调度取代两阶段名称查找的特殊规则。
- **C**：C 语言本身不提供开放定义的编译期类型计算与泛型契约检查机制，通常通过预处理器宏或外部代码生成先构造出具体源码，再交由编译器统一检查。

两阶段用户级语义与各语言的详细对照参见[两阶段检查与实例化](../comptime/normalization-and-instantiation.md#与-rust--zig--c--c-的关键差异)。

---

## 运行时实现设计引导

从流水线视角来看，编译期与运行期之间的责任划分应当清晰彻底：

1. **编译期分析完全退场**：生成的目标程序只接收普通运行时参数、资源所有权与已检查好的操作环境，绝不会在每次运行时调用时重启 elaboration、候选搜索或 PTC 命题求解。所有已在编译阶段确定的类型计算与静态分派证据都在降码前被彻底消费。
2. **保留语言规定的运行期语义**：类型计算完成并不意味着消除运行期工作。源码明确编写的条件检查、值相关布局所需的运行期尺寸计算、Splice 方法携带的运行期逻辑、代数效应的控制流协议以及运行时依赖环境的传递与取得，都必须原样保留并在运行期准确兑现。
3. **表示变换不得破坏可观察行为**：后端可以自由优化内部表示、栈帧布局与执行载体（如内联、寄存器分配或环境消除），但必须严格保持源程序规定的实参求值次数、求值次序、错误与效应控制流、运行时依赖 identity 以及资源清理（`Drop`）顺序。两个表达式拥有相同的静态类型，本身并不构成任意重排它们求值顺序的依据。

---

## 编译器实现引导

### 分层架构与按需回边

下面的流程图展示了编译流水线各层产物与按需交互的方向：

```mermaid
flowchart TD
    A["工程输入与宏准备"] --> B["AST"]
    B --> C["HIR"]
    C --> D["Elaboration 与 normalization"]
    D <--> E["Comptime interpretation / invocation"]
    D --> F["冻结检查结果与合法残余计算"]
    F --> G["Instantiation"]
    G <--> E
    G --> H["IIR：高级具体实例"]
    H --> I["目标验证与后续降码"]
    I --> J["代码和产物"]
```

图中的双向边表示**按需驱动的数据请求**，而非对整份源程序的反复重跑。为了避免不必要的阻塞与虚假依赖环，编译器应将跨阶段请求明确划分为三类粒度：

| 请求类别 | 典型场景 | 是否需要等待计算体完成 |
|---|---|---|
| **结构读取** | 读取已解析的模块树、声明身份、字段名列表或函数显式签名 | 否，直接读取已建立的结构表 |
| **契约查询** | 相互递归调用校验、检查某泛型参数已声明的 trait 约束或效果契约 | 否，仅依赖接口头部与定义端契约 |
| **具体值需求** | 求值 `defer` 类型、`inline if` 编译期条件、常量数组长度或属性配置对象 | 是，必须触发并等待对应 comptime 计算产出合法结果 |

只有第三类请求必须等待具体值本身；把第一类或第二类请求错误升级为第三类请求，是制造伪循环依赖和破坏增量早停（Early Cutoff）的常见根源。

在作用域与身份管理上，静态作用域来源于满足无子句限制的 `mod`、`struct`、`enum`、`union` 定义（完整的模块树、源码发现与宏准备规则见[代码组织](../code-organization/index.md)）。编译器内部必须将以下五类身份严格分离存储，绝不复用同一个整数编号或名称字符串承担全部语义关系：

1. **声明身份（Declaration Identity）**：跨模块、跨编辑稳定标识某条声明；
2. **包构建实例（Package Build Instance）**：区分同一源码包在不同 `build.mode`、目标平台或特性配置下的独立构建视图；
3. **类型身份（Type Identity）**：包含范式头、comptime 实参与运行时依赖槽位的完整类型等价边界；
4. **局部绑定（Local Binding）**：函数或块作用域内的变量、形参与模式绑定；
5. **临时推断变量（Inference Metavariable）**：仅存活于单次局部求解区域内的短生命周期占位。

### 六项交付检查门禁

在每一层边界移交产物前，编译器应执行以下可验证的门禁检查：

1. **HIR 门禁**：确认每个源构造均已归类为明确的语义节点并保留可追溯来源；所有 `take view` 操作已按操作种类形成专用 HIR 节点，不再停留在未分派的通用后缀文本形式。
2. **Normalization 门禁**：确认定义端所有必需的 `ordinary` 义务均已检查完毕，已采纳的证据完整附带其适用前提（premises），且没有任何失败的必检义务被静默忽略。
3. **冻结门禁**：确认仅将语言规则明确允许的残余计算写入冻结产物；彻底结束或取消本次局部区域内的所有任务，并断言冻结图中不存在指向活动推断槽位、waiter 或局部 continuation 的裸引用。
4. **Instantiation 门禁**：确认所有类型位置上的 comptime 计算均已求出最终结果（包括合法保留的范式头），实例化端补充检查全部通过，且所有运行时依赖均具备种类与作用域合法的引用端替换（substitution）。
5. **IIR 与目标门禁**：IIR 验证器先确认所有高级操作的接口、阶段、控制目标与环境交付关系完备；随后目标后端再独立校验自身支持的操作集、intrinsic 契约、内存布局与调用约定。
6. **产物发布门禁**：在对外输出二进制、对象文件或持久化镜像前，核验目标约束、对应安全等级（`safe` / `unsafe` / `verified`）的必检义务全部闭合；若任一环节失败，完整保留指向源定义、调用链与宏展开点的诊断来源链。

### 复用隔离与成本观测

对于语义完全相同的稳定依赖，编译器可以只触发一份可复用的计算并共享其冻结产物，但绝不能将不同输入实参、不同构建配置实例或不同目标平台的工作错误合并到同一个缓存键下。在性能分析与回归验收中，编译器应分别统计**源码解析、局部求解与候选搜索、编译时求值、实例化扩展以及目标代码生成**五项独立成本，而不能简单用 AST 节点数量估算整个编译管线的工作量。
