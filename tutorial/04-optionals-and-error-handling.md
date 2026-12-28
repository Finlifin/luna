# 04. Native Optionals and Error Handling

**Languages:** English · [简体中文](../i18n/zh-CN/tutorial/04-optionals-and-error-handling.md)

Flurry models absence and recoverable failure directly in the type system rather than through standard-library `Option` or `Result` enums:

- **`?T`** represents a value of type `T` that may be absent (`null`).
- **`!E T`** and **`![E1, E2] T`** represent a value of type `T` or one of the typed errors in the error row.

Both use prefix type constructors on the type side and postfix propagation/elimination operators (`?`, `!`, `! { ... }`) on the value side. In this chapter you will learn how to construct, propagate, match, and eliminate both forms cleanly.

## Native Optionals (`?T`)

A value of type `?T` is either a present `T` or `null`.

- **Presence:** Any expression of type `T` injects directly into `?T` when the surrounding context expects `?T` (a return type, parameter, struct field, or type annotation). Postfix `?` is **only** for propagation and matching—never for constructing a present optional.
- **Absence:** `null` constructs an absent optional at the outermost layer of the expected `?T` type. An untyped `let x = null;` without target type context is rejected.

```flurry
fn retry_limit(profile: str) -> ?u32 {
    profile match {
        "fast" => 0u32,      -- 0 is a valid present value, distinct from null
        "standard" => 3u32,
        _ => null,
    }
}

-- Compile-time error: cannot infer T in ?T from bare `null`
-- let unknown = null;
```

### Nested Optionals Never Flatten

Each `?` layer is distinct. When an expression already has concrete type `?T` and is passed where `??T` is expected, the entire `?T` value is placed inside the outer present layer. This cleanly models tri-state updates without wrapper boilerplate:

```flurry
fn describe_patch(patch: ??u32) -> str {
    patch match {
        null => "no change",
        inner? => inner match {
            null => "clear setting",
            limit? => if limit == 0u32 { "disable retries" } else { "set limit" },
        },
    }
}

fn demo_nested() -> Tuple<str, str, str> {
    let clear_limit: ?u32 = null;
    let set_limit: ?u32 = 5u32;
    (
        describe_patch(null),         -- "no change" (outer null)
        describe_patch(clear_limit),  -- "clear setting" (outer present, inner null)
        describe_patch(set_limit),    -- "set limit" (outer present, inner 5)
    )
}
```

### Propagating and Eliminating `?T`

There are four everyday ways to work with `?T`:

1. **Postfix propagation (`expr?`):** Inside a function returning `?U`, `expr?` unwraps the present value or immediately returns `null`.
2. **Refutable binding (`let v? = expr else { ... }` or `if expr is v? do { ... }`):** Extracts the value locally with an explicit fallback or early exit.
3. **Exhaustive `match`:** Matches `v?` and `null`.
4. **Utility methods (`OptionalOps`):** `.unwrap_or(fallback)`, `.unwrap_or_else(|| ...)`, `.map(...)`, `.and_then(...)`, `.is_some()`, `.is_none()`, and `.contains(expected)`.

```flurry
fn total_attempts(profile: str) -> ?u32 {
    let retries = retry_limit(profile)?; -- returns null if profile is unknown
    retries + 1u32
}

fn effective_retries(profile: str) -> u32 {
    retry_limit(profile).unwrap_or(1u32)
}
```

## Native Error Results (`!E T` and `![E1, E2] T`)

Recoverable errors return tagged values along the ordinary call stack—they do not unwind exceptions or capture continuations.

### Declaring Error Types and Constructing Errors

Error types are ordinary `enum` declarations (there is no `error Foo {}` declaration syntax). By Flurry naming specification:

- **Error type names** are `PascalCase` ending in `Err` (e.g., `ParseErr`, `IoErr`, `ConfigErr`).
- **Error enum variants** are `PascalCase` (e.g., `EmptyInput`, `OutOfRange`, `NotFound`), visually distinguishing failure payloads from `snake_case` ordinary enum variants.

Construct an error result with `error expr`; return a plain `T` value for the success path:

```flurry
enum InputErr {
    Missing,
}

enum ParseErr {
    InvalidDigit,
    OutOfRange,
}

fn parse_port(raw: ?str) -> ![InputErr, ParseErr] u16 {
    let text? = raw else {
        return error InputErr.Missing;
    }
    return error ParseErr.InvalidDigit while text.is_empty();
    let parsed = text.parse<u16>()! {
        _ => return error ParseErr.InvalidDigit,
    }
    return error ParseErr.OutOfRange while parsed == 0u16;
    parsed
}
```

### Propagating Errors (`expr!`)

Postfix `!` evaluates `expr` once: on success it yields the unwrapped `T`; on error it exits the enclosing function, embedding the error into the function's return error row (e.g., `!ParseErr u16` embeds cleanly into `![InputErr, ParseErr] u16`).

> **Condition syntax note:** Because `! { ... }` introduces an error-elimination block, always parenthesize an `if` condition that ends with postfix `!`:
> ```flurry
> if (is_ready()!) {
>     start();
> }
> ```
> Writing `if is_ready()! { ... }` parses `! { ... }` as an error-elimination block on `is_ready()`.

### Local Error Elimination (`expr! { ... }`)

Use postfix `expr! { ... }` to handle errors locally while passing the success value `T` straight through without boilerplate. Notice two crucial rules:

1. **Ordinary arms match unwrapped error payloads directly**—do **not** write an `error` prefix before arm patterns inside `! { ... }`.
2. **Partial elimination propagates uncovered errors:** If an error type in the input row is not covered by the arms (and no trailing `catch` is present), that residual error propagates to the enclosing function's return row.

```flurry
fn parse_port_default_missing(raw: ?str) -> !ParseErr u16 {
    -- Handles InputErr locally; residual ParseErr propagates out
    parse_port(raw)! {
        InputErr.Missing => 8080u16,
    }
}

fn parse_port_or_fallback(raw: ?str) -> u16 {
    -- Eliminates every error in ![InputErr, ParseErr], yielding plain u16
    parse_port(raw)! {
        InputErr.Missing => 8080u16,
        ParseErr.InvalidDigit => 8080u16,
        ParseErr.OutOfRange => 443u16,
    }
}
```

Handler arms may also return or translate errors (`error ServiceErr.BadConfig`); the output error row of `! { ... }` is the union of uncovered input errors and any new errors produced by the arms.

### Leading and Trailing `catch` Arms

Inside `expr! { ... }` (and **only** inside `! { ... }`—there is no standalone postfix `catch {}` or `.catch(...)`), you may attach at most **one leading `catch`** before ordinary arms and at most **one trailing `catch`** after ordinary arms.

Both `catch` forms bind the **complete original error-qualified value** (`!E T`) and execute **only on the error path** (never on success):

| Position | When It Runs | Typical Role |
|---|---|---|
| **Leading `catch`** (before ordinary arms) | Runs first on **every** error, before testing ordinary arms | Shared logging, metrics, or early exit (`return`/`break`) |
| **Ordinary arms** | Tested in source order against the unwrapped error payload | Specific error recovery; first match finishes elimination |
| **Trailing `catch`** (after ordinary arms, or as the sole arm) | Runs **only when NO ordinary arm matches** | Catch-all fallback, retry `continue`, or raw re-return |

```flurry
use std.prelude.*;

fn load_port_logged(raw: ?str) -> u16 {
    parse_port(raw)! {
        catch _ => eprintln("port parse failed"),    -- leading: runs on any error
        InputErr.Missing => 8080u16,                 -- matches Missing -> skips trailing
        catch _ => 443u16,                           -- trailing: runs ONLY if no arm matched
    }
}
```

Trace `load_port_logged`:
- `raw = "9000"`: returns `9000u16`; neither `catch` nor any arm runs.
- `raw = null` (`InputErr.Missing`): prints `"port parse failed"`, matches `InputErr.Missing`, returns `8080u16`. The trailing `catch` does **not** run.
- `raw = "abc"` (`ParseErr.InvalidDigit`): prints `"port parse failed"`, misses `InputErr.Missing`, runs the trailing `catch`, and returns `443u16`.

```flurry
-- Compile-time errors:
-- 1. Misplaced catch between ordinary arms:
-- parse_port(raw)! {
--     InputErr.Missing => 8080u16,
--     catch _ => 0u16,
--     ParseErr.InvalidDigit => 80u16,
-- }
-- 2. Uncovered error in a non-error-returning function:
-- fn bad_uncovered(raw: ?str) -> u16 {
--     parse_port(raw)! { InputErr.Missing => 8080u16 } -- ParseErr uncovered
-- }
```

Also note resource safety: if an error carries a non-`Copy` payload, moving it by value inside a leading `catch` when a later ordinary arm or trailing `catch` still needs it is rejected statically—observe via `_` or pointer borrowing instead.

### Matching Both Success and Errors with `match`

When both success and error branches transform the value into a different type, use ordinary postfix `match` with `val!` for success and `error pat` for errors (or, for single-error `!E T`, `ErrorResultOps<T, E>` utility methods such as `.is_ok()`, `.is_err()`, `.ok()`, `.err()`, `.unwrap_or(...)`, `.contains(...)`, and `.contains_err(...)`):

```flurry
fn format_status(raw: ?str) -> str {
    parse_port(raw) match {
        port! => if port == 443u16 { "https" } else { "custom" },
        error InputErr.Missing => "missing",
        error ParseErr.InvalidDigit => "bad syntax",
        error ParseErr.OutOfRange => "port zero",
    }
}
```

## Key Takeaways

- `?T` and `!E T` / `![E1, E2] T` are native qualified types; Flurry has no `Option` or `Result` enums.
- `null` requires target `?T` context; `??T` layers never flatten; postfix `x?` propagates absence and `pat?` matches presence.
- Error enums use `PascalCase` names ending in `Err` and `PascalCase` variants; construct with `error E.Variant`, propagate with `x!`, and eliminate locally with `expr! { ... }`.
- Inside `expr! { ... }`, ordinary arms match unwrapped payloads without `error`; leading `catch` runs on every error before arms; trailing `catch` runs **only** when no ordinary arm matches.
- Use `val!` and `error pat` when branching on both success and failure inside `match`.

---

**Previous:** [03. Control Flow, Pattern Matching, and Jump Guards](03-control-flow-and-pattern-matching.md) · **Index:** [Tutorial Home](README.md) · **Next:** [05. Arrays, Slices, Vectors, and Text](05-slices-arrays-vectors-and-strings.md)

**Authoritative References:** [Optional Type](../docs/type/qualified-types/optional-type.md) · [Error Results, Propagation, and `catch`](../docs/algebraic-effect-and-delimited-continuation/error-handling.md) · [Error Rows and Effect Rows](../docs/type/rows.md) · [Idiomatic Code Style](../docs/style/idiomatic-code.md)
