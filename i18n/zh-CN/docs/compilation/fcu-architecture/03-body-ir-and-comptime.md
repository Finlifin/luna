# 03 — 扁平 SoA `BodyIr` 与 `ComptimeVm v2` 架构

**语言：** [English](../../../../../docs/compilation/fcu-architecture/03-body-ir-and-comptime.md) · 简体中文

> [!NOTE]
> 本文是 Flurry **FCU（Flurry Compilation Unit）从零重构架构**的第三篇规格文档，承接：
> - [01-semantic-pool.md](./01-semantic-pool.md)（`SemanticPool`、`TermId(u32)`、`SymId(u32)`、`DeclId(u32)`、`ExtraSlice`（下文简记为 `SliceId` 同义）、`RuntimeEnvId(u32)`、`TypeRef`）
> - [02-fcu-and-concurrency.md](./02-fcu-and-concurrency.md)（`Fcu`、`PerThread<'fcu>`、`UnitElab<'pt>`、`AnalUnit`、Single-Flight 查询与 `DepGraph`）
>
> 并向下游输出 `BodyIr` 契约至：
> - [04-downstream-no-package.md](./04-downstream-no-package.md)（Per-`AnalUnit` `FnVerify`、`FnVerificationSummary`、`Iir` 流式降码、CGU 与 `.flimg` 持久化）
>
> 语义层面同时严格遵循[编译流水线](../phases.md)、[阶段冻结与求值边界](../staging-and-freezing.md)、[运行时依赖类型](../runtime-dependent-types.md)与[精细化与上下文检查](../elaboration.md)确立的语言契约。
>
> **核心目标**：**100% 删除 `nir::program::Package`、递归堆树 `nir::Expr` 与 `prepare_required_root` 迷你包重建体系**，将 `BodyIr` 单节点热区压降至 **`~18–22 B`**；并交付 **ComptimeVm v2**（64-bit `ComptimeVal` + 求值局部可回收 `ComptimeArena` 零 `SemanticPool` 污染 + `NSBC` 风格定宽 32-bit 寄存器字节码 `ComptimeBc` + 零 LLVM 轻量 W^X `x86_64` Baseline/Loop-OSR JIT），支撑 `luna check` 达成 **20x 提速与 16x 内存压降**（`22.51s / 8.06 GB` → 冷启动 `<= 1.1s / <= 500 MB`，叶节点脏增量 `<= 150 ms`），同时让重度编译期计算（加密表、解析器生成、大规模 `comptime` 循环与大整数运算）达到近原生执行吞吐与 O(1) 内存回收。

### 架构位置与跨层数据流总览

在 FCU 端到端管线中，本文处于**声明体表示（`BodyIr`）**与**编译期执行引擎（`ComptimeVm v2`）**的交汇核心：一方面，`UnitElab` 在精细化函数体、常量体、开放实例与 `quote` 模板时直接向扁平 `BodyIr` 写入；另一方面，elaboration 过程中每一次按需触发的 `comptime` 求值（类型计算、范式归约、反射查询、`inline when` 分支、常量初始化、属性评估与 CMTT 生成器）都直接运行在同一套 `BodyIr` 与 `Fcu` 查询底座之上，不再存在任何二次快照或包级克隆层。

```text
  [01-semantic-pool.md]                [02-fcu-and-concurrency.md]
  SemanticPool (只追加规范池)          Fcu / PerThread<'fcu> / UnitElab<'pt>
  TermId / SymId / DeclId / TypeRef    Single-Flight 查询 + DepGraph + GoalQueue
                 │                                        │
                 └──────────────────┬─────────────────────┘
                                    ▼
         ╔══════════════════════════════════════════════════════╗
         ║  03 — Flat SoA BodyIr & ComptimeVm v2 (本规格)        ║
         ║                                                      ║
         ║  • Per-AnalUnit BodyIr (18–22 B/node 热区, 零 Package)║
         ║  • ComptimeVal (64-bit) + ComptimeArena (O(1) 回收)   ║
         ║  • ComptimeSlots (无指针值引用) + StagedSynthDefs      ║
         ║  • Tier 0 Direct → Tier 1 ComptimeBc → Tier 2 OSR JIT║
         ║  • Key::MemoizedCall (SemanticPool 跨线程纯记忆化)    ║
         ╚══════════════════════════╤═══════════════════════════╝
                                    │
            ┌───────────────────────┴───────────────────────┐
            ▼                                               ▼
   [luna check 流式路径]                           [luna build / test 有界路径]
   FnVerify → FnVerificationSummary                BodyIrBudget (<= 64 MiB)
   → 立即 drop(BodyIr) (常驻 ≈ 0)                  → Iir 流式降码 → CGU / .flimg
                         [04-downstream-no-package.md]
```

| 关键性能与资源指标 | 旧架构实测基线（`complex/flurry`） | 本文目标终态门禁 | 核心驱动机制 |
|---|---:|---:|---|
| 单 `Expr` 热工作集 | `~301 B/node`（含堆头与子分配） | **`18.1–22.1 B/node`**（`-13.6x ~ -16.6x`） | 扁平 SoA `ops`/`data`/`tys`/`extra` + 冷 `spans` 分离 |
| 迷你 `nir::Package` 重建次数 | `24,228` 次 / 编译 | **`0` 次** | 彻底删除 `nir::Package` 与 `prepare_required_root` |
| `luna check` 冷启动耗时 | `22.51 s` | **`<= 1.1 s`**（`>= 20x`） | 按需单飞查询 + `MemoizedCall` + 扁平零克隆 IR |
| `luna check` 峰值 RSS | `8.06 GB` | **`<= 500 MB`**（`>= 16x`） | 流式 `FnVerify` 后即刻 `drop(BodyIr)` + `ComptimeArena::reset()` |
| 叶节点脏增量检查延迟 | 数秒级（Epoch 全局失效） | **`<= 150 ms`** | 细粒度 `DepGraph` + 相对 `SourceRange` + 稳定 `SynthDeclKey` |
| `luna build` 飞行 `BodyIr` 峰值 | 无界（随工程线性膨胀） | **`<= 64 MiB`**（默认硬预算） | `BodyIrBudget` 工作窃取背压 |
| 重度 `comptime` 循环吞吐 | 树/锁解释（每局部 2×`Arc<Mutex>`） | 近原生 `x86_64` 拆箱循环 | 64-bit `ComptimeVal` + 32-bit `ComptimeBc` + W^X OSR JIT |

---

## 一、现状病灶审计：为何旧 NIR + Comptime 架构崩溃

对 `compiler/nir/src/program.rs`、`compiler/elaboration/src/program/required.rs`（及 `required/`）、`compiler/elaboration/src/program/cmtt.rs`、`compiler/comptime_{interpretor,compiler,executor,runtime}/` 的逐行审计确认了四大结构性灾难。这些问题并非局部算法效率不足，而是根源于**将“整包递归内存树”作为前端与编译期求值之间的共享交换媒介**这一架构误判。

### 1. 递归堆树 `nir::Expr` 的内存与分配灾难

当前 `nir::program::Expr`（`program.rs:430`）包含：
- `ty: Term`（内联 `<= 56 B` + 递归堆树子节点）
- `source: SourceRange`（`8 B`，热冷混放污染 L1d 缓存行）
- `kind: ExprKind`（166 个变体，大量 `Box<Expr>`、`Vec<Expr>`、`Vec<Term>`、`String`、`BTreeMap`）
- 叠加 `Pattern`（20 个变体递归 `Box<Pattern>` / `Vec<Pattern>`）、`MatchPlans`（整包 `BTreeMap<MatchPlanKey, MatchPlan>`）、`SafetyContracts`（整包 `BTreeMap`）后，单个 `Expr` 节点连同堆分配头与子分配平均消耗 **240–380 字节**。
- `perf` 实测（2026-12-05 历史 elaboration 性能基线）：`malloc/free/memcpy` + `ExprKind::clone` + `drop_glue::<ExprKind>` 合计占热路径总周期 > 20%，且导致严重 L1i/L1d/LLC 抖动与 8+ GB RSS 峰值。

从微架构与内存层次角度拆解，递归堆树 `nir::Expr` 在四个层面上同时放大开销：

1. **缓存行碎片化与 L1d 有效带宽坍塌**：
   一个 64 字节的 CPU 缓存行在旧 `nir::Expr` 中甚至装不下一个完整节点（仅内联结构体就约 168 字节，跨 3 条缓存行）；遍历 `Block` 中的语句或 `Call` 的实参列表时，每前进一个子节点都需要解引用一条指向独立堆块的指针，硬件预取器完全无法预测下一次访存地址，导致大量 LLC miss。
2. **热冷字段混放**：
   `source: SourceRange`（8 B）仅在生成诊断、调试信息或反射 span 查询时被访问，却被强制内联在每一个 `Expr` 头部；在 `FnVerify`、`ComptimeVm` 与 `Iir` 降码的正常无错热路径中，这 8 字节白白吞噬了 12.5% 的缓存行带宽。
3. **166 路巨型枚举的 L1i 取指停顿**：
   `ExprKind` 的 166 个变体在 elaboration、clone、drop、字节码编译、树解释与 IIR 降码中重复生成了 6 套以上庞大 `match` 跳转表与单态化 `drop_glue`，`perf` 实测仅前端取指停顿（frontend instruction fetch stall）就高达 **29%**。
4. **整包侧表摧毁并发与局部释放**：
   `MatchPlans` 与 `SafetyContracts` 被挂载在包级 `BTreeMap` 中，导致单个函数分析完毕后既无法独立释放自身元数据，也无法在多线程环境下无锁并发写入。

```text
旧 nir::Expr 单节点内存解剖 (~301 B 热 + 8 B 冷混放):
┌───────────────────────────────────────────────────────────┐
│ Expr 栈/Vec 内联体 (~168 B, 跨 3 条 L1d 缓存行)            │
│  ├─ ty: Term (56 B) ──────────────► 堆上子 Term Vec/Box   │
│  ├─ source: SourceRange (8 B)       (热路径从不读取!)      │
│  └─ kind: ExprKind (~104 B) ──────► 堆上 Box<Expr>/Vec    │
│                                     + String + BTreeMap   │
└───────────────────────────────────────────────────────────┘
         │ 每次 clone 触发递归深拷贝; 每次 drop 触发递归释放

新 BodyIr 热冷分离 SoA 内存解剖 (~18.1–22.1 B 热, 冷表独立零触页):
热数组 (1 条 64B 缓存行可连续容纳 64 个 ops / 8 个 data / 16 个 ty_cores!):
  ops[]   : [op0][op1][op2][op3]...                      (1 B/node)
  data[]  : [   data0   ][   data1   ]...                (8 B/node)
  tys[]   : [core0][core1]... (+ 可选 envs[]: 0B 或 4B)  (4~8 B/node)
  extra[] : [len][a0][a1]...                             (均摊 5 B/node)
冷侧表 (仅报错/调试/反射触页):
  spans[] : [span0][span1]...                            (8 B/node, 独立段)
```

### 2. `prepare_required_root` 与 24,228 次迷你 `nir::Package` 重建

在 `complex/flurry` 负载下，`Checker::prepare_required_root_or_cached`（`required.rs:1823`）被调用 **50,293 次**，其中 **24,228 次**穿透缓存进入完整重建路径。根因链条如下：

1. **每次求值都把单个表达式包装成临时函数并克隆整条依赖闭包**：
   - `capture_required_entry`（`required/capture.rs:100`）构造合成 `<required-comptime>` `nir::Function`；
   - `required_source_closure`（`required/source_closure.rs:12`）BFS 遍历全部可达 comptime callee 并逐个 `clone_function`；
   - `required_trait_world`（`required/trait_world.rs:13`）过滤并快照全包 `traits` / `implementations`（仅此一项在 `complex/flurry` 中就触发了 **124 万次 `Vec<Term>::clone`**）。
2. **现场拼装一个全新的迷你 `nir::program::Package`**（`required.rs:2549`）：
   - 塞入 `structs`、`enums`、`newtypes`、`alias_contracts`、`statics`、`normal_forms`、`function_parameters`、`traits`、`implementations`、`functions`、`definition_attributes`、`member_attributes`、`volatile_storage`、`layout_alignments`、`safety_contracts`、`runtime_domains`、`global_runtime_deliveries`；
   - 对该迷你包现场执行 `contracts::inherit(&mut package)`；
   - 调用 `RequiredWorld::capture`（`required/prepared.rs:63`）→ `DeclarationSnapshot::capture_for_data_owner` → `phase_inspection().check_package_with_evidence()`（每次重建 `Declarations` + 跑遍 `declaration_parameter_domains_checked`）→ `flow::validate_machine_operations_checked_with_jobs`。
3. **每次重新建立 `CodeSession` 与堆分配字节码**：
   - `RequiredWorld::code()` 构造 `CodeSession` → 建 `SourceIndexes` → 调用 `comptime_compiler::compile` 把克隆出来的 `nir::Expr` 编译成充满 `Box<Term>`/`Arc<Term>`/`Vec<Register>`/`BTreeMap` 的 `Vec<Op>`；
   - `comptime_interpretor::Interpreter` 用 `Storage(Arc<Mutex<Value>>, Arc<Mutex<Responsibility>>)`（每个局部变量 2 个 `Arc<Mutex<_>>` 堆块 + 96B 递归 `Value`！）跑完求值，再把结果转回 `Term`，然后**整块销毁**迷你 `Package` 与 `CodeSession`。
4. **Epoch 级连环失效**：
   - `PreWorldPureMemo`（`required.rs:49`）使用粗粒度 `RequiredWorldEpoch`（任一 struct/enum/impl/attr/refinement 增长即清空全表），且任何 `scoped_parameters`、`abstract_value_parameters`、`active_implicit_call_site`、或 `attribute_demands.tracks_publications()` 都直接绕过缓存。
   - 在实际编译中，elaboration 按文件推进会不断向包中登记新的 struct/impl，这使 `RequiredWorldEpoch` 高频递增，令 `PreWorldPureMemo` 在最需要复用的场景（例如 `std.mem.DecideAllocErr` 被每个容器方法重复调用）反复全表清空。
5. **CMTT 同样在伪造 `nir::Package`**：
   - `cmtt.rs:42` `code_storage_metadata()` 仅为了做阶段存储校验就每次拼装临时 `n::Package`；展开期依赖全局单调计数器 `quote_identity_cursor`、`next_temporary_binding`、`expansion_sources`，破坏并发与增量稳定性。
   - 更严重的是，全局单调计数器使任意上游模块增加一个无关 `quote` 都会平移下游所有展开项的编号，导致下游增量缓存哈希雪崩失效，并使多线程调度下的 IR 输出失去字节级确定性。

#### 单次 `prepare_required_root_or_cached` 缓存穿透的完整代价解剖

为了直观量化旧路径为何在 `complex/flurry` 上吞噬 `8.8 CPU-s` 与数 GB 临时堆分配，下面追踪一次最普通的签名期编译期求值（例如为 `Vec.push` 计算 `!std.mem.DecideAllocErr(allocator)`）在命中 `RequiredWorldEpoch` 失效后的完整执行链：

```text
[调用点] Checker::prepare_required_root_or_cached (50,293 次调用 / 24,228 次缓存穿透)
  ├─ 阶段 1: capture_required_entry (required/capture.rs:100)
  │    • 分配合成函数 <required-comptime>，将当前表达式子树深拷贝为新 nir::Expr
  │    • 收集外部作用域绑定并构造临时 FunctionDeclaration
  ├─ 阶段 2: required_source_closure (required/source_closure.rs:12)
  │    • BFS 遍历所有可达 comptime callee（含 std.mem.* 与 builtin.* 辅助函数）
  │    • 对闭包内每个函数执行完整 clone_function（递归复制全部 Box<Expr> / Vec<Term>）
  ├─ 阶段 3: required_trait_world (required/trait_world.rs:13)
  │    • 扫描当前包已注册的全部 trait 与 impl 列表，按可达性过滤并深拷贝快照
  │    • 实测仅此步在 complex/flurry 中触发 124 万次 Vec<Term>::clone
  ├─ 阶段 4: 拼装迷你 nir::Package + 全套包级校验 (required.rs:2549 / prepared.rs:63)
  │    • 填充 17 张包级 BTreeMap/Vec 字段并运行 contracts::inherit(&mut package)
  │    • 重建 DeclarationSnapshot 与 Declarations 表，全量重跑 phase_inspection 与 flow 校验
  ├─ 阶段 5: 重建 CodeSession + 编译 + 锁解释 + 整块销毁
  │    • 重建 SourceIndexes → comptime_compiler::compile 产出充满 Box<Term>/Arc<Term> 的 Vec<Op>
  │    • Interpreter 为每个局部变量分配 2 个 Arc<Mutex<_>> + 96B 递归 Value
  │    • 执行真正的核心计算（往往仅 < 100 ns 的单次类型/常量判断！）
  └─ 收尾: 将返回值转回 Term，随后触发数千次递归 drop_glue 销毁整个迷你 Package 与 CodeSession
```

**核心悖论**：真正有意义的语义求值（比较 `Id<allocator> == Id<DefaultAllocator.default>`）只需不到 **100 纳秒**，但为了给旧解释器搭建运行舞台，编译器平均花费了 **360 微秒**（放大 **3,600 倍**）与数百 KB 的临时堆分配，并且在单次文件编译中重复上演 **24,228 次**。任何针对旧 `PreWorldPureMemo` 或局部克隆的修补都无法解决根本矛盾——唯有彻底废除“包级封闭快照”这一抽象，才能把 360 微秒的准备税归零。

**`RequiredWorldEpoch` 抖动对增量编译的次生伤害**：
在多文件工程的 elaboration 过程中，每完成一个结构体字段解析、一个 `impl` 块注册或一个属性展开，`RequiredWorldEpoch` 就会单调加一。由于 `PreWorldPureMemo` 将整张缓存表绑定在单个全局 epoch 上，文件 A 中新增加的一个毫不相干的 `struct Foo` 就会立刻清空文件 B 刚刚算好的 `std.mem.DecideAllocErr` 与 `Type.align_of` 缓存。这种粗粒度失效不仅摧毁冷启动复用率，更导致增量模式下无法判定哪些 comptime 结果真正依赖被修改的声明。

#### 病灶与架构根治映射总表

| 旧架构病灶 | 实测/量化后果 | 结构性根因 | `03` 架构永久根治手段 |
|---|---|---|---|
| 递归堆树 `nir::Expr` + 包级 `MatchPlans`/`SafetyContracts` | `~301 B/node`、>20% 分配/释放周期、29% L1i 取指停顿 | 节点与热冷字段混放、整包所有权 | 按 `AnalUnit` 独立的扁平 SoA `BodyIr`（热 `18–22 B/node`、冷 `spans` 分离、每函数 `CompactMatchPlan`/`BodyContracts`） |
| 24,228 次 `prepare_required_root` 迷你包重建 | `8.8 CPU-s` + 数 GB 临时堆分配 | VM 要求消费封闭 `&nir::Package` 快照 | `ComptimeVm v2` 直接借用 `&BodyIr` + `PerThread<'fcu>` 单飞按需查询，零闭包克隆 |
| `Storage(Arc<Mutex<Value>>, Arc<Mutex<Responsibility>>)` | 每局部变量 2×`Arc<Mutex>` + 96B 递归 `Value` | 单线程求值错误借用多线程互斥原语 | 64-bit `Copy` `ComptimeVal` + 单元局部无锁扁平 `ComptimeSlots`（零指针值引用） |
| 循环中间值反复 `intern_term`（v1 原型缺陷） | 只追加 `SemanticPool` 永久膨胀 | 缺少求值局部临时分配层 | `ComptimeArena` 边界驻留契约：循环内对 `SemanticPool` 0 写入，出口 `freeze_to_term` 后 O(1) `reset()` |
| `PreWorldPureMemo` + `RequiredWorldEpoch` | 任一定义增长全表清空 | 缺少细粒度依赖追踪与规范化键 | `SemanticPool` / `Fcu::ComptimeMemoTable` 的 `Key::MemoizedCall` + 自动传递合并 `DepGraph` |
| CMTT `code_storage_metadata()` 假包 + 全局游标 | 多线程竞态、增量哈希雪崩 | 全局可变游标耦合展开顺序 | 轻量 `BodyFragment` + `pt.ensure_nominal_header` 校验 + 局部线性 `LocalIdx` 平移与局部 `expansions` |

### 3. 架构根治原则

- **`BodyIr` 按 `AnalUnit` 独立拥有**：每个函数体/常量体/开放实例独立产出紧凑扁平 SoA `BodyIr`，**彻底不存在包级 `nir::Package` 容器**。
- **`ComptimeVm v2` 直接运行在 `Fcu` + `SemanticPool` + `PerThread<'fcu>` + `BodyIr` 之上**：
  - 统一 64-bit `#[repr(transparent)] struct ComptimeVal(u64)`：57-bit 立即数、`RotatedF64` 内联浮点、不可变 `TermId(u32)`、值引用 `SlotRefId(u32)` 与求值局部 `ArenaHandle` 单字编码，零堆分配覆盖 >99% 标量与类型操作；
  - 求值局部可回收 **`ComptimeArena` + 边界驻留不变量**：循环与中间计算产生的 `BigInt`、`Str`、`List`、聚合体与溢出标量 100% 落在单次求值私有的 `ComptimeArena` 中（**循环内对 `SemanticPool` 零写入、零污染**），仅在求值边界经 `freeze_to_term` 驻留最终 `TermId`，随后 `ComptimeArena::reset()` O(1) 全量回收；
  - 可变局部变量与 comptime `self` 值引用语义使用单元局部扁平数组 `ComptimeSlots`（**严格禁止 comptime 指针**，零 `Arc<Mutex<_>>`）；
  - 三级统一执行阶梯（**Tier 0** `&BodyIr` 零启动直解释 → **Tier 1** `NSBC` 风格定宽 32-bit 寄存器字节码 `ComptimeBc`（零 `EVAL_EXPR_NODE` 回退，完整支持 Normalization Continuation 挂起/恢复）→ **Tier 2** 零 LLVM 轻量 POSIX W^X `x86_64` Baseline + Loop-OSR JIT，严格满足 `Tier0 == Tier1 == Tier2` 确定性等价契约）；
  - 跨声明读取常量、名义布局、trait impl、关联项、反射元数据、调用其他 `comptime fn`，一律直接调 `pt.ensure_*()` 按需解析并自动向 `DepGraph` 注册精确依赖边；
  - `pure comptime fn` 调用结果以 `Key::MemoizedCall { func: DeclId, args: SliceId, target_tag: u16 } -> TermId` 直接记忆化在跨线程共享的 `SemanticPool` 中。

---

## 二、扁平 SoA `BodyIr` 规格（单函数所有，零 `nir::Package`）

`BodyIr` 是单个 `AnalUnit`（函数体 `FnBody`、开放实例 `OpenInstance`、常量体 `ConstVal` 或 CMTT 模板 `QuoteTemplate`）经过 elaboration 冻结后的唯一自包含表示。它同时服务于四个下游消费者：`ComptimeVm v2`（解释与编译 `ComptimeBc`）、`FnVerify`（移动/复制/清理/纯度/效应/安全验证）、`Iir` 流式降码器以及 `.flimg` 磁盘镜像持久化。

### 1. 句柄与基础类型

全部核心索引均为 4 字节 `#[repr(transparent)]` 无填充 Pod 句柄（可零拷贝映射到 `.flimg` 磁盘页，绝不向 `mmap` 强转 Rust `enum`）：

```rust
/// Expr 节点在当前 BodyIr 内的密集索引；u32::MAX 为 NONE 哨兵。
#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ExprId(pub u32);
impl ExprId {
    pub const NONE: Self = Self(u32::MAX);
    #[inline] pub const fn is_none(self) -> bool { self.0 == u32::MAX }
    #[inline] pub const fn index(self) -> usize { self.0 as usize }
}

/// Pattern 节点在当前 BodyIr.patterns 内的密集索引；u32::MAX 为 NONE。
#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PatId(pub u32);
impl PatId {
    pub const NONE: Self = Self(u32::MAX);
    #[inline] pub const fn is_none(self) -> bool { self.0 == u32::MAX }
}

/// 函数/单元内局部变量、参数、循环标签、闭包捕获的密集 0-based 索引。
/// 彻底取代全局耦合的 `LocalId { owner: u32, index: u32 }`。
#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LocalIdx(pub u32);
impl LocalIdx {
    pub const NONE: Self = Self(u32::MAX);
}

/// 指向 BodyIr.extra / PatternStore.extra 的起始下标。
#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ExtraIdx(pub u32);

/// 指向 BodyIr.match_plans 的下标；u32::MAX 表示未附带决策 DAG。
#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct MatchPlanIdx(pub u32);
impl MatchPlanIdx {
    pub const NONE: Self = Self(u32::MAX);
}

/// 1 字节原始指令标签（所有 256 个位模式在 Rust 中皆合法，防 mmap UB）。
#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct RawOp(pub u8);

/// 1 字节原始模式标签。
#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct RawPatOp(pub u8);

/// 来自 01-semantic-pool.md 的 8 字节运行时依赖类型引用（Copy）。
/// 严守 AGENTS.md：“共享 core 不等于完整类型相等，环境取得另行保持”。
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TypeRef {
    pub core: TermId,        // 4B: 含 de Bruijn Hole(u16) 的规范 core
    pub env: RuntimeEnvId,   // 4B: 0 = EMPTY（无运行时依赖环境）
}

/// 8 字节紧凑源码区间（采用相对所属项起始字节偏移，守住 AST Hash 稳定性）。
/// start == u32::MAX 时 end 为 BodyIr.expansions 的本地索引（零全局 expansion_sources 耦合）。
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SourceRange {
    pub start: u32,
    pub end: u32,
}
```

#### 句柄设计与零拷贝安全不变量

上列基础类型并非随意的薄包装，而是同时满足内存布局、增量稳定性与 Rust 内存安全三条硬性约束：

1. **为何使用 `RawOp(u8)` / `RawPatOp(u8)` 而非 `#[repr(u8)] enum`**：
   在 `.flimg` 磁盘镜像加载路径（见 [04-downstream-no-package.md](./04-downstream-no-package.md)）中，`BodyIr.ops` 与 `PatternStore.ops` 会以只读切片形式直接从 `mmap` 页映射。Rust 语言语义规定：若将包含未定义判别值（例如 `0xFF`）的字节切片重解释为 `&[OpEnum]`，即便程序从未读取该元素，仅构造引用本身就构成瞬时未定义行为（UB）。使用 `RawOp(u8)` / `RawPatOp(u8)` 使全部 256 个位模式都是合法的 Rust 值；解码层在 `match op.0` 的通配分支中显式返回损坏镜像错误或触发诊断，彻底根除 `mmap` 反序列化 UB。
2. **为何 `LocalIdx(u32)` 取代 `LocalId { owner: u32, index: u32 }`**：
   旧 `LocalId` 携带 `owner` 使其成为 8 字节全局耦合键，所有局部状态表（`FnVerify` 移动状态、`ComptimeVm` 局部槽、IIR SSA 映射）都不得不退化为 `HashMap<LocalId, _>` 或 `BTreeMap`。改为单元内密集 `0..locals.len()` 的 `LocalIdx(u32)` 后，所有分析 pass 只需分配与 `locals.len()` 等长的 `Vec<State>` 进行 O(1) 扁平下标寻址，且 CMTT 片段拼接退化为 `idx + base` 的单条整数加法。
3. **相对 `SourceRange` 与增量哈希抗抖动**：
   `SourceRange { start, end }` 记录相对于所属顶层项（例如函数声明起始字节）的相对偏移，而非整个源文件的绝对偏移。当用户在文件前半段插入注释、空行或另一个无关函数时，下方未修改函数的 `BodyIr` 及其冷 `spans` 保持逐字节完全一致，避免虚假增量失效。当 `start == u32::MAX` 时，该范围编码为生成代码哨兵（`SourceRange::generated(idx)`），`end` 指向当前 `BodyIr.expansions[end]`，使卫生宏/CMTT 展开来源完全局部化。
4. **`TypeRef` 不可拆分原则**：
   依据[运行时依赖类型](../runtime-dependent-types.md)，两个携带运行时依赖参数的类型（例如 `Vec<u8, .allocator = a1>` 与 `Vec<u8, .allocator = a2>`）在 `SemanticPool` 中共享同一个含 de Bruijn `Hole(0)` 的 `core: TermId`，但持有不同的 `env: RuntimeEnvId`。因此 `BodyIr` 中任意需要比较或传递表达式完整类型的场景都必须以完整的 `TypeRef { core, env }` 为单位，**绝不允许仅比较 `core` 即断言两类型相等**。

---

### 2. 核心 `BodyIr` 结构体布局（热冷分离 SoA）

```rust
/// 单个 AnalUnit（FnBody / OpenInstance / ConstVal / QuoteTemplate）的自包含扁平 IR。
/// 不包含任何 MetaId、活动推断变量、waiter 或全局包指针。
#[derive(Debug)]
pub struct BodyIr {
    /// 定长头元数据（阶段、安全级别、合约边界、标志位、计数）。
    pub header: BodyIrHeader,

    // ======================== HOT ARRAYS (顺序扫描 / L1d 友好) ========================
    /// 长度 = N（节点总数）：1 B/node。
    pub ops: Vec<RawOp>,
    /// 长度 = N：8 B/node 定长负载（双 u32 操作数 / ExtraIdx / 内联标量立即数）。
    pub data: Vec<u64>,
    /// 长度 = N：每个表达式的精确类型引用（8 B/node）。
    ///
    /// 【可选内存优化变体 — 同构访问接口】
    /// `BodyIr::ty(&self, id)` 始终返回 `TypeRef`。当 `header.flags` 未置 `HAS_RUNTIME_ENVS`
    /// 时（实测 >95% 的普通函数），底层可采用 `ty_cores: Vec<TermId>` (4B/node) +
    /// 空 `ty_envs: Vec<RuntimeEnvId>` (0B)，将热区定长成本从 17B/node 进一步压至 13B/node；
    /// 含运行时依赖类型（如 `Vec<T, .allocator>`）的函数则双列等长（共 8B/node），
    /// 对所有消费端呈现统一的 `TypeRef` 契约。
    pub tys: TypeRefColumn,
    /// 变长操作数平铺池（调用实参、块语句列表、匹配臂、位段选择、效应处理器等）。
    pub extra: Vec<u32>,

    // ======================== FUNCTION-LOCAL TABLES ===================================
    /// 扁平 SoA 模式存储（供 Match / LetPattern / EffectHandler / NormalMatchArm 索引）。
    pub patterns: PatternStore,
    /// 密集局部变量表，索引即 `LocalIdx(0..locals.len())`。
    /// 约定：[0..param_count) 为函数显式形参；[param_count..param_count+env_param_count)
    /// 为 `env_params` 绑定；后续为局部 let / 临时绑定 / 循环标签 / 闭包捕获。
    pub locals: Vec<LocalMeta>,
    /// 隐式与显式 `quote` 运行时依赖环境参数（取代 `FunctionDeclaration.env_parameters`）。
    pub env_params: Vec<RuntimeEnvParam>,
    /// 函数体内局部 `RuntimeId` 交付表达式（取代 `Function.runtime_deliveries`）。
    pub runtime_deliveries: Vec<RuntimeDelivery>,
    /// 本函数内所有 `match` 的编译期 Maranget 决策 DAG（由 `Op::Match` 直接以 MatchPlanIdx 索引）。
    /// 彻底删除包级 `BTreeMap<MatchPlanKey, MatchPlan>`。
    pub match_plans: Vec<CompactMatchPlan>,
    /// 本函数附带的前后置条件、outcomes、可达性目标、decreases、默认值、谓词角色。
    /// 所有子表达式均编码在同一个 `ops/data/tys/extra` 池中，仅存根 `ExprId`！
    pub contracts: BodyContracts,
    /// CMTT `quote` 嵌套表达式片段表（仅在含 quote 的 comptime 函数/模板中非空）。
    pub quote_fragments: Vec<BodyFragment>,
    /// 函数体根表达式 ID（常为末尾节点，支持单遍后序构造）。
    pub root: ExprId,

    // ======================== COLD SIDE TABLES (仅报错/调试/反射/卫生展开触及) =========
    /// 长度 = N：8 B/node 源码范围，独立堆块/独立磁盘 Section，热分析绝不触页。
    pub spans: Vec<SourceRange>,
    /// 长度 = patterns.len()：模式节点源码范围（冷）。
    pub pat_spans: Vec<SourceRange>,
    /// 本单元私有的卫生展开来源表（由 `SourceRange::generated(idx)` 局部索引）。
    /// 彻底解除对全局 `Package.expansion_sources` 递增游标的耦合！
    pub expansions: Vec<ExpansionSource>,
}

/// 统一 `TypeRef` 列存储：默认空环境零开销（4B/node），存在运行时环境时 8B/node。
#[derive(Debug)]
pub struct TypeRefColumn {
    pub cores: Vec<TermId>,
    /// 空切片表示所有节点的 env 均为 `RuntimeEnvId::EMPTY`；非空时长度严格等于 `cores.len()`。
    pub envs: Vec<RuntimeEnvId>,
}

impl TypeRefColumn {
    #[inline]
    pub fn get(&self, id: ExprId) -> TypeRef {
        let idx = id.index();
        let core = self.cores[idx];
        let env = if self.envs.is_empty() {
            RuntimeEnvId::EMPTY
        } else {
            self.envs[idx]
        };
        TypeRef { core, env }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BodyIrHeader {
    pub owner: AnalUnitId,
    pub decl: DeclId,
    pub phase: FunctionPhase,           // u8: Runtime=0, Comptime=1, NormalForm=2
    pub safety: SafetyLevel,            // u8: 与 04 对齐 — Safe=0, Verified=1, Unsafe=2（spec 由 VerifyFlags::IS_SPEC 表达）
    pub boundary: ContractBoundary,     // u8: Private=0, Public=1, CaseDef=2, TraitMethod=3
    pub flags: BodyFlags,               // u8: PURE | INLINE | HAS_LOOPS | HAS_EFFECTS | HAS_QUOTES | HAS_SPEC_OPS | HAS_RUNTIME_ENVS | MENTIONS_STR (1 << 7)
    pub param_count: u16,
    pub env_param_count: u16,
    pub result_local: LocalIdx,         // 可选 return 结果绑定（供 postcondition 使用）
    pub body_span: SourceRange,
}

/// 密集局部变量元数据（16 B/local，无堆分配）。
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LocalMeta {
    pub ty: TypeRef,                    // 8 B
    pub name: SymId,                    // 4 B（匿名临时绑定为 SymId::NONE）
    pub flags: LocalFlags,              // u16: MUTABLE | PARAM | ENV_PARAM | LOOP_LABEL | CAPTURE | COMPTIME_REF | NO_REBIND | PATTERN_OBSERVE
    pub scope_depth: u16,               // 词法块深度（供验证器与诊断使用）
}

/// 运行时依赖环境参数（20 B，取代含 Term 堆树的 RuntimeEnvParameter）。
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RuntimeEnvParam {
    pub decl: DeclId,                   // 对应声明参数或 IMPLICIT_RUNTIME_ENV 槽
    pub hole_id: u32,                   // 运行时身份槽 / RuntimeHoleId（u32::MAX 表示抽象未绑定）
    pub local: LocalIdx,                // 本 BodyIr 中对应的局部变量索引
    pub ty: TypeRef,                    // 8 B（已剥离 lift 的运行时载体类型）
}

/// 环境交付记录。BIR6 用四个 u32 依次保存目标洞、来源种类、来源编号、字段序号。
/// 非字段来源的末字为零。只有全局来源的编号随声明表重定位。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RuntimeDelivery {
    pub target_hole: u16,
    pub source: EnvDeliverySource,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EnvDeliverySource {
    OmittedDefaultGlobal,
    FromEnvParam(u16),
    FromLocalAddr(u32),
    FromLocalValue(u32),
    FromLocalField { local: u32, field: u32 },
    FromGlobalStatic(GlobalRuntimeId),
    FromGlobalVal(GlobalRuntimeId),
}

/// 扁平 SoA 模式池（所有 20 种 Pattern 变体，零 Box/Vec）。
#[derive(Debug, Default)]
pub struct PatternStore {
    pub ops: Vec<RawPatOp>,             // 1 B/pat
    pub data: Vec<u64>,                 // 8 B/pat
    pub extra: Vec<u32>,                // 变长子模式/字段名/重映射表
}

/// 取代包级 SafetyContracts + FunctionDeclaration 合约表达式的每函数紧凑合约视图。
/// 所有合约子表达式复用本 BodyIr 的 ops/data/tys/extra 池！
#[derive(Debug, Default)]
pub struct BodyContracts {
    pub preconditions: SmallRange,          // extra 中 ExprId 切片
    pub postconditions: SmallRange,         // extra 中 ExprId 切片
    pub decreases: SmallRange,              // extra 中 ExprId 切片
    pub result_reachability: SmallRange,    // extra 中 (ExprId, SourceRange) 对
    pub entry_snapshots: Vec<(LocalIdx, LocalIdx)>, // (param, snapshot_local)
    pub defaults: Vec<(u16, ExprId)>,       // (param_index, default_expr)
    pub outcomes: Option<CompactOutcomes>,  // Unconditional(ExprId) | Conditional(Vec<CompactOutcomeCase>)
    /// 仅包含标注了 `:label` 的验证语句（稀疏冷表，零开销常规路径）。
    pub predicate_labels: Vec<(ExprId, SymId)>,
}

/// 每函数自包含的编译期 Maranget 决策 DAG（完全平铺，零 BTreeMap / Term 堆树）。
#[derive(Debug)]
pub struct CompactMatchPlan {
    pub scrutinee_ty: TypeRef,
    pub flags: u8,                          // EXHAUSTIVE | EXACT | STRUCTURAL_EXACT
    pub dag_root: u32,
    pub dag_nodes: Vec<CompactDagNode>,     // 平铺 pattern_automata::DecisionDag 节点
    pub dag_extra: Vec<u32>,
    pub list_views: Vec<CompactListViewOps>,
    pub case_views: Vec<CompactCaseViewOps>,
    pub unreachable_arms: Vec<u16>,
}
```

