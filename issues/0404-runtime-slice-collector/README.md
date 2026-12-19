# Stage-0 未能生成变长 Slice 参数的收集代码

在仓库根目录用 Stage-0 二进制
`a4399b911fae4f28f90269ba1126ce097505108be7065099f02f7fdeacfaa457`
和提交 `79ab24dda` 的 library 复现。

```sh
src=issues/0404-runtime-slice-collector/repro.fl
./target/release/luna check "$src" --sysroot library --no-cache -j 4
for opt in 0 2; do
    ./target/release/luna build "$src" --sysroot library --no-cache -j 4 \
        --opt-level "$opt" -o "/tmp/count-$opt" && "/tmp/count-$opt"
    echo "$opt $?"
done
```

`count` 只观察长度。预期两个实参形成长度为 2 的切片，程序返回 2。
实际检查退出 0，两个优化级别构建都退出 1。LLVM-C 在
`builtin.variadic_collect` 报 `indirect call ... has non-callable callee`，
被调用对象和返回类型都为 `DomainMarker(Any)`。例中没有元素下标访问。
