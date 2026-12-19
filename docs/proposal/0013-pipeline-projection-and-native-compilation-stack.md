# Proposal 0013 — Pipeline Projection 与零 LLVM 新世代编译栈：原子 CGU、FlowIR、前沿 MachIR、增量水合与后端反射（一期规格）

2026-12-20 · 架构提案（一期规格） · 面向纯 Flurry 自举编译器 [`compiler-neo`](../../compiler-neo/README.md) 在 `IirUnit` 之后的完整编译栈，统一收口 [Pipeline Projection 规范](../pipeline-projection/index.md)、[FCU 终态架构](../compilation/fcu-architecture/00-overview-and-roadmap.md) 以及 Proposals [0001](0001-posterior-superoptimization-and-rule-packages.md)–[0008](0008-simd-superoptimization.md)、[0012](0012-ho-dosl-nir-verification.md)。

**总定位与两期边界**　本提案规划 Flurry 彻底取代 LLVM、在架构上全面超越 MLIR 的全链路纯 Flurry 新世代编译栈。工程推进划分为两期：

- **一期（本提案全量覆盖）**：在 `compiler-neo` 中建成从 `IirUnit` 到最终产物的完整零 LLVM 原生编译栈——**原子 CGU → 属性驱动的 Pipeline 映射与叠加挂载 + Typed Pass DAG → 唯一中端 `FlowIR`（RVSDG + 显式资源/效应边 + E-Graph/Statewalk DP + SPL-PCSP + Cursor 调度）→ 双档前沿 `MachIR`（TPDE 极速单遍 / SPL+SSA弦图+有界联合求解）→ 自研并行·增量·流式三路径水合链接器 → CGU 原生 `flurry_rt` → 前端双向单飞后端反射与单调上界契约 → 第三方方言/Pass/规则/调度扩展协议**；首个完整打穿目标为 **Linux `x86_64` 原生 + `target_wasm`（同时自举编译 Tier-1 插件）**，`backend_llvm` 降格为对拍预言机直至退役。
- **二期（待一期落地验收后另定）**：基于一期预留的无阻塞多域与水合原语，展开完整异构硬件后端生态（`target_ptx` / `target_spirv` / `target_wgsl`、`target_ebpf` 与 SPO 单源码自动切分及反向探针水合、`target_aarch64` / `target_riscv64` 与 Mach-O/PE 零工具链交叉水合等）。一期不提前把二期硬件细节写死，避免束手束脚。

---

## 一、一期硬性验收指标

| 指标维度 | 对比基线 | 一期硬性目标 | 验收范围与纪律 |
|---|---|---|---|
| **1. `debug`（`-O0`）编译速度** | 同机 `LLVM -O0`（含后端发射 + 系统链接器） | **快 $\ge 20\times$**（冷启动后 IIR 后端 + 水合链接 $\ge 20\times$；热增量单函数修改达毫秒级原地/局部水合） | 以 `compiler-neo` 17 包自举、`packages/json_kit_neo` 与 6 包 sysroot 为统一标尺；剥离前端复用缓存，同时测全量冷启动与单函数热增量。 |
| **2. `max-opt` 产物运行性能** | 同机 `LLVM -O3 --native-target` | **综合基准集平均快 $\ge 5\%$；极限/热点靶场场景快 $\ge 20\%$**（不以牺牲栈帧上限或内存安全为代价） | 覆盖固定基准矩阵：`std.text.utf8`、`json_kit_neo`（极限热点靶场）、`compiler-neo` 自举自身编译负载、以及通用容器/算术/状态机基准（综合基准集）；分别报告“默认 `max-opt`”与“挂载后验规则包”两档实测，严禁 cherry-pick。 |
| **3. 链接水合内存伸缩性** | 传统链接器在 Chromium 级工程下动辄 30–60 GiB RSS 导致 OOM | **原生支持有界内存流式水合路径（`--hydrate-mem-budget`）**，峰值 RSS 与总代码/调试体体积解耦 | 除并行与增量路径外，流式路径使超大规模工程在普通 8–16 GiB 内存机器上稳定完成链接（含 GC、哈希 ICF、IPRA、Ext-TSP 与分离/流式 DWARF）。 |
| **4. 全链路零外部后端依赖** | 依赖 `libLLVM`、`cc`/`ld`/`crt*.o`、`libcompiler_rt.a` | **纯 Flurry 工程构建 100% 零 `libLLVM`、零系统 `cc`/`ld`/`crt`、零外部 `compiler-rt`** | 完成 Stage-1 → Stage-2 → Stage-3 零 LLVM 自举固定点验证；C FFI 仍通过兼容外部 `.o`/`.a`/`.so` 导入器支持。 |
| **5. 完整适配 Flurry 语言契约** | `LLVM` 下保守估算/metadata 绕路 | **100% 原生承载**：HO-DOSL、P0–P5、`Once`/Drop、分离的 `!E` 与 `#Eff`（零 TLS OSDC + 协作异步链）、`BitVec<N>`、`pattern enum`、属性驱动管线映射与叠加、后端单飞反射（如 `bounded_stack_bytes`）与第三方扩展协议 | 全量语言回归 + 1M `BoundedStackPool` 协程实测 + 第三方方言/规则包/单多文件水合端到端验收；与 `backend_llvm` 执行三方 differential testing（`TPDE == max-opt == LLVM` 行为等价）。 |

---

## 二、为什么必须取代 LLVM 并超越 MLIR：Flurry 的零历史包袱红利

LLVM 与 MLIR 受限于 C/C++ 历史语义与工程包袱，在六个结构层面与 Flurry 根本冲突；反过来，Flurry 的前端与语言设计天然消除了这些历史包袱：

| 结构维度 | LLVM / MLIR 的历史包袱 | Flurry 零历史包袱的先发优势 |
|---|---|---|
| **控制流结构** | 允许任意 `goto` 与不可约循环，迫使中后端长期停留在平铺 CFG + 迭代不动点 + 树宽/路径宽启发式近似 | **无任意 `goto`**；`IirUnit` 与 `FlowIR`（RVSDG）天生就是一棵 **SPL（Series-Parallel-Loop）文法分解树**，零额外图分解成本即可直接驱动 $O(n)$ 活跃分析、LOSPRE 与 SPL 文法 DP 寄存器分配 |
| **值与位语义** | `undef` / `poison` / `nsw` / 弱别名污染所有重写与超优化，导致形式化验真举步维艰 | **零 `undef` / 零 `poison`**；精确 `BitVec<N>` 与完备 `pattern enum` 编码域与 SMT 位向量语义 1-to-1 对齐 |
| **副作用与别名** | 单一粗粒度全局堆状态导致别名分析脆弱、MLIR `One-Shot Bufferize` 痛苦不堪、有副作用 E-Graph 提取被迫调用慢速 ILP | **HO-DOSL `separated` 内存视图 + `Once` 仿射所有权 + P0–P5 纯度 + 显式效应行**，直接把粗状态边切碎为细粒度线性令牌，将 OOPSLA '26 `Statewalk DP` 的 `statewalk width` 压至极低 |
| **方言与元编程** | TableGen + 数十个互相转换的弱类型 C++ 方言 + 外挂 Transform Dialect 脚本 | **强类型单核 `FlowIR`** + Flurry 原生 `BitVec` / `pattern enum`（取代 TableGen）+ `Exo 2` 风格用户态 `Cursor` 调度库（取代 Transform Dialect） |
| **编译粒度与链接** | 为摊薄 LLVM Module 成本强行把 256 个函数打包；后端吐 `.o` → 外部 `ld` 全量载入反解析 `.o`（大工程极易 OOM）+ 处理 C `.a` 归档顺序与弱符号 | **单函数/单数据原子 CGU** + 零 `.o` 往返的分节 `mmap` DOD `CguProduct` + 无弱符号/归档包袱的 **并行 · 增量热补丁 · 有界内存流式三路径水合链接器** |
| **运行期与后端反射** | 外部不透明 `libcompiler_rt.a` + 黑盒 LLVM 帧布局，前端只能靠估算猜栈帧上限 | **按需原子 CGU 化的 `flurry_rt`** + 单飞 `MachIR` 帧布局反射 + 水合期不可突破的**单调上界契约（`CertifiedBound`）** |

