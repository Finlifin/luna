# 中端论文机制手册（二）：SPL 文法分解、$O(n)$ 非迭代活跃分析、LOSPRE 与 SPL-PCSP 统一框架

> 面向 `compiler-neo` 唯一中端 `luna_flow_ir` 与后端 `luna_mach_ir` 的结构化衔接（Proposal 0013 Layer 3B）。本文系统提炼基于结构化控制流图（无任意 `goto`）的文法分解理论（ASPLOS '25、OOPSLA '23、`arXiv:2507.16660` / `arXiv:2602.03588`、Krause `arXiv:2011.10789`、Brandner-Boissinot 非迭代 SSA 活跃分析），给出可直接编码的精确数学递推、伪代码、寄存器压力代价模型、中后端交接边界与 Flurry DOD 物理布局。

---

## 0. 文献核验与理论谱系

### 0.1 已核验主干文献清单

| 机制模块 | 权威文献 | 发表载体与标识 | 在 Flurry 编译栈中的角色 |
|---|---|---|---|
| **SPL 文法分解与精确 RA** | Xuran Cai, Amir Kafshdar Goharshady, S. Hitarth, Chun Kit Lam. *Faster Chaitin-like Register Allocation via Grammatical Decompositions of Control-Flow Graphs*. | **ASPLOS 2025**, DOI `10.1145/3669940.3707286`（预印本 HAL `hal-04672403`） | 确立 SPL 图文法 $(S, T, B, C)$ 与 $\otimes/\oplus/^\circledast$；在 `MachIR` Tier-A 驱动 $O(\|G\|\cdot \|V\|^{5r})$ / $O(\|G\|\cdot r^{5r+5})$ 精确寄存器分配 |
| **统一 SPL-PCSP 框架** | Xuran Cai. *Enhancing Compiler Optimization Efficiency through Grammatical Decompositions of Control-Flow Graphs*（及与 Amir Kafshdar Goharshady 扩展版 *Efficient Algorithms for Partial Constraint Satisfaction Problems over Control-flow Graphs*）. | **`arXiv:2507.16660`** (2025) / **`arXiv:2602.03588`** | 将 SPL 分解泛化为一般图上部分约束满足问题（PCSP），$O(\|G\|\cdot \|D\|^6)$ 统一求解 LOSPRE、Bank Selection 与 RA |
| **线性时间 LOSPRE 数学模型** | Philipp Klaus Krause. *lospre in linear time*. | **`arXiv:2011.10789`** (2020)（实现于 SDCC） | 精确定义使用集 $\mathcal{U}$、失效集 $\mathcal{I}$、生命集 $\mathcal{L}$、计算放置集 $\mathcal{C}(\mathcal{U},\mathcal{L},\mathcal{I})$ 与计算/生命期联合目标函数 |
| **有界路径宽（Pathwidth）** | Giovanna Kobus Conrado, Amir Kafshdar Goharshady, Chun Kit Lam. *The Bounded Pathwidth of Control-Flow Graphs*. | **PACMPL / OOPSLA2 2023**, DOI `10.1145/3622807`, HAL `hal-04180624` | 证明结构化 CFG 路径宽 $pw \le 2d$（$d$ 为嵌套深度，工程实测绝大多数 $\le 6$），给出线性时间路径分解与与树宽/SPL 的精确关系 |
| **结构化 CFG 树宽基线** | Mikkel Thorup (1998) *All Structured Programs have Small Tree-Width and Good Register Allocation* (Inf. Comput. 142(2)); Philipp Klaus Krause, Lukas Larisch, Felix Salfelder (2020) *The Treewidth of C* (Discret. Appl. Math. 278); Bodlaender, Gustedt, Telle (1998, SODA); Krause (2013, CC). | 经典基线 | 确立无 `goto` 结构化程序树宽 $\le 6$（C 变体 $\le 7$，含 $\mathfrak{g}$ 个 goto 标签为 $7+\mathfrak{g}$）的理论参照 |
| **非迭代 SSA 活跃分析** | Florian Brandner, Benoît Boissinot, Alain Darte, Benoît Dupont de Dinechin, Fabrice Rastello. *Computing Liveness Sets for SSA-Form Programs*. | HAL / 经典两遍 SSA 活跃算法 | 消除 Kildall 不动点迭代，用“DAG 后序遍历 + 循环嵌套森林前序传播”两遍完成精确活跃集计算 |

### 0.2 为什么 Flurry 对 SPL 框架具有天然的零成本先发优势

在 C/C++/LLVM 编译器中，即便源码无 `goto`，中端也会先将程序拍平成任意 CFG，后续再耗费算法代价尝试还原树分解（Tree Decomposition）、路径分解（Path Decomposition）或 SPL 解析树，且一旦遇到不可约循环或内联引入的复杂跳转就必须回退。

**Flurry 彻底消除了这一历史包袱**：
1. Flurry 语言规范**无任意 `goto`**；
2. `FlowIR`（RVSDG）的 `Seq` / `Gamma` / `Theta` / `Handle` 节点**本身就是一棵结构完整的 SPL 语法树**——构造 SPL 分解的时间和额外图分析开销严格为 **零（$O(1)$ 视图映射）**；
3. Flurry 的 `!E` 错误早退与 `return` 拥有明确的空活跃出口集合（$L(R) = \emptyset$），在 SPL DP 中**不增加额外边界维度**！

---

## 1. 结构化 CFG 的文法分解理论：Treewidth vs Pathwidth vs SPL

### 1.1 三类图稀疏参数的精确对比

| 图稀疏参数 | 结构化程序界 | 对真实 CFG 的刻画精度 | 典型 DP 复杂度（固定参数） | 在 Flurry 中的定位 |
|---|---|---|---|---|
| **Treewidth ($tw$)**（Thorup '98 / Krause '20） | 无 `goto` 满足 $tw \le 6$（C 变体 $\le 7$） | **过度近似**：包含大量非 CFG 图（如互不相交的 $K_6$ 团），导致袋大小 $tw+1 \le 8$，Join 节点交叉项大 | 最小代价 RA：$O(\|G\|\cdot \|V\|^{2(tw+1)r}) = O(\|G\|\cdot \|V\|^{16r})$；<br>无溢出 RA：$O(\|G\|\cdot r^{16r})$；<br>LOSPRE：$O(\|G\|\cdot 2^{2(tw+1)})$ | 仅作理论参照与异常不可约子图的宽度度量 |
| **Pathwidth ($pw$)**（Conrado et al., OOPSLA '23） | $pw \le 2d$（$d$ 为控制流嵌套深度）；实测绝大多数 $\le 6$，最大观察值 $17$ | **仍过度近似**（同样包含 $K_6$），但线性袋序列消除了昂贵的树 Join 节点；无常数最坏上界 | 无溢出 RA：$O(\|G\|\cdot p\cdot r^{pr+r+1})$（$p=6$ 时 $r^{7r+1}$，实测仅支持至 $r \le 8$） | 启发线性袋扫描直觉，并与 SPL 嵌套深度 $d$ 相互印证 |
| **SPL 文法分解**（Cai et al., ASPLOS '25 & `arXiv:2507.16660`） | **精确刻画（双射同态）**，恰好覆盖全体结构化 CFG，边界顶点恒定为 4 个 $(S, T, B, C)$ | **零过度近似**：每个内部运算只耦合 4–6 个显式区分顶点，指数基数从 $16$ 断崖降至 $5$（RA）或 $6$（一般 PCSP） | 最小代价 RA：$O(\|G\|\cdot \|V\|^{5r})$；<br>无溢出 RA：$O(\|G\|\cdot r^{5r+5})$（实测扩至 **$r=20$，均耗时 $3.87\,\mu\text{s}$**）；<br>一般 PCSP：$O(\|G\|\cdot \|D\|^6)$；<br>**LOSPRE ($|D|=2$)：$O(64\cdot \|G\|)$** | **Flurry `FlowIR` & `MachIR` 的核心统一骨架** |

### 1.2 SPL 图文法的形式化定义（ASPLOS '25, `hal-04672403`）

结构化核心控制流文法（`for` / `switch` / `match` 均为其标准语法糖或 $n$-路扩展）：
$$P ::= \epsilon \;\mid\; \text{break} \;\mid\; \text{continue} \;\mid\; P; P \;\mid\; \text{if }\varphi\text{ then }P\text{ else }P\text{ fi} \;\mid\; \text{while }\varphi\text{ do }P\text{ od}$$

