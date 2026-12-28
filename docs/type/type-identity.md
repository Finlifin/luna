# Type Identity and Type Relations

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/type/type-identity.md)

## Overview

Two values having identical bit layouts in memory does not mean they belong to the same type. Flurry uses a **nominal type system**: type identity is determined by declarations and their semantic arguments, not by accidental structural resemblance. Nominal identity allows programs to keep domain concepts strictly separated—distinguishing positions from velocities, file handles from raw integer counts, and two independently declared structs that happen to have the same fields.

At the same time, Flurry supports first-class compile-time type computation. Comparing computed types therefore requires answering two questions cleanly: what is the identity of an evaluated type result, and which type applications remain preserved as observable **normal-form heads** rather than being unfolded?

## Syntax

The primary declarations and type-forming expressions that establish or reference type identity are:

```text
typealias_def                -> typealias id (<parameter*>)? = expr
newtype_def                  -> newtype id (<parameter*>)? = expr
normal_form_head_application -> expr<argument*>
application                  -> expr(argument*)
for_type                     -> for<parameter*> expr
```

The complete semantics governing angle-bracket normal-form applications (`expr<...>`) versus ordinary compile-time calls (`expr(...)`) are specified in [Purity and Normal Form](../comptime/purity-and-normal-form.md).

## Formal Definition

### Sources of Type Identity

Every type term in Flurry derives its identity from one of six well-defined sources:

| Type Source | Identity Rule |
|---|---|
| Independent `struct`, `enum`, or `union` declaration | Each declaration introduces a distinct nominal identity; identical fields or variants never make two declarations equal. |
| Applications of the same parameterized declaration | Compared by declaration identity together with semantic equality of their arguments; runtime-dependent arguments are compared by runtime object identity (`quote` / `lift`). |
| `typealias` | A transparent name for the target type; introduces **no** new identity. |
| `newtype` | Introduces a **distinct nominal identity** while preserving the underlying type's direct size, alignment, and valid value encoding. |
| Ordinary pure type-factory call (`F(args)`) | Evaluated under the standard compile-time execution and memoization model; identical semantic calls reuse the same result. |
| Preserved normal-form application (`H<args>`) | Retains its observable head `H` and arguments `args`; the compiler **never** unfolds the body of `H` to simplify or equate the application with another type. |

#### Semantic Domain Equality for Arguments

When comparing arguments of parameterized declarations or normal-form heads, the compiler uses the equality relation of each argument's own semantic domain—not raw source spelling and not transient runtime contents:

- **Runtime-dependent arguments:** Two distinct runtime objects that currently happen to hold equal numeric values do **not** share identity and cannot be substituted for one another in type equality.
- **Compile-time value arguments:** Two compile-time shape expressions with different source spellings (for example, `2 + 2` and `4`, or two expressions proven equal by PTC) denote the same semantic argument and compare equal.

#### Normal-Form Heads Never Unfold

A preserved normal-form application never acquires type equality with one of its arguments merely because its head's body returns that argument. For instance, if `Identity<T>` is a normal-form head whose body returns `T`, `Identity<u32>` is **not** equal to `u32`.

This rule holds transparently through `typealias`: if `typealias MyId = Identity<u32>;`, resolving `MyId` removes only the alias layer and yields `Identity<u32>`, never `u32`. Alias transparency eliminates only the alias itself.

#### Tuples Follow the General Normal-Form Rule

Tuple types have no special-case language rule for identity; they obey the exact same normal-form head mechanism as user-defined heads. `Tuple` is bound centrally in the built-in layer as:

```flurry
pub const Tuple: pure comptime fn<...Es: meta.List<Type>> -> Type = .Tuple'builtin;
```

Accordingly:

- `Tuple<u32, bool>` collects its element types into a normal compile-time `meta.List<Type>` argument and retains `Tuple` as its normal-form head.
- Internal compiler views used for field projection (`.0`, `.1`), pattern destructuring, and memory layout do **not** replace `Tuple`'s nominal/normal-form identity, nor may the compiler establish type equalities by unfolding `Tuple` or inventing synthetic body equations.
- **Parentheses do not construct tuple types**, even when the surrounding context expects a `Type`:
  - `(u32, bool)` is a **tuple value** containing two `Type` values, **not** a substitute for `Tuple<u32, bool>`.
  - A single-element tuple type is written `Tuple<u32>`; the empty tuple type is written `Tuple<>`.
  - `(u32)` is parenthesized grouping; `(u32,)` and `()` are tuple values.
  - Constructing and pattern-matching tuple *values* continues to use parentheses (`(1, true)`).

#### Ordinary Type Factories Are Compared by Result, Not by Call Syntax

Ordinary compile-time type factories (`F(x)`) are compared by their evaluated result:

