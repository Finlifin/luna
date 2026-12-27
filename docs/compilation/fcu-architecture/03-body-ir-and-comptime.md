# 03 — Flat SoA `BodyIr` & `ComptimeVm v2` Architecture

> [!NOTE]
> 本文是 Flurry **FCU（Flurry Compilation Unit）从零重构架构**的第三篇规格文档，承接：
> - `01-semantic-pool.md`（`SemanticPool`、`TermId(u32)`、`SymId(u32)`、`DeclId(u32)`、`ExtraSlice`（下文简记为 `SliceId` 同义）、`RuntimeEnvId(u32)`、`TypeRef`）
> - `02-fcu-and-concurrency.md`（`Fcu`、`PerThread<'fcu>`、`UnitElab<'pt>`、`AnalUnit`、Single-Flight 查询与 `DepGraph`）
> 并向下游输出 `BodyIr` 契约至：
> - `04-downstream-no-package.md`（Per-`AnalUnit` `FnVerify`、`FnVerificationSummary`、`Iir` 流式降码、CGU 与 `.flimg` 持久化）
>
> 核心目标：**100% 删除 `nir::program::Package`、递归堆树 `nir::Expr` 与 `prepare_required_root` 迷你包重建体系**，将 `BodyIr` 单节点热区压降至 **`~18–22 B`**；并交付 **ComptimeVm v2**（64-bit `ComptimeVal` + 求值局部可回收 `ComptimeArena` 零 `SemanticPool` 污染 + `NSBC` 风格定宽 32-bit 寄存器字节码 `ComptimeBc` + 零 LLVM 轻量 W^X `x86_64` Baseline/Loop-OSR JIT），支撑 `luna check` 达成 **20x 提速与 16x 内存压降**（`22.51s / 8.06 GB` → 冷启动 `<= 1.1s / <= 500 MB`，叶节点脏增量 `<= 150 ms`），同时让重度编译期计算（加密表、解析器生成、大规模 `comptime` 循环与大整数运算）达到近原生执行吞吐与 O(1) 内存回收。

---

## 一、现状病灶审计：为何旧 NIR + Comptime 架构崩溃

对 `compiler/nir/src/program.rs`、`compiler/elaboration/src/program/required.rs`（及 `required/`）、`compiler/elaboration/src/program/cmtt.rs`、`compiler/comptime_{interpretor,compiler,executor,runtime}/` 的逐行审计确认了四大结构性灾难：

### 1. 递归堆树 `nir::Expr` 的内存与分配灾难
当前 `nir::program::Expr`（`program.rs:430`）包含：
- `ty: Term`（内联 `<= 56 B` + 递归堆树子节点）
- `source: SourceRange`（`8 B`，热冷混放污染 L1d 缓存行）
- `kind: ExprKind`（166 个变体，大量 `Box<Expr>`、`Vec<Expr>`、`Vec<Term>`、`String`、`BTreeMap`）
- 叠加 `Pattern`（20 个变体递归 `Box<Pattern>` / `Vec<Pattern>`）、`MatchPlans`（整包 `BTreeMap<MatchPlanKey, MatchPlan>`）、`SafetyContracts`（整包 `BTreeMap`）后，单个 `Expr` 节点连同堆分配头与子分配平均消耗 **240–380 字节**。
- `perf` 实测（`ai_dev_logs/elaboration_perf_report_2026-12-05.md`）：`malloc/free/memcpy` + `ExprKind::clone` + `drop_glue::<ExprKind>` 合计占热路径总周期 > 20%，且导致严重 L1i/L1d/LLC 抖动与 8+ GB RSS 峰值。

### 2. `prepare_required_root` 与 24,228 次迷你 `nir::Package` 重建
在 `complex/flurry` 负载下，`Checker::prepare_required_root_or_cached`（`required.rs:1823`）被调用 **50,293 次**，其中 **24,228 次**穿透缓存进入完整重建路径。根因链条如下：
1. **每次求值都把单个表达式包装成临时函数并克隆整条依赖闭包**：
   - `capture_required_entry`（`required/capture.rs:100`）构造合成 `<required-comptime>` `nir::Function`；
   - `required_source_closure`（`required/source_closure.rs:12`）BFS 遍历全部可达 comptime callee 并逐个 `clone_function`；
   - `required_trait_world`（`required/trait_world.rs:13`）过滤并快照全包 `traits` / `implementations`。
