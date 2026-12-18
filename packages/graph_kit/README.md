# graph_kit

`Graph<N, E>` 是追加式带权多重图，顶点与边分别按插入顺序编号，支持 `collections_ext.GraphView` 和 `DirectedGraphView`。默认有向，`.directed = false` 时普通边记录双向邻接，自环只记一次。`csr()` 独立保存两个方向的压缩邻接快照，不借用原图的权重。通过 `degree` 与 `neighbor` 零分配访问，`.reverse = true` 查询前驱，非法下标返回 `null`。

- `bfs`、`dfs`、`reverse_postorder` 和 `reachable` 仅遍历起点可达范围。迭代 DFS 避免深图耗尽调用栈。
- `scc` 返回按节点索引的强连通分量标签。`topological` 对所有弧排序并拒绝环。`coloring` 按编号贪心着色，将入边与出边都视为冲突，拒绝自环，不保证使用最少颜色。
- `dominators(entry)` 与 `post_dominators(exit)` 分别对可达与能到达指定出口的节点建树，多出口分析可先添加统一出口。`immediate` 对树根与树外节点返回 `null`，`dominates` 包括自身，`frontier` 给出支配边界。`natural_loop(entry, header, latch)` 返回指定回边的循环节点，非回边返回 `null`。

分配操作使用 `.A`、`.allocator` 传递身份。标准入口按 `DecideAllocErr` 交付，`try_*` 允许显式处理分配失败。

```flurry
var g = graph_kit.Graph<u32, i32>.new();
let a = g.add_node(1u32);
let b = g.add_node(2u32);
let edge = g.add_edge(a, b, 0i32)!;
let cfg = g.csr();
let order = cfg.reverse_postorder(a)!;
```

在仓库根目录运行 `luna test packages/graph_kit --sysroot library`。

## 权重借用

`GraphView.node_weight` 和 `edge_weight` 通过 `node_storage()` 和 `edge_storage()` 声明借用来源。
`Graph` 将它们分别映射到顶点向量和边向量的缓冲区。追加元素可能使旧指针失效。
需要在修改后读取权重时，应保留编号并重新查询。当前分配契约还包含 `kill(.heap)`，
Stage-0 对另外一个缓冲区的修改也可能保守地报告失效。

在仓库根目录执行以下命令。第一条验证泛型分派和越界查询，第二条应对两个过期指针各报告一次 `E7302`。

```sh
luna test packages/graph_kit --sysroot library
luna check packages/graph_kit/tests/stale --sysroot library
```

## 来源与致谢

- 强连通分量采用 **S. Rao Kosaraju**（1978）/ **Micha Sharir**（1981）两遍 DFS 算法；拓扑排序采用 **Arthur B. Kahn**（1962）算法；支配树与支配边界采用 **Keith D. Cooper, Timothy J. Harvey & Ken Kennedy** 迭代支配算法（*A Simple, Fast Dominance Algorithm*, 2001）。
- 完整致谢与协议说明见仓库根目录 [THIRD_PARTY_NOTICES.md](../../THIRD_PARTY_NOTICES.md)。
