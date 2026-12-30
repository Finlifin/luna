# 候选求解与提交

**语言：** [English](../../../../docs/compilation/candidate-solving.md) · 简体中文

## Intro

在支持特化与结构精度优先的 trait 系统中，找到一个能够满足当前查询的实现，并不意味着可以立刻结束选择。当查询主体中仍包含尚未完全确定的推断变量时，另一个结构上更精确的实现可能依然与当前主体兼容，只是正在等待后续实参或外围上下文提供更多类型信息。如果编译器抢先提交了较宽泛的候选，随后出现更精确的实现就会导致结果依赖于检查次序，甚至破坏语言全局一致性（Coherence）。

因此，编译器必须为每一个兼容候选建立彼此隔离的试探上下文，分别记录其适用状态、替换结果与证明依据，直到语言规则明确允许作出唯一提交。试探过程中产生的任何临时类型赋值、局部分支假设或检查失败诊断，在提交之前都不能提前改变外围程序状态。

---

## 语法

```text
impl_trait_def -> comptime? unsafe? final? impl (':' id)? not? expr for expr clauses? { (assoc_decl | definition | statement)* }
requires_clause -> requires expr
trait_bound_decl_clause -> id :- expr
```

上述三种语法形式共同构造参与候选检索与求解的输入空间：

- **`impl_trait_def`**：声明 runtime 或 `comptime` 阶段的 trait 实现；其目标类型结构决定结构索引键，实现头与子句构成候选适用性核验条件。
- **`requires_clause`**：为实现、函数或关联声明附加额外的命题前提或复杂 trait 约束，在候选试探期间须逐项求证。
- **`trait_bound_decl_clause`**：为泛型参数声明直接接口约束（`T :- Trait`），作为局部环境中的可用证据参与求解。

关于适用性判定、结构精度偏序、重叠冲突与 `final` 可覆盖性的完整用户级规范，见[实现选择](../traits/implementation-resolution.md)。本章聚焦编译器如何在 elaboration 与 comptime 交织环境下安全完成候选检索、隔离试探与原子提交。

---

## 正式定义

### 候选状态与唯一提交条件

在求解一个 trait 或方法目标时，每一个兼容候选都独立维护其三值状态与对应依据：

| 候选状态 | 精确语义含义 | 对最终提交的影响 |
|---|---|---|
| **已适用（Applicable）** | 实现头匹配、阶段相容且所有必检 `requires` 均已获证 | 进入结构精度比较集合 |
| **已排除（Eliminated）** | 实现头不可合一、阶段冲突或某项前提被明确证伪 | 退出竞争，不阻挡更宽泛候选提交 |
| **仍未决（Undecided）** | 存在尚未确定但仍具潜在生产者的输入或未决命题 | 若其结构精度高于或等于当前已适用候选，**禁止提前提交** |

上述状态机遵循四项不可动摇的规范边界：

1. **禁止“未能证明即证伪”**：未能证明某条 `requires` 子句成立，不等于证明该 `requires` 为假；同样，求解器搜索深度或计算预算耗尽，也不能作为“某类型没有实现某 trait”的负面证据。
2. **结构精度优先与高精未决阻断**：在所有已适用候选中，必须选择结构精度严格最高者。只要存在一个结构更精确的候选仍处于“仍未决”状态，编译器就必须保留选择义务，不能抢先提交较宽泛的已适用候选；同结构精度的多个竞争候选也必须全部完成排除或明确报告冲突。
3. **名称来源先于结构精度**：方法或关联成员的名称来源首先按照词法导入、显式 trait 激活和接收者规则确定，不让来自不同 trait 的同名成员仅凭结构精度高低互相覆盖或竞争。
4. **候选独立持有替换**：当接口实参或关联类型尚未确定时，每个候选在试探期内只修改自己局部上下文中的替换表，不能让第一个接受试探的候选永久赋值外围公共推断变量，再用这份被污染的赋值反向排除其他原本合法的候选解。

### 可见事实与诊断隔离

- **分支与候选前提保真**：候选试探中推得的中间事实严格归属于该候选自身的事务上下文；条件或模式分支中引入的局部事实还必须继续附带其适用前提。唯有当某个唯一候选通过全部提交校验时，其选定的替换结果、证明证据与最终项才会作为整体向外围发布。
- **失败诊断的延迟归属**：某个候选在试探期间产生的类型不匹配或 `requires` 失败，最初仅作为**该候选自身的失败理由**暂存，而不立刻作为整个源程序的编译错误发出。如果另一候选最终成功提交，已被放弃的试探诊断随失败事务一并丢弃；只有当所有兼容候选最终都无法提交时，编译器才汇总并筛选出最具解释力的候选失败原因，向用户说明为何本次调用不成立。

