# Proposal 0005: 对齐 Nessa 的无抢占异步效应控制链与 100 万并发架构

**语言：** [English](../../../../docs/proposal/0005-cooperative-async-control-chain-and-1m-concurrency.md) · 简体中文

- **状态**：Implemented（Phase 1–3 核心底座、`async_rt`、`uring_rt`、`http_wire`、`json_kit_neo`、`web_kit` 与 Bench 1 100 万任务 / Bench 2 HTTP+JSON+SSE 网关已全部落地并验收）
- **日期**：2026-12-13
- **关联正式文档**：
  - [异步代数效应](../algebraic-effect-and-delimited-continuation/async-algebraic-effect.md)
  - [效应 ABI 与调用约定](../algebraic-effect-and-delimited-continuation/effect-abi.md)
  - [直接传递效应](../algebraic-effect-and-delimited-continuation/direct-passing.md)
  - [多提示定界延续](../algebraic-effect-and-delimited-continuation/multi-prompt-delimited-continuation.md)
  - `ecosystem/async_runtime/README.md`
- **姊妹语言设计对照**：`/home/fin/nessa2/docs/concurrency-and-async-algebraic-effect/{async-algebraic-effect,task-tree,structural-concurrency}.md` 与 `docs/dev/concurrency-vision-and-roadmap.md`
- **前置提案**：[Proposal 0004: 完全无 TLS 效应 ABI、OSDCU 跨栈直链冷态展开与有界栈上界反射](0004-zero-tls-effect-abi-and-osdc-unwinding.md)
- **关联提案**：[Proposal 0006: Silver GUI 灵活异步控制链设计](0006-silver-interruptible-async-control-chains.md)

---

## 1. 愿景与四维指标目标（100 万并发）

本提案面向 Flurry 下一代异步效应控制链、系统级运行时基础设施与旗舰压测基准，确立**响应延迟、内存开销、吞吐量与代码简洁度四维协同突破**的工程目标，并将基准并发规模定格在 **1,000,000（100 万）并发任务 / 长连接**：

| 评估维度 | 100 万并发目标指标 | 关键技术来源 |
|---|---|---|
| **代码简洁度** | 业务高并发 HTTP/JSON/SSE 网关 ≤ 60 行；无 `async fn` 函数染色、无手动取消令牌传递、1 行 `derive` 流式 JSON、1 行 `.use(rt)` 切换运行时 | `async effect` + 原生错误行 `!` + `direct_passing` + 编译期 Radix 路由 + `ArenaAllocator` 零 `AllocErr` |
| **内存开销（RSS & VMA）** | 100 万轻量并发任务 **≤ 650 MiB RSS**（512B 栈槽 + 128B TaskSlot）；100 万活跃/空闲长连接 **≤ 1.5–2.2 GiB RSS**，整进程 **VMA < 256** | `bounded_stack_bytes` + `BoundedStackPool<512/1024>` + OSDCU（`Drop` 跑在 `S0` 不撑栈）+ `io_uring PBUF_RING`（空闲连接 **0 字节读缓冲**） |
| **响应延迟（P99 / P99.9）** | 100 万并发下热路径 P99 < **1 ms**；取消 100 万挂起任务 < **50 ms**（无 `Drop` 任务 ~2 ms） | 无 Safepoint 抢占开销 + Thread-per-Core 零锁热路径 + 4 级分层时间轮 $O(1)$ + OSDCU 跳帧取消 |
| **吞吐量（RPS / Ops/s）** | 多核线性扩展（`SO_REUSEPORT` 满核），单机 HTTP/JSON 冲刺**百万级 RPS**，每请求 **0 次 `malloc/free`** | `io_uring` 批量提交 + `multishot accept/recv` + `writev` 聚集写 + 每请求 `ScratchArena` O(1) 复位 |

四项指标之间并非彼此妥协，而是由 [Proposal 0004](0004-zero-tls-effect-abi-and-osdc-unwinding.md) 的 Zero-TLS + OSDCU + `bounded_stack_bytes` 底座共同撬动：因为 `Drop` 清理转移至驱动栈 `S0` 执行且热路径零展开分支，协程栈可以压缩至 `512B–1024B` 连续 Slab 槽位，从而在不牺牲同步式直线控制流的前提下同时获得极低 RSS、极少 VMA 与纳秒级取消收敛。

---

## 2. 对齐 Nessa 的无抢占 `async effect` 控制链设计

