# Proposal 0003: `pipeline-projection` 分层 IR 与规则/后端插件架构

**语言：** [English](../../../../docs/proposal/0003-pipeline-projection-ir-and-plugin-architecture.md) · 简体中文

- **状态**：Draft / 架构提案
- **日期**：2026-12-11
- **关联文档**：
  - [管线投影总览](../pipeline-projection/index.md)
  - [管线投影：声明与接口](../pipeline-projection/declarations-and-interfaces.md)
  - [管线投影：后端与产物](../pipeline-projection/backends-and-artifacts.md)
  - [管线投影：目标校验与装配](../pipeline-projection/target-validation-and-assembly.md)
- **关联提案**：
  - [Proposal 0001: 基于同余饱和与规则包的后验超优化](0001-posterior-superoptimization-and-rule-packages.md)
  - [Proposal 0002: `meta.runtime.invoke` 分层信任模型与 WASM 沙箱执行](0002-meta-runtime-invoke-and-layered-execution.md)
  - [Proposal 0013: 管线投影与原生编译栈](0013-pipeline-projection-and-native-compilation-stack.md)

---

## 1. 定位与设计目标

`pipeline-projection` 是 Flurry 编译管线的**可编程投影与扩展接口**，位于“统一前端语义检查”与“具体目标后端降码”之间。其核心职责是将编译器内部保留完整高层语义的分层 IR，以版本化、受控且可验证的快照形式投影给外部包（涵盖**后验超优化规则包**与**自定义目标后端包**），并严格守住以下三项设计目标：

1. **接口与执行解耦**：被投影声明的公开类型、P0–P5 纯度等级、代数效应行、内存视图与资源生命周期契约均由主编译器在投影前统一校验。外部规则包或自定义后端只能交付语义等价的变换结果或目标产物，无法绕过或篡改语言安全边界。
2. **源码包零侵入**：`std.text.utf8`、`json_kit_neo` 等业务包与标准库包始终保持纯粹、平台无关的高层 Flurry 源码；优化规则包与异构目标后端由消费方构建配置或投影属性按需挂载，不向业务源码渗入架构宏或平台条件分支。
3. **统一承载两类外部生态**：
   - **同余饱和 / 调度优化规则包**：面向 CPU 与 SIMD 扩展（SSE2、AVX2、AVX-512、BMI2、NEON、SVE、RVV）的后验超优化；
   - **异构 / 专有目标后端**：面向 GPU（SPIR-V、PTX）、WASM、嵌入式 DSP 及定制硬件加速器的独立代码生成与产物装配。

---

## 2. 面向投影与超优化的三层 IR

为了避免前端确立的高层类型与契约语义在降码前过早丢失（Semantic Erasure），`pipeline-projection` 按抽象层级向外部扩展暴露三层职责清晰、边界正交的 IR 视图：

```text
[前端 Elaboration + 类型/纯度/效应/资源检查]
                      │
                      ▼
┌────────────────────────────────────────────────────────────────┐
│ Layer 1：纯度与效应感知的结构化 IR (RVSDG + DecisionDag)         │
│   保留：P0–P5 纯度、效应行、&view / requires、pattern enum       │
│   变换：分支调度、^cold 外提、I/O 合并调度、SIMD 自动机提升       │
└─────────────────────┬──────────────────────────────────────────┘
                      │ 抽离无别名纯值流子图
                      ▼
┌────────────────────────────────────────────────────────────────┐
│ Layer 2：纯值流位向量与 SIMD 同余饱和 IR (E-Graph IR)            │
│   保留：无内存别名纯值流 DAG、BitVec<N>、SIMD 向量原语           │
│   变换：Tier 0/1 同余饱和、SMT 等价证明、微架构代价提取           │
└─────────────────────┬──────────────────────────────────────────┘
                      │ 提取最优执行计划
                      ▼
┌────────────────────────────────────────────────────────────────┐
│ Layer 3：低级目标 / LLVM 降码 IR                                │
│   映射：x86 SSE2/AVX2/AVX-512/BMI2, ARM NEON/SVE, RVV, GPU     │
└────────────────────────────────────────────────────────────────┘
```

### 2.1 Layer 1：纯度与效应感知的结构化 IR（RVSDG + DecisionDag）

