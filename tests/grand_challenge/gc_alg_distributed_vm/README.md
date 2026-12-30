# 分布式系统与虚拟机

## ALG-091 · 可重放故障的 Raft 集群

`Raft.new(nodes, voters)` 建立 5–7 个有独立日志、投票和快照的节点。
节点从 0 编号，u8 成员掩码每位对应一个投票者，至少 3 个投票者。
其余节点继续接收复制，可以在后续配置中加入。状态机为一个 u64 寄存器。
`step(action)` 在一个串行调度步骤中处理一次轮询、投递、客户端提案、成员变更、
日志压实、宕机或重启。`propose` 成功只表示领导者接受了提案。
`state(id)` 查询在线节点已应用的镜像，`snapshot(id)` 查询持久快照。
`slot(i)` 和 `committed()` 查询安全性观察器保留的已提交记录及其最高索引。

`RaftEnv(Event)` 由调用方处理。clock 提供单调逻辑时间，delay 提供节点选举超时。
send 和 receive 可分别放行或丢弃完整报文。投递索引对当前队列长度取余，
允许非 FIFO 顺序。persist 拦截每次任期与投票、日志追加或替换、快照安装。
返回零会在持久化前宕机，其余返回值批准原子写入。重启保留任期、投票、快照及日志后缀，
从快照恢复状态机后再追赶。elected 和 applied 提供观察事件。
分配在处理步骤的第一个效应之前完成，失败可以重试，网络队列与持久状态不变。

预投票检查最近的领导者联系和末条日志的新旧，获得法定票数才提升任期并持久化自投。
正式选举成功追加本任期屏障。复制按每个节点的 nextIndex、matchIndex 和前条任期
检查日志连续性，一次追加至多一条。领导者只按本任期的多数确认推进提交，
跟随者最多提交本报文已核对的前缀。成员变更写入 joint 后立即要求新旧两侧分别过半，
提交后才允许写 stable。被移出的领导者在新配置提交后退位。
压实保存已应用值、末条索引与任期、成员配置，移除快照覆盖的日志前缀。
落后于保留后缀的节点通过 InstallSnapshot 追赶。

日志将任期和离散标签、成员参数分别放入两组 SoaVec，首次写入寄存器时再分配共享
u32 载荷列。四字节 Slot 视图绑定日志归属，读取时按变体取列。
安全性观察器独立保留每次选举的任期与节点，以及每个已提交槽的完整命令、任期和镜像，
不参与节点投票或日志复制。跨重启与压实逐条检查同任期领导者唯一和已提交槽一致。
观察记录随任期与提交数量增长。模拟整条报文丢失和原子持久写，未模拟撕裂写。

故障轨迹以种子 91 运行 30,000 步，包含随机丢包、乱序、双向和非对称分区、
宕机与重启。每步记录全部故障选择，删除步骤时不会重新抽样。
独立进程模型核对存活集合，持久化观察器检查任期、同任期投票和投票先于回复。
再次生成两条完整轨迹，比较事件统计、全部已提交记录和各节点终态。
另用 500 轮可靠投递与独立顺序寄存器模型对照，检查每轮的成员、索引及所有节点值。
三分配器用例从 5 名投票者扩至 7 名，宕机节点由快照追赶，最终七个值 42 的和为 `294`。
定向测试覆盖少数分区旧领导者的冲突后缀、两侧分别缺多数、领导者被移除、投票和追加前断电、
首次写入分配失败后原地重试。

## ALG-092 · 多版本快照与 Cahill SSI

`Mvcc.new()` 建立一个空的 u64 键值库。每个 `db.begin<db.ref>()` 返回一个
`TxHandle`，同时记录当前提交时钟。事务可以交错执行，同一个实例的各次方法调用
由调用方串行调度。`tx.id()` 返回可复制的归属标识，允许在提交后检查
`snapshot`、`conflicts` 与 `danger`，读写仍需借用存活的线性句柄。
[跨实例 ID](reject/alg_092/src/main.fl) 触发 E2237。
事务必须由 `db.commit(tx)` 或 `db.abort(tx)` 消费一次，
[遗漏消费](reject/alg_092_linear/src/main.fl) 触发 E7409。