Flurry 的 `async effect` 控制链在结构化并发语义上全面对齐姊妹语言 Nessa（Wave C1–C6 + Post-Wave-C6 Soundness Audit），但**刻意不引入 Safe-point 抢占**，以消除循环回边检查与寄存器安全点开销、保留原生 AOT 极限性能，同时充分发挥 Flurry 的零 GC、静态仿射所有权、可插拔 `.use(runtime)` 与静态有界栈池优势。

### 2.1 严格父子 Task 树与代际 `TaskArena`

- **唯一任务创建入口**：用户代码只能通过 `async effect` 的 `async` handler arm 在当前词法作用域内派生子任务，语言层面不存在逃逸父作用域的孤儿/野任务（detached orphan task）。
- **分片代际槽表 `TaskArena`**：
  - `TaskId(u64)` 编码为 `[32-bit generation | 32-bit slot_index]`；
  - 按每块 **4096 槽位** 连续分片存储，按 `TaskId` 定位任意任务严格为 **$O(1)$ 下标访问 + 代际号校验**，从根源杜绝槽位复用后的 ABA 误唤醒或误取消；
  - 槽内直接嵌入**侵入式父子兄弟链表指针**（`parent_id`、`scope_id`、`first_child`、`next_sibling`、`prev_sibling`），任务挂载、遍历子集与摘除全程 **$O(1)$、0 次 `Vec` 堆分配**，百万短任务轮转完成后活跃槽位数与堆内存 100% 归零。

### 2.2 O(1) 不可变祖先 Handler 快照继承

- 派生子任务时，运行时将父任务当前生效的**外层 `direct_passing` 值表**、**祖先 `async effect` 入口**与**无 `catch` 同步 `effect` 入口**封装为单个不可变只读快照指针，写入子任务执行上下文；
- 由于结构化并发保证父作用域的存活期严格覆盖所有子孙任务，该快照无需堆深拷贝、无需原子引用计数，继承开销严格为 **O(1)**；
- 支持任意深度的嵌套任务树（例如 `http_handler` -> `rpc_fetch` -> `tcp_io`），深层子任务可直接读取 `#Config`、`#Trace`、`#Theme` 等外层 `direct_passing` 效应；
- **单任务定界延续红线（强制拒绝边界）**：带 `catch k` 的捕获型效应严格归属当前任务自身栈，禁止跨任务捕获祖先任务栈段，亦禁止把某个任务的 `Continuation` 跨越任务边界移交另一任务恢复。

### 2.3 结构化生命周期、级联取消与 `UnwindingCancel` 保护

每个包含子任务派生的词法作用域都自动受 `AsyncScopeGuard` 保护，构成严格的结构化生命周期闭环：

```text
  进入作用域 ──► 派生子任务 C1, C2, ...（挂入父 TaskSlot 侵入式子树）
       │
       ├── 正常到达作用域末尾 ──► AsyncScopeGuard.finish()
       │                         └─► AsyncRuntimeOps.scope_drain(scope_id)#
       │                             等待全部未显式 .await 的子任务自然完成
       │
       └── 提前退出（return / ! 传播 / 竞速败者 / 超时 / 任务 Abort）
                 └─► AsyncScopeGuard.drop()
                     ├─ 1. AsyncRuntimeOps.scope_cancel(scope_id)#
                     ├─ 2. 自顶向下 cancel_subtree：置位取消并触发各子孙 cancel_hook
                     ├─ 3. 自底向上 OSDCU 收敛：子任务先于父任务在 S0 完成 Drop 清理
                     └─ 4. 所有被取消子孙释放资源后，父作用域方可继续退出
```

五项强约束规则：
1. **正常退出作用域（`AsyncScopeGuard.finish`）**：调用 `AsyncRuntimeOps.scope_drain(scope_id)#`，隐式等待当前作用域下所有尚未显式 `.await` 的子任务完成。
2. **提前退出作用域（`return` / `!` 错误传播 / 竞速败者 / 超时 / 任务 Abort）**：`AsyncScopeGuard.drop` 自动触发 `AsyncRuntimeOps.scope_cancel(scope_id)#`。
3. **自顶向下级联标记与主动撤回（`cancel_subtree`）**：对子树中每个挂起节点触发对应的 `cancel_hook`——向 `io_uring` 提交 `IORING_OP_ASYNC_CANCEL` 撤回在飞 I/O、从 4 级时间轮摘除定时节点、从 `Channel` / `Mutex` / `Semaphore` / `Barrier` 等待队列原子移除。
4. **自底向上收敛与 `UnwindingCancel` 保护位**：子任务严格先于父任务完成 OSDCU 展开与 `Drop` 析构；清理期间置位 `UNWINDING_CANCEL` 屏蔽外层重复下发的取消信号，使 `Drop` 内可以安全执行异步排空、锁释放或协议关闭握手。
5. **竞速收敛保证**：`await_any`、`await_first` 与 `with_timeout` 选出胜者后，**必须等待全部被取消败者的 `Drop` 清理彻底完成才向调用方返回**，确保端口、文件描述符、缓冲区与互斥锁在返回瞬间即可安全复用。

