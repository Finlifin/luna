# 字符串挑战

各模块的 `run` 都会先验证三种分配器和逐点 OOM，再通过种子固定的
500 步参考模型对拍，返回用于跨架构比较的种子结果。入口还会比较编译期与运行期的 32 字节 BLAKE3 摘要。

## ALG-011 · SA-IS

[独立的测试包 sais](src/alg_011/implementation/package.fl) 提供运行期构造和编译期烘焙。
其他挑战可以直接依赖它，避免引入整个字符串测试包及其反向依赖。

任意字节提升到 1 至 256，额外的终止字符使用 0。离散位置和
`?Suffix` 区分已占槽和空槽。L/S 标记按位存储，LMS 命名后按规模至多减半递归。
运行期在两列的空闲尾部交替写入紧凑文本，复用后缀数组前缀、位图及桶。
编译期从 `str` 的 UTF-8 字节生成静态位置表。参考模型对每个后缀逐字比较并计算秩。

金样例 `mississippi` 的有序后缀起点为
`[10, 7, 4, 1, 0, 9, 8, 6, 3, 5, 2]`。
从长度 11 开始，每步乘 17 再加当前位置，得到 `398009240369682`。

## ALG-012 · 后缀 LCP 与常数时间 RMQ

Kasai 构造相邻后缀的 LCP，以笛卡尔树上的欧拉序把区间最小值转成深度差为 ±1 的查询。
四元素微块用编译期的形状表，组内用 64 位候选掩码，跨组查稀疏表。
参考模型逐字节比较任意一对后缀，覆盖空后缀和相同位置。
金样例 `ababa` 按行以八进制追加包含对角线的上三角查询结果，得到 `5818949923569205312`。

## ALG-013 · 极大重复游程

对两种字母序的 Lyndon 根，分别在反串和原串上用 ALG-012 延伸左右边界。
用最左根和右边界的次序确定唯一输出者，通过内联效应逐段传出。
参考模型枚举区间并检查最小周期和双侧极大性。
金样例 `aabaab` 的三元组（起点、开区间终点、周期）为
`(0,6,3)`、`(0,2,1)` 和 `(3,5,1)`。
每个区间在第 `6 * start + end - 2` 个两位槽记录周期，得到 `4398046511873`。

## ALG-014 · Duval 与双向 Lyndon 数组

`Factors` 和 `for_each_factor` 按 Unicode 标量比较，借用输入的 UTF-8 子串。
`minimum_rotation` 返回最早最小旋转的字节偏移，空串返回 0。
`LyndonArray` 则为任意字节序列建立索引。由后缀数组、Kasai LCP 和前缀祖先栈
生成正反字母序下的后缀秩，再跳过已计算的区间，得到每个位置的最长 Lyndon 前缀长度。
反序仅翻转字母表，真前缀始终更小。

金样例 `banana` 从长度 6 开始，以八进制逐位追加每个位置的正反向长度、
因子 `b / an / an / a` 的长度和最小旋转偏移 5，得到 `13872076654154893`。
参考模型枚举前缀和旋转，直接按定义比较。

## ALG-015 · 动态 Aho–Corasick 与静态 DFA

模式数量的每个置位对应一张已构建的自动机。插入时先构建需要合并的尾部，
成功后才发布，新表分配失败则恢复原字节区与边界。每个字节在同一层最多参与一次重建，
这是摊还界。按实际出现的字节压缩列，缺失字节直接回根。节点的跳转基址和命中数与
构建时的失败链接分列存储。每组最多有 `0xFFFF_FFFF` 个状态，超限报告 `InvalidLayout`。

同一 `Compile` 协议的编译期实现从前缀集合烘焙扁平表。
对模式 `["a","ba","aba","a"]` 和文本 `ababaxba`，保留重复模式和重叠命中，
各项分别命中 4、3、2、4 次，合计 13。空模式在每个边界匹配一次。

