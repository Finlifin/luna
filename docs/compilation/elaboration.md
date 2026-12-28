# Elaboration and Contextual Checking

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/compilation/elaboration.md)

## Overview

An expression frequently requires information from its surrounding context before it can be type-checked. When a lambda omits explicit parameter annotations, the compiler does not guess a default type on the spot; instead, the receiving function's signature, the expected return type, and sibling arguments cooperate to supply the missing type information.

Elaboration resolves these contextual clues into concrete bindings, types, protocol selections, call plans, and code-injection relationships—while strictly preserving the source program's runtime evaluation semantics and order.

## Syntax

```text
lambda -> |anchored_parameter*| (-> expr)? expr
anchored_parameter -> id | id : expr
application -> expr(argument*)
post_lambda -> expr do (lambda | block | expr)
comptime_param -> comptime parameter
implicit_param -> implicit parameter
quote_param -> quote parameter
```

Detailed rules for parameter roles, `post do` routing, tactic lambdas, and role combinations appear in [Parameter Elaboration](../functions/parameter-elaboration.md). Internal inference variables created by the compiler during elaboration do not introduce any surface placeholder syntax.

## Formal Specification

### Bidirectional Information Flow

Expression elaboration operates in two cooperating modes:

- **Synthesis (bottom-up)**: Deriving a type directly from an expression's own structure (such as a typed literal `41i32`, a local variable reference, or a concrete constructor).
- **Checking (top-down)**: Validating an expression against an expected type supplied by an enclosing signature, annotation, return position, or sibling constraint.

Within a single call site, the callee's signature, any legal outer expected type, and all sibling arguments jointly constrain the fresh inference variables allocated for that call. Three soundness invariants govern this bidirectional flow:

1. **Later arguments may inform earlier arguments**: An argument appearing later in the argument list (for example, `41i32`) can constrain a type variable needed by an earlier unannotated lambda (`|item| item + 1`).
2. **Scope and branch boundaries remain intact**: Bidirectional type flow never allows an expression to reference a lexical name not yet in scope, nor does it leak path-sensitive branch assumptions (such as occurrence-typing refinements from an `if` branch) to locations where those premises do not hold.
3. **Order independence and compatibility**: All information sources must agree. Earlier-discovered constraints have no privilege to overwrite later conflicting constraints, and varying the valid scheduling order of checking sub-tasks must never alter the resulting semantic choices, resolved types, or selected implementations.

### Rigid Parameters vs. Solvable Variables

Elaboration draws an uncrossable boundary between three symbolic categories:

| Category | Meaning | Solvable by Call/Body Unification? | Example |
|---|---|---|---|
| **Rigid definition parameter** | A universally quantified parameter (`where T`, `comptime N: usize`) checked inside its own definition | **No** — must satisfy body operations strictly via declared contracts/bounds | `T` inside `fn f(x: T) where T` |
| **Runtime-dependent identity** | A `quote` runtime parameter or bound runtime object participating in a type | **No** — bound to a specific runtime identity; cannot be rebound to another object of the same type | `calibration` in `Sensor<calibration>` |
| **Fresh inference variable** | An ephemeral unknown allocated for one specific call site or local binding | **Yes** — constrained and solved by arguments, expected type, and protocol evidence | Fresh `?T`, `?U` at call `apply_first(...)` |

Additionally, **normal-form applications preserve their head and arguments**: observing a function's signature or inspecting a type's classification never authorizes unfolding a normal-form function's body to force unification.

### Parameter Role Routing and Runtime Evaluation Order

Before checking argument expressions, call elaboration determines the exact semantic role of every syntactic input:

| Parameter Role | Routing Responsibility | Stage & Validation Contract |
|---|---|---|
| **Ordinary positional / named** | Maps explicit call arguments to parameter slots by position or `.name = expr` | Evaluates once in source call order; checked against parameter type and resource rules |
| **`post do` (`lambda` marker)** | Routes trailing `do` lambda/block/expression to its designated `lambda` parameter slot | Checks against contextual function type once required observations are available |
| **`implicit` parameter** | Satisfied by explicit override (`.name = expr`) or the governing implicit protocol | Never resolved via ad-hoc lexical same-type search |
| **Variadic collector** | Collects excess positional/named entries into the declared collector type and protocol | Collector output must satisfy target slot's type, stage, and resource rules |
| **`quote` parameter** | Attaches runtime-dependent identities or quoted code without eager runtime evaluation | Verifies path stability / quoted code typing according to stage rules |
| **`comptime` parameter** | Receives compile-time computable input for type/branch specialization | Must satisfy `comptime` stage; never bridges runtime values implicitly |

Every value or code fragment produced by a parameter protocol must still satisfy the target position's type, stage (`comptime` vs. `runtime`), resource linearity/affinity, and contract requirements.

Crucially, **elaboration order is decoupled from runtime execution order**:

- Ordinary runtime arguments evaluate **once**, in source-specified call order, regardless of which argument the elaborator inspected first to solve inference variables.
- Capturing a lambda's environment at the point of closure construction and executing the lambda's body at invocation time remain distinct runtime events.
- Speculative facts produced while testing trait or overload candidates remain isolated inside their candidate transactions; only committed evidence and call plans are published to the enclosing context. Non-replayable `comptime` execution is strictly governed by [Candidate Solving and Commitment](candidate-solving.md).

### Checking Strength (`ordinary` vs. `loose`)

Whether a construct is checked under the `ordinary` or `loose` regime is determined strictly by the source declaration, never by solver convenience:

- When information is temporarily absent in an `ordinary` context, the elaborator may trigger a valid `comptime` computation, rely on declared contracts, or retain a language-permitted deferred obligation, but it may **never** silently downgrade an `ordinary` declaration into `loose` checking.
- Knowing merely that a description is compatible with `Any` is insufficient to unify distinct concrete types or to resolve methods on that value.
- **Layer separation**: Propositional Type Constraints (PTC) handle type-level propositions only; memory views, reachability, and program-state specifications belong to the program verification layer.

## Common Examples

### A Later Argument Supplies the Type of an Earlier Lambda

```flurry
use std.prelude.*;

fn apply_first(function: fn(T) -> U, value: T) -> U
where T, U
{
    function(value)
}

test later_arg_infers_lambda {
    let result = apply_first(|item| item + 1, 41i32);
    println("{}", result);
}
```

The literal `41i32` constrains the call's fresh variable `T` to `i32`. The lambda `|item| item + 1` then checks against the contextual type `fn(i32) -> U`, determining that `item` has type `i32`, validating `item + 1`, and fixing `U` to `i32`. The test outputs `42`. The compiler never guesses a fallback integer type for `item` when first encountering the lambda.

| Information Source | Contribution to This Call |
|---|---|
| Signature of `apply_first` | Links lambda parameter type (`T`), `value` type (`T`), and return type (`U`) |
| Second argument `41i32` | Fixes fresh variable `T = i32` |
| Lambda body `item + 1` | Checks addition under `item: i32` and fixes `U = i32` |
| Joint constraint satisfaction | Delivers the complete call; partial success on one argument never commits an inconsistent call |

### Outer Return Expectation Guides an Unannotated Lambda

```flurry
fn make_offset(delta: i32) -> %{delta: i32} fn(i32) -> i32 {
    |x| x + delta
}
```

Here top-down checking propagates the declared closure return type `%{delta: i32} fn(i32) -> i32` directly into the lambda expression, supplying `x: i32` and checking the return expression `x + delta` as `i32`. No explicit annotation on `x` is required.

### Compile-Time Information Flow Never Reorders Runtime Evaluation

Continuing with `apply_first`:

```flurry
fn produce() -> i32 {
    println("produce");
    41
}

test no_reordering_or_replay {
    let result = apply_first(|item| item + 1, produce());
    println("{}", result);
}
```

Inspecting the signature of `produce` suffices to determine that `produce()` yields `i32`; type checking never executes `produce()`. At runtime, `produce()` executes exactly once, printing `produce` and then `42`. Retrying the lambda's elaboration after `T` becomes known never duplicates the call to `produce()`.

### Definition-Site Checking Rejects Guessing on Rigid Generic Parameters

The following declaration is rejected at definition time:

```flurry
fn invalid_increment(value: T) -> T
where T
{
    value + 1
}
```

Because `T` is a rigid parameter with no constraint declaring support for addition with `1` returning `T`, `value + 1` fails definition-site checking. The possibility that some future call site might pass `i32` does not allow an `ordinary` definition to skip checking. To make this valid, either specialize the parameter to a concrete type (e.g., `i32`) or constrain `T` with the appropriate trait protocol for addition.

### Explicit Supply of an `implicit` Parameter

```flurry
use std.prelude.*;

fn shifted(value: i32, implicit bias: i32) -> i32 {
    value + bias
}

test explicit_implicit_supply {
    println("{}", shifted(4, .bias = 3));
}
```

This prints `7`. Supplying `.bias = 3` explicitly establishes the source of `bias`; the compiler does not search the enclosing lexical scope for an arbitrary variable of type `i32`. Automatic supply of `implicit` parameters occurs only through explicitly governed protocols, never through ad-hoc same-type lexical lookup.

### `post do` Lambda Routing With Bidirectional Type Inference

```flurry
use std.prelude.*;

fn map_value(value: T, lambda transform: fn(T) -> U) -> U
where T, U
{
    transform(value)
}

test post_do_bidirectional {
    let doubled = map_value(21i32) do |n| n * 2;
    println("{}", doubled);
}
```

Here elaboration performs role routing before body checking:

1. Positional argument `21i32` binds `value: T`, immediately constraining `?T = i32`.
2. The trailing `do |n| n * 2` routes to the `lambda`-marked parameter `transform: fn(?T) -> ?U`.
3. Observing `?T = i32`, the lambda checks `n * 2` as `i32`, solving `?U = i32`.
4. The resulting evaluation plan evaluates `21i32` once, constructs the closure, invokes `map_value`, and prints `42`.

### Combining Optional Defaults With Explicit Named Arguments

```flurry
use std.prelude.*;

fn scale_and_add(value: i32, .factor: i32 = 2i32, .offset: i32 = 0i32) -> i32 {
    value * factor + offset
}

test optional_default_plan {
    let a = scale_and_add(10i32);
    let b = scale_and_add(10i32, .offset = 5i32);
    println("{} {}", a, b);
}
```

For `scale_and_add(10i32, .offset = 5i32)`:

- Role routing binds positional `10i32` to `value`, named `.offset = 5i32` to `offset`, and records the omitted `.factor` slot as using its declared default `2i32`.
- Every defaulted input still passes full type, stage, and resource validation in the callee's parameter environment, and the unified evaluation plan delivers `(10, 2, 5)` without duplicating any caller expression.
- The test prints `20 25`.

### Worked Trace: Elaboration Order vs. Runtime Evaluation Plan

Consider a call where the second argument is a side-effecting function call and the first is an unannotated lambda:

```flurry
fn next_seed() -> i32 {
    println("seed");
    10i32
}

fn combine(f: fn(i32) -> i32, x: i32) -> i32 {
    f(x)
}

test plan_preserves_source_order {
    let mut_step = |v| v + 32;
    let out = apply_first(mut_step, next_seed());
    println("{}", out);
}
```

Compare the **compile-time checking sequence** against the **emitted runtime evaluation plan**:

| Phase | Step 1 | Step 2 | Step 3 |
|---|---|---|---|
| **Compile-time elaboration order** | Observe `apply_first` signature (`?T`, `?U`); defer lambda `\|v\| v + 32` | Inspect `next_seed()` return signature (`i32`) without executing it -> solve `?T = i32` | Resume lambda under `v: i32` -> solve `?U = i32` and emit unified call plan |
| **Generated runtime execution order** | Evaluate arg 1 (construct closure environment for `mut_step`) | Evaluate arg 2 (call `next_seed()` exactly once -> prints `"seed"`, yields `10i32`) | Invoke `apply_first(arg1, arg2)` -> yields `42i32`, prints `"42"` |

Even though type checking inspected `next_seed()` before finishing the lambda body, the runtime evaluation plan strictly follows source argument order and invokes `next_seed()` exactly once.

### Rejected Example: Conflicting Bidirectional Constraints

```flurry
test conflicting_constraints {
    -- Rejected: `41i32` constrains `T` to `i32`, while the explicit
    -- lambda parameter annotation constrains `T` to `u64`.
    let bad = apply_first(|item: u64| item + 1, 41i32);
}
```

Neither argument overrides the other: `|item: u64|` demands `T == u64` while `41i32` demands `T == i32`. Regardless of which argument is inspected first, the conflict is detected and reported as an argument type mismatch.

### Rejected Example: Branch Premise Must Not Leak Outward

```flurry
fn no_branch_leak(maybe: ?i32) -> i32 {
    if maybe is value? do {
        let _ = value + 1;
    }
    -- Rejected: the refinement that `maybe` is non-null holds only
    -- inside the `if` branch and cannot satisfy an `i32` return outside it.
    maybe
}
```

Facts learned inside a conditional guard carry explicit branch premises. Outside that branch, `maybe` remains `?i32`, preventing unsound cross-branch leakage.

### Rejected Example: Attempting to Unify Through `Any` Alone

```flurry
fn invalid_any_merge(comptime a: Any, comptime b: Any) -> bool {
    -- Rejected: knowing only that both `a` and `b` are compatible with `Any`
    -- does not establish a common type or an equality implementation between them.
    a == b
}
```

Compatibility with `Any` neither equates distinct underlying types nor synthesizes operations such as `==` or method calls on the value.

## Key Differences from Rust, Zig, C, and C++

