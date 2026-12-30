# 0439 编译期对两个 u32 默认排序时报 meta.cmp 缺少函数体

DS-24 在编译期按符号升序构建词典时触发。此处只保留两项
`meta.List<u32>`、一次 `sorted()` 和首元素读取，不依赖任何挑战包。

在仓库根目录执行，`S0` 指向 x86_64 Stage-0。复现二进制的 SHA256 为
`a584a542b0157bb78f8f4dd9107b58fbf7622795afe25d43522c84ae81602bf2`。

```sh
python3 -B development/luna_safe.py --max-jobs 1 --timeout 120 --luna-bin "$S0" -- \
    check issues/0439-comptime-u32-sort-missing-cmp-body --sysroot library --cache-dir tmp/fm/issues-cache
```

期望检查成功，`MINIMUM` 为 `1u32`。实际退出 1，诊断指向
`src/main.fl:8:1`。

```text
[E2503] Error: const evaluation failed for `MINIMUM`: missing comptime body for `meta.cmp`
```

把唯一的 `values.sorted()` 换成 `values.sorted_by(|left, right| left < right)`
后同一检查退出 0。原始词典中 `sort_in_place()` 也触发相同错误。

[默认排序](../../library/meta/data/list.fl) 调用 `left.as(ComptimeOrd).lt(right)`，
[默认 lt 与 u32 的 cmp 实现](../../library/meta/numeric/ordering.fl) 都有函数体。
请核查编译期在默认方法中解析具体 `Self` 的 trait 成员时是否丢失了实现。
这只是排查方向，尚未定位编译器内部的失效步骤。
