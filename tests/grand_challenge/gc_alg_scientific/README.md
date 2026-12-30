# 科学计算与连续优化

## ALG-041 · 实 Hessenberg 约减与 Francis 隐式双位移

输入为 `DenseView` 的非空实方阵，行列步长以元素为单位，`submatrix` 保留原步长。
`Francis.solve` 按最大绝对值归一化副本，以 Householder 相似变换约减至
上 Hessenberg 形。尾部二阶块的迹和行列式确定双位移多项式，三项向量
引入隆起，依次用三阶和末尾二阶反射消去，左乘每次并行更新相邻两列。
每 16 步尝试一次重复的异常位移。按局部对角元的 1e−14 倍加绝对下限
截断次对角元，最后的一阶或二阶块直接求实根或共轭对。

`eigenvalue` 返回未排序的实、虚部。全局预算只计双步追逐，超限经
`ConvergenceTimeoutErr` 交付。工作区 O(n²)，时间 O(n³ + 追逐次数 × n²)。
未做行列平衡，不保证病态或极端尺度下的相对精度。
种子 41 的 500 个伴随矩阵与 Newton 恒等式对照。三分配器用跨行步长的
四阶块验证共轭对和特征多项式，另测预算、无效视图和零步收缩。
[局部优化属性](../../../issues/0466-local-pipeline-profile-rejected-as-unknown-attribute/README.md) 仍挂起。

## ALG-042 · Golub–Kahan 双对角化与奇异值分解

对非空实矩阵执行双侧 Householder 变换，宽矩阵先转置，最后交换左右因子。
`Svd.solve` 用局部尺度递推判定次对角收缩。普通块采用尾部二阶块的小奇异值
做 Wilkinson 位移，尺度分离时用 Demmel–Kahan 零位移乘积递推避免差分消去。
左右旋转按双路 SIMD 更新两列。工作区 O(m² + n²)，m ≥ n 时显式累计
完整向量所需 O(m²n) 运算，每轮 QR 至多 O((m + n)n)。

`singular_values` 借出未排序的非负奇异值，`u` 和 `v` 按行列返回单个元素，
`pinv` 用调用者指定的绝对截断值计算伪逆元素。`verify_invariants` 检查
两个正交因子的无穷范数偏差和以 max(1, ‖A‖F) 缩放的 Frobenius 重构误差。
精度受输入尺度和双对角化舍入影响，未保证任意矩阵的微小奇异值相对误差。

种子 42 对照 500 个整数矩阵的精确行列式和平方和。另测三分配器矩形矩阵、
宽秩一矩阵的 Moore–Penrose 逆和 1e−20 量级的非零奇异值。
[局部优化属性](../../../issues/0466-local-pipeline-profile-rejected-as-unknown-attribute/README.md) 仍挂起。

## ALG-043 · 4×8 SIMD GEMM 与分块矩阵分解

用 `Blocked.new(limit)` 分配一次工作区。`accumulate` 接受非空 `DenseView`，
计算 C += scale × AB。A、B 分别按 32×32 和 32×64 双精度面板打包。
右面板跨多组行复用，尾块补零，只写有效目标。4×8 微内核使用八个四路累加器。
输入及输出不得与打包面板别名，C 与 A、B 分离且各逻辑元素位置互异。
`panels` 用于检查工作区，仅在下一次工作区操作前借出。

三种分解在行主序实方阵上原地执行，阶数不超过 limit。每轮处理八列。
右看 Cholesky 读取下三角，返回下三角因子。LU 部分选主元并置换整行，
置换向量记录每个新行对应的原行号。QR 显式返回 Q，反射按 I − ZYᵀ
累计，更新 Q 和余下列时复用 GEMM。失败可能保留已完成的部分分解。
时间 O(n³)，除矩阵外的工作区 O(limit + 固定面板大小)。
输入和中间运算应在有限范围内，未做溢出保护或缓存自调优。

种子 43 的 500 个不同尾块对照整数乘加和未写区域。三分配器分别重构
11 阶矩阵并检查 Q 的正交性。另测跨三个打包边界的 33×33×65 乘积及拒绝条件。
[局部优化档位与调度属性](../../../issues/0466-local-pipeline-profile-rejected-as-unknown-attribute/README.md) 仍挂起。

## ALG-044 · 商图最小度排序与超节点 Cholesky