### 编译时执行的边界

候选试探天然带有“可能回退”的特性，因此必须与 comptime 执行的副作用模型划清刚性界限：

1. **试探内仅限可隔离、可安全重放的计算**：在尚未确定唯一胜出候选之前，试探过程只能执行可完全隔离在局部事务中、且能够安全回退或重放的纯检查与纯类型计算。
2. **不可重放执行延迟至提交之后**：任何不可安全重放的 comptime 执行（例如发出受管外部副作用、触发编译期诊断输出或读取不可撤销状态的操作）必须严格留到候选选择已经唯一确定并提交之后再执行。
3. **未提交候选需要不可重放操作时的拒绝原则**：如果必须先运行某个尚未提交候选内部的不可重放 comptime 操作才能判定该候选是否适用，编译器禁止擅自猜测并触发外部副作用，也不得陷入无限等待一个不会出现的提交结果；此时调用方必须提供显式消歧或可供静态判定的显式契约依据。
4. **不要求所有 comptime 函数都为 `pure`**：这一限制并不剥夺非纯 comptime 函数的表达能力。由源程序明确要求的一次普通 comptime 执行可以按正常控制流运行，并将其结果提供给后续检查；同时，该执行的控制依赖与精确执行次数必须被严格保留。当包含此类执行的局部任务因等待其他信息而挂起并稍后恢复时，必须从已记录的执行进度续接，不能把“恢复检查”变成“重放已经执行过的操作”。

### 与 PTC 的交界

候选求解经常借助 PTC（Propositional Type Constraints，命题类型约束求解器）核验实现上的类型等式与类型命题，但两者之间存在清晰职责边界：

- **PTC 仅处理类型命题**：内存视图、运行时可达性关系、别名独占与程序状态不变量统一归属程序验证层负责。即便这些规格伴随某项类型声明或 trait 接口一并交付，也不得由此绕道塞入 PTC 求解器。
- **PTC `Unknown` 必须保留真实原因**：当 PTC 返回 `Unknown` 时，必须附带可区分的根因分类。仅当确实存在尚待产生的输入信息时，候选求解才允许向局部调度器登记等待；若根因是求解预算耗尽、命题落入未支持逻辑片段、或无法构造合法见证，则必须按对应失败或未决原因处理，**禁止伪装成“等待待产生输入”，更禁止将其取反转换为负命题**。

---

## 常见示例

### 更精确实现决定实际调用

```flurry
use std.prelude.*;

trait Describe {
    fn describe(*self) -> str;
}

struct Sample
where T
{
    value: T,
}

impl Describe for Sample<T>
where T
{
    fn describe(*self) -> str {
        "sample"
    }
}

impl Describe for Sample<i32> {
    fn describe(*self) -> str {
        "signed sample"
    }
}

test precision_selection {
    let signed = Sample<i32> { value: 7i32 };
    let flag = Sample<bool> { value: true };
    println("{}", signed.describe());
    println("{}", flag.describe());
}
```

运行输出 `signed sample` 与 `sample`。现在设想调用点处于推断中途，查询主体暂时为 `Sample<?M>`（其中 `?M` 代表本次推断尚未确立的未知类型变量）。结构索引在检索 `Describe` 对 `Sample<?M>` 的兼容候选时，必须同时保留宽泛实现 `Sample<T>` 与更精确的兼容实现 `Sample<i32>`，不能因为 `Sample<T>` 已经能直接匹配就立刻提交。随着 `?M` 的后续信息到来，求解状态按如下规则演进：

| `?M` 取得的后续信息 | 各候选状态 | 最终选择依据 |
|---|---|---|
| `?M` 确定为 `i32` | `Sample<T>` 已适用，`Sample<i32>` 已适用 | 按结构精度选择严格更精确的 `Sample<i32>` |
| `?M` 确定为 `bool` | `Sample<T>` 已适用，`Sample<i32>` 已排除 | 更高精度候选被排除，安全提交宽泛实现 `Sample<T>` |
| `?M` 仍未决且无冲突信息 | `Sample<T>` 已适用，`Sample<i32>` 仍未决 | 存在未决高精候选，保留选择义务并挂起等待 `?M` |

### 一次明确要求的 comptime 执行

