# 0358 Stage-0 局部运行时依赖的效应行未完成替换

在 dev `696f62e0e` 的工作区使用 luna 0.1.0 执行

```sh
./target/release/luna check issues/0358-local-quote-effect-row/repro.fl --sysroot library --cache-dir /tmp/luna-neo-wave1
./target/release/luna test issues/0358-local-quote-effect-row/repro.fl --sysroot library --cache-dir /tmp/luna-neo-wave1
```

静态检查退出 0。原生测试退出 1，LLVM 发射前的 IIR 校验报告
`unresolved-hole "callee_effect_row[0]"`，两个 runtime 索引分别为 0 和 1。

[运行时依赖](../../docs/type/runtime-dependent-type.md)绑定到当前调用的
`map.ref` 和 `file`。调用点已处理 `diagnostic` 和 `ReadErr`，应得到
`Stream<map.ref, file>` 并通过计数断言。将 handler 放入显式接收
两个 quote 实参的命名函数后能正常生成代码。这影响直接在测试函数内
构造快照并处理词法或语法诊断的调用。