每个 **SPL 图**是一个六元组 $G = (V, E, S, T, B, C)$，其中 $S, T, B, C \in V$ 为四个**区分顶点（Distinguished Vertices）**：
- $S$（Start）：区域入口；
- $T$（Terminate）：正常顺序出口；
- $B$（Break）：跳出当前最内层循环的出口汇聚点；
- $C$（Continue）：跳回当前最内层循环头的汇聚点。

若 $B$ 与 $C$ 均无入边，则称 $G$ 为**封闭 SPL 图（Closed SPL Graph）**（对应所有 `break`/`continue` 均落在某个循环体内的合法程序）。

#### 原子图（Base Cases）
三个原子图各自只含区分顶点 $\{S, T, B, C\}$ 与 1 条有向边：
- $A_\epsilon$：边集 $E = \{(S, T)\}$（顺序语句/纯块）；
- $A_{\text{break}}$：边集 $E = \{(S, B)\}$；
- $A_{\text{continue}}$：边集 $E = \{(S, C)\}$。

#### 三大组合算子（设 $G_1 = (V_1, E_1, S_1, T_1, B_1, C_1)$ 与 $G_2 = (V_2, E_2, S_2, T_2, B_2, C_2)$ 顶点不相交）

1. **串行算子（Series, $G_1 \otimes G_2$）**：
   - 取 $G_1 \cup G_2$，合并三对顶点：$M = (T_1, S_2)$、$B = (B_1, B_2)$、$C = (C_1, C_2)$；
   - 区分顶点为 $(S_1, T_2, B, C)$；
   - 涉及的耦合区分顶点数：$\{S_1, M, T_2, B, C\}$ = **5 个**。
2. **并行算子（Parallel, $G_1 \oplus G_2$）**：
   - 取 $G_1 \cup G_2$，合并四对顶点：$S = (S_1, S_2)$、$T = (T_1, T_2)$、$B = (B_1, B_2)$、$C = (C_1, C_2)$；
   - 区分顶点为 $(S, T, B, C)$；
   - 涉及的耦合区分顶点数：$\{S, T, B, C\}$ = **4 个**。
   - **Flurry $n$-路 `Gamma` 扩展**：对 `match` / `DecisionDag` 的 $n$ 个分支 $G_1, \dots, G_n$，由 $\oplus$ 的结合律直接左折叠为 $((\dots(G_1 \oplus G_2)\oplus \dots)\oplus G_n)$，耦合顶点数**恒定为 4 个**，绝不随分支数 $n$ 膨胀！
3. **循环算子（Loop, $G_1^\circledast$）**：
   - 保留 $G_1$ 全部顶点与边，引入 4 个全新外层区分顶点 $(S, T, B, C)$，并添加恰好 **5 条新边**：
     $$e_1 = (S, S_1), \quad e_2 = (S, T), \quad e_3 = (T_1, S), \quad e_4 = (C_1, S), \quad e_5 = (B_1, T)$$
   - 新区分顶点为 $(S, T, B, C)$（外层循环的 $B, C$ 尚未连接到内层，等待更外层循环消耗）；
   - **关键结构性质**：外层 $B, C$ 在 $G_1^\circledast$ 中**没有任何边连接到 $G_1$ 或 $\{S, T\}$**！这正是下面证明一般 SPL-PCSP 复杂度为 $O(|D|^6)$ 而非 $O(|D|^8)$ 的数学钥匙！

#### 满同态映射 $\text{cfg}(\cdot)$ 与 Flurry 扩展规则

$$\begin{aligned}
\text{cfg}(\epsilon) &= A_\epsilon, & \text{cfg}(\text{break}) &= A_{\text{break}}, & \text{cfg}(\text{continue}) &= A_{\text{continue}}, \\
\text{cfg}(P_1; P_2) &= \text{cfg}(P_1) \otimes \text{cfg}(P_2), & \text{cfg}(\text{if }\varphi\text{ then }P_1\text{ else }P_2) &= \text{cfg}(P_1) \oplus \text{cfg}(P_2), & \text{cfg}(\text{while }\varphi\text{ do }P_1) &= \text{cfg}(P_1)^\circledast.
\end{aligned}$$

**Flurry 专有控制流扩展（精确边界）**：
1. **早退 `return` 与 `!E` 错误传播（零维度开销）**：增设逻辑吸收出口 $R$，对应原子图 $A_{\text{ret}} = \{(S, R)\}$。由于离开函数后所有局部程序变量全部死亡（对于活跃分析与寄存器分配 $L(R) = \emptyset$；对于 LOSPRE，退出点不保留任何表达式生命期，强制固定 $x_R = 0$），$R$ 在 DP 中取值恒定为单态，**不增加任何指数维度**！
2. **RVSDG 尾控制 $\theta$（`do-while`）循环**：若循环已知至少执行 1 次（无入口跳过边 $e_2 = (S, T)$），只需从 $G_1^\circledast$ 的 5 条边中去掉 $e_2 = (S, T)$，增加尾判断边 $(T_1, S)$（继续）与 $(T_1, T)$（退出），其连接拓扑依然严格耦合于 $\{S, T, S_1, T_1, B_1, C_1\}$，完全复用同一套 $O(|D|^6)$ 算子！
3. **带标签多层 `break 'outer` / `continue 'outer`**：设当前点同时处于 $k$ 层可被命名跳出的嵌套循环中，则区分顶点向量从 $(S, T, B, C)$ 扩展为 $(S, T, B_1, C_1, \dots, B_k, C_k)$。
   - 正常无标签循环 $k = 1$（覆盖 >98% 函数）；
   - 对于 LOSPRE（$|D|=2$）：允许 $k \le 3$（最大边界 $2^{2+2\cdot 3}=256$）；
   - 对于寄存器分配 Tier-A SPL-DP：超过 $k > 1$（或存在跨多层跳转且边界活变量数超阈值）时，遵循 Proposal 0013 规则自动按嵌套深度阈值切分或交由 Tier-C SSA 弦图兜底。

---

### 1.3 统一 SPL-PCSP 求解算法与 $O(|G|\cdot |D|^6)$ 精确证明（`arXiv:2507.16660` / `arXiv:2602.03588`）

#### 问题定义（Graph PCSP over SPL）
给定 SPL 图 $G = (V, E, S, T, B, C)$、有限值域 $D$、顶点一元代价函数 $w_V: V \times D \to \mathbb{R}_{\ge 0} \cup \{+\infty\}$ 与边二元代价函数 $w_E: E \times D \times D \to \mathbb{R}_{\ge 0} \cup \{+\infty\}$（硬约束违反记为 $+\infty$），求全局赋值 $\alpha: V \to D$ 最小化：
$$\text{Cost}(\alpha) = \sum_{v \in V} w_V(v, \alpha(v)) + \sum_{(u, v) \in E} w_E\big((u, v), \alpha(u), \alpha(v)\big)$$

#### DP 状态定义（消除重复计费不变量）
为了在 $\otimes$ 和 $\oplus$ 合并共享顶点与重边时不重复累加一元/二元代价，定义对每个 SPL 子树节点 $H = (V_H, E_H, S_H, T_H, B_H, C_H)$ 及边界四元组 $\vec{d} = (d_S, d_T, d_B, d_C) \in D^4$：
$$\text{Opt}[H, d_S, d_T, d_B, d_C] = \min_{\substack{\alpha: V_H \to D \\ \alpha(S_H, T_H, B_H, C_H) = \vec{d}}} \left( \sum_{v \in V_H \setminus \{S_H, T_H, B_H, C_H\}} w_V(v, \alpha(v)) + \sum_{e \in E_H} w_E\big(e, \alpha(u), \alpha(v)\big) \right)$$
> **核心工程技巧（只收内部点一元代价，延迟结算边界点一元代价！）**：
> 在 $\text{Opt}[H, \dots]$ 中**不包含**当前 4 个区分边界顶点 $\{S_H, T_H, B_H, C_H\}$ 的一元代价 $w_V$，仅当某个顶点被**合并消去成为内部顶点**（如 $\otimes$ 中的 $M = (T_1, S_2)$，或 $^\circledast$ 中的 $S_1, T_1, B_1, C_1$）或在根节点最终收口时，**恰好结算一次**其 $w_V$！此技巧比“加总后再减共享点”更干净，且彻底杜绝 $+\infty - +\infty$ 的 `NaN` / 算术下溢陷阱！

#### 四种节点的精确自底向上转移方程

