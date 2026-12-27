# 中端论文机制手册（一）：RVSDG、Nesting Tree、MimIR、HO-DOSL、E-Graph 栈与 Exo 2 Cursor

> 面向 `compiler-neo` 唯一中端包 `luna_flow_ir` 与 `luna_egraph`（Proposal 0013 Layer 3B）。本文提炼 8 篇主干论文的精确形式化模型、核心算法、数学不变量、工程边界，并给出可直接落地的 Flurry 面向数据（DOD）布局、复杂性界与 Lisp 风格 S-expression `Display` 契约。

---

## 0. 文献核验与机制全景图

### 0.1 已核验主干文献清单

| 机制模块 | 权威文献 | 发表载体与标识 | 在 Flurry `FlowIR` / `luna_egraph` 中的角色 |
|---|---|---|---|
| **RVSDG 核心与优化** | Nico Reissmann, Jan Christian Meyer, Helge Bahmann, Magnus Själander. *RVSDG: An Intermediate Representation for Optimizing Compilers*. | **ACM TECS 2020** (Vol. 19, No. 6), DOI `10.1145/3391902`, `arXiv:1912.05036`（注：2020 主论文刊于 ACM TECS；其配套破坏/重构论文刊于 ACM TACO 2015） | `FlowIR` 唯一中端图核：6 类节点、区域边界、状态边、DNE/INV/LICM/跨 CGU 内联 |
| **RVSDG 无损破坏** | Helge Bahmann, Nico Reissmann, Magnus Jahre, Jan Christian Meyer. *Perfect Reconstructability of Control Flow from Demand Dependence Graphs*. | **ACM TACO 2015** | 谓词续体范式（PCNF）与 `FlowIR -> CFG / MachIR / Wasm` 无开销结构化降级 |
| **Nesting Tree** | Roland Leißa, Johannes Griebler. *SSA without Dominance for Higher-Order Programs*. | **PACMPL / PLDI 2026**, DOI `10.1145/3808286`, `arXiv:2604.09961` | 替代 CFG 支配树，基于自由变量（`fv`）以 $O(n \log n)$ 维护高阶闭包与 OSDC 续体作用域 |
| **强类型可扩展 IR** | Roland Leißa, Marcel Ullrich (Ulrich), Joachim Meyer, Sebastian Hack. *MimIR: An Extensible and Type-Safe Intermediate Representation for the DSL Age*. | **PACMPL / POPL 2025**, DOI `10.1145/3704840`, `arXiv:2411.07443` | 强类型单核 + Axiom/Plugin 方言扩展 + 直接风格/CPS 统一（续体 $T \to \bot$） |
| **无环追加 ægraph** | Chris Fallin. *ægraphs: Acyclic E-graphs for Efficient Optimization in a Production Compiler*.（零序列化嵌入参考 `eqsat`, EGRAPHS '25 `arXiv:2505.09363`） | **EGRAPHS @ PLDI 2023**（Cranelift） | 常规/`-O1` 档：`FlowIR` 内嵌无环仅追加 E-Graph、Union 链与单遍 `ScopedHashMap` Elaborator |
| **关系等价饱和 `egglog`** | Yihong Zhang, Yisu Remy Wang, Oliver Flatt, David Cao, Philip Zucker, Eli Rosenthal, Zachary Tatlock, Max Willsey. *Better Together: Unifying Datalog and Equality Saturation*. | **PACMPL / PLDI 2023**, DOI `10.1145/3591239`, `arXiv:2304.04332` | `max-opt` 档：函数表 + 格 `:merge` + 半朴素增量求值 + 关系 E-Matching + `rebuild()` |
| **槽位 E-Graph** | Rudi Schneider, Marcus Rossel, Amir Shaikhha, Andrés Goens, Thomas Kœhler, Michel Steuwer. *Slotted E-Graphs: First-Class Support for (Bound) Variables in E-Graphs*. | **PACMPL / PLDI 2025**, DOI `10.1145/3729326` | 一等绑定变量/槽位、`AppliedId`、`SlotMap`、冗余槽剪枝、对称群与无捕获替换 |
| **有副作用提取 Statewalk DP** | Oliver Flatt, Anjali Pal, Yihong Zhang, Ryan Tjoa, Kirsten Graham, Alex Fischman, Chandrakana Nandi, Eli Rosenthal, Zachary Tatlock, Haobin Ni. *Efficient Extraction for Effectful E-Graphs*. | **PACMPL / OOPSLA2 2026**, DOI `10.1145/3839530`, `arXiv:2609.31887`（`eggcc`） | 免 ILP 多项式/FPT 提取，利用 HO-DOSL 切分压低 `statewalk width` |
| **用户态调度 Cursor** | Yuka Ikarashi, Kevin Qian, Samir Droubi, Alex Reinking, Gilbert Louis Bernstein, Jonathan Ragan-Kelley. *Exo 2: Growing a Scheduling Language*. | **ASPLOS 2025**, DOI `10.1145/3669940.3707218`, `arXiv:2411.07211` | `meta.flow` 极小 TCB Cursor（Actions / Inspection / Forwarding / Precondition 检查） |

### 0.2 机制协同数据流（单 CGU 唯一中端 `FlowIR`）

```mermaid
flowchart LR
    IIR["IirUnit + FnVerificationSummary (HO-DOSL)"] --> BUILD["RVSDG 构造 + HO-DOSL 状态链切分 + Nesting Tree 初始化"]
    BUILD --> EARLY["早期规范化: DNE / INV / 局部 ægraph"]
    EARLY --> SUM["冻结 InlineSummary (含 inline_summary_hash)"]
    SUM --> ILN["跨 CGU Lambda 替换内联 (零 CFG/Phi 修复)"]
    ILN --> POST["内联后优化: Exo 2 Cursor 调度 / MimIR 方言降码 / SPL-PCSP LOSPRE"]
    POST --> O1["常规档: 内嵌 ægraph 单遍 Elaborator"]
    POST --> O3["max-opt 档: 有界 egglog + Slotted + Statewalk DP + SMT ProofCert"]
    O1 & O3 --> DEST["RVSDG Destruction (PCNF) -> MachIR / Wasm32 / LLVM Oracle"]
```

---

## 1. RVSDG：区域化值状态依赖图（Reissmann et al., ACM TECS '20; Bahmann et al., ACM TACO '15）

### 1.1 精确图模型与基本不变量

RVSDG 是一棵**嵌套有向无环图（Hierarchical DAG）**，其核心约束将传统 CFG 隐式数据流反转为**显式需求依赖（Demand Dependence）**与**隐式结构化控制流**：

1. **区域（Region）**：每个区域 $R = (N_R, A_R, S_R, E_R)$ 包含：
   - 节点集合 $N_R$（分为简单节点与结构化节点）；
   - 有序**区域参数（Region Arguments）** $A_R = \langle a_0, \dots, a_{m-1} \rangle$（作为区域内部的**输出端口**供内部节点消费）；
   - 有序**区域结果（Region Results）** $S_R = \langle r_0, \dots, r_{k-1} \rangle$（作为区域内部的**输入端口**汇集区域输出）；
   - 区域内有向边 $E_R \subseteq (\text{OutPorts}(R) \times \text{InPorts}(R))$，其中 $\text{OutPorts}(R) = A_R \cup \bigcup_{n \in N_R} \text{Out}(n)$，$\text{InPorts}(R) = S_R \cup \bigcup_{n \in N_R} \text{In}(n)$。
2. **四大结构铁律（每趟 Pass 结束后由校验器 O(V+E) 强制检查）**：
   - **I-1（严格区域封闭 / Lexical Encapsulation）**：边**禁止**跨越区域边界。任何外部值进入子区域必须经由宿主结构节点的输入端口映射为子区域参数 $a_i$；任何内部值流出必须经由子区域结果 $r_j$ 映射为宿主输出端口。
   - **I-2（单区域严格无环 / Intra-Region Acyclicity）**：任意单个区域 $R$ 的依赖图 $(N_R, E_R)$ 必为 DAG。所有循环迭代全部由 $\theta$ 节点边界编码，所有递归绑定全部由 $\phi$ 节点边界编码。
   - **I-3（端口类型与边分类强类型化）**：每条边携带静态类型，并严格区分为 **Value Edge（纯值边，允许任意扇出 `fan-out >= 0`）** 与 **State Edge（线性状态边，同一状态域内默认 `in-degree = 1, out-degree = 1` 的线性令牌链，仅允许经显式 `StateSplit`/`StateJoin` 节点分叉合流）**。
   - **I-4（无 `undef` / 无 `poison`）**：沿用 Flurry 前端契约，任何节点输入均强定值；算术溢出语义显式编码为 `checked`/`wrapping`/`saturating` 与显式陷阱/错误边。

### 1.2 六类经典节点 + Flurry `Handle` 扩展的精确形式化定义

| 节点种类 | 子区域数 | 输入端口（外部视角） | 输出端口（外部视角） | 内部变量绑定关系 | 精确语义与 Flurry 映射 |
|---|---|---|---|---|---|
| **Simple** | $0$ | 零或多个值/状态输入 | 零或多个值/状态输出 | 无 | 原子运算（算术、`BitVec`、内存读写、`Apply`、方言 Axiom）。纯 P0 节点零状态端口 |
| **$\gamma$ (Gamma)** | $n \ge 2$ | 1 个判别谓词 $p \in [0, n)$ + $m$ 个入口输入 $i_0 \dots i_{m-1}$ | $k$ 个出口输出 $o_0 \dots o_{k-1}$ | **Entry Variables (`EV`)**：每个外部输入 $i_t$ 映射到 $n$ 个子区域的同位参数 $(a_{t}^{(0)}, \dots, a_{t}^{(n-1)})$；<br>**Exit Variables (`EX`)**：每个外部输出 $o_u$ 映射到 $n$ 个子区域的同位结果 $(r_{u}^{(0)}, \dots, r_{u}^{(n-1)})$ | 仅求值 $R_p$ 子区域（惰性/按需，非 VDG 急切求值）。直接对应 Flurry `if`、`match` 与 `DecisionDag` 多路判别 |
| **$\theta$ (Theta)** | $1$ | $m$ 个初始循环输入 $i_0 \dots i_{m-1}$ | $m$ 个终态循环输出 $o_0 \dots o_{m-1}$ | **Loop Variables (`LV`)**：严格 1-to-1 签名对齐。第 $t$ 个循环变量绑定四元组 $(i_t, a_t, r_t, o_t)$；外加子区域首个固定结果 $r_{\text{pred}} \in \{0, 1\}$ 作为**尾控制续行谓词** | **尾控制循环（`do-while`）**：首次迭代 $a_t \leftarrow i_t$；每轮求值体并算 $r_{\text{pred}}$ 与 $r_t$；若 $r_{\text{pred}} = 1$ 则并行更新 $a_t \leftarrow r_t$ 继续下一轮，否则输出 $o_t \leftarrow r_t$。`while(c) body` 编码为 $\gamma(c, \text{id}, \theta(\dots))$ |
| **$\lambda$ (Lambda)** | $1$ | $c$ 个捕获上下文输入 `ctx_0..c-1` | $1$ 个函数值输出 $f$ | **Context Variables (`CV`)**：外部捕获 $i_t \mapsto a_t^{\text{ctx}}$；其余区域参数 $a^{\text{arg}}_0 \dots a^{\text{arg}}_{p-1}$ 为函数形参；区域结果 $r_0 \dots r_{q-1}$ 为返回值与出口状态 | 函数或闭包抽象。配对 `Apply(f, args..., states...)` 简单节点完成调用；跨 CGU 时被调体冻结为只读 `InlineSummary` 切片 |
| **$\phi$ (Phi)** | $1$ | $c$ 个外部上下文输入 | $k$ 个互递归实体输出 | **Recursion Variables (`RV`)**：子区域中 $k$ 个递归参数 $a_0^{\text{rec}} \dots a_{k-1}^{\text{rec}}$ 与 $k$ 个递归结果 $r_0^{\text{rec}} \dots r_{k-1}^{\text{rec}}$ 构成固定点互绑定（仅允许绑定 $\lambda$ 或 $\delta$ 地址） | 互递归函数群（`letrec`）或循环引用静态表；区域内部依然保持无环（打破静态环） |
| **$\delta$ (Delta)** | $1$ | $c$ 个外部引用输入 | $1$ 个全局数据地址/符号输出 | **Context Variables (`CV`)** 映射到 1 个静态初始化子区域（产出常量数据或重定位） | 对应原子 CGU 中的 `data_unit`（`static` / `static var` / `.rodata` 常量表） |
| **`Handle`（Flurry 扩展）** | $1 + h$ | 捕获环境 + 入口状态令牌 + 代数效应令牌 | 正常结果 + 出口状态令牌 | 主体区域 $R_{\text{body}}$ + $h$ 个效应处理器区域 $R_{\text{op}_0 \dots \text{op}_{h-1}}$；显式携带 `EffectAbi`（`direct_passing` / `direct` / `capturing` / `async_request`） | 原生承载 Flurry 代数效应与零 TLS OSDC 边界；严格与 `!E` 错误值流分离（`!E` 仅是带判别标签的普通值流与 $\gamma$ 节点） |

