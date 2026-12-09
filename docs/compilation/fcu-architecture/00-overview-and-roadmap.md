# 00 — Flurry FCU 终态架构总览、统一契约与实施路线（淘汰 `nir::Package`，20x 加速目标）

> [!IMPORTANT]
> 本系列规格文档定义了 Flurry 编译器中端（`SemanticPool` / `Fcu` / `BodyIr` / `ComptimeVm` / `FnVerify` / `IirUnit` / `.flimg`）的**最终目标架构**，直接面向最终交付设计，**彻底淘汰 `nir::program::Package` 与 `iir::Package` 整包对象**，以 **`luna check` 20x 提速、16x 峰值内存压降** 为硬性验收目标。

---

## 一、性能与内存验收目标（硬性红线）

以实测基线 `tmp/json_bench/complex/flurry/`（1,300 行主文件 + `json_kit` + 6 内置包，AMD Ryzen 9 9950X3D 16C/32T）及 `packages/json_kit` 测试集为统一标尺：

| 场景 | 旧基线（`dev @ f0b2fe8a`） | 终态目标（20x 加速） | 核心消除项 |
|---|---|---|---|
| **冷启动 `luna check complex/flurry`** | `22.51 s` / **`8,062 MiB`** RSS | **`<= 1.10 s`** / **`<= 500 MiB`** RSS（预期 ~0.99 s / ~375 MiB） | 删 `fork_worker_checker` (+3.24 GiB)、删 19× `cleanup_scratch_package` (+3.58 GiB / 14.2 s)、删 24,228× `prepare_required_root` (8.8 CPU-s)、`OpenInstance` 命中率 2% → >90% |
| **热上游 + 叶文件改 1 行 `luna check`** | `20.74 s` / **`8,014 MiB`** RSS | **`<= 150 ms`** / **`<= 250 MiB`** RSS（预期 56–102 ms） | `.flimg` 零拷贝 `mmap` 挂载上游 + 池化 `DepGraph` 精确早期截断（Early Cutoff） |
| **冷启动 `luna build complex/flurry --release`** | `37.58 s` | **`<= 3.5 s`**（热增量 **`<= 0.6 s`**） | 直连 LLVM-C 并行 CGU + ThinLTO 缓存（消除 16.4 s 单模块文本 `.ll` 优化瓶颈） |
| **热 `luna test packages/json_kit`** | `56.19 s` / `5,788 MiB` RSS | **`<= 1.8 s`**（单脏测 **`<= 0.4 s`**） | 共享库 CGU `.flobj` 缓存 + 独立测试分片 CGU |

---

## 二、规格文档地图

四篇底层规格彼此严格对齐，覆盖从比特级布局到并行调度、Comptime VM、验证、代码生成与磁盘持久化的全链路契约：

| 文档 | 核心主题 | 关键交付契约 |
|---|---|---|
| [`01-semantic-pool.md`](01-semantic-pool.md) | **`SemanticPool` 与两层类型表示** | `[lane: 8 \| local_idx: 24]` 统一 32-bit 句柄、分块 append-only `PoolLocal` + 64 路无锁读 `Shard`、全量 62 种 `nir::Term` 无特判 `RawTag(u8)` SoA 编码、`TypeRef { core, env }`、`OpenInstanceKey` 洞规范化、`InferenceArena`、`PtcWorld`/`LayoutWorld`/`TypeIdWorld` |
| [`02-fcu-and-concurrency.md`](02-fcu-and-concurrency.md) | **`Fcu`、`PerThread`、`UnitElab` 与并发查询引擎** | 旧 `Checker` 全部 264 字段逐一去向、`Fcu` / `PerThread<'fcu>` / `UnitElab<'pt>` 三层所有权、`LocalUndoLog`、24 种 `AnalUnit`、16B 原子单飞 `UnitSlot`、跨线程 `WaitGraph` 死锁/环检测、工作窃取调度器、`DepGraph` 早期截断 |
| [`03-body-ir-and-comptime.md`](03-body-ir-and-comptime.md) | **扁平 SoA `BodyIr` 与 `ComptimeVm v2`** | 166 种 `ExprKind` + 20 种 `Pattern` 的无损扁平 SoA 编码（18–22 B/node 热区）、流式释放与 `BodyIrBudget` 背压；**`ComptimeVm v2`**：64-bit `ComptimeVal`（57-bit 立即数 + `RotatedF64` + 局部 `ArenaHandle`）、求值局部可回收 `ComptimeArena`（循环零 `SemanticPool` 污染 + `max_arena_bytes`/`max_steps` 护栏）、`NSBC` 风格 32-bit 寄存器字节码 `ComptimeBc`（零 `EVAL_EXPR_NODE` 回退 + `SuspendedVmFrame`）、三级执行阶梯（Tier 0 直解释 + Tier 1 `ComptimeBc` + Tier 2 零 LLVM W^X `x86_64` Baseline/Loop-OSR JIT）、`ComptimeSlots` 无指针值引用、`MemoizedCall`、CMTT 与事务性类型合成 |
| [`04-downstream-no-package.md`](04-downstream-no-package.md) | **淘汰 `nir::Package`、`FnVerify`、直连 `IirUnit`/LLVM 与 `.flimg`** | 旧 `nir::Package` 全部 43 字段完整迁移/删除清单、96B Pod `FnVerificationSummary`（含 `stack_bytes`）、按需 `FnVerify` + 私有递归局部 Tarjan SCC、`MonoKey -> IirUnit`、直连 LLVM-C 并行 CGU/ThinLTO、4KB 页对齐零拷贝 `.flimg` 镜像 |

