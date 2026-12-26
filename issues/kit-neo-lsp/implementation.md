# Neo LSP 实测与修改记录

测试机使用本地 dev `a95f9e08` 的 `/home/fin/luna` 源码和 sysroot。开发目录为
`/home/fin/.codex/worktrees/kit-apis/luna`。从 stdio 写入完整 JSON-RPC 帧，到收到对应响应或目标文档诊断为止计时。
冷启动指独立进程，保留操作系统文件缓存。没有启动 VS Code UI。此前的对照见[瓶颈分析](design.md)和[本地 dev 复测](local-dev.md)。

## 第一轮，消除崩溃和同版本重复检查

Stage-0 为 `4d41add51fb2`，编译参数与旧版相同，不带 `--release`。
第一轮二进制为 `target/luna-kit-p1`，SHA-256 前缀 `c758bb49c58e`，构建于 `7775039c` 提交前，尚未包含无类型快照下构造表达式的补全修复。测试均正常退出。
主工程和 CLI 包各用一个进程，默认工作线程，省略磁盘缓存目录，保留驻留复用，启用 `LUNA_TIMINGS=1` 和 perf 采样。

| 操作 | 本地 dev 合入后 | 第一轮 |
| --- | ---: | ---: |
| Neo main.fl 首诊 | 约 61 秒时 SIGSEGV | 76.00 秒，0 条诊断 |
| Neo 首次定义 / 再查 | 无结果 | 20.66 / 20.04 ms |
| Neo 补全 / 悬停 | 无结果 | 21.26 / 19.80 ms |
| Neo 空格编辑 | 无结果 | 79.40 秒，0 条诊断 |
| cli_kit 首诊 | 11.27 秒 | 11.39 秒 |
| cli_kit 首次定义 / 再查 | 4680 / 178 ms | 22.35 / 21.78 ms |
| cli_kit 首次悬停 | 13.10 秒 | 21.81 ms |
| cli_kit 补全 | 173 ms，遗漏 parse_argv | 22.30 ms，包含 parse_argv |
| cli_kit 16 条类型提示 | 2885 ms | 22.02 ms |
| cli_kit 空格编辑 | 11.68 秒 | 11.08 秒 |

主工程跳转到 `arguments.fl`，悬停得到 `parse` 的完整函数签名。首诊后 RSS 7919 MiB，进程高水位 8189 MiB。
CLI 包悬停后的 RSS 从 4433 MiB 降到 2273 MiB。另一次显式空缓存实验中，连续交替发定义、补全和悬停各 100 次，
逐次核对结果。P95 分别为 24.45、24.19 和 24.56 ms。发布两份缓存文件共 21,381,184 字节，
耗时归入 other 的部分从 9.31–9.41 秒降至 1.03 秒。首诊含缓存发布耗时 12.98 秒。

- `verify/contracts` 将效应和视图遍历改成显式工作栈。保留深度上限、路径投影、备选权限交集和捕获作用域，未修改线程栈。
- `driver` 为打开的根保存可供检查和查询共用的快照，区分恢复状态和严格检查。复用时校验目录、源文件、配置、展开来源和外部输入，位置经过展开映射。
- 无载荷枚举派生相等比较不再生成空字段遍历。词法 TokenKind 比较的机器码从 36,368 字节降至 98 字节，AstTag 从 41,067 字节降至 98 字节。
  `Slice.sort_by` 按输出中位数分割归并，交错的两个 8192 元素有序段从约 443 ms 降到 3.2 ms。比较器及取键回调须满足 `repeatable_scoped`。
- 32 个依赖模块与 1 个调用文件在单窗口内同步改签名和调用，使用随后的请求作为诊断屏障。
  三次耗时 12.49、12.38、12.60 ms。一次分析，33 个最终发布，0 条瞬时 E2202。改动前 33 次分析，65 个发布，528 条瞬时 E2202。
  单独关闭依赖覆盖层后，磁盘与调用文件确实不匹配，仍报告 32 个类型错误。取消返回 -32800。另测了跨包破坏和恢复、未保存模块、删除重建、拆帧、重开与宏展开。
- 第一轮仍然对空格编辑全量重验。Neo 首诊的 39,413 个 CPU 样本中，原子加载顺序检查自耗 3.99%，
  `Expressions.method_id` 占 2.52%。后者在 `5b1aea41` 增加所属声明与名称的联合索引。
  验证原子顺序和发布可见性的检查保持不变。

## Stage-0 临时修复

在同一目录中给 `meta/deriving/runtime/eq.fl` 增加一项声明，旧版会在 `std/fmt/arguments.fl` 报 E2501。
仅替换缓存中的旧 builtin 镜像也能重现。Stage-0 导出的共享身份尚不能完全独立重定位，`e1ba77b3` 将六个内置包的源文件与构建配置并入同一个版本指纹。
代价是任一内置包发生变化都要重建这一组镜像。空目录、同目录改动、改动后新目录三次实测旧版为成功、失败、成功，修复版三次都通过。
另有 `e26d126d` 把 CLI 的单例超时接入原生测试执行器，超时后清理子进程组并继续下一项。

## 第一轮复现

