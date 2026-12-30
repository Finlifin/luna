# 内存管理与堆分配

`std.mem` 在 `Layout` 之上提供底层未类型化块元数据、分配器协议及单所有权堆盒：

- `Layout`：`Layout.new(size, alignment)`、`Layout.of<T>()`、`Layout.array<T>(count)`、`repeat`、`pad_to_align`、`append`，以及面向 `usize` 地址空间的 `byte_size_usize` / `byte_alignment_usize`。
- `AllocErr` / `ReallocErr`：描述布局无效与内存耗尽错误。
- `RawBlock`：携带已检查对齐的非空或悬空地址与 `Layout`，不包含隐式释放责任。
- `Allocator` 与 `SystemAllocator`：`allocate`、`allocate_zeroed`、`deallocate`、`reallocate`；零大小布局返回对齐的悬空块且不触发系统分配；`SystemAllocator.default`（类型 `*SystemAllocator`，指向私有静态只读实例）作为唯一公开默认句柄，`pub typealias DefaultAllocator = SystemAllocator;`；并提供 `Id`、`is_default_allocator`、`DecideAllocErr`、`deliver_alloc` 支撑默认分配器零分配错误范式。
- `PageAllocator` 通过 `map_pages` 或 `map_aligned_region` 取得页对齐区域。`unmap_pages` 接收返回的地址和原长度。在 Windows 和内核页大小无法静态确定的 Unix 目标上，分配器在有效区域前保存原始映射基址和长度，按整块释放。WASI 与独立 Wasm 使用各自的对齐堆分配，独立 Wasm 的后端仍不回收内存。
- `MimAllocator` 的小块来自按 2 MiB 对齐的段。大块缓存仅在允许按已知页粒度独立释放的 Unix 目标上拆分、合并或原地伸缩，其他目标只复用大小一致且满足对齐要求的完整块。缓存限额包含为对齐保留的映射空间。
- `FixedBufferAllocator`：基于调用方传入 `RawBlock` 的非拥有式 bump 分配器，追踪活跃非零分配数量与尾块原地扩展／回收，并在容量耗尽时返回 `AllocErr.OutOfMemory`。
- `ArenaAllocator<.Backing: Type = DefaultAllocator, quote .backing: lift *Backing = DefaultAllocator.default>`：基于侵入式链表块的组合式区域分配器，从运行时依赖的 `.backing` 分配器申请块，并在 `reset()` 或 `Drop` 时将全部块归还给 `.backing`。
- `Box<T, .A: Type = DefaultAllocator, quote .allocator: lift *A = DefaultAllocator.default>`：采用运行时依赖类型的单所有权（`Once`）堆分配包装，在 `Drop` 时通过环境参数交付的 `allocator` 释放块而不在容器本体存储分配器指针（零存储开销），并提供 `new`、`into_inner`、`replace`、`set`、`get`、`address`、`layout`。

## 在签名中传递分配器

声明容器或创建对象的函数时用 `where use std.mem.alloc_params`。模板引入可选的
`.A`、约束 `requires A :- std.mem.Allocator` 和运行时依赖的 `quote .allocator`。
省略两项时使用 `std.mem.DefaultAllocator.default`。只传句柄时可以从句柄推断
类型。分配错误行写成 `!std.mem.DecideAllocErr(allocator)`，是否消去 `AllocErr`
取决于句柄身份。

对已有容器实现方法或 `Drop` 时用 `where use std.mem.alloc_binding`。它绑定
必需的 `A` 和 `alloc`，沿用容器的实际身份。把它们传给其他容器时写
`.A = A, .allocator = alloc`。需要另一组名称时可以同时重命名两个参数。
例如 [ArenaAllocator](arena.fl) 的声明使用
`use mem.allocator.alloc_params as { A = Backing, allocator = backing }`，
对应实现使用 `use mem.allocator.alloc_binding as { A = Backing, alloc = backing }`。

## 中块复用

普通对齐下，超过 32 KiB 且不超过 512 KiB 的请求使用一个段内连续的 1–8 个 64 KiB 切片。每个 2 MiB 段可分配 31 个切片。段池优先从保留物理页的段满足中块请求。空闲切片仍可用于小块页或相邻原地扩容，段整体解除映射前会从优先列表移除。复用页交给 `allocate_zeroed` 时显式清零。

段池起初为中块保留两个段的预算。在 32 次请求中，预算已用完且连续空间不足的情况达到四次时，预算增加一段，上限为五段，最多覆盖 155 个数据切片（约 9.69 MiB）。整段空闲映射仍只缓存四个。Linux x86-64 上由中块申请触发检查，间隔至少 64 ms。约 500 ms 未被复用的段会退出优先列表并回收空闲页。持续未命中时可提前替换已冷却的段。静止进程不启用后台线程。

- `std.mem.MimAllocator.medium_stats()` 返回全局共享堆的 `MediumStats` 快照。`warm_segments` 是优先段数，`segment_limit` 是当前预算。二者均不等于常驻内存。
- 对同一段时间内的两次快照取差值，`warm_hits / requests` 给出中块申请命中优先段的比例。`segment_visits / requests` 统计每次中块申请平均访问的链表节点数，包含在部分空闲列表里跳过的优先段。`cold_releases` 统计未保留的中块释放次数，包含缩容尾块。命中优先段不保证所有页都已驻留。
- `pool_locks` 统计段池加锁次数，包括小块取还页、原地扩容和回收，读取快照本身除外。`contended_locks` 统计首次尝试失败的次数。Linux x86-64 上的 `wait_ticks` 用 TSC 估算首次失败至成功加锁的累计等待，其他目标返回零。这些计数器按 `u64` 回绕。
- 进程收到内存压力通知或即将长时间休眠时可调用 `std.mem.MimAllocator.trim()`，尽力回收优先段的空闲页、整段空闲映射和大块缓存。此操作不影响活跃块，也不要求调用者停止其他线程。并发分配可以重新填充缓存。Linux x86-64 之外的目标仍依照各自平台的整段释放能力。
- 申请新段、申请大块或对大块重新映射时遇到 `OutOfMemory`，分配器主动回收一次并重试一次。失败时保留旧块所有权，继续按原有分配器错误契约交付。

在仓库根目录运行 `python3 -B tests/allocator/check.py`，以 stage 0 和本地 sysroot 验证大小边界、清零、缩放和段回收。Linux x86-64 上另验证跨线程释放与并发回收，通过 procfs 检查突发释放后的 RSS 和重复写入时的轻微缺页，并只对独立测试子进程设置地址空间上限来验证内存不足和恢复。
