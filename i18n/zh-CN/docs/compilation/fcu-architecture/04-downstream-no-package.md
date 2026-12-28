# 04 — 下游管线、彻底消除 `nir::Package`、流式代码生成与 `.flimg` 持久化

**语言：** [English](../../../../../docs/compilation/fcu-architecture/04-downstream-no-package.md) · 简体中文

> [!IMPORTANT]
> **架构目标：** 彻底删除 `nir::program::Package`（不保留任何残余包装层或兼容垫片），将 `complex/flurry` 上的 `luna check` 从 **22.51 s / 8.06 GiB** 压降至 **<= 1.10 s / <= 500 MiB（冷构建）** 与 **<= 150 ms（叶节点脏编辑）**，将 `json_kit` 上的热 `luna test` 从 **56 s** 压降至 **<= 1.8 s**，并彻底消除 `luna build` 中 **16.4 s** 的单模块 LLVM 优化瓶颈。
>
> **配套规范：**
> - [`01-semantic-pool.md`](01-semantic-pool.md) — `SemanticPool`、`TermId(u32)`、`SymId(u32)`、`ExtraSlice`、`RuntimeEnvId(u32)`、`DeclId(u32)`、`TypeRef { core, env }`、`1+31` 位置无关句柄、基于 `TermId` 的 PTC / Layout / TypeId 查询。
> - [`02-fcu-and-concurrency.md`](02-fcu-and-concurrency.md) — `Fcu`、`PerThread<'fcu>`、`UnitElab<'pt>`、`AnalUnit`、带跨线程环检测的 single-flight 并行查询引擎、`DenseDeclTable`、`FrozenImplIndex`、`DepGraph`。
> - [`03-body-ir-and-comptime.md`](03-body-ir-and-comptime.md) — 扁平 SoA `BodyIr`（约 16–24 B/节点）、`BodyIrRef<'a>`、直接运行在 `PerThread<'fcu>` + `BodyIr` 之上的 `ComptimeVm`、彻底消除 `prepare_required_root`。
>
> **权威语义契约：** [`AGENTS.md`](../../../../../AGENTS.md) §5、[`docs/compilation/iir-and-codegen.md`](../iir-and-codegen.md)、[`docs/compilation/dod-and-parallelism.md`](../dod-and-parallelism.md)、[`docs/compilation/incremental-architecture.md`](../incremental-architecture.md)。

---

## 0. 执行级根因解剖：为何 `nir::Package` 从结构上摧毁性能与内存

本文档承接配套规范 `01`–`03` 所建立的 `SemanticPool`、`Fcu` 查询引擎与扁平 `BodyIr`，完整定义 **elaboration 之后的全部下游管线**——涵盖程序验证（流分析、内存效应与可达性、文本区域溯源、仿射所有权与 `Drop` 清理、纯度与 LLVM 行为认证）、按需单态化与 IIR 降码、并行分块直接 LLVM-C 代码生成与缓存，以及零拷贝 `mmap` 磁盘包镜像（`.flimg`）。

对横跨 `compiler/luna`、`compiler/program_verification`、`compiler/materialization`、`compiler/iir` 与 `compiler/middle` 的现有下游管线进行系统审计后，可以确认性能与内存灾难并非由局部算法常数过大造成，而是由 **三个结构性瓶颈** 共同决定；而这三个瓶颈的共同根源，全部指向单体全程序数据结构 `nir::program::Package`（`compiler/nir/src/program.rs:2642-2727`）：

1. **14.2 s / +3.58 GiB 的 `luna check` 灾难（`frontend.rs:328-477` + `cleanup.rs:2411-2750`）：**
   - `check_nir_package_arc` 会收集所有非泛型的主包运行时函数（例如 `complex/flurry` 中的 19+ 个根函数），并拉起一个工作线程池；其中每个工作线程各自持有一份私有的 `cleanup_scratch_package: Option<nir::program::Package>`、私有的 `checked_unconditional: BTreeSet<DeclarationId>`，以及一份克隆出的 `InstantiationSession`。
   - 对**每一个**主运行时函数，`check_classified_primary_function` 都会调用 `cleanup::prepare_checked_source_with_scratch`（或者调用最多迭代 64 轮的 `check_borrowed_or_higher_order_function`）。
   - 在 `prepare_source_impl`（`cleanup.rs:2507-2593`）内部，每个工作线程都要把**整张传递可达调用图**完整物化（materialize）成一个单体 `iir::Package`，把每个 `Function` AST 深拷贝到 `local_runtime_instances` 中；更致命的是，每当过程中出现一个编译器生成的匿名枚举（如内部返回包或错误封装枚举，`cleanup.rs:2572`、`frontend.rs:662`），就会触发 `base_package.clone()`——在每个工作线程内部对**包含 6 个内置包 sysroot 在内的整个世界做一次深拷贝**！
   - 由于 `checked_unconditional` 与 `SessionCaches` 均为线程私有、无法跨工作线程实时去重，19 个工作线程会把完全相同的共享 `std` / `json_kit` 辅助函数重复物化、重复深拷贝、重复文本区域分析并重复清理验证 **19 遍**。这直接把原本应当只占前端一小部分的资源与清理验证放大成了占总耗时 63%（14.20 s / 22.51 s）与峰值内存激增 +3.58 GiB 的头号瓶颈。
2. **16.4 s 单模块 LLVM 优化墙与 56 s 热 `luna test` 灾难（`host/llvm.rs`、`host/tools.rs:1473-1549`、`testing.rs:1250-1399`）：**
   - `host/llvm.rs` 将整个可达程序（`builtin` + `std` + `json_kit` + `main`）格式化为**单个多兆字节的文本 LLVM IR `String`**，随后再通过 `LLVMParseIRInContext` 将其重新词法/语法解析为**单个 `LLVMModuleRef`**，并在 1 个 CPU 核心上单线程执行 `LLVMRunPasses`，而机器上其余 31 个核心全程空转（`tools.rs:1535`）。
   - `split_batched_cgu_modules` 仅是针对批量测试场景的文本级事后切分变通手段，且提供**零跨次运行的 `.o` / `.bc` 缓存**。每一次热 `luna test` 运行（即便开发者只改了一行测试断言）都必须从零重新物化、重新验证、重新吐出整份文本 `.ll`，并从头重新优化整个 `std` + `json_kit` 库代码。
3. **全程序序列化与冷启动贪婪反序列化（`package_cache.rs` + `nir::codec`）：**
   - 上游包通过手写的 `BinaryWriter` / `BinaryReader`（`FLPK` / `FLUB` v1–v4）按整包流式编码；每一次冷进程启动都必须贪婪解码数千个当前编辑根本不会触及的上游 `Function`、`Term` 与 `Expr` 堆树对象。在内存占用与启动延迟上，这导致缓存命中反而承担沉重的反序列化与堆分配税，无法满足 `<= 150 ms` 的叶节点增量校验目标。

### 三重根因的耦合放大效应

这三个瓶颈并非相互独立，而是围绕 `nir::program::Package` 形成恶性循环：

| 耦合环节 | 传统单体管线的行为 | 导致的级联放大代价 | FCU 流式管线的根治手段 |
|---|---|---|---|
| **对象粒度耦合** | 整个世界（声明头、函数体、impl 表、生成枚举、缓存）捆绑在单一 `Package` 结构体中 | 插入 1 个合成枚举或测试适配器被迫 `Package::clone()` 整个 sysroot | 拆分为不可变 `SemanticPool` + 并发 `DenseDeclTable` + 独立 `BodyStore` + 无锁 `synthetic_decls` |
| **验证与物化耦合** | `luna check` 为跑清理分析而先物化整张调用图的 `iir::Package` | 不需要生成任何机器码的 `check` 命令却支付了多倍单态化与 AST 克隆成本 | `FnVerify` 直接运行在扁平 `BodyIr` 与被调方 `FnVerificationSummary` 之上，验证完即刻丢弃不透明函数体 |
| **序列化与内存表示耦合** | 堆指针树结构无法直接映射，必须走手写编解码器全量重建 | 每次启动贪婪解码全部上游函数体与冷元数据（span、文档、路径） | `.flimg` 采用 4 KiB 页对齐的 `#[repr(C)]` Pod 内存同构布局，冷区由 OS 按需缺页加载 |
| **代码生成与链接耦合** | 所有函数吐入单一 `.ll` 字符串，单核优化且无跨次缓存 | 改 1 行用户代码或测试导致整个 `std` 与依赖库重新优化编译 | 按模块确定性切分 CGU，使用进程内 LLVM-C API 直接构造，缓存内容寻址 `.flobj` / ThinLTO `.flbc` |

#### 为何“增加线程数”在旧架构下反而恶化内存与扩展性

在旧版 `luna/src/frontend.rs:328-477` 与 `program_verification/src/lib.rs` 中，看似存在多线程并行池，但实际吞吐量远未随核数线性提升，原因有三点：

1. **内存乘数与核数成正比：** 当 `jobs = 16` 时，16 个工作线程各自持有一份独立的 `cleanup_scratch_package`、`InstantiationSession` 与 `SessionCaches` 克隆。只要每个工作线程在分析主函数时遇到一个生成枚举并触发 `base_package.clone()`，内存占用立刻以 `O(jobs × |sysroot + deps|)` 膨胀；在 `complex/flurry` 上这直接制造了 +3.58 GiB 的验证尖峰，并把大量 CPU 周期浪费在跨 NUMA 节点的堆分配与递归 `Drop` 释放上。
2. **跨线程零实时去重：** 工作线程在执行期间无法观测其他线程刚刚验证完成的共享 `std` / `json_kit` 辅助函数；`merge_worker_caches` 只能在整批根函数全部跑完之后事后合并，使得同一个 `std.collections.Vec` 内部方法在 19 个根函数路径上被重复验证 19 遍。
3. **无界 64 轮修复循环掩盖了真正的依赖图：** `check_borrowed_or_higher_order_function` 之所以采用最多 64 轮的整图重物化循环，是因为旧架构没有按类型的 `VerifyKey::DropGlue(TermId)` 按需查询机制，只能靠不断重跑整份 `prepare_source_impl` 来发现新暴露出来的泛型析构实例。

FCU 下游管线确立了三条贯穿 `luna check`、`luna test` 与 `luna build` 的数据流隔离铁律：

- **`luna check` 铁律：** 绝不物化 `IirUnit`，绝不触发 LLVM 初始化，绝不读取上游不透明函数体，验证完毕立即丢弃主包不透明 `BodyIr`。
- **`luna test` 铁律：** 共享库代码（`std.*` 与未改动的项目库模块）通过 `.flobj` 缓存零重编；仅针对改动模块与测试分片生成轻量 CGU，错误测试适配垫片直接以 `IirUnit` 合成而不克隆任何容器。
- **`luna build` 铁律：** 仅沿真实可达 `MonoKey` 闭包流式生成 `IirUnit`，每个工作线程独占 `LLVMContextRef` 与 `TargetMachineRef`，通过内容寻址 `.flobj` / ThinLTO `.flbc` 与 `lld` 并行链接彻底消灭单核瓶颈。

### 管线架构演进总览

```mermaid
flowchart LR
    subgraph Old["传统单体管线 (22.51s / 8.06 GiB)"]
        O1["Elaboration<br/>全程序 nir::Package"] --> O2["frontend.rs:328-477<br/>19x 全量物化 +<br/>cleanup_scratch_package.clone()"]
        O2 --> O3["单体 iir::Package<br/>(深拷贝 Function 树)"]
        O3 --> O4["单份文本 .ll String<br/>单核 LLVM opt (16.4s)"]
        O4 --> O5["单个 module.o -> ld"]
    end

    subgraph New["FCU 流式管线 (<=1.1s / <=500 MiB 冷构建, <=150ms 脏编辑)"]
        N0[".flimg 零拷贝 mmap<br/>(上游包)"] --> N1["Fcu + PerThread<br/>按 AnalUnit 并行 Elab"]
        N1 --> N2["扁平 SoA BodyIr<br/>(~20 B/节点)"]
        N2 --> N3["按单元 FnVerify<br/>(按需摘要 + 局部 SCC)<br/>在 luna check 中即刻丢弃 BodyIr!"]
        N3 --> N4["按实例 IirUnit<br/>(ABI 共享 MonoKey)"]
        N4 --> N5["并行直接 LLVM-C CGUs<br/>(.flobj / ThinLTO .flbc 缓存)"]
        N5 --> N6["lld / mold 链接 (~40ms)"]
    end
```

---

## 1. `nir::Package` 消费者的完整清点与替换映射

要做到彻底删除 `nir::program::Package` 而不留任何“过渡性封装壳”，必须先把现有 `Package` 的每一个字段以及每一个消费 `&nir::Package`、`Arc<Package>`、`Cow<Package>` 或 `&mut Package` 的 crate 入口点全部映射到 `Fcu` 架构的精确归属上。以下两份清单构成**无遗漏替换契约**。

### 1.1 `nir::program::Package` 全部 43 个字段的处置方案

`struct Package`（`compiler/nir/src/program.rs:2642-2727`）中的全部 43 个字段，每一个都在 `Fcu` / `SemanticPool` / `BodyIr` / `FnVerificationSummary` 中拥有精确且更优的新归属，或因旧架构的变通机制被消除而直接删除。**没有任何一个字段需要兼容包装层。**

| # | 旧版 `nir::program::Package` 字段 | 新归属与数据表示 | 备注 / 为何更优 |
|---|---|---|---|
| 1 | `refinements: Refinements` | `Fcu::decl_table[DeclId].refinements` + `SemanticPool` | 按声明驻留（intern）的谓词 `TermId` 的 `ExtraSlice`，告别全局大表查找 |
| 2 | `builtin_implementation_packages: BTreeSet<u64>` | `Fcu::pkg_table[PkgId].flags.is_builtin_impl_exempt()` | 紧凑 `PackageMeta` 中的 1 个比特位（覆盖 6 个内置包的孤儿规则豁免） |
| 3 | `package_metadata: BTreeMap<u64, PackageMetadata>` | `Fcu::pkg_table: Box<[PackageMeta]>` | 由稠密 `PkgId(u16)` 直接 O(1) 数组索引，消除红黑树指针跳转 |
| 4 | `declaration_paths: Arc<BTreeMap<DeclarationId, CanonicalDeclarationPath>>` | `.flimg` `ColdMetaSection` / `Fcu::cold_meta` | 按 `DeclId(u32)` 索引的冷侧表；编译热路径永不触碰 |
| 5 | `target: Option<TargetData>` | `Fcu::target: Option<TargetData>` | 每个 FCU 不可变的编译目标头部信息 |
| 6 | `tests: Vec<DeclarationId>` | `Fcu::pkg_table[PkgId].tests: Box<[DeclId]>` | 包级作用域测试列表（仅测试当前主包，不混入上游包测试） |
| 7 | `function_parameters: SharedVec<FunctionParameters>` | `Fcu::decl_table[DeclId].sig`（`AnalUnit::DeclSig`） | 按 `DeclId` 稠密槽位存储；完全按需惰性计算 |
| 8 | `runtime_instances: Vec<RuntimeInstance>` | `Fcu::open_instances`（`OpenInstanceTable`）+ `Fcu::iir_units` | **彻底消除 `local_runtime_instances` 全量 AST 克隆** |
| 9 | `quote_templates: SharedVec<Function>` | `Fcu::body_store[DeclId]`（`BodyKind::QuoteTemplate`） | 按 `DeclId` 索引的扁平 SoA `BodyIr` |
| 10 | `quote_identity_cursor: u32` | **删除（DELETED）** | 替换为单元局部 `(DeclId, local_idx)`（彻底消除跨线程全局计数器耦合！） |
| 11 | `definition_identity_cursor: u32` | **删除（DELETED）** | `DeclId` 按 `(PkgId, FileId, ItemIdx)` 确定性预分配，与并行调度顺序无关 |
| 12 | `internal_return_packets: BTreeSet<DeclarationId>` | `Fcu::decl_table[DeclId].flags.is_internal_return_packet()` | `DeclFlags` 上的 1 个比特位 |
| 13 | `internal_return_empty_replacements: BTreeMap<(u32,u32), DeclarationId>` | `BodyIr::extra`（`OpFlag::EMPTY_RETURN_REPLACEMENT`） | 归属于所属函数的 `BodyIr` 局部附加区，随 `BodyIr` 一起释放 |
| 14 | `expansion_sources: SharedVec<ExpansionSource>` | `Fcu::cold_meta.expansion_sources`（每单元 arena -> 冷表） | 单元局部宏展开溯源信息，仅在诊断渲染或写出 `.flimg` 时合并入冷表 |
| 15 | `effects: SharedVec<effects::Declaration>` | `Fcu::decl_table[DeclId]`（`DeclKind::Effect`） | 按 `DeclId` 稠密存储的效应声明 |
| 16 | `runtime_function_identities: Vec<RuntimeFunctionIdentity>` | **删除（DELETED）** | 仅用于旧版 `prepare_required_root` 迷你包快照（见 [`03-body-ir-and-comptime.md`](03-body-ir-and-comptime.md)） |
| 17 | `open_function_identities: Vec<MethodLink>` | `Fcu::decl_table[DeclId]`（`DeclKind::OpenFn`） | `open fn` 候选直接通过 `DeclId` 索引 |
| 18 | `method_links: Vec<MethodLink>` | **删除（DELETED）** | 仅用于旧版 `prepare_required_root` 迷你包快照 |
| 19 | `normal_forms: SharedVec<normal_forms::Head>` | `Fcu::decl_table[DeclId]`（`DeclKind::NormalFormHead`） | 通用不展开的 NF 头（绝不对 `Tuple` / `meta.List` 做特判！） |
| 20 | `normal_form_results: BTreeMap<DeclarationId, Term>` | `Fcu::decl_table[DeclId].nf_result_ty: TermId` | 4 字节 `TermId` 替代堆分配的 `Term` 树与 `BTreeMap` 节点 |
| 21 | `dispatch_instances: SharedVec<DispatchInstance>` | `Fcu::dispatch_table`（按 `(TraitId, Args, Subject)` 按需索引） | 按 `(Trait, Subject)` 懒计算，替代全程序贪婪数组 |
| 22 | `observed_associated_types: Arc<ObservedAssociatedTypes>` | `Fcu::assoc_table`（`AnalUnit::TraitAssoc`） | 按 `(ImplId, AssocDeclId)` 执行 single-flight 并发查询 |
| 23 | `traits: SharedVec<Trait>` | `Fcu::decl_table[DeclId]`（`DeclKind::Trait`） | 稠密 `DeclId` 索引，O(1) 访问替代 O(N) 线性扫描 |
| 24 | `implementations: SharedVec<Implementation>` | `Fcu::impl_index: FrozenImplIndex`（SwissTable）+ `DeclTable` | 按 `(TraitId, TypeHeadId)` 执行 O(1) SIMD 探测查找 |
| 25 | `functions: SharedVec<Function>` | 拆分：`Fcu::decl_table[DeclId].sig` + `Fcu::body_store[DeclId]` | **声明头与函数体分离**：签名常驻内存，函数体流式产生并在检查后即刻释放 |
| 26 | `formed_nullary_nominals: FormedNullaryNominals` | `Fcu::decl_table[DeclId].flags.is_formed_nullary()` | 由 `AnalUnit::NominalLayout` 设置的 1 个比特位 |
| 27 | `structs: SharedVec<Struct>` | `Fcu::decl_table[DeclId]`（`DeclKind::Struct`） | 拆分为 `NominalHeader`（名称/参数）+ `NominalLayout`（按需计算的字段布局） |
| 28 | `newtypes: SharedVec<Newtype>` | `Fcu::decl_table[DeclId]`（`DeclKind::Newtype`） | 稠密 `DeclId` 索引 |
| 29 | `alias_contracts: SharedVec<type_aliases::Contract>` | `Fcu::decl_table[DeclId]`（`DeclKind::TypeAlias`） | 稠密 `DeclId` 索引 |
| 30 | `enums: SharedVec<Enum>` | `Fcu::decl_table[DeclId]`（`DeclKind::Enum`） | 编译器生成的枚举直接驻留到 `Fcu::synthetic_decls`（**绝不触发 `Package::clone()`！**） |
| 31 | `statics: SharedVec<Static>` | `Fcu::decl_table[DeclId]`（`DeclKind::Static`） | 稠密 `DeclId` 索引 |
| 32 | `definition_attributes: DefinitionAttributes` | `Fcu::decl_table[DeclId].attrs` | `OpenInstance` 通过 `origin_decl: DeclId` 自动继承属性（彻底删除 `resolve_generated_definition_attributes` 的 span 反查黑魔法！） |
| 33 | `member_attributes: MemberAttributes` | `Fcu::decl_table[DeclId].member_attrs` | 按成员稠密存储的属性位图 |
| 34 | `volatile_storage: VolatileStorage` | `DeclFlags::VOLATILE` + `FieldFlags::VOLATILE` | 每个声明/字段 1 个比特位（彻底替代 `BTreeSet` 查找！） |
| 35 | `layout_alignments: LayoutAlignments` | `NominalLayout::align_override` + `FieldLayout::align_override` | 直接内联存储在 `NominalLayout` 中 |
| 36 | `match_plans: MatchPlans` | `BodyIr::match_plans` | 局部于各自函数的 `BodyIr`（`BodyIr` 释放时一并回收内存！） |
| 37 | `safety_contracts: SafetyContracts` | `Fcu::decl_table[DeclId].safety_level` + `FnVerificationSummary` | 按声明存储 `SafetyLevel` 枚举（`Safe \| Verified \| Unsafe`）+ `IS_SPEC` 位 |
| 38 | `runtime_domains: BTreeMap<RuntimeId, Term>` | `SemanticPool::runtime_env_domains[RuntimeEnvId]` | 驻留于 `SemanticPool` 中，按稠密 `RuntimeEnvId` O(1) 访问 |
| 39 | `global_runtime_deliveries: BTreeMap<RuntimeId, Expr>` | `Fcu::const_deliveries: ConcurrentMap<RuntimeEnvId, ConstDelivery>` | 按常量交付项存储（`ConstVal` / `StaticAddr` / `DefaultAllocator`） |
| 40 | `reflection_spans: ReflectionSpans` | `.flimg` `ColdMetaSection` / `Fcu::cold_meta.reflection_spans` | 仅当 `meta.*` 反射查询源码 span 时按需缺页加载 |
| 41 | `named_implementations: BTreeMap<DeclarationId, String>` | `Fcu::export_index`（`ExportSlot(Mod, Name)`）+ `DeclFlags::NAMED_IMPL` | 依据 [`incremental-architecture.md`](../incremental-architecture.md) §三.3 成为一等导出槽位 |
| 42 | `impl_slot_keys: BTreeMap<DeclarationId, ImplSlotKey>` | `Fcu::impl_index: FrozenImplIndex` | 直接编码于 SwissTable 的静态键中 |
| 43 | `contract_boundaries: BTreeMap<DeclarationId, ContractBoundary>` | `Fcu::decl_table[DeclId].boundary: ContractBoundary` | `DeclFlags` 中的 2 个比特位（`Private \| Public \| CaseDef \| TraitMethod`） |

#### 43 个遗留字段按处置类别的统计索引

为了方便阶段 D4 清零审计与各子系统负责人并行认领迁移，43 个旧字段按最终归属可分为四类：

| 处置类别 | 字段数 | 对应编号 | 迁移完成后对热路径的收益 |
|---|---:|---|---|
| **彻底删除（无替代物）** | 4 | #10, #11, #16, #18 | 消除全局自增游标竞争与 `prepare_required_root` 迷你包快照构建 |
| **压缩为位标志 / 固定头字段** | 10 | #2, #5, #12, #26, #34, #35, #37, #43, #3, #6 | 用 O(1) 比特位检测与稠密数组取代红黑树 `BTreeSet` / `BTreeMap` 查找 |
| **迁入 `Fcu` 稠密表 / `SemanticPool` / 静态 SwissTable** | 22 | #1, #7, #8, #9, #15, #17, #19–#25, #27–#33, #38–#39, #41–#42 | 全部声明与 impl 查找降为 O(1) 无锁/SIMD 索引；合成枚举无锁写入 `synthetic_decls` |
| **下沉至 `BodyIr` 局部区或 `.flimg` 冷元数据区** | 7 | #4, #13, #14, #36, #40（及 #25 函数体部分、#32 展开源联动） | `BodyIr` 随验随丢；规范路径与反射 span 隔离至冷页，热路径 0 缺页 |

#### 字段处置的关键架构不变量

上述 43 项迁移背后贯穿着四条硬性设计纪律，防止未来开发过程中 `nir::Package` 的反模式以新名字“借尸还魂”：

1. **禁止全局单调自增游标（对应 #10、#11）：** 任何跨 `AnalUnit` 共享的自增 ID 生成器都会把多线程调度顺序泄漏进语义产物与哈希值，直接破坏 `-j 1` 与 `-j 16` 的位级确定性（见 §6 门禁 2）。所有 `DeclId` 由语法骨架 `(PkgId, FileId, ItemIdx)` 预先确定性指派；所有局部 `quote` / 合成项标识由 `(owning_decl, local_idx)` 或内容哈希确定性派生。
2. **头体彻底分离（对应 #7、#25、#27、#36）：** 只要某个查询只需要知道被调方的签名、类型参数、错误/效应行或布局，就只能访问 `DenseDeclTable` 与 `NominalLayout`，严禁触发 `BodyStore` 的加载或反序列化。这保证上游 `std` 的不透明函数体在 `luna check` 期间物理上永远不会进入主存。
3. **热数据与冷元数据物理分界（对应 #4、#14、#40）：** 规范路径字符串、宏展开链与反射源码位置统归 `ColdMetaSection`。热路径类型推导、验证与代码生成只处理 32 位紧凑整数句柄，只在报错渲染、调试信息发射或显式反射查询时才触及冷页。
4. **合成声明无锁并发追加（对应 #30、#32）：** 任何阶段生成匿名返回包、错误聚合枚举或特化辅助声明，都直接按确定性键写入 `Fcu::synthetic_decls`，通过 `origin_decl: DeclId` 继承原始属性；任何路径都不允许为了插入新声明而拷贝既有世界状态。

