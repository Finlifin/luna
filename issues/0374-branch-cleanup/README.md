# 0374 错误限定值仅在部分分支取出载荷时，测试进程被信号终止

在仓库根目录执行以下命令。

```sh
./target/release/luna check issues/0374-branch-cleanup/main.fl --sysroot library --cache-dir /tmp/luna-w4-verify -j 4
./target/release/luna test issues/0374-branch-cleanup/main.fl --sysroot library --cache-dir /tmp/luna-w4-verify -j 4
```

`parse` 的错误分支返回带整数的错误，成功分支返回持有两个向量的值。
调用方在错误分支只检查错误种类，只有成功分支调用 `unwrap`。
三次调用都应正常完成，错误分支不应清理未初始化的成功载荷。

Stage-0 静态检查退出 0，测试退出 1。以下为实际结果。

```text
test branch_cleanup ... FAILED
---- branch_cleanup ----
exit code: terminated by signal
```

此例独立于验证层实现。尚未定位造成信号的具体降码步骤。
