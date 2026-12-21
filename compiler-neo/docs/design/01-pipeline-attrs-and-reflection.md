# Design Spec 01 — `luna_pipeline`、`library/attrs` 扩展、Typed Pass DAG、水合图高阶 IR 与双向后端反射

> **状态**：Wave 1 工程详细规格（面向 Proposal 0013 §三–§四、§七–§九，支撑 **M1** 落地与 **M2–M5** 演进）
> **语义依据**：[Proposal 0013](../../../docs/proposal/0013-pipeline-projection-and-native-compilation-stack.md)、[Proposal 0002](../../../docs/proposal/0002-meta-runtime-invoke-and-layered-execution.md)、[Proposal 0004](../../../docs/proposal/0004-zero-tls-effect-abi-and-osdc-unwinding.md)、[Pipeline Projection 规范](../../../docs/pipeline-projection/index.md)、[官方属性键规范](../../../docs/comptime/official-attribute-keys.md)、`AGENTS.md` §1/§5/§6
> **并行关联规格**：
> - `02-flow-ir-egraph-and-cursor.md`（`luna_flow_ir` 与 `luna_egraph`）
> - `03-mach-ir-tpde-and-targets.md`（`luna_mach_ir`、`target_x86_64`、`target_wasm` 与 `backend_llvm` 对拍预言机）
> - `04-hydrate-linker-and-flurry-rt.md`（`luna_hydrate` 三路径水合链接器、4 KiB `mmap` 二进制 `CguProduct` 与 `flurry_rt`）

---

## 1. 定位、一期硬指标映射与架构边界

`luna_pipeline` 是 `compiler-neo` 在语义锚点 `IirUnit` 之后的**统一编排中枢**，位于 Layer 3A，对具体中端算法、机器指令集、ELF 落盘细节及 LLVM 句柄保持**完全零感知**。它将原散落在 `luna_iir/src/cgu.fl`、`luna_iir/src/pipeline.fl` 与 `luna_driver/src/pipeline_session.fl` 中的临时逻辑，收敛为五个正交子系统：

1. **原子 CGU 分化与多域路由**：彻底淘汰为 LLVM 妥协的 256-decl 分桶，每个函数、静态数据、分发/反射表或合成桩均由确定性 `CguAtomKey` 唯一标识，天然支持跨目标共享 helper 自动多域分化与 DAG 内 `1 -> N` 分叉。
2. **属性驱动的管线路由与叠加挂载**：在 `library/attrs` 注册完整官方键族（`^attrs.compilation.project`、`^attrs.pipeline.*`、`^attrs.codegen.max_frame`），实现 `package -> module -> item` 确定性合并与 `augment_hash` 精准失效。
3. **强类型 Typed Pass DAG 与内容寻址缓存**：以零大小幻影阶段令牌静态隔离 `Iir -> Flow -> Mach -> Product` 阶段边界，单 CGU 无锁全核并行执行，兼容 Tier 0 / Tier 1 (WASM 沙箱) / Tier 2 (授权宿主子进程) 第三方扩展。
4. **脱水制品 `CguProduct` 与水合图高阶 IR（`HydrationGraph`）**：统一描述五大水合原语（`Merge` / `Embed` / `Sidecar` / `ExtractMeta` / `Bridge`）及单/多文件 `HydrationManifest`，头部/载荷/调试三段物理隔离以直接支撑 `--hydrate-mem-budget` 有界内存流式水合。
5. **前端双向单飞后端反射与单调上界契约（`CertifiedBound`）**：通过 `ensure_cgu_facts` 复用 `Fcu.WaitGraph` 实现无环精确栈帧/闭包反射（含 `flurry_rt`、OSDC 截断与 `Drop`-on-`S0`），锁定不可逆上界并消除 `luna check` 与 `luna build` 双轨漂移。

### 与 Proposal 0013 一期五项硬指标的对应关系

| 一期硬指标 | `luna_pipeline` 承担的结构保障 |
|---|---|
| **1. `debug` 编译速度 $\ge 20\times$ vs `LLVM -O0`** | 原子 CGU 消除 256-decl 打包串行化；`Profile.debug` 路由直达 `TPDE` 单遍直出，单函数修改仅失效 1 个 `CguAtomKey` 并触发局部热补丁水合。 |
| **2. `max-opt` 平均 $\ge +5\%$ / 极限 $\ge +20\%$ vs `LLVM -O3`** | 通过 `^attrs.pipeline.{with_rules, with_pass, schedule, profile, joint_ra_sched, multiversion}` 声明式挂载领域规则包、Cursor 调度、有界 `Unison` 与多版本化，驱动 `FlowIR`/`MachIR` 极致路径。 |
| **3. 有界内存流式水合（`--hydrate-mem-budget`）** | `CguProduct` 严格分离紧凑 Header（符号/节区尺寸/内容哈希/BB 摘要/契约）、Code/Data Payload 与 Debug Stream，水合图在 Phase A 零载荷完成规划，保证 `in-memory == streaming` 100% 比特一致。 |
| **4. 零外部后端依赖（零 `libLLVM`/`cc`/`ld`/`crt`/`compiler-rt`）** | `luna_pipeline` 零 LLVM 依赖；`flurry_rt` 原语以 `EntryRole.rt_primitive` 一等原子进入集合；`backend_llvm` 降格为普通叶子管线，内部吸收历史 256-decl 打包直至退役。 |
| **5. 完整语言契约（HO-DOSL、OSDC、1M 协程、三方对拍）** | `ensure_cgu_facts` 精确对齐 Proposal 0004 截断与 `Drop`-on-`S0`；`CertifiedBound` 作为水合硬门禁；同一 `CguAtomKey` 集合可并行扇出 `host.native` 与 `llvm.oracle` 执行自动对拍。 |

---

## 2. 包拓扑、`package.fl` DAG 与 `luna_iir` / `backend_llvm` 重构边界

### 2.1 `compiler-neo` 扩展无环包拓扑（Layer 3–4）

```text
Layer 0:  luna_base
Layer 1:  luna_lex -> luna_syntax -> luna_fmt / luna_resolve -> luna_hir
Layer 2:  luna_pool -> luna_body_ir -> luna_fcu -> luna_resolution -> luna_comptime -> luna_elab
Layer 3A: luna_verify -> luna_iir -> luna_pipeline      <-- 本文核心（零目标/零 LLVM 依赖）
Layer 3B: luna_flow_ir -> luna_egraph                   <-- Spec 02（唯一中端 + 内嵌 E-Graph）
          luna_mach_ir                                  <-- Spec 03（依赖 luna_pipeline, luna_flow_ir）
          luna_hydrate                                  <-- Spec 04（依赖 luna_pipeline, luna_mach_ir）
Layer 3C: flurry_rt                                     <-- Spec 04（纯 Flurry 原子 CGU 运行时）
          target_x86_64 (`luna_target_x86_64`)          <-- Spec 03（依赖 luna_pipeline, luna_flow_ir, luna_mach_ir）
          target_wasm (`luna_target_wasm`)              <-- Spec 03（依赖 luna_pipeline, luna_flow_ir）
          backend_llvm (`luna_backend_llvm`)            <-- 过渡预言机（依赖 luna_iir, luna_pipeline, luna_flow_ir, llvm_kit）
Layer 4:  luna_driver -> luna
```

> **无环铁律**：`luna_pipeline` 处于 Layer 3A，**绝不依赖** `luna_flow_ir`、`luna_egraph`、`luna_mach_ir`、`luna_hydrate`、`target_*` 或 `luna_backend_llvm`。所有具体 Pass、目标发射器与水合器均作为上层包向 `luna_pipeline` 暴露的泛型/trait 契约注册。

### 2.2 `compiler-neo/pipeline/package.fl` 与模块布局

```flurry
{-
    `luna_pipeline`: Atomic CGU differentiation (`CguAtomKey`), attribute-driven pipeline
    routing & augmentation (`^attrs.pipeline.*` / `^attrs.compilation.project`), strongly-typed
    Pass DAG scheduler with content-addressed caching, Tier 0/1/2 plugin bridge, `CguProduct`
    & `HydrationGraph` high-level IR, and bidirectional single-flight backend reflection with
    monotonic `CertifiedBound` enforcement. Zero LLVM or target-ISA dependencies.
-}
pub const PACKAGE = {
    namespace: "lang.flurry.compiler",
    name: "luna_pipeline",
    version: "0.1.0",
    entry: "src/lib.fl",
    description: "Atomic CGU planning, attribute routing/augmentation, typed Pass DAG, "
        ++ "HydrationGraph IR, and single-flight backend reflection",
    dependencies: {
        std: { namespace: "lang.flurry" },
        luna_base: { path: "../base" },
        luna_pool: { path: "../pool" },
        luna_body_ir: { path: "../body_ir" },
        luna_fcu: { path: "../fcu" },
        luna_iir: { path: "../iir" },
        crypto_hash: { path: "../../packages/crypto_hash" },
        target_kit: { path: "../../packages/target_kit" },
        soa_kit: { path: "../../packages/soa_kit" },
        index_vec: { path: "../../packages/index_vec" },
        graph_kit: { path: "../../packages/graph_kit" },
        parallel_kit: { path: "../../packages/parallel_kit" },
        ordered_map: { path: "../../packages/ordered_map" },
        bitset: { path: "../../packages/bitset" },
    },
}
```

模块文件组织（严守 `flurry-api-design` §2.6，`lib.fl` 只写显式 `pub use`，禁止 `pub use m.*;`）：

```text
compiler-neo/pipeline/
├── package.fl
├── README.md
└── src/
    ├── lib.fl              -- 显式 pub use 聚合导出（零实现内核）
    ├── errors.fl           -- PipelineErr / ComplianceErr / ReflectErr / HydrateGraphErr + DiagCode + HandleError 适配器
    ├── ids.fl              -- discrete_tag 零 Niche 句柄（DomainId / CguAtomId / PassId / HydrateNodeId / HydrateGroupId / RulePkgId / DialectId）
    ├── atom.fl             -- AtomKind / EntryRole / CguAtomKey / CguAtom / AtomicCguSet + 4 条依赖传播路径
    ├── attrs_plan.fl       -- AugmentPlan / Merge 引擎 / augment_hash 规范计算 / 互斥与范围校验
    ├── target_spec.fl      -- TargetLayoutSpec / IsaFeatureMask / 内置域注册表（host.native / wasm.plugin / llvm.oracle）
    ├── compliance.fl       -- ComplianceGate（各域 Pass DAG 固定第 1 跳合规检查与逻辑布局物化）
    ├── stage_dag.fl        -- 幻影阶段令牌 / PassAnchor / PipelinePass / PassOutput(1->N) / Typed Pass DAG 调度器
    ├── cache.fl            -- PassCacheKey / ContentAddressedStore 契约 / Early Cutoff
    ├── plugin_bridge.fl    -- Tier 0 / Tier 1 (WASM 沙箱) / Tier 2 (授权 Host 进程) 跨边界快照协议
    ├── product.fl          -- CguProduct / ProductPayload / HydrationContract / ExportedSymbol / ImportedRef
    ├── hydration_ir.fl     -- HydrationGraph DOD SoA IR / 5 大原语 / DAG 校验 / HydrationManifest
    ├── reflection.fl       -- ensure_cgu_facts / CguMetricCert / FactFlightGuard(Linear) / OSDC 截断栈界 / CertifiedBound 门禁
    ├── display.fl          -- 强制 Lisp S-expression Display 适配器（CguAtomDisplay / PassDagDisplay / CguProductDisplay / HydrationGraphDisplay）
    └── tests.fl            -- 行为、契约、拒绝例、环检测、确定性与 S-expression 往返测试
```

### 2.3 `luna_iir` 与 `luna_backend_llvm` 精确重构边界（M1）

