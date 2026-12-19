# 无外部依赖的记录无法证明携带视图分离

在 Stage‑0（SHA256 前缀 `592c07fe84a0`）执行

```sh
./target/release/luna check issues/0423-empty-carried-record/repro.fl --sysroot library --no-cache -j 3
```

`Item` 只有一个 `u32` 字段，没有携带任何外部存储依赖。
`value'reach` 是空视图，与任意缓冲区分离。预期通过，实际在
`accept(p, value)` 报 E7307。参见[内存效果](../../docs/resource-management/memory-effects.md)。

[待迁移的 Vec 契约](vec-contract.patch) 同时暴露了四处 E7307，
涉及 `snapshot_test` 的插入排序以及编译器的表达式交付与代码生成输入。
修复空视图后需要分别核对复合值的来源。不得将未知来源当作空视图。

[待迁移的 VecDeque 队尾契约](deque-contract.patch) 在全仓检查中同样
暴露了 E7307。检查入口为
`./target/release/luna check compiler-neo/fcu --sysroot library --no-cache`。
`Scheduler.push` 的 `ReadyRoot` 包含拥有的观察记录向量和无捕获函数。
在互斥锁保护的队列上调用 `push_back` 时，Stage‑0 无法证明该值与
队列缓冲区分离。即使给外层入口增加分离前提，经过锁和字段投影后
仍需证明来源。修复简单记录后，应当分别复核这一复合场景及其调用方。

无捕获回调也能单独复现。以下两个测试只改变闭包是否捕获参数。

```sh
./target/release/luna check issues/0423-empty-carried-record/closure.fl --sysroot library --no-cache
./target/release/luna check issues/0423-empty-carried-record/alias.fl --sysroot library --no-cache
```

第一例应通过，第二例应拒绝 `p` 与闭包所携 `p` 重叠。Stage‑0 两例
均报 E7307，其中第一例为来源未知。Stage‑1 在 `--no-sysroot` 下
可以区分两例。[STM 调用](stm.fl) 展示这一区别对实际接口的影响。
事务的读日志可在加载值时扩容，随后才调用回调。两种 `modify`
入口都需要保证回调不借用该日志。两次更新后预期进程返回 42。

[SecondaryTable 插入契约](secondary-contract.patch) 要求待插入值与旧槽位缓冲区分离。
在仓库根目录应用补丁后，Stage‑0 的 `test packages/index_vec --sysroot library`
通过，但 `build compiler-neo/luna --sysroot library` 在
`compiler-neo/pool/src/layout.fl` 的 `self.defs.try_insert(..., def)`
报告 E7307。这里的 `Definition` 只有枚举、可选的编码信息与索引范围，
不携带缓冲区依赖。修复后应同时核对上述两个入口和 `alias.fl` 拒绝例。

此补丁与上面的两个容器补丁独立。验证 Stage‑1 时可在隔离副本根目录用
`patch -p1 < issues/0423-empty-carried-record/secondary-contract.patch` 应用，
再执行 Stage‑1 的 `test packages/index_vec --sysroot library`。分离前提只
约束调用入口，转发函数的内存效果仍须单独验证。
