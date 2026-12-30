# Error Results, Propagation, and `catch`

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/algebraic-effect-and-delimited-continuation/error-handling.md)

## Overview

Error handling in Flurry operates on results that have already been produced by a computation: an error modal value (`!E T`) either carries a normal success payload or carries one of the error values listed in its error row. Unlike algebraic effects, producing an error does not ask an enclosing handler to supply a value and resume inside the failing function; it returns a tagged error result along the ordinary call stack.

At any consumer site, postfix `!` propagates unhandled errors to the enclosing error-returning boundary, while postfix `! { ... }` eliminates errors locally by matching payloads and supplying replacement values or control transfers. When several error cases share common logging, metrics, cleanup, or retry logic, leading and trailing `catch` arms organize that shared work cleanly around the specific payload arms.

## Syntax

```text
error_type -> !expr expr
error_new -> error expr
error_propagation -> expr!
error_elimination -> expr! { error_arm* }
error_arm -> case_arm | catch_arm
catch_arm -> catch pattern => (block | statement)
```

`catch` arms are valid only inside an error elimination block (`expr! { ... }`). Inside ordinary `match` expressions, error variants are distinguished with `error pattern`, and success values are matched with `pattern!`.

Error types are declared with ordinary `enum` definitions (never an `error` keyword declaration). By Flurry naming specification, every error type name uses `PascalCase` ending in `Err` (such as `InputErr`, `ParseErr`, `IoErr`), and error enum variants use `PascalCase` (such as `Missing`, `Invalid`, `OutOfMemory`). Ordinary non-error enum variants continue to use `snake_case`.

## Formal Specification

### Independent Result ABI

An error modal type `!E T` (single error type) or `![E1, E2] T` (multi-member error row) encodes a tagged representation distinguishing success (`T`) from any error member in the row, together with the corresponding payload.

Key ABI and semantic properties:

- **Not an effect request**: Evaluating `error expr` constructs an error modal value directly. It does not invoke an effect handler, does not inspect the effect evidence chain, and does not capture a continuation of the code following the failure site.
- **Propagation semantics**: Postfix `expr!` evaluates `expr` once. On the success path, it unwraps and yields the inner value `T`. On the error path, it exits the current legal error-returning boundary (delivering the error into the enclosing return row via row embedding) and runs all local scope cleanups in reverse initialization order.
- **Row representation and residual errors**: Exact tagged layouts, error-row union/embedding rules, and residual error computation are specified in [Error Modal Types](../type/qualified-types/error-type.md) and [Rows](../type/rows.md).

### Ordinary Error Elimination (`expr! { ... }`)

An error elimination block evaluates the target expression `expr` once and inspects the resulting error modal value:

| Input state | Evaluation behavior | Output contribution |
|---|---|---|
| Success (`T`) | Skips all leading `catch`, ordinary arms, and trailing `catch` | Delivers `T` directly as the value of the elimination expression |
| Error matching an ordinary arm, no trailing `catch` | Runs leading `catch` (if present), then executes the first matching ordinary arm | Arm result becomes the value of the elimination expression (unless the arm exits via `return`, `break`, `continue`, etc.) |
| Error matching an ordinary arm, trailing `catch` present | Runs leading `catch` (if present), executes the first matching ordinary arm (for its side effects unless it performs an explicit exit), then continues into trailing `catch` | Trailing `catch` result becomes the value of the elimination expression (unless an earlier step or trailing `catch` exits via `return`, `break`, `continue`, etc.) |
| Error not matching any ordinary arm, trailing `catch` present | Runs leading `catch` (if present), tests ordinary arms (all miss), then executes trailing `catch` | Trailing `catch` result becomes the value of the elimination expression (or executes its explicit control transfer) |
| Error not matching any ordinary arm, no trailing `catch` | Runs leading `catch` (if present), tests ordinary arms (all miss), then propagates the uncovered residual error | Requires a legal enclosing error-returning boundary that accepts the uncovered error type(s) |

Two important typing rules govern elimination outputs:

1. **Ordinary arms match unwrapped payloads**: Each ordinary `case_arm` matches the error payload itself (for example, `InputErr.Missing`, `ParseErr.Invalid`, or shorthand `.Missing` when unambiguous from the error row), rather than wrapping it in `error ...`.
2. **Independent output error row**: Handler arms inside `! { ... }` may themselves construct or propagate errors—including errors of the same type that was just matched on input. The output error row of the elimination expression is computed from the union of any residual uncovered input errors plus any errors produced by the arms. Matching `InputErr` on input does not unconditionally erase `InputErr` from the output row if an arm re-raises `error InputErr.Missing`.