| 现有文件 | 当前职责（历史债务） | M1 重构后的精确边界 |
|---|---|---|
| `compiler-neo/iir/src/cgu.fl` | `CguPlan.build` 按 `(pkg, module, decl_idx / 256)` 聚合成 `CguUnit` 并追加 `.continuation_runtime` 空壳组 | 升级为 `AtomicCguPlan`：仅按确定性偏序对 `IirUnit` 排序、按 `PhysicalCodegenKey` 去重，输出 **1-unit = 1-atom** 的扁平序列 `Vec<IirUnit<>>` + `has_capturing_continuations: bool` 标志；**彻底删除 `decl_idx / 256` 分桶算法与 `CguKind` 中的 `shard: u16`**。保留短期过渡别名 `LegacyCguUnit` 仅在 M1 切线提交内部迁移完毕即删除。 |
| `compiler-neo/iir/src/pipeline.fl` | 定义 `CguKind`、`CguUnit`、`CodegenBackend` 与 `run_iir_opt_passes` | 保留 `IirVerifyErr`、`VerificationSite`、`CodegenDecl`/`CodegenMethod`/`CodegenIntrinsic`/`CodegenOptionCase`/`CodegenInfo`（只读冻结前端元数据快照）；`CodegenBackend` 标注过渡注释，M1 起由 `luna_pipeline.PipelinePass` 与 `luna_pipeline.Hydrator` 承担正式编排；`run_iir_opt_passes` 保持 M1 绿灯，M2 整体迁移进 `luna_flow_ir`。 |
| `compiler-neo/backend_llvm/src/legacy_bucket.fl`（新增） | 不存在（依赖 `luna_iir` 提前分桶） | **吸纳历史 256-decl 分桶**：作为 `llvm.oracle` 域内的 `Merge` 水合适配器，接收一批原子 `CguProduct`（或 M1 过渡期的原子 `IirUnit` 引用）后，仅在 `backend_llvm` 内部按 `(pkg, module, decl_idx / 256)` 打包成 LLVM Module 以摊薄 LLVM-C 构造与 PassManager 税，并内部按需发射 `cont_rt`。中前端与 `luna_pipeline` 对 256 分桶零感知。 |
| `compiler-neo/driver/src/codegen.fl` & `pipeline_session.fl` | 直接调用 `CguPlan.build` 与仅支持单回调 `pipeline_attributes` | 升级为消费 `luna_elab.ResolvedPipelineAttrs`（含主路由与叠加计划），驱动 `luna_pipeline.AtomicCguSet` 分化 → `PassDagScheduler` → `HydrationGraph` 执行；单函数修改仅触发对应单个 `CguAtomKey` 重编。 |

---

## 3. 核心 DOD 数据模型、零 Niche 句柄与错误体系

### 3.1 零 Niche `discrete_tag` 句柄家族（`luna_pipeline.ids`）

全部句柄严格遵守 `flurry-dod-programming` 支柱 1：保留最高位未编码作为 `?Id` 的零开销 niche，**绝不导出 `-1` 或 `u32.MAX` 哨兵常量**，并在单元测试中断言 `Type.size_of(?Id) == Type.size_of(Id)`。

```flurry
use builtin.fmt.{ByteWriter, Debug}
use std.hash.{Hash, Hasher}
use std.prelude.*;
use std.sync.{Send, Sync}

-- 2B 零 Niche 域标识（0..=7 预留给系统内置域，高 1 位保留作 ?DomainId niche）
^attrs.layout.base_type(u16)
^attrs.layout.width(16)
^attrs.layout.discrete_tag
pub enum DomainId {
    host_native = 0,
    wasm_plugin = 1,
    llvm_oracle = 2,
    reserved: (3..8) as slot,
    user: (8..0x8000) as index,
}

-- 4B 紧凑原子 CGU 句柄（完整 32 位域 + 类型化 `.invalid` 哨兵）
^attrs.layout.base_type(u32)
^attrs.layout.width(32)
^attrs.layout.discrete_tag
pub enum CguAtomId {
    invalid: 0xFFFF_FFFF,
    at: 0..0xFFFF_FFFF,
}

-- 4B 紧凑 Pass 节点句柄
^attrs.layout.base_type(u32)
^attrs.layout.width(32)
^attrs.layout.discrete_tag
pub enum PassId {
    invalid: 0xFFFF_FFFF,
    at: 0..0xFFFF_FFFF,
}

-- 4B 紧凑水合图节点句柄
^attrs.layout.base_type(u32)
^attrs.layout.width(32)
^attrs.layout.discrete_tag
pub enum HydrateNodeId {
    invalid: 0xFFFF_FFFF,
    at: 0..0xFFFF_FFFF,
}

-- 2B 紧凑水合分组句柄（0 = 默认宿主主组 .primary，0xFFFF = .invalid）
^attrs.layout.base_type(u16)
^attrs.layout.width(16)
^attrs.layout.discrete_tag
pub enum HydrateGroupId {
    primary: 0,
    at: 1..0xFFFF,
    invalid: 0xFFFF,
}

-- 4B 紧凑规则包句柄
^attrs.layout.base_type(u32)
^attrs.layout.width(32)
^attrs.layout.discrete_tag
pub enum RulePkgId {
    invalid: 0xFFFF_FFFF,
    at: 0..0xFFFF_FFFF,
}

-- 2B 紧凑第三方方言标识（0 = 核心 FlowIR 方言，1..0xFFFF = 注册第三方方言，0xFFFF = .invalid）
^attrs.layout.base_type(u16)
^attrs.layout.width(16)
^attrs.layout.discrete_tag
pub enum DialectId {
    core: 0,
    at: 1..0xFFFF,
    invalid: 0xFFFF,
}

impl DomainId {
    pub const HOST_NATIVE: Self = Self.host_native;
    pub const WASM_PLUGIN: Self = Self.wasm_plugin;
    pub const LLVM_ORACLE: Self = Self.llvm_oracle;
    pub const FIRST_USER_DOMAIN: u16 = 8u16;

    pub pure fn new(raw: u16) -> ?Self = Self.try_from(raw);

    pub pure fn from_index(i: usize) -> ?Self {
        return null while i > u16.MAX.as(usize);
        Self.try_from(i.as(u16))
    }

    pub pure fn raw_u16(self) -> u16 = self'bitvec.as(u16);

    pub pure fn index(self) -> usize = self'bitvec.as(usize);
}
```

> 每个句柄类型均同步实现 `Clone`、`Copy`、`Eq`、`Ord`、`Hash`、`Debug` 以及（按 DR-0021）`unsafe impl Send`、`unsafe impl Sync`，并统一提供 `new(raw)`、`from_index(i)`、`raw_u16()`/`raw_u32()`、`index()`（风格与 `compiler-neo/base/src/ids.fl` 完全一致）。

### 3.2 领域错误枚举与诊断码规划（`luna_pipeline.errors`）

严格遵循 `AGENTS.md` §5：错误枚举名 `PascalCaseErr`，错误变体 `PascalCase`；普通枚举变体 `snake_case`。新诊断码统一分配在 `E8300..E8399`（紧接 `luna_iir` `E8100..E8112` 与 `codegen` `E8200`）：

```flurry
use luna_base.{DiagCode, diag_codes}
use std.prelude.*;

pub enum PipelineErr {
    UnknownDomain,
    ConflictingRoute,
    InvalidPassAnchor,
    InvalidProfileMode,
    InvalidJointRaMode,
    InvalidSectionName,
    InvalidSectionAlign,
    RelaxedFrameBound,
    CyclicPassDag,
    DuplicatePassNode,
    PassExecutionFailed,
    PluginSandboxTrap,
    PluginFuelExhausted,
    PluginMemoryExceeded,
    PluginTierUnauthorized,
    InterfaceHashMutated,
}

derive Clone, Copy, Eq, Debug for PipelineErr;

pub enum ComplianceErr {
    UnsupportedIntrinsic,
    ForbiddenHostOperation,
    HostLayoutLeaked,
    UnsupportedTargetFeature,
    CrossFeatureInlineForbidden,
    UnsupportedPointerWidth,
    UnsupportedAddressSpace,
}

derive Clone, Copy, Eq, Debug for ComplianceErr;

pub enum ReflectErr {
    CyclicReflection,
    MissingTargetAtom,
    UnboundedRecursion,
    UnboundedDynamicCall,
    UnboundedExternCall,
    BoundExceeded,
    BackendFactsUnavailable,
}

derive Clone, Copy, Eq, Debug for ReflectErr;

pub enum HydrateGraphErr {
    CyclicHydrationGraph,
    DanglingImportSymbol,
    DuplicateExportSymbol,
    InterfaceContractMismatch,
    CertifiedBoundViolated,
    LayoutContractMismatch,
    TargetFeatureGateFailed,
    DomainFormatMismatch,
    EmptyEmitManifest,
    AtomicPublishFailed,
}

derive Clone, Copy, Eq, Debug for HydrateGraphErr;
```

| 诊断码段 | 对应错误与触发场景 |
|---|---|
| `E8301`–`E8309` | 属性路由与叠加校验：`E8301` 互斥路由冲突、`E8302` 未知/非法 `PassAnchor`、`E8303` 非法 `profile`/`joint_ra_sched`、`E8304` 非法节区名、`E8305` `align_section` 非 2 的幂或超 `2^29`、`E8306` 子声明试图放宽父模块 `max_frame`、`E8307` `multiversion` 含未知/跨架构 ISA 特性、`E8308` 重复互斥属性、`E8309` 目标不支持的属性附着实体 |
| `E8310`–`E8319` | `ComplianceGate` 目标合规门禁：`E8310` 未知/禁止 intrinsic、`E8311` 禁用宿主操作（如 Wasm 沙箱中的宿主 syscall）、`E8312` 前端泄露已固化 Host 布局偏移、`E8313` 目标特性白名单拒绝、`E8314` `inline_always` 与额外 `target_feature` 冲突（DR-0017） |
| `E8320`–`E8329` | Pass DAG 与插件沙箱：`E8320` Pass DAG 存在环、`E8321` 插件企图改写 `interface_hash`、`E8322` Tier-1 WASM 燃料/内存超限或 trap、`E8323` 未授权 Tier-2 外部进程调用、`E8324` `verified` 函数缺少 `ProofCert` |
| `E8330`–`E8339` | 双向反射与 `CertifiedBound`：`E9001`（复用 `WaitGraph`）反射因果环、`E8331` `max_frame`/`require_bounded_stack_bytes` 超出物理帧预算、`E8332` 后续 Pass 或水合优化突破已签发 `CertifiedBound`、`E8333` 目标调用闭包包含递归/无界动态调用/无标注 extern C |
| `E8340`–`E8349` | 水合图校验与交付门禁：`E8340` 水合图成环、`E8341` 悬空 `ImportedRef`、`E8342` `HydrationContract` 校验失败、`E8343` 流式/全内存确定性校验偏差（调试自检模式） |

### 3.3 `CguAtomKey`、`AtomKind`、`EntryRole` 与 `AugmentPlan`（`luna_pipeline.{atom,attrs_plan}`）

