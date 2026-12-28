# DOD 数据布局、同构持久化与并行化架构

**语言：** [English](../../../../docs/compilation/dod-and-parallelism.md) · 简体中文

> [!NOTE]
> 本文承接[增量编译加速架构与语言局部性约束](incremental-architecture.md)，给出面向 CPU 缓存行、零拷贝 `mmap` 持久化与多核无锁并行的底层数据布局规范、Rust 安全落地铁律以及演进架构。
>
> 面向最终终态、彻底淘汰 `nir::Package` 的实现级规格（`SemanticPool` / `Fcu` / `PerThread` / `UnitElab` / `BodyIr` / `ComptimeVm` / `FnVerify` / `IirUnit` / `.flimg`）见 [**FCU 架构总览与实施路线**](fcu-architecture/00-overview-and-roadmap.md)。

---

## Intro

对 Flurry 早期编译器的指令级 profiling（2026-12-05 历史 elaboration 性能基线实测）暴露了两项深层工程瓶颈：其一，由递归堆树（`Term`、`Expr`、`BTreeMap`）构成的传统对象图带来了大量零散内存分配、深拷贝与递归析构（`drop_glue`）开销，在热路径中的总占比超过 **20%–25%**，同时频繁触发指针追踪导致的缓存未命中；其二，手动维护数千行二进制序列化/反序列化 codec 既容易漏字段，又难以无损覆盖完整前端与 elaboration 中间状态，冷启动解码成为明显延迟来源。

针对这两大瓶颈，Flurry 确立的核心底层策略是 **内存数据结构与磁盘持久化格式同构（Isomorphic In-Memory & On-Disk Layout）**：将核心编译表示彻底从指针树改造为密集 `u32` 索引数组、SoA（Structure of Arrays）冷热分离布局以及 4KB 页对齐相对偏移块。这一改造一举达成三项收益：运行时紧密贴合 64B CPU 缓存行、冷启动持久化退化为不可变镜像的零拷贝 `mmap` 按需调页，同时为全包模块级与函数级无锁并行彻底扫清共享可变状态障碍。

---

## 一、运行时数据布局（面向 64B 缓存行与无锁并行）

### 1. 位置无关密集句柄：`1-bit Local/Import + 31-bit` 索引

放弃 64 位裸指针（体积翻倍且不可直接落盘）以及容易触顶的固定 `高 12 位模块 ID + 低 20 位局部索引` 切分方案（高 12 位全工程仅能容纳 4,096 个模块，且会把落盘镜像死死绑定在某次编译进程的模块加载编号顺序上），统一采用**位置无关双轨 32 位句柄**：

| 最高位（Bit 31） | 低 31 位（Bits 0..30） | 寻址目标与工程特性 |
|---|---|---|
| **`0`（Local）** | 本模块/本段内部密集下标（上限 2³¹ ≈ 21 亿） | 绝不触顶；模块镜像 **100% 位置无关（Position-Independent）**，跨工程拓扑直接复用，零重编号 |
| **`1`（Import）** | 模块头部外部导入表 `ImportTable` 的局部条目下标 | 条目保存目标模块 128 位内容哈希与目标声明稳定指纹；加载时只需绑定极小的导入表，模块内成千上万条内部索引即刻生效 |

配合双轨句柄，进一步实施两项关键配套约定：

- **前 `0..N` 号全局保留索引**：固定预留给最高频的内建常量与原子类型（如 `void`、`bool`、`i32`、`u64`、`usize`、`str`、`Type`），语义分析与类型匹配无需查询任何哈希表或导入表即可在 O(1) 时间内直接识别基础类型。
- **彻底解除全局顺序计数器耦合**：函数体内部生成的临时局部绑定、匿名闭包标识与展开来源全部改用**声明或函数内局部递增索引**，不再依赖跨函数全局原子计数器。此举既消除了“上游单个函数缓存 miss 引发全包后续函数编号偏移与连环失效”的隐患，又为函数级无锁并行彻底移除了全局写竞争热点。

位置无关 32 位双轨句柄的位布局示意如下：