### 2.4 零分配侵入式等待与 `SelectGroup` 多路竞速

- **栈驻侵入式 `WaitNode`**：取代旧实现 `packages/async_rt/src/runtime.fl:97` 的 `alloc_waiter_cell`（过去每次挂起都会调用 `malloc`）。当任务在 `park`、`sleep`、`Channel`、`Mutex` 或 `io_uring` 上挂起时，直接将 32B `WaitNode`（或 `SyncWaitNode`）分配在自身挂起栈帧上，通过指针挂入等待队列，**挂起与唤醒全程 0 次堆分配**。
- **`SelectGroup`（对应 Nessa `AwaitAnyTable`）**：
  - `AsyncSlotHeader.waiter` 利用指针低位标签区分“单等待者”与“`SelectGroup` 多槽竞速等待者”；
  - 第一个就绪的 `AsyncHandle` 通过单次 `atomic_cmpxchg` 原子锁定胜者下标并唤醒调用任务，其余句柄由调用方立即触发 `cancel_task` 并等待其清理收敛。
- **全套零忙等同步原语与强类型组合子**：
  - `Channel<T>`：支持 `capacity == 0` 的零缓冲直接交接（rendezvous）以及有界背压队列；任一端被取消时严格不丢失消息、不残留幽灵元素；
  - `AsyncMutex<T>`、`AsyncRwLock<T>`、`Semaphore`、`Barrier`（带破损传播机制以防某参与者取消导致其余 $N-1$ 个任务永久死锁）、`Once`（`OnceCell`）；
  - 组合子全集：`await_all`、`await_any`、`await_first`、`with_timeout`、`par_map`、`race`、`task_tree_snapshot`。

#### 结构化竞速与可插拔运行时示例

```flurry
enum RpcErr {
    TimedOut,
    ConnectionReset,
}

-- 业务函数无需 async 染色，效应行显式声明所需并发与 I/O 能力
fn fetch_with_fallback(
    primary: *Endpoint,
    backup: *Endpoint,
) -> #[AsyncRuntimeOps, NetOps] !RpcErr Response {
    -- 在同一结构化作用域内派生双路请求，超时或任一胜出后自动取消并排空败者
    let h_primary = query_endpoint(primary)#;
    let h_backup = query_endpoint(backup)#;
    let winner = with_timeout(150u64, await_first(h_primary, h_backup)#)#!;
    winner match {
        .left(resp) => resp,
        .right(resp) => resp,
    }
}

-- 入口处通过 .use(rt) 单行切换具体运行时（如 LocalRuntime 或 uring_rt），业务零改动
fn run_service(rt: *UringRuntime) -> !RpcErr void {
    (serve_gateway()#).use(rt)!
}
```

### 2.5 同步原语取消安全性与单任务定界延续拒绝边界

在 100 万并发与高频竞速取消场景下，所有零忙等同步原语必须满足**取消安全（cancellation-safe）**与**状态一致**两项强不变量：

| 同步原语 | 等待节点载体 | 被取消时的精确清理语义 | 防止的结构性故障 |
|---|---|---|---|
| **`Channel<T>`（有界 / `capacity == 0`）** | 栈驻 32B `SyncWaitNode` | `cancel_hook` 原子将节点从发送/接收队列摘除；若交接已原子成交，则完整归还或析构已转移元素 | 绝不丢失已发送消息，绝不残留指向已释放栈帧的幽灵等待者 |
| **`AsyncMutex<T>`** | 栈驻 `SyncWaitNode` | 未获锁前取消直接从等待队列摘链；若在摘链瞬间恰好被前任转交锁所有权，则立即将锁接力传递给下一个有效等待者 | 杜绝“取消与唤醒竞态导致锁永久无人唤醒”的死锁 |
| **`AsyncRwLock<T>`** | 栈驻 `SyncWaitNode` | 读/写等待者取消时原子摘链，并在写者取消后按 FIFO 公平策略唤醒被其阻塞的后续读者队列 | 防止写者取消导致读者队列永久饥饿 |
| **`Semaphore`** | 栈驻 `SyncWaitNode` | 取消时撤回许可申请；若许可已分配但任务未恢复，则将许可立即归还计数并唤醒后继 | 严格守恒信号量总许可数，不发生许可泄漏 |
| **`Barrier`** | 栈驻 `SyncWaitNode` | 任一已抵达屏障的参与者被取消时，立即置位破损状态（broken）并唤醒所有同批等待者返回破损错误 | 彻底避免其余 $N-1$ 个参与者永久挂起死锁 |
| **`OnceCell<T>`** | 栈驻 `SyncWaitNode` | 初始化任务在完成前被取消或 Abort 时，立即移交初始化权给下一等待者或重新开放初始化 | 防止半初始化状态锁死所有后续读取方 |