1. **原子节点 $H \in \{A_\epsilon, A_{\text{break}}, A_{\text{continue}}, A_{\text{ret}}\}$**（时间 $O(|D|^4)$）：
   - 设 $e = (u, v)$ 为原子图唯一一条边（例如 $A_\epsilon$ 中 $u=S, v=T$）：
     $$\text{Opt}[H, d_S, d_T, d_B, d_C] = w_E(e, d_u, d_v)$$
   - （若某节点含重边或空边，按实际边集累加；因为区分顶点 $S, T, B, C$ 尚未内部化，不加 $w_V$。）

2. **串行节点 $H = H_1 \otimes H_2$**（时间 $O(|D|^5)$）：
   - $M = (T_1, S_2)$ 成为内部顶点，**恰在此处结算一次 $w_V(M, d_M)$**；
   - $B = (B_1, B_2)$、$C = (C_1, C_2)$、$S = S_1$、$T = T_2$ 仍为边界：
     $$\text{Opt}[H_1 \otimes H_2, d_S, d_T, d_B, d_C] = \min_{d_M \in D} \Big( \text{Opt}[H_1, d_S, d_M, d_B, d_C] + \text{Opt}[H_2, d_M, d_T, d_B, d_C] + w_V(M, d_M) \Big)$$
   - 共有 $|D|^4$ 个输出槽，每槽枚举 $d_M \in D$，总操作数严格为 **$|D|^5$**。
   - *(注：在带重边的图表示中，若 $H_1$ 与 $H_2$ 不会共享同一条原始边——因为在 SPL 语法树构造中每条原始边归属唯一叶节点 $A_*$ 或唯一 $^\circledast$——因此无须减去 $E_{H_1} \cap E_{H_2}$，天然避免重复计费！)*

3. **并行节点 $H = H_1 \oplus H_2$**（时间 $O(|D|^4)$）：
   - 四边界全部对齐合并，无新内部化顶点：
     $$\text{Opt}[H_1 \oplus H_2, d_S, d_T, d_B, d_C] = \text{Opt}[H_1, d_S, d_T, d_B, d_C] + \text{Opt}[H_2, d_S, d_T, d_B, d_C]$$
   - 总操作数严格为 **$|D|^4$**！

4. **循环节点 $H = H_1^\circledast$——两步因式分解（时间 $O(|D|^6)$，而非朴素 $O(|D|^8)$！）**：
   - 内部化的 4 个子顶点为 $S_1, T_1, B_1, C_1$；新边界为 $S, T, B, C$；5 条新增边为 $e_1=(S,S_1),\, e_2=(S,T),\, e_3=(T_1,S),\, e_4=(C_1,S),\, e_5=(B_1,T)$。
   - **关键观察**：外层新边界 $B, C$ 与 $H_1$ 及 5 条新边均**完全解耦**！因此先只对 $(d_S, d_T) \in D^2$ 消去内层四元组 $(d_{S_1}, d_{T_1}, d_{B_1}, d_{C_1}) \in D^4$：
     - **Step 4a（内层边际化，严格 $|D|^2 \times |D|^4 = |D|^6$ 次操作）**：
       $$\begin{aligned}
       \text{Inner}[d_S, d_T] = \min_{(d_{S_1}, d_{T_1}, d_{B_1}, d_{C_1}) \in D^4} \Big(&\text{Opt}[H_1, d_{S_1}, d_{T_1}, d_{B_1}, d_{C_1}] \\
       &+ w_V(S_1, d_{S_1}) + w_V(T_1, d_{T_1}) + w_V(B_1, d_{B_1}) + w_V(C_1, d_{C_1}) \\
       &+ w_E(e_1, d_S, d_{S_1}) + w_E(e_3, d_{T_1}, d_S) + w_E(e_4, d_{C_1}, d_S) + w_E(e_5, d_{B_1}, d_T)\Big)
       \end{aligned}$$
       同时记录最优内层四元组 $\text{ArgInner}[d_S, d_T] = (d_{S_1}^*, d_{T_1}^*, d_{B_1}^*, d_{C_1}^*)$。
     - **Step 4b（外层广播，$O(|D|^4)$ 次操作）**：
       $$\forall (d_S, d_T, d_B, d_C) \in D^4:\quad \text{Opt}[H_1^\circledast, d_S, d_T, d_B, d_C] = \text{Inner}[d_S, d_T] + w_E(e_2, d_S, d_T)$$
     - *(注：对于**封闭区域内的无 `break` 或无 `continue` 循环**，若 $B_1$ 或 $C_1$ 在 $H_1$ 中不可达，对应维度可固定为默认态 $0$，Step 4a 进一步锐减至 $|D|^5$ 甚至 $|D|^4$！)*

5. **根节点收口与自顶向下 $O(|G|)$ 回溯**：
   - 在程序根 $G$ 处结算最后 4 个根区分顶点的一元代价（封闭程序中 $B, C$ 不可达，仅 $(d_S, d_T)$ 有效）：
     $$\text{OPT}^* = \min_{(d_S, d_T, d_B, d_C) \in D^4} \Big( \text{Opt}[G, d_S, d_T, d_B, d_C] + w_V(S, d_S) + w_V(T, d_T) + w_V(B, d_B) + w_V(C, d_C) \Big)$$
   - 从最优根四元组沿 $\text{ArgM}[H]$（串行）与 $\text{ArgInner}[H]$（循环）自顶向下单趟回溯，在 $O(|G|)$ 时间内还原所有顶点 $v \in V$ 的全局最优解 $\alpha^*(v)$！

#### 复杂度与工程可解域界定

总时间复杂度严格为 **$O(|G| \cdot |D|^6)$**，空间复杂度（保留回溯表）为 $O(|G| \cdot |D|^4)$（若仅需值，栈式内存仅 $O(\text{depth}(G) \cdot |D|^4)$）：

| 域大小 $\|D\|$ | 每节点表项 $\|D\|^4$ | 循环步最大操作 $\|D\|^6$ | 典型编译器应用 | 生产可行性 |
|---|---|---|---|---|
| **$\|D\| = 2$** | $16$ 项（128 B） | **$64$ 次加法/min** | **LOSPRE**、二值冷热放置、溢出/保活决策 | 极快（微秒级），单循环全驻 L1 缓存 |
| **$\|D\| = 3$** | $81$ 项（648 B） | $729$ 次 | 三态表达式/常量物化/三寄存器类选择 | 极快（亚毫秒） |
| **$\|D\| = 4$** | $256$ 项（2 KB） | $4,096$ 次 | 4-Bank 存储/向量宽度选择（Scalar/128/256/512） | 可行（配合不可达 `B`/`C` 剪枝常降为 $256$–$1024$） |
| **$\|D\| \ge 6$** | $\ge 1,296$ 项 | $\ge 46,656$ 次 | 多 Bank / 大状态决策 | 需域压缩、稀疏可行集剪枝或退化启发式 |

---

## 2. 结构化 / RVSDG 树上的精确 $O(n)$ 非迭代活跃分析

传统编译器使用 Kildall 工作表迭代求解 `LiveIn`/`LiveOut` 位向量不动点，最坏时间复杂度 $O(|V|^2 \cdot \lceil |\mathcal{V}|/64 \rceil)$。在 Flurry 的严格 SSA `FlowIR`（原生 SPL + RVSDG 树）上，完全**无需不动点迭代**，仅需 **2 遍严格线性树遍历（单遍向上 + 单遍向下）** 即可求出精确活跃集与每个程序点的寄存器压力 `Pressure(v)`！

### 2.1 严格 SSA / RVSDG 下的两遍精确算法（对齐 Brandner-Boissinot 定理）

**数学基础（Brandner, Boissinot, Darte, Dinechin, Rastello 定理）**：
在严格 SSA 形式下（每个变量 $v$ 只有唯一定义点 $\text{def}(v)$ 且支配其全部使用点），若某个变量 $v$ 跨越循环头 $h$ 进入循环体且在循环体内（或循环出口后）被使用，则因为循环体内**绝不会重新定义外部 SSA 变量 $v$**，故 $v$ 在循环体内的活跃性沿循环回边传播只需**单次闭合**——不会发生因内部重定义（Kill）与多路径绕回交织而需要多次迭代的情形！

#### 在 `FlowIR`（RVSDG + SPL 骨架）上的两遍实现

记每个节点/块的局部信息：
- $\text{Gen}[u]$：在 $u$ 中被消费的 SSA 值（含条件谓词、操作数；对于 $\theta$ 回边并行拷贝 $a_t \leftarrow r_t$，在尾块使用 $r_t$、在头块定义 $a_t$）；
- $\text{Def}[u]$：在 $u$ 中定义的 SSA 值（含区域参数 $A_R$、$\theta$ 循环参数 $a_t$、普通指令定义）。

