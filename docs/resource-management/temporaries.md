# Temporaries and Discards

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/resource-management/temporaries.md)

## Overview

Function calls, struct literals, and sub-expressions frequently produce owning values without assigning them to a named local variable. Inside a single expression or method chain, those **temporaries** stay alive long enough for the enclosing expression to read or inspect them, and are cleaned up deterministically once the enclosing full expression finishes.

However, storing a pointer or view into a temporary does **not** automatically extend the temporary owner's lifetime. Whenever a program needs a view to survive across statements, it must bind the owner to an explicit named variable so that the owner's cleanup scope is stated directly in source code.

This chapter defines full-expression temporary scopes, control-flow temporary boundaries (`if`, `match`, `if ... is`), the distinction between discarding an existing place and discarding a newly created value via `_`, and the interaction between temporaries and pattern-view elaboration.

## Syntax

```text
let_decl -> let pattern (: expr)? = expr (else block)?
wildcard_pattern -> _
reference -> expr.ref
application -> expr(argument*)
```

Full syntax and matching semantics for `match`, `if ... is`, and `while ... is` are specified in [Pattern Matching](../control-flow/pattern-matching/index.md).

## Formal Definition

### 1. Full-Expression Temporary Scopes

Any owning temporary value whose responsibility is **not** transferred into a named owner binding, aggregate field, assignment target, or function return value is cleaned up at the end of its enclosing **full expression**:

- **Initializer right-hand sides**: In `let x = rhs;` or `var x = rhs;`, all temporaries produced while evaluating `rhs` remain alive throughout `rhs` and are cleaned up (in reverse creation order) once initialization of `x` finishes.
- **Overwriting assignments**: In `target = rhs;`, temporaries produced while evaluating `target` and `rhs` remain alive across the entire assignment action (including dropping the old value and installing the new value) and clean up when the assignment statement ends.
- **Expression statements**: In `expr;`, all temporaries created during `expr`—as well as any unconsumed return value of `expr` itself—clean up at the semicolon.
- **Method chains**: A chained call such as `make_owner().as_view().compute()` keeps the temporary owner alive until the entire call chain completes its access, then drops the temporary owner at the end of the full expression.

#### No Implicit Temporary Lifetime Extension

Saving a pointer (`make_owner().ref`) or a non-owning view (`make_owner().as_str()`) into a `let` binding **never** extends the lifetime of the temporary owner. The temporary still drops at the end of the initializing statement, leaving any pointer or view into it invalid for subsequent statements; the compiler rejects any use of that pointer or view after the statement ends.

#### Control-Flow Boundaries (`if`, `match`, `if ... is`)

Control-flow constructs follow precise temporary lifetimes matched to what the body actually depends on:

| Construct | Temporary Source | Cleanup Point |
|---|---|---|
| Plain `if cond { ... } else { ... }` | Temporaries created while evaluating the `bool` condition `cond` | Dropped **before** entering the selected branch body |
| `scrutinee match { ... }` | The match scrutinee temporary itself (and temporaries supporting its pattern view) | Kept alive through pattern matching and the entire selected arm, dropped when the whole `match` expression completes |
| `if scrutinee is pattern do { ... }` | The matched scrutinee temporary | Kept alive through matching and the selected `do` branch, dropped when that branch completes |
| Early exit (`!`, `return`, `break`, `continue`) | Sub-expression temporaries already constructed prior to the exit | Cleaned up in reverse order along the unwinding path; any propagated/returned result must remain valid **after** those cleanups |

Even when a `match` or `if ... is` keeps its temporary scrutinee alive across the selected arm, that scope still terminates at the end of the `match` / `if ... is` expression: an arm cannot return a pointer or view into the temporary scrutinee to outlive the enclosing `match`.

#### Complete Full-Expression Boundary Catalog

