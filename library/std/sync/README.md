# 同步 (`std.sync`)

已实现公开模块树（实现位于 [`sync/`](mod.fl)，经 `std.lib` 导出为 `std.sync`）：

- `std.sync.{Send, Sync}`：线程安全标记 trait，已为原语类型与 `std` 核心/集合/并发类型提供显式实现（`builtin.Continuation`、`TypedContinuation`、`MutexGuard`、`RwLock*Guard` 等显式不实现 `Send`/`Sync`）。
- `std.sync.atomics`（同时直接重导出至 `std.sync.*`；注：`atomic` 为词法关键字）：`AtomicOrdering`（含内存序合法性校验与 `0..4` LLVM 标签映射）、`CompareExchangeErr<T>`、`AtomicScalar`、`Atomic<T>`、`AtomicPtr<T>`、`fence`、`compiler_fence`，以及 `AtomicBool`/`AtomicI8`..`AtomicUsize` 别名。
- `std.sync` 锁与原语：`Arc`、`TryLockErr`、`Mutex`/`MutexGuard`、`RwLock`/`RwLockReadGuard`/`RwLockWriteGuard`（无投毒设计，直接返回守卫）、`Condvar`/`WaitTimeoutResult`、`OnceLock`/`OnceInitErr`、`LazyLock`、`Barrier`/`BarrierWaitResult`、`Semaphore`/`SemaphorePermit`。
- `std.sync.{mpsc, mpmc, oneshot, broadcast}`：全套采用运行时依赖 allocator 子句（`.A: Type = DefaultAllocator, requires A :- Allocator + Sync, quote .allocator: lift *A = DefaultAllocator.default`），并在 `Drop` 中清零残留仿射 `T` 载荷后归还共享控制块与环形缓冲。
- `std.sync.thread`：`ThreadId`、`Thread`、`ThreadBuilder`、`ThreadJoinHandle`、`ScopedJoinHandle`、`ThreadScope`、`spawn`、`scope`、`current`、`sleep`、`yield_now`、`park`、`park_timeout`、`available_parallelism`。

### 广播消息的有效期

`broadcast.Receiver<T>` 的 `try_recv`、`recv` 和 `recv_async` 要求 `T :- CloneValue`。
接收者在持锁时借用当前槽位并调用 `clone_value`。发送者覆盖该槽位后，已交付的消息仍须有效。
消息可以保留原有的外部依赖。普通 `Clone` 的 `clone_view` 允许结果借用槽位本身，无法单独提供这一保证。
`Copy` 类型已具备 `CloneValue`。其他类型可在能独立持有结果时实现这个协议。

## 挂接边界（待 `@llvm-effects` / `08-library` 合入后接通）

- `Atomic<T>` 与 `fence`/`compiler_fence` 的叶节点待接入 `@llvm-effects` Commit 2 的 `host-intrinsic.atomic_{load,store,swap,cmpxchg,cmpxchg_weak,fetch_add,fetch_sub,fetch_and,fetch_or,fetch_xor,fetch_max,fetch_min,fence,compiler_fence}`（`u8` tag `0..4`）。
- `Mutex`/`RwLock`/`Condvar`/`Barrier`/`Semaphore` 的竞争等待与锁守卫 `Drop` 中毒检测待接入 OS futex 与 `host-intrinsic.runtime_panic`（`{ T, ptr = 1 }`）展开状态。
- `OnceLock.get(*self) -> ?*T`、`get_or_init`/`get_or_try_init`、`LazyLock.{force, get}` 与 `ThreadPacket` 结果槽已接入 `builtin.mem.MaybeUninit<T>`，`AtomicPtr<T>` 已接入 `builtin.mem.TypeMarker<T>`；`OnceLock`/`LazyLock` 并在 `Drop` 中按状态安全析构。
- `std.sync.thread` 的 `spawn`/`sleep`/`yield_now`/`park`/`available_parallelism` 待接入 OS 线程与时间平台 intrinsic。
- `std.sync.stm` 依 `OQ-08-05` 明确延后，不提供。