2. **现场拼装一个全新的迷你 `nir::program::Package`**（`required.rs:2549`）：
   - 塞入 `structs`、`enums`、`newtypes`、`alias_contracts`、`statics`、`normal_forms`、`function_parameters`、`traits`、`implementations`、`functions`、`definition_attributes`、`member_attributes`、`volatile_storage`、`layout_alignments`、`safety_contracts`、`runtime_domains`、`global_runtime_deliveries`；
   - 对该迷你包现场执行 `contracts::inherit(&mut package)`；
   - 调用 `RequiredWorld::capture`（`required/prepared.rs:63`）→ `DeclarationSnapshot::capture_for_data_owner` → `phase_inspection().check_package_with_evidence()`（每次重建 `Declarations` + 跑遍 `declaration_parameter_domains_checked`）→ `flow::validate_machine_operations_checked_with_jobs`。
3. **每次重新建立 `CodeSession` 与堆分配字节码**：
   - `RequiredWorld::code()` 构造 `CodeSession` → 建 `SourceIndexes` → 调用 `comptime_compiler::compile` 把克隆出来的 `nir::Expr` 编译成充满 `Box<Term>`/`Arc<Term>`/`Vec<Register>`/`BTreeMap` 的 `Vec<Op>`；
   - `comptime_interpretor::Interpreter` 用 `Storage(Arc<Mutex<Value>>, Arc<Mutex<Responsibility>>)`（每个局部变量 2 个 `Arc<Mutex<_>>` 堆块 + 96B 递归 `Value`！）跑完求值，再把结果转回 `Term`，然后**整块销毁**迷你 `Package` 与 `CodeSession`。
4. **Epoch 级连环失效**：
   - `PreWorldPureMemo`（`required.rs:49`）使用粗粒度 `RequiredWorldEpoch`（任一 struct/enum/impl/attr/refinement 增长即清空全表），且任何 `scoped_parameters`、`abstract_value_parameters`、`active_implicit_call_site`、或 `attribute_demands.tracks_publications()` 都直接绕过缓存。
5. **CMTT 同样在伪造 `nir::Package`**：
   - `cmtt.rs:42` `code_storage_metadata()` 仅为了做阶段存储校验就每次拼装临时 `n::Package`；展开期依赖全局单调计数器 `quote_identity_cursor`、`next_temporary_binding`、`expansion_sources`，破坏并发与增量稳定性。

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
    pub safety: SafetyLevel,            // u8: Safe=0, Spec=1, Verified=2, Unsafe=3
    pub boundary: ContractBoundary,     // u8: Private=0, Public=1, CaseDef=2, TraitMethod=3
    pub flags: BodyFlags,               // u8: PURE | INLINE | HAS_LOOPS | HAS_EFFECTS | HAS_QUOTES | HAS_SPEC_OPS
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

### 3. `data: u64` 位打包约定

定义统一零成本辅助函数（`#[inline(always)]`）：
- `pack2(a: u32, b: u32) -> u64`: `(a as u64) | ((b as u64) << 32)`
- `pack_sub(sub: u8, payload: u32) -> u64`: `(sub as u64) | ((payload as u64) << 32)`
- `pack_flags24(flags: u8, val24: u32, hi: u32) -> u64`: `((flags as u64) | ((val24 as u64) << 8)) | ((hi as u64) << 32)`
- `ExtraSlice` 在 `extra: Vec<u32>` 中按定长前缀约定存储，**绝不在 `extra` 之外再做堆分配**。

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
| `0x0B LitTerm` | `Literal(SignedInteger\|UnsignedInteger 超 64b \| BitVec \| Integer \| Float \| Description)` | `TermId.0 as u64`（已在 `SemanticPool` 驻留） | 无 |
| `0x0C LitPendingNum` | `Literal(PendingInteger \| PendingFloat)` | `pack_sub((is_float << 1) \| negative, SymId.0)` | 无 |
| `0x0D Local` | `Local(LocalId)` | `LocalIdx.0 as u64` | 无 |
| `0x0E Function` | `Function(DeclarationId)` | `DeclId.0 as u64` | 无 |
| `0x0F TypeValue` | `TypeValue(Term)` | `pack2(core: TermId, env: RuntimeEnvId)` | 无 |
| `0x10 ComptimeValue` | `ComptimeValue(Term)` | `pack2(core: TermId, env: RuntimeEnvId)` | 无 |
| `0x11 StagedValue` | `StagedValue(Term)` | `pack2(core: TermId, env: RuntimeEnvId)` | 无 |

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
| `0x07 LitInline` | `Literal(Bool\|Char\|F16\|Bf16\|F32\|I32\|U32)` | `pack_sub(lit_tag, val32)` | 无 |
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