#### 结构性不变量与细节说明

1. **完全冻结边界（Zero Active Inference State）**：
   依据[阶段冻结与求值边界](../staging-and-freezing.md)，写入最终 `BodyIr` 的每一个 `TermId` 与 `TypeRef` 都必须已经完成当前单元的冻结：严禁在 `BodyIr` 中残留任何活动推断变量 `MetaId`、未决约束等待者（waiter）或投机候选事务句柄。合法的开放形参（`Param`）与延迟残余计算（`defer`）以规范冻结态进入 `BodyIr`，在后续实例化阶段按需替换求值。
2. **三区访存分离**：
   - **HOT ARRAYS（`ops`, `data`, `tys`, `extra`）**：按节点构造顺序密集排列。长度严格满足 `ops.len() == data.len() == tys.cores.len() == spans.len()`；若 `tys.envs` 非空，则 `tys.envs.len() == tys.cores.len()`。
   - **FUNCTION-LOCAL TABLES（`patterns`, `locals`, `env_params`, `runtime_deliveries`, `match_plans`, `contracts`, `quote_fragments`）**：仅包含当前单元自身数据，跨函数引用一律通过 `DeclId` 或 `TermId` 间接定位，不存在任何跨函数指针或包级索引。
   - **COLD SIDE TABLES（`spans`, `pat_spans`, `expansions`）**：在内存中和 `.flimg` 磁盘段中均独立存放。在无诊断的正常检查与代码生成流程中，操作系统的按需分页机制甚至无需把冷段换入物理内存。
3. **`TypeRefColumn` 的按需升格机制**：
   `BodyIrBuilder` 初始将 `tys.envs` 保持为空 `Vec::new()`。只要插入节点的 `ty.env == RuntimeEnvId::EMPTY`，只向 `tys.cores` 追加 4 字节；一旦本函数内**首次**出现非空 `ty.env != RuntimeEnvId::EMPTY`，构建器执行一次性的惰性回填 `tys.envs.resize(tys.cores.len(), RuntimeEnvId::EMPTY)` 并置位 `header.flags |= HAS_RUNTIME_ENVS`，此后双列同步追加。该策略在零额外分支开销的前提下，让 >95% 不涉及运行时依赖类型的普通函数节省整整 4 B/node 的热区带宽。
4. **`locals` 槽位分段协议**：
   - `[0 .. param_count)`：显式形参，与函数签名形参序号严格一一对应；
   - `[param_count .. param_count + env_param_count)`：运行时依赖环境参数（如 `quote .allocator: lift *A` 剥离 `lift` 后的运行时载体 `*A`），与 `env_params` 按序对齐；
   - `[param_count + env_param_count .. locals.len())`：函数体局部变量、`let` 绑定、模式绑定、匿名临时量、循环标签（`LOOP_LABEL`）与闭包捕获槽（`CAPTURE`）。
   其中 `LocalFlags` 中的 `MUTABLE` 对应源语言 `var` 绑定（允许整体重赋），`NO_REBIND` 对应 `let` 或 `ComptimeReferenceNoRebind`（禁止整体重绑，但允许字段或 `.ref` 写入），`COMPTIME_REF` 标记编译期值引用参数（如 `comptime` 方法的 `self`），`PATTERN_OBSERVE` 标记不消耗所有权的观察模式绑定。
5. **`RuntimeDelivery` 与 BIR6 磁盘重定位格式**：
   `RuntimeDelivery` 记录本函数内每个需要向被调函数或 `Drop` 交付的运行时依赖洞（`target_hole: u16`）及其来源（`EnvDeliverySource`）：
   - `OmittedDefaultGlobal`：默认全局分配器（如 `std.mem.DefaultAllocator.default`），运行时零传参、零容器开销；
   - `FromEnvParam(u16)`：转递当前函数的第 `k` 个 `env_params`；
   - `FromLocalAddr(u32)` / `FromLocalValue(u32)` / `FromLocalField { local, field }`：从局部变量地址、局部变量值或局部结构字段提取运行时句柄；
   - `FromGlobalStatic(GlobalRuntimeId)` / `FromGlobalVal(GlobalRuntimeId)`：引用全局静态或常量实体。
   在 `.flimg` 的 BIR6 二进制段中，每条 `RuntimeDelivery` 固定占 4 个 `u32`（16 B）：`[target_hole, kind_tag, source_id, field_idx]`。非 `FromLocalField` 来源的第 4 字恒为 `0`；跨编译单元链接合并声明表时，**仅** `FromGlobalStatic` 与 `FromGlobalVal` 两种来源的第 3 字需要随声明表重定位，其余 5 种来源均为函数内自洽整数，实现 O(1) 加载零修补。
6. **`BodyContracts` 同池编码优势**：
   前置条件（`preconditions`）、后置条件（`postconditions`）、终止度量（`decreases`）、结果可达性（`result_reachability`）、默认实参（`defaults`）与 `outcomes` 全部复用当前 `BodyIr` 的 `ops`/`data`/`tys`/`extra` 节点池，仅在 `BodyContracts` 中保存根 `ExprId`（或指向 `extra` 的 `SmallRange`）。这样合约表达式可直接引用同一张 `locals` 表（包括 `header.result_local` 与 `entry_snapshots`），无需维护独立的“合约微型 IR”或额外的变量重映射表。

   例如，当一个 `verified` 函数同时声明前置条件、后置条件、终止度量与默认参数时，所有合约表达式都作为同一 `BodyIr` 中的普通子树编码：
   - **入口快照（`entry_snapshots`）**：当后置条件或 `outcomes` 需要对比参数调用前的初始状态时，`BodyIrBuilder` 为对应参数分配独立快照槽 `(param_local, snapshot_local)` 并在函数入口发射 `0x5B UnaryConv(Snapshot, param)`；
   - **返回值绑定（`header.result_local`）**：若存在后置条件，分配专用结果局部槽并记录于 `BodyIrHeader.result_local`；无后置条件时该字段为 `LocalIdx::NONE`，对常规函数零额外槽位；
   - **稀疏谓词标签表（`predicate_labels`）**：仅当源代码中某条验证谓词带有显式 `:label` 标记时才写入 `(ExprId, SymId)`，普通无标签谓词直接依靠 `0x90 Predicate` 内联的 `PredicateRole` 零开销完成分类；
   - **默认参数同池编码（`defaults`）**：可选参数（如 `.limit: usize = 64`）的默认值表达式按 `(param_index, default_expr)` 直接存储在被调函数的 `BodyIr` 中，调用点按需引用或由 `ComptimeVm` 就地求值，彻底淘汰旧 `FunctionDeclaration` 携带的独立 `Vec<nir::Expr>`。
   - **`CompactOutcomes` 条件结果视图**：`Unconditional(ExprId)` 对应单一无条件内存/状态结果；`Conditional(Vec<CompactOutcomeCase>)` 对应多分支条件结果（如成功 vs 特定错误变体时的不同后置条件与可达性边界），其中每条分支的条件与结论仍指向同池 `ExprId`。

   ```text
   BodyIr 同池布局示意（含前置/后置合约的函数）:
     ops[0 .. k1]      ──► 默认实参表达式 (contracts.defaults 引用)
     ops[k1 .. k2]     ──► 前置条件 & decreases 表达式 (contracts.preconditions / decreases 引用)
     ops[k2 .. k3]     ──► 主函数体表达式 (BodyIr.root 指向 k3 - 1)
     ops[k3 .. N]      ──► 后置条件 & outcomes 表达式 (引用 header.result_local 与 entry_snapshots)
   ```
   单池分段排布使 `Iir` 降码在正常代码生成阶段只需从 `BodyIr.root` 出发遍历 `[k2 .. k3)` 即可自然跳过所有规格合约节点，而 `FnVerify` 却能在同一个扁平索引空间内零拷贝完成函数体与合约的联合验证。
7. **`CompactMatchPlan` 自包含决策 DAG**：
   Elaboration 阶段完成穷尽性检查（exhaustiveness）与 Maranget 模式矩阵编译后，直接把生成的 `DecisionDag` 平铺写入本函数的 `match_plans: Vec<CompactMatchPlan>`，并把返回的 `MatchPlanIdx` 写进对应 `Op::Match` 的 `extra` 首字。`list_views` 与 `case_views` 分别记录列表切片视图与多态枚举/视图协议的解析操作，供 `ComptimeBc` 降码与 `Iir` 降码无条件复用，避免下游二次重跑模式矩阵算法。

#### `BodyIrBuilder` 单遍后序构造与 `.flimg` 4KB 页对齐零拷贝布局

在 `UnitElab<'pt>` 内部，表达式节点通过线程局部的 `BodyIrBuilder` 按自底向上（后序）方式线性追加：
- 每构造一个子节点立即获得密集 `ExprId(ops.len() as u32)`，因此对绝大多数非循环表达式图，父节点的 `ExprId` 严格大于其直接子节点的 `ExprId`（拓扑逆序天然成立，根表达式 `root` 往往就是末尾节点 `ExprId(N - 1)`）；
- 若 elaboration 期间在投机重载/候选探测中失败，`UnitElab::LocalUndoLog` 仅需记录检查点 `(ops_len, extra_len, pats_len, pat_extra_len, locals_len, match_plans_len, expansions_len)`，回滚时直接执行 `Vec::truncate(...)` 即可 O(1) 复原，零堆节点逐个释放开销；
- 在冻结进入 `.flimg` 磁盘镜像时，`BodyIr` 严格按热/局部/冷三个物理分区序列化，并且对热数组与冷数组施加 4KB 页对齐边界，使下游按 `DeclId` 懒映射（`mmap`）读取时满足以下零拷贝布局：

| `.flimg` 分区 | 包含的 `BodyIr` 字段 | 对齐与访存特性 | 零拷贝加载安全校验 |
|---|---|---|---|
| **Header 区** | `BodyIrHeader`（固定 32 B）+ 各数组长度/段偏移表 | 8 字节对齐，随 `DeclId` 索引表预读 | 校验魔数、版本、`root < N`、`param_count + env_param_count <= locals.len()` |
| **Hot 区（4KB 页对齐）** | `ops: [RawOp; N]`、`data: [u64; N]`、`tys.cores: [TermId; N]`、可选 `tys.envs: [RuntimeEnvId; N]`、`extra: [u32; E]` | 顺序连续排布；`FnVerify`/`ComptimeVm`/`Iir` 顺序流扫，硬件预取命中率 > 95% | `RawOp` 256 位模式全合法；所有 `TermId`/`RuntimeEnvId` 经池边界检；`extra` 切片边界预检 |
| **Local Table 区** | `patterns`、`locals`、`env_params`、`runtime_deliveries`（BIR6 4×`u32`）、`match_plans`、`contracts`、`quote_fragments` | 单函数独占，随函数体加载 | `LocalIdx < locals.len()`、`PatId < patterns.ops.len()`、`MatchPlanIdx < match_plans.len()`；仅全局 `RuntimeDelivery` 重定位 |
| **Cold 区（独立 4KB 页）** | `spans: [SourceRange; N]`、`pat_spans: [SourceRange; P]`、`expansions: [ExpansionSource]` | 与热区物理隔离；无错路径 0 缺页中断、0 L1d/TLB 占用 | 校验 `SourceRange::generated(idx)` 的 `idx < expansions.len()` |

#### 复杂 `extra: [u32]` 平铺编码精确解码规范

为保证 `BodyIrBuilder`、`BodyIrDisplay`、`FnVerify`、`ComptimeBc` 降码器与 `Iir` 降码器共享逐字一致的解析契约，五类复合变长编码在 `extra` 中的字偏移布局严格规定如下：

1. **`CallArgEnc`（每实参固定 2 字 = 8 B）**：
   - `word0[1:0]`：`passing` 传递模式（`0 = ByValue`、`1 = ComptimeReference`、`2 = ComptimeReferenceNoRebind`、`3 = DeferredStage`）；
   - `word0[2]`：`is_default`（`1` 表示由声明默认实参表达式自动填充，`0` 表示调用点显式实参）；
   - `word0[7:3]`：保留位（恒为 `0`）；
   - `word0[31:8]`：`parameter`（目标形参 0-based 位置索引，支持命名参数与重排实参）；
   - `word1`：`value_expr: ExprId`。
2. **`EffectHandlerEnc`（单效应处理器变长流）**：
   - 固定 7 字前缀：`[0]=op_decl: DeclId`，`[1]=op_args_slice: SliceId`，`[2]=abi_u8`，`[3]=fallback_local_or_MAX`，`[4]=sig_core: TermId`，`[5]=sig_env: RuntimeEnvId`，`[6]=arms_len`；
   - 紧随 `arms_len` 组 3 字匹配臂：`[(pat_id: PatId, guard_opt: ExprId, body_expr: ExprId)]`（无守卫时 `guard_opt == ExprId::NONE`）。
3. **`BitSelEnc`（位段选择链）**：
   - 按 `sel_len` 顺序流式解码，首字为选择类型标签：
     - `tag == 0`（`Static`）：共 3 字 `[0, start_bit, end_bit]`；
     - `tag == 1`（`Index`）：共 2 字 `[1, index_expr]`；
     - `tag == 2`（`Window`）：共 4 字 `[2, start_expr, end_expr, fixed_width]`。
4. **`NFArgEnc`（范式/名义实参树平铺）**：
   - 任意嵌套节点通过 `child_offsets` 存储同数组 `extra` 内的绝对 `u32` 下标，解码器只需单次索引跳转 `extra[child_off..]`，且所有子下标严格单调小于或大于父下标以保证无环有向树结构；
   - 叶子 `Literal(ContextualLiteral)` 保留源字面量文本的 `SymId` 与符号位，使尚未确定数值宽度的多态范式实参在实例化前零精度损失。
5. **`CompactMatchPlan::dag_nodes`（平铺 Maranget 决策节点）**：
   - 每个 `CompactDagNode` 为定长 Pod 结构体，涵盖五类决策动作：`SwitchTag { scrutinee_path, cases_extra_range, default_node }`（枚举/错误行判别跳转）、`TestBool { path, on_true, on_false }`、`TestOptional { path, on_present, on_absent }`、`TestLit { path, lit_val, on_eq, on_ne }`、`Leaf { arm_index, bindings_extra_range, guard_opt, fallback_node }`；
   - `ComptimeBc` 与 `Iir` 均按同一张 `dag_nodes` 线性生成基本块跳转图，确保模式匹配语义与副作用顺序（包括守卫求值与失败回溯）在编译期与运行时 100% 一致。

---

### 3. `data: u64` 位打包约定

定义统一零成本辅助函数（`#[inline(always)]`）：
- `pack2(a: u32, b: u32) -> u64`: `(a as u64) | ((b as u64) << 32)`
- `pack_sub(sub: u8, payload: u32) -> u64`: `(sub as u64) | ((payload as u64) << 32)`
- `pack_flags24(flags: u8, val24: u32, hi: u32) -> u64`: `((flags as u64) | ((val24 as u64) << 8)) | ((hi as u64) << 32)`
- `ExtraSlice` 在 `extra: Vec<u32>` 中按定长前缀约定存储，**绝不在 `extra` 之外再做堆分配**。

```text
data: u64 三种标准位打包视图（小端序统一，.flimg 磁盘布局逐位一致）:

1) pack2(lo: u32, hi: u32):
   63                              32 31                              0
  +----------------------------------+----------------------------------+
  |            hi (u32)              |            lo (u32)              |
  +----------------------------------+----------------------------------+

2) pack_sub(sub: u8, payload: u32):
   63                              32 31                  8 7          0
  +----------------------------------+---------------------+------------+
  |          payload (u32)           |    reserved (0)     |  sub (u8)  |
  +----------------------------------+---------------------+------------+

3) pack_flags24(flags: u8, val24: u32, hi: u32):
   63                              32 31                  8 7          0
  +----------------------------------+---------------------+------------+
  |            hi (u32)              |     val24 (24b)     | flags (u8) |
  +----------------------------------+---------------------+------------+
```

**打包边界约束**：
- `pack_sub` 的 `[31:8]` 保留位在构造时必须清零，保证二进制哈希确定性；
- `pack_flags24` 构造前必须断言 `val24 <= 0x00FF_FFFF`；当 `Op::FunctionType` 的 `params_len` 或 `Op::EffectRequest` 的 `allowed_index` 合法范围超过 24 位时（实际语言受限于栈帧/签名上限，远小于 `16M`），构建器须发出结构化上限诊断而非静默截断；
- 所有指向 `extra` 的 `ExtraIdx(offset)` 在反序列化校验阶段必须满足 `offset < extra.len()` 且依据前缀长度计算的尾下标 `<= extra.len()`，杜绝越界读 panic。

---

### 4. 全部 166 个 `ExprKind` 变体完整无损编码表

为兼顾 **L1i 指令缓存紧凑性**（避免 166 路巨型 jump table 引发 `perf` 实测的 29% 前端取指停顿）与 **O(1) 零 `extra` 热路径解码**，`RawOp(u8)` 划分 **106 个顶层主操作码**（预留 150 个空位供未来演进），并将 1 操作数冷门反射/类型查询/规格内存操作通过 1 字节 `sub` 归组（`data = pack_sub(sub, operand)`，同样 **0 `extra` 词**）。

下表逐一覆盖 `compiler/nir/src/program.rs:1518–2074` 中 **全部 166 个 `ExprKind` 变体**（零遗漏）：

#### A. 字面量、局部变量、常量与冻结/阶段值（18 个旧变体）

| `RawOp` 编号 & 名称 | 对应旧 `nir::ExprKind` | `data: u64` 布局 | `extra: [u32]` 布局 |
|---|---|---|---|
| `0x00 Unit` | `Unit` | `0` | 无 |
| `0x01 LitBool` | `Literal(Bool)` | `0` 或 `1` | 无 |
| `0x02 LitChar` | `Literal(Char)` | `ch as u32` | 无 |
| `0x03 LitF16` | `Literal(Float16)` | `bits as u64` | 无 |
| `0x04 LitBf16` | `Literal(BFloat16)` | `bits as u64` | 无 |
| `0x05 LitF32` | `Literal(Float32)` | `bits as u64` | 无 |
| `0x06 LitF64` | `Literal(Float64)` | `bits`（完整 64-bit） | 无 |
| `0x07 LitI64` | `Literal(SignedInteger)`（若在 `i64` 范围内） | `v as u64` | 无 |
| `0x08 LitU64` | `Literal(UnsignedInteger)`（若在 `u64` 范围内） | `v` | 无 |
| `0x09 LitStr` | `Literal(String)` | `SymId.0 as u64` | 无 |
| `0x0A LitSym` | `Literal(Symbol)` | `SymId.0 as u64` | 无 |
| `0x0B LitTerm` | `Literal(SignedInteger \| UnsignedInteger 超 64b \| BitVec \| Integer \| Float \| Description)` | `TermId.0 as u64`（已在 `SemanticPool` 驻留） | 无 |
| `0x0C LitPendingNum` | `Literal(PendingInteger \| PendingFloat)` | `pack_sub((is_float << 1) \| negative, SymId.0)` | 无 |
| `0x0D Local` | `Local(LocalId)` | `LocalIdx.0 as u64` | 无 |
| `0x0E Function` | `Function(DeclarationId)` | `DeclId.0 as u64` | 无 |
| `0x0F TypeValue` | `TypeValue(Term)` | `pack2(core: TermId, env: RuntimeEnvId)` | 无 |
| `0x10 ComptimeValue` | `ComptimeValue(Term)` | `pack2(core: TermId, env: RuntimeEnvId)` | 无 |
| `0x11 StagedValue` | `StagedValue(Term)` | `pack2(core: TermId, env: RuntimeEnvId)` | 无 |

**A 组编码契约与语义边界**：
- **零 `extra` 全覆盖**：本组 18 个节点均只占 1 个 `ops` 字节 + 1 个 `data` 字（`0` 个 `extra` 词），覆盖函数中占比最高的叶节点（局部变量读取、布尔/整数字面量、类型常量与静态函数引用）。
- **精确字面量类型分离**：`LitI64` / `LitU64` 仅用于落入 `i64`/`u64` 范围的定宽机器整数，其具体宽度（如 `i8`/`i32`/`i64` 或 `u8`/`usize`/`u64`）由 `tys.get(id)` 决定；任意精度编译期整数 `Integer`、精确十进制 `Float`、`i128`/`u128` 越界值和任意位宽 `BitVec` 均落入 `LitTerm`，避免截断或精度丢失。
- **`LitPendingNum` 的存在边界**：仅出现在尚未具体化目标数值类型的开放泛型定义或范式输入中（例如 `comptime` 泛型函数体内待实例化的字面量）；进入最终运行时 `Iir` 降码前必须已消解为具体数值类型。
- **`TypeValue` vs `ComptimeValue` vs `StagedValue`**：三者共享 `pack2(core, env)` 布局，但阶段语义严格区分：`TypeValue` 承载一等类型值（类型为 `Type`），`ComptimeValue` 承载已冻结的编译期求值常量，`StagedValue` 承载开放定义中合法保留的阶段值（在实例化替换时进一步落地）。

#### B. 可选、错误结果与代数效应（8 个旧变体）

| `RawOp` 编号 & 名称 | 对应旧 `nir::ExprKind` | `data: u64` 布局 | `extra: [u32]` 布局 |
|---|---|---|---|
| `0x12 OptionalPresent` | `OptionalPresent(e)` | `e: ExprId` | 无 |
| `0x13 OptionalAbsent` | `OptionalAbsent` | `0`（目标 `?T` 在 `tys[id]`） | 无 |
| `0x14 ErrorConvert` | `ErrorConvert { conversion, value }` | `pack_sub(conversion as u8, value)`（`0=Success,1=Failure,2=Embed,3=Product`） | 无 |
| `0x15 EffectResume` | `EffectResume(e)` | `e: ExprId` | 无 |
| `0x16 EffectComputation` | `EffectComputation { effects, body }` | `pack2(body, extra_idx)` | `[eff_len, (op_decl, op_args_slice)...]` |
| `0x17 EffectRun` | `EffectRun { computation, slots }` | `pack2(computation, extra_idx)` | `[slots_len, slot_0..]` |
| `0x18 EffectRequest` | `EffectRequest { operation, abi, allowed_index, signature, arguments }` | `pack_flags24(abi as u8, allowed_idx, extra_idx)` | `[op_decl, op_args_slice, sig_core, sig_env, args_len, arg_0..]` |
| `0x19 EffectHandle` | `EffectHandle { computation, handlers, outer }` | `pack2(computation, extra_idx)` | `[handlers_len, outer_len, EffectHandlerEnc..., (outer_decl, outer_args_slice)...]` |

> `EffectHandlerEnc` 在 `extra` 中紧凑编码为：`[op_decl, op_args_slice, abi_u8, fallback_u32_or_MAX, sig_core, sig_env, arms_len, (pat_id, guard_opt_expr, body_expr)...]`。

**B 组编码契约与 Flurry 语义示例**：
- Flurry 没有标准库 `Option`/`Result` 枚举；原生可选 `?T` 直接编码为 `OptionalPresent(e)` / `OptionalAbsent`（目标类型 `?T` 完整保存在 `tys[id]` 中），原生错误行 `!E T` / `![E1, E2] T` 的四类行转换全部归一到 `ErrorConvert` 的 4 种 `conversion` 子标签：
  - `0 = Success`：将普通值 `v: T` 提升为 `!R T` 的成功分支；
  - `1 = Failure`：将错误值 `e: E` 提升为 `![..., E, ...] T` 的失败分支（对应 `error e`）；
  - `2 = Embed`：将子错误行 `!R1 T` 无损嵌入超错误行 `!R2 T`（`R1 ⊆ R2`）；
  - `3 = Product`：错误行积/组合转换。
- 代数效应 `effect op(...) -> R` 的调用 `op(args)#` 编码为 `EffectRequest`，其中 `abi` 区分 direct passing（`^attrs.effects.direct_passing`）与通用 delimited-continuation ABI，`allowed_index` 指向外层 `EffectComputation` 允许集合中的静态槽位以支持 O(1) 处理器定位；处理块 `expr# { ... }` 编码为 `EffectHandle`，内部恢复 `resume v` 编码为 `EffectResume(v)`。

```flurry
-- Flurry 源码：原生错误行与代数效应
enum ParseErr { UnexpectedEof, InvalidByte, }
effect next_byte() -> ?u8;

fn read_non_zero() -> #next_byte !ParseErr u8 {
    let b = next_byte()#;
    b match {
        null => error ParseErr.UnexpectedEof,
        0? => error ParseErr.InvalidByte,
        v? => v,
    }
}
```

在 `BodyIr` 中，上述函数体的核心节点流为：`EffectRequest(next_byte)` → `Let(%b, ...)` → `Match(%b, plan#0)`，其中三条分支分别降为 `ErrorConvert(Failure, VariantUnit(ParseErr, 0))`、`ErrorConvert(Failure, VariantUnit(ParseErr, 1))` 与 `ErrorConvert(Success, Local(%v))`，全程零堆树包装。

#### C. 绑定、赋值、控制流、模式匹配与调用（19 个旧变体）

| `RawOp` 编号 & 名称 | 对应旧 `nir::ExprKind` | `data: u64` 布局 | `extra: [u32]` 布局 |
|---|---|---|---|
| `0x1A Block` | `Block { statements, result }` | `pack2(result_opt, extra_idx)` | `[stmts_len, stmt_0..]` |
| `0x1B CallPrep` | `CallPreparation { statements, result }` | `pack2(result_opt, extra_idx)` | `[stmts_len, stmt_0..]`（透传 TemporaryEnd 边界） |
| `0x1C Let` | `Let { binding, value }` | `pack2(binding: LocalIdx, value: ExprId)` | 无 |
| `0x1D LetPattern` | `LetPattern { pattern, value, guard, otherwise }` | `pack2(pat_id, extra_idx)` | `[value_expr, guard_opt, otherwise_opt]` |
| `0x1E AssignLocal` | `Assign { place(fields=[]), value }` | `pack2(root: LocalIdx, value: ExprId)` | 无（>90% 赋值走此零 extra 快速路径） |
| `0x1F AssignPlace` | `Assign { place(fields=[..]), value }` | `pack2(value: ExprId, extra_idx)` | `[root_local, fields_len, (owner_decl_or_MAX_anon, field_idx)...]` |
| `0x20 If` | `If { condition, then_branch, else_branch }` | `pack2(cond: ExprId, extra_idx)` | `[then_expr, else_opt_expr]` |
| `0x21 Match` | `Match { value, arms }` | `pack2(value: ExprId, extra_idx)` | `[match_plan_idx_or_NONE, arms_len, (pat_id, guard_opt, body_expr)...]` |
| `0x22 Loop` | `Loop { identity, body }` | `pack2(label: LocalIdx, body: ExprId)` | 无 |
| `0x23 Break` | `Break(identity)` | `label: LocalIdx` | 无 |
| `0x24 Continue` | `Continue(identity)` | `label: LocalIdx` | 无 |
| `0x25 Return` | `Return(opt)` | `opt_expr`（`ExprId::NONE` 表空返回） | 无 |
| `0x26 Discard` | `Discard(e)` | `e: ExprId` | 无 |
| `0x27 UnsafeScope` | `UnsafeScope(e)` | `e: ExprId` | 无 |
| `0x28 Call` | `Call { callee, arguments, parameter_bindings, env_arguments }` | `pack2(callee: ExprId, extra_idx)` | `[args_len, env_len, bind_len, CallArgEnc..., env_arg_0.., bind_local_0..]` |
| `0x29 CallSimple` | `Call`（快速路径：`env=[]`, `bind=[]`, 全 Value 非默认位置实参） | `pack2(callee: ExprId, extra_idx)` | `[args_len, arg_expr_0..]`（每实参仅 4 B！） |
| `0x2A Intrinsic` | `Intrinsic { tag, binding, inputs }` | `pack2(checked_op_or_MAX, extra_idx)` | `[family_decl, variant_u32, inputs_len, input_0..]` |
| `0x2B DynCast` | `DynCast(Box<DynCast>)` | `pack2(value_expr, extra_idx)` | `[iface_decl, iface_args_slice, subj_core, subj_env, by_ptr_u32, env_len, env_arg_0.., env_id_core_0..]` |
| `0x2C DynCall` | `DynCall(Box<DynCall>)` | `pack2(receiver_expr, extra_idx)` | `[iface_decl, iface_args_slice, member_decl, by_val_u32, args_len, bind_len, CallArgEnc..., bind_local_0..]` |

> `CallArgEnc` 在 `extra` 中仅占 2 个 `u32`（8 B）：`word0 = (passing as u32 & 0x3) | ((is_default as u32) << 2) | ((parameter as u32) << 8)`，`word1 = value_expr.0`。

**C 组快速路径拆分与生命周期边界**：
- **`AssignLocal` vs `AssignPlace`**：绝大多数赋值直接写入单个局部槽（`var x = 0; x = x + 1;`），编码为 `0x1E AssignLocal` 消耗 `0` 个 `extra` 词；仅当左值包含至少一层字段投影（如 `self.len = n` 或 `s.a.b = v`）时退入 `0x1F AssignPlace`，其中 `owner_decl == u32::MAX` 表示匿名记录字段。
- **`CallSimple` vs `Call`**：普通位置按值调用（无默认参数填充、无运行时依赖 `env_arguments`、无 `ComptimeReference*` 传参、无额外 `parameter_bindings`）走 `0x29 CallSimple`，每个实参仅占 `1 u32 = 4 B`，将常见调用的 `extra` 开销削减 50% 以上。
- **`CallPrep` 的临时清理语义**：`0x1B CallPrep` 保留与 `0x1A Block` 相同的物理布局，但在 `FnVerify` 与 `Iir` 降码中显式标定实参求值期产生的临时绑定必须在调用返回边界（`TemporaryEnd`）按逆序执行 `Drop`/清理，防止临时资源提前释放或跨越整条语句延迟泄漏。
- **`Loop` / `Break` / `Continue`**：Flurry 源码中的 `:label`、`break label;`、`continue label;` 与匿名 `while`/`for` 循环在 elaboration 后统一归一化为带 `LocalIdx`（带 `LocalFlags::LOOP_LABEL`）的 `Loop`/`Break`/`Continue`，无需字符串查找。

#### D. 聚合构造、字段投影、闭包与可调用实例（18 个旧变体）

| `RawOp` 编号 & 名称 | 对应旧 `nir::ExprKind` | `data: u64` 布局 | `extra: [u32]` 布局 |
|---|---|---|---|
| `0x2D Tuple` | `Tuple(items)` | `pack2(len, extra_idx)` | `[item_0..]` |
| `0x2E Array` | `Array(items)` | `pack2(len, extra_idx)` | `[item_0..]` |
| `0x2F TypeList` | `TypeList(items)` | `pack2(len, extra_idx)` | `[item_0..]` |
| `0x30 Record` | `Record { declaration, fields }` | `pack2(decl: DeclId, extra_idx)` | `[len, field_0..]` |
| `0x31 AnonRecord` | `AnonymousRecord { fields }` | `pack2(len, extra_idx)` | `[field_0..]`（字段名存于 `tys[id]`） |
| `0x32 Object` | `Object { names, fields }` | `pack2(len, extra_idx)` | `[(opt_sym_id, field_expr)...]` |
| `0x33 VariantUnit` | `Variant { declaration, index, fields: [] }` | `pack2(decl: DeclId, index: u32)` | 无（零 extra 快速路径） |
| `0x34 Variant` | `Variant { declaration, index, fields }` | `pack2(decl: DeclId, extra_idx)` | `[index, len, field_0..]` |
| `0x35 Field` | `Field { value, declaration, index }` | `pack2(value: ExprId, field_idx: u32)` | 无（`decl` 由 `tys[value].core` 名义头 O(1) 校验；若需显式覆盖则用 `0x36`） |
| `0x36 AnonField` | `AnonymousField { value, name, index }` | `pack2(value: ExprId, field_idx: u32)` | 无（字段名由 `tys[value].core` 的 AnonRecord 槽 O(1) 取得） |
| `0x37 NamedField` | `NamedField { value, name }` | `pack2(value: ExprId, name: SymId)` | 无 |
| `0x38 Closure` | `Closure { parameters, captures, body }` | `pack2(body: ExprId, extra_idx)` | `[params_len, caps_len, param_local_0.., (cap_local, cap_ty_core, cap_ty_env, opt_init_expr)...]` |
| `0x39 FunctionInstance` | `FunctionInstance { declaration, arguments }` | `pack2(decl: DeclId, args: SliceId)` | 无（实参已驻留 `SemanticPool`！） |
| `0x3A TraitMethod` | `TraitMethod { interface, member, subject, interface_arguments, method_arguments }` | `pack2(member: DeclId, extra_idx)` | `[iface_decl, iface_args_slice, method_args_slice, subj_core, subj_env]` |
| `0x3B AssociatedValue` | `AssociatedValue { interface, member, subject }` | `pack2(member: DeclId, extra_idx)` | `[iface_decl, iface_args_slice, subj_core, subj_env]` |
| `0x3C ComptimeFnInstance` | `ComptimeFunctionInstance { declaration, inputs: ClauseOperands }` | `pack2(decl: DeclId, extra_idx)` | `[stmts_len, args_len, obs_len, stmt_0.., arg_0.., (slot, term_id)...]` |
| `0x3D PlannedFnInstance` | `PlannedFunctionInstance { declaration, arguments, plan }` | `pack2(decl: DeclId, extra_idx)` | `[has_plan, NormalFormArgsEnc..., Option<NormalFormInputPlanEnc>]` |
| `0x3E BuildMetadata` | `BuildMetadata { owner, selector, entries }` | `pack2(selector: ExprId, extra_idx)` | `[owner_lo, owner_hi, len, (sym_id, id_lo, id_hi, opt_term_id)...]` |

**D 组设计要点**：
- **`Field` / `AnonField` 的零冗余压缩**：旧 `nir::ExprKind::Field` 额外携带 `declaration: DeclarationId`，而 `tys[value].core` 本身就是名义结构体实例（含 `DeclId`）。省略重复的 `DeclId` 使 `0x35 Field` 与 `0x36 AnonField` 全部压进 `pack2(value, field_idx)` 的 8 字节定长槽，实现零 `extra` 投影。
- **`FunctionInstance` 直接引用 `SemanticPool`**：泛型函数的实参列表在 elaboration 期间已规范化并驻留为 `SliceId`，`0x39 FunctionInstance` 直接打包 `(decl, args)`，既省去 `extra` 分配，也使两个同实参函数实例在哈希和记忆化比较中退化为 64-bit 整数相等。
- **`VariantUnit` 快速路径**：无负载枚举变体（尤其是错误枚举的常规变体与状态机标签）直接走 `0x33 VariantUnit`，零 `extra` 词。
- **`Closure` 捕获表自包含**：每个捕获项 `(cap_local, cap_ty_core, cap_ty_env, opt_init_expr)` 完整记录捕获类型（含运行时依赖环境）和可选初始化表达式，满足 Flurry 显式环境闭包（`%{item: Trace} fn() -> u32`）的移动与借用检查契约。

