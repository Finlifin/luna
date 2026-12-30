# 空间与区间结构

## DS-31 · Guibas–Stolfi 四边结构

`Embedding.make_edge()` 返回四个连续方向的起始下标，`g.dart<g.ref>(i)`
把下标转为绑定图身份的四字节句柄。高位保留为空值，29 位为边号，最低两位为旋转。
`rot`、`sym`、`invrot` 只改变方向。`onext` 读取原点环的下一个方向，
`lnext` 经逆旋转、后继和旋转得到左面边界。迭代两种后继即可分别遍历顶点星和面环。

`splice(a,b)` 同时交换两个后继和一对对偶后继。只接受同属原图或同属对偶图的两个方向。
跨图身份由 requires 拒绝，平面性在运行时验证。检查方向奇偶、旋转逆律、环闭合和
V + F = E + 2C。每个非空连通分量独立计外面，不表示孤立顶点。
若产生正亏格，利用拼接自逆恢复全部拓扑列并返回 false。辅助标志和并查集在下一次审计时重建。
建边均摊 O(1)，导航 O(1)，底层拼接 O(1)，公开拼接含全图检查耗时 O(E α(E))，
存储 O(E)，检查不再分配。

种子 31 的 500 步只用原图置换与连通分量洪泛作对照。独立计算反向边的顺时针前驱，
逐项比较 12 个原图后继和左面后继、计数及拼接是否有效。
另测两次对偶拼接、混用方向、正亏格回滚、三角形和跨扩容稳定性。
三分配器与逐点 OOM 覆盖整组四行追加。`reject/ds_31` 检查跨图方向句柄。

## DS-32 · Kirkpatrick 分层三角网

`Kirkpatrick.build` 接受已三角化的含孔 PSLG。前三点是逆时针包围三角形，
其余点严格在内，坐标为 i32，最多 2²⁸−1 点。各面逆时针，通过 zone 编号区分区域，
null 填充孔洞。edges 低三位分别标记 AB、BC、CA 是否为原始边，未标记的剖分线
不改变区域。外部查询返回 null，顶点优先于边，其次为孔或区域。命中附属面归建图实例，
边上可能返回相邻任一面。入口检查共线、反向、边配对、区域和面积，耗时 O(n²)。
本例不从孤立边表生成初始约束三角剖分。

每层按序选取度数至多八的极大独立集。沿顶点星形邻域追踪环，精确 i128
定向并逐耳重剖。每个新面共用原星形的整段 CSR，保留面单独指向上一层，
每层最多检查八个候选。平面平均度小于六，低度点占常数比例，每个选中点
最多阻断八个邻点，故层数 O(log n)，总空间 O(n)，最坏查询 O(log n)。
层间清空全长星表，验证后的构造 O(n log n)。

种子 32 的 500 次查询与独立半平面分类对拍。另测四轮细分的 81 面网格、
隐藏剖分边、孔边、顶点和无效输入。三种分配器及失败注入覆盖分层与查询，
跨实例读取附属面在编译期拒绝。

## DS-33 · 精确二次轨迹动力锦标赛

以固定槽位作为排名相同的最终次序。`Kinetic.new(n)` 初始时间为零且全部槽为空。
`begin` 取得绑定对象和版本的线性更新凭证，`commit` 更换轨迹或以 null 删除，
`cancel` 放弃。失效版本、无效下标和超界参数在修改前拒绝。
`replace` 合并领取与交付。更新后沿祖先链重建胜者及证书，每个内部节点另存
本子树最早的证书失效事件，组成可更新优先队列。预留空间 O(n)，单次修复 O(log n)。

`Motion` 取整数系数 a、b、c 各在 [−511,511]，表示 at² + bt + c。
`advance_to(p,q)` 接受非递减的 u16 比值，分母须为正。
内部根保留有理基部与带符号平方根。两项根式先隔离符号，再按需平方两次。
两非有理根比较时，分母小于 2¹¹、根号内小于 2²³，交叉相乘常数项小于 2²²，
第一次平方后的常数项小于 2⁴⁷，第二次平方仍在 i128 内。与有理时间比较只需一次平方。
同一时刻按值、一阶导数、二阶导数和槽号决定右极限胜者。
切触不换序。先处理同时事件最深层，根变化只发一次 `on_kinetic_swap`。
若处理器重入并更新树，外层停止且保留已完成的事件。每个失效证书 O(log n)。

