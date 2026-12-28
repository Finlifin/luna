# 02 — FCU、PerThread、UnitElab 与并发查询引擎

**语言：** [English](../../../../../docs/compilation/fcu-architecture/02-fcu-and-concurrency.md) · 简体中文

> [!IMPORTANT]
> 本规范是 Flurry 编译单元（Flurry Compilation Unit，`Fcu`）彻底重构架构的核心组成部分，旨在彻底消除 `nir::Package`，并将 `luna check` 推向 **20 倍加速目标**（冷启动从 `22.51s / 8.06 GB` 降至 `<= 1.1s / <= 500 MB`，脏叶增量编辑降至 `<= 150 ms`）。
>
> **跨文档架构全集**：
> - [01-semantic-pool.md](01-semantic-pool.md)：`SemanticPool`、`TermId(u32)`、`SymId(u32)`、`DeclId(u32)`、`RuntimeEnvId(u32)`、`TypeRef { core, env }`、`InferenceTerm`
> - **02-fcu-and-concurrency.md** *（本文档）*：`Fcu`、`PerThread<'fcu>`、`UnitElab<'pt>`、`LocalUndoLog`、`AnalUnit` 单飞（single-flight）引擎、跨线程环检测、工作窃取调度器、池化 `DepGraph`，以及旧 `Checker` 全部 264 个字段的完整处置清单
> - [03-body-ir-and-comptime.md](03-body-ir-and-comptime.md)：扁平 SoA `BodyIr`、`ComptimeSlots`、直接运行在 `Fcu` + `PerThread` 之上的 `ComptimeVm`
> - [04-downstream-no-package.md](04-downstream-no-package.md)：`FnVerificationSummary`、按单元流式执行的 `FnVerify`、直接 `BodyIr -> Iir -> LLVM` CGU、`.flimg` 零拷贝 `mmap` 持久化，以及 `nir::Package` 的 100% 删除
>
> **相关上游规范交叉索引**：
> - [../elaboration.md](../elaboration.md)：双向细化、约束求解与阶段边界
> - [../candidate-solving.md](../candidate-solving.md)：候选集求解、试探回滚与不可重放编译期效应约束
> - [../incremental-architecture.md](../incremental-architecture.md)：五阶段增量漏斗、非根子模块孤儿局部性与单向上游包隔离
> - [../dod-and-parallelism.md](../dod-and-parallelism.md)：面向数据设计（DOD）、2-bit 状态位图与 `.flimg` 磁盘布局规范
> - [../runtime-dependent-types.md](../runtime-dependent-types.md)：运行时依赖类型、带洞核心与环境区分规则
> - [../staging-and-freezing.md](../staging-and-freezing.md)：多阶段求值与稳定冻结语义

---

## 1. 执行摘要与架构诊断

### 1.1 为什么 `Checker` + `parallel.rs` 无法达成 20 倍加速目标

对 `complex/flurry` 基准执行 `luna check` 的性能剖析（耗时 `22.51s`，峰值常驻内存 `8.06 GB` RSS），结合对 `compiler/elaboration/src/program.rs`（`struct Checker`，第 5495–5794 行）、`parallel.rs`（3,638 行）、`world_cache.rs`（2,755 行）、`incremental.rs`（3,504 行）以及 `checking_attempts.rs`（1,542 行）的白盒审计，揭示了四个深层结构性根因。这四个根因彼此耦合，无法通过局部微优化或继续叠加缓存层解决：

1. **264 字段巨石型可变 `Checker`**：
   - 全局声明目录（40 多个 `BTreeMap<OwnerId, _>`）、惰性缓存、环检测集合（12 个以上 `active_*` 集合）、线程共享备忘录、单函数词法局部绑定、活动候选试探回滚日志以及瞬态模态布尔标志，全部混装在同一个 `&mut Checker<'a, 'h>` 结构体中。
   - **所有权与局部性灾难**：由于全局只读语义与局部瞬态可变状态共享同一可变借用，Rust 借用检查器无法允许任何两个工作线程直接并发访问同一 `Checker` 实例；同时，高频热路径（例如查询某个局部变量的写版本或某条函数签名）与极冷路径（例如诊断短名称计数或反射源码跨度）在内存中相互穿插，持续驱逐 L1/L2 缓存行。
2. **Fork / Delta / Remap / Merge 并行模型（`parallel.rs`）**：
   - 由于 `Checker` 无法跨线程共享，并行函数体检查被迫绕行一条极其昂贵的“复制—分叉—重映射—串行合并”流水线：
     - **前置预热与 `unsafe` 强行共享**：必须预先预热所有惰性 `OnceLock` 缓存，并急切物化 `hir::Package::lazy_bodies`（被迫引入 `unsafe impl Sync for SyncHirPackage`）；
     - **按工作线程分叉克隆**：通过 `CowArc` / `TrackedMap::fork_shared` 为每个工作线程构造一份 `Checker` 副本，触发写时复制风暴；
     - **工作线程局部 ID 冲突**：每个工作线程各自推进局部自增计数器（`generated_functions.next`、`next_runtime_id`、`next_temporary_binding`、`definition_identities`、`expansion_sources`），产生跨线程冲突的临时标识；
     - **30 字段增量捕获与 1,100 行树重写合并**：每个任务结束时必须捕获包含 30 个字段的 `WorkerDelta`，回滚所有工作线程本地表，然后在主线程上串行运行长达 1,100 行的 `IdRemapper` 语法树/语义树重写器，把各工作线程增量逐一重编号并合并回主状态（Amdahl 定律的致命串行瓶颈）；
     - **全局世界变异回退**：一旦任一函数体触发 `mutated_global_world`（例如编译期 `BuildStruct`、`PublishLocalDef` 或延迟 `impl` 发布），整个并行结果作废并回退到单线程重新细化。
3. **全量世界 HIR 与 NIR 合并**：
   - 将上游 sysroot（`builtin`、`meta`、`build`、`attrs`、`std`、`verification`）和所有工作区包合并成单个庞大的 `hir::Package<'h>`，随后又在细化与验证阶段组装成单个全量 `nir::Package`，迫使编译器哪怕仅编辑了一个叶函数的一行代码，也必须承担 `O(|world|)` 的内存分配、克隆与指针追踪开销。
   - 更严重的是，下游分析与清理检查（如 19 次 `cleanup_scratch_package` 克隆）围绕整包 `nir::Package` 运转，把瞬时函数体 IR 的内存占用放大到近 `1.9 GB`。
4. **全局回滚脚手架（`checking_attempts.rs`）**：
   - Flurry 的双向类型推断、重载选择、强制转换与候选集试探（`Probe`、`RetainCode`）需要频繁进行试探性细化。旧架构中，这些试探直接修改包级全局映射（`match_plans`、`*_pattern_infos`、`warned_*`、`generated_functions`、`safety_contracts`），因此不得不在全局状态外层包裹 `UndoMatchPlans`、`UndoBTreeMap`、`UndoBTreeSet` 与 `UndoHashSet` 等多层撤销包装器。
   - 每一次细微的试探都伴随全局容器的写时复制检查或撤销日志分配，既破坏并发安全，又让单函数试探开销随全包规模膨胀。

下表总结了上述四类结构性瓶颈在旧架构中的耦合放大链：

| 根因维度 | 旧架构直接开销 | 二阶放大效应 | 单靠局部优化为何失效 |
|---|---|---|---|
| 264 字段巨石型 `Checker` | 单一 `&mut` 锁死并发；热/冷字段混排 | 无法零拷贝共享任何声明表；40+ 棵 `BTreeMap` 指针追逐 | 拆个别字段为 `Arc` 仍保留 `CowArc` 复制与跨表同步 |
| Fork / Delta / Remap / Merge | 16 核同时持有 16 份分叉表；主线程串行 `IdRemapper` | `mutated_global_world` 导致多核回退单核；`threads=1` 与 `threads=N` 行为分叉 | 重映射逻辑随新语言特性（开放函数、CMTT、局部定义）指数膨胀 |
| 全量 HIR / NIR 合并 | `8.06 GB` RSS 峰值；每次运行全量物化上游包 | 增量冷启动仍须反序列化/水化 `FLUB` v5 全局世界 | 只要下游仍消费完整 `nir::Package`，无法实现流式释放 |
| 全局试探回滚 | `Undo*` 包装 7 层全局状态；候选失败后回滚全局表 | 禁止在并行任务内安全共享 `OpenInstance` 与诊断警告 | 只要试探触及全局容器，就必须加锁或分叉克隆 |

#### 旧并行流水线在 8–16 核下的扩展性塌陷剖析

在旧版 `parallel.rs` 架构下，单次并行函数体检查实际上经历了五段强耦合阶段：
1. **阶段 P1（全量前置物化与预热）**：主线程必须单核扫遍整个 `hir::Package` 强制解开 `lazy_bodies`，并把所有 `OnceLock` 缓存（包括全量 `declaration_paths`、`early_inherent_index` 等）全部填满，造成高昂的串行前缀延迟。
2. **阶段 P2（N 份分叉克隆与 `CowArc` 写时复制风暴）**：启动 `N` 个工作线程时，每个线程执行 `fork_for_worker()` 克隆 264 字段骨架与 `TrackedMap` 快照。一旦工作线程向任意 `CowArc<BTreeMap<...>>` 写入一个新条目，底层的整棵 B 树根节点及路径节点就会触发深拷贝，16 个线程并发写时迅速耗尽内存带宽并把峰值 RSS 推高至 `8.06 GB`。
3. **阶段 P3（开放特化重复计算与跨线程漂移）**：由于不同工作线程对 `Vec.push` / `String.append` 等带 `quote .allocator` 参数的开放方法看到彼此隔离的 `RuntimeId`，`SharedOpenCache` 的命中率只有 **~2%**，大量工作线程重复细化同一开放函数体并产出互相冲突的 `DeclarationId`。
4. **阶段 P4（主线程串行 `IdRemapper` 归并瓶颈）**：所有工作线程产出的 30 字段 `WorkerDelta` 必须排队返回主线程，由 1,100 行的 `IdRemapper` 逐 AST/NIR 节点递归改写局部 ID、临时变量偏移（`temp_shift`）、展开出处偏移（`exp_shift`）和运行时源偏移（`rt_remap`）。随着核心数从 4 核增至 16 核，主线程串行归并占比迅速逼近总耗时的 40% 以上。
5. **阶段 P5（`mutated_global_world` 全局回退）**：只要某一个函数体触发了 `BuildStruct`、`BuildEnum`、`PublishLocalDef` 或局部生成 `impl`，该任务就会在归并前被打上 `mutated_global_world` 标记，整个批次的并行努力部分作废并退回主线程单核重算。

正是这五段耦合开销决定了：在保留 `Checker` + `parallel.rs` 骨架的前提下，无论如何调优线程池或给个别映射加 `RwLock`，都不可能把 `22.51s / 8.06 GB` 压低到 `<= 1.1s / <= 500 MB`。唯一的工程出路是按所有权与生命周期彻底拆层。

---

### 1.2 三层 `Fcu` 设计（适配 Flurry 的 Zig `Zcu` / `PerThread` / `Sema` 模型）

我们以三个所有权严格隔离的层次彻底取代 `Checker`。该分层架构以 Zig 编译器的 `Zcu.zig` / `Zcu/PerThread.zig` / 栈局部 `Sema.zig` 为蓝本，并针对 Flurry 的双向细化、试探性候选求解（[../candidate-solving.md](../candidate-solving.md)）、运行时依赖类型（[../runtime-dependent-types.md](../runtime-dependent-types.md)）、开放函数（`open fn`）、多阶段元编程（CMTT）以及代数效应进行了全面扩展：

```text
┌──────────────────────────────────────────────────────────────────────────────┐
│ LAYER 1: Fcu (Flurry Compilation Unit)  — 1 per compilation/session, Sync    │
│  • SemanticPool      (sharded lock-free-read Type/Val/Sym interner)          │
│  • HirStore          (package/file-scoped immutable FileHir / mmap .flimg)   │
│  • DenseDeclTable    (dense DeclId(u32) SoA slabs, zero BTreeMap<OwnerId,_>) │
│  • FrozenImplIndex   (SwissTable (TraitId, Head) + BlanketList + Inherent)   │
│  • OpenInstanceTable (content-addressed Hole-canonical OpenInstanceId(u32))  │
│  • ComptimeMemoTable (sharded pure comptime & alias memoization)             │
│  • UnitTable         (atomic single-flight AnalUnit slots + WaitGraph)       │
│  • DepGraph          (pooled 16B DepEntry + 2-bit bitmap + PO refcounts)     │
│  • DiagnosticStore   (per-AnalUnit errors/warnings, sorted at report time)   │
└───────────────────────────────┬──────────────────────────────────────────────┘
                                │ &'fcu Fcu (ZERO cloning!)
┌───────────────────────────────▼──────────────────────────────────────────────┐
│ LAYER 2: PerThread<'fcu>  — 1 per worker thread (~64B, stack/register-sized) │
│  • fcu: &'fcu Fcu                                                            │
│  • tid: ThreadId (dense u16, 0..N-1)                                         │
│  • active_unit: AnalUnit (current DepGraph depender & WaitGraph owner)       │
│  • scratch: &'fcu ThreadScratch (reusable bump slabs + chase-lev deque)      │
│  • ensure_*(target) -> automatic single-flight + DepGraph edge recording     │
└───────────────────────────────┬──────────────────────────────────────────────┘
                                │ &'pt mut PerThread<'fcu>
┌───────────────────────────────▼──────────────────────────────────────────────┐
│ LAYER 3: UnitElab<'pt>  — stack-allocated per AnalUnit, dropped immediately  │
│  • bump: BumpSlabLease     (reset cursor to 0 on drop — zero drop_glue!)     │
│  • inf: InferenceArena     (MetaId unification vars — NEVER enter Fcu!)      │
│  • locals: Vec<LocalSlot>  (dense per-body local table, zero BTreeMap)       │
│  • ptc: LocalPtcStack      (lexical premises layered on Fcu::declared_theory)│
│  • slots: ComptimeSlots    (indexed mutable cells — NO comptime pointers!)   │
│  • undo: LocalUndoLog      (O(1) speculative probe rollback — 100% local!)   │
│  • body_builder: BodyIrBuilder (emits flat SoA BodyIr on unit commit)        │
│  • observed_deps: FxHashSet<Dependee> (flushed to DepGraph once on finish)   │
└──────────────────────────────────────────────────────────────────────────────┘
```

#### 三层所有权边界矩阵

为了确保开发与演进期间绝不重新退化回“跨层混装状态”，三层之间的权限边界由下表刚性约束：

| 架构层次 | 实例数量与生命周期 | 并发特性 | 内存分配策略 | 允许的写操作 | 试探回滚范围 |
|---|---|---|---|---|---|
| **Layer 1: `Fcu`** | 每次编译/会话 1 个；贯穿增量轮次 | 严格 `Send + Sync`（零 `unsafe impl Sync` 绕过） | 分片块式 Slab、`mmap` 只读段、16B 池化槽 | **仅单调、定稿发布**：写一次 `OnceSlot`、内容寻址驻留、单飞状态跃迁 | **从不回滚**（只接纳已定稿的纯/单调事实） |
| **Layer 2: `PerThread<'fcu>`** | 每个工作线程 1 个；64 字节常驻栈/寄存器 | 非 `Sync`，线程亲和（`tid: 0..N-1`） | 仅指向 `ThreadScratch` 的可复用 `BumpArena` 栈与 Chase-Lev 队列 | 更新 `active_unit`、`dep_sink`、线程私有统计与 `Bump` 租借 | 仅在 `steal_depth` 嵌套或恢复 `active_unit` 时栈式还原 |
| **Layer 3: `UnitElab<'pt>`** | 每个正在执行的 `AnalUnit` 1 个；退出即销毁 | 完全线程私有，无共享引用 | 从 `ThreadScratch` 租借 `BumpSlabLease`，Drop 时游标归零 | 任意局部词法状态、推断变量、`ComptimeSlots`、待发射 `BodyIr` | **100% 局部 `LocalUndoLog` O(delta) 回滚** |

#### 四条核心架构不变量

1. **不变量 1 — 零 `nir::Package`**：
   - `Fcu` + `DenseDeclTable` + 按单元存储的 `BodyIr` + `FnVerificationSummary` 直接驱动 `ComptimeVm`、`FnVerify`、`materialization`、`iir` 和 LLVM 代码生成单元（CGU）。
   - 整条编译链路中不再构造、复制或持有任何聚合全包声明与函数体的 `nir::Package` 对象。
2. **不变量 2 — 零全局试探性可变状态**：
   - 一切试探性求值（`Probe`、`RetainCode`、可选分支试探、重载/Trait 候选试探）只能修改 `UnitElab<'pt>` 内部状态，并通过 `LocalUndoLog` 瞬时回滚。
   - 全局 `Fcu` 表只接收单调、已定稿、内容寻址或受单飞槽位保护的发布结果。试探期间触发的跨单元查询（例如 `pt.ensure_decl_sig(callee)`）只会把纯且不可变的全局事实落盘到 `Fcu`，即便外层试探回滚也绝不污染全局状态。
3. **不变量 3 — 零分歧（`threads=1` == `threads=N`）**：
   - 单线程运行与多线程运行执行**完全相同的代码路径**：零 `if parallel` 分支、零 `fork_for_worker`、零 `IdRemapper`、零 `merge_delta_into_main`。
   - `threads=1` 仅仅是 `WorkStealingPool` 只有一个工作线程（`tid = 0`）的特例，因此单线程测试即可验证与 16 核完全一致的状态机逻辑与确定性输出。
4. **不变量 4 — 严格遵守 `AGENTS.md` 语言语义边界**：
   - **无 `Option` / `Result` 标准库类型**：可选值与错误限定类型遵循语言原生 `?T` 与 `!E T` 语义和 ABI，绝不在内置库或编译器内部接口中强加同名枚举。
   - **无编译期指针**：编译期方法（`pure comptime` / `comptime`）的 `self` 采用值引用语义，由 `UnitElab::comptime_slots` 索引化可变单元承载，绝不暴露 comptime 指针类型或 `*self` 操作。
   - **拒绝为 `Tuple` 或 `meta.List<Type>` 设特判**：`NormalForm` 保持完全通用且头不展开（`Identity<T>` 不会因函数体返回 `T` 就与 `T` 相等），参数绑定与类型身份遵循通用编译期值规则。
   - **共享 `TermId` 核心不等于完整类型相等**：运行时依赖类型始终通过 `TypeRef { core: TermId, env: RuntimeEnvId }` 传递；即便两个类型共享同一个带洞 `core`，只要其 `env` 不同，类型就不相等。
   - **六大内置包的 builtin 类型 `impl` 豁免**：`builtin`、`meta`、`build`、`attrs`、`std`、`verification` 六个内置包保留对编译器 builtin 类型的 `impl` 豁免权，通过 `Fcu::protocols.builtin_implementation_packages` 统一判定。
   - **模块局部性与单向依赖隔离**：匿名 `impl` / `derive` / `open fn` 受限于非根子模块局部性；命名 `impl:name` / `derive:name` 存放在 `ModuleTree::export_slot` 中按需显式激活；禁止 `pub use .*` 破坏点对点导出槽；上游包保持单向只读隔离（见 [../incremental-architecture.md](../incremental-architecture.md)）。

#### Flurry 语义边界如何直接驱动三层设计（示例）

以下合法 Flurry 代码同时展示了运行时依赖分配器、`!DecideAllocErr(allocator) T`、编译期值引用 `self` 与命名 `impl:name` 视角，直观说明为何 `Fcu` 必须具备 Hole 规范化、`ComptimeSlots` 与 `ExportSlot` 分离设计：

```flurry
use std.prelude.*;

-- 1. 运行时依赖分配器参数 + 默认分配器零 AllocErr 范式
--    两个不同分配器实例调用 push 时，OpenInstanceTable 将其 RuntimeId 规范化为 Hole(0)
--    从而共享同一个 OpenInstanceId，同时调用点 TypeRef { core, env } 保持严格类型区分。
struct Buffer where
    T,
    .A: Type = std.mem.DefaultAllocator,
    requires A :- std.mem.Allocator,
    quote .allocator: lift *A = std.mem.DefaultAllocator.default,
{
    len: usize,
    cap: usize,
}

impl Buffer<T, .A = A, .allocator = allocator> where
    T,
    A: Type,
    requires A :- std.mem.Allocator,
    quote allocator: lift *A,
{
    pub fn reserve(*self, extra: usize) -> !std.mem.DecideAllocErr(allocator) void {
        -- 内部可能产生 !std.mem.AllocErr void，由 deliver_alloc 统一交付
        if extra == 0 {
            return;
        }
        let _ = self;
    }
}

-- 2. 编译期值引用：comptime 方法不使用指针 *self，直接通过 UnitElab.comptime_slots 原地更新
struct Counter {
    ticks: u32,
}

comptime impl Counter {
    pub comptime fn bump(self) -> u32 {
        self.ticks = self.ticks + 1;
        return self.ticks;
    }
}

-- 3. 命名 impl:name 绝不进入 FrozenImplIndex，仅登记在 ModuleTree.export_slot 中
trait Tag {
    fn tag_id(self) -> u32;
}

impl:custom_tag Tag for u32 {
    fn tag_id(self) -> u32 {
        self + 100
    }
}
```

上例清晰对应 `Fcu` 的三个关键机制：
- `Buffer.reserve` 的不同 `allocator` 调用点不会在 `OpenInstanceTable` 中爆炸复制，也不会混淆不同分配器实例的 `TypeRef`；
- `Counter.bump` 在 `UnitElab::comptime_slots` 上以索引化可变槽执行，不需要任何跨线程共享指针；
- `impl:custom_tag` 不会污染全局 `FrozenImplIndex` 桶，仅在作用域内显式挂载至 `UnitElab::local_defs.mounted_named_impls` 时生效。

#### 两相协议 Trait 与代数效应在三层架构中的落点

Flurry 的另外两项标志性语言特性——**单 Trait 两相协议**（`^attrs.comptime_phase` + `impl` / `comptime impl`）与**代数效应**（`effect`、`^attrs.effects.direct_passing`、`expr# { ... }`）——同样直接映射进三层架构，零特判：

```flurry
-- 4. 两相协议 Trait：成员阶段（Runtime / Comptime / Both）以 2-bit 存在 DeclMeta.flags，
--    ImplHeaderData.impl_phase 区分 `impl` 与 `comptime impl`，单桶按上下文阶段选择。
trait FoldStep where T {
    fn step(*self, acc: T) -> T;

    ^attrs.comptime_phase
    comptime fn step_ct(self, acc: T) -> T;
}

-- 5. 代数效应与直接传递：DIRECT_PASSING_EFFECT 存于 DeclMeta.flags，
--    处理器的活跃操作集与 resume 期望类型完全收拢于 UnitElab.effects 栈中。
^attrs.effects.direct_passing
effect emit_token(code: u32) -> bool;

fn produce_pair() -> #emit_token u32 {
    let keep = emit_token(10)#;
    if keep {
        let _ = emit_token(20)#;
        return 2;
    }
    1
}

fn consume_pair() -> u32 {
    var total: u32 = 0;
    let count = produce_pair()# {
        emit_token(code) => {
            total = total + code;
            resume code < 15;
        },
    };
    total + count
}
```

在 `Fcu` 中：
- `FoldStep` 的成员阶段标志直接编码在 `DenseDeclTable::meta[member_decl].flags` 的 2 位域中，查询单次命中热缓存行；
- `emit_token` 的 `DIRECT_PASSING_EFFECT` 标志同样存放在 1 位 `DeclMeta::flags` 中，而 `consume_pair` 细化处理器块期间的活跃效应操作栈与 `resume` 类型约束 100% 局限于 `UnitElab::effects`，试探回滚时通过 `UndoOp::RestoreEffect` 瞬时恢复，绝不泄露到其他并发任务。

---

## 2. 三层运行时架构

### 2.1 核心句柄类型与跨文档对齐

贯穿 `01`–`04` 四篇规范的所有核心句柄均为 32 位或 64 位 `Copy` 整数，零堆间接寻址、零引用计数原子开销、天然支持数组直接索引与寄存器传参：

```rust
/// 拓扑构建序中的稠密包索引（0..num_packages）。
/// 上游不可变 `.flimg` 包占据固定前缀 `0..upstream_pkg_count`。
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
#[repr(transparent)]
pub struct PackageId(pub u16);

/// 编译单元内的稠密文件索引（0..num_files）。
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
#[repr(transparent)]
pub struct FileId(pub u32);

/// 编译单元模块树中的稠密模块索引。
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
#[repr(transparent)]
pub struct ModuleId(pub u32);

/// 贯穿整个 Fcu 的稠密声明句柄。
/// 内存位布局：指向 `DenseDeclTable` 的稠密 u32 索引（`0..decl_count`）。
/// 磁盘 `.flimg` 位布局：`1-bit Local/Import + 31-bit index`（遵循 `dod-and-parallelism.md`）。
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
#[repr(transparent)]
pub struct DeclId(pub u32);

/// 内容寻址、规范化的开放函数特化实例句柄。
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
#[repr(transparent)]
pub struct OpenInstanceId(pub u32);

/// 稠密工作线程索引（`0..num_threads`，`0` 为主线程）。
/// 可压缩进 7 位（最多支持 128 个工作线程），以便原子打包进 `UnitState`。
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
#[repr(transparent)]
pub struct ThreadId(pub u16);

/// `DiagnosticStore` 中的稠密诊断条目句柄。
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
#[repr(transparent)]
pub struct DiagId(pub u32);

/// 单个 `UnitElab` / `BodyIr` 内部的稠密局部变量槽索引（0..num_locals）。
/// 取代包级 `n::LocalId { owner, index }` 与全局 `next_temporary_binding`。
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
#[repr(transparent)]
pub struct LocalIdx(pub u32);

// 从 01-semantic-pool.md 引入：
//   pub struct TermId(pub u32);
//   pub struct SymId(pub u32);
//   pub struct RuntimeEnvId(pub u32);
//   pub struct ExtraSlice { pub start: u32, pub len: u32 } // （在 03 中亦称 SliceId）
//   pub struct TypeRef { pub core: TermId, pub env: RuntimeEnvId }
//
// 从 03-body-ir-and-comptime.md 引入：
//   pub struct BodyIr { ... }
//   pub struct BodyIrRef(pub u32); // 由 BodyIrStore / BodyIrBudget 管理的池化句柄
//   pub struct ComptimeSlots { ... }
//   pub struct ComptimeBytecode { ... }
//
// 从 04-downstream-no-package.md 引入：
//   pub enum VerifyKey { Decl(DeclId), Instance(OpenInstanceId), DropGlue(TermId) }
//   pub struct FnVerificationSummary { ... } // 80B Pod 头部 + Fcu::summary_extra 中的 ExtraSlices
```

#### 句柄位宽、上限与跨文档边界对照

| 句柄类型 | 大小 | 逻辑上限 | 所有者 / 索引目标 | 跨会话/跨线程稳定性约束 |
|---|---:|---:|---|---|
| `PackageId` | 2B | 65,535 包 | `Fcu::packages` | 按拓扑排序固定分配；上游 `.flimg` 占前缀 `0..upstream_pkg_count` |
| `FileId` | 4B | 2³² - 1 文件 | `Fcu::hir.files` | 按 `(PackageId, 排序后的相对文件路径)` 确定性分配 |
| `ModuleId` | 4B | 2³² - 1 模块 | `Fcu::modules` | 按模块树前序确定性分配 |
| `DeclId` | 4B | 2³¹ - 1 声明（磁盘高位留作标志） | `Fcu::decls` | 源码静态声明在并行前预分配；动态合成声明按 `(parent_anal_unit, site_seq)` 或纯内容哈希确定性驻留 |
| `OpenInstanceId` | 4B | 2³² - 1 实例 | `Fcu::open_instances` | 由 Hole 规范化 `OpenInstanceKey` 内容寻址，同一键全局唯一 |
| `ThreadId` | 2B（打包占 7 bit） | 128 线程（`0..127`） | `Fcu::thread_scratches`、`WaitGraph` | 线程生命周期内恒定；`0` 永远代表主线程 |
| `DiagId` | 4B | 2³² - 1 条诊断 | `Fcu::diags` | 仅作内部定位句柄；最终报告按 `(FileId, span, severity, AnalUnit, msg)` 确定性排序 |
| `LocalIdx` | 4B | 单函数内 2³² - 1 局部槽 | `UnitElab::locals` / `BodyIr` | 严格限于当前 `AnalUnit`，每个单元独立从 `0` 开始编号 |

> [!NOTE]
> **内存 `DeclId` 与 `.flimg` 磁盘 `DeclId` 的映射边界**：
> 在单个 `.flimg` 归档文件内部，声明引用采用 `1-bit Local/Import + 31-bit index`（见 [../dod-and-parallelism.md](../dod-and-parallelism.md)），这样磁盘文件无需知晓下游加载时的全局包偏移。当 `Fcu` 以 `mmap` 方式挂载上游 `.flimg` 包时，该包获得一段连续的全局内存 `DeclId` 区间 `[base, base + local_decl_count)`，其外部导入表只建立一张轻量 `import_remap: Box<[DeclId]>` 切片，内存态所有运行期结构体统一持有稠密全局 `DeclId(u32)`，彻底消除运行期分支解码成本。

#### 零开销空哨兵（Null-Sentinel / Niche）打包纪律

为了确保 `DeclMeta`、`LocalSlot`、`DepEntry` 与 `UnitSlot` 严格对齐 64 字节缓存行而不被 Rust `Option<u32>` 的 4 字节判别标签膨胀成 8 字节，整个 `Fcu` 代码库统一执行**高位/全一空哨兵纪律**：

- **统一哨兵值 `u32::MAX`**：`DeclId::NONE`、`LocalIdx::NONE`、`DepEntryIdx::NONE`、`BodyIrRef::NONE`、`UnitSlotIdx::NONE` 一律保留 `u32::MAX`（或包装为 `NonMaxU32` 以便 `Option<DeclId>` 由编译器零开销优化为 4 字节）。
- **数组越界防御与单指令判空**：所有有效索引严格落在 `0..u32::MAX`（且对 `DeclId` 与 CSR `edges` 索引进一步限制在 `0..0x7FFF_FFFF` 留出最高位给磁盘标志与单边内联位）；在热循环中，判空就是一条 `cmp reg, -1` 寄存器指令，既节省 25%–50% 的结构体内存占用，又消除了对齐填充空洞。
- **禁止跨句柄隐式转换**：所有句柄均采用 `#[repr(transparent)]` 独立新类型封装，禁止裸 `u32` 在函数签名间裸奔，在编译期彻底杜绝把 `FileId` 误传给 `ModuleId` 或把 `LocalIdx` 误当成 `DeclId` 索引 `DenseDeclTable` 的低级缺陷。

---

### 2.2 第一层：`Fcu`（Flurry Compilation Unit）

`Fcu` 是整个编译会话中唯一的长生命周期编译数据库。它在类型系统层面严格满足 `Send + Sync`，包含**零个 `unsafe impl Sync` 绕过补丁**：

```rust
pub struct Fcu {
    // ── 不可变配置与元数据 ───────────────────────────────────────────────────
    pub target: Option<TargetData>,
    pub protocols: Protocols,                   // 语言项 DeclId、宿主内建函数、构建模式、6 个内置包豁免集
    pub packages: Vec<PackageEntry>,            // 按 PackageId 索引；元数据、上游只读标志、.flimg mmap 视图
    pub modules: ModuleTree,                    // 稠密 ModuleId -> parent、is_pkg_root、pkg、导出 SwissTable
    pub build_config: BuildConfigTracker,       // 每个 PackageId 读取过的 `build.*` 键并发集合

    // ── 按文件 / 按包组织的 HIR 存储（彻底消除全量世界 hir::Package 合并！）──
    pub hir: HirStore,

    // ── 分片无锁读语义驻留池（01-semantic-pool.md）───────────────────────────
    pub pool: SemanticPool,

    // ── 稠密声明目录（取代 40+ 个 BTreeMap<OwnerId, _>）────────────────────────
    pub decls: DenseDeclTable,

    // ── 冻结及按需填充的 Trait / 固有方法解析索引 ──────────────────────────────
    pub impl_index: FrozenImplIndex,            // 按 Trait 组织的头部索引 SwissTable + BlanketList
    pub inherent_index: FrozenInherentIndex,    // 按 (TypeHead, SymId) 组织的头部索引 SwissTable

    // ── 内容寻址特化表与编译期备忘录 ─────────────────────────────────────────
    pub open_instances: OpenInstanceTable,      // 规范化 Hole 归一的 OpenInstanceId(u32)
    pub comptime_memo: ComptimeMemoTable,       // 纯编译期函数与类型别名应用备忘录缓存
    pub runtime_origins: GlobalRuntimeOrigins,  // 内容寻址全局 RuntimeId（&STATIC、&CONST、DefaultAllocator.default）
    pub refinements: RefinementPool,            // 分片精化谓词驻留池
    pub declared_theory: DeclaredPtcRoot,       // 冻结的基础 PTC 构造子 / NormalForm 理论（不可变根）

    // ── 并行单飞执行与增量依赖引擎 ───────────────────────────────────────────
    pub units: UnitTable,                       // 每个 AnalUnit 的原子单飞槽位
    pub wait_graph: Mutex<WaitGraph>,           // 仅在跨线程竞争慢路径触及
    pub deps: DepGraph,                         // Zig 风格池化 DepEntry + 2-bit 位图 + PO 引用计数
    pub diags: DiagnosticStore,                 // 按 AnalUnit 隔离的错误与警告存储

    // ── 流式 BodyIr 内存控制器与线程池状态 ───────────────────────────────────
    pub body_ir_store: BodyIrStore,             // 有界在途字节预算；`luna check` 中在 FnVerify 后即刻释放 BodyIr
    pub scheduler: WorkStealingPool,            // 全局 LPT 注入队列 + 每线程 Chase-Lev 双端队列
    pub thread_scratches: Box<[ThreadScratch]>, // 按 ThreadId(0..N) 索引，64 字节缓存行对齐
}
```

#### 2.2.1 `HirStore`：消除全量世界 `hir::Package` 合并

