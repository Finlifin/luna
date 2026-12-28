# 局部依赖与暂停

**语言：** [English](../../../../docs/compilation/local-dependencies.md) · 简体中文

## Intro

在双向类型检查过程中，编译器经常遇到“当前子表达式暂时缺少必要信息，但同一调用或同一作用域里的其他部分很快就能提供这些信息”的情形。最典型的例子是在检查未标注类型的 lambda 时，编译器尚未获知它的参数类型；此时正确的做法是把该 lambda 的主体检查暂时挂起，让能够提供类型依据的兄弟实参或其他工作继续向前推进，而不是把整个父调用连同剩余实参一起卡死。

**局部依赖与暂停（Local Dependencies and Suspension）** 负责在单次局部检查区域内保存这类未完成的工作进度，并在所依赖的信息发生变化后准确唤醒重试。它是一项纯粹的编译器内部调度机制，只服务于求解信息流，**绝不能反过来替代类型系统规则去决定一段源程序是否合法**。

---

## 语法

```text
application -> expr(argument*)
lambda -> |anchored_parameter*| (-> expr)? expr
```

本专题讨论的 **goal（局部工作目标）、wait ticket（等待票据）、region（局部检查区域）与 ready queue（就绪队列）** 全部属于编译器内部实现概念。Flurry 源语言不会因此新增任何“等待表达式”、显式调度关键字或隐式异步调用语法。

---

## 正式定义

### 调度次序无关性与信息语义

1. **汇合性（Confluence）**：只要源程序在检查过程中取得了相同的合法推断信息，改变局部调度器执行就绪工作的次序，**绝不能改变最终推导出的类型、选中的 trait 实现、产出的残余契约或生成程序的运行时行为**。
2. **区分“暂缺信息”与“既定结论”**：
   - 某个输入暂时尚未求得，既不等于“该输入不存在”，也不等于“相关类型约束已经自动成立”。
   - 局部调度器只能延迟判定，不能通过把缺失信息当作默认真或默认假来提前结案。

### 求值与副作用隔离

1. **绝不因暂停而触发 runtime 求值**：普通运行时表达式的执行完全属于目标程序运行时的职责，类型检查的挂起或重试不会触发任何 runtime 表达式求值。
2. **绝不因唤醒重试而重复 comptime 副作用**：当源程序明确要求执行一次（可能带有诊断、构建读取或其他受管副作用的）comptime 操作时，局部任务的暂停与多次唤醒恢复必须从已记录的执行进度续接，严禁把“重新检查挂起的任务”变成“重复执行一次已经发生过的 comptime 操作”。

### 合法等待与非等待失败的边界

每一次暂停都必须绑定到一个**真实、可解释且存在潜在生产者的依赖对象**。以下三类情形不属于合法等待，严禁以挂起掩盖，必须按其真实原因立即分类处理：

| 情形 | 正确处理方式 | 禁止行为 |
|---|---|---|
| 所请求的操作在当前类型或语言子集中根本不受支持 | 立即报告具体不支持错误 | 挂起等待永远不会出现的实现 |
| 求解器深度、步数或 comptime 计算预算已耗尽 | 立即按资源预算耗尽报告 | 伪装为“等待更多输入”或推导为“类型不实现某 trait” |
| 必需的逻辑前提已确定无法证明或上游生产者已失败 | 传播失败原因并终止相关下游等待 | 将任务留在队列里制造假死锁或次生噪音诊断 |

### 局部等待队列与冻结残余的严格区分

在开放定义端，语言规则允许保留尚待实例化输入的合法残余计算（例如 `defer SelectType(wide)`），这些残余通过[两阶段计算与冻结](staging-and-freezing.md)交付给未来的实例化阶段。相比之下，局部等待队列中存活的是**当前检查会话内部未决的临时推断义务**：当就绪队列排空后，任何仍未解决且不属于合法残余的必需推断义务都必须被明确拒绝，绝不能仅仅因为“没有更多可运行任务了”就被误判为检查成功。

