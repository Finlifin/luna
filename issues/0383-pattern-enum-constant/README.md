# 0383 · 结构体关联常量中的离散枚举值与直接构造不一致

在 Linux x86-64 上从仓库根执行

```sh
./target/release/luna test issues/0383-pattern-enum-constant/repro.fl --sysroot library
```

Stage-0 的 SHA-256 为 `a0fcd6771c60b9c86b499358e17fe2607f87422565e84240183556de8edfd307`。
测试退出 1，输出 `direct 47 constant 0`。两条表达式构造了相同的记录，
字段都指定 `Label.active`，因此预期读回的两个编码均为 47。实际读回的 0
不符合任何已声明的变体。复现不使用泛型、可选类型、外部依赖或不安全转换。