> **关键边界：带 `break` / `continue` / 早退 `return` 的结构化循环编码**
> 单个 $\theta$ 节点只能有一个尾条件退出。对于 Flurry 中含 `break`、`continue` 或 `?`/`!` 早退的 `loop`/`while`：
> 1. 设路由状态变量 $\text{exit\_kind} \in \{\text{cont}, \text{brk}, \text{ret}, \text{err}\}$ 作为循环体内生成的离散谓词（仅在确实存在早退的循环引入）；
> 2. 经由 $\gamma$ 节点跳过当前迭代后续语句并汇流至 $\theta$ 尾端；
> 3. $\theta$ 的续行谓词 $r_{\text{pred}} = (\text{exit\_kind} == \text{cont})$；循环退出后仅当存在多退出路径时用外层 $\gamma(\text{exit\_kind})$ 分发。
> 4. 若循环无 `break`/`return`（单出口计数循环），零路由变量，直接是纯净单 $\theta$ 节点。

### 1.3 状态边穿线（State-Edge Threading）规则

在传统单状态边 RVSDG 中，所有有副作用操作（`Load`、`Store`、`Call`、`Perform`、`Trap`）必须沿一条全局状态边 $s_0 \to s_1 \to \dots \to s_k$ 串行穿线：
- **读写分离规则**：多个相邻 `Load` 若中间无可能别名 `Store`，可在 `StateSplit` 后并行扇出，经 `StateJoin` 汇合至下一次 `Store`；
- **结构化穿线**：
  - 进入 $\gamma$ 时，外部状态 $s_{\text{in}}$ 作为 Entry Variable 传入所有分支子区域，各分支各自穿线产出 $s_{\text{out}}^{(j)}$，通过 Exit Variable 合并为唯一外部状态 $s_{\text{out}}$；
  - 进入 $\theta$ 时，循环体内部有副作用的状态必须配对为 Loop Variable $(s_{\text{in}}, s_a, s_r, s_{\text{out}})$；若循环体对该状态域无写入/无依赖（纯读且不变），经 INV 重定向可直接绕过循环体。
- 在 Flurry 中，**第 4 节的 HO-DOSL 切分器**会把单条粗状态边拆分为多条互不冲突的细粒度线性状态链 $S_1, \dots, S_k$，使无关内存操作彻底脱离彼此的穿线依赖。

### 1.4 核心 RVSDG 变换算法与精确伪代码

#### 算法 1A：死节点消除（DNE — Dead Node Elimination）

DNE 一次统一传统 CFG 的 DCE、不可达代码消除、死循环变量消除与死分支出口消除。复杂度严格 $O(|V| + |E|)$：

```text
Algorithm RVSDG_DNE(root_region):
  mark_live_region(root_region, demand_all_results = true)
  sweep_unmarked_nodes_and_ports(root_region)

Procedure mark_live_region(R, live_result_mask):
  worklist <- empty stack
  for each r_j in R.results with live_result_mask[j] == 1:
    push origin_port(r_j) to worklist
  while worklist not empty:
    p <- pop(worklist)
    if p is already marked live: continue
    mark p live
    if p is region argument a_i of R:
      record a_i as demanded in R (will propagate upward to host node)
      continue
    n <- owner_node(p)
    mark n live
    match n.kind:
      Simple:
        for each in_port in n.inputs: push origin_port(in_port) to worklist
      Gamma:
        -- 仅激活外部被需求的出口输出 o_u 对应的各分支结果 r_u^(b)
        push origin_port(n.predicate) to worklist
        for each branch b in 0..n.subregions.len:
          mark_live_region(n.subregions[b], n.live_output_mask)
        -- 仅当某 Entry Variable 至少被一个分支需求时，才需求对应外部输入 i_t
        for each t in 0..n.entry_vars.len:
          if exists b s.t. a_t^(b) is live:
            push origin_port(n.inputs[t]) to worklist
      Theta:
        -- 尾谓词 r_pred 永远活（决定终止性！）
        -- 循环变量 t 若外部输出 o_t 活，或本轮迭代内部参数 a_t 被活节点需求，则其回边 r_t 必活（最小不动点）
        loop_live_results <- { r_pred } union { r_t | o_t is live }
        repeat until no new a_t becomes live:
          mark_live_region(n.body, loop_live_results)
          for each t where a_t is live and r_t not in loop_live_results:
            add r_t to loop_live_results
        for each t where a_t is live or o_t is live:
          push origin_port(n.inputs[t]) to worklist
      Lambda / Phi / Delta / Handle:
        -- 同理，按被需求的结果集合反向标活子区域与上下文输入 CV
```

> **Corner Case（终止性守卫）**：即使某个 $\theta$ 节点没有任何外部值/状态输出被使用，只要其**不能静态证明必终止**（即非 P0 保证终止循环），必须将其作为隐藏的“终止效应（termination state）”锚定到外层状态出口，防止 DNE 错误删掉无限循环（违反语言语义）。只有经前端 P0/验证层证明必终止的纯循环才允许整体消除。

#### 算法 1B：不变值重定向（INV）与循环不变代码外提（LICM / Push-Out `PSH`）

1. **Gamma 不变值重定向**：若 $\gamma$ 的某出口 $o_u$ 在**所有分支 $b$** 中的结果 $r_u^{(b)}$ 都直接连自同一个 Entry Variable $a_t^{(b)}$，则 $o_u$ 与外部输入 $i_t$ 恒等——直接将所有 $o_u$ 的外部使用者重定向到 `origin(i_t)`，再由 DNE 清除该出口。
2. **Theta 循环不变变量判定**：循环变量 $t$ 是**严格循环不变（Loop-Invariant）**的，当且仅当在 $\theta$ 区域内部 $r_t$ 的源端口直接等于 $a_t$（即 `origin(r_t) == a_t`）：
   - 对任意满足 `origin(r_t) == a_t` 的变量，外部输出 $o_t$ 直接重定向到 `origin(i_t)`（因无论迭代 $1$ 次还是 $N$ 次，值始终不变；注意 $\theta$ 至少执行 1 次！）。
3. **节点外提（Push-Out `PSH`）**：在 $\theta$ 区域内按拓扑正序扫描简单节点 $n$：
   - 若 $n$ 为 **P0 纯节点**（无状态输入/输出，不会 trap，且输入全部来自严格循环不变参数 $a_t$ 或常量），可将 $n$ 克隆至 $\theta$ 外部并新增一个不变循环变量传入其结果；
   - **重要边界（与 LOSPRE 的衔接）**：在 RVSDG 上无条件把所有不变简单节点（尤其是廉价地址计算、常量偏移）外提，会急剧拉长循环跨度内的活跃变量数量并导致后端寄存器 spill 风暴！因此 `FlowIR` 中 `PSH` **仅外提**：① 确定不增加压力的零成本重写（如不变量消除后使全部输入死掉，净压力 $\Delta P \le 0$），或 ② 消除昂贵不变内存负载/分支判别的候选；其余跨区域/跨循环代码放置统一交由 **SPL-PCSP LOSPRE**（见手册二）在寄存器压力模型下全局最优决策！

#### 算法 1C：跨 CGU Lambda 替换内联（ILN — 零 CFG/Phi 修复）

在原子 CGU 架构下，每个函数 CGU 在早期规范化后冻结不可变 **`InlineSummary`**（含指令数/纯度/属性标记、紧凑只读 `FlowIR` 子图切片以及内容指纹 `inline_summary_hash`）。调用方内联 `Apply(callee_ref, arg_0..p-1, st_0..s-1)` 的精确过程如下：

```text
Algorithm CrossCguInline(caller_flow, apply_node, callee_summary):
  -- 0. 记录增量缓存依赖：caller_deps.push(callee_summary.inline_summary_hash)
  R <- owner_region(apply_node)
  -- 1. 建立映射表 map: CalleePort -> CallerPort
  for i in 0..callee_summary.param_count:
    map[callee_summary.body.arg(i)] <- origin_port(apply_node.input(i))
  -- 2. 按后序/拓扑序将 callee_summary.body 全部节点深拷贝进区域 R
  --    (若 callee 含子 Gamma/Theta/Handle，递归克隆其子区域并重映射局部 FlowNodeId)
  for each node cn in callee_summary.body.nodes_in_topo_order:
    cn' <- clone_node_into_region(caller_flow, R, cn, map)
    for out_idx in 0..cn.out_count:
      map[cn.out(out_idx)] <- cn'.out(out_idx)
  -- 3. 零 Phi 修复：直接把 apply_node 的每个输出使用者重定向到映射后的 callee 区域结果！
  for j in 0..callee_summary.result_count:
    caller_result_port <- map[callee_summary.body.result(j)]
    reroute_all_uses(caller_flow, apply_node.out(j), caller_result_port)
  -- 4. 释放 apply_node（并立即触发局部状态边合并与后续重写）
  remove_node(caller_flow, apply_node)
```

