# 函数类型谓词在条件实现选择中失效

在 `76dd3b854` 的 library 和 Stage‑0 二进制
`a4399b911fae4f28f90269ba1126ce097505108be7065099f02f7fdeacfaa457` 上复现。

```sh
src=issues/0405-function-predicate/repro.fl
./target/release/luna check "$src" --sysroot library --no-cache -j 2
./target/release/luna build "$src" --sysroot library --no-cache -j 2 -o /tmp/observe-kind
/tmp/observe-kind
echo $?
```

`Item` 是结构体。唯一的条件实现要求类型是函数，因此
`accept(Item { value: 7i32 })` 应因缺少 `Callable` 证据而失败。
实际检查和构建都退出 0。程序返回 42，证实同一个谓词直接用于
`inline if` 时返回 false。把条件改成 `requires false` 后，检查按预期报 E2237。