**Pass 1：自底向上（后序）忽略回边的局部活跃汇总**
对 SPL/RVSDG 树的每个节点 $H$ 计算其在“仅走前向无环边（忽略循环回边 $e_3=(T_1,S),\, e_4=(C_1,S)$）”下的四向活跃需求与局部定义汇总：

```text
Algorithm SplLivenessPass1_Upward(H):
  match H:
    Atomic(u):
      -- u 仅含局部指令；定义必先于内部使用（SSA/拓扑序）
      UE_T[H] <- Gen[u]                     -- 向上暴露至入口 S 的使用
      DefAll[H] <- Def[u]
      ReachT[H] <- (H == A_eps)
      ReachB[H] <- (H == A_break)
      ReachC[H] <- (H == A_continue)

    Series(H1, H2):
      -- H1 的正常出口 T1 接入 H2 的入口 S2
      UE_T[H] <- UE_T[H1] union ( (UE_T[H2] \ DefAll[H1]) if ReachT[H1] else empty )
      DefAll[H] <- DefAll[H1] union DefAll[H2]
      ReachT[H] <- ReachT[H1] and ReachT[H2]
      ReachB[H] <- ReachB[H1] or (ReachT[H1] and ReachB[H2])
      ReachC[H] <- ReachC[H1] or (ReachT[H1] and ReachC[H2])

    Parallel(H1, H2, pred_val):
      -- Gamma 入口先使用判别谓词 pred_val，再进入两分支；出口 EX 块参数在汇合点绑定
      UE_T[H] <- { pred_val } union UE_T[H1] union UE_T[H2]
      DefAll[H] <- DefAll[H1] union DefAll[H2]   -- 两分支内部定义互不外泄（除 EX 输出外）
      ReachT[H] <- ReachT[H1] or ReachT[H2]
      ReachB[H] <- ReachB[H1] or ReachB[H2]
      ReachC[H] <- ReachC[H1] or ReachC[H2]

    Loop(H1, cond_val, lv_args, lv_results):
      -- Theta 入口参数 lv_args 由循环头定义；循环体结果 lv_results 在尾端被回边消费
      -- 严格 SSA 性质：H1 内部绝不重定义任何外层变量，因此从循环头 S 向上暴露的集合一步闭环！
      body_uses <- (UE_T[H1] union lv_results) \ (DefAll[H1] union lv_args)
      UE_T[H] <- { cond_val } union body_uses union lv_init_inputs
      DefAll[H] <- DefAll[H1] union lv_args union lv_outputs
      ReachT[H] <- true        -- 除非恒真死循环且无 break
      ReachB[H] <- false       -- 内层 break 在此消耗，汇入外层 T
      ReachC[H] <- false       -- 内层 continue 在此消耗，回绕至 S
```

**Pass 2：自顶向下（前序）精确下推外层活跃集（一次性解析全部回边与 `break`/`continue`！）**
给定父节点传入的三出口活跃集合 `(OutT, OutB, OutC)`（对于早退 `return`/`!E`，出口活跃集仅含返回值/错误值本身）：

```text
Algorithm SplLivenessPass2_Downward(H, OutT, OutB, OutC):
  match H:
    Atomic(u):
      LiveOut[u] <- (OutT if H == A_eps) | (OutB if H == A_break) | (OutC if H == A_continue) | (RetVal if H == A_ret)
      LiveIn[u]  <- (LiveOut[u] \ Def[u]) union Gen[u]
      -- 在原子块内部逆序逐指令扫描，O(|u|) 算出每条指令处的精确寄存器压力 Pressure(inst)

    Series(H1, H2):
      -- 先求 H2，得到其精确 LiveIn[H2]，再作为 H1 的 OutT 下推！
      LiveIn_H2 <- SplLivenessPass2_Downward(H2, OutT, OutB, OutC)
      LiveIn_H1 <- SplLivenessPass2_Downward(H1, LiveIn_H2, OutB, OutC)
      return LiveIn_H1

    Parallel(H1, H2, pred_val, exit_vars):
      -- Gamma 汇合点 OutT 去掉本 Gamma 定义的 Exit Variables (EX)，各分支的 OutT 加上本分支对应的结果端口 r_u^(b)
      OutT_base <- OutT \ exit_vars.outputs
      LiveIn_1 <- SplLivenessPass2_Downward(H1, OutT_base union exit_vars.branch_results(0), OutB, OutC)
      LiveIn_2 <- SplLivenessPass2_Downward(H2, OutT_base union exit_vars.branch_results(1), OutB, OutC)
      return { pred_val } union LiveIn_1 union LiveIn_2

    Loop(H1, cond_val, lv_args, lv_results, lv_outputs):
      -- 关键一步闭合（零迭代！）：
      -- 凡在循环体内部被使用(body_uses)、或在循环出口后仍存活且不在循环内定义的变量(OutT_outer)，
      -- 均在循环头 S 活跃，并因此无条件穿越所有回边 (T1->S, C1->S) 进入循环体出口！
      OutT_outer <- OutT \ lv_outputs
      -- 循环头处对所有迭代活跃的完整集合（所有外部循环不变活变量 + 本循环参数 lv_args）
      LiveHeader <- OutT_outer union (UE_T[H1] \ DefAll[H1]) union lv_args union { cond_val }
      -- 推入循环体 H1：
      --   * 正常尾端 T1 跳回 S（附带回边并行拷贝消费 lv_results）或退出至 T（若尾控制）
      --   * continue 汇点 C1 跳回 S（附带对应 lv_results）
      --   * break 汇点 B1 直接跳出至外层 T（消费 OutT_outer 及 break 携带值）
      OutT1 <- (LiveHeader \ lv_args) union lv_results
      OutC1 <- (LiveHeader \ lv_args) union lv_results
      OutB1 <- OutT_outer union break_carried_results  -- 若显式携带 break 载荷，并入 OutB1；纯 RVSDG 下 break 已由路由 γ 汇入 lv_results
      _ <- SplLivenessPass2_Downward(H1, OutT1, OutB1, OutC1)
      -- 离开循环头向前驱返回入口活跃集（把循环参数 lv_args 替换为初始输入 lv_init_inputs）
      return (LiveHeader \ lv_args) union lv_init_inputs
```

> **精确性证明要点**：
> 1. 设 $v$ 定义在循环 $L$ 外部，且在 $L$ 内部或 $L$ 退出后被使用：因为严格 SSA 禁止在 $L$ 内重定义 $v$，所以 $v \notin \text{DefAll}[H_1]$，Pass 1 必将 $v$ 放入 `UE_T[H1]`（若内用）或 Pass 2 将 $v$ 经 `OutT_outer` 传入 `LiveHeader`。于是 $v$ 一次性自动进入 `OutT1` 与 `OutC1`，无需第二遍循环迭代；
> 2. 设 $v$ 定义在 $L$ 内部且为非循环携带临时变量：因严格 SSA 要求支配性，$v$ 不能跨越回边在下一轮迭代被使用（若跨迭代使用，RVSDG/SSA 必将其建模为循环变量 `lv_args` / `lv_results`），故其活跃范围严格封闭在单轮迭代的 DAG 路径内，Pass 2 一次精准算完；
> 3. **多层嵌套循环**：在 Pass 2 前序遍历外层循环时，外层 `OutT_outer` 和外层循环头所需外层变量已经全部并入传入内层的 `OutT`/`OutB`/`OutC`，因此内层循环一次获得全祖先链上的活跃外层变量！
> 4. **与 Brandner-Boissinot 算法同构**：Pass 1 恰好对应 Brandner-Boissinot 的 DAG 后序遍历（屏蔽回边），Pass 2 在 `Loop` 节点的 `LiveHeader` 下推恰好对应 Loop-Nesting Forest 上把 $\text{LiveIn}(h) \setminus \text{Def}(h)$ 广播给循环体内所有节点！

### 2.2 复杂度与分层寄存器压力图（`PressureMap`）

- **时间复杂度**：对 SPL 树中每个节点仅访问 2 次，每次执行常数次位集并/差操作。设程序有 $|G|$ 个 SPL 节点（或基本块）、$|\mathcal{V}|$ 个 SSA 值，使用 64-bit 机器字位集，总时间严格为：
  $$T_{\text{liveness}} = O\!\left(|G| \cdot \left\lceil \frac{|\mathcal{V}|}{64} \right\rceil\right)$$
  对于典型函数（$|\mathcal{V}| \le 256$，仅 4 个 `u64` 字），全函数活跃分析退化为纯 $O(|G|)$ 线性扫描（亚微秒级）。
