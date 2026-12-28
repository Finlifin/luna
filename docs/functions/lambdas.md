# Lambdas and Captures

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/functions/lambdas.md)

## Introduction

A lambda expression creates an anonymous callable value directly within an expression context. Its explicit parameters are supplied by the caller when the closure is invoked, while outer local variables referenced inside its body enter the closure's capture environment at the moment the lambda expression is evaluated.

Flurry draws an explicit boundary between capturing a value and observing future mutations:

- To preserve the value present at closure creation time, capture the value directly (the default).
- To observe or perform mutations occurring after creation, explicitly capture a pointer or view referring to the target object.

This design makes ownership transfer, aliasing, and lifetime dependencies visible at the creation site without requiring an implicit borrow-inference mode or a separate capture-list sublanguage.

## Syntax

```text
lambda -> |anchored_parameter*| (-> expr)? expr
anchored_parameter -> id | id : expr
refer -> expr.ref
deref -> expr.*
closure_type -> %closure_context expr
closure_context -> expr | { environment_binding* }
environment_binding -> id : expr (= expr)?
```

A zero-parameter lambda is written `|| expr`.

### Parameter Restrictions on Lambdas

Lambda parameter lists permit **anchored parameters only** (`id` or `id : Type`). Optional parameters with defaults, variadic parameters, and `implicit` parameters MUST NOT be declared on a lambda itself. When an API needs optional, variadic, or implicit argument protocols, those parameter roles belong on the enclosing or receiving function interface rather than on the lambda literal.

| Parameter Kind | Allowed in `fn` | Allowed in `lambda` | Notes |
|---|---|---|---|
| Anchored (`x: T` or `x`) | Yes (`x: T`) | Yes (`x: T` or `x`) | In lambdas, bare `x` omits the type annotation |
| Optional (`.x: T = default`) | Yes | No | Place optional protocols on receiving functions |
| Variadic (`...xs: C`) | Yes | No | Place collection protocols on receiving functions |
| `implicit` | Yes | No | Contextual/implicit inputs belong on `fn` or `quote fn` |
| `comptime` | Yes | No | `anchored_parameter` syntax omits `comptime` parameter modifiers (comptime closures such as `%{flag: bool} comptime fn() -> Type` are still supported as comptime callables) |

## Formal Definition

### Creation and Invocation

Evaluating a lambda expression constructs its capture environment and yields a callable value; it does **not** execute the lambda body. The body executes only when the resulting closure is invoked. Capturing does not eagerly evaluate arbitrary expressions inside the body—it acquires only the outer places referenced by the body together with their required dependencies.

Default capture-by-value establishes resource responsibility at creation time, which simplifies lifetime and ownership analysis:

- **`Copy` values**: Copied into the environment at creation time. The original outer binding remains live and independent.
- **Non-`Copy` values**: Moved into the environment at creation time. Ownership leaves the outer binding immediately, even if the closure is never called.
- **No implicit `Clone`**: `Clone` is NEVER invoked automatically during capture. Because `Clone` implementations may allocate or perform observable effects, obtaining an independent duplicate requires an explicit `.clone()` call before constructing the lambda.

#### Three Distinct Lifecycle Moments

| Moment | What Happens | What Does NOT Happen |
|---|---|---|
| Evaluating the lambda expression | Acquires captures (copies `Copy`, moves non-`Copy`, records pointer dependencies) and builds the environment | Does not execute body side effects, loops, printing, or parameter computations |
| Invoking the closure | Binds anchored call arguments and executes the body against the current environment state | Does not re-capture fresh copies from the original outer variables |
| Environment exit | Cleans up all capture responsibilities still held in the environment (in reverse semantic order) | Does not execute the body in order to trigger cleanup |

#### Body Forms, Type Inference, and Shadowing

