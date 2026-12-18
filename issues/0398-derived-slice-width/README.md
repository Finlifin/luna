# 0398 · 派生方法中基于类型布局计算的编译期位宽被视为动态值

Stage-0 的 release 二进制 SHA-256 为
`a4399b911fae4f28f90269ba1126ce097505108be7065099f02f7fdeacfaa457`。

```sh
for src in derive explicit; do
    path="issues/0398-derived-slice-width/$src.fl"
    ./target/release/luna check "$path" --sysroot library --no-cache -j 2
    ./target/release/luna test "$path" --sysroot library --no-cache -j 2
done
```

两个版本调用同一个纯编译期函数 `Width(Self)`。在 `u8` 上，
`Type.size_of(Self)` 为 1，故切片 `0..width` 的宽度为 8。
按 [BitVec 切片契约](../../docs/program-synthesis/bitvec-algebra.md)，
结果宽度在编译期可确定，取 `511u32` 的低 8 位应产生 `255u8`。

`explicit.fl` 中的手写实现通过检查和运行测试。`derive.fl`
仅改用默认派生，检查与测试均在第 13 行报 E2238。将 `Width`
的条件替换为 `T == u8` 后派生版本也可运行。
