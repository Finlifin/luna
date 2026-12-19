# 只含整数的结构体在分离证明中被当成未知视图

```sh
./target/release/luna check issues/0417-empty-record-view/repro.fl --sysroot library --no-cache -j 3
```

在 `70589895f` 使用 Stage‑0（SHA256 前缀 `1e8cf1e43067`）运行，
得到 E7307，报告来源未知。按 `docs/resource-management/memory-effects.md`，
`carried_view` 只包含外部依赖，`Item` 唯一的字段是整数，故应检查通过。
若将该字段改为指针并传入 `n.ref`，则仍应报告同址 E7307。
这与 #0416 的闭包环境不同，复现只涉及普通结构体和直接调用。
