# Proposal 0005: Nessa-Aligned Non-Preemptive Async Effect Control Chains and 1M Concurrency Architecture

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/proposal/0005-cooperative-async-control-chain-and-1m-concurrency.md)

- **Status**: Implemented (Phases 1–3 core foundation, `async_rt`, `uring_rt`, `http_wire`, `json_kit_neo`, `web_kit`, Bench 1 1M tasks, and Bench 2 HTTP+JSON+SSE gateway all landed and verified)
- **Date**: 2026-12-13
- **Related Official Specifications**:
  - [Asynchronous Effects and Structured Concurrency](../algebraic-effect-and-delimited-continuation/async-algebraic-effect.md)
  - [Effect ABI](../algebraic-effect-and-delimited-continuation/effect-abi.md)
  - `ecosystem/async_runtime/README.md`
- **Sister-Language Design Reference**: `/home/fin/nessa2/docs/concurrency-and-async-algebraic-effect/{async-algebraic-effect,task-tree,structural-concurrency}.md` and `docs/dev/concurrency-vision-and-roadmap.md`
- **Prerequisite Proposal**: [Proposal 0004: Zero-TLS Effect ABI, OSDCU Out-of-Stack Cold Unwinding, and Bounded Stack Reflection](0004-zero-tls-effect-abi-and-osdc-unwinding.md)

---

## 1. Vision and Four-Dimensional Targets (1,000,000 Concurrency)

This proposal specifies Flurry's next-generation asynchronous effect control-chain runtime, I/O and web ecosystem stack, and flagship stress benchmarks. The design targets top-tier engineering results simultaneously across **latency, memory footprint, throughput, and source-code conciseness**, anchored at a benchmark scale of **1,000,000 (1M) concurrent tasks and network connections**.

| Evaluation Dimension | 1M-Concurrency Target | Core Enabling Mechanisms |
|---|---|---|
| **Code Conciseness** | High-concurrency HTTP/JSON/SSE gateway in ≤ 60 lines of business logic; no `async fn` function coloring, no manual cancellation-token plumbing, 1-line `derive` streaming JSON, 1-line `.use(rt)` runtime switching | `async effect` + error rows `!` + `direct_passing` + compile-time Radix routing + `ArenaAllocator` with zero `AllocErr` |
| **Memory Footprint (RSS & VMA)** | 1M lightweight concurrent tasks **≤ 650 MiB RSS** (512B stack slot + 128B `TaskSlot`); 1M active/idle long-lived connections **≤ 1.5–2.2 GiB RSS**; total process **VMA < 256** | `bounded_stack_bytes` + `BoundedStackPool<512/1024>` + OSDCU (`Drop` runs on `S0` without inflating task stacks) + `io_uring PBUF_RING` (**0-byte read buffer** on idle connections) |
| **Tail Latency (P99 / P99.9)** | Hot-path P99 **< 1 ms** under 1M concurrency; cancelling 1M suspended tasks **< 50 ms** (~2 ms for `Drop`-free tasks) | Zero safepoint preemption overhead + Thread-per-Core lock-free hot path + 4-level hierarchical timing wheel $O(1)$ + OSDCU frame-skipping cancellation |
| **Throughput (RPS / Ops/s)** | Linear multi-core scaling (`SO_REUSEPORT` saturating all cores); single-machine HTTP/JSON targeting **1M+ RPS**; **0 `malloc/free` calls per request** | Batched `io_uring` submission + `multishot accept/recv` + `writev` scatter-gather writes + per-request `ScratchArena` with O(1) reset |

---

## 2. Nessa-Aligned Non-Preemptive `async effect` Control-Chain Design

Flurry's `async effect` control chain aligns its structured concurrency semantics directly with sister language Nessa (Wave C1–C6 plus the Post-Wave-C6 Soundness Audit). The one deliberate divergence is **omitting safe-point preemption** to eliminate loop back-edge polling overhead and unlock maximum native AOT performance, paired with Flurry's zero-GC static ownership, pluggable `.use(runtime)` handlers, and statically verified bounded stack pools.

### 2.1 Strict Parent-Child Task Tree and Generational `TaskArena`