---

### 1.2 按 Crate 与入口点的穷举替换映射

下表列出当前所有接收 `&nir::Package`（或 `Arc<Package>`、`Cow<Package>`、`&mut Package`）的下游 crate 与入口函数及其精确替换签名与架构定位。

#### A. `compiler/luna`（驱动、前端、清理、宿主 LLVM、测试、缓存）

| 文件 | 当前消费 `Package` 的入口点 | 替换签名与新架构 |
|---|---|---|
| `luna/src/frontend.rs` | `Artifact::Nir(Package)`、`check_nir_package_owned[_with_catalog]`、`check_nir_package_arc`、`check_classified_primary_function`、`check_borrowed_or_higher_order_function`、`check_nir_function_directly`、`collect_parameter_borrows` | 替换为 `Artifact::Fcu(Arc<Fcu>)`（保留 S-表达式格式化适配器 `Fcu::display_nir()` 以继续支持 `--emit nir`）；`check_fcu(fcu: &Fcu, primary_pkg: PkgId, jobs: usize)` 将主包全部 `AnalUnit::FnVerify(VerifyKey::Decl(d))` 派发至 single-flight 工作窃取线程池。**彻底删除** `cleanup_scratch_package`、`checked_unconditional`、`check_borrowed_or_higher_order_function` 与 `check_nir_function_directly`（全部统一收拢至 `FnVerify`）。 |
| `luna/src/cleanup.rs` | `prepare(&Package, ...)`、`prepare_checked_source`、`prepare_checked_source_with_scratch`、`prepare_source_impl`、`CopyCache::get_or_classify(&Package, ...)`、`trait_has_self_return(&Package, ...)`、`lower_method_call_cleanup` | **拆分并缩减约 85% 代码量：**（1）清理*验证*与 `CleanupPlan` 构造迁入 `program_verification::fn_verify`（`AnalUnit::FnVerify`），在 `FnVerificationSummary` 中存入紧凑的 `CleanupPlanRef`，零 `Package` 克隆。（2）`iir::cleanup::lower_cleanup_plan(pt: &mut PerThread<'_>, summary: &FnVerificationSummary)` 在 IIR 降码阶段把已验证的清理计划直接降为 `IirUnit` 指令。`prepare_source_impl` 的 64 轮全图循环 **100% 删除**。 |
| `luna/src/resources.rs` | `analyze(&Package, ...)`、`analyze_with_protocols`、`analyze_selected`、`ProtocolContext`（包装 `ClosedDeclarations` + `Arc<Package>`） | `ProtocolContext` 由 `Fcu::lang_items: LangItemsTable` 取代（在 `Fcu` 初始化时一次性按 `DeclId` 解析 `Copy` / `Drop` / `Once` 并经由 `AnalUnit::DeclSig` 校验）。`analyze_in_fcu(pt: &mut PerThread<'_>, entry: DeclId)` 调用 `pt.ensure_fn_verify(VerifyKey::Decl(entry))` 并返回格式化的 `FnVerificationSummary` 报告。 |
| `luna/src/protocols.rs` + `protocols/{source,splice,type_constructors}.rs` | `copy_delivery(&Package, ...)`、`analyze_moves(&Package, ...)`、`select_drop(&Package, ...)`、`check_drop_access(&Package, ...)`、`acquire_cleanup(&Package, ...)`、`analyze_cleanup(&Package, ...)`、`splice::protocol(&Package, ...)`、`type_constructors` | 全部改为接收 `pt: &mut PerThread<'_>`（或 `fcu: &Fcu`）+ `TermId` / `DeclId`。`copy_delivery` 成为由 `FrozenImplIndex` 支撑的缓存 `Fcu` 查询 `pt.ensure_copy_delivery(ty: TermId) -> CopyDelivery`。 |
| `luna/src/execution.rs` | `interpret(&Package, ...)`、`interpret_effects_with_protocols`、`ReferenceSession`、`CheckedSession` | 替换为 `interpret_in_fcu(pt: &mut PerThread<'_>, entry: DeclId, mode: ExecMode, fuel: u64) -> Result<ComptimeVal, String>`。在受检（checked）模式下，按需触发 `pt.ensure_fn_verify` 与 `pt.ensure_iir_unit`，并直接在 `Fcu` 上执行 `ComptimeVm::exec_iir(pt, entry_unit)`（见 [`03-body-ir-and-comptime.md`](03-body-ir-and-comptime.md)）。 |
| `luna/src/testing.rs` | `run[_filtered][_with_jobs](&Package, ...)`、`run_report*`、`synthesize_batch_test_root(&mut Package, ...)`、`run_native_tests` | `run_tests(fcu: &Fcu, pkg: PkgId, filter, mode, toolchain, jobs)` 枚举 `fcu.pkg_tests(pkg)`。返回错误的测试（`!E void`）直接以轻量 `IirUnit` 测试垫片生成包装入口（**绝不执行 `Package::clone()` 或 `synthesize_error_test_adapter(&mut Package)`！**）。原生测试复用共享库 CGU 与已缓存 `.flobj`，仅编译微小的测试分片 CGU（见 §3.2）。 |
| `luna/src/host/{mod,discard,intrinsic,test_entry,llvm,tools}.rs` | `llvm_ir*(&Package, ...)`、`Prepared`、`prepare_with_protocols`、`resolve_generated_definition_attributes(&Package, &iir::Package)`、`synthesize_error_test_adapter(&mut Package, ...)`、`host::intrinsic::*(Package)`、`llvm::emit(&iir::Package, ...)`、`Toolchain::compile_executable_in(ir: &str)` | 替换为 `host::build_native(fcu: &Fcu, entry: EntrySpec, opts: &HostBuildOptions) -> Result<NativeArtifact, String>`：（1）确保所有可达 `MonoKey` 的 `FnVerify` 与 `IirUnit` 闭包完备，（2）按确定性策略划分为 CGU（§3.2），（3）通过直接 LLVM-C API 并行生成并缓存 `.flobj` / `.flbc`，（4）调用 `lld` / `mold` 完成链接。`resolve_generated_definition_attributes` 彻底删除，因 `OpenInstance` 直接通过 `origin_decl.attrs` O(1) 继承属性。 |
| `luna/src/package_cache.rs` + `incremental_funnel.rs` + `packages.rs` + `package_cli.rs` + `compilation_cache.rs` | 手写 `FLPK` / `FLUB` v1–v4 `BinaryWriter` / `BinaryReader` 编解码器、`CachedParsedPackage`、`ElaboratedBase` 编解码器、`Artifact::Nir(Package)` 检查 | 替换为零拷贝 `mmap` **`.flimg` 镜像加载器与写出器**（§4）+ `CguArtifactCache`（§3.2）+ `FcuSession`（同时服务常驻 LSP/daemon 与单次 CLI）。`incremental_funnel.rs` 将 Stage 1–5 哈希直接喂入 `Fcu::dep_graph`。 |
| `luna/src/invocation.rs` + `instantiation.rs` + `macro_host.rs` + `comptime_keys.rs` + `memoization.rs` + `text_regions.rs` | `PreparedInvocation(Arc<Package>)`、`MacroPackageSession(Arc<Package>)`、`instantiation::instantiate(&Package, ...)`、`MacroAstTypes::discover(&Package, ...)`、`comptime_keys::Protocol::prepare(&Package, ...)`、`memoization::Invocation::prepare(&Package, ...)`、`text_regions::analyze_in_package(&Package, ...)` | 全部直接在 `Arc<Fcu>` + `PerThread<'_>` 上运行：宏提供者以不可变 `.flimg` 支撑的 `Fcu` 包加载；`MacroAstTypes` 在 `ExportSwissTable` 中 O(1) 查找 `meta.ast` 结构体 `DeclId`；`comptime_keys` 与 `memoization` 统一收拢进 `Fcu::comptime_memo`（见 [`03-body-ir-and-comptime.md`](03-body-ir-and-comptime.md)）；`text_regions` 直接查询 `pt.ensure_fn_verify(entry).text_region_summary`。 |

#### B. `compiler/program_verification` 与 `compiler/verification_core`

| Crate / 文件 | 当前消费 `Package` 的入口点 | 替换签名与新架构 |
|---|---|---|
| `program_verification/src/lib.rs` | `PackageSession<'a>(&'a Package)`、`SessionCaches`（带 `freeze_for_workers` / `clone_for_worker` / `merge_worker_caches` 增量搬运） | **彻底删除（DELETED）。** 替换为基于 `PerThread<'fcu>` 线程局部 bump arena 的栈上 `UnitVerify<'pt>`。跨函数摘要存放在 `Fcu::fn_summaries`（single-flight 并发表）；类型布局与 `Copy` 分类走 `Fcu` 查询——实现零工作线程缓存克隆与合并！ |
| `program_verification/src/flow.rs` | `validate_machine_operations(&Package, ...)`、`validate_machine_operations_with_jobs`、`validate_residual_contracts(&Package, ...)` | `flow::verify_unit(ctx: &mut UnitVerify<'_>, body: BodyIrRef<'_>) -> Result<FlowOutput, FlowError>`，严格运行于单个 `BodyIr` 与被调方 `DeclSig` 契约之上。产出 `flow_elisions: BitSet`（记录已证安全的 `CheckPredicate` / 溢出检查指令下标），全程零 AST 克隆。 |
| `program_verification/src/memory_effects/{mod,contracts,two_graph}.rs` | `verify_package(&Package)`、`verify_package_incremental`、`PackageOracle<'a>(&'a Package)` | `memory_effects::verify_unit(ctx: &mut UnitVerify<'_>, body: BodyIrRef<'_>) -> Result<MemoryEffectOutput, MemoryEffectError>`。`ContractOracle` 直接由 `FcuContractOracle<'pt>(&mut PerThread<'fcu>)` 实现：对 `Public` / `TraitMethod` / `CaseDef` 被调方只读 `DeclSig`，对 `Private` 被调方调用 `pt.ensure_fn_verify(callee)`（或读取当前局部 SCC 格状态）。 |
| `program_verification/src/moves.rs` + `moves/{operations,origins,effects,cleanup_memory,borrowed_code}.rs` | `analyze_in_package(&Package, ...)`、10+ 个 `analyze_in_package_with_*` 重载、`infer_callable_memory_with_*`、`callable_parameter_paths(&Package, ...)` | 收拢为单一统一入口 `moves::verify_unit(ctx: &mut UnitVerify<'_>, body: BodyIrRef<'_>, text_prov: TextProvenance) -> Result<MoveCleanupOutput, MoveError>`，直接读取 `BodyIrRef<'_>`、`Fcu` 类型/布局/Copy 查询以及被调方 `FnVerificationSummary`。 |
| `program_verification/src/copy.rs` & `drop.rs` + `drop/{plan,access,evidence}.rs` | `copy::acquire(&Package, &World, ...)`、`drop::select(&Package, ...)`、`drop::acquire_cleanup(&Package, ...)`、`drop::plan_cleanup_with_variants(&Package, ...)`、`drop::check_access(&Package, ...)` | `copy::query_delivery(pt: &mut PerThread<'_>, ty: TermId) -> Result<CopyDelivery, DiagId>` 与 `drop::plan_for_type(pt: &mut PerThread<'_>, ty: TermId, state: &OwnershipState) -> Result<CleanupPlan, DiagId>`。所有 trait/impl 查找直击 `Fcu::impl_index`（不再从 `Package` 克隆 `&World`）。 |
| `program_verification/src/memory.rs` + `memory/{effects,borrowed_layout,borrowed_code,method_contracts,text_regions}.rs` | 54+ 个接收 `Option<&Package>` 的辅助函数（`input_pointer_fields`、`owned_path_type`、`infer_memory`、`infer_text_regions`、`reachable_contains_str`） | 全部改为接收 `fcu: &Fcu`（或 `pt: &mut PerThread<'_>`）+ `TermId`。`reachable_contains_str` 退化为 O(1) 位检测：`body.flags.contains(BodyFlags::MENTIONS_STR)` 加上被调方 `summary.flags.contains(VerifyFlags::HAS_TEXT_PROVENANCE)`！ |
| `program_verification/src/purity.rs` + `purity/observations.rs` | `verify_package(&Package, ...)`、`with_definition_bodies(&Package, ...)`、`validate_defaults(&Package, ...)` | `purity::verify_unit(ctx: &mut UnitVerify<'_>, body: BodyIrRef<'_>) -> Result<PurityTier, PurityError>` + `purity::verify_default_expr(pt: &mut PerThread<'_>, decl: DeclId, default_body: BodyIrRef<'_>)`。 |
| `program_verification/src/behavior.rs` | `certify_iir_package(&mut iir::Package, ...)`（在整份 `iir::Package` 上重建 `GraphIndex`） | **直接在 `FnVerify` 内部完成计算**（针对单态函数），并对特化的 `MonoKey` 在生成 `IirUnit` 时结合被调方 `FnVerificationSummary::behavior` 进行精化——**零事后全图重扫！** |
| `program_verification/src/contracts.rs`、`declarations.rs`、`effect_usage.rs`、`observation_region.rs`、`optimization.rs`、`rejection.rs` | `PackageLookupIndexes`、`RuntimeInstanceIndex`、`declarations::Metadata(&Package)`、`elide_proven_checks(&mut Package)`、`effect_usage::check(&iir::Package, ...)`、`rejection::Memo` | `PackageLookupIndexes` / `Metadata` / `RuntimeInstanceIndex` **全部删除**（由 O(1) 的 `Fcu::decl_table[DeclId]` 取代）。`optimization::elide_proven_checks` **删除**独立树克隆 pass（已证消除点在 `flow::verify_unit` 中记录为 `BitSet`，在 `BodyIr -> IirUnit` 降码时零拷贝直接应用）。`effect_usage` 按单个 `BodyIr` / `IirUnit` 独立执行。 |
| `verification_core/src/lib.rs` | 本身已无 `Package` 依赖！但此前通过 `program_verification/src/lib.rs:23-76` 的 `CONST_GLOBAL_OWNER_TAG` 位标记技巧编码 `PlaceId { owner: u64, local: u32 }` | 将 `PlaceId` 升级为结构化类型 `enum PlaceRoot { Local(u32), ConstGlobal(DeclId), StaticGlobal(DeclId), ExternalRaw(u32) }`（8 字节、`Copy`、彻底杜绝哈希折叠冲突！）。 |

#### C. `compiler/materialization`、`compiler/iir`、`compiler/middle`、`compiler/interface`、`compiler/bitvec_opt`

| Crate / 文件 | 当前消费 `Package` 的入口点 | 替换签名与新架构 |
|---|---|---|
| `materialization/src/{lib,staged,expansion,source_queries,captured_templates,query_budget,publication,dispatch_function}.rs` | `instantiate(&Package, &roots) -> iir::Package`、`instantiate_in_source(DeclarationSource, ...)`、`extend_with_types_in_session(InstantiationSession, ...)`、`PackageSurfaceNames(&Package)`、`resolve_method_for_invocation`、`DefinitionPublisher` | 替换为**按实例按需降码器** `materialization::lower_mono_unit(pt: &mut PerThread<'_>, key: MonoKey) -> Result<IirUnit, DiagId>`（§3.1）。`DeclarationSnapshot`、`BorrowedCatalog`、`PreparedCatalog`、`ClosedDeclarations` 与 `InstantiationSession` **100% 删除**——`Fcu` *本身*就是唯一的并发事实源！ |
| `iir/src/{lib,effects,effect_values,storage,template_storage,type_links,staging,runtime_erasure}.rs` | `struct iir::Package`（20 个单体 `Vec` / `BTreeMap` 字段）、`IirSurfaceNames(&iir::Package)`、`IirLayoutWorld(&iir::Package)`、`Package::validate` | 替换为 **`IirUnit`**（按 `MonoKey` 组织的扁平 SoA 单元，§3.1）+ **`IirModuleView`**（引用 `Fcu` 的轻量句柄切片，用于访问名义类型、vtable 与静态量）。`verify_iir_unit(fcu: &Fcu, unit: &IirUnit)` 独立且并行地验证每个单元。`iir::Package` **彻底删除**。 |
| `middle/src/{lib,hir_package,hir_query,package_interface,queries}.rs` & `interface/src/lib.rs` | `Db<'sess>`、`ElaboratedPackage`、`HirPackageBox`（全程序合并 HIR）、`CompilerInstance::hir_arena` | `middle::Db` 与 `ElaboratedPackage` 由 `Fcu` + `HirStore`（归属于 `Fcu` 的包/文件级 HIR arena，零全程序 HIR 合并！）取代。`CompilerInstance` 收敛为仅持有 `Session` + `Arc<Fcu>` + `Vfs` 的薄门面。 |
| `bitvec_opt/src/*.rs` & `luna/src/host/llvm/bitvec_opt_bridge.rs` | `bitvec_opt` 本身已无 `Package` 依赖；`bitvec_opt_bridge.rs` 此前读取 `&iir::Package` 与 `&nir::program::Expr` | `bitvec_opt_bridge.rs` 直接从 `&IirUnit` 将结构化 `IirOp::BitVec*` 区域降码为 `bitvec_opt::Region`，严格保留 `BehaviorBoundary`，并将综合结果缓存于 `Fcu::bitvec_synth_cache`（按规范 `Region` 哈希 + `TargetProfile` 内容寻址）。 |
| 上游支撑 crate（`nir`、`type_resolution`、`ptc`、`intrinsic`、`comptime_interpretor`、`elaboration`） | `nir::{layout,type_id,phases,normal_forms,copy_budget,reachable,completed_values}`、`type_resolution::{dispatch,implementation,capabilities,associated}`、`ptc::declaration_theory`、`intrinsic::LangItems::bind_source_traits(&Package, ...)`、`comptime_interpretor::Interpreter::new(&Package)` | 与配套规范 `01` / `02` / `03` 对齐：直接为 `&Fcu` 实现 `LayoutWorld` 与 `TypeIdWorld`；`type_resolution` 与 `ptc` 直接查询 `&Fcu` / `SemanticPool`；`LangItems` 从 `Fcu::export_index` 绑定 `DeclId`；`comptime_interpretor` 直接运行在 `PerThread<'fcu>` + `BodyIr` 上；`nir::program::Package`、`nir::phases::*`、`nir::copy_budget::clone_reachable_declaration_source` 与 `nir::codec` **100% 删除**。 |

> [!NOTE]
> **S-表达式 `Display` 合规契约（[`AGENTS.md`](../../../../../AGENTS.md) §5）：** 每一个新增的 IR 与证书类型（`FnVerificationSummary`、`CleanupPlan`、`IirUnit`、`CguPlan`、`FlimgHeader`）都必须通过 `struct DisplayWithFcu<'a, T>(&'a Fcu, &'a T)`（对于上下文无关的头部类型则直接实现 `Display`）提供确定性的 Lisp 风格 S-表达式格式化输出，包含规范的字符串/符号转义与确定性字段排序。这样在彻底删除 `nir::Package` 后，`--emit nir`、`--emit iir` 以及调试转储的可观测性与回归测试能力依然 100% 保留。

#### S-表达式诊断转储规范与示例

为便于验证工具与黄金快照测试在无 `nir::Package` 条件下保持 100% 位级确定性，所有新增核心产物的 `DisplayWithFcu` 格式化输出遵循四条统一约定：
1. **符号转义：** 所有字符串与规范路径均使用双引号包裹并按标准转义（`\"`、`\\`、`\n`、`\t`），标识符符号使用全小写连字符风格（kebab-case）。
2. **规范排序：** 集合型字段（位标志名称、被调方列表、清理点、CGU 内函数列表）一律按规范序（`DeclId` 升序、指令下标升序或字典序）输出，绝不直接遍历 `HashMap` / `DashMap` 迭代顺序。
3. **零内存地址泄漏：** 严禁在 S-表达式中打印原始指针地址或不稳定内部哈希种子；所有引用统一以规范声明路径或局部稳定索引呈现。
4. **冷路径按需读取：** 仅在用户显式传入 `--emit nir`、`--emit iir` 或启用调试转储时，才从 `.flimg` 的 `ColdMetaSection` 读取 `CanonicalDeclarationPath` 还原可读名称。

以下是三类核心下游产物的规范 S-表达式输出示例：

```lisp
;; 1. FnVerificationSummary 证书转储
(fn-verify-summary
  (key (decl "json_kit.parser.parse_string"))
  (boundary private)
  (safety safe)
  (purity P3)
  (memory arg-mem-read-write)
  (flags (affine-once-verified has-text-provenance nounwind nofree nosync))
  (stack-bound (upper-bounded 128))
  (error-row (row "json_kit.ParseErr"))
  (effect-row (row))
  (flow-elisions (bits 3 7 14))
  (cleanup-sites ((node 19 (invoke "std.collections.Vec.drop" (env-slot 0))))))

;; 2. IirUnit 单态化单元转储（保留错误与代数效应分离操作）
(iir-unit
  (mono-key (decl "std.collections.Vec.push") (type-args (u8)) (env-shape custom-alloc-ptr))
  (physical-key (erased-abi (u8)) (env-abi ptr-carrier))
  (env-params ((slot 0 (ptr "std.mem.Arena"))))
  (params ((local 0 (ptr (vec u8))) (local 1 u8)))
  (return-ty void)
  (error-row (row "std.mem.AllocErr"))
  (effect-row (row))
  (behavior (memory arg-mem-read-write) (flags (nofree nosync)))
  (ops
    (0 (field-addr (local 0) 0))
    (1 (call-mono "std.collections.Vec.reserve_one" (env-arg 0)))
    (2 (error-elim (on-error propagate)))
    (3 (ret void))))

;; 3. CguPlan 与 FlimgHeader 摘要转储
(cgu-plan
  (cgu-id "json_kit.parser#0")
  (lto-mode thin-lto)
  (artifact-kind flbc)
  (defined-count 42)
  (external-count 11))

(flimg-header
  (magic "FLIM")
  (version 1)
  (target-bits 64)
  (flags (module-shard has-bodies))
  (chunks 4)
  (sections ((0 0 4096 1) (1 4096 32 4) (2 8192 512 18))))
```

#### 四大高风险子系统的迁移边界详解

在实际执行第 1.2 节的替换映射时，以下四个子系统最容易误把旧单体设计带入新架构，必须明确迁移红线：

1. **`luna/src/cleanup.rs` 的解耦（缩减约 85% 代码量）：** 旧版 `cleanup.rs` 把“清理合法性验证（检查是否漏析构、双重释放、移动后使用）”与“清理代码生成（把析构调用插入控制流图）”混杂在同一个 64 轮物化循环里。新架构下，前者 100% 归属 `program_verification::moves` / `drop`（作为 `FnVerify` 第 4 步，产出紧凑的 `cleanup_sites` 切片），后者 100% 归属 `iir::cleanup::lower_cleanup_plan`（在 `BodyIr -> IirUnit` 降码期间按表直接发射 `IirOp::CleanupScope` / `IirOp::DropCall`）。`cleanup.rs` 不再持有任何 `Package` 或 `iir::Package` 副本。
2. **`program_verification::PackageSession` 与 `SessionCaches` 的彻底移除：** 严禁为了平滑迁移而保留“每个线程一份 `Fcu` 局部缓存副本再合并”的模式。所有跨函数复用结果（`FnVerificationSummary`、`CopyDelivery`、`DropGlue`、`NominalLayout`）都直接走 `Fcu` 的并发 single-flight 表；`UnitVerify<'pt>` 仅在 `pt.scratch` 中持有单函数生命周期内的瞬时分析状态（如当前函数的局部两图状态与活跃变量位图），函数验证结束立即随 arena 归零。
3. **`materialization` 快照抽象的连根拔除：** 旧版 `DeclarationSnapshot`、`BorrowedCatalog`、`PreparedCatalog` 与 `ClosedDeclarations` 的存在理由是“屏蔽 `nir::Package` 在验证期间被动态插入合成枚举的可变性”。在 `Fcu` 架构中，既有声明表与 `SemanticPool` 对已提交条目只追加、永不搬移或失效既有 ID，因此 `materialization` 直接持有 `&mut PerThread<'fcu>` 并发读取即可，不再需要任何形式的世界快照封装。
4. **`middle::Db` 与 `HirPackageBox` 的去单体化：** 旧版将所有依赖包与主包的 HIR 合并为一个全程序 `HirPackageBox`。新架构中，`HirStore` 按 `(PkgId, FileId)` 独立管理文件级 HIR arena；一旦某个闭合上游包生成完 `.flimg`，其全部文件级 HIR arena 立即整块释放，内存中仅保留按需映射的 `.flimg` 与 `Fcu` 索引。

#### 宏宿主、调用记忆化与受检解释器的无 `Package` 接线

除验证与代码生成外，`compiler/luna` 中的元编程与解释执行入口此前同样强耦合于 `Arc<nir::Package>`，其迁移路径遵循以下统一纪律：

