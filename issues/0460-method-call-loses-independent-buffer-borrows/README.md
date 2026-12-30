# 0460 DS-22 · 独立列的借用经过方法封装后被拒绝

[最小复现](repro.fl) 用两个独立拥有存储的 Vec 表示节点和数据。
`item` 只借用数据缓冲区，`grow_nodes` 只可能使节点缓冲区失效。
[可达性规则](../../docs/resource-management/reachability.md) 区分外部依赖和拥有的存储。
预期从数据列借用的值在节点列扩容后仍能读取 8。
[对照](control.fl) 将这两个操作直接写在字段上，保留完全相同的结构与方法定义。

在仓库根目录使用 x86-64 Stage-0，SHA-256 为
`a584a542b0157bb78f8f4dd9107b58fbf7622795afe25d43522c84ae81602bf2`。

```sh
for example in repro control; do
    python3 -B development/luna_safe.py --timeout 120 --max-jobs 1 --luna-bin "$S0" -- \
        test "issues/0460-method-call-loses-independent-buffer-borrows/$example.fl" --sysroot library --cache-dir tmp/champ-view-cache
done
```

复现退出 1，E7302 将第 26 行的失效归因于整个 map 的后备存储。
对照退出 0，执行一项测试。只直接访问其中一个字段仍报 E7302。
尚未定位视图与方法接收者之间的投影在哪一步丢失。
CHAMP 另测预留容量后原地追加的借用稳定性，未把跨独立列扩容计作通过。
