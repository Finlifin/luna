# 00 — Flurry FCU 终态架构总览、统一契约与实施路线（淘汰 `nir::Package`，20x 加速目标）

**语言：** [English](../../../../../docs/compilation/fcu-architecture/00-overview-and-roadmap.md) · 简体中文

> [!IMPORTANT]
> 本系列规格文档定义了 Flurry 编译器中端（`SemanticPool` / `Fcu` / `BodyIr` / `ComptimeVm` / `FnVerify` / `IirUnit` / `.flimg`）的**最终目标架构**，直接面向最终交付设计，**彻底淘汰 `nir::program::Package` 与 `iir::Package` 整包对象**，以 **`luna check` 20x 提速、16x 峰值内存压降** 为硬性验收目标。

---

## 一、架构动机与性能/内存验收目标（硬性红线）

### 1.1 为何必须彻底淘汰整包对象（`nir::Package` / `iir::Package`）

在旧版 `luna` 编译器管线中，前端、elaboration、comptime 求值、程序验证、物化（materialization）与代码生成全部围绕整包可变聚合体 `nir::program::Package` 与 `iir::Package` 运转。随着标准库、六大内置包与复杂用户工程（如 `json_kit` 与 `complex/flurry`）规模增长，整包模型暴露出五类相互放大的系统性退化：

1. **整包克隆与线程分叉的内存雪崩**：为了在并行 elaboration 或临时清理阶段规避共享可变借用冲突，旧管线不得不频繁执行 `fork_worker_checker`（多工作线程复制包状态，造成 `+3.24 GiB` 峰值内存膨胀）以及 19 次整包物化循环 `cleanup_scratch_package`（额外造成 `+3.58 GiB` 内存分配与 `14.2 s` CPU 消耗）。
2. **未驻留递归树与深拷贝税**：`nir::Term`、`nir::Expr`、`nir::Pattern` 均以未去重的堆分配递归树存在，在推导、PTC 求解、布局查询、模板实例化与整包克隆间被反复深拷贝和递归比较，导致分配器锁竞争与末级缓存（LLC）失效率居高不下。
3. **整包查询边界导致增量失效粒度过粗**：任何依赖查询都以整个 `&nir::Package` 为输入上下文，叶文件修改一行便触发大量上游声明与依赖图的重算（`24,228× prepare_required_root` 耗费 `8.8 CPU-s`），热增量检查耗时长达 `20.74 s`，几乎退化为冷启动全量重编。
4. **调用点局部身份污染特化缓存**：开函数（open function）与泛型容器方法在旧 `InstanceKey` 中直接混入调用点局部 `RuntimeId` 与调用方私有 `Rigid`，导致所有携带 `quote .allocator` 的核心方法（如 `Vec.push`、`String.push_str`）缓存命中率跌至 **~2%**，同一方法被迫重复 elaborate 数十至数百次。
5. **后端单模块文本 IR 瓶颈**：旧构建管线将整包物化为单个 `iir::Package` 并输出单一巨型文本 `.ll` 模块交由 LLVM 串行优化，单模块优化耗时高达 `16.4 s`，完全无法利用多核并行与函数级缓存。

FCU（Flurry Compilation Unit）终态架构以**细粒度内容寻址、不可变并发共享、按需单飞（single-flight）计算、流式释放与零拷贝镜像持久化**取代整包聚合，从数据结构根部消除上述五类退化，而非在旧 `Package` 外围叠补丁。

### 1.2 性能与内存验收目标（硬性红线）

以实测基线 `tmp/json_bench/complex/flurry/`（1,300 行主文件 + `json_kit` + 6 内置包，AMD Ryzen 9 9950X3D 16C/32T）及 `packages/json_kit` 测试集为统一标尺，终态架构必须同时满足以下四项硬性验收红线：

| 场景 | 旧基线（`dev @ f0b2fe8a`） | 终态目标（20x 加速） | 核心消除项 |
|---|---|---|---|
| **冷启动 `luna check complex/flurry`** | `22.51 s` / **`8,062 MiB`** RSS | **`<= 1.10 s`** / **`<= 500 MiB`** RSS（预期 ~0.99 s / ~375 MiB） | 删 `fork_worker_checker` (+3.24 GiB)、删 19× `cleanup_scratch_package` (+3.58 GiB / 14.2 s)、删 24,228× `prepare_required_root` (8.8 CPU-s)、`OpenInstance` 命中率 2% → >90% |
| **热上游 + 叶文件改 1 行 `luna check`** | `20.74 s` / **`8,014 MiB`** RSS | **`<= 150 ms`** / **`<= 250 MiB`** RSS（预期 56–102 ms） | `.flimg` 零拷贝 `mmap` 挂载上游 + 池化 `DepGraph` 精确早期截断（Early Cutoff） |
| **冷启动 `luna build complex/flurry --release`** | `37.58 s` | **`<= 3.5 s`**（热增量 **`<= 0.6 s`**） | 直连 LLVM-C 并行 CGU + ThinLTO 缓存（消除 16.4 s 单模块文本 `.ll` 优化瓶颈） |
| **热 `luna test packages/json_kit`** | `56.19 s` / `5,788 MiB` RSS | **`<= 1.8 s`**（单脏测 **`<= 0.4 s`**） | 共享库 CGU `.flobj` 缓存 + 独立测试分片 CGU |

