# Delimited Continuations and Single-Shot Resumption

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/algebraic-effect-and-delimited-continuation/multi-prompt-delimited-continuation.md)

## Overview

A delimited continuation captures the unfinished portion of a computation starting immediately after an effect request and ending at the selected enclosing handler boundary (its *prompt*). When an effect operation grants capture permission via a `catch` parameter, a handler arm receives that remaining computation as a first-class `builtin.Continuation` value. The handler may resume the computation immediately, suspend and hand the continuation to another component (such as a scheduler, queue, or generator state machine), or drop it to abandon the remaining work cleanly.

Flurry's delimited continuations are strictly **single-shot** (one-shot): each continuation grants at most one resumption right. Consuming it transfers control back into the suspended computation; if that computation later suspends again on another request, the handler receives a fresh continuation representing the newly remaining work.

## Syntax

```text
catch_param -> catch parameter
algebraic_effect -> async? inline? effect id(parameter*) (-> result)? clauses?
case_arm -> pattern => (block | statement)
resume_statement -> resume expr? (while expr)?
```

A `catch` parameter in an effect declaration uses type `builtin.Continuation` (for example, `effect yield_number(value: u32, catch continuation: builtin.Continuation);`). Inside a handler arm pattern, the corresponding position uses an ordinary variable or wildcard pattern—the `catch` modifier is **not** repeated in the arm pattern.

## Formal Specification

### Capture Permission and Multi-Prompt Boundaries

1. **Declaration-controlled capture**: Only an effect operation declared with a `catch` parameter permits capturing the remaining computation. Callers at the request site (`op(args)#`) supply only the ordinary operation arguments; the delimited control protocol automatically supplies the `builtin.Continuation` to the handler arm.
2. **Direct vs. capturing arm selection**:
   - An arm that omits the `catch` parameter position acts as a direct arm and must return the operation result `Y`.
   - An arm that includes the `catch` parameter position—either binding a name (`yield_number(value, k)`) or discarding it with a wildcard (`yield_number(value, _)`)—is a capturing arm. The arity and pattern rules for ordinary operation arguments remain unchanged.
3. **Delimited (multi-prompt) capture**: Capturing slices execution strictly up to the selected handler's boundary, never the entire OS thread or enclosing program. Multiple handlers may be nested; the requested operation's identity and occurrence layer determine exactly which enclosing prompt bounds the captured segment.

### Three Result Types (`Y`, `A`, `B`) and Deep Handler Semantics

Every delimited handler installation checks three distinct result types independently:

- **`Y`**: the operation's return type delivered back into the suspended request site upon resumption.
- **`A`**: the normal completion result type of the handled body.
- **`B`**: the overall result type produced by the entire handler expression (`expr# { ... }`).

As an internal typing notation (not public generic parameters on `builtin.Continuation`):

```text
operation : X -> Y
body      : Comp(inner, A)
resume K  : Y -> Comp(outer, B)
branch    : (X, K) -> Comp(outer, B)
```

By default, the handler preserves the body's result type (`B == A`). If a handler transforms the body's result from `A` to a different `B`, the normal-completion path must perform the corresponding `A -> B` conversion so all exits produce `B`.

**Deep handler semantics**:

- The capturing arm executes *outside* the delimited boundary in the `outer` effect environment.
- When `K` is resumed, all handlers that lived *inside* the captured segment—including any intermediate handlers crossed while forwarding the request—are reinstalled together with the resumed segment.
- Any *outer* effect entries required by the resumed segment are supplied fresh from the **resumption site's** outer environment.
- Ordinary local values already computed before suspension, along with their reachable dependencies, remain bound to their original objects and are never retroactively substituted with unrelated bindings of the same name.

### Tail Resumption vs. Non-Tail Resumption