```text
 31  30                                                      0
+---+---------------------------------------------------------+
| 0 |             Local Dense Index (0 .. 2^31 - 1)           |  --> 本模块/本段内部直接下标
+---+---------------------------------------------------------+
| 1 |          ImportTable Entry Index (0 .. 2^31 - 1)        |  --> 模块头 ImportTable 外部稳定条目
+---+---------------------------------------------------------+
```

加载模块镜像时，编译器只需遍历体积很小的 `ImportTable`（典型规模为数十到数百条），按每条记录携带的 `128-bit 模块内容哈希 + 稳定声明指纹` 绑定至当前会话已映射的上游只读句柄；模块主体中成千上万条低位局部索引与导入下标本身一字节不改即可直接使用。

### 2. SoA 冷热分离与消除结构体填充

按照遍历热路径的实际访问频率将同一节点的字段拆分为平行数组，避免无关冷字段挤占宝贵的 64B L1/L2 缓存行：

- **2-bit 紧凑依赖状态位图**：将 Push-Pull 依赖图中每个节点的四种状态（`Clean`、`Maybe-Dirty`、`Computing`、`Verified`）压缩编码为 2 bit。单条 64 字节 CPU 缓存行即可连续装载 **256 个节点状态**，使 Push 阶段的脏标记传播扫描几乎 100% 命中 L1 缓存。
- **Tag 与 Data 分离（MultiArrayList 模式）**：
  - AST 节点、HIR 节点、`BodyIr` 节点以及 `SemanticPool` 类型定义均将 1 字节的 `RawTag(u8)` 存入独立的紧凑字节数组，将定长操作数 `Data`（典型为两个 `u32`，合计 8 字节）存入平行数组；
  - 所有变长负载（函数形参列表、结构体字段列表、调用实参、模式匹配分支臂）统一平铺到共享的 `ExtraData: [u32]` 连续数组中，主节点数组仅保存起始偏移与长度；
  - 彻底消除 Rust `enum` 标签后随的字节对齐填充，实测单个节点内存占用缩减 **30%–50%**。
- **旁路表（Side Table）剥离冷元数据**：源码字节区间（`SpanMap`，且顶层项内部采用相对起点偏移以守住 Stage 4 AST Hash 稳定性）、文档注释、宏诊断 provenance 以及调试符号全部迁出热路径主数组，仅在真正触发诊断报错、响应 IDE 悬浮查询或输出调试信息时按节点索引按需访问。

传统 AoS 递归枚举与 Flurry SoA 平行数组在 64B 缓存行上的空间利用对比如下：

```text
传统 AoS（每节点约 32–48B，含标签对齐填充、Span 与堆指针）：
[Tag|pad|Span(8B)|Box<Expr>(8B)|Box<Expr>(8B)|...]  --> 1 条 64B 缓存行仅装 1–2 个节点

Flurry SoA（热路径平行列，冷数据剥离至 SpanMap 侧表）：
tags:       [RawTag; 64]       --> 1 条 64B 缓存行装 64 个节点标签
data:       [(u32, u32); 8]    --> 1 条 64B 缓存行装 8 个定长操作数对（8B/节点）
extra_data: [u32; 16]          --> 1 条 64B 缓存行装 16 个变长负载操作数
status_bmp: [u8; 64]           --> 1 条 64B 缓存行装 256 个 2-bit 依赖状态位
```

### 3. CSR + 单边高位内联反向依赖图

Push 阶段沿反向依赖边传递 `Maybe-Dirty` 时，绝不在每个依赖节点槽位上各自持有一个 `Vec<NodeId>`（否则会造成数万次零散小堆分配与额外指针间接跳转）：

- **CSR（Compressed Sparse Row）紧凑打包**：阶段稳定或落盘时统一打包为两条连续数组——`offsets: [u32]` 与 `edges: [u32]`，顺序遍历吞吐极高。
- **单边高位内联优化**：实际编译依赖图中，绝大多数节点只有唯一一条反向依赖边。对此类单边节点，直接在 `offsets` 槽位的最高位（Bit 31）打标，并将唯一目标 `NodeId` 内联存放在低 31 位中，读取该边时完全省去对 `edges` 数组的第二次内存访存。