```flurry
use ids.{CguAtomId, DomainId, HydrateGroupId, RulePkgId}
use luna_base.{Blake3Hasher, DeclId, Digest128, Digest256, ModuleId, PackageId, SymId}
use luna_iir.keys.PhysicalCodegenKey;
use std.mem.{AllocErr, Allocator, DecideAllocErr, DefaultAllocator, deliver_alloc}
use std.prelude.*;
use std.sync.{Send, Sync}

pub enum AtomKind {
    fn_unit,          -- 单态化函数 / 入口 / DropGlue / 闭包 Thunk / flurry_rt 原语
    data_unit,        -- immutable static (.rodata) / static var / 常量表 / 二期设备全局
    table_unit,       -- dyn Trait VTable / OptionCase witness / 反射与 OSDC 帧表
    synthetic_unit,   -- 极简 _start / CPUID 多版本分发壳 / DAG 1->N 分叉子原子 / 水合桥接桩
}

derive Clone, Copy, Eq, Ord, Hash, Debug for AtomKind;

pub enum EntryRole {
    normal_fn,
    domain_entry(SymId),
    domain_helper,
    rt_primitive,
    data_blob,
    split_child(u32),
}

derive Clone, Copy, Eq, Ord, Hash, Debug for EntryRole;

-- 全局唯一、确定性可比较可哈希的原子 CGU 身份键
pub struct CguAtomKey {
    pub domain: DomainId,
    pub role: EntryRole,
    pub kind: AtomKind,
    pub augment_hash: Digest128,
    pub physical: PhysicalCodegenKey,
}

derive Clone, Copy, Eq, Hash, Debug for CguAtomKey;

-- 按 DR-0021，`Send`/`Sync` 为 `unsafe trait`，纯 POD 原子键显式 `unsafe impl`
unsafe impl Send for CguAtomKey {}
unsafe impl Sync for CguAtomKey {}

impl Ord for CguAtomKey {
    fn cmp(*self, other: *Self) -> Order {
        when {
            self.domain.* != other.domain.* => self.domain.*.cmp(other.domain),
            self.kind.* != other.kind.* => self.kind.*.cmp(other.kind),
            self.role.* != other.role.* => self.role.*.cmp(other.role),
            self.physical.decl.* != other.physical.decl.* =>
                self.physical.decl.*.cmp(other.physical.decl),
            self.physical.erased_abi_args.* != other.physical.erased_abi_args.* =>
                self.physical.erased_abi_args.*.cmp(other.physical.erased_abi_args),
            self.physical.env_abi_kind.* != other.physical.env_abi_kind.* =>
                self.physical.env_abi_kind.*.cmp(other.physical.env_abi_kind),
            self.physical.dispatch_hash.* != other.physical.dispatch_hash.* =>
                self.physical.dispatch_hash.*.cmp(other.physical.dispatch_hash),
            else => self.augment_hash.*.cmp(other.augment_hash),
        }
    }
}

pub enum OptProfile {
    debug,            -- TPDE 单遍直出（目标 >= 20x vs LLVM -O0）
    o1,               -- FlowIR + aegraph + 快速 MachIR
    release_safe,     -- 保留溢出/边界安全检查的优化档
    max_opt,          -- 全链路极致路径（egglog/Slotted/Statewalk + SPL-PCSP + 三档 RA + IPRA + Ext-TSP）
    release_small,    -- 代码体积优先（抑制膨胀内联、强化 ICF）
}

derive Clone, Copy, Eq, Ord, Hash, Debug for OptProfile;

pub enum JointRaSchedMode {
    auto_select,      -- 默认：SPL DP -> 小热点内核自动触发有界 Unison -> SSA 弦图兜底
    spl_dp,           -- 优先 SPL 文法分解 DP
    bounded_unison,   -- 显式启用有界 Unison 联合求解（带超时预算回退）
    ssa_chordal,      -- 直接走近线性 SSA 弦图解耦分配
}

derive Clone, Copy, Eq, Ord, Hash, Debug for JointRaSchedMode;

pub enum PassAnchor {
    after_iir,
    before_inline,
    after_inline,
    before_egraph,
    after_egraph,
    before_isel,
    post_ra,
    before_emit,
}

derive Clone, Copy, Eq, Ord, Hash, Debug for PassAnchor;

pub struct RuleBinding {
    pub rule_pkg: RulePkgId,
    pub package_digest: Digest256,
    pub priority: u16,
}

derive Clone, Copy, Eq, Hash, Debug for RuleBinding;

pub struct AnchoredPass {
    pub anchor: PassAnchor,
    pub pass_decl: DeclId,
    pub pass_digest: Digest256,
    pub order_index: u32,
}

derive Clone, Copy, Eq, Hash, Debug for AnchoredPass;

pub struct ScheduleBinding {
    pub cursor_decl: DeclId,
    pub cursor_digest: Digest256,
    pub order_index: u32,
}

derive Clone, Copy, Eq, Hash, Debug for ScheduleBinding;

-- 单个原子 CGU 合并后的完整管线叠加计划（支持自定义分配器）
pub struct AugmentPlan
where
    .A: Type = DefaultAllocator,
    requires A :- Allocator,
    quote .allocator: lift *A = DefaultAllocator.default,
{
    pub profile: ?OptProfile = null,
    pub joint_ra_sched: ?JointRaSchedMode = null,
    pub hydrate_group: HydrateGroupId = .primary,
    pub section: ?SymId = null,
    pub align_section: ?u32 = null,
    pub max_frame_bytes: ?u32 = null,
    pub rules: Vec<RuleBinding, .A = A, .allocator = allocator>,
    pub passes: Vec<AnchoredPass, .A = A, .allocator = allocator>,
    pub schedules: Vec<ScheduleBinding, .A = A, .allocator = allocator>,
    pub multiversion: Vec<SymId, .A = A, .allocator = allocator>,
}
```

### 3.4 `TargetLayoutSpec` 与 `ComplianceGate`（`luna_pipeline.{target_spec,compliance}`）

前端与 `IirUnit` 严格保留逻辑 `TermId.ty_usize`/`ty_isize` 与逻辑字段索引 `ptr_field(idx)`，绝不提前固化 Host 偏移。每个 `DomainId` 持有不可变 `TargetLayoutSpec`，由各域 Pass DAG 第一跳 `ComplianceGate` 校验并按目标规格物化布局：

```flurry
use errors.ComplianceErr;
use ids.DomainId;
use luna_base.{Blake3Hasher, Digest128, SymId, TargetSpec}
use luna_iir.{IirInstId, IirUnit, RawIirOp}
use luna_pool.{SemanticPool, TermId}
use std.prelude.*;

^attrs.packed.bit
pub struct IsaFeatureMask {
    pub sse2: bool,
    pub ssse3: bool,
    pub sse4_2: bool,
    pub pclmul: bool,
    pub popcnt: bool,
    pub lzcnt: bool,
    pub tzcnt: bool,
    pub bmi1: bool,
    pub bmi2: bool,
    pub avx2: bool,
    pub fma: bool,
    pub avx512f: bool,
    pub avx512bw: bool,
    pub avx512vl: bool,
    pub wasm_simd128: bool,
    pub wasm_bulk_mem: bool,
    pub _reserved: u48,
}

impl Clone for IsaFeatureMask {
    fn clone(*self) -> Self = self.*;
}

impl Copy for IsaFeatureMask {}

impl Eq for IsaFeatureMask {
    fn eq(*self, other: *Self) -> bool = self.*'bitvec.as(u64) == other.*'bitvec.as(u64);
}

^attrs.packed.bit
pub struct DomainCapabilities {
    pub allows_host_syscall: bool,
    pub allows_osdc_stack_switch: bool,
    pub allows_c_ffi_import: bool,
    pub allows_inline_asm: bool,
    pub requires_structured_cf: bool,     -- wasm.plugin / 二期 SPIR-V/WGSL 为 true
    pub allows_unaligned_access: bool,
    pub _reserved: u10,
}

impl Clone for DomainCapabilities {
    fn clone(*self) -> Self = self.*;
}

impl Copy for DomainCapabilities {}

pub struct TargetLayoutSpec {
    pub domain: DomainId,
    pub name: SymId,
    pub target: TargetSpec,               -- arch / os / env / object_format / endian / pointer_bits
    pub baseline_features: IsaFeatureMask,
    pub max_allowed_features: IsaFeatureMask,
    pub capabilities: DomainCapabilities,
    pub stack_align_bytes: u16,           -- x86_64 SysV = 16; wasm32 = 16
    pub red_zone_bytes: u16,              -- Linux x86_64 叶子函数可启用 128；OSDC/信号敏感帧置 0
    pub guard_page_bytes: u32,            -- 4096u32，供 stack_probe 判定大帧探针
    pub default_addr_space: u16,          -- 0 = 平坦默认地址空间（二期 GPU 区分 global/shared/local）
    pub max_frame_hard_cap: ?u32,         -- 宿主为 null，二期 eBPF 为 512u32
    pub spec_digest: Digest128,
}

derive Clone, Copy, Eq, Debug for TargetLayoutSpec;

pub struct ComplianceReport {
    pub checked_ops: u32,
    pub checked_callees: u32,
    pub required_features: IsaFeatureMask,
    pub uses_osdc_switch: bool,
    pub layout_materialized: bool,
}

derive Clone, Copy, Eq, Debug for ComplianceReport;

-- 各域 Pass DAG 固定第 1 跳：验证闭包无禁用宿主操作、未知 intrinsic 或泄露 Host 布局
pub fn run_compliance_gate(
    unit: *IirUnit<>,
    pool: *SemanticPool<>,
    spec: *TargetLayoutSpec,
    declared_features: IsaFeatureMask,
) -> !ComplianceErr ComplianceReport
{
    -- 1. 目标特性白名单与 DR-0017 检查：declared_features 必须属于 spec.max_allowed_features
    let req_bits = declared_features'bitvec.as(u64);
    let max_bits = spec.max_allowed_features.*'bitvec.as(u64);
    return error ComplianceErr.UnsupportedTargetFeature while (req_bits'bitvec and (not max_bits'bitvec)).as(u64) != 0u64;

    -- 2. 扫描全量 IirInst：检查 intrinsic 族合法性、OSDC 能力与非法宿主系统调用
    let ops = unit.ops_slice();
    var uses_osdc = unit.behavior.*.has_capturing_effect;
    for i in 0usize..ops.len() {
        let op = ops[i].*;
        if op == RawIirOp.effect_handle or op == RawIirOp.effect_resume {
            uses_osdc = true;
            return error ComplianceErr.ForbiddenHostOperation while not spec.capabilities.*.allows_osdc_stack_switch;
        }
        if op == RawIirOp.intrinsic_op {
            let id = IirInstId.new(i.as(u32)).unwrap();
            check_intrinsic_allowed(unit, id, spec)!;
        }
    }

    -- 3. 校验无未物化的 Host-only 布局泄露：所有指针偏移须通过逻辑 ptr_field / ptr_elem
    --    在进入 FlowIR 时按 spec.target.pointer_bits 与自然对齐物化
    ComplianceReport {
        checked_ops: ops.len().as(u32),
        checked_callees: unit.callees.len().as(u32),
        required_features: declared_features,
        uses_osdc_switch: uses_osdc,
        layout_materialized: true,
    }
}
```

### 3.5 四条原子依赖传播路径算法

`AtomicCguSet.differentiate(...)` 在单态化队列收敛之后、Pass DAG 启动之前执行，确定性产出所有待编译原子：

1. **显式声明投影（Explicit Projection Roots）**：所有携带主路由属性 `^attrs.compilation.project(protocol)`（或其领域包装如 `^wasm.export`）的 `fn`、`static` 与 `mod` 下的子声明，确立 `(DomainId, EntryRole.domain_entry(export_name))` 根原子；未标注声明默认归属 `DomainId.HOST_NATIVE`（`EntryRole.normal_fn` / `data_blob`）。
2. **依赖闭包自动多域分化（Closure Domain Propagation）**：从每个根原子沿 `IirUnit.callees` 与 `IirUnit.statics` 执行确定性工作表 BFS：
   - 若被调方/被引用 `static` 未显式固定域，则自动继承调用者的 `DomainId`（角色为 `EntryRole.domain_helper` 或 `EntryRole.data_blob`）；
   - 若同一无属性 helper 同时被 `HOST_NATIVE` 与 `WASM_PLUGIN` 调用，则自然分化为两枚独立的 `CguAtomKey`（`domain` 不同），各自走独立的 `ComplianceGate`、Pass DAG 与缓存槽，零串扰。
   - 若调用方试图直接按普通函数调用一个固定在不同域的 `domain_entry`（非通过桥接协议），在 `ComplianceGate` 报 `E8311` 拦截。
3. **非函数实体与 `flurry_rt` 原子化**：
   - 每个可达 `static` / `static var` / 常量表产出 `AtomKind.data_unit`（同样继承其所在 `mod` 与自身贴附的 `^attrs.pipeline.{section, align_section, hydrate_group}`）；
   - `CodegenInfo` 中的每个 `dyn Trait` VTable、`OptionCase` witness 与 OSDC 帧表产出 `AtomKind.table_unit`；
   - 按需引用的 `flurry_rt` 原语（如 `u128` 除法、`memcpy`、`_start`、`stack_probe`、OSDC `flurry_ctx_switch`）以 `EntryRole.rt_primitive` 加入对应目标域的原子集合，使其天然参与后续内联、IPRA 与 `bounded_stack_bytes` 反射。
4. **DAG 内 `1 -> N` 分叉（In-DAG Forking）**：
   - 当某个 Pass（例如 `MultiversionSplitPass` 消费 `AugmentPlan.multiversion = [.avx512, .avx2, .scalar]`）返回 `PassOutput.forked(children)` 时，调度器为每个子变体构造 `EntryRole.split_child(idx)` 原子（以及 1 个 `AtomKind.synthetic_unit` CPUID 分发壳），重算各自 `CguAtomKey` 并重新投递至对应下游阶段（如 `before_isel`）并行编译。

---

## 4. 官方属性扩展与确定性合并语义（`docs/comptime/official-attribute-keys.md` 与 `library/attrs/`）