---

## 三、跨文档统一核心句柄与接口权威表

四篇规格共享以下**唯一规范命名与内存布局**（任何实现 crate 必须直接引用 `semantic_pool` / `body_ir` / `fcu` 导出的同一类型，不得另造别名或包装）：

| 类型名 | 大小 / 对齐 | 所属 crate | 定义与语义 |
|---|---|---|---|
| `TermId(u32)` / `OptTermId(u32)` | `4 B` / `4` | `semantic_pool` | 驻留于 `SemanticPool` 的不可变类型/值/范式 core（绝不含调用点局部 `RuntimeId` 或 `MetaId`）；`0..64` 为预驻留原语与热点常量，`[lane: 8 \| local_idx: 24]` |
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

---

## 四、终态 Workspace Crate 拓扑图

```mermaid
flowchart TD
    S["symbol / lex / parse / ast / macro_expander / resolve / hir / ast_lowering"] --> FCU
    SP["semantic_pool (NEW)<br/>TermId, SymId, TypeRef, PoolLocal, Shards,<br/>LayoutWorld, TypeIdWorld, PtcTermView"] --> BI["body_ir (NEW)<br/>Flat SoA BodyIr, PatternStore,<br/>CompactMatchPlan, BodyIrDisplay"]
    SP --> PTC["ptc (rewritten on TermId)"]
    SP --> TR["type_resolution (rewritten on InferenceArena + FrozenImplIndex)"]
    SP --> FCU["fcu (NEW)<br/>Fcu, PerThread, AnalUnit, UnitSlot, WaitGraph,<br/>DepGraph, DenseDeclTable, FrozenImplIndex,<br/>FnVerificationSummary, MappedFlimg (.flimg)"]
    BI --> FCU
    CR["comptime_runtime (kept leaf)"] --> CVM["comptime_vm (NEW — ComptimeVm v2)<br/>64-bit ComptimeVal + Reclaimable ComptimeArena + ComptimeSlots<br/>Tier-0 BodyIr + Tier-1 32-bit ComptimeBc + Tier-2 Zero-LLVM W^X x86_64 OSR JIT<br/>(replaces comptime_interpretor/compiler/executor)"]
    FCU --> CVM
    PTC --> ELAB["elaboration (rewritten as UnitElab + LocalUndoLog)<br/>Deletes Checker, parallel.rs, world_cache.rs, incremental.rs, required.rs"]
    TR --> ELAB
    CVM --> ELAB
    FCU --> ELAB
    FCU --> PV["program_verification + verification_core<br/>(per-unit FnVerify + local Tarjan SCC)"]
    ELAB --> PV
    FCU --> MAT["materialization + iir<br/>(per-MonoKey IirUnit; deletes iir::Package)"]
    PV --> MAT
    MAT --> LUNA["luna<br/>check_fcu, streaming BodyIr drop,<br/>direct LLVM-C parallel CGUs + ThinLTO + .flimg"]
    ELAB --> LUNA
```

### 彻底退役删除的旧组件
以下旧模块与 crate 在终态切换完成后**100% 删除，不留兼容壳**：
- `compiler/nir` 中的 `nir::program::Package`、树形 `nir::Term` / `nir::Expr` / `nir::Pattern` 与手写 `nir::codec`（整个 `nir` crate 退役）。
- `compiler/elaboration` 中的 `struct Checker`、`parallel.rs`、`world_cache.rs`、`incremental.rs`、`required.rs`（迷你包构建链路）、`UndoMatchPlans` 等全局回滚表。
- `compiler/comptime_executor`、`compiler/comptime_compiler`、`compiler/comptime_interpretor`（合并重写为 `compiler/comptime_vm`）。
- `compiler/iir` 中的 `iir::Package` 与 `compiler/materialization` 中的 `DeclarationSnapshot` / `InstantiationSession`。
- `compiler/luna/src/frontend.rs` 与 `cleanup.rs` 中的 `cleanup_scratch_package` 19× 整包物化循环。

