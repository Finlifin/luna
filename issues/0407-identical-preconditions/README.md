# Trait 与实现使用相同的 spec 谓词仍被判加强前提

在 Stage‑0 二进制 `a4399b911fae4f28f90269ba1126ce097505108be7065099f02f7fdeacfaa457`
复现。谓词仅接受一个布尔参数。

```sh
./target/release/luna check issues/0407-identical-preconditions/repro.fl --sysroot library --no-cache -j 2
```

按 [契约保持](../../docs/functions/higher-order-functions.md#契约保持)，
两处 `requires permitted(f)` 引用同一声明并观察同一位置的参数，实现没有加强前提。
预期检查通过，实际在实现的 `apply` 报 E2202，退出 1。

| trait 前提 | impl 前提 | 预期退出码 | 实际退出码 |
| --- | --- | --- | --- |
| 有 | 有 | 0 | 1 |
| 有 | 无 | 0 | 0 |
| 无 | 有 | 1 | 1 |
| 无 | 无 | 0 | 0 |

对照时删除相应方法的整个 `where` 子句，保留 trait 方法的分号。
