# 增量编译加速架构与语言局部性约束

**语言：** [English](../../../../docs/compilation/incremental-architecture.md) · 简体中文

> [!NOTE]
> 本文沉淀 Flurry 增量编译加速策略的架构结论与配套的语言层面局部性约束。具体底层查询协议、失效验证及当前纯 FCU 与 `.flimg` 缓存实现状态见[增量查询与诊断](incremental-queries.md)。底层内存/磁盘同构布局与并行调度见[DOD 数据布局、同构持久化与并行化](dod-and-parallelism.md)，其余后续专题（编译期/`build` 受管副作用统一模型、Streaming Service）将在此架构基础上继续展开。

---

## Intro

一门编程语言的增量编译性能上限，**首先由语言自身的语义局部性决定，其次才由编译器的缓存与调度算法决定**。如果语言语义放任工程任意角落向全局注入隐式依赖——例如允许跨模块链式通配重导出、允许不受局部性约束的全局游离 `impl`、允许函数体内的宏跨出大括号改写顶层签名、或者允许全包开放集合反射——那么无论底层增量查询引擎设计得多精巧，一次微小编辑都会在依赖图上引发连锁失效，退化为大面积全量重算。

Flurry 采用 **推拉混合（Push-Pull）调度 + 分层缓存边界 + 早期截断（Early Cutoff）** 的五级增量过滤漏斗，同时在语言设计层面确立一组克制而统一的局部性约束，从源头上把“全包集合级隐式依赖”压缩为**点对点显式槽位**或**静态可数的局部子树**，为大型工程的毫秒级增量反馈奠定语义基石。

---

## 一、核心设计原则

> **所有跨边界语义连接，要么是显式具名的点对点 `ExportSlot` 边（普通声明、`impl:name`、`derive:name` 及显式 `pub use` 重导出），要么被严格封锁在静态可数的局部子树内（匿名 `impl` / `derive` / `open fn` / 默认 `deriver`）。编译器必须能够建立不会被工程另一头无关代码隐式破坏的稳定依赖连接。**

这一原则贯穿整个语言设计与编译器前端：凡是跨文件、跨模块或跨包建立的依赖，都必须具备精确且可静态定界的失效边界，绝不允许无界扫描。

---

## 二、推拉混合架构与五级增量过滤漏斗

### 1. 两阶段推拉调度与分层缓存边界

相较于纯推送架构（缺少按需计算截断边界、全局可变池难以无锁并发）与纯拉取架构（每次查询都需要沿整条依赖路径递归校验、过细粒度的持久化节点导致常驻内存膨胀），Flurry 将**变更传播**与**按需重算**解耦为两个阶段，并严格限定持久化缓存边界：

- **Push 阶段（仅推送轻量脏标记，绝不触发重计算）**：当源码变更在局部定位出变动声明后，引擎仅沿紧凑的反向依赖边向下游节点推送 2-bit 的 `Maybe-Dirty` 状态标记，整个过程不触发任何类型检查、elaboration、comptime 求值或代码生成，耗时极低。
- **Pull 阶段（按需拉取 + 早期截断 Early Cutoff）**：当 CLI 构建或 IDE 光标查询请求某个目标节点时，引擎自顶向下按需拉取其前置依赖。遇到 `Maybe-Dirty` 节点时，优先重算该节点对外暴露的接口指纹（例如 `HeaderHirHash` 或 `FnVerificationSummary` 哈希）；只要对外指纹与旧值一致，立即触发 **Early Cutoff** 将该节点恢复为 `Clean`，彻底阻断下游整棵子树的级联重算。
- **粗细适中的三层持久化边界 vs 线程局部一次性 Arena**：
  - 仅在 **文件语法树**、**顶层声明公开签名/头部** 与 **函数级 IR / 验证摘要** 这三个语义稳定且体积适中的边界层保留持久化缓存与依赖边；
  - 函数体内部的细粒度过程（双向 elaboration、活动推断变量、waiter、候选试探事务、控制流分析与寄存器分配）全部在独立工作线程的线性分配器（Bump Arena）内运行，产出冻结的函数级边界产物后直接将 Arena 游标归零释放内存，彻底消除细粒度缓存膨胀。

