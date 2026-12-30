# parallel_kit

`ThreadPool<T>` 复用 POSIX 线程执行 `Task + Send`。每个线程从自己的区间尾部领取任务，空闲时从其他线程的区间头部窃取。调度在互斥锁内完成，执行与析构在锁外完成。`TaskGroup` 持有一批任务，`run` 同步等待整批完成，`parallel_for` 由提交线程依次构造任务，工作线程并行运行 `Task.run`。

`Control.cancel` 停止领取新任务，已运行的任务继续完成。预先取消可调用 `TaskGroup.cancel`。`GroupStats` 返回已完成、已跳过和窃取数量。调用 `close` 唤醒并回收工作线程，析构时自动关闭。非 POSIX 平台返回 `PoolErr.Unsupported`。任务阻塞会影响等待时间，不支持强制终止正在运行的任务。

分配参数为 `.A` 和 `.allocator`，池要求分配器满足 `Allocator + Send + Sync`，使用 `try_*` 显式处理分配错误。下面假定 `Job` 实现了 `Task` 与 `Send`。

```flurry
var pool = parallel_kit.ThreadPool<Job>.new(4usize)!;
let stats = pool.parallel_for(0usize, 1024usize, |i| Job { index: i })!;
pool.close()!;
```

在仓库根目录运行 `luna test packages/parallel_kit --sysroot library`。

## 按预计耗时调度

已知每个任务的相对工作量时，可用 `pool.run_lpt(group, weights.as_slice())`。按任务加入顺序给出一组 `u32` 权重，长度不一致返回 `PoolErr.InvalidRange`。提交线程以 O(n log n) 时间和 O(n) 临时索引空间按权重从大到小排序，同权保留提交顺序。工作线程领取当前最重的全局任务，顺带预取最多八项到本地区间。随后优先取本地尾部，全局发完才从其他区间头部窃取。因此多个线程的实际执行和完成顺序不固定。

`group.run_lpt_inline(weights.as_slice())` 直接在提交线程以编号 0 按排序结果依次调用任务，顺序与单线程池相同。两种调用都消耗任务组，沿用取消语义。`try_run_lpt` 用池的分配器分配索引，`try_run_lpt_inline` 用组的分配器。分配失败时返回 `AllocErr`，尚未启动任务。

## 所有权与分配

池拥有调度器和线程句柄。工作线程只在一次同步提交期间访问借出的任务槽，领取时把槽置空。所有已领取任务完成后，提交线程在锁内清空调度器持有的视图，再在锁外析构未领取的任务。`run` 可接收使用独立分配器的组，例如由提交线程上的 `FixedBufferAllocator` 承载。启动中途出错也会等待此前创建的线程退出。

## 当前编译器限制

当前原生编译器在反复调用按值捕获 `Arc` 的闭包时可能提前清理捕获值。同步任务工厂可捕获提交者持有的 `Arc` 的指针，明确为每个任务克隆一份所有权。该指针的生命周期覆盖工厂的全部同步调用，工作线程只接收拥有独立引用的任务。`src/tests.fl` 的 `run_range` 和 `tracked_pool` 展示了这种用法，并检查结束后强引用数回到 1。

## 复用任务组

连续提交多批任务时，可以用 `pool.run_batch(group.ref)` 或 `pool.try_run_batch_lpt(group.ref, weights.as_slice())` 同步借用任务组。提交期间，调用方须保证任务引用的输入和结果槽有效，工作线程按任务约定独占写入各自的槽。返回时所有已领取的任务均已结束，提交线程销毁未领取的任务，清除取消标记并保留任务组的分配容量。池已关闭或忙碌时也会清空这一批任务。

带权提交先检查权重数量并分配排序索引。这个准备阶段发生 `InvalidRange` 或分配错误时，任务组保持原样，可以修正后重试。
