# 增量编译加速架构与语言局部性约束

> [!NOTE]
> 本文沉淀 Flurry 增量编译加速策略的阶段性架构结论与对应的语言层面局部性约束。具体底层查询协议及当前包级快照缓存实现状态见[增量查询与诊断](incremental-queries.md)。后续专题（编译期/`build` 受管副作用统一模型、Streaming Service、DOD 数据结构）将在此基础上继续展开。

---

## Intro

增量编译的上限首先由语言语义决定，其次才由编译器缓存算法决定。如果语言放任全工程任意位置注入隐式依赖（如链式通配重导出、无局部性限制的全局游离 `impl`、跨函数体逃逸的宏展开或全包开放集合反射），任何缓存架构都会在编辑后退化为大面积重算。

Flurry 采用 **推拉混合（Push-Pull）+ 分层缓存边界 + 早期截断（Early Cutoff）** 的五级增量漏斗架构，并通过一组克制而统一的语言局部性约束，把“集合级隐式依赖”压缩为“点对点显式槽位”或“静态可数的局部子树”。

---

## 一、核心原则

> **所有跨边界语义连接，要么是显式具名的点对点 `ExportSlot` 边（普通声明、`impl:name`、`derive:name` 及显式 `pub use` 重导出），要么被严格封锁在静态可数的局部子树内（匿名 `impl` / `derive` / `open fn` / 默认 `deriver`）。编译器必须能够建立不会被工程另一头无关代码隐式破坏的稳定依赖连接。**

---

## 二、推拉混合架构与五级增量过滤漏斗

### 1. 两阶段调度与分层缓存边界

相较于纯推送架构（缺按需计算边界、全局可变池难并发）与纯拉取架构（全路径递归校验开销高、细粒度持久化缓存内存膨胀），新架构将“变更传播”与“按需计算”解耦：

- **Push 阶段（仅推脏标记，不执行计算）**：局部定位变动声明后，沿反向依赖边向下游推送轻量的 `Maybe-Dirty` 标记，不触发类型检查、elaboration 或代码生成。
- **Pull 阶段（按需拉取 + Early Cutoff）**：当 CLI 构建或 IDE 查询某个目标节点时，反向拉取前置依赖；遇到 `Maybe-Dirty` 节点时优先重算其对外接口指纹，若指纹未变则直接触发 **Early Cutoff** 恢复为 `Clean`，阻断下游级联重算。
- **持久化边界 vs 线程局部 Arena**：
  - 仅在 **文件语法树**、**顶层声明公开签名/头部** 与 **函数级 IR / 摘要** 三个粗细适中的边界层保留持久化缓存与依赖边；
  - 函数体内部的双向 elaboration（活动推断变量、waiter、候选事务）、控制流分析、寄存器分配等细粒度步骤，全部在独立线程局部线性分配器（Arena）中运行，产出冻结边界产物后整块释放内存。

### 2. 五级增量过滤漏斗

每次增量编译按从粗到细的五级漏斗逐级过滤与截断：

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

每一级守住 Early Cutoff 的关键工程约束：

1. **Stage 3（源码级 Diff → 局部宏展开与局部重 parse）**：
   - 文件维护轻量的顶层项字节区间表（`TopLevelSpanTable`）。当改动字节区间完全落在某一顶层项（如某函数体）内部且未破坏括号平衡时，仅重 parse 该顶层项，其余未变顶层项直接复用（仅平移顶层基址）。
   - 模板宏 `define` 定义变更仅波及同文件内其后实际引用对应 `$name` 的项；顶层构造宏在输入、宏实现闭包及受管外部输入未变时命中展开缓存跳过重跑。
2. **Stage 4（AST 级 Hash：相对偏移 + 头体分离）**：
   - **AST 语义 Hash 严格剥离注释、空白与文件绝对字节偏移（`BytePos`）**。源码位置单独存储在侧表 `SpanMap` 中，且项内采用相对于顶层项起点的相对偏移，防止文件头部插入空行引发全文件后续声明 Hash 雪崩。
   - 每个顶层项在 AST 级即拆分为 `HeaderAstHash`（签名、可见性、子句、`outcomes`、结构体字段、`impl` 头部）与 `BodyAstHash`（函数/方法体）。仅 `BodyAstHash` 变化时不触碰任何模块级符号表与 `ImplSlot`，直接进入该函数的 HIR lowering。
