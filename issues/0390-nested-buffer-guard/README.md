# 0390 · 持有外层向量元素锁时扩容受保护的内层向量

Stage-0 `91b75a1ff`，Linux x86-64。冷缓存、热缓存和禁用缓存均报 E7302，
指向 `guard.as_ptr().push(value)` 和凭证析构。改用
`self.lanes.get_ref(i).unwrap()` 取得锁也会复现。

内层向量的缓冲区可以重分配，存放锁的外层向量保持不动，应通过。
仍须拒绝 [0389 的同缓冲区反例](../0389-sibling-vector-guard/same.fl)。
实际场景见 `compiler-neo/fcu/src/ready.fl` 的调度队列。

```sh
cache=$(mktemp -d)
for run in 1 2; do
    timeout 60 ./target/release/luna check issues/0390-nested-buffer-guard/repro.fl --sysroot library --cache-dir "$cache" -j 1
done
timeout 60 ./target/release/luna check issues/0390-nested-buffer-guard/repro.fl --sysroot library --no-cache -j 1
```