#### 2.3 Flurry 数值类型精确区分契约（机器标量 vs 任意精度 `Integer` / 精确 `Float`）
- **定宽机器整数与浮点**（`i8..i64`, `u8..u64`, `isize`, `usize`, `f16`, `bf16`, `f32`, `f64`）保留其精确类型标签（`IMM_I64_SMALL` / `IMM_U64_SMALL` / `IMM_ISIZE_SMALL` / `IMM_USIZE_SMALL` / `IMM_NARROW` / `RotatedF64` / `IMM_F64` 或对应的 `ArenaObj::Boxed*`）；`i128`/`u128` 统一落入 `ArenaObj::BoxedI128` / `BoxedU128`。
- **任意精度编译期整数 `Integer` 与精确十进制浮点 `Float`（`DecimalValue`）**：
  - 静态类型明确的算术指令由字节码子操作码区分定宽溢出检查 vs 任意精度运算；
  - 任意精度 `Integer` 值在 `ComptimeArena` 中以 `ArenaObj::BigInt` 存储（搭配小整数内联 1-limb 快速路径与 limb 缓冲复用池，不与机器 `i64` 混淆，且对 `SemanticPool` 零写入）；精确十进制 `Float` 以 `ArenaObj::DecimalFloat` 存储，绝不因近似转换为 `f64` 丢失精度。

#### 2.4 与 JIT ABI 强绑定的编译期位布局断言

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

#### 3.2 硬性资源护栏（`VmBudget`）

失控 comptime（死循环、指数级字符串拼接、无限递归、失控大数幂运算）必须在触发 OS OOM 前确定性失败并产出带精确 `SourceRange` 的结构化诊断：

| 预算项 | 默认上限 | 配置方式 | 检查点与确定性错误 |
|---|---:|---|---|
| `max_arena_bytes` | **`64 MiB`** | `LUNA_COMPTIME_MAX_ARENA_MB` / CLI | 每次 `ComptimeArena::alloc_*` **分配前**先检 `live_bytes + need <= max_arena_bytes` → `VmError::ArenaBudgetExhausted` |
| `max_steps` | **`10_000_000`**（可按模式配置） | `VmBudget::max_steps` | 每次 `Safepoint` / 循环回边 / 函数调用扣减（Tier 0/1/2 **完全同口径**）→ `VmError::StepBudgetExhausted` |
| `max_call_depth` | **`256`** | `VmBudget::max_call_depth` | 函数/闭包调用压栈前检查 → `VmError::CallDepthExhausted` |
| `max_synth_defs` | **`4_096`** | `VmBudget::max_synth_defs` | `BuildNominal` / `PublishLocalDef` 暂存前检查 → `VmError::SynthDefBudgetExhausted` |
| `max_ref_path_depth` | **`128`** | 固定常量 | `SlotRefProject` 投影深度检查 → `VmError::DepthExhausted` |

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
- `ArenaHandle(id)` → 递归冻结 `arena.get(id)` 为对应规范 `TermKey` 并 intern 至 `SemanticPool`；
- `IMM_SLOT_REF(r)` → 仅当语义允许按值读取（如求值结果位置）时，按 `ComptimeSlots` 路径读取当前内容并递归冻结；在禁止值引用的位置报 `VmError::EscapedValueReference`；
- `IMM_CODE(_)` → 拒绝进入普通 `Term` 域（`ExpressionCode`/`PatternCode` 仅限 CMTT `UnitElab` 内部流转）；
- `IMM_UNINIT` → 确定性报 `VmError::UninitializedLocal`。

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

