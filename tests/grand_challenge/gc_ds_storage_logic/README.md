# 存储与逻辑

## DS-45 · 消息缓冲 Bε-Tree

`BufferedTree.new(order, limit)` 建立一棵以 u32 为键、u64 为值的页式 B+ 树。
`order` 为内部页最大分支数 m，取 4 至 15。`limit` 是逻辑页数上限。
选择 ε = 1/2，叶页容量与内部消息缓冲容量均为 B = m²。
`write` 接受 `Change.upsert`、`delete` 和 `add_delta`。
叶子按键有序。内部页保存每个子页的包含式下界，以及按时间排列的消息。
`get` 从叶页回溯至根，按先进先出顺序应用路径上的消息。
`MergeDelta(old, delta)` 让调用方定义缺键与累加行为，读写及恢复后应使用
同一确定性规则。读取、冲刷和重试都可能调用它，外部副作用不在回滚范围内。

根缓冲有空间时直接追加。满载时选择待处理消息最多的子树，至少命中
B/m 条。沿树递归下推，子页分裂时即刻更新分隔键，对剩余消息重新路由。
当本层分支数超限，提前停止本批，按子页中点分裂并稳定分配剩余消息。
按页传输模型，完整批次分摊到每条消息每层 O(1/m) 次页访问，
提前结束的批次向分裂计费。树高为 O(logₘ N)，N 按历史插入量计。
删除保留空叶与区间，不回收页号。此处是内存中的页模型，
`checkpoint` 为 O(页数) 的全量快照，未测量物理磁盘吞吐或掉电恢复。

页头与记录各存一组 `SoaVec`，子页和下界成对存于 `extra`。
四字节 `PageHandle` 绑定实例。分裂保留原页层级，模式视图可稳定区分叶与分支。
一次可能失败的写入只在首次修改某页时复制其有效前缀。旧版本保留到级联结束。
分配失败或磁盘满会切回旧版本、截去新页并恢复统计值。
`verify_invariants` 检查各层覆盖区间、叶序、消息归属、等高子树、容量及可达页总数。

`PageFrame` 按字节紧凑排列，固定 4096 字节，整数均为小端。

| 字节区间 | 内容 |
| --- | --- |
| [0, 28) | BTE1、页号、根页号、总页数、下界、版本、层级、阶、子页数、记录数 |
| [28, 148) | 15 对 u32 下界与子页号 |
| [148, 4092) | 每条记录由 u32 键、u32 操作码及 u64 值组成，所有空位清零 |
| [4092, 4096) | 前 4092 字节的 CRC32C |

`checkpoint` 先检查整张目标卷的容量，`restore` 在新树上校验帧及跨页约束。
错误行区分分配失败、阶非法、磁盘满、校验失败与结构损坏。
测试覆盖 CRC 正确但空位非零、错误子页引用、根扩展失败及级联中第二次分裂失败。
后者逐字节比较回滚前后检查点，再扩大页限重试。另用十进制拼接合并验证操作次序。

种子 45 的 500 步对拍每次与独立数组核对全部 96 个键，包括 u32 最大值。
三分配器测试在创建、分裂、检查点缓冲分配及恢复过程逐点注入 OOM。
金值从键 0 至 95 依次写入 k+1，给 3 的倍数加 7，再删除 6 的倍数。
恢复后对存在的键累加 (k+1) × value，得到 258928。
该 u64 小端八字节的 BLAKE3 为
`569c0100284fe055a2bcf4e73022ce8449bd37c65acf34ccb5638e0d720f4abe`。

## DS-46 · 计数商过滤器

将一个 q+r 位指纹分为 q 位商和 r 位余数，q 和 r 均为正数，总宽度至多 64。
每 64 槽一组，以占用位图、游程末端位图与块偏移定位商对应的余数区间。
所有余数紧凑排列，重复次数减一按相同宽度拆成延续槽。
`count`、`add`、`remove` 操作精确指纹。超额删除和越界指纹都被拒绝。
`estimate` 使用原始哈希的低位，截断发生碰撞时可能高估。