输入 `LowerCsc` 仅存有限实对称矩阵的下三角，每列从对角元开始，行号严格递增。
阶数范围 1 至 65535。`SparseCholesky.analyze` 先求排列，区分活动点和已消去元素。
以邻接点数加上各关联元素的外部点数估算度，截断到剩余顶点数减一。
按原下标打破并列。新元素吸收含所选点的旧元素，保留消去时邻居的位集快照。
符号阶段按快照计数后精确预留 CSC 空间，列元数据用 SoA，最小相邻行是树父节点。
相邻列去掉首行后模式相同就合为一个超节点。列句柄绑定分解实例。

`factor` 先向整个超节点汇入前驱列的更新，再在面板内按相同的行模式消去。
可以替换数值反复分解，只要新模式包含在既有填充结构里。失败后拒绝求解，
直至下一次分解成功。`solve` 在原顺序下读写，提供独立的置换临时数组。
数值阶段与求解都不再分配。分析临时位集 O(n² / 64 + n) 个字，采用全扫描选点，
未做度桶优化。分解存储 O(n + nnz(L))，跨面板更新用二分查列，
稠密最坏时间上界 O(n³ log n)，三角求解 O(nnz(L))。

三分配器对照四环填充，种子 44 构造 500 个已知解的严格对角占优矩阵，
逐项检查解及独立稠密行乘积。另测 67 阶星图跨字边界、非正主元、失败恢复、
重复行和跨对象列句柄拒绝。

## ALG-045 · IC(0) 预处理共轭梯度与重启 GMRES

用 `Krylov.new(n, nnz, method)` 一次性分配工作区。传给 `solve` 的方阵 `Csr`
按行以严格递增的列号存储，`row_values` 借用原系数区，向量化稀疏乘法用
两路 f64 处理相邻非零元及其对应的离散向量元素，再单独处理奇数项。
右端项、系数及输出数组应彼此分离。输出数组初值是初始猜测，失败时可能含最后的迭代值。
`krylov_budget` 直接传递绝对二范数容差和总步数。`on_iteration_residual`
从第零步开始报告。形状错误、非对称、数值失效和预算耗尽分别沿错误行交付。

PCG 要求对称正定，按原下三角稀疏模式求行交集，IC(0) 遇非正主元直接报错。
每步两次矩阵乘，重算真实残差。每步时间和总工作区均为 O(nnz + n)。
GMRES(m) 适用于非对称系统，要求 1 ≤ m ≤ n。Arnoldi 正交化执行两轮修正，
用 Givens 旋转递推残差估计，重启和退出前以真实残差校验。
每周期 O(m nnz + m²n)，工作区 O(mn + m²)。未提供缩放防溢出或病态问题精度保证。

种子 45 的 500 个二阶系统以整数行列式和独立残差复核。四节点环要求
预处理器丢弃填充，另用重启宽度 2 检查跨周期收敛。三分配器得到相同解，
由编译期整数枚举验证。已测试零预算、负主元、不对称和重复列。
SIMD 热路径已运行，[F13 局部优化属性](../../../issues/0466-local-pipeline-profile-rejected-as-unknown-attribute/README.md) 仍挂起。

## ALG-046 · Bluestein Chirp-Z 与二维余弦变换

用 `Bluestein.new(n)` 预计算 n 个相位和长度 m ≥ 2n−1 的最小二次幂循环卷积核。
相位平方先按 2n 取余。复乘用双路 f64，基二蝶形中 8、16、32、64 点的
旋转因子由编译期三角函数计算。`transform` 原地正变换不归一化，逆变换除以 n。
`chirps` 借用计划的相位表。n 范围 1 至 2³¹−1，时间 O(n log n)，空间 O(n)。

`Dct2.new(rows, cols)` 预留两套计划和转置空间。行列上分别以偶延拓和半步相移
实现正交归一的 DCT-II，反向由共轭对称谱重建 DCT-III，中间按 16×16 块转置。
维度分别不超过 2³⁰−1。R×C 变换时间 O(RC log(RC))，空间 O(RC)。
所有变换复用内存，要求输入有限，长度错误在写入前拒绝。结果受 f64 舍入影响。

三分配器检查二维直流分量、能量和往返。种子 46 的 500 个复数输入
逐频点与直接 DFT 对照至小数点后四位，另测 17×3 非整块脉冲的解析系数。
[局部优化属性](../../../issues/0466-local-pipeline-profile-rejected-as-unknown-attribute/README.md) 仍挂起。

## ALG-047 · 自适应 Dormand–Prince 与 Rosenbrock 积分

