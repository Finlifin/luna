# Proposal 0015 — Flurry Memory and Concurrency Model

**Languages** · English · [简体中文](../../i18n/zh-CN/docs/proposal/0015-memory-and-concurrency-model.md)

**Discussion draft v0.1 · 2026-12-28**

This draft covers ordinary host memory, threads, and structured asynchronous tasks at runtime. Section 1 summarizes existing commitments. The remaining sections propose rules and test cases for review. They carry no approval or implementation claim.

A parent gives two children separate halves of a buffer to fill. It awaits the left child, then times out and cancels the right child. **When may the parent read the left half? When may it return the entire buffer to the allocator?**

The first answer depends on visibility of the left child's writes and whether the right child can touch the same storage. The second also depends on whether cleanup or outstanding I/O can still access the buffer. We can answer both questions from the same execution trace.

## 1. Existing commitments

| Source | Boundary |
|---|---|
| [Pointers](../resource-management/pointers.md), [memory views](../resource-management/memory-views.md), [moves and initialization](../resource-management/moves-and-initialization.md) | Sequential aliases are legal. Copying a `*T` copies only the handle. Writing changes contents, moving out changes initialization, and ending a storage generation invalidates the old target. Reusing the address cannot revive an old pointer. |
| [Memory effects](../resource-management/memory-effects.md), [reachability](../resource-management/reachability.md) | `read`, `write`, `move`, `kill`, `connect`, and `system` describe behavior. Views name regions. Access permissions, liveness, and dependencies require separate checks. |
| [Trait contracts](../traits/declarations.md), [coherence](../traits/coherence.md), [bindings](../resource-management/bindings.md) | `std.sync.Send` governs transfer across threads and `std.sync.Sync` governs shared access across threads. Both are `unsafe trait` contracts. Ordinary `*T` has explicit negative implementations. Immutable `static` requires `Sync`. Raw `static var` access requires `unsafe`. |
| [Async effects](../algebraic-effect-and-delimited-continuation/async-algebraic-effect.md), [effect ABI](../algebraic-effect-and-delimited-continuation/effect-abi.md) | An `async effect` request registers child work immediately. The installation scope owns completion. Dropping a `Future` leaves the child running. Tasks yield cooperatively and suspended computations resume on their original thread. Resumption and abandonment compete for one right. |
| [Runtime purity](../resource-management/runtime-purity.md), [BitVec](../program-synthesis/bitvec-algebra.md) | Atomic operations, synchronization, and volatile accesses fall under P0. A partial bit update may read and modify an entire storage unit. Comptime value references remain outside the runtime pointer model. |

## 2. Conditions for a memory access

Identify the target by `(storage instance, generation, region)`. A region may be a field, an element interval, or a shared storage unit specified by the layout. This semantic identity requires no extra fields in machine pointers. Each access must pass three checks.

1. **Target validity.** The generation is live. Layout, alignment, and permissions support the operation. A read requires initialization. A write can initialize an empty slot. Overwriting a live value must discharge its cleanup obligations first. Holding stale pointer bits and accessing the target are separate operations.
2. **Resource use.** Moving out empties the source and transfers dependencies and cleanup obligations with the value. Moving a container leaves its backing allocation alive. `connect` records dependencies without transferring ownership. Count actual accesses on destructor, error, and cancellation paths.
3. **Compatibility with other accesses.** Two accesses conflict when they overlap in the same storage generation and at least one writes, moves out, or ends the lifetime of the overlapping region. Freeing an allocation conflicts with access to any element. Changes that invalidate interior views also require checking their layout stability dependencies.

Use the footprint specified by the language. Two independent array elements support concurrent writes. Logically separate bit fields conflict when both updates read and modify the same storage unit. A backend widening an access must preserve the legality of concurrent accesses to independent storage.

**Proposed data race rule.** Conflicting events on different threads race when neither happens before the other under Section 3, unless both are atomic accesses to the same atomic object with identical range and width. Destruction and reclamation of an atomic object must be ordered with all accesses. Switching between ordinary and atomic access requires exclusive control of the storage and compliance with initialization and representation rules.

**Safety goal.** Assuming external contracts hold, every allowed execution of a `safe` program is data-race-free. Static checking may rely on established separation, ownership transfer, or a synchronization interface. When none suffices, reject the affected safe boundary and identify the conflicting regions and missing evidence. The same obligations fall on the author of `unsafe` code. A `verified` implementation can supply stronger evidence. Section 7 leaves the consequences of a violation open.