---

## 常见示例

### 挂起子工作，让信息生产者继续

```flurry
use std.prelude.*;

fn apply_first(function: fn(T) -> U, value: T) -> U
where T, U
{
    function(value)
}

test suspend_and_resume {
    println("{}", apply_first(|item| item + 1i32, 41i32));
}
```

下表展示了一条合法的局部调度路径（请注意：表中的先后次序仅说明一种可行调度，并非语言规定的唯一检查顺序）：

| 步骤 | 调度器动作 | 局部状态变化与结果 |
|---|---|---|
| 1 | 为本次 `apply_first` 调用在局部区域内建立新鲜推断变量 `?T`、`?U` | 调用签名关系 `function: fn(?T) -> ?U`、`value: ?T` 确立 |
| 2 | 尝试检查第 1 个实参 `\|item\| item + 1i32`，观察 `?T` 尚未确定 | 仅挂起该 lambda 主体的检查进度，登记对 `?T` 的等待票据 |
| 3 | 父调用继续推进，检查第 2 个实参 `41i32` | 综合得 `i32`，发布约束 `?T = i32` 并触发等待 `?T` 的任务入队 |
| 4 | 从就绪队列唤醒 lambda 主体检查，重新观察 `?T` 得到 `i32` | 在 `item: i32` 下检查 `item + 1i32`，确立 `?U = i32` |
| 5 | 所有必需义务闭合，完成调用并构建源码顺序求值计划 | 产出输出 `42` 的 runtime 程序 |

该例清晰揭示了“任务粒度边界”的重要性：如果第 2 步在 lambda 受阻时粗暴地把整个父调用 `apply_first(...)` 挂起且不再调度第 3 步，调度器就会自己制造死锁。正确的设计是**只暂停需要等待的局部子工作，同时保持父调用继续推进其他兄弟实参的能力**。

### 拒绝例：生产者失败不能留下永久等待

接续上面的 `apply_first` 声明：

```flurry
-- 拒绝例：第 2 个实参未绑定，生产者失败必须终止 lambda 的等待
fn missing_input() -> i32 {
    apply_first(|item| item + 1i32, unknown_value)
}
```

标识符 `unknown_value` 在当前作用域中并未声明。当第 2 个实参检查失败并标记 `?T` 的信息生产者已失败后，等待 `?T` 的 lambda 任务必须立即结束等待或关联到该根本错误。最终诊断必须直指 `unknown_value` 未定义，而不能只输出一句令人困惑的“lambda 参数类型未知”，更不能在内部陷入无限等待一个永远不会产出值的生产者。

### 避免多余依赖：不必等待无关的完整结果

```flurry
struct Link {
    value: u32,
    next: ?*Link,
}

const POINTER_BYTES: usize = Type.size_of(*Link);
```

在求值 `Type.size_of(*Link)` 时，指针类型 `*Link` 的尺寸仅由目标平台的指针宽度决定，完全不需要等待 `Link` 结构体自身的完整按值布局计算完毕。如果错误地把“观察某类型是指针”和“请求 pointee 的完整物理布局”耦合为同一个依赖节点，就会在自引用链表等完全合法的类型定义上人为制造循环等待。精确区分“需要什么粒度的观察”，是正确依赖建模的核心要求。

### 多步链式挂起与代表元合并

当多个未标注 lambda 在同一次调用中首尾相接时，前一个 lambda 的输出类型又成为后一个 lambda 的输入类型：

```flurry
use std.prelude.*;

fn compose_apply(
    first: fn(A) -> B,
    second: fn(B) -> C,
    seed: A,
) -> C
where A, B, C
{
    second(first(seed))
}

test chained_suspension {
    let result = compose_apply(
        |x| x + 1i32,
        |y| y == 42i32,
        41i32,
    );
    println("{}", result);
}
```

上例中，局部调度按多轮依赖逐级收敛：