- **Body form**: A lambda body may be either a single expression (`|x: u32| x + 1`) or a block (`|x: u32| { ... }`).
- **Return type**: The return type may be written explicitly (`-> T`) or inferred from the expected target type and body. When a lambda body uses `?` (optional propagation) or `!` (error propagation), those early exits target the lambda's own return type—never the enclosing function.
- **Bare identifier parameters**: Writing `|value| value + 1` omits the **type annotation** of the parameter `value` so it can be inferred from the surrounding context. A bare identifier in a lambda parameter list is NEVER interpreted as a `Type` parameter declaration.
- **Lexical shadowing**: If a lambda parameter or a local declaration inside the lambda body shadows an outer binding of the same name, name resolution binds strictly to the inner declaration. The shadowed outer variable is not captured unless referenced outside the shadowed scope.

#### Step-by-Step Elaboration of a Lambda Expression

Evaluating and checking a lambda expression proceeds through six well-defined stages:

1. **Parameter binding**: Bind each anchored parameter into a fresh lambda-local scope, inferring omitted parameter types from any contextual target signature.
2. **Free-reference discovery**: Resolve all identifiers inside the lambda body; references targeting bindings outside the lambda's local scope become candidate capture demands.
3. **Minimal place planning**: Normalize built-in field projections to `(root_binding, path)` pairs, verify independent deliverability, deduplicate identical paths, and coalesce overlapping parent/child paths.
4. **Creation-site acquisition**: Check `Copy` vs. move acquisition for each planned capture at the exact point where the lambda expression is evaluated, updating residual ownership states in the enclosing scope.
5. **Semantic environment formation**: Assemble the deduplicated captures in first-occurrence lexical order into the closure context `c`, producing the complete closure type `%c fn(P) -> R` (eliminating `%{}` when empty).
6. **Three-phase summary generation**: Record separate memory-effect, reachability, and resource-transition summaries for environment construction, body invocation, and environment destruction.

### Pointers and Observation

Capturing an ordinary pointer (`*T`) copies the pointer representation into the environment and preserves the real reachability dependency on its target object. It does NOT copy the pointee, and it does NOT extend the lifetime of the target object (see [Pointers](../resource-management/pointers.md) and [Reachability](../resource-management/reachability.md)).

- Subsequent dereferences (`ptr.*`) inside invocations observe any legal mutations performed on the target after closure creation.
- Directly naming an outer variable inside a lambda body NEVER automatically turns into a borrow capture merely because the body "only reads it." Shared observation is always opt-in via an explicit pointer (`x.ref`) or view.

This rule eliminates hidden action-at-a-distance: reading a plain variable name inside a lambda always means value capture (copy or move), whereas observing live mutable state always shows an explicit pointer or view at the creation site.

#### Value Capture vs. Pointer Capture vs. Explicit Clone

| Mechanism | Syntax at Creation Site | Effect on Outer Binding | Observes Later Outer Writes? | Can Escape Defining Block? |
|---|---|---|---|---|
| Default capture of `Copy` value | `\|...\| x` | Outer `x` remains live | No (snapshot at creation) | Yes |
| Default capture of non-`Copy` value | `\|...\| x` | Outer `x` is moved immediately | No (closure owns `x`) | Yes (if `x` holds no local pointers) |
| Explicit pointer capture | `let p = x.ref; \|...\| p.*` | Outer `x` stays owned by scope | Yes (reads latest content version) | Only while `x` stays live |
| Explicit clone before capture | `let c = x.clone(); \|...\| c` | Outer `x` remains live | No (independent duplicate) | Yes (if clone holds no local pointers) |

### Minimal Capture Place

When a lambda body accesses fields of an outer aggregate through built-in field projections, Flurry captures the **minimal place** that can be proven independently deliverable.

