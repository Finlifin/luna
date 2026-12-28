# Asynchronous Effects and Structured Concurrency

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/algebraic-effect-and-delimited-continuation/async-algebraic-effect.md)

## Overview

Asynchronous effects decouple *submitting* work from *waiting* for its result. When a computation requests an `async effect`, the installed `async` handler arm runs as a structured child task on its own execution stack, and the request site immediately receives a `Future`. The caller can submit additional requests or perform local work, then `.await` each `Future` only when its value is actually needed.

In Flurry, the caller explicitly selects the runtime instance via `.use(runtime)`. The runtime schedules child tasks, delivers completion notifications, and supplies execution stacks; underneath, suspension at `.await` and resumption on completion are driven by the same typed algebraic effect and delimited continuation protocol described in this chapter.

## Syntax

```text
algebraic_effect -> async? inline? effect id(parameter*) (-> result)? clauses?
async_pattern -> async pattern
effect_handle -> expr# { case_arm* }
async_await -> expr.await
handler_application -> expr.use(expr)
```

An `async effect` declaration pairs with an `async` handler arm (`async op(args) => ...`). Postfix `.await` is a protocol-wired operation on `Future` values. In this chapter, `.use(runtime)` installs an explicit runtime instance that encapsulates and supplies both task scheduling and stack pool storage.

## Formal Specification

### Requesting Spawns Structured Child Work

When an `async effect` declares completion result type `Y`:

1. **Immediate `Future` delivery**: Performing `op(args)#` registers a child task with the installed runtime and immediately returns a `Future` representing that child task's eventual `Y`. The concrete `Future` representation is defined by the runtime protocol rather than a single rigid compiler-hardcoded struct layout.
2. **Eager task registration**: Work is registered at the moment `op(args)#` is performed—not deferred until `.await` is first called.
3. **Dropping an unawaited `Future` does not auto-cancel**: Discarding a `Future` handle without calling `.await` does not automatically cancel the spawned child task. Ownership of the child task's lifetime remains bound to the enclosing structured handler installation scope, which is responsible for awaiting or cancelling all of its children before exiting.
4. **Execution stack separation**: Each `async` handler arm executes on a child task stack supplied by the runtime's stack pool. Synchronous direct handler arms execute in the current task without spawning an async child task; physical stack switching for synchronous explicit continuation capture is managed separately by the delimited control backend.

### Waiting (`.await`)

Evaluating `future.await` follows a two-path protocol:

- **Ready fast path**: First inspect the result slot. If the child task has already completed, deliver `Y` immediately according to the result's ownership contract without suspending.
- **Typed suspension path**: If the child task is not yet complete, yield the current computation through the resumable effect installed by the runtime. When the child task finishes, the completion event transitions that single-shot resumption right into the runnable queue so the scheduler resumes it.
- **Result ownership and single-shot waiting**: Whether a given `Future` type may be awaited more than once is governed by its result-delivery protocol; a move-only (`Once`) result `Y` can never be implicitly duplicated across multiple `.await` calls. Likewise, `Future` never grants permission to clone or multi-shot-resume its waiting continuation.

### Structured Scope Ownership and Resource Safety

Every handler installation containing `async` arms acts as a **structured concurrency scope** owning every child task spawned by its arms:

| Scope exit path | Required behavior before leaving the handler scope |
|---|---|
| Normal completion of handled body | Wait for all still-running child tasks owned by this scope to complete (including tasks whose `Future` handles were dropped unawaited) before destroying handler-captured resources |
| Early exit (error propagation, `return`, `break`, `continue`, or outer abandonment) | Issue cancellation to all still-running child tasks owned by this scope, wait for their cancellation and cleanup to finish, and only then release the handler environment they depend on |

Additional ownership and pool invariants:

- **Per-scope responsibility**: One runtime instance may serve many nested or sequential handler scopes. The fact that `runtime` itself remains alive does not absolve an inner handler scope from awaiting/cancelling and cleaning up its own child tasks before exiting.
- **Encapsulated stack pool with distinct identities**: A runtime may encapsulate a stack pool internally and supply execution stacks automatically whenever `.use(runtime)` is installed, freeing callers from passing a separate pool. Even so, the runtime's *scheduling identity* and the stack pool's *storage identity* remain logically separate. Every backing pool and its storage must stay valid until all child tasks, suspended stacks, and cleanups referencing that pool have completely finished—finishing `.await` alone does not permit freeing a stack segment still held by a live continuation.
- **Handler environment concurrency safety**: Captured state inside an `async` handler arm may be accessed by multiple concurrently spawned child tasks. Sharing, copying, ownership transfer, or serialization of captured values must satisfy their actual Flurry resource and concurrency contracts. Spawning child tasks from the same handler never authorizes duplicating `Once` resources or performing unsynchronized conflicting writes.

