# Proposal 0001: 基于同余饱和与规则包的后验超优化（Posterior Superoptimization & Rule Packages）

**语言：** [English](../../../../docs/proposal/0001-posterior-superoptimization-and-rule-packages.md) · 简体中文

- **状态**：Draft / 架构提案
- **日期**：2026-12-11
- **核心驱动靶场**：`library/std/text/utf8.fl`、`packages/json_kit_neo`
- **关联正式文档**：
  - [BitVec 代数与合成](../program-synthesis/bitvec-algebra.md)
  - [匹配自动机合成](../program-synthesis/matching-automata.md)
  - [运行时纯度层级](../resource-management/runtime-purity.md)
  - [内存视图与借用](../resource-management/memory-views.md)
  - [管线投影总览](../pipeline-projection/index.md)
- **关联提案**：
  - [Proposal 0007 — BitVec 与匹配自动机的优化上限及双驱动验证](0007-bitvec-and-matching-automata.md)
  - [Proposal 0002: `meta.runtime.invoke` 分层信任模型与 WASM 沙箱执行](0002-meta-runtime-invoke-and-layered-execution.md)
  - [Proposal 0003: `pipeline-projection` 分层 IR 与规则/后端插件架构](0003-pipeline-projection-ir-and-plugin-architecture.md)
  - [Proposal 0008: 面向 `BitVec` 与 SIMD 的同余饱和超优化](0008-simd-superoptimization.md)
- **直接灵感来源**：Tacit Research — *Optimizing beyond the compiler with kernel-checked equivalence proofs*（https://tacitresearch.com/blog/proved-faster-machine-code/），其通过 AI 改写热点 Arm64 机器码并结合 Lean 内核等价性证明（含密码学 constant-time 约束）在 `unzip`/`ICU`/`libsignal` 上取得平均 1.33× 加速。Flurry 将这一范式前移至保留纯度、效应、`BitVec` 与 `pattern enum` 语义的多层 IR 与可复用规则包，避免二进制级一次性补丁在源码演进、跨目标移植与维护周期上的脆弱性。

---

## 1. 核心愿景：后验超优化（Posterior Superoptimization）

通用编译器的默认优化管线以领域无关的启发式 pass 为核心，在面对高层、声明式、平台无关的库代码（例如使用 `pattern enum` 与 `BitVec` 编写的 UTF-8 编解码器和 JSON 流式解析器）时，往往难以自动发现面向特定指令集的 SIMD/SWAR 等价形式；反过来，若由库作者在业务源码中直接编写微架构特化的内联汇编或平台 intrinsic，则会带来源码体积膨胀、跨架构条件编译分支繁多以及维护与验证成本上升等问题。

本提案提出 **后验超优化（Posterior Superoptimization）** 范式，将“业务语义表达”与“目标微架构极速实现”分离为可独立演进、可形式化验真的两个维度：

1. **源码与优化彻底解耦**：库作者只使用最高级、最规范、平台无关的 Flurry 语言设施（`pattern enum`、`BitVec` 代数、P0–P5 纯度标注、代数效应与内存视图）编写业务逻辑，不引入架构相关分支。
2. **领域同余饱和 / 重写规则由高级 AI 或专家后验制定**：针对特定核心库（如 `std.text.utf8`、`json_kit_neo`）及其在特定微架构上的热点剖面（profile），离线/后验探索、提炼并沉淀可复用的等价重写规则（E-Graph rewrite rules）与调度策略。
3. **规则封装为独立包（Rule Package）**：重写规则与目标代价模型（Cost Model）封装在独立的 Flurry 优化包中（如 `utf8_opt_x86`、`json_opt_avx2`、`json_opt_neon`），由被编译的工程或下游包通过 `pipeline-projection` 显式引用并注入编译管线，无需修改上游库源码。
4. **零信任形式化验真（AI 提案 + SMT 证明）**：规则包在发布或加载时由编译器调用 SMT/SAT 求解器逐条校验每一条规则的语义等价性，只接纳过证（sound）的规则——AI 与专家负责创造性搜索，SMT 负责 100% 正确性兜底，未通过证明的规则直接拒绝加载。

### 1.1 端到端闭环工作流

