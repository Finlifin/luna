# 29. Delimited Continuations and Structured Async

**Languages:** English · [简体中文](../i18n/zh-CN/tutorial/29-delimited-continuations-and-structured-async.md)

Direct handlers always return immediately to the request site. Generators, cooperative schedulers, early-aborting pipelines, and structured asynchronous tasks need more control: they must pause a computation up to an enclosing boundary, decide whether and when to resume it, or abandon the remainder cleanly while running every pending `Drop`.

Flurry provides this control through **single-shot delimited continuations** (`builtin.Continuation`) and builds **structured `async effect`** directly on top of the same protocol—keeping asynchronous work composable without splitting every helper function into separate sync and async dialects.

## Capturing Delimited Continuations

An effect operation permits continuation capture only when its declaration includes a `catch` parameter of type `builtin.Continuation`. At the request site (`op(args)#`), callers pass only the ordinary arguments. In the handler arm, the continuation appears in the corresponding position as an ordinary pattern variable or `_`—never repeating the `catch` keyword:

```flurry
use std.prelude.*;

effect yield_num(value: u32, catch k: builtin.Continuation);

struct ProducerGuard {
    tag: str,
}

impl Drop for ProducerGuard {
    fn drop(*self) {
        println("drop: {}", self.tag.*);
    }
}

fn produce_three() -> #[yield_num] void {
    let guard = ProducerGuard { tag: "producer" }
    let _ = guard;
    for n in 0u32..3u32 {
        yield_num(n)#;
    }
}

test yield_all_values {
    -- `pool` is an explicit stack pool implementing `std.runtime.StackPool`.
    var sum = 0u32;
    let acc = sum.ref;
    (produce_three()# {
        yield_num(value, k) => {
            acc.* += value;
            resume;
        },
    }).use(pool);

    assumes sum == 3u32;
}
```

Four rules govern capturing handlers:

1. **Explicit stack storage (`.use(pool)`)**: Synchronous continuation capture uses an explicit stack pool (`std.runtime.StackPool`, such as `GuardedStackPool` or `BoundedStackPool`) installed via `.use(pool)`.
2. **One-shot affine ownership**: `builtin.Continuation` is `Once`, non-`Copy`, and non-`Clone`. Each suspension mints a fresh continuation representing the remaining suffix up to that handler's prompt; consuming it transfers control back into the computation at most once.
3. **Three typed boundaries (`Y`, `A`, `B`)**: `Y` is the operation's return type supplied on resumption (`void` above, so `resume;` takes no value), `A` is the body's normal completion type, and `B` is the handler expression's overall result type. Capturing arms produce `B` (or tail-resume).
4. **Deep handler semantics**: Resuming a continuation automatically reinstalls all handlers that lived *inside* the captured segment, while supplying *outer* effect entries fresh from the resumption site.

## Tail Resumption, Non-Tail Resumption, and Escape

Inside a capturing arm, Flurry distinguishes two resumption styles:

| Form | How It Resumes | Stack Frame & Cleanup Behavior |
|---|---|---|
| **Tail resumption** | `resume expr;` or `resume;` | Drops the handler arm's own locals *before* switching into `k`; zero frame accumulation across repeated yields |
| **Non-tail resumption** | Wrapping `k` in `std.runtime.TypedContinuation<Y, B>` and calling `k.resume_with(val)` | Keeps the caller frame alive so post-resumption code can inspect or transform the overall result `B` |

Continuations are not forbidden from escaping their handler arm (for example, moving `k` into a scheduler wait queue). Instead, Flurry's reachability checker verifies that the backing stack pool, handler environment, and any borrowed targets live long enough. Suspended continuations always resume on the **same OS thread** that suspended them, and already-allocated stack segments always return to their original **origin pool**.

Two static errors protect continuation soundness:

```flurry
-- Compile-time error 1: consuming the same single-shot continuation twice.
fn double_resume_rejected(k: std.runtime.TypedContinuation<u32, u32>) -> u32 {
    let a = k.resume_with(1u32);
    let b = k.resume_with(2u32); -- `k` was already moved.
    a + b
}
```

In addition, holding an unconsumed `Linear` (must-consume, non-`Drop`) resource live across a capturing effect request is statically rejected (`E7409`), because an abandoned continuation cannot invoke arbitrary user linear consumption.

## Abandonment Cleanup and C-Frame Barriers

If a capturing arm returns a `B` value directly without resuming or moving `k`—or matches the continuation with `_`—leaving the arm drops `k` and triggers the **abandonment protocol**:

```flurry
test abandon_after_first {
    var first_seen = 0u32;
    let slot = first_seen.ref;
    (produce_three()# {
        yield_num(value, _) => {
            slot.* = value + 10u32;
            -- Continuation dropped here: `ProducerGuard.drop` still runs.
        },
    }).use(pool);

    assumes first_seen == 10u32;
}
```

Abandonment re-enters the suspended stack along a **hidden internal abort channel**, running `Drop` on every live local inside the captured segment in reverse initialization order before returning the stack segment to its origin pool. This hidden abort channel is **not** part of the user error row and cannot be caught by `! { ... }` or `catch`.

If a captured segment crosses a foreign C ABI frame, suspending and *resuming* across that C frame is allowed, whereas *abandoning* across a C frame is forbidden (checked statically when possible and guarded by a deterministic trap barrier otherwise).

