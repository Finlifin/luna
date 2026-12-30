# 简洁索引与字符串结构

## DS-23 · 小波矩阵

对 u32 值按序去重并编码。每层按四个位置一组，用 SIMD 提取位掩码，
再用编译期生成的 16 种排列稳定划分。位平面和计数都按层连续存储，
每 512 位记录全局前缀和，每 64 位记录块内前缀和。
`plane` 返回借用本层的只读窗口。位置、出现序号、顺序统计量均从 0 开始，
所有区间为左闭右开，前驱和后继严格小于或大于给定值。

第 k 小、矩形计数、前驱、后继和 rank 耗时 O(log σ)。select 反向逐层二分超块，
耗时 O(log σ log n)。空表和单值字典没有位平面。
参考模型直接扫描与排序。金样例对 `[4,9,1,16,4,0,7,9,4,12,2,0,16]` 的每个
非空后缀取上中位数，按起点递增以十七进制追加，得到 `2579317271345827`。

### 验收限制

[Stage-0 拒绝局部 profile](../../../issues/0466-local-pipeline-profile-rejected-as-unknown-attribute/README.md)。
原生测试使用实际 SIMD 内核，优化档位覆盖尚未接通。
默认矩阵会继续运行并比较摘要，同时将缺失的 F13 证据记为失败。

## DS-24 · FM 全文索引

`FmIndex.build` 对任意字节串构建 SA-IS 后缀数组和带唯一终止符的 BWT。
原字节映射到 1 至 256，终止符为 0，输入长度最多为 2³²−2 字节。
构建结束释放原始后缀数组和工作区。索引不借用原文。
`Dictionary<dictionary_size(TEXT)>.bake(TEXT)` 在编译期生成相同格式的静态索引。
两者的 `view()` 都返回借用索引存储的 `FmView`，查询无需分配。

每个游程保留起点和稠密符号。游程起点位图支持常数次字操作定位当前游程。
小波矩阵只对游程头逐层稳定划分，末层按最终顺序保存游程长度前缀和。
rank 先将完整游程的区间投影到末层，计算指定符号的总长度，再计入末尾的不完整游程。
`count(pattern)` 逆序缩小后缀区间，耗时 O(m log σ)，σ 包含终止符。

每隔 64 个原文位置保存一次后缀数组和逆后缀数组采样，另有位图标记被采样的行。
`locate(pattern)` 按后缀字典序通过内联效应 `on_match(position)` 返回所有起点，
每个命中最多走 63 次 LF。允许重叠，空模式命中含末尾的全部 n+1 个位置。
`extract(lo, hi, out)` 从右侧最近的采样或末尾开始逆向解码半开区间，
耗时 O((hi−lo+64) log σ)。越界或缓冲区过短时返回错误，输出保持不变。

以 512 个连续的 `abracadabra` 为例，5632 字节原文只产生 9 个游程，
索引占 939 个 u32，另计默认分配器下的容器本体。字节数不含分配器内部开销与临时构建工作区。
短文本或游程密集的输入可能膨胀。词典按显式升序比较排序，
[默认比较的编译期问题](../../../issues/0439-comptime-u32-sort-missing-cmp-body/README.md)已单独复现。

种子 24 的 500 步模型直接扫描原文，逐字节比较后缀以核对匹配位置的顺序，并直接复制片段。
金样例在 `mississippi mississippi` 中搜索 `issi`，命中位置为 1、4、13、16。
以这四个位置的位掩码为初值，按 u64 回绕依次乘 257 加入命中数及原文区间 [2,22)
的各字节，得到 `8753529653557284977`。

## DS-25 · 游程 BWT 的 LF 跳转

`MoveIndex.build` 读取字节 BWT 末列，`MoveIndex.from_runs` 接收已合并的
`Run { symbol: u8, length: u32 }` 序列。两者都构造稳定排序置换，字节按无符号值排序。
索引接受空列，拒绝空游程、相邻同字符游程及总长度超过 `u32.MAX` 的输入。
调用者给出末列和终止符约定，本项只实现 LF 移动层，不负责构造 BWT、验证单环或全文检索。

