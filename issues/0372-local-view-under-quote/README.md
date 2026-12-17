# 0372 外层有运行时依赖时局部模式视图的类型实参无法降码

在仓库根目录使用当前 Stage-0 release 复现。

```sh
./target/release/luna check issues/0372-local-view-under-quote/main.fl --sysroot library --cache-dir /tmp/luna-neo-w3-driver --format concise -j 1
./target/release/luna test issues/0372-local-view-under-quote/main.fl --sysroot library --cache-dir /tmp/luna-neo-w3-driver --format concise -j 1
```

`read` 从外层获得 `increment`，用普通参数 `source` 构造局部依赖的
`Read<source>`。两个存储在匹配期间均有效，预期测试读到 42。
静态检查退出 0，原生测试在 IIR 降低阶段退出 1。

```text
luna: error: fcu_iir lowering failed for `main.read`: (iir-error unresolved-hole "callee[0].type_arg" (index 1) (sort runtime))
```