```text
offsets[u] 的编码语义：
- Bit 31 == 1（单边内联）: 唯一反向依赖目标即为 offsets[u] & 0x7FFF_FFFF，零 edges 访存
- Bit 31 == 0（多边切片）: 目标列表为 edges[offsets[u] .. next_offset]（next_offset 为该槽位的显式长度终点或下一个非内联槽位的 edges 偏移）
```

### 4. `Term` 两层 Interning 与线程局部 Bump Arena

为了同时获得 **O(1) 结构相等比较（`TermId(u32) == TermId(u32)`）、4 字节 `Copy` 零成本克隆** 与 **多核多线程无锁并行**，Flurry 将类型与语义项的存储生命周期严格划分为两层：

1. **一次性线程局部 Bump Arena（绝不落盘）**：
   - 单个函数体内部的双向 elaboration、活动推断变量、waiter、候选试探事务、临时局部 `Term`、控制流分析以及低级优化状态，全部运行在当前工作线程私有的 Bump Arena 中；
   - 一旦该函数体检查完成并冻结产出不可变的函数级 `BodyIr` 与 `FnVerificationSummary` 验证证书，**直接将 Arena 游标重置归零**——零内存碎片、零原子引用计数开销、零递归 `drop_glue` 树遍历。
2. **跨边界冻结池（64 路分片并发 Interner）**：
   - 只有真正需要跨越函数体或模块边界持久存活的冻结规范类型 `FrozenTerm`，才会进入按 `hash & 63` 分片的 64 路并发 Interner；既保证进程内全局结构唯一，又将跨线程锁竞争压至极低水平；
   - 持久化落盘时，单个模块仅将本模块实际引用的冻结 `Term` 压缩导出为模块局部的 `TermSection`（引用外部模块的声明走 `ImportTable`），绝不顺带序列化全工程无关类型。

两层 `Term` 存储生命周期的边界对照如下：

| 对比维度 | 线程局部 Bump Arena（层 1） | 64 路分片并发 Interner（层 2） |
|---|---|---|
| **存放内容** | 活动推断变量、局部临时 `Term`、候选试探表、控制流图草稿 | 跨函数/跨模块引用的冻结规范类型 `FrozenTerm` 与类型模板 |
| **分配与回收方式** | 线性指针递增分配；函数单元冻结后整块游标归零 | 按 `hash & 63` 分片写入，结构去重，进程级或按镜像生命周期复用 |
| **并发同步成本** | **绝对零锁**（线程私有内存） | 仅跨边界冻结插入时按分片微锁，读命中无锁或极低竞争 |
| **是否允许落盘** | **严禁落盘**（杜绝脏推导状态污染镜像） | 仅把本模块引用的子集压缩为位置无关 `TermSection` 写入 `.flimg` |
| **局部性收益** | 热工作集紧贴当前核心 L1/L2 缓存，消除跨核缓存行乒乓 | `TermId(u32)` 4 字节值传递与 O(1) 模板头快速比对 |

---

## 二、同构持久化与零拷贝 `mmap` 规范

### 1. 4KB 页对齐不可变镜像与 Rust 安全铁律

直接 `mmap` 磁盘文件作为编译器只读数据结构时，必须严格遵守底层系统与 Rust 内存模型的四条安全铁律：

