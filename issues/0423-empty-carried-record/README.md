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