在旧实现中，`compiler/hir/src/lib.rs::Package<'hir>` 把整个 sysroot、所有上游依赖以及当前工作区合并成一棵庞大的 `hir::Package<'h>`，其中包含 `lazy_bodies: Option<Rc<LazyHirBodies<'h>>>`。因为 `Rc` 不是线程安全的，并行执行前不得不急切物化所有函数体并通过 `unsafe impl Sync for SyncHirPackage` 绕过 Rust 类型安全检查，导致高额前期内存与延迟开销。

在 `Fcu` 架构中，`HirStore` 从根本上重构了 HIR 的生命周期与粒度：

- **按文件并行降级与不可变封装**：在阶段 3–5（词法、语法、文件级 HIR 降级）期间，每个源文件独立并行地降级为自包含、不可变且天然满足 `Send + Sync` 的 **`FileHir`**（工作区文件由独立的文件级 `Bump` 区域支撑；关闭的上游包则直接由零拷贝 `.flimg` `mmap` 切片支撑）。
- **O(1) 无锁直接索引**：
  - `HirStore` 持有按 `FileId(u32)` 索引的 `files: Vec<Arc<FileHir>>`。
  - 每个 `DeclId(u32)` 在 `DenseDeclTable::meta[decl_id]`（24 字节热记录）中直接存放 `(file: FileId, hir_item: u32)`。
  - 读取任何声明的 HIR 头部或函数体只需一次数组索引与指针解引用：`fcu.hir.item(decl_id)` / `fcu.hir.body(decl_id)`，零加锁、零哈希查找。
- **关闭上游包的按需零拷贝分页**：
  - 已关闭的上游包（`builtin`、`meta`、`build`、`attrs`、`std` 以及未改动的工作区上游依赖）在下游 `luna check` 期间**完全不分配任何 `FileHir` 堆区域**：其声明头与元数据直接映射到 `.flimg` 只读 `mmap` 切片（见 [04-downstream-no-package.md](04-downstream-no-package.md)）。
  - 仅当下游代码真正调用透明函数体（`comptime fn`、`inline fn`、`open fn`、泛型单态化或模板代码生成器）时，才按需分页解码对应单个项的 HIR 函数体切片；其余数千个不透明上游函数体全程停留在冷磁盘页中，连缺页中断都不触发。
- **动态生成 HIR 项的无锁追加**：
  - 由 `derive`、`BuildStruct` / `BuildEnum` / `BuildNewtype` 或 `PublishLocalDef` 生成的 HIR 项，以不可变定长块的形式追加至 `HirStore::generated_chunks: ChunkedSlab<GeneratedHirChunk>`（块内定长、仅通过原子游标追加长度）。
  - 现有读者的指针永不失效，彻底告别旧架构的 `hir::definitions::fork_package` 与 `Package::clone`。

##### `HirStore` 三源统一寻址与解析错误隔离

为了用同一套 `fcu.hir.item(decl_id)` / `fcu.hir.body(decl_id)` 接口无缝覆盖三种来源（工作区源码文件、只读 `.flimg` 上游包、运行中编译期生成块），`HirStore` 按 `FileId` 的前缀区间进行零分支开销的分派：

| `FileId` 来源类别 | 存储后端 | 内存分配特征 | 错误隔离边界 |
|---|---|---|---|
| **上游关闭包** (`0..upstream_file_count`) | `.flimg` 只读 `mmap` 切片 | 头部零拷贝映射；不透明体零缺页；透明体按 `DeclId` 按需分页解码 | 上游包在归档前已通过全套检查，永不携带语法错误 |
| **当前工作区源码文件** (`upstream..source_end`) | 每文件独立 `Arc<FileHir>`（自有 `Bump` 区域） | 阶段 3–5 多核并行构建；增量编辑仅替换被修改文件的 `Arc<FileHir>` | 单文件词法/语法错误仅标记该文件对应受损项的 `HirError` 节点，绝不阻断同包其他文件并行构建与细化 |
| **编译期动态生成项** (`FileId::GENERATED_BASE..`) | `ChunkedSlab<GeneratedHirChunk>` | 固定大小块（如 1024 项/块），原子游标追加，读路径纯无锁 | 生成块失败仅使触发它的 `AnalUnit` 进入 `Failed`，不污染已提交块 |

#### 2.2.2 `DenseDeclTable`：取代 40+ 个 `BTreeMap<OwnerId, _>`

旧 `Checker` 查询单个声明的元数据时，不得不在 40 多棵独立的 `BTreeMap<OwnerId, T>`、`BTreeMap<DeclarationId, T>`、`CowArc<BTreeMap<...>>` 与 `TrackedMap<...>` 之间反复进行 `O(log N)` 的树节点指针追逐，造成严重的 L1/L2 缓存抖动以及并行分叉期的 `CowArc` 写时复制流量。

`DenseDeclTable` 改为采用直接由 `DeclId(u32)` 索引的**分块面向结构体数组（Chunked SoA）Slab**：

```rust
/// 定长分块 Slab，保证并发无锁读者的指针永不因扩容而失效。
/// 块大小 = 4096 条目（shift = 12，mask = 0xFFF）。
/// 高 20 位 = chunk_idx，低 12 位 = 块内偏移 offset。
pub struct ChunkedOnceSlab<T> {
    chunks: [AtomicPtr<OnceSlot<T>>; MAX_CHUNKS], // 例如 256 块 = 1,048,576 个声明（头部仅占 2 KiB）
}

/// 写一次槽位，由对应 AnalUnit 的单飞所有者独占发布。
/// 已完成 `pt.ensure_*(decl)` 的读者通过 `Acquire` 即可直接无锁读取！
#[repr(C)]
pub struct OnceSlot<T> {
    state: AtomicU8, // 0 = Empty, 1 = Published
    value: UnsafeCell<MaybeUninit<T>>,
}
```

##### `ChunkedOnceSlab<T>` 内存序与并发安全性证明

为什么 `ChunkedOnceSlab<T>` 既不需要 `RwLock` 也不需要 `Vec` 扩容锁？

1. **块指针稳定性**：顶层 `chunks` 是编译期固定大小的原子指针数组（256 × 8B = 2 KiB，可容纳超过一百万个声明）。首次写入第 `c` 块时，写入线程通过 `CAS(null -> allocated_chunk, AcqRel, Acquire)` 安装新块（若 CAS 竞争失败则立即释放自己刚分配的未发布块并复用胜出指针）。一旦非空，该块在 `Fcu` 整个生命周期内永不移动或释放，因此已获 `&'fcu T` 引用的读者永不悬垂。
2. **单写者保证**：每个槽位 `OnceSlot<T>` 只对应唯一一个 `AnalUnit`（例如 `sigs[d]` 只能由 `AnalUnit::DeclSig(d)` 写入）。单飞状态机（第 4.2 节）在数学上保证同一时刻最多只有一个线程进入 `InProgress` 执行该单元，因此对 `UnsafeCell<MaybeUninit<T>>` 的写入绝无数据竞争。
3. **Happens-Before 传递**：写者在填充完 `value` 后先执行 `slot.state.store(1, Ordering::Release)`，再将 `UnitSlot::state` 置为 `Done`（`Ordering::Release`）。所有通过 `pt.ensure_*(d)` 获得授权的读者都必须先观察到 `UnitSlot::state == Done`（`Ordering::Acquire`），这构成严格的 C++11/Rust 内存模型 happens-before 边，读者直接按共享引用 `&'fcu T` 零开销借出，连多余的原子校验都无需重复。

##### `ChunkedOnceSlab<T>` 核心读写参考实现

```rust
const CHUNK_SHIFT: u32 = 12;
const CHUNK_LEN: usize = 1 << CHUNK_SHIFT; // 4096 槽/块
const CHUNK_MASK: usize = CHUNK_LEN - 1;

impl<T> ChunkedOnceSlab<T> {
    /// 获取或延迟初始化第 `chunk_idx` 块（极低频路径，仅每 4096 个声明触发一次分配）。
    fn get_or_alloc_chunk(&self, chunk_idx: usize) -> *mut OnceSlot<T> {
        let ptr = self.chunks[chunk_idx].load(Ordering::Acquire);
        if !ptr.is_null() {
            return ptr;
        }
        let fresh = Box::into_raw(Box::new_zeroed_slice_once_slots(CHUNK_LEN));
        match self.chunks[chunk_idx].compare_exchange(
            core::ptr::null_mut(),
            fresh,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => fresh,
            Err(existing) => {
                // 另一线程抢先安装成功：立即回收本线程刚分配的未发布块
                unsafe { drop_uninit_once_slice(fresh, CHUNK_LEN) };
                existing
            }
        }
    }

    /// 仅由对应 AnalUnit 的单飞所有者调用一次。
    pub fn publish(&self, idx: u32, val: T) -> &T {
        let chunk = self.get_or_alloc_chunk((idx >> CHUNK_SHIFT) as usize);
        let slot = unsafe { &*chunk.add((idx as usize) & CHUNK_MASK) };
        debug_assert_eq!(slot.state.load(Ordering::Relaxed), 0, "OnceSlot 禁止二次写入");
        unsafe { (*slot.value.get()).write(val) };
        slot.state.store(1, Ordering::Release);
        unsafe { (*slot.value.get()).assume_init_ref() }
    }

    /// 前置契约：调用方已通过 `pt.ensure_*` 观察到对应 UnitSlot == Done (Acquire)。
    #[inline(always)]
    pub fn get_published(&self, idx: u32) -> &T {
        let chunk = self.chunks[(idx >> CHUNK_SHIFT) as usize].load(Ordering::Acquire);
        debug_assert!(!chunk.is_null());
        let slot = unsafe { &*chunk.add((idx as usize) & CHUNK_MASK) };
        debug_assert_eq!(slot.state.load(Ordering::Acquire), 1);
        unsafe { (*slot.value.get()).assume_init_ref() }
    }
}
```

**为什么 `DeclMeta` 精确压缩至 24 字节？**
单个 64 字节 CPU 缓存行可以容纳 `2.67` 条连续的 `DeclMeta`（每 3 条 `DeclMeta` 恰好占 72 字节），并且全部采用定长整型句柄（`PackageId(2B)` + `DeclKind(1B)` + 填充/保留(1B) + `DeclFlags(4B)` + `FileId(4B)` + `ModuleId(4B)` + `hir_item(4B)` + `SymId(4B)`，或把高频 `parent: DeclId` 以 `u32::MAX` 哨兵合并在 24–28B 内）。与之形成鲜明对比的是，旧架构中读一条声明的 `parent`、`member_phase`、`effect_parent` 与 `hir_item` 需要横跨 4 棵不同 `BTreeMap`，触发 12–20 次随机指针解引用。

##### 热 / 温 / 冷列拆分总表

`DenseDeclTable` 刻意将热、温、冷元数据拆入彼此独立的平行 Slab，使高频类型检查路径永不把冷反射信息或诊断跨度拖入 64 字节 CPU 缓存行：

| Slab / 列名 | 索引键 | 元素类型与核心字段 | 填充单元 | 热度分级 |
|---|---|---|---|---|
| `meta` | `DeclId` | `DeclMeta { pkg: PackageId, file: FileId, module: ModuleId, kind: DeclKind, flags: DeclFlags, hir_item: u32, name: SymId, parent: Option<DeclId> }`（24B，细化前冻结） | 前端 / `.flimg` | **热（Hot）** |
| `sigs` | `DeclId` | `DeclSigData { sig: TermId, type_params: SliceId, normal_params: SliceId, param_domains: SliceId, capabilities: SliceId, requirements: SliceId, result_guarantees: SliceId, defaults: SliceId, lexical_plan: Option<LexicalPlanId>, attrs: DeclAttrBits }` | `AnalUnit::DeclSig` | **热（Hot）** |
| `nominals` | `DeclId` | `NominalHeaderData`（`StructHeader` / `EnumHeader` / `NewtypeHeader`，字段/变体 `TermId` 切片、`PackedMode`、显式对齐、`volatile` 标志） | `AnalUnit::NominalHeader` | **热（Hot）** |
| `layouts` | `DeclId` | `NominalLayoutData`（具体/参数化布局元数据、位打包校验状态） | `AnalUnit::NominalLayout` | **热（Hot）** |
| `traits` | `DeclId` | `TraitHeaderData`（`self` 参数、类型参数、成员 `DeclId` 切片、成员阶段 `Runtime/Comptime/Both`、超 Trait 能力） | `AnalUnit::TraitHeader` | **热（Hot）** |
| `impls` | `DeclId` | `ImplHeaderData`（Trait `DeclId`、主体 `TermId`、类型参数、子句、`ImplPhase`、可选 `impl:name` `SymId`、关联配方、方法 `DeclId` 切片） | `AnalUnit::ImplHeader` | **热（Hot）** |
| `assoc_recipes` | `DeclId` | `AssociatedRecipeData`（关联类型等式或关联常量初始化器 `TermId` / `BodyIrRef`） | `AnalUnit::TraitAssoc` | **温（Warm）** |
| `consts` | `DeclId` | `ConstValData { ty: TermId, val: TermId }` | `AnalUnit::ConstVal` | **热（Hot）** |
| `statics` | `DeclId` | `StaticData { ty: TermId, init: TermId, is_mut: bool, volatile: bool }` | `AnalUnit::StaticDecl` | **温（Warm）** |
| `aliases` | `DeclId` | `AliasDefData { contract: AliasContract, scope: Option<DeclId>, type_views: SliceId, is_abstract: bool }` | `AnalUnit::AliasDef` | **温（Warm）** |
| `open_defs` | `DeclId` | `OpenDefData`（参数注解、结果注解、默认类型/依赖、`CheckedRegions`、`requires_open_instance`） | `AnalUnit::OpenDef` | **温（Warm）** |
| `generators` | `DeclId` | `GeneratorData`（`CodeGenerator` / `PatternGenerator` / `DataConsumer` / `QuoteFnArm` 模板） | `AnalUnit::{Code,Pattern}Generator` | **温（Warm）** |
| `bodies` | `DeclId` | `AtomicBodyRef`（指向 `BodyIrStore` 中的 `BodyIr`；`luna check` 中 `FnVerify` 后原子清零；`luna build`/`test` 中由 `BodyIrBudget` 限流 `<= 64 MiB`） | `AnalUnit::FnBody` | **温 / 瞬时（Warm/Ephemeral）** |
| `comptime_bytecode` | `DeclId` | `OnceLock<Arc<ComptimeBytecode>>`（针对热 `comptime fn` 从 `BodyIr` 惰性编译的 Tier 1 字节码，见 [03-body-ir-and-comptime.md](03-body-ir-and-comptime.md)） | `ComptimeVm` Tier 1 | **温（Warm）** |
| `verify_summaries` | `DeclId` | `FnVerificationSummary`（80B Pod 证书 + `Fcu::summary_extra` 中的 `ExtraSlice`，见 [04-downstream-no-package.md](04-downstream-no-package.md)） | `AnalUnit::FnVerify` | **热（Hot）** |
| `contracts` | `DeclId` | `ContractData`（前置条件、后置条件、`decreases`、`outcomes`、安全等级、`ContractBoundary`） | `AnalUnit::DeclSig` / `FnBody` | **冷（Cold）** |
| `cold_diag` | `DeclId` | `ColdDeclDiag { canonical_path: SymId, span: SourceRange, reflection_span: SourceRange }` | 惰性 / `.flimg` 冷区段 | **冷（Cold）** |

##### 动态 / 合成 `DeclId` 分配（零竞争、100% 确定性）

旧架构中，`DefinitionIdentities` 依靠一个全局自增计数器为编译期合成的结构体/枚举/局部定义分配 ID，直接导致多线程并行分配结果随调度时序漂移，并迫使 `parallel.rs` 退回单线程。`Fcu` 通过双轨分配彻底消除这一竞态：

1. **静态源码声明（并行前预分配）**：所有包中静态出现在源码里的声明，在启动任何并行细化之前，按规范拓扑序 `(PackageId, FileId, item_index)` 分配连续的 `DeclId(0..static_decl_count)`。这一前缀在所有线程数下绝对一致。
2. **编译期合成声明（出处键 / 内容哈希驻留）**：由编译期求值或元编程动态合成的声明（`BuildStruct`、`BuildEnum`、`BuildNewtype`、`PublishLocalDef`、`computed_scalar_packets`）**严禁从全局顺序计数器分配**。取而代之，它们依据以下两类确定性键之一驻留至 `DenseDeclTable::synth_map`：
   - **出处键（Provenance Key）**：`(parent_anal_unit: AnalUnit, site_seq: u32)`——用于名义生成型构造器（每一次独立求值站点产生不同名义身份）。因为 `parent_anal_unit` 在单飞保护下严格由单一线程按确定性控制流执行，且 `site_seq` 仅属于该 `UnitElab`，其生成的键对线程数与线程调度完全不变。
   - **结构内容哈希键（Content Hash Key）**：用于纯结构构造器（例如 `computed_scalar_packets`），相同输入描述子直接命中同一 `DeclId`。
   - 驻留时，`synth_map` 仅在首次插入时通过分片桶分配一个新槽位索引映射入 `ChunkedOnceSlab`；即便两个线程先后以不同绝对顺序驻留两个彼此独立的合成声明，其外部可观测身份、语义指纹、排序键和 `.flimg` 序列化均基于 `(parent_anal_unit, site_seq)` 或 `StableDefHash128`，从不暴露裸整数 `DeclId` 数值（见第 4.5 节）。

#### 2.2.3 `FrozenImplIndex` 与 `FrozenInherentIndex`

遵循 [../incremental-architecture.md](../incremental-architecture.md) 与 [../dod-and-parallelism.md](../dod-and-parallelism.md)，Trait 实现与固有方法的检索彻底摒弃全量预细化和全局扫描：

- **两级孤儿局部性（Two-Tier Orphan Locality）**：
  1. **匿名 `impl Trait for Type` 与匿名 `derive`**：严格限定只能出现在 `Trait` 所在模块或 `Type` 所在模块及其**非根子模块**（`!modules.is_pkg_root(target_mod)`）之中。按头部特征分桶索引至：
     - `ImplBucketKey { trait_id: DeclId, head: TypeHeadKey }` → SwissTable 查找（关闭上游包直接挂载只读 `mmap` 静态表；当前包使用紧凑冻结表）。
     - `BlanketList(trait_id: DeclId)` → 该 Trait 的覆盖实现（blanket impl）紧凑切片。
     - 六大内置包（`builtin`、`meta`、`build`、`attrs`、`std`、`verification`）对编译器 builtin 类型的 `impl` 豁免，在 Wave 0 不可变 sysroot `.flimg` SwissTable 中干净地预建索引，绝不向用户包扩散，也不豁免一致性（coherence）冲突检查。
  2. **命名 `impl:name` 与命名 `derive:name`**：**永远不进入 `FrozenImplIndex`**；它们作为具名导出项存放在 `ModuleTree::export_slot(module, name)` 中，仅当调用方在词法作用域内通过显式视角（`.as(name)` 或 `impl use`）激活时，才登记在 `UnitElab::local_defs.mounted_named_impls` 中参与解析。

以下 Flurry 示例展示两级孤儿局部性的合法与拒绝边界：

```flurry
-- 合法：在声明类型 Meter 的模块及其非根子模块内编写匿名 impl
mod units {
    pub struct Meter {
        value: f64,
    }

    pub trait Measurable {
        fn raw(self) -> f64;
    }

    mod detail {
        use .Measurable;
        use .Meter;
        -- units.detail 不是包根，且位于 Meter / Measurable 所属模块子树内：合法
        impl Measurable for Meter {
            fn raw(self) -> f64 {
                self.value
            }
        }
    }
}

-- 合法：在非关联模块中提供命名 impl:alt_order，不进入 FrozenImplIndex
mod custom_views {
    use .units.{Measurable, Meter};
    impl:alt_measure Measurable for Meter {
        fn raw(self) -> f64 {
            self.value * 100.0
        }
    }
}

-- 拒绝（孤儿局部性违例）：在既非 Trait 所属也非 Type 所属模块子树（或跨包根）中声明匿名 impl
-- mod unrelated {
--     use .units.{Measurable, Meter};
--     impl Measurable for Meter {  -- 编译错误：匿名 impl 违反非根子模块局部性
--         fn raw(self) -> f64 { self.value }
--     }
-- }
```

- **按需单飞桶构建（On-Demand Bucket Construction）**：
  - 旧架构必须在检查任意一个函数体之前，急切地把整个 sysroot 与工作区的所有 `impl` 块全部细化完毕（`interfaces_ready` 全局栅栏）。
  - 在 `Fcu` 中，`HirStore` 于阶段 5 HIR 降级期间顺带记录一份极轻量的**语法头部预索引**：`(TraitDefId, HeadKind/SymId) -> SmallVec<DeclId>`（每个 `impl` 仅 `O(1)` 语法扫描，完全不跑类型检查）。
  - 当 `UnitElab` 发起 `pt.resolve_trait_impl(trait_id, head_key)` 查询时，精确执行三步：
    1. 向当前单元的 `dep_sink` 记录 `Dependee::ImplSet { trait_id, head: head_key }`（以及 `Dependee::BlanketImplSet(trait_id)`）。
    2. 调用 `pt.ensure_impl_bucket(trait_id, head_key)` —— 该调用通过单飞槽位 `AnalUnit::ImplBucket(bucket_id)`，**只**对落在 `(trait_id, head_key)` 这一特定桶内的候选 `impl`（加上 `BlanketList(trait_id)`）触发 `AnalUnit::ImplHeader(impl_decl)`，执行桶内一致性校验（`ImplCoherence`），并将不可变切片发布至 `FrozenImplIndex`。
    3. 对于已关闭的上游 `.flimg` 包，其桶切片早已预构建并完成一致性验证；查询时直接做一次零拷贝 SIMD SwissTable 探测，**零细化开销**！
- **块局部与动态生成的 `impl`**：
  - 在函数体内部或 `loose` 编译期块中发布的局部 `impl`，完全停留在 `UnitElab::local_defs.local_impl_overlay` 中（作用域严格限于该单元的可见性前沿，遵循 `development/elaboration-state-and-publication.md` §2），**永不修改 `FrozenImplIndex`**。这直接消灭了旧架构中令并行完全失效的 `mutated_global_world` 全局回退路径。

##### `pt.resolve_trait_impl(trait_id, subject)` 的完整分优先级解析流

当类型检查器需要为主体类型 `subject: TypeRef` 求解 `trait_id` 证据时，严格按以下确定性优先级链检索，同时精确记录所有参与决策的负依赖与正依赖：

```text
resolve_trait_impl(trait_id, subject):
  [1] 显式命名视角检查（仅当存在 `.as(name)` 或词法 `impl use` 挂载）
      └─ 查 `UnitElab::local_defs.mounted_named_impls`（源自 `ModuleTree::export_slot`）
         若命中显式视角绑定 -> 直接验证子句并返回（不触发全局匿名桶冲突）
  [2] 局部作用域覆层检查（函数体 / loose 块内动态发布的局部 impl）
      └─ 查 `UnitElab::local_defs.local_impl_overlay`（严格限于当前可见性前沿）
  [3] 匿名全局分桶检查（按 `(trait_id, TypeHeadKey::of(subject.core))` 分桶）
      ├─ 记录 `Dependee::ImplSet { trait_id, head }` 与 `Dependee::BlanketImplSet(trait_id)`
      ├─ 调用 `pt.ensure_impl_bucket(trait_id, head)`（单飞构建或直接命中 `.flimg` SwissTable）
      └─ 将命中候选与 `BlanketList(trait_id)` 合并送入候选求解器（见 `candidate-solving.md`）
  [4] 两相阶段筛选
      └─ 若处于 `comptime` 求值上下文：优先匹配 `comptime impl`（或 `pure comptime trait Comptime*`），
         若处于 `runtime` 上下文：仅匹配 runtime `impl` 阶段实现。
```

| 边界情形 | 触发条件 | 确定性处置规则 |
|---|---|---|
| **六大内置包 builtin 豁免** | `builtin` / `meta` / `build` / `attrs` / `std` / `verification` 为编译器内置类型编写匿名 `impl` | 通过 `Fcu::protocols.builtin_implementation_packages` 放行孤儿局部性检查，但仍参与桶内一致性（coherence）冲突校验；绝不扩展至用户包 |
| **同名多候选歧义** | 头部桶与 `BlanketList` 同时匹配且无特化偏序胜出 | 立即报告确定性歧义诊断（候选按规范 `DeclId` 排序输出，绝不依赖哈希桶遍历顺序） |
| **块局部 `impl` 作用域外溢** | 尝试在块外引用块内 `PublishLocalDef` 发布的局部 `impl` | 因为局部 `impl` 仅存于 `UnitElab::local_defs.local_impl_overlay` 从未进入 `FrozenImplIndex`，离开词法作用域即自然不可见，不可能外泄到并行任务 |

#### 2.2.4 `OpenInstanceTable`：内容寻址与 Hole 规范化的开放函数特化

旧实现中，`generated_functions.rs` 为每次开放函数实例化分配递增的 `DeclarationId { package: u64::MAX - 1, local: next }` 整数。这不仅迫使 `parallel.rs` 维护 `SharedOpenCache`、`open_instance_stash`、`open_instance_stash_epoch`、`bundle_is_self_contained`、`replay_shared_open_bundle` 与 `IdRemapper` 等大量复杂脚手架，而且在大量使用 `quote .allocator` 的容器（如 `Vec`、`String`、`JsonDoc`）上缓存命中率惨跌至 **~2%**——因为每次调用点不同的分配器实例 `RuntimeId` 都被直接塞进了 `InstanceKey` 中。

在 `Fcu` 中，`OpenInstanceTable` 用两项设计一举根治：

1. **规范化的 Hole 归一键（Canonical Hole-Normalized Key，与 [01-semantic-pool.md](01-semantic-pool.md) 对齐）**：
   ```rust
   #[derive(Clone, Copy, PartialEq, Eq, Hash)]
   #[repr(C)]
   pub struct OpenInstanceKey {
       pub owner: DeclId,              // 开放函数或开放方法的 DeclId
       pub decl_inputs: SliceId,       // 驻留的 Slice<TermId>：调用点 RuntimeId 已全部
                                       // 规范化为 de Bruijn 索引 Hole(0), Hole(1), ...！
       pub ordinary_inputs: SliceId,   // 驻留的 Slice<Option<TermId>>（同样经过 Hole 规范化）
       pub signature_core: TermId,     // Hole 规范化后的签名核心 TermId
       pub capability_env: SliceId,    // 驻留的 Slice<TermId>：所需 Trait 证据集合
   }
   ```
   - **Hole 规范化如何兼得高命中率与严格依赖类型健全性**：
     假设调用点 1 调用 `vec1.push(x)`（其中 `allocator = &arena_a`，运行期身份为 `rt_101`），调用点 2 调用 `vec2.push(y)`（其中 `allocator = &arena_b`，运行期身份为 `rt_204`）。
     - 构造 `OpenInstanceKey` 时，扫描参数类型与签名中的调用点局部 `RuntimeId`，按首次出现顺序依次替换为规范去布鲁因洞 `Hole(0), Hole(1), ...`。于是调用点 1 和调用点 2 生成**逐比特完全相同的 `OpenInstanceKey`**，直接命中同一个 `OpenInstanceId`，将开放函数特化缓存命中率从 **~2% 提升至 >90%**！
     - 与此同时，返回类型和容器值在调用点处始终以 `TypeRef { core, env }` 表示：调用点 1 持有 `env = [rt_101]`，调用点 2 持有 `env = [rt_204]`。按照 `AGENTS.md` 铁律“共享 core 不等于完整类型相等”，编译器绝不允许将 `arena_a` 分配的容器直接赋值给要求 `arena_b` 分配器的目标类型：

     ```flurry
     use std.prelude.*;

     -- 假设 Arena 实现了 std.mem.Allocator
     fn demo_distinct_allocators(arena_a: *Arena, arena_b: *Arena) -> !std.mem.AllocErr void {
         -- 两者共享同一个 Hole(0) 规范化的 OpenInstanceKey（零重复特化 body）
         -- 但各自的 TypeRef { core, env } 分别绑定到 arena_a 与 arena_b 的 RuntimeEnvId
         var v1: std.collections.Vec<u32, .A = Arena, .allocator = arena_a> = std.collections.Vec.new();
         var v2: std.collections.Vec<u32, .A = Arena, .allocator = arena_b> = std.collections.Vec.new();
         v1.push(1)!;
         v2.push(2)!;

         -- 拒绝例：即便 core 相同，RuntimeEnvId 不同，类型不等，编译期严格拒绝！
         -- v1 = v2;  -- 错误：期望绑定到 arena_a 的 Vec，实得绑定到 arena_b 的 Vec
     }
     ```

   - **默认全局分配器的边界**：当 `allocator` 是 `std.mem.DefaultAllocator.default` 时，其身份是全局内容寻址常量 `GlobalRuntimeOrigin`（参与编译期求值 `std.mem.is_default_allocator(allocator) == true` 以消去 `AllocErr`），因此它保留为常量全局身份而非匿名调用点洞，从而确保默认分配器路径与自定义分配器路径分别特化出正确的无错/带错签名。
2. **64 路分片并发驻留**：
   - `OpenInstanceTable::get_or_intern(key) -> OpenInstanceId` 采用与 `SemanticPool` 相同的 64 路分片开放寻址哈希表。
   - `OpenInstanceId` 是纯**内容寻址**句柄：无论是线程 0 还是线程 7 以相同的 `OpenInstanceKey` 调用，都会原子获得同一个 `OpenInstanceId` 槽位，其函数体细化走完全标准的单飞单元 `AnalUnit::OpenInstance(id)`。
   - **彻底归零的遗留设施**：零 `next` 计数器、零 `decl_remap`、零 `SharedOpenBundle` 回放、零 `open_instance_stash`。

##### Hole 规范化与调用点环境重绑定的精确步骤

```rust
/// 从调用点实参提取规范化 OpenInstanceKey 与调用点专属的 RuntimeEnv 映射。
pub fn canonicalize_open_call(
    pt: &mut PerThread<'_>,
    owner: DeclId,
    raw_decl_inputs: &[TypeRef],
    raw_ordinary_inputs: &[Option<TypeRef>],
    raw_sig: TypeRef,
    capabilities: &[TermId],
) -> (OpenInstanceKey, SmallVec<[RuntimeId; 4]>) {
    // env_bindings[k] 记录规范去布鲁因洞 Hole(k) 在当前调用点对应的局部 RuntimeId。
    let mut env_bindings: SmallVec<[RuntimeId; 4]> = SmallVec::new();
    let mut map_rt = |rt: RuntimeId| -> TermId {
        if rt.is_global_origin() {
            // 全局常量源（如 DefaultAllocator.default、&STATIC、&CONST）保持原样，
            // 从而让编译期求值 `is_default_allocator(allocator)` 精确区分默认与自定义分配器！
            pt.fcu.pool.intern_global_runtime(pt.tid, rt)
        } else {
            let hole_idx = match env_bindings.iter().position(|&x| x == rt) {
                Some(idx) => idx as u16,
                None => {
                    let idx = env_bindings.len() as u16;
                    env_bindings.push(rt);
                    idx
                }
            };
            pt.fcu.pool.intern_hole(pt.tid, hole_idx)
        }
    };
    let key = OpenInstanceKey {
        owner,
        decl_inputs: pt.fcu.pool.intern_canonical_slice(pt.tid, raw_decl_inputs, &mut map_rt),
        ordinary_inputs: pt.fcu.pool.intern_canonical_opt_slice(pt.tid, raw_ordinary_inputs, &mut map_rt),
        signature_core: pt.fcu.pool.canonicalize_type_ref(pt.tid, raw_sig, &mut map_rt),
        capability_env: pt.fcu.pool.intern_term_slice(pt.tid, capabilities),
    };
    (key, env_bindings)
}
```

当 `pt.ensure_open_instance(id)` 返回后，调用点只需用 `env_bindings` 构造一个 `RuntimeEnvId` 并与结果核心 `result_core: TermId` 组合成 `TypeRef { core: result_core, env: call_site_env }`：
- 耗时严格 `O(|env_bindings|)`（通常为 1 个分配器指针，即 1 次整数打包）；
- **无需重新细化函数体**，同时保留 100% 运行时依赖类型身份区分，杜绝不同分配器容器混用。

#### 2.2.5 `DiagnosticStore`、`ComptimeMemoTable` 与 `GlobalRuntimeOrigins`

除上述四大核心存储外，`Fcu` 还包含三个保障高并发与确定性的关键辅助子系统：

1. **`DiagnosticStore`（按 `AnalUnit` 隔离的确定性诊断仓库）**：
   - 对标 Zig 的 `Compilation.zig:4017–4056`，彻底放弃旧架构的全局 `Vec<Warning>` 与 `WorkerDelta::warnings` 合并模型。
   - 每个 `AnalUnit` 拥有专属的诊断槽 `per_unit: ChunkedOnceSlab<UnitDiagnostics>`（包含该单元本次运行产出的全部错误与警告）。
   - **环诊断单次去重**：`DiagnosticStore::record_cycle_once(u_min, canonical_cycle)` 在分片集合中对 `(u_min, canonical_cycle_hash)` 做原子查重，保证跨线程同时闭合同一环时仅落盘唯一一条诊断。
   - **增量替换**：增量重算某个脏单元 `u` 时，直接原子替换 `per_unit[u]`，自动清除该单元上一轮的陈旧报错，而未重算的 `Clean` 单元的既有诊断原样保留。
   - **报告期确定性排序**：仅在编译结束向终端/IDE 渲染时收集所有非空槽位，并按全序键 `(FileId, byte_start, byte_end, severity, AnalUnit, msg)` 稳定排序，确保 `threads=1` 与 `threads=N` 输出逐比特一致。
2. **`ComptimeMemoTable`（统一的 64 路分片纯编译期与别名备忘录）**：
   - 统一收编旧架构割裂的 L1/L2 缓存（`pre_world_pure_memo`、`completed_aliases`、`observed_associated_types`、`template_code_values`、`validated_bit_packed_instances`）。
   - 所有键均为紧凑的 `Copy` 句柄组合（例如 `(DeclId, SliceId)` -> `TermId`），零堆 `Vec<Term>` 分配；读路径在分片读写锁或无锁开放寻址表中 `O(1)` 命中。
   - **依赖透明性**：即便一次 `pure comptime fn` 调用命中了 `ComptimeMemoTable`，调用方仍必须记录该编译期函数的依赖边（或其在备忘条目中附带的精简 `Dependee` 摘要），确保底层源码变更时增量引擎不会因命中陈旧备忘而漏报更新。