#### E. 标量算术、比较、逻辑与位向量操作（36 个旧变体）

| `RawOp` 编号 & 名称 | 对应旧 `nir::ExprKind` | `data: u64` 布局 | `extra: [u32]` 布局 |
|---|---|---|---|
| `0x3F IntNeg` | `IntegerNegate(e)` | `e: ExprId` | 无 |
| `0x40..0x4A Int*` (11 ops) | `IntegerBinary { op, left, right }` (`Add, Sub, Mul, DivTrunc, RemTrunc, Eq, Ne, Lt, Le, Gt, Ge`) | `pack2(left, right)` | 无 |
| `0x4B FloatNeg` | `FloatNegate(e)` | `e: ExprId` | 无 |
| `0x4C..0x50 Float*` (5 ops) | `FloatBinary { op, left, right }` (`Add, Sub, Mul, Div, Rem`) | `pack2(left, right)` | 无 |
| `0x51 ScalarEq` | `ScalarEqual(l, r)` | `pack2(l, r)` | 无 |
| `0x52 TemplateEq` | `TemplateEqual(l, r)` | `pack2(l, r)` | 无 |
| `0x53 ScalarLe` | `ScalarLessEqual(l, r)` | `pack2(l, r)` | 无 |
| `0x54 ScalarLt` | `ScalarLess(l, r)` | `pack2(l, r)` | 无 |
| `0x55 ScalarGt` | `ScalarGreater(l, r)` | `pack2(l, r)` | 无 |
| `0x56 ScalarGe` | `ScalarGreaterEqual(l, r)` | `pack2(l, r)` | 无 |
| `0x57 BitEq` | `BitEqual(l, r)` | `pack2(l, r)` | 无 |
| `0x58 Not` | `Not(e)` | `e: ExprId` | 无 |
| `0x59 And` | `And(l, r)` | `pack2(l, r)` | 无 |
| `0x5A Or` | `Or(l, r)` | `pack2(l, r)` | 无 |
| `0x5B UnaryConv` | `BitConvert`, `NewtypeConvert`, `Snapshot`, `TakeBits`, `IntegerRepresentation`, `TryIntegerConvert`, `PrimitiveConvert`, `ComptimeIntegerConvert`, `ComptimeFloatConvert` (9 变体) | `pack_sub(UnaryConvOp as u8, operand)` | 无 |
| `0x5C BitIndex` | `BitIndex(val, idx)` | `pack2(val, idx)` | 无 |
| `0x5D BitConcat` | `BitConcat(l, r)` | `pack2(l, r)` | 无 |
| `0x5E BitSlice` | `BitSlice { value, start, end }` | `pack2(value, (start as u32) \| ((end as u32) << 16))`（超 65535 用 `0x5F`） | 无 |
| `0x5F BitSliceWide` | `BitSlice`（`start/end >= 65536`） | `pack2(value, extra_idx)` | `[start, end]` |
| `0x60 BitWindow` | `BitWindow { value, start, end }` | `pack2(value, extra_idx)` | `[start, end]` |
| `0x61 BitAssign` | `BitAssign { place, storage_type, start, end, value }` | `pack2(value, extra_idx)` | `[storage_core, storage_env, start, end, root_local, fields_len, PlaceFields...]` |
| `0x62 BitUpdate` | `BitUpdate { place, storage_type, selections, value }` | `pack2(value, extra_idx)` | `[storage_core, storage_env, root_local, fields_len, sel_len, PlaceFields..., BitSelEnc...]` |
| `0x63 BitWritePtr` | `BitWritePointer { pointer, selections, value }` | `pack2(pointer, extra_idx)` | `[value, sel_len, BitSelEnc...]` |

> `BitSelEnc` 在 `extra` 中编码全部 3 种 `BitSelection`：`0 => [0, start, end]`（`Static`）；`1 => [1, index_expr]`（`Index`）；`2 => [2, start_expr, end_expr, width]`（`Window`）。

**E 组设计要点与边界**：
- **高频算术 100% 零 `extra`**：`0x3F..=0x5D` 全部 31 个标量/位运算主操作码直接将两个操作数 `ExprId` 打包进 `data: u64`，不触及 `extra`，且操作数的数值域（定宽有符号/无符号 vs 任意精度 `Integer` vs `f16/bf16/f32/f64/DecimalFloat`）由 `tys[left]` / `tys[right]` 与 `tys[id]` 唯一确定。
- **短路逻辑语义**：`0x59 And` 与 `0x5A Or` 保持严格的左到右短路求值语义；`ComptimeBc` 与 `Iir` 降码器分别将其降为 `JmpIfNot` / `JmpIf` 分支，确保右侧可能触发溢出、除零或 `CompileError` 的子表达式在短路成立时绝不求值。
- **`0x5B UnaryConv` 九合一子操作码**：将 9 种单目表示/数值转换（含 newtype `.as(NewType)` 对应的 `NewtypeConvert`、验证前置快照 `Snapshot`、编译期任意精度转换 `ComptimeIntegerConvert` / `ComptimeFloatConvert` 等）归并为单条主操作码 + 1 字节 `sub`，既保持 0 `extra` 词，又避免主分发 `match` 膨胀。各子操作码精确分工如下：

| `sub` | `UnaryConvOp` 名称 | 语义与阶段约束 |
|---:|---|---|
| `0` | `BitConvert` | 同位宽比特重解释（保留 IEEE-754 精确 `NaN`/`±0.0` 位模式） |
| `1` | `NewtypeConvert` | newtype 包装与拆包（对应源码 `.as(NewType)` / 底层表示转换，零运行时开销） |
| `2` | `Snapshot` | 验证合约前置状态快照（仅出现在 `BodyContracts.entry_snapshots` 或 `HAS_SPEC_OPS` 函数体中） |
| `3` | `TakeBits` | 整数/浮点至定宽 `BitVec` 的位抽取视图 |
| `4` | `IntegerRepresentation` | 枚举或定宽整数的底层机器整数表示读取 |
| `5` | `TryIntegerConvert` | 带范围校验的整数窄化/符号转换（产出原生 `?T`） |
| `6` | `PrimitiveConvert` | 标量数值间的静态合法转换（如 `u8` → `i64`、整型 ↔ 浮点） |
| `7` | `ComptimeIntegerConvert` | 任意精度编译期 `Integer` 与定宽机器整数间的精确转换（越界在编译期报错） |
| `8` | `ComptimeFloatConvert` | 精确十进制编译期 `Float`（`DecimalValue`）与 IEEE 机器浮点间的舍入转换 |

- **`BitSlice` 16-bit 快速路径与 `BitSliceWide`**：常规硬件寄存器与协议位段切片几乎全部满足 `start < 65536 && end < 65536`，走 `0x5E BitSlice` 零 `extra`；超大位向量切片透明回落至 `0x5F BitSliceWide`。

```flurry
-- Newtype 与位段转换在 BodyIr 中全部走 0-extra 紧凑编码（NewtypeConvert / BitSlice）
newtype Milliseconds = u64;

fn to_ms(raw: u64) -> Milliseconds {
    raw.as(Milliseconds)
}
```

#### F. 运行时指针操作（7 个旧变体 — **仅 Runtime 合法，Comptime VM 遇到一律报错**）

| `RawOp` 编号 & 名称 | 对应旧 `nir::ExprKind` | `data: u64` 布局 | `extra: [u32]` 布局 |
|---|---|---|---|
| `0x64 AddressOf` | `AddressOf(e)` | `e: ExprId` | 无 |
| `0x65 ConstAddress` | `ConstAddress { declaration, value }` | `pack2(decl: DeclId, value: ExprId)` | 无 |
| `0x66 StaticAddress` | `StaticAddress(decl)` | `decl: DeclId` | 无 |
| `0x67 ReadPtr` | `ReadPointer(e)` | `e: ExprId` | 无 |
| `0x68 WritePtr` | `WritePointer { pointer, value }` | `pack2(ptr, value)` | 无 |
| `0x69 PtrField` | `PointerField { pointer, declaration, index }` | `pack2(ptr, field_idx)` | 无（`decl` 由 pointee 类型 O(1) 校验） |
| `0x6A PtrAnonField` | `PointerAnonymousField { pointer, name, index }` | `pack2(ptr, field_idx)` | 无 |

**F 组阶段隔离红线**：
- 连续编码区间 `0x64..=0x6A`（连同 E 组中的 `0x63 BitWritePtr`）构成严格的**运行时指针边界**。在 Flurry 语言中，指针投影 `p.f`（当 `p: *S` 且 `S.f: T` 时 `p.f` 直接产出 `*T`）与 `.ref` 取址仅存在于 runtime 阶段；`comptime` 阶段**完全没有指针类型与指针操作**（`comptime` 方法的 `self` 走 `ComptimeSlots` 值引用语义）。
- 将全部指针操作码集中排布在连续数值段上，使阶段检查器与 `ComptimeBc` 降码器可以用单条范围比较检测非法阶段渗漏，并在 Tier 0/1/2 中统一发出确定性的 `VmError::PhaseMismatch`（`comptime has no pointers`）。
- 注意 `0x65 ConstAddress` 用于在 runtime 中取得只读常量的静态地址（例如默认全局分配器 `std.mem.DefaultAllocator.default` 指向私有静态只读常量的 `*SystemAllocator` 句柄），在 `ComptimeVm` 中不构成裸指针解引用，而是通过 `RuntimeId` / 符号常量身份在类型层比较 `Id<allocator>`。

#### G. 类型构造、范式应用与阶段内联（13 个旧变体 — **绝不对 `Tuple`/`meta.List` 特判**）

| `RawOp` 编号 & 名称 | 对应旧 `nir::ExprKind` | `data: u64` 布局 | `extra: [u32]` 布局 |
|---|---|---|---|
| `0x6B TypeUnary` | `OptionalType`, `PointerType`, `BitVecType` (3 变体) | `pack_sub(TypeUnaryOp as u8, operand)` | 无 |
| `0x6C TraitObjectType` | `TraitObjectType { interface, arguments }` | `pack2(iface: DeclId, extra_idx)` | `[len, arg_0..]` |
| `0x6D ClosureType` | `ClosureType { environment, signature }` | `pack2(sig: ExprId, extra_idx)` | `[env_len, env_0..]` |
| `0x6E FunctionType` | `FunctionType { comptime, comptime_parameters, parameters }` | `pack_flags24(comptime as u8, params_len, extra_idx)` | `[comptime_param_bitset_words..., param_expr_0..]` |
| `0x6F FunctionResultType` | `FunctionResultType { signature, result }` | `pack2(sig, result)` | 无 |
| `0x70 NominalType` | `NominalType { declaration, preparations, bindings, order, arguments }` | `pack2(decl: DeclId, extra_idx)` | `[flags, prep_len, bind_len, ord_len, args_len, PrepEnc..., bind_0.., ord_0.., NFArgEnc...]` |
| `0x71 WithTypeInputs` | `WithTypeInputs { projections, preparations, parameters, arguments, body }` | `pack2(body: ExprId, extra_idx)` | `[proj_len, prep_len, params_len, args_len, ProjEnc..., PrepEnc..., param_decl_0.., NFArgEnc...]` |
| `0x72 CheckTypeAlias` | `CheckTypeAlias { declaration, preparations, bindings, order, arguments, body }` | `pack2(decl: DeclId, extra_idx)` | `[body_opt, flags, prep_len, bind_len, ord_len, args_len, PrepEnc..., bind_0.., ord_0.., NFArgEnc...]` |
| `0x73 NormalFormType` | `NormalFormType { head, arguments, plan }` | `pack2(head: DeclId, extra_idx)` | `[has_plan, args_len, NFArgEnc..., Option<NFPlanEnc>]` |
| `0x74 ApplyNormalForm` | `ApplyNormalForm { callee, input_ids, arguments, plan }` | `pack2(callee: ExprId, extra_idx)` | `[has_plan, inputs_len, args_len, input_decl_0.., NFArgEnc..., Option<NFPlanEnc>]` |
| `0x75 TypeEqual` | `TypeEqual(l, r)` | `pack2(l, r)` | 无 |

> `NFArgEnc`（`NormalFormArgument` 全部 8 个变体平铺于 `extra`）：
> - `0 => [0, expr_id]` (`Value`)
> - `1 => [1, expr_id]` (`ListSpread`)
> - `2 => [2, span_start, span_end, lit_tag, lit_payload]` (`Literal(ContextualLiteral)`: `Null/Unit/Symbol(SymId)/Integer(neg,SymId)/Float(neg,SymId)`)
> - `3 => [3, span_start, span_end, len, child_offsets...]` (`List`)
> - `4 => [4, span_start, span_end, len, child_offsets...]` (`Tuple`)
> - `5 => [5, span_start, span_end, cond_expr, then_off, else_off]` (`If`)
> - `6 => [6, span_start, span_end, stmts_len, stmt_0.., opt_tail_off]` (`Block`)
> - `7 => [7, span_start, span_end, val_expr, arms_len, (pat_id, guard_opt, body_off)...]` (`Match`)

**G 组核心语义红线（通用范式机制，零特判）**：
- **范式头永不展开**：`0x73 NormalFormType` 与 `0x74 ApplyNormalForm` 构造的类型值永远保留透明的范式头身份（Normal-Form Head）。即使函数体是恒等返回，类型相等比较（`0x75 TypeEqual`）也绝不展开函数体：

```flurry
-- 范式头定义：Identity<T> 与 T 保持不同类型身份
pure comptime fn Identity<T: Type> -> Type = T;

-- 编译期校验：Identity<u32> 保留 Identity 范式头，不因函数体返回 T 而等于 u32
comptime fn verify_nf_head() -> bool {
    -- NormalFormType(Identity, [u32]) 与 TypeValue(u32) 在 TypeEqual 下为 false
    Identity<u32> == u32
}
```

- **绝不对 `Tuple` 或 `meta.List<Type>` 设立专用操作码或专用 NF 参数类别**：`Tuple` 通过 `builtin` 的集中具名绑定 `pub const Tuple: pure comptime fn<...Es: meta.List<Type>> -> Type = .Tuple'builtin;` 暴露；在 `BodyIr` 中，`Tuple<i32, bool>` 或 `Tuple<.Es = Es>` 完全经由通用的 `0x73 NormalFormType` + `NFArgEnc` 编码，与任何用户定义的变参范式头遵循完全一致的参数收集、展开、求值、替换与身份比较规则。
- **`NFArgEnc` 相对偏移平铺**：`List`、`Tuple`、`If`、`Block`、`Match` 等嵌套上下文实参全部平铺在同一个 `BodyIr.extra` 数组中，通过 `child_offsets` / `then_off` / `else_off` / `body_off` 引用同池内的 `extra` 索引，消除递归 `Box<NormalFormArgument>` 堆分配。

#### H. 反射、诊断、编译期构造与列表/对象/文本操作（46 个旧变体）

| `RawOp` 编号 & 名称 | 对应旧 `nir::ExprKind` | `data: u64` 布局 | `extra: [u32]` 布局 |
|---|---|---|---|
| `0x76 ReflectUnary` | 全部 26 个 1-operand 反射/元查询：`ListLength`, `TupleLen`, `TupleElem`, `BoundedStackBytes`, `NewtypeRepresentation`, `DefinitionAttributes`, `StructFieldTypes`, `StructFieldNames`, `RecordFieldTypes`, `RecordFieldNames`, `ReflectCallable`, `TypeId`, `TypeName`, `EnumVariantIndex`, `StructFieldSpans`, `StructFieldAttributes`, `RecordFieldSpans`, `DeclarationSpan`, `EnumVariantSpans`, `EnumVariantAttributes`, `EnumVariantFieldSpans`, `ComptimeEnumVariantIndex`, `ComptimeEnumVariantFieldValues`, `TypeNotSized`, `SymbolName`, `EnumName` | `pack_sub(ReflectUnaryOp as u8, operand: ExprId)` | 无 |
| `0x77 ImplicitQuery` | `ImplicitQuery { kind, operand }` | `pack_sub(kind as u8, operand)` | 无 |
| `0x78 EnumStructure` | `EnumStructure { subject, query }` | `pack_sub(query_u8, subject)` | 无 |
| `0x79 TypeKind` | `TypeKind { kind, operand }` | `pack_sub(kind as u8, operand)` | 无 |
| `0x7A TypeQualified` | `TypeQualified { qualifier, operand }` | `pack_sub(qualifier as u8, operand)` | 无 |
| `0x7B TypeLayout` | `TypeLayout { query, operand }` | `pack_sub(query as u8, operand)` | 无 |
| `0x7C ObjectEdit` | `ObjectEdit { subject, operation }` | `pack_sub(operation as u8, subject)` | 无 |
| `0x7D ObjectQuery` | `ObjectQuery { subject, query }` | `pack_sub(query as u8, subject)` | 无 |
| `0x7E TextQuery` | `TextQuery { subject, query }` | `pack_sub(query as u8, subject)` | 无 |
| `0x7F TypeListIndex` | `TypeListIndex(list, idx)` | `pack2(list, idx)` | 无 |
| `0x80 ListConcat` | `ListConcat(l, r)` | `pack2(l, r)` | 无 |
| `0x82 TypeHasField` | `TypeHasField { subject, field }` | `pack2(subject, field)` | 无 |
| `0x83 TypeFieldType` | `TypeFieldType { subject, field }` | `pack2(subject, field)` | 无 |
| `0x84 StructFieldType` | `StructFieldType { subject, field }` | `pack2(subject, field)` | 无 |
| `0x85 FieldPtr` | `FieldPtr { pointer, field }` | `pack2(pointer, field)` | 无 |
| `0x86 FieldValue` | `FieldValue { value, field }` | `pack2(value, field)` | 无 |
| `0x87 ConstructStruct` | `ConstructStruct { fields }` | `fields: ExprId` | 无 |
| `0x88 ConstructEnum` | `ConstructEnum { variant, fields }` | `pack2(variant, fields)` | 无 |
| `0x89 VariantFieldType` | `VariantFieldType { subject, variant, field }` | `pack2(subject, extra_idx)` | `[variant, field]` |
| `0x8A ComptimeFieldEntry` | `ComptimeFieldEntry { value, field, ty }` | `pack2(value, extra_idx)` | `[field, ty]` |
| `0x8B EnumVariantFieldPtr` | `EnumVariantFieldPtr { pointer, variant, field }` | `pack2(pointer, extra_idx)` | `[variant, field]` |
| `0x8C CompileError` | `CompileError(msg)` | `msg: ExprId` | 无 |
| `0x8D EmitDiagnostic` | `EmitDiagnostic(pkt)` | `pkt: ExprId` | 无 |
| `0x8E BuildNominal` | `BuildStruct(p)`, `BuildNewtype(p)`, `BuildEnum(p)` (3 变体) | `pack_sub(kind: u8, packet: ExprId)` (`0=Struct,1=Newtype,2=Enum`) | 无 |
| `0x8F PublishLocalDef` | `PublishLocalDef { template, captures }` | `pack2(template: DeclId, extra_idx)` | `[len, (local_idx, expr_id)...]` |

**H 组分组策略与依赖副作用属性**：
- **极致的 1-operand 压缩**：旧 `ExprKind` 中 26 个单目反射变体与 `ImplicitQuery` / `EnumStructure` / `TypeKind` / `TypeQualified` / `TypeLayout` / `ObjectEdit` / `ObjectQuery` / `TextQuery` 共计几十个冷门分支被收拢到 `0x76..=0x7E` 仅 9 个主操作码，全部 `0 extra` 词，大幅缩减主分发跳转表尺寸。
- **注意编码槽 `0x81` 预留**：编码表刻意保留 `0x81` 为未来列表切片/拼接扩展位，确保表项索引与实现常量严格对齐。
- **纯度与记忆化交互**：
  - `0x76 ReflectUnary`、`0x78..=0x7B`（结构/类型/布局查询）属于只读语义查询，经由 `pt.ensure_*()` 自动登记精确 `DepGraph` 边，允许参与 `pure comptime fn` 记忆化（其中 `0x7B TypeLayout` 会把当前求值标记为 target-sensitive，写入非零 `target_tag`）；
  - `0x77 ImplicitQuery`（读取调用点源码位置/文件）、`0x8D EmitDiagnostic`、`0x8E BuildNominal` 与 `0x8F PublishLocalDef` 一旦执行即立刻将 `ComptimeVm::allow_memoize = false`，确保副作用与调用点上下文不会被错误缓存跳过。
- **反射字段指针操作（`0x85 FieldPtr` / `0x8B EnumVariantFieldPtr`）**：这两项是编译期反射元编程构造**运行时**泛型字段指针投影的 IR 节点（在实例化阶段经由 `field` 编译期常量降为具体运行时 `PtrField` 偏移）；在纯 `ComptimeVm` 直接求值指针值时同样遵守无 comptime 指针边界。

**`0x76 ReflectUnary` 全部 26 项子操作码（`sub: u8`）查询与返回值契约表**：

| `sub` 范围 | `ReflectUnaryOp` 成员 | 触发的 `PerThread` 查询 / `DepGraph` 边 | 目标敏感 | `ComptimeVal` 返回编码 |
|---|---|---|---|---|
| `0..=2` | `ListLength`, `TupleLen`, `TupleElem` | 纯结构读取（无需额外 `ensure_*`） | 否 | `IMM_USIZE_SMALL` / `IMM_TERM_ID` |
| `3` | `BoundedStackBytes` | `pt.ensure_fn_verify(target)` → `FnSummary` | 是 | `IMM_USIZE_SMALL`（或 `BoxedUsize`） |
| `4` | `NewtypeRepresentation` | `pt.ensure_nominal_header(decl)` → `NominalHeader` | 否 | `IMM_TERM_ID`（底层类型） |
| `5` | `DefinitionAttributes` | `pt.ensure_decl_attrs(decl)` → `DeclAttrs` | 否 | `ArenaObj::List`（边界冻结为 `TermId`） |
| `6..=9` | `StructFieldTypes`, `StructFieldNames`, `RecordFieldTypes`, `RecordFieldNames` | `pt.ensure_nominal_header(decl)` → `NominalHeader` | 否 | `ArenaObj::List`（`IMM_TERM_ID` / `SymId`） |
| `10` | `ReflectCallable` | `pt.ensure_decl_sig(decl)` → `DeclSig` | 否 | `ArenaObj::Struct`（调用签名描述） |
| `11..=12` | `TypeId`, `TypeName` | `SemanticPool` 规范标识 / `NominalHeader` | 否 | `IMM_U64_SMALL` / `ArenaObj::Str` |
| `13` | `EnumVariantIndex` | `pt.ensure_nominal_header(decl)` → `NominalHeader` | 否 | `IMM_USIZE_SMALL` |
| `14..=20` | `StructFieldSpans`, `StructFieldAttributes`, `RecordFieldSpans`, `DeclarationSpan`, `EnumVariantSpans`, `EnumVariantAttributes`, `EnumVariantFieldSpans` | `ensure_decl_attrs` / 冷表 `Fcu.decl_spans`（仅求值时按需触页） | 否 | `ArenaObj::List` / `ArenaObj::Struct` |
| `21..=22` | `ComptimeEnumVariantIndex`, `ComptimeEnumVariantFieldValues` | 当前值直接解包 + `NominalHeader` | 否 | `IMM_USIZE_SMALL` / `ArenaObj::List` |
| `23` | `TypeNotSized` | `pt.ensure_nominal_header(decl)`（检查 unsized 属性） | 否 | `IMM_BOOL` |
| `24..=25` | `SymbolName`, `EnumName` | `SemanticPool` 符号表 / `NominalHeader` | 否 | `ArenaObj::Str`（`IMM_TERM_ID` 若静态已驻留） |

#### I. 验证谓词、规格层内存视图/效应与 CMTT Splice 边界（14 个旧变体 + 2 个新增 CMTT 一等边界）

| `RawOp` 编号 & 名称 | 对应旧 `nir::ExprKind` | `data: u64` 布局 | `extra: [u32]` 布局 |
|---|---|---|---|
| `0x90 Predicate` | `RequirePredicate`, `EnsurePredicate`, `CheckPredicate` (3 变体) | `pack_sub((pred_kind << 3) \| opt_role, cond_expr)`（直接携带 `PredicateRole`，淘汰全局 `BTreeMap<SourceRange, PredicateRole>`！） | 无 |
| `0x91 MemSpecNullary` | `MemoryViewRoot(root)`, `MemoryViewEmpty` (2 变体) | `pack_sub(is_empty: u8, root_kind as u8)` | 无 |
| `0x92 MemSpecUnary` | `MemoryCellView`, `MemoryStrView`, `MemoryAddrPtr` (3 变体) | `pack_sub(sub: u8, operand: ExprId)` | 无 |
| `0x93 MemRefCellView` | `MemoryRefCellView { target, range }` | `pack2(target, range_opt)` | 无 |
| `0x94 MemViewUnion` | `MemoryViewUnion(views)` | `pack2(len, extra_idx)` | `[view_0..]` |
| `0x95 MemEffectAtomic` | `MemoryEffectAtomic { kind, view, target }` | `pack_sub(kind as u8, extra_idx)` | `[view_opt, target_opt]` |
| `0x96 MemEffectJoin` | `MemoryEffectJoin(l, r)` | `pack2(l, r)` | 无 |
| `0x97 MemSeparated` | `MemorySeparated(l, r)` | `pack2(l, r)` | 无 |
| `0x98 AssertReachability` | `AssertReachability { value, targets }` | `pack2(value, extra_idx)` | `[len, target_0..]` |
| `0x99 QuoteExpr` | *(CMTT 一等表示，取代散落 `code_values`)* | `pack2(fragment_idx: u32, extra_idx)` | `[ports_len, (port_sym, default_opt_local)...]` |
| `0x9A SpliceExpr` | *(CMTT 模板展开边界；展开后在运行时 `BodyIr` 中为 0)* | `pack2(code_expr: ExprId, extra_idx)` | `[ports_len, (port_sym, actual_local)...]` |

> **完备性校验**：`18 + 8 + 19 + 18 + 36 + 7 + 13 + 46 + 14` = 全部 **166** 个旧 `ExprKind` 变体（注：部分旧变体因 0-extra 快速路径拆分如 `AssignLocal/AssignPlace`、`Call/CallSimple`、`VariantUnit/Variant`、`BitSlice/BitSliceWide`、`Lit*`，共占用 `0x00..=0x9A` = **155** 个连续编码槽中的紧凑集——实际精确去重后主表仅 **~110 个主分支**，剩余 ~145 个 `u8` 槽位预留）。

**I 组规格与 CMTT 阶段消除不变量**：
- **`0x90..=0x98` 仅在 `HAS_SPEC_OPS` 函数中存在**：普通 `safe` / `unsafe` 函数若未书写 `spec` 谓词或内存视图合约，其 `BodyIrHeader.flags` 中 `HAS_SPEC_OPS == 0`，下游验证与代码生成阶段可整块跳过规格扫描。在进入最终机器码降码（`Iir`）时，`0x90..=0x98` 节点在验证通过后直接擦除，不产生任何运行时指令开销；同时 `0x90 Predicate` 将 `PredicateRole` 直接内联在 `sub` 低 3 位中，彻底消灭旧架构的整包 `BTreeMap<SourceRange, PredicateRole>`。
- **`0x99 QuoteExpr` 与 `0x9A SpliceExpr` 的严格阶段不变量**：`QuoteExpr` 仅引用当前 `BodyIr.quote_fragments[fragment_idx]`，在 `ComptimeVm` 求值时产出 `IMM_CODE` 句柄；当 `SpliceExpr` 在 `UnitElab` 展开合并完成后，目标运行时 `BodyIr` 中 `Op::SpliceExpr` 的计数**严格为 0**。若 `FnVerify` 或 `Iir` 降码遇到残留的 `SpliceExpr`，视为前端展开不变量违背（ICE）。

**`0x90..=0x98` 验证谓词与内存视图编码示例**：

```flurry
-- 携带前置/后置与内存分离规格的示例：所有规格节点同池编码于 0x90..=0x98，Iir 阶段零开销擦除
fn copy_u32(src: *u32, dst: *u32)
where
    requires src != dst,
{
    dst.* = src.*;
}
```

在冻结的 `BodyIr` 中，该函数的编码满足如下分层结构：
- `BodyIrHeader.flags` 置位 `HAS_SPEC_OPS`；
- `requires` 子句编译为 `0x90 Predicate(RequirePredicate | PreconditionRole, ne_expr)`，其根 `ExprId` 登记于 `BodyContracts.preconditions`，`FnVerify` 按此验证调用点与分离条件；
- 主体语句 `dst.* = src.*;` 仅占 3 个热节点：`0x67 ReadPtr(Local(%0))` → `0x68 WritePtr(Local(%1), e_read)`；
- `Iir` 流式降码仅从 `BodyIr.root` 出发，跳过 `BodyContracts` 中的 `0x90..=0x98` 节点，最终机器码不含任何规格检查残留。

---

### 5. 全部 20 个 `Pattern` 变体完整无损编码表（`PatternStore`）

| `RawPatOp` | 对应旧 `nir::Pattern` | `pat_data: u64` 布局 | `pat_extra: [u32]` 布局 |
|---|---|---|---|
| `0x00 Wild` | `Wild` | `0` | 无 |
| `0x01 Unit` | `Unit` | `0` | 无 |
| `0x02 OptionalAbsent` | `OptionalAbsent` | `0` | 无 |
| `0x03 OptionalPresent` | `OptionalPresent(inner)` | `inner: PatId` | 无 |
| `0x04 Binding` | `Binding { binding, inner }` | `pack2(local: LocalIdx, inner: PatId)` | 无 |
| `0x05 Observe` | `Observe { binding, inner }` | `pack2(local: LocalIdx, inner: PatId)` | 无 |
| `0x06 ErrorResult` | `ErrorResult { label, inner }` | `pack2(inner: PatId, opt_label: TermId)`（`TermId::NONE` = 成功分支） | 无 |
| `0x07 LitInline` | `Literal(Bool \| Char \| F16 \| Bf16 \| F32 \| I32 \| U32)` | `pack_sub(lit_tag, val32)` | 无 |
| `0x08 LitTerm` | `Literal(其余所有宽度/字符串/符号/BitVec/大数/Desc)` | `TermId.0 as u64` | 无 |
| `0x09 LitPending` | `Literal(PendingInteger \| PendingFloat)` | `pack_sub((is_float << 1) \| neg, SymId.0)` | 无 |
| `0x0A VariantUnit` | `Variant { declaration, index, fields: [] }` | `pack2(decl: DeclId, index: u32)` | 无 |
| `0x0B Variant` | `Variant { declaration, index, fields }` | `pack2(decl: DeclId, extra_idx)` | `[index, len, field_pat_0..]` |
| `0x0C Record` | `Record { declaration, fields }` | `pack2(decl: DeclId, extra_idx)` | `[len, field_pat_0..]` |
| `0x0D AnonRecord` | `AnonymousRecord { names, fields }` | `pack2(len, extra_idx)` | `[(sym_id, field_pat)...]` |
| `0x0E Tuple` | `Tuple(fields)` | `pack2(len, extra_idx)` | `[field_pat_0..]` |
| `0x0F TypeTuple` | `TypeTuple(fields)` | `pack2(len, extra_idx)` | `[field_pat_0..]` |
| `0x10 NominalType` | `NominalType { declaration, fields }` | `pack2(decl: DeclId, extra_idx)` | `[len, field_pat_0..]` |
| `0x11 NormalForm` | `NormalForm { head, arguments }` | `pack2(head: DeclId, extra_idx)` | `[len, arg_pat_0..]` |
| `0x12 Or` | `Or(patterns)` | `pack2(len, extra_idx)` | `[pat_0..]` |
| `0x13 Guard` | `Guard { pattern, condition }` | `pack2(pattern: PatId, cond: ExprId)` | 无 |
| `0x14 Then` | `Then { first, value, next }` | `pack2(first: PatId, extra_idx)` | `[value: ExprId, next: PatId]` |
| `0x15 Remap` | `Remap { pattern, bindings }` | `pack2(pattern: PatId, extra_idx)` | `[len, (from_local, to_local)...]` |
| `0x16 CodeEvidence` | `CodeEvidence { outputs }` | `pack2(len, extra_idx)` | `[(local, ty_core, ty_env)...]` |

#### `PatternStore` 语义细则与边界说明

1. **`Binding` vs `Observe`（移动语义与不消耗观察）**：
   Flurry 默认遵循仿射资源 `Once` 移动语义。`0x04 Binding` 将匹配到的子值移动到 `local`（并递归检查 `inner`，若仅绑定变量则 `inner == PatId::NONE` 或 `Wild`）；`0x05 Observe` 在不移动/不消耗宿主值的前提下建立只读观察视图（同时在 `LocalMeta.flags` 中置 `PATTERN_OBSERVE`），供 `FnVerify` 校验观察生命周期不超过被匹配值。
2. **`ErrorResult` 的统一标签协议**：
   匹配错误限定值 `!R T`（例如 `expr! { error ReadErr.Missing => ..., ok => ... }` 或 `when` 分支）时，`0x06 ErrorResult` 以 `opt_label == TermId::NONE` 表示成功分支，以具体错误类型 `TermId`（如 `ReadErr`）表示对应的错误行成员分支，内部子模式 `inner` 匹配具体的变体或绑定变量。
3. **`Or` 与 `Remap` 的绑定对齐**：
   源语言模式析取使用关键字 `or`（如 `a or b`），编码为 `0x12 Or`。当不同析取分支内部局部绑定次序或重用槽位不一致时，elaboration 在对应子模式外层包裹 `0x15 Remap`，显式将各分支产出的 `from_local` 对齐到统一的目标 `to_local`，使下游 `ComptimeBc` 和 `Iir` 降码无需再做名称比对。
4. **`Then` 与 `Guard` 的跨池引用**：
   `0x13 Guard` 的 `cond: ExprId` 与 `0x14 Then` 的 `value: ExprId` 直接引用同一个 `BodyIr` 的表达式池，实现零额外子 IR 结构；`Then` 表达顺序链式模式精化（先匹配 `first`，求值依赖 `first` 绑定的 `value`，再对 `value` 匹配 `next`）。
5. **`TypeTuple` / `NominalType` / `NormalForm` 类型模式**：
   支撑 Flurry 在 `comptime` 中直接对 `Type` 值进行结构解构（例如 `when T { Identity<U> => ..., ... }`），其中 `0x11 NormalForm` 按范式头 `DeclId` 精确匹配而不展开函数体。
6. **`CodeEvidence` 展开后消除**：
   `0x16 CodeEvidence` 仅用于 CMTT `PatternGenerator` 模板导出绑定；经 `UnitElab` 展开汇入调用方 `BodyIr` 后，`PatternStore` 中不再残留任何 `CodeEvidence` 节点。

---

### 6. Lisp 风格 S-Expression `Display` 契约（`AGENTS.md` §5）

严格遵守 `AGENTS.md` 每层 IR 同步实现 Lisp 风格 S-expression dump 的铁律：

```rust
/// 携带 Fcu 只读视图的格式化适配器；BodyIr 自身不持有字符串或全局表指针。
pub struct BodyIrDisplay<'a> {
    pub body: &'a BodyIr,
    pub fcu: &'a Fcu,
}

impl fmt::Display for BodyIrDisplay<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // 输出确定性平衡括号 S-expression：
        // (body-ir (decl <pkg>.<path>) (phase runtime) (safety safe) (boundary public)
        //   (locals (local 0 "x" i32) ...)
        //   (env-params ...)
        //   (contracts ...)
        //   (root (block (let %1 (int-add %0 1i32)) %1)))
        ...
    }
}
```
- 所有字符串与符号使用统一转义辅助（双引号 + `\"` / `\\` / `\n` / `\r` / `\t` / `\xNN`）；
- 遍历顺序严格按密集索引升序（`0..locals.len()`、`0..extra_len`），跨线程与冷/热运行字节级确定。

