# Closure Environments, Invocation, and Cleanup

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/functions/closure-environments.md)

## Introduction

A closure environment stores the values that a closure still requires after the point where it is constructed. Those captured entries may be plain scalar values, owned objects carrying cleanup responsibilities (`Drop`), or pointers that depend on external storage.

Invoking a closure can have very different effects on its environment: a call may merely read captured values, mutate external objects reachable through captured pointers, or move non-`Copy` values out of the environment. Consequently, whether a closure may be invoked again depends on the actual post-call state of its environment and contracts rather than on a fixed nominal tag assigned to the lambda expression.

This specification defines the complete lifecycle of a closure environment—how the environment binds to its callable body, how invocations transform environment state, how remaining responsibilities are cleaned up on scope exit, and what obligations apply when a closure escapes its defining scope.

## Syntax

```text
closure_type -> %closure_context expr
closure_context -> expr | { environment_binding* }
environment_binding -> id : expr (= expr)?
lambda -> |anchored_parameter*| (-> expr)? expr
application -> expr(argument*)
```

An explicit environment binding has the form `%{name: T = value} F`. It specifies each binding required by the callable body `F`, its type `T`, and optionally the source expression `value` from which that binding is supplied. The full typing and subtyping relations of closure contexts are specified in [Closure Qualification](../type/qualified-types/closure-type.md).

### Syntactic Forms at a Glance

| Form | Meaning | Typical Role |
|---|---|---|
| `%{a: T1, b: T2} fn(P) -> R` | Concrete closure type with named environment fields | Explicit closure type annotation or return signature |
| `%{a: T1 = src} fn(P) -> R` | Concrete closure type recording binding origin | Preserving dependency between environment fields and outer inputs |
| `%c fn(P) -> R` | Environment-parameterized closure type (`c: Type.vars.Closure`) | Higher-order function accepting both capturing and non-capturing callbacks |
| `fn(P) -> R` | Environment-free callable type (equivalent to `%{} fn(P) -> R`) | Plain functions and non-capturing lambdas |

## Formal Definition

### Environment and Body

The qualified type `%c F` preserves both the callable body signature `F` and its environment context `c`.

1. **Empty-environment elimination**: When `c` is empty (`%{}`), the qualification is eliminated, so `%{} F` is equivalent to `F`.
2. **No optimization-driven erasure**: A non-empty environment MUST NOT be treated as an environment-free value in the source language merely because a particular optimizer pass happens to eliminate or constant-fold its physical storage. Type legality and contract checking are governed strictly by source-level semantic captures.
3. **Order-sensitive structural comparison**: Contexts are compared according to a dependency-valid declaration order. Local environment binding names may be consistently alpha-renamed without changing type identity, whereas external object identities referenced by dependencies MUST NOT be arbitrarily substituted.
4. **Type equivalence vs. value equality**: Two closures having equivalent environment types do NOT necessarily hold the same runtime environment values. For example, two closures of type `%{offset: u32} fn(u32) -> u32` may store different offsets, and two closures capturing pointers of type `*u32` may point to distinct objects with different lifetimes and content versions.

#### Separation from CMTT Code Contexts

Closure environments and Contextual Modal Type Theory (CMTT) code contexts govern completely different stages and objects:

| Dimension | Closure Environment (`%c F`) | CMTT Code Context (`< ctx \|- T >`) |
|---|---|---|
| Stage | Runtime callable carrying live values and resource responsibilities | Comptime code value describing bindings required when code is spliced |
| Storage | Holds actual values, moved resources, or pointers acquired at closure creation | Holds no preexisting runtime storage; describes symbolic ports to be bound at splice time |
| Substitution | Alpha-renaming of local field names preserves external object identities | Explicit or implicit substitution maps context ports to target runtime bindings |
| Interchangeability | Cannot be treated as quoted code | Cannot be treated as preexisting runtime closure storage |

#### Context Equivalence, Alpha-Renaming, and Identity Rules

When checking whether two closure types `%c1 F1` and `%c2 F2` are equivalent, the compiler applies four deterministic rules:

| Comparison Case | Equivalent? | Normative Basis |
|---|---|---|
| `%{} fn(u32) -> u32` vs. `fn(u32) -> u32` | Yes | Empty-environment elimination |
| `%{a: u32} fn(u32) -> u32` vs. `%{b: u32} fn(u32) -> u32` | Yes | Consistent alpha-renaming of local environment bindings |
| `%{p: *u32 = x.ref} fn() -> u32` vs. `%{p: *u32 = y.ref} fn() -> u32` (distinct `x`, `y`) | No (distinct dependency origins) | External object identities MUST NOT be arbitrarily substituted |
| `%{x: u32} fn() -> u32` optimized to constant vs. `fn() -> u32` | No | Source-level non-empty environment cannot be erased by backend optimization |

These rules ensure that type equivalence remains purely structural for local field names while remaining sound for reachability and pointer provenance. For full subtyping and qualification rules, see [Closure Qualification](../type/qualified-types/closure-type.md) and [Type Identity](../type/type-identity.md).

### Post-Call State

In Flurry, `Once` restricts any single resource responsibility to being consumed at most once; it does NOT forbid repeated reads before consumption. Whether a closure can be invoked again is determined by checking whether the body's operations and delivered contracts can still be satisfied under the environment state produced by the previous call.

- **Reading `Copy` captures**: Copying a `Copy` value out of the environment leaves the environment slot intact. If no other precondition changes, the closure remains callable under the same entry conditions.
- **Mutating through a captured pointer**: The pointer capture itself remains in the environment, while the pointed-to object transitions to a new state and content version. Any subsequent call must re-establish its access permissions and operational preconditions against that updated state.
- **Moving out a non-`Copy` capture**: If the body transfers a non-`Copy` capture by value, that environment field enters the moved-out state upon call completion. A subsequent call cannot demand the same responsibility again unless that slot is somehow re-established by a valid contract (which an unparameterized re-invocation does not do).
- **Observing through a valid pointer**: Reading an object through a captured pointer does not consume the target's ownership responsibility; however, the target object must remain alive and accessible at the next invocation.

#### Distinct Effects for Construction, Invocation, and Destruction

Construction, invocation, and destruction are three separate operations, each with its own memory effects, purity, and resource contracts:

- **Construction** acquires each captured place (copying `Copy` values, moving non-`Copy` values, recording pointer dependencies). Constructing a closure that captures only a pointer may be cheap and free of side effects on the pointee.
- **Invocation** executes the closure body against the current environment state and explicit call arguments. Even if construction was read-only, invocation may write through a captured pointer or consume an owned field. One MUST NOT infer from read-only construction that the callback itself is read-only.
- **Destruction** runs cleanup on whichever owned responsibilities still remain in the environment at scope exit.

#### Post-Call State Summary

| Body Behavior | Environment State After One Call | Basis for Subsequent Calls |
|---|---|---|
| Reads `Copy` capture(s) | Original captures remain available and unchanged | Same entry conditions remain satisfied |
| Mutates external object through captured pointer | Pointer capture remains valid; target object state and content version change | Re-check access permissions and preconditions against the new target state |
| Moves out a non-`Copy` capture | Corresponding environment field is marked moved-out | Cannot demand the same responsibility again |
| Moves out a capture only on one control-flow branch (or only on an error return) | Post-call join records the field as possibly moved-out | Subsequent call is rejected unless proven to execute only on paths where the field remained live |
| Leaves scope without ever being invoked | Environment retains all responsibilities acquired at construction | Cleaned up directly without executing the body |

#### Resource Capabilities vs. Call Repeatability

`Once`, `Clone`, and `Copy` are resource capabilities of values (see [Once, Clone, and Copy](../resource-management/once-clone-copy.md)):

- `Once` MUST NOT be interpreted as "this closure may be read at most once." A closure whose environment holds a `Once` value can be called repeatedly if the body only observes it without consuming it.
- Even when every captured field implements `Clone`, the compiler MUST NOT implicitly clone the environment before a repeated invocation. Re-executing an existing callable and cloning a callable value into an independent duplicate are two distinct operations; any cloning must be requested explicitly.

#### Error-Path Consumption and Effect-Exit Interaction

A closure body may exit not only through a normal return value, but also through an error return (`!E T`), an optional propagation (`?T`), or an algebraic effect suspension/abort:

- **Per-exit state transitions**: Every exit path records its own post-call environment state. If a closure moves out a non-`Copy` capture on an error path (`error ...`) while keeping it live on the normal path, the merged post-call state after catching the error reflects that the field is no longer held.
- **Repeatability requires all exits**: A closure satisfies `repeatable(f)` only if **every** normal return and **every** error return preserves all capture responsibilities required by the next call (see [Higher-Order Interfaces](higher-order-functions.md#contract-preservation)).
- **Cleanup on error exit**: When a closure fails with an error and its caller subsequently drops the closure, cleanup inspects the post-error environment state—dropping only fields that were NOT already consumed along that error path.

### Cleanup

Environment cleanup obeys deterministic, source-observable rules (see [Drop Elaboration](../resource-management/drop-elaboration.md)):

1. **Semantic field order**: Deduplicated captures form the environment's semantic fields in lexical order of their first occurrence in the lambda body.
2. **Reverse-order destruction**: When the environment exits scope, responsibilities still remaining in the environment are cleaned up in **reverse** semantic field order (last captured, first dropped).
3. **No double destruction**: Environment fields that were already moved out during an invocation are NOT cleaned up again when the environment is destroyed.
4. **Uninvoked closures**: A closure that is constructed and dropped without ever being called runs the exact same reverse-order cleanup over all responsibilities acquired at construction. The body is never executed as part of cleanup.
5. **Invariance under optimization**: Physical struct field reordering, environment sharing, scalar replacement, and devirtualization MUST NOT alter observable cleanup order.
6. **Dependency preservation**: Real dependencies among captures must remain valid during cleanup. An object still needed by another live capture (for instance, a resource referenced by another captured handle) MUST NOT be finalized before the dependent capture is cleaned up.

#### Worked Cleanup Trace with Partial Consumption

Consider a closure whose body first references `a`, then `b`, then `c` (all owning `Drop` resources), and whose single invocation moves `b` out while only observing `a` and `c`:

| Phase | Field `a` (1st) | Field `b` (2nd) | Field `c` (3rd) | Observable Events |
|---|---|---|---|---|
| Before lambda creation | Owned by caller | Owned by caller | Owned by caller | — |
| After lambda creation | `holding` | `holding` | `holding` | Ownership moved into environment |
| During single invocation | `holding` (read) | `moved_out` (consumed) | `holding` (read) | `b` finalized by its consumer |
| Environment scope exit | `finalized` (2nd) | `moved_out` (skipped) | `finalized` (1st) | Drop `c`, skip `b`, drop `a` |

Even if the compiler lays out the environment struct in memory as `{ b, c, a }` for alignment, the observable destruction sequence remains strictly `c` followed by `a`.

### Escape

When a closure is returned from a block or function, stored in a longer-lived variable or container, or passed to an interface that retains it beyond the current scope, the closure must deliver its entire environment together with all transitive dependencies.

- **Owned value captures**: Values moved or copied by value into the environment are owned by the environment itself and can safely leave the creating scope with the closure (provided any dependencies embedded inside them also remain valid).
- **Pointer captures**: Capturing a pointer to a local variable does NOT extend the lifetime of that local variable. Once the defining block exits, the local storage ends and the captured pointer becomes invalid.
- **Type validity is not lifetime proof**: Successfully forming a closure type `%c F` and returning a value of that type does NOT prove that all pointers inside `c` remain valid at the call site. Access validity, generations, content versions, and finalization responsibilities are verified according to [Reachability](../resource-management/reachability.md) and explicit contracts.

#### Escape Boundary Checklist

| Captured Item | Can Escape Defining Block? | Reason |
|---|---|---|
| `Copy` scalar captured by value | Yes | Environment owns an independent value copy |
| Owned non-`Copy` resource with no local pointers | Yes | Responsibility moves cleanly into the escaping environment |
| Pointer (`local.ref`) to a block-local variable | No | Local storage ends at block exit; pointer becomes dangling |
| Pointer to caller-supplied storage | Only within caller's proven validity region | Valid only while the caller's object stays live and accessible under reachability contracts |

## Common Examples

### Read-Only Invocation Preserves the Environment

```flurry
test {
    let offset: u32 = 4;
    let add_offset = |value: u32| value + offset;
    println("{}", add_offset(1));
    println("{}", add_offset(2));
}
```

**Output:** `5`, then `6`.

Because `offset` is a `u32` (`Copy`), reading it inside `add_offset` copies the value without consuming the environment field. After the first call, the environment remains in the exact same state, so the second call satisfies the same entry conditions.

### Callback Mutating State Through a Pointer Across Repeated Calls

```flurry
test {
    let quota: u32 = 2;
    let remaining = quota.ref;
    let take_one = || {
        if remaining.* == 0 {
            false
        } else {
            remaining.* -= 1;
            true
        }
    }
    println("{}", take_one());
    println("{}", take_one());
    println("{}", take_one());
    println("remaining {}", quota);
}
```

**Output:** `true`, `true`, `false`, `remaining 0`.

Here `take_one` captures `remaining` (a pointer to `quota`) without moving it out. Each call accesses the same live object `quota`:

1. Call 1 observes `quota == 2`, decrements it to `1`, updates the content version, and returns `true`.
2. Call 2 observes `quota == 1`, decrements it to `0`, updates the content version, and returns `true`.
3. Call 3 observes `quota == 0`—guarded by the conditional so subtraction cannot underflow—and returns `false`.

Allowing repeated invocations does NOT imply that the three calls are pure or that their results can be merged or deduplicated; each write advances the content version observed by the next read.

### Consuming a Capture Prevents Re-Delivery

```flurry
struct Ticket {
    number: u32,
}

fn finish(ticket: Ticket) -> u32 {
    ticket.number
}

test {
    let ticket = Ticket { number: 7 }
    let submit = || finish(ticket);
    println("{}", submit());
    -- Calling submit() again here would re-deliver the already moved-out ticket.
}
```

The first call to `submit()` moves `ticket` into `finish` and returns `7`. Afterward, the `ticket` field in `submit`'s environment is in the moved-out state. Environment state participates directly in call checking; the fact that the parameter list `()` is empty on both calls does not make the second call valid.

Continuing with `Ticket` and `finish`, the following is a standalone rejected example:

```flurry
-- Rejected: second call attempts to consume an already moved-out capture.
fn repeated_consumption() {
    let ticket = Ticket { number: 8 }
    let submit = || finish(ticket);
    println("{}", submit());
    println("{}", submit());
}
```

An empty argument list on the second call cannot be used to infer that the environment field moved out by the first call has been re-initialized.

### Conditional Consumption Invalidates Unconditional Re-Invocation

Continuing with `Ticket` and `finish`, the following standalone example demonstrates why branch-sensitive post-call tracking matters:

```flurry
-- Rejected: after the first call, ticket is moved out on the `consume_now == true` path.
fn conditional_consumption(consume_now: bool) -> u32 {
    let ticket = Ticket { number: 9 }
    let maybe_submit = |flag: bool| -> u32 {
        if flag {
            finish(ticket)
        } else {
            0
        }
    }
    let first = maybe_submit(consume_now);
    let second = maybe_submit(true);
    first + second
}
```

Because `consume_now` is unknown statically, the post-call join after `first` cannot prove that `ticket` is still held. The compiler therefore rejects `second`, and when `maybe_submit` exits scope after only a single call, cleanup conditionally drops `ticket` only if `consume_now` was `false`.

### Reverse-Order Cleanup of an Uninvoked Environment

```flurry
struct Trace {
    id: u32,

    fn inspect(*self) -> u32 {
        self.id.*
    }
}

impl Drop for Trace {
    fn drop(*self) {
        println("drop {}", self.id.*);
    }
}

fn leave_closure() {
    let first = Trace { id: 1 }
    let second = Trace { id: 2 }
    let action = || {
        println("{}", second.inspect());
        println("{}", first.inspect());
    }
}

test {
    leave_closure();
}
```

**Output:** `drop 1`, then `drop 2`.

Notice that `action` is never invoked, yet both resources were moved into its environment at creation time. The lexical order of first occurrence inside the body is `second`, then `first`, so reverse-order cleanup drops `first` (`drop 1`) followed by `second` (`drop 2`). The original local slots `first` and `second` already transferred ownership to `action` and are not dropped again.

### Consuming One Capture During Invocation While Cleanup Handles Another

Continuing with the `Trace` definition above:

```flurry
fn consume(resource: Trace) -> u32 {
    resource.id
}

fn run_once() {
    let first = Trace { id: 1 }
    let second = Trace { id: 2 }
    let action = || {
        let value = consume(first);
        println("still {}", second.inspect());
        value
    }
    println("result {}", action());
}

test {
    run_once();
}
```

**Output:**
1. `drop 1` — `first` is moved into `consume` and dropped when `consume` returns.
2. `still 2` — `second` is still live inside `action`'s environment and is inspected by pointer.
3. `result 1` — `run_once` prints the returned `u32`.
4. `drop 2` — when `action` exits `run_once`, cleanup drops only the remaining live field `second`.

The compiler must neither mark the entire environment as "fully destroyed" after `action()` returns (which would leak `second`) nor drop `first` a second time during environment teardown.

### A Well-Typed Closure Can Still Escape Illegally

```flurry
-- Rejected: action outlives the storage of local.
test {
    let action = do {
        let local: u32 = 7;
        let source = local.ref;
        || source.*
    }
    println("{}", action());
}
```

Even though the closure's environment type accurately records `source: *u32`, typing alone does not keep `local` alive past the end of the `do` block. The failure occurs because the target storage has ended before `action()` dereferences `source`, not because the function signature lacked information.

When the intent is to preserve the value itself, capture a value copy instead:

```flurry
test {
    let action = do {
        let local: u32 = 7;
        || local
    }
    println("{}", action());
}
```

**Output:** `7`.

Here the environment owns a `u32` copy and holds no address pointing to `local`'s stack slot. These two examples have fundamentally different dependency graphs; the valid version is not an optimizer relaxation of the dangling-pointer example.

### `Clone` Does Not Authorize Implicit Cloning Before Re-Invocation

```flurry
struct Badge {
    code: u32,
}

impl Clone for Badge {
    fn clone(*self) -> Self {
        Self { code: self.code.* }
    }
}

fn redeem(badge: Badge) -> u32 {
    badge.code
}

-- Rejected: Badge implements Clone, but invoking use_badge consumes its capture by move.
fn no_implicit_env_clone() -> u32 {
    let badge = Badge { code: 42 }
    let use_badge = || redeem(badge);
    let a = use_badge();
    let b = use_badge();
    a + b
}
```

If repeated redemption is intended, the closure body must explicitly call `badge.clone()` (preserving `badge` in the environment), or the caller must explicitly create a separate cloned value before constructing a second closure.

### Error-Path Consumption Prevents Re-Invocation After Catching an Error

```flurry
enum SubmitErr {
    Rejected,
}

struct Voucher {
    id: u32,
}

fn archive(voucher: Voucher) {
    println("archived {}", voucher.id);
}

-- Rejected: the error branch moves `voucher` into `archive`, so calling `attempt`
-- a second time after catching SubmitErr.Rejected is invalid.
fn error_path_consumes_capture(fail_first: bool) -> u32 {
    let voucher = Voucher { id: 11 }
    let attempt = |should_fail: bool| -> !SubmitErr u32 {
        if should_fail {
            archive(voucher);
            error SubmitErr.Rejected
        } else {
            voucher.id
        }
    }

    let first = attempt(fail_first)! {
        SubmitErr.Rejected => 0,
    };
    let second = attempt(false)! {
        SubmitErr.Rejected => 0,
    };
    first + second
}
```

Even though the normal return path only reads `voucher.id`, the error path moves `voucher` into `archive`. Because `fail_first` is a runtime boolean, the post-call state after `first` cannot guarantee that `voucher` is still held, so `second` is rejected.

### Combining Owned Captures and Valid External Pointers

Continuing with `Trace`:

```flurry
test {
    let external: u32 = 50;
    let ext_ptr = external.ref;
    let owned = Trace { id: 9 }
    let read_both = || {
        owned.inspect() + ext_ptr.*
    }
    println("{}", read_both());
}
```

**Output:** `59`, then `drop 9`.

Here `read_both` owns `owned` (which drops when `read_both` exits scope) and borrows `external` via `ext_ptr` (which remains alive for the entire enclosing `test` block and is cleaned up by `test`, not by `read_both`).

By contrast, capturing both an owned non-`Copy` variable and a pointer pointing to that same variable in the same closure is rejected because moving `owned` invalidates any pointer to its former stack slot:

```flurry
-- Rejected: moving `owned` into the closure invalidates `alias` pointing to `owned`'s local slot.
fn invalid_self_referencing_capture() -> u32 {
    let owned = Trace { id: 10 }
    let alias = owned.ref;
    let broken = || {
        let a = alias.inspect();
        let b = owned.inspect();
        a + b
    }
    broken()
}
```

## Key Differences from Rust, Zig, C, and C++

- **Rust**: Rust classifies closure callability through the `Fn`, `FnMut`, and `FnOnce` trait hierarchy and follows its own field-capture and drop-order rules ([Rust closure traits and drop order](https://doc.rust-lang.org/reference/types/closure.html)). Flurry instead models callability directly through the body, the environment context, and resource contracts, and specifies lexical first-capture order with deterministic reverse cleanup.
- **C++**: C++ lambdas store captured members inside an unnamed closure object whose lifetime is tied to that object ([C++ lambda](https://eel.is/c++draft/expr.prim.lambda)). Flurry lifts environment dependencies directly into the language's reachability and resource checking.
- **C and Zig**: In C, callbacks pair a function pointer with a manual context pointer; in Zig, stateful callbacks are commonly modeled with explicit structs ([Zig structs](https://ziglang.org/documentation/master/#struct)). In both cases, target lifetimes are managed outside a dedicated closure-environment model, whereas Flurry tracks captured dependencies and cleanup responsibilities within the language's resource checker.

## Runtime Implementation Guide

A conforming runtime representation of a closure environment must maintain, either statically or dynamically:

1. Each field's origin and value representation.
2. Each field's current initialization/ownership state.
3. Any dependencies required to perform cleanup cleanly.

State tracking should be eliminated statically whenever control flow is statically known; runtime drop flags are emitted only when dynamic control flow genuinely leaves a field's live status path-dependent. There is no requirement that every closure carry a runtime tag bitset.

### Per-Field Lifecycle State Machine

Each semantic environment field transitions through four well-defined states:

| State | Meaning | Action on Scope Exit |
|---|---|---|
| `unacquired` | Capture has not yet been initialized (e.g., an earlier capture failed during construction) | No cleanup |
| `holding` | Environment holds a valid value/responsibility | Run cleanup (reverse semantic order) |
| `moved_out` | Value/responsibility was transferred out by a call | No cleanup |
| `finalized` | Cleanup has already completed | No cleanup |

- **Construction** advances each field from `unacquired` to `holding` in capture order. If construction aborts partway through, only fields already in `holding` are cleaned up in reverse order.
- **Invocation** applies the body contract's state transitions to each call exit (normal return, error exit, or effect-induced exit), updating any consumed fields from `holding` to `moved_out` and updating target content versions for pointer writes.
- **Branch joins** preserve path conditions. A join MUST NOT overwrite all paths with a `holding` status derived from only one branch; if one branch leaves a field `holding` and another leaves it `moved_out`, the join records the path condition (emitting a drop flag if necessary for cleanup, and rejecting unconditional re-consumption).
- **Destruction** walks the semantic fields in reverse order and finalizes every field still in `holding`, transitioning it to `finalized`. External objects referenced through captured pointers remain governed by their original owners unless an interface explicitly transferred ownership.

Sharing external storage across captures can reduce copying, but it MUST NOT alter finalization conditions. Whether a closure environment itself has a stable memory address depends on standard storage and move rules—merely "being a closure" grants no automatic pinning or address stability.

## Compiler Implementation Guide

1. **Ingest capture plan**: Receive the semantically ordered environment fields and dependency graph from lambda capture analysis.
2. **Build lifecycle summaries**: Establish the post-construction ownership state, the invocation preconditions and per-exit post-states, and the destruction sequence for remaining responsibilities.
3. **Deliver call-site obligations**: At every invocation site, pass the environment identity together with actual arguments and return dependencies uniformly to the program verification layer.
4. **Preserve join precision**: Across control-flow joins, retain the exact provable state of each field; an unknown or path-dependent state MUST never be promoted back to "all fields valid."
5. **Verify escape boundaries**: At every return, store, or retaining call boundary, check the validity of the environment and all reachable objects; diagnostics must pinpoint both the concrete capture origin and the location where the referenced storage ends.
6. **Select representation last**: Choose physical layout, environment-passing convention, and devirtualization only after verification, preserving all established cleanup orders and dependency proofs.

Resource safety verification is performed in `fcu_verify` (operating on `BodyIr` and `FnVerificationSummary`). Stronger functional proofs for `verified` definitions and the IIR interface are handled separately. Higher-order behavioral relationships cannot be inferred automatically from closure type structure alone; complex requirements rely on explicit contracts and checked assumptions.

### Diagnostic Requirements

Diagnostics reported for environment lifecycle violations should identify concrete provenance rather than emitting generic type mismatches:

| Violation Class | Required Diagnostic Information |
|---|---|
| Re-invoking a closure after capture consumption | Capture field name, site of the earlier consuming call, and the rejected second call site |
| Ambiguous post-branch re-invocation | The branch or error path where the field moved out and the control-flow join point |
| Dangling pointer capture escaping scope | Pointer capture origin, target local variable, and the block boundary where target storage ends |
| Cleanup dependency violation | Dependent capture, referenced resource, and why reverse semantic order cannot finalize safely |