种子 33 的 500 步更新与推进用八倍时间的整数直接枚举比较。
三分配器检查两次无理交点，另测四线共点、切触、失效凭证、反向时间、
根式等价、跨实例和未消费凭证拒绝。

## DS-34 · R* 动态插入与 Hilbert 批量索引

二维闭矩形 `Box2` 的整数坐标限制在 ±4194303，保证四路 f32 比较不合并相邻整数。
`RStar.new` 按容量预留全部页与查询堆。照插入顺序返回编号，满载或矩形无效返回 null。
每页至多四项。叶子父级按重叠增长选子页，再按 SIMD 面积增量及原面积破平局。
每次插入的每层最多强制重插一次，选中心偏离最远的一项返回该层重新搜索。
分裂时汇总两种端点排序的周长选轴，再最小化交叠及总面积。
`RStar.packed` 按双倍中心坐标的 64 位 Hilbert 码排序，自底向上均分页面。
批量构建 O(n log n)，插入最坏 O(log² n)，总空间 O(n)。不支持删除。

`window` 统计相交数量，`first_hit` 返回非负射线上首先命中的编号。
射线使用有限 f64 且要求有效参数小于 1e300。
`neighbors().visit` 通过距离下界堆逐个向 `on_neighbor` 发送最近邻和平方距离。
同距取较小编号。回调期间不能修改索引或复用同一个查询堆，审计也会借用该堆。
重叠最坏时窗口和射线遍历所有页，最近邻耗时 O(n log n)。

种子 34 的 500 步序列与逐项整数枚举比较。三分配器验证有序点列触发重插、
Hilbert 批建、反向射线与前五个近邻，另测四象限顺序和空树。
[局部优化属性](../../../issues/0466-local-pipeline-profile-rejected-as-unknown-attribute/README.md) 仍挂起。

## DS-35 · Segment Tree Beats 与历史极值

`Beats.new(values)` 接受 i32 切片。半开区间 `update(start, end, edit, value)` 支持
`add`（含负数）、`assign`、`chmin` 和 `chmax`。空区间更新成功，倒置或越界返回 false。
`query` 对空区间和非法范围返回 null，其余返回当前和、最小最大值以及区间内各位置
自建树起的最低和最高值。查询可能下推标记。构造一次分配各列，之后原地操作。
长度上限为 2³⁰ − 1，值及动作位移用 i64，和用 i128，要求累计运算在这些范围内。

冷列缓存严格次大、次小和最值个数。全段截断只在不影响次值时直接调整最值组，
等于次值时继续下降合并计数。覆盖和整段变为同值时直接设值。
热列按原最小、原最大、中间三组各存一个动作。对输入 x，动作保存当前平移或覆盖值，
以及历史的下包络 min(x + down, floor) 与上包络 max(x + up, peak)。
未覆盖时不含常数项。动作对每一步都单调，历史最低只需看原最小组，最高只需看原最大组。
下推时按两个子树更新前的极值投影三组，覆盖后仍保留各组在覆盖前的轨迹。
构造和空间 O(n)，查询 O(log n)，剪枝更新按 Segment Tree Beats 势能均摊 O(log² n)。

编译期在四种基本动作上枚举三元组验证结合律，运行期增加正覆盖并逐值验证两条包络。
种子 35 的 500 步将五项统计逐一与平坦数组比较。不变量检查递归验证严格次值、
父子合并和历史范围，退出时恢复原标记，保留未下推的组合。另测逐分配点失败、
空区间、重复覆盖、严格次值相等及超出 i32 的历史峰值。

## DS-36 · BVH4 与 BVH8

用三个轴的八个分箱估算表面积代价，重复分裂收益最高的子区间，直到填满宽度。
极偏和同心分割退回中点。节点按列保存，包围盒转置成六行，每行四或八个 f32。
四字节句柄的高位区分子树与物体。一次 SIMD slab 测试同时裁剪一组子树，
平行轴单独判定闭区间，零方向向量即点查询。移动后自底向上更新，
每个节点选一次严格降低子节点面积的叔侄交换，整树更新和最坏查询 O(n)，
构建 O(n log n)，空间 O(n)。

