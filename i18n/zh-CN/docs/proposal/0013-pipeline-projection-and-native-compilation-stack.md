# Proposal 0013 — Pipeline Projection 与零 LLVM 原生编译栈：原子 CGU、FlowIR、前沿 MachIR、增量水合与后端反射（一期规格）

**语言：** [English](../../../../docs/proposal/0013-pipeline-projection-and-native-compilation-stack.md) · 简体中文

2026-12-20 · 架构提案（一期规格） · 面向纯 Flurry 自举编译器 [`compiler-neo`](../../../../compiler-neo/README.md) 在 `IirUnit` 之后的完整编译栈，统一收口 [Pipeline Projection 规范](../pipeline-projection/index.md)、[FCU 终态架构](../compilation/fcu-architecture/00-overview-and-roadmap.md) 以及 Proposals [0001](0001-posterior-superoptimization-and-rule-packages.md)–[0008](0008-simd-superoptimization.md)、[0012](0012-ho-dosl-nir-verification.md)。

---

## 总定位与两期边界

本提案规划 Flurry 摆脱对 LLVM 的依赖、并以单一强类型中端架构避免多方言重复建模的全链路纯 Flurry 原生编译栈。核心目标是把 Flurry 在前端已冻结的高层语义（无任意 `goto` 的结构化控制流、零 `undef`/`poison` 的位精确语义、HO-DOSL 内存视图分离、`Once` 仿射所有权、P0–P5 纯度等级、分离的错误行 `!E` 与代数效应 `#Eff`）无损贯通至中端优化、后端代码生成与水合链接全过程，避免在进入传统外部后端前被过早降维丢失。

为保证工程可验证、里程碑可独立验收并避免提前锁死硬件细节，整个建设严格划分为两期：

- **一期（本提案全量覆盖）**：在 `compiler-neo` 中建成从 `IirUnit` 到最终产物的完整零 LLVM 原生编译栈——**原子 CGU → 属性驱动的 Pipeline 映射与叠加挂载 + Typed Pass DAG → 唯一中端 `FlowIR`（RVSDG + 显式资源/效应边 + E-Graph/Statewalk DP + SPL-PCSP + Cursor 调度）→ 双档前沿 `MachIR`（TPDE 极速单遍 / SPL+SSA弦图+有界联合求解）→ 自研并行·增量·流式三路径水合链接器 → CGU 原生 `flurry_rt` → 前端双向单飞后端反射与单调上界契约 → 第三方方言/Pass/规则/调度扩展协议**；首个完整打穿目标为 **Linux `x86_64` 原生 + `target_wasm`（同时自举编译 Tier-1 插件）**，`backend_llvm` 降格为对拍预言机直至退役。
- **二期（待一期落地验收后另定）**：基于一期预留的无阻塞多域与水合原语，展开完整异构硬件后端生态（`target_ptx` / `target_spirv` / `target_wgsl`、`target_ebpf` 与 SPO 单源码自动切分及反向探针水合、`target_aarch64` / `target_riscv64` 与 Mach-O/PE 零工具链交叉水合等）。一期不提前将二期硬件细节固化进核心接口，防止架构束缚。

### 一期与二期的接口边界矩阵

| 架构层次 | 一期冻结并交付的能力 | 一期为二期预留的稳定扩展槽（不破坏契约） |
|---|---|---|
| **原子标识与路由** | `CguAtomKey.{domain, role, kind, augment_hash, physical}`；`host.native` / `wasm.plugin` / `llvm.oracle` 三个域 | 任意新 `DomainId`（如 `cuda.ptx` / `spirv.compute` / `ebpf.linux` / `arm64.linux`）及对应 `^cuda.global` / `^ebpf.map` 封装属性 |
| **目标布局与合规** | `TargetLayoutSpec` 与 DAG 第一跳 `ComplianceGate`；`IirUnit` 保持逻辑 `ty_usize`/`ty_isize` 与 `ptr_field(idx)` | 异构地址空间模型、设备端禁用宿主操作集、非 64 位或大端布局规格、目标专用 intrinsic 白名单 |
| **中端与扩展核** | 单核 `FlowIR`（RVSDG + 细粒度状态边 + Nesting Tree）、`MimIR` 风格强类型方言注册、`Exo 2` `Cursor` 调度与 `egglog`/`Statewalk DP` | GPU 线程块/共享内存方言、张量/矩阵核自动合成（`ACT` 路线）、eBPF 校验器友好循环归约 |
| **脱水载荷与水合** | `native_sections`、`frozen_mach_ir`、`wasm_module`、`llvm_bitcode`；五大水合原语（`Merge`/`Embed`/`Sidecar`/`ExtractMeta`/`Bridge`） | `ProductPayload.ext_blob { format, bytes }`；`Merge` 产出 Fatbin/SPIR-V/WGSL/`.bpf.o`/Mach-O/PE；`ExtractMeta` 驱动 SPO 反向探针偏移回流 |
| **后端单飞反射** | `ensure_cgu_facts`、`CguMetricCert`（函数帧上限、闭包栈深、代码体积）与 `CertifiedBound` 单调上界契约 | 异构硬件预算指标（GPU `shared_mem_bytes` / `register_count`、eBPF 512 字节栈帧硬上限） |

---

## 一、一期硬性验收指标

本提案不以“能编译运行示例”作为完工标准，而是设立五项可复现、可量化、可独立对拍的硬性工程验收指标：

| 指标维度 | 对比基线 | 一期硬性目标 | 验收范围与纪律 |
|---|---|---|---|
| **1. `debug`（`-O0`）编译速度** | 同机 `LLVM -O0`（含后端发射 + 系统链接器） | **快 $\ge 20\times$**（冷启动后 IIR 后端 + 水合链接 $\ge 20\times$；热增量单函数修改达毫秒级原地/局部水合） | 以 `compiler-neo` 17 包自举、`packages/json_kit_neo` 与 6 包 sysroot 为统一标尺；剥离前端复用缓存，同时测全量冷启动与单函数热增量。 |
| **2. `max-opt` 产物运行性能** | 同机 `LLVM -O3 --native-target` | **综合基准集平均快 $\ge 5\%$；极限/热点靶场场景快 $\ge 20\%$**（不以牺牲栈帧上限或内存安全为代价） | 覆盖固定基准矩阵：`std.text.utf8`、`json_kit_neo`（极限热点靶场）、`compiler-neo` 自举自身编译负载、以及通用容器/算术/状态机基准（综合基准集）；分别报告“默认 `max-opt`”与“挂载后验规则包”两档实测，严禁 cherry-pick。 |
| **3. 链接水合内存伸缩性** | 传统全内存链接器在 Chromium 级超大规模工程下需 30–60 GiB RSS 易触发 OOM | **原生支持有界内存流式水合路径（`--hydrate-mem-budget`）**，峰值 RSS 与总代码/调试体体积解耦 | 除并行与增量路径外，流式路径使超大规模工程在普通 8–16 GiB 内存机器上稳定完成链接（含 GC、哈希 ICF、IPRA、Ext-TSP 与分离/流式 DWARF）。 |
| **4. 全链路零外部后端依赖** | 依赖 `libLLVM`、`cc`/`ld`/`crt*.o`、`libcompiler_rt.a` | **纯 Flurry 工程构建 100% 零 `libLLVM`、零系统 `cc`/`ld`/`crt`、零外部 `compiler-rt`** | 完成 Stage-1 → Stage-2 → Stage-3 零 LLVM 自举固定点验证；C FFI 仍通过兼容外部 `.o`/`.a`/`.so` 导入器支持。 |
| **5. 完整适配 Flurry 语言契约** | `LLVM` 下保守估算/metadata 绕路 | **100% 原生承载**：HO-DOSL、P0–P5、`Once`/Drop、分离的 `!E` 与 `#Eff`（零 TLS OSDC + 协作异步链）、`BitVec<N>`、`pattern enum`、属性驱动管线映射与叠加、后端单飞反射（如 `bounded_stack_bytes`）与第三方扩展协议 | 全量语言回归 + 1M `BoundedStackPool` 协程实测 + 第三方方言/规则包/单多文件水合端到端验收；与 `backend_llvm` 执行三方 differential testing（`TPDE == max-opt == LLVM` 行为等价）。 |

### 验收计量纪律与防失真规则

为确保上述五项指标在跨阶段迭代中具备客观可比性，所有基准与验收测试必须遵守以下测量规程：

1. **剥离与全链路双口径报告（指标 1）**：
   - **纯后端 + 链接口径**：固定同一份冻结 `IirUnit` 快照，分别喂给“原 `backend_llvm -O0` + 系统 `ld`”与“新栈 `FlowIR -> TPDE -> luna_hydrate`”，测量冷启动墙钟时间与 CPU 时间；
   - **热增量闭环口径**：修改单个叶子函数或热路径函数体（保持接口签名不变），测量“单原子 CGU 重编 + `Wild` 风格增量水合原地补丁”的端到端延迟，验证达到毫秒级；
   - **前端与缓存公平性**：对比测试中禁止把新栈的热缓存时间与基线的冷启动时间混比；冷启动对比必须清空所有磁盘与内存产物缓存。
2. **基准矩阵与双档汇报纪律（指标 2）**：
   - 对比基线必须运行在同一台物理机、同一 CPU 微架构标志（`--native-target`）与同等安全语义（相同的溢出检查、边界检查与内存安全不变量）下；不得通过关闭安全检查或放宽栈帧契约换取分数；
   - **综合基准集**包含 `compiler-neo` 自举编译负载、通用容器（哈希表、树、切片扫描）、算术内核与状态机解析器，采用几何平均（geomean）汇总，要求整体 $\ge +5\%$；
   - **极限/热点靶场**以 `std.text.utf8` 与 `packages/json_kit_neo` 为代表，须同时披露“仅开启默认 `max-opt`（不挂外部规则包）”与“显式挂载后验超优化规则包”两组实测数据，以及各优化层（RVSDG/E-Graph、LOSPRE/RA、IPRA/Ext-TSP、SIMD 合成）的归因拆解。
3. **流式水合比特一致性与内存上限（指标 3）**：
   - 构造包含大规模合成符号表、高重复模板代码与数 GiB 级别 DWARF 调试段的压力语料库，在严格限制 `--hydrate-mem-budget`（如 512 MiB / 1 GiB）的进程内存 cgroup 下完成链接；
   - 验证输出产物与全内存并行路径在同配置下 **100% 比特一致**（`sha256(in_memory) == sha256(streaming)`）。
4. **自举固定点与零外部工具验证（指标 4）**：
   - 在剥离 `libLLVM`、移除系统 `cc`/`ld`/`lld` 以及 `crt*.o`/`libcompiler_rt.a` 的纯净容器环境中，执行 Stage-1（由现有引导编译器产出）→ Stage-2（由 Stage-1 零 LLVM 编出）→ Stage-3（由 Stage-2 零 LLVM 编出），验证 `Stage-2 == Stage-3` 二进制级固定点一致。
5. **三方差分等价（指标 5）**：
   - 所有语言测试、边界算术、SIMD、`BitVec<N>`、OSDC 协程取消/恢复与 C FFI 用例必须在 `TPDE`、`max-opt` 与 `backend_llvm` 三条路径上执行输出、退出码、内存副作用与可观察事件流对拍，零分叉方可通过里程碑门禁。

---

## 二、为什么构建原生编译栈：Flurry 的语言结构性红利

以 LLVM 与 MLIR 为代表的通用编译基础设施设计之初需要兼容 C/C++ 的完整历史语义与传统 Unix 工具链生态，这使得它们在六个核心结构维度上必须为最坏情况付出保守代价。相反，Flurry 在语言定义阶段便确立了结构化控制流、确定性位语义、显式内存分离视图、静态强类型反射与无弱符号模块模型，因此能够直接将这些语言保证转化为中后端算法复杂度与运行性能的结构性优势：

| 结构维度 | 通用 C/C++ 兼容栈（LLVM / MLIR）的约束 | Flurry 语言不变量带来的结构优势 |
|---|---|---|
| **控制流结构** | 需支持任意 `goto` 与不可约循环，中后端通常采用平铺 CFG、迭代数据流不动点及启发式图分解近似 | **无任意 `goto`**；`IirUnit` 与 `FlowIR`（RVSDG）原生即为一棵 **SPL（Series-Parallel-Loop）文法分解树**，零额外图分解成本即可直接驱动 $O(n)$ 活跃分析、LOSPRE 与 SPL 文法 DP 寄存器分配 |
| **值与位语义** | 为兼容 C/C++ 未定义行为需维护 `undef` / `poison` / `nsw` 与宽松别名规则，导致代数重写与超优化的形式化验证负担沉重 | **零 `undef` / 零 `poison`**；精确 `BitVec<N>` 与完备 `pattern enum` 编码域与 SMT 位向量语义 1-to-1 对齐 |
| **副作用与别名** | 默认假设单一粗粒度全局堆状态，使别名分析保守、MLIR 缓冲化（`One-Shot Bufferize`）复杂，且含副作用 E-Graph 提取往往退化为慢速 ILP | **HO-DOSL `separated` 内存视图 + `Once` 仿射所有权 + P0–P5 纯度 + 显式效应行**，直接把粗状态边切分为细粒度线性令牌，将 OOPSLA '26 `Statewalk DP` 的 `statewalk width` 压至极低 |
| **方言与元编程** | 依赖外部 TableGen DSL、数十个弱类型 C++ 方言之间的转换桥接以及独立 Transform Dialect 脚本 | **强类型单核 `FlowIR`** + Flurry 原生 `BitVec` / `pattern enum`（直接表达指令编码与重写）+ `Exo 2` 风格用户态 `Cursor` 调度库（取代外挂脚本方言） |
| **编译粒度与链接** | 为摊薄单 Module 构造与优化开销往往按大批声明（如 256 个函数）打包；后端写出 `.o` 后由外部 `ld` 全量反解析，且须兼顾 `.a` 静态库扫描顺序与弱符号覆写 | **单函数/单数据原子 CGU** + 零 `.o` 往返的分节 `mmap` DOD `CguProduct` + 无弱符号/归档顺序约束的 **并行 · 增量热补丁 · 有界内存流式三路径水合链接器** |
| **运行期与后端反射** | 依赖外部不透明 `libcompiler_rt.a` 与单向黑盒帧布局，前端无法获知真实机器栈帧大小，只能靠保守经验值估算 | **按需原子 CGU 化的 `flurry_rt`** + 单飞 `MachIR` 帧布局反射 + 水合期不可突破的**单调上界契约（`CertifiedBound`）** |

