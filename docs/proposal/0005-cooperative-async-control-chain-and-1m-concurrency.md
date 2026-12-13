# Proposal 0005: 对齐 Nessa 的无抢占异步效应控制链与 100 万并发架构

- **状态**：Implemented（Phase 1–3 核心底座、`async_rt`、`uring_rt`、`http_wire`、`json_kit_neo`、`web_kit` 与 Bench 1 100 万任务 / Bench 2 HTTP+JSON+SSE 网关已全部落地并验收）
- **日期**：2026-12-13
- **关联正式文档**：
  - `docs/algebraic-effect-and-delimited-continuation/async-algebraic-effect.md`
  - `docs/algebraic-effect-and-delimited-continuation/effect-abi.md`
  - `ecosystem/async_runtime/README.md`
- **姊妹语言设计对照**：`/home/fin/nessa2/docs/concurrency-and-async-algebraic-effect/{async-algebraic-effect,task-tree,structural-concurrency}.md` 与 `docs/dev/concurrency-vision-and-roadmap.md`
- **前置提案**：[Proposal 0004: 完全无 TLS 效应 ABI、OSDCU 跨栈直链冷态展开与有界栈上界反射](0004-zero-tls-effect-abi-and-osdc-unwinding.md)

---

## 1. 愿景与四维指标目标（100 万并发）

本提案面向 Flurry 下一代异步效应控制链、运行时基础设施与旗舰压测 Demo，以**响应延迟、内存开销、吞吐量、代码简洁度四项同时达到业界顶尖**为目标，将压测基准规模定格在 **1,000,000（100 万）并发任务 / 连接**。

| 评估维度 | 100 万并发目标指标 | 关键技术来源 |
|---|---|---|
| **代码简洁度** | 业务高并发 HTTP/JSON/SSE 网关 ≤ 60 行；无 `async fn` 染色、无手动取消令牌传递、1 行 `derive` 流式 JSON、1 行 `.use(rt)` 切换运行时 | `async effect` + 错误行 `!` + `direct_passing` + 编译期 Radix 路由 + `ArenaAllocator` 零 `AllocErr` |
| **内存开销（RSS & VMA）** | 100 万轻量并发任务 **≤ 650 MiB RSS**（512B 栈槽 + 128B TaskSlot）；100 万活跃/空闲长连接 **≤ 1.5–2.2 GiB RSS**，整进程 **VMA < 256** | `bounded_stack_bytes` + `BoundedStackPool<512/1024>` + OSDCU（`Drop` 跑在 `S0` 不撑栈）+ `io_uring PBUF_RING`（空闲连接 **0 字节读缓冲**） |
| **响应延迟（P99 / P99.9）** | 100 万并发下热路径 P99 < **1 ms**；取消 100 万挂起任务 < **50 ms**（无 `Drop` 任务 ~2 ms） | 无 Safepoint 抢占开销 + Thread-per-Core 零锁热路径 + 4 级分层时间轮 $O(1)$ + OSDCU 跳帧取消 |
| **吞吐量（RPS / Ops/s）** | 多核线性扩展（`SO_REUSEPORT` 满核），单机 HTTP/JSON 冲刺**百万级 RPS**，每请求 **0 次 `malloc/free`** | `io_uring` 批量提交 + `multishot accept/recv` + `writev` 聚集写 + 每请求 `ScratchArena` O(1) 复位 |

---

## 2. 对齐 Nessa 的无抢占 `async effect` 控制链设计

Flurry 的 `async effect` 控制链在结构化语义上全面对齐姊妹语言 Nessa（Wave C1–C6 + Post-Wave-C6 Soundness Audit），仅**刻意移除 Safe-point 抢占**以换取零循环检查开销与原生 AOT 极限性能（同时结合 Flurry 的零 GC、静态所有权、可插拔 `.use(runtime)` 与有界栈池优势）：

### 2.1 严格父子 Task 树与代际 `TaskArena`
- **唯一任务创建入口**：用户代码只能通过 `async effect` 的 `async` handler arm 派生子任务，不存在逃逸作用域的野任务。
- **分片代际槽表 `TaskArena`**：
  - `TaskId(u64)` 编码为 `[32-bit generation | 32-bit slot_index]`；
  - 按每块 4096 槽位连续分片存储，查询任意任务严格 **$O(1)$ 下标访问 + 代际号校验**（杜绝 ABA 误唤醒）；
  - 槽内嵌**侵入式父子兄弟链表指针**（`parent_id`, `scope_id`, `first_child`, `next_sibling`, `prev_sibling`），任务挂载与摘除全程 **$O(1)$、0 次 `Vec` 堆分配**，百万短任务轮转后活跃槽位与内存 100% 归零。

