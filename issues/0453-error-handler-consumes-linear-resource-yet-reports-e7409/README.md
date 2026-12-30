# 0453 ALG-092 · 后缀错误处理分支已消费线性资源仍触发 E7409

[复现](repro.fl) 和[对照](control.fl) 都在成功路径与失败返回之前各关闭一次
`Lease`。复现使用 `attempt(fail)! { _ as err => ... }` 捕获整个错误行，
对照显式匹配错误结果的成功和失败两种情况。

根据[错误处理语义](../../docs/algebraic-effect-and-delimited-continuation/error-handling.md)，
只有未覆盖的错误需要沿剩余传播路径退出。这里的捕获分支覆盖所有可能错误，
在返回前执行 `close(lease)`。正常路径在函数结尾也执行一次。
按[线性消费规则](../../docs/resource-management/once-clone-copy.md)，
预期两份程序均可通过并执行测试。

在仓库根目录使用 x86-64 Stage-0，SHA-256 为
`a584a542b0157bb78f8f4dd9107b58fbf7622795afe25d43522c84ae81602bf2`。

```sh
for sample in repro control; do
    python3 -B development/luna_safe.py --max-jobs 1 --timeout 120 --luna-bin "$S0" -- \
        test "issues/0453-error-handler-consumes-linear-resource-yet-reports-e7409/$sample.fl" --sysroot library --cache-dir tmp/ssi-cache
done
```

在同内容的临时目录 `tmp/ssi/issue` 复验。复现退出 1，
在后缀错误处理处同时报告两条 E7409，分别标注提前传播和函数返回。
对照退出 0，通过 `consume_on_both_paths`。本次未定位编译器内部原因。
ALG-092 的分配失败路径使用完整的错误结果匹配，保留显式中止和错误重传。