---

## 三、全局统一架构：三层 IR、两级优化作用域与四阶段主干

整个后 IIR 编译栈严格收口为 **4 个正交阶段、3 层 IR（中端仅唯一 1 层）、2 个优化作用域**，彻底杜绝多层冗余 IR 与概念重叠：

```mermaid
flowchart TD
    FCU["Fcu 前端与单态化队列 (接口先行 / HO-DOSL / 验证摘要已冻结)"] --> ATOM["阶段 1: 原子 CGU 分化 (CguAtomKey = DomainId + EntryRole + AtomKind + PhysicalCodegenKey)"]
    ATOM --> DAG["阶段 2: 入口路由与 Typed Pass DAG (单 CGU 并行 / 内容寻址缓存 / 支持 1->N 分叉)"]

    DAG --> FAST["debug / -O0 快路: IirUnit -> FlowIR -> TPDE 单遍融合编码 (比 LLVM -O0 快 >=20x)"]
    DAG --> OPT["max-opt 极致路径: IirUnit -> FlowIR (内联/RVSDG/SPL-PCSP/E-Graph+Statewalk) -> MachIR (SPL/SSA弦图/Unison/DDG调度)"]
    DAG --> WASM["target_wasm 路径: FlowIR (结构化 RVSDG) -> Wasm32 (自举编译 Tier-1 插件)"]
    DAG --> LLVM["过渡对拍路径: IirUnit / FlowIR -> backend_llvm (普通过渡叶子)"]

    FAST & OPT & WASM & LLVM --> PROD["阶段 3: 脱水制品 CguProduct (类型化分档载荷 + 导出/导入符号 + CertifiedBound + BB布局元数据)"]
    PROD --> REFL["前端双向单飞反射通道 (ensure_cgu_facts -> 精确帧上限/指标回传 comptime 并锁定上界契约)"]
    PROD --> HYD["阶段 4: 自研并行·增量·流式水合图 Hydration Graph (Merge / Embed / Sidecar / ExtractMeta / Bridge)"]
    HYD --> OUT["最终交付 HydrationManifest (单一可执行文件 / 多文件 Bundle / 分离调试 / 插件 / 伴随产物)"]
```

### 核心概念的唯一无歧义定义

1. **Pipeline**：一个原子 CGU 从 `IirUnit` 经由其入口（`Entry`）走过 Pass DAG 直至产出脱水制品并参与水合的完整路径。
2. **三层 IR 的严格分工（中端只有唯一 `FlowIR`）**：
   - **`IirUnit`（已有）**：前端冻结语义锚点，非 SSA，零目标/优化耦合；
   - **`FlowIR`（唯一中端 IR）**：**RVSDG + 显式细粒度线性状态/效应/纯度边 + Nesting Tree**。所有中端变换——**第三方新方言、内联前 RVSDG 重写、跨 CGU 内联、内联后重写、SPL-PCSP（LOSPRE）、`Exo 2` Cursor 调度、以及挂载在纯/细状态子图上的 E-Graph 饱和视图**——全部统一发生在 `FlowIR` 上，绝不引入第二套中端 IR；
   - **`MachIR`（统一后端 IR）**：**全程保持 SSA 至寄存器着色完成后的扁平 DOD 机器级 IR + 扁平 CSR 依赖图**（Debug 档则由 `TPDE` 直接从 `FlowIR` 单遍直出机器码，不构造重型 `MachIR`）。
3. **两级优化作用域的物理红线**：
   - **Pass DAG 内优化**：视野为**单 CGU + 只读拉取的冻结摘要（`InlineSummary` / `FnVerificationSummary`）**，100% 无锁函数级并行与精准单原子缓存；
   - **水合层优化（Hydration Opt）**：视野为**全域 / 多 CGU / 跨管线**，负责跨函数死代码裁剪（GC）、并行 ICF、自底向上 **IPRA（跨函数寄存器分配）**、零反汇编 **`Ext-TSP` 全程序热冷布局**、缓存感知数据排布与跨域裁剪。

---

## 四、核心机制一：原子 CGU 与多域映射模型

### 1. 从 256-decl 分桶进化为编译原子（对接 `compiler-neo/iir`）

当前 [`compiler-neo/iir/src/cgu.fl`](../../compiler-neo/iir/src/cgu.fl) 中的 `CguUnit` 按 `(pkg, module, decl_idx / 256)` 聚合 `Vec<IirUnit>`，仅为迁就 LLVM。一期将其彻底拆解：

- **`luna_iir` 只生产原子 CGU**，每个原子由确定性 `CguAtomKey` 唯一标识；
- 原 256-decl 分桶下沉为过渡期 `backend_llvm` 内部水合适配器的局部打包细节，中前端零感知。

```flurry
use luna_base.{DeclId, Digest128, Digest256, SymId}
use luna_iir.keys.PhysicalCodegenKey;

pub enum AtomKind {
    fn_unit,          -- 单态化函数 / 入口 / DropGlue / 闭包 Thunk / flurry_rt 原语
    data_unit,        -- immutable static (.rodata) / static var / 常量表 / 设备全局或 Map（二期）
    table_unit,       -- dyn Trait VTable / OptionCase witness / 反射与 OSDC 帧表
    synthetic_unit,   -- 极简 _start / CPUID 多版本分发壳 / DAG 1->N 分叉子原子 / 水合桥接桩
}

pub enum EntryRole {
    normal_fn,
    domain_entry(SymId),
    domain_helper,
    rt_primitive,
    data_blob,
    split_child(u32),
}

pub struct CguAtomKey {
    pub domain: DomainId,                -- 目标管线域身份（一期含 host.native / wasm.plugin / llvm.oracle）
    pub role: EntryRole,
    pub kind: AtomKind,
    pub augment_hash: Digest128,         -- 该原子生效的管线叠加属性指纹（规则包/Pass/调度/段/档位覆写）
    pub physical: PhysicalCodegenKey,    -- 沿用物理 ABI 去重键（保留 DefaultAllocator 零槽不变量）
}
```

### 2. 属性驱动的 Pipeline 映射与叠加挂载（声明走哪条管线 + 往管线上加什么）

在 Flurry 中，**函数（`fn`）、全局变量（`static` / `static var`）、模块（`mod`）与数据/类型声明**均通过官方属性（`^attrs.*` 封装底层 `__flurry_*` 键）完成两件正交配置，且**无需为给某个声明多挂规则或 Pass 就重造一条新 Pipeline**：

1. **第一层——主 Pipeline 路由属性（选走哪条管线）**：
   - `^attrs.compilation.project(protocol)`（以及领域封装如 `^wasm.export`、二期 `^cuda.global` / `^ebpf.map`）：将 `fn`、`static` 或 `mod` 映射到指定 `DomainId` + `EntryRole` + 主 Pass DAG。未标注时默认归属当前包的 Host Pipeline。
   - **严守“接口先行”红线**（[declarations-and-interfaces.md](../pipeline-projection/declarations-and-interfaces.md)）：公开类型接口在前端由签名、属性与必要 `comptime` 输入一次性确定，绝不等待后端。
2. **第二层——Pipeline 叠加属性（往已选 Pipeline 上加哪些东西）**：
   - 可独立叠贴在任意 `fn`、`static` 或 `mod` 上，在所选主 Pipeline 的 Pass DAG 锚点与水合分组上声明式增量挂载：
     - **挂载规则包**：`^attrs.pipeline.with_rules(pkg)` —— 向该原子（或模块闭包）的 `FlowIR`/E-Graph 阶段注入指定后验超优化规则包；
     - **挂载自定义 Pass**：`^attrs.pipeline.with_pass(anchor, pass)` —— 在标准 DAG 锚点（`.after_iir` / `.before_inline` / `.after_inline` / `.before_isel` / `.post_ra`）插入第三方或工程自定义 Pass；
     - **挂载 `Exo 2` 调度策略**：`^attrs.pipeline.schedule(cursor_fn)` —— 对指定函数/循环应用可复用用户态调度库；
     - **局部求解/优化档位与多版本化**：`^attrs.pipeline.profile(.max_opt)`、`^attrs.pipeline.joint_ra_sched(.bounded_unison)`、`^attrs.pipeline.multiversion([.avx512, .avx2, .scalar])`；
     - **节区、段归属与水合分组标签（对 `fn` 与 `static` 同等一等支持）**：`^attrs.pipeline.hydrate_group(.plugins)`、`^attrs.pipeline.section(".rodata.hot")`、`^attrs.pipeline.align_section(64usize)`，直接决定该原子最终被哪一个水合 `Merge` 节点消费及落盘段位。
