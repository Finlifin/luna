# 27. Algebraic Effects and Handlers

**Languages:** English · [简体中文](../i18n/zh-CN/tutorial/27-algebraic-effects-and-handlers.md)

Everyday systems code constantly faces the same coupling problem: a core routine needs an external capability—reading a clock, emitting structured telemetry, loading configuration, or querying storage—yet hardcoding a global singleton makes testing brittle, while threading extra callbacks through every intermediate signature clutters the entire call graph.

Flurry's algebraic effect system separates **what** a computation requests from **how** the surrounding caller satisfies it. A function declares its required operations in its return type's effect row (`#[op1, op2] T` or `#Group T`), performs requests with postfix `#`, and leaves the concrete behavior to an enclosing handler (`expr# { ... }` or `expr.use(handler)`). This chapter covers effect declarations, direct handlers, forwarding, reusable handler objects, and the exact boundary between effects and errors.

## Declaring and Performing Effects

An effect operation is declared without a body and ends with a semicolon. Omitting the return type defaults to `void`. Related operations are grouped into an `effect enum`, where each variant keeps its own independent parameter list and return type:

```flurry
effect next_id() -> u32;

effect enum Telemetry {
    log(level: u8, message: str),
    sample_rate() -> u32,
}

fn record_event(name: str) -> #[next_id, Telemetry] u32 {
    let id = next_id()#;
    let rate = Telemetry.sample_rate()#;
    if id % rate == 0u32 {
        Telemetry.log(1u8, name)#;
    }
    id
}
```

Performing an effect uses postfix `#` on the operation call (`next_id()#`, `Telemetry.log(1u8, name)#`). Three row rules govern how effect types compose:

- **Full instantiated identity**: Generic effects use standard `where` clauses (for example, `effect emit(value: T) where T;`). Two instantiations such as `emit<u32>` and `emit<bool>` are distinct effect tags in the row, never conflated by name alone.
- **Idempotent multiplicity**: Calling `next_id()#` zero times, once, or ten times inside a function still contributes a single `next_id` requirement to the row.
- **Fine-grained group projection**: `#Telemetry` permits all variants of `Telemetry`, while `#Telemetry.log` permits only `Telemetry.log`. A caller handling only `#Telemetry.log` never has to supply `Telemetry.sample_rate`.

## Direct Handlers, `resume`, and Outer Environments

The simplest handler form is a **direct handler** installed with postfix `expr# { ... }`. When an arm returns a value of the operation's result type `Y`, execution continues immediately at the request site inside the same installed handler:

```flurry
use std.prelude.*;

effect scale(value: u32) -> u32;

fn sum_scaled() -> #[scale] u32 {
    let a = scale(0u32)#;
    let b = scale(4u32)#;
    a + b
}

test direct_handler_and_resume {
    var calls = 0u32;
    let counter = calls.ref;
    let total = sum_scaled()# {
        scale(value) => {
            counter.* += 1u32;
            if value == 0u32 {
                resume 1u32;
            }
            value * 2u32
        },
    }
    assumes total == 9u32 and calls == 2u32;
}
```

Key behaviors illustrated here:

1. **Persistent installation**: Answering `scale(0u32)#` does not uninstall the handler; `scale(4u32)#` enters the exact same handler and increments `calls` to `2u32`.
2. **Early arm exit with `resume`**: `resume 1u32;` (or `resume;` for `void` operations) delivers `1u32` back to the request site and exits only the current arm invocation, leaving the handler active for subsequent requests.
3. **Borrowing caller state**: Direct handler arms may mutate caller locals through `.ref` pointers (`counter.* += 1u32;`). Rebinding the captured pointer variable itself while the handler is active is rejected, though rebinding before installation or after completion is allowed.
4. **Lexical `return`, `break`, and `continue`**: Control transfers inside a handler arm target the enclosing function or enclosing loop around the handler installation site, running `Drop` cleanup on the abandoned callee before exiting.

Every handler arm runs in the **outer** effect environment surrounding the installation site. If an inner handler for `scale` performs `scale(...)#` inside its arm, that request routes to the next enclosing `scale` handler—never recursively back into itself:

```flurry
fn with_offset() -> #[scale] u32 {
    sum_scaled()# {
        scale(value) => {
            let base = scale(value)#;
            base + 1u32
        },
    }
}

test layered_forwarding {
    let result = with_offset()# {
        scale(value) => value * 2u32,
    }
    -- First request: (0 * 2) + 1 = 1; second request: (4 * 2) + 1 = 9.
    assumes result == 10u32;
}
```

Because the inner arm invokes `scale(value)#` in its outer environment, `with_offset` still declares `#[scale] u32` in its return type. The type system tracks exact occurrence order across nested layers so shadowing and forwarding stay deterministic.

## Partial Handling, Guards, and Forwarding

A handler arm may use patterns and `if` guards to intercept only a subset of requests. When no arm matches—or a guard evaluates to `false`—the request forwards intact to the next enclosing handler without uninstalling the inner handler:

```flurry
effect adjust(value: u32) -> u32;

fn three_requests() -> #[adjust] u32 {
    let a = adjust(2u32)#;
    let b = adjust(9u32)#;
    let c = adjust(4u32)#;
    a + b + c
}

fn boost_small() -> #[adjust] u32 {
    three_requests()# {
        adjust(v) if v < 5u32 => v * 10u32,
    }
}

test guarded_partial_handler {
    let total = boost_small()# {
        adjust(v) => v + 1u32,
    }
    -- 20 (inner) + 10 (forwarded to outer) + 40 (still inner) = 70.
    assumes total == 70u32;
}
```

