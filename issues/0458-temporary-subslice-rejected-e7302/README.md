# 0458 DS-25 · 由临时切片取得子切片时误报 E7302

[连续调用](chained.fl) 先在局部数组上调用 `as_slice()`，再截取元素 1 和 2。
[具名切片](named.fl) 仅将前一个切片绑定为局部变量。两者读取子切片时，
原始数组都在作用域内，期间没有移动、写入或释放，预期都能读到 8。

[Array.as_slice 的结果限定](../../library/builtin/mem/array.fl#L175) 指向数组。
[Slice.slice 的结果限定](../../library/builtin/mem/slice.fl#L420) 为 `&self.* ?Slice<T>`，
按 [AsCell 接收者适配](../../docs/type/receiver-adaptation.md#L65)
和 [Slice 的实现](../../library/builtin/mem/slice.fl#L73)，这里的 `self.*` 指代底层元素区间。
前一个切片的临时描述符在语句末结束生命周期时，底层数组依旧有效。

在仓库根目录运行，基线 `195b6013`，x86-64 Stage-0 SHA-256 为
`a584a542b0157bb78f8f4dd9107b58fbf7622795afe25d43522c84ae81602bf2`。

```sh
for case in chained named; do
    python3 -B development/luna_safe.py --max-jobs 1 --timeout 120 --luna-bin target/grand-challenge/stage0 -- \
        run "issues/0458-temporary-subslice-rejected-e7302/$case.fl" --sysroot library --cache-dir tmp/moveindex-cache
done
```

连续调用在第 6 行使用 `sub` 时报告 E7302，提示 `target temporary value was dropped at the end of its statement`，退出 1。
具名切片退出 0。DS-25 对拍使用显式具名切片。修复时仍应拒绝底层数组本身为失效临时值的情形。