## 3. Which writes become visible

Record two relations for a particular execution. **Sequenced-before** `sb` orders evaluations, including implicit cleanup, according to language rules and the actual order of task segments on each thread. **Synchronizes-with** `sw` connects a publication to its matching observation. **Happens-before** `hb = (sb ∪ sw)⁺` is their transitive closure and must be acyclic.

| Publication | Matching observation |
|---|---|
| Publication of inputs and environment for a new thread or child task | Start of that work |
| Thread termination | Return from a join confirming that thread has terminated |
| Publication of a child result, including an error result | Delivery by the corresponding `.await`, including the already-ready path |
| Completion of all cleanup for a child | Its owning scope confirms the child has drained |
| Mutex release | Next successful acquisition in that mutex's handoff order |
| Handoff of a channel message | Receipt of that particular message |
| Atomic release write | Acquire read that reads from that write, extended in Section 5 |

Only matching operations supply these edges. A `system()` summary identifies no receiver and supplies no global barrier. Result delivery covers events preceding result publication. Relying on later cleanup requires a separate observation of its completion.

For each storage unit it covers, an ordinary read observes the last valid write that happens before it, including initialization. Absence of a valid write is an uninitialized access. Race freedom orders the relevant ordinary writes. Wall-clock time across threads, sleep, polling counts, failed lock attempts, and merely requesting cancellation cannot establish completion. Registering siblings in succession gives no ordering between their bodies.

The goal for race-free programs using only ordinary memory, sequentially consistent atomics, and the high-level synchronization above is that every observable outcome admits a serial interleaving preserving thread order and synchronization. Scheduling can still change results. For example, another thread may update a counter between a read and a write protected by separate lock acquisitions.

## 4. Checks at concurrency boundaries

| Situation | Obligations for callers and implementations |
|---|---|
| Interleaving on one thread | Other tasks can change shared state during suspension. Recheck content, initialization, and layout facts subject to interference. A live pointer alone cannot validate a previously observed length. |
| Dispatching new work to another thread | Require `Send` for transferred arguments, closure environments, and results sent back. A target retained on the original thread and shared through a controlled interface requires `Sync`. Thread affinity also constrains destruction after cancellation. |
| Sharing a handler or dependency environment | Check inherited handlers, direct passing values, runtime-dependent allocators, and their lifetimes individually. A read-only table can point to mutable objects. Even when the container stores no allocator field, a remote `Drop` must be able to invoke the correct allocator instance legally. |
| Partitioning storage for parallel access | The abstraction must establish disjoint subregions, stable parent structure, legal cross-thread handles, and protection against reclamation or reallocation until the children finish. Proving `separated` alone cannot confer `Send` on `*T` or `Slice<T>`. |

A scope bounds the lifetime of dependencies. Mutual exclusion needs a separate guarantee. A runtime that can dispatch new work remotely must establish the cross-thread contract before dispatch. A runtime guaranteeing local execution can accept thread-bound captures.

**Completion, cancellation, and reclamation.** Waiter registration and completion publication must agree at one indivisible decision. The waiter either observes the result or is registered for wakeup. Each suspension can be resumed or abandoned at most once, even when completion races cancellation. The receiver or intermediate slot owns a transferred affine payload. The sender retains it until transfer. Each path must deliver or clean it up exactly once.

Normal scope exit waits for remaining children. Early exit requests cancellation and waits for cleanup before destroying the environment. If external I/O may still write a region, reclamation also requires confirmation that such access has stopped. Cancellation leaves committed writes in place. Cooperative scheduling gives no bounded cancellation latency for a task that never yields.

Return to the buffer example. Assume the partition contract holds, the left child's success guarantees full initialization of its region, and even the right child's cleanup only touches the right half. The parent can read the left half on receiving that success. After the timeout, it must wait for cleanup and outstanding accesses and ensure neither region can be accessed again by the children before freeing the allocation. Only live elements of a partially initialized right half require cleanup.

## 5. Proposed minimum atomic rules

Each atomic object has a total modification order `mo` starting at initialization and respecting `hb` between its writes. Every atomic read identifies the write it reads from (`rf`). Equal values alone cannot identify that write. Write `src(R)` for the source write of read R. The following four coherence rules apply to events on the same object.

