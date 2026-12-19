# 公开函数的泛型规格视图在 quote 实参处丢失实现覆盖

在 `648a65215` 上使用 Stage‑0（SHA256 前缀 `1e8cf1e43067`）执行

```sh
./target/release/luna check issues/0421-quote-view-override/repro.fl --sysroot library --no-cache -j 8
./target/release/luna check issues/0421-quote-view-override/write.fl --sysroot library --no-cache -j 8
```

按[抽象视图](../../docs/resource-management/memory-views.md)和
[内存效果](../../docs/resource-management/memory-effects.md)，泛型约束下应保留
规格成员身份及其接收者。此处调用者和具体实现位于同一模块，选定实现后
可以展开该实现的视图。`use_store` 是公开函数，调用方依赖它的接口。

- `repro.fl` 中，具体实现将默认的接收者视图改为空视图。预期通过，
  实际在第 30 行报 E7305。仅将规格中的 `S.as(Store).region(p)` 换为
  `Inert.as(Store).region(ptr)` 即通过。
- `write.fl` 交换两处视图定义。具体实现允许写入接收者，应拒绝传入
  只读常量，Stage‑0 正确报告 E7305。

Stage‑1（`648a65215`，使用已迁移契约的六包 sysroot）分别报 E7301
和退出 0。修正时须同时检查两个方向，不能直接沿用 trait 默认实现。