### 4.1 集中登记表（增量追加至 `docs/comptime/official-attribute-keys.md`）

严格遵守官方属性三铁律：① 全部以 `__flurry_` 开头；② 严禁裸附 key 或 `.id expr` configuration，统一经 `library/attrs/` 公开包装暴露；③ 仅 `library/attrs/` 内部实现与编译器属性消费者可引用 `__flurry_*`。

| 规范内部键名 | `attrs` 公开包装入口 | 值域 | 可附着目标 | 合并策略 | 消费方 |
|---|---|---|---|---|---|
| `__flurry_pipeline_projection` | `attrs.compilation.project(protocol)` | `T`（已注册 `^attrs.compilation.pipeline` 协议/回调） | `fn`, `static`, `mod` | 单值逐层覆写；同声明互斥报 `E8301` | `luna_elab` 接口先行校验 + `luna_pipeline` 域路由 |
| `__flurry_pipeline_with_rules` | `attrs.pipeline.with_rules(pkg)` | `T`（规则包标识符/描述符 `Object`） | `fn`, `mod`, `package` | 有序追加（`pkg -> mod -> item`） | `luna_pipeline` + `luna_egraph` |
| `__flurry_pipeline_with_pass` | `attrs.pipeline.with_pass(anchor, pass)` | `Object { anchor: Symbol, pass: T }` | `fn`, `mod`, `package` | 有序追加（`pkg -> mod -> item`） | `luna_pipeline` Pass DAG 锚点注入 |
| `__flurry_pipeline_schedule` | `attrs.pipeline.schedule(cursor_fn)` | `T`（`Exo 2` Cursor 调度函数） | `fn`, `mod` | 有序追加（`pkg -> mod -> item`） | `luna_flow_ir` Cursor 调度阶段 |
| `__flurry_pipeline_profile` | `attrs.pipeline.profile(mode)` | `Symbol`（`.debug` \| `.o1` \| `.release_safe` \| `.max_opt` \| `.release_small`） | `fn`, `mod`, `package` | 单值逐层覆写 | `luna_pipeline` Pass DAG 分流 |
| `__flurry_pipeline_joint_ra_sched` | `attrs.pipeline.joint_ra_sched(mode)` | `Symbol`（`.auto_select` \| `.spl_dp` \| `.bounded_unison` \| `.ssa_chordal`） | `fn`, `mod`, `package` | 单值逐层覆写 | `luna_mach_ir` 三档 RA 分流 |
| `__flurry_pipeline_multiversion` | `attrs.pipeline.multiversion(targets)` | `List<Symbol>`（合法目标 ISA 特性集合列表，按优先级降序） | `fn` | 单值覆写（同声明重复报 `E8308`） | `luna_pipeline` `1 -> N` 分叉 + `Bridge` CPUID 壳 |
| `__flurry_pipeline_hydrate_group` | `attrs.pipeline.hydrate_group(group)` | `Symbol`（非空合法标识符，如 `.core_runtime`, `.plugins`） | `fn`, `static`, `mod` | 单值逐层覆写 | `luna_pipeline` + `luna_hydrate` `Merge` 分组 |
| `__flurry_pipeline_section` | `attrs.pipeline.section(name)` | `str`（合法段名，如 `".rodata.hot"`、`".text.unlikely"`） | `fn`, `static`, `mod` | 单值逐层覆写 | `luna_hydrate` 节区落盘 |
| `__flurry_pipeline_align_section` | `attrs.pipeline.align_section(bytes)` | `usize`（2 的幂，且 `<= 2^29`） | `fn`, `static`, `mod` | 单值逐层覆写（`max` 还是覆写：声明级覆写但不得小于类型自然对齐） | `luna_hydrate` 节区对齐 |
| `__flurry_codegen_max_frame` | `attrs.codegen.max_frame(bytes)` | `usize`（非零字节上界，自动向 `stack_align` 向下核验） | `fn`, `mod` | **严格交集 `min(parent, item)`**（子项企图放宽报 `E8306`） | `luna_pipeline.reflection` Push 预算 + `MachIR` 帧布局 |
| `__flurry_naked` | `attrs.codegen.naked` | `bool` | `fn`（要求 `unsafe fn`） | 单值声明级标记（禁止生成序言/尾声与隐式栈槽） | `luna_mach_ir` + `target_x86_64`（支撑 `flurry_rt._start` 等零 `crt` 入口，对齐 Spec 04） |

> **命名对齐说明**：`attrs.pipeline.joint_ra_sched(.bounded_unison)` 与 Proposal 0013 §四.2 完全一致；当传入 `.auto` 作为历史简称时可考虑是否拒绝——按 `AGENTS.md` §1 拒绝魔法特判原则，枚举名与 `Symbol` 字面量统一约定为 `.auto` / `.spl_dp` / `.bounded_unison` / `.ssa_chordal`（在 `JointRaSchedMode` 中对应 `.auto_select` 避免任何歧义，校验器接受 `.auto` 映射为 `JointRaSchedMode.auto_select`）。

### 4.2 `library/attrs/` 规范 Flurry 实现

#### 1) `library/attrs/bindings.fl`（维持零依赖 sysroot DAG 根包）

```flurry
{-
    Compiler-facing attribute domains; constructors use these named bindings.
    Bound directly in `attrs`'s centralized binding layer so `attrs` forms the
    zero-dependency root of the strictly acyclic sysroot DAG.
-}
pub const List: pure comptime fn<T: Type> -> Type = .List'builtin;
pub typealias Object = .Object'builtin;
pub typealias Symbol = .Symbol'builtin;
pub typealias Type = .Type'builtin;
pub typealias bool = .bool'builtin;
pub typealias str = .str'builtin;
pub typealias usize = .usize'builtin;
```

#### 2) `library/attrs/compilation/mod.fl`（新增 `project` 正式构造器）

```flurry
use bindings.{Object, str}

pub const intrinsic_enum = { __flurry_intrinsic_enum: true }
pub const pipeline = { __flurry_pipeline: true }
pub const inline_always = { __flurry_inline_always: true }
pub const inline_never = { __flurry_inline_never: true }
pub const cold = { __flurry_cold: true }

pub pure comptime fn target_feature(features: str) -> Object {
    let attr = { __flurry_target_feature: features }
    attr
}

{- Route a `fn`, `static`, or `mod` onto an explicit compilation projection protocol. -}
pub pure comptime fn project(protocol: T) -> Object
where
    T,
{
    let attr = { __flurry_pipeline_projection: protocol }
    attr
}
```

#### 3) `library/attrs/pipeline/mod.fl`（新增官方管线叠加模块）

```flurry
use bindings.{List, Object, Symbol, str, usize}

{- Attach a posterior superoptimization rule package to the target atom or module closure. -}
pub pure comptime fn with_rules(pkg: T) -> Object
where
    T,
{
    let attr = { __flurry_pipeline_with_rules: pkg }
    attr
}

{- Inject a custom pass at a standard Typed Pass DAG anchor (`.after_iir`, `.before_inline`, etc.). -}
pub pure comptime fn with_pass(anchor: Symbol, pass: T) -> Object
where
    T,
{
    let entry = { anchor: anchor, pass: pass }
    let attr = { __flurry_pipeline_with_pass: entry }
    attr
}

{- Attach an Exo 2 style user-space Cursor schedule library to a function or module. -}
pub pure comptime fn schedule(cursor_fn: T) -> Object
where
    T,
{
    let attr = { __flurry_pipeline_schedule: cursor_fn }
    attr
}

{- Override optimization profile (`.debug`, `.o1`, `.release_safe`, `.max_opt`, `.release_small`). -}
pub pure comptime fn profile(mode: Symbol) -> Object {
    let attr = { __flurry_pipeline_profile: mode }
    attr
}

{- Select backend RA/scheduling tier (`.auto`, `.spl_dp`, `.bounded_unison`, `.ssa_chordal`). -}
pub pure comptime fn joint_ra_sched(mode: Symbol) -> Object {
    let attr = { __flurry_pipeline_joint_ra_sched: mode }
    attr
}

{- Fork a function into target-feature multiversion variants with an automatic CPUID dispatch stub. -}
pub pure comptime fn multiversion(targets: List<Symbol>) -> Object {
    let attr = { __flurry_pipeline_multiversion: targets }
    attr
}

{- Assign a `fn`, `static`, or `mod` atom to a named HydrationGraph `Merge` group. -}
pub pure comptime fn hydrate_group(group: Symbol) -> Object {
    let attr = { __flurry_pipeline_hydrate_group: group }
    attr
}

{- Place a `fn` or `static` atom into an explicit target section (e.g. `".rodata.hot"`). -}
pub pure comptime fn section(name: str) -> Object {
    let attr = { __flurry_pipeline_section: name }
    attr
}

{- Require minimum section alignment in bytes (power of two `<= 2^29`). -}
pub pure comptime fn align_section(bytes: usize) -> Object {
    let attr = { __flurry_pipeline_align_section: bytes }
    attr
}
```

#### 4) `library/attrs/codegen/mod.fl`（新增代码生成约束模块）

```flurry
use bindings.{Object, usize}

{- Push-mode hard stack frame upper bound in bytes, enforced by RA and CertifiedBound contracts. -}
pub pure comptime fn max_frame(bytes: usize) -> Object {
    let attr = { __flurry_codegen_max_frame: bytes }
    attr
}

{- Emit a naked function with zero compiler-generated prologue/epilogue (e.g. `flurry_rt._start`). -}
pub const naked = { __flurry_naked: true }
```

并在 `library/attrs/lib.fl` 增加 `pub mod codegen;` 与 `pub mod pipeline;`。

### 4.3 作用域继承、有序追加合并与 `augment_hash` 计算

#### 关键前端升级点（`compiler-neo/elab/src/infra_attrs.fl`）

当前 `infra_attrs.fl` 对同一声明上的多个 `^attr` 统一执行按 key 覆写（后者覆盖前者）。为支持同一声明或跨 `package -> module -> item` 叠加多条 `^attrs.pipeline.with_rules` / `^attrs.pipeline.with_pass` / `^attrs.pipeline.schedule`，合并器区分三类键语义：

1. **互斥单值路由键**（`__flurry_pipeline_projection`）：
   - 同一作用域级别（例如同一个 `fn` 上）出现两个不同值的 `__flurry_pipeline_projection` → 立即报 `E8301`（`PipelineErr.ConflictingRoute`）；
   - 子作用域（`item`）覆写父作用域（`mod` → `package`）合法，允许模块默认路由下对个别函数切域。
2. **有序累积列表键**（`__flurry_pipeline_with_rules`、`__flurry_pipeline_with_pass`、`__flurry_pipeline_schedule`）：
   - 按确定性链序收集：`package` 清单配置 → 根 `mod` → 嵌套子 `mod` → 声明自身（书写从上至下）；
   - 保持精确有序列表，对完全相同 `(rule_pkg, priority)` / `(anchor, pass_decl)` 的重复条目执行稳定去重（保留首次出现位置）。
3. **标量覆写与单调收紧键**：
   - `profile`、`joint_ra_sched`、`hydrate_group`、`section`、`align_section`：子级覆写父级；同一声明重复写两个冲突值报 `E8308`；
   - `max_frame`：若父 `mod` 声明了 `max_frame(512)` 而子 `fn` 写 `max_frame(1024)`，报 `E8306`（`PipelineErr.RelaxedFrameBound`）；允许子 `fn` 收紧为 `max_frame(256)`。

#### 确定性 `augment_hash: Digest128` 规范算法

