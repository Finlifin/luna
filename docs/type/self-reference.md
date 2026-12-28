# `Self`, `Itself`, and `itself`

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/type/self-reference.md)

## Overview

In nested type declarations, trait definitions, and refinement predicates, a single generic word for "the current entity" quickly becomes ambiguous: does it mean the enclosing `struct` or `impl` target, the type currently being scrutinized by a `refines { ... }` clause, or the actual value being checked?

Flurry eliminates this ambiguity by giving each reflexive role its own dedicated keyword:

- **`Self`**: the lexically enclosing nominal type, or the implementing subject type of an enclosing `trait` or `impl`.
- **`Itself`**: the **type** of the innermost explicitly scrutinized subject (in a type refinement checking `T`, `Itself` denotes `T`).
- **`itself`**: the **value** of the innermost explicitly scrutinized subject (or a receiver relationship slot in a member signature).

When reading nested contracts or generic methods, always locate **where each reflexive name is bound** rather than collapsing all three into an informal notion of "this/self."

## Syntax

```text
self_param            -> self
self_ref_param        -> *self
itself_param_type     -> itself
itself_ref_param_type -> *itself
refinement_type       -> refines { expr } expr
```

In parameter lists and function type signatures, the prefix `*` on `*self` or `*itself` expresses a pointer-receiver relationship; all other expressions follow the [Global Syntax](../grammar/syntax).

## Formal Definition

### The Four Reflexive Names Compared

| Name | Category | Referent | Valid Contexts |
|---|---|---|---|
| `Self` | Type | The lexically enclosing type (`struct`, `enum`, `union`), or the implementing subject type of a `trait` / `impl` block | Inside type declarations, `trait`, `impl`, and nested scopes within them |
| `self` | Value parameter | The receiver value (or `*self` pointer to receiver) of a method | First parameter of an inherent or trait method, and expressions inside that method body |
| `Itself` | Type | The type of the innermost explicitly scrutinized subject; when a type requirement scrutinizes `T: Type`, `Itself` refers to `T` itself | Inside `refines { ... }` predicates and type-level requirements |
| `itself` | Value / Receiver slot | Inside a value requirement: the scrutinized value itself. Inside a member signature type: a receiver relationship slot (`itself` or `*itself`) | Value refinements (when an actual value exists) and member signature types |

### Four Normative Rules

1. **No extra meta-level lifting on `Itself`:**
   When a refinement predicate checks a type parameter `T` (which has type `Type`), `Itself` refers directly to **`T`**—never to `Type`. A refinement over a type checks properties of `T` itself (such as `Type.predicates.is_tuple(Itself)` or `Itself == u32`), not the meta-type `Type`.

2. **No fabricated runtime instances in type-only requirements:**
   When a requirement scrutinizes only a **type** (no runtime or compile-time value object exists at that site), `itself` has **no** ordinary value binding. The compiler never invents a hypothetical runtime instance of `T` to satisfy a stray `itself` reference.

3. **Receiver relationship slots (`itself` and `*itself`) in member signatures:**
   When `itself` or `*itself` appears in a member signature's parameter type position, it acts as a **receiver relationship slot** specifying whether the member consumes the scrutinized receiver by value (`itself`) or takes a pointer to it (`*itself`). It is **not** a mechanism for taking an arbitrary compile-time value and forming a pointer type around it.

4. **Lexical preservation of `Self` across nested refinements:**
   Entering a nested `refines { ... }` block pushes a fresh local binding for `Itself` (and `itself`, if a value is scrutinized) targeting the innermost subject, while **`Self` retains its outer lexical meaning** unchanged. Using `Self`, `Itself`, or `itself` in any scope where no corresponding binding exists is an immediate static error—never deferred to type inference as an unknown identifier.

## Common Examples

### Using `Self` for Construction and `Itself` for Parameter Refinement

Inside `struct Counter`, `Self` denotes `Counter`, allowing `next` to construct a new `Counter` directly. Meanwhile, the parameter refinement on `accepts_tuple` rebinds `Itself` locally to the type of the `value` parameter without affecting `Self`:

```flurry
struct Counter {
    value: u32,

    fn next(self) -> Self {
        Self { value: self.value + 1 }
    }

    fn accepts_tuple(*self, value: refines {
        Type.predicates.is_tuple(Itself)
    } Any) -> u32 {
        self.value.*
    }
}

test {
    let counter = Counter { value: 4 };
    let next = counter.next();

    println("counter: {}", next.value);
    println("tuple accepted: {}", next.accepts_tuple((10u32, true)));
}
```

Both `println` calls output `5`.

- In `next`, `Self` is `Counter`, so `Self { value: self.value + 1 }` constructs a `Counter`.
- In `accepts_tuple`, `Itself` inside `refines { ... }` binds to the argument type `(u32, bool)` (`Tuple<u32, bool>`). It neither becomes `Counter` (which remains `Self`) nor lifts up a level to `Type`.

### Comparing `Itself` Against the Enclosing `Self`