1. 检查 `first` 时因 `?A` 未知而挂起；检查 `second` 时因 `?B` 未知而挂起；
2. 检查 `seed`（`41i32`）确定 `?A = i32`，唤醒 `first`；
3. `first` 在 `x: i32` 下检查 `x + 1i32` 确定 `?B = i32`，随即唤醒 `second`；
4. `second` 在 `y: i32` 下检查 `y == 42i32` 确定 `?C = bool`，整次调用完成并输出 `true`。

若另有约束把两个尚未确立具体类型的推断变量 `?X` 与 `?Y` 通过 union-find 合并为同一等价类，原本挂载在被合并槽位上的全部 watcher 都必须迁移到新代表元，这样后续无论通过 `?X` 还是 `?Y` 发布具体类型，等待者都能准确收到唤醒通知。

### 拒绝例：真正的相互推断缺失不能静默过关

```flurry
-- 拒绝例：两个参数均未提供具体类型信息，就绪队列排空后必须报错
fn identity(x: T) -> T
where T
{
    x
}

fn unresolved_call() {
    let _ = identity(|a| a);
}
```

此处外围没有期望类型，实参 `|a| a` 也未标注参数类型。当局部区域内的所有可运行任务耗尽后，`?T` 仍停留在未决状态且不属于语言允许冻结的残余工作，因此 `finish(region)` 阶段必须将其明确拒绝并提示需要补充类型标注。

### 局部暂停与重入安全的典型时序

考虑如下单线程重入或并发发布场景：

```text
时间 t0: Task A 调用 observe(?T) → 观察到 generation = 3，?T 仍未知，返回 Blocked(?T, gen=3)
时间 t1: 在 Task A 登记 watcher 之前，某条嵌套回调提交了 ?T = i32，generation 递增为 4
时间 t2: Task A 注册自己为 ?T 的 watcher，随后立刻二次核对 current_generation(?T)
时间 t3: 发现 current_generation(4) != observed_generation(3) → 立刻将 Task A 推入 ready queue
时间 t4: Task A 出队恢复，重新调用 observe(?T) → 命中 Known(i32)，完成检查
```

如果省略了时间 `t2 -> t3` 的登记后二次代次核验，Task A 就会永远错过 `t1` 发出的唤醒通知而滞留在 `Blocked` 状态。同理，当 Task A 同时依赖 `?T` 与 `?U` 且两者在同一轮发布中先后变化时，`ready queue` 按 `(goal_id, goal_generation)` 去重，保证 Task A 在本代次仅恢复一次，避免重复执行其局部逻辑或重复产生副作用。

---

## 与 Rust / Zig / C / C++ 的关键差异