---

## 五、不变量与 `AGENTS.md` 语义红线核对清单

每波实现合并前必须逐项验证：
1. **无 `Option` / `Result`**：可选类型与错误结果维持独立语义与独立 ABI，绝不合并。
2. **错误行与效应行严格分离**：`FnVerificationSummary` 与 `TermId` 分别存储 `error_row` 与 `effect_row`。
3. **无 `Tuple` / `meta.List<Type>` 特判**：`NormalForm` 保持通用不展开，`Identity<T> != T`。
4. **运行时依赖类型两层不变量**：`TypeRef` 比较必含 `env`；`OpenInstanceKey` 保留 `GlobalRuntimeId`（维持默认分配器零 `AllocErr` 范式）并将非全局运行时依赖按首次出现序规范化为 `Hole(0..k, Runtime)`。
5. **严禁 Comptime 指针、零 `SemanticPool` 污染与三载体等价**：`ComptimeVm v2` 仅允许 `ComptimeVal` 与局部 `ComptimeSlots` 值引用（`IMM_SLOT_REF`），严禁暴露 comptime 指针类型或操作，严禁要求 runtime `Copy`/`Clone` 支持 comptime `self` 可变接收者；循环中间值 100% 落在可回收 `ComptimeArena`（对 `SemanticPool` 零写入，仅边界 `freeze_to_term` 驻留后 O(1) `reset()`）；Tier 0 / Tier 1 / Tier 2（W^X `x86_64` Baseline+OSR JIT）满足 `Tier0 == Tier1 == Tier2` 100% 比特确定性等价。
6. **六包内置豁免与纯点路径**：六大内置包（`builtin`、`meta`、`build`、`attrs`、`std`、`verification`）保持对 builtin 类型的 `impl` 豁免；所有源码/诊断/S-expr 显示保持规范格式。
7. **`threads = 1` 与 `threads = N` 零分叉确定性**：同一套单飞查询路径，输出 IR、符号、布局与排序后诊断 100% 比特一致。

---

## 六、Harness 与多代理并发实施纪律（防 OOM 与缓存失效）

严格执行 `AGENTS.md` 构建与测试规范：
1. **严禁裸 `cargo`**：所有 Rust 构建与测试一律走 `python3 -B development/cargo.py` 或 `python3 -B development/check.py --timeout 900 -- ...`（强制持有 `/tmp/luna-dev-002/cargo-maintenance.lock` 与 90% 内存熔断监控）。
2. **禁止多 worktree 并发或高频交替构建**：实现波次中，同一时刻仅允许 **1 个** 代理/主工作区运行 `development/cargo.py`（由 `@coordinator` 串行排期），避免交替触发 `source root changed` 重建 `/tmp/luna-dev-002/target`；在独立新 crate 阶段可采用同一工作区严格分目录并行编码 + 协调者统一构建验收。
3. **迭代期禁 `--release`**：日常开发与回归只用默认 dev/test profile 与精确 `-p <crate>` / `--test <name>`；仅在全链路贯通后跑一次 `--release` 做 20x 性能与峰值 RSS 验收。

---

## 七、终态直达并行实施波次（无妥协中间态）