- **宏提供者（`macro_host.rs`）：** 宏提供包在构建完成后即固化为不可变 `.flimg` 归档，宿主直接将其作为只读上游包挂载进 `Fcu`。`MacroAstTypes::discover` 不再线性扫描 `Package::structs`，而是直接对 `meta.ast` 模块执行静态 `ExportSwissTable` 的 O(1) SIMD 查找，定位全部 AST 节点 `DeclId`。
- **调用键与纯求值记忆化（`invocation.rs`、`comptime_keys.rs`、`memoization.rs`）：** 旧版需要为每次 `comptime` / 宏调用准备独立的 `PreparedInvocation(Arc<Package>)` 与 `Protocol::prepare(&Package)`；新架构下，所有纯 `comptime` 求值键均由规范化的 `DeclId` 与驻留 `TermId` / `ComptimeVal` 哈希组成，直接存入 `Fcu::comptime_memo`（见 [`03-body-ir-and-comptime.md`](03-body-ir-and-comptime.md)），跨线程共享且天然支持 `.flimg` 持久化。
- **受检模式解释器（`execution.rs`）：** `interpret_in_fcu(pt, entry, mode, fuel)` 取消了旧版 `ReferenceSession` 与 `CheckedSession` 各自拷贝全程序图的做法：在受检模式下，仅沿动态执行实际抵达的调用边按需触发 `pt.ensure_fn_verify` 与 `pt.ensure_iir_unit`，直接在 `Fcu` 上通过 `ComptimeVm::exec_iir` 解释执行，大幅降低解释器模式单测的启动时间与内存峰值。

---

## 2. 按 `AnalUnit` 流式执行的资源、清理与内存效应验证（`FnVerify`）

### 2.1 为何全程序验证可以坍缩为按 `AnalUnit` 流式验证

旧架构在 `luna check` 期间被迫物化全程序调用图，表面上看似是因为清理与可达性分析需要跨函数信息，但实际上 Flurry 的语言规范本身就已经在语法与语义层面上确立了严格的模块化验证边界（参见 [`docs/compilation/incremental-architecture.md`](../incremental-architecture.md) §三.1、[`docs/resource-management/memory-effects.md`](../../resource-management/memory-effects.md) 与 [`docs/resource-management/reachability.md`](../../resource-management/reachability.md)）：

- **公开接口完全自包含：** `pub fn`、`open fn`、`trait` 方法以及 `case def` **绝不**跨模块或跨包从函数体反推 `outcomes`、`&r T` 可达性关系、错误行（error row）或代数效应行（effect row）。调用方在验证调用点时，**严格且仅仅**依据被调方的已声明签名（`AnalUnit::DeclSig`）；被调方函数体是否满足该声明契约，由被调方自身的 `FnVerify` 独立检验。
- **私有辅助函数局限于单模块：** 同模块内的私有辅助函数与闭包允许局部推导内存足迹（footprint）与可达性来源，因此调用方仅需依赖被调方的不可变 **`FnVerificationSummary`**（`AnalUnit::FnVerify`），而无需读取被调方的 `BodyIr` 或将其物化进自己的草稿包。
- **泛型与 `open fn` 特化：** 泛型模板在定义点完成结构性检查（良型性、定义点语义约束、语法安全层级与签名契约）；其具体单态化实例（`OpenInstanceId`）与非泛型主函数则按规范化的 `VerifyKey` 执行一次完整的 `FnVerify`——通过 `Fcu` 的 single-flight 并发去重机制在全编译会话中共享同一份验证证书，彻底杜绝 19 个工作线程重复验证同一批 `std` 辅助函数的灾难。

#### 公开边界与私有边界的验证差异示例（Flurry）

下面的 Flurry 代码展示了两种边界在 `FnVerify` 调度上的本质区别：

```flurry
enum ParseErr {
    UnexpectedEof,
    InvalidSyntax,
}

-- 公开接口（ContractBoundary.Public）：
-- 签名已完整声明参数权限、outcomes 契约与错误行；
-- 任意调用方验证 parse_entry 时，仅读取其 DeclSig，绝不阻塞等待其函数体 FnVerify。
pub fn parse_entry(input: str, cursor: *u32) -> !ParseErr u32
    where outcomes write(cursor)
{
    return parse_atom(input, cursor)!;
}

-- 同模块私有辅助函数（ContractBoundary.Private）：
-- 允许局部推导内存足迹与文本可达性；
-- 调用方 parse_entry 通过 ensure_fn_verify(Decl(parse_atom))
-- 获取其不可变 FnVerificationSummary。
fn parse_atom(input: str, cursor: *u32) -> !ParseErr u32 {
    if cursor.* >= input.len() {
        return error ParseErr.UnexpectedEof;
    }
    cursor.* = cursor.* + 1;
    return cursor.*;
}
```

反例（违反公开边界自包含契约）：若上述 `parse_entry` 的签名遗漏了 `outcomes write(cursor)`，而函数体调用了写入 `cursor` 的私有辅助函数 `parse_atom`，则 `parse_entry` 自身的 `FnVerify` 会立即报出 `E7301` 拒绝；但 `parse_entry` 的外部调用方**绝不会**悄悄继承 `parse_atom` 的隐式写入效应——从而保证公开模块接口的变更隔离与增量 Early Cutoff 绝对健全。

#### 规范验证工作单元键（`VerifyKey`）

```rust
/// `Fcu` 内部的规范验证工作单元标识。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum VerifyKey {
    /// 非泛型运行时函数、方法、静态初始化器或测试函数体。
    Decl(DeclId),
    /// 具体单态化 / `open fn` / `quote` 展开后的运行时实例。
    Instance(OpenInstanceId),
    /// 按类型划分的 `Drop` 析构义务与清理计划验证（针对 `TermId` 的 `Drop`）。
    DropGlue(TermId),
}
```

三种 `VerifyKey` 变体覆盖了全部需要资源、流分析与清理验证的实体：

| `VerifyKey` 变体 | 典型触发来源 | 输入主体 | 结果归属与复用范围 |
|---|---|---|---|
| `VerifyKey::Decl(DeclId)` | 非泛型 `fn` / 方法、`static` 初始化器、`test name { ... }` | `Fcu::body_store[DeclId]`（或 `.flimg` 按需页） | 全 `Fcu` 共享，且写入 `.flimg` `FnSummarySection` |
| `VerifyKey::Instance(OpenInstanceId)` | `open fn` 派发、`inline when` 分支特化、`quote` 展开、具体泛型 `Drop` 实现 | `Fcu::open_instances[id].body`（经 `Hole` 规范化去重） | 跨所有相同规范实参的调用点复用，避免重复验证 |
| `VerifyKey::DropGlue(TermId)` | 结构化局部变量的析构路径、`Vec` / `Box` 元素析构、`Drop` 实现校验 | 基于 `TermId` 布局与 `FrozenImplIndex` 构造的清理义务图 | 按规范 `TermId` 缓存一次，彻底消除 `cleanup.rs` 的 64 轮迭代 |

---

### 2.2 `FnVerificationSummary`：紧凑且不可变的按函数验证证书

每一个完成 `FnVerify` 的函数都会在 `Fcu::fn_summaries` 中发布一份极小、不可变、与 `#[repr(C)]` 二进制兼容的验证证书（平均仅占约 64–128 字节），并且**原样落盘**到 `.flimg` 的 `FnSummarySection` 中供下游包零拷贝直接读取：

```rust
/// 打包进 `FnVerificationSummary` 单个 `u32`（4 字节）中的验证位标志。
#[repr(transparent)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct VerifyFlags(pub u32);

impl VerifyFlags {
    pub const IS_PURE: u32               = 1 << 0;
    pub const IS_UNSAFE: u32             = 1 << 1;
    pub const IS_SPEC: u32               = 1 << 2;
    pub const HAS_TEXT_PROVENANCE: u32   = 1 << 3; // 仅当函数体或被调方触及 `str` 时置位
    pub const TERMINATES: u32            = 1 << 4; // LLVM `willreturn`（P4 循环或递归 SCC 绝不置位）
    pub const NO_TRAP_OR_UNWIND: u32     = 1 << 5; // LLVM `nounwind`（存在任意未消除检查/陷阱时清除）
    pub const NO_FREE: u32               = 1 << 6; // LLVM `nofree`
    pub const NO_SYNC: u32               = 1 << 7; // LLVM `nosync`（存在 volatile / atomic 时清除）
    pub const MAY_ABORT_OOM: u32         = 1 << 8; // DefaultAllocator OOM -> runtime_abort()
    pub const HAS_NON_DIRECT_EFFECT: u32 = 1 << 9; // 需要定界续体 / 控制流 ABI
    pub const HAS_DYNAMIC_CALL: u32      = 1 << 10;
    pub const CONSERVATIVE_FALLBACK: u32 = 1 << 11; // 预算耗尽 -> 退化为保守 P0 行为
    pub const AFFINE_ONCE_VERIFIED: u32  = 1 << 12; // 所有 Once / 仿射移动义务已履行
    pub const NEEDS_DROP_GLUE: u32       = 1 << 13; // 函数体包含 >= 1 个非平凡清理点
}

/// 1 字节 Pod 枚举编码（在 `.flimg` 磁盘上存储为 `RawTag(u8)`）。
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SafetyLevel { Safe = 0, Verified = 1, Unsafe = 2 }

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PurityTier { P0 = 0, P1 = 1, P2 = 2, P3 = 3, P4 = 4, P5 = 5 }

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MemoryEffect { None = 0, ArgMemRead = 1, ArgMemReadWrite = 2, ReadOnly = 3, Unknown = 4 }

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ContractBoundary { Private = 0, Public = 1, CaseDef = 2, TraitMethod = 3 }

/// 存放在 `Fcu` 与 `.flimg` 中的紧凑不可变验证证书。
/// 固定头部尺寸：96 字节（1.5 条缓存行），显式填充，零堆指针！
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FnVerificationSummary {
    /// 用于 `DepGraph` `Dependee::FnSummary` Early Cutoff 的 128 位内容哈希。
    pub summary_hash: [u8; 16],
    pub flags: VerifyFlags,
    pub safety_level: u8,         // SafetyLevel
    pub purity_tier: u8,          // PurityTier
    pub memory_effect: u8,        // MemoryEffect
    pub boundary: u8,             // ContractBoundary
    /// 经认证的有界栈帧估算字节数（服务于 `03` 中的 `Op::ReflectUnary(BoundedStackBytes)`）。
    pub stack_bytes: u32,
    /// `0 = Unbounded/Recursive`，`1 = ExactBounded`，`2 = UpperBounded`。
    pub stack_bound_kind: u8,
    pub _pad0: [u8; 3],

    /// 规范驻留的错误行与代数效应行（严格分离的 ABI！）。
    /// 不存在时为 `TermId::EMPTY_ROW`。
    pub error_row: TermId,
    pub effect_row: TermId,

    /// 存放在 `Fcu::summary_extra: [u32]` 中的紧凑载荷切片（为空时长度均为 0）：
    /// 1. 双图内存效应足迹（覆盖参数与视图槽位的 reads / writes / kills / allocs）。
    pub footprint: ExtraSlice,
    /// 2. 返回值可达性边（`&r T`：param_slot + field_path -> 返回值依赖）。
    pub reachability: ExtraSlice,
    /// 3. 按参数的 `PointerParamAttrs` + `AffineParamDisposition`（`Copy | Move | BorrowRead | BorrowMut`）
    ///    + 已证明的 `separated(param_i, param_j)` 参数对（直接用于 LLVM `noalias`）。
    pub param_contracts: ExtraSlice,
    /// 4. 已验证的清理计划：`(body_node_idx: u32, CleanupAction)` 列表 + 所需 `DropGlue(TermId)` 根集合。
    pub cleanup_sites: ExtraSlice,
    /// 5. 已证检查消除位图（按 `BodyIr` 指令下标索引：已证明安全的 `CheckPredicate` / 溢出检查）。
    pub flow_elisions: ExtraSlice,
    /// 6. 文本区域摘要（仅在 `VerifyFlags::HAS_TEXT_PROVENANCE` 置位时非空）。
    pub text_regions: ExtraSlice,
    /// 7. 调用点特定行为覆盖（用于间接调用与 direct passing 效应处理器）。
    pub callsite_behaviors: ExtraSlice,
}
```

#### 精确字节布局与字段对齐表

`FnVerificationSummary` 被严格设计为 **96 字节固定长度的 `#[repr(C)]` Pod 结构**（7 个 `ExtraSlice` 各占 8 字节：`offset: u32` + `len: u32`），没有任何平台相关指针或未初始化隐式填充字节，从而既可直接作为内存结构又可直接作为磁盘 `.flimg` 切片做零拷贝映射：

| 字节偏移 | 大小（字节） | 字段 | 对齐与语义说明 |
|---:|---:|---|---|
| `0x00..0x10` | 16 | `summary_hash` | 覆盖规范化后全部标量契约字段及 5 个对外可观测 `ExtraSlice`（`footprint`、`reachability`、`param_contracts`、`text_regions`、`callsite_behaviors`）的 128 位 `xxh3_128` 摘要，**显式排除**仅用于自身降码的内部 `BodyIr` 索引（`cleanup_sites`、`flow_elisions`）；用于 Stage 5 Early Cutoff |
| `0x10..0x14` | 4 | `flags` | 14 位 `VerifyFlags` 认证位图（高 18 位保留并强制清零） |
| `0x14..0x18` | 4 | `safety_level`, `purity_tier`, `memory_effect`, `boundary` | 4 个 1 字节 `RawTag(u8)` 编码，读取时经合法范围校验 |
| `0x18..0x1C` | 4 | `stack_bytes` | 经认证的有界栈帧估算值（字节），当 `stack_bound_kind == 0` 时固定为 `0` |
| `0x1C..0x20` | 4 | `stack_bound_kind`, `_pad0[3]` | 显式 3 字节清零填充，保证按字节比较与哈希的确定性 |
| `0x20..0x28` | 8 | `error_row`, `effect_row` | 两个 4 字节 `TermId`；物理上分开存储以在数据结构层杜绝错误行与效应行混用 |
| `0x28..0x60` | 56 | 7 × `ExtraSlice`（各 8 B） | `footprint`、`reachability`、`param_contracts`、`cleanup_sites`、`flow_elisions`、`text_regions`、`callsite_behaviors` |

#### 7 个 `ExtraSlice` 载荷的零拷贝 `[u32]` 编码规范

为了使 `FnSummarySection`（Section 8）能够与内存中的 `Fcu::summary_extra: [u32]` 完全二进制同构、`FnVerificationSummary` 不含任何堆指针，7 个可变长切片统一采用紧凑的 32 位字对齐、确定性排序的 Pod 编码存入连续的 `summary_extra: [u32]` 池中（空切片一律使用 `{ start: 0, len: 0 }`）：

| `ExtraSlice` 字段 | 规范 `[u32]` 线格式编码布局 | 典型平均占用 | 下游消费者 |
|---|---|---:|---|
| `footprint` | 紧缩效应原子 `(kind_tag: u8, param_or_view_slot: u16, path_depth: u8)` 后接 `path_depth` 个 `u32` 字段索引字，按 `(kind_tag, slot, field_path)` 字典序排序；覆盖参数槽与内存视图谓词上的 `reads` / `writes` / `kills` / `allocs` | 0–24 B | `memory_effects`（私有被调方效应合并） |
| `reachability` | `(return_projection_path, source_param_slot, source_field_path)` 编码从输入指针/切片/视图路径到返回值（含返回结构体/枚举嵌套字段）的 `&r T` 来源边 | 0–16 B | `memory_effects`、`moves` |
| `param_contracts` | 头字 `[param_count: u16 \| separated_pair_count: u16]` + `param_count` 个紧缩参数描述符（`PointerParamAttrs`：`readonly`/`nonnull`/`nocapture`/`captures(none)`/`dereferenceable_bytes` + `AffineParamDisposition`：`Copy \| Move \| BorrowRead \| BorrowMut`）+ `separated_pair_count` 个规范排序对 `(param_i: u16, param_j: u16)`（满足 `param_i < param_j`），直供 LLVM `noalias` 发射 | 8–32 B | `moves`、`IirUnit`、LLVM `noalias`/`readonly` 发射 |
| `cleanup_sites` | 排序记录序列 `(body_node_idx: u32, action_header: u32, payload_words...)`，记录作用域退出、覆写、提前返回、错误传播与展开清理动作（`Invoke(drop_mono_or_decl)`、`Release`、`DropTraitObject`、`SwitchVariant`、`IfConstructed`），尾部附带去重后的必需 `DropGlue(TermId)` 根列表 | 0–48 B | `iir::cleanup::lower_cleanup_plan` |
| `flow_elisions` | 按 `BodyIr` 指令索引组织的小端 `u32` 紧凑位图（`word = idx / 32`, `bit = idx % 32`）；位 `i == 1` 认证指令 `i`（`CheckPredicate`、除零、移位或溢出检查）已由标量流分析证明冗余，可直接降为保条件 `IirOp::Discard` | 0–16 B | `materialization::lower_mono_unit`（零拷贝跳过已证检查） |
| `text_regions` | 除非置位 `VerifyFlags::HAS_TEXT_PROVENANCE`，否则恒为空（`len == 0`）；非空时存储已认证的 `str` 缓冲归属依赖，将输出/存储文本切片映射回输入缓冲存活期 | 0 B（绝大多数函数） | `memory::text_regions` |
| `callsite_behaviors` | 排序记录序列 `(body_node_idx: u32, behavior_bits: u32)`，提供间接调用（闭包、函数指针、trait 对象）与直接传递代数效应处理器处的调用点级属性增强 | 0–16 B | 直接 LLVM-C 调用点属性发射 |

由于绝大多数普通辅助函数既不触及 `str`、也没有复杂的间接调用点覆盖，这 7 个切片中有 4–5 个的长度通常为 `0`（完全不占用 `summary_extra` 空间），从而使全程序数千个函数的验证证书平均总大小稳定控制在 ~96–128 字节区间内。

#### `summary_hash` 与增量 Early Cutoff 的协同机制

假设开发者在私有辅助函数 `parse_atom` 内部重写了一个局部循环的实现方式，或者增加了注释与内部临时变量，但其对外表现出的内存效应（`footprint`）、返回值可达性（`reachability`）、纯度层级（`purity_tier`）、异常/终止属性（`flags`）与参数契约（`param_contracts`）完全不变：
1. `parse_atom` 的 `FnBody` 和 `FnVerify` 被重新执行。
2. 新的 `FnVerificationSummary` 与旧摘要的 `summary_hash` 逐字节相等（`summary_hash` 刻意**排除**仅用于自身降码的局部 `BodyIr` 节点下标，如 `cleanup_sites` / `flow_elisions` 中的指令索引，仅对**对外可见的语义契约字段**哈希——调用方永远不会依赖被调方内部的指令下标！）。
3. `DepGraph` 在检测到 `Dependee::FnSummary(parse_atom)` 的 `summary_hash` 未变后，立即触发 **Early Cutoff**：所有调用 `parse_atom` 的同模块函数一律标记为 `Clean`，无需重新验证！

**为何该设计彻底消除了全部旧版开销：**
- **零 `Expr` 指针：** `cleanup_sites` 与 `flow_elisions` 直接索引扁平 `BodyIr` 的指令下标（`u32`），天然可序列化且无需任何树结构深拷贝。
- **零 `BehaviorAttributes` 事后全图重扫：** `flags`（`TERMINATES`、`NO_TRAP_OR_UNWIND`、`NO_FREE`、`NO_SYNC`）、`memory_effect`、`param_contracts`（含 `separated(i, j)`）以及 `callsite_behaviors` 已经完整承载了此前在 `program_verification::behavior::certify_iir_package` 中需要第二遍全程序扫描才能计算出的全部 LLVM 认证属性。
- **生成枚举零 `Package::clone()`：** elaboration 或清理降码过程中产生的匿名枚举或内部返回包直接通过无锁并发插入驻留到 `Fcu::synthetic_decls`（分配确定的 `DeclId`）——绝不会触发 `nir::Package` 克隆。

---

### 2.3 按需驱动验证与局部 Tarjan SCC 不动点

当任意工作线程执行 `pt.ensure_fn_verify(key)` 时，调度遵循严格的四步状态机：

```text
pt.ensure_fn_verify(key: VerifyKey) -> Result<FnSummaryId, DiagId>:
  1. 快速路径（无锁原子读取）：
     if fcu.unit_state(AnalUnit::FnVerify(key)) == Done(summary_id):
         record_dep(current_unit, Dependee::FnSummary(key))
         return Ok(summary_id)

  2. Public / TraitMethod / CaseDef 短路（仅用于调用方查询，不用于自身验证）：
     当验证调用方 A 且 A 调用被调方 B 时：
       - 若 B.boundary != ContractBoundary::Private：
           仅从 `pt.ensure_decl_sig(B)` 读取 B 的已声明契约！
           （甚至不必等待 B 的 FnVerify 完成——B 的函数体将独立对照自身声明签名进行校验！）
       - 若 B.boundary == ContractBoundary::Private（同模块私有辅助函数）：
           调用 `pt.ensure_fn_verify(B)`。

  3. Single-flight 认领与跨线程环检测（经由 Fcu wait-edge 图，见 `02`）：
     match fcu.try_claim_unit(AnalUnit::FnVerify(key), pt.tid):
       Claimed => run_fn_verify_unit(pt, key)
       InProgress { owner_tid } =>
         if fcu.wait_graph.would_form_cycle(pt.tid, owner_tid, key):
             // 仅对相互递归的 PRIVATE 函数触发！
             promote_to_local_scc_fixpoint(pt, key)
         else:
             // 在持有者完成前窃取其他就绪 AnalUnit（绝不让 CPU 核心空等！）
             pt.park_or_steal_until_done(AnalUnit::FnVerify(key))
```

#### 局部 Tarjan SCC 不动点（严格限定于相互递归的私有函数）

对于大约 98% 的无环函数或带有公开边界的函数，`FnVerify` 仅需**单遍执行一次**，完全不需要任何迭代。只有当同一模块内存在相互递归的私有函数对或函数环（例如递归下降解析器中的 `parse_value` <-> `parse_array`）时，才会触发局部 SCC 提升：

1. **SCC 发现：** 从形成环的那条等待边出发，仅在模块局部私有调用图上运行 Tarjan 强连通分量算法（只读取轻量的 `BodyIr::direct_callees` 切片——时间复杂度 O(|SCC|)，现实代码中通常仅有 2–6 个函数）。
2. **SCC 认领与确定性协调权裁决：** 发现环的线程通过单一 `SccGuard` 认领该 SCC 内全部尚未被认领的单元。若另一个线程已经持有该 SCC 的某个成员，则持有成员中**最小规范 `DeclId`** 的线程确定性地赢得整个 SCC 的协调权，其余线程释放局部等待并转去窃取其他就绪任务——该全序打破了死锁对称性，同时保证调度与结果完全确定。
3. **单调 Kleene 迭代（全程在 `PerThread` 的 bump arena 内运行）：**
   - 将每个成员 `u ∈ SCC` 初始化为抽象格底元素 `⊥`：
     - `memory_effect = MemoryEffect::None`、`footprint = ∅`、`reachability = ∅`、`text_regions = ∅`、`has_text_provenance = false`。
     - **健全性铁律（源自 `behavior.rs:5`）：** 含环 SCC 中的每一个成员强制固定 `terminates = false`（递归 SCC **绝不**获得 LLVM `willreturn` 属性），且除非静态证明了结构化终止度量（structural termination measure），否则 `purity_tier` 封顶为 `P4`（不得升格为保证停机的 `P5`）。
   - 循环迭代直至不动点收敛（上限硬性约束为 `MAX_SCC_ROUNDS = 16`；若超出预算，则全部成员安全退化至保守格顶 `MemoryEffect::Unknown` 并置位 `VerifyFlags::CONSERVATIVE_FALLBACK`）：
     - 按规范 `DeclId` 升序遍历每个 `u ∈ SCC`，调用 `verify_body_once(pt, u, &scc_table)`。
     - 将得到的 `new_summary` 与 `scc_table[u]` 做单调并运算（monotone join `⊔`）。
     - 若本轮没有任何成员的抽象状态发生变化，立刻跳出循环！
4. **原子发布与最终清理/诊断定稿：**
   - 使用收敛后的不动点摘要对每个 `u ∈ SCC` 运行最后一遍定稿遍历，精确发射所有违约诊断（如有）并固化 `cleanup_sites` 与 `flow_elisions`（确保迭代中间态的假阳性诊断不会泄漏，也确保最终清理计划与收敛后的可达性完全一致）。
   - 将整个 SCC 全部成员的 `FnVerificationSummary` 一次性原子发布至 `Fcu::fn_summaries`，并唤醒所有挂起的等待者。

#### 具体演练：相互递归私有解析器对的 Kleene 收敛过程

考虑同一模块内的两个私有函数：

```flurry
-- 相互递归的私有函数对：parse_value <-> parse_array
-- 二者均未显式标注 outcomes，须由局部 Tarjan SCC 推导并认证。
fn parse_value(src: str, pos: *u32) -> !ParseErr u32 {
    if pos.* >= src.len() {
        return error ParseErr.UnexpectedEof;
    }
    if src.byte_at(pos.*) == 91 { -- '['
        return parse_array(src, pos)!;
    }
    pos.* = pos.* + 1;
    return pos.*;
}

fn parse_array(src: str, pos: *u32) -> !ParseErr u32 {
    pos.* = pos.* + 1; -- 跳过 '['
    let elem = parse_value(src, pos)!;
    return elem;
}
```

下表跟踪 `SCC = { parse_value, parse_array }` 在 `pt.scratch` 中的逐轮收敛过程：

