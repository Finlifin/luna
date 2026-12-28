# 内存效果

**语言：** [English](../../../../docs/resource-management/memory-effects.md) · 简体中文

## 1. 概述与设计定位

一次函数调用对程序内存状态的影响可以截然不同：它可能只读取一个标量字段，可能原地递增一个计数器，可能转移某个容器的所有权，也可能重分配并替换整块堆缓冲区，甚至向操作系统发出外部 I/O。调用方在编译期需要确切知道两件事：

1. **影响范围（Footprint）**：这次调用最多会读取、修改、移动、终结或建立依赖关系到哪些内存区域，以及是否触发外部可观察行为；
2. **调用后有效性与状态关系（Post-state & Validity）**：调用返回（或通过错误／效应退出）之后，调用方手头已有的指针、视图与数值事实中，哪些依然存活且有效，哪些已经失效。

在 Flurry 的程序验证架构中，这两个问题由相互协作的三组规格机制共同刻画：

- **内存效果（`outcomes`）**：描述调用在**资源图**与**依赖图**上的允许操作上界与外部效应边界；
- **前后条件与状态关系（`requires` / `ensures`）**：描述调用前后逻辑值、区间边界与内存内容的精确关系；
- **访问能力事实（`ghost` 字段）**：描述特定指针或切片视图是否具备写入许可与对齐保证。

> [!IMPORTANT]
> 内存效果只界定“可能触及什么”，而不单独授予“有权如何访问”。在签名中声明一次 `write(p)`，不等于调用方或被调函数已经自动取得对 `p` 的任意写入许可；实际执行写入仍须满足存活状态、初始化状态、可写权限（`ghost.mutability`）以及目标对齐（`ghost.alignment`）等前置条件。

### 与相邻规范章节的分工

内存效果处于资源管理与程序验证的枢纽位置，与相邻章节边界清晰：