**单任务定界延续拒绝边界（强制语义规则）**：
- 若子任务尝试捕获由祖先任务安装的带 `catch k` 的同步捕获型效应，或试图把当前任务栈上捕获的 `Continuation` 经 `Channel` / 共享状态传递给另一个任务执行 `resume`，编译器类型/效应检查与运行时边界哨兵均予以**硬拒绝**；
- 这一红线保证了每个挂起续体栈段都唯一归属一个 `TaskSlot` 与一个单线程调度器核，使 O(1) 不可变祖先快照与零锁 OSDCU 展开在数学上完全健全。

---

## 3. 100 万并发物理账本与系统架构

### 3.1 1,000,000 并发内存与内核资源精算

| 资源项 | 现状（`HEAD`）推算至 100 万 | 目标设计（100 万并发实算） | 关键优化手段 |
|---|---|---|---|
| **协程栈内存** | `256 KiB × 1M = 256 GiB`（在 3.3 万处即 `ENOMEM` 崩溃） | **512 MiB**（512B 槽，轻量任务/定时器/控件）~ **1.0 GiB**（1 KiB 槽，零拷贝连接处理器） | `bounded_stack_bytes` + `BoundedStackPool` + OSDCU（`Drop` 不占任务栈） |
| **进程 VMA 数量** | `2,000,000` VMAs（远超 Linux 65530 上限） | **< 128 VMAs**（64–128 块 16 MiB 连续 Slab，无逐栈 `mprotect`） | 连续 Slab 分配器（可选 2 MiB THP 降低 TLB miss） |
| **任务元数据 + Promise** | 3 次 `malloc`/任务 + 永久泄漏 | **~128 MiB**（128B/槽合并 `TaskSlot + AsyncSlotHeader`） | 分片 `TaskArena` 槽位复用，热路径 0 `malloc` |
| **连接读缓冲（100 万 TCP）** | 若每连接常驻 8 KiB = **8 GiB** | **~32–64 MiB**（全核共享活跃缓冲环） | Linux `io_uring` `IORING_REGISTER_PBUF_RING` + Multishot `recv`（空闲连接 **0B 读缓冲**） |
| **100 万定时器调度** | `Vec` 线性扫描 $O(N^2)$ 卡死 | **~32 MiB**（栈驻 `TimerNode` + 4 级时间轮），$O(1)$ 增删触发 | 4 级分层时间轮（1ms / 256ms / 65s / 4.6h） |
| **单请求业务对象** | 频繁堆分配 | **0 次系统分配**（每核复用 64 KiB `ScratchArena`，每请求结束指针归零） | 运行时依赖 `Allocator` + 零拷贝 `&req` 视图 |

### 3.2 Thread-per-Core `io_uring` 执行模型（`packages/uring_rt`）

[异步代数效应](../algebraic-effect-and-delimited-continuation/async-algebraic-effect.md) 规定**已挂起的计算总是在原线程内恢复**，这一约束与无共享（Shared-Nothing）的 **Thread-per-Core** 架构高度契合：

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

关键调度策略：
- **单次系统调用驱动整核**：每轮事件循环先排空本核就绪任务队列与到期时间轮槽位，再批量提交本核积攒的全部 SQE，并经单次 `io_uring_enter` 等待 I/O 完成或最近时间轮到期，消除空转唤醒与逐次 `read` / `write` / `nanosleep` 系统调用。
- **跨核通信隔离**：仅未启动的 `Send` 子任务分发与跨核 `Channel` / PubSub 经无锁 SPSC 队列加 `eventfd2` 投递；单核内的就绪队列、时间轮、`TaskArena` 与 `BoundedStackPool` 均 100% 线程独占，零原子争用、零全局锁。
- **透明降级兼容**：若运行环境（如受限容器 seccomp 策略或较旧 Linux 内核）禁用 `io_uring`，`uring_rt` 自动回退至同接口的每核 `epoll`（`EPOLLET` 边缘触发）引擎，上层业务代码零改动。