`Bvh.build` 接受至多 2²⁸−1 个有效盒。端点、原点与方向各分量绝对值≤10¹⁵，
非零方向绝对值≥10⁻¹⁸，越界射线返回 null。交点采用 f32 舍入，极近切点可能受影响。
种子 36 的 500 组移动与射线同时对照两种宽度和独立 f64 标量扫描。
三个分配器分别验证旋转、边界命中和逐分配点失败，另测空树、同心盒和无效更新。
当前运行于 x86，未对拍 ARM64 双 NEON。[局部优化属性](../../../issues/0466-local-pipeline-profile-rejected-as-unknown-attribute/README.md) 仍挂起。

## DS-37 · 持久化李超树与全动态二维凸包

`Envelope.new(limit)` 预留最多 2³¹−2 个节点，0 号版本为空。
`fork` 在任一历史版本的 i32 闭区间上插入 ax²+bx+c，系数分别为 u32、i32、i64。
中点较小者驻留，另一条曲线按差函数在端点及顶点邻近整数上的符号决定继续下降的子区间。
节点按需开辟，路径复制后才发布新根，区间倒置或容量不足返回 null 并保留原版本。
整数域大小 D，查询 O(log D)，线段或同曲率插入 O(log² D)，混合曲率可能向两侧
递归，成本与访问节点数成正比。四字节槽号通过 niche 表达空指针，跨池版本在编译期拒绝。

`Hull.new(limit)` 最多容纳 2³⁰−1 个互异 i32 点。叶式 AVL 按 x·2³²+y 排序，
这一剪切保持方向且区分同横坐标的点。每个内部节点保存两条子凸包公切线，
合并按切线端点的方向测试缩小一侧搜索范围。若双方均在对方支撑线下，
在左右分隔处比较两线高度，利用左右支撑值对斜率的相反单调性确定可丢弃的一半。
定向使用原坐标 i128，比较有理高度时符号分离，绝对行列式和剪切跨度各不超过
2⁶⁴−1，交叉相乘用 u128。每次合并 O(log n)，增删 O(log² n)，删除回收节点。
`support` 返回给定法向量的支撑点，平局按字典序取首点，O(log n)。
`bridge` 在 O(1) 时间取得根部上下公切线。诊断检查额外遍历后代验证支撑性。

种子 37 的 500 次操作同时比较版本祖先扫描和点集穷举。另测两个交点、
分支回滚、极值坐标、连续排序增删与槽位复用。三种分配器覆盖两池创建和分配失败。

## 参考来源

- **DS-31**：Leonidas J. Guibas & Jorge Stolfi, *Primitives for the Manipulation of General Subdivisions and the Computation of Voronoi Diagrams* (*ACM TOG* 1985)。
- **DS-32**：David G. Kirkpatrick, *Optimal Search in Planar Subdivisions* (*SIAM J. Comput.* 1983)。
- **DS-33**：Julien Basch, Leonidas J. Guibas & John Hershberger, *Data Structures for Mobile Data* (SODA 1997 / *J. Algorithms* 1999)。
- **DS-34**：Norbert Beckmann, Hans-Peter Kriegel, Ralf Schneider & Bernhard Seeger, *The R\*-Tree: An Efficient and Robust Access Method for Points and Rectangles* (SIGMOD 1990)；Ibrahim Kamel & Christos Faloutsos, *Hilbert R-Tree* (VLDB 1994)；Gisli R. Hjaltason & Hanan Samet, *Distance Browsing in Spatial Databases* (*ACM TODS* 1999)。
- **DS-35**：吉如一（Shengyu Ji），*区间最值操作与历史最值问题*（IOI 中国国家集训队论文集，2016）。
- **DS-36**：Ingo Wald, *On Fast Construction of SAH-Based Bounding Volume Hierarchies* (IEEE RT 2007)；Henri Dammertz, Johannes Hanika & Alexander Keller, *Shallow Bounding Volume Hierarchies for Fast SIMD Ray Tracing* (*CGF* 2008)；Andrew Kensler, *Tree Rotations for Improving Bounding Volume Hierarchies* (IEEE RT 2008)。
- **DS-37**：李超线段树（Chao Li）；Mark H. Overmars & Jan van Leeuwen, *Maintenance of Configurations in the Plane* (*JCSS* 1981)。
- 汇总表见 [THIRD_PARTY_NOTICES.md](../../../THIRD_PARTY_NOTICES.md#6-grand-challenge-benchmark-suite-testsgrand_challenge)。
