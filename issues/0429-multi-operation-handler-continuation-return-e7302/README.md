# 0429 多操作处理器返回续延时触发 E7302

**已修复**。旧版 Stage‑0 在 x86‑64 Linux 上拒绝了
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

## 修复与回归

[处理器语义](../../docs/type/handlers.md#L65) 允许续延越过原安装位置，
前提是恢复时所需的栈与环境仍然有效。
[栈池协议](../../docs/algebraic-effect-and-delimited-continuation/effect-abi.md#L201)
要求显式栈池的借用覆盖续延的整个存活期。

[验证器](../../compiler/fcu_verify/src/memory_effects.rs) 现在让捕获结果保留实际的外部存储、
外层处理器帧和当前栈池的来源。同一层的其他操作在恢复点重新绑定，处理器数量不再决定帧依赖。
嵌套安装栈池时只选当前生效的池。验证器通过[返回可达性摘要](../../compiler/fcu_verify/src/codec.rs)
把依赖传递到调用方，区分新建挂起栈与转发已有值。对缺少函数体摘要的接口及间接调用，
验证器保留栈池依赖，并在遇到处理器时判断最内层捕获边界是否属于当前计算。
确认由嵌套处理器捕获的续延仍保留全部外层帧。栈池和帧的符号来源记录存活要求，
容器的 `connect` 不会因此把本地接收者当成外部存储。

原生 O0 和 O3 用例均已通过，保留 45 和两次清理的原始断言。
[外层帧回归 0095](../../compiler/fcu_verify/tests/soundness_wave6_verify.rs#L1001)
与[挂起后读取外层局部的回归 0155](../../compiler/luna/tests/soundness_wave10_e2e.rs) 均通过。
[来源回归](../../compiler/luna/tests/fcu_effect_rows_e2e.rs) 中的 `continuation_reach_`
用例覆盖同层及嵌套处理器、按值及按指针安装栈池、间接调用、跨函数传播、转发与栈池遮蔽，
同时要求栈池或外层处理器先于续延失效时报告 E7302 或 E7306。