### 2. 五级增量过滤漏斗

每一次增量编译请求都从最粗的包级拓扑开始，沿五级漏斗逐层过滤与早期截断，尽早把未变更的工作挡在昂贵阶段之外：

```mermaid
flowchart TD
    S1["Stage 1：包级变更检查<br/>拓扑 / TargetData / build.* / 闭上游快照"] -->|"仅变更包"| S2["Stage 2：包内 FS 检查<br/>区分目录树变更 vs 已有文件内容修改"]
    S2 -->|"仅变更文件"| S3["Stage 3：源码级 Diff<br/>TopLevelSpanTable 局部重 parse 与宏缓存"]
    S3 -->|"仅受影响项"| S4["Stage 4：AST 级 Hash<br/>剥离空白/注释/绝对偏移，分 HeaderAstHash 与 BodyAstHash"]
    S4 -->|"仅 Header 变才改 ExportSlot/ImplSlot"| S5["Stage 5：HIR 级 Hash<br/>绑定稳定 DefId，分 HeaderHirHash 与 BodyHirHash"]
    S5 -->|"不透明体 Header 未变 → 强 Early Cutoff"| C1["下游全部保持 Clean"]
    S5 -->|"透明体 Body 变更 → Push Maybe-Dirty"| C2["Pull 求值结果未变 → 二次 Early Cutoff"]
```

```text
Stage 1: 包级变更检查   ── 依赖拓扑、目标平台、受追踪 build 配置键、闭上游包 Merkle 快照
   ↓（仅变更包进入）
Stage 2: 包内 FS 检查   ── 区分“目录树/文件增删（改模块拓扑）”与“仅已有文件内容变更”
   ↓（仅变更文件进入）
Stage 3: 源码级 Diff    ── 定位改动字节区间 → 决定重跑哪些宏、重 parse 哪些顶层项
   ↓（仅受影响项进入）
Stage 4: AST 级 Hash    ── 剥离空白/注释/绝对位置，分 HeaderAstHash 与 BodyAstHash 截断
   ↓（仅 Header 变更才更新 ExportSlot / ImplSlot，再做增量 Resolve）
Stage 5: HIR 级 Hash    ── 绑定稳定 DefId 后，分 HeaderHirHash 与 BodyHirHash 截断下游
```

要使五级漏斗在真实编辑场景下真正生效，每一级都必须守住对应的工程不变量：

| 漏斗层级 | 核心拦截机制 | 典型截断场景 |
|---|---|---|
| **Stage 1：包级变更** | 比对包拓扑、`TargetData`、本包受追踪 `build.*` 配置键与闭上游包快照指纹 | 未改动上游包（含全部 sysroot）整体零重算，直接 `mmap` 复用 |
| **Stage 2：包内 FS** | 区分文件增删/改名与既有文件内容修改 | 仅修改已有文件内容时，跳过模块树重建与全包目录扫描 |
| **Stage 3：源码 Diff** | 维护 `TopLevelSpanTable` 字节区间表，配合局部重 parse 与宏展开缓存 | 编辑单个函数体且未破坏括号平衡时，仅重 parse 该函数，其余顶层项直接平移复用 |
| **Stage 4：AST Hash** | 剥离注释、空白与绝对 `BytePos`（改用项内相对偏移 `SpanMap`），分离 `HeaderAstHash` / `BodyAstHash` | 文件头部加注释/空行实现零失效；改函数体仅变 `BodyAstHash`，不触碰符号表与 `ImplSlot` |
| **Stage 5：HIR Hash** | 增量解析归一为稳定 `DefId`，再分 `HeaderHirHash` / `BodyHirHash` 及透明/不透明体分流 | 调整声明顺序、改 `use ... as` 别名或等价语法糖完全截断；改不透明 `pub fn` 函数体在调用点零重算 |

各关键层级的具体落地细节如下：