3. **`GlobalRuntimeOrigins`（内容寻址全局运行时身份表）**：
   - 取代全局单调递增的 `next_runtime_id: u32` 与工作线程 `rt_remap`。
   - 凡具有编译期可静态识别全局唯一身份的对象——例如 `&STATIC`、`&CONST`、以及默认分配器句柄 `std.mem.DefaultAllocator.default`——均按结构键 `GlobalRuntimeOrigin`（如 `StaticAddr(DeclId)`、`ConstAddr(DeclId, TermId)`、`DefaultAllocator`）在 64 路分片表中驻留为确定性全局 `RuntimeId`。
   - 函数体内部创建的局部变量地址（如 `arena_a.ref`）永不进入 `GlobalRuntimeOrigins`，而是完全停留在 `UnitElab::runtime_origins` 内，随着单元提交编码进局部 `BodyIr::env_params`。

---

### 2.3 第二层：`PerThread<'fcu>`（~64 字节，零全局克隆）

直接对标 Zig 的 `Zcu/PerThread.zig`，`PerThread<'fcu>` 是一个极致精巧、非 `Sync`、严格线程亲和的执行句柄，沿调用栈以 `pt: &mut PerThread<'fcu>` 向下传递。其完整布局恰好塞入**单个 64 字节 CPU 缓存行**：

```rust
#[repr(C)]
pub struct PerThread<'fcu> {
    /// 指向共享 Flurry Compilation Unit 的不可变引用（8 字节）。
    pub fcu: &'fcu Fcu,
    /// 稠密工作线程索引 `0..N-1`（2 字节）。用于无锁的
    /// `SemanticPool::Local[tid]` 追加以及 `WaitGraph` 所有权追踪。
    pub tid: ThreadId,
    /// 当前协作式工作窃取嵌套深度（2 字节，硬上限 MAX_STEAL_NESTING = 8）。
    pub steal_depth: u16,
    /// 保留对齐填充 / 调试标志位（4 字节）。
    pub flags: u32,
    /// 本线程当前正在执行的 AnalUnit（8 字节）。
    /// 任何 `pt.ensure_*()` 调用都会自动为 `active_unit` 记录 Dependee 边，
    /// 并在发生跨线程竞争时向 `WaitGraph` 登记等待边。
    pub active_unit: AnalUnit,
    /// 指向 `active_unit` 活跃依赖收集器的原始指针（8 字节，单元细化之外为空）。
    pub dep_sink: *mut LocalDepSink,
    /// 指向本线程缓存行对齐的可复用暂存池与窃取队列（8 字节）。
    pub scratch: &'fcu ThreadScratch,
    /// 每线程累计工作预算 / 遥测计数器（24 字节）。
    pub stats: ThreadStats,
}
// 精确总大小：8 + 2 + 2 + 4 + 8 + 8 + 8 + 24 = 64 字节（恰好 1 个缓存行！）
```

#### `ThreadScratch` 的缓存行隔离与内存复用策略

`Fcu::thread_scratches` 为每个工作线程分配一个 `#[repr(align(64))]` 对齐的 `ThreadScratch`（彻底杜绝跨核伪共享），内部持有三类线程独占资源：

1. **`bump_pool: UnsafeCell<Vec<BumpArena>>`（可复用 Bump 分配器栈）**：
   - 当嵌套调用 `ensure_*` 或触发协作式工作窃取时，同一线程可能同时存在 1–3 层活跃的 `UnitElab<'pt>`（最多不超过 `MAX_STEAL_NESTING + 内部同步深度`）。
   - 每进入一个 `UnitElab<'pt>`，从 `bump_pool` 弹出一块 `BumpArena`（包装为 RAII `BumpSlabLease<'fcu>`）；退出 `UnitElab<'pt>` 时，RAII `Drop` 直接执行 `arena.reset()`——将分配游标归零，保留不超过 **4 MB 高水位线**的后备内存块，超额块归还操作系统，再将 `BumpArena` 压回 `bump_pool`。
   - **收益**：函数与函数之间的细化实现**零 `malloc`/`free` 抖动**与**零 `drop_glue` 遍历**，所有短暂的 `InferenceTerm`、临时切片与试探状态瞬间清零。
2. **`steal_worker: UnsafeCell<Worker<AnalUnit>>`**：
   - 本线程专属的 Chase-Lev 工作窃取双端队列本地端（LIFO 本地推/弹以最大化缓存热度，FIFO 供空闲线程从另一端窃取）。
3. **`active_stack: UnsafeCell<SmallVec<[AnalUnit; 16]>>`**：
   - 记录本线程当前调用栈上所有未完成的 `AnalUnit`。当本线程请求的 `U_target` 恰好由 `owner_tid == self.tid` 持有时，无需触碰任何互斥锁即可在 `O(1)` 内判定线程内直接环，并将精确调用链附入诊断。

#### 统一的 `pt.ensure_*()` 查询契约

编译器中所有跨单元语义查询全部收敛到 `PerThread` 的 20 个统一入口方法上，禁止绕过 `PerThread` 直接裸读尚未验证完成状态的 `DenseDeclTable` 槽位：

```rust
impl<'fcu> PerThread<'fcu> {
    pub fn ensure_decl_sig(&mut self, decl: DeclId) -> ElabResult<&'fcu DeclSigData>;
    pub fn ensure_decl_attrs(&mut self, decl: DeclId) -> ElabResult<DeclAttrBits>;
    pub fn ensure_nominal_header(&mut self, decl: DeclId) -> ElabResult<&'fcu NominalHeaderData>;
    pub fn ensure_nominal_layout(&mut self, decl: DeclId) -> ElabResult<&'fcu NominalLayoutData>;
    pub fn ensure_const_val(&mut self, decl: DeclId) -> ElabResult<ConstValData>;
    pub fn ensure_static_decl(&mut self, decl: DeclId) -> ElabResult<&'fcu StaticData>;
    pub fn ensure_trait_header(&mut self, decl: DeclId) -> ElabResult<&'fcu TraitHeaderData>;
    pub fn ensure_trait_assoc(&mut self, decl: DeclId) -> ElabResult<&'fcu AssociatedRecipeData>;
    pub fn ensure_impl_header(&mut self, decl: DeclId) -> ElabResult<&'fcu ImplHeaderData>;
    pub fn ensure_impl_bucket(&mut self, trait_id: DeclId, head: TypeHeadKey) -> ElabResult<&'fcu [DeclId]>;
    pub fn resolve_trait_impl(&mut self, trait_id: DeclId, subject: TypeRef) -> ElabResult<ImplMatch>;
    pub fn ensure_alias_def(&mut self, decl: DeclId) -> ElabResult<&'fcu AliasDefData>;
    pub fn ensure_open_def(&mut self, decl: DeclId) -> ElabResult<&'fcu OpenDefData>;
    pub fn ensure_fn_body(&mut self, decl: DeclId) -> ElabResult<BodyIrRef>;
    pub fn ensure_comptime_body(&mut self, decl: DeclId) -> ElabResult<BodyIrRef>;
    pub fn ensure_open_instance(&mut self, id: OpenInstanceId) -> ElabResult<BodyIrRef>;
    pub fn ensure_fn_verify(&mut self, key: VerifyKey) -> ElabResult<&'fcu FnVerificationSummary>;
    pub fn ensure_code_generator(&mut self, decl: DeclId) -> ElabResult<&'fcu GeneratorData>;
    pub fn ensure_pattern_generator(&mut self, decl: DeclId) -> ElabResult<&'fcu GeneratorData>;
    pub fn ensure_data_consumer(&mut self, decl: DeclId) -> ElabResult<&'fcu GeneratorData>;
    pub fn ensure_module_export(&mut self, module: ModuleId, name: SymId) -> ElabResult<Option<DeclId>>;
}
```

每一个 `ensure_*` 方法都严格执行**同一套三步协议**，确保依赖图无漏边、并发无竞态、返回零克隆：

1. **步骤 1 — 记录依赖边（Record Dependee）**：
   - 若 `self.dep_sink` 非空且 `self.fcu.deps.track_edges` 为真，则先将对应的 `Dependee`（例如 `Dependee::DeclSig(decl)` 或 `Dependee::ModuleExport { module, name }`）插入当前单元的线程私有 `FxHashSet<Dependee>` 中（`O(1)` 去重）。
   - **重要边界**：记录依赖边**必须**发生在检查结果之前（即便目标最终返回 `None` 或 `Err`）。这样才能正确捕获负依赖（例如 `ModuleExport == None`）与错误依赖：一旦用户后续修复了缺失的声明或上游错误，增量引擎才能自动重新触发当前失败单元！
2. **步骤 2 — 驱动单飞 `UnitTable`（Drive Single-Flight）**：
   - 调用 `self.drive_unit(unit)`（详见第 4.2 节）：
     - **热快路径（95%+ 命中）**：一次 `Acquire` 原子读取确认 `Tag::Done`，零加锁立即返回。
     - **未开始路径**：`CAS(Unstarted -> InProgress)` 抢占执行权，保存并切换 `self.active_unit` 与 `self.dep_sink`，在栈上新建 `UnitElab<'pt>` 执行该单元，完成后恢复外层 `active_unit` / `dep_sink`。
     - **跨线程进行中路径**：进入第 4.3 节环检测与第 4.4 节协作式工作窃取/休眠等待循环。
3. **步骤 3 — 返回不可变借用（Zero-Clone Borrow）**：
   - 直接从 `DenseDeclTable` 的 `OnceSlot` 或 `BodyIrStore` 借出 `&'fcu T`（或 4 字节 `Copy` 句柄 `BodyIrRef` / `ConstValData`），**全程零堆克隆**。

##### 嵌套 `ensure_*` 期间的 `PerThread` 栈帧切换协议

当线程 `T` 正在细化 `U_outer = FnBody(f)`，中途调用 `pt.ensure_decl_sig(g)` 且 `DeclSig(g)` 恰好处于 `Unstarted` 状态时，线程 `T` 会在当前调用栈上同步内联执行 `U_inner = DeclSig(g)`。为避免 `U_inner` 的依赖边混入 `U_outer`、或 `U_inner` 的临时推断污染 `U_outer` 的内存区，`PerThread::enter_unit` 通过 RAII 帧守卫完成三项瞬时上下文切换：

1. **保存与切换 `active_unit` / `dep_sink`**：在栈上暂存 `(prev_unit = U_outer, prev_sink = &mut outer.dep_sink)`，将 `pt.active_unit` 切换为 `U_inner`，并将 `pt.dep_sink` 指向 `U_inner` 自己的 `LocalDepSink`。因此 `DeclSig(g)` 期间触发的任何进一步查询（例如 `NominalHeader(S)`）只记录在 `DeclSig(g)` 的依赖集合里，绝不错误地把传递依赖塞进 `FnBody(f)`。
2. **租借独立的 `BumpSlabLease`**：从 `ThreadScratch::bump_pool` 弹出第二块（或惰性新建）`BumpArena` 供 `U_inner` 使用；`U_outer` 的 `BumpArena` 保持原位冻结不动。当 `U_inner` 完成退出时，其 `BumpArena` 游标归零并压回 `bump_pool`，对 `U_outer` 正在使用的临时对象零干扰。
3. **维护 `active_stack` 与异常恢复**：进入时压入 `active_stack.push(U_inner)`，退出（含错误早退或 panic 展开）时由 RAII `Drop` 严格弹出 `U_inner` 并恢复 `prev_unit` 与 `prev_sink`，确保 `PerThread` 在任何控制流路径下都维持强异常安全不变量。

---

### 2.4 第三层：`UnitElab<'pt>` 与 `LocalUndoLog`

每当工作线程通过单飞槽位认领一个 `AnalUnit` 的执行权时，在当前栈帧上分配一个 `UnitElab<'pt, 'fcu>`；单元完成（无论是成功提交还是错误退出）后，`UnitElab` 立即被销毁，其租借的 `BumpArena` 游标归零：

```rust
pub struct UnitElab<'pt, 'fcu> {
    pub pt: &'pt mut PerThread<'fcu>,
    pub unit: AnalUnit,
    pub owner_decl: DeclId,

    // ── 瞬态 Bump 分配区（Drop 时游标归零！）───────────────────────────────
    pub bump: BumpSlabLease<'fcu>,

    // ── 瞬态推断与双向调用检查状态 ───────────────────────────────────────────
    pub inf: InferenceArena,                   // MetaId(u32) 并查集，InferenceTerm 分配在 `bump` 中
    pub ptc: LocalPtcStack,                    // 叠加在 Fcu::declared_theory 之上的词法前提与局部构造子
    pub input_facts: LocalInputFacts,          // 本单元的参数 / 精化 / 特化事实
    pub undo: LocalUndoLog,                    // O(1) 试探检查点 / 提交 / 回滚日志

    // ── 按单元组织的稠密局部变量表（取代 9 个 BTreeMap<LocalId,_>）───────────
    pub locals: Vec<LocalSlot>,                // 按 LocalIdx(u32) 索引
    pub hir_to_local: FxHashMap<u32, LocalIdx>,// ItemLocalId -> LocalIdx（仅限当前 HIR 所有者内部）
    pub next_temp_local: u32,                  // 单元局部临时变量计数器（永不全局！）

    // ── 编译期值引用存储（03-body-ir-and-comptime.md）────────────────────────
    pub comptime_slots: ComptimeSlots,         // 索引化可变值单元 —— 绝无编译期指针！

    // ── 作用域控制流、效应、捕获、内联与 CMTT 帧 ─────────────────────────────
    pub control: ControlFrameStack,            // 返回目标、循环、break、continue
    pub effects: EffectFrameStack,             // 活跃效应处理器操作、`resume` 返回类型、保留标志
    pub captures: Vec<CaptureFrame>,           // 闭包捕获栈
    pub inline_state: InlineBranchState,       // `inline if`/`when`/`match` 分支选择、前序否定条件
    pub cmtt_state: CmttLocalState,            // 代码/模式值、引用洞、生成器单元、单元局部展开来源
    pub open_state: OpenLocalState,            // 开放行为标志、循环转移、开放实例能力
    pub local_defs: LocalDefState,             // 块局部类型/模板/impl 覆层（永不修改 Fcu::impl_index！）
    pub runtime_origins: LocalRuntimeOrigins,  // 单元局部 RuntimeId + 交付记录 + 活跃环境参数
    pub modal: UnitModalFlags,                 // 紧凑位标志与深度计数器（unsafe_depth、numeric_defaults 等）

    // ── 每单元输出构建器（Ok 时一次性提交至 Fcu，Err 时直接丢弃）──────────────
    pub body: BodyIrBuilder,                   // 扁平 SoA BodyIr + 局部 match_plans + 局部 pattern_infos
    pub safety: LocalSafetyArtifacts,          // 单元局部谓词角色、标签、decreases、契约边界
    pub stability: Vec<StableObservation>,     // 单元局部纯度 / 默认值稳定性义务
    pub pending_uses: LocalPendingUses,        // 单元结束时清偿的延迟类型 / 精化 / 投影检查
    pub warnings: Vec<Diagnostic>,             // 单元局部警告（结束时刷入 DiagnosticStore[unit]）
    pub dep_sink: LocalDepSink,                // 去重 Dependee 集合（结束时一次性刷入 DepGraph）
    pub budgets: UnitBudgets,                  // 单元私有燃料（required_steps、alias_budget、probe_budget）
}
```

#### 稠密 `LocalSlot`（彻底取代 9 个独立的 `BTreeMap<LocalId, _>` / `BTreeSet<LocalId>`）

在旧 `Checker` 中，单个局部变量的元数据被撕裂在 9 个以上彼此独立的红黑树映射与集合中（`locals`、`immutable`、`local_write_versions`、`local_type_views`、`code_values`、`pattern_codes`、`any_result_code_locals`、`open_staged_locals`、`open_member_locals`、`quote_holes`、`callable_type_inputs`、`open_pending_callables`、`pending_spread_inputs`）。检查一条简单变量引用往往要触发 4–6 次 B 树查找。

在 `UnitElab<'pt>` 中，所有高频局部元数据收拢进单个按 `LocalIdx(u32)` 直接索引的 `Vec<LocalSlot>`（每槽约 **24–32 字节**，单个 64 字节缓存行可容纳 2 个槽位）：

```rust
#[repr(C)]
pub struct LocalSlot {
    pub ty: TypeRef,             // 8B：{ core: TermId, env: RuntimeEnvId }（细化期间可为 InferenceTerm 句柄）
    pub write_version: u32,      // 4B：在赋值 / 取址 / 捕获时自增，用于失效依赖该变量的 input_facts
    pub flags: LocalFlags,       // 4B 位标志：IMMUTABLE、OPEN_STAGED、OPEN_MEMBER、ANY_RESULT_CODE、QUOTE_HOLE、CAPTURED
    pub cold_extra: u32,         // 4B 索引，指向稀疏的 UnitElab::local_extras（u32::MAX 表示无）
                                 //    按需存放低频的 code_value / pattern_code / type_views / spread_packet
    pub hir_local: u32,          // 4B 原始 ItemLocalId（合成临时变量记为 u32::MAX）
}
```

**热/冷分离带来的额外收益**：对于 95% 以上的普通运行时局部变量，`cold_extra == u32::MAX`，访问类型、不可变性、写版本号与开放/引用标志全部命中同一个 32 字节槽，无需任何二次间接访问；只有涉及 CMTT 代码值、流敏感窄化视图（occurrence typing `local_type_views`）或变参展开包的局部槽，才在 `UnitElab::local_extras` 中占用稀疏扩展槽。

#### `LocalUndoLog`：零全局变异的试探性求解

Flurry 的双向细化与候选求解（[../elaboration.md](../elaboration.md)、[../candidate-solving.md](../candidate-solving.md)）会频繁执行试探性尝试（`Probe`、`RetainCode`、`Commit`），用于函数重载筛选、整数字面量默认化、可选链分支试探与 Trait 候选消歧。

在 `Fcu` 中，**`LocalUndoLog` 100% 私有于 `UnitElab<'pt>`**：

```rust
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AttemptMode {
    /// 正常检查求值；仅在返回 `Err` 时回滚。
    Commit,
    /// 纯试探性探测；退出时无论 `Ok` 还是 `Err` 一律回滚全部局部修改。
    Probe,
    /// `Ok` 时保留已发射的局部 BodyIr / match-plan 产物，仅回滚词法与模态状态。
    RetainCode,
}

#[derive(Clone, Copy, Debug)]
pub struct UndoCheckpoint {
    pub log_pos: u32,
    pub inf_mark: u32,             // InferenceArena 并查集回溯标记
    pub ptc_mark: u32,             // LocalPtcStack 词法前提栈深度
    pub body_ops_len: u32,         // BodyIrBuilder 指令流截断游标
    pub body_extra_len: u32,       // BodyIrBuilder 附加数据截断游标
    pub match_plans_len: u32,      // 单元局部 match_plans Vec 长度（彻底消除全局 UndoMatchPlans！）
    pub pattern_infos_len: u32,    // 单元局部 pattern_infos Vec 长度（彻底消除全局 UndoBTreeMap！）
    pub warnings_len: u32,         // 单元局部 warnings Vec 长度（彻底消除全局 UndoBTreeSet！）
    pub slots_mark: u32,           // ComptimeSlots 撤销日志标记
    pub modal_snapshot: UnitModalFlags,
    pub non_replayable_count: u32, // 防止回滚不可重放编译期效应的安全哨兵！
}

pub enum UndoOp {
    SetLocalSlot { idx: LocalIdx, prev: LocalSlot },
    TruncateLocals { prev_len: u32 },
    SetHirLocal { hir_local: u32, prev: Option<LocalIdx> },
    RestoreInputFact { key: u32, prev: Option<InputFactEntry> },
    RestoreControl { prev: ControlCheckpoint },
    RestoreEffect { prev: EffectCheckpoint },
    RestoreLocalImplOverlay { prev_len: u32 },
    RestoreRuntimeOrigin { prev_len: u32 },
    RestoreGeneratorCell { cell: u32, prev: GeneratorCellSnapshot },
}
```

##### `LocalUndoLog` 的五条关键保证

1. **O(1) `begin_attempt()`**：开启一次试探仅在栈上压入一个 48 字节的 `UndoCheckpoint` 结构体——**零映射克隆、零集合拷贝、零 `Arc::make_mut`**。
2. **O(delta) `rollback()`**：反向回放 `UndoOp` 条目直至 `log_pos`，并将基于 `Vec` 的局部构建器（`body_ops`、`body_extra`、`match_plans`、`pattern_infos`、`warnings`、`inf`、`ptc`、`comptime_slots`）直接 `truncate` 回检查点游标。
3. **永不触及 `Fcu` 全局状态**：试探期间可能通过 `pt.ensure_*()` 触发对 `Fcu` 的单调发布（例如细化被调函数签名或向 `SemanticPool` 驻留一个纯 `TermId`）。这些发布结果全部是与当前试探分支无关的、不可变的全局语义事实，因此无论试探最终提交还是回滚，**全局回滚在数学上完全没有必要**。
4. **不可重放编译期效应守卫（[../candidate-solving.md](../candidate-solving.md)）**：当 `self.undo.in_speculative_probe()` 为真时，任何具有不可重放副作用的编译期操作（例如 `meta.compilation.err`、宿主 I/O、或对外可见的构造器声明发布）都会被**明确禁止**——`ComptimeVm` 会立即向候选求解器返回 `SpeculativeNonReplayable` 阻塞信号，将实际执行延迟到胜出候选进入 `Commit` 阶段之后；同时 `UndoCheckpoint::non_replayable_count` 作为调试不变量断言，确保绝不可能在已触发不可重放效应后静默回滚。
5. **燃料永不退还（Fuel is Never Refunded）**：`UnitBudgets` 中的步数/预算计数器（`lexical_dep_steps`、`alias_expr_budget`、`optional_probe_budget`、`comptime_steps`）被刻意排除在 `UndoCheckpoint` 之外。这意味着反复失败的指数级嵌套试探依然会严格消耗单元预算，绝不会因回滚而绕过终止性保护。

##### 嵌套试探与 `RetainCode` 交互步进推演

以解析带有默认整数类型与 Trait 约束的重载调用 `process(42)` 为例：
1. 候选求解器以 `AttemptMode::Probe` 压入检查点 `cp_0`，记录当前 `inf_mark = 12`、`body_ops_len = 80`、`warnings_len = 0`。
2. 尝试候选 A：在 `UnitElab::inf` 中将 `42` 约束为 `f64` 并调用 `pt.ensure_decl_sig(cand_a)`。`Fcu` 完成 `DeclSig(cand_a)` 的发布并永久保留；局部类型匹配失败返回 `Err`。
3. `rollback(cp_0)`：耗时 < 100 ns，将 `inf` 截断回 `12`、`body_ops` 截断回 `80`、丢弃候选 A 产生的局部警告；`Fcu::decls.sigs[cand_a]` 保持有效且可被其他线程复用；`UnitBudgets` 保留已扣减步数。
4. 尝试候选 B：若在探测期间触发了一个需要 `meta.compilation.err` 的 `comptime` 分支，由于 `in_speculative_probe() == true`，求值立即停止并返回 `SpeculativeNonReplayable`，求解器判定候选 B 不可凭试探静默消解并按候选协议处理；若候选 B 是唯一合法候选，则以 `AttemptMode::Commit` 重新进入并正式提交至 `body` 与 `warnings`。
5. 若处于 `AttemptMode::RetainCode`（例如先试探性生成某个子表达式的 `BodyIr` 与 `match_plans`，确认成功后再在词法层决定是否接入外层流）：退出时若返回 `Ok`，`body_ops_len` / `match_plans_len` / `pattern_infos_len` 不被截断，仅回滚词法与模态状态；若返回 `Err`，则连同已发射 IR 一并截断回收。

##### `LocalUndoLog` 边界情形与状态交互矩阵

为了避免复杂嵌套细化（如在 `RetainCode` 内嵌套 `Probe`、或在试探期间通过 `.ref` 变更局部变量）产生状态泄漏，下表规定了所有关键边界的精确行为：

| 边界场景 | 涉及字段 | 精确语义与回滚规则 |
|---|---|---|
| **`Probe` 嵌套在 `RetainCode` 内** | `undo.probe_depth` + `UndoCheckpoint` | 内层 `Probe` 无论成功与否都回滚全部局部变更（包括内层发射的 `body_ops`）；只有外层 `RetainCode` 自身成功退出时，才保留外层真正提交的 `BodyIr` 与 `match_plans` |
| **通过 `.ref` 写入 `let` 绑定字段** | `LocalSlot::write_version` + `input_facts` | 按 Flurry 语义，`let` 禁止重绑定名称但不禁止通过 `.ref` 写入字段；任何 `.ref` 可变写入或 `var` 整体重赋值都会递增 `LocalSlot::write_version` 并记录 `UndoOp::SetLocalSlot`，同时失效依赖旧版本的 `input_facts`；试探回滚时版本号与事实一并恢复 |
| **试探中发生 `ComptimeSlots` 变更** | `UnitElab::comptime_slots` + `slots_mark` | 编译期方法对 `self` 的值引用更新写入 `ComptimeSlots` 的局部撤销栈；回滚至 `slots_mark` 时按逆序还原旧值，绝不需要深拷贝整个编译期堆 |
| **试探中命中 `SpeculativeNonReplayable`** | `non_replayable_count` | 只要外层栈上任意活跃检查点为 `Probe`（即 `probe_depth > 0`），`in_speculative_probe()` 即为真；不可重放效应在执行前被拦下并向上冒泡，绝不会递增 `non_replayable_count` 后再回滚 |
| **流敏感窄化视图（Occurrence Typing）** | `LocalSlot::cold_extra` → `local_type_views` | 进入 `if x is T do` 分支添加的窄化类型视图与 `ptc` 词法前提同步压栈，退出分支或试探失败时随 `ptc_mark` 与 `UndoOp` 同步回滚，不污染兄弟分支 |

---

## 3. `struct Checker` 全部 264 个字段的完整处置清单

我们对 `compiler/elaboration/src/program.rs:5495–5794` 中 `struct Checker<'a, 'h>` 的**全部 264 个字段**逐一执行了静态审计，并将其唯一归入四个处置桶之一：

| 处置桶 | 字段数量 | 架构职责与所有权定位 |
|---|---:|---|
| **`Fcu`** | **97** | `Fcu` 中的共享并发表或头部后冻结表（零按线程克隆、零 `CowArc` 分叉） |
| **`PerThread`** | **5** | 极轻量线程局部执行句柄（`PerThread<'fcu>` / `ThreadScratch`） |
| **`UnitElab`** | **126** | 按 `AnalUnit` 栈分配的单元细化器（`BumpArena` 支撑，单元退出即清零重置） |
| **`DELETED`** | **36** | 被彻底淘汰的 fork/remap/merge/epoch/worker-delta/单线程 `active_*` 集合/Phase-A 水化脚手架 |
| **合计** | **264** | **100% 覆盖 `struct Checker` 全部字段（零遗漏）** |

> [!NOTE]
> 下表中的每一条字段名、原始 Rust 类型及源码行号均与 `compiler/elaboration/src/program.rs:5495–5794` 逐字对齐，作为重构期间的强制回归核对基线：迁移每删除 `Checker` 中的一个字段，必须对应核销本表中的唯一编号，不允许静默遗留或新增未分类的全局可变状态。

### 3.1 桶 A：迁入 `Fcu`（97 个字段）

本桶收录全部具备跨单元共享语义的不可变配置、单调写一次声明元数据、按需构建索引与内容寻址缓存。迁移的共同工程手法是：将 40+ 棵 `BTreeMap<OwnerId, _>` 折叠为 `DeclId(u32)` 直接索引的 `ChunkedOnceSlab` 列，将布尔标志压缩进 `DeclMeta::flags` / `DeclSigData::attrs` 位域，并将冷诊断字段移入独立冷表。