**为何零 CFG 拆分 / 零 Phi 修复？** 因为 `Apply` 只是区域 $R$ 中的一个简单节点，被调方 $\lambda$ 体是一个满足严格区域封闭（I-1）与单区域无环（I-2）的子图；将其节点并入 $R$ 后，$R$ 依然保持无环 DAG（$\lambda$ 内部的循环封闭在子 $\theta$ 节点内），完全不涉及切分基本块、更新前驱后继表或重写支配边界 $\phi$ 函数！

#### 算法 1D：RVSDG 无损破坏（Destruction -> CFG / MachIR / Wasm32）

遵循 Bahmann et al. (ACM TACO '15) 与 Reissmann et al. (ACM TECS '20) 的三阶段破坏管线：

1. **阶段 1 — 区域规范化与调度（Region Scheduling）**：
   - 对每个区域 $R$，沿其依赖 DAG 生成线性指令序（使用基于临界路径与最小寄存器压力的 Sethi-Ullman / 压力感知拓扑排序），同时消除多余 `StateSplit`/`StateJoin` 伪节点（仅保留调度先后约束）。
2. **阶段 2 — 谓词续体范式（PCNF）结构化降级**：
   - **$\gamma(p, R_0, \dots, R_{n-1})$ 降级**：创建入口分派块 $B_{\text{head}}$（发射条件跳转或 `DecisionDag` 跳表）和汇合块 $B_{\text{join}}$；每个子区域 $R_b$ 递归降级为单入口单出口子图 $[B_{\text{head}} \to R_b \to B_{\text{join}}]$；`EV` 直接复用 $B_{\text{head}}$ 支配的 SSA 值（零拷贝），`EX` 映射为 $B_{\text{join}}$ 的块参数（Block Arguments / Parallel Copies）。
   - **$\theta(R_{\text{body}})$ 降级**：创建循环头块 $B_{\text{loop}}$（接收 `LV` 块参数 $a_t$，来自前驱初值 $i_t$ 与回边终值 $r_t$）；递归降级 $R_{\text{body}}$ 至尾端块 $B_{\text{latch}}$；在 $B_{\text{latch}}$ 按 $r_{\text{pred}}$ 发射条件回跳至 $B_{\text{loop}}$（带并行赋值 $a_t \leftarrow r_t$）或跌落至出口块 $B_{\text{exit}}$（直接使用 $r_t$ 对应 $o_t$）。
   - **短路与无冗余跳转优化（PCNF 精髓）**：当 $\gamma$ 的某分支内仅产出常量谓词并紧接外层 $\gamma$/$\theta$ 消费该谓词（如 `a and b` 或 `break` 路由变量）时，PCNF 将该常量谓词直接折叠为**跳转到目标续体块（computed continuation）**，彻底消除中间标志寄存器赋值与二次条件分支，实现与手写 CFG 零开销等价！
   - **`FlowIR -> target_wasm` 直译**：Wasm32 指令集本身就是严格结构化控制流（`block` / `loop` / `if-else` / `br_if`），因此 RVSDG 甚至无需经过平坦 CFG，可直接按区域树 1-to-1 发射 Wasm 结构块（$\gamma \mapsto \text{if/br\_table}$，$\theta \mapsto \text{loop + br\_if 0}$）。
3. **阶段 3 — 块参数与并行拷贝衔接**：保留 SSA 形式直接进入 `MachIR`（由 `MachIR` 寄存器着色完成后才执行 Parallel Copy Lowering 退出 SSA），或对 `TPDE` Debug 路径边遍历边做单遍值物化。

---

## 2. Nesting Trees：无支配关系的高阶 SSA 作用域追踪（Leißa & Griebler, PLDI '26）

### 2.1 动机：为何传统 CFG 支配树在 Flurry 中不适用

传统 SSA 依赖控制流支配关系（$\text{def}(v) \text{ dom } \text{use}(v)$），但在 Flurry 中存在两类根本失配：
1. **高阶闭包与零 TLS OSDC 续体**：闭包体和 `Handle` 中的效应处理器（`capturing`/`async_request`）作为一等值被传递、存储或在独立协程栈上恢复，**不存在单一第一阶 CFG 支配所有调用点**；
2. **控制流对数据流的过度近似**：CFG 上即使某分支不可达或某变量仅在局部数据路径流动，支配树仍被迫在合流点引入冗余结构；且每次内联/高阶重写都需要 $O(|E| \cdot \alpha(|V|))$ 重算全图支配树与支配边界。

### 2.2 精确形式化：自由变量（`fv`）与 Nesting Tree