### 1.3 四类场景的端到端延迟与内存预算拆解

为了确保四项硬性目标可独立观测、可定位回归，每个关键指标对应明确的架构预算边界：

| 验收维度 | 预算来源 | 负责子系统与对应规格 |
|---|---|---|
| **冷启动 `luna check` 峰值 RSS `<= 500 MiB`** | `SemanticPool` + 并发 `InferenceArena` 峰值 `~42 MiB`；`Fcu` 元数据/索引/图结构受控；`BodyIr` 在完成 `FnVerify` 后按 `BodyIrBudget` 背压流式释放，不再整包驻留内存 | [`01-semantic-pool.md`](01-semantic-pool.md) §8、[`03-body-ir-and-comptime.md`](03-body-ir-and-comptime.md) |
| **冷启动 `luna check` 耗时 `<= 1.10 s`** | `TermId`/`TypeRef` 32/64-bit `Copy` 句柄免除递归深拷贝与 `Term::eq`；规范化 `OpenInstanceKey` 将开函数重编降低 10x–20x；工作窃取单飞调度器跑满多核；`ComptimeVm v2` 消除解释器分配与热点循环开销 | [`01-semantic-pool.md`](01-semantic-pool.md)、[`02-fcu-and-concurrency.md`](02-fcu-and-concurrency.md)、[`03-body-ir-and-comptime.md`](03-body-ir-and-comptime.md) |
| **脏叶 1 行热增量 `<= 150 ms`** | 上游 6 内置包与 `json_kit` 通过 4KB 页对齐 `.flimg` 零拷贝 `mmap` 直接挂载（零解码、按页调入）；`DepGraph` 以 `AnalUnit` 粒度比对声明指纹与 `FnVerificationSummary.summary_hash`，在签名与摘要未变时立即触发早期截断（Early Cutoff） | [`01-semantic-pool.md`](01-semantic-pool.md) §2.4、[`02-fcu-and-concurrency.md`](02-fcu-and-concurrency.md)、[`04-downstream-no-package.md`](04-downstream-no-package.md) |
| **Release 构建 `<= 3.5 s` / 热 `luna test <= 1.8 s`** | `MonoKey -> IirUnit` 按需单态化直连 LLVM-C 并行生成多个 CGU，配合 ThinLTO 增量缓存与共享库 `.flobj` 缓存，测试入口拆分为独立测试分片 CGU，改单个测试函数只需重编极小分片 | [`04-downstream-no-package.md`](04-downstream-no-package.md) |

---

## 二、规格文档地图

四篇底层规格彼此严格对齐，覆盖从比特级布局到并行调度、Comptime VM、验证、代码生成与磁盘持久化的全链路契约。任何实现 crate 不得偏离四篇规格定义的公共布局与不变量：

| 文档 | 核心主题 | 关键交付契约 |
|---|---|---|
| [`01-semantic-pool.md`](01-semantic-pool.md) | **`SemanticPool` 与两层类型表示** | `[lane: 8 \| local_idx: 24]` 统一 32-bit 句柄（并在 `01` §2.2 演进定型为 `1+31` 分页虚拟地址空间与零开销 `?TermId` niche）、分块 append-only `PoolLocal` + 64 路无锁读 `Shard`、全量 62 种 `nir::Term` 无特判 `RawTag(u8)` SoA 编码、`TypeRef { core, env }`、`OpenInstanceKey` 洞规范化、`InferenceArena`、`PtcWorld`/`LayoutWorld`/`TypeIdWorld` |
| [`02-fcu-and-concurrency.md`](02-fcu-and-concurrency.md) | **`Fcu`、`PerThread`、`UnitElab` 与并发查询引擎** | 旧 `Checker` 全部 264 字段逐一去向、`Fcu` / `PerThread<'fcu>` / `UnitElab<'pt>` 三层所有权、`LocalUndoLog`、24 种 `AnalUnit`、16B 原子单飞 `UnitSlot`、跨线程 `WaitGraph` 死锁/环检测、工作窃取调度器、`DepGraph` 早期截断 |
| [`03-body-ir-and-comptime.md`](03-body-ir-and-comptime.md) | **扁平 SoA `BodyIr` 与 `ComptimeVm v2`** | 166 种 `ExprKind` + 20 种 `Pattern` 的无损扁平 SoA 编码（18–22 B/node 热区）、流式释放与 `BodyIrBudget` 背压；**`ComptimeVm v2`**：64-bit `ComptimeVal`（57-bit 立即数 + `RotatedF64` + 局部 `ArenaHandle`）、求值局部可回收 `ComptimeArena`（循环零 `SemanticPool` 污染 + `max_arena_bytes`/`max_steps` 护栏）、`NSBC` 风格 32-bit 寄存器字节码 `ComptimeBc`（零 `EVAL_EXPR_NODE` 回退 + `SuspendedVmFrame`）、三级执行阶梯（Tier 0 直解释 + Tier 1 `ComptimeBc` + Tier 2 零 LLVM W^X `x86_64` Baseline/Loop-OSR JIT）、`ComptimeSlots` 无指针值引用、`MemoizedCall`、CMTT 与事务性类型合成 |
| [`04-downstream-no-package.md`](04-downstream-no-package.md) | **淘汰 `nir::Package`、`FnVerify`、直连 `IirUnit`/LLVM 与 `.flimg`** | 旧 `nir::Package` 全部 43 字段完整迁移/删除清单、96B Pod `FnVerificationSummary`（含 `stack_bytes`）、按需 `FnVerify` + 私有递归局部 Tarjan SCC、`MonoKey -> IirUnit`、直连 LLVM-C 并行 CGU/ThinLTO、4KB 页对齐零拷贝 `.flimg` 镜像 |