- **分寄存器类别的精确压力统计**：在 Pass 2 扫描每个原子块时，按值类型静态归类（`RegClass.gpr` 标量整数/指针 vs `RegClass.vec` 浮点/SIMD 向量；忽略 ZST 与纯状态令牌 `StateDomainId`！），记录每个顶点/块边界的精确压力对 `(gpr_live: u16, vec_live: u16)`。
  > **关键细节**：RVSDG 的线性状态边（`StateDomainId`）与零大小类型（ZST，`DefaultAllocator` 环境）**不占用任何物理寄存器**，必须在 `PressureMap` 中剔除，否则会虚报寄存器压力并误杀合法优化！

---

## 3. 精确 LOSPRE 算法：寄存器压力感知的全局代码放置

### 3.1 为什么 LLVM LICM + GVN/PRE 会引发 Spill 风暴

传统编译器的循环不变代码外提（LICM）与懒惰代码移动（LCM / PRE）存在两大结构缺陷：
1. **盲目外提（Pressure-Blind Hoisting）**：只要某表达式在循环内不变（如结构体字段地址 `base + offset`、查表掩码常量、小位运算），LICM 就将其无条件外提到循环前导块（Preheader），迫使结果寄存器**跨越整个循环体长期存活**。在热点循环（如 `json_kit_neo` 的 `decode_json_raw`）中，20+ 个“看起来不变”的值被同时外提，直接击穿 x86-64 的 16 个 GPR 上限，制造 **35%+ 栈 spill 风暴**；
2. **局部贪心无法全局权衡**：到底应该“在循环外算一次并忍受整个循环体多占 1 个寄存器”，还是“留在循环内高压力区重新计算（rematerialize）”，抑或“仅在热路径上推测提前计算、冷路径不保活”，本质上是一个全局图优化问题。

**LOSPRE（Lifetime-Optimal Speculative Partial Redundancy Elimination）** 将 CSE、GCSE、LICM、SPRE 与重物质化权衡统一为单一精确全局优化模型！

### 3.2 Krause (`arXiv:2011.10789`) 的精确数学模型

对单个待优化候选纯表达式（或无别名纯读表达式）$E_{\text{cand}}$，给定程序控制流图 $G = (V, E)$ 与三个已知输入集合：
- **使用集（Use Set）** $\mathcal{U} \subseteq V$：表达式 $E_{\text{cand}}$ 的结果被使用的程序点集合；
- **失效集（Invalidation Set）** $\mathcal{I} \subseteq V$：破坏 $E_{\text{cand}}$ 操作数或内存依赖的程序点集合（对于纯 SSA 表达式，仅为其任一操作数的定义点；对于内存读取，利用 **HO-DOSL `separated`** 仅包含**未能证明分离的写/`kill`/效应点**，极大缩小 $\mathcal{I}$！）；
- **安全/可推测集（Safety / Speculability Constraints）** $\mathcal{S}$：刻画哪些点/边允许安全计算或保活 $E_{\text{cand}}$（详见 §3.4）。

决策对象是**生命集（Life Set）** $\mathcal{L} \subseteq V$，即选择在哪些程序点上把 $E_{\text{cand}}$ 的值保存在临时变量（寄存器）中。

一旦选定 $\mathcal{L}$，**必须在哪些边上插入（或保留）$E_{\text{cand}}$ 的计算**就由集合 $\mathcal{C}(\mathcal{U}, \mathcal{L}, \mathcal{I}) \subseteq E$ 唯一确定（Krause `arXiv:2011.10789`）：
$$\mathcal{C}(\mathcal{U}, \mathcal{L}, \mathcal{I}) = \left\{(x, y) \in E \;\middle|\; x \notin \mathcal{L} \setminus \mathcal{I} \;\land\; y \in \mathcal{U} \cup \mathcal{L}\right\}$$

**直觉解读**：当控制流沿边 $(x, y)$ 移动时：
- 目标点 $y$ 需要该值（要么 $y \in \mathcal{U}$ 直接使用，要么 $y \in \mathcal{L}$ 要求该值在 $y$ 处进入保活状态）；
- 源点 $x$ 处无法提供有效值（要么 $x \notin \mathcal{L}$ 根本没保活，要么虽保活但 $x \in \mathcal{I}$ 在 $x$ 处失效了）；
- 因此**当且仅当**满足上述合取条件时，必须在边 $(x, y)$ 上执行一次 $E_{\text{cand}}$ 的计算！

**LOSPRE 全局最小化目标**：
$$\min_{\mathcal{L} \subseteq V} \left( \sum_{e \in \mathcal{C}(\mathcal{U}, \mathcal{L}, \mathcal{I})} c(e) + \sum_{v \in \mathcal{L}} l(v) \right)$$
其中：
- $c(e) \ge 0$：在边 $e$ 上执行一次 $E_{\text{cand}}$ 的动态计算代价（边频次 $\times$ 指令延迟/微操作代价）；
- $l(v) \ge 0$：在顶点 $v$ 处让 $E_{\text{cand}}$ 的临时结果多占用 1 个寄存器的生命期代价（与当前实时寄存器压力 `Pressure(v)` 强耦合！）。

### 3.3 精确归约为二值域 SPL-PCSP（$|D| = 2$，$O(64\cdot |G|)$ 线性求解）

遵循 `arXiv:2507.16660` / `arXiv:2602.03588`，将 LOSPRE 1-to-1 编码为第 1.3 节的 SPL-PCSP 实例，且值域仅为二值布尔集合 $D = \{0, 1\}$（其中 $\alpha(v) = 1 \iff v \in \mathcal{L}$，$\alpha(v) = 0 \iff v \notin \mathcal{L}$）：

#### 1. 顶点一元代价 $w_V(v, d)$
$$w_V(v, d) = \begin{cases}
0 & \text{if } d = 0, \\
+\infty & \text{if } d = 1 \land \neg \text{AllowedLive}(v), \\
l(v) & \text{if } d = 1 \land \text{AllowedLive}(v).
\end{cases}$$
其中 $\text{AllowedLive}(v)$ 强制：
- 函数入口顶点 $S_{\text{root}}$（在操作数尚未就绪前）及早退出口 $R$ 上必有 $\text{AllowedLive} = \text{false}$；
- 若表达式的任一 SSA 操作数在 $v$ 处**未定义/不支配 $v$**（在非支配区域不能凭空持有依赖局部变量的表达式！），则 $\text{AllowedLive}(v) = \text{false}$。

#### 2. 边二元代价表 $w_E\big((x, y), d_x, d_y\big)$（全部 4 种组合）

令谓词 $\text{NeedCompute}(x, y, d_x, d_y) \iff (d_x = 0 \lor x \in \mathcal{I}) \land (d_y = 1 \lor y \in \mathcal{U})$。

| $d_x$（$x \in \mathcal{L}$） | $d_y$（$y \in \mathcal{L}$） | 需在边 $(x, y)$ 计算的条件 | 边代价 $w_E\big((x, y), d_x, d_y\big)$（设安全检查通过） |
|---|---|---|---|
| `0` | `0` | 仅当 $y \in \mathcal{U}$ | $c(x, y)$ 若 $y \in \mathcal{U}$，否则 $0$ |
| `0` | `1` | **必然计算**（启动生命期） | $c(x, y)$ |
| `1` | `0` | 仅当 $x \in \mathcal{I} \land y \in \mathcal{U}$ | $c(x, y)$ 若 $x \in \mathcal{I} \land y \in \mathcal{U}$，否则 $0$ |
| `1` | `1` | 仅当 $x \in \mathcal{I}$（失效后重算） | $c(x, y)$ 若 $x \in \mathcal{I}$，否则 $0$ |

**非推测性安全约束（Safety Hard Gate）**：
- 若 $E_{\text{cand}}$ 是 **P0 纯无陷阱表达式**（如纯算术 `wrapping_add`、位操作、常量计算、有 HO-DOSL 边界证明的安全只读加载），允许在任意操作数可达边上推测计算；
- 若 $E_{\text{cand}}$ 是 **P1+ 可能 trap / 依赖运行期检查的表达式**（如整数除法、`checked` 溢出算术、未证安全边界的内存读），则引入**不可推测硬约束**：若 $\text{NeedCompute}(x, y, d_x, d_y) = \text{true}$ 且边 $(x, y)$ 上表达式不是**向下必用（down-safe / anticipable）**的，则直接令 $w_E\big((x, y), d_x, d_y\big) = +\infty$！
  > *注：向下必用（Anticipability）本身同样可用第 2 节的两遍 SPL 线性遍历在 $O(|G|)$ 时间内精确算完！*

