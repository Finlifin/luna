# 同模块内捕获式处理器返回后转发普通效应会终止进程

在仓库根目录使用 Stage-0 release 二进制运行

```sh
timeout 120 ./target/release/luna check issues/0371-mixed-handler-module/main.fl --sysroot library --cache-dir /tmp/luna-neo-w3-b -j 1 --format concise
timeout 120 ./target/release/luna test issues/0371-mixed-handler-module/main.fl --sysroot library --cache-dir /tmp/luna-neo-w3-b -j 1 --format concise
```

`check` 退出 0。`test` 退出 1。

```text
---- handler ----
exit code: terminated by signal
```

`run` 使用带 continuation 的 `query`，恢复后返回 42。`evaluate` 调用
`log_value` 转发普通效应 `trace`，外层处理器应收到相同的值并正常结束。

对照实验中，将 `query`、`inner` 和 `run` 一起移到同包的独立
`service.fl` 模块，改用 `service.run()` 后测试通过。直接使用 42
替代 `run()` 并去掉该组定义也通过。