## ALG-016 · Myers 位并行编辑距离

按 `W` 切分模式，每个文本字节在各块间传播进位和水平差分。
全局与半全局模式分别为首行递增和全零，后者在最优距离相同时选最早终点。
保存差分位平面以回溯路径，再逐个操作重放，核对输入消耗和付费编辑次数。
标量 Wagner–Fischer 模型独立检查距离。另测跨越 256 位字界的输入。

`kitten` 对 `xxsitting` 的全局距离为 5，最优子串距离为 2，最早终点为 8。
取 `5 * 1000000 + 2 * 1000 + 8` 得到 `5002008`。
`WIDTHS` 目前实例化 31、64、128 和 256。受
[符号宽度诊断](../../../issues/0434-symbolic-width-bitvec-mistyped-as-i32/README.md)和
[子句值交付](../../../issues/0433-allocator-method-width-argument-becomes-zero/README.md)影响，宽度为必填编译期位置参数，
额外位宽需要先加入列表。

## ALG-017 · 最少因子 LZ77 分解

从 ALG-012 保存的后缀秩还原 ALG-011 的后缀序。单调栈在每个后缀两侧分别寻找
最近的较小起点，比较这两个候选的 LCP 就得到最长历史匹配（LPF）。
允许向前复制时源区间与目标重叠。每个位置能到达的终点是连续区间，
按位置顺序给首次到达的终点记录前驱，每条前驱边只写一次。
逆向回溯得到按列存储的最少因子序列。字面量和引用都按一个因子计费。

金样例 `abracadabra` 需要 8 个因子，LPF 为 `[0,0,0,1,0,1,0,4,3,2,1]`。
最低四位存因子数，此后每四位按起点递增存储 LPF，得到 `20014564442120`。
参考实现尝试所有历史起点和合法长度，直接松弛每条边。
运行时还检查覆盖连续、来源合法和逐字节还原。

## ALG-018 · BWT、Move-to-Front 和 RLE0

分块后以 SA-IS 生成带隐含终止符的 BWT。用 Fenwick 树维护 MTF 位置，
对连续零秩编码，解码时检查大小上限和码字，再用 LF 链复原并核对原文 CRC32C。
流式接口通过效应交付已完成的块。损坏的块不会撤回已交付的前缀。

`banana` 主行号为 4，删除终止符后得到 `annbaa`，编码字节为
`[98,111,0,100,3,0]`。从 4 开始，每步乘 257 再加字节值和 1，得到
`1264030184806722`。另测 33001 字节的跨块回放与截断、异常转义和校验错误。

## ALG-019 · Re-Pair 和压缩态子串比较

位置链、相邻对出现链和频率桶支持局部替换。最高频按重叠计数，平频选最近挂入桶的对，
从左到右执行互不重叠的替换。只有两处且重叠的对不能产生可复用规则。
初始按字节分组，以后每轮新邻接对都含新符号，用带轮次标记的直接寻址表定位。
每次替换至少删除一个位置。残余符号两两合成平衡顶层，所有规则仅引用更早的符号。

每个分支保存长度、257 的长度次幂及模 `2^61 - 1` 的多项式指纹。
任意区间通过两次前缀下降和一次快速幂求值，无需展开原文，时间为 O(树高 + log 区间长度)。
`same` 比较长度及指纹，仍有碰撞可能。窗口携带所属文法的运行时依赖，
[拒绝例](reject/alg_019/src/main.fl) 验证了即使内容相同也不能跨文法使用。

金样例 `abcabcabcabc` 从 0 开始逐字节乘 257、加字节值及 1、再取模，得到
`1231737807250828375`。穷举长度 0 到 11 的二进制串检查每轮规则和终态。
随机模型直接按字节比较区间，并独立按 u128 取余计算指纹。

## ALG-020 · 回文划分与奇偶计数

