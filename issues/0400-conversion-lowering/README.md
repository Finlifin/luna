# Stage-0 在转换协议调用通过检查后无法生成可执行文件

Stage-0 的 SHA-256 为
`a4399b911fae4f28f90269ba1126ce097505108be7065099f02f7fdeacfaa457`。
使用 `962acb198` 的转换契约和增加返回来源的版本，结果相同。

```sh
for name in scalar into scalar_try try_into; do
    path="issues/0400-conversion-lowering/$name.fl"
    ./target/release/luna check "$path" --sysroot library --no-cache -j 2
    ./target/release/luna build "$path" --sysroot library --no-cache -j 2 -o "/tmp/luna-400-$name"
done
```

四个程序都对相同类型执行转换，预期均可编译并返回 42。四次检查均成功。
`scalar` 构建成功且运行返回 42。其余三个在构建时退出 1。

| 输入 | 失败位置 | 诊断摘要 |
| --- | --- | --- |
| `into.fl` | LLVM-C 发射 | `missing linked callee 0` |
| `scalar_try.fl` | `builtin.try_into` 特化 | `ConversionErr` 与 `Target.as(TryFrom).Err` 不匹配 |
| `try_into.fl` | IIR 降码 | `match_plan[0].scrutinee_ty` 含未完成的 `FieldType` |