| # | 行号 | 原始字段名 | 原始类型 | 新 `Fcu` 位置与数据表示 | 迁移说明与语义边界 |
|---:|---:|---|---|---|---|
| 1 | L5497 | `declared_theory` | `crate::ptc::Context` | `Fcu::declared_theory: DeclaredPtcRoot` | 冻结的基础构造子/NormalForm PTC 理论；作为 `UnitElab::ptc` 的只读共享根 |
| 2 | L5501 | `target` | `Option<nir::target::TargetData>` | `Fcu::target: Option<TargetData>` | 不可变编译目标配置 |
| 3 | L5502 | `protocols` | `Protocols` | `Fcu::protocols: Protocols` | 不可变语言项 `DeclId`、宿主/编译期 intrinsic、六大内置包 builtin 类型 `impl` 豁免集 |
| 4 | L5509 | `package_identities` | `BTreeMap<u32, u64>` | `Fcu::packages[PackageId].semantic_id: u64` | 按 `PackageId(u16)` 直接索引的稠密 `Vec<PackageEntry>` |
| 5 | L5510 | `package` | `&'a hir::Package<'h>` | `Fcu::hir: HirStore` | 按包/按文件隔离的 `Arc<FileHir>` / `.flimg` mmap —— **彻底消除全量世界 HIR 合并** |
| 6 | L5511 | `effect_parents` | `CowArc<BTreeMap<OwnerId, OwnerId>>` | `Fcu::decls.meta[decl].parent` | 稠密 `DeclMeta` 字段（24B SoA），零 `BTreeMap` |
| 7 | L5512 | `signatures` | `CowArc<BTreeMap<OwnerId, Term>>` | `Fcu::decls.sigs[decl].sig: TermId` | 由 `AnalUnit::DeclSig(decl)` 写入 `ChunkedOnceSlab` |
| 8 | L5513 | `open_functions` | `CowArc<BTreeMap<OwnerId, open_functions::Definition>>` | `Fcu::decls.open_defs[decl]` | 由 `AnalUnit::OpenDef(decl)` 填充 |
| 9 | L5514 | `open_trait_forwarders` | `BTreeSet<OwnerId>` | `Fcu::decls.meta[decl].flags`（`IS_OPEN_TRAIT_FORWARDER`） | 稠密 `DeclMeta` 中的 1 位标志 |
| 10 | L5517 | `closed_const_regions` | `BTreeMap<OwnerId, open_functions::CheckedRegions>` | `Fcu::decls.open_defs[decl].regions` | 内联存入 `OpenDefData`（单次 Slab 查找） |
| 11 | L5521 | `generated_functions` | `generated_functions::GeneratedFunctions` | `Fcu::open_instances: OpenInstanceTable` | 内容寻址、Hole 规范化的 `OpenInstanceId(u32)`；彻底消除 `next` 计数器与重映射 |
| 12 | L5522 | `comptime_fn_local_owners` | `CowArc<BTreeSet<OwnerId>>` | `Fcu::decls.meta[decl].flags`（`COMPTIME_FN_LOCAL`） | 稠密 `DeclMeta` 中的 1 位标志 |
| 13 | L5531 | `ordinary_behavior_functions` | `Vec<n::Function>` | `Fcu::decls.open_defs[decl].ordinary_behavior_body: Option<BodyIrRef>` | 直接挂接在所属开放函数 `DeclId` 下（不再使用全局 `Vec`） |
| 14 | L5535 | `default_behavior_functions` | `BTreeSet<OwnerId>` | `Fcu::decls.open_defs[decl].has_default_behavior: bool` | `OpenDefData` 上的标志位 |
| 15 | L5543 | `refinements` | `nir::refinements::Refinements` | `Fcu::refinements: RefinementPool` | 64 路分片、无锁读的精化谓词驻留池 |
| 16 | L5548 | `interface_signatures` | `CowArc<BTreeMap<OwnerId, Term>>` | `Fcu::decls.sigs[decl].interface_sig: TermId` | 由 `AnalUnit::DeclSig` / `TraitHeader` 填充 |
| 17 | L5549 | `self_types` | `CowArc<BTreeMap<OwnerId, Term>>` | `Fcu::decls.sigs[decl].self_ty: TermId` | 稠密 `DeclSigData` 字段 |
| 18 | L5550 | `self_containers` | `CowArc<BTreeMap<OwnerId, OwnerId>>` | `Fcu::decls.meta[decl].parent` | 复用稠密 `DeclMeta::parent` |
| 19 | L5551 | `trait_memberships` | `CowArc<HashMap<OwnerId, Vec<OwnerId>>>` | `Fcu::decls.traits[trait_decl].members: SliceId` | `TraitHeaderData` 上的稠密驻留切片 |
| 20 | L5553 | `member_phases` | `CowArc<BTreeMap<OwnerId, n::TraitPhase>>` | `Fcu::decls.meta[decl].flags`（2 位 `TraitPhase`） | 稠密 `DeclMeta` 中的 2 位枚举域（Runtime / Comptime / Both） |
| 21 | L5554 | `packed_structs` | `BTreeMap<OwnerId, n::PackedMode>` | `Fcu::decls.nominals[decl].packed_mode` | `NominalHeaderData` 上的内联字段 |
| 22 | L5555 | `packed_struct_sources` | `BTreeMap<OwnerId, n::SourceRange>` | `Fcu::decls.cold_diag[decl].packed_attr_span` | 冷诊断边表 |
| 23 | L5557 | `validated_bit_packed_instances` | `HashSet<(DeclarationId, Vec<Term>)>` | `Fcu::comptime_memo.validated_bit_packed` | 按 `(DeclId, SliceId)`（`TermId` 切片）键控的分片并发集合 |
| 24 | L5561 | `warnings` | `Vec<Warning>` | `Fcu::diags: DiagnosticStore` | 按 `AnalUnit` 隔离的警告向量，报告阶段确定性排序 |
| 25 | L5562 | `volatile_storage` | `n::VolatileStorage` | `Fcu::decls.nominals[decl].volatile_mask` / `statics[decl].volatile` | 按声明组织的稠密标志/位掩码 |
| 26 | L5563 | `layout_alignments` | `n::LayoutAlignments` | `Fcu::decls.nominals[decl].explicit_align` | `NominalHeaderData` 上的内联字段 |
| 27 | L5573 | `pattern_stable_cases` | `BTreeSet<OwnerId>` | `Fcu::decls.meta[decl].flags`（`PATTERN_STABLE_CASE`） | `DeclMeta` 中的 1 位标志 |
| 28 | L5574 | `intrinsic_enums` | `BTreeSet<OwnerId>` | `Fcu::decls.meta[decl].flags`（`INTRINSIC_ENUM`） | `DeclMeta` 中的 1 位标志 |
| 29 | L5575 | `direct_passing_effects` | `BTreeMap<OwnerId, bool>` | `Fcu::decls.meta[decl].flags`（`DIRECT_PASSING_EFFECT`） | `DeclMeta` 中的 1 位标志 |
| 30 | L5576 | `inherited_pure_methods` | `BTreeSet<OwnerId>` | `Fcu::decls.sigs[decl].attrs`（`INHERITED_PURE`） | `DeclSigData` 中的 1 位标志 |
| 31 | L5577 | `quote_fn_template_flags` | `BTreeMap<OwnerId, QuoteFnTemplateFlags>` | `Fcu::decls.generators[decl].quote_flags` | 存入 `GeneratorData` |
| 32 | L5578 | `checked_quote_fn_arms` | `BTreeMap<OwnerId, CheckedQuoteFnArm>` | `Fcu::decls.generators[arm_decl].quote_arm` | 由 `AnalUnit::CodeGenerator(arm_decl)` 填充 |
| 33 | L5579 | `quote_fn_arms_by_template` | `BTreeMap<OwnerId, Vec<OwnerId>>` | `Fcu::decls.generators[tmpl_decl].arms: SliceId` | 按模板 `DeclId` 从 `HirStore` 预建索引 |
| 34 | L5580 | `checked_pattern_functions` | `BTreeMap<OwnerId, n::Function>` | `Fcu::decls.bodies[decl]`（经 `BodyIrRef`） | 由 `AnalUnit::FnBody(decl)` 填充 |
| 35 | L5582 | `pattern_fn_arm_targets` | `BTreeMap<OwnerId, OwnerId>` | `Fcu::decls.meta[arm_decl].parent` | 复用稠密 `DeclMeta::parent` |
| 36 | L5583 | `internal_return_empty_replacements` | `BTreeMap<(u32, u32), DeclarationId>` | `Fcu::decls.bodies[decl]` / `BodyIr::return_empty_replacements` | 收拢进单个 `BodyIr` 作用域（不再维护全包映射！） |
| 37 | L5584 | `definition_attributes` | `n::DefinitionAttributes` | `Fcu::decls.sigs[decl].attrs` | `DeclSigData` 上的稠密位标志 + 可选冷属性切片 |
| 38 | L5585 | `member_attributes` | `CowArc<n::MemberAttributes>` | `Fcu::decls.sigs[member_decl].attrs` | 与 `DeclSigData::attrs` 统一存储 |
| 39 | L5586 | `attribute_demands` | `attributes::Demands` | `Fcu::decls.sigs[decl].attr_demands` | 由 `AnalUnit::DeclSig` / `PackageAttributes` 填充 |
| 40 | L5592 | `checked_traits` | `Arc<interfaces::CheckedTraits>` | `Fcu::decls.traits: ChunkedOnceSlab<TraitHeaderData>` | 按 Trait 组织的稠密 Slab，由 `AnalUnit::TraitHeader` 填充 |
| 41 | L5593 | `checked_implementations` | `TrackedImplementations` | `Fcu::decls.impls: ChunkedOnceSlab<ImplHeaderData>` | 按 Impl 组织的稠密 Slab，由 `AnalUnit::ImplHeader` 填充；彻底消除 `TrackedImplementations` 与 `SharedVec` 快照 |
| 42 | L5601 | `observed_associated_types` | `n::ObservedAssociatedTypes` | `Fcu::comptime_memo.observed_assoc_types` | 带冲突检测的分片并发映射 `(TermId, DeclId, SliceId) -> TermId` |
| 43 | L5603 | `associated_initializers` | `CowArc<BTreeMap<(DeclarationId, DeclarationId), AssociatedRecipe>>` | `Fcu::decls.assoc_recipes[assoc_decl]` | 直接按关联成员 `DeclId` 索引（消除二元组 `BTreeMap`） |
| 44 | L5604 | `implementation_relationships` | `CowArc<BTreeMap<DeclarationId, DeclarationId>>` | `Fcu::decls.impls[impl_decl].trait_id` | `ImplHeaderData` 上的直接字段 |
| 45 | L5605 | `complementary_associated` | `Vec<((DeclarationId, DeclarationId), AssociatedRecipe)>` | `Fcu::decls.impls[impl_decl].complementary_assocs` | 挂接于所属 `ImplHeaderData`（不再是全局 `Vec`） |
| 46 | L5610 | `associated_definition_equations` | `CowArc<BTreeMap<DeclarationId, Vec<(Term, Term)>>>` | `Fcu::decls.impls[impl_decl].assoc_equations: SliceId` | `ImplHeaderData` 上驻留的 `(TermId, TermId)` 切片 |
| 47 | L5611 | `associated_signature_values` | `CowArc<BTreeMap<OwnerId, n::Expr>>` | `Fcu::decls.assoc_recipes[decl].sig_val: TermId` | `AssociatedRecipeData` 上驻留的常量 `TermId` |
| 48 | L5612 | `implementation_index` | `crate::implementation::Index` | `Fcu::impl_index: FrozenImplIndex` | 头部索引 SwissTable `(TraitId, Head) -> [DeclId]` + `BlanketList` |
| 49 | L5613 | `named_implementations` | `CowArc<BTreeMap<DeclarationId, NamedImplInfo>>` | `Fcu::decls.impls[impl_decl].named_info` + `ModuleTree::export_slot` | 显式存于 `ExportSlot(Mod, Name)`，绝不进入 `FrozenImplIndex` |
| 50 | L5615 | `tracked_build_keys` | `BTreeSet<String>` | `Fcu::build_config: BuildConfigTracker` | 按包并发键集合 + `Dependee::BuildConfigKey` 依赖边 |
| 51 | L5616 | `trait_parameter_types` | `CowArc<BTreeMap<OwnerId, Vec<Term>>>` | `Fcu::decls.traits[decl].param_types: SliceId` | `TraitHeaderData` 上驻留的 `Slice<TermId>` |
| 52 | L5617 | `parameter_domain_owners` | `CowArc<HashMap<DeclarationId, OwnerId>>` | `Fcu::decls.meta[param_decl].parent` | 复用稠密 `DeclMeta::parent` |
| 53 | L5619 | `inherent_index` | `crate::implementation::InherentIndex` | `Fcu::inherent_index: FrozenInherentIndex` | 头部索引 SwissTable `(TypeHead, SymId) -> [DeclId]` |
| 54 | L5620 | `type_parameters` | `TypeParametersMap` | `Fcu::decls.sigs[decl].type_params: SliceId` | `DeclSigData` 上驻留的 `Slice<DeclId>` |
| 55 | L5621 | `normal_parameters` | `CowArc<BTreeMap<OwnerId, Vec<(DeclarationId, LocalId, Term)>>>` | `Fcu::decls.sigs[decl].normal_params: SliceId` | `DeclSigData` 上驻留的切片 |
| 56 | L5625 | `lexical_input_domains` | `CowArc<BTreeMap<DeclarationId, Term>>` | `Fcu::decls.sigs[param_decl].sig: TermId` | 参数 `DeclId` 对应的直接 `DeclSigData` 条目 |
| 57 | L5626 | `lexical_input_plans` | `CowArc<BTreeMap<OwnerId, LexicalInputPlan>>` | `Fcu::decls.sigs[decl].lexical_plan` | 由 `AnalUnit::DeclSig` 填充 |
| 58 | L5627 | `lexical_source_protocols` | `lexical_inputs::SourceProtocolIndex<'a, 'h>` | `Fcu::hir.protocol_index` | `HirStore` 内不可变的按文件 HIR 协议索引 |
| 59 | L5638 | `signature_domains` | `CowArc<BTreeMap<OwnerId, Vec<(Sort, Option<Term>)>>>` | `Fcu::decls.sigs[decl].param_domains: SliceId` | 由 `AnalUnit::DeclSig` 填充 |
| 60 | L5641 | `requirements` | `CowArc<BTreeMap<OwnerId, Vec<n::TypePredicate>>>` | `Fcu::decls.sigs[decl].requirements: SliceId` | `DeclSigData` 上驻留的类型谓词切片 |
| 61 | L5642 | `result_guarantees` | `CowArc<BTreeMap<OwnerId, (DeclarationId, Vec<n::TypePredicate>)>>` | `Fcu::decls.sigs[decl].result_guarantees` | 内联存于 `DeclSigData` |
| 62 | L5643 | `program_requirements` | `CowArc<BTreeMap<OwnerId, Vec<&'h Expr<'h>>>>` | `Fcu::hir.item_contracts(decl).requires` | 直接从不可变 `FileHir` 读取（零复制到 `Fcu` 映射！） |
| 63 | L5644 | `program_postconditions` | `CowArc<BTreeMap<OwnerId, Vec<&'h Expr<'h>>>>` | `Fcu::hir.item_contracts(decl).ensures` | 直接从不可变 `FileHir` 读取 |
| 64 | L5645 | `program_decreases` | `CowArc<BTreeMap<OwnerId, Vec<&'h Expr<'h>>>>` | `Fcu::hir.item_contracts(decl).decreases` | 直接从不可变 `FileHir` 读取 |
| 65 | L5646 | `program_outcomes` | `CowArc<BTreeMap<OwnerId, (hir::OutcomeExpr<'h>, Span)>>` | `Fcu::hir.item_contracts(decl).outcomes` | 直接从不可变 `FileHir` 读取 |
| 66 | L5647 | `contract_boundaries` | `BTreeMap<DeclarationId, n::ContractBoundary>` | `Fcu::decls.contracts[decl].boundary` | 冷 Slab，由 `AnalUnit::DeclSig` / `FnBody` 填充 |
| 67 | L5648 | `safety_contracts` | `n::SafetyContracts` | `Fcu::decls.contracts[decl].safety` + `BodyIr::safety_sites` | 安全等级与 `decreases` 存于 `ContractData`；逐站点谓词角色与标签收拢入 `BodyIr` |
| 68 | L5651 | `spec_functions` | `BTreeMap<OwnerId, n::Function>` | `Fcu::decls.bodies[decl]`（`BodyIrRef`） | `spec fn` 作为带 `IS_SPEC` 标志的普通 `AnalUnit::FnBody(decl)` 统一处理 |
| 69 | L5653 | `checked_runtime_functions` | `CowArc<BTreeMap<OwnerId, Arc<n::Function>>>` | `Fcu::decls.bodies[decl]`（`AtomicBodyRef`） | 由 `AnalUnit::FnBody(decl)` 填充；`luna check` 中 `FnVerify` 后即刻丢弃 |
| 70 | L5657 | `capabilities` | `CowArc<BTreeMap<OwnerId, Vec<n::TraitRequirement>>>` | `Fcu::decls.sigs[decl].capabilities: SliceId` | `DeclSigData` 上驻留的切片 |
| 71 | L5667 | `defaults` | `CowArc<BTreeMap<OwnerId, Vec<Option<n::Expr>>>>` | `Fcu::decls.sigs[decl].defaults` | `DeclSigData` 上的默认参数 `BodyIrRef` / 常量 `TermId` 切片 |
| 72 | L5671 | `template_code_values` | `CowArc<BTreeMap<(u32, u32), Arc<cmtt::ExpressionCode>>>` | `Fcu::comptime_memo.template_codes` | 按 `(DeclId, ItemLocalId)` 键控的分片并发表 |
| 73 | L5674 | `pattern_generators` | `CowArc<BTreeMap<OwnerId, PatternGenerator>>` | `Fcu::decls.generators[decl]` | 由 `AnalUnit::PatternGenerator(decl)` 填充 |
| 74 | L5675 | `code_generators` | `CowArc<BTreeMap<OwnerId, cmtt::Generator>>` | `Fcu::decls.generators[decl]` | 由 `AnalUnit::CodeGenerator(decl)` 填充 |
| 75 | L5677 | `data_consumers` | `CowArc<BTreeMap<OwnerId, cmtt::Generator<Term>>>` | `Fcu::decls.generators[decl]` | 由 `AnalUnit::DataConsumer(decl)` 填充 |
| 76 | L5683 | `code_packet_nominals` | `BTreeSet<DeclarationId>` | `Fcu::decls.meta[decl].flags`（`CODE_PACKET_NOMINAL`） | `DeclMeta` 中的 1 位标志 |
| 77 | L5684 | `computed_scalar_packets` | `BTreeSet<DeclarationId>` | `Fcu::decls.meta[decl].flags`（`COMPUTED_SCALAR_PACKET`） | `DeclMeta` 中的 1 位标志 |
| 78 | L5709 | `completed_aliases` | `HashMap<aliases::Application, Arc<CompletedType>>` | `Fcu::comptime_memo.alias_apps` | 64 路分片并发映射 `(DeclId, SliceId) -> TermId` |
| 79 | L5712 | `abstract_alias_types` | `BTreeSet<DeclarationId>` | `Fcu::decls.aliases[decl].is_abstract` | `AliasDefData` 上的内联布尔值 |
| 80 | L5713 | `alias_scopes` | `CowArc<BTreeMap<OwnerId, Option<OwnerId>>>` | `Fcu::decls.aliases[decl].scope` | `AliasDefData` 上的内联 `Option<DeclId>` |
| 81 | L5725 | `constants` | `CowArc<BTreeMap<OwnerId, n::Expr>>` | `Fcu::decls.consts[decl]: ConstValData` | 驻留 `{ ty: TermId, val: TermId }`，由 `AnalUnit::ConstVal` 填充 |
| 82 | L5752 | `structs` | `TrackedMap<DeclarationId, n::Struct>` | `Fcu::decls.nominals[decl]`（`NominalHeaderData::Struct`） | 稠密 Slab，由 `AnalUnit::NominalHeader` 填充；彻底消除 `TrackedMap` |
| 83 | L5753 | `statics` | `TrackedMap<OwnerId, n::Static>` | `Fcu::decls.statics[decl]` | 稠密 Slab，由 `AnalUnit::StaticDecl` 填充 |
| 84 | L5755 | `newtypes` | `TrackedMap<DeclarationId, Newtype>` | `Fcu::decls.nominals[decl]`（`NominalHeaderData::Newtype`） | 稠密 Slab，由 `AnalUnit::NominalHeader` 填充 |
| 85 | L5756 | `alias_contracts` | `TrackedMap<DeclarationId, type_aliases::Contract>` | `Fcu::decls.aliases[decl].contract` | 稠密 Slab，由 `AnalUnit::AliasDef` 填充 |
| 86 | L5757 | `enums` | `TrackedMap<DeclarationId, n::Enum>` | `Fcu::decls.nominals[decl]`（`NominalHeaderData::Enum`） | 稠密 Slab，由 `AnalUnit::NominalHeader` 填充 |
| 87 | L5763 | `runtime_domains` | `BTreeMap<nir::RuntimeId, Term>` | `Fcu::runtime_origins`（全局）+ `UnitElab::runtime_origins`（局部） | 拆分治理：全局源在 `Fcu` 驻留；局部源严格限制在 `UnitElab` 内部 |
| 88 | L5764 | `global_runtime_origin_ids` | `HashMap<GlobalRuntimeOrigin, RuntimeId>` | `Fcu::runtime_origins.by_origin` | 分片内容寻址驻留器（确定性 `RuntimeId`，零竞态） |
| 89 | L5765 | `global_runtime_deliveries` | `BTreeMap<nir::RuntimeId, n::Expr>` | `Fcu::runtime_origins.deliveries` | 按全局 `RuntimeId` 直接索引的稠密 Slab |
| 90 | L5773 | `package_metadata` | `CowArc<BTreeMap<u64, n::PackageMetadata>>` | `Fcu::packages[PackageId].metadata` | 稠密 `Vec<PackageEntry>` |
| 91 | L5774 | `declaration_paths` | `Arc<OnceLock<Arc<BTreeMap<DeclarationId, CanonicalDeclarationPath>>>>` | `Fcu::decls.cold_diag[decl].canonical_path` | 按需逐声明从 `ModuleTree` + `DeclMeta::name` 惰性计算（消除全量世界 `BTreeMap`！） |
| 92 | L5777 | `short_name_counts` | `Arc<OnceLock<BTreeMap<String, usize>>>` | `Fcu::decls.cold_short_names` | 惰性冷诊断消歧器（仅在真正打印诊断时按需构建） |
| 93 | L5778 | `clause_param_names` | `Arc<OnceLock<BTreeMap<DeclarationId, (String, Span)>>>` | `Fcu::decls.meta[param_decl].name` + `cold_diag[param_decl].span` | 已按 `DeclId` 稠密存放，不再另建映射 |
| 94 | L5780 | `alias_type_views` | `CowArc<BTreeMap<OwnerId, Vec<Term>>>` | `Fcu::decls.aliases[decl].type_views: SliceId` | `AliasDefData` 上驻留的切片 |
| 95 | L5781 | `reflection_spans` | `n::ReflectionSpans` | `Fcu::decls.cold_diag[decl].reflection_span` | 冷诊断/反射边表 |
| 96 | L5782 | `verified_upstream_packages` | `CowArc<BTreeSet<u64>>` | `Fcu::packages[PackageId].is_verified_upstream: bool` | `PackageEntry` 上的不可变标志（从 `.flimg` 加载的包恒为 `true`） |
| 97 | L5788 | `pre_world_pure_memo` | `required::PreWorldPureMemo` | `Fcu::comptime_memo.pure_calls` | 统一的分片 `ComptimeMemoTable`，按 `(DeclId, SliceId) -> TermId` 键控（取代旧 L1+L2 割裂缓存！） |

*（桶 A `Fcu` 精确计数 = **97 个字段**。）*

### 3.2 桶 B：迁入 `PerThread<'fcu>`（5 个字段）

本桶仅保留真正属于“当前正在执行的工作线程”而非“某个具体声明或函数体”的 5 项轻量状态，全部收纳在 64 字节的 `PerThread<'fcu>` 或 64 字节对齐的 `ThreadScratch` 中：

| # | 行号 | 原始字段名 | 原始类型 | 新 `PerThread<'fcu>` 位置 | 迁移说明与语义边界 |
|---:|---:|---|---|---|---|
| 98 | L5728 | `active_required` | `BTreeSet<(n::LocalId, required::RootKind)>` | `PerThread::scratch.active_comptime_frames` | 每线程编译期重入调用栈（`SmallVec`），检测单线程内递归求值 |
| 99 | L5736 | `required_steps` | `u64` | `PerThread::stats.comptime_steps`（+ 单元级预算） | 每线程累计工作量记账；试探回滚时绝不退还 |
| 100 | L5784 | `incremental_jobs` | `Option<usize>` | `Fcu::scheduler.num_threads()` / `PerThread::tid` | 线程池并发度配置；`1..=N` 统一走单条无分歧代码路径 |
| 101 | L5565 | `active_body_declaration` | `Option<DeclarationId>` | `PerThread::active_unit` | 打包的 64 位 `AnalUnit`，精确标识本线程当前正在驱动的单元 |
| 102 | L5566 | `active_implicit_call_site` | `Option<ImplicitCallSite>` | `PerThread::scratch.implicit_call_site` | 活跃调用期间用于 `ImplicitPassing` 的瞬态源码位置游标 |

*（桶 B `PerThread<'fcu>` 精确计数 = **5 个字段**。）*

### 3.3 桶 C：迁入 `UnitElab<'pt>`（126 个字段）

下表所列全部 126 个字段均为某个 `AnalUnit` 细化期间的瞬态局部状态：它们栈分配于 `UnitElab<'pt>` 之中，由该单元租借的 `BumpArena` 支撑，试探期间严格通过 `LocalUndoLog` 实现 `O(Δ)` 局部回滚，并在单元完成瞬间随 `UnitElab` 销毁而彻底释放（零跨函数残留、零全局锁）：

| # | 行号 | 原始字段名 | 原始类型 | 新 `UnitElab<'pt>` 位置 | 迁移说明与语义边界 |
|---:|---:|---|---|---|---|
| 103 | L5500 | `delivered_types` | `BTreeMap<LocalId, (Arc<Term>, Span)>` | `UnitElab::pending_uses.delivered_types` | 在当前单元结束时就地准入校验（彻底取消全包后置准入遍历！） |
| 104 | L5505 | `comptime_callee_result` | `Option<hir::HirId>` | `UnitElab::modal.comptime_callee_result` | 瞬态编译期调用表达式游标 |
| 105 | L5506 | `operand_scope` | `Option<scoped_operands::Scope>` | `UnitElab::control.operand_scope` | 作用域操作数生命周期帧 |
| 106 | L5508 | `structural_result_context` | `Option<(HirId, InputContext)>` | `UnitElab::modal.structural_result_context` | 精确调用表达式的局部结构化结果上下文 |
| 107 | L5516 | `observing_call_results` | `BTreeSet<OwnerId>` | `UnitElab::open_state.observing_call_results` | 单元内调用结果观察重入集合（`SmallVec`） |
| 108 | L5518 | `open_instantiation_depth` | `usize` | `UnitElab::open_state.instantiation_depth: u16` | 嵌套开放函数特化递归深度守卫 |
| 109 | L5519 | `open_instance` | `Option<Arc<InstanceKey>>` | `UnitElab::open_state.current_instance: Option<OpenInstanceId>` | 细化 `AnalUnit::OpenInstance` 时的 4B 句柄 |
| 110 | L5520 | `open_instance_capabilities` | `Option<Vec<TraitRequirement>>` | `UnitElab::open_state.capabilities` | Bump 分配的当前实例能力切片 |
| 111 | L5523 | `local_type_bindings` | `BTreeMap<OwnerId, LocalId>` | `UnitElab::local_defs.type_bindings` | 块局部类型声明 -> `LocalIdx` |
| 112 | L5524 | `local_def_template_bindings` | `BTreeMap<LocalId, OwnerId>` | `UnitElab::local_defs.template_bindings` | 块局部模板 `LocalIdx` -> `DeclId` |
| 113 | L5525 | `local_def_clause_captures` | `BTreeMap<LocalId, DeclarationId>` | `UnitElab::local_defs.clause_captures` | 块局部子句捕获 `LocalIdx` -> `DeclId` |
| 114 | L5526 | `local_def_clause_capture_locals` | `BTreeMap<DeclarationId, LocalId>` | `UnitElab::local_defs.clause_capture_locals` | 当前单元内的反向捕获映射 |
| 115 | L5527 | `local_def_capture_types` | `BTreeMap<LocalId, Term>` | `UnitElab::local_defs.capture_types` | 捕获 `LocalIdx` -> `TermId` |
| 116 | L5528 | `local_def_instantiations` | `Vec<LocalDefInstantiation>` | `UnitElab::local_defs.instantiations` | 单元完成时一次性提交至 `BodyIr` / `Fcu::decls` |
| 117 | L5529 | `published_local_implementations` | `Vec<n::Implementation>` | `UnitElab::local_defs.local_impl_overlay` | 作用域局部 `impl` 覆层；**永不修改 `Fcu::impl_index`** |
| 118 | L5530 | `published_local_method_templates` | `BTreeMap<DeclarationId, OwnerId>` | `UnitElab::local_defs.method_templates` | 仅作用于本单元局部 `impl` 方法 |
| 119 | L5532 | `checking_open_behavior` | `bool` | `UnitElab::modal.flags`（`CHECKING_OPEN_BEHAVIOR`） | `UnitModalFlags` 中的 1 位标志 |
| 120 | L5533 | `in_unreachable_open_code` | `bool` | `UnitElab::modal.flags`（`IN_UNREACHABLE_OPEN`） | `UnitModalFlags` 中的 1 位标志 |
| 121 | L5534 | `checking_default_behavior` | `bool` | `UnitElab::modal.flags`（`CHECKING_DEFAULT_BEHAVIOR`） | `UnitModalFlags` 中的 1 位标志 |
| 122 | L5536 | `describing_open_spread` | `bool` | `UnitElab::modal.flags`（`DESCRIBING_OPEN_SPREAD`） | `UnitModalFlags` 中的 1 位标志 |
| 123 | L5537 | `describing_open_call` | `bool` | `UnitElab::modal.flags`（`DESCRIBING_OPEN_CALL`） | `UnitModalFlags` 中的 1 位标志 |
| 124 | L5538 | `ordinary_behavior_inputs` | `LocalBindings<Term>` | `UnitElab::open_state.behavior_inputs` | 按 `LocalIdx` 索引的稠密 `Vec<Option<TermId>>` |
| 125 | L5539 | `open_loop_transfers` | `BTreeMap<LocalId, LoopTransfers>` | `UnitElab::open_state.loop_transfers` | 按单元局部循环 `LocalIdx` 索引 |
| 126 | L5540 | `pending_default_stability` | `Vec<StableObservation>` | `UnitElab::stability` | 在单元结束时就地校验（无全局清空/重映射） |
| 127 | L5541 | `pending_predicate_stability` | `Vec<StableObservation>` | `UnitElab::stability` | 在单元结束时就地校验 |
| 128 | L5544 | `definition_refinements` | `refinements::DefinitionRefinements` | `UnitElab::pending_uses.def_refinements` | 单元局部精化绑定与行为值 |
| 129 | L5545 | `refinement_subjects` | `Vec<Term>` | `UnitElab::pending_uses.refinement_subjects` | 活跃精化主体 `TermId` 栈 |
| 130 | L5546 | `pending_refinements` | `Vec<refinements::Pending>` | `UnitElab::pending_uses.pending_refinements` | 在单元完成前清偿 |
| 131 | L5547 | `executable_refinement_owner` | `Option<OwnerId>` | `UnitElab::modal.exec_refinement_owner` | 当前可执行精化所属 `Option<DeclId>` |
| 132 | L5558 | `warned_bit_packed_instances` | `UndoHashSet<(DeclarationId, Vec<Term>)>` | `UnitElab::warnings`（局部去重，经 `UndoCheckpoint` 截断） | 彻底消除全局 `UndoHashSet` |
| 133 | L5559 | `warned_unreachable_match_arms` | `UndoBTreeSet<(Option<DeclarationId>, SourceRange)>` | `UnitElab::warnings`（局部去重，经 `UndoCheckpoint` 截断） | 彻底消除全局 `UndoBTreeSet` |
| 134 | L5564 | `match_plans` | `UndoMatchPlans` | `UnitElab::body.match_plans: Vec<MatchPlan>` | 直接存入单函数 `BodyIr`；`O(1)` 回滚仅需 `Vec::truncate`！彻底消除 `UndoMatchPlans` |
| 135 | L5567 | `list_pattern_infos` | `UndoBTreeMap<LocalId, ListPatternInfo>` | `UnitElab::body.pattern_infos` | 按函数体稠密边表；`O(1)` 回滚仅需 `Vec::truncate`！彻底消除 `UndoBTreeMap` |
| 136 | L5568 | `range_pattern_infos` | `UndoBTreeMap<LocalId, RangePatternInfo>` | `UnitElab::body.pattern_infos` | 同上 —— 彻底消除 `UndoBTreeMap` |
| 137 | L5570 | `bitvec_pattern_infos` | `UndoBTreeMap<LocalId, BitVecPatternInfo>` | `UnitElab::body.pattern_infos` | 同上 —— 彻底消除 `UndoBTreeMap` |
| 138 | L5572 | `case_pattern_infos` | `UndoBTreeMap<LocalId, CasePatternInfo>` | `UnitElab::body.pattern_infos` | 同上 —— 彻底消除 `UndoBTreeMap` |
| 139 | L5587 | `allow_packed_pointer_projection` | `bool` | `UnitElab::modal.flags`（`ALLOW_PACKED_PTR_PROJ`） | `UnitModalFlags` 中的 1 位标志 |
| 140 | L5588 | `unsafe_depth` | `usize` | `UnitElab::modal.unsafe_depth: u16` | 嵌套 `unsafe { ... }` 块深度计数 |
| 141 | L5590 | `checking_method_contract` | `bool` | `UnitElab::modal.flags`（`CHECKING_METHOD_CONTRACT`） | `UnitModalFlags` 中的 1 位标志 |
| 142 | L5591 | `pending_contract_projections` | `Vec<interfaces::PendingProjection>` | `UnitElab::pending_uses.contract_projections` | 在 `DeclSig` / `ImplHeader` 单元结束时清偿 |
| 143 | L5607 | `selected_associated_initializer` | `Option<(DeclarationId, DeclarationId)>` | `UnitElab::modal.selected_assoc_init` | 当前选中的关联初始化器游标 |
| 144 | L5609 | `declaration_projection_depth` | `usize` | `UnitElab::modal.projection_depth: u16` | 关联投影递归深度守卫 |
| 145 | L5614 | `mounted_named_impls` | `BTreeMap<DeclarationId, String>` | `UnitElab::local_defs.mounted_named_impls` | 本单元词法可见的 `impl use` 命名挂载 |
| 146 | L5618 | `nominal_input_prefixes` | `BTreeMap<DeclarationId, Term>` | `UnitElab::pending_uses.nominal_input_prefixes` | 细化 `AnalUnit::NominalHeader` 期间的活动望远镜前缀（绝不未完成就发布！） |
| 147 | L5624 | `normal_input_prefixes` | `BTreeMap<OwnerId, Vec<(DeclId, LocalId, Term)>>` | `UnitElab::pending_uses.normal_input_prefixes` | 细化 `AnalUnit::DeclSig` 期间的活动签名前缀（绝不泄漏至 `Fcu`！） |
| 148 | L5628 | `lexical_dependency_steps` | `usize` | `UnitElab::budgets.lexical_dep_steps: u32` | 单元私有燃料计数器（永不退还） |
| 149 | L5629 | `callable_type_inputs` | `BTreeMap<LocalId, Option<StagedParameter>>` | `UnitElab::local_extras`（经 `LocalSlot::cold_extra` 索引） | 每局部变量分阶段可调用元数据 |
| 150 | L5631 | `open_staged_locals` | `BTreeSet<LocalId>` | `UnitElab::locals[idx].flags`（`OPEN_STAGED`） | 稠密 `LocalSlot` 中的 1 位标志 |
| 151 | L5633 | `open_member_locals` | `BTreeSet<LocalId>` | `UnitElab::locals[idx].flags`（`OPEN_MEMBER`） | 稠密 `LocalSlot` 中的 1 位标志 |
| 152 | L5635 | `open_pending_callables` | `BTreeMap<LocalId, (usize, Option<Term>)>` | `UnitElab::local_extras`（经 `LocalSlot::cold_extra` 索引） | 低频开放可调用对象的元数/返回类型提示 |
| 153 | L5637 | `pending_initializer` | `Option<(OwnerId, bool)>` | `UnitElab::modal.pending_initializer` | 活跃初始化器观察游标 |
| 154 | L5639 | `default_input_scope` | `Option<RetainedDomains>` | `UnitElab::control.default_input_scope` | 默认实参检查期间保留的参数域 |
| 155 | L5640 | `default_input_owner` | `Option<OwnerId>` | `UnitElab::control.default_input_owner` | 默认实参检查期间所属 `DeclId` |
| 156 | L5649 | `in_program_predicate` | `usize` | `UnitElab::modal.program_predicate_depth: u16` | `requires` / `ensures` / `asserts` 嵌套深度计数 |
| 157 | L5650 | `in_spec_context` | `usize` | `UnitElab::modal.spec_context_depth: u16` | ghost / `spec` 表达式嵌套深度计数 |
| 158 | L5655 | `old_scope` | `Option<OldScope>` | `UnitElab::control.old_scope` | 后置条件 `old(...)` 快照帧 |
| 159 | L5656 | `tactic_frame` | `Option<(SourceRange, Vec<HirId>, bool)>` | `UnitElab::control.tactic_frame` | 活跃策略证明帧 |
| 160 | L5658 | `pending_type_uses` | `Option<Vec<...>>` | `UnitElab::pending_uses.type_uses` | 单元完成时就地清偿 |
| 161 | L5659 | `signature_type_uses` | `Vec<...>` | `UnitElab::pending_uses.signature_type_uses` | 在 `AnalUnit::DeclSig` 结束时清偿 |
| 162 | L5660 | `checking_contract` | `bool` | `UnitElab::modal.flags`（`CHECKING_CONTRACT`） | `UnitModalFlags` 中的 1 位标志 |
| 163 | L5663 | `numeric_defaults` | `bool` | `UnitElab::modal.flags`（`NUMERIC_DEFAULTS`） | 始终由 `UndoCheckpoint::modal_snapshot` 自动还原 |
| 164 | L5664 | `signature_owner` | `Option<OwnerId>` | `UnitElab::owner_decl`（当 `unit == DeclSig`） | 由 `UnitElab::unit` / 嵌套签名帧隐式给出 |
| 165 | L5665 | `open_definition_needs_instance` | `bool` | `UnitElab::open_state.needs_instance: bool` | `AnalUnit::OpenDef` 完成时写入 `OpenDefData` |
| 166 | L5666 | `context` | `crate::ptc::Context` | `UnitElab::ptc: LocalPtcStack` | 叠加在不可变 `Fcu::declared_theory` 之上的词法前提栈 |
| 167 | L5668 | `locals` | `LocalBindings<Term>` | `UnitElab::locals: Vec<LocalSlot>` | 按 `LocalIdx` 索引的稠密表（零 `BTreeMap`！） |
| 168 | L5669 | `code_values` | `LocalBindings<cmtt::ExpressionCode>` | `UnitElab::local_extras`（经 `LocalSlot::cold_extra`） | 作用域 CMTT 表达式代码值 |
| 169 | L5670 | `any_result_code_locals` | `BTreeSet<LocalId>` | `UnitElab::locals[idx].flags`（`ANY_RESULT_CODE`） | 稠密 `LocalSlot` 中的 1 位标志 |
| 170 | L5672 | `pattern_codes` | `LocalBindings<PatternCode>` | `UnitElab::local_extras`（经 `LocalSlot::cold_extra`） | 作用域 CMTT 模式代码值 |
| 171 | L5673 | `pattern_quote_pending` | `Option<bool>` | `UnitElab::cmtt_state.pattern_quote_pending` | 瞬态模式引用挂起状态 |
| 172 | L5676 | `checking_constructor_operands` | `Option<(OwnerId, SourceBindings<()>)>` | `UnitElab::cmtt_state.constructor_operands` | 活跃生成器构造子操作数追踪 |
| 173 | L5678 | `data_consumer_depth` | `usize` | `UnitElab::cmtt_state.data_consumer_depth: u16` | 数据消费者嵌套深度计数 |
| 174 | L5681 | `code_method_captures` | `BTreeMap<OwnerId, Vec<(DeclId, Term)>>` | `UnitElab::cmtt_state.method_captures` | 单次调用局部捕获环境 |
| 175 | L5682 | `code_method_targets` | `BTreeMap<OwnerId, OwnerId>` | `UnitElab::cmtt_state.method_targets` | 单次调用局部方法目标 |
| 176 | L5685 | `generator_data` | `BTreeMap<LocalId, Option<n::Expr>>` | `UnitElab::cmtt_state.generator_data` | 生成器符号数据帧 |
| 177 | L5686 | `generator_cells` | `BTreeMap<LocalId, (n::Expr, GeneratorCell)>` | `UnitElab::cmtt_state.generator_cells` | 生成器可变单元存储（由 `LocalUndoLog` 精确回滚） |
| 178 | L5687 | `checking_code_generator` | `bool` | `UnitElab::modal.flags`（`CHECKING_CODE_GENERATOR`） | `UnitModalFlags` 中的 1 位标志 |
| 179 | L5690 | `observing_factory_bodies` | `BTreeSet<OwnerId>` | `UnitElab::cmtt_state.observing_factories` | 单元内工厂函数体观察重入守卫 |
| 180 | L5691 | `generator_schema_step` | `Option<constants::SchemaStep>` | `UnitElab::cmtt_state.schema_step` | 生成器模式步进游标 |
| 181 | L5692 | `generator_layouts` | `Option<BTreeMap<DeclarationId, n::Struct>>` | `UnitElab::cmtt_state.generator_layouts` | 单元局部生成器结构体布局暂存 |
| 182 | L5695 | `generator_schema_invalidated` | `bool` | `UnitElab::cmtt_state.schema_invalidated` | 跨帧传播符号写入失效标记 |
| 183 | L5696 | `abstract_code_dependencies` | `BTreeMap<LocalId, BTreeSet<LocalId>>` | `UnitElab::cmtt_state.abstract_code_deps` | 单元内抽象代码依赖边 |
| 184 | L5697 | `in_code_body` | `bool` | `UnitElab::modal.flags`（`IN_CODE_BODY`） | `UnitModalFlags` 中的 1 位标志 |
| 185 | L5698 | `inline_selection` | `Option<(HirId, usize)>` | `UnitElab::inline_state.selection` | 选中的 `inline if` / `when` / `match` 分支 |
| 186 | L5699 | `inline_match_input` | `Option<(HirId, n::Expr, Term)>` | `UnitElab::inline_state.match_input` | 活跃 `inline match` 审查目标 |
| 187 | L5700 | `in_unselected_inline` | `bool` | `UnitElab::modal.flags`（`IN_UNSELECTED_INLINE`） | `UnitModalFlags` 中的 1 位标志 |
| 188 | L5701 | `unselected_prior_negations` | `Vec<ptc::Formula>` | `UnitElab::inline_state.prior_negations` | 前序 `inline when` 分支的否定条件栈 |
| 189 | L5702 | `in_unresolved_inline_branch` | `bool` | `UnitElab::modal.flags`（`IN_UNRESOLVED_INLINE`） | `UnitModalFlags` 中的 1 位标志 |
| 190 | L5703 | `dependent_result_instantiation` | `bool` | `UnitElab::modal.flags`（`DEP_RESULT_INST`） | `UnitModalFlags` 中的 1 位标志 |
| 191 | L5704 | `dependent_signature_instantiation` | `bool` | `UnitElab::modal.flags`（`DEP_SIG_INST`） | `UnitModalFlags` 中的 1 位标志 |
| 192 | L5705 | `quote_holes` | `BTreeSet<LocalId>` | `UnitElab::locals[idx].flags`（`QUOTE_HOLE`） | 稠密 `LocalSlot` 中的 1 位标志 |
| 193 | L5706 | `code_construction_depth` | `usize` | `UnitElab::cmtt_state.construction_depth: u16` | 嵌套引用构造深度计数 |
| 194 | L5707 | `expansion_sources` | `Vec<n::ExpansionSource>` | `UnitElab::body.expansion_sources` | 存入 `BodyIr` 的单元局部宏展开出处边表（无全局 `Vec`，无 `exp_shift`！） |
| 195 | L5708 | `aliases` | `BTreeSet<OwnerId>` | `UnitElab::local_defs.local_aliases` | 当前作用域内的块局部别名声明 |
| 196 | L5714 | `alias_substitution` | `DeclarationBindings<Term>` | `UnitElab::local_defs.alias_sub` | 活跃别名参数替换表（`SmallVec`） |
| 197 | L5715 | `alias_value_bindings` | `DeclarationBindings<LocalId>` | `UnitElab::local_defs.alias_val_bindings` | 活跃别名值参数绑定 |
| 198 | L5718 | `default_template_inputs` | `DeclarationBindings<LocalId>` | `UnitElab::control.default_template_inputs` | 默认模板参数 -> `LocalIdx` |
| 199 | L5719 | `normal_default_bindings` | `DeclarationBindings<(LocalId, Term)>` | `UnitElab::control.normal_default_bindings` | 普通默认参数绑定 |
| 200 | L5720 | `definition_inputs` | `BTreeMap<DeclarationId, n::Expr>` | `UnitElab::local_defs.definition_inputs` | 活跃调用点定义输入 |
| 201 | L5722 | `forbidden_default_inputs` | `BTreeSet<DeclarationId>` | `UnitElab::control.forbidden_default_inputs` | 默认实参检查内的前向引用环守卫 |
| 202 | L5723 | `next_temporary_binding` | `u32` | `UnitElab::next_temp_local: u32` | **严格限于单元局部！** 每个 `AnalUnit` 独立从 `0` 起步；彻底消除全局计数器与 `temp_shift` |
| 203 | L5724 | `alias_expression_budget` | `usize` | `UnitElab::budgets.alias_expr_budget: u32` | 单元私有燃料计数器（永不退还） |
| 204 | L5729 | `required_entry_call` | `Option<(HirId, Span)>` | `UnitElab::modal.required_entry_call` | 活跃编译期入口调用的诊断锚点 |
| 205 | L5738 | `input_facts` | `input_facts::State` | `UnitElab::input_facts: LocalInputFacts` | 参数/精化/特化事实（由 `LocalUndoLog` 精确回滚） |
| 206 | L5739 | `in_required_comptime` | `bool` | `UnitElab::modal.flags`（`IN_REQUIRED_COMPTIME`） | `UnitModalFlags` 中的 1 位标志 |
| 207 | L5740 | `in_staged_input` | `bool` | `UnitElab::modal.flags`（`IN_STAGED_INPUT`） | `UnitModalFlags` 中的 1 位标志 |
| 208 | L5741 | `preparing_inputs` | `Option<InputPreparation>` | `UnitElab::control.preparing_inputs` | 活跃调用实参路由帧 |
| 209 | L5742 | `pending_spread_inputs` | `BTreeMap<LocalId, PendingPacket>` | `UnitElab::local_extras`（经 `LocalSlot::cold_extra`） | 挂起的变参展开数据包 |
| 210 | L5743 | `observing_type` | `bool` | `UnitElab::modal.flags`（`OBSERVING_TYPE`） | `UnitModalFlags` 中的 1 位标志 |
| 211 | L5744 | `control` | `control::Context` | `UnitElab::control: ControlFrameStack` | 返回目标、循环栈、break/continue 目标 |
| 212 | L5745 | `optional_branch_probe_budget` | `usize` | `UnitElab::budgets.optional_probe_budget: u32` | 单元私有燃料计数器（永不退还） |
| 213 | L5746 | `probing_optional_branch` | `bool` | `UnitElab::modal.flags`（`PROBING_OPT_BRANCH`） | `UnitModalFlags` 中的 1 位标志 |
| 214 | L5747 | `optional_target_probe` | `Option<HirId>` | `UnitElab::modal.optional_target_probe` | 活跃可选分支试探 HIR 锚点 |
| 215 | L5748 | `effect_environment` | `Option<Vec<effects::Operation>>` | `UnitElab::effects.env` | 活跃代数效应处理器操作集 |
| 216 | L5749 | `effect_resume_result` | `Option<Term>` | `UnitElab::effects.resume_result: Option<TermId>` | 效应处理器内 `resume(...)` 的期望返回类型 |
| 217 | L5750 | `preserve_effect_value` | `bool` | `UnitElab::modal.flags`（`PRESERVE_EFFECT_VALUE`） | `UnitModalFlags` 中的 1 位标志 |
| 218 | L5751 | `captures` | `Vec<CaptureFrame>` | `UnitElab::captures` | 闭包捕获栈 |
| 219 | L5759 | `field_defaults` | `SourceBindings<n::Expr>` | `UnitElab::local_defs.field_defaults` | 活跃结构体字面量默认字段绑定 |
| 220 | L5761 | `immutable` | `BTreeSet<LocalId>` | `UnitElab::locals[idx].flags`（`IMMUTABLE`） | 稠密 `LocalSlot` 中的 1 位标志 |
| 221 | L5766 | `pending_const_addresses` | `Vec<PendingConstAddress>` | `UnitElab::pending_uses.const_addresses` | 在当前 `AnalUnit` 结束时即刻校验（取消全包延迟！） |
| 222 | L5767 | `pending_const_address_ids` | `HashMap<(DeclarationId, Term), RuntimeId>` | `UnitElab::pending_uses.const_address_ids` | 单元内去重映射（最终解析入 `Fcu::runtime_origins`） |
| 223 | L5768 | `pending_const_address_expectations` | `Vec<(RuntimeId, Term, Span)>` | `UnitElab::pending_uses.const_address_exps` | 在当前 `AnalUnit` 结束时清偿 |
| 224 | L5769 | `local_runtime_origins` | `runtime_origins::LocalOrigins` | `UnitElab::runtime_origins.local` | 严格单元局部的运行时身份追踪 |
| 225 | L5770 | `local_runtime_deliveries` | `BTreeMap<RuntimeId, LocalRuntimeDelivery>` | `UnitElab::runtime_origins.local_deliveries` | 直接发射进 `BodyIr::env_params` |
| 226 | L5771 | `local_write_versions` | `BTreeMap<LocalId, u64>` | `UnitElab::locals[idx].write_version: u32` | 稠密 `LocalSlot` 中的内联 4B 字段 |
| 227 | L5772 | `active_env_parameters` | `BTreeMap<DeclarationId, (LocalId, Term)>` | `UnitElab::runtime_origins.active_env_params` | 本单元活跃的 `quote` 运行时依赖环境参数 |
| 228 | L5779 | `local_type_views` | `LocalBindings<Vec<Term>>` | `UnitElab::local_extras`（经 `LocalSlot::cold_extra`） | 按 `LocalIdx` 存放的流敏感/窄化类型视图（occurrence typing） |

