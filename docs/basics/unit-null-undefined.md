# Unit, `null`, Wildcard, and `undefined`

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/basics/unit-null-undefined.md)

Several syntactic tokens—`()`, `null`, `_`, and `undefined`—frequently appear alongside literals when reading or searching Flurry code, yet each is a distinct language construct rather than a literal value. For numeric, character, string, boolean, and symbol literals, see [Literals](./literals.md).

---

## Summary Comparison

| Construct | Role | Resulting Type / Position |
|-----------|------|---------------------------|
| `()` | Unit expression | The sole value of `void` |
| `null` | Empty optional constructor | Optional type `?T` (with `T` inferred from context) |
| `_` | Wildcard / discard placeholder | Pattern position or designated ignore/placeholder positions |
| `undefined` | Uninitialized / undefined placeholder | Context-restricted placeholder subject to safety and type rules |

---

## `()` — The Unit Value

`()` is the unique value of the unit type `void` (see [Primitive Types](./primitives.md)). It occupies zero runtime storage and carries no information beyond the fact that evaluation completed normally.

Functions that omit a return type annotation implicitly return `void`. You can also return `()` explicitly at the end of a block or in a branch that must match another `void`-typed arm:

```flurry
fn ignore_result() {
    do_side_effect();
    ();
}

fn maybe_log(enabled: bool, msg: str) {
    if enabled {
        log(msg);
    } else {
        ()
    }
}
```

Note that `()` is not an empty tuple of arbitrary arity; it is specifically the unit expression of type `void`.

---

## `null` — The Absent Optional Value

`null` constructs the "no value" state of an optional type `?T`. Flurry represents absence natively through `?T` rather than a library-defined `Option` enum.

```flurry
let maybe: ?i32 = null;
```

Because `null` is polymorphic over the inner payload type `T`, its concrete optional type `?T` must be known from the surrounding context—such as a type annotation on a `let` binding, a function parameter or return type, a struct field type, or a branch merge with another `?T` expression:

```flurry
fn find_positive(x: i32) -> ?i32 {
    if x > 0 { x } else { null }
}

-- Rejected: insufficient type context to infer T in ?T
-- let unknown = null;
```

For postfix optional propagation (`?`), fallback combinators, `if x is null`, and pattern matching on `?T`, see [Optional Types](../type/qualified-types/optional-type.md) and [Pattern Matching](../control-flow/pattern-matching/index.md).

---

## `_` — Wildcard and Ignore

`_` represents a wildcard or discard placeholder in patterns and other grammar positions that explicitly accept a wildcard.

In patterns, `_` matches any value without binding a name:

```flurry
let label = code match {
    0 => "ok",
    1 => "retry",
    _ => "other",
}
```

In `let` bindings, `_` discards a value explicitly, triggering deterministic temporary/drop semantics according to [Temporaries and Discards](../resource-management/temporaries.md):

```flurry
let _ = compute_and_discard();
```

Unlike ordinary identifiers, `_` never introduces a binding into scope and therefore cannot be read as a variable expression. For all pattern-matching uses of `_`, see [Pattern Matching](../control-flow/pattern-matching/index.md).

---

## `undefined` — Uninitialized Placeholder

`undefined` denotes an uninitialized or undefined placeholder value. It is **not** a general-purpose default value and does not zero-initialize memory.

Its permitted contexts—such as deferred initialization of stack slots, low-level buffer staging, or `unsafe` initialization protocols where definite initialization is established before reading—are governed strictly by Flurry's initialization, type, and safety rules. Reading an uninitialized value produced by `undefined` violates definite-initialization and memory-safety guarantees.

```flurry
-- Typical low-level pattern: declare storage before filling every element
var slot: u64 = undefined;
slot = compute_initial_value();
use_value(slot);
```

For the exact safety and definite-initialization boundaries governing `undefined`, see [Moves and Initialization](../resource-management/moves-and-initialization.md) and [Safety Tiers](../program-verification/safety.md).

---

## Grammar Productions

```text
unit_expr        -> ()
null_construct   -> null
undefined_expr   -> undefined
wildcard         -> _
```
