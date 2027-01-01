# 08. Affine Values, Copy, Clone, and Deterministic Drop

**Languages:** English · [简体中文](../i18n/zh-CN/tutorial/08-affine-values-copy-clone-and-drop.md)

Every runtime value in Flurry has a single owner at any point in execution. When a value is passed to a function, assigned to another binding, or returned from a block, its ownership transfers unless the type explicitly supports bitwise copying. When an owner reaches the end of its scope, Flurry runs its cleanup in a fixed, deterministic order—without a garbage collector and without silent double-frees.

This chapter introduces Flurry's value-semantics model: the default `Once` affine rule, moves and partial moves, re-initialization, the difference between `Copy` and `Clone`, deterministic `Drop` ordering across normal and error paths, and how temporaries and `_` discards behave.

## The `Once` Affine Default

By default, every runtime value in Flurry satisfies the `Once` trait: it may be **consumed at most once**, and if it is still live when its lexical scope ends, automatic cleanup discharges its obligations. Moving a value out of a binding transfers both the value and its cleanup responsibility to the destination, leaving the source binding in the **moved-out** state:

```flurry
use std.prelude.*;

struct Ticket {
    number: u32,
}

fn redeem(ticket: Ticket) {
    println("redeemed #{}", ticket.number);
}

test affine_move_prevents_reuse {
    let ticket = Ticket { number: 7u32 }
    redeem(ticket);
    -- Compile-time error: `ticket` was already moved into `redeem`
    -- redeem(ticket);
}
```

Even though `Ticket` holds only a single `u32`, user-defined `struct`, `enum`, and `newtype` declarations are **not** implicitly copyable. All by-value delivery sites behave uniformly:

- Initializing another binding (`let dst = src;` or `var dst = src;`),
- Passing an argument by value to a function, method, or closure,
- Returning a value from a block or function,
- Placing a value into a struct literal, enum payload, or assignment target.

The at-most-once rule restricts **consumption**, not **observation**. Before `ticket` is moved, you can observe it arbitrarily many times through pointers (`ticket.ref`) or `*self` methods, as covered in [Chapter 09](09-pointers-aliasing-and-reachability.md).

### The Resource Capability Hierarchy

Flurry organizes ownership and duplication capabilities into a four-step trait hierarchy:

```text
Copy :- Clone :- Once :- Linear
```

- **`Linear`**: Must be consumed **exactly once** on every exit path; cannot be silently dropped at scope exit. Ordinary types satisfy `Once`, which refines `Linear`, so `Linear` is used only when a type explicitly opts out of automatic drop (such as an unforgeable transaction token declared with `impl Linear for TxToken {}`, where leaving a scope without consuming it is a compile-time error).
- **`Once`**: Default for all ordinary types via a blanket implementation in `builtin`. May be consumed at most once; dropped automatically if still live at scope exit.
- **`Clone`**: Explicit duplication via `.clone()`.
- **`Copy`**: Implicit bitwise representation copying; requires `Clone`.

## `Copy` vs. `Clone`

When you want a source binding to remain usable after delivering its value, Flurry separates cheap bitwise duplication (`Copy`) from arbitrary user-defined duplication (`Clone`).

### Explicit Opt-In for `Copy`

Built-in numeric types (`i32`, `u64`, `f64`), `bool`, `void`, `char`, `BitVec<N>`, and ordinary pointers `*T` implement `Copy`. User-defined types must opt in explicitly with `derive` or `impl`, and because `Copy :- Clone`, `Copy` always requires `Clone`:

```flurry
use std.prelude.*;

struct Point {
    x: i32,
    y: i32,
}

derive Clone, Copy for Point;

test copy_keeps_source_live {
    let origin = Point { x: 3i32, y: 4i32 }
    let copy = origin;
    println("{} {}", origin.x, copy.x);
}
```

A `Copy` transfer duplicates representation bits verbatim and **never** invokes arbitrary user code. Types that own a unique resource or implement `Drop` cannot soundly implement `Copy`—even if all of their fields (such as a raw `*u8` pointer and a `usize` length) are individually `Copy`—because bitwise duplication would create two owners claiming exclusive deallocation authority.

### Explicit Duplication with `Clone`

