# Tensor 代数与静态融合合成

**语言：** [English](../../../../docs/program-synthesis/tensor-algebra.md) · 简体中文

## Intro

静态形状张量程序在编译时就已完全确定每一个张量与算子的阶数（rank）和各维尺寸，在运行时则围绕这些确定形状的数据执行逐元素映射、广播、转置、维度重塑、轴向归约与张量收缩（含矩阵乘法）。如果编译器按照源码中的逐算子边界机械降码，每一个中间算子都会分配、填充并写回一整块完整的中间张量缓冲区——不仅浪费内存带宽与缓存容量，还把本可在单个寄存器累加循环内完成的算子链强行打断为多次内存往返。

**本章的核心契约是：先在编译期严格确立形状合法性与纯度前提，再将多层静态张量代数算子归约为语义等价的融合内核；任何无法证明语义等价、缺乏算术结合律授权或超出搜索预算的候选方案，必须无条件回退至合法的基准实现。**

本文系统定义静态 `Tensor` 代数的形状算子与静态合法性契约、纯值 DAG IR、经形式化守卫的融合重写律（`TF-R1` .. `TF-R7`）、矩阵链收缩代价模型、双层等价核验与 `Unknown` 安全回退边界，并与[静态形状的张量加法](../comptime/static-shaped-tensors.md)、[运行时纯度](../resource-management/runtime-purity.md)、[BitVec 代数](bitvec-algebra.md)以及[Pipeline Projection](../pipeline-projection/index.md)保持清晰衔接。

---

## 三层生态反膨胀与 Normal-Form 边界

在 Flurry 的整体架构中，静态张量代数严格遵守两项防膨胀与类型一致性底线：

### 1. 内置包严格去驱动化（Tier 1 / Tier 2 / Tier 3 清晰分层）

任何具体的 BLAS、cuBLAS、CUDA、ROCm、WebGPU、MKL 或自动微分运行时后端**均不得进入** `builtin`、`meta`、`build`、`attrs`、`std`、`verification` 这六个内置包。各生态层级的职责边界划分如下：

| 生态层级 | 归属位置 | 负责职责 | 明确禁止内容 |
|---|---|---|---|
| **Tier 1（编译器与内置包）** | `luna`（`bitvec_opt::tensor_fusion`）及六个内置包 | 编译期静态形状代数、纯张量 DAG IR、可验证融合重写、`^attrs.compilation.pipeline` 投影接口 | 任何具体 GPU/BLAS 驱动、设备队列、厂商内核或 AD 运行时 |
| **Tier 2（领域协议包）** | `tensor_protocol` 等领域协议包 | 统一的张量存储接口、设备投影回调、跨后端张量契约 | 硬编码单一厂商闭源驱动逻辑 |
| **Tier 3（生态后端包）** | CUDA / ROCm / WebGPU / CPU BLAS 生态包 | 硬件专属内存管理、指令选择、共享内存分块与运行时调度 | 反向修改核心语言类型相等或绕过纯度门禁 |

### 2. Normal-Form 头不自动展开

依据 Flurry 类型身份与范式规则，`Tensor<T, ...dims>` 作为 normal-form 类型头，**绝不**因函数体实现或类型别名而自动展开等同于标量 `T`。

- 零阶张量 `Tensor<T, .dims = []>` 与标量 `T` 在类型系统中属于不同类型；
- 两者之间始终通过显式、名义化的转换接口衔接（例如 `from_scalar` / `into_scalar` 或显式标量广播协议）；
- 核心类型系统**绝不**为 `Tensor` 设立“零阶自动退化为标量”的特判相等规则。

---

## 静态形状代数

### 形状定义与行优先步长

设张量形状 $S = [d_0, d_1, \dots, d_{r-1}]$ 为编译期确定的非负整数列表，其中：

- $r = \mathrm{rank}(S)$ 为张量的**阶数**；
- 每一个维度尺寸都必须满足严格正性 $d_i > 0$；
- 空列表 $S = []$ 表示零阶标量张量，其逻辑元素总数按空积约定为 $\prod_{i=0}^{-1} d_i = 1$。

在标准连续行优先（row-major）存储布局下，第 $k$ 轴的步长（stride）定义为：

$$
\text{stride}_k(S) = \prod_{j=k+1}^{r-1} d_j, \qquad \text{stride}_{r-1}(S) = 1
$$