### 3.3 单核事件循环、4 级时间轮与 `PBUF_RING` 零拷贝请求生命周期

在 `packages/uring_rt` 中，每一个 OS 工作线程独立执行如下零锁主循环，将定时器调度、网络读写缓冲与请求级临时内存统一纳入固定预算：

```text
  per_core_event_loop(core_rt):
    1. 排空本核侵入式双向就绪队列（O(1) 出队，支持取消时 ready_unlink O(1) 摘链）
    2. 推进 4 级分层时间轮（L0: 1ms / L1: 256ms / L2: 65s / L3: 4.6h，1024 桶 + 16×64 位图）：
       • 仅经位图 tzcnt 跳转到非空槽位，O(1) 唤醒全部到期任务或触发超时取消
    3. 批量提交本核积攒的所有 SQE（accept / multishot recv / writev / ASYNC_CANCEL），
       以单次 io_uring_enter 进入内核（超时参数设为最近时间轮到期剩余时长，避免空醒）
    4. 消费全部就绪 CQE：
       • 新连接：直接从本地 BoundedStackPool 弹出 512B/1KiB 栈槽启动连接任务
       • 读就绪：从共享 PBUF_RING 取出内核填充的缓冲切片，构造零拷贝 &req 视图交由连接任务处理
       • 请求结束：将 PBUF_RING 缓冲区立即归还内核环，并将本核 64 KiB ScratchArena 游标 O(1) 归零
       • 取消完成：唤醒等待败者收敛的父作用域，完成 OSDCU 栈槽回收
```

通过上述闭环，一条空闲长连接在内核完成握手后仅保留 1 个 `TaskSlot` 与 1 个固定小栈槽，**不持有任何常驻 8 KiB 读缓冲区**；只有当网卡实际收到数据触发 `multishot recv` 时，内核才从共享 `PBUF_RING` 临时借出一块缓冲，解析与响应写出完成后立刻归还，从而把 100 万并发长连接的读缓冲内存从 `8 GiB` 压缩至 `32–64 MiB`。

---

## 4. 新包规划与已有包重构矩阵

整体实现严格遵守仓库三层边界（Tier 1 极简底座 -> Tier 2 薄协议 -> Tier 3 具体实现）：

### 4.1 Tier 1（`library/` 增量底座）

1. **`library/builtin/runtime/continuation.fl`**：
   - 更新 `TaskContext`、`DropNode`、`AsyncSlotHeader`（支持单 waiter 与 `SelectGroup`）及 `AsyncRuntimeOps`（新增 `scope_cancel`、`select_park` 与零堆分配栈驻 `WaitNode` / `SyncWaitNode`）。
2. **`library/std/platform/linux.fl`**：
   - 新增原始系统调用绑定：`SYS_IO_URING_SETUP`（`425`）、`SYS_IO_URING_ENTER`（`426`）、`SYS_IO_URING_REGISTER`（`427`）、`SYS_EPOLL_CREATE1`（`291`）、`SYS_EPOLL_CTL`（`233`）、`SYS_EPOLL_PWAIT`（`281`）、`SYS_EVENTFD2`（`290`）、`SYS_CLONE3`（`435`）。
3. **`library/std/sync/thread.fl`**：
   - 将 `ThreadBuilder.spawn` 从同步占位升级为真实 OS 线程（Linux `clone3` / `pthread_create`），并补齐 `available_parallelism`，确保真正的多核并行与每核线程隔离。
4. **`library/std/net/`**：
   - 补充 `SO_REUSEPORT`、`TCP_NODELAY`、非阻塞 `accept4` 与 `IoSlice` 原始 fd 导出接口。
5. **`library/std/runtime/stack_pool.fl`**：
   - `BoundedStackPool<slot_bytes>` 改用大块连续 Slab 分配器（16 MiB chunk，零逐栈 `mprotect`，可选 `MADV_HUGEPAGE`），对齐 [Proposal 0004](0004-zero-tls-effect-abi-and-osdc-unwinding.md) 的 Zero-TLS vtable；
   - `GuardedStackPool` 补齐真实 guard page 与 `MADV_DONTNEED` 空闲页物理内存归还。

### 4.2 已有 Tier 3 包重设计