### Leading and Trailing `catch` Arms

An error elimination block may contain at most **one** leading `catch` arm and at most **one** trailing `catch` arm:

- **Positioning**: A `catch` arm placed *before* all ordinary arms is the **leading `catch`** (pre-hook). A `catch` arm placed *after* all ordinary arms is the **trailing `catch`** (fallback/post-hook).
- **Sole `catch` rule**: If an elimination block contains no ordinary arms at all, a single `catch` arm is classified as a **trailing `catch`**. Placing a `catch` arm *between* ordinary arms, or placing two leading or two trailing `catch` arms, is a static error.
- **Bound value**: Unlike ordinary arms (which match stripped error payloads), both leading and trailing `catch` arms bind the **original complete error modal value** (`!E T`), and they execute **only** when the input is an error (never on the success path).

Exact step-by-step execution order on the error path (matching [Error Modal Types](../type/qualified-types/error-type.md) and [Proposal 0017 §2](../proposal/0017-modal-types.md)):

1. **Leading `catch` runs first** (if present). Its body may observe the complete error value (for example, logging or counting failures) or perform an explicit non-local exit (`return`, `break`, `continue`). If it executes an explicit exit, control transfers immediately with that exit's value and no ordinary arm or trailing `catch` runs.
2. **Ordinary arms are tested in source order**. The first arm whose pattern and optional guard succeed executes:
   - If an ordinary arm performs an explicit exit (`return`, `break`, `continue`), that exit cuts the sequence short immediately and trailing `catch` does not run.
   - If **no** trailing `catch` is present, the matching arm's value becomes the result of the elimination expression.
   - If a **trailing `catch` is present**, the matching ordinary arm runs for its effects and does **not** return directly; once it completes normally, control continues into the trailing `catch`.
3. **Trailing `catch` runs after both hit and miss** (if present). Whether a matching ordinary arm completed normally or every ordinary arm missed, control enters the trailing `catch` with the original error modal value. Its value becomes the elimination result (or its explicit control transfer `return`/`continue`/`break` exits as written).
4. **Residual propagation when trailing `catch` is absent**: Any error type not exhaustively covered by the ordinary arms propagates to the enclosing boundary, which must statically permit those residual error types.

### Error Elimination Control Flow Diagram

```mermaid
flowchart TD
    Eval["Evaluate scrutinee expr once"] --> Tag{"Tag check"}
    Tag -->|"Success (T)"| OkOut["Deliver T directly (skip all arms)"]
    Tag -->|"Error (!E T)"| Pre{"Leading catch present?"}
    Pre -->|"Yes"| RunPre["Execute leading catch (observes full !E T)"]
    Pre -->|"No"| Arms["Test ordinary arms in source order"]
    RunPre -->|"Explicit exit"| Exit["Non-local return / break / continue"]
    RunPre -->|"Normal finish"| Arms
    Arms -->|"First arm matches"| ArmBody["Execute matching arm"]
    ArmBody -->|"Explicit exit"| Exit
    ArmBody -->|"Normal finish, no trailing catch"| ArmOut["Deliver arm result"]
    ArmBody -->|"Normal finish, trailing catch present"| RunPost["Execute trailing catch (receives full !E T) -> deliver result"]
    Arms -->|"All arms miss"| Post{"Trailing catch present?"}
    Post -->|"Yes"| RunPost
    Post -->|"No"| Prop["Propagate uncovered residual error row"]
```

### Resource and Linearity Rules Across Elimination Phases

Because leading `catch`, ordinary arms, and trailing `catch` all inspect the same single original error-qualified value, Flurry enforces strict resource safety without implicit copying:

- **No implicit cloning of affine/linear error payloads**: An error payload that is `Once` (move-only, non-`Copy`) is never silently duplicated so that both a leading `catch` and a later arm can consume it by value.
- **Observation vs. move tracking**: If a leading `catch` or a failed guard only inspects or borrows the error (or binds `_`), the complete error value remains intact for the ordinary arms and trailing `catch`. If an earlier step moves out a field or consumes part of the error value that a subsequent ordinary arm or trailing `catch` still requires, the compiler statically rejects the program.
- **Single-source preservation**: The input delivered to a trailing `catch` is always the original error-qualified value from `expr`, never the return value of a leading `catch` or any ordinary arm.

## Common Examples

### Handling Two Error Types from One Return Row

```flurry
enum InputErr {
    Missing,
}

enum ParseErr {
    Invalid,
}

fn load_number(present: bool, valid: bool) -> ![InputErr, ParseErr] u32 {
    if not present {
        return error InputErr.Missing;
    }
    if not valid {
        return error ParseErr.Invalid;
    }
    42u32
}

test handle_two_errors {
    let value = load_number(true, false)! {
        InputErr.Missing => 0u32,
        ParseErr.Invalid => 1u32,
    };
    println("{}", value);
}
```

