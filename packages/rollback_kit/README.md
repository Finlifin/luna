# rollback_kit

`UndoLog<T>` 的 `checkpoint` 开启一层事务。内层 `commit` 将修改并入外层，最外层提交释放历史。无检查点时 `record` 立即丢弃逆操作，`rollback` 和 `commit` 返回 `CheckpointErr.NoCheckpoint`。回滚按逆序交付逆操作，回调不得重入同一日志。

`RollbackVec<T>` 记录追加与覆盖，`RollbackMap<K, V>` 在事务中保留已删除的槽，回滚无需分配。映射键要求 `Copy + Eq + Hash`，复制读取要求值为 `Copy`。`ScopedTable` 以进入和退出作用域封装同一机制，遮蔽名称在退出时恢复。日志和容器随所有者释放，不会自动运行外部回调。

`.A` 和 `.allocator` 标识运行时分配器。分配操作提供可恢复的 `try_*` 与按 `DecideAllocErr` 交付的常规入口。

```flurry
var env = rollback_kit.ScopedTable<u32, u32>.new();
env.bind_name(3u32, 9u32);
env.enter();
env.bind_name(3u32, 4u32);
env.leave()!;
```

在仓库根目录运行 `luna test packages/rollback_kit --sysroot library`。
