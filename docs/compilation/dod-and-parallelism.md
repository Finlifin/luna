# DOD 数据布局、同构持久化与并行化架构

> [!NOTE]
> 本文承接[增量编译加速架构与语言局部性约束](incremental-architecture.md)，给出面向 CPU 缓存行、零拷贝 `mmap` 持久化与多核无锁并行的底层数据布局规范、Rust 安全落地约束及渐进式迁移路线。
>
> 面向最终终态、彻底淘汰 `nir::Package` 的实现级规格（`SemanticPool` / `Fcu` / `PerThread` / `UnitElab` / `BodyIr` / `ComptimeVm` / `FnVerify` / `IirUnit` / `.flimg`）见 [**FCU 架构总览与实施路线**](fcu-architecture/00-overview-and-roadmap.md)。

---

## Intro

对 Flurry 当前编译器的指令级 profiling（见 `ai_dev_logs/elaboration_perf_report_2026-12-05.md`）显示，递归堆树（`Term`、`Expr`、`BTreeMap`）带来的内存分配、深拷贝与销毁开销在热路径中占比超过 20%–25%，且手动维护数千行二进制序列化 codec 难以覆盖完整前端与 elaboration 中间状态。

核心解决策略是 **内存数据结构与磁盘持久化格式同构**：将核心编译表示从指针树改造为密集 `u32` 索引数组、SoA（Structure of Arrays）冷热分离布局与页对齐相对偏移块，使运行时紧密贴合 64B CPU 缓存行，使冷启动持久化退化为不可变镜像的零拷贝 `mmap` 按页映射，同时为全包模块级与函数级无锁并行扫清共享可变状态障碍。

---

## 一、运行时数据布局（面向 64B 缓存行与无锁并行）

### 1. 位置无关密集句柄：`1-bit Local/Import + 31-bit` 索引

放弃 64 位裸指针与易溢出的固定 `高 12 位模块 ID + 低 20 位局部索引` 切分（高 12 位仅容 4,096 个模块，且把磁盘镜像绑定死在进程模块编号顺序上），改用**位置无关双轨 32 位句柄**：

- **高位 `0` + 低 31 位**：指向**本模块/本段内部**的密集局部索引（上限 21 亿，绝不触顶），模块落盘镜像 100% 位置无关（Position-Independent），跨工程拓扑复用无需重编号。
- **高位 `1` + 低 31 位**：指向模块头部**外部导入表（`ImportTable`）**的局部条目下标；导入表条目保存目标模块的 128 位内容哈希与目标声明的稳定指纹，加载时仅需校验并绑定体积很小的导入表，即可让模块内成千上万条内部索引直接生效。
- **前 `0..N` 号全局保留索引**：固定分配给高频内建常量与原子类型（如 `void`、`bool`、`i32`、`u64`、`usize`、`str`、`Type`），语义分析无需查表即可 O(1) 识别基础类型。
- **彻底解除全局顺序计数器耦合**：函数体内生成的临时绑定、展开来源等均使用**声明/函数内局部索引**，不再依赖跨函数全局递增计数器（避免上游单函数缓存 miss 引发后续函数连环失效，并为函数级并行消除写竞争）。

### 2. SoA 冷热分离与消除结构体填充

按访问频率拆分平行数组，避免热路径把冷数据拖进 64B 缓存行：

- **2-bit 紧凑依赖状态位图**：将 Push-Pull 依赖节点的 `Clean / Maybe-Dirty / Computing / Verified` 四种状态压缩为 2 bit，单条 64B 缓存行容纳 256 个节点状态，Push 阶段脏标记传播几乎全部命中 L1 缓存。
- **Tag 与 Data 分离（MultiArrayList 模式）**：
  - AST 节点、HIR 节点、NIR `Expr` 指令与类型定义将 1 字节 `Tag` 存入独立数组，将定长 `Data`（如两个 `u32` 操作数，共 8 字节）存入平行数组；
  - 变长负载（参数列表、字段列表、调用实参、分支臂）统一平铺到共享的 `ExtraData: [u32]`，主数组仅保存起始下标与长度；
  - 消除结构体对齐填充，单节点体积缩减 30%–50%。
- **旁路表（Side Table）剥离冷数据**：源码位置（`SpanMap`，项内采用相对偏移以守住 Stage 4 AST Hash 稳定性）、文档注释、诊断 provenance 与调试符号全部移出核心热数组，仅在报错、IDE 查询或生成调试信息时按索引访问。

### 3. CSR + 单边高位内联反向依赖图

Push 阶段所需的反向依赖边不在每个槽位上各持一个 `Vec<NodeId>`（避免数万次小堆分配头开销）：
- 静态化/阶段结束时打包为 **CSR（Compressed Sparse Row）**：连续 `offsets: [u32]` + 连续 `edges: [u32]`；
- **单边高位内联**：对于仅有一条反向依赖边的节点（实际编译图中占比极高），在 `offsets` 槽位最高位打标并将唯一目标 `NodeId` 直接内联存放在低 31 位，省去一次间接访存。

