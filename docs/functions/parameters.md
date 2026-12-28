# Parameters and Default Values

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/functions/parameters.md)

## Overview

A parameter declaration defines how an input enters a function, what role it plays at the call boundary, and how its value is materialized when the caller does not write a direct positional expression. The simplest parameter accepts a single positional argument; an optional parameter attaches a default computation that runs only on omission; a variadic parameter gathers multiple positional or property inputs into a single typed aggregate value; an implicit parameter draws its value from elaboration rules unless overridden explicitly by name.

Omitting an input at a call site does not mean that the parameter ceases to exist. Before control enters the function body, every required parameter must acquire either a concrete runtime value or a compile-time symbolic binding that satisfies its declared type, stage, purity, resource, and contract constraints.

Flurry separates five concerns that are often conflated in simpler call models:

1. **Surface syntax**: whether the caller writes a positional expression, a named argument `.name = expr`, a spread `...expr`, or a property `name: expr` inside an extended application.
2. **Supply resolution**: which single supply source (explicit value, collection plan, implicit elaboration, or default expression) populates each parameter slot.
3. **Evaluation and dependency order**: explicit arguments evaluate in source order, while omitted defaults materialize in parameter declaration dependency order after explicit inputs are bound.
4. **Stage and behavioral legality**: `comptime` and clause defaults follow compile-time evaluation policy, whereas runtime defaults must pass **P3 stable observation and finite completion** checking across their entire reachable call graph.
5. **Resource and cleanup responsibility**: moving, collecting, unpacking, or dropping values during call preparation is tracked per slot so that partial failures clean up exactly the resources already acquired, without double-dropping or leaking.

---

## Syntax

```text
anchored_parameter -> id | id : expr
optional_param -> .id : expr = expr
vararg_param -> ...id : expr
implicit_param -> implicit parameter
comptime_param -> comptime parameter
named_arg -> .id = expr
extend_arg -> ...expr
extended_application -> expr { (property | extend_arg | expr)* }
property -> id : expr
```

Positional variadic parameters collect positional inputs, whereas extended variadic parameters collect property inputs; the declaration form and the parameter's protocol together determine which entry point receives which inputs. Both variadic forms constrain their callers through the type of the **entire collected result** rather than forcing all incoming items into a single homogeneous element type.

Modifiers cannot be stacked arbitrarily. The legal combinations depend on the declaration kind (ordinary function, method, lambda, clause parameter, `quote` function, etc.):

| Declaration Context | Anchored (`x: T`) | Optional (`.x: T = e`) | Positional Variadic (`...xs: T`) | Extended Variadic (`...props: T`) | `implicit` | `comptime` |
|---|---|---|---|---|---|---|
| Top-level / local `fn` | Allowed | Allowed | Allowed | Allowed | Allowed | Allowed |
| Type / trait method | Allowed (plus receiver) | Allowed | Allowed | Allowed | Allowed | Allowed |
| Lambda (`\|...\| ...`) | Allowed | Disallowed | Disallowed | Disallowed | Disallowed | Disallowed |
| `where` clause parameter | Allowed (stage/type/value) | Allowed (clause default policy) | Allowed (variadic clause) | N/A | Disallowed | Always compile-time |

Syntactic markers distinguish supply roles unambiguously at the call site:

- `.name = expr` targets a parameter by name and supplies its **complete** value.
- `name: expr` inside `{ ... }` is a **property entry** routed to an extended variadic (property collection) parameter.
- `...expr` inside either `(...)` or `{ ... }` is a **positional spread** that unpacks a tuple into positional inputs.

---

## Formal Definition

### Parameter Categories

Every function parameter belongs to one of five supply categories:

| Category | Input Cardinality | Default or Ingestion Mechanism | Notes |
|---|---|---|---|
| **Anchored** | Exactly one argument per parameter | Must receive that argument positionally; lambda call parameters admit only this category | Does not become optional or accept `.name = expr` automatically |
| **Optional** | Zero or one argument | Must declare a default expression evaluated only when omitted | Accepts `.name = expr` for explicit override |
| **Variadic (Positional)** | Zero, one, or many positional inputs assembled into one value | Collected into a tuple by default; customizable via trait protocol | Accepts `.name = expr` to supply the entire collected value directly |
| **Extended Variadic (Property)** | Zero, one, or many property inputs assembled into one value | Collected into an anonymous struct by default; customizable via trait protocol | Accepts `.name = expr` to supply the entire collected record directly |
| **Implicit** | Zero or one explicit input | Supplied automatically by elaboration protocol; can also be overridden explicitly by name | Accepts `.name = expr` to suppress automatic supply |

The `comptime` modifier selects **stage** rather than replacing the parameter's supply category. Likewise, `quote`, `lambda`, `case`, `catch`, and method receivers each have dedicated roles governed by [Parameter Stages](comptime_fn.md) and [Parameter Elaboration](parameter-elaboration.md). None of these orthogonal dimensions enlarges the set of parameter categories allowed on lambda expressions.

#### Parameter Category and Call-Site Interaction Matrix

Each parameter category admits a well-defined subset of call-site surface forms:

| Parameter Category | Positional `expr` | Named `.name = expr` | Property `k: v` in `{ ... }` | Spread `...expr` | Omitted at Call Site |
|---|---|---|---|---|---|
| **Anchored** (`x: T`) | Allowed (1-to-1) | **Rejected** | **Rejected** | Consumes tuple elements positionally | **Rejected** |
| **Optional** (`.x: T = e`) | **Rejected** (must use name or omit) | Allowed (skips default) | **Rejected** | **Rejected** | Allowed (evaluates `e` in def scope) |
| **Positional Variadic** (`...xs: T`) | Allowed (collects item) | Allowed (whole pack; forbids collection) | **Rejected** | Allowed (unpacks tuple items into pack) | Allowed (collects empty pack if type/protocol permits) |
| **Extended Variadic** (`...ps: T`) | **Rejected** | Allowed (whole pack; forbids collection) | Allowed (collects named field) | **Rejected** (spreads target positional slots) | Allowed (collects empty record if type/protocol permits) |
| **Implicit** (`implicit x: T`) | **Rejected** | Allowed (overrides elaboration) | **Rejected** | **Rejected** | Allowed (supplied by elaboration protocol) |

#### Lambda Parameter Restriction

Lambda expressions intentionally accept **anchored** parameters only. Adding optional defaults, variadic collection, `implicit` supply, or `comptime` parameters to a lambda signature is rejected:

```flurry
-- Valid: lambda with anchored parameters only.
let add = |left: u32, right: u32| left + right;

-- Rejected: lambdas do not support optional default parameters.
let invalid_lambda_optional = |left: u32, .right: u32 = 1| left + right;

-- Rejected: lambdas do not support variadic collection parameters.
let invalid_lambda_vararg = |...items: Tuple<u32, u32>| items;
```

When a higher-order interface needs optional defaults, variadic collection, or elaboration-driven implicit supply, declare a named `fn` instead of a lambda.

---

### Explicit Named Supply

Variadic parameters, extended variadic parameters, `implicit` parameters, and `optional` parameters all accept explicit named supply using `.name = expr`.

When a caller writes `.name = expr`:

1. **Bypass of local default/protocol**: The expression supplies the parameter's **complete** value directly. Neither the default expression, nor implicit elaboration, nor element-by-element collection runs for that parameter slot.
2. **Full semantic checking still applies**: The supplied expression must still satisfy the parameter's declared type, stage (`comptime` vs runtime), receiver/argument adaptations, resource transfer rules, and function contracts.
3. **No double-wrapping for variadics**: Supplying a tuple directly to a positional variadic parameter via `.items = tuple_value` binds `tuple_value` as `items`. It is never wrapped inside an extra outer 1-element tuple.
4. **No duplicate or hybrid supply**: A single parameter slot cannot be supplied twice (e.g., two `.limit = ...` arguments), nor can it simultaneously receive a whole pack via `.items = ...` and accumulate additional collected items from positional or property inputs.
5. **No implicit parameter synthesis**: An unknown `.name = expr` is always a compile-time error; unknown names never silently synthesize extra parameters or get ignored.
6. **Anchored parameters remain positional**: Ordinary anchored parameters do not automatically become named optional parameters merely because `.name = expr` syntax exists in the language.

Surface call forms and underlying supply mechanisms should be read as distinct layers:

| Call-Site Form | Target Slot | Runs Slot's Default / Collection / Implicit Protocol? |
|---|---|---|
| Positional `expr` | Next anchored parameter, or one item for positional collection | Depends on positional mapping (collects if targeting variadic) |
| `.limit = expr` | Legal named entry (`optional`, `implicit`, etc.) named `limit` | **No** — bypasses default or automatic supply |
| `.items = tuple_value` | Complete value for a positional variadic parameter `items` | **No** — bypasses collection and adds no outer tuple wrapper |
| `name: value` inside `{ ... }` | One property entry for an extended variadic parameter | **Yes** — handled by the corresponding property collection entry |

The dot-and-equals syntax of named arguments (`.name = expr`) and the colon syntax of properties (`name: value`) serve distinct purposes:

- Passing a whole property pack directly uses `.name = expr`, **even when the pack has exactly one field**.
- Passing individual property entries uses `name: value` inside an extended application `{ ... }`.

#### Direct Pack Supply vs. Single-Element Collection

```flurry
fn wrap_one(...items: Tuple<u32>) -> u32 {
    let (only,) = items;
    only
}

fn accept_single(...cfg: T) -> T
where T
{
    cfg
}

test {
    -- Positional collection gathers one element into Tuple<u32>:
    let a = wrap_one(42u32);
    -- Direct named supply provides the full Tuple<u32> without wrapping again:
    let b = wrap_one(.items = (42u32,));

    -- Property collection gathers one property into an anonymous record:
    let c = accept_single { count: 7u32 };
    -- Direct named supply provides the already-formed record directly:
    let d = accept_single(.cfg = c);
    println("{} {} {}", a, b, d.count);
}
```

#### Explicit Override of `implicit` Parameters

An `implicit` parameter follows the same `.name = expr` override rule as optional and variadic parameters:

- When omitted, elaboration supplies the argument automatically according to the parameter's protocol (see [Parameter Elaboration](parameter-elaboration.md)).
- When written as `.name = expr`, the explicit expression supplies the complete value directly and suppresses the automatic elaboration protocol for that slot, while still undergoing normal type, stage, and contract checking.

```flurry
fn log_entry(message: str, implicit level: u8) -> u8 {
    level
}

test {
    -- Explicit named override bypasses implicit elaboration for `level`:
    let explicit_level = log_entry("started", .level = 2u8);
    println("{}", explicit_level);
}
```

#### Rejected Named-Supply Patterns

```flurry
fn greet(who: str, .times: u32 = 1) -> u32 {
    times
}

-- Rejected: `who` is an anchored parameter, not optional/implicit/variadic.
fn bad_named_anchored() -> u32 {
    greet(.who = "world")
}

-- Rejected: `.times` is supplied twice; later arguments never silently overwrite earlier ones.
fn bad_duplicate_named() -> u32 {
    greet("world", .times = 1, .times = 2)
}

-- Rejected: `.count` is not a parameter of `greet`.
fn bad_unknown_named() -> u32 {
    greet("world", .count = 3)
}
```

#### Step-by-Step Resolution Walkthrough

When a call mixes positional arguments, named overrides, and omitted parameters—for example `configure(10, .retries = 4)` targeting `fn configure(base: u32, .timeout: u32 = base * 2, .retries: u32 = 1, .budget: u32 = timeout + retries)`—resolution executes in four distinct phases:

1. **Map positional arguments**: `10` binds to the first anchored parameter `base` (transitioning `base`: `Unsupplied -> DirectlySupplied`).
2. **Map named arguments**: `.retries = 4` binds directly to `retries` (`Unsupplied -> DirectlySupplied`), locking out `retries`'s default expression `1`.
3. **Evaluate explicit arguments in source order**: `10` and `4` are evaluated in call-site order and checked against `u32`.
4. **Materialize omitted defaults in declaration order**:
   - `.timeout` is omitted (`PendingDefault`) and depends only on `base` (already `Completed`), so `base * 2` evaluates to `20`.
   - `.budget` is omitted (`PendingDefault`) and depends on `timeout` (`20`) and `retries` (`4`), so `timeout + retries` evaluates to `24`.

Explicitly supplying `.retries = 4` never forces `.timeout` to be supplied explicitly, nor does it cause `.budget` to see the overridden default `1`.

---

### Optional Default Values

#### Scope, Triggering, and Dependency Order

An optional parameter's default expression obeys three foundational lifecycle rules:

1. **Lexical resolution at definition**: Every identifier in a default expression resolves in the **function's definition scope**, never in the caller's local scope. A caller local variable with the same name cannot hijack or shadow a name inside the default expression.
2. **Prior-parameter dependence only**: A default expression may reference parameters declared **earlier** in the same signature (including earlier optional, `comptime`, or clause parameters). It cannot reference itself or any parameter declared later.
3. **Conditional evaluation after explicit arguments**: Default expressions run **only** when their corresponding input is omitted. Call preparation first evaluates all explicit caller arguments in source order, binds them to their target parameters, and then evaluates the remaining omitted defaults in parameter declaration dependency order.

Because runtime defaults execute at call preparation time on each call where the argument is omitted, "resolved at definition" does **not** mean "computed once at definition time."

#### Runtime Purity (P3) and Finiteness Requirements

Every **runtime** default computation must achieve **P3 stable observation and finite completion under valid entry**:

- **Allowed**: Reading valid prior parameter values and observing valid state reachable from prior inputs without altering observable state.
- **Disallowed**: Implicitly mutating entry-observable external state, performing I/O or observable output, invoking unknown callbacks without behavioral proof, entering unproved-finite recursion or non-terminating loops, or delivering new observable resource identities.
- **Full accounting**: Implicit argument adaptations, intermediate conversions, and temporary-value cleanup (`Drop`) executed during default evaluation all count as part of the default computation and must satisfy the same P3 and finiteness criteria.

Checking is **not** restricted to literals or syntactically local expressions. Open functions called inside runtime defaults undergo full call-graph P3 analysis. For example, a helper `pure fn invert(value: bool) -> bool { not value }` can legitimately supply `.next: bool = invert(value)` for a preceding `bool` parameter.

#### Behavioral Policy by Parameter Context

Different parameter and argument positions are governed by distinct evaluation policies:

| Context | Evaluation Stage | Purity / Side-Effect Policy | Termination / Finiteness Requirement |
|---|---|---|---|
| **Runtime optional default** (`.x: T = expr`) | Runtime (call preparation, on omission only) | **P3 stable observation** (may read valid entry state; no external writes, no I/O, no new observable resource identities) | Must be proved **finitely completing** under valid entry |
| **`comptime` optional default** (`comptime .x: T = expr`) | Compile time (on omission only) | [Compile-Time Evaluation Policy](../comptime/purity-and-normal-form.md) | Compile-time evaluator termination / resource budget |
| **`where`-clause default** (`where .T: Type = ...`) | Compile time / elaboration | Normalization / defer policy ([Compile-Time Evaluation Policy](../comptime/purity-and-normal-form.md)) | Normalization policy |
| **Explicit caller argument** (`.x = expr` or positional) | Runtime (or `comptime` if parameter is `comptime`) | Ordinary caller expression rules (I/O, writes, effects allowed per caller's own contract) | Ordinary caller contract (no P3 default restriction) |

This separation explains why a call-site override `.limit = announce_limit()` may perform I/O while placing `announce_limit()` inside the default definition `.limit: u32 = announce_limit()` is rejected.

#### Comptime Inputs and Staged Computations Inside Runtime Defaults

When a runtime default calls an already-formed open instance that retains `comptime` parameters, the presence of `comptime` parameters does not by itself reject the default:

- **Stage checking** verifies that every required `comptime` input is available at the call site.
- **P3 analysis** independently checks the computation of the actual arguments and the body of the callee instance.

Current P3 checking accepts both:
- Completed canonical constants; and
- Argument computations that depend on declared `comptime` parameters of the enclosing signature—such as `mode`, `not mode`, `mode == false`, or local bindings inside blocks—whose concrete values are supplied at each call site rather than known statically at the definition site.

Key constraints on staged default expressions:

| Rule | Normative Requirement |
|---|---|
| Staged provenance | Every free binding used in a staged sub-computation must have compile-time (staged) evidence. |
| Side effects & finiteness | The staged computation itself must still pass finiteness and side-effect checks. |
| All-branch verification | Definition checking covers **every** reachable branch of the callee and the default expression, not only branches chosen by existing call sites. |
| No runtime promotion | An ordinary runtime local variable or runtime parameter never gains `comptime` eligibility merely by appearing in a staged context or inline selector. |
| Unconfirmed inputs | Computations depending on other unconfirmed inputs still require independent availability evidence. |
| Override does not waive legality | Even if every call site explicitly overrides a default—or if the function is never called at all—an illegal default definition (or an illegal branch inside it) is still rejected; conversely, a valid definition passes without needing a call site. |
| Termination boundary | Recursion without termination proof and loops without finiteness proof remain rejected. |

##### Forwarding Prior `comptime` Parameters in Runtime Defaults

A runtime default can forward an earlier `comptime` parameter into a helper while keeping runtime arguments strictly at runtime:

```flurry
fn invert(comptime mode: bool, value: bool) -> bool {
    if mode { not value } else { value }
}

fn take(comptime mode: bool, value: bool, .next: bool = invert(mode, value)) -> bool {
    next
}

fn check() -> bool {
    take(true, false) and not take(false, false)
}
```

In `check()`:
- The first call supplies `mode = true`, so `invert(true, value)` receives `true` as its completed `comptime` input and evaluates `not value` at runtime (`true`).
- The second call supplies `mode = false`, so `invert(false, value)` returns `value` at runtime (`false`), and `not false` is `true`.
- Forwarding `mode` never lifts the runtime parameter `value` to compile time.
- Chained defaults continue to read the actual values supplied to prior parameters for the current call.

If the helper function's parameter and result domains are already definite, it may also use `inline if` to expand its body according to the `comptime` input:
- At the **definition site**, the compiler checks **all** branches for type legality, P3 stability, and finiteness. This definition-side representation exists solely for behavioral verification; it is not materialized as an executable function.
- At each **call site**, once the `comptime` input arrives, the compiler selects and expands the active branch.
- An invalid branch inside `inline if` causes the definition to be rejected even if callers always override the default or never instantiate that branch.

##### Inline Control Flow Directly Inside Default Expressions

A default expression may contain inline control flow directly. Compile-time selection dependence is not determined solely by the `subject`—it also arises from **patterns** and **guards**. Even when the subject is a constant literal, a pattern may read a `comptime` parameter supplied at the call site:

```flurry
fn take(
    comptime mode: bool,
    value: bool,
    .next: bool = inline if true is do {
        'mode => not value,
        _ => value,
    },
) -> bool {
    next
}

fn check() -> bool {
    take(true, false) and not take(false, false)
}
```

Here, `'mode` reads the value of the preceding `comptime` parameter `mode`:
- When `mode` is `true`, the first arm matches and emits `not value`.
- When `mode` is `false`, the fallback arm emits `value`.
- In both calls, `value` remains an ordinary runtime input.
- Dependency scanning must **not** eagerly evaluate the match at definition time simply because the subject `true` is constant; likewise, staged inputs forwarded through valid local bindings must not lose their staged provenance.
- Replacing `comptime mode: bool` with a runtime `mode: bool` is rejected: an ordinary runtime parameter is never promoted to `comptime` simply because it appears inside an `inline` selector.

##### Inline Branches Inside Pattern Transformations

Pattern transformations inside default expressions may also use inline branches without requiring the entire destructured value to be known at compile time:

```flurry
fn transform(
    comptime mode: bool,
    value: bool,
    .next: bool = do {
        let (first and (inline if mode { not first } else { first }) is result) = value;
        result
    },
) -> bool {
    next
}
```

In this example:
- `mode` selects at compile time which transformation expression is generated.
- `first` binds the runtime input `value`, applies the selected transformation, and binds the output to `result`.
- Definition-site checking must neither eagerly evaluate the `inline` selector just because it sits inside a `let` pattern, nor skip checking the unselected branch.
- Changing `mode` to a runtime parameter makes the `inline if` selector illegal and must be rejected.

```flurry
-- Rejected: `mode` is a runtime parameter and cannot drive an `inline if` selector.
fn invalid_runtime_inline_default(
    mode: bool,
    value: bool,
    .next: bool = do {
        let (first and (inline if mode { not first } else { first }) is result) = value;
        result
    },
) -> bool {
    next
}
```

##### Unconditional and Guarded Data `const` Declarations in Default Blocks

An unconditional data `const` inside a default block may depend on earlier `comptime` parameters:

```flurry
fn take(
    comptime mode: bool,
    value: bool,
    .next: bool = do {
        const selected = not mode;
        invert(selected, value)
    },
) -> bool {
    next
}
```

At the definition site, the compiler retains the checked constant expression and its pattern exports without prematurely evaluating them; each concrete call materializes the constant using that call's actual inputs. Chained `const` aliases, tuple destructuring, known `Type` constants, and ordinary function-declaration constants each preserve their respective semantic information.

Data `const` declarations with a `guard` and an `else` clause are likewise checked at definition time and selected according to each call's `comptime` inputs:

```flurry
fn take(
    comptime mode: bool,
    .next: bool = do {
        var selected = false;
        while true {
            const found if mode = true else { break; };
            selected = found;
            break;
        }
        selected
    },
) -> bool {
    next
}

fn run() -> bool {
    take(true) and not take(false)
}
```

Normative rules for guarded data `const` in defaults:

1. **Compile-time evidence required**: The initializer, any computation embedded in the pattern, and the `if` guard must all have compile-time evidence.
2. **Guard visibility**: The guard may read candidate bindings introduced by the current pattern match.
3. **`else` branch rules**: The `else` block executes in the outer runtime scope, **cannot** reference names exported only on `const` success (such as `found`), and **must diverge** (e.g., `break`, `return`).
4. **Loop control locality**: A `break` inside the default expression exits only the loop inside that default expression—never a loop in the caller.
5. **Materialization and closure state**: Exported values materialize only after selection succeeds. Side effects performed by a guard on a compile-time closure environment must not be frozen prematurely during definition checking.
6. **Structural `Type` evidence**: Known `Type` structural evidence produced by checked `const` bindings remains available to subsequent type annotations.

```flurry
-- Rejected: the `else` branch of a guarded `const` must diverge and cannot read `found`.
fn invalid_guarded_const_else(
    comptime mode: bool,
    .next: bool = do {
        const found if mode = true else { false };
        found
    },
) -> bool {
    next
}
```

##### Loop Finiteness Inside Default Computations

In the guarded-`const` example above, every path through the `while true` loop exits via `break`, so control never enters a second iteration.

The current finiteness checker accepts a loop when:
- Its body cannot fall through to the loop header; **and**
- It contains no `continue` targeting that loop; **and**
- Every operation, call, and nested loop inside the body independently passes behavior and finiteness checks.

Any loop with an active back-edge, an infinite sub-loop, or an unproved-terminating recursive call is rejected. This criterion is a concrete **finiteness evidence strategy** in the current checker; it does not narrow the language contract to forbid provably terminating general loops in the future.

```flurry
-- Rejected: loop body can fall through to a back-edge without a finiteness proof.
fn invalid_looping_default(
    limit: u8,
    .done: bool = do {
        var remaining = limit;
        while remaining > 0 {
            remaining -= 1;
        }
        true
    },
) -> bool {
    done
}
```

##### Open Function Declarations and Clause Instantiation as `const` in Defaults

An open function declaration whose signature is already definite and requires no clause instantiation can be stored in a `const` binding and then invoked with ordinary `comptime` arguments:

```flurry
fn invert(comptime mode: bool, value: bool) -> bool {
    inline if mode { not value } else { value }
}

fn take(
    comptime mode: bool,
    value: bool,
    .next: bool = do {
        const operation = invert;
        const selected = not mode;
        operation(selected, value)
    },
) -> bool {
    next
}
```

- `operation` preserves the declaration's identity and signature; concrete instantiation happens only at the call `operation(selected, value)` once `selected` is known.
- Identity metadata and function-value tags alone do not supply an executable body.
- Taking a function as a value does not automatically grant unimplemented `optional` or `implicit` parameter protocols.
- Open function values whose signatures are not yet formed remain an independent implementation gap.

When a function has clause parameters (`where ...`), those clauses can either be instantiated explicitly or inferred from a contextual function type before calling with ordinary `comptime` arguments:

```flurry
fn choose(comptime mode: bool, first: T, second: T) -> T
where T
{
    inline if mode { first } else { second }
}

fn run() -> bool {
    const explicit = choose<bool>;
    const contextual: fn(comptime bool, bool, bool) -> bool = choose;
    explicit(true, true, false) and contextual(false, false, true)
}
```

- Clause arguments become part of the stored function identity (`choose<bool>`).
- Ordinary `comptime` parameters (`mode`) are still supplied at the call site and cannot be substituted with runtime values.
- Value clauses are checked strictly against their declared domain: for `where flip: bool`, explicit instantiation accepts `true` and rejects the type value `bool`.

```flurry
fn gated(value: bool) -> bool
where flip: bool
{
    inline if flip { not value } else { value }
}

-- Valid: `true` belongs to the declared domain `bool`.
const valid_gated = gated<true>;

-- Rejected: `bool` is a `Type`, not a value of type `bool`.
const invalid_gated = gated<bool>;
```

---

#### Stability Scope, Pointer Reads, and Cache Boundaries

Stability evidence holds **only within the scope in which it was established**:

- Dereferencing the same pointer in two separate calls can observe two different values if mutations occurred between calls.
- A runtime default therefore **cannot** be memoized across calls keyed solely by pointer bit patterns.
- Default purity never permits duplicating non-`Copy` ownership responsibilities.

The current implementation verifies `Copy` content reads through ordinary pointers in default computations, including field projections and finite helper calls:

- **Scope of stability**: A single default evaluation.
- **What is checked**: The analyzer inspects the entire default expression and all known callees, rejecting pointer writes, unknown calls, and unproved-finite loops or recursion.
- **Memory availability**: The read locations themselves are still verified valid by the resource and memory-verification layers.
- **No accidental promotion**: Passing this check does not promote a pointer-reading helper into a `pure fn`, nor does it authorize reusing a read value across distinct calls.

```flurry
fn observed(pointer: *bool, .value: bool = pointer.*) -> bool {
    value
}

fn example() -> bool {
    var flag = false;
    let first = observed(flag.ref);
    flag = true;
    let second = observed(flag.ref);
    not first and second
}
```

Here, `first` reads `false` and `second` reads `true`, so `example()` returns `true`. The write `flag = true` happens **between** the two default evaluations. Moving a write through `pointer` into the default expression itself violates P3 stable observation and is rejected:

```flurry
-- Rejected: mutating through a pointer inside a default expression violates P3 stability.
fn invalid_mutating_default(
    pointer: *bool,
    .value: bool = do {
        pointer.* = true;
        pointer.*
    },
) -> bool {
    value
}
```

---

#### Closures, Code-Identity Snapshots, and Aggregate/Enum Tracking

##### Immediately Invoked Closures

A default expression may construct and immediately invoke a closure that captures verifiable `Copy` values—for example `(|| pointer.* and enabled)()`:

- The capture snapshot is recorded at closure construction, and the invoked closure body is verified immediately thereafter.
- A captured pointer retains its reference to the original checked location; storing a pointer inside a closure environment does not sever or obscure its memory dependency.
- This capability does **not** grant `Copy` to closure types, nor does it treat a closure arriving from an unknown parameter as a known pure computation.
- An immediate closure call may also receive explicit callback arguments that have known behavioral evidence; purity analysis and memory verification independently check callback behavior and true pointer provenance.
- More general passing of capturing closure environments across arbitrary boundaries still depends on complete capture contracts.

##### Code-Identity Snapshots for Captured Callbacks

When a closure captures a local callback that carries code-identity evidence, behavioral analysis snapshots the candidate set at **construction time**:

1. Reassigning the original local variable after closure construction does not change the callback captured inside the existing closure.
2. When multiple candidate implementations may inhabit the captured callback, **every** candidate must satisfy the behavioral requirements at the call site.
3. The behavior cache keys on both the closure definition and its concrete code-capture environment—never reusing conclusions solely by function signature or source text.
4. Capture delivery and environment cleanup remain verified independently by the resource layer.

##### Factory Boundaries and Field-Path Precision

Code-identity snapshots cross factory return boundaries: when a factory captures a callback into a closure and returns or forwards it through other functions, the caller still verifies the call against the actual candidate set. Nested code captures carry their evidence layer by layer. Returning a closure from a function never by itself constitutes a purity promise.

Within structs and tuples, code-identity evidence propagates **per field path**:
- Field projections, structural destructuring, and factory returns keep distinct fields separate and never conflate two callbacks merely because they share the same function type.
- This precision tracks **owned** fields only; it never pierces through pointer dereferences to synthesize code identity.

For example, runtime P4 checking follows `Ops.action` through the captured environment into the returned closure's call site:

```flurry
typealias Action = fn(bool) -> bool;
impl Copy for Action {}
struct Ops { action: Action }

fn invert(value: bool) -> bool { not value }

fn make(ops: Ops) -> %{ops: Ops} fn(bool) -> bool {
    |value| ops.action(value)
}

pure fn run() -> bool {
    let action = make(Ops { action: invert });
    action(false)
}
```

##### Branches, Loops, and Enum Variant Preconditions

| Control / Data Construct | Code-Identity Tracking Rule |
|---|---|
| Conditional branches (`if` / `match`) | All candidate callbacks delivered by any reachable branch must satisfy the call's requirements; updating a field invalidates prior candidate proofs for that field. |
| Whole-aggregate replacement in loops | Solves a per-owned-field candidate fixed point across local aliases, destructuring, and factory returns. Callbacks written in later iterations must be included **before** verifying the first iteration; checking only the loop-entry initial value is unsound. |
| Unknown sources | Remain `Unknown`. Missing evidence causes proof rejection; a field's function type never substitutes for concrete behavioral evidence. P3 `Copy`, stable observation, and finite completion still apply independently to defaults. |
| Enum code fields | Carry **variant preconditions**: `.none` lacks `.some(action)`'s callback, which is distinct from an existing `.some(action)` whose `action` is `Unknown`. Construction, branch joins, parameter passing, and closure capture preserve this distinction; matching `.some(action)` transfers that variant field's evidence to `action`. |
| `or` patterns | Merge candidates from **all** reachable alternatives—never take only the first branch. |
| Nested enums | Absence of an inner variant cannot cause the checker to ignore the behavior of an already-present outer value. |
| Loop variant switching | Follows the same preconditions across destructuring, reconstruction, and named forwarding. Having no candidates yet during fixed-point iteration is a transient state, **not** an absence proof, and cannot be exported early into factory inputs or closure captures. Unknown loop inputs stay `Unknown`. |

The example below illustrates variant-preconditioned code tracking across enum construction, `match`, and `or` patterns:

```flurry
typealias Action = fn(bool) -> bool;
impl Copy for Action {}

enum MaybeAction {
    none,
    some(Action),
}

fn invert(value: bool) -> bool { not value }
fn keep(value: bool) -> bool { value }

pure fn run_checked(select_first: bool, use_none: bool) -> bool {
    let maybe = if use_none {
        MaybeAction.none
    } else if select_first {
        MaybeAction.some(invert)
    } else {
        MaybeAction.some(keep)
    };
    maybe match {
        MaybeAction.none => false,
        MaybeAction.some(action) => action(true),
    }
}
```

In `run_checked`:
- The `.none` branch contributes no callback to `.some`'s payload (it does **not** taint `.some(action)` as `Unknown`).
- The two `.some` branches contribute the candidate set `{invert, keep}`.
- At `action(true)`, both `invert` and `keep` satisfy P4, so the call passes. If an additional branch constructed `MaybeAction.some(unknown_param)`, the candidate set would include `Unknown` and proof would be rejected.

##### Computation Patterns (`first and expr is next`)

A computation pattern `first and expr is next` is checked strictly in left-to-right order: `first`, then `expr`, then `next`:

- Code identity produced by `expr` belongs to the newly computed result and cannot be borrowed from the original matched value.
- Function calls, guards, and failing alternatives inside a pattern all belong to the enclosing expression's behavior; failure of a later structural match never erases the side effects or cost of computations that already ran.
- The current implementation supports scalars and capture-free code values with `Copy` evidence, enabling default parameters to acquire known, finitely-completing callbacks via computation patterns.
- Inside loops, computation patterns generate binding equations for each step's own result; chained computations may reference earlier bindings, while bindings private to an `or` alternative and unified post-match bindings are tracked separately.
- Observation blocks may declare and reassign block-private `Copy` code locals, but cannot use them to mutate external resources.
- Computation results carrying owned resources and fallible observation calls still require dedicated failure-path delivery support.

The following computation pattern constructs a new `next` on each iteration and delivers it to the next iteration:

```flurry
trait Copy {}
typealias Action = fn(bool) -> bool;
impl Copy for Action {}

fn invert(value: bool) -> bool { not value }
fn forward(action: Action) -> Action { action }

pure fn run() -> bool {
    var action = invert;
    var remaining: u8 = 2;
    while remaining > 0 {
        action = false match {
            _ and do {
                var local = invert;
                local = forward(action);
                local
            } is next => next
        };
        remaining -= 1;
    }
    action(false)
}
```

In this loop, `forward(action)` executes **once** per match attempt. Checking whether observation permits calling `forward(action)` does not create a second execution or a second cleanup plan. If `local` were reassigned from an unknown parameter callback, the prior `invert` evidence would no longer prove that the final `action(false)` call is pure.

---

#### Concrete Trait Calls, Preconditions, and Policy Boundaries in Defaults

##### Concrete Trait Calls

When a default expression invokes a trait method on a concrete type whose implementation is uniquely resolved, behavioral analysis may draw P3/finiteness evidence from the **selected implementation's body**, even when the trait interface declares program preconditions or postconditions.

Crucially, implementation selection is used **only** for behavioral analysis; the original trait call retains its complete interface contract:

```flurry
typealias Byte = u8;

trait Next {
    fn next(value: Byte) -> Byte where requires value < 255;
}

impl Next for Byte {
    fn next(value: Byte) -> Byte { value + 1 }
}

fn take(
    value: Byte,
    .next: Byte = if value < 255 { Byte.as(Next).next(value) } else { value },
) -> Byte {
    next
}
```

- The `if value < 255` branch establishes the interface precondition `value < 255`, and the concrete `impl Next for Byte` body supplies finite, stable behavioral evidence.
- Removing the `if` guard leaves `value` unconstrained, so the call fails precondition verification—a finite implementation body never waives an unsatisfied interface precondition.
- Interface postconditions and any necessary runtime checks are preserved.
- This behavioral analysis does **not** automatically grant memory footprints for pointer accesses; interfaces with program predicates still require separate memory-contract composition.
- When value parameters participate in implementation selection and behavioral analysis, they retain their declared value domain and are never conflated with `Type` parameters.

##### Runtime Check Failures, Stage Policy, and Precondition Ordering

1. **Failure paths**: A failed runtime check inside a default expression is a call-preparation failure path. Proving that a computation is total on valid inputs never authorizes deleting precondition checks.
2. **Stage policy separation**: `comptime` parameters and `where`-clause defaults follow the [Compile-Time Evaluation Policy](../comptime/purity-and-normal-form.md), **not** runtime P3 restrictions.
3. **Runtime supply and override propagation**: Defaults may invoke ordinary helper functions meeting these requirements. Execution still occurs at runtime; explicitly overriding a parameter skips its default expression, and subsequent defaults observe the overridden value:

```flurry
fn opposite(value: bool) -> bool { not value }

fn choose(
    first: bool,
    .second: bool = opposite(first),
    .third: bool = opposite(second),
) -> Tuple<bool, bool> {
    (second, third)
}

test {
    let (second, third) = choose(true, .second = true);
    println("{} {}", second, third);
}
```

Output: `true false`. `opposite` runs only once (for `third`), reading the explicitly supplied `second = true`.

4. **Default evaluation precedes callee preconditions**: Defaults are evaluated **before** the callee's own `requires` clauses are checked. Consequently, a default expression cannot rely on an unestablished `requires` clause of the enclosing function to prove a call inside the default legal; the default expression must establish any needed precondition locally (for instance with an `if` guard or a checked condition) before executing the guarded operation.

```flurry
-- Rejected: `value < 255` from `where requires` is NOT established yet when evaluating `.next`.
fn invalid_default_relies_on_callee_requires(
    value: u8,
    .next: u8 = Byte.as(Next).next(value),
) -> u8
where requires value < 255
{
    next
}
```

---

### Collection Semantics

Both built-in collection modes preserve exact types and resource semantics:

1. **Positional collection (`...items: T`)**: Preserves the individual type and source order of every collected positional input (forming a tuple by default).
2. **Property collection (`...properties: T`)**: Preserves each field's name and its own individual type (forming an anonymous struct by default); it never coerces heterogeneous fields into a common element type.
3. **Protocol encapsulation**: Custom collection protocols alter only how their own parameter is assembled; they cannot rewrite unrelated parameters or arbitrarily reorder the outer call. See [Parameter Elaboration](parameter-elaboration.md) for the exact protocol boundaries.
4. **By-value resource transfer**: Collection preserves by-value delivery semantics for every collected element. Collecting a non-`Copy` value transfers its ownership responsibility into the pack; re-delivering the assembled pack obeys the pack's actual capabilities (`Once` / `Copy` / `Drop`).
5. **Single binding**: A collected parameter introduces exactly **one** binding in the function body. The body does not automatically receive separate local variables named after each raw argument or property.

---

### Parameter Dependencies and Default Paths

Dependency flow across a parameter list is strictly left-to-right:

- A later default expression may read any earlier bound parameter—whether that earlier parameter was supplied explicitly by the caller or materialized by its own default.
- A default expression may **never** reference a parameter declared after it (forward reference) or itself (self-reference).
- Supplying an optional parameter explicitly disables **only** that parameter's own default path. Subsequent omitted parameters still execute their defaults and observe the newly bound explicit value.
- All non-parameter identifiers inside a default expression bind in the **definition scope**, never in the caller's lexical environment. Runtime reads (such as dereferencing a parameter pointer) occur during the current call's preparation phase.

| Scenario | Parameter `a` | Parameter `b` (`.b = f(a)`) | Parameter `c` (`.c = g(b)`) |
|---|---|---|---|
| `call(x)` | Bound to `x` | Evaluates `f(x)` | Evaluates `g(b)` |
| `call(x, .b = y)` | Bound to `x` | Bound to `y` (`f` skipped) | Evaluates `g(y)` |
| `call(x, .c = z, .b = y)` | Bound to `x` | Evaluates `z` then `y` in source order; binds `b = y`, `c = z` | Both `f` and `g` skipped |

#### Definition-Scope Resolution vs. Caller Locals

Because default expressions resolve strictly in the callee's definition scope, identically named variables in the caller never interfere with default evaluation:

```flurry
const DEFAULT_STEP: u32 = 4;

fn advance(start: u32, .step: u32 = DEFAULT_STEP) -> u32 {
    start + step
}

test {
    -- Caller's local `DEFAULT_STEP` does NOT shadow the binding inside `advance`'s default.
    let DEFAULT_STEP: u32 = 99;
    let moved = advance(10);
    let overridden = advance(10, .step = DEFAULT_STEP);
    println("{} {}", moved, overridden);
}
```

Output: `14 109`. In `advance(10)`, `.step` resolves `DEFAULT_STEP` in `advance`'s definition scope (`4`). In `advance(10, .step = DEFAULT_STEP)`, the caller explicitly supplies the argument expression in the caller's scope (`99`).

Likewise, a default expression cannot introduce a cyclic or forward dependency across parameters:

```flurry
-- Rejected: self-referential default expression.
fn invalid_self_default(.limit: u32 = limit) -> u32 {
    limit
}
```

---

### Parent Value Parameters and Ordinary `comptime` Inputs

A method declared inside a parameterized container may capture the container's value parameter while also accepting a `comptime` `Type` input in its own ordinary parameter list. Call constraints strictly preserve each parameter's declared kind: substituting a captured `bool` alongside a `Type` argument never turns the `bool` into a `Type`.

```flurry
struct Tagged where enabled: bool { flag: bool }

struct Holder where enabled: bool {
    pub fn keep(comptime T: Type, value: T) -> T
    where requires T == Tagged<enabled>
    {
        value
    }
}

fn check() -> bool {
    let result = Holder<true>.keep(Tagged<true>, Tagged<true> { flag: true });
    result.flag
}
```

Key semantic invariants here:
- `Holder<false>.keep(Tagged<true>, ...)` is rejected because `Tagged<true> == Tagged<false>` does not hold.
- Method forwarding, trait default methods, and inline expansion inside staged calls all enforce the exact same constraint.
- Runtime arguments (`value`) still evaluate exactly once.
- `T == Tagged<enabled>` is a **type proposition** (discharged by PTC); the captured `enabled` serves as a nominal type index and does not become a program-state assumption.

```flurry
-- Rejected: `Holder<false>` binds `enabled = false`, so `Tagged<true> == Tagged<false>` fails PTC.
fn invalid_mismatch() -> bool {
    let result = Holder<false>.keep(Tagged<true>, Tagged<true> { flag: true });
    result.flag
}
```

| Parameter Role | Kind Preserved During Substitution | Role in `requires T == Tagged<enabled>` |
|---|---|---|
| Container `where enabled: bool` | Value parameter (`bool`) | Nominal type index on `Tagged<enabled>`; never coerced to `Type` or turned into runtime state |
| Method `comptime T: Type` | Type parameter (`Type`) | Left-hand side of a PTC type-equality proposition |
| Method `value: T` | Ordinary runtime value parameter | Evaluated once at runtime; typed against the proved `T` |

---

## Common Examples

### Default Depending on an Earlier Parameter

```flurry
fn select_limit(requested: u32, .limit: u32 = requested) -> u32 {
    limit
}

test {
    println("{} {}", select_limit(12), select_limit(12, .limit = 7));
}
```

Output: `12 7`. In the second call, `.limit = 7` suppresses evaluation of the default expression `requested`.

---

### Chained Dependencies in a Pagination Interface

```flurry
fn page_bounds(
    total: u32,
    .start: u32 = 0,
    .count: u32 = total - start,
) -> Tuple<u32, u32>
where requires start <= total and count <= total - start
{
    (start, start + count)
}

test {
    let (first_start, first_end) = page_bounds(100);
    let (tail_start, tail_end) = page_bounds(100, .start = 80);
    let (part_start, part_end) = page_bounds(100, .count = 5, .start = 20);
    println("{}..{}", first_start, first_end);
    println("{}..{}", tail_start, tail_end);
    println("{}..{}", part_start, part_end);
}
```

Output:
- `0..100`
- `80..100`
- `20..25`

Step-by-step evaluation:
1. `page_bounds(100)`: binds `total = 100`, computes `.start = 0`, then computes `.count = 100 - 0 = 100`.
2. `page_bounds(100, .start = 80)`: binds `total = 100` and `start = 80`, skips `.start`'s default, and computes `.count = 100 - 80 = 20`.
3. `page_bounds(100, .count = 5, .start = 20)`: evaluates explicit arguments in **source order** (`100`, then `5`, then `20`), binds `total = 100`, `count = 5`, `start = 20`, and evaluates **neither** default expression.

Note the interaction with machine arithmetic and preconditions: `requires` constrains both the logical range and unsigned arithmetic safety. If `total < start`, the compiler cannot execute the unsigned subtraction `total - start` first and check bounds afterward; any arithmetic precondition required by a default computation itself must hold before that default executes.

Forward references between defaults are rejected statically:

```flurry
-- Rejected: `first`'s default expression references a later parameter `second`.
fn invalid_dependency(.first: u32 = second, .second: u32 = 1) -> u32 {
    first
}
```

---

### Default Reading Current Call-Site State

```flurry
struct Limit {
    value: u32,
}

fn read_limit(source: *Limit, .limit: u32 = source.value.*) -> u32 {
    limit
}

test {
    var source = Limit { value: 1 };
    let first = read_limit(source.ref);
    source.value = 2;
    let second = read_limit(source.ref);
    let supplied = read_limit(source.ref, .limit = 9);
    println("{} {} {}", first, second, supplied);
}
```

Output: `1 2 9`. The first two calls each observe the valid content version of `source.value` at the moment of their respective call preparations; the third call uses `.limit = 9` directly without dereferencing `source`.

---

### Positional Collection and Direct Whole-Pack Supply

```flurry
fn volume(...shape: Tuple<u32, u32, u32>) -> u32 {
    let (width, height, depth) = shape;
    width * height * depth
}

test {
    let collected = volume(2, 3, 4);
    let supplied = volume(.shape = (2, 3, 4));
    println("{} {}", collected, supplied);
}
```

Output: `24 24`. `shape` is a single 3-element tuple parameter, not three independent parameter declarations.

Positional variadics preserve heterogeneous element types without coercion:

```flurry
fn keep_inputs(...items: T) -> T
where T
{
    items
}

test {
    let (number, enabled, label) = keep_inputs(7u32, true, "ready");
    println("{} {} {}", number, enabled, label);
}
```

Output: `7 true ready`. The three positions of `items` retain `u32`, `bool`, and `str` respectively.

Mixing positional collection and direct whole-pack supply for the same parameter is rejected:

```flurry
-- Rejected: `shape` receives both positional items and a direct complete pack.
fn invalid_volume_call() {
    volume(2, 3, 4, .shape = (5, 6, 7));
}
```

---

### Property Collection and Direct Whole-Pack Supply

```flurry
fn keep_properties(...properties: T) -> T
where T
{
    properties
}

test {
    let collected = keep_properties {
        width: 2u32,
        height: 3u32,
    };
    let supplied = keep_properties(.properties = collected);
    println("{} {}", supplied.width, supplied.height);
}
```

Output: `2 3`. Inside the extended application `{ width: 2u32, height: 3u32 }`, the property entries are collected into an anonymous struct; the second call delivers that struct directly via `.properties = collected`. The function neither requires all fields to share a type nor inspects unknown fields of `T` inside its body.

The same interface handles heterogeneous configuration records:

```flurry
test {
    let config = keep_properties {
        limit: 8u32,
        enabled: true,
        label: "worker",
    };
    println("{} {} {}", config.limit, config.enabled, config.label);
}
```

Output: `8 true worker`. Positional slots (tuples) and named property fields (anonymous records) are distinct data shapes; downstream consumers access them according to the actual collected type.

---

### Interleaved Positional Spread and Property Inputs

Inside an extended application, `...expr` continues to supply **positional** inputs. The spread tuple expression evaluates **once**, and its elements are delivered in tuple order to the positional parameter(s); property entries continue to go to the property collection parameter without reinterpreting the tuple as a property pack:

```flurry
fn collect(...items: Tuple<u32, bool>, ...properties: T) -> Tuple<Tuple<u32, bool>, T>
where T
{
    (items, properties)
}

fn inputs() -> Tuple<u32, bool> { (7u32, true) }

test {
    let ((count, ready), options) = collect {
        label: "worker",
        ...inputs(),
        enabled: true,
    };
    println("{} {} {} {}", count, ready, options.label, options.enabled);
}
```

Execution order strictly follows source text:
1. Evaluate `"worker"` (for `label`).
2. Call `inputs()` once and unpack `(7u32, true)` into positional collection slots.
3. Evaluate `true` (for `enabled`).

Important boundary conditions:
- Even when a spread expression produces an empty tuple `()`, the producer expression **must still execute** for its effects and checks.
- If any producer expression exits early (e.g., via error propagation `!` or `return`), no subsequent argument, default expression, or callee body executes, and already-acquired temporary resources are cleaned up in reverse order.
- Both collection and spreading obey the actual move and `Copy` capabilities of each element.

---

### Rejecting Duplicate or Nonexistent Named Inputs

Continuing `select_limit` from earlier, both of the following calls are rejected:

```flurry
-- Rejected: `.limit` supplied twice.
fn repeated_limit() -> u32 {
    select_limit(12, .limit = 3, .limit = 7)
}

-- Rejected: `.limti` does not match any parameter name.
fn misspelled_limit() -> u32 {
    select_limit(12, .limti = 3)
}
```

Flurry never applies "last argument wins" for duplicate named arguments and never silently ignores unrecognized names.

---

### Constructing Default Values with Computed Fields and Factories

#### Direct Struct / Enum Construction

A default value may be produced by a struct or enum constructor whose field expressions invoke functions proved finite and stable:

```flurry
struct Config { enabled: bool }

fn default_enabled(disabled: bool) -> bool { not disabled }

fn select_config(
    disabled: bool,
    .config: Config = (Config { enabled: default_enabled(disabled) }),
) -> bool {
    config.enabled
}

test {
    println("{}", select_config(false));
    println("{}", select_config(false, .config = Config { enabled: false }));
}
```

Output: `true`, then `false`.
- The first call evaluates `default_enabled(disabled)` once and constructs `Config`.
- The second call supplies `config` explicitly and skips `default_enabled`.
- Fields evaluate strictly in source order; the constructed `Config` is delivered and cleaned up by normal parameter rules without requiring `Config` to implement `Copy`.

#### Finite, Stable Factory Functions

The same construction can be encapsulated in a finite, stable factory function:

```flurry
fn make_config(disabled: bool) -> Config {
    Config { enabled: default_enabled(disabled) }
}

fn select_factory(
    disabled: bool,
    .config: Config = make_config(disabled),
) -> bool {
    config.enabled
}
```

Delivering a freshly constructed owned result from a factory is **not** equivalent to destroying it during default computation. The current checker supports delivering such owned results across call chains, branches, and explicit `return` statements, and inspects the actual bodies of known function values and closures (using concrete type arguments for generic instantiations).

However, actions inside a default computation that may trigger **cleanup**—binding an owned value to a local variable, discarding an owned value, projecting a field out of a temporary parent aggregate, or failing a nontrivial postcondition on an owned return value—require **cleanup evidence** in addition to value stability. Behavioral analysis never fabricates `Copy` for an owned type to sidestep cleanup checking.

#### Private Owned Locals and Cleanup Protocols in Full Factory Functions

When the cleanup protocol (`Drop`) is bound, full factory functions obtain the required cleanup evidence from move-and-cleanup analysis: private owned local values may be bound, delivered, dropped, projected, and replaced, provided **every** `Drop` selected along every reachable cleanup path passes finite, stable behavioral verification:

```flurry
fn make_local_config(disabled: bool) -> Config {
    let config = Config { enabled: default_enabled(disabled) };
    config
}
```

Here `config` is delivered by move; attempting to reuse `config` after moving it is rejected as usual. A factory may also pass these private owned resources to finite, stable helpers or known callbacks:

```flurry
fn take_enabled(config: Config) -> bool { config.enabled }

fn default_flag(disabled: bool) -> bool {
    let config = make_local_config(disabled);
    take_enabled(config)
}
```

Boundary rules for factory-local resource handling:

| Case | Status & Requirement |
|---|---|
| Move tracking for private owned locals | Checked by standard move analysis; use-after-move rejected. |
| Callees (ordinary fns, generic instances, known fn pointers, closures, higher-order callbacks) | Require concrete body + cleanup evidence; function signature alone never proves stability. |
| Closures invoked inside the factory | Any cleanup performed by those closures is included in the resource report. |
| `Drop` writing external state, non-terminating, or lacking resolution evidence | Fails default behavioral verification. |
| Directly consuming a caller's existing owned `Config` inside a default expression | **Rejected** — only private responsibilities acquired inside the factory are eligible. |
| Scope of relaxation | Applies only to complete function bodies with full parameter and resource reports; does not open arbitrary local resource manipulation directly inside call-site default expressions. |

```flurry
-- Rejected: default expression consumes the caller's existing owned `Config`.
fn invalid_consume_caller_owned(
    existing: Config,
    .enabled: bool = take_enabled(existing),
) -> bool {
    enabled
}
```

#### Moving Private Owned Values into Closure Environments Inside Factories

A factory may move a private owned value into a closure environment:

```flurry
fn default_through_closure(disabled: bool) -> bool {
    let config = make_local_config(disabled);
    let read_enabled = || config.enabled;
    read_enabled()
}
```

Capture, invocation, and environment destruction are verified separately:
1. **Capture**: After `config` is moved into `read_enabled`, `config` cannot be used directly.
2. **Invocation**: Calling `read_enabled()` checks the closure's actual body.
3. **Destruction**: Exiting the scope verifies cleanup of all remaining responsibilities in the closure environment.
4. **Uninvoked closures**: An uninvoked closure does not run its body, but its captured resources still drop when the closure leaves scope—so a side-effecting `Drop` can never be hidden by constructing a closure and never calling it.
5. **Provenance & scope**: Code fields inside captured objects retain concrete provenance; environments returned by helper factories obey the same verification. None of this grants `Copy` to closures or permits call-site default expressions to capture external owned values directly.

#### Factories with Postconditions on Owned Results

A factory may declare a postcondition (`ensures`) over its owned return value:

```flurry
fn checked_config() -> result: Config
where ensures result.enabled
{
    Config { enabled: true }
}

fn select_checked(.config: Config = checked_config()) -> bool {
    config.enabled
}
```

With the cleanup protocol bound, finiteness and behavior analysis incorporates the failure path **"destroy the undelivered result if the postcondition fails"** into the complete resource report and verifies the actual selected `Drop`:
- The postcondition expression itself must be finite, stable, and compliant with program contract rules.
- Postcondition failure is a contract failure—never a fallback trigger to some alternative default.
- On failure, the undelivered result and corresponding caller resources are cleaned up, and the callee receiving the default parameter is **not** entered.
- This exact order applies to named and unnamed results, as well as ordinary returns and expanded returns.
- If protocol evidence is missing, or if destroying the result writes external state or fails to terminate, the check rejects the default.

#### Partial-Construction Cleanup Boundary

Current finite behavioral analysis directly supports scalar field computations that carry no cleanup responsibility. If a constructor first acquires an **owned** field and then evaluates a subsequent field expression that might **fail**, failure would require running `Drop` on the partially constructed aggregate—which must be proved separately. Stability alone does not supply that cleanup evidence, nor can field expressions conceal unknown callbacks, unproved recursion, or external writes.

#### Summary of Owned-Resource Rules in Default Computations

| Pattern in Runtime Default / Factory | Permitted? | Required Evidence |
|---|---|---|
| Direct constructor with finite, stable scalar fields (`Config { enabled: default_enabled(disabled) }`) | Yes | P3 stability + finiteness of field expressions; `Config` need not be `Copy` |
| Factory returning a freshly constructed owned aggregate (`make_config(disabled)`) | Yes | Full call-graph P3 + finiteness across branches and explicit `return` |
| Factory binding, projecting, passing, replacing, or dropping private owned locals | Yes (with bound cleanup protocol) | Move/cleanup analysis + finite, stable verification of every selected `Drop` |
| Factory moving private owned value into a closure environment | Yes (with bound cleanup protocol) | Separate verification of capture, invocation body, and env `Drop` (even if uninvoked) |
| Factory with `ensures` over owned result (`checked_config()`) | Yes (with bound cleanup protocol) | Finite, stable postcondition + verified `Drop` for failure-path result cleanup |
| Consuming caller's existing owned parameter directly inside default expression | **No** | Rejected: only private factory-acquired responsibilities may be consumed |
| Constructor acquiring an owned field followed by a fallible field expression | Requires separate proof | Partial-construction `Drop` must be proved finite and stable independently |
| Side-effecting or non-terminating `Drop` on any reachable cleanup path | **No** | Rejected even if the closure or branch appears unused dynamically |

---

### Observable Output Cannot Hide Inside Default Computations

```flurry
fn announce_limit() -> u32 {
    println("selecting limit");
    8
}

-- Rejected: default computation performs observable output.
fn invalid_default(.limit: u32 = announce_limit()) -> u32 {
    limit
}
```

The exact same side-effecting helper is completely legal when evaluated as an **explicit** caller argument:

```flurry
fn configured(.limit: u32 = 8) -> u32 {
    limit
}

test {
    println("{}", configured(.limit = announce_limit()));
}
```

Here `announce_limit()` executes as part of explicit call-site argument evaluation rather than masquerading as a pure default computation. Rejected declarations and valid programs are checked independently; a file containing an invalid declaration is not treated as an executable program.

---

## Comparison with Other Languages

- **C++ default arguments**: C++ supports default arguments, but a default argument expression cannot directly evaluate another parameter of the same function. Flurry allows left-to-right dependencies on earlier parameters while constraining runtime default computations to P3 stable observation and finite completion. See [C++ default arguments](https://eel.is/c++draft/dcl.fct.default).
- **C variadics**: C's `...` ellipsis parameters are read through untyped varargs access macros (`va_arg`) and do not preserve per-item static types as a structured tuple value. See [C11 §7.16](https://www.open-std.org/jtc1/sc22/wg14/www/docs/n1570.pdf).
- **Rust and Zig**: Rust and Zig programs commonly organize optional configuration and heterogeneous arguments through explicit structs or tuples. Flurry builds named direct supply (`.name = expr`), positional collection, property collection, and `implicit` parameter override into a single uniform parameter-elaboration model. See [Zig functions](https://ziglang.org/documentation/master/#Functions).

---

## Runtime Implementation Design Guide

### Mutually Exclusive Supply Paths

Direct supply and default supply are strictly mutually exclusive. The call preparation plan must select each slot's supply path **before runtime**: a parameter with a default value must never be compiled as "always compute the default first, then overwrite it with the explicit argument." Doing so would both waste work and violate the rule that overridden defaults do not run.

### Per-Item Resource Ownership During Collection

During positional or property collection, staging temporaries acquire ownership responsibility incrementally as each item succeeds:

1. If item `k` fails (e.g., error propagation, contract check failure, or early exit), the failure path cleans up **only** items `0..k-1` that have already been constructed.
2. Once all items succeed and the complete pack is delivered to the parameter, the parameter's resource contract assumes ownership of the whole pack.
3. No temporary staging slot and final pack field may simultaneously hold finalization (`Drop`) responsibility for the same value.

#### Failure-Path Cleanup Trace

Consider an extended call combining properties, a spread tuple, and a dependent optional default:

```text
call { prop_a: expr_1, ...expr_2, prop_b: expr_3 }   -- with omitted .opt = default_expr(prop_pack)
```

| Execution Step | Action | Live Staging Responsibilities if Step Fails |
|---|---|---|
| Step 1 | Evaluate `expr_1` into staging slot `S_prop_a` | None (failure unwinds inside `expr_1`) |
| Step 2 | Evaluate `expr_2`, unpack elements into `S_pos_0..S_pos_n` | Drop `S_prop_a` |
| Step 3 | Evaluate `expr_3` into staging slot `S_prop_b` | Drop `S_pos_n..S_pos_0`, then `S_prop_a` |
| Step 4 | Move staging slots into positional pack `P_pos` and property pack `P_prop` | Ownership transfers atomically from staging slots to packs (no duplicate `Drop`) |
| Step 5 | Evaluate omitted `.opt = default_expr(...)` | Drop `P_prop`, `P_pos` (and any already-materialized prior defaults) |
| Step 6 | Check callee `requires` preconditions | Drop `.opt`, `P_prop`, `P_pos` (callee body never entered) |
| Step 7 | Enter callee body | Callee parameter contracts assume ownership |

### Sequential Materialization of Defaults

Omitted default expressions execute sequentially according to declaration dependency order, binding each earlier result before computing dependent later defaults. Even when the backend keeps values in registers or constructs results directly in destination memory (in-place / RVO), evaluation order and liveness boundaries must be preserved identically.

### Source Evaluation Order vs. Target Pack Layout

For collected packs, the runtime separates **expression evaluation order** from **memory layout**:

- **Evaluation order** always follows the call-site source order.
- **Field offsets** follow the target tuple or record layout (including any alignment-driven field reordering).
- Reordering fields for alignment never authorizes reordering observable outputs, memory writes, or failure points of the argument expressions.
- Staging slots must record precisely which responsibilities have been transferred into the final pack.

### Name-Directed Type Context for Property Collection

Property inputs derive their expected type context **by field name**, never by their syntactic position in the extended application. In the following compile-time example, `right` evaluates before `left`, yet the record delivered to `inspect` adopts `Config`'s declared field layout:

```flurry
comptime fn schema(...fields: T) -> T where T { fields }

const MODEL = schema { left: true, right: false };
typealias Config = MODEL'type;

comptime fn inspect(...fields: Config) -> bool {
    fields.left and not fields.right
}

const answer = inspect { right: false, left: true };
```

Boundary of this rule:
- Name-directed contextual typing applies during **property collection** (`{ right: false, left: true }`).
- It does **not** bypass normal type-equality checks when directly supplying an already-constructed record value via `.fields = existing_record`.
- Generic pack-constructing calls can still inherit an expected type from their surrounding context and adopt that layout during construction.

```flurry
const REVERSED = schema { right: false, left: true };

-- Valid: property collection matches field names against `Config` and adopts `Config`'s layout.
const ok_collected = inspect { right: false, left: true };

-- Rejected if `REVERSED'type` is distinct from `Config`: direct named supply checks normal type equality.
const bad_direct = inspect(.fields = REVERSED);
```

---

## Compiler Implementation Guide

### Parameter Supply Table and State Machine

For every call site, construct a **"Parameter -> Supply Source"** mapping in which every parameter slot has **at most one** final supply source: an explicit value, a collection plan, an implicit elaboration protocol, or a default expression.

Represent each parameter slot using a six-state finite automaton:

| State | Meaning | Legal Transitions |
|---|---|---|
| `Unsupplied` | No source assigned yet | `-> DirectlySupplied`, `-> Collecting`, `-> PendingDefault`, `-> PendingImplicit` |
| `DirectlySupplied` | Bound by an explicit positional argument or `.name = expr` | `-> Completed` (after type/stage/contract checks) |
| `Collecting` | Accumulating positional items or property entries into a pack | `-> Completed` (once all items collected & protocol finalized); **mutually exclusive** with `DirectlySupplied` |
| `PendingDefault` | Omitted optional parameter awaiting default materialization | `-> Completed` **only after** all referenced prior parameters reach `Completed` |
| `PendingImplicit` | Omitted implicit parameter awaiting elaboration | `-> Completed` (after implicit protocol supplies & checks value) |
| `Completed` | Final validated value or symbolic binding ready for callee entry | Terminal state |

The static compilation phase selects every slot's supply source and validates transitions; the runtime phase executes only the computations belonging to the selected sources.

### Seven-Step Resolution Pipeline

1. **Index the signature**: Read the callee signature, build name and positional indices, and classify each parameter's category and stage (`anchored`, `optional`, `variadic`, `extended variadic`, `implicit`, `comptime`).
2. **Bind explicit inputs**: Map positional arguments and `.name = expr` overrides; register direct whole-pack supplies and lock out the collection path for those slots.
3. **Reject structural conflicts**: Diagnose duplicate named supplies, unknown parameter names, hybrid direct+collected supply on the same variadic slot, and unattributable leftover arguments.
4. **Check defaults in definition scope**: Resolve and type-check default expressions in the callee's definition scope, recording the directed acyclic graph of prior-parameter dependencies (rejecting self-references and forward references).
5. **Verify runtime default behavior**: Run full call-graph P3 stability checking, finiteness checking, implicit adaptation checking, and resource/cleanup (`Drop`) verification on every runtime default expression.
6. **Handle compile-time & clause defaults**: Execute or preserve `comptime` inputs according to existing staging rules, and apply the normalization/defer policy to `where`-clause defaults.
7. **Emit the call preparation plan**: Produce the [Call Preparation Plan](calls-and-returns.md) preserving **both** explicit source evaluation order and omitted-default dependency order.

### Complexity and Diagnostic Quality

- **Complexity**: In the absence of custom elaboration protocols, mapping `n` call-site inputs to `m` declared parameters runs in `O(n + m)` time; custom protocol execution and behavioral/verification proof costs are accounted separately.
- **Diagnostics**: Error reports must pinpoint either:
  - Both conflicting supply sources (e.g., the positional argument and the `.name = expr` argument targeting the same variadic parameter, or both duplicate `.name = expr` occurrences); or
  - The exact operation inside a default expression (or inside a transitive callee / `Drop` implementation) that violates P3 stability, finiteness, stage availability, or resource cleanup requirements.

#### Diagnostic and Rejection Taxonomy

| Violation Class | Detection Phase | Required Diagnostic Anchor |
|---|---|---|
| Named argument targeting an anchored parameter | Step 2 (Explicit binding) | The `.name = expr` argument and the anchored parameter declaration |
| Duplicate `.name = expr` for the same parameter | Step 3 (Conflict check) | Both conflicting named argument spans |
| Unknown `.name = expr` | Step 3 (Conflict check) | The unknown named argument span and callee signature |
| Hybrid direct + collected supply on one variadic slot | Step 3 (Conflict check) | Both the direct `.name = expr` pack and the conflicting positional/property input |
| Forward or self-dependency in a default expression | Step 4 (Default scope check) | The referenced parameter identifier inside the default and the later declaration |
| Runtime value driving an `inline` selector or guarded `const` in a default | Step 4 / Step 6 (Stage check) | The non-staged binding inside the selector/pattern/guard |
| External write, I/O, or unknown callback inside a runtime default | Step 5 (P3 analysis) | The concrete violating operation or transitive callee / `Drop` call chain |
| Unproved loop back-edge or recursion inside a runtime default | Step 5 (Finiteness check) | The loop back-edge (`continue` / fallthrough) or recursive call site |
| Unsatisfied callee precondition relied upon inside a default | Step 5 (Contract ordering) | The unguarded operation in the default (noting defaults run prior to callee `requires`) |
| Consuming caller's owned parameter inside a default expression | Step 5 (Resource check) | The move/drop site consuming the non-private parameter |