1. **Stage 3（源码级 Diff → 局部宏展开与局部重 parse）**：
   - 每个源文件维护轻量的顶层项字节区间表（`TopLevelSpanTable`）。当编辑产生的字节改动完全落在单个顶层项内部且括号平衡未遭破坏时，解析器只重新 parse 该顶层项，同文件内其余未变动顶层项直接复用 AST（仅调整顶层基址偏移）。
   - 模板宏 `define` 发生修改时，仅影响同文件内其定义之后实际引用了对应 `$name` 的项；顶层构造宏在其输入 token、宏实现闭包以及受管外部输入均未变化时，直接命中展开缓存跳过重新执行。
2. **Stage 4（AST 级 Hash：相对偏移 + 头体分离）**：
   - **AST 语义哈希严格剥离注释、空白与文件绝对字节偏移（`BytePos`）**。所有源码位置信息独立保存在冷侧表 `SpanMap` 中，且顶层项内部统一采用相对于该项起点的相对偏移——彻底防止在文件开头插入一行注释或空行就导致全文件所有后续声明哈希雪崩。
   - 每个顶层项在 AST 阶段即分离计算 `HeaderAstHash`（签名、可见性、`where` 子句、`outcomes`、结构体字段、`impl` 头部）与 `BodyAstHash`（函数或方法体）。仅 `BodyAstHash` 变化时，跳过全部模块符号表与 `ImplSlot` 更新，直接进入该单函数的 HIR lowering。
3. **Stage 5（HIR 级 Hash：消除拼写噪声 + 透明/不透明体分流）**：
   - 经过基于 `ExportSlot` 与 `ImplSlot` 的增量名字解析、全部路径归一为稳定 `DefId` 之后，仅调整声明书写顺序、更改 `use ... as` 局部别名或替换为等价语法糖的编辑，会在 HIR 哈希层被彻底截断。
   - HIR 层进一步区分两类函数体的下游传播策略：
     - **不透明体（普通非泛型 `pub fn`、`pub impl` 方法）**：只要 `HeaderHirHash` 未变即触发强 Early Cutoff，下游所有调用点的 elaboration、类型检查与内存效果验证全部维持 `Clean`；
     - **透明体（`comptime fn`、`quote fn`、`inline fn`、泛型函数体，以及依赖体推导的同模块私有函数）**：`BodyHirHash` 变化会向直接引用者推送 `Maybe-Dirty`；但到了 Pull 阶段，如果实际求值或推导结果并未改变（例如 `pure comptime fn` 对相同输入依然产出相同的 `Type`），则在求值结果层执行二次 Early Cutoff，继续阻断更远下游的重算。

---

## 三、面向增量加速的六项语言局部性约束

### 1. 公开接口自包含（禁止跨公开边界的函数体自动推导）

