# 0462 ALG-059 · 泛型分配器下句柄切片被误判为项池的缓冲区借用

[复现](repro.fl) 中 `Key` 仅存四字节编号，`quote pool` 约束句柄的实例归属。
`options` 是局部定长数组。其切片借用该数组，未借用 `p.data` 的元素或分配。
`p.append` 读取两个编号，将和写入 `p.data`。扩容可以使旧元素借用失效，
但接下来只读取容器本身的新长度，预期为 1。
[对照](control.fl) 沿用相同的 Pool、Key、append 和切片参数，
将调用者中的分配器从泛型实例化改为显式使用默认值。两者最终使用同一个默认分配器。

在工作树根目录，x86-64 Stage-0 SHA256
`a584a542b0157bb78f8f4dd9107b58fbf7622795afe25d43522c84ae81602bf2`。

```sh
for source in control repro; do
    python3 -B development/luna_safe.py --max-jobs 1 --timeout 120 --luna-bin "$S0" -- \
        test "issues/0462-handle-slice-mistaken-for-pool-buffer-borrow/$source.fl" --sysroot library --cache-dir tmp/remy-cache
done
```

对照退出 0，1 项测试通过。复现退出 1，唯一诊断 E7302 将第 46 行的
`options.as_slice()` 视为借用 `p` 的后备存储，拒绝第 47 行的 `p.data.len()`。
具体丢失缓冲区归属的阶段尚未定位。ALG-059 在默认实例上覆盖完整的候选切片选择，
三分配器夹具对每个候选逐一执行线性试探和提交。泛型候选切片路径挂起。
