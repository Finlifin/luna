# 0433 ALG-016 · 带分配器依赖的固有方法把显式宽度 31 交付成 0

[复现](repro.fl) 的泛型调用方以 `A` 和 `quote alloc` 实例化
`Matrix`，再明确提供固有方法的 `width<31usize>()`。
方法只返回子句实参。按[参数阶段与子句](../../docs/functions/comptime_fn.md)
以及[运行时依赖类型](../../docs/type/runtime-dependent-type.md)，
接收类型所需的分配器环境和方法的宽度应分别交付。
[对照](position.fl) 只将同一个宽度改为普通位置 comptime 参数。

在仓库基线 `05d9d21f`、Stage-0 SHA-256
`6f8d6b22b42634175c9ddfaed9b01e5b0cee7e723ebd5a25cdbd45f22ea70df9`
上从仓库根目录依次执行

```sh
python3 -B development/luna_safe.py --max-jobs 1 --timeout 120 --luna-bin /home/fin/luna/tmp/luna-arm64-s0 -- test issues/0433-allocator-method-width-argument-becomes-zero/repro.fl --sysroot library --cache-dir tmp/alloc-cache
python3 -B development/luna_safe.py --max-jobs 1 --timeout 120 --luna-bin /home/fin/luna/tmp/luna-arm64-s0 -- test issues/0433-allocator-method-width-argument-becomes-zero/position.fl --sysroot library --cache-dir tmp/alloc-cache
```

预期两个测试均读到 31。实际 x86_64 原生测试中，复现完成编译后输出
`observed 0`，随后断言失败，测试命令退出 1。对照执行通过，退出 0。
在原始 Myers 内核中，宽度作为除数参与计算字块数量，该偏差会使合法输入中止。