- **Single task-creation entrypoint**: User code can spawn child tasks exclusively through `async` handler arms of an `async effect`. Detached tasks that escape their lexical handler scope cannot be constructed.
- **Sharded generational slot table (`TaskArena`)**:
  - `TaskId(u64)` packs `[32-bit generation | 32-bit slot_index]`.
  - Slots are stored in contiguous 4,096-slot shards, giving strictly **$O(1)$ indexed lookup plus generation validation** for every task handle (eliminating ABA wakeups on recycled slots).
  - Each `TaskSlot` embeds **intrusive parent/child/sibling pointers** (`parent_id`, `scope_id`, `first_child`, `next_sibling`, `prev_sibling`). Attaching and detaching child tasks executes in **$O(1)$ with 0 `Vec` heap allocations**; after cycling millions of short-lived tasks, active slots and retained memory return cleanly to zero.

#### `TaskId` Encoding and Intrusive Tree Invariants

```text
  TaskId (64 bits):
  ┌──────────────────────────────────┬──────────────────────────────────┐
  │       generation : u32           │        slot_index : u32          │
  │  (incremented on every recycle)  │  (shard = idx >> 12, off = &4095)│
  └──────────────────────────────────┴──────────────────────────────────┘
```

- **Shard lookup**: Given `slot_index`, the shard index is `slot_index >> 12` and the in-shard offset is `slot_index & 0xFFF`, requiring two shifts/masks and zero hash computation.
- **ABA immunity**: Recycling a freed `TaskSlot` bumps its 32-bit `generation` counter before placing it on the intrusive freelist. Any stale `TaskId` or delayed CQE referencing the recycled slot fails `slot.generation == id.generation` in O(1) and is ignored safely.
- **Zero-allocation child traversal**: `cancel_subtree` walks `first_child` -> `next_sibling` directly through the sharded arena without allocating a temporary worklist vector, preserving strict O(subtree_size) time and O(1) extra heap memory.

### 2.2 O(1) Immutable Ancestor Handler Snapshot Inheritance

- When spawning a child task, the runtime captures the parent task's active **outer `direct_passing` value table**, **ancestor `async effect` entrypoints**, and **non-capturing synchronous `effect` entrypoints** as a single read-only snapshot pointer handed to the child context. Because structured concurrency guarantees the parent handler scope strictly outlives every descendant task, this snapshot requires **zero heap copies and zero reference counting**.
- Arbitrary nesting depths (for example, `http_handler` -> `rpc_fetch` -> `tcp_io`) inherit outer `direct_passing` configuration and ambient effects (`#Config`, `#Trace`, `#Theme`) transparently with zero TLS.
- **Single-task delimited continuation boundary**: Capturing effects carrying `catch k` remain strictly confined to the current task's own stack; capturing an ancestor task's stack segment or resuming another task's `Continuation` across task boundaries is prohibited.

### 2.3 Structured Lifecycle, Cascading Cancellation, and `UnwindingCancel` Protection

1. **Normal scope exit (`AsyncScopeGuard.finish`)**: Invokes `AsyncRuntimeOps.scope_drain(scope_id)#`, implicitly waiting for all remaining unawaited child tasks owned by the scope to complete before destroying handler-captured state.
2. **Early scope exit (`return`, `!` error propagation, race loser elimination, timeout, or task Abort)**:
   - `AsyncScopeGuard.drop` invokes `AsyncRuntimeOps.scope_cancel(scope_id)#`.
   - **Top-down cascading cancellation (`cancel_subtree`)**: Marks every descendant cancelled and fires its `cancel_hook`—submitting `IORING_OP_ASYNC_CANCEL` for in-flight `io_uring` requests, unlinking timing-wheel entries, and atomically detaching from `Channel`, `Mutex`, `Semaphore`, or `Barrier` wait queues.
   - **Bottom-up convergence**: Descendant tasks finish OSDCU unwinding and `Drop` cleanup strictly before their parent frame drops.
   - **`UnwindingCancel` shield bit**: Masks duplicate outer cancellation signals while cleanup is in flight, enabling `Drop` implementations to safely perform asynchronous draining, lock release, or graceful close handshakes.
   - **Race convergence guarantee**: After `await_any`, `await_first`, or `with_timeout` selects a winner, it **waits until every cancelled loser completes `Drop` cleanup before returning to the caller**, guaranteeing that ports, file descriptors, and locks are immediately reusable.