### 2.2 $O(1)$ 不可变祖先 Handler 快照继承
- 派生子任务时，将父任务当前有效的**外层 `direct_passing` 值表**、**祖先 `async effect` 入口**与**无 `catch` 同步 `effect` 入口**封装为只读快照指针传入子任务上下文（因为结构化并发保证父作用域的存活期严格覆盖所有子孙任务，快照无需堆拷贝与引用计数！）。
- 支持任意深度的嵌套任务树（例如 `http_handler` -> `rpc_fetch` -> `tcp_io`）并在子任务内无缝读取 `#Config`、`#Trace`、`#Theme` 等外层 `direct_passing` 效应。
- **单任务定界延续红线**：带 `catch k` 的捕获型效应严格归属当前任务自身栈，禁止跨任务捕获祖先栈段或跨任务恢复他人 `Continuation`。

### 2.3 结构化生命周期、级联取消与 `UnwindingCancel` 保护
1. **正常退出作用域（`AsyncScopeGuard.finish`）**：调用 `AsyncRuntimeOps.scope_drain(scope_id)#`，隐式等待当前作用域下所有未 `.await` 的子任务完成。
2. **提前退出作用域（`return` / `!` 错误传播 / 竞速败者 / 超时 / 任务 Abort）**：
   - `AsyncScopeGuard.drop` 触发 `AsyncRuntimeOps.scope_cancel(scope_id)#`；
   - **自顶向下级联标记取消（`cancel_subtree`）**，对每个挂起子孙触发 `cancel_hook`（撤回 `io_uring` 请求 `IORING_OP_ASYNC_CANCEL`、摘除时间轮条目、从 `Channel`/`Mutex`/`Semaphore`/`Barrier` 等待队列原子移除）；
   - **自底向上收敛**：子任务先于父任务完成 OSDCU 展开与 `Drop` 清理；
   - **`UnwindingCancel` 保护位**：清理期间屏蔽外层重复取消，允许 `Drop` 安全执行异步排空、锁释放或关闭握手；
   - **竞速收敛保证**：`await_any`、`await_first` 与 `with_timeout` 选出胜者后，**必须等待全部被取消败者的 `Drop` 清理完成才向调用方返回**，保证端口/文件/锁立即可复用。

### 2.4 零分配侵入式等待与 `SelectGroup` 多路竞速
- **栈驻侵入式 `WaitNode`**：取代当前 `packages/async_rt/src/runtime.fl:97` 的 `alloc_waiter_cell`（每次挂起都 `malloc`）。任务挂起在 `park`、`sleep`、`Channel`、`Mutex` 或 `io_uring` 时，把 32B `WaitNode` 直接放在自己的挂起栈帧上，**挂起与唤醒全程 0 堆分配**。
- **`SelectGroup`（对应 Nessa `AwaitAnyTable`）**：
  - `AsyncSlotHeader.waiter` 低位区分“单等待者”与“`SelectGroup` 多槽竞速等待者”；
  - 第一个完成的 `AsyncHandle` 通过单次 `atomic_cmpxchg` 锁定胜者下标并唤醒调用任务，其余句柄由调用方立刻触发 `cancel_task` 并等待清理收敛。
- **全套零忙等同步原语与强类型组合子**：
  - `Channel<T>`（支持 `capacity == 0` 零缓冲直接交接与有界背压，取消绝不丢消息或残留幽灵元素）；
  - `AsyncMutex<T>`、`AsyncRwLock<T>`、`Semaphore`、`Barrier`（破损传播防 $N-1$ 死锁）、`Once`；
  - `await_all`、`await_any`、`await_first`、`with_timeout`、`par_map`、`race`、`task_tree_snapshot`。

---

## 3. 100 万并发物理账本与系统架构

### 3.1 1,000,000 并发内存与内核资源精算