### 六项结构红利的工程传导链路

1. **从结构化语法到多项式精确优化**：在传统平铺 CFG 中，恢复循环嵌套、识别单入单出区域和计算树宽本身就是高代价分析；而在 Flurry 中，函数体在 `IirUnit` 阶段就保持为严格嵌套的控制结构。转换到 `FlowIR` 后，每个区域节点天然对应 SPL 语法的一个产生式，使后续的数据流分析、部分冗余消除与寄存器分配都能直接复用树形动态规划，无需任何图重构。
2. **从零未定义行为到自动化 SMT 规则验真**：在存在 `poison` 或延迟未定义行为的 IR 中，一条看似直观的位运算或 SIMD 等价重写可能因毒值传播规则不同而失效。Flurry 在 `FlowIR` 中把溢出策略（`checked`、`wrapping`、`saturating`）与异常/错误边显式化，使“规则左侧与右侧在前提 $P(x)$ 下等价”直接对应无歧义的一阶位向量 SMT 公式，大幅降低后验超优化与指令选择验真的门槛。
3. **从粗粒度内存令牌到低宽度 `Statewalk DP`**：E-Graph 长期难以高效处理含副作用指令的核心原因在于所有读写被迫串在一条全局内存链上，导致提取器需要求解指数级或高开销 ILP。Flurry 前端已通过 HO-DOSL 证明不同内存视图互不相交（`separated`），并通过 P0–P5 标注函数纯度；中端直接为不相交区域分配独立线性状态令牌，将并发副作用宽度压低到极小常数，从而使 `Statewalk DP` 能在毫秒级完成全局最优提取。
4. **从多方言转换税到单一强类型核心**：当编译栈拆分成数十个相互降级的弱类型方言时，跨方言优化（例如循环向量化与位模式自动机化简的协同）往往因抽象边界而中断。Flurry 坚持唯一中端 `FlowIR`，第三方扩展以强类型 Op 族注册进同一套 RVSDG 与状态边体系，所有内联、重写、E-Graph 饱和与 `Cursor` 调度均在同一数据结构上协作，彻底消除跨方言序列化与重复分析。
5. **从重型 `.o` 往返到分节 `mmap` 原子制品**：传统编译流程把内存中的符号与指令编码为通用 ELF `.o` 文件落盘，链接器再将其全量读回内存反解析、重排与丢弃死节区。Flurry 将最小编译单位定为单个原子 CGU，产出头部、机器码载荷、重定位与调试信息严格分节的 `CguProduct`，使增量热补丁、全内存并行链接与有界内存流式链接共享同一份内容寻址缓存，零冗余编解码。
6. **从黑盒估算到闭环单调上界**：高并发协程池（如 [Proposal 0004](0004-zero-tls-effect-abi-and-osdc-unwinding.md) 中的 `BoundedStackPool<slot_bytes>`）需要精确且可证明安全的槽位大小。通过让前端单飞查询真实 `MachIR` 帧布局，并把已读上界锁定为不可突破的 `CertifiedBound` 契约，编译器彻底消除了“编译期估算偏小、运行期爆栈”或“过度保守浪费数倍内存”的两难困境。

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

### 三层 IR 的契约与不变量对照表

| 维度 | `IirUnit`（前端冻结语义层） | `FlowIR`（唯一中端优化层） | `MachIR`（统一后端机器层） |
|---|---|---|---|
| **控制流形态** | 结构化高阶语句/表达式树（非 SSA） | 扁平 SoA RVSDG（`Seq`/`Gamma`/`Theta`/`Lambda`/`Handle`）+ Nesting Tree | 基本块/超块扁平 DOD 序列 + 扁平 CSR 数据依赖图（DDG） |
| **值形式** | 具名局部槽与显式读写操作 | 严格 SSA 数据流边 + 显式线性状态/效应令牌边 | 全程保持 SSA（含虚拟寄存器与固定物理约束），着色完成后再执行 Parallel Copy Lowering 退出 SSA |
| **目标依赖性** | 零目标耦合；保留逻辑 `ty_usize`/`ty_isize` 与 `ptr_field(idx)` | 经 `ComplianceGate` 后绑定 `TargetLayoutSpec`，支持目标感知代价与方言 Op | 完全绑定目标 ISA、寄存器文件、发射端口与调用约定 |
| **未定义行为模型** | 零 `undef` / 零 `poison`；显式检查与清理计划 | 零 `undef` / 零 `poison`；算术模式与 trap/error 边全显式 | 与目标 ISA 形式语义 1-to-1 对齐（`Crocus` SMT 可验真） |
| **典型消费路径** | 静态验证（[Proposal 0012](0012-ho-dosl-nir-verification.md) / [0014](0014-comptime-matching-mu-logic.md)）与 `FlowIR` 降码 | `debug` 档直喂 `TPDE`；`target_wasm` 直译 Wasm32；`max-opt` 降码至 `MachIR` | 经指令选择、Pre-RA 调度、三档寄存器分配、Post-RA 调度后编码为 `CguProduct` |

### 两级优化作用域的边界约束

| 属性 | Pass DAG 作用域（单 CGU 级） | 水合层作用域（全域 / 跨管线级） |
|---|---|---|
| **可见输入** | 当前原子 CGU 自身 + 只读冻结摘要（`InlineSummary`、`FnVerificationSummary`、`TargetLayoutSpec`） | 参与水合图的全部 `CguProduct`（或其紧凑 Header 流）与跨管线元数据 |
| **并行与缓存粒度** | 单原子无锁并发；缓存键由 `CguAtomKey` + 实际消费的 `callee.inline_summary_hash` 精确构成 | 按水合原语分阶段并行或分窗流式执行；受图拓扑与全局符号表约束 |
| **典型变换** | 跨 CGU 内联、RVSDG 重写、E-Graph 饱和与 `Statewalk DP`、LOSPRE、`Cursor` 调度、单函数 ISel/RA/DDG 调度 | 死符号 GC、内容哈希 ICF、自底向上 IPRA、全程序 `Ext-TSP` 块链重排、缓存感知全局数据排布、`^cold` 节区聚合 |
| **禁止行为** | 禁止扫描全工程未声明依赖、禁止修改其他 CGU 状态、禁止改写 `interface_hash` | 禁止突破任何已签发的 `CertifiedBound`、禁止破坏外部公开 ABI 符号、禁止在流式模式下把全量载荷/调试段常驻堆内存 |

---

## 四、核心机制一：原子 CGU 与多域映射模型

### 1. 从 256-decl 分桶进化为编译原子（对接 `compiler-neo/iir`）

当前 [`compiler-neo/iir/src/cgu.fl`](../../../../compiler-neo/iir/src/cgu.fl) 中的 `CguUnit` 按 `(pkg, module, decl_idx / 256)` 聚合 `Vec<IirUnit>`，该聚合策略仅用于摊薄外部 LLVM Module 的初始化与优化开销。进入一期后，这一聚合层被彻底拆解并下沉：

- **`luna_iir` 只生产原子 CGU**：每一个单态化函数、静态数据、虚表/证人表或合成桩都作为独立编译原子存在，由确定性 `CguAtomKey` 唯一标识；
- **256-decl 分桶局部化**：原有的 256 声明打包逻辑完全下沉为过渡期 `backend_llvm` 内部水合适配器的私有实现细节，`luna_iir`、`luna_pipeline`、`luna_flow_ir` 与前端对此零感知；
- **单函数修改即单原子失效**：当用户仅修改一个函数体且其签名与 `InlineSummary` 未变时，增量调度器只需重编这 1 个原子 CGU，消除传统大包分桶带来的 255 倍连带重编译放大。

```flurry
use luna_base.{DeclId, Digest128, Digest256, SymId};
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

#### `CguAtomKey` 各字段的规范不变量

1. **`domain`**：标识该原子所属的目标管线域及对应的不可变 `TargetLayoutSpec`。同一个源码函数在 `host.native` 与 `wasm.plugin` 下具有不同的 `domain`，因此天然分化为两个互不干扰的原子，拥有独立的 Pass DAG 与缓存条目。
2. **`role`**：区分入口契约与可见性角色：
   - `domain_entry(SymId)` 保留外部导出符号与域 ABI 边界，禁止水合期 IPRA 擅自改写其外部调用约定；
   - `domain_helper` 与 `normal_fn`（当非公开导出时）允许自由采用私有调用约定并参与水合期 IPRA 收缩；
   - `rt_primitive` 标记按需拉取的 `flurry_rt` 运行期原子；
   - `split_child(u32)` 标识由 DAG 1→N 分叉生成的稳定子原子序号（例如多版本化生成的 AVX-512 / AVX2 / Scalar 变体）。
3. **`augment_hash`**：将最终生效于该原子的所有第二层叠加属性规范化排序/保留顺序后计算的 128 位指纹。若同一 helper 在两个不同调用闭包下承接了不同的有效叠加属性，其 `augment_hash` 不同，避免缓存串用。
4. **`physical`**：沿用 `PhysicalCodegenKey` 的物理去重语义，严格保留 `std.mem.DefaultAllocator.default` 零环境槽不变量（当逻辑上使用默认全局分配器时，不向运行时结构体或参数列表引入多余指针槽）；同时注意，形式验证任务身份仍按 [Proposal 0014](0014-comptime-matching-mu-logic.md) 的逻辑任务键独立区分，不与物理代码生成键混为一谈。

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

#### 五大标准 Pass DAG 锚点语义

| 锚点标识 | 所处 IR 形态 | 允许挂载的典型扩展 | 锚点后置不变量 |
|---|---|---|---|
| `.after_iir` | 刚完成 `ComplianceGate` 与 `IirUnit -> FlowIR` 初始转换的 `FlowIR` | 第三方自定义方言规约、高层语义断言校验 | 保持合法 RVSDG 结构与线性状态边守恒 |
| `.before_inline` | 内联前规范化后的 `FlowIR` | 内联预算微调、领域专用模式提前识别 | 变更后必须反映在随后冻结的 `InlineSummary` 中 |
| `.after_inline` | 跨 CGU 内联完成后的统一 `FlowIR` | 扫描循环向量化、模式自动机提升、`Exo 2` `Cursor` 调度、后验 E-Graph 规则包 | 保持 HO-DOSL 状态边分离、纯度单调与 `interface_hash` 不变 |
| `.before_isel` | 完成中端优化准备进入目标降码的 `FlowIR` | 目标专用方言降码、SIMD 内建映射 | 仅剩余目标后端可识别的标准 Op 与方言集 |
| `.post_ra` | 寄存器着色与校验完成后的 `MachIR` | 目标微架构窥孔调整、自定义冷热对齐标注 | 不得突破已签发的 `CertifiedBound`，且须重新通过分配合法性校验 |

```flurry
-- 合法示例：通过属性同时控制全局变量与函数“走哪条 Pipeline”以及“往管线上叠加什么”
^attrs.pipeline.hydrate_group(.core_runtime)
^attrs.pipeline.section(".rodata.utf8_tables")
static UTF8_FALLBACK_TABLE: Array<u8, 256usize> = Array<u8, 256usize>.from_repeat(0u8);

^attrs.pipeline.with_rules(utf8_opt_x86)
^attrs.pipeline.with_pass(.after_inline, json_scan_lift)
^attrs.pipeline.multiversion([.avx512, .avx2, .scalar])
pub fn validate_utf8_hot(bytes: Slice<u8>) -> bool {
    -- 热路径扫描实现；多版本化将在 DAG 内自动分叉为 3 个实现原子 + 1 个分发壳
    true
}

^wasm.export
^attrs.pipeline.profile(.max_opt)
^attrs.pipeline.hydrate_group(.opt_plugin)
pub fn custom_egraph_strategy(snapshot: Slice<u8>) -> !PassErr Vec<u8> {
    -- 归属 wasm.plugin 域，进入独立 Wasm 水合 Merge 节点
    error PassErr.Unimplemented
}
```

#### 属性路由与叠加的静态拒绝边界

以下配置必须在前端属性校验阶段（进入 Pass DAG 前）被确定性拦截并报明确诊断，不得静默忽略或依赖未定义求值顺序：

```flurry
-- 拒绝例 1：同一声明上挂载互斥的主 Pipeline 路由属性（二义性域归属）
^attrs.compilation.project(host_native_protocol)
^wasm.export
pub fn ambiguous_domain_entry() -> () {}
-- 诊断：conflicting primary pipeline routes on declaration `ambiguous_domain_entry`