遵循 Leißa & Griebler (PLDI '26, `arXiv:2604.09961`)，将 SSA 合法性与层次结构建立在**自由变量（Free Variables）**之上：

1. **可变绑定体（Mutable Scopes / Binders）**：将每个可引入新变量或封闭区域的构造——在 Flurry `FlowIR` 中即 `Lambda`、带局部参数的 `Gamma`/`Theta` 区域与 `Handle` 处理器——视为一个作用域节点 $m \in \mathcal{M}$，每个 $m$ 绑定一组参数 $\text{params}(m)$。
2. **自由变量集合 $\text{fv}(n)$**（自底向上定义）：
   - 若 $n$ 是局部参数 $p \in \text{params}(m)$，则 $\text{fv}(n) = \{p\}$（归属于作用域 $m$）；
   - 若 $n$ 是不可变纯节点（如 `Add(x, y)`），则 $\text{fv}(n) = \text{fv}(x) \cup \text{fv}(y)$；
   - 若 $m$ 是作用域节点（如 $\lambda$ 或子区域），则 $\text{fv}(m) = \left(\bigcup_{u \in \text{body}(m)} \text{fv}(u)\right) \setminus \text{params}(m)$。
3. **Nesting Tree $T_{\text{nest}} = (\mathcal{M} \cup \{\top\}, \text{parent}, \text{level})$**：
   - 每个作用域 $m$ 的父节点由其全部自由变量定义所在作用域的**最深公共嵌套需求**决定：
     $$\text{parent}(m) = \arg\max_{d \in \{\text{owner}(v) \mid v \in \text{fv}(m)\}} \text{level}(d) \quad (\text{若 } \text{fv}(m) = \emptyset \text{ 则 } \text{parent}(m) = \top)$$
   - **核心合法性不变量（SSA without Dominance）**：任意作用域 $m$ 依赖的所有自由变量定义作用域，必须在 $T_{\text{nest}}$ 中位于从 $m$ 到根 $\top$ 的唯一祖先链上（即对所有 $v \in \text{fv}(m)$，$\text{owner}(v) \preceq_{T_{\text{nest}}} \text{parent}(m)$）。一旦出现两个互不祖先的自由变量依赖，静态即刻检测出非法作用域越界或需显式闭包捕获提升（closure conversion）。

### 2.3 可变 IR 上的 $O(n \log n)$ 增量维护算法

在优化过程中（例如 CSE 复用外层表达式、闭包内联、节点提升），如果每次改动全图重算 `fv` 集合将退化为 $O(n^2)$。Leißa & Griebler 给出的增量维护策略在工程上具备三个关键机制：

1. **懒惰 / 局部化 `fv` 缓存 + 脏标记（Dirty Frontier）**：
   - 每个不可变纯节点维护紧凑自由变量集合（或只存其最深依赖作用域 `deepest_scope(n)` 与指向作用域集合的共享只读切片），仅当可变作用域节点 $m$ 的边被改写（`set_op(m, idx, new_val)`）时，将 $m$ 及其在依赖图中的反向引用链标记为脏，并仅沿 `level` 严格下降的方向更新。
2. **作用域深度（`level`）与 LCA 快速判定**：
   - 任何纯表达式 $e$ 可以合法悬浮（float / hoist）到的**最外层作用域**恰好就是：
     $$\text{earliest\_scope}(e) = \arg\max_{v \in \text{fv}(e)} \text{level}(\text{owner}(v))$$
   - 只要不违反状态边约束，将纯表达式 $e$ 从内层 $\theta$/$\lambda$ 提升到 $\text{earliest\_scope}(e)$ 只需 $O(1)$ 查深度表，**完全不需要支配树**！
3. **与 RVSDG `Gamma`/`Theta` 及分支/短路降级的交互**：
   - **RVSDG 第一阶结构**（`Gamma`/`Theta`）天然构成一棵词法区域树 $T_{\text{region}}$；
   - **Nesting Tree $T_{\text{nest}}$** 是 $T_{\text{region}}$ 的**放松与高阶推广**：① 对无状态逃逸的纯子图，$T_{\text{nest}}$ 揭示比 $T_{\text{region}}$ 更宽松的合法放置位置（允许把在多个互斥 `Gamma` 分支里重复使用的纯计算提升到它们共同的 `earliest_scope`）；② 对高阶 `Lambda` 与 OSDC `Handle` 续体，$T_{\text{nest}}$ 精确追踪每个闭包/续体实际捕获的外层自由变量集合（精确区分无捕获纯函数 `fv = ∅`、局部借用闭包与逃逸闭包），直接喂给闭包转换与栈帧布局；
   - **短路与分支目标降级**：在将 `a and b` / `a or b` / 多重 `match` 守卫降级为嵌套控制目标时，每个跳转目标块被建模为参数化续体节点（类型 $T \to \bot$），其 `fv` 集合精确刻画哪些值必须跨短路边存活，配合 PCNF 避免为未消费的值生成多余块参数。

---

## 3. MimIR：强类型单核方言扩展与直接/CPS 统一（Ulrich et al., POPL '25）

### 3.1 核心思想与对 MLIR 的架构超越

MLIR 采用弱类型 `Operation` + 字符串属性 + TableGen 生成数十个互相转换的方言，带来严重的模板编译开销、跨方言静默语义漏洞与转换胶水代码爆炸。**MimIR (POPL '25, `arXiv:2411.07443`)** 提出截然不同的路线：

1. **单一强类型图 IR 核**：内核只有极小一组核心构造（基于构造演算 CoC 风格的高阶依赖类型图），所有扩展都必须经过内核的类型与结构不变量校验。
2. **Axiom（公理）与 Plugin（插件）**：
   - 第三方领域（如正则自动机、线性代数/SIMD、自动微分、UTF-8 扫描）不另造一套弱类型 IR，而是通过 **Plugin** 向内核注册带强类型签名的 **Axiom**（自定义原语操作）；
   - Plugin 同时提供关联的 **Normalizer（规范化重写器）** 与 **Lowering Pass（降码器）**，把高层 Axiom 逐步规约为低层通用原语。
3. **直接风格（Direct Style）与 CPS 的统一**：
   - 不同于前代 Thorin 强制一切用 CPS 表达，MimIR 将续体统一建模为返回底类型 $\bot$（`NoReturn`）的函数 $T \to \bot$；
   - 高层代数优化在可读性极强的直接风格上进行，而在需要非局部控制流/尾调用/低层代码块时局部转换为 CPS（`ds2cps` / `cps2ds`），两者在同一图核中无缝共存。

### 3.2 对 Flurry `FlowIR` 的精准工程剪裁（避开全 CoC 开销）

> **重要工程边界**：全量依赖类型归约（CoC $\beta/\iota$-reduction）留在中端会显著拉高图哈希规范化与内存开销。Flurry 已在前端 `fcu_elab` + `IirUnit` 完成全部依赖类型检查与单态化（`TermId`），因此 `FlowIR` **吸收 MimIR 的强类型 Axiom/Plugin 协议与 Direct/CPS 统一，不把 CoC 规约器搬进中端**：

1. **强类型方言注册协议（`FlowDialect`）**：每个第三方方言以纯 Flurry 包注册唯一 `DialectId`（16-bit）与 `LocalOpCode`（16-bit），并在静态元数据表 `DialectOpSpec` 中强制声明 5 项内核可 $O(1)$ 校验的契约：
   - **纯度上界 `max_purity: PurityLevel`**（P0–P5，单调性门禁：任何重写不得提高纯度消耗）；
   - **状态/效应签名 `state_mask: StateRequirement`**（要求哪些 HO-DOSL 状态域或代数效应令牌，禁止隐式绕过线性状态边）；
   - **输入/输出类型签名校验钩子**（固定静态类型签名或 `comptime` 约束谓词，拒绝弱类型 `Any` 逃逸）；
   - **是否可推测与可复制标志**（`speculatable: bool`, `duplicable: bool` —— 决定 LOSPRE 与 ægraph `remat` 能否合法移动/复制该 Axiom）；
   - **强制基准降码（Reference Lowering）**：任何第三方 Axiom 必须提供将其降码回 `FlowIR` 核心原语的函数，保证在目标后端不认识该方言或超优化超时时 100% 安全回落。
2. **Direct Style 与 OSDC 续体统一**：普通函数、算术与 `Gamma`/`Theta` 全程保持直接风格（利于 E-Graph 代数重写与 SPL-PCSP）；仅在 `Handle` 效应处理器捕获续体（`capturing` / `async_request`）及 PCNF 破坏时使用返回 `NoReturn` 的续体节点，与 MimIR 理念完全对齐且零额外转换税。

---

## 4. HO-DOSL + RVSDG：细粒度线性状态链切分与 Statewalk 宽度压缩

### 4.1 为什么原生 RVSDG 在真实命令式代码中会“退化”

标准 RVSDG 论文默认把所有内存操作穿在**单一全局内存状态边 $S_{\text{mem}}$** 上。这会造成两个严重后果：
1. 两个互不相关的内存读写（如读取只读输入切片 `src[i]` 与写入局部输出缓冲 `dst[j]`）被强行串行化，阻塞 LICM、向量化与 DDG 调度；
2. 进入有副作用 E-Graph（`Statewalk DP`）时，大量无关值被绑在同一条极长的单一状态链上，使跨状态步的数据流耦合急剧恶化，推高 `statewalk width`，导致提取变慢甚至被迫回退！

### 4.2 HO-DOSL 驱动的精确状态链切分算法

Flurry 前端验证层（Proposal 0012）已在 `FnVerificationSummary` 中冻结了每个函数/调用点的完整 **HO-DOSL** 代数事实：`ViewTerm`（`Empty`/`Union`/`Cell`/`RefCell`/`Reach`/`Abstract`/`CallView`/`Root`）、`sub_view(a, b)`、`separated(a, b)`、`CapFact(v, ReadOnly | Writable | Align(N))` 以及 `outcomes`。利用这些编译期已证明的零别名事实，在 `IirUnit -> FlowIR` 构造阶段执行 **State Partitioning**：

```text
Algorithm HoDoslStatePartition(region_ops, view_solver, fn_summary):
  -- 步骤 1: 按纯度与只读性剔除零状态节点
  --   * P0 纯计算: 0 状态边
  --   * 读取 Root(.constant) 或 CapFact(v, ReadOnly) 且区域内无对该视图的 write/kill:
  --     提升为纯读节点（仅挂一次不可变初始化依赖，脱离可变状态链！）
  stateful_ops <- { op in region_ops | op 含可变读写 / kill / effect / system / trap }

  -- 步骤 2: 构建最小别名冲突图 G_conflict = (V_views, E_conflict)
  --   将每个 stateful_op 映射到其操作的 HO-DOSL ViewTerm 集合与效应类别：
  --     - 内存类: (ViewTerm, is_write)
  --     - 代数效应类: EffectTag (互异效应标签天然分离，除非 handler 共享捕获视图)
  --     - 外部 I/O 类: .system() (独占 S_sys 链)
  --     - 陷阱/中止类: S_trap (checked overflow / explicit abort / bounds check)
  --   对任意两个内存视图 u, v：
  --     仅当 (至少一个含写/kill) AND NOT view_solver.proves_separated(u, v) 时连一条无向冲突边 (u, v)
  --   注意严格遵守 Proposal 0012 default-deny: 未知来源视图绝不判分离，保守连边！

  -- 步骤 3: 冲突图连通分量切分 -> 独立 StateDomainId
  components <- connected_components(G_conflict)
  -- 每个连通分量分配独立状态域 S_1, S_2, ..., S_k（上限受限于 StateDomainCap，默认 16，超额合并冷分量）
  -- 独立局部栈槽（Cell(local_i) 且未取址逃逸）直接各自独享一条单槽状态链（随后进一步 SSA 提升为纯值边！）

  -- 步骤 4: 局部线性穿线 + Barrier 最小化
  --   对每条状态域 S_c 独立穿线：
  --     * 连续纯读节点对 S_c 经 StateSplit 并行扇出，至下一写节点前 StateJoin
  --     * 对含不透明调用（outcomes 覆盖多个域 S_c1, S_c2）仅在调用点做局部多域同步，
  --       不污染未出现在其 outcomes 内的其他独立域 S_c3！
```

### 4.3 数学收益：Statewalk Width 的指数级压缩

设一个热点循环体有 $m$ 个内存/效应操作，原本串在 1 条全局链上：
- 未切分时，任意位于链首部的读取结果若在链尾部被使用，它必须**跨越全部 $m$ 个状态步**保持在 Statewalk 的活跃数据流前沿中，导致 `statewalk width` 随无关写操作线性膨胀至 $w_{\text{global}} = O(m)$，而 Statewalk DP 复杂度对宽度呈指数敏感（$O(\text{poly}(|E|) \cdot c^{w})$）；
- 经 HO-DOSL 切分为 $k$ 条**相互分离（`separated`）的线性状态链** $S_1, \dots, S_k$ 后（例如在 `json_kit_neo` 中：只读输入字节流 `src` 脱离状态链成为零状态纯读，输出 AST/缓冲 `out_buf` 占 $S_1$，局部状态/栈槽提升为纯值流，错误路径走值流 `!E`）：
  1. 互不冲突的状态链在区域内**完全解耦**，每条状态链可独立执行状态遍历，有效宽度降为 $w_{\text{eff}} = \max_{c \in [1..k]} w(S_c) \ll w_{\text{global}}$（在典型热循环中常降至 $w_{\text{eff}} \in \{1, 2, 3\}$）；
  2. 只读 `.constant` / `CapFact(.ReadOnly)` 读取完全退化为纯 E-Graph 节点，可无约束参与 CSE、向量化与 SIMD 合成，零状态宽度开销！

---

## 5. E-Graph 融合栈：ægraph、egglog + Slotted、Statewalk DP 与 SMT `ProofCert`

依据 Proposal 0013，E-Graph **不是**第二套中端 IR，而是直接内嵌在 `FlowIR` 区域上的双档等价饱和视图（零跨 IR 序列化开销）。

### 5.1 常规 / `-O1` 档：无环仅追加 `ægraph`（Fallin, EGRAPHS @ PLDI '23）

传统 E-Graph（如 `egg`）为维护同余闭包需要全局可破坏的 union-find、`rebuild()` 迭代和循环 E-Class 检测，在延迟敏感的常规编译档中开销过高。Cranelift 的 **ægraph（Acyclic E-Graph）** 用三条极简不变量换取近似线性编译时间：

#### 核心数据结构与无环证明
1. **节点仅追加（Append-Only）与 `Union` 链表**：
   - 每个纯值节点在 `FlowIR` 中拥有单调递增的 ID（`NodeId`）；
   - 当一条定向重写规则为已有纯节点 $v_1$ 发现等价表达式 $v_2$ 时，**不修改**任何旧节点或旧边，也不做破坏性 union-find，而是追加一个轻量 **`Union(first: v_1, second: v_2)`** 节点（即 Cranelift 的 `ValueDef::Union`）作为当前作用域里该值的新代表；
   - 若同一个值连续命中多条规则，形成单向有向无环二元树/链：`Union(v_1, Union(v_2, v_3))`。
2. **零环不变量（Zero-Cycle by Construction）**：
   - **定理**：设每条重写规则只允许引用编号严格小于当前待重写节点（或刚新创建且其子节点严格小于当前待创建 `Union`）的节点，且 `Union(a, b)` 的编号满足 $\text{id}(a) < \text{id}(\text{Union})$ 且 $\text{id}(b) < \text{id}(\text{Union})$；则整个 ægraph 必然是**严格无环 DAG**！
   - **推论**：完全不需要 `rebuild()` 不动点循环，完全不需要提取期环检测，每个节点从左到右单遍遍历即可确定最优代价！

#### 单遍重写 + `ScopedHashMap` 作用域 Elaborator 算法

```text
Algorithm AegraphOptimizeRegion(R, rules, cost_model):
  -- 阶段 1: 单遍正序构造与定向重写（边扫描边做 GVN + 规则重写）
  scoped_gvn <- ScopedHashMap<(Op, OperandIds), FlowNodeId>.new()
  best_cost  <- IndexVec<FlowNodeId, u32>
  best_node  <- IndexVec<FlowNodeId, FlowNodeId>

  -- 沿区域树（Gamma/Theta/Nesting Tree）前序遍历：进入子区域 push_scope，离开 pop_scope
  for each node v in R.topo_order:
    if not is_pure_aegraph_eligible(v):
      -- 有副作用/状态节点作为“不透明锚点”，仅对其纯操作数替换为已提取/重写值
      continue
    -- (1) 先做 Scoped GVN 去重：若同作用域已存在完全相同的纯节点，直接复用
    if scoped_gvn.get(canonical_key(v)) is existing?:
      alias(v -> existing)
      continue
    scoped_gvn.insert(canonical_key(v), v)
    -- (2) 应用定向急切规则（受 max_rewrites_per_node = K_cap 限制，如 K_cap = 4）
    --     规则只朝更规范/更低代价方向发火，绝不引入双向对称循环规则！
    cur <- v
    for each rhs in apply_directed_rules(v, rules, limit = K_cap):
      -- 对 rhs 子树递归查 scoped_gvn（如子式已存在，共享节点）
      cur <- append_union_node(cur, rhs)
    -- (3) O(1) 无环底向上最优选择（因严格无环，子节点 best_cost 均已算完！）
    best_node[cur], best_cost[cur] <- pick_min_cost_in_union_tree(cur, best_cost)

  -- 阶段 2: 单遍作用域 Elaborator（将选定 DAG 精确物化回线性/结构化指令序列）
  elaborated <- ScopedHashMap<FlowNodeId, FlowNodeId>.new()
  -- 从区域根（区域结果与状态锚点操作数）按需求反向收集，再按作用域前序物化：
  Function elaborate(v, current_scope):
    if elaborated.get(v) is done?: return done
    chosen <- best_node[v]
    -- Rematerialization (remat) 决策：
    --   若 chosen 仅由廉价常量/位掩码/单条 ALU 构成（cost <= REMAT_THRESHOLD）
    --   且在其定义作用域外被引用，直接在当前作用域复制一份以缩短活跃区间、降低寄存器压力！
    for each arg in chosen.inputs:
      arg' <- elaborate(arg, current_scope)
    emitted <- emit_in_scope(chosen.with_inputs(arg'), current_scope)
    if not is_cheap_remat(chosen):
      elaborated.insert(v, emitted)
    return emitted
```

- **时间与空间界**：设区域节点数为 $N$、单节点规则上限为 $K_{\text{cap}}$（常量，如 4–8），则单遍重写与单遍 Elaborator 的时间复杂度严格为 **$O(N \cdot K_{\text{cap}})$**，追加节点数上限 $\le (K_{\text{cap}} + 1) \cdot N$，无任何尾延迟尖峰。

---

### 5.2 `max-opt` 档：`egglog`（PLDI '23）+ Slotted E-Graphs（PLDI '25）

当函数/区域启用 `^attrs.pipeline.profile(.max_opt)` 或挂载后验规则包（如 `utf8_opt_x86`、`json_kit_neo_opt`）时，在单区域/热子图上启用**有界 `egglog` + Slotted E-Graphs**。

#### A. `egglog` 核心机制（Zhang et al., PLDI '23, `arXiv:2304.04332`）

`egglog` 用单一的**函数表（Function Tables）**模型统一了 Datalog 关系推理与 E-Graph 等价饱和：

1. **函数表数据模型**：
   - 构造器（如 `(add a b) -> id`）与静态分析事实（如 `(known_bits id) -> BitMask`、`(interval id) -> Range`、`(pattern_tags id) -> TagBitset`、`(separated a b) -> Unit`）全部表示为**偏函数表** $f: (k_1, \dots, k_a) \rightharpoonup v$；
   - 所有等价类 ID 列受 Union-Find 管理，值列（格分析）关联一个满足幂等、交换、结合律的 **`:merge` 格合并算子** $\sqcup$（如已知位掩码的交集、值域区间的交集、纯度等级的下界）。
2. **半朴素增量求值（Semi-Naive Evaluation）**：
   - 每张函数表维护按时间戳分段的增量索引（`all_rows` 与上一轮新增/修改的 `delta_rows`）；
   - 对于含 $m$ 个原子查询条件 $P_1 \land \dots \land P_m$ 的规则，第 $t$ 轮将其拆分为 $m$ 个增量连接查询，第 $i$ 个查询强制 $P_i$ 从 `delta_rows` 出发，避免重复匹配历史已知事实；
   - 采用**最坏情况最优连接（Worst-Case Optimal Join / Generic Join）**执行关系 E-Matching，避免传统树模式 E-Matching 在多变量共享（如 `(mul x y)` 与 `(add x z)` 同约束）时的笛卡尔积爆炸。
3. **函数依赖修复（`rebuild()` 不动点）**：
   ```text
   Procedure EgglogRebuild(db):
     while union_find.has_pending() or any_table_dirty(db):
       for each table T in db:
         -- 对受 union 影响的键行重规范化: key' = canonicalize(key)
         -- 若 key' 与已有行 (key', v_old) 冲突：
         --   * 若 T 的 codomain 是 EClassId: union(v_old, v_new)（触发同余传播！）
         --   * 若 T 的 codomain 是 Lattice 值: v_merged = T.merge(v_old, v_new)
         --     若 v_merged != v_old，标记该行进入下一轮 delta_rows
   ```
   **Flurry 协同**：`BitVec<N>` 已知位/范围分析、`pattern enum` 256 态完备分类掩码、HO-DOSL `separated` 闭包与代数重写在同一不动点内同步演进，彻底打破“先做范围分析还是先做代数化简”的 phase-ordering 僵局！

#### B. Slotted E-Graphs 核心机制（Schneider et al., PLDI '25, DOI `10.1145/3729326`）

RVSDG 包含带区域参数的 $\gamma$/$\theta$/$\lambda$/`Handle` 绑定器；若用普通具名变量或 de Bruijn 索引塞进 E-Graph，$\alpha$-等价项与跨区域公共子表达式会导致指数级拷贝爆炸。Slotted E-Graphs 将绑定变量升格为 E-Graph 一等原语：

1. **槽位化 E-Class 与 `AppliedId`**：
   - 每个 E-Class $c$ 不再表示闭项集合，而是由一组有序**槽位（Slots）** $\text{slots}(c) = \{s_0, \dots, s_{k-1}\}$ 参数化（表示该等价类中项的自由变量）；
   - E-Node 对子 E-Class 的引用不再是裸 `EClassId`，而是 **`AppliedId = (c, m)`**，其中 `m: SlotMap` 是从 $c$ 的槽位集合 $\text{slots}(c)$ 到父节点局部槽位集合的**双射/偏映射**（将父上下文的自由变量或绑定器新引入的绑定变量接入子 E-Class 的参数槽）；
   - 绑定节点（如 $\lambda\ s.\; body$ 或 $\theta$ 参数绑定）显式声明哪些槽位在其内部被绑定（`bound_slots`），这些槽位不出现在父 E-Class 的公开自由槽位集合中。
2. **规范形归一化（Left-to-Right Canonicalization）**：
   - 将 E-Node 插入哈希表（hashcons）前，对节点中出现的所有自由槽位按首次从左到右出现次序重命名为规范槽位 `($0, $1, ...)`，绑定槽位重命名为固定绑定序号 `(#0, #1, ...)`；
   - **直接效果**：任何仅相差变量命名的 $\alpha$-等价项（如 $\lambda x.\, x + 1$ 与 $\lambda y.\, y + 1$）在插入瞬间自动命中**完全相同的 E-Class 与 E-Node**，零重复存储！
3. **冗余槽位消除（Redundant Slot Pruning）**：
   - 若重写规则建立等价 $c_1(s_0, s_1) \equiv c_2(s_0)$（例如 $x \cdot 0 = 0$ 或未使用的循环参数），槽位 $s_1$ 对结果不再有语义影响，成为**冗余槽位**；
   - 合并 $c_1$ 与 $c_2$ 时，合并后等价类的公开槽位取**交集** $\text{slots}(c) = \text{slots}(c_1) \cap \text{slots}(c_2)$，将落入差集的冗余槽位收缩掉，并更新指向该类的所有父 `AppliedId` 映射（在 `rebuild()` 期间通过逆向父索引传播）。
4. **对称置换群（Symmetry Permutation Groups）**：
   - 当某 E-Class 满足槽位置换对称（例如交换律合并 $c(s_0, s_1) \equiv c(s_1, s_0)$），传统方式会复制节点；Slotted E-Graphs 为每个 E-Class 维护其公开槽位上的**置换群 $\text{Sym}(c) \le S_{|\text{slots}(c)|}$**（存储群生成元集合，结合 Schreier-Sims 或小 $k \le 8$ 直接闭包）；
   - 对任意 `AppliedId (c, m)` 做同余规范化时，在群轨道 $\{ m \circ \pi \mid \pi \in \text{Sym}(c) \}$ 中选取字典序最小的映射 $m^*$ 作为唯一规范代表，实现**模重命名同余闭包（Congruence Modulo Renaming）**！
5. **无捕获替换（Capture-Avoiding Substitution）**：
   - 触发 $\beta$-归约或循环展开重写时，直接通过组合槽位映射 `m_outer ∘ m_inner` 完成重命名；因为绑定槽位（`#i`）与自由槽位（`$j`）在 `AppliedId` 层面严格隔离，替换天然免疫变量捕获，无需扫描重命名整棵子树。
6. **有界饱和与不可退还燃料**：
   - 硬限制四元组：`(max_iters, max_enodes, max_matches_per_rule, max_slots_per_class = 8)`；
   - 超过 `max_slots_per_class` 的极端宽区域节点不展开槽位对称群（退化为位置固定节点）；
   - 每次规则匹配消耗 `effect spend_fuel` 不可退还燃料，超限立即冻结当前 E-Graph 进入提取（因饱和过程每一步都保持等价，提前停机仍 100% 语义正确！）。

---

### 5.3 有副作用 E-Graph 提取：Statewalk DP（Flatt et al., OOPSLA '26）

#### A. 为什么纯 E-Graph 提取在有副作用程序上会静默出错

在纯 E-Graph 中，提取等价于选一棵最小代价无环 DAG（每个被选 E-Class 挑 1 个 E-Node）。但在包含 RVSDG 线性状态边（写内存、I/O、效应）的有副作用 E-Graph 中，简单最小代价提取会产生三类**非法状态交错（Invalid State Interleavings）**：

1. **状态分叉 / 线性令牌克隆（State Forking / Duplication）**：
   - 同一线性状态 E-Class $S_1$ 若同时被两个被选中的可变操作（如 `Store(a, 1, S_1)` 和 `Store(b, 2, S_1)`）作为状态输入，则在物理单态内存机器上无法同时把同一旧内存态复制两份执行两条不同写时间线！合法提取要求每个线性状态域在任意区域内形成**唯一单线序列（Single State Walk）**（仅允许纯读在同一状态步上并联）。
2. **状态-数据混合环（State-Data Cycle）**：
   - 设提取方案选择先执行 $e_2$ 再执行 $e_1$（按所选状态边顺序 $e_2 \prec_{\text{state}} e_1$），但 $e_2$ 的某个纯数据操作数却直接或间接依赖 $e_1$ 读取的旧状态值（$e_1 \prec_{\text{data}} e_2$），导致提取出的 RVSDG 区域出现不可调度的依赖环！
3. **效应丢失或越序（Dropped / Reordered Effects）**：
   - 必须从区域入口状态 $S_{\text{entry}}$ 完整走到区域出口状态 $S_{\text{exit}}$，且所有中间副作用对后续依赖者的可见性必须满足等价语义（不能把本应依赖写后状态 $S_2$ 的读取错误连接到写前状态 $S_1$）。

Flatt et al. (OOPSLA '26, `arXiv:2609.31887`) 证明：即使在无代价最优性要求下，**判定一个有副作用 E-Graph 是否存在任意合法（effect-safe）提取本身也是 NP-complete 问题**；过去只能诉诸外部 ILP 求解器（占去绝大部分编译耗时）。

#### B. Statewalk、Statewalk Width 与精确 DP 递推公式

**核心思想**：把“寻找合法无环提取”重构为沿着区域内线性状态边从 $S_{\text{entry}}$ 走到 $S_{\text{exit}}$ 的**状态漫步（Statewalk）动态规划**：

1. **状态图与 Statewalk 定义**：
   - 将区域内 E-Class 划分为**纯值类** $\mathcal{C}_{\text{pure}}$ 与**状态承载类** $\mathcal{C}_{\text{state}}$（带状态结果的操作节点，如 `Store`、`Call`、带状态的 `Gamma`/`Theta`）；
   - 一条 **Statewalk** $W = \langle s_0 \xrightarrow{n_1} s_1 \xrightarrow{n_2} \dots \xrightarrow{n_L} s_L \rangle$ 是从区域入口状态类 $s_0 = S_{\text{entry}}$ 到区域出口状态类 $s_L = S_{\text{exit}}$ 的一条状态转移路径，其中每步 $n_t$ 是一个被选中的状态转换 E-Node（以 $s_{t-1}$ 为前驱状态输入，产出 $s_t$）。
2. **可提取集合（Extractable Frontier）与 Statewalk Width**：
   - 在走完前缀 $s_0 \to \dots \to s_t$ 后，哪些依赖状态的纯值（例如在 $s_j$ ($j \le t$) 时刻执行的 `Load(p, s_j)`）已经在当前时刻变为**可用/已物化（extractable）**？
   - 令 $\mathcal{F}(s_t)$ 表示在状态步 $s_t$ 处，跨该状态切面仍然被后续状态步（或区域出口值）所需求的**数据依赖前沿（Dataflow Frontier over Effects）**的可能子集族；
   - **Statewalk Width（$w_{\text{sw}}$）** 刻画任意状态节点 $s$ 处数据流与副作用交互的复杂度——即该状态点上需要区分的有效可提取集合（extractable sets）数量的上界参数（直觉上受限于跨越同一状态点的活跃“跨状态读取/效应值依赖”个数）。
3. **Statewalk DP 精确状态转移（适配 Flurry 多链 HO-DOSL RVSDG 的具体落地递推）**：
   > *注：Flatt et al. (OOPSLA '26, `arXiv:2609.31887`) 在 `eggcc` 中证明了效应安全提取的 NP-completeness、提出 `statewalk width` 参数与免 ILP 的 Statewalk DP（较 ILP 提速约 ~520×）。以下为结合论文思想针对 Flurry `FlowIR` 显式线性状态边与多域切分的完整可实现 DP 递推公式：*
   - **预处理纯子图**：所有完全不依赖任何状态 E-Class 的纯 E-Class（P0 封闭子图）首先用 $O(|E|\log|V|)$ 经典无副作用提取（或 Bellman-Ford/Dijkstra 风格 DAG 最优提取）一次算完最优代价 $\text{PureCost}[c]$，从 Statewalk 状态空间中彻底剔除！
   - **DP 状态定义**：
     $$\text{DP}[s, \Phi] = \min \text{代价，使系统从 } S_{\text{entry}} \text{ 合法走到状态类 } s \text{，且跨切面活跃的状态派生值集合满足前沿 } \Phi$$
   - **初始状态**：$\text{DP}[S_{\text{entry}}, \Phi_0] = 0$，其中 $\Phi_0$ 仅包含在 $S_{\text{entry}}$ 处可立即读取且后续需求的初始纯读闭包（及其纯代价和）。
   - **状态转移（步进 $s \xrightarrow{n} s'$）**：
     对状态类 $s'$ 中每个以前驱状态 $s$ 为输入的候选效应 E-Node $n$：
     1. **合法性检查（防状态-数据环）**：$n$ 的所有非状态操作数 $u_1, \dots, u_r$ 必须要么属于纯子图，要么完全可由当前前沿 $\Phi$（即在 $s$ 及之前已合法提取的状态值）组合求值！若任一操作数必须依赖未来状态 $s''$（尚未走过），该转移直接剪枝（**100% 杜绝状态-数据环与非法状态交错**）；
     2. **计算步进代价**：$\Delta \text{cost} = \text{op\_cost}(n) + \text{eval\_pure\_closure\_cost}(\text{args}(n), \Phi)$（计入本步新拉入的纯节点及共享折扣）；
     3. **更新前沿 $\Phi'$**：在 $\Phi$ 中保留后续仍需跨过 $s'$ 存活的旧值，加入在 $s'$ 处新变为可读取且被未来消费的值（按活跃需求掩码投影掉不再被任何后继引用的死前沿，防止 $\Phi$ 无界增长！）；
     4. **松弛更新**：
        $$\text{DP}[s', \Phi'] \leftarrow \min\big(\text{DP}[s', \Phi'],\; \text{DP}[s, \Phi] + \Delta \text{cost}\big)$$
   - **终点选择**：扫描所有满足“区域全部非状态出口值均可由前沿 $\Phi$ 覆盖”的终态 $\text{DP}[S_{\text{exit}}, \Phi]$，取最小代价并回溯父指针还原唯一的无环、线性状态合法 RVSDG 区域！

#### C. 复杂度与 HO-DOSL 独立分解定理

- **单状态链复杂度**：若状态图有 $|S|$ 个状态类、$|T|$ 条状态转移、有效 `statewalk width` 为 $w_{\text{sw}}$（即每状态类处需枚举的前沿状态数上限 $W \le 2^{w_{\text{sw}}}$），则 Statewalk DP 时间复杂度为 $O(|T| \cdot W \cdot \text{poly}(\text{arity}))$，空间复杂度为 $O(|S| \cdot W)$，关于 $w_{\text{sw}}$ **固定参数可解（FPT）**。在 `eggcc` 基准上比 ILP 提取快数百倍（约 ~520×）。
- **HO-DOSL 多状态链乘积分解**：经第 4 节切分为 $k$ 条相互分离的状态链 $S^{(1)}, \dots, S^{(k)}$ 后，若无跨链效应耦合，则全局提取分解为 $k$ 个独立的 Statewalk DP：
  $$\text{Total States} = \sum_{c=1}^{k} |S^{(c)}| \cdot 2^{w_{\text{sw}}(S^{(c)})} \ll |S_{\text{global}}| \cdot 2^{\sum_c w_{\text{sw}}(S^{(c)})}$$
  指数从求和变成独立相加！当存在局部多链屏障（如同时写 $S^{(1)}, S^{(2)}$ 的调用）时，仅在屏障节点处做一次同步交汇，其余区间全线独立。
- **工程兜底阈值**：当实测某区域前沿状态数超过硬预算 $W_{\text{cap}}$（默认 $W_{\text{cap}} = 4096$）或 `statewalk width > 12` 时，Statewalk DP 立即切换至**基于原始 RVSDG 状态序的保序贪心提取（Order-Preserving Greedy Fallback）**——仍 100% 保证合法无环，绝不超时或 OOM！

---

### 5.4 SMT `ProofCert` 与第三方规则有界精化验真（Proposals 0001 / 0007 / 0008）

第三方后验规则包中的每条重写规则 `lhs => rhs if P` 在准入 `luna_egraph` 规则池前，必须满足精确精化语义契约：
$$\forall \vec{x}.\; P(\vec{x}) \implies \text{defined}(\text{rhs}, \vec{x}) \land \big(\text{rhs}(\vec{x}) = \text{lhs}(\vec{x})\big) \land \big(\text{effects}(\text{rhs}, \vec{x}) \equiv \text{effects}(\text{lhs}, \vec{x})\big)$$

1. **为什么 Flurry 验真远简于 LLVM/Alive2**：`FlowIR` 零 `undef`、零 `poison`，`BitVec<N>` 直接 1-to-1 映射为 SMT-LIB `(_ BitVec N)`，完备 `pattern enum` 编码域直接映射为精确成员位图谓词，无需建模脆弱的未定义行为传染。
2. **三层执行信任模型**（对齐 Proposal 0002 & 0013）：
   - **Tier 0**：纯声明式 `comptime` 重写规则 + 必须附带编译器核校验通过的 **`ProofCert`**（记录 `(rule_digest, smt_query_hash, prover_id, verdict: Verified, bitwidth_bounds)`，按内容哈希持久化缓存）；
   - **Tier 1（默认插件）**：通过 `target_wasm` 编译的 Wasm32 规则生成器（零 WASI I/O，燃料/内存硬限额），其动态提出的候选规则同样须经内核检查器或缓存 `ProofCert` 核验；
   - **Tier 2**：工程显式白名单授权的外部受信任求解器进程（如离线 `z3`/`bitwuzla`）执行有界验证与 CEGIS 搜索。
3. **Reference Lowering 铁律**：若求解器返回 `Unknown` / 超时，或规则包被禁用，该区域严格保留原始合法 `FlowIR` 基准路径，绝不放行未过证重写。

---

## 6. Exo 2：用户态安全调度与 Cursor 转发代数（Ikarashi et al., ASPLOS '25）

### 6.1 三大核心支柱（极小 TCB 设计）

Exo 2 (`arXiv:2411.07211`) 摒弃将调度策略硬编码进编译器内核（或另造脆弱 Transform Dialect）的做法，向用户态调度库仅暴露极小可信计算基（TCB）的三类原语，统一封装在 **`Cursor`** 抽象之上：

1. **Inspection（只读结构与性质查询）**：沿 IR 导航（`.parent()`, `.prev()`, `.next()`, `.body()`, `.branch(i)`, `.before()`, `.after()`）并查询节点属性（循环步长、纯度等级、HO-DOSL 视图、操作码类别）；纯只读，绝不破坏语义。
2. **Actions（原子语义等价变换原语）**：例如 `split_loop`、`fuse_loops`、`reorder_stmts`、`tile_loop`、`unroll_loop`、`hoist_stmt`、`sink_stmt`、`replace_with_axiom`、`stage_buffer`。每个原语内部执行两件事：**① 语义等价前置检查**；**② 原子 IR 编辑序列 + Cursor 转发函数生成**。
3. **References（稳定 Cursor 句柄与转发）**：Cursor 指向程序中的特定逻辑位置，并在连续调度变换中自动“跟随”目标移动。

### 6.2 Cursor 表示、原子编辑分解与转发代数（Forwarding Algebra）

#### A. Cursor 种类（适配 `FlowIR` RVSDG + 区域序列）
- **`NodeCursor`**：指向具体 `FlowNodeId`（如一条 `Simple` 指令、一个 `Theta` 循环或 `Gamma` 分支）；
- **`RegionCursor`**：指向一个完整 `FlowRegionId`（如循环体或分支体）；
- **`GapCursor`**：指向调度后区域序列中两条节点之间的“插入缝隙”（`before(node)` / `after(node)` / `region_start(R)` / `region_end(R)`），用于精确指定新语句或分阶段缓冲区的插入点；
- **`SliceCursor`**：指向同一区域内连续一段节点区间 `[start_node ..= end_node]`（用于循环融合、提取子区域或向量化打包）。

#### B. 六种原子编辑及其精确 Cursor 转发规则

所有复合调度原语在内核中都归约为以下 6 种原子编辑 $e_k$ 的有序序列 $[e_1, \dots, e_m]$。每个原子编辑带有一个全函数 $f_{e_k}: \text{Cursor} \to \text{Cursor} \cup \{\bot\}$（$\bot$ 表示失效，抛出 `CursorErr.Invalidated`）：

| 原子编辑 | 对 IR 结构的修改 | 对现有 Cursor $c$ 的精确转发规则 $f_e(c)$ |
|---|---|---|
| **`Insert(gap_g, new_nodes)`** | 在缝隙 $g$ 处插入新节点列 | 已有节点 Cursor 不变；若 $c$ 恰等于缝隙 $g$，按插入锚定策略转发到 `before(new_nodes[0])` 或 `after(new_nodes[last])`（显式声明，消除二义性） |
| **`Delete(target_slice)`** | 删除节点区间 $S$ | 若 $c$ 指向 $S$ 内部任意节点/子区域 $\implies \bot$（失效！）；若 $c$ 为与 $S$ 相邻的缝隙，合并指向剩余相邻边界；其余 Cursor 不变 |
| **`Replace(old_node, new_node)`** | 以等价新节点替换旧节点 | 若 $c$ 指向 `old_node` $\implies$ 转发至 `new_node`；若 $c$ 指向 `old_node` 内部已被销毁的子结构 $\implies \bot$；外部 Cursor 不变 |
| **`Move(src_slice, dst_gap)`** | 将区间 $S$ 移至目标缝隙 | 若 $c$ 指向 $S$ 内部任意节点/子区域 $\implies$ 随 $S$ 一同平移至目标区域中的对应位置（句柄逻辑身份保持！）；若 $c$ 为 $S$ 内部缝隙亦平移；源处邻接缝隙合并 |
| **`Wrap(target_slice, new_region_node)`** | 用新结构节点（如外层分块 $\theta$ 或守卫 $\gamma$）包裹区间 $S$ | 指向 $S$ 内部节点的 Cursor 保持指向该节点（仅其父链深度 +1）；指向整个 $S$ 的 `SliceCursor` 可按原语契约转发至内层体或外层包裹节点 |
| **`Unwrap(region_node)`** | 拆除单迭代循环或恒真 $\gamma$，提升其主体至外层 | 指向 `region_node` 本身的 Cursor $\implies \bot$（或转发至展开后的 `SliceCursor`）；指向其内部子节点的 Cursor 保持有效（父链深度 -1） |

**复合转发定理**：若复合调度操作 $T$ 依次执行原子编辑 $e_1, \dots, e_m$ 将程序版本从 $v$ 推进到 $v'$，则对任意旧版本 Cursor $c$ 的转发为精确函数复合：
$$\text{forward}_{v \to v'}(c) = (f_{e_m} \circ \dots \circ f_{e_2} \circ f_{e_1})(c)$$
只要链上任一步产出 $\bot$，结果即为 $\bot$，后续对该 Cursor 的任何操作立即返回 `error CursorErr.Invalidated`（绝不发生野指针或静默误改错误节点！）。

### 6.3 基于 HO-DOSL 与纯度的前置条件与效应等价守卫

Exo 2 原始内核通过符号范围分析与 `Read`/`Write`/`Reduce` 效应代数判定两条语句 $S_1, S_2$ 是否可交换（`commutes(S1, S2)`）。在 Flurry `FlowIR` 中，这套守卫**直接复用 HO-DOSL + RVSDG 细粒度状态链**，极大幅度缩小 TCB：

1. **重排守卫 `can_reorder(n1, n2)`**：
   - `n1` 与 `n2` 之间无直接/传递 Value Edge 依赖；
   - `n1` 与 `n2` 不共享任何可写状态链（即对所有关联内存视图满足 HO-DOSL `separated(view(n1), view(n2))` 或二者均为只读），且不涉及同一代数效应或 `.system()` 顺序约束；
   - 二者不可互相越过可能 trap 的边界（若 `n1` 为 P1+ 可能 trap/abort，不可把有可观测效应的 `n2` 提到 `n1` 之前）。
2. **循环分块/融合/向量化守卫**：
   - `split_loop(theta, factor)`：校验迭代次数/边界表达式为循环不变且无溢出（利用 `egglog` 值域或 `BitVec` 契约），自动生成主向量化 $\theta$ 与标量尾处理 $\theta$；
   - `fuse_loops(theta1, theta2)`：校验两循环迭代域等价，且不存在由 `theta1` 后置迭代流向 `theta2` 前置迭代的反向状态依赖（无负距离循环携带依赖）；
   - `vectorize_loop(theta, width)`：校验循环体内各迭代间满足 `separated`（无跨迭代写-写/读-写别名），纯度满足向量掩码安全要求（无未守卫 trap）。
3. **可组合回退调度（Composable Fallback）**：
   - 用户调度库无需修改编译器，利用 Flurry 原生 `!ScheduleErr` 错误传播与 `FlowTx`（`impl Linear`）事务即可写出声明式试探调度：
   ```flurry
   -- 尝试 32B AVX2 块扫描调度；前置条件不满足或 Cursor 失效时自动 O(1) 回滚并走 16B SSE2 备选
   pub fn try_simd_scan_schedule(flow: *FlowUnit<>, loop_cur: FlowCursor) -> !FlowErr FlowCursor {
       let tx = flow.begin_tx();
       let res = apply_avx2_scan_tile(flow, loop_cur)! {
           FlowErr.PreconditionFailed or FlowErr.CursorInvalidated => {
               flow.rollback_tx(tx);
               return apply_sse2_scan_tile(flow, loop_cur);
           },
           _ as e => {
               flow.rollback_tx(tx);
               return error e;
           },
       };
       flow.commit_tx(tx);
       res
   }
   ```

---

## 7. 全机制 Flurry DOD 映射、复杂度界与 S-Expression `Display` 契约

本节严格遵循 `flurry-dod-programming` 与 `AGENTS.md` §5 规范，将上述 6 篇机制论文收口为一套零指针树、全 `discrete_tag` 零开销 Niche、热冷双 `SoaVec` + `ExtraSlice` 的 `luna_flow_ir` / `luna_egraph` DOD 物理布局。

### 7.1 零开销 `discrete_tag` 句柄与幻影域隔离

```flurry
use luna_base.{DeclId, Digest128, ExtraSlice, ItemRelSpan, SymId}
use luna_pool.{EffectRowId, ErrorRowId, TermId, TypeId}
use soa_kit.{SoaRecord, SoaVec}
use std.mem.{AllocErr, Allocator, DecideAllocErr, DefaultAllocator, deliver_alloc}
use std.prelude.*;

-- 共享底层 32-bit 密集句柄，内建 .invalid = 0xFFFF_FFFF 哨兵（Type.size_of(FlowNodeId) == 4usize）
^attrs.layout.base_type(u32)
^attrs.layout.width(32)
^attrs.layout.discrete_tag
enum FlowDenseU32 {
    invalid: 0xFFFF_FFFF,
    at: 0..0xFFFF_FFFF,
}

pub struct FlowNodeTag {}
pub struct FlowRegionTag {}
pub struct FlowPortTag {}
pub struct EClassTag {}
pub struct ENodeTag {}

pub struct FlowId where Tag {
    raw: FlowDenseU32,
}

pub typealias FlowNodeId = FlowId<FlowNodeTag>;
pub typealias FlowRegionId = FlowId<FlowRegionTag>;
pub typealias FlowPortId = FlowId<FlowPortTag>;
pub typealias EClassId = FlowId<EClassTag>;
pub typealias ENodeId = FlowId<ENodeTag>;

-- HO-DOSL 状态域 ID：0..15 覆盖常规独立状态链，16..253 预留扩展，254 = pure(无状态)，255 留作 ?StateDomainId niche（1B！）
^attrs.layout.base_type(u8)
^attrs.layout.width(8)
^attrs.layout.discrete_tag
pub enum StateDomainId {
    domain: (0..254) as idx,
    pure_none = 254,
}

-- 节点大类操作码（1B，高半区留 niche）
^attrs.layout.base_type(u8)
^attrs.layout.width(8)
^attrs.layout.discrete_tag
pub enum FlowNodeKind {
    simple = 0,
    gamma = 1,
    theta = 2,
    lambda = 3,
    phi = 4,
    delta = 5,
    handle = 6,
    state_split = 7,
    state_join = 8,
    ae_union = 9,     -- 内嵌 ægraph 仅追加 Union 节点，零独立 IR！
    dialect_op = 10,  -- MimIR 风格强类型第三方 Axiom 节点
}

-- 紧凑节点标志位（1B packed.bit，Eq 走整字 'bitvec.as(u8) 比较）
^attrs.packed.bit
pub struct FlowNodeFlags {
    pub purity: u3,          -- 0..=5 对应 P0..P5
    pub is_stateful: bool,
    pub may_trap: bool,
    pub speculatable: bool,
    pub dead_mark: bool,
    pub _reserved: u1,
}
```

### 7.2 `FlowUnit`（RVSDG + Nesting Tree + 内嵌 ægraph + Cursor 日志）热冷分离 SoA 布局

```flurry
-- 热行：SoaVec 列步长和 1B kind + 1B flags + 2B op_or_dialect + 4B owner_region + 4B out_ty + 8B data = 20B/行
-- （AoS 行结构体因 data: u64 对齐填充为 24B；遵循 flurry-dod-programming §4 仅按列步长之和 20B 记账！）
pub struct FlowHotRow {
    pub kind: FlowNodeKind,
    pub flags: FlowNodeFlags,
    pub sub_op: u16,              -- Simple 内置操作码，或 DialectOp 表索引
    pub region: FlowRegionId,     -- 所属 RVSDG 区域（满足 I-1 严格封闭）
    pub primary_ty: TypeId,       -- 主输出类型（多输出节点附表存余下端口类型）
    pub data: u64,                -- 0/1/2 元操作数直接内联；变长存 ExtraSlice（8B）指向 extra
}
derive Clone, Copy, Eq, Debug, SoaRecord for FlowHotRow;

-- 区域头行（紧凑扁平表，支持 O(1) 定位参数/结果/子区域）
pub struct FlowRegionRow {
    pub owner: ?FlowNodeId,       -- 根区域为 null（4B niche）
    pub parent_region: ?FlowRegionId,
    pub args: ExtraSlice,         -- 区域参数 FlowPortId 连续区间
    pub results: ExtraSlice,      -- 区域结果 FlowPortId 连续区间
    pub nodes: ExtraSlice,        -- 调度/拓扑序节点切片（冷改写后按需重建）
    pub state_mask: u32,          -- 本区域触及的 HO-DOSL StateDomainId 位图（前 32 域）
}
derive Clone, Copy, Eq, Debug, SoaRecord for FlowRegionRow;

-- Nesting Tree 扁平数组（按 FlowRegionId / 可变作用域索引，零指针树）
pub struct NestingRow {
    pub parent: ?FlowRegionId,    -- Nesting Tree 父作用域（基于 fv 最深依赖）
    pub level: u16,               -- 嵌套深度（用于 O(1) earliest_scope 与 LCA）
    pub dirty: u8,                -- 增量脏标记
    pub _pad: u8,
    pub fv_slice: ExtraSlice,     -- 已排序去重的自由变量 FlowPortId 切片（存于 fv_extra）
}
derive Clone, Copy, Eq, Debug, SoaRecord for NestingRow;

-- Exo 2 Cursor（20B 纯 Copy 值句柄：4B version + 1B kind + 3B pad + 3×4B ID；若将 version/kind 打包为 4B 可进一步缩至 16B）
pub enum CursorKind {
    node,
    region,
    gap_before,
    gap_after,
    slice,
}
derive Clone, Copy, Eq, Debug for CursorKind;

pub struct FlowCursor {
    pub version: u32,             -- 创建或上次转发时的 FlowUnit.edit_version
    pub kind: CursorKind,
    pub primary: FlowNodeId,      -- 节点/缝隙锚点/切片起点
    pub secondary: ?FlowNodeId,   -- 切片终点（非 slice 时为 null）
    pub region: FlowRegionId,
}
derive Clone, Copy, Eq, Debug for FlowCursor;

-- 原子编辑转发日志项（用于 Exo 2 Forwarding 复合）
pub enum ForwardEditKind {
    insert,
    delete,
    replace,
    move_slice,
    wrap,
    unwrap,
}
derive Clone, Copy, Eq, Debug for ForwardEditKind;

pub struct ForwardEditRow {
    pub from_ver: u32,
    pub kind: ForwardEditKind,
    pub target_start: FlowNodeId,
    pub target_end: ?FlowNodeId,
    pub replacement_or_dst: ?FlowNodeId,
    pub dst_region: ?FlowRegionId,
}
derive Clone, Copy, Eq, Debug, SoaRecord for ForwardEditRow;

-- O(1) 投机回滚事务凭证（impl Linear 静态禁止遗漏 commit/rollback；绝不回滚 fuel！）
pub struct FlowTx {
    pub nodes_len: usize,
    pub regions_len: usize,
    pub ports_len: usize,
    pub extra_len: usize,
    pub forward_log_len: usize,
    pub undo_len: usize,
    pub saved_edit_version: u32,
}
impl Linear for FlowTx {}

-- 统一错误类型（严格 PascalCaseErr + PascalCase 变体）
pub enum FlowErr {
    MalformedPacket,
    RegionCycleDetected,
    StateEdgeNotLinear,
    UnknownDialectOp,
    CursorInvalidated,
    CursorOutOfBounds,
    PreconditionFailed,
    FuelExhausted,
    StatewalkWidthExceeded,
    ProofCertRejected,
}
derive Clone, Copy, Eq, Debug for FlowErr;

-- 顶层拥有型 FlowUnit（allocator 范式 + 热冷分离 + 精确 spec fn 视图，绝不实现 AsCell！）
pub struct FlowUnit
where
    .A: Type = DefaultAllocator,
    requires A :- Allocator,
    quote .allocator: lift *A = DefaultAllocator.default,
{
    hot: SoaVec<FlowHotRow, .A = A, .allocator = allocator>,
    regions: SoaVec<FlowRegionRow, .A = A, .allocator = allocator>,
    nesting: SoaVec<NestingRow, .A = A, .allocator = allocator>,
    extra: Vec<u32, .A = A, .allocator = allocator>,
    fv_extra: Vec<FlowPortId, .A = A, .allocator = allocator>,
    -- 冷区：源码 span 与 Exo 2 编辑转发日志彻底剥离出热扫描列
    spans: Vec<ItemRelSpan, .A = A, .allocator = allocator>,
    forward_log: SoaVec<ForwardEditRow, .A = A, .allocator = allocator>,
    pub edit_version: u32 = 0u32,
}

impl FlowUnit<.A = A, .allocator = alloc>
where
    A: Type,
    requires A :- Allocator,
    quote alloc: lift *A,
{
    pub spec fn hot_view(*self) -> MemoryView = self.hot.buffer();
    pub spec fn region_view(*self) -> MemoryView = self.regions.buffer();
    pub spec fn cold_span_view(*self) -> MemoryView = self.spans.buffer();
    pub spec fn forward_log_view(*self) -> MemoryView = self.forward_log.buffer();

    -- 公开分配接口严格遵循 DecideAllocErr(alloc) + deliver_alloc<alloc> 零 AllocErr 范式（AGENTS.md §5）
    pub fn new() -> !DecideAllocErr(alloc) Self = deliver_alloc<alloc>(Self.try_new());

    pub fn try_push_node(*self, row: FlowHotRow, span: ItemRelSpan) -> ![AllocErr, FlowErr] FlowNodeId {
        self.push_node_alloc(row, span)
    }
}
```

### 7.3 `luna_egraph`（`egglog` + Slotted + Statewalk DP）DOD 布局

| 子结构 | 物理 DOD 表示 | 关键内存与性能优化技巧 |
|---|---|---|
| **Slotted `AppliedId` & `SmallSlotMap`** | 紧凑值结构：`class_id: EClassId` (4B) + `arity: u8` (1B) + `inline_map: Array<u8, 8usize>` (8B 内联槽位重映射；超过 8 槽位走 `ExtraSlice` 溢出表) | 覆盖 99%+ 常见区域/绑定器（$\le 8$ 槽位），零堆分配、缓存行友好 |
| **对称群 `SymmetryGroup`** | 懒分配列：`sym_generators: Vec<ExtraSlice>`（默认空表 0B；仅当发生交换/对称合并时存入小置换生成元字节流） | 绝大多数非对称 E-Class 零内存开销；规范化轨道搜索限定 `k <= 8` |
| **`egglog` 函数表与增量索引** | 按 `(op_tag, arity)` 拆表：`keys: Vec<u32>` + `vals: Vec<u32>` + `timestamps: Vec<u32>` + 开放寻址线性探测哈希索引（支持 `delta` 时间窗切片遍历） | 零每行堆分配；半朴素求值只需扫描 `ts == cur_iter - 1` 的连续区间 |
| **Statewalk DP 暂存竞技场** | 三槽零遍历可重置竞技场（同 `ComptimeArena` 模式）：`states: Vec<SwStateRow>`、`frontier_bits: Vec<u64>`（定宽位集平铺）、`backptrs: Vec<SwParent>` | 每提取完一个 RVSDG 区域调用 `reset()` O(1) 清零游标，100% 复用容量，零 GC/零重复分配 |
| **`StableVariantPatternView`** | 4B `FlowNodeView<.unit = unit> { id: FlowNodeId }` + 一次 `Reader.valid()` 校验折为 `.invalid` | 消费方直接写类型安全 `match`，零重复边界检查，写改/回滚后强制重新观察 |
| **精确 `spec fn` 视图与 `outcomes`** | `FlowUnit` **不实现 `AsCell`**；拆出 `hot_view()` / `region_view()` / `cold_span_view()` / `forward_log_view()` | 追加冷诊断 span 或编辑日志不 `kill(self.hot_view())`，保护已有只读切片跨追加存活 |

### 7.4 全机制时间/空间复杂度与硬预算兜底矩阵

| 机制 / Pass | 理论时间复杂度 | 空间复杂度 | 生产硬预算与安全回退策略 |
|---|---|---|---|
| **RVSDG DNE / INV / 跨 CGU 内联** | $O(|V| + |E|)$（单次遍历/线性克隆） | $O(|V| + |E|)$ | 内联按 `InlineSummary` 体积与深度预算截断（默认递归深度 $\le 4$） |
| **Nesting Tree 增量维护** | 实测 $O(n \log n)$ 均摊 | $O(n + \sum |\text{fv}|)$ | 单个作用域 $|\text{fv}| > 256$ 时切换位图/外溢集合 |
| **HO-DOSL 状态链切分** | $O(|V_{\text{mem}}|^2)$ 最坏（区域内受控），常见近线性 | $O(|V_{\text{mem}}|)$ | 独立状态域上限 $k_{\max} = 16$；超出部分按热度合并冷域，绝不违背 default-deny |
| **`ægraph` 单遍重写 + Elaborator** | 严格 $O(N \cdot K_{\text{cap}})$ | $O(N \cdot K_{\text{cap}})$ | $K_{\text{cap}} \le 8$，无环保证零死循环 |
| **`egglog` + Slotted 饱和** | 有界（由燃料与节点上限封顶） | $O(N_{\text{cap}})$ | `max_enodes`（默认 32K/区域）、`max_iters`（默认 12）、`max_slots = 8`；超限即停机保等价 |
| **Statewalk DP 提取** | $O(|T| \cdot 2^{w_{\text{sw}}})$（FPT，经 HO-DOSL 切分按链求和） | $O(|S| \cdot 2^{w_{\text{sw}}})$ | `statewalk width > 12` 或状态数 $> 4096$ 时退回保序贪心提取（100% 无环合法） |
| **Exo 2 Cursor 转发与检查** | 转发 $O(\Delta \text{edits})$；检查 $O(1)$–$O(|R|)$ | $O(|\text{ForwardLog}|)$ | 失效抛 `FlowErr.CursorInvalidated` + `FlowTx` O(1) 回滚 |

### 7.5 强制 Lisp 风格 S-Expression `Display` 契约（`AGENTS.md` §5）

对齐 `compiler-neo/iir/src/display.fl`，`FlowIR`、`EGraph` 与 `ForwardLog` 均须在落地首日同步实现携带上下文的 `Display` 适配器（输出严格括号匹配、字符串/符号规范转义、排除进程局部 pool lane 与内存地址以保证跨运行比特确定）：

```flurry
use builtin.fmt.{ByteWriter, Display}
use luna_pool.SemanticPool;

pub struct FlowIrDisplay {
    pub unit: *FlowUnit<>,
    pub pool: *SemanticPool<>,
}

impl Display for FlowIrDisplay {
    fn fmt(*self, output: *W, comptime .format: str = "") -> !W.Err void
    where W :- ByteWriter
    {
        write_flow_sexpr(self.unit.*, self.pool.*, output)
    }
}
```

**规范 S-Expression 输出格式示例**（可直接复用编辑器 Lisp Formatter 与快照回归测试）：

```lisp
(flow-ir (decl 42) (domain "host.native") (state-domains 2)
  (region r0 (nest-parent none (level 0))
    (args (p0 (ty h:8a1f) (dom pure)) (p1 (ty h:9c02) (dom s0)) (p2 (ty h:9c02) (dom s1)))
    (nodes
      (theta n3 (purity p0) (nest-level 1)
        (inputs p0 p1 p2)
        (outputs p7 p8 p9)
        (region r1 (nest-parent r0 (level 1))
          (args (p3 (dom pure)) (p4 (dom s0)) (p5 (dom s1)))
          (nodes
            (dialect n4 "simd_scan.block_mask_32" (purity p0) (ty h:4b10) (inputs p3) (outputs p6))
            (ae-union n5 (lhs n4) (rhs n11) (chosen n4)))
          (results (pred p6) p3 p4 p5))))
    (results p7 p8 p9)))
```

> **确定性核对点**：① 所有类型/符号均输出结构内容哈希 `h:...` 或转义字面量，不打印 `TermId` 线程 `lane`；② 节点与区域按确定性拓扑/后序输出；③ `ae-union`、`dialect`、`state-domains` 与 `nest-parent` 一目了然，便于 `TPDE == max-opt == LLVM` 三方对拍与 Cursor 调度回归定位。
