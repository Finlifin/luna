# 内存视图

**语言：** [English](../../../../docs/resource-management/memory-views.md) · 简体中文

## Intro

在系统编程中，一个容器的**描述符槽位**、它所拥有的**堆缓冲区**，以及缓冲区中的**某一个元素**，是三个彼此独立且生命周期各异的访问目标。只有能够为这些区域分别命名并建立清晰的包含与分离关系，接口才能精确声明“修改这个字段不会影响那个视图”，或者“扩容替换整块缓冲区会使旧元素视图失效，而单纯移动容器描述符却不会”。

内存视图（`verification.MemoryView`）正是 Flurry 用于描述存储区域的规格层抽象。它严格停留在静态规格与验证阶段：构造或投影一个内存视图**不会执行任何一次运行时内存读取**，也不会因为给某块内存起了名字就凭空授予读、写或释放资格。访问权限、存活状态与初始化检查仍由内存效果、可达性规则与资源图共同核验。

## 语法

区域描述位于规格层，由统一后缀 take-view 原语、`AsCell` 目标引导适配协议以及用户/库定义的 `spec fn` 共同构成：

~~~text
cell_view -> expr'cell
refcell_view -> expr'refcell ( '(' expr ')' )?
reach_view -> expr'reach
call_view -> application'call_view
projection -> expr.id
index_application -> expr[expr]
dereference -> expr.*
read_footprint -> read(expr*)
write_footprint -> write(expr*)
~~~

各类内存视图构造原语的语法形态、操作数前提与语义边界如下表所示：

| 形式 | 操作数要求 | 结果类型 | 描述粒度与语义要点 |
|---|---|---|---|
| `place'cell` | 必须是可寻址位置（局部变量、静态变量、结构体字段、数组元素位置等） | `verification.MemoryView` | 取该位置自身的单个存储槽位；纯右值临时表达式不可取 `'cell` |
| `ptr'refcell` | 原始指针 `*T` | `verification.MemoryView` | 描述 `ptr` 指向分配中的单个目标元素区域 |
| `ptr'refcell(index)` | 原始指针 `*T` 与下标表达式 | `verification.MemoryView` | 描述 `ptr` 指向分配中偏移 `index` 处的单个元素区域 |
| `ptr'refcell(begin..end)` | 原始指针 `*T` 与半开区间 `begin..end` | `verification.MemoryView` | 描述 `ptr` 指向分配中 `[begin..end)` 连续多元素区域；可描述多元素是 `'refcell` 与 `'cell` 的核心差异 |
| `value'reach` | 任意类型的值表达式 | `verification.MemoryView` | 投影 `value` 内部携带的外部可达性依赖视图并集，**不含** `value` 自身的存储槽位 |
| `f(a1, ...)'call_view` | 合法函数或回调调用表达式 | `verification.MemoryView` | 投影该调用返回值的外部可达性视图；按正常规则做类型检查，不执行调用且不消耗仿射实参 |
| `container.named_view(...)` | 容器或指针接收者上的 `spec fn` | `verification.MemoryView` | 自定义容器公开的具名逻辑视图（如 `header`、`buffer`、`at_view`、`sub_view`） |

关于上述原语的关键语义补充：

- **`place'cell`**：仅描述可寻址位置（变量槽、静态量槽、字段槽、元素槽等）本身的单个存储槽位。纯右值临时表达式（例如 `(a + b)'cell` 或字面量 `42'cell`）没有独立的长期可寻址存储槽，因此禁止对其使用 `'cell`。
- **`ptr'refcell` / `ptr'refcell(index)` / `ptr'refcell(begin..end)`**：从原始指针出发，描述其所指分配中的单个或多个连续元素区域。与只能指向单个槽位的 `'cell` 不同，`'refcell` 允许覆盖连续多元素区间，因而天然适配切片、堆数组缓冲与动态容量容器。
- **`value'reach`**：投影值 `value` 所携带的外部可达性依赖视图并集（不包含存放 `value` 自身的存储槽位）。已经证明不含任何外部依赖的标量或纯值会化简为空视图 `empty_view()`；而来源未知的不透明泛型参数、指针或回调则保持为抽象项 `Reach(value)`，**绝不**静默当作空集放行。
- **`f(a1, ...)'call_view`**：在高阶接口与泛型组合子中，用于投影调用表达式 `f(a1, ...)` 返回值的外部可达性视图。内部调用表达式按常规规则完成类型检查、约束求解与重载解析，但在运行时不发生任何执行，也不触发对仿射实参的消耗。
- **自定义具名视图与 `AsCell`**：自定义容器通过 `spec fn` 向外暴露稳定的逻辑视图（例如 `header`、`buffer`、`at_view`、`sub_view`），并可按语义决定是否实现 `AsCell` 协议，以控制该类型在规格上下文中的默认视图映射。

## 正式定义

### `AsCell` 协议与默认目标

