# 优先队列与有序集合

## DS-09 · Brodal 合并优先队列

参考 [Brodal 的 Worst-Case Efficient Priority Queues，§4](https://cs.au.dk/~gerth/papers/soda96.pdf)。一个预分配池承载两侧队列，优先级依次比较 u128 权与插入序号，值为 usize。每侧由最小根与可选的第二棵树组成。meld 返回合并后的侧，以序号边界重定向旧句柄。BrodalHandle 通过 quote 和 Id 绑定池，弹出即失效，槽可复用，序号耗尽或池满返回 null。容量至多 2³⁰−1。建池按每点 32 个秩桶初始化，此后无扩容。

采用偏斜的多叉树。三棵等秩树链接升秩，借位时拆出二或三棵子树。根的非最高位维持 2 至 10 个儿子，最高位允许单子，降为非根前先剥离单子。两套 BitVec 记录上下界引导数字，按首个非一位定位进位。另按秩维护 W 和大秩表 V，节点保留所属旧根的潜在违规表。消除违规时交换同秩子树构造兄弟，必要时合成同秩替代父树。每次更新使较小主根至少升一秩或完成归并，弹出时汇合两树，只从根子树与违规表选新最小元。

常数操作的结构步骤设 4096 硬上界，弹出按 4096 × (高度 + 2) 断言。计量对象包括边修改、待处理项与扫描，不含诊断遍历。当前位宽和变体在这些测试上通过，跨任意操作序列的双引导相互作用和 V 长度仍缺独立最坏界证明。4096 步逐项对照线性表，另测 2048 点乱序降键、稳定并列、跨周期回收、两侧重复合并、过期与异池句柄。

## DS-10 · 严格 Fibonacci 堆

按 [Brodal、Lagogiannis 与 Tarjan 的严格 Fibonacci 堆](https://cs.au.dk/~gerth/papers/talg25.pdf)
第 2–6 节维护主动、被动、自由与固定节点。键相同时先插入者优先。
一个 `StrictHeap` 提供左右两个可破坏性合并的队列。`meld` 返回保留的队列，
另一侧立即可复用。较小堆的主动链并入被动链，通过更换代号一次性失效旧角色。
秩记录由上下链接定位，同秩的自由节点和亏损一的固定节点分组，
含重复项的组另串为链。每次角色调整由线性 `Rerank` 保证先退出旧组并恢复归属。
外部 `Decrease` 只能提交到所属实例或显式取消，复用槽位后原票据失效。

构造按容量预留节点、列和秩记录，耗时与空间均为 O(cap)，容量至多 2³¹−1。
插满或累计插入达到 2⁶⁴−2 次后插入返回空。无法跨实例合并。
构造后插入、合并与降键都不再分配，分别最多做 3+2、1+1、6+4 次自由节点和根度修复，
降键另允许一次亏损修复。单次出入组至多计 43 次索引写，
包含秩记录重置和双向邻接更新。自由节点与根度修复各不超过 200 次写，
亏损修复不超过 300 次。三种操作均断言 `steps() <= 4096`。
删除最小值时先把最多三个被动节点激活，再消除亏损，随后每步减少
两倍根度与三倍自由节点数之和，写入上界按 `65536 × (1 + ceil(log₂ n))` 检查。
测试专用的全量结构检查另行调用，检查双向链、父子次序、固定孩子秩与亏损、堆规模和度上界。

种子插入 1 到 32，合并后将 32 降到 0。逐个弹出并按从 1 开始的序号加权求和，
得到 `10912`。另有 4096 步双队列线性扫描对拍和三种修复的定向测试。
满容量判定调用 `is_none()`，泛型分配器上下文直接匹配可选票据仍复现
[可选归属句柄宽度问题](../../../issues/0445-optional-owner-handle-icmp-width-mismatch/README.md)。

## DS-11 · 64 位有序集合

`VebTree` 将最小值保存在簇外，实际存在的簇与摘要树按需分配并复用空槽。
六层编译期特化把 64 位键依次分成两半，最后处理 1 位。
`YFastTrie` 用 X-fast 前缀目录定位分隔键，叶桶用 AVL 树维护。
分裂、重分配和合并会改变目录，所以两种更新都需要处理分配失败。
两者都用 u32 离散句柄，槽号耗尽报告 `InvalidLayout`。
哈希目录查询时间依赖散列分布，删除后容量留作重用。

种子依次插入字节值 0 到 126 和 255 各自重复八次形成的 128 个 u64。
按原下标先删除 32 到 63，再删 0 到 31，最后删 64 到 127。
插入后记录存在的严格前驱，删除后记录存在的严格后继。
以 257 为基数按 u64 回绕追加，得到 `4071891552026672801`。
随机命令同时与独立有序集合对拍。

[递归宽度交付问题](../../../issues/0432-recursive-method-loses-comptime-width/README.md)
记录了位置参数和方法子句的区别。这里用显式子句特化各层。

## DS-12 · 静态 Fusion Tree

对无序 u64 输入排序、去重，自底向上分组，每个内部节点至多四个子树。
保留相邻分隔键最高的不同位。编译期为三个位的 1953 种相对间距求无冲突乘数，
并逐组验证八种赋值的顺序。每层用一次 u128 乘法压缩查询键，再以四个带保护位的
32 位字段并行比较。若查询键在未选位上与分隔键分叉，则从公共前缀修正草图并再次比较。

树高为 O(log₄ n)。支持 rank、select、存在性和严格前驱后继，不支持在线增删。
原生测试枚举全部 41664 种三位位置组合，另用顺序扫描核对每次查询。
金样例按原始顺序查询 20 个键回绕加一后的严格秩，按 21 进制回绕累积
`[16,5,10,14,1,0,6,17,11,3,9,12,2,7,8,15,18,19,13,4]`，得到 `16434291705245735846`。

## DS-13 · 密度自适应 PMA 与 vEB 布局 B 树

`Pma.new()` 建立 u64 有序集合。`set(key,present)` 只在集合改变时返回 true；
`rank` 计算严格小于指定值的元素数，`at` 按秩借出元素。
`storage` 暴露连续物理槽，分段宽度通过 `width` 取得，每段左侧有
`occupancy` 个有效元素。两种借用都用于读取，外部改写会破坏顺序，更新后应重新获取。

槽数为 16 到 2³⁰ 的二次幂，叶段宽度根据容量对数取整。根密度低于四分之一时折半，
高于四分之三时翻倍。内部允许密度沿层高线性变化，叶端为 1/8 到 7/8。
更新选择覆盖所有超限区间的最小重分布区，分段收集到工作缓冲，
在其中移动插入或删除位置，再均分写回。连续批量传输使用四路 u64 SIMD。
扩容先预留各列，缩小时保留底层容量。空间随历史最大容量增长。

上层满二叉搜索树将上半层和各底部子树递归连续排布，用路径位段计算物理位置。
查询跟随预存子偏移和子树最大值，查找 O(log n)，在理想缓存模型下每层递归分块
可连续装入块时，树路径访问 O(1 + log_B n) 个块。整表重排最坏线性；
扩缩还会重新计算布局。未测量硬件缓存未命中率。

种子 13 的 500 步集合操作与四个 64 位字的独立位表对照。另测 12 种树高的布局双射、
2048 个极值附近的连续插入和反向缩容。三分配器与编译期参考核对元素和值 1408。
[F13 优化属性](../../../issues/0466-local-pipeline-profile-rejected-as-unknown-attribute/README.md)仍挂起。

## DS-14 · 自适应基数树

`Art.new()` 接受任意长度的字节串键，包括空键、零字节和另一键的前缀。
`put` 返回原来的可选 u64，`remove` 在缩小节点时可能分配。
`stored_key` 返回键池里的借用切片，插入新键可能使该缓冲区失效。
点查跳过压缩前缀，到达候选终点后一次比较完整前缀；
写入时用代表键确定最长公共前缀，必要时分裂。删除消除无值的一元节点。

三个低容量节点与全宽节点各用独立 SoA 池，句柄高两位编码池类型，低 30 位为池内编号，
保留全一模式使可选句柄也只需四字节。Node4 线性找标签，Node16 用 u8x16 相等掩码，
Node48 用 256 字节目录定位子槽，Node256 直接索引。升级或缩小前预留全部所需容量，
迁移后旧槽进入空闲链。键池采用追加模式，删除不回收字节。固定字母表下，
查找和更新的逻辑工作随键长线性增长，扩容成本按追加摊销。

种子 14 的 500 步与独立整数编码表对照。额外往返两次完整 256 个分支，
逐次校验删除与缩小，覆盖重复槽、不同深度的前缀及误命中的拒绝。
三分配器与编译期公式对照 64 个分支的删除加权值 43680。
[F13 优化属性](../../../issues/0466-local-pipeline-profile-rejected-as-unknown-attribute/README.md)仍挂起。

## DS-15 · 分段几何学习索引

`Pgm.build(keys,epsilon)` 读取至多 2³¹−1 个严格递增 u64，误差半径在 1 到 65535。
每个样本的秩上下浮动 ε 形成两列端点。两条 Andrew 单调链和各自只向右移动的
切点维护所有可行斜率的交集，新样本不可行时结束当前最大分段。使用 i128 有理数
交叉相乘，避免浮点精度丢失。各层以分段首键建立下一层，平铺连续存储。
每个样本每层至多入栈、出栈各一次，每 2ε+1 个样本至少可用水平线覆盖，
因此总构建时间与空间为 O(n)。

`rank` 返回严格小于查询键的个数。从顶层向下预测局部秩，用四路 u64 SIMD 比较和
位掩码校正，每层最多检查 2ε+1 个键。层数 O(log₂ε₊₁ n)，每层耗时随窗口宽度增长。
静态 `FrozenPgm.bake` 在编译期固定每段首点，求可行斜率下界，
只保存定长数组，查询时二分首键后调用相同的窗口定位器。

种子 15 的 500 个随机输入与线性扫描对照，另在 1024 组间距序列上穷举所有点对约束，
核对每段的可行性和最大性。测试覆盖 4096 键多层、全宽间隔、静态表的所有间隙及拒绝输入。
三分配器与编译期枚举核对 64 个查询的秩和 1619。
[F13 优化属性](../../../issues/0466-local-pipeline-profile-rejected-as-unknown-attribute/README.md)仍挂起。

## 参考来源

- **DS-09**：Gerth Stølting Brodal, *Worst-Case Efficient Priority Queues* (SODA 1996)。
- **DS-10**：Gerth Stølting Brodal, George Lagogiannis & Robert Endre Tarjan, *Strict Fibonacci Heaps* (STOC 2012 / *ACM TALG* 2025)。
- **DS-11**：Peter van Emde Boas, *Preserving Order in a Forest in Less Than Logarithmic Time* (FOCS 1975)；Dan E. Willard, *Log-Logarithmic Worst-Case Range Queries Are Possible in Space Θ(N)* (*IPL* 1983)。
- **DS-12**：Michael L. Fredman & Dan E. Willard, *Surpassing the Information Theoretic Bound with Fusion Trees* (*JCSS* 1993)。
- **DS-13**：Alon Itai, Alan G. Konheim & Michael Rodeh, *A Sparse Table Implementation of Priority Queues* (ICALP 1981)；Michael A. Bender, Erik D. Demaine & Martin Farach-Colton, *Cache-Oblivious B-Trees* (FOCS 2000 / *SIAM J. Comput.* 2005)；Harald Prokop, *Cache-Oblivious Algorithms* (MIT 硕士论文, 1999)。
- **DS-14**：Viktor Leis, Alfons Kemper & Thomas Neumann, *The Adaptive Radix Tree: ARTful Indexing for Main-Memory Databases* (ICDE 2013)。
- **DS-15**：Paolo Ferragina & Giorgio Vinciguerra, *The PGM-Index: A Fully-Dynamic Compressed Learned Index with Provable Worst-Case Bounds* (*PVLDB* 2020)；A. M. Andrew, *Another Efficient Algorithm for Convex Hulls in Two Dimensions* (*IPL* 1979)。
- 汇总表见 [THIRD_PARTY_NOTICES.md](../../../THIRD_PARTY_NOTICES.md#6-grand-challenge-benchmark-suite-testsgrand_challenge)。