两份相同布局和分配器身份的过滤器按游程线性合并。计数溢出或分配失败时两份输入保持不变。
测试覆盖 1 至 63 位余数、u64 最大计数、跨块位移、合并、逐点 OOM 和 500 步命令序列。

金样例向左表依次写入 `(504,1) (505,9) (504,72) (511,6) (1,4)`，再分别从
504 和 511 删除 8 和 6。右表写入 `(504,6) (511,2) (510,12) (1,5)`。
合并后按升序键读取计数 `[9,71,9,12,2]`，以 257 为基数追加，得到 `40468027239`。

## DS-47 · BinaryFuse8、Xor16 与 RecSplit 静态字典

`StaticIndex.new(keys, kind)` 接受互异 u64 键，最多 2²⁰ 个。空集合法。
输入重复、容量越界或找不到合适种子时分别报告 `Repeated`、`TooMany`、
`NoSeed`。索引只保留指纹、桶目录和压缩种子。构建时使用的原始键、
工作区和重排副本在返回前释放。两个查询具有不同的保证。

- `contains` 查询三个格子的异或指纹，构建集合中所有成员必须命中。
  **非成员可能误报**，不能把过滤器作为精确集合。BinaryFuse8 从连续三个
  分段各取一格，Xor16 固定为三个分区。剥离期间每格只记录度和关联键
  编号的异或。从度一队列取出边并逆序赋值，至多尝试 256 轮。
- `slot` 对成员给出 0 至 n−1 的双射，非成员的候选槽不保证有效。
  先按均值 128 分桶，至多尝试 64 个分桶种子，每桶最多 256 个键。
  大桶二分，至多 32 项的节点按八项分为二至四个子节点，再为每个叶子
  搜索完美双射。每节点尝试上限 65,536。按前序用 Golomb–Rice 码写入
  第一次成功的试验编号，查询时由规模恢复树形并跳过前置兄弟的编码。
  时间受桶上限约束。构建期的线性时间是固定参数和均匀散列下的期望，
  开放寻址排重的最坏时间可达平方级。

`kernel.fl` 通过文件内 `define` 模板宏共用混合、三端点、剥离和分裂过程，
两相仅替换索引类型、位运算和存储接口。编译期使用 `meta.List`，
运行时使用分配器提供的切片。八键样例比对整张指纹表和所有键的最终次序，
十二键样例核对多路切分。1 至 8 个关键字可由 `keyword_seed` 烘焙单叶种子，
`keyword_slot` 只读输入字节，用立即数求槽，无需访问外部表。
空输入、超限、重复的字节散列或找不到种子时返回零，不能用于求槽。
500 组随机输入以两两比较检查重复，并检验成员全命中、槽位恰好覆盖目标域。

x86 上以连续的 0 至 n−1 为成员，n 至 2n−1 为非成员做额外测量。
`filter_bits` 只计指纹字节，`seed_bits` 只计有效编码位，另有每桶
96 位的目录和容器开销。常规回归使用 65,536 个键，百万键为独立测量。
当前实现尚未达到 1.56 位/键的 RecSplit 目标。

| n | BinaryFuse8 位/键 | 误报数 | RecSplit 种子位数 | 种子位/键 |
| --- | --- | --- | --- | --- |
| 65,536 | 9.375 | 241 | 110,540 | 1.687 |
| 1,048,576 | 9 | 4,068 | 1,767,702 | 1.686 |

## DS-48 · ROBDD 与 ZDD

`Diagram.robdd(width)` 和 `Diagram.zdd(width)` 支持 0 到 64 个变量。
归属句柄 `Edge` 用 32 位编号，最高位表示极性。内部 `Wire` 采用离散布局，
保留全一编码，`?Wire` 和 `Wire` 均为四字节。外部 `?Edge` 的布局和跨错误行返回
仍有[独立阻塞](../../../issues/0444-optional-owner-handle-layout-and-error-abi-mismatch/README.md)。变量越界报告 DiagramErr。
`reject/ds_48` 检查跨实例误用。

唯一表按变量及两条出边驻留节点。ROBDD 消去相等分支并归一化高边极性，
ZDD 在高分支为空时消去节点。两者分别把跳过的变量解释为任意值和必然缺席。
`apply` 按操作和两个操作数缓存结果，支持并、交、差、对称差。
`product` 在 ZDD 上枚举两个集合族的两两并集，在 ROBDD 上等价于合取。
ROBDD 可用补边取反，ZDD 不提供常数时间取补。