### 4. `Term` 两层 Interning 与线程局部 Bump Arena

为同时获得 **O(1) 结构相等（`TermId(u32) == TermId(u32)`）、4 字节 `Copy` 克隆** 与 **多线程无锁并行**，区分两层存储生命周期：

1. **一次性线程局部 Bump Arena（不落盘）**：
   - 单个函数体内部的双向 elaboration、活动推断变量、waiter、候选事务、临时局部 `Term`、控制流分析与寄存器分配全部运行在当前工作线程的 Bump Arena 中；
   - 该函数冻结产出不可变的函数级 NIR / 验证证书后，**直接重置 Arena 游标归零**，零碎片、零引用计数、零 `drop_glue` 树遍历。
2. **跨边界冻结池（64 路分片并发 Interner）**：
   - 仅跨越函数或模块边界的冻结规范类型 `FrozenTerm` 进入按 `hash & 63` 分片的并发 Interner，进程内保证结构唯一且极低锁竞争；
   - 持久化落盘时，单模块仅将本模块引用的冻结 `Term` 压缩为模块局部 `TermSection`（外部声明走 `ImportTable`），避免携带全工程无关类型。

---

## 二、同构持久化与零拷贝 `mmap` 规范

### 1. 页对齐不可变镜像与 Rust 安全铁律

- **4KB 页对齐分区（Section）**：每个包或模块的持久化镜像由 Header、`ImportTable`、静态索引分区、SoA `Tag`/`Data`/`ExtraData` 分区、字符串池与冷 `SpanMap` 侧表组成，各分区按 4KB 对齐并仅使用 `u32` 局部索引或相对偏移。
- **永不原地覆写（防 `SIGBUS` UB）**：在 Rust 内存模型中，被 `mmap` 为只读切片的磁盘文件若遭并发进程截断或覆写会触发 `SIGBUS`（UB）。所有持久化镜像一律采用**内容寻址文件名（`<hash>.flimg`）+ 同目录临时文件写入后原子 `rename`**，确保任何被映射的 inode 永久不可变。
- **零无效判别值 UB**：绝不将 `mmap` 字节直接强转为 `&[RustEnum]`。所有落盘数组元素为 `#[repr(C)]` 无填充 Pod 类型，标签列统一存为 `#[repr(transparent)] struct RawTag(u8)`（全部 256 个位模式在 Rust 中皆合法），读取时再显式解码匹配。
- **分片校验保住按需调页（Demand Paging）**：绝不在冷启动 `mmap` 时对整份多 MB 镜像做全文件软件 SHA-256（否则会强迫 OS 把所有冷页读入物理内存并吃掉大量 CPU）。Header 仅保存轻量元信息与 **按 Section / 64KB 页块分片的快速校验表（如 `blake3`/`xxh3`）**，仅在首次触及某冷分区时按需核验。

### 2. 静态落盘开放寻址表（SwissTable）的确定性契约

`ExportSlot(Module, Name)` 与 `ImplSlot(TraitID, TypeHeadID)` 可将控制字节数组与紧凑槽位数组按 SwissTable 布局原样落盘，冷启动后直接在 `mmap` 只读页上执行 SIMD 控制字节探测，实现零启动表重建：
- **固定种子确定性哈希**：严禁使用进程随机 `RandomState`，统一采用固定种子的确定性快速哈希（如固定 seed 的 `xxh3` / `rapidhash` / `FxHash`）。
- **进程无关物理键**：严禁拿进程内动态分配的 `Symbol(u32)` 或临时 `DefId` 作持久化表键：
  - `ExportSlot` 静态表以**符号名 UTF-8 字节串的确定性 64-bit 哈希**探测，命中后比对字符串池切片；
  - `ImplSlot` 静态表以 **`(StableDefHash128(Trait), StableDefHash128(TypeHead))`** 作键。

### 3. 持久化粒度：分期演进，初期不引入 LSM Delta Journal

实测整个 sysroot（6 个内置包 163 个文件）当前的完整 `ElaboratedBase` 仅约 2.67 MB（单模块均值 ~16 KB），用户日常编辑的单个模块通常在数 KB 到数十 KB 之间，整块写入并原子 `rename` 耗时不足 0.1 ms。

- **阶段一（默认采用，低复杂度高可靠性）**：**上游闭包只读聚合 `mmap` 基线（如 sysroot `.flpkg` 镜像，零写放大） + 当前编辑包按模块独立不可变镜像文件（原子替换）**；不引入 Overlay Map、Delta Journal 与后台 Compaction，保持查询路径单一简洁、并发无竞态。
- **阶段二（按需引入）**：仅当未来出现百 MB 级超大全局反向依赖图且实测写放大成为瓶颈时，再针对全局 CSR 依赖图局部叠加增量追加日志与后台合并。

