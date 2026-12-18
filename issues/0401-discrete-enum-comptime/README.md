# 0401 · 全覆盖位模式枚举转换后的编译期匹配报 E2503

两个互斥的单比特前缀覆盖整个 u8 域。170 的高位为 1，低 7 位为 42。
两个文件仅在 word 函数是否为 comptime 上有区别。按
[枚举编码规则](../../docs/type/user-defined-types/enums.md)和
[位模式规则](../../docs/control-flow/pattern-matching/bitvec.md)，
两者应当命中 red 并返回 42。

在仓库根目录使用 Stage-0 二进制
`a4399b911fae4f28f90269ba1126ce097505108be7065099f02f7fdeacfaa457`。

```sh
dir=issues/0401-discrete-enum-comptime
./target/release/luna build "$dir/repro.fl" --sysroot library --no-cache -o /tmp/enum-ct
./target/release/luna build "$dir/runtime.fl" --sysroot library --no-cache -o /tmp/enum-rt
/tmp/enum-rt
```

编译期版本在调用 word 处报 E2503，消息为 non-exhaustive pattern match。
运行期版本构建成功，程序退出码为 42。把输入换成
`(170u8'bitvec).as(Color)` 也能复现相同的编译期错误。
