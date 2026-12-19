# 0402 · 格式化时嵌套代码类型的左尖括号合并为移位运算符

在仓库根目录使用 Stage-0 二进制
`a4399b911fae4f28f90269ba1126ce097505108be7065099f02f7fdeacfaa457`。

```sh
file=issues/0402-code-type-format/repro.fl
./target/release/luna check "$file" --sysroot library
./target/release/luna fmt --check "$file"
```

原文检查返回 0。格式化器把 `meta.List< < |- u32 > >` 输出为
`meta.List<< |- u32 >>`，在重新解析时报告
`binary operator << must be surrounded by whitespace`，退出码为 1。
期望保留分隔，使[代码类型](../../docs/cmtt/index.md)作为普通类型实参
时仍然可以往返解析，连续两次格式化结果相同。