**寄存器约定与零溢出保证**：
- 每个调用帧固定拥有 32 个 64-bit 虚拟通用寄存器 `regs: [ComptimeVal; 32]`（`r0..r15` 参数与临时值，`r16..r17` 编译器暂存，`r19..r28` 被调保存）+ 按需定长 `local_slots: Vec<ComptimeVal>`（索引覆盖 `u16`，支持任意数量局部变量与溢出槽）。
- 当线性寄存器分配活跃变量超过 30 个时自动溢出至 `local_slots` 并插入 `LoadSlot`/`StoreSlot`——**固定 5-bit 寄存器字段永不溢出，无需 v1 的 `WIDE_OP` 二次解码分支！**

#### 4.2 `ComptimeBc` 完整指令集覆盖（ZERO `EVAL_EXPR_NODE` 回退）

| 格式族 | 编码段 | 核心操作码 | 语义与热路径说明 |
|---|---|---|---|
| **R-type** | `0x00..=0x17` | `IntAdd`, `IntSub`, `IntMul`, `IntDiv`, `IntRem`, `IntNeg`, `BitAnd`, `BitOr`, `BitXor`, `BitNot`, `Shl`, `Shr`, `UShr`, `FloatAdd`, `FloatSub`, `FloatMul`, `FloatDiv`, `FloatRem`, `FloatNeg` | `sub[6:0]` 编码目标数值域（定宽检查溢出 / 包装 / 任意精度 `Integer` / `f64` / `f32` / `f16` / `bf16` / `DecimalFloat`）；Tier-2 JIT 直接内联 57-bit 整数与 `RotatedF64` |
| **R-type** | `0x18..=0x27` | `CmpEq`, `CmpNe`, `CmpLt`, `CmpLe`, `CmpGt`, `CmpGe`, `TemplateEq`, `BitEq`, `TypeEqual`, `Not`, `Mov`, `Swap`, `BitIndex`, `BitConcat`, `ListIndex`, `ListConcat` | 标量/位向量/类型等价与集合基础操作，零额外查表 |
| **A-type** | `0x40..=0x4F` | `Load`, `LoadConstWide`, `LoadUnit`, `LoadTrue`, `LoadFalse`, `LoadNull`, `LoadSlot`, `StoreSlot`, `LoadSlotWide`, `StoreSlotWide`, `SlotRefNew`, `SlotRefProject`, `SlotRefRead`, `SlotRefWrite`, `UnaryConv` | 常量/槽位加载、严格无指针 `SlotRef` 路径投影与原地更新、全部 9 种 `UnaryConv` |
| **A-type** | `0x50..=0x5F` | `LoadField`, `StoreField`, `LoadNamedField`, `LoadIndex`, `StoreIndex`, `BitSlice`, `BitWindow`, `BitAssign`, `BitUpdate`, `MatchSwitch`, `EnumIs`, `EnumField`, `ErrIsOk`, `ErrTagEq`, `ErrPayload`, `OptIsPresent` | **`CompactMatchPlan` 决策 DAG 直接降码**：`match`/`when`/`LetPattern` 全部编译为 `EnumIs`/`OptIsPresent`/`ErrIsOk`/`ErrTagEq`/`MatchSwitch` + `JmpIfNot` 原生分支，热循环内零递归解释！ |
| **A-type** | `0x60..=0x7F` | `NewTuple`, `NewList`, `NewRecord`, `NewAnonRecord`, `NewObject`, `NewVariant`, `NewClosure`, `OptPresent`, `OptAbsent`, `OptUnwrap`, `ErrConvert`, `TypeCtor`, `NormalFormCtor`, `Reflect`, `BuildNominal`, `PublishLocalDef` | 所有临时聚合直接分配于 `ComptimeArena`（零 `SemanticPool` 污染）；反射与类型合成走一等 helper |
| **J-type** | `0x80..=0x87` | `Jmp`, `JmpIf`, `JmpIfNot`, `JmpIfNull`, `JmpIfNotNull`, `JmpFar`, `JmpBack` | 覆盖 `if`/`while`/`for`/`loop`/带标签 `break`/`continue` 与短路 `&&`/`||`；`JmpBack` 统一承载回边 `Safepoint` 与 OSR 升级点 |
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