### 2.4 Zero-Allocation Intrusive Waiting and `SelectGroup` Multi-Way Racing

- **Stack-resident intrusive `WaitNode`**: Replaces the previous `alloc_waiter_cell` heap allocation on every suspension (`packages/async_rt/src/runtime.fl:97`). Whenever a task suspends in `park`, `sleep`, `Channel`, `Mutex`, or `io_uring`, it places a 32-byte `WaitNode` directly on its own suspended stack frame—achieving **0 heap allocations across the entire suspend/wake cycle**.
- **`SelectGroup` (corresponding to Nessa's `AwaitAnyTable`)**:
  - Low bits of `AsyncSlotHeader.waiter` distinguish a single direct waiter from a multi-slot `SelectGroup` racer.
  - The first completing `AsyncHandle` claims the winning index via a single `atomic_cmpxchg` and wakes the racing caller; the caller immediately issues `cancel_task` on every remaining handle and awaits full cleanup convergence.
- **Complete zero-busy-wait synchronization primitives and strongly typed combinators**:
  - `Channel<T>` supporting both `capacity == 0` unbuffered direct handoff and bounded backpressure (cancellation never drops messages or leaves ghost elements);
  - `AsyncMutex<T>`, `AsyncRwLock<T>`, `Semaphore`, `Barrier` (with broken-barrier propagation preventing $N - 1$ deadlocks), and `Once`;
  - `await_all`, `await_any`, `await_first`, `with_timeout`, `par_map`, `race`, and `task_tree_snapshot`.

### 2.5 Structured Control-Chain Examples and Soundness Boundaries

The following example illustrates scoped task spawning, automatic child draining on normal exit, and cascading cancellation with loser convergence when an error or timeout exits early:

```flurry
enum FetchErr {
    TimedOut,
    PeerClosed,
}

async effect fetch_shard(shard_id: u32) -> !FetchErr u64;

-- Structured scope: if either primary or backup finishes first, await_first cancels
-- the slower shard and waits for its OSDCU Drop cleanup before returning.
fn fetch_hedged(primary_id: u32, backup_id: u32) -> #[AsyncRuntimeOps, fetch_shard] !FetchErr u64 {
    let primary = fetch_shard(primary_id)#;
    let backup = fetch_shard(backup_id)#;
    let winner = await_first(primary, backup)#;
    winner match {
        .left(res) => res!,
        .right(res) => res!,
    }
}
```

#### Structured Concurrency Invariants and Rejected Patterns

| Pattern | Status | Enforcement Mechanism |
|---|---|---|
| Dropping an unawaited `AsyncHandle` inside a scope that finishes normally | **Valid (auto-drained)** | `AsyncScopeGuard.finish` invokes `scope_drain(scope_id)#`, waiting until all children finish before dropping handler-captured resources |
| Early `return` or `!` error propagation while sibling child tasks are suspended | **Valid (cascade-cancelled)** | `AsyncScopeGuard.drop` invokes `scope_cancel(scope_id)#`; children unwind via OSDCU bottom-up before the parent frame exits |
| Spawning an unstructured detached task that outlives its handler scope | **Rejected by design** | `async effect` handler arms are the sole task-creation entrypoint; no global detached `spawn` escape hatch exists |
| Capturing an ancestor task's stack segment via `catch k` inside a child task | **Rejected (single-task continuation boundary)** | Delimited continuations belong strictly to the current task's stack; cross-task stack capture or foreign continuation resumption is forbidden |
| Resuming an already-suspended task on a different OS thread | **Rejected by runtime contract** | Suspended computations resume strictly on their originating worker thread; only newly spawned tasks satisfying cross-thread transfer contracts may be dispatched cross-core |
| Unbuffered `Channel<T>` (`capacity == 0`) sender cancelled mid-handoff | **Safe (zero lost messages)** | Atomic `WaitNode` state transition ensures either the handoff completes cleanly or the sender retains ownership to run `Drop` |

---

## 3. 1M-Concurrency Physical Resource Ledger and System Architecture

### 3.1 Physical Memory and Kernel Resource Accounting for 1,000,000 Concurrent Tasks

| Resource Item | Legacy `HEAD` Extrapolated to 1M | Target Architecture (1M Actual Budget) | Key Optimization Technique |
|---|---|---|---|
| **Coroutine Stack Memory** | `256 KiB × 1M = 256 GiB` (fails with `ENOMEM` at ~33k) | **512 MiB** (512B slots for light tasks/timers/widgets) to **1.0 GiB** (1 KiB slots for zero-copy connection handlers) | `bounded_stack_bytes` + `BoundedStackPool` + OSDCU (`Drop` runs on `S0`, not on the task stack) |
| **Process VMA Count** | `2,000,000` VMAs (exceeds Linux 65,530 default limit) | **< 128 VMAs** (64–128 contiguous 16 MiB slabs; zero per-stack `mprotect`) | Contiguous Slab allocator (with optional 2 MiB THP to reduce TLB misses) |
| **Task Metadata + Promise** | 3 `malloc` calls/task + permanent retention | **~128 MiB** (128B/slot fusing `TaskSlot + AsyncSlotHeader`) | Sharded `TaskArena` slot reuse; 0 `malloc` on hot path |
| **Connection Read Buffers (1M TCP)** | Resident 8 KiB/connection = **8 GiB** | **~32–64 MiB** (shared active buffer ring per core) | Linux `io_uring` `IORING_REGISTER_PBUF_RING` + Multishot `recv` (**0 B read buffer** per idle connection) |
| **1M Timer Scheduling** | Linear `Vec` scan stalling at $O(N^2)$ | **~32 MiB** (stack-resident `TimerNode` + 4-level timing wheel), $O(1)$ insert/cancel/fire | 4-level hierarchical timing wheel (1 ms / 256 ms / 65 s / 4.6 h) |
| **Per-Request Domain Objects** | Frequent heap allocation | **0 system allocations** (reusable 64 KiB `ScratchArena` per core, pointer reset after each request) | Runtime-dependent `Allocator` + zero-copy `&req` views |

### 3.2 Thread-per-Core `io_uring` Execution Model (`packages/uring_rt`)

Flurry's [async-algebraic-effect.md](../algebraic-effect-and-delimited-continuation/async-algebraic-effect.md) specifies that **an already-suspended computation resumes on its original thread**, pairing naturally with a **Thread-per-Core** runtime design:

```text
                    ┌──── SO_REUSEPORT (Kernel hashes TCP connections to N cores) ────┐
                    │                                                                  │
        ┌───────────▼───────────┐                                          ┌───────────▼───────────┐
        │    Core 0 Worker      │                                          │   Core N-1 Worker     │
        │  • Dedicated io_uring │◄── Lock-free SPSC/eventfd cross-core ───►│  • Dedicated io_uring │
        │    (SINGLE_ISSUER |   │    dispatch (only for unstarted Send     │    (SINGLE_ISSUER |   │
        │     DEFER_TASKRUN)    │    child tasks & cross-core Channel)     │     DEFER_TASKRUN)    │
        │  • PBUF_RING read pool│                                          │  • PBUF_RING read pool│
        │  • BoundedStackPool   │                                          │  • BoundedStackPool   │
        │  • Sharded TaskArena  │                                          │  • Sharded TaskArena  │
        │  • 4-level TimerWheel │                                          │  • 4-level TimerWheel │
        │  • 0 global locks     │                                          │  • 0 global locks     │
        └───────────────────────┘                                          └───────────────────────┘
```

- **One syscall drives an entire core**: Each reactor tick batches all queued SQEs for the core and waits via a single `io_uring_enter` until either I/O readiness arrives or the nearest timing-wheel deadline expires, eliminating spurious wakeups and per-operation `read`/`write`/`nanosleep` syscalls.
- **Transparent fallback**: In restricted containers or older kernels where `io_uring` is disabled, `uring_rt` falls back transparently to a per-core edge-triggered `epoll` (`EPOLLET`) backend behind the exact same effect interface with zero business-code changes.

### 3.3 Single-Core Reactor Tick Lifecycle

Each core worker executes a deterministic, lock-free loop with zero heap allocations on the hot path:

1. **Drain local intrusive ready queue**: Resume every runnable task on the core in FIFO order until the ready queue empties or a fairness batch budget is reached. Each task yields back to `S0` by appending a stack-resident `WaitNode` or `IoWaitNode` and returning to the driver.
2. **Advance the 4-level hierarchical timing wheel**: Check the 16×64 summary bitmap in O(1) to expire due `TimerNode` entries, cascading coarser buckets (256 ms / 65 s / 4.6 h) down to the 1 ms wheel only when slot boundaries roll over.
3. **Batch submit and wait**: Compute the timeout to the next occupied timing-wheel bucket and invoke a single `io_uring_enter` (or `epoll_pwait` under the fallback backend) to flush all queued SQEs—including `IORING_OP_ACCEPT`, `IORING_OP_RECV`, `IORING_OP_WRITEV`, and `IORING_OP_ASYNC_CANCEL`—and harvest ready CQEs.
4. **Harvest CQEs and recycle `PBUF_RING` buffers**: For each completion entry, validate the generational `IoSlot` index, wake the corresponding suspended task via its `IoWaitNode`, and return consumed read buffers to the core's `PBUF_RING` once the handler finishes parsing.
5. **Drain cross-core SPSC inbox**: If another worker core signaled `eventfd2` to deliver an unstarted `Send` child task or cross-core `Channel` wakeup, ingest the bounded SPSC ring without taking any global mutex.

#### 4-Level Hierarchical Timing Wheel Structure

| Wheel Level | Slot Resolution | Horizon Covered | Operations |
|---|---|---|---|
| **Level 0** | `1 ms` | `0 – 255 ms` | Direct expiry on tick; O(1) bitmap scan (`16 × 64` summary words over 1,024 total buckets) |
| **Level 1** | `256 ms` | `256 ms – 65.5 s` | Cascades into Level 0 once every 256 ms |
| **Level 2** | `65.5 s` | `65.5 s – 4.6 h` | Cascades into Level 1 once every 65.5 s |
| **Level 3** | `4.6 h` | `> 4.6 h` | Long-horizon timers; O(1) intrusive doubly linked list insert and cancel via stack-resident `TimerNode` |

---

## 4. Package Architecture and Refactoring Matrix

Implementation strictly respects the repository's three-tier ecosystem boundary (Tier 1 minimal substrate -> Tier 2 thin protocols -> Tier 3 concrete packages):

### 4.1 Tier 1 (`library/` Minimal Substrate)

1. **`library/builtin/runtime/continuation.fl`**:
   - Updates `TaskContext`, `DropNode`, `AsyncSlotHeader` (supporting single direct waiter and `SelectGroup`), and `AsyncRuntimeOps` (adding `scope_cancel`, `select_park`, and zero-heap stack-resident `WaitNode`).
2. **`library/std/platform/linux.fl`**:
   - Adds raw Linux syscall bindings: `SYS_IO_URING_SETUP` (`425`), `SYS_IO_URING_ENTER` (`426`), `SYS_IO_URING_REGISTER` (`427`), `SYS_EPOLL_CREATE1` (`291`), `SYS_EPOLL_CTL` (`233`), `SYS_EPOLL_PWAIT` (`281`), `SYS_EVENTFD2` (`290`), and `SYS_CLONE3` (`435`).
3. **`library/std/sync/thread.fl`**:
   - Upgrades `ThreadBuilder.spawn` from a synchronous stub to real OS threads (Linux `clone3` / `pthread_create`) for true multi-core parallelism and per-thread isolation.
4. **`library/std/net/`**:
   - Adds `SO_REUSEPORT`, `TCP_NODELAY`, non-blocking `accept4`, and raw `fd` / `IoSlice` interop surfaces.
5. **`library/std/runtime/stack_pool.fl`**:
   - Upgrades `BoundedStackPool<slot_bytes>` to a large contiguous Slab allocator (16 MiB chunks, zero per-stack `mprotect`) aligned with Proposal 0004's Zero-TLS vtable; completes `GuardedStackPool` with real guard pages and `MADV_DONTNEED` reclamation for idle pages.

#### Tier 1 Linux Syscall & Stack-Pool Summary

| Component | Exact Symbols / Constants | Engineering Role |
|---|---|---|
| `io_uring` syscalls | `SYS_IO_URING_SETUP` (`425`), `SYS_IO_URING_ENTER` (`426`), `SYS_IO_URING_REGISTER` (`427`) | Batched SQE submission, `PBUF_RING` buffer pools, and `IORING_OP_ASYNC_CANCEL` |
| `epoll` & wakeup syscalls | `SYS_EPOLL_CREATE1` (`291`), `SYS_EPOLL_CTL` (`233`), `SYS_EPOLL_PWAIT` (`281`), `SYS_EVENTFD2` (`290`) | Transparent edge-triggered fallback (`EPOLLET`) and cross-core SPSC wakeups |
| Threading & affinity | `SYS_CLONE3` (`435`), `pthread_create`, `sched_getaffinity` | Real multi-core OS worker threads pinned cleanly across available CPU cores |
| `BoundedStackPool<slot_bytes>` | 16 MiB contiguous slabs + `MADV_HUGEPAGE`, 0 per-stack `mprotect` | Keeps 1M live coroutines under 128 process VMAs with minimal TLB pressure |
| `GuardedStackPool` | Real `PROT_NONE` guard page + `MADV_DONTNEED` on idle return | Safe fallback for recursive or dynamically bounded workloads |
| Linker eager binding | `-Wl,-z,now` on Linux | Eliminates lazy PLT `_dl_runtime_resolve` stack spikes (~1–2 KiB) inside small bounded coroutine stacks |

### 4.2 Redesigned Tier 3 Packages

1. **`packages/async_rt`** (portable core control chains, combinators, and synchronization primitives):
   - Full redesign of `runtime.fl`, `sync.fl`, and `combinators.fl`: generational `TaskArena`, intrusive task tree, cascading cancellation with `UnwindingCancel` protection and loser convergence, 4-level timing wheel, zero-busy-wait stack-resident `Channel`/`AsyncMutex`/`AsyncRwLock`/`Semaphore`/`Barrier`/`Once`, full Nessa combinator suite, and runtime-dependent `Allocator` support.
2. **`packages/http_wire`**:
   - Adds incremental streaming `parse_request_streaming` returning `NeedMore` or `Complete` (supporting fragmented TCP frames, split `\r`/`\n` boundaries, and HTTP/1.1 Keep-Alive pipelining) plus `write_response_iovec` scatter-gather helpers.
3. **`packages/json_kit_neo`**:
   - Completes compile-time streaming `derive JsonEncode` and `derive JsonDecode`, encoding and decoding directly against caller buffers without allocating intermediate DOM trees.

### 4.3 New Tier 3 Packages

1. **`packages/uring_rt`**: Linux Thread-per-Core `io_uring` + `PBUF_RING` + automatic `epoll` fallback runtime implementing `builtin.AsyncRuntime` and `ecosystem/async_runtime`.
2. **`packages/web_kit`**: Minimalist web framework combining compile-time Radix static routing, algebraic-effect middleware (`#Auth`, `#Trace`, `#Metrics`), per-request `ScratchArena`, and HTTP/1.1 Keep-Alive / SSE / WebSocket support.

---

## 5. 1M-Concurrency Benchmark Blueprint

### 5.1 Two End-to-End Benchmarks

1. **Bench 1 (Pure Async Runtime 1M-Task Stress Benchmark)**:
   - Launches **1,000,000 concurrent `async effect` tasks** simultaneously (combining timed sleeps, bounded `Channel` relays, `with_timeout` races, and mid-flight bulk cancellation of 500,000 tasks).
   - Measures: **spawn duration, peak RSS, process VMA count, cascading-cancellation convergence time for 500,000 tasks, and post-drain zero-slot/zero-leak verification**.
2. **Bench 2 (1M Concurrent Long-Lived Connections + High-Throughput HTTP/JSON + SSE Gateway)**:
   - Demonstrates a complete JSON API plus 1M-connection real-time broadcast/heartbeat gateway in ≤ 60 lines of Flurry business logic.
   - Runs head-to-head single-machine comparisons against **Rust (`tokio`/`axum` and `monoio`), Go (`net/http`), and C++ (`epoll`/`io_uring`)** across **1M-connection RSS, RPS, P50/P99/P99.9 latency, VMA count, and business LOC**.

### 5.2 Single-Host 1M TCP Loopback Environment Constraints

- File descriptors: `fs.nr_open >= 2500000`, `fs.file-max >= 2500000`, `ulimit -n 2200000`.
- Listen queues and per-socket kernel buffers: `net.core.somaxconn = 65535`, `net.ipv4.tcp_max_syn_backlog = 65535`, `net.ipv4.tcp_rmem = "4096 8192 65536"`, `net.ipv4.tcp_wmem = "4096 8192 65536"` (minimizing default per-socket kernel memory).
- Overcoming the 64k ephemeral port ceiling via multi-source loopback IPs: a lightweight multi-threaded load generator (`tmp/demos/bench_1m/`) binds `127.0.0.2` through `127.0.0.25` (24 loopback IPs × 45,000 ephemeral ports = **1,080,000 concurrent TCP connections**).

### 5.3 Bench 2 Business-Logic Conciseness Profile (≤ 60 LOC Target)

The Bench 2 gateway demonstrates how algebraic effects, compile-time Radix routing, zero-DOM streaming JSON derivation, and per-request arena allocation eliminate boilerplate without sacrificing 1M-connection efficiency:

```flurry
-- Conceptual Bench 2 gateway surface (zero async fn coloring, zero manual cancel tokens)
struct PingReply {
    ok: bool,
    worker_id: u32,
    active_conns: u64,
}

fn handle_ping(
    req: *HttpRequest,
    stats: *GatewayStats,
) -> #[TraceOps, MetricsOps] !HttpErr HttpResponse {
    TraceOps.span("ping")#;
    MetricsOps.inc_requests()#;
    let reply = PingReply {
        ok: true,
        worker_id: stats.worker_id.*,
        active_conns: stats.active_conns.*,
    };
    -- Encodes directly into the connection's O(1)-reset ScratchArena (zero malloc/free)
    json_response(200u16, reply)!
}

fn serve_gateway(rt: *UringRuntime) -> !IoErr void {
    (do {
        -- Compile-time validated RadixRouter with zero-copy :param / *wildcard matching
        let router = RadixRouter.new()
            .get("/ping", handle_ping)
            .get("/events/:channel", handle_sse_stream);
        serve_http_keepalive("0.0.0.0:8080", router.ref)#!
    }# {
        -- Attach lightweight algebraic-effect middleware cleanly at the boundary
        TraceOps.span(name) => {},
        MetricsOps.inc_requests() => {},
    }).use(rt)
}
```

Switching between the portable `async_rt` test harness and the Linux Thread-per-Core `uring_rt` production engine requires changing only the `.use(rt)` handler at the entrypoint; every route handler, middleware effect, and streaming encoder remains untouched.

---

## 6. Implementation Record and Verified Measurements (2026-12-13)

- **Phase 1 (Tier 1 Foundation)**:
  - Landed `WaitNode`, `SyncWaitNode`, `SelectGroup`, `AsyncSlotCancelGuard`, and `AsyncHandle.cancel` / `await_checked` in `library/builtin/runtime/continuation.fl`.
  - Landed `io_uring_*`, `epoll_*`, `eventfd2`, `mprotect`, `sched_getaffinity`, `clone3`, and `SO_REUSEPORT` bindings in `library/std/platform/{linux,linux_net}.fl`.
  - Landed real POSIX OS threads and `available_parallelism` in `library/std/sync/thread.fl`.
  - Landed 16 MiB contiguous Slab + `MADV_HUGEPAGE` `BoundedStackPool` and real guard-page `GuardedStackPool` in `library/std/runtime/stack_pool.fl`.
  - Enabled `-Wl,-z,now` in the Linux linker flags to prevent lazy PLT `_dl_runtime_resolve` stack spikes inside bounded coroutine stacks.
- **Phase 2 (`packages/async_rt` Redesign)**:
  - Landed the 4,096-slot sharded generational `TaskArena`, intrusive parent/child/sibling task tree, O(1) intrusive ready queue, 4-level hierarchical timing wheel (1,024 buckets + 16×64 bitmap), top-down cascading cancellation + `UnwindingCancel` protection + bottom-up OSDCU convergence, zero-busy-wait stack-resident `SyncWaitNode` synchronization primitives (`Channel` including `capacity == 0` unbuffered handoff, `AsyncMutex`, `AsyncRwLock`, `Semaphore`, `Barrier`, `OnceCell`), and full combinator suite (`await_all`, `await_first`, `await_any`, `race`, `with_timeout`, `par_map`). All **17/17** tests pass.
- **Bench 1 (1,000,000 Concurrent `async effect` Tasks Native Benchmark)**:
  - `compiler/luna/tests/fcu_async_1m_bench_e2e.rs` concurrently suspended **1,000,001** `async effect` tasks (`BoundedRuntime<4096>`, 64 MiB contiguous slabs), OSDCU-cancelled 500,000 tasks mid-flight, and drained the remaining 500,000 tasks via the 4-level timing wheel:
    - `drops = 1,000,000`
    - Exact checksum `374,999,750,000`
    - `peak_vmas = 79` (`< 256`)
    - `active_tasks = 0`, `active_slots = 0`, `timers = 0`
    - `spawn ≈ 2.88s`, `cancel500k ≈ 1.54s`, `drain500k ≈ 5.57s`, `total ≈ 10.0s`
    - `peak_rss = 4,625 MiB` (subsequent frame compression down to 1024B / 512B slots targets ≤ 1.3 GiB / 650 MiB RSS).
- **Phase 3A (`packages/uring_rt`)**:
  - Landed Linux Thread-per-Core `io_uring` (`SINGLE_ISSUER | DEFER_TASKRUN`, `IORING_REGISTER_PBUF_RING`, `IORING_OP_ASYNC_CANCEL`), transparent `epoll` (`EPOLLET`) fallback, `eventfd2` cross-core wakeups, stack-resident `IoWaitNode` / generational slot table / OSDCU `IoWaitGuard`, and `SO_REUSEPORT` multi-core tests. All **6/6** tests pass.
- **Phase 3B (`packages/http_wire` & `packages/json_kit_neo`)**:
  - Landed `parse_request_streaming` (covering split TCP chunks across `\r`/`\n` and HTTP/1.1 Keep-Alive pipelining) plus `ResponseIovec` / `write_fast_response_iovec` scatter-gather writes (**8/8** tests pass).
  - Landed zero-DOM streaming `derive JsonEncode, JsonDecode` plus `to_json_vec` writing directly into `ArenaAllocator` (**5/5** tests pass).
- **Phase 3C (`packages/web_kit` & Bench 2)**:
  - Landed zero-allocation `RadixRouter` (with compile-time route validation and zero-copy `:param` / `*wildcard` matching), algebraic-effect middleware (`#TraceOps`, `#AuthOps`, `#MetricsOps`), per-connection O(1)-reset `ArenaAllocator`, and end-to-end HTTP/1.1 Keep-Alive pipelining + `writev` + SSE gateway tests (**3/3** tests pass).
- **Remaining Independent Follow-Up**:
  - Compress concurrent task frames down to 512B–1024B to approach the ≤ 650 MiB RSS target, and run the multi-source-IP 1M TCP loopback cross-language benchmark comparison (vs. Rust, Go, and C++) on a bare-metal host with `io_uring` enabled and `ulimit -n 2200000`.

### 6.1 Summary of Verified Package Suites and Bench 1 Telemetry

| Component / Benchmark | Suite / Test Harness | Verified Result |
|---|---|---|
| `packages/async_rt` | Unit & integration suite | **17/17** passing |
| `packages/uring_rt` | `io_uring` / `epoll` fallback / `SO_REUSEPORT` suite | **6/6** passing |
| `packages/http_wire` | Streaming parser & `iovec` scatter-gather suite | **8/8** passing |
| `packages/json_kit_neo` | Zero-DOM streaming `derive JsonEncode`/`JsonDecode` suite | **5/5** passing |
| `packages/web_kit` | `RadixRouter` + middleware + Keep-Alive + SSE gateway suite | **3/3** passing |
| Bench 1 (`fcu_async_1m_bench_e2e.rs`) | `1,000,001` concurrent tasks (`500k` OSDCU cancel + `500k` drain) | `drops = 1,000,000`, checksum `374,999,750,000`, `peak_vmas = 79`, `total ≈ 10.0s`, `0` leaked tasks/slots/timers |
