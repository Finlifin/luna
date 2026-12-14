# persistent_collections

`PersistentVector<T>`、`PersistentMap<K, V>`、`PersistentSet<K>` 的修改操作返回独立版本。每个版本拥有自己的页目录，页由单线程 `std.mem.Rc` 共享，每页最多 32 个元素。修改时复制目录与受影响的页，其他页保持相同物理身份。最后一个版本释放后页随之释放。可通过 `shares_page` 或 `shares_key` 检查共享关系。

向量支持 O(1) 读取和 `push`、`pop`、`set`。映射和集合对页尾键二分查找，页内有序，插入时按需分裂，删除空页。更新耗时与页数成正比。无对应键或下标时 `remove` 和 `set` 返回 `null`。元素要求 `Copy`，有序键还须实现 `Ord`。公开接口按值读取，避免调用者通过可写指针修改共享页。

所有版本继承 `.A` 与 `.allocator` 的运行时身份。公开操作提供 `try_*` 与 `DecideAllocErr` 两类入口，分配失败保留旧版本。

```flurry
var a = persistent_collections.PersistentVector<usize>.new();
for i in 0usize..64usize { a = a.push(i); }
let b = a.set(1usize, 99usize).unwrap();
let shared = a.shares_page(b.ref, 1usize);
```

在仓库根目录运行 `luna test packages/persistent_collections --sysroot library`。

## 来源与致谢

- 路径复制与结构共享持久化容器模型源自 **Chris Okasaki**（*Purely Functional Data Structures*, 1998）与 **Rich Hickey**（Clojure 持久化树/向量设计）。
- 完整致谢与协议说明见仓库根目录 [THIRD_PARTY_NOTICES.md](../../THIRD_PARTY_NOTICES.md)。
