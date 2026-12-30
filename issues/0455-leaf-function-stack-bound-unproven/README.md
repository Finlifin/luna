# 0455 Stage-0 对简单叶函数返回保守的栈界查询结果

ALG-097 将每个参与者放入 BoundedStackPool，编译期用
`verify_bounded_stack_bytes(actor, 65536usize)` 检查入口。无循环、无用户间接调用的
两个等价枚举判定中，派生 Eq 比较返回 false，模式匹配返回 true。
[复现](repro.fl) 同时保留标量加法、数组、断言等对照。无编译器修改。

```sh
python3 -B development/luna_safe.py --max-jobs 1 --timeout 120 \
  --luna-bin target/grand-challenge/stage0 -- test issues/0455-leaf-function-stack-bound-unproven/repro.fl \
  --sysroot library --cache-dir target/grand-challenge/inline-cache
```

x86_64 Stage-0 a584a542b0157bb78f8f4dd9107b58fbf7622795afe25d43522c84ae81602bf2
退出 1，simple、tagged 通过，equality、index、checked、repeat 的栈界断言失败。
这是栈上界推导能力的调查项。索引和断言可能通过 panic 引入外部调用，
保守拒绝不代表机器帧实际超限。应区分无法推导、未知外部调用和确实超额，
并检查派生比较与等价模式匹配的推导差异。不得以放宽槽容量检查替代推导。
