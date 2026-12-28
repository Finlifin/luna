# Handler Type and Resumption Contracts

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/type/handlers.md)

## Overview

A **handler** specifies how a computation proceeds when it raises an error or invokes an algebraic effect operation. Grounded in algebraic effects and delimited continuations, handlers decouple *declaring* an effect from *interpreting* it, giving Flurry structured, statically typed control-flow abstractions.

To read or verify a handler's type accurately, always keep **three distinct result types** separated:

1. **`Y`:** The value returned by a single effect operation back to its call site inside the handled body.
2. **`A`:** The normal completion result of the handled body itself.
3. **`B`:** The final result delivered by the entire handler expression.

Error handling, direct-return effect handling, and resumable deep effect handling each enforce different control-flow topologies. None of them can be reduced simplistically to "delete a label from a row."

## Syntax

```text
error_handle  -> expr! { error_arm* }
effect_handle -> expr# { case_arm* }
case_arm      -> pattern => (block | statement)
```

For full handler protocol syntax (including `catch` arms in `error_handle` and `.use(...)` handler application), see [Error Handling](../algebraic-effect-and-delimited-continuation/error-handling.md) and [Algebraic Effects](../algebraic-effect-and-delimited-continuation/algebraic-effect.md).

Note that the symbols `k`, `Comp`, `Error`, `Return`, `Request`, and `Handle` used in the formal typing and operational rules below are **compiler-internal and specification notations**. They do not define a public source-level continuation API or new surface syntax for normal-return arms.

## Formal Definition

Handler capability wiring is delivered by [Trait Protocols and Elaboration](../traits/protocols.md). The type rules below govern the resulting handler semantics: result delivery, row elimination, forwarding, and continuation resumption.

### 1. The Three Result Roles (`Y`, `A`, `B`)

| Symbol | Meaning | Role in Handler Typing |
|---|---|---|
| `Y` | Return type of a single effect operation `op(X) -> Y` | Input type supplied when returning to (or resuming) the operation's call site inside the body |
| `A` | Normal completion type of the handled body | Input to the normal-return path (`on_return`) when the body finishes without unhandled errors/effects |
| `B` | Overall result type of the entire handler expression | Delivered to the enclosing caller after handling completes |

**Default identity return rule (`B = A`):** By default, a handler preserves the body's normal completion value (`B = A`). To transform `A` into a different result type `B`, the handler must provide an explicit normal-completion transformation—changing only the return type of an effect arm does **not** transform the body's normal return path. Meanwhile, the operation's own return type `Y` is fixed by the effect's signature and never changes to `B`.

### 2. Error Handlers (`expr! { ... }`)

An error handler splits the body's error-qualified type into `Error(⟨e: P | ρ⟩, A)`, requiring **`Lacks(ρ, e)`**, where `P` is the payload of error label `e` and `ρ` is the remaining error row:

```text
success : A -> Error(σ, B)
on_e    : P -> Error(σ, B)
forward : EmbedError(ρ, σ)
result  : Error(σ, B)
```

Step-by-step contract:

1. **Normal path (`success`):** If the body succeeds with `a: A`, the handler produces `Error(σ, B)` (by default returning `a` directly when `B = A`).
2. **Handled error (`on_e`):** If the body fails with `e(p)`, execution transfers immediately to `on_e(p)`—code in the body after the failing expression **never resumes**—producing an alternative `Error(σ, B)` result for the entire expression.
3. **Unhandled errors (`forward`):** Every remaining error in `ρ` retains its exact identity and payload and embeds into the output error row `σ` via `EmbedError(ρ, σ)`.
4. **Independent output row (`σ`):** `σ` is independent of `ρ`; the handler arms themselves may re-raise `e` or introduce new error labels into `σ`.

### 3. Direct-Return Effect Handlers

When an effect arm returns a `Y` directly without capturing or manipulating a continuation:

- Given operation signature `X -> Y`, the arm has type `X -> Comp(ε, Y)`.
- Once the arm produces `y: Y`, control returns immediately to the operation's call site inside the body, and the body continues running under the same handler.
- **Arm runs outside the handler boundary:** The arm executes **outside** the current handler's own boundary, so any effect requested inside the arm resolves against the enclosing outer row `ε` (never re-entering the handler being defined).
- **Zero continuation allocation:** Direct-return handling exposes no continuation at the source level and lowers to ordinary function calls/returns (or direct-passing handler pointers). Having an effect in a type **never** implies heap allocation or stack capture on every call.

### 4. Resumable Deep Handlers

Flurry's general resumable handlers follow **deep handler** semantics:

```text
body        : Comp(⟨a | ε⟩, A)
on_return   : A -> Comp(ε, B)
operation a : X -> Y
resume k    : Y -> Comp(ε, B)
on_a        : (X, k) -> Comp(ε, B)
result      : Comp(ε, B)
```

Key semantic guarantees of deep handlers:

1. **Re-installation on resume:** `on_a` executes outside the current handler boundary. When `on_a` invokes `resume k(y)`, the resumed body executes with the **same handler re-installed**, so subsequent `a` operations in the body are again intercepted by this handler, and `k(y)` returns `Comp(ε, B)`.
2. **Outer same-label layers remain intact:** The outer row `ε` **may still contain `a`**; deep effect handling does **not** require `Lacks(ε, a)`. Eliminating one layer of `a` leaves any outer layer of `a` completely accessible to `on_a` and `on_return`.
3. **One-shot linearity of continuations:** A resumption capability `k` is strictly **one-shot (`Once`)** and cannot be copied or invoked twice. Each subsequent suspension inside the resumed body yields a **fresh** continuation.
4. **Reachability-governed escape and explicit stack pools (DR-0018):** A captured continuation may escape past the handler's original installation frame **only** when its actual reachability dependencies (required stack memory and captured runtime environments) remain statically valid. When binding an explicit stack pool via `.use(pool)` (DR-0018), `std.runtime.StackPool` is a `pub unsafe trait`, and:
   ```flurry
   acquire_stack(*self, min_bytes: usize) -> &self !StackPoolErr StackSlot
   ```
   attaches an `&self` reachability dependency to the acquired `StackSlot`, statically preventing any escaping continuation from outliving its source stack pool (for stack-overflow protection and `BoundedStackPool` / `GuardedStackPool` contracts, see [Effect ABI](../algebraic-effect-and-delimited-continuation/effect-abi.md)).
5. **Outer supply on resumption:** Resuming re-installs the handler's internal routing while supplying outer effect entries from the **resumption site**; already-saved ordinary local values and fixed runtime object identities inside the suspended stack remain unchanged.
6. **Abandonment cleanup vs. user error ABI:** Dropping/abandoning an unresumed continuation runs all pending cleanup (`Drop` / `defer`) along a hidden **abort unwinding channel** completely independent of the user-visible `!E T` error ABI.
7. **Tail vs. non-tail resumption:** `resume` guarantees **tail-resumption** optimization when in tail position; an explicit non-tail resumption retains the continuation waiting for the final `B`.
8. **Raw `builtin.Continuation` contract:** `builtin.Continuation` exposes no public type parameters; low-level explicit operations on it carry an `unsafe` contract and must never infer from a uniform type name that arbitrary payload types are safely resumable. For full operational details, see [Multi-Prompt Delimited Continuations](../algebraic-effect-and-delimited-continuation/multi-prompt-delimited-continuation.md).

### 5. Partial Handling and Lexical Forwarding

Effect routing obeys **lexical scope**, never dynamic name capture:

| Scenario | Normative Routing Rule |
|---|---|
| **Open effect row parameter passed to a combinator** | The caller delivers handler entries for the callback's open row according to the caller's lexical environment. If the combinator installs an internal handler for the *same* effect name, the combinator's own requests use its internal handler, while the callback **continues to use the caller's outer handler**—even when the open row instantiates to include that exact same effect. |
| **Explicit outward forwarding** | Forwarding a request past an inner handler requires explicit routing evidence recording *which layer* is crossed. Knowing merely that the outer row contains the label does not uniquely determine the route. |
| **Missing arms or uncovered guards** | Any operation (or guarded pattern case) not handled by the inner handler requires outward forwarding evidence; the output row retains every label that may escape, and the program is rejected statically if no outer handler entry exists. |
| **Deep wrapper preservation on forward** | When an inner handler forwards an unhandled request `b` outward and the outer handler supplies `Y`, the body must continue running **under the inner handler `H`**. Therefore, the forwarded continuation is wrapped so that resuming it re-installs `H`—never passing a bare unwrapped continuation outward. |
| **Handler construction & arm checking** | Constructing the handler, installing it, and evaluating each arm are checked in their respective enclosing expression environments; the fact that a handler eliminates label `a` from its body never erases `a` from the handler's own outer setup or arm expressions. |

## Common Examples

### Separating `Y`, `A`, and `B` with Nested Same-Label Effect Handlers

In this example, the effect operation `read_number` returns `Y = u32`, while the body `both_small` returns `A = bool`, making the separation between `Y` and `A`/`B` immediately visible:

```flurry
effect read_number() -> u32;

fn both_small() -> #[read_number] bool {
    let first = read_number()#;
    let second = read_number()#;
    first < 10 and second < 10
}

fn checked_with_outer_input() -> #[read_number] bool {
    both_small()# {
        read_number() => {
            println("inner request");
            let outside = read_number()#;
            outside / 2
        },
    }
}

test {
    let accepted = checked_with_outer_input()# {
        read_number() => {
            println("outer request");
            12
        },
    };
    println("accepted: {}", accepted);
}
```

Output sequence:

```text
inner request
outer request
inner request
outer request
accepted: true
```

Examine each type and control transfer:

1. Each `read_number()` arm returns `Y = u32` (`12` in the outer arm, `12 / 2 = 6` in the inner arm).
2. `both_small` resumes after the first `read_number()#` (receiving `first = 6`), performs a second `read_number()#` (still handled by the **inner** handler because deep handlers re-install themselves), receives `second = 6`, and completes normally with `A = true` (`bool`).
3. Because the handlers leave normal completion unchanged, `B = A = bool`.
4. Crucially, the inner arm's own `read_number()#` executes **outside** the inner boundary and routes to the outer handler; if the arm executed inside its own boundary, the first request would infinitely recurse into itself.

### Contrasting Error Handlers: Non-Resuming Abort to Replacement `B`

Unlike an effect arm (which delivers `Y` back to the call site), an error handler arm aborts the remainder of the failing computation and delivers the final replacement result `B`:

```flurry
enum InputErr {
    Missing,
}

fn require_input(present: bool) -> ![InputErr] u32 {
    if present {
        5
    } else {
        error InputErr.Missing
    }
}

fn process_input(present: bool) -> ![InputErr] u32 {
    let value = require_input(present)!;
    println("after input");
    value * 2
}

test {
    let value = process_input(false)! {
        .Missing => 0,
    };
    println("result: {}", value);
}
```

Output: `result: 0` (the line `after input` is never printed). Here `0` is the handler's final result `B` replacing the failed `process_input` computation—not a `Y` fed back into `require_input` to continue multiplying by `2`.

### Rejected Example: Type Mismatch Between Operation Result `Y` and Body Result `A`

```flurry
effect read_number() -> u32;

fn bad_arm_type() -> bool {
    let flag = both_small()# {
        -- Compile error: `read_number` requires arm result `Y = u32`, not `bool`.
        read_number() => true,
    };
    flag
}
```

In a direct-return handler, the arm must deliver `Y` (`u32`), not the body's normal return type `A` (`bool`). (One-shot continuation transfer and escape checks follow the dedicated reachability and delimited-continuation rules rather than being extrapolated from direct-return arms.)

### Lexical Forwarding Prevents Accidental Capture of a Callback's Effects

When a higher-order combinator installs an internal handler for `read_number` while invoking a caller-provided callback with an open effect row, the callback's requests still route to the **caller's** handler—never accidentally captured by the combinator's private inner handler:

```flurry
effect read_number() -> u32;

fn with_local_ten(callback: fn() -> #E u32) -> #E u32
where E
{
    -- The combinator installs an internal `read_number` handler for its own body,
    -- while `callback` carries the caller's lexical handler entry for `E`.
    let inner_val = (read_number()#)# {
        read_number() => 10,
    };
    inner_val + callback()#
}

test {
    let result = with_local_ten(|| read_number()#)# {
        read_number() => 7,
    };
    -- `inner_val` is 10 (from the combinator's own handler);
    -- `callback()` receives 7 (from the caller's outer handler, NOT 10).
    println("sum: {}", result);
}
```

Output: `sum: 17`. Even though `E` instantiates to `#[read_number]` (the exact same operation name as the combinator's internal handler), lexical routing keeps the two handler layers completely isolated.

### Partial Handling with Guards Forwards Uncovered Cases Outward

When an effect handler arm includes a guard (or handles only a subset of an effect's inputs), any unhandled case requires outward forwarding evidence to an enclosing handler for the same effect, and the enclosing handler's return type `Y` resumes **under the inner handler** (deep wrapper preservation):

```flurry
effect read_tagged(tag: u32) -> u32;

fn handle_zero_only() -> #[read_tagged] u32 {
    -- Handles tag == 0 locally; forwards any tag != 0 to an outer `read_tagged` handler.
    -- Because unhandled tags may escape, the output row STILL includes `#[read_tagged]`.
    (read_tagged(0)# + read_tagged(1)#)# {
        read_tagged(t) if t == 0 => 100,
    }
}

test {
    let total = handle_zero_only()# {
        read_tagged(t) => t * 10,
    };
    println("total: {}", total);
}
```

Output: `total: 110`. The first request (`tag == 0`) is handled locally (`100`); the second request (`tag == 1`) fails the guard and forwards outward (`1 * 10 = 10`). If no outer `read_tagged` handler existed in `test`, the program would be rejected statically because the uncovered guard leaves `read_tagged` in the output row.

### DR-0018 Reachability Protection for Escaping Continuations on Stack Pools

When a resumable handler executes on an explicit stack pool via `.use(pool)`, `StackPool.acquire_stack` returns `&self !StackPoolErr StackSlot`. Because the stack slot—and any continuation suspended on it—carries the `&pool` reachability qualifier, returning or storing that continuation beyond `pool`'s lexical lifetime is rejected statically at compile time, guaranteeing no dangling stack frame can ever be resumed.

### Explicit Error Forwarding Across Multi-Label Error Rows

When an error handler handles one error label `e` out of a wider row `![ParseErr, IoErr] u32`, unhandled errors in the remainder `ρ` (`IoErr`) forward cleanly into the output error row `σ`, and the handler arm may also introduce a new error label (`ConfigErr`):

```flurry
enum ParseErr { InvalidNumber, }
enum IoErr { UnexpectedEof, }
enum ConfigErr { FallbackFailed, }

fn load_port(raw: bool) -> ![ParseErr, IoErr] u32 {
    if raw {
        error ParseErr.InvalidNumber
    } else {
        8080
    }
}

