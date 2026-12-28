# 程序验证与结构化程序观测构想（自举后）

**语言：** [English](../../../../docs/program-verification/design-vision.md) · 简体中文

> [!NOTE]
> 本文记录 Flurry **一般程序验证（General Program Verification）**、**渐进验证（Gradual Verification）与运行时验证（Runtime Verification, RV）** 以及 **结构化程序观测（Structural Program Observation, SPO）** 的总体架构构想。完整的验证与观测引擎留待编译器自举后再启动正式设计与实现；现阶段仅固定核心方向、与 `safe` 内存效果体系的接口边界以及基础语法约定。

---

## 架构定位与分期边界

Flurry 将程序正确性保障划分为三个连续演进的层次，使日常系统编程、高可信核心组件验证与生产级动态观测在同一套语言和 IR 基础设施中无缝衔接：

| 层次 | 承担机制 | 检查/执行时机 | 核心目标 |
|---|---|---|---|
| **日常安全层（`safe`）** | 仿射所有权、可达性分析、HO-DOSL 内存效果确定性片段 | 编译期（normalized IR） | 在无需编写证明脚本的前提下提供内存与资源安全 |
| **高可信静态验证层（`verified`）** | Outcome Logic + Separation Logic（OSL）+ 符号堆执行 + 一阶 SMT | 编译期（具体 Host Pipeline IIR） | 对核心算法、数据结构与安全关键路径证明功能正确性与强异常安全 |
| **渐进与运行时验证层（Gradual / RV / SPO）** | `assumes` 边界、同步验证门禁与同源 eBPF 结构化程序观测 | 编译期门禁规划 + 运行时内核/用户态协同 | 在跨越非静态边界时提供可审计、可观测且 fail-closed 的动态保证 |

---

## 一、一般程序验证（OSL + Host Pipeline IIR）

### 1. 形式化基底与检查位置

#### 形式化基底：Outcome Logic + Separation Logic（OSL）

- **天然契合多出口语义**：Flurry 函数原生具备多出口语义——正常交付值 `T`、可选缺失 `null`、多标签错误行 `!E1 !E2`（或 `![E1, E2]`）以及验证检查失败/中止路径。
- **精准多分支后置保证**：Outcome Logic 的多分支结果分解（$\langle P \rangle\ C\ \langle \Phi \rangle$）与 Flurry 的 `outcomes` 条件分支及错误行天然一一对应。借助 Outcome Logic，验证器能够为正常出口和每一类错误出口分别给出精确后置条件——例如证明容器在扩容失败返回 `AllocErr` 时完整保留旧缓冲区指针、原有长度与原有元素内容（强失败保证），同时为成功出口证明新容量已建立。
- **局部内存推理底座**：Separation Logic 的分离合取（`*`）与 Frame Rule 为指针、切片与堆容器提供模块化的局部内存推理底座，使函数只需声明自身直接触及的内存足迹（footprint），而调用方持有的不相交资源在跨调用后自动保持不变。

#### 检查载体：Host Pipeline IIR（具体实例）

`verified` 的形式化检查**不**放在 HIR 或泛型 `BodyIr`，而是固定放在进入 **host pipeline 的具体 IIR** 上执行。这一架构选型带来三项决定性工程收益：

1. **一阶具体堆，零元编程复杂度**：进入具体 Host Pipeline IIR 时，所有 `comptime` 计算、`inline if` / `inline when`、`quote fn`、CMTT splice、泛型实参、已选 trait / `Drop` / `Allocator` 实现以及宿主目标布局（字长、字段偏移、对齐要求、零大小类型消除）均已彻底确定。OSL 引擎无需在证明器内部重演整个编译器前端或 comptime 解释器，只需面向布局完全具体化的一阶堆推理。
2. **保留高级结构化语义**：与底层机器 SSA 不同，IIR 依然保留结构化控制流（`while` / `if` / `match`）、闭包捕获环境、显式错误行 `!E` 与作用域资源清理语义，验证器无需从平铺基本块与 phi 节点反推循环结构和析构边。
3. **多目标验证器天然解耦**：将主机侧 OSL 绑定于 Host Pipeline IIR 后，未来若为 GPU 等异构设备管线设计专用并发/屏障验证器，可直接在各自的 target pipeline IIR 上独立接入，与主机端 OSL 验证器完全解耦。

#### 泛型 `verified fn` 的验证策略

