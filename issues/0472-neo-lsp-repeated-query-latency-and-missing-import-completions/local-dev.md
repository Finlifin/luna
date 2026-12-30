# 本地 dev 合入后的 Neo LSP 复测

2026-12-27，`codex/kit-apis` 合并提交 `54ae2372`，父提交 `1f4ee711`、本地 dev `a95f9e08`。仅使用本地 Git 提交。保留 CLI 迁移。以下测试通过 stdio 驱动子进程，没有启动编辑器。

## 优先排查打开文件时的崩溃

新版使用默认并行度，启动到 initialize 返回 1.70 ms，空闲 3 秒 RSS 10.9 MiB。打开 `~/luna/compiler-neo/luna/src/main.fl` 后，首轮诊断尚未返回，约 61 秒时服务收到 SIGSEGV。没有触发探测脚本的内存保护。系统采样曾观察到 9 个线程、RSS 约 7.4 GiB。该轮没有完整的首诊、悬停或编辑延迟。

- Linux x86-64，systemd 记录为 SEGV_MAPERR。符号解析落在 [luna_verify.contracts.collect](../../compiler-neo/verify/src/contracts.fl#L1720) 内的调用指令，函数偏移 1987，故障地址为当时栈指针下方 8 字节，已低于邻近的栈保护页。该构建中 collect 的栈帧预留 74,824 字节，函数有多处递归。证据指向工作线程栈耗尽，尚未定位具体输入表达式或完整调用链。
- [并行任务池](../../packages/parallel_kit/src/pool.fl#L80) 使用默认的 [2 MiB 线程栈](../../library/std/sync/thread.fl#L448)，[单线程分析](../../compiler-neo/driver/src/jobs.fl#L484) 不创建这个池。应记录工作线程栈高水位及合约遍历深度，构造独立回归，并验证不同并行度下结果一致。避免删减合约检查来绕过问题。

同一新版加 `-j 1`，在同一份磁盘输入上完整跑完打开与关闭，退出 0。首诊 306.11 秒，当前文件 0 条诊断。峰值 RSS 8103 MiB，返回时 RSS 212 MiB，平均 CPU 99.5%。工程读取 0.56 秒、解析 14.30 秒、HIR 9.12 秒、elaboration 与验证 281.82 秒，占总时间 92%。44,234 个 perf 用户态样本中，自耗最高的是 `infra_inherent.lookup`（4.30%），其次是 `validate_load_order`（3.61%）和 `slot_address<HirOwnerRecord>`（3.22%）。单线程改变了栈与调度方式，不能用它估计默认并行速度或确定崩溃的唯一原因。

为区分输入变化和二进制变化，保留的同步前二进制也在同一个 `~/luna` 上用默认并行度跑了 `--open-only`。首诊 79.22 秒，当前文件 0 条诊断，采样峰值 7120 MiB，elaboration 与验证 57.18 秒，退出 0。该轮与新版 cli_kit 回放短暂重叠。两版的默认打开各观察一次，应按回归优先排查，尚未二分定位到某个提交。

## 同一份源码的纯导航对照

固定目标 `/home/fin/luna`，在 `arguments.p|arse(` 处查询，未发送 didOpen。两个二进制在独立进程中各执行一轮。时间为实际墙钟秒，运行期间主机还有其他工作，旧版与重建有重叠。小幅差异不能据此认定为稳定提速。

| 操作 | 同步前 | 同步后 |
| --- | ---: | ---: |
| 第一次定义 | 38.26 | 36.38 |
| 第二次定义 | 38.12 | 37.37 |
| 补全 | 38.81 | 37.71 |

两次定义均正确跳到 `arguments.fl:262`。两版各自的两次请求均接近单核满载，第二次仍需几十秒。补全均给 2 项，缺少 `parse`。首个定义的 perf 用户态样本中，TokenKind 和 AstTag 的派生比较合计从 23.43% 到 23.61%。本轮没有对新程序插桩计数。合入未改变 LSP 调度、查询索引和驻留缓存的准入逻辑。上次定位的[缓存与多文件处理方案](profile.md)仍适用。

## 编辑与诊断

新程序运行 [burst.py](burst.py)，各档五次，数字为中位数。磁盘项在文件写完后发出通知，每种形式每档 15 个样本。内存编辑项包含 N 个模块和一个最后更新的调用方，累计 E2202 含重复推送，最终错误均为零。

| N | 逐文件磁盘通知 | 一条磁盘通知 | 内存编辑 | 推送数 | 累计 E2202 |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 0.62 ms | 0.61 ms | 4.18 ms | 3 | 1 |
| 8 | 7.93 ms | 1.24 ms | 39.17 ms | 17 | 36 |
| 16 | 18.16 ms | 1.68 ms | 113.04 ms | 33 | 136 |
| 32 | 55.55 ms | 2.81 ms | 380.29 ms | 65 | 528 |

20 轮均完成。跨包更改依赖时调用方未收到错误推送，恢复后也未收到清除推送，主动拉取可见变化。未落盘的新模块仍报 E4002。单独运行四种警告与宏展开组合，跳转结果均正确。导入符号补全用例仍以 `missing imported completion: load` 退出 1。

独立五行样例使用 `--no-cache`，每项 40 次，定义、补全、悬停、编辑到诊断的中位数分别为 0.65、0.67、1.98、1.89 ms。诊断版本和错误恢复 40/40 正确。两文件跳转、引用、重命名、关联位置及同包依赖诊断刷新通过。

## cli_kit 完整回放

新版打开 `~/luna/packages/cli_kit/src/tests.fl` 首诊 20.77 秒，两次定义分别为 4.70 秒、179 ms，均定位到 `parse_cmd.fl:92`。补全 174 ms，2 项中没有 `parse_argv`。悬停 13.28 秒，编辑至诊断 11.72 秒，打开与编辑后均为 0 条诊断，退出 0。采样峰值 RSS 4501 MiB，关闭文件后仍有 4455 MiB。

## 复现

构建与复测工作目录为 `/home/fin/.codex/worktrees/kit-apis/luna`。Stage-0 SHA-256 前缀 `4d41add51fb2`，同步前 `target/luna-kit-cli` 为 `3f8f87069216`，新二进制 `target/luna-kit-dev` 为 `2033c1acfcd7`。每个真实项目进程都使用单独的空缓存、`~/luna/library`、`~/luna` 的 cwd、rootUri 和 workspaceFolders。原始日志留在本机，未提交转储或二进制。

```sh
MALLOC_ARENA_MAX=4 python3 -B development/luna_safe.py --max-jobs 8 --timeout 800 \
  --max-rss-mib 10240 --kill-avail-mib 4096 --min-avail-mib 11600 \
  --luna-bin /home/fin/luna/target/cargo/release/luna -- \
  build compiler-neo/luna --sysroot library --cache-dir target/kit-neo-cache -j 8 -o target/luna-kit-dev

D=$(mktemp -d)
P=issues/0472-neo-lsp-repeated-query-latency-and-missing-import-completions
B=target/luna-kit-dev
export LUNA_TIMINGS=1
python3 -B "$P/repro.py" target/luna-kit-cli ~/luna --open-only --profile "$D/old-open.perf"
python3 -B "$P/repro.py" "$B" ~/luna --open-only --profile "$D/open.perf"
python3 -B "$P/repro.py" "$B" ~/luna --open-only -j 1 --request-timeout 320 --profile "$D/one.perf"
python3 -B "$P/repro.py" "$B" ~/luna --queries-only --profile "$D/disk.perf"
python3 -B "$P/repro.py" "$B" ~/luna --kit --profile "$D/kit.perf"
unset LUNA_TIMINGS
python3 -B "$P/repro.py" "$B" --fixture
python3 -B "$P/burst.py" "$B" --cache-cases
for n in 1 8 16 32; do
  for i in 1 2 3 4 5; do
    timeout 40s python3 -B "$P/burst.py" "$B" --count "$n"
  done
done
```

实际默认打开崩溃发生在完整回放的 didOpen 阶段。上面的默认打开探测命令将操作缩短至打开和关闭。新脚本会在 stdout 提前关闭时报告进程退出信号、已等待时间及采样峰值。perf 汇总只包含有完整响应的请求。

构建前两次受其他并发任务影响，被 4 GiB 主机内存保护中止。等待负载回落后构建成功，266.58 秒，峰值 RSS 4799 MiB。旧版纯导航、新版单线程和 cli_kit 的首次尝试也分别触发内存保护，表中仅取完整的重试结果。这些受保护的中止和默认并行时的 SIGSEGV 分别记录。
