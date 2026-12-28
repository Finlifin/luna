# Algebraic Effects and Delimited Continuations

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/algebraic-effect-and-delimited-continuation/index.md)

## Overview

In Flurry, a function can request an operation without fixing how that operation is carried out. The computation states what it needs through its effect row, and an enclosing handler installed by the calling environment supplies the concrete behavior for that execution. Resumable handlers go one step further: they can capture the remaining computation up to a delimited handler boundary, store or transfer that continuation, and resume it later when the required value and runtime dependencies are ready.

The chapter is organized progressively—from value-returning operations and direct handlers, through capability-based handler protocols and install-time direct passing, to explicit delimited continuations, asynchronous effects, and the low-level effect ABI. Error-qualified results are covered in this same topic area because they frequently interact with effectful control flow, even though they maintain a separate data representation and propagation ABI rather than running through effect handlers.

## Syntax

```text
algebraic_effect -> async? inline? effect id(parameter*) (-> result)? clauses?
effect_enum -> effect enum id clauses? { effect_variant* }
effect_variant -> attribute* async? inline? id(parameter*) (-> result)?
effect_qualified_type -> #expr expr
effect_handle -> expr# { case_arm* }
perform_effect -> expr#
handler_bind -> pattern handles expr
handler_application -> expr.use(expr)
resume_statement -> resume expr? (while expr)?
```

Standalone effect declarations terminate with a semicolon (`;`), and omitted return types default to `void`. Entries inside an `effect enum` are separated by commas and declare individual operation signatures rather than tagged data payloads. Parameter lists, `where` clauses, attributes, and match arms reuse the global Flurry grammar defined in [Grammar Overview](../grammar/index.md).

## Formal Specification

### Spectrum from Result Values to Delimited Control

Flurry separates result-level failure, synchronous request/response, install-time configuration passing, explicit continuation capture, and structured asynchronous work into distinct categories with explicit contracts:

| Mechanism | What the call site receives | Who decides when execution continues | Primary ABI / control discipline |
|---|---|---|---|
| Error-qualified result (`!E T`) | A success value `T` or an error payload from row `E` | Ordinary value branching (`!`, `! { ... }`, `match`) and return propagation | Tagged result representation; no continuation capture or effect row entry |
| Synchronous direct handling | The operation result `Y` specified by the effect signature | The call site continues immediately after the handler arm returns `Y` (or executes `resume expr;`) | Direct evidence call using the handler's outer effect environment |
| Explicit continuation capture (`catch`) | Operation result `Y` upon resumption; the handler arm receives both request arguments and the `builtin.Continuation` | Whichever code owns the single-shot resumption right | Delimited control transfer to the selected handler boundary; linear single-shot consumption |
| Asynchronous effect handling (`async`) | A protocol-defined `Future` representing the spawned child work that will yield `Y` | The caller continues immediately; waiting is mediated by `.await` and the installed runtime protocol | Structured child task spawned under the enclosing handler scope; suspension via typed effect |
| Direct passing (`^attrs.effects.direct_passing`) | The value already computed once when the handler was installed | Ordinary value delivery; the handler arm is not re-executed on subsequent requests | Install-time synchronous evaluation; implicit value passing along the call chain |

Keeping these five categories distinct allows the type checker, resource analyzer, and backend to apply exact guarantees to each form instead of forcing all computations to pay for general continuation capture or conflating ordinary errors with non-local control flow.

### Effect Rows, Occurrence Order, and Handler Protocols

An effect row specifies the complete set of operation instances that a computation is permitted to request. The type system preserves three critical properties:

1. **Full operation identity**: Parameterized operations are distinguished by their complete instantiated identity (declaration plus type and value arguments), not merely by an unqualified source name. For example, an operation `effect state_get() -> T where T;` instantiated for `u32` and instantiated for `bool` are two completely distinct effect tags.
2. **Occurrence order for shadowed layers**: When multiple handlers for the same operation are nested, the row preserves the exact occurrence order of those handling layers so each request routes to the intended innermost layer and explicit forwarding reaches the next outer layer deterministically.
3. **Idempotent request multiplicity**: Calling the same operation zero times, once, or many times inside a computation does not multiply the number of handling layers in the effect row. A single installed handler services every request directed to its layer until the handled computation exits.