用 `Integrator.new(n, scheme)` 选择 `.dopri` 或 `.ros2`，以 `Dynamics.component`
逐分量定义向量场。回调应为确定性函数，只读状态与时间。状态写入调用者的独立切片。
`integrate` 从起点向前积分，按初值及每个已接受步骤的分量顺序发送
`on_trajectory_point`。拒绝步消耗预算并保留旧值。步长无法推进、
数值非有限、奇异及预算不足分别报告。容差按每分量新旧绝对值最大者加一缩放。

DOPRI5(4) 使用七次斜率估计和嵌入式四阶误差，工作区 O(n)。
L 稳定 ROS2 沿每个坐标及时间方向分别播种双数，得到完整雅可比和显式时间导数，
两级共享带选主元的 LU，使用一阶嵌入估计，工作区 O(n²)，稠密分解 O(n³)。
可选择单分量阈值。端点跨越时在三次 Hermite 插值上二分定位，
起点等于阈值时立即停止。不保证识别步内多次穿越或相切。

种子 47 的 500 个单步事件对照精确整数多项式，另测反向过零和拒绝后的状态。
两种算法在三分配器上积分带非线性耦合的双分量系统，
对照编译期 `Dual<f64>` 推出的三次函数值与导数，并逐点检查整条轨迹。

## ALG-048 · 两阶段修正单纯形法

`Simplex.solve(program, budget)` 最大化 cᵀx，约束为 Ax ≤ b 且 x ≥ 0。
`LinearProgram` 依次提供行主序矩阵、右端项和目标系数。输入必须有限。
布局错误、超过枢轴预算和数值失败沿错误行交付，均不算作不可行。
解对象持有结果，不借用原始输入。

负右端行先翻转并引入人工列。第一阶段最大化人工量的相反数。
若有残余，松弛列价格给出不可行证书。否则用原松弛列换出零值人工基，
再以原目标定价。基逆由按时间排列的 Eta 列表示，每次用新列替换对应单位列。
最陡边按正检验数平方与方向范数平方之比选择。零步长后固定使用 Bland 最小下标，
比值并列按基变量编号决定。m 行、p 次换基时额外空间 O(mp + m + n)，
保留全部 Eta 列，每次方向重算 O(m(p + 1))。

`verify_invariants(program)` 直接用原矩阵验证三类证据。
最优时检查可行解、非负对偶乘子和目标相等，无界时检查可行基点和改进方向，
不可行时检查非负乘子 y 满足 Aᵀy ≥ 0 且 bᵀy < 0。
采用 f64，枢轴阈值 1e−9，证书容差 1e−7，近退化输入的结论受舍入影响。
种子 48 的 500 个二维问题具有整数顶点，枚举可行格点并独立判断开放方向。
另测三分配器、循环退化例、冗余人工行、非整数最优解和预算耗尽。

## ALG-049 · Mehrotra 原对偶预测校正法

求解 min (xᵀQx)/2 + cᵀx，满足 Ax ≥ b，变量本身无界。输入为行主序矩阵，
Q 为空代表 LP，非空要求调用者保证对称半正定。变量和约束各至少一项。
`Interior.solve` 从零向量及全一的松弛量与乘子开始。以固定稀疏模式装配
Q + Aᵀ diag(z/s) A，用 ALG-044 一次分析，迭代内重新做数值分解。
仿射预测方向和包含二阶乘积的校正方向复用同一次分解，
中心化参数为预期互补度之比的立方。原变量和对偶变量分别按 0.995 比例限制边界步长。

`primal` 借出解，`multiplier` 返回乘子。`verify_invariants` 由原问题重算
原始可行性、驻点残差、正性和逐项互补松弛。各项取绝对容差。
法方程必须正定，秩亏和预算不足均报告错误，不据此判断不可行或无界。
n 变量、m 不等式的模式扫描 O(n²m)，迭代装配 O(nnz(H)m)，
另计 ALG-044 的分解与两次求解。数值阶段复用工作区。

三分配器验证与 ALG-048 同最优点的 LP。种子 49 的 500 个凸二次规划
按整数区间枚举比对，另测耦合二次项、奇异系统和零步预算。

## ALG-050 · 盒约束 L-BFGS-B

