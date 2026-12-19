# 程序验证与结构化程序观测构想（自举后）

> [!NOTE]
> 本文记录 Flurry **一般程序验证（General Program Verification）**、**渐进验证（Gradual Verification）与运行时验证（Runtime Verification）** 以及 **结构化程序观测（Structural Program Observation, SPO）** 的总体架构构想。完整的验证与观测引擎留待编译器自举后再启动正式设计与实现；现阶段仅固定核心方向、与 `safe` 内存效果体系的接口边界以及基础语法约定。

---

## 一、一般程序验证（OSL + Host Pipeline IIR）

### 1. 形式化基底与检查位置

- **形式化基底：Outcome Logic + Separation Logic（OSL）**
  - Flurry 函数原生具备多出口语义：正常交付 `T`、可选 `null`、多标签错误行 `!E1 !E2`、以及验证检查失败路径。
  - Outcome Logic 的多分支结果分解（$\langle P \rangle\ C\ \langle \Phi \rangle$）与 Flurry 的 `outcomes` 条件分支及错误行天然对应，能为正常出口与各错误出口分别提供精确的后置保证（例如容器扩容失败时保留旧缓冲区与原内容的强失败保证）。
  - Separation Logic 的分离合取（`*`）与 Frame Rule 为指针、切片与堆容器提供局部内存推理底座。
- **检查载体：Host Pipeline IIR（具体实例）**
  - 检查不放在 HIR 或泛型 `BodyIr`，而是放在进入 **host pipeline 的具体 IIR** 上执行：
    - 此时所有 `comptime` 计算、`inline if`、`quote fn`、CMTT splice、泛型实参、已选 trait / `Drop` / `Allocator` 实现以及宿主目标布局（字长、字段偏移、对齐、零大小类型）均已确定，OSL 只需面对具体布局的一阶堆；
    - 与此同时，IIR 仍保留结构化控制流（`while` / `if` / `match`）、闭包捕获、显式错误行 `!E` 与资源清理语义，无需从底层 SSA 反推控制结构；
    - 未来若为 GPU 等设备管线设计专用并发验证器，可在各自 target pipeline IIR 上独立接入，与 host OSL 解耦。
- **泛型 `verified fn` 的验证策略**
  - 统一只在具体 host pipeline IIR 实例上检查，不另建泛型层伪 IIR 验证器。
  - 最终交付产物前，依赖闭包中实际用到的每个 `verified` 实例都须完成目标布局下的真实证明；泛型库作者通过自行编写 test case 触发关键具体实例化的验证。

### 2. 与 `safe` 内存效果体系的统一接口

`verified` 不要求用户学习一套与 `safe` 割裂的规格语言，而是复用同一套表面构造并在 OSL 中赋予更强解释：

| 表面语法 / `safe`（HO-DOSL）概念 | `verified` 层的 OSL 解释 |
|---|---|
| `ptr'refcell` | 单格权限断言 `ptr ↦{π} v`（`read` 对应分数权限 $0 < \pi \le 1$，`write`/`kill` 对应独占权限 $\pi = 1$） |
| `ptr'refcell(b..e)` | 迭代分离合取 $\bigast_{i \in [b, e)} (\text{ptr} + i \mapsto\{\pi\} v_i)$ |
| `x'reach` | 值 `x` 携带外部依赖片段的抽象足迹谓词 $\text{Reach}(x)$ |
| 私有容器 `spec fn` 视图（如 `vec.buffer()`） | 抽象分离谓词；在私有字段可见模块内通过 take view 显式展开/折叠，跨边界靠公开 `lemma` 推理 |
| `.immortal`（含 `.constant`/`.global`） | 持久只读/全局共享堆区 $\mathcal{H}_{\text{immortal}}$ |
| `sub_view(V1, V2)` | 足迹包含蕴涵 $\text{Foot}(V_1) \subseteq \text{Foot}(V_2)$ |
| `separated(V1, V2)` | 分离合取 `P(V1) * Q(V2)`，启用 Frame Rule |
| `CapFact(V, ReadOnly \| Writable \| Align(N))` | 分数读权限 $\exists \pi.\, V \mapsto\{\pi\} \_$、独占写权限 $V \mapsto\{1\} \_$ 与对齐纯算术前提 $\text{addr}(V) \bmod N = 0$ |
| `CallSpec` 与 `f(a)'call_outcomes` / `f(a)'call_view` | 高阶 OSL 规范三元组 $\langle P_{\text{req}} \rangle\; f(a)\; \langle \Phi_{\text{outcomes},\,\text{ret\_view}} \rangle$ |
| `outcomes` 分支与 `!E` | OSL 多出口 outcome 断言 $\Phi_1 \oplus_o \Phi_2$ |

> [!IMPORTANT]
> Flurry 的普通 `*T` 允许顺序别名，因此翻译到 OSL 时**不得**仅凭形参出现两个 `*T` 就隐式构造分离合取 `*`。只有具备显式 `separated` 契约、非重叠结构体布局或已证不相交区间时，才拆入分离合取。

### 3. 表面语法与诊断标签约定

- **`asserts` 与 `assumes` 对偶**：
  - `asserts` 用于在函数体中书写要求静态证明的断言或证明提示步骤；
  - `assumes` 用于引入条件事实或衔接运行时动态验证。
- **`unfold` / `fold` 作为 take view**：
  - 抽象分离谓词的展开与折叠复用全局 `expr'view` 语法（如 `self'unfold` / `self'fold` 或指定谓词名 `self'unfold(inv)`），不引入散落的专用语句关键字，也避免自动盲目展开递归谓词导致求解发散。
