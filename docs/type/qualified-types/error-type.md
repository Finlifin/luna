# Error Modal Types

**Languages:** English · [简体中文](../../../i18n/zh-CN/docs/type/qualified-types/error-type.md)

## Introduction

An **error modal type** (`!E T`) describes a computation that delivers either a normal success value of type `T` or one of the error branches listed in the error row `E`. Flurry encodes error branches directly in the type system rather than relying on unchecked exceptions: the compiler statically verifies that every failure path is either handled or explicitly propagated, with zero hidden control-flow unwinding.

Handling errors can transform, recover from, or re-emit error branches, while guaranteeing that every unhandled error preserves both its exact type identity and its payload. Flurry has no standard-library `Result` wrapper enum—the error modal type `!E T` is a native language type construct with dedicated row semantics and representation planning (see [Proposal 0017](../../proposal/0017-modal-types.md)).

## Syntax

```text
error_type -> !expr expr
error_handle -> expr! { error_arm* }
error_arm -> case_arm | catch_arm
catch_arm -> catch pattern => (block | statement)
propagate_error -> expr!
```

- Single-error shorthand `!MyErr T` and multi-error row `![ErrA, ErrB] T` both use the `!expr expr` syntax.
- Error values are constructed with `error expr` (where error types are `enum` declarations named in `PascalCase` ending in `Err`, with `PascalCase` variants).
- Error elimination uses `expr! { ... }` (handling error payloads directly, optionally with `catch` arms) or `expr match { val! => ..., error pat => ..., }`.
- Error propagation uses postfix `expr!`.
- In internal specification notation, `Error(E, A)` denotes error row `E` with success subject `A`; it is not a public Flurry type constructor.

## Formal Specification

### Unique Error Rows and Normalization

1. **Unique label identity**: An error row is a set of **unique** labels, where each label is a complete error type instance (including any generic arguments).
2. **Idempotent merging**: Stacking error modalities merges their error branches into a single unique error row—duplicate occurrences of the exact same error identity collapse rather than forming nested handler layers (`!E (!E T) == !E T`).
3. **Empty error row elimination**: `![ ] T == T`. When all error branches have been eliminated, the type simplifies directly to the plain success type `T`.

### Success Injection vs. Error-Row Embedding

Two distinct semantic operations can introduce a value into an error modal type `!E2 T`, and the compiler must never conflate them:

| Operation | Input | Target | Requirement |
|---|---|---|---|
| **Success injection** | Plain value `v: T` | `!E2 T` | Wraps `v` into the success branch of `!E2 T` |
| **Error-row embedding** | Fallible value `r: !E1 T` | `!E2 T` | Requires `RowSubset(error, E1, E2)` evidence; remaps every error branch of `E1` into `E2` while preserving error identity and payload |

Even though both operations are accepted when targeting `!E2 T`, success injection always constructs the success discriminant whereas error-row embedding preserves failure discriminants and payloads across wider rows.

### Elimination, Input Remainder, and Output Row Independence

When an error handler `expr! { ... }` handles one or more error labels from input type `!E_in T`:

1. Removing a fully handled label `L` removes `L` from the **input remainder row** (`E_rem = E_in \ {L}`).
2. The **output row** `E_out` is checked **independently** of `E_rem`: `E_out` may re-introduce `L` because a handler arm itself is permitted to fail with `L` again (for example, during a retry).
3. The type checker must **never** force `E_rem == E_out`.
4. Any error in `E_rem` (or any uncovered payload variant of a partially matched error) remains in the outward propagation path and must be supported by the enclosing target's error row.

### Pre-`catch` and Post-`catch` Arms

Error elimination `expr! { ... }` supports both **leading (pre-)** and **trailing (post-) `catch` arms**:

- Both pre-`catch` and post-`catch` execute **exclusively on the error path** (never on a success value) and receive the complete error modal value.
- When a post-`catch` arm is present, normal error arms that finish executing proceed into the post-`catch` path, and the trailing `catch` delivers the elimination result (unless an explicit exit cuts the sequence short).
- Complete execution ordering, retry patterns, and interaction rules are specified in [Error Handling](../../algebraic-effect-and-delimited-continuation/error-handling.md).