`read(tx.ref, key)` 先查私有写集，再沿同键版本链查找不晚于快照的最新版本。
`write(tx.ref, key, value)` 覆盖本事务的暂存值，传入 null 表示删除。
`scan(tx.ref, Predicate { lo: a, hi: b })` 返回闭区间内可见键数和模 2⁶⁴ 的值和，
若 a 大于 b 则区间为空。`current(key)` 只读最新已发布状态，不参与事务。
提交先检查整个写集。同键有快照之后提交的新版本时，返回
`SerializationFailureErr.WriteConflict`。通过全部检查后才发布版本链并推进时钟。
读、写及扫描在修改逻辑数据前预留全部容量。分配失败后可重试或显式中止。
提交和中止本身均不分配，提交失败时句柄已经消费，暂存版本不会发布。

每次点读或区间读都登记 SIREAD，即使区间当前没有键。
在读侧查找快照之后的并发写入，在写侧查找覆盖该键的并发读锁。
已提交事务的读锁仍可捕获交错写入，事务区间无重叠时不建边。
对同一读者、写者只建一条 rw 反依赖边。每条新边同时连接读者的入边和写者的出边，
立即记录 A → B → C。允许 A 与 C 相同，因此两个事务的写偏序也能被捕获。

`danger(tx.id())` 可在提交前观察仍然有效的候选。中止后关联边不再参与判断。
提交时将当前事务视为下一位提交者，检查它参与且其余参与者都已提交的候选。
若 C 先于 B 且不晚于 A 提交，则拒绝本次提交，返回
`SerializationFailureErr.DangerousStructure` 和三者的记录序号。
最近候选失效或次序不满足时，会重新检查其他候选。
SSI 使用危险结构作为保守判据，可能回滚实际可串行化的历史。

此测试引擎保留全部历史，不做垃圾回收。空间随事务、不同键、版本、读锁和唯一冲突边
总量线性增长。键目录线性查找。读锁与写版本通过扫描互相匹配，冲突边按端点链接。
提交最坏扫描所有相邻 rw 边对。

三分配器金样例中，两名值班者都读到总值 18，并分别试图移除自己的记录。
第一笔提交成功，第二笔回滚，最终只剩 11，摘要编码为 `1181811`。
种子 92 的 500 组历史以整份快照及独立提交次序枚举作对照，逐组检查至多六种串行重放。
另测已提交读锁引发的三事务幻读环、多个旧快照、墓碑后重插、整批写冲突回滚与显式取消。
错误处理的线性消费另见[最小复现](../../../issues/0453-error-handler-consumes-linear-resource-yet-reports-e7409/README.md)。

## ALG-093 · ARIES 与补偿日志

`Aries.new(pages, transactions)` 创建一个内存磁盘模型，页号、事务槽号和 LSN 均从零开始。
每页包含两个 u64 单元。调用方串行调度 `begin(tx)`、`update(tx, page, slot, value)`、
`commit(tx)` 和 `flush(page)`。同一页的不同单元可以交错写入，同一单元在提交前由写者独占。
提交只强制写入日志，允许未提交的脏页先落盘。已提交的事务槽再次使用前写入 END。
`durable(page, slot)`、`page_lsn(page)` 读取磁盘状态。`power_loss()` 清空易失状态并离线，
`recover()` 从磁盘重新恢复，成功后允许继续写入。

日志以 44 字节小端帧同步追加。帧头占 24 字节，包含离散标签、位域、物理 LSN、
事务和页号、prevLSN、undoNextLSN。两个 u64 镜像之后是前 40 字节的 CRC32C。
读取每条记录时校验 CRC、帧位置、标签、保留位、索引和链接方向。
在 `checkpoint_begin()` 和 `checkpoint_end()` 之间可以更新、提交、重用事务槽和刷页。
检查点保存开始时的活跃事务表与脏页表，完整写入后才切换主记录。

1. Analysis 从最近完整检查点的开始记录扫描。按较新 lastLSN 合并事务状态，
   保留每页最早的 recLSN。未完成检查点不会覆盖主记录。
2. Redo 从最小 recLSN 开始，对脏页按 pageLSN 重演所有缺失的更新与补偿日志，
   包括未提交事务。每个变更页最终刷一次。