---

### 5. 三级统一执行阶梯（Tier 0 / Tier 1 / Tier 2 零 LLVM W^X `x86_64` OSR JIT）

严格遵守 `docs/compilation/staging-and-freezing.md`（“comptime interpretation”与“comptime invocation”共享完全一致的语言语义，执行层级与预算差异绝不分裂语言子集）：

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

#### 5.2 Tier 1 — 懒编译每 `DeclId` 共享 32-bit `ComptimeBc` + Normalization Continuation
- **编译触发**：函数首次命中 `HAS_LOOPS`、调用次数 `>= 2`、或以可挂起步进模式（`eval_step` / `call_decl_step`）进入时，执行一次微秒级单遍 O(N) 降码并缓存于 `Fcu` 的 `OnceLock<Arc<ComptimeBc>>`。
- **完整 Normalization Continuation 支持**：
  - 当遇到 `HostObserve`（未解推断变量 `MetaId`、待就绪兄弟类型输入、待解析 trait 义务或待冻结声明）时，`ComptimeVm` 打包当前全部调用帧（`Vec<BcActivation>`，每帧含 `Arc<ComptimeBc>`、`pc`、`regs: [ComptimeVal; 32]`、`local_slots: Vec<ComptimeVal>`、`return_dst`）、`ComptimeArena`、`ComptimeSlots`、`VmBudget`、`CodeStore`、闭包与效应处理器栈为自包含 `'static` 的 `SuspendedVmFrame`，停泊于 `UnitElab::GoalQueue`；
  - 依赖就绪后按 `ResumeAction`（`DeliverToReg { dst }` / `RetryInstruction { inst_pc, dst }`）从精确指令 `pc` 继续执行，**绝不重放前半段副作用**；
  - 若在 Tier 2 原生代码中触及 `HostObserve`，原生代码先将全部脏寄存器写回 `regs`/`local_slots`，以 `JitExitKind::HostObserve` 退回 Tier 1，再由 Tier 1 构造与纯 Tier 1 完全同构的 `SuspendedVmFrame`！

#### 5.3 Tier 2 — 零 LLVM 轻量 W^X `x86_64` Baseline + Loop-OSR JIT

借鉴 `/home/fin/nessa2/engine/jit/`（`code_cache.rs`、`x86_64.rs`、`tier1.rs`、`tier2.rs`），在 `comptime_vm::jit` 中实现**完全零 LLVM / 零 Cranelift 外部依赖**的自研轻量 `x86_64` JIT（约 2,500–4,000 LOC）：

1. **严格 W^X 有界 `CodeCache`（每 `Fcu` 实例独立拥有）**：
   - 默认可执行内存硬上限 **`16 MiB`**（`DEFAULT_MAX_CODE_BYTES = 16 * 1024 * 1024`，可通过 `LUNA_COMPTIME_JIT_MAX_MB` 配置；模式通过 `LUNA_COMPTIME_JIT=auto|off|baseline|osr` 控制）。
   - **严格 W^X 生命周期**：
     - Unix：`mmap(PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANON)` → 写入机器码 → `mprotect(PROT_READ | PROT_EXEC)` 永久密封；
     - Windows：`VirtualAlloc(PAGE_READWRITE)` → 写入机器码 → `VirtualProtect(PAGE_EXECUTE_READ)` + `FlushInstructionCache`。
     - 内存页在任何时刻**绝不同时具备可写与可执行权限**；密封后的 `ExecutableBuffer` 实现 `Send + Sync`，通过 `OnceLock<Arc<CompiledNativeFn>>` 跨 `Fcu` 所有工作线程无锁并发调用。
   - 当 `CodeCache` 达到 16 MiB 上限时，返回 `JitError::CodeCacheFull` 并优雅退回 Tier 1 执行，**绝不报错中断编译**。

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