- **Rust**: `rustc` similarly uses inference variables to accumulate bidirectional type constraints across expressions and calls ([Rust Type Inference](https://rustc-dev-guide.rust-lang.org/type-inference.html)). Flurry extends this collaboration across `comptime` parameters, `implicit` supply protocols, `post do` lambdas, and runtime-dependent types within a single call boundary.
- **C++**: C++ template argument deduction specifies fixed deduced vs. non-deduced contexts ([C++ Template Argument Deduction](https://eel.is/c++draft/temp.deduct)). Those syntactic deduction rules do not carry over to Flurry, where legal constraints from all arguments, the callee signature, and outer expectations cooperate bidirectionally.
- **Zig and C**: Zig organizes generic calls around explicit `comptime` parameters, while C passes behavior via explicit function signatures and function pointers without generic contextual lambda inference. For parameter-protocol comparisons, see [Parameter Elaboration](../functions/parameter-elaboration.md#key-differences-from-rust-zig-c-and-c).

## Runtime Implementation Design Guidance

- **Unified evaluation plan**: Elaboration emits a single canonical argument-preparation and call plan recording the source position of every explicit input, the dependency graph of every defaulted or `implicit` input, and whether each slot delivers a runtime value, a closure, or a compile-time/quoted entity.
- **Evaluate once, reuse bindings**: Ordinary runtime arguments are evaluated once into temporary bindings and reused by reference/move according to resource rules; source expressions are never syntactically duplicated across multiple use sites.
- **No runtime inference or static trait search**: Static trait resolution, type inference, and parameter protocol selection are completely eliminated before runtime. Closures, open implementations, and effect handlers that require runtime environments receive their already-verified environment acquisition plans directly.

## Compiler Implementation Guidance

### Cooperative Call Elaboration Flow

```mermaid
flowchart TD
    A["Read Callee Signature & Roles"] --> B["Route Explicit, post do, implicit, Variadic, quote Inputs"]
    B --> C["Allocate Fresh Call Variables & Link Outer Expectation"]
    C --> D["Inspect Ready Arguments & Propagate Constraints"]
    D --> E{"Any Lambda / Protocol Blocked?"}
    E -->|"Yes"| F["Suspend Blocked Sub-Work in Local Region"]
    F --> D
    E -->|"No"| G["Commit Winning Evidence & Build Source-Order Evaluation Plan"]
```

### Cooperative Call Elaboration Algorithm

```text
elaborate_call(source, context):
    read callee signature and parameter roles
    assign source arguments to parameter positions
    create fresh variables for this call's inferable inputs
    connect result with the legal outer expectation
    create independently resumable work where needed
    inspect argument types and propagate visible constraints
    check lambda bodies when their required observations are available
    resolve applicable protocols and commit the chosen evidence
    build one runtime evaluation plan in source order
    return result, evidence, evaluation_plan
```

Creating independently resumable work does **not** require heap-allocating a scheduled task for every AST sub-expression. Observations that can succeed immediately execute along the ordinary recursive call path; only genuinely blocked sub-computations suspend into [Local Dependencies and Suspension](local-dependencies.md).

### Scoped Fact Provenance

Every fact stored during elaboration carries explicit metadata identifying five boundary dimensions:

| Metadata Field | Purpose | Violation Prevented |
|---|---|---|
| **Declaration / call origin** | Links the fact to the exact definition or call site that produced it | Misattributed diagnostics and cross-call conflation |
| **Binding environment** | Records in-scope locals and runtime identities | Escaping local variables or invalid runtime substitutions |
| **Stage (`phase`)** | Distinguishes `comptime` facts from `runtime` facts | Treating runtime values as compile-time constants |
| **Branch premise** | Restricts occurrence-typing refinements to paths where the guard holds | Soundness holes from cross-branch assumption leakage |
| **Candidate transaction ID** | Isolates speculative trial facts from the committed outer context | Permanent corruption from rolled-back candidate trials |

Using a shared arena or table to store facts is solely a memory-layout optimization; it never authorizes reading a fact across any of these five boundaries. Whenever a suspended task resumes, it must re-verify that its premises remain valid—never adopting a type previously written by a rolled-back candidate as a permanent lambda context.

### Failure Classification and Cost Accounting

Diagnostics must sharply distinguish five root failure classes:

| Failure Class | Typical Cause | Required Diagnostic Focus |
|---|---|---|
| **Unresolved name** | Missing binding or out-of-scope identifier | Point to the unresolved identifier; suppress cascading downstream type errors |
| **Stage mismatch** | Passing a runtime expression to a `comptime` parameter or violating phase rules | Identify both the required stage and the expression's actual stage |
| **Argument/expectation conflict** | Incompatible constraints between sibling arguments, signature, and outer expectation | Show both conflicting constraint origins without favoring inspection order |
| **Protocol or source ambiguity** | Multiple competing implicit providers, trait methods, or candidate implementations | List all competing sources and explain disambiguation syntax |
| **Missing operational evidence** | Unconstrained rigid parameter or unsatisfied `requires`/trait bound | Point to the rigid parameter or missing bound at the definition or call site |

When an information producer fails (for instance, an unresolved identifier in an argument), dependent suspended tasks must either propagate the causal failure or suppress cascading secondary errors rather than waiting indefinitely or emitting noisy "unknown lambda type" diagnostics.

Instrumentation should track expression checks performed, actual suspension points created, protocol evaluations executed, and candidates explored. Elaboration cost scales with type computation and candidate search rather than raw source size; repeated observations of the same fact may be cached only when scoped to a validated context.