```flurry
pub fn compute_augment_hash(plan: *AugmentPlan<>, strings: *luna_base.StringPool<>) -> Digest128 {
    var h = Blake3Hasher.new();
    h.write_str("luna.pipeline.augment.v1");

    -- 标量覆写槽（用固定标签字节区分 null 与 present，排除内存地址与结构体填充字节）
    if plan.profile.* is p? do {
        h.write_u32(1u32);
        h.write_str(p'tag_name);
    } else {
        h.write_u32(0u32);
    }

    if plan.joint_ra_sched.* is m? do {
        h.write_u32(1u32);
        h.write_str(m'tag_name);
    } else {
        h.write_u32(0u32);
    }

    h.write_u32(plan.hydrate_group.*.raw_u16().as(u32));

    if plan.section.* is sec? do {
        h.write_u32(1u32);
        h.write_str(strings.get(sec).unwrap_or(""));
    } else {
        h.write_u32(0u32);
    }

    h.write_u32(plan.align_section.*.unwrap_or(0u32));
    h.write_u32(plan.max_frame_bytes.*.unwrap_or(0u32));

    -- 有序叠加列表：按内容摘要（Digest256）而非进程局部 DeclId 哈希，保证跨会话稳定
    h.write_u64(plan.rules.len().as(u64));
    for i in 0usize..plan.rules.len() {
        let r = plan.rules.get(i).unwrap();
        let d = r.package_digest.bytes;
        h.write_bytes(d.as_slice());
        h.write_u32(r.priority.as(u32));
    }

    h.write_u64(plan.passes.len().as(u64));
    for i in 0usize..plan.passes.len() {
        let p = plan.passes.get(i).unwrap();
        h.write_str(p.anchor'tag_name);
        let d = p.pass_digest.bytes;
        h.write_bytes(d.as_slice());
    }

    h.write_u64(plan.schedules.len().as(u64));
    for i in 0usize..plan.schedules.len() {
        let s = plan.schedules.get(i).unwrap();
        let d = s.cursor_digest.bytes;
        h.write_bytes(d.as_slice());
    }

    h.write_u64(plan.multiversion.len().as(u64));
    for i in 0usize..plan.multiversion.len() {
        let feat = plan.multiversion.get(i).unwrap();
        h.write_str(strings.get(feat).unwrap_or(""));
    }

    h.finish_128()
}
```

---

## 5. Typed Pass DAG 引擎与内容寻址缓存（`luna_pipeline.{stage_dag,cache,plugin_bridge}`）

### 5.1 强类型 IR 阶段令牌与 `PipelinePass` 协议

用零大小类型标签静态区分四层 IR 阶段，彻底杜绝把 `MachIR` Pass 误挂到 `before_inline` 锚点等类型不匹配错误：

```flurry
use atom.CguAtomKey;
use attrs_plan.{AugmentPlan, PassAnchor}
use errors.PipelineErr;
use ids.{CguAtomId, PassId}
use luna_base.{AmbientBuild, BudgetErr, Digest128, Digest256, emit_diag, spend_fuel}
use std.mem.{AllocErr, Allocator, DecideAllocErr, DefaultAllocator, deliver_alloc}
use std.prelude.*;
use target_spec.TargetLayoutSpec;

-- 零大小幻影阶段令牌（Stage Tokens）
pub struct StageIir {}
pub struct StageFlow {}
pub struct StageMach {}
pub struct StageProduct {}

pub enum StageKind {
    iir,
    flow,
    mach,
    product,
}

derive Clone, Copy, Eq, Ord, Hash, Debug for StageKind;

-- 每个锚点静态锁定其唯一允许的 IR 阶段类型
pub pure fn anchor_stage(anchor: PassAnchor) -> StageKind {
    anchor match {
        .after_iir => .iir,
        .before_inline or .after_inline or .before_egraph or .after_egraph or .before_isel => .flow,
        .post_ra or .before_emit => .mach,
    }
}

-- 支持 1 -> N 分叉的强类型 Pass 输出
pub struct ForkedPayload
where
    O: Type,
{
    pub child_index: u32,
    pub extra_features: target_spec.IsaFeatureMask,
    pub payload: O,
}

pub enum PassOutput
where
    O: Type,
    .A: Type = DefaultAllocator,
    requires A :- Allocator,
    quote .allocator: lift *A = DefaultAllocator.default,
{
    single(O),
    forked {
        dispatch_stub: ?O,
        children: Vec<ForkedPayload<O>, .A = A, .allocator = allocator>,
    },
}

-- 只读 Pass 执行上下文（只读单原子 + 冻结外部摘要；环境配置由 AmbientBuild 直传）
pub struct PassRunCtx {
    pub atom_id: CguAtomId,
    pub atom_key: CguAtomKey,
    pub layout: *TargetLayoutSpec,
    pub augment: *AugmentPlan<>,
    pub certified_max_frame: ?u32,
    pub input_digest: Digest256,
}

-- 强类型单原子 Pass 协议：通过 AmbientBuild direct_passing 零样板读取目标与构建模式
pub trait PipelinePass
where
    InStage: Type,
    OutStage: Type,
    InData: Type,
    OutData: Type,
{
    fn pass_name(*self) -> str;
    fn pass_abi_hash(*self) -> Digest128;

    fn run(
        *self,
        ctx: *PassRunCtx,
        input: InData,
    ) -> #[AmbientBuild.target, AmbientBuild.mode, emit_diag, spend_fuel] ![PipelineErr, BudgetErr] PassOutput<OutData>;
}
```

### 5.2 `PassCacheKey`、Early Cutoff 与确定性并行调度

1. **精确缓存键（`PassCacheKey`）**：
   ```flurry
   pub struct PassCacheKey {
       pub atom_key: CguAtomKey,
       pub pass_abi_hash: Digest128,
       pub input_digest: Digest256,
       pub target_layout_digest: Digest128,
       pub inline_deps_digest: Digest128,     -- 本 Pass 拉取的全部 InlineSummary.summary_hash 排序后哈希
       pub rules_digest: Digest128,           -- 生效规则包 + ProofCert 指纹
       pub certified_bound_bytes: u32,        -- 0 表示无已签发上界约束
       pub key_digest: Digest256,
   }

   derive Clone, Copy, Eq, Hash, Debug for PassCacheKey;
   ```
2. **两级作用域物理隔离**：
   - Pass DAG 调度器通过 `parallel_kit` 在工作线程池上并行执行所有就绪 `CguAtomId`；
   - 每个 Pass 仅持有自身原子的可变所有权与只读不可变外部快照（`SemanticPool`、`FnVerificationSummary`、冻结的 `InlineSummary` 索引），**零跨原子可变锁竞争**；
   - 所有依赖发现与 `1 -> N` 分叉产生的新原子被收集至线程局部队列，屏障汇合后按 `CguAtomKey` 严格字典序归约，确保 `threads = 1` 与 `threads = N` 产出 100% 比特一致的 `CguProduct` 列表。
3. **默认管线拓扑分流**：
   - `OptProfile.debug`（`HOST_NATIVE`）：`Iir -> ComplianceGate -> FlowIR(轻规范化) -> TPDE 单遍融合出码 -> CguProduct(native_sections)`（跳过重型 `MachIR` 与 E-Graph）；
   - `OptProfile.o1`（`HOST_NATIVE`）：`Iir -> ComplianceGate -> FlowIR -> InlinePass -> AeGraphPass -> MachIR(快速选指 + SPL/弦图 RA) -> CguProduct(native_sections)`；
   - `OptProfile.max_opt`（`HOST_NATIVE`）：`Iir -> ComplianceGate -> FlowIR -> PreInlineRewrite -> InlinePass -> PostInlineRewrite -> SplPcspLosprePass -> EgglogStatewalkPass -> CursorSchedulePass -> MachIR(Crocus ISel + PreRA Sched + 3-Tier RA + PostRA Sched + Verifier) -> CguProduct(frozen_mach_ir | native_sections)`；
   - `DomainId.WASM_PLUGIN`：`Iir -> ComplianceGate(wasm32) -> FlowIR(结构化 RVSDG) -> WasmEmitPass -> CguProduct(wasm_module)`；
   - `DomainId.LLVM_ORACLE`：`Iir -> ComplianceGate -> [可选 FlowIR] -> LlvmLeafPass -> CguProduct(llvm_bitcode)`。

### 5.3 Tier 0 / Tier 1 (WASM 沙箱) / Tier 2 (授权 Host 子进程) 插件桥接（`plugin_bridge.fl`）

严格落实 Proposal 0002 四条跨边界铁律：

```flurry
pub enum PluginTrustTier {
    tier0_declarative,    -- 纯声明式 comptime 数据，内置引擎执行，零外部代码
    tier1_wasm_sandbox,   -- target_wasm 自举编译的 .wasm 模块，零 WASI I/O + 燃料/内存硬限额
    tier2_trusted_host,   -- 工程白名单显式授权的独立子进程（如离线 z3/bitwuzla）
}

derive Clone, Copy, Eq, Ord, Hash, Debug for PluginTrustTier;

pub struct SandboxLimits {
    pub fuel_budget: u64 = 50_000_000u64,
    pub max_linear_mem_bytes: u32 = 67_108_864u32,   -- 默认 64 MiB 上限
    pub wall_timeout_ms: u32 = 10_000u32,
}

derive Clone, Copy, Eq, Debug for SandboxLimits;

pub struct PluginSnapshotWire {
    pub schema_version: u32,
    pub stage: StageKind,
    pub input_interface_hash: Digest128,
    pub certified_max_frame: ?u32,
    pub requires_proof_cert: bool,         -- 对 verified 函数强制为 true
    pub payload_digest: Digest256,
    pub bytes: Vec<u8>,                    -- 平坦版本化二进制快照，单侧所有权
}
```

- **硬门禁校验**：任何插件返回快照后，桥接层立即验证 ① `output.interface_hash == input.interface_hash`（违者报 `E8321`）；② 若 `requires_proof_cert` 为真，必须携带通过内核校验的 `ProofCert`（违者报 `E8324`）；③ 绝不突破 `certified_max_frame`（违者报 `E8332`）。

---

## 6. `CguProduct` 与 `HydrationGraph` 高阶 IR + 强制 Lisp S-Expression `Display`

### 6.1 脱水制品 `CguProduct` 与 `.flprod` 规范线协议 POD（单一事实源，对齐 Spec 04 §2.1）

Layer 3A `luna_pipeline.product` 是生产端（`luna_mach_ir`/`luna_target_x86_64`/`luna_target_wasm`）与消费端（`luna_hydrate/src/product_format.fl`）共享的 4 KiB `mmap` 对齐 `.flprod` 线协议 POD **唯一规范归属地**（`luna_hydrate` 直接 `pub use` 零拷贝复用，绝不重复定义第二套结构体）。核心不变量：**Region 0（紧凑 Header/Summary）与 Region 1（可加载机器码/重定位载荷）、Region 2（DWARF 调试流）严格按 4 KiB 页对齐物理隔离**，使 `luna_hydrate` 流式路径 Phase A 仅映射 Region 0 即可完成全域符号消解、GC、零载荷 32B 内容哈希 Safe ICF、逆拓扑 16B/fn IPRA 与零反汇编 `Ext-TSP` 排布：