```text
[高层声明式库源码] (std.text.utf8 / json_kit_neo，平台无关)
        │
        ▼  前端 Elaboration + 纯度/效应/边界检查
[保留语义的分层 IR] (Layer 1: RVSDG + DecisionDag / Layer 2: BitVec & SIMD E-Graph)
        │
        ├◀── 注入 [后验规则包] (utf8_opt_x86 / json_opt_avx2 / json_opt_neon)
        │         │
        │         └──► [零信任 SMT / 内核等价验真] (未过证规则硬拒绝)
        ▼
[同余饱和 + 微架构代价提取] (latency + uops + register pressure)
        │
        ▼
[Layer 3 目标降码] (x86 SSE2/AVX2/AVX-512/BMI2, ARM NEON/SVE, RISC-V RVV)
```

与二进制级别的一次性补丁相比，后验超优化作用于高层与中层结构化 IR，具备三项工程优势：
- **源码演进抗脆弱**：只要库函数的核心代数模式与 `pattern enum` 域结构保持稳定，规则包仍可持续匹配，无需因寄存器分配或栈帧偏移微小变化而重新生成补丁；
- **可组合复用**：针对 `BitVec` 拼接、SWAR 字节分类或 `DecisionDag` 压缩的通用规则可跨多个库共享；
- **按需启用与增量缓存**：开发构建（Debug / Dev）跳过重型饱和搜索以维持低延迟，发布构建（Release / Bench）按内容哈希缓存饱和提取结果。

---

## 2. 底层 IR 语义约束与 Flurry 的语言级保证

在传统的底层编译表示（如以通用三地址指令为核心的中端 IR）上直接落地“领域规则包 + 同余饱和”后验超优化，面临的根本障碍往往并非搜索算法本身，而是**语义前提在进入优化阶段前已经缺失或被边界异常复杂化**：

1. **底层未定义行为与毒值语义约束（`poison` / `undef` / UB / 隐式 panic）**：在通用底层 IR 上开展 Souper 或 e-graph 重写时，许多数学上直觉等价的位运算或分支重排会因 `nsw`/`nuw` 溢出未定义行为、`poison` 值传播或隐式 panic 触发次序差异而被形式化验证工具（如 Alive2）判定为不合法。规则稍微激进便破坏健全性（unsound），而过度保守又难以匹配高价值优化机会。
2. **高层语义在前端过早擦除（Semantic Erasure）**：UTF-8 变长编码规则、JSON 字节分类、网络协议位段等结构在前端降码后迅速退化为零散的 `load`、`icmp`、位掩码与 256B LUT 查表。中端优化器缺乏类型级域不变量，难以从低级指令流逆向重建“完备 256 态互斥分类”或“无重叠位段拼接”等高层代数结构。
3. **缺少一等纯度与效应边界**：当语言未在类型系统中显式区分纯计算、可终止性与外部副作用时，优化器只能依靠脆弱且局部的过程间别名/逃逸分析来猜测副作用范围，无法在数学上可靠地放行“交换分支顺序”“将标量循环提升为 16B/32B 向量预读”“合并/调度 I/O 写入”等结构级变换。

Flurry 将这些原本需要靠脆弱静态分析“猜测”的前提条件，直接提升为**语言类型系统与契约中的一等事实**：

| Flurry 语言特性 | 对同余饱和 / 调度超优化的决定性价值 | 典型可放行变换边界 |
|---|---|---|
| **P0–P5 纯度层级** | 精确刻画无副作用、无 trap、可终止的计算边界；纯表达式在 E-Graph 中可安全自由重排、合并等价类、激进执行分支调度与公共子表达式提升 | 仅在满足对应纯度与无 trap 保证时允许跨分支提升或投机执行（speculation） |
| **代数效应行** | 显式隔离 I/O 与控制流效应，使 **I/O 批处理调度** 与纯计算重排拥有静态可证明的合法性依据 | 跨同类可合并效应允许缓冲批处理；跨未知或捕获型效应严格维持观测次序 |
| **`BitVec<N>` 代数** | 有限位宽的确定性纯位向量代数（无 `undef`/`poison`、无未定义溢出与字节序歧义），天然可由 SMT 求解器（BV theory）秒级证明重写规则等价性 | 任意位拼接 `++`、位切片、掩码提取与 SIMD 打包均可直接映射为 SMT-LIB `BitVec` 等式 |
| **完备 `pattern enum`** | 将词法分类、协议头解析、UTF-8 编码等合法编码域、互斥性与穷尽性直接编码进类型，无需从散落的位掩码和 256B LUT 逆向猜语义 | 直接指导 `DecisionDag` 最小判别树合成与 16B/32B/64B 向量分类提升 |
| **内存视图与前置契约** | `&view` 与 `requires` 为安全越界检查消除、块级 SIMD 向量读取提供直接的形式化边界证据 | 仅在视图长度与对齐契约静态或守卫可证时允许向 16B/32B/64B 向量加载提升 |