-- 拒绝例 2：对不支持目标指令集的目标域强行叠加冲突的多版本目标特征
^wasm.export
^attrs.pipeline.multiversion([.avx512, .avx2, .scalar])
pub fn illegal_wasm_avx() -> () {}
-- 诊断：target feature `.avx512` is incompatible with domain `wasm.plugin` in ComplianceGate

-- 拒绝例 3：在 data_unit 上挂载仅适用于可执行代码的调度或寄存器分配叠加属性
^attrs.pipeline.joint_ra_sched(.bounded_unison)
static BAD_DATA_ATTR: u64 = 42u64;
-- 诊断：attribute `joint_ra_sched` requires a function atom, found `data_unit`
```

### 3. 四条依赖传播路径与跨目标共享 Helper 规则

在一个多域工程（例如一期同时包含 Host 原生可执行文件与自举编译的 Wasm Tier-1 规则插件）中，原子 CGU 集合并非由单一前端列表静态写死，而是沿四条确定性传播路径闭合生成：

1. **显式声明投影**：由第一层主路由属性确立根入口原子（支持 `fn`、`static` 及聚合声明），并锁定其 `domain` 与 `EntryRole.domain_entry(...)`。
2. **依赖闭包自动分化**：普通无路由属性的 helper 函数（以及被引用的普通 `static` 常量/表）沿实例化依赖图自动继承调用者的 `DomainId`；同一 helper 同时被 Host、Wasm（及二期 GPU/eBPF）使用时，自然分化为多个独立 `CguAtomKey`，各自走独立 Pass DAG、遵守各自域的 `TargetLayoutSpec` 与 `ComplianceGate`，并拥有独立缓存键。
3. **非函数实体原子化**：`static`、`VTable`、`OptionCase` 证人表与按需拉取的 `flurry_rt` 原语均作为一等原子进入调度集合，受同样的属性节区/对齐/水合分组控制，统一参与水合期的符号消解、GC 与 ICF。
4. **DAG 内 1→N 分叉**：支持单个源 CGU 在 Pass DAG 的某个节点中合法裂变为多个子 CGU，并带 `EntryRole.split_child(idx)` 重新投递回调度器继续执行后续 Pass：
   - 一期典型场景：`^attrs.pipeline.multiversion([.avx512, .avx2, .scalar])` 将单一源码函数分叉为 3 个目标特化实现原子 + 1 个带 CPUID/特性检测的 `synthetic_unit` 分发壳；
   - 二期自然承接：SPO 单源码观测程序在分叉节点自动切分为 `[EbpfSampler, HostObserver]`，分别流向不同域的水合节点。
5. **跨目标布局与 `build` 不变量协同**：
   - `build` 始终遵循源码归属与**默认指 Host Pipeline** 的既定规则，不在未显式投影时隐式改变构建语义；
   - `IirUnit` 保留逻辑 `TermId.ty_usize` / `ty_isize` 与逻辑字段投影 `ptr_field(idx)`，不在前端提前按 Host 的 64 位小端布局写死字节偏移；
   - 每个 `DomainId` 持有不可变 **`TargetLayoutSpec`**（指针位宽、字节序、最大对齐、地址空间模型、合法 intrinsic 集合与特性掩码），各域 Pass DAG 的第一跳固定执行 **`ComplianceGate`（目标合规门禁）**：
     1. 校验该原子依赖闭包不含当前目标域禁用的宿主操作（如在 `wasm.plugin` 沙箱中调用宿主原生系统调用或非受控内联汇编）；
     2. 校验所有引用的 intrinsic 与属性特征均位于该域 `TargetLayoutSpec` 白名单内；
     3. 校验不存在已提前固化为不兼容宿主位宽/对齐的常量布局假设；
     4. 门禁通过后，按该域 `TargetLayoutSpec` 将逻辑尺寸、对齐与 `ptr_field(idx)` 确定性物化为具体字节偏移。

#### `TargetLayoutSpec` 与 `ComplianceGate` 校验规程

为确保跨目标共享 helper 绝不会把宿主的 64 位小端假设悄悄带入 Wasm32 或二期设备端，`TargetLayoutSpec` 在目标域注册时冻结，并作为只读上下文传入 `ComplianceGate`：

```flurry
pub enum Endianness {
    little,
    big,
}

pub enum ComplianceErr {
    ForbiddenHostOp,
    UnsupportedIntrinsic,
    IncompatibleFrozenLayout,
    UnsupportedTargetFeature,
}

pub struct TargetLayoutSpec {
    pub domain: DomainId,
    pub ptr_width_bits: u16,            -- 例如 host.native = 64u16, wasm.plugin = 32u16
    pub max_align_bytes: u16,
    pub endian: Endianness,
    pub feature_mask: u64,              -- 该域允许使用的硬件/目标特性集合
}
```

`ComplianceGate` 按固定四步执行确定性校验，任一步失败即立即中止该原子进入后续 Pass DAG 并输出源码位置与违例原因：

1. **操作合法性检查**：遍历 `IirUnit` 指令流，拦截目标域明确禁止的宿主操作（如在 `wasm.plugin` 沙箱域中出现宿主原生系统调用或非受控原生汇编）；
2. **Intrinsic 与特性白名单检查**：核对所有 `intrinsic_op` 与 `^attrs.pipeline.multiversion` / 目标特性需求是否全部落在 `TargetLayoutSpec.feature_mask` 允许集内；
3. **布局冻结一致性检查**：确认 `IirUnit` 内不存在提前按宿主位宽写死的偏移常量或冲突的 `layout_match` 契约；
4. **目标布局物化**：将所有逻辑 `TermId.ty_usize`、`TermId.ty_isize`、`sizeof`/`alignof` 残余与 `ptr_field(idx)` 投影按 `TargetLayoutSpec` 确定性物化为具体字节偏移与机器位宽，随后移交 `IirUnit -> FlowIR` 转换。

#### DAG 1→N 分叉与重投递协议

当某个 Pass DAG 节点触发 1→N 分叉（例如一期 `^attrs.pipeline.multiversion([.avx512, .avx2, .scalar])` 或二期 SPO 切分）时，调度器执行以下确定性协议：

1. **子原子确定性命名**：父原子 `(domain, role, kind, augment_hash, physical)` 按确定性顺序产出 $N$ 个子原子，各子原子赋予 `EntryRole.split_child(0u32)` .. `EntryRole.split_child(N - 1)`，以及 1 个 `AtomKind.synthetic_unit` 分发壳（或桥接桩）；
2. **独立重投递与隔离缓存**：每个子原子携带各自特化的目标特征掩码（例如子原子 0 携带 `.avx512` 特征门禁，子原子 1 携带 `.avx2`）重新投递回 Pass DAG 的下游锚点继续编译，因此子原子之间 100% 并行且互不干扰缓存；
3. **水合期自动汇合**：分发壳通过 `ImportedRef` 引用全部特化子原子，并在 `Bridge` / `Merge` 阶段生成 CPUID 或特性标志分发跳转表；若在目标构建配置中某个版本被显式裁剪，水合期 GC 自动回收不可达子原子。

---

## 五、核心机制二：唯一中端 `FlowIR`、E-Graph 融合、SPL-PCSP 与第三方扩展

### 1. `FlowIR`：扁平 SoA RVSDG + 细粒度状态边 + Nesting Tree

`FlowIR` 是本编译栈中取代传统多套中端 IR 与多方言桥接层的**唯一中端载体**。整个数据结构采用与 `luna_pool` / `luna_body_ir` 同构的 DOD（Data-Oriented Design）扁平 `u32` 索引数组（Structure-of-Arrays，零堆指针链表，支持零拷贝 `mmap` 快照、确定性内容哈希与 O(1) Arena 整块回收）：

- **结构化区域节点（原生即 SPL 文法分解树）**：
  - `Seq`（串行组合 $\otimes$）：顺序衔接数据流与状态边；
  - `Gamma`（条件分支 / `DecisionDag` 多路判别 $\oplus$）：统一表达 `if`、`when`、`pattern enum` 多路分发与守卫分支，出口通过统一区域结果端口汇合，无需手动维护平铺基本块 Phi 节点；
  - `Theta`（尾条件结构化循环 $^\circledast$）：统一表达循环体、归纳变量与循环携带状态令牌，天然保证单一入口与结构化退出条件；
  - `Lambda`（函数/闭包区域）：封装独立可调用代码与显式捕获自由变量列表；
  - `Handle`（代数效应与错误行边界）：显式界定 `expr# { ... }` 效应处理器与 `expr! { ... }` 错误收敛域，确保中端优化绝不把带效应或错误的操作越界外提至处理器之外。
  - 结构化控制流一直保留到 `MachIR` / 目标发射前——既让循环与分支优化极度简洁，又让 `FlowIR -> target_wasm`（及二期 SPIR-V/WGSL）近乎 1-to-1 无损直译，彻底省去“先打平为 CFG 再用 Relooper/Stackifier 辛苦重构结构化控制流”的往返损耗。
- **细粒度线性状态/效应边（由 HO-DOSL 驱动）**：
  - 继承前端 `FnVerificationSummary` 与 HO-DOSL `separated` 事实，将互不重叠的内存区域、局部栈槽、只读常量段、`volatile` 访问、代数效应令牌与 `system()` I/O 拆分为**彼此独立的线性状态边**；
  - 消除全局跨方言缓冲化（如 `One-Shot Bufferize`）需求：依托 `Once` 仿射所有权与独立状态令牌，原地缓冲区复用、局部栈槽标量提升（SROA）、无别名加载重排与冗余 I/O 合并全部成为局部图重写，无需维护全局别名缓存。
- **Nesting Tree 作用域追踪（PLDI '26 *SSA without Dominance*）**：
  - 用基于自由变量集合的嵌套树（Nesting Tree）替代传统 CFG 支配树（Dominator Tree），对高阶闭包、`Lambda` 提升与零 TLS OSDC 续体实现 $O(n \log n)$ 轻量维护，无需在每次高阶控制流变换后重算支配边界。
- **零 `undef` / 零 `poison`**：
  - 所有整数与位向量算术显式区分 `checked` / `wrapping` / `saturating` 语义并附带显式 trap/error 出口边；
  - 完整保留 `BitVec<N>` 精确位宽、`pattern enum` 完备编码域（包括不可达位模式排除事实）以及 P0–P5 纯度等级标签。

#### `FlowIR` 扁平 SoA 核心表结构摘要

| SoA 数组 / 切片 | 元素内容 | 架构职责 |
|---|---|---|
| `regions: SoaVec<RegionRow>` | 区域类型（`Seq`/`Gamma`/`Theta`/`Lambda`/`Handle`）、父区域 ID、入参/出参切片范围 | 直接充当 SPL 文法分解树与 Nesting Tree 骨架 |
| `nodes: SoaVec<OpRow>` | 强类型 `OpTag`（含第三方方言 ID）、纯度等级（P0–P5）、结果类型、操作数切片 | 紧凑缓存友好扫描，支撑零指针树内容哈希 |
| `state_edges: SoaVec<StateEdgeRow>` | 令牌种类（`SeparatedRegion(id)` / `LocalSlot(id)` / `Effect(tag)` / `Volatile` / `Io`）、前驱/后继端口 | 强制线性串联有依赖的副作用，同时让互不相交的副作用天然并行 |
| `dom_facts: SoaVec<FactRef>` | 指向前端冻结的 `BitVec` 值域、HO-DOSL `separated` 对、`pattern enum` 编码域与 `^cold` 概率标注 | 无损喂给 `egglog`、SPL-PCSP 与 `MachIR` 调度器 |

#### 细粒度线性状态边如何压低 `statewalk width`

在粗粒度全局堆模型中，一个同时扫描输入缓冲区 `src`、向输出缓冲区 `dst` 写入解码结果并读取静态常量表 `LUT` 的循环，其所有内存读写必须串联在同一条全局状态边 `M_global` 上，导致无别名读写无法重排，且 E-Graph 提取器不得不求解高维约束。在 `FlowIR` 中，借助前端冻结的 HO-DOSL `separated(src, dst)` 与只读常量属性，同一 `Theta` 循环内部自动分化为三条互不阻塞的状态边：

```text
Theta(loop_vars: i, out_idx | state_in: S_src(ro), S_dst(rw), S_lut(const)) {
    -- 读取 src[i] 与 LUT[...] 仅依赖只读边，天然可向量化合并与乱序提前
    v_chunk  = load_vec32(src, i)          [uses: S_src]
    v_class  = classify(v_chunk, LUT)      [uses: S_lut]
    -- 写入 dst[out_idx] 仅消费并产出独立线性令牌 S_dst'，与 S_src 无反依赖
    S_dst'   = store_vec32(dst, out_idx, v_class) [consumes: S_dst -> produces: S_dst']
}
```

因为 `S_src` 与 `S_lut` 为只读视图且 `S_dst` 与二者严格分离，E-Graph 内部对 `classify(v_chunk, LUT)` 及其位向量/SIMD 等价类的所有重写都是纯局部变换；提取阶段 `Statewalk DP` 所需追踪的活跃状态宽度（`statewalk width`）降至极小常数，从而在不牺牲全局最优性的前提下保持毫秒级提取耗时。

### 2. 跨 CGU 按需内联与“内联后重写”

在单函数原子 CGU 架构下，如何在不退回重型全程序 Module 的前提下获得超越传统 LTO 的跨函数内联能力？答案是 **里程碑只读导入（Milestone Read-Only Import）**：