To qualify for minimal-place capture, the independence proof must preserve all four of the following:
1. **Type dependencies** (e.g., dependent fields whose types reference sibling fields cannot be detached from what they depend on).
2. **Object identity** (the captured path identifies a real sub-place of the root binding).
3. **Memory relationships** (aliasing, reachability, and pointer provenance remain intact).
4. **Remaining cleanup requirements** (e.g., if the enclosing aggregate implements `Drop` or requires whole-object finalization, a field cannot be split out without violating the aggregate's destruction contract).

#### Deduplication and Overlap Rules

- **Same place referenced multiple times**: Captured only once. Each use inside the body reads or operates on that single environment field.
- **Overlapping parent and child references**: If the body references both `pair` and `pair.left`, the capture plan merges them into the enclosing place `pair`. It MUST NEVER generate two separate copies of the same non-`Copy` responsibility.
- **Non-splittable fields**: If a field cannot be proven independently deliverable, the textual syntax `object.field` alone does not authorize splitting it out of `object`.
- **User-defined projections and calls**: Method calls, indexing operations, or user-defined getter functions do NOT acquire built-in field-separation proofs merely because their surface syntax resembles field access.
- **Legality of fallback wider capture**: If minimal capture is unavailable and capture widens to an enclosing place, that wider capture must itself satisfy all move/copy and resource rules. If it does not, the compiler rejects the lambda rather than silently inserting a clone or heap allocation.

#### Capture Demand Analysis Table

| Body Demand on Outer Place | What Capture Analysis Must Verify |
|---|---|
| Same field read multiple times | Deduplicate into a single capture; individual reads still occur on each execution |
| Two mutually independent fields (`a.x` and `a.y`) | Legality of delivering each field independently and cleaning up the remaining unmoved parts of `a` |
| A field and its enclosing parent (`a.x` and `a`) | Merge overlapping demands into `a`; never create duplicate ownership of the same responsibility |
| An already-acquired ordinary pointer (`p = x.ref`, body uses `p.*`) | Capture the pointer `p` and its target dependency; subsequent dereferences do not capture a value copy of `x` |
| A place reached only through a function or method call | Analyze according to the actual call contract; never treat the call as a built-in field projection |

#### Residual State of Partially Moved Outer Aggregates

When minimal-place capture moves a subset of fields out of a local aggregate `pair`, the enclosing scope's move tracker updates `pair`'s residual initialization state (see [Moves and Initialization](../resource-management/moves-and-initialization.md)):

- The moved field (`pair.left`) enters the `moved_out` state in the enclosing scope and is no longer dropped when `pair` leaves scope.
- Remaining live fields (`pair.right`) stay independently usable and are cleaned up normally when the enclosing scope exits.
- Attempting to move or pass `pair` as a whole after `pair.left` has been captured is rejected because `pair` is no longer fully initialized.
- If `pair` has a custom `Drop` implementation, partial field moves are disallowed because `Drop.drop(*self)` requires a complete, intact `pair`.

### Capture Order

After deduplicating and merging overlapping places, the lexical order of first occurrence in the lambda body defines the **semantic field order** of the closure environment.

- Physical memory layout may be reordered by the compiler for alignment or compactness, but all established dependencies and the observable reverse cleanup order MUST be preserved. See [Closure Environments](closure-environments.md) for full cleanup semantics.
- Different captured values or different lambda bodies do NOT mint distinct nominal closure types per creation site. Two lambdas with compatible signatures and structurally equivalent contexts share the same closure type, while their runtime values remain distinct: type equivalence never authorizes substituting one closure's captured runtime environment for another's.

#### Interaction with `post do` and Tactic Lambdas

When a function declares a `lambda` parameter (enabling trailing `post do` blocks or tactic lambda placeholders such as `_0`), parameter elaboration desugars that surface syntax into an ordinary lambda expression (see [Parameter Elaboration](parameter-elaboration.md)). Once desugared, the resulting lambda obeys the exact same default by-value capture, minimal-place planning, semantic field ordering, and cleanup rules defined in this chapter.

## Common Examples

### Numeric Capture Preserves the Value at Creation Time

```flurry
test {
    var offset: u32 = 10;
    let add_offset = |value: u32| value + offset;
    offset = 20;
    println("{} {}", add_offset(1), offset);
}
```

**Output:** `11 20`.

Because `u32` implements `Copy`, `add_offset` receives a snapshot copy (`10`) when constructed. Mutating `offset` to `20` afterward does not affect the captured copy.

### Pointer Capture Observes Subsequent Mutations

```flurry
test {
    var current: u32 = 10;
    let source = current.ref;
    let read_current = || source.*;
    current = 20;
    println("{}", read_current());
}
```

**Output:** `20`.

Here `source` is explicitly obtained before creating the lambda. `read_current` captures the pointer `source` along with its dependency on `current`. Because `current` remains alive and the write happens cleanly before the read, `read_current()` observes `20`.

### Creating a Closure Does Not Execute Its Body

```flurry
test {
    let label: u32 = 7;
    let action = || {
        println("body {}", label);
    }
    println("created");
    action();
    println("finished");
}
```

**Output:** `created`, `body 7`, `finished`.

Capturing `label` happens when `action` is constructed, while printing `"body 7"` waits until `action()` is invoked. Eagerly evaluating the lambda body during initialization would violate this ordering.

### Non-`Copy` Captures Move at Creation Time

```flurry
struct Ticket {
    number: u32,
}

fn finish(ticket: Ticket) {
    println("ticket {}", ticket.number);
}

test {
    let ticket = Ticket { number: 7 }
    let submit = || finish(ticket);
    submit();
}
```

Ownership of `ticket` enters `submit`'s environment when `submit` is created—not lazily when `submit()` is invoked. Once `submit()` runs, `ticket` is consumed and cannot be delivered again.

Note that `Ticket` does not implement `Copy`: containing only a single `u32` field does NOT make a struct implicitly `Copy`. Whether a closure can be called again depends on how its body uses the environment; see [Post-Call State](closure-environments.md#post-call-state).

The following standalone example is rejected because `ticket` was already moved at lambda creation:

```flurry
-- Rejected: ticket was moved into submit's environment upon creation.
fn invalid_capture() {
    let ticket = Ticket { number: 8 }
    let submit = || finish(ticket);
    finish(ticket);
}
```

### A Single Field Can Enter a Closure Independently

```flurry
struct Pair {
    left: Ticket,
    right: Ticket,
}

test {
    let pair = Pair {
        left: Ticket { number: 1 },
        right: Ticket { number: 2 },
    }
    let submit_left = || finish(pair.left);
    finish(pair.right);
    submit_left();
}
```

**Output:** `ticket 2`, then `ticket 1`.

In this aggregate without custom whole-struct `Drop` or cross-field dependencies, `pair.left` and `pair.right` can be delivered independently. After `submit_left` captures `pair.left`, `pair` can no longer be moved as a whole, while `pair.right` remains independently usable.

By contrast, when an aggregate has a whole-object `Drop` implementation, splitting out one non-`Copy` field would leave the destructor unable to run on a complete object:

```flurry
struct GuardedPair {
    left: Ticket,
    right: Ticket,
}

impl Drop for GuardedPair {
    fn drop(*self) {
        println("drop pair {} {}", self.left.number.*, self.right.number.*);
    }
}

-- Rejected: GuardedPair requires whole-object Drop, so pair.left cannot be split out
-- while leaving pair.right independently owned outside the closure.
fn invalid_split_with_drop() {
    let pair = GuardedPair {
        left: Ticket { number: 1 },
        right: Ticket { number: 2 },
    }
    let submit_left = || finish(pair.left);
    finish(pair.right);
    submit_left();
}
```

### Explicit Cloning Before Capture

The following example is standalone and does not depend on the earlier `Ticket` definition:

```flurry
struct Ticket {
    number: u32,
}

impl Clone for Ticket {
    fn clone(*self) -> Self {
        println("clone {}", self.number.*);
        Self { number: self.number.* }
    }
}

fn finish(ticket: Ticket) {
    println("finish {}", ticket.number);
}

test {
    let original = Ticket { number: 7 }
    let captured = original.clone();
    let action = || finish(captured);
    finish(original);
    action();
}
```

**Output:** `clone 7`, `finish 7`, `finish 7`.

Cloning occurs explicitly at `original.clone()`. The closure takes ownership of `captured`, while `original` remains owned by the enclosing scope. Because `Clone` implementations may perform observable effects (such as printing or allocating), those effects are never hidden inside capture semantics.

### Nested Closures Acquire Their Environments at Each Creation Point

```flurry
test {
    var current: u32 = 3;
    let source = current.ref;
    let snapshot = || {
        let saved = source.*;
        || saved
    }
    let first = snapshot();
    current = 9;
    let second = snapshot();
    println("{} {}", first(), second());
}
```

**Output:** `3 9`.

The outer closure `snapshot` captures `source` and reads `current` on each invocation. Each invocation creates a fresh inner closure that copies that call's local `saved` value by value. Mutating `current` to `9` afterward does not change `first()`, and `second()` creates an independent local `saved` binding with its own identity.

### Lambda Type Shorthands and Shadowing

```flurry
fn apply(value: u32, action: fn(u32) -> u32) -> u32 {
    action(value)
}

test {
    println("{}", apply(5, |value| value + 1));
}
```

**Output:** `6`.

The parameter type `u32` is inferred from `apply`'s target parameter type. Because the lambda captures nothing, its empty environment is eliminated and it fits the plain `fn(u32) -> u32` target directly.

An explicit return type annotation makes the lambda's output contract immediately visible:

```flurry
test {
    let accepted = |value: u32| -> bool {
        value <= 10
    }
    println("{} {}", accepted(7), accepted(12));
}
```

**Output:** `true false`.

Shadowing an outer binding with a lambda parameter prevents capturing the outer binding:

```flurry
test {
    let value: u32 = 100;
    let pass_through: fn(u32) -> u32 = |value: u32| value + 1;
    println("{} {}", pass_through(5), value);
}
```

**Output:** `6 100`. Here `pass_through` has an empty capture environment because the inner parameter `value` shadows the outer `value`.

Declaring non-anchored parameter kinds on a lambda is rejected:

```flurry
-- Rejected: lambda parameters must be anchored; optional defaults are not allowed here.
fn invalid_lambda_optional() {
    let f = |.step: u32 = 1| step + 1;
    println("{}", f());
}
```

When default arguments or parameter protocols are needed, declare them on the function receiving the closure instead.

### Overlapping Parent and Field References Merge Into One Capture

Continuing with `Pair` and `Ticket`:

```flurry
fn consume_pair(pair: Pair) -> u32 {
    pair.left.number + pair.right.number
}

test {
    let pair = Pair {
        left: Ticket { number: 3 },
        right: Ticket { number: 4 },
    }
    let total = || {
        let preview = pair.left.number;
        preview + consume_pair(pair)
    }
    println("{}", total());
}
```

**Output:** `10`.

Even though the body references `pair.left.number` before passing `pair` to `consume_pair`, the capture planner merges the overlapping child (`pair.left`) and parent (`pair`) demands into a single capture of `pair`. Once `total` is created, `pair` is moved in full—attempting to read `pair.right` outside `total` is rejected:

```flurry
-- Rejected: overlapping capture merged into the whole `pair`, leaving no unmoved fields.
fn invalid_use_after_merged_capture() {
    let pair = Pair {
        left: Ticket { number: 3 },
        right: Ticket { number: 4 },
    }
    let total = || {
        let preview = pair.left.number;
        preview + consume_pair(pair)
    }
    finish(pair.right);
    println("{}", total());
}
```

### Early Exit (`return`, `?`, `!`) Inside a Lambda Targets the Lambda Body

```flurry
enum ScaleErr {
    ZeroFactor,
}

test {
    let factor: u32 = 0;
    let scale = |input: ?u32| -> !ScaleErr ?u32 {
        if factor == 0 {
            error ScaleErr.ZeroFactor
        }
        let present = input?;
        present * factor
    }

    let outcome = scale(5)! {
        ScaleErr.ZeroFactor => null,
    };
    outcome match {
        null => println("failed or absent"),
        value? => println("scaled {}", value),
    }
}
```

**Output:** `failed or absent`.

Both `error ScaleErr.ZeroFactor` and `input?` exit the invocation of `scale`—not the surrounding `test` block—and are verified strictly against `scale`'s return type `!ScaleErr ?u32`.

### Deduplicated Multi-Use Capture and Lexical First-Occurrence Order

```flurry
struct Tag {
    id: u32,

    fn value(*self) -> u32 {
        self.id.*
    }
}

impl Drop for Tag {
    fn drop(*self) {
        println("drop tag {}", self.id.*);
    }
}

test {
    let first = Tag { id: 1 }
    let second = Tag { id: 2 }
    let report = || {
        let a = second.value();
        let b = first.value();
        let c = second.value();
        a + b + c
    }
    println("sum {}", report());
}
```

**Output:** `sum 5`, `drop tag 1`, `drop tag 2`.

Even though `second` is referenced twice inside `report`, capture analysis deduplicates it into a single environment field. First-occurrence lexical order is `[second, first]`, so reverse-order cleanup on scope exit drops `first` (`drop tag 1`) before `second` (`drop tag 2`).

## Key Differences from Rust, Zig, C, and C++

- **Rust**: Rust's default closure capture selects shared borrow, mutable borrow, or move based on how the body uses each variable, and uses the `move` keyword to force by-value acquisition ([Rust capture modes](https://doc.rust-lang.org/reference/types/closure.html#capture-modes)). Flurry captures by value by default and expresses shared observation explicitly through pointers or views.
- **C++**: C++ lambdas provide an explicit capture-list syntax (`[=]`, `[&]`, `[x, &y]`) supporting by-value and by-reference modes ([C++ lambda capture](https://eel.is/c++draft/expr.prim.lambda.capture)). Flurry achieves the same distinction without a separate capture-list grammar by combining default by-value capture with explicit `.ref` pointers and views.
- **C and Zig**: C packs context manually into a struct passed alongside a function pointer ([C11 §6.7.6.3](https://www.open-std.org/jtc1/sc22/wg14/www/docs/n1570.pdf)), and Zig uses explicit structs to carry state ([Zig structs](https://ziglang.org/documentation/master/#struct)). Flurry integrates capture construction directly into source-level move checking and deterministic cleanup.

## Runtime Implementation Guide

At closure creation time, emit acquisition for each environment field in the capture plan's semantic order:

- For `Copy` fields, copy the legal value representation into the environment slot.
- For non-`Copy` fields, transfer responsibility from the source place into the environment slot so the source place is no longer responsible for destruction.
- For captured pointers, copy the pointer representation and retain dependency metadata without taking exclusive destruction ownership of the pointee.

If environment construction can fail partway through (for example, when evaluating an initialization expression alongside captures in a larger construct), clean up **only** the environment fields whose acquisition has already succeeded, in reverse order. If the constructed closure is never invoked, its environment still runs full reverse-order cleanup on scope exit.

## Compiler Implementation Guide

1. **Resolve bindings**: Resolve lambda parameters and inner local declarations to identify all free references to outer places.
2. **Represent built-in projections**: Express every legal built-in field access as a root binding plus a projection path, and request an independent-delivery proof for each path.
3. **Merge and deduplicate**: Merge identical paths and coalesce overlapping parent/child paths into a single capture while preserving first-occurrence lexical order and all required dependencies.
4. **Check acquisition and residual state**: Validate `Copy` vs. move semantics for each captured place, update the residual state of partially moved outer aggregates, and record remaining `Drop` obligations on both the outer scope and the new environment.
5. **Form environment and lowered body**: Construct the semantically ordered environment context and an isolated callable body in which free references are rewritten to environment field accesses.
6. **Compute three-phase summaries**: Compute independent memory effects, purity, and result dependencies for construction, invocation, and destruction.

### Complexity and Invariants

Registering `m` free references with total projection path length `p` into a per-root projection tree completes structural merging in `O(p)` traversal time (with independence proofs accounted separately).

Two soundness invariants MUST NEVER be violated during capture analysis:
- Never treat type equality as place identity (two distinct variables of the same type are distinct captures).
- Never treat distinct physical byte offsets as sufficient proof of resource separation (whole-object `Drop`, dependent fields, and pointer reachability constraints still apply).

### Acceptance Coverage Checklist

Verification tests for lambda capture must cover at minimum:
- Repeated reads of the same captured place (deduplicated capture, repeated read).
- Post-creation use of a moved non-`Copy` outer variable (rejected).
- Independent capture of disjoint fields of a plain aggregate (accepted) vs. a `Drop`-bearing aggregate (rejected).
- Overlapping parent and child capture merged into one ownership transfer.
- Pointer capture whose target storage expires before invocation (rejected).
- Cleanup of partially acquired fields on construction failure.
