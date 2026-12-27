# 多操作处理器返回续延时触发 E7302

**待解决**。Stage‑0 在 x86‑64 Linux 上拒绝了
[`capturing_continuations_and_stack_pool_zero_tls_e2e`](../../compiler/luna/tests/fcu_continuations_e2e.rs#L919)
中的第一次挂起。该用例在同一层安装直接传递、直接调用和捕获型处理器。
显式栈池及计数器在外层仍然存活，调用方取出续延后换一组处理器恢复执行。
测试要求第二次恢复得到 45，恢复和放弃两条路径合计清理两次。

## 复现

在仓库根目录执行

```sh
python3 -B development/check.py --no-fmt --timeout 900 -- test -p luna --release --jobs 2 --test fcu_continuations_e2e capturing_continuations_and_stack_pool_zero_tls_e2e
```

对比 `61e160bf` 与 `a653cfc9` 对应的 Stage‑0，用例中的 Flurry 程序均在
验证阶段报告 E7302，尚未进入 O0 或 O3 原生执行。新加的
[未匹配请求转发用例](../../compiler/luna/tests/capture_forward_e2e.rs) 通过，覆盖的处理器组合不同。

## 需要区分的依赖

[处理器语义](../../docs/type/handlers.md#L65) 允许续延越过原安装位置，
前提是恢复时所需的栈与环境仍然有效。
[栈池协议](../../docs/algebraic-effect-and-delimited-continuation/effect-abi.md#L201)
要求显式栈池的借用覆盖续延的整个存活期。

[验证器](../../compiler/fcu_verify/src/memory_effects.rs#L10066) 在处理器个数大于一时
给捕获的续延附加当前处理器帧依赖。
[调用结果传播](../../compiler/fcu_verify/src/memory_effects.rs#L14889)
也会给可能携带续延的效应调用结果附加活动帧依赖。需要分别核对挂起栈保留的环境、
恢复时重新取得的处理器和显式栈池来源。单凭处理器数量无法区分这些情况。

后续验收应保留 [0095 的外层帧存活检查](../../compiler/fcu_verify/tests/soundness_wave6_verify.rs#L1001)，
并覆盖栈池先于续延失效的拒绝例。当前没有放宽验证器，也没有修改原用例的期望值。
