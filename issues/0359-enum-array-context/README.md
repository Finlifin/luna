# 0359 Stage-0 的数组字面量未按泛型形参中的枚举元素类型降码

在 dev `696f62e0e` 的工作区使用 luna 0.1.0 执行

```sh
./target/release/luna check issues/0359-enum-array-context/repro.fl --sysroot library --cache-dir /tmp/luna-neo-wave1
./target/release/luna test issues/0359-enum-array-context/repro.fl --sysroot library --cache-dir /tmp/luna-neo-wave1
```

静态检查退出 0，原生测试退出 1。LLVM 模块校验发现调用处传入
`[2 x { ptr, i64 }]`，而形参要求 `[2 x i8]`。

`take` 声明的数组元素类型已固定为 `Kind`，只有长度 `N` 参与推断。
`.first` 和 `.second` 应按目标元素类型解析，与显式传入
`[Kind.first, Kind.second]` 的 ABI 一致。该问题影响按长度泛型的
词法 token 序列断言。
