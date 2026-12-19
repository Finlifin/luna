# 无捕获闭包的 carried_view 未识别为空

在 `6b890317d` 使用 Stage‑0（SHA256 前缀 `1e8cf1e43067`）运行

```sh
./target/release/luna check issues/0416-empty-closure-view/repro.fl --sysroot library --no-cache -j 3
```

期望检查通过，程序返回 42。按 `docs/resource-management/memory-effects.md`
的值依赖语义，闭包不捕获任何存储，无外部依赖，故与局部变量分离。
实际得到 E7307（view provenance is unknown and may alias）。

对照组在调用前加 `let ptr = x.ref;` 并改用 `v + ptr.*`，会按预期
报告 E7307（alias the same local）。判定空集需要保留对有捕获闭包的检查。
