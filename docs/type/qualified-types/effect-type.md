# Effect Modal Types

**Languages:** English · [简体中文](../../../i18n/zh-CN/docs/type/qualified-types/effect-type.md)

## Introduction

An **effect modal type** (`#E T`) describes which effect operations a computation is permitted to request and which handler layers answer those requests. Grounded in algebraic effects and formalized as one of Flurry's four modal types ([Proposal 0017](../../proposal/0017-modal-types.md)), this mechanism models side effects as typed requests intercepted and interpreted by enclosing handlers—combining structured, composable control flow with static tracking of effect permissions.

Crucially, an effect modality records the **permitted effect environment (layers)**, not a dynamic execution trace counting how many times an operation is called:

- Calling the same effect operation multiple times within one computation uses the **same** handler layer.
- Nesting handlers for the same effect label creates **distinct ordered layers** (occurrences) so an inner handler can forward requests outward to an enclosing handler without triggering infinite self-recursion.

## Syntax

```text
effect_type -> #expr expr
effect_handle -> expr# { case_arm* }
perform_effect -> expr#
```

Standalone `effect` declarations (`effect op(...) -> R;`) and grouped `effect enum` declarations follow the global grammar:

- For an `effect enum E { ... }`, `E` refers to the entire group of independent operations declared inside `E`, while `E.v` refers to one individual operation `v` with its own operation signature.
- In internal specification notation, `Comp(E, A)` denotes a computation permitted to perform effect row `E` and producing result type `A`.

## Formal Specification

### Operation Identity and Grouping

- **Identity by complete operation instance**: Each effect label in a row is identified by its complete, standalone operation instance.
- **Grouping is organizational, not indivisible**: Declaring operations inside an `effect enum` organizes related operations together, without collapsing them into a single indivisible label. Individual operations within a group may still be handled or propagated independently.
- **Parameterized effects**: Two instances of the same parameterized effect declaration compare by their parameter identities (via PTC equality rules).

### Scoped Labels and Layer Ordering

Flurry effect rows use **scoped labels** (see [Error Rows and Effect Rows](../rows.md)):

| Row Law | Normative Behavior |
|---|---|
| **Different labels** | Two distinct labels `a` and `b` commute **only** when `a != b` is provably established |
| **Duplicate labels (same label)** | `#a #a T` preserves **two distinct ordered layers** of `a`—innermost occurrence first, outer occurrence second; duplicate labels never collapse into one |
| **Empty effect row** | `#[ ] T == T` (empty effect modality eliminates cleanly) |
| **Prefix stacking vs. sequential composition** | Prefixing nested `#E1 (#E2 T)` concatenates rows and preserves layering (so `#ask<T> #ask<U> T` retains two layers even after `U = T`, whereas single-layer `#[ask<T>, ask<U>] T` shares the nearest entry); sequentially composing two computations checks both in a **common permitted row** without concatenating rows by call count |

Maintaining occurrence order solves a classic limitation of set-based effect rows: nested handlers for the same effect operation remain unambiguously distinguishable at the type level and during runtime dispatch.

### Handler Elimination and Partial Coverage

When an effect handler `expr# { ... }` intercepts a computation:

1. **Selected-layer elimination**: Handling a label removes **one** selected occurrence (layer) of that label from the handled computation's input row.
2. **Arm checking in the output environment**: Each handler arm and the final result are type-checked against the **output effect environment**.
3. **Outward forwarding**: A handler arm handling effect `op` may itself invoke `op(...)#`, provided the output environment contains an outer `op` occurrence with a valid route. That outward request routes to the enclosing handler, never back into the same handler arm.
4. **Partial coverage**: If a handler matches only a subset of an operation's arguments or payloads (partial coverage), any unhandled request must have a valid outward route; the handler cannot claim that the label has been completely eliminated from the output row.

### Effect ABI Categories

An effect operation's declaration category (e.g., direct-passing, stack/delimited continuation capture, or `async` handling) combines with its return type to form its complete **ABI contract**. A compiler must preserve both the surface result type and the operation's handling/invocation category. Complete rules appear in the [Algebraic Effects and Delimited Continuations](../../algebraic-effect-and-delimited-continuation/index.md) chapter.

## Examples

### Multiple Calls Using a Single Handler Layer

Declare an effect operation that requests a number. The computation calls `read_number()#` twice while requiring only a single `read_number` layer in its effect row:

```flurry
effect read_number() -> u32;

fn sum_two_requests() -> #[read_number] u32 {
    let left = read_number()#;
    let right = read_number()#;
    left + right
}

test {
    let total = sum_two_requests()# {
        read_number() => 7,
    }
    println("total: {}", total);
}
```

Output: `total: 14`.

Both invocations (`left` and `right`) enter the same `read_number() => 7` handler arm. Sequential composition checks both calls against the same permitted row `#[read_number]`, rather than requiring `#[read_number, read_number]`.

### Nested Handler Layers and Outward Forwarding

Now wrap `sum_two_requests()` in an inner handler that intercepts `read_number`, requests a value from an *outer* `read_number` layer, halves it, and returns the result to the body:

```flurry
fn sum_with_halved_input() -> #[read_number] u32 {
    sum_two_requests()# {
        read_number() => {
            let outside = read_number()#;
            outside / 2
        },
    }
}

test {
    let total = sum_with_halved_input()# {
        read_number() => 10,
    }
    println("total: {}", total);
}
```

