# 0391 · 条件变量交还锁后扩容独立字段

Stage-0 `91b75a1ff`，Linux x86-64。冷缓存、热缓存和禁用缓存均报 E7302，
指向 `self.items.push(1u32)` 和凭证析构。把凭证初始化式换为
`self.lock.lock()` 后三种模式均通过。

条件变量返回的新凭证只依赖锁，独立向量的扩容不影响锁的位置，应通过。
等待前取得的旧视图仍应失效。实际场景见 `compiler-neo/fcu/src/wait_graph.fl`。

```sh
cache=$(mktemp -d)
for run in 1 2; do
    timeout 60 ./target/release/luna check issues/0391-condvar-sibling/repro.fl --sysroot library --cache-dir "$cache" -j 1
done
timeout 60 ./target/release/luna check issues/0391-condvar-sibling/repro.fl --sysroot library --no-cache -j 1
```
