# 0393 · 锁内替换向量时外层锁凭证误报 E7302

Linux x86-64，Stage-0 `4915530de`。冷缓存、热缓存与禁用缓存均在
`replace` 退出时报告 E7302，失效点指向 `guard.as_ptr().* = value`。

```sh
cache=$(mktemp -d)
f=issues/0393-nested-vector-replacement/repro.fl
./target/release/luna check "$f" --sysroot library --cache-dir "$cache"
./target/release/luna check "$f" --sysroot library --cache-dir "$cache"
./target/release/luna check "$f" --sysroot library --no-cache
```

预期三次均通过。按[内存视图的基底与世代](../../docs/resource-management/memory-views.md)，
替换锁内向量释放的是旧向量的缓冲区，外层向量中的锁仍在原位。
[0390](../0390-nested-buffer-guard/repro.fl) 的内层扩容现已通过，
这里的区别是通过写指针整体替换带析构的值。
旧内层切片和[外层扩容后的凭证](../0389-sibling-vector-guard/same.fl) 仍应失效。