以下为有意触发编译期诊断的独立示例：

```flurry
comptime fn require_enabled(enabled: bool) {
    if not enabled {
        meta.compilation.err("feature is required");
    }
}

comptime {
    require_enabled(false);
}
```

这里的 `comptime { require_enabled(false); }` 是源程序明确要求执行的一次非试探性编译期语句，它产生的编译期错误诊断必须如实呈现，不能因为编译器在别处回退试探或重试局部任务而被静默丢弃。这与“在候选试探中检查一个后来被放弃的 `impl` 候选、并将其失败原因随试探事务回收”存在本质区别。

### 拒绝例：不同 trait 的同名成员不按结构精度竞争

```flurry
-- 拒绝例：两个 trait 都提供同名方法 tag(*self)，不按结构精度跨 trait 竞争
trait LeftTag {
    fn tag(*self) -> str;
}

trait RightTag {
    fn tag(*self) -> str;
}

struct Item {
    id: u32,
}

impl LeftTag for Item {
    fn tag(*self) -> str {
        "left"
    }
}

impl RightTag for Item {
    fn tag(*self) -> str {
        "right"
    }
}

fn ambiguous_tag(item: *Item) -> str {
    item.tag()
}
```

当 `LeftTag` 与 `RightTag` 同时在当前作用域激活时，`item.tag()` 的名称来源即已产生歧义。编译器必须直接报告名称/方法歧义错误，要求通过显式 trait 路径消歧，不能按声明先后或任意结构特征擅自选中其一。

### 拒绝例：同结构精度的未排除竞争不能任意择一

```flurry
-- 拒绝例：同一 trait 下 Pair<i32, B> 与 Pair<A, i32> 结构精度不可比较，在 Pair<i32, i32> 上冲突
trait Tag {
    fn label(*self) -> str;
}

struct Pair
where A, B
{
    left: A,
    right: B,
}

impl Tag for Pair<i32, B>
where B
{
    fn label(*self) -> str {
        "left-i32"
    }
}

impl Tag for Pair<A, i32>
where A
{
    fn label(*self) -> str {
        "right-i32"
    }
}

fn ambiguous_pair(pair: *Pair<i32, i32>) -> str {
    pair.label()
}
```

在 `Pair<i32, i32>` 上，`Pair<i32, B>` 与 `Pair<A, i32>` 各自在互异的参数位置上固定了具体类型 `i32`，两者同时适用且结构精度互不高于对方。编译器必须报告同精度实现冲突，要求提供更精确的共同特化实现（如 `impl Tag for Pair<i32, i32>`）或显式消歧，不能按源码声明先后随意择一提交。

### 候选独立替换防止先试探污染后候选

设想某 trait 拥有类型参数，并在不同实现中对该接口参数施加不同约束：

```flurry
use std.prelude.*;

trait Convert
where Target
{
    fn convert(*self) -> Target;
}

struct Metric {
    raw: i32,
}

impl Convert<i32> for Metric {
    fn convert(*self) -> i32 {
        self.raw.*
    }
}

impl Convert<bool> for Metric {
    fn convert(*self) -> bool {
        self.raw.* != 0i32
    }
}

fn read_flag(m: *Metric) -> bool {
    m.convert()
}
```

在检查 `m.convert()` 时，接口实参 `?Target` 在读取外围返回类型之前可能暂时未知。求解器对 `Convert<i32>` 与 `Convert<bool>` 分别启动隔离试探：

1. 试探 `Convert<i32>` 在其局部替换表中记录 `?Target = i32`，随后与外围期望返回类型 `bool` 发生冲突，该候选被标记为“已排除”，其局部赋值随事务丢弃；
2. 试探 `Convert<bool>` 在干净的外围上下文中记录 `?Target = bool`，与期望返回类型 `bool` 相容，标记为“已适用”；
3. 唯一适用候选 `Convert<bool>` 提交，将 `?Target = bool` 与对应方法见证一同发布到外围。

如果试探第 1 个候选时直接把 `?Target = i32` 写入了公共推断表，就会在回退缺失时错误地把本来唯一合法的第 2 个候选也一并排斥掉。

### 失败试探诊断暂存与最终解释选择

当目标类型完全没有匹配实现，或所有兼容候选各自因为不同的 `requires` 约束而失败时，试探诊断的处理遵循“成则静默回收、败则择优解释”的原则：