Handler capability is integrated through trait protocols together with elaboration rather than hardcoded magic syntax. Installing a handler—whether inline via `expr# { ... }` or through an explicit capability object via `expr.use(handler)`—checks not only that requested operations are covered, but also that every handler arm's own error rows, outer effect rows, and resource obligations are satisfied in its enclosing context.

### Choosing the Right Mechanism

The following decision matrix summarizes how each mechanism in this chapter maps to common systems-programming scenarios:

| Engineering need | Recommended mechanism | Why |
|---|---|---|
| Recoverable failure that stops the current computation | Error-qualified result (`!E T`, `expr!`, `expr! { ... }`) | Zero-capture tagged value return; short-circuits cleanly without stack switching |
| Dependency injection, logging, mockable I/O, or request/response | Direct effect (`effect op(...) -> Y;`, `expr# { ... }`) | Caller supplies behavior dynamically; handler returns `Y` and body continues in place |
| Read-only ambient configuration or allocator-like context values | Direct passing (`^attrs.effects.direct_passing effect op() -> Y;`) | Evaluated once at install time; zero per-request handler calls; supports fine-grained overrides |
| Generators, cooperative coroutines, or custom control schedulers | Capturing effect (`catch k: builtin.Continuation`) + `.use(pool)` | Captures delimited suffix up to prompt boundary with single-shot ownership and deterministic cleanup |
| Concurrent sub-tasks with structured cancellation and `.await` | Asynchronous effect (`async effect ...`) + `.use(runtime)` | Spawns child tasks owned by the handler scope; integrates waiting and cancellation cleanly |

### Single-Shot Delimited Continuations and Re-binding

Explicit continuations in Flurry follow strict one-shot (affine/linear) ownership semantics:

- **Single resumption right**: A captured `builtin.Continuation` grants at most one resumption. Flurry does not provide `Copy` or `Clone` for continuations, and multi-shot resumption is not part of the language contract.
- **Fresh continuation per suspension**: If a resumed computation suspends again on a subsequent effect request, the handler receives a brand-new continuation representing the newly remaining suffix of the computation.
- **Reachability-governed escape**: Whether a continuation may escape the lexical scope of its handler installation is determined by its actual reachable dependencies (stack storage pool, handler environment, and captured external objects), not by a blanket prohibition on moving it out of the arm.
- **Deep handler semantics on resumption**: Resuming a captured computation reinstalls the handlers that lived inside the captured segment, while outer effect entries are supplied fresh from the resumption site.
- **Same-thread resumption**: A suspended computation resumes on the same thread on which it suspended. Cross-thread work scheduling applies to newly started tasks or values whose own transfer contracts permit cross-thread movement, not to migrating a live suspended stack across OS threads.

### Stack Pools, Runtimes, and Storage Ownership

Delimit-able stack storage and asynchronous task scheduling are decoupled responsibilities that compose cleanly:

- **Standalone stack pools**: When synchronous code uses explicit continuation capture without an asynchronous scheduler, the caller selects a concrete stack pool instance explicitly via `.use(pool)`.
- **Runtime-encapsulated stack pools**: An asynchronous runtime may encapsulate and supply a stack pool through its own handling protocol. In that case, the caller only installs `.use(runtime)` and does not need to thread a separate pool argument.
- **Unified interface, distinct identities**: Even when a single runtime instance provides both scheduling and stack storage, storage identity and scheduling identity remain logically distinct. Every allocated stack segment records the pool instance from which it was acquired and is returned to that exact origin pool after all cleanup completes.

### Reading Map

| Document | Core questions addressed |
|---|---|
| [Operation Declarations and Direct Handling](algebraic-effect.md) | Standalone operations, `effect enum` groups, direct return, `resume`, nested handlers, forwarding, and `inline effect` fusion |
| [Handling Capabilities and Protocol Integration](handling-capability.md) | Trait protocols, `handles` bindings, `.use(handler)`, stateful handler objects, and outer environment preservation |
| [Error Results, Propagation, and `catch`](error-handling.md) | Independent error-qualified result ABI, `!` propagation, `! { ... }` elimination, leading/trailing `catch`, and explicit retry loops |
| [Install-Time Evaluation and Direct Passing](direct-passing.md) | `^attrs.effects.direct_passing`, single install-time evaluation, partial group projection, local overrides, and resumption snapshots |
| [Delimited Continuations and Single-Shot Resumption](multi-prompt-delimited-continuation.md) | `catch` capture permissions, `Y`/`A`/`B` typing, tail vs. non-tail resumption, escape, linear ownership, abandonment, and C-frame barriers |
| [Asynchronous Effects and Structured Concurrency](async-algebraic-effect.md) | `async effect`, child task spawning, `Future` and `.await`, explicit `.use(runtime)`, structured scope exit, and cooperative cancellation |
| [Effect ABI and Replaceable Control Backends](effect-abi.md) | Evidence representation, dynamic routing, explicit stack pool contracts (`StackPool`), Zero-TLS/OSDCU lowering, hidden abort channel, and C FFI boundaries |