3. **作用域继承、合并序与缓存确定性**：
   - 贴在 `mod` 上的路由/叠加属性自动被子声明继承；声明级同名路由覆写父模块，叠加属性按“包配置 → 模块 → 声明（书写顺序）”有序追加合并；
   - 所有最终生效的叠加项规范哈希为 `CguAtomKey.augment_hash`，任何挂载项变更均精准触发受影响原子 CGU 与水合节点失效。

```flurry
-- 示例：通过属性同时控制全局变量与函数“走哪条 Pipeline”以及“往管线上叠加什么”
^attrs.pipeline.hydrate_group(.core_runtime)
^attrs.pipeline.section(".rodata.utf8_tables")
static UTF8_FALLBACK_TABLE: Array<u8, 256usize> = ...;

^attrs.pipeline.with_rules(utf8_opt_x86)
^attrs.pipeline.with_pass(.after_inline, json_scan_lift)
^attrs.pipeline.multiversion([.avx512, .avx2, .scalar])
pub fn validate_utf8_hot(bytes: Slice<u8>) -> bool { ... }

^wasm.export
^attrs.pipeline.profile(.max_opt)
^attrs.pipeline.hydrate_group(.opt_plugin)
pub fn custom_egraph_strategy(snapshot: Slice<u8>) -> !PassErr Vec<u8> { ... }
```

### 3. 四条依赖传播路径与跨目标共享 Helper 规则

1. **显式声明投影**：由上述主路由属性确立根入口原子（支持 `fn`、`static` 及聚合声明）。
2. **依赖闭包自动分化**：普通无属性 helper（以及被引用的普通 `static`）沿实例化依赖图自动继承调用者的 `DomainId`；同一 helper 同时被 Host、Wasm（及二期 GPU/eBPF）使用时，自然分化为多个独立 `CguAtomKey`，各自走独立 Pass DAG 与独立缓存键。
3. **非函数实体原子化**：`static`、`VTable`、`OptionCase` 与 `flurry_rt` 原语均作为一等原子进入集合，受同样的属性节区/水合分组控制，统一参与水合符号消解。
4. **DAG 内 1→N 分叉**：支持单个源 CGU 在 Pass DAG 节点中裂变为多个子 CGU（如 `multiversion` 属性自动分叉为 `[AVX512, AVX2, Scalar, DispatchStub]`；二期 SPO 切分为 `[EbpfSampler, HostObserver]`）并重新投递回调度器。
5. **跨目标布局与 `build` 不变量协同**：
   - `build` 始终遵循源码归属与**默认指 Host Pipeline** 的既定规则；
   - `IirUnit` 保留逻辑 `TermId.ty_usize` / `ty_isize` 与逻辑字段投影 `ptr_field(idx)`，不在前端提前按 Host 写死字节偏移；
   - 每个 `DomainId` 持有不可变 **`TargetLayoutSpec`**（指针位宽、字节序、对齐、地址空间、支持 intrinsic 集），各域 Pass DAG 第一跳固定执行 **`ComplianceGate`（目标合规门禁）**：验证闭包不含禁用的宿主操作/未知 intrinsic/不兼容的已固化 Host 布局，通过后按该域 `TargetLayoutSpec` 物化具体偏移与位宽。

---

## 五、核心机制二：唯一中端 `FlowIR`、E-Graph 融合、SPL-PCSP 与第三方扩展

### 1. `FlowIR`：扁平 SoA RVSDG + 细粒度状态边 + Nesting Tree

`FlowIR` 是取代 LLVM 中端并超越 MLIR 的唯一中端载体，全结构采用与 `luna_pool` / `luna_body_ir` 同构的 DOD 扁平 `u32` 数组（零指针树，支持直接 `mmap` 快照与内容哈希）：

- **结构化区域节点（原生即 SPL 文法分解树）**：
  - `Seq`（串行 $\otimes$）、`Gamma`（条件分支 / `DecisionDag` 多路判别 $\oplus$）、`Theta`（尾条件结构化循环 $^\circledast$）、`Lambda`（函数/闭包区域）、`Handle`（代数效应与错误行边界）。
  - 结构化控制流一直保留到 `MachIR` / 目标发射前——既让循环与分支优化极度简洁，又让 `FlowIR -> target_wasm`（及二期 SPIR-V/WGSL）近乎 1-to-1 无损直译。
- **细粒度线性状态/效应边（由 HO-DOSL 驱动）**：
  - 继承前端 `FnVerificationSummary` 与 HO-DOSL `separated` 事实，将不重叠内存区域、局部栈槽、只读常量、`volatile`、代数效应令牌与 `system()` I/O 拆分为**彼此独立的线性状态边**；
  - 彻底消灭 MLIR 脆弱的 `One-Shot Bufferize`：依托 `Once` 所有权与独立状态边，原地复用、栈提升、无别名加载重排与 I/O 合并全部成为局部图变换。
- **Nesting Tree 作用域追踪（PLDI '26 *SSA without Dominance*）**：
  - 用基于自由变量的嵌套树（Nesting Tree）替代传统 CFG 支配树，对高阶闭包与零 TLS OSDC 续体实现 $O(n \log n)$ 轻量维护，无需为每次高阶变换重算支配边界。
- **零 `undef` / 零 `poison`**：所有算术显式区分 `checked` / `wrapping` / `saturating` 与显式 trap/error 边，保留完整 `BitVec<N>`、`pattern enum` 编码域与 P0–P5 纯度标签。

### 2. 跨 CGU 按需内联与“内联后重写”

- **里程碑只读导入（Milestone Read-Only Import）**：
  - 每个函数 CGU 完成早期 `FlowIR` 规范化后，冻结发布一份不可变 **`InlineSummary`**（指令代价、纯度、`^attrs.compilation.inline_mode` 标记、以及满足内联预算时的紧凑只读 `FlowIR` 切片，带独立 `inline_summary_hash`）；
  - 调用方 CGU 在 Pass DAG 的 `InlinePass` 节点上单飞只读拉取被调方 `InlineSummary`，同时把 `callee.inline_summary_hash` 写入调用方缓存依赖键；
  - **在 RVSDG 上内联只需将 `Lambda` 体直接替换 `Apply` 节点**——零基本块拆分、零 Phi 修复！
- **内联后重写仍在 `FlowIR` 完成**：内联打通了跨函数边界（例如 `std.simd` + `BitVec` 切片 + `json_kit_neo` 字节分类融合成同一片热区域），随后直接在**同一份 `FlowIR`** 上无缝触发内联后结构重写、模式自动机提升、扫描循环向量化与 E-Graph 饱和。
- **彻底瘦身现有 `fcu_iir` / `backend_llvm`**：目前散落在前端/发射器中的 `opt_inline_effects`、`opt_bitvec`、`opt_scan`、`match_dag`、`digit_chunk`、`str_match` 全部收编为 `FlowIR` 上可独立测试与复用的标准 Pass。

### 3. 双档 E-Graph 融合与 `Statewalk DP` 提取

E-Graph **不是**第二套中端 IR，而是直接内嵌在 `FlowIR` 上的等式饱和视图（借鉴 `eqsat` 零序列化嵌入思路，规避跨 IR 编解码税）：

