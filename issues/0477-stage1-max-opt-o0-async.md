# Stage-1 max-opt 在 -O 0 生成的异步测试进程收到 SIGSEGV

## 复现

在 Luna 仓库根目录复现。源码基线为 `cc8fbad29`，编译器来自 `f633c94ee` 的自举，在 Linux x86-64 上运行。下文用 `S1=target/bootstrap-28df3b8bc/stage1`，其他检出可换成对应的 Stage-1。

```bash
ulimit -c 0
for opt in 0 1; do
    "$S1" test packages/async_rt --sysroot library -j 4 --test-threads 1 \
        -Z backend=max-opt -O "$opt" \
        --filter select_group_await_first_and_loser_drop_convergence
    "$S1" test packages/copper_runtime/async --sysroot library -j 4 \
        --test-threads 1 -Z backend=max-opt -O "$opt"
done
```

## 实测

| 测试目标 | max-opt -O 0 | max-opt -O 1 |
| --- | --- | --- |
| async_rt 指定的单项测试 | 子进程信号 11，命令退出 1 | 1 项通过，退出 0 |
| Copper 可选异步包 | 3 个子进程均收到信号 11，命令退出 1 | 3 项通过，退出 0 |

[异步控件测试](../packages/copper_runtime/async/src/tests.fl) 中受影响的是 `delayed_actions_interrupt_alarm`、`reverse_mid_flight` 和 `unmount_cancels_nested_work_before_return`。TPDE `-O 0` 下这三项通过。仅用 [async_rt](../packages/async_rt) 即可复现，排查无需启动终端或 Lava。

## 预期与验收

相同用例在两档优化下应正常结束，并满足已有的取消、释放和完成顺序断言。请区分测试子进程与编译器自身的退出状态。优先从独立用例缩减，对照两档生成代码与运行时行为，目前没有证据将根因归给某个具体优化或运行时函数。保留两组目标和 TPDE 对照，不通过跳过测试或强制切换优化级别消除现象。