3. **Stage 5（HIR 级 Hash：消除拼写/顺序噪声 + 透明/不透明体分流）**：
   - 经过基于 `ExportSlot` / `ImplSlot` 的增量名字解析归一为稳定 `DefId` 后，仅改变 `use ... as` 别名、声明书写顺序或等价语法糖的修改会在 HIR Hash 层被完全截断。
   - 再次分离 `HeaderHirHash` 与 `BodyHirHash`：
     - **不透明体（普通非泛型 `pub fn`、`pub impl` 方法）**：`HeaderHirHash` 不变即触发强 Early Cutoff，下游 elaboration、类型检查与内存效果验证全部保持 `Clean`；
     - **透明体（`comptime fn`、`quote fn`、`inline fn`、泛型函数体、以及同模块私有推导函数）**：`BodyHirHash` 变更向引用者推送 `Maybe-Dirty`；Pull 阶段若实际求值或推导结果未变（例如 `pure comptime fn` 对相同输入返回相同 `Type`），在结果层执行二次 Early Cutoff。

---

## 三、面向增量加速的六项语言局部性约束

### 1. 公开接口自包含（不做基于函数体的自动推导）

- `pub fn`、`open fn`、`trait` 接口**不应用基于函数体的自动推导**，必须在签名中详写类型、返回可达性（无 `&...` 表示无输入视图依赖）及内存效果契约（见[内存效果](../resource-management/memory-effects.md#接口边界默认规则与写法优化)与[可达依赖](../resource-management/reachability.md#接口边界与推导边界)）。
- 私有函数与局部闭包的自动推导严格限于同模块内部，不跨公开接口穿透。
- 所有活动推断变量、waiter 与候选事务封闭在单函数体 Arena 内，不跨顶层声明泄露。

### 2. `glob import`：禁止通配重导出，保留局部通配与负依赖

- **禁止跨模块链式通配重导出（禁止 `pub use A.*;`）**：公开再导出（包括 `prelude`）必须显式列出重导出符号清单（如 `pub use A.{Foo, Bar};`），确保单趟扫描即可闭合任意模块的导出集合，消除名字解析的跨模块不动点迭代。
- **保留模块内 `use A.*;`**：Flurry 的 lex-parse 本身足够轻量，模块内部继续允许 `use A.*;`。本模块直接声明与显式导入优先级高于通配项，内部通配歧义延迟到实际使用点报告。
- **按名分片槽与负依赖（Negative Dependency）**：模块导出表不作为单一缓存节点，而是拆分为 `ExportSlot(Module, Name)`。下游写了 `use A.*;` 且引用了外层符号 `foo` 时，仅订阅负依赖边 `ExportSlot(A, "foo") == None`；上游 `A` 新增无关符号 `bar` 只标脏 `ExportSlot(A, "bar")`，下游完全不受影响。
- **Trait 点号扩展隔离**：普通 `glob import` 不自动激活 Trait 的点号方法扩展（或在缓存层彻底分离 `ExportedTraits(Module)`），防止上游新增普通函数/结构体污染下游方法查找。

### 3. 两级孤儿规则阶梯与具名 `impl:name` / `derive:name`

为同时满足“高增量局部性”、“公开 Coherence 健全性”以及“同包大模块拆文件与多策略并存”，`impl` 与 `derive` 采用清晰的两级孤儿阶梯：

| 类别 | 孤儿规则与可定义位置 | 索引槽位与可见性 | Coherence 语义 |
|---|---|---|---|
| **匿名 `impl` / 匿名 `derive`** | **模块子树级**：匿名 inherent `impl`、匿名 `impl Trait for Type`、匿名 `derive` 仅允许定义在 `Type` 或 `Trait` 所在模块及其**非包根子模块**；Blanket `impl` 与默认策略 `^attrs.derivation.default` 锁定在 `Trait` 所在模块及其非包根子模块。**包根模块（`lib.fl` / `main.fl`）不向下扩散**，避免退化为全包扫描。 | 进入双键分片槽 `ImplSlot(TraitID, TypeHeadID)` 与 `BlanketList(TraitID)`；头体分离，改方法体不标脏槽位。 | 公开 `(Trait, Type)` 保证全局唯一（Coherence）；点号方法调用需显式 `use Trait`。 |
| **具名 `impl:name` / `derive:name`** | **包级**：放宽模块限制，但仍遵循**包级孤儿规则**（须位于 `Trait` 所在包或 `Type` 所在包内）。 | **不进入全局 `ImplSlot`**，作为普通具名符号挂载于 `ExportSlot(Module, Name)`，**支持正常可见性与显式 `pub use` 重导出**。 | 不参与隐式全局搜索与重叠竞争；经显式视角（如 `.as(name)`）或显式证据供应使用（注入带不变量容器时其声明身份进入 Normal-Form 类型身份）。 |

示例：

```flurry
impl:sort_for_ord_vec Sort for Vec<T> where T:- math.Order { ... }
derive:some_derivation Debug for SomeData;

-- 可在包内任意模块显式重导出，建立精确的点对点 ExportSlot 依赖
pub use internal.sorts.sort_for_ord_vec;
```

- **大类型拆文件**：非包根目录模块（如 `vec/mod.fl`）可在其子模块（`vec/iter.fl`、`vec/display.fl`）中放置匿名 `impl`，修改 `vec/display.fl` 不会标脏 `vec/mod.fl`；跨同包模块组织多套策略或拆分超大模块时，使用 `impl:name` / `derive:name` 并通过 `pub use` 显式暴露。
- *(六个内置包对 builtin 类型的既有 `impl` 豁免属于闭上游 Wave 0 SCC，作为编译器内置白名单独立处理。)*

### 4. 严格区分 `case def` 与 `open fn`

- **`case def`** 专指类型上自定义的 pattern（pattern view），随所属类型及其 `impl` 的局部性边界管理。
- **`open fn`**（函数级多候选分派）在开放代码性质上与匿名 `impl` 类似：其所有 candidate **不得超出 signature 所在模块**（及非包根子模块），避免跨工程收集分派候选；并且其公开契约须在主 signature 上详写，各 candidate 均受其核验。

### 5. 宏与 `comptime` 的边界说明

Flurry 的模板宏（单文件先定义后使用）与构造宏（来自依赖包或前置 `scripts/`、`@use` 本身不可重导出）天然具备阶段分离优势；为守住 Stage 3–4 的局部重 parse 与懒跳过能力，补充以下结构边界：

- **括号平衡与容器封闭**：顶层宏仅能展开为 0 个或多个完整顶层项，不得跨边界吃掉外侧源码 token；函数/方法体内的宏（含模板宏 `$` 与构造宏 `@`）展开结果必须括号平衡且严格封闭在函数体内部，绝不逃逸影响顶层签名头部。顶层头部扫描阶段因而可 100% 跳过函数体内部宏的展开。
- **原始文本宏 `^macro4` 可静态定界**：`^macro4` 边界必须可由词法器在不执行宏的前提下静态切出（配对花括号 `{ ... }`），保住快速跳体与局部源码 Diff。
- **模块内 `@use` 保留通配**：`@use` 本身不支持重导出，模块内继续保留 `@use M.*;`，结合显式 `@name` 词法收集与按名分片槽避免无关宏变动引发重解析。
- **宏产物零豁免与头体截断**：宏展开结果同样受孤儿规则、`open fn` 规则与禁止 `pub use .*` 约束，且仅作用于调用点所在容器；顶层宏展开结果同样参与 `HeaderAstHash` / `BodyAstHash` 早期截断。
- **暂不对 `comptime` 与宏的语言子集施加额外限制**：本阶段不提前裁切 `comptime` 或构造宏的语言表达能力；加速优先从缓存记忆化、增量世界共享、VM 优化与预编译等执行引擎侧推进。构造宏的外部副作用追踪与 `build` 包成员的编译期副作用归属同一套受管外部输入机制，留待后续与 `build` 体系统一设计。

### 6. 单向包依赖隔离（上游惰性按需加载的语义基石）

- **禁止下游包的任何行为反向影响上游包已导出的类型检查或 Coherence 结论**。
- 上游包（如 `builtin`/`std` 等闭上游包或第三方依赖）在其自身依赖闭包内独立完成类型检查、接口一致性校验与签名/实现冻结后，即构成封闭的只读世界；任何下游包的新增声明、具名 `impl:name`、`derive` 或配置不得回溯改写上游已确立的导出语义或 Coherence 判定。
- 配合两级孤儿规则与 `pub use .*` 禁令，本规则使下游编译得以彻底放弃对上游包的全量 Eager 扫描（不再重复检查上游未被引用的数千个签名、默认值、常量与接口），将编译复杂度从 $O(|\text{全工程} + \text{sysroot}|)$ 压降至 $O(|\text{本次改动实际触及闭包}|)$。

---

## 四、迈向毫秒级反馈的五大端到端加速支柱

仅靠局部缓存、DOD 数据布局与多核并行只能加速传统的“全包批处理编译器”；要使增量编译与 IDE 检查在大型工程与庞大标准库下持续保持数十毫秒级响应，架构沿以下五条支柱协同推进：

1. **彻底惰性按需的上游隔离（Demand-Driven Upstream）**：依赖上述单向包依赖隔离规则，下游构建绝不急切遍历已冻结上游包的全部声明，仅在实际引用某个外部 `DefId` 或 `(Trait, TypeHead)` 槽位时从只读镜像 O(1) 按需拉取。
2. **DOD 内存/磁盘同构布局与模块/函数级并行化**：将 `Term` / `Expr` / AST / HIR / 槽位表改造为 32 位密集句柄、SoA 冷热分离、无指针 `mmap` 零拷贝镜像，并以函数级线程局部 Bump Arena 打通全包无锁并行（详见 [DOD 数据布局、同构持久化与并行化](dod-and-parallelism.md)）。
3. **常驻 Streaming Service**：让 CLI（`luna check` / `build` / `test`）与 LSP 共享同一个常驻编译服务进程；sysroot 与未变上游常驻内存，结合 OS 文件监听在保存瞬间沿五级漏斗流式推送脏标记并预热前端，消灭冷进程启动、全树 `stat`、重复绑定与缺页开销。
4. **验证下沉至单函数并行单元与 Comptime 引擎提速**：
   - 依托公开接口详写内存效果与可达性契约，将 `flow` / `purity` / `cleanup` 从旧整包全局后处理下沉到单函数并行工作单元内部（`fcu_verify` / `FnVerificationSummary`），就地签发单函数验证证书，杜绝整包深拷贝与重复扫描；
   - 保持 `comptime` 与宏语言表达力不收窄的前提下，从引擎侧加速：常驻增量共享 `RequiredWorld`、`pure comptime fn` 按 `(BodyHash, NormArgsHash)` 跨会话记忆化、VM 自身 DOD 化（紧凑字节码 / Tagged 值 / 校验标记免重复 O(N) 扫描 / 唯一引用原地 COW），以及面向 `scripts/` 构造宏与重型 `derive` 的宿主 AOT 预编译或轻量 JIT。
5. **开发期极速后端、同 ABI 单态共享与快速/增量链接**：
   - Debug / `luna test` 等开发期构建可采用直出机器码的轻量快速后端（如 Cranelift 或从 IIR 直接降码的原生后端），`-O2`/`-O3` 发布构建再交由 LLVM；
   - 在代码生成层按物理 ABI 表示合并无关类型参数的单态实例（如不同指针目标的 `Vec<*T>` 或共享布局 core 的运行时依赖类型），抑制单态化膨胀；
   - 配合细粒度 CGU 缓存、`lld`/`mold` 高速链接器，长远支持开发期增量二进制原地补丁链接。

---

## 五、后续专题索引

1. **[DOD 数据布局、同构持久化与并行化](dod-and-parallelism.md)**（已展开）：64B 缓存行 SoA 布局、`1+31` 位置无关句柄、两层 `Term` Interning、`mmap` 安全与分片校验、单函数并行调度与渐进迁移路线。
2. **编译期与 `build` 包受管副作用统一模型**（待展开）：统一构造宏外部输入与 `build` 脚本/`build` 包成员的副作用追踪与缓存失效契约。
3. **Streaming Service 协议与调度细节**（待展开）：常驻服务进程管理、FS 事件接入 Stage 2、并发取消、确定性错误汇聚与 IDE/CLI 共享内存态协议。