3. Undo 先为已提交事务补 END。最大堆按全局 LSN 降序交错撤销未提交事务。
   每次先强制写入补偿日志 CLR，记录反向镜像和下一条待撤销的 LSN，再刷数据页。
   再次断电后 Redo 可补上缺失的刷盘，Undo 遇 CLR 沿 undoNextLSN 跳过已补偿的更新。

每次实际写页前触发 `DiskIo(phase, page, lsn)`。处理器从 1 开始计数，
在第 K 次返回 false 即保留旧页、丢弃缓存并返回 `RecoveryErr.PowerLoss`。
阶段取 normal、redo 或 undo。给定 U 次待撤销更新，假定重做能完成，
每次 Undo 断电都至少持久化一个新 CLR，最多 U 次断电后再启动一次即可完成。
成功后再次恢复不追加日志、不刷页。若同一重做写入持续失败，恢复需等待磁盘可写。

模型假定日志帧、主记录切换和整页写入原子完成。保留全部日志，不模拟撕裂写或文件系统。
页数和事务槽数各至多 2³¹−1，日志最多 2³¹ 帧。重做前检查回滚链并为堆、CLR 和 END
预留容量。分配失败时磁盘页和日志不变，可在同一实例重试。设涉及的日志长度为 L，
页数为 P，事务槽数为 T，恢复时间为 O(L + P + T + (U + T) log(T + 1))，
另需 O(T) 的堆和 O(U + T) 的新增日志空间。

三分配器用例将恢复后的四个值 7、0、0、17 编为 `7000017`。
种子 93 驱动 500 轮，上一轮磁盘镜像作为下一轮初值，独立模型只应用已提交的写入，
对照四个单元和 CLR 总数。另测每个刷盘边界、连续四次 Undo 断电、事务槽重用、
独立 CRC32C 向量、非法链接、保留位和恢复分配失败后重试。

## ALG-094 · Fugue 文本与可交换树移动

操作使用全局唯一的 `Stamp { time, site }`。发送者须令逻辑时钟严格大于已观察的依赖，
同一标识只表示一种操作。接收端按时间和站点排序，`deliver` 对重复消息返回 false。
不支持把不同内容伪装成相同操作。四字节本地元素句柄保留原始物理槽，
跨副本传递逻辑标识，跨文档误用句柄见 `reject/alg_094`。

`insertion(position, byte)` 按可见字节位置产生 Fugue 插入。前驱没有右孩子时挂为右孩子，
否则挂在右子树最左端的左侧。兄弟按标识升序排列，中序遍历保留并发输入段。
删除只隐藏目标，仍遍历其后代。先到的子节点会等待父节点，删除也可以先于目标到达。
重建只需已分配的列，按时间倒序头插并二分查找依赖，耗时 O(m log m)，
按位置访问一次最坏 O(m)。m 是已接收操作数，文本按字节处理，不自动维护 Unicode 边界。

树节点预先固定，0 为根，其余初始都直接指向根。迟到的移动先逆序撤销其后的有效移动，
再正序重放该后缀，按重放时的祖先链判断环。无效端点、移动根和成环操作均无效果，
日志保留这些操作以便下次重判。重放 k 条移动，最大树高 h，计入有序索引插入后为
O(m + k h)。两类操作共用日志，不回收墓碑。三分配器检查失败时不发布半条日志。

种子 94 的 500 组历史以相反的随机排列投递到两个副本，额外注入重复操作。
逐字节比较两段并发输入、插入锚点、墓碑后的元素身份和全部树父指针，
并与直接构造的可见序列和树比较。另测局部定位、失效移动重判与跨增容引用。

## ALG-095 · 增量拓扑排序与最短死锁环

`WaitGraph.new(n)` 固定任务集，`task<g.ref>(i)` 返回归属当前图的四字节句柄。
`add_edge(u, v)` 表示 u 等待 v。允许平行边。成功时 `position(u) < position(v)`。
`CycleDetectedErr.Deadlock` 携带两个端点和边数 k，`witness(0..=k)` 逐项读出闭合路径
u、v、…、u，含自环。下一次插入成功时见证失效，再次成环时替换，分配失败时保留。