#### 完整 Flurry → `BodyIr` S-Expression 端到端示例

考虑如下携带运行时依赖分配器与条件错误行的 Flurry 函数片段：

```flurry
-- 分配型辅助函数：默认全局分配器路径自动消去 AllocErr
fn alloc_pair(
    a: u32,
    b: u32,
) -> !std.mem.DecideAllocErr(allocator) Tuple<u32, u32>
where
    .A: Type = std.mem.DefaultAllocator,
    requires A :- std.mem.Allocator,
    quote .allocator: lift *A = std.mem.DefaultAllocator.default,
{
    let sum = a + b;
    (a, sum)
}
```

其冻结后的 `BodyIrDisplay` 规范输出如下（括号严格平衡、路径全部点分隔、局部变量按 `%0, %1, ...` 升序）：

```lisp
(body-ir
  (decl app.alloc_pair)
  (phase runtime)
  (safety safe)
  (boundary private)
  (flags has-runtime-envs)
  (locals
    (local %0 "a" u32 (flags param))
    (local %1 "b" u32 (flags param))
    (local %2 "allocator" (* A) (flags env-param))
    (local %3 "sum" u32 (flags no-rebind)))
  (env-params
    (env-param (decl app.alloc_pair.allocator) (hole 0) (local %2) (ty (* A))))
  (contracts)
  (root
    (block
      (let %3 (int-add (local %0) (local %1)))
      (error-convert success
        (tuple (local %0) (local %3))))))
```

**确定性黄金测试契约**：在回归测试与并发一致性验证中，对同一输入工程分别运行 `threads=1` 与 `threads=N`，收集所有可达 `AnalUnit` 的 `BodyIrDisplay` 文本并按确定性 `DeclId` 排序比对，结果必须达到 **100% 逐字节一致**。任何试图将 `HashMap` 迭代顺序、内存地址、或全局原子计数器泄漏到 `BodyIrDisplay` 中的改动均会被该门禁立即拦截。

#### 物理 SoA 数组实景对照（同一函数在内存中的精确字节布局）

为了让实现者直观核对 `BodyIr` 的扁平存储密度，下面给出一个含循环、原生可选 `?u32` 与错误返回 `!FindErr u32` 的真实 Flurry 函数，并逐下标展开其冻结后的热/冷数组内容：

```flurry
enum FindErr { NotFound, }

fn first_even(xs: Array<?u32, 4>) -> !FindErr u32 {
    var i: usize = 0;
    while i < 4 {
        xs[i] match {
            null => {},
            v? => {
                if (v % 2) == 0 {
                    return v;
                }
            },
        }
        i = i + 1;
    }
    error FindErr.NotFound
}
```

该函数不含运行时依赖参数，因此 `header.flags` 未置 `HAS_RUNTIME_ENVS`，`tys.envs` 为空（0 B），热区单节点仅占 **13 B 固定 + `extra` 均摊**：

```text
locals (4 x 16 B = 64 B):
  %0: "xs"   ty=Array<?u32, 4> flags=PARAM | NO_REBIND    depth=0
  %1: "i"    ty=usize          flags=MUTABLE              depth=1
  %2: "$L0"  ty=()             flags=LOOP_LABEL           depth=1
  %3: "v"    ty=u32            flags=NO_REBIND            depth=3

patterns (PatternStore, 4 节点 x 9 B = 36 B, pat_extra = 0 B):
  p0: RawPatOp=0x02 (OptionalAbsent)   pat_data=0
  p1: RawPatOp=0x03 (OptionalPresent)  pat_data=p2
  p2: RawPatOp=0x01 (Binding %3)       pat_data=p3
  p3: RawPatOp=0x00 (Wild)             pat_data=0

HOT ARRAYS (节选核心节点，每行 1B ops + 8B data + 4B ty_core):
  id  | ops             | data (u64)                       | ty_core      | extra 切片
  ----+-----------------+----------------------------------+--------------+---------------------------
  e0  | 0x08 LitU64     | 0                                | usize        | (无)
  e1  | 0x1C Let        | pack2(%1, e0)                    | ()           | (无)
  e2  | 0x0D Local      | %1                               | usize        | (无)
  e3  | 0x08 LitU64     | 4                                | usize        | (无)
  e4  | 0x47 IntLt      | pack2(e2, e3)                    | bool         | (无)
  e5  | 0x0D Local      | %0                               | Array<?u32, 4> | (无)
  e6  | 0x0D Local      | %1                               | usize        | (无)
  e7  | 0x29 CallSimple | pack2(fn_index, extra#0)         | ?u32         | [2, e5, e6]
  e8  | 0x00 Unit       | 0                                | ()           | (无)
  e9  | 0x0D Local      | %3                               | u32          | (无)
  e10 | 0x08 LitU64     | 2                                | u32          | (无)
  e11 | 0x44 IntRem     | pack2(e9, e10)                   | u32          | (无)
  e12 | 0x08 LitU64     | 0                                | u32          | (无)
  e13 | 0x45 IntEq      | pack2(e11, e12)                  | bool         | (无)
  e14 | 0x0D Local      | %3                               | u32          | (无)
  e15 | 0x14 ErrorConv  | pack_sub(Success=0, e14)         | !FindErr u32 | (无)
  e16 | 0x25 Return     | e15                              | !            | (无)
  e17 | 0x20 If         | pack2(e13, extra#3)              | ()           | [e16, NONE]
  e18 | 0x21 Match      | pack2(e7, extra#5)               | ()           | [plan#0, 2, p0,NONE,e8, p1,NONE,e17]
  e19 | 0x0D Local      | %1                               | usize        | (无)
  e20 | 0x08 LitU64     | 1                                | usize        | (无)
  e21 | 0x40 IntAdd     | pack2(e19, e20)                  | usize        | (无)
  e22 | 0x1E AssignLocal| pack2(%1, e21)                   | ()           | (无)
  e23 | 0x1A Block      | pack2(NONE, extra#13)            | ()           | [2, e18, e22]
  e24 | 0x23 Break      | %2                               | !            | (无)
  e25 | 0x20 If         | pack2(e4, extra#16)              | ()           | [e23, e24]
  e26 | 0x22 Loop       | pack2(%2, e25)                   | ()           | (无)
  e27 | 0x33 VariantUnit| pack2(FindErr, 0)                | FindErr      | (无)
  e28 | 0x14 ErrorConv  | pack_sub(Failure=1, e27)         | !FindErr u32 | (无)
  e29 | 0x1A Block      | pack2(e28, extra#18)             | !FindErr u32 | [2, e1, e26]  <-- root

COLD SIDE TABLE (独立段，正常 FnVerify / Iir 降码 0 次触页):
  spans[0..30]: 30 x 8 B = 240 B（相对 first_even 起始字节偏移）
  pat_spans[0..2]: 2 x 8 B = 16 B
  expansions: [] (0 B)
```

**实测字节核算**：上述完整函数体共 30 个节点，热数组总计 `30 × 13 B + 21 × 4 B (extra) = 474 字节`（**`15.8 B/node`**！），全部可装入不足 8 条 L1d 缓存行；相比旧 `nir::Expr` 同等函数体约 `9.1 KB` 的离散堆树，热区内存缩小 **19.2 倍**且堆分配次数从 >60 次降至 4 次连续 `Vec` 整块分配。

---

### 7. 精确每节点字节预算与流式释放生命周期

#### 7.1 单节点内存对比（实测推演）

| 存储项 | 旧 `nir::Expr`（递归堆树） | 新 `BodyIr`（标准 `TypeRef` 列） | 新 `BodyIr`（空 `ty_envs` 省略，>95% 函数） |
|---|---:|---:|---:|
| 指令标签 + 定长载荷 | `~104 B`（`ExprKind` 枚举最大变体 + 对齐填充） | `1 B` (`RawOp`) + `8 B` (`data`) = **`9 B`** | **`9 B`** |
| 节点类型 | `56 B` (`Term`) + 均摊堆树 `~45 B` | `8 B` (`TypeRef`) | **`4 B`** (`TermId`) |
| 变长操作数 (`extra`) | `Box`/`Vec` 头 `24 B` + 堆块均摊 `~48 B` | 均摊 `1.25 × u32` = **`5 B`** | **`5 B`** |
| 分配器元数据 + 碎片 | 均摊 `~24 B`（glibc `malloc` chunk 16B 对齐） | `~0.1 B`（单次整块 `Vec` 分配） | `~0.1 B` |
| **热工作集小计 / 节点** | **`~301 B/node`** | **`~22.1 B/node`**（**-13.6x**） | **`~18.1 B/node`**（**-16.6x**） |
| 冷 `SourceRange` 侧表 | 内联 `8 B`（污染热缓存行） | 独立冷数组 `8 B/node`（热路径 0 缓存行占用） | 独立冷数组 `8 B/node` |
| **冷+热总计 / 节点** | **`~309 B/node`** | **`~30.1 B/node`**（**-10.3x**） | **`~26.1 B/node`**（**-11.8x**） |

以 `complex/flurry`（含 sysroot + `json_kit` + `simd` + 应用，全程序估算约 **120 万**个表达式节点）计：
- 旧全程序驻留 `nir::Package`（叠加多份克隆与未释放临时树）：单份全树 ~370 MB，19 次克隆 + 24,228 个迷你包叠加后轻松突破 **8.06 GB RSS**；
- 新 `BodyIr`：即便全程序 120 万节点同时驻留也仅 `~31 MB`（热 `~22 MB` + 冷 `~9.6 MB`），而实际上**绝大多数 `BodyIr` 根本不会同时驻留内存**！

进一步检验 `extra` 均摊因子 `1.25 × u32 = 5 B/node` 的来源：
- 在真实 Flurry 函数的 AST/IR 节点分布中，约 **68–75%** 的节点属于零 `extra` 节点（`Local`、`Lit*`、`Function`、`TypeValue`、`Let`、`AssignLocal`、`Field`、`Int*`、`Float*`、`Scalar*`、`UnaryConv`、`Return`、`Discard`、`VariantUnit` 等）；
- 约 **20–25%** 的节点消耗 `2–4` 个 `u32`（`If` 占 2 词、`CallSimple` 平均 2–3 实参占 3–4 词、`Block` 占 `1 + stmts` 词）；
- 不足 **5%** 的复杂节点（`Match`、`Call`、`EffectHandle`、`Closure`、`NominalType`）消耗 `6–16` 个 `u32`；
- 加权平均下来每个表达式节点消耗约 `1.1–1.3` 个 `u32`（取保守预算 `1.25 × 4 B = 5 B`），整体热区稳定落在 **`18.1 B/node`（无运行时环境）**至 **`22.1 B/node`（含运行时环境）**区间。

#### 7.2 流式生命周期（`luna check` vs `luna build` / `luna test`）

1. **`luna check` 模式 — 零常驻 `BodyIr`**：
   ```text
   UnitElab::elaborate_fn_body(unit)
       │  (线程局部 BumpArena 构造 BodyIr)
       ▼
   FnVerify::verify_body(&fcu, &mut pt, &body_ir)
       │  (就地读取 callee 的 FnVerificationSummary，单遍完成 moves/copy/cleanup/purity/effects)
       ▼
   Fcu::publish_fn_summary(unit, FnVerificationSummary)  // ~64–128 B 极简证书
       │
       ▼
   drop(body_ir)  // 立即归还内存！仅 comptime fn / quote template 按需保留至 Fcu 缓存
   ```
   - 峰值同时存活的 `BodyIr` 数量 = 活跃工作线程数 `T`（例如 16 核 × ~20 KB 平均函数体 = **< 500 KB**！），彻底把 `BodyIr` 从常驻 RSS 中抹除。
   - **例外保留集极其狭窄**：仅有在后续 elaboration 中仍可能被 `ComptimeVm` 或 CMTT 调用的 `comptime fn` 体、`quote` 模板体、以及含延迟残余计算需要跨包实例化的开放泛型函数体会被按需保留（或写入 `.flimg` 后在内存压力下驱逐，再次需要时按页懒映射）。常规非泛型运行时函数在发布 `FnVerificationSummary` 后**绝不滞留内存**。

2. **`luna build` / `luna test` 模式 — Zig `air_bytes` 风格有界飞行字节预算**：
   借鉴 Zig `Compilation.zig` 的 `air_bytes` 流量控制机制，在 `Fcu` 上维护原子飞行字节计数器：
   ```rust
   pub struct BodyIrBudget {
       /// 当前尚未被 IIR/LLVM 消费释放的 BodyIr 总字节数。
       in_flight_bytes: AtomicUsize,
       /// 默认上限：64 MiB（可通过 LUNA_BODY_IR_BUDGET_MB 调整）。
       max_bytes: usize,
       notify: Condvar,
       gate: Mutex<()>,
   }
   ```
   - `FnBody` + `FnVerify` 完成后，若该 `AnalUnit` 可达代码生成队列，将 `Arc<BodyIr>` 推入按模块/CGU 分片的 `CodegenQueue` 并累加 `in_flight_bytes += body.heap_bytes()`；
   - 当 `in_flight_bytes >= max_bytes` 时，前端工作线程**优先窃取一个 `CodegenQueue` 任务**（`BodyIr → Iir → LLVM IR`）而非无限阻塞，消费完成后立即 `drop(body_ir)` 并 `in_flight_bytes -= bytes`；
   - 结果：无论工程是 1 万行还是 100 万行，`BodyIr` 在 `luna build` 中的峰值内存被严格锁死在 **`<= 64 MiB`** 内！

**背压无死锁证明与极端单函数边界**：
- **为何“窃取消费优先于阻塞等待”绝不死锁**：若采用纯 `Condvar::wait` 阻塞前端线程，当线程池所有 `T` 个工作线程都在执行前端 elaboration 并同时触及 `in_flight_bytes >= max_bytes` 时，若无独立后台代码生成线程就会陷入全员互等死锁。通过让超额前端线程直接转入 `try_steal_codegen_job()` 主动消化 `CodegenQueue` 并释放 `BodyIr`，只要队列非空，至少一个线程必然持续推进下游降码并扣减 `in_flight_bytes`；只有当 `CodegenQueue` 为空且字节全部被其他正在运行的代码生成线程持有时，线程才会在 `gate`/`notify` 上短暂等待，待对方释放内存后立即唤醒。
- **单函数超大异常保护**：若极个别自动生成的巨型函数体自身 `body.heap_bytes() > max_bytes`，系统允许在 `in_flight_bytes == 0`（空跑道状态）下放行该单函数入队，并立即由当前线程独占降码释放，避免超大函数永远无法通过预算检查而活锁。
- **精确会计口径**：`body.heap_bytes()` 统计 `ops`、`data`、`tys.cores`、`tys.envs`、`extra`、`patterns`、`locals`、`match_plans`、`spans`、`pat_spans`、`expansions` 等全部堆分配容量之和，并通过 RAII 守卫 `BudgetLease` 绑定到 `CodegenQueue` 条目——即便某单元因错误提前中止或发生 panic 展开，`BudgetLease::drop` 也能确保 `in_flight_bytes` 精确归零，绝不产生预算泄漏。

#### `BodyIrBudget` 多线程工作窃取背压调度时序

下面展示 4 个工作线程在 `luna build` 中接近默认 `64 MiB` 飞行预算时的真实调度演化，验证系统如何平滑稳态运行而不发生线程池饥饿或内存尖峰：

```text
时间轴  | W0 (前端)          | W1 (前端)          | W2 (前端)          | W3 (后端)          | in_flight_bytes
--------+--------------------+--------------------+--------------------+--------------------+-----------------
t0      | elab fn_A (120 KB) | elab fn_B (96 KB)  | elab fn_C (200 KB) | lower fn_0 → LLVM  | 63.7 MiB
t1      | 入队 fn_A (+120KB) | 入队 fn_B (+96KB)  | 入队 fn_C (+200KB) | drop(fn_0) (-80KB) | 64.04 MiB >= 64M!
t2      | [预算触顶!]        | [预算触顶!]        | [预算触顶!]        | lower fn_1 → LLVM  | 64.04 MiB
        | 不阻塞! 立刻窃取   | 不阻塞! 立刻窃取   | 窃取 CodegenQueue  |                    |
        | CodegenQueue(fn_2) | CodegenQueue(fn_3) | 队首(fn_4)         |                    |
t3      | drop(fn_2) (-1.2M) | drop(fn_3) (-900K) | drop(fn_4) (-1.5M) | drop(fn_1) (-600K) | 59.84 MiB < 64M
t4      | 恢复前端 elab fn_D | 恢复前端 elab fn_E | 恢复前端 elab fn_F | 继续 lower fn_5    | 60.1 MiB (稳态)
```

该背压回路具备三项优良工程性质：
1. **CPU 100% 满载**：预算触发时所有线程自动从生产者平滑转为消费者，吞吐量不会因等待单条后端线程而跌落；
2. **内存上界可预测**：即便在百万行工程中同时启用 32 个工作线程，`in_flight_bytes` 仅允许最多 `T` 个正在构造中的当前函数体短时微超（`< 1 MiB`），整体峰值严格受控于 `max_bytes + O(T)`；
3. **跨 CGU 亲和性**：`CodegenQueue` 按目标 CGU 分片，线程优先窃取同一 CGU 分片内的就绪 `BodyIr`，减少 LLVM `Module` 锁竞争并提升增量对象文件局部性。

---

## 三、`ComptimeVm v2` 架构（64-bit `ComptimeVal` + 可回收 `ComptimeArena` + 32-bit `ComptimeBc` + 零 LLVM W^X OSR JIT）

`ComptimeVm v2` 直接运行在 `Fcu` + `SemanticPool` + `PerThread<'fcu>` + `BodyIr` 之上，设计参考姐妹语言 Nessa（`/home/fin/nessa2/`）经实战验证的 64-bit `TaggedValue`、定宽 32-bit `NSBC` 寄存器字节码与轻量零 LLVM W^X `x86_64` Baseline/Loop-OSR JIT 架构，并针对 Flurry 的**编译期纯净语义、零 comptime 指针、Normalization Continuation 挂起/恢复、增量 `DepGraph` 与 `SemanticPool` 零污染**要求做了深度定制。

### 1. 100% 消灭 `prepare_required_root`、迷你 `nir::Package` 与中间值 `SemanticPool` 污染

| 旧架构 / v1 原型瓶颈 | 旧成本 / 局限 | `ComptimeVm v2` 终态方案 |
|---|---|---|
| `Checker::prepare_required_root_or_cached` + 24,228× 迷你 `nir::Package` | 8.8 CPU-s + 数 GB 临时堆分配 | **彻底删除**：直接对当前 `UnitElab` 微型 `BodyIr` 或 `pt.ensure_comptime_body(decl)` 借用 `&BodyIr` 求值 |
| `Storage(Arc<Mutex<Value>>, Arc<Mutex<Responsibility>>)` | 每局部变量 2 个 `Arc<Mutex>` 堆块 | **彻底删除**：单次求值私有 `ComptimeSlots`（扁平无锁 `Vec<SlotCell>`）+ 64-bit `Copy` `ComptimeVal` |
| v1 每次标量/循环中间结果都 `intern_term` 进 `SemanticPool` | 热循环向只追加 `SemanticPool` 永久泄漏数百万中间整数/列表/字符串 | **求值局部 `ComptimeArena` + 边界驻留**：循环体内对 `SemanticPool` **0 次写入**；仅在求值结束 / `MemoizedCall` 边界经 `freeze_to_term` 驻留最终 `TermId`，随后 `ComptimeArena::reset()` O(1) 全量回收 |
| v1 字节码 `EVAL_EXPR_NODE` 回退树解释 | `match`/闭包/字段赋值/循环内频繁退回递归树，破坏流水线与可编译性 | **完整 32-bit `ComptimeBc` 寄存器字节码**：100% `BodyIr` 降码（含 `CompactMatchPlan` 决策树、闭包、`SlotRef`、`HostObserve`、`Safepoint`），**零 `EVAL_EXPR_NODE` 回退** |
| 纯解释执行重度 `comptime` 算法 | 密码表/Parser 生成/大规模位运算与循环编译期耗时高 | **三级执行阶梯**：Tier 0（`&BodyIr` 直解释）→ Tier 1（32-bit `ComptimeBc`）→ Tier 2（零 LLVM W^X `x86_64` Baseline + Loop-OSR JIT），严格满足 `Tier0 == Tier1 == Tier2` 比特等价 |
| `PreWorldPureMemo` + `RequiredWorldEpoch` | 任一定义增长即清空全表 | `SemanticPool` / `Fcu::ComptimeMemoTable` 细粒度 `Key::MemoizedCall`，自动合并传递 `DepGraph` 边 |

**从“快照复制”到“按需直连”的根本范式转移**：
旧 `comptime_interpretor` 的性能灾难源于它把 VM 建模成“接收完整静态世界 `&nir::Package` 的封闭批处理沙箱”，于是每当 elaboration 在半途中需要算出一个类型参数或常量时，前端不得不停下来把半成品世界深拷贝出一份封闭迷你包塞进 VM。`ComptimeVm v2` 彻底反转了依赖方向：**VM 本身就是 `PerThread<'fcu>` 的直接执行协处理器**。当求值一个简单常量（例如 `const ALIGN = Type.align_of(u64);`）时，Tier 0 直接在 3 个 `BodyIr` 节点上跑完，发出 1 次 `pt.ensure_nominal_layout`，全程耗时亚微秒级、零克隆、零包构建、零线程争用。

---

### 2. 64-bit `ComptimeVal` 位布局规格（对齐 Nessa `TaggedValue`）

所有 VM 寄存器、局部槽、`ComptimeBc` 常量池与 JIT Trampoline ABI 统一使用 8 字节透明包装类型 `ComptimeVal`：

```rust
/// 64-bit 紧凑标签值（8 B, 8-byte aligned, Copy, 零堆分配）。
/// 与 Tier-2 x86_64 JIT ABI 比特级一致。
#[repr(transparent)]
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct ComptimeVal(u64);
```

#### 2.1 主标签布局（低 3 位 `bits [2:0]`，`TAG_MASK = 0b111`）

```text
 63                                                            7 6   3 2   0
+---------------------------------------------------------------+-----+-----+
|                         Payload (61 bits)                           | Tag |
+---------------------------------------------------------------+-----+-----+

  Tag = 0b000  ArenaHandle   — 求值局部 ComptimeArena 句柄（严禁进入 SemanticPool！）
                               [63:56] kind_hint (u8: ArenaObjKind 快速分派提示)
                               [55:35] reserved (21b, 必为 0)
                               [34:3]  arena_idx (32b, 1-based 非零索引; raw == 0 为非法哨兵)
                               注：基于索引而非裸指针，确保 Slab 扩容与 SuspendedVmFrame 跨线程移动零悬垂！

  Tag = 0b001  Immediate     — 57-bit 立即数 + 4-bit 子标签
                               [63:7]  data (57 bits)
                               [6:3]   sub  (4 bits, 0x0..=0xF)
                               [2:0]   0b001

  Tag = 0b010..=0b111        — RotatedF64：raw == f64::to_bits().rotate_left(4)
               RotatedF64      覆盖全部 IEEE-754 f64 中指数高位 [62:60] >= 0b010 的值
                               （即 |x| >= 2^-511、+Inf、-Inf 以及全部 NaN 比特负载！零分配！）
                               JIT 检测仅需 1 条指令：`test al, 0b110; jnz`；解码仅需 `ror rax, 4`。
```

#### 2.2 Immediate 4-bit 子标签完整分配表（`Tag == 0b001`，`low7 = (sub << 3) | 0b001`）

| `sub` (`[6:3]`) | `low7` 十六进制 | 常量名 | `data [63:7]`（57 bits）精确编码 | 语义与范围 |
|---:|---|---|---|---|
| `0x0` | `0x01` | `IMM_I64_SMALL` | 57-bit 二进制补码有符号整数 | `i64`：`[-(1<<56), (1<<56)-1]`；溢出转 `ArenaObj::BoxedI64` |
| `0x1` | `0x09` | `IMM_U64_SMALL` | 57-bit 无符号整数 | `u64`：`[0, (1<<57)-1]`；溢出转 `ArenaObj::BoxedU64` |
| `0x2` | `0x11` | `IMM_F64` | `bits >> 7`（要求原始 `f64` 低 7 位为 0） | 覆盖 `+0.0`（`0x11`）、`-0.0` 及低 7 位全零的 dyadic 微小浮点；其余微小浮点转 `ArenaObj::BoxedF64` |
| `0x3` | `0x19` | `IMM_BOOL` | `0` = `FALSE`（`0x19`），`1` = `TRUE`（`0x99`） | JIT 布尔校验 `(raw & !0x80) == 0x19` |
| `0x4` | `0x21` | `IMM_UNINIT` | `0`（`TAG_UNINIT = 0x21`） | 未初始化局部槽哨兵（读取触发确定性 `VmError::UninitializedLocal`） |
| `0x5` | `0x29` | `IMM_NULL` | `0`（`TAG_NULL = 0x29`） | 无负载缺失值 / `OptionalAbsent` 快速哨兵（结合期望类型 `?T` 冻结） |
| `0x6` | `0x31` | `IMM_UNIT` | `0`（`TAG_UNIT = 0x31`） | `void` / `()` 单元值 |
| `0x7` | `0x39` | `IMM_CHAR` | `[27:7]` Unicode 标量值 `ch as u32`（高位 0） | `char`（零分配） |
| `0x8` | `0x41` | `IMM_TERM_ID` | `[38:7]` = `TermId.0 (u32)`，`[63:39]` = 0 | `SemanticPool` 不可变句柄（`Type`、`Symbol`、`NormalForm`、`FunctionInstance`、已驻留大常量） |
| `0x9` | `0x49` | `IMM_SLOT_REF` | `[38:7]` = `SlotRefId.0 (u32)`，`[63:39]` = 0 | 单元局部值引用句柄（供 `self` 与 `ComptimeReference*`；**绝非 comptime 指针，严禁泄露至 `SemanticPool`**） |
| `0xA` | `0x51` | `IMM_CODE` | `[38:7]` = `CodeHandleId.0 (u32)`，`[63:39]` = 0 | CMTT `BodyFragment` / `PatternFragment` 代码见证句柄（仅限 `UnitElab`） |
| `0xB` | `0x59` | `IMM_USIZE_SMALL` | 57-bit 无符号整数 | `usize`：`[0, (1<<57)-1]`（保留精确类型身份）；溢出转 `ArenaObj::BoxedUsize` |
| `0xC` | `0x61` | `IMM_ISIZE_SMALL` | 57-bit 二进制补码有符号整数 | `isize`：`[-(1<<56), (1<<56)-1]`；溢出转 `ArenaObj::BoxedIsize` |
| `0xD` | `0x69` | `IMM_NARROW` | `[38:7]` = `raw32`，`[42:39]` = `NarrowKind (4b)` | 全覆盖 9 种窄标量（零堆分配）：`0=U8`, `1=U16`, `2=U32`, `3=I8`, `4=I16`, `5=I32`, `6=F32`, `7=F16`, `8=Bf16`（`I8/I16/I32` 以 `i32` 补码存 `raw32`；`F16/Bf16` 低 16 位存 IEEE 比特） |
| `0xE` | `0x71` | `IMM_ABSTRACT_PARAM` | `[38:7]` = `DeclId.0 (u32)`，`[63:39]` = 0 | 定义检查期抽象 comptime 参数占位（不可求值为具体标量） |
| `0xF` | `0x79` | *(Reserved)* | 保留 | 留待未来扩展 |

#### 2.3 位级编码原理与热路径算术推导

`ComptimeVal` 的每一条位域安排都经过精确的硬件指令成本核算，下面给出四项最关键机制的位级证明：

1. **为何 `ArenaHandle` 用 1-based 32-bit 索引 + 高 8 位 `kind_hint` 而非裸指针**：
   - 若将 `ArenaHandle` 编为裸指针，当 `ComptimeArena::objs` 动态扩容（`Vec::push` 重新分配）或当 VM 挂起将 `ComptimeArena` 整体 move 到 `SuspendedVmFrame` 跨线程恢复时，所有寄存器与局部槽中的指针均会失效或产生 `unsafe` 生命周期纠缠。
   - 使用 1-based `arena_idx: u32` 存放于 `[34:3]`，不但彻底消除扩容悬垂指针与跨线程 `Send` 障碍，还空出了最高 8 位 `[63:56]` 冗余存放 `ArenaObjKind`（`1..=20`）。JIT 在守卫一个 `ArenaHandle` 是否为 `BigInt` 或 `Str` 时，无需解引用内存即可用单条 `shr rax, 56; cmp al, KIND` 完成快检；同时 `raw == 0` 保留为非法零值哨兵，立刻捕获未初始化清零内存误用。
2. **为何 `RotatedF64` 优于传统 NaN-Boxing**：
   - 传统 NaN-Boxing 会强占 NaN 空间并篡改或规范化 NaN 比特负载（payload），破坏 Flurry 编译期与运行时 IEEE-754 逐比特一致性（包括 `f64::to_bits` / `BitConvert` 对自定义 quiet/signaling NaN 负载的观测）。
   - 观察 IEEE-754 binary64 位布局：`[63]` 为符号位 `S`，`[62:52]` 为 11 位偏置指数 `E`（偏置 1023）。将 64 位左旋 4 位（`rotate_left(4)`）后，原 `[63]` 移至 bit `3`，原指数最高 3 位 `[62:60]` 恰好落入最低 3 位 `[2:0]`！
   - 当原指数高 3 位 `E[10:8] >= 0b010`（即 `E >= 512`，对应正规数 `|x| >= 2^(512 - 1023) = 2^-511 ≈ 1.49e-154`、以及 `E = 2047` 的 `+Inf`、`-Inf` 和**全部 `2^53 - 2` 种 NaN 比特模式**）时，左旋 4 位后的低 3 位必然落在 `0b010..=0b111` 区间——即 `(raw & 0b110) != 0`，与 `ArenaHandle (0b000)` 和 `Immediate (0b001)` **100% 互斥，且完整无损保留所有 64 位（含符号位、所有 NaN 负载与 signaling/quiet 位）**！
   - 剩下的极小浮点区间 `E < 512`（即 `|x| < 2^-511`，含 `±0.0` 与次正规数）：凡尾数低 7 位全零（`(bits & 0x7F) == 0`）者直接编码为 `IMM_F64`：`raw = bits | 0x11`（即 `data[63:7] = bits >> 7` 原位保留 `bits[63:7]`，低 7 位固定为 `0x11`）。因此 `+0.0` 精确编码为 `0x0000_0000_0000_0011`，`-0.0` 精确编码为 `(-0.0_f64).to_bits() | 0x11 = 0x8000_0000_0000_0011`，解码只需单条 `bits = raw & !0x7F`，完整无损覆盖 `+0.0`、`-0.0` 与全部低 7 位为零的微小浮点；其余极罕见的非零低 7 位次正规数则优雅落入 `ArenaObj::BoxedF64`。
   - 这种双路径编码保证了 `f64` 全部 `2^64` 个位模式零信息丢失，同时让热循环中的 `RotatedF64` 检测仅需单条 `test al, 0b110; jnz` 指令、解码仅需单条 `ror rax, 4`。
3. **57-bit 有符号整数的原位带标签算术与硬件 `JO` 溢出守卫**：
   - `IMM_I64_SMALL` 将 57 位二进制补码整数 `v` 左移 7 位存储在 `[63:7]`，低 7 位固定为 `0x01`：`enc(v) = (v << 7) | 0x01`。
   - 观察加减法的代数学恒等式：
     - 加法：`enc(a) + (enc(b) & !0x7F) = ((a << 7) | 0x01) + (b << 7) = ((a + b) << 7) | 0x01 = enc(a + b)`！
     - 减法：`enc(a) - (enc(b) & !0x7F) = ((a - b) << 7) | 0x01 = enc(a - b)`！
   - 更妙的是：在 `x86_64` 64-bit 补码加法 `add rax, rcx` 中，只有当 `(a + b)` 超出 57-bit 有符号区间 `[-(1<<56), (1<<56)-1]`（等价于 `(a << 7) + (b << 7)` 超出 64-bit 有符号区间 `[-(1<<63), (1<<63)-1]`）时，CPU 硬件才会精确置位溢出标志 **`OF = 1`**！因此 JIT **连移位拆箱都不需要**，两条指令 `and rcx, -128; add rax, rcx; jo slow_exit` 即可同时完成 57-bit 有符号加法、保持 `IMM_I64_SMALL` 标签并精确拦截 57-bit 溢出，溢出后退回 Tier 1 决定是升级为 `ArenaObj::BoxedI64`（若未超出 `i64` 范围）还是报告 Flurry 定宽算术溢出诊断！
4. **布尔值单指令守卫**：
   `FALSE = 0x19 (0b0001_1001)`、`TRUE = 0x99 (0b1001_1001)`，二者仅在 bit 7 相差 1 位。因此检测任意寄存器是否为合法 `bool` 只需 `(raw & !0x80) == 0x19`，而取反 `Not` 只需单条 `xor rax, 0x80`！

#### `RotatedF64` / `IMM_F64` / `BoxedF64` 边界值逐比特对照表

下表验证 IEEE-754 `f64` 全域边界在 `ComptimeVal` 三路径下的无损往返编码（`encode(x) → decode(raw) == x.to_bits()` 恒成立）：

| `f64` 边界样例 | 原始 IEEE-754 64-bit（十六进制） | 指数高 3 位 `E[10:8]` | 落入路径 | 编码后低 3 位 / `low7` | 解码指令 / 成本 |
|---|---|---:|---|---|---|
| `+0.0` | `0x0000_0000_0000_0000` | `0b000` | `IMM_F64` | `low7 = 0x11`（`raw = 0x11`） | 零堆分配，位还原 |
| `-0.0` | `0x8000_0000_0000_0000` | `0b000` | `IMM_F64` | `low7 = 0x11`（符号位保留） | 零堆分配，完整保留 `-0.0` 符号位 |
| 最小次正规数 `2^-1074` | `0x0000_0000_0000_0001` | `0b000` | `ArenaObj::BoxedF64` | `Tag = 0b000`（`kind_hint = 7`） | 极罕见低 7 位非零微小浮点，精确装箱无精度丢失 |
| 下界正规数 `2^-511` | `0x2000_0000_0000_0000` | `0b010` | `RotatedF64` | `Tag = 0b010`（`raw = 0x0000_0000_0000_0002`） | `ror rax, 4`（1 周期，零分配） |
| `+1.0` | `0x3FF0_0000_0000_0000` | `0b011` | `RotatedF64` | `Tag = 0b011`（`raw = 0xFF00_0000_0000_0003`） | `ror rax, 4`（1 周期，零分配） |
| `-1.5` | `0xBFF8_0000_0000_0000` | `0b011` | `RotatedF64` | `Tag = 0b011`（`bit 3 = 1` 保留负号） | `ror rax, 4`（1 周期，零分配） |
| `+Inf` / `-Inf` | `0x7FF0_...` / `0xFFF0_...` | `0b111` | `RotatedF64` | `Tag = 0b111` | `ror rax, 4`（1 周期，零分配） |
| 标准 quiet `NaN` | `0x7FF8_0000_0000_0000` | `0b111` | `RotatedF64` | `Tag = 0b111` | 零分配，保留全部 64 位 |
| 自定义 payload `NaN` | `0x7FF8_0000_DEAD_BEEF` | `0b111` | `RotatedF64` | `Tag = 0b111` | 零分配，**`0xDEAD_BEEF` 负载一比特不丢** |
| signaling `NaN` | `0x7FF0_0000_0000_0001` | `0b111` | `RotatedF64` | `Tag = 0b111` | 零分配，sNaN 静默位原样保留 |

#### `ComptimeVal` 标签分派决策树（Tier 0/1/2 共享不变量）

任何 VM 操作码在解码 `v: ComptimeVal` 时均遵循同一棵两级无回溯分派树：

