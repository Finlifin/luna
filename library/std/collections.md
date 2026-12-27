# 拥有型容器 (`std.collections`)

已实现 `std.collections` 全系列拥有型容器与切片（定义于 [`collections/`](collections/mod.fl)）：

- **`Slice<T>`**（[`collections/slice.fl`](collections/slice.fl)）：借用连续切片视图，支持 `AsCell` 视图溯源、安全索引、子切片与迭代。
- **`Vec<T, .A, .allocator>` 与 `VecIter<T, .A, .allocator>`**（[`collections/vec.fl`](collections/vec.fl)）：基于运行时依赖 allocator 范式（`.A: Type = DefaultAllocator, quote .allocator: lift *A = DefaultAllocator.default`）与 `!DecideAllocErr(alloc)` / `try_*` 的几何扩容连续数组；支持 ZST 无堆分配、`Once`/`Drop`、`Clone`/`Eq`/`Debug`/`IntoIterator`/`Iterator` 与 `ByteWriter for Vec<u8>`。`push_within_capacity(value) -> ?T` 只写入空余槽位，成功返回 `null`，容量不足时原样返回 `value`。零尺寸元素的容量为 `usize.MAX`。
- **`VecDeque<T, .A, .allocator>` 与 `VecDequeIter<T, .A, .allocator>`**（[`collections/vec_deque.fl`](collections/vec_deque.fl)）：2 的幂环形双端队列，支持首尾推弹、线性化扩容、ZST、`Drop`、`Clone`/`Eq`/`Iterator`。
- **`BinaryHeap<T, .A, .allocator>`**（[`collections/binary_heap.fl`](collections/binary_heap.fl)）：二叉最大堆优先队列，支持 `push`/`pop`/`peek`/`into_sorted_vec` 与自定义 allocator。
- **`HashMap<K, V, .S, .A, .allocator>` 与 `HashSet<T, .S, .A, .allocator>`**（[`collections/hash_map.fl`](collections/hash_map.fl)、[`collections/hash_set.fl`](collections/hash_set.fl)、[`collections/swiss_group.fl`](collections/swiss_group.fl)）：SwissTable 开放寻址散列表与集合，配合 `std.hash.{RandomState, DefaultHasher}`，支持 `Once` 值、ZST、跨 allocator 集合运算与迭代器。