按 Pearce–Kelly 的双向受影响集重排。正序插入均摊常数时间。逆序时只在两个端点的
旧秩区间内展开搜索。按层从 v 出发首次到达 u 即得到最短回路，因为原图无环且所有旧边
都严格升秩，任何返回路径都在该区间内。未到达时从 u 反向搜祖先。祖先和后继集合不相交，
按原有秩序分别填回受影响的位置，祖先在前，其余顶点的秩不变。扫描区间宽度 w、
访问邻接项数 d 时耗时 O(w + d)，图与可复用队列等共占 O(V + E) 空间。
新边先进入未链接槽，拒绝时截断，成功后才发布双向邻接表头。

种子 95 生成 500 步插入和重启。独立距离矩阵按新边松弛所有点对，校验拒绝与最短环长。
逐边验证闭合路径、检查未受影响区间及失败前后的秩和双向边数。
三分配器用例覆盖两条不同长度的返回路径及带边扩容失败。另测空图、自环、平行边和
1025 个任务的等待链。`reject/alg_095` 复现跨实例访问。

## ALG-096 · 工作窃取归并、Blelloch 扫描与 Strassen 乘法

Workers.new(threads) 创建 1 到 16 个 parallel_kit 工作线程，使用池的区间尾领、头窃取策略。ForkJoin.new(limit) 预留结果区，limit 最大 2²⁴ 个 u32。merge_sort 按输入的最大值补至二次幂，在任务内递归排序八项叶块，之后每层并发合并。scan 零填充后执行分块上扫和下扫，间隔树由提交者归约与分发，返回总和。multiply 接收行主序、边长为二次幂的方阵，顶层并行七项乘积，任务内递归到 2×2 叶块。两者均按模 2³² 运算。result() 借用最近结果，扫描给出排除自身的前缀和。形状错误返回 PoolErr.InvalidRange。

提交线程自行分配两块独立的分支暂存区，separated 约束它们的 buffer，任务编号按奇偶选区和按商选槽，同一区内不相交由槽宽和编号保证。输入保持只读，任务只收到本槽，提交者同步等待，检查 release/acquire 计数后才按编号回收结果。工作线程使用池的线程安全默认分配器，三分配器和七个注入点覆盖算法结果区及各层重用的分支区。四路 SIMD 搬运和矩阵加减已执行。流水线属性仍受 E2001 阻塞。

默认对 1 到 16 个线程逐一比较全部 1001 个排序值和扫描值以及 32×32 矩阵每个元素，可给程序传入 `--threads 8` 选择这组验证的线程数。另有 500 轮四线程随机测试，以插入排序、顺序求和和朴素三重循环逐项核对。固定降序输入乘单位阵，与排序和扫描结果一起按位置加权得到 3697200。

## ALG-097 · Chandy–Lamport 快照与 Dijkstra–Scholten 终止

三名银行进程各自持有一次性延续与独立栈帧，任一进程都可在两笔转账扩散期间发起快照。按通道 FIFO 交付，首次标记冻结余额，其余输入通道继续累计在途金额直到相应标记抵达。以发送和接收前缀逐边验证一致割。首次激活保留父债，其余工作立即回执，待子债归零再沿父边返回信号。`Cut.commit` 线性消费结果，检查余额守恒、回执数与清理数。

三分配器覆盖消息日志和栈池的独立分配与回收。真实切换使用由调用者提供的默认分配器栈池，自定义池与处理器的组合因 [问题 0454](../../../issues/0454-capturing-effect-loses-stack-pool-allocator/README.md) 暂挂。静态入口上界检查为 64 KiB，最多 64 次后续转发。500 个随机调度与直接计算最终收款人的账本比对。[问题 0455](../../../issues/0455-leaf-function-stack-bound-unproven/README.md) 记录派生 Eq 等调用的保守栈界结果，静态查询不包含 LLVM 最终机器帧的复核。

## ALG-098 · Wing–Gong / Lowe 线性化检验

`Call<Op, Res>` 保存一次已完成操作的 `invoke_t`、`resp_t`、`op`、`res`。
两个时刻均为 u64，须使用所有线程共享的单调时钟。允许任意记录顺序。
当且仅当 A 的返回严格早于 B 的调用时，A 必须排在 B 前。
同一时刻的调用先于返回，端点相接的区间视为重叠。若采集端还要表达同一线程
连续调用的先后关系，应分配不同的逻辑时刻。未完成调用需在录入前单独处理。

