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

## 中块复用

普通对齐下，超过 32 KiB 且不超过 512 KiB 的请求使用一个段内连续的 1–8 个 64 KiB 切片。每个 2 MiB 段可分配 31 个切片。段池优先从最多两个保留物理页的段满足中块请求。空闲切片仍可用于小块页或相邻原地扩容，段整体解除映射前会从优先列表移除。复用页交给 `allocate_zeroed` 时显式清零。

在仓库根目录运行 `python3 -B tests/allocator/check.py`，以 stage 0 和本地 sysroot 验证大小边界、清零、缩放和段回收。Linux x86-64 上另通过 procfs 检查突发释放后的 RSS 和重复写入时的轻微缺页。