---

## 三、运行时与持久化布局映射总表

| 数据类别 | 运行时内存布局 | 磁盘持久化布局 | 核心收益 |
|---|---|---|---|
| **依赖状态位** | 2-bit 紧凑位图（按 `NodeId` 寻址） | 随快照整块落盘或按指纹快速重建 | 单 64B 缓存行装 256 节点，Push 顺序扫描无跳转 |
| **AST / HIR / 签名 / 函数级 NIR** | SoA（1B `RawTag` + 8B `Data` + `ExtraData`）+ `1+31` 位置无关句柄 | 4KB 页对齐不可变内容寻址镜像，零拷贝 `mmap` | 消除对齐填充与递归堆树深拷贝，冷启动零解码、按页载入 |
| **槽位索引（`ExportSlot` / `ImplSlot`）** | 固定种子、控制字节分离的紧凑哈希表 | 静态 SwissTable 原样落盘（UTF-8 / 128-bit 稳定键） | 启动零重建耗时，直接在映射页 SIMD 探测 |
| **反向依赖边** | CSR 紧凑行存储 + 单边高位内联 | CSR 连续块直接落盘，跨模块边经由 `ImportTable` | 消除零散 `Vec` 堆头，高顺序吞吐 |
| **冷元数据（`SpanMap` / 注释 / Provenance）** | 平行侧表（项内相对偏移） | 独立冷 Section，仅报错/IDE 查询时触页 | 守住 Stage 4 AST Hash 稳定性，热路径零污染 |
| **函数体局部推导状态** | 线程局部 Bump Arena | **不落盘**（函数完成即游标归零） | 切断常驻内存膨胀源头，天然支持无锁并行 |

---

## 四、模块级与函数级无锁并行调度

基于上述单向包依赖隔离、位置无关 `1+31` 句柄、只读 `mmap` 上游镜像与线程局部 Bump Arena，并行化沿三个层次展开：

1. **包波次并行（已有）**：Tarjan SCC 缩点后的同波次独立包并发编译。
2. **模块级并行前端**：同一包内各变更 `.fl` 文件并行执行 Stage 3–4（词法/局部宏展开/局部重 parse/相对 Span 与双 AST Hash）及 `ExportSlot` / `ImplSlot` 头部构造；随后并行执行各模块 HIR lowering（Stage 5）。
3. **函数级无锁并行 Elaboration 与验证**：
   - 当模块公开接口头部（`HeaderHirHash`、公开签名、结构体布局与 `ImplSlot`）就绪并冻结为只读视图后，**全包所有函数体的 `check_source_function` 均可分发至工作线程池完全无锁并行执行**（各自在独立的线程局部 Bump Arena 内运行，输出自包含的只读函数 NIR 段后重置游标）；
   - 依托公开接口详写内存效果与可达性契约，**`flow` / `purity` / `cleanup` 验证同步下沉至每个函数体的并行工作单元内就地完成**，避免整包拼装后的单线程扫描与整包 NIR 克隆；
   - 所有诊断与输出收集严格按声明规范顺序重排，保证并行度变化不影响输出确定性。

---

## 五、结合实测热点的渐进式迁移路线（避免全仓停摆）

为配合多代理持续开发，改造分四步纵向推进，每步均可独立编译验证并释放可量化提速：

1. **Step 0 — 收割已知 P0 单点热点（~4.5B Ir）**：修复 `macro_expander/raw_source.rs` 遗漏的 `Token::keywords()`、消除 `luna/cleanup.rs` 13 次整包 `nir::Package::clone()`、归并 `resolve/trait_sources.rs` 缓存键并延迟 `levenshtein_distance` 到诊断渲染期。
2. **Step 1 — 核心 IR DOD 化（`nir::types::Term` 与 `nir::program::Expr`）**：优先把最大内存与拷贝热点 `Term` / `Expr` 改造为 `TermId(u32)`（两层 Interning）与函数/包级 SoA 数组；让 `RequiredWorld` / `TraitWorld` 切换为只读切片共享视图并接入 `required_function` 缓存。
3. **Step 2 — 上游全惰性按需加载 + 模块/函数级并行化**：基于单向包依赖隔离，彻底跳过对冻结上游未引用签名/默认值/接口/常量的急切检查；解除 `try_reuse_function` 的全局连续计数器耦合，开放多线程函数级 elaboration 与就地验证。
4. **Step 3 — 同构 `mmap` 镜像替换手写 `nir::codec`**：以同一套 `#[repr(C)]` Pod 数组、静态 SwissTable 与分片校验覆盖完整 `Parsed + Resolved(HIR) + Elaborated` 持久化，替代手写二进制编解码器并对接常驻 Streaming Service。
