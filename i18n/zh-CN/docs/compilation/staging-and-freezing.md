# 两阶段计算与冻结

**语言：** [English](../../../../docs/compilation/staging-and-freezing.md) · 简体中文

## Intro

在 Flurry 的两阶段模型中，对一个开放定义进行检查（Normalization）后，编译器往往需要把“尚待具体输入才能求值”的合法计算交付给后续的实例化阶段（Instantiation）或下一次增量编译会话。然而，定义检查是在某个临时的局部求解上下文中完成的——这个上下文里充斥着短生命周期的推断变量、挂起的 waiter 槽位、局部 continuation 以及正在运行的工作栈。显然，编译器绝不能把这一套活动运行时栈原封不动地交给下一个模块或下一次会话继续使用。

**冻结（Freezing）** 正是横亘在定义检查与实例化之间的稳定性契约：它负责在定义检查结束时，把所有已确立的稳定绑定、验证通过的契约以及语言允许延迟的残余工作（residual computation）提纯为自包含的不可变产物，同时彻底清理一切局部求解状态。当后续实例化取得具体输入时，编译器在全新的局部区域内导入这份冻结产物，重建本次专属的替换与执行环境，从而安全、无干扰地完成具体实例的生成。

---

## 语法

```text
defer_expr -> defer expr
comptime_block -> comptime { (definition | statement)* }
comptime_function -> pure? comptime fn id(parameter*) (-> result)? clauses? (block | (= expr))
normal_form_head_application -> expr<argument*>
```

上述源语言构造直接参与定义检查与实例化两阶段的职责划分：

- **`defer_expr`**：在开放定义的类型签名或主体中显式声明某项编译期计算应延迟至实例化输入齐备后再求值。
- **`comptime_block`**：声明一段在编译期明确要求执行的语句块，其副作用与诊断归属须严格受控。
- **`comptime_function`**：声明编译期函数；带有 `pure` 时受纯度与确定性约束，既可作为普通编译期求值函数，也可配合 `<...>` 作为范式头定义。
- **`normal_form_head_application`**：形成保留头身份与实参列表的范式应用，即便所有实参均已具体化也不会自动展开函数体。

关于 `ordinary` 与 `loose` 检查强度、`defer` 以及 `assumes` 的用户级完整语义规则，见[normalization 与 instantiation](../comptime/normalization-and-instantiation.md)。需要说明的是，**“冻结”是编译器内部产物边界概念，源语言不会新增任何 `freeze` 关键字或用户操作**。

---

## 正式定义

### 两阶段交织

Flurry 的定义检查、实例化与编译期计算并不构成单向不可逆的串行流水线，而是按依赖驱动紧密交织：

1. **Normalization 期间的就地计算**：Normalization 严格依据当前构造的 `ordinary` 或 `loose` 契约检查定义。如果定义内部出现需要具体值、且其全部编译期输入已经具备的子计算，相关 comptime 求值可以直接就地发生，并立即把结果反馈给外围 elaboration。
2. **Instantiation 期间的反向唤醒**：Instantiation 将具体实参代入冻结的定义产物，唤醒并继续所有合法延迟的计算与补充检查。求出的具体类型结果可能进一步决定后续实参的类型推断、trait 方法选择或代码接入；而后续展开的检查过程本身又可能产生新的 comptime 求值请求。因此，编译器绝不能用一刀切的“先全部 elaboration，再统一跑 comptime”取代这种交织协作。
3. **运行时依赖的阶段边界**：当类型计算涉及某个 runtime 对象（如 `quote` 运行时依赖参数）时，编译期只能引用其已经准入的稳定身份（identity）或代码描述，绝不允许偷读该对象在运行期的未来内容。进入 IIR 时，类型的所有 comptime 部分必须全部求值完成，而合法的 runtime 依赖则按[运行时依赖类型的两层表示](runtime-dependent-types.md)继续保留。

### 冻结产物的准入与禁止清单

“冻结（Frozen）”并不意味着产物里的每一个值都已经变成具体编译期常量；它的精确含义是：**这份产物完全可以由其自身显式记录的稳定输入和具名绑定独立解释，不再依赖上一轮局部推断器的任何活动内存状态**。