#### 5.4 跨平台兼容与 `Tier0 == Tier1 == Tier2` 确定性等价契约

- **非 `x86_64` 平台**：整个 `comptime_vm::jit` 原生发射模块由 `#[cfg(all(target_arch = "x86_64", any(unix, windows)))]` 门控；在 `aarch64`（Apple Silicon / ARM Linux）、RISC-V 等平台上干净地运行 Tier 0 + Tier 1，零平台依赖报错。
- **硬性等价契约（`Tier0 == Tier1 == Tier2`）**：
  - 对任意合法或非法 Flurry comptime 程序，四种强制执行模式（`Tier0Only`、`Tier1Only`、`JitBaseline`、`JitOsr`）必须产出：
    1. 逐比特一致的最终 `TermId`（含精确 `NaN` 负载、`±0.0`、任意精度 `Integer`、精确 `DecimalFloat`、`BitVec`、名义/匿名聚合）；
    2. 逐项一致的 `DepGraph` 依赖边与 `StagedSynthDefs` 合成结果；
    3. 逐项一致的 `VmError` 种类、触发位置 `SourceRange` 及预算耗尽行为（相同 `max_steps` 与 `max_arena_bytes` 阈值下结果一致）；
    4. 完全等价的 `SuspendedVmFrame` 挂起序列与副作用次数（永不因 JIT 退回重放已完成副作用）。

---

### 6. 直连 `PerThread<'fcu>` 按需解析与自动 `DepGraph` 记账

`ComptimeVm` 直接借用 `pt: &mut PerThread<'fcu>` 与求值局部 `ComptimeArena`（来自 `02-fcu-and-concurrency.md`）：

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

**每类跨声明操作的零拷贝按需解析路径与自动 `DepGraph` 边**：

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
| 循环依赖检测 | `pt` 的单飞等待边图（见 `02-fcu-and-concurrency.md`） | — | 跨线程确定性循环诊断，绝不死锁 |

> **关键不变量**：`ComptimeVm` 从不绕过 `pt.ensure_*()` 直接偷读未完成的 `Fcu` 表。任何跨声明读取都经由 `PerThread<'fcu>` 单飞进入，因此：
> 1. 增量依赖图 `DepGraph` **自动 100% 完备**（不会遗漏任何 comptime 触发的隐藏依赖）；
> 2. 多线程下 `threads=1` 与 `threads=N` 观测到完全相同的冻结结果。

---

### 7. `SemanticPool` 跨线程纯 Comptime 记忆化（`Key::MemoizedCall`）

#### 7.1 记忆化键与存储结构

在 `SemanticPool`（`01-semantic-pool.md`）与 `Fcu::ComptimeMemoTable` 中引入统一纯调用记忆化项（严格遵守**边界驻留契约**：仅在查表/写表边界调用 `freeze_to_term`，调用体内部所有临时值仍留在 `ComptimeArena` 并在出口立即回收）：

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
1. `func` 声明为 `pure comptime fn`（非纯 `comptime fn` **绝不**走记忆化，遵循 `staging-and-freezing.md`："需要发生的调用不能因上次返回了相同值而跳过"）；
2. 全部实参均可经 `freeze_to_term` 冻结为规范 `TermId`（无 `SlotRef`、无 `Code`、无 `AbstractParam`、无未替换的自由 `MetaId`）；
3. `implicit_call_site.is_none()`（不依赖调用方行号/文件/Span）；
4. 执行期间 `allow_memoize` 保持 `true`（未触发 `EmitDiagnostic`、`BuildStruct`/`BuildNewtype`/`BuildEnum`、`PublishLocalDef`、`ImplicitQuery`）；
5. 返回值成功通过 `freeze_to_term` 冻结为闭 `TermId`，且求值无错误退出；
6. 目标敏感性自动追踪：若求值期间触及 `TypeLayout` 或 target-dependent `usize`/`isize` 转换，则 `target_tag = fcu.target_tag()`，否则 `target_tag = 0`（目标无关结果可跨目标复用）。

#### 7.3 自定义 `ComptimeEq` / `ComptimeHash` 类型的无痛兼容

