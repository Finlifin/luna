# 动态图与支配树

## DS-01 · Link-Cut 动态森林

`LinkCut.new()` 建立空森林。`push(value, .count = 0u64)` 插入孤立顶点并返回稳定的
零基索引。`forest.node<forest.ref>(i)` 按索引取得可复制的四字节句柄，越界返回空。
`Node<Self, owner>` 直接携带森林的类型与身份，方法要求 `Id<owner> == Id<self>`。
同一森林扩容后原有句柄仍有效，[跨实例调用](reject/ds_01/src/main.fl) 应当触发 E2237。

每个顶点保存独立的仿射变换与计数器。二者均使用模 2⁶⁴ 的无符号算术。
`path(a, b)` 按 a 到 b 的顺序依次应用路径上所有变换，包含两端。
`set_value` 替换单点变换，`add_path` 给整条路径的计数器加同一个数，
`point` 读取单点计数。这两种路径操作结束后恢复原树根。
`makeroot` 改根，`access` 暴露从当前根到给定点的路径并返回有序聚合。
`link(a, b)` 把 a 所在树以 a 为根接到 b 上，`cut(a, b)` 断开直接相邻的边。
成环、不连通、已连通但不相邻分别返回 `Cycle`、`Disconnected`、`NotEdge`，
失败保留原拓扑、根与载荷。

两个 `SoaVec` 分别保存旋转指针和懒标记、仿射载荷和双向聚合及计数。
父边的最高位区分辅助树父指针和虚边，空父边利用离散编码空位。
`Ancestry` 从四字节父边快照解构两类父边和根。非递归伸展先沿祖先栈自上而下推送
翻转与增量，再旋转并自下而上重算有序聚合，动态树操作均摊 O(log n)，空间 O(n)。
最多支持 2³¹ − 1 个顶点。`verify_invariants` 用 O(n) 检查双向摘要、父子互指和无环性。

`try_reserve(additional)` 预留两套列与祖先栈。成功后接下来的 additional 次
`try_push` 和所有树操作均不分配，便于后缀自动机在公布新状态之前完成预留。
三种分配器测试覆盖持有旧句柄时扩容的逐点失败回滚。
种子 1 的 500 步操作与邻接矩阵 BFS 逐步对拍，另测 513 点链的翻转与计数回绕。

金样例先后沿 `[0,1,2]` 和换边后的 `[0,1,3,2]` 正反两个方向对 1 应用变换。
编译期独立计算四个结果 `[72,53,512,329]`，按千进制拼接，乘 100 后加顶点 1 的计数 10，
得到 `7205351232910`。另见[双重身份句柄的 Copy 复现](../../../issues/0446-allocator-and-owner-handle-copy-impl-not-found/README.md)。

## DS-02 · 自调整 Top Tree

`TopTree<M>.build` 接受最多 2³⁰−1 个 u64 顶点载荷。边长为一。
`link(a,b)` 将 a 所在树以 a 为根接到 b，`cut` 只断开相邻边。
`replace` 替换单点载荷，`subtree` 按当前根聚合含自身的子树。
`fold` 暴露两端，将路径与其余顶点的聚合交给 `MergeCluster` 效应，
调用前恢复原根。缓存的 `Monoid` 要求可交换，运行期合并与编译期折叠需一致。
`Total` 为模 2⁶⁴ 加法，另用最大值实例验证泛型合并。

每个顶点独占自身载荷，基础边只贡献距离。以两个边界的最远距离和直径为摘要，
Compress 在公共边界拼接路径，Rake 将单边界分支收缩到同一点。
两类二元合并分别用路径伸展树和侧枝伸展树维护。首选分支切换时直接替换
原侧枝槽，按簇大小计权的伸展访问成本沿路径望远镜求和，均摊 O(log n)，空间 O(n)。
`diameter` 读取分量直径。`centroid` 按顶点数沿唯一过半方向下降，
侧枝最大分量经锚点直接进入，末尾伸展命中点。双重心取编号较小者。

种子 2 的 500 步与父数组及逐点换根穷举比较，覆盖断连查询和动态重心、直径。
另测 128 点链双重心、切边与三分配器逐点失败。跨实例交换句柄触发 E2237。

## DS-03 · HDLT 全动态图连通性

`Hdlt.new(n, capacity)` 固定非空顶点集与边槽。允许平行边，拒绝自环。
`insert` 取得带图实例和代数的边句柄，槽位复用后不能用旧句柄删除新边。
层号从 0 到 ⌊log₂ n⌋，第 i 层维护所有等级至少为 i 的边的生成森林，
每分量至多 ⌊n / 2ⁱ⌋ 个顶点。删除树边后从其等级向下搜索，每层先将较小分量
本级树边提升，再提升本级非树内边，遇到跨割边即在本层及以下接回。
环游 AVL 汇总顶点数和两类邻接位，按位图剪除无候选子树。
树边取正向标记，非树边的两个端点挂双向表。取出本级标记后用线性凭证
一次性发布到新层。构造时一次预留全部层，后续操作无分配。