| 迭代轮次 | `parse_value` 状态 | `parse_array` 状态 | 是否继续迭代 |
|---|---|---|---|
| **初始化 (`⊥`)** | `mem=None`, `footprint=∅`, `HAS_TEXT_PROVENANCE=false`, `TERMINATES=false` | `mem=None`, `footprint=∅`, `HAS_TEXT_PROVENANCE=false`, `TERMINATES=false` | 进入第 1 轮 |
| **第 1 轮** | 读写 `pos.*`，读取 `src` (`str`) -> `mem=ArgMemReadWrite`, `footprint={read(src), rw(pos)}`, `HAS_TEXT_PROVENANCE=true` | 读写 `pos.*`，调用 `parse_value`（并入第 1 轮状态）-> `mem=ArgMemReadWrite`, `footprint={read(src), rw(pos)}`, `HAS_TEXT_PROVENANCE=true` | 状态有变化 -> 进入第 2 轮 |
| **第 2 轮** | 调用 `parse_array` 并入其第 1 轮状态 -> 与自身第 1 轮完全相同 | 调用 `parse_value` 并入其第 1 轮状态 -> 与自身第 1 轮完全相同 | **无变化，不动点收敛！** |
| **定稿与发布** | `TERMINATES=false`（硬不变量）、`purity<=P4`、无诊断错误；原子发布两个 `FnVerificationSummary` | 同左 | 结束并唤醒等待者 |

**边界与失败情形分析：**
- **单调性保证终止：** 有限格元素（`MemoryEffect` 高度 5、`PurityTier` 高度 6、参数槽位集合大小有界）与 `MAX_SCC_ROUNDS = 16` 双重保证永不死循环。
- **公开函数打断 SCC：** 如果 `parse_array` 被改为 `pub fn`，则 `parse_value` 调用 `parse_array` 时在第 2 步直接短路读取 `parse_array` 的 `DeclSig`，根本不形成等待环，两个函数各自单遍完成验证并在完全不同的 CPU 核心上并行执行。
- **多线程并发认领无死锁论证：** 假设线程 T1 正在验证私有函数 `A` 并等待私有函数 `B`，而线程 T2 同时正在验证 `B` 并等待 `A`。在 `Fcu` 的 wait-edge 图中，`T1 -> B(owner=T2)` 与 `T2 -> A(owner=T1)` 立即被 `would_form_cycle` 检测到。由于全局存在严格的 `DeclId` 全序（假设 `A < B`），拥有最小 `DeclId` 的线程 T1 确定性赢得 `SccGuard` 协调权，T2 放弃局部阻塞并归还其未提交中间态转而窃取其他就绪任务。该全序打破了循环等待条件，从构造上证明永不发生跨线程活锁或死锁。
- **递归类型的 `VerifyKey::DropGlue(TermId)` 处理：** 当结构体或枚举经由指针/堆容器形成自引用（例如链表节点 `struct Node { next: ?Box<Node> }`）时，`DropGlue(Node)` 的构造只遍历该类型自身的**直接拥有字段**并查询直接字段的 `Drop` 实现；对经由堆容器间接拥有的递归 `DropGlue`，`Drop` 协议只需确认其 `Drop` 实现签名良构并生成指向对应特化析构符号的 `Invoke(drop_key)` 边，绝不会无限展开递归类型的字段树。

---

#### `UnitVerify<'pt>` 内部的统一单遍五步子验证器

每一次 `run_fn_verify_unit` 都在 `pt.scratch`（退出时单条指令将游标归零的线程局部 bump arena）中顺序执行五个紧密协作的子验证器，共享同一份 L1/L2 热缓存中的 `BodyIrRef`：

| 步骤 | 子验证器 | 输入 | 写入 `FnVerificationSummary` 的输出 |
|---|---|---|---|
| 1 | **标量流分析与机器算术验证**（`program_verification::flow`） | `BodyIrRef`、`DeclSig` 前后置条件 | 对未能证明安全的溢出、除零与位索引越界发射诊断；为所有已证安全的 `CheckPredicate` 生成 `flow_elisions` 位图 |
| 2 | **双图内存效应与可达性验证**（`memory_effects`） | `BodyIrRef`、`FcuContractOracle` | 校验 `E7301`–`E7309`（`outcomes` 违规、释放/销毁后使用、布局失效、`&r T` 越界、局部变量逃逸、`separated` 冲突）；产出 `footprint`、`reachability` 与 `separated` 参数对 |
| 3 | **文本区域溯源验证**（`memory::text_regions`） | 由 `BodyFlags::MENTIONS_STR \| callee.HAS_TEXT_PROVENANCE` 门控 | 对不涉及 `str` 的函数 O(1) 直接跳过！激活时验证文本切片绝不会比其底层缓冲活得更久，并写出 `text_regions` |
| 4 | **所有权、仿射 `Once`、`Copy` 与 `Drop` 清理**（`moves`、`copy`、`drop`） | `BodyIrRef`、`pt.ensure_copy_delivery(ty)`、`pt.ensure_fn_verify(DropGlue(ty))` | 校验仿射 `Once` 的移动/使用规则；记录 `param_contracts` 与按 `BodyIr` 节点下标索引的 `cleanup_sites`。遇到泛型 `Drop` 实现时按需触发 `pt.ensure_open_instance(drop_key)`——**彻底消除 64 轮重建循环！** |
| 5 | **纯度层级与 LLVM 行为认证**（`purity`、`behavior`） | `BodyIrRef`、步骤 1–4 的结果、被调方摘要 | 校验 `pure`（`P4` / `P5`）承诺及默认参数表达式的终止性；填充 `flags`（`TERMINATES`、`NO_TRAP_OR_UNWIND`、`NO_FREE`、`NO_SYNC`）、`memory_effect`、`PointerParamAttrs` 与 `callsite_behaviors` |

##### 五步协同消除重复扫描的关键设计点

1. **步骤 1 -> 步骤 5 零拷贝串联：** 步骤 1 只要证明某个函数体内所有算术溢出/除零/数组越界 `CheckPredicate` 都已被标记进 `flow_elisions`（且不含显式 `runtime_abort()` 或不可消除陷阱），步骤 5 即可直接置位 `VerifyFlags::NO_TRAP_OR_UNWIND`（对应 LLVM `nounwind`），无需像旧架构那样先复制 AST、改写掉检查节点、再重跑一遍行为扫描。
2. **步骤 2 -> 步骤 4 共享 `PlaceRoot` 与别名知识：** `verification_core` 的 `PlaceRoot` 升级为结构化 8 字节 `Copy` 枚举（`Local(u32)` / `ConstGlobal(DeclId)` / `StaticGlobal(DeclId)` / `ExternalRaw(u32)`），消除了旧版 `CONST_GLOBAL_OWNER_TAG` 位拼装与潜在哈希冲突。步骤 2 建立的 `separated(param_i, param_j)` 证明既支撑步骤 4 的无冲突移动判定，又直接作为 LLVM `noalias` 依据随证书落盘。
3. **步骤 3 零成本门控：** 传统管线对所有函数运行 `reachable_contains_str` 图遍历以决定是否启动文本区域分析；新管线在生成 `BodyIr` 时就将“是否出现 `str` 类型或操作”记录为 1 个比特 `BodyFlags::MENTIONS_STR`，再与直接被调方摘要的 `VerifyFlags::HAS_TEXT_PROVENANCE` 按位或。对于纯数值、位向量、容器底层操作等不触及 `str` 的函数，步骤 3 消耗仅为一条 CPU 位测试指令。
4. **步骤 4 按需驱动 `DropGlue`：** 当步骤 4 发现某个作用域退出点需要清理局部绑定 `x: Vec<u8, alloc>` 时，它只需查询 `pt.ensure_fn_verify(VerifyKey::DropGlue(ty))`。该查询经 single-flight 缓存一次后，所有同类变量都以 O(1) 读取结果，并在 `cleanup_sites` 中写下紧凑记录 `(body_node_idx, CleanupAction::Invoke(drop_key))`，完全不需要把 `Drop` 的函数体物化进当前函数的草稿包。

##### 核心子验证器的精确规范边界与正反例（Flurry）

为了明确界定五个子验证器在 `FnVerify` 中必须维护的语言不变量，下面给出覆盖流消除、内存效应/可达性、文本溯源、仿射清理顺序以及纯度层级认证的典型正例与拒绝边界：

**1. 标量流分析与 `flow_elisions`（步骤 1）：**

```flurry
-- 正例：前置条件与条件分支足以证明除法与加法无陷阱，
-- 标量流验证器将两处 CheckPredicate 记入 flow_elisions，
-- 步骤 5 进而认证 NO_TRAP_OR_UNWIND（对应 LLVM `nounwind`）。
pub fn safe_avg(a: u32, b: u32) -> u32 {
    if a <= 1000000 and b <= 1000000 {
        return (a + b) / 2;
    }
    return a / 2 + b / 2;
}
```

若函数体直接写 `return (a + b) / d;` 而未证明 `d != 0` 且未证明 `a + b` 不溢出，则 `flow::verify_unit` 拒绝未证安全的机器算术操作（或依据运算语义保留显式检查节点并**禁止**在 `flow_elisions` 中置位，同时清除 `VerifyFlags::NO_TRAP_OR_UNWIND`）。

**2. 双图内存效应与 `&r T` 可达性（步骤 2，诊断码 `E7301`–`E7309`）：**

| 诊断类别 | 触发条件 | `UnitVerify` 判定依据 |
|---|---|---|
| `E7301`–`E7302` | 未声明的 `outcomes` 写入/销毁，或违反只读内存视图契约 | 对照 `DeclSig` 声明的 `outcomes` 集与双图效应足迹 |
| `E7303`–`E7304` | 释放/销毁后使用（use-after-kill）或容器扩容后的布局失效引用 | 跟踪对象销毁/重分配事件导致的视图失效边 |
| `E7305`–`E7307` | `&r T` 返回可达性缺失、局部变量地址逃逸或生命周期越界 | 检查返回路径上的 `reachability` 来源是否全部归属于声明参数区域 |
| `E7308`–`E7309` | 违反 `separated(p, q)` 互异指针前提或非法别名写入 | 基于两图别名分区与调用方实参来源进行静态消解 |

```flurry
-- 拒绝反例（E7306 局部逃逸）：
-- 返回指向栈上局部变量 local_val 的指针，在步骤 2 中立即被内存效应验证器拒绝，
-- 绝不依赖全程序调用图或后端分析。
pub fn bad_escape() -> *u32 {
    let local_val: u32 = 42;
    return local_val.ref; -- 错误：局部变量地址逃逸出函数作用域
}
```

**3. 文本区域溯源（步骤 3，由 `HAS_TEXT_PROVENANCE` 门控）：**

```flurry
-- 正例：返回切片严格源自输入参数 src，步骤 3 认证文本区域合法并置位 HAS_TEXT_PROVENANCE。
pub fn trim_first_byte(src: str) -> str {
    if src.len() == 0 {
        return src;
    }
    return src.slice(1, src.len());
}
```

若函数在内部构造了一个局部拥有的 `std.string.String`（会在函数返回时被 `Drop` 释放），却返回借用自该局部缓冲区的 `str` 切片，则步骤 3 检测到 `text_regions` 指向局部已销毁缓冲，立即在单函数 `FnVerify` 内拒绝该程序。

**4. 控制流交织下的仿射 `Once` 与 `Drop` 清理顺序（步骤 4）：**

```flurry
effect log_step(code: u32) -> void;

enum WorkErr {
    Aborted,
}

-- 步骤 4 必须为所有正常退出、错误传播（`!`）与代数效应调用点（`#`）
-- 精确生成逆序清理计划（cleanup_sites），同时遵守 Once 仿射移动不变量。
pub fn run_with_cleanup(flag: bool) -> #log_step !WorkErr u32 {
    let buf = std.collections.Vec<u8>.new();
    log_step(1)#;
    if flag {
        -- 提前错误返回路径：cleanup_sites 记录先 Drop(buf) 再构造 error WorkErr.Aborted
        return error WorkErr.Aborted;
    }
    -- 正常返回路径：cleanup_sites 记录计算结果后 Drop(buf)
    return buf.len().as(u32);
}
```

当 `run_with_cleanup` 在外层被 `expr# { ... }` 代数效应处理器捕获且处理器决定**中止（不恢复）**续体时，展开清理路径同样复用步骤 4 产出的规范 `cleanup_sites`（见 §3.1 清理帧规则），保证 `buf` 不会泄漏且绝不被双重析构。

**5. 纯度层级（`PurityTier` `P0`–`P5`）与 LLVM 行为认证映射（步骤 5）：**

| `PurityTier` | 语义含义 | 允许的 `VerifyFlags` 认证上限 | 典型函数示例 |
|---|---|---|---|
| **`P0`** | 任意副作用、全局状态读写、I/O 或预算耗尽回退 | 不置 `IS_PURE`；`memory_effect = Unknown`；按实况判定 `NO_FREE` / `NO_SYNC` | 系统调用封装、I/O 写盘、`CONSERVATIVE_FALLBACK` 回退函数 |
| **`P1`** | 仅通过显式参数指针读写内存，无隐式全局可变状态 | `memory_effect <= ArgMemReadWrite`；无全局同步时可置 `NO_SYNC` | `Vec.push`、原地排序、解析器游标更新 |
| **`P2`** | 仅只读访问显式参数内存或不可变全局常量 | `memory_effect <= ArgMemRead` / `ReadOnly`；可置 `NO_FREE`、`NO_SYNC` | 切片查找、哈希计算、字符串比较 |
| **`P3`** | 局部确定性计算（可含局部栈/受控临时分配，无外部可观察副作用） | 同上，可参与局部公共子表达式消除 | 纯本地解析转换、结构化数据编码 |
| **`P4`** | `pure` 但未静态证明必然停机（例如一般 `while` 循环或递归 SCC） | 置 `IS_PURE`；**严禁置 `TERMINATES`（无 LLVM `willreturn`）** | 相互递归私有解析器、无界输入迭代循环 |
| **`P5`** | `pure` 且静态证明必然停机且无不可恢复陷阱 | 置 `IS_PURE`、`TERMINATES`（LLVM `willreturn`）、`NO_TRAP_OR_UNWIND` | 标量数学公式、有界位向量运算、已证停机递归 |

---

### 2.4 流式 `BodyIr` 生命周期释放（`luna check` 平坦内存占用保证）

在 **`luna check`**（只执行类型检查与程序验证、不生成目标码）中，一旦某个函数的 `FnVerify` 完成并提交了不可变的 `FnVerificationSummary`，其不透明函数体就**没有任何理由继续驻留在物理内存中**：

```text
工作线程 T (1..=N)：
  1. 认领 AnalUnit::FnBody(d)
  2. 在 pt.scratch（bump arena）中完成 elaboration -> 发射紧凑 BodyIr（约 20 B/节点）
  3. 立即在同一线程上紧接着执行 AnalUnit::FnVerify(Decl(d))（充分利用 L1/L2 热缓存！）
  4. 将不可变的 FnVerificationSummary（约 80–128 B）提交至 Fcu::fn_summaries
  5. 决定 BodyIr 的留存策略：
       - 透明函数体（comptime fn、inline fn、泛型模板、quote fn、open fn）：
           保留在 Fcu::body_store 中（供下游调用方或 ComptimeVm 使用），
           并写出到模块的 `.flimg` BodyIrSection。
       - 不透明运行时函数体（占应用与测试代码的 90% 以上）：
           在 `luna check` 中：**立即丢弃 BodyIr**（或异步刷盘至 `.flimg` 后即刻丢弃）！
           在 `luna build` / `test` 中：移交至 Codegen 队列；待对应 CGU 的 `.flobj`/`.flbc` 生成完毕后立即丢弃！
  6. 将 `pt.scratch` bump arena 游标重置为 0（零堆内存碎片、零递归 drop glue 开销！）。
```

#### 透明函数体与不透明函数体的留存分类规则

| 函数体类别 | 典型代表 | `luna check` 后的内存留存 | `.flimg` 落盘区 | 原因说明 |
|---|---|---|---|---|
| **透明函数体（Transparent）** | `comptime fn`、`inline fn`、带类型参数/`where` 泛型的模板、`quote` 模板、`open fn` | 暂留 `Fcu::body_store`（直至本包闭合写出 `.flimg`） | `BodyIrSection`（冷区按需缺页） | 下游单态化、内联展开或 `ComptimeVm` 求值需要读取其 `BodyIr` |
| **不透明运行时函数体（Opaque）** | 普通非泛型运行时 `fn`、非泛型方法、`test` 函数体、`static` 初始化器 | **验证完成后立即丢弃** | 主包增量分片 `.flimg` 的 `BodyIrSection`（仅当后续可能 `build` 时按需落盘） | 下游验证仅依赖 `DeclSig` 与 `FnVerificationSummary`（96 B），绝不回读其函数体 |

**在 `complex/flurry` 上的内存影响对比：**
- **传统单体管线：** 19 个工作线程 × 完整 `nir::Package` 深拷贝 + `iir::Package` + `local_runtime_instances` = **+3.58 GiB 内存尖峰**（整体峰值 8.06 GiB）。
- **FCU 流式管线：** 任意时刻全进程最多只有 `N_threads`（例如 16）个不透明 `BodyIr` 同时存活在内存中（`16 × ~64 KiB ≈ 1 MiB`！）加上全程序所有 `FnVerificationSummary` 证书总计约 ~250 KiB。**验证阶段的峰值 RSS 额外开销下降超过 1,000 倍！**

#### 不同子命令下的 `BodyIr` 与 `IirUnit` 释放时机矩阵

为了确保长生命周期构建（例如全量 `luna build -O3`）也不会因为缓冲过多中间体而触发 RSS 爬坡，各类中间表示的释放时机按子命令精确规定如下：

| 中间产物 | `luna check` | `luna test` | `luna build`（`-O0`/`-O3`） |
|---|---|---|---|
| **主包不透明 `BodyIr`** | `FnVerify` 提交后**立即释放**（零留存） | 降码为 `IirUnit` 后立即释放 | 降码为 `IirUnit` 后立即释放 |
| **透明 `BodyIr`（泛型/`comptime`/`inline`）** | 留存至所属包写出 `.flimg` 完毕；闭合上游包改为只读 `mmap` | 同左（上游直接按需缺页借用） | 同左（上游直接按需缺页借用） |
| **单态化 `IirUnit`** | **永不构造** | 对应测试分片 CGU 发射完毕后立即释放 | 对应模块 CGU 发射 `.flobj`/`.flbc` 后立即释放 |
| **工作线程 `pt.scratch`** | 每个 `AnalUnit` 结束游标归零 | 每个 `AnalUnit` / `IirUnit` 结束游标归零 | 每个 `AnalUnit` / `IirUnit` 结束游标归零 |
| **LLVM `LLVMModuleRef` / `LLVMContextRef`** | **永不初始化** | 单个 CGU 写盘完成后立即 `LLVMDispose*` | 单个 CGU 写盘完成后立即 `LLVMDispose*` |

这一全链路流式释放纪律保证：无论工程代码量从 1 万行增长到 100 万行，峰值 RSS 仅随“常驻声明头 + 活跃线程工作集”平缓增长，而绝不会随历史函数体或已生成 IR 总量线性累积。

---

## 3. 直接 `BodyIr` → `Iir` → LLVM 流式代码生成与增量 CGU

当用户执行 `luna build` 或 `luna test`（而非仅执行 `luna check`）时，编译管线进入代码生成阶段。在传统架构中，这一阶段会先构造一份庞大的单体 `iir::Package`，再将其整体序列化成数兆字节的文本 `.ll` 字符串交给单核 LLVM 优化器。在 FCU 架构下，整个后端改为**按具体单态实例流式降码 → 确定性分块 CGU → 进程内 LLVM-C API 并行构造 → 内容寻址磁盘缓存 → 并行 ThinLTO / 快速链接**。

### 3.1 按实例 `IirUnit` 降码（取代单体 `iir::Package`）

代码生成不再构造单体 `iir::Package`。相反，`materialization` 与 `iir` 按需将每一个可达的具体特化实例独立降码为自包含的扁平 SoA 单元——**`IirUnit`**。各实例之间彼此独立、无共享可变容器，因此整个可达闭包可以在工作窃取线程池中近乎线性地并行降码与校验。

#### 单态化键与 ABI 等价共享

Flurry 的类型系统同时具备参数多态与运行时依赖类型（例如携带自定义 allocator 或配置记录的容器）。若完全按表面类型身份各自生成机器码，会导致严重的代码膨胀；但若在类型检查或 IIR 校验阶段就过早擦除类型差异，又会破坏运行时依赖类型的健全性边界。为此，下游管线严格区分**逻辑单态化键（`MonoKey`）**与**物理代码生成键（`PhysicalCodegenKey`）**：

```rust
/// 逻辑单态化实例键（完整保留 Flurry 类型身份）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct MonoKey {
    pub decl: DeclId,
    /// 具体的、无 Hole、无 Meta 的 `TermId` 实参列表（驻留于 SemanticPool 的切片）。
    pub type_args: ExtraSlice,
    /// 所交付的运行时依赖环境形状（例如默认 allocator 与自定义 allocator 的区分）。
    pub env_shape: RuntimeEnvShapeId,
}

/// 物理代码生成键，用于启用 ABI 等价共享（`incremental-architecture.md` §四.5）：
/// - 当指针表示完全相同（如 `Vec<*Foo>` 与 `Vec<*Bar>`）且不存在类型特异的
///   派发 / Drop / TypeId 差异时，共享同一份编译出的机器函数。
/// - 具有相同布局核心与统一环境指针调用约定的运行时依赖类型
///   （如 `Vec<u8, alloc_a>` 与 `Vec<u8, alloc_b>`）共享同一份物理函数体，
///   同时在类型检查与 IIR 验证阶段仍然保持截然不同的逻辑 `MonoKey` 身份！
/// - DefaultAllocator（`Id<alloc> == Id<DefaultAllocator.default>`）始终保持独立的
///   `RuntimeEnvShapeId`（零尺寸环境 + `DecideAllocErr` = `[]` -> 零 `AllocErr` ABI！）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PhysicalCodegenKey {
    pub decl: DeclId,
    pub erased_abi_args: ExtraSlice,
    pub env_abi_kind: EnvAbiKind,
    pub drop_and_dispatch_hash: u64, // 区分具有不同 trait 实现或 Drop 行为的实例
}
```

#### 逻辑身份与物理代码共享的边界矩阵

下面的对照表与 Flurry 示例明确界定了哪些实例化组合**可以**共享同一份物理机器码，哪些**必须**保持独立物理符号：

| 实例对比 | 逻辑 `MonoKey` | 物理 `PhysicalCodegenKey` | 原因与 ABI 语义 |
|---|---|---|---|
| `Vec<*Foo>` vs `Vec<*Bar>`（纯指针容器，`*T` 为平凡复制且无自定义 `Drop`） | **不同** | **相同（共享机器码）** | 底层元素大小、对齐、传递方式均为通用指针；`drop_and_dispatch_hash` 一致，且未调用 `TypeId` 反射 |
| `Vec<u8, .allocator = a1.ref>` vs `Vec<u8, .allocator = a2.ref>`（同类型自定义分配器 `Arena` 的两个不同实例） | **不同**（不同运行时依赖身份，防止混用归还！） | **相同（共享机器码）** | 两者具有完全相同的布局核心与 `lift *Arena` 隐藏参数调用约定，且错误行均为 `![AllocErr]` |
| `Vec<u8>`（默认 `DefaultAllocator.default`）vs `Vec<u8, .allocator = custom.ref>` | **不同** | **不同（不可共享）** | 默认分配器满足 `is_default_allocator(allocator)`：不占隐藏环境槽位，且 `DecideAllocErr(allocator)` 求值为空行 `[]`（OOM 直接 `runtime_abort()`），与自定义分配器的 `![AllocErr]` 返回 ABI 完全不同 |
| `Vec<*Foo>`（在内部调用 `TypeId` 或泛型 trait 静态派发）vs `Vec<*Bar>` | **不同** | **不同（不可共享）** | `drop_and_dispatch_hash` 捕获被解析出的具体 trait impl、`Drop` 根及 `TypeId` 常量，任何一项不同即禁止合并 |
| `Box<S1>` vs `Box<S2>`（`S1` 与 `S2` 大小对齐相同，但 `S1` 实现了 `Drop` 而 `S2` 未实现） | **不同** | **不同（不可共享）** | `drop_and_dispatch_hash` 包含元素类型的析构根哈希，防止漏调或错调析构函数 |

用符合规范的 Flurry 代码可以直观地看到这三种实例化路径的语义差异：

```flurry
use std.mem.Allocator;
use std.mem.DefaultAllocator;
use std.mem.DecideAllocErr;

-- 典型运行时依赖分配器容器接口（严格遵循 AGENTS.md §5 范式）：
-- 1. 默认分配器路径：allocator == DefaultAllocator.default -> 零环境槽位、零 AllocErr。
-- 2. 自定义分配器路径：按运行时身份区分类型，但同布局/同 Allocator 实现的实例共享物理机器码。
pub fn push_byte(
    buf: *std.collections.Vec<u8, .A = A, .allocator = allocator>,
    byte: u8,
) -> !DecideAllocErr(allocator) void
    where
        .A: Type = DefaultAllocator,
        requires A :- Allocator,
        quote .allocator: lift *A = DefaultAllocator.default,
{
    return buf.push(byte);
}
```

在这段代码中，若调用方分别使用局部栈上的两个 `Arena` 实例 `arena_a` 与 `arena_b` 调用 `push_byte`，类型系统会保证 `Vec` 携带的两个运行时依赖身份绝不混淆（不能把属于 `arena_a` 的缓冲区传给期望 `arena_b` 的接口），而 `PhysicalCodegenKey` 则确保最终只生成一份 `push_byte` 机器函数，接收统一的环境指针载体。相反，使用默认全局分配器调用 `push_byte` 时，`DecideAllocErr(DefaultAllocator.default)` 在编译期求值为 `[]`，生成独立且无错误标签检查的零开销快速路径。

---