### Separation from Algebraic Effects and Continuations

- **No continuation capture**: An error branch does **not** carry a resumable continuation back to the failure site. Errors represent non-resumable early failure delivery.
- **Orthogonal effect checking**: If an error-handling arm performs an algebraic effect (`op()#`), that effect is checked in the surrounding permitted **effect row**—it never becomes a label in the error row.

## Examples

### Constructing, Propagating, and Matching a Payload-Carrying Error

Define a domain error enum `LimitErr` whose variant carries the rejected input count:

```flurry
enum LimitErr {
    TooLarge(u32),
}

fn checked_count(count: u32) -> ![LimitErr] u32 {
    if count <= 8 {
        count
    } else {
        error LimitErr.TooLarge(count)
    }
}

fn doubled_count(count: u32) -> ![LimitErr] u32 {
    let accepted = checked_count(count)!;
    accepted * 2
}

fn show_count(count: u32) {
    doubled_count(count) match {
        value! => println("doubled: {}", value),
        error .TooLarge(rejected) => println("rejected: {}", rejected),
    }
}

test {
    show_count(3);
    show_count(9);
}
```

Output:

```text
doubled: 6
rejected: 9
```

Inside `doubled_count`, postfix `!` unwraps the `u32` on success and immediately propagates `LimitErr.TooLarge(count)` out of `doubled_count` on failure, skipping `accepted * 2`. In `show_count`, ordinary `match` explicitly separates success patterns (`value!`) from error patterns (`error .TooLarge(rejected)`).

### Recovering to a Success Value vs. Re-Emitting the Same Error

Error-handling blocks (`expr! { ... }`) match error payloads directly and may either eliminate the error completely or return a new fallible computation that re-introduces the same error label:

```flurry
fn count_or_zero(count: u32) -> u32 {
    checked_count(count)! {
        .TooLarge(_) => 0,
    }
}

fn retry_with_smaller_count(count: u32) -> ![LimitErr] u32 {
    checked_count(count)! {
        .TooLarge(rejected) => checked_count(rejected / 2),
    }
}

test {
    println("fallback: {}", count_or_zero(9));

    retry_with_smaller_count(20) match {
        value! => println("accepted: {}", value),
        error .TooLarge(rejected) => println("still rejected: {}", rejected),
    }
}
```

Output:

```text
fallback: 0
still rejected: 10
```

- `count_or_zero` handles `LimitErr` completely and produces a plain `u32` (empty error row `![ ] u32 == u32`).
- `retry_with_smaller_count` eliminates `LimitErr` from the *input* of `checked_count(count)`, leaving an empty input remainder, yet calls `checked_count(rejected / 2)` inside the arm—so its *output* type still carries `![LimitErr] u32`.

### Widening Into a Larger Error Row (Error Embedding)

```flurry
enum ParseErr {
    EmptyInput,
}

fn parse_and_check(flag: bool, count: u32) -> ![ParseErr, LimitErr] u32 {
    if not flag {
        return error ParseErr.EmptyInput;
    }
    -- checked_count returns ![LimitErr] u32; embedded into ![ParseErr, LimitErr] u32
    checked_count(count)!
}
```

Because `RowSubset(error, [LimitErr], [ParseErr, LimitErr])` holds, propagating `checked_count(count)!` embeds `LimitErr` cleanly into the wider return row while preserving its `TooLarge(u32)` payload.

### Rejected Case: Unhandled Error Missing From Return Row

```flurry
-- Rejected: LimitErr is neither handled nor present in the return type u32
fn missing_error_handler(count: u32) -> u32 {
    checked_count(count)!
}
```

### Partial Error Handling and `catch` Path Ordering

When an error handler handles only one label of a multi-error row, the remaining labels continue propagating outward unchanged:

```flurry
fn fallback_parse_only(flag: bool, count: u32) -> ![LimitErr] u32 {
    parse_and_check(flag, count)! {
        ParseErr.EmptyInput => 0,
    }
}
```

Here:

- `ParseErr` is completely eliminated from the input row `[ParseErr, LimitErr]`, leaving input remainder `[LimitErr]`.
- `LimitErr` is not intercepted by the handler arms and propagates outward intact into the return type `![LimitErr] u32`.
- If the same error type appears in stacked qualifiers (`!LimitErr (!LimitErr u32)`), unique error-row normalization merges them idempotently into `![LimitErr] u32` without creating two nested error layers.

#### Summary of `expr! { ... }` Execution Paths

| Incoming Value | Pre-`catch` Present | Normal Error Arm Matches | Post-`catch` Present | Execution Path |
|---|---|---|---|---|
| Success `v: T` | Skipped | Skipped | Skipped | Delivers `v` directly |
| Error `e` | Runs first with full error value | Runs if error remains unhandled | Runs after normal arm completes | Produces output value or re-emitted error in `E_out` |
| Unhandled error `e'` | Runs first with full error value | No arm matches | Runs if applicable | Propagates `e'` outward into `E_out` with identity & payload preserved |

## Design Comparison with Other Systems Languages

- **Rust**: Represents recoverable errors with the generic `Result<T, E>` enum and `?` propagation (often using `From` conversions for multi-error aggregation). See [Rust `std::result`](https://doc.rust-lang.org/std/result/).
- **Zig**: Provides native error sets and error unions (`E!T`) with `try` and `catch`.
- **C**: Typically returns integer status codes while passing payload data through separate out-parameters.
- **C++**: Provides stack-unwinding exceptions (`try` / `catch` / `throw`) as well as library `std::expected`. See [C++ Exceptions](https://eel.is/c++draft/except).

Flurry's `!E T` combines row-polymorphic unique error sets with typed payloads directly in the type system, without introducing hidden stack unwinding or resumable continuations.

## Runtime Implementation Guidance

- **Explicit representation planning**: The physical layout of `!E T` distinguishes the success case from each concrete error label in `E`. When embedding `!E1 T` into a wider `!E2 T`, lowering may remap discriminant indices, provided error identity and payload interpretation remain exact.
- **Three-source handler lowering**: Lowering `expr! { ... }` handles exactly three incoming paths:
  1. **Success value** — bypasses error arms and delivers the success value directly;
  2. **Handled error** — dispatches to the matching error arm (and post-`catch` if present), converting its result to the output representation;
  3. **Unhandled error** — forwards along the outward error return path with exact remapping into the enclosing error row.
  No unhandled error branch may ever fall through into an undefined path.

## Compiler Implementation Guidance

Checking and lowering error modal expressions follows a six-step pipeline:

1. **Normalize unique error rows**: Deduplicate identical labels and discharge `lacks` preconditions for strict row extensions (see [Error Rows and Effect Rows](../rows.md)).
2. **Validate injection or embedding evidence**: Distinguish success injection (`T -> !E T`) from error-row embedding (`!E1 T -> !E2 T` with `RowSubset` proof).
3. **Split handled labels in handlers**: Extract targeted error labels from the input row and compute the remaining unhandled input row `E_rem`.
4. **Check output row independently**: Type-check every handler arm, any pre-/post-`catch` arm, and the success path against the output type `!E_out U` without forcing `E_out == E_rem`.
5. **Preserve outward paths for partial matches**: Whenever an error arm matches only some variants or carries a guard, keep the uncovered payload paths routed into `E_out`.
6. **Emit payload remapping and control flow**: Deliver concrete discriminant remappings and branch targets to IR lowering.

#### Row Inclusion Is Not General Subtyping

`RowSubset(error, E1, E2)` certifies error-row embedding only—it does **not** establish a general structural subtyping rule across arbitrary compound types (such as automatically converting `fn(!E1 T)` or `*!E1 T`). When an error row contains an open row variable tail, inclusion requires explicit row-solver evidence and can never succeed merely by inspecting currently visible labels.
