# Handling Capabilities and Protocol Integration

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/algebraic-effect-and-delimited-continuation/handling-capability.md)

## Overview

Inline `expr# { ... }` and `expr! { ... }` blocks are convenient when a handler is written directly at the call site, but real libraries frequently package stateful handlers, reusable policies, stack pools, or asynchronous runtimes as concrete objects. Flurry connects such library-defined handler objects to computations through trait protocols and handler-capability syntax.

A handling capability describes *which* requests or errors an object is able to answer; installation via `.use(handler)` determines *which concrete instance* services a specific computation, which occurrence layer it occupies, how its environment is accessed, and how cleanup runs when the handled scope exits.

## Syntax

```text
handler_bind -> pattern handles expr
handler_application -> expr.use(expr)
effect_handle -> expr# { case_arm* }
error_handle -> expr! { error_arm* }
```

Multiple capabilities after `handles` are combined with `and` (for example, `let h handles LimitErr and Log = ...;`). A `handler_bind` pattern can be nested inside ordinary destructuring patterns such as tuples or struct patterns. Function signatures continue to declare effect and error requirements through `#row` and `!row` qualifiers on return types, not through `handles` clauses on parameters.

## Formal Specification

### Division of Labor Between Traits and Elaboration

Flurry splits handler objects cleanly between the trait system and elaboration:

1. **Trait protocol layer**: Trait declarations specify the required entry points (methods, associated types, and receiver/resource contracts), and `impl` blocks supply concrete behavior for each handler type.
2. **Elaboration layer**: At each `.use(handler)` installation site, elaboration resolves the selected implementation, binds the handler instance (its receiver and captured state), and wires each required entry to the corresponding error or effect handling site.

Crucially, trait resolution and row elimination are distinct checks:

- **Standard trait resolution**: Selecting an implementation follows the ordinary visibility, constraint, and coherence rules defined in [Implementation Resolution](../traits/implementation-resolution.md) and [Coherence](../traits/coherence.md).
- **Installation verification is still mandatory**: Finding a matching trait implementation does not automatically erase an error or effect row. Elaboration at the installation site must still verify complete tag coverage (or legal outer routing for residual tags), result-type delivery (`Y`, `A`, `B`), outer effect/error obligations of the handler implementation itself, continuation resumption contracts, and resource ownership/liveness.
- **Capability annotations describe—never synthesize**: A `pattern handles expr` annotation constrains and documents the handling capability of the bound object; it does not synthesize missing implementations that the underlying type does not possess.
- **Scoped activation only**: Binding a variable with `let h handles Op = ...;` does not globally or implicitly install `h` across the enclosing scope or program. The handler only takes effect for computations explicitly connected to it through `.use(h)` (or an explicit inline handler block).

### Environments, State, and Entry Categories

Handler receivers and captured state obey Flurry's standard parameter-passing and resource rules:

- **Stateful sequential access**: When a handler method takes `*self` (or mutates interior state permitted by its contract), consecutive synchronous requests within the same handled computation can observe and update the same handler instance.
- **Concurrent access under `async`**: When multiple asynchronous child tasks share access to the same handler environment, sharing, copying, ownership transfer, or serialization must satisfy the actual resource and concurrency contracts of the captured objects.
- **Distinct entry categories**: The protocol preserves the exact ABI boundary between different kinds of handler entries:

| Entry category | Inputs delivered to entry | Required output / control contract | Substitutable by an untyped function pointer? |
|---|---|---|---|
| Error handling entry | Unwrapped error payload `E` (plus handler environment) | Replacement result compatible with the handled expression's result type | No — only invoked on the error tag path |
| Direct effect entry | Operation arguments `X` (plus handler environment) | Operation result `Y`; runs in the outer effect context | No — requires outer-context routing and occurrence discipline |
| Capturing effect entry | Operation arguments `X`, handler environment, and single-shot `builtin.Continuation` | Overall handled result `B`, honoring single-shot consumption, resumption, or abandonment | No — requires delimited control boundary and unwind protocol |
| Direct-passing entry | Handler environment at installation time | Value `Y` computed once before the body runs | No — must evaluate at installation rather than per request |

Because each category carries different control, liveness, and routing invariants, an undifferentiated raw function pointer can never stand in for these typed entries.