原 `comptime_executor` crate 的存在理由之一是“不能盲目用 Rust 相等替代用户自定义的 `pure comptime trait ComptimeEq`/`ComptimeHash`”。在新架构中：
- **快速路径（>99.9% 调用）**：所有内置类型（`Type`、标量、`Integer`、`Float`、`BitVec`、`str`、`Symbol`、`Tuple`、`meta.List`、普通结构化名义类型）的 `ComptimeEq` 与 `SemanticPool` 的规范化 `TermId` 结构相等一致——直接 O(1) 命中 `Key::MemoizedCall { func, args, target_tag }`，**完全无需重入 VM**！
- **自定义等价慢路径（仅当某实参类型实现了非派生自定义 `ComptimeEq`）**：`TermId` 相等严格强于等价关系（自反性保证 `a ==_struct b => a ==_ComptimeEq b`），因此 `TermId` 命中**永远安全**；仅当 `TermId` 未命中且用户显式要求按自定义 `ComptimeEq` 合并缓存桶时，才在 `comptime_vm::memo` 内按 `ComptimeHash` 查二级桶并调用 `ComptimeVm` 比对 `ComptimeEq`（附带 `forming_key` 重入保护，彻底取代独立的 `comptime_executor` crate）。

#### 7.4 与 Allocator 运行时依赖范式的协同效应

在 Flurry 的标准容器（`Vec<T, .A, quote .allocator>`、`String`、`JsonDoc`）中，每个方法签名都调用：
- `std.mem.Id<allocator>`
- `std.mem.is_default_allocator(allocator)`
- `std.mem.DecideAllocErr(allocator)`

配合 `01-semantic-pool.md` 的 `Hole(u16)` 规范化：
- 对于默认分配器 `std.mem.DefaultAllocator.default`，全局全工程仅有唯一 `TermId`，`DecideAllocErr(default)` 在全进程全线程**只执行 1 次**，后续数万次调用全部在 **~15 ns 内 O(1) 命中 `MemoizedCall`**；
- 对于自定义局部 allocator，规范化 `Hole(0)` 对应 `Id<Hole(0)> != Id<DefaultAllocator.default>`，`DecideAllocErr(Hole(0))` 同样跨全工程所有不同调用点的自定义 allocator **只执行 1 次**，直接命中 `![AllocErr]`！
- 这单独一项就消灭了 `complex/flurry` 中超过 70% 的旧 `prepare_required_root` 调用！

---

### 8. 反射（`meta.*`）、类型合成（`Build*` / `PublishLocalDef`）与 CMTT（`quote` / `splice`）

#### 8.1 反射内建（`meta.*`）
- 所有 26 个 `ReflectUnary`、6 个 `ImplicitQuery`、7 个 `EnumStructure`、`TypeLayout`、`TypeId`、`TypeName`、`StructFieldType`、`VariantFieldType` 等操作全部直接调用 `pt.ensure_*()` 读取 `Fcu` 的冻结只读表：
  - `StructFieldTypes(T)` / `StructFieldNames(T)` → `pt.ensure_nominal_header(decl)`，按实参在 `ComptimeArena` 中构造临时 `List`（若需跨边界再冻结为 `TermId`，循环反射遍历 `meta.fields(T)` 同样对 `SemanticPool` 零污染！）；
  - `TypeLayout(size_of | align_of | stride_of | bit_width_of | field_offset_of, T)` → `pt.ensure_nominal_layout(decl)` 并直接以 64-bit `IMM_USIZE_SMALL` 返回，同时标记当前调用为 target-sensitive；
  - `DefinitionAttributes(T)` / `StructFieldAttributes(T)` / `EnumVariantAttributes(T)` → `pt.ensure_decl_attrs(decl)`；
  - `StructFieldSpans(T)` / `DeclarationSpan(T)` → 读取冷表 `Fcu.decl_spans[decl]`（仅在真正求值该反射操作时按需触页）。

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

---

## 四、Comptime 与 IR 相关 Crate 精确收编方案

基于对工作区 `Cargo.toml` 及全部依赖边的完整审计（`comptime_runtime` 被 9 个 crate 依赖；`comptime_executor` 仅被 `elaboration`/`luna` 依赖；`comptime_compiler` 仅被 `comptime_interpretor` 依赖；`comptime_interpretor` 被 `elaboration`/`luna`/`materialization` 依赖），最终收编蓝图如下：

