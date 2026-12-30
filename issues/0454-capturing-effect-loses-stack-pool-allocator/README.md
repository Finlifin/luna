# 0454 自定义分配器栈池移交到捕获型效应时丢失环境

ALG-097 以运行时依赖分配器构造 BoundedStackPool。仅分配并析构通过，
安装到效应处理器则在 FCU IIR 降码时失败。单一处理器只恢复一次，结果应为 42，
完成后活动栈槽应为零。x86_64 Stage-0 a584a542b0157bb78f8f4dd9107b58fbf7622795afe25d43522c84ae81602bf2。

```sh
for name in alloc baseline custom generic; do
    python3 -B development/luna_safe.py --max-jobs 1 --timeout 120 \
        --luna-bin target/grand-challenge/stage0 -- test "issues/0454-capturing-effect-loses-stack-pool-allocator/$name.fl" \
        --sysroot library --cache-dir target/grand-challenge/inline-cache
done
```

| 样例 | 结果 |
| --- | --- |
| [alloc](alloc.fl) | 自定义池只构造与析构，退出 0 |
| [baseline](baseline.fl) | 默认池加处理器，退出 0 |
| [custom](custom.fl) | 直接传入自定义池，退出 1，unresolved-hole，sort runtime |
| [generic](generic.fl) | 从 StackPool 泛型方法传入，退出 1，std.stack_pool_vtable_acquire 调用者交付 0 个环境实参，函数体要求 1 个 |

需检查栈池适配器的实例身份替换与间接调用环境传递，不能将自定义分配器静默替换为默认分配器。