由 `Objective.evaluate` 返回目标值并填写梯度。上下界需有限。
`Lbfgsb.new(n, m)` 预留 O(nm + n) 空间，`minimize` 每次清空历史并投影初值。
可通过 `step_slot` 借用最近一次成功运行的历史物理槽。优化过程中不额外分配。
收敛量为 x 与投影后 x − g 的无穷范数差。错误时保留上一接受点或起始投影点。

环形表保留通过曲率检查的位移对。用紧凑秩二更新计算 Hessian 乘积，
沿投影梯度路径逐段精确最小化模型，在广义 Cauchy 点固定活跃变量。
自由变量上的模型由两重循环逆矩阵乘积预处理的投影共轭梯度近似求解，
上限为 min(n, 2m + 1) 步。断点顺序按需扫描，最坏 O(n²(m + 1))，
重建历史因子 O(nm²)。Moré–Thuente 线搜索使用两阶段插值和区间保护，
至多 64 次试探，优先满足强 Wolfe 条件。可行步上界处若方向导数仍为负，
允许只满足充分下降。未保证任意非凸问题都能收敛。

用 ALG-047 双数为 12 维 Rosenbrock 逐坐标求导，验证环形槽覆盖与编译期解。
种子 50 的 500 个带活跃边界或固定分量的二次问题对照整数网格枚举，
另测区间内强 Wolfe 条件、边界截断、预算耗尽和错误边界。

## 参考来源

- **ALG-041**：John G. F. Francis, *The QR Transformation, Part I & II* (*Computer J.* 1961–1962)；Alston S. Householder (1958)；Gene H. Golub & Charles F. Van Loan, *Matrix Computations*。
- **ALG-042**：Gene H. Golub & William Kahan (*J. SIAM Numer. Anal.* 1965)；Gene H. Golub & Christian Reinsch (*Numer. Math.* 1970)；James Demmel & William Kahan, *Accurate Singular Values of Bidiagonal Matrices* (*SIAM J. Sci. Stat. Comput.* 1990)。
- **ALG-043**：Kazushige Goto & Robert A. van de Geijn, *Anatomy of High-Performance Matrix Multiplication* (*ACM TOMS* 2008)；Robert Schreiber & Charles F. Van Loan (WY 表示, *SIAM J. Sci. Stat. Comput.* 1989)。
- **ALG-044**：Patrick R. Amestoy, Timothy A. Davis & Iain S. Duff, *An Approximate Minimum Degree Ordering Algorithm* (*SIAM J. Matrix Anal. Appl.* 1996)；Alan George & Joseph W. H. Liu (1981–1990)；Timothy A. Davis, *Direct Methods for Sparse Linear Systems* (2006)。
- **ALG-045**：Magnus R. Hestenes & Eduard Stiefel (CG, 1952)；J. A. Meijerink & Henk A. van der Vorst (IC(0), *Math. Comp.* 1977)；Youcef Saad & Martin H. Schultz (*SIAM J. Sci. Stat. Comput.* 1986)。
- **ALG-046**：Leo I. Bluestein (*IEEE Trans. Audio Electroacoust.* 1970)；Nasir Ahmed, T. Natarajan & K. R. Rao (*IEEE Trans. Comput.* 1974)；John Makhoul (*IEEE Trans. ASSP* 1980)。
- **ALG-047**：J. R. Dormand & P. J. Prince (*J. Comput. Appl. Math.* 1980)；J. G. Verwer, E. J. Spee, J. G. Blom & W. Hundsdorfer (ROS2, *SIAM J. Sci. Comput.* 1999)；Ernst Hairer & Gerhard Wanner, *Solving Ordinary Differential Equations I & II*。
- **ALG-048**：George B. Dantzig (1953)；J. J. Forrest & Donald Goldfarb (*Math. Program.* 1992)；Robert G. Bland (*Math. Oper. Res.* 1977)。
- **ALG-049**：Sanjay Mehrotra, *On the Implementation of a Primal-Dual Interior Point Method* (*SIAM J. Optim.* 1992)；Stephen J. Wright, *Primal-Dual Interior-Point Methods* (1997)。
- **ALG-050**：Richard H. Byrd, Peihuang Lu, Jorge Nocedal & Ciyou Zhu, *A Limited Memory Algorithm for Bound Constrained Optimization* (*SIAM J. Sci. Comput.* 1995)；Jorge J. Moré & David J. Thuente (*ACM TOMS* 1994)。
- 汇总表见 [THIRD_PARTY_NOTICES.md](../../../THIRD_PARTY_NOTICES.md#6-grand-challenge-benchmark-suite-testsgrand_challenge)。