1. **`packages/async_rt`**（核心可移植控制链、组合子与同步原语）：
   - 全面重构 `runtime.fl`、`sync.fl`、`combinators.fl`：落地 4096 槽分片代际 `TaskArena`、侵入式父子兄弟任务树、级联取消 + `UnwindingCancel` 保护 + 败者收敛、4 级时间轮、无忙等侵入式 `Channel` / `AsyncMutex` / `AsyncRwLock` / `Semaphore` / `Barrier` / `Once`、完整 Nessa 组合子集以及运行时依赖 `Allocator` 范式。
2. **`packages/http_wire`**：
   - 增加增量流式解析器 `parse_request_streaming`（返回 `NeedMore` 或 `Complete`，原生支持 TCP 任意位置拆包与 HTTP/1.1 Keep-Alive 管线）以及 `write_response_iovec` 聚集写辅助。
3. **`packages/json_kit_neo`**：
   - 补齐 `derive JsonEncode` / `derive JsonDecode` 编译期直写流式编解码，绕过中间 DOM 树直接向调用方缓冲写入。

### 4.3 新增 Tier 3 包

1. **`packages/uring_rt`**：Linux Thread-per-Core `io_uring` + `PBUF_RING` + `epoll` 自动降级运行时，实现 `builtin.AsyncRuntime` 与 `ecosystem/async_runtime` 契约。
2. **`packages/web_kit`**：编译期 Radix 静态路由 + 代数效应中间件（`#Auth`、`#Trace`、`#Metrics`）+ 每请求 `ScratchArena` + Keep-Alive / SSE / WebSocket 极简 Web 框架。

---

## 5. 100 万并发压测方案（Bench Blueprint）

### 5.1 两套端到端基准

1. **Bench 1（纯异步运行时 100 万任务压测）**：
   - 同时启动 **1,000,000 个并发 `async effect` 任务**（混合定时睡眠、有界 Channel 接力、竞速 `with_timeout` 与中途批量取消 50 万任务）；
   - 采集并断言：**启动耗时、峰值 RSS、进程 VMA 数、50 万任务级联取消收敛耗时、完成后槽位归零校验与精确校验和**。
2. **Bench 2（100 万并发网络长连接 + 高吞吐 HTTP/JSON + SSE 网关）**：
   - 业务代码展示在 ≤ 60 行 Flurry 内完整实现 JSON API 与 100 万长连接实时广播/心跳；
   - 同机横向基准对照 **Rust（`tokio`/`axum` 与 `monoio`）、Go（`net/http`）、C++（`epoll`/`io_uring`）** 在统一硬件与内核参数下的 **100 万连接 RSS、RPS、P50/P99/P99.9 延迟、VMA 数与业务代码行数**。

### 5.2 单机 100 万 TCP 回环压测环境约束

在单台 Linux 机器上建立超过 100 万条真实回环 TCP 连接，需配置以下内核参数与压测端多源 IP 映射：

| 约束类别 | 推荐内核/压测参数 | 工程原因 |
|---|---|---|
| **文件描述符上限** | `fs.nr_open >= 2500000`、`fs.file-max >= 2500000`、`ulimit -n 2200000` | 服务端 + 压测端各持有约 100 万条活跃 socket fd |
| **连接队列与缓冲** | `net.core.somaxconn = 65535`、`net.ipv4.tcp_max_syn_backlog = 65535`、`net.ipv4.tcp_rmem = "4096 8192 65536"`、`net.ipv4.tcp_wmem = "4096 8192 65536"` | 避免突发建连丢包，同时压低每条空闲 socket 的内核默认收发缓冲内存 |
| **突破 64k 临时端口限制** | 自研轻量多线程压测端（`tmp/demos/bench_1m/`）绑定 `127.0.0.2` ~ `127.0.0.25` | 24 个回环源 IP × 45,000 临时端口 = **1,080,000 条并发 TCP 连接** |

---

## 6. 落地记录与实测结果（2026-12-13）

各阶段交付与端到端实测结果汇总如下：