| 现存 Crate | 最终命运 | 职责界定与迁移说明 |
|---|---|---|
| **`compiler/comptime_runtime`** | **保留（Keep, 纯叶节点）** | 保持为无任何 IR 依赖的精确编译期数值与数据内核：`Integer`（任意精度整数）、`DecimalValue`（精确十进制浮点）、`float16`（IEEE f16/bf16）、`bitvec::BitVec`、`MachineInteger`、`object::Object`、`Budget`。由 `semantic_pool`、`body_ir`、`comptime_vm`、`ptc`、`iir` 共同依赖。 |
| **`compiler/comptime_executor`** | **删除（Delete）** | 仅 274 行单线程 `HashMap<(QueryId, Vec<u64>), Vec<Entry>>` 缓存，与新 FCU 并发模型不兼容。其纯调用记忆化由 `SemanticPool` + `Fcu::ComptimeMemoTable`（`Key::MemoizedCall`）取代；自定义 `ComptimeEq`/`ComptimeHash` 的二级重入保护并入 `comptime_vm::memo`（约 80 行）。 |
| **`compiler/comptime_compiler`** | **合并并重写（Merge into `comptime_vm::bytecode`）** | 删除全部基于递归 `nir::Expr` 与重型堆枚举 `Op` 的编译代码（~6,000+ LOC）。在其位置，于 `comptime_vm::bytecode` 内实现扁平 `BodyIr → ComptimeBc`（`NSBC` 风格 32-bit 定宽寄存器字节码，零 `EVAL_EXPR_NODE` 回退）单函数降码器。 |
| **`compiler/comptime_interpretor`** | **重构替换为 `compiler/comptime_vm`（`ComptimeVm v2`）** | 删除 50+ 个围绕 `&nir::Package`、`CodeSession`、`SourceIndexes`、`DeclarationSnapshot`、`Arc<Mutex<Value>>` 与双套树/字节码重复实现的旧模块（~45,000+ LOC）。新 `compiler/comptime_vm` 只依赖 `comptime_runtime`、`semantic_pool`、`body_ir` 与 `fcu` 查询 trait（**零 LLVM 依赖**），模块划分：`value`（64-bit `ComptimeVal`）、`arena`（可回收 `ComptimeArena` + limb 池）、`slots`（无指针 `ComptimeSlots`）、`bytecode`（32-bit `ComptimeBc`）、`cont`（`SuspendedVmFrame`）、`jit`（W^X `CodeCache` + `x86_64` 宏汇编 + Baseline/Loop-OSR）、`memo`、`vm`（Tier 0/1/2 统一执行 + 反射 + `StagedSynthDefs` + CMTT）。 |
| **`compiler/nir`** | **拆分后删除 `nir::Package` / `nir::Expr`** | `Term` 迁至 `semantic_pool`（`01`），`Expr`/`Pattern`/`MatchPlan`/`SafetyContracts`/`BodyContracts` 迁至 `body_ir`（本文），目标数据/内建标签/效应与错误行元数据迁至轻量共享元数据模块；迁移收尾后 **`nir::program::Package` 100% 删除，零兼容壳残留**。 |

---

## 五、跨文档接口契约与校验不变量

### 1. 向其余三篇架构规格提供的精确接口

1. **依赖 `01-semantic-pool.md`**：
   - `TermId(u32)`（含 `TermId::NONE` 与 `0..64` 预驻留基础类型/常量）、`SymId(u32)`、`DeclId(u32)`、`SliceId`、`RuntimeEnvId(u32)`（`0 = EMPTY`）、`TypeRef { core, env }`；
   - 新增 `SemanticPool` 键：`Key::MemoizedCall { func: DeclId, args: SliceId, target_tag: u16, flags: u16 }`（或由 `Fcu::ComptimeMemoTable` 以 `TermId`/`SliceId` 为键实现无锁分片表）。
2. **依赖 `02-fcu-and-concurrency.md`**：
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
3. **提供给 `04-downstream-no-package.md`**：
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
