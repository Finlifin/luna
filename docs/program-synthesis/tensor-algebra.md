# Tensor 代数与静态融合合成

## Intro

静态形状张量程序在编译时确定每个算子的阶数与维度，在运行时对数据执行映射、广播、转置、归约与收缩。若按源码中的逐算子边界机械执行，每一步都会构造并写回完整的中间张量缓冲区，浪费带宽与容量。

**先确立编译期形状合法性与纯度前提，再将多层张量代数算子归约为语义等价的融合内核；任何无法证明等价或超出预算的候选，严格回退至合法的基准实现。**

本文定义静态 `Tensor` 代数的形状契约、纯值 IR、等价融合重写律、收缩代价模型与 `Unknown` 安全回退边界，衔接[静态形状的张量加法](../comptime/static-shaped-tensors.md)、[运行时纯度](../resource-management/runtime-purity.md)、[BitVec 代数](bitvec-algebra.md)与[Pipeline Projection](../pipeline-projection/index.md)。

### 三层生态反膨胀与 Normal-Form 边界

1. **内置包严格去驱动化**：任何具体 BLAS、cuBLAS、CUDA、ROCm、WebGPU 或自动微分运行时后端**均不得进入** `builtin`、`meta`、`build`、`attrs`、`std`、`verification` 六个内置包。内置层与编译器合成层（`bitvec_opt::tensor_fusion`）仅提供通用的编译期形状代数、纯张量表达 IR、可验证融合重写与 `^attrs.compilation.pipeline` 投影接口；具体硬件存储与加速内核由 Tier 2 协议包（如 `tensor_protocol`）与 Tier 3 生态包承接。
2. **Normal-Form 头不自动展开**：依据范式规则，`Tensor<T, ...dims>` 作为 normal-form 类型头不因函数体或类型别名自动展开为 `T`。零阶 `Tensor<T, .dims = []>` 与标量 `T` 保持明确的名义转换接口（如 `from_scalar` / `into_scalar` 或显式标量广播协议），不在类型相等层面为 `Tensor` 设立特判规则。

---

## 静态形状代数

设形状 $S = [d_0, d_1, \dots, d_{r-1}]$ 为非负整数列表，其中 $r = |S|$ 为阶数（rank），每一维须满足严格正性 $d_i > 0$（空列表 $[]$ 表示零阶标量，元素总数 $\prod_{i=0}^{r-1} d_i = 1$）。行优先（row-major）步长为：

$$
\text{stride}_k(S) = \prod_{j=k+1}^{r-1} d_j, \qquad \text{stride}_{r-1}(S) = 1
$$

核心形状算子及其静态合法性条件如下：

