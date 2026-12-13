# Proposal 0001: 基于同余饱和与规则包的后验超优化（Posterior Superoptimization & Rule Packages）

- **状态**：Draft / 架构提案
- **日期**：2026-12-11
- **核心驱动靶场**：`library/std/text/utf8.fl`、`packages/json_kit_neo`
- **关联提案**：
  - [Proposal 0007 — BitVec 与匹配自动机的优化上限及双驱动验证](0007-bitvec-and-matching-automata.md)
  - [Proposal 0002: `meta.runtime.invoke` 分层信任模型与 WASM 沙箱执行](0002-meta-runtime-invoke-and-layered-execution.md)
  - [Proposal 0003: `pipeline-projection` 分层 IR 与规则/后端插件架构](0003-pipeline-projection-ir-and-plugin-architecture.md)
- **直接灵感来源**：Tacit Research — *Optimizing beyond the compiler with kernel-checked equivalence proofs*（https://tacitresearch.com/blog/proved-faster-machine-code/），其通过 AI 改写热点 Arm64 机器码并结合 Lean 内核等价性证明（含密码学 constant-time 约束）在 `unzip`/`ICU`/`libsignal` 上取得平均 1.33× 加速。Flurry 将这一范式前移至保留纯度、效应、`BitVec` 与 `pattern enum` 语义的多层 IR 与可复用规则包，避免二进制级一次性补丁的脆弱性。

---

## 1. 核心愿景：后验超优化（Posterior Superoptimization）

传统编译器依赖通用启发式 pass，难以把高层、声明式、平台无关的库代码（如 `pattern enum` + `BitVec` 编写的 UTF-8 编解码与 JSON 解析器）优化到超越手写 SIMD/SWAR 汇编的水平；而手工编写微架构特化代码又会导致源码严重膨胀、难以维护、无法跨架构移植。

本提案提出 **后验超优化（Posterior Superoptimization）** 范式：

1. **源码与优化彻底解耦**：库作者只用最高级、最规范、平台无关的 Flurry（`pattern enum`、`BitVec` 代数、P0–P5 纯度标注、代数效应）编写业务逻辑。
2. **领域同余饱和 / 重写规则由高级 AI 或专家后验制定**：针对特定库（如 `std.text.utf8`、`json_kit_neo`）及其在特定微架构上的热点剖面，离线/后验发现并沉淀等价重写规则（E-Graph rewrite rules）。
3. **规则封装为独立包（Rule Package）**：重写规则与目标代价模型（Cost Model）封装在独立的 Flurry 优化包中（如 `utf8_opt_x86`、`json_opt_avx2`、`json_opt_neon`），由被编译的工程或下游包通过 `pipeline-projection` 引用并注入编译管线。
4. **零信任形式化验真（AI 提案 + SMT 证明）**：规则包在发布或加载时由编译器调用 SMT/SAT 求解器校验每一条规则的语义等价性，只接纳过证（sound）的规则——AI 负责创造性搜索，SMT 负责 100% 正确性兜底。

---

## 2. 为什么其他语言卡在语义墙，而 Flurry 是后验超优化的天然底座

传统系统语言（C / C++ / Rust + LLVM）难以落地“领域规则包 + 同余饱和”后验超优化，本质上不是搜索算法不够强，而是**语言与 IR 语义本身不配合**：

1. **底层语义过脏（`poison` / `undef` / UB / 隐式 panic）**：在 LLVM IR 上做 Souper 或 e-graph 重写时，大量直观等价的位操作或分支变换会因 `nsw`/`nuw` 溢出 UB、`poison` 传播或 panic 触发次序差异而被形式化验证（如 Alive2）判为不合法；规则激进即 unsound，保守则几乎无法触发。
2. **高层语义在前端即被砸碎（Semantic Erasure）**：UTF-8 变长编码、JSON 字节分类、协议位段一进入中端 IR 就退化为零散的 `load`、`icmp` 与 256B LUT 查表，优化器无法恢复“完备 256 态分类”或“无重叠位段拼接”等高层代数结构。
3. **缺少一等纯度与效应边界**：没有显式纯度层级与效应行，编译器无法在数学上安全放行“交换分支顺序”“将标量循环提升为 16B/32B 向量预读”“合并/调度 I/O 写入”等变换。

Flurry 把原本需要靠脆弱静态分析去“猜测”的前提条件，直接提升为了**语言类型与契约里的一等事实**：

| Flurry 语言特性 | 对同余饱和 / 调度超优化的决定性价值 |
|---|---|
| **P0–P5 纯度层级** | 精确刻画无副作用、无 trap、可终止的计算边界；纯表达式在 E-Graph 中可安全自由重排、合并等价类、激进执行分支调度与公共子表达式提升 |
| **代数效应行** | 显式隔离 I/O 与控制流效应，使 **I/O 批处理调度** 与纯计算重排拥有静态可证明的合法性依据 |
| **`BitVec<N>` 代数** | 有限位宽的确定性纯位向量代数（无 `undef`/`poison`、无未定义溢出与字节序歧义），天然可由 SMT 求解器（BV theory）秒级证明重写规则等价性 |
| **完备 `pattern enum`** | 将词法分类、协议头解析、UTF-8 编码等合法编码域、互斥性与穷尽性直接编码进类型，无需从散落的位掩码和 256B LUT 逆向猜语义 |
| **内存视图与前置契约** | `&view` 与 `requires` 为安全越界检查消除、块级 SIMD 向量读取提供直接的形式化边界证据 |