```flurry
use atom.CguAtomKey;
use ids.HydrateGroupId;
use luna_base.{Digest128, Digest256, DiskHandle, SymId}
use std.mem.{Allocator, DefaultAllocator}
use std.prelude.*;

pub const FLPROD_MAGIC: u64 = 0x0100_444F_5250_4C46u64; -- "FLPROD\0\1"
pub const FLPROD_PAGE_ALIGN: u64 = 4096u64;

^attrs.layout.base_type(u8)
^attrs.layout.width(8)
^attrs.layout.discrete_tag
pub enum ProductPayloadKind {
    native_sections = 0,
    frozen_mach_ir = 1,
    wasm_module = 2,
    llvm_bitcode = 3,
    ext_blob = 4,
}

derive Clone, Copy, Eq, Ord, Hash, Debug for ProductPayloadKind;

^attrs.layout.base_type(u8)
^attrs.layout.width(8)
^attrs.layout.discrete_tag
pub enum SectionKind {
    text_hot = 0,
    text_normal = 1,
    text_cold = 2,
    rodata = 3,
    data_rw = 4,
    bss_zero = 5,
    eh_frame = 6,
    flurry_meta = 7,
    custom_named = 8,
}

derive Clone, Copy, Eq, Ord, Hash, Debug for SectionKind;

-- 128B 精确持久化文件头（^attrs.packed.byte 仅用于磁盘/线协议 POD，显式 _pad0 零隐式填充）
^attrs.packed.byte
pub struct FlprodHeader {
    pub magic: u64,
    pub format_version: u32,
    pub flags: u32,                 -- bit0: has_frozen_mach_ir, bit1: has_debug, bit2: has_tls_cffi
    pub payload_kind: ProductPayloadKind,
    pub target_arch: u8,            -- 0=x86_64, 1=wasm32, 2=aarch64(Phase2)
    pub target_os: u8,              -- 0=linux, 1=wasi/bare_wasm
    pub _pad0: u8,
    pub region0_bytes: u32,         -- 头部摘要区实际字节数（Phase A 仅读取 [0..region0_bytes]）
    pub region1_offset: u64,        -- 必为 4096 的整数倍
    pub region1_bytes: u64,
    pub region2_offset: u64,        -- 必为 4096 的整数倍（0 表示无调试区）
    pub region2_bytes: u64,
    pub cgu_digest: Digest256,      -- 32B 内容寻址指纹
    pub interface_hash: Digest128,  -- 16B 前端先行接口指纹
    pub target_feature_mask: u64,   -- 所需 CPU 特性位掩码（SSE2/AVX2/AVX-512/BMI2）
    pub section_count: u16,
    pub export_count: u16,
    pub import_count: u16,
    pub contract_count: u16,
    pub bb_count: u32,
    pub bb_edge_count: u32,
}

-- 56B 节区目录项（含 32B 规范内容哈希，支撑 Phase A 零载荷 Safe ICF）
^attrs.packed.byte
pub struct SectionToc {
    pub kind: SectionKind,
    pub align_log2: u8,
    pub icf_flags: u8,              -- bit0: icf_eligible, bit1: address_taken, bit2: executable, bit3: writable
    pub _pad0: u8,
    pub name_str_off: u32,          -- 指向 Region 0 字符串表
    pub payload_rel_off: u32,       -- 相对 region1_offset 的偏移
    pub byte_len: u32,
    pub reloc_start: u32,
    pub reloc_count: u32,
    pub canonical_content_hash: Digest256,
}

-- 16B 零反汇编 Ext-TSP 基本块摘要（ASPLOS '23 Propeller）
^attrs.packed.byte
pub struct BbLayoutEntry {
    pub section_idx: u16,
    pub flags: u16,                 -- bit0: is_cold, bit1: is_loop_header, bit2: can_fallthrough
    pub rel_offset: u32,
    pub byte_len: u32,
    pub exec_weight: u32,
}

-- 16B 零反汇编基本块/跨 CGU 调用边摘要
^attrs.packed.byte
pub struct BbEdgeSummary {
    pub from_bb: u32,
    pub to_target: DiskHandle,      -- local = 本 CGU 内 BB 下标；imported = 跨 CGU ImportedRef 下标
    pub weight: u32,
    pub kind: u8,                   -- 0=fallthrough, 1=taken_branch, 2=direct_call, 3=tail_call
    pub _pad: Array<u8, 3usize>,
}

-- 16B 紧凑 IPRA 寄存器破坏与帧界摘要（全程序 100 万函数仅占 16 MiB）
^attrs.packed.byte
pub struct IpraFnSummary {
    pub gpr_clobber_mask: u16,
    pub vec_clobber_mask: u16,
    pub kmask_clobber: u8,
    pub abi_flags: u8,              -- bit0: flurry_fast, bit1: ymm_upper_dirty, bit2: indirect_call, bit3: extern_c, bit4: has_certified_bound
    pub callee_count: u16,
    pub actual_frame_bytes: u32,
    pub certified_bound_bytes: u32,
}

-- 16B 紧凑重定位记录（超 32 位 addend 走 aux_addend64 侧表）
^attrs.packed.byte
pub struct CompactReloc {
    pub section_idx: u16,
    pub kind: u8,                   -- RelocKind (R_X86_64_PC32 / PLT32 / 64 / GOTPCRELX)
    pub _pad0: u8,
    pub offset: u32,
    pub target: DiskHandle,         -- local = 节区内局部符号；imported = ImportedRef 下标
    pub addend: i32,
}

pub enum SymbolVisibility {
    local_internal,
    package_hidden,
    global_export,
    extern_dynamic,
}

derive Clone, Copy, Eq, Ord, Hash, Debug for SymbolVisibility;

pub struct ExportedSymbol {
    pub name: SymId,
    pub section_idx: u16,
    pub visibility: SymbolVisibility,
    pub offset: u32,
    pub size: u32,
    pub align: u32,
}

derive Clone, Copy, Eq, Hash, Debug for ExportedSymbol;

pub struct ImportedRef {
    pub symbol: SymId,
    pub expected_interface: ?Digest128,
    pub is_extern_c: bool,
    pub is_weak_extern: bool,       -- 仅用于 C FFI 外部导入器；纯 Flurry 符号恒为 false
}

derive Clone, Copy, Eq, Hash, Debug for ImportedRef;

pub enum HydrationContract {
    interface_match { expected: Digest128 },
    certified_max_frame { bound_bytes: u32 },
    layout_match { type_id: Digest128, bytes: u32, align: u32 },
    target_feature_gate { required_mask: u64 },
}

derive Clone, Copy, Eq, Hash, Debug for HydrationContract;

-- 仅用于流式 Phase A 扫描的轻量内存头部包装（零载荷字节常驻内存）
pub struct CguProductHeader
where
    .A: Type = DefaultAllocator,
    requires A :- Allocator,
    quote .allocator: lift *A = DefaultAllocator.default,
{
    pub key: CguAtomKey,
    pub hydrate_group: HydrateGroupId,
    pub wire: FlprodHeader,
    pub ipra: IpraFnSummary,
    pub section_tocs: Vec<SectionToc, .A = A, .allocator = allocator>,
    pub section_names: Vec<SymId, .A = A, .allocator = allocator>,
    pub bb_layout: Vec<BbLayoutEntry, .A = A, .allocator = allocator>,
    pub bb_edges: Vec<BbEdgeSummary, .A = A, .allocator = allocator>,
    pub exports: Vec<ExportedSymbol, .A = A, .allocator = allocator>,
    pub imports: Vec<ImportedRef, .A = A, .allocator = allocator>,
    pub contracts: Vec<HydrationContract, .A = A, .allocator = allocator>,
}

pub struct SectionBlob
where
    .A: Type = DefaultAllocator,
    requires A :- Allocator,
    quote .allocator: lift *A = DefaultAllocator.default,
{
    pub toc: SectionToc,
    pub bytes: Vec<u8, .A = A, .allocator = allocator>,
}

pub enum ProductPayload
where
    .A: Type = DefaultAllocator,
    requires A :- Allocator,
    quote .allocator: lift *A = DefaultAllocator.default,
{
    native_sections {
        sections: Vec<SectionBlob<.A = A, .allocator = allocator>, .A = A, .allocator = allocator>,
        relocs: Vec<CompactReloc, .A = A, .allocator = allocator>,
        debug_bytes: Vec<u8, .A = A, .allocator = allocator>,
    },
    frozen_mach_ir {
        bytes: Vec<u8, .A = A, .allocator = allocator>,
    },
    wasm_module {
        bytes: Vec<u8, .A = A, .allocator = allocator>,
    },
    llvm_bitcode {
        bytes: Vec<u8, .A = A, .allocator = allocator>,
    },
    ext_blob {
        format: SymId,
        bytes: Vec<u8, .A = A, .allocator = allocator>,
    },
}

pub struct CguProduct
where
    .A: Type = DefaultAllocator,
    requires A :- Allocator,
    quote .allocator: lift *A = DefaultAllocator.default,
{
    pub header: CguProductHeader<.A = A, .allocator = allocator>,
    pub payload: ProductPayload<.A = A, .allocator = allocator>,
}
```

### 6.2 `HydrationGraph` 高阶 IR 与 `HydrationManifest`（`luna_pipeline.hydration_ir`）

注意普通枚举变体严格使用 `snake_case`（`merge`, `embed`, `sidecar`, `extract_meta`, `bridge`），采用扁平 DOD `SoaVec` + `ExtraSlice` 存储与精确 `spec fn` 视图（不实现 `AsCell`）：

```flurry
use errors.HydrateGraphErr;
use ids.{DomainId, HydrateGroupId, HydrateNodeId}
use luna_base.{Digest256, ExtraSlice, SymId, deliver_domain_alloc}
use soa_kit.{SoaRecord, SoaVec}
use std.mem.{AllocErr, Allocator, DecideAllocErr, DefaultAllocator}
use std.prelude.*;

pub enum HydrateFormat {
    elf_executable,
    elf_shared_lib,
    static_archive,
    wasm_binary,
    debug_sidecar,
    meta_json_blob,
    llvm_linked_object,
}

derive Clone, Copy, Eq, Ord, Hash, Debug for HydrateFormat;

-- 五大水合原语（普通 enum 变体严格 snake_case）
pub enum HydrateOp {
    merge,            -- 收集同域同组 CguProduct -> 符号消解 / GC / ICF / IPRA / Ext-TSP / 直出目标格式
    embed,            -- 将上游水合制品压入宿主只读段并回填符号地址/长度与入口表
    sidecar,          -- 将上游制品落盘为独立伴随文件，同时向宿主注入路径 + SHA-256 校验清单
    extract_meta,     -- 从已水合制品抽取定址后符号表/布局表/反射元数据喂给下游（支持二期 SPO 反向依赖）
    bridge,           -- 基于前端契约与目标元数据生成分发桩/绑定表（CPUID 多版本壳 / Wasm Trampoline）
}

derive Clone, Copy, Eq, Ord, Hash, Debug for HydrateOp;

pub struct HydrateNodeRow {
    pub op: HydrateOp,
    pub domain: DomainId,
    pub group: HydrateGroupId,
    pub format: HydrateFormat,
    pub inputs: ExtraSlice,               -- 指向 extra 中的上游 HydrateNodeId 列表
    pub label: SymId,                     -- 节区名 / sidecar 相对路径 / 桥接名
    pub separate_debug: bool,
    pub streaming_budget_bytes: u64,      -- 0 = 自动判定；>0 强制启用流式水合内存上限
}

derive Clone, Copy, Eq, Debug, SoaRecord for HydrateNodeRow;

pub struct EmitSlot {
    pub node: HydrateNodeId,
    pub sub_output: EmitSubOutput,
    pub rel_path: SymId,
}

derive Clone, Copy, Eq, Debug for EmitSlot;

pub enum EmitSubOutput {
    primary,
    debug_symbols,
    metadata_table,
}

derive Clone, Copy, Eq, Ord, Hash, Debug for EmitSubOutput;

pub struct HydrationGraph
where
    .A: Type = DefaultAllocator,
    requires A :- Allocator,
    quote .allocator: lift *A = DefaultAllocator.default,
{
    nodes: SoaVec<HydrateNodeRow, .A = A, .allocator = allocator>,
    extra: Vec<u32, .A = A, .allocator = allocator>,
    emits: Vec<EmitSlot, .A = A, .allocator = allocator>,
}

impl HydrationGraph<.A = A, .allocator = alloc>
where
    A: Type,
    requires A :- Allocator,
    quote alloc: lift *A,
{
    pub spec fn nodes_view(*self) -> MemoryView = self.nodes.buffer();

    pub spec fn extra_view(*self) -> MemoryView = self.extra.buffer();

    pub spec fn emits_view(*self) -> MemoryView = self.emits.buffer();

    pub fn node_count(*self) -> usize = self.nodes.len();

    pub fn emits_slice(*self) -> &self.emits_view() Slice<EmitSlot> = self.emits.as_slice();

    pub fn try_add_node(
        *self,
        op: HydrateOp,
        domain: DomainId,
        group: HydrateGroupId,
        format: HydrateFormat,
        inputs: Slice<HydrateNodeId>,
        label: SymId,
        .separate_debug: bool = false,
        .streaming_budget_bytes: u64 = 0u64,
    ) -> ![AllocErr, HydrateGraphErr] HydrateNodeId
    where
        outcomes
            modify(self, A.as(Allocator).alloc_state_view(alloc))
                and read(inputs, .heap)
                and write(.heap)
                and kill(self.nodes_view(), self.extra_view(), .heap)
                and system(),
    {
        let idx = self.nodes.len();
        let new_id = HydrateNodeId.from_index(idx).ok_or(AllocErr.InvalidLayout)!;
        for i in 0usize..inputs.len() {
            return error HydrateGraphErr.CyclicHydrationGraph while inputs[i].*.index() >= idx;
        }
        let start = self.extra.len();
        self.nodes.try_reserve(1usize)!;
        self.extra.try_reserve(inputs.len())!;
        for i in 0usize..inputs.len() {
            self.extra.try_push(inputs[i].*.raw_u32())!;
        }
        let slice = ExtraSlice.new(start.as(u32), inputs.len().as(u32)).ok_or(AllocErr.InvalidLayout)!;
        self.nodes.try_push(HydrateNodeRow {
            op: op,
            domain: domain,
            group: group,
            format: format,
            inputs: slice,
            label: label,
            separate_debug: separate_debug,
            streaming_budget_bytes: streaming_budget_bytes,
        })!;
        new_id
    }

    pub fn add_node(
        *self,
        op: HydrateOp,
        domain: DomainId,
        group: HydrateGroupId,
        format: HydrateFormat,
        inputs: Slice<HydrateNodeId>,
        label: SymId,
        .separate_debug: bool = false,
        .streaming_budget_bytes: u64 = 0u64,
    ) -> !DecideAllocErr(alloc) !HydrateGraphErr HydrateNodeId
    where
        outcomes
            modify(self, A.as(Allocator).alloc_state_view(alloc))
                and read(inputs, .heap)
                and write(.heap)
                and kill(self.nodes_view(), self.extra_view(), .heap)
                and system(),
    {
        deliver_domain_alloc<alloc>(
            HydrateGraphErr,
            self.try_add_node(
                op,
                domain,
                group,
                format,
                inputs,
                label,
                .separate_debug = separate_debug,
                .streaming_budget_bytes = streaming_budget_bytes,
            ),
        )
    }

    -- 校验水合图无环、句柄位合法、全部 emit 槽有效且单/多文件输出路径无碰撞
    pub fn verify_dag(*self) -> !HydrateGraphErr void {
        return error HydrateGraphErr.EmptyEmitManifest while self.emits.is_empty();
        for i in 0usize..self.nodes.len() {
            let row = self.nodes.get(i).unwrap();
            for j in 0usize..row.inputs.len_usize() {
                let dep_raw = self.extra.get(row.inputs.start_usize() + j).unwrap();
                let dep? = HydrateNodeId.new(dep_raw) else {
                    return error HydrateGraphErr.CyclicHydrationGraph;
                }
                return error HydrateGraphErr.CyclicHydrationGraph while dep.index() >= i;
            }
        }
        for i in 0usize..self.emits.len() {
            let slot = self.emits.get(i).unwrap();
            return error HydrateGraphErr.CyclicHydrationGraph while slot.node.index() >= self.nodes.len();
        }
    }
}

-- 统一单文件与多文件交付清单
pub struct ManifestEntry {
    pub rel_path: SymId,
    pub format: HydrateFormat,
    pub sha256: Digest256,
    pub byte_len: u64,
    pub source_node: HydrateNodeId,
}

derive Clone, Copy, Eq, Debug for ManifestEntry;

pub struct HydrationManifest
where
    .A: Type = DefaultAllocator,
    requires A :- Allocator,
    quote .allocator: lift *A = DefaultAllocator.default,
{
    pub manifest_digest: Digest256,
    pub entries: Vec<ManifestEntry, .A = A, .allocator = allocator>,
}
```

