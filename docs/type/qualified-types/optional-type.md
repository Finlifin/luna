# Optional Type

**Languages:** English · [简体中文](../../../i18n/zh-CN/docs/type/qualified-types/optional-type.md)

## Introduction

`?T` represents a value of type `T` that is either **present** or **absent** (`null`). Each layer of `?` adds one distinct, observable level of absence. Preserving every layer without automatic flattening prevents subtle semantic collisions: for instance, in a patch/update API, "no change submitted" (`null: ??u32`) and "explicitly clear the existing setting" (`(null: ?u32)` wrapped in an outer present layer) are fundamentally different states that would become indistinguishable if `??T` silently collapsed into `?T`.

Flurry has no standard-library `Option<T>` enum; `?T` is a native optional type with explicit layered injection, matching, and representation contracts, independent of the four modal types (`!`, `#`, `%`, `&`; see [Proposal 0017 §8](../../proposal/0017-modal-types.md)).

## Syntax

```text
optional_type -> ?expr
option_some_pattern -> pattern?
propagate_option -> expr?
```

- `null` constructs an absent value when guided by a target optional type.
- `pattern?` matches a present value at the outermost optional layer and binds its inner payload to `pattern`.
- Postfix `expr?` propagates absence according to the control-flow propagation rules.

This document specifies the optional type, layered injection rules, and representation contract; propagation target rules belong to control flow and function returns.

## Formal Specification

### Layered Presence, Absence, and Injection

For any type `T`:

1. **Two states per layer**: `?T` has a **present** state storing a complete value of type `T`, and an **absent** state representing `null` at that layer.
2. **Whole-value outer injection**: When an expression already has a concrete type `S` and is injected into `?S`, the **entire** source value is placed inside the outer present layer—the compiler never recursively inspects or rewrites any inner `null` state inside `S`.
3. **Target-typed `null`**: An untyped `null` literal receives its type from the expected target optional type and constructs absence at the **outermost** layer of that target.
4. **Branch joining without implicit optional synthesis**:
   - When an expected optional target type is present (for example, a function return type `?u32`), each branch is checked against that target (allowing one branch to yield `3` and another `null`).
   - When no optional target type is supplied, branches join via normal same-type / `Any` join rules—the compiler does **not** automatically synthesize `?T` out of thin air.
5. **Single-layer elimination**: Matching (`x?` / `null`) or propagating (`expr?`) inspects and eliminates **only** the outermost optional layer. Nested optionals `??T` never auto-flatten into `?T`.

### Representation Non-Guarantees

The surface type semantics of `?T` promise **neither** a fixed tag size across all types **nor** that every type `T` supports null-pointer or niche encoding. Niche optimizations are strictly opt-in via valid representation contracts such as `builtin.OptionCase`.

## Examples

### Distinguishing Valid Zero Values From Absence

In a configuration lookup where `0` is a valid retry count, `?u32` cleanly separates "zero retries" from "profile not found":

```flurry
fn retry_limit(profile: u32) -> ?u32 {
    profile match {
        0 => 3,
        1 => 0,
        _ => null,
    }
}

fn show_limit(profile: u32) {
    retry_limit(profile) match {
        count? => println("retry limit: {}", count),
        null => println("profile not found"),
    }
}

test {
    show_limit(0);
    show_limit(1);
    show_limit(9);
}
```

Output:

```text
retry limit: 3
retry limit: 0
profile not found
```

Because the return type is `?u32`, `3` and `0` inject into the present branch while `null` constructs the absent branch. Zero remains a genuine configuration value rather than an overloaded sentinel.

### Nested Optional (`??u32`) for Three-State Configuration Updates

Nested optional layers naturally model tri-state patch semantics:

- Outer `null` — no update submitted (leave current limit unchanged);
- Outer present, inner `null` — clear the configured limit;
- Outer present, inner present (`limit`) — set a new numeric limit.

```flurry
fn describe_update(update: ??u32) {
    update match {
        inner? => {
            inner match {
                limit? => println("set limit to {}", limit),
                null => println("clear limit"),
            }
        },
        null => println("leave unchanged"),
    }
}

test {
    let cleared: ?u32 = null;
    let configured: ?u32 = 5;

    describe_update(null);
    describe_update(cleared);
    describe_update(configured);
}
```

Output:

```text
leave unchanged
clear limit
set limit to 5
```

Look closely at the three calls to `describe_update`:

| Call Argument | Source Concrete Type | Outer Layer | Inner Layer | Printed Result |
|---|---|---|---|---|
| `null` | Untyped `null` | Absent (`null`) | — | `leave unchanged` |
| `cleared` | `?u32` (holding `null`) | Present (`inner?`) | Absent (`null`) | `clear limit` |
| `configured` | `?u32` (holding `5?`) | Present (`inner?`) | Present (`5`) | `set limit to 5` |

Because `cleared` already has concrete type `?u32`, passing `cleared` to a `??u32` parameter injects the entire `?u32` value into the outer present state—it never collapses `cleared`'s inner `null` into outer `null`.

### Rejected Case: Untyped `null` Without an Optional Target

```flurry
test {
    -- Rejected: untyped null has no target optional type to determine ?T
    let x = null;
}
```

Without an expected optional type (such as `let x: ?u32 = null;`), `null` cannot determine the subject type `T`.

### Optional Propagation (`expr?`) and Branch-Join Rules