| 内部实体类别 | 冻结产物可否保留 | 具体保存要求与边界理由 |
|---|---|---|
| 显式绑定的形参、常量与可用契约 | **可以** | 保留稳定的参数绑定身份、类型契约及其适用前提 |
| 具有语言合法延迟依据的残余计算（如 `defer`、`inline if` 分支） | **可以** | 保留完整输入绑定、控制依赖条件、延迟依据与诊断来源 |
| 拥有稳定语义身份的 runtime 依赖项 | **可以** | 保留其具名绑定关系与洞签名，不携带具体运行对象地址 |
| 合法保留的范式头应用（如 `Identity<u32>`） | **可以** | 保留头身份与实参列表，不触发函数体展开 |
| 本次推断产生的未解决临时推断变量（metavariable） | **严禁** | 必须在冻结前求解闭合或报错拒绝 |
| 局部调度器的活动 waiter、ready queue 与 continuation | **严禁** | 冻结前必须全部完成或取消，绝不跨边界逃逸 |
| 已失败或未完成的必检 `ordinary` 义务 | **严禁** | 不得冒充成功定义产物交付给实例化或代码生成 |

### 两种执行载体及其语义等价性

编译器内部通过两种互补的执行载体来落实编译期计算：

| 执行载体 | 适用场景与核心职责 |
|---|---|
| **`comptime interpretation`** | 在 elaboration 与 comptime 高度混合的场景中，直接就地解释包含部分符号/类型上下文的中间 IR |
| **`comptime invocation`** | 将自包含的独立 comptime 函数编译为 engine 字节码后高速调用执行 |

无论某次求值由哪一种载体承担，**两者必须严格遵守完全相同的阶段边界、求值次序、类型检查与副作用语义**。实现上允许为解释与字节码调用配置不同的步数或内存资源预算，但预算阈值差异绝不定义两种不同的语言方言或语义子集。

### 范式、控制依赖与精确执行次数

1. **范式头不是待求值的普通调用**：范式应用始终保留其头声明与实参列表；即使全部实参在实例化后都变为具体常量，也不得展开范式头的函数体。合法保留的范式项在进入 IIR 时属于已完成的类型结果，而不是“尚欠执行的残余调用”。
2. **严守控制依赖，禁止投机执行副作用**：当控制分支条件（例如 `inline if` 的编译期布尔条件）尚未确定时，编译器绝不能抢先投机执行所有分支里的 comptime 副作用或诊断语句；只有当控制前提确立后，才激活被选中分支上的计算。
3. **跨边界不增加执行次数**：缺省参数计算、显式 `comptime` 块执行与 `defer` 延迟求值各自遵守语言规定的执行时机与次数；进入增量 query、导入冻结产物或恢复挂起 goal 均不授予重复执行同一次副作用的许可。

---

## 常见示例

### 同一开放定义形成两个彼此隔离的具体实例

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

test multiple_instantiations {
    let narrow = keep_selected(false, 3i32);
    let wide = keep_selected(true, 7i64);
    println("{} {}", narrow, wide);
}
```

运行输出 `3 7`。对 `keep_selected` 完成定义检查并冻结后，其不可变产物保存了 `wide` 的稳定参数绑定以及依赖 `wide` 的残余类型计算 `SelectType(wide)`。两次调用分别在各自独立的局部区域内导入这份冻结定义并填入不同的实参，绝不允许把第一次调用产生的可变推断槽位或求值结果覆写回共享定义、进而污染第二次调用：

```text
冻结的定义：parameter wide: bool; residual T = SelectType(wide); fn(value: T) -> T
实例一（独立区域）：wide ↦ false  ⇒  SelectType(false) ↦ i32  ⇒  fn(i32) -> i32
实例二（独立区域）：wide ↦ true   ⇒  SelectType(true)  ↦ i64  ⇒  fn(i64) -> i64
```

上述三行仅用于示意冻结产物与实例状态的关系，并非 Flurry 源码语法。

### 普通编译期计算与范式应用的区别

```flurry
pure comptime fn Identity<T: Type> -> Type {
    T
}

typealias Element = Identity<u32>;

fn keep_element(value: Element) -> Element {
    value
}
```

在 `keep_element` 中，虽然 `Identity<u32>` 的实参 `u32` 完全具体，但 `Element` 仍严格保持 `Identity<u32>` 这一范式头类型身份，编译器不会通过展开 `Identity` 的函数体推导 `Element == u32`。因此 `keep_element` 合法，而下面这条缺少显式交付依据的独立函数必须被拒绝：

```flurry
-- 拒绝例：范式头 Identity<u32> 不展开为 u32，两者类型不等
fn invalid_element(value: u32) -> Element {
    value
}
```

### 实例中的编译时条件只选择所需工作

```flurry
fn select(comptime first: bool, left: i32, right: i32) -> i32 {
    inline if first {
        left
    } else {
        right
    }
}
```

在实例化 `select(true, a(), b())` 时，`first` 决定了函数体仅接入 `left` 分支，而不会对未选中的 `right` 分支展开任何额外的编译期条件工作；与此同时，`left` 与 `right` 仍是普通 runtime 参数，调用处显式传入的实参 `a()` 与 `b()` 仍须严格按照普通函数调用的实参求值规则在进入函数前求值。选择函数体内的分支绝不能反向删掉调用点实参准备阶段本应发生的副作用。

### 控制依赖保护未选中分支的编译期诊断

```flurry
comptime fn fail_if_unsupported() {
    meta.compilation.err("unsupported width");
}

