# 28. Zero-Overhead Effects: Direct Passing and `inline effect`

**Languages:** English · [简体中文](../i18n/zh-CN/tutorial/28-zero-overhead-effects-direct-passing-and-inline.md)

Ordinary direct effects decouple callers from callees, yet two systems workloads demand tighter execution guarantees: passing read-only ambient context down deep call graphs without invoking a handler on every read, and eliminating effect dispatch altogether inside tight inner loops such as iterators.

Flurry addresses both with two distinct mechanisms: `^attrs.effects.direct_passing` evaluates a nullary provider once at installation time and passes the resulting value implicitly along the call chain, while `inline effect` enables joint inlining of producers, adapters, and handler arms into plain local control flow.

## Install-Time Ambient Context: `^attrs.effects.direct_passing`

Attaching `^attrs.effects.direct_passing` to a **zero-argument** effect turns it into an install-time value slot rather than a per-request callback. This is a semantic contract, not merely an optimization hint:

1. **Single evaluation at installation**: The provider arm executes **once** in the outer environment before the handled body begins.
2. **Cached reads**: Every `op()#` inside the body reads that installed value directly without re-running the provider arm.
3. **Eager observability**: Because installation runs before the body starts, a provider arm with observable work (or an error via `!`) still runs even if the body never performs `op()#`. If the provider exits early on error, the body never starts.

```flurry
use std.prelude.*;

^attrs.effects.direct_passing
effect max_retries() -> u32;

fn retry_budget() -> #[max_retries] u32 {
    let first = max_retries()#;
    let second = max_retries()#;
    first + second
}

test direct_passing_runs_once {
    var installs = 0u32;
    let slot = installs.ref;
    let total = retry_budget()# {
        max_retries() => {
            slot.* += 1u32;
            4u32
        },
    }
    -- Provider ran once at install time even though retry_budget read it twice.
    assumes total == 8u32 and installs == 1u32;
}
```

When placed on variants of an `effect enum`, `^attrs.effects.direct_passing` gives you fine-grained projection and single-field scoped overrides without copying or rebuilding a monolithic configuration struct:

```flurry
effect enum RenderCfg {
    ^attrs.effects.direct_passing
    width() -> u32,
    ^attrs.effects.direct_passing
    height() -> u32,
}

fn twice_width() -> #RenderCfg.width u32 {
    RenderCfg.width()# * 2u32
}

fn viewport_area() -> #RenderCfg u32 {
    RenderCfg.width()# * RenderCfg.height()#
}

test partial_projection_and_override {
    let doubled = twice_width()# {
        RenderCfg.width() => 6u32,
    }

    let combined = (do {
        let base = viewport_area();
        let wide = viewport_area()# {
            RenderCfg.width() => RenderCfg.width()# * 2u32,
        }
        base + wide
    })# {
        RenderCfg.width() => 5u32,
        RenderCfg.height() => 4u32,
    }

    -- doubled = 12; combined = (5 * 4) + (10 * 4) = 60.
    assumes doubled == 12u32 and combined == 60u32;
}
```

Because `twice_width` declares only `#RenderCfg.width`, callers supply only `width`. Inside the nested override, `RenderCfg.width()` reads the outer `5u32` once at install time to install `10u32`, while `RenderCfg.height()` continues reading the outer `4u32`.

Direct passing never weakens ownership rules: `Copy` values and tracked pointers (`*Config` with reachability) can be read repeatedly, whereas move-only (`Once`) values cannot be moved out twice. The following invalid shapes are statically rejected:

```flurry
-- Compile-time error 1: direct_passing effects must take zero parameters.
^attrs.effects.direct_passing
effect bad_param(key: u32) -> u32;

-- Compile-time error 2: direct_passing cannot capture a continuation.
^attrs.effects.direct_passing
effect bad_capture(catch k: builtin.Continuation) -> u32;

-- Compile-time error 3: direct_passing is synchronous install-time, incompatible with async.
^attrs.effects.direct_passing
async effect bad_async() -> u32;
```

Reading a `direct_passing` slot cannot suspend or abort, so performing `op()#` while holding unconsumed `Linear` values is also permitted.

## Dependency Injection and Structured Logging Without Globals

Choosing among Flurry's three ambient-passing tools comes down to evaluation timing and whether requests carry arguments:

| Mechanism | Evaluated When | Takes Request Args? | Scoped Dynamic Override |
|---|---|---|---|
| `^attrs.effects.direct_passing` | Once at handler install time | No (strictly nullary) | Yes (`expr# { op() => ... }`) |
| Ordinary `effect op(...) -> Y;` | On every `op(...)#` request | Yes (plus optional `catch`) | Yes (`expr# { op(...) => ... }`) |
| `implicit` function parameter | Per parameter protocol at call site | N/A (ordinary parameter) | Lexical parameter binding |

In production services, `direct_passing` and ordinary effects pair cleanly: a `direct_passing` effect supplies read-only request metadata (`TraceCtx`), while a direct `Log` effect receives per-event messages that inner scopes can filter, enrich, or silence without touching global state:

```flurry
struct TraceCtx {
    request_id: u64,
    min_level: u8,
}

^attrs.effects.direct_passing
effect trace_ctx() -> *TraceCtx;

effect enum Log {
    emit(request_id: u64, level: u8, tag: str),
}

fn write_log(level: u8, tag: str) -> #[trace_ctx, Log] void {
    let ctx = trace_ctx()#;
    if level >= ctx.min_level.* {
        Log.emit(ctx.request_id.*, level, tag)#;
    }
}

fn handle_request() -> #[trace_ctx, Log] void {
    write_log(0u8, "debug_skip");
    write_log(2u8, "request_ok");
}

test structured_logging_without_globals {
    let ctx = TraceCtx { request_id: 42u64, min_level: 1u8 }
    var recorded = 0u32;
    let count = recorded.ref;

    (handle_request()# {
        trace_ctx() => ctx.ref,
    })# {
        Log.emit(req_id, _level, _tag) => {
            if req_id == 42u64 {
                count.* += 1u32;
            }
        },
    }

    assumes recorded == 1u32;
}
```

`trace_ctx()` passes `ctx.ref` implicitly with zero per-call handler overhead, and `Log.emit` routes directly to the caller's sink—which can be swapped for a counter, ring buffer, or test recorder in one handler block.

## Handler Fusion with `inline effect`

Adding `inline` to a standalone effect (`inline effect ...`) or an individual `effect enum` variant signals **handler fusion** intent: when `inline fn` or `quote fn` producers are handled by a closed direct handler, the compiler can jointly inline the producer and rewrite each request into a hygienically renamed local pattern match at the request site, eliminating dynamic handler dispatch completely.

```flurry
inline effect visit(value: u32) -> bool;

inline fn emit_range(limit: u32) -> #visit u32 {
    var i = 0u32;
    while i < limit {
        let keep_going = visit(i)#;
        if not keep_going {
            return i;
        }
        i += 1u32;
    }
    limit
}

test fused_inline_effect {
    var sum = 0u32;
    let acc = sum.ref;
    let stopped_at = emit_range(10u32)# {
        visit(n) => {
            if n == 4u32 {
                resume false;
            }
            acc.* += n;
            true
        },
    }
    -- Adds 0 + 1 + 2 + 3 = 6 and stops at n == 4.
    assumes stopped_at == 4u32 and sum == 6u32;
}
```

Two strict invariants govern `inline effect`:

- **Fallback equivalence**: If fusion cannot complete (for example across recursion, an unexpanded non-`inline` callee, or a capturing/async handler), the compiler rolls back any speculative fusion and preserves the exact same semantics through the standard evidence path.
- **Exact evaluation and cleanup preservation**: Request arguments evaluate once, non-`Copy` payloads are never promoted to `Copy`, and early `return`/`break` exits from handler arms still run `Drop` in deterministic reverse lexical order.

## Case Study: Flurry's Inline-Effect `Iterator` Protocol

Flurry's standard iteration protocol in [`library/builtin/protocols/iterator.fl`](../library/builtin/protocols/iterator.fl) is built directly on `inline effect`. Rather than forcing every adapter chain through an external pull state machine, push iteration declares a single generic inline effect:

```flurry
-- From library/builtin/protocols/iterator.fl
pub inline effect emit_item(value: T) where T;

pub trait Iterator {
    assoc Item: Type;

    inline fn iterate(self) -> #emit_item<Item> void;

    inline fn foreach(self, f: %c fn(Item))
    where
        c: Type.vars.Closure,
        requires repeatable(f),
    {
        self.iterate()# {
            emit_item(value) => f(value),
        }
    }
}
```

Every push adapter—`map`, `filter`, `filter_map`, `map_while`, `flatten`, `chain`, `take`, `enumerate`, and consumers like `fold`, `nth`, and `last`—simply wraps an inner `iterate()` call in an inline `emit_item` handler and re-emits transformed items (or executes an early `return` to stop production immediately, retiring skipped items and remaining source state via `Drop`).

```flurry
test inline_iterator_pipeline {
    let first: ?u32 = 10u32;
    let second: ?u32 = 25u32;
    let third: ?u32 = 40u32;

    var total = 0u32;
    let acc = total.ref;
    first.into_iter()
        .chain(second.into_iter())
        .chain(third.into_iter())
        .map(|x| x * 2u32)
        .foreach(|v| do {
            acc.* += v;
        });

    assumes total == 150u32;
}
```

When compiled, the entire `chain` -> `map` -> `foreach` pipeline jointly expands into nested local loops and branches with zero residual `emit_item` handler nodes. For lockstep operations that must advance two independent streams one element at a time (such as `zip` or `peekable`), `builtin` pairs push `Iterator` with pull-based `StepIterator`.

## Key Takeaways

- Use `^attrs.effects.direct_passing` for nullary ambient context: the provider runs **once** at installation time, values pass implicitly down the call graph, and `effect enum` variants support single-field projection and scoped overrides.
- Combine `direct_passing` context slots with ordinary direct effects for clean dependency injection and structured logging without global state.
- Use `inline effect` when producer and handler sit on a hot path: the compiler fuses closed direct installations into local control flow while preserving exact evaluation counts, `Drop` order, and seamless fallback when fusion does not apply.
- Flurry's own `Iterator` protocol (`emit_item`) proves this pattern at standard-library scale, fusing multi-stage adapter pipelines without per-item dynamic dispatch.

---

**Navigation:** [← 27. Algebraic Effects and Handlers](27-algebraic-effects-and-handlers.md) · [Tutorial Index](README.md) · [29. Delimited Continuations and Structured Async →](29-delimited-continuations-and-structured-async.md)

**Further Reading:** [Install-Time Evaluation and Direct Passing](../docs/algebraic-effect-and-delimited-continuation/direct-passing.md) · [Operation Declarations and `inline effect` Fusion](../docs/algebraic-effect-and-delimited-continuation/algebraic-effect.md) · [Builtin Iterator Implementation](../library/builtin/protocols/iterator.fl) · [Iterator Semantics Notes](../library/builtin/iterator.md)