Postfix `?` unwraps a present value at the outermost layer and returns `null` immediately when absent:

```flurry
fn doubled_retry_limit(profile: u32) -> ?u32 {
    let base = retry_limit(profile)?;
    base * 2
}

test {
    assumes doubled_retry_limit(0) match {
        n? => n == 6,
        null => false,
    };
    assumes doubled_retry_limit(9) match {
        _? => false,
        null => true,
    };
}
```

Notice how target typing governs branch joining:

| Expression Context | Branch 1 | Branch 2 | Resulting Type |
|---|---|---|---|
| Expected target `?u32` | `3` | `null` | `?u32` (branch 1 injects `3`, branch 2 constructs outer `null`) |
| Expected target `??u32` | `cleared` (`?u32`) | `null` | `??u32` (branch 1 injects whole `?u32`, branch 2 constructs outer `null`) |
| No expected target | `3` (`u32`) | `null` | Rejected (untyped `null` does not trigger automatic `?u32` synthesis) |
| Expected target `?u32` | `opt` (`?u32`) | `null` | `?u32` (exact type match on branch 1, no double wrapping) |

## Design Comparison with Other Systems Languages

- **Rust**: Uses the generic `Option<T>` enum (`Some(T)` / `None`), with explicit `Some(...)` wrapping for every layer (`Some(None)` vs. `None`). See [Rust `std::option`](https://doc.rust-lang.org/std/option/).
- **C++**: Provides `std::optional<T>` in `<optional>`. See [C++ `optional`](https://eel.is/c++draft/optional).
- **Zig**: Provides native `?T` optionals with `null` and payload capture.
- **C**: Relies on separate validity flags, sentinel values (e.g., `-1`), or nullable pointers; none of these conventions are universally equivalent to an arbitrary `?T`.

Flurry combines native `?T` syntax with strict non-flattening whole-value injection so nested optionals (`??T`) remain unambiguous without requiring wrapper boilerplate on single-layer values.

## Runtime Implementation Guidance

- **Distinct encoding per layer**: Every optional layer must preserve distinguishable present and absent states.
- **Sound niche reuse**: Compressing `?T` into `T`'s own storage (zero extra tag bytes) is valid **only** when `T`'s legal value domain leaves an unused encoding pattern (a niche) certified by a valid representation contract. Optimization passes must **never** merge the absent state of an inner `?T` with the absent state of an outer `??T`.
- **Whole-value embedding**: When injecting an already-typed `?T` into `??T`, embed the entire source representation into the outer present payload; never shortcut an inner `null` representation to the outer `null` representation.

## Compiler Implementation Guidance

### Checking Order

Type checking for optional expressions follows a deterministic five-step sequence:

1. Inspect the expected **target type** (if any);
2. Determine the **source expression's concrete type** (keeping untyped `null` distinct from concrete values);
3. Check whether source and target already have the **exact same type** (no extra wrapping);
4. Determine whether **outer-layer injection** (`S -> ?S`) is required;
5. Produce the **representation plan** (tagged layout vs. niche layout).

Target-typing of bare `null` and whole-value injection of typed expressions must remain separate code paths in elaboration.

### Acceptance Criteria for Nested Optionals

Every test suite covering `?T` and niche optimizations must explicitly verify all three states of `??T`:

1. Outer absent (`null`);
2. Outer present with inner absent (`cleared`);
3. Outer present with inner present (`configured`).

Each state must be verified both **before and after** representation optimizations—testing only a single non-null value is insufficient.

### Representation Contract of `builtin.OptionCase`

`builtin.OptionCase` defines the niche-encoding protocol that allows `?T` to share storage with `T` without an external discriminant byte:

| Contract Requirement | Normative Rule |
|---|---|
| **Unsafe trait** | `builtin.OptionCase` is an `unsafe trait`. Manual implementations require `unsafe impl` and assume full soundness responsibility for the representation invariant |
| **Unsafe derivation** | Any derivation that cannot statically prove an unused bit pattern requires explicit `unsafe derive`. For example, all-zero niche derivation is valid *only* for types whose every valid value excludes all-zero bytes, where every inspected byte is readable, and where inspection never depends on uninitialized padding bytes |
| **Presence completeness** | Every legally inhabited value of `T` **must** be classified as present (`option_case_is_some` returns `true`) |
| **Absent sentinel construction** | `unsafe fn option_case_null() -> Self` constructs the absent sentinel strictly for optional storage; safe constructors must **never** expose this sentinel value as a normal `T` |
| **Observer purity & safety** | `option_case_is_some` may receive either a valid `T` or the `option_case_null()` sentinel. It must be deterministic, side-effect-free, and must not alter ownership or cleanup responsibilities. Both pattern matching and implicit drop elaboration may call it |

#### Purity Contract for `option_case_is_some`

`pure fn option_case_is_some(*self) -> bool` follows the read-only receiver value-input contract in [Runtime Purity](../../resource-management/runtime-purity.md):

- Both hand-written `unsafe impl` and derived implementations must pass **P4 purity checking**.
- The predicate observes only the storage passed in for the current call and must **not** assume that `*self` is already a valid non-null `Self`.
- The all-zero niche derivation inspects the subject storage byte by byte, with every accessed byte offset strictly less than `Type.size_of(Self)`.
- The user of `unsafe derive` remains responsible for guaranteeing that every inspected byte is initialized, remains stable throughout observation, and soundly distinguishes the absent sentinel from all valid `Self` values.