#### 运行时环境交付（Runtime Environment Delivery）

运行时依赖类型的底层调用约定由**环境原子（environment atom）**与**载体传递规则**精确定义，所有降码器、清理帧构造器与 CGU 缓存键必须严格遵循以下全部规范条目：

1. **环境原子与 `lift` 域决定载体传递方式：**
   - 每一个环境原子（environment atom）唯一标识一项运行时依赖的来源。
   - 该依赖所声明的 `lift` 域决定调用方如何向被调方传递其物理载体：
     - 对于 `lift *A`：当调用方持有局部值 `A` 时，传递该局部变量的地址；当调用方持有局部指针 `*A` 时，直接传递其所保存的指针值。
     - 对于 `lift K`（其中 `K` 是一个记录/结构体类型）：调用方在调用点从源位置加载该记录，并**按值（by value）**传递给被调方。
     - **LLVM 指针属性约束：** 只有指针载体（`lift *A` 对应的物理参数）才允许附加 LLVM 指针属性（例如 `nonnull`、`noalias`、`readonly`、`captures(none)`）；按值传递的记录载体（`lift K`）绝不附加指针属性。

| `lift` 域形态 | 调用方局部绑定形态 | 调用点传递动作 | 物理载体类别 | 是否允许附加 LLVM 指针属性 |
|---|---|---|---|---|
| `lift *A`（非默认分配器） | 局部值 `a: A` | 取址 `&a` 并传入 | 指针载体（`ptr`） | **允许**（按 `FnVerificationSummary` 认证结果附加） |
| `lift *A`（非默认分配器） | 局部指针 `p: *A` | 直接读取并传入 `p` | 指针载体（`ptr`） | **允许** |
| `lift K`（值类型记录 `K`） | 局部值或可寻址槽 `k: K` | 加载记录并**按值**传入 | 值载体（`K` 的值 ABI） | **禁止**（非指针载体） |
| `lift *DefaultAllocator`（绑定到 `DefaultAllocator.default`） | 全局静态默认分配器 | **不传参、不占槽位** | 零尺寸隐式载体 | 不适用（无物理参数） |

2. **规范环境槽位保留顺序与去重规则：**
   - 特化（specialization）在为函数分配物理环境参数槽位（`IirUnit::env_params`）时，必须先按**空洞顺序（hole order）**为泛型输入所携带的全部依赖空洞保留槽位——包括 `Self` 接收者以及普通编译期类型实参所携带的空洞——然后才按**声明顺序（declaration order）**排布函数自身显式声明的物理 `quote` 参数。
   - 若函数自身的直接 `quote` 参数指向一个已经被泛型输入携带的运行时依赖，则**复用其已保留的规范槽位**，绝不重复分配冗余参数。
   - 两个彼此独立的泛型输入各自在局部定义时可能都使用了“0 号空洞（hole zero）”；因此在具体特化时，必须依据它们所对应的**运行时原子（runtime atom）**来判定二者是共享同一个规范槽位还是分别占据两个独立槽位：
     - 若二者的运行时原子相同（指向同一外部依赖来源），则合并复用同一槽位；
     - 若二者的运行时原子不同（指向两个不同的局部绑定），则依次分配两个互不冲突的规范槽位。
   - **默认分配器零槽位不变量：** 默认分配器（`DefaultAllocator.default`）**不消耗任何物理槽位**。
   - **容器元素零膨胀推论：** 基于上述槽位保留与合并机制，一个容器类型可以在自身类型环境里同时携带其元素类型的运行时依赖与容器自身的 allocator，而**无需放大容器内每一个元素的内存尺寸**（例如 `Vec<Inner<elem_cfg>, .allocator = vec_alloc>` 的每个 `Inner` 元素本体仍然是纯粹的紧凑数据字段，所有环境载体统一在容器调用边界通过规范环境槽传递！）。

3. **关联构造器与后续操作的环境恢复：**
   - 关联构造器（associated constructors，例如在具体实例化容器类型上调用的 `new` / `with_capacity`）直接从类型接收者（type receiver）获取其局部环境绑定。
   - 构造完成之后的后续方法与操作，则直接从已实例化类型的运行时环境中恢复这些绑定，无需在对象本体内存布局中额外存储冗余指针字段。

4. **正常清理、展开清理与 CGU 缓存失效契约：**
   - 正常路径清理（normal cleanup，如作用域退出、`return`、`break`）与异常/展开清理（unwind cleanup）必须使用与对应特化析构函数**完全一致的载体类型**。
   - 清理帧（cleanup frame）中保存的是存活局部变量的地址（addresses of live locals）。
   - 当清理 thunk 被触发以调用特化析构函数时，对于按值传递的记录载体（`lift K`），thunk 从清理帧所记录的局部变量地址处加载该按值载体，再传递给析构函数；对于指针载体（`lift *A`），则按相同规则传递对应地址或指针值。
   - **CGU 哈希失效不变量：** 调用方的 CGU 缓存键哈希必须包含每一个被调函数（callee）以及每一个析构根（drop root）的**环境形状（environment shape）**。一旦某个被调方或析构根的载体类型、槽位顺序或默认/自定义分配器状态发生改变，调用方的 CGU 哈希必然变化，从而干净地使旧目标文件缓存失效，绝不出现静默的 ABI 错配。

##### 槽位排布与去重演练

假设存在嵌套泛型函数 `transfer(dst: *Buf<Item<h0>, alloc_a>, src: *Buf<Item<h1>, alloc_b>)`，并在某调用点实例化为：
- `dst` 的元素依赖 `h0` 绑定到运行时原子 `Atom(cfg_x)`，分配器 `alloc_a` 绑定到 `DefaultAllocator.default`；
- `src` 的元素依赖 `h1` 同样绑定到运行时原子 `Atom(cfg_x)`，分配器 `alloc_b` 绑定到 `Atom(arena_1)`；
- 函数自身还声明了一个显式参数 `quote .cfg: lift Cfg = cfg_x` 与 `quote .trace: lift *Tracer = tr`。

按照规范排布算法：
1. 扫描泛型输入 `dst`：记录 `Atom(cfg_x)` → **槽位 0**（按值载体 `lift Cfg`）；`alloc_a` 是默认分配器 → **不占槽位**。
2. 扫描泛型输入 `src`：虽然 `h1` 在 `src` 局部也是 0 号空洞，但其运行时原子为 `Atom(cfg_x)`，与槽位 0 原子一致 → **复用槽位 0**；记录 `Atom(arena_1)` → **槽位 1**（指针载体 `lift *Arena`）。
3. 扫描函数自身 `quote` 参数：`.cfg` 指向 `Atom(cfg_x)` → **复用槽位 0**；`.trace` 指向新原子 `Atom(tr)` → **槽位 2**（指针载体 `lift *Tracer`）。
4. 最终 `IirUnit::env_params` 精确包含 3 个物理参数：`[slot 0: Cfg (by-value), slot 1: *Arena (ptr), slot 2: *Tracer (ptr)]`。

##### 清理帧（Cleanup Frame）与按值/指针载体的析构 Thunk 演练

考虑一个携带按值记录载体 `lift Policy` 与自定义指针载体 `lift *Arena` 的局部资源：

```flurry
struct Policy {
    max_bytes: u64,
    strict: bool,
}

-- 构造器从类型接收者获得局部环境绑定（policy 与 arena）；
-- 后续方法与作用域退出时的 Drop 清理均从已实例化类型的运行时环境中恢复同一组载体，
-- 而不把 policy 或 arena 的指针塞进每个元素本体。
pub fn scoped_work(arena: *std.mem.Arena, policy: Policy) -> !std.mem.AllocErr void {
    let slot = ManagedBuf<.policy = policy, .allocator = arena>.new();
    slot.reserve(64)!;
    -- 无论此处经由正常返回，还是因上述 `!` 错误传播 / 代数效应中止展开退出：
    -- 1. 清理帧中仅保存存活局部变量 `slot` 与局部环境源 `policy`、`arena` 的地址；
    -- 2. 清理 thunk 在调用特化 `ManagedBuf.drop` 时：
    --    - 对 `lift Policy`（记录载体）：从清理帧记录的 `policy` 地址加载 `Policy` 并按值传入；
    --    - 对 `lift *Arena`（指针载体）：读取 `arena` 指针直接传入；
    -- 3. 正常路径与展开路径调用完全相同的特化析构符号与载体签名。
    return;
}
```

若后续开发者修改了 `Policy` 的字段布局（例如增删字段）或将 `ManagedBuf` 的默认分配器改为自定义分配器，则 `scoped_work` 所在 CGU 的 `CguCacheKeyInput::external_decls` 中记录的 `ManagedBuf.drop` 环境形状哈希必然变化，自动使调用方缓存失效，从根源上杜绝“旧调用方按旧布局构造清理帧、新析构函数按新布局解包”的 ABI 撕裂问题。

---

#### 扁平 SoA `IirUnit` 内存布局

与 `BodyIr` 一致，`IirUnit` 采用纯数据导向的扁平结构体数组（SoA）布局，在保留 Flurry 高层结构化控制流（循环、闭包、`MatchPlan`、严格分离的错误与代数效应操作以及 `BitVec` 综合区域，不强求预先转换到 SSA）的同时，最大限度提升 CPU 缓存命中率并支持 O(1) 哈希与并行验证：

```rust
/// 单个单态化函数的具体、已验证高层 IR（不预设为 SSA，
/// 完整保留循环、闭包、MatchPlan、错误与代数效应分离操作以及 BitVec 区域）。
pub struct IirUnit {
    pub key: MonoKey,
    pub physical_key: PhysicalCodegenKey,
    /// 覆盖规范 IirUnit 内容 + 所引用名义类型布局 + 被调符号 ABI 的 256 位确定性哈希
    /// ——直接驱动增量 CGU `.o`/`.bc` 缓存！
    pub content_hash: [u8; 32],

    /// 具体的、已完备的 ABI 签名（所有空洞已替换，comptime 参数已擦除）。
    pub params: Box<[IirParam]>,
    pub env_params: Box<[IirEnvParam]>,
    pub return_ty: TypeRef,
    pub error_row: TermId,
    pub effect_row: TermId,

    /// 直接继承自 `FnVerificationSummary` 的经认证行为属性（零重扫！）。
    pub behavior: BehaviorAttributes,
    pub separated_params: Box<[(u16, u16)]>,
    pub callsite_behaviors: Box<[IirCallsiteBehavior]>,
    pub link_attrs: FunctionLinkAttrs, // ABI 属性（`C`、`fastcc`、内联提示、导出符号）

    /// 扁平 SoA 指令流（与 `BodyIr` 保持一致的缓存友好内存纪律）：
    pub ops: Box<[RawIirOp]>,         // 1 字节/指令
    pub data: Box<[u64]>,             // 8 字节/指令（内联操作数或 ExtraSlice）
    pub tys: Box<[TypeRef]>,          // 8 字节/指令（core: TermId + env: RuntimeEnvId）
    pub extra: Box<[u32]>,            // 变长实参、捕获列表、匹配分支、清理步骤
    pub locals: Box<[IirLocalMeta]>,
    pub match_plans: Box<[CompiledMatchPlan]>,

    /// 冷 span 表（仅在生成调试信息、运行时陷阱消息或诊断时填充/访问）。
    pub spans: Box<[SourceRange]>,

    /// 向外代码生成依赖（降码期间收集；直接驱动可达性广度优先搜索 BFS）：
    pub callees: Box<[MonoKey]>,
    pub vtables: Box<[DynVtableKey]>,
    pub nominals: Box<[TermId]>,
    pub statics: Box<[DeclId]>,
}
```

**SoA 布局的工程收益：**
- **指令流紧凑且无堆指针追踪：** 每条 IIR 指令的热路径核心仅占 `1 + 8 + 8 = 17 字节`（分别位于连续数组 `ops`、`data`、`tys` 中），发射 LLVM 指令时仅按顺序线性扫描连续切片，预取器命中率接近 100%。
- **内置出边闭包：** `callees`、`vtables`、`nominals`、`statics` 四个紧凑切片在单遍降码时顺手收集完毕，驱动层无需再对 `IirUnit` 指令流做二次遍历即可推进并行可达性 BFS 发现所有待编译的 `MonoKey`。
- **精确内容哈希：** `content_hash`（256 位 Blake3）严格涵盖规范化的指令流、所引用的所有 `nominals` 布局摘要、以及每个 `callees` / `drop` 根的 `RuntimeEnvShapeId` 与行为摘要哈希，保证任何语义或 ABI 变化都能无漏网地穿透到 CGU 缓存键。

---

#### 按单元降码与 `iir-and-codegen.md` 七大不变量校验

入口函数 `materialization::lower_mono_unit(pt: &mut PerThread<'_>, key: MonoKey) -> Result<IirUnit, DiagId>` 以严格的三阶段流水线运行在线程局部 bump arena 中：

1. **从 `Fcu` 获取输入（零 `nir::Package` 参与）：**
   - 通过 `pt.ensure_fn_body(key.decl)` 获取 `BodyIrRef`（若为 `open fn` / `inline when` / `quote` 特化则走 `pt.ensure_open_instance`；若该声明位于上游包中，则从对应 `.flimg` 映射里**仅缺页加载这一单个函数**的切片！）。
   - 通过 `pt.ensure_fn_verify(verify_key)` 获取其不可变 `FnVerificationSummary`（上游包零拷贝直读 `.flimg` `FnSummarySection`，零重验证）。
2. **单遍单态化与清理物化降码：**
   - 利用 `SemanticPool` 将泛型类型参数与 de Bruijn `Hole(u16)` 替换为具体的 `TypeRef`。
   - 擦除所有 `Sort::Comptime` 编译期参数，并将纯编译期表达式折叠为已驻留的 `TermId` 常量。
   - 通过 `Fcu::impl_index` 将所有 `TraitMethod` 调用静态解析为具体目标 `MonoKey`（对动态 trait 对象则解析为 `DynVtableKey`）。
   - **零拷贝应用 `summary.flow_elisions`：** 凡是在 `flow_elisions` 位图中被置位的 `CheckPredicate` 或整数溢出检查指令，直接降码为保序的 `IirOp::Discard`（严格遵循 `solvers-resources-and-lowering.md` §4.1，确保操作数的求值顺序与副作用不被改变，同时彻底消除运行时分支与陷阱指令）。
   - **内联物化 `summary.cleanup_sites`：** 将验证阶段确定的每一个清理动作（`Invoke(drop_mono_key)`、`Release`、`DropTraitObject`、`SwitchVariant`、`IfConstructed`）直接降码为结构化的 `IirOp::CleanupScope` 与 `IirOp::DropCall` 指令，按前文“运行时环境交付”规则绑定清理帧地址与载体加载 thunk。
   - **严格保持错误运输与代数效应的 ABI 分离（[`iir-and-codegen.md`](../iir-and-codegen.md)）：**
     - 错误结果（`!E T`、`error e`、`expr! { ... }`）统一降码为 `IirOp::ErrorWrap` / `IirOp::ErrorElim`（带标签的值运输——**绝不**捕获续体或走控制流栈切换）。
     - 代数效应（`#[Eff]`、`op()#`、`expr# { ... }`）统一降码为 `IirOp::EffectRequest` / `IirOp::EffectHandle`，并携带显式控制 ABI 标签（`DirectPassing` 与 `DelimitedContinuation`）。
   - **优化 `BitVec` 区域（`bitvec_opt`）：** 结构化的 `IirOp::BitVecRegion` 节点调用 `bitvec_opt::synthesize_with_budget`（结果按 `(canonical_region_hash, TargetProfile)` 缓存在 `Fcu::bitvec_synth_cache` 中），严格维护 `BehaviorBoundary`（如无未定义行为、溢出语义一致），并在求解器返回 `Unknown(Budget)` 时安全回退到经过验证的 `BaselineProgram`。
3. **运行 `verify_iir_unit(fcu, &unit)`（强制执行 [`docs/compilation/iir-and-codegen.md`](../iir-and-codegen.md) 的全部 7 项核心契约）：**
   - **(a) 类型良构性：** `params`、`return_ty`、`locals` 与 `tys` 中的每一个 `TypeRef` 在其所处绑定环境下均良构（well-formed）。
   - **(b) 编译期计算完备性：** 单元内残留的待决必需编译期类型计算数量必须为 **零**（即类型中的编译期部分已 100% 求值完毕）。
   - **(c) 推理变量与证据完备性：** 单元内残留的未解析 `MetaId` 合一变量或未满足的能力（capability）证据数量必须为 **零**。
   - **(d) 控制流与操作签名合法性：** 每一个局部跳转/循环标签目标、值角色（value role）以及操作数/结果签名均合法有效。
   - **(e) 运行时环境闭合性：** 每一个 `RuntimeEnvId` 依赖都必须精确匹配当前作用域内的某个 `env_param`、局部绑定或 `Fcu::const_deliveries` 条目（严厉拒绝任何悬空运行时环境引用）。
   - **(f) 错误与效应 ABI 零交叉污染：** 错误运输指令（`ErrorWrap` / `ErrorElim`）与代数效应指令（`EffectRequest` / `EffectHandle`）绝不跨界混用或互相伪装。
   - **(g) 诊断溯源完整性：** 所有与诊断或运行时陷阱相关的指令均保留有效的源码 span 索引。

#### `verify_iir_unit` 七大契约的失败拦截矩阵

为了防止后端静默生成错误机器码，任何违反上述 7 项契约的 `IirUnit` 都会在进入 LLVM 之前立刻触发内部一致性错误（ICE）并中断编译：

| 契约编号 | 违反形态示例 | `verify_iir_unit` 拦截机制 | 防止的后端灾难 |
|---|---|---|---|
| **(a)** | `IirOp::FieldAddr` 操作数类型指向未展开别名或非法字段下标 | 对照 `Fcu::nominal_layout(ty.core)` 校验字段索引与偏移 | 防止 GEP 偏移错位导致的静默内存越界 |
| **(b)** | 函数返回类型中仍残留未求值的 `DecideAllocErr(allocator)` 调用节点 | 检查 `TermFlags::HAS_PENDING_COMPTIME` 为 0 | 防止后端按错误大小分配返回值槽或错误栈帧 |
| **(c)** | 泛型实例化遗漏某个未归一的 `MetaId` 或失败的 trait 派发占位 | 检查 `TermFlags::HAS_META` 为 0 且所有 `TraitMethod` 已落地 | 防止对未绑定符号生成空函数指针调用 |
| **(d)** | `break label;` 指向不存在或跨闭合边界的循环标签 | 维护结构化块栈，校验所有分支目标索引与栈深 | 防止 LLVM 生成无效基本块终结符导致断言崩溃 |
| **(e)** | 某条 `IirOp::DropCall` 引用了不在 `unit.env_params` 中的 `RuntimeEnvId` | 对照作用域环境集合校验每个 `TypeRef.env` 与 `IirEnvArg` | 防止析构函数读取未初始化寄存器或错误的 allocator 指针 |
| **(f)** | `expr! { ... }` 误接 `IirOp::EffectHandle`，或 `op()#` 误降为 `ErrorWrap` | 严格核对 `op` 类别与函数签名中 `error_row` / `effect_row` 的归属 | 彻底贯彻 Flurry 错误与代数效应严格分离的语言语义 |
| **(g)** | 未消除的整数溢出检查或 `runtime_abort()` 丢失 `SourceRange` | 检查所有可陷阱指令在 `unit.spans` 中具有非空有效条目 | 保证运行时 panic/诊断始终指向准确用户源码位置 |

#### 错误运输与代数效应 ABI 分离对照（Flurry → `IirUnit`）

为了清晰体现契约 **(f)** 在降码层的实际落点，下例并列展示同一个函数同时使用错误传播（`!`）与代数效应调用（`#`）时的 IIR 指令分工：

```flurry
enum DecodeErr {
    Truncated,
}

effect emit_metric(bytes: u64) -> void;

pub fn decode_packet(buf: str) -> #emit_metric !DecodeErr u32 {
    if buf.len() < 4 {
        return error DecodeErr.Truncated; -- 降码为错误封装指令 ErrorWrap（带标签值运输）
    }
    emit_metric(buf.len().as(u64))#;      -- 降码为效应请求指令 EffectRequest（控制 ABI）
    return 4;
}

pub fn run_caller(buf: str) -> u32 {
    -- 先消除代数效应（`#` 处理器），再消除错误行（`!` 处理器）：两者指令完全正交！
    let res = decode_packet(buf)# {
        emit_metric(n) => resume,
    };
    return res! {
        error DecodeErr.Truncated => 0,
    };
}
```

| 源语法结构 | 对应 `IirOp` 指令 | 物理 ABI 降码策略 | 是否可与另一类混用 |
|---|---|---|---|
| `error DecodeErr.Truncated` | `IirOp::ErrorWrap` | 在返回值寄存器/栈槽写入错误标签与载荷，普通 `ret` 返回 | **禁止**进入续体控制路径 |
| `res! { error ... => ... }` | `IirOp::ErrorElim` | 普通的整数判别值分支（`Switch` / `CondBr`），零栈切换开销 | **禁止**捕获或恢复续体 |
| `emit_metric(n)#` | `IirOp::EffectRequest` | 若处理器满足 `^attrs.effects.direct_passing` 则降为直接隐式函数指针调用（`DirectPassing`）；否则走定界续体帧切换（`DelimitedContinuation`） | **禁止**降码为错误返回标签 |
| `expr# { op(x) => ... }` | `IirOp::EffectHandle` | 绑定处理器表槽位或定界提示符（prompt），并按需衔接清理帧 | **禁止**拦截 `!E T` 错误值 |

---

### 3.2 并行代码生成单元（CGU）、直接 LLVM-C 发射与内容寻址 `.o`/`.bc` 缓存

#### 彻底消除文本 `.ll` 单模块瓶颈

传统架构把全部可达函数拼装成单份巨大的文本 `.ll` 再单核优化，这在 `complex/flurry` 上造成了 **16.4 s** 的单核硬墙，并在 `json_kit` 热 `luna test` 上造成了 **56 s** 的重复编译灾难。新管线通过并行 CGU 切分、内容寻址缓存与进程内 LLVM-C 直接构造将其彻底瓦解：

```mermaid
flowchart TB
    R["可达 MonoKey 闭包<br/>(并行工作窃取降码)"] --> P["确定性 CGU 切分器"]
    P --> C1["CGU 0: builtin + std.mem<br/>哈希 H0 -> 缓存命中 (.flobj/.flbc)"]
    P --> C2["CGU 1: std.collections + fmt<br/>哈希 H1 -> 缓存命中 (.flobj/.flbc)"]
    P --> C3["CGU 2: json_kit.parser<br/>哈希 H2 -> 缓存命中 (.flobj/.flbc)"]
    P --> C4["CGU 3: main (脏单元)<br/>哈希 H3 -> 缓存未命中"]
    C4 --> L["直接 LLVM-C API 构造器<br/>(线程私有 LLVMContext + TargetMachine)"]
    L --> O["并行优化与代码生成<br/>(-O0 快速路径 或 -O3 ThinLTO)"]
    O --> Cache["写入 <H3>.flobj / <H3>.flbc<br/>(原子 Rename)"]
    C1 & C2 & C3 & Cache --> Link["lld / mold 链接 (~40ms)<br/>(-O3 时启用 --thinlto-jobs=N)"]
```

#### 1. 确定性 CGU 切分策略

每一个可达的 `PhysicalCodegenKey` 都会被确定性地分配给一个**代码生成单元（`CguId`）**，归属依据为其所属的 `(PkgId, ModuleId)`。对于泛型特化实例，切分器按归属模块或泛型声明的规范归属模块（home module）分配——**对常见的单态/标准库泛型实例化（如 `Vec<u8>`、`String`）优先归属到定义模块（defining module）**，从而确保上游依赖包的目标文件 `.flobj` / `.flbc` 在用户反复修改业务代码时保持 **100% 缓存稳定**！

| 构建模式 | CGU 切分粒度 | 优化与 LTO 策略 | 磁盘缓存产物 |
|---|---|---|---|
| **`luna test`（默认 / 快速开发）** | **共享库 CGU**（每个上游模块 1 个，如 `std.*`、`json_kit.*`）+ **测试驱动分片 CGU**（每个测试文件或每 16 个测试一桶） | `-O0`（或显式指定 `-O1`）经直接 LLVM-C 生成 `.o`（严格保留 `FastISel=0` 以满足 `tools.rs:1411` 的非终止循环健全性要求）。**无需 ThinLTO**。 | `.flobj`（ELF / Mach-O / COFF `.o`） |
| **`luna build`（调试 `-O0` / `-O1`）** | 每个 `(PkgId, ModuleId)` 对应 1 个 CGU（超大模块按约 250 个函数 / 8K 条 IIR 指令的确定性阈值自动拆分为 `mod#0`、`mod#1`） | 在 `min(cores, mem_cap)` 个工作线程上并行执行 `LLVMRunPasses` + `LLVMTargetMachineEmitToMemoryBuffer`。 | `.flobj`（`.o`） |
| **`luna build -O2 / -O3`（发布）** | 相同的确定性模块级 CGU（通常总计 8–32 个 CGU） | **并行 ThinLTO：** 每个 CGU 并行生成带模块摘要索引（module summary index）的 **ThinLTO 位码（`.flbc`）**（对每个 CGU 独立运行 `default<O3>` 预链接模块简化），按内容哈希缓存；随后调用 `lld --thinlto-jobs=N --thinlto-cache-dir=...` 执行跨模块内联（**100% 保留 Flurry 在 `Vec` / `String` / `json_kit` 热循环上的跨模块内联性能！**）与全核并行机器码生成！ | `.flbc`（ThinLTO 位码）+ `lld` ThinLTO 缓存 |