1. **4KB 页对齐分区（Section）**：每个包或模块的持久化镜像 `.flimg` 由固定 Header、`ImportTable`、静态索引表分区、SoA `Tag`/`Data`/`ExtraData` 分区、字符串池以及冷 `SpanMap` 侧表组成。所有分区均按 4KB 操作系统页边界对齐，内部仅含 `u32` 局部索引与相对偏移，零绝对指针。
2. **永不原地覆写（彻底防 `SIGBUS` UB）**：在 Rust 内存模型中，如果一个正被 `mmap` 映射为不可变切片的磁盘文件遭到其他进程或同进程并发截断或原地覆写，读访问会触发硬件 `SIGBUS` 并构成未定义行为（UB）。因此，所有持久化镜像一律采用**内容寻址文件名（`<hash>.flimg`）+ 同目录临时文件完整写盘后原子 `rename`**，确保任何被映射进地址空间的 inode 终身不可变。
3. **零无效判别值 UB**：严禁把 `mmap` 映射出的原始字节切片直接 `transmute` 强转为 `&[RustEnum]`（一旦字节损坏或被篡改，非法判别值立即触发 Rust UB）。所有落盘数组元素必须是 `#[repr(C)]` 无填充 Pod 类型，标签列统一存储为 `#[repr(transparent)] struct RawTag(u8)`（全部 256 个位模式在 Rust 中皆合法），仅在读取点经显式 `match` 安全解码。
4. **分片按需校验保住 Demand Paging**：绝不在冷启动 `mmap` 时对整份多 MB 镜像执行全文件软件 SHA-256 校验（那样会强迫操作系统把所有本来用不到的冷页全部调入物理内存并耗费大量 CPU）。Header 仅保存轻量版本元信息与 **按 Section 或 64KB 页块分片的快速校验摘要表（如 `blake3` / `xxh3`）**，仅在首次触及某个分区页块时按需核验，完整守住操作系统的按需调页红利。

`.flimg` 不可变镜像的 4KB 页对齐物理分区视图如下：

```text
+-------------------------------------------------------------------+ 0x0000 (4KB aligned)
| Header: magic, format_ver, compiler_ver, section_table, chunk_crc |
+-------------------------------------------------------------------+ 4KB aligned
| ImportTable: [(UpstreamPkgHash128, StableDefFingerprint128), ...] |
+-------------------------------------------------------------------+ 4KB aligned
| Static SwissTables: ExportSlot(Module, Name) & ImplSlot(T, Head)  |
+-------------------------------------------------------------------+ 4KB aligned
| Hot SoA Sections: RawTag[], Data[(u32, u32)], ExtraData[u32]      |
+-------------------------------------------------------------------+ 4KB aligned
| Module TermSection & StringPool (UTF-8 contiguous bytes)          |
+-------------------------------------------------------------------+ 4KB aligned
| Cold Side Tables: SpanMap (relative offsets), docs, provenance    |  <-- 仅报错/IDE 触页
+-------------------------------------------------------------------+
```

Rust 侧加载 `.flimg` 的安全核验检查表：

| 安全检查项 | 校验时机 | 失败时的安全处理 |
|---|---|---|
| 魔数、格式版本与端序匹配 | `mmap` 后立即检查 Header | 视为缓存未命中，回退完整重算并覆写新哈希文件 |
| 每个 Section 偏移与长度在文件边界内且 4KB 对齐 | Header 校验阶段 | 拒绝映射切片构造，零越界指针 |
| 按需页块（64KB / Section）快速哈希校验 | 首次访问该分区时 | 立即报错并安全回退，避免读取损坏数据 |
| `RawTag(u8)` 显式解码与下标边界检查 | 热路径读取节点时 | 非法判别值触发确定性错误，绝不产生 Rust UB |

### 2. 静态落盘开放寻址表（SwissTable）的确定性契约

模块级核心槽位索引 `ExportSlot(Module, Name)` 与 `ImplSlot(TraitID, TypeHeadID)` 可以将其控制字节数组（Control Bytes）与紧凑槽位数组按 SwissTable 布局原样落盘。冷启动映射镜像后，编译器直接在只读 `mmap` 页上执行 SIMD 控制字节探测，实现**零启动哈希表重建开销**。为此必须严守两项确定性契约：

- **固定种子确定性哈希**：严禁使用依赖进程随机种子的 `RandomState`（如标准库默认 SipHash），统一使用固定种子的确定性高速哈希函数（如固定 seed 的 `xxh3`、`rapidhash` 或 `FxHash`）。
- **进程无关物理键**：严禁拿进程内动态分配的 `Symbol(u32)` 或临时 `DefId` 作为持久化静态表的探测键：
  - `ExportSlot` 静态表以**符号名 UTF-8 字节串的确定性 64-bit 哈希**探测，槽位命中后再比对字符串池中的原始字节切片；
  - `ImplSlot` 静态表以稳定 256-bit 复合键 **`(StableDefHash128(Trait), StableDefHash128(TypeHead))`** 直接探测。