Because nested refinements leave `Self` intact, a method can require a refined parameter to match the enclosing `Self` type directly:

```flurry
struct Tag {
    code: u32,

    fn verify_same_type(
        *self,
        candidate: refines { Itself == Self } Any,
    ) -> bool {
        true
    }
}

test {
    let a = Tag { code: 1 };
    let b = Tag { code: 2 };
    println("same: {}", a.verify_same_type(b));
}
```

Here, `Itself` is `candidate`'s type (`Tag`) and `Self` is the enclosing `Tag`, so `Itself == Self` holds.

### Rejected Example: Failing a Type Refinement Predicate

Passing a non-tuple argument to `accepts_tuple` is rejected statically:

```flurry
test {
    let counter = Counter { value: 5 };
    -- Compile error: `u32` does not satisfy `Type.predicates.is_tuple(Itself)`.
    counter.accepts_tuple(10u32);
}
```

The refinement checks only the tuple classification on `Itself`; it neither fabricates a tuple instance nor assumes a particular tuple length.

### Rejected Example: Misusing `itself` Where No Value Exists

Ordinary value `itself` is bound only when a requirement scrutinizes an actual value; inside a type-only refinement (or in a free function with no `Self` context), referencing an unbound reflexive name is a compile error:

```flurry
-- Compile error: `Self` is not bound outside a type, trait, or impl block.
fn orphan_self(x: Self) -> u32 {
    0
}

-- Compile error: `Itself` checks a type (`T: Type`); there is no runtime value `itself` to read.
fn bad_type_refinement(
    comptime T: refines { itself == 0 } Type,
) -> bool {
    false
}
```

Never mechanically lowercase `Itself` to `itself` inside a type requirement expecting a readable object, and distinguish value-refinement `itself` from signature receiver slots (`itself` / `*itself`).

### Nested Refinements Rebind `Itself` Locally

When one refinement appears inside another (for example, refining a type parameter and then refining a parameter inside a function type), each `refines { ... }` binds `Itself` to its own immediately qualified subject:

```flurry
fn accept_pair_consumer(
    f: fn(
        x: refines { Type.predicates.is_tuple(Itself) } Any
    ) -> bool,
) -> bool {
    f((1u32, 2u32))
}
```

The inner `Itself` refers strictly to the type of `x`, never to the enclosing function type `fn(...) -> bool`.

## Key Differences from Rust, Zig, C, and C++

- **Rust:** Rust's `Self` closely parallels Flurry's lexical `Self` for the enclosing type or `trait`/`impl` subject. Flurry adds `Itself` and `itself` specifically to support first-class inline refinement predicates without overloading `Self`. See [Rust Reference: `Self`](https://doc.rust-lang.org/reference/paths.html#self-1).
- **C++:** C++'s `this` is a pointer to the current object instance inside a non-static member function; it is not analogous to Flurry's type-level `Itself` binding or lexical `Self` type. See [C++ Draft: `this`](https://eel.is/c++draft/expr.prim.this).
- **C and Zig:** C has no built-in reflexive receiver keyword; Zig uses explicit receiver parameters (e.g., `self: *Counter`) and `@This()`. Flurry distinguishes lexical type (`Self`), method receiver (`self`/`*self`), scrutinized type (`Itself`), and scrutinized value/slot (`itself`) explicitly in the grammar.

## Runtime Implementation Guide

- **`Self` and `Itself` are completely erased at runtime:** Both resolve statically to compile-time types and emit no runtime representation.
- **`itself` maps to a runtime value only when a concrete scrutinized value exists:** In a value-level context (such as a verified value predicate), `itself` refers to that concrete runtime or compile-time value.
- **Receiver slots are lowered through the selected call:** Signature-level `itself` and `*itself` slots instruct receiver adaptation and calling-convention lowering on how the receiver is passed; backends must never allocate or synthesize a dummy object for a receiver slot.

## Compiler Implementation Guide

Maintain **two separate lexical environment stacks** during name resolution and elaboration:

1. **Enclosing subject stack (`Self`):** Pushed upon entering a `struct`, `enum`, `union`, `trait`, or `impl` declaration; never overwritten by nested refinements.
2. **Scrutinized target stack (`Itself` / `itself`):** Pushed upon entering a `refines { ... }` predicate or type/value requirement, recording explicitly whether the scrutinized subject is a **type-only target** or a **value target** (so resolving `Itself` inspects the target directly rather than taking `expr'type` and accidentally lifting `T: Type` to `Type`), and popped cleanly on exit.

Key invariants for resolution and caching:

- **Stable binding identities:** Assign each pushed `Self` / `Itself` / `itself` binding a unique lexical identity so PTC proofs and query caches distinguish distinct subjects even when their predicate text is identical.
- **Immediate rejection of unbound names:** Reject any occurrence of `Self`, `Itself`, or `itself` whose corresponding stack is empty (or `itself` when only a type target is active) during name resolution; never pass an unbound reflexive keyword to the type inference engine as a fresh type variable.
