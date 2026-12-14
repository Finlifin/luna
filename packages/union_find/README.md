# union_find

三种并查集均在 `new(n)` 时建立 `0..n` 的单元素集合。越界返回 `UnionErr.UnknownElement`，`merge` 仅在合并了两个分量时返回 `true`。所有分配操作支持 `.A`、`.allocator` 和 `DecideAllocErr`，也提供始终可恢复的 `try_*`。

- `UnionFind` 按大小合并并使用路径折半，支持 `size`、`components` 与 `connected`。
- `WeightedUnionFind` 维护加法势差。约束 `merge(a, b, d)` 表示 `p(b) - p(a) = d`，输入为 i64，内部累积和查询使用 i128。已连通的矛盾约束返回 `UnionErr.Contradiction`，不改变解。未连通时 `difference` 返回 `null`。
- `RollbackUnionFind` 只按大小合并，查询 O(log n)。嵌套 `checkpoint`、`commit`、`rollback` 复用 `rollback_kit.UndoLog`。每次成功合并只记录一条逆操作，回滚无分配，拒绝无配对的提交或回滚。

```flurry
var sets = union_find.WeightedUnionFind.new(3usize);
let added = sets.merge(0usize, 1usize, -5i64)!;
let delta = sets.difference(1usize, 0usize)!;
```

在仓库根目录运行 `luna test packages/union_find --sysroot library`。

## 来源与致谢

- 按大小合并与路径折半并查集源自 **Bernard A. Galler & Michael J. Fischer**（1964）与 **Robert Endre Tarjan & Jan van Leeuwen**（*Worst-Case Analysis of Set Union Algorithms*, JACM 1984）。
- 完整致谢与协议说明见仓库根目录 [THIRD_PARTY_NOTICES.md](../../THIRD_PARTY_NOTICES.md)。
