# 有限的独立泛型实例触发单声明递归保护

```sh
./target/release/luna build issues/0420-finite-instantiations/repro.fl --sysroot library --no-cache -j 3 -o /tmp/luna-0420
```

在 34e6745c8 使用 Stage‑0（SHA256 前缀 `1e8cf1e43067`）构建时，
`compiler/luna/src/fcu_driver.rs` 中的 `MAX_MONO_PER_DECL` 拒绝第 513 个实例。
这里没有递归，所有调用都来自同一个有限的静态展开。期望程序返回 42。

将 513 改为 512，并把求和预期改为 130816，可正常构建并返回 42。
自举构建中同一限制会阻止 `builtin.raw_read` 服务更多独立容器元素类型。
应区分有限的横向实例数量与递归调用链的持续增长，保留资源预算保护。