| Happens-before relation | Constraint on modification order |
|---|---|
| Write W₁ before write W₂ | W₁ precedes W₂ |
| Write W before read R | `src(R)` is W or a later write |
| Read R before write W | `src(R)` strictly precedes W |
| Read R₁ before read R₂ | `src(R₂)` is no earlier than `src(R₁)` |

An atomic read-modify-write reads its immediate predecessor in `mo` and contributes one modification.

| Ordering | Proposed guarantee |
|---|---|
| `.relaxed` | Atomicity and coherence for this object. On its own it publishes no neighboring ordinary data. |
| `.release` / `.acquire` | Publish earlier accesses for observation by later accesses after acquisition. The acquire must read from that release or from a contiguous chain of atomic read-modify-writes immediately following it. A plain atomic store breaks the chain. |
| `.acq_rel` | Acquire on the read side and release on the write side of a read-modify-write. |
| `.seq_cst` | In addition to applicable acquire and release guarantees, all such operations share a total order compatible with `hb` and per-object modification orders. When all accesses use this ordering, reads see the latest write in that order. |
| `.consume` | Treat as `.acquire` in this draft. Dependency ordering remains open. |

An atomic load accepts relaxed, consume, acquire, or seq_cst. A store accepts relaxed, release, or seq_cst. Successful compare-exchange is a read-modify-write. Failure only reads, and the weak form may fail spuriously. We propose limiting failure ordering to the **read side** of success. A release success therefore permits only relaxed failure. Failure ordering cannot include release semantics.

**Implementation difference.** The [current atomic library](../../library/builtin/atomics.fl) maps consume and acquire to the same backend tag. Its `validate_cmpxchg_orders` compares a single rank for success and failure, admitting release success with acquire failure. Adopting this proposal would reject that combination.

`volatile` preserves specified access behavior without providing inter-thread synchronization. A `compiler_fence` alone also publishes nothing across threads. An atomic pointer load guarantees atomicity of the pointer value. Dereference still requires evidence that the target remains live. No universal lock-free width guarantee is proposed.

## 6. Small execution tests

These traces introduce no Flurry syntax. Each row starts independently with zero-initialized variables and no additional synchronization between threads. Read each thread's actions from left to right.

| Case | Thread A | Thread B | Expected outcome |
|---|---|---|---|
| Publication | Ordinary write `x=42` → release store `ready=1` | Acquire load sees `ready=1` → ordinary read of `x` | Only 42. Write, release, acquire, and read form an `hb` chain. |
| Missing publication | Same, flag store relaxed | Same, flag load relaxed | Taking the branch that reads `x` races. Zero is not a permissible stale result. |
| Independent atomics | Relaxed store `x=1` → relaxed load of `y` | Relaxed store `y=1` → relaxed load of `x` | Both loads may return 0. |
| Sequential consistency | Repeat A with seq_cst throughout | Repeat B with seq_cst throughout | Two zeros would require a cycle in the total order and are forbidden. |
| Reclamation | Load an atomic pointer, pause, then read its target | Replace the pointer and free the old target | Even seq_cst pointer operations leave the old target without lifetime protection. |

## 7. Decisions for review

1. **Consequences of a data race.** Treat races as contract violations. May optimizers assume every racing path unreachable, or should the consequences be confined to the affected accesses? This affects `unsafe`, FFI, and backend optimizations. Introduce no new optimization assumptions pending that decision.
2. **Safe parallel partitioning.** Start with scoped, transferable library handles for exclusive subregions. Should the compiler also construct such handles automatically from views and effects? Both approaches retain negative implementations for raw pointers.
3. **Precision of weak memory orders.** Should the consume and compare-exchange rules in Section 5 stand? A complete model still needs rules for mixed orders, fence pairing, and preventing cycles that justify values from thin air. The current rules cannot decide every weak-memory program.
4. **Access across suspension.** Retain only facts shown to survive interference. How should runtimes and handlers describe schedulable work, writable regions, and cleanup completion so suspension can preserve unrelated local facts?

Device memory, cross-device synchronization scopes, pointer provenance across integer round trips, transactional retries, and fairness remain separate topics. This proposal assigns no execution semantics to `atomic fn` or transaction blocks.