| 档位 | 饱和与提取机制 | 理论依据与 Flurry 协同 |
|---|---|---|
| **常规 / `-O1` 档** | **无环仅追加 `ægraph`** + 定向规范化规则 | EGRAPHS @ PLDI '23（Cranelift）：近似线性时间、无破坏性 `rebuild()`，快速消去常见冗余与代数化简 |
| **`max-opt` / 规则包档** | **有界 `egglog` + `Slotted E-Graphs` + `Statewalk DP` 提取** | ① **PLDI '23 `egglog`**：将 `BitVec` 范围、完备 `pattern enum` 域、HO-DOSL `separated` 与代数重写同步不动点求解；<br>② **PLDI '25 `Slotted E-Graphs`**：将 RVSDG 区域参数、循环归纳变量与 OSDC 绑定器作为一等槽位，彻底消灭 $\alpha$-等价指数拷贝；<br>③ **OOPSLA '26 `Statewalk DP`**：针对有副作用 RVSDG 的免 ILP 多项式级提取——因 HO-DOSL `separated` 已把状态边切细，**`statewalk width` 天然极小**，在数毫秒内按微架构代价模型提取全局最优图 |

- **SMT 等价验真与基准兜底**（承接 [0001](0001-posterior-superoptimization-and-rule-packages.md) / [0007](0007-bitvec-and-matching-automata.md) / [0008](0008-simd-superoptimization.md)）：
  - 所有后验超优化重写规则必须满足 $P(x) \Rightarrow \text{defined}(\text{rhs}, x) \land \text{rhs}(x) = \text{lhs}(x)$，由 SMT 求解器核验并签发 `ProofCert` 后方准入池；
  - 任何区域必保留基准降码（Reference Lowering）；搜索超预算或 Unknown 时安全回退，绝不引入未定义行为。

### 4. SPL-PCSP 统一中后端优化框架

直接利用 `FlowIR` 原生即 **SPL 文法分解树** 的结构红利（`arXiv:2507.16660` / ASPLOS '25 / OOPSLA '23），同一套树上两遍 DP 引擎通吃多项经典优化：
- **$O(n)$ 非迭代数据流分析**：活跃变量、可达定义、逃逸与常量传播沿 SPL 树两遍算完；
- **LOSPRE（生命周期最优推测部分冗余消除）**：在固定小域下以 $O(|G|\cdot |D|^6)$ 消除跨分支/跨循环冗余计算，同时**严格禁止盲目外提拉长寄存器生命期**（根治 LLVM LICM 把热点循环寄存器撑爆导致狂 spill 的老大难问题）；
- **分支调度与 `^cold` 自动外提**：依据 P0–P5 纯度安全重排守卫、合并公共错误续点、将冷错误/转义/清理路径外提至 `.text.cold`，把热路径压进 32 KB L1 I-Cache。

### 5. 第三方四类扩展协议（强类型单核 + `Exo 2` Cursor + 三层沙箱）

第三方生态包无需修改编译器内核、无需维护 TableGen，通过 **4 个正交扩展面**介入新编译栈，执行信任模型严格对齐 [Proposal 0002](0002-meta-runtime-invoke-and-layered-execution.md)：

| 扩展面 | 第三方如何编写 | 安全与信任边界 |
|---|---|---|
| **1. 自定义方言（Dialect Vocabulary）** | 借鉴 **POPL '25 `MimIR`** 强类型核思路：用纯 Flurry `enum` + trait 在 `FlowIR` 注册新 Op 族，显式声明纯度上界、所需状态/效应边、输入输出类型约束与降码契约 | 编译器核静态校验每条方言 Op 不违反 `FlowIR` 线性状态与纯度单调性；严禁逃逸未检查任意类型 |
| **2. RVSDG 结构重写 & 用户态调度（`Exo 2` Cursor）** | 借鉴 **ASPLOS '25 `Exo 2`**，由 `meta.flow` 暴露极小 TCB 的 **`Cursor`** 抽象（安全修改 `Actions` + 性质查询 `Inspection` + 稳定句柄 `References`），支持第三方以普通 Flurry 库编写循环分块、融合、展开、向量化、分支重排与内联后重写策略 | 每个微原语由编译器核依据 HO-DOSL `separated` 与 P0–P5 纯度实时守卫等价性，合法性由极小 TCB 担保 |
| **3. E-Graph 后验超优化规则包** | 沿用 [0001](0001-posterior-superoptimization-and-rule-packages.md) 规则包形态，挂载于 `FlowIR` 的 E-Graph 节点，可附带目标微架构代价覆写 | **Tier 0**：纯声明式 `comptime` 规则 + 必过 SMT 验真（零外部代码执行）；<br>**Tier 1（默认插件）**：经 `target_wasm` 编译的 WASM 沙箱（零 WASI I/O、燃料/内存硬限额、内容哈希缓存）；<br>**Tier 2**：工程显式白名单授权的外部受信任进程（如离线 `z3`/`bitwuzla`） |
| **4. 自定义 Pass DAG 节点 / 目标后端 / 水合器** | 实现 `PipelinePass` / `TargetEmitter` / `Hydrator` 协议，通过平坦 DOD 快照交换 `FlowIR` / `MachIR` / `CguProduct` | 硬门禁：不得改写 `interface_hash`、不得突破已签发的 `CertifiedBound`、对 `verified` 函数仅允许内核校验或携带 `ProofCert` 的变换 |

---

## 六、核心机制三：双档前沿 `MachIR` 后端（打穿 20× Debug 与综合 +5% / 极限 +20% `max-opt`）

不试图用一套沉重的单通道后端同时讨好“极速编译”和“极致性能”。基于原子 CGU 与 Typed Pass DAG，我们在后端天然分流两条清晰路径：

### 1. `debug`（`-O0`）极速路径：借鉴 `TPDE`（CGO '26）——目标比 `LLVM -O0` 快 $\ge 20\times$

- **零二次降级、单遍融合出码**：
  - 跳过 `MachIR` 重型构图与所有多遍优化，直接消费轻量规范化后的 `FlowIR`；
  - 执行 **1 遍极轻预分析**（仅记录基本块顺序、值最后使用点与栈槽布局）+ **1 遍融合代码生成**（在单次遍历中同时完成快速指令选择、简单寄存器分配与原生 `x86_64` 字节流编码，以及行号调试表发射）；
- **为何能稳定突破 $20\times$ 红线**：
  - `TPDE` 在单线程消费 LLVM-IR 时已实测比 `LLVM -O0` 快 **8–24×**（且生成代码运行性能保持在 $\pm 9\%$ 内）；
  - 叠加 Flurry 的 **① 零 LLVM-IR 构造/解析税、② 原子 CGU 全核无锁并行、③ 零 `.o` 往返的 `mmap` `CguProduct`、④ `Wild` 风格毫秒级增量热补丁水合（免系统 `ld` 启动）**，冷/热编译速度相对 `LLVM -O0 + ld` 具备超过 20× 的结构性优势。

### 2. `max-opt`（`-O3 --native-target`）极致路径——综合平均快 $\ge 5\%$、极限场景快 $\ge 20\%$

#### A. 全程保持 SSA 的扁平 DOD `MachIR` 与四项前沿核心数据结构

1. **指令选择（告别 TableGen & SelectionDAG）**：
   - 采用声明式模式匹配 + 分相 E-Graph 规则，ISA 指令编码直接用 Flurry **`BitVec<N>` + `pattern enum` + `^attrs.packed.bit`** 编写，直接输出机器字节流（无外部汇编器）；
   - **ASPLOS '24 `Crocus` 风格模块化 SMT 验真**：借助 Flurry 零 `undef`/`poison` 语义，将每条标量/位向量指令选择规则自动翻译为 SMT-LIB 对照形式化 ISA 语义验证，纳入 CI 门禁；
   - **ASPLOS '24 `Isaria` / OOPSLA '26 `ACT` 路线**：面向 AVX2 / AVX-512 / BMI2 / PCLMUL（及二期 SVE/RVV/GPU），支持离线从 ISA 规格自动合成向量重写规则并冻结为已验证规则包。
2. **指令调度（解开“调度 vs 分配”相序死结）**：
   - 每个基本块/超块构建扁平 **CSR（Compressed Sparse Row）数据依赖图（DDG）**（边权包含真实延迟 + HO-DOSL 精化后的极稀疏内存/效应依赖）；
   - **Pre-RA 调度**：引入 **CC '22 图归约 + 寄存器压力感知调度**，动态追踪实时 `LiveCount` 与峰值压力，在不诱发多余 spill 的约束下隐藏长延迟指令；
   - **Post-RA 调度**：结合目标 CPU 微架构**发射端口/延迟保留表（Reservation Table）**填满流水线气泡。