### 6.3 强制 Lisp 风格 S-Expression `Display` 与上下文适配器（`luna_pipeline.display`）

严格遵循 `AGENTS.md` §5：每层 IR/图必须同步设计并实现 `Display`，统一采用 Lisp 风格 S-expression，字符串与符号严格转义，输出顺序稳定，且需要上下文展开的节点使用携带上下文的 `Display` 适配器。

```flurry
use builtin.fmt.{ByteWriter, Display}
use hydration_ir.{HydrationGraph, HydrationManifest}
use luna_base.{StringPool, SymId}
use luna_pool.SemanticPool;
use product.CguProduct;
use std.prelude.*;

const ASCII_TAB: u8 = 0x09u8;
const ASCII_LF: u8 = 0x0Au8;
const ASCII_CR: u8 = 0x0Du8;
const ASCII_SPACE: u8 = 0x20u8;
const ASCII_QUOTE: u8 = 0x22u8;
const ASCII_ZERO: u8 = 0x30u8;
const ASCII_BACKSLASH: u8 = 0x5Cu8;
const ASCII_LOWER_A_MINUS_10: u8 = 0x57u8;
const ASCII_DEL: u8 = 0x7Fu8;

pure fn hex_nibble(n: u8) -> u8 {
    if n < 10u8 { ASCII_ZERO + n } else { ASCII_LOWER_A_MINUS_10 + n }
}

-- 规范 S-expression 字符串转义（\"、\\、\n、\r、\t、控制字节 \xHH），零临时堆分配
pub fn write_sexpr_str(output: *W, text: str) -> !W.Err void
where
    W :- ByteWriter,
{
    output.write_byte(ASCII_QUOTE)!;
    let bytes = luna_base.str_as_bytes(text);
    for i in 0usize..bytes.len() {
        let b = bytes[i].*;
        when {
            b == ASCII_QUOTE => output.write_str("\\\"")!,
            b == ASCII_BACKSLASH => output.write_str("\\\\")!,
            b == ASCII_LF => output.write_str("\\n")!,
            b == ASCII_CR => output.write_str("\\r")!,
            b == ASCII_TAB => output.write_str("\\t")!,
            b < ASCII_SPACE or b == ASCII_DEL => {
                output.write_str("\\x")!;
                output.write_byte(hex_nibble(b / 16u8))!;
                output.write_byte(hex_nibble(b % 16u8))!;
            },
            else => output.write_byte(b)!,
        }
    }
    output.write_byte(ASCII_QUOTE)
}

-- 上下文携带适配器：HydrationGraph
pub struct HydrationGraphDisplay {
    pub graph: *HydrationGraph<>,
    pub strings: *StringPool<>,
}

impl Display for HydrationGraphDisplay {
    fn fmt(*self, output: *W, comptime .format: str = "") -> !W.Err void
    where
        W :- ByteWriter,
    {
        output.write_str("(hydration-graph")!;
        let g = self.graph.*;
        let s = self.strings.*;
        for i in 0usize..g.node_count() {
            let row = g.row_at(i).unwrap();
            let header = std.fmt.format(
                "\n  (node h{} (op {}) (domain {}) (group {}) (format {})",
                i,
                row.op'tag_name,
                row.domain.raw_u16(),
                row.group.raw_u16(),
                row.format'tag_name,
            );
            output.write_str(header.as_str())!;
            if not row.label.is_empty_sym() {
                output.write_str(" (label ")!;
                write_sexpr_str(output, s.get(row.label).unwrap_or(""))!;
                output.write_str(")")!;
            }
            if not row.inputs.is_empty() {
                output.write_str(" (inputs")!;
                for j in 0usize..row.inputs.len_usize() {
                    let dep = g.input_at(row.inputs, j).unwrap();
                    let tok = std.fmt.format(" h{}", dep.index());
                    output.write_str(tok.as_str())!;
                }
                output.write_str(")")!;
            }
            if row.streaming_budget_bytes > 0u64 {
                let mem = std.fmt.format(" (mem-budget {})", row.streaming_budget_bytes);
                output.write_str(mem.as_str())!;
            }
            output.write_str(")")!;
        }
        let emits = g.emits_slice();
        for i in 0usize..emits.len() {
            let e = emits[i].*;
            let prefix = std.fmt.format("\n  (emit h{} {} ", e.node.index(), e.sub_output'tag_name);
            output.write_str(prefix.as_str())!;
            write_sexpr_str(output, s.get(e.rel_path).unwrap_or(""))!;
            output.write_str(")")!;
        }
        output.write_str(")")
    }
}

-- 上下文携带适配器：CguProduct（同步提供 CguAtomDisplay / PassDagDisplay / HydrationManifestDisplay）
pub struct CguProductDisplay {
    pub product: *CguProduct<>,
    pub strings: *StringPool<>,
    pub pool: *SemanticPool<>,
}

impl Display for CguProductDisplay {
    fn fmt(*self, output: *W, comptime .format: str = "") -> !W.Err void
    where
        W :- ByteWriter,
    {
        let p = self.product.*;
        let h = p.header;
        let s = self.strings.*;
        let key = h.key.*;
        let ipra = h.ipra.*;
        let head = std.fmt.format(
            "(cgu-product\n  (atom-key (domain {}) (role {}) (kind {}) (decl {}))\n  (frame-bytes {})",
            key.domain.raw_u16(),
            key.role'tag_name,
            key.kind'tag_name,
            key.physical.decl.raw_u32(),
            ipra.actual_frame_bytes,
        );
        output.write_str(head.as_str())!;
        output.write_str("\n  (contracts")!;
        for i in 0usize..h.contracts.len() {
            h.contracts.get(i).unwrap() match {
                .certified_max_frame { bound_bytes } => {
                    let item = std.fmt.format(" (certified-max-frame {})", bound_bytes);
                    output.write_str(item.as_str())!;
                },
                .interface_match { expected } => {
                    let hex = crypto_hash.to_hex(expected.bytes.as_slice());
                    output.write_str(" (interface-match ")!;
                    write_sexpr_str(output, hex.as_str())!;
                    output.write_str(")")!;
                },
                .layout_match { type_id: _, bytes, align } => {
                    let item = std.fmt.format(" (layout-match {} {})", bytes, align);
                    output.write_str(item.as_str())!;
                },
                .target_feature_gate { required_mask } => {
                    let item = std.fmt.format(" (target-feature-gate {})", required_mask);
                    output.write_str(item.as_str())!;
                },
            }
        }
        output.write_str(")\n  (sections")!;
        for i in 0usize..h.section_tocs.len() {
            let sec = h.section_tocs.get(i).unwrap();
            let sec_name = h.section_names.get(i).unwrap();
            let prefix = std.fmt.format(" (sec {} ", i);
            output.write_str(prefix.as_str())!;
            write_sexpr_str(output, s.get(sec_name).unwrap_or(""))!;
            let meta = std.fmt.format(
                " (kind {}) (len {}) (align-log2 {}))",
                sec.kind'tag_name,
                sec.byte_len,
                sec.align_log2,
            );
            output.write_str(meta.as_str())!;
        }
        output.write_str("))")
    }
}
```

典型 `HydrationGraphDisplay` 与 `CguProductDisplay` 输出样例（可直接被 Lisp formatter 排版校验）：

```lisp
(hydration-graph
  (node h0 (op merge) (domain 1) (group 2) (format wasm_binary))
  (node h1 (op sidecar) (domain 0) (group 0) (format wasm_binary) (label "plugins/opt_rules.wasm") (inputs h0))
  (node h2 (op merge) (domain 0) (group 0) (format elf_executable) (inputs h1) (mem-budget 536870912))
  (emit h2 primary "bin/my_app")
  (emit h2 debug_symbols "bin/my_app.debug")
  (emit h0 primary "plugins/opt_rules.wasm"))

(cgu-product
  (atom-key (domain 0) (role normal_fn) (kind fn_unit) (decl 42) (augment-hash "a1b2c3..."))
  (interface-hash "9f8e7d...")
  (frame-bytes 128)
  (contracts (certified-max-frame 128) (interface-match "9f8e7d..."))
  (sections (sec 0 ".text" (kind text_hot) (len 320) (align-log2 4)))
  (exports (sym "_FL3_validate_utf8" (sec 0) (off 0) (len 320) (clobber-mask 1023)))
  (imports (ref "_FL3_flurry_rt_memcpy" (extern-c false))))
```

---

## 7. 前端双向单飞后端反射与单调上界契约（`luna_pipeline.reflection`）

### 7.1 与 `Fcu.WaitGraph` 的零死锁集成

在 `compiler-neo/fcu/src/anal_unit.fl` 中将 `AnalUnitKind` 扩展第 25 个条目 `cgu_facts = 24u16`（同步更新 `AnalUnit.from_word` 阈值 `kind >= 25u16` 与 `WaitGraph.unit_name` 返回 `"backend facts"`）：

- 当 `comptime` / `elab` 求值 `meta.runtime.bounded_stack_bytes(worker)` 或 `meta.runtime.frame_bytes(worker)` 时，前端向单飞引擎提交 `AnalUnit.of(.cgu_facts, atom_id.raw_u32())`；
- **合法跨函数反射**：`main` 构造 `BoundedStackPool<bounded_stack_bytes(worker).unwrap()>` → `WaitGraph` 中仅有 `fn_body(main) -> cgu_facts(worker) -> fn_verify(worker)`，严格 DAG 无环，结果单飞计算一次并按内容哈希缓存；
- **真因果自引用环**：`worker` 自身签名/函数体直接或间接读取 `frame_bytes(worker)` → `WaitGraph.trace` 立刻发现 `fn_body(worker) -> cgu_facts(worker) -> fn_body(worker)` 闭环，统一以 `E9001` 旋转输出稳定诊断链，绝不死锁或无限递归；
- **打破自限环的合法手段**：对需要自限定的函数使用 Push 约束 `^attrs.codegen.max_frame(512)`，此时读取 `max_frame` 属于静态声明元数据查询，不触发后端单飞构建，并由后端 RA 在代码生成时硬校验实际帧 `<= 512`。