| 算子 | 输入形状 | 静态合法性前提 | 输出形状 |
|---|---|---|---|
| `Map(f, x)` | $S$ | $S$ 全维正 | $S$ |
| `ZipMap(f, a, b)` | $S_a, S_b$ | $S_a = S_b$（或先经显式 `Broadcast` 对齐） | $S_a$ |
| `Broadcast(x, T)` | $S \to T$ | $\|T\| \ge \|S\|$ 且右对齐每维满足 $s_i = t_i \lor s_i = 1$ | $T$ |
| `Transpose(perm, x)` | $S$ | `perm` 为 $0 \dots (r-1)$ 的严格双射排列 | $[S[\text{perm}_0], \dots, S[\text{perm}_{r-1}]]$ |
| `Reshape(target, x)` | $S \to T$ | $T$ 全维正且 $\prod S = \prod T$ | $T$ |
| `Reduce(op, axis, x)` | $S$ | $0 \le \text{axis} < |S|$ | 删除 `axis` 维后的形状（单维归约为零阶 `[]`） |
| `MatMul(a, b)` | $[B_a, m, k], [B_b, k', n]$ | $|S_a| \ge 2, |S_b| \ge 2, k = k'$，批维可广播为 $B$ | $[B, m, n]$ |
| `Contract(a, axis_a, b, axis_b)` | $S_a, S_b$ | $0 \le \text{axis}_a < |S_a|, 0 \le \text{axis}_b < |S_b|, S_a[\text{axis}_a] = S_b[\text{axis}_b]$ | 删除 `axis_a` 后的 $S_a$ 拼接删除 `axis_b` 后的 $S_b$ |

任何违反形状前提的表达式在构建 IR 阶段立即拒绝（例如 `ShapeMismatch`、`NonPositiveDimension`、`InvalidRank`、`InvalidPermutation`、`ReshapeElementCountMismatch`、`ContractionAxisMismatch`），不进入优化与降码。

---

## 张量代数 IR 与行为边界

编译器在 `bitvec_opt::tensor_fusion` 中使用有限 DAG 形式的纯静态形状张量 IR（`TensorExpr` / `TensorOp`），节点均为显式定型、定形、确定性排序，并提供 Lisp 风格 S-expression `Display` 输出以便调试与回归检查：

```text
(tensor-expr
  (shape (4 8))
  (op (fused-map-reduce
        (reduce sum)
        (axis 2)
        (elem-map (compose (scale 2) (add-const 1)))
        (source "x" (4 8 16)))))
```

### 行为边界与纯度门禁

张量融合仅作用于**已剥离外部副作用的纯值区域**，其入口契约沿用[运行时纯度](../resource-management/runtime-purity.md)与[匹配自动机与位向量合成](matching-automata.md#将值与行为分开)：

1. **纯度门槛**：参与融合的元素映射 `f`、双目映射 `g` 与归约算子 `op` 必须满足至少 **P4（value-pure）** 且不读写共享可变存储；若要执行循环不变量外提、广播前置（降低调用次数）或死分支消去，则要求 **P5（total pure，已证终止且无 trap）**。
2. **Volatile 与外部内存隔离**：涉及 `^attrs.mem.volatile` 位置或未证明无别名的外部缓冲写回时，融合器严禁跨边界重排、合并或消除读写次数。
3. **资源与初始化守恒**：消除中间张量不得跳过原始输入表达式的求值次数、参数顺序、错误传播或 `Once`/`Drop` 清理责任；最终结果缓冲的构造采用安全初始化模型（如 `MaybeUninit` 逐槽一次性写入或融合循环累加），不使用未受检的裸 `undefined`。

---

## 已验证的代数融合与重写律

以下每一条重写规则均附带显式的形式化前提与证明证书（`TensorJustification`）；前提不成立时**禁止应用**该规则。

| 规则编号 | 重写变换 | 形式化前提与语义边界 |
|---|---|---|
| **TF-R1**（`map-map` 融合） | `Map(g, Map(f, x))` $\to$ `Map(g ∘ f, x)` | `f`、`g` 为纯元素映射（P4+）；消除中间全形状张量，对每个输出坐标保持先 `f` 后 `g` 的单遍计算 |
| **TF-R2**（`broadcast-map` 融合） | `Map(f, Broadcast(x, T))` $\to$ `Broadcast(Map(f, x), T)` | `f` 满足 P5（确定性且无观察到的调用次数副作用），且 $\|x\| < \|T\|$；将计算量从 $\prod T$ 压缩至 $\prod S_x$，零广播物化 |
| **TF-R3**（`transpose` 合并与消去） | `Transpose(p2, Transpose(p1, x))` $\to$ `Transpose(p2 ∘ p1, x)`；当 $p = \text{id}$ 时 `Transpose(id, x)` $\to$ `x` | 排列组合 $(p_2 \circ p_1)[i] = p_1[p_2[i]]$ 恒为同阶双射，纯索引重映射，零数据搬运 |
| **TF-R4**（`map-reduce` 单遍融合） | `Reduce(op, axis, Map(f, x))` $\to$ `FusedMapReduce(op, axis, f, x)` | `f` 纯且按原归约轴顺序逐元素融合到累加器中；**不改变归约累加顺序**，因此同时适用于整数与 IEEE-754 浮点 |
| **TF-R5**（`zipmap` 虚拟广播与映射吸收） | `ZipMap(h, Broadcast(a, T), b)` $\to$ 单遍虚拟索引 `ZipMap`；吸收叶侧纯 `Map` | 广播输入仅在索引坐标投影时将维度为 1 或缺失前导轴映射至索引 0，绝不分配中间扩展缓冲 |
| **TF-R6**（`reshape` 合并与恒等消去） | `Reshape(s2, Reshape(s1, x))` $\to$ `Reshape(s2, x)`；当 $\text{shape}(x) = s$ 时 `Reshape(s, x)` $\to$ `x` | 连续行优先视图下 $\prod S = \prod s_1 = \prod s_2$，扁平元素序列严格不变 |
| **TF-R7**（收缩结合律与分块代价模型） | `MatMul(MatMul(A, B), C)` $\leftrightarrow$ `MatMul(A, MatMul(B, C))`（按 FLOPs 与中间缓冲代价最小化选择）+ 缓存分块计划 `TileConfig` | **严格算术前提**：仅在元素域满足严格结合律与分配律（如精确整数环、环上定宽回绕整数或显式授权结合性模式）时允许重排括号；**IEEE-754 浮点默认禁止改变收缩结合顺序** |

### 收缩结合律代价模型（TF-R7）

对于二维矩阵链 $A \in \mathbb{R}^{m \times k}, B \in \mathbb{R}^{k \times n}, C \in \mathbb{R}^{n \times p}$：

- 左结合 $(AB)C$ 的乘加操作数与中间缓冲大小为：
  $$\text{cost}_L = mkn + mnp, \qquad \text{mem}_L = mn$$
- 右结合 $A(BC)$ 的乘加操作数与中间缓冲大小为：
  $$\text{cost}_R = knp + mkp, \qquad \text{mem}_R = kp$$

当元素类型满足结合律且 $\text{cost}_R < \text{cost}_L$（或乘加相同而 $\text{mem}_R < \text{mem}_L$）时，重写器生成带明确代价对比证明的结合律重写证书，并进一步按目标缓存容量计算静态分块因子 `(tile_m, tile_n, tile_k)`（要求分块覆盖全部边界且保持累加顺序不变）。

---

## 等价验证与 `Unknown` 安全回退

合成器对每次候选融合计划执行两层核验，严格遵守“**优化器 `Unknown` 时保留合法基准实现**”的硬契约：

1. **结构与代数证明检查**：逐步校验每个重写步骤的形状不变式、纯度等级、算术结合性标志（精确整数 vs IEEE-754 浮点）及边界无越界条件；
2. **有界差分等价验证**：在预算内对基准 `TensorExpr` 与融合计划进行符号/测试集等价校验，验证每个输出坐标 $(i_0, \dots, i_{r-1})$ 的结果与参考求值严格一致：
   $$
   \forall x \in \text{Dom}(P), \quad \text{defined}(\text{fused}, x) \land \text{eval}(\text{fused}, x) = \text{eval}(\text{baseline}, x)
   $$
3. **安全回退（`Unknown`）**：一旦出现以下任意情形，融合器返回 `FusionOutcome::FallbackBaseline(reason)` 并交付原始未融合的合法基准计划：
   - 步数或重写轮次超过 `FusionBudget`；
   - 算子包含非纯/不透明回调（纯度 $< \text{P4}$）或 `volatile` 访存；
   - 浮点收缩尝试触发非结合重排而未获显式代数前提授权；
   - 差分或证明检查发现任何反例（返回 `Counterexample` 诊断并拒绝该候选）。

---

## Flurry 语言接口与正反例

### 正例：静态形状广播与单遍融合接口

```flurry
use builtin.{Array, Copy, Integer, Type, f32, usize};
use meta.{List, to_usize};

pub pure comptime fn shape_count(dims: List<Integer>) -> Integer {
    let n = dims.len();
    var prod: Integer = 1;
    var i: Integer = 0;
    while i < n {
        prod = prod * dims[i];
        i = i + 1;
    }
    prod
}

pub struct StaticTensor
where
    T: Type,
    dims: List<Integer>,
{
    storage: Array<T, to_usize(shape_count(dims))>,
}

-- 纯元素变换 + 归约：满足 TF-R1 / TF-R4，编译器可融合为单遍循环，零中间 StaticTensor
pub pure fn sum_scaled(x: StaticTensor<f32, [4, 8]>, scale: f32) -> f32
{
    var acc: f32 = 0.0;
    var i: usize = 0;
    while i < 32 {
        acc = acc + (x.storage[i] * scale + 1.0);
        i = i + 1;
    }
    acc
}
```

### 与 `pipeline-projection` 的边界衔接

需要投射至 GPU 或专用加速器的张量内核通过 `^attrs.compilation.pipeline` 标记，由宿主回调经 `meta.compilation.IIR` 与 `meta.runtime.invoke` 交给 Tier 2 `tensor_protocol` 处理；编译器侧的 `tensor_fusion` 在通用 IR 层完成设备无关的代数简化与融合，不耦合具体硬件指令或驱动程序。

### 负例（禁止误用与编译期拒绝）

1. **不相容广播形状**：`[128, 64]` 与 `[32]` 末维 $64 \ne 32$ 且均不为 1，编译期直接报 `ShapeMismatch`。
2. **IEEE-754 浮点静默重结合**：对 `f32`/`f64` 矩阵链 `(A @ B) @ C` 默认禁止执行 `TF-R7` 括号重排，防止舍入误差与溢出边界偏离基准语义。
3. **Volatile 内存读取融合**：读取带 `^attrs.mem.volatile` 的映射缓冲属于 P0，融合器禁止用 `TF-R2` 减少读取次数或消除冗余加载。