3. **三档融合寄存器分配（全程保持 SSA 至着色后！）**：
   先在有意义的 SPL 结构边界（`Theta` 循环出入口、冷 `Gamma` 臂、跨调用点）做受控活跃区间分裂，然后按每个函数的实际边界压力与热度精确分流：
   - **快路与核心热循环（中低压力 / 轻度溢出）→ ASPLOS '25 SPL 文法分解 DP**：
     - 直接沿 `FlowIR` 继承的 SPL 树自底向上求解（`return` 与 `!` 错误早退的局部活跃集 $L=\emptyset$ 零维度开销；对多层带标签 `break` 设深度阈值）；
     - 无溢出区域直接微秒级求得**全局精确零 `mov` Coalescing 分配**；轻度溢出热循环在状态/Beam 预算内求最小代价 Spill + Coalescing；
   - **极核心小型热内核（体积小、热点极高，如内层 SIMD/编解码主循环）→ 有界 `Unison`（TOPLAS '19）联合求解**：
     - 在严格超时预算内把活跃区间切分、Coalescing、Spilling、重物质化与指令调度联合建模为单一约束求解问题，彻底消除相序损失，超时无缝回落至常规分配器；
   - **高压大函数兜底（超出 DP 预算）→ SSA 弦图解耦分配**：
     - 利用 **SSA 干涉图必为弦图（Chordal Graph）** 的数学性质，彻底解耦溢出与着色：① 沿支配/SPL 树跑 **Loop-aware Belady's MIN** 将所有程序点压力精准压至 $\le k$（溢出自动外推至循环外/冷路径）；② 近似线性时间完成**必成功的弦图 $k$-着色 + 偏好合并**（仅维护紧凑 `LiveSet` 位图，零邻接矩阵）；③ 最后一步执行 **Parallel Copy Lowering** 退出 SSA；
   - **全路径统一配备线性时间事后分配合法性校验器**（借鉴 `regalloc2` checker，杜绝分配器静默误编译）。
4. **代码与数据布局**：
   - 基本块结构化元数据随 `CguProduct` 进入水合层，由水合期统一执行 **ASPLOS '23 `Propeller` + `Ext-TSP` 块链重排** 与 **PLDI '22 缓存感知局部数据/栈帧排布**。

#### B. 达成综合 `+5%` / 极限 `+20%` 超越 `LLVM -O3 --native-target` 的六项量化来源

综合基准集平均 `+5%`、核心热点极限场景 `+20%` 并非靠单点微优化运气，而是 Flurry 端到端六项结构红利的叠加：
1. **领域高层语义保留 + 后验超优化规则包**：`pattern enum` 字节扫描自动提升为 AVX2/AVX-512 块扫描 + [0008](0008-simd-superoptimization.md) 单表 `vpmaxub+vpshufb` 合成 + `BitVec` `pdep`/`pext`/`pmaddubsw` 同余饱和，彻底消除 256B LUT 查表瀑布（实测核心扫描指令数降 2–8×）；
2. **HO-DOSL `separated` + P0–P5 零别名/零 `poison` 红利**：激进消除安全边界检查、冗余重读与跨纯段阻塞，释放 LLVM 因别名保守放弃的 SIMD 向量化与公共表达式复用；
3. **LOSPRE（SPL-PCSP）+ 三档精确/联合寄存器分配**：根治 `decode_json_raw` 等热点中因盲目外提与启发式分配引发的 35%+ 栈 spill 风暴与巨型栈帧；
4. **原生零 TLS OSDC 效应与自由私有调用约定 + 水合期 IPRA**：包内私有函数摆脱 C ABI 死板约定，自底向上收缩寄存器破坏集，消除大量无意义的 callee-saved 栈保存/恢复；
5. **自动 `^cold` 拆分 + 水合期全程序 `Ext-TSP` 块重排**：把热循环与热调用链压成高 fall-through 连续指令流，将代码体积与热工作集死死锁进 32 KB L1 I-Cache；
6. **CGU 原生 `flurry_rt` 全程内联与多版本特化**：`memcpy`/`memcmp`/`u128` 与 OSDC 切换原语直接内联进热循环并吃满 `--native-target` ISA 特性（AVX2 / AVX-512 / BMI2）。

### 3. 一期目标后端矩阵

- **`target_x86_64`（一期主战目标）**：完整覆盖 Linux x86-64（含基准标量、SSE2、SSSE3、PCLMUL、AVX2、AVX-512、BMI1/BMI2），支持 `TPDE` 极速档与 `max-opt` 极致档；
- **`target_wasm`（一期自举插件目标）**：`FlowIR` 结构化 RVSDG 直译 Wasm32，既可产出用户 Wasm 产物，又直接承担 **Proposal 0002 Tier-1 规则包/Pass 插件的自举编译**（无需 LLVM 生成 Wasm！）；
- **`backend_llvm`（一期对拍预言机）**：降格为普通叶子管线，用于全程三方 differential testing 与精确性能基准对拍，M4–M5 达标后退居可选外部包。

---

## 七、核心机制四：前端对后端属性的双向单飞反射与单调上界契约

直接解决 `meta.runtime.bounded_stack_bytes`（[Proposal 0004](0004-zero-tls-effect-abi-and-osdc-unwinding.md) `BoundedStackPool<slot_bytes>` 百万并发协程定槽）及更广泛的硬件/代码生成属性反射（函数帧上限、调用闭包总栈深、机器码体积，以及二期 GPU `shared_mem_bytes` / `register_count`、eBPF 512B 栈限），彻底消灭“前端靠估算猜栈帧、后端黑盒撑爆栈”的结构性漏洞。

### 1. 双向闭环：Pull 精确查询 + Push 预算约束

1. **Pull 精确单飞反射（`ensure_cgu_facts`）**：
   - 当 `comptime` / `elab` 查询某函数或闭包的机器属性（如 `bounded_stack_bytes(worker)`）时，向调度器发起单飞查询 `ensure_cgu_facts(target_cgu_key)`；
   - 调度器仅沿被查询目标的静态调用闭包（对协程严格遵守 Proposal 0004 规则：未处理的 `Capturing`/`Async` perform 处截断，OSDCU `Drop` 链转去 `S0` 不计入协程栈，且**完整涵盖按需拉取的 `flurry_rt` 原子 CGU**）执行轻量化 `FlowIR -> MachIR` 寄存器分配与真实栈帧布局，返回**机器级精确指标证书 `CguMetricCert`**；
   - **因果环检测**：直接复用 `Fcu` 现有的跨线程 `WaitGraph`。常规跨函数反射（如 `main` 反射 `worker` 来定 `BoundedStackPool<N>`）天然无环且结果内容哈希缓存；若出现真因果自引用环（`f` 自身类型/函数体依赖 `frame_bytes(f)`），`WaitGraph` 立即精准报环诊断。
2. **Push 声明式预算约束**：
   - 用户/库可显式施加预算契约（如 `require_bounded_stack_bytes(f, 1024)` 或 `^attrs.codegen.max_frame(512)`）；
   - 该预算作为 `HydrationContract.max_frame_bytes` 注入目标 CGU 的 Pass DAG，由寄存器分配器与帧布局器作为硬约束校验（并可用于打破需要自限定的边界环）。

### 2. 防漂移铁律：**单调上界契约（Monotonic Upper-Bound Invariant）**

- 任何曾被前端反射读取过的上界指标，一旦签发即作为不可变 **`CertifiedBound`** 写入该 CGU 的 `CguProduct.contracts`；
- 后续任何 Pass DAG 续段或水合期优化（如水合期内联、IPRA、重排）**只允许让真实栈帧保持不变或更小，严禁突破已签发的 `CertifiedBound`**；若某项激进优化会导致帧超出已签发上界，优化器必须拒绝该候选（或回退到满足约束的分配方案）；
- `luna check` 与 `luna build` 共享同一单飞 `ensure_cgu_facts` 查询与内容哈希缓存，彻底消除双轨漂移。

---

## 八、核心机制五：脱水制品、自研增量并行水合链接器与 CGU 原生 `flurry_rt`

### 1. 脱水 CGU 制品（`CguProduct`）