`Linearization.check(Spec, initial, history.as_slice())` 选择串行规范和初始状态。
`linearizable()` 表示是否存在合法顺序。成功时 `at(i)` 返回串行见证第 i 步的
输入下标，空历史成功并返回空序列。拒绝时 `failed_states()` 和 `cache_hits()`
分别给出缓存的失败状态数量和复用次数。时间倒置报 `InvalidInterval { index }`，
超过 2³¹ − 1 条记录报 `IndexSpace`。分配失败单独沿错误行传播。

使用方实现 `SequentialSpec<State, Op, Res>` 的运行期 `step(state, op, res) -> ?State`。
状态必须满足 Copy 和 Eq，操作与返回值必须满足 Copy。若响应不合法则返回空，
否则返回下一状态。规范应确定且无外部副作用，状态之间的相等关系必须保留未来行为。
较大对象可用不可变快照的稳定编号建模。编译期的 `accepts(initial, serial)` 是同一
协议的第二相，金样例使用 Register 的编译期实现，不要求只在运行期使用的规范提供第二相。

| 规范 | 初始状态和操作 | 观察值 |
| --- | --- | --- |
| Register | u64，RegisterOp 的 load、store、swap、fetch_add | store 为空，其他操作返回旧值，加法按 u64 回绕 |
| Queue / Stack | Slots<N>.empty()，ChannelOp 的 push、pop | push 为空，pop 返回队首或栈顶，空容器返回空 |
| Mapping | Slots<N>.empty()，MapOp 的 get、put、remove | 返回操作前的值，不存在时为空 |

容器模型的元素与观察值分别为 u64 与 ?u64。无界队列和栈模型要让 N 足以容纳所有
尚未取出的元素，例如取本段历史的 push 总数。映射键为 0 到 N − 1 的槽号。
超出模型容量的插入或访问不会构成合法步骤。

热列存双链表前后继，冷列存时刻、调用标记和记录下标。按时刻稳定归并排序之后，
四字节事件视图按需投影冷列。每层只尝试第一个返回事件之前的调用，
恰好枚举当前实时时序的所有极小元。规范接受后同时摘下调用和返回节点。
回溯按相反顺序恢复，保存的链接在两端点相邻时也适用。搜索使用显式栈。
见证校验直接按原始时间区间逐对检查，并重放每步响应。

完成集合用多个 BitVec<64> 表示，按字旋转后异或折叠，撤回单个操作可增量还原键。
记忆化只缓存所有候选均已失败的状态。查找必须比较精确对象状态及每一个位集字，
因此相同操作集合产生的不同对象状态、不同集合产生的折叠哈希碰撞均不会误剪。
设历史长度为 n，缓存 f 个失败状态。对定长状态，事件表及栈占 O(n) 空间，
缓存占 O(f × (1 + ⌈n / 64⌉))。排序 O(n log n)，摘除和恢复每对端点为 O(1)。
并发度高且几乎没有等价状态时，搜索仍可能枚举阶乘数量的排列。

三分配器金样例含两次重叠写入和一次后续读取。编译期穷举六个排列，
唯一合法的输入下标顺序为 [1,0,2]，按一基十进制编码为 `213`。
种子 98 的 500 步对拍独立穷举每段六次操作的所有排列。
另测同集异状态、跨字哈希碰撞、同刻端点、空历史及非法区间。
实测用两条 OS 线程各执行 33 次原子 fetch_add，以屏障保证对应调用区间重叠。
共享 seq_cst 时钟记录调用与返回，计数器使用 acq_rel。检验器先接受 66 条真实记录，
随后拒绝篡改末条返回值的历史。线程调度不参与确定性摘要。

## ALG-099 · 列式连接与滑动窗口

`Plan` 描述按键升序输入的过滤阈值、连接策略、分区窗口宽度和稳定 Top-K。右侧控制字按 16 个一组做 SIMD 标签探测并验证完整键，碰撞和重复项保留输入顺序。归并路径仅移动左右范围。过滤、投影与窗口累计不保存连接中间表。`visit` 通过内联效应推送，`pull` 由栈池切换的类型化一次延续按行恢复。两者均使用至多 32 项的有界窗口与排名。内存哈希索引和原始输入列由分配器持有，未提供磁盘溢写。