- **发布不可变 `InlineSummary`**：
  - 每个函数 CGU 完成早期 `FlowIR` 规范化后，冻结并向 `luna_pipeline` 索引发布一份不可变 **`InlineSummary`**，包含：归一化指令代价、P0–P5 纯度、寄存器压力估计、`^attrs.compilation.inline_mode` 强制/禁止标记、以及在满足内联预算时的紧凑只读 `FlowIR` 子图切片，附带独立内容摘要 **`inline_summary_hash`**；
  - 若被调函数体发生改动但归一化后的 `InlineSummary`（例如未被选入内联切片的冷辅助函数体修改）哈希未变，调用方直接命中缓存、零级联重编（Early Cutoff）。
- **单飞只读拉取与零 Phi 替换**：
  - 调用方 CGU 在 Pass DAG 的 `InlinePass` 节点上按需单飞拉取被调方的 `InlineSummary`，并把实际内联的每个 `callee.inline_summary_hash` 记录进调用方的缓存依赖键；
  - **在 RVSDG 上执行内联只需把被调方的 `Lambda` 体直接替换调用点的 `Apply` 节点**——直接对接数据端口与线性状态边，**零基本块拆分、零支配树修复、零 Phi 节点重写**！
- **内联后重写仍在同一份 `FlowIR` 上完成**：
  - 跨函数边界打通后（例如 `std.simd` 向量原语 + `BitVec` 位切片 + `json_kit_neo` 字节分类在一次内联后融合成单一热循环区域），紧接着在**同一份 `FlowIR`** 上无缝触发内联后结构重写、模式自动机提升、扫描循环向量化与 E-Graph 等式饱和，不存在跨 IR 导出/导入壁垒；
- **彻底收编并瘦身现有优化散落逻辑**：
  - 目前散落在 `fcu_iir` 与 `backend_llvm` 发射器中的 `opt_inline_effects`、`opt_bitvec`、`opt_scan`、`match_dag`、`digit_chunk`、`str_match` 六组特化优化全部收编为 `FlowIR` 上可独立单测、可按属性组合的标准 Pass，大幅缩减后端代码体积。

#### `InlineSummary` 变更与增量缓存失效决策表

| 变更场景 | `callee.interface_hash` | `callee.inline_summary_hash` | 对调用方原子 CGU 的缓存影响 |
|---|---|---|---|
| 修改未被选入内联切片的冷函数实现 | 不变 | 不变 | **直接命中缓存（Early Cutoff）**，调用方零重编 |
| 修改已被内联热辅助函数的内部实现 | 不变 | 变更 | 仅失效实际消费该 `callee.inline_summary_hash` 的直接/传递调用方 |
| 修改被调函数的公开类型签名或错误/效应行 | 变更 | 变更 | 触发依赖该签名的前端检查与全部调用方原子 CGU 重编 |
| 仅变更某单一调用方上的 `^attrs.pipeline.with_rules` | 不变 | 不变 | 仅该调用方自身的 `augment_hash` 变更，其他调用方与被调方零重编 |

### 3. 双档 E-Graph 融合与 `Statewalk DP` 提取

E-Graph 在本栈中**不是**第二套独立中端 IR，而是直接内嵌在 `FlowIR` 区域之上的等式饱和视图（借鉴 `eqsat` 零序列化嵌入思路，规避跨 IR 转换与重建税），并按优化档位精确分流：

| 档位 | 饱和与提取机制 | 理论依据与 Flurry 协同 |
|---|---|---|
| **常规 / `-O1` 档** | **无环仅追加 `ægraph`** + 定向规范化规则 | EGRAPHS @ PLDI '23（Cranelift）：近似线性时间、无破坏性 `rebuild()`，在极低编译时开销下快速消去常见代数冗余、公共子表达式与位操作化简 |
| **`max-opt` / 规则包档** | **有界 `egglog` + `Slotted E-Graphs` + `Statewalk DP` 提取** | ① **PLDI '23 `egglog`**：将 `BitVec` 值域、完备 `pattern enum` 编码域、HO-DOSL `separated` 事实与代数重写纳入统一关系不动点同步求解；<br>② **PLDI '25 `Slotted E-Graphs`**：将 RVSDG 区域参数、循环归纳变量与 OSDC 绑定器作为一等槽位，直接按槽位等价合并，避免 $\alpha$-等价展开导致的指数级节点复制；<br>③ **OOPSLA '26 `Statewalk DP`**：针对有副作用 RVSDG 的免 ILP 多项式级提取——因 HO-DOSL `separated` 已把粗状态边切细，**`statewalk width` 天然极小**，在数毫秒内按目标微架构代价模型提取全局最优子图 |

#### SMT 等价验真、预算兜底与 `verified` 门禁

承接 [Proposal 0001](0001-posterior-superoptimization-and-rule-packages.md)、[Proposal 0007](0007-bitvec-and-matching-automata.md) 与 [Proposal 0008](0008-simd-superoptimization.md) 的形式化纪律：

1. **规则准入条件**：所有后验超优化重写规则必须满足：
   $$P(x) \Longrightarrow \operatorname{defined}(\text{rhs}, x) \land \text{rhs}(x) = \text{lhs}(x)$$
   其中前提 $P(x)$ 由 `egglog` 事实库中的 `BitVec` 范围、对齐、纯度与非别名关系静态兑现；规则必须经 SMT 求解器核验并签发 `ProofCert` 后方准入有效规则池。
2. **基准降码兜底（Reference Lowering）**：任何进入 E-Graph 饱和的 `FlowIR` 区域必须始终保留原始合法基准降码作为零风险候选。当节点数达到硬上限、饱和步数/燃料耗尽、提取阶段 `statewalk width` 超阈值或 SMT 返回 `Unknown` 时，引擎立即安全回退至已验证候选或基准降码，绝不引入未定义行为或不可控编译尾延迟。
3. **与 [Proposal 0014](0014-comptime-matching-mu-logic.md) 的协同**：对于 `verified` 函数，任何后验重写应用均需在交付报告中按变换分栏披露其证据来源（重放推导或具名受信任判定器），未通过适用域校验的可选重写禁止静默应用。

#### `FlowIR` 嵌入式 E-Graph 饱和与安全回退执行流

在 `max-opt` 档位下，单个 `FlowIR` 区域进入 E-Graph 视图时严格按六步执行，任何一步触及资源阈值即零失真退回基准降码：

1. **子图锚定与基准锁定**：识别当前纯计算或细粒度线性状态子图，冻结其原始 `FlowIR` 片段作为 `ReferenceLowering` 兜底候选；
2. **事实注入**：将前端与 `dom_facts` 中的 `BitVec<N>` 值域、完备 `pattern enum` 编码域、HO-DOSL `separated` 对以及目标特征掩码写入 `egglog` 关系库；
3. **槽位等价饱和**：按有界迭代步数（fuel）与总 E-Node 上限执行内置及挂载的 Tier 0/1 规则包重写，借 `Slotted E-Graphs` 直接在槽位层完成绑定变量 $\alpha$-等价合并；
4. **`Statewalk DP` 提取**：统计当前子图活跃线性状态边数（`statewalk width`）；若在预算阈值内，按目标 CPU 微架构延迟与吞吐代价模型执行多项式级 `Statewalk DP` 提取最优候选；若超阈，立即截断并退回 `ægraph` 定向结果或基准降码；
5. **SMT `ProofCert` 核验门禁**：确认提取结果所引用的每条非内核内置重写规则均持有有效 `ProofCert` 且满足当前目标特征前提；
6. **原地回写 `FlowIR`**：仅替换被选中的最优子图，保留外围 `Seq`/`Gamma`/`Theta`/`Handle` 骨架与线性状态边守恒，全程零跨 IR 序列化开销。

### 4. SPL-PCSP 统一中后端优化框架

直接利用 `FlowIR` 原生即 **SPL（Series-Parallel-Loop）文法分解树** 的结构红利（`arXiv:2507.16660` / ASPLOS '25 / OOPSLA '23），用同一套树上两遍动态规划引擎统一承担多项经典优化，取代传统依赖平铺 CFG 的迭代不动点分析：

- **$O(n)$ 非迭代数据流分析**：活跃变量、可达定义、逃逸分析与稀疏条件常量传播沿 SPL 树执行自底向上综合 + 自顶向下继承两遍计算即可收束，时间复杂度严格线性，彻底消除深度嵌套循环下迭代工作表反复震荡的开销；
- **LOSPRE（生命周期最优推测部分冗余消除）**：在固定小表达式域下以 $O(\lvert G \rvert \cdot \lvert D \rvert^6)$ 精准消除跨分支与跨循环的冗余计算，同时将寄存器生命期纳入目标函数，**严格禁止盲目把循环内廉价表达式外提至循环外拉长跨循环活跃区间**——从算法根源消除因激进 LICM 推高热点循环寄存器压力而诱发大规模栈 spill 的问题；
- **分支调度与 `^cold` 自动外提**：依据 P0–P5 纯度等级安全重排只读守卫与提前失败判断、合并公共错误续点，并将 `^cold` 路径、错误构造、转义慢路径与异常清理代码自动拆分外提至 `.text.cold` 节区，使热循环体紧凑地驻留在 32 KB L1 指令缓存中。

### 5. 第三方四类扩展协议（强类型单核 + `Exo 2` Cursor + 三层沙箱）

第三方生态包无需修改编译器内核源码、无需维护外部 TableGen 生成器，通过 **4 个正交扩展面**介入新编译栈，执行权限与安全信任边界严格对齐 [Proposal 0002](0002-meta-runtime-invoke-and-layered-execution.md)：

| 扩展面 | 第三方如何编写 | 安全与信任边界 |
|---|---|---|
| **1. 自定义方言（Dialect Vocabulary）** | 借鉴 **POPL '25 `MimIR`** 强类型核思路：用纯 Flurry `enum` + trait 在 `FlowIR` 注册新 Op 族，显式声明纯度上界、所需状态/效应边、输入输出类型约束与降码契约 | 编译器核静态校验每条方言 Op 不违反 `FlowIR` 线性状态守恒与纯度单调性；严禁逃逸未检查任意类型 |
| **2. RVSDG 结构重写 & 用户态调度（`Exo 2` Cursor）** | 借鉴 **ASPLOS '25 `Exo 2`**，由 `meta.flow` 暴露极小 TCB 的 **`Cursor`** 抽象（安全修改 `Actions` + 性质查询 `Inspection` + 稳定句柄 `References`），支持第三方以普通 Flurry 库编写循环分块、融合、展开、向量化、分支重排与内联后重写策略 | 每个微原语由编译器核依据 HO-DOSL `separated` 与 P0–P5 纯度实时守卫等价性，语义合法性由极小 TCB 担保 |
| **3. E-Graph 后验超优化规则包** | 沿用 [0001](0001-posterior-superoptimization-and-rule-packages.md) 规则包形态，挂载于 `FlowIR` 的 E-Graph 节点，可附带目标微架构代价覆写 | **Tier 0**：纯声明式 `comptime` 规则 + 必过 SMT 验真（零外部代码执行）；<br>**Tier 1（默认插件）**：经 `target_wasm` 编译的 WASM 沙箱（零 WASI I/O、燃料/内存硬限额、内容哈希缓存）；<br>**Tier 2**：工程显式白名单授权的外部受信任进程（如离线 `z3`/`bitwuzla`） |
| **4. 自定义 Pass DAG 节点 / 目标后端 / 水合器** | 实现 `PipelinePass` / `TargetEmitter` / `Hydrator` 协议，通过平坦 DOD 快照交换 `FlowIR` / `MachIR` / `CguProduct` | 硬门禁：不得改写 `interface_hash`、不得突破已签发的 `CertifiedBound`、对 `verified` 函数仅允许内核校验或携带 `ProofCert` 的变换 |

#### 第三方强类型方言与 `Exo 2` `Cursor` 调度示例

```flurry
use meta.flow.{Cursor, FlowOpDialect, PurityBound, ScheduleErr, StateReq};

-- 1. 声明强类型自定义方言 Op 族（无需 TableGen）
pub enum JsonScanOp {
    classify_chunk_32,    -- 输入 BitVec<256>，输出结构字符与转义掩码对
    prefix_xor_quotes,    -- 计算引号内部状态的无分支前驱异或掩码
}

impl FlowOpDialect for JsonScanOp {
    comptime fn purity(self) -> PurityBound {
        PurityBound.p5_total_pure
    }

    comptime fn state_req(self) -> StateReq {
        StateReq.none
    }
}

-- 2. 用普通 Flurry 函数编写用户态 Exo 2 Cursor 调度策略（TCB 由内核原语守卫）
pub comptime fn schedule_scan_loop(root: Cursor) -> !ScheduleErr Cursor {
    let loop_cur = root.find_first_theta()!;
    -- 将标量扫描循环按 32 字节分块；内核依据 HO-DOSL separated 与纯度校验合法性
    let tiled = loop_cur.tile_theta(32usize)!;
    -- 外提冷错误与转义分支至 .text.cold 区域
    let cold_split = tiled.outline_cold_gamma()!;
    cold_split
}
```

#### 第三方扩展的拒绝边界示例

```flurry
-- 拒绝例：试图在用户态 Cursor 调度中越过有状态的 system() I/O 边重排循环读写
pub comptime fn illegal_reorder_io(root: Cursor) -> !ScheduleErr Cursor {
    let seq = root.find_first_seq()!;
    -- 若相邻两节点共享同一条线性 StateEdge.Io 令牌，swap_adjacent 必返回 ScheduleErr.StateConflict
    seq.swap_adjacent(0usize, 1usize)!
}

-- 拒绝例：自定义方言宣称纯度 p5_total_pure，却在降码契约中写入全局 static var
-- 编译器核在校验方言降码模板时检测到线性状态边泄露，直接拒绝注册该方言。
```