- **统一 `:label` 诊断标签**：
  - `requires`、`ensures`、`case`、`asserts`、`assumes`、`invariant`、`decreases` 均支持附加 `:label`（如 `case:need_realloc`、`requires:in_bounds`、`ensures:sorted`、`invariant:prefix_ok`、`decreases:remaining`），用于在验证失败或反例报告中直接定位到具体子句。
- **验证引擎路线构想**：
  - 采用 **OSL 符号堆执行（Symbolic Execution） + 一阶 SMT 后端** 的分层路线：符号堆执行沿 IIR 结构化控制流维护符号堆权限与多 outcome 分支，直接精确定位缺失权限或未折叠谓词的源码行；剥离后的纯算术、量词、`Seq`/`Set` 与 `spec fn` 义务交由 SMT 求解并回收具体反例。

### 4. 代数效应与 `verified` 的边界

- `verified` **支持 direct passing** 风格的代数效应（本质为显式环境传值，不引入任意非局部 continuation 恢复）。
- `verified` **不支持非 direct passing（一般可恢复 delimited continuation）的代数效应**——一般可恢复效应与分离逻辑的完整形式化结合仍属学术界未解问题。
- 当 `verified` 代码与非 direct passing 代数效应交互时，两者边界通过 **`assumes`** 衔接，由下述渐进验证与运行时验证基础设施承担跨边界条件的动态核验。

---

## 二、渐进验证、运行时验证与结构化程序观测（SPO）

### 1. 为什么需要渐进验证（Gradual Verification）

Flurry 作为系统级语言具有完整的底层能力、动态分派、并发、FFI 与一般代数效应，不可能也不应要求对整个程序做全静态形式化证明。因此验证体系采用**渐进验证（Gradual Verification）**：

- 静态可证的部分在 `safe`（确定性受限片段）或 `verified`（OSL + SMT）中静态消除检查；
- 跨越非静态边界（如非 direct passing 代数效应、复杂运行时不变量、硬件/系统交互、未验证外部组件）时，通过 **`assumes`** 交给**运行时验证（Runtime Verification, RV）**动态验证引擎；
- **结构化程序观测（Structural Program Observation, SPO）** 是 RV 体系下的一种核心动态观测手段，借助平台 eBPF 等机制对被观测程序实施低开销、同源的运行时观测与采样。

### 2. SPO 的核心特征与三角色架构

与传统 eBPF 程序（需手写独立 C 代码、BTF 偏移与 ringbuf 反序列化协议，与目标程序语义割裂）不同，**SPO 的观测代码与被观测程序完全同源**，共享同一套 Flurry 类型、枚举、字段布局与编译管线。

SPO 将观测执行划分为三个协作角色：

1. **被观测者（Observed Program）**：在关键位置声明具名采样点，并在执行至采样点时准备对应参数。
2. **采样程序（Sampler，内核态执行）**：部署于 eBPF 等内核态探针管线，在采样点就地执行轻量过滤、聚合与有限状态更新，避免无关事件跨越内核/用户态边界。
3. **观测者（Observer，用户态执行）**：接收采样程序送出的精简事件数据，执行完整用户态逻辑（日志输出、持久化、复杂统计、外部告警或交互式诊断）。

*(结合 Flurry 的纯度分析与 Pipeline Projection，未来可探索由编译器将单一观测定义中的纯过滤/有限状态转移自动投影到内核态采样管线，将含 `system()` I/O 的逻辑保留在用户态观测者中。)*

### 3. 同源采样点：函数模板与层级路径规范

采样点采用 Flurry 既有的**函数模板（`template fn`）**设计，以类型系统严格保证“被观测者准备参数”与“观测者消费参数”两端签名完全一致。

采样点路径遵循三段式层级结构：**`object_path.motion.moment`**
- `object_path`：被观测对象在系统结构中的层级路径（如 `GPUDevice.cluster.cta.sm.warp`）；
- `motion`：该对象上发生的语义动作（如 `decode_instruction`、`execute`、`resume`）；
- `moment`：动作所处的精确观测时刻（如 `before`、`after`、`error`）。

以下以一个 GPU 硬件仿真器为例展示 SPO 观测者的形态构想：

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

### 4. 跨采样时间的结构化组织（待自举后深入设计）

单点采样仅能观察孤立时刻；真正的程序观测与运行时验证往往需要**跨采样时间**关联多个时刻与状态（如 `before` → `after` 时延、跨指令时序协议、跨越代数效应挂起/恢复区间的不变量保持）。自举后将围绕以下方向展开结构化设计：

1. **沿 `object_path` 树状层级的结构化作用域挂载**：
   - 将有状态观测者挂载到路径前缀（如 `GPUDevice.cluster.cta.sm.warp` 或 `GPUDevice.cluster.cta`），自动以层级实例身份作为状态关联键，并在父/当前对象退出时自动收尾清理，消除传统 eBPF 中手工维护全局 HashMap 带来的状态泄漏与拼键样板。
2. **跨时间协议的结构化表达（Monitor Automaton）**：
   - 支持以顺序结构化控制流（例如等待某采样点触发、在时间窗内排斥违规事件直至结束事件到达）描述时序协议，并由编译器降码为无界外循环的确定性有限状态机，既适配 eBPF verifier 约束，又直接充当 Runtime Verification 的监控自动机。
3. **异步观测模式与同步 `assumes` 验证门禁的严格区分**：
   - **观测模式（Observational / Async）**：用于追踪、仿真观测与性能诊断，采样端经 ringbuf 异步推送，优先保证对被观测者的极低侵入；
   - **验证门禁模式（Enforcing / Sync）**：用于支撑 `verified` 边界上的 `assumes`（例如确认跨越非 direct passing 代数效应期间目标区域未被篡改），须保证状态判定在采样点同步更新、在 `assumes` 处同步读取，且在缓冲区满或事件丢失时遵循 **fail-closed** 原则保守判为验证失败，绝不静默放行。
