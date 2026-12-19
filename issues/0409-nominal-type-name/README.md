# 名义类型反射返回内部项的调试文本

在仓库根目录执行

```sh
./target/release/luna test issues/0409-nominal-type-name/repro.fl --sysroot library -j 2 --no-cache
```

`library/meta/reflection/structure.fl` 的 `type_short_name` 约定去除包、模块前缀和类型实参。
对于不含类型实参的 `struct Sample {}`，预期结果为 `Sample`，测试退出 0。

现有 Stage-0 二进制（SHA-256 前缀 `a4399b911fae`）退出 1，实际返回
`Nominal { decl: DeclId(17930), args: [] }`。声明编号随编译输入变化。
将类型作为泛型参数传入后再查询短名也会遇到相同问题。