### 7.2 单飞 `Linear` 守卫与 `CguMetricCert`

```flurry
use atom.CguAtomKey;
use errors.ReflectErr;
use ids.CguAtomId;
use luna_base.{Digest128, Digest256}
use std.prelude.*;

pub enum StackBoundKind {
    exact_machine,        -- 由 MachIR 寄存器分配与帧布局器实测签发
    conservative_est,     -- M1/M2 原生后端就绪前的安全上界估计（过渡期）
    unbounded_recursion,
    unbounded_dynamic,
    unbounded_extern_c,
}

derive Clone, Copy, Eq, Ord, Hash, Debug for StackBoundKind;

pub struct CguMetricCert {
    pub target_key: CguAtomKey,
    pub frame_bytes: u32,                 -- 本函数单帧真实栈深（含对齐、spill 槽与 32B DropNode/DropFrame）
    pub bounded_stack_bytes: ?u32,        -- 静态调用闭包总栈深（unbounded 时为 null）
    pub code_size_bytes: u32,
    pub bound_kind: StackBoundKind,
    pub includes_flurry_rt: bool,         -- 必须为 true：已计入按需拉取的 flurry_rt 原子 CGU
    pub closure_digest: Digest256,        -- 参与聚合的全部被调方 (CguAtomKey, frame_bytes) 哈希
    pub cert_digest: Digest128,
}

derive Clone, Copy, Eq, Hash, Debug for CguMetricCert;

-- Linear 单飞租约守卫：确保任何早退/错误路径都必须显式 publish 或 abort_flight，
-- 杜绝 WaitGraph 等待者永久阻塞（与 Copy/Drop/async 返回互斥）
pub struct FactFlightGuard {
    pub atom_id: CguAtomId,
    pub epoch: u32,
}

impl Linear for FactFlightGuard {}

impl FactFlightGuard {
    pub fn publish(self, table: *CguFactsTable<>, cert: CguMetricCert) {
        -- 显式解构以履行 Linear 线性消费义务（E7409）
        let FactFlightGuard { atom_id, epoch } = self;
        table.commit_cert(atom_id, epoch, cert);
    }

    pub fn abort_flight(self, table: *CguFactsTable<>, err: ReflectErr) {
        let FactFlightGuard { atom_id, epoch } = self;
        table.mark_failed(atom_id, epoch, err);
    }
}
```

### 7.3 `bounded_stack_bytes` 精确闭包聚合算法（对齐 Proposal 0004）

对每个单态目标原子 $f$，在完成其自身轻量级 `FlowIR -> MachIR` 帧布局（取得精确 `frame_bytes(f)`）后，沿 $f$ 的静态调用闭包图执行 Tarjan SCC + 逆拓扑 DP：

1. **完整纳入 `flurry_rt` 原子 CGU**：`IirUnit` 与 `FlowIR` 降级所引用的 `flurry_rt` 原语（如 `u128` 算术、`memcpy`、`stack_probe`）均以一等原子参与调用边，绝不视为不透明黑盒。
2. **OSDC 边界截断规则（Proposal 0004 §4.2）**：
   - 当调用边属于**未在本函数闭包内处理的 `EffectAbi.capturing` 或 `EffectAbi.async_request` perform** 时，**立即截断**该边的下游遍历（外层 handler 运行在独立宿主栈 `S0` 上）；
   - 仅在本调用点计入该 `perform` 在协程栈 `S` 上的保存开销：
     $$\text{suspend\_cost}(s) = \text{align}_{16}\!\left(64 + \text{args\_ret\_slot\_bytes}(s) + 32\right)$$
3. **OSDCU `Drop`-on-`S0` 豁免规则（Proposal 0004 §3.5 / §4.2）**：
   - `IirUnit` 中的冷态展开 `Drop` thunk（仅通过 `DropNode.thunk` 在 `S0` 上调用的清理边）**不加入**协程栈 `S` 的静态调用闭包；
   - 正常路径显式释放的局部 `Drop` 调用仍按普通调用边计入；但仅作用于展开路径的清理链不消耗 `BoundedStackPool` 槽位。
4. **精确无界判定（仅 4 类真无界条件）**：
   - 闭包内存在非平凡 SCC（直接或互递归环）→ `StackBoundKind.unbounded_recursion`；
   - 存在无静态栈界标注的动态派发（`dyn_call` / `call_indirect`）→ `StackBoundKind.unbounded_dynamic`；
   - 调用了无栈界契约的外部 `^attrs.abi(.c)` 函数 → `StackBoundKind.unbounded_extern_c`；
   - 任一普通直接被调函数自身为 `unbounded_*` → 向上传播。
5. **闭合计算公式**：
   $$\text{bounded\_stack\_bytes}(f) = \text{frame\_bytes}(f) + \max\!\left(\max_{g \in \text{direct}(f) \cup \text{rt}(f)} \text{bounded\_stack\_bytes}(g),\;\max_{s \in \text{osdc\_trunc}(f)} \text{suspend\_cost}(s)\right)$$

### 7.4 单调上界契约（Monotonic `CertifiedBound`）与 Early Cutoff

```flurry
-- 签发后写入 CguProduct.header.contracts 并锁定在 CguFactsTable 中
pub fn enforce_monotonic_bound(
    actual_frame_bytes: u32,
    certified: ?u32,
    push_cap: ?u32,
) -> !ReflectErr u32
{
    var effective_cap: ?u32 = certified;
    if push_cap is cap? do {
        if effective_cap is prev? do {
            effective_cap = cap.min(prev);
        } else {
            effective_cap = cap;
        }
    }
    if effective_cap is bound? do {
        return error ReflectErr.BoundExceeded while actual_frame_bytes > bound;
    }
    actual_frame_bytes
}
```

- **不可逆单调约束**：任何被前端反射读取过的 `frame_bytes` 一旦签发即固化为 `HydrationContract.certified_max_frame { bound_bytes }`；后续任何中端内联、寄存器分配或水合期 IPRA/重排只允许满足 `actual_frame_bytes <= bound_bytes`；超界候选直接回退或报 `E8332`。
- **Early Cutoff 防重编扩散**：若函数 `worker` 修改内部实现后重新计算出的 `actual_frame_bytes` 小于或等于调用方已读的 Push 上界（如 `require_bounded_stack_bytes(worker, 1024)`），`DepGraph` 判定该约束依赖结果未变，直接 Early Cutoff，不重编调用方。
- **单轨共享缓存**：`luna check` 与 `luna build` 共享同一套 `ensure_cgu_facts` 查询与 `.flcgu` 磁盘事实表，消灭前后端双轨估算漂移。

---

## 8. M1 逐文件实施清单与 Stage-0 验证计划

### 8.1 逐文件实施清单（M1）

| 序号 | 文件路径 | 动作 | 核心交付内容 |
|---|---|---|---|
| 1 | `docs/comptime/official-attribute-keys.md` | 更新 | 登记全部 12 个新增 `__flurry_pipeline_*` / `__flurry_codegen_max_frame` / `__flurry_naked` 官方键与合并语义 |
| 2 | `library/attrs/{bindings.fl, lib.fl, compilation/mod.fl, pipeline/mod.fl, codegen/mod.fl}` | 更新/新建 | 绑定 `List`；新增 `attrs.compilation.project`、`attrs.pipeline.*`、`attrs.codegen.{max_frame, naked}` |
| 3 | `compiler-neo/base/src/diag_codes.fl` | 更新 | 新增 `E8301..E8349` 诊断码常量 |
| 4 | `compiler-neo/fcu/src/{anal_unit.fl, wait_graph.fl}` | 更新 | 新增 `AnalUnitKind.cgu_facts = 24u16`、`from_word` 阈值升级至 `25u16` 与 `WaitGraph` 诊断文案 |
| 5 | `compiler-neo/elab/src/infra_attrs.fl` | 更新 | 扩展 `pipeline_attributes` 为完整 `ResolvedPipelineAttrs`（支持 `fn`/`static`/`mod`、有序追加键、互斥路由 `E8301`、单调 `max_frame` `E8306`） |
| 6 | `compiler-neo/iir/src/{cgu.fl, pipeline.fl, lib.fl}` | 重构 | 移除 `decl_idx / 256` 分桶，输出确定性原子 `IirUnit` 列表与 `has_capturing_continuations` |
| 7 | `compiler-neo/pipeline/{package.fl, README.md, src/*.fl}` | 新建 | 落地 14 个核心模块（`ids`、`errors`、`atom`、`attrs_plan`、`target_spec`、`compliance`、`stage_dag`、`cache`、`plugin_bridge`、`product`、`hydration_ir`、`reflection`、`display`、`tests`） |
| 8 | `compiler-neo/backend_llvm/src/{legacy_bucket.fl, backend.fl}` | 新建/更新 | 内部吸纳 256-decl 分桶水合适配器，对外暴露标准 `luna_pipeline` 叶子适配器 |
| 9 | `compiler-neo/driver/src/{codegen.fl, pipeline_session.fl}` & `compiler-neo/package.fl` | 更新 | 将 `pipeline` 注册入工作区 DAG，切线至“原子 CGU → Pass DAG → 过渡 LLVM 水合” |

### 8.2 Stage-0 验证与门禁矩阵（严守防 OOM 纪律）

所有构建、格式化与测试均使用 **Stage-0（`./target/release/luna`）** 与 `-j 4` 上限、显式 `timeout 600`（绝不直接运行裸 `cargo`）：

1. **格式与类型门禁**：
   - `timeout 600 ./target/release/luna fmt --check compiler-neo/pipeline compiler-neo/iir compiler-neo/backend_llvm compiler-neo/driver`
   - `timeout 600 ./target/release/luna check library/attrs --sysroot library -j 4`
   - `timeout 600 ./target/release/luna test compiler-neo/pipeline --sysroot library -j 4`
2. **核心单元与拒绝例覆盖**（`compiler-neo/pipeline/src/tests.fl`）：
   - **Niche 尺寸断言**：`Type.size_of(?DomainId) == 2usize`、`Type.size_of(?CguAtomId) == 4usize`、`Type.size_of(?HydrateNodeId) == 4usize`、`Type.size_of(?HydrateGroupId) == 2usize`、`Type.size_of(?DialectId) == 2usize`；非法最高位输入返回 `null`。
   - **属性合并与拒绝例**：`package -> mod -> item` 叠加顺序与 `augment_hash` 确定性；同一声明双路由报 `E8301`；非法锚点报 `E8302`；非 2 的幂对齐报 `E8305`；子声明放宽父 `max_frame` 报 `E8306`。
   - **Pass DAG 与分叉**：`1 -> N` `multiversion` 分叉重投递；`threads = 1` vs `threads = 4` 输出比特一致；修改单函数仅使 1 个 `CguAtomKey` 缓存失效。
   - **水合图与 Lisp S-Expression `Display`**：单文件（`embed`）与多文件（`sidecar` + 3 `emit`）图校验、环检测报 `E8340`、转义字符/嵌套结构 S-expression 快照稳定性验证。
   - **双向反射与 `CertifiedBound`**：跨函数无环单飞查询通过、`f -> frame_bytes(f)` 触发 `WaitGraph` 报 `E9001`、OSDC `Capturing`/`Async` 截断与 `Drop`-on-`S0` 豁免数值测试、超界帧回退/报 `E8332`、`FactFlightGuard` 漏释放编译期拒绝。
   - **自定义分配器路径**：使用受限自定义 `Allocator` 验证 `HydrationGraph.add_node` 在 OOM 时返回 `AllocErr.OutOfMemory` 且不留下列长错位。
3. **M1 全量集成验收门禁**：
   - `compiler-neo` 全部 1,482+ 既有测试与 Stage-1 自举构建跑在“原子 CGU → `luna_pipeline` Pass DAG → `backend_llvm` 内部水合”上 100% 绿灯；
   - 单函数热编辑增量测试验证仅重编 1 个原子 CGU。