| Resumption form | Mechanism | Stack-frame behavior | Resource cleanup timing |
|---|---|---|---|
| **Tail resumption** | `resume expr;` (or `resume;` for `void`) inside a capturing arm | Consumes the current continuation and performs a guaranteed tail switch—no waiting frame remains for the handler arm | Handler arm's own locals are cleaned up *before* switching into the suspended computation |
| **Non-tail resumption** | Explicit resumption primitive that returns `B` to the caller before the arm finishes | Keeps the calling frame alive so post-resumption code can inspect or transform `B` | Handler arm's post-resumption work runs after `B` is delivered; repeated non-tail resumptions accumulate frames proportional to the deferred work |

Tail resumption with `resume` guarantees bounded control depth for iterative loops of yield/resume interactions (such as generators and cooperative schedulers). Non-tail resumption is reserved for cases where the handler genuinely needs to run additional computation *after* the resumed computation completes and yields `B`.

### Interaction Matrix: Resumption, Handlers, and Captured Dependencies

| Aspect | Behavior upon resuming `K` with `Y` | Rationale |
|---|---|---|
| Inner handlers installed inside the captured segment | Reinstalled automatically (**deep** handler semantics) | Intermediate handlers (including forwarded inner layers) remain active for subsequent requests |
| Outer handlers outside the captured segment | Supplied fresh from the **resumption site** | Enables moving a continuation into a scheduler or different outer context without stale pointers |
| Ordinary local variables bound before suspension | Keep their exact previously computed values | Resumption never re-evaluates completed prefix code or rewrites local slots |
| Backing stack segments allocated before suspension | Keep their original **origin pool** provenance | Segments return to the exact pool that allocated them, even if resumed under `.use(other_pool)` |
| Capturing arm's local variables (under `resume`) | Dropped *before* transferring into `K` | Guarantees zero-frame tail switching without leaking arm resources |
| Capturing arm's local variables (under non-tail resume) | Stay live across the resumption call until arm exits | Preserves data required by post-resumption computation on `B` |

### Liveness, Escape, Pool Provenance, and Abandonment

`builtin.Continuation` is strictly non-`Copy` and does not implement `Clone`. Its lifecycle obeys five core invariants:

1. **Reachability-governed escape**: A continuation is not forbidden from escaping the lexical scope of its handler installation. Instead, Flurry's reachability checker determines whether escape is legal based on its actual live dependencies: the stack pool backing its frames, any captured handler environment, and any external objects referenced by live locals inside the suspended stack.
2. **Origin pool retention**: A pooled control backend obtains address-stable stack segments from a stack pool supplied via the handling protocol—either installed directly via `.use(pool)` or supplied implicitly by an installed `.use(runtime)`. A continuation retains its dependency on the pool instance(s) that allocated its segments. Resuming the continuation inside a different `.use(other_pool)` scope re-supplies outer effect entries, but does **not** change the origin pool of already-allocated segments; each segment returns to its original allocator pool after cleanup completes. See [Explicit Stack Pool Instances](effect-abi.md#explicit-stack-pool-instances).
3. **Abandonment on drop**: If a capturing arm neither resumes the continuation nor moves it out (for example, it binds `continuation` and exits the arm, or matches `_`), the continuation is dropped at scope exit and executes the **abandonment protocol**. Conversely, once a continuation is moved into a queue or outer variable, ownership transfers to that destination; the original arm may neither resume nor abandon it.
4. **Hidden abort channel for abandonment**: Abandoning a suspended computation re-enters its suspended stack along a **hidden internal abort channel**, running destructors (`Drop`) for all live resources inside the captured segment in reverse initialization order and stopping cleanly at the delimited boundary. This abort channel is **not** part of the user error row and cannot be intercepted by user `! { ... }` or `catch` arms. Reclaiming stack memory while skipping resource destructors is forbidden.
5. **Same-thread constraint and C-frame barriers**:
   - A suspended computation cannot be resumed on a different OS thread from the one that suspended it.
   - If the captured segment contains foreign C ABI frames, suspending and later *resuming* across those C frames is permitted, but *abandoning* across C frames is forbidden. Whenever the compiler cannot statically rule out abandonment across a C frame, it retains a runtime barrier check that triggers a deterministic trap if abandonment actually reaches a C-frame barrier.

### Typing Boundary of `builtin.Continuation`

`builtin.Continuation` deliberately exposes no public type parameters:

- At direct syntax positions such as `resume expr;` inside a capturing arm, the compiler knows the active operation's exact `Y` and checks the resumed value statically and safely.
- Once a raw `builtin.Continuation` escapes into generic storage (such as a scheduler queue), invoking raw explicit resumption is close to a compiler intrinsic and carries an `unsafe` contract. Safe library abstractions (such as `Future`, generators, or task handles) wrap `builtin.Continuation` and enforce the exact correspondence between `Y`, `B`, outer effect entries, and reachable lifetimes so incompatible payloads can never be mixed through the uniform type name.

## Common Examples

### Three Suspensions Produce Three Distinct Resumption Rights

In the test snippets below, `pool` is a pre-constructed stack pool instance implementing the pooled control protocol, supplied explicitly via `.use(pool)`.

```flurry
effect yield_number(value: u32, catch continuation: builtin.Continuation);

struct ProducerTrace {}

impl Drop for ProducerTrace {
    fn drop(*self) {
        println("cleanup producer");
    }
}

fn produce() -> #[yield_number] void {
    let trace = ProducerTrace {};
    for value in 0u32..3u32 {
        yield_number(value)#;
    }
    println("finished");
}

test yield_all_three {
    (produce()# {
        yield_number(value, continuation) => {
            println("{}", value);
            resume;
        },
    }).use(pool);
}
```

This prints:

```text
0
1
2
finished
cleanup producer
```

Each `resume;` consumes the *current* `continuation` in tail position and transfers back into `produce`. The second and third yields each deliver a brand-new continuation handle. `trace` stays alive across all three suspensions and drops only after `produce` prints `finished`. Because `yield_number` returns `void`, `resume;` takes no value expression.

### Early Termination and Abandonment Cleanup (Accepting Only the First Value)

```flurry
test accept_first_only {
    (produce()# {
        yield_number(value, continuation) => {
            println("first: {}", value);
        },
    }).use(pool);
}
```

This prints:

```text
first: 0
cleanup producer
```

Because the arm neither resumes nor moves out `continuation`, leaving the arm triggers the abandonment protocol. `finished` never executes, yet `trace`'s `Drop` implementation still runs before the stack segment returns to `pool`. Abandonment can never be shortcut to raw stack deallocation.

### Deep Handler Reinstallation Across Multi-Prompt Forwarding

When an inner handler wraps a body that triggers an *outer* capturing effect, capturing up to the outer prompt slices both the body and the inner handler into the continuation. Resuming that continuation reinstalls the inner handler automatically:

```flurry
effect scale_in(x: u32) -> u32;
effect suspend_out(catch k: builtin.Continuation) -> u32;

fn inner_body() -> #[scale_in, suspend_out] u32 {
    let first = scale_in(2u32)#;
    let mid = suspend_out()#;
    let last = scale_in(mid)#;
    first + last
}

fn with_inner_doubler() -> #[suspend_out] u32 {
    inner_body()# {
        scale_in(x) => x * 2u32,
    }
}

test deep_reinstall_multi_prompt {
    let result = (with_inner_doubler()# {
        suspend_out(k) => {
            resume 5u32;
        },
    }).use(pool);
    println("{}", result);
}
```

This prints `14`: `first` is `2 * 2 = 4`; `suspend_out()` captures both `inner_body` and `with_inner_doubler`'s `scale_in` handler; resuming with `5u32` reinstalls the `scale_in` handler so `scale_in(5u32)#` still evaluates to `10u32`, yielding `4 + 10 = 14`.

### Discarding a Continuation Explicitly with Wildcard `_`

A handler arm that matches the `catch` position with `_` still selects the capturing entry category and immediately triggers abandonment cleanup upon arm completion:

```flurry
test discard_with_wildcard {
    (produce()# {
        yield_number(value, _) => {
            println("stopped at: {}", value);
        },
    }).use(pool);
}
```

This prints `stopped at: 0` followed by `cleanup producer`. Matching the continuation with `_` never turns the arm into a direct arm and never skips running `Drop` for live resources (`trace`) inside `produce`.

### Transforming Body Result `A` to Overall Handler Result `B`

When a handler changes the handled body's normal result `A` into a different overall result `B`, both capturing arms and the normal completion path must produce `B`:

```flurry
enum Outcome {
    completed(u32),
    stopped_early(u32),
}

effect yield_step(step: u32, catch k: builtin.Continuation);

fn run_steps(limit: u32) -> #[yield_step] u32 {
    var acc = 0u32;
    for i in 0u32..limit {
        yield_step(i)#;
        acc += i;
    }
    acc
}

test result_conversion_example {
    let summary = (do {
        let sum = run_steps(5u32);
        Outcome.completed(sum)
    }# {
        yield_step(step, k) => {
            if step == 3u32 {
                Outcome.stopped_early(step)
            } else {
                resume;
            }
        },
    }).use(pool);

    summary match {
        .completed(s) => println("completed: {}", s),
        .stopped_early(at) => println("stopped at: {}", at),
    };
}
```

Here the body wraps `run_steps(5u32)` into `Outcome.completed(sum)` so normal completion produces `B = Outcome`, matching the capturing arm's early return `Outcome.stopped_early(step)`. On `step == 3u32`, `k` is not resumed and is dropped at arm exit, triggering abandonment cleanup on `run_steps` before returning `Outcome.stopped_early(3u32)`.

### Non-Tail Resumption Preserving Post-Resumption Work

In the following example, `resume_u32` is a local `unsafe` declaration modeling a low-level backend adapter (not a standard-library API). Its contract is to consume a `builtin.Continuation`, supply a `u32` operation result `Y`, and return the overall `u32` result `B`:

```flurry
unsafe fn resume_u32(continuation: builtin.Continuation, value: u32) -> u32;

effect ask(catch continuation: builtin.Continuation) -> u32;

fn twice_answer() -> #[ask] u32 {
    let answer = ask()#;
    answer * 2u32
}

test non_tail_resume_example {
    let result = (twice_answer()# {
        ask(continuation) => unsafe {
            let resumed = resume_u32(continuation, 6u32);
            resumed + 1u32
        },
    }).use(pool);
    println("{}", result);
}
```

`twice_answer` receives `6u32` from `ask()`, computes `12u32`, and returns `12u32` to the `resume_u32` call; the handler arm then adds `1u32` and yields `13u32`. Because `+ 1u32` must execute after resumption completes, the arm's frame stays live and cannot be lowered as a tail switch.

### Queue-Owned Continuation State Transitions

The diagram below illustrates the internal ownership lifecycle of a scheduler or wait-queue wrapper (not a concrete public queue API):

```text
Request suspends  -> Arm receives K1   -> Move K1 into wait queue (arm no longer owns K1)
Event arrives     -> Pop K1 from queue -> Consume K1 and resume computation
Suspends again    -> Arm receives K2   -> Move K2 into next wait queue
Normal completion -> No continuation   -> Run cleanup and return stack segment to origin pool
```

If a completion notification and a cancellation request race to claim `K1`, the wrapper must synchronize ownership so exactly one path acquires the unique handle and the other observes the already-transferred state. Duplicating `K1`'s underlying representation into two queues violates the single-shot contract.

### Rejected Cases

```flurry
effect pause(catch continuation: builtin.Continuation) -> u32;

-- Rejected 1: attempting to consume the same continuation twice.
fn double_resume_rejected() -> u32 {
    (pause()# {
        pause(k) => unsafe {
            let first = resume_u32(k, 1u32);
            let second = resume_u32(k, 2u32);
            first + second
        },
    }).use(pool)
}

-- Rejected 2: holding an unconsumed linear (non-Drop, must-consume) value across a capturing request.
-- Triggers E7409 because the suspended continuation may be abandoned without invoking user linear consumption.
```

In the first case, `k` is affine/linear (`Once`, non-`Copy`), so the second `resume_u32(k, 2u32)` is statically rejected as a use-after-move. In the second case, see [Linear Resources Across Effect Boundaries](effect-abi.md#linear-resources-across-effect-boundaries) for `E7409`.

## Key Differences from Rust, Zig, C, and C++

- **No general multi-prompt delimited handlers**: None of Rust, Zig, C, or C++ provides first-class multi-prompt delimited continuations integrated with effect rows and deep handler reinstallation.
- **`setjmp`/`longjmp` in C**: C's `setjmp`/`longjmp` saves a downward jump target on the current stack, but does not preserve a resumable delimited stack slice, reinstall inner handlers, enforce single-shot ownership, or run resource destructors on abandonment.
- **C++ coroutines**: C++ coroutines provide stackless suspension and resumption tied to a specific coroutine function and promise object, rather than multi-prompt dynamic handler boundaries that can capture across arbitrary intermediate call frames. See [C++ Coroutines](https://eel.is/c++draft/dcl.fct.def.coroutine).

## Runtime Implementation Design Guide

Each active continuation handle tracks at least six pieces of state:

1. Saved execution state (instruction pointer, registers, and frame pointer).
2. Backing stack/frame storage together with its exact origin pool instance.
3. Delimited prompt boundary identity.
4. Inner handler context to reinstall upon resumption.
5. Unwind/cleanup chain state (for abandonment and normal exit).
6. Dynamic return slot pointing to whichever caller invoked the *current* resumption (so it receives `B`).

Lifecycle state machine:

```text
Suspended (Owned) --> Transferred / Running --> Completed (Stack Returned)
       |
       +------------> Abandoning (Hidden Abort Unwind) --> Cleaned & Returned
```

Critical runtime invariants:

- **Exclusive claim**: Both resumption and abandonment must atomically acquire exclusive execution ownership before touching the stack. A consumed handle must never be entered a second time, and every subsequent suspension allocates or mints a fresh handle identity.
- **Tail vs. non-tail switch**: Tail resumption finishes and drops the handler arm's local frame *before* switching into the saved computation. Non-tail resumption saves the arm's return address and destination slot for `B`.
- **No dangling installer frames**: Normal completion and abandonment completion must always return to the active resumer's destination—never to an installer stack frame that has already exited after the continuation escaped.

### Continuation Lifecycle State Diagram

```mermaid
stateDiagram-v2
    [*] --> Suspended: Effect request captures up to prompt
    Suspended --> Running: Exclusive claim by tail resume or non-tail resume
    Suspended --> Abandoning: Drop / scope exit without resume or transfer
    Running --> Suspended: Subsequent capturing request (mints fresh handle)
    Running --> Completed: Handled body finishes normally (delivers B)
    Abandoning --> Cleaned: Hidden abort unwind runs Drops (traps on CBarrierNode)
    Completed --> [*]: Return stack segments to origin pool(s)
    Cleaned --> [*]: Return stack segments to origin pool(s)
```

## Compiler Implementation Guide

1. **Read capture permissions**: Inspect effect declarations for `catch` parameters and resolve each request to its exact enclosing prompt boundary.
2. **Classify arms**: Select direct vs. capturing entry lowering based on whether the handler arm binds or matches the `catch` parameter position.
3. **Check `Y`, `A`, and `B` typing**: Verify operation result delivery `Y`, body completion `A` (and any `A -> B` completion conversion), capturing arm outputs `B`, and lexical non-local exit targets.
4. **Preserve inner/outer handler separation**: Save inner handlers inside the captured segment, refresh outer entries from resumption sites, and keep already-bound locals and their dependencies pinned.
5. **Verify reachability and unsafe boundaries**: Enforce reachability, liveness, and pool-lifetime constraints on continuation escape; preserve the `unsafe` contract on raw explicit resumption primitives.
6. **Lower tail and non-tail transitions**: Lower `resume` to a frame-free tail switch; lower explicit non-tail resumption with a proper continuation-return successor receiving `B`.
7. **Emit abandonment and C-frame barriers**: Build hidden abort unwind edges and C-frame barrier checks so abandonment executes destructors and traps on C frames without ever routing through user error matching.
8. **Reject contract violations**: Diagnose double consumption, dangling captured environments, cross-thread resumption violations, linear values live across suspension (`E7409`), and mismatched resumption payload types.