### Capability Binding Composition and Destruction Rules

When combining multiple handling capabilities in a single binding pattern:

1. **Conjunction with `and`**: Writing `let h handles CapA and CapB = expr;` asserts that the bound object satisfies both handling capabilities simultaneously.
2. **Nested destructuring**: Because `handler_bind` is a first-class pattern production (`pattern handles expr`), it composes with tuple and struct patterns (for example, `let (err_h handles LimitErr, log_h handles Log) = make_pair();`).
3. **No implicit installation**: Declaring `let h handles Cap = ...;` checks capability conformance at the binding site but never activates `h` automatically across the surrounding block. Installation always happens explicitly through `.use(h)`.
4. **Scoped lifetime of installed receivers**: During `comp.use(h)`, the handler object `h` must remain valid for the entire dynamic extent of `comp` (and across any escaping continuation that references `h`'s environment). If `h` owns resources with `Drop`, those resources are cleaned up once when `h` leaves scope—not duplicated across multiple handled operations.

### Routing Completeness and Outer Context Preservation

Handling through `.use(handler)` enforces the exact same routing discipline as inline `# { ... }` and `! { ... }` blocks:

- **Operation groups preserve individual identities**: An `effect enum` is a grouping mechanism for declarations and rows. Installing a handler for either a single variant (`#Group.op`) or an entire group (`#Group`) preserves the full instantiated operation identity and occurrence order of each individual operation.
- **Outer environment for handler bodies**: If a handler implementation requests an operation with the same name it is handling, that request resolves against the *outer* environment surrounding the installation site—never recursively back into the same handler layer.
- **Partial handling leaves residuals intact**: A handler eliminates only the operations or errors it actually covers. Any uncovered effect must have a legal outer handler route, and any uncovered error must have a legal residual propagation path. Implementing unrelated methods on the same handler object never silently erases other tags from the computation's rows.

For the formal type-level contract of handler types and row subtraction, see [Handler Contracts](../type/handlers.md).

## Common Examples

### Connecting a Stateful Trait Implementation to an Effect

In this example, `ProvideNumber` is an ordinary user-defined trait—not a special compiler-magic effect protocol. An inline handler block delegates each `next_number` request to a stateful `Counter` instance:

```flurry
trait ProvideNumber {
    fn provide(*self) -> u32;
}

struct Counter {
    value: u32,
}

impl ProvideNumber for Counter {
    fn provide(*self) -> u32 {
        let result = self.value.*;
        self.value.* += 1u32;
        result
    }
}

effect next_number() -> u32;

fn total() -> #[next_number] u32 {
    let first = next_number()#;
    let second = next_number()#;
    first + second
}

test stateful_counter_handler {
    var counter = Counter { value: 10u32 };
    let result = total()# {
        next_number() => counter.provide(),
    };
    println("{} {}", result, counter.value);
}
```

This prints `21 12`. Both `next_number()` requests call `counter.provide()` on the same `Counter` instance, receiving `10u32` then `11u32`, while leaving `counter.value` at `12u32`. The trait provides the stateful behavior, and the handler block connects the effect operation to that method.

### Capability Binding (`handles`) and `.use(handler)` for Error Handling

Here an error-handling interface is defined explicitly via a trait with a `where` clause, bound with a `handles` capability annotation, and installed with `.use(handler)`:

```flurry
trait HandleError
where E, R
{
    fn handle_error(*self, value: E) -> R;
}

enum LimitErr {
    TooLarge(u32),
}

struct ClampTo {
    limit: u32,
}

impl HandleError<LimitErr, u32> for ClampTo {
    fn handle_error(*self, value: LimitErr) -> u32 {
        value match {
            .TooLarge(_) => self.limit.*,
        }
    }
}

fn checked_count(value: u32) -> !LimitErr u32 {
    if value <= 8u32 {
        value
    } else {
        error LimitErr.TooLarge(value)
    }
}

test capability_error_use {
    let handler handles LimitErr = ClampTo { limit: 8u32 };
    let result = checked_count(12u32).use(handler);
    println("{}", result);
}
```

This prints `8`. On a successful call such as `checked_count(5u32).use(handler)`, `handle_error` is not invoked and `5u32` is returned directly. On failure, the error value is routed through the selected `ClampTo` instance. Even though `.use(handler)` shares uniform installation syntax with effect handlers and stack pools, `LimitErr` retains its independent error-qualified result ABI and is never converted into a resumable effect request.

### Preserving Outer Supply When Transforming Requests

Continuing with `next_number` and `total` from above:

```flurry
fn total_with_offset() -> #[next_number] u32 {
    total()# {
        next_number() => {
            let outside = next_number()#;
            outside + 1u32
        },
    }
}

test layered_offset_handler {
    let result = total_with_offset()# {
        next_number() => 5u32,
    };
    println("{}", result);
}
```

This prints `12`. Inside `total_with_offset`, the inner handler intercepts `next_number`, requests `next_number` from the *outer* environment (getting `5u32`), and adds `1u32` to deliver `6u32` twice. Because the inner arm itself requests `next_number` from outside, `total_with_offset` still declares `#[next_number] u32` in its signature; installing a transforming handler never erases its own outer effect requirement.

### Installing Multiple Handlers via Chained `.use(...)`

When a computation requires more than one capability (for example, an error handler and an explicit stack pool or runtime), `.use(...)` calls compose cleanly from inner to outer:

```flurry
enum BoundsErr {
    Negative,
}

trait HandleBounds {
    fn recover(*self, err: BoundsErr) -> u32;
}

struct ZeroOnBounds {}

impl HandleBounds for ZeroOnBounds {
    fn recover(*self, err: BoundsErr) -> u32 {
        err match {
            .Negative => 0u32,
        }
    }
}

effect step(catch k: builtin.Continuation) -> u32;

fn compute_bounded(flag: bool) -> #[step] !BoundsErr u32 {
    let n = step()#;
    if not flag {
        return error BoundsErr.Negative;
    }
    n + 1u32
}

test chained_use_layers {
    let bounds_handler handles BoundsErr = ZeroOnBounds {};
    let outcome = (compute_bounded(false)# {
        step(k) => {
            resume 41u32;
        },
    }).use(pool);
    let final_value = outcome.use(bounds_handler);
    println("{}", final_value);
}
```

This prints `0`. The inner `.use(pool)` supplies stack storage for the capturing effect `step`, producing `!BoundsErr u32`; the outer `.use(bounds_handler)` eliminates `BoundsErr` via its error-handling entry without ever mixing the error protocol with continuation capture.

### Combining `handles` with Multiple Capabilities (`and`)

```flurry
enum QuotaErr {
    Exceeded,
}

enum FormatErr {
    BadHeader,
}

trait HandleQuota {
    fn handle_quota(*self, err: QuotaErr) -> u32;
}

trait HandleFormat {
    fn handle_format(*self, err: FormatErr) -> u32;
}

struct FallbackPolicy {
    default_value: u32,
}

impl HandleQuota for FallbackPolicy {
    fn handle_quota(*self, err: QuotaErr) -> u32 {
        err match {
            .Exceeded => self.default_value.*,
        }
    }
}

impl HandleFormat for FallbackPolicy {
    fn handle_format(*self, err: FormatErr) -> u32 {
        err match {
            .BadHeader => self.default_value.*,
        }
    }
}

fn parse_with_quota(ok_quota: bool, ok_format: bool) -> ![QuotaErr, FormatErr] u32 {
    if not ok_quota {
        return error QuotaErr.Exceeded;
    }
    if not ok_format {
        return error FormatErr.BadHeader;
    }
    100u32
}

test combined_capability_binding {
    let policy handles QuotaErr and FormatErr = FallbackPolicy { default_value: 7u32 };
    let value = parse_with_quota(true, false).use(policy);
    println("{}", value);
}
```

This prints `7`. One `FallbackPolicy` instance satisfies both `QuotaErr` and `FormatErr` through one single shared environment; exiting the scope drops `policy` once rather than once per handled capability.

### Rejected Cases

```flurry
enum AuthErr {
    Denied,
}

struct EmptyHandler {}

fn need_auth() -> !AuthErr u32 {
    error AuthErr.Denied
}

-- Rejected 1: EmptyHandler does not implement the required handling capability for AuthErr.
fn missing_capability() -> u32 {
    let h handles AuthErr = EmptyHandler {};
    need_auth().use(h)
}

-- Rejected 2: Binding a handler does not implicitly install it for subsequent calls.
fn uninstalled_handler() -> u32 {
    let handler handles LimitErr = ClampTo { limit: 8u32 };
    let _ = handler;
    checked_count(12u32)!
}
```

In the first case, the `handles AuthErr` annotation cannot manufacture a missing protocol implementation. In the second case, binding `handler` does not implicitly handle `LimitErr` for `checked_count(12u32)!`; without `.use(handler)` or `! { ... }`, the function lacks a legal boundary to propagate `LimitErr`.

## Key Differences from Rust, Zig, C, and C++

- **Trait/interface carriers**: Rust traits, C++ virtual interfaces or template policies, Zig comptime interfaces, and C function-pointer tables can all package stateful handler objects. See [Rust Traits](https://doc.rust-lang.org/reference/items/traits.html).
- **Installation-site control contracts**: What distinguishes Flurry's handling capability layer is the elaboration contract at `.use(handler)` and `# { ... }`. Ordinary method dispatch or vtable lookup does not by itself track error-row or effect-row subtraction, preserve shadowed occurrence layers, bind outer handler contexts, or enforce single-shot continuation resumption and cleanup.

## Runtime Implementation Design Guide

At runtime, a handler installation binds the resolved entry points together with a single shared handler environment:

1. **Single environment construction**: Evaluate the handler expression in `expr.use(handler)` exactly once. If the handler supplies multiple operations (for example, all variants of an `effect enum`, or both scheduling and stack-pool entries on a runtime), every entry references the same underlying object identity rather than copying the handler per operation.
2. **Category-appropriate invocation**:
   - Direct effect entries receive operation arguments and the environment pointer directly.
   - Error entries are invoked only on the error branch of the tagged result.
   - Capturing entries receive the environment together with the single-shot continuation handle according to the delimited control protocol.
   - Direct-passing entries are evaluated once at installation to populate their value slots.
3. **Single cleanup on scope exit**: When the handled computation exits (normally or via unwinding/abandonment), clean up the shared handler environment at most once according to its remaining ownership obligations—never once per handled operation entry.

### Protocol Elaboration Flow

```mermaid
flowchart TD
    Site["Installation Site: expr.use(handler)"] --> Cap["Extract target rows & handler capabilities"]
    Cap --> Res["Standard trait impl resolution (coherence + bounds)"]
    Res --> Cat{"Classify entry ABI category"}
    Cat -->|"Error"| ErrPath["Wire error-tag branch only"]
    Cat -->|"Direct"| DirPath["Wire evidence entry in outer context"]
    Cat -->|"Capturing"| CapPath["Wire prompt boundary + Continuation handoff"]
    Cat -->|"Direct passing"| DpPath["Evaluate once at install -> populate slot"]
    ErrPath --> Verify["Verify row coverage, outer effects, resource cleanup"]
    DirPath --> Verify
    CapPath --> Verify
    DpPath --> Verify
```

## Compiler Implementation Guide

Elaborating handler capabilities and `.use` applications follows seven stages:

1. **Extract capability requirements**: Gather declared capability annotations from `pattern handles expr` bindings and the required error/effect rows from the target expression of `.use(handler)`.
2. **Resolve via standard trait resolution**: Select the governing `impl` using normal trait coherence and resolution rules, yielding associated types, receiver adaptation, substitutions, and environment requirements.
3. **Classify entries explicitly**: Construct distinct typed descriptors for error handlers, direct operation entries, capturing operation entries, async task entries, or install-time direct-passing values.
4. **Verify row coverage and occurrence order**: Subtract handled tags from the target row, verify that every uncovered tag has a valid outer route or propagation boundary, and preserve occurrence indices for shadowed operations.
5. **Check handler resource obligations**: Verify receiver mutability, shared/concurrent access constraints, move/liveness across calls, and single-owner cleanup on all exit paths.
6. **Bind handler-body outer context**: Type-check any errors or effects produced by the handler implementation itself against the enclosing context outside the installation site.
7. **Deliver typed ABI descriptors**: Hand explicit entry categories to the ABI and lowering layers—never erase control contracts into generic method calls.

In incremental compilation, cached handler-entry resolutions must depend on both the selected `impl` identity and the handler environment's interface. Sharing an operation name and return type `Y` is never sufficient to reuse a cached handler entry across different implementations or environments.