```text
raw = v.0
 ├─ (raw & 0b110) != 0  ──► RotatedF64: bits = raw.rotate_right(4)
 ├─ (raw & 0b111) == 0b000
 │    ├─ raw == 0       ──► ICE / 非法空句柄哨兵
 │    └─ else           ──► ArenaHandle { kind_hint = (raw >> 56) as u8, idx = ((raw >> 3) as u32) }
 │                          (索引访问 arena.objs[idx]，仅限当前求值有效)
 └─ (raw & 0b111) == 0b001
      └─ sub = (raw >> 3) & 0xF (16 路紧凑跳转表 0x0..=0xF):
           0x0: i64 57b  | 0x1: u64 57b  | 0x2: IMM_F64   | 0x3: bool
           0x4: UNINIT   | 0x5: NULL     | 0x6: UNIT      | 0x7: char
           0x8: TermId   | 0x9: SlotRef  | 0xA: CodeHandle| 0xB: usize 57b
           0xC: isize 57b| 0xD: Narrow(9)| 0xE: Abstract  | 0xF: Reserved
```

#### 2.4 Flurry 数值类型精确区分契约（机器标量 vs 任意精度 `Integer` / 精确 `Float`）

- **定宽机器整数与浮点**（`i8..i64`, `u8..u64`, `isize`, `usize`, `f16`, `bf16`, `f32`, `f64`）保留其精确类型标签（`IMM_I64_SMALL` / `IMM_U64_SMALL` / `IMM_ISIZE_SMALL` / `IMM_USIZE_SMALL` / `IMM_NARROW` / `RotatedF64` / `IMM_F64` 或对应的 `ArenaObj::Boxed*`）；`i128`/`u128` 统一落入 `ArenaObj::BoxedI128` / `BoxedU128`。
- **任意精度编译期整数 `Integer` 与精确十进制浮点 `Float`（`DecimalValue`）**：
  - 静态类型明确的算术指令由字节码子操作码区分定宽溢出检查 vs 任意精度运算；
  - 任意精度 `Integer` 值在 `ComptimeArena` 中以 `ArenaObj::BigInt` 存储（搭配小整数内联 1-limb 快速路径与 limb 缓冲复用池，不与机器 `i64` 混淆，且对 `SemanticPool` 零写入）；精确十进制 `Float` 以 `ArenaObj::DecimalFloat` 存储，绝不因近似转换为 `f64` 丢失精度。

```flurry
-- 数值域精确区分示例：定宽机器整数 vs 任意精度编译期 Integer
comptime fn exact_factorial(n: u32) -> Integer {
    var acc: Integer = 1;
    var i: u32 = 2;
    while i <= n {
        -- 此处走 ArenaObj.BigInt 任意精度乘法 + limb_pool 复用，绝不截断为 i64，也不污染 SemanticPool
        acc = acc * i;
        i = i + 1;
    }
    acc
}

comptime fn checked_u64_sum(a: u64, b: u64) -> u64 {
    -- 此处走 IMM_U64_SMALL / BoxedU64 定宽溢出检查；超过 u64.MAX 触发确定性编译期溢出错误
    a + b
}
```

#### 2.5 与 JIT ABI 强绑定的编译期位布局断言

实现 crate（`comptime_vm::value` 与 `comptime_vm::jit::layout`）必须包含以下编译期断言，保证 Rust 值编码与 `x86_64` 汇编常量永不漂移：

```rust
pub mod layout {
    pub const TAG_MASK: u64 = 0b111;
    pub const TAG_ARENA: u64 = 0b000;
    pub const TAG_IMM: u64 = 0b001;
    pub const ROT_F64_TAG_MASK: u64 = 0b110;

    pub const IMM_SUB_SHIFT: u32 = 3;
    pub const IMM_DATA_SHIFT: u32 = 7;
    pub const IMM_LOW7_MASK: u64 = 0x7F;

    pub const IMM_I64_SMALL_TAG: u64 = 0x01;
    pub const IMM_U64_SMALL_TAG: u64 = 0x09;
    pub const IMM_F64_TAG: u64 = 0x11;
    pub const TAG_FALSE: u64 = 0x19;
    pub const TAG_TRUE: u64 = 0x99;
    pub const IMM_BOOL_MASK_NO_BIT7: i32 = !0x80;
    pub const TAG_UNINIT: u64 = 0x21;
    pub const TAG_NULL: u64 = 0x29;
    pub const TAG_UNIT: u64 = 0x31;
    pub const IMM_CHAR_TAG: u64 = 0x39;
    pub const IMM_TERM_ID_TAG: u64 = 0x41;
    pub const IMM_SLOT_REF_TAG: u64 = 0x49;
    pub const IMM_CODE_TAG: u64 = 0x51;
    pub const IMM_USIZE_SMALL_TAG: u64 = 0x59;
    pub const IMM_ISIZE_SMALL_TAG: u64 = 0x61;
    pub const IMM_NARROW_TAG: u64 = 0x69;
    pub const IMM_ABSTRACT_PARAM_TAG: u64 = 0x71;

    pub const NARROW_U8: u64 = 0;
    pub const NARROW_U16: u64 = 1;
    pub const NARROW_U32: u64 = 2;
    pub const NARROW_I8: u64 = 3;
    pub const NARROW_I16: u64 = 4;
    pub const NARROW_I32: u64 = 5;
    pub const NARROW_F32: u64 = 6;
    pub const NARROW_F16: u64 = 7;
    pub const NARROW_BF16: u64 = 8;
}

const _: () = {
    assert!(std::mem::size_of::<ComptimeVal>() == 8);
    assert!(std::mem::align_of::<ComptimeVal>() == 8);
    assert!(ComptimeVal::FALSE.raw() == layout::TAG_FALSE);
    assert!(ComptimeVal::TRUE.raw() == layout::TAG_TRUE);
    assert!((ComptimeVal::FALSE.raw() as i32 & layout::IMM_BOOL_MASK_NO_BIT7) == layout::TAG_FALSE as i32);
    assert!((ComptimeVal::TRUE.raw() as i32 & layout::IMM_BOOL_MASK_NO_BIT7) == layout::TAG_FALSE as i32);
    assert!(ComptimeVal::UNINIT.raw() == layout::TAG_UNINIT);
    assert!(ComptimeVal::NULL.raw() == layout::TAG_NULL);
    assert!(ComptimeVal::UNIT.raw() == layout::TAG_UNIT);
    assert!(ComptimeVal::from_i64_small_unchecked(0).raw() == layout::IMM_I64_SMALL_TAG);
    assert!(ComptimeVal::from_i64_small_unchecked(1).raw() == (1 << 7) | layout::IMM_I64_SMALL_TAG);
    assert!(ComptimeVal::from_u64_small_unchecked(0).raw() == layout::IMM_U64_SMALL_TAG);
    assert!(ComptimeVal::from_usize_small_unchecked(0).raw() == layout::IMM_USIZE_SMALL_TAG);
    assert!(ComptimeVal::from_isize_small_unchecked(0).raw() == layout::IMM_ISIZE_SMALL_TAG);
    assert!(ComptimeVal::from_f64_inline_unchecked(0.0).raw() == layout::IMM_F64_TAG);
    assert!((1.5_f64.to_bits().rotate_left(4) & layout::ROT_F64_TAG_MASK) != 0);
    assert!(ComptimeVal::term(TermId(0)).raw() == layout::IMM_TERM_ID_TAG);
    assert!(ComptimeVal::slot_ref(SlotRefId(0)).raw() == layout::IMM_SLOT_REF_TAG);
    assert!(ComptimeVal::code(CodeHandleId(0)).raw() == layout::IMM_CODE_TAG);
    assert!(ComptimeVal::abstract_param(DeclId(0)).raw() == layout::IMM_ABSTRACT_PARAM_TAG);
};
```

---

### 3. 求值局部可回收 `ComptimeArena`、零 `SemanticPool` 污染与 `ComptimeSlots`

#### 3.1 `ComptimeArena`：单次求值私有可回收内存池

每次顶层 comptime 求值独占一个 `ComptimeArena`（从 `PerThread<'fcu>` 的复用池借出，求值结束 `reset()` 归还；若触发 Normalization Continuation 挂起，则完整 move 进 `SuspendedVmFrame`，恢复完成后再归还）：

```rust
/// 求值局部对象种类（同时写入 ArenaHandle 高 8 位 [63:56] 供 JIT 零解引用快检）。
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArenaObjKind {
    BoxedI64 = 1,
    BoxedU64 = 2,
    BoxedIsize = 3,
    BoxedUsize = 4,
    BoxedI128 = 5,
    BoxedU128 = 6,
    BoxedF64 = 7,
    BigInt = 8,         // 任意精度 Integer，支持原地 limb 缓冲复用池
    DecimalFloat = 9,   // 精确十进制 Float (comptime_runtime::DecimalValue)
    Str = 10,           // 临时 UTF-8 字符串（拼接/格式化/反射中间串）
    List = 11,          // 临时可变/不可变 meta.List / Array 元素序列
    Tuple = 12,         // 临时元组
    Struct = 13,        // 临时名义 Record/Struct（decl + 字段值切片）
    AnonRecord = 14,    // 临时匿名记录（字段名 SymId + 字段值）
    Enum = 15,          // 临时 Variant（decl + variant_idx + 字段值）
    Object = 16,        // 临时编译期 Object
    Optional = 17,      // 临时 OptionalPresent（含目标 ?T 与内部 ComptimeVal）
    ErrorResult = 18,   // 临时 ErrorResult（Ok(v) 或 Err(label: TermId, v)）
    BitVec = 19,        // 任意位宽 BitVec
    Closure = 20,       // 活闭包（body_decl/expr + 捕获 ComptimeVal 列表）
}

/// 单次 comptime 求值私有的可回收 Arena（0 锁、0 跨线程共享、O(1) reset）。
pub struct ComptimeArena {
    /// 1-based 对象表（index 0 为哨兵空槽）；由 ArenaHandle[34:3] 索引。
    objs: Vec<ArenaObj>,
    /// 连续 ComptimeVal 负载槽池（供 Tuple/List/Struct/Enum/Closure 子元素切片，消除零碎小 Vec）。
    val_slab: Vec<ComptimeVal>,
    /// 连续字节缓冲（供临时 Str / BitVec 字节切片）。
    byte_slab: Vec<u8>,
    /// BigInt limb 复用池（按容量分桶回收 Vec<u64>，热循环大整数运算零 malloc）。
    limb_pool: Vec<Vec<u64>>,
    /// 当前求值已分配的精确会计字节数（受 VmBudget::max_arena_bytes 硬上限约束）。
    live_bytes: usize,
    /// 本工作线程 reset() 后保留的最大 slab 容量上限（默认 4 MiB；超峰则 shrink 归还 OS）。
    retain_cap_bytes: usize,
}
```

#### `ComptimeArena` 热循环全生命周期演练

以一个典型的重度编译期计算——构建 256 项 CRC32 查找表或编译期密码 S-Box——为例，追踪内存与 `SemanticPool` 交互：

```flurry
-- 编译期生成 256 项 CRC32 查找表（重度循环，对 SemanticPool 仅发生边界 1 次驻留）
pure comptime fn make_crc32_table() -> Array<u32, 256> {
    var table: Array<u32, 256> = Array<u32, 256>.from_repeat(0);
    var i: u32 = 0;
    while i < 256 {
        var c: u32 = i;
        var j: u32 = 0;
        while j < 8 {
            if (c % 2) != 0 {
                c = (c >> 1).bit_xor(0xEDB88320);
            } else {
                c = c >> 1;
            }
            j = j + 1;
        }
        table[i.as(usize)] = c;
        i = i + 1;
    }
    table
}
```

1. **进入求值**：从 `PerThread<'fcu>` 复用池借出已预热的 `ComptimeArena`（零 `malloc`）；`var table` 在 `ComptimeArena` 的 `val_slab` 中分配 1 块 256 × 8 B = 2 KB 的连续槽，注册为 `ArenaObj::List` 句柄写入局部槽；
2. **256 × 8 = 2,048 次内层迭代**：`i`、`j`、`c` 全程为 64-bit `IMM_NARROW(U32)` 寄存器立即数；`table[i] = c` 直接原地覆写 `val_slab[base + i]`。整个循环期间：**0 次 `malloc`、0 次 `Arc<Mutex>` 锁、0 次 `SemanticPool` 写入**；
3. **退出边界**：`return table` 跨越求值出口边界，调用 `freeze_to_term` 一次性将最终 256 项数组规范化并驻留为单个 `TermId` 存入 `SemanticPool`（若为 `pure comptime fn` 则同步写入 `MemoizedCall`）；
4. **O(1) 归还与弹性收缩**：外层调用 `arena.reset()`——仅将 `objs.truncate(1)`、`val_slab.clear()`、`byte_slab.clear()`、`live_bytes = 0`；若总保留容量 `<= retain_cap_bytes (4 MiB)`，缓冲容量原样保留供同一工作线程下一次求值直接复用；若该次求值曾短暂冲高到 32 MiB，则 `reset()` 按 `retain_cap_bytes` 调用 `shrink_to` 归还 OS，避免长尾内存滞留。

#### 3.2 硬性资源护栏（`VmBudget`）

失控 comptime（死循环、指数级字符串拼接、无限递归、失控大数幂运算）必须在触发 OS OOM 前确定性失败并产出带精确 `SourceRange` 的结构化诊断：

| 预算项 | 默认上限 | 配置方式 | 检查点与确定性错误 |
|---|---:|---|---|
| `max_arena_bytes` | **`64 MiB`** | `LUNA_COMPTIME_MAX_ARENA_MB` / CLI | 每次 `ComptimeArena::alloc_*` **分配前**先检 `live_bytes + need <= max_arena_bytes` → `VmError::ArenaBudgetExhausted` |
| `max_steps` | **`10_000_000`**（可按模式配置） | `VmBudget::max_steps` | 每次 `Safepoint` / 循环回边 / 函数调用扣减（Tier 0/1/2 **完全同口径**）→ `VmError::StepBudgetExhausted` |
| `max_call_depth` | **`256`** | `VmBudget::max_call_depth` | 函数/闭包调用压栈前检查 → `VmError::CallDepthExhausted` |
| `max_synth_defs` | **`4_096`** | `VmBudget::max_synth_defs` | `BuildNominal` / `PublishLocalDef` 暂存前检查 → `VmError::SynthDefBudgetExhausted` |
| `max_ref_path_depth` | **`128`** | 固定常量 | `SlotRefProject` 投影深度检查 → `VmError::DepthExhausted` |

**预算防绕过边界说明**：
- **前置检查（Check-Before-Allocate）**：对指数级字符串翻倍（`s = s + s`）或超大 `BigInt` 移位（`1 << 1_000_000_000`），必须在向 Rust 全局分配器请求内存**之前**完成 `checked_add(live_bytes, need) <= max_arena_bytes` 校验。一旦超限，直接返回 `Err(VmError::ArenaBudgetExhausted)`，绝不触发 Rust `handle_alloc_error` 进程中止。
- **跨 Tier 步数绝对一致**：无论运行在 Tier 0、Tier 1 还是 Tier 2 原生代码中，一个步数单位（step）被严格定义为**一次函数/闭包调用入口 + 一次循环回边（`JmpBack`）+ 一次显式 `Safepoint`**。因此，同一个触及 `max_steps` 的死循环在所有 Tier 下必然在完全相同的迭代次数与完全相同的 `SourceRange` 终止。

#### 3.3 边界驻留契约（Zero `SemanticPool` Pollution Invariant）

> [!IMPORTANT]
> **硬性架构不变量（边界驻留，循环零污染）**：
> 1. **循环内零 `SemanticPool` 分配**：在 comptime 循环执行期间，所有整数/大整数计算、浮点计算、字符串拼接、列表 `push`/切片、结构体字段修改、临时 `Optional`/`ErrorResult`/闭包创建，**全部**只消费寄存器 immediate 或 `ComptimeArena`，对只追加的全局 `SemanticPool` 执行 **0 次 `intern_term` / `intern_sym`**！
> 2. **唯一合法跨越边界**：仅有以下 3 个边界允许调用 `freeze_to_term(&ComptimeArena, &ComptimeSlots, val, expected_ty) -> Result<TermId, VmError>` 将 `ComptimeVal` 递归规范化并驻留进 `SemanticPool`：
>    - **顶层求值返回**（`const` 值、类型实参、`inline when` 结果、`Op::ComptimeValue`）；
>    - **`pure comptime fn` 跨线程 `MemoizedCall` 缓存入口与出口**（实参查键、结果写入）；
>    - **事务性合成定义提交**（`StagedSynthDefs` 字段类型/默认值冻结至 `Fcu`）。
> 3. **O(1) 全量回收**：`freeze_to_term` 产出最终 `TermId` 后，外层立即调用 `ComptimeArena::reset()`——100% 临时内存瞬间回收，同时在 `retain_cap_bytes`（4 MiB）内保留已分配的 `objs`/`val_slab`/`byte_slab`/`limb_pool` 容量供本工作线程下一次求值复用，彻底消除 `malloc`/`free` 抖动。

`freeze_to_term(arena, slots, val, expected_ty)` 精确规则：
- `IMM_TERM_ID(id)` → O(1) 直接返回 `id`；
- `IMM_I64_SMALL` / `IMM_U64_SMALL` / `IMM_USIZE_SMALL` / `IMM_ISIZE_SMALL` / `IMM_NARROW` / `RotatedF64` / `IMM_F64` / `IMM_BOOL` / `IMM_CHAR` / `IMM_UNIT` / `IMM_NULL` → 结合 `expected_ty` 驻留对应规范 `TermKey`（如 `TermId::VAL_UNIT`/`VAL_TRUE`/`VAL_FALSE` 命中 0..64 预驻留常量表，零分配）；
- `ArenaHandle(id)` → 递归冻结 `arena.get(id)` 为对应规范 `TermKey` 并 intern 至 `SemanticPool`（对嵌套 `List`/`Tuple`/`Struct`/`Enum`/`Optional`/`ErrorResult` 按字段顺序深度冻结，递归深度受 `max_call_depth` 防护）；
- `IMM_SLOT_REF(r)` → 仅当语义允许按值读取（如求值结果位置）时，按 `ComptimeSlots` 路径读取当前内容并递归冻结；在禁止值引用的位置报 `VmError::EscapedValueReference`；
- `IMM_CODE(_)` → 拒绝进入普通 `Term` 域（`ExpressionCode`/`PatternCode` 仅限 CMTT `UnitElab` 内部流转，触发 `VmError::EscapedValueReference`）；
- `IMM_ABSTRACT_PARAM(_)` → 仅在开放定义的范式残余上下文中映射回规范 `TermKey::Param(decl)`；在要求具体值的边界报结构化 `VmError::UpstreamDiag` / `CompileError`；
- `IMM_UNINIT` → 确定性报 `VmError::UninitializedLocal`。

#### `ComptimeVal` 编解码契约与类型引导 `freeze_to_term` 边界细则

为确保 Tier 0、Tier 1 与 Tier 2 共用唯一权威编解码实现，`comptime_vm::value` 对外暴露无分支核心内联原语，并强制遵守类型引导的边界冻结规则：

```rust
impl ComptimeVal {
    #[inline(always)]
    pub fn from_i64(v: i64, arena: &mut ComptimeArena, budget: &VmBudget) -> Result<Self, VmError> {
        // 精确判断 v 是否落入 57-bit 有符号区间 [-(1<<56), (1<<56)-1]
        if (v << 7) >> 7 == v {
            Ok(Self(((v as u64) << 7) | layout::IMM_I64_SMALL_TAG))
        } else {
            arena.alloc_boxed_i64(v, budget)
        }
    }

    #[inline(always)]
    pub fn from_f64(v: f64, arena: &mut ComptimeArena, budget: &VmBudget) -> Result<Self, VmError> {
        let bits = v.to_bits();
        let rot = bits.rotate_left(4);
        if (rot & layout::ROT_F64_TAG_MASK) != 0 {
            Ok(Self(rot)) // 覆盖 |x| >= 2^-511, ±Inf, 全部 NaN 比特负载 (零分配!)
        } else if (bits & 0x7F) == 0 {
            // 覆盖 +0.0、-0.0（0x8000_0000_0000_0011）及低 7 位全零的微小浮点（data[63:7] = bits >> 7）
            Ok(Self(bits | layout::IMM_F64_TAG))
        } else {
            arena.alloc_boxed_f64(bits, budget)
        }
    }

    #[inline(always)]
    pub const fn arena_handle(kind: ArenaObjKind, idx_1based: u32) -> Self {
        debug_assert!(idx_1based != 0);
        Self(((kind as u64) << 56) | ((idx_1based as u64) << 3))
    }

    #[inline(always)]
    pub const fn kind_hint(self) -> ArenaObjKind {
        // 仅当 (self.0 & layout::TAG_MASK) == layout::TAG_ARENA && self.0 != 0 时调用
        ArenaObjKind::from_u8_unchecked((self.0 >> 56) as u8)
    }
}
```

**类型引导冻结（Type-Directed Freezing）的三条核心边界规则**：
1. **`IMM_NULL` 的类型消除**：`IMM_NULL`（`0x29`）在 VM 寄存器中不携带内部负载，进入 `freeze_to_term(val, expected_ty)` 时必须结合 `expected_ty`（例如 `?i32` vs `?str`）驻留为 `TermKey::OptionalAbsent { ty: expected_ty }`，确保不同可选类型的 `null` 在 `SemanticPool` 中保持各自精确的类型身份；
2. **`IMM_I64_SMALL` vs `ArenaObj::BigInt` 绝不串域**：当 `expected_ty` 为定宽 `i64` 时，`IMM_I64_SMALL` 与 `BoxedI64` 冻结为 `TermKey::SignedInt { width: 64, val }`；当 `expected_ty` 为任意精度 `Integer` 时，仅 `ArenaObj::BigInt` 合法并冻结为 `TermKey::BigInt(limbs)`。若在边界发现标签与 `expected_ty` 域不匹配（例如意外将 `i64` 句柄当作 `Integer`），触发内部一致性校验错误而非静默强转；
3. **聚合与递归深度保护**：冻结嵌套 `ArenaObj::List` / `Tuple` / `Struct` / `Enum` 时按 `expected_ty` 的字段/元素类型列表逐项递归，深度计数受 `VmBudget::max_call_depth` 约束，并在所有子节点都先驻留完毕后再将父节点一次性 intern 进 `SemanticPool`，确保即使中途发生错误也不会向 `SemanticPool` 写入半成品残缺 `TermId`。

#### 3.4 `ComptimeSlots` 与 `AGENTS.md` §5 严格合规（零 Comptime 指针）

严格遵守 `AGENTS.md` §5 三项不可妥协红线：
1. **严禁 Comptime 指针**：`ComptimeVal` 的 `IMM_SLOT_REF` 是严格的求值局部值引用句柄，**绝不是指针类型**，不可出现在任何 `Type`、`TermId` 或 `SemanticPool` 中，也不可转换为整数。全部 6 个运行时指针操作（`AddressOf`、`ReadPtr`、`WritePtr`、`PtrField`、`PtrAnonField`、`BitWritePtr`）在 Tier 0、Tier 1、Tier 2 中均无条件触发 `VmError::PhaseMismatch`（`comptime has no pointers`）。
2. **真实原地更新且不要求 runtime `Copy`/`Clone`**：`ComptimeSlots` 在扁平无锁 `Vec<SlotCell>` 上维护可变局部变量与 `self` 接收者（`ComptimeReference` / `ComptimeReferenceNoRebind`）：
   ```rust
   pub struct ComptimeSlots {
       cells: Vec<SlotCell>,
       refs: Vec<SlotRefMeta>,
       path_segs: Vec<FieldPathSeg>,
   }

   pub struct SlotCell {
       /// 直接存放 64-bit ComptimeVal（立即可原地更新为标量、TermId 或 ComptimeArena 可变聚合句柄，
       /// 无需任何额外 CellState 包装，避免循环内 O(N^2) 重 intern！）。
       pub val: ComptimeVal,
       pub ty: TypeRef,
       pub frame_depth: u16,
       /// 防别名循环重入的 O(1) 布尔位（取代旧 Arc<Mutex>::try_lock）。
       pub locked: bool,
   }

   #[repr(C)]
   #[derive(Clone, Copy, Debug)]
   pub struct SlotRefMeta {
       pub cell: u32,
       pub path_start: u32,
       pub path_len: u16,
       pub rebind: bool, // false => ComptimeReferenceNoRebind（禁整体重绑，允许字段原地写）
       pub _pad: u8,
   }

   #[repr(C)]
   #[derive(Clone, Copy, Debug)]
   pub struct FieldPathSeg {
       pub owner: DeclId, // DeclId::NONE => FieldOwner::Anonymous
       pub field_index: u32,
   }
   ```
   - 当被调方法对 `self.field = v` 或 `self.push(x)` 原地写入时，若目标 `SlotCell.val` 当前是不可变 `IMM_TERM_ID`，按需物化一份可写副本到 `ComptimeArena` 并原地修改（写时复制仅针对首次从不可变 `TermId` 切换为可变 `ArenaHandle`，后续循环写入全为 O(1) 原地更新！），全程不要求 runtime `Copy`/`Clone`。
3. **范式头永不展开 & 零 `Tuple`/`meta.List` 特判**：`NormalFormType` / `ApplyNormalForm` 永远保持透明头身份（`Identity<T> != T`）；`Tuple` 与 `meta.List<Type>` 不享有任何特设指令、参数类别或特判路径。

#### 值引用原地更新与合法/拒绝边界示例

下面以 Flurry 源码对照说明 `ComptimeSlots` 值引用语义（合法）与 comptime 指针（必须拒绝）：

```flurry
-- 合法：comptime 方法通过值引用语义接收 self，无需 *self，也不要求 Counter 实现 Copy/Clone
struct Counter {
    total: u64,
    steps: u32,
}

impl Counter {
    comptime fn bump(self, delta: u64) {
        -- ComptimeSlots 通过 IMM_SLOT_REF + SlotRefProject(field=0/1) 原地更新调用方槽位
        self.total = self.total + delta;
        self.steps = self.steps + 1;
    }
}

comptime fn run_counter() -> u64 {
    var c = Counter { total: 0, steps: 0 };
    var i: u32 = 0;
    while i < 100 {
        c.bump(i.as(u64));
        i = i + 1;
    }
    c.total
}
```

```flurry
-- 拒绝例 1：comptime 函数内禁止取址（.ref）或操作指针类型（*Counter）
comptime fn bad_ptr_in_comptime() -> u64 {
    var c = Counter { total: 1, steps: 0 };
    -- 编译错误 / 阶段不匹配陷阱 ("comptime has no pointers")
    let p: *Counter = c.ref;
    p.total.*
}

-- 拒绝例 2：ComptimeReferenceNoRebind（let 绑定传给 self）允许字段写，但禁止整体重绑
impl Counter {
    comptime fn replace_whole(self, next: Counter) {
        -- 若调用方以 let 绑定传入（rebind == false），写入整体 self 被拒绝
        self = next;
    }
}
```

**`SlotCell::locked` 重入别名保护机制**：
当调用 `f(x, x)` 将同一个可变槽同时作为两个值引用参数传入，或在写入 `self.field` 的求值子表达式中再次访问同一个 `SlotCell` 时，旧实现依赖 `Arc<Mutex>::try_lock()` 报错。新 `ComptimeSlots` 在进入写访问前检查并置位 `cell.locked = true`（退出时 RAII 复位）：若发现 `cell.locked == true`，在零原子指令、零堆分配开销下即刻触发确定性 `VmError::AliasedSlotMutation`，且当调用帧退出（`frame_depth` 回退）时批量失效所有指向该帧的 `SlotRefMeta`，彻底防止悬垂值引用逃逸到外层帧。

#### `ComptimeArena` 内部 Slab 排布与 `SlotRef` 路径写穿算法

`ComptimeArena` 内部通过三条连续 `Vec` + 一条 `BigInt` limb 复用池承载全部临时对象，彻底消除嵌套聚合带来的碎片化小堆块：

```text
ComptimeArena 内存布局（全部 0 锁、单次求值独占、O(1) reset）:
┌──────────────────────────────────────────────────────────────────────┐
│ objs: Vec<ArenaObj>  (index 0 = Sentinel; index 1.. = 活对象描述符)   │
│   [1] Struct { decl: Counter, vals_off: 0, vals_len: 2 }             │
│   [2] List   { elem_ty: u32,  vals_off: 2, vals_len: 256, cap: 256 } │
│   [3] Str    { bytes_off: 0,  bytes_len: 42 }                        │
│   [4] BigInt { sign: +, limbs: Vec<u64> (取自 limb_pool, 回收复用) }  │
├──────────────────────────────────────────────────────────────────────┤
│ val_slab: Vec<ComptimeVal>  (8 B/slot 连续平坦数组)                   │
│   [0..2]   Counter.total, Counter.steps                              │
│   [2..258] CRC32 table[0..256]                                       │
├──────────────────────────────────────────────────────────────────────┤
│ byte_slab: Vec<u8>          (UTF-8 字符串与 BitVec 连续字节池)        │
│   [0..42]  临时格式化/反射拼接字符串                                   │
└──────────────────────────────────────────────────────────────────────┘
```

- **`limb_pool` 分桶回收**：大整数运算（如 `acc = acc * i`）在循环中频繁产生临时 `BigInt`；当中间结果被覆写或求值进入下一次迭代时，旧 `BigInt` 的 `Vec<u64>` 容量（清零长度保留 `capacity`）直接交还 `limb_pool`，下一次乘法直接 `pop` 复用，使 10,000 次阶乘循环的全程系统 `malloc` 次数稳定在 `< 16` 次。
- **动态扩容的 `List` / `Str`**：当 `List.push` 超过 `val_slab` 末尾当前容量时，若该列表恰好位于 `val_slab` 尾部则原地扩展，否则按 2× 几何增长在 `val_slab` 尾部追加新切片并更新 `ArenaObj::List.vals_off`（同时严格按 `live_bytes + need <= max_arena_bytes` 扣减预算）。因为外部仅持有稳定索引 `ArenaHandle(idx)`，更新 `objs[idx]` 的内部偏移不会使任何已持有的 `ComptimeVal` 句柄失效！

**`SlotRefWrite` 沿字段路径原地写穿（`write_slot_ref_path`）精确算法**：
当执行 `self.a.b = new_val`（对应 `SlotRefMeta { cell, path_start, path_len, rebind }`）时：
1. **重入与重绑守卫**：
   - 检查 `slots.cells[cell].locked`：若为 `true`，报 `VmError::AliasedSlotMutation`；否则置 `locked = true`（由 RAII guard 确保任何错误出口均复位）；
   - 若 `path_len == 0`（整体赋值 `self = new_val`）且 `!meta.rebind`（`ComptimeReferenceNoRebind`），立即报 `VmError::ImmutableRebind`；
   - 若 `path_len > max_ref_path_depth (128)`，报 `VmError::DepthExhausted`。
2. **首写按需物化（Materialize-on-First-Write）**：
   - 从 `cur = &mut slots.cells[cell].val` 出发，逐层遍历 `path_segs[path_start .. path_start + path_len]`；
   - 若当前节点是不可变 `IMM_TERM_ID(tid)`，按 `tid` 在 `ComptimeArena` 中浅物化一层可变 `ArenaObj::Struct` / `AnonRecord` / `Tuple` / `Enum`（仅展开当前路径这一层，子字段保持原 `IMM_TERM_ID` 懒物化，并校验 `max_arena_bytes`），随后将返回的 `ArenaHandle` 原地写回父槽位；
   - 若当前节点已是 `ArenaHandle`，直接通过 `arena.objs[idx]` 定位 `val_slab[vals_off + seg.field_index]`，**零分配、O(1) 推进至下一层**；
3. **叶槽写入**：
   - 到达路径末端后，将 `new_val`（64-bit `ComptimeVal`）直接覆盖目标槽位；若目标是 `SlotCell` 顶层且 `path_len == 0`，直接更新 `slots.cells[cell].val = new_val`；
   - 释放 `locked = false` 守卫并返回。整个流程全程零 `Copy`/`Clone` 要求、零 `SemanticPool` 写入、零堆锁争用。

---

### 4. `NSBC` 风格定宽 32-bit 寄存器字节码（`ComptimeBc`）

彻底取代 v1 临时原型中带 `EVAL_EXPR_NODE` 树回退与 `wide_imm` 间接查表的粗粒字节码，采用与 Nessa `NSBC` 对齐的**定宽 32-bit 寄存器字节码 `ComptimeBc`**。

#### 4.1 32-bit 指令字编码与 5 大格式族

```text
 31       24 23  22 21                                                     0
+-----------+------+--------------------------------------------------------+
|  op (8b)  |mode2 |                    payload (22 bits)                   |
+-----------+------+--------------------------------------------------------+

高 2 位 op[7:6] 唯一决定指令格式族（5-bit 寄存器编号覆盖 32 个虚拟 GP 寄存器 r0..r31）：

  Format R (op = 0x00..=0x3F):
    [dst: 5 (21:17) | src1: 5 (16:12) | src2: 5 (11:7) | sub: 7 (6:0)]
    — 寄存器-寄存器算术、位运算、比较、逻辑、移位、Mov/Swap；sub(7b) 直接内联符号/宽度/溢出模式。

  Format A (op = 0x40..=0x7F):
    [dst: 5 (21:17) | base: 5 (16:12) | imm12: 12 (11:0)] + mode(2b)
    — mode: 00=Imm, 01=Const(consts[imm12]), 10=Slot(local_slots[imm12]), 11=WideDesc(wide_descs[imm12])
    — 常量/局部槽读写、SlotRef 投影与原地写、字段/索引、聚合构造、Optional/ErrorResult、
      BitVec、UnaryConv、MatchSwitch（编译期 CompactMatchPlan 决策表）、Reflect、BuildNominal。

  Format J (op = 0x80..=0x87):
    [cond: 5 (21:17) | offset17: 17 (16:0, 有符号 PC 相对偏移)]
    — JmpFar 使用完整 payload[21:0] 作为 22-bit 有符号 PC 相对偏移。
    — JmpBack 显式标记循环回边（合并 Safepoint 步数检查 + 热化计数 + Tier-2 OSR 入口点）。

  Format C (op = 0x88..=0xBF):
    [payload: 22b] — CallDirect / CallFull / CallIndirect / CallTraitMethod / CallIntrinsic / Return / ReturnUnit。

  Format E (op = 0xC0..=0xFF):
    [payload: 22b] — EffectPushHandler / EffectPopHandler / EffectRequest / EffectResume /
                     HostObserve / Safepoint / AllocateSlots / MatchFail / RejectPtr /
                     CompileError / EmitDiagnostic / QuoteCode / SpliceCode / Nop / Unreachable。
```

**逐格式位解码公式（无分支 O(1) 提取）**：

```rust
#[inline(always)] pub const fn bc_op(word: u32) -> u8     { (word >> 24) as u8 }
#[inline(always)] pub const fn bc_mode(word: u32) -> u8   { ((word >> 22) & 0x3) as u8 }
#[inline(always)] pub const fn bc_dst(word: u32) -> usize { ((word >> 17) & 0x1F) as usize }
#[inline(always)] pub const fn bc_src1(word: u32) -> usize{ ((word >> 12) & 0x1F) as usize }
#[inline(always)] pub const fn bc_src2(word: u32) -> usize{ ((word >> 7)  & 0x1F) as usize }
#[inline(always)] pub const fn bc_sub7(word: u32) -> u8   { (word & 0x7F) as u8 }
#[inline(always)] pub const fn bc_imm12(word: u32) -> u32 { word & 0xFFF }
#[inline(always)] pub const fn bc_off17(word: u32) -> i32 { ((word << 15) as i32) >> 15 }
#[inline(always)] pub const fn bc_off22(word: u32) -> i32 { ((word << 10) as i32) >> 10 }
```

**寄存器约定与零溢出保证**：
- 每个调用帧固定拥有 32 个 64-bit 虚拟通用寄存器 `regs: [ComptimeVal; 32]`（`r0..r15` 参数与临时值，`r16..r17` 编译器暂存，`r19..r28` 被调保存）+ 按需定长 `local_slots: Vec<ComptimeVal>`（索引覆盖 `u16`，支持任意数量局部变量与溢出槽）。
- 当线性寄存器分配活跃变量超过 30 个时自动溢出至 `local_slots` 并插入 `LoadSlot`/`StoreSlot`——**固定 5-bit 寄存器字段永不溢出，无需 v1 的 `WIDE_OP` 二次解码分支！**
- 对于超出 12 位立即数（`>= 4096`）的常量池或槽位下标，统一使用 `LoadConstWide` / `LoadSlotWide` / `StoreSlotWide`（将 `imm12` 作为 `wide_descs` 偏移，由 `wide_descs` 承载完整 `u32` 索引）；在常规函数中，99.9% 的指令直接命中 12-bit 索引，保持 1 条 32-bit 指令字完成解码。