fn checked_zero(comptime allow: bool) -> u32 {
    inline if allow {
        0u32
    } else {
        comptime {
            fail_if_unsupported();
        }
        0u32
    }
}

test only_selected_branch_runs {
    let z = checked_zero(true);
    let _ = z;
}
```

冻结 `checked_zero` 时，`else` 分支中的 `comptime` 块受控制依赖 `not allow` 保护，绝不能在定义检查阶段或实例化 `checked_zero(true)` 时被提前执行；唯有真正以 `allow = false` 实例化时，才会触发 `fail_if_unsupported()` 并报告编译错误。

### 结构体泛型定义中的延迟类型与实例化独立求值

除了函数签名，带 `comptime` 参数的泛型结构或方法同样依赖冻结与实例化之间的严格隔离：

```flurry
use std.prelude.*;

pure comptime fn StorageKind(compact: bool) -> Type {
    if compact {
        u16
    } else {
        u64
    }
}

struct CounterBox
where compact: bool
{
    count: defer StorageKind(compact),
}

fn take_count(comptime compact: bool, box_val: CounterBox<compact>) -> defer StorageKind(compact) {
    box_val.count
}

test struct_residual_instantiation {
    let small = CounterBox<true> { count: 7u16 };
    let large = CounterBox<false> { count: 70000u64 };
    println("{} {}", take_count(true, small), take_count(false, large));
}
```

冻结 `CounterBox` 与 `take_count` 时，字段 `count` 的类型与 `take_count` 的返回类型共享基于稳定参数绑定 `compact` 的残余计算 `StorageKind(compact)`。在 `CounterBox<true>` 与 `CounterBox<false>` 两次实例化中，各自独立求值出 `u16` 与 `u64` 布局，彼此零状态交叉。

### 拒绝例：不可冻结的未决推断变量不得跨越定义边界

```flurry
-- 拒绝例：定义体内存在既无显式标注、又无合法延迟依据的完全未决推断义务
fn choose_default(x: T) -> T
where T
{
    x
}

fn unfreezable_def() {
    let _ = choose_default(|v| v);
}
```

在检查 `unfreezable_def` 的定义体并准备执行冻结时，内部的 `choose_default(|v| v)` 既没有外围期望类型，也不是由 `defer` 保护的合法参数化残余计算。它的未知推断变量 `?T` 无法改写为稳定的显式定义参数绑定，因此必须在冻结门禁处被直接拒绝，绝不允许把未解决的临时推断槽位偷偷打包进冻结产物。

### 跨阶段 Splice 运行时工作与残余 Comptime 的边界示例

```flurry
use std.prelude.*;

pure comptime fn ScaleFactor(double_it: bool) -> i32 {
    if double_it {
        2i32
    } else {
        1i32
    }
}

fn apply_scale(comptime double_it: bool, runtime_value: i32) -> i32 {
    let factor: i32 = defer ScaleFactor(double_it);
    runtime_value * factor
}