`first()` 用常数时间定位第 0 行，`at(pos)` 用一次二分查找建立任意位置的游标。
`advance(cursor)` 返回下一行及其所在分段。先把段内偏移加到目标起点，
再最多比较两个相邻段的起点，无需二分或 rank 查询。每次跳转严格 O(1)。
游标参数按当前表的分段编号与位置校验，越界或不一致返回 `null`。
`symbol(cursor)` 读取末列字符。每段的起点、目标编号和偏移各占 4 字节，
字符与最大跨段数打包成 2 字节。SoA 列合计 14 字节，逻辑行含对齐为 16 字节。

若某段像区间内部有 k ≥ 3 个源起点，在第二个起点切开像区间，并在源区间同步切分。
这使势函数 Σ max(k − 1, 0) 减少 2。新增的一个源起点最多使其增加 1，
将受影响的像区间重新入队。r 个原始游程的初始势至多 r − 1，
所以非空列最多得到 2r − 1 个分段。两个临时压缩二进制前缀树用于寻找边界，
每次操作至多下降 32 层。固定字节表与 32 位坐标下，压缩输入构建用 O(r)
时间和空间，原始末列额外线性扫描一次。构建完仅保留分段 SoA 和标量元数据。
`verify_invariants` 检查区间顺序、跨段上界和各字符目标区间无缝覆盖。

固定样例为 `aaaaabaaaaacaaaaadaaaaaeaaaaafaaaaa$`，BWT 末列为
`aaaaaf$bcdeaaaaaaaaaaaaaaaaaaaaaaaaa`。从第 0 行连续移动 36 次，每次将到达的行号
按基数 257 追加到 u64 回绕轨迹，得到 `830416097924759926`。
编译期用原文后缀两两比较独立计算每一步。随机对拍使用种子 25，检查所有位置的
稳定排序秩和从随机位置出发的连续跳转。另测连锁切分和两个游程覆盖
4294967295 个位置的边界。[临时切片诊断](../../../issues/0458-temporary-subslice-rejected-e7302/README.md)
记录了对拍中遇到的 E7302。

## DS-26 · Ukkonen 在线压缩后缀树

`SuffixTree.new()` 初始化空树。调用方持有原文，允许增长或搬移缓冲区，
须保持已经索引的字节不变。`append(source)` 只消费下一字节
`source[tree.len()]`，也可每次只传刚增长的前缀。`finish(source)` 插入唯一
虚拟符号 256，使包括空后缀在内的所有后缀都有显式叶子。重复封口、封口后追加、
输入不足都返回 false，不改树。32 位节点编号支持至多 2³¹−2 个输入字节。

热列保存父子、兄弟和后缀链，跨度列保存边起点、可选终点和路径的原文起点。
4 字节可选终点的空值表示开放叶边，所有叶子共享当前末端。每轮按未决后缀数
预留拆边与叶子所需的全部槽位，分配失败保持逻辑状态。活跃点沿后缀链转移，
整边跳过已匹配的字节，遇到相同字符就结束本轮。单个阶段可能线性，固定字节表下
总构建时间和空间均为 O(n)。每步的未决长度就是当前最长重复后缀长度，
跨阶段取最大值得到允许重叠的最长重复子串，`repeated(source)` 返回其原文切片。

`tree.edge_span(node).label(source)` 在读取端点后只借用原文，排除虚拟终止符。
树的列缓冲区扩容和拆边不改变已经取出的标签。原文缓冲区自身仍受借用约束。
节点和活跃点都携带所属树的身份，[跨实例用例](reject/ds_26/src/main.fl) 应触发 E2237。
自定义分配器下显式传入 `<tree.ref>`，跟踪[现有 owner 推断问题](../../../issues/0447-custom-allocator-window-owner-inference-fails/README.md)。

`prepare()` 为当前显式树迭代生成 Euler 序，按节点的边数深度做 ±1 RMQ。
设访问次数为 M，每块宽度 b 取 max(1, ⌊log₂ M / 2⌋)，
预列 O(2ᵇ b²) 个块内答案，整块最小值的稀疏表占 O((M/b) log M)。
合计预处理时间和空间均为 O(n)。`lca` 常数时间返回最近公共祖先，`lcp`
按两个显式后缀起点返回公共前缀的字节数。追加和封口使旧表失效，
再次预处理前查询返回 null。反复调用预处理的成本单独计算。