底层节点缓存跨 ⌊log₂(log₂ n + 1)⌋ 步的祖先（至少一步）。
每次 AVL 拼合只刷新对应深度，最后清除根附近不足一步的项，
一次改动多花 O(log n) 时间。底层只在初始接入、删树边与实际替换时改变拓扑，
高层使用普通 AVL。单次查询最坏 O(log n / log log n)，每边最多晋升
⌊log₂ n⌋ 次，更新均摊 O(log² n)。构造时间与空间均为 O((n + capacity) log n)，
总环游位置数不得超过 2³¹−2。

种子 3 的 500 次操作用独立可达闭包比较全点对连通性。另测 257 点链分层切分、
平行边与过期句柄。三分配器覆盖预留失败、晋升及两次替换。跨实例调用触发 E2237，
遗弃晋升事务参数触发 E7409。
聚合可选句柄使用模式匹配，直接与 null 比较的 [niche 降码问题](../../../issues/0445-optional-owner-handle-icmp-width-mismatch/README.md) 仍挂起。

## DS-04 · 欧拉环游树

每个顶点一个标记，每条边两个方向的环游位置。伸展树中序序列保存一个分量的循环环游。
连接时先令两个端点的标记分别成为各自序列的起点，再以一对反向边把序列拼成一环。
断开时先旋转序列到该边的第一项，再移除两个方向的项，余下两段各自成环。
伸展前迭代地从根到目标下传懒标记。单次连接、断开、加权和求和均摊 O(log n)。

`EulerForest.build` 固定顶点集，预分配 3n 个位置，后续森林操作无分配。
拓扑使用 `SoaVec` 的父、左、右三列，权值与懒增量独立存放，只给顶点标记计权。
`tour(v)` 借用拓扑列并以 `visit_vertex` 内联效应按环游顺序枚举分量中每个顶点一次。
权值按 u64 回绕。`link` 返回带实例身份和代数的边票据，`cut` 拒绝过期票据，
[跨实例调用](reject/ds_04/src/main.fl) 由类型检查拒绝。复用代数耗尽时报告错误。

从权值 1、2、4、8 开始。连接 0–1、1–2，给前三点加 5，删 1–2，
连接 2–3 和 0–3，最后删 0–1。依次记录的分量和为
`[7,22,13,9,17,30,23,7]`，按 32 进制累积得 `264586722023`。
种子 4 的 500 步测试用独立邻接矩阵求可达集，还检查全部懒标记下的局部摘要。
513 点链测试覆盖连续切边、成环拒绝和加权回绕。

## DS-05 · SPQR 三连通分解

`Spqr.build(n, edges)` 接受无自环的双连通无向多重图。每条原始边独占一个
Q 叶。两点单边时只有一个 Q，双边直接配对，三条以上通过 P 节点相连。
无效端点和空输入返回 Invalid，检测到割点或未遍历的分量返回 NotBiconnected。
边数上限 2²⁹−2，顶点编号为 0 至 n−1 且 n ≤ m+1，超限或边数不足同样返回 Invalid。