### 2.1 四篇规格的数据流与协作关系

在全链路中，四篇规格分别约束编译器的四个水平/垂直切面：

1. **不可变语义底座（[`01-semantic-pool.md`](01-semantic-pool.md)）**：所有进程内跨线程共享的类型、常量、范式（normal form）、字符串符号与运行时替换环境统一驻留于 `SemanticPool`，通过 32-bit / 64-bit `Copy` 句柄传递；所有临时推导变量（`MetaId`）被类型系统硬隔离在单分析单元的 `InferenceArena<'bump>` 内，永远无法污染全局池。
2. **并发协调与单飞查询（[`02-fcu-and-concurrency.md`](02-fcu-and-concurrency.md)）**：`Fcu` 作为只读共享的编译单元容器，通过 24 种 `AnalUnit` 驱动全程序细粒度按需计算；每个工作线程独占一个 `PerThread<'fcu>`，在执行单个单元时创建短生命周期 `UnitElab<'pt>` 与局部 `LocalUndoLog`，通过 `UnitSlot` 保证跨线程单飞计算、通过 `WaitGraph` 确定性检测循环依赖、通过 `DepGraph` 记录细粒度指纹依赖。
3. **函数体表示与多级编译期求值（[`03-body-ir-and-comptime.md`](03-body-ir-and-comptime.md)）**：每个完成 elaboration 的函数体或开函数特化体产出紧凑的扁平 SoA `BodyIr`；`ComptimeVm v2` 直接消费 `BodyIr` 与 `SemanticPool`，在局部可回收 `ComptimeArena` 中执行 Tier 0 / Tier 1 / Tier 2 求值，仅在稳定边界将结果冻结回 `TermId`，避免循环中间值污染全局语义池。
4. **按需验证、并行代码生成与磁盘镜像（[`04-downstream-no-package.md`](04-downstream-no-package.md)）**：`FnVerify` 按函数单元（对相互递归的私有组使用局部 Tarjan SCC）消费 `BodyIr` 并产出 96B Pod `FnVerificationSummary`；`luna check` 模式下完成验证即可流式释放 `BodyIr`；`luna build`/`luna test` 模式下按 `MonoKey` 物化为独立 `IirUnit` 并直连 LLVM-C 并行产出 CGU；上游包与编译产物经 4KB 页对齐 `.flimg` 镜像持久化，供下次构建零拷贝 `mmap` 挂载。

与本系列直接相关的语言级与编译架构上游文档包括：
- [`../dod-and-parallelism.md`](../dod-and-parallelism.md)：DOD 句柄规范、线程安全与 `1+31` 磁盘句柄原则；
- [`../runtime-dependent-types.md`](../runtime-dependent-types.md)：运行时依赖类型的两层表示、`core`/`env` 分离与环境交付计划语义；
- [`../elaboration.md`](../elaboration.md) 与 [`../staging-and-freezing.md`](../staging-and-freezing.md)：elaboration 与 comptime 交织以及冻结边界契约；
- [`../incremental-architecture.md`](../incremental-architecture.md) 与 [`../incremental-queries.md`](../incremental-queries.md)：增量查询模型与早期截断规则；
- [`../iir-and-codegen.md`](../iir-and-codegen.md)：IIR 保留语义与下游降码契约。

---

## 三、跨文档统一核心句柄与接口权威表

四篇规格共享以下**唯一规范命名与内存布局**（任何实现 crate 必须直接引用 `semantic_pool` / `body_ir` / `fcu` 导出的同一类型，不得另造别名或包装）：