#### 自定义 Pass 与水合器的硬门禁协议契约

第四类扩展面（自定义 `PipelinePass` / `TargetEmitter` / `Hydrator`）通过强类型 trait 契约与内核交互，所有错误类型遵循 `PascalCase` + `Err` 命名规范，并在返回阶段自动接受内核硬门禁校验：

```flurry
pub enum PassErr {
    InvalidAnchor,
    StateEdgeLeak,
    InterfaceHashMutated,
    CertifiedBoundExceeded,
    MissingProofCert,
    Unimplemented,
}

pub trait PipelinePass {
    assoc InputIr: Type;
    assoc OutputIr: Type;

    comptime fn anchor(self) -> PassAnchor;
    fn run(self, input: Self.InputIr) -> !PassErr Self.OutputIr;
}
```

每次 `run` 返回后，调度器自动验证三项不可绕过门禁：
1. 输出制品的 `interface_hash` 与输入完全一致，违者返回 `PassErr.InterfaceHashMutated`；
2. 对已签发 `CertifiedBound` 的原子，新帧上限不超过既定契约，违者返回 `PassErr.CertifiedBoundExceeded`；
3. 若目标函数为 `verified` 等级且变换不在内核白名单内，必须附带可校验的 `ProofCert`，违者返回 `PassErr.MissingProofCert`。

#### 第三方规则包与插件三层执行沙箱边界对照

| 执行层级 | 执行载体 | I/O 与系统访问权限 | 资源与确定性控制 | 失败或超限行为 |
|---|---|---|---|---|
| **Tier 0** | 纯声明式 `comptime` 重写规则与静态代价表 | 无外部代码执行 | 必过 SMT 验真并签发 `ProofCert`；规则内容哈希入缓存键 | 未通过验真的规则禁止入池，直接报编译诊断 |
| **Tier 1（默认插件）** | 经 `target_wasm` 自举编译的 Wasm32 模块 | 严格零 WASI I/O，禁止网络/文件/时钟访问 | 硬燃料（fuel）上限、线性内存上限、返回字节长度上限、全平坦数据复制与内容哈希缓存 | 沙箱不可用、超燃料或异常退出时安全回退基准降码或报错，**绝不静默降级为宿主原生执行** |
| **Tier 2** | 工程配置显式白名单授权的外部受信任子进程（如离线 `z3` / `bitwuzla`） | 按白名单受限子进程调用 | 独立进程超时控制；结果必须通过宿主规范化解码与独立核验 | 执行授权不等于公理信任；返回 `Unknown`、超时或畸形输出时回退基准降码 |

---

## 六、核心机制三：双档前沿 `MachIR` 后端（打穿 20× Debug 与综合 +5% / 极限 +20% `max-opt`）

本编译栈不试图用一套沉重的单通道后端同时兼顾“极速日常开发编译”与“极限发布性能”。基于原子 CGU 与 Typed Pass DAG，后端在进入代码生成前天然分流为两条清晰且共享同一语义锚点的路径：

### 1. `debug`（`-O0`）极速路径：借鉴 `TPDE`（CGO '26）——目标比 `LLVM -O0` 快 ≥ 20×

- **零二次降级、单遍融合出码**：
  - 跳过 `MachIR` 重型构图、活跃矩阵构造与所有多遍中后端优化，直接消费轻量规范化后的 `FlowIR`；
  - 执行 **1 遍极轻预分析**（仅线性扫描记录基本块顺序、每个 SSA 值的最后使用点与局部栈槽静态偏移布局）+ **1 遍融合代码生成**（在单次前向遍历中同步完成快速指令选择、基于空闲位图的单遍寄存器分配、原生 `x86_64` 机器字节流直接编码以及紧凑行号调试表发射）；
  - 跨基本块控制流跳转目标通过轻量前向补丁表（fixup list）在同一次扫描结束时 O(1) 原地回填，无需外部汇编器或二次重编码。
- **为何能稳定突破 $20\times$ 红线（四项乘数叠加）**：
  - `TPDE` 论文在单线程消费重型 LLVM-IR 时已实测比 `LLVM -O0` 快 **8–24×**（且生成代码运行性能保持在 $\pm 9\%$ 范围内）；
  - 在 Flurry 编译栈中，这一优势进一步叠加四项结构性加速：
    1. **零 LLVM-IR 构造、序列化与反解析税**（直接消费内存扁平 `FlowIR`）；
    2. **原子 CGU 全核无锁并行**（每函数独立 `TPDE` 发射，零 Module 锁竞争）；
    3. **零 `.o` 文件往返**（直接写出 `mmap` DOD `CguProduct`）；
    4. **`Wild` 风格毫秒级增量热补丁水合**（免除系统 `ld` 进程启动与全量符号表重建）。
  - 四者叠加后，冷/热编译速度相对 `LLVM -O0 + ld` 具备超过 $20\times$ 的结构性裕量。

#### `TPDE` 单遍融合执行流拆解

1. **轻量预分析遍（线性时间 $O(N)$）**：
   - 沿 `FlowIR` 的结构化区域做一次前向 DFS，直接确定基本块线性发射序（无需后处理排序）；
   - 为每个 SSA 值记录最后使用点序号（`last_use_idx`），作为单遍寄存器回收触发条件；
   - 为逃逸或取地址的局部槽位一次性分配固定负帧偏移（`rbp - offset`），同步确定函数基础栈帧布局。
2. **单遍融合出码（线性时间 $O(N)$）**：
   - 维护 64 位寄存器空闲位图与极简值位置表（`ValueLoc.reg` / `ValueLoc.stack` / `ValueLoc.imm`）；
   - 逐节点匹配固定低开销指令模板，直接调用 `BitVec` 编码器向 `.text` 字节缓冲追加 `x86_64` 指令字节；
   - 当值到达 `last_use_idx` 时立即归还物理寄存器位；若寄存器池耗尽，按最远下次使用或固定槽策略即时溢出；
   - 前向条件/无条件跳转记录到紧凑 `FixupEntry` 切片，到达目标块首地址时 O(1) 原地回填相对偏移；
   - 同步向紧凑行号表追加 `(pc_delta, span_id)`，完成即封装为 `ProductPayload.native_sections`。

### 2. `max-opt`（`-O3 --native-target`）极致路径——综合平均快 ≥ 5%、极限场景快 ≥ 20%

#### A. 全程保持 SSA 的扁平 DOD `MachIR` 与四项前沿核心数据结构

1. **指令选择（声明式模式匹配 + `BitVec` 原生编码，告别外部 TableGen 与汇编器）**：
   - 采用声明式模式匹配与分相 E-Graph 规则将 `FlowIR` 节点降码为目标 ISA 指令；
   - ISA 机器码编码直接用 Flurry **`BitVec<N>` + `pattern enum` + `^attrs.packed.bit`** 编写，直接向节区缓冲发射机器字节流（零外部 `as` 汇编器往返）；
   - **ASPLOS '24 `Crocus` 风格模块化 SMT 验真**：借助 Flurry 零 `undef`/`poison` 语义，将每条标量与位向量指令选择规则自动翻译为 SMT-LIB，对照形式化 x86-64 ISA 语义规格自动验证等价性，并纳入 CI 强门禁；
   - **ASPLOS '24 `Isaria` / OOPSLA '26 `ACT` 路线**：面向 AVX2 / AVX-512 / BMI2 / PCLMUL（及二期 SVE/RVV/GPU），支持离线从形式化 ISA 规格自动合成向量重写规则并冻结为已验真规则包。

   ```flurry
   -- 示意：用 Flurry 原生 BitVec 与 ^attrs.packed.bit 声明式表达 x86-64 编码位段（零 TableGen / 零外部汇编器）
   ^attrs.packed.bit
   pub struct RexByte {
       pub fixed: BitVec<4usize>,   -- 固定前缀 0b0100
       pub w: BitVec<1usize>,       -- 64 位操作数宽度标志
       pub r: BitVec<1usize>,       -- ModRM.reg 扩展位
       pub x: BitVec<1usize>,       -- SIB.index 扩展位
       pub b: BitVec<1usize>,       -- ModRM.rm / SIB.base 扩展位
   }

   ^attrs.packed.bit
   pub struct ModRmByte {
       pub mode: BitVec<2usize>,
       pub reg: BitVec<3usize>,
       pub rm: BitVec<3usize>,
   }
   ```

2. **指令调度（解开“指令调度 vs 寄存器分配”相序死结）**：
   - 每个基本块/超块构建扁平 **CSR（Compressed Sparse Row）数据依赖图（DDG）**，边权精确编码真实指令延迟（latency）以及经 HO-DOSL 精化后的极稀疏内存与效应依赖边；
   - **Pre-RA 调度**：引入 **CC '22 图归约 + 寄存器压力感知调度**，在调度队列中动态追踪每类寄存器文件（GPR / XMM-YMM-ZMM / Mask）的实时 `LiveCount` 与峰值压力，在**不诱发多余寄存器溢出**的硬约束下优先隐藏长延迟访存与乘法/向量指令；
   - **Post-RA 调度**：在物理寄存器已确定后，结合目标 CPU 微架构**发射端口与延迟保留表（Reservation Table）**重排无冲突指令，填满乱序执行前端与端口气泡。

3. **三档融合寄存器分配（全程保持 SSA 至着色后！）**：
   先在有意义的 SPL 结构边界（`Theta` 循环出入口、冷 `Gamma` 分支臂、跨函数调用点）执行受控活跃区间分裂（live-range splitting），随后按每个函数/区域的实际边界活跃压力与热点级别精确分流至三档分配引擎：

   | 分流档位 | 触发条件 | 核心算法与数据结构 | 预算/退化保障 |
   |---|---|---|---|
   | **档位 1：SPL 文法分解 DP**（快路与核心热循环） | 中低边界压力 / 轻度溢出，且多层带标签 `break` 深度在阈值内 | **ASPLOS '25 SPL 文法 DP**：沿 `FlowIR` 继承的 SPL 树自底向上求解；`return` 与 `!` 错误早退的局部活跃集 $L=\emptyset$ 带来零维度开销；无溢出区域微秒级求得**全局精确零 `mov` Coalescing 分配**；轻度溢出热循环在状态/Beam 预算内求最小代价 Spill + Coalescing | 超状态/Beam 或深度阈值时无损切换至档位 3 |
   | **档位 2：有界 `Unison` 联合求解**（极核心小型热内核） | 体积小、热点极高（如内层 SIMD/编解码主循环，自动识别或 `^attrs.pipeline.joint_ra_sched(.bounded_unison)` 指定） | **TOPLAS '19 `Unison`**：在严格超时预算内把活跃区间切分、Coalescing、Spilling、重物质化（rematerialization）与指令调度联合建模为单一组合约束求解问题，消除 RA 与调度之间的相序损失 | 严格时间/节点预算，超时无缝回落至档位 1 或档位 3 |
   | **档位 3：SSA 弦图解耦分配**（高压大函数兜底） | 任意高压大函数、超 DP 阈值区域或前两档超时回退 | 利用 **SSA 干涉图必为弦图（Chordal Graph）** 的数学定理彻底解耦溢出与着色：① 沿支配/SPL 树运行 **Loop-aware Belady's MIN** 将所有程序点压力精准压至 $\le k$（溢出自动外推至循环外与冷路径）；② 近似线性时间完成**必成功的弦图 $k$-着色 + 偏好合并**（仅维护紧凑 `LiveSet` 位图，零 $O(n^2)$ 邻接矩阵） | 确定性多项式上界，100% 保证合法完成 |

   - **退出 SSA（Parallel Copy Lowering）**：三档分配均在 SSA 形式下完成物理寄存器与栈槽着色，最后一步统一将 Phi 边界并行拷贝降码为无冲突的最小交换/移动序列；
   - **全路径线性时间分配合法性校验器**：借鉴 `regalloc2` checker，在分配完成、出码前以线性时间独立核查每一个操作数的定义、活跃性与寄存器/栈槽一致性，彻底阻断分配器静默误编译。

   #### SSA 弦图解耦分配与校验的五步流水线

   在高压大函数进入档位 3 时，整个分配过程保持严格确定性与近线性复杂度：
   1. **SPL 结构边界分裂**：在 `Theta` 循环头尾、`Gamma` 冷分支入口与函数调用点插入受控拷贝，使热内层循环与冷外层区域可独立着色；
   2. **Loop-aware Belady's MIN 溢出阶段**：沿支配/SPL 树遍历每个基本块，仅当某寄存器类别的实时活跃集合大小超过硬件寄存器数 $k$ 时驱逐最远使用值，并将重载（reload）优先放置在热循环边界之外或冷分支之内，完成后保证任意程序点活跃数 $\le k$；
   3. **弦图完美消除序 $k$-着色**：因 SSA 干涉图必为弦图且最大团规模已被步骤 2 压至 $\le k$，只需按完美消除序（即支配树前序）线性扫描一次，参考副本合并（coalescing）偏好即可 100% 确定性找到合法 $k$-着色，无需构造 $O(n^2)$ 冲突邻接矩阵，也不需要回溯重算；
   4. **Parallel Copy Lowering**：将每个块边界的并行赋值集合分解为有向传递链与环，优先按拓扑逆序发射 `mov`，遇寄存器置换环时用空闲暂存寄存器或 `xchg` 破环；
   5. **线性时间事后合法性校验**：从入口按基本块状态传播每个物理寄存器与栈槽当前持有的 SSA 值编号，独立验证每条指令的读操作数均匹配定义值、跨调用活跃值仅驻留在 callee-saved 寄存器或栈槽中，校验失败即直接触发内部编译器错误（ICE）中止发射。