| 波次 | 并行分工（严格无文件冲突） | 验收标准 |
|---|---|---|
| **Wave 2: 核心底座三 Crate** | ① `impl-pool`：`compiler/semantic_pool`（`TermId` / `PoolLocal` / `Shard` / 62 变体 / `TypeRef` / `OpenInstanceKey` / `Layout` / `TypeId`）<br>② `impl-body-ir`：`compiler/body_ir`（扁平 SoA `BodyIr` / 166 Op / 20 Pat / `CompactMatchPlan` / `BodyIrDisplay`）<br>③ `impl-fcu`：`compiler/fcu`（`Fcu` / `PerThread` / `AnalUnit` / `UnitSlot` / `WaitGraph` / `DepGraph` / `DenseDeclTable` / `FrozenImplIndex` / `FnVerificationSummary` / `.flimg` 零拷贝读写） | 三 crate 完整单测（含并发压力测试、环检测测试、`.flimg` mmap 往返测试、`TypeRef` 洞替换测试）全部通过 |
| **Wave 3: 求解器与直连 Comptime VM** | ① `impl-ptc-tyres`：重构 `compiler/ptc` 与 `compiler/type_resolution` 直连 `semantic_pool` + `fcu`（`InferenceArena<'bump>` + `FrozenImplIndex`）<br>② `impl-comptime-vm`：实现 `compiler/comptime_vm`（Tier-0 `BodyIr` + Tier-1 字节码 + `ComptimeSlots` 无指针值引用 + `MemoizedCall` + 反射/类型合成/CMTT） | `ptc`、`type_resolution`、`comptime_vm` 全部单元测试与语义反例通过 |
| **Wave 4: `UnitElab` 与 `FnVerify` 重构** | ① `impl-elab`：按 `02` 重构 `compiler/elaboration` 为 `UnitElab<'pt>` + `LocalUndoLog` + `PerThread::ensure_*`，彻底删除 `Checker`/`parallel.rs`/`world_cache.rs`/`incremental.rs`/`required.rs`<br>② `impl-verify`：按 `04` 重构 `compiler/program_verification` + `verification_core` 为按需 `FnVerify` + 私有 Tarjan SCC 产出 `FnVerificationSummary` | `elaboration` 与 `program_verification` 接通 6 内置包 sysroot，单线程与多线程诊断/摘要比特一致 |
| **Wave 5A–5C: `IirUnit`、直连 LLVM-C CGU 与 `.flimg` 接线** | ① `impl-iir-mat`：重构 `compiler/materialization` + `compiler/iir` 为 `MonoKey -> IirUnit`（删除 `iir::Package`）<br>② `impl-llvm-cgu`：直连 LLVM-C 并行 CGU/ThinLTO 与 `.flobj` 缓存<br>③ `impl-flimg`：4KB 页对齐零拷贝 `.flimg` 持久化与 `luna check` 流式 `BodyIr` 释放接线 | FCU `check` / `build` / `test` 全链路与 `.flimg` 往返测试通过 |
| **Wave 5D: `ComptimeVm v2`（64-bit `ComptimeVal` + 可回收 `ComptimeArena` + 32-bit `ComptimeBc` + 零 LLVM W^X OSR JIT）** | ① `value` & `arena`：64-bit `ComptimeVal`（`0b000` `ArenaHandle` / `0b001` 15 种子标签 Immediate / `0b010..=0b111` `RotatedF64` + JIT ABI `const` 断言）与求值局部可回收 `ComptimeArena`（`BigInt` limb 复用池、`max_arena_bytes`/`max_steps`/`max_call_depth` 护栏、边界驻留 `freeze_to_term` + O(1) `reset()`）<br>② `bytecode` & `cont`：`NSBC` 风格定宽 32-bit `ComptimeBc`（R/A/J/C/E 格式、32 虚拟 GP 寄存器、100% `BodyIr` 含 `CompactMatchPlan`/循环/闭包/`SlotRef`/`HostObserve`/`Safepoint` 全覆盖，零 `EVAL_EXPR_NODE` 回退）与完整 `SuspendedVmFrame` 挂起/恢复<br>③ `jit`：零 LLVM 轻量 POSIX/Windows W^X `x86_64` Baseline + Loop-OSR JIT（每 `Fcu` 有界 16 MiB `CodeCache`、阈值 `64` Baseline+OSR / `512` 拆箱 GP+XMM、硬件 `JO` 溢出检查、内联 `Safepoint` 与精确 `JitExit` 退回 Tier 1；非 `x86_64` 目标干净运行 Tier 0 + Tier 1） | 零 `SemanticPool` 循环污染单测、`max_arena_bytes`/`max_steps` 熔断测试、Normalization Continuation 挂起恢复测试、以及全语料 **`Tier0 == Tier1 == Tier2(Baseline) == Tier2(OSR)`** 比特等价矩阵全部通过 |
| **Wave 6: CLI 终态切换、彻底删除 `nir::Package` 与 `--release` 20x 性能硬验收** | ① `luna` CLI 全面切至 FCU 主链路；全仓彻底删除 `compiler/nir` 与旧 `comptime_{executor,compiler,interpretor}`（零兼容壳）<br>② 实测 `complex/flurry` 冷/热 `luna check`、`--release` build、`json_kit` / `soa_kit` 全量回归与 `perf` 热点消除，核对 20x 目标与 RSS 红线 | 全量编译器回归 + 6 内置包 + `json_kit` + `soa_kit` 全通过；冷 `luna check <= 1.1s / <= 500 MiB`，脏叶 `<= 150 ms`，`threads=1` vs `threads=16` 零偏差 |