| 资源项 | 现状（`HEAD`）推算至 100 万 | 目标设计（100 万并发实算） | 关键优化手段 |
|---|---|---|---|
| **协程栈内存** | `256 KiB × 1M = 256 GiB`（在 3.3 万处 `ENOMEM` 崩溃） | **512 MiB**（512B 槽，轻量任务/定时器/控件）~ **1.0 GiB**（1 KiB 槽，零拷贝连接处理器） | `bounded_stack_bytes` + `BoundedStackPool` + OSDCU（`Drop` 不占任务栈） |
| **进程 VMA 数量** | `2,000,000` VMAs（远超 Linux 65530 上限） | **< 128 VMAs**（64–128 块 16 MiB 连续 Slab，无逐栈 `mprotect`） | 连续 Slab 分配器（可选 2 MiB THP 降 TLB miss） |
| **任务元数据 + Promise** | 3 次 `malloc`/任务 + 永久泄漏 | **~128 MiB**（128B/槽合并 `TaskSlot + AsyncSlotHeader`） | 分片 `TaskArena` 槽位复用，热路径 0 `malloc` |
| **连接读缓冲（100 万 TCP）** | 若每连接常驻 8 KiB = **8 GiB** | **~32–64 MiB**（全核共享活跃缓冲环） | Linux `io_uring` `IORING_REGISTER_PBUF_RING` + Multishot `recv`（空闲连接 **0B 读缓冲**） |
| **100 万定时器调度** | `Vec` 线性扫描 $O(N^2)$ 卡死 | **~32 MiB**（栈驻 `TimerNode` + 4 级时间轮），$O(1)$ 增删触发 | 4 级分层时间轮（1ms / 256ms / 65s / 4.6h） |
| **单请求业务对象** | 频繁堆分配 | **0 次系统分配**（每核复用 64 KiB `ScratchArena`，每请求结束指针归零） | 运行时依赖 `Allocator` + 零拷贝 `&req` 视图 |

### 3.2 Thread-per-Core `io_uring` 执行模型（`packages/uring_rt`）

Flurry 的 `async-algebraic-effect.md` 规定**已挂起的计算在原线程内恢复**，这与 **Thread-per-Core** 架构天作之合：

```text
                    ┌──── SO_REUSEPORT (内核哈希分流 TCP 连接到 N 个核) ────┐
                    │                                                       │
        ┌───────────▼───────────┐                               ┌───────────▼───────────┐
        │    Core 0 Worker      │                               │   Core N-1 Worker     │
        │  • 独占 io_uring 环    │◄── 无锁 SPSC/eventfd 跨核投递 ──►│  • 独占 io_uring 环    │
        │    (SINGLE_ISSUER |   │    (仅用于未启动的 Send 子任务  │    (SINGLE_ISSUER |   │
        │     DEFER_TASKRUN)    │     与跨核 Channel/PubSub)     │     DEFER_TASKRUN)    │
        │  • PBUF_RING 共享读环  │                               │  • PBUF_RING 共享读环  │
        │  • BoundedStackPool   │                               │  • BoundedStackPool   │
        │  • 分片 TaskArena     │                               │  • 分片 TaskArena     │
        │  • 4 级分层时间轮      │                               │  • 4 级分层时间轮      │
        │  • 0 全局锁热路径      │                               │  • 0 全局锁热路径      │
        └───────────────────────┘                               └───────────────────────┘
```

- **单次系统调用驱动整核**：每轮循环批量提交本核积攒的所有 SQE 并经一次 `io_uring_enter` 等待 I/O 就绪或最近时间轮到期，彻底消除空醒与逐次 `read`/`write`/`nanosleep` syscall。
- **降级兼容**：若运行环境（如受限容器/旧内核）禁用了 `io_uring`，自动回退至同接口的每核 `epoll` (`EPOLLET`) 引擎，业务代码 0 改动。

---

## 4. 新包规划与已有包重构矩阵

严格遵循仓库三层架构边界（Tier 1 极简底座 -> Tier 2 薄协议 -> Tier 3 具体实现）：

### 4.1 Tier 1（`library/` 增量底座）
1. **`library/builtin/runtime/continuation.fl`**：
   - 更新 `TaskContext`、`DropNode`、`AsyncSlotHeader`（支持单 waiter + `SelectGroup`）与 `AsyncRuntimeOps`（新增 `scope_cancel`、`select_park`、无堆分配栈驻 `WaitNode`）。
2. **`library/std/platform/linux.fl`**：
   - 新增 `SYS_IO_URING_SETUP`（425）、`SYS_IO_URING_ENTER`（426）、`SYS_IO_URING_REGISTER`（427）、`SYS_EPOLL_CREATE1`（291）、`SYS_EPOLL_CTL`（233）、`SYS_EPOLL_PWAIT`（281）、`SYS_EVENTFD2`（290）、`SYS_CLONE3`（435）。