每条 Pass DAG 的终点提交一份扁平 DOD、可直接 `mmap`、内容寻址缓存的 `CguProduct`：

```flurry
pub enum ProductPayload {
    -- debug / 常规终结态：直接编码好的原生机器码段与重定位（零 .o 往返解析）
    native_sections {
        sections: Vec<SectionBlob>,          -- .text / .text.cold / .rodata / .data / .eh_frame
        bb_layout: Vec<BbLayoutEntry>,       -- Propeller 风格紧凑相对偏移基本块与权重表
        relocs: Vec<CompactReloc>,
        unwind: OsdcUnwindFragment,
        debug: ?DebugLineFragment,
    },
    -- max-opt 深度水合态：可选保留轻量冻结 MachIR，供水合期执行全域 IPRA / 跨函数布局后再一键编码
    frozen_mach_ir { bytes: Vec<u8> },
    wasm_module { bytes: Vec<u8>, imports: Vec<WasmImport>, exports: Vec<WasmExport> },
    llvm_bitcode { bytes: Vec<u8> },         -- 过渡期对拍载荷
    -- 二期预留扩展槽（异构设备 PTX/SPIR-V/WGSL、eBPF 片段、纯元数据制品）
    ext_blob { format: SymId, bytes: Vec<u8> },
}

pub enum HydrationContract {
    interface_match { expected: Digest128 },
    certified_max_frame { bound_bytes: u32 },      -- 单调上界契约：水合期严禁突破！
    layout_match { type_id: Digest128, bytes: u32, align: u32 },
    target_feature_gate { required_mask: u64 },
}

pub struct CguProduct {
    pub key: CguAtomKey,
    pub digest: Digest256,
    pub interface_hash: Digest128,
    pub payload: ProductPayload,
    pub exports: Vec<ExportedSymbol>,
    pub imports: Vec<ImportedRef>,
    pub contracts: Vec<HydrationContract>,
}
```

### 2. 五大水合原语与单文件 / 多文件统一发射

**水合图（Hydration Graph）** 是一张可由项目配置（`package.fl` / `build`）声明的有向无环图，末端可挂 **1 个或多个 `emit` 输出槽**，统一产出 `HydrationManifest`（涵盖单二进制自包含部署与多文件工程输出）：

| 水合原语 | 职责 | 一期核心落地 | 二期无缝衔接 |
|---|---|---|---|
| **`Merge`** | 收集同域 `CguProduct`，执行符号消解、水合期优化、节区布局与目标格式直出 | Host Linux ELF 可执行文件 / `.a` / `.so`、`target_wasm` `.wasm` 模块 | CUDA 多 Kernel 合并 1 份 Fatbin、SPIR-V/WGSL 模块、eBPF `.bpf.o`、Mach-O/PE |
| **`Embed`** | 将上游水合制品压入宿主只读段并回填符号地址/长度与入口表 | 嵌入 Wasm 插件 / 静态资源 / 内建规则包字节块 | 嵌入 CUDA Fatbin、嵌入 eBPF `.bpf.o`、嵌入协处理器固件 |
| **`Sidecar`** | 将上游制品落盘为独立伴随文件，同时向宿主注入路径 + SHA-256 校验清单 | 分离调试文件（`.dwp`/`.debug`）、独立 `.wasm` 插件、多可执行产物清单 | 独立 `.spv` / `.wgsl` / `.fatbin` |
| **`ExtractMeta`** | 从已水合制品抽取定址后的符号表、布局表或反射元数据喂给下游水合节点 | 导出 C FFI 符号清单 / 调试符号映射 / 性能剖析元数据 | **SPO 反向依赖**：被观测 Host 水合后吐出探针偏移喂给 eBPF 水合器 |
| **`Bridge`** | 基于前端已检查契约与目标元数据生成仅兑现先行接口的只读绑定表或分发桩 | CPUID 多版本化分发跳转表、Wasm Host/Guest Trampoline | CUDA 参数编码表、Shader Descriptor 绑定表 |

**单/多文件水合配置示意**：

```flurry
-- 默认单目标（用户零配置）：Merge(host.native, .executable) -> 单个原生可执行文件

-- 多产物配置示例：同时输出主程序 + 独立 Wasm 规则插件 + 分离调试符号，共享全部原子 CGU 缓存
hydration {
    let plugin = hydrate.merge {
        domain: wasm.plugin,
        format: .wasm,
    };
    let app = hydrate.merge {
        domain: host.native,
        format: .executable,
        separate_debug: true,
        inputs: [
            -- 改写此行为 hydrate.embed(plugin, .section = ".flurry.plugin") 即可一键切为单文件，零 CGU 重编
            hydrate.sidecar(plugin, "plugins/opt_rules.wasm"),
        ],
    };
    emit app.primary => "bin/my_app";
    emit app.debug   => "bin/my_app.debug";
    emit plugin      => "plugins/opt_rules.wasm";
}
```

### 3. 自研并行 · 增量 · 流式三路径水合链接器（`luna_hydrate`）

直接构建在 `compiler-neo` 纯 Flurry 代码之上（复用并升级 [`symbol_elf.fl`](../../compiler-neo/driver/src/symbol_elf.fl) 与 [`symbol_dwarf.fl`](../../compiler-neo/driver/src/symbol_dwarf.fl)），彻底摆脱系统 `cc`/`ld`/`lld`。传统链接器（包括 `ld`/`lld` 甚至全内存 `mold`）在面对 Chromium 级超大规模工程时，因一次性把全部目标文件代码段、重定位表与动辄数十 GB 的 DWARF 调试段常驻内存，导致普通开发机严重 OOM 无法链接。为此 `luna_hydrate` 在架构上**一等支持三条互补路径**：

1. **Dev / 增量热补丁路径（借鉴 `Wild`）**：
   - 首次水合输出 ELF 时，在代码/数据节区预留可配置的小比例松弛空间（slack）与轻量间接跳转表；
   - 后续编辑单函数时，只用 `TPDE` 重编 **1 个原子 CGU**，水合器直接在已映射的目标二进制上**原地覆写该 CGU 字节段并增量修补受影响重定位**（仅当函数膨胀超过预留 slack 时局部重排对应页段），实现毫秒级增量构建闭环。
2. **Release / 充裕内存全并行终态路径（借鉴 ASPLOS '27 `mold` + ASPLOS '23 `Propeller`）**：
   - 充分利用 Flurry 无 C 静态库顺序与弱符号包袱的优势，全核数据并行执行：并行输入载入 → 无锁原子 CAS 符号解析 → 并行 GC 死符号裁剪 → 并行 ICF（相同代码/常量折叠）→ 闭合调用图自底向上 **IPRA** → 零反汇编 **`Ext-TSP` 基本块与函数热冷重排** → 并行重定位计算与直接 ELF 落盘。
3. **超大规模工程有界内存流式水合路径（`Streaming Hydration Path`，彻底根治 Chromium 级 OOM 链接难题）**：
   - 当输入规模超过 `--hydrate-mem-budget`（或显式启用 `--hydrate-streaming`）时自动切入，依托 `CguProduct` 的**头部/载荷/调试严格分节结构**，分三阶段把峰值 RSS 死死锁在常数预算内（与项目总代码/调试体积解耦，普通 8–16 GiB 机器亦可稳定链接数千万行级工程）：
     - **Phase A — 轻量头部流式扫描（零载荷常驻）**：按有界批次仅读取每个 `CguProduct` 的紧凑 Header（`exports`、`imports`、`contracts`、各节区尺寸与对齐、`bb_layout` 块权重摘要、以及用于 ICF 的**节区规范内容哈希**），绝不把机器码载荷、重定位体与 DWARF 调试段留驻内存；完成全程序符号消解、GC 可达性、**基于内容哈希的零载荷 ICF**、逆拓扑序流式 **IPRA**（每函数仅存极小寄存器破坏位图）、`Ext-TSP` 块/函数排布、契约校验与精确虚拟地址/文件偏移定址；
     - **Phase B — 固定偏移并行分窗流式发射（Chunked Streaming Relocate & Emit）**：按 Phase A 算定的总尺寸预分配输出文件（`ftruncate`）；工作线程池按 `chunk_budget` 窗口流式读取一小批存活 CGU 的代码/数据与重定位表 → 查只读全局符号地址表原地重定位 → 直接 `pwrite`（或分窗映射）写入目标精确偏移 → 立即释放该窗内存（`MADV_DONTNEED` / Arena 重置），峰值载荷内存严格为 $O(\text{threads} \times \text{chunk\_budget})$；
     - **Phase C — DWARF / 调试段独立单遍流式管线**：将占 Chromium 链接内存大头（常超 80%）的调试段与主体链接剥离，经由独立单遍流式写入器顺序拼接/建索引（支持直出分离 `.debug` / `.dwp` 或流式追加至输出尾部），全程零全量 DIE 树常驻内存。