### Interaction Between Async Handler Scopes, Errors, and Cancellation

| Scenario | Behavior of child tasks | What the caller observes |
|---|---|---|
| Body finishes normally; all `Future`s awaited | All children already completed | Body result returned immediately after scope cleanup |
| Body finishes normally; some `Future`s dropped unawaited | Enclosing scope waits for remaining children to finish before exiting | Body result returned only after all child tasks complete and clean up |
| Body exits early via `!` error propagation or `return` | Enclosing scope cancels all live children and waits for their cleanups | Original error or early return value delivered after child drain |
| Child task itself returns `!E Y` | Child task finishes normally with error-qualified value `!E Y` | Caller receives `!E Y` from `future.await` and handles it via `!` or `! { ... }` |
| Outer enclosing scope cancels the parent task | Cancellation cascades down through nested async handler scopes | Every child runs cleanup at its cancellation/suspension boundary; no orphan tasks survive |

### Cooperative Scheduling and Cancellation Boundaries

- **Typed cooperative yield points**: Scheduling is cooperative—a task yields control only at typed effect suspension points (such as `.await` or explicit runtime effects).
- **Same-thread resumption vs. task placement**: An already-suspended computation resumes on its original thread. Placing a *new* child task onto another worker thread is permitted only when the task's arguments and captured environment satisfy Flurry's ordinary cross-thread transfer contracts.
- **Unified ownership of completion, waiting, and cancellation**: Completion publication, waiter registration, and task cancellation contend for the same single-shot resumption right:
  - Cancelling a *currently running* child task marks the cancellation request; the task executes its exit and cleanup at the next legal cancellation/control point.
  - Cancelling an *already suspended* child task hands its waiting continuation directly to the abandonment protocol.
  - Neither cancellation path may skip resource destructors (`Drop`) or unwind cleanup.

## Common Examples

### Submitting Two Asynchronous Requests Before Awaiting Either

In the following usage snippets, `runtime` is a pre-constructed runtime instance that encapsulates a stack pool and implements the async task, `Future`, `.await`, and suspension protocols, wired into the computation via `.use(runtime)`.

```flurry
async effect double(value: u32) -> u32;

test submit_two_then_await {
    let total = (do {
        let first = double(20u32)#;
        let second = double(1u32)#;
        println("submitted");
        let left = first.await;
        let right = second.await;
        left + right
    }# {
        async double(value) => value * 2u32,
    }).use(runtime);

    println("{}", total);
}
```

This produces `42`. Both `double(20u32)#` and `double(1u32)#` are submitted before `first.await` executes. The exact scheduling order and thread placement are chosen by `runtime`: the source code does not assume which worker thread runs either task or that `first` finishes before `second`.

### Nested Async Scopes Sharing One Runtime Instance

One runtime instance can serve multiple nested or sibling handler scopes concurrently. Each scope owns *only* the child tasks spawned by its own `async` handler arms and must wait for or cancel them before leaving that scope:

```flurry
async effect compute_outer(x: u32) -> u32;
async effect compute_inner(x: u32) -> u32;

test nested_scopes_one_runtime {
    let total = (do {
        let outer_future = compute_outer(10u32)#;
        let inner_sum = (do {
            let a = compute_inner(3u32)#;
            let b = compute_inner(4u32)#;
            a.await + b.await
        }# {
            async compute_inner(x) => x * 2u32,
        }).use(runtime);
        outer_future.await + inner_sum
    }# {
        async compute_outer(x) => x + 1u32,
    }).use(runtime);

    println("{}", total);
}
```

This prints `25` (`11 + (6 + 8)`). Even though both scopes install the same `runtime`, the inner scope drains all `compute_inner` tasks before returning `inner_sum`, while `outer_future` continues belonging to the outer scope until the outer scope completes.

### Asynchronous Result Carrying an Error-Qualified Type