`compact` 只复制所选根可达的节点。`sift` 将每个变量移过相邻层，
用四个余因子重建受影响分支，最后回到访问过的最小节点数位置。
新图以 `entry` 取得根，原图和已有句柄保留。每次交换重建可达图，
重排不保证全局最小。图规模和枚举输出在最坏情况下均可为指数级。
`assignments(root)` 借用不可变分列，`visit` 使用 65 格显式栈，通过
`inline effect on_assignment` 逐项发送结果，不物化赋值列表。

种子 48 产生 500 组四变量真值表与集合族，分别以位运算和笛卡尔积枚举对照，
验证每个赋值在重排前后的成员关系。三分配器用例包括选择器从四节点降至三节点、
命中缓存、分配失败时保留旧根、集合族运算和编译期穷举。
另测德摩根律、空域、第 63 位以及跨实例拒绝。

## DS-49 · 带绑定槽的可回滚同余闭包

`Slotted.parse` 接受小写单字母变量、`(app f a)`、`(lam x body)` 和
`(let x value body)`，空格与示例一致。let 只在 body 中引入绑定。
`Applied` 是绑定到当前图的四字节表达式句柄，`Display` 通过模式视图
保留原始变量名并能往返解析。失效句柄打印 `(stale)`。
同名子树复用语法行，改名等价的子树可保留不同拼写并合并语义类。

每行用三个 `ExtraSlice` 指向共享 u32 列，分别保存按首次出现排列的
自由名字和左右子项到当前槽的映射。槽 3 指向本地绑定。进入绑定时只改变
子项到父项的映射，不遍历改写子树。每个子项最多三个不同的自由变量。
编译期生成这三个槽的全部排列，每行在并查集中最多占用六个方向。
`merge` 的两个项必须具有相同的自由名字集合。合并同时作用于所有一致重命名，
例如等同 `(app x y)` 与 `(app y x)` 后，在其他变量名下也保留交换对称性。
当前实现不推导消去自由槽的等式。

节点和并查集采用 `SoaVec`。按操作和自由度索引候选节点，
发生合并时通过反向父边位集把受影响的父项放回待修队列。
每次从队列取一项，重新比较候选项的子类和槽映射，直至达到不动点。
合并按权重链接，最坏需扫描所有活动方向并比较同桶候选。
同一时刻只允许一笔投机事务。线性令牌必须交给 `finish`。
`begin` 保存固定大小的索引头和游标，并查集写入按事务代次区分的临时列。
取消时撤销临时列的可见性并切回旧索引，快照与回滚都是 O(1)，
提交扫描活动列。被撤销语法行的父边通过活动长度屏蔽并在复用前清除。
图预留 64 行，嵌套深度至多 64，序号用尽后拒绝新增，避免过期句柄复活。

测试覆盖 α 等价、遮蔽、三槽轮换与反射、嵌套父项传播、回滚后复用、
提交、解析错误和分配失败。500 组随机投机等式在八个闭项上与全量
重标记至不动点的模型对比全部 64 个有序对。负例分别拒绝跨图句柄和
遗漏消费的投机令牌。

## DS-50 · Semi-Naive Datalog 与 Leapfrog Triejoin

`Datalog.solve` 对正二元规则求最小不动点，事实为 `(u8 关系号, u32 左值, u32 右值)`。
`Pattern.compile` 和 `Rule.compile` 反射一至八个 `u32` 字段的结构体，以字段顺序决定变量顺序。
规则体有一至八个原子，允许重复变量、自连接、非线性递归与互递归。未绑定的变量在编译期报错。
例如 `Rule.compile(Triple, term(4u8, .x, .z), [term(4u8, .x, .y), term(4u8, .y, .z)])`
声明路径关系的传递规则。当前范围不含否定、函数符号或聚合。