> [!TIP]
> **为何 ThinLTO 同时兼得极致编译速度与顶尖运行时基准成绩：**
> 如果仅仅把程序拆成彼此隔离的 `.o` 目标文件而不启用 ThinLTO，LLVM 在 `-O3` 下将无法跨越模块边界内联 `std` / `json_kit` 的热路径辅助函数，从而拖累最终运行吞吐量。借助 **按 CGU 缓存的 ThinLTO 位码（`.flbc`）+ `lld --thinlto-cache-dir`**，所有未改动的上游 CGU 完全跳过 IR 构造与预链接优化，跨 `std` / `json_kit` / `main` 的跨模块内联 **100% 完整保留**，同时 LLVM 后端代码生成在 8–16 核上近似线性加速（将 16.4 s 的单核 `-O3` 高墙压降至 **冷构建 ~1.6–2.1 s / 叶节点脏编辑 ~0.55 s**！）。

##### 确定性大模块拆分与符号可见性规则

- **确定性拆分规则：** 当单个模块的可达 `IirUnit` 数量超过 250 个或总指令数超过 8,000 条时，切分器先按规范 `PhysicalCodegenKey` 字典序排列全部单元，再按贪心顺序装桶生成 `mod#0`、`mod#1`……确保无论多线程发现顺序如何，拆分边界永远完全一致。
- **跨 CGU 符号链接属性：** 被同一包内其他 CGU 或主包 CGU 引用的函数标记为内部隐藏可见性（`hidden` / `dso_local`），允许链接器与 ThinLTO 执行激进的跨模块内联与死代码消除，同时避免无谓的动态符号表 PLT 间接跳转开销。
- **`FastISel=0` 健全性约束：** 在 `-O0` 快速路径下始终保留 `FastISel=0`（参见 `tools.rs:1411`），确保对无限循环（无 `willreturn` 标记）与复杂宽整数/聚合类型降码保持语义精确，绝不为了局部提速引入指令选择误编译。
- **并行 LLVM 并发度内存上限（`min(cores, mem_cap)`）：** 每个并行 LLVM 工作线程需独占一份 `LLVMContextRef` 与 `TargetMachineRef`（`-O3` 预链接优化峰值约占 40–70 MiB/线程）。在低内存容器或 CI 环境中，调度器按 `mem_cap = max(1, (available_ram_mib - fcu_resident_mib) / 96)` 动态约束并发 LLVM 线程数，防止高核低内存主机发生 OOM，同时保持确定性产出。
- **`bitvec_opt` 综合缓存边界：** 在降码结构化 `IirOp::BitVecRegion` 时，`Fcu::bitvec_synth_cache` 的键严格由规范化区域内容哈希与 `TargetProfile`（架构、向量指令集特性、字宽）组成。任何涉及 `BehaviorBoundary`（如符号扩展、移位越界语义、有无溢出包装）的差异都会体现在规范区域哈希中；若综合求解在时间/步数预算内返回 `Unknown(Budget)`，缓存记录明确的 `BaselineFallback` 标记并直接降码经过验证的 `BaselineProgram`，确保冷热构建与重跑行为完全一致。

---

#### 2. 进程内直接 LLVM-C API 构造（彻底消除文本 `.ll` 解析税）

直接扩展现有的 `dlopen` 动态加载封装 `LlvmCapi`（`compiler/luna/src/host/llvm_capi.rs`），引入直接 IR 构造器 C-API 符号（继续保持 **零额外 Cargo 依赖**！）：

- **上下文与模块管理：** `LLVMModuleCreateWithNameInContext`、`LLVMCreateBuilderInContext`、`LLVMDisposeBuilder`（每个工作线程独占各自的 `LLVMContextRef` 与 `LLVMTargetMachineRef`，完全无锁并行）。
- **类型与全局实体构造：** `LLVMIntTypeInContext`、`LLVMStructTypeInContext`、`LLVMPointerTypeInContext`、`LLVMFunctionType`、`LLVMAddFunction`、`LLVMAddGlobal`。
- **基本块与指令发射：** `LLVMAppendBasicBlockInContext`、`LLVMPositionBuilderAtEnd`、`LLVMBuildAlloca` / `Load` / `Store` / `GEP2` / `Call2` / `Br` / `CondBr` / `Switch` / `Phi` / `Ret` / ……
- **零字符串解析属性附加：** `LLVMAddAttributeAtIndex`——直接根据 `IirUnit::behavior` 与 `separated_params` 为函数、参数和调用点附加经认证的 `memory(...)`、`willreturn`、`nounwind`、`nofree`、`nosync`、`noalias`、`readonly`、`nonnull`、`captures(none)` 属性，无需先把属性格式化成文本再让 LLVM 词法分析器重新解析！
- **内存缓冲产物输出：** `LLVMWriteBitcodeToMemoryBuffer`（用于生成 ThinLTO `.flbc`）与 `LLVMTargetMachineEmitToMemoryBuffer`（用于直接生成 `.flobj` 目标文件）。
- **按需文本 IR 诊断输出：** 仅当用户或测试显式传入 `--emit llvm-ir` 时，才调用 `LLVMPrintModuleToString` 按需打印人类可读文本 LLVM IR；正常 `build` / `test` 全程零文本序列化、零文本解析！

##### `IirUnit` 认证属性到 LLVM-C 属性的精确投影表

直接构造器在创建每个 `LLVMValueRef` 函数声明与定义时，严格按以下确定性映射调用 `LLVMAddAttributeAtIndex`（绝不依赖启发式猜测，亦绝不越权附加未认证属性）：

| `IirUnit` / `FnVerificationSummary` 来源字段 | 目标槽位 | 附加的 LLVM 属性 | 关键健全性守卫 |
|---|---|---|---|
| `VerifyFlags::TERMINATES` | 函数级（`LLVMAttributeFunctionIndex`） | `willreturn` | 递归 SCC 成员及 `P4` 循环永不置位，防止 LLVM 删除无限循环触发 UB |
| `VerifyFlags::NO_TRAP_OR_UNWIND` | 函数级 | `nounwind` | 存在任意未消除检查、`MAY_ABORT_OOM` 或非直接效应栈展开时清除 |
| `VerifyFlags::NO_FREE` | 函数级 | `nofree` | 存在释放/重分配或未知外部调用时清除 |
| `VerifyFlags::NO_SYNC` | 函数级 | `nosync` | 存在 `volatile`、原子操作或并发同步调用时清除 |
| `MemoryEffect::{None, ArgMemRead, ArgMemReadWrite, ReadOnly}` | 函数级 | `memory(none)` / `memory(argmem: read)` / `memory(argmem: readwrite)` / `memory(read)` | `MemoryEffect::Unknown` 或 `CONSERVATIVE_FALLBACK` 时不附加任何限制性 `memory` 属性 |
| `separated_params` 中的互异指针参数 | 参数级（1-based index） | `noalias` | 仅对经双图验证证明互不重叠的指针参数附加 |
| `PointerParamAttrs`（只读/非空/无捕获） | 参数级 | `readonly`、`nonnull`、`captures(none)` | **仅允许附加给指针参数与 `lift *A` 指针环境载体；严禁附加给 `lift K` 按值记录载体！** |
| `callsite_behaviors` | 调用指令级 | 调用点特化属性（如 direct-passing 效应回调的 `nounwind` / `memory(...)`） | 仅覆盖该具体调用点，不污染泛型多态目标声明 |

##### 单工作线程直接 LLVM-C 发射全流程（零内存泄漏与资源确定性释放）

当某个 CGU 未命中磁盘缓存时，并行代码生成工作线程按以下严格 RAII 顺序执行直接构造，确保每个 CGU 完成后立即归还全部 LLVM 堆内存：

```text
compile_cgu_worker(cgu_plan: &CguPlan, units: &[IirUnit], opts: &HostBuildOptions) -> Result<PathBuf, String>:
  1. ctx = LLVMContextCreate()                     // 线程独占，零全局锁竞争
     module = LLVMModuleCreateWithNameInContext(cgu_plan.name, ctx)
     builder = LLVMCreateBuilderInContext(ctx)
     target_machine = create_target_machine(opts)  // 含 FastISel=0（-O0 时）
  2. 声明外部引用符号（external_decls）：
     - 为本 CGU 调用到的跨 CGU 函数与全局静态量/vtable 创建前置 LLVMValueRef 声明，
       并依据其 external_abi_and_behavior_hash 对应的认证摘要附加只读/noalias/nounwind 属性。
  3. 顺序发射本 CGU 拥有的全部 IirUnit（按 PhysicalCodegenKey 规范字典序）：
     - 依据 IirUnit::params + IirUnit::env_params 构造精确 LLVMFunctionType；
     - 单遍线性扫描 Flat SoA (ops, data, tys, extra) 调用 LLVMBuild* 构造指令；
     - 对 IirOp::BitVecRegion 查 Fcu::bitvec_synth_cache 发射综合优化序列或 BaselineProgram；
     - 调用 LLVMAddAttributeAtIndex 附加经认证的函数级、参数级与调用点级属性。
  4. 运行优化与目标发射：
     - Debug / luna test：执行精简 pass（或直接 -O0）并调用 LLVMTargetMachineEmitToMemoryBuffer -> `.flobj`；
     - Release -O2 / -O3：调用 LLVMRunPasses(module, "default<O3>", target_machine, pass_opts)
       并调用 LLVMWriteBitcodeToMemoryBuffer（附带 ThinLTO 模块摘要索引）-> `.flbc`。
  5. 原子落盘缓存：
     - 将 MemoryBuffer 字节写入 cache/cgu/<hex[0..2]>/.tmp.<pid>.<tid>，原子 rename 为 `<hex>.{flobj,flbc}`。
  6. 确定性清理（RAII Drop）：
     - LLVMDisposeMemoryBuffer -> LLVMDisposeBuilder -> LLVMDisposeModule -> LLVMDisposeTargetMachine -> LLVMContextDispose；
     - 同时释放本 CGU 内已发射完毕的不透明 IirUnit 切片，保持长构建期 RSS 平坦！
```

---

#### 3. 内容寻址 CGU 缓存键

每一个 CGU 的 `.flobj` 或 `.flbc` 产物均由严格完备的内容哈希确定性寻址，任何可能影响目标机器码的输入变更都会自动驱动缓存未命中：

```rust
/// 单个 CGU `.flobj` 或 `.flbc` 产物的精确确定性缓存键输入。
pub struct CguCacheKeyInput<'a> {
    pub compiler_codegen_abi: u32,       // LLVM 降码 ABI 变更时递增
    pub llvm_major_version: u16,
    pub target_triple: &'a str,
    pub target_cpu: &'a str,
    pub target_attrs: &'a str,
    pub opt_level: OptimizationLevel,
    pub lto_mode: LtoMode,               // None | ThinLto
    /// 本 CGU 内部定义的所有 `(mangled_symbol, IirUnit::content_hash)` 排序列表。
    pub defined_units: &'a [([u8; 32], [u8; 32])],
    /// 引用自其他 CGU 的所有 `(mangled_symbol, external_abi_and_behavior_hash)` 排序列表。
    /// 严格保证外部函数签名、环境形状或 LLVM 认证属性变更时干净地使调用方缓存失效！
    pub external_decls: &'a [([u8; 32], [u8; 16])],
    /// 归属于本 CGU 的静态初始化器与 vtable 布局排序哈希。
    pub globals_hash: [u8; 32],
}
// Key = Blake3_256(CguCacheKeyInput) -> cache/cgu/<hex[0..2]>/<hex>.{flobj,flbc}
```

##### 缓存键精确失效边界分析

| 变更场景 | 哪些 CGU 的 `CguCacheKeyInput` 变化？ | 未变更 CGU 的行为 |
|---|---|---|
| 修改 `main.fl` 中一个私有函数体（外部签名与摘要均不变） | 仅 `main` 对应的 CGU（`defined_units` 变化） | `builtin`、`std.*`、`json_kit.*` 100% 缓存命中 |
| 修改 `json_kit.parser` 中某个公开函数的内部实现，使其从 `nounwind` 变为可能触发陷阱（`behavior` 变化） | `json_kit.parser` CGU（`defined_units` 变化）+ 所有调用该函数的上游/下游 CGU（`external_decls` 中的 `external_abi_and_behavior_hash` 变化！） | 未调用该函数的其他 `std.*` / `json_kit.*` CGU 保持 100% 命中 |
| 更改某容器的 `Drop` 实现从默认分配器切换为自定义分配器（环境形状改变） | 析构函数所在 CGU + 所有构造/销毁该容器的调用方 CGU（`IirUnit::content_hash` 与 `external_decls` 均纳入环境形状） | 无关模块 100% 命中 |
| 切换 `--target-cpu` 或优化级别 `-O2` → `-O3` | 全部 CGU（`target_cpu` / `opt_level` 字段变化，与旧缓存自然隔离在独立键空间下，切回时旧缓存仍可复用！） | 不同配置缓存互不覆盖 |

---

#### 4. 根治 `luna test`（56 s 热运行 → <= 1.8 s 全套 / <= 0.35 s 单个脏测试）

在新架构下，对 `json_kit` 执行热 `luna test` 的完整端到端流程如下：

1. **零拷贝加载上游 `.flimg`（`builtin`、`meta`、`build`、`attrs`、`std`）：** 通过 `mmap` 映射并校验 4 KiB 头部与绑定导入表（**< 1 ms**）。
2. **`json_kit` 增量 `Fcu` 检查：** 映射未改动的 `json_kit` 模块 `.flimg` 分片；仅重新 elaborate 并 `FnVerify` 被编辑的那一个文件或测试函数（**~30–80 ms**）。
3. **CGU 增量编译：**
   - 所有 `std` 以及未修改的 `json_kit` 库 CGU 全部直接命中磁盘 `.flobj` 缓存（**0 ms** LLVM 计算开销！）。
   - 仅当库代码本身被修改时才重编对应的 1 个库模块 CGU；此外只通过直接 LLVM-C API 在 `-O0` 下编译极小的**测试入口分发 CGU**（该分片直接以轻量 `IirUnit` 合成 `!E void` 错误测试的标签检查垫片，**绝不克隆任何 `Package`**！耗时 **~40–120 ms**）。
4. **极速链接（`lld` / `mold`）：** 将命中的库 `.flobj` 与微小的测试分发 `.flobj` 链接成单一测试可执行文件（**~40–60 ms**）。
5. **并行原生执行：** 沿用既有的 `--test-slot <idx>` 进程隔离语义，在多个工作进程中并行执行全部选中的测试（**~100–300 ms**）。

对于只修改了单个测试体内的断言（库代码未改动）的典型 TDD 开发循环，整个 `luna test --filter <name>` 仅重编译 1 个测试分片 CGU，端到端耗时压降至 **~0.26 s**（较旧架构 56 s 提速超过 **200 倍**）。

##### 测试驱动垫片 `IirUnit` 合成与 `--test-slot <idx>` 执行协议

在旧架构中，每当测试体需要传播或返回错误结果（`!E void`）时，`luna/src/testing.rs` 与 `host/test_entry.rs` 会调用 `synthesize_error_test_adapter(&mut Package, ...)`，被迫先克隆整份 `nir::Package` 再注入一个合成适配器函数。新架构将其简化为轻量级、纯内存的 `IirUnit` 合成：

```flurry
-- 用户编写的测试声明（遵循 test id? block 语法）：
test decode_valid_header {
    let hdr = parse_header("FLIM")!;
    builtin.assert(hdr.version == 1);
}
```

1. **零克隆垫片构造：** 测试分片构建器直接针对该测试 `DeclId` 的 `DeclSig` 在内存中生成一个微型 `IirUnit`（通常仅 6–12 条指令）：
   - 若测试返回 `void`：直接生成 `IirOp::CallMono(test_mono_key)` → 返回状态码 `0`。
   - 若测试返回 `!E void`：生成 `IirOp::CallMono(test_mono_key)` + `IirOp::ErrorElim`，在错误分支调用运行时错误报告钩子并写入非零退出码，在正常分支返回 `0`。
2. **统一分发入口表：** 所有入选测试按规范名称排序生成静态函数指针表 `const __flurry_test_table: [TestEntry]`；主入口 `main` 解析 `--test-slot <idx>` 参数，直接查表调用对应测试垫片。
3. **多进程并行与隔离：** 测试运行器先一次性完成增量编译与链接（产出单个测试二进制），随后按工作池并发度拉起子进程执行 `<test_bin> --test-slot 0`、`--test-slot 1`……既保持单个测试崩溃/OOM/超时互不干扰的进程级隔离，又让所有测试共享同一份已缓存的库 `.flobj` 与单次快速 `lld` 链接。

---

## 4. 磁盘包镜像与增量持久化（`.flimg`）

依据 [`docs/compilation/dod-and-parallelism.md`](../dod-and-parallelism.md) §二与 [`docs/compilation/incremental-architecture.md`](../incremental-architecture.md) §二–三，**`.flimg`** 彻底取代 `package_cache.rs` 中全部手写的 `FLPK` / `FLUB` v1–v4 编解码器以及 `nir::codec` 序列化器，代之以一种**与内存布局完全同构、严格 4 KiB 页对齐、支持零拷贝 `mmap` 映射的不可变二进制归档格式**。

传统序列化格式的根本缺陷在于“磁盘表示 ≠ 内存表示”：即便你只需要查询上游 `std` 中的 1 个结构体签名，反序列化器也不得不线性读取字节流、在堆上构造数以万计的 `Vec` / `String` / `BTreeMap` 节点。`.flimg` 则把热数据组织成原地可直接寻址的扁平 Pod 数组与静态 SIMD SwissTable，同时把冷数据（函数体 `BodyIr`、源码 span、反射位置、规范路径字符串）隔离在文件后半段的独立 4 KiB 页边界之后，交由操作系统虚拟内存子系统按需缺页调入——冷页只要不被访问，就永远不会占用物理 RAM，也不会产生任何磁盘 I/O。

### 4.1 二进制布局与精确 `#[repr(C)]` 节区目录（`FLIM` v1）

```text
+-------------------------------------------------------------------------+ 0x0000 (4 KiB 对齐)
| Section 0: FlimgHeader (固定 4096 B 单页)                                |
|   magic: [u8; 4] = *b"FLIM", format_ver: u32 = 1, compiler_abi: u64     |
|   pkg_identity: u64, target_bits: u32, flags: u32                       |
|   pkg_merkle_key: [u8; 32], header_checksum: [u8; 16] (xxh3_128)        |
|   section_dir: [SectionEntry; 12]  (offset_4k, byte_len, elem_count)    |
|   chunk_checksums_offset / count   (64 KiB 页块 xxh3_64 校验表)          |
+-------------------------------------------------------------------------+ 4 KiB 对齐
| Section 1: ChunkChecksumTable ([u64; num_64k_chunks])  [按需校验]        |
+-------------------------------------------------------------------------+ 4 KiB 对齐
| Section 2: ImportTableSection  (O(|external_refs|) — 极小！)             |
|   - ImportedPkgEntry { pkg_merkle: [u8; 16], pkg_identity: u64, ... }   |
|   - ImportedDeclEntry { pkg_idx: u16, stable_def_hash: [u8; 16], ... }  |
|   (以 O(1) 绑定每一个高位 `1 + 31` 句柄，彻底免除全表重编号！)             |
+-------------------------------------------------------------------------+ 4 KiB 对齐
| Section 3: StringPoolSection  (UTF-8 字节流 + [u32] 偏移表 -> SymId)     |
+-------------------------------------------------------------------------+ 4 KiB 对齐
| Section 4: TermSection        (位置无关 SemanticPool 切片)               |
|   - tags: [RawTag(u8)]                                                  |
|   - data: [u32]                                                         |
|   - extra: [u32]                                                        |
|   - runtime_env_shapes: [RuntimeEnvShapePod]                            |
+-------------------------------------------------------------------------+ 4 KiB 对齐
| Section 5: DeclTableSection   (按局部 id 索引的稠密 [DeclEntryPod])       |
|   - DeclKind(u8), DeclFlags(u32), SafetyLevel(u8), ContractBoundary(u8) |
|   - sig_term: TermId, layout_offset: u32, const_val: TermId             |
|   - header_hir_hash: [u8; 16], body_hir_hash: [u8; 16]                  |
|   - decl_extra: [u32] (结构体字段、枚举变体、trait 方法列表)               |
+-------------------------------------------------------------------------+ 4 KiB 对齐
| Section 6: ExportSwissTableSection  (静态 SIMD 开放寻址哈希表)            |
|   - ctrl: [u8; cap + 16]  (尾部附带 16 字节 SIMD 组镜像！)                |
|   - slots: [ExportSlotPod; cap]                                         |
|   - Key = 固定种子 rapidhash/xxh3_64(module_local_id, name_utf8)         |
+-------------------------------------------------------------------------+ 4 KiB 对齐
| Section 7: ImplSwissTableSection    (静态 SIMD 开放寻址哈希表)            |
|   - ctrl: [u8; cap + 16]                                                |
|   - slots: [ImplSlotPod; cap]                                           |
|   - Key = (StableDefHash128(Trait), StableDefHash128(TypeHead))         |
|   - BlanketList CSR + NamedImpl 引用                                     |
+-------------------------------------------------------------------------+ 4 KiB 对齐
| Section 8: FnSummarySection   (稠密 [FnVerificationSummary] + extra)    |
|   - 固定 96 B Pod 证书结构 + summary_extra: [u32]                        |
|   - 下游包绝不重新验证上游包！                                            |
+-------------------------------------------------------------------------+ 4 KiB 对齐
| Section 9: DepGraphCsrSection (CSR 反向依赖图 + 2-bit 状态位图)          |
|   - offsets: [u32] (最高位 = 内联单边目标！)                              |
|   - edges: [u32]                                                        |
+=========================================================================+ <-- 冷热物理分界线 (COLD BOUNDARY)
| Section 10: BodyIndex + BodyIrSection  [冷区 — OS 按需缺页调入！]         |
|   - body_index: [BodySlicePod { offset, byte_len, node_count, flags }]  |
|   - body_blobs: 扁平 SoA BodyIr 载荷 (ops, data, tys, extra, plans)      |
|   - 执行 `luna check` 时，std 的不透明运行时函数体永远不会缺页进 RAM！      |
+-------------------------------------------------------------------------+ 4 KiB 对齐
| Section 11: ColdMetaSection            [冷区 — OS 按需缺页调入！]         |
|   - SpanMap (项内相对偏移)、ReflectionSpans、                             |
|     CanonicalDeclarationPath、ExpansionSources、文档注释                  |
|   - 仅在渲染诊断、执行元编程反射或生成调试信息时才触碰！                     |
+-------------------------------------------------------------------------+
```

#### 12 个节区的热冷属性与访问模式总览

| 节区编号 | 节区名称 | 温度分级 | 典型访问时机 | 关键零拷贝特性 |
|---:|---|---|---|---|
| 0 | `FlimgHeader` | 极热（必读） | `open_and_bind` 时立刻校验 | 单一 4 KiB 页，含魔数、ABI 哈希、Merkle 键与 12 项节区目录 |
| 1 | `ChunkChecksumTable` | 极热（按需索引） | 首次触及任意 64 KiB 块时查表 | 每 64 KiB 文件仅占 8 字节校验和（3.2 MiB 镜像仅 400 B） |
| 2 | `ImportTableSection` | 极热（启动绑定） | `open_and_bind` 时一次性绑定 | 将所有外部 `1 + 31` 高位句柄映射为当前 `Fcu` 的活跃 `DeclId` / `PkgId` |
| 3 | `StringPoolSection` | 热（按需） | 名称解析、导出表哈希确认、诊断打印 | 紧凑 UTF-8 字节数组 + `[u32]` 偏移表，零堆 `String` 分配 |
| 4 | `TermSection` | 热（按需） | 类型检查、签名读取、布局计算 | 位置无关 `SemanticPool` 分片，`1 + 31` 句柄免重编号 |
| 5 | `DeclTableSection` | 热（按需） | `AnalUnit::DeclSig` / `NominalLayout` | 按局部 `DeclId` 直接 O(1) 下标寻址，含头/体双 HIR 哈希 |
| 6 | `ExportSwissTableSection` | 热（高频） | 跨包路径解析、`MacroAstTypes` 发现 | 静态 16 字节 SIMD 控制字节组，支持尾部镜像免环绕分支 |
| 7 | `ImplSwissTableSection` | 热（高频） | Trait / `Copy` / `Drop` 实现查找 | 按 `(StableDefHash128(Trait), StableDefHash128(Head))` O(1) 探测 |
| 8 | `FnSummarySection` | 热（高频） | `pt.ensure_fn_verify` 直接命中 | 下游包 O(1) 获取上游已认证摘要，0 重验证 |
| 9 | `DepGraphCsrSection` | 温（增量） | 主包热加载 Stage 5 增量 Push-Pull | CSR 紧凑边表，单出边直接内联进 `offsets` 高位节省一次访存 |
| 10 | `BodyIndex + BodyIrSection` | **冷（按需缺页）** | 仅 `ComptimeVm`、泛型单态化或 `luna build` 时 | `luna check` 访问未引用的 `std` 函数体时物理缺页数为 **0** |
| 11 | `ColdMetaSection` | **冷（按需缺页）** | 仅诊断报错渲染、`meta.*` 反射或 DWARF 调试信息 | 正常无错编译热路径全程零页面调入 |

#### 关键节区的 `#[repr(C)]` Pod 结构体定义与探测机制

为了保证跨进程、跨构建零反序列化开销与零 UB，各核心索引节区的磁盘条目严格定义如下：