- **外部 C FFI 兼容导入器**：当项目显式通过 `^attrs.ffi.link` 依赖系统动态库（如 `libc`/`libm`/第三方 `.so`/`.a`）时，导入器负责解析外部 ELF 符号表并生成标准 PLT/GOT 与动态段（`.dynamic`/`.dynsym`/`.rela.plt`），仍无需调用外部 `cc`/`ld`。
- **水合期 4 条硬门禁**：① 无悬空 `ImportedRef`；② 全部 `interface_hash` 与 `CertifiedBound` 核验通过；③ 水合图无环且三条路径在同配置下输出 100% 比特确定（`threads=1 == threads=N`，`in-memory == streaming`）；④ 临时文件原子 `rename` 发布，失败绝不污染目标路径。

### 4. CGU 原生 `flurry_rt`（彻底取代外部 `compiler-rt.a` 与 `crt*.o`）

`flurry_rt` 是纯 Flurry 实现的底层运行期系统包，包含四个子模块：
1. **软件算术与大位宽**：`i128`/`u128` 乘除模、`f16`/`bf16`/软件浮点 IEEE-754 算术、跨机器字 `BitVec<N>` 辅助原语；
2. **高性能内存原语**：`memcpy`、`memmove`、`memset`、`memcmp`（纯 Flurry + `std.simd` + 后验规则包 + CPU 特性多版本化）；
3. **启动与控制运行期**：极简 Linux x86-64 `_start` 入口（彻底去除 `crt1.o`/`crti.o`/`crtn.o`）、大帧防跳越 guard page 的 `stack_probe`、无硬件指令时的原子回退，以及直接收编 [`compiler-neo/backend_llvm/src/rt_*.fl`](../../compiler-neo/backend_llvm/src/) 中已落地的**零 TLS OSDC 续体切换、栈池与展开运行时**；
4. **运行期错误/中止桩**：`runtime_abort`（支撑 `DefaultAllocator` OOM 零 `AllocErr` 范式）与受控 panic 钩子。

**关键架构红利**：`flurry_rt` 中的每个原语都是**按需拉取的普通原子 CGU**，而非外部不透明 `.a` 静态库——因此它天然参与 `FlowIR` 内联、水合期 IPRA、跨异构域投影，并且**精确计入 `bounded_stack_bytes` 的单飞帧上限计算**！

---

## 九、一期在 `compiler-neo` 的包拓扑与实施里程碑

### 1. 扩展 `compiler-neo` 无环包依赖图

在现有 17 包结构的 Layer 3–4 之间插入新编译栈（全程保持 DAG 无环）：

```text
Layer 3A — 语义锚点与投影核心（零目标细节）
  luna_iir       (现有，升级为原子 CGU 产出 + CguAtomKey，移出 256-decl 分桶)
  luna_pipeline  (新增：Typed Pass DAG 调度器 / InlineSummary 索引 / 单飞 ensure_cgu_facts / CguProduct / Tier 0-2 插件桥)

Layer 3B — 唯一中端、超优化与机器底座
  luna_flow_ir   (新增：扁平 SoA RVSDG + 细粒度状态边 + Nesting Tree + 跨 CGU 内联 + SPL-PCSP/LOSPRE + Exo 2 Cursor)
  luna_egraph    (新增：内嵌 ægraph + egglog/Slotted E-Graph + Statewalk DP 提取 + SMT ProofCert 验真桥)
  luna_mach_ir   (新增：SSA-Form MachIR + TPDE 单遍骨架 + CSR 压力感知 DDG 调度 + SPL/SSA弦图/有界Unison 分配 + 校验器)
  luna_hydrate   (新增：自研并行·增量·流式三路径水合链接器：Wild 增量热补丁 + mold 并行链接 + 有界内存流式路径 + Propeller Ext-TSP + IPRA + ELF 直出 + C FFI 导入)

Layer 3C — 平等的目标管线包与原生运行时（全部纯 Flurry）
  flurry_rt      (新增：按需原子 CGU 化的软件算术 / SIMD 内存原语 / _start / stack_probe / 零 TLS OSDC 运行时)
  target_x86_64  (新增：BitVec+pattern enum 声明式 x86-64 编码 + Crocus 验真规则 + TPDE & max-opt 发射)
  target_wasm    (新增：FlowIR 结构化直译 Wasm32，自举编译 Tier-1 插件)
  backend_llvm   (现有：降格为过渡与三方对拍叶子，内化旧 256-decl 打包)

Layer 4 — 统一驱动与 CLI
  luna_driver    (升级：消费 HydrationRecipe 调度 Pass DAG、单飞反射与多产物水合图)
```

### 2. 一期五阶段纵向交付里程碑（每阶段均可独立验证）

| 里程碑 | 核心交付 | 验收门禁 |
|---|---|---|
| **M1：原子 CGU、属性映射/叠加骨架与 `flurry_rt` 收编** | 落地 `luna_pipeline`（`CguAtomKey` / 属性路由与叠加解析 `^attrs.pipeline.*` / Pass DAG 调度 / `CguProduct` / `HydrationGraph` 基础框架）与 `flurry_rt` 骨架；将 256-decl 分桶移入 `backend_llvm` 内部水合；打通前端 `^attrs.compilation.project` 与 `ComplianceGate` | `compiler-neo` 全部 769+ 测试与 Stage-1 构建跑在“原子 CGU → Pass DAG → LLVM 水合”上 100% 绿灯；单函数改动仅重编 1 个原子 CGU；支持 `fn`/`static`/`mod` 路由与叠加属性校验 |
| **M2：唯一中端 `luna_flow_ir` 贯通** | 实现 `IirUnit -> FlowIR`（RVSDG + 细粒度 HO-DOSL 状态边 + Nesting Tree）、`InlineSummary` 跨 CGU 内联、SPL-PCSP（$O(n)$ 活跃分析 + LOSPRE）、内嵌 `ægraph` 与 `Exo 2` Cursor 基础原语；收编 `opt_inline_effects`/`opt_bitvec`/`opt_scan`/`match_dag`/`digit_chunk`/`str_match` | `FlowIR -> backend_llvm` 全量回归与行为对拍 100% 一致；`backend_llvm` 代码量显著瘦身，中端优化彻底独立于 LLVM |
| **M3：`debug` 模式 20× 达标与流式水合跑通（零 LLVM）** | 落地 `TPDE` 单遍 `target_x86_64`（`BitVec` + `pattern enum` 编码）、`luna_hydrate`（直接 ELF 发射 + `Wild` 增量热补丁 + 有界内存流式三阶段路径 + C FFI 动态段导入 + 零 `crt` `_start`）、以及 `ensure_cgu_facts` 双向单飞帧反射与 `CertifiedBound` 门禁 | 零 `libLLVM`、零系统 `cc`/`ld` 跑通全量语言测试、`std`、1M `BoundedStackPool` 协程与 `compiler-neo` Stage-1→Stage-2；**实测 `debug` 后端+水合速度较 `LLVM -O0` 快 $\ge 20\times$**；压力测试验证低内存预算下流式水合与全内存水合产出比特一致且不 OOM |
| **M4：`max-opt` 综合 +5% / 极限 +20% 达标与零 LLVM 自举固定点** | 落地 `target_wasm` + Tier-1 WASM 沙箱执行、`luna_egraph`（`egglog` + `Slotted` + `Statewalk DP` + SMT `ProofCert`）、`mach_ir` 完整 `max-opt` 路径（`Crocus` 规则验真 + CSR 压力感知调度 + SPL/SSA弦图/有界 `Unison` 分配 + 分配校验器）、以及 `mold` 全并行水合 + 流式/内存双模式 IPRA + `Ext-TSP` 块重排；挂载 `std.text.utf8` 与 `json_kit_neo` 规则包 | 三方对拍（`TPDE == max-opt == backend_llvm`）零偏差；**零 LLVM `max-opt` 产物性能相对 `LLVM -O3 --native-target` 综合基准集平均快 $\ge 5\%$、极限热点靶场快 $\ge 20\%$**；完成 **Stage-1 → Stage-2 → Stage-3 零 LLVM 自举固定点验证** |
| **M5：第三方生态与多产物水合封板** | 端到端验证外部包通过 `^attrs.pipeline.*` / `^attrs.compilation.project` 挂载自定义方言、Tier 0/1 规则包、`Exo 2` Cursor 调度库与单/多文件水合配置；完整文档与诊断码归档 | 外部扩展包（零改编译器源码）端到端通过；`backend_llvm` 正式退出默认主线，移为可选外部对照包；开启二期设计 |