#### 4.2 `ComptimeBc` 完整指令集覆盖（ZERO `EVAL_EXPR_NODE` 回退）

| 格式族 | 编码段 | 核心操作码 | 语义与热路径说明 |
|---|---|---|---|
| **R-type** | `0x00..=0x17` | `IntAdd`, `IntSub`, `IntMul`, `IntDiv`, `IntRem`, `IntNeg`, `BitAnd`, `BitOr`, `BitXor`, `BitNot`, `Shl`, `Shr`, `UShr`, `FloatAdd`, `FloatSub`, `FloatMul`, `FloatDiv`, `FloatRem`, `FloatNeg` | `sub[6:0]` 编码目标数值域（定宽检查溢出 / 包装 / 任意精度 `Integer` / `f64` / `f32` / `f16` / `bf16` / `DecimalFloat`）；Tier-2 JIT 直接内联 57-bit 整数与 `RotatedF64` |
| **R-type** | `0x18..=0x27` | `CmpEq`, `CmpNe`, `CmpLt`, `CmpLe`, `CmpGt`, `CmpGe`, `TemplateEq`, `BitEq`, `TypeEqual`, `Not`, `Mov`, `Swap`, `BitIndex`, `BitConcat`, `ListIndex`, `ListConcat` | 标量/位向量/类型等价与集合基础操作，零额外查表 |
| **A-type** | `0x40..=0x4F` | `Load`, `LoadConstWide`, `LoadUnit`, `LoadTrue`, `LoadFalse`, `LoadNull`, `LoadSlot`, `StoreSlot`, `LoadSlotWide`, `StoreSlotWide`, `SlotRefNew`, `SlotRefProject`, `SlotRefRead`, `SlotRefWrite`, `UnaryConv` | 常量/槽位加载、严格无指针 `SlotRef` 路径投影与原地更新、全部 9 种 `UnaryConv` |
| **A-type** | `0x50..=0x5F` | `LoadField`, `StoreField`, `LoadNamedField`, `LoadIndex`, `StoreIndex`, `BitSlice`, `BitWindow`, `BitAssign`, `BitUpdate`, `MatchSwitch`, `EnumIs`, `EnumField`, `ErrIsOk`, `ErrTagEq`, `ErrPayload`, `OptIsPresent` | **`CompactMatchPlan` 决策 DAG 直接降码**：`match`/`when`/`LetPattern` 全部编译为 `EnumIs`/`OptIsPresent`/`ErrIsOk`/`ErrTagEq`/`MatchSwitch` + `JmpIfNot` 原生分支，热循环内零递归解释！ |
| **A-type** | `0x60..=0x7F` | `NewTuple`, `NewList`, `NewRecord`, `NewAnonRecord`, `NewObject`, `NewVariant`, `NewClosure`, `OptPresent`, `OptAbsent`, `OptUnwrap`, `ErrConvert`, `TypeCtor`, `NormalFormCtor`, `Reflect`, `BuildNominal`, `PublishLocalDef` | 所有临时聚合直接分配于 `ComptimeArena`（零 `SemanticPool` 污染）；反射与类型合成走一等 helper |
| **J-type** | `0x80..=0x87` | `Jmp`, `JmpIf`, `JmpIfNot`, `JmpIfNull`, `JmpIfNotNull`, `JmpFar`, `JmpBack` | 覆盖 `if`/`while`/`for`/带标签 `break`/`continue` 与短路 `and`/`or`；`JmpBack` 统一承载回边 `Safepoint` 与 OSR 升级点 |
| **C-type** | `0x88..=0x9F` | `CallDirect`, `CallFull`, `CallIndirect`, `CallTraitMethod`, `CallIntrinsic`, `Return`, `ReturnUnit` | `CallDirect` 快速路径（位置值参）；`CallFull` 经 `wide_descs` 支持 `ComptimeReference*` 与默认参数 |
| **E-type** | `0xC0..=0xDF` | `EffectPushHandler`, `EffectPopHandler`, `EffectRequest`, `EffectResume`, `HostObserve`, `Safepoint`, `AllocateSlots`, `MatchFail`, `RejectPtr`, `CompileError`, `EmitDiagnostic`, `QuoteCode`, `SpliceCode`, `Nop`, `Unreachable` | 代数效应、Normalization Continuation 挂起（`HostObserve`）、步数检查（`Safepoint`）、指针拒绝（`RejectPtr`）与 CMTT |

> **硬性禁令**：`ComptimeBc` **完全不存在** `EVAL_EXPR_NODE` 节点回退指令。`BodyIr` 全部 166 个旧 `ExprKind` 语义与 20 个 `Pattern` 语义必须 100% 降码为上述一等 `ComptimeBc` 指令（仅冷门反射/合成通过 `Reflect`/`BuildNominal` 调用 VM helper）。

#### 4.3 `ComptimeBc` 函数容器布局

```rust
/// 单个 AnalUnit 编译产出的不可变 Tier-1 字节码（每 DeclId 全局编译一次，全线程共享）。
pub struct ComptimeBc {
    /// 定宽 32-bit 指令流。
    pub code: Box<[u32]>,
    /// 预编码的 64-bit ComptimeVal 常量池（JIT 直接 [consts_ptr + idx*8] 读取，零转换）。
    pub consts: Box<[ComptimeVal]>,
    /// 变长操作数描述符池（多参调用、聚合构造、MatchSwitch 跳转表、HostObserve 描述符）。
    pub wide_descs: Box<[u32]>,
    /// 预识别的自然循环头元信息（加速 Tier-2B 循环规划）。
    pub loop_headers: Box<[LoopHeaderMeta]>,
    /// 函数帧槽位/参数/寄存器元数据。
    pub slot_count: u16,
    pub param_count: u16,
    pub max_reg: u8, // <= 32
    /// 仅报错时按 pc 查原 BodyIr 源码范围的冷表（热路径绝不触页）。
    pub source_map: Box<[ExprId]>,
    /// 跨线程共享的热化计数器（入口 +16，回边 +1）与 Tier-2 退优化计数器。
    pub hotness: AtomicU64,
    pub deopt_count: AtomicU32,
    /// 可选关联的 Tier-2 原生代码槽（Stage 2A Baseline / Stage 2B Loop-OSR，OnceLock 原子发布）。
    pub native: OnceLock<Arc<CompiledNativeFn>>,
    pub native_osr: OnceLock<Arc<CompiledNativeFn>>,
}
```

#### 4.4 端到端降码示例：Flurry `when` 匹配 + 循环 → `ComptimeBc`（零 `EVAL_EXPR_NODE`）

考虑如下编译期字节流扫描函数，同时包含循环与原生 `?u8` / 枚举模式匹配：

```flurry
enum TokenKind {
    eof,
    digit(u8),
    other,
}

pure comptime fn sum_digits(tokens: Array<TokenKind, 64>) -> i64 {
    var acc: i64 = 0;
    var i: usize = 0;
    while i < 64 {
        tokens[i] match {
            TokenKind.eof => break,
            TokenKind.digit(d) => acc = acc + d.as(i64),
            TokenKind.other => {},
        }
        i = i + 1;
    }
    acc
}
```

`comptime_vm::bytecode` 单遍 O(N) 将 `BodyIr`（含 `CompactMatchPlan`）降码为紧凑的 32-bit 指令流：

```text
consts:
  c0 = IMM_I64_SMALL(0)
  c1 = IMM_USIZE_SMALL(0)
  c2 = IMM_USIZE_SMALL(64)
  c3 = IMM_USIZE_SMALL(1)
wide_descs:
  d0 = [MatchSwitch: default=+8, count=3, (tag=0 -> +2), (tag=1 -> +4), (tag=2 -> +7)]

code (每条恰好 4 字节):
  pc=00: Load        r1, const[c0]               -- acc = 0i64
  pc=01: Load        r2, const[c1]               -- i = 0usize
  pc=02: Load        r3, const[c2]               -- limit = 64usize
  pc=03: CmpLt       r4, r2, r3, sub=USIZE       -- loop_head (登记进 loop_headers)
  pc=04: JmpIfNot    r4, +11 (-> pc=15)          -- while 条件不满足跳出
  pc=05: LoadIndex   r5, r0, r2                  -- r5 = tokens[i]
  pc=06: MatchSwitch r5, wide_desc[d0]           -- 直接由 CompactMatchPlan 生成的判别跳转
  pc=07: MatchFail                               -- (不可达兜底)
  pc=08: Jmp         +7  (-> pc=15)              -- arm TokenKind.eof => break
  pc=09: EnumField   r6, r5, imm12=0             -- arm TokenKind.digit(d) => 提取字段 0
  pc=10: UnaryConv   r6, r6, sub=U8_TO_I64       -- d.as(i64)
  pc=11: IntAdd      r1, r1, r6, sub=I64_CHECKED -- acc = acc + d.as(i64)
  pc=12: Load        r7, const[c3]               -- arm TokenKind.other 汇合点
  pc=13: IntAdd      r2, r2, r7, sub=USIZE_CHK   -- i = i + 1
  pc=14: JmpBack     -11 (-> pc=03)              -- 回边: steps-=1, hotness+=1, OSR 切入点
  pc=15: Return      r1                          -- 返回 acc
```

整个 16 条指令仅占 **64 字节**（恰好 1 条 CPU L1i 缓存行！），其中 `CompactMatchPlan` 决策 DAG 直接展开为 `MatchSwitch` + `EnumField`，完全无需回退树解释器，且 `pc=03..=14` 自动被标记为自然循环供 Tier 2 即时 OSR 加速。

#### 4.5 `wide_descs` 变长描述符布局与线性寄存器分配协议

在 32-bit 定宽指令字中，凡是操作数超过两个寄存器或 12-bit 立即数的指令，均采用 `mode = 0b11`（`WideDesc`），其 `imm12`（或 `LoadConstWide` 的 22-bit 扩展槽）指向 `ComptimeBc::wide_descs` 中的定长前缀记录。全部复合指令的 `wide_descs` 编码布局统一规定如下：

| `ComptimeBc` 指令 | `wide_descs[idx..]` 精确字布局 | 设计目标 |
|---|---|---|
| `CallDirect` | `[callee_decl, argc, arg_reg_0..]`（每 4 个 5-bit 寄存器可按需紧缩或 1 字/槽） | 位置按值调用零装箱快速入口 |
| `CallFull` | `[callee_decl, argc, default_mask_words..., (passing_u8 \| (param_idx << 8), arg_reg_or_slot)...]` | 完整支持 `ComptimeReference*`、命名重排与默认实参 |
| `CallTraitMethod` | `[iface_decl, member_decl, iface_args_slice, method_args_slice, subj_reg, argc, arg_regs...]` | 经 `pt.resolve_trait_impl` 动态派发并自动记入 `DepGraph` |
| `MatchSwitch` | `[default_rel_off, case_count, (tag_u32, target_rel_off)...]`（按 `tag_u32` 升序排列） | 密集标签 O(1) 查表 / 稀疏标签 O(log K) 二分，零递归回退 |
| `NewRecord` / `NewVariant` / `NewClosure` | `[decl_id, tag_or_cap_len, field_count, field_reg_0..]` | 单次批量向 `ComptimeArena::val_slab` 写入子元素切片 |
| `Reflect` | `[reflect_op_u16 \| (sub_u8 << 16), argc, arg_reg_0..]` | 统一承载全部 `meta.*` 与 `TypeLayout`/`EnumStructure` 查询 |
| `HostObserve` | `[observe_kind, payload_decl_or_term, extra_arg_reg]` | 精确描述待观察目标，支撑 `SuspendedVmFrame` 挂起与重试 |
| `EffectPushHandler` | `[handler_pc_off, op_decl, op_args_slice, abi_u8, resume_dst_reg]` | 在 VM 效应处理器栈上压入可挂起/可恢复的轻量处理器帧 |

**线性寄存器分配与 `local_slots` 零溢出协议**：
`comptime_vm::bytecode` 的单遍降码器遵循极简线性寄存器策略，保证编译时间严格为 O(N) 微秒级（绝不引入昂贵的图着色分配器）：
1. **寄存器分区**：
   - `r0..r15`：函数前 16 个形参直传槽与表达式临时求值栈（超出 16 个形参的参数直接落入 `local_slots[16..]`）；
   - `r16..r17`：编译器保留暂存寄存器（供 `Swap`、`StoreSlotWide` 与复合解包使用）；
   - `r18`：隐式帧返回值/异常中转保留槽；
   - `r19..r28`：被调保存寄存器，优先分配给循环不变量与高频读取的 `let`/`var` 局部变量；
   - `r29..r31`：保留给闭包环境指针、效应恢复临时值与内部快速路径。
2. **确定性溢出策略**：
   - 表达式求值过程中若临时寄存器水位逼近上限，或局部 `var` 需要被 `SlotRefNew` 取值引用（即存在别名修改可能），该局部绑定自动锚定到 `local_slots[idx]`，读写通过 `LoadSlot`/`StoreSlot` 完成；
   - 当被 `SlotRefNew` 引用时，同步在 `ComptimeSlots` 中分配 `SlotCell` 并将槽位索引记录在激活帧的 `slot_cell_map` 中，使 Tier 1/2 对非引用局部槽保持零额外间接开销。

**`R-type` 7-bit 子操作码 `sub[6:0]` 数值域精确位布局**：
为了使 Tier 1 解释器与 Tier 2 JIT 无需额外查类型表即可在单条指令中识别定宽机器数、溢出策略与任意精度数值域，Format R 指令的低 7 位 `sub[6:0]` 严格划分为 **5-bit `NumericDomain`（`sub[4:0]`）+ 2-bit `OverflowPolicy`（`sub[6:5]`）**：

| `NumericDomain`（`sub[4:0]`） | Flurry 类型 | `ComptimeVal` 表示 | Tier-2 原生快路径 |
|---:|---|---|---|
| `0..=2` | `i8`、`i16`、`i32` | `IMM_NARROW`（`I8`/`I16`/`I32`） | Stage 2A 内联掩码/符号扩展 |
| `3` | `i64` | `IMM_I64_SMALL` / `ArenaObj::BoxedI64` | Stage 2A 移位 `JO` + Stage 2B 拆箱 GP |
| `4` | `isize` | `IMM_ISIZE_SMALL` / `ArenaObj::BoxedIsize` | Stage 2A 移位 `JO`（按目标位宽校验） |
| `5` | `i128` | `ArenaObj::BoxedI128` | Tier 1（`JitExit::InterpretAt`） |
| `6..=8` | `u8`、`u16`、`u32` | `IMM_NARROW`（`U8`/`U16`/`U32`） | Stage 2A 内联掩码 |
| `9` | `u64` | `IMM_U64_SMALL` / `ArenaObj::BoxedU64` | Stage 2A 移位溢出守卫 |
| `10` | `usize` | `IMM_USIZE_SMALL` / `ArenaObj::BoxedUsize` | Stage 2A 移位溢出守卫（按目标位宽校验） |
| `11` | `u128` | `ArenaObj::BoxedU128` | Tier 1（`JitExit::InterpretAt`） |
| `12` | `Integer`（任意精度） | `ArenaObj::BigInt`（limb 池复用） | Tier 1（`JitExit::InterpretAt`，零语义池写入） |
| `13..=15` | `f16`、`bf16`、`f32` | `IMM_NARROW`（`F16`/`Bf16`/`F32`） | Tier 1 / `f32` SSE2 `ss` |
| `16` | `f64` | `RotatedF64` / `IMM_F64` / `ArenaObj::BoxedF64` | Stage 2A SSE2 `sd` + Stage 2B 拆箱 XMM |
| `17` | `Float`（精确十进制） | `ArenaObj::DecimalFloat`（`DecimalValue`） | Tier 1（`JitExit::InterpretAt`，零浮点舍入） |

| `OverflowPolicy`（`sub[6:5]`） | 语义 |
|---:|---|
| `0b00` | `Checked` — 默认定宽溢出确定性触发 `VmError::IntegerOverflow`（Tier 2 命中 `JO` 立即退回 Tier 1 判定升级 `Boxed*` 还是报 `IntegerOverflow`） |
| `0b01` | `Wrapping` — 显式回绕模算术 |
| `0b10` | `Exact` — 数学 `Integer` / `DecimalFloat` 精确语义（永不因固定位宽溢出） |
| `0b11` | `Saturating` — 饱和算术语义 |

---

### 5. 三级统一执行阶梯（Tier 0 / Tier 1 / Tier 2 零 LLVM W^X `x86_64` OSR JIT）

严格遵守[阶段冻结与求值边界](../staging-and-freezing.md)（“comptime interpretation”与“comptime invocation”共享完全一致的语言语义，执行层级与预算差异绝不分裂语言子集）：

```text
                      ┌──────────────────────────────────────────┐
                      │         ComptimeVm v2 Entry              │
                      └────────────────────┬─────────────────────┘
                                           │
            小无环一次性表达式              │              含循环 / 热调用 / 需挂起
        (!HAS_LOOPS && nodes<=64)          │           (HAS_LOOPS || calls>=2 || step)
               ┌───────────────────────────┴───────────────────────────┐
               ▼                                                       ▼
┌──────────────────────────────┐                        ┌──────────────────────────────┐
│  Tier 0: Direct &BodyIr      │                        │  Tier 1: 32-bit ComptimeBc   │
│  - 0 编译延迟 / 0 字节码分配  │                        │  - O(N) 懒编译一次, 全线程共享 │
│  - 显式值栈 + ComptimeVal    │                        │  - 32 GP 寄存器 + local_slots  │
│  - ComptimeArena (零池污染)   │                        │  - 零 EVAL_EXPR_NODE 回退      │
└──────────────────────────────┘                        │  - 完整 SuspendedVmFrame     │
                                                        └──────────────┬───────────────┘
                                                                       │ x86_64 && JIT != Off
                                                      hotness >= 64    │ (entry +16, backedge +1)
                                                    ┌──────────────────┘
                                                    ▼
                                     ┌──────────────────────────────┐
                                     │ Tier 2A: W^X Baseline + OSR  │◄───┐
                                     │ - 无 LLVM (<50µs 轻量发射)   │    │
                                     │ - 直接相对跳转 + pc_offsets   │    │ JitExit::InterpretAt
                                     │ - 内联 57b JO 溢出 & RotF64  │    │ (BigInt / Arena alloc /
                                     │ - 内联 Safepoint 步数检查    │────┼─► 精确退回 Tier 1 pc)
                                     └──────────────┬───────────────┘    │
                                                    │ hotness >= 512     │
                                                    │ (deopt_count < 8)  │
                                                    ▼                    │
                                     ┌──────────────────────────────┐    │
                                     │ Tier 2B: Loop-Unboxed OSR    │────┘
                                     │ - 7 GP (I64/Bool) + 14 XMM   │
                                     │ - 热循环零标签移位 / 零分配  │
                                     │ - 出口/溢出精确重装箱退优化  │
                                     └──────────────────────────────┘
```

#### 5.1 Tier 0 — Direct `&BodyIr` 零启动解释器

- **目标负载**：`Type.align_of(T)`、`DecideAllocErr(allocator)`、`is_default_allocator`、简单 `const` 常量、默认实参、`inline when` 简单分支等占比 >85% 的极短一次性无环表达式。
- **特性**：直接在 `&BodyIr` 的 `ops`/`data`/`tys`/`extra` 扁平数组上以显式值栈执行，使用完全相同的 64-bit `ComptimeVal` 与 `ComptimeArena`，**0 ns 编译税、0 B 字节码分配**。
- **触发条件与回退规则**：仅当 `body.header.flags` 未置 `HAS_LOOPS`、`body.ops.len() <= 64`、未以可挂起步进模式（`eval_step`）进入、且该 `DeclId` 尚未编译 `ComptimeBc` 时走 Tier 0。一旦同函数被第二次调用（或进入子调用发现 callee 已持有 `ComptimeBc`），立即无缝进入 Tier 1，确保热点逻辑绝不反复走直解释。
- **显式迭代工作栈（防深嵌套递归栈溢出）**：Tier 0 严禁使用 Rust 原生函数递归求值 `BodyIr` 子节点；它使用线程局部复用的显式控制栈 `Vec<EvalTask>`（`EvalExpr(ExprId)` / `FinishOp { expr, op, arity }`）与扁平值栈 `Vec<ComptimeVal>` 顺序驱动，受 `VmBudget::max_steps` 约束，确保极端深嵌套表达式（例如机器生成的 10,000 层嵌套三元表达式）绝不引发 Rust 主线程栈溢出（stack overflow）。

#### 5.2 Tier 1 — 懒编译每 `DeclId` 共享 32-bit `ComptimeBc` + Normalization Continuation

- **编译触发**：函数首次命中 `HAS_LOOPS`、调用次数 `>= 2`、或以可挂起步进模式（`eval_step` / `call_decl_step`）进入时，执行一次微秒级单遍 O(N) 降码并缓存于 `Fcu` 的 `OnceLock<Arc<ComptimeBc>>`。
- **完整 Normalization Continuation 支持**：
  - 当遇到 `HostObserve`（未解推断变量 `MetaId`、待就绪兄弟类型输入、待解析 trait 义务或待冻结声明）时，`ComptimeVm` 打包当前全部调用帧（`Vec<BcActivation>`，每帧含 `Arc<ComptimeBc>`、`pc`、`regs: [ComptimeVal; 32]`、`local_slots: Vec<ComptimeVal>`、`return_dst`）、`ComptimeArena`、`ComptimeSlots`、`VmBudget`、`CodeStore`、闭包与效应处理器栈为自包含 `'static` 的 `SuspendedVmFrame`，停泊于 `UnitElab::GoalQueue`；
  - 依赖就绪后按 `ResumeAction`（`DeliverToReg { dst }` / `RetryInstruction { inst_pc, dst }`）从精确指令 `pc` 继续执行，**绝不重放前半段副作用**；
  - 若在 Tier 2 原生代码中触及 `HostObserve`，原生代码先将全部脏寄存器写回 `regs`/`local_slots`，以 `JitExitKind::HostObserve` 退回 Tier 1，再由 Tier 1 构造与纯 Tier 1 完全同构的 `SuspendedVmFrame`！

**`SuspendedVmFrame` 与 Tier 1 ↔ Tier 2 Trampoline 调度核心数据结构**：

```rust
/// 单个 Tier-1 / Tier-2 兼容调用帧（无裸指针，天然 'static + Send）。
pub struct BcActivation {
    pub bc: Arc<ComptimeBc>,
    pub pc: u32,
    pub regs: [ComptimeVal; 32],
    pub local_slots: Vec<ComptimeVal>,
    /// 调用方帧中接收本帧返回值的目标寄存器编号。
    pub return_dst: u8,
}

/// 挂起恢复动作：区分“直接交付外部结果”与“在原指令 pc 处重新观测”。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResumeAction {
    DeliverToReg { dst: u8 },
    RetryInstruction { inst_pc: u32, dst: u8 },
}

/// 停泊于 UnitElab::GoalQueue 的自包含求值快照（完整移动 ComptimeArena，零拷贝、零悬垂）。
pub struct SuspendedVmFrame {
    pub activations: Vec<BcActivation>,
    pub arena: ComptimeArena,
    pub slots: ComptimeSlots,
    pub budget: VmBudget,
    pub code_store: CodeStore,
    pub effect_handlers: Vec<ActiveEffectHandler>,
    pub wait_on: ObservationGoal,
    pub resume_action: ResumeAction,
}
```

在 Tier 1 主解释循环与 Tier 2 原生入口交汇的 Trampoline 中，控制流遵循极简有限状态机：
1. 若当前帧处于函数入口（`pc == 0`）或命中 `JmpBack` 且 `bc.hotness >= 64`、平台支持 `x86_64` 且 `JIT != Off`，尝试获取 `bc.native_osr`（若已就绪且允许 OSR）或 `bc.native`（按需编译并经 `OnceLock` 原子发布）；
2. 构造栈上 `JitRuntimeCtx`（填入 `regs_ptr`、`slots_ptr`、`consts_ptr`、`steps_remaining`、`hotness_ptr`、`allow_tier2_osr`）并调用 `(native.entry)(&mut ctx, regs.as_mut_ptr(), entry_offset, &mut exit)`；
3. 原生函数返回后，立即将 `ctx.steps_remaining` 同步回 `vm.budget.steps_remaining`，按 `exit.kind` 精确分派：
   - `Finished` / `Return` → 弹出当前激活帧并将 `ComptimeVal(exit.value)` 写入父帧 `return_dst`；
   - `InterpretAt` → 将 `frame.pc = exit.pc as usize`，在 Tier 1 中单步执行该条复杂指令（如 `BigInt` 提升、`ComptimeArena` 分配、`Call*`、`Reflect`、`SlotRefWrite`）后，下一次回边或入口仍可无缝重入 Tier 2；
   - `TierUp` → 触发 Stage 2B 自然循环拆箱编译（若 `CodeCacheFull` 则保持 Stage 2A），随即以 `entry_offset = native_osr.pc_offsets[exit.pc]` 立即切入 Stage 2B；
   - `HostObserve` → 在 `exit.pc` 执行主机观测，若返回 `Pending` 则打包为 `SuspendedVmFrame` 退出；
   - `BudgetExhausted` / `Trap` → 按 `bc.source_map[exit.pc]` 映射回冷 `BodyIr.spans` 并生成确定性 `VmError`。

**Normalization Continuation 挂起/恢复精确时序（含 Tier 2 退回路径）**：

```text
  [1] Tier 2 原生循环执行至 pc=24 (HostObserve: 需要解析未决类型变量 ?T 的 align_of)
       │  原生代码将全部活跃拆箱/脏寄存器重装箱写回 regs[0..32] 与 local_slots[]
       │  写回 steps_remaining；设置 out_exit = { kind: HostObserve, pc: 24, value: 0 }
       ▼
  [2] Tier 1 Trampoline 接收 JitExitKind::HostObserve (pc=24)
       │  向 UnitElab 询问观测结果 → 返回 ObserveStatus::Pending(goal_id)
       │  打包调用栈全部 BcActivation + ComptimeArena (索引无裸指针!) + ComptimeSlots + VmBudget
       │  → 构造 'static SuspendedVmFrame { resume: RetryInstruction { inst_pc: 24, dst: r5 } }
       │  停泊至 UnitElab::GoalQueue，等待 goal_id 满足
       ▼
  [3] UnitElab 推进其他兄弟目标，解出 ?T = [u64; 4] 并唤醒等待队列
       ▼
  [4] ComptimeVm::resume(suspended_frame)
       │  直接恢复调用栈、ComptimeArena 与 VmBudget，从精确指令 pc=24 重试该条 HostObserve
       │  获取 align_of([u64; 4]) = 8usize 写入 r5，继续执行 pc=25..
       │  → 前半段已完成的副作用（如 EmitDiagnostic / SlotRef 写）绝不重放！
```

#### 5.3 Tier 2 — 零 LLVM 轻量 W^X `x86_64` Baseline + Loop-OSR JIT

借鉴 `/home/fin/nessa2/engine/jit/`（`code_cache.rs`、`x86_64.rs`、`tier1.rs`、`tier2.rs`），在 `comptime_vm::jit` 中实现**完全零 LLVM / 零 Cranelift 外部依赖**的自研轻量 `x86_64` JIT（约 2,500–4,000 LOC）：

1. **严格 W^X 有界 `CodeCache`（每 `Fcu` 实例独立拥有）**：
   - 默认可执行内存硬上限 **`16 MiB`**（`DEFAULT_MAX_CODE_BYTES = 16 * 1024 * 1024`，可通过 `LUNA_COMPTIME_JIT_MAX_MB` 配置；模式通过 `LUNA_COMPTIME_JIT=auto|off|baseline|osr` 控制）。
   - **严格 W^X 生命周期**：
     - Unix：`mmap(PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANON)` → 写入机器码 → `mprotect(PROT_READ | PROT_EXEC)` 永久密封；
     - Windows：`VirtualAlloc(PAGE_READWRITE)` → 写入机器码 → `VirtualProtect(PAGE_EXECUTE_READ)` + `FlushInstructionCache`。
     - 内存页在任何时刻**绝不同时具备可写与可执行权限**；密封后的 `ExecutableBuffer` 实现 `Send + Sync`，通过 `OnceLock<Arc<CompiledNativeFn>>` 跨 `Fcu` 所有工作线程无锁并发调用。
   - 当 `CodeCache` 达到 16 MiB 上限时，返回 `JitError::CodeCacheFull` 并优雅退回 Tier 1 执行，**绝不报错中断编译**。

   **`CodeCache` 页级批分配与并发安全证明**：
   为避免每个小函数都执行一次独立的 `mmap`/`mprotect` 系统调用（按 4KB 页对齐会造成严重内部碎片与 TLB 压力），`Fcu` 的 `CodeCache` 采用**分块不可变密封策略**：
   - 每次写入新编译的 Stage 2A / Stage 2B 原生机器码时，在互斥写锁（仅编译路径持有，**执行路径 0 锁**）下校验 `committed_bytes + aligned_len <= max_code_bytes (16 MiB)`；超限直接返回 `Err(JitError::CodeCacheFull)`；
   - 分配粒度以 4KB OS 页（或按 64KB 独立段按需密封）为单位：仅在写入期间该页为 `PROT_READ | PROT_WRITE`；写入与指令缓存刷新完成后立即调用 `mprotect(PROT_READ | PROT_EXEC)` 永久密封，随后将不可变句柄 `Arc<ExecutableBuffer>` 发布到 `ComptimeBc::native` / `native_osr` 的 `OnceLock`；
   - **线程安全证明**：
     1. 任意时刻同一内存页绝不同时处于可写与可执行态（严格满足 Linux SELinux / macOS Hardened Runtime / Windows CFG W^X 安全策略）；
     2. 密封后的机器码段永不修改、永不重定位，因此 `CompiledNativeFn`（内含 `entry_ptr: JitEntryFn`、`pc_offsets: Box<[u32]>` 与持活用的 `Arc<ExecutableBuffer>`）天然满足 `Send + Sync`；
     3. 当 `Fcu` 整体析构时，所有 `Arc<ExecutableBuffer>` 引用计数归零，析构器统一调用 `munmap` / `VirtualFree` 完整归还全部可执行页，确保驻留编译守护进程与重复单元测试零可执行内存泄漏。

2. **双阶段原生编译与热化阈值**：
   - **热化计数规则**：函数入口（`pc == 0`）`hotness += 16`；每条命中的循环回边（`JmpBack` / `offset <= 0`）`hotness += 1`。
   - **Stage 2A — Baseline Native + Instant Loop-OSR（阈值 `hotness >= 64`）**：
     - 整函数单遍发射原生 `x86_64` SysV64 机器码，消除字节码取指/译码/分支预测惩罚；
     - 记录每条字节码指令对应的原生字节偏移表 `pc_offsets: Box<[u32]>`，函数序言读取参数 `rdx = entry_native_offset`，非零时直接 `lea rax, [rip + base]; add rax, rdx; jmp rax`，实现**零开销循环回边即时 OSR 切入**；
     - **内联快速路径**：
       - 57-bit 有符号 `IMM_I64_SMALL`（`low7 == 0x01`）与无符号 `IMM_U64_SMALL`/`IMM_USIZE_SMALL` 加减乘与比较：利用位移后原位运算配合**硬件 `JO`（Overflow Flag）溢出守卫**，溢出瞬间精确跳出至 `JitExit::InterpretAt(pc)` 交由 Tier 1 提升为 `BoxedI64`/`BigInt` 或报确定性溢出错误；
       - `RotatedF64`（`test al, 0b110; jnz`）与 `IMM_F64`（`0x11`）内联 SSE2 `addsd`/`subsd`/`mulsd`/`divsd`/`ucomisd` 并原地 `rol 4` 重新打包；
       - `Bool`（`(raw & !0x80) == 0x19`）、`Load`/`LoadSlot`/`StoreSlot`/`Mov` 与条件跳转直接降为原生指令；
       - `Safepoint` / `JmpBack` 内联扣减 `[r12 + OFF_STEPS_REMAINING]`（`sub qword [r12 + OFF_STEPS_REMAINING], 1; jbe exit_budget`），与 Tier 0/1 保持**逐次完全一致的步数预算扣减**！
   - **Stage 2B — 自然循环拆箱 GP/XMM 特化（阈值 `hotness >= 512`，单函数最大 `MAX_DEOPTS = 8`）**：
     - 经 CFG 可达性分析识别最内层自然数值循环，执行 live-in / 定值分析与标量类型推断（`I64`, `F64`, `Bool`）；
     - 物理寄存器池严格无冲突划分：
       - **7 个专用 GP 寄存器**（`rbx, r8, r9, r10, r11, rsi, rdi`）承载拆箱后的原生 64-bit `i64` / `0|1` `bool`；
       - **14 个专用 SSE2 寄存器**（`xmm0..xmm5, xmm8..xmm15`；保留 `xmm6, xmm7` 为指令级暂存）承载拆箱后的原生 IEEE-754 `f64`；
       - `rax, rcx, rdx` 为暂存寄存器；`rbp, rsp, r12..r15` 固定承载 Trampoline 上下文。
     - 在循环 Preheader 与 OSR 入口发射标签守卫并一次性拆箱，循环体内执行**纯原生无标签整数/SSE2 指令（零移位、零堆分配、零 `ComptimeArena` 写入）**；仅在离开循环、命中 `Safepoint` 预算耗尽或发生 57-bit 溢出 deopt 时将脏寄存器精确重装箱写回 `regs`/`local_slots`（同时递增 `deopt_count`，达 8 次后该循环稳定停留在 Stage 2A Baseline 避免反复抖动）。

#### Stage 2A 与 Stage 2B 原生 `x86_64` 指令序列对照

以内层累加循环中的 `IntAdd r1, r1, r6, sub=I64_CHECKED` 与 `JmpBack` 为例，展示两个原生阶段精确发射的指令序列：

```asm
; ---------- Stage 2A (Baseline Native): 零拆箱原位 57-bit 算术 + JO 溢出守卫 ----------
; r12 = &JitRuntimeCtx, r13 = &regs[0], r14 = &local_slots[0], r15 = &out_exit
mov   rax, [r13 + 1*8]            ; 加载 r1 (ComptimeVal)
mov   rcx, [r13 + 6*8]            ; 加载 r6 (ComptimeVal)
mov   edx, eax
and   edx, 0x7F
cmp   edx, 0x01                   ; 守卫 r1 为 IMM_I64_SMALL
jne   .slow_interpret_pc11
mov   edx, ecx
and   edx, 0x7F
cmp   edx, 0x01                   ; 守卫 r6 为 IMM_I64_SMALL
jne   .slow_interpret_pc11
and   rcx, -128                   ; 剥离低 7 位标签: rcx = (b << 7)
add   rax, rcx                    ; 原位 57-bit 加法: rax = ((a+b) << 7) | 0x01
jo    .slow_interpret_pc11        ; 57-bit 硬件溢出瞬间退回 Tier 1 (升级 BoxedI64 或报错)
mov   [r13 + 1*8], rax            ; 写回 r1

; JmpBack (pc=14): 精确步数扣减 + Stage 2B TierUp 检查
sub   qword [r12 + OFF_STEPS_REMAINING], 1
jbe   .exit_budget_pc14           ; 与 Tier 0/1 逐次完全同口径
mov   rdx, [r12 + OFF_HOTNESS_PTR]
lock  inc qword [rdx]             ; (或线程采样累加) 达 512 且 allow_tier2_osr == 1 时触发 TierUp
jmp   .pc_03                      ; 直接相对跳回循环头

; ---------- Stage 2B (Loop-Unboxed OSR): 热循环体内纯原生寄存器指令 ----------
; Preheader 已完成一次标签守卫与 sar 7 拆箱: rbx = acc (原生 i64), r8 = d (原生 i64)
add   rbx, r8                     ; 单周期原生 64-bit 加法 (循环内零标签移位、零访存!)
jo    .deopt_rebox_pc11           ; 若 64-bit 溢出，重装箱全部脏寄存器后退回 Tier 1 pc=11
; 循环出口处校验 57-bit 范围并一次性重装箱: shl rbx, 7; or rbx, 0x01; mov [r13 + 8], rbx
```

#### Stage 2B 自然循环拆箱规划器算法（Loop-Unboxed OSR Planner）