按 [Gutwenger 对 Hopcroft–Tarjan 分解的修订](https://eldorado.tu-dortmund.de/server/api/core/bitstreams/2aa45d81-04f2-4128-9d63-32a9ab52e69e/content#page=73)
先归并重边，DFS 计算两个低点，桶排出弧后重编号。边栈和分隔点候选栈
处理两类分裂，收缩时同步更新度数、父弧与反向弧高点链。每个分裂片的父编号
严格递增，倒序合并相邻 S 或 P，再按度数生成 CSR 骨架，时间与空间 O(V+E)。
DFS 递归栈最坏 O(V)，超深输入受宿主栈限制。

`skeleton(i)` 返回只借用骨架边表的视图。Q 的首项用可选的 source 记录原始边编号，其余边通过可选的
other 与 twin 指向另一个骨架与其中的局部边号。缺失字段为 null，零是合法编号。节点种类及索引编码进同一个
四字节字段，Display 以字段反射和内联迭代派生边的 S 表达式快照。
种子 5 的 500 个随机带耳图按全部点对比较骨架推导的分隔对与删点可达性。
另测 127 环、轮图、割点、重边和单边快照。三分配器覆盖含四类节点的图与逐点失败。

## DS-06 · Gomory–Hu 割等价树

无向图每条边只输入一次。建立临时双向弧，复用 [ALG-001](../gc_alg_graph_flow/README.md)
求 n − 1 个最小割。使用 Gusfield 的隐式收缩，源侧已有的子树随父边一起迁移。
当汇点的父顶点也在源侧时，旋转父边并转移旧权值，以保留整棵树的基本割。
单顶点图合法，空图与越界端点分别返回 `BadTerminal`、`BadEndpoint`。
双向展开后最多支持 2³⁰ 条无向边。

`tree.minimum<tree.ref>(s, t)` 以倍增表在 O(log n) 时间内取路径上的最轻边，
相同或越界顶点返回空。四字节割句柄关联树实例，[跨树访问](reject/ds_06/src/main.fl)
应触发 E2237。用 `capacity` 读割权，`partition` 返回只借用先序号列和边表的视图。
两侧按所选子树区分，子树未必包含 s。枚举顶点做 n 次常数时间的 `contains`，
`visit` 以 O(m) 扫描原边并通过 `crossing` 内联效应零分配交付跨割边。
索引占 O(n log n + m) 空间。

`sensitivity` 在 O(log n) 时间内给出单条边改权后最小割的上下界。
增容时若当前最小割不穿过此边，则值不变。减容时若穿过此边，则值减少同样的差额。
当查询端点正是改权边的两端时，所有割都随改权一起变化。
`changed` 在上下界重合时直接返回确值，否则临时求一次最大流，原树始终不变。

金样例为五点七边图。按顶点对字典序，将最小割权
`[5,5,5,5,15,9,9,9,9,10]` 以 32 进制累积为 `181597099042090`。
编译期穷举割。运行期以种子 6006 逐图核对所有点对与单边扰动结果，包含断连、自环、
重边和零容量。每个树边都重新求跨割边之和，核对它与路径瓶颈一致。

## DS-07 · 动态重链与轻儿子伸展树

`DynamicHld.build` 固定至多 2³⁰−1 个顶点，初值和增量按 u64 回绕。
`link(a,b)` 以 a 为根接到 b，`cut(a,b)` 只断开相邻边，保留原父侧的根。
`makeroot` 改变后续子树操作的方向。路径求和与加法含两端并恢复原根，
不连通时分别返回 null 和 false。子树加法与求和包含根本身。

首段 n 个槽位保存首选路径的伸展树，后段 n 个槽位按路径最浅顶点索引轻儿子。
轻儿子也用独立伸展树维护，聚合项是整条子路径及其虚分支。
主树分别保存链上总和、链外总和及两者长度。轻边标签在该边重新进入首选路径时
同时结算到两者，累计增量只交付一次。旋转前沿祖先栈从根到叶取出
`PushGuard`，线性守卫同时携带翻转与两种增量。操作均摊 O(log² n)，空间 O(n)，
建树后无需分配。诊断检查沿未下传标记计算父子和，验证虚分支待结算值与全森林总长度。

种子 7 的 500 步与独立父数组逐次比较改根、增删边、两类加法与求和。
另测 129 点星形树在延迟标签下依次切换首选路径。三分配器覆盖逐点失败与换边；
跨实例使用顶点和弃置线性守卫分别触发 E2237、E7409。

## DS-08 · 增量支配树与 DJ-Graph

`Dominators.build(n, entry, edges)` 接受 `Slice<CfgArc>`，每项为 `tail → head`。
顶点编号固定在 0 到 n − 1，可预留不可达点供后续拆分节点使用。
入口越界或空图、端点越界和超出 2³¹ 个点分别报 `BadEntry`、`BadEndpoint`、`IndexSpace`。
允许自环与入口回边。重复弧折叠为一条，`insert` 与 `delete` 返回边集是否改变。
`g.vertex<g.ref>(i)` 产生四字节、绑定实例的句柄，越界返回空。
[跨实例查询](reject/ds_08/src/main.fl) 应触发 E2237。

`has_edge(x, y)` 查询 CFG，`dominates(x, y)` 查询可达点上的自反支配关系。
`level(v)` 返回深度，入口为零，不可达点为空。`idom(v)` 返回直接支配点编号，
对入口和不可达点返回空。`dj(x, y)` 将直接支配关系记为 D 边，即使 CFG 没有这条弧。
可达子图中其余 CFG 弧记为 J 边。上述点查询和 `frontier_contains(x, y)`
均为 O(1)，后者判断 y 是否在 x 的支配边界中。
`targets(kind, level, group)` 按目标深度取 D 或 J 桶，第 k 位标记目标 64 × group + k。
D 桶的源点由父列给出，J 桶的源点由逐目标位集给出。

初始出边存入去重 CSR，反向前驱位集同时标出存活的初始边。
新增边按起点及终点字分组，在可回收块池中维护。支配热列与 CSR 索引列分开存放。
离散父点空位表示无 D 边，模式视图从四字节列快照解构父点。
编辑可达起点的弧 x → y 时，只从 y 沿当前出边追踪后继，遇到入口停止。
锥外的支配行保留，锥内清空旧路径后从可达前驱求交直至收敛，避免断开的环自证可达。
再按支配点数确定深度与父点。除入口外，锥外目标的前驱不含锥内顶点，
故只需更新锥内目标与入口的 D/J 桶和边界。对目标 t，合并所有入 J 边源点的祖先，
去掉 t 的严格支配点即可得到以 t 为边界的所有顶点，包含自然循环头自身。
`affected_count()` 记录最近一次实际编辑处理的非入口顶点数。

令 w = ⌈n / 64⌉。关系矩阵与分层桶占 O(nw) 个字，另有 CSR 和动态块池。
若锥内有 k 个点、e 条入弧，每轮迭代至多 O((k + e)w)，转置及选父点为 O(kn)。
最坏时后继锥可覆盖全部非入口点。实现采用 Sreedhar–Gao–Lee 的 DJ 表示和 J 边路径规则，
支配集本身用局部数据流迭代，没有线性时间构造保证。

`subtree(v)` 零拷贝借用支配矩阵的转置行。`contains(i)` 查成员，`next(i)`
从 i 开始找下一个成员。视图实时反映更新。`reserve_blocks(k)` 预留 k 个新块，
之后 `insert_reserved` 不分配，缺块时返回空且不改变图。
测试跨预留插入和删除保留同一视图。普通插入只可能使块池存储失效，
但跨独立缓冲区扩容的借用仍受 [E7302](../../../issues/0460-method-call-loses-independent-buffer-borrows/README.md) 限制。

三分配器测试逐点注入失败，检查动态块扩容失败后的原图。金样例从两个入口进入 2 ↔ 3 环，
编译期对每个目标的有效简单路径求顶点交集，四种连通状态的大小依次为 34、33、54、00，
编码为 `34335400`。种子 8 的 500 步对拍逐点禁用顶点，按可达性差集独立计算支配关系，
每步比较所有点对并自检。另测 130 点多字位桶、非零入口、动态块回收与断连环。

## 参考来源

- **DS-01**：Daniel D. Sleator & Robert Endre Tarjan, *A Data Structure for Dynamic Trees* (*JCSS* 1983)；*Self-Adjusting Binary Search Trees* (*JACM* 1985)。
- **DS-02**：Stephen Alstrup, Jacob Holm, Kristian de Lichtenberg & Mikkel Thorup, *Maintaining Information in Fully Dynamic Trees with Top Trees* (*ACM TALG* 2005)；Robert E. Tarjan & Renato F. Werneck, *Self-Adjusting Top Trees* (SODA 2005)。
- **DS-03**：Jacob Holm, Kristian de Lichtenberg & Mikkel Thorup, *Poly-Logarithmic Deterministic Fully-Dynamic Algorithms for Connectivity, Minimum Spanning Tree, 2-Edge, and Biconnectivity* (*JACM* 2001)。
- **DS-04**：Monika Rauch Henzinger & Valerie King, *Randomized Fully Dynamic Graph Algorithms with Polylogarithmic Time per Operation* (*JACM* 1999)；Robert Endre Tarjan, *Dynamic Trees as Search Trees via Euler Tours* (*Math. Program.* 1997)。
- **DS-05**：John E. Hopcroft & Robert Endre Tarjan, *Dividing a Graph into Triconnected Components* (*SIAM J. Comput.* 1973)；Giuseppe Di Battista & Roberto Tamassia, *On-Line Planarity Testing* (*SIAM J. Comput.* 1996)；Carsten Gutwenger & Petra Mutzel, *A Linear Time Implementation of SPQR-Trees* (GD 2000) 与 Gutwenger 博士论文 (TU Dortmund, 2010)。
- **DS-06**：Ralph E. Gomory & Te C. Hu, *Multi-Terminal Network Flows* (*J. SIAM* 1961)；Dan Gusfield, *Very Simple Methods for All Pairs Network Flow Analysis* (*SIAM J. Comput.* 1990)。
- **DS-07**：Daniel D. Sleator & Robert Endre Tarjan, *A Data Structure for Dynamic Trees* (*JCSS* 1983)。
- **DS-08**：Vugranam C. Sreedhar, Guang R. Gao & Yong-Fong Lee, *A New Framework for Exhaustive and Incremental Data Flow Analysis Using DJ Graphs* (PLDI 1996)；*Incremental Computation of Dominator Trees* (*ACM TOPLAS* 1997)。
- 汇总表见 [THIRD_PARTY_NOTICES.md](../../../THIRD_PARTY_NOTICES.md#6-grand-challenge-benchmark-suite-testsgrand_challenge)。