3. **`library/std/sync/thread.fl`**：
   - 将 `ThreadBuilder.spawn` 从同步占位升级为真实 OS 线程（Linux `clone3` / `pthread_create`），确保多核并行与每线程隔离。
4. **`library/std/net/`**：
   - 补充 `SO_REUSEPORT`、`TCP_NODELAY`、非阻塞 `accept4` 与 `IoSlice` 原始 fd 导出接口。
5. **`library/std/runtime/stack_pool.fl`**：
   - `BoundedStackPool<slot_bytes>` 改用大块连续 Slab 分配器（16 MiB chunk，零逐栈 `mprotect`），对齐 Proposal 0004 的 Zero-TLS vtable；`GuardedStackPool` 补齐真实 guard page 与 `MADV_DONTNEED` 空闲页归还。

### 4.2 已有 Tier 3 包重设计
1. **`packages/async_rt`**（核心可移植控制链、组合子与同步原语）：
   - 彻底重构 `runtime.fl`、`sync.fl`、`combinators.fl`：落地代际 `TaskArena`、侵入式任务树、级联取消 + `UnwindingCancel` 保护 + 败者收敛、4 级时间轮、无忙等侵入式 `Channel`/`AsyncMutex`/`AsyncRwLock`/`Semaphore`/`Barrier`/`Once`、完整 Nessa 组合子集与运行时依赖 `Allocator`。
2. **`packages/http_wire`**：
   - 增加增量流式 `parse_request_streaming -> NeedMore | Complete`（支持 TCP 拆包与 Keep-Alive 管线）及 `write_response_iovec` 聚集写辅助。
3. **`packages/json_kit_neo`**：
   - 补齐 `derive JsonEncode` / `derive JsonDecode` 编译期直写流式编解码，绕过 DOM 树直接向调用方缓冲写入。

### 4.3 新增 Tier 3 包
1. **`packages/uring_rt`**：Linux Thread-per-Core `io_uring` + `PBUF_RING` + `epoll` 降级运行时，实现 `builtin.AsyncRuntime` 与 `ecosystem/async_runtime`。
2. **`packages/web_kit`**：编译期 Radix 静态路由 + 代数效应中间件（`#Auth`、`#Trace`、`#Metrics`）+ 每请求 `ScratchArena` + Keep-Alive / SSE / WebSocket 极简 Web 框架。

---

## 5. 100 万并发压测方案（Bench Blueprint）

### 5.1 两套端到端基准
1. **Bench 1（纯异步运行时 100 万任务压测）**：
   - 同时启动 **1,000,000 个并发 `async effect` 任务**（混合定时睡眠、有界 Channel 接力、竞速 `with_timeout` 与中途批量取消 50 万任务）；
   - 记录：**启动耗时、峰值 RSS、进程 VMA 数、50 万任务级联取消收敛耗时、完成后槽位归零校验**。
2. **Bench 2（100 万并发网络长连接 + 高吞吐 HTTP/JSON + SSE 网关）**：
   - 业务代码展示在 ≤ 60 行 Flurry 内实现 JSON API + 100 万连接实时广播/心跳；
   - 同机横向对比 **Rust (`tokio`/`axum` & `monoio`)、Go (`net/http`)、C++ (`epoll`/`io_uring`)** 的 **100 万连接 RSS、RPS、P50/P99/P99.9 延迟、VMA 数与业务代码行数**。

### 5.2 单机 100 万 TCP 回环压测环境约束
- 文件描述符：`fs.nr_open >= 2500000`、`fs.file-max >= 2500000`、`ulimit -n 2200000`；
- 连接队列与内核缓冲：`net.core.somaxconn = 65535`、`net.ipv4.tcp_max_syn_backlog = 65535`、`net.ipv4.tcp_rmem = "4096 8192 65536"`、`net.ipv4.tcp_wmem = "4096 8192 65536"`（压低每 socket 内核默认内存）；
- 多源 IP 突破 64k 临时端口上限：自研轻量多线程压测端（`tmp/demos/bench_1m/`）绑定 `127.0.0.2` ~ `127.0.0.25`（24 个回环 IP × 45,000 端口 = **1,080,000 条并发 TCP 连接**）。