| Syntactic Context | Full-Expression Cleanup Point | Notes |
|---|---|---|
| `let pat = rhs;` / `var pat = rhs;` | End of initializing statement (after binding succeeds) | Unmoved temporaries inside `rhs` drop in reverse creation order |
| `target = rhs;` | End of assignment statement (after install completes) | Both `target` and `rhs` temporaries live across the overwrite |
| `expr;` (expression statement) | At the terminating `;` | Unbound return value of `expr` drops alongside sub-temporaries |
| `return expr;` | After transferring return value, before/with function locals | Returned value must not depend on any dropped temporary |
| `if cond { ... } else { ... }` | After `cond` evaluates to `bool`, **before** entering branch | Prevents branch bodies from holding dangling refs to condition temps |
| `if expr is pat do { ... }` | End of matched `do` branch | Scrutinee temporary stays live through matching and matched branch |
| `while cond { ... }` | After each `cond` evaluation, **before** entering loop body | Re-evaluated and dropped on every iteration |
| `while expr is pat do { ... }` | End of each matched iteration body | Scrutinee temporary drops at end of that iteration |
| `expr match { ... }` | End of entire `match` expression | Scrutinee temporary covers pattern tests and the chosen arm |
| Short-circuit `a and b` / `a or b` | End of enclosing full expression | Only temporaries from actually evaluated operands are dropped |

### 2. Discarding an Existing Place vs. Discarding a New Value (`_`)

The wildcard pattern `_` does **not** create a by-value binding. Its resource behavior depends strictly on whether the right-hand side is an **existing place** or a **newly produced value**:

| Form | Example | Effect on RHS | Cleanup Timing |
|---|---|---|---|
| **Wildcard on existing place** | `let _ = existing;` | Purely ignores the place; does **not** move out of `existing` and does **not** run `Drop` at this statement | `existing` stays initialized and drops at its own original scope exit |
| **Wildcard on new owning value** | `let _ = make_value();` | Evaluates `make_value()` in full (preserving all side effects and allocations); no binding receives the returned owner | The unowned temporary drops immediately at the end of the full expression (the `;`) |
| **Wildcard on `Linear` value** | `let _ = make_linear();` or `let _ = linear_var;` | Forbidden for live `Linear` obligations | Rejected statically with `E7409` (see [Once, Clone, and Copy](once-clone-copy.md#6-linear-and-its-inclusion-relation-with-once)) |

Crucially, `let _ = make_value();` must **never** be interpreted as "delete the call to `make_value()`": all calls, side effects, allocations, and destructor runs required by the right-hand side still execute normally. Only an explicitly proven pure, side-effect-free, trivially droppable expression may be eliminated by later optimization passes (see [Runtime Purity](runtime-purity.md)).

### 3. Pattern-View Elaboration and Generated Temporaries

In Flurry, pattern views elaborate via **compile-time code generation** into explicit runtime inspection calls, temporary values, and control-flow branches. Rather than inventing a special parallel ownership model for patterns, Flurry checks the **elaborated runtime program** directly under its ordinary resource rules:

- Any temporary created by a pattern-view step obeys normal temporary lifetimes and drop ordering.
- Using `_` in one part of a composite pattern does **not** license deleting an earlier elaborated view step that subsequent pattern arms or guards depend on.
- All pointer accesses, effect rows, and cleanup obligations introduced by the elaborated pattern code are verified identically to hand-written Flurry code.

## Common Examples

### 1. Reading a Temporary Within a Single Call Chain

First, define a helper type that prints when its destructor executes:

```flurry
struct Trace {
    id: u32,

    fn inspect(*self) -> u32 {
        self.id.*
    }
}

impl Drop for Trace {
    fn drop(*self) {
        println("drop {}", self.id.*);
    }
}

fn make_trace(id: u32) -> Trace {
    Trace { id: id }
}
```

```flurry
test temporary_chain_read {
    let number = make_trace(1).inspect();
    println("number {}", number);
}
```

Output order:

1. `drop 1` (the temporary `Trace` returned by `make_trace(1)` stays alive during `.inspect()`, then drops at the `;`),
2. `number 1` (the copied `u32` does not depend on the temporary `Trace`'s storage).

### 2. Saving a Pointer Does Not Extend the Temporary Owner

```flurry
-- Rejected: the temporary `Trace` drops at the end of the `let pointer` statement,
-- leaving `pointer` dangling before `println`.
fn expired_temporary() {
    let pointer = make_trace(2).ref;
    println("{}", pointer.inspect());
}

test named_owner_outlives_pointer {
    let owner = make_trace(3);
    let pointer = owner.ref;
    println("number {}", pointer.inspect());
}
```

`expired_temporary` is rejected statically because `make_trace(2)` is dropped at the semicolon, whereas `named_owner_outlives_pointer` binds `owner` explicitly, printing `number 3` followed by `drop 3` when the `test` scope exits.

### 3. Comparing Wildcard Discard on an Existing Place vs. a Fresh Value

```flurry
test ignore_existing_place {
    let value = make_trace(4);
    let _ = value;
    println("number {}", value.inspect());
}

test ignore_newly_created {
    let _ = make_trace(5);
    println("after");
}
```

- `ignore_existing_place` prints `number 4`, then `drop 4` at scope exit: `let _ = value;` neither moves nor drops `value`.
- `ignore_newly_created` prints `drop 5`, then `after`: `make_trace(5)` produces a brand-new owner that nobody binds, so it drops immediately at the end of the `let _ = ...;` full expression.

### 4. `match` Scrutinee Temporary Covers the Selected Arm

```flurry
test match_scrutinee_scope {
    make_trace(6) match {
        { id: 6 } => println("number 6"),
        _ => (),
    }
}
```

The temporary `Trace { id: 6 }` remains alive while matching `{ id: 6 }` and throughout the selected arm body, printing `number 6` first and `drop 6` immediately after the `match` finishes. Returning a pointer into that scrutinee out of the `match` is rejected:

```flurry
-- Rejected: the returned `*u32` points into the temporary `Trace` scrutinee,
-- which drops as soon as the `match` expression finishes.
fn escaping_scrutinee_pointer() -> *u32 {
    make_trace(7) match {
        t => t.id.ref,
    }
}
```

### 5. Plain `if` Condition Temporaries Drop Before the Branch Body

```flurry
test condition_temporary_drops_before_body {
    if make_trace(8).inspect() == 8 {
        println("inside branch");
    }
}
```

Output order: `drop 8`, followed by `inside branch`. Because the `if` condition evaluates to a plain `bool`, the temporary `Trace` from `make_trace(8)` is no longer needed once the boolean is computed and drops before the `then` block starts executing.

### 6. Partial Evaluation Error Cleans Up Already-Created Temporaries

```flurry
enum StepErr {
    Failed,
}

fn step_trace(id: u32, fail: bool) -> !StepErr Trace {
    if fail {
        error StepErr.Failed
    } else {
        Trace { id: id }
    }
}

fn combine_two(first: *Trace, second: *Trace) -> u32 {
    first.inspect() + second.inspect()
}

fn run_pair() -> !StepErr u32 {
    -- `step_trace(9, false)!` produces a live temporary;
    -- when `step_trace(10, true)!` fails, temporary 9 drops on the error edge.
    combine_two(step_trace(9, false)!.ref, step_trace(10, true)!.ref)
}

test temporary_cleanup_on_error {
    let result = run_pair()! {
        StepErr.Failed => {
            println("recovered");
            0u32
        },
    };
    println("result {}", result);
}
```

Output order: `drop 9`, `recovered`, `result 0`. Temporary `9` was already constructed when evaluating the first argument and is cleaned up automatically when the second argument propagates `StepErr.Failed`, while `10` was never constructed and is never dropped.

### 7. `if ... is` Scrutinee Scope and Rejection of Escape

```flurry
fn make_optional_trace(present: bool) -> ?Trace {
    if present {
        make_trace(11)
    } else {
        null
    }
}

test if_is_keeps_scrutinee_through_branch {
    if make_optional_trace(true) is t? do {
        -- Valid: temporary scrutinee supports `t` throughout this `do` block.
        println("matched {}", t.inspect());
    }
    println("done");
}

-- Rejected: pointer into `if ... is` temporary cannot escape the branch.
fn bad_if_is_escape() -> ?*u32 {
    if make_optional_trace(true) is t? do {
        t.id.ref
    } else {
        null
    }
}
```

In `if_is_keeps_scrutinee_through_branch`, output order is `matched 11`, `drop 11`, `done`. In `bad_if_is_escape`, `t` drops when the `if ... is` branch finishes, so returning `t.id.ref` is rejected statically.

### 8. Multiple Temporaries in One Call Drop in Reverse Creation Order

```flurry
test multi_temp_reverse_order {
    let total = combine_two(make_trace(20).ref, make_trace(21).ref);
    println("total {}", total);
}
```

Output order: `drop 21`, `drop 20`, `total 41`. Both temporaries remain alive across `combine_two`, then unwind in reverse creation order at the end of the `let` statement.

### 9. Pattern-View Elaboration Preserves Dependencies Behind `_`

```flurry
fn peek_second_only(pair: Tuple<Trace, Trace>) -> u32 {
    -- Wildcard `_` ignores the first element's binding name,
    -- but `pair` still owns both elements; any view step needed to reach
    -- the second element executes normally, and the ignored first `Trace`
    -- still runs its `Drop` deterministically.
    let (_, second) = pair;
    second.inspect()
}
```

Elaborating the tuple pattern does not erase the first element's obligation or skip any pattern-view computation required to reach `second`.

## Key Differences from Rust, Zig, C, and C++

| Language | Comparison with Flurry |
|---|---|
| **Rust** | Rust applies syntactic temporary lifetime extension for specific `let r = &temp;` binding shapes, extending the temporary's scope to the enclosing block. Flurry deliberately has **no** implicit lifetime extension: taking `.ref` or a view of a temporary never extends the temporary owner, so owner lifetimes remain explicit in bindings. Reference: [Rust Temporary Lifetime Extension](https://doc.rust-lang.org/reference/destructors.html#temporary-lifetime-extension). |
| **C++** | C++ similarly extends a temporary's lifetime when bound directly to a `const T&` or `T&&` reference (with complex exceptions for sub-objects and function returns). Flurry avoids reference-extension special cases altogether. Reference: [C++ Temporary Objects](https://eel.is/c++draft/class.temporary). |
| **C** | In C, a pointer to an expired automatic or compound-literal object becomes dangling and dereferencing it is undefined behavior without static diagnostics. |
| **Zig** | Zig manages lifetimes through explicit local bindings and `defer` statements. Flurry combines explicit owner bindings with unified static tracking of temporary obligations and view dependencies. |

## Runtime Implementation Guidance

- **Storage flexibility**: A temporary may live in CPU registers, in a stack frame slot, or directly inside its final destination slot (when copy-elided). Regardless of physical placement, the runtime must preserve the exact full-expression cleanup boundary and ownership transfer point.
- **No double cleanup after transfer**: The instant a temporary's ownership transfers to a named binding, aggregate field, assignment target, or return value, the temporary record ceases to own a drop obligation and must not run cleanup at the end of the full expression.
- **Exact error-path accounting**: Unwinding or error-propagation edges must drop strictly the temporaries whose construction has already completed, never touching unconstructed argument or sub-expression slots.

## Compiler Implementation Guidance

- **Preserve source full-expression scopes across IR lowering**: When lowering a complex initializer or expression statement into multiple normalized IR instructions, the compiler attaches every created temporary to its enclosing source-level full-expression cleanup scope. Splitting a single expression into multiple IR steps must **never** turn each intermediate IR instruction into a premature temporary drop boundary. For example, lowering `let number = make_trace(1).inspect();` into:
  ```text
  %t0 = call make_trace(1)        -- registered in full-expr scope S
  %p0 = ref %t0                   -- depends on %t0
  %n  = call Trace.inspect(%p0)   -- reads %t0 while S is active
  bind number = %n                -- copies u32 result
  drop_scope S                    -- drops %t0 only after full expr finishes
  ```
  keeps `%t0` alive across `%p0` and `Trace.inspect` until `drop_scope S` runs.
- **Three-way classification for `_`**: When elaborating `let _ = rhs;`, distinguish among (1) pure place observation of an existing variable (no move, no drop), (2) side-effecting call evaluation, and (3) a newly produced owning temporary (drop at end of full expression). Only omit the binding slot itself; any subsequent dead-code elimination must independently verify [Runtime Purity](runtime-purity.md), resource obligations, and pattern-matching dependencies.
- **Match-scrutinee liveness edges**: For `match` and `if ... is` scrutinees, record the exact control-flow region spanning matching and the selected arm, and propagate liveness edges into the elaborated branches and cleanup blocks. Because pattern views elaborate directly into normal IR, no separate runtime ownership protocol is needed for pattern elaboration.