封口并预处理后，`common(ends)` 接收按顺序拼接的 d 篇文档的右开端点，
最后一个端点须等于原文长度。对每篇文档，逆首次访问顺序把所属叶子到文档尾的
剩余长度取最大值上推，再与其他文档的可用长度及节点深度取最小值。
因此答案可以停在边内部，且不会越过文档边界。返回第一篇中的一个最长公共片段，
允许空文档，非法分界返回 null。耗时 O(d(n+1))，临时空间 O(n+1)。

种子 26 的 500 步独立模型逐字节比较后缀，穷举三篇文档的起点组合。
金样例直接拼接 `banana`、`bandana`、`ananas`。依次记录每次追加后的最长重复
子串长度、起点从 0 到 19 的后缀与起点 1 的后缀的 LCP、三篇文档的最长公共
子串长度 3。以 0 开始按 u64 回绕乘 257 后加入每项，得到 `3708478072983349082`。

## DS-27 · 广义后缀自动机与动态出现次数

`Gsam.new()` 从一个空文档开始。`append(byte)` 在线追加任意字节，
`begin_document()` 将当前状态切回根，保留先前文档的计数。文档之间不产生跨界匹配。
`count(pattern)` 统计所有文档内的重叠出现，空模式的次数为累计字节数加文档数。
`find<index.ref>(pattern)` 返回八字节归属句柄。句柄同时保存状态和匹配长度，
后续拆分后 `occurrences` 会沿后缀链接定位正确的新状态。
`reject/ds_27` 用两个索引验证跨实例调用只报告 E2237。

后缀链接直接存入 `gc_ds_graphs.LinkCut`，每个状态与一个动态树节点共用编号。
新端点让当前状态到根的整条路径加一。遇到已有但长度不连续的转移也会拆分状态。
克隆继承原状态的点计数，替换旧的父边并接回原状态。
计数不通过离线重扫更新。模式定位耗时与模式长度成正比，动态树点查和路径操作
各为摊还对数时间，复用旧句柄时另计经过的拆分层数。

状态与稀疏边使用两组 `SoaVec`，四字节模式视图选择转移布局。
出度从零增长到八时使用短链，第九个不同标签触发 256 槽稠密页分配。
追加字符前计算缺边、升级和克隆所需的容量，统一预留自动机和动态树存储。
分配失败可改变容量，不能改变逻辑状态。Link-Cut 编号上限为
`0x7FFF_FFFF` 个节点，包含根。计数以 `u64` 表示，超限在提交前拒绝。

金样例依次输入 `["ab","b","ababa","baba","","0123456789"]`，
查询 `["","a","b","ab","ba","aba","bab","01","b0","aa"]` 得到
`[28,6,6,4,4,3,2,1,0,0]`，从零逐次乘 33 加当前结果，得到
`1308221051666166`。参考模型以字节域以外的分隔符记录文档，
每步直接扫描并比对 500 条命令，另穷举所有长度不超过三的二元文档对与模式。

## DS-28 · 回文树

以奇根和偶根分别表示可扩展成单字节的虚根和空回文。其余每个节点对应
一个不同的非空回文。按列存储长度、首次出现的结束位置、后缀链接、长度差、
等差序列跳转和稀疏转移。每个节点至多 256 个子节点，每次追加最多新增一个节点。
节点编号为 32 位，保留一个空值编码。若节点分配失败，先回滚末字节，
再返回错误，原有边和最长后缀保持不变。

`longest()` 返回当前最长回文后缀的节点编号。`series(id)` 给出长度、下一个
较短回文、等差链的下一组及公差。编号 0 和 1 分别是奇根与偶根。
每一步按等差链汇总后缀个数和长度和，与逐个检查的参考模型对拍。
用 `abacabba` 的每个前缀的最长回文后缀长度 `[1,1,3,1,3,5,2,4]`
作为十六进制各位，得到 `288437540`。

## DS-29 · RRR 位向量与 LOUDS、DFUDS

每 15 位以 4 位权重和组合偏移编码。两个编译期生成的 u16 表各 65536 字节，
一张按权重与序号解码，另一张按逆位序给出组合序号。穷举全部 32768 种模式，
另测跨 64 位字边界的变长偏移和稀疏命中。每 16 块取一次前缀和与流偏移。
每 32 个同极性位采样，跨度超过 1024 位时直接保存该组位置。
固定这些参数时，access、rank 和 select 的探测上限都与输入长度无关。

