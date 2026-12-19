# 无外部依赖的记录无法证明携带视图分离

在 Stage‑0（SHA256 前缀 `592c07fe84a0`）执行

```sh
./target/release/luna check issues/0423-empty-carried-record/repro.fl --sysroot library --no-cache -j 3
```

`Item` 只有一个 `u32` 字段，没有携带任何外部存储依赖。
`value'reach` 是空视图，与任意缓冲区分离。预期通过，实际在
`accept(p, value)` 报 E7307。参见[内存效果](../../docs/resource-management/memory-effects.md)。

[待迁移的 Vec 契约](vec-contract.patch) 同时暴露了四处 E7307，
涉及 `snapshot_test` 的插入排序以及编译器的表达式交付与代码生成输入。
修复空视图后需要分别核对复合值的来源。不得将未知来源当作空视图。