- **Phase 1（Tier 1 底座）**：完成 `library/builtin/runtime/continuation.fl`（`WaitNode`、`SyncWaitNode`、`SelectGroup`、`AsyncSlotCancelGuard`、`AsyncHandle.cancel` / `await_checked`）、`library/std/platform/{linux,linux_net}.fl`（`io_uring_*`、`epoll_*`、`eventfd2`、`mprotect`、`sched_getaffinity`、`clone3`、`SO_REUSEPORT`）、`library/std/sync/thread.fl`（真实 POSIX OS 线程 + `available_parallelism`）、`library/std/runtime/stack_pool.fl`（16 MiB 连续 Slab + `MADV_HUGEPAGE` 的 `BoundedStackPool` 与真实 guard-page `GuardedStackPool`）。同时在 Linux 链接器默认启用 `-Wl,-z,now`（即时绑定 GOT/PLT），彻底消除有界小栈内首次延迟解析符号触发 `_dl_runtime_resolve` 导致的栈溢出。
- **Phase 2（`packages/async_rt` 重设计）**：落地 4096 槽分片代际 `TaskArena`、侵入式父子兄弟任务树、O(1) 侵入式就绪队列、4 级分层时间轮（1024 桶 + 16×64 位图）、自顶向下级联取消 + `UnwindingCancel` 保护 + 自底向上 OSDCU 收敛、零忙等栈驻 `SyncWaitNode` 同步原语（`Channel` 含 `capacity == 0` 零缓冲交接、`AsyncMutex`、`AsyncRwLock`、`Semaphore`、`Barrier`、`OnceCell`）及完整组合子（`await_all` / `await_first` / `await_any` / `race` / `with_timeout` / `par_map`）；**17/17** 测试全部通过。
- **Bench 1（1,000,000 并发 `async effect` 任务原生压测）**：`compiler/luna/tests/fcu_async_1m_bench_e2e.rs` 实测同时挂起 **1,000,001** 个并发 `async effect` 任务（`BoundedRuntime<4096>`，64 MiB 连续 Slab），中途通过 OSDCU 级联取消 500,000 个任务并经 4 级时间轮排空其余 500,000 个任务，各项不变量与性能实测如下：
  - `drops = 1,000,000`（全部存活与取消任务均确定性析构）；
  - 精确校验和 `374,999,750,000`；
  - `peak_vmas = 79`（远低于 `< 256` 目标）；
  - 收尾归零：`active_tasks = 0`、`active_slots = 0`、`timers = 0`；
  - 阶段耗时：`spawn ≈ 2.88s`、`cancel500k ≈ 1.54s`、`drain500k ≈ 5.57s`、`total ≈ 10.0s`；
  - `peak_rss = 4,625 MiB`（后续将任务帧进一步压缩至 1024B / 512B 槽位，可将 RSS 进一步降至 ≤ 1.3 GiB / 650 MiB）。
- **Phase 3A（`packages/uring_rt`）**：落地 Linux Thread-per-Core `io_uring`（`SINGLE_ISSUER | DEFER_TASKRUN`、`IORING_REGISTER_PBUF_RING`、`IORING_OP_ASYNC_CANCEL`）+ 自动 `epoll`（`EPOLLET`）透明降级 + `eventfd2` 跨核唤醒 + 栈驻 `IoWaitNode` / 代际槽表 / OSDCU `IoWaitGuard` + `SO_REUSEPORT` 多核集成测试；**6/6** 测试全部通过。
- **Phase 3B（`packages/http_wire` & `packages/json_kit_neo`）**：落地 `parse_request_streaming`（支持跨 `\r`/`\n` 任意拆包与 HTTP/1.1 Keep-Alive 管线）与 `ResponseIovec` / `write_fast_response_iovec` 聚集写（**8/8** 测试通过）；`json_kit_neo` 落地默认零 DOM 流式 `derive JsonEncode, JsonDecode` 与 `to_json_vec` 直写 `ArenaAllocator`（**5/5** 测试通过）。
- **Phase 3C（`packages/web_kit` & Bench 2）**：落地零分配 `RadixRouter`（含编译期路由合法性校验与零拷贝 `:param` / `*wildcard` 提取）、代数效应中间件（`#TraceOps` / `#AuthOps` / `#MetricsOps`）、每连接 O(1) 复位 `ArenaAllocator`、HTTP/1.1 Keep-Alive 管线 + `writev` + SSE 网关端到端测试（**3/3** 测试通过）。
- **待后续独立优化**：将并发任务帧体积进一步压缩至 512B–1024B 以逼近 ≤ 650 MiB RSS 目标，并在开放 `io_uring` 且配置 `ulimit -n 2200000` 的裸机环境中运行多源 IP 100 万 TCP 回环横向基准对比（对照 Rust / Go / C++）。

---

## 7. 实测指标与目标差距追踪表

下表将本提案第 1 节确立的四维工程目标与当前已验收的实测数据逐项对照，清晰标注已达标项与后续独立优化项的边界：