#### 3. 为什么 SPL-PCSP LOSPRE 极致高效
- 每个 SPL 节点的 DP 表仅为 **`Array<u64, 16>`（128 字节，恰好 2 条 64B 缓存行）**；
- `Parallel` = 16 次饱和加法（2 条 AVX2 `vpaddq` / 4 周期！）；
- `Series` = 32 次加法与 16 次 `min`；
- `Loop` = 64 次内层边际化 + 16 次外层加法；
- 相比 Krause 树分解法在 $tw = 7$ 时最坏 $2^8 = 256$ 项表与昂贵 Join 合并，SPL-PCSP **零树分解构建税、表体积缩小 16×、实测在 Cai (`arXiv:2507.16660`) 中最高再提速 4×**！

### 3.4 寄存器压力感知代价模型（`max-opt` 防 LICM 撑爆寄存器）

连接第 2 节 $O(n)$ 活跃分析产出的 `PressureMap` 与目标架构物理寄存器配额 $R_{\text{avail}}(\text{cls})$（如 Linux x86-64 扣除 `rsp` 与暂留寄存器后 $R_{\text{avail}}(\text{gpr}) = 14$，$R_{\text{avail}}(\text{vec}) = 16$）：

1. **动态执行频次估计 $\text{freq}(v)$ / $\text{freq}(e)$**：
   - 有 PGO 采样数据时直接取归一化真实频次；
   - 无 PGO 时使用静态结构化权重：$\text{freq}(v) = 10^{\min(\text{loop\_depth}(v), 6)}$，带 `^cold` / 错误分支 / 异常清理路径乘以冷折扣因子 $0.05$（自然驱动冷路径外提与热路径紧凑化！）。
2. **边计算代价 $c(e)$**：
   $$c(e) = \text{freq}(e) \cdot C_{\text{eval}}(E_{\text{cand}})$$
   其中 $C_{\text{eval}}$ 依据目标微架构模型计入延迟/吞吐（如 `lea`/立即数掩码 $= 1$，整数 `imul` $= 3$，内存加载 $= 4$，整数除法 $= 14$，SIMD 查表/混合 $= 3\text{–}6$）。
3. **分段非线性生命期压力代价 $l(v)$（核心防爆机制）**：
   设 $p = \text{Pressure}(v, \text{cls}(E_{\text{cand}}))$，警戒余量 $\delta = 2$（为临时操作数与 ABI 破坏预留缓冲）：
   $$l(v) = \begin{cases}
   \text{freq}(v) \cdot \epsilon_{\text{base}} & \text{if } p < R_{\text{avail}} - \delta \quad (\text{低压区，}\epsilon_{\text{base}} \approx 0.05\text{，鼓励合理外提与 PRE}) \\
   \text{freq}(v) \cdot C_{\text{warn}} \cdot (p - (R_{\text{avail}} - \delta) + 1) & \text{if } R_{\text{avail}} - \delta \le p < R_{\text{avail}} \quad (\text{临界区，}C_{\text{warn}} \approx 1.5) \\
   \text{freq}(v) \cdot C_{\text{spill}} & \text{if } p \ge R_{\text{avail}} \quad (\text{高压/必溢区，}C_{\text{spill}} \approx 8.0\text{，等同于循环内多一次栈 store/load！})
   \end{cases}$$
   > **跨平台比特确定性定点化**：实现中全部代价与频次统一采用 **Q24.8 定点整数（`u64`）**运算（零浮点舍入漂移）：即 $\epsilon_{\text{base}} = 13$（$\approx 0.05 \times 256$）、$C_{\text{warn}} = 384$（$1.5 \times 256$）、$C_{\text{spill}} = 2048$（$8.0 \times 256$），冷路径折扣 $\times 13 / 256$。

**数学效果验证（对比传统 LICM）**：
- 若热循环（$\text{freq} = 100$）内某廉价地址计算（$C_{\text{eval}} = 1$）处于高压区（$p \ge 14$），外提到循环外虽省去循环内 $100 \times 1 = 100$ 计算代价，但拉长生命期穿过循环体 $m$ 个高压点需付出 $m \times 100 \times 8 = 800m \gg 100$ 的生命期代价 $\implies$ **LOSPRE 自动拒绝盲目外提，将其留在原地计算（零 spill！）**；
- 若该循环处于低压区（$p = 6 < 12$），外提收益 $100$ 远大于生命期微代价 $m \times 5$ $\implies$ **LOSPRE 自动执行等效 LICM 外提**；
- 若昂贵计算（如循环不变除法 $C_{\text{eval}} = 14$ 或无别名加载 $C_{\text{eval}} = 4$ 跨极短热循环）收益大于压力成本，LOSPRE 仅在确实合算的位置外提，并随后立即将新引入的活区间增量计入 `Pressure(v) += 1`（防止多个候选同时抢占最后 1 个空闲寄存器）！

### 3.5 与 RVSDG `Gamma`/`Theta` 写回及多候选调度顺序

1. **多候选优先级与增量压力同步**：
   - 将区域内经 GVN/ægraph 归类后的非平凡候选表达式按静态潜在收益 $\sum_{v \in \mathcal{U}} \text{freq}(v) \cdot C_{\text{eval}}(E)$ **降序排序**（同时设定每函数候选上限 `MAX_LOSPRE_CANDIDATES = 128` 防编译时爆炸）；
   - 每求解完一个高收益候选并确认 $\text{OPT}^* < \text{Cost}_{\text{orig}}$ 后，立即对最优生命集 $\mathcal{L}^*$ 中每个点更新 `Pressure(v, cls) += 1`，再求解下一个候选，从而天然实现多表达式间的寄存器配额竞争！
2. **将 LOSPRE 边放置 $\mathcal{C}^*$ 写回 `FlowIR` RVSDG**：
   - **情况 A（落在 $\theta$ 入口边 $(S, S_1)$ 上，且不在回边 $(T_1, S)/(C_1, S)$ 上）**：即等价于 LICM 外提！在 $\theta$ 节点外部生成表达式节点，为其添加 1 条不变 Loop Variable $(i_{\text{new}}, a_{\text{new}}, r_{\text{new}} = a_{\text{new}}, o_{\text{new}})$，并将循环体内原使用点重定向至 $a_{\text{new}}$；
   - **情况 B（落在 $\gamma$ 某分支内或前置边上）**：若所有分支入口边均包含在 $\mathcal{C}^*$，直接提升至 $\gamma$ 外部并用 Entry Variable 传入；若仅部分热分支计算，则在对应子区域头部插入并由 Exit Variable 汇出（若后续仍活）；
   - **情况 C（落在循环回边 $(T_1, S)$ 上，如典型循环携载偏冗余）**：在 $\theta$ 外部计算初值作为 $i_{\text{new}}$，在 $\theta$ 尾端重算下轮值作为回边结果 $r_{\text{new}}$，完美对应 RVSDG $\theta$ 的 Loop Variable 语义，**零破坏区域封闭不变量 I-1**！

### 3.6 SPL-PCSP 的第二实例化：Bank / 寄存器类选择（`arXiv:2507.16660`）

除 LOSPRE 外，同一套 SPL-PCSP 引擎可直接用于**存储体 / 向量域选择（Bank / Register-Domain Selection）**：
- 令值域 $D = \{b_0, \dots, b_{k-1}\}$ 表示程序点当前所处的模式/域（例如标量 GPR 域 vs 128b XMM vs 256b YMM，或二期嵌入式/异构架构的内存 Bank 选择，$|D| \in \{2, 3, 4\}$）；
- 顶点一元代价 $w_V(v, b)$ 表示在域 $b$ 中执行节点 $v$ 的代价（不兼容域设 $+\infty$）；
- 边二元代价 $w_E((u, v), b_u, b_v)$ 表示跨域切换指令开销（例如 `vzeroupper` / `movd` 标量-向量跨域搬移延迟，若 $b_u = b_v$ 则为 $0$）；
- 直接复用完全相同的 SPL-PCSP 求解器在 $O(|G|\cdot |D|^6)$ 内求得最小跨域搬移开销的全局域放置！

---

## 4. 统一 SPL-PCSP 架构边界：`FlowIR`（中端）vs `MachIR`（后端）

Proposal 0013 明确中端只有唯一 `FlowIR`，后端为全程保持 SSA 至着色完成的 `MachIR`。两者通过一份**不可变冻结骨架 `SplSkeleton`** 精准分工、零重复解析：