- **仅在具体实例检查**：统一只在具体 Host Pipeline IIR 实例上执行验证，不另建泛型层的伪 IIR 验证器，避免出现“泛型层通过但具体目标布局（如 32 位溢位、对齐差异或 ZST 退化）下不成立”的语义缺口。
- **交付门禁与库测试驱动**：最终交付产物前，依赖闭包中实际用到的每一个 `verified` 实例都必须在目标布局下完成真实证明，任一实例证明失败均阻止交付；泛型库作者则通过编写覆盖关键类型参数组合的 test case，在开发期主动触发对应具体实例化的验证。

```flurry
-- verified 函数进入 Host Pipeline IIR 后按具体目标布局（如 usize 位宽）执行证明；
-- 泛型 verified 函数同样仅在其具体实例化（如由测试触发）进入 Host Pipeline IIR 时分别验证
verified fn clamp_index(idx: usize, len: usize) -> out: usize
where
    requires:non_empty len > 0usize,
    ensures:in_bounds out < len,
{
    if idx < len {
        idx
    } else {
        len - 1usize
    }
}

test verify_clamp_index {
    let pos = clamp_index(5usize, 4usize);
    expect(pos == 3usize);
}
```

---

### 2. 与 `safe` 内存效果体系的统一接口

`verified` 不要求开发者学习一套与 `safe` 割裂的规格语言，而是复用同一套内存视图与效果表面构造，并在 OSL 语义域中为其赋予精确的形式化解释：

| 表面语法 / `safe`（HO-DOSL）概念 | `verified` 层的 OSL 解释 | 关键证明意义 |
|---|---|---|
| `ptr'refcell` | 单格权限断言 `ptr ↦{π} v`（`read` 对应分数权限 $0 < \pi \le 1$，`write`/`kill` 对应独占权限 $\pi = 1$） | 统一表达共享只读与独占可变权限 |
| `ptr'refcell(b..e)` | 迭代分离合取 $\bigast_{i \in [b, e)} (\text{ptr} + i \mapsto\{\pi\} v_i)$ | 对连续切片与数组区间提供逐格局部权限 |
| `x'reach` | 值 `x` 携带外部依赖片段的抽象足迹谓词 $\text{Reach}(x)$ | 约束借用与可达指针生命周期边界 |
| 私有容器 `spec fn` 视图（如 `vec.buffer()`） | 抽象分离谓词；在私有字段可见模块内通过 take view 显式展开/折叠，跨边界靠公开 `lemma` 推理 | 维护封装性，防止抽象内部表示泄露到外部契约 |
| `.immortal`（含 `.constant`/`.global`） | 持久只读/全局共享堆区 $\mathcal{H}_{\text{immortal}}$ | 表达程序全生命周期有效的静态常量与全局区 |
| `sub_view(V1, V2)` | 足迹包含蕴涵 $\text{Foot}(V_1) \subseteq \text{Foot}(V_2)$ | 支撑子切片、结构体字段与父视图的权限派生 |
| `separated(V1, V2)` | 分离合取 `P(V1) * Q(V2)`，启用 Frame Rule | 显式建立非重叠证据，消除别名干扰 |
| `CapFact(V, ReadOnly \| Writable \| Align(N))` | 分数读权限 $\exists \pi.\, V \mapsto\{\pi\} \_$、独占写权限 $V \mapsto\{1\} \_$ 与对齐纯算术前提 $\text{addr}(V) \bmod N = 0$ | 将读写能力与硬件对齐要求统一映射到逻辑前提 |
| `CallSpec` 与 `f(a)'call_outcomes` / `f(a)'call_view` | 高阶 OSL 规范三元组 $\langle P_{\text{req}} \rangle\; f(a)\; \langle \Phi_{\text{outcomes},\,\text{ret\_view}} \rangle$ | 支持高阶函数与回调的参数化规范传递 |
| `outcomes` 分支与 `!E` | OSL 多出口 outcome 断言 $\Phi_1 \oplus_o \Phi_2$ | 区分并分别约束正常返回与各类错误出口 |

> [!IMPORTANT]
> Flurry 的普通 `*T` 允许顺序别名（sequential aliasing），因此翻译到 OSL 时**不得**仅凭形参列表出现两个 `*T` 就隐式构造分离合取 `*`。只有具备显式 `separated` 契约、结构体非重叠字段布局，或已经静态证明不相交的地址区间时，才允许将两份资源拆入分离合取。

#### 显式分离证据对比示例