Output: `total: 10`.

Step-by-step trace:

1. `sum_two_requests()` executes `read_number()#`, entering the inner handler in `sum_with_halved_input`.
2. Inside the inner handler arm, `let outside = read_number()#;` targets the **outer** `read_number` layer (not the inner arm itself) and receives `10`.
3. The inner arm returns `10 / 2 = 5` to `sum_two_requests()`.
4. Repeating for the second request gives `5 + 5 = 10`.

Compare the two examples carefully:

| Example | Number of Calls to `read_number` | Required Handler Layers |
|---|---|---|
| `sum_two_requests` | 2 sequential calls | 1 layer (`#[read_number]`) |
| `sum_with_halved_input` (handled by `test`) | 2 inner calls, each forwarding once outward | 2 nested layers (inner halving handler + outer `=> 10` handler) |

After the inner handler finishes, `sum_with_halved_input` still exposes `#[read_number]` in its return type because its handler arm requires an enclosing `read_number` layer.

### Rejected Case: Unhandled Effect Escaping a Pure Function

```flurry
-- Rejected: sum_two_requests requires #[read_number], which is not permitted in a plain u32 return type
fn missing_effect_row() -> u32 {
    sum_two_requests()
}
```

A function whose return type omits `#[read_number]` must handle `read_number` locally via `...# { ... }`; it cannot silently discard the effect requirement.

### Grouped `effect enum` Operations Handled Independently

An `effect enum` organizes related operations under one namespace without fusing them into an indivisible label:

```flurry
effect enum Console {
    read_line() -> str,
    write_line(msg: str) -> void,
}

fn greet() -> #[Console] void {
    let name = Console.read_line()#;
    Console.write_line(name)#;
}

-- Handling only Console.read_line leaves Console.write_line in the output row
fn greet_fixed_user() -> #[Console.write_line] void {
    greet()# {
        Console.read_line() => "flurry",
    }
}
```

Here `#[Console]` expands to the group's independent operations (`Console.read_line` and `Console.write_line`). Eliminating `Console.read_line` leaves `#[Console.write_line]` cleanly in the output row without forcing the handler to also intercept `Console.write_line`.

### Prefix Stacking vs. Sequential Composition Summary

| Operation | Input Types | Resulting Effect Row | Why |
|---|---|---|---|
| **Prefix stacking** | `#a (#b T)` | `#[a, b] T` | Nested effect qualifiers concatenate rows and keep layering (`#a #a T` has 2 layers of `a`) |
| **Sequential calls** | `e1: #[a] U`, `e2: #[a] V` | `#[a] V` | Both steps share the same enclosing handler layer of `a` |
| **Handling one layer** | `expr: #[a, a] T` handled for `a` (arm pure) | `#[a] T` | Handler removes only the innermost selected occurrence of `a` |
| **Handling with outward forwarding** | `expr: #[a] T` handled for `a` (arm calls `a()#`) | `#[a] T` | Input layer of `a` is consumed; arm's outward call requires an outer `a` layer in output |
| **Empty row elimination** | `#[ ] T` | `T` | No permitted effects remain |

## Design Comparison with Other Systems Languages

C, C++, Rust, and Zig do not have a built-in construct directly equivalent to scoped effect rows with layered handler elimination. Practical alternatives in those languages—callbacks, explicit context parameters, error return types, and exceptions—do not simultaneously provide Flurry's occurrence-ordered type layers and delimited resumption contracts. For compilation research on row-typed algebraic effects, see [Type Directed Compilation of Row-Typed Algebraic Effects](https://www.microsoft.com/en-us/research/wp-content/uploads/2016/12/algeff.pdf); that paper serves as an implementation analogy rather than importing another language's semantics.

## Runtime Implementation Guidance

- **Direct-return lowering**: Effect operations that return directly without capturing or re-invoking a continuation can lower to ordinary direct calls and returns (zero stack-copying overhead).
- **Resumption boundaries**: Whenever a computation requires continuation capture/resumption, lowering must follow the explicit capability boundaries specified in [Handler Type Contracts](../handlers.md)—never unconditionally copying or escaping stack segments merely because a feature is called an "algebraic effect."
- **Occurrence-accurate runtime routing**: The runtime handler dispatch table/chain must distinguish every occurrence of the same label so that a request emitted from inside a handler arm routes strictly to the enclosing occurrence and never loops back to the arm itself.

## Compiler Implementation Guidance

1. **Co-attached evidence**: Attach the permitted effect row, resolved operation signatures, and concrete occurrence-routing evidence together on every effectful computation node.
2. **Synchronized instantiation**: When instantiating an open effect row variable (e.g., `#[E]`), substitute both the type row and its routing evidence simultaneously—never rewrite type syntax without updating routing descriptors.
3. **Sequential composition**: Determine the common target effect environment first, then validate embedding of each subcomputation (generating explicit route mappings) into that common environment.
4. **Handler checking**: Split the selected label occurrence out of the input row, verify that each handler arm and the handler result embed into the output row, and check exhaustiveness/outward routing for partial handlers.
5. **Canonicalization discipline**: Every normalization pass must preserve relative order among identical labels; whenever inequality between two symbolic labels is unproved, retain their order as a residual rather than commuting them speculatively.