```rust
/// Section 2: 外部依赖包条目（32 字节固定 Pod，align 8）。
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ImportedPkgEntry {
    pub pkg_merkle: [u8; 16],              // 上游包 pkg_merkle_key 前 128 位
    pub pkg_identity: u64,
    pub decl_start: u32,                   // ImportedDeclEntry 表中的起始下标
    pub decl_count: u32,
}

/// Section 2: 外部声明导入条目（24 字节固定 Pod，align 4）。
/// 与 `01-semantic-pool.md` 中的 `1 + 31` 高位句柄一一对应：
/// 句柄高位为 1 表示外部引用，低 31 位即 `local_import_slot` 下标，加载时通过 `bound_imports[idx]` O(1) 映射！
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ImportedDeclEntry {
    pub stable_def_hash: [u8; 16],         // 上游包内 128 位稳定声明身份
    pub pkg_idx: u16,                      // 索引 ImportedPkgEntry[]
    pub expected_kind: u8,                 // RawTag(DeclKind)，加载期一致性校验
    pub _pad: u8,
    pub local_import_slot: u32,            // 位置无关导入句柄下标
}

/// Section 6: 静态 SIMD ExportSwissTable 槽位（16 字节固定 Pod，align 8）。
/// 碰撞校验时先核对 `key_hash` 与 `StringPoolSection[name_sym]` 字节串，
/// 并通过 `target_decl` 归属模块或校验表确认 `module_local_id` 完全一致。
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExportSlotPod {
    pub key_hash: u64,                     // 固定种子 xxh3_64(module_local_id, name_utf8)
    pub name_sym: u32,                     // Section 3 StringPoolSection 中的 SymId
    pub target_decl: u32,                  // 局部 DeclId 或高位 1 的外部导入句柄
}

/// Section 7: 静态 SIMD ImplSwissTable 槽位（40 字节固定 Pod，align 8）。
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ImplSlotPod {
    pub trait_hash: [u8; 16],              // StableDefHash128(Trait)
    pub head_hash: [u8; 16],               // StableDefHash128(TypeHead)
    pub impl_list_start: u32,              // Section 7 impl_decl_ids: [u32] 起始偏移
    pub impl_list_len: u32,
}

/// Section 10: 冷区 BodyIr 目录条目（16 字节固定 Pod，align 4）。
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BodySlicePod {
    pub rel_byte_offset: u32,              // 相对于 Section 10 body_blobs 起点的 8 字节对齐偏移
    pub byte_len: u32,
    pub node_count: u32,
    pub body_flags: u32,                   // transparent / mentions_str / has_loops 等
}
```

**静态 SIMD SwissTable 零拷贝探测流程（Section 6 / Section 7）：**
1. 计算 64 位确定性哈希 `h = fixed_seed_hash(key)`；高 57 位作为起始探测组偏移 `group = (h >> 7) & (cap - 1)`，低 7 位作为控制字节标签 `h2 = (h & 0x7F) as u8`（高位为 0 表示满槽，`0x80` 表示空槽）。
2. 由于 `ctrl` 数组长度分配为 `cap + 16` 并在尾部原样镜像前 16 个控制字节，一次 16 字节未对齐 SIMD 加载（x86_64 `_mm_loadu_si128` / aarch64 `vld1q_u8`）无需做环形越界分支即可并行比对 16 个槽位！
3. 对匹配 `h2` 的掩码位逐一验证完整物理键（导出表验证 `module_local_id` 与 `StringPoolSection` 内的 UTF-8 字节串；实现表验证两个 128 位 `StableDefHash128`）；遇 `0x80` 空槽立刻判定不存在。
4. 整个查找过程仅触及 `ctrl` 的 1 条缓存行与目标槽位的 1 条缓存行，全程零堆分配、零哈希表重建。

**CSR 反向依赖图高位内联压缩（Section 9 `DepGraphCsrSection`）：**
- 对于仅被 1 个下游单元依赖的节点（实践中占比超过 60%），`offsets[u]` 的最高位（bit 31）置 1，低 31 位直接存放唯一的依赖者 ID，彻底省去跳转读取 `edges` 数组的第二次缓存访问；
- 只有当出度 `>= 2` 时，bit 31 为 0，低 31 位作为起始下标索引连续的 `edges` 切片。

#### `ImportTableSection` 与 `1 + 31` 位置无关句柄的 O(1) 零重编号绑定

理解 `.flimg` 为何能够跳过传统加载器的“全表 ID 重编号（remapping）”步骤，关键在于 [`01-semantic-pool.md`](01-semantic-pool.md) 所确立的 `1 + 31` 句柄编码与 `Section 2`（`ImportTableSection`）的配合：

```text
32-bit 磁盘句柄布局 (TermId / DeclId / SymId 均遵循同一模式):
  [ bit 31 = 0 ] [ bits 30..0 = local_idx  ]  --> 本镜像内部稠密表直接下标 O(1) 访问
  [ bit 31 = 1 ] [ bits 30..0 = import_idx ]  --> 本镜像 bound_imports[import_idx] O(1) 间接跳转
```

具体绑定过程如下：
1. **写出期冻结局部引用：** 当 `FlimgWriter` 写出 `std.flimg` 时，凡是 `std` 内部指向 `builtin`（例如 `u8`、`str`、`Once`、`Copy`）的声明引用，都会在 `ImportTableSection` 中去重登记一条 `ImportedDeclEntry { pkg_idx, stable_def_hash }`，并在 `TermSection` / `DeclTableSection` 中写入 `0x8000_0000 | import_idx`。
2. **加载期零修改 `mmap` 映射：** 当下游 `json_kit` 启动并加载 `std.flimg` 时，操作系统以只读方式 `mmap` `std.flimg`；`open_and_bind` 仅遍历极小的 `ImportTableSection`（通常仅几十到数百项，耗时 ~0.1 ms），根据 `(pkg_idx, stable_def_hash)` 在已加载的 `builtin` `Fcu` 表中查出当前进程活跃的 `DeclId`，填入堆上紧凑数组 `bound_imports: Box<[DeclId]>`。
3. **运行期免重编号与跨进程页共享：** `TermSection`、`DeclTableSection` 与 `FnSummarySection` 中的每一个字节在磁盘与内存中保持原样只读，**零写入、零 COW（写时复制）缺页**；多个并行编译进程（例如 IDE 后台 daemon 与终端 `luna test`）甚至可以直接在操作系统页缓存中共享完全相同的物理内存页！

---

### 4.2 `.flimg` 零拷贝访问与安全封装的精确 Rust 接口

```rust
/// 每个 `.flimg` 文件偏移 0 处的固定 4 KiB 头部。
#[repr(C, align(4096))]
pub struct FlimgHeader {
    pub magic: [u8; 4],                    // *b"FLIM"
    pub format_version: u32,               // 1
    pub compiler_abi_hash: u64,
    pub package_identity: u64,
    pub target_pointer_bits: u32,          // 0 = 目标无关，32 或 64
    pub flags: u32,                        // bit 0: is_module_shard，bit 1: has_bodies
    pub pkg_merkle_key: [u8; 32],
    pub header_checksum: [u8; 16],         // 覆盖头部字节 [0..offsetof(header_checksum)] 的 xxh3_128
    pub file_byte_len: u64,
    pub chunk_count: u32,                  // ceil(file_byte_len / 65536)
    pub _pad: u32,
    pub sections: [SectionEntry; 12],
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct SectionEntry {
    pub byte_offset: u64,                  // 严格 4096 字节对齐
    pub byte_len: u64,
    pub elem_count: u32,
    pub flags: u32,
}

/// 指向不可变内容寻址 `.flimg` 内存映射的安全零拷贝句柄。
pub struct MappedFlimg {
    mmap: MmapRegion,                      // 指向不可变 inode 的 PROT_READ | MAP_PRIVATE 映射
    /// 每 64 KiB 数据块占 1 比特：0 = 未校验，1 = 已通过 Section 1 校验和验证。
    /// 在绝不强迫操作系统读取冷页的前提下，保证按需缺页级的完整性校验！
    verified_chunks: Box<[AtomicU64]>,
    /// 已解析的 ImportTable 映射表（局部导入下标 -> 当前活跃 Fcu 的 DeclId / PkgId）。
    /// 在加载时一次性以 O(|imports|) 填充完毕（耗时约 0.1 ms）。
    bound_imports: Box<[DeclId]>,
}

impl MappedFlimg {
    /// 打开不可变内容寻址的 `<hash>.flimg`，仅校验 4 KiB 头部与全部节区边界
    /// （O(1)，耗时 < 0.05 ms！），并对照上游 Fcu 包完成 `ImportTable` 绑定。
    pub fn open_and_bind(path: &Path, fcu: &Fcu) -> Result<Self, FlimgError>;

    /// 确保覆盖 `[byte_offset..byte_offset+byte_len]` 的所有 64 KiB 数据块均已通过
    /// xxh3_64 完整性校验（后续读取仅需一次原子位测试快速路径）。
    #[inline]
    fn ensure_range_verified(&self, byte_offset: u64, byte_len: u64) -> Result<(), FlimgError>;

    /// 直接在 mmap 页上执行零拷贝 SIMD SwissTable 导出查找！
    pub fn lookup_export(&self, mod_local: u32, name: &str) -> Result<Option<DeclId>, FlimgError>;

    /// 按 `(StableDefHash128(Trait), StableDefHash128(Head))` 在 mmap 页上执行零拷贝 SIMD SwissTable 实现查找。
    pub fn lookup_impl_slot(&self, trait_hash: [u8; 16], head_hash: [u8; 16]) -> Result<&[DeclId], FlimgError>;

    /// O(1) 切片直读函数的不可变 `FnVerificationSummary`（零反序列化！）。
    pub fn fn_summary(&self, local_decl: u32) -> Result<&FnVerificationSummary, FlimgError>;

    /// 按需缺页零拷贝借用单个函数的 `BodyIr`（仅将属于该函数的内存页调入物理内存！）。
    pub fn body_ir(&self, local_decl: u32) -> Result<Option<BodyIrRef<'_>>, FlimgError>;
}
```

#### `open_and_bind` 与 `ensure_range_verified` 执行步骤详解

1. **`open_and_bind(path, fcu)`：**
   - 打开只读文件描述符，通过 `fstat` 获取实际字节长度 `actual_len`；若 `actual_len < 4096`，立即返回 `Err(FlimgError::TruncatedFile)`。
   - 建立 `PROT_READ | MAP_PRIVATE` 只读映射。
   - 仅读取前 4096 字节，校验 `magic == *b"FLIM"` 与 `format_version == 1`（否则 `FlimgError::UnsupportedFormat`）、`compiler_abi_hash == CURRENT_ABI_HASH`（否则 `FlimgError::AbiMismatch`）、`file_byte_len == actual_len`（否则 `FlimgError::TruncatedFile`）、`chunk_count == ceil(actual_len / 65536)`，以及 `xxh3_128(header_prefix) == header_checksum`（否则 `FlimgError::ChunkChecksumMismatch`）。
   - 遍历 `sections[0..12]`：验证每个非空节区满足 `byte_offset % 4096 == 0`、`byte_offset + byte_len <= file_byte_len`、`byte_len >= elem_count * elem_size`，且任意两节区无重叠（否则 `FlimgError::InvalidSectionBounds`）。
   - 对 `Section 1`（校验表）与 `Section 2`（导入表）调用 `ensure_range_verified`，将所有 `ImportedPkgEntry` 与 `ImportedDeclEntry` 绑定到上游已加载 `Fcu` 包的实际 `PkgId` / `DeclId` 并填入 `bound_imports`。若上游包哈希不匹配，立即返回 `Err(FlimgError::StaleUpstreamDependency)` 触发干净冷重建。
2. **`ensure_range_verified(byte_offset, byte_len)`：**
   - 计算闭区间块范围 `first_chunk = byte_offset >> 16`、`last_chunk = (byte_offset + byte_len - 1) >> 16`。
   - 对每个 `c ∈ first_chunk..=last_chunk`：先执行 `verified_chunks[c >> 6].load(Ordering::Acquire)` 检查对应比特位；**热路径命中时直接跳过校验，开销仅数纳秒**。
   - 若比特位为 0：对该 64 KiB 块（文件尾块取实际余长）计算 `xxh3_64` 并与 `Section 1[c]` 比对；一致则以 `fetch_or(1 << (c & 63), Ordering::Release)` 置位，不一致则立即返回 `Err(FlimgError::ChunkChecksumMismatch)`（绝不向调用方暴露损坏切片）。

---

#### Rust 内存安全四条铁律（零未定义行为，遵循 [`dod-and-parallelism.md`](../dod-and-parallelism.md) §二.1）

直接对磁盘文件做 `mmap` 零拷贝转换若缺乏严格约束，极易在 Rust 中引发 `SIGBUS` 或无效枚举判别值等未定义行为（UB）。`.flimg` 规范通过以下四条不可逾越的铁律彻底消除全部 UB 风险：

1. **零 `SIGBUS` 未定义行为：** 每一个 `.flimg` 文件均以其内容哈希命名（`cache/flimg/<hex[0..2]>/<hex>.flimg`），写出时必须先完整写入同目录下的唯一临时文件 `.tmp.<pid>.<tid>`，完成 `fsync` 与关闭后，再通过原子 `rename()` 发布到最终路径。**任何已经发布的 `.flimg` inode 永远不会被截断或原地修改**，从而从操作系统文件系统层杜绝并发读写截断引发的 `SIGBUS`。
2. **零无效判别值（Invalid Discriminant）未定义行为：** 绝不允许把任意 `mmap` 字节范围直接 `transmute` 为 `&[RustEnum]` 或 `&[bool]`。磁盘上的每一个切片元素类型都必须是仅由原始整数类型与 `#[repr(transparent)] struct RawTag(u8)`（在 Rust 语义中全部 256 个位模式均为合法值）构成的 `#[repr(C)]` Pod 结构体；在通过 `bytemuck` 风格的安全 Pod 切片转换前，强制执行边界与对齐校验；转换为强类型 Rust 枚举时一律经过显式 `TryFrom<RawTag>`，非法标签或保留位返回 `Err(FlimgError::InvalidTagOrFlags)` 而非 UB。
3. **跨进程确定性哈希：** 两张静态开放寻址表（`ExportSwissTable`、`ImplSwissTable`）一律使用**固定种子（fixed-seed）的确定性哈希函数**（`xxh3_64` / `rapidhash`，严禁使用 Rust 默认随机种子的 `RandomState`），并严格基于进程无关的物理键计算哈希（导出表使用 `UTF-8` 名称字节与模块局部 ID；实现表使用 `(StableDefHash128(Trait), StableDefHash128(Head))` 对）。因此一次构建生成的静态哈希表可被任意后续进程直接通过 SIMD 指令原地探测。
4. **按需缺页的 64 KiB 块级完整性校验：** 打开一份 3.5 MiB 的 sysroot `.flimg` 时，**仅校验 4 KiB 头部**（约 2 µs）。其余每一个 64 KiB 块均在首次被访问时通过 `verified_chunks` 原子位图惰性校验，既能拦截任意磁盘位翻转或外部篡改，又彻底避免在启动时把未触及的冷页强行读入 OS 物理内存。

#### 对抗性损坏与异常回退矩阵

| 异常/损坏注入场景 | 检测时机 | 返回错误码 | 驱动层恢复行为 |
|---|---|---|---|
| 文件截断（长度 `< 4096 B` 或 `< header.file_byte_len`） | `open_and_bind`（`fstat` 比对头部） | `FlimgError::TruncatedFile` | 隔离删除损坏缓存条目，透明回退冷编译 |
| 魔数错误或 `format_version != 1` | `open_and_bind` 头部校验 | `FlimgError::UnsupportedFormat` | 忽略该镜像，透明回退冷编译 |
| `compiler_abi_hash` 不一致 | `open_and_bind` 头部校验 | `FlimgError::AbiMismatch` | 忽略旧版本缓存，按当前编译器 ABI 重建 |
| 某节区 `byte_offset % 4096 != 0` 或越界/重叠 | `open_and_bind` 节区目录校验 | `FlimgError::InvalidSectionBounds` | 拒绝映射，透明回退冷编译 |
| 上游包内容变更（`ImportedPkgEntry::pkg_merkle` 不匹配） | `open_and_bind` 导入表绑定 | `FlimgError::StaleUpstreamDependency` | 干净重新 elaborate 依赖包 |
| 热区元数据或冷区 64 KiB `BodyIrSection` 块发生单比特翻转 | 首次触及对应块执行 `ensure_range_verified` 时 | `FlimgError::ChunkChecksumMismatch` | 中止使用该镜像、删除损坏缓存文件，透明回退冷重建（零 panic、零 UB） |
| 越界 `RawTag(u8)` 或非零 `VerifyFlags` 保留位 | 访问边界受检解码（`fn_summary` / `body_ir` / `term_at`） | `FlimgError::InvalidTagOrFlags` | 返回结构化错误，安全回退冷编译（零无效枚举 UB） |
| 越界 `ExtraSlice`（`start + len > extra.len()`） | 返回 `&[u32]` 前的边界校验辅助函数 | `FlimgError::SliceOutOfBounds` | 零 panic 拒绝，安全回退冷编译 |

#### `FlimgWriter` 确定性写出与原子发布协议

为保证冷/热位级一致以及多进程并发构建同一缓存目录时的绝对安全，`FlimgWriter` 严格执行六步发布协议：

1. **规范化排序与零填充卫生：** 所有 `#[repr(C)]` Pod 结构体在序列化前均显式清零 `_pad` 字节；节区尾部补齐至下一个 4096 字节页边界的填充字节一律填 `0x00`，确保相同语义输入永远生成逐字节一致的 `.flimg` 文件。
2. **两阶段布局定址：** 先顺序缓冲 Section 2 至 Section 11 的精确字节长度并向上对齐至 4 KiB，从而在写出前确定最终 `file_byte_len`、`chunk_count = ceil(file_byte_len / 65536)` 以及 `Section 1`（`ChunkChecksumTable`）的精确大小与偏移。
3. **单遍流式块校验和计算：** 按最终文件偏移顺序写入临时文件 `.tmp.<pid>.<tid>`，每凑满 64 KiB 顺手计算一个 `xxh3_64` 校验和填入 `Section 1` 缓冲；最后回填 `Section 1` 与 4 KiB `FlimgHeader`（含 `header_checksum`）。
4. **刷盘与关闭：** 对临时文件描述符执行 `sync_data()` / `fsync`（按配置策略）并关闭句柄，确保磁盘元数据与全部内容完整落盘。
5. **同文件系统原子替换：** 调用 `rename(tmp_path, final_hash_path)` 将临时文件发布至内容寻址目标路径 `cache/flimg/<hex[0..2]>/<hex>.flimg`。由于文件名即内容哈希，若另一并发编译进程同时生成了完全相同的镜像，后执行的 `rename()` 在 POSIX 上为原子等价覆盖；既有映射进程持有的旧 inode 保持只读不可变，绝不触发 `SIGBUS`。
6. **异常清理：** 若写出过程中发生磁盘满或 I/O 错误，RAII 守卫在 `Drop` 时立即 `unlink` 临时文件 `.tmp.<pid>.<tid>`，绝不在缓存目录留下半截损坏镜像。

---

### 4.3 两级持久化架构与叶节点 `main.fl` 脏编辑全链路跟踪（`<= 150 ms`）

为了兼顾稳定上游包的极致加载吞吐与活跃主包的高频增量写入，`.flimg` 持久化采用清晰的**两级粒度**：

- **闭合上游包（`builtin`、`meta`、`build`、`attrs`、`std`、`json_kit`、`soa_kit` 等）：** 持久化为不可变的**整包级 `.flimg` 归档**。整个 6 包 sysroot 的磁盘总占用仅约 **~3.2 MiB**（其中热区 Section 0–9 合计仅 **~1.1 MiB**，冷区 `BodyIr` + `SpanMap` Section 10–11 合计约 **~2.1 MiB**）。
- **主包（当前正在频繁编辑的包）：** 持久化为**按模块划分的 `.flimg` 分片**（每片约 15–60 KiB，完整写入加原子 `rename` 耗时 **< 0.1 ms**）。修改 `main.fl` 时无需重写主包中其余未改动模块的 `.flimg` 分片。

#### 精确耗时跟踪：修改 `main.fl` 中一个函数体内的 1 行代码（`luna check`）

假设开发者在 `complex/flurry` 项目的叶节点文件 `main.fl` 的某个普通运行时函数体内改动了 1 行逻辑，随后在全新终端进程中执行 `luna check`：

1. **Stage 1–2 文件系统感知与 Merkle 校验（`~2 ms`）：** 对主包源文件执行 `stat` 与快速哈希（仅 `main.fl` 的 mtime 与内容哈希发生变化；所有上游依赖包均精确命中闭合 Merkle 键）。
2. **加载上游与未改动模块 `.flimg`（`~0.8 ms`）：** 对 6 个 sysroot `.flimg`、`json_kit.flimg`、`soa_kit.flimg` 以及主包中未改动的模块分片执行 `mmap`，校验各自 4 KiB 头部并绑定 `ImportTable`。**上游包的 0 个签名、0 个函数体与 0 个 `FnVerify` 被重新执行！**
3. **Stage 3–5 增量漏斗与强早期截断（`~5 ms`）：** 对 `main.fl` 中被编辑的顶层函数执行局部增量重解析（`reparse_incremental`）；`HeaderAstHash` 未变 → `ExportSlot` 与 `ImplSlot` 完全未受扰动；仅有这 1 个不透明运行时函数的 `BodyHirHash` 发生变化 → **Stage 5 强 Early Cutoff** 精确将且仅将 `FnBody(d)` 与 `FnVerify(Decl(d))` 标记为 `MaybeDirty`！
4. **单函数重 Elaboration + `FnVerify` + 分片刷盘（`~12–35 ms`）：** `UnitElab` 在 `pt.scratch` 中仅重新 elaborate 这 1 个函数（查询上游签名与 impl 时直接命中 `mmap` 上的静态 SIMD SwissTable，耗时 O(1)）；`FnVerify` 对照各被调方已缓存的 `FnVerificationSummary` 完成该函数的全部 5 步验证，随即**立即丢弃其 `BodyIr`**，并将更新后的 `main.flimg` 模块分片原子写盘（`< 0.1 ms`）。
5. **进程启动与 CLI 调度开销（`~15–25 ms`）：** 端到端冷进程墙钟耗时总计 **~35–70 ms**（远低于 **<= 150 ms** 预算，保有超过 **2 倍安全裕量**！）。即便开发者在 `main.fl` 中修改了一行影响 10 个同包调用方的**公开函数头/签名**，总耗时依然稳定落在 **~85–125 ms** 以内！

#### 单次 CLI 模式与常驻 Streaming Service / LSP 模式的 `FcuSession` 对比

`Fcu` 与 `.flimg` 采用同一套内核状态机同时服务单次命令行调用（`luna check` / `build` / `test`）与常驻进程模式（LSP / 后台驻留编译服务），二者仅在内存驻留周期上存在策略差异：

| 维度 | 单次 CLI 模式 | 常驻 `FcuSession` 守护模式（LSP / Daemon） |
|---|---|---|
| **进程启动与上游 `.flimg` 绑定** | 每次约 18–20 ms（`open_and_bind` 耗时 ~0.8 ms） | **0 ms**（上游 `MappedFlimg` 与 `bound_imports` 持续常驻，仅在依赖 Merkle 键变化时热替换新映射） |
| **主包未改动模块状态** | 启动时 `mmap` 既有模块 `.flimg` 分片 | 直接复用内存中的活跃 `Fcu` 声明表与 `FnSummaryTable`；后台异步原子刷新 `.flimg` 分片供后续 CLI 共享 |
| **文件替换与 `SIGBUS` 防护** | 每次打开不可变内容寻址路径 | 旧映射以 `Arc<MappedFlimg>` 计数持有；新分片写往全新 `<new_hash>.flimg` 并通过原子 `rename` 切换引用，旧映射在最后一个读者退出后自然 `munmap`，全程零 `SIGBUS` |
| **叶节点纯函数体编辑端到端延迟** | **~56 ms**（<= 150 ms SLA） | **~38 ms**（近乎实时编辑器诊断反馈） |
| **空闲内存治理** | 进程退出即全部归还 OS | 空闲窗口触发 `BodyStore` 冷却与旧 `PerThread` arena 收缩，常驻 RSS 稳定维持在 ~60–110 MiB |

---

## 5. 端到端 20 倍性能与内存预算验证

参考目标硬件环境：16–32 核 Linux x86_64 主机（与 [`AGENTS.md`](../../../../../AGENTS.md) §6 的基线测试环境一致），基准负载涵盖 `complex/flurry` 多包工作负载（6 个内置 sysroot 包 + `json_kit` + `soa_kit` + 主应用程序）以及 `json_kit` 测试套件。以下四个工作负载模型逐阶段量化了每一个架构变更如何共同兑现目标预算。

### 5.1 工作负载 1 — `complex/flurry` 冷构建 `luna check`（零磁盘缓存）

**目标：** `22.51 s / 8.06 GiB` → **`<= 1.10 s / <= 500 MiB`**（**>= 20.4 倍提速，>= 16.1 倍内存缩减**）。

