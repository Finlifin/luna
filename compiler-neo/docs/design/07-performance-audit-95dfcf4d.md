# 2026-12-23 性能排查 · 95dfcf4d

复测范围为 Stage‑0 检查与自举、Stage‑1 验证器并发、普通 TPDE 构建与映射缓存。代码审查还覆盖了增量会话、调度、内存分配和 ELF 水合。优先级沿用[性能修复计划](06-performance-repair-plan.md)。本次没有修改编译器、库语义或测试预期，也没有在旧提交上跑对照。以下结果描述当前版本，不能直接归因为本轮 pull 引入的回归。

Linux x86‑64，Ryzen 9 9950X3D，16 核 32 线程，约 30.5 GiB RAM。Stage‑0 是当前源码经 Cargo release 构建的 Rust 编译器，SHA‑256 前缀 `71ca1e6f0750`。Stage‑1 由该 Stage‑0 以 **O1** 构建，前缀 `c62ee83753fb`。两者均使用当前 library。已有的 `match_dag_emit.rs` 差异仅为排版。各次命令串行执行，缓存目录彼此隔离，仅在同组明确复用。保留系统页缓存，未绑核。除特别标明的中位数外均为单次定位样本。不可与其他主机或 O3 自举数字直接比较。

## 优先处理

1. **日常构建先查镜像读取。** freight 的无编辑热构建耗时约为禁用缓存的 5.3 倍，仅 IIR 阶段就多出约 26 秒。优先拆分计时，并对照映射与本地表的行读取次数、重复解码量和锁次数。
2. **Stage‑0 先限制重复分析。** 366 字节的合法程序仅分析就要 6 秒。嵌套循环每深两层，时间增加到约 4.3 倍。并行场景另有 trait 匹配缓存的共享读锁瓶颈。
3. **Stage‑1 先复核诊断差异，再优化最慢声明。** 验证器在 1、4、16 个 worker 下都报同样的 9 个错误。单个推断任务稳定占用约 26 秒，继续加线程对它帮助很小。步长和位反转是横跨多个阶段的 O1 热点。

## 实测

### Stage‑0 嵌套循环

单文件只有一个 `pub fn run(x: bool)`，嵌套 d 个 `while x`，每层循环体末尾都有一个无条件 `break`。18 层也只有 366 字节。先用 4 层预热同一份上游缓存，再测更深的输入。各输入都通过检查。

| 深度 | 三轮分析与验证时间（毫秒） | 中位数（毫秒） |
|---:|---|---:|
| 8 | 4.6 / 5.6 / 5.0 | 5.0 |
| 12 | 72.6 / 72.9 / 74.4 | 72.9 |
| 14 | 313.6 / 314.1 / 317.2 | 314.1 |
| 16 | 1375.1 / 1393.7 / 1389.7 | 1389.7 |
| 18 | 6006.0 / 6056.0 / 6055.6 | 6055.6 |

