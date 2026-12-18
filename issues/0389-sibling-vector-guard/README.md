# 0389 · 扩容独立向量误伤另一向量元素的持锁凭证

Linux x86-64，Stage-0 `12c82165c`，发布二进制 SHA-256 为
`afc2efd067b64da3d83709e5e8fa607ae5c2911578ef20eed8569d8c5f1b70ca`。

```sh
for file in issues/0389-sibling-vector-guard/*.fl; do
    cache=$(mktemp -d)
    for run in 1 2; do
        timeout 50 ./target/release/luna check "$file" --sysroot library --cache-dir "$cache" -j 1
    done
    timeout 50 ./target/release/luna check "$file" --sysroot library --no-cache -j 1
done
```

两个文件只在持锁期间扩容的目标上有区别。冷、热和禁用缓存均报 E7302，
指出第 13 行可能使持锁凭证的析构访问失效。

- `repro.fl` 应通过。锁在 `gates` 的缓冲区内，`items.push` 只能重分配
  `items` 自己的缓冲区。去掉持锁语句后当前检查通过。
- `same.fl` 应继续拒绝。向 `gates` 追加元素可能移动凭证依赖的锁。

与 [0386](../0386-projected-kill-through-call/repro.fl) 的内联互斥锁不同，
这里要保留向量元素所属缓冲区的字段路径。对应的实际场景是
`compiler-neo/pool/src/pool.fl` 中的 `install_lane` 持有分片锁并扩充挂载目录。