4. **代码与数据布局**：
   - 每个函数的紧凑基本块相对偏移、跳转目标与分支权重元数据随 `CguProduct.payload.native_sections.bb_layout` 进入水合层；
   - 水合期基于全域调用图与冷热剖面统一执行 **ASPLOS '23 `Propeller` + `Ext-TSP` 基本块链重排**（无需对已编码机器码执行二进制反汇编）与 **PLDI '22 缓存感知局部数据/栈帧排布**，提升 L1 指令与数据缓存命中率。

#### B. 达成综合 `+5%` / 极限 `+20%` 超越 `LLVM -O3 --native-target` 的六项量化来源

综合基准集平均 `+5%`、核心热点极限场景 `+20%` 并非依赖单一微基准技巧，而是 Flurry 端到端六项可独立归因的结构红利叠加：

1. **领域高层语义保留 + 后验超优化规则包**：`pattern enum` 字节扫描自动提升为 AVX2/AVX-512 块扫描 + [Proposal 0008](0008-simd-superoptimization.md) 单表 `vpmaxub+vpshufb` 合成 + `BitVec` `pdep`/`pext`/`pmaddubsw` 同余饱和，彻底消除 256 字节 LUT 查表瀑布（实测核心扫描指令数降 2–8×）；
2. **HO-DOSL `separated` + P0–P5 零别名/零 `poison` 红利**：激进消除安全边界检查、冗余重读与跨纯段阻塞，释放传统后端因别名保守而放弃的 SIMD 向量化与公共表达式复用；
3. **LOSPRE（SPL-PCSP）+ 三档精确/联合寄存器分配**：根治 `decode_json_raw` 等热点函数中因盲目外提与启发式分配引发的 35%+ 栈 spill 风暴与巨型栈帧；
4. **原生零 TLS OSDC 效应与自由私有调用约定 + 水合期 IPRA**：包内非导出私有函数摆脱固定 C ABI 寄存器保留约定，自底向上收缩寄存器破坏集，消除大量无意义的 callee-saved 栈保存与恢复；
5. **自动 `^cold` 拆分 + 水合期全程序 `Ext-TSP` 块重排**：把热循环与热调用链压成高 fall-through 连续指令流，将热工作集紧凑收敛进 32 KB L1 I-Cache；
6. **CGU 原生 `flurry_rt` 全程内联与多版本特化**：`memcpy`/`memcmp`/`u128` 与 OSDC 续体切换原语作为普通原子 CGU 直接内联进热循环，并充分利用 `--native-target` ISA 特性（AVX2 / AVX-512 / BMI2）。

#### M4 性能基准报告的归因拆解矩阵

为杜绝不可复现的跑分汇报，M4 性能验收必须对固定基准矩阵输出双档分项报告（均对照同机同 ISA 的 `LLVM -O3 --native-target`）：

| 基准分组 | 代表负载 | 默认 `max-opt` 目标归因 | 叠加后验规则包目标归因 |
|---|---|---|---|
| **极限热点靶场** | `std.text.utf8`、`packages/json_kit_neo` | LOSPRE + 三档 RA 消 spill + `^cold`/`Ext-TSP` + 零别名向量化 | 叠加 `pattern enum` AVX2/AVX-512 块扫描与 `vpmaxub+vpshufb` / `BitVec` 同余合成（目标 $\ge +20\%$） |
| **编译器自举负载** | `compiler-neo` 自身前端与中后端热点 | 私有调用约定 + 水合期 IPRA + 32 KB L1 I-Cache 热链布局 + `flurry_rt` 内联 | 叠加词法/解析状态机与表查找规则包 |
| **综合通用套件** | 容器（哈希表/树）、算术内核、状态机 | HO-DOSL 去边界检查 + `Statewalk DP` 冗余消去 + 缓存感知局部数据排布 | 仅挂载通用标准规则包，严禁针对单一用例特判（综合几何平均 $\ge +5\%$） |

### 3. 一期目标后端矩阵

- **`target_x86_64`（一期主战目标）**：完整覆盖 Linux x86-64（含基准标量、SSE2、SSSE3、PCLMUL、AVX2、AVX-512、BMI1/BMI2），同时支持 `TPDE` 极速档与 `max-opt` 极致档；
- **`target_wasm`（一期自举插件目标）**：由 `FlowIR` 结构化 RVSDG 直接无损译出 Wasm32，既可产出用户 Wasm 产物，又直接承担 **[Proposal 0002](0002-meta-runtime-invoke-and-layered-execution.md) Tier-1 规则包与 Pass 插件的自举编译**（无需依赖 LLVM 生成 Wasm）；
  - 因 `FlowIR` 原生保留结构化控制流，`target_wasm` 无需引入 Relooper 或 Stackifier 图重构算法：`Seq` 顺序发射、`Gamma` 直接译为嵌套 `block` / `if` / `br_table`、`Theta` 直接译为结构化 `loop` + 尾条件 `br_if`、`Lambda` 直接对应 Wasm 函数节、`Handle` 展开为显式错误/效应返回协议，确保插件编译快且结构清晰。
- **`backend_llvm`（一期对拍预言机）**：降格为普通叶子管线，用于全程三方 differential testing 与精确性能基准对拍，M4–M5 达标后退居可选外部包。

---

## 七、核心机制四：前端对后端属性的双向单飞反射与单调上界契约

本机制直接解决 `meta.runtime.bounded_stack_bytes`（支撑 [Proposal 0004](0004-zero-tls-effect-abi-and-osdc-unwinding.md) 中 `BoundedStackPool<slot_bytes>` 百万并发协程的精确栈槽定容）以及更广泛的硬件/代码生成属性反射（单函数帧上限、调用闭包总栈深、机器码体积，以及二期 GPU `shared_mem_bytes` / `register_count`、eBPF 512 字节栈限），彻底消除“前端靠保守经验值猜栈帧、后端黑盒变动导致运行期栈溢出”的结构性断层。

### 1. 双向闭环：Pull 精确查询 + Push 预算约束

1. **Pull 精确单飞反射（`ensure_cgu_facts`）**：
   - 当 `comptime` 或 `elab` 阶段查询某个函数或调用闭包的真实机器属性（如 `meta.runtime.bounded_stack_bytes(worker)`）时，向 `luna_pipeline` 调度器发起单飞查询 `ensure_cgu_facts(target_cgu_key)`；
   - 调度器仅沿被查询目标的静态调用闭包执行轻量化 `FlowIR -> MachIR` 寄存器分配与真实栈帧布局计算，返回**机器级精确指标证书 `CguMetricCert`**。对协程闭包的计算严格遵守 [Proposal 0004](0004-zero-tls-effect-abi-and-osdc-unwinding.md) 的栈切换规则：
     - 在未处理的 `Capturing` / `Async` 效应 `perform` 边界处截断（控制权切回宿主/调度栈，不计入当前协程槽深）；
     - OSDCU 异常展开的 `Drop` 清理链在主栈 `S0` 上执行，不计入受限协程栈槽；
     - **完整涵盖调用闭包内按需拉取的所有 `flurry_rt` 原子 CGU**（如软件算术或内存原语），绝不因运行期原语隐藏在外部 `.a` 中而漏算栈深；
   - **因果环检测**：直接复用 `Fcu` 现有的跨线程 `WaitGraph`。常规跨函数反射（例如 `main` 反射 `worker` 的栈深以实例化 `BoundedStackPool<N>`）天然无环，且查询结果按内容哈希缓存；若用户写出真因果自引用环（`f` 自身的返回类型、栈数组尺寸或函数体依赖 `frame_bytes(f)`），`WaitGraph` 立即精准截获并报告因果环诊断。
2. **Push 声明式预算约束**：
   - 用户或库可显式向目标函数施加硬预算契约（如 `require_bounded_stack_bytes(f, 1024usize)` 或 `^attrs.codegen.max_frame(512usize)`）；
   - 该预算作为 `HydrationContract.certified_max_frame { bound_bytes }` 注入目标 CGU 的 Pass DAG，由寄存器分配器（限制 spill 槽数与内联膨胀）与帧布局器作为硬约束校验；
   - 当系统需要打破自限定递归/反射边界时，Push 预算同样可作为显式契约截断点，将双向依赖转化为可独立验证的上界检查。

#### 双向后端反射的合法用法与因果环拒绝示例

```flurry
-- 合法例（Pull 单飞反射）：主调度入口查询协程 worker 的精确栈帧闭包上限，用于定容百万协程池
pub fn worker_task(req: Request) -> #yield_now () {
    -- 具体协程逻辑；未处理 #yield_now 处在栈深闭包计算中截断
    yield_now()#;
}

pub fn spawn_pool() -> () {
    -- 编译期单飞触发 ensure_cgu_facts(worker_task)，锁定 CertifiedBound
    const slot_bytes: usize = meta.runtime.bounded_stack_bytes(worker_task);
    let pool = BoundedStackPool<slot_bytes>.new();
    -- ...
}

-- 合法例（Push 硬预算约束）：对中断/核心热路径强制施加 512 字节单帧上限
^attrs.codegen.max_frame(512usize)
pub fn fast_dispatch(pkt: Slice<u8>) -> u32 {
    -- 若寄存器分配或内联导致帧超过 512 字节，编译期直接报错拒绝
    0u32
}

-- 拒绝例（因果自引用环）：函数体内部缓冲区尺寸直接依赖自身栈帧大小
pub fn cyclic_frame() -> usize {
    const my_bytes: usize = meta.runtime.bounded_stack_bytes(cyclic_frame);
    let buf: Array<u8, my_bytes> = Array<u8, my_bytes>.from_repeat(0u8);
    buf.len()
}
-- 诊断：causal dependency cycle detected in WaitGraph while resolving `ensure_cgu_facts(cyclic_frame)`
```

### 2. 防漂移铁律：**单调上界契约（Monotonic Upper-Bound Invariant）**

为了杜绝“前端反射时算得 384 字节，后续 `max-opt` 内联或水合期优化把栈帧涨到 512 字节导致运行时溢出”的经典双轨漂移问题，本提案确立不可违背的单调上界契约：

1. **签发即冻结**：任何曾被前端反射读取过的上界指标，一旦签发即作为不可变 **`CertifiedBound`**（对应 `HydrationContract.certified_max_frame`）写入该 CGU 的 `CguProduct.contracts`；
2. **只降不升红线**：后续任何 Pass DAG 续段或水合期优化（如激进内联、水合期 IPRA、函数冷热重排或局部栈重布局）**只允许让真实栈帧保持不变或更小，严禁突破已签发的 `CertifiedBound`**；若某项激进优化候选会导致真实帧超出上界，优化器必须自动拒绝该候选（或回退至满足上界约束的分配/内联方案）；
3. **单一真相与早截断（Early Cutoff）**：`luna check` 与 `luna build` 共享同一套单飞 `ensure_cgu_facts` 查询入口与内容哈希缓存，彻底消除检查与构建双轨漂移。当被反射函数重编后真实帧变小、且未突破调用方已使用的 Push 约束或已签发上界时，依赖图可安全触发 Early Cutoff，避免无意义的下游重编扩散。

#### Pull 查询与 Push 预算的交互矩阵

| 组合模式 | 行为与证书流向 | 违约或环路时的编译期处理 |
|---|---|---|
| **仅 Pull**（如 `bounded_stack_bytes(worker)`） | 单飞计算 `worker` 闭包真实上界 $B$，回传 `CguMetricCert` 并在 `worker` 的 `CguProduct.contracts` 写入 `certified_max_frame { bound_bytes: B }` | 若后续优化企图使帧超过 $B$，拒绝该优化候选；若出现反射自引用环，`WaitGraph` 直接报环错误 |
| **仅 Push**（如 `^attrs.codegen.max_frame(512usize)`） | 直接将 $512$ 写入 `HydrationContract`，约束 `worker` 的内联、RA 与栈帧布局 | 若即使在保守分配下真实帧仍大于 $512$，报错并列出最大栈槽来源（局部数组、spill、被调闭包） |
| **Pull + Push 兼容**（Push 上界 $P$，实际算得 $B \le P$） | 同时满足两项约束；若调用方按 Push 契约消费静态上界 $P$，则可打破自限定递归依赖并触发 Early Cutoff | 后续任何 Pass 与水合优化不得突破 $\min(B, P)$（或已签发的契约上界） |
| **Pull + Push 冲突**（要求 $P$，实测最小合法帧 $B > P$） | 不签发非法 `CertifiedBound`，直接阻断产物发射与水合 | 输出精确超限字节数与调用链栈深分解，绝不静默放宽上限 |

---

## 八、核心机制五：脱水制品、自研增量并行水合链接器与 CGU 原生 `flurry_rt`

### 1. 脱水 CGU 制品（`CguProduct`）

每条 Pass DAG 的终点产出一份扁平 DOD、头部/载荷/调试严格分节、可直接 `mmap` 且内容寻址缓存的 `CguProduct`：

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

#### 分节存储契约（流式水合的物理前提）

`CguProduct` 在磁盘与缓存镜像中必须严格划分为三个独立偏移区间，且头部元数据自带各节区的规范内容哈希与字节长度：