| 类型名 | 大小 / 对齐 | 所属 crate | 定义与语义 |
|---|---|---|---|
| `TermId(u32)` / `OptTermId(u32)` | `4 B` / `4` | `semantic_pool` | 驻留于 `SemanticPool` 的不可变类型/值/范式 core（绝不含调用点局部 `RuntimeId` 或 `MetaId`）；`0..64` 为预驻留原语与热点常量，早期按 `[lane: 8 \| local_idx: 24]` 规划并已在 `01-semantic-pool.md` §2.2 统一演进为 `1+31` 分页虚拟地址空间（`u32::MAX` 作为零开销 niche） |
| `SymId(u32)` / `OptSymId(u32)` | `4 B` / `4` | `semantic_pool` | 驻留于连续 UTF-8 字符串池的不可变符号/字面量句柄（`EMPTY = 0`） |
| `RuntimeEnvId(u32)` | `4 B` / `4` | `semantic_pool` | 驻留于运行时替换池的句柄（`EMPTY = 0`） |
| `ExtraSlice { start: u32, len: u32 }` | `8 B` / `4` | `semantic_pool` | 指向 `extra: [u32]` 中连续变长负载的统一句柄（`03` 中提及的 `SliceId` 即此类型） |
| `TypeRef { core: TermId, env: RuntimeEnvId }` | `8 B` / `4` | `semantic_pool` | 完整运行时依赖类型引用；`Eq`/`Hash` 必须同时比较 `core` 与 `env`（`AGENTS.md` §5） |
| `PackageId(u16)` | `2 B` / `2` | `semantic_pool` | 拓扑序密集包编号（`04` 中简称 `PkgId` 即此类型） |
| `FileId(u32)` / `ModuleId(u32)` | `4 B` / `4` | `semantic_pool` | 密集文件/模块编号 |
| `DeclId(u32)` / `OptDeclId(u32)` | `4 B` / `4` | `semantic_pool` | 确定性预分配的声明编号（按 `(PackageId, sorted FilePath, item order)`）；磁盘上采用 `1+31` 位置无关编码 |
| `OpenInstanceId(u32)` | `4 B` / `4` | `semantic_pool` | 内容寻址的 `OpenInstanceKey`（已按洞规范化）句柄 |
| `GlobalRuntimeId(u32)` | `4 B` / `4` | `semantic_pool` | 规范全局运行时单例身份（如 `std.mem.DefaultAllocator.default`），可安全进入 `TermId` 以保住零 `AllocErr` 范式 |
| `RawTag(u8)` / `RawOp(u8)` / `RawPatOp(u8)` | `1 B` / `1` | `semantic_pool` / `body_ir` | 零拷贝 `mmap` 合法标签列元素（全 256 位模式合法，零判别值 UB） |
| `ExprId(u32)` / `PatId(u32)` / `LocalIdx(u32)` | `4 B` / `4` | `body_ir` | 单 `BodyIr` 内部密集索引（彻底解耦全局单调计数器） |
| `ComptimeVal(u64)` | `8 B` / `8` | `comptime_vm` | 64-bit `#[repr(transparent)]` 编译期标签值（`0b000` 求值局部 `ArenaHandle`、`0b001` 57-bit Immediate 含 4-bit 子标签、`0b010..=0b111` `RotatedF64`）；与 Tier-2 `x86_64` JIT ABI 比特对齐，严禁将 `ArenaHandle`/`SlotRef` 泄露至 `SemanticPool` |
| `AnalUnit` (`8 B`) / `VerifyKey` | `8 B` | `fcu` | 单飞并行查询与 `DepGraph` 依赖追踪的最小调度单元 |
| `FnVerificationSummary` | `96 B` Pod | `fcu` | 不可变每函数验证证书（含 `summary_hash`、`flags`、`memory_effect`、`stack_bytes`、错误/效应行与 `ExtraSlice`s） |

### 3.1 跨边界句柄隔离铁律

为防止生命周期污染、内存泄漏与持久化破坏，上述句柄遵循四条强制隔离规则：

1. **只增共享池边界（`SemanticPool`）**：只允许接收冻结的规范 `TermId`、`SymId`、`RuntimeEnvId`、`DeclId` 与 `GlobalRuntimeId`。任何单元局部 `MetaId`、调用点局部 `RuntimeId`、或 `ComptimeVm` 求值局部 `ArenaHandle` / `IMM_SLOT_REF` 在类型系统层面均禁止构造进 `SemanticPool`。
2. **运行时句柄与磁盘句柄分离**：内存中使用的 `TermId`/`DeclId`/`SymId`/`RuntimeEnvId` 与 `.flimg` 磁盘中的 `1+31` 位置无关句柄（`DiskTermId`/`DiskDeclId`/`DiskSymId`/`DiskRuntimeEnvId`）使用独立 newtype 区分，挂载时通过确定性重定位映射（详见 [`01-semantic-pool.md`](01-semantic-pool.md) §2.4 与 [`04-downstream-no-package.md`](04-downstream-no-package.md)），确保 `.flimg` 产物与进程内线程号、调度顺序完全无关。
3. **无未定义行为（UB）的零拷贝列**：所有直接从 `mmap` 映射区作为切片借用的标签列一律使用 `RawTag(u8)` / `RawOp(u8)` / `RawPatOp(u8)`，全 256 个字节位模式在 Rust 内存模型下均合法；在业务边界再做显式 `try_from` / `match` 分派，绝不直接将裸字节强制转型为受限判别值 `enum`。
4. **单函数局部索引解耦**：`ExprId`、`PatId`、`LocalIdx` 严格从 `0` 开始在单个 `BodyIr` 内密集编号，不消耗任何全局原子计数器；多个函数在并行线程中各自构建 `BodyIr` 时互不干扰，且其内部索引序列在单线程与多线程下天然逐位相同。

