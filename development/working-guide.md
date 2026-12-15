# 开发工具与证据入口

这里保留现有工具的必要操作说明，不保留旧阶段逐轮成功日志。
本轮未修改这些工具。当前规范以 [AGENTS.md](../AGENTS.md) 为准。

## 构建与检查

在仓库根目录执行：

```sh
python3 -B development/check.py --timeout 900 -- test -p fcu_elab
python3 -B development/check.py --timeout 900 -- test -p fcu_ptc
python3 -B development/check.py --timeout 900 -- test -p luna --test sysroot_preludes
python3 -B development/check.py --timeout 120 -- fmt --check
python3 -B development/command.py --timeout 120 -- cargo fmt --all -- --check
```

Cargo 经 `development/cargo.py` 固定复用 `/tmp/luna-dev-002/target`，自动添加 `--locked --offline`、允许编译用满 100% CPU 并受 90% 系统内存熔断上限保护，关闭 incremental 和 dev/test debuginfo。入口通过共享排他锁 `/tmp/luna-dev-002/cargo-maintenance.lock` 串行化构建/测试并管理缓存预算，严禁同时启动裸 `cargo` 命令。编辑编译中的源码会使结果对应旧输入，不应当作当前验证。开发通常用 dev/test；release 用于性能或确需优化的验收，同一阶段不要来回重建 profile。

在执行 `build`/`check`/`test`/`run` 前，`development/cargo.py` 会自动对当前 git 变更中
涉及的 `.rs` 文件执行格式化（遵循仓库根目录 [rustfmt.toml](../rustfmt.toml) 与
`development/rust_fmt.py` 的 item 间至少保留一空行规则，跳过 `rustfmt.toml` 中 `ignore`
列的片段文件，不会主动重排未改动源码）。需要跳过自动格式化时可传 `--no-fmt` 或设置
`LUNA_SKIP_AUTO_FMT=1`；手动格式化可用 `cargo.py fmt [--check] [--all | paths...]`。

使用 `development/cargo.py test` 或 `development/check.py` 跑多个 Luna 集成测试时，标准 sysroot 用例在同一次 Cargo 调用内共享内容寻址缓存。入口在共享构建目录旁分配独立目录，测试结束或失败后清理，重试会使用新目录。指定 `LUNA_TEST_CACHE_DIR` 可以保留缓存供多次调用复用，目录由调用者管理，切换编译器版本时应使用新目录。直接执行测试二进制时，默认目录是当前工作区的 `target/luna-test-flimg-cache`。验证冷启动、损坏恢复、清理等行为的用例使用独立临时目录。

## 单二进制 CLI

```sh
python3 -B development/check.py --timeout 900 -- run -p luna -- check app.fl --sysroot library
python3 -B development/check.py --timeout 900 -- run -p luna -- test app.fl --sysroot library
python3 -B development/check.py --timeout 900 -- run -p luna -- build app.fl --sysroot library -o /tmp/app
python3 -B development/check.py --timeout 900 -- run -p luna -- comptime app.fl --entry Schema --sysroot library
python3 -B development/check.py --timeout 900 -- run -p luna -- dump app.fl --emit iir --item main --sysroot library
```

示例中的 `app.fl`/`Schema` 是占位输入。实际帮助用 `luna help <command>` 或 `luna <command> --help`。当前单二进制 `luna` 子命令覆盖：

- **构建、运行与测试**：`check`、`build`、`run`、`test`（默认 native LLVM 引擎，可选 `--engine reference`）、`comptime`、`clean`
- **包与工程管理**：`init`、`new`、`add`、`tree`、`lock`、`metadata`
- **语义查询、检视与重构（Agent / IDE）**：`outline`、`query`、`inspect`（`item`/`verify`）、`expand`、`explain`、`eval`、`refactor`、`dump`（`ast`/`hir`/`iir`/`llvm`/`asm`）、`demangle`、`symbolize`、`fmt`、`lsp`、`mcp`

旧 NIR 时代的 `analyze`、`interpret`、`packages`、`serve packages-v1` 与 `--emit nir` 均已退役。`check` 不替代完整程序形式验证；reference 执行也不是 LLVM 原生验收。语义选择器使用点路径，文件路径仍用操作系统路径。

## 现有验收与测量工具

| 入口 | 用途 |
| --- | --- |
| `reproduce.py` | 对已有二进制作受控超时复现 |
| `report.py` | 读取本轮过程和结果证据 |
| `backtrace.py` | 可选回溯；不可用时不阻塞独立工作 |
| `library_check.py` | 分阶段真实库检查，支持选择阶段 |
| `build_host_driver.py` | 构建并保留本次私有 driver，复用受管缓存 |
| `run_host.py` | 构建并执行单个 host 示例 |
| `host_examples.py` | 按登记用例运行原生程序，可对照 O0/O3 |
| `comptime_bench.py` | invocation/容器/会话测量 |
| `builder_source_bench.py` | 源码 builder 发布成本测量 |

具体参数从对应脚本 `--help` 读取，不以旧文档里的用例总数作为当前事实。
examples/repros 是持续保留的输入；library-prototypes 仍是未完成历史接口草稿。

## 进程和日志

wrapper 关闭 stdin、保留退出码和 stdout/stderr，并在返回的目录保存 result.json。
检查证据同时看实际 command、cwd、状态、退出码和输出，不引用旧日志冒充本轮运行。
观察超时不代表进程结束，继续轮询同一 handle；不能看到旧 running 文件就另启动构建。

证据保存失败返回 125；若终端报告 `report_saved: false` 或 `summary_saved: false`，
磁盘旧报告不是本次终态。读取终端附带的 evidence，不根据存储失败自动重跑已执行程序。
流量排空、进程回收和产物失败规则以 process_tools 与各脚本当前实现为准。

## 提交

```sh
python3 -B development/commit.py --manifest /tmp/change.manifest --message-file /tmp/change.message --dry-run
python3 -B development/commit.py --manifest /tmp/change.manifest --message-file /tmp/change.message
git log -1 --format=%B
```

manifest 每行一个本次路径，包括删除项；message 使用 `type(scope): summary` 与 Changes
正文，有实质限制时加 Limitations，不写 Validation。commit 已获授权，push 需用户另行要求。
脚本不绕过沙箱权限，沿用已有批准前缀。先看 status/diff，保护不属于本次的修改。

历史整理工具 rebase.py/rebase_history.py 保留，但不属于日常提交的自动前置步骤，
不能擅自重写他人或远端历史。需要时先读帮助及实际计划，再按当前授权处理。