```flurry
enum DivideErr {
    Zero,
}

async effect divide(numerator: u32, denominator: u32) -> !DivideErr u32;

test async_error_result {
    let value = (do {
        let pending = divide(12u32, 0u32)#;
        let completed = pending.await;
        completed! {
            .Zero => 0u32,
        }
    }# {
        async divide(numerator, denominator) => {
            if denominator == 0u32 {
                error DivideErr.Zero
            } else {
                numerator / denominator
            }
        },
    }).use(runtime);

    println("{}", value);
}
```

This prints `0`. Calling `pending.await` yields a value of type `!DivideErr u32`, and standard error elimination (`! { .Zero => 0u32, }`) runs afterward. Errors remain ordinary tagged return values inside the completed result rather than becoming a separate continuation control signal.

### Unawaited Work Still Completes Inside Its Structured Scope

```flurry
async effect report(value: u32);

test structured_scope_waits_unawaited {
    (do {
        let pending = report(7u32)#;
        let _ = pending;
        println("body end");
    }# {
        async report(value) => println("report: {}", value),
    }).use(runtime);

    println("scope end");
}
```

Dropping `pending` does **not** cancel `report(7u32)`. The enclosing handler scope waits for `report(7u32)` to finish and cleans up before exiting, so `scope end` is guaranteed to print only after `report: 7` has completed. The relative order between `body end` and `report: 7` is not fixed by the language.

### Early Error Exit Triggers Structured Cancellation of Sibling Tasks

When a body spawns multiple asynchronous child tasks and then exits early via error propagation (`!`), the enclosing structured handler scope cancels any still-running sibling child tasks and waits for their cleanup before releasing shared handler resources:

```flurry
enum FetchErr {
    TimedOut,
}

async effect fetch_part(id: u32) -> !FetchErr u32;

fn load_both() -> #[fetch_part] !FetchErr u32 {
    let first = fetch_part(1u32)#;
    let second = fetch_part(2u32)#;
    let a = first.await!;
    let b = second.await!;
    a + b
}

test structured_cancel_on_error {
    let outcome = (load_both()# {
        async fetch_part(id) => {
            if id == 1u32 {
                error FetchErr.TimedOut
            } else {
                100u32
            }
        },
    }).use(runtime);

    let total = outcome! {
        .TimedOut => 0u32,
    };
    println("{}", total);
}
```

This prints `0`. As soon as `first.await!` propagates `FetchErr.TimedOut` out of `load_both`, `second` is not leaked as a detached background task: the structured handler scope cancels `second` (if still running), waits for its cleanup to finish, and only then destroys the handler environment and delivers `error FetchErr.TimedOut`.

### Synchronous Calculation Inside an `async` Test/Mock Handler

In the first example, the handler arm `async double(value) => value * 2u32` performs a purely synchronous multiplication—a common pattern in unit tests and mocks. Writing `async` on the arm is still mandatory: it preserves child-task scope ownership and the `Future` delivery contract required by `async effect double`.

```flurry
-- Rejected: omitting `async` on a handler arm for an `async effect` is a category mismatch,
-- not an automatic wrapper producing an already-completed Future.
fn mismatch_sync_arm_rejected() -> u32 {
    (do {
        let f = double(21u32)#;
        f.await
    }# {
        double(value) => value * 2u32,
    }).use(runtime)
}
```

Omitting `async` is a static category mismatch rather than an implicit conversion into a ready `Future`.

### Rejected Cases Summary

In addition to omitting `async` on a handler arm, two other static errors protect structured async soundness:

```flurry
-- Rejected 1: awaiting a Future whose result is move-only (Once) twice.
struct Handle {}

async effect open_handle() -> Handle;

fn double_await_once_rejected() -> #[open_handle] (Handle, Handle) {
    let pending = open_handle()#;
    let first = pending.await;
    -- Rejected: Handle is Once (not Copy); protocol cannot duplicate it on a second await.
    let second = pending.await;
    (first, second)
}

-- Rejected 2: spawning concurrent child tasks that mutate a non-synchronized
-- captured local without a valid shared/serial concurrency contract.
```

## Key Differences from Rust, Zig, C, and C++