---

## 四、终态 Workspace Crate 拓扑图

```mermaid
flowchart TD
    S["symbol / lex / parse / ast / macro_expander / resolve / hir / ast_lowering"] --> FCU
    SP["semantic_pool (NEW)<br/>TermId, SymId, TypeRef, PoolLocal, Shards,<br/>LayoutWorld, TypeIdWorld, PtcTermView"] --> BI["body_ir (NEW)<br/>Flat SoA BodyIr, PatternStore,<br/>CompactMatchPlan, BodyIrDisplay"]
    SP --> PTC["fcu_ptc (on TermId)"]
    SP --> TR["fcu_tyres (on InferenceArena + FrozenImplIndex)"]
    SP --> FCU["fcu<br/>Fcu, PerThread, AnalUnit, UnitSlot, WaitGraph,<br/>DepGraph, DenseDeclTable, FrozenImplIndex,<br/>FnVerificationSummary, MappedFlimg (.flimg)"]
    BI --> FCU
    CR["comptime_runtime (kept leaf)"] --> CVM["comptime_vm (ComptimeVm v2)<br/>64-bit ComptimeVal + Reclaimable ComptimeArena + ComptimeSlots<br/>Tier-0 BodyIr + Tier-1 32-bit ComptimeBc + Tier-2 Zero-LLVM W^X x86_64 OSR JIT<br/>(replaced comptime_interpretor/compiler/executor)"]
    FCU --> CVM
    PTC --> ELAB["fcu_elab (UnitElab + LocalUndoLog)<br/>Replaced legacy Checker, parallel.rs, world_cache.rs, incremental.rs, required.rs"]
    TR --> ELAB
    CVM --> ELAB
    FCU --> ELAB
    FCU --> PV["fcu_verify<br/>(per-unit FnVerify + local Tarjan SCC)"]
    ELAB --> PV
    FCU --> MAT["fcu_iir<br/>(per-MonoKey IirUnit; replaced iir::Package)"]
    PV --> MAT
    MAT --> LUNA["luna<br/>check_fcu, streaming BodyIr drop,<br/>direct LLVM-C parallel CGUs + ThinLTO + .flimg"]
    ELAB --> LUNA
```

### 4.1 层次化单向依赖约束

终态 Workspace 严格维持**无环分层依赖**，防止中后端反向耦合：

- **第 0 层（词法/语法/HIR 前端与基础值叶 crate）**：`symbol`、`lex`、`parse`、`ast`、`macro_expander`、`resolve`、`hir`、`ast_lowering` 仅产出前端声明与 HIR；`comptime_runtime` 作为纯叶 crate 保留底层原语运算支持。
- **第 1 层（核心数据结构底座）**：`semantic_pool` 不依赖 `fcu`、`body_ir` 或任何求解器；`body_ir` 仅依赖 `semantic_pool`；`fcu` 汇聚 `semantic_pool`、`body_ir` 与前端产物，提供并发单飞调度、声明表、只读实现索引与 `.flimg` 镜像映射。
- **第 2 层（纯语义引擎）**：`fcu_ptc`、`fcu_tyres` 仅面向 `semantic_pool`（及通过窄只读 trait 对接 `fcu`），与具体 `UnitElab` 状态完全解耦；`comptime_vm` 通过 `fcu` 与 `comptime_runtime` 执行编译期求值与反射。
- **第 3 层（单单元分析与验证）**：`fcu_elab` 组装 `fcu_ptc`、`fcu_tyres`、`comptime_vm` 与 `fcu` 完成声明签名与函数体 elaboration；`fcu_verify` 按函数单元消费 `BodyIr` 与摘要接口产出 `FnVerificationSummary`。
- **第 4 层（按需物化与单二进制 CLI 驱动）**：`fcu_iir` 按 `MonoKey` 产出独立 `IirUnit`；`luna` 单二进制 CLI 统一编排 `check` / `build` / `test`、流式 `BodyIr` 释放、LLVM-C 并行 CGU/ThinLTO 与 `.flimg` 读写（遵循 `AGENTS.md` 取消独立 anar 计划、保持 `luna` 单二进制 CLI 的原则）。

### 4.2 彻底退役删除的旧组件

以下旧模块与 crate 在终态切换完成后**100% 删除，不留兼容壳**（严禁保留桥接转换层或“兼容旧 `Package` 的旁路”）：

- `compiler/nir` 中的 `nir::program::Package`、树形 `nir::Term` / `nir::Expr` / `nir::Pattern` 与手写 `nir::codec`（整个 `nir` crate 退役）。
- `compiler/elaboration` 中的 `struct Checker`、`parallel.rs`、`world_cache.rs`、`incremental.rs`、`required.rs`（迷你包构建链路）、`UndoMatchPlans` 等全局回滚表。
- `compiler/comptime_executor`、`compiler/comptime_compiler`、`compiler/comptime_interpretor`（合并重写为 `compiler/comptime_vm`）。
- `compiler/iir` 中的 `iir::Package` 与 `compiler/materialization` 中的 `DeclarationSnapshot` / `InstantiationSession`。
- `compiler/luna/src/frontend.rs` 与 `cleanup.rs` 中的 `cleanup_scratch_package` 19× 整包物化循环。