当 Stage 2A 循环回边将 `ComptimeBc::hotness` 推高至 `>= 512` 且 `deopt_count < MAX_DEOPTS (8)` 时，Tier 1 接收 `JitExitKind::TierUp(pc)`，按以下 6 步轻量确定性管线编译并发布 Stage 2B 原生代码（全过程在 `< 100 µs` 内完成，零 LLVM 调用）：

1. **自然循环边界确认**：利用 `ComptimeBc::loop_headers` 中预采集的回边 `(head_pc, backedge_pc)`，验证该区域构成单入口自然循环（无外部直接跳转切入循环体中段），并收集全部循环出口边集合 `Exits`；
2. **指令白名单与纯度检查**：扫描 `[head_pc ..= backedge_pc]`：允许拆箱加速的指令集涵盖 `IntAdd/Sub/Mul/Neg`、`BitAnd/Or/Xor/Not/Shl/Shr/UShr`、`FloatAdd/Sub/Mul/Div/Neg`、`CmpEq/Ne/Lt/Le/Gt/Ge`、`Not`、`Mov`、`Load`、`LoadSlot/StoreSlot` 与 `Jmp/JmpIf/JmpIfNot/JmpBack`；若循环体内部包含非内联调用（`Call*`）、`HostObserve`、`Reflect`、`Effect*` 或 `Arena` 分配，允许该循环保留在 Stage 2A Baseline，或在调用点前执行局部溢出回写而不强行拆箱；
3. **定值与单态标量类型推断（`I64` / `F64` / `Bool`）**：沿循环体做不动点数据流迭代，为每个循环内活跃的虚拟寄存器与 `local_slots` 推导唯一物理类型（`UnboxedKind::I64`、`UnboxedKind::F64` 或 `UnboxedKind::Bool`）；若同一虚拟寄存器在不同路径上可能承载混合类型（如有时是 `I64` 有时是 `ArenaHandle`），自动将其排除在拆箱集合外，退回带标签访存；
4. **零冲突物理寄存器分配**：
   - 将按循环内引用频次排序的前 7 个 `I64`/`Bool` 活跃变量映射到专用 GP 池 `{rbx, r8, r9, r10, r11, rsi, rdi}`；
   - 将前 14 个 `F64` 活跃变量映射到专用 XMM 池 `{xmm0..xmm5, xmm8..xmm15}`；
   - 超出池容量的变量保留在栈帧溢出区或 `regs[]` 中，确保永远不与 Trampoline 固定寄存器（`rbp, rsp, r12, r13, r14, r15`）或暂存寄存器（`rax, rcx, rdx, xmm6, xmm7`）冲突；
5. **Preheader 与 OSR 切入守卫发射**：
   - 对全部 `live-in` 变量生成一次性类型守卫与拆箱序列：
     - `I64`：`mov rax, [r13 + r*8]; mov edx, eax; and edx, 0x7F; cmp edx, 0x01; jne .osr_bailout; sar rax, 7; mov <gp>, rax`；
     - `F64`：`mov rax, [r13 + r*8]; test al, 0b110; jz .check_imm_f64; ror rax, 4; movq <xmm>, rax`；
     - `Bool`：`mov rax, [r13 + r*8]; mov edx, eax; and edx, !0x80; cmp edx, 0x19; jne .osr_bailout; shr rax, 7; and eax, 1; mov <gp>, rax`；
   - 只要任一守卫失败，在**尚未修改任何状态**的前提下直接跳 `.osr_bailout` 返回 `JitExitKind::InterpretAt(head_pc)`；
6. **精确重装箱出口与 `MAX_DEOPTS = 8` 滞回锁止**：
   - 在每条正常循环出口、`Safepoint` 预算耗尽出口、以及算术溢出（`JO`）或 57-bit 范围越界出口，为所有被修改（dirty）的物理寄存器发射精确重装箱代码：
     - `I64` 校验是否仍落在 57-bit 区间 `[-(1<<56), (1<<56)-1]`（`mov rax, <gp>; shl rax, 7; sar rax, 7; cmp rax, <gp>; jne .rebox_via_tier1`）；在范围内则直接 `shl <gp>, 7; or <gp>, 0x01; mov [r13 + r*8], <gp>`，越界则通过 `InterpretAt` 交由 Tier 1 精确构造 `ArenaObj::BoxedI64`；
     - `F64` 执行 `movq rax, <xmm>; rol rax, 4; test al, 0b110; jnz .store_rot`，对极罕见 `|x| < 2^-511` 回落 `IMM_F64` 或交 Tier 1 构造 `BoxedF64`；
   - 每次因非正常退优化离开 Stage 2B 时原子递增 `ComptimeBc::deopt_count`；一旦达到 `MAX_DEOPTS = 8`，该函数的 `allow_tier2_osr` 永久清零，稳定运行于 Stage 2A Baseline，彻底杜绝病理性反复编退（deopt thrashing）。

3. **Trampoline ABI、`JitRuntimeCtx` 与精确 `JitExit` 退回协议**：

```rust
/// 原生 JIT 函数入口签名（x86_64 SysV64 ABI）：
/// rdi = ctx (*mut JitRuntimeCtx) -> 固定入 r12
/// rsi = regs_ptr (*mut u64, 32 x ComptimeVal) -> 固定入 r13
/// rdx = entry_native_offset (0 = 函数入口 pc=0; 非 0 = OSR 切入点)
/// rcx = out_exit (*mut JitExit) -> 固定入 r15
/// （r14 在序言中从 [r12 + OFF_SLOTS_PTR] 加载为 local_slots 基址）
pub type JitEntryFn = unsafe extern "sysv64" fn(
    ctx: *mut JitRuntimeCtx,
    regs: *mut u64,
    entry_native_offset: u64,
    out_exit: *mut JitExit,
);

#[repr(C)]
pub struct JitRuntimeCtx {
    pub regs_ptr: *mut u64,
    pub slots_ptr: *mut u64,
    pub slots_len: usize,
    pub consts_ptr: *const u64,
    pub consts_len: usize,
    /// 当前剩余步数预算指针/内联槽（Safepoint 原地递减，与 VmBudget 精确同步）。
    pub steps_remaining: u64,
    /// 指向 ComptimeBc::hotness 的原子计数地址（Stage 2A 回边递增并检查 >= 512）。
    pub hotness_ptr: *const AtomicU64,
    /// 是否允许从 Stage 2A 触发 TierUp 到 Stage 2B（1 = 允许，0 = 已达上限或配置禁用）。
    pub allow_tier2_osr: u8,
    pub _pad: [u8; 7],
}

#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JitExitKind {
    /// 正常顺序执行至指令流末尾。
    Finished = 0,
    /// Return / ReturnUnit 结束，`value` 持有 64-bit 原始 ComptimeVal。
    Return = 1,
    /// 精确退回 Tier 1 在 `pc` 处继续解释（覆盖 BigInt 溢出提升、ComptimeArena 分配、
    /// 反射 meta.*、BuildNominal、函数/效应调用、SlotRef 复杂投影及 Stage 2B 循环 deopt）。
    InterpretAt = 2,
    /// Stage 2A 循环回边越过 512 阈值；Tier 1 编译/获取 Stage 2B 并在 `pc` 处即时 OSR。
    TierUp = 3,
    /// 遇到 HostObserve；Tier 1 在 `pc` 处执行观测并在需要时构造 SuspendedVmFrame 挂起。
    HostObserve = 4,
    /// Safepoint 扣减步数归零；Tier 1 以 source_map[pc] 发出确定性 StepBudgetExhausted 诊断。
    BudgetExhausted = 5,
    /// 算术除零/移位越界/RejectPtr/MatchFail 等陷阱；Tier 1 在 `pc` 处生成精确 VmError。
    Trap = 6,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct JitExit {
    pub kind: u32,
    pub pc: u32,
    pub value: u64,
}
```

**JIT 模式与状态转换矩阵**：

| 环境变量 / 强制模式 | 允许执行的 Tier | OSR / TierUp 行为 | 典型用途 |
|---|---|---|---|
| `LUNA_COMPTIME_JIT=auto`（默认） | Tier 0 + Tier 1 + Stage 2A + Stage 2B（`x86_64`） | `hotness >= 64` 升 2A，`>= 512` 且 `deopt < 8` 升 2B；`CodeCacheFull` 自动回退 Tier 1 | 生产编译默认配置 |
| `LUNA_COMPTIME_JIT=off` | Tier 0 + Tier 1 | 禁用全部原生代码发射与 `mmap` | 非 `x86_64`、安全沙箱、差分验证基线 |
| `LUNA_COMPTIME_JIT=baseline` | Tier 1 + Stage 2A | `allow_tier2_osr = 0`，强制验证 Stage 2A | Stage 2A 专项回归与差异对比 |
| `LUNA_COMPTIME_JIT=osr` | Tier 1 + Stage 2A + Stage 2B（低阈值） | 激进触发 Stage 2B 拆箱与 deopt 路径 | Stage 2B 循环拆箱与重装箱差分测试 |

#### 5.4 跨平台兼容与 `Tier0 == Tier1 == Tier2` 确定性等价契约

- **非 `x86_64` 平台**：整个 `comptime_vm::jit` 原生发射模块由 `#[cfg(all(target_arch = "x86_64", any(unix, windows)))]` 门控；在 `aarch64`（Apple Silicon / ARM Linux）、RISC-V 等平台上干净地运行 Tier 0 + Tier 1，零平台依赖报错。
- **硬性等价契约（`Tier0 == Tier1 == Tier2`）**：
  - 对任意合法或非法 Flurry comptime 程序，四种强制执行模式（`Tier0Only`、`Tier1Only`、`JitBaseline`、`JitOsr`）必须产出：
    1. 逐比特一致的最终 `TermId`（含精确 `NaN` 负载、`±0.0`、任意精度 `Integer`、精确 `DecimalFloat`、`BitVec`、名义/匿名聚合）；
    2. 逐项一致的 `DepGraph` 依赖边与 `StagedSynthDefs` 合成结果；
    3. 逐项一致的 `VmError` 种类、触发位置 `SourceRange` 及预算耗尽行为（相同 `max_steps` 与 `max_arena_bytes` 阈值下结果一致）；
    4. 完全等价的 `SuspendedVmFrame` 挂起序列与副作用次数（永不因 JIT 退回重放已完成副作用）。

**差分等价验证预言机（Differential Oracle）**：
测试套件中所有 comptime 语义用例、边界溢出用例（如 `(1i64 << 56) - 1 + 1`、`i64.MIN / -1`、`-0.0` vs `+0.0`、自定义 NaN payload、`BitVec` 跨字移位、`BigInt` 循环、预算刚好耗尽 `max_steps = N`）均通过统一的 `assert_all_tiers_identical!(program)` 宏自动在四种模式下运行并逐比特比对上述 4 项输出，防止任何仅在某一个 Tier 上暴露的静默语义漂移。

---

### 6. 直连 `PerThread<'fcu>` 按需解析与自动 `DepGraph` 记账

`ComptimeVm` 直接借用 `pt: &mut PerThread<'fcu>` 与求值局部 `ComptimeArena`（来自 [02-fcu-and-concurrency.md](./02-fcu-and-concurrency.md)）：

```rust
pub struct ComptimeVm<'pt, 'fcu> {
    pub pt: &'pt mut PerThread<'fcu>,
    /// 当前正在 elaboration 的外层 AnalUnit（所有 ensure_* 自动向其记入 DepGraph 边）。
    pub owner_unit: AnalUnit,
    /// 当前求值预算（max_arena_bytes / max_steps / max_call_depth / max_synth_defs）。
    pub budget: VmBudget,
    /// 求值局部可回收 Arena（循环零 SemanticPool 污染；求值结束 O(1) reset 回收）。
    pub arena: &'pt mut ComptimeArena,
    /// 单元局部可变槽（无指针值引用语义）。
    pub slots: ComptimeSlots,
    /// 单元局部合成声明暂存区（事务性：失败回滚不污染 Fcu）。
    pub staged_synth: &'pt mut StagedSynthDefs,
    /// 单元局部诊断收集（按确定性顺序汇总至 owner_unit）。
    pub diagnostics: &'pt mut Vec<EmittedDiagnostic>,
    /// 隐式调用点上下文（仅含 ImplicitQuery 时非空；非空时禁用纯记忆化）。
    pub implicit_call_site: Option<ImplicitCallSite>,
    /// 当前活跃调用栈（同时支撑 Tier 0 与 Tier 1/2 帧及 SuspendedVmFrame 快照）。
    frames: Vec<VmFrame>,
    /// 当前调用是否仍满足纯记忆化条件（遇到任何副作用/隐式查询/不可冻结输入即置 false）。
    allow_memoize: bool,
}
```

#### 6.1 每类跨声明操作的零拷贝按需解析路径与自动 `DepGraph` 边

| VM 遇到操作 | 调用的 `PerThread<'fcu>` 查询 | 自动记录的 `DepGraph` `Dependee` | 避免的旧开销 |
|---|---|---|---|
| 调用 `comptime fn` (`decl`) | `pt.ensure_decl_sig(decl)` + `pt.ensure_comptime_body(decl)` | `Dependee::DeclSig(decl)` + `Dependee::FnBody(decl)` | 消灭 `required_source_closure` + `clone_function` |
| 读取顶层 `const` (`decl`) | `pt.ensure_const_val(decl)` | `Dependee::ConstVal(decl)` | 消灭重复常量求值与闭包收集 |
| 读取名义结构体/枚举字段 (`meta.*` / `NominalType`) | `pt.ensure_nominal_header(decl)` | `Dependee::NominalHeader(decl)` | 消灭全包 `structs`/`enums` 快照克隆 |
| 查询 `size_of` / `align_of` / `field_offset_of` | `pt.ensure_nominal_layout(decl)` | `Dependee::NominalLayout(decl)` | 消灭 `sync_nominal_layouts` + 全包布局重算 |
| Trait 方法派发 / `AssociatedValue` | `pt.resolve_trait_impl(trait_id, head, args)` + `pt.ensure_trait_assoc(impl_id, member)` | `Dependee::ImplSet(trait_id, head)` + `Dependee::TraitAssoc(impl_id, member)` | 消灭 `required_trait_world`（旧 124 万次 `Vec<Term>::clone`） |
| 读取定义属性 (`DefinitionAttributes` / `StructFieldAttributes`) | `pt.ensure_decl_attrs(decl)` | `Dependee::DeclAttrs(decl)` | 消灭 `attribute_demands` 回调闭包与整表克隆 |
| 展开类型别名 (`CheckTypeAlias`) | `pt.ensure_alias_contract(decl)` | `Dependee::DeclSig(decl)` | 消灭 `alias_contracts.values_snapshot()` |
| `BoundedStackBytes(fn_val)` | `pt.ensure_fn_verify(target)`（读取 `FnVerificationSummary.stack_bytes`） | `Dependee::FnSummary(target)` | 消灭 `retain_bounded_stack_targets` 整闭包克隆 |
| 循环依赖检测 | `pt` 的单飞等待边图（见 [02-fcu-and-concurrency.md](./02-fcu-and-concurrency.md)） | — | 跨线程确定性循环诊断，绝不死锁 |

> **关键不变量**：`ComptimeVm` 从不绕过 `pt.ensure_*()` 直接偷读未完成的 `Fcu` 表。任何跨声明读取都经由 `PerThread<'fcu>` 单飞进入，因此：
> 1. 增量依赖图 `DepGraph` **自动 100% 完备**（不会遗漏任何 comptime 触发的隐藏依赖）；
> 2. 多线程下 `threads=1` 与 `threads=N` 观测到完全相同的冻结结果。

#### 6.2 单飞按需查询的传递依赖记账与跨线程无死锁循环诊断

在旧架构中，comptime 求值常因“间接读取另一个模块的 `const` 或 `meta.fields(T)`”导致两类致命缺陷：一是增量构建漏掉传递依赖（修改 `T` 的字段后调用方未重检），二是并发模式下两个常量循环依赖（`const A = B + 1; const B = A + 1;`）引发互斥锁死锁或随机竞态报错。

`ComptimeVm v2` 通过 `PerThread<'fcu>` 彻底消除这两类缺陷：

1. **嵌套帧与传递依赖栈**：
   - 当 `owner_unit = FnBody(foo)` 调用 `comptime fn bar()`，而 `bar()` 内部又读取 `const K` 并查询 `Type.size_of(Header)` 时，每一次 `pt.ensure_*()` 都会把对应的 `Dependee`（`DeclSig(bar)`、`FnBody(bar)`、`ConstVal(K)`、`NominalLayout(Header)`）推入当前 `PerThread` 的活跃依赖收集器；
   - 若 `bar()` 本身是 `pure comptime fn`，其帧入口会开启一个子依赖窗口，退出时把子窗口中记录的全部 `Dependee` 规范化、去重并驻留为 `DepSliceId` 存入 `MemoizedCallEntry.deps`，同时合并进外层 `owner_unit` 的依赖集合；
   - 后续另一个函数 `baz()` 命中 `bar()` 的 `MemoizedCall` 缓存时，无需重跑 `bar()`，只需 O(D) 把 `entry.deps` 批量并入 `baz()` 的 `DepGraph`——因此修改 `Header` 的内存布局后，`baz()` 依然能被增量引擎 100% 精确标脏！
2. **细粒度依赖边界（Header vs Layout vs Body）**：
   - 仅读取结构体字段名（`meta.field_names(S)`）只注册 `Dependee::NominalHeader(S)`；修改 `S` 的方法体不会令其失效；
   - 仅查询 `Type.size_of(S)` 注册 `Dependee::NominalLayout(S)`；修改 `S` 的文档属性或无关方法体同样不会令其失效；
   - 仅查询 `BoundedStackBytes(f)` 注册 `Dependee::FnSummary(f)`，消费方只依赖 `FnVerificationSummary` 中的 64–128 B 摘要证书，而不必把 `f` 的整个 `BodyIr` 常驻内存。
3. **跨线程确定性循环检测**：
   - 假设线程 1 正在求值 `const A` 并调用 `pt.ensure_const_val(B)`，同时线程 2 正在求值 `const B` 并调用 `pt.ensure_const_val(A)`。
   - `PerThread` 的 Single-Flight 调度器在挂起等待前在全局等待有向图（Wait-For Graph）中登记 `A -> B` 与 `B -> A`，即时检测到环路并按规范化 `DeclId` 字典序选取最小环首输出完全相同的循环依赖诊断（`CycleDiag(A -> B -> A)`），彻底保证 `threads=1` 与 `threads=N` 诊断顺序与文本逐字节一致且永不死锁。

---

### 7. `SemanticPool` 跨线程纯 Comptime 记忆化（`Key::MemoizedCall`）

#### 7.1 记忆化键与存储结构

在 `SemanticPool`（[01-semantic-pool.md](./01-semantic-pool.md)）与 `Fcu::ComptimeMemoTable` 中引入统一纯调用记忆化项（严格遵守**边界驻留契约**：仅在查表/写表边界调用 `freeze_to_term`，调用体内部所有临时值仍留在 `ComptimeArena` 并在出口立即回收）：

```rust
/// 存入 SemanticPool 的规范化记忆化键（仅用于 pure comptime fn + 封闭不可变实参）。
pub struct MemoizedCallKey {
    /// 被调 comptime 函数声明 ID（已过相位与纯度检查）。
    pub func: DeclId,
    /// 实参规范化 `TermId` 列表（`SemanticPool` 中的 `SliceId`；含类型实参与值实参）。
    pub args: SliceId,
    /// 目标布局指纹标签（0 = 目标无关；非 0 = 目标敏感，用于 size_of/align_of/usize 依赖）。
    pub target_tag: u16,
    /// 保留标志位（如 ABI / 特殊模式位）。
    pub flags: u16,
}

/// 记忆化表条目（原子发布，跨全部工作线程无锁并发读）。
pub struct MemoizedCallEntry {
    pub result: TermId,
    /// 该次求值消耗的步数（命中时仍按原成本扣减调用方 budget，守住确定性预算语义！）。
    pub steps_spent: u32,
    /// 该次纯调用传递访问的 `Dependee` 切片（命中时直接批量合并进当前 owner_unit 的 DepGraph，
    /// 保证增量编译不会因命中缓存而丢失传递依赖！）。
    pub deps: DepSliceId,
}
```

#### 7.2 严格的纯度与缓存准入栅栏

仅当以下**全部条件**同时满足时，才查询并写入 `MemoizedCall`：
1. `func` 声明为 `pure comptime fn`（非纯 `comptime fn` **绝不**走记忆化，遵循[阶段冻结与求值边界](../staging-and-freezing.md)：“需要发生的调用不能因上次返回了相同值而跳过”）；
2. 全部实参均可经 `freeze_to_term` 冻结为规范 `TermId`（无 `SlotRef`、无 `Code`、无 `AbstractParam`、无未替换的自由 `MetaId`）；
3. `implicit_call_site.is_none()`（不依赖调用方行号/文件/Span）；
4. 执行期间 `allow_memoize` 保持 `true`（未触发 `EmitDiagnostic`、`BuildStruct`/`BuildNewtype`/`BuildEnum`、`PublishLocalDef`、`ImplicitQuery`）；
5. 返回值成功通过 `freeze_to_term` 冻结为闭 `TermId`，且求值无错误退出；
6. 目标敏感性自动追踪：若求值期间触及 `TypeLayout` 或 target-dependent `usize`/`isize` 转换，则 `target_tag = fcu.target_tag()`，否则 `target_tag = 0`（目标无关结果可跨目标复用）。

#### 准入栅栏反例与命中重放协议

为了防止缓存悄悄破坏 Flurry 的语言语义，下表逐一说明违反任一栅栏时的精确行为与反例：

| 违反条件 | Flurry 反例场景 | 必须采取的行为 | 若错误记忆化的灾难后果 |
|---|---|---|---|
| 非 `pure` 声明 | `comptime fn emit_note(x: u32) -> u32 { ... }` | 直接跳过 `MemoizedCall` 查表与写表 | 第二次调用被跳过，丢失本应发生的编译期诊断或构造动作 |
| 实参含 `SlotRef` / `Code` / `AbstractParam` | `c.bump(1)`（`self` 为值引用）或开放泛型中 `f(T)` | 仅走当前求值帧，不写入 `MemoizedCall` | 跳过 `self` 原地修改或将开放形参误缓存为封闭结果 |
| `implicit_call_site.is_some()` 或触发 `ImplicitQuery` | 读取调用点源文件名、行号或 `Span` | `allow_memoize = false`，跳过写表 | 后一调用点错误继承前一调用点的行号与源码位置 |
| 触发 `EmitDiagnostic` / `BuildNominal` / `PublishLocalDef` | 在 `comptime fn` 中合成结构体或发出警告 | `allow_memoize = false`，跳过写表 | 第二处调用丢失合成声明或警告输出 |
| 求值以 `VmError` / `CompileError` 退出 | 触发 `compile_error(...)` 或除零 | 不写入 `MemoizedCall` | 后续携带不同调用栈的诊断丢失精确调用位置回溯 |
| 目标相关查询 (`size_of` / `align_of` / `usize`) | `pure comptime fn word_bytes() -> usize = Type.size_of(usize);` | 以 `target_tag = fcu.target_tag()` 写入（交叉编译不同目标隔离） | `x86_64` 缓存的 `8` 污染 `wasm32` / `rv32` 的 `4` |

**缓存命中时的三步严格重放协议**：
当 `MemoizedCall` 在无锁并发分片表中命中 `entry: &MemoizedCallEntry` 时，VM 绝不是简单地“直接返回 `entry.result`”，而是必须原子地完成以下三步：
1. **步数预算同步扣减**：`vm.budget.consume_steps(entry.steps_spent)?`；若调用方剩余步数不足，立即报 `VmError::StepBudgetExhausted`——由此保证无论某次调用是冷执行还是热命中，程序是否越过 `max_steps` 预算完全确定，不因并行线程调度先后（谁先预热缓存）产生非确定性通过/失败！
2. **传递依赖批量注入**：`pt.record_dep_slice(owner_unit, entry.deps)`，将该纯调用内部访问过的全部 `Dependee` 边完整并入当前 `owner_unit` 的 `DepGraph`；
3. **目标敏感性向上传播**：若命中的条目具有 `target_tag != 0`，同时将当前外层正在执行的父调用也标记为 target-sensitive，防止外层纯函数错误地以 `target_tag = 0` 缓存目标相关结果。

#### 7.3 自定义 `ComptimeEq` / `ComptimeHash` 类型的无痛兼容

原 `comptime_executor` crate 的存在理由之一是“不能盲目用 Rust 相等替代用户自定义的 `pure comptime trait ComptimeEq`/`ComptimeHash`”。在新架构中：
- **快速路径（>99.9% 调用）**：所有内置类型（`Type`、标量、`Integer`、`Float`、`BitVec`、`str`、`Symbol`、`Tuple`、`meta.List`、普通结构化名义类型）的 `ComptimeEq` 与 `SemanticPool` 的规范化 `TermId` 结构相等一致——直接 O(1) 命中 `Key::MemoizedCall { func, args, target_tag }`，**完全无需重入 VM**！
- **自定义等价慢路径（仅当某实参类型实现了非派生自定义 `ComptimeEq`）**：`TermId` 相等严格强于等价关系（自反性保证 `a ==_struct b => a ==_ComptimeEq b`），因此 `TermId` 命中**永远安全**；仅当 `TermId` 未命中且用户显式要求按自定义 `ComptimeEq` 合并缓存桶时，才在 `comptime_vm::memo` 内按 `ComptimeHash` 查二级桶并调用 `ComptimeVm` 比对 `ComptimeEq`（附带 `forming_key` 重入保护，彻底取代独立的 `comptime_executor` crate）。

**`forming_key` 重入保护细节**：
当 `ComptimeEq` 或 `ComptimeHash` 的自定义实现内部又递归调用了同一族 `pure comptime fn` 时，若不对正在构造的键设置重入保护，二级桶查找会陷入无限递归。`comptime_vm::memo` 在当前 `PerThread` 栈上维护轻量 `SmallVec<[(DeclId, u64); 8]>` 的 `forming_keys` 集合：在执行 `ComptimeHash` / `ComptimeEq` 比对期间，若发现重入同一 `(func, hash)`，立即跳过二级桶合并并直接执行求值，既保证终止性又保持 100% 线程局部零锁。

**二级查表与重入保护参考流程（`comptime_vm::memo`）**：

```rust
pub fn lookup_or_eval_pure(
    vm: &mut ComptimeVm<'_, '_>,
    func: DeclId,
    frozen_args: SliceId,
    has_custom_comptime_eq: bool,
) -> Result<ComptimeVal, VmError> {
    let target_tag = vm.pt.fcu.target_tag();

    // 1) 快速路径（>99.9% 调用）：先查目标无关 (tag=0)，再查目标相关 (tag=target_tag)
    if let Some(entry) = vm.pt.fcu.memo.get_fast(func, frozen_args, 0)
        .or_else(|| vm.pt.fcu.memo.get_fast(func, frozen_args, target_tag))
    {
        vm.budget.consume_steps(entry.steps_spent)?;
        vm.pt.record_dep_slice(vm.owner_unit, entry.deps);
        if entry.target_sensitive {
            vm.mark_target_sensitive();
        }
        return Ok(ComptimeVal::term(entry.result));
    }

    // 2) 自定义 ComptimeEq/ComptimeHash 慢路径（附带线程局部 forming_keys 重入守卫）
    if has_custom_comptime_eq {
        let custom_hash = vm.eval_comptime_hash_args(frozen_args)?;
        if vm.pt.enter_forming_key(func, custom_hash) {
            let _guard = FormingKeyGuard::new(vm.pt, func, custom_hash);
            if let Some(entry) = vm.lookup_custom_eq_bucket(func, custom_hash, frozen_args)? {
                vm.budget.consume_steps(entry.steps_spent)?;
                vm.pt.record_dep_slice(vm.owner_unit, entry.deps);
                return Ok(ComptimeVal::term(entry.result));
            }
        }
    }

    // 3) 未命中：开启子依赖与步数窗口执行纯求值，出口按准入栅栏原子发布
    vm.eval_and_publish_memo(func, frozen_args, has_custom_comptime_eq)
}
```

```flurry
-- 示例：仅当实参类型提供非派生自定义 ComptimeEq/ComptimeHash 时，才进入二级慢路径
struct Rational {
    num: i64,
    den: i64,
}

-- 例如 1/2 与 2/4 拥有不同的规范 TermId，但自定义 ComptimeEq 将二者视为等价
pure comptime fn normalize_ratio(r: Rational) -> i64 {
    r.num / r.den
}
```

上述双层查表机制在 `TermId` 命中时做到 **~15 ns 零 VM 重入**，又在极少数自定义语义等价类型上完整保留用户定义的 `ComptimeEq`/`ComptimeHash` 契约，从而以约 80 行模块代码彻底取代旧的 274 行单线程 `comptime_executor` crate。

#### 7.4 与 Allocator 运行时依赖范式的协同效应

在 Flurry 的标准容器（`Vec`、`String`、`JsonDoc` 等采用运行时依赖 allocator 范式的容器）中，每个分配型方法签名都调用：
- `std.mem.Id<allocator>`
- `std.mem.is_default_allocator(allocator)`
- `std.mem.DecideAllocErr(allocator)`

以标准库 `Vec.push` 的真实 Flurry 签名为例：

```flurry
-- 运行时依赖类型 allocator 范式：默认全局分配器零 AllocErr 且零存储开销
struct Vec
where
    T,
    .A: Type = std.mem.DefaultAllocator,
    requires A :- std.mem.Allocator,
    quote .allocator: lift *A = std.mem.DefaultAllocator.default,
{
    ptr: ?*T,
    len: usize,
    cap: usize,
}

impl Vec<T, .A = A, .allocator = allocator> where T, A: Type, requires A :- std.mem.Allocator, quote allocator: lift *A {
    pub fn push(*self, value: T) -> !std.mem.DecideAllocErr(allocator) void {
        -- 内部使用 std.mem.deliver_alloc<allocator>(...) 交付：
        -- 默认分配器路径 OOM 时经 builtin.control.runtime_abort() 中止，错误行消去为 ![] void 即 void；
        -- 自定义分配器路径保留 ![AllocErr] void。
        let _ = (self, value);
    }
}
```

配合 [01-semantic-pool.md](./01-semantic-pool.md) 的 `Hole(u16)` 规范化：
- 对于默认分配器 `std.mem.DefaultAllocator.default`，全局全工程仅有唯一 `TermId`，`DecideAllocErr(default)` 在全进程全线程**只执行 1 次**（返回空错误行 `[]`），后续数万次调用全部在 **~15 ns 内 O(1) 命中 `MemoizedCall`**；
- 对于任意用户函数中的自定义局部 allocator（例如 `let arena = BumpAllocator.new(); var v: Vec<u32, .A = BumpAllocator, .allocator = arena.ref>`），其 `TypeRef.core` 中的运行时依赖位置统一规范化为 `Hole(0)`，对应 `Id<Hole(0)> != Id<DefaultAllocator.default>`，`DecideAllocErr(Hole(0))` 同样跨全工程所有不同调用点的自定义 allocator **只执行 1 次**，直接命中 `![AllocErr]`！
- 这单独一项就消灭了 `complex/flurry` 中超过 **70%** 的旧 `prepare_required_root` 调用！

```text
全工程 35,000 次容器方法签名检查中的 DecideAllocErr 求值折叠对比：

旧架构 (RequiredWorldEpoch + 局部 RuntimeId 未归一):
  每次新 struct/impl 增长清空 PreWorldPureMemo → 触发 ~18,000+ 次迷你 nir::Package 重建!

新架构 (SemanticPool Hole(0) 规范化 + Key::MemoizedCall):
  1) 默认分配器路径: DecideAllocErr(DefaultAllocator.default) ──► 全进程计算 1 次 → []
     后续 ~28,000 次调用全部 ~15 ns O(1) 命中!
  2) 自定义分配器路径: DecideAllocErr(Hole(0))                ──► 全进程计算 1 次 → [AllocErr]
     后续 ~7,000 次不同调用点全部 ~15 ns O(1) 命中!
```

---

### 8. 反射（`meta.*`）、类型合成（`Build*` / `PublishLocalDef`）与 CMTT（`quote` / `splice`）

#### 8.1 反射内建（`meta.*`）

所有 26 个 `ReflectUnary`、6 个 `ImplicitQuery`、7 个 `EnumStructure`、`TypeLayout`、`TypeId`、`TypeName`、`StructFieldType`、`VariantFieldType` 等操作全部直接调用 `pt.ensure_*()` 读取 `Fcu` 的冻结只读表：
- `StructFieldTypes(T)` / `StructFieldNames(T)` → `pt.ensure_nominal_header(decl)`，按实参在 `ComptimeArena` 中构造临时 `List`（若需跨边界再冻结为 `TermId`，循环反射遍历 `meta.fields(T)` 同样对 `SemanticPool` 零污染！）；
- `TypeLayout(size_of | align_of | stride_of | bit_width_of | field_offset_of, T)` → `pt.ensure_nominal_layout(decl)` 并直接以 64-bit `IMM_USIZE_SMALL` 返回，同时标记当前调用为 target-sensitive；
- `DefinitionAttributes(T)` / `StructFieldAttributes(T)` / `EnumVariantAttributes(T)` → `pt.ensure_decl_attrs(decl)`；
- `StructFieldSpans(T)` / `DeclarationSpan(T)` → 读取冷表 `Fcu.decl_spans[decl]`（仅在真正求值该反射操作时按需触页）。

**循环反射零 `SemanticPool` 污染示例**：
在派生序列化器或校验结构体对齐时，Flurry 代码常使用 `comptime` 循环遍历 `meta` 反射列表：

```flurry
-- 反射遍历结构体字段布局：循环内 List/字符串均停留在 ComptimeArena，对 SemanticPool 0 写入
pure comptime fn total_field_bytes(T: Type) -> usize {
    let field_tys = meta.struct_field_types(T);
    let n = field_tys.len();
    var sum: usize = 0;
    var i: usize = 0;
    while i < n {
        let fty = field_tys[i];
        sum = sum + Type.size_of(fty);
        i = i + 1;
    }
    sum
}
```

执行路径：`meta.struct_field_types(T)` 调用 `pt.ensure_nominal_header(decl)`（自动登记 `Dependee::NominalHeader(decl)`）并在 `ComptimeArena` 的 `val_slab` 构造临时 `ArenaObj::List`（元素均为 `IMM_TERM_ID`）；循环内每次 `Type.size_of(fty)` 触发 `pt.ensure_nominal_layout`（自动登记对应字段类型的 `Dependee::NominalLayout`）并设置 target-sensitive；返回 `sum` 后经 `freeze_to_term` 驻留单个 `usize` 常量并调用 `arena.reset()` 瞬间释放临时列表。

#### 8.2 事务性类型合成（`BuildStruct` / `BuildNewtype` / `BuildEnum` / `PublishLocalDef` / `derive`）

旧架构通过全局递增游标 `definition_identities` 直接修改 `Checker.structs`/`enums`/`implementations`，导致并发竞态、无法投机回滚、且每次修改就炸掉 `RequiredWorldEpoch`。

新架构采用**单元暂存 + 内容寻址确定性发布**：
1. **内容寻址合成身份 (`SynthDeclKey`)**：
   ```rust
   pub struct SynthDeclKey {
       pub owner_unit: AnalUnit,         // 发起合成的确定性 AnalUnit
       pub site_seq: u32,                // 本单元内确定性递增序号（与线程调度完全无关！）
       pub kind: SynthDeclKind,          // Struct | Newtype | Enum | LocalImpl | LocalFn
       pub canonical_hash: Hash128,      // 规范化描述（名称、字段名与 TermId、变体、捕获 TermId）的 128-bit 哈希
   }
   ```
2. **单元局部暂存（`StagedSynthDefs`）**：
   - `Op::BuildNominal` 与 `Op::PublishLocalDef` 在 `UnitElab` 局部的 `StagedSynthDefs` 中完成描述验证、字段/变体合法性检查与布局预计算，分配局部暂存句柄；
   - 在本 `ComptimeVm` 调用内部，后续反射或构造指令优先查 `staged_synth` 再回退查 `Fcu`（支持同一 comptime 函数内“先合成 struct，紧接着对其反射或构造”）；
   - **免费事务回滚**：若所在投机候选探测失败（`LocalUndoLog`）或 comptime 求值中途 `CompileError` / 预算耗尽，直接丢弃 `StagedSynthDefs`，对全局 `Fcu` **零污染**！