This prints `1`. Handling `ParseErr.Invalid` supplies `1u32` as the value of the elimination expression; it does not re-execute `load_number` or resume after the `return error ParseErr.Invalid;` statement.

### Shared Observation with Leading `catch` and Post-Hook / Fallback with Trailing `catch`

```flurry
test leading_and_trailing_catch {
    let value = load_number(false, true)! {
        catch _ => println("before"),
        InputErr.Missing => {
            println("missing");
        },
        catch _ => 9u32,
    };
    println("{}", value);
}
```

Trace of all three cases:

1. `load_number(false, true)` returns `error InputErr.Missing`: prints `before`, then `missing`, then continues into the trailing `catch` and prints `9`. (If the `InputErr.Missing` arm wanted to short-circuit and bypass the trailing `catch`, it would execute an explicit `return` / `break` / `continue`.)
2. `load_number(true, false)` returns `error ParseErr.Invalid`: prints `before`, misses `InputErr.Missing`, runs the trailing `catch`, and prints `9`.
3. `load_number(true, true)` returns `42u32`: neither `catch` nor any ordinary arm executes; prints `42`.

### Explicit Retry Loop Driven by a Trailing `catch`

```flurry
enum RetryErr {
    Again,
    Exhausted,
}

fn attempt(number: u32) -> !RetryErr u32 {
    if number < 2u32 {
        error RetryErr.Again
    } else {
        42u32
    }
}

fn with_retry() -> !RetryErr u32 {
    var number = 0u32;
    while :retry_loop true {
        let value = attempt(number)! {
            catch failure => {
                println("retry requested");
                if number < 2u32 {
                    number += 1u32;
                    continue retry_loop;
                }
                return failure;
            },
        };
        return value;
    }
    error RetryErr.Exhausted
}

test retry_until_success {
    with_retry() match {
        value! => println("{}", value),
        error _ => println("failed"),
    };
}
```

This prints `retry requested` twice and then prints `42`. Because there are no ordinary arms, the single `catch failure` arm acts as a trailing `catch`. The variable `failure` holds the complete `!RetryErr u32` value, so `return failure;` propagates it directly. Each retry occurs because `continue retry_loop;` starts a new iteration of the explicit loop—not because a failed call's continuation was resumed.

### Partial Elimination with Residual Propagation

```flurry
fn fallback_missing_only(present: bool, valid: bool) -> !ParseErr u32 {
    load_number(present, valid)! {
        InputErr.Missing => 0u32,
    }
}
```

Here `InputErr.Missing` is exhaustively handled and replaced with `0u32`. `ParseErr` is uncovered and has no trailing `catch`, so it propagates out of `fallback_missing_only`, whose return type `!ParseErr u32` accepts the residual error row.

### Re-raising or Translating Errors Inside Elimination Arms

Handler arms inside `! { ... }` may themselves produce errors. The output error row of the elimination expression is computed independently from the input error row:

```flurry
enum StorageErr {
    Corrupt,
}

enum ServiceErr {
    Unavailable,
}

fn read_record(ok: bool) -> !StorageErr u32 {
    if ok { 7u32 } else { error StorageErr.Corrupt }
}

fn fetch_for_service(ok: bool) -> !ServiceErr u32 {
    read_record(ok)! {
        StorageErr.Corrupt => error ServiceErr.Unavailable,
    }
}

test translate_error_row {
    let value = fetch_for_service(false)! {
        ServiceErr.Unavailable => 0u32,
    };
    println("{}", value);
}
```

Here `StorageErr` is fully eliminated and replaced by `ServiceErr` in the output row of `fetch_for_service`. Likewise, if an arm handling `StorageErr.Corrupt` itself returned `error StorageErr.Corrupt`, `StorageErr` would remain present in the output error row rather than being erased solely because it appeared in an input arm.

### Inspecting Errors with Ordinary `match`

When code wants to branch explicitly on both success and error cases without short-circuit propagation, ordinary `match` uses `pattern!` for success and `error pattern` for error values:

```flurry
fn describe_load(present: bool, valid: bool) -> str {
    load_number(present, valid) match {
        value! => {
            let _ = value;
            "ok"
        },
        error InputErr.Missing => "missing",
        error ParseErr.Invalid => "invalid",
    }
}
```

### Rejected Cases