- **Rust `async` blocks and `Future` polling**: A Rust `async` expression constructs a lazy state-machine `Future` whose execution progresses only when polled by an executor. In Flurry, performing an `async effect` registers child work immediately under the enclosing handler scope, while the `.await` protocol handles synchronization and suspension. See [Rust async blocks](https://doc.rust-lang.org/reference/expressions/block-expr.html#async-blocks).
- **C and C++**: C and C++ express asynchronous work via callbacks, OS threads, or coroutine libraries, none of which automatically ties spawned work to a lexically scoped handler installation with structured scope-exit waiting and cancellation. See [C++ Coroutines](https://eel.is/c++draft/dcl.fct.def.coroutine).

## Runtime Implementation Design Guide

### Result-Slot State Machine and Atomic Handoff

Every task result slot must distinguish at least four states: **Pending**, **Completed**, **Cancelled**, and **Delivered**. Waiter registration and result publication must meet at a single atomic synchronization point—even in a single-threaded runtime, which must handle synchronous completion re-entrancy during registration:

```text
await(result):
    if result is Completed:
        extract and deliver value per ownership contract
    else:
        establish unique waiter resumption right
        atomically register waiter OR observe Completed
        only after confirmed registration and required suspension:
            transfer continuation into waiting state

complete(result, value):
    acquire unique publication right on result slot
    store value and move unique waiter right (if registered) into ready queue

cancel(work):
    contend for the same completion / resumption right
    if suspended continuation is acquired:
        run abandonment and cleanup protocol
    report stopped status to owning structured scope
```

Critical concurrency hazards to prevent:

- **Lost wakeup**: Never check "not completed" and then register a waiter in a separate unprotected step; a concurrent `complete` landing in that window would lose the wakeup forever.
- **Double resume / double unwind**: Once a waiter's continuation has been enqueued onto the ready queue by `complete`, a concurrent `cancel` must never acquire and resume or abandon that same continuation a second time.

### Decoupled Runtime State and Pool Return

Maintain **task scope ownership**, **handler evidence context**, and **continuation stack chains** as distinct records:

- A newly spawned child task inherits its legal handler environment snapshot at spawn time—never by chasing the parent task's mutating live call stack.
- Each stack slot returns to its recorded **origin pool**, not blindly to whichever runtime or pool happens to be installed at the resumption site.

### Structured Scope & Result-Slot Synchronization Flow

```mermaid
flowchart TD
    Req["Body performs op(args)#"] --> Spawn["Runtime spawns child task on origin-tracked stack slot"]
    Spawn --> RetF["Returns Future immediately to body"]
    RetF --> Wait{"Body calls future.await?"}
    Wait -->|"Yes: Completed"| Fast["Fast path: deliver Y per ownership contract"]
    Wait -->|"Yes: Pending"| Atomic["Atomic register waiter OR observe Completed"]
    Atomic -->|"Observed Completed"| Fast
    Atomic -->|"Registered"| Suspend["Suspend via runtime resumable effect"]
    Suspend --> Wake["Child complete() publishes Y -> enqueues unique waiter K"]
    Wake --> Fast
    Wait -->|"No: Future dropped"| Scope["Enclosing handler scope retains task ownership"]
    Scope --> Exit{"Scope exit kind"}
    Exit -->|"Normal"| Drain["Wait for all remaining children to finish"]
    Exit -->|"Early / Cancel"| Cancel["Cancel live children & wait for Drop cleanup"]
    Drain --> Free["Release handler environment & return stack slots to origin pools"]
    Cancel --> Free
```

## Compiler Implementation Guide

1. **Separate completion type from request type**: Distinguish the operation's declared completion result `Y` from the protocol-supplied `Future` type delivered by `op(args)#`.
2. **Enforce `async` category matching**: Verify that `async effect` declarations match `async` handler arms and wire `.use(runtime)` through the runtime handling protocol.
3. **Verify concurrent captures**: Include all handler-arm captures and request arguments in resource and concurrency checks so non-`Copy`/non-shareable values are never raced or duplicated across child tasks.
4. **Lower `.await` cleanly**: Emit both the ready fast path and the typed suspension path while preserving the caller's permitted effect row.
5. **Emit structured scope exits**: Generate normal-exit child waiting, early-exit cancellation propagation + waiting, and post-drain handler environment cleanup for every scope containing `async` arms.
6. **Keep errors and cancellation orthogonal**: Preserve independent `!E T` result representation and propagation; never wrap internal task cancellation into a user error row.
7. **Check thread, liveness, and single-shot invariants**: Enforce same-thread resumption for suspended stacks, pool/environment liveness across suspension, and unique resumption-right transfer.

The compiler must never let an `inline` hint eliminate observable child-task spawning, completion ordering, or structured scope-exit boundaries; inlining is valid only when every observable concurrency behavior is preserved identically.