`verification` 包（由默认 prelude `verification.prelude` 自动导出）定义了 `AsCell` 协议，将“某个类型作为内存效果操作数或可达性限定时默认指向哪一块存储区域”的决定权交给类型自身：

~~~flurry
pub trait AsCell {
    spec fn as_cell(self) -> verification.MemoryView;
}

impl AsCell for verification.MemoryView {
    spec fn as_cell(self) -> verification.MemoryView = self
}

impl AsCell for *T where T {
    spec fn as_cell(self) -> verification.MemoryView = self'refcell
}

impl AsCell for Slice<T> where T {
    spec fn as_cell(self) -> verification.MemoryView = self.data'refcell(0..self.len)
}
~~~

围绕 `AsCell` 协议，编译器严格执行以下规则：

1. **纯规格层执行**：`spec fn` 属于规格层，不生成任何 runtime 代码，也不受仿射资源消耗（`Once`）限制；在 `read(...)`、`write(...)`、`&e T` 中对同一个非 `Copy` 绑定反复引用不会消耗该绑定。
2. **明确目标引导的单步最浅层适配**：仅当表达式位于明确要求 `verification.MemoryView` 类型的规格上下文（例如 `read(e)`、`write(e)`、`kill(e)`、`sub_view(a, b)`、`separated(a, b)` 以及可达性限定 `&e T`）时，编译器按[接收者适配与隐式转换](../type/receiver-adaptation.md#ascell-目标引导适配规格层专属规则)执行单步最浅层 `AsCell` 适配——即直接检查表达式最外层类型是否实现 `AsCell`，绝不先行插入自动解引用。
3. **未实现 `AsCell` 的类型绝不默认退化为 `'cell`**：如果最外层类型未实现 `AsCell`，编译器直接拒绝并要求显式写出 `e'cell`、`e'reach` 或调用具名 `spec fn` 视图。

下表汇总了常见类型在 `verification.MemoryView` 目标位置上的行为差异与设计动机：

| 表达式与静态类型 | 是否实现 `AsCell` | 传入 `write(e)` / `&e T` 时的结果 | 显式指代其他区域的写法 | 设计意图 |
|---|---|---|---|---|
| `counter: u32`（如 `static var counter: u32 = 0`） | 否 | 编译拒绝（不隐式退化为 `'cell`） | `write(counter'cell)`（实际读写 `static var` 仍须在 `unsafe` 中） | 防止把纯标量值误当作内存地址或隐式取址 |
| `global_ptr: *i32`（如 `static var global_ptr: *i32`） | 是（命中 `*T`） | 规约为 `global_ptr'refcell`，指代目标 `i32` | 修改指针变量槽位本身须写 `write(global_ptr'cell)` | 明确区分“修改指针所指数据”与“改写指针变量本身” |
| `pp: **i32` | 是（命中 `*T`，`T = *i32`） | 仅停在最浅层，规约为 `pp'refcell`（内层 `*i32` 槽位） | 指向底层 `i32` 须显式写 `pp.*`（即 `pp.*'refcell`） | 避免多层指针静默穿透造成足迹错位 |
| `s: Slice<T>` | 是（命中 `Slice<T>`） | 规约为 `s.data'refcell(0..s.len)`（元素区间） | 修改切片描述符槽位须写 `s'cell` | 切片值作为只读/可变视图自然代表其覆盖的元素区间 |
| `ps: *Slice<T>` | 是（命中 `*T`） | 停在最浅层，规约为 `ps'refcell`（切片描述符槽位） | 指向元素区间须写 `ps.*`（命中 `Slice<T>`） | 正交区分“修改描述符的指针/长度”与“修改元素内容” |
| `v: Vec<T>` / `s: String` | **刻意不实现** | 编译拒绝 | 描述符槽位写 `v'cell`；堆缓冲区写 `v.buffer()` | 拥有型容器同时含栈上描述符与独立堆分配，默认选其一必致歧义 |
| `self: *Vec<T>`（容器方法接收者） | 是（命中 `*T`） | `self` 指代描述符本身（`self'refcell`） | 堆缓冲区显式写 `self.buffer()`，元素区间写 `self.sub_view(a, b)` | 令描述符读写与堆缓冲区读写/扩容终结在契约中一目了然 |

> [!IMPORTANT]
> 在规格表达式内部调用方法（例如在 `self: *Vec<T>` 上调用 `self.length()` 或 `self.buffer()`）仍按常规方法接收者规则自动解引用；只有当表达式本身直接交付给期望 `verification.MemoryView` 的参数或限定位时，才停在最浅层执行 `AsCell` 适配。两者完全正交。

### 目标身份与两层表示

`MemoryView` 是连接**资源图（$G_R$）**与**依赖图（$G_D$）**的区域地址标签。Flurry 严格分离**视图身份（View Identity）**与**状态/内容事实（State & Content Facts）**：

- 存活状态（`alive`）、初始化状态（`initialized`）、类型有效性（`valid_type`）以及当前存储值或内容版本，均**附着在视图身份之上，而不揉入视图身份本身**。
- 因此，对一个已存活的标量槽执行普通写入（`x = 42`）会推进其内容版本并撤销关于旧值的内容事实，但**不会改变**该存储槽位的 `MemoryView` 身份，也不会破坏仅依赖槽位存活（`Alive`）的指针。

为了在模块内精确分析与跨边界封装抽象之间取得平衡，视图身份在分析器中具有两层形态，并共享同一套集合代数——相等（`=`）、包含（`⊆`）、分离（`⊥`）、并集（`∪`）与空集（`∅`）：

#### 1. 具体基底（Grounded Region）

当区域的物理或逻辑归属完全可见时，视图展开为三元组 $R = (\rho,\ g,\ \pi)$：

- **$\rho$（`InstanceId` / `AllocId`）**：具体存储或分配实例的标识，对应某个静态槽、某次作用域进入时创建的栈槽、某次堆分配实例，或由调用方通过参数传入的符号分配实例。
- **$g$（`GenId`）**：生命周期世代号，用于严格区分 `kill` 之后在同一物理地址上发生的存储复用（例如 `realloc` 原地扩展、释放后重新分配到相同地址、或循环体下一次迭代重入同一栈帧槽位）。
- **$\pi$（`Path` / `Interval`）**：位于该 $(\rho, g)$ 内部的字段路径、枚举变体载荷路径，或半开元素区间 `[a..b)`；其中出现的动态下标或边界取视图建立时刻的符号快照值。

在具体基底上，视图身份是**外延的（extensional）**：只要两个视图表达式最终落到相同的 $(\rho, g, \pi)$，不论它们是直接通过原变量、通过别名指针，还是通过某个内联展开的辅助 `spec fn` 构造出来的，均表示同一块区域。

#### 2. 抽象符号视图（Abstract View）

当分析跨越私有字段封装边界或泛型 trait 接口边界时，视图不再向下展开，而是保持为带有调用快照的抽象符号项：

$$\text{ViewTerm}(\text{spec\_fn},\ \text{recv}@\sigma_0,\ \text{args}@\sigma_0)$$

例如 `vec.buffer()`、`map.node_value(key)`。这类抽象视图之间的包含关系（`⊆`）、分离关系（`⊥`）与包含层级，由该类型公开导出的 `lemma` 或在编译该类型模块时经核验导出的关系摘要提供。调用方无需知晓容器的内部指针字段布局即可完成跨边界推理。

#### 粗粒度来源根格（Root Lattice）

当契约只需描述粗粒度的来源上界，而不必绑定具体实例时，Flurry 提供七个来源根作为各自来源类别上的顶元上界：

| 来源根 | 语义范围 | 格内包含关系 | 典型用途 |
|---|---|---|---|
| `.constant` | 只读常量存储（编译期常量、字符串字面量等） | `.constant ⊆ .immortal` | 静态常量视图、只读查找表 |
| `.global` | 程序全局静态存储（静态变量与全局分配器句柄） | `.global ⊆ .immortal` | `static` / `static var`、`DefaultAllocator.default` |
| `.immortal` | 独立于当前栈帧、伴随整个程序生命期存活的根上界 | 包含 `.constant` 与 `.global` | `reach_static(x)`（`sub_view(x'reach, .immortal)`） |
| `.heap` | 动态堆分配区域上界 | 独立类别（不满足 `⊆ .immortal`） | 通用堆容器与堆分配器契约上界 |
| `.local` | 栈帧局部变量存储上界 | 独立类别（不满足 `⊆ .immortal`） | 局部栈槽粗粒度上界；不同调用的局部存储不可混同 |
| `.tls` | 线程局部存储上界 | 独立类别（不满足 `⊆ .immortal`） | 线程局部缓冲与每线程状态 |
| `.external` | 当前抽象边界之外的外部世界状态上界 | 独立类别（不满足 `⊆ .immortal`） | I/O、FFI、外部队列与跨通道逃逸边界 |

> [!CAUTION]
> 禁止使用关键字 `.static` 作为来源根。表达“独立于当前栈帧、程序生命期存活”的上界统一使用 `.immortal`（涵盖 `.constant` 与 `.global`）。

#### 统一的多项式时间关系闭包

验证器通过统一的多项式时间关系闭包算法，同时求解两大基础关系原语 `sub_view(a, b)`（$a \subseteq b$）与 `separated(a, b)`（$a \perp b$）。其核心代数公理汇总如下：

| 关系与公理名称 | 形式化表述 | 说明与工程意义 |
|---|---|---|
| 包含自反律 | $a \subseteq a$ | 任意视图始终包含自身 |
| 包含传递律 | $a \subseteq b \land b \subseteq c \Rightarrow a \subseteq c$ | 支撑“元素 $\subseteq$ 子区间 $\subseteq$ 整块缓冲区 $\subseteq$ `.heap`”的层级推导 |
| 空视图最小律 | $\emptyset \subseteq a$ 且 $\emptyset \perp a$ | 空视图 `empty_view()` 被任意视图包含，且与任意视图分离 |
| 并集分解与合成 | $(a \cup b) \subseteq c \iff a \subseteq c \land b \subseteq c$ | 统一处理分支合并、多参数 `&a &b T` 与复合足迹 |
| 根格闭合 | `.constant ⊆ .immortal`、`.global ⊆ .immortal` | 自动连通 `reach_static` 与常量/全局存储契约 |
| 分离对称律 | $a \perp b \iff b \perp a$ | 分离关系无方向性，写入与读取双方对称核验 |
| 分离并集律 | $(a \cup b) \perp c \iff a \perp c \land b \perp c$ | 与整体分离等价于与各个组成部分分别分离 |
| 分离向下单调律 | $a \subseteq a' \land b \subseteq b' \land a' \perp b' \Rightarrow a \perp b$ | 只要父区域（如两块独立缓冲区或两个不重叠字段）分离，其任意子视图自动分离 |

#### 两层形态的协同工作流程

在跨模块分析中，具体基底与抽象符号视图并非割裂的两套系统，而是通过受控的边界切换协同工作：

1. **模块内部核验（展开为 `Grounded`）**：在容器实现模块内部，私有指针字段 `data`、`len`、`cap` 可见，编译器将 `self.buffer()`、`self.at_view(i)` 自动展开为具体基底 `self.data.*'refcell(0..self.len.*)` 与 `self.data.*'refcell(i)`，直接检查方法体是否遵守声明的 `outcomes`，并自动核验公开关系摘要（例如 `i < self.len.* => sub_view(self.at_view(i), self.buffer())`）。
2. **模块外部消费（冻结为 `Symbolic`）**：在调用方模块中，容器私有字段不可见，视图表达式停止展开并保留为 `ViewTerm`。调用方仅消费模块导出的 `sub_view`、`separated` 摘要与公开 `lemma`，无需感知容器底层是连续数组、分段块还是内联小缓冲。

#### 基数标记与源码出处

每个进入分析器的视图身份还附带两项元信息：

- **基数标记（`Singleton` vs `Summary`）**：
  - `Singleton` 表示该视图确定对应运行时**恰好一个**具体存储实例，允许对其执行**强更新（strong update）**（例如覆写后用新依赖完全替换旧依赖）与精确所有权转移。
  - `Summary` 表示该视图可能汇总了**多个**动态实例（例如循环历史迭代分配集合，或容器中的全元素集合），对 `Summary` 写入只能执行**弱更新（weak update）**（合并新旧依赖，不能消去原有依赖）。
- **源码出处（`Provenance`）**：记录该视图在源码中的构造表达式与位置，**仅服务于错误诊断与修复建议回溯，绝不参与外延等价或包含/分离判定**。

编译器严格区分“存放指针的槽位”、“指针所指分配”以及“分配中的子区间”。读取容器描述符字段（如 `len` 或 `cap`）绝不等同于读取缓冲区中的全部元素；修改哈希表或树的索引数组也不必然搬动或终结彼此独立的堆节点。

### 分离性与封装边界

任意两块区域要成立分离关系 $a \perp b$，必须具备严格的对象身份、布局或区间证据，绝不能凭直觉或命名差异臆断。

下表清晰区分合法的分离依据与非法的伪证据：

| 类别 | 具体情形 | 是否构成合法分离证据 | 原因与补充要求 |
|---|---|---|---|
| **合法依据** | 已证明互不重叠的结构体字段（如 `s.left` 与 `s.right`） | 是 | 由结构体具体布局证明字段字节范围不相交 |
| **合法依据** | 同一有效数组/缓冲区中的不相交元素或区间（如 `[0..mid)` 与 `[mid..len)`，或 `first != second`） | 是 | 由有效下标与半开区间不相交条件推出 |
| **合法依据** | 已核验契约交付的独立分配或稳定节点 | 是 | 不同的 `AllocId` 或不同稳定节点身份天然分离 |
| **非合法依据** | `union` 中的不同字段名 | **否** | `union` 成员共享同一底层存储，字段名不同不保证存储分离 |
| **非合法依据** | 容器查找传入不同键（如 `k1 != k2` 时的 `map.get(k1)` 与 `map.get(k2)`） | **否** | 不同 key 是否映射到独立存储取决于容器自身实现与公开 `lemma`，不自动成立 |
| **非合法依据** | 零大小类型（ZST）、共享位域或重叠表示 | **否** | 零大小对象可共享同一地址，共享位域落于同一机器字，仅凭数值地址不等无法确立语义分离 |

关于区间与字节映射的额外边界规则：

- **半开区间边界**：使用 `[begin..end)` 半开区间表达切分时，分割点 `mid` 可以等于 `begin` 或 `end`（即允许其中一侧为空区间）。空区间 `[k..k)` 是合法的视图描述，但它不包含任何可解引用元素。
- **元素区间到字节区间的映射**：将逻辑元素区间转换为底层字节偏移区间时，必须同时证明元素尺寸（`sizeof`）、对齐要求与地址乘法/加法均不溢出，且结果位于目标有效分配边界之内。

关于 `spec fn` 展开的**可见性/封装边界**：

- **封装内部（私有字段可见的模块内）**：编译器自动将 `spec fn` 展开为底层的具体 `'cell` / `'refcell` 基底，以便核验容器方法实现是否遵守声明契约，并验证导出给调用方的 `sub_view` / `separated` 关系摘要。
- **封装外部（跨私有字段或跨泛型 trait 边界）**：`spec fn` 停止展开，保持为抽象符号视图 `ViewTerm`。这一边界既保护了封装性，又确保库作者在保持公开视图关系不变的前提下调整内部存储布局时，不会破坏下游调用方的验证稳定性。

### 快照位置

同一个视图表达式在不同程序点求值可能对应不同的字段值或分配世代。Flurry 按调用边界固定各子句的求值快照，杜绝跨状态重新解释：

| 规格位置 | 求值快照 | 语义说明 |
|---|---|---|
| `requires` 前置条件 | 调用入口快照 $\sigma_0$ | 检验调用方进入函数时必须满足的状态与视图关系 |
| `outcomes` 效果足迹 | 调用入口快照 $\sigma_0$ | 描述本调用影响的目标区域；其中的长度、指针等均固定为入口值 |
| `ensures` 后置条件 | 对应出口快照 $\sigma_1$ | 描述函数返回时的状态；若需引用入口值，必须显式使用 `'old` |
| 结果返回区域（如 `&r T`） | 实际返回分支交付时刻 | 仅在实际交付返回值的分支上绑定；提前以错误或发散结束的分支不凭空求值结果选择器 |

这一快照规则解决了两类核心工程问题：

1. **追加写入的精确位置**：例如向动态数组末尾追加元素时，`outcomes` 中的写入目标可以写作 `self.at_view(self.length())`。由于 `outcomes` 固定在入口快照 $\sigma_0$，`self.length()` 精确指代调用前的末尾槽位，而不会被调用后已经加 1 的新长度重新代入。
2. **跨扩容的世代隔离**：已返回的视图一旦在交付时刻绑定到具体的 $(\rho, g_0, \pi)$，绝不会因为下一次调用修改了容器状态而被重新解释。例如在 `vec.push` 触发扩容前后分别调用 `vec.at(0)`：前者绑定旧世代 `g0`（扩容执行 `kill(old_buffer)` 后立即失效），后者绑定新世代 `g1`（继续有效），两者绝不混淆。

### 自定义视图的保证

容器作者可以通过具名 `spec fn` 视图隐藏底层物理偏移、容量策略或分段存储细节，仅向调用方公开清晰稳定的字段、元素或区间关系（例如 `header()`、`buffer()`、`sub_view(begin, end)`）。

然而，**视图名称本身不构成任何正确性证明**：

- 声明一个名为 `buffer` 或 `disjoint_slot` 的 `spec fn`，并不自动证明它的地址在操作前后稳定，也不自动证明它与其他视图互不重叠；这些性质必须由容器实现在封装边界内通过具体基底核验，或由 `verified` 证明后作为关系摘要导出。
- 视图构造表达式本身位于规格层，其中的动态下标以符号项参与推理；而为真实执行生成的寻址、读取或边界检查代码仍按正常的运行时内存效果与安全规则核验，绝不允许借由视图构造隐藏任何未经检查的副作用。

## 常见示例

### 精确字段足迹跨过调用边界

~~~flurry
struct Counters {
    left: i32,
    right: i32,

    pub fn clear_right(*self)
    where outcomes write(self.right)
    {
        self.right.* = 0;
    }

    pub fn reset_all(*self)
    where outcomes write(self)
    {
        self.left.* = 0;
        self.right.* = 0;
    }
}

fn preserve_left(counters: *Counters) -> i32 {
    let left = counters.left;
    counters.clear_right();
    left.*
}

fn lose_left_precision(counters: *Counters) -> i32 {
    let left = counters.left;
    asserts left.* == counters.left.*;
    counters.reset_all();
    -- reset_all 声明了 write(self)，覆盖整个 Counters 存储槽，
    -- 因此先前关于 left.* 的内容事实失效（虽然 left 指向的标量槽依然 Alive）。
    left.*
}
~~~

在 `clear_right` 的 `outcomes` 中，`self.right` 的静态类型为 `*i32`，位于 `verification.MemoryView` 目标位置上，因此命中 `*T` 的 `AsCell` 目标引导适配，规约为 `self.right'refcell`。在 `preserve_left` 中，编译器结合 `Counters` 的结构体字段布局（`separated(counters.left, counters.right)`）与 `clear_right` 的精确足迹，无需展开方法实现体即可证明 `left` 指向的区域未被修改且内容事实保持有效。相对地，`reset_all` 将足迹扩大为 `write(self)`（覆盖整个对象），调用方自然失去对 `left` 内容保持不变的静态精度。

### 指针槽位、标量槽位与目标区域的精确区分

~~~flurry
static var total: i32 = 0;
static var target_ptr: *i32 = total.ref;

pub unsafe fn bump_total()
where outcomes read(total'cell) and write(total'cell)
{
    total += 1;
}

pub unsafe fn write_through_global()
where outcomes read(target_ptr'cell) and write(target_ptr)
{
    target_ptr.* = 9;
}

pub unsafe fn retarget_global(next: *i32)
where outcomes write(target_ptr'cell)
{
    target_ptr = next;
}
~~~

上述三个函数精准展示了 `AsCell` 最浅层适配与显式 `'cell` 的边界：

- `total` 的类型是 `i32`，未实现 `AsCell`，因此访问其存储槽必须显式写作 `total'cell`；
- `target_ptr` 的类型是 `*i32`，实现了 `AsCell`：在 `write_through_global` 中，`write(target_ptr)` 经 `AsCell` 规约为 `target_ptr'refcell`（写入它指向的 `i32`），而读取全局指针变量槽位本身以获取地址则必须显式写 `read(target_ptr'cell)`；
- 在 `retarget_global` 中，修改的是 `target_ptr` 变量槽位中保存的地址本身，并未写入其原目标 `i32`，因此足迹是 `write(target_ptr'cell)` 而非 `write(target_ptr)`。

相对地，下面两类写法会被编译器明确拒绝：

~~~flurry
-- 拒绝：i32 未实现 AsCell，不能在 MemoryView 位置隐式退化为 total'cell。
pub unsafe fn bad_missing_cell()
where outcomes write(total)
{
    total = 1;
}

-- 拒绝：(1i32 + 2i32) 是纯右值临时表达式，不是可寻址位置，不可取 'cell。
pub spec fn bad_rvalue_cell() -> verification.MemoryView {
    (1i32 + 2i32)'cell
}
~~~

### 拥有型容器的描述符与堆缓冲区分层视图

~~~flurry
struct IntSlab {
    data: *i32,
    len: usize,

    pub spec fn buffer(*self) -> verification.MemoryView {
        self.data.*'refcell(0..self.len.*)
    }

    pub spec fn at_view(*self, index: usize) -> verification.MemoryView {
        self.data.*'refcell(index)
    }

    pub fn set_at(*self, index: usize, value: i32)
    where requires index < self.len.*,
        outcomes read(self) and write(self.at_view(index))
    {
        -- 在封装内部，self.at_view(index) 展开为 self.data.*'refcell(index)
        -- 并自动满足 sub_view(self.at_view(index), self.buffer())。
        unsafe {
            std.ptr.write(self.data.*.offset(index), value);
        }
    }
}
~~~

拥有型容器 `IntSlab` 刻意不实现 `AsCell`。在 `*IntSlab` 方法上，`read(self)` 命中 `*T` 的 `AsCell`，精确指代描述符槽位（`data` 与 `len` 字段），而 `write(self.at_view(index))` 指代堆缓冲区中的单个元素槽位。跨出定义模块后，`self.buffer()` 与 `self.at_view(index)` 保持为抽象符号视图，调用方依据导出的包含与分离关系（如 `index1 != index2` 时 `separated(s.at_view(index1), s.at_view(index2))`）进行推理，不受内部字段重构影响。

### 动态下标需要明确的不等关系

~~~flurry
pub fn write_distinct(values: *Array<i32, n>, first: usize, second: usize) -> i32
where n: usize,
    requires first < n and second < n and first != second,
    outcomes write(values.*[first]'cell) and write(values.*[second]'cell)
        and read(values.*[first]'cell)
{
    values.*[first] = 11;
    values.*[second] = 22;
    values.*[first]
}
~~~

由 `i32` 布局、合法下标（`first < n`、`second < n`）以及显式不等前提 `first != second`，编译器建立 `separated(values.*[first]'cell, values.*[second]'cell)`，从而证明第二次写入不会覆盖第一次写入的槽位，最终返回值确定为 `11`。如果不提供 `first != second`，函数体顺序执行本身仍然安全合法，但编译器必须按可能重叠保守处理，不能保证返回值恒为 `11`。

### 已取得的指针不跟随索引变量

~~~flurry
test {
    var values: Array<i32, 2> = [3, 5];
    var index = 0usize;
    let selected = values[index].ref;
    index = 1usize;
    values[index] = 9;
    println("{}", selected.*);
}
~~~

程序输出 `3`。`selected` 在取址时刻已经快照绑定到 `values[0]` 对应的具体基底 $(\rho_{\text{values}}, g_0, [0])$，而不是一个在后续解引用时重新读取 `index` 变量的延迟选择器。随后将 `index` 改为 `1` 并写入 `values[1] = 9`，作用区域与 `selected` 指向的 `[0]` 完全分离，因此 `selected.*` 保持原值 `3` 且有效。

### 半开区间切分、空区间与快照位置（`'old`）

下面的示例展示了半开区间 `[0..mid)` 与 `[mid..len)` 的分离性，以及 `outcomes` 入口快照 $\sigma_0$ 与 `ensures` 出口快照 $\sigma_1$ 的区别：

~~~flurry
struct Buffer {
    data: *i32,
    len: usize,
    cap: usize,

    pub spec fn length(*self) -> usize { self.len.* }

    pub spec fn sub_view(*self, begin: usize, end: usize) -> verification.MemoryView {
        self.data.*'refcell(begin..end)
    }

    pub spec fn at_view(*self, index: usize) -> verification.MemoryView {
        self.data.*'refcell(index)
    }

    pub fn push_in_place(*self, value: i32)
    where requires self.length() < self.cap.*,
        outcomes read(self) and write(self.len) and write(self.at_view(self.length())),
        ensures self.length() == self.length()'old + 1
    {
        let idx = self.len.*;
        unsafe {
            std.ptr.write(self.data.*.offset(idx), value);
        }
        self.len.* = idx + 1;
    }
}
~~~

请重点观察 `push_in_place` 的两个子句：

- **`outcomes` 按入口快照 $\sigma_0$ 解释**：`write(self.at_view(self.length()))` 中的 `self.length()` 取调用进入时的旧长度 `idx`，精确描述本次写入的是新追加的槽位；它绝不会被出口处已经加 1 的新长度重新代入。
- **`ensures` 按出口快照 $\sigma_1$ 解释**：`self.length()` 指代返回后的新长度，而 `self.length()'old` 显式回指入口长度。
- **半开区间边界**：对于任意满足 `0 <= mid and mid <= len` 的切分点，`sub_view(0, mid)` 与 `sub_view(mid, len)` 恒满足 `separated`；当 `mid == 0` 或 `mid == len` 时，其中一侧退化为空区间 `[0..0)` 或 `[len..len)`，它是合法的视图描述（与任意区域分离），但不包含任何可解引用元素。

### 反例：`union` 不同字段名不构成区域分离

~~~flurry
union RawWord {
    as_u32: u32,
    as_f32: f32,
}

-- 拒绝：RawWord 为 union，as_u32 与 as_f32 共享同一存储区域，
-- 编译器不能建立 separated(word.as_u32, word.as_f32)。
unsafe fn bad_union_disjoint(word: *RawWord)
where requires separated(word.as_u32, word.as_f32)
{
    word.as_u32.* = 0u32;
}
~~~

即使 `as_u32` 与 `as_f32` 在源码中拥有不同字段名、不同静态类型，由于它们属于同一个 `union`，底层字节区间完全重叠，编译器绝不将其视为分离视图。同理，对于零大小类型（ZST）数组或共享位域，也不能仅凭逻辑成员名不同或运行时地址数值比较来主张区域分离。

### 高阶回调与 `'call_view` / `'reach` 组合

~~~flurry
pub fn project_optional(item: ?T, f: fn(T) -> U) -> &(item match {
    value? => f(value)'call_view,
    null => empty_view(),
}) ?U
where T, U
{
    item match {
        value? => f(value),
        null => null,
    }
}
~~~

在返回类型中，`f(value)'call_view` 在规格层投影回调 `f(value)` 返回值的外部可达性视图，既不执行运行时调用，也不消耗仿射参数 `value` 或 `f`。当调用方传入返回静态视图或独立标量的回调时，该投影化简为对应精确视图；当回调依赖外部缓冲区时，外部依赖通过签名无损传导给调用方。

## 与相邻规范的交互

| 相关章节 | 与内存视图的衔接点 |
|---|---|
| [接收者适配与隐式转换](../type/receiver-adaptation.md#ascell-目标引导适配规格层专属规则) | 定义 `verification.MemoryView` 目标位置上的单步最浅层 `AsCell` 适配规则 |
| [内存效果](memory-effects.md) | 将 `MemoryView` 作为 `read` / `write` / `kill` / `move` / `connect` 的区域操作数，驱动资源图与依赖图转移 |
| [可达依赖与有效性](reachability.md) | 通过 `&r T`、`value'reach`、`sub_view` 与 `separated` 管理视图的存活、布局稳定与跨作用域逃逸边界 |
| [契约、推导与验证](contracts-and-verification.md) | 规定 `requires` / `outcomes` / `ensures` 的快照绑定、有预算区间算术与 `verified` 关系导出 |
| [运行时纯度](runtime-purity.md) | 借助视图分离性（`separated`）与内容版本界定 P2/P3 稳定区间以及写操作重排的合法条件 |
| [指针与访问](pointers.md) | 规定原始指针字段投影、顺序别名模型与解引用合法性前提 |

## 与 Rust / Zig / C / C++ 的关键差异

- **与 Rust 的对比**：Rust 依靠借用检查器的字段分离分析（field splitting）以及标准库提供的切片分割 API（如 `split_at_mut`），在类型层面通过独占引用取得不重叠区域，参见 [Rust 字段与切片分离](https://doc.rust-lang.org/nomicon/borrow-splitting.html)。Flurry 同样支持字段与区间分离，并进一步通过 `MemoryView` 与区域足迹将这种“只改一部分、保持另一部分”的关系直接带过任意函数调用与接口边界，而无需强迫所有共享/分段访问都编码为独占可变引用。
- **与 C 的对比**：C 的 `restrict` 限定是一种对指针别名关系的整体承诺，要求程序员自行保证在作用域内通过该指针访问的对象不经由其他指针别名修改，而无法从两个普通指针或两个具名字段自动建立可组合的局部足迹证据。Flurry 的分离性建立在可验证的身份、布局、区间与契约摘要之上。
- **与 C++ 和 Zig 的对比**：C++ 的 `std::span` 与 Zig 的 slice 在运行时表达了一段连续元素的起始地址与长度范围，但范围类型本身并不携带“它与另一个范围互不重叠”或“某次操作只修改描述符而不触及元素”的静态分离证据。Flurry 将范围的运行时表示与规格层 `MemoryView` 身份明确关联，使范围切分能够直接驱动验证与优化。

## 运行时实现设计引导

内存视图属于规格层抽象，本身不会在运行时生成额外对象或元数据表。编译期区域描述在需要对应到真实执行代码时，直接降级为普通的基址、偏移与长度算术。

编写涉及偏移或区间的运行时实现（尤其是 `unsafe` 底层容器与分配器代码）时，必须遵守以下安全边界：

1. **先校验再形成地址**：需要运行时检查时，必须先完成索引范围、容量边界、整数溢出以及目标有效性的全部核验，之后才计算并形成可使用的目标指针。
2. **禁止先溢出后补证**：范围检查绝不能先执行可能发生回绕溢出的地址加法（如 `ptr + offset`），再把溢出后的数值拿去和上界比较以试图证明安全；溢出前置条件必须在数学整数域或受检算术中先确立。
3. **空区间的安全构造**：空区间 `[k..k)` 允许作为合法的逻辑描述与空切片存在，但运行时不得通过解引用首元素再取址的方式构造空区间指针，应使用合法基址与零长度或专用空表示构造。

## 编译器实现引导

编译器将所有源码级视图表达式规范化为统一的分析记录：

~~~text
ViewIdentity =
  Grounded(instance_id, gen_id, path_or_interval)
  | Reach(value)
  | Symbolic(spec_fn, receiver_at_snapshot, args_at_snapshot)
  | CallView(call_site)
  | Union(ViewIdentity*) | Empty | RootTop(root_kind)

ViewRecord = (ViewIdentity, cardinality: Singleton | Summary, provenance)
~~~

视图分析与规范化管线按以下六个阶段执行：

1. **`AsCell` 单步最浅层适配**：仅在目标类型明确为 `verification.MemoryView` 的规格上下文中执行单步最浅层 `AsCell` 解析；若最外层类型缺少 `AsCell` 实现且用户未显式写出 `'cell`、`'reach` 或具名视图，立即报出清晰诊断，绝不隐式降级或自动解引用。
2. **按封装边界受控展开 `spec fn`**：检查调用点是否对目标类型的私有字段具有可见性；在封装内部展开为具体 `Grounded(...)` 基底用于实现核验与关系摘要导出，跨过封装边界或泛型 trait 边界时立即停止展开，保留为 `Symbolic(...)`。
3. **按子句语义固定快照**：在 `requires` / `outcomes` 处以入口快照 $\sigma_0$ 固定 `instance_id`、`gen_id` 与动态下标符号值，在 `ensures` 处以出口快照 $\sigma_1$ 固定（`'old` 回指 $\sigma_0$），防止后续状态更新导致旧视图被错误重新绑定；始终保持内容事实与视图身份正交，不将值内容揉入 `ViewIdentity`。
4. **外延等价与关系闭包求解**：在具体基底上依据 $(\rho, g, \pi)$ 判定外延等价，结合结构体布局路径、区间算术关系、根格层级与接口导出的 `lemma`，以多项式时间闭包算法判定 `sub_view` 与 `separated`。
5. **区分基数执行强/弱更新**：仅当写入目标为精确的 `Singleton` 位置时执行强更新（替换依赖并精确更新内容版本）；面对 `Summary` 节点或无法证明分离的未知重叠区域，一律保守执行弱更新与事实合并。
6. **基于 `provenance` 的人类可读诊断**：在报告视图冲突、越界、悬垂或缺少分离依据时，沿 `ViewRecord.provenance` 回溯源码构造表达式与行列位置，向用户呈现具体源码片段与可操作修复建议，不直接裸露内部 `instance_id` / `gen_id` 编号。