- 所有 `pub fn`、`open fn` 与 `trait` 方法接口**严禁应用基于函数体的自动推导**，必须在公开签名中完整显式声明参数/返回类型、返回可达性依赖（省略 `&...` 即明确承诺不依赖输入内存视图）以及内存效果契约（详见[内存效果：接口边界、默认规则与写法优化](../resource-management/memory-effects.md#46-接口边界默认规则与写法优化)与[可达依赖：接口边界与推导边界](../resource-management/reachability.md#接口边界与推导边界)）。
- 私有函数与局部闭包的自动推导严格封闭在同模块内部，绝不穿透公开模块接口。
- 所有活动推断变量、waiter 与候选事务封闭在单函数体局部 Arena 中，不跨顶层声明泄露。

对比公开接口与模块内私有函数的增量失效边界：

```flurry
-- 公开函数：签名完整声明类型与写入效果，修改函数体不改变 HeaderHirHash
pub fn bump_counter(counter: *u32) -> u32
where outcomes write(counter)
{
    let next = counter.* + 1u32;
    counter.* = next;
    next
}

-- 私有辅助函数：可依赖同模块内局部推导，但影响严格封锁在本模块之内
fn local_offset(x: u32) -> u32 {
    x + 2u32
}
```

### 2. `glob import`：禁止通配重导出，保留局部通配与负依赖

- **禁止跨模块链式通配重导出（禁止 `pub use A.*;`）**：任何公开重导出（包括 `prelude` 模块）必须显式列出重导出符号清单（例如 `pub use A.{Foo, Bar};`）。这保证了单趟扫描即可闭合任意模块的完整导出集合，从根本上消除了跨模块名字解析的不动点迭代循环。
- **保留模块内部 `use A.*;`**：Flurry 的词法与语法解析足够轻量，模块内部继续允许便捷的 `use A.*;`。本模块直接声明与显式导入始终优先于通配导入；通配引入的潜在同名歧义延迟至实际使用点再行报告。
- **按名分片槽与负依赖（Negative Dependency）**：模块导出表不作为一整块粗粒度缓存节点，而是拆分为按名称寻址的 `ExportSlot(Module, Name)`。下游模块写了 `use A.*;` 且在某处引用了外层符号 `foo` 时，仅订阅一条精确的负依赖边 `ExportSlot(A, "foo") == None`；此后上游模块 `A` 新增任何无关符号 `bar`，仅标脏 `ExportSlot(A, "bar")`，下游模块完全免疫、零重算。
- **Trait 点号扩展隔离**：普通 `glob import` 不自动激活 Trait 的点号方法扩展（或在缓存层彻底独立分片 `ExportedTraits(Module)`），防止上游新增普通自由函数或结构体污染下游所有点号方法查找。

正例与拒绝例对照：

```flurry
-- 正例：公开重导出必须显式列出符号清单，单趟扫描闭合导出集合
pub use internal.codec.{Decoder, DecodeErr};

-- 正例：模块内部允许通配导入，结合 ExportSlot 负依赖隔离无关新增符号
use std.prelude.*;

-- 拒绝例：禁止跨模块链式通配重导出
pub use internal.codec.*;
```

下游负依赖免疫机制的运行过程如下：

| 编辑事件 | 受影响的槽位 | 写了 `use A.*;` 并引用外层 `foo` 的下游模块 |
|---|---|---|
| 上游模块 `A` 新增公开函数 `bar` | 仅标脏 `ExportSlot(A, "bar")` | 订阅的是 `ExportSlot(A, "foo") == None`，**零失效** |
| 上游模块 `A` 修改 `bar` 的签名 | 仅标脏 `ExportSlot(A, "bar")` | 未引用 `bar`，**零失效** |
| 上游模块 `A` 新增公开函数 `foo` | 标脏 `ExportSlot(A, "foo")`（由 `None` 变为 `Some`） | 负依赖失效，**精准触发该下游重解析** |

### 3. 两级孤儿规则阶梯与具名 `impl:name` / `derive:name`

为了同时兼顾“高增量局部性”、“公开 Coherence 健全性”以及“同包大模块拆文件与多策略并存”的工程需求，`impl` 与 `derive` 采用清晰的两级孤儿规则阶梯：

| 类别 | 孤儿规则与允许定义位置 | 索引槽位与可见性机制 | Coherence 与调用语义 |
|---|---|---|---|
| **匿名 `impl` / 匿名 `derive`** | **模块子树级**：匿名固有 `impl`、匿名 `impl Trait for Type`、匿名 `derive` 仅允许定义在 `Type` 或 `Trait` 所在模块及其**非包根子模块**内；Blanket `impl` 与默认派生策略 `^attrs.derivation.default` 锁定在 `Trait` 所在模块及其非包根子模块。**包根模块（`lib.fl` / `main.fl`）不向下扩散**，防止规则退化为全包扫描。 | 写入双键分片槽 `ImplSlot(TraitID, TypeHeadID)` 与 `BlanketList(TraitID)`；头体严格分离，修改方法体不标脏索引槽位。 | 公开 `(Trait, Type)` 保证全局唯一（Coherence）；点号方法调用须在作用域内显式 `use Trait`。 |
| **具名 `impl:name` / `derive:name`** | **包级**：放宽模块子树限制，允许位于同包任意模块，但仍须遵守**包级孤儿规则**（位于 `Trait` 所在包或 `Type` 所在包内）。 | **不进入全局 `ImplSlot`**，而是作为普通具名符号挂载于 `ExportSlot(Module, Name)`，**支持常规可见性控制与显式 `pub use` 重导出**。 | 不参与隐式全局搜索与重叠竞争；通过显式视角（如 `.as(name)`）或显式证据供应使用（注入带不变量容器时，其声明身份进入 Normal-Form 类型身份）。 |

典型写法示例：

```flurry
impl:sort_for_ord_vec Sort for Vec<T>
where T :- math.Order
{
    -- 按需实现自定义排序策略方法
}

derive:some_derivation Debug for SomeData;

-- 可在同包任意模块显式重导出，建立精确的点对点 ExportSlot 依赖
pub use internal.sorts.sort_for_ord_vec;
```

为了更直观地界定匿名实现的模块子树局部性，对照合法与非法的放置位置如下：

```text
my_pkg/
├── lib.fl              -- 包根模块：不向下扩散匿名 impl 权限
└── vec/
    ├── mod.fl          -- 定义 pub struct Vec where T { ... }
    ├── iter.fl         -- 合法：Vec 所在模块的非包根子模块，可放匿名 impl Iterator for VecIter<T>
    └── display.fl      -- 合法：改本文件不标脏 vec/mod.fl 或 vec/iter.fl
└── extra/
    └── custom_sort.fl  -- 非 vec 子模块：禁止放匿名 impl Sort for Vec<T>（若 Sort 也不在 extra）
                        -- 合法方案：使用包级具名 impl:sort_for_ord_vec 并通过 pub use 显式暴露
```

该阶梯在大型工程中的组织方式十分清晰：
- **大类型按功能拆分子文件**：非包根目录模块（如 `vec/mod.fl`）可以在其子模块（`vec/iter.fl`、`vec/display.fl`）中直接放置匿名 `impl`；修改 `vec/display.fl` 不会标脏 `vec/mod.fl` 或 `vec/iter.fl`。
- **同包跨模块组织多策略**：若需为同一类型提供多套并存的 trait 实现策略，或在跨目录模块拆分超大组件，只需使用具名 `impl:name` / `derive:name`，并通过 `pub use` 建立点对点 `ExportSlot` 暴露。
- *(注：六个内置包对编译器 builtin 类型的既有 `impl` 豁免属于闭上游 Wave 0 SCC，由编译器作为内置白名单独立管理，不破坏用户包的局部性约束。)*

### 4. 严格区分 `case def` 与 `open fn`

- **`case def`（自定义模式视图）**：专指附着在类型上的自定义 pattern view，严格随所属类型及其 `impl` 的局部性边界一起索引和管理。
- **`open fn`（函数级多候选分派）**：在开放扩展性质上与匿名 `impl` 对齐，其所有 candidate **不得超出主 signature 所在模块**（及其非包根子模块），彻底杜绝全工程范围收集分派候选；同时其公开类型、可达性与内存效果契约必须在主 signature 上详写，每一个 candidate 都受主 signature 契约核验。

两者的局部性归属与失效范围对比如下：

| 机制 | 允许定义位置 | 公开契约位置 | 改动单个实现体时的失效影响 |
|---|---|---|---|
| **`case def`** | 随所属类型及其 `impl` 的局部性边界 | 模式视图协议与所属类型接口 | 不触发无关模块或无关类型的重解析 |
| **`open fn`** | 主 signature 所在模块及其非包根子模块 | 必须在主 signature 详写全部类型、可达性与内存效果 | 修改单个 candidate 体不标脏主 signature 头部；新增/删除 candidate 仅刷新该模块的局部候选列表 |

```flurry
-- 主 signature 在当前模块详写公开契约，所有 candidate 均封锁在本模块及其非包根子模块内
pub open fn format_metric(value: u32) -> u32;
```

这一设计使编译器在解析 `open fn` 分派时只需扫描固定且静态可数的局部子树，无需为了寻找可能散落在工程角落的额外 candidate 而遍历整个包。

### 5. 宏与 `comptime` 的结构边界

Flurry 的模板宏（单文件先定义后使用）与构造宏（来自前置依赖包或 `scripts/`，且 `@use` 本身不可重导出）天然具备阶段隔离优势。为了守住 Stage 3–4 的局部重 parse 与快速跳体能力，确立五项结构边界：

1. **括号平衡与容器封闭**：顶层宏只能展开为 0 个或多个完整顶层声明项，绝不能跨项边界吃掉外侧源码 token；函数或方法体内部的宏（包括模板宏 `$` 与构造宏 `@`）展开结果必须括号平衡并严格封闭在当前函数体内部，绝不逃逸影响顶层签名头部。因此，顶层头部扫描阶段可以 **100% 跳过函数体内部所有宏展开**。
2. **原始文本宏 `^macro4` 可静态定界**：`^macro4` 的源码区间必须能够由词法器在不执行宏代码的前提下静态切出（借助配对花括号 `{ ... }`），从而守住快速跳体与 Stage 3 局部 Diff。
3. **模块内 `@use` 保留通配**：由于 `@use` 本身不支持重导出，模块内部继续允许 `@use M.*;`；编译器结合词法层显式 `@name` 扫描与按名分片槽，确保宏包中新增无关宏不会触发下游文件重解析。
4. **宏产物零豁免与头体截断**：宏展开生成的代码与手写代码享有完全相同的语义约束——同样受两级孤儿规则、`open fn` 局部性规则与禁止 `pub use A.*;` 约束，且仅作用于调用点所在容器；顶层宏展开结果同样参与 `HeaderAstHash` / `BodyAstHash` 早期截断。
5. **不收窄 `comptime` 与宏的表达力**：当前阶段不以牺牲表达力为代价提前裁切 `comptime` 或构造宏的语言子集；执行加速优先从引擎侧推进（记忆化缓存、增量世界共享、VM DOD 化与预编译）。构造宏的受管外部副作用追踪与 `build` 包成员的编译期副作用归属同一套受管外部输入模型，与 `build` 体系协同演进。

下表汇总各类宏在增量漏斗 Stage 3–4 中的重展开与跳体规则：

| 宏类型 | 源码定位方式 | 顶层头部扫描是否需要展开 | 触发重展开的最小变更条件 |
|---|---|---|---|
| **文件内模板宏 `define` / `$name`** | 单文件词法先定义后使用 | 位于函数体内部时 **100% 跳过** | `define` 变动仅影响同文件内其后实际引用 `$name` 的顶层项 |
| **构造宏 `@name`** | 显式 `@use` 绑定（不可重导出） | 位于函数体内部时 **100% 跳过** | 仅当调用输入 token、宏实现闭包或受管外部输入变更时重跑 |
| **原始文本宏 `^macro4 { ... }`** | 词法器按配对花括号静态切分边界 | 位于函数体内部时 **100% 跳过** | 仅当静态定界区间内源码、宏实现或受管输入变化时重跑 |

在 Stage 3 的局部重 parse 流程中，单文件编辑的最小刷新路径如下：

```text
on_file_edit(file, changed_byte_range):
    span_entry = TopLevelSpanTable.find_enclosing_item(changed_byte_range)
    if span_entry exists and brackets_balanced(changed_byte_range):
        reparse_single_top_level_item(span_entry)
        shift_base_offsets_for_following_items(delta_bytes)
        if new_header_ast_hash == old_header_ast_hash:
            -- Header 未变：跳过 ExportSlot / ImplSlot 更新，直达单函数 HIR lowering
            schedule_single_body_lowering(span_entry.def_id)
            return
    fallback_reparse_affected_region(file)
```

### 6. 单向包依赖隔离（上游惰性按需加载的语义基石）

- **核心禁令**：**严禁下游包的任何声明或行为反向影响上游包已导出的类型检查结果或 Coherence 判定**。
- **闭上游只读世界**：任意上游包（如 `builtin`/`std` 等闭上游 sysroot 包或已构建的第三方依赖）在其自身依赖闭包内独立完成类型检查、接口一致性核验与签名/实现冻结后，即构成封闭不可变的只读世界。下游包新增的任何声明、具名 `impl:name`、`derive` 或局部配置，都绝不能回溯改写上游包已经确立的导出语义。
- **复杂度数量级跃迁**：配合两级孤儿规则与 `pub use A.*;` 禁令，本规则使下游编译得以彻底放弃对上游包的全量急切（Eager）扫描——不再为了一行用户代码去重复加载和检查上游未被引用的数千个签名、默认值、常量与接口，将增量编译的时间与内存复杂度从 $O(|\text{全工程} + \text{sysroot}|)$ 压降至 $O(|\text{本次改动实际触及闭包}|)$。

### 六项局部性约束的工程收益总览

| 语言约束 | 消除的传统全局依赖病灶 | 支撑的增量漏斗层级与数据结构 |
|---|---|---|
| **1. 公开接口自包含** | 跨模块函数体互推导导致改一行实现引发全链重查 | Stage 5 不透明体 `HeaderHirHash` 强 Early Cutoff；`fcu_verify` 单函数下沉 |
| **2. 禁 `pub use A.*;` + 负依赖** | 链式通配重导出引发跨模块名字解析不动点迭代 | `ExportSlot(Module, Name)` 静态 SwissTable + O(1) 负依赖订阅 |
| **3. 两级孤儿规则 + `impl:name`** | 任意位置游离 `impl` 迫使每次方法查找扫描全工程 | `ImplSlot(TraitID, TypeHeadID)` 局部子树闭合 + 具名 `ExportSlot` 重导出 |
| **4. 区分 `case def` 与 `open fn`** | 开放函数分派候选散落全工程导致无法局部闭合 | `open fn` 候选严格封锁在主 signature 所在模块及其非包根子模块 |
| **5. 宏括号平衡与 `^macro4` 定界** | 头部扫描被迫展开所有函数体宏，局部 Diff 失效 | Stage 3 `TopLevelSpanTable` 局部重 parse + 100% 跳过函数体宏 |
| **6. 单向包依赖隔离** | 下游特化或配置反向污染上游，迫使急切加载整个 sysroot | 闭上游只读 `.flimg` 零拷贝 `mmap` + 按需 O(1) 拉取 |

---

## 四、迈向毫秒级反馈的五大端到端加速支柱

仅仅依赖局部缓存、DOD 数据布局或多核并发，仍容易停留在“更快的全包批处理编译器”阶段；为了让大型工程和庞大标准库下的日常编辑检查与 IDE 响应稳定维持在数十毫秒量级，Flurry 沿着五条端到端支柱协同演进：

1. **彻底惰性按需的上游隔离（Demand-Driven Upstream）**：依托单向包依赖隔离，下游构建绝不急切遍历已冻结上游包的全部声明，仅在源码实际引用某个外部 `DefId` 或查询某个 `(Trait, TypeHead)` 槽位时，从只读 `.flimg` 镜像中以 O(1) 成本按需拉取。
2. **DOD 内存/磁盘同构布局与模块/函数级无锁并行**：将 `Term`、`Expr`、AST、HIR 与槽位索引表全面改造为 32 位位置无关密集句柄、SoA 冷热分离布局与页对齐零拷贝 `mmap` 镜像，并以函数级线程局部 Bump Arena 打通全包无锁并行（详见[DOD 数据布局、同构持久化与并行化](dod-and-parallelism.md)）。
3. **常驻 Streaming Service**：让 CLI 命令（`luna check` / `build` / `test`）与 LSP 语言服务器共享同一个常驻编译服务进程；sysroot 与未变更上游长期驻留内存，结合操作系统文件监听在文件保存瞬间沿五级漏斗流式推送脏标记并预热前端，彻底消灭冷进程启动、全目录树 `stat`、重复动态绑定与冷缺页开销。
4. **验证下沉至单函数并行单元与 Comptime 引擎加速**：
   - 依托公开接口详写内存效果与可达性契约，将 `flow`、`purity` 与 `cleanup` 验证从旧整包全局后处理彻底下沉至每个单函数并行工作单元内部（`fcu_verify` / `FnVerificationSummary`），就地签发函数级验证证书，彻底消灭整包深拷贝与单线程全局扫描；
   - 在不收窄 `comptime` 与宏表达力的前提下，从引擎侧深度提速：跨请求增量共享 `RequiredWorld`、对 `pure comptime fn` 按 `(BodyHash, NormArgsHash)` 实施跨会话记忆化、将 Comptime VM 本身 DOD 化（紧凑字节码、Tagged 值、免重复 O(N) 扫描的校验标记、唯一引用原地 COW），以及针对 `scripts/` 构造宏与重型 `derive` 提供宿主 AOT 预编译或轻量 JIT 执行通道。
5. **开发期极速后端、同 ABI 单态共享与快速/增量链接**：
   - Debug 构建与 `luna test` 等高频开发循环优先采用直出机器码的轻量快速后端（如 Cranelift 或从 IIR 直接降码的原生后端），将重型优化留给 `-O2`/`-O3` 发布构建的 LLVM 通道；
   - 在代码生成层按物理 ABI 表示合并无关类型参数的单态实例（例如不同指向类型的 `Vec<*T>` 或共享相同布局 `TypeCore` 的运行时依赖类型），从根源抑制泛型单态化代码膨胀；
   - 结合细粒度 CGU 缓存与 `lld`/`mold` 高速链接器，长远演进支持开发期增量二进制原地补丁链接。

下表总结典型日常编辑场景在五大支柱与五级漏斗协同下的响应路径：

| 常见开发者编辑操作 | 命中的漏斗截断层级 | 实际执行的最小工作集 |
|---|---|---|
| 在文件开头添加注释、空行或调整格式 | **Stage 4（AST Hash 相对偏移）** | 仅更新 `SpanMap` 侧表，所有语义查询 100% 命中缓存 |
| 修改非泛型 `pub fn` 内部实现逻辑 | **Stage 5（不透明体 `HeaderHirHash`）** | 仅重做该单函数的 `UnitElab` + `FnVerify` + 对应 CGU 降码，调用者零重查 |
| 修改 `pure comptime fn` 实现但输出未变 | **Pull 阶段二次 Early Cutoff** | 仅重跑受影响 `comptime` 求值，输出指纹一致后阻断下游全部重算 |
| 在上游模块新增未被引用的公开函数 | **`ExportSlot` 负依赖免疫** | 仅刷新新增符号的 `ExportSlot`，未引用该名的下游通配模块零失效 |
| 修改子模块 `vec/display.fl` 中的匿名 `impl` | **两级孤儿规则 + `ImplSlot` 头体分离** | 仅重编 `vec/display.fl`，父模块 `vec/mod.fl` 与兄弟模块 `vec/iter.fl` 保持 `Clean` |
| 冷启动构建仅改了一行代码的用户小工程 | **闭上游 `.flimg` 零拷贝 `mmap`** | 6 个 sysroot 包零解析、按需 O(1) 触页，仅增量编译用户变更模块 |

---

## 五、后续专题索引

下表追踪本架构各专题规范的落地与演进状态：

| 序号 | 专题名称 | 状态 | 核心交付范围 |
|---|---|---|---|
| 1 | **[DOD 数据布局、同构持久化与并行化](dod-and-parallelism.md)** | 已展开 | 64B 缓存行 SoA 布局、`1+31` 位置无关密集句柄、两层 `Term` Interning、`mmap` 安全铁律与分片校验、单函数无锁并行调度与纯 FCU 落地架构 |
| 2 | **编译期与 `build` 包受管副作用统一模型** | 待展开 | 统一构造宏外部输入与 `build` 脚本/`build` 包成员的副作用追踪、受管资源白名单声明与缓存失效契约 |
| 3 | **Streaming Service 协议与调度细节** | 待展开 | 常驻服务进程生命周期管理、OS 文件监听事件接入 Stage 2、并发请求取消隔离、确定性错误汇聚以及 IDE/CLI 共享内存态协议 |
