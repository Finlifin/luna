# Proposal 0003: `pipeline-projection` 分层 IR 与规则/后端插件架构

- **状态**：Draft / 架构提案
- **日期**：2026-12-11
- **关联文档**：`docs/pipeline-projection/index.md`、`docs/pipeline-projection/declarations-and-interfaces.md`
- **关联提案**：
  - [Proposal 0001: 基于同余饱和与规则包的后验超优化](0001-posterior-superoptimization-and-rule-packages.md)
  - [Proposal 0002: `meta.runtime.invoke` 分层信任模型与 WASM 沙箱执行](0002-meta-runtime-invoke-and-layered-execution.md)

---

## 1. 定位与设计目标

`pipeline-projection` 是 Flurry 编译管线的**可编程投影与扩展接口**，负责在“统一前端语义检查”与“具体目标后端降码”之间，把编译器内部保留高层语义的分层 IR 投影给外部包（包括**后验超优化规则包**与**自定义目标后端包**），同时保证：

1. **接口与执行解耦**：被投影声明的公开类型、纯度、效应行与资源契约由主编译器统一校验；外部规则包/后端只能交付语义等价的实现或目标产物，不能篡改语言安全边界。
2. **源码包零侵入**：`std.text.utf8`、`json_kit_neo` 等业务/标准库包保持纯粹、平台无关的高层 Flurry 源码；优化规则包与目标后端由构建配置或投影属性按需挂载。
3. **统一承载两类外部生态**：
   - **同余饱和 / 调度优化规则包**（面向 CPU/SIMD 的后验超优化）；
   - **异构/专有目标后端**（GPU、WASM、嵌入式 DSP、定制硬件）。

---

## 2. 面向投影与超优化的三层 IR

为了避免前端语义在降码前过早丢失（Semantic Erasure），`pipeline-projection` 按抽象层级暴露清晰的 IR 视图：

### Layer 1：纯度与效应感知的结构化 IR（RVSDG + DecisionDag）
- **保留信息**：P0–P5 纯度等级、代数效应行、`&view` 借用与 `requires` 前置契约、`pattern enum` 完备域、结构化循环与分支区域。
- **支持变换**：
  - **分支调度**：基于 P0–P5 纯度安全重排条件、合并冗余守卫、`^cold` 冷路径自动外提以保护 L1 I-Cache；
  - **I/O 调度**：基于效应行边界合并小块 I/O、消除无用状态清零与 store-forwarding stall；
  - **模式自动机超优化**：将 `pattern enum` / 结构体字段 key 匹配编译为最小 `DecisionDag`，并将单字节 `pattern enum` 扫描循环提升为 16/32/64B SIMD 块扫描。

### Layer 2：纯值流位向量与 SIMD 同余饱和 IR（E-Graph IR）
- **保留信息**：无内存别名干扰的纯值流 DAG、`BitVec<N>` 精确位宽运算、SIMD 向量原语。
- **支持变换**：
  - 挂载 Tier 0 声明式规则包或 Tier 1 WASM 自定义饱和策略，执行 **同余饱和（Equality Saturation）**；
  - 对规则包中的所有等价重写规则，在发布/加载阶段执行 **SMT / 核验等价证明**（及可选的密码学 constant-time 安全不变量证明）；
  - 基于目标微架构代价模型（latency + uops + register pressure）提取最优子图，防止寄存器溢出（spill）。

### Layer 3：低级目标 / LLVM 降码 IR
- 将提取出的最优执行计划直接映射为目标架构指令/intrinsic（x86 SSE2/AVX2/AVX-512/BMI2、ARM NEON/SVE、RISC-V RVV 或外部 GPU SPIR-V/PTX）。

---

## 3. 插件挂载与构建模式策略

1. **构建模式分级**：
   - **Debug / Dev 模式**：跳过重型后验超优化规则包，保证毫秒/秒级增量迭代。
   - **Release / Bench 模式**：启用工程引用的优化规则包，通过 `meta.runtime.invoke`（默认 Tier 1 WASM 沙箱）执行饱和与调度，并按内容哈希缓存优化结果。
2. **规则包引用方式（概念）**：
   - 规则包作为普通 Flurry 包发布，声明其目标 IR 层级（Layer 1 / Layer 2）、适用目标架构（如 `x86_64 + avx2`）与待验证规则集；
   - 消费方包或工程根 `package.fl` / `build.fl` 声明挂载关系，编译管线在对应 IR 阶段自动投影并校验。

---

## 4. 关键前置依赖与里程碑

1. **M1（前置底座）**：落地 Proposal 0002 的 `meta.runtime.invoke` 平坦二进制协议 + Tier 1 WASM 沙箱；
2. **M2（IR 冻结）**：定义 Layer 1（RVSDG + DecisionDag）与 Layer 2（BitVec/SIMD E-Graph）的可序列化快照格式；
3. **M3（SMT 验真闭环）**：接通 Layer 2 规则包的 SMT 自动等价校验；
4. **M4（双靶场验收）**：以 `std.text.utf8` 与 `json_kit_neo` 挂载 x86-64 规则包跑通端到端编译，实测在吞吐、代码体积与栈帧开销上超越手写 `packages/json_kit`。