---

## 3. 分层超优化 IR 与 Pipeline Projection 架构

为了承接不同类型的领域重写规则（控制流重排、自动机合成、纯值流位向量饱和与目标指令选择），在前端 elaboration / IIR 与底层 LLVM / 机器降码之间，本提案设计清晰的三层超优化 IR，并通过 `pipeline-projection` 对外暴露（详见 [Proposal 0003](0003-pipeline-projection-ir-and-plugin-architecture.md)）：

### 3.1 Layer 1：纯度与效应感知的控制流 / 自动机 IR（RVSDG + DecisionDag）

Layer 1 保留 `pattern enum` 完整域信息、结构化循环区域、P0–P5 纯度等级与代数效应行，负责结构级与调度级重写：

- **分支调度（Branch Scheduling）**：利用 P0–P5 纯度安全重排条件判断、合并冗余守卫，并将冷错误、转义处理与清理路径自动 `^cold` 外提，保持热路径紧凑以适配 L1 I-Cache（例如 32 KiB 容限内）。
- **I/O 调度（I/O Scheduling）**：利用效应行边界合并小块读写缓冲、消除冗余状态清零与 store-forwarding stall，同时严格保持可观测外部效应的语义等价。
- **模式自动机超优化（Pattern-Automata Superopt）**：
  - 将结构体字段 key 匹配编译为最小确定性自动机（长度判别 + 8B SWAR 判别树），消除线性 `memcmp` 瀑布与大表跳转膨胀；
  - 将字节级 `pattern enum` 扫描循环（如 `JsonStringByte`）直接提升为 16B/32B/64B SIMD 块扫描（如 `vpcmpeqb`/`vpcmpgtb` + `vpmovmskb` + `tzcnt`），彻底消除 256B LUT 查表开销。

### 3.2 Layer 2：纯值流位向量与 SIMD 同余饱和 IR（E-Graph IR）

Layer 2 聚焦于从 Layer 1 抽离出的、无内存别名干扰的纯值流子图，直接执行规则包驱动的 **同余饱和（Equality Saturation）**：

- **等价重写应用（`lhs <=> rhs`）**：以饱和方式将规则包中所有过证重写规则反复应用于等价类（e-class），避免传统顺序 pass 管线中的阶段排序问题（phase-ordering problem）；
- **目标微架构代价模型提取**：结合目标 CPU 微架构代价模型（同时权衡指令延迟 latency、微操作数 uops 与寄存器压力 register pressure，防止局部指令数减少反而诱发栈 spill）从 E-Graph 中全局提取最优实现；
- **边界与预算控制**：受最大 e-node 数、迭代轮次与沙箱燃料预算约束，在预算到达时停止扩展并从当前已过证的等价类中安全提取最优计划，确保最坏情况仍产出合法且不劣于输入的代码。

### 3.3 Layer 3：目标机器 / LLVM 降码层

Layer 3 将 Layer 1 与 Layer 2 提取出的最优执行计划直接降码为目标架构 intrinsic 或机器指令（x86 SSE2/AVX2/AVX-512/BMI2、ARM NEON/SVE、RISC-V RVV），防止高层领域等价结构在进入通用底层优化器后被拆散或退化为次优标量指令。

### 3.4 微架构代价模型与寄存器压力建模

同余饱和阶段往往会在同一个等价类（e-class）中并存数十种数学等价实现（例如标量查表、SWAR 乘法链、BMI2 `pdep`/`pext`、AVX2 `vpshufb` 向量查表）。若提取器仅按“指令条数最少”进行贪心选择，极易在高并发解析器热循环中引入过多活跃向量寄存器，反向触发栈溢出（spill）并抵消算术加速。

因此，Layer 2 的提取代价函数对目标微架构采用三维组合度量：

