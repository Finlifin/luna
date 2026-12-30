# 代数

## ALG-031 · 精确卷积与任意长度十进制乘法

在 998244353、1004535809、469762049 三个素域中分别做 Montgomery NTT，
用编译期生成的单位根表和四路 SIMD 蝶形，再用 u128 Garner 重构有符号结果。
单次变换最长 2²¹，较长输入按至多 2²⁰ 项分块，相乘后重叠相加。
用 1048577 项等差序列乘以 1 − x，逐个验证全部 1048578 个系数，覆盖满长变换和块边界。

`CosetDomain.new(n, shift)` 在 998244353 域中接受非零偏移和 1 到 2²¹ 之间的二次幂。
`point(i)` 返回偏移乘以第 i 次单位根幂，`evaluate` 对次数小于 n 的多项式做正向陪集 NTT，
返回调用者分配器持有的 n 个值。输入按升幂排列，系数必须小于模数，原切片保持不变。

`convolve` 接收 i64 系数，产生 i128 系数。处理可能超出重构范围的输入时，
先拆为有符号的 32 位数位，待所有块累加和符号抵消完成后，再检查系数绝对值
是否超过 10²⁶。越界报告 `CoefficientRange`。`multiply` 按九位一组读取
带可选符号的十进制文本，完成进位后输出规范化结果，拒绝空串和非数字字符。

金值取 `[3,-2,1,4,-1]` 与 `[2,-3,-1,2]` 的卷积。将系数
`[6,-13,5,13,-19,1,9,-2]` 各加 32，以 64 为基数依次追加，最后追加
`123456789012345678 × 987654321098765432` 的末四位十进制数，得到
`1684719244478382896`。随机对拍分别用直接卷积和逐位乘法。

[优化属性复现](../../../issues/0466-local-pipeline-profile-rejected-as-unknown-attribute/README.md)也适用于这里的
`Simd<u64, 4>`。x86 原生执行覆盖向量蝶形，F13 的优化属性仍未通过。

## ALG-032 · 形式幂级数与转置中积

`Series` 在模 998244353 的域上复用 ALG-031 的 Montgomery 蝶形核，最大截断长度 2²⁰。缓冲区按变换宽度一次划分，逆元表线性预处理。逆与指数按牛顿倍增，对数用导数乘逆后积分。平方根和非负整数幂先处理首项零的阶数，再在单位级数上取对数、缩放与指数。模平方根取较小根，未被截断平方决定的高项置零。单次级数操作 O(n log n)。

多点求值按逆序乘积树做转置中积下降，插值用根多项式导数与加权子树合并。n 个采样点接受 1 到 n 个升幂系数，允许重复求值点，插值则拒绝重复。树占用 O(n log n)，总时间 O(n log² n)。500 组随机非整幂长度与 Horner、朴素卷积对照，另测非剩余、零常数、重根、往返和逐点 OOM。

## ALG-033 · 最短递推与远项求值

在模 998244353 的素域上，Berlekamp–Massey 从非空规范剩余序列合成最短递推。
用分母与初始序列乘积的低次项作为分子。Bostan–Mori 每轮同乘分母的符号交替式，
按下标奇偶保留分子项，取分母的偶次项，下标折半。编译期递归 NTT 与运行期
原地 NTT 分别实现这一过程。由 2²³ 变换长度限制，最高阶为 4194303。

对长 2k 的输入，合成耗时 O(k²)，求第 N 项耗时 O(k log k log N)。
短前缀只能确定与该前缀相容的一种延拓。空输入、非规范剩余和超阶分别报告领域错误。
随机模型按汉克尔矩阵秩和直接迭代对拍，另测非二次幂阶、瞬态序列和 u64 最大下标。

金样例初值为 `[1,4,7,13,43,127,328,850]`，零基下标 10¹⁸ 处的值
由独立的四阶伴随矩阵幂算得 `675862766`。对它的小端 u64 表示取 BLAKE3。

## ALG-034 · 教学用有限域多项式分解

`Factorization.factor` 输入 2 至 31 的素数 p 与至多 17 个升幂标准剩余系数，
返回首项系数、互异首一因子和各自重数。拒绝零多项式，非零常数只返回系数。
平方自由分解按导数与公因式分层，导数为零的剩余部分取 p 次根并累计重数。
按 Frobenius 迭代分出各次数，再用 Random 提供的系数作 Cantor–Zassenhaus 等次分裂。
特征二使用迹，奇特征使用幂剩余。每块若连续 96 次未能分裂，返回 Exhausted。

多项式乘除用朴素二次循环。输入次数至多 16，乘积缓冲区容纳 33 个系数。
随机对拍用种子 34 在 2、3、5 三个素域取 500 个六次多项式，独立枚举首一试除式，
以可还原的排序编码比较全部因子和重数。另验互异性、不可约性与回乘，
覆盖特征二零导数、随机源耗尽、无效输入和三种分配器。

## ALG-035 · 小型三元稀疏多项式 Gröbner 基

在 F₅[x,y,z] 上把三个指数打包为带保护位的字节，逐列并行判断整除、选取 LCM。lex、grlex、grevlex 的键各用一次无符号整数比较。Buchberger 的乘积准则和链准则剪去冗余对，其余按 LCM 最小总次数分批，F4 对 S 多项式做符号预处理，补齐移位约化行，再按稀疏主元消元。两个 SoaVec 分别保存行描述符和非零项，按值的稳定视图区分源行、约化行和新主元。结果首一，未做最终极小化。