静态只读页上的零重建查找流程如下：

```text
lookup_static_export(mapped_table, name_utf8):
    h64 = deterministic_hash_fixed_seed(name_utf8)
    h1  = h64 >> 7          -- 初始分组下标（mod group_count）
    h2  = (h64 & 0x7F) as u8 -- 7-bit 控制指纹（最高位 0 表示占用）
    for group in triangular_probe(h1):
        ctrl_vec = simd_load_16(mapped_table.ctrl[group])
        for slot in bitmask(simd_cmpeq(ctrl_vec, h2)):
            entry = mapped_table.slots[group * 16 + slot]
            if mapped_string_slice(entry.name_span) == name_utf8:
                return Some(entry.local_handle)
        if bitmask(simd_cmpeq(ctrl_vec, EMPTY_CTRL)) != 0:
            return None     -- 遇到空槽即确定不存在（支持 O(1) 负依赖判定）
```

### 3. 持久化粒度：分期演进，初期不引入 LSM Delta Journal

实测整个 sysroot（6 个内置包共 163 个源码文件）的完整 `ElaboratedBase` 体积仅约 **2.67 MB**（单个模块均值约 **16 KB**），而用户日常编辑的单个模块镜像通常介于数 KB 到数十 KB 之间——在现代文件系统上整块顺序写入并原子 `rename` 耗时不足 **0.1 ms**。因此持久化策略坚持务实的分期演进路线：

- **阶段一（默认采用，低复杂度高可靠性）**：采用 **上游闭包只读聚合 `mmap` 基线（如 sysroot `.flimg` 镜像，零写放大） + 当前编辑包按模块独立不可变镜像文件（原子替换）** 的双层组合。初期明确不引入 Overlay Map、LSM Delta Journal 与后台 Compaction 线程，确保查询路径单一直观、并发读零竞态。
- **阶段二（按实测瓶颈按需引入）**：仅当未来出现百 MB 级超大规模全局反向依赖图且实测整块重写的写放大确实成为瓶颈时，再针对全局 CSR 反向依赖图局部叠加增量追加日志与后台异步合并。

---

## 三、运行时与持久化布局映射总表

| 数据类别 | 运行时内存布局 | 磁盘持久化布局（`.flimg`） | 核心工程收益 |
|---|---|---|---|
| **依赖状态位** | 2-bit 紧凑位图（按 `NodeId` 直接寻址） | 随快照整块落盘或按指纹快速重建 | 单 64B 缓存行装载 256 个节点，Push 顺序扫描无分支跳转 |
| **AST / HIR / 签名 / 函数级 `BodyIr`** | SoA（1B `RawTag` + 8B `Data` + `ExtraData`）+ `1+31` 位置无关句柄 | 4KB 页对齐不可变内容寻址镜像，零拷贝 `mmap` | 消除对齐填充与递归堆树深拷贝，冷启动零解码、按页载入 |
| **槽位索引（`ExportSlot` / `ImplSlot`）** | 固定种子、控制字节分离的紧凑哈希表 | 静态 SwissTable 原样落盘（UTF-8 / 128-bit 稳定键） | 冷启动零表重建耗时，直接在只读映射页执行 SIMD 探测 |
| **反向依赖边** | CSR 紧凑行存储 + 单边高位内联 | CSR 连续块直接落盘，跨模块边经 `ImportTable` 绑定 | 消除数万零散 `Vec` 堆头，极大提升顺序扫描吞吐 |
| **冷元数据（`SpanMap` / 注释 / Provenance）** | 平行侧表（项内相对偏移） | 独立冷 Section，仅报错或 IDE 查询时触页 | 守住 Stage 4 AST Hash 稳定性，热路径缓存零污染 |
| **函数体局部推导状态** | 线程局部 Bump Arena | **严禁落盘**（函数完成即游标归零） | 彻底切断常驻内存膨胀源头，天然支撑函数级无锁并行 |