- **保留信息**：P0–P5 纯度等级、代数效应行、`&view` 借用范围与 `requires` 前置契约、`pattern enum` 完备分类域、结构化循环（theta 节点）与分支区域（gamma 节点）。
- **核心支持变换**：
  - **分支调度**：依据 P0–P5 纯度安全重排条件分支、合并重复守卫，并将冷错误处理、转义与清理路径通过 `^cold` 自动外提，保护热路径 L1 I-Cache 局部性；
  - **I/O 调度**：依据代数效应行边界安全合并相邻小块 I/O、消除冗余状态清零与 store-forwarding stall；
  - **模式自动机超优化**：将 `pattern enum` 或结构体字段 key 匹配编译为最小确定性 `DecisionDag`，并将单字节 `pattern enum` 扫描循环提升为 16B/32B/64B SIMD 块扫描。
- **不变量约束**：Layer 1 变换不得改变函数对外声明的效应行、可观测 I/O 次序或 `requires` 契约的满足前提；涉及向量预读提升时，必须由视图边界或显式尾部标量回退保证零越界访存。

### 2.2 Layer 2：纯值流位向量与 SIMD 同余饱和 IR（E-Graph IR）

- **保留信息**：与内存别名完全隔离的纯值流 DAG、`BitVec<N>` 精确位宽算术与拼接/切片运算、以及目标无关/目标参数化的 SIMD 向量原语。
- **核心支持变换**：
  - 挂载 Tier 0 纯声明式规则包或 Tier 1 WASM 自定义饱和策略，在统一等价图上执行 **同余饱和（Equality Saturation）**；
  - 对规则包中每一条等价重写规则，在发布或加载阶段执行 **SMT / 内核等价证明**（并支持可选的密码学 constant-time 安全不变量证明，确保不引入秘密依赖分支或查表）；
  - 基于目标微架构代价模型（综合指令延迟 latency、微操作数 uops 与寄存器压力 register pressure）从 E-Graph 提取全局最优子图，避免因局部贪心替换导致寄存器溢出（spill）。

### 2.3 Layer 3：低级目标 / LLVM 降码 IR

- **核心职责**：将 Layer 1 与 Layer 2 产出的最优执行计划直接映射为目标架构机器指令或 intrinsic（包括 x86 SSE2/AVX2/AVX-512/BMI2、ARM NEON/SVE、RISC-V RVV，或交由外部 GPU 后端投影为 SPIR-V / PTX）。
- **语义保真边界**：已经过 Layer 1/2 证明并提取的关键 SIMD/位操作计划以受保护原语形式进入 Layer 3，避免被通用底层优化器反向拆散回低效标量序列。

### 2.4 三层 IR 职责与校验对照表

| IR 层级 | 可见语义信息 | 允许挂载的扩展类型 | 正确性验真机制 |
|---|---|---|---|
| **Layer 1** | 纯度、效应行、`&view`、`requires`、`pattern enum`、结构化控制流 | 调度优化规则包、自动机合成器、异构高阶前端投影 | 纯度/效应边界守恒检查 + 自动机等价校验 + 视图边界验证 |
| **Layer 2** | 纯值流 DAG、`BitVec<N>`、SIMD 原语（无内存别名） | Tier 0 声明式规则包、Tier 1 WASM 同余饱和引擎 | 逐条规则 SMT/SAT 等价证明 + 可选 constant-time 验证 |
| **Layer 3** | 低级指令、intrinsic、目标寄存器与 ABI 约束 | 目标后端代码生成器（LLVM 降码、GPU SPIR-V/PTX、定制后端） | 目标接口 ABI 校验与产物装配检查（参见 [目标校验与装配](../pipeline-projection/target-validation-and-assembly.md)） |

---

## 3. 插件挂载与构建模式策略

### 3.1 构建模式分级

编译管线按工程构建模式对后验超优化插件实行清晰分级，兼顾日常开发响应速度与发布性能上限：

