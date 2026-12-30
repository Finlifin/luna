# 0472 Neo LSP 在真实包上重复请求延迟高，补全遗漏可见的导入名

2026-12-29 的 [hardware_kit 压力实测与 rust-analyzer 功能对照](hardware-profile.md) 包含新版 Neo 启动方式、延迟分解、协议上限与悬停实测。下文为此前的验收记录。

导入补全、重复请求、跨包更新和打开崩溃已在任务分支修复，等待集成。

## 当前验收

代码 `b40b5205`，本地 dev 同步至 `a6a82396`。[最终结果与复现命令](implementation.md#第二十轮长会话中的整轮重建)
包含独立进程、同输入旧版对照、内存开销和剩余失败。以下均来自发布版的 stdio 回放。

- 真实 `~/luna` 独立启动五次，首诊中位数 9.67 秒，首诊后 RSS 879 MiB。
  热定义、补全、悬停每轮各 100 次，P95 的中位数依次为 0.65、0.65、0.64 ms。
  主文件无诊断，整个工程有 46 条，首检期间语义查询仍可能等待。
- 固定 dev 归档十文档联动改名后，首个定义请求由第九轮的 8.48 秒降至 391 ms。
  真实目录连续 500 批编辑，最慢 505 ms。内存压力或修订数超限时仍会重建。
- [扩展设置和测试](../../eco/vscode-flurry/README.md)说明如何选择本地 Neo。
  当前分支的服务器和扩展需要一起使用，未修改用户安装或设置。

## 历史记录

2026-12-26 在 Linux 上使用 `codex/kit-apis` 的 Stage-1
`target/luna-kit-cli` 测试。编译器源码版本为 `935b78d8`，构建命令见
[迁移记录](../index.md#L2223)。二进制 SHA-256 为
`3f8f87069216da7b9cab96b1ef402172cb3a1f5ae0a4981734d7fc1ddbae0d1a`。
直接通过 stdio 驱动新进程，不包括编辑器、扩展和其他常驻进程。

## 复现

在构建了上述二进制的 worktree 根目录运行 [repro.py](repro.py)。
真实项目以 `~/luna` 的磁盘内容为准，当时为有本地修改的 `dev`，基线
`8558ade5`。每轮进程的 cwd、rootUri 与 workspaceFolders 均指向这个目录。
使用该目录的 library、单独的空临时缓存和默认并行度。编辑只发生在 LSP 内存中。

```sh
python3 -B issues/0472-neo-lsp-repeated-query-latency-and-missing-import-completions/repro.py target/luna-kit-cli ~/luna
python3 -B issues/0472-neo-lsp-repeated-query-latency-and-missing-import-completions/repro.py target/luna-kit-cli ~/luna --edit-only
python3 -B issues/0472-neo-lsp-repeated-query-latency-and-missing-import-completions/repro.py target/luna-kit-cli ~/luna --kit
python3 -B issues/0472-neo-lsp-repeated-query-latency-and-missing-import-completions/repro.py target/luna-kit-cli --fixture
```

请求串行发送，打开与编辑都计时到对应 URI 的诊断发布。Linux /proc
提供进程的 RSS、累计峰值 VmHWM 和 CPU 时间。每 100 ms 采一次 RSS，
阶段峰值包含请求边界。100% CPU 代表一个逻辑核。每项请求限时 150 秒，
进程 RSS 超过 10 GiB 或系统可用内存低于 4 GiB 与总内存 10% 两者中的较大值时停止。
真实包记录单轮请求的实际耗时，主机上另有任务，重复请求使用同一进程和同一文档版本。

## 真实项目

从启动到 initialize 返回为 2.19 ms。空闲 3 秒后 RSS 为 10.9 MiB，CPU 约 0%。
此时查询 `workspace/symbol` 的 `parse` 只用 0.13 ms，结果为空。
[处理函数](../../compiler-neo/driver/src/lsp.fl#L506) 从已打开的文档收集包根。
初始化耗时不代表完成工作区索引。

打开 `compiler-neo/luna/src/main.fl`，在 `arguments.p|arse(` 请求。

| 操作 | 耗时 | 返回时 RSS | 阶段采样峰值 | 平均 CPU |
| --- | ---: | ---: | ---: | ---: |
| 打开到首轮诊断，0 条 | 80.88 s | 195 MiB | 7070 MiB | 140% |
| 定义，第一次 | 34.68 s | 137 MiB | 467 MiB | 100% |
| 定义，第二次 | 34.58 s | 137 MiB | 456 MiB | 100% |
| 补全，第一次 | 34.63 s | 136 MiB | 453 MiB | 100% |
| 补全，第二次 | 34.70 s | 138 MiB | 454 MiB | 100% |
| 悬停，第一次 | 92.07 s | 239 MiB | 7159 MiB | 136% |
| 悬停，第二次 | 91.88 s | 257 MiB | 7157 MiB | 136% |

两次定义都指向 `arguments.fl:262`，两次悬停都返回正确的 `parse` 签名。
补全两次各有 2 个候选，均缺少 `parse`。首轮采样另加了 420 秒整组超时，
在第二次悬停返回、等待编辑诊断时退出 124。单独运行 `--edit-only`，跳过中间的查询。
打开用时 79.73 秒，采样峰值 7083 MiB，返回时 RSS 196 MiB，0 条诊断。
在 `arguments.parse` 前插入一个空格，约 78 秒后仍未返回诊断。此时服务器 RSS
3282 MiB，**主机**可用内存降到 3981 MiB，脚本触发保护，退出 1。
这次没有测到完整的编辑响应时间。

在同一 `~/luna` 根目录新开进程，打开 `packages/cli_kit/src/tests.fl`，
在 `p|arse_argv(` 请求。首轮诊断 20.91 秒，0 条，平均 CPU 424%，峰值 2255 MiB，
返回时仍有 2212 MiB。两次定义都指向 `parse_cmd.fl:92`，分别用时 4.63 秒、186 ms。
补全分别用时 178 和 177 ms，缺少 `parse_argv`。首次悬停时主机剩余 4093 MiB，
脚本触发保护，退出 1。

另在迁移后的 worktree 上对 `packages/cli_kit/src/command.fl` 做对照。
使用该 worktree 的 library 和 `-j 2`，打开用时 20.64 秒，连续悬停
23.08 和 23.10 秒，插入一个空格到发布诊断 24.14 秒，关闭和退出正常。
这组代码、根目录和并行参数与上表不同。

作为对照，独立 5 行源码用 `--no-cache`，未指定 sysroot。连续各 40 次，
定义、补全、悬停的中位数分别为 0.80、0.83、2.46 ms，P95 分别为
0.83、1.12、3.32 ms。40 次在合法与类型错误间交替编辑，诊断发布中位数
2.13 ms，P95 为 2.52 ms，版本与 E2202 出现和消失都符合预期。

### 建议排查

[查询路径](../../compiler-neo/driver/src/query.fl#L157) 在尝试取出驻留结果前先调用
[read_project](../../compiler-neo/driver/src/project.fl#L626) 解析工程图、加载包并生成输入键。
定义和补全请求索引，悬停请求类型信息。进入
[缓存写入](../../compiler-neo/driver/src/query.fl#L274) 还要求诊断为空且源文件数量未变。
建议分别记录工程加载、缓存命中与跳过原因、索引、类型检查和结果渲染的耗时。
本次没有内部计数，不能由耗时直接断定是否命中缓存。

验收时在同一大包上复测连续查询和空白编辑，确认重复请求能够复用未变化的分析结果，
并对照一次依赖签名变更及回退，确认结果会随文档版本刷新。记录耗时和峰值内存，
保留增量结果与冷启动结果一致的检查。

## 导入符号补全缺失

`--fixture` 在 worktree 的 [wave6_query](../../compiler-neo/driver/fixtures/wave6_query/src/lib.fl)
上使用 `--no-cache`。文件中有 `use api.load;`，打开时没有诊断。
在 `lo|ad(42u32)` 处能跳到 api.fl，补全却返回空列表。删除后缀成为
`lo|(42u32)` 再请求，仍返回空列表。服务器正常 shutdown 和 exit 后复现脚本退出 1，
报 `missing imported completion: load`。同文件函数名在独立小样例中能补全。

[handle_completion](../../compiler-neo/driver/src/lsp.fl#L919) 当前按前缀筛选
outline 和关键字。建议用当前作用域内可见绑定提供候选，区分导入名与成员访问。
验收应覆盖完整与未完成的标识符、别名、遮蔽和私有声明，不能直接列出所有依赖中的符号。

## 现有 stdio 验收用例

使用 Stage-0 构建 [wave6_rpc/stdio.fl](../../compiler-neo/driver/fixtures/wave6_rpc/stdio.fl#L127)，
将上述 Neo 二进制路径作为唯一参数执行。测试驱动在 project 的 hover 断言处退出 132。
它要求 value 为裸的 `fn(u32) -> u32`，实际收到的 MarkupContent 为 markdown，
值中包含 Flurry 代码围栏和相同签名。应对齐返回格式的断言，同时校验语言与签名。
本轮保留原期望。另行用两文件会话验证过跳转、引用、重命名、跨文件 E2202
关联信息、依赖编辑后诊断刷新和恢复。

`compiler-neo/tests/diagnostics_e2e.py` 的 protocols 通过，cross_file 的 LSP
关联位置检查也通过。该函数随后使用手工准备的临时 sysroot 执行独立 CLI 检查，
[期望 E2501 和 api.fl 的断言](../../compiler-neo/tests/diagnostics_e2e.py#L436) 未通过，
实际为 E4007。[wave5 内置包](../../compiler-neo/driver/fixtures/wave5/sysroot/builtin/lib.fl#L47)
已有 ImplicitPassing，[准备步骤](../../compiler-neo/tests/diagnostics_e2e.py#L270)
又追加了它。在临时副本中仅省去重复的 trait，保持原断言，protocols 和 cross_file
均通过。仓库中的测试文件未变。

## 2026-12-27 后续定位

[阶段计时、CPU 采样、多文件回放与优化方案](profile.md) 补充了导航缓存未存入的两个独立条件，
以及跨包诊断遗漏、未落盘模块不可见和批量编辑的推送放大。

## 2026-12-27 同步本地 dev 后的复测

[打开崩溃、单线程 profile、同源导航对照与批量编辑](local-dev.md)。
在默认并行度下，新版打开 Neo 的 main.fl 时收到 SIGSEGV，优先排查工作线程栈耗尽。

## 设计分析和优化优先级

[调用链与实施计划](design.md) 补充故障栈还原、默认参数下的多文件分析次数、
类型查询放大、磁盘缓存发布对照和各阶段验收条件。