---

## 五、不变量与 `AGENTS.md` 语义红线核对清单

每波实现合并前必须逐项验证以下七条硬性语义不变量；任何为了追求短期通过率而妥协语义边界的实现一律视为不合格：

1. **无 `Option` / `Result`**：可选类型（`?T`）与错误结果（`!E T` / `![E1, E2] T`）维持独立语义与独立 ABI，绝不合并，也不在 prelude 或内置包中引入同名枚举替代语言原生机制。
2. **错误行与效应行严格分离**：`FnVerificationSummary` 与 `TermId` 分别存储 `error_row`（`RawTag::ErrorResult` / `RawTag::DeferredErrorResult`）与 `effect_row`（`RawTag::Computation`），绝不将错误与代数效应混用同一行容器或消除语义。
3. **无 `Tuple` / `meta.List<Type>` 特判**：`NormalForm` 保持通用不展开，`Identity<T> != T`。`Tuple` 通过 `pub const Tuple: pure comptime fn<...Es: meta.List<Type>> -> Type = .Tuple'builtin;` 走完全通用的 normal-form 头与收集形参机制；任何用户自定义的 normal-form 类型享有与 `Tuple` 和 `meta.List<Type>` 完全等价的驻留、比较与求值路径。
4. **运行时依赖类型两层不变量**：`TypeRef` 比较必含 `env`（共享 `core` 绝不意味着完整类型相等）；`OpenInstanceKey` 保留 `GlobalRuntimeId`（维持默认分配器零 `AllocErr` 范式，例如 `Id<allocator> == Id<std.mem.DefaultAllocator.default>` 精确消去 `AllocErr`）并将非全局运行时依赖按左到右首次出现序规范化为 `Hole(0..k, Runtime)`，同时严格保持调用点别名等价类。
5. **严禁 Comptime 指针、零 `SemanticPool` 污染与三载体等价**：`ComptimeVm v2` 仅允许 `ComptimeVal` 与局部 `ComptimeSlots` 值引用（`IMM_SLOT_REF`），严禁暴露 comptime 指针类型或操作（如 `*self`、`.ref`、`.*`），严禁要求 runtime `Copy`/`Clone` 支持 comptime `self` 可变接收者；循环中间值 100% 落在可回收 `ComptimeArena`（对 `SemanticPool` 零写入，仅边界 `freeze_to_term` 驻留后 O(1) `reset()`）；Tier 0 / Tier 1 / Tier 2（W^X `x86_64` Baseline+OSR JIT）满足 `Tier0 == Tier1 == Tier2` 100% 比特确定性等价。
6. **六包内置豁免与纯点路径**：六大内置包（`builtin`、`meta`、`build`、`attrs`、`std`、`verification`）保持对 builtin 类型的 `impl` 豁免；除 `std` 外其余五包 prelude 默认导入；所有源码、公开接口、诊断与 S-expr 显示保持纯点分隔路径与规范格式。
7. **`threads = 1` 与 `threads = N` 零分叉确定性**：单线程与多线程执行同一套单飞查询路径，输出 IR、符号、布局与排序后诊断 100% 比特一致；`TermDisplay` / `BodyIrDisplay` 与 `.flimg` 写盘绝不泄露线程 `lane`、哈希值或进程内指针地址。

### 5.1 关键红线的 Flurry 语义对照示例

以下示例直观展示了 FCU 架构必须在类型驻留、开函数规范化与 Comptime VM 中严格保真的 Flurry 语义边界：

```flurry
-- 1. 错误行与效应行严格分离，且可选类型 ?T 与错误结果 !E T 互相独立
enum ParseErr {
    UnexpectedEof,
    InvalidSyntax,
}

effect trace(msg: str) -> void;

-- 返回类型在 SemanticPool 中分别编码 Computation(trace) 与 ErrorResult([ParseErr], ?u64)
fn parse_optional_id(input: str) -> #trace !ParseErr ?u64 {
    trace("parse_optional_id")#;
    if input.len() == 0 {
        return null;
    }
    -- 省略具体解析：失败时返回 error ParseErr.InvalidSyntax，成功时返回 ?u64
    return 42;
}

-- 2. 运行时依赖类型与默认分配器零 AllocErr 范式（OpenInstanceKey 保留 GlobalRuntimeId）
-- 默认分配器：allocator 为 RuntimeGlobal(DefaultAllocator.default)，
-- std.mem.DecideAllocErr(allocator) 归约为 []，不暴露 AllocErr。
-- 自定义分配器：allocator 为局部绑定（规范化为 Hole(0, Runtime)），
-- 50 处调用共享同一 OpenInstanceId，且 DecideAllocErr(allocator) 保留 [AllocErr]。
fn append_byte(
    buf: *std.collections.Vec<u8, .A = A, .allocator = allocator>,
    byte: u8,
) -> !std.mem.DecideAllocErr(allocator) void
where
    .A: Type = std.mem.DefaultAllocator,
    requires A :- std.mem.Allocator,
    quote .allocator: lift *A = std.mem.DefaultAllocator.default,
{
    return buf.push(byte);
}

-- 3. 通用 NormalForm 头不展开：Identity<T> 与 T 保持不同类型身份
pure comptime fn Identity<T: Type> -> Type {
    return T;
}
```