| 代价维度 | 物理含义 | 典型优化权衡 |
|---|---|---|
| **指令延迟（Latency）** | 关键数据依赖链上的周期长度 | 打破 3×64-bit `imul` 等串行乘法链，改用 `pmaddubsw` + `pmaddwd` 并行打包 |
| **微操作吞吐（uops / Port Pressure）** | 解码与发射端口占用总量 | 避免把高吞吐短序列替换为阻塞特定执行端口的重型指令 |
| **寄存器压力（Register Pressure）** | 跨基本块与循环体同时活跃的标量/向量寄存器估算值 | 超过目标架构可用寄存器预算时施加非线性惩罚，防止 `decode_json_raw` 类栈 spill 风暴 |

规则包可以针对具体微架构（例如 Zen 4、Golden Cove、Apple Silicon 或 Neoverse V2）覆写局部代价权重，而不必改动等价重写规则本身。

---

## 4. 规则包的组织、验真边界与引用方式（概念草案）

### 4.1 包角色划分

- **源码包**（如 `json_kit_neo`、`std.text.utf8`）：只导出语义清晰的数据结构、函数与 `pattern enum`，保持零手写架构 intrinsic 与零微架构条件分支。
- **规则包**（如 `json_kit_neo_opt_x86_64`）：作为独立 Flurry 包发布，声明目标依赖与架构条件，包含：
  1. 若干按 IR 层级归类的同余重写规则（每条规则附带 SMT 验证契约）；
  2. 目标微架构代价权重覆写（可选，用于细化 latency / uops / 寄存器压力权衡）；
  3. 供 `pipeline-projection` 挂载的 pass 入口（按 [Proposal 0002](0002-meta-runtime-invoke-and-layered-execution.md) 默认落于 Tier 0 声明式规则或 Tier 1 WASM 沙箱）。
- **消费方工程**：在工程构建配置或 `pipeline-projection` 声明中引用对应规则包，使同一份 `json_kit_neo` / `std.text.utf8` 源码在不同目标平台自动切换最优汇编输出。

### 4.2 声明式源码与规则包解耦示例（概念）

下面对比纯声明式源码与受效应边界约束的不可重排函数，说明 Flurry 的纯度与效应行如何精确划定后验超优化的合法作用范围：

```flurry
-- 合法超优化对象（P5 纯函数 + 精确 BitVec 位宽）：
-- 源码包不含任何 x86/ARM intrinsic；Layer 2 可经 SMT 过证规则等价降码为 pdep 或最短移位-或序列
^attrs.purity.p5
pub fn pack_two_utf8_cont(lead_bits: BitVec<5>, cont_bits: BitVec<6>) -> BitVec<11> {
    lead_bits ++ cont_bits
}

-- 字节分类纯谓词：Layer 1 可依据完备域自动合成单条 64 位位掩码测试，无需 256B LUT
^attrs.purity.p5
pub fn is_json_whitespace(b: u8) -> bool {
    b == 0x20u8 or b == 0x09u8 or b == 0x0Au8 or b == 0x0Du8
}

-- 受效应约束的边界示例：包含外部可观测效应 #AuditLog，
-- Layer 1/2 严禁将其条件分支与外部日志调用做跨效应重排或投机提升
pub fn checked_emit(b: u8, flag: bool) -> #AuditLog bool {
    if flag {
        record_byte(b)#;
        return true;
    }
    false
}
```

### 4.3 规则包准入与拒绝边界

| 规则情形 | 编译器验真判定 | 处理行为 |
|---|---|---|
| `BitVec<N>` 两侧在所有 `2^N` 输入组合上 SMT 证明等价 | 接纳（Sound） | 注入 Layer 2 E-Graph 重写集并写入内容寻址缓存 |
| 存在至少一组反例使 `lhs != rhs`（例如边界掩码漏位或符号扩展差异） | **拒绝（Unsound）** | 给出 SMT 反例输入并中止该规则包加载 |
| 规则隐式依赖未证明的越界读取或跨越非可合并效应 | **拒绝（Contract Violation）** | 报告违反内存视图 / 效应边界契约，禁止放行 |
| SMT 求解在超时预算内返回 `unknown` | **默认拒绝（Fail-Closed）** | 零信任模型下不接纳未证规则；需拆分规则或提供中间引理 |

---

## 5. 首批验证靶场（基于 `json_kit` `-O3` 实测反汇编薄弱区）

对当前手写 `packages/json_kit` 的 `-O3` 汇编剖析（162 KB payload，IPC 4.52，分支失误率 0.04%）已锁定 5 个明确可被 `json_kit_neo` + 规则包显著超越的性能与代码体积薄弱区：