test scale_instantiation {
    let a = apply_scale(false, 9i32);
    let b = apply_scale(true, 9i32);
    println("{} {}", a, b);
}
```

在 `apply_scale` 的冻结产物中，`ScaleFactor(double_it)` 属于依赖编译期参数 `double_it` 的合法残余计算，在两次实例化时分别求值为 `1i32` 与 `2i32`；而乘法 `runtime_value * factor` 则是真正的 runtime 计算，实例化后保留为各自独立的高级具体实例 IIR，最终输出 `9 18`。同理，在宏或跨阶段代码生成的 Splice 方法中，目标代码携带的运行时逻辑在完成类型检查和实例选择后全部保留并按目标语义执行，绝不会被当作残余 comptime 误删。

---

## 两种执行载体的典型触发与等价契约

下表对照 `comptime interpretation` 与 `comptime invocation` 在编译流水线中的典型触发边界，强调两者在可观察语义上的完全一致性：

| 对比维度 | `comptime interpretation` | `comptime invocation` |
|---|---|---|
| **输入形态** | 嵌在 elaboration 上下文中的残余表达式、带部分符号绑定的类型子项或 `inline if` 守卫 | 独立闭合的 `comptime fn` 或已编译完毕的宏/派生函数 |
| **执行方式** | 在当前受控上下文中直接解释中间 IR | 将函数编译为 engine 字节码后在 Comptime VM 上执行 |
| **阶段与类型规则** | 完整遵守 Flurry 阶段、值引用 `self` 与纯度规则 | 完全一致，绝不因走字节码而放宽或改写语言规则 |
| **纯函数记忆化** | 仅在所有显式绑定与依赖稳定后参与结果复用 | 对 `pure comptime fn` 按 `(BodyHash, NormArgsHash)` 跨会话记忆化 |
| **非纯副作用边界** | 严禁在未提交候选试探中触发；恢复检查不重复执行 | 同左；显式记录进度与结果，不以返回值相等跳过必发副作用 |
| **资源预算控制** | 可按局部解释深度配置独立步数上限 | 可按 VM 指令周期与堆配额配置独立上限；超限均独立报错 |

---

## 与 Rust / Zig / C / C++ 的关键差异

- **Zig**：Zig 广泛采用 `comptime` 参数把具体编译期输入直接带入实例化过程（参见 [Zig comptime 参数](https://ziglang.org/documentation/master/#Compile-Time-Parameters)）。Flurry 同样支持编译期参数驱动的实例化，但额外建立了两道明确边界：其一是 `ordinary` 定义必须先在定义端依据契约完成规范化检查并冻结合法残余；其二是范式头应用在实参全部具体化后依然不展开函数体——这些契约不能简单归纳为“凡是编译时能算的就全部展开求值”。
- **Rust / C++ / C**：Rust 借助 trait bound 与 `const` 求值将泛型定义检查与编译期常量分开处理；C++ 通过模板推导、约束与 `static_assert` 在实例化期组织检查；C 则主要依赖预处理器宏与 `_Static_assert`。

两阶段用户级语义与各语言的完整对照参见[comptime 章节对照](../comptime/normalization-and-instantiation.md#与-rust--zig--c--c-的关键差异)。

---

## 运行时实现设计引导

1. **零运行期解释器残留**：交付给运行时的具体实例绝不携带“等待某个 comptime 类型求值结果”的解释器回调或动态类型槽位。所有 `comptime` 形参在实例化完成后即从普通运行时调用约定的参数列表中彻底移除；而源程序真正需要的 runtime 对象、依赖操作环境与运行期条件检查则原样保留。
2. **准确区分残余 comptime 与 Splice 运行时工作**：跨阶段代码中，普通 Splice 方法内部携带的 runtime 逻辑属于目标程序真正的运行期工作，而非等待消除的残余 comptime 计算。在编译器完成其类型推导与实例选择之后，这部分逻辑必须保留并按目标转换规则照常执行，绝不能因为其参与了跨阶段构造而被整段误删。

---

## 编译器实现引导

### 冻结算法

定义检查收敛后，编译器在移交产物前执行严格的冻结过程：

```text
freeze_definition(region):
    settle all required definition-time obligations (ordinary contracts & rigid bounds)
    classify every remaining unexecuted computation against language delay rules
    reject any non-exportable unresolved metavariable or failed prerequisite
    rewrite all local references into explicit stable binders (no raw solver IDs)
    serialize contracts with their premises and residual control/data dependencies
    assert zero live solver cells, waiters, or continuations escape into the frozen graph
    finish or cancel all local tasks and release region scratch memory
    return immutable_checked_definition
