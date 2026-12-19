# 0403 · 代码生成器把空的列表变参绑定为单元值

依据[变参收集](../../docs/functions/parameters.md)和
[代码生成器的参数](../../docs/cmtt/index.md)，形参类型描述整个收集结果。
传给 `pick` 的唯一实参绑定 `first`，其余零个实参应通过
`meta.List` 的编译期收集协议生成空列表，`last()` 返回空，最终选择
`first`。这里没有让代码值跨越运行时边界，也没有捕获运行时数据。

在仓库根目录使用 Stage-0 二进制
`a4399b911fae4f28f90269ba1126ce097505108be7065099f02f7fdeacfaa457`。

```sh
dir=issues/0403-code-variadic-collector
for name in data single repro; do
    ./target/release/luna build "$dir/$name.fl" --sysroot library --no-cache -j 4 -o "/tmp/$name" &&
        "/tmp/$name"
    echo "$name $?"
done
```

普通数据的空列表收集和单个代码形参均得到 42。两者组合后预期仍为 42，
实际在 `rest.last()` 报 E2266，接收者被判为 `()`。复现保留嵌套尖括号的
分隔空格，另见 [0402](../0402-code-type-format/README.md)。