1. **Header 区（极小常驻摘要）**：`key`、`digest`、`interface_hash`、`exports`、`imports`、`contracts`、各节区尺寸与对齐要求、`bb_layout` 基本块权重摘要、寄存器破坏位图（供流式 IPRA）以及每节区的规范内容哈希（供零载荷 ICF）；
2. **Payload 区（按窗流式读取）**：机器码字节流、常量数据、`CompactReloc` 重定位表、OSDC 展开表片段或 `frozen_mach_ir`；
3. **Debug 区（独立单遍流式读取）**：DWARF DIE 片段、行号表与源码位置索引，物理上与 Payload 解耦，确保超大工程的调试数据绝不进入主体链接工作集内存。

### 2. 五大水合原语与单文件 / 多文件统一发射

**水合图（Hydration Graph）** 是一张可由项目配置（`package.fl` / `build`）声明的有向无环图，末端可挂 **1 个或多个 `emit` 输出槽**，统一产出 `HydrationManifest`（同时覆盖单二进制自包含部署与复杂多文件工程输出）：

| 水合原语 | 职责 | 一期核心落地 | 二期无缝衔接 |
|---|---|---|---|
| **`Merge`** | 收集同域 `CguProduct`，执行符号消解、水合期优化、节区布局与目标格式直出 | Host Linux ELF 可执行文件 / `.a` / `.so`、`target_wasm` `.wasm` 模块 | CUDA 多 Kernel 合并 1 份 Fatbin、SPIR-V/WGSL 模块、eBPF `.bpf.o`、Mach-O/PE |
| **`Embed`** | 将上游水合制品压入宿主只读段并回填符号地址/长度与入口表 | 嵌入 Wasm 插件 / 静态资源 / 内建规则包字节块 | 嵌入 CUDA Fatbin、嵌入 eBPF `.bpf.o`、嵌入协处理器固件 |
| **`Sidecar`** | 将上游制品落盘为独立伴随文件，同时向宿主注入路径 + SHA-256 校验清单 | 分离调试文件（`.dwp`/`.debug`）、独立 `.wasm` 插件、多可执行产物清单 | 独立 `.spv` / `.wgsl` / `.fatbin` |
| **`ExtractMeta`** | 从已水合制品抽取定址后的符号表、布局表或反射元数据喂给下游水合节点 | 导出 C FFI 符号清单 / 调试符号映射 / 性能剖析元数据 | **SPO 反向依赖**：被观测 Host 水合后吐出探针偏移喂给 eBPF 水合器 |
| **`Bridge`** | 基于前端已检查契约与目标元数据生成仅兑现先行接口的只读绑定表或分发桩 | CPUID 多版本化分发跳转表、Wasm Host/Guest Trampoline | CUDA 参数编码表、Shader Descriptor 绑定表 |

#### 单文件与多文件水合配置示例

在以下示例中，所有原子 CGU 缓存完全共享；将 `hydrate.sidecar(...)` 改写为 `hydrate.embed(...)` 即可在不重编任何 CGU 的前提下，一键在“多文件部署”与“单二进制自包含部署”之间切换：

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

#### `HydrationManifest` 交付清单与水合图拒绝边界

水合图执行完毕后，除写出各 `emit` 槽位指向的真实产物文件外，还生成一份结构化的 `HydrationManifest`，完整记录本次交付拓扑：

- **产物条目列表**：每个输出槽位的逻辑名称、目标路径、所属 `DomainId`、产物格式（ELF / Wasm / `.debug` / 伴随资源）以及 SHA-256 内容摘要；
- **`Embed` 与 `Sidecar` 绑定表**：宿主只读段内嵌偏移/长度符号或外部伴随文件相对路径与预期校验和，确保宿主运行期加载插件或调试符号时可做强一致性校验；
- **零重编切换保证**：由于 `CguProduct` 缓存键只依赖原子自身输入与 `augment_hash`，不包含水合图的最终打包方式，因此在 `Sidecar` 与 `Embed` 之间切换时，全部原子 CGU 100% 命中缓存，仅重新执行末段水合节点。

水合期调度器在执行前会静态校验水合图与输入契约，下列非法构型将被直接拒绝且不污染磁盘已有目标文件：

| 违例类型 | 触发条件 | 门禁处置 |
|---|---|---|
| **水合图成环** | 例如 `app` 依赖 `ExtractMeta(plugin)` 而 `plugin` 又依赖 `ExtractMeta(app)` | 拓扑排序前直接报错并打印环路节点链 |
| **突破单调上界** | 水合期 IPRA 或跨函数内联导致某 CGU 帧超出 `certified_max_frame` | 拒绝该水合优化候选；若仍超限则阻断链接并定位超限原子 |
| **悬空符号引用** | 某原子存在未消解 `ImportedRef` 且未通过 `^attrs.ffi.link` 声明外部动态导入 | 报错列出缺失符号、引用原子与目标域，不写出残缺 ELF |
| **接口或特征失配** | 消费方期望的 `interface_hash`、`layout_match` 或 `target_feature_gate` 与导出原子不一致 | 拦截缓存污染或错误域混链，拒绝产出产物 |

### 3. 自研并行 · 增量 · 流式三路径水合链接器（`luna_hydrate`）

`luna_hydrate` 直接构建在 `compiler-neo` 纯 Flurry 代码之上（复用并升级现有 [`symbol_elf.fl`](../../../../compiler-neo/driver/src/symbol_elf.fl) 与 [`symbol_dwarf.fl`](../../../../compiler-neo/driver/src/symbol_dwarf.fl)），彻底摆脱对外部 `cc`/`ld`/`lld` 的依赖。传统链接器（包括传统 `ld`/`lld` 以及全内存并行 `mold`）在面对 Chromium 级超大规模工程时，往往需要将全部目标文件代码段、重定位表与动辄数十 GiB 的 DWARF 调试段常驻内存，使普通 8–16 GiB 内存开发机极易发生 OOM。为此，`luna_hydrate` 在架构上**一等支持三条互补路径**：

1. **Dev / 增量热补丁路径（借鉴 `Wild`）**：
   - 首次水合输出 ELF 时，在代码与数据节区预留可配置的小比例松弛空间（slack）与轻量间接跳转表；
   - 后续编辑单函数时，仅通过 `TPDE` 重编 **1 个原子 CGU**，水合器直接在已映射的目标二进制上**原地覆写该 CGU 字节段并增量修补受影响重定位**；仅当函数体膨胀超过预留 slack 或引发跨节区布局变更时，自动局部重排对应页段或平滑退回全量水合，实现毫秒级增量构建闭环。
   - 增量热补丁按四步确定性判定是否原地落盘：
     1. **尺寸适配检查**：新编译产出的 `.text`/`.rodata` 字节长度是否小于等于上次为该原子预留的槽位含 slack 上限；
     2. **接口与符号集检查**：`exports` 与外部可见签名集合未发生增删改名；
     3. **原地覆写与重定位修补**：覆写原子字节区间并仅重算该原子出边及受影响间接跳转表槽位；
     4. **溢出自动退化**：任一前置条件不满足（例如函数体显著膨胀超 slack 或新增全局段），无缝退化至对应页段局部重排或全并行/流式重水合，确保产物始终合法。
2. **Release / 充裕内存全并行终态路径（借鉴 ASPLOS '27 `mold` + ASPLOS '23 `Propeller`）**：
   - 充分利用 Flurry 无 C 静态库扫描顺序与弱符号覆写语义包袱的优势，全核数据并行执行：并行输入载入 → 无锁原子 CAS 符号解析 → 并行 GC 死符号裁剪 → 并行 ICF（相同代码/常量折叠）→ 闭合调用图自底向上 **IPRA** → 零反汇编 **`Ext-TSP` 基本块与函数热冷重排** → 并行重定位计算与直接 ELF 落盘。
3. **超大规模工程有界内存流式水合路径（`Streaming Hydration Path`，根治 Chromium 级 OOM 链接难题）**：
   - 当输入规模超过 `--hydrate-mem-budget`（或用户显式启用 `--hydrate-streaming`）时自动切入，依托 `CguProduct` 的**头部/载荷/调试严格分节结构**，分三阶段把峰值 RSS 锁死在常数预算内（与项目总代码/调试体体积彻底解耦，普通 8–16 GiB 机器亦可稳定链接数千万行级工程）：
     - **Phase A — 轻量头部流式扫描（零载荷常驻）**：按有界批次仅读取每个 `CguProduct` 的紧凑 Header（`exports`、`imports`、`contracts`、各节区尺寸与对齐、`bb_layout` 块权重摘要、寄存器破坏位图，以及用于 ICF 的**节区规范内容哈希**），绝不把机器码载荷、重定位体与 DWARF 调试段留驻内存；完成全程序符号消解、GC 可达性、**基于内容哈希的零载荷 ICF**、逆拓扑序流式 **IPRA**（每函数仅存极小寄存器破坏位图）、`Ext-TSP` 块/函数排布、契约校验与精确虚拟地址/文件偏移定址；
     - **Phase B — 固定偏移并行分窗流式发射（Chunked Streaming Relocate & Emit）**：按 Phase A 算定的总尺寸预分配输出文件（`ftruncate`）；工作线程池按 `chunk_budget` 窗口流式读取一小批存活 CGU 的代码/数据与重定位表 → 查只读全局符号地址表原地重定位 → 直接 `pwrite`（或分窗映射）写入目标精确偏移 → 立即释放该窗内存（`MADV_DONTNEED` / Arena 重置），峰值载荷内存严格界定在 $O(\text{threads} \times \text{chunk\_budget})$；
     - **Phase C — DWARF / 调试段独立单遍流式管线**：将占超大规模工程链接内存主要比例（常超 80%）的调试段与主体链接彻底剥离，经由独立单遍流式写入器顺序拼接与建索引（支持直出分离 `.debug` / `.dwp` 或流式追加至输出尾部），全程零全量 DIE 树常驻内存。

#### 三路径水合链接器特性对照表

| 维度 | Dev 增量热补丁路径 | Release 全并行路径 | 有界内存流式路径 |
|---|---|---|---|
| **触发场景** | 日常 `debug` 迭代、单函数/小范围改动 | `max-opt` 发布构建且内存充裕 | 输入超 `--hydrate-mem-budget` 或 `--hydrate-streaming` |
| **峰值内存模型** | 与改动原子数成正比（常驻映射页） | $O(\text{总存活载荷})$ | $O(\text{Header 摘要}) + O(\text{threads} \times \text{chunk\_budget})$，与总载荷/调试体解耦 |
| **支持的优化** | 轻量符号修补 + slack 原地覆写 | 全核 GC、ICF、IPRA、`Ext-TSP`、缓存感知数据排布 | 同等支持 GC、内容哈希 ICF、流式 IPRA、`Ext-TSP` 与独立流式 DWARF |
| **确定性契约** | 行为等价（含 slack 预留偏移） | `threads=1 == threads=N` 100% 比特一致 | 同配置下与全并行路径 100% 比特一致 |

- **外部 C FFI 兼容导入器**：当项目显式通过 `^attrs.ffi.link` 依赖系统动态库或外部制品（如 `libc`/`libm`/第三方 `.so`/`.a`/`.o`）时，兼容导入器负责解析外部 ELF 符号表并直接生成标准 PLT/GOT 与动态段（`.dynamic`/`.dynsym`/`.dynstr`/`.gnu.hash`/`.got.plt`/`.rela.plt`），并按需自动补齐 `PT_INTERP` 与 `PT_DYNAMIC` 程序头，全过程仍无需调用外部 `cc`/`ld`。
- **流式路径内存生命周期纪律**：
  - Phase A 结束时仅保留：全局符号虚拟地址表、存活原子 ID 列表、每原子的目标文件偏移、每函数极小寄存器破坏位图（IPRA 摘要）以及 `Ext-TSP` 计算出的最终节区排布表；
  - Phase B 每个工作线程独占一个可 O(1) 复位的小型 Arena（上限 `chunk_budget`），读完一批 CGU 的 Payload 区并完成 `pwrite` 后立即调用 `MADV_DONTNEED` 或重置 Arena，杜绝跨窗口内存累积；
  - Phase C 独立打开各存活 CGU 的 Debug 区，按顺序流式重定位源码地址偏移并直出 `.debug`/`.dwp` 或输出文件尾部，确保数十 GiB 调试信息全程以固定小缓冲流过。
- **水合期 4 条硬门禁**：
  1. **零悬空引用**：不存在未消解的 `ImportedRef`（除非经显式动态导入段合法接管）；
  2. **契约全量核验**：全部 `interface_hash`、`layout_match`、`target_feature_gate` 与单调上界 `CertifiedBound` 必须核验通过；
  3. **无环与比特确定性**：水合图必须严格无环，且在相同配置下满足 `threads=1 == threads=N` 以及 `in-memory == streaming` 100% 比特一致；
  4. **原子发布**：所有产物先写入同文件系统临时文件并落盘校验，最后执行原子 `rename` 发布，任何失败绝不污染既有目标路径。

### 4. CGU 原生 `flurry_rt`（彻底取代外部 `compiler-rt.a` 与 `crt*.o`）

`flurry_rt` 是纯 Flurry 实现的底层运行期系统包，包含四个正交子模块：