---

## 十、关键风险与应对纪律

1. **`max-opt` 综合 `+5%` / 极限 `+20%` 的真实性与防过拟合**：禁止仅用单一微基准宣称达标；M4 验收必须同时覆盖极限热点靶场（`std.text.utf8`、`json_kit_neo`）与综合基准集（`compiler-neo` 自举热点与通用数据结构/算术/状态机套件），并对比同硬件同指令集标志下的 `LLVM -O3 --native-target`，每项收益可拆解归因到具体优化层级。
2. **SPL DP / `Unison` / E-Graph 饱和的编译时尾延迟失控**：所有精确/饱和/联合求解引擎必须内置硬节点数、状态数与燃料上限——`Statewalk DP` 依 `statewalk width` 自动控阈，SPL DP 超边界活跃度无缝退化至近线性 SSA 弦图，有界 `Unison` 仅对标注或自动识别的小型热内循环启用；任何超时均零失真退回基准合法实现。
3. **双后端（`TPDE` vs `max-opt`）语义分叉风险**：借助 `backend_llvm` 过渡预言机建立自动化三方 differential fuzzing（覆盖边界算术、SIMD、位向量、效应恢复/取消、OSDC 栈切换与 C FFI ABI），叠加 `Crocus` 规则级 SMT 验真与 `regalloc2` 风格事后分配合法性检查，将静默 miscompile 压至趋零。
4. **增量热补丁与流式水合的边界退化**：`Wild` 式 slack 预留仅用于 `debug`/增量模式，单函数改写超 slack 或触发跨节区布局变更时自动退化为全并行/流式重布局；流式水合路径必须保证在严格 `--hydrate-mem-budget` 下与全内存并行路径产出 100% 比特一致，且超大 DWARF 调试段绝不回流常驻堆内存。
5. **前端反射导致的隐式重编扩散**：`ensure_cgu_facts` 的依赖边严格按被反射目标的静态闭包精细登记，仅当目标真实 `CertifiedBound` 变化时触发调用方重检；若目标优化后帧变小且不破坏调用方已读上界（Push 模式），直接早截断（Early Cutoff）。
6. **属性叠加冲突与二期扩展零返工边界**：多属性叠加（路由 + 规则包 + 锚点 Pass + 节区/水合组）须在前端属性校验阶段显式拦截互斥路由与非法锚点；一期虽不实现完整 GPU/eBPF/ARM64 后端，但 `CguAtomKey.{domain, augment_hash}`、`TargetLayoutSpec`、`ComplianceGate`、`ProductPayload.ext_blob` 与五大水合原语（含 `ExtractMeta` 反向元数据流）均在一期确立稳定接口，确保二期接入零架构破坏。

---

## 十一、核心参考文献

1. Xuran Cai, Amir Kafshdar Goharshady, S. Hitarth, Chun Kit Lam. *Faster Chaitin-like Register Allocation via Grammatical Decompositions of Control-Flow Graphs*. ASPLOS 2025, DOI: `10.1145/3669940.3707286` (preprint HAL: `hal-04672403`).
2. Xuran Cai. *Enhancing Compiler Optimization Efficiency through Grammatical Decompositions of Control-Flow Graphs*. 2025, `arXiv:2507.16660`.
3. Giovanna Kobus Conrado, Amir Kafshdar Goharshady, Chun Kit Lam. *The Bounded Pathwidth of Control-Flow Graphs*. OOPSLA 2023, DOI: `10.1145/3622807`.
4. Ali Ahmadi, Majid Daliri, Amir Kafshdar Goharshady, Andreas Pavlogiannis. *Efficient Approximations for Cache-Conscious Data Placement*. PLDI 2022, DOI: `10.1145/3519939.3523436`.
5. Nico Reissmann, Jan Christian Meyer, Helge Bahmann, Magnus Själander. *RVSDG: An Intermediate Representation for Optimizing Compilers*. ACM TECS 2020, DOI: `10.1145/3391902`.
6. Yihong Zhang, Yisu Remy Wang, Oliver Flatt, et al. *Better Together: Unifying Datalog and Equality Saturation* (`egglog`). PLDI 2023, DOI: `10.1145/3591239`.
7. Oliver Flatt, Anjali Pal, Yihong Zhang, et al. *Efficient Extraction for Effectful E-graphs* (`eggcc` / Statewalk DP). OOPSLA 2026, DOI: `10.1145/3839530`, `arXiv:2609.31887`.
8. Chris Fallin. *ægraphs: Acyclic E-graphs for Efficient Optimization in a Production Compiler*. EGRAPHS @ PLDI 2023.
9. Rudi Schneider, Marcus Rossel, Amir Shaikhha, et al. *Slotted E-Graphs: First-Class Support for (Bound) Variables in E-Graphs*. PLDI 2025, DOI: `10.1145/3729326`.
10. Tobias Schwarz, Tobias Kamm, Alexis Engelke. *TPDE: A Fast Adaptable Compiler Back-End Framework*. CGO 2026, `arXiv:2505.22610`.
11. Roberto Castañeda Lozano, Mats Carlsson, Gabriel Hjort Blindell, Christian Schulte. *Combinatorial Register Allocation and Instruction Scheduling* (`Unison`). ACM TOPLAS 2019, DOI: `10.1145/3301488`.
12. Alexa VanHattum, Monica Pardeshi, Chris Fallin, Adrian Sampson, Fraser Brown. *Lightweight, Modular Verification for WebAssembly-to-Native Instruction Selection* (`Crocus`). ASPLOS 2024, DOI: `10.1145/3617232.3624862`.
13. Samuel Thomas, James Bornholt. *Automatic Generation of Vectorizing Compilers for Customizable Digital Signal Processors* (`Isaria`). ASPLOS 2024 (Best Paper), DOI: `10.1145/3617232.3624873`（以及张量加速器演进 `ACT`, OOPSLA 2026, DOI: `10.1145/3839457`）.
14. Ghassan Shobaki, Justin Bassett, Mark Heffernan, Austin Kerbow. *Graph Transformations for Register-Pressure-Aware Instruction Scheduling*. CC 2022, DOI: `10.1145/3497776.3517771`.
15. Han Shen, Krzysztof Pszeniczny, Rahman Lavaee, et al. *Propeller: A Profile Guided, Relinking Optimizer for Warehouse-Scale Applications* (with Ext-TSP). ASPLOS 2023, DOI: `10.1145/3575693.3575727`.
16. Marcel Ulrich, Joachim Meyer, Roland Leißa, Sebastian Hack. *MimIR: An Extensible and Type-Safe Intermediate Representation for the DSL Age*. POPL 2025, DOI: `10.1145/3704840`（及 *SSA without Dominance for Higher-Order Programs*, PLDI 2026, DOI: `10.1145/3808286`）.
17. Yuka Ikarashi, Kevin Qian, Samir Droubi, et al. *Exo 2: Growing a Scheduling Language*. ASPLOS 2025, DOI: `10.1145/3669940.3707218`.
18. Rui Ueyama. *mold: A Massively Parallel Linker*. ASPLOS 2027 (accepted), `arXiv:2608.23228`.