*（桶 C `UnitElab<'pt>` 精确计数 = **126 个字段**。）*

### 3.4 桶 D：删除（36 个字段 —— 被 `Fcu` 架构彻底淘汰的遗留脚手架）

以下 36 个字段全部源自旧架构的历史包袱（单线程 `active_*` 环检测集合、全量世界阶段栅栏布尔值、`prepare_required_root` 微型 `nir::Package` 缓存、`FLUB` v5 上游水化机制、以及并行重映射/暂存补丁），在 `Fcu` 中直接整块删除：

| # | 行号 | 原始字段名 | 原始类型 | 删除原因与替代机制 |
|---:|---:|---|---|---|
| 229 | L5498 | `source_declarations` | `SourceDeclarations<'a, 'h>` | 由稠密 `Fcu::decls.meta` + `Fcu::hir` 取代（当 `DeclId` 本身就是稠密索引时不再需要 `BTreeMap<DeclarationId, OwnerId>`） |
| 230 | L5499 | `definition_identities` | `DefinitionIdentities` | 全局顺序 ID 生成器被确定性预分配 `DeclId` + 内容寻址 `synth_map`（`(AnalUnit, local_seq)`）彻底取代 |
| 231 | L5515 | `active_open_definitions` | `BTreeSet<OwnerId>` | 被单飞 `UnitTable`（`AnalUnit::OpenDef`）+ `WaitGraph` 统一吸收 |
| 232 | L5542 | `active_signatures` | `BTreeSet<OwnerId>` | 被单飞 `UnitTable`（`AnalUnit::DeclSig`）+ `WaitGraph` 统一吸收 |
| 233 | L5552 | `interfaces_ready` | `bool` | 过时的全量世界阶段栅栏；被按需驱动的 `pt.ensure_trait_header` / `ensure_impl_bucket` 取代 |
| 234 | L5556 | `bit_packed_validation_ready` | `bool` | 过时的全量世界阶段栅栏；被 `AnalUnit::NominalLayout` 取代 |
| 235 | L5581 | `active_pattern_functions` | `BTreeSet<OwnerId>` | 被单飞 `UnitTable`（`AnalUnit::FnBody`）+ `WaitGraph` 统一吸收 |
| 236 | L5589 | `active_early_inherent` | `BTreeSet<String>` | 被单飞 `UnitTable` + `FrozenInherentIndex` 统一吸收 |
| 237 | L5594 | `base_required_traits` | `RwLock<Option<(Weak<CheckedTraits>, SharedVec<n::Trait>)>>` | `prepare_required_root` 构造微型 `nir::Package` 的遗留暂存缓存（在 [03-body-ir-and-comptime.md](03-body-ir-and-comptime.md) 中彻底删除） |
| 238 | L5600 | `cached_normal_forms` | `RwLock<Option<SharedVec<Head>>>` | 遗留 `nir::Package` 快照缓存；`ComptimeVm` 直接读取 `Fcu::decls` |
| 239 | L5602 | `implementation_positions` | `CowArc<BTreeMap<DeclarationId, usize>>` | 彻底消除：`DeclId` 直接以 `O(1)` 索引 `Fcu::decls.impls[decl]` |
| 240 | L5606 | `active_associated_values` | `BTreeSet<(DeclarationId, DeclarationId)>` | 被单飞 `UnitTable`（`AnalUnit::TraitAssoc`）+ `WaitGraph` 统一吸收 |
| 241 | L5608 | `active_associated_signatures` | `BTreeSet<OwnerId>` | 被单飞 `UnitTable`（`AnalUnit::TraitAssoc`）+ `WaitGraph` 统一吸收 |
| 242 | L5652 | `active_spec_functions` | `BTreeSet<OwnerId>` | 被单飞 `UnitTable`（`AnalUnit::FnBody`）+ `WaitGraph` 统一吸收 |
| 243 | L5654 | `active_source_bodies` | `BTreeSet<OwnerId>` | 被单飞 `UnitTable`（`AnalUnit::FnBody`）+ `WaitGraph` 统一吸收 |
| 244 | L5711 | `checked_alias_definitions` | `BTreeSet<OwnerId>` | 被 `UnitTable`（`AnalUnit::AliasDef` 状态 == `Done`）统一吸收 |
| 245 | L5721 | `prepared_template_applications` | `BTreeSet<OwnerId>` | 被 `UnitTable`（`AnalUnit::DeclSig` / `CodeGenerator` 完成态）统一吸收 |
| 246 | L5726 | `active_constants` | `BTreeSet<OwnerId>` | 被单飞 `UnitTable`（`AnalUnit::ConstVal`）+ `WaitGraph` 统一吸收 |
| 247 | L5727 | `active_nominals` | `BTreeSet<OwnerId>` | 被单飞 `UnitTable`（`AnalUnit::NominalHeader`）+ `WaitGraph` 统一吸收 |
| 248 | L5730 | `active_contracts` | `BTreeSet<OwnerId>` | 被单飞 `UnitTable`（`AnalUnit::DeclSig`）+ `WaitGraph` 统一吸收 |
| 249 | L5731 | `active_function_defaults` | `BTreeSet<(OwnerId, usize)>` | 被单飞 `UnitTable`（`AnalUnit::FnDefault`）+ `WaitGraph` 统一吸收 |
| 250 | L5732 | `active_type_defaults` | `BTreeSet<(OwnerId, usize)>` | 被单飞 `UnitTable`（`AnalUnit::TypeDefault`）+ `WaitGraph` 统一吸收 |
| 251 | L5733 | `default_uses` | `BTreeMap<(OwnerId, usize), Vec<...>>` | 彻底消除：默认参数良构性检查直接运行于 `AnalUnit::FnDefault` / `TypeDefault` 内部，不再全包延迟 |
| 252 | L5735 | `contract_uses` | `BTreeMap<OwnerId, Vec<...>>` | 彻底消除：契约良构性检查直接运行于 `AnalUnit::DeclSig` 内部 |
| 253 | L5737 | `member_sources` | `CowArc<required::MemberSources>` | `prepare_required_root` 微型包收集器遗留；`ComptimeVm` 直接查询 `Fcu::decls` |
| 254 | L5754 | `active_statics` | `BTreeSet<OwnerId>` | 被单飞 `UnitTable`（`AnalUnit::StaticDecl`）+ `WaitGraph` 统一吸收 |
| 255 | L5758 | `enum_sources` | `CowArc<BTreeMap<DeclarationId, Vec<&'h Variant<'h>>>>` | `FileHir` 的冗余拷贝；直接通过 `Fcu::hir.enum_variants(decl)` 读取 |
| 256 | L5760 | `active_defaults` | `BTreeSet<(OwnerId, Option<usize>, usize)>` | 被单飞 `UnitTable`（`AnalUnit::FieldDefault`）+ `WaitGraph` 统一吸收 |
| 257 | L5762 | `next_runtime_id` | `u32` | 全局顺序运行时 ID 计数器被消除（改由内容寻址 `Fcu::runtime_origins` + 单元局部 `UnitElab::runtime_origins` 替代） |
| 258 | L5783 | `cached_upstream_bodies` | `Option<Arc<CachedUpstreamBodies>>` | 整套 `FLUB` v5 / `UpstreamDeclarationWorld` / Phase A 水化脚手架由零拷贝 `.flimg` `mmap` 包（[04-downstream-no-package.md](04-downstream-no-package.md)）全面取代 |
| 259 | L5785 | `flow_verified_required_functions` | `BTreeSet<DeclarationId>` | 被统一的 `pt.ensure_fn_verify(decl)`（`AnalUnit::FnVerify`）取代 |
| 260 | L5786 | `checked_required_functions` | `CowArc<HashMap<(OwnerId, bool, bool), CachedRequiredFunction>>` | `prepare_required_root` 遗留缓存；`ComptimeVm` 直接执行 `pt.ensure_fn_body(decl)` |
| 261 | L5789 | `open_instance_stash` | `HashMap<Arc<InstanceKey>, StashedOpenBundle>` | `GeneratedFunctions` 遗留的回滚恢复暂存区；被内容寻址 `OpenInstanceTable` 彻底消除 |
| 262 | L5791 | `open_instance_stash_epoch` | `required::RequiredWorldEpoch` | 遗留 `open_instance_stash` 的代次失效戳 |
| 263 | L5792 | `shared_open_cache` | `Option<Arc<RwLock<parallel::SharedOpenCache>>>` | 遗留工作线程间包回放缓存；被统一的 `OpenInstanceTable` 彻底消除 |
| 264 | L5793 | `early_inherent_index` | `Arc<OnceLock<EarlyInherentIndex>>` | 被 `Fcu::hir` 的语法头部预索引 + 按需 `FrozenInherentIndex` 取代 |

#### 精确核销总账与结构性归并规律

- 桶 A（`Fcu`）：**97 个字段**（`#1..#97`）
- 桶 B（`PerThread<'fcu>`）：**5 个字段**（`#98..#102`）
- 桶 C（`UnitElab<'pt>`）：**126 个字段**（`#103..#228`）
- 桶 D（`DELETED`）：**36 个字段**（`#229..#264`）
- **总计**：`97 + 5 + 126 + 36 = 264 / 264`（**100% 精确覆盖，零字段遗漏**）

从归并规律可以清晰看到架构瘦身的本质：
1. **14 个零散 `active_*` 环检测集合**（`#231, #232, #235, #236, #240, #241, #242, #243, #246, #247, #248, #249, #250, #254, #256`）全部统一收束到单一的 `UnitTable` 状态机 + `WaitGraph`，从而天然同时支持单线程递归环与跨线程并发环检测。
2. **21 个全局布尔模态标志**（如 `checking_open_behavior`、`numeric_defaults`、`in_code_body` 等）压缩成单个 32 位 `UnitModalFlags` 位域，存入 48 字节的 `UndoCheckpoint::modal_snapshot` 中实现单条指令快照与还原。
3. **7 个遗留全局撤销包装容器**（`UndoMatchPlans`、4 个 `UndoBTreeMap<LocalId, *PatternInfo>`、`UndoHashSet`、`UndoBTreeSet`）全部降格为 `UnitElab` 内部的普通线性 `Vec`，以 `O(1)` 的 `Vec::truncate` 取代红黑树日志回放。
4. **4 个全局单调递增 ID 计数器**（`definition_identities`、`generated_functions.next`、`next_temporary_binding`、`next_runtime_id`）全部消灭，从根源上消除多线程 ID 漂移与 `IdRemapper` 存在理由。

#### 按子系统划分的 264 字段迁移验收指南

为了在重构实施阶段能够按纵向切片独立验证与提交（而非一次性重写全部 264 个字段导致长期无法编译），下表按 9 个内聚子系统归纳了全部字段的迁移验收契约：

