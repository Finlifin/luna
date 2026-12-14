# incremental

`Database<K, V>` 按 `Copy + Hash + Eq` 键缓存 `Copy` 值。每次 `request` 命中直接返回，未命中返回 `null` 并压入待计算的键。嵌套请求在命中或成功 `finish` 时自动记录双向依赖，重复读取只记一次。未命中须用 `finish` 发布结果，或 `cancel` 放弃当前层。已完成的子查询仍可复用。

`QueryErr.Cycle` 保留已有栈，`cycle_len` 和 `cycle_key` 给出闭合的循环路径，直至下一次请求、发布或取消。调用者可为当前层计算替代结果，也可 `cancel_all` 后重试。非空栈调用 `invalidate` 返回 `Busy`；空栈时沿反向边逐层失效并移除旧依赖，返回实际失效数量。已知键的稠密位置保留至数据库释放。

分配器通过 `.A` 与 `.allocator` 传入。使用 `try_*` 或默认按 `DecideAllocErr` 交付的常规入口。分配失败不发布半条边，未完成的活动请求仍可取消。

```flurry
var db = incremental.Database<usize, usize>.new();
if (db.request(1usize)!) matches null {
    let input = db.request(2usize)!;
    if input.is_none() { db.finish(7usize)!; }
    db.finish(input.unwrap_or(7usize) + 1usize)!;
}
let removed = db.invalidate(2usize)!;
```

在仓库根目录运行 `luna test packages/incremental --sysroot library`。

## 来源与致谢

- 动态依赖追踪、结果记忆化、增量失效与环恢复模型受 **Salsa**（Niko Matsakis 及贡献者，上游协议 `MIT OR Apache-2.0`）与 `rustc` 查询系统启发，本包为独立 Flurry 实现。
- 完整致谢与协议说明见仓库根目录 [THIRD_PARTY_NOTICES.md](../../THIRD_PARTY_NOTICES.md)。