```flurry
enum ReadErr {
    NotFound,
    Denied,
}

fn read_byte() -> !ReadErr u8 {
    error ReadErr.NotFound
}

-- Rejected 1: uncovered error without enclosing error return type.
fn missing_propagation_boundary() -> u8 {
    read_byte()! {
        ReadErr.NotFound => 0u8,
    }
}

-- Rejected 2: catch arm placed between ordinary arms (at most one leading and one trailing).
fn misplaced_catch() -> u8 {
    read_byte()! {
        ReadErr.NotFound => 0u8,
        catch _ => 1u8,
        ReadErr.Denied => 2u8,
    }
}

-- Rejected 3: non-Copy error payload consumed in leading catch and needed again later.
struct OwnedDiag {}

enum DiagErr {
    Detail(OwnedDiag),
}

fn fail_diag() -> !DiagErr u32 {
    error DiagErr.Detail(OwnedDiag {})
}

fn double_consume_rejected() -> u32 {
    fail_diag()! {
        catch full => {
            let moved = full;
            let _ = moved;
        },
        DiagErr.Detail(_diag) => 0u32,
    }
}
```

Each example violates a distinct contract: (1) leaves `ReadErr.Denied` uncovered in a non-error-returning function; (2) violates the leading/trailing placement rule for `catch`; and (3) moves a non-`Copy` error value in the leading `catch` while a subsequent arm still requires access to the original error payload.

## Key Differences from Rust, Zig, C, and C++

- **Rust and Zig**: Rust's `Result` and Zig's error unions represent success/error return values directly on the return path, matching the role of Flurry's `!E T`. Flurry extends this with open/composable error rows and structured leading/trailing `catch` hooks inside `! { ... }`. See [Rust Result](https://doc.rust-lang.org/std/result/) and [Zig Errors](https://ziglang.org/documentation/master/#Errors).
- **C**: C expresses recoverable failures using status codes paired with out-parameters or tagged structs, without built-in propagation or row checking.
- **C++**: C++ exceptions combine failure signaling with stack unwinding across frames, which differs from Flurry's value-based error ABI. In all four languages, shared pre/post error logging or retry logic can be written with ordinary branches and loops; Flurry's `catch` arms formalize that structured pattern without turning errors into resumable continuations. See [C++ Exceptions](https://eel.is/c++draft/except).

## Runtime Implementation Design Guide

Error elimination lowers to straightforward, zero-capture value branching:

1. **Single evaluation**: Evaluate the scrutinee expression `expr` exactly once and store the resulting tagged value together with its ownership state.
2. **Success fast path**: Inspect the tag. If the result is success (`T`), extract and deliver `T`, skipping all `catch` and ordinary error arms.
3. **Leading `catch` execution**: On the error path, if a leading `catch` exists, execute it with a view/binding of the original error-qualified value. Respect any explicit exit (`return`/`break`/`continue`) immediately.
4. **Sequential payload matching**: Test ordinary arms in source order against the error payload. On the first match, execute the arm body. If it performs an explicit exit, take that exit immediately. Otherwise, if no trailing `catch` exists, deliver the arm's result; if a trailing `catch` exists, discard the ordinary arm's value and fall through to the trailing `catch`.
5. **Trailing `catch` or residual propagation**: When a trailing `catch` exists, route both normal completion of matching ordinary arms and the miss edge into the trailing `catch` entry, supplying the original error modal value (subject to affine consumption checks so no `Once` payload is consumed twice). If no trailing `catch` exists, route uncovered error variants to the enclosing return boundary via row embedding.
6. **Exact per-edge cleanup**: Along every exit edge, run destructors only for values still live and unmoved on that edge; never duplicate the entire error value across phases to avoid ownership tracking.

## Compiler Implementation Guide

The compiler elaborates `expr! { ... }` in two clean passes:

1. **Explicit control-flow expansion**: Desugar leading `catch`, sequential ordinary arms, trailing `catch`, and residual propagation into an explicit control-flow graph before type-level row union and resource verification. Preserve the single original scrutinee slot as the input to both leading `catch`, payload matching, and trailing `catch`—never substitute a leading `catch`'s or ordinary arm's return value as the input to a trailing `catch`.
2. **Independent checking of all paths**:
   - Check the success path, each ordinary arm's output type and newly introduced error row, any explicit non-local exits, the trailing `catch` output, and residual propagation separately.
   - Verify resource liveness across the leading `catch` -> ordinary arms -> trailing `catch` edges so that no non-`Copy` payload is moved twice.
   - Share the compiler's general scope-cleanup graph with other exit paths (`return`, `break`, `continue`), while keeping error tags, result representations, and error-matching arms strictly separate from the hidden continuation-abandonment abort protocol described in [Effect ABI](effect-abi.md).