| 子系统 | 关联原字段代表（编号） | 目标落点 | 阶段验收不变量 |
|---|---|---|---|
| **1. PTC 理论与词法前提** | `declared_theory` (#1)、`context` (#166)、`unselected_prior_negations` (#188) | `Fcu::declared_theory` + `UnitElab::ptc` | `declared_theory` 在细化开始前只读冻结；任何局部前提仅存在 `LocalPtcStack` 且随 `ptc_mark` 回滚 |
| **2. 名义类型、布局与位打包** | `structs`/`enums`/`newtypes` (#82, #84, #86)、`packed_structs` (#21)、`validated_bit_packed_instances` (#23)、`bit_packed_validation_ready` (#234 删) | `Fcu::decls.nominals` / `layouts` + `AnalUnit::NominalHeader` / `NominalLayout` | 取消全局 `bit_packed_validation_ready` 栅栏；指针互递归结构体只触发 `NominalHeader`，按值无限递归由 `WaitGraph` 报环 |
| **3. Trait、Impl 与固有方法** | `checked_traits` (#40)、`checked_implementations` (#41)、`implementation_index` (#48)、`named_implementations` (#49)、`mounted_named_impls` (#145)、`published_local_implementations` (#117)、`interfaces_ready` (#233 删) | `Fcu::decls.traits` / `impls` + `FrozenImplIndex` + `UnitElab::local_defs` | 命名 `impl:name` 永不进 `FrozenImplIndex`；块局部 `impl` 永不触发 `mutated_global_world`；按需单飞构建 `(TraitId, Head)` 桶 |
| **4. 开放函数与特化实例** | `open_functions` (#8)、`generated_functions` (#11)、`open_instance*` (#108–110)、`open_instance_stash*` / `shared_open_cache` (#261–263 删) | `Fcu::decls.open_defs` + `Fcu::open_instances` + `UnitElab::open_state` | 调用点 `RuntimeId` 经 Hole 规范化后，`Vec`/`String` 特化命中率 `> 90%`，且不同分配器 `TypeRef` 严格不可互赋 |
| **5. 局部变量、模式与试探撤销** | `locals` (#167)、`immutable` (#220)、`local_write_versions` (#226)、`match_plans` (#134)、`*_pattern_infos` (#135–138)、`warned_*` (#132–133) | `UnitElab::locals: Vec<LocalSlot>` + `UnitElab::body` + `UnitElab::undo` | 零全局 `Undo*` 容器；`begin_attempt` O(1) 无克隆，`rollback` O(delta) 截断 |
| **6. CMTT 代码/模式生成器** | `code_generators` (#74)、`pattern_generators` (#73)、`template_code_values` (#72)、`generator_cells` (#177)、`expansion_sources` (#194) | `Fcu::decls.generators` + `Fcu::comptime_memo` + `UnitElab::cmtt_state` + `BodyIr::expansion_sources` | 消除全局 `expansion_sources` 与 `exp_shift`；`generator_cells` 变更完全受 `LocalUndoLog` 保护 |
| **7. 运行时身份与依赖交付** | `runtime_domains` (#87)、`global_runtime_origin_ids` (#88)、`local_runtime_*` (#224–225)、`active_env_parameters` (#227)、`next_runtime_id` (#257 删) | `Fcu::runtime_origins` + `UnitElab::runtime_origins` + `BodyIr::env_params` | 全局 `&STATIC`/`&CONST`/`DefaultAllocator.default` 内容寻址；局部运行时源彻底隔离在单函数内 |
| **8. 契约、精化与安全验证** | `refinements` (#15)、`program_*` (#62–65)、`safety_contracts` (#67)、`pending_refinements` (#130)、`flow_verified_required_functions` (#259 删) | `Fcu::refinements` + `Fcu::hir` 直读 + `Fcu::decls.contracts` / `verify_summaries` | 消除整包 `program_*` 映射拷贝；所有验证通过 `pt.ensure_fn_verify` 单飞驱动并生成 80B `FnVerificationSummary` |
| **9. 诊断与冷反射元数据** | `warnings` (#24)、`declaration_paths` (#91)、`short_name_counts` (#92)、`reflection_spans` (#95)、`packed_struct_sources` (#22) | `Fcu::diags` + `Fcu::decls.cold_diag` | 热检查零分配诊断路径字符串；报告期按 `(FileId, span, severity, AnalUnit, msg)` 确定性排序 |

---

## 4. `AnalUnit` 分类体系与单飞并发查询引擎

### 4.1 精确的 `AnalUnit` 分类体系

对标 Zig 打包 64 位的 `InternPool.AnalUnit`，Flurry 中每一项按需驱动的编译分析活动都拥有唯一、紧凑的 8 字节 `AnalUnit` 身份标识：

```rust
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
#[repr(u16)]
pub enum AnalUnitKind {
    // ── 头部 / 接口 / 类型世界单元（永不依赖不透明的 FnBody）──────────────────
    PackageAttributes = 0, // 包级属性与派生器校验（payload = PackageId）
    ModuleExports     = 1, // 单个模块的 ExportSlot SwissTable 构建（payload = ModuleId）
    DeclSig           = 2, // 函数 / 方法 / 效应操作签名、子句、能力、契约（payload = DeclId）
    NominalHeader     = 3, // Struct / Enum / Newtype 望远镜、字段、变体、repr 属性（payload = DeclId）
    NominalLayout     = 4, // 具体/参数化布局、对齐、位打包合法性校验（payload = DeclId）
    AliasDef          = 5, // 类型别名契约、作用域、抽象性、类型视图（payload = DeclId）
    TraitHeader       = 6, // Trait self 参数、类型参数、成员列表与两相阶段（payload = DeclId）
    TraitAssoc        = 7, // 关联类型等式或关联常量初始化配方（payload = DeclId）
    ImplHeader        = 8, // Impl 头部、目标 Trait、子句、合法性检查（payload = DeclId）
    ImplBucket        = 9, // 按需构建的 (TraitId, TypeHeadKey) 桶 + 一致性校验（payload = BucketId）
    ConstVal          = 10,// 顶层 / 关联常量求值 -> TermId（payload = DeclId）
    StaticDecl        = 11,// Static 项的类型与初始化器 -> StaticData（payload = DeclId）
    FnDefault         = 12,// 函数参数默认值表达式（payload = DefaultSlotId）
    TypeDefault       = 13,// 类型参数默认值表达式（payload = DefaultSlotId）
    FieldDefault      = 14,// 结构体 / 变体字段默认值表达式（payload = DefaultSlotId）
    OpenDef           = 15,// 开放函数源码头部与闭合常量区分析（payload = DeclId）

    // ── 多阶段 / CMTT / 编译期执行单元 ────────────────────────────────────────
    CodeGenerator     = 16,// CMTT `quote fn` / 代码生成器模板检查（payload = DeclId）
    PatternGenerator  = 17,// CMTT 模式生成器 / `case def` 检查（payload = DeclId）
    DataConsumer      = 18,// CMTT 数据消费者检查（payload = DeclId）
    ComptimeBlock     = 19,// 顶层 `comptime { ... }` 块执行（payload = DeclId）

    // ── 函数体细化单元（产出扁平 SoA BodyIr）──────────────────────────────────
    FnBody            = 20,// 源码函数 / 方法 / 测试 / spec 函数体 -> BodyIr（payload = DeclId）
    OpenInstance      = 21,// 规范化 Hole 归一的开放函数特化体 -> BodyIr（payload = OpenInstanceId）

    // ── 下游流式验证与代码生成单元（04-downstream-no-package.md）────────────────
    FnVerify          = 22,// 流式流分析 / 移动 / 复制 / 纯度 / 清理 -> FnVerificationSummary（payload = VerifyKey）
    CodegenUnit       = 23,// 按模块/CGU 执行 IIR -> LLVM `.o` / `.flbc` 发射（payload = CguId）
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
#[repr(C)]
pub struct AnalUnit {
    pub kind: AnalUnitKind, // 2 字节
    pub sub: u16,           // 2 字节（例如 *Default 的参数/字段索引，其余为 0）
    pub id: u32,            // 4 字节（DeclId / OpenInstanceId / ModuleId / BucketId 等）
}
// 精确大小：8 字节（可直接打包进 u64 参与原子操作与极速 FxHash）。
```

#### 四大单元分层与禁止逆向依赖契约

这 24 种 `AnalUnitKind` 构成清晰的四层有向依赖拓扑，使编译器彻底摆脱全局阶段栅栏：

```text
层 1：头部 / 接口 / 类型世界层 (0..=15)
   PackageAttributes, ModuleExports, DeclSig, NominalHeader, NominalLayout,
   AliasDef, TraitHeader, TraitAssoc, ImplHeader, ImplBucket,
   ConstVal, StaticDecl, FnDefault, TypeDefault, FieldDefault, OpenDef
      │
      │ 仅透明编译期函数体 (comptime fn / pure comptime fn) 可被 ConstVal /
      │ DeclSig / ComptimeBlock 按需触发；普通不透明 runtime FnBody 绝不可被层 1 依赖！
      ▼
层 2：多阶段 / CMTT / 编译期执行层 (16..=19)
   CodeGenerator, PatternGenerator, DataConsumer, ComptimeBlock
      │
      ▼
层 3：函数体细化层 (20..=21)
   FnBody, OpenInstance   ──▶ 产出瞬态扁平 SoA BodyIr
      │
      │ 同工作线程紧邻流水线（L2/L3 热缓存直通）
      ▼
层 4：下游流式验证与代码生成层 (22..=23)
   FnVerify ──▶ 产出 80B FnVerificationSummary ──▶ `luna check` 立即释放 BodyIr！
   CodegenUnit ──▶ 按 CGU 发射 IIR -> LLVM `.o` / `.flbc`
```

#### 为什么这一粒度拆分达到最优平衡

1. **彻底消除全量世界阶段栅栏**：
   - 将 `DeclSig`、`NominalHeader`、`NominalLayout`、`ConstVal`、`ImplHeader`、`ImplBucket`、`FnBody` 与 `FnVerify` 拆分为独立单元后，旧架构中 `interfaces_ready`、`bit_packed_validation_ready`、`Phase A -> Phase B` 这类“必须等全宇宙所有声明都算完才能检查第一个函数体”的同步栅栏全部消亡。
   - 当某个函数体调用 `foo()` 时，细化阶段仅按需触发 `AnalUnit::DeclSig(foo)`，验证阶段仅按需触发 `AnalUnit::FnVerify(foo)`，**绝不等待同一包里任何无关声明**。
2. **解耦结构体头与结构体布局（支持自引用/互引用指针类型）**：
   - `NominalHeader(S)` 仅确定结构体字段类型，不计算字节偏移与大小；`NominalLayout(S)` 仅在真正需要大小/对齐/偏移或按值内嵌字段时按需运行。因此 `struct Node { next: *Node }` 不会形成布局环，且修改无关字段对齐属性不会波及仅持有指针的调用方。
3. **同核热缓存流水线释放 `BodyIr`**：
   - 将 `FnBody` 与 `FnVerify` 解耦为两个紧邻的单元，使 `luna check` 能够在同一工作线程上连续执行 `FnBody(f)` → `FnVerify(f)` → **趁 `BodyIr(f)` 仍处于 L2/L3 热缓存中完成所有权/移动/清理/纯度验证，并当场释放 `BodyIr(f)` 内存**，将峰值在途 `BodyIr` 内存死死压在 `<= 24 MB` 以内。

#### 各 `AnalUnitKind` 输入、输出与失效边界对照表

| `AnalUnitKind` | 槽位寻址方式 | 写入目标（`Fcu`） | 允许依赖上游 | 变更后受影响下游 |
|---|---|---|---|---|
| `PackageAttributes` (0) | 稠密 `PackageId` | `Fcu::packages[pkg]` | 包配置、`BuildConfigKey` | 同包属性需求与派生器 |
| `ModuleExports` (1) | 稠密 `ModuleId` | `Fcu::modules[mod].exports` | 源码文件头、上游 `ModuleExport` | 解析该模块导出符号的单元 |
| `DeclSig` (2) | 稠密 `DeclId` | `Fcu::decls.sigs[decl]` | `SrcHeaderHash`、引用类型头、编译期类型计算 | 调用方 `FnBody`、子句/Trait 检查 |
| `NominalHeader` (3) | 稠密 `DeclId` | `Fcu::decls.nominals[decl]` | `SrcHeaderHash`、字段类型头 | 字段访问、`NominalLayout`、`ImplHeader` |
| `NominalLayout` (4) | 稠密 `DeclId` | `Fcu::decls.layouts[decl]` | `NominalHeader`、按值字段的 `NominalLayout` | `size_of`/`align_of`、位打包验证、代码生成 |
| `AliasDef` (5) | 稠密 `DeclId` | `Fcu::decls.aliases[decl]` | `SrcHeaderHash`、目标类型头 | 引用该别名的 `DeclSig` / `FnBody` |
| `TraitHeader` (6) | 稠密 `DeclId` | `Fcu::decls.traits[decl]` | `SrcHeaderHash`、超 Trait 头 | `ImplHeader`、约束求解、`ImplBucket` |
| `TraitAssoc` (7) | 稠密 `DeclId` | `Fcu::decls.assoc_recipes[decl]` | `TraitHeader` / `ImplHeader` | 关联类型投影与关联常量引用 |
| `ImplHeader` (8) | 稠密 `DeclId` | `Fcu::decls.impls[decl]` | `TraitHeader`、主体类型头 | 所属 `ImplBucket` 与成员 `DeclSig` |
| `ImplBucket` (9) | 分片 `BucketId` | `Fcu::impl_index` | 桶内所有 `ImplHeader` + `BlanketList` | `resolve_trait_impl` 调用方 |
| `ConstVal` (10) | 稠密 `DeclId` | `Fcu::decls.consts[decl]` | `SrcBodyHash`、所调纯 `comptime fn` | 类型参数常量、数组长度、调用方 |
| `StaticDecl` (11) | 稠密 `DeclId` | `Fcu::decls.statics[decl]` | `SrcHeaderHash` + `SrcBodyHash` | `&STATIC` 取址方与代码生成 |
| `FnDefault` / `TypeDefault` / `FieldDefault` (12–14) | 稀疏 `(DeclId, sub)` | `Fcu::decls.sigs` / `nominals` | 所属声明头与前序参数域 | 省略默认实参的调用方 |
| `OpenDef` (15) | 稠密 `DeclId` | `Fcu::decls.open_defs[decl]` | `SrcHeaderHash` + `SrcBodyHash` | 开放调用点与 `OpenInstance` |
| `CodeGenerator` / `PatternGenerator` / `DataConsumer` (16–18) | 稠密 `DeclId` | `Fcu::decls.generators[decl]` | 模板头与模板体 | 模板展开调用点 |
| `ComptimeBlock` (19) | 稠密 `DeclId` | `Fcu::decls`（派生项） | 块体、所调 `comptime fn` | 依赖该块生成声明的下游单元 |
| `FnBody` (20) | 稠密 `DeclId` | `Fcu::decls.bodies[decl]` | `DeclSig`、`SrcBodyHash`、被调 `DeclSig` | 本函数的 `FnVerify` 与 `CodegenUnit` |
| `OpenInstance` (21) | 分片 `OpenInstanceId` | `Fcu::open_instances` | `OpenDef`、能力环境、被调 `DeclSig` | 该实例的 `FnVerify` 与 `CodegenUnit` |
| `FnVerify` (22) | 稠密 `VerifyKey` | `Fcu::decls.verify_summaries` | 本函数 `BodyIr`、被调 `FnSummary` | 调用方 `FnVerify`（支持早停剪枝！） |
| `CodegenUnit` (23) | 稠密 `CguId` | 磁盘 `.o` / `.flbc` | CGU 内 `BodyIr`、`NominalLayout`、`FnSummary` | 链接器 / `.flimg` 归档 |

#### 增量纪元重置与静止栅栏协议（Incremental Epoch Reset）

在单次冷构建中，每个 `UnitSlot` 最多经历一次 `Unstarted -> InProgress -> {Done | Failed | TransitiveFail}` 单向跃迁。但在驻留服务（LSP / watch 模式）或跨轮次增量构建中，被编辑波及的单元必须重新进入计算。为确保无任何并发数据竞争，`UnitTable` 的重置严格受限于**轮次间静止栅栏（Quiescent Barrier）**：

1. **仅重置受影响槽位（零全表清零）**：
   - 只有被第 5.3 节 Push-Pull 阶段标记为进入 `outdated_ready`（确定必须重算）的单元，才会在派发前将其 `UnitSlot::state` 从旧终态重置为 `Tag::Unstarted`（并推进全局 `incremental_epoch += 1` 以及槽位 53 位单调代次 `gen += 1` 防 ABA）。
   - 所有保持 `Clean (0b00)` 或经由早停剪枝翻回 `Clean (0b00)` 的单元，其 `UnitSlot::state` 始终维持在 `Tag::Done`，**零原子写入、零重新细化、零缓存失效**！
2. **写一次 `OnceSlot` 的增量覆写隔离**：
   - 脏单元重置为 `Unstarted` 时，在其对应 `DenseDeclTable` 列上同步将 `OnceSlot::state` 在静止栅栏内清零（或通过增量代次替换旧值并在静止期释放旧切片），因为此时无任何并发读者持有该脏单元的本轮借用，严格维持 Rust 别名与内存可见性规则。
   - 上游关闭的 `.flimg` 包处于 `0..upstream_decl_count` 只读段，永不参与重置。

---

### 4.2 原子单飞槽位状态机

每一个 `AnalUnit` 在 `Fcu::units` 中精确映射到一个 **16 字节对齐的 `UnitSlot`**。对于稠密类别（如 `DeclSig`、`NominalHeader`、`FnBody`、`FnVerify`），`UnitTable` 直接以 `DeclId` 索引分块数组；对于稀疏类别（如 `ImplBucket`、`OpenInstance`、`*Default`），则经由分片表映射到稠密 `UnitSlotIdx(u32)`：

```rust
/// `UnitSlot::state: AtomicU64` 的精确位域编码：
///
///   Bits [63:61]（3 位）：Tag（状态标签）
///     0b000 = Unstarted       （未开始）
///     0b001 = InProgress      （正在由某线程单飞计算）
///     0b010 = Done            （已成功发布不可变结果）
///     0b011 = Failed          （本单元产生根诊断，记录于 DiagnosticStore[unit]）
///     0b100 = TransitiveFail  （上游依赖失败导致传播中止；绝不重复报诊断）
///     0b101 = Poisoned        （持有线程发生 Rust panic；安全唤醒全部等待者）
///
///   当 Tag == InProgress 时：
///     Bits [60:54]（7 位）：owner_tid（0..127，当前独占所有权的工作线程 ID）
///     Bit  [53]   （1 位）：has_waiters（若 >= 1 个线程已挂入 wait_head 队列则置 1）
///     Bits [52:0] （53 位）：单调递增代次计数器（防 ABA，即使每纳秒自增一次也需 285 年溢出）
///
///   当 Tag == Done 时：
///     Bits [60:32]（29 位）：增量纪元 / 验证代次（incremental epoch）
///     Bits [31:0] （32 位）：结果载荷句柄（如 BodyIrRef / 槽索引；若直接存于 DenseDeclTable 则为 0）
///
///   当 Tag == Failed 时：
///     Bits [31:0] （32 位）：DiagnosticStore 中的首条 DiagId
#[repr(C, align(16))]
pub struct UnitSlot {
    pub state: AtomicU64,
    pub wait_head: AtomicPtr<WaitNode>, // 侵入式 Futex/Condvar 等待链表（无竞争时恒为 null！）
}
```

#### 精确状态转换与内存序协议

```text
                    CAS(Unstarted -> InProgress{tid, gen}) [AcqRel / Acquire]
        ┌─────────────────────────────────────────────────────────────────────────┐
        │                                                                         ▼
  ┌───────────┐                                                           ┌──────────────┐
  │ Unstarted │                                                           │  InProgress  │
  └───────────┘                                                           │ (owner_tid)  │
        ▲                                                                 └──────┬───────┘
        │ 增量重置                                                                │
        │（仅在轮次间静止栅栏                                       ┌──────────────┼──────────────┐
        │  或单线程阶段执行）                                       │ Ok           │ Err (root)   │ Err (dep) / Panic
        │                                                        ▼              ▼              ▼
        │                                                   ┌────────┐    ┌──────────┐   ┌────────────────┐
        └───────────────────────────────────────────────────┤  Done  │    │  Failed  │   │ TransitiveFail │
                                                            │(handle)│    │ (DiagId) │   │   / Poisoned   │
                                                            └────────┘    └──────────┘   └────────────────┘
                                                            swap(Release) + wake_all_waiters()
```

##### 路径 1：无锁快路径（占 95%+ 查询调用）

```rust
let s = slot.state.load(Ordering::Acquire);
match decode_tag(s) {
    Tag::Done           => return Ok(decode_handle(s)),
    Tag::Failed |
    Tag::TransitiveFail => return Err(ElabError::TransitiveFail),
    Tag::Poisoned       => return Err(ElabError::Poisoned),
    Tag::Unstarted      => { /* 下方 CAS 认领 */ }
    Tag::InProgress     => { /* 第 4.3 节环检测 + 第 4.4 节窃取/等待 */ }
}
```

**性能剖析**：95% 以上的跨单元查询只执行**一次原子 `Acquire` 加载**（在 x86-64 上就是普通 `mov` 指令，在 ARM64 上是单条 `ldar`），命中同一缓存行，零互斥锁、零堆分配、零引用计数递增。

##### 路径 2：认领 `Unstarted` 与单飞发布协议

1. **原子抢占**：线程 `T` 执行：
   ```rust
   slot.state.compare_exchange(
       UNSTARTED,
       encode_in_progress(T.tid, false, gen),
       Ordering::AcqRel,
       Ordering::Acquire,
   )
   ```
   - 若 CAS 失败，说明另一线程在同一时刻已抢先推进状态（可能变为 `InProgress` 甚至已变为 `Done`），`T` 直接按返回的最新状态值重入 `match` 分派，无需自旋。
2. **RAII 投毒守卫（`InFlightGuard`）**：
   - CAS 成功后，`T` 立即在栈上构造 `InFlightGuard`。在正常提交前如果发生 Rust `panic!` 栈展开，`InFlightGuard::drop` 会执行 `let prev = slot.state.swap(encode_poisoned(), Ordering::Release)`，并无条件调用 `wake_all_waiters(slot)` 唤醒所有休眠线程，彻底杜绝“一个工作线程 panic 导致整个编译进程永久挂死”。
3. **执行与发布**：
   - `T` 压栈保存外层 `(prev_unit, prev_dep_sink)`，将 `self.active_unit = unit` 推入 `ThreadScratch::active_stack`，并在栈上初始化 `UnitElab<'pt>`。
   - 执行对应单元的细化提供者（provider）：
     - 若返回 `Ok(handle)`：先将定稿不可变数据写入 `DenseDeclTable::OnceSlot`（`Release`）或 `BodyIrStore`，再将 `UnitElab::warnings` 刷入 `DiagnosticStore[unit]`、将 `UnitElab::dep_sink` 批量刷入 `DepGraph`（见第 5.2 节）。
     - 若返回根错误 `Err(root_diag)`：将诊断写入 `DiagnosticStore[unit]` 获取首条 `DiagId`，准备跃迁至 `Tag::Failed(diag_id)`。
     - 若返回 `Err(ElabError::Cycle)`：规范锚点 `u_min`（最小环成员）将唯一环诊断挂接至 `DiagnosticStore[u_min]` 并发布 `Tag::Failed`（`encode_failed(DiagId::CYCLE_SENTINEL)`）；其余非锚点环参与者不产生重复次生错误，发布 `Tag::TransitiveFail`。
     - 若返回上游传播错误 `Err(ElabError::TransitiveFail)`：不产生重复次生错误，准备跃迁至 `Tag::TransitiveFail`。
   - **原子终态切换与零丢失唤醒**：
     - 取消 `InFlightGuard` 的投毒标记，并执行 `let prev = slot.state.swap(final_state, Ordering::AcqRel)`（注意此处必须使用 **`swap(AcqRel)`** 而非盲 `store`，既向后续读者 `Release` 发布终态与全部不可变产物，又与等待线程入链后的 `Release` 建立 `Acquire` 同步并原子读取最终瞬间是否已有线程置位 `has_waiters`！）。
     - 只有当 `decode_has_waiters(prev) == true` 时，才执行 `wait_head.swap(null, Ordering::AcqRel)` 摘取整个侵入式 `WaitNode` 链表并逐一唤醒。无竞争场景下连 `wait_head` 指针都无需写入。
4. **唤醒竞态消除证明**：
   - 拟休眠的等待线程 `W` 在把栈上分配的 `WaitNode` 原子压入 `slot.wait_head` 后，必须通过 `CAS` 将 `slot.state` 中 `InProgress` 的 `has_waiters` 比特置为 `1`（若此时 `slot.state` 已不再是 `InProgress`，说明所有者刚好完成了 `swap(final_state)`，`W` 立即放弃休眠并自摘节点或直接进入终态读取）。
   - 因为等待线程严格遵循“先挂链表 → 再置 `has_waiters=1`（验证仍为 `InProgress`）→ 再 park”，而所有者严格遵循“先 `swap(final_state)` 读取 `has_waiters` → 若为 `1` 则摘链唤醒”，两者在 `slot.state` 上存在全序原子同步，**数学上不存在“唤醒丢失（lost wakeup）”窗口**。
   - 同时，所有者的 `Release` 发布与读者的 `Acquire` 读取建立严格的 happens-before 关系，保证读者随后访问 `DenseDeclTable::OnceSlot` 完全无锁且内存可见。

##### 侵入式 `WaitNode`、`park_until_done`、`finish_and_wake` 与 `InFlightGuard` 参考实现

为了避免每个 `UnitSlot` 都内置笨重的 `Mutex + Condvar`（会令单个槽位膨胀到 96 字节以上），`UnitSlot` 在无竞争时仅占 16 字节（`AtomicU64` + `AtomicPtr<WaitNode>`），等待者将其 `WaitNode` **直接分配在自己栈上**并通过无锁 Treiber 栈挂入 `wait_head`：

```rust
#[repr(C)]
pub struct WaitNode {
    /// 指向链表中的下一个等待者（由所有者在唤醒时一次性摘取并遍历）。
    pub next: *mut WaitNode,
    /// futex 字：0 = 尚未被唤醒（继续休眠），1 = 已被所有者唤醒（退出休眠）。
    pub woken: AtomicU32,
}

/// 持有者栈上的 RAII 守卫：保证即便执行 provider 期间发生 Rust panic，
/// 槽位也会原子切换为 Tag::Poisoned 并唤醒所有等待线程，绝不发生永久挂死。
pub struct InFlightGuard<'a> {
    slot: &'a UnitSlot,
    committed: bool,
}

impl<'a> InFlightGuard<'a> {
    pub fn finish(mut self, final_state: u64) {
        self.committed = true;
        self.slot.finish_and_wake(final_state);
    }
}

impl<'a> Drop for InFlightGuard<'a> {
    fn drop(&mut self) {
        if !self.committed {
            self.slot.finish_and_wake(encode_poisoned());
        }
    }
}

impl UnitSlot {
    /// 由独占所有者在完成发布（或 panic 展开）时调用。
    /// 必须使用 `swap(AcqRel)` 读取最终瞬间是否已有等待者登记，并与等待者入链建立同步。
    pub fn finish_and_wake(&self, final_state: u64) {
        let prev = self.state.swap(final_state, Ordering::AcqRel);
        if decode_has_waiters(prev) {
            self.wake_all_waiters();
        }
    }

    fn wake_all_waiters(&self) {
        // 原子接管整个侵入式链表；此后任何新尝试挂入的等待者都会在 CAS 置位
        // `has_waiters` 时发现状态已非 InProgress 并自行退出。
        let mut cur = self.wait_head.swap(core::ptr::null_mut(), Ordering::AcqRel);
        while !cur.is_null() {
            // 必须在唤醒前先读取 next！因为一旦将 woken 置 1 并触发 futex_wake，
            // 对方线程可能立刻返回并销毁其栈上的 WaitNode！
            let next = unsafe { (*cur).next };
            unsafe {
                (*cur).woken.store(1, Ordering::Release);
                futex_wake_one(&(*cur).woken);
            }
            cur = next;
        }
    }

    /// 等待者慢路径：仅在无可窃取根任务或达到 MAX_STEAL_NESTING 时调用。
    pub fn park_until_done(&self, mut observed_state: u64) {
        debug_assert_eq!(decode_tag(observed_state), Tag::InProgress);

        // 1. 栈上构造侵入式 WaitNode（零堆分配！）
        let mut node = WaitNode {
            next: core::ptr::null_mut(),
            woken: AtomicU32::new(0),
        };
        let node_ptr: *mut WaitNode = &mut node;

        // 2. 无锁压入 wait_head（Treiber stack push）
        loop {
            let head = self.wait_head.load(Ordering::Acquire);
            node.next = head;
            if self
                .wait_head
                .compare_exchange_weak(head, node_ptr, Ordering::Release, Ordering::Relaxed)
                .is_ok()
            {
                break;
            }
        }

        // 3. 在完成 wait_head 入链之后立即重载最新状态（Acquire），绝不可使用入链前的陈旧快照！
        //    然后将 InProgress 的 has_waiters 置为 1；若此时状态已离开 InProgress，
        //    说明所有者可能已在我们入链前/后完成 swap(final_state)，必须主动兜底唤醒并等待安全摘链！
        observed_state = self.state.load(Ordering::Acquire);
        loop {
            if decode_tag(observed_state) != Tag::InProgress {
                // 所有者已完成；先尝试消费残留链表，再严格等待 node.woken == 1，
                // 确保即使所有者已先一步摘走 wait_head 且正在遍历 node，也绝不会访问已弹出的栈帧！
                self.drain_self_after_finish(&node);
                return;
            }
            if decode_has_waiters(observed_state) {
                // 已有其他等待者置位 has_waiters=1，且本次入链后重载的 Acquire 确认状态仍为 InProgress，
                // 因此所有者未来的 swap(final_state, AcqRel) 必然看到 has_waiters==1 并遍历到本节点。
                break;
            }
            let with_waiters = set_has_waiters(observed_state);
            match self.state.compare_exchange_weak(
                observed_state,
                with_waiters,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => break,
                Err(actual) => observed_state = actual,
            }
        }

        // 4. 在本地 futex 字上休眠，直至所有者将 woken 置为 1
        while node.woken.load(Ordering::Acquire) == 0 {
            futex_wait(&node.woken, 0);
        }
    }

    /// 竞态收尾协议：当等待者在压链之后、置位 has_waiters 之前，所有者恰好完成了 finish_and_wake。
    /// 先调用 `wake_all_waiters()` 尝试原子摘空残留链表；若所有者此前已先一步摘走 wait_head 正在遍历，
    /// 则必须等待所有者将本节点 `node.woken` 置为 1 后再返回销毁栈帧，彻底杜绝栈 UAF！
    fn drain_self_after_finish(&self, node: &WaitNode) {
        self.wake_all_waiters();
        while node.woken.load(Ordering::Acquire) == 0 {
            futex_wait(&node.woken, 0);
        }
    }
}
```

**生命周期与悬垂指针安全性验证**：
- 在步骤 2 与步骤 3 之间，如果所有者正好执行了 `finish_and_wake`：
  - **子情形 1**：所有者先于步骤 2 完成，且未看到 `has_waiters == 1`。此时等待者在步骤 3 立刻观测到 `tag != InProgress`，调用 `drain_self_after_finish()`（即 `wake_all_waiters()`）把残留在 `wait_head` 中的自身（及同窗口内其他竞态节点）全部安全摘出后才返回销毁栈帧。
  - **子情形 2**：所有者恰在步骤 2 之后完成了 `wait_head.swap(null)`，正在遍历包含 `node` 的链表。此时等待者调用 `drain_self_after_finish()` 只看到 `null`，因此**还必须等待 `node.woken == 1`**（实际实现中 `drain_self_after_finish` 在 `wake_all_waiters()` 后若 `node.woken == 0` 则短等 futex 直至所有者写完 `node.woken = 1`），从而 100% 保证所有者绝对不会访问已弹出的栈帧！
- 代次字段（53 位）每次从 `Unstarted` 转为 `InProgress` 时单调递增，确保增量重置跨纪元场景下也不会出现任何 ABA 问题。

---

### 4.3 跨线程环检测（等待边图 `WaitGraph`）

在单线程编译器中，语义循环仅仅表现为当前调用栈上的重复项（`active_signatures.contains(&owner)`）。但在多线程按需驱动编译器中，**跨线程环会直接引发死锁**：
- 线程 0 抢占 `ConstVal(A)`，求值中请求 `ConstVal(B)`；
- 线程 1 抢占 `ConstVal(B)`，求值中请求 `ConstVal(A)`；
- 两个线程同时观察到目标槽位处于 `InProgress { owner_tid != self.tid }`！如果双方直接休眠等待对方完成，编译进程将永久死锁。

#### 精确的 `WaitGraph` 协议

```rust
pub const MAX_THREADS: usize = 128;

/// 由 `Fcu::wait_graph: Mutex<WaitGraph>` 保护。
/// 仅在慢路径——某线程观察到 `InProgress { owner_tid != self.tid }` 且即将等待
///（或为其窃取任务）`target_unit` 时——才短暂持锁访问。
pub struct WaitGraph {
    /// 对每个线程 `t`：若为 `Some(WaitEdge)`，表示线程 `t` 正阻塞等待
    /// 当前由 `owner_tid` 持有的 `target_unit`。
    /// 同时记录线程 `t` 活动调用栈顶当前持有的单元。
    pub waiting_on: [Option<WaitEdge>; MAX_THREADS],
    pub active_top: [Option<AnalUnit>; MAX_THREADS],
}

#[derive(Clone, Copy)]
pub struct WaitEdge {
    pub target_owner: ThreadId,
    pub target_unit: AnalUnit,
    pub requester_unit: AnalUnit,
}
```

#### 线程 `T`（正在处理 `U_req`）请求 `U_target` 并观察到 `InProgress { owner_tid }` 的完整算法

1. **步骤 1 — 线程内 `O(1)` 快检（零锁）**：
   - 若 `owner_tid == T.tid`：说明 `U_target` 已经在线程 `T` 自己的 `ThreadScratch::active_stack` 上！
   - 无需触碰 `Fcu::wait_graph` 互斥锁，立即从 `active_stack` 截取闭环片段进入下方步骤 3 的规范化与报错流程。
2. **步骤 2 — 跨线程环检测（在 `Fcu::wait_graph.lock()` 下耗时约 ~20 ns）**：
   - 持锁后，**首先重新验证** `slot.state.load(Ordering::Acquire)` 依然为 `InProgress { owner_tid }`（防止在加锁前极短窗口内 `owner_tid` 已经完成并释放了槽位，甚至该线程已经去执行别的单元而产生虚假边）。若状态已变，立即解锁并重入状态机快路径。
   - 从 `cur = owner_tid` 出发，沿定长数组 `wg.waiting_on` 追寻等待链（数组最多 128 个元素，全链遍历仅触及 1–2 个缓存行，零指针跳转）：
     ```rust
     let mut cur = owner_tid;
     let mut chain: SmallVec<[AnalUnit; 8]> = SmallVec::new();
     chain.push(u_target);
     while let Some(edge) = wg.waiting_on[cur.0 as usize] {
         chain.push(edge.target_unit);
         if edge.target_owner == self.tid {
             // 检测到跨线程环：T -> U_target (由 owner_tid 持有) -> ... -> U_cycle (由 T 持有)
             return CycleDetected(chain);
         }
         cur = edge.target_owner;
     }
     ```
   - **情况 A（无环）**：登记 `wg.waiting_on[T.tid] = Some(WaitEdge { target_owner: owner_tid, target_unit: u_target, requester_unit: u_req })`，释放 `wait_graph` 锁，进入第 4.4 节的协作式工作窃取/休眠等待循环。一旦 `u_target` 脱离 `InProgress`，立即在短暂持锁下清空 `wg.waiting_on[T.tid] = None`。
   - **情况 B（发现环）**：
     - **绝不休眠**（因此任何长度 k ≥ 2 的跨线程等待环在形成闭环的最后一条边登记前即被截断，死锁在数学上被彻底排除！）。
3. **步骤 3 — 确定性环规范化（Deterministic Cycle Canonicalization）**：
   - 若不加规范化，单线程运行时从 `A` 出发报告 `A -> B -> A`，而双线程并行时可能由线程 1 率先从 `B` 闭合环并报告 `B -> A -> B`，从而破坏 `threads=1 == threads=N` 的逐比特诊断一致不变量。
   - 规范化协议如下：
     1. 从 `chain` 与线程 `T` 本地 `active_stack` 中提取精确的最小闭环序列 `C = [u₀, u₁, ..., u_{k-1}]`（剔除环外前缀）；
     2. 在 `AnalUnit` 的全序 `Ord`（先按 `kind`，再按 `id`，再按 `sub`）下找出唯一最小元素 `u_min = min(C)`；
     3. 循环旋转 `C` 使 `u_min` 位于索引 `0`，得到 **100% 调度无关的规范环序列** `C_canon`；
     4. 通过 `DiagnosticStore::record_cycle_once(u_min, canonical_cycle)` 将环诊断原子挂接至 `u_min` 并按规范环内容去重——即便双线程在纳秒级窗口内几乎同时探测到同一个环，全编译也严格只产出**唯一一条完全相同的诊断**；
     5. 返回 `Err(ElabError::Cycle)`，让调用链干净展开并将受影响槽位安全置为 `Failed` / `TransitiveFail`。

#### 三线程交错环检测时序推演

假设三个常量构成三角环 `const A = B + 1; const B = C + 1; const C = A + 1;`：
1. `t0`：Thread 0 抢占 `ConstVal(A)`，Thread 1 抢占 `ConstVal(B)`，Thread 2 抢占 `ConstVal(C)`。
2. `t1`：Thread 0 请求 `ConstVal(B)`（由 Thread 1 持有）。持锁检查 `waiting_on[1] == None`（无环），登记 `waiting_on[0] = (T1, B)` 后进入窃取/等待。
3. `t2`：Thread 1 请求 `ConstVal(C)`（由 Thread 2 持有）。持锁检查 `waiting_on[2] == None`（无环），登记 `waiting_on[1] = (T2, C)` 后进入窃取/等待。
4. `t3`：Thread 2 请求 `ConstVal(A)`（由 Thread 0 持有）。持锁沿 `waiting_on` 追踪：`cur = T0` → `edge = (T1, B)` → `cur = T1` → `edge = (T2, C)` → `edge.target_owner == T2 == self.tid`！
5. Thread 2 立即检测到闭环 `[A, B, C]`，旋转至最小元素 `u_min = ConstVal(A)`，经 `record_cycle_once` 落盘唯一环诊断，返回 `Err(ElabError::Cycle)` 并将 `ConstVal(C)` 标记为失败同时唤醒等待它的 Thread 1 → Thread 1 收到 `TransitiveFail` 结束 `ConstVal(B)` 并唤醒 Thread 0 → 全链路在微秒内全部安全解开，**零死锁、零重复报错、输出与单线程逐字一致**！

#### `WaitGraph` 极端竞态与错误传播边界剖析

在实际多核压力下，环检测与错误传播还必须正确处置以下四类极端边界：

| 边界情形 | 触发条件 | 确定性处置与安全保证 |
|---|---|---|
| **双线程同时闭合同一环** | Thread 0 与 Thread 1 几乎同时请求对方持有的单元，并先后进入 `wait_graph.lock()` | 因为 `wait_graph` 受互斥锁串行保护，第一个进锁者看到对方尚未登记 `waiting_on` 会先登记边，第二个进锁者立刻沿边回溯到自身并检测到环；即便存在更复杂的双分支同时成环，`DiagnosticStore::record_cycle_once(u_min, canonical_cycle)` 按规范化序列哈希去重，保证全局仅输出 1 条相同诊断 |
| **自环（Self-Cycle）** | 单个单元直接递归请求自身（如 `const X: i32 = X + 1;`） | 步骤 1 线程内快检直接发现 `owner_tid == self.tid`，零加锁构造单元素规范环 `[ConstVal(X)]`，不触碰 `WaitGraph` |
| **等待链中某节点 Panic 投毒** | 链 `T0 -> T1 -> T2` 中 `T2` 发生内部编译器 panic | `T2` 的 `InFlightGuard::drop` 立即将 `T2` 槽位置为 `Tag::Poisoned` 并唤醒 `T1`；`T1` 清空 `waiting_on[T1]` 向上返回 `ElabError::Poisoned` 并级联唤醒 `T0`，整条等待链毫秒级优雅解开 |
| **根错误 vs 次生错误噪音抑制** | `DeclSig(foo)` 报语法/类型错误进入 `Tag::Failed`，随后 300 个函数体调用 `foo()` | 300 个调用方命中 `Tag::Failed` 后仅收到 `ElabError::TransitiveFail`，绝不生成“未知函数 / 类型不匹配”等 300 条雪崩次生报错；若某调用方自身函数体内还有其他独立不依赖 `foo()` 的错误，可继续局部分析并在不触发 `foo` 链处正常报告 |

#### 良性递归 vs 真实语义环对照表

| 依赖模式 | 是否构成语义环？ | `Fcu` 处理机制 |
|---|---|---|
| 递归函数 `fn f()` 调用自身 `f()` | **否** | `FnBody(f)` 仅依赖 `DeclSig(f)`，绝不依赖 `FnBody(f)` |
| 互指指针结构体 `struct A { b: *B }`、`struct B { a: *A }` | **否** | 指针字段布局只依赖目标 `NominalHeader(B)`，不需要 `NominalLayout(B)` |
| 互递归常量 `const A: i32 = B + 1; const B: i32 = A + 1;` | **是（非法）** | `ConstVal(A) <-> ConstVal(B)` 由 `WaitGraph` 确定性检测并规范化报错 |
| 按值无限递归结构体 `struct A { b: B }`, `struct B { a: A }` | **是（非法）** | `NominalLayout(A) <-> NominalLayout(B)` 由 `WaitGraph` 确定性检测并规范化报错 |
| 验证期互递归函数 `fn f()` ↔ `fn g()`（清理/内存效应不动点） | **良性 SCC** | `AnalUnit::FnVerify` 在本地通过 Tarjan 强连通分量（SCC）不动点迭代求解（见 [04-downstream-no-package.md](04-downstream-no-package.md)），绝不把互递归调用图当成致命环错误 |

以下 Flurry 代码清晰划定了上述合法递归与非法语义环的精确边界：

```flurry
-- 合法 1：普通递归函数（FnBody(fact) 仅依赖 DeclSig(fact)）
fn fact(n: u64) -> u64 {
    if n <= 1 {
        return 1;
    }
    n * fact(n - 1)
}

-- 合法 2：通过指针打破按值布局依赖的互递归结构体
struct NodeA {
    next: ?*NodeB,
    tag: u32,
}

struct NodeB {
    back: ?*NodeA,
    weight: u32,
}

-- 拒绝 1：互递归常量（ConstVal(A) <-> ConstVal(B) 触发 WaitGraph 确定性环错误）
-- const A: i32 = B + 1;
-- const B: i32 = A + 1;

-- 拒绝 2：按值无限嵌套结构体（NominalLayout(BadA) <-> NominalLayout(BadB) 触发环错误）
-- struct BadA { b: BadB }
-- struct BadB { a: BadA }
```

---

### 4.4 工作窃取与 LPT 线程池集成（零核心停顿）

如果工作线程每逢命中另一个线程的 `InProgress` 单元就直接在操作系统 `Condvar` / `futex` 上阻塞休眠，极易导致**线程饥饿（thread starvation）**：例如 8 个工作线程同时卡在等待 1 个耗时较长的 `ConstVal` 或 `ImplBucket` 上，而队列里还有 400 个彼此完全独立的 `FnBody` 单元无人问津，多核利用率瞬间跌至 12.5%。

#### 协作式工作窃取等待循环

`Fcu::scheduler` 采用**全局 LPT 注入队列（Injector）+ 每线程 Chase-Lev 工作窃取双端队列**（例如基于 `crossbeam-deque`）：

1. **LPT 降序根任务入队（Longest Processing Time First）**：
   - 在函数体检查阶段启动时（`luna check` / `luna build` / `luna test`），所有根单元（`FnBody`、`ComptimeBlock`、`FnVerify`）使用有界 HIR 表达式权重估算器 `hir_body_weight`（单函数遍历节点上限严格封顶为 **2,048 个节点**，已在旧 `parallel.rs:1210` 验证有效）打分，并按**权重降序**推入全局注入队列。
   - **长尾消除效应**：重型函数（例如 `json_kit/src/dom.fl` 中的大型解析状态机、`std` 中的复杂格式化与排序泛型体）在 `t = 0` 时刻就立刻被分发到不同物理核心同步开跑，避免在编译收尾阶段只剩 1 核苦跑超长尾任务、其余 15 核空转。
2. **等待期间的协作式任务窃取**：
   当线程 `T` 等待 `u_target`（状态为 `InProgress { owner_tid }`）时，先尝试主动窃取可独立运行的就绪根单元，而不是立刻陷入内核休眠：

   ```rust
   while decode_tag(slot.state.load(Ordering::Acquire)) == Tag::InProgress {
       if self.steal_depth < MAX_STEAL_NESTING { // MAX_STEAL_NESTING = 8
           if let Some(stolen_unit) = self.try_steal_ready_unit() {
               // 运行独立窃取任务期间临时清除 waiting_on 边
               //（防止无关单元之间产生虚假环误报！）。
               let saved_edge = self.clear_wait_edge();
               self.steal_depth += 1;
               let _ = self.drive_unit(stolen_unit);
               self.steal_depth -= 1;
               // 窃取任务结束后，先快检目标是否已完成；若仍在运行则重装等待边并重新验环！
               if decode_tag(slot.state.load(Ordering::Acquire)) != Tag::InProgress {
                   break;
               }
               self.reinstall_wait_edge_or_cycle(saved_edge)?;
               continue;
           }
       }
       // 队列中已无可窃取的就绪根任务（或已达 steal_depth=8 栈深上限）：
       // 将栈上 WaitNode 挂入 slot.wait_head 并通过 futex/parking_lot 休眠，
       // 直至 owner_tid 将 slot 切离 InProgress 并将本线程唤醒！
       slot.park_until_done(expected_state);
   }
   ```

#### 协作窃取与 `WaitGraph` 交互的健全性证明

围绕窃取任务临时清除 `waiting_on` 边是否会隐藏真实死锁或制造虚假环？以下三条设计不变量保证该协议 **100% 健全且栈有界**：

1. **为什么清除 `waiting_on` 不会造成虚假环**：当线程 `T` 转去执行 `stolen_unit` 时，`T` 在物理上确实**没有阻塞**在 `u_target` 上，此时如果有另一线程查询 `T` 持有的单元，`T` 并不处于对 `u_target` 的等待状态，因此清除旧 `waiting_on` 边精确反映真实因果。
2. **为什么绝不会遗漏真实死锁（单向根任务窃取约束）**：
   - `try_steal_ready_unit()` **只允许窃取根级任务**——即 `FnBody`、`FnVerify` 或 `CodegenUnit`，且任何头部/常量/类型单元（第 4.1 节层 1：`0..=15`）都**永远不会依赖**一个普通不透明根 `FnBody`、`FnVerify` 或 `CodegenUnit`。
   - 同时，`ThreadScratch::active_stack` 仍完整保留着 `T` 被暂停的外层单元（`WaitGraph` 为每个线程保留所有暂停的 `active_units` 或直接以“被暂停的头单元永不被窃取的根任务依赖”确保无反向路径）。
   - 即便 `stolen_unit` 自身在运行中又请求了 `u_target` 或触发了 `T` 栈上的外层单元，线程内 `active_stack` 快检或 `reinstall_wait_edge_or_cycle` 也会立刻准确捕获。
3. **为什么不会发生栈溢出**：`steal_depth` 硬上限为 `MAX_STEAL_NESTING = 8`。一旦某线程连续嵌套窃取达到 8 层，就会停止继续窃取并安分进入 `park_until_done` 休眠，保证每个工作线程的调用栈和 `ThreadScratch::bump_pool` 深度严格有界。

#### 工作线程主循环与 `hir_body_weight` LPT 启发式设计

每个工作线程（包括 `threads=1` 时的主线程 `tid=0`）运行完全相同的主调度循环，按**局部性优先 → 全局 LPT 批取 → 随机窃取 → 低功耗休眠**四级递进取活：

```rust
pub fn worker_main_loop(pt: &mut PerThread<'_>) {
    let mut rng_state = (pt.tid.0 as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    loop {
        // 1. 优先从本线程 Chase-Lev 队列 LIFO 弹出（最高 L1/L2 缓存热度）
        if let Some(unit) = pt.pop_local_work() {
            pt.execute_root_unit(unit);
            continue;
        }
        // 2. 从全局 LPT 注入队列批量窃取（steal_batch_and_pop），将余下任务直接压入本地队列，
        //    大幅摊薄全局队列原子竞争！
        if let Some(unit) = pt.fcu.scheduler.injector.steal_batch_and_pop(pt.local_worker()) {
            pt.execute_root_unit(unit);
            continue;
        }
        // 3. 随机轮询其他工作线程的 Chase-Lev 队列尾端窃取（FIFO 端，偷取最大/最老任务）
        if let Some(unit) = pt.steal_from_random_peer(&mut rng_state) {
            pt.execute_root_unit(unit);
            continue;
        }
        // 4. 所有队列均为空：原子递增 idle_workers；当全部 N 个线程进入空闲且无待派发任务时，
        //    结束本轮调度，否则进入低功耗 park 等待新任务唤醒。
        if pt.fcu.scheduler.park_or_finish(pt.tid) {
            break;
        }
    }
}
```

**`hir_body_weight` 权重估算器设计考量**：
- 为什么必须在入队前对根 `FnBody` 按降序排列？在真实编译器工作负载中，函数体细化耗时服从显著的长尾幂律分布——最重的 2% 函数（如大型 `match` 分发器、泛型排序、宏展开后的解析器状态机）往往消耗 30%–45% 的 CPU 时间。
- `hir_body_weight` 直接扫描 `FileHir` 表达式数组，对普通表达式计权 `1`，对嵌套 `match` / 泛型调用 / `inline when` / 闭包计权 `4–8`，并在访问累计达到 **2,048 个节点**时立即封顶返回（确保预扫描全部根函数的总耗时严格 `< 2 ms`）。按该权重降序注入全局队列后，最重的函数第一时间占据独立核心，实测在 8–16 核上可将尾延迟不平衡率压至 `< 5%`。

---

### 4.5 确定性保证与 `threads=1` vs `threads=N` 零分歧不变量

多线程编译最容易沦陷的陷阱是“结果随核数与调度漂移”（例如诊断顺序随机、合成类型名变化、或 `.flimg` 哈希不可复现）。`Fcu` 将每一处潜在非确定性根源全部在数据结构层面彻底封死：

| 潜在非确定性来源 | 旧 `Checker` + `parallel.rs` 临时补丁 | 新 `Fcu` 结构性绝对保证 |
|---|---|---|
| 源码声明 ID | 来自合并后 `hir::Package` 的 `OwnerId` | 在并行阶段启动前，严格按 `(拓扑 PackageId, 字典序 FilePath, 源码项顺序)` 确定性预分配 `DeclId(u32)` |
| 生成 / 开放函数实例 ID | 工作线程局部 `next` 计数器 + `IdRemapper` + 串行合并 | 内容寻址 `OpenInstanceTable::get_or_intern(Hole 规范化 OpenInstanceKey)` —— **相同键永远命中同一逻辑实例** |
| 合成 `BuildStruct` / `BuildEnum` / `BuildNewtype` ID | 全局 `DefinitionIdentities` 计数器（触发 `mutated_global_world` 单核回退！） | 确定性出处键 `(parent_anal_unit, unit_local_seq)` —— 单飞所有者保证任意线程数下 `local_seq` 逐一相同 |
| 临时局部变量 ID | 全局 `next_temporary_binding: u32` + `temp_shift` 重偏移 | 严格限于单元局部的 `UnitElab::next_temp_local: u32`，每个 `AnalUnit` 独立从 `0` 递增 |
| 宏展开出处区间 | 全局 `Vec<ExpansionSource>` + `exp_shift` 重偏移 | 严格限于单元局部的 `BodyIr::expansion_sources` |
| 全局运行时源（`&STATIC`、`&CONST`） | 全局 `next_runtime_id: u32` + `rt_remap` | 按 `GlobalRuntimeOrigin` 键控的内容寻址 `Fcu::runtime_origins` |
| 诊断与警告输出顺序 | 依赖 `WorkerDelta::warnings` 的串行合并顺序 | 按 `AnalUnit` 隔离的 `DiagnosticStore`（对标 Zig `Compilation.zig:4017-4056`）；最终报告前统一按 `(FileId, byte_start, byte_end, severity, AnalUnit, msg)` 确定性排序 |
| 驻留 `TermId` 的原始数值 | 依赖线程分配次序的 `(tid << shift) \| local_idx` | **铁律**：裸整数 `TermId` 永不直接序列化、永不混入语义指纹（`HirItemHash` / `.flimg` 哈希一律基于结构化内容哈希 / `StableDefHash128`）、永不用作代码生成或诊断的映射排序键！ |
| `threads=1` 与 `threads=N` 分支分歧 | `if worker_count > 1 { parallel_check... } else { sequential... }` | **零 `if parallel` 分支！** `threads=1` 与 `threads=N` 运行完全相同的 `Fcu` + `PerThread(tid=0)` + `UnitElab` + `UnitTable` 代码路径 |

#### 形式化等价不变量（Formal Equivalence Invariant）

> 对于任意合法或非法的输入源码树 `S`，以及任意两组工作线程数配置 `N₁ = 1` 与 `N₂ ≥ 2`：
> 1. 编译器输出的诊断错误与警告全集（包括精确的先后顺序、源码跨度、次要注释与规范化环路径）必须**逐比特完全一致（bit-identical）**。
> 2. 编译器细化产出的逻辑 `DeclId` 集合、`OpenInstanceKey` 集合、`FnVerificationSummary` 证书集合，以及最终发射的 LLVM IR 与 `.flimg` 归档载荷必须**在语义与结构上完全一致**。

#### 工程回归防线（双配置差分检查）

由于 `threads=1` 与 `threads=N` 共用同一套引擎且满足上述形式化不变量，CI 测试套件可以对任意集成用例直接执行双配置差分断言：
- 运行 `luna check --jobs=1` 与 `luna check --jobs=8`（或随机打乱工作窃取种子），直接比对 stderr 诊断输出字节流与 `.flimg` 语义指纹摘要；任何差异都直接定位为违反上表某条约束的确定性缺陷（例如某处误用 `TermId` 裸值作为 `BTreeMap` 排序键遍历发射代码）。

#### `StableDefHash128` 与 `TermId` 结构化指纹隔离协议

因为 `SemanticPool` 为了实现无锁线程本地追加，将新驻留的 `TermId` 编码为 `(tid << shift) | local_idx`（见 [01-semantic-pool.md](01-semantic-pool.md)），同一个逻辑类型（例如 `Vec<u32>`）在 `--jobs=1` 和 `--jobs=8` 下可能分配到数值完全不同的 `TermId`。如果不加隔离地把 `TermId.0` 喂给增量指纹哈希器，就会导致跨线程数或跨进程 `.flimg` 缓存彻底失效！

`Fcu` 通过**结构化内容指纹（`StableDefHash128`）**严格隔离内部驻留编号与外部可复现指纹：

1. **声明身份先映射为 `StableDefHash128`**：
   - 任何 `DeclId` 在参与指纹计算或 `.flimg` 跨包导出时，都先查询其确定性 128-bit 稳定身份：
     - 静态源码声明：`BLAKE3(package_semantic_id, canonical_module_path, decl_kind, decl_name, disambiguator)`；
     - 编译期合成声明：`BLAKE3(parent_stable_def_hash, parent_anal_unit_kind, site_seq)`（或纯结构构造子描述子的结构化哈希）。
2. **`TermId` 按结构递归哈希（带线程无关记忆表）**：
   - 计算任意 `Dependee` 的 128-bit 输出指纹（用于第 5.3 节 Early Cutoff 比对）时，哈希器遍历 `SemanticPool` 中的结构节点标签、常量字面量、`SymId` 的 UTF-8 字节串以及声明的 `StableDefHash128` —— **绝不把裸 `TermId.0`、`SymId.0` 或 `OpenInstanceId.0` 整数直接混入 BLAKE3/XXH3 状态**！
   - 每个 `TermId` 的 128-bit 结构哈希本身可按需惰性缓存于 `SemanticPool` 的冷哈希列中（只计算一次，之后 `O(1)` 复用），既保证绝对的跨核逐比特可复现，又避免对深层嵌套泛型类型重复递归哈希。
3. **诊断输出六元组全序键**：
   - 在编译结束汇总 `DiagnosticStore` 时，所有活动单元的诊断条目按严格全序六元组排序：
     `(FileId, span.start_byte, span.end_byte, severity_rank, AnalUnit, message_bytes)`
   - 若一条诊断附加了多条次要标注（notes / related spans），次要标注自身也按 `(FileId, span.start_byte, message_bytes)` 排序；环诊断则已由第 4.3 节旋转至唯一最小元素 `u_min`。因此即使 16 个工作线程以完全随机的相对时序发现错误，终端呈现给用户的诊断流依然 100% 逐字节一致。

---

## 5. Zig 风格池化 `DepGraph` 与增量早停剪枝

增量编译的成败取决于两项正交指标：**图存储密度**（维持百万级依赖边不能反客为主消耗数百 MB 内存）与**失效剪枝精度**（编辑叶函数体或向模块添加无关符号不能触发级联重算）。本节规范的 `DepGraph` 将 Zig `InternPool.zig` 的 16 字节池化十字链表、`Zcu.zig` 的 `potentially_outdated`（PO）引用计数早停算法，与 Flurry 的五阶段增量漏斗（[../incremental-architecture.md](../incremental-architecture.md)）和 2-bit 状态位图（[../dod-and-parallelism.md](../dod-and-parallelism.md)）深度融合。

### 5.1 完整 `Dependee` 分类体系

融合 Zig `InternPool.Dependee`、Flurry 五阶段增量漏斗以及 `compiler/query/src/push_pull.rs::SlotKey`，定义编译器中所有可被 `AnalUnit` 订阅的细粒度语义事实：

```rust
/// `AnalUnit` 可以依赖的每一类细粒度可观测语义事实。
/// 所有变体均为 Copy，大小严格控制在 12–16 字节，零堆 String（所有名称均为 SymId(u32)）。
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Dependee {
    /// 阶段 4/5 中声明头部的 AST/HIR 结构哈希（签名、可见性、子句、字段列表）。
    /// 仅修改空白、注释、源码字节偏移或函数体实现时保持完全不变！
    SrcHeaderHash(DeclId),
    /// 阶段 4/5 中声明函数体的 AST/HIR 结构哈希。
    /// 仅由 `FnBody(decl)` 自身、透明体（`comptime fn`、`inline fn`、`quote fn`、泛型体）
    /// 或私有推断函数订阅。
    SrcBodyHash(DeclId),

    /// 声明经细化后的签名、子句、Trait 能力要求、默认值与契约。
    DeclSig(DeclId),
    /// 名义类型（struct / enum / newtype）经细化后的字段/变体类型与属性。
    NominalHeader(DeclId),
    /// 名义类型计算后的字节大小、对齐、字段偏移以及位打包合法性状态。
    NominalLayout(DeclId),
    /// 编译期常量求值结果（`TermId`）。
    ConstVal(DeclId),
    /// 静态项声明的类型与属性。
    StaticDecl(DeclId),
    /// 类型别名经细化后的契约与作用域。
    AliasDef(DeclId),
    /// Trait 头部、成员列表与两相阶段（runtime / comptime / both）。
    TraitHeader(DeclId),
    /// 关联类型等式或关联常量初始化器配方。
    TraitAssoc(DeclId),

    /// 分桶匿名 impl 集合 `(TraitDeclId, TypeHeadKey)`。
    /// 修改某个 impl 方法的函数体绝不会使此 Dependee 失效！
    ImplSet { trait_id: DeclId, head: TypeHeadKey },
    /// 某个 Trait 的覆盖实现列表（`BlanketList(TraitID)`）。
    BlanketImplSet(DeclId),
    /// 分桶固有方法/关联常量集合 `(TypeHeadKey, method_name: SymId)`。
    InherentSet { head: TypeHeadKey, name: SymId },

    /// 被调函数的不可变 `FnVerificationSummary` 验证证书（内存效应、可达性、
    /// outcomes、析构需求、安全等级）。
    /// 当被调函数体被修改但摘要未变时，实现 FnVerify 级别早停剪枝！
    FnSummary(DeclId),

    /// 点对点模块导出槽 `ExportSlot(Module, Name)` —— 同时完整覆盖负依赖
    /// （如通配导入 `use M.*` 期间查得的 `None`）！向模块 `M` 新增无关符号 `bar`
    /// 只会弄脏 `ModuleExport(M, "bar")`，绝不波及 `ModuleExport(M, "foo")`！
    ModuleExport { module: ModuleId, name: SymId },
    /// 某模块导出的 Trait 集合（专门隔离点号方法查找依赖）。
    ModuleExportedTraits(ModuleId),

    /// 某包读取的单个受追踪 `build.*` 构建配置键。
    BuildConfigKey { pkg: PackageId, key: SymId },
    /// 开放函数在其非根模块子树内的候选集合。
    OpenCandidates(DeclId),
    /// 构造宏实现及其传递闭包哈希。
    MacroClosure(DeclId),
}
```

#### 为什么这 18 种 `Dependee` 能够精确阻断“伪失效风暴”？

下表按失效阻断层次剖析每一类 `Dependee` 的精确边界与增量剪枝价值：

| 依赖分层 | 包含变体 | 阻断哪类常见编辑的伪失效？ | 关键边界与负依赖规则 |
|---|---|---|---|
| **源码哈希层** | `SrcHeaderHash`、`SrcBodyHash` | 格式化、增删注释、插入空行、移动同一文件内无关函数导致源码行号/字节偏移变化 | 哈希剔除 `Span` 字节偏移；不透明普通 runtime 函数的调用方**绝不**订阅其 `SrcBodyHash` |
| **语义声明头层** | `DeclSig`、`NominalHeader`、`NominalLayout`、`ConstVal`、`StaticDecl`、`AliasDef`、`TraitHeader`、`TraitAssoc` | 修改签名注释/局部重排导致 `SrcHeaderHash` 变动但细化后 `TermId` 语义指纹完全一致 | `NominalHeader` 与 `NominalLayout` 拆分：修改字段对齐不影响仅通过 `*T` 引用该类型的函数 |
| **分桶方法解析层** | `ImplSet`、`BlanketImplSet`、`InherentSet` | 在模块中新增 `impl Display for TypeB` 绝不失效依赖 `impl Display for TypeA` 的任何单元；修改 `impl` 方法体绝不失效 `ImplSet` | 按 `(TraitId, TypeHeadKey)` 和 `(TypeHeadKey, SymId)` 双维度精确分桶；匿名 `impl` 遵循非根子模块局部性 |
| **验证摘要早停层** | `FnSummary` | 改动叶函数内部实现（例如重构循环或更换局部变量）而未改变内存效应/移动/清理/安全摘要时，所有调用方的 `FnVerify` 直接剪枝 | 摘要指纹对 `FnVerificationSummary`（80B Pod + `ExtraSlice` 内容）做 128-bit BLAKE3 哈希 |
| **点对点导出与负依赖层** | `ModuleExport`、`ModuleExportedTraits` | 向大模块 `std.io` 新增导出符号 `new_helper` 仅弄脏订阅 `"new_helper"` 的槽位，其余数百个使用 `use std.io.*` 引用 `Reader`/`Writer` 的模块毫发无损 | **负依赖规则**：当 `use M.*` 与局部名共同解析符号 `x` 且 `M` 中不存在 `x` 时，必须记录 `ModuleExport(M, "x") -> None`；一旦日后向 `M` 新增 `x`，该槽指纹从 `None` 变为 `Some(decl)`，精确唤醒可能产生遮蔽/歧义的调用方！ |
| **构建配置与元编程层** | `BuildConfigKey`、`OpenCandidates`、`MacroClosure` | 修改未被引用的 `build.feature_y` 键绝不重编译仅读取 `build.feature_x` 的包 | 每次在 `comptime` 中读取 `build.<key>` 自动向 `UnitElab::dep_sink` 写入 `BuildConfigKey { pkg, key }` |

##### 点对点负依赖（Negative Dependency）的 Flurry 示例推演

```flurry
-- 模块 m1 初始只导出 foo，不导出 helper
mod m1 {
    pub fn foo() -> i32 { 1 }
}

mod m2 {
    use .m1.*;

    fn helper() -> i32 { 2 }

    pub fn entry() -> i32 {
        -- 解析 `foo`：在 m1 找到 -> 记录 ModuleExport(m1, "foo") = Some(m1.foo)
        -- 解析 `helper`：先查 m1 未命中（记录负依赖 ModuleExport(m1, "helper") = None），
        --                再命中本地 m2.helper！
        foo() + helper()
    }
}
```

分析两种编辑操作对 `m2.entry` 的增量影响：
- **编辑 A**：向 `m1` 新增 `pub fn unrelated() -> i32 { 3 }`。
  - 仅 `ModuleExport(m1, "unrelated")` 指纹发生变化；`m2.entry` 未订阅该槽位，`FnBody(m2.entry)` 保持 **`Clean`（零重算）**！
- **编辑 B**：向 `m1` 新增 `pub fn helper() -> i32 { 99 }`。
  - `ModuleExport(m1, "helper")` 指纹从 `None` 变为 `Some(m1.helper)`；因为此前精确记录了负依赖，`m2.entry` 被精确唤醒并按通配解析与遮蔽/歧义规则重新检查！

---

### 5.2 池化双向 `DepEntry` 与 `free_dep_entries`

旧的 `compiler/query/src/push_pull.rs` 采用 `BTreeMap<SlotKey, NodeEntry { deps: Vec<_>, users: BTreeSet<_> }>`，为每一个节点分配堆 `String`、堆 `Vec` 以及独立的 `BTreeSet` 红黑树，导致增量图本身占用 ~180 MB 内存并在每次节点重分析时引发大规模堆分配/释放碎片。

`DepGraph` 改用 Zig 的**16 字节池化十字链表 Slab**（对标 `InternPool.zig:1008-1041`）：

```rust
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[repr(transparent)]
pub struct DepEntryIdx(pub u32);

impl DepEntryIdx {
    pub const NONE: Self = Self(u32::MAX);
}

/// 16 字节池化依赖边，将单个 `depender: AnalUnit` 链接到单个 `Dependee`。
/// 零逐边堆分配；O(1) 边插入，并在重分析前 O(deg) 批量摘链回收！
#[derive(Clone, Copy)]
#[repr(C)]
pub struct DepEntry {
    /// 依赖方 AnalUnit 的槽索引（`u32::MAX` 表示某 Dependee 链表的哨兵头节点）。
    pub depender: UnitSlotIdx,
    /// 双向链表：串联所有监听同一个 `Dependee` 的依赖方
    /// （用于 Push 失效广播与 Early-Cutoff 向上传播，支持 O(1) 中间节点摘除）。
    pub next_depender: DepEntryIdx,
    pub prev_depender: DepEntryIdx,
    /// 单向链表：串联同一个 `depender` 所监听的全部 `Dependee`
    /// （用于在重分析 `depender` 之前，O(deg) 顺链摘除全部陈旧边并归还 freelist）。
    pub next_dependee: DepEntryIdx,
}
// 精确大小：16 字节（每个 64 字节 CPU 缓存行精确容纳 4 条边！）。

pub struct DepGraph {
    /// 池化边数组 + O(1) 空闲列表（直接建模自 Zig 的 `dep_entries` / `free_dep_entries`）。
    inner: RwLock<DepGraphInner>,
    /// 按 `UnitSlotIdx` 索引的 2-bit 紧凑状态位图：
    ///   0b00 = Clean      （干净，无需处理）
    ///   0b01 = MaybeDirty （潜在过时 PO：`po_deps > 0` 或已入队）
    ///   0b10 = Computing  （本轮更新正在计算）
    ///   0b11 = Verified   （本轮纪元内已验证或重算完毕确认干净）
    /// 每个 64 字节缓存行可容纳 256 个 AnalUnit -> Push 扫描几乎 100% 命中 L1 缓存！
    status_bits: AtomicBitMap2,
}

struct DepGraphInner {
    entries: Vec<DepEntry>,
    free_entries: Vec<DepEntryIdx>,

    /// Dependee -> `entries` 中哨兵头节点 `DepEntryIdx` 的映射（按 Dependee 变体分表，
    /// 直接对应 Zig 的 `src_hash_deps`、`nav_val_deps`、`namespace_name_deps` 等）。
    dependee_heads: DependeeHeadTables,

    /// 按 `UnitSlotIdx` 直接索引的稠密数组 -> 该 `depender` 的 `next_dependee` 单链表头。
    first_dependency: Vec<DepEntryIdx>,

    /// Zig 风格 PO 引用计数表，驱动 Push-Pull 早停剪枝：
    ///   `potentially_outdated[u]` = 单元 u 当前尚未定论的上游 PO 依赖数量
    ///   `outdated[u]`             = 已确定必须重算的单元 u 当前剩余的上游 PO 依赖数量
    ///   `outdated_ready`          = 满足 `po_deps == 0`、可立即并行派发的确定过时单元队列
    potentially_outdated: FxHashMap<UnitSlotIdx, u32>,
    outdated: FxHashMap<UnitSlotIdx, u32>,
    outdated_ready: VecDeque<UnitSlotIdx>,

    /// 每个 Dependee 上一次发布的结果指纹（64-bit XXH3 / 128-bit BLAKE3），用于早停比对。
    dependee_fingerprints: FxHashMap<Dependee, u128>,
}
```

#### 十字交叉池化链表结构图示

```text
                Dependee A (哨兵头)                    Dependee B (哨兵头)
               ┌──────────────────┐                  ┌──────────────────┐
               │ depender = MAX   │                  │ depender = MAX   │
               └────────┬─────────┘                  └────────┬─────────┘
                        │ next_depender / prev_depender       │
                        ▼                                     ▼
               ┌──────────────────┐  next_dependee   ┌──────────────────┐
first_dep[U1]─▶│ DepEntry #10     ├─────────────────▶│ DepEntry #11     │──▶ NONE
               │ depender = U1    │                  │ depender = U1    │
               └────────┬─────────┘                  └────────┬─────────┘
                        │ next_depender / prev_depender       │
                        ▼                                     ▼
               ┌──────────────────┐                  ┌──────────────────┐
first_dep[U2]─▶│ DepEntry #24     │──▶ NONE          │ DepEntry #31     │──▶ NONE
               │ depender = U2    │                  │ depender = U2    │
               └──────────────────┘                  └──────────────────┘
```

#### 为什么采用“水平单链表 + 垂直双链表”？

1. **水平链（`next_dependee`）只需单向**：当单元 `U1` 重新细化完毕需要替换其依赖集时，我们总是从 `first_dependency[U1]` 从头到尾遍历整条链，因此不需要 `prev_dependee` 指针，直接省下 4 字节，将结构体精准压入 16 字节。
2. **垂直链（`next_depender` / `prev_depender`）必须双向**：当我们顺着 `U1` 的水平链走到 `DepEntry #10` 时，必须能在 **`O(1)` 时间**内把 `#10` 从 `Dependee A` 的依赖者列表中摘除（无需遍历 `Dependee A` 可能长达数千个节点的监听者列表！）。因为每个 `Dependee` 拥有固定的哨兵头节点，摘除操作连判空分支都很少：
   ```rust
   // O(1) 摘除条目 idx，并归还至 free_entries 池
   let e = inner.entries[idx];
   inner.entries[e.prev_depender].next_depender = e.next_depender;
   if e.next_depender != DepEntryIdx::NONE {
       inner.entries[e.next_depender].prev_depender = e.prev_depender;
   }
   inner.free_entries.push(idx);
   ```
3. **重分析时的批量刷新与零竞争设计**：
   - 在工作线程细化一个 `AnalUnit` 的整个过程中，**绝不在每次 `pt.ensure_*()` 时对 `DepGraph::inner` 加锁**！
   - 所有观察到的 `Dependee` 全部写入 `UnitElab::dep_sink` 的线程局部 `FxHashSet<Dependee>`（与 Zig `Sema.dependencies` 完全一致），期间零锁竞争、自动去重。
   - 仅在 `AnalUnit` 结束的瞬间，获取一次极短的 `DepGraph::inner` 写锁完成两步操作：
     1. 顺 `first_dependency[unit]` 摘除旧链中的全部 `DepEntry` 并压回 `free_entries`（`O(old_deps)` 整数改写，零堆释放）；
     2. 从 `free_entries` 弹出（不足时顺 `entries` 尾部追加）`new_deps.len()` 个槽位，头插至各 `Dependee` 哨兵节点之后，并串成新的 `first_dependency[unit]` 链。
   - **冷构建零开销旁路**：在无需持久化增量状态的冷 CLI 运行（例如 `luna check --no-cache`）中，通过单一布尔开关 `if fcu.deps.track_edges` 整体旁路 `dep_sink` 记录与 `DepGraph` 刷新，使冷构建在依赖图上的开销严格归零！

##### 单元退出批量提交参考实现（`commit_unit_deps`）与内存密度核算

```rust
impl DepGraph {
    /// 每个 AnalUnit 结束时仅调用一次，完成 O(old_deps) 摘链回收 + O(new_deps) 批量挂载。
    pub fn commit_unit_deps(&self, unit: UnitSlotIdx, new_deps: &FxHashSet<Dependee>) {
        if !self.track_edges {
            return;
        }
        let mut inner = self.inner.write();
        inner.ensure_unit_slot(unit);

        // 1. O(old_deps) 顺水平链摘除旧边并回收到 free_entries 池（零堆释放！）
        let mut cur = core::mem::replace(&mut inner.first_dependency[unit.0 as usize], DepEntryIdx::NONE);
        while cur != DepEntryIdx::NONE {
            let e = inner.entries[cur.0 as usize];
            inner.entries[e.prev_depender.0 as usize].next_depender = e.next_depender;
            if e.next_depender != DepEntryIdx::NONE {
                inner.entries[e.next_depender.0 as usize].prev_depender = e.prev_depender;
            }
            inner.free_entries.push(cur);
            cur = e.next_dependee;
        }

        // 2. O(new_deps) 从 freelist（不足则尾部追加）分配并头插进各 Dependee 哨兵链表
        let mut head_dependee = DepEntryIdx::NONE;
        for &dependee in new_deps {
            let sentinel = inner.get_or_create_sentinel(dependee);
            let idx = inner.alloc_entry();
            let old_first = inner.entries[sentinel.0 as usize].next_depender;

            inner.entries[idx.0 as usize] = DepEntry {
                depender: unit,
                next_depender: old_first,
                prev_depender: sentinel,
                next_dependee: head_dependee,
            };
            inner.entries[sentinel.0 as usize].next_depender = idx;
            if old_first != DepEntryIdx::NONE {
                inner.entries[old_first.0 as usize].prev_depender = idx;
            }
            head_dependee = idx;
        }
        inner.first_dependency[unit.0 as usize] = head_dependee;
    }
}
```

**`complex/flurry` 规模下 `DepGraph` + `UnitTable` 内存密度精确核算**（验证第 6.2 节 `~16 MB` 预算）：
- **500,000 条活跃依赖边**：`500,000 × 16 B` = **8.0 MB**（零逐边堆头、零红黑树颜色/父指针开销）；
- **128,000 个 `AnalUnit` 的 2-bit 状态位图**：`128,000 × 2 bits / 8` = **32 KB**（整张状态位图直接常驻单核 L1d 缓存！）；
- **128,000 个 `UnitSlot`**：`128,000 × 16 B` = **2.0 MB**；
- **`first_dependency` 稠密数组**：`128,000 × 4 B` = **512 KB**；
- **`Dependee` 哨兵表、指纹表与 `FrozenImplIndex` SwissTable**：约 **~5.4 MB**；
- **总计**：`8.0 + 0.032 + 2.0 + 0.512 + 5.4 ≈ 15.94 MB`，精确落在 `~16 MB` 预算线以内（较旧架构 `~180 MB` 压缩 **11 倍**）。

---

### 5.3 Push-Pull + `potentially_outdated` 引用计数早停算法

该算法直接改编自 Zig 的 `Zcu.zig:3050–3277`（`markDependeeOutdated`、`markPoDependeeUpToDate`、`markTransitiveDependersPotentiallyOutdated`、`findOutdatedToAnalyze`），并叠加 [../dod-and-parallelism.md](../dod-and-parallelism.md) 的 2-bit 状态位图以加速大范围扫描：

#### 三阶段执行协议

##### 阶段 1：阶段 1–5 输入差异 → 推送阶段（Push Phase，零语义计算）

当源文件被编辑后（例如在 `complex/flurry` 中修改 `fn main()` 内部的 1 行代码）：
1. 阶段 3–5 仅对变动的文件/项重新解析并降级为新 `FileHir`，计算每个项的 `HeaderHirHash` 与 `BodyHirHash`。
2. 若 `HeaderHirHash` 未变且 `fn main()` 是普通不透明函数，则**仅有** `Dependee::SrcBodyHash(main)` 被判定为变更源。
3. 对每个变更源调用 `mark_dependee_outdated(NotMarkedPo, SrcBodyHash(main))`：
   - 直接依赖者 `FnBody(main)` 被置入 `outdated[FnBody(main)] = 0`，立即进入 `outdated_ready` 队列，同时置 `status_bits[FnBody(main)] = MaybeDirty (0b01)`。
   - 所有传递依赖者（例如 `FnVerify(main)`）经由 `mark_transitive_dependers_potentially_outdated` 登记进入 `potentially_outdated`，其计数 `po_deps` 按入度精确累加（此处 `po_deps = 1`），状态位设为 `MaybeDirty (0b01)`。
   - 其余全部 163 个 sysroot 文件和工作区其他模块的所有 `AnalUnit` 保持 **`Clean (0b00)`** —— **零单元被触碰！**

##### 阶段 2：并行拉取 + 早停剪枝阶段（Pull + Early-Cutoff Phase）

工作线程池从 `outdated_ready` 批量弹出就绪单元并并行执行（LPT 权重降序派发）。算法的核心不变量是：**每一个进入 `outdated_ready` 的单元都严格满足 `po_deps == 0`**，意味着它的所有上游潜在过时依赖都已经先一步完成了重算或验证，因此绝不会基于陈旧的中间态做无用功！

当工作线程完成某 `unit` 的重分析，产出其对应 `Dependee` 的新 128-bit 指纹 `new_fp` 并与 `dependee_fingerprints[dependee]` 比对后，进入严格二分分支：

- **分支 A — 指纹未变（触发 Early Cutoff 早停剪枝！）**：
  - 调用 `mark_po_dependee_up_to_date(dependee)`：
    - 遍历 `dependee` 垂直双向链表中的每一个依赖方 `d`：
      - 若 `d` 位于 `outdated` 表：将 `outdated[d]` 减 1；若减至 `0`，立即将 `d` 推入 `outdated_ready` 队列，由空闲核并行接管。
      - 若 `d` 位于 `potentially_outdated` 表：将 `potentially_outdated[d]` 减 1；若计数减至 `0`，说明 `d` 的所有上游怀疑对象均已自证清白！立即从 `potentially_outdated` 移除 `d`，将其 `status_bits[d]` 翻回 **`Clean (0b00)`**，并**递归调用 `mark_po_dependee_up_to_date(d)`** 向更下游级联洗白！
  - **典型实战收益**：编辑叶函数 `fn helper()` 的函数体只会触发 `FnBody(helper)` → `FnVerify(helper)`。只要 `helper` 的 `FnVerificationSummary`（内存效应、移动/析构契约、安全等级）未变，`mark_po_dependee_up_to_date(FnSummary(helper))` 会在微秒级内将全部直接与间接调用者的 `FnVerify(caller)` 一次性翻回 `Clean` —— **下游重验证工作量严格为零！**
- **分支 B — 指纹确实改变（Propagate Dirty）**：
  - 更新 `dependee_fingerprints[dependee] = new_fp`。
  - 调用 `mark_dependee_outdated(MarkedPo, dependee)`：
    - 遍历 `dependee` 垂直链表中的每一个依赖方 `d`：
      - 若 `d` 原先位于 `potentially_outdated`（计数为 `old_po_deps`），将其从 `potentially_outdated` 升级迁入 `outdated` 表，赋予新剩余等待计数 `outdated[d] = old_po_deps - 1`（因为当前这条上游依赖刚结算完毕）；若 `old_po_deps - 1 == 0`，立即将 `d` 推入 `outdated_ready` 队列。
      - 若 `d` 已经在 `outdated` 中（因其他边更早升级），则仅将 `outdated[d]` 减 1；减至 `0` 时入队 `outdated_ready`。

##### 阶段 3：互递归环打破器（`find_outdated_to_analyze`）

当某一轮并行队列耗尽时，调度器执行三态裁决以优雅处理声明级互递归（例如 `DeclSig(A) <-> DeclSig(B)` 或 `FnVerify(f) <-> FnVerify(g)`）：

1. **情况 1：`outdated.is_empty()`**：
   - 说明所有确认过时的节点都已重算完成；此时若 `potentially_outdated` 中仍有残余节点，它们在图论上必定构成“与任何已变更根节点彻底断开的孤立闭环”（其彼此互相持有 `po_deps >= 1`）。
   - 直接清空 `potentially_outdated`，将它们的 `status_bits` 全部重置为 `Clean (0b00)`，增量更新圆满结束！
2. **情况 2：`outdated_ready` 非空**：
   - 将 `outdated_ready` 中的所有就绪单元按 LPT 权重排序后一次性分发给工作线程池并行执行。
3. **情况 3：`outdated` 非空但 `outdated_ready` 为空（确认处于互递归依赖环中）**：
   - 在 `outdated ∪ potentially_outdated` 集合中选取**依赖者扇出度最高**的单元（刻意跳过 `FnBody` 与 `ComptimeBlock`，优先打破头部/接口层互递归），将其强制提升至就绪态并执行分析，打破死锁引用计数僵局，随后循环回到阶段 2。

#### Push-Pull + PO 引用计数早停核心参考算法（对齐 Zig `Zcu.zig:3050–3277`）

以下四段精简算法完整刻画了 `DepGraphInner` 在推送、传递标脏、早停洗白与打破互递归时的精确状态不变量：

```rust
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum PoOrigin {
    /// 外部源码变更源（此前未计入下游 po_deps，因此直接依赖者无需减 1）
    NotMarkedPo,
    /// 曾处于 potentially_outdated 的上游节点刚刚重算完毕且指纹确实改变
    ///（其每个直接依赖者的 po_deps 里此前包含此边，升级时必须减 1）
    MarkedPo,
}

impl DepGraph {
    /// 将 dependee 的所有直接依赖者标记为确定过时（outdated），
    /// 并将其传递下游标记为潜在过时（potentially_outdated）。
    pub fn mark_dependee_outdated(&self, origin: PoOrigin, dependee: Dependee) {
        let mut inner = self.inner.write();
        let Some(head) = inner.dependee_heads.get(dependee) else { return };
        let mut cur = inner.entries[head].next_depender;
        let mut newly_marked: SmallVec<[UnitSlotIdx; 16]> = SmallVec::new();

        while cur != DepEntryIdx::NONE {
            let u = inner.entries[cur].depender;
            cur = inner.entries[cur].next_depender;

            match origin {
                PoOrigin::NotMarkedPo => {
                    if let Some(prev_po) = inner.potentially_outdated.remove(&u) {
                        // 从 PO 升级为确定过时，保留尚未结算的其他上游计数 prev_po
                        inner.outdated.insert(u, prev_po);
                        if prev_po == 0 {
                            inner.outdated_ready.push_back(u);
                        }
                    } else if !inner.outdated.contains_key(&u) {
                        inner.outdated.insert(u, 0);
                        inner.outdated_ready.push_back(u);
                        self.status_bits.set(u, Status2::MaybeDirty);
                        newly_marked.push(u);
                    }
                }
                PoOrigin::MarkedPo => {
                    if let Some(prev_po) = inner.potentially_outdated.remove(&u) {
                        let rem = prev_po.saturating_sub(1);
                        inner.outdated.insert(u, rem);
                        if rem == 0 {
                            inner.outdated_ready.push_back(u);
                        }
                    } else if let Some(rem) = inner.outdated.get_mut(&u) {
                        *rem = rem.saturating_sub(1);
                        if *rem == 0 {
                            inner.outdated_ready.push_back(u);
                        }
                    }
                }
            }
        }
        // 为所有首次变脏的节点，向其下游传递标记 PO 引用计数
        for u in newly_marked {
            self.mark_transitive_dependers_po(&mut inner, u);
        }
    }

    /// 广度优先向传递下游累加 `potentially_outdated[d] += 1`。
    fn mark_transitive_dependers_po(&self, inner: &mut DepGraphInner, root: UnitSlotIdx) {
        let mut worklist: VecDeque<UnitSlotIdx> = VecDeque::new();
        worklist.push_back(root);
        while let Some(u) = worklist.pop_front() {
            for dep_key in inner.dependees_produced_by(u) {
                let Some(head) = inner.dependee_heads.get(dep_key) else { continue };
                let mut cur = inner.entries[head].next_depender;
                while cur != DepEntryIdx::NONE {
                    let d = inner.entries[cur].depender;
                    cur = inner.entries[cur].next_depender;
                    if let Some(cnt) = inner.outdated.get_mut(&d) {
                        *cnt += 1;
                    } else if let Some(cnt) = inner.potentially_outdated.get_mut(&d) {
                        *cnt += 1;
                    } else {
                        inner.potentially_outdated.insert(d, 1);
                        self.status_bits.set(d, Status2::MaybeDirty);
                        worklist.push_back(d);
                    }
                }
            }
        }
    }

    /// 早停洗白：某 PO 上游节点重算后输出指纹完全未变！
    /// 逐级递减下游 `po_deps`；计数归零者立刻恢复 `Clean (0b00)` 并递归洗白其自身下游。
    pub fn mark_po_dependee_up_to_date(&self, dependee: Dependee) {
        let mut inner = self.inner.write();
        let mut clean_queue: VecDeque<Dependee> = VecDeque::new();
        clean_queue.push_back(dependee);

        while let Some(cur_dep) = clean_queue.pop_front() {
            let Some(head) = inner.dependee_heads.get(cur_dep) else { continue };
            let mut cur = inner.entries[head].next_depender;
            while cur != DepEntryIdx::NONE {
                let d = inner.entries[cur].depender;
                cur = inner.entries[cur].next_depender;

                if let Some(rem) = inner.outdated.get_mut(&d) {
                    *rem = rem.saturating_sub(1);
                    if *rem == 0 {
                        inner.outdated_ready.push_back(d);
                    }
                } else if let Some(rem) = inner.potentially_outdated.get_mut(&d) {
                    *rem = rem.saturating_sub(1);
                    if *rem == 0 {
                        inner.potentially_outdated.remove(&d);
                        self.status_bits.set(d, Status2::Clean);
                        for prod in inner.dependees_produced_by(d) {
                            clean_queue.push_back(prod);
                        }
                    }
                }
            }
        }
    }

    /// 调度下一批可并行分析的过时单元；若全部卡在互递归环上则挑最大扇出头单元破环。
    pub fn find_outdated_to_analyze(&self, unit_meta: &[AnalUnit]) -> Option<Vec<UnitSlotIdx>> {
        let mut inner = self.inner.write();
        if !inner.outdated_ready.is_empty() {
            return Some(inner.outdated_ready.drain(..).collect());
        }
        if inner.outdated.is_empty() {
            // 残余 potentially_outdated 必为无变更根支撑的孤立闭环 -> 全部洗白！
            for (u, _) in inner.potentially_outdated.drain() {
                self.status_bits.set(u, Status2::Clean);
            }
            return None;
        }
        // 破环策略：在 outdated ∪ potentially_outdated 中选依赖者扇出度最高且非 FnBody/ComptimeBlock 者
        let mut best: Option<(UnitSlotIdx, u32)> = None;
        for &u in inner.outdated.keys().chain(inner.potentially_outdated.keys()) {
            let kind = unit_meta[u.0 as usize].kind;
            if matches!(kind, AnalUnitKind::FnBody | AnalUnitKind::ComptimeBlock) {
                continue;
            }
            let fanout = inner.depender_fanout(u);
            if best.map_or(true, |(_, best_f)| fanout > best_f) {
                best = Some((u, fanout));
            }
        }
        let chosen = best
            .map(|(u, _)| u)
            .unwrap_or_else(|| *inner.outdated.keys().next().unwrap());
        inner.outdated.remove(&chosen);
        inner.potentially_outdated.remove(&chosen);
        Some(vec![chosen])
    }
}
```

#### 端到端状态演进追踪（三则真实编辑场景）

##### 场景 1：修改 `fn helper()` 实现体（未改变验证摘要）

假设调用链为 `main() -> mid() -> helper()`，依赖边为：
- `SrcBodyHash(helper)` → `FnBody(helper)` → `FnVerify(helper)` → `FnSummary(helper)` → `FnVerify(mid)` → `FnSummary(mid)` → `FnVerify(main)`。

| 步骤 | 动作 | `outdated_ready` | `outdated` | `potentially_outdated` | `status_bits` 变化 |
|---|---|---|---|---|---|
| 0 | 初始稳态 | `[]` | `{}` | `{}` | 全部 `Clean (0b00)` |
| 1 | Push：`SrcBodyHash(helper)` 变更 | `[FnBody(helper)]` | `{FnBody(helper): 0}` | `{FnVerify(helper): 1, FnVerify(mid): 1, FnVerify(main): 1}` | 上述 4 单元置 `MaybeDirty (0b01)` |
| 2 | Pull：重算 `FnBody(helper)` → `BodyIr` 指纹改变 | `[FnVerify(helper)]` | `{FnVerify(helper): 0}` | `{FnVerify(mid): 1, FnVerify(main): 1}` | `FnBody(helper) = Verified (0b11)` |
| 3 | Pull：重算 `FnVerify(helper)` → `FnSummary(helper)` 指纹**不变**！ | `[]` | `{}` | `{}`（级联减为 0 并清空！） | `FnVerify(helper) = Verified`; `FnVerify(mid)` 与 `FnVerify(main)` 瞬间翻回 **`Clean (0b00)`**！ |

**结果**：整次编辑仅重算了 `FnBody(helper)` 与 `FnVerify(helper)` 两个单元，耗时 `< 5 ms`，`mid` 与 `main` 零重算！

##### 场景 2：为 `struct Packet` 新增一个私有字段（某调用方仅传递 `*Packet`）

假设 `fn forward(p: *Packet)` 仅传递指针，而 `fn alloc_stack()` 在栈上按值分配 `Packet`：
- `forward` 仅订阅 `NominalHeader(Packet)`（不订阅 `NominalLayout(Packet)`，也不访问该新私有字段）；
- `alloc_stack` 订阅了 `NominalLayout(Packet)`。
- 修改 `Packet` 新增字段并重排对齐后，`SrcHeaderHash(Packet)` → `NominalHeader(Packet)` → `NominalLayout(Packet)` 发生更新：
  - `alloc_stack` 因其订阅的 `NominalLayout(Packet)` 指纹改变而被精确重算；
  - 若 `forward` 仅在签名中引用了名义头身份而无需展开字段表，进一步结合细粒度字段依赖与 `DeclSig` 指纹不变早停，调用 `forward` 的上游函数同样不会发生级联重算！

##### 场景 3：重构编译期常量表达式但求值结果不变（`ConstVal` 级早停剪枝）

考虑如下 Flurry 源码，其中常量 `RING_CAP` 控制定长环形缓冲区布局并被数十个函数引用：

```flurry
-- 编辑前：
-- pub const RING_CAP: usize = 2 + 2;

-- 编辑后（语义求值结果仍为 4，仅源码表达式重构）：
pub const RING_CAP: usize = 1 << 2;

struct RingBuf {
    slots: Array<u64, RING_CAP>,
    head: usize,
}
```

增量执行追踪：
1. **Push 阶段**：`SrcBodyHash(RING_CAP)` 变更 → `ConstVal(RING_CAP)` 进入 `outdated_ready`；下游 `NominalHeader(RingBuf)`、`NominalLayout(RingBuf)` 以及所有引用 `RingBuf` 的函数体进入 `potentially_outdated`。
2. **Pull 阶段**：重算 `ConstVal(RING_CAP)`，在 `ComptimeVm` 上求得常量值 `TermId(4usize)`，与旧 `dependee_fingerprints[ConstVal(RING_CAP)]` 比对——**完全相同！**
3. **Early Cutoff 剪枝**：`mark_po_dependee_up_to_date(ConstVal(RING_CAP))` 一次性将 `NominalHeader(RingBuf)`、`NominalLayout(RingBuf)` 及全部下游函数翻回 `Clean (0b00)`，总耗时不足 `1 ms`！

---

### 5.4 CSR + 高位单边内联磁盘快照

当编译器将本轮增量依赖图持久化到磁盘（`.flimg` 归档或工作区增量缓存，遵循 [../dod-and-parallelism.md](../dod-and-parallelism.md) §1.3）时，内存中活跃的池化 `DepEntry` 链表会被一次性压缩为一个支持**零拷贝 `mmap` 直接映射**的**压缩稀疏行（Compressed Sparse Row，CSR）**反向依赖区段：

```rust
#[repr(C)]
pub struct CsrDepSnapshotHeader {
    pub dependee_count: u32,
    pub edge_count: u32,
    pub offsets_byte_offset: u32, // 4KB 对齐切片：[u32; dependee_count + 1]
    pub edges_byte_offset: u32,   // 4KB 对齐切片：[u32; edge_count]
    pub status_bits_offset: u32,  // 2-bit 状态位图切片
}
// 针对 `offsets[i]` 的高位单边内联优化（High-bit single-edge inline optimization）：
//   如果 (offsets[i] & 0x8000_0000) != 0：
//     Dependee `i` 恰好只有唯一一个依赖方，其 UnitSlotIdx 直接内联编码于 `offsets[i] & 0x7FFF_FFFF`！
//     （为超过 70% 的单监听者 Dependee 彻底省去对 `edges[]` 数组的二次缓存未命中！）
//   否则：
//     依赖方集合位于 `edges[offsets[i] .. next_non_inline_offset]`。
```

#### 高位单边内联解码规则与缓存局部性分析

在真实 Flurry 代码库（如 `complex/flurry`）的统计分布中，超过 **70%** 的细粒度 `Dependee`（例如私有函数的 `SrcBodyHash(f)`、局部构造的 `FnSummary(f)`、单个 `FieldDefault`）恰好只有 **1 个**直接依赖方。若使用标准 CSR，每次查找这个唯一依赖方都必须先读 `offsets[i]` 和 `offsets[i+1]`，再跳到远处的 `edges[pos]` 数组，白白触发一次额外的 L2/L3 缓存未命中或页面缺页。

采用高位单边内联后，读取 `Dependee i` 的依赖方切片严格遵循如下解码协议：
1. 读取 4 字节 `entry = offsets[i]`；
2. 若 `(entry & 0x8000_0000) != 0`：立即返回单元素内联切片 `[UnitSlotIdx(entry & 0x7FFF_FFFF)]`，**完全不访问 `edges[]` 区段**；
3. 否则，`start = entry`；向后扫描找到第一个最高位为 `0` 的 `offsets[j]`（`j > i`）作为 `end`（因为写盘时所有多边项的起始偏移按单调非递减排列，且末尾哨兵 `offsets[dependee_count]` 恒为高位 `0` 指向 `edge_count`），返回零拷贝切片 `&edges[start..end]`。
4. 为了保证即使在连续出现多个单边内联项时查找 `end` 依然是严格 `O(1)`，压缩器在写盘时对所有单边项直接跳过 `edges[]` 写入，且若某多边项紧随大量内联项，也可通过维护紧凑的 `edge_len` 编码或保证每条多边项在 `edges[]` 首字存放长度（或利用辅助哨兵）实现严格有界查找；冷启动加载增量会话时，整个 CSR 快照直接 `mmap` 只读挂载，只有真正发生编辑且触发 Push 失效的极少数 `Dependee` 才会将其监听链表按需水化回内存态 `DepGraphInner`！

##### 从内存 `DepGraphInner` 压缩写入 CSR 的参考过程

```rust
pub fn compact_to_csr(inner: &DepGraphInner, dependees: &[Dependee]) -> CsrPayload {
    let mut offsets: Vec<u32> = Vec::with_capacity(dependees.len() + 1);
    let mut edges: Vec<u32> = Vec::new();
    let mut scratch: Vec<u32> = Vec::new();

    for &dep in dependees {
        scratch.clear();
        if let Some(head) = inner.dependee_heads.get(dep) {
            let mut cur = inner.entries[head].next_depender;
            while cur != DepEntryIdx::NONE {
                scratch.push(inner.entries[cur].depender.0);
                cur = inner.entries[cur].next_depender;
            }
        }
        // 确定性排序，确保 `.flimg` 磁盘字节流跨线程数逐比特一致！
        scratch.sort_unstable();
        scratch.dedup();

        if scratch.len() == 1 && (scratch[0] & 0x8000_0000) == 0 {
            // 高位单边内联：零次写入 edges[]！
            offsets.push(0x8000_0000 | scratch[0]);
        } else {
            offsets.push(edges.len() as u32);
            edges.extend_from_slice(&scratch);
        }
    }
    // 末尾哨兵恒为高位 0，标记 edges 总长
    offsets.push(edges.len() as u32);
    CsrPayload { offsets, edges }
}
```

注意上述压缩过程中对 `scratch` 执行的 `sort_unstable()` + `dedup()`：即便多线程并发完成不同 `AnalUnit` 并按不同顺序把边头插进 `DepEntry` 垂直链表，落盘的 CSR 切片依然**100% 确定性且逐比特可复现**，与第 4.5 节形式化等价不变量首尾呼应。

---

## 6. 淘汰的遗留脚手架与资源预算

### 6.1 本架构 100% 删除的文件与子系统

`Fcu` 架构的显著工程红利不仅是 20 倍加速与 44 倍内存压缩，更是对编译器代码复杂度的结构性外科手术——总计约 **12,400 行**极难维护的并发补丁、水化编解码器和全局撤销包装器将被 ~1,800 行正交、可组合、零分歧的 `Fcu` 基础设施彻底取代：

| 遗留文件 / 类型 | 约略代码行数（LOC） | 为何可 100% 删除及新替代组件 |
|---|---:|---|
| `compiler/elaboration/src/program/parallel.rs`（`fork_for_worker`、`WorkerDelta`、`IdRemapper`、`SharedOpenCache`、`SyncHirPackage`、`SyncBaseChecker`、`merge_delta_into_main`） | **3,638 LOC** | 由约 450 行 `UnitTable` + `WaitGraph` + `WorkStealingPool` 彻底取代 —— `1..=N` 线程统一走唯一无分歧代码路径！ |
| `compiler/elaboration/src/program/world_cache.rs`（`UpstreamDeclarationWorld`、`PrebakedWorldIndices`、`OwnerRange`、Phase A/B 水化编解码器） | **2,755 LOC** | 由零拷贝 `mmap` `.flimg` 上游包（[04-downstream-no-package.md](04-downstream-no-package.md)）+ 按需驱动的 `Fcu` 彻底取代 |
| `compiler/elaboration/src/program/incremental.rs`（`CachedUpstreamBodies`、`FLUB` v5 冷函数体索引、游标匹配副作用回放） | **3,504 LOC** | 由 `.flimg` + `DepGraph` PO 引用计数早停剪枝取代（彻底告别脆性全局游标耦合！） |
| `compiler/elaboration/src/program/checking_attempts.rs`（`UndoMatchPlans`、`UndoBTreeMap`、`UndoBTreeSet`、`UndoHashSet`、7 层全局检查点） | **~1,100 LOC** | 由约 250 行完全私有的 `UnitElab::LocalUndoLog` 取代 |
| `compiler/elaboration/src/program/generated_functions.rs`（`GeneratedFunctions::next`、`fork_shared`、`replay_bundle`） | **374 LOC** | 由内容寻址、Hole 规范化的 `OpenInstanceTable` 取代 |
| `program.rs` 中的 `TrackedMap`、`TrackedImplementations`、`CowArc`、`FilteredRequiredEntry`、`EarlyInherentIndex` | **~450 LOC** | 由 `DenseDeclTable`（`ChunkedOnceSlab`）+ `FrozenImplIndex` / `FrozenInherentIndex` 取代 |
| `compiler/hir/src/lib.rs::Package::lazy_bodies` 与全量世界 HIR 合并（`hir::definitions::fork_package`） | **~600 LOC** | 由按文件不可变的 `HirStore`（`Arc<FileHir>` / `.flimg`）取代 |
| **彻底移除的遗留并发/缓存脚手架总计** | **~12,400 LOC** | **由约 1,800 行简洁、可组合、零分歧的 FCU 基础设施全面替代（代码净减 > 10,600 LOC）** |

#### 清理遗留代码时的强制架构红线

在推进迁移与删除上述子系统时，必须严守四条红线，防止旧模式“借尸还魂”：
1. **禁止保留双轨并行开关**：一旦 `UnitTable` 接管驱动，禁止保留 `--legacy-parallel` 或 `if jobs > 1` 的分叉路径；
2. **禁止在 `Fcu` 中引入 `CowArc` 或 `TrackedMap`**：凡需要写时复制分叉才能并发读写的表，说明其归属层放错——要么拆成按 `DeclId` 单写者 `ChunkedOnceSlab`，要么下沉至 `UnitElab<'pt>`；
3. **禁止跨 `AnalUnit` 共享未冻结推断变量**：任何包含活动 `MetaId` 的 `InferenceTerm` 都不得跨越 `UnitElab` 边界写入 `Fcu`；
4. **禁止重新引入全局单调 ID 计数器**：所有新声明、新特化、新运行时身份一律遵守“预分配 / 出处键 / 内容寻址”三选一原则。

---

### 6.2 内存与并发资源预算（`complex/flurry`，8–16 核）

以大型真实工作负载 `complex/flurry` 在 8–16 核机器上运行冷启动 `luna check` 为锚点，逐项对比旧架构与 `Fcu` 架构的常驻内存峰值（RSS）：

| 内存子系统 | 旧 `Checker` + `parallel.rs`（`complex/flurry`） | 新 `Fcu` 架构（`complex/flurry`） | 缩减倍数 |
|---|---:|---:|---:|
| 语义类型 / 值表示 | ~2.8 GB（`Arc<Term>` / `Box<Term>` 堆树与大量深拷贝） | ~65 MB（`SemanticPool`，见 [01-semantic-pool.md](01-semantic-pool.md)） | **43x** |
| HIR 存储 | ~620 MB（合并后的全量 `hir::Package` + 急切物化的上游函数体） | ~18 MB（工作区 `FileHir` + 按需分页的 `mmap` sysroot `.flimg`） | **34x** |
| 声明目录表 | ~480 MB（40+ 棵 `BTreeMap<OwnerId,_>` + 工作线程间 `CowArc` 分叉副本） | ~14 MB（`DenseDeclTable` SoA Slab，全进程仅 1 份共享！） | **34x** |
| 每线程句柄与暂存区（16 线程） | ~1.4 GB（16 份分叉 `Checker` + `WorkerDelta` + `GeneratedFunctions` 克隆） | `16 × (64B PerThread + ~2 MB 可复用 BumpArena)` = **~32 MB** | **44x** |
| 开放函数特化实例 | ~680 MB（调用点 `RuntimeId` 污染键导致 2% 命中率 + 工作线程重复包） | ~12 MB（Hole 规范化 >90% 命中率 + 单飞去重） | **56x** |
| 在途 `BodyIr` 峰值（`luna check`） | ~1.9 GB（完整 `nir::Package` + 19 次 `cleanup_scratch_package` 整包克隆！） | **<= 24 MB**（有界在途预算；每个 `BodyIr` 在 `FnVerify` 后即刻释放！） | **79x** |
| `DepGraph` + `UnitTable` + 各类索引 | ~180 MB（`BTreeMap` 索引 + `PushPullEngine` 堆字符串节点） | ~16 MB（16B 池化 `DepEntry` + 2-bit 位图 + SwissTable 索引） | **11x** |
| **总峰值 RSS（`luna check` 冷启动）** | **8.06 GB** | **~181 MB**（远低于 `<= 500 MB` 预算红线，留有 2.7 倍安全余量！） | **44x** |

#### 时间预算与 `BodyIrBudget` 流式水位控制

除了将峰值 RSS 从 `8.06 GB` 压低至 `~181 MB`（为 `<= 500 MB` 预算留出充裕空间），端到端编译延迟目标同步拆解如下：

| 运行场景 | 旧基线 | `Fcu` 目标预算 | 主要加速杠杆 |
|---|---:|---:|---|
| **冷启动 `luna check`（8–16 核）** | `22.51s` | **`<= 1.1s`** | 上游 sysroot `.flimg` 零拷贝 `mmap`（消除全量解析与水化）、`DenseDeclTable` + `SemanticPool` 消除指针追逐、无锁单飞并行消除 `IdRemapper` 串行瓶颈、Hole 规范化将开放特化工作量削减 >10x |
| **脏叶增量编辑 `luna check`** | 数秒级（需水化/扫描大量上游与无关模块） | **`<= 150 ms`** | 阶段 3–5 仅重解析变更文件、Push 阶段 2-bit 位图 L1 扫描、PO 引用计数 + `FnSummary` 早停剪枝使无关模块保持 `Clean (0b00)` |
| **峰值内存水位（`luna build` / `test`）** | `> 8 GB` | **`<= 500 MB`** | `BodyIrStore` 启用 **`BodyIrBudget <= 64 MiB`** 流式限流：当需要保留 `BodyIr` 供下游 `CodegenUnit` 消费时，调度器优先推进已完成 `FnVerify` 的 CGU 发射并及时回收对应 `BodyIr` 槽位，避免在途函数体无限堆积 |

---

### 6.3 跨文档约束与交接契约

`02-fcu-and-concurrency.md` 处于四篇 `Fcu` 架构规范的调度与所有权中枢位置，以下三条跨文档接口契约构成硬性集成边界：

1. **与 [01-semantic-pool.md](01-semantic-pool.md) 的契约**：
   - `SemanticPool::intern` 从 `PerThread<'fcu>` 接收 `tid: ThreadId`，以无锁线程本地块追加方式分配新语义项，绝不回退到全局大锁。
   - 含有 `MetaId` 统一变量的 `InferenceTerm` 严格存活于 `UnitElab::inf`（由当前单元的 `BumpArena` 支撑），在写入任何 `Fcu` 表（`DenseDeclTable`、`OpenInstanceTable`、`ComptimeMemoTable`）之前**必须**完成冻结（freeze）为不可变 `TermId`。
   - `OpenInstanceKey` 将所有调用点局部 `RuntimeId` 规范化为去布鲁因 `Hole(u16)`，使 `OpenInstanceTable` 跨调用点高效去重带分配器参数的开放特化实例，同时通过调用点 `TypeRef { core, env }` 严格守住运行时依赖类型的区分边界。
2. **与 [03-body-ir-and-comptime.md](03-body-ir-and-comptime.md) 的契约**：
   - `ComptimeVm` 直接运行在 `pt: &mut PerThread<'fcu>` 与 `UnitElab::comptime_slots` 之上 —— **零 `nir::Package` 暂存构造、零编译期指针暴露**（编译期 `self` 完全通过 `ComptimeSlots` 值引用语义就地更新）。
   - 纯编译期调用（`pure comptime fn`）期间通过 `pt.ensure_*()` 自动将所有观测到的 `Dependee` 记录进 `pt.dep_sink`，并将定稿结果备忘录化存入 `Fcu::comptime_memo`；在试探性探测（`UnitElab::undo.in_speculative_probe() == true`）期间命中不可重放效应时，必须返回 `SpeculativeNonReplayable` 阻塞而不产生全局副作用。
   - 扁平 SoA `BodyIr` 直接拥有本单元私有的 `match_plans`、`pattern_infos`、`expansion_sources`、`safety_sites`、`return_empty_replacements` 与 `env_params`，彻底消除旧 `Checker` 中全部对应的包级全局边表。
3. **与 [04-downstream-no-package.md](04-downstream-no-package.md) 的契约**：
   - `AnalUnit::FnVerify(target)` 紧随 `AnalUnit::FnBody(target)`（或 `AnalUnit::OpenInstance(id)`）在**同一个工作线程**上连续执行（最大化 L2/L3 缓存命中），产出 80 字节 Pod `FnVerificationSummary`（附带 `Fcu::summary_extra` 中的 `ExtraSlice`）并发布至 `Fcu::decls.verify_summaries[decl]`；在 `luna check` 模式下，完成发布后立即原子清零 `Fcu::decls.bodies[decl]` 释放 `BodyIr` 内存。
   - 上游关闭包的 `.flimg` 归档直接零拷贝 `mmap` 映射到 `Fcu::hir`、`Fcu::pool`、`Fcu::decls`、`Fcu::impl_index` 以及 `Fcu::deps`（CSR + 高位单边内联快照），全程零反序列化且零急切上游声明细化。

#### 跨文档接口验收核对表

为保障四篇架构文档在实现期严格咬合、不出现隐式契约漂移，下表将全部跨文档交接不变量对应到具体的运行期断言与 CI 验证门禁：

| 交接边界 | 对应上游/下游规范 | 核心不变量 | 强制验证手段（断言 / CI 门禁） |
|---|---|---|---|
| **推断变量冻结边界** | [01-semantic-pool.md](01-semantic-pool.md) | 含 `MetaId` 的 `InferenceTerm` 永不写入 `Fcu` 任意表 | `SemanticPool::intern` 与 `DenseDeclTable::publish` 调试断言零未解 `MetaId` |
| **Hole 规范化与 `TypeRef` 隔离** | [01-semantic-pool.md](01-semantic-pool.md) | 不同 `allocator` 实例共享 `OpenInstanceId`，但 `TypeRef { core, env }` 保持严格不可互赋 | `Vec`/`String` 双分配器集成测试（正例缓存命中率 `> 90%` + 反例混赋编译拒绝） |
| **无编译期指针值引用** | [03-body-ir-and-comptime.md](03-body-ir-and-comptime.md) | `ComptimeVm` 直接运行在 `PerThread` + `UnitElab::comptime_slots`，绝不构造微型 `nir::Package` | `ComptimeSlots` 回滚单测 + 删除 `prepare_required_root` 静态检查 |
| **不可重放编译期效应守卫** | [03-body-ir-and-comptime.md](03-body-ir-and-comptime.md) & [../candidate-solving.md](../candidate-solving.md) | `in_speculative_probe() == true` 时禁止执行不可重放效应，返回 `SpeculativeNonReplayable` | `UndoCheckpoint::non_replayable_count` 调试断言 + 候选求解拒绝例 |
| **同核流式释放 `BodyIr`** | [04-downstream-no-package.md](04-downstream-no-package.md) | `luna check` 中 `FnBody(f) -> FnVerify(f) -> drop BodyIr(f)` 同线程完成，在途峰值 `<= 24 MB` | `BodyIrStore` 峰值水位统计断言 + `complex/flurry` RSS 回归基准 (`<= 500 MB`) |
| **零分歧多线程确定性** | 本文档 §4.5 & [04-downstream-no-package.md](04-downstream-no-package.md) | `--jobs=1` 与 `--jobs=8` 诊断字节流与 `.flimg` 语义指纹逐比特一致 | CI 双配置差分比对门禁（覆盖含环、含 `BuildStruct`、含 `open fn` 复合用例） |
| **CSR 与 PO 早停剪枝** | 本文档 §5 & [../dod-and-parallelism.md](../dod-and-parallelism.md) | 编辑叶函数体或重排常量表达式不重算无关下游；CSR 单边内联解码零越界 | 增量脏叶延迟门禁 (`<= 150 ms`) + CSR 往返压缩/水化属性测试 |

#### 纵向分阶段落地顺序与零回退纪律

为保证大型重构始终保持仓库可构建、可测试且不陷入双轨并存泥潭，实现与迁移按以下四个纵向里程碑依次推进（完整总路线图见 [00-overview-and-roadmap.md](00-overview-and-roadmap.md)）：

```text
阶段 M1：核心基础设施与数据层（Fcu + DenseDeclTable + UnitTable + WaitGraph）
  ├─ 落地 ChunkedOnceSlab、DenseDeclTable 17 列、UnitSlot 状态机与 WaitGraph 环规范化
  ├─ 以多线程压测（1..=16 核随机交错）验证无丢失唤醒、panic 投毒解套与环诊断去重
  └─ 同步接入 HirStore 的 FileHir 不可变封装，移除 SyncHirPackage 与 lazy_bodies 物化

阶段 M2：单飞驱动与局部回滚（PerThread + UnitElab + LocalUndoLog + OpenInstanceTable）
  ├─ 按第 3 节 9 个子系统顺序将 264 个 Checker 字段迁离并逐项核销
  ├─ 切换至 100% 局部 LocalUndoLog（彻底删除 UndoMatchPlans / UndoBTreeMap / UndoHashSet）
  ├─ 上线 Hole 规范化 OpenInstanceTable，在 Vec/String/JsonDoc 上验收 >90% 命中率
  └─ 切换至 WorkStealingPool + LPT 调度，100% 删除 parallel.rs（3,638 LOC）

阶段 M3：池化增量图与早停剪枝（DepGraph + PO Refcounts + CSR Snapshot）
  ├─ 接入 16B DepEntry 十字链表、2-bit 状态位图与 Zig 风格 PO 引用计数早停算法
  ├─ 接入 ModuleExport 负依赖、ImplSet/InherentSet 分桶与 FnSummary 早停
  └─ 实现 CSR + 高位单边内联快照压缩/加载，删除 incremental.rs 与 world_cache.rs

阶段 M4：零 nir::Package 闭环与全量性能门禁（接通 03 与 04）
  ├─ 切换 ComptimeVm 至 PerThread + ComptimeSlots，删除 prepare_required_root 缓存
  ├─ 接通同核 FnBody -> FnVerify -> drop BodyIr 流水线与 BodyIrBudget 限流
  └─ 在 complex/flurry 上执行最终门禁：冷启动 <= 1.1s / <= 500 MB，脏叶 <= 150 ms，
     --jobs=1 vs --jobs=8 诊断与指纹逐比特一致！
```

| 里程碑 | 核心删除目标 | 强制通过门禁 |
|---|---|---|
| **M1** | `SyncHirPackage`、`Package::lazy_bodies`、14 个 `active_*` 集合 | 10,000 次随机多核环检测与投毒模糊测试零死锁、零数据竞争（TSan/Miri 干净） |
| **M2** | `parallel.rs`、`checking_attempts.rs` 全局撤销、`generated_functions.rs` 顺序计数器 | 全量语义测试集 `--jobs=1` 与 `--jobs=8` 逐比特等价；开放特化命中率 `> 90%` |
| **M3** | `world_cache.rs`、`incremental.rs`、`FLUB` v5、`push_pull.rs` 字符串图 | 脏叶 `fn helper()` / `const` / 新增无关导出三类增量基准全部触发 Early Cutoff（`<= 150 ms`） |
| **M4** | `nir::Package`、`prepare_required_root`、全量 `cleanup_scratch_package` 克隆 | `complex/flurry` 冷启动 `luna check <= 1.1s`、峰值 RSS `<= 500 MB` |