| 相邻规范 | 负责内容 | 与内存效果的衔接方式 |
|---|---|---|
| [内存视图](./memory-views.md) | 字段视图、区间切分、快照与分离性 `separated` | 为 `read`/`write`/`kill`/`move`/`connect` 提供 `verification.MemoryView` 参数 |
| [可达依赖](./reachability.md) | 目标身份、世代追踪、内容事实与逃逸边界 | 为依赖图 $G_D$ 与 `'reach` 投影定义可达性语义 |
| [指针](./pointers.md) | 指针表示、字段投影与顺序可变别名模型 | 确定 `*T` 在无分数权限下的顺序别名语义 |
| [自动清理](./drop-elaboration.md) | 局部与聚合逆序清理、失败路径析构 | 隐式 `Drop` 产生的效果必须纳入函数完整行为与 `'drop_outcomes` |
| [契约与验证](./contracts-and-verification.md) | `safe`/`verified` 边界、受检 `assumes` 与摘要推导 | 衔接未决 `Unknown` 义务与运行期检查 |
| [运行时纯度](./runtime-purity.md) | P0–P5 六层纯度分级 | `pure fn` 直接对应 P4 行为契约，无需手写空 `outcomes` |
| [接收者适配](../type/receiver-adaptation.md#ascell-目标引导适配规格层专属规则) | 常规方法自动解引用与规格层最浅层 `AsCell` 适配 | 将表达式统一转换为 `verification.MemoryView` |

---

## 2. 语法与规格构词

内存效果及相关契约子句使用以下语法产生式：

```text
outcome_clause  -> outcomes outcome_expr
outcome_expr    -> outcome_case (',' outcome_case)* ','? | expr
outcome_case    -> case (':' id)? (expr | else) '=>' expr
spec_function   -> spec fn id(parameter*) (-> expr)? clauses? (block | '=' expr)
requires_clause -> requires (':' id)? expr
ensures_clause  -> ensures (':' id)? expr
```

### 2.1 统一使用 `spec fn` 与 `AsCell` 目标引导适配

Flurry 将原子内存效果、常用组合子以及用户自定义的内存视图抽象统一收敛到 **`spec fn`**，不再引入独立的 `predicate` 语法类别：

1. **统一抽象机制**：原子效果（`read`、`write`、`kill`、`move`、`connect`、`system`）与组合效果（如 `modify`）全部声明为返回 `verification.MemoryEffect` 的 `spec fn`，区域参数类型为 `verification.MemoryView`。
2. **目标引导的 `AsCell` 规约**：当调用处向期望 `verification.MemoryView` 的参数位传入表达式时，编译器自动触发[接收者适配](../type/receiver-adaptation.md#ascell-目标引导适配规格层专属规则)中的最浅层 `AsCell` 规则，插入单步纯规格 `.as_cell()` 转换，无需借助旧设计中的 `quote id: lift Any` 特判。
3. **高阶回调效果投影**：当高阶函数需要转发参数回调的真实内存效果时，使用统一的后缀 take-view 语法 `f(a1, ...)'call_outcomes`，其类型为 `verification.MemoryEffect`。内部调用表达式 `f(a1, ...)` 走完整的常规调用类型检查与参数绑定检查，但在规格层**绝不实际执行**，也**不消耗**任何仿射（`Once`）实参。

### 2.2 契约与验证子句的诊断标签（`:label`）

大型函数签名和复杂循环往往包含多条前置条件、后置条件或条件效果分支。为了在验证失败、残余义务报告或反例输出时精确定位到具体子句，以下验证与契约关键字均支持附加 `:label` 标识符：

| 关键字 | 带标签写法示例 | 诊断与验证用途 |
|---|---|---|
| `case` | `case:need_realloc else => ...` | 标识条件 `outcomes` 分支，便于报告哪条路径超出足迹上界 |
| `requires` | `requires:in_bounds idx < buf.len()` | 标识前置条件义务，调用点失败时直接指出未满足的具名义务 |
| `ensures` | `ensures:preserved self.capacity() >= self.capacity()'old` | 标识后置条件，便于在多个返回出口处定位违约点 |
| `asserts` | `asserts:non_empty count > 0` | 标识函数体内静态断言 |
| `assumes` | `assumes:aligned addr % 8 == 0` | 标识受检运行时前提与证明引入点 |
| `invariant` | `invariant:sorted i <= n` | 标识循环不变量 |
| `decreases` | `decreases:remaining n - i` | 标识终止性递减度量 |

**合法示例：带诊断标签的完整契约签名**

```flurry
pub fn write_slot(buf: *u8, len: usize, idx: usize, byte: u8)
where
    requires:in_bounds idx < len,
    requires:writable buf.ghost.mutability == .writable,
    outcomes write(buf),
    ensures:updated buf.* == byte
{
    -- 仅示例签名与标签结构；完整偏移视图见 memory-views.md
    let _ = len;
    let _ = idx;
    buf.* = byte;
}
```

**拒绝示例：在不支持 `AsCell` 的普通值上省略显式视图投影**

```flurry
struct Counter { value: u32 }

-- 拒绝：Counter 未实现 AsCell，期望 verification.MemoryView 时
-- 绝不隐式回退为 c'cell，必须显式写出 c'cell 或调用具名 spec fn 视图。
pub fn bad_view(c: Counter) -> u32
where outcomes read(c)
{
    c.value
}
```

---

## 3. 资源规格中的 Ghost 字段与离散能力格（DR-0009）

### 3.1 设计动机：访问能力与类型身份解耦

在系统级编程中，一个 `*T` 指针在内存中的表示仅仅是一个机器地址；但在逻辑验证层面，不同调用边界对同一指针的访问许可与对齐要求可能完全不同。若把所有细粒度权限和对齐数值全部编码进类型构造器，会导致类型体系膨胀和大量无意义的 ABI 分裂。

依据 **DR-0009**，Flurry 将指针和切片的访问能力表示为值上的 **ghost 逻辑事实**：

- `p.ghost.mutability`：表示当前指针或切片视图的读写访问权限；
- `p.ghost.alignment`：由指针额外提供，表示以字节计的保证对齐下界。

这些 ghost 字段具有两条核心架构性质：

1. **零表示与零类型身份开销**：`ghost` 事实完全停留在程序验证层，**不参与类型身份（Type Identity）、内存布局或 ABI**。携带不同 `ghost.mutability` 或 `ghost.alignment` 前提的两个 `*i32` 拥有完全相同的运行时类型与机器表示。
2. **与绑定可变性正交**：指针变量自身能否被重新绑定（`let p` vs `var p`），与通过 `p` 能否改写其指向的目标内存（`p.ghost.mutability == .writable`）是两个完全独立的问题。使用 `let p: *i32` 禁止将 `p` 改绑为另一个地址，但只要 `p.ghost.mutability == .writable`，通过 `p.* = value` 改写目标存储完全合法。

```flurry
fn set_value(p: *i32, value: i32)
where requires:access p.ghost.mutability == .writable and p.ghost.alignment >= 4
{
    p.* = value;
}
```

### 3.2 HO-DOSL 中的离散能力格 `CapFact`

首批原子能力命题包含：

- 可写性原子：`.writable`、`.read_only`；
- 对齐原子：大于等于某个正二次幂（$2^k, k \ge 0$）的字节对齐下界。

在 HO-DOSL 验证内核中，`ghost.mutability` 与 `ghost.alignment` 统一表示为**离散能力格** `CapFact(ViewTerm, CapKind)`，其偏序关系 $\sqsubseteq$（“强于或蕴含”）定义如下：

$$\text{Writable} \sqsubseteq \text{ReadOnly}$$

$$\text{Align}(M) \sqsubseteq \text{Align}(N) \iff M \ge N \quad (M, N \in \{2^k \mid k \in \mathbb{N}\})$$

该离散格设计刻意遵循一项关键边界：

- **不在 NIR `safe` 引入分数权限算术**：Flurry 的 `*T` 采用顺序可变别名模型（见[指针](./pointers.md)），不通过分数权限（fractional permissions）来拆分共享读写。读写许可与对齐下界只需在离散格上做单调蕴含判断与合流求交，从而保持编译期验证的线性复杂度与诊断稳定性。

### 3.3 能力继承、对齐传递与检查职责分离

读写权限与对齐下界在视图包含关系 `sub_view(a, b)`（表示视图 `a` 落在视图 `b` 之内）下的传递规则**并不相同**：

| 能力维度 | 沿 `sub_view(a, b)` 向下继承？ | 成立条件与反例说明 |
|---|---|---|
| `ghost.mutability`（读写权限） | **是** | 若外层视图 `b` 可写（或可读），则其任意合法子视图 `a` 继承相应读写权限 |
| `ghost.alignment`（对齐下界） | **否** | 对齐约束作用于**起始地址**。子视图 `a` 虽然包含于 `b` 内，但起始偏移可能破坏对齐（例如 8 字节对齐缓冲区偏移 1 字节后的子视图不再满足 4 字节对齐）；必须另证地址相同或偏移量满足目标对齐 |

权限与足迹遵循严格分离的验证分工：

1. **签名记录与调用点义务**：函数签名通过 `requires` 记录所需 `ghost` 能力义务；调用点必须逐一证明实参满足这些能力前提；函数体内部则将这些前提作为已知逻辑事实使用。
2. **只读前提的硬禁令**：当某资源的已知前提为 `.read_only`（或未证明 `.writable`）时，禁止通过该资源执行任何写入（`write`）、移动（`move`）或终结（`kill`）操作。
3. **足迹与权限分别检查**：`outcomes write(p)` 声明足迹上界，`requires p.ghost.mutability == .writable` 声明权限前提。二者缺一不可。

**反例 1：仅有 `outcomes write` 而缺少可写前提（拒绝）**

```flurry
-- 拒绝：虽然 outcomes 允许 write(p)，但签名仅提供只读前提，
-- 禁止通过只读资源执行写入。
fn write_with_readonly_premise(p: *i32)
where
    requires:ro p.ghost.mutability == .read_only,
    outcomes write(p)
{
    p.* = 42;
}
```

**反例 2：仅有 `sub_view` 关系而未证偏移对齐（拒绝）**

```flurry
-- 拒绝：仅凭 sub_view(sub, base) 不能继承 base.ghost.alignment >= 8，
-- 必须额外证明起始地址相同或偏移为 4 的倍数。
fn write_unproven_sub_alignment(base: *u8, sub: *i32)
where
    requires:base_cap base.ghost.mutability == .writable and base.ghost.alignment >= 8,
    requires:contained sub_view(sub, base),
    outcomes write(sub)
{
    set_value(sub, 1);
}
```

### 3.4 能力来源、控制流合流与当前边界

在没有显式签名假定的函数内部，编译器按以下规则推导指针的初始与合流 `ghost` 能力：

| 来源情形 | `ghost.mutability` 推导规则 | `ghost.alignment` 推导规则 |
|---|---|---|
| **直接取址局部存储（`x.ref`）** | 根据目标槽的可变性提供权限 | 完整槽的对齐取自当前编译目标的布局定义 |
| **指针别名传递（`let q = p`）** | 沿用资源来源（`p`）的当前权限事实 | 沿用资源来源（`p`）的当前对齐下界 |
| **控制流汇合（`if` / `match` / 循环）** | 仅保留**每个可能来源**都共同满足的权限（格上的上确界：`.writable` 与 `.read_only` 汇合得 `.read_only`） | 取所有可能来源对齐下界的最小值（$\min$） |
| **间接加载指针（`slot.*`）** | **绝不**从保存该指针的槽位 `slot` 继承目标的写入权限 | **绝不**从保存该指针的槽位 `slot` 继承目标的对齐下界 |
| **缺少来源证据** | 不能假设具备 `.writable` | 不能假设满足目标对齐下界 |

> [!NOTE]
> **为什么间接加载不能继承槽位权限？** 一个位于可写栈槽 `var slot: *i32` 中的指针变量，其槽位本身是可写的（允许执行 `slot = other_ptr` 改绑槽内容），但这完全不代表 `slot.*` 所指向的目标内存也是可写的——`slot` 里完全可能保存着指向只读静态常量区或只读外部缓冲区的地址。同理，槽位本身 8 字节对齐只说明存放地址的槽是 8 字节对齐的，绝不意味着槽中保存的目标地址满足 4 字节或 8 字节对齐。

**示例：控制流合流上的能力格求交与间接加载拒绝例**

```flurry
-- 合法：两条分支均满足 .writable 且对齐下界分别为 8 和 4，合流后至少满足 .writable 且 >= 4
fn join_aligned_writable(flag: bool, a: *i32, b: *i32)
where
    requires:a_cap a.ghost.mutability == .writable and a.ghost.alignment >= 8,
    requires:b_cap b.ghost.mutability == .writable and b.ghost.alignment >= 4,
    outcomes write(a) and write(b)
{
    let target = if flag { a } else { b };
    -- target.ghost.mutability == .writable 且 target.ghost.alignment >= 4
    set_value(target, 100);
}

-- 拒绝：一条分支为 .writable，另一条为 .read_only，合流后退化为 .read_only，不能写入
fn bad_join_mixed_mutability(flag: bool, rw: *i32, ro: *i32)
where
    requires:rw_cap rw.ghost.mutability == .writable and rw.ghost.alignment >= 4,
    requires:ro_cap ro.ghost.mutability == .read_only and ro.ghost.alignment >= 4,
    outcomes write(rw) and write(ro)
{
    let target = if flag { rw } else { ro };
    set_value(target, 100); -- 静态拒绝：无法证明 target.ghost.mutability == .writable
}

-- 拒绝：槽位 slot 本身可写且对齐，但间接加载出的 slot.* 缺乏目标可写与对齐证据
fn bad_indirect_load_capability(slot: **i32)
where
    requires:slot_cap slot.ghost.mutability == .writable and slot.ghost.alignment >= 8,
    outcomes read(slot) and write(slot.*)
{
    let inner = slot.*;
    set_value(inner, 7); -- 静态拒绝：inner 不从 slot 继承 .writable 与对齐下界
}
```

**当前实现边界**：

- 字段偏移处的精细对齐推理（基于结构体布局偏移与外层对齐计算字段地址对齐）；
- 用户自定义的 `ghost` 字段声明机制。

以上两项能力仍待后续接入，未接入前调用点不得隐式依赖未证明的字段偏移对齐。

---

## 4. 正式定义

### 4.1 原子效果与 `spec fn` 抽象

Flurry 定义了**六种原子内存效果**，全部由内置包 `verification`（通过默认自动导入的 `verification.prelude` 暴露）以普通 `spec fn` 形式提供，返回类型为 `verification.MemoryEffect`。常用组合子（例如 `modify` 以及接受多个视图参数的多参形式 `read(a, b)`、`write(a, b)` 等）同样以普通 `spec fn` 构造。原始编译器内建符号 `.mem_*'builtin` 按内置包规范集中绑定于 `verification.bindings`，业务代码与公开接口均通过具名 `spec fn` 使用：

```flurry
pub spec fn read(...views: MemoryView) -> MemoryEffect { mem_read(views) }
pub spec fn write(...views: MemoryView) -> MemoryEffect { mem_write(views) }
pub spec fn kill(...views: MemoryView) -> MemoryEffect { mem_kill(views) }
pub spec fn move(...views: MemoryView) -> MemoryEffect { mem_move(views) }
pub spec fn connect(holder: MemoryView, target: MemoryView) -> MemoryEffect { mem_connect(holder, target) }
pub spec fn system() -> MemoryEffect { mem_system() }

pub spec fn modify(...views: MemoryView) -> MemoryEffect { read(views) and write(views) }
```

使用这套 `spec fn` 抽象时必须遵守以下三条核心约束：

1. **纯规格层语义**：`spec fn` 严格处于规格层，它的求值结果是描述程序行为的 `MemoryEffect` 规格对象，**不产生任何 runtime 内存指令**，且在规格表达式中引用变量或视图**不受仿射（`Once`）资源消耗规则限制**。
2. **粗粒度来源根直接兼容**：语言提供的七类粗粒度来源根本身即可作为 `verification.MemoryView` 上界直接传入同一套 `spec fn` 接口，其包含层次如下：

| 粗粒度来源根 | 覆盖的存储域 | 包含关系 |
|---|---|---|
| `.constant` | 不可变静态常量存储区 | `.constant ⊆ .immortal` |
| `.global` | 全局静态存储区 | `.global ⊆ .immortal` |
| `.immortal` | 整个程序生命周期内永不终结的静态存储上界 | 包含 `.constant` 与 `.global` |
| `.heap` | 动态堆分配存储域 | 独立于栈局部区 |
| `.local` | 当前调用帧及其局部存储域 | 不可向更长生命周期逃逸 |
| `.tls` | 线程局部存储域 | 绑定到当前执行线程生命周期 |
| `.external` | 超出当前函数私有作用域的外部可见存储上界 | 外部发布与逃逸检查的核心边界 |

3. **显式视图边界（禁止隐式 `'cell` 回退）**：向期望 `verification.MemoryView` 的参数位传入表达式时，统一按 `AsCell` 目标引导适配进行单步转换；**未实现 `AsCell` 的类型必须显式书写 `e'cell`、`e'reach` 或调用具名 `spec fn` 视图**，编译器绝不静默默认将其退化为 `e'cell`。这一约束防止开发者误将“容器对象描述符的槽位”与“容器管理的堆元素区”混为一谈。

### 4.2 两张图上的六种效果

Flurry 的内存副作用模型并非扁平的读写标签集合，而是直接作用在两张强关联的状态图——**资源图（Resource Graph，$G_R$）**与**依赖图（Dependency Graph，$G_D$）**——上的精确状态操作：

- **资源图 $G_R$**：维护每一个存储槽位与动态分配实例的物理生命周期状态（`Alive` / `Dead`）、结构包含层级（`contains` 边，例如堆缓冲区节点包含其元素区间、结构体节点包含其各个字段槽位）、所有权与终结责任归属（`owns` 边）以及各槽位的初始化状态。
- **依赖图 $G_D$**：维护指针、视图、闭包环境及任意携带引用的值对其目标 `MemoryView` 有效性的依赖边。依赖边区分两种精确的稳定性要求：
  - **`Alive` 依赖**：仅要求目标存储节点保持存活（例如指向普通标量槽或堆元素区的指针）；
  - **`LayoutStable` 依赖**：除存活外，还要求外层承载结构的内存布局与判别标签不被整体覆写（例如解构 `enum` 变体后借出的内部载荷指针）。

下表给出六种原子效果在两张图上的完整契约及**不自动提供**的保证边界：

| 效果 | 主要操作的图 | 描述的行为 | 不自动提供的保证 |
|---|---|---|---|
| `read` | 查询 $G_R$ 与 $G_D$ | 检查依赖前提与目标资源存活／初始化状态，记录本次读取覆盖的区域 | 不因声明 `read` 就免除存活、初始化、可读权限与类型合法性检查 |
| `write` | 更新 $G_R$ 状态 + 刷新 $G_D$ 事实 | 修改指定区域的内容，撤销重叠区域的旧内容事实；当覆写外层 `enum`／变体槽位时，同时使所有依赖其内部载荷的 `LayoutStable` 视图失效 | 对普通存活标量槽不自动触发 `kill`，不自动释放目标所指对象，也不自动授予 `.writable` 权限 |
| `kill` | **资源图 $G_R$**（级联触发 $G_D$ 失效） | 终结指定资源节点及其 `contains` 子树的当前世代（由 `Alive` 变为 `Dead`）；依赖图 $G_D$ 中指向这些节点或子树的边随之失效 | 不沿依赖图 $G_D$ 反向或递归析构持有其地址的其他对象 |
| `connect` | **依赖图 $G_D$** | 建立或传播目标存储／视图对来源视图的有效性依赖边 | 不取得来源资源的 `owns` 所有权，不延长来源生命周期，不使已失效的来源复活 |
| `move` | **资源图 $G_R$**（同步迁移 $G_D$ 边） | 转移 `owns` 归属与该值所携带的外部依赖边，同时将源槽位标记为已移出 | 不自动 `kill` 该值所拥有的底层堆分配 |
| `system` | 外部可观察边界 | 标识跨出纯内存模型的外部可观察作用（如 I/O、系统调用、并发同步事件） | 不替代真实的 `read`/`write`/`kill` 足迹声明，也不替代逃逸契约 |

#### `connect` 的三类来源传播规则

`connect(source, dst)` 在依赖图 $G_D$ 上精确区分“存放指针的槽位本身”与“槽位中读出的指针所携带的依赖”。以下三条规则界定了多级指针、聚合字段指针以及值形参槽位在 `connect` 中的精确语义：

**规则 C1：二级指针来源 `connect(src.*, dst)`（当 `src: **T`）**

当 `src` 的类型为 `**T` 时，`connect(src.*, dst)` 表示 `dst` 继承从 `src` 读出的内层 `*T` 所携带的目标依赖，而不是依赖 `src` 自身的槽位地址：

- **允许的行为**：存放该 `*T` 的局部槽位 `src` 可以先于 `dst` 离开作用域并被销毁，只要内层 `*T` 所指的实际存储（如输入缓冲区）在 `dst` 使用期间保持 `Alive`。
- **禁止的行为**：该契约**绝不允许**被调函数把 `src` 自身的地址值（即指向调用方局部指针槽的地址）写入 `dst`。

```flurry
-- 合法：dst 继承 src.* 指向的底层数据依赖，局部槽 slot 可提前离开作用域
pub fn install_target(src: **i32, dst: **i32)
where outcomes read(src) and write(dst) and connect(src.*, dst)
{
    dst.* = src.*;
}

fn caller_ok(buf: *i32, out: **i32)
where outcomes read(buf) and write(out) and connect(buf, out)
{
    do {
        let local_slot: *i32 = buf;
        install_target(local_slot.ref, out);
    }
    -- local_slot 已退出作用域，但 out.* 指向的是 buf，仍有效
}
```

```flurry
-- 拒绝：connect(src.*, dst) 不允许将 src 槽位自身地址写入外部
pub fn bad_capture_slot_addr(src: **i32, dst: ***i32)
where outcomes write(dst) and connect(src.*, dst)
{
    -- 违约：实际建立的是 dst 对 src 本身槽位的依赖，而非对 src.* 目标的依赖
    dst.* = src;
}
```

**规则 C2：聚合字段指针来源 `connect(src.item.*, dst)`**

当 `src` 指向一个聚合值，且其 `item` 字段保存着一个指针时，`connect(src.item.*, dst)` 描述的是**从 `item` 字段读出的指针所携带的目标依赖**：

- **允许的行为**：调用者可以把指向长生命周期输入缓冲区的指针先装入一个临时局部聚合，再经 `item` 字段交给 `dst`。该局部聚合离开作用域后，`dst` 仍须遵守底层输入缓冲区的生命周期。
- **禁止的逃逸**：若 `item` 字段中实际保存的是调用方**另一个局部变量**的地址，则将它交给生命周期更长的外部存储（如 `.external`）依然构成非法逃逸，编译器必须拒绝。
- **禁止的越界连接**：这项声明绝不允许被调函数把 `src.item` 字段槽位自身的地址，或把同一聚合中**另一字段**（如 `src.other`）的指针写入 `dst`。

```flurry
struct Envelope {
    item: *i32,
    other: *i32,
}

pub fn forward_item(src: *Envelope, dst: **i32)
where outcomes read(src.item) and write(dst) and connect(src.item.*, dst)
{
    dst.* = src.item.*;
}

-- 拒绝：不能把另一字段 src.other 的指针写入 dst
pub fn bad_forward_wrong_field(src: *Envelope, dst: **i32)
where outcomes read(src.other) and write(dst) and connect(src.item.*, dst)
{
    dst.* = src.other.*;
}
```

**规则 C3：形参槽位来源 `connect(p'cell, dst)`**

当 `connect(p'cell, dst)` 的来源是按值形参 `p` 自身的槽位时，`dst` 继承的是**传入实参值所携带的外部依赖**，而不是对形参栈槽 `p` 本身建立依赖：

- 调用点按实参值的实际来源传播依赖边，形参槽位自身的地址始终严格局限于本次调用帧之内。
- **纯值无栈依赖**：向外部队列发送一个纯整数 `i32` 时，由于纯标量不携带外部指针依赖，不会引入任何栈依赖，因此可以安全发布到 `.external`。
- **含局部指针的聚合仍拒逃逸**：若发送的结构体字段中含有指向调用方局部变量的指针，检查器在调用点按实参携带的依赖传播后，依然必须拒绝将该栈地址发布到 `.external`。
- **作用范围严格限定于 `connect` 来源**：上述“值依赖继承”规则**仅适用于 `connect` 的第一个参数（来源）**；`read(p'cell)` 与 `write(p'cell)` 依然精确描述对形参槽位自身的读写，不发生含义偏移。

#### 共享堆存储句柄与非局部逃逸契约（DR-0011）

对于按值分裂、底层共享同一块堆存储的并发与同步句柄或容器（例如 `Mpsc*`、`Oneshot*`、`Rc<Mutex<T>>`、`Arc<Mutex<T>>`，见 DR-0011），经由任意一个句柄写入共享堆存储的值都会被持有另一端句柄的线程或外部上下文观察到。因此，这类共享写入口的外部逃逸契约与非局部视图约束纳入 HO-DOSL 统一治理（详见 [HO-DOSL NIR 验证方案](../proposal/0012-ho-dosl-nir-verification.md)），确保指向调用方局部栈槽的指针不能借道共享句柄的发送／写入方法逃逸到外部生命周期。

### 4.3 分配器批量复位与 `quote .allocator` 隐式视图依赖（DR-0012 B1）

在 Flurry 的运行时依赖类型 allocator 范式中，分配型容器（如 `Box`、`Vec`、`String`、`HashMap`）通过 `quote .allocator: lift *A` 携带具体的分配器实例身份。依据 **DR-0012 B1**，这类容器在资源图 $G_R$ 上建立的堆资源节点会**隐式依赖**对应分配器的逻辑状态视图 `allocator.alloc_state_view()`。

在此基础上，支持整块内存批量回收的分配器——包括 `ArenaAllocator`、`PoolAllocator`、`FixedBufferAllocator`、`ScratchAllocator` 与 `CursorAllocator`——在其批量复位方法（`reset`、`reset_retain`、`rewind`）上声明统一的资源终结效果：

```flurry
outcomes kill(self.alloc_state_view())
```

该契约在 HO-DOSL 目标语义下带来完全静态的内存安全保证：

- **活跃依赖拒绝**：在作用域内仍有依赖该分配器的活跃容器（哪怕只是尚未调用 `Drop` 的待清理容器或指向其缓冲区的视图）时调用 `reset` / `reset_retain` / `rewind`，会因 `kill(self.alloc_state_view())` 级联失效 $G_D$ 中的活跃依赖而在编译期被静态拒绝。
- **清理完成后安全放行**：一旦所有依赖该分配器的容器均已退出内层作用域并完成清理，调用批量复位时不再存在任何指向旧世代 `alloc_state_view()` 的存活依赖，编译器直接安全放行。

```flurry
-- HO-DOSL 目标语义示意：作用域隔离后安全复位
fn arena_phase_reset(arena: *ArenaAllocator) -> !std.mem.AllocErr void {
    do {
        var items = Vec<u32, .A = ArenaAllocator, .allocator = arena>.new();
        items.push(10)!;
        items.push(20)!;
        -- items 在此作用域末尾完成清理
    }
    -- 所有依赖 arena 的容器均已退出，kill(arena.alloc_state_view()) 安全放行
    arena.reset();
}
```

```flurry
-- HO-DOSL 目标语义拒绝例：容器仍活跃时调用批量复位
fn bad_arena_reset_while_live(arena: *ArenaAllocator) -> !std.mem.AllocErr ?u32 {
    var items = Vec<u32, .A = ArenaAllocator, .allocator = arena>.new();
    items.push(10)!;
    arena.reset();     -- 拒绝：kill(arena.alloc_state_view()) 使活跃容器 items 的堆节点失效
    items.get(0)       -- 悬垂访问且退出时 items.drop 也会触及已终结分配器世代
}
```

> [!NOTE]
> **阶段性安全门禁**：在 `fcu_verify` 与 `library/std/mem/` 尚未完成上述 HO-DOSL 分配器状态视图契约的端到端接线之前，上述分配器的批量 `reset`、`reset_retain` 与 `rewind` 方法作为过渡安全门禁保持为 `unsafe fn`，待验证内核接线完成后按最终设计收敛为受检 `safe` 接口。

### 4.4 可达性视图 `'reach`、高阶 `'call_outcomes` 与清理投影 `'drop_outcomes`

当函数处理泛型参数、未知内部布局的容器或高阶回调时，签名无法也不应枚举每一个底层物理字段。Flurry 提供三种一等规格投影，以参数多态的方式精确传播依赖、调用效果与析构效果：

#### 1. 可达依赖视图：`value'reach`

后缀 take-view `value'reach` 的类型为 `verification.MemoryView`，表示**传入值 `value` 已经携带的所有外部依赖视图的并集**。其精确语义边界如下：

- **不包含形参槽位自身**：`x'reach` 只描述 `x` 内部保存的指针／视图所指向的外部区域，不包含存放参数 `x` 自身的栈槽，也不凭空建立对 `x` 自身存储的借用。
- **确定纯值化简，不透明值绝不静默为空**：
  - 已被静态证明不含任何外部依赖的纯标量或纯值（如 `i32`、`bool` 或全由纯标量构成的记录），其 `value'reach` 化简为空视图 `empty_view()`；
  - 来源未知的不透明泛型参数 `T`、原始指针或未知回调，**必须保持抽象符号视图 `Reach(value)`，绝不允许静默当作空集处理**。
- **典型用法**：
  - 对指针 `p: *T`，`p'reach` 描述 `p` 所指向的区域，`p.*'reach` 描述解引用读出的值自身携带的外部依赖；
  - 在效果中：`read(x'reach)` 与 `write(x'reach)` 分别声明对这些可达区域的读写；
  - 在关系约束中：`requires separated(x'reach, dst)` 要求 `x` 可达的所有区域与 `dst` 互不重叠；`requires sub_view(x'reach, bound'reach)` 约束依赖包含关系；
  - 在返回限定中：返回类型 `&x'reach T` 允许返回值合法继承 `x` 所携带的外部依赖。
- **不授予额外权限**：声明或引用 `value'reach` 仅描述依赖集合，**不授予**对这些区域的移动、释放（`kill`）或向外部逃逸的权限。

#### 2. 高阶回调效果与可达性投影：`'call_outcomes` 与 `'call_view`

为了避免高阶函数退化为保守的 `.heap` / `.external` / `system()` 粗粒度上界，高阶接口通过以下两个多态投影直接转发回调的真实行为：

- `f(a1, ...)'call_outcomes`（类型为 `verification.MemoryEffect`）：代表以实参 `(a1, ...)` 调用回调 `f` 时的真实内存效果；
- `f(a1, ...)'call_view`（类型为 `verification.MemoryView`）：代表调用回调 `f(a1, ...)` 返回值所携带的外部可达依赖视图。

以可选类型映射接口 `OptionalOps.map` 为例，当分支为 `value?` 时执行回调，当分支为 `null` 时不调用回调但在函数退出时析构未使用的回调闭包：

```flurry
outcomes self match {
    value? => f(value)'call_outcomes,
    null => f'drop_outcomes,
}
```

#### 3. 清理效果投影：`value'drop_outcomes`

`value'drop_outcomes` 是类型为 `verification.MemoryEffect` 的规格投影，表示在退出作用域或覆盖赋值时清理 `value` 所需的完整内存效果：

- **非破坏性求投影**：在规格表达式中求取 `value'drop_outcomes` **不会移动、不会调用、也不会析构**操作数 `value`。
- **按类型与环境精确实例化**：
  - 无需清理的值（如基本标量或无 `Drop` 成员的聚合）对应空效果；
  - 具有已知 `Drop` 实现的类型直接使用该析构函数的实际契约；
  - 泛型值或泛型闭包参数在调用点代入具体类型与捕获环境后，按实际实例展开其清理效果。
- **未知析构不得推定纯度**：当泛型类型或回调环境的析构行为未知时，绝不能凭空推断其清理无副作用或满足纯度要求。
- **分支内清理严格隔离**：在上述 `OptionalOps.map` 的 `null` 分支中，虽然 `f` 从未被调用，但函数退出时仍必须清理 `f` 及其捕获环境，因此该分支必须声明 `f'drop_outcomes`。如果同一分支中还会清理额外的默认值 `fallback`，则应显式使用 `and` 组合为 `f'drop_outcomes and fallback'drop_outcomes`。每一项 `'drop_outcomes` 投影只覆盖对应值在该分支上的清理，既不允许借此隐藏额外的 `system()` 调用，也不允许拿另一个分支的许可来证明当前分支的清理行为。

**反例：遗漏未使用闭包在 `null` 分支上的清理效果（拒绝）**

```flurry
-- 拒绝：当 opt 为 null 时，未调用的捕获闭包 f 在退出时仍会被 Drop；
-- 若 f 捕获了带副作用析构的句柄，null 分支声明空效果或漏写 f'drop_outcomes 会被拒绝。
pub fn map_or_zero(opt: ?i32, f: %c fn(i32) -> i32) -> i32
where
    c,
    outcomes opt match {
        value? => f(value)'call_outcomes,
        null => read(.constant), -- 漏掉了 f'drop_outcomes
    }
{
    opt match {
        value? => f(value),
        null => 0,
    }
}
```

**正例：组合多个未使用值的 `'drop_outcomes` 与 `'reach` 分离性约束**

```flurry
-- 合法：在非空分支消费 f 并清理未使用的 fallback；在空分支清理未使用的 f 并返回 fallback
pub fn map_or_default(opt: ?i32, fallback: T, f: %c fn(i32) -> T) -> T
where
    T,
    c,
    outcomes opt match {
        value? => f(value)'call_outcomes and fallback'drop_outcomes,
        null => f'drop_outcomes,
    }
{
    opt match {
        value? => f(value),
        null => fallback,
    }
}

-- 合法：通过 'reach 约束不透明泛型值 x 的外部依赖与目标 dst 互不重叠，
-- 并允许返回值通过 &x'reach T 继承 x 已携带的外部可达依赖
pub fn transform_disjoint(x: T, dst: *u32, f: %c fn(T) -> &x'reach T) -> &x'reach T
where
    T,
    c,
    requires:disjoint separated(x'reach, dst),
    outcomes write(dst) and f(x)'call_outcomes
{
    dst.* = 1;
    f(x)
}
```

### 4.5 两张图消除的三类经典混淆与常量读取

将资源生命周期（$G_R$）与视图有效性（$G_D$）分开建模后，系统级编程中长期容易混为一谈的三类语义差异获得了清晰、可机械判定的边界：

| 对比场景 | 误区 | Flurry 两张图上的精确行为 |
|---|---|---|
| **1. 移动容器 vs 扩容重分配** | 将容器本体移动与堆缓冲区失效混为一谈 | `let v2 = v1` 在 $G_R$ 上仅执行 `move`（转移 `owns` 边），**不 `kill` 底层堆分配**，因此既有指向堆缓冲区的视图依然有效；而 `v1.push(...)` 触发扩容时在 $G_R$ 上执行 `kill(old_buffer)` 并创建新世代节点，指向旧世代缓冲区的视图在 $G_D$ 上立即失效，扩容后重新取得的视图则绑定到新世代节点 |
| **2. 释放分配 vs 清空元素** | 用同一个释放标签描述整块堆回收与元素析构 | `Vec.push` 扩容执行 `kill(self.buffer())`，终结整块堆分配；`Vec.clear` 仅执行 `kill(self.sub_view(0, self.length()))`，只终结已初始化元素值而**保留堆分配本身与容量** |
| **3. 覆写 `enum` vs 覆写标量** | 认为“覆写槽位必定使所有内部指针失效”或“只要槽位还活着指针就一直有效” | 无论新值属于哪个变体，整体覆写枚举变量都会产生 `write(v'cell)`，它会使先前解构得到的内部变体载荷指针（依赖 **`LayoutStable`**）全部失效；而覆写普通标量 `x = 99` 仅产生 `write(x'cell)`，不终结槽位本身，指向 `x` 的 `*i32`（仅依赖 **`Alive`**）依然合法且能读到新值 `99` |

#### 常量读取的标注省略规则

读取不可变常量存储区（`read(.constant)`）在对调用者不施加任何额外有效性负担时，可以省略表面上的 `outcomes` 标注（例如仅读取字面量或全局编译期常量的纯辅助函数）。但“可省略表面标注”并不意味着跳过底层正确性检查——实际读取操作仍然必须满足值合法性与布局对齐条件。

### 4.6 接口边界、默认规则与写法优化

为了在**日常编码低负担**、**模块化增量编译**与**公开接口语义稳定性（SemVer）**三者之间取得平衡，Flurry 严格按照**可见性边界**划分自动推导与显式签名契约的职责。

#### 可见性边界与默认契约决策矩阵

| 声明形态 | 是否允许从函数体自动推导？ | 签名缺失 `outcomes` 且非 `pure` 时的语义 | 显式写出 `outcomes` 或 `pure` 时的语义 |
|---|---|---|---|
| **包内私有函数（`fn`）与局部闭包** | **允许** | 编译器直接依据函数体与被调用契约自动推导精确的两张图摘要，无需手工重复标注 | 仍按显式契约严格核验函数体（可作为内部文档或强约束检查点） |
| **公开函数（`pub fn`）** | **绝不允许** | 按纯签名机械赋予固定的保守上界（见下表细则）；函数体改动不会静默破坏外部调用方 | 一旦显式写出 `outcomes ...`，默认保守上界立即关闭；严格核验实现（含隐式 `Drop` 与所有清理路径）处于声明上界之内 |
| **函数级模式主声明（`case def`）** | **绝不允许** | 同接口边界规则，在主声明签名上统一确定契约 | 主声明写一次 `outcomes` / `pure` 与返回依赖，各分派分支自动继承并受其核验，无需在每个分支重复书写 |
| **Trait 接口方法（`trait`）** | **绝不允许** | 按纯签名机械赋予固定保守上界 | 优先通过带默认值的关联 `spec fn` 向泛型调用方透传具体实现的精确效果 |

#### 公开接口默认规则与四项核心细则

1. **绝不自动补写遗漏效果**：在接口边界上显式写出 `outcomes ...` 后，保守默认上界立即彻底关闭。编译器严格核验函数体（包含隐式 `Drop`、临时值清理和错误／效应退出路径）是否全部落在显式上界之内；**绝不得为了让检查通过而自动替签名补写遗漏的效果**。
2. **`pure fn` 快捷锁定**：标注 `pure fn` 直接将函数锁定到 [运行时纯度](./runtime-purity.md) 的 P4 行为契约，无需再手写空的 `outcomes` 子句。
3. **未标注接口的机械保守上界**：当公开接口既未写 `outcomes` 又未标注 `pure` 时，编译器**仅凭签名本身**（不看函数体）机械赋予一套固定的保守上界：
   - 允许外部可观察行为 `system()`；
   - 允许读取只读视图参数；
   - 允许修改 `*T` 指向的可变对象及其可能发生重分配的拥有型资源；
   - 非 `Copy` 的按值参数按 `move` 处理。
   一旦签名上显式开始书写 `outcomes`，该保守默认立即整体失效。
4. **Trait 接口的效果多态（避免 Trait 颜色爆炸）**：如果每个标准库 trait 都要按“只读 / 可写 / 含系统调用”分裂成多个不兼容版本，生态将陷入严重的接口颜色爆炸。Flurry 允许核心标准库 trait（如 `Clone`、`Drop`、`Iterator`）声明带默认实现的**关联 `spec fn`**，让每个具体 `impl` 将自身的精确内存效果透传给泛型调用方：

```flurry
pub trait Clone {
    pub spec fn clone_effect(*self) -> builtin.MemoryEffect = modify(self);

    pub fn clone(*self) -> Self
    where outcomes self.clone_effect();
}
```

当某个轻量值类型的 `impl Clone` 将 `clone_effect` 特化为 `read(self)` 时，泛型代码调用 `x.clone()` 自动继承精确的只读效果，而不会因为经过 trait 抽象退化成保守的 `modify` 或 `system()`。

**示例：函数级模式分派在主声明上统一声明 `outcomes` 并由各 `case` 分支继承**

```flurry
enum Op {
    read_only,
    reset_zero,
}

-- 主声明统一给出契约与条件效果上界；各 case 分派分支自动继承并受其核验，无需重复书写
pub fn apply_op(op: Op, target: *i32) -> i32
where outcomes
    case:is_read op matches Op.read_only => read(target),
    case:is_reset else => modify(target);

fn apply_op(case Op.read_only, target: *i32) -> i32 {
    target.*
}

fn apply_op(case Op.reset_zero, target: *i32) -> i32 {
    let old = target.*;
    target.* = 0;
    old
}
```

若 `.read_only` 分支错误地执行了 `target.* = 1`，编译器在核验该分派分支时直接比对主声明的 `case:is_read => read(target)` 并静态拒绝，确保所有分派实现与公开边界契约保持一致。

#### 签名写法减负规则

为了避免在高频标准库接口中堆砌机械样板，规格层提供两项与类型系统正交的简写能力：

1. **`*self` 方法的接收者适配正交性**：在接收者为 `*self` 的方法签名中：
   - 方法调用（如 `self.length()`、`self.buffer()`、`self.at_view(...)`）沿既有[接收者适配](../type/receiver-adaptation.md)自动解引用一层找到目标类型的方法；
   - 而直接把 `self` 交给期望 `verification.MemoryView` 的原子效果（如 `modify(self)`）时，停在最浅层命中 `*T` 的 `AsCell` 规则，直接指代描述符槽位本身。开发者无需满屏书写 `self.*.`，同时依然精准区分“改写描述符本身（`modify(self)`）”与“触及底层堆缓冲（`kill(self.buffer())`）”。
2. **多参组合子**：直接利用变参 `spec fn` 组合子（如 `read(a, b, c)`、`modify(a, b)`）替代冗长的 `read(a) and read(b) and read(c)` 拼接。

### 4.7 条件分支、入口快照与多出口契约

#### 1. 效果合取只表达足迹上界，不规定执行时序

`outcomes` 中的 `and` 连接的是一组允许的足迹上界，**绝不编码先后执行顺序**。例如，同时声明 `read(p) and kill(p)` 只表示本次调用最多可能读取 `p` 且可能终结 `p`（例如“先读出值再释放资源”）；它**绝不能**为“先 `kill(p)` 终结资源，再 `read(p)` 读取悬垂存储”提供合法性。真正的执行时序安全始终由函数体内的流敏感两张图状态转移逐语句核验。

```flurry
-- 拒绝：outcomes 同时包含 read 与 kill 仅表示上界，不豁免先 kill 后 read
fn bad_use_after_kill(p: *i32) -> i32
where outcomes read(p) and kill(p)
{
    -- 假设 drop_in_place(p) 声明 outcomes kill(p)
    drop_in_place(p);
    p.*  -- 静态拒绝：p 在资源图 G_R 上已变为 Dead，不能再读取
}
```

#### 2. 条件 `outcomes` 分支与入口快照 σ₀

当不同入口状态下函数的副作用差异巨大（例如容器有余量时原地写入 vs 容量不足时重分配堆内存），可以使用条件 `outcomes` 分支：

```text
case:label1 cond1 => effect1,
case:label2 cond2 => effect2,
case:label3 else  => effect3
```

其求值与合并遵循四条严格规则：

1. **按书写顺序基于入口快照 $\sigma_0$ 判定**：每个分支条件 `cond_i` 均在调用入口的逻辑状态快照 $\sigma_0$ 上求值，按从上到下的书写顺序匹配；
2. **`else` 为先前条件的补集**：`else` 分支等价于前面所有分支条件均不成立的逻辑补集；
3. **严格区分“未证真”与“已证假”**：在三值逻辑下，调用点无法证明 `cond` 为真（`Unknown`），**绝不等于**已证明 `cond` 为假（`False`）；
4. **条件未知时的安全合并（效果求并，保证求交）**：当入口条件在调用点处于 `Unknown` 状态时，编译器汇总所有**未被逻辑排除**的分支：
   - **允许足迹（May-effects）取并集**：调用方必须承担所有候选分支中可能发生的 `read`/`write`/`kill`/`connect`/`move`/`system`；
   - **出口保证（Must-guarantees）取交集**：只有所有候选分支共同保证成立的后置事实与视图存活条件，才能在调用后继续保留。

#### 3. 多出口分别核验与失败保证不靠猜测

函数的所有可能退出通道——包括正常成功返回、错误结果返回（`!E`）以及可选无结果返回（`?T`）——必须**逐一独立核验**其效果上界、出口依赖与剩余资源清理状态：

- 容器扩容失败返回 `error AllocErr.OutOfMemory` 时，**是否保留旧堆分配不被 `kill`（强异常／失败安全保证）必须由该操作的显式契约明确声明**；
- 编译器与调用方**绝不得**仅凭错误类型名称（如 `AllocErr`）或函数名（如 `try_reserve`）去猜测它具备强失败保留保证。若失败出口未声明保留旧缓冲，调用方在错误分支中不能假定指向旧缓冲区的视图仍然存活。

**示例：未知入口条件时的分支合并与显式错误出口处理**

```flurry
enum AllocErr {
    OutOfMemory,
}

-- 场景 1：入口已证明 length < capacity，仅激活 case:within_cap，既有元素指针继续存活
fn push_when_spare(
    v: *Vec<u32, .A = ArenaAllocator, .allocator = arena>,
    item: u32,
) -> !AllocErr u32
where
    quote arena: lift *ArenaAllocator,
    requires:has_spare v.length() < v.capacity() and v.length() > 0
{
    let first_ptr = v.at_ptr(0);
    v.push(item)!;
    -- 入口已证明 within_cap，未触发 kill(v.buffer())，first_ptr 依然存活
    first_ptr.*
}

-- 场景 2：入口未证明容量充足（条件 Unknown），编译器合并 within_cap 与 need_realloc：
-- 效果取并集（包含 kill(v.buffer())），保证取交集（旧缓冲区指针不再保证存活）
fn bad_use_after_unknown_push(
    v: *Vec<u32, .A = ArenaAllocator, .allocator = arena>,
    item: u32,
) -> !AllocErr u32
where
    quote arena: lift *ArenaAllocator,
    requires:non_empty v.length() > 0
{
    let first_ptr = v.at_ptr(0);
    v.push(item)! {
        AllocErr.OutOfMemory => return error AllocErr.OutOfMemory,
    };
    first_ptr.* -- 静态拒绝：未知分支合并包含 case:need_realloc 的 kill(v.buffer())
}
```

### 4.8 规格的所属层（程序验证层与 PTC 严格隔离）

Flurry 在架构上将**命题类型约束（PTC，见 [PTC 总览](../type/propositional-constraints/index.md)）**与**程序验证层**严格分层：

- **PTC 层**：仅处理类型级别的静态命题（例如类型等价、trait 满足、编译期常量维度约束等），决定类型是否良构、能否参与类型身份与单态化；
- **程序验证层**：统一承载全部程序状态事实、路径条件、两张图状态（$G_R, G_D$）、区域关系（`separated`、`sub_view`）、`ghost` 访问能力以及 `outcomes` 内存效果。

> [!IMPORTANT]
> 即使内存效果、视图约束或依赖限定出现在返回限定类型（如 `&x'reach T`）或函数签名的 `where` 子句中（如 `where requires ... outcomes ... ensures ...`），它们也**永远归属于独立的程序验证层，绝不成为 PTC 的类型原子命题**。这一分层保证内存证明的状态演化不会污染类型等价判定与单态化缓存键。

---

## 5. 常见示例与反例解析

以下五组示例完整覆盖了原子组合、显式上界违约、指针槽 vs 指向目标区分、条件容器契约以及隐式析构效果五类最核心的日常工程场景。

### 5.1 同时声明读取与写入

常用的 `modify` 组合子将同一视图上的读取与写入合成为单个 `spec fn`：

```flurry
pub spec fn modify(target: builtin.MemoryView) -> builtin.MemoryEffect {
    read(target) and write(target)
}

pub fn set_if_zero(target: *i32, value: i32)
where outcomes modify(target)
{
    if target.* == 0 {
        target.* = value;
    }
}
```

**逐点解析**：

- `target` 的类型为 `*i32`，交付给期望 `builtin.MemoryView` 的 `modify(target)` 时，沿最浅层 `AsCell` 规则自动规约为 `target'refcell`（即 `target` 指向的 `i32` 存储单元）；
- `modify` 仅描述目标允许被读取和改写，**不隐含 `kill`**；
- 函数体即使在 `target.* != 0` 的路径上没有执行写入，依然合法（`outcomes` 是上界）；
- 当 `target.* = value` 写入该存活的 `i32` 槽位后，该槽位在资源图 $G_R$ 上仍为 `Alive`，其他指向同一槽位的合法 `*i32` 指针将直接读到更新后的新值。

### 5.2 显式上界不能掩盖实际写入（拒绝例）

一旦公开函数显式声明了 `outcomes`，编译器立即关闭默认保守上界，任何超出声明足迹的操作都会被静态拒绝：

```flurry
-- 拒绝：实际行为（写入 target.*）不被只读上界 outcomes read(target) 允许。
pub fn wrong_read_only(target: *i32)
where outcomes read(target)
{
    target.* = 0;
}
```

即便调用点传入的是一个可写指针（`target.ghost.mutability == .writable`），该定义依然在定义端被直接拒绝——权限充分不能豁免足迹违约。

### 5.3 读取指针表示与读取目标不同

当结构体字段本身保存着一个指针时，区分“读取保存指针的字段槽位”与“解引用该指针读取目标对象”至关重要：

```flurry
struct PointerBox {
    pointer: *i32,

    pub fn pointer_value(*self) -> &self.pointer.* *i32
    where outcomes read(self.pointer)
    {
        self.pointer.*
    }
}

test pointer_box_read {
    let number = 6i32;
    let holder = PointerBox { pointer: number.ref };
    let pointer = holder.pointer_value();
    println("{}", pointer.*);
}
```

**逐点解析**：

- 在接收者为 `*self` 的方法中，字段投影 `self.pointer` 的类型为 `**i32`（指向结构体内部 `pointer` 字段槽位的指针）；
- 将 `self.pointer` 传入 `read(self.pointer)` 时，依据最浅层 `AsCell` 规则，它规约为 `self.pointer'refcell`——即**存放 `*i32` 地址值的那个字段槽位本身**，绝不会自动继续解引用到最内层的 `i32`（`number`）；
- 返回类型 `&self.pointer.* *i32` 声明返回的指针值继承对 `self.pointer.*` 所指存储（即 `number`）的有效性依赖，但 `pointer_value()` 调用期间并未读取 `number` 的值；
- 直到测试体执行 `println("{}", pointer.*)` 时，程序才真正对 `number` 发起 `read`。如果 `number` 在此之前已经离开作用域，依赖图 $G_D$ 将在 `pointer.*` 处拒绝悬垂读取。

### 5.4 条件 `outcomes` 与 `Vec` 的扩容／清空区分

在运行时依赖类型 allocator 范式下，`Vec` 的 `push` 与 `clear` 精确展示了条件 `outcomes`、零 `AllocErr` 错误行与两种 `kill` 粒度的配合：

```flurry
impl Vec<T, .A = A, .allocator = allocator>
where
    T,
    .A: Type = std.mem.DefaultAllocator,
    requires A :- std.mem.Allocator,
    quote .allocator: lift *A = std.mem.DefaultAllocator.default,
{
    pub fn push(*self, value: T) -> !std.mem.DecideAllocErr(allocator) void
    where
        outcomes
            case:within_cap self.length() < self.capacity() =>
                modify(self) and write(self.at_view(self.length())),
            case:need_realloc else =>
                modify(self) and kill(self.buffer()),
        ensures:len_inc self.length() == self.length()'old + 1
    {
        ...
    }

    pub fn clear(*self)
    where
        outcomes modify(self) and kill(self.sub_view(0, self.length())),
        ensures:empty self.length() == 0
    {
        ...
    }
}
```

**逐点解析与调用侧效果对比**：

1. **描述符 vs 方法调用的正交写法**：`modify(self)` 停在最浅层指代 `Vec` 头部描述符本身（`ptr` / `len` / `cap`）；而 `self.length()`、`self.capacity()`、`self.buffer()`、`self.at_view(...)` 与 `self.sub_view(...)` 则沿常规方法接收者适配自动解引用到 `Vec`。
2. **`push` 的两种精确命运**：
   - 当调用方在入口快照 $\sigma_0$ 上能够证明 `v.length() < v.capacity()` 时，仅激活 `case:within_cap` 分支：仅写入尾部新槽位 `at_view(length)`，**不 `kill(v.buffer())`**，因此指向已有元素 `0 .. length` 的既有视图在 `push` 之后**继续合法有效**；
   - 当入口无法证明容量充足时（包括已知满容或容量关系 `Unknown`），`case:need_realloc` 被纳入并集，`kill(v.buffer())` 使旧世代缓冲区及其所有元素子视图在 $G_D$ 中全部失效。
3. **`clear` 与 `push` 扩容的本质区别**：`clear` 仅终结已初始化元素区间 `sub_view(0, self.length())`（使指向元素的指针失效），而不终结 `self.buffer()` 堆分配本身；容器容量得以保留，后续在不超容的情况下重新 `push` 无需重分配。

### 5.5 清理效果属于函数行为

作用域退出时隐式执行的 `Drop` 析构代码是函数真实运行时行为的有机组成部分，绝不能在效果核验中被忽略：

```flurry
struct Trace {
    id: u32,
}

impl Drop for Trace {
    fn drop(*self) {
        println("drop {}", self.id.*);
    }
}

fn quiet_body() {
    let value = Trace { id: 7 };
}
```

尽管 `quiet_body` 函数体表面上没有任何显式函数调用，但在函数退出时会对局部变量 `value` 自动调用 `Trace.drop`，从而产生外部可见输出（`system()`）。如果分析器只扫描显式源码调用而遗漏自动清理计划，就会错误地将 `quiet_body` 判定为无外部副作用的函数。

```flurry
-- 拒绝：声称 pure fn 或空 outcomes，但退出时隐式调用 Trace.drop 触发 system()
pub pure fn bad_pure_with_trace_drop() {
    let value = Trace { id: 7 };
}
```

---

## 6. 与其他系统语言及后端表示的设计对比

在系统级编程语言与编译器基础设施中，不同体系针对内存安全性、别名控制与副作用描述选择了各自侧重的设计路径：

| 机制 / 语言 | 核心表达方式 | 覆盖维度与设计权衡 |
|---|---|---|
| **Flurry 内存效果与两张图** | `outcomes`（6 种原子效果）+ $G_R$/$G_D$ 两张图 + `requires`/`ensures` + `ghost` 能力格 | 在函数签名层以统一的组合式契约同时刻画足迹、生命周期终结、依赖传播、条件扩容与隐式析构，保留 `*T` 的顺序可变别名模型 |
| **Rust 引用与生命周期** | `&'a T` / `&'a mut T` 借用规则与区域生命周期 | 通过类型系统的独占可变／共享不可变规则保证内存安全，侧重借用期与别名互斥，不直接在普通函数签名中区分 `kill(buffer)` vs `kill(sub_view)` 或 `system()` 等六类效果 |
| **C `restrict` 与 `const`** | 指针限定符 | `restrict` 提供局部无别名承诺以辅助优化，`const` 提供局部只读约束，但二者不携带资源生命周期、释放或跨调用依赖图契约 |
| **C++ RAII 资源包装** | 构造／析构语义与智能指针 | 将资源释放绑定到对象作用域，但函数签名不显式表达“可能终结哪块子视图”或“调用后哪些外部指针仍有效” |
| **Zig 显式 `Allocator` 参数** | 按值／指针显式传入分配器 | 将动态分配能力显式暴露在接口签名中，但不通过静态资源图与依赖图约束批量复位与活跃容器之间的生命周期关系 |
| **LLVM 函数属性** | `memory(...)`、`readonly`、`writeonly`、`argmemonly` 等 IR 属性 | 属于后端机器无关优化契约（见 [LLVM 函数属性](https://llvm.org/docs/LangRef.html#function-attributes)），面向别名分析与指令重排，**不能仅凭名称相似就与 Flurry 源语言内存效果直接互换**（例如源语言的 `kill`、`connect`、`LayoutStable` 与 `Drop` 清理契约在 LLVM 属性中并无一一对应物） |

---

## 7. 运行时实现设计引导

Flurry 的内存效果与两张图验证模型以**零额外运行期开销**为默认实现原则，同时对动态边界与可观察语义提出明确约束：

1. **静态已证即零开销直行**：内存效果描述属于静态规格与验证契约，**绝不要求**在运行时为每一次 `read`、`write`、`move` 或 `connect` 写入日志、维护影子表或执行动态标签检查。凡是在编译期已静态验证通过的访问，在生成机器码时直接执行对应的底层内存读写指令。
2. **动态条件由显式检查或协议承担**：只有当某些前提在编译期无法静态证明（如 `assumes` 受检断言、运行时边界检查或动态并发协议）时，才在对应位置保留具体、局部化的运行时检查，且检查通过后将所得事实反馈给后续静态证明。
3. **按实际出口交付后置状态**：受检调用在验证并满足全部入口前置依据后执行；返回时严格按实际发生的退出通道（正常返回、错误返回 `!E`、无结果 `?T` 或效应跳出）交付相应的后置状态与剩余资源清理义务。
4. **禁止错误消除外部与分配器副作用**：后端优化器不得因为某个调用没有最终返回值、返回值被通配丢弃，或者操作发生在私有实现内部，就擅自删除具有 `system()` 外部可观察效果或分配器状态变更的动作。所有后端优化均须在完整内存效果与纯度等级（见[运行时纯度](./runtime-purity.md)）所允许的边界之内进行。

---

## 8. 编译器实现引导（HO-DOSL 两张图抽象与符号化边界）

### 8.1 两张图流敏感状态转移与跨函数摘要

编译器在单个函数的控制流图（CFG）上执行**前向流敏感抽象解释**，在每个程序点维护三元抽象状态 $\Sigma = (G_R,\ G_D,\ \mathcal{F})$。跨越函数调用边界时，分析器**仅实例化被调函数的契约摘要，绝不递归内联展开函数体**，以此保证模块级增量编译性能与递归函数可终止性：

```text
G_R (资源图) = 节点(id, kind, gen, Singleton | Summary, Alive | Dead)
             + contains 层级边
             + owns 所有权边
             + 槽位初始化状态 (Init | Uninit | Moved | Partial)

G_D (依赖图) = holder -> Set<(MemoryView, Alive | LayoutStable, provenance)>
             + 按目标根节点建立的反向索引 (用于 O(受影响边数) 精准失效)

F   (事实库) = 当前路径上的符号标量关系、区间端点关系与带版本号的内存观察

Contract     = (入口要求 requires, 条件足迹上界 outcomes,
                各出口状态关系 ensures, 结果依赖, 剩余清理责任)
```

单函数分析沿以下五个阶段顺序执行：

#### 阶段 1：逐语句前提检查（严格三值判定）

在执行每条语句或子表达式的抽象转移前，先核验其所需前提（存活、已初始化、可写权限、对齐下界、区间边界或分离性），判定结果严格区分为 `True`（已证成立）、`False`（已证违约）与 `Unknown`（证据不足或超预算）。

#### 阶段 2：G_R 与 G_D 同步状态转移

按操作种类在两张图与事实库 $\mathcal{F}$ 上同步更新状态：

| 操作 | 资源图 $G_R$ 与事实库 $\mathcal{F}$ 更新 | 依赖图 $G_D$ 更新与诊断策略 |
|---|---|---|
| `read(V)` | 核验 $V$ 存活与初始化状态；若可建立版本化标量观察，则写入 $\mathcal{F}$ | 核验访问路径在 $G_D$ 中的全部依赖边均为有效 |
| `write(V)` | 先按资源规则清理被覆盖槽位的旧值；若目标为 `Singleton` 节点则执行**强更新（strong update）**，若为 `Summary` 或可能别名节点则执行**弱更新（weak update）** | 查反向索引，撤销与 $V$ 重叠区域的旧内容观察事实；若覆写的是外层 `enum`/变体槽位，同时失效全部依赖其内部载荷的 `LayoutStable` 视图 |
| `move(src -> dst)` | 转移 `owns` 归属边并将源槽位标记为已移出，**绝不 `kill` 所拥有的底层堆资源** | 将源值携带的依赖边整体迁移到目标 `dst` |
| `kill(V)` | 终结目标资源节点及其整棵 `contains` 子树的当前世代（`Alive -> Dead`） | 标记指向该节点及子树的边已失效，并保留 `provenance` 因果记录；**延迟到后续实际使用或逃逸检查点**再输出聚焦的短因果诊断链（避免对从未再使用的过期局部指针产生噪声告警） |
| `connect(src, dst)` | 不变更 `owns` 所有权与节点存活态 | 在 $G_D$ 中为 `dst` 注入或传播指向 `src` 解析后目标的依赖边 |

#### 阶段 3：控制流合流（May / Must 精确格运算）

当多条控制流分支在合流点汇合时，三元抽象状态按以下固定方向合并：

| 状态分量 | 合流运算方向 | 工程含义 |
|---|---|---|
| 已发生的效果足迹 | **并集（May）** | 只要任一分支可能产生读写／终结／系统作用，合流后必须计入总足迹 |
| $G_D$ 依赖边集合 | **并集（May）** | 指针或聚合可能指向任一分支的来源目标，后续必须保证所有候选均受检查 |
| 节点存活与槽位初始化 | **交集（Must）** | 只有所有分支都确保节点存活且槽位已初始化，合流后才可无条件使用 |
| `ghost` 能力与事实库 $\mathcal{F}$ | **交集（Must）** | 只有所有分支共同成立的权限下界、对齐下界与数值关系才可继续保留 |

#### 阶段 4：全出口逆序清理与逃逸核验

在函数的每一个出口——包括正常返回、错误传播（`!`）、提前 `return` 与效应跳出——按作用域逆序展开全部剩余存活局部资源的 `Drop` 清理；随后检查：

- 返回值在 $G_D$ 中的全部依赖目标仍为 `Alive`（且满足返回限定）；
- 写入外部存储（如通过指针参数或 `.external`）的所有值其依赖目标均未指向即将销毁的当前帧局部存储；
- 逃逸闭包环境中捕获的所有指针及嵌套视图其依赖目标均仍为 `Alive`。

#### 阶段 5：局部隐藏、摘要产出与边界上界核验

在出口检查通过后，隐藏所有已静态证明不逃逸出当前调用帧的私有局部节点及其内部访问，产出简洁的跨函数调用摘要 `Contract`。若当前函数带有显式 `outcomes` 子句或处于公开接口边界（`pub fn` / `case def` / `trait`），则对产出的摘要执行严格的上界包含核验。

#### 两张图流敏感转移分步示例

下面以一段混合标量覆写、枚举载荷借出、分支合流与局部退出的函数片段为例，展示 $\Sigma = (G_R, G_D, \mathcal{F})$ 在逐语句执行中的完整状态演化：

```flurry
enum Payload {
    num(i32),
    flag(bool),
}

fn trace_two_graphs(out: *i32, cond: bool) -> i32
where
    requires:out_cap out.ghost.mutability == .writable and out.ghost.alignment >= 4,
    outcomes write(out)
{
    var x: i32 = 10;                -- (1)
    let px: *i32 = x.ref;           -- (2)
    x = 20;                         -- (3)
    var p = Payload.num(px.*);      -- (4)
    if cond {                       -- (5)
        out.* = x;                  -- (6a)
    } else {
        out.* = 0;                  -- (6b)
    }                               -- (7)
    p = Payload.flag(true);         -- (8)
    px.*                            -- (9)
}                                   -- (10)
```

| 程序点 | 资源图 $G_R$ 变化 | 依赖图 $G_D$ 变化 | 事实库 $\mathcal{F}$ 与检验结论 |
|---|---|---|---|
| **(1) `var x = 10`** | 新建局部节点 $n_x$（`Singleton, Alive, Init`） | 无新依赖边 | 记录 `x == 10`；局部槽可写且按目标布局对齐 |
| **(2) `let px = x.ref`** | 新建局部指针槽 $n_{px}$（`Init`） | 注入边 `px -> (n_x, Alive, L2)` | `px.ghost.mutability == .writable` |
| **(3) `x = 20`** | 对 $n_x$ 执行强更新，槽位保持 `Alive`（不 `kill`） | `px -> (n_x, Alive)` 依然有效（非 `LayoutStable` 载荷） | 撤销旧内容事实 `x == 10`，建立 `x == 20` |
| **(4) `var p = Payload.num(px.*)`** | 核验 `px` 有效后读取 $n_x$；新建枚举节点 $n_p$（标签 `.num`） | 无失效 | `p` 处于确定标签 `.num`，内部载荷值 `== 20` |
| **(6a)/(6b) `out.* = ...`** | 核验 `out` 满足 `.writable` 与对齐；弱／强更新外部目标 | 撤销外部别名相关旧内容观察 | 6a 记录 `out.* == 20`，6b 记录 `out.* == 0` |
| **(7) `if` 合流点** | $n_x, n_{px}, n_p$ 交集均为 `Alive, Init` | 效果足迹并集含 `write(out)`；$G_D$ 边取并集 | $\mathcal{F}$ 求交：`out.*` 范围合流为 `[0, 20]`，`x == 20` 保留 |
| **(8) `p = Payload.flag(true)`** | 覆写外层枚举节点 $n_p$（先清理旧 `.num` 载荷，再写入 `.flag`） | 若此前存在指向 `.num` 载荷的 `LayoutStable` 指针，此处立即通过反向索引全部失效 | `p` 确定标签切换为 `.flag` |
| **(9) `px.*`** | 核验 $n_x$ 为 `Alive, Init` | 核验 `px -> (n_x, Alive)` 有效 | 返回标量值 `20`（不携带局部指针依赖） |
| **(10) 出口清理与隐藏** | 逆序清理 $n_p, n_{px}, n_x$；局部节点变为 `Dead` | 检查返回值（纯标量）与写入 `out` 的值无指向局部节点的 $G_D$ 边 | 隐藏私有节点 $n_x, n_{px}, n_p$；产出摘要仅含 `write(out)`，满足签名上界 |

### 8.2 符号化分析的五条硬边界

为了确保 HO-DOSL 验证器在大规模工程中始终具备**可预测的编译耗时**、**稳定的收敛性**以及**清晰可复现的错误诊断**，符号化推理严格遵守以下五条硬边界：

| 边界编号 | 边界名称 | 硬规则描述 | 目的与防退化保证 |
|---|---|---|---|
| **边界 1** | **封装展开边界** | `spec fn` 仅在私有字段可见的当前模块内展开为底层的物理 `'cell`/`'refcell` 路径；一旦跨越私有封装边界或泛型 `trait` 接口边界，必须停留在抽象符号视图层面，仅凭公开接口或自动导出的 `lemma` 进行推理 | 防止内部表示泄漏破坏封装稳定性（SemVer）并避免跨模块视图爆炸 |
| **边界 2** | **值符号化边界** | 仅将整数／布尔 SSA 快照、数组／切片区间端点以及带版本号的纯 `spec fn` 观察纳入事实库 $\mathcal{F}$；浮点算术、外部 I/O 返回值、无契约 FFI 调用结果以及未展开递归结果直接抽象为顶元素 `⊤`（未知） | 避免将不可判定或高昂的非线性／浮点求解引入前端常规验证路径 |
| **边界 3** | **循环有限抽象** | 循环体内静态分配点采用 **1-step recency abstraction**（拆分为“本次迭代 `Singleton`”与“历史迭代 `Summary`”两类节点），杜绝循环展开产生无限节点；计数循环自动提取单调区间关系，一般循环采用有界轮次 widening，超限时保守扩大状态 | 保证任意循环在常数轮次内必然收敛，同时保留“当前迭代最新分配对象”的强更新精度 |
| **边界 4** | **别名不指数分拆** | 面对 $k$ 个指针参数时，**绝不枚举 $2^{k^2}$ 种可能的别名等价类组合**；未证明分离的两个指针默认按“可能重叠”保守处理，仅在当前步骤确实需要分离性前提时按需查询 `separated(V1, V2)` | 彻底消除多指针函数上的路径组合爆炸 |
| **边界 5** | **严格三值语义** | 验证器严格区分证伪（`False`）与超能力／超预算（`Unknown`）；**`Unknown` 绝不静默当真**——在普通检查点报告精确的残余义务，在 `assumes` 处按规则衔接合法的 runtime checker | 守住绝对健全性底线，同时通过渐进式受检 `assumes` 保持工程可用性 |

#### 循环 1-step Recency Abstraction 与严格三值判定示意

在循环验证中，若不对动态分配点做有限抽象，循环体每迭代一次都会生成新的资源节点导致抽象解释不终止；若直接把所有迭代的分配合并成单一 `Summary` 节点，又会失去对当前迭代刚构造对象做强更新的能力。**1-step recency abstraction** 通过两节点切分精确平衡终止性与精度：

| 抽象节点角色 | 在 $G_R$ 中的基数标记 | 更新规则 | 迭代推进动作 |
|---|---|---|---|
| **当前迭代最新实例** | `Singleton`（精确代表单一物理实例） | 允许**强更新（strong update）**——初始化、字段写入与标签切换均精确覆盖旧事实 | 进入下一轮迭代前，将上一轮的 `Singleton` 节点折叠并入对应的 `Summary` 节点 |
| **历史迭代合并实例** | `Summary`（代表 0 个或多个历史实例） | 仅允许**弱更新（weak update）**——写入保留新旧可能值的并集，不覆盖其他历史实例的事实 | 持续吸纳被折叠的历史节点，保证单个分配点最多维护 2 个抽象节点，循环必在常数轮次收敛 |

同样，在三值语义下，编译器对每一条前提或属性查询严格区分三种诊断处置：

| 三值判定结果 | 含义 | 普通检查点处置 | 受检 `assumes` 处处置 |
|---|---|---|---|
| **`True`** | 已有静态证明确保前提在所有可达路径上成立 | 静态放行，零运行时开销 | 可静态消去冗余检查 |
| **`False`** | 已有反例或冲突事实证明前提必然违约 | 直接报静态编译错误并附短因果链 | 直接报静态不可达／必然违约诊断 |
| **`Unknown`** | 超出五条硬边界或缺少必要入口前提／预算耗尽 | **绝不当真**：拒绝并输出精确残余义务（如缺失的 `requires:label` 或分离性约束） | 保留对应的运行时动态检查，检查通过后将所得事实注入后续路径的 $\mathcal{F}$ |

---

## 9. 当前编译器实现接线记录与阶段性边界

本节系统记录 `luna` 当前前端、资源层、清理调度与程序验证层中已经接通的内存摘要与来源追踪规则，以及明确的阶段性实现边界。这些记录用于精确界定“哪些验证路径已经落地、哪些限制属于待完善的实现边界而非语言禁令”。

### 9.1 局部存储根、参数指向根与默认实参环境

#### 1. 两类根的身份隔离与调用契约重定位

局部存储的位置身份（当前调用帧内的局部变量槽）与形参指针所指向的位置身份（调用方传入的外部存储）必须在抽象状态中**严格分开**：

- 当函数将局部变量或其字段的地址传递给辅助函数时，辅助函数摘要中的读写契约必须重定位到调用方的**实际局部位置**上逐项核验；
- 只有在函数出口生成跨调用边界摘要时，才可以隐藏已经静态确认不逃逸的私有局部存储访问；
- 绝不允许把局部变量编号混同为参数编号，也绝不能因为外部摘要没有暴露某次私有局部写入，就跳过所有者可用性、初始化状态或析构检查。

```flurry
fn flip(pointer: *bool) -> bool {
    pointer.* = not pointer.*;
    pointer.*
}

fn local_result() -> bool {
    let value = false;
    flip(value.ref)
}
```

上例中，`flip` 摘要里的指针读写在调用点精准落到 `local_result` 的局部变量 `value` 上；由于 `local_result` 仅返回标量布尔值 `bool`，它在生成自身对外摘要时不需要向调用者暴露 `value` 的栈位置。相反，如果函数试图返回 `value.ref`，检查器必须在出口处拒绝这一悬垂局部来源——即使中间经过一个原样返回实参的辅助函数（如 `id(value.ref)`），也不能消除这项逃逸限制：

```flurry
fn pass_through(p: *bool) -> *bool { p }

-- 拒绝：经辅助函数转发仍保留指向局部变量 value 的来源，禁止逃逸返回
fn bad_escape_local() -> *bool {
    let value = false;
    pass_through(value.ref)
}
```

**当前阶段边界**：当前实现已完整区分局部存储根与参数指向根，支持无指针的拥有型局部存储及其字段取址、调用契约重定位，以及发布指针结果时的局部来源拒绝。对于**局部指针槽的间接加载／写入**，需要额外的存储内容契约，基础摘要路径尚未完全覆盖（多层本地槽在验证层与特定子集中的扩展见 9.12 节）；需明确的是，这类阶段性实现限制**绝不等于语言禁止局部指针变量**。

#### 2. 默认实参环境切换与局部根布局独立保存

局部根的布局依据独立于当前表达式的名称绑定环境保存。当分析器求值函数的默认实参表达式时：

1. 名称查找环境切换到已经准备好的被调函数形参环境；
2. 但这些已准备好的形参携带的指针仍然可能指向**调用方的局部存储**，因此切换名称环境绝不能丢失调用方原有的局部根布局依据；
3. 保留布局依据也绝不能用来凭空恢复已经被移动（`move`）的资源；
4. 源代码中读取指针内容的默认表达式还必须独立通过 **P3 稳定性与有限完成检查**（见[运行时纯度](./runtime-purity.md)与[参数与默认值](../functions/parameters.md)）；
5. 当前支持分析器能够确认 `Copy` 的读取结果和受检字段投影，并逐个检查所调用的辅助函数；资源层则继续独立核验实际读取位置的有效性，**绝不以纯度结论代替内存安全依据**。

---

### 9.2 立即调用闭包、代码捕获与 Trait 关联类型摘要核验

#### 1. 立即调用闭包的双轨来源追踪与快照时机

立即调用的闭包可以同时携带**直接指针捕获**与**已知代码捕获**。内存分析严格按以下时序分别维护三类来源——指针来源、命名函数候选以及匿名闭包的捕获环境依据：

1. **先取捕获快照，再求普通实参**：在普通调用实参开始求值之前，先对闭包的捕获环境取得快照。因此，若后续实参或后续语句对原回调变量重新赋值，绝不会改写已经构造完毕的闭包环境快照；
2. **回调实参按各自求值点取证**：作为普通实参传入的回调函数在各自实参求值位置取得代码与环境依据；
3. **函数类型不等于代码身份**：拥有相同函数类型（如 `fn(i32) -> i32`）的不同值并不自动共享代码身份；缺失契约的未知回调在摘要中必须保持未知状态；
4. **摘要能力与纯度检查分离**：上述精确追踪属于内存摘要能力，**不会自动**使代码捕获通过独立的 P3 / P4 纯度检查。

#### 2. 立即调用闭包的返回结果规则

立即调用闭包可以返回不含指针的拥有型聚合，也可以返回带有已知代码依据的结果：

- 读取指针内容后构造结构体、元组或枚举并返回时，**不要求**将这些聚合结果强行变成 `Copy`；资源层依然按仿射规则完整跟踪其移动与析构；
- 返回代码值时同时保留**命名函数候选**与**匿名闭包环境**，使后续的字段函数调用和高阶传参可以继续沿着真实代码身份检查其内存行为；
- 支持的聚合布局同样可以携带指针结果，并按 9.4 节的结果字段契约保留来源；但直接或间接返回局部地址**绝不会**因经过闭包而合法化。

#### 3. Trait 方法摘要核验中的关联类型解析

当调用点需要核验已选择的 `trait` 方法摘要时，接口签名中的关联类型（`assoc`）可以在同一**不可变实现环境**中解析，再与具体 `impl` 的签名进行比较。该步骤遵循四项严格边界：

- 仅用于取得类型身份依据，**绝不展开 normal-form 头**；
- **绝不免除**本次调用的程序验证前提与实际内存访问检查；
- 关联类型查询使用**独立的预算份额**，其完成结果仅在当前这次摘要分析内复用；
- 按值参数内部携带的指针来源仍须额外经过跨调用映射和存活检查，绝不能借关联类型解析跳过这些检查。

---

### 9.3 泛型定义摘要与已完成值参数分支裁切

#### 1. 泛型定义直接摘要与依赖值参数

当编译器直接从泛型定义生成内存摘要时，类型参数与值参数严格按各自声明的种类（kind）分别替换，完整支持如 `T, tag: T` 这样的依赖输入：

- 方法签名、函数体内部类型、闭包捕获环境以及回调候选共享同一组替换后的参数身份；
- 不同的值实参对应不同的具体实例（不能混用摘要）；
- 读取已确定的编译期标量值参数本身**不产生**运行时内存访问；但方法体内对指针的读取、写入与返回指针来源继续完整进入摘要。

```flurry
struct Cell where T, tag: T {
    value: T,
}

impl Cell<T, tag> where T, tag: T {
    fn view(*self) -> *T {
        let pass = |pointer: *T| pointer;
        pass(self.*.value.ref)
    }
}
```

在 `Cell.view` 中，返回指针依然精确指向接收者的 `value` 字段。经过局部闭包 `pass` 转发不会延长接收者的存活期；任何已知回调也必须与参数替换后的实际签名严格一致，不能仅因代码身份已知就忽略类型不匹配。此外，这里不把值参数相关的程序命题交给 PTC——程序内存关系始终留在程序验证层处理。

#### 2. 已完成 `bool` 值参数与嵌套记录字段的分支裁切

当泛型参数或嵌套记录值参数在当前实例中已经完成求值时，摘要分析可以利用确定的布尔结果裁切不可达分支：

| 条件来源 | 摘要行为 | 硬边界与预算约束 |
|---|---|---|
| **已完成的 `bool` 值参数** | 直接决定 `if` 与布尔短路（`and`/`or`）分支；摘要仅保留实际可达分支的指针来源与内存访问 | 不执行运行时函数调用，不展开 normal-form 头 |
| **嵌套记录值参数中的 `bool` 字段**（如 `mode.enabled and not mode.nested.ready`） | 同样可用于静态裁切分支；纯编译期记录不引入运行时存储来源 | 投影之前必须先检查**整个记录**的字段名、结构与各字段声明域，**绝不能用一个合法字段掩盖同一记录中其他字段的错误**；记录中若含指针或代码值仍需各自来源契约 |
| **普通 runtime 条件** | 合并所有可能分支的来源与访问 | — |
| **替换／域检查／投影预算耗尽** | 回退为未决保守合并 | **预算耗尽绝不能当作分支已确定的依据** |

---

### 9.4 按值聚合的 `input-fields` 路径、分支合并与聚合返回值

#### 1. 区分“按值形参内的指针字段”与“沿指针访问的目标字段”

摘要生成端必须严格区分两种截然不同的内存路径：

- **形参聚合内保存的指针字段**：先从按值传入的聚合槽位中取出指针字段值，再解引用该指针；
- **沿指针参数访问的目标字段**：先解引用指针参数，再按字段偏移访问目标结构体内的字段。

```flurry
struct Link {
    target: *bool,
}

fn read(link: Link) -> bool {
    let saved = link;
    saved.target.*
}
```

在 `read` 中，读取的目标是形参 `link` 的 `target` 字段里保存的指针所指向的 `bool`，**绝不能**误解释成“对 `link` 参数本身取址后再偏移访问字段”。为了精确表达这一语义，摘要保留独立的 **`input-fields`** 路径结构：

- **支持范围**：完整覆盖嵌套字段、局部绑定（如 `let saved = link`）、整体赋值（赋值会直接替换旧来源）以及控制流分支来源合并（任一路径缺失依据时合并结果保持未知）；
- **跨调用组合顺序**：摘要之间组合调用时，先沿 `input-fields` 从实参中选出保存的指针来源，**再**拼接被调函数在目标侧的字段路径；形参换位、嵌套字段投影和返回指针均严格保持这一顺序；默认实参使用已准备好的前序形参来源；
- **防错边界**：`input-fields` 字段路径绝不会被当作指针目标对象上的附加偏移量。

#### 2. `if` 与 `match` 聚合结果的字段指针来源合并

当 `if` 或 `match` 表达式产生一个含指针字段的聚合结果时：

1. 分析器先在每个分支各自的局部环境中取得结果聚合的字段来源快照；
2. 仅合并**能正常产生结果**的分支——已知失败的 guard 分支和提前 `return` 的分支不向该表达式的结果聚合贡献来源，但这些分支此前已经执行过的内存访问仍保留在函数总访问记录中；
3. 如果某条可正常返回结果的分支缺少对应字段的来源依据，合并后的该字段来源必须保持**未知**，绝不能直接沿用另一条分支的已知目标；
4. 嵌套结构体字段与 `newtype` 包装保持完全相同的路径映射；在分支内部先将指针装入聚合保存、随后再改绑原来的指针变量，不会改变已保存聚合字段的来源快照。

```flurry
fn read_selected(flag: bool, left: *bool, right: *bool) -> bool {
    let link = if flag {
        Link { target: left }
    } else {
        Link { target: right }
    };
    link.target.*
}
```

#### 3. 普通函数的聚合返回值与调用方重映射

普通函数返回含指针字段的聚合时，摘要按**结果字段路径**分别记录每个指针字段的来源：

```flurry
fn make_link(target: *bool) -> Link {
    Link { target: target }
}

fn forward_link(link: Link) -> Link {
    link
}

fn read_returned(target: *bool) -> bool {
    let link = forward_link(make_link(target));
    link.target.*
}
```

- `make_link` 的结果字段 `.target` 映射到第一个形参所指向的存储；
- `forward_link` 的结果字段 `.target` 映射到第一个形参的 `input-fields` 路径 `.target`；
- 调用方严格使用**已经求值完毕的实参来源**进行重映射，**绝不重新求值实参**；显式 `return`、条件返回、嵌套字段与 `newtype` 包装全部遵循同一规则；
- 返回携带局部变量地址的聚合依然是非法逃逸；来源未知的返回字段不能作为安全读取的依据。

#### 4. 高阶普通函数候选、临时被调值与默认聚合实参

当前执行接线对上述返回字段重映射覆盖了以下全部调用形态：

- 普通函数的直接调用；
- 局部函数值指向一个或多个已知普通函数的调用：多个候选分别提供返回契约，汇总来源后再映射到**同一组已求值实参**，且读取被调函数值本身仍遵守常规资源规则；
- 临时表达式产生的已知普通函数（包括条件选择 `if flag { f } else { g }` 与从临时结构体投影出的函数字段）：临时被调值的清理责任按[临时值与丢弃](./temporaries.md)规则保留到所属完整表达式结束；被调表达式与全部实参严格按通常求值顺序各求值一次；
- 默认实参也可以从已经准备好的前序参数构造含指针字段的聚合。

---

### 9.5 闭包捕获聚合、标量／数据字段替换与指针／回调改绑

#### 1. 闭包组装返回聚合与捕获含指针聚合

闭包既可以从显式指针参数组装返回聚合，也可以从直接捕获的指针或捕获的拥有型聚合字段组装返回聚合：

```flurry
fn link_from_closure(target: *bool) -> Link {
    let make = || Link { target: target };
    make()
}

fn captured_link(target: *bool) -> Link {
    let link = Link { target: target };
    let make = || Link { target: link.target };
    make()
}
```

其核心建模机制如下：

- **虚拟输入槽（Virtual Input Slots）**：闭包摘要使用虚拟输入槽来描述捕获指针及捕获聚合中的指针字段，调用方将返回结果字段精确映射回本次调用的显式实参与捕获来源快照；
- **多候选隔离映射**：当一个调用点可能调用多个闭包候选时，不同闭包候选的虚拟捕获槽必须**分别映射**，绝不能混为同一个来源；立即调用、保存后调用、显式返回及分支返回均严格维持该规则；
- **捕获与逃逸边界**：捕获聚合时按字段保存指针来源快照（嵌套字段与同一聚合中的已知函数字段分别保留依据）；返回 `link.target` 指向的是原有外部存储，不等于返回闭包环境自身的地址；但返回闭包体内的局部变量地址依然非法；
- **资源层职责不变**：内存摘要的虚拟输入槽纯粹服务于静态分析，不改变运行时捕获环境的传递方式；资源层继续承担捕获聚合的移动与析构责任。

#### 2. 捕获聚合中的标量字段更新与纯数据嵌套字段整体替换

当闭包捕获一个同时包含指针字段与数据字段的聚合时，更新基础标量字段或整体替换不含指针与代码的已知布局数据字段，**无需**为相邻指针字段重新声明来源：

```flurry
struct Cursor {
    target: *bool,
    flipped: bool,
}

fn toggle_twice(target: *bool) -> bool {
    var cursor = Cursor { target: target, flipped: false };
    let action = || {
        cursor.flipped = not cursor.flipped;
        cursor.target.* = cursor.flipped;
        cursor.flipped
    };
    let first = action();
    let second = action();
    first and not second
}
```

第二次调用使用更新后的标量状态 `flipped`；`cursor.target` 保留构造时的指针来源，且每次解引用都核验目标存活。如果标量状态在函数体内决定了返回哪一个指针，摘要会保守保留**所有可能分支的来源**，绝不把第一次调用时的标量值固化成后续所有调用的前提。此外，捕获的拥有型值一旦被消费，后续调用不能恢复其可用性。

同样规则适用于将标量包装为独立结构体（或其他纯数据布局）后进行整体替换：

```flurry
struct ToggleState {
    flipped: bool,
}

struct CursorState {
    target: *bool,
    state: ToggleState,
}

fn replace_state(target: *bool) -> bool {
    var cursor = CursorState {
        target: target,
        state: ToggleState { flipped: false },
    };
    let action = || {
        cursor.state = ToggleState { flipped: not cursor.state.flipped };
        cursor.target.* = cursor.state.flipped;
        cursor.state.flipped
    };
    action()
}
```

**递归布局核验与资源边界**：上述“纯数据替换”允许条件会**递归检查数据布局**，包括 `newtype` 的底层表示和 `enum` 的所有变体载荷；藏在任何包装或嵌套字段中的指针或代码值都绝不会被当作普通数据放行。旧字段值的析构、新值的移动以及后续调用的可用性依然由资源层独立检查，这项布局依据**绝不授予 `Copy` 权限**。

#### 3. 捕获指针、聚合与回调字段的改绑与整体替换

当前实现已经支持以下闭包捕获更新路径，并明确划定尚待扩展的边界：

- **已支持的捕获更新**：
  1. 直接捕获的指针改绑（`current = second`）以及捕获聚合中的指针字段改绑；
  2. 整体替换指针字段布局已知的结构体、元组及其 `newtype` 包装（替换后的新字段来源进入下一次调用的环境状态；被替换旧值的析构严格使用**旧来源**，新值的后续访问与析构严格使用**新来源**）；
  3. 代码字段替换为固定定义函数或满足捕获约束的匿名代码（可复用摘要将所有可达回调身份纳入不动点推导）；
  4. 局部闭包的直接回调捕获及聚合代码字段接收本次调用实参提供的已知代码身份，在正常返回后按**闭包实例**分别更新；
  5. 带枚举分支的代码捕获连同分支缺席信息逐次传递；枚举指针捕获的载荷切换同步更新下一次调用的标签与来源，且正常返回、失败退出和效应退出各自保留独立标签快照。
- **仍被拒绝或待扩展的边界**：
  - 未知代码身份与缺少可导出借用契约的回调环境仍被拒绝；
  - 返回闭包等跨调用边界的代码依据继续需要可复用身份约束；
  - 取得捕获槽自身的地址，以及指向闭包自有存储的返回依赖，仍需环境写回与存储契约支持；
  - 携带这些借用来源的闭包跨函数作为代码实参或结果传递仍需扩展可复用环境契约，局部调用的来源快照不能直接充当可导出代码依据。

---

### 9.6 闭包三类退出状态转换、`input-pointer-exits` 与 `input-code-exits`

#### 1. 三类退出的资源报告与 S-expression Dump 对齐

当闭包执行结束时，可能通过三种不同通道离开：**正常返回**、**拒绝退出（错误／失败）**以及**效应退出**。资源报告对这三类退出**分别记录**仍可能可用的捕获指针槽及其目标集合，并与各自的退出状态逐项对齐：

- **已完全消费的捕获槽**：不再输出来源记录，旧来源从环境状态中清除；
- **仅在部分路径保留的捕获槽**：仍携带供条件清理使用的来源，但绝不能据此无条件读取或再次移动；
- **缺失槽记录的含义**：缺少某个槽的来源记录不代表该槽一定不含指针，仍须结合类型布局与可用性检查共同判断；
- **三类退出严禁混用**：退出重映射时，资源层把调用内部的借用位置映射回实参及捕获环境，核验指针槽与目标类型，再恢复调用方来源记录。它仅合并仍持有该槽的路径；来源缺失保持未知；**调用局部存储绝不能写回为外部捕获的目标**；恢复来源不会使已失效的目标重新存活。S-expression dump 分别输出三类快照，**绝不允许用正常返回的来源替代拒绝退出或效应退出的来源**。

#### 2. `input-pointer-exits` 与 `input-code-exits` 摘要记录

为了驱动局部闭包多次调用之间的状态转换与循环收敛，闭包内存摘要新增了两类正常完成退出记录：

| Dump 标识 | 记录内容与字段 | 合并与安全约束 |
|---|---|---|
| `input-pointer-exits` | 正常完成时各形参指针槽的最终来源：`(形参编号, 输入字段路径, 目标集合)`；转换后的聚合捕获保留原有输入字段路径 | 合并显式 `return` 与隐式尾部完成；任一返回路径来源未知则整体未知；调用局部地址绝不导出内部位置身份；**不能解释为对普通按值实参的写入**，仅用于已转为隐式输入的捕获槽状态转换 |
| `input-code-exits` | 正常完成时各代码形参槽的最终身份：区分**具名代码**、**保留环境定义的匿名代码**与**未知身份** | 合并显式 `return` 与尾部完成的所有可达身份；任一路径未知则结果未知；缺少可导出借用环境契约的匿名代码绝不能丢弃指针依赖后冒充普通代码；无正常返回时不产生该记录 |

**实例化与循环收敛**：局部调用利用这两份退出记录为更新后的捕获状态建立**独立的闭包实例状态**，绝不原地改写其他闭包实例的快照；当循环中出现相同环境状态时可直接复用并参与合并，从而保证循环分析收敛。该机制同样**不授予闭包 `Copy` 权限**，普通按值代码实参依然只是 callee 的局部槽。

#### 3. 捕获改绑、聚合替换与动态回调安装示例

**示例 A：直接捕获指针改绑**（第一次读 `first`，第二次读 `second`）

```flurry
fn read_then_switch(first: *bool, second: *bool) -> bool {
    var current = first;
    let action = || {
        let seen = current.*;
        current = second;
        seen
    };
    action();
    action()
}
```

**示例 B：捕获聚合整体替换**

```flurry
fn replace_link(first: *bool, second: *bool) -> bool {
    var link = Link { target: first };
    let action = || {
        let seen = link.target.*;
        link = Link { target: second };
        seen
    };
    action();
    action()
}
```

如果 `Link` 实现了 `Drop`，每次赋值都严格先完成右侧求值，再按资源规则用**旧来源**析构被替换的旧值；闭包退出作用域时再清理最终保留的捕获值。

**示例 C：同一捕获聚合同时保存指针与回调**

```flurry
struct ActionCursor {
    target: *bool,
    action: fn(*bool) -> bool,
}

fn read_flag(target: *bool) -> bool { target.* }
fn set_flag(target: *bool) -> bool { target.* = true; true }

fn switch_action(target: *bool) -> bool {
    var cursor = ActionCursor { target: target, action: read_flag };
    let action = || {
        let seen = cursor.action(cursor.target);
        cursor.action = set_flag;
        seen
    };
    action();
    action()
}
```

第二次调用实际执行 `set_flag`。因此，可复用内存摘要必须同时覆盖可能的读取与写入，绝不能因为初始回调是只读的就把整个闭包误判为只读。指针字段的来源恢复与回调身份推导分别独立进行，在调用点共同决定最终访问义务。

替换值也可以来自同一捕获环境中的另一个已知回调槽（例如 `cursor.action = cursor.next` 或在多个槽之间条件选择），分析器将各槽可达代码身份共同纳入不动点；匿名回调仍须满足其捕获环境的布局约束。从 `next` 取出回调遵守正常的移动与复制规则——若需反复读取 `next`，必须具备相应的 `Copy` 许可，**代码身份可推导本身绝不构成复制许可**。

**示例 D：按次序通过调用实参安装新回调（聚合字段与直接捕获）**

```flurry
fn install_action(target: *bool) -> bool {
    var cursor = ActionCursor { target: target, action: read_flag };
    let step = |next: fn(*bool) -> bool| {
        let seen = cursor.action(cursor.target);
        cursor.action = next;
        seen
    };
    step(set_flag);
    step(read_flag)
}

fn switch_direct(target: *bool) -> bool {
    var current = read_flag;
    let step = |next: fn(*bool) -> bool| {
        let seen = current(target);
        current = next;
        seen
    };
    step(set_flag);
    step(read_flag)
}
```

第一次调用 `step(set_flag)` 只执行当前已安装的 `read_flag`——**安装 `set_flag` 不等于执行它**；直到第二次调用才执行 `set_flag` 的写入并换回 `read_flag`。摘要严格按此调用次序传递回调状态，既不把未来写入提前算到安装调用上，也不污染其他闭包实例。通过未知高阶接口传入的回调仍需显式身份或行为契约，不能仅凭函数类型建立访问义务。

#### 4. 枚举回调分支缺席传播、内部编号与改绑边界

- **枚举回调分支缺席与嵌套传播**：枚举中的回调字段保留分支限定路径。当某分支的代码候选集明确为空时，代表**该分支逻辑缺席**，绝不能与“回调身份未知”混为一谈。返回闭包的资源依据会将分支缺席恢复为条件标签约束；在嵌套枚举中，若所有内层标签均被排除，缺席约束继续向外层传播，且不可达子路径约束随之清理。因此，在工厂中先调用一次闭包切换分支后再返回，既不会错误恢复到调用前的旧分支，也不会漏掉实际后续目标的存活检查。
- **捕获槽内部编号稳定性**：直接回调捕获与独立指针捕获各自独立恢复状态。实现上保留指针捕获的输入槽编号，将额外的代码捕获排在其后；内部槽位编号排布绝不改变程序源码规定的实参求值顺序与资源交付顺序。
- **改绑后的存活核验边界**：改绑后的实际访问检查新目标存活，旧目标不再因 `current` 的历史来源而被保留为必需目标；若闭包把调用局部地址留在捕获槽中，后续调用绝不能将其当作有效外部目标读取；指针实参按普通规则求值，改绑捕获槽绝不会反向改写调用者手中的原指针变量。

---

### 9.7 默认实参聚合、结构体解构、清理计划与隐式 `Drop` 摘要回写

#### 1. 默认实参聚合的来源映射与求值次序

默认实参构造聚合时，字段来源在独立的默认值求值环境中推导，随后映射回调用方已经求值完毕的实参：

```flurry
fn read_default(
    target: *bool,
    .link: Link = do { Link { target: target } },
    .pointer: *bool = link.target,
) -> bool {
    pointer.*
}
```

- 后续默认参数（`.pointer`）可以直接引用前序默认聚合（`.link`）的字段并继承其精确来源；
- 严格遵循“显式实参先按调用顺序全部求值完毕，再按声明顺序依次求值默认值”的次序；后续显式实参改绑调用方指针变量不会覆盖已准备实参保存的来源；
- 若后续实参移动或失效了指针指向的对象，默认值**绝不能**凭借自己独立的借用环境掩盖调用方对象已经失效的事实；
- 返回成功同样不会解除结果字段的指针依赖：结果保存到局部变量后，若源对象随后被移动，后续通过该字段读取——或即便只有析构方法访问该目标——都必须在准备执行或清理点处依据当时状态拒绝，不能只在返回发生那一刻检查一次。

#### 2. 拥有型结构体解构与模式绑定传播

拥有型结构体的解构（无论是 `let` 绑定还是 `match` 匹配）均完整传递字段中保存的指针来源：

```flurry
fn read_bound(link: Link) -> bool {
    let { target } = link;
    target.*
}

fn read_matched(link: Link) -> bool {
    link match {
        { target } => target.*,
    }
}
```

- 上述两例的读取来源均为形参 `link` 的 `target` 字段；
- 嵌套解构逐层投影来源路径；整值绑定保留完整的字段来源映射；
- `or` 模式把不同分支的绑定重映射到共同变量名时，同步合并对应的指针来源集合；
- 计算模式产生的新指针使用**计算结果自身**的来源，绝不能借用被匹配目标的来源；
- 以上传播只提供指针来源依据，值是否允许复制、移动以及匹配失败后的资源状态依然由资源检查层独立裁决。

#### 3. 资源调用分析、清理调度与隐式 `Drop` 回写摘要

资源调用分析在每个实参求值点保存聚合字段中指针的实际来源，并将被调摘要中的符号来源映射到这些位置。调用分派仅检查在当前运行时作用域内实际求值的子表达式（包括结构体构造和块内取址），尚未执行的闭包主体不计入本次实参求值行为。

在清理调度阶段，编译器显式记录字段指针的借用前提（形参槽、拥有型字段路径、指向类型），生成清理计划前先核验内存摘要再核对前提一致性（普通函数与带具体回调上下文的函数分别核验；入口函数不会仅因参数类型含指针就自动获得借用前提）。

尤其关键的是，**隐式析构可以通过保存的指针访问甚至改写调用方存储**，因此绝不能只凭函数体内的显式赋值来判断调用效果：

```flurry
struct Watch {
    target: *bool,
}

impl Drop for Watch {
    fn drop(*self) {
        self.target.*.* = true;
    }
}

fn mark_on_exit(p: *bool) {
    let watch = Watch { target: p };
}
```

虽然 `mark_on_exit` 的函数体没有出现任何显式写入，但退出时 `watch` 的隐式 `Drop` 会写入 `p` 所指向的存储。编译器在生成执行清理计划时执行以下闭环回写：

1. 资源报告保留借用位置对应的形参、输入字段路径和间接加载路径；
2. 将已取得的析构访问映射回这些来源后，按**完整函数实例身份**回写加入该函数的内存摘要；
3. 一旦某个函数的访问集合因清理回写而增长，**必须重做所有调用方的检查**，绝不允许发布依赖旧摘要的清理计划；
4. 普通具名调用与具名高阶调用上下文共同参与该过程，中间转发函数绝不能省略这一隐式写入。

**当前接线边界与保守失效标记**：

- 目前该清理回写接线发生在执行清理计划生成阶段，尚不能替代所有编译阶段的完整内存契约；
- 闭包调用已开始将实际执行的清理访问映射回捕获值或实参位置并纳入外层报告；保存后调用的局部闭包使用构造时来源快照（别名与分支选择保留各自快照，不同候选分开映射）；
- Handler 捕获指针改绑与跨作用域清理来源仍需继续完善；
- 在尚未取得完整清理信息之前，标量范围分析对可能运行用户自定义清理的调用启用独立的**保守失效标记**（独立于契约拒绝标记，并沿普通调用与默认实参传播），禁止仅凭显式摘要无写入就保留旧内存事实；调用之后的受检 `assumes` 可重新建立事实。由于此阶段尚未按已选析构器证明精确的只读性，部分实际不写内存的拥有型调用目前也可能保守失去旧标量事实。

#### 4. 读取字段指针后返回命名函数的工厂

```flurry
fn enabled() -> bool { true }
fn disabled() -> bool { false }

fn choose(link: Link) -> fn() -> bool {
    if link.target.* { enabled } else { disabled }
}
```

在 `choose` 中，读取 `link.target.*` 发生在调用 `choose` 期间；返回值是选中的无捕获命名函数，并没有把 `link.target` 捕获进返回值。回调结果分析会为 `choose` 保留相应的借用前提，中间转发或作为回调传入均不省略调用时的来源检查；携带 `comptime Type` 参数的工厂继续将编译期类型输入与运行时存储完全分开处理。

---

### 9.8 拥有型枚举清理、枚举指针实参／返回与闭包枚举捕获

#### 1. 纯移动聚合的轻量清理路径与局部枚举替换

只移动聚合、完全不依赖内部指针有效性的函数，不需要背负无关的字段借用前提。清理调度会先在受限预算内尝试生成不带字段借用前提的清理计划；确需字段借用时再取得完整调用摘要依据（失败的轻量尝试同样计入预算）。

对于局部拥有型枚举，在已知标签下其载荷清理可以直接使用对应变体的字段布局与指针来源；嵌套标签仅在**所有外层标签均已确定**时才化简为无条件物理清理依据。整体替换枚举变量时，严格先按**旧标签和旧指针来源**析构旧值，再安装新值的标签与来源证据：

```flurry
enum Pending {
    first(Watch),
    second(bool, Watch),
}

fn mark_both(a: *bool, b: *bool) {
    var pending = Pending.first(Watch { target: a });
    pending = Pending.second(false, Watch { target: b });
}
```

上例中，覆盖赋值时的替换清理写入 `a`，作用域结束时的清理写入 `b`，两处都要求各自目标在对应时刻仍存活。需要注意：资源位置始终使用普通物理字段路径（由选中标签解释该位置的载荷布局），绝不会将代码身份使用的分支限定路径混入所有权位置。

#### 2. 局部控制流合流后的标签域与 Newtype 递归查询

当局部枚举经过 `if`、`match` 或循环合流时，清理计划保留**可达标签集合**并遵循五条精确规则：

1. 集合之外的不可达载荷不再要求不存在的指针来源；
2. 当可达标签编号不连续时，降码保留显式标签值比较，**绝不压缩编号后按数组下标误选错误的析构分支**；
3. 依赖动态外层标签的嵌套集合保留外层标签限定，只有清理遍历真正进入对应外层分支后才使用内层集合；
4. 类型布局与标签域查询会**递归进入 `newtype` 的私有底层表示**（包括泛型实例化后的表示），使包装枚举的条件替换与循环合流遵循统一规则；
5. 若某物理字段在某个分支中按布局不可能是指针，其缺席不会制造未知来源；若字段可能存在但缺少来源证据，则保持未知并拒绝依赖其有效性的访问。相同物理路径上的多个可能目标取并集（属于保守近似，完整的“标签-目标关联”仍待继续扩展）。

#### 3. 枚举指针实参、返回值与闭包枚举捕获

枚举指针实参与返回值均已接入调用摘要：输入路径保留载荷标签，调用点按实参求值时的标签域映射来源（已排除载荷不产生访问目标，可能活跃但无来源的字段保持未知），普通函数转发与具名高阶转发完整保留这些输入路径：

```flurry
enum MaybeAddress {
    none,
    some(*bool),
}

fn read_address(value: MaybeAddress) -> bool {
    value match {
        .none => false,
        .some(p) => p.*,
    }
}

fn forward_address(value: MaybeAddress) -> bool {
    read_address(value)
}

fn address_when(p: *bool, enabled: bool) -> MaybeAddress {
    if enabled { MaybeAddress.some(p) } else { MaybeAddress.none }
}
```

- 传入 `.some(p)` 时，调用者必须证明 `p` 所指目标存活，不能因外层是拥有型枚举就跳过借用检查；来源在各个实参各自的求值点取得，不受后续实参副作用改写；
- 返回含指针的枚举（如 `address_when`）保留符号输入来源并在交付时映射回调用方物理字段（普通转发、闭包返回、默认实参及 `newtype` 包装采用同一布局约定）；不同载荷若共用物理字段编号，来源取并集而非覆盖（保守近似，可能要求多个候选同时存活）；返回局部地址依然被拒绝，返回拥有型枚举不延长指针目标生命周期；
- **局部闭包的枚举指针捕获**：
  - 构造时保存捕获标签与指针来源快照，且捕获标签直接进入闭包值的环境字段布局——因此闭包即使从未被调用，或被移入元组等聚合，其退出清理依然能精准选择正确载荷；
  - 调用更新捕获载荷后，下一次调用与退出清理均使用新标签与新来源（失败退出与效应退出使用各自退出点标签，不与正常返回混合）；
  - 分支选择闭包值时，来源合流深入闭包环境布局并结合捕获标签判断指针槽是否存在（已证不存在的载荷无需来源，其余检查存活）；
  - 重复调用不会重新读取外部同名变量；枚举是否可复制始终由 `Copy` 协议决定，来源分析不授予复制权限；更精确的跨分支目标关联与借用环境跨函数导出契约仍待完善。

---

### 9.9 显式环境闭包返回值、跨函数传递、递归工厂与嵌套再捕获

#### 1. 具备明确环境布局的闭包返回值

当函数返回一个具有显式捕获环境类型（`%{...} fn(...) -> ...`）的闭包时，摘要会为闭包环境中的每一个指针字段建立与调用实参的映射关系：

```flurry
typealias Reader = %{p: *bool} fn() -> bool;

fn make_reader(p: *bool) -> Reader {
    || p.*
}

fn example() -> bool {
    let cell = true;
    let reader = make_reader(cell.ref);
    reader()
}
```

在这组定义中：

- `make_reader` 返回的是闭包**拥有的环境**，但环境字段 `p` 所指向的存储（`cell`）依然属于调用者 `example`；
- 摘要将返回闭包的环境字段 `.p` 映射到 `make_reader` 的形参 `p`，且经普通函数转发时完整保留该映射；
- 当工厂本身也是一个闭包时，返回闭包环境同样按字段传递来源——既覆盖无捕获工厂的普通指针实参，也覆盖工厂自身捕获的指针；
- 聚合投影与分支选择均保留各自来源依据，**绝不把闭包返回值当作不含存储依赖的纯代码指针**；
- 调用闭包前目标存储若已失效则被拒绝；返回捕获了函数局部地址的闭包被拒绝；
- 若工厂在返回闭包前先调用了该闭包并触发了捕获改绑，返回摘要严格使用**调用后的捕获快照**并同步更新局部环境字段来源，绝不沿用构造时的旧来源。

#### 2. 跨函数传递、转发与调用已知候选闭包

具备已知代码候选的闭包可以作为普通形参在函数间传入、转发并调用：

```flurry
fn apply(reader: Reader) -> bool {
    reader()
}

fn forwarded(reader: Reader) -> bool {
    apply(reader)
}
```

- 调用摘要将捕获来源表示为**形参环境的字段路径**，绝不错误引用调用者的词法绑定；
- 普通函数内部拿到工厂返回的闭包后，先把已映射到本次调用的环境来源绑定回代码候选，再继续分析对该闭包的调用；
- 多个同类型闭包实参、或同一段闭包代码生成的不同环境实例，**绝不因代码身份相同而共享捕获来源**——各自调用、改绑与返回后均严格保持独立快照；
- 嵌套在聚合字段里的闭包附加对应外层字段前缀，枚举捕获继续使用变体限定路径；
- 资源分析为环境中的指针字段建立条件借用前提，并在调用点对实际目标核验（即使后续实参使先前目标失效也无法绕过检查）；若被调函数先调用闭包、改绑环境再交还，返回摘要采用新来源。

#### 3. 递归／相互递归工厂、枚举缺席恢复与独立清理证据

对于返回指针闭包的**递归与相互递归工厂**，摘要采用从空来源出发的不动点迭代汇总全部真实返回来源，并在有限遍历无法继续展开递归时遵守严格的可恢复条件：

| 分析路径 | 恢复与核验条件 | 安全底线 |
|---|---|---|
| **递归工厂的代码候选恢复** | 仅当捕获布局**可复制（Copy）**，且收敛摘要为每个仍可能存在的指针字段提供了**完整、非空的返回来源**时，才允许恢复可调用的代码候选 | 恢复代码身份**不等于**证明目标存活；局部地址逃逸与任一可能目标失效依然被拒绝 |
| **递归工厂的枚举捕获恢复** | 保留全部可能标签，共用物理字段的目标取并集；已收敛摘要中，某**变体限定字段**的明确空来源可证明该载荷缺席并恢复捕获标签域（所有内层标签排除后向外层传播） | **无条件字段**的空来源、缺失项或未知来源绝不能据此获得有效性 |
| **返回标签的独立清理证据** | 即使仿射捕获因不满足 Copy 条件无法恢复可调用候选，清理分析依然可独立消费返回标签证据，对从未调用的闭包按已证明载荷精准清理（移入聚合保留标签；空载荷无析构借用；实际 `Drop` 载荷继续检查目标） | **不授予仿射环境 `Copy` 权限**，也不替代真正调用闭包所需的完整环境状态依据 |
| **只移动／返回 vs 销毁闭包** | 普通函数只移动或返回闭包时不强求提前恢复可调用候选（仍按传入标签与环境来源检查清理并传回证据）；若被调函数销毁接收的闭包，捕获载荷的析构访问沿环境字段路径（含外层记录前缀）导入调用摘要，由调用者证明目标存活 | 真正调用闭包时必须同时具备代码身份与对应环境状态，转交不能免除任何一项 |

#### 4. 外层闭包再捕获内层闭包

当外层闭包捕获一个已带有指针环境的内层闭包时，分析器同样为内层环境的指针字段建立条件借用前提——仅保留内层代码身份绝不能替代这些借用前提。当前实现已完整打通以下路径：

- 局部再捕获、工厂包装后返回以及多次重复调用；
- 内层闭包改绑其指针后，下一次外层调用精准使用内层的新来源；
- 工厂先调用一次外层闭包（由内层完成指针改绑），再返回整个外层环境；
- 退出摘要**仅当**对应环境字段已经具备指针退出槽位时，才保留借用闭包的代码身份，确保身份与新来源成对交付（绝不只恢复旧代码身份而丢失环境状态）。

> [!NOTE]
> 上述能力仍不意味着任意高阶借用环境契约已经全部完成；缺少代码身份或缺少完整环境状态的闭包候选，依然不能借此获得调用许可。

**正例与反例：外层再捕获内层闭包 vs 工厂返回局部捕获逃逸**

```flurry
-- 合法：外层闭包再捕获内层闭包，内层环境的指针字段建立条件借用前提
fn wrap_reader(p: *bool) -> %{inner: Reader} fn() -> bool {
    let inner = make_reader(p);
    || inner()
}

fn use_wrapped() -> bool {
    let cell = true;
    let wrapped = wrap_reader(cell.ref);
    wrapped()
}

-- 拒绝：工厂试图返回捕获了本帧局部变量的闭包，出口逃逸检查必须拒绝
fn bad_make_dangling_reader() -> Reader {
    let local_cell = true;
    || local_cell.ref.* -- 静态拒绝：环境字段指向即将销毁的 local_cell
}
```

---

### 9.10 泛型聚合转发、候选观察 Guard 与隐式清理的“不会拒绝”证据

#### 1. 泛型聚合转发的延后布局查询

泛型函数和泛型闭包在类型参数 `T` 的具体字段布局尚未确定之前，可以直接转发整个拥有型聚合（如 `Box<T>`）：

```flurry
struct Box where T {
    value: T,
}

pure fn forward(value: Box<T>) -> Box<T> where T {
    let action = |item: Box<T>| item;
    action(value)
}
```

- **定义阶段**：按拥有型值严格检查仿射移动次数，不为了转发整个 `Box<T>` 而强求未知类型 `T` 的指针布局；
- **实例化阶段**：代入具体实参类型后再取得真实的字段来源与调用契约。例如当 `T` 实例化为 `*bool` 时，返回结果仍精确指向原有存储；若调用方随后移动了该存储再通过返回结果读取，依然被静态拒绝；
- **安全边界**：延后布局查询绝不允许重复消费同一个泛型值，也绝不展开类型函数的 normal-form 头。

#### 2. 候选观察（Guard）的内存摘要与代码来源传播

模式匹配或 handler 的 `guard` 观察块复用普通表达式的求值顺序与代码来源分析。由工厂返回、局部计算模式或内层 `match` 取得的已知回调，均可无缝出现在 guard 中：

```flurry
trait Copy {}
typealias Action = fn(bool) -> bool;
impl Copy for Action {}

struct Packet {
    flag: bool,
}

fn accept(value: bool) -> bool { value }
fn produce() -> Action { accept }

fn inspect(packet: Packet, gate: *bool) -> bool {
    packet match {
        item if do {
            let _ and produce() is action = false;
            action(gate.*)
        } => item.flag,
        _ => false,
    }
}
```

- 摘要完整保留 `gate.*` 的真实读取以及 `action(...)` 的回调调用契约，计算绑定 `action` 携带的是 `produce()` 返回结果自身的代码来源；
- 分析器先检查观察块的结构合法性，再运行标准内存分析，不使用仅接受标量的旁路跳过代码身份传递；
- 观察块内部的局部赋值只能改写该观察块自身声明的局部变量，嵌套分支绝不能借此隐藏对外部存储的写入；
- 内存摘要同样不证明 `Copy` 也不授权回退——可能拒绝的目标、候选所有者的交付以及 handler 转发仍由资源层单独核验。

#### 3. 覆盖隐式清理的“不会拒绝”证据

在模式 guard 或其他要求“无隐式失败／不会拒绝”的观察上下文中，仅检查显式表达式本身远远不够：

- 一个辅助函数即使表面上只返回一个布尔字面量，在退出时仍可能对局部变量、未使用的参数或闭包捕获环境执行隐式 `Drop`，而该 `Drop` 可能包含拒绝或副作用；
- 因此，拒绝分析结合**责任取得时固定的 `Drop` 选择**，逐个核验所有可能参与清理的组件；
- 独立内存摘要对尚未取得无拒绝证据的聚合构造与非空捕获环境，依然保守保留“可能拒绝”的结果；同时，已知安全析构的既有辅助调用不会被一概误杀；
- 构造无捕获闭包或函数值本身不执行其函数体，其主体行为留待实际调用点再行检查；
- 普通观察块以及生成返回区域中的无指针拥有型局部值均已接入此项检查，实际退休（retirement）时继续核验剩余字段、访问前提与析构次序。

---

### 9.11 指针模式绑定、失败出口与标量／聚合范围验证

#### 1. 指针模式绑定与 `let-else` 失败出口

内存摘要精确跟踪以指针为输入的模式绑定与计算模式，并对 `let-else` 的失败出口维持独立环境与访问汇总：

```flurry
fn select(a: *bool, b: *bool) -> *bool {
    let p and p.* is true = a else {
        b.* = true;
        return b;
    };
    p
}
```

- 计算模式中新建立的绑定继承计算结果自身的来源；
- `let-else` 的 `else` 失败出口严格在**匹配前的环境**上求值，并完整保留失败路径自身的内存写入（`b.* = true`）和返回来源（`return b`）；
- 因此调用方看到 `select(a, b)` 的摘要包含：读取 `a.*`、可能写入 `b.*`，以及返回值可能指向 `a` 或 `b` 两个候选中的任意一个。任一候选目标在结果读取前被移动或失效，资源检查都必须拦截。这类摘要既不会把函数提升为 P4 纯度，也不会延长任何目标的存活期。

#### 2. 直接返回指针与 `ensures` 结果绑定、版本化观察与多候选合并

当函数直接返回指针时，程序验证层将各返回路径的存储来源与结果绑定（如 `result`）建立版本化关联，支撑以下完整的端到端验证链条：

1. **前后条件衔接**：`requires p.* < 255` 可直接用于证明返回 `p` 的函数声明的 `ensures result.* < 255`（尾表达式与显式 `return` 采用同一套检查）；
2. **转发链与字段投影**：返回另一函数已验证来源的指针时，结果绑定继承仍有效的地址来源，支持多层转发链、所指对象的字段地址返回、返回指针上的继续字段投影（保留字段所属类型与索引，绝不把相邻字段或另一对象的范围事实误用到当前读取）以及逐分支验证后置条件；
3. **版本失效与同一来源重赋**：关联携带来源版本与结果绑定版本——返回另一指针、把局部指针改绑到不同或未知来源、或改写目标内存后，旧观察立即失效；仅当重赋的新来源已证明与旧来源完全相同且目标未被改写时，才可保留该地址的观察；
4. **后置条件分析不破坏只读性**：内存摘要在分析后置条件中的读取之前，先把结果绑定关联到所有可能返回目标，防止只读函数仅因添加了结果契约就被误判为不透明调用；已知局部地址的范围可跨此类只读调用保留，而真实写入仍使旧事实失效；
5. **唯一实参、多分支同源与多候选并集**：
   - 若调用摘要证明结果直接返回唯一指针实参，且其来源版本在后续实参求值与调用执行后仍有效，返回值及其局部绑定直接复用该来源的读取事实；
   - 若返回摘要有多个分支候选，但代入实参后全部候选指向**同一个有效地址及字段路径**（例如 `choose(flag, p, p)`），不会仅因存在两条分支就丢失精确观察；
   - 若多个候选指向不同地址或不同字段，验证器读取每一个仍有效候选的当前观察并对标量范围取**并集**——**只有所有候选都满足约束，才可证明后续运算**；任一候选未知或版本失效时，绝不能挑其他候选顶替。

#### 3. 布尔短路组合条件中的符号观察

多个标量指针读取可以通过 `and`、`or`、`not` 组合为复杂的程序条件：

- 验证器在进入短路分支之前，为可静态标识的读取建立无约束的符号标识，使得组合条件在分支合并后依然能够准确引用同一个存储观察；
- 这项符号建标**绝不执行**指针表达式，**绝不执行**被短路跳过的函数调用，也**不提供**内存安全或访问权限许可；
- 任何真实内存写入依然使旧符号观察失效；
- 逻辑语义严格健全：`A or B` 成立只说明至少一侧成立，**绝不能**据此单独推出 `A` 或 `B` 某一侧的标量范围。

#### 4. 多候选指针与聚合字段的标量范围验证

**示例 A：多候选直接指针的范围合并**

```flurry
typealias Byte = u8;

fn choose(flag: bool, p: *Byte, q: *Byte) -> *Byte {
    if flag { p } else { q }
}

fn read(flag: bool, p: *Byte, q: *Byte) -> Byte
where requires p.* <= 250 and q.* <= 252
{
    let selected = choose(flag, p, q);
    selected.* + 3
}
```

这里验证器无需知道运行时选择了 `p` 还是 `q`：两者的合并范围上界为 $\max(250, 252) = 252$，$252 + 3 = 255 \le 255$ 足以静态证明 `u8` 加法无溢出。删去任一输入前提即证明失败；在选择后改写任一可能目标也必须重新建立读取事实。此外，该标量无溢出证明与内存存活／访问权限检查完全独立。

**示例 B：按值聚合字段来源与精准局部写入失效**

```flurry
struct Links {
    p: *Byte,
    q: *Byte,
}

fn select_link(flag: bool, links: Links) -> *Byte {
    if flag { links.p } else { links.q }
}

fn read_links(flag: bool, p: *Byte, q: *Byte) -> Byte
where requires p.* <= 250 and q.* <= 252
{
    let links = Links { p: p, q: q };
    select_link(flag, links).* + 3
}

fn write_first(links: Links) {
    links.p.* = 255;
}

fn unchanged_second() -> Byte {
    let a: Byte = 10;
    let b: Byte = 20;
    write_first(Links { p: a.ref, q: b.ref });
    b + 3
}
```

- 在 `read_links` 中，构造 `links` 时分别保存 `p` 和 `q` 的来源，调用 `select_link` 后按完整返回候选恢复读取范围（不复制也不取得目标所有权）；
- 在 `unchanged_second` 中，尽管局部值 `a` 和 `b` 都取了地址，但 `write_first` 的完整摘要仅写入字段 `p` 映射到的局部目标 `a`，因此 `b = 20` 的范围事实完整保留，`b + 3` 静态通过；相反，如果改读 `a + 3`，旧的 `a = 10` 已被清除，无法再用于证明；
- 若某分支可能同时写入两个字段，则两个目标全部失效；若任一写入目标无法精确映射，则退回全量保守失效；此外，通过指针写入依然会使**外部读取缓存**失效（已知局部目标不等于已证明它与所有外部指针互不别名）。

#### 5. 循环中的稳定聚合指针槽与分支选择聚合实参

在循环体内调用涉及聚合指针的函数时，**只有指针槽本身在整个循环期间保持稳定**，入口来源才可用于计算精准写入集合：

```flurry
fn loop_read(flag: bool) -> Byte {
    let a: Byte = 10;
    let b: Byte = 20;
    let links = Links { p: a.ref, q: b.ref };
    var again = flag;
    while again {
        write_first(links);
        again = false;
    }
    b + 3
}
```

- `write_first` 仅改写 `a` 的内容，并未替换 `links.p` 槽位本身，因此循环扫描确认写入集合仅为 `{a}`，`b` 的范围事实在循环后继续成立；
- **改绑位置无关**：若循环体内任何位置把 `links.p` 改绑为 `b.ref`（哪怕改绑语句写在 `write_first(links)` 之后），下一次迭代就可能写入 `b`。扫描器会对所有可能被修改的路径反复做不动点计算直至写入集合稳定；一旦指针字段或其父聚合被替换，入口目标即失效；
- **循环内条件聚合实参**：当循环调用的聚合实参由 `if` 或 `match` 选择时（如 `write_first(if flag { left } else { right })`），分析器分别恢复每个分支所需指针字段的来源并取并集（使 `left.p` 与 `right.p` 的所有可能目标全部失效）。只要其中任一分支来源未知或对应指针槽在循环内被替换，就绝不能把其余已知分支当作完整写入集合。该静态来源扫描不执行条件、guard 或分支代码，真实副作用由循环主遍历处理。

#### 6. 未显式构造的结构体形参与局部／外部混合候选

当结构体形参没有在当前函数体内显式构造时，程序验证层直接从类型声明取得已知字段布局（同样支持嵌套结构体与已实例化泛型结构体，绝不展开类型函数的 normal-form 头），并将字段指针观察传递给转发调用：

```flurry
fn read_selected(flag: bool, links: Links) -> Byte
where requires links.p.* <= 250 and links.q.* <= 252
{
    select_link(flag, links).* + 3
}
```

调用前置条件需要读取聚合中指针目标时，验证器在**全部实参求值完成后**导入当前观察：局部地址读取对应局部存储当前范围，外部地址要求求值时记录的来源版本仍有效；输入字段路径先定位指针槽，后续字段路径再选择目标对象的字段。

局部地址与外部地址还可以共存于同一个返回候选集合中：

```flurry
fn read_mixed(flag: bool, p: *Byte) -> Byte
where requires p.* <= 252
{
    let local: Byte = 10;
    let selected = choose(flag, local.ref, p);
    selected.* + 3
}
```

- **读取与前置条件**：验证器完整保留局部与外部两类候选，读取时分别取得当前局部存储范围与仍有效的外部观察后求并集；局部绑定、分支选择、函数转发、聚合包装与字段投影绝不丢弃任何一类候选；前置条件必须由**全部候选共同满足**（局部值有界绝不能弥补外部候选缺少范围）；
- **写入与失效的保守底线**：混合来源证明**不等于**完整的别名分离证明。目前通过混合指针执行写入时统一采用保守失效，绝不能只清除已知局部候选而保留可能受同次写入影响的外部事实；同样，当外部候选的版本已经失效时，绝不能将其静默删去后单凭剩余的局部候选继续证明范围。

---

### 9.12 多层间接指针槽加载、外部槽观测、默认实参传递与指针存储保持证明

当程序在局部变量、结构体字段或外部二级指针（`**T`）中存放指针并跨函数传递时，验证层与摘要系统需要把**指针槽自身的地址身份**与**槽中保存的目标指针身份**严格区分开来。本节完整记录多层间接槽在只读加载、外部观测、默认实参传递、标量间接写入子集以及指针存储保持证明上的接线契约与边界。

#### 1. 本地指针槽的只读加载、摘要导出与循环稳定性扫描

只读函数可以通过本地指针槽（含多层槽及结构体字段槽）加载并返回目标地址，最终目标可以是局部地址，也可以是外部指针：

```flurry
fn load_pointer(slot: **Byte) -> *Byte {
    slot.*
}

fn read_loaded() -> Byte {
    let first: Byte = 10;
    let second: Byte = 20;
    var pointer = first.ref;
    let before = load_pointer(pointer.ref).* + 3;
    pointer = second.ref;
    let after = load_pointer(pointer.ref).* + 3;
    after
}
```

- **解析时机与完整性**：程序验证层在**全部实参求值完成之后**依次读取已知本地槽的当前来源（后续实参对槽的改绑绝不能被忽略）；当函数有多个返回分支时，每条间接链都必须完整解析，来源未知的中间链绝不能从候选集合中丢弃；
- **只读摘要前提**：当前返回来源规则严格要求被调函数的完整内存摘要**不含写入**。若被调函数自身可能“先写槽再读”或“先保存旧指针再写槽”，则需要更精细的时序关系，不能用调用入口或退出时的槽内容直接替代；外部指针槽加载则采用下文的版本化存储模型；
- **摘要生成端的本地槽解析**：内存摘要自身也在当前求值点解析本地指针槽——先取出槽中已建立的来源，再继续拼接剩余间接路径。这使得外层函数经本地槽转交只读访问时依然能够导出真实的外部读取摘要（普通绑定或字段替换使用更新后的环境；未知槽来源仍拒绝导出；加载出的局部地址也绝不能借此逃逸）；
- **循环写入扫描中的稳定本地槽**：循环写入扫描可以沿稳定的本地指针槽继续加载目标（包括直接多次解引用与只读函数返回的间接指针）。扫描对链上的**每一层**都检查保存指针的存储位置是否与循环的可能写入集合相交（结构体槽同时检查其父路径）：
  - 通过槽写入最终目标值**只使目标值的数值事实失效**，不会自动把整条指针槽链标为未知；
  - 若循环内任何位置（**无论出现在使用之前还是之后**）直接改绑该槽、经槽地址写入新指针或替换包含该槽的结构体，则下一轮迭代可能指向不同目标——扫描器随写入集合扩大重新计算，无法恢复完整候选时回退到保守失效；
  - 循环体内新建但入口尚无来源证据的槽以及外部未知槽，目前继续按保守路径处理。

#### 2. 外部指针槽的符号观察与只读加载复用

对于外部传入的二级或更深层指针槽，程序验证层同样可以建立版本化符号观察：

```flurry
fn checked_indirect(slot: **Byte) -> Byte {
    assumes slot.*.* <= 252;
    slot.*.* + 3
}

fn use_loaded(slot: **Byte) -> Byte {
    assumes slot.*.* <= 252;
    load_pointer(slot).* + 3
}
```

- **每次有效加载独立身份**：每次有效的槽加载都取得独立的指针观察身份；在未失效前，同一槽路径的观察可在后续表达式、多层加载以及布尔短路条件中重复使用；
- **`assumes` 语义不变**：`assumes` 保留对应的运行时检查，仅在条件成立后才允许后续算术溢出证明；符号观察绝不执行被短路跳过的指针工厂，也不授予存储访问权限；
- **写入失效与身份隔离**：发生内存写入后，旧读取缓存立即失效，重新加载槽将取得**全新的观察身份**。先前保存下来的旧指针变量**绝不能**借用新加载目标的范围；若旧来源版本已失效，验证器保持未知，绝不将其重新解释为当前槽内容；
- **只读函数返回外部槽指针（`use_loaded`）**：摘要必须为每一层间接路径提供对应的指针读取类型记录，绝不能把“槽自身的地址身份”与“槽中存储的指针身份”混为一谈。所有实参求值完成后再按当前来源逐层加载；函数转发、多候选返回和加载后的字段投影均保持完整路径。任一候选缺少范围、来源版本失效或槽被写入，均不能借用其他候选的证明；该规则同样要求被调函数完整摘要不含写入。

目前，函数内外部槽观察及其条件推导、以及跨调用的固定间接读取前置条件传递已全部接通；精确外部槽写入仍待继续实现。

#### 3. 多层指针前置条件与只读后置条件导出

**多层指针前置条件（支持两加载值之间的二元关系）**：

```flurry
fn difference(first: **Byte, second: **Byte) -> Byte
where requires first.*.* <= second.*.*
{
    second.*.* - first.*.*
}

fn checked_difference(first: **Byte, second: **Byte) -> Byte {
    assumes first.*.* <= second.*.*;
    difference(first, second)
}
```

- 各实参的实际指针来源在各自求值点保存，指向的标量内容则在**全部实参求值之后**读取（因此后续实参对槽或目标的写入会阻断沿用写入前的范围）；
- 导入时按加载深度为被调函数建立独立的观察身份，绝不混用调用方与被调方的局部绑定编号；
- **不要求被调函数只读**：入口前置条件检查允许函数在验证入口范围后继续写入新指针；但该入口证明绝不承诺调用结束后仍保持原有事实，未知写入依然使相关事实保守失效。

**只读后置条件导出（返回值关联多层读取）**：

```flurry
fn read_indirect(slot: **Byte) -> result: Byte
where ensures result == slot.*.*
{
    slot.*.*
}

fn checked_read(slot: **Byte) -> Byte {
    assumes slot.*.* <= 252;
    read_indirect(slot) + 3
}
```

- 导出过程仅沿**已经建立**的指针观察寻找最终标量观察，逐层保持槽地址身份与加载值身份的区别（不执行函数调用，也不凭空生成新的读取事实）；
- 同时支持字段投影、函数转发，以及利用输入关系推导两个返回值之间的算术范围；被调函数自身仍须在每个返回点证明该 `ensures`；
- 要求调用与默认实参满足只读及绑定稳定性条件；另一槽的范围、后续实参写入前的范围或被调函数写入前的范围均不可套用；含写入函数的间接出口关系仍需独立的时序模型。

#### 4. 默认实参的复制、逐层加载与只读辅助函数来源传递

默认实参在跨求值环境传递指针来源时，严格区分**调用方环境**与**默认实参私有环境**，只接受附带调用方环境标识的指针来源（绝不把默认值内部的局部编号误解释为调用方存储）：

| 默认实参形态 | 代表性接口示例 | 传递规则与硬边界 |
|---|---|---|
| **直接复制已求值参数** | `fn read_default(source: **Byte, .slot: **Byte = source) -> Byte where requires slot.*.* <= 252` | 支持连续默认复制、条件选择（所有候选均须满足前置条件）与默认构造结构体指针字段；较早显式实参写入目标时不能恢复写入前观察 |
| **沿已求值参数逐层加载** | `fn read_loaded(slot: **Byte, .pointer: *Byte = slot.*) -> Byte where requires pointer.* <= 252` | 显式实参求值时保存槽地址，再按默认参数声明顺序读取当前槽（较早实参改槽则使用新指针，绝不沿用旧目标范围）；支持连续默认加载与已知结构体字段；跨环境仅交付带来源标识的指针，不搬用默认环境标量观察编号 |
| **调用只读辅助函数** | `fn read_via_helper(slot: **Byte, .pointer: *Byte = load_pointer(slot)) -> Byte where requires pointer.* <= 252` | 推导默认表达式的完整内存摘要并映射回已求值实参；每层间接加载均需摘要中对应读取类型；要求摘要**无写入、无未知清理**，并满足默认值的 **P3 检查**与参数绑定稳定性检查；辅助函数读取外部存储**不因此获得 runtime `pure`（P4）承诺** |
| **返回聚合的只读默认辅助函数** | 返回 `Outer { link: Link { pointer: slot.* } }` | 各指针字段按摘要中的独立字段路径传递来源（嵌套结构体、后续默认值取字段及单字段多来源均行完整候选检查；一字段范围绝不用于另一字段）；字段来源独立于默认私有环境，但名义聚合的 `Copy`/`Drop` 与默认值 P3 证明仍须成立 |

```flurry
fn read_default(source: **Byte, .slot: **Byte = source) -> Byte
where requires slot.*.* <= 252
{
    slot.*.* + 3
}

fn read_loaded_default(slot: **Byte, .pointer: *Byte = slot.*) -> Byte
where requires pointer.* <= 252
{
    pointer.* + 3
}

fn read_via_helper(slot: **Byte, .pointer: *Byte = load_pointer(slot)) -> Byte
where requires pointer.* <= 252
{
    pointer.* + 3
}
```

#### 5. 只读调用返回聚合、全本地精准写入、循环临时工厂与 `Tuple` 指针前缀

- **普通只读调用返回聚合**：与默认辅助函数一致，普通只读调用返回的嵌套聚合（例如 `Outer { link: Link { pointer: slot.* } }`）经转发后仍保留逐字段指针来源（仅查询已知结构布局，不展开类型函数 normal-form 头，不把返回聚合等同于输入聚合本身）。每个返回字段独立收集完整候选，要求函数摘要无写入且无未知清理；任一候选范围未知、调用前实参写入、调用后目标写入或来源版本失效都会阻断证明。
- **全本地目标的精准写入失效**：当返回字段的全部候选来源均为**已知本地位置**时，直接经字段写入或将聚合传给已知写入函数仅失效可能受影响的本地位置，无关本地存储的范围得以保留（多个候选分别合并“未被选中的旧值”与“可能写入的新值”，绝不把写入当成同时覆写全部候选）。**只要来源中包含任意外部候选**，就绝不把本地子集冒充为完整写入集合，保持完整读取来源与精确本地写入集合严格一致。
- **精确调用写入中的默认聚合准备**：若默认工厂返回 `Link { pointer: p }`，精确写入分析按默认值求值顺序准备聚合指针字段（供 callee 写入及后续默认参数使用）；多来源默认聚合必须计入全部候选，缺少任何映射即回退保守失效；含间接槽加载的任意写入路径仍维持原有保守失效边界。
- **循环中的只读聚合工厂与临时聚合**：循环写入扫描可直接穿透只读聚合工厂的返回字段——例如 `write(make(p))` 或 `make(slot).link.pointer.* = value`——将返回字段摘要映射到显式实参，逐层核验本地槽在循环中的稳定性并拼接嵌套路径。开发者不必先将临时聚合绑定到局部变量即可保留不相交局部存储的范围。循环内改绑来源指针或经槽地址替换它（无论位于使用前还是使用后）均随写入集合扩大而撤销该精度；未知调用、含写入或未知清理的工厂、尚未解析默认实参来源以及不确定槽仍保守处理。
- **循环中已保存 `Tuple` 的指针元素来源**：循环中的已保存 `Tuple`（含嵌套在结构体字段中的 `Tuple`）也可提供其指针元素来源。由于当前程序位置（place）体系尚未设独立的元组元素类别，失效分析以**元组所在的存储前缀**为粒度：替换整个元组或其父聚合会撤销该来源，而写入父结构体中不相交的兄弟字段不必撤销。此机制既不把 `Tuple` 偷换为结构体身份，也绝不展开 `Tuple` 的 normal-form 头。

#### 6. 含标量写入函数的直接来源保留、标量间接写入子集与循环预扫描

当函数虽然执行了写入，但写入内容严格局限于纯标量时，分析器可以安全地恢复更多地址与写入集合精度：

1. **含标量写入函数保留直接输入指针来源**：例如 `set(p)` 写入 `p.*` 后返回 `Link { pointer: p }`，由于直接地址路径无需读取槽内容，调用方仍知道返回字段指向 `p` 的原位置——但写入前的旧数值范围**已经失效**，后续算术证明必须依赖调用后的新事实或受检 `assumes`。普通指针返回与聚合字段返回共享同一套路径解析与完整候选检查。
2. **标量间接调用写入子集（Scalar-Only Indirect Write Subset）**：如果被调函数的完整摘要中**所有写入都仅限于 `bool` 或定宽整数**（因此逻辑上不可能覆写间接路径上的任何指针槽），且默认实参保持存储与准备绑定稳定，则在全部实参求值完成后，验证器可以沿摘要中有对应读取类型的槽链精确定位最终写入目标（支持多层槽与最终字段投影）：
   - 仅当**每一个最终写入目标**都解析为本地位置时，才启用精准局部失效；
   - 若较后实参改绑了槽指向另一指针，则按改写后的新槽内容定位写入目标（绝不错误失效旧目标而保留新目标范围）；
   - 任一目标未知、包含外部候选，或摘要允许替换指针存储／存在未知清理时，整个调用回退到全量保守失效。
3. **循环预扫描中的标量间接写入、默认实参依赖与返回聚合字段**：只要间接链上每一层本地槽都与循环的可能写入集合不相交，循环预扫描即可应用上述标量间接写入定位（不执行 callee，也不把单次迭代的槽内容误当作整个循环的不变量）：

```flurry
typealias Byte = u8;

fn write(slot: **Byte, .target: *Byte = slot.*) {
    target.* = 255;
}

fn checked(flag: bool) -> Byte {
    var active = flag;
    var a: Byte = 10;
    let p = a.ref;
    let b: Byte = 20;
    let exposed = b.ref;
    while active {
        write(p.ref);
        active = false;
    }
    b + 3
}
```

上例中，默认实参 `.target = slot.*` 仅读取稳定槽 `p`，写入精准落在 `a`；即便 `b` 已通过 `b.ref` 取址暴露，循环后 `b = 20` 的范围依然完整保留，`b + 3` 静态通过。若循环体内同时改绑 `p`，或默认值有多个候选，扫描器会重新检查并合并全部目标。

此外，**默认表达式使用的聚合字段也是调用依赖**，即使被调函数正文完全不再提及该聚合形参：

```flurry
struct Holder {
    slot: **Byte,
}

fn write_holder(holder: Holder, .target: *Byte = holder.slot.*) {
    target.* = 255;
}

struct ByteLink {
    pointer: *Byte,
}

fn make_link_from_slot(slot: **Byte, .target: *Byte = slot.*) -> ByteLink {
    ByteLink { pointer: target }
}
```

- 循环中的 `write_holder(Holder { slot: p.ref })` 必须把 `holder.slot` 映射回调用方 `p.ref` 并执行同样的稳定槽检查；默认工厂先包装聚合、后续默认参数再取字段以及条件分支选择不同字段时，全部候选均按准备顺序计入写入集合；
- 循环中的 `make_link_from_slot(p.ref).pointer.* = 255` 复用同一套准备规则（绝不直接把 callee 参数绑定当成调用方局部位置），追踪至稳定槽 `p` 所指目标；若 callee 自身还含标量写入，地址来源可保留，但其标量写入仍须计入循环写入集合；一旦循环改绑 `p` 或经其别名改写槽，返回字段即失去旧来源。

#### 7. 返回间接指针的指针存储保持证明（Pointer-Storage Preservation Proof）

基于同一原理，当函数的完整摘要满足**仅写入 `bool` 或定宽整数且无未知清理**时，可以构造**指针存储保持证明**——证明本次调用绝不会替换可解析槽链中的任何指针槽：

- 在可解析的槽链上，“先加载指针再写标量”与“先写标量再加载指针”均保留**同一地址来源**（同时覆盖普通间接指针返回与聚合中的指针字段，以及循环内的 `set(slot).* = value` 与返回聚合字段写入）；
- **只恢复地址来源，绝不恢复写入前的值事实**：若返回指针指向的 `Byte` 已被写入 `255`，调用前的 `<= 252` 事实已经彻底失效，绝不能用于证明后续加法，调用方必须使用调用后的新事实或受检 `assumes`；
- 在循环中复用该证明时，被调函数的标量写入依然必须计入循环写入集合，且每层来源槽仍须在循环内保持稳定——循环体内对槽的改绑会立即撤销来源，绝不因 callee 自身只写标量而忽略调用方的改绑；
- 含指针槽替换或无法证明存储保持的摘要一律不得启用该规则。

**示例：指针存储保持恢复地址来源，但不恢复写入前的旧标量范围**

```flurry
fn bump_and_load(slot: **Byte) -> *Byte {
    slot.*.* = 255;
    slot.*
}

-- 合法：摘要仅写定宽整数 Byte，保留指针槽链地址来源，且使用写入后的受检 assumes 建立新事实
fn preserved_address_fresh_fact(slot: **Byte) -> Byte {
    let target = bump_and_load(slot);
    assumes target.* <= 252;
    target.* + 3
}

-- 拒绝：虽然 target 仍指向 slot.* 的原地址，但写入前的 <= 252 范围已经失效
fn bad_reuse_stale_range(slot: **Byte) -> Byte
where requires slot.*.* <= 252
{
    let target = bump_and_load(slot);
    target.* + 3 -- 静态拒绝：bump_and_load 已写入 255，不能沿用调用前的 <= 252 事实
}
```

---

### 9.13 Direct Handler Arm 捕获值整槽重建的来源保持证明

在代数效应处理器（见 [Handler](../type/handlers.md) 与 [操作与处理](../algebraic-effect-and-delimited-continuation/algebraic-effect.md)）中，handler arm 常需要携带含指针字段的状态结构体，并在每次处理事件时更新其中的普通数据字段（如计数器或状态标志）。如果简单地把 handler 内对捕获变量的整槽赋值（`state = advance(state)`）一概禁止，纯数据状态演进将难以书写；但如果不加约束地放开整槽赋值，则可能破坏捕获指针的借用来源不变量。

为此，对于**不含 `guard` 且不会暂停（non-suspending）的 direct handler arm**，编译器提供精确的**逐字段来源保持证明**：

```flurry
struct State {
    target: *bool,
    next: bool,
}

fn advance(state: State) -> State {
    State {
        target: state.target,
        next: not state.next,
    }
}
```

#### 1. 来源保持证明的成立条件与拒绝边界

当 direct handler arm 执行 `state = advance(state)` 重建整个捕获值时，编译器核验 `advance` 的完整调用摘要是否证明：**捕获结构体中的每一个指针字段，在所有完成路径上都依然来自其对应的原输入字段**。

| 情形 | 是否满足来源保持证明？ | 原因与边界说明 |
|---|---|---|
| `advance` 原样保留 `state.target`、仅更新标量 `next` | **满足** | 唯一输入字段一一对应，所有完成路径一致保持 |
| 仅满足“字段类型同为 `*bool`”或“退出时仍含一个指针” | **拒绝** | 类型相同不等于来源相同，必须逐字段证明来源身份不变 |
| 交换两个同类型指针字段（`a <- state.b, b <- state.a`） | **拒绝** | 破坏了逐字段对应原输入字段的不变量 |
| 某指针字段存在多个可能来源或包含函数局部地址 | **拒绝** | 无法证明唯一原输入字段保持 |
| 被调函数摘要未决（未知外部函数或未完成分析） | **拒绝** | 缺失完整调用摘要证明，按保守边界拒绝 |
| 整槽重建满足来源保持，但违反 `Copy`/移动/借用/清理规则 | **拒绝** | 来源保持证明仅解决捕获指针来源不变量，所有资源规则仍由资源层独立检查 |

#### 2. 适用范围与四项严格禁区

这份来源保持证据的授权范围受到极其严格的限定，绝不得越界扩散：

1. **仅限已检查的 direct handler arm 内写入**：**绝不授权** handler 安装者（installer）在 handler 存活期间改绑该捕获槽位，也**绝不允许**对捕获槽位取址（`state.ref`）；
2. **禁止含 `guard` 的 arm**：带 `guard` 的分支可能在执行恢复写入之前因 guard 失败而离开，无法保证槽位状态闭合，因此需要更强的写回契约；
3. **禁止可能暂停（suspending）的 arm**：一旦发生效应暂停，另一个外层或同行 handler 可能观察到中间未完成的捕获状态，同样超出本规则范围；
4. **变体条件字段与一般跨暂停写回不自动放行**：依赖枚举变体标签的条件指针字段以及一般性的跨暂停写回，均不由本规则自动豁免。

#### 3. 同一安装中多个 Arm 的汇总核验

在同一个 handler 安装块（`expr# { ... }`）内，多个 arm——既包括同一效应操作的不同模式匹配分支，也包括不同效应操作的独立 handler arm——可以各自独立提供自己的来源保持证明：

- 检查器先收齐安装块内所有 arm 的证明，再对整个 handler 安装范围执行统一核验；
- **单 arm 合法绝不豁免其他位置**：某一个 arm 的合法重建不会使同一安装块中另一个 arm 的未知写入变得合法，也绝不会向安装者主计算体或任何 `guard` 授予写回权限；
- 只要安装块内任一受控位置缺少所需证据，整个 handler 安装块仍不能通过静态检查。

**正例与反例：Direct Handler Arm 来源保持重建 vs 字段交换拒绝**

```flurry
effect step() -> void;

fn run_with_step() -> #step void {
    step()#;
}

-- 合法：无 guard、不暂停的 direct handler arm 中，advance 逐字段保持 state.target 来源
fn handle_step_ok(flag_slot: *bool) -> bool {
    var state = State { target: flag_slot, next: false };
    run_with_step()# {
        step() => {
            state = advance(state);
            state.target.* = state.next;
        }
    };
    state.next
}

struct PairState {
    first: *bool,
    second: *bool,
    next: bool,
}

fn swap_pointers(state: PairState) -> PairState {
    PairState {
        first: state.second,
        second: state.first,
        next: not state.next,
    }
}

-- 拒绝：swap_pointers 交换了同类型指针字段 first 与 second，不满足逐字段原输入保持证明
fn bad_handle_step_swap(a: *bool, b: *bool) {
    var state = PairState { first: a, second: b, next: false };
    run_with_step()# {
        step() => {
            state = swap_pointers(state); -- 静态拒绝：字段交换破坏来源保持不变量
        }
    };
}
```

---

## 10. 相关规范索引

- [内存视图](./memory-views.md)：`verification.MemoryView`、字段与区间切分、`separated` 与 `sub_view` 关系。
- [可达依赖](./reachability.md)：目标身份、世代机制、内容事实与逃逸边界。
- [指针](./pointers.md)：`*T` 的顺序可变别名模型与字段指针投影。
- [自动清理](./drop-elaboration.md)：逆序清理、失败路径析构与 `Drop` 环境交付。
- [契约与验证](./contracts-and-verification.md)：`safe`/`verified` 接口契约与受检 `assumes`。
- [运行时纯度](./runtime-purity.md)：P0–P5 六层纯度分级、`pure fn`（P4）与默认值 P3 稳定性。
- [接收者适配](../type/receiver-adaptation.md#ascell-目标引导适配规格层专属规则)：常规自动解引用与规格层最浅层 `AsCell` 适配。
- [HO-DOSL NIR 验证方案](../proposal/0012-ho-dosl-nir-verification.md)：共享堆句柄逃逸契约（DR-0011）、分配器批量复位（DR-0012 B1）与验证内核架构。