| 职责维度 | 留在 `FlowIR`（`luna_flow_ir` 中端） | 移交 `MachIR`（`luna_mach_ir` 后端） |
|---|---|---|
| **SPL 树构造** | 0-成本直接投影自 RVSDG `Seq`/`Gamma`/`Theta`/`Handle`（含 `^cold` 与循环深度标注），导出冻结 `SplSkeleton` | 直接消费 `SplSkeleton`（以及物理指令选择后的块内指令边界），**绝不重新做 CFG 识别或树分解** |
| **活跃分析与压力** | $O(n)$ 两遍 SPL 活跃分析（抽象 SSA 值，分 `gpr`/`vec` 类）$\to$ 驱动 LOSPRE 与冷路径外提 | 物理 ISel 与 2-address/固定寄存器约束展开后，沿同一 `SplSkeleton` 复跑一次轻量 $O(n)$ 两遍物理活跃分析 |
| **代码放置优化** | **LOSPRE（$|D|=2$ SPL-PCSP）** 统一替代盲目 LICM / GVN-PRE；HO-DOSL `separated` 最小化失效集 $\mathcal{I}$ | 不做跨块表达式重放置（仅在分配/调度阶段做局部廉价常量 `remat` 与受控活跃区间切分） |
| **寄存器分配** | 不碰物理寄存器编号与 ABI 约定（仅维护压力预算模型 $R_{\text{avail}}$） | **三档融合 SSA 分配器**：<br>① **Tier-A**：ASPLOS '25 SPL-DP（复用 `SplSkeleton`！利用规范重命名对称性消除，最小代价 $O(\|G\|\cdot \|V\|^{5r})$ / 无溢出 $O(\|G\|\cdot r^{5r+5})$）；<br>② **Tier-B**：有界 `Unison` 联合 RA+调度（小型热内循环）；<br>③ **Tier-C**：SSA 弦图解耦溢出+着色（高压大函数兜底）+ 线性时间事后校验器 |
| **跨函数优化与反射** | 单 CGU 封闭视野 + 只读 `InlineSummary` | 产出精确帧字节数证书 `CguMetricCert` 经单飞 `ensure_cgu_facts` 回传前端并锁定 `CertifiedBound`；水合期执行全域 IPRA 与 `Ext-TSP` |

> **关键衔接不变量**：在 `MachIR` Tier-A SPL-DP 寄存器分配中（`hal-04672403` §3.2），因为 $L(B_1) \subseteq L(T)$ 且 $L(T_1), L(C_1) \subseteq L(S)$，循环节点仅耦合 5 个活跃顶点集而非 6 个，故复杂度保持在 $O(|G| \cdot |V|^{5r})$（无溢出 $O(|G| \cdot r^{5r+5})$），且采用**寄存器重命名规范代表（Canonical Renaming Equivalence Class）**把对称状态压掉 $r!$ 倍。若 `SplSkeleton` 报告标签跳转嵌套 $k > 1$、或某边界活跃度超过 Tier-A 预算阈值、或存在极端不可约子图，后端**直接按 `SplSkeleton.flags` $O(1)$ 路由至 Tier-C SSA 弦图**，零浪费试探！

---

## 5. Flurry DOD 物理映射、复杂度界与 S-Expression `Display` 契约

本节严格遵循 `flurry-dod-programming` 与 `AGENTS.md` §5 规范，给出 `luna_flow_ir` 中 `spl` / `liveness` / `lospre` 模块的零指针扁平 DOD 布局。

### 5.1 后序扁平 `SplSkeleton` SoA 表与 `discrete_tag` 句柄

按**严格后序（Post-Order）**分配 `SplNodeId`，确保所有子节点满足 `child.index() < parent.index()`：
- **Pass 1（自底向上）**与 **SPL-PCSP DP**：简单一趟正序 `for i in 0usize..n`（零递归、零栈溢出！）；
- **Pass 2（自顶向下）**与 **最优解回溯**：简单一趟倒序遍历或固定深度显式栈！

```flurry
use luna_base.ExtraSlice;
use soa_kit.{SoaRecord, SoaVec}
use std.mem.{AllocErr, Allocator, DecideAllocErr, DefaultAllocator, deliver_alloc}
use std.prelude.*;

-- 4B 密集句柄（内建 .invalid = 0xFFFF_FFFF 哨兵，Type.size_of(SplNodeId) == 4usize）
^attrs.layout.base_type(u32)
^attrs.layout.width(32)
^attrs.layout.discrete_tag
pub enum SplNodeId {
    invalid: 0xFFFF_FFFF,
    at: 0..0xFFFF_FFFF,
}

^attrs.layout.base_type(u8)
^attrs.layout.width(8)
^attrs.layout.discrete_tag
pub enum SplNodeKind {
    atom_eps = 0,       -- A_epsilon: (S -> T)
    atom_break = 1,     -- A_break: (S -> B)
    atom_continue = 2,  -- A_continue: (S -> C)
    atom_return = 3,    -- A_return / !E 早退: (S -> R), L(R) = ∅
    series = 4,         -- H1 ⊗ H2
    parallel = 5,       -- H1 ⊕ H2（n 路 Gamma 自动左折叠，无需变长节点！）
    loop_while = 6,     -- H1^*（含入口跳过边 S -> T）
    loop_theta = 7,     -- RVSDG do-while 尾控制（无 S -> T 边）
}

-- 1B 紧致结构摘要标志（O(1) 决定是否可剪枝 B/C 维及是否适配 Tier-A SPL-DP）
^attrs.packed.bit
pub struct SplNodeFlags {
    pub reach_t: bool,
    pub reach_b: bool,
    pub reach_c: bool,
    pub is_cold: bool,
    pub has_labeled_jump: bool,
    pub _reserved: u3,
}

-- 热区 SoA 行：1B kind + 1B flags + 2B loop_depth + 4B lhs + 4B rhs + 4B flow_anchor + 4B freq_q8 = 20B/行
-- 后序不变量：lhs < self 且 rhs < self（叶节点 lhs/rhs 为 null，4B niche）
pub struct SplHotRow {
    pub kind: SplNodeKind,
    pub flags: SplNodeFlags,
    pub loop_depth: u16,
    pub lhs: ?SplNodeId,
    pub rhs: ?SplNodeId,
    pub flow_anchor: FlowNodeId, -- 锚定回 FlowIR 的 Simple/Gamma/Theta/Handle 节点
    pub freq_q8: u32,            -- 定点执行频次（Q24.8，规避浮点非确定性）
}
derive Clone, Copy, Eq, Debug, SoaRecord for SplHotRow;

-- 每个 SPL 节点 4 个区分顶点的本地顶点索引映射（供 PCSP / LOSPRE O(1) 查 w_V 与 Pressure）
pub struct SplBoundaryRow {
    pub v_s: u32,
    pub v_t: u32,
    pub v_b: u32,
    pub v_c: u32,
}
derive Clone, Copy, Eq, Debug, SoaRecord for SplBoundaryRow;

-- 统一错误类型（PascalCaseErr + PascalCase 变体）
pub enum SplErr {
    InvalidPostOrder,
    BreakDepthExceeded,
    DomainTooLarge,
    CandidateBudgetExceeded,
    IrreducibleFallbackRequired,
}
derive Clone, Copy, Eq, Debug for SplErr;

-- 冻结的 SPL 骨架容器（流经 FlowIR -> MachIR 零重复解析；不实现 AsCell，按列拆分 spec fn 视图）
pub struct SplSkeleton
where
    .A: Type = DefaultAllocator,
    requires A :- Allocator,
    quote .allocator: lift *A = DefaultAllocator.default,
{
    hot: SoaVec<SplHotRow, .A = A, .allocator = allocator>,
    bounds: SoaVec<SplBoundaryRow, .A = A, .allocator = allocator>,
    pub root: ?SplNodeId = null,
    pub vertex_count: u32 = 0u32,
    pub max_loop_depth: u16 = 0u16,
    pub max_labeled_depth: u8 = 0u8,
    pub tier_a_eligible: bool = true,
}

impl SplSkeleton<.A = A, .allocator = alloc>
where
    A: Type,
    requires A :- Allocator,
    quote alloc: lift *A,
{
    pub spec fn hot_view(*self) -> MemoryView = self.hot.buffer();
    pub spec fn bounds_view(*self) -> MemoryView = self.bounds.buffer();

    pub fn new() -> !DecideAllocErr(alloc) Self = deliver_alloc<alloc>(Self.try_new());

    pub fn try_push_node(*self, row: SplHotRow, b: SplBoundaryRow) -> ![AllocErr, SplErr] SplNodeId {
        self.push_node_alloc(row, b)
    }
}
```

