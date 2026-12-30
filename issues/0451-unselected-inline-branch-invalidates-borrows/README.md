# 0451 私有函数的内存效果摘要包含未选 inline 分支的 kill

DS-17 试图区分预留后写入和常规增长时遇到此诊断。
[复现](repro.fl) 中 `store` 是私有函数，只有 `reserved == false` 的分支
会调用 `Vec.push`。唯一调用 `store(true, data)` 在编译期已经选定覆盖首元素。
[对照](control.fl) 保留函数签名、调用和测试，直接写出选中分支。

在仓库根目录以固定的 x86_64 Stage-0 运行，二进制 SHA256 为
`a584a542b0157bb78f8f4dd9107b58fbf7622795afe25d43522c84ae81602bf2`。

```sh
for example in repro control; do
    python3 -B development/luna_safe.py --max-jobs 1 --timeout 120 --luna-bin "$S0" -- \
        test "issues/0451-unselected-inline-branch-invalidates-borrows/$example.fl" --sysroot library --cache-dir tmp/finger/cache
done
```

`repro.fl` 退出 1，在第 15 行报告两次 E7301，
称 `store` 需要 `kill(.heap)` 和 `kill(data.buffer())`。
`control.fl` 退出 0，`test exact ... ok`。

按[编译期分支选择](../../docs/comptime/inlining-comptime-code.md)与
[私有内存效果推导](../../docs/resource-management/memory-effects.md)，
预期两个分支都接受定义检查，具体调用的推导摘要只需要已选分支的效果。
两个例子都应把首元素改为 9，保留原存储。若传 false 则仍须检查增长可能导致的失效。
这是调用点效果精度问题，尚未定位摘要合并或实例化时的具体原因。