而在 `ComptimeVm v2` 中，comptime 方法的可变接收者必须通过 `ComptimeSlots` 值引用（`IMM_SLOT_REF`）原地修改，绝不允许退化为 comptime 指针语法或按值复制：

```flurry
-- 合法：comptime 方法使用值引用语义的 self（由 ComptimeVm v2 的 ComptimeSlots 支持）
struct Counter {
    value: u64,
}

comptime impl Counter {
    comptime fn bump(self, delta: u64) -> void {
        self.value = self.value + delta;
    }
}

-- 非法（必须拒绝）：comptime 上下文不存在指针类型与 *self / .ref / .* 操作
-- comptime fn bad_bump(*self) -> void { ... }
```

---

## 六、Harness 与多代理并发实施纪律（防 OOM 与缓存失效）

大型 Rust 编译器重构中，裸调用构建工具与多工作树并发编译极易引发目标目录锁死、缓存全量失效与宿主机 OOM。所有参与 FCU 实施的开发者与代理必须严格执行 `AGENTS.md` 构建与测试规范：

1. **严禁裸 `cargo`**：所有 Rust 构建与测试一律走 `python3 -B development/cargo.py` 或 `python3 -B development/check.py --timeout 900 -- ...`（强制持有 `/tmp/luna-dev-002/cargo-maintenance.lock` 与 90% 内存熔断监控）。裸跑 `cargo build` / `cargo test` 会绕过内存熔断并破坏锁协调。
2. **禁止多 worktree 并发或高频交替构建**：实现波次中，同一时刻仅允许 **1 个** 代理/主工作区运行 `development/cargo.py`（由 `@coordinator` 串行排期），避免交替触发 `source root changed` 重建 `/tmp/luna-dev-002/target`；在独立新 crate 阶段可采用同一工作区严格分目录并行编码 + 协调者统一构建验收。如需隔离互斥写入，临时 worktree 必须创建于 `/home/fin/luna/tmp/<name>`，严禁置于易失性 `/tmp/`。
3. **迭代期禁 `--release`**：日常开发与回归只用默认 dev/test profile 与精确 `-p <crate>` / `--test <name>`；仅在全链路贯通后跑一次 `--release` 做 20x 性能与峰值 RSS 验收。

---

## 七、终态直达并行实施波次（无妥协中间态）

整个迁移按六个纵向可验证波次直达终态。每一波交付的 crate 与 pass 均直接按最终布局与接口编写，不编写“先适配旧 `nir::Package` 再二次重写”的过渡壳；每波在目标验收标准全部通过后独立提交。