- Two different factories (or the same factory called with different inputs) may evaluate to the exact same type.
- Therefore, the compiler must **never** conclude `F(A) != G(B)` merely because `F` and `G` have different names, nor conclude `A == B` merely because `F(A) == F(B)` (non-injective factories are legal).
- Because ordinary calls evaluate to their results, their result-based equality never justifies unfolding a normal-form head application (`H<x>`).

#### `for<parameter*> expr` Type Shorthand

`for<parameter*> expr` is syntactic shorthand for a pure compile-time function type/expression mapping parameters to a result. Its application and type relations strictly follow the corresponding pure compile-time function and normal-form rules; this shorthand does **not** introduce a separate runtime polymorphism or dynamic dispatch delivery mechanism.

### Five Distinct Type Relations

Flurry separates five relations that are frequently conflated in informal discussions. Satisfying one relation never automatically grants the consequences of another:

| Relation | What It Answers | What It Does **Not** Automatically Grant |
|---|---|---|
| **Equality (`==`)** | Do these two terms denote the exact same semantic type? | An arbitrary user-defined conversion routine between unrelated types |
| **Matching** | Does a scrutinee type satisfy a type pattern, and what bindings does it produce? | A general inverse function for arbitrary type factories |
| **Compatibility** | Can the current check accept this type description (e.g., involving `Any`)? | Type equality, transitivity across distinct concrete types, or identical layout |
| **Subtyping (`<:`)** | Does the source satisfy a formally defined directional acceptance relation toward the target? | Automatic covariance across every type constructor or container |
| **Conversion** | How is a value of the source type transformed or re-tagged to meet the target requirement? | Source/target equality, or preservation of original storage identity |

Two concrete non-implications illustrate why this separation is mandatory:

1. **Compatibility is not transitive:** `Any` is compatible with `u32`, and `Any` is compatible with `str`, yet `u32` and `str` are neither equal nor compatible with each other.
2. **Structural inclusion does not substitute across domains:** Having a superset of struct fields, a subset of an error row, or satisfying a trait's member requirements are three separate contracts that cannot be interchanged.

## Common Examples

### Nominal Structs, `typealias`, and `newtype`

The following program demonstrates how independent structs, aliases, and newtypes behave across function boundaries:

```flurry
struct UserId {
    value: u32,
}

struct OrderId {
    value: u32,
}

typealias CustomerId = UserId;
newtype ArchivedUserId = UserId;

fn show_user(id: UserId) {
    println("user {}", id.value);
}

test {
    let customer = CustomerId { value: 7 };
    show_user(customer);

    let archived = (UserId { value: 8 }).as(ArchivedUserId);
    show_user(archived.as(UserId));
}
```

Output: `user 7`, then `user 8`.

- `CustomerId` is a `typealias` for `UserId`, so a value constructed through `CustomerId` directly satisfies `show_user`.
- `ArchivedUserId` is a `newtype`, so passing it to `show_user` requires an explicit `.as(UserId)` conversion.
- Passing `OrderId { value: 7 }` directly to `show_user` is a static type error, despite having the exact same `value: u32` field layout.

### Pure Type Factories and Compile-Time Identity Assertions

Pure compile-time factories reuse memoized results for semantically equal inputs, which can be verified directly inside a `comptime` block:

```flurry
pure comptime fn PairOf(T: Type) -> Type {
    struct Pair {
        first: T,
        second: T,
    }

    Pair
}

typealias FirstPair = PairOf(u32);
typealias SecondPair = PairOf(u32);
typealias FloatPair = PairOf(f32);

comptime {
    assumes FirstPair == SecondPair;
    assumes FirstPair != FloatPair;
    assumes CustomerId == UserId;
    assumes ArchivedUserId != UserId;
}

test {
    let pair: SecondPair = FirstPair { first: 4, second: 6 };
    println("pair: {}, {}", pair.first, pair.second);
}
```

Because `PairOf(u32)` is pure and memoized, `FirstPair` and `SecondPair` denote the exact same nominal `Pair` instance, so assigning a `FirstPair` value to a `SecondPair` binding succeeds without conversion. `PairOf(f32)` receives a distinct semantic argument and produces a distinct type.

### Non-Injective Type Factories

Type factories are not required to be injective with respect to their inputs:

```flurry
pure comptime fn StorageFor(T: Type) -> Type {
    u32
}

comptime {
    assumes StorageFor(i32) == StorageFor(f32);
}
```

Both `StorageFor(i32)` and `StorageFor(f32)` evaluate to `u32`. Inverting `StorageFor(i32) == StorageFor(f32)` to deduce `i32 == f32` would be unsound. When a program genuinely needs to observe and extract type arguments from a constructed type, it must use a preserved normal-form head and [Type Patterns](type-patterns.md).

### Tuple Type vs. Tuple Value of Types