1. **软件算术与大位宽**：`i128`/`u128` 乘除模、`f16`/`bf16`/软件浮点 IEEE-754 算术、跨机器字 `BitVec<N>` 辅助原语；
2. **高性能内存原语**：`memcpy`、`memmove`、`memset`、`memcmp`（纯 Flurry + `std.simd` + 后验规则包 + CPU 特性多版本化）；
3. **启动与控制运行期**：极简 Linux x86-64 `_start` 入口（彻底去除系统 `crt1.o`/`crti.o`/`crtn.o`）、防止超大栈帧跨越操作系统 guard page 的 `stack_probe`、无对应硬件原子指令时的软件回退，以及直接收编 [`compiler-neo/backend_llvm/src/rt_*.fl`](../../../../compiler-neo/backend_llvm/src/) 中已落地的**零 TLS OSDC 续体切换、栈池与展开运行时**；
4. **运行期错误/中止桩**：`runtime_abort`（直接支撑 `std.mem.DefaultAllocator` 在 OOM 路径消去 `AllocErr` 的设计范式）与受控 panic 钩子。

**四项关键架构红利**：`flurry_rt` 中的每个原语都是**按需拉取的普通原子 CGU**，而非外部不透明的 `.a` 静态归档——因此：
1. **无缝参与 `FlowIR` 跨 CGU 内联**（如短长度 `memcpy` 或 `u128` 算术直接融进热循环）；
2. **参与水合期 IPRA 与 `Ext-TSP`**，消除运行期调用的额外寄存器保存/恢复；
3. **自动跨异构域投影分化**（同一份纯 Flurry 算法源码同时服务于 `host.native`、`wasm.plugin` 及二期设备端）；
4. **精确计入 `bounded_stack_bytes` 的单飞帧上限计算**，杜绝运行期隐藏调用造成的栈深盲区。

#### `flurry_rt` 子模块与原子 CGU 投影矩阵

| `flurry_rt` 子模块 | 代表性原语 | 参与的优化与水合能力 | 跨目标域覆盖（一期） |
|---|---|---|---|
| **软件算术与大位宽** | `u128`/`i128` 乘除模、`f16`/`bf16` 软件浮点、跨字 `BitVec<N>` | `InlineSummary` 内联、IPRA、`bounded_stack_bytes` 精确计帧 | `host.native` + `wasm.plugin` |
| **高性能内存原语** | `memcpy`、`memmove`、`memset`、`memcmp` | `std.simd` 向量化、后验规则包、`multiversion` 多版本化 | `host.native`（AVX-512/AVX2/标量）+ `wasm.plugin`（Wasm 内存操作） |
| **启动与控制运行期** | Linux x86-64 `_start`、`stack_probe`、原子回退、零 TLS OSDC 续体切换与栈池 | 直接替代 `crt1.o`/`crti.o`/`crtn.o`，纳入水合 GC 与 OSDC 帧表生成 | `host.native`（`_start`/OSDC）；`wasm.plugin`（无 `_start` 入口模型） |
| **错误与中止桩** | `runtime_abort`、受控 panic 钩子 | 支撑 `std.mem.DefaultAllocator` OOM 零 `AllocErr` 范式，自动归入 `.text.cold` | `host.native` + `wasm.plugin`（`unreachable` 陷阱） |

---

## 九、一期在 `compiler-neo` 的包拓扑与实施里程碑

### 1. 扩展 `compiler-neo` 无环包依赖图

在现有 17 包结构的 Layer 3–4 之间插入新编译栈，全程严格保持单向无环 DAG 依赖（严禁下游包反向依赖上游，确保增量编译与独立单测速度）：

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

#### 分层依赖红线

- **Layer 3A 零目标耦合**：`luna_iir` 与 `luna_pipeline` 不得直接依赖 `target_x86_64`、`target_wasm` 或 `backend_llvm`；所有目标特征与布局通过不可变 `TargetLayoutSpec` 接口注入。
- **Layer 3B 零目标硬编码**：`luna_flow_ir`、`luna_egraph`、`luna_mach_ir` 与 `luna_hydrate` 通过 trait 与数据描述符与具体 ISA 交互，确保二期接入 `target_aarch64`/`target_riscv64`/`target_ptx` 时无需侵入修改中端与调度核。
- **Layer 3C 目标平等**：`target_x86_64`、`target_wasm` 与过渡期的 `backend_llvm` 在 `luna_pipeline` 视野中享有完全平等的管线叶子地位，不存在任何针对 LLVM 的特权绕路。

### 2. 一期五阶段纵向交付里程碑（每阶段均可独立验证）

| 里程碑 | 核心交付 | 验收门禁 |
|---|---|---|
| **M1：原子 CGU、属性映射/叠加骨架与 `flurry_rt` 收编** | 落地 `luna_pipeline`（`CguAtomKey` / 属性路由与叠加解析 `^attrs.pipeline.*` / Pass DAG 调度 / `CguProduct` / `HydrationGraph` 基础框架）与 `flurry_rt` 骨架；将 256-decl 分桶移入 `backend_llvm` 内部水合；打通前端 `^attrs.compilation.project` 与 `ComplianceGate` | `compiler-neo` 全部 769+ 测试与 Stage-1 构建跑在“原子 CGU → Pass DAG → LLVM 水合”上 100% 绿灯；单函数改动仅重编 1 个原子 CGU；支持 `fn`/`static`/`mod` 路由与叠加属性校验 |
| **M2：唯一中端 `luna_flow_ir` 贯通** | 实现 `IirUnit -> FlowIR`（RVSDG + 细粒度 HO-DOSL 状态边 + Nesting Tree）、`InlineSummary` 跨 CGU 内联、SPL-PCSP（$O(n)$ 活跃分析 + LOSPRE）、内嵌 `ægraph` 与 `Exo 2` Cursor 基础原语；收编 `opt_inline_effects`/`opt_bitvec`/`opt_scan`/`match_dag`/`digit_chunk`/`str_match` | `FlowIR -> backend_llvm` 全量回归与行为对拍 100% 一致；`backend_llvm` 代码量显著瘦身，中端优化彻底独立于 LLVM |
| **M3：`debug` 模式 20× 达标与流式水合跑通（零 LLVM）** | 落地 `TPDE` 单遍 `target_x86_64`（`BitVec` + `pattern enum` 编码）、`luna_hydrate`（直接 ELF 发射 + `Wild` 增量热补丁 + 有界内存流式三阶段路径 + C FFI 动态段导入 + 零 `crt` `_start`）、以及 `ensure_cgu_facts` 双向单飞帧反射与 `CertifiedBound` 门禁 | 零 `libLLVM`、零系统 `cc`/`ld` 跑通全量语言测试、`std`、1M `BoundedStackPool` 协程与 `compiler-neo` Stage-1→Stage-2；**实测 `debug` 后端+水合速度较 `LLVM -O0` 快 $\ge 20\times$**；压力测试验证低内存预算下流式水合与全内存水合产出比特一致且不 OOM |
| **M4：`max-opt` 综合 +5% / 极限 +20% 达标与零 LLVM 自举固定点** | 落地 `target_wasm` + Tier-1 WASM 沙箱执行、`luna_egraph`（`egglog` + `Slotted` + `Statewalk DP` + SMT `ProofCert`）、`mach_ir` 完整 `max-opt` 路径（`Crocus` 规则验真 + CSR 压力感知调度 + SPL/SSA弦图/有界 `Unison` 分配 + 分配校验器）、以及 `mold` 全并行水合 + 流式/内存双模式 IPRA + `Ext-TSP` 块重排；挂载 `std.text.utf8` 与 `json_kit_neo` 规则包 | 三方对拍（`TPDE == max-opt == backend_llvm`）零偏差；**零 LLVM `max-opt` 产物性能相对 `LLVM -O3 --native-target` 综合基准集平均快 $\ge 5\%$、极限热点靶场快 $\ge 20\%$**；完成 **Stage-1 → Stage-2 → Stage-3 零 LLVM 自举固定点验证** |
| **M5：第三方生态与多产物水合封板** | 端到端验证外部包通过 `^attrs.pipeline.*` / `^attrs.compilation.project` 挂载自定义方言、Tier 0/1 规则包、`Exo 2` Cursor 调度库与单/多文件水合配置；完整文档与诊断码归档 | 外部扩展包（零改编译器源码）端到端通过；`backend_llvm` 正式退出默认主线，移为可选外部对照包；开启二期设计 |

#### 里程碑推进纪律

- 每个里程碑必须以真实 sysroot 与完整端到端构建通过为出口，禁止仅凭局部单元测试宣布达标；
- M3 完成后，主线开发日常测试即切换至零 LLVM `TPDE` + `luna_hydrate` 快路，以自举开发自身作为最高强度的狗食测试（dogfooding）；
- 在 M4 完成三方对拍与固定点验证之前，保持 `backend_llvm` 持续作为 CI 预言机运行，防止中后端演进引入隐蔽语义回退。

#### M1–M5 持续回归与对拍门禁矩阵

| 门禁检查项 | 启用里程碑 | 执行频率与通过标准 |
|---|---|---|
| **`compiler-neo` 769+ 测试与原子 CGU 增量测试** | M1 起全期 | 每次提交必跑；单函数修改仅重编 1 个原子 CGU |
| **`FlowIR` vs `backend_llvm` 行为对拍** | M2 起至 M5 | 覆盖 6 包 sysroot、`json_kit_neo` 与语言全集，零语义差异 |
| **零 LLVM `TPDE` 速度与流式水合内存压测** | M3 起全期 | 冷启动较 `LLVM -O0` 快 $\ge 20\times$；严格 `--hydrate-mem-budget` 下 `in-memory == streaming` 比特一致 |
| **三方差分对拍（`TPDE == max-opt == LLVM`）+ 性能矩阵** | M4 起全期 | 零行为分叉；综合平均 $\ge +5\%$、极限靶场 $\ge +20\%$；Stage-1→2→3 零 LLVM 固定点一致 |
| **第三方零改源码扩展包端到端验收** | M5 封板 | 自定义方言、Tier 0/1 规则包、`Exo 2` Cursor 与多产物水合全部端到端绿灯 |

---

## 十、关键风险与应对纪律

1. **`max-opt` 综合 `+5%` / 极限 `+20%` 的真实性与防过拟合**：
   - **风险**：若仅针对单一微基准调优，可能导致综合真实负载（如自举编译器自身或通用状态机）倒退。
   - **纪律**：严禁以单个微基准宣称达标；M4 验收必须同时覆盖极限热点靶场（`std.text.utf8`、`json_kit_neo`）与综合基准集（`compiler-neo` 自举热点与通用数据结构/算术/状态机套件），并在同硬件同指令集标志下对照 `LLVM -O3 --native-target`，每项收益均须可拆解归因到具体优化层级。
2. **SPL DP / `Unison` / E-Graph 饱和的编译时尾延迟失控**：
   - **风险**：组合优化与等式饱和在病态超大函数或深层嵌套表达式上可能出现编译耗时激增或内存爆炸。
   - **纪律**：所有精确/饱和/联合求解引擎必须内置硬节点数、状态数、深度与燃料上限——`Statewalk DP` 依 `statewalk width` 自动控阈，SPL DP 超边界活跃度或标签跳出深度无缝退化至近线性 SSA 弦图，有界 `Unison` 仅对标注或自动识别的小型热内循环启用；任何超时或超预算均零失真退回基准合法实现，且不产生非确定性输出。
3. **双后端（`TPDE` vs `max-opt`）语义分叉风险**：
   - **风险**：快路与极致路径各自独立执行指令选择与寄存器分配，若存在 ABI、标志位、溢出边界或 OSDC 展开表差异，将导致“Debug 正常、Release 异常”或反之的静默误编译。
   - **纪律**：依托 `backend_llvm` 过渡预言机建立自动化三方 differential fuzzing（重点覆盖边界算术、SIMD、`BitVec<N>`、效应恢复/取消、OSDC 栈切换与 C FFI ABI），叠加 `Crocus` 规则级 SMT 验真与 `regalloc2` 风格线性时间事后分配合法性检查，将静默误编译风险压至趋零。
4. **增量热补丁与流式水合的边界退化**：
   - **风险**：单函数改写后体积超出预留 slack，或流式水合中某阶段意外持有全量载荷/DIE 引用导致内存泄漏。
   - **纪律**：`Wild` 式 slack 预留仅用于 `debug`/增量模式，单函数改写超 slack 或触发跨节区布局变更时自动退化为局部重排或全并行/流式重布局；流式水合路径在 CI 内存预算压测下必须保证与全内存并行路径产出 100% 比特一致，且超大 DWARF 调试段绝不回流常驻堆内存。
5. **前端反射导致的隐式重编扩散**：
   - **风险**：若 `ensure_cgu_facts` 依赖粒度过粗，被反射函数的一处微小修改可能触发整个调用方模块链级联重编。
   - **纪律**：`ensure_cgu_facts` 的依赖边严格按被反射目标的静态闭包精细登记，仅当目标真实 `CertifiedBound` 变化时触发调用方重检；若目标优化后帧变小且不破坏调用方已读上界（Push 模式），直接执行 Early Cutoff 截断传播。
6. **属性叠加冲突与二期扩展零返工边界**：
   - **风险**：多属性叠加（路由 + 规则包 + 锚点 Pass + 节区/水合组）在模块继承链上容易产生隐式冲突；若一期把 x86-64/Linux 假设写死在核心结构体中，二期接入异构后端将被迫大规模重构。
   - **纪律**：前端属性校验阶段显式拦截互斥路由、不兼容目标特征与非法锚点；一期虽不实现完整 GPU/eBPF/ARM64 后端，但 `CguAtomKey.{domain, augment_hash}`、`TargetLayoutSpec`、`ComplianceGate`、`ProductPayload.ext_blob` 与五大水合原语（含 `ExtractMeta` 反向元数据流）均在一期确立稳定接口，确保二期接入零架构破坏。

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
