# Neo LSP 的开销从哪里来，先改什么

2026-12-27，编译器基线 `54ae2372`，本地 dev 输入 `a95f9e08`，二进制同[本地 dev 复测](local-dev.md)。本次沿调用路径做对照，修订[上轮方案](profile.md)的优先级。直接驱动 stdio，没有实测 VS Code UI。所有时间目标都是待验收的建议。

**首要问题是验证器在默认工作线程上会耗尽栈。交互延迟的主因是许多请求重复构建工程和语义结果。** 一次打开、一次导航、一次悬停可能各建一套结果。编辑越密集，服务端越忙于计算用户已经离开的版本。先减少分析次数，再优化剩下那一轮。

## 1. 崩溃链已定位到新增的效应检查入口

`105ed70c` 在 [verify_units.register](../../compiler-neo/driver/src/verify_units.fl#L219) 加了分支。spec 函数没有透明视图根且没有视图决策时，[effect_decision](../../compiler-neo/elab/src/spec_views.fl#L797) 在第一阶段处理返回 MemoryEffect 的函数体。[append_effect_decision](../../compiler-neo/verify/src/contracts.fl#L1417) 再把结果交给既有的合约遍历器。这样做是为了在并行验证其他函数之前发布一致的效应事实。删除这条路径会损害正确性。

对本次 SIGSEGV 的 x86-64 core，按可执行文件基址还原地址，从故障栈指针开始，按函数序言里的固定栈调整量、保存寄存器和返回地址逐帧回溯。每一步核对返回地址之前的直接调用目标，连续回到 `append_effect_decision+325`、`register+35801` 和 `UnitJob.run+1844`。这比只看最顶层符号多确认了两件事。

| 栈上函数 | 每帧含保存寄存器及返回地址 | 活动帧数 | 合计字节 |
| --- | ---: | ---: | ---: |
| [contracts.collect](../../compiler-neo/verify/src/contracts.fl#L1720) | 74,880 | 23 | 1,722,240 |
| [contracts.effect_step](../../compiler-neo/verify/src/contracts.fl#L1535) | 17,616 | 19 | 334,704 |
| [outcome_cases.alternative](../../compiler-neo/verify/src/outcome_cases.fl#L680) | 2,640 | 6 | 15,840 |

- 仅这三类帧已经占 2,072,784 字节。加上调用者超过 [2 MiB 默认栈](../../library/std/sync/thread.fl#L448)。`collect` 自身的 128 层逻辑预算无法防止先耗尽机器栈。新旧构建该函数均预留 74,824 字节，另有 6 次 push 和返回地址。新增路径触发了既有的大栈帧问题。尚未隔离具体声明，也未逐提交二分。
- 块结果、局部效应步骤、分支备选之间存在相互递归。只改一个直接递归调用仍会留下其他路径。应先加声明身份、表达式种类、逻辑深度、工作栈峰值计数，用失败输入缩成独立样例。将三者共用的遍历状态放到显式工作栈，按进入、返回、合并的顺序执行。用作用域标记恢复绑定，保持分支权限交集、成组调用事实、错误传播和既有预算。核查大临时对象的降码，避免把整份环境复制到每个栈项。单纯调大线程栈只能作为对照。

验收用同一份真实工程及嵌套 block、局部绑定、分支与超限反例，比较单线程、2 和 8 个 worker 的完整诊断、事实编码、跨包读取和拒绝行为。默认线程栈下重复打开不崩溃，超限按既有契约报错。单线程的 306 秒不能当作默认并行的性能基线。

## 2. 同一个版本为什么分析多次

按[扩展默认参数](../../eco/vscode-flurry/src/extension.js#L991)省略 `--cache-dir`，保留 sysroot 和驻留复用。在同一进程按顺序对 `~/luna/packages/cli_kit/src/tests.fl` 实测，退出 0。

| 操作 | 耗时 | 返回后 RSS | 调用路径 |
| --- | ---: | ---: | --- |
| 打开 | 11.27 s | 2235 MiB | check 丢弃函数体，保存 checked |
| 首次定义 → 再查 | 4.68 s → 178 ms | 2245 MiB | checked 不含导航索引，再建 indexed |
| 两次补全 | 173、173 ms | 2246 MiB | 复用索引，仍遗漏 parse_argv |
| 首次悬停 → 再查 | 13.10 s → 384 ms | 4433 MiB | indexed 无类型，另建 typed |
| 插入一个空格 | 11.68 s | 4445 MiB | 解析 1.69 s、HIR 约 1 s、语义及验证 8.51 s |
| 关闭 | 0.18 ms | 4445 MiB | 清除覆盖文本，仍持有驻留结果 |

### 同一份输入，不同请求各自构建

[DriverEngine](../../compiler-neo/driver/src/engine.fl#L161) 把 check 和 query 分给两条流水线。[check](../../compiler-neo/driver/src/semantic.fl#L1663) 丢弃函数体，[store](../../compiler-neo/driver/src/resident.fl#L353) 存空索引。[query](../../compiler-neo/driver/src/query.fl#L172) 需要 indexed 或 typed，[take](../../compiler-neo/driver/src/resident.fl#L250) 只允许相同产品或满足条件的 typed 命中。首次 hover 在建索引后又走 compile_resolved。每条 [Epoch](../../compiler-neo/driver/src/resident.fl#L68) 独占 Fcu，最多保留四条，水位主要约束旧世界能否进入下一次修订。实测悬停后 RSS 增加约 2.1 GiB，符合多份世界并存。尚无逐对象分配数据，不能将全部增量归因于某个结构，也不能据关闭后的 RSS 判定泄漏。

### 同一请求重复执行也很慢

大工程有两层障碍，必须分别验收。

1. **根本存不下来。** [query 准入](../../compiler-neo/driver/src/query.fl#L274) 要求无诊断、无新增源映射。[check 保存](../../compiler-neo/driver/src/resident.fl#L368) 在同时有展开和诊断时跳过。[修订复用](../../compiler-neo/driver/src/resident.fl#L220) 又排除带诊断、展开或挂载的旧世界。[逐文件索引复用](../../compiler-neo/driver/src/outline.fl#L282) 也检查全局源数。只放宽第一处会使热查、编辑、宏映射的行为分裂。上轮四组受控插桩证明单个警告或一次展开就能分别阻止导航存储。上轮主工程每次约 13 秒解析、8 秒 HIR、14 秒索引，三次均重建约 112 万条 Hit。本版同位置定义 36.38、37.37 秒，路径未改，本轮未重插桩。
2. **命中也要遍历全工程。** [read_project](../../compiler-neo/driver/src/query.fl#L157) 在 take 之前解析包图、发现文件、读取快照并计算内容键。[dependencies](../../compiler-neo/driver/src/resident.fl#L148) 再逐文件哈希。[locate、select、declaration](../../compiler-neo/driver/src/query.fl#L57) 顺序查 Hit，[infer](../../compiler-neo/driver/src/query_type.fl#L127) 从所有本地声明筛选文件后扫描表达式区间。旧插桩中 cli_kit 热查仅工程读取就用 111 ms。即使大工程能存下索引，仅修准入也很难达到 100 ms。

### 补全和类型查询复用了错误的接口

[handle_completion](../../compiler-neo/driver/src/lsp.fl#L919) 请求当前文件的 outline，再解析 JSON。其[过滤条件](../../compiler-neo/driver/src/query.fl#L92)要求当前文件的主包声明，其他文件定义的导入名及接收者成员天然容易缺失。缓存再快也补不出这些名字。应从绑定作用域和接收者候选取声明身份，应用可见性、别名和遮蔽，最后才格式化。类似地，[typeDefinition](../../compiler-neo/driver/src/lsp.fl#L453) 从显示字符串提取首个类型名再做 symbol 查询，既重复调度，也有同名歧义风险。应从类型直接取声明目标。

[inlayHint](../../compiler-neo/driver/src/lsp.fl#L1119) 先扫描全文，再在每个候选上调用 type_q。64 限制的是成功输出数，查询次数还可能更多。另一个进程首次 hover 之后，将请求起点固定在第 0 行，终点依次取 10、30、110、270、110、30、10。返回 0、1、4、16、4、1、0 项，耗时 3、380、726、2885、724、184、3 ms。稳定后每个候选约多 180 ms。应按范围一次获取类型视图，按绑定身份批量读取，最后统一做位置转换和 JSON 序列化。此项为协议直测，未观察到仓库扩展默认注册该请求。

## 3. AI 多文件修改放大了哪些工作

本轮省略缓存目录，开启 LUNA_TIMINGS。三个独立进程各运行一次 32 模块回放，外部写盘两种方式各九个样本。时间到 foldingRange 回包，当前是串行屏障。阶段数按完成的计时报告计，缓存早退不产生该报告。监测的是完整执行流水线的轮次，不能由此推出每轮重验了所有函数体。

| 场景 | 耗时中位数 | 每批含解析和语义的报告 | 对调用方的影响 |
| --- | ---: | ---: | --- |
| 文件已全部写完，一条通知 | 11.85 ms | 1 | 推送一次 32 条错误 |
| 文件已全部写完，32 条通知 | 62.47 ms | 1 | 同上 |
| 连续修改 32 个缓冲区和调用方 | 372.05 ms | 33 | 累计 528 条中间错误，最终清空 |
| 连续关闭 32 个模块缓冲区 | 356.06 ms | 32 | 恢复磁盘后最终有 32 条真实错误 |

**写盘和内存编辑要分开修。** [扩展 watcher](../../eco/vscode-flurry/src/extension.js#L193) 每次发一个事件。[服务端](../../compiler-neo/driver/src/lsp.fl#L803) 只在当前数组内去重。磁盘最终态相同，重复请求能提前命中，仍需重复走工程发现、校验、诊断筛选。不能把约 5 倍差距解释成执行了 32 次全量编译。此处先合并 watcher，服务端也要支持其他客户端。

**一条编辑立刻执行一次 check 是更大的问题。** [serve_stdio](../../compiler-neo/driver/src/rpc.fl#L163) 处理并发送完一帧才读下一帧，连取消也要排队。[update](../../compiler-neo/driver/src/lsp.fl#L174) 写入 overlay 后同步检查，[close](../../compiler-neo/driver/src/lsp.fl#L97) 逐个恢复磁盘并重查。中位数那轮仅工程读取、解析、HIR、语义计时累计分别 24、87、64、119 ms。每个中间态出现错误又会撞上旧世界的 compatible 限制。即使彻底消除 119 ms 语义成本，其余工作仍远超一次最终态检查。

[neighbors](../../compiler-neo/driver/src/lsp.fl#L83) 针对每个打开文档调用 [diagnostics](../../compiler-neo/driver/src/rpc_text.fl#L188) 扫整张诊断表，序列化后才比较摘要。每轮筛选成本随打开文档数乘诊断数增长。调用方未更新前版本始终是 1，依赖变动使错误数依次为 1 到 32，合计 528。按文档版本或最终字符串去重都挡不住这批中间结果。

**跨包漏报来自调度范围。** watched 只检查自身有打开文档的根，neighbors 和 close 同样按根筛选。依赖变更后 app 主动拉取正确，自动推送缺失。另一个问题是 [load_package](../../compiler-neo/driver/src/project.fl#L459) 先列磁盘成员，再从 VFS 取内容。仅在内存中的新模块连主动拉取都不可见。二者都要补，合并通知本身不能修复。

## 4. 剩下的单轮 CPU 成本

- **串行前端。** 新版默认并行打开 main.fl，崩溃前的前五个 5 秒窗口各只采到一个线程。前 15 秒 TokenKind 派生比较自耗 691/2242 个样本，后两个窗口 AstTag 为 213/1497。50–55 秒观察到明显的多核负载，5472 个样本来自 8 个线程。不能靠增加 worker 消掉前端串行时间。[outline.index](../../compiler-neo/driver/src/outline.fl#L289) 在无法复用时还会通过 identifiers 调用第二遍 frontend.scan。优先从解析保留标识符位置，再量通用枚举相等比较的生成代码。自耗占比不能直接折算成加速比。
- **索引覆盖不全。** dev 已经为 [Binder.member](../../compiler-neo/elab/src/infra_scopes.fl#L141) 引入固有常量桶。[SourceNames](../../compiler-neo/elab/src/sigs.fl#L81) 的 methods 记录 trait 声明。[infra_inherent.lookup](../../compiler-neo/elab/src/infra_inherent.fl#L174) 对 spec 或 comptime 方法仍有按文件扫描所有 owner 的回退。新版单线程打开中 lookup 自耗 4.30%，多个 30 秒窗口持续出现。[method_id](../../compiler-neo/elab/src/expr_methods.fl#L113) 还逐个检查关联项。下一步分别计量查找次数、访问 owner 数、同名候选数和耗时。按名字预筛，保留挂载顺序、接收者证据、阶段、适用性与歧义检查。不能直接把旧版 Binder.member 的百分比算作剩余收益。
- **显式磁盘缓存发布。** 同一 cli_kit 源码按省略、显式空目录、显式空目录、省略的顺序各启新进程。首诊依次 11.43、20.67、20.82、11.42 秒，语义阶段都在 8.45–8.54 秒。显式两轮均产出 2 个文件共 21,381,184 字节，other 分别为 9.31 和 9.41 秒，省略时约 63 ms。按四项前端耗时之和估算尾段，显式两轮的 Dependee 与 SortRoot 泛型实例占 1203/1406 和 1216/1417 个样本。省略时均为 0/10。
- [publish_cache_entry](../../compiler-neo/driver/src/semantic.fl#L2214) 在返回之前同步导出镜像。[依赖冻结](../../compiler-neo/fcu/src/dep_graph.fl#L443) 与 [term 排序](../../compiler-neo/fcu/src/flimg_terms.fl#L104) 都使用 [Slice.sort_by](../../library/builtin/mem/slice.fl#L982)。其稳定归并用块旋转插入右半段，左右交错时一次合并可反复移动剩余左半段，最坏二次移动。先以交错、逆序、重复键和真实数据统计移动量，测试有界临时缓冲稳定归并，核对相等键顺序及镜像字节确定性。显式发布仍须遵守失败传播和原子发布。扩展默认不传目录，这项不应排在交互路径之前。

## 5. 实施顺序和停止条件

每一项单独交付，沿用[上一轮的正确性用例](profile.md)。先加请求、工作区版本、排队时间、各阶段调用次数、缓存拒绝原因、常驻字节和输出版本计数。时间分冷、热两组，同机固定版本，保存失败样本。下面的目标不属于语言契约。

1. **P0 验证器栈安全。** 完成第 1 节跨函数遍历改造和真实工程回归。保留所有现有效应检查，先恢复并行首诊基线。
2. **P1 输入与失效。** 先让磁盘与 overlay 共享成员枚举，按规范路径维护文件、清单、包到打开根的反向关系。删除、移动和改清单时取新旧影响范围并集。图不完整时保守重查打开根。验收跨包修改、恢复、关闭、新增未保存模块、删除重建，push 与 pull 一致。
3. **P1 调度和发布。** 单一写入者按序应用全部增量修改，将不可变输入交给一个重分析执行者。每根保留运行中和最新待处理版本，先试 50 ms 静默、200 ms 最长等待。读取请求固定其输入版本，取消在文件和语义任务边界生效。按文件一次分组诊断，发布时核对分析代次、打开生命周期和文档版本。单窗口 33 帧从空闲开始只做一次最终分析，0 条中间 E2202。跨窗口连续输入允许阶段性结果，过期任务不得覆盖新结果。改用完成代次作测试屏障。
4. **P1 同版本复用。** 每个根和输入版本共享一份源映射、展开来源、名称与导航数据，类型和严格检查分别记录完成状态。先让有警告和宏展开的精确命中安全，再把未变化请求的入口移到 read_project 前。未监听的外部输入仍需验证。只保留可查询的稳定结果，不把恢复结果当成功检查。按实际字节限制驻留，避免跨产品复制整个 Fcu。验收四组警告与展开对照，无修改的第二次请求零解析、零 HIR 重建、零全包验证，改宏或依赖不得命中旧位置。
5. **P2 查询与增量。** 从同一次前端建每文件区间与声明反查表，按作用域补全，按范围取类型。16 个提示只获取一次语义视图。100 次热请求建议定义与补全 P95 < 100 ms，悬停 < 200 ms。再将 [Revision.prepare](../../compiler-neo/driver/src/revisions.fl#L126) 之前的解析和降码做成按文件复用，保留身份重排及未追踪依赖的完整回退。单个空格编辑须更新位置，未改变语义的无关包不重验。连续 100 批编辑检查内存平台值及旧版本释放。
6. **P2 冷路径。** 复测剩余单轮后分别评估固有方法桶、词法复用、枚举比较和镜像排序。用访问量、复制字节、CPU 样本及墙钟共同决定是否合入。没有证据支持削弱原子操作、跳过验证或提高机器内存保护阈值。

## 复现

工作目录 `/home/fin/.codex/worktrees/kit-apis/luna`。以下完整会话、四轮 A/B、三轮批量和 perf 汇总均退出 0。另用原参数运行 8 模块回放退出 0。脚本退出 0 表明完成观测，已知语义缺陷仍在。默认并行 main.fl 的窗口取自原失败采样，单线程取自已完成的采样，未重复制造崩溃。未提交 core、原始日志或二进制。

```bash
set -e
P=issues/0472-neo-lsp-repeated-query-latency-and-missing-import-completions
B=target/luna-kit-dev
D=$(mktemp -d)
export LUNA_TIMINGS=1
timeout 125s python3 -B "$P/repro.py" "$B" ~/luna --kit --omit-cache-dir
timeout 150s python3 -B "$P/repro.py" "$B" ~/luna --kit --omit-cache-dir \
  --hint-lines 10 30 110 270 110 30 10 --profile "$D/hints.perf"
for t in omit1 explicit1 explicit2 omit2; do
  args=()
  if [[ $t == omit* ]]; then args=(--omit-cache-dir); fi
  timeout 110s python3 -B "$P/repro.py" "$B" ~/luna --kit --open-only "${args[@]}" \
    --profile "$D/$t.perf" > "$D/$t.trace" 2>&1
  python3 -B "$P/open_profile.py" "$D/$t.trace" "$D/$t.perf"
done
for i in 1 2 3; do
  timeout 35s python3 -B "$P/burst.py" "$B" --count 32 --omit-cache-dir > "$D/b$i" 2>&1
  awk '/^=== LUNA_TIMINGS/{n++} /^  elab/{e+=$2} /^  resolve/{r+=$2}
       /^  hir/{h+=$2} /^  project-read/{p+=$2}
       /^\{"name"/{print $2,$4,n,p,r,h,e;n=r=e=p=h=0}' "$D/b$i"
done
```

`open_profile.py` 按单调时间划分第一个 didOpen 的用户态自身样本。每窗的 tids 为采到样本的不同线程数，不能据此精确推断同时活跃数。尾段是近似边界。批量统计依赖当前串行请求与计时日志的顺序，不能把早退未打印的请求算作零开销。
