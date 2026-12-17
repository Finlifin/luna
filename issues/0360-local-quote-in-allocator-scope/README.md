# 0360 带运行时 allocator 参数的调用者向另一函数传递局部 quote 实参

在 dev `696f62e0e` 的工作区使用 luna 0.1.0 执行

```sh
./target/release/luna check issues/0360-local-quote-in-allocator-scope/repro.fl --sysroot library --cache-dir /tmp/luna-neo-wave1
./target/release/luna test issues/0360-local-quote-in-allocator-scope/repro.fl --sysroot library --cache-dir /tmp/luna-neo-wave1
```

静态检查退出 0，原生测试退出 1，测试进程被信号终止。
`value` 的 `data` 由调用点的 `n.ref` 绑定，读取时 `n` 仍在作用域内，
预期结果为 42。该例不含代数效应、容器或源码映射，保留了格式化器
创建源码快照时外层 allocator 身份和内层局部 quote 实参的组合。