输入为按层序或先序编号的子节点数。LOUDS 按层序写一元度数，DFUDS 按先序写入，
并补一个前导 1。两者在压缩前分别为 2N−1 和 2N 位。导航不存父指针。
LOUDS 的 parent、kth_child 使用常数次 rank/select，子树查询逐层扩展。
DFUDS 的导航可线性扫描，LCA 逐步上移较大编号。固定块宽的分类位和采样目录
仍占线性额外空间，当前版本不保证渐近的 nH₀ + o(n) 或 2N + o(N) 总空间。

同一棵六节点树的两种编号分别产生子树大小 `[6,3,2,1,1,1]` 和
`[6,3,1,1,2,1]`，逐项按七进制追加得到 `12798907864`。
随机模型用显式队列或栈还原父指针，独立计算子树和公共祖先。

## DS-30 · 分块 Elias–Fano 倒排表

输入是非降序 u32 序列。动态规划枚举全部切点，按目录和有效位流的总成本选择分块，
耗时 O(n²)，辅助空间 O(n)。块的高位用一元码表示，低位跨字紧凑存储。
两级目录先跳过整组，再比较四路 SIMD 上界。整表视图借用目录和载荷，
单块视图只借用载荷。多路交集按升序只交付一次相同的值。

三条倒排表都以 `g * 2³⁰` 为四组起点（g 从 0 到 3），每组取 12 个等距值，
步长分别为 1、2、3，最后都追加 u32 最大值。交集为各组的起点和起点加 6，
以及末尾的最大值。按 u64 回绕逐项乘 257 并加上文档编号得到
`10391507986715271191`。短表还穷举全部切法与位宽以核对代价最优性。

SIMD 扫描使用 `Simd<u32, 4>.ge`。与 DS-23 相同，
[局部优化档位](../../../issues/0466-local-pipeline-profile-rejected-as-unknown-attribute/README.md)尚未接通，F13 仍未通过。

## 参考来源

- **DS-23**：Francisco Claude, Gonzalo Navarro & Alberto Ordóñez, *The Wavelet Matrix: An Efficient Wavelet Tree for Large Alphabets* (SPIRE 2012 / *Information Systems* 2015)。
- **DS-24**：Paolo Ferragina & Giovanni Manzini, *Opportunistic Data Structures with Applications* (FOCS 2000) / *Indexing Compressed Text* (*JACM* 2005)；Veli Mäkinen & Gonzalo Navarro, *Succinct Suffix Arrays Based on Run-Length Encoding* (*JDA* 2005)。
- **DS-25**：Takaaki Nishimoto & Yasuo Tabei, *Optimal-Time Queries on BWT-runs Compressed Indexes* (ICALP 2021)；Travis Gagie, Gonzalo Navarro & Nicola Prezza, *Fully Functional Suffix Trees and Optimal Text Searching in BWT-Runs Bounded Space* (*JACM* 2020)。
- **DS-26**：Esko Ukkonen, *On-Line Construction of Suffix Trees* (*Algorithmica* 1995)；Michael A. Bender & Martin Farach-Colton, *The LCA Problem Revisited* (LATIN 2000)。
- **DS-27**：Anselm Blumer, Janet Blumer, David Haussler, Andrzej Ehrenfeucht, M. T. Chen & Joel Seiferas, *The Smallest Automaton Recognizing the Subwords of a Text* (*TCS* 1985)；Daniel D. Sleator & Robert Endre Tarjan (*JCSS* 1983)。
- **DS-28**：Mikhail Rubinchik & Arseny M. Shur, *EERTREE: An Efficient Data Structure for Processing Palindromes in Strings* (IWOCA 2015 / *European J. Combinatorics* 2018)。
- **DS-29**：Rajeev Raman, Venkatesh Raman & S. Srinivasa Rao, *Succinct Indexable Dictionaries with Applications to Encoding k-ary Trees, Prefix Sums and Multisets* (SODA 2002 / *ACM TALG* 2007)；Guy Jacobson (LOUDS, FOCS 1989)；David Benoit et al. (DFUDS, *Algorithmica* 2005)。
- **DS-30**：Peter Elias (*JACM* 1974) & Robert M. Fano (1971)；Giuseppe Ottaviano & Rossano Venturini, *Partitioned Elias–Fano Indexes* (SIGIR 2014)。
- 汇总表见 [THIRD_PARTY_NOTICES.md](../../../THIRD_PARTY_NOTICES.md#6-grand-challenge-benchmark-suite-testsgrand_challenge)。