| 阶段 | 旧管线耗时 | 旧管线峰值 ΔRSS | FCU 耗时（16 核） | FCU 峰值 RSS 贡献 | 实现该收益的核心机制 |
|---|---:|---:|---:|---:|---|
| 1. VFS 扫描、宏展开、解析、名称解析、文件 HIR | ~1.30 s | ~0.65 GiB | **~160 ms** | ~75 MiB | 按文件并行解析与文件级 HIR arena（无全程序 HIR 合并）；修复 `Token::keyword` 与 trait 作用域合并开销 |
| 2. 声明头与签名 Elab（`DeclSig`、`NominalLayout`、`ImplIndex`） | ~1.40 s | ~0.85 GiB | **~110 ms** | ~65 MiB | 按需惰性上游加载（复杂度 `O(\|used\|)`，不再贪婪展开 6,194 个 sysroot 签名）；紧凑 `TermId(u32)`（约 12 B/项 vs 旧版约 240 B） |
| 3. Comptime 求值与泛型 / `open fn` Elab | ~4.20 s | ~2.10 GiB | **~320 ms** | ~140 MiB | 直接运行在 `PerThread` + `BodyIr` 上的 `ComptimeVm`（**50,293 次 `prepare_required_root` / 24,228 次迷你 `Package` 构建 → 归零！**）；经 `Hole` 规范化的 `OpenInstance` 缓存（**命中率从 2% 跃升至 >90%**）；`SemanticPool` 纯调用记忆化 |
| 4. 函数体 Elab（`FnBody`） | ~1.41 s | ~0.88 GiB | **~190 ms** | ~45 MiB（同时活跃） | 16 核无锁工作窃取并行；扁平 SoA `BodyIr`（约 20 B/节点）；每个单元完成后重置线程局部 bump arena |
| 5. 资源、清理、流分析与内存效应验证（`FnVerify`） | **14.20 s** | **+3.58 GiB** | **~160 ms** | **~35 MiB** | **19 遍全程序物化与 `cleanup_scratch_package.clone()` → 1 遍按 `AnalUnit` 流式 `FnVerify`！** 提交 `FnVerificationSummary`（约 96 B/函数）后立即丢弃不透明 `BodyIr` |
| 6. 写出 `.flimg` 包/模块镜像（异步/并行） | — | — | **~45 ms** | ~15 MiB | 零编解码器的扁平 Pod 节区顺序写盘 + 原子 `rename()`（总写出量约 4–6 MiB） |
| **合计（`complex/flurry` 冷 `luna check`）** | **22.51 s** | **8.06 GiB** | **~0.985 s**（**22.8x**） | **~375 MiB**（**21.5x**） | **以 115 ms 时间裕量与 125 MiB 内存裕量超越 `<= 1.10 s / <= 500 MiB` 目标！** |

#### 峰值内存构成核算（冷构建 375 MiB 峰值）

对冷构建 `luna check` 峰值时刻全部常驻与瞬时分配的内存逐项核账，验证其严格低于 500 MiB 上限：

- **`SemanticPool`**（约 250K 个驻留 `TermId` × 平均约 16 B + 64 分片 SwissTable 控制开销）：**~14 MiB**
- **`HirStore`**（文件级 arena，每个闭合上游包在完成 `.flimg` 写出后即刻整包释放其 HIR arena）：**~75 MiB**
- **`Fcu` 核心表**（`DenseDeclTable`、`FrozenImplIndex`、`OpenInstanceTable`、`ComptimeMemoTable`、`DepGraph`）：**~65 MiB**
- **`BodyStore`**（仅保留透明函数体：泛型/comptime/inline 约 8,000 个函数 × 平均约 3 KiB）+ 最多 16 个同时在途的不透明函数体：**~30 MiB**
- **`FnSummaryTable`**（约 10,000 个已验证单元 × 平均约 128 B 证书含 extra 载荷）：**~1.3 MiB**
- **16 个工作线程 `PerThread` bump arena**（`16 × ~4 MiB` 高水位工作区，每单元复位）：**~64 MiB**
- **Rust 分配器元数据、线程栈、VFS 源码缓冲与字符串池：** **~125 MiB**
- **总计：~374 MiB <= 500 MiB 预算上限。**

#### 核数伸缩与低核机器表现

在 8 核开发机上，阶段 1、3、4、5 均具备良好的工作窃取并行度（约 6–7x 加速），冷 `luna check` 预计落在 ~1.6–1.8 s；而内存占用反而随并发线程数减少而进一步下降（8 个 `PerThread` arena 减少 ~32 MiB，峰值约 ~340 MiB）。由于 `BodyIr` 随验随丢，内存占用不再随函数总数线性爆炸，而是近似恒定于“声明头与透明模板总量 + 线程数常数项”。

#### 跨核数伸缩与 `.flimg` 缺页剖面预测表

下表总结了不同硬件规格下 `complex/flurry` 的预期时间与内存伸缩特性，以及热启动 `.flimg` 的 OS 物理页调入情况：

| 主机配置 | 冷 `luna check`（`complex/flurry`） | 冷 `luna check` 峰值 RSS | 冷 `luna build -O3` | `mem_cap` LLVM 工作线程限流 |
|---|---:|---:|---:|---|
| **1 核（`-j 1`）** | ~7.4 s | ~240 MiB | ~19.8 s | 1 个 LLVM 工作线程（确定性串行基线） |
| **4 核 / 8 GiB CI（`-j 4`）** | ~2.35 s | ~275 MiB | ~7.1 s | 4 个 LLVM 工作线程（每 CGU 瞬态 LLVM 峰值约 ~80–120 MiB） |
| **8 核（`-j 8`）** | ~1.38 s | ~315 MiB | ~4.4 s | 8 个 LLVM 工作线程 |
| **16 核（`-j 16`，目标参考机）** | **~0.985 s** | **~375 MiB** | **~3.07 s** | 16 个 LLVM 工作线程（`--thinlto-jobs=16`） |
| **32 核（`-j 32`）** | ~0.82 s | ~465 MiB | ~2.55 s | LLVM 上下文按 `min(32, host_ram_gib / 0.5)` 限流，避免 OOM |

在热 `luna check` 场景下，对整个 6 包 sysroot（磁盘总计 ~3.2 MiB，共 ~820 个 4 KiB 页）的页面驻留剖面如下：
- **热区（Section 0–9，约 280 页 / 1.1 MiB）：** 实际按需缺页调入约 **140–210 页（~0.6–0.85 MiB）**（仅触及被引用的符号、签名与 SwissTable 探测组）。
- **冷区 Section 10（`BodyIrSection`，约 380 页 / 1.5 MiB）：** 仅触及当前编辑直接触发的少数 `comptime` / 泛型模板页（约 **5–20 页**），其余 >95% 的上游不透明 `std` 函数体页面物理驻留数为 **0**。
- **冷区 Section 11（`ColdMetaSection`，约 160 页 / 0.6 MiB）：** 无报错编译路径下物理缺页数严格为 **0**。

---

### 5.2 工作负载 2 — `complex/flurry` 叶节点脏编辑 `luna check`（修改 `main.fl` 1 行）

**目标：** **`<= 150 ms`**（磁盘上已有热 `.flimg` 缓存，启动全新 CLI 进程）。

| 阶段 | 仅函数体编辑（`main.fl`） | 声明头/签名编辑（`main.fl`，波及 10 个调用方） | 峰值 RSS |
|---|---:|---:|---:|
| 进程启动、CLI 参数解析、文件系统 `stat` 与 Merkle 校验 | 18 ms | 18 ms | ~12 MiB |
| `mmap` 上游 `.flimg`（`sysroot` + `json_kit` + `soa_kit` + 未改动模块）+ 绑定 `ImportTable` | 2 ms | 2 ms | ~18 MiB（常驻热页） |
| Stage 3–5 局部增量重解析、AST/HIR 哈希与 Push-Pull 差异计算 | 6 ms | 12 ms | ~22 MiB |
| 重新 elaborate + `FnVerify` 脏 `AnalUnit`（1 个函数 vs 11 个函数） | 28 ms | 68 ms | ~45 MiB |
| 原子写出 `.flimg` 模块分片（`main.flimg`，约 40 KiB）+ 退出 | 2 ms | 2 ms | ~45 MiB |
| **叶节点脏编辑 `luna check` 合计** | **~56 ms** | **~102 ms** | **~65–95 MiB** |

*(无论是纯函数体修改还是波及 10 个调用方的签名修改，均充裕地优于 **<= 150 ms** 服务水平协议——而在常驻 Streaming Service / LSP 守护进程模式下，省去 18 ms 冷进程启动开销后，纯函数体编辑的增量反馈可进一步压低至 **~38 ms**！)*

---

### 5.3 工作负载 3 — `complex/flurry` 发布模式 `luna build -O3`

**目标：** 彻底消除 **16.4 s** 的单模块 LLVM 优化墙与 **14.2 s** 的清理验证墙。

| 阶段 | 旧管线冷构建 `-O3` | FCU 冷构建 `-O3`（16 核） | FCU 叶节点脏编辑 `-O3`（`main.fl` 改 1 行） |
|---|---:|---:|---:|
| 前端 + Elab + `FnVerify` | ~22.5 s | **~0.99 s** | **~0.06 s**（`.flimg` 命中） |
| 单态化与 `BodyIr` → `IirUnit` 降码（含 `bitvec_opt`） | ~4.8 s（单体 `iir::Package`） | **~0.28 s**（按 `MonoKey` 并行） | **~0.03 s**（仅重降脏 CGU） |
| 直接 LLVM-C IR 构造 + 并行 CGU 预链接 `-O3` → `.flbc` | 16.4 s（单核文本 `.ll` 优化） | **~1.15 s**（16 个并行 CGU） | **~0.14 s**（仅 1 个脏 CGU；其余 15 个 `.flbc` 命中！） |
| 并行 ThinLTO 后端 + `lld` 链接（`--thinlto-jobs=16 --thinlto-cache-dir`） | ~0.9 s | **~0.65 s** | **~0.25 s**（ThinLTO 缓存直接命中未改动模块！） |
| **发布模式 `luna build -O3` 合计** | **~44.6 s** | **~3.07 s**（**14.5x**） | **~0.48 s**（**92.9x**） |

---

### 5.4 工作负载 4 — `json_kit` 热运行 `luna test`

**目标：** 根治 **56 s** 的热 `luna test` 性能瓶颈。

| 阶段 | 旧管线热 `luna test` | FCU 热 `luna test`（全套测试） | FCU 单个脏测试 |
|---|---:|---:|---:|
| 前端 + Elab + `FnVerify`（sysroot `.flimg` + `json_kit` 分片） | ~12–18 s | **~0.12 s** | **~0.06 s** |
| 降码 + 共享库 CGU（`std.*`、`json_kit.*`） | ~22 s（全量重物化 + 重发射！） | **~0.05 s**（`.flobj` 缓存命中！） | **~0.02 s**（`.flobj` 命中！） |
| 测试驱动分片 CGU（直接 LLVM-C `-O0`，并行） | ~16 s（单份/批量文本 `.ll`） | **~0.35 s**（仅测试垫片） | **~0.06 s**（仅 1 个测试分片） |
| `lld` 链接 + 并行原生测试执行 | ~2–4 s | **~0.45 s** | **~0.12 s** |
| **热 `luna test`（`json_kit`）合计** | **~56.0 s** | **~0.97 s**（**57.7x**） | **~0.26 s**（**215x**） |

---

## 6. 分阶段切换计划与健全性验证门禁

为确保在不锁死多 crate 并行开发、也不引入永久性兼容包装层的前提下彻底删除 `nir::Package`，下游切换按严格的**四个纵向切片阶段**推进；每一阶段都必须交付可独立构建、可独立回归验收且立即产生可观测性能与内存收益的完整闭环。

### 阶段顺序（严格纵向切片）

```mermaid
flowchart LR
    D1["Phase D1<br/>FnVerificationSummary<br/>+ 按单元 FnVerify<br/>(-14.2s / -3.58 GiB)"] --> D2["Phase D2<br/>IirUnit + 直接 LLVM-C<br/>+ CGU 缓存 (.flobj/.flbc)<br/>(-16.4s opt / 56s->1s test)"]
    D2 --> D3["Phase D3<br/>零拷贝 .flimg 持久化<br/>+ 增量漏斗接线<br/>(<=150ms dirty check)"]
    D3 --> D4["Phase D4<br/>硬删除 nir::Package<br/>(rg 匹配数 == 0)"]
```

1. **阶段 D1 — `FnVerificationSummary` 与按 `AnalUnit` 执行的 `FnVerify`：**
   - 在 `program_verification` 中落地 `FnVerificationSummary`、`VerifyKey`、`UnitVerify<'pt>`、`FcuContractOracle` 以及局部 Tarjan SCC 不动点引擎。
   - 将 `luna::frontend::check` 直接切换至 `pt.ensure_fn_verify` + 不透明 `BodyIr` 即刻释放生命周期。
   - **退出准入条件：** 全部现有 `program_verification` 与 `luna check` 回归测试在 `-j 1` 与 `-j 16` 下完全通过；`cleanup_scratch_package`、`check_borrowed_or_higher_order_function` 与 `PackageSession` 已从代码库物理移除。
   - **立即可见的收益：** 彻底删除 `cleanup_scratch_package`、`check_borrowed_or_higher_order_function` 与 `PackageSession`——直接夺回 **14.2 s 耗时与 3.58 GiB 峰值内存**！
2. **阶段 D2 — `IirUnit`、直接 LLVM-C 构造器与并行 CGU 缓存（`.flobj` / `.flbc`）：**
   - 落地按 `MonoKey` 执行的 `materialization::lower_mono_unit`、`verify_iir_unit` 与扁平 SoA `IirUnit`（完整兑现运行时环境交付与清理帧 thunk 规则）。
   - 扩展 `host/llvm_capi.rs` 引入直接 LLVM-C IR 构造符号；落地确定性模块级 CGU 切分、面向 `-O2`/`-O3` 的 ThinLTO `.flbc` 发射、面向 `-O0`/`luna test` 的 `.flobj` 发射，以及基于 `CguCacheKeyInput` 的磁盘内容寻址缓存。
   - **退出准入条件：** `iir::Package` 与 `host/llvm.rs` 的单体文本 `.ll` 主路径移除；`verify_iir_unit` 7 项不变量测试全绿；`json_kit` 热 `luna test <= 1.8 s` 且 `-O3` 基准零吞吐退化。
   - **立即可见的收益：** 彻底消除单体 `iir::Package`、文本 `.ll` 解析税、**16.4 s** 单核 LLVM 优化高墙以及 **56 s** 热 `luna test` 灾难！
3. **阶段 D3 — 零拷贝 `.flimg` 持久化：**
   - 落地 `FlimgWriter` 与 `MappedFlimg`（4 KiB 页对齐、`ImportTable`、静态 `ExportSwissTable` / `ImplSwissTable`、`FnSummarySection`、按需缺页 `BodyIrSection` 与 `ColdMetaSection`、64 KiB 块级校验和原子位图）。
   - 将 `incremental_funnel.rs` 的 Stage 1–5 直接接入 `Fcu` 与主包模块 `.flimg` 分片。
   - **退出准入条件：** 全部对抗性损坏测试与 `mincore` 按需缺页验证通过；冷/热 `luna check` 与 `luna build` 位级一致；旧 `FLPK`/`FLUB` 编解码器物理删除。
   - **立即可见的收益：** 解锁 **<= 150 ms** 的叶节点脏编辑 `luna check`，并删除 `package_cache.rs` 与 `nir::codec` 中超过 **3,000 行**手写 `FLPK` / `FLUB` 编解码代码！
4. **阶段 D4 — 硬删除 `nir::program::Package`：**
   - 物理删除 `struct nir::program::Package`、`DeclarationSnapshot`、`BorrowedCatalog`、`PreparedCatalog`、`ClosedDeclarations`、`InstantiationSession`、`nir::phases::*`、`nir::copy_budget::clone_reachable_declaration_source` 以及 `cleanup::prepare_source_impl`。
   - **完成硬不变量：** 在仓库根目录执行 `rg "nir::(program::)?Package" compiler/` 返回 **0 条匹配**。

#### 阶段切换期间的纪律约束

- **禁止永久垫片：** D1–D3 期间若临时存在局部桥接转换以保持其他尚未切换的子命令可编译，该桥接必须在 D4 结束前连根拔除，绝不允许以“保留兼容层以便测试”的名义留在主干代码中。
- **阶段内回归闭包：** 每一阶段合入 `dev` 前必须全量通过下方全部 5 项强验证门禁中适用于本阶段的检查项，严禁为追逐短期通过率而注释、弱化或跳过任何安全/资源检查。

---

### 强制验证与健全性门禁

依据 [`AGENTS.md`](../../../../../AGENTS.md) §1 的开发原则，以下 5 项验收门禁为不可妥协的硬标准（绝不为追求短期测试通过率而放松检查）：

1. **冷构建与热缓存位级一致（Cold vs Warm Bit-Exact Parity）：**
   - 对 `complex/flurry` 与整个 6 包 sysroot 分别执行无缓存冷构建（清空临时缓存目录）与复用 `.flimg` + `.flobj`/`.flbc` 缓存的热构建；二者必须产出**完全一致的诊断信息**、**逐字节相同的 `FnVerificationSummary` 哈希**，以及**完全一致的原生测试输出**。
   - 自动化校验方式：导出冷/热两次运行的 S-表达式摘要转储（`--emit nir` / 摘要哈希清单），执行逐行 `diff` 断言 0 差异。
2. **线程数无关确定性（`-j 1` vs `-j 16`）：**
   - 对比单线程（`-j 1`）与 16 线程并行（`-j 16`）运行结果：所有诊断必须按完全相同的源码位置顺序输出，所有 `summary_hash`、`IirUnit::content_hash` 与 CGU 缓存键哈希必须**逐比特完全一致**，彻底证明不存在全局计数器竞争或调度序泄漏。
   - 特别覆盖含相互递归私有 SCC 的模块与多模块交错泛型实例化场景，确保线程竞争顺序不影响 `SccGuard` 协调结果与 `PhysicalCodegenKey` 分桶顺序。
3. **程序验证健全性矩阵：**
   - **相互递归私有函数 SCC 健全性：** 覆盖 2-环与 3-环相互递归私有函数用例，验证其经由局部 Tarjan SCC 不动点准确收敛，能够可靠拒绝 `outcomes` / `&r T` 违约（`E7301`–`E7308`），且**绝对不会**获得 LLVM `willreturn` 属性（在 `--emit llvm-ir` 输出中显式断言不含 `willreturn`）。
   - **公开边界强制隔离：** 修改任意 `pub fn` 的函数体（保持签名不变）时，既绝不会削弱其调用方的任何契约检查，也绝不会触发调用方 `FnVerify` 的无效失效或重算（通过依赖追踪日志断言调用方 `FnVerify` 执行次数为 0）。
   - **全控制流仿射资源与清理顺序：** 全面覆盖提前 `return`、错误传播（`!`）、代数效应处理器（`#{}`，含恢复与中止两条分支）以及默认全局 `DefaultAllocator` vs 自定义运行时依赖 allocator 容器（`Vec`、`String`、`JsonDoc`）在正常路径与展开路径下的 `Once` / `Copy` / `Drop` 清理顺序与按值（`lift K`）/指针（`lift *A`）环境载体加载正确性（通过带计数探针的自定义 `Drop` 与自定义 `Allocator` 原生测试验证零泄漏、零双重释放）。
   - **错误运输与代数效应 ABI 严格分离：** 在 `verify_iir_unit` 单元测试（含故意构造的跨界污染负例）与原生执行测试中双向验证 `!E T` 错误运输与 `#[Eff]` 代数效应控制流绝不发生 ABI 交叉污染。
4. **`.flimg` 内存安全与损坏弹性：**
   - **对抗性损坏单元测试：** 构造截断头部、损坏校验和、未 4 KiB 对齐节区偏移、越界 `RawTag(u8)` 以及冷区 `BodyIrSection` 某个 64 KiB 块内的单比特翻转等故障镜像；验证 `MappedFlimg` 全部确定性地返回 `FlimgError` 并干净回退至冷重建，全程**零 panic、零 `SIGBUS`、零未定义行为**（在 Miri / ASan / UBSan 下验证核心解析与 Pod 转换逻辑）。
   - **按需缺页实测验证：** 在冷页缓存环境（或 `posix_fadvise(..., POSIX_FADV_DONTNEED)` 清理后）下，通过 Linux `mincore` 系统调用检查已映射的 `std.flimg` 虚拟地址区间与进程 RSS 采样，确认对叶节点文件执行 `luna check` 时，上游 `std` 中未被引用函数的冷 `BodyIrSection` 页面物理缺页驻留数严格为 **0**。
5. **性能与内存回归门禁：**
   - 自动化基准套件持续断言：`complex/flurry` 冷 `luna check <= 1.10 s / <= 500 MiB`，叶节点脏编辑 `luna check <= 150 ms`，`json_kit` 热 `luna test <= 1.8 s`，并且 `json_kit` 与 `soa_kit` 在 `-O3` 下的原生运行时吞吐量相较单模块基线**零回退**（直接验证 ThinLTO 跨模块内联 100% 生效）。

| 门禁编号 | 门禁名称 | 适用阶段 | 关键量化/布尔通过判据 |
|---:|---|---|---|
| 1 | 冷/热位级一致 | D1–D4 | 诊断、`summary_hash`、测试输出 `diff == 0` |
| 2 | 线程数无关确定性 | D1–D4 | `-j 1` 与 `-j 16` 的哈希与诊断序逐比特一致 |
| 3 | 验证健全性矩阵 | D1–D4 | SCC 无 `willreturn`、公开边界 0 误传播、清理 0 泄漏/0 双重释放、错误/效应 ABI 0 交叉 |
| 4 | `.flimg` 安全与按需缺页 | D3–D4 | 全部注入损坏返回 `FlimgError`（0 panic/UB）；`mincore` 冷未引用页驻留数为 0 |
| 5 | 性能与内存回归 | D1–D4 | 冷 check `<= 1.10s / <= 500 MiB`；脏 check `<= 150ms`；热 test `<= 1.8s`；`-O3` 零回退 |

#### 门禁自动化验收检查清单（CI 与本地回归蓝图）

为确保上述五项门禁能够以零人工干预的方式持续运行，每个阶段合入前均须执行以下标准化验收步骤：

1. **门禁 1 & 2 确定性差分脚本：**
   - 在全新隔离缓存目录 `cache_j1` 下以 `-j 1` 冷跑 `luna check --emit nir` 与 `luna test`，保存规范 S-表达式转储与摘要哈希清单 `out_cold_j1.sexp`；
   - 在同一缓存目录复用 `.flimg` / `.flobj` 再跑一次，产出 `out_warm_j1.sexp`；
   - 在全新隔离缓存目录 `cache_j16` 下以 `-j 16` 冷跑产出 `out_cold_j16.sexp`；
   - 断言三份文件 `sha256` 完全一致（零字节差异）。
2. **门禁 4 `mincore` 冷页零缺页测试：**
   - 预先构建并落盘 6 包 sysroot 的 `.flimg` 归档；
   - 测试进程在调用 `MappedFlimg::open_and_bind` 之前对映射文件执行 `posix_fadvise(fd, 0, len, POSIX_FADV_DONTNEED)` 排空内核页缓存；
   - 对仅调用 1 个基础算术函数的叶节点 `leaf.fl` 执行完整 `luna check`；
   - 对 `std.flimg` 的 `Section 10`（`BodyIrSection`）中未引用函数对应的虚拟地址页范围调用 `mincore()`，断言返回向量中所有未引用页的最低位（resident bit）全部为 `0`。
3. **阶段 D4 物理删除收官审计：**
   - 运行 `rg "nir::(program::)?Package" compiler/` 断言输出为空（0 匹配）；
   - 运行 `rg "cleanup_scratch_package|prepare_source_impl|DeclarationSnapshot|InstantiationSession" compiler/` 断言输出为空（0 匹配）；
   - 确认 `compiler/nir` 中已不存在 `nir::phases::*` 与手写 `nir::codec`，且全工作区 `cargo test` 与真实 sysroot 端到端集成测试全部通过。

---

### 跨规范端到端架构闭环总表（`01`–`04` 协同边界）

作为 FCU 架构四部曲的收官规范，本文档与前序三份规范共同构成一条无单体瓶颈、无兼容残余的端到端编译闭环：

| 规范文档 | 核心载体 | 向上游提供的不变量 | 向本下游管线交付的能力 |
|---|---|---|---|
| [`01-semantic-pool.md`](01-semantic-pool.md) | `SemanticPool`、`TermId`、`TypeRef`、`1+31` 句柄 | 位置无关、跨包免重编号的紧凑语义驻留 | `FnVerify` / `IirUnit` 的 4 B 句柄与 `.flimg` 零拷贝 `TermSection` |
| [`02-fcu-and-concurrency.md`](02-fcu-and-concurrency.md) | `Fcu`、`PerThread`、`AnalUnit`、`FrozenImplIndex` | 无锁 single-flight 查询与跨线程 wait-edge 环检测 | 按单元并行 `FnVerify`、局部 Tarjan SCC 协调与 O(1) trait/impl 查找 |
| [`03-body-ir-and-comptime.md`](03-body-ir-and-comptime.md) | 扁平 SoA `BodyIr`、`BodyIrRef`、`ComptimeVm` | 零 `prepare_required_root` 迷你包、约 20 B/节点紧凑体 | `FnVerify` 单遍零拷贝验证、验证后即丢、以及 `.flimg` 冷区按需缺页 |
| **本文档（`04-downstream-no-package.md`）** | `FnVerificationSummary`、`IirUnit`、CGU 缓存、`.flimg` | 彻底删除 `nir::Package` 与单体 `iir::Package` | `<= 1.10 s / <= 500 MiB` 冷 check、`<= 150 ms` 脏 check、`<= 1.8 s` 热 test、并行 ThinLTO `-O3` |

当阶段 D4 收官审计归零、上述五项强验证门禁全部持续绿灯时，Flurry 编译器即正式完成从“全程序单体 `Package` 拷贝与文本 `.ll` 单核优化”向“全链路数据导向、流式验证、零拷贝持久化与并行增量代码生成”的彻底跃迁。