---

## 四、模块级与函数级无锁并行调度

借助单向包依赖隔离、位置无关 `1+31` 句柄、只读 `mmap` 上游镜像与线程局部 Bump Arena，Flurry 的并行编译沿三个递增粒度自然展开：

```mermaid
flowchart LR
    W["层次 1：Tarjan SCC 包波次并行"] --> M["层次 2：同包内模块级并行前端（Stage 3–5）"]
    M --> F["层次 3：函数级无锁并行 UnitElab 与 FnVerify"]
    F --> S["按规范声明顺序确定性重排诊断与产物"]
```

1. **包波次并行（Wave-Level Parallelism）**：先通过 Tarjan 强连通分量缩点构造无环包依赖 DAG，同一波次内彼此独立的包直接并发编译。
2. **模块级并行前端（Module-Level Parallelism）**：同一包内所有发生变更的 `.fl` 文件并行执行 Stage 3–4（词法分析、局部宏展开、局部重 parse、相对 Span 侧表与双 AST 哈希）以及 `ExportSlot` / `ImplSlot` 头部索引构造；随后并行推进各模块的 HIR lowering（Stage 5）。
3. **函数级无锁并行 Elaboration 与就地验证（Function-Level Parallelism）**：
   - 当模块公开接口头部（`HeaderHirHash`、公开函数签名、结构体布局以及 `ImplSlot`）全部就绪并冻结为只读共享视图后，**全包所有函数体的 `UnitElab` 均可直接分发至工作线程池完全无锁并行执行**——每个函数在工作线程私有的 Bump Arena 内独立完成双向推导与候选求解，输出自包含的只读函数 `BodyIr` 段后即刻重置游标；
   - 依托公开接口详写内存效果与可达性契约，**`fcu_verify`（覆盖 `flow` / `purity` / `cleanup`）同步下沉至每个单函数的并行工作单元内就地完成**，签发单函数 `FnVerificationSummary` 验证证书，彻底避免整包拼装后的单线程全局扫描与整包深拷贝；
   - **确定性重排保证**：所有诊断信息、导出表顺序与代码生成产物在汇聚阶段严格按照源程序规范声明顺序重排，确保无论 `-j/--jobs` 线程数如何变化，编译器输出与诊断顺序 100% 确定一致。

---

## 五、已落地纯 FCU 架构与演进总结

旧有的 `nir::Package` 递归堆对象树与手写 `nir::codec` 编解码管线已经彻底退役。本章规范的全部核心设计——DOD SoA 冷热分离布局、`1+31` 位置无关句柄、线程局部 Bump Arena、`SemanticPool` 两层 Interning、扁平 SoA `BodyIr`、按需单函数 `FnVerify` 以及 4KB 页对齐零拷贝 `.flimg` 不可变镜像——均已在纯 FCU 工作区中统一落地，各核心 crate 的职责映射如下：

| 工作区 Crate | 承担的 DOD / 并行 / 持久化职责 |
|---|---|
| `semantic_pool` | 64 路分片冻结类型池、`1+31` 位置无关句柄、静态 SwissTable 与 `.flimg` 只读镜像映射 |
| `body_ir` | 扁平 SoA（`RawTag` + `Data` + `ExtraData`）函数级不可变主体 IR 与相对偏移 `SpanMap` |
| `fcu` | 增量依赖图 `DepGraph`、2-bit 状态位图、CSR 反向边与并发单飞 `UnitSlot` 调度 |
| `comptime_vm` / `fcu_ptc` / `fcu_tyres` | 紧凑字节码 VM、命题类型约束求解器与结构索引 trait 候选解析 |
| `fcu_elab` / `fcu_verify` / `fcu_iir` | 线程局部 Bump Arena 内的函数级无锁并行 `UnitElab`、就地 `FnVerify` 与高级具体实例 IIR 生成 |

各 crate 之间的完整数据结构定义、并发槽位状态机、镜像二进制格式与跨阶段边界契约，详见 [FCU 架构总览与实施路线](fcu-architecture/00-overview-and-roadmap.md)。