fn load_port_or_fallback(raw: bool, allow_default: bool) -> ![IoErr, ConfigErr] u32 {
    load_port(raw)! {
        ParseErr.InvalidNumber => {
            if allow_default {
                80
            } else {
                error ConfigErr.FallbackFailed
            }
        },
    }
}
```

Trace the exact error-handler typing equation on `load_port_or_fallback`:

- Input splits into `Error(⟨ParseErr | [IoErr]⟩, u32)` with `Lacks([IoErr], ParseErr)`.
- `on_e` handles `ParseErr.InvalidNumber`, returning `Error([IoErr, ConfigErr], u32)`.
- `forward` embeds `[IoErr]` into `[IoErr, ConfigErr]` via `EmbedError([IoErr], [IoErr, ConfigErr])`.
- `success` injects normal `u32` into `Error([IoErr, ConfigErr], u32)`.
- Final result type: `![IoErr, ConfigErr] u32`.

### Comparing Error Handlers, Direct-Return Effect Handlers, and Resumable Deep Handlers

| Property | Error Handler (`! { ... }`) | Direct-Return Effect Handler (`# { ... }`) | Resumable Deep Effect Handler |
|---|---|---|---|
| **Control flow after arm runs** | Aborts remaining body; delivers `B` directly | Returns `Y` to operation call site; body continues | Arm receives `(X, k)`; invoking `resume k(y)` re-installs handler and returns `B` |
| **Requirement on outer row** | `Lacks(ρ, e)` on split remainder; output `σ` independent | Outer `ε` may still contain the same effect label `a` | Outer `ε` may still contain `a`; outer layers remain reachable |
| **Arm execution boundary** | Outside failing body | Outside current handler boundary (requests go to `ε`) | Outside current handler boundary (requests go to `ε`) |
| **Continuation / stack allocation** | None (discriminant branch) | None (direct call / environment pointer) | Delimited prompt; one-shot `k` governed by reachability & DR-0018 |
| **Abandonment cleanup** | Already exited body | Body always continues to normal return or error | Hidden abort unwinding channel independent of `!E T` ABI |

### Explicit Normal-Return Conversion (`A -> B`)

By default, a handler preserves the body's normal completion result (`B = A`). When a handler intends to transform a normal completion of type `A` into a different overall result type `B` (for example, wrapping a `bool` body result into a `u32` summary code), that conversion must be specified explicitly on the normal-return path rather than by changing an operation arm's return type:

- Operation `a` continues to declare `X -> Y` (its call site inside the body still receives `Y`).
- The body still completes normally with `A`.
- The normal-return transformation maps `A -> Comp(ε, B)`.
- Every resumable arm receiving `k: Y -> Comp(ε, B)` (and every non-resuming abort arm) delivers `Comp(ε, B)`.

Changing only an effect arm from `Y` to `B` without a normal-return transformation is a type error, because the body's own normal path still produces `A` and the suspended call site inside the body still expects `Y`.

### Abandonment vs. Resumption Summary

| Continuation Action | Resumes Body? | Cleanup Path Executed | Final Handler Result |
|---|---|---|---|
| **Tail `resume k(y)`** | Yes (handler re-installed; tail-optimized) | Body runs normally until completion or next suspension | `B` produced by resumed computation |
| **Non-tail `resume k(y)`** | Yes (handler re-installed; caller waits for `B`) | Body runs normally; outer arm post-processes returned `B` | `B` returned by the arm |
| **Abandonment (drop `k` without calling)** | **No** | Hidden abort unwinding channel runs pending `Drop` / `defer` cleanups (independent of `!E T` ABI) | `B` returned directly by the arm |
| **Double resumption (`resume k` twice)** | **Rejected statically** | Compile-time affine (`Once`) violation | Program rejected before codegen |

### Resumption Restores Outer Supply Without Altering Captured Locals

When a suspended computation resumes at a different outer call site:

- The inner handler `H` re-installs automatically around the resumed body.
- Outer effect operations requested by `H`'s arms draw their entries from the **resumption site's** active outer handler environment.
- Ordinary local bindings and fixed runtime object identities (`quote` dependencies) already saved on the suspended continuation's frame remain strictly unchanged.

## Key Differences from Rust, Zig, C, and C++