有序字典把外部值编码为稠密编号，正反两个方向共用列式前缀树布局。前缀符号、偏移和长度
存入 `SoaVec` 的独立列，叶子连续存放。四字节 `Width` 通过 `quote` 绑定当前索引，
解构出单值或有序区间。字典至多容纳 2³²−1 个值，每份索引至多容纳 2³² 个方向前缀。
`view()` 零拷贝借用字典和索引。当前 `SoaVec.col` 的效应上界要求在投影时声明
`write(self.index.prefix)`，查询没有更新、扩容或使现有借用失效的操作。

每层变量同时打开所有相关原子的游标，轮流跳至当前最大键，整轮相等后才深入下一层。
`visit` 用 `inline effect on_tuple` 按字典序逐条传出解码结果，返回游标探测次数。
固定模式的三角和环查询遵循 Leapfrog 的 AGM 最坏情况界，二分跳转另有对数因子。
执行栈只保存当前绑定和各层游标。递归每轮重建全量及增量索引，依次以一个原子读取增量，
仅让首个命中增量的原子负责输出该绑定。投影后用哈希集合去重本轮新增事实。
单次查询的复杂度界不包括反复建索引和递归求闭包的成本。

`seed = 50` 的 500 步测试用四张布尔矩阵直接枚举三角、四环及三表公共边，用 Warshall
求非空路径，逐项比较全部绑定、顺序、去重及事实总数。偏斜输入中两表连接有 1,048,576 个
候选，三角和四环各输出 1,024 条，分别检查游标探测次数低于 20,000。另测空输入、最大值、
对角约束、反向递归以及三分配器和逐点 OOM 回滚。

金样例四个关系都含四点有向环，前三个关系依次添加弦 `0→2`、`1→3`、`2→0`，
并重复输入第一条边。路径关系在三轮新增后饱和。按总事实数、三角位图、四个固定首值的
四环位图、路径和公共边位图顺序，以 257 为基数折叠
`[35, 0x8c0, 0x8000000, 0x100000000000, 0x2000000000000, 0x40, 0xffff, 0x1842]`，
得到 `13510596457494091108`。

## 参考来源

- **DS-45**：Gerth Stølting Brodal & Rolf Fagerberg, *Lower Bounds for External Memory Dictionaries* (SODA 2003)；Michael A. Bender et al., *An Introduction to Bε-Trees and Write-Optimization* (*;login:* 2015)。
- **DS-46**：Prashant Pandey, Michael A. Bender, Rob Johnson & Rob Patro, *A General-Purpose Counting Filter: Making Every Bit Count* (SIGMOD 2017)。
- **DS-47**：Thomas Mueller Graf & Daniel Lemire, *Xor Filters* (*ACM JEA* 2020) / *Binary Fuse Filters* (*ACM JEA* 2022)；Emmanuel Esposito, Thomas Mueller Graf & Sebastiano Vigna, *RecSplit: Minimal Perfect Hashing via Recursive Splitting* (ALENEX 2020)。
- **DS-48**：Randal E. Bryant, *Graph-Based Algorithms for Boolean Function Manipulation* (*IEEE Trans. Comput.* 1986)；Shin-ichi Minato, *Zero-Suppressed BDDs for Set Manipulation in Combinatorial Problems* (DAC 1993)；Richard Rudell, *Dynamic Variable Ordering for Ordered Binary Decision Diagrams* (ICCAD 1993)。
- **DS-49**：Rudi Schneider, Marcus Rossel, Amir Shaikhha, Andrés Goens, Thomas Kœhler & Michel Steuwer, *Slotted E-Graphs: First-Class Support for (Bound) Variables in E-Graphs* (EGRAPHS 2024 / PLDI 2025)。
- **DS-50**：François Bancilhon, *Naive Evaluation of Recursively Defined Relations* (1985)；Todd L. Veldhuizen, *Leapfrog Triejoin: A Simple, Worst-Case Optimal Join Algorithm* (ICDT 2014)；Albert Atserias, Martin Grohe & Dániel Marx (AGM 界, FOCS 2008 / *SIAM J. Comput.* 2013)。
- 汇总表见 [THIRD_PARTY_NOTICES.md](../../../THIRD_PARTY_NOTICES.md#6-grand-challenge-benchmark-suite-testsgrand_challenge)。
