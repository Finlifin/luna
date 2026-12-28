# Install-Time Evaluation and Direct Passing

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/algebraic-effect-and-delimited-continuation/direct-passing.md)

## Overview

Large call graphs frequently depend on shared configuration—such as limits, dimensions, allocator handles, or formatting options—where each helper function only inspects one or two fields. Passing a monolithic configuration struct through every signature couples unrelated functions to fields they do not need and forces callers to rebuild the entire struct just to override one setting for a sub-computation.

Nullary `^attrs.effects.direct_passing` effects solve this cleanly. Each configuration item is declared as an independent zero-argument effect (standalone or inside an `effect enum`). When a handler is installed, its provider arm runs **once** to produce the value; the compiler then passes that value implicitly down the call chain to functions that actually declare that item in their effect row. Inner scopes can override a single item locally without rebuilding or mutating outer configuration.

## Syntax

```text
direct_passing_effect -> ^attrs.effects.direct_passing effect id() -> expr
effect_variant -> attribute* async? inline? id(parameter*) (-> result)?
effect_enum -> effect enum id clauses? { effect_variant* }
effect_type -> #expr expr
```

Standalone declarations end with a semicolon (`;`); entries inside an `effect enum` are separated by commas. The `^attrs.effects.direct_passing` attribute may be placed on a standalone effect declaration or on individual variants of an `effect enum`.

A direct-passing operation **must take zero parameters**—it cannot declare ordinary value parameters, optional parameters, or a `catch` continuation parameter.

## Formal Specification

### Installation-Time Evaluation Contract

The `^attrs.effects.direct_passing` attribute defines a **semantic contract**, not merely a compiler optimization hint:

1. **Single evaluation before the body starts**: When a handler for a direct-passing effect is installed, its provider arm executes **exactly once** in the outer environment surrounding the installation site. The handled body does not begin executing until installation evaluation succeeds and populates the value slot.
2. **Cached delivery on every request**: The installed handler instance holds the resulting value. Every `op()#` request within the handled body and its callees retrieves that installed value without re-executing the provider arm.
3. **Eager observability even with zero requests**: Because evaluation occurs at installation time, the provider arm still executes even if the handled body never performs `op()#`. The compiler must not eliminate an installation whose provider arm has observable behavior (such as I/O, outer effects, or fallible checks) merely because the body does not read the slot.
4. **Outer checking of the provider arm**: Any errors, outer effects, or resource dependencies used by the provider arm are checked at the installation site in its outer environment. If the provider arm exits early (for example, by propagating an error), the handled body never starts.
5. **Synchronous install-time contract**: Because a direct-passing operation has no request arguments, there is no per-request pattern dispatch. Its install-time synchronous provision contract is incompatible with `async` per-request task spawning (though the provider arm itself may perform whatever outer effects or operations are legal in the installation site's outer environment).

### Effect Rows, Implicit Passing, and Resource Ownership

- **Fine-grained operation identity**: Each direct-passing operation retains its own independent identity. In an `effect enum Settings { ... }`, `#Settings` requires the entire group, whereas `#Settings.width` requires only `width`. A function whose row mentions only `#Settings.width` receives only the `width` slot—it never requires constructing a runtime record containing unrelated fields.
- **Elaboration-driven passing**: Implicit value passing is introduced by effect elaboration rather than by turning operation names into ordinary named function parameters. Overriding a value is always performed by installing an inner handler; explicit `implicit` function parameters follow their own separate parameter-passing protocol described in [Parameters](../functions/parameters.md).
- **No implicit `Clone`**: Marking an effect `^attrs.effects.direct_passing` never grants implicit cloning or weakens ownership rules:
  - A `Copy` value (such as `u32`, `bool`, or a pointer carrying tracked reachability) may be read by multiple `op()#` requests; each pointer read preserves its reachable dependencies as specified in [Reachability](../resource-management/reachability.md).
  - A move-only (`Once`, non-`Copy`) value obeys standard consumption analysis (see [Once, Clone, and Copy](../resource-management/once-clone-copy.md)). Reading it multiple times to duplicate an owned resource is statically rejected.
- **Linear-value safety across reads**: Because a direct-passing value is already computed and installed before the body begins, performing `op()#` cannot suspend, capture a continuation, or abort the computation. Consequently, reading a `direct_passing` slot while holding unconsumed linear values is permitted (see [Linear Resources Across Effect Boundaries](effect-abi.md#linear-resources-across-effect-boundaries)).

### Direct Passing vs. Ordinary Direct Effects vs. `implicit` Parameters

Because three Flurry mechanisms can supply ambient values down a call graph, choosing the right one depends on evaluation timing, override scoping, and signature visibility:

| Feature | Evaluation timing | Can override in nested dynamic scope? | Appears in function signature as | Can take per-request arguments? |
|---|---|---|---|---|
| `^attrs.effects.direct_passing` effect | **Once at handler installation** (before body starts) | Yes, via inner `expr# { op() => ... }` | Effect row member (`#op` or `#Group.op`) | No (strictly nullary) |
| Ordinary `effect op(...) -> Y;` | **Every time** `op(...)#` is performed | Yes, via inner `expr# { op(...) => ... }` | Effect row member (`#op`) | Yes (arbitrary parameters, optional `catch`) |
| `implicit` function parameter | Evaluated at call site / bound via implicit parameter protocol | Bound lexically per parameter protocol | Explicit `implicit` parameter in parameter list | N/A (parameter, not effect operation) |

### Local Overrides and Continuation Resumption

Direct-passing handlers compose predictably with both nested overrides and delimited continuations:

| Scenario | Value observed by `op()#` | Provider arm re-executed? |
|---|---|---|
| Multiple requests in the same installation | Same installed value from that occurrence | No — evaluated once at install time |
| Inner handler installed for the same operation | Inner installation's value inside the inner scope; outer installation's value again after leaving the inner scope | Once per installation (inner install does not mutate outer slot) |
| Resumed continuation requesting an *inner* direct-passing effect (installed inside the captured segment) | The captured inner installation's preserved value | No — inner handler state is restored intact |
| Resumed continuation requesting an *outer* direct-passing effect (outside the captured segment) | The pre-evaluated value held by the outer handler at the *resumption site* | No — reads the new outer slot without re-running the original provider arm |
| Ordinary local variable bound before suspension (`let x = op()#;`) | Retains the previously read value `x` | No — rebinding outer effect entries never retroactively mutates existing local variables |

If a previously read local value carries external reachability dependencies (such as a pointer obtained from an earlier direct-passing slot), the resumption site must still satisfy the liveness and access constraints of those dependencies. See [Delimited Continuations](multi-prompt-delimited-continuation.md) for the general resumption contract.

## Common Examples

### Two Requests Execute the Provider Arm Only Once

```flurry
^attrs.effects.direct_passing
effect limit() -> u32;

fn sum_limits() -> #[limit] u32 {
    let first = limit()#;
    let second = limit()#;
    first + second
}

test direct_passing_once {
    let total = sum_limits()# {
        limit() => {
            println("install limit");
            8u32
        },
    };
    println("{}", total);
}
```

This prints a single line `install limit`, followed by `16`. Changing `limit` to an ordinary `effect limit() -> u32;` would print `install limit` twice (once per request). This observable difference demonstrates why `^attrs.effects.direct_passing` is part of the language semantics rather than a transparent optimization hint.

### Projecting a Single Item from an `effect enum`

```flurry
effect enum Settings {
    ^attrs.effects.direct_passing
    width() -> u32,
    ^attrs.effects.direct_passing
    height() -> u32,
}

fn twice_width() -> #Settings.width u32 {
    let width = Settings.width()#;
    width * 2u32
}

fn area() -> #Settings u32 {
    let width = Settings.width()#;
    let height = Settings.height()#;
    width * height
}

test partial_settings_projection {
    let doubled = twice_width()# {
        Settings.width() => 6u32,
    };
    let size = area()# {
        Settings.width() => 6u32,
        Settings.height() => 4u32,
    };
    println("{} {}", doubled, size);
}
```

This prints `12 24`. Because `twice_width` declares only `#Settings.width`, its caller supplies only `Settings.width` and never needs to construct or install `Settings.height`.

### Scoped Local Overrides Without Mutating Outer Values

Continuing with `limit` and `sum_limits` from the first example:

```flurry
fn with_override() -> #[limit] u32 {
    let before = limit()#;
    let inside = sum_limits()# {
        limit() => 3u32,
    };
    let after = limit()#;
    before + inside + after
}

test scoped_override {
    let result = with_override()# {
        limit() => 10u32,
    };
    println("{}", result);
}
```

This prints `26`: `before` is `10u32`, `inside` is `3u32 + 3u32 = 6u32`, and `after` is `10u32`. Installing the inner `limit() => 3u32` handler allocates an independent inner slot and leaves the outer slot untouched.

### Partial Group Override on an `effect enum`

One of the strongest ergonomic advantages of `^attrs.effects.direct_passing` on an `effect enum` is overriding a single field in a nested scope while automatically inheriting every other field from the outer handler:

```flurry
fn render_with_wider_viewport() -> #Settings u32 {
    let default_area = area();
    let wide_area = area()# {
        Settings.width() => Settings.width()# * 2u32,
    };
    default_area + wide_area
}

test partial_group_override {
    let total = render_with_wider_viewport()# {
        Settings.width() => 5u32,
        Settings.height() => 4u32,
    };
    println("{}", total);
}
```

This prints `60`: `default_area` computes `5 * 4 = 20`, while the inner installation overrides only `Settings.width` (reading outer `5` once at install time to install `10`) and forwards `Settings.height` to the outer `4`, giving `10 * 4 = 40`. The caller never has to re-specify `Settings.height` just to adjust `Settings.width`.

### Installation Occurs Even When the Body Makes Zero Requests

```flurry
fn ignore_limit() -> #[limit] u32 {
    42u32
}

test eager_install_zero_requests {
    let answer = ignore_limit()# {
        limit() => {
            println("installed");
            99u32
        },
    };
    println("{}", answer);
}
```

This prints `installed` followed by `42`. Even though `ignore_limit` never performs `limit()#`, the installation contract requires evaluating the provider arm before entering the body.

### Direct Passing Combined with Reachability and Pointers

A direct-passing effect may deliver a pointer (such as `*Config`) whose target remains valid for the entire duration of the handler installation. Because pointers are `Copy` while preserving their tracked reachability dependencies, multiple requests inside the body can read the pointer without cloning the underlying configuration object:

```flurry
struct Limits {
    max_items: u32,
    max_bytes: u32,
}

^attrs.effects.direct_passing
effect limits_ptr() -> *Limits;

fn within_budget(items: u32, bytes: u32) -> #[limits_ptr] bool {
    let cfg = limits_ptr()#;
    items <= cfg.max_items.* and bytes <= cfg.max_bytes.*
}

test direct_passing_pointer_config {
    let config = Limits {
        max_items: 16u32,
        max_bytes: 1024u32,
    };
    let ok = within_budget(8u32, 512u32)# {
        limits_ptr() => config.ref,
    };
    println("{}", ok);
}
```

This prints `true`. The provider arm runs once to produce `config.ref`; `within_budget` reads the pointer directly from its implicit value slot without invoking a dynamic handler callback.

### Preserving Previously Read Local Values Across Continuation Resumption

When a computation reads a direct-passing effect into a local variable *before* suspending on a capturing effect, resuming that continuation inside a different outer direct-passing handler updates *future* requests while leaving the already-bound local variable unchanged:

```flurry
^attrs.effects.direct_passing
effect tag() -> u32;

effect pause(catch k: builtin.Continuation);

fn snapshot_and_reread() -> #[tag, pause] (u32, u32) {
    let before = tag()#;
    pause()#;
    let after = tag()#;
    (before, after)
}
```

If `snapshot_and_reread()` begins under `tag() => 10u32`, suspends at `pause()#`, and is later resumed under an outer handler supplying `tag() => 20u32`, then `before` remains `10u32` (ordinary local snapshot) while `after` reads `20u32` (fresh outer direct-passing slot at the resumption site), returning `(10u32, 20u32)`. Neither installation re-executes its provider arm on resumption.

### Provider Arm Failure Prevents Body Execution

Because installation runs before the handled body begins, a provider arm that propagates an error prevents the body from ever starting:

```flurry
enum ConfigErr {
    Unavailable,
}

fn load_limit(ok: bool) -> !ConfigErr u32 {
    if ok { 8u32 } else { error ConfigErr.Unavailable }
}

fn try_sum(ok: bool) -> !ConfigErr u32 {
    sum_limits()# {
        limit() => load_limit(ok)!,
    }
}

test provider_error_skips_body {
    let outcome = try_sum(false)! {
        ConfigErr.Unavailable => 0u32,
    };
    println("{}", outcome);
}
```

This prints `0`. When `load_limit(false)!` exits early during installation, `sum_limits()` never executes a single statement, and `ConfigErr.Unavailable` propagates out of `try_sum`.

### Rejected Cases

#### 1. Direct-Passing Operation with Parameters

```flurry
-- Rejected: direct_passing operations cannot take parameters.
^attrs.effects.direct_passing
effect lookup(key: u32) -> u32;
```

Requests with different `key` values require per-request computation and cannot be replaced by a single install-time value. Use an ordinary `effect lookup(key: u32) -> u32;`, or deliver a read-only lookup table handle via a nullary direct-passing effect and query it with an ordinary function.

#### 2. Direct-Passing Operation with `catch` Continuation Parameter

```flurry
-- Rejected: direct_passing cannot capture a continuation.
^attrs.effects.direct_passing
effect bad_capture(catch k: builtin.Continuation) -> u32;
```

Direct passing evaluates eagerly at installation time and delivers a plain value on request; it never suspends or captures a continuation.

#### 3. Repeated Consumption of a Move-Only (`Once`) Installed Value

```flurry
struct Token {}

^attrs.effects.direct_passing
effect take_token() -> Token;

fn bad_duplicate_token() -> #[take_token] (Token, Token) {
    let first = take_token()#;
    -- Rejected: Token is not Copy; the installed value cannot be moved out twice.
    let second = take_token()#;
    (first, second)
}
```

Because `Token` is move-only, `^attrs.effects.direct_passing` does not duplicate it across multiple requests.

#### 4. Mixing `^attrs.effects.direct_passing` with `async`

```flurry
-- Rejected: direct_passing requires synchronous install-time evaluation,
-- incompatible with per-request async child task spawning.
^attrs.effects.direct_passing
async effect bad_async_config() -> u32;
```

Direct-passing values are evaluated synchronously before the handled body begins; use an ordinary `async effect` when each request should spawn an asynchronous child task returning a `Future`.

## Key Differences from Rust, Zig, C, and C++

- **Explicit context parameters and templates**: None of Rust, Zig, C, or C++ has an effect attribute that combines row-tracked implicit passing with install-time single evaluation and scoped overrides. In those languages, similar patterns are written using explicit context struct parameters, pointer threading, C++ template policy parameters, or closure captures.
- **Closure captures vs. effect rows**: Closure captures bind values into a specific callable object according to each language's capture rules (for example, [Rust Capture Modes](https://doc.rust-lang.org/reference/types/closure.html#capture-modes)), whereas Flurry's direct-passing effects record per-operation requirements in function types and fix exact install-time evaluation order at handler boundaries.

## Runtime Implementation Design Guide

Each direct-passing handler installation follows a three-state lifecycle: **uninitialized -> ready -> exiting**:

1. **Evaluate provider**: Run the provider arm in the installation site's outer environment.
2. **Publish slot**: Move the resulting value and its ownership responsibility into the occurrence's value slot, then mark the slot **ready**.
3. **Execute body**: Run the handled body, supplying the slot value directly (via extra parameters, registers, or evidence slots). Requests read only from ready slots.
4. **Exit cleanup**: On scope exit (normal return, error propagation, or unwinding), run cleanup only for responsibilities still held by the slot (for instance, if a move-only value was never consumed by the body).

Implementation invariants:

- **No uninitialized reads**: A request must never observe a slot before step 2 completes. If the provider arm fails or exits early, clean up any partially constructed values along its real exit path without starting the body or attempting lazy fallback computation.
- **Deterministic multi-item install order**: When a handler installs multiple direct-passing operations together, evaluation order and inter-item dependencies follow the installation's deterministic source/protocol order—never hash-map iteration order.
- **Fast parameter passing vs. resumable boundaries**: Along non-suspending call paths, direct-passing values can be lowered directly into scalar function arguments or registers. Across resumable continuation boundaries, the backend must distinguish ordinary local snapshots (which stay frozen across resumption) from outer direct-passing supply slots (which refresh from the resumption site without overwriting existing locals).

### Install-Time Slot Lifecycle

```mermaid
stateDiagram-v2
    [*] --> Uninitialized: Enter handler installation
    Uninitialized --> Ready: Provider arm succeeds & populates slot
    Uninitialized --> Aborted: Provider arm fails / exits early (body never starts)
    Ready --> Ready: Body performs op()# (reads / moves per resource contract)
    Ready --> Exiting: Body exits normally or unwinds
    Exiting --> [*]: Drop remaining unconsumed slot ownership
    Aborted --> [*]
```

## Compiler Implementation Guide

1. **Validate attribute constraints**: Inspect `^attrs.effects.direct_passing` on declarations and variants; reject any operation that declares value parameters, `catch` parameters, or `async` handler semantics.
2. **Preserve full identity**: Retain each operation's full instantiated identity, result type `Y`, and occurrence layer in the effect row.
3. **Elaborate installation sites**: Insert provider-arm evaluation before entering the handled body and check the arm's outer effects, errors, and resource dependencies in the outer environment.
4. **Compute implicit value interfaces**: Determine the exact minimal set of direct-passing values required by each function (including open-row instantiations) and thread them along call sites without synthesizing unused group fields.
5. **Lower requests to value reads**: Lower `op()#` to a legal read/move from the occurrence's installed value rather than a dynamic call to the provider arm.
6. **Run ordinary resource analysis**: Enforce `Copy`, single-consumption `Once`, reachability, and exit-cleanup rules on the installed slot and every read site.
7. **Refresh outer supplies at resumption**: At continuation resumption boundaries, rebind outer direct-passing slots from the resumption site while keeping inner installations and previously bound local variables unchanged.

Verification suites should explicitly cover: zero-request installations with side effects, single provider execution across multiple requests, nested local overrides, single-variant group projection, rejection of repeated reads of non-`Copy` values, and preservation of previously bound local variables across continuation resumption.