每个指数最多 127，每行含中间步骤最多 32 项，基最多 16 行，单批最多 16 个非零源行、共 96 行。越界返回 BasisErr。验证器对原生成元和全部 S 多项式重新取余。固定例检查两行以上的消元批次，编译期按 x=y²、y³=1 计算摘要。500 组随机样本用 y=x²/a、x³=ab 和 z²=c 独立代入，比较三种序的完整余项，另测链剪枝、三项行、零理想与上界。

## ALG-039 · Bareiss 行列式与整数标准型

`IntegerMatrix` 支持行主序 i64 或任意精度 BigInt 输入。row、get、factor 的借用
由底层元素缓冲区限定。构造和变换使用调用方的分配器，所有变换从副本开始，
分配失败保留原矩阵。维数乘积必须能以 usize 表示。非方阵行列式和形状不符的乘法
报告 DimensionMismatch，零阶行列式为 1。

Bareiss 消元按列选非零主元，每步用上一个主元整除二阶交叉差。
`hermite` 计算行式 HNF，主元为正，列号严格递增，上方元素在 [0, 主元)。
`smith` 交替执行行列欧几里得消元，若后继子块存在不能整除的元素，
将其所在行加到主元行，再次消元严格减小主元绝对值。两种形式均保留
U、V 与 D，并检查 UAV = D、det U 和 det V 的绝对值为 1 及对应标准型条件。
对 m×n 矩阵，Bareiss 方阵消元 O(n³) 次大整数运算，标准型每次初等变换
O(m+n) 次大整数运算，系数和变换次数可能增长。

Smith 结果可求解单列整数右端。无解返回 null，其余返回特解与整数核基，
全部解为 particular + kernel·z。余核自由秩由 free_rank 给出，factor 保留因子 1。
种子 39 的 500 个三阶矩阵与直接行列式和各阶子式最大公因数比较。
另测超过 384 位的行列式、跳列、零行、长短矩阵、无解和三分配器逐点失败。

## ALG-040 · Sturm 序列与 VCA 实根隔离

`RootSet.from_i64` 与 `from_rationals` 接受升幂整数与 BigRational 系数。
清分母、移除正内容后取多项式与导数的最大公因式，以整除去掉重复因子。
零多项式返回 DomainError，非零常数返回空集。全程使用 BigInt，系数需能精确表示为有理数。
输出按递增排列，每个不同实根出现一次，区间为 (lower / 2ᵉ, upper / 2ᵉ)，e 为 exponent，
宽度小于 2⁻ᵏ。`refine` 只收缩指定区间，保留原值，越界返回 DimensionMismatch。

用正首项绝对值作乘子生成带符号伪余式 Sturm 链。VCA 用齐次 Horner 计算
x = (a + bt) / (2ᵉ(1+t)) 的变换系数并检查变号数。若切点是根，继续二分左半段
直至找到非根切点。显式栈先压右段再压左段，用 Sturm 变号差排除空段、核验隔离和总根数。
每次变换及整链求值各用 O(n²) 次大整数运算，细分次数取决于根间距和目标精度。
精度和移位计数受 usize 及可用内存限制。

`stream().visit()` 通过内联效应逐项交付两个带符号的小端 u32 字切片和共同指数。
构造时同步保留紧凑字表，遍历无需分配。直接内联传递带 allocator 的 BigInt
会触发[运行时依赖环境问题](../../../issues/0449-inlined-effect-retains-original-receiver-environment/README.md)。
种子 40 的 500 组已知根多项式另带重复因子和无实根因子，独立验证顺序和根值。
另测有理重根、近邻根定点收缩、160 位平方根区间与流的逐字一致性，以及逐分配点失败。

## 参考来源

- **ALG-031**：James W. Cooley & John W. Tukey (1965)；John M. Pollard (*Math. Comp.* 1971)；Peter L. Montgomery (*Math. Comp.* 1985)；Harvey L. Garner (1959)。
- **ALG-032**：Richard P. Brent & H. T. Kung, *Fast Algorithms for Manipulating Formal Power Series* (*JACM* 1978)；Alin Bostan, Grégoire Lecerf & Éric Schost, *Tellegen's Principle into Practice* (ISSAC 2003)。
- **ALG-033**：Elwyn R. Berlekamp (1968)；James L. Massey (*IEEE Trans. Inf. Theory* 1969)；Alin Bostan & Ryuhei Mori, *A Simple and Fast Algorithm for Computing the N-th Term of a Linearly Recurrent Sequence* (SOSA 2021)。
- **ALG-034**：David G. Cantor & Hans Zassenhaus, *A New Algorithm for Factoring Polynomials over Finite Fields* (*Math. Comp.* 1981)；Joachim von zur Gathen & Jürgen Gerhard, *Modern Computer Algebra*。
- **ALG-035**：Bruno Buchberger (1965 / EUROSAM 1979)；Jean-Charles Faugère, *A New Efficient Algorithm for Computing Gröbner Bases (F4)* (*J. Pure Appl. Algebra* 1999)。
- **ALG-039**：Erwin H. Bareiss (*Math. Comp.* 1968)；Charles Hermite (1851)；Henry John Stephen Smith (1861)；Henri Cohen, *A Course in Computational Algebraic Number Theory* (1993)。
- **ALG-040**：Jacques Charles François Sturm (1829)；George E. Collins & Alkiviadis G. Akritas, *Polynomial Real Root Isolation Using Descartes' Rule of Signs* (SYMSAC 1976)。
- 汇总表见 [THIRD_PARTY_NOTICES.md](../../../THIRD_PARTY_NOTICES.md#6-grand-challenge-benchmark-suite-testsgrand_challenge)。