`Clone` is an ordinary trait method (`expr.clone()`). Depending on the type's contract, `.clone()` may allocate an independent heap buffer (as `String.clone()` does) or increment a reference count (as `Arc.clone()` does):

```flurry
use std.prelude.*;

struct Label {
    name: String,
    revision: u32,
}

impl Clone for Label {
    fn clone(*self) -> Self {
        Self {
            name: self.name.*.clone(),
            revision: self.revision.*,
        }
    }
}

test clone_creates_independent_copy {
    let first = Label { name: String.from_str("build"), revision: 1u32 }
    var second = first.clone();
    second.name.push_str("-v2");
    println("{} {}", first.name.as_str(), second.name.as_str()); -- prints: build build-v2
}
```

Calling `.clone()` produces a second valid value while keeping the source valid, without assuming deep isolation unless the type's contract guarantees it.

| Mechanism | Source After Delivery | Runs User Code? | Applicable To |
|---|---|---|---|
| Move (`Once`) | Moved-out (unusable until re-initialized) | No | Any non-`Copy` type |
| Implicit `Copy` | Remains initialized and usable | No (bitwise copy) | Scalars, `*T`, explicit `Copy` types without `Drop` |
| Explicit `Clone` | Remains valid per `Clone` contract | Yes (`expr.clone()`) | Types implementing `Clone` |

## Partial Moves and Re-Initialization

The compiler tracks initialization at **per-field granularity** rather than invalidating an entire struct when one field is moved out. Remaining initialized fields stay accessible, and moved-out fields can be re-initialized directly:

```flurry
use std.prelude.*;

struct Message {
    header: String,
    body: String,
}

fn replace_header(input: Message) -> Message {
    var msg = input;
    let old = msg.header;
    println("replacing: {}", old.as_str());
    -- `msg.header` is moved-out, while `msg.body` remains initialized.
    -- Writing a fresh `String` re-initializes `msg.header` without running `Drop` on `old`.
    msg.header = String.from_str("v2");
    -- Both fields are initialized again; `msg` can be returned as a whole.
    msg
}
```

Two rules make partial moves both safe and practical:

1. **Per-field `Copy` vs. move in destructuring**: In `let Job { active, payload, ... } = job;`, a `Copy` field like `active: bool` is copied (remaining initialized in `job`), while an affine field like `payload: String` is moved out.
2. **Contract-driven `Drop` interaction**: Implementing `Drop` on a struct does **not** impose a blanket ban on partial moves. Instead, the compiler checks which fields `Drop.drop(*self)` actually reads. If `Drop.drop` reads only `self.label.*`, moving out `value.text` is allowed without re-initialization; if `Drop.drop` reads `self.text`, moving `value.text` out without restoring it before cleanup is rejected.

Conditional moves must agree before whole-aggregate use: if one branch of an `if` moves `pair.first` out without re-initializing it, returning the whole `pair` after the `if` is rejected at compile time.

## Deterministic `Drop` Order

Implement the `Drop` trait to run custom teardown logic when a value leaves scope. `Drop.drop(*self)` always returns `void` and cannot add new recoverable errors to an enclosing scope's error row:

```flurry
use std.prelude.*;

struct Trace {
    id: u32,
}

impl Drop for Trace {
    fn drop(*self) {
        println("drop {}", self.id.*);
    }
}

struct Bundle {
    first: Trace,
    second: Trace,
}

impl Drop for Bundle {
    fn drop(*self) {
        println("drop bundle");
    }
}

test drop_order_locals_and_fields {
    let outside = Trace { id: 0u32 }
    let bundle = Bundle {
        first: Trace { id: 1u32 },
        second: Trace { id: 2u32 },
    }
}
```

When `drop_order_locals_and_fields` exits, cleanup runs in a strict, deterministic sequence:

1. `drop bundle` (`bundle` was declared after `outside`; `Bundle.drop` runs before its fields),
2. `drop 2` (`bundle.second` drops before `bundle.first`—reverse field declaration order),
3. `drop 1` (`bundle.first` drops next),
4. `drop 0` (`outside` drops last).

Flurry applies the same reverse-order rule consistently across every scope and aggregate:

| Construct | Cleanup Order |
|---|---|
| Local bindings in a block | Reverse order of binding declaration |
| Nested scopes on `return`, `!`, `break`, `continue` | Innermost exited scope to outermost |
| `struct` | User `Drop.drop(*self)` first, then remaining initialized fields in reverse declaration order |
| `Tuple<...>` / `Array<T, N>` | Reverse index order (`N - 1` down to `0`) |
| `enum` / `?T` / `!E T` | Active variant or payload only (no-op for `null`) |

### Overwriting Assignment and Fixed Cleanup Slots

A `var` binding's cleanup position is permanently fixed by its **declaration order**, never by its most recent assignment. Overwriting `target = rhs` executes in strict order:

1. Evaluate `rhs` completely first.
2. If `rhs` fails (for example, via `!` propagation), `target`'s old value remains **untouched** and is not dropped prematurely.
3. If `rhs` succeeds and `target` still holds a live value, drop the old value immediately.
4. Install the new value into `target`, keeping `target`'s original scope-exit drop slot.

### Partial Construction Failure Paths

If constructing an aggregate fails partway through, automatic cleanup drops **only** the bindings and temporaries that already finished constructing, and **never** calls the enclosing aggregate's `Drop`:

```flurry
use std.prelude.*;

enum BuildErr {
    Refused,
}

fn make_trace(id: u32, fail: bool) -> !BuildErr Trace {
    return error BuildErr.Refused while fail;
    Trace { id: id }
}

fn make_bundle(fail: bool) -> !BuildErr Bundle {
    let first = make_trace(1u32, false)!;
    let second = make_trace(2u32, fail)!;
    Bundle { first: first, second: second }
}
```

Calling `make_bundle(true)` prints `drop 1` as `first` unwinds on the error exit; neither `drop 2` nor `drop bundle` runs because `second` and `Bundle` were never constructed.

## Temporaries and `_` Discards

Unbound temporary values live until the end of their enclosing full expression (such as the semicolon of a statement or the end of a `match` / `if ... is` arm). Taking `.ref` or a view of a temporary **never** extends its lifetime—if a view must outlive a statement, bind the owner explicitly with `let`.

The wildcard `_` does not create a binding, so its drop timing depends on whether the right-hand side is an **existing place** or a **newly created value**:

```flurry
use std.prelude.*;

fn make_trace(id: u32) -> Trace {
    Trace { id: id }
}

test wildcard_existing_vs_fresh {
    let existing = make_trace(1u32);
    let _ = existing; -- No move and no drop: `existing` stays alive until scope exit.

    let _ = make_trace(2u32); -- Fresh owner is unbound: drops immediately at this semicolon.
    println("still running, existing={}", existing.id);
}
```

Output order: `drop 2`, `still running, existing=1`, `drop 1`. Writing `let _ = expr;` always evaluates `expr` in full (preserving side effects and cleanup) and drops any newly produced owner immediately at the statement boundary.

## Summary

- Runtime values default to `Once` (consumed at most once, automatically cleaned up at scope exit).
- `Copy` (requiring `Clone`) enables implicit bitwise copying and is strictly opt-in for user types; `Clone` is an explicit method call whose sharing or allocation semantics belong to its contract.
- Partial moves track initialization per field, allow direct re-initialization, and check custom `Drop` implementations against the fields they actually access.
- `Drop` executes deterministically in reverse declaration order for locals, struct fields, tuples, and arrays, with user `Drop.drop(*self)` running before field drops; partial construction failures drop only already-initialized parts.
- `let _ = fresh()` drops an unbound temporary immediately at the semicolon, whereas `let _ = existing` neither moves nor drops `existing`.

---

**Previous:** [07. Modules, Visibility, Built-in Packages, and Tests](07-modules-packages-and-tests.md) · **Index:** [Tutorial Home](README.md) · **Next:** [09. Pointers, Sequential Aliasing, and Reachability](09-pointers-aliasing-and-reachability.md)

**Authoritative References:**
- [Once, Clone, and Copy](../docs/resource-management/once-clone-copy.md)
- [Moves and Initialization](../docs/resource-management/moves-and-initialization.md)
- [Drop Elaboration and Automatic Cleanup](../docs/resource-management/drop-elaboration.md)
- [Temporaries and Discards](../docs/resource-management/temporaries.md)