Type-level row algebra and handler typing rules are specified in [Effect-Qualified Types](../type/qualified-types/effect-type.md), [Rows](../type/rows.md), and [Handler Contracts](../type/handlers.md).

## Common Examples

### Direct Effect Handling Across Multiple Requests

```flurry
effect next_number() -> u32;

fn total() -> #[next_number] u32 {
    let first = next_number()#;
    let second = next_number()#;
    first + second
}

test direct_total {
    let result = total()# {
        next_number() => 6u32,
    };
    println("{}", result);
}
```

This prints `12`. The handler services both requests made by `total`, returning `6u32` each time, and `total` continues into the addition after each request. Because the handler returns `u32` directly and does not bind a continuation, the source code never needs to mention `builtin.Continuation` or install a stack pool.

### Contrasting Error-Qualified Results with Resumable Effects

When failure should terminate the remaining computation rather than ask the caller to supply a substitute value and continue inside the callee, use an error-qualified return type:

```flurry
enum InputErr {
    Missing,
}

fn require_number(present: bool) -> !InputErr u32 {
    if present { 6u32 } else { error InputErr.Missing }
}

fn doubled(present: bool) -> !InputErr u32 {
    let number = require_number(present)!;
    number * 2u32
}

test error_short_circuit {
    let result = doubled(false)! {
        .Missing => 0u32,
    };
    println("{}", result);
}
```

This prints `0`. When `require_number(false)` returns `error InputErr.Missing`, the postfix `!` in `doubled` propagates the error immediately and skips `number * 2u32`. The error elimination block `! { .Missing => 0u32, }` handles the already-returned error result; it does not supply a number back into `require_number` or resume the multiplication.

### Composing Effects and Errors Cleanly

Because errors and effects occupy separate qualification layers, a computation can use both without conflating them:

```flurry
enum ParseErr {
    Empty,
}

effect read_token() -> str;

fn parse_non_empty() -> #[read_token] !ParseErr str {
    let token = read_token()#;
    if token == "" {
        return error ParseErr.Empty;
    }
    token
}

test effect_then_error {
    let outcome = parse_non_empty()# {
        read_token() => "",
    };
    let final_token = outcome! {
        ParseErr.Empty => "default",
    };
    println("{}", final_token);
}
```

This prints `default`. The `read_token` effect is satisfied first by the `# { ... }` handler, producing a `!ParseErr str` value. Only then does `! { ... }` eliminate `ParseErr.Empty`. Installing an effect handler never silently swallows or absorbs errors from the error row.

### Layered Handlers with Outer-Environment Forwarding

Because handler arms execute in the installation site's *outer* effect environment, two handlers for the same operation compose cleanly without infinite self-recursion:

```flurry
effect next_number() -> u32;

fn sum_two() -> #[next_number] u32 {
    let a = next_number()#;
    let b = next_number()#;
    a + b
}

fn shifted_sum() -> #[next_number] u32 {
    sum_two()# {
        next_number() => next_number()# + 1u32,
    }
}

test layered_occurrence {
    let answer = shifted_sum()# {
        next_number() => 5u32,
    };
    println("{}", answer);
}
```

This prints `12`. Inside `shifted_sum`, the inner `next_number()` arm calls `next_number()#` in its *outer* environment, receiving `5u32` from the outer handler in `layered_occurrence`, and returns `6u32` to `sum_two` on each of its two requests.

### Invalid Mixing: Returning an Error from a Non-Error Effect Arm

```flurry
enum InputErr {
    Missing,
}

effect next_number() -> u32;

fn bad_handler() -> u32 {
    -- Rejected: next_number expects u32, not !InputErr u32.
    next_number()# {
        next_number() => error InputErr.Missing,
    }
}
```