- **C++ exceptions and Rust/Zig error results:** C++ `try`/`catch` and Rust/Zig `Result`/error-union propagation abort the failing stack frame and return an alternative result (analogous to Flurry's `!` error handlers). Neither provides a mechanism to supply a `Y` back to the suspended expression and resume execution in place as Flurry's `#` effect handlers do. See [C++ Draft: Exception Handling](https://eel.is/c++draft/except).
- **Callback protocols in C/C++/Rust/Zig:** Callbacks can emulate direct-return effects for a single layer, but do not provide deep handler re-installation, scoped multi-layer routing, or statically reachability-checked delimited continuations.
- **General algebraic effect calculi:** Flurry's deep handler typing aligns conceptually with standard handler calculi (see [Pretnar, *An Introduction to Algebraic Effects and Handlers*](https://www.eff-lang.org/handlers-tutorial.pdf)), while enforcing Flurry's one-shot linearity, lexical effect-row routing, and DR-0018 stack-pool reachability contracts.

## Runtime Implementation Guide

The core operational semantics of a deep handler `H` (with checked normal-return arm `H.return` and operation arm `H.a`) are governed by three reduction rules:

```text
Handle(H, Return(v)):
    execute H.return(v) outside H

Handle(H, Request(a, x, k)) targeting H:
    execute H.a(x, lambda y: Handle(H, k(y))) outside H

Handle(H, Request(b, x, k)) forwarded outward:
    forward Request(b, x, lambda y: Handle(H, k(y)))
```

Pay strict attention to the third rule:

- It applies **both** to a different operation `b != a` **and** to a same-named operation `a` whose static route targets an **outer** handler layer. Implementations must **never** decide whether `H` catches a request solely by comparing the operation name `b == a`.
- **Direct-return lowering:** Handlers whose arms never suspend or escape lower cleanly to environment pointers and ordinary function calls with zero continuation frame overhead.
- **Resumable lowering:** Resumable handlers establish a delimited prompt boundary, enforce one-shot invocation on the resumption token, validate reachability dependencies on escape, and invoke cleanup/drop handlers along the hidden abort channel whenever a continuation is abandoned.
- **Error handler lowering:** Error handlers lower to discriminant branching and error-payload mapping; every forwarded unhandled error must be mapped cleanly into the output error row's representation with no dropped branches.

## Compiler Implementation Guide

Type-check and lower handlers in eight ordered steps:

1. **Check the handled body:** Determine the body's input error/effect row and normal completion type `A`.
2. **Consume `Split` evidence:** Select the handled error label (with `Lacks`) or exact effect occurrence layer (with commutation evidence).
3. **Establish the arm environment:** Check each handler arm under the outer permitted row `ε` (outside the handler's own boundary); for resumable handlers, bind `resume` with type `Y -> Comp(ε, B)`.
4. **Verify normal completion:** Check `on_return: A -> Comp(ε, B)`, defaulting to identity (`B = A`) when no explicit return transformation is provided.
5. **Check exhaustiveness, guards, and forwarding:** Validate every arm's effects/errors, verify uncovered cases/guards, and construct outward routing evidence for every escaping label.
6. **Wrap continuations for deep semantics:** Emit boundary re-installation wrappers (`Handle(H, k(y))`) around both resumed and forwarded continuations.
7. **Verify resource and continuation safety:** Enforce one-shot (`Once`) consumption of `k`, reachability checks on escaping continuations (including DR-0018 `StackPool` `&self` bounds), outer handler supply at resumption sites, and abandonment cleanup obligations.
8. **Deliver output contracts:** Emit the final output row, result representation `B`, and static/dynamic handler entry mappings.

**Verification test matrix:** Compiler and runtime test suites must independently exercise all eight scenarios below. Checking only that one label disappeared from the output row is insufficient to validate a handler implementation:

| # | Test Scenario | What It Verifies |
|---|---|---|
| 1 | **Normal return (`B = A`)** | Body completes without invoking effects/errors; `on_return` preserves value |
| 2 | **Direct-return effect handling** | Arm returns `Y` directly to call site without continuation allocation |
| 3 | **Same-named outward request from arm** | Arm executes outside handler boundary and routes to outer same-named layer |
| 4 | **Forwarding a distinct label** | Unhandled effect `b != a` crosses handler with wrapped deep continuation `Handle(H, k(y))` |
| 5 | **Second request after resumption** | Confirms deep handler re-installation on resumed body |
| 6 | **Uncovered guard forwarding** | Guard mismatch keeps label in output row and forwards safely outward |
| 7 | **Explicit `A -> B` transformation** | Normal-completion path transforms `A` into `B` while preserving operation return `Y` |
| 8 | **Illegal double resumption** | Static rejection when a one-shot continuation `k` is invoked more than once |