```flurry
trait Encode {
    fn encode(*self) -> u32;
}

struct Wrapper
where T
{
    inner: T,
}

impl Encode for Wrapper<T>
where T :- Encode
{
    fn encode(*self) -> u32 {
        self.inner.encode()
    }
}

struct RawPayload {
    code: u8,
}

-- 拒绝例：RawPayload 未实现 Encode，导致 Wrapper<RawPayload> 的唯一兼容候选在 requires 处失败
fn fail_encode(w: *Wrapper<RawPayload>) -> u32 {
    w.encode()
}
```

若另一个更精确的 `impl Encode for Wrapper<RawPayload>` 存在并成功提交，那么通配实现 `Wrapper<T>` 检查 `RawPayload :- Encode` 时产生的暂存失败理由必须彻底回收，不能作为告警或错误泄露给用户；而在上例中没有任何候选提交，编译器则从暂存的失败理由中选取直接指向 `Wrapper<T>` 缺少 `RawPayload :- Encode` 证据的原因，帮助用户精准定位缺失的实现。

---

## PTC `Unknown` 分类与候选响应矩阵

候选求解调用 PTC 验证 `requires` 中的类型命题时，必须依据 PTC 返回的具体原因采取不同动作，禁止把所有 `Unknown` 一概当作“等待输入”或“逻辑为假”：

| PTC 返回原因 | 候选状态映射 | 局部调度动作 | 是否允许永久负缓存 |
|---|---|---|---|
| **Proved（已证明）** | 该条前提通过 | 继续检查下一条 `requires` | 不适用 |
| **Refuted（已证伪）** | 候选转为 `已排除` | 释放对更宽泛候选的阻断 | 按依赖版本缓存 |
| **Unknown：待产生输入** | 候选保持 `仍未决` | 向局部调度器登记对应输入 watcher | **禁止** |
| **Unknown：求解预算耗尽** | 终止正常提交 | 立即按资源预算耗尽报告 | **禁止** |
| **Unknown：未支持片段 / 无见证** | 候选无法自动获证 | 报告无法证明前提，提示显式契约或消歧 | **禁止** |

---

## 与 Rust / Zig / C / C++ 的关键差异