```flurry
-- 合法：通过 separated 契约显式建立 dst 与 src 的空间分离，OSL 翻译为分离合取 *
verified fn swap_disjoint(a: *u64, b: *u64)
where
    requires:disjoint separated(a'refcell, b'refcell),
    ensures:swapped a.* == b'old.* and b.* == a'old.*,
{
    let tmp = a.*;
    a.* = b.*;
    b.* = tmp;
}

-- 注意：若省略 separated(a'refcell, b'refcell)，a 与 b 可能指向同一槽位，
-- OSL 不会凭空假定两份独占写权限分离，写入规则须考虑别名或要求调用方提供分离证据。
```

---

### 3. 表面语法与诊断标签约定

为使复杂验证代码具备良好的可读性、可控的求解性能与精确的失败定位，构想预先固定以下语法与诊断约定：

#### `asserts` 与 `assumes` 对偶

- **`asserts`**：用于在函数体中书写要求静态证明的中间断言或证明提示步骤（例如引理应用前的算术桥梁或区间划分），由验证引擎强制 discharge，绝不跳过证明义务。
- **`assumes`**：用于显式引入外部条件事实，或衔接下述渐进验证/运行时验证的动态检查门禁。所有 `assumes` 都在依赖图中显式留痕，不会静默伪装成静态定理。

#### `unfold` / `fold` 作为 take view

- 抽象分离谓词的展开与折叠复用全局 `expr'view` 后缀语法（如 `self'unfold` / `self'fold`，或在多谓词场景下指定谓词名 `self'unfold(inv)` / `self'fold(inv)`）。
- 这一设计既避免了引入散落的专用语句关键字，也避免验证器对递归分离谓词执行盲目自动展开而导致求解器发散，让证明节奏保持在可预测的局部控制之下。

#### 统一 `:label` 诊断标签

`requires`、`ensures`、`case`、`asserts`、`assumes`、`invariant`、`decreases` 均支持附加 `:label` 诊断标签：

| 语法位置 | 标签示例 | 失败时的诊断定位价值 |
|---|---|---|
| `requires` | `requires:in_bounds` | 指出调用点未满足的具体前置条件 |
| `ensures` | `ensures:sorted` | 指出函数退出路径未兑现的后置性质 |
| `case` | `case:need_realloc` | 指出多出口 `outcomes` 中失配的具体结果分支 |
| `invariant` | `invariant:prefix_ok` | 区分循环入口建立失败与循环体保持失败 |
| `decreases` | `decreases:remaining` | 定位终止下降量未严格递减或未下界有界 |
| `asserts` | `asserts:len_preserved` | 定位函数体中某一证明桥梁步骤未能导出 |
| `assumes` | `assumes:after_resume_unchanged` | 追踪运行时验证门禁或外部可信边界来源 |

#### 验证引擎分层路线构想

验证引擎规划采用 **OSL 符号堆执行（Symbolic Execution） + 一阶 SMT 后端** 的双层协作架构：

1. **前端符号堆执行层**：沿具体 Host Pipeline IIR 的结构化控制流前向推进，维护当前符号堆的分数/独占权限、谓词折叠状态与多 outcome 分支。若出现权限不足、使用已终结资源或忘记展开私有谓词，符号堆执行器直接精确定位到对应源码行与 `:label`，给出直观的空间诊断。
2. **后端一阶 SMT 求解层**：将符号执行过程中剥离出的纯算术不等式、位向量约束、有限量词、抽象序列/集合（`Seq`/`Set`）以及 `spec fn` 纯函数义务编码并交由 SMT 求解器判定；若求解器返回反模型，则将其映射回源码变量名与 `:label` 形成可读反例。

```text
具体 Host Pipeline IIR
        │
        ▼
┌─────────────────────────────────────────┐
│  OSL 符号堆执行（权限 / 折叠 / Outcome） │ ──▶ 空间权限错误直接定位源码行与 :label
└─────────────────────────────────────────┘
        │ 剥离纯算术、位向量、Seq/Set 与 spec fn 义务
        ▼
┌─────────────────────────────────────────┐
│          一阶 SMT 求解器后端            │ ──▶ 反模型映射回变量名与 :label
└─────────────────────────────────────────┘
```

---

### 4. 代数效应与 `verified` 的边界

代数效应的自由控制流转移与分离逻辑的局部堆推理之间存在清晰的理论与工程边界：