复用 DS-28 的后缀等差链，在每个前缀上求最少段数和前驱，并分别计算
划分为偶数段和奇数段的全部方案数。空串有一种零段划分。并列时取最小的
末段起点。输入按字节处理，切点是字节偏移，非零模数默认取 1000000007。

`abacdcabbaababab` 对 97 取模，最少 5 段，偶数段和奇数段方案分别为 73 和 23，
内部切点为 `[1,8,9,11]`。先后追加段数、两个计数和切点，以 257 为基数得到
`1522628699095938`。另用直接枚举验证长度不超过 8 的全部二进制串。

各项金值都用独立模型计算，再用系统 libblake3 对小端 u64 的 8 个字节求摘要。

## 参考来源

- **ALG-011**：Ge Nong, Sen Zhang & Wai Hong Chan, *Two Efficient Algorithms for Linear Time Suffix Array Construction* (DCC 2009 / *IEEE Trans. Comput.* 2011)。
- **ALG-012**：Toru Kasai, Gunho Lee, Hiroki Arimura, Setsuo Arikawa & Kunsoo Park (CPM 2001)；Johannes Fischer & Volker Heun, *Space-Efficient Preprocessing Schemes for Range Minimum Queries on Static Arrays* (*SIAM J. Comput.* 2011)。
- **ALG-013**：Hideo Bannai, Tomohiro I, Shunsuke Inenaga, Yuto Nakashima, Masayuki Takeda & Kazuya Tsuruta, *The "Runs" Theorem* (SODA 2015 / *SIAM J. Comput.* 2017)；Roman Kolpakov & Gregory Kucherov (FOCS 1999)。
- **ALG-014**：Jean-Pierre Duval, *Factorizing Words over an Ordered Alphabet* (*J. Algorithms* 1983)；Frantisek Franek, A. S. M. Sohidull Islam, M. Sohel Rahman & William F. Smyth (Lyndon arrays, PSC 2016)；Hideo Bannai et al. (SODA 2015)。
- **ALG-015**：Alfred V. Aho & Margaret J. Corasick, *Efficient String Matching: An Aid to Bibliographic Search* (*CACM* 1975)；Jon Louis Bentley & James B. Saxe, *Decomposable Searching Problems I* (*J. Algorithms* 1980)。
- **ALG-016**：Gene Myers, *A Fast Bit-Vector Algorithm for Approximate String Matching Based on Dynamic Programming* (*JACM* 1999)；Robert A. Wagner & Michael J. Fischer (*JACM* 1974)。
- **ALG-017**：Jacob Ziv & Abraham Lempel (*IEEE Trans. Inf. Theory* 1977)；Maxime Crochemore & Lucian Ilie, *Computing Longest Previous Factor in Linear Time and Applications* (*IPL* 2008)。
- **ALG-018**：Michael Burrows & David J. Wheeler (DEC SRC TR 124, 1994)；Jon Louis Bentley, Daniel D. Sleator, Robert Endre Tarjan & Victor K. Wei (MTF, *CACM* 1986)；Peter M. Fenwick (*SPE* 1994)。
- **ALG-019**：N. Jesper Larsson & Alistair Moffat, *Off-Line Dictionary-Based Compression* (DCC 1999 / *Proc. IEEE* 2000)；Richard M. Karp & Michael O. Rabin (*IBM J. R&D* 1987)。
- **ALG-020**：Gabriele Fici, Travis Gagie, Juha Kärkkäinen & Dominik Kempa (*JDA* 2014)；Tomohiro I, Shiho Sugimoto, Shunsuke Inenaga, Hideo Bannai & Masayuki Takeda (CPM 2014)；Mikhail Rubinchik & Arseny M. Shur (Eertree, 2015/2018)。
- 汇总表见 [THIRD_PARTY_NOTICES.md](../../../THIRD_PARTY_NOTICES.md#6-grand-challenge-benchmark-suite-testsgrand_challenge)。