Partial handling is valid **only** when an outer handler exists for uncovered cases. Leaving requests uncovered without an outer supply is a compile-time error:

```flurry
-- Compile-time error: uncovered requests for `adjust` have no outer handler.
fn missing_outer_handler() -> u32 {
    adjust(2u32)# {
        adjust(0u32) => 10u32,
    }
}

-- Compile-time error: invokes `adjust` without declaring `#adjust` in return type.
fn undeclared_effect() -> u32 {
    adjust(1u32)#
}
```

## Reusable Handlers with `handles` and `.use(handler)`

Inline `# { ... }` blocks work well for local policies, while reusable stateful handlers, mock policies, stack pools, and async runtimes are packaged as ordinary types implementing capability traits such as `builtin.HandleEffect` and `builtin.HandleError`.

A `handles` binding constrains and documents what an object can handle, and postfix `.use(handler)` installs that concrete instance for a specific computation:

```flurry
use builtin.HandleError;

enum LimitErr {
    TooLarge(u32),
}

struct ClampTo {
    limit: u32,
}

impl HandleError<LimitErr, u32> for ClampTo {
    fn handle_error(*self, err: LimitErr) -> u32 {
        err match {
            .TooLarge(_) => self.limit.*,
        }
    }
}

fn checked_count(value: u32) -> !LimitErr u32 {
    if value <= 8u32 { value } else { error LimitErr.TooLarge(value) }
}

test explicit_use_installation {
    let policy handles LimitErr = ClampTo { limit: 8u32 }
    let clamped = checked_count(12u32).use(policy);
    assumes clamped == 8u32;
}
```

Binding `let policy handles LimitErr = ...;` **never** installs `policy` globally or implicitly across surrounding statements; installation happens strictly at `.use(policy)`. Multiple capabilities combine with `and` (`let h handles CapA and CapB = ...;`), sharing one handler instance and dropping it once when the scope exits.

The standard library uses this same pattern in [`std.time.Clock`](../library/std/time/clock.fl): `Clock` is a `pub effect enum` with `now() -> Instant`, `system_now() -> SystemTime`, and `sleep(dur: Duration) -> void`, paired with a zero-sized `SystemClock` handler (and `with_system_clock` helper) so time-dependent code can run against the host OS clock in production or a deterministic fake clock in tests.

## Exact Boundary: Effects (`#Eff`) vs. Errors (`!E T`)

Effects and errors solve different problems and remain strictly separated in both Flurry's type system and ABI:

| Mechanism | Syntax & Qualifier | What Happens at the Site | Execution / ABI Model |
|---|---|---|---|
| Error-qualified result | `!E T`, `![E1, E2] T`, `expr!`, `expr! { ... }` | Short-circuits and returns a tagged error payload up the call stack | Tagged return value; zero effect-row entry or handler dispatch |
| Direct algebraic effect | `#Eff T`, `#[op1, op2] T`, `op(...)#`, `expr# { ... }` | Queries enclosing handler for a value `Y`, then resumes inside the callee | Evidence-passed handler invocation in the outer environment |

When a function uses both, the combined qualifier order is always **effect outside error**: `#Eff !E T`.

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

test compose_effect_and_error {
    let outcome = parse_non_empty()# {
        read_token() => "",
    }
    let resolved = outcome! {
        ParseErr.Empty => "fallback",
    }
    assumes resolved == "fallback";
}
```

Here `# { ... }` discharges `read_token` first and produces `!ParseErr str`; `! { ... }` then eliminates `ParseErr`. An effect handler does not consume or hide errors from `!E`.

An effect operation may itself declare an error-qualified return type (`effect try_read() -> !InputErr u32;`), in which case returning `error InputErr.Missing` from the handler arm is an ordinary valid delivery of `Y`. Conversely, returning an error when the effect declares a plain return type is rejected:

```flurry
enum InputErr {
    Missing,
}

effect plain_read() -> u32;

-- Compile-time error: `plain_read` expects `u32`, not `!InputErr u32`.
fn bad_error_delivery() -> u32 {
    plain_read()# {
        plain_read() => error InputErr.Missing,
    }
}
```

## Key Takeaways

- Declare operations with `effect op(...) -> R;` or grouped `effect enum Name { ... }`; perform them with `op(...)#` and handle them with `expr# { ... }` or `expr.use(handler)`.
- Effect rows track full instantiated operation identity (`emit<u32>` vs. `emit<bool>`), occurrence order for nested layers, and idempotent multiplicity.
- Handler arms execute in the installation site's **outer** environment, so transforming handlers can forward to outer layers without self-recursion, and partial guarded handlers forward uncovered requests without uninstalling themselves.
- Keep `#Eff` and `!E T` cleanly separated: combined types write `#Eff !E T` (effect outside error), and error results keep their own zero-capture tagged return ABI.

---

**Navigation:** [← 26. Frontend Macros and Choosing the Right Metaprogramming Tool](26-frontend-macros-and-metaprogramming-map.md) · [Tutorial Index](README.md) · [28. Zero-Overhead Effects: Direct Passing and inline effect →](28-zero-overhead-effects-direct-passing-and-inline.md)

**Further Reading:** [Algebraic Effects Overview](../docs/algebraic-effect-and-delimited-continuation/index.md) · [Operation Declarations and Direct Handling](../docs/algebraic-effect-and-delimited-continuation/algebraic-effect.md) · [Handling Capabilities](../docs/algebraic-effect-and-delimited-continuation/handling-capability.md) · [Error Results and `catch`](../docs/algebraic-effect-and-delimited-continuation/error-handling.md)
