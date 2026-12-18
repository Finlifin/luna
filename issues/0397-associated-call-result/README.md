# 0397 · 具名关联函数的具体返回类型在 LLVM 降码时变成空结构体

Stage-0 的 release 二进制 SHA-256 为
`a4399b911fae4f28f90269ba1126ce097505108be7065099f02f7fdeacfaa457`。

```sh
for src in repro lambda; do
    path="issues/0397-associated-call-result/$src.fl"
    ./target/release/luna check "$path" --sysroot library --no-cache -j 2
    ./target/release/luna test "$path" --sysroot library --no-cache -j 2
done
```

两个例子中，`Out` 的类型都是普通的纯编译时函数。`Width(6)` 返回
`u8`，所以 `small()` 应能返回 `1u8`。两者均通过 `check`。

`repro.fl` 直接将 `Width` 赋给关联项。`test` 在 LLVM 优化前的
校验阶段退出 1。调用 `small` 得到 `{}`，而 `assert_eq` 需要 `i8`。

`lambda.fl` 将同一个调用写在无捕获 lambda 中，测试通过。