- **支持 direct passing 代数效应**：`verified` 原生支持 direct passing 风格的代数效应。其本质是显式环境能力传值，不引入任意非局部 continuation 捕获或多次恢复，因此可直接纳入标准 OSL 调用三元组与 Frame Rule。
- **不支持非 direct passing 代数效应**：`verified` **不支持**一般可恢复 delimited continuation 风格的代数效应——一般可恢复多阶段控制流与分离逻辑资源所有权的完整形式化结合仍属学术界开放难题。
- **经由 `assumes` 跨越边界**：当 `verified` 代码必须与使用非 direct passing 代数效应的外部模块交互时，两者边界通过显式 **`assumes`** 衔接，由下述渐进验证与运行时验证基础设施负责跨边界条件的动态核验，而不是削弱静态证明器健全性。

| 效应形态 | `verified` 支持策略 | 边界处理机制 |
|---|---|---|
| direct passing 效应（如 `^attrs.effects.direct_passing`） | 直接静态验证 | 视为显式环境能力传值，正常应用 OSL 三元组与 Frame Rule |
| 非 direct passing（一般可恢复 delimited continuation） | 不在静态 OSL 内直接验证 | 跨边界处通过显式 `assumes` 交由同步 RV 验证门禁核验 |

---

## 二、渐进验证、运行时验证与结构化程序观测（SPO）

### 1. 为什么需要渐进验证（Gradual Verification）

Flurry 作为面向系统底层、并发、硬件交互与异构计算的通用语言，必须支持动态分派、FFI、操作系统调用与一般代数效应；要求对整个大型工程做全静态形式化证明既不现实，也不符合工程成本效益。因此，Flurry 的验证体系采用**渐进验证（Gradual Verification）**：

- **静态可证区域**：在 `safe`（确定性受限内存效果片段）或 `verified`（OSL + SMT）内静态消除检查并签发静态证书；
- **非静态边界区域**：当控制流跨越静态不可证边界（如非 direct passing 代数效应、复杂运行时不变量、硬件寄存器或外部系统交互、未验证第三方组件）时，通过 **`assumes`** 明确将剩余义务移交给**运行时验证（Runtime Verification, RV）**动态核验引擎；
- **结构化程序观测（SPO）**：作为 RV 体系下的核心动态观测基础设施，SPO 借助平台 eBPF 等低开销探针机制，对被观测程序实施同源、结构化的运行时观测与采样。

---

### 2. SPO 的核心特征与三角色架构

在传统的独立探针工作流中，观测逻辑通常需要以独立源码单独维护，手工对齐二进制结构体偏移、BTF 类型描述与 ringbuf 序列化协议，容易与被观测程序的真实语义脱节。**SPO 的核心特征在于观测代码与被观测程序完全同源**：二者共享同一套 Flurry 类型定义、枚举变体、字段布局与编译管线，彻底消除跨语言手工偏移同步与反序列化样板。

SPO 将一次完整的观测执行划分为三个职责清晰、紧密协作的角色：

| 角色 | 执行域 | 核心职责 | 数据边界 |
|---|---|---|---|
| **被观测者（Observed Program）** | 目标程序正常执行流 | 在关键语义位置声明具名采样点，并在执行到达该位置时准备参数 | 通过同源函数模板签名暴露结构化参数 |
| **采样程序（Sampler）** | 内核态探针管线（如 eBPF） | 在采样点就地执行轻量过滤、聚合与有限状态更新，过滤无关事件 | 仅将命中条件或聚合后的精简事件跨越内核/用户态边界 |
| **观测者（Observer）** | 用户态观测进程/线程 | 接收采样程序送出的精简事件，执行日志输出、持久化、复杂统计、外部告警或交互式诊断 | 拥有完整用户态 I/O 与系统调用能力 |

```text
被观测者（目标程序采样点）
        │ 同源模板签名传参（共享 Flurry 类型与布局）
        ▼
采样程序（内核态 eBPF 探针：纯过滤 / 聚合 / 有限状态更新）
        │ 精简事件（观测模式异步 ringbuf / 验证门禁模式同步更新）
        ▼
观测者（用户态进程：日志 / 统计 / 告警 / 交互诊断）
```

> [!TIP]
> 结合 Flurry 的纯度分析（runtime purity）与 Pipeline Projection 架构，未来可进一步探索由编译器自动拆分单一观测定义：将纯过滤逻辑与有限状态机转移自动投影到内核态采样管线，同时将包含 `system()` I/O 与复杂用户态处理的部分保留在用户态观测者中。

---

### 3. 同源采样点：函数模板与层级路径规范

采样点直接复用 Flurry 既有的**函数模板（`template fn`）**机制，借由类型系统在编译期严格保证“被观测者准备参数”与“观测者消费参数”两端的参数名、类型与布局完全一致。

采样点路径统一遵循三段式层级结构：**`object_path.motion.moment`**