---

## 3. 分层超优化 IR 与 Pipeline Projection 构想

为了承接不同类型的领域重写规则，在前端 elaboration/IIR 与底层 LLVM/机器降码之间，设计清晰的多层超优化 IR（接入 `pipeline-projection`）：

### Layer 1：纯度与效应感知的控制流 / 自动机 IR（RVSDG + DecisionDag）
保留 `pattern enum`、循环结构、纯度等级与效应行，负责结构级与调度级重写：
- **分支调度（Branch Scheduling）**：利用 P0–P5 纯度安全重排分支、合并冗余守卫、将冷错误/转义/清理路径自动 `^cold` 外提，保持热路径紧凑以适配 L1 I-Cache。
- **I/O 调度（I/O Scheduling）**：利用效应行边界合并小块读写缓冲、消除冗余状态清零与 store-forwarding stall。
- **模式自动机超优化（Pattern-Automata Superopt）**：
  - 将结构体字段 key 匹配编译为最小确定性自动机（长度 + 8B SWAR 判别树）；
  - 将字节级 `pattern enum` 扫描循环（如 `JsonStringByte`）直接提升为 16B/32B/64B SIMD 块扫描（`vpcmpeqb`/`vpcmpgtb` + `vpmovmskb` + `tzcnt`），彻底消除 256B LUT 查表。

### Layer 2：纯值流位向量与 SIMD 同余饱和 IR（E-Graph IR）
无内存别名干扰的纯值流子图，直接执行规则包驱动的 **同余饱和（Equality Saturation）**：
- 应用领域规则包中的等价重写（`lhs <=> rhs`）；
- 结合目标 CPU 微架构代价模型（指令延迟 latency + 微操作数 uops + 寄存器压力 register pressure，防止寄存器溢出）从 E-Graph 中提取全局最优实现。

### Layer 3：目标机器 / LLVM 降码层
将提取出的最优计划直接降码为目标架构 intrinsic / 机器指令（x86 SSE2/AVX2/AVX-512/BMI2、ARM NEON/SVE、RISC-V RVV），避免把高阶领域等价信息丢失给盲目的通用底层 pass。

---

## 4. 规则包的组织与引用方式（概念草案）

- **源码包**（如 `json_kit_neo`、`std.text.utf8`）：只导出语义清晰的数据结构、函数与 `pattern enum`，零手写架构 intrinsic。
- **规则包**（如 `json_kit_neo_opt_x86_64`）：声明目标依赖与架构条件，包含：
  1. 若干按 IR 层级归类的同余重写规则（带 SMT 验证契约）；
  2. 目标微架构代价权重覆写（可选）；
  3. 供 `pipeline-projection` 挂载的 pass 入口。
- **消费方工程**：在工程构建配置 / `pipeline-projection` 中引用对应规则包，同一份 `json_kit_neo` 源码在不同目标平台自动切换最优汇编输出。

---

## 5. 首批验证靶场（基于 `json_kit` `-O3` 实测反汇编薄弱区）

对当前手写 `packages/json_kit` 的 `-O3` 汇编剖析（162 KB payload，IPC 4.52，分支失误率 0.04%）已锁定 5 个明确可被 `json_kit_neo` + 规则包碾压的薄弱区：

1. **短 key/string 逐字节 LUT 查表瀑布（占 `parse_object_rec` 热点核心）**
   → `JsonStringByte` 循环提升为 16/32B SIMD 向量比较 + `vpmovmskb` + `tzcnt`（指令数降 6–8×，零 256B LUT）。
2. **巨型 `deserialize` 代码膨胀（20.5 KB / 1,480 B 栈帧）与栈溢出风暴（`decode_json_raw` 35%+ 样本在栈 spill）**
   → 最小 `DecisionDag` key 自动机 + `^cold` 自动外提 + 2 寄存器 `JsonReader(cur, end)`（代码体积缩 5×，装进 32 KB L1 I-Cache）。
3. **SWAR 整数 3×64-bit `imul` 串行依赖链（`parse_num_array_direct_fast` 6%+ 总周期）**
   → `BitVec` 同余饱和重写为 `pmaddubsw` + `pmaddwd` 并行打包。
4. **紧凑 JSON 下冗余空白跳过与 Reader 状态清零（store-forwarding stall）**
   → `JsonByte.ws` 合成 `(0x100002600u64 >> b) & 1` + `b > 0x20` 单条快退。
5. **UTF-8 / UTF-16 位拼接与拆分（`std.text.utf8`）**
   → `Utf8Byte` / `Utf8CodePoint`（`.dst`）+ `BitVec` `++` 同余饱和为 `pdep` / `pext` / 最短移位-或序列与 `vpshufb` 向量校验。

**验收标准**：高层声明式编写的 `std.text.utf8` 与 `json_kit_neo` 在挂载对应规则包后，在吞吐、代码体积与栈帧开销上全面超越手写 `packages/json_kit`。