3. **原子提交与增量依赖**：
   - 仅当外层 `AnalUnit` 成功冻结提交时，`pt.commit_staged_synth_defs(owner_unit, staged)` 将其按 `SynthDeclKey` 确定性注册进 `Fcu.synth_decls`（带 `OnceLock` 幂等去重）并把合成的 `impl` 发布至当前包增量 `ImplIndex`；
   - 若上游增量重建产出相同 `SynthDeclKey`，`DeclId` 与 `TermId` 保持稳定，下游零连环失效。

#### 事务性合成与投机回滚全流程追踪

```text
  UnitElab::elaborate_unit(owner_unit)
       │
       ├──► 进入投机重载/Trait 候选探测: undo_mark = local_undo.checkpoint()
       │      │
       │      ├──► ComptimeVm 执行 BuildNominal(Struct, packet)
       │      │      ├─ 校验预算: staged_synth.len() < budget.max_synth_defs (4096)
       │      │      ├─ 冻结字段类型与默认值至 SemanticPool (合法边界 #3)
       │      │      ├─ 分配本单元局部 SynthDeclKey { owner_unit, site_seq: 0, kind: Struct, canonical_hash }
       │      │      └─ 仅写入 unit_elab.staged_synth (全局 Fcu 完全不可见!)
       │      │
       │      ├──► 同函数下一条指令执行 meta.struct_field_names(synth_ty)
       │      │      └─ 读己所写 (Read-Your-Own-Writes): 优先命中 staged_synth[0]!
       │      │
       │      └──► 候选约束检查失败 (如 trait bound 不满足)
       │             └─ local_undo.rollback(undo_mark)
       │                → 截断 staged_synth.truncate(saved_len) + 复位 site_seq
       │                → 全局 Fcu 零写入、零锁、零 Epoch 抖动!
       │
       └──► 候选胜出且 owner_unit 完成冻结:
              └─ pt.commit_staged_synth_defs(owner_unit, staged_synth)
                 → 按 SynthDeclKey 幂等发布至 Fcu.synth_decls 与 ImplIndex
                 → 增量重编时若 canonical_hash 不变，DeclId 保持原值，下游 0 失效!
```

**跨单元并发确定性保证**：
因为 `SynthDeclKey` 仅依赖 `(owner_unit, site_seq, kind, canonical_hash)`，而 `site_seq` 是当前 `owner_unit` 内部从 `0` 开始的确定性递增计数，它完全独立于其他线程在并发 elaboration 中产生了多少合成声明。因此无论 `threads=1` 还是 `threads=16`，每个合成结构体、枚举、newtype 与局部实现都获得完全一致的内容寻址键与规范顺序。

#### 8.3 CMTT（`quote` / `splice` / `CodeGenerator` / `PatternGenerator`）

1. **无 `nir::Package` 的 `BodyFragment` 代码见证**：
   - `ExpressionCode` 与 `PatternCode` 不再持有 `Arc<nir::Expr>` 与 `BTreeMap<LocalId, Term>`，改为轻量不可变 `Arc<BodyFragment>`：
     ```rust
     pub struct BodyFragment {
         /// 复用完全相同的扁平 SoA BodyIr（含局部 locals、patterns、expansions）。
         pub ir: BodyIr,
         /// 自由运行时上下文绑定：(fragment_local, ty) 按局部索引排序。
         pub context: Box<[(LocalIdx, TypeRef)]>,
         /// 显式对外端口：(port_name, fragment_local, opt_default_caller_local)。
         pub ports: Box<[(SymId, LocalIdx, LocalIdx)]>,
         pub result_ty: TypeRef,
     }

     pub struct PatternFragment {
         pub patterns: PatternStore,
         pub guard_ir: Option<BodyIr>,     // 仅含 Pattern::Guard / Pattern::Then 时存在
         pub root: PatId,
         pub subject_ty: TypeRef,
         pub outputs: Box<[(SymId, LocalIdx, TypeRef)]>,
     }
     ```
2. **零 `code_storage_metadata()` 假包构造**：
   - `validate_runtime_interface` 直接接收 `pt: &mut PerThread<'fcu>`，通过 `pt.ensure_nominal_header` 检查端口与结果类型不含 comptime-only 存储——彻底删除 `cmtt.rs:42` 每次构造 `nir::Package` 的做法。
3. **纯局部卫生展开（零全局游标）**：
   - 当 `Op::SpliceExpr` 或 `quote fn` 模板将 `BodyFragment` 拼接到目标函数的 `BodyIrBuilder` 时：
     - 目标构建器为该片段的内部 `LocalIdx` 线性平移 `base = builder.locals.len()`（O(L) 密集数组重标号，零 `HashMap<LocalId, LocalId>` 分配！）；
     - 端口 `LocalIdx` 直接映射为连接点传入的实参 `LocalIdx`；
     - 片段的 `expansions` 追加到目标 `BodyIr.expansions` 尾部并按固定偏移重定位 `SourceRange::generated(idx + exp_base)`；
     - **完全消除全局 `quote_identity_cursor`、`next_temporary_binding` 与 `Package.expansion_sources`**，使所有含 `quote`/`splice` 的函数体 100% 线程独立、可并行 elaboration 且增量缓存键永不因上游偏移失效！
4. **`CodeGenerator` 与 `PatternGenerator` 作为标准 `AnalUnit`**：
   - `AnalUnit::CodeGenerator(decl)` 冻结其接口签名与模板 `BodyFragment`；调用点在 `UnitElab` 内直接由 `ComptimeVm` 携带 `CodeHandle` 运行生成器，将返回的 `BodyFragment` / `PatternFragment` 卫生并入调用方的 `BodyIrBuilder`，展开完毕后 `BodyIr` 中不再残留任何 `Op::SpliceExpr` 或 `PatOp::CodeEvidence`，随后正常进入 `FnVerify` 与 `Iir`。

#### CMTT 片段卫生拼接 O(L) 线性重标号演练

以 Flurry 原生 CMTT 引号 `'(...)` 构造展开一个循环展开片段为例：

```flurry
-- CMTT 表达式模板：使用 Flurry 原生引号语法构造带端口 x 的类型安全代码片段
comptime fn emit_square_plus_one() -> < x: i64 |- i64 > {
    '(do { let tmp = x * x; tmp + 1 })
}
```

当调用方函数 `caller`（当前已有 `locals.len() == 5`，`expansions.len() == 2`，实参端口 `x` 绑定到调用方局部槽 `%3`）拼接该 `BodyFragment`（内部有端口 `%0 ("x")` 与临时变量 `%1 ("tmp")`，局部 `expansions` 长度为 `1`）时，拼接算法无需任何哈希表，仅通过定长线性映射表 `remap: [LocalIdx; frag.locals.len()]` 单遍完成：

1. **构建 O(L) 局部映射表**：
   - 端口 `%0 ("x")` → 直接映射至调用方实参槽 `%3`；
   - 片段内部绑定 `%1 ("tmp")` → 追加至 `caller.locals` 新槽位 `%5`，记录 `remap[1] = %5`；
2. **重定位 `expansions` 与冷 `spans`**：
   - 记 `exp_base = caller.expansions.len()`（此处为 `2`）；
   - 将片段的 `expansions` 追加到 `caller.expansions[2..]`，并额外登记本次展开调用点来源为 `caller.expansions[3]`；
   - 片段中所有原始相对 `SourceRange` 改写为 `SourceRange::generated(3)`，已有 `SourceRange::generated(k)` 重定位为 `SourceRange::generated(k + exp_base)`；
3. **单遍追加 `ops`/`data`/`tys`/`extra`/`patterns`**：
   - 记 `expr_base = caller.ops.len()`、`pat_base = caller.patterns.ops.len()`、`extra_base = caller.extra.len()`；
   - 顺序拷贝片段节点，所有 `ExprId` 加 `expr_base`、所有 `PatId` 加 `pat_base`、所有 `ExtraIdx` 加 `extra_base`、所有 `LocalIdx` 查 `remap[local]`；
   - 片段的 `root` 重定位后直接成为外层 `SpliceExpr` 位置的替换 `ExprId`，原 `SpliceExpr` 彻底消失。

整个拼接过程时间复杂度严格为 **O(片段节点数)**、零 `HashMap` 分配、零全局原子计数、100% 保持卫生性（即使片段被同一函数展开 10 次，每次的 `"tmp"` 均获得互不冲突的 `LocalIdx`）。

**`BodyFragment` 与 `PatternFragment` 展开契约对比**：

| 维度 | `BodyFragment`（`ExpressionCode` / `CodeGenerator`） | `PatternFragment`（`PatternCode` / `PatternGenerator`） |
|---|---|---|
| 核心载体 | 扁平 SoA `BodyIr`（`ops`/`data`/`tys`/`extra`/`patterns`/`locals`） | 扁平 `PatternStore` + 可选 `guard_ir: Option<BodyIr>`（仅含 `Guard`/`Then`） |
| 边界接口 | `context`（自由运行时绑定）+ `ports`（命名端口与默认槽）+ `result_ty` | `subject_ty`（被匹配值类型）+ `outputs`（导出模式绑定 `(SymId, LocalIdx, TypeRef)`） |
| 阶段存储校验 | `pt.ensure_nominal_header` 校验端口与 `result_ty` 无 comptime-only 存储 | `pt.ensure_nominal_header` 校验 `subject_ty` 与全部 `outputs` 无 comptime-only 存储 |
| 展开后残留不变量 | 目标 `BodyIr` 中 `Op::SpliceExpr` 计数严格为 `0` | 目标 `PatternStore` 中 `PatOp::CodeEvidence` 计数严格为 `0` |
| 卫生重标号策略 | 线性平移 `LocalIdx + base`、重定位 `ExprId`/`PatId`/`ExtraIdx`/`expansions` | 线性映射导出 `outputs` 至调用方目标槽，重定位 `PatId` 与 `guard_ir` 的 `ExprId` |
| 并发与增量稳定性 | 零全局游标；同模板同输入在 `threads=1` 与 `threads=N` 产出逐字节一致片段 | 零全局游标；展开模式直接参与调用方 `CompactMatchPlan` Maranget 穷尽性编译 |

#### 8.4 编译期代数效应执行模型与 `VmError` 结构化诊断映射

当 `comptime fn` 使用 Flurry 原生代数效应（`effect op(...) -> R;`、`op(...)#`、`expr# { ... }`、`resume v`）时，`ComptimeVm v2` 在 Tier 0 与 Tier 1 上提供完全一致的编译期效应处理器栈（Tier 2 遇到 `Effect*` 指令时通过 `JitExitKind::InterpretAt(pc)` 精确交接给 Tier 1，确保处理器帧捕获与恢复绝不丢失寄存器状态）：

1. **处理器帧压栈（`EffectPushHandler`）**：在 `ComptimeVm::effect_handlers` 栈上记录 `(frame_index, handler_pc, op_decl, op_args_slice, abi, resume_dst_reg)`，同时确保未处理效应向外传播时按词法动态嵌套顺序精确匹配最内层处理器；
2. **效应请求与界定续体捕获（`EffectRequest` / `EffectResume`）**：
   - 若命中 `^attrs.effects.direct_passing` 或尾位置直接恢复处理器，直接按函数调用开销就地执行处理器臂并将 `EffectResume(v)` 写入原请求的 `dst` 寄存器（零调用栈拷贝）；
   - 若为通用多发/非尾恢复效应，捕获处理器帧至当前帧的 `BcActivation` 片段为轻量 `ArenaHandle` 续体对象；当处理器臂执行 `EffectResume(v)` 时恢复捕获的激活帧片段，并受 `VmBudget::max_call_depth` 与 `max_steps` 统一约束；
   - 若效应请求执行期间触发 `HostObserve` 挂起，`effect_handlers` 栈连同捕获续体随 `ComptimeArena` 完整打包进 `SuspendedVmFrame`，恢复后精确续行；
   - 效应处理结果若对外界产生可观测诊断或依赖调用点上下文则置 `allow_memoize = false`；完全封闭的纯效应计算（例如在 `pure comptime fn` 内部完整捕获并消解的局部状态效应）仍可安全满足纯度栅栏。

**`VmError` 全量错误分类与确定性诊断映射表（与规范 `enum VmError` 17 个变体逐一对应）**：

| `VmError` 变体 | 触发层级 | 源码定位来源 | 事务与回滚行为 | 用户可见诊断类别 |
|---|---|---|---|---|
| `PhaseMismatch { op, span }` | Tier 0 / 1 / 2 (`RejectPtr` / `Trap`) | `source_map[pc]` → 冷 `BodyIr.spans` | 丢弃 `StagedSynthDefs`、`arena.reset()`、不写 `MemoizedCall` | 阶段违背（如 `comptime has no pointers`） |
| `UninitializedLocal { local, span }` | Tier 0 / 1 / 2 (`IMM_UNINIT` 守卫) | 读取槽位处的 `source_map[pc]` | 回滚并阻断当前单元 | 读取未初始化编译期局部槽 |
| `EscapedValueReference { span }` | 边界 `freeze_to_term` | 返回值 / 缓存边界 `SourceRange` | 阻止任何 `IMM_SLOT_REF` 或 `IMM_CODE` 进入 `SemanticPool` | 编译期值引用或代码句柄非法逃逸 |
| `ImmutableRebind { slot, span }` | Tier 0 / 1 | `SlotRefWrite` 位置 | RAII 复位 `SlotCell.locked`，回滚 | 对 `ComptimeReferenceNoRebind`（`rebind == false`）槽位尝试整体重绑 |
| `AliasedSlotMutation { slot, span }` | Tier 0 / 1 | `SlotRefWrite` / `CallFull` 位置 | RAII 复位 `SlotCell.locked`，回滚 | 对 `locked == true` 的 `SlotCell` 发生重入别名写 |
| `ArenaBudgetExhausted { requested, limit, span }` | Tier 0 / 1（Tier 2 经 `InterpretAt` 触发） | 触发分配的 `source_map[pc]` | 分配前即拦截，O(1) `arena.reset()`，绝不触发 OS OOM | 编译期临时内存预算耗尽（默认 `64 MiB`） |
| `StepBudgetExhausted { limit, span }` | Tier 0 / 1 / 2 (`Safepoint` / `BudgetExhausted`) | 当前 `JmpBack`/`Safepoint` 的 `source_map[pc]` | 同上；四 Tier 在完全相同的步数触发 | 编译期步数预算耗尽（默认 `10_000_000`） |
| `CallDepthExhausted { limit, span }` | Tier 0 / 1 | 触发压栈的 `Call*` 节点 | 完整回滚，保留顶部/底部递归环摘要 | 编译期调用深度超限（默认 `256`） |
| `SynthDefBudgetExhausted { limit, span }` | Tier 0 / 1 | `BuildNominal`/`PublishLocalDef` 节点 | 丢弃整个 `StagedSynthDefs`，`Fcu` 零污染 | 编译期合成定义数量超限（默认 `4_096`） |
| `DepthExhausted { limit, span }` | Tier 0 / 1 | `SlotRefProject` 位置 | 回滚并阻断 | 值引用投影路径深度超过 `max_ref_path_depth`（`128`） |
| `IntegerOverflow { span }` / `DivisionByZero { span }` / `ShiftOutOfRange { span }` | Tier 0 / 1 / 2 (`Trap` / `JO` 退回) | 精确算术指令 `source_map[pc]` | 回滚，不写 `MemoizedCall` | 定宽编译期算术溢出 / 除零 / 移位越界 |
| `IndexOutOfBounds { index, len, span }` | Tier 0 / 1 / 2 (`Trap`) | 索引/窗口指令 `source_map[pc]` | 回滚，不写 `MemoizedCall` | 数组、列表或 `BitVec` 下标/窗口越界 |
| `MatchFailed { span }` | Tier 0 / 1 | `MatchFail` 陷阱位置 | 回滚并阻断 | 非穷尽匹配或非法动态被匹配值陷阱 |
| `CompileError { message, span }` | Tier 0 / 1 | `Op::CompileError` 节点 + 调用栈 | 回滚，显式输出用户消息 `message` | 用户显式 `compile_error` 诊断 |
| `UpstreamDiag { diag, span }` | `PerThread::ensure_*` | 上游诊断句柄或规范化最小环首序列 | 中止求值，不死锁、不重复报次生错误 | 单飞跨声明查询返回的上游诊断或循环依赖错误 |

---

## 四、Comptime 与 IR 相关 Crate 精确收编方案

基于对工作区 `Cargo.toml` 及全部依赖边的完整审计（`comptime_runtime` 被 9 个 crate 依赖；`comptime_executor` 仅被 `elaboration`/`luna` 依赖；`comptime_compiler` 仅被 `comptime_interpretor` 依赖；`comptime_interpretor` 被 `elaboration`/`luna`/`materialization` 依赖），最终收编蓝图如下：

| 现存 Crate | 最终命运 | 职责界定与迁移说明 |
|---|---|---|
| **`compiler/comptime_runtime`** | **保留（Keep, 纯叶节点）** | 保持为无任何 IR 依赖的精确编译期数值与数据内核：`Integer`（任意精度整数）、`DecimalValue`（精确十进制浮点）、`float16`（IEEE f16/bf16）、`bitvec::BitVec`、`MachineInteger`、`object::Object`、`Budget`。由 `semantic_pool`、`body_ir`、`comptime_vm`、`ptc`、`iir` 共同依赖。 |
| **`compiler/comptime_executor`** | **删除（Delete）** | 仅 274 行单线程 `HashMap<(QueryId, Vec<u64>), Vec<Entry>>` 缓存，与新 FCU 并发模型不兼容。其纯调用记忆化由 `SemanticPool` + `Fcu::ComptimeMemoTable`（`Key::MemoizedCall`）取代；自定义 `ComptimeEq`/`ComptimeHash` 的二级重入保护并入 `comptime_vm::memo`（约 80 行）。 |
| **`compiler/comptime_compiler`** | **合并并重写（Merge into `comptime_vm::bytecode`）** | 删除全部基于递归 `nir::Expr` 与重型堆枚举 `Op` 的编译代码（~6,000+ LOC）。在其位置，于 `comptime_vm::bytecode` 内实现扁平 `BodyIr → ComptimeBc`（`NSBC` 风格 32-bit 定宽寄存器字节码，零 `EVAL_EXPR_NODE` 回退）单函数降码器。 |
| **`compiler/comptime_interpretor`** | **重构替换为 `compiler/comptime_vm`（`ComptimeVm v2`）** | 删除 50+ 个围绕 `&nir::Package`、`CodeSession`、`SourceIndexes`、`DeclarationSnapshot`、`Arc<Mutex<Value>>` 与双套树/字节码重复实现的旧模块（~45,000+ LOC）。新 `compiler/comptime_vm` 只依赖 `comptime_runtime`、`semantic_pool`、`body_ir` 与 `fcu` 查询 trait（**零 LLVM 依赖**），模块划分：`value`（64-bit `ComptimeVal`）、`arena`（可回收 `ComptimeArena` + limb 池）、`slots`（无指针 `ComptimeSlots`）、`bytecode`（32-bit `ComptimeBc`）、`cont`（`SuspendedVmFrame`）、`jit`（W^X `CodeCache` + `x86_64` 宏汇编 + Baseline/Loop-OSR）、`memo`、`vm`（Tier 0/1/2 统一执行 + 反射 + `StagedSynthDefs` + CMTT）。 |
| **`compiler/nir`** | **拆分后删除 `nir::Package` / `nir::Expr`** | `Term` 迁至 `semantic_pool`（[01](./01-semantic-pool.md)），`Expr`/`Pattern`/`MatchPlan`/`SafetyContracts`/`BodyContracts` 迁至 `body_ir`（本文），目标数据/内建标签/效应与错误行元数据迁至轻量共享元数据模块；迁移收尾后 **`nir::program::Package` 100% 删除，零兼容壳残留**。 |

### 收编后的无环 Crate 依赖拓扑

```text
                      ┌──────────────────────────┐
                      │ compiler/comptime_runtime │  (纯叶节点: Integer/DecimalValue/f16/BitVec/Budget)
                      └─────────────┬────────────┘
                                    │
          ┌─────────────────────────┼─────────────────────────┐
          ▼                         ▼                         ▼
┌───────────────────┐     ┌───────────────────┐     ┌───────────────────┐
│  semantic_pool    │◄────┤     body_ir       │     │   shared_meta     │
│ (TermId/TypeRef)  │     │ (SoA BodyIr/Pat)  │     │ (Target/Builtin)  │
└─────────┬─────────┘     └─────────┬─────────┘     └─────────┬─────────┘
          │                         │                         │
          └────────────────────┬────┴─────────────────────────┘
                               ▼
                    ┌─────────────────────┐
                    │   fcu (Query API)   │  (Fcu / PerThread / DepGraph / CodeCache)
                    └──────────┬──────────┘
                               │
                 ┌─────────────┼─────────────┐
                 ▼                           ▼
      ┌────────────────────┐      ┌────────────────────┐
      │ compiler/comptime_vm│     │  fn_verify / iir   │  (下游见 04-downstream-no-package.md)
      │ (零 LLVM 依赖!)     │     │ (Iir 才触及后端)    │
      └──────────┬─────────┘      └────────────────────┘
                 │
                 ▼
      ┌────────────────────┐
      │    elaboration     │  (UnitElab + GoalQueue + LocalUndoLog)
      └────────────────────┘
```

**收编切换红线**：
- **零 LLVM 传递依赖**：`cargo tree -p comptime_vm` 绝不得出现任何 `inkwell`、`llvm-sys` 或 `cranelift-*` 节点，确保前端与 `luna check` 具备极速编译时间与全平台可移植性；
- **零兼容桥接壳残留**：完成主线切换后，严禁保留“将 `BodyIr` 转回 `nir::Package` 以便复用旧解释器”的隐藏兼容层——旧 `nir::program::Package`、`prepare_required_root`、`comptime_executor`、`comptime_compiler` 与 `comptime_interpretor` 必须彻底从工作区删除。

### 分阶段纵向切换里程碑（纵向可验收，零损坏基线）

从旧架构向本文终态演进遵循五个严格有序、每步皆可独立编译与回归验收的纵向交付阶段：

1. **阶段 M1 — `body_ir` 落地与 166/20 无损编码验证**：
   建立 `compiler/body_ir`（含全部 `RawOp(0x00..=0x9A)`、`RawPatOp(0x00..=0x16)`、`TypeRefColumn`、`CompactMatchPlan`、`BodyContracts`、`BodyIrDisplay` 与 `.flimg` 序列化校验），实现单节点热区 `<= 22 B` 基准测试与 `BodyIrDisplay` 黄金快照测试。
2. **阶段 M2 — `ComptimeVm v2` 内核（`ComptimeVal` + `ComptimeArena` + `ComptimeSlots` + Tier 0）**：
   建立 `compiler/comptime_vm`（零 LLVM 依赖），完成 64-bit `ComptimeVal` 编译期布局断言、`ComptimeArena` 零 `SemanticPool` 污染测试、`ComptimeSlots` 零指针与原地写穿、以及直连 `PerThread<'fcu>` 的 Tier 0 解释器与 `Key::MemoizedCall` 接入。
3. **阶段 M3 — 32-bit `ComptimeBc`（Tier 1）与 Normalization Continuation**：
   完成 100% `BodyIr → ComptimeBc` 单遍降码（零 `EVAL_EXPR_NODE` 回退、`CompactMatchPlan` 原生降码）与 `SuspendedVmFrame` 挂起/恢复，启用 `Tier0Only == Tier1Only` 全量差分对比并切换 `elaboration` 主线，彻底删除 `prepare_required_root`、`comptime_executor`、`comptime_compiler` 与 `comptime_interpretor`。
4. **阶段 M4 — 零 LLVM W^X `x86_64` Baseline + Loop-OSR JIT（Tier 2）**：
   在 `#[cfg(all(target_arch = "x86_64", any(unix, windows)))]` 门控下接入 16 MiB W^X `CodeCache`、Stage 2A Baseline + 即时 OSR、Stage 2B 自然循环 7 GP / 14 XMM 拆箱与 `MAX_DEOPTS = 8` 滞回锁止，通过 `Tier0Only == Tier1Only == JitBaseline == JitOsr` 四模式全量差分门禁。
5. **阶段 M5 — 下游全面流式化与彻底删除 `nir::Package`**：
   协同 [04-downstream-no-package.md](./04-downstream-no-package.md) 完成 `FnVerify` 流式释放、`BodyIrBudget`（64 MiB）工作窃取背压与 `Iir` 直接消费 `BodyIr`，从工作区彻底删除 `nir::program::Package` 与递归堆树 `nir::Expr`，在 `complex/flurry` 上验收 `<= 1.1s / <= 500 MB` 冷启动与 `<= 150 ms` 叶节点增量门禁。

---

## 五、跨文档接口契约与校验不变量

### 1. 向其余三篇架构规格提供的精确接口

1. **依赖 [01-semantic-pool.md](./01-semantic-pool.md)**：
   - `TermId(u32)`（含 `TermId::NONE` 与 `0..64` 预驻留基础类型/常量）、`SymId(u32)`、`DeclId(u32)`、`SliceId`、`RuntimeEnvId(u32)`（`0 = EMPTY`）、`TypeRef { core, env }`；
   - 新增 `SemanticPool` 键：`Key::MemoizedCall { func: DeclId, args: SliceId, target_tag: u16, flags: u16 }`（或由 `Fcu::ComptimeMemoTable` 以 `TermId`/`SliceId` 为键实现无锁分片表）。
2. **依赖 [02-fcu-and-concurrency.md](./02-fcu-and-concurrency.md)**：
   - `Fcu` 持有跨线程共享的 `ComptimeBc` 缓存与有界 16 MiB W^X `CodeCache`；`PerThread<'fcu>` 持有可复用 `ComptimeArena`（求值间 `reset()`）；
   - `Fcu` 与 `PerThread<'fcu>` 提供单飞按需方法：
     - `pt.ensure_decl_sig(decl) -> Result<&DeclSig, DiagId>`
     - `pt.ensure_comptime_body(decl) -> Result<Arc<BodyIr>, DiagId>`
     - `pt.ensure_const_val(decl) -> Result<TermId, DiagId>`
     - `pt.ensure_nominal_header(decl) -> Result<&NominalHeader, DiagId>`
     - `pt.ensure_nominal_layout(decl) -> Result<&NominalLayout, DiagId>`
     - `pt.ensure_decl_attrs(decl) -> Result<&DeclAttrs, DiagId>`
     - `pt.ensure_alias_contract(decl) -> Result<&AliasContract, DiagId>`
     - `pt.resolve_trait_impl(trait_id, head, args) -> Result<ImplMatch, DiagId>`
     - `pt.ensure_trait_assoc(impl_id, member) -> Result<TermId, DiagId>`
     - `pt.ensure_fn_verify(decl) -> Result<&FnVerificationSummary, DiagId>`
     - `pt.commit_staged_synth_defs(owner, staged) -> Result<SynthCommit, DiagId>`
   - `UnitElab<'pt>` 拥有 `BodyIrBuilder`、`ComptimeSlots`、`StagedSynthDefs`、`GoalQueue`（可停泊 `SuspendedVmFrame`）与 `LocalUndoLog`（投机失败时仅截断局部状态）。
3. **提供给 [04-downstream-no-package.md](./04-downstream-no-package.md)**：
   - `FnVerify` 消费 `(&Fcu, &mut PerThread<'fcu>, &BodyIr)` 并产出 `FnVerificationSummary`；`luna check` 中 `FnVerify` 完毕即 `drop(body_ir)`；
   - `materialization` / `iir` 消费 `(&Fcu, &BodyIr, SubstSlice)` 直接流式降码为 `IirFunction` 并通过 `BodyIrBudget` 释放 `BodyIr`；
   - `.flimg` 磁盘镜像按 4KB 页对齐直接原样持久化 `BodyIr` 的 `ops`/`data`/`tys.cores`/`tys.envs`/`extra`/`patterns`/`locals`/`match_plans`/`contracts` 及冷 `spans` Section，按 `DeclId` 懒映射读取。

### 2. 不可妥协的语义验收不变量

- **零 Comptime 指针**：任何指针操作码在 `ComptimeVm v2` 全部三级执行中必报 `PhaseMismatch`；comptime `self` 与可变槽仅通过 `ComptimeSlots` + `IMM_SLOT_REF` 值引用实现原地更新，不要求 runtime `Copy`/`Clone`，且绝不泄露 `SlotRef` 或 `ArenaHandle` 到 `SemanticPool`。
- **零 `SemanticPool` 污染（边界驻留）**：热循环内整数/浮点/大整数/字符串/列表/聚合运算对 `SemanticPool` 的写入次数严格为 **0**；仅边界 `freeze_to_term` 驻留最终 `TermId`，随后 `ComptimeArena::reset()` O(1) 全量回收，且 `max_arena_bytes`/`max_steps`/`max_call_depth` 硬护栏可确定性拦截失控 comptime。
- **范式头永不展开**：`Op::NormalFormType` 与 `Op::ApplyNormalForm` 永远保留透明头身份，`Identity<u32> != u32`；`Tuple` 与 `meta.List<Type>` 不享有任何特判操作码或专用参数槽。
- **三载体零分歧（`Tier0 == Tier1 == Tier2`）**：Tier 0（Direct `BodyIr`）、Tier 1（32-bit `ComptimeBc`）与 Tier 2（W^X `x86_64` Baseline + Loop-OSR JIT）在所有正例、拒绝例、预算边界、溢出提升、浮点 `NaN` 与 `SuspendedVmFrame` 挂起恢复测试中产出严格一致的 `TermId` 与诊断；非 `x86_64` 目标与 `LUNA_COMPTIME_JIT=off` 干净运行于 Tier 0 + Tier 1。
- **确定性并发**：`threads=1` 与 `threads=N` 产出逐字节一致的 `BodyIr` S-expression dump、`SynthDeclKey` 与诊断顺序。
- **内存与性能门禁**：`BodyIr` 热区 `<= 22 B/node`（空 env 路径 `<= 18 B/node`），`luna check` 常驻 `BodyIr` 接近 0，`luna build` 飞行 `BodyIr` 严格受限于 `BodyIrBudget`（默认 `<= 64 MiB`），`CodeCache` 严格受限于 16 MiB W^X，彻底杜绝 `prepare_required_root` 迷你包重建。

### 3. 验收测试矩阵与量化检查入口

为确保上述六条不变量在长期演进中永不回退，每一条不变量必须绑定可自动执行的正例、拒绝例与量化门禁：

| 验收不变量 | 正例验证场景 | 拒绝例 / 边界压力场景 | 量化门禁 / 断言方式 |
|---|---|---|---|
| 零 Comptime 指针 | `comptime` 方法通过 `self` 原地修改非 `Copy` 结构体、`ComptimeReferenceNoRebind` 修改字段 | `AddressOf`/`ReadPtr`/`WritePtr`/`PtrField`/`PtrAnonField`/`BitWritePtr`；对 `NoRebind` 整体重赋；别名重入 `f(x, x)` | Tier 0/1/2 全报 `PhaseMismatch` / `AliasedSlotMutation`；`SemanticPool` 中 0 个 `SlotRef`/`ArenaHandle` |
| 零 `SemanticPool` 污染 | 10 万次迭代 `BigInt` 阶乘、CRC32 表、循环字符串拼接与 `meta.fields` 反射遍历 | 死循环（`max_steps`）、指数翻倍字符串（`max_arena_bytes = 64 MiB`）、深递归（`max_call_depth = 256`）、无限合成（`max_synth_defs = 4096`） | 循环前后 `SemanticPool.term_count()` 增量严格等于出口结果数（循环中增量 == 0）；超限在 OS OOM 前确定性返回 `VmError` |
| 范式头永不展开 & 零特判 | `Identity<u32> != u32`；用户定义变参范式头与 `Tuple<.Es = Es>` 走同构路径 | 任何试图将 `Identity<T>` 静默归约到 `T` 或为 `Tuple` 新增专属 `RawOp` 的回归 | `TypeEqual(Identity<u32>, u32) == false`；`BodyIr` 静态审计确认 0 个 `Tuple`/`meta.List` 专属操作码 |
| 三载体零分歧 | `Tier0Only` / `Tier1Only` / `JitBaseline` / `JitOsr` 四模式差分跑全部 std + 边界用例 | 57-bit 边界 `(1<<56)-1 + 1`、`±0.0`、自定义 NaN payload、`HostObserve` 在 Tier 2 内挂起恢复、`CodeCacheFull` 退回 | 四模式逐比特比对 `TermId`、`DepGraph` 边集合、`VmError`、`SourceRange` 与副作用次数 100% 相等 |
| 确定性并发 & 增量完备 | `threads=1` 与 `threads=N` 编译 `complex/flurry`（含 CMTT `quote`/`splice` 与 `BuildNominal`） | 跨模块循环 `const A = B + 1; const B = A + 1;`；命中 `MemoizedCall` 后修改上游 `NominalLayout` | `BodyIrDisplay`、`SynthDeclKey`、诊断列表 100% 逐字节一致；修改上游后缓存命中方精确失效重检 |
| 内存与性能门禁 | `luna check` 与 `luna build` 全量及叶节点脏增量基准 | 超大工程触发 `BodyIrBudget`（64 MiB）与 `CodeCache`（16 MiB W^X）上限 | 热区 `<= 22 B/node`（空 env `<= 18 B/node`）；`luna check <= 1.1s / <= 500 MB`；叶节点脏增量 `<= 150 ms`；`prepare_required_root` 调用数 `== 0` |

### 4. 跨文档边界交互与失效模式契约表

下表汇总本文与 [01-semantic-pool.md](./01-semantic-pool.md)、[02-fcu-and-concurrency.md](./02-fcu-and-concurrency.md) 和 [04-downstream-no-package.md](./04-downstream-no-package.md) 之间所有高风险边界交互的确定性处置策略，防止跨模块联调时出现语义缝隙：

| 跨层交互场景 | 涉及文档 | 契约要求与故障隔离策略 |
|---|---|---|
| **目标三元组变更（交叉编译）** | `01` ↔ `03` ↔ `04` | `fcu.target_tag()` 纳入 `MemoizedCallKey.target_tag`；目标无关纯结果（`target_tag == 0`）跨目标复用，触及 `TypeLayout`/`usize`/`isize` 的结果自动按目标隔离，绝不跨架构污染 |
| **开放泛型实例化（跨包残余求值）** | `01` ↔ `02` ↔ `03` ↔ `04` | 开放 `BodyIr` 合法保留 `StagedValue`、`LitPendingNum` 与开放 `Param`；实例化点经 `SubstSlice` 替换后直接交 `ComptimeVm v2` 归约残余阶段表达式，再直出 `Iir`，无需重建源 AST |
| **投机重载 / Trait 候选失败回滚** | `02` ↔ `03` | `UnitElab::LocalUndoLog` 同步截断 `BodyIrBuilder` 游标与 `StagedSynthDefs` 暂存表；`ComptimeArena::reset()` 回收全部临时对象；对全局 `Fcu`、`ImplIndex` 与 `SemanticPool` 零污染 |
| **Normalization Continuation 跨线程恢复** | `02` ↔ `03` | `SuspendedVmFrame` 为 `'static + Send`，内部 `ComptimeVal` 全为 64-bit 索引/立即数（零裸指针），`ComptimeArena` 随帧整体移动，跨工作线程恢复不出现悬垂引用 |
| **`.flimg` 磁盘镜像损坏或版本不匹配** | `03` ↔ `04` | `RawOp(u8)` / `RawPatOp(u8)` 消除 `mmap` 判别值 UB；加载期校验魔数、版本、数组长度一致与索引范围，不匹配时自动回退冷编译重算并原子覆写缓存，绝不 UB 或静默产出错误代码 |
| **上游叶节点局部修改（增量重检）** | `01` ↔ `02` ↔ `03` ↔ `04` | 相对 `SourceRange` 隔离无关行号平移；`DepGraph` 区分 `NominalHeader` / `NominalLayout` / `DeclSig` / `FnBody` / `FnSummary`；`SynthDeclKey` 保持稳定 `DeclId`；`MemoizedCall` 命中方凭借 `DepSliceId` 同步精确失效 |