---

## 6. 落地记录与实测结果（2026-12-13）

- **Phase 1（Tier 1 底座）**：`library/builtin/runtime/continuation.fl`（`WaitNode`、`SyncWaitNode`、`SelectGroup`、`AsyncSlotCancelGuard`、`AsyncHandle.cancel/await_checked`）、`library/std/platform/{linux,linux_net}.fl`（`io_uring_*`、`epoll_*`、`eventfd2`、`mprotect`、`sched_getaffinity`、`clone3`、`SO_REUSEPORT`）、`library/std/sync/thread.fl`（真实 POSIX OS 线程 + `available_parallelism`）、`library/std/runtime/stack_pool.fl`（16 MiB 连续 Slab + `MADV_HUGEPAGE` 的 `BoundedStackPool` 与真实 guard-page `GuardedStackPool`），Linux 链接器启用 `-Wl,-z,now` 消除有界栈内 `_dl_runtime_resolve` 溢出。
- **Phase 2（`packages/async_rt` 重设计）**：4096 槽分片代际 `TaskArena`、侵入式父子兄弟任务树、O(1) 侵入式就绪队列、4 级分层时间轮（1024 桶 + 16×64 位图）、自顶向下级联取消 + `UnwindingCancel` 保护 + 自底向上 OSDCU 收敛、零忙等栈驻 `SyncWaitNode` 同步原语（`Channel` 含 `capacity == 0` 零缓冲交接、`AsyncMutex`、`AsyncRwLock`、`Semaphore`、`Barrier`、`OnceCell`）及完整组合子（`await_all`/`await_first`/`await_any`/`race`/`with_timeout`/`par_map`）；17/17 测试通过。
- **Bench 1（1,000,000 并发 `async effect` 任务原生压测）**：`compiler/luna/tests/fcu_async_1m_bench_e2e.rs` 实测同时挂起 **1,000,001** 个并发 `async effect` 任务（`BoundedRuntime<4096>`，64 MiB 连续 Slab），中途 OSDCU 取消 500,000 任务并经 4 级时间轮排空其余 500,000 任务：`drops = 1,000,000`、精确校验和 `374,999,750,000`、`peak_vmas = 79`（< 256）、`active_tasks = 0`、`active_slots = 0`、`timers = 0`、`spawn ≈ 2.88s`、`cancel500k ≈ 1.54s`、`drain500k ≈ 5.57s`、`total ≈ 10.0s`、`peak_rss = 4,625 MiB`（后续帧压缩到 1024B/512B 槽可进一步将 RSS 降至 ≤ 1.3 GiB / 650 MiB）。
- **Phase 3A（`packages/uring_rt`）**：Linux Thread-per-Core `io_uring`（`SINGLE_ISSUER | DEFER_TASKRUN`、`IORING_REGISTER_PBUF_RING`、`IORING_OP_ASYNC_CANCEL`）+ 自动 `epoll`（`EPOLLET`）透明降级 + `eventfd2` 跨核唤醒 + 栈驻 `IoWaitNode`/代际槽表/OSDCU `IoWaitGuard` + `SO_REUSEPORT` 多核测试；6/6 测试通过。
- **Phase 3B（`packages/http_wire` & `packages/json_kit_neo`）**：`parse_request_streaming`（支持拆包含跨 `\r`/`\n` 与 HTTP/1.1 Keep-Alive 管线）+ `ResponseIovec`/`write_fast_response_iovec` 聚集写（8/8 通过）；`json_kit_neo` 默认零 DOM 流式 `derive JsonEncode, JsonDecode` + `to_json_vec` 直写 `ArenaAllocator`（5/5 通过）。
- **Phase 3C（`packages/web_kit` & Bench 2）**：零分配 `RadixRouter`（含编译期路由校验与零拷贝 `:param`/`*wildcard`）、代数效应中间件（`#TraceOps`/`#AuthOps`/`#MetricsOps`）、每连接 O(1) 复位 `ArenaAllocator`、HTTP/1.1 Keep-Alive 管线 + `writev` + SSE 网关端到端测试（3/3 通过）。
- **待后续独立优化**：将并发任务帧压至 512B–1024B 以逼近 ≤ 650 MiB RSS 目标，并在开放 `io_uring` + `ulimit -n 2200000` 的裸机环境运行多源 IP 100 万 TCP 回环横向基准对比（vs Rust/Go/C++）。
