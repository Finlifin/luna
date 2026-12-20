# 运行 Flurry host 示例

从仓库根目录执行，使用统一单二进制 `luna` 搭配仓库 sysroot（`--sysroot library`）：

标准库 `println` 演示：

```sh
./target/release/luna run development/examples/host-println.fl --sysroot library
```

[host-println.fl](host-println.fl) 用 comptime 函数 `status_format` 选择格式串。
`println(status_format(false), answer)` 输出 `answer = 42`。
`println(status_format(true), answer, true)` 输出 `answer = 42, ready = true`。
两个调用各自在编译期由 `std.fmt.Parse(format)` 确定变参域。

[host-stdout.fl](host-stdout.fl) 演示如何用 `.varargs = (answer, true)` 一次传入整个参数包。
两个字段仍由同一个格式串逐项检查，进程号则在运行时取得并传给 `println`。
文件、内存与平台接口的可用范围见 [std 说明](../../library/std/README.md)。

其他 host / sysroot 示例（含 `test` 块的可直接用 `luna test`，含 `run` 入口的可指定 `--entry run`）：

```sh
./target/release/luna check development/examples/host-arithmetic.fl --sysroot library
./target/release/luna test development/examples/host-library-tuple.fl --sysroot library
./target/release/luna build development/examples/host-arithmetic.fl --entry run --sysroot library --opt-level 3 -o /tmp/host-arithmetic
```

| 示例 | 内容 |
| --- | --- |
| `host-arithmetic.fl` | 函数调用和整数算术 |
| `host-number-theory.fl` | 循环与整数算法 |
| `host-library-tuple.fl` | 实际库中的 `Tuple` 与资源协议 |
| `host-list-clauses.fl` | 类型列表、延后签名和捕获声明值的函数工厂 |
| `host-staged-bitvec.fl` | 声明子句及普通 comptime 输入决定 `BitVec` 宽度 |

在自举 Stage-1（`/tmp/luna-stage1`）上，还可通过 `--backend=tpde`、`--backend=max-opt`、`--backend=wasm` 或 `--backend=llvm` 选择后端。
当前编译器架构见 [FCU 架构总览](../../docs/compilation/fcu-architecture/00-overview-and-roadmap.md)（早期历史基线审计保存在 [archive/architecture-audit.md](../archive/architecture-audit.md)）。