```

其中，每一个被冻结的**残余计算节点（residual node）**都必须完整记录六项元数据：

| 残余节点字段 | 冻结时保存的内容 | 实例化时的消费方式 |
|---|---|---|
| **原始计算 IR** | 归约后的结构化 IR 子图（无活动 solver ID） | 作为本次求值的执行主体 |
| **显式输入绑定映射** | 引用的稳定形参、常量及外层 runtime binder 清单 | 按本次调用实参构造局部替换表 |
| **检查强度与类型要求** | 所属 `ordinary` / `loose` 上下文与期望输出类型 | 核验求值结果的阶段与类型合法性 |
| **合法延迟依据** | 标明来源是 `defer`、编译期条件还是开放参数依赖 | 防止非法未决推断借道残余节点逃逸 |
| **控制依赖条件** | 守护该残余节点执行前提的编译期布尔守卫（如 `inline if` 条件） | 仅在前提确立为真时激活，杜绝投机副作用 |
| **精确诊断来源** | 定义端源码相对偏移与宏展开 provenance 链 | 实例化报错时同步呈现定义端与调用端双重视角 |

仅仅把函数名和参数源码文本存下来远远不够——若残余计算捕获了定义体内的局部绑定或外围契约前提，丢失这些绑定关系将无法在实例化端忠实重建语义。

### 冻结与实例化的数据流视图

```mermaid
flowchart LR
    N["Normalization 局部区域（含活动推断变量与 Waiter）"] --> F["冻结门禁：重写为稳定 Binder 并清除活动状态"]
    F --> P["不可变冻结定义（稳定契约 + 残余节点 + 依赖指纹）"]
    P --> I1["实例区域 1（wide = false）→ i32 → IIR 实例 1"]
    P --> I2["实例区域 2（wide = true）→ i64 → IIR 实例 2"]
```

### 实例化算法

当具体调用点或类型应用需要实例化一份冻结定义时，按以下六步在全新的局部区域中推进：

1. **建立独立区域与初始替换**：在新的局部求解区域内导入冻结定义，将具体实参填入对应稳定绑定，并建立本次调用的 runtime 依赖替换表。
2. **按需求反向激活残余**：从调用点所需的最终产物（返回类型、方法体或验证义务）反向追踪依赖，仅激活**输入已齐备且控制依赖已确立**的残余计算。
3. **选择载体求值并发布结果**：依据目标计算形态选择 `comptime interpretation` 或 `comptime invocation` 求值，并把求得的结果及有效证据原子发布到当前区域。
4. **恢复受阻 elaboration**：唤醒依赖上述求值结果的局部类型检查、trait 候选求解与阶段检查任务，直至当前实例化区域收敛。
5. **核验实例化端义务**：逐项验证冻结产物中记录的实例化端契约（包括 PTC `assumes` 等前置断言）；任一必检义务失败时，立即阻断依赖该实例的所有下游交付。
6. **IIR 入口终检**：断言所有类型位置上的 comptime 计算均已完成（合法范式头保留身份），产出可供下游验证与降码的具体实例 IIR。

如果在第 3 步求值某个编译期函数时，该函数自身的定义也尚未完成 elaboration，编译器必须在查询图中建立真实的依赖边，绝不能在递归重入时直接把尚未检查完毕的目标标记为成功。普通的互递归签名引用与“必须先取得自身尚未产出的具体求值结果”的真实求值环必须分别处理。

### 缓存区分与多实例验收

必须明确区分**缓存冻结计算描述**与**缓存不纯执行结果**：

| 缓存对象 | 可否跨实例化/跨会话复用 | 必要前提与禁止行为 |
|---|---|---|
| **冻结定义产物（Normalization 结果）** | **可以** | 需核验上游签名、契约与依赖指纹；实例化时必须新建独立局部区域，绝不共享可变临时槽位 |
| **`pure comptime fn` 求值结果** | **可以** | 按 `(BodyHash, NormArgsHash)` 与相关环境指纹记忆化；严格遵守纯度边界 |
| **非纯 `comptime` 块或带诊断调用** | **不可凭返回值跳过** | 源程序明确要求的副作用与诊断必须按精确次数发生；恢复挂起任务时续接进度而不重放 |
| **失败的实例化义务（如 PTC `assumes` 失败）** | 仅可复用诊断 | 严禁作为成功实例交付给 IIR 或后端代码生成 |

定义产物按实际访问的绑定和依赖共享；实例状态彼此彻底独立。验收测试应系统性对比四类压力场景，确保冻结边界零状态泄漏：

1. **同定义多实例并发实例化**：对同一份冻结定义以互异的 `comptime` 实参并发构造多个实例，核验各实例的类型、布局与输出彼此独立，零共享可变临时槽位；
2. **乱序调用与乱序实参检查**：打乱多个调用点与兄弟实参的检查顺序，核验最终类型结果与生成程序语义 100% 汇合；
3. **失败后修正重试**：先触发一次非法实例化（如 PTC `assumes` 失败或未选中分支错误），随后修正输入再次实例化，确认旧失败状态不污染共享冻结定义；
4. **中途取消后重新请求**：在实例化求解中途取消任务并清理局部区域，随后重新发起相同实例化请求，确认不丢失必需诊断、不产生残留脏状态且不重复执行非纯副作用。
