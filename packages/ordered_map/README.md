# ordered_map

`OrderedMap<K, V>` 和 `OrderedSet<K>` 用哈希表索引连续行。键要求 `Copy + Eq + Hash`，值可拥有资源。替换保留原位置，删除后保持剩余顺序并将后续索引前移，重新插入排到末尾。`index_of` 平均 O(1)，`key_at`、`value_at`、集合 `at` 均 O(1)，删除 O(n)。`get_ref` 与 `value_at` 借用行缓冲区，结构修改前须结束使用。

`try_insert` 显式返回 `AllocErr`，`insert` 使用 `DecideAllocErr`。自定义分配器通过 `.A` 与 `.allocator` 传入，失败保留原有映射。

```flurry
var names = ordered_map.OrderedMap<usize, usize>.new();
let previous = names.insert(42usize, 3usize);
let first = names.key_at(0usize);
```

在仓库根目录运行 `./target/boot-luna test packages/ordered_map --sysroot library`。