| 路径段 | 含义 | 示例 |
|---|---|---|
| `object_path` | 被观测对象在系统逻辑结构中的层级路径 | `GPUDevice.cluster.cta.sm.warp` |
| `motion` | 该对象上发生的具名语义动作 | `decode_instruction`、`execute`、`resume` |
| `moment` | 动作所处的精确观测时刻 | `before`、`after`、`error` |

以下以一个 GPU 硬件仿真器为例展示 SPO 观测者的构想形态：

```flurry
-- decode_instruction 是仿真器定义的采样点，遵循 object_path.motion.moment 路径规范。
-- 被观测者在仿真代码位置准备参数，观测者经由函数模板复用同一签名消费参数。
fn oh_my_little_gpu_observer use GPUDevice.cluster.cta.sm.warp.decode_instruction.after {
    return while not (cluster_id, cta_id, sm_id, warp_id) matches (0, 0, 0, 0);

    if decoded_instruction.opcode == .yield {
        println("Instruction: {}", decoded_instruction);
    }
}
```

在该示例中：
- 观测者通过 `use GPUDevice.cluster.cta.sm.warp.decode_instruction.after` 绑定到采样点模板，自动获得 `cluster_id`、`cta_id`、`sm_id`、`warp_id` 与 `decoded_instruction` 等结构化参数；
- 前置守卫 `return while not ...` 负责轻量过滤（未来可投影到内核态 Sampler 就地丢弃无关 warp 事件），仅当命中目标 warp 且译码指令为 `.yield` 时才进入用户态输出逻辑。

---

### 4. 跨采样时间的结构化组织（待自举后深入设计）

单点采样只能观察孤立的瞬时切片；真正的程序观测与运行时验证往往需要**跨采样时间**关联多个时刻与状态——例如度量 `before` 到 `after` 的精确时延、检验跨指令的时序协议、或在跨越代数效应挂起与恢复区间期间持续监控共享内存不变量。自举后将围绕以下三个方向展开结构化设计：

#### 1. 沿 `object_path` 树状层级的结构化作用域挂载

- 允许将有状态观测者直接挂载到路径前缀（如 `GPUDevice.cluster.cta.sm.warp` 或 `GPUDevice.cluster.cta`），由运行框架自动以该层级实例的身份作为状态关联键；
- 当对应的父对象或当前层级对象退出作用域或销毁时，关联观测状态自动收尾并清理，从根源消除手工维护全局 HashMap 所导致的键拼接样板与状态泄漏问题。

#### 2. 跨时间协议的结构化表达（Monitor Automaton）

- 支持以顺序结构化控制流描述跨时间时序协议（例如：等待某启动采样点触发 → 在时间窗内排斥任意违规事件 → 直至结束采样点到达后提交判定）；
- 编译器将该结构化协议降码为无无界外循环的确定性有限状态机（Monitor Automaton），既天然满足 eBPF verifier 对有界执行和静态可验证性的严格约束，又可直接作为 Runtime Verification 的在线监控自动机。

#### 3. 异步观测模式与同步 `assumes` 验证门禁的严格区分

| 运行模式 | 适用场景 | 同步与投递语义 | 过载 / 事件丢失策略 |
|---|---|---|---|
| **观测模式（Observational / Async）** | 性能追踪、仿真观测、线上诊断 | 采样端经 ringbuf 异步推送到用户态观测者，优先保证对被观测者的极低侵入 | 允许统计丢包并继续执行被观测程序，**绝不能**充当 `verified` 逻辑证据 |
| **验证门禁模式（Enforcing / Sync）** | 支撑 `verified` 边界上的 `assumes`（如确认跨越非 direct passing 效应期间目标区域未被篡改） | 状态判定必须在采样点同步更新，在 `assumes` 检查点同步读取 | 缓冲区满、监控不可用或事件丢失时严格遵循 **fail-closed** 原则保守判为验证失败，绝不静默放行 |

---

## 相关文档

- [安全等级](safety.md) — `safe` / `unsafe` / `verified` 三层边界与调用矩阵
- [Flurry 的 Lean 语义与 OSL 验证设计](lean-osl.md) — 已可构建的 Lean 4 OSL、渐进验证与渐近成本研究模型
- [契约、推导与验证](../resource-management/contracts-and-verification.md) — `safe` 与 `verified` 的契约交接机制
- [函数模板](../functions/templates.md) — `template fn` 同源签名复用机制
- [管线投影](../pipeline-projection/index.md) — 面向异构执行域的编译管线投影架构