- **Rust**：`rustc` 使用局部推断表（`InferCtxt`）管理函数体内的未知类型与 trait 义务队列，同时用全局 query 系统组织跨项按需计算（参见 [Rust 类型推断](https://rustc-dev-guide.rust-lang.org/type-inference.html)、[Rust queries](https://rustc-dev-guide.rust-lang.org/query.html)）。Flurry 明确规定这两层状态必须彻底隔离：局部暂停的 goal、wait ticket 与活动推断变量只存在于单次检查的局部区域中，绝不允许直接混入持久增量缓存。
- **C / C++ / Zig**：这三种语言同样不存在将编译器内部推断暂停暴露为源语言语法的机制；程序员始终通过显式类型标注、泛型实参或 `comptime` 参数向编译器提供缺失的类型信息。Flurry 同样遵循这一原则：内部如何调度受阻子任务属于编译器实现策略，不形成另一种用户可见的语言级异步等待协议。

---

## 运行时实现设计引导

编译器内部的局部暂停机制与 Flurry 源语言的代数效应（algebraic effects）及界定续体（delimited continuations）毫无运行时耦合关系：

1. **零目标代码泄漏**：编译器实现者可以选择用显式状态机、回调闭包或宿主语言的一次性 continuation 来实现局部检查挂起，但这些控制结构仅存活于编译进程内存中，绝不会因为实现方式的选择而在生成的目标程序里产生任何隐藏协程、任务队列或调度器开销。
2. **宿主并行与目标程序并行无关**：目标程序严格按照源码自身编写的调用、闭包捕获、效应处理与清理契约执行。编译器在宿主侧使用多线程池并发检查多个函数或模块，不会自动改变源程序的单线程或显式并发语义。

---

## 编译器实现引导

### 局部区域、按需建 Goal 与观察协议

一个局部检查区域（`Region`）保存本次检查专属的推断变量表、带前提的可见事实、候选事务状态及局部任务队列。设计原则是**热路径零任务分配**：已有的语法字段与显式签名直接读取，沿普通递归即可求得的结果直接返回；仅当某项检查确实因必需信息未就绪而需要保存中间进度时，才创建独立的 `Goal`。

统一观察接口的抽象协议如下：

```text
observe(request, context):
    inspect facts whose premises are valid in context
    perform locally justified progress
    if established:
        return Known(result, evidence)
    if a required input has a pending producer:
        return Blocked(input_identity, observed_generation)
    return domain_specific_unresolved_or_failure
```

协议中两个返回变体具有精确含义：

- **`Known(result, evidence)`**：仅表明本次具体请求的观察项已经具备充分依据（例如“类型外层构造是指针”或“该槽位已绑定 `i32`”），并不自动宣称整个复杂类型或整个父任务已经全部完成。
- **`Blocked(input_identity, observed_generation)`**：描述了重新尝试该观察的触发条件与观察瞬间的版本号，但不承诺“下一次被唤醒时就一定能一次性完成”（任务可能需要经历多轮渐进观察）。

### 无遗漏的等待登记六项不变量

为了彻底杜绝“丢失唤醒（lost wakeup）”与“幽灵唤醒（stale wakeup）”两类经典调度缺陷，等待登记必须同时满足六项不变量：

1. **读取版本号**：在执行观察时同步记录所依赖对象的身份与当前代次版本号（generation）。
2. **登记后二次核验**：先将当前任务注册为该依赖对象的 watcher，随后立即重新核对版本号；若在此间隙版本号已发生变化，则当场将任务推入就绪队列。
3. **同代次唤醒去重**：一个任务可能同时等待多个输入；对同一个有效任务代次的多次入队请求进行去重，避免多个依赖同时变化时把同一份 continuation 重复恢复多次。
4. **唤醒后重新观察前提**：任务恢复执行时必须基于当前上下文重新调用 `observe` 核验前提，绝不能盲目信任挂起之前缓存的旧快照。
5. **等价合并与失败传播**：当推断变量通过 union-find 合并、更换代表元，或所依赖的生产者宣告失败时，必须把所有挂载在旧节点上的 watcher 迁移或转发通知给新代表元，确保原观察者不会失联。
6. **结束/回退/取消时彻底清理**：任务正常完成、因候选试探失败而回退、或被外围取消时，必须立即撤销其等待登记并递增槽位代次，确保旧票据绝不会误唤醒复用同一槽位编号的新任务。

需要特别注意：即使在纯单线程编译器中，观察与登记之间也可能因触发重入回调而改写状态，因此绝不能以“没有多线程并发写入”为理由省略登记后的二次核验；而在多线程实现中，还必须为 watcher 登记、版本号读取与事实发布提供相应的内存可见性同步。

### 原子发布与区域收尾协议

```text
publish(update):
    validate the complete update against current premises
    commit facts, bindings, and premises atomically
    bump dependency generations and collect affected watchers
    enqueue affected runnable work without re-entering the partially updated solver

finish(region):
    drain runnable work in ready queue until quiescence
    classify every remaining unfinished obligation
    propagate producer failures and diagnose actual dependency cycles
    export only language-permitted residual work (e.g. valid defer)
    reject all remaining required unknowns
    end or cancel all local tasks and release local arena before returning
```

在实现细节上，需要兼顾准确度与开销：

- **Union-find 代表元迁移**：合并两个推断变量时，必须将其 watcher 列表安全并入新代表元，并触发因合并而新获信息的任务重新观察。
- **多依赖与粗粒度唤醒**：当任务同时依赖多个输入时，允许采用稍粗粒度的唤醒策略来简化索引结构，但恢复后若未产生任何实质性状态推进，绝不能把无效唤醒误记为有效进展，更不能由此陷入活锁循环。

### 局部 Goal 生命周期状态机

为了在复杂嵌套推断与候选回退下保持调度器行为可预测，每个按需创建的局部 `Goal` 在单个局部区域内严格沿以下状态迁移：

```mermaid
stateDiagram-v2
    [*] --> Created
    Created --> Running: 首次进入检查
    Running --> Settled: 观察闭合且义务完成
    Running --> Blocked: 遇到具潜在生产者的缺失输入
    Running --> Failed: 遇到冲突、不支持或预算耗尽
    Blocked --> Ready: 依赖版本递增 / 代表元合并 / 生产者失败
    Ready --> Running: 从就绪队列出队重试
    Blocked --> Cancelled: 候选事务回退或区域取消
    Ready --> Cancelled: 候选事务回退或区域取消
    Settled --> [*]
    Failed --> [*]
    Cancelled --> [*]
```

| 状态转移 | 必须同步维护的不变量 |
|---|---|
| `Running -> Blocked` | 记录 `(input_identity, observed_generation)`，注册 watcher 后立刻二次核对代次 |
| `Blocked -> Ready` | 按 `(goal_id, generation)` 去重入队，绝不重复调度同一代次 continuation |
| `Ready -> Running` | 重新检查前提与分支上下文有效，不盲目复用挂起前旧结果 |
| `Blocked/Ready -> Cancelled` | 立即注销所有关联 watcher 并递增槽位代次，防止旧票据误唤醒复用槽位 |
| `Running -> Failed` | 将失败标志发布给下游依赖此目标的等待者，避免下游永久滞留 `Blocked` |

### 验收矩阵与复杂度口径

局部调度器的验收测试至少应完整覆盖以下九类核心场景，确保调度策略变化不改变语言语义：

| 序号 | 验收场景 | 核心断言 |
|---|---|---|
| 1 | 兄弟实参反向供给类型 | 未标注 lambda 挂起后被后序实参唤醒并收敛至准确类型 |
| 2 | 观察与登记间隙发生更新 | 登记 watcher 后的二次版本号核对捕获并发或重入更新，零丢失唤醒 |
| 3 | Union-find 代表元合并 | 合并后挂载在旧槽位的 watcher 迁移至新代表元并正确唤醒 |
| 4 | 多输入重复唤醒去重 | 同代次任务仅入队恢复一次，避免重复检查与重复副作用 |
| 5 | 生产者失败传播 | 上游实参报错立即终止下游等待者，诊断直指根因而非次生噪音 |
| 6 | 任务主动取消与槽位复用 | 取消清理登记并递增槽位代次，旧票据不误唤醒新任务 |
| 7 | 候选试探回退 | 失败候选注册的全部 watcher 随事务彻底清除 |
| 8 | 合法残余交付 | 仅将 `defer` 等合法残余交付冻结边界，其余未决义务全部拒绝 |
| 9 | 出队次序扰动测试 | 打乱合法就绪队列出队顺序后，最终类型、实现选择与程序行为完全一致 |

当资源预算耗尽时，必须独立报告预算超限，绝不伪装成类型反证。

在复杂度评估上，调度器自身的管理开销按**实际创建的任务数、登记的 watcher 数以及实际唤醒次数**计量。由于 elaboration 过程中会依据类型计算结果动态生成新任务并反复观察，不能把静态有限 DAG 的 O(V + E) 遍历复杂度误当成整个 elaboration 过程的上界。