### 5.2 分层零指针位集（Bitset Sizing）与零遍历 DP 竞技场

为彻底避免每节点分配独立 `Vec<u64>`（造成 $O(|G|)$ 次小堆分配与缓存抖动），活跃分析与 LOSPRE 采用**三档定宽位集 + 单块平坦 Slab**：

| 函数活跃变量总数 $|\mathcal{V}|$ | 活跃位集存储形态 | 单节点字节占用 | 关键工程不变量 |
|---|---|---|---|
| $|\mathcal{V}| \le 64$（绝大多数小/中函数） | 寄存器内联 **`u64`**（零间接寻址） | 8 B | 单指令 `|` / `& ~` 完成集合并差，`popcount()` 1 周期得 `Pressure` |
| $65 \le |\mathcal{V}| \le 256$（常规大函数） | 栈/列内联 **`Array<u64, 4usize>`** | 32 B | 编译期展开 4 次字运算（或 1 条 AVX2 `vpor`/`vpandn`），零堆指针 |
| $|\mathcal{V}| > 256$（超大函数） | **单块平坦 `SlabBitset`**（`words: Vec<u64>`，步长 `stride = (n_vars + 63) / 64`，节点 $i$ 切片位于 `[i * stride .. (i + 1) * stride]`） | `8 * stride` B（单次 `try_reserve` 分配！） | 零碎片、连续顺序访存；全函数结束一次性释放 |

**`LospreDpScratch`（零遍历可重置竞技场 + $O(\text{depth})$ 极低内存占用）**：

```flurry
-- 固定二值域 |D| = 2：每节点 DP 表仅 16 个 u64 饱和代价（128 B = 2 条缓存行！）
-- 索引编码：idx = (d_s << 3) | (d_t << 2) | (d_b << 1) | d_c
-- 取 2^56 - 1 确保 Loop 步最多 9 项之和（9 * LOSPRE_INF < 2^60）也绝不溢出 u64！
pub const LOSPRE_INF: u64 = 0x00FF_FFFF_FFFF_FFFFu64;

pub struct LospreDpTable {
    pub costs: Array<u64, 16usize>,
}
derive Clone, Copy, Eq, Debug for LospreDpTable;

-- 回溯决策紧凑编码（16-bit（2B）/节点，远小于完整 DP 表！）
--   * Series: 16 个槽位各存 1 bit (d_M^* ∈ {0, 1}) -> 仅需 1 个 u16！
--   * Loop:   4 个 (d_S, d_T) 组合各存 4 bit (d_S1, d_T1, d_B1, d_C1) -> 同样仅需 1 个 u16！
pub struct LospreTraceRow {
    pub choice_bits: u16,
}
derive Clone, Copy, Eq, Debug for LospreTraceRow;

pub struct LospreDpScratch
where
    .A: Type = DefaultAllocator,
    requires A :- Allocator,
    quote .allocator: lift *A = DefaultAllocator.default,
{
    -- 仅存储后序扫描当前存活子树对应的 DP 表（栈式复用，峰值深度 <= 树高，仅数 KB！）
    tables: Vec<LospreDpTable, .A = A, .allocator = allocator>,
    -- 每个 SPL 节点仅需 2 字节回溯位，10,000 节点仅 20 KB！
    traces: Vec<LospreTraceRow, .A = A, .allocator = allocator>,
    -- 当前候选表达式的压缩位图（Use / Inv / AllowedLive / Anticipable，每节点 4 bit 打包！）
    cand_flags: Vec<u8, .A = A, .allocator = allocator>,
}
```

> **精妙位打包收益**：
> - `LOSPRE_INF = 0x00FF_FFFF_FFFF_FFFFu64`（$< 2^{56}$）保证即便在 Loop 步一次累加 9 项（`Opt[H1] + 4 * w_V + 4 * w_E`）也绝不溢出 `u64`，连饱和加法分支都省掉，单条 `add` + `min` 无分支执行！
> - `Series` 的 16 个二元决策与 `Loop` 的 4 组 4-bit 决策均精确压缩进 **2 字节 `u16` (`LospreTraceRow`)**——处理完一个 10,000 节点的巨型函数，全量回溯记录仅占 **20 KB**（完全常驻 L1d 缓存！），且相邻候选表达式只需调用 `scratch.reset()` O(1) 复用同一块已热身缓冲区！

### 5.3 复杂度、内存界与故障/回退不变量汇总

| 算法 / 阶段 | 精确时间复杂度 | 峰值工作内存 | 硬预算阈值与安全回退不变量 |
|---|---|---|---|
| **SPL 骨架投影**（`FlowIR -> SplSkeleton`） | $O(\|G\|)$ | $36 \cdot \|G\|$ 字节（热行 20B + 边界 16B） | 标签跳转嵌套 $> 3$ 时标记 `SplNodeFlags.has_labeled_jump`，通知下游局部退化 |
| **$O(n)$ 非迭代两遍活跃分析** | $O(\|G\| \cdot \lceil \|\mathcal{V}\|/64 \rceil)$ | $2 \cdot \|G\| \cdot 8 \cdot \text{stride}$ 字节 | 纯确定性无迭代，绝不超时；ZST 与 `StateDomainId` 零压力计入 |
| **单候选 LOSPRE（SPL-PCSP, $\|D\|=2$）** | 严格 $O(64 \cdot \|G\|)$（线性） | $O(\text{depth}(G)\cdot 128\text{B} + \|G\|\cdot 2\text{B})$ | 候选数上限 `128`/函数；`OPT* >= orig_cost` 零修改跳过；写回前包在 `FlowTx`（`impl Linear`）内，任何越界/验证失败 O(1) 回滚 |
| **一般 SPL-PCSP（如 Bank 选择）** | 严格 $O(\|G\| \cdot \|D\|^6)$ | $O(\text{depth}(G)\cdot \|D\|^4 \cdot 8\text{B} + \|G\| \cdot \|D\|^4)$ | 硬门禁 $\|D\| \le 4$；超过则立即返回 `error SplErr.DomainTooLarge` 并走启发式回退 |
| **内存分配安全契约** | 全部表预留先行（`try_reserve`） | 纳入 `BodyIrBudget` 无锁 CAS 记账 | 公开接口严格遵循 `DecideAllocErr(alloc)` + `deliver_alloc<alloc>`，绝不静默丢弃 `AllocErr` |

### 5.4 强制 Lisp 风格 S-Expression `Display` 契约（`AGENTS.md` §5）

对齐 `compiler-neo/iir/src/display.fl`，`SplSkeleton` 与 LOSPRE 放置结果必须提供携带上下文的确定性 Lisp S-Expression `Display` 适配器，便于快照回归与中后端交接审计：

```flurry
use builtin.fmt.{ByteWriter, Display}

pub struct SplSkeletonDisplay {
    pub skel: *SplSkeleton<>,
    pub pressure: ?*PressureMap<>,
}

impl Display for SplSkeletonDisplay {
    fn fmt(*self, output: *W, comptime .format: str = "") -> !W.Err void
    where W :- ByteWriter
    {
        write_spl_sexpr(self.skel.*, self.pressure.*, output)
    }
}
```

**规范 S-Expression 输出格式示例**：

```lisp
(spl-skeleton (nodes 7) (max-loop-depth 1) (max-labeled-depth 1) (tier-a-eligible true)
  (loop-theta s6 (anchor n3) (depth 1) (freq-q8 25600) (bounds (S 0) (T 1) (B 2) (C 3))
    (series s5 (bounds (S 4) (T 7) (B 5) (C 6))
      (atom-eps s0 (anchor n10) (pressure (gpr 6) (vec 2)) (lospre (live 1) (compute-on-entry true)))
      (parallel s4 (anchor n12) (bounds (S 8) (T 7) (B 5) (C 6))
        (atom-eps s1 (anchor n13) (pressure (gpr 7) (vec 2)))
        (atom-break s2 (anchor n14) (cold true) (pressure (gpr 5) (vec 0)))))))
```

> **审计检查点**：① 后序节点 ID 稳定单调；② `(bounds (S ...) (T ...) (B ...) (C ...))` 精确反映四个区分顶点归并关系，方便单元测试直接校验 SPL 构造与 LOSPRE 边放置正确性；③ `(tier-a-eligible true|false)` 显式宣告是否满足 `MachIR` Tier-A SPL-DP 入口不变量。