Parentheses form tuple values; `Tuple<...>` forms tuple types:

```flurry
-- Valid: `Tuple<u32, bool>` is a type (a value of type `Type`).
typealias FlaggedCount = Tuple<u32, bool>;

-- Valid: `(u32, bool)` is a runtime/comptime tuple value of type `Tuple<Type, Type>`.
const TwoTypes: Tuple<Type, Type> = (u32, bool);

-- Rejected: `(u32, bool)` is a value of type `Tuple<Type, Type>`, not a `Type`.
-- fn bad(x: (u32, bool)) {} -- Compile error!
```

### Preserved Normal-Form Head Does Not Unfold

```flurry
pure comptime fn Wrapped<T: Type> -> Type {
    T
}

typealias WrappedU32 = Wrapped<u32>;

comptime {
    -- `Wrapped<u32>` preserves the normal-form head `Wrapped` and does NOT unfold to `u32`.
    assumes WrappedU32 == Wrapped<u32>;
    assumes WrappedU32 != u32;
}
```

Compare ordinary pure type factories (`expr(...)`) against preserved normal-form heads (`expr<...>`) side by side:

| Property | Ordinary Pure Factory (`F(x)`) | Preserved Normal-Form Head (`H<x>`) |
|---|---|---|
| **Equality strategy** | Compared by evaluated result | Compared by head identity `H` and semantic arguments `x` |
| **Body unfolding during equality** | Evaluates body (memoized) to obtain result | **Never** unfolds body to establish type equality |
| **Injectivity** | May be non-injective (`StorageFor(i32) == StorageFor(f32)`) | Head preserves arguments; pattern matching can observe `x` directly |
| **Transparency through `typealias`** | Alias resolves to evaluated result | Alias resolves to `H<x>`, preserving head `H` |

### `for<parameter*> expr` Shorthand Follows Pure Comptime Function Rules

`for<parameter*> expr` provides concise notation for a pure compile-time function mapping parameters to a result type without introducing a separate runtime polymorphism mechanism:

```flurry
typealias PairBuilder = for<T: Type> Tuple<T, T>;

comptime {
    assumes PairBuilder<u32> == PairBuilder<u32>;
    assumes PairBuilder<u32> != PairBuilder<i32>;
}
```

Applications of `PairBuilder` follow the exact same pure compile-time function and normal-form identity laws as explicitly declared functions.

### Non-Transitivity of `Any` Compatibility

Because compatibility is distinct from equality, two concrete types that are both compatible with `Any` never become equal or compatible with each other:

```flurry
fn accept_any(value: Any) -> bool {
    true
}

fn check_distinct_types() {
    -- Both `u32` and `bool` are individually compatible with `Any`:
    let a = accept_any(42u32);
    let b = accept_any(true);

    -- Rejected: compatibility with `Any` does NOT make `u32` and `bool` equal or interchangeable.
    -- let bad: u32 = true; -- Compile error!
}
```

### Identity Comparison Decision Matrix

The table below summarizes how the equality checker resolves pairs of type terms across all six identity sources:

| Left Term | Right Term | Comparison Rule | Result |
|---|---|---|---|
| `typealias A = T` | `T` | Unwrap alias `A` to `T`, then compare `T == T` | Equal (`True`) |
| `newtype N = T` | `T` | Compare nominal declaration identities (`N` vs. `T`) | Distinct (`False`), despite identical layout |
| `struct A { x: u32 }` | `struct B { x: u32 }` | Compare nominal declaration identities (`A` vs. `B`) | Distinct (`False`) |
| `PairOf(2 + 2)` | `PairOf(4)` | Evaluate pure factory with semantically equal compile-time inputs | Equal (`True`) via memoized result |
| `Identity<u32>` | `u32` | Preserved normal-form head `Identity` never unfolds | Distinct (`False`) |
| `NodeIndex<a.ref>` | `NodeIndex<b.ref>` | Compare runtime dependency identity (`a.ref` vs. `b.ref`) | Distinct (`False`) unless proven identical runtime object |
| `StorageFor(i32)` | `StorageFor(f32)` | Evaluate ordinary pure factory (`u32 == u32`) | Equal (`True`), does **not** imply `i32 == f32` |
| Symbolic `T` | Symbolic `U` | Query PTC; without equality/inequality proof, leave pending | `Unknown` (never assumed distinct from hash mismatch) |

## Key Differences from Rust, Zig, C, and C++