500 组刻意碰撞的输入对照四种执行组合与独立物化排序。测试还覆盖多组探测、空结果和相同得分。运行检查池槽归还，本项未验证含动态索引的完整调用链机器栈界，F13 管线属性仍受 E2001 阻塞。

## ALG-100 · 旋转标签字节码与增量三色回收

单字 `Value` 把浮点原位模式旋转 16 位，统一 NaN 编码后将预留标签分给布尔、空值、48 位小整数和对象。对象由 24 位槽号和 24 位代数组成，代数耗尽的槽不再复用。编译期生成无碰撞的低半字节调度表并做静态字节码检查，运行时也核对完整操作码。八寄存器机器支持二元对象、数值计算和单捕获读取闭包，显式关闭时将寄存器引用提升到堆。未实现多捕获或任意函数调用栈。

每条指令推进一项标记或清扫工作。以纪元翻转代替清白遍历，线性写凭证保存删除前的旧边，Yuasa 删除屏障和新边着色维持快照和强三色约束。测试在灰父节点扫描前删边，检查本轮存活、下一轮清除与槽位复用。500 步堆链表与数组栈逐步对照。

## 参考来源

- **ALG-091**：Diego Ongaro & John Ousterhout, *In Search of an Understandable Consensus Algorithm* (USENIX ATC 2014)；Diego Ongaro 博士论文 (Stanford, 2014)。
- **ALG-092**：Michael J. Cahill, Uwe Röhm & Alan D. Fekete, *Serializable Isolation for Snapshot Databases* (SIGMOD 2008 / *ACM TODS* 2009)；Hal Berenson et al. (SIGMOD 1995)。
- **ALG-093**：C. Mohan, Don Haderle, Bruce Lindsay, Hamid Pirahesh & Peter Schwarz, *ARIES: A Transaction Recovery Method Supporting Fine-Granularity Locking and Partial Rollbacks Using Write-Ahead Logging* (*ACM TODS* 1992)。
- **ALG-094**：Matthew Weidner & Martin Kleppmann, *The Art of the Fugue: Minimizing Interleaving in Collaborative Text Editing* (arXiv 2023 / *IEEE TPDS* 2025)；Martin Kleppmann, Dominic P. Mulligan, Victor B. F. Gomes & Alastair R. Beresford, *A Highly-Available Move Operation for Replicated Trees* (*IEEE TPDS* 2021/2022)。
- **ALG-095**：David J. Pearce & Paul H. J. Kelly, *A Dynamic Topological Sort Algorithm for Directed Acyclic Graphs* (*ACM JEA* 2006)。
- **ALG-096**：Robert D. Blumofe et al. (Cilk, PPoPP 1995)；Guy E. Blelloch, *Prefix Sums and Their Applications* (1990)；Volker Strassen (*Numer. Math.* 1969)。
- **ALG-097**：K. Mani Chandy & Leslie Lamport (*ACM TOCS* 1985)；Edsger W. Dijkstra & Carel S. Scholten (*IPL* 1980)。
- **ALG-098**：Maurice P. Herlihy & Jeannette M. Wing (*ACM TOPLAS* 1990)；Jeannette M. Wing & Chun Gong (*JPDC* 1993)；Gavin Lowe, *Testing for Linearizability* (*Concurrency Comput.: Pract. Exper.* 2017)。
- **ALG-099**：Goetz Graefe (Volcano, *IEEE TKDE* 1994)；Thomas Neumann (Push-based compilation, *PVLDB* 2011)；Peter Boncz, Marcin Zukowski & Niels Nes (MonetDB/X100, CIDR 2005)。
- **ALG-100**：IEEE 754-2019（NaN-boxing 与旋转指针标签）；Edsger W. Dijkstra et al. (三色标记, *CACM* 1978)；Taichi Yuasa, *Real-Time Garbage Collection on General-Purpose Machines* (*J. Syst. Softw.* 1990)。
- 汇总表见 [THIRD_PARTY_NOTICES.md](../../../THIRD_PARTY_NOTICES.md#6-grand-challenge-benchmark-suite-testsgrand_challenge)。
