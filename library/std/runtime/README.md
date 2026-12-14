# 程序效应 runtime (`std.runtime`)

已实现公开模块树（实现位于 [`runtime/`](mod.fl)，经 `std.lib` 导出为 `std.runtime`）：

- `TypedContinuation<Y, B>`：基于 `builtin.Continuation` 的仿射 `Once` 类型化包装（禁止 `Copy`/`Clone`/`Send`/`Sync`）。
- 栈池协议（`OQ-08-03` 地址稳定池化栈）：`StackPoolErr`、`StackSlot`（`Once`）、`StackPool` trait、`BoundedStackPool<slot_bytes, .A, .allocator>`（连续大页 Slab 分级固定槽池，已通过 Zero-TLS `.use(pool)` 验证 100 万并发协程 VMA `< 128`）与 `GuardedStackPool<.A, .allocator>`。
- 结构化 `async effect` 内核：`TaskId`、`CancelErr`、`TaskErr`、`RuntimeErr`、`FutureState`、`TaskContext`、`CancelToken`、`Future`、`JoinHandle`、`AsyncCore`、`TaskScope`、`Select2`，以及 `scoped`/`yield_now`/`sleep`/`join_pair`/`select_pair`/`race_pair`/`timeout`。
- 严守 `OQ-08-06` Tier 1 边界：不提供 `State`/`Reader`/`Writer`/`Yield`/`NonDet` 等通用效应套件，不内置具体 `epoll`/`io_uring` 事件循环。

## 挂接与演进状态

- Zero-TLS 效应与续体 ABI、OSDCU 跨栈冷态展开、`.use(pool)` 栈池值拷贝保活及 `bounded_stack_bytes_for` / `verify_bounded_stack_bytes` / `require_bounded_stack_bytes` 编译期栈界校验均已端到端接通（见 `docs/proposal/0004-zero-tls-effect-abi-and-osdc-unwinding.md`）。
- `GuardedStackPool` 正在按 Proposal 0005 升级为 OS `mmap` + `mprotect` guard page + `MADV_DONTNEED` 物理页返还实现。
- 协作式 `async effect` 控制链（栈驻 32B `WaitNode`、`SelectGroup`、分片代际 `TaskArena` 等）正在按 `docs/proposal/0005-cooperative-async-control-chain-and-1m-concurrency.md` 演进。