## Structured Async Effects Without Function Coloring

An `async effect` decouples *submitting* concurrent work from *waiting* for its completion. Performing an `async effect` immediately registers a structured child task on a stack supplied by the runtime and returns a `Future` implementing `builtin.Await`; postfix `.await` suspends cooperatively via the runtime's effect protocol only when the result is still pending.

Ordinary helper functions do not need an `async` keyword or separate function color to participate—they simply list the effects they request in their effect row:

```flurry
enum FetchErr {
    TimedOut,
}

async effect fetch_shard(id: u32) -> !FetchErr u32;

fn sum_two_shards() -> #[fetch_shard] !FetchErr u32 {
    let left = fetch_shard(1u32)#;
    let right = fetch_shard(2u32)#;
    let a = left.await!;
    let b = right.await!;
    a + b
}

test structured_async_scope {
    -- `runtime` implements `builtin.AsyncRuntime` (encapsulating scheduler + stack pool).
    let outcome = (sum_two_shards()# {
        async fetch_shard(id) => {
            if id == 1u32 { 20u32 } else { 22u32 }
        },
    }).use(runtime);

    let total = outcome! {
        .TimedOut => 0u32,
    }
    assumes total == 42u32;
}
```

Every handler installation containing `async` arms forms a **structured concurrency scope** that owns every child task spawned by its arms:

| Scope Exit Path | Behavior for Owned Child Tasks |
|---|---|
| Normal body completion (including dropped unawaited `Future`s) | Scope waits for all remaining child tasks to finish and clean up before destroying handler resources |
| Early exit (`!`, `return`, `break`, `continue`, or outer cancel) | Scope issues cooperative cancellation to all live children, waits for their `Drop` cleanup, then releases the handler environment |
| Child task returns `!E Y` | Delivered as an ordinary `!E Y` value from `future.await`; errors stay orthogonal to task cancellation |

Notice that dropping an unawaited `Future` does **not** orphan or silently cancel the child task; the enclosing handler scope retains lifetime ownership. Omitting `async` on a handler arm for an `async effect` is a static category mismatch, and awaiting a `Future` carrying a move-only `Once` value twice is rejected.

## Deterministic Simulation Testing by Swapping Handlers

Because clocks, external RPCs, and async I/O are all declared as effects rather than hardcoded OS calls, the exact same business logic runs against real host infrastructure in production and against a deterministic single-threaded simulation handler in tests:

```flurry
use std.time.{Clock, Duration, Instant, SystemTime, with_system_clock}

enum RpcErr {
    Unavailable,
}

effect rpc_ping(node: u32) -> !RpcErr bool;

fn probe_with_backoff(node: u32) -> #[Clock, rpc_ping] bool {
    let first = rpc_ping(node)#! {
        .Unavailable => false,
    }
    if first {
        return true;
    }
    Clock.sleep(Duration.from_millis(250u64))#;
    rpc_ping(node)#! {
        .Unavailable => false,
    }
}

test simulate_retry_without_real_sleep {
    var attempts = 0u32;
    var slept_ms = 0u128;
    let tries = attempts.ref;
    let slept = slept_ms.ref;

    let ok = (probe_with_backoff(7u32)# {
        rpc_ping(_node) => {
            tries.* += 1u32;
            if tries.* == 1u32 { error RpcErr.Unavailable } else { true }
        },
    })# {
        Clock.now() => Instant.now(),
        Clock.system_now() => SystemTime.UNIX_EPOCH,
        Clock.sleep(dur) => {
            slept.* += dur.as_millis();
        },
    }

    -- Runs instantaneously and deterministically with zero wall-clock waiting.
    assumes ok and attempts == 2u32 and slept_ms == 250u128;
}
```

In production, wrapping the same call in `with_system_clock` and a real network handler connects it to OS timers and sockets with zero changes to `probe_with_backoff`.

## Key Takeaways

- Declare capturing operations with `catch k: builtin.Continuation`, match `k` (or `_`) as an ordinary pattern in handler arms, and install an explicit stack pool with `.use(pool)`.
- Prefer tail `resume expr;` / `resume;` for bounded-stack iterative control; use `TypedContinuation.resume_with` when post-resumption logic must transform `B`.
- Dropping an unresumed continuation triggers the hidden internal abort channel so every live resource in the suspended frames runs `Drop` deterministically.
- `async effect` + `async` handler arms + `.use(runtime)` provide eager child tasks, `.await` suspension, and structured scope draining/cancellation without splitting ordinary functions by color.
- Expressing time and I/O as effects lets you swap host handlers for deterministic simulation handlers without altering domain code.

---

**Navigation:** [← 28. Zero-Overhead Effects: Direct Passing and inline effect](28-zero-overhead-effects-direct-passing-and-inline.md) · [Tutorial Index](README.md) · [30. Progressive Contracts and Verified Code →](30-progressive-contracts-and-verified-code.md)

**Further Reading:** [Delimited Continuations and Single-Shot Resumption](../docs/algebraic-effect-and-delimited-continuation/multi-prompt-delimited-continuation.md) · [Asynchronous Effects and Structured Concurrency](../docs/algebraic-effect-and-delimited-continuation/async-algebraic-effect.md) · [Effect ABI and Stack Pools](../docs/algebraic-effect-and-delimited-continuation/effect-abi.md) · [`std.runtime` Overview](../library/std/runtime/README.md)
