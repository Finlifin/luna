# dataflow

`Solution<T>` 保存节点前后的数据流事实，`T` 需实现 `Copy + Eq`。初始化时传入节点数与格底，分配经 `.A`、`.allocator` 和 `DecideAllocErr` 交付，`try_new` 始终显式返回分配错误。与 `graph_kit.Csr` 的分配器彼此独立。

`solve` 每轮从头初始化。先将每个节点的 `seed(v)` 与所有前驱的出口事实用 `join` 合并，再调用 `transfer(v, fact)`；反向分析交换输入输出和边的方向。有限高度格、单调转移和幂等的合并可保证收敛。返回实际求值步数。用 `.max_steps` 限制非收敛输入，超限返回 `FlowErr.IterationLimit`，失败后查询不暴露半成品，可直接重试。

`Worklist` 是固定容量去重 FIFO，出队后可重新调度。下面的可达性示例假定已有 `cfg` 与入口编号 `entry`。原生测试另含反向变量活跃性分析。

```flurry
var solution = dataflow.Solution<bool>.new(cfg.len(), false);
let steps = solution.solve(cfg.ref, dataflow.Direction.forward,
    |v| v == entry, |a, b| a or b, |v, fact| fact)!;
```

在仓库根目录运行 `luna test packages/dataflow --sysroot library`。

## 来源与致谢

- 迭代单调数据流格框架基于 **Gary A. Kildall**（*A Unified Approach to Global Program Optimization*, POPL 1973）与 **John B. Kam & Jeffrey D. Ullman**（1977）的经典工作列表不动点算法。
- 完整致谢与协议说明见仓库根目录 [THIRD_PARTY_NOTICES.md](../../THIRD_PARTY_NOTICES.md)。