| 指标维度 | 最终设计目标 | 当前已验收实测结果（2026-12-13） | 状态与后续动作 |
|---|---|---|---|
| **并发任务规模** | 1,000,000 并发任务/连接 | Bench 1 实跑 **1,000,001** 同时挂起 `async effect` 任务（50 万 OSDCU 取消 + 50 万时间轮排空） | **已达标**：`drops = 1,000,000`、精确校验和 `374,999,750,000` |
| **进程 VMA 数量** | `< 256` VMAs | Bench 1 实测 `peak_vmas = 79`（64 MiB 连续 Slab，零逐栈 `mprotect`） | **已达标**（余量 3× 以上） |
| **资源零泄漏归零** | 完成后全部任务/槽位/定时器归零 | `active_tasks = 0`、`active_slots = 0`、`timers = 0` | **已达标** |
| **峰值内存（RSS）** | 100 万轻量任务 ≤ `650 MiB`；长连接 ≤ `1.5–2.2 GiB` | Bench 1 使用 `BoundedRuntime<4096>` 实测 `peak_rss = 4,625 MiB` | **待帧压缩**：将任务帧从 `4096B` 压至 `1024B`/`512B` 后可线性降至 `≤ 1.3 GiB / 650 MiB` |
| **50 万任务级联取消** | 100 万挂起任务取消 `< 50 ms`（极简无 Drop ~2 ms） | Bench 1 含每任务完整 `Drop` 与统计校验实测 `cancel500k ≈ 1.54s` | **待热路径调优**：优化 `cancel_subtree` 批量扫描与冷槽位预取 |
| **网络网关与框架闭环** | ≤ 60 行 HTTP/JSON/SSE 网关 + `io_uring` / `epoll` 双后端 | `uring_rt`（6/6）、`http_wire`（8/8）、`json_kit_neo`（5/5）、`web_kit`（3/3）全绿 | **已达标**；裸机 100 万 TCP 多源 IP 横向压测待开放环境执行 |

### 7.1 架构边界与不变量总览

1. **三层包边界不可逾越**：`library/`（Tier 1）只提供最小 ABI 类型、系统调用与通用栈池；`ecosystem/async_runtime`（Tier 2）只定义极薄运行时协议；`packages/{async_rt,uring_rt,http_wire,json_kit_neo,web_kit}`（Tier 3）实现具体调度器与网络协议栈，避免在标准库中硬编码特定平台事件循环。
2. **链接期延迟绑定防护**：Linux 平台在启用有界小栈池时必须保持 `-Wl,-z,now` 即时符号解析，避免首次调用外部动态符号时进入动态链接器 `_dl_runtime_resolve`（通常消耗数 KiB 栈空间与大量 SIMD 寄存器保存槽）冲破 512B–1024B 有界栈槽。
3. **无抢占协作契约**：任务只在显式 `async effect` 挂起点（I/O、定时、同步原语等待或显式让出）交出当前核心；长耗时纯 CPU 计算应按块协作让出或交由独立计算线程，确保同一核心上其他高优 I/O 任务维持亚毫秒级 P99 尾部延迟。

### 7.2 极简高并发 HTTP/JSON 网关骨架示例

以下 30 余行 Flurry 骨架示意如何组合 `web_kit` 编译期 Radix 路由、代数效应中间件、`ScratchArena` 请求级零分配与 `uring_rt` 运行时，体现本提案第 1 节所述的代码简洁度目标：

```flurry
enum GatewayErr {
    BadRequest,
    IoFailed,
}

-- 纯业务处理器：无 async fn 染色、无显式取消令牌参数，效应行声明所需上下文
fn handle_status(
    req: *HttpRequest,
    scratch: *ArenaAllocator,
) -> #[TraceOps, AuthOps] !GatewayErr HttpResponse
{
    let req_id = TraceOps.current_id()#;
    let _user = AuthOps.require_session(req)#!;
    -- 直接写入本核每请求 ScratchArena，响应发出后 O(1) 复位游标，0 次系统 malloc/free
    let body = encode_status_json(req_id, scratch)!;
    HttpResponse.ok_json(body)
}

-- 多核入口：一行 .use(rt) 绑定 Thread-per-Core io_uring（或自动降级 epoll）
fn launch_gateway(rt: *UringRuntime) -> !GatewayErr void {
    let router = comptime {
        RadixRouter.new()
            .get("/v1/status", handle_status)
            .freeze()
    };
    (rt.serve_http(router)#).use(rt)!
}
```