Because `next_number` declares return type `u32` (not `!InputErr u32`), a handler arm cannot deliver `error InputErr.Missing` as the operation result.

## Key Differences from Rust, Zig, C, and C++

- **Error results**: Flurry's error-qualified results (`!E T`) correspond closely in role to Rust's `Result`, Zig's error unions, or C's tagged return structs—they are ordinary return-path values with dedicated propagation syntax and no continuation capture. See [Rust Result](https://doc.rust-lang.org/std/result/).
- **Scoped resumable effects**: None of Rust, Zig, C, or C++ has a general built-in algebraic effect row and scoped handler mechanism. In those languages, equivalent workflows are expressed with explicit callback parameters, trait objects or closures, manual state machines, or coroutine libraries.
- **Coroutines vs. effect handlers**: C++ coroutines define suspension and resumption points via promise types and awaitables, which is a different abstraction from installing handlers by effect occurrence and routing nested operations across delimited boundaries. See [C++ Coroutines](https://eel.is/c++draft/dcl.fct.def.coroutine).

## Runtime Implementation Design Guide

A runtime supporting Flurry's effect system separates entry selection from control transfer:

1. **Entry resolution**: Resolve the target entry according to the selected protocol (statically passed evidence parameter, install-time value slot, or dynamic handler chain lookup).
2. **Dispatch by category**: Execute the control mechanism dictated by the entry's ABI category—direct function call, direct-passing slot read, continuation capture and stack switch, or child task submission. Error-qualified results always stay on their independent value-return path.
3. **Coordinated resumption state**: Every resumption must simultaneously reconnect four elements:
   - the suspended execution point (instruction and stack/frame state),
   - the reinstalled inner handler environment and refreshed outer entries,
   - the active return destination for the enclosing overall result, and
   - the remaining resource and cleanup responsibilities.
4. **Pool reclamation discipline**: Pooled execution stacks may be returned to their origin pool only after every continuation handle, borrow, handler environment reference, and drop obligation attached to that segment has finished.
5. **Scheduler modularity**: An asynchronous scheduler builds on top of the delimited control backend to decide *when* ready continuations run, while synchronous delimited control backends remain completely usable without pulling in any async scheduler or event loop.

### Control and Cleanup Architecture Overview

```mermaid
flowchart LR
    Req["Effect Request op(args)#"] --> Route["Entry Selection (Evidence / Dynamic)"]
    Route --> Direct["Direct Call -> returns Y"]
    Route --> DP["Direct Passing -> reads installed slot"]
    Route --> Cap["Capturing -> suspends to prompt, delivers K"]
    Route --> Async["Async -> spawns child task, returns Future"]
    Cap --> Res["Resume K(Y) -> reinstalls inner handlers"]
    Cap --> Ab["Drop K -> hidden abort unwind + Drop"]
```

## Compiler Implementation Guide

The compiler lowers and checks algebraic effects and error handling across seven coordinated stages:

1. **Operation identity construction**: Build complete operation identities, parameter roles (ordinary, `comptime`, `catch`, `implicit`), return types, and attributes (`^attrs.effects.direct_passing`, `inline`, `async`).
2. **Row and occurrence checking**: Verify each computation's permitted effect row and track exact occurrence ordering for nested handlers of the same operation.
3. **Protocol elaboration**: Resolve handler capabilities through the trait protocol to obtain concrete handler entries, environments, and ABI descriptors.
4. **Category-specific control lowering**: Expand control flow according to the exact contract of each category—direct handling, explicit capture, `async` child work, or install-time direct passing.
5. **Independent error and non-local exit verification**: Type-check error-qualified values, `!` propagation, `! { ... }` elimination, and lexical `return`/`break`/`continue` targets separately from effect handler resumption.
6. **Reachability, cleanup, and outer re-supply analysis**: Compute reachable dependencies across suspension points, build deterministic unwind/abandonment drop plans, and track which outer effect entries must be refreshed at resumption sites.
7. **ABI-faithful codegen and pipeline verification**: Deliver protocol-compatible call interfaces to code generation and let the target pipeline run its target-specific compliance checks (such as empty effect rows on C ABI exports).

Entries belonging to different effect ABI categories must never be treated as interchangeable solely because they share the same surface result type `Y`. Stripping ABI attributes to coerce an effect entry into a raw function pointer loses required handler, resumption, or cleanup contracts and is forbidden.
