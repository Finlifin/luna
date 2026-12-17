# 0373 同时传入运行时来源与枚举常量后局部类型无法降码

在仓库根目录使用 Stage-0 release 运行以下命令。

```sh
./target/release/luna check issues/0373-quote-and-enum-arguments/main.fl --sysroot library --cache-dir /tmp/luna-neo-w3-driver --format concise -j 1
./target/release/luna test issues/0373-quote-and-enum-arguments/main.fl --sysroot library --cache-dir /tmp/luna-neo-w3-driver --format concise -j 1
```

两个 `Frame` 实例共用同一运行时来源，枚举实参分别为两个已知常量。
`offset` 的类型始终为 `u32`。预期两次调用分别得到 42 和 40。
静态检查退出 0，测试编译在 IIR 降低阶段退出 1。

```text
luna: error: fcu_iir lowering failed for `main.choose`: (iir-error pending-comptime-computation "local[2]" (kind FieldType))
```