- **Rust**：`rustc` 的推断上下文支持 `snapshot` 与 `rollback` 事务机制（参见 [Rust 推断快照](https://rustc-dev-guide.rust-lang.org/type-inference.html#snapshots)），用于在试探 trait 候选和类型关系时安全回滚推断变量赋值。这类内存级回退负责管理类型推断状态，但不等同于对任意外部副作用执行提供通用数据库式事务。Flurry 因而额外明确了候选试探中禁止触发不可安全重放的 comptime 副作用的语言边界。
- **C++**：C++ 模板实参推导、偏特化排序与 Concepts 约束（subsumption）也参与候选适用性与优先级判定；
- **Zig / C**：Zig 常通过 `comptime` 分支显式选择代码路径，C 则通过显式函数指针或泛型宏（`_Generic`）静态选择目标函数。

Flurry 的结构精度选择规则、特化边界与上述语言的详细对照，参见[实现选择的对照](../traits/implementation-resolution.md#与-rust--zig--c--c-的关键差异)。

---

## 运行时实现设计引导

候选求解是纯粹的编译期工作，其结论在静态分发路径上彻底物化：

1. **静态调用零候选搜索**：普通静态方法或 trait 调用在进入运行时之前，已经唯一确立了最终的 implementation 身份、完整类型替换以及所需的运行期操作环境。Runtime 不会在调用现场枚举多个 `impl` 候选再去逐个尝试哪一条 `requires` 能够成立。
2. **环境存在不改变静态分派身份**：当某次静态调用需要通过环境携带运行时对象（例如运行时依赖分配器或闭包上下文）时，运行时仅按既定操作契约读取该环境；操作环境的存在并不意味着允许在运行时动态切换已经固定的 implementation 身份。需要运行时多态分派的场景，则完全遵循[动态接口](../traits/dynamic-interfaces.md)的独立协议执行。

---

## 编译器实现引导

### 检索完整性与结构索引

候选索引的核心职责是在保证**零漏检（completeness）**的前提下尽量缩小试探集合，不能因为索引剪枝而遗漏在某个合法类型替换下本可适用的实现。尤其是当查询主体中包含未知推断变量（如 `Sample<?M>`）时，索引查询必须同时访问所有与未知位置兼容的更精细结构键（如 `Sample<i32>`、`Sample<bool>` 等），以便准确识别未决的高精度竞争者。具体结构键的构造规则与深度限制见[结构索引](../traits/implementation-resolution.md#编译器实现引导)。

候选求解与提交的标准骨架如下：

```text
resolve(goal):
    candidates = retrieve_all_compatible_heads(goal)
    results = []
    for candidate in candidates:
        state = isolated_trial(parent_context)
        check head unification, phase compatibility, impl eligibility, and requires clauses
        record applicability, local_substitution, evidence, blockers, and staged_diagnostics
        retain stable trial summary; discard all uncommitted mutations in state
        results.push(summary)
    winner = select_by_confirmed_precision_rules(results)
    if winner exists:
        revalidate impl world, interface args, phase, and trial dependencies
        if still valid:
            commit winner.substitution, winner.evidence, and term result atomically
            enqueue affected local work
            return Committed(winner)
    return classify_non_commit(results) -- ambiguity, genuine wait, legal residual, or failure
```

### 事务回退范围与进度续接

为了确保失败试探不留下任何蛛丝马迹，候选事务的回退范围必须同时覆盖以下七项状态：

| 事务状态项 | 回退策略与边界约束 |
|---|---|
| **推断变量赋值** | 完全还原至试探快照前，不污染外围公共推断变量 |
| **候选集合与局部替换** | 随试探上下文直接丢弃 |
| **Term hole 与待填槽位** | 撤销试探期间新建立的绑定 |
| **分支事实与前提记录** | 撤销试探期内推导的所有局部事实 |
| **PTC 证明状态** | 回退局部假设；PTC 内部学到的有效冲突子句可选择性保留，但其 activation guard 必须继续严格限制适用前提 |
| **暂存诊断（Staged Diagnostics）** | 提取为该候选的失败摘要，不泄漏至全局诊断列表 |
| **局部等待登记（Watchers）** | 立即注销试探期间注册的全部等待票据 |

此外，共享的不可变类型模板（`TypeCore`）在试探期间可直接只读复用，不可原地修改；试探产生的替换始终是局部对象，唯有随胜出候选原子提交后，才可成为外围类型引用的一部分。

对于不可安全重放的 comptime 调用，不能指望靠一层简单的内存 `snapshot` 就能撤销其外部效果（外部诊断或 I/O 不会因为回滚一张替换表而凭空消失）。因此一方面在试探内直接禁止触发不可重放执行，另一方面对已提交作用域内的可重试任务记录已完成的调用结果与执行进度指针，确保后续恢复检查时从合法续接点推进。

### 最终化核验、诊断分类与验收

在提交胜出候选之前，必须执行一次**最终有效性核验**，逐项确认以下四项前提在试探完成后均未漂移：

1. **候选世界版本一致**：当前模块的 `ImplSlot` 与 `BlanketList` 版本未因并发更新或外围扩展而变更；
2. **接口实参相容**：外围推断变量在试探之后新增的约束仍与胜出候选的局部替换完全相容；
3. **执行阶段一致**：目标调用所处阶段（`runtime` / `comptime`）仍与胜出实现的阶段声明匹配；
4. **所有分支与 PTC 前提有效**：试探所依赖的 occurrence typing 前提与 PTC 假设仍处于有效作用域内。

若任一依赖在试探之后发生变化，旧试探的成功结论不得自动沿用，而须重新核验。

当求解无法提交唯一胜出者时，诊断与缓存必须精确区分五种结论：

- **名称来源歧义**：多个独立 trait 或作用域绑定提供同名成员；
- **同精度实现冲突**：多个结构精度不可比较或相等的候选同时适用；
- **存在未决高精度候选**：存在兼容但尚未确定适用性的更高精度实现，阻止宽泛候选提前提交；
- **缺少必需操作环境**：实现本身匹配，但调用点无法交付其所需的运行期环境或隐式前提；
- **求解器资源预算耗尽**：搜索步数、递归深度或 PTC 预算耗尽，独立报错且不记为“不实现”。

若需要缓存未决结论，必须同步保存其根因与依赖版本；禁止将 `Unknown` 或预算耗尽永久缓存为“该类型不实现此 trait”。

验收测试至少须完整覆盖五类核心场景：**宽泛候选先就绪而精确候选后适用、失败试探不残留外围赋值、候选内局部分支事实不向外泄漏、任务重复唤醒不重放已发生的 comptime 操作，以及最终无解时诊断准确包含相关候选来源**。在性能剖析中，应将索引访问次数、兼容候选数、PTC 求解耗时与 comptime 执行耗时分别统计，避免掩盖真实的求解热点。