[内存效应分析](../../../compiler/fcu_verify/src/memory_effects.rs#L6489)在每个循环上至少执行一次迭代，随后执行最终诊断遍历。即使外层处于抑制诊断的中间轮次，内层仍会再次执行这两个步骤。在这个没有回边状态变化的样本上，递归进入内层的次数按深度翻倍。每次又要克隆状态、捕获快照并记录退出路径。轮数上限只约束单个循环。对应逻辑早于此次同步。

从 12 到 18 层，中位时间为原来的 83 倍。另采样一次 16 层检查，perf 共 347 个样本。按本次进程树全部用户态周期加权，四个 Vec 克隆实例合计 37.33%，分别持有 ResourceNode、ResourceNodeId 小向量、LocalIdx 小向量及 u32 小向量。样本较少，只用来定位复制成本。

优先考虑把不动点与诊断分离，或按稳定入口状态复用内层传递结果。验收要覆盖 break、continue、状态拓宽、失效位置、足迹及清理顺序。简单跳过最后一遍会遗漏语义工作。

### Stage‑0 构建 Stage‑1

O1 冷构建使用 12 个 worker，成功。内部用时 138.99 秒，保护脚本记录峰值 5,640 MiB。elaboration 与验证占 104.85 秒，CGU 并行编译占 22.86 秒，链接只用 0.052 秒。29,926 次 `mono.verify_spec` 累计 64.58 秒。嵌套或并发计时不能与外层墙钟直接相加。此配置生成普通对象，不能验证 release ThinLTO 的并行效率。

### 检查 compiler-neo/verify

两代编译器都用真实 sysroot 和 `--no-cache`，每轮独立进程。在 Stage‑1 打开 `LUNA_VERIFY_TIMINGS=1`，两代都记录 perf 用户态周期。CPU 秒与上下文切换包含保护脚本开销。两代的检查结果不同，不能直接用墙钟比评价两者快慢。

| 编译器 | worker | 墙钟秒 | CPU 秒 | 上下文切换 | 峰值 MiB | 退出码 |
|---|---:|---:|---:|---:|---:|---:|
| Stage‑0 | 1 | 29.270 | 29.218 | 672 | 1156 | 0 |
| Stage‑0 | 4 | 13.343 | 33.583 | 13,212 | 1180 | 0 |
| Stage‑0 | 16 | 9.809 | 72.343 | 156,478 | 1254 | 0 |
| Stage‑1 | 1 | 261.802 | 261.303 | 3,012 | 335 | 1 |
| Stage‑1 | 4 | 123.133 | 268.571 | 87,090 | 334 | 1 |
| Stage‑1 | 16 | 98.389 | 294.454 | 448,737 | 335 | 1 |

**Stage‑0 的共享读锁热点。** 三档均成功。从 4 增至 16 个 worker，墙钟减少 26.5%，CPU 时间增至 2.15 倍，切换次数增至 11.84 倍。按 perf 全部用户态周期计算，[find_matching_trait_impl](../../../compiler/fcu/src/fcu.rs#L1190) 自耗依次为 3.92%、7.46%、30.18%。16 worker 时，函数内 76.36% 的采样周期落在 0x119691d，紧跟获取读锁的 `lock cmpxchg`。该跳转通向 `RawRwLock::lock_shared_slow`，后者在全进程自耗 17.14%，包含其他锁。采样指令偏移不能直接解释为 CAS 失败率或等待秒数。

没有额外刚性假设时，即使命中也要读共享缓存。任何一项[发布计数](../../../compiler/fcu/src/fcu.rs#L800)变化都会使整个旧代失效，下次对应写入会清表。建议按 worker 复用同一代的少量热键，单独统计各代命中、清表和重复求解，不能把带假设的答案串用。还有一处可独立优化的拷贝，[判断名义类型是否要求精确使用](../../../compiler/fcu/src/resources.rs#L114)只问桶是否为空，[查询](../../../compiler/fcu/src/tables.rs#L871)却复制整个非空桶。应让冻结索引和动态索引都支持直接判空。

**Stage‑1 三档均为失败路径。** 去掉计时和最终汇总后，诊断正文 SHA‑256 前缀同为 `a9e7869be12b`，包含 1 个 E7301、7 个 E7302、1 个 E7306 和 22 个 W2901。私有验证有 299 个批次，准备 3,554 项、推断 4,275 项、最终认证 2,240 项。55 批仅有一个任务。认证数量受前序错误影响。完整自举尚未验证。

Stage‑1 报错中有 [内存操作超出声明](../../fcu/src/concurrency_tests.fl#L581)、[视图失效后继续使用](../../verify/src/memory_effects.fl#L1502) 和 [局部地址逃逸](../../verify/src/memory_tests.fl#L1319)。应先核对两代的效应与生命周期契约，保留拒绝例。按 1、4、16 个 worker 排列，私有验证批次墙钟求和分别为 169.09、82.81、71.68 秒，其中 874 项的准备批次单线程耗时 35.17 秒。声明 26493 单线程耗时 26.20 秒。

**宽批次提速，长尾未变。** 从 4 增至 16 个 worker，墙钟减少 20.1%，CPU 时间增加 9.6%，切换次数增至 5.15 倍。874 个成员的准备批次从 9.015 秒降至 3.035 秒。另一个仅 4 个成员的推断批次从 26.095 秒降至 26.063 秒，最慢任务均为声明 26493。16 个 worker 时，该批成员历时总和 26.710 秒，最慢成员占其中 97.6%。另一个 18 成员批次由 27844 主导，两档均约 8.47 秒。声明号只对本次输入有效。按首个 Stage‑1 样本为零点，4 worker 第 80–100 秒、16 worker 第 60–80 秒的采样各只出现一个活跃线程。没有把采样空白算作锁等待。

**O1 下的常量开销。** 4 / 16 worker 全程，`bit_reverse` 自耗为 6.53% / 6.33%，`stride_of` 各泛型实例合计 4.67% / 4.79%。[Vec.slot_address](../../../library/std/collections/vec.fl#L28) 用 [stride_of](../../../library/builtin/mem/raw.fl#L381) 计算元素步长，[usize_max](../../../library/builtin/mem/raw.fl#L139) 反转常量 1 再做饱和减法和按位或。在本机的 `Vec<usize>` 地址计算中，反汇编仍可见 0x1eb22a 调用 stride_of、0x1567e1 调用 usize_max、0x158856 调用 bit_reverse。三个函数分处不同的 .flobj。即使 T 已知，步长也没有折成常量。不能将全部 bit_reverse 样本归给 Vec。另一个高频入口 [Slice.slot_address](../../../library/builtin/mem/slice.fl#L42) 每次重新走检查版步长和加乘。优先让目标布局常量在跨模块分片之前可折叠，保留零大小、对齐和溢出检查。

**跨单元内联。** [SemanticPool.tag_of](../../pool/src/pool.fl#L257)、[Lane.tag_of](../../pool/src/storage.fl#L118) 和 [Pages.read](../../pool/src/pages.fl#L32) 有内联标注，实际进入三个不同的 [CGU](../../../compiler/fcu_iir/src/cgu.rs#L310)。O1 机器码在 0x4bedfd 仍跳转至 Lane.tag_of，0x4cba93 仍调用 Pages.read。16 worker 下三个函数自耗分别为 1.77%、2.56%、1.65%。应检查跨单元可见性和小函数导入，同时保留目标特性约束和代码体积预算。这些地址仅用于核对上述二进制。

**验证热点随阶段变化。** 4 worker 第 35–40 秒窗口中，Machine.run、Slot.action、Program.for_local、Machine.event、Slot.incoming 自耗合计约 38.9%。第 80–100 秒的单线程窗口中，DependencyGraph.insert 占 3.06%，bit_reverse 与 stride_of 合计 14.86%。第 100–110 秒，Search.choose、ImplOverlay.collect、add_range 合计约 14.4%。[选择器](../../resolution/src/search.fl#L334)在逐层提前退出之前已[构建全部层的候选向量](../../resolution/src/overlay.fl#L217)，两相并存还会分层复制。抽象头在映射镜像上会[逐行解码后再过滤](../../resolution/src/overlay.fl#L331)。应按层惰性取候选并复用静态区间，保留同层歧义、跨阶段优先级和未决条件。

**分配器复核。** [slab 自旋函数](../../../library/std/mem/slab.fl#L256)在这版独立发射。按反汇编识别 pause 到回跳的区间 `spin_lock_addr + [0x40, 0x51)`，16 worker 样本中只占约 0.008%，不包括被调用的原子读取函数、首次 CAS、重试和其他锁。通用原子操作的全部周期不能视为等待。此次未与旧分配器做同机消融。


### Stage‑1 构建 freight

`build demos/freight --backend=tpde --opt-level 0 -j 8`，使用默认水合模式。这里只衡量普通构建，[单独选择 hotpatch](../../driver/src/native_hotpatch.fl#L1184)有自己的提前返回路径。

| 条件 | 编译器墙钟秒 | elab+verify | iir-lower | codegen | hydrate | other |
|---|---:|---:|---:|---:|---:|---:|
| 空目录 | 73.052 | 16.748 | 26.406 | 3.608 | 0.005 | 25.896 |
| 原目录、无编辑 | 47.138 | 16.791 | 26.381 | 3.600 | 0.005 | 0.007 |
| 再次热构建，开采样 | 48.196 | 17.148 | 26.964 | 3.708 | 0.005 | 0.007 |
| 禁用缓存 | 8.825 | 6.346 | 0.548 | 0.262 | 0.005 | 0.008 |

**无编辑热构建用时约为禁用缓存的 5.3 倍。** 为排除输出路径的影响，又用同一路径依次禁用、启用热缓存、禁用，耗时分别为 8.918、47.605、8.882 秒。不计 perf 轮次，热构建中位数 47.372 秒，禁用缓存中位数 8.882 秒。首次热构建比首次禁用缓存多用 38.31 秒，其中 IIR 阶段多用 25.83 秒。热构建消耗 50.68 CPU 秒，禁用缓存消耗 25.06 CPU 秒。热构建也有收益，峰值 RSS 从 154 降到 105 MiB，解析和 HIR 更快。两条路径的并行程度不同，差值包含重复工作与并发效率变化。

七次均为 478 个单元、534 个产品。启用缓存时 ELF 的 SHA‑256 前缀稳定为 `52490445b9de`，禁用时为 `f680967affc0`。两组 `.text` 长度相同但内容不同，`.rodata` 相同。用 district.map、300、32 运行两组产物及同路径三次复测产物，五份 CSV 逐字节一致，均为 11,678 字节，SHA‑256 前缀 `ce210041eddf`。此例不能证明两种机器码对所有输入等价。

无编辑时，分析与 IIR 阶段合计占 91.6%。[实例发现、后端快照、布局环境和只读数据收集](../../driver/src/native_pipeline_lower.fl#L392)都计入 iir-lower。普通热路径仍完整降码和发射。冷路径上[生成上游缓存再挂载](../../driver/src/semantic.fl#L1444)缺少单独的计时，不能把 other 全部归到该函数。

热构建的 `cycles:u` 样本按 period 加权，限 Stage‑1 可执行文件内，合并同名泛型实例。[MappedBytes.checked](../../pool/src/mapped_bytes.fl#L118) 占 15.33%，[flimg_reader.uint](../../fcu/src/flimg_reader.fl#L86) 占 13.89%，[Mapping.get](../../../packages/mmap_kit/src/mapping.fl#L97) 占 5.20%。仅这三个函数的自耗合计约 34.4%。`uint` 对每个字节调用 get 并移位拼装。另有 ConstPtr.add 与 raw_read 等通用原语，未采集调用栈，不能将其全部算作镜像开销。应先复用已验证区间，在保留越界检测、端序和非对齐语义的条件下批量读取。

## 可由源码确认的额外工作（23 项）

以下各项按触发条件列出。复杂度描述的是对应代码段。没有单独计时的项不能据此推算端到端收益。

### 映射镜像与热构建

| 触发路径 | 多做的工作 | 修复时须保留的行为 |
|---|---|---|
| [映射类型池](../../pool/src/pool.fl#L226)读取一个 tag、data 或长度 | 每次 `lookup_mounted` 获取同一把读锁，经过行验证后仍[重解整行](../../pool/src/readonly.fl#L240)，包括两段哈希、tag、data 和 len。即使页已校验，[每个字段](../../pool/src/mapped_bytes.fl#L118)仍会计算块范围和读位图。[读锁](../../../library/std/sync/locks.fl#L227)会写共享计数。 | 把已验证的行视图绑定在挂载代次内，保留越界、块校验、重定位和卸载的生命周期约束。 |
| [变长载荷](../../pool/src/pool.fl#L297)逐项取值 | `extra_word` 先取行，再判断角色，再取值。映射的 `read_word` 又加锁并调用 [read](../../pool/src/readonly.fl#L365) 重新取行。`effect_qualified` 第 i 项从第 0 项重新执行角色状态机，按序读取 n 项要执行 n(n+1)/2 步。 | 为顺序遍历提供保留状态的读取器，随机读取仍需正确区分 term、decl、symbol 与标量。 |
| [读取关联成员](../../fcu/src/flimg_decl.fl#L867) | 先经 `metadata` 调用 `decl_view`，再直接调用一次。每次都[重读四处尾表计数](../../fcu/src/flimg_decl.fl#L546)并验算区间。`field_type` 每字段重取 metadata。 | 按行复用已校验的偏移和范围，保留行角色、句柄和整段长度检查。 |
| [挂载后验证别名](../../verify/src/alias_domain.fl#L319) | 正向 trait 索引和[名义主体索引](../../verify/src/alias_domain.fl#L1098)只缩小本地候选。映射侧仍按查询扫描整条 lane，去重发生在解码之后。每次 [impl_entry](../../fcu/src/flimg_impl.fl#L183) 又计算表头和三段边界。 | 按镜像构建兼容重定位的只读索引，与全扫描对照泛型、负实现、竞争和未知头。 |
| [实例需要未装入的源码](../../driver/src/pipeline_session.fl#L850) | 每次未完全命中都进入 [hydrate_closure](../../driver/src/pipeline_session.fl#L488)，重扫首个映射 lane 的全部 impl，重建反向桶和访问集合，并再次入队通用候选。H 次缺失、I 个 impl，仅建桶即有 H×I 行读取。 | 在同一 Sources 会话复用索引，区分签名已装入与正文已扫描。 |
| [单文件还原](../../driver/src/pipeline_session.fl#L257) | 有源码快照时按路径线性找文件，随后逐次新建 SourceMap，为文件号 i 插入 i 个空文件。若依次还原 0 至 F−1，空文件插入共 F(F−1)/2 次。 | 建立快照路径索引，允许稀疏文件号或复用原始映射，保持诊断文件身份与覆盖层。 |
| [派生还原](../../driver/src/pipeline_session.fl#L731) | 每个需要还原的源文件都可能对全部已装入文件重跑 [expand](../../driver/src/derivations.fl#L251)，然后按源和序号线性匹配。[这里](../../driver/src/semantic.fl#L631)和还原路径还反复 `remove(0)`，按 [Vec 实现](../../../library/std/collections/vec.fl#L505)会搬移 G(G−1)/2 个 FileHir 头。 | 按源文件分组，按原顺序消费所有权，保持序号、策略可见性与诊断顺序。 |
| [实例降码](../../driver/src/codegen.fl#L271) | 只要会话挂载过镜像，走此分支的已验证正文即使来自本地，也经 [write_words 再 read_words](../../driver/src/codegen.fl#L97) 获得独立所有权。 | 用地址稳定的只读快照或直接深拷贝，不能让声明表读锁跨过懒加载写入。 |
| [后端输入快照](../../driver/src/codegen_inputs.fl#L30) | 即使 [关闭摘要计算](../../driver/src/native_pipeline_lower.fl#L409)，仍从 0 遍历到全部导入与本地声明末尾，逐个取元数据、布局、签名、常量及所有字段。 | 按可达闭包填表，保留稠密 ID 对应、隐式引用、布局与链接属性。 |

### 调度与验证

| 触发路径 | 额外工作与后果 | 建议验证 |
|---|---|---|
| [加权队列](../../../packages/parallel_kit/src/scheduler.fl#L74) | 多 worker 时，首个 worker 取排名 0 并预留后续最多 8 个任务，自己先倒序取，其他 worker 优先取全局剩余项。16 个 worker 和 145 项时，第二次全局领取取到排名 9。排名 1 可能等到全局取空后才被窃取。 | 用极不均衡的权重对照不预取、按成本预取，测最重任务启动时间。 |
| [验证波次](../../verify/src/group.fl#L199) | 同轮全部任务返回才处理完成边。窄链上的单任务波次也要[排序两次](../../driver/src/jobs.fl#L110)、[重排任务](../../../packages/parallel_kit/src/pool.fl#L109)、[唤醒所有线程](../../../packages/parallel_kit/src/scheduler.fl#L165)。领取和归还各进入同一把锁。 | 比较长链与等规模独立函数，保留同一递归分量的旧快照和原子发布，不能提前发布部分证书。 |
| [私有调用图](../../verify/src/scc.fl#L211) | 建图先扫表达式，排程又[扫一遍](../../verify/src/scc.fl#L294)。排程对重复引用逐条计数且没有建图时的可达性过滤。大量重复边耗内存，不可达引用也可能压窄并行宽度。 | 分开保存调用边和摘要读取边，在确认实际读取集后按分量对去重。 |
| [Tarjan 出栈](../../verify/src/scc.fl#L69) | 出栈后按声明号插入排序。按 ID 递增访问的 K 元环逆序出栈，需移动 K(K−1)/2 项。 | 收齐后排序并核对诊断顺序、自递归和分量边界。 |
| [所有权分析](../../verify/src/affine_cleanup.fl#L382) | 每个需跟踪的槽位都清空四个表达式列、重新遍历 CFG，还可能[从头检查借用](../../verify/src/affine_cleanup.fl#L1279)。S 个槽和 N 个表达式，仅初始化就有 4SN 次写入。普通 Copy 局部有跳过路径。 | 复用带代次的暂存列、按活跃区间和槽位组织事件。逐条比对部分移动、覆盖、回边和清理顺序。 |
| [闭包区域](../../verify/src/affine_cleanup.fl#L953) | 每个区域重新构造 [Program](../../verify/src/flow_slots.fl#L1033)，包括所有局部和表达式。[闭包事件](../../verify/src/flow_slots.fl#L714)还扫描区域和全部表达式，识别外层局部时可能再遍历正文。 | 按区域预先归组表达式和绑定，区分捕获与调用环境借用。 |
| [依赖图汇合](../../verify/src/graphs.fl#L652) | 每条入边用完整线性搜索去重。两个各 E 条不同边的集合汇合为二次工作，[分支和多入口](../../verify/src/memory_effects.fl#L2017)还复制状态。 | 按 slot 分桶并为大集合建索引，保持完整键、失效来源及代表性诊断。 |
| [impl 冲突检查](../../elab/src/infra_impls.fl#L1467) | [duplicate_header](../../fcu/src/impl_index.fl#L178) 对匿名非固有实现扫描历史候选，未冲突时再扫同次收集的 accepted。冻结后的查询索引无法帮助建表阶段。 | 递增无关实现，按 trait 与可判定主体预筛，保留跨阶段和泛型相交检查。 |
| [宽类型](../../elab/src/layouts.fl#L68) | 成员名与显式编码两两比较。另有独立的按需加载开销，[缺少定义时](../../elab/src/layouts.fl#L239)从根重试，[名义类型](../../pool/src/layout.fl#L433)重新构造字段列表。宽聚合引用许多不同未加载定义时可能反复访问前缀。 | 分开测试同一类型重复字段和不同类型字段，保留分组变体、重复编码定位与递归检查。 |

### 增量、发射和内存

- [显式缓存目录](../../driver/src/semantic.fl#L1338)改变了 `check` 的路径。完整项目键未命中时，`cache` 仍为真，[上游缓存分支](../../driver/src/semantic.fl#L1412)要求它为假，因而直接进入完整编译。应对照显式目录和默认目录下的私有编辑，检查上游依赖与失效原因。
- [驻留增量](../../driver/src/revisions.fl#L47)在可复用时仍逐文件逐节点重建引用关系，[签名、布局、初始化入口](../../driver/src/jobs.fl#L416)也先接收全部文件。按变更文件跳过的循环在这些调用之后。复用统计需要分离调度次数和真正执行的查询次数。
- 普通 x86 构建中，[实例队列](../../driver/src/codegen.fl#L472)、[Flow 降码](../../driver/src/native_pipeline_lower.fl#L454)、[用户单元发射](../../driver/src/native_pipeline_codegen.fl#L644)与 [ELF 写入](../../hydrate/src/path_parallel.fl#L162)均由调用线程逐项推进。增加前端 worker 不会自动并行这些循环。先冻结共享输入，按稳定顺序合并产物。
- [默认并行水合](../../driver/src/native_pipeline_hydrate.fl#L434)构造键并排序后，排序结果只在 hotpatch 分支使用。[链接函数](../../hydrate/src/path_parallel.fl#L134)又取相同键再排序。可只在 hotpatch 时算外层顺序，按字节对照 ELF 和补丁状态。
- [流式水合](../../driver/src/native_pipeline_hydrate.fl#L352)先同时持有全部产品和全部编码结果，再传入[文件链接器](../../hydrate/src/path_streaming.fl#L610)。分块预算约束载荷窗口，覆盖不到前置的全量编码副本。应分别报告窗口峰值、编码副本总量和进程峰值，以大输入验证流式读取。

## 复测入口

在仓库根目录运行。下例使用本次 Cargo 入口实际写入的位置，检查二进制哈希以免误用已有的 `target/release/luna`。测量时用外层 Python 的 `resource.getrusage(RUSAGE_CHILDREN)` 读取每轮用户与内核 CPU 秒之和以及自愿和非自愿切换之和，墙钟以编译器计时为准。保护脚本报告进程树 RSS 采样峰值。采样用 Linux perf，未记录调用栈。本次 Stage‑1 检查返回了非零状态，复测时保留各轮日志并分别核对退出码。

```bash
python3 -B development/check.py --timeout 900 -- build --release -p luna
export RUN="$(mktemp -d)" LUNA_TIMINGS=1
export TMPDIR="$RUN/tmp" XDG_CACHE_HOME="$RUN/xdg"
mkdir -p "$TMPDIR" "$XDG_CACHE_HOME"
S0="$PWD/target/cargo/release/luna"
S1="$RUN/s1"
safe=(python3 -B development/luna_safe.py --max-rss-mib 11264 --timeout 900 --max-jobs 16)
"${safe[@]}" --luna-bin "$S0" -- build compiler-neo/luna --opt-level 1 \
  --cache-dir "$RUN/build" -o "$S1" --sysroot library -j 12
sha256sum "$S0" "$S1"

for d in 4 8 12 14 16 18; do
  python3 -c 'import sys; n=int(sys.argv[1]); print("pub fn run(x: bool) {\n"+"while x {\n"*n+"break;\n}\n"*n+"}")' \
    "$d" > "$RUN/loop$d.fl"
done
loops=("${safe[@]}" --luna-bin "$S0" -- check)
"${loops[@]}" "$RUN/loop4.fl" --cache-dir "$RUN/loops" --sysroot library -j 1
for round in 1 2 3; do
  for d in 8 12 14 16 18; do
    "${loops[@]}" "$RUN/loop$d.fl" --cache-dir "$RUN/loops" --sysroot library -j 1
  done
done
perf record -F 199 -e cycles:u -o "$RUN/loop-sample.data" -- "${loops[@]}" \
  "$RUN/loop16.fl" --cache-dir "$RUN/loops" --sysroot library -j 1

freight=("${safe[@]}" --luna-bin "$S1" -- build demos/freight --backend=tpde --opt-level 0)
for pass in cold warm; do
  "${freight[@]}" --cache-dir "$RUN/freight-cache" -o "$RUN/freight" --sysroot library -j 8
  sha256sum "$RUN/freight"
done
perf record -F 199 -e cycles:u -o "$RUN/hot.data" -- "${freight[@]}" \
  --cache-dir "$RUN/freight-cache" -o "$RUN/freight" --sysroot library -j 8
"${freight[@]}" --no-cache -o "$RUN/freight-nocache" --sysroot library -j 8

sha256sum "$RUN/freight" "$RUN/freight-nocache"
for exe in freight freight-nocache; do
  timeout 15 "$RUN/$exe" demos/freight/district.map 300 32 "$RUN/$exe.csv"
done
cmp "$RUN/freight.csv" "$RUN/freight-nocache.csv"

for j in 4 16 1; do
  LUNA_VERIFY_TIMINGS=1 perf record -q -F 199 -e cycles:u -o "$RUN/v$j.data" -- \
    "${safe[@]}" --luna-bin "$S1" -- check compiler-neo/verify --no-cache \
    --sysroot library -j "$j" > "$RUN/v$j.log" 2>&1
  echo "Stage-1 jobs=$j exit=$?"
done
for j in 4 16 1; do
  perf record -q -F 199 -e cycles:u -o "$RUN/s0v$j.data" -- \
    "${safe[@]}" --luna-bin "$S0" -- check compiler-neo/verify --no-cache --sysroot library -j "$j"
  echo "Stage-0 jobs=$j exit=$?"
done
for mode in uncached-r2 warm-r2 uncached-r3; do
  flags=(--no-cache)
  if [[ $mode == warm-r2 ]]; then flags=(--cache-dir "$RUN/freight-cache"); fi
  "${freight[@]}" "${flags[@]}" -o "$RUN/freight-again" --sysroot library -j 8
  sha256sum "$RUN/freight-again"
  timeout 15 "$RUN/freight-again" demos/freight/district.map 300 32 "$RUN/$mode.csv"
  cmp "$RUN/freight.csv" "$RUN/$mode.csv"
done
perf report -i "$RUN/loop-sample.data" --stdio --sort dso,symbol
perf report -i "$RUN/s0v16.data" --stdio --sort dso,symbol
perf annotate -i "$RUN/s0v16.data" --stdio --symbol '<fcu::fcu::Fcu>::find_matching_trait_impl'
perf report -i "$RUN/hot.data" --stdio --sort dso,symbol
perf script -i "$RUN/v4.data" -F time,tid,period,ip,sym,symoff,dso
```

这些样本没有覆盖 Stage‑2、完整自检、所有目标架构、驻留编辑矩阵或所有库与应用。每项修复应在相同输入、优化级别和缓存条件下复测，分别核对诊断、证书、产物和运行结果。