| 构建模式 | 规则包与超优化执行策略 | 缓存与延迟目标 |
|---|---|---|
| **Debug / Dev 模式** | 默认跳过重型后验超优化规则包（仅保留必要的前端语义检查与轻量降码） | 保障毫秒/秒级增量编辑-编译迭代体验 |
| **Release / Bench 模式** | 完整启用工程声明的优化规则包，通过 `meta.runtime.invoke`（默认 Tier 1 WASM 沙箱）执行同余饱和与调度优化 | 依托 `DepGraph` 内容哈希缓存优化产物，未改动模块实现零重算命中 |

### 3.2 规则包引用与装配方式（概念）

- **规则包侧声明**：规则包作为标准 Flurry 包发布，在其包清单与元数据中声明目标 IR 层级（Layer 1 或 Layer 2）、适用目标架构与特性谓词（例如 `x86_64 + avx2` 或 `aarch64 + neon`）以及待验真规则集 / pass 入口。
- **消费方挂载**：消费方包或工程根的 `package.fl` / `build.fl` 显式声明需要挂载的规则包或自定义后端；编译管线在对应 IR 阶段按目标架构自动匹配、加载、完成 SMT/契约校验并执行投影。
- **冲突与拒绝处理**：若同一目标上挂载的多个规则包在 Layer 2 产生等价重写，同余饱和天然通过 e-class 统一收敛并由代价模型择优；若两个自定义后端对同一声明重复声明排他性投影目标，或规则包目标架构与当前编译目标不匹配，管线在装配前明确报错或按架构谓词安全跳过。

### 3.3 投影校验契约与典型拒绝边界

任何通过 `pipeline-projection` 注入的外部规则包或自定义后端，在进入产物装配前都必须通过主编译器的接口与语义守恒检查：

| 检查项 | 允许行为 | 强制拒绝情形 |
|---|---|---|
| **公开签名与 ABI** | 保持被投影声明的参数类型、返回类型与错误行完全一致 | 篡改函数返回类型、私自吞掉 `!E` 错误行或破坏调用约定 |
| **纯度与效应行** | 在等价前提下消除内部冗余纯计算或合并同类可批处理 I/O | 对声明为 P4–P5 纯函数（或 P2–P5 只读/纯函数）的目标引入隐式全局副作用或未声明效应 |
| **规则等价证明** | Layer 2 每条重写规则通过 SMT / 内核验真 | 存在反例或求解返回 `unknown` 时按 fail-closed 原则直接拒绝加载 |
| **排他性后端投影** | 单一声明针对某一目标平台仅由一个后端交付产物 | 同一目标平台上两个异构后端同时声称接管同一声明的最终产物 |

```flurry
enum ProjectionErr {
    TargetMismatch,
    ContractViolated,
    ProofRejected,
}

-- 概念性投影入口：主编译器传入冻结后的 Layer 2 快照，并验真返回结果
pub fn optimize_bitvec_layer(
    snapshot: Layer2Snapshot,
    target: TargetSpec,
) -> !ProjectionErr Layer2Snapshot {
    if not target.has_feature("avx2") {
        return error ProjectionErr.TargetMismatch;
    }
    -- 仅输出经等价重写与代价提取后的合法 Layer 2 快照
    extract_best_plan(snapshot, target)!
}
```

---

## 4. 关键前置依赖与里程碑

`pipeline-projection` 分层 IR 与插件生态的落地按四个可独立验收的里程碑推进：

1. **M1（前置底座）**：落地 [Proposal 0002](0002-meta-runtime-invoke-and-layered-execution.md) 的 `meta.runtime.invoke` 平坦版本化二进制协议与 Tier 1 WASM 沙箱执行器（含默认零 WASI I/O、燃料/内存限额与 `DepGraph` 内容寻址缓存）。
2. **M2（IR 冻结）**：冻结 Layer 1（RVSDG + DecisionDag）与 Layer 2（BitVec / SIMD E-Graph）的可序列化快照格式，并补齐自动派生的双侧编解码器与版本校验。
3. **M3（SMT 验真闭环）**：接通 Layer 2 规则包的 SMT 自动等价校验与 fail-closed 准入机制，支持在发布与加载期零信任验证全部重写规则。
4. **M4（双靶场验收）**：以 `std.text.utf8` 与 `json_kit_neo` 挂载 x86-64 规则包跑通端到端编译管线，实测在吞吐量、代码体积与栈帧开销上全面超越手写 `packages/json_kit`。