```sh
P=issues/kit-neo-lsp
B=target/luna-kit-p1
LUNA_TIMINGS=1 python3 -B "$P/repro.py" "$B" ~/luna --omit-cache-dir --profile /tmp/neo-main.perf --request-timeout 400
LUNA_TIMINGS=1 python3 -B "$P/repro.py" "$B" ~/luna --kit --omit-cache-dir --hint-lines 10 30 110 270 110 30 10 --profile /tmp/neo-kit.perf
LUNA_TIMINGS=1 python3 -B "$P/repro.py" "$B" ~/luna --kit --hot 100
LUNA_TIMINGS=1 python3 -B "$P/burst.py" "$B" --count 32 --omit-cache-dir
```

perf 输出路径须为空。性能数据为本机单次观测或注明次数的样本，不能把一次冷启动当成延迟分布。

## 镜像可复现性

对比两个进程各自的空目录，按相同参数打开同一份 `cli_kit` 测试源码。旧版 `target/luna-kit-dev`
和第一轮各自都得到相同的请求键、不同的镜像摘要。每次镜像为 21,381,120 字节，另有 64 字节引用。
两版的字符串序、term、声明、摘要、依赖和函数体分区均有差异。第一轮两次依赖分区的有效长度还相差 96 字节。
这项测试不能证明两份镜像语义不等，也不能把稳定排序理解为整个并行导出已经按字节确定。

复核时可连续两次运行 `python3 -B issues/kit-neo-lsp/repro.py target/luna-kit-p1 ~/luna --kit --open-only`，
对比两行 `cache digest`。后续应核对 `flimg_terms` 按 `content_hash` 排序时用到的进程内符号序号、
首次访问分配的磁盘符号序号，并分别检查依赖边集合与顺序。不要省略依赖或校验来消除差异。

## 第二轮，区分交互、重验和内存

仓库的 dev 和未提交的源文件在本轮中继续变化。为了能复测同一个输入，在临时目录解开本地提交中的工程文件。
这份输入没有额外的工作树或构建目录。涉及实时文件变化的实验另行注明。

```sh
I=$(mktemp -d)
git archive a95f9e08 compiler-neo library packages ecosystem | tar -xf - -C "$I"
P=issues/kit-neo-lsp
B=target/luna-kit-opt
LUNA_TIMINGS=1 python3 -B "$P/repro.py" "$B" "$I" --kit --omit-cache-dir --hot 100 --edits 4
LUNA_TIMINGS=1 python3 -B "$P/repro.py" "$B" "$I" --omit-cache-dir --hot 100 --edits 2
LUNA_TIMINGS=1 python3 -B "$P/repro.py" "$B" "$I" --kit --omit-cache-dir --rename-rounds 2
LUNA_TIMINGS=1 python3 -B "$P/repro.py" "$B" "$I" --kit --omit-cache-dir --open-only --page-faults --profile "$I/kit.perf" >"$I/kit.trace" 2>&1
python3 -B "$P/samples.py" "$I/kit.trace" "$I/kit.perf"
```

第二轮非优化版 `efb2e58f737c` 和发布版 `2fdb68b1df36` 均使用修补后的 Stage-0，尚未包含类型池分页。
以下耗时含 stdio，热查询 P95 分别为定义、补全、悬停，各交替 100 次。

| 输入和构建 | 打开文档至诊断 | 热查询 P95（毫秒） | 空格插入和撤回（毫秒） | 打开后 RSS |
| --- | ---: | ---: | ---: | ---: |
| 实时 cli_kit，非优化 | 11.15 秒 | 25.20 / 25.67 / 26.38 | 1060 / 848 / 854 | 2342 MiB |
| 固定 cli_kit，发布 | 1.58 秒 | 2.36 / 2.15 / 2.48 | 129 / 96 / 97 / 96 | 2337 MiB |
| 固定 Neo，发布 | 13.20 秒 | 3.06 / 3.00 / 3.04 | 13095 / 14070 | 8052 MiB |

- cli_kit 的 307 个物理文件和 339 个派生输入中，单文件改动复用 306 份 AST 和 HIR。三文件同时改名、复原时两轮各复用 304 份 AST，绑定变动令 HIR 和语义退回全量，非优化版耗时 11.20 和 11.63 秒。回放按版本核对每个文档仅发布一次，核对返回定义的 URI 和 UTF-16 名称范围。
- Neo 主文件发布 0 条和全项目检查通过是两件事。固定输入在独立 CLI 检查中有 24 个错误和 43 个警告，第二轮拒绝增量复用失败的语义结果。另一次直接打开实时目录时恰逢磁盘源码改写，首次定义耗时 19.92 秒，随后的悬停重建类型快照，编辑时旧快照未及时回收，触发 10 GiB 测量保护，结果无效。这是需要重现的生命周期问题。
- 用户态缺页事件每 37 次采一条。非优化版 30,835 个样本中的 36.98% 落在初始化 RowEntry，发布版 20,928 个样本中的 56.13% 落在分配 RowChunk。线程局部游标实际按任务构造，每次只写几行也会初始化 16,384 行。按需分页保留原来的 ID 布局和每块的发布协议。缺页分布不能直接当成堆内存占比。
- 非优化版第二轮，33 个缓冲区同时改写 100 批。3,300 次发布、末版本 101、0 条瞬时错误。P50 / P95 / 最大耗时 13.46 / 14.49 / 16.19 ms。首末十批的 RSS 都为 45.2 MiB。另在检查途中覆盖旧版本，只有新版本被发布。900 个函数的冷悬停在第 80 ms 发取消，82.92 ms 收到 -32800，后续请求正常。