| 编号 | 实测薄弱区（手写 `json_kit` `-O3` 剖析） | 后验超优化路径（Layer 1 / Layer 2） | 预期收益 |
|---|---|---|---|
| **1** | 短 key/string 逐字节 LUT 查表瀑布（占 `parse_object_rec` 热点核心） | `JsonStringByte` 扫描循环提升为 16/32B SIMD 向量比较 + `vpmovmskb` + `tzcnt` | 指令数降 **6–8×**，零 256B LUT 查表 |
| **2** | 巨型 `deserialize` 代码膨胀（20.5 KB / 1,480 B 栈帧）与栈溢出风暴（`decode_json_raw` 35%+ 样本在栈 spill） | 最小 `DecisionDag` key 自动机 + `^cold` 自动外提 + 2 寄存器 `JsonReader(cur, end)` | 代码体积缩 **5×**，稳定装入 32 KB L1 I-Cache |
| **3** | SWAR 整数 3×64-bit `imul` 串行依赖链（`parse_num_array_direct_fast` 6%+ 总周期） | `BitVec` 同余饱和重写为 `pmaddubsw` + `pmaddwd` 并行打包 | 消除串行乘法关键路径延迟 |
| **4** | 紧凑 JSON 下冗余空白跳过与 Reader 状态清零（store-forwarding stall） | `JsonByte.ws` 合成 `(0x100002600u64 >> b) & 1` + `b > 0x20` 单条快退 | 消除紧凑输入上的多余分支与访存停顿 |
| **5** | UTF-8 / UTF-16 位拼接与拆分（`std.text.utf8`） | `Utf8Byte` / `Utf8CodePoint`（`.dst`）+ `BitVec` `++` 同余饱和为 `pdep` / `pext` / 最短移位-或序列与 `vpshufb` 向量校验 | 单指令位散列/收集与 16/32B 向量化合法性校验 |

**验收标准**：高层声明式编写的 `std.text.utf8` 与 `json_kit_neo` 在挂载对应规则包后，在吞吐、代码体积与栈帧开销三项指标上全面超越手写 `packages/json_kit`，同时保持业务源码零架构特化代码。

### 5.1 双靶场端到端验证矩阵

为防止局部微基准掩盖真实回归，上述 5 个薄弱区的验收必须同时满足正确性、性能与产物质量三个维度的硬性指标：

| 验证维度 | `std.text.utf8` 验收项 | `json_kit_neo` 验收项 | 门禁要求 |
|---|---|---|---|
| **功能与边界正确性** | 全量合法 UTF-8 码点（1–4 字节）、过长编码、代理区与截断输入 | RFC 8259 合规集、嵌套对象、转义字符串、紧凑/空白混合 162 KB payload | 与未挂载规则包的基线输出逐字节 100% 一致 |
| **规则形式化验真** | `Utf8Byte` / `Utf8CodePoint` 及 `BitVec` `++` 全部规则 SMT 过证 | `JsonByte.ws`、`JsonStringByte` 与 SWAR 整数打包规则 SMT 过证 | 0 条未证规则进入编译管线 |
| **机器码与性能指标** | 消除标量位拼接瀑布，生成 `pdep`/`pext` 或 `vpshufb` 向量校验热循环 | 消除 256B LUT 瀑布与 `decode_json_raw` 栈 spill，`deserialize` 缩至 32 KB L1 I-Cache 内 | 吞吐、代码体积与栈帧开销三项同时优于手写 `packages/json_kit` |
| **增量缓存与可复现性** | 相同规则包与目标规格命中 `DepGraph` 内容哈希缓存 | Debug/Dev 模式默认跳过饱和搜索以保持快速迭代 | 连续两次 Release 构建产物二进制完全一致 |

---

## 6. 风险边界与后续演进

1. **搜索空间与编译时长边界**：同余饱和受 `meta.runtime.invoke` Tier 1 WASM 沙箱的燃料（fuel）与内存上限硬性制约，任何规则包在最坏情况下都在预算内终止并回退至当前最优已过证计划，绝不挂死编译管线。
2. **规则组合正交性**：不同库或架构的规则包在 Layer 2 统一汇入同一 E-Graph，通过等价类合并自然消除 pass 执行顺序敏感性，并由微架构代价模型统一裁决。
3. **跨平台持续扩展**：完成 x86-64（SSE2/AVX2/AVX-512/BMI2）首发验证后，按相同规则包封装机制平滑扩展至 ARM NEON/SVE 与 RISC-V RVV 规则包，保持上游库源码零改动。