多维索引坐标 $(i_0, i_1, \dots, i_{r-1})$（满足 $0 \le i_k < d_k$）对应的一维扁平偏移唯一确定为 $\sum_{k=0}^{r-1} i_k \cdot \text{stride}_k(S)$。

### 核心形状算子与静态合法性前提

| 算子 | 输入形状 | 静态合法性前提 | 输出形状 |
|---|---|---|---|
| `Map(f, x)` | $S$ | $S$ 全部维度严格为正（$d_i > 0$） | $S$ |
| `ZipMap(f, a, b)` | $S_a, S_b$ | $S_a = S_b$（维度不等时须先经显式 `Broadcast` 对齐） | $S_a$ |
| `Broadcast(x, T)` | $S \to T$ | $\mathrm{rank}(T) \ge \mathrm{rank}(S)$，且右对齐后每一维均满足 $s_i = t_i \lor s_i = 1$ | $T$ |
| `Transpose(perm, x)` | $S$ | `perm` 为 $0 \dots (r-1)$ 的严格双射排列（无重复、无越界、长度等于 $r$） | $[S[\text{perm}_0], \dots, S[\text{perm}_{r-1}]]$ |
| `Reshape(target, x)` | $S \to T$ | $T$ 全维严格为正，且元素总数守恒 $\prod S = \prod T$ | $T$ |
| `Reduce(op, axis, x)` | $S$ | $0 \le \text{axis} < \mathrm{rank}(S)$ | 删除第 `axis` 维后的形状（一维张量归约为零阶 `[]`） |
| `MatMul(a, b)` | $[B_a, m, k], [B_b, k', n]$ | $\mathrm{rank}(S_a) \ge 2$，$\mathrm{rank}(S_b) \ge 2$，内维匹配 $k = k'$，且前置批维 $B_a, B_b$ 可广播为共同批维 $B$ | $[B, m, n]$ |
| `Contract(a, axis_a, b, axis_b)` | $S_a, S_b$ | $0 \le \text{axis}_a < \mathrm{rank}(S_a)$，$0 \le \text{axis}_b < \mathrm{rank}(S_b)$，且收缩轴长度一致 $S_a[\text{axis}_a] = S_b[\text{axis}_b]$ | 删除 `axis_a` 后的 $S_a$ 拼接删除 `axis_b` 后的 $S_b$ |

### 早期静态拒绝诊断

任何违反上述静态形状契约的表达式，在构建张量代数 IR 阶段即刻拒绝，**绝不进入**后续融合优化或代码生成阶段。核心错误分类如下：

| 诊断错误类别 | 典型触发原因 |
|---|---|
| `ShapeMismatch` | `ZipMap` 两侧形状不等，或 `Broadcast` 右对齐维度既不相等也不为 `1` |
| `NonPositiveDimension` | 形状列表中包含 $0$ 或负整数维度 |
| `InvalidRank` | 算子要求的最小阶数未满足（如对一维向量施加 `MatMul`）或指定轴号越界 |
| `InvalidPermutation` | `Transpose` 的排列参数长度不等于阶数、包含重复轴或越界轴 |
| `ReshapeElementCountMismatch` | `Reshape` 目标形状与源形状的元素总乘积不相等 |
| `ContractionAxisMismatch` | `MatMul` 或 `Contract` 对应收缩轴长度不一致 |

---

## 张量代数 IR 与行为边界

编译器在内部模块 `bitvec_opt::tensor_fusion` 中采用有限无环图（DAG）形式的纯静态形状张量 IR（`TensorExpr` / `TensorOp`）。每个节点都携带确定的元素类型、确定的静态形状以及确定的子节点顺序，并实现规范化的 Lisp 风格 S-expression `Display` 输出，便于编译器调试、快照验证与回归比对：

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

张量融合优化**只能作用于已剥离外部副作用的纯值区域**，其入口门槛严格沿用[运行时纯度](../resource-management/runtime-purity.md)与[匹配自动机与位向量合成](matching-automata.md#将值与行为分开)的行为分离原则：

#### 1. 分级纯度门槛（P4+ 与 P5）

- 参与常规逐元素或归约融合的一元映射 `f`、二元映射 `g` 以及归约算子 `op`，必须至少满足 **P4（value-pure）**——即不读写共享可变存储、不产生可观察外部效应；
- 若要执行**改变函数调用次数**的代数变换——例如循环不变量外提、经由 `TF-R2` 将映射推到广播之前（把计算次数从 $\prod T$ 压缩至 $\prod S_x$）或消除死分支——则必须满足更严格的 **P5（total pure，已证终止且无 trap）**，确保减少调用次数不会隐藏原本必然发生的发散或异常。

#### 2. Volatile 与外部内存严格隔离

凡涉及带有 `^attrs.mem.volatile` 标记的存储位置，或指向尚未证明无别名冲突的外部缓冲写回操作时，融合器严禁跨边界重排、合并读取、缓存复写或减少访存次数。

#### 3. 资源、求值次序与安全初始化守恒

消除中间张量缓冲区绝不得跳过源输入表达式的求值次数、参数求值顺序、错误传播路径或 `Once`/`Drop` 资源清理责任；最终结果缓冲的构造必须采用安全初始化模型（例如借助 `MaybeUninit` 逐槽一次性写入，或在融合循环中直接写入已初始化累加器），绝不使用未受检的裸 `undefined` 蒙混过关。

---

## 已验证的代数融合与重写律

以下七条核心重写规则（`TF-R1` .. `TF-R7`）各自绑定显式的形式化前提与结构化证明证书（`TensorJustification`）；只要对应前提无法被静态证实，**严禁应用**该规则：

| 规则编号 | 重写变换 | 形式化前提与语义边界 |
|---|---|---|
| **TF-R1**（`map-map` 融合） | `Map(g, Map(f, x))` $\to$ `Map(g ∘ f, x)` | `f`、`g` 均为纯元素映射（P4+）；彻底消除中间全形状张量，对每个输出坐标保持先 `f` 后 `g` 的单遍计算 |
| **TF-R2**（`broadcast-map` 融合） | `Map(f, Broadcast(x, T))` $\to$ `Broadcast(Map(f, x), T)` | `f` 必须满足 **P5**（确定性、必终止、无 trap 且无观察到的调用次数副作用），且元素总数满足 $\prod S_x < \prod T$；将计算量从 $\prod T$ 降至 $\prod S_x$，零广播物化 |
| **TF-R3**（`transpose` 合并与消去） | `Transpose(p2, Transpose(p1, x))` $\to$ `Transpose(p2 ∘ p1, x)`；当 $p = \text{id}$ 时 `Transpose(id, x)` $\to$ `x` | 排列复合 $(p_2 \circ p_1)[i] = p_1[p_2[i]]$ 恒保持同阶双射性质，纯索引步长重映射，零实际数据搬运 |
| **TF-R4**（`map-reduce` 单遍融合） | `Reduce(op, axis, Map(f, x))` $\to$ `FusedMapReduce(op, axis, f, x)` | `f` 满足 P4+，且严格按原归约轴的递增索引顺序逐元素计算并汇入累加器；**不改变任何归约累加顺序**，因此同时安全适用于精确整数与 IEEE-754 浮点数 |
| **TF-R5**（`zipmap` 虚拟广播与映射吸收） | `ZipMap(h, Broadcast(a, T), b)` $\to$ 单遍虚拟索引 `ZipMap`；吸收叶侧纯 `Map` | 广播输入仅在输出坐标反向投影时将尺寸为 `1` 或缺失的前导轴映射至索引 `0`，绝不分配任何中间扩展缓冲区 |
| **TF-R6**（`reshape` 合并与恒等消去） | `Reshape(s2, Reshape(s1, x))` $\to$ `Reshape(s2, x)`；当 $\text{shape}(x) = s$ 时 `Reshape(s, x)` $\to$ `x` | 在连续行优先视图下 $\prod S = \prod s_1 = \prod s_2$，底层扁平元素序列严格不变 |
| **TF-R7**（收缩结合律与分块代价模型） | `MatMul(MatMul(A, B), C)` $\leftrightarrow$ `MatMul(A, MatMul(B, C))`（按乘加量与中间缓冲代价最小化择优）+ 缓存分块计划 `TileConfig` | **严格算术前提**：仅在元素域满足严格结合律与分配律（如精确整数环、定宽回绕整数环，或获显式结合性代数模式授权）时才允许重排括号；**IEEE-754 浮点默认禁止改变收缩结合顺序** |

### 收缩结合律代价模型与缓存分块（TF-R7）

考虑二维矩阵乘链 $A \in \mathbb{R}^{m \times k}$、$B \in \mathbb{R}^{k \times n}$、$C \in \mathbb{R}^{n \times p}$，两种合法括号顺序的标量乘加操作数（FLOPs）与中间结果缓冲尺寸分别为：

- **左结合 $(AB)C$**：
  $$\text{cost}_L = mkn + mnp, \qquad \text{mem}_L = mn$$
- **右结合 $A(BC)$**：
  $$\text{cost}_R = knp + mkp, \qquad \text{mem}_R = kp$$

例如取非对称维度 $m = 100, k = 10, n = 100, p = 10$：

| 结合顺序 | 乘加操作数（FLOPs） | 中间矩阵元素数 | 说明 |
|---|---|---|---|
| 左结合 $(AB)C$ | $100 \cdot 10 \cdot 100 + 100 \cdot 100 \cdot 10 = 200\,000$ | $100 \cdot 100 = 10\,000$ | 中间矩阵膨胀且计算量高 10 倍 |
| 右结合 $A(BC)$ | $10 \cdot 100 \cdot 10 + 100 \cdot 10 \cdot 10 = 20\,000$ | $10 \cdot 10 = 100$ | 乘加量降为 1/10，中间缓冲降为 1/100 |

决策与分块流程分为三步：

1. **算术域校验**：若元素类型为默认 IEEE-754 浮点（`f32` / `f64`）且未获显式结合性代数前提授权，直接跳过括号重排；
2. **代价比较与签发证书**：当元素域满足结合律且 $\text{cost}_R < \text{cost}_L$（或乘加数相等而 $\text{mem}_R < \text{mem}_L$）时，重写器签发携带明确代价对比依据的结合律重写证书；
3. **静态缓存分块（`TileConfig`）**：进一步结合目标缓存容量计算静态分块因子 `(tile_m, tile_n, tile_k)`，确保分块覆盖全部边界尾部且在需要时严格维持沿收缩轴的累加顺序不变。

---

## 等价验证与 `Unknown` 安全回退

张量合成器对每一次候选融合计划强制执行**双层核验**，严格兑现“**优化器 `Unknown` 时无条件保留合法基准实现**”的硬契约：

1. **结构与代数证明检查**：
   逐步核验融合证书链上的每一条重写应用——确认每步变换的输入/输出静态形状不变式成立、相关回调的纯度等级达到要求（P4+ 或 P5）、算术结合性标志匹配（精确整数环 vs IEEE-754 浮点），且所有索引与分块边界均无越界风险。
2. **有界差分等价验证**：
   在既定计算预算内，对基准 `TensorExpr` 与融合候选计划进行符号或有界测试集求值比对，验证在合法定义域 $\text{Dom}(P)$ 上，每一个输出坐标 $(i_0, \dots, i_{r-1})$ 都满足定义性与值全等：

$$
\forall x \in \text{Dom}(P), \quad \text{defined}(\text{fused}, x) \land \text{eval}(\text{fused}, x) = \text{eval}(\text{baseline}, x)
$$

3. **安全回退（`FusionOutcome::FallbackBaseline`）**：
   一旦出现以下四类情形之一，融合器立即中止该候选替换，返回 `FusionOutcome::FallbackBaseline(reason)` 并交付原始未融合的合法基准计划：
   - 重写步数、迭代轮次或表达式图规模超过 `FusionBudget`；
   - 算子包含纯度低于 `P4` 的不透明外部回调，或触碰 `^attrs.mem.volatile` 内存；
   - 浮点收缩尝试触发非结合括号重排，却未获得显式代数结合性前提授权；
   - 结构证明检查或有界差分检验发现任何反例（立即生成 `Counterexample` 诊断并拒绝该候选）。

---

## Flurry 语言接口与正反例

### 正例 1：静态形状广播与单遍融合接口

下面的示例展示了如何在编译期计算静态形状元素总数，定义固定存储大小的 `StaticTensor`，并编写可由编译器自动经 `TF-R1` / `TF-R4` 融合为单遍循环的纯变换-归约函数：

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
pub pure fn sum_scaled(x: StaticTensor<f32, [4, 8]>, scale: f32) -> f32 {
    var acc: f32 = 0.0;
    var i: usize = 0;
    while i < 32 {
        acc = acc + (x.storage[i] * scale + 1.0);
        i = i + 1;
    }
    acc
}
```

### 正例 2：编译期校验静态广播维度兼容性

借助普通 `pure comptime fn`，可以在类型或内核构造前就拦截不合法的广播形状：

```flurry
use builtin.{Integer, bool};
use meta.List;

pub pure comptime fn can_broadcast_tail(src: List<Integer>, dst: List<Integer>) -> bool {
    let sn = src.len();
    let dn = dst.len();
    if sn > dn {
        return false;
    }
    var i: Integer = 0;
    while i < sn {
        let s = src[sn - 1 - i];
        let d = dst[dn - 1 - i];
        if s != d and s != 1 {
            return false;
        }
        i = i + 1;
    }
    true
}
```

当 `can_broadcast_tail([128, 64], [128, 64])` 求值为 `true` 时，融合器可安全应用 `TF-R5` 的虚拟广播索引，绝不物化中间扩展张量；而 `can_broadcast_tail([32], [128, 64])` 在编译期即返回 `false`。

### 正例 3：编译期校验转置双射排列与重塑元素总数守恒

以下两个纯编译期校验函数对应 `Transpose` 与 `Reshape` 的静态形状前提（分别防备 `InvalidPermutation` 与 `ReshapeElementCountMismatch`）：

```flurry
use builtin.{Integer, bool};
use meta.List;

pub pure comptime fn is_valid_permutation(rank: Integer, perm: List<Integer>) -> bool {
    if perm.len() != rank {
        return false;
    }
    var axis: Integer = 0;
    while axis < rank {
        var found: bool = false;
        var j: Integer = 0;
        while j < rank {
            if perm[j] == axis {
                found = true;
            }
            j = j + 1;
        }
        if not found {
            return false;
        }
        axis = axis + 1;
    }
    true
}

pub pure comptime fn can_reshape(src: List<Integer>, dst: List<Integer>) -> bool {
    var i: Integer = 0;
    while i < dst.len() {
        if dst[i] <= 0 {
            return false;
        }
        i = i + 1;
    }
    shape_count(src) == shape_count(dst)
}
```

凭借这些纯编译期形状谓词，`TF-R3`（连续转置排列复合与恒等消去）和 `TF-R6`（连续重塑合并与恒等消去）都能在零运行时开销下建立完全可验证的静态不变式。

### 与 `pipeline-projection` 的边界衔接

当静态张量核函数需要投射至 GPU（如 CUDA）或专用神经网络/矩阵加速器执行时：

1. 开发者在内核声明处附加 `^attrs.compilation.pipeline` 体系下的投影属性（例如 `^cuda.global` 或 Tier 2 协议提供的张量投影属性）；
2. 编译器中端的 `tensor_fusion` 首先在设备无关的通用 IR 层完成静态形状校验、纯度门禁检查与代数融合化简；
3. 随后，宿主侧的 pipeline 回调通过 `meta.compilation.IIR` 受控句柄与 `meta.runtime.invoke` 将融合后的 IR 交付给 Tier 2 `tensor_protocol` 与目标后端，完成硬件专属的指令选择、共享内存分块与设备代码生成。

这种双层解耦确保了编译器的张量代数合成层始终保持硬件无关，绝不与具体 GPU 厂商的驱动或指令集耦合。

### 负例（禁止误用与编译期拒绝）

以下三类典型反例明确划定了形状合法性、浮点精确性与内存可见性的红线：

1. **不相容广播形状（静态 `ShapeMismatch` 拒绝）**：
   尝试将形状 `[128, 64]` 与 `[32]` 对齐广播时，按右对齐比较末维得到 `64 != 32` 且两者均不为 `1`，编译期在 IR 构建阶段立即报 `ShapeMismatch`，不会推迟到运行时越界崩溃。
2. **IEEE-754 浮点静默重结合（禁止未经授权触发 `TF-R7`）**：
   对元素类型为 `f32` 或 `f64` 的矩阵链 `(A @ B) @ C`，由于浮点加法与乘法不满足严格结合律（可能引入舍入误差差异，甚至使原本不溢出的中间结果发生上溢或下溢），融合器默认**禁止**将其重排为 `A @ (B @ C)`，必须保留源码括号规定的收缩顺序。
3. **Volatile 内存读取融合（禁止触发 `TF-R2` 减少访存次数）**：
   读取带有 `^attrs.mem.volatile` 修饰的硬件映射缓冲属于 **P0**（每次读取本身都是不可消除的外部观察事件）；融合器严禁借助 `TF-R2` 将其外提至广播之前、减少读取次数或消除表面上“重复”的加载操作。

```flurry
-- 概念反例示意：含 volatile 读的映射不满足 P5，不得通过 TF-R2 合并读取次数
unsafe fn read_volatile_bias(reg: *u32) -> u32 {
    -- 若 reg 为 ^attrs.mem.volatile 设备寄存器映射，每次读取皆具可观察副作用，
    -- 任何张量映射/广播融合都必须保持精确的读取次数或直接回退至基准执行。
    reg.*
}
```

### 规则应用边界与纯度速查矩阵

| 重写规则 | 最低纯度要求 | 是否改变算子调用次数 | IEEE-754 浮点默认允许 | 典型安全回退触发原因 |
|---|---|---|---|---|
| **TF-R1**（`map-map`） | P4+ | 否（每元素仍先 `f` 后 `g`） | **是** | 回调含外部可变状态读写或 `volatile` 访问 |
| **TF-R2**（`broadcast-map`） | **P5**（必终止且无 trap） | **是**（由 $\prod T$ 缩减为 $\prod S_x$） | **是**（仅在满足 P5 时） | 回调仅满足 P4（可能发散/trap）或为 P0 `volatile` |
| **TF-R3**（`transpose` 合并/消去） | 纯索引视图 | 否 | **是** | 排列非双射（早在 IR 构建期即报 `InvalidPermutation`） |
| **TF-R4**（`map-reduce`） | P4+ | 否（严格保原轴顺序） | **是** | 归约算子含非纯副作用或要求改写累加顺序 |
| **TF-R5**（`zipmap` 虚拟广播） | P4+ | 否 | **是** | 形状不兼容（报 `ShapeMismatch`）或叶侧回调非纯 |
| **TF-R6**（`reshape` 合并/消去） | 连续行优先视图 | 否 | **是** | 非连续步长视图且未先物化，或元素总数不等 |
| **TF-R7**（收缩结合律 + 分块） | P4+ + **严格结合律域** | 改变中间乘加总量 | **否**（默认禁止重排括号） | 浮点未授权结合性、超 `FusionBudget` 或差分发现反例 |

### 端到端融合与回退验收清单

任何 `tensor_fusion` 规则扩展或代价模型调整均须通过以下验收检查：

1. **形状拒绝完备性**：所有六类非法形状（`ShapeMismatch`、`NonPositiveDimension`、`InvalidRank`、`InvalidPermutation`、`ReshapeElementCountMismatch`、`ContractionAxisMismatch`）在 IR 构建阶段即准确诊断，绝不泄漏至优化器或后端；
2. **浮点位级保真**：在默认 IEEE-754 模式下，`TF-R1` 与 `TF-R4` 产出的结果与未融合基准逐位一致，且 `TF-R7` 绝不静默重排 `f32`/`f64` 矩阵链的括号顺序；
3. **零中间缓冲与安全初始化**：融合生成的循环不分配多余中间张量，也不引入未受检裸 `undefined` 读取；
4. **`Unknown` 与预算截断安全**：当 `FusionBudget` 设为极小值或输入包含低纯度算子时，始终返回 `FusionOutcome::FallbackBaseline` 并产出合法、与基准完全等价的代码。

### 跨章语义分工速查

| 关联章节 | 负责的语义层 | 与本章 `tensor-algebra.md` 的边界 |
|---|---|---|
| [静态形状的张量加法](../comptime/static-shaped-tensors.md) | 编译时静态形状类型构造与普通泛型算法示例 | 本章在其之上定义通用张量代数 DAG IR 与可验证融合重写律 |
| [运行时纯度](../resource-management/runtime-purity.md) | P0..P5 纯度等级与可观察副作用边界 | 本章消费 P4+ 与 P5 门禁，绝不放宽或自造纯度豁免 |
| [BitVec 代数](bitvec-algebra.md) | 有限位向量映射、基准降码与反例核验协议 | 本章沿用相同的“基准保底 + 有界核验 + `Unknown` 回退”契约 |
| [Pipeline Projection](../pipeline-projection/index.md) | 投影声明、受控 IR handle 与宿主后端产物交付 | 本章在设备无关层完成融合，硬件专属调度与驱动由 Tier 2/3 承接 |