- **Rust and C++ aliases:** Rust `type` aliases and C++ `using` aliases create transparent names for existing types, closely matching Flurry's `typealias`. Creating an isolated nominal interface requires a separate declaration; Flurry's `newtype` provides nominal separation while formally guaranteeing direct underlying representation. See [Rust Reference: Type Aliases](https://doc.rust-lang.org/reference/items/type-aliases.html) and [C++ Draft: Alias Declarations](https://eel.is/c++draft/temp.alias).
- **C `typedef`:** C's `typedef` introduces an alias rather than a distinct wrapper type, matching `typealias` rather than `newtype`.
- **Zig computed types:** Zig's compile-time type-returning functions resemble Flurry's ordinary pure type factories (`F(args)`). Neither C nor Zig has an equivalent to Flurry's preserved normal-form heads (`H<args>`) and their non-unfolding matching discipline. See [Type System Overview: Key Differences](index.md#key-differences-from-rust-zig-c-and-c).

## Runtime Implementation Guide

Nominal identity is a compile-time interface separation tool; it does **not** require tagging runtime values with runtime type numbers.

Because `newtype` guarantees direct underlying representation, code generation may reuse the exact byte layout, calling-convention register class, and value encoding of the underlying type. However, method entry points, trait implementations, and resource operations (`Drop`, `Clone`, etc.) for the `newtype` remain resolved independently against the `newtype`'s nominal identity.

When lowering a value across an interface boundary involving a `newtype`, follow this strict order:

1. Check the target interface's nominal requirements.
2. Validate the explicit conversion rule authorizing the transition.
3. Lower to the target delivery representation.

Never erase nominal identity early and attempt to reconstruct interface compatibility from bit width or field layout.

When a program requires a stable concrete type identifier across compilation sessions, packages, or version boundaries—such as error-qualified type tags or future stable binary interfaces—Flurry provides an orthogonal 128-bit Merkle digest (see [Type ID (Unstable)](type_id.md)). That digest is an ABI-level identity and remains completely separate from compile-time semantic type equality.

## Compiler Implementation Guide

Store **semantic identity**, **head-shape provenance**, and **layout representation** as separate data structures:

- Semantic equality lives in the shared equality/equivalence layer.
- Head-shape observations (which normal-form head produced a term) must keep track of the exact subject term and provenance; do **not** blindly propagate head shapes across arbitrary semantic equalities.

Implement type equality comparison in five ordered stages:

1. **Resolve aliases:** Unwrap `typealias` definitions. If the target is a normal-form application (`H<args>`), preserve it intact; if the target is an ordinary pure factory call (`F(args)`), evaluate or retrieve its valid memoized result.
2. **Compare nominal declarations:** For nominal items (`struct`, `enum`, `union`, `newtype`, and nominal normal-form heads), compare declaration identity first, then compare semantic arguments pairwise in their respective domains.
3. **Apply constructor laws:** For built-in type constructors with formal equational laws (such as error/effect rows or function types), apply their defined equivalences. Invert argument equality **only** for constructors proven free and injective.
4. **Query PTC or resume evaluation:** For remaining symbolic terms, request a proof from PTC or resume evaluation of reducible ordinary calls when the current stage allows it. Never unfold a normal-form head's body to establish equality.
5. **Preserve undecidable results:** When equality cannot be proved, leave the goal `Unknown` (pending); assert `!=` **only** when concrete refutation evidence exists (such as distinct nominal declaration identities or disjoint constructors).

**Hashing and recursion safeguards:**

- **Structural hashes are indexing accelerators, never equality proofs:** Terms containing symbolic parameters must never be permanently declared unequal solely because their current hash keys differ.
- **Visited-pair recursion guards:** Recursive type comparisons must track visited `(left, right)` pairs to guarantee termination on cyclic definitions (for example, comparing two pointer-recursive structs `struct ListA { next: ?*ListA }` and `struct ListB { next: ?*ListB }`). Encountering a previously visited pair prevents infinite recursion; for nominal declarations, declaration identity is still checked up front (`ListA != ListB`), and revisiting a pair is treated coinductively only where the governing type construct's semantics permit—never as an unconditional shortcut to equality.
- **No synthetic special cases for built-in heads:** Built-in normal-form heads such as `Tuple` and `Array` follow the exact same equality, head-preservation, and argument-domain comparison rules as user-defined `pure comptime fn<...> -> Type` heads. Compiler layout or field-projection views over `Tuple` never bypass normal-form identity or invent synthetic body equalities.

### Summary of Five Separate Relations in Implementation

| Compiler Query | Return Type | Must Never Be Collapsed Into |
|---|---|---|
| `types_equal(A, B)` | `True` / `False` / `Unknown` | Compatibility or layout size equality |
| `match_type_pattern(scrutinee, pat)` | `(Status, Bindings, Provenance, Residuals)` | General factory inversion |
| `is_compatible(A, B)` | `Compatible` / `Incompatible` / `Unknown` | Transitive equality |
| `is_subtype(Sub, Super)` | `(SubtypingStatus, CoercionPlan)` | Unconditional constructor covariance |
| `plan_conversion(Src, Dst)` | Explicit conversion/cast sequence | Equality or storage-identity preservation |