| 波次 | 并行分工（严格无文件冲突） | 验收标准 |
|---|---|---|
| **Wave 2: 核心底座三 Crate** | ① `impl-pool`：`compiler/semantic_pool`（`TermId` / `PoolLocal` / `Shard` / 62 变体 / `TypeRef` / `OpenInstanceKey` / `Layout` / `TypeId`）<br>② `impl-body-ir`：`compiler/body_ir`（扁平 SoA `BodyIr` / 166 Op / 20 Pat / `CompactMatchPlan` / `BodyIrDisplay`）<br>③ `impl-fcu`：`compiler/fcu`（`Fcu` / `PerThread` / `AnalUnit` / `UnitSlot` / `WaitGraph` / `DepGraph` / `DenseDeclTable` / `FrozenImplIndex` / `FnVerificationSummary` / `.flimg` 零拷贝读写） | 三 crate 完整单测（含并发压力测试、环检测测试、`.flimg` mmap 往返测试、`TypeRef` 洞替换测试）全部通过 |
| **Wave 3: 求解器与直连 Comptime VM** | ① `impl-ptc-tyres`：重构 `compiler/ptc` 与 `compiler/type_resolution` 直连 `semantic_pool` + `fcu`（`InferenceArena<'bump>` + `FrozenImplIndex`）<br>② `impl-comptime-vm`：实现 `compiler/comptime_vm`（Tier-0 `BodyIr` + Tier-1 字节码 + `ComptimeSlots` 无指针值引用 + `MemoizedCall` + 反射/类型合成/CMTT） | `ptc`、`type_resolution`、`comptime_vm` 全部单元测试与语义反例通过 |
| **Wave 4: `UnitElab` 与 `FnVerify` 重构** | ① `impl-elab`：按 `02` 重构 `compiler/elaboration` 为 `UnitElab<'pt>` + `LocalUndoLog` + `PerThread::ensure_*`，彻底删除 `Checker`/`parallel.rs`/`world_cache.rs`/`incremental.rs`/`required.rs`<br>② `impl-verify`：按 `04` 重构 `compiler/program_verification` + `verification_core` 为按需 `FnVerify` + 私有 Tarjan SCC 产出 `FnVerificationSummary` | `elaboration` 与 `program_verification` 接通 6 内置包 sysroot，单线程与多线程诊断/摘要比特一致 |
| **Wave 5A–5C: `IirUnit`、直连 LLVM-C CGU 与 `.flimg` 接线** | ① `impl-iir-mat`：重构 `compiler/materialization` + `compiler/iir` 为 `MonoKey -> IirUnit`（删除 `iir::Package`）<br>② `impl-llvm-cgu`：直连 LLVM-C 并行 CGU/ThinLTO 与 `.flobj` 缓存<br>③ `impl-flimg`：4KB 页对齐零拷贝 `.flimg` 持久化与 `luna check` 流式 `BodyIr` 释放接线 | FCU `check` / `build` / `test` 全链路与 `.flimg` 往返测试通过 |
| **Wave 5D: `ComptimeVm v2`（64-bit `ComptimeVal` + 可回收 `ComptimeArena` + 32-bit `ComptimeBc` + 零 LLVM W^X OSR JIT）** | ① `value` & `arena`：64-bit `ComptimeVal`（`0b000` `ArenaHandle` / `0b001` 15 种子标签 Immediate / `0b010..=0b111` `RotatedF64` + JIT ABI `const` 断言）与求值局部可回收 `ComptimeArena`（`BigInt` limb 复用池、`max_arena_bytes`/`max_steps`/`max_call_depth` 护栏、边界驻留 `freeze_to_term` + O(1) `reset()`）<br>② `bytecode` & `cont`：`NSBC` 风格定宽 32-bit `ComptimeBc`（R/A/J/C/E 格式、32 虚拟 GP 寄存器、100% `BodyIr` 含 `CompactMatchPlan`/循环/闭包/`SlotRef`/`HostObserve`/`Safepoint` 全覆盖，零 `EVAL_EXPR_NODE` 回退）与完整 `SuspendedVmFrame` 挂起/恢复<br>③ `jit`：零 LLVM 轻量 POSIX/Windows W^X `x86_64` Baseline + Loop-OSR JIT（每 `Fcu` 有界 16 MiB `CodeCache`、阈值 `64` Baseline+OSR / `512` 拆箱 GP+XMM、硬件 `JO` 溢出检查、内联 `Safepoint` 与精确 `JitExit` 退回 Tier 1；非 `x86_64` 目标干净运行 Tier 0 + Tier 1） | 零 `SemanticPool` 循环污染单测、`max_arena_bytes`/`max_steps` 熔断测试、Normalization Continuation 挂起恢复测试、以及全语料 **`Tier0 == Tier1 == Tier2(Baseline) == Tier2(OSR)`** 比特等价矩阵全部通过 |
| **Wave 6: CLI 终态切换、彻底删除 `nir::Package` 与 `--release` 20x 性能硬验收** | ① `luna` CLI 全面切至 FCU 主链路；全仓彻底删除 `compiler/nir` 与旧 `comptime_{executor,compiler,interpretor}`（零兼容壳）<br>② 实测 `complex/flurry` 冷/热 `luna check`、`--release` build、`json_kit` / `soa_kit` 全量回归与 `perf` 热点消除，核对 20x 目标与 RSS 红线 | 全量编译器回归 + 6 内置包 + `json_kit` + `soa_kit` 全通过；冷 `luna check <= 1.1s / <= 500 MiB`，脏叶 `<= 150 ms`，`threads=1` vs `threads=16` 零偏差 |

### 7.1 波次交接与验收门禁要点

- **Wave 2 → Wave 3 门禁**：`semantic_pool`、`body_ir`、`fcu` 必须冻结所有公开句柄布局（`size_of` / `align_of` 编译期断言）与 `.flimg` 字节序格式，避免后续波次反复改动共享句柄 ABI。
- **Wave 3 → Wave 4 门禁**：`fcu_ptc`、`fcu_tyres` 与 `comptime_vm` 必须先在独立单元测试中验证零 `Term` 克隆、无 comptime 指针、以及 `InferenceArena` 的 `checkpoint`/`rollback` 语义正确性，再接入 `UnitElab`。
- **Wave 4 → Wave 5 门禁**：在接入 6 内置包 sysroot 后，必须执行 `threads = 1` 与 `threads = N` 的确定性差分测试，确认所有 `DeclId`、类型签名、诊断顺序与 `FnVerificationSummary.summary_hash` 逐字节一致。
- **Wave 5 → Wave 6 门禁**：在删除 `compiler/nir` 与旧 `comptime_*` crate 之前，确认 `luna check` / `luna build` / `luna test` 全部命令已脱离任何旧 `Package` 代码路径，并在最终 `--release` 验收中同时验证功能零回归与 20x 性能 / 16x 峰值 RSS 达标。
