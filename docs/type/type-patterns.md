# Type Patterns

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/type/type-patterns.md)

## Overview

Type patterns inspect the **observable shape** of a type at compile time and introduce the extracted bindings and structural facts into the matched branch. They allow compile-time functions, generic abstractions, and refinement predicates to branch on preserved normal-form heads (such as `Array<Element, len>`, `Tuple<...>`, or user-defined normal-form heads) and extract their type and value arguments cleanly.

A fundamental boundary separates **pattern matching** from **function inversion**: matching inspects structure that a type explicitly exposes; it never attempts to invert an arbitrary type factory. If a pure compile-time function computes and returns a concrete struct or primitive type, matching the result cannot recover inputs that the function discarded.

## Syntax

The productions specific to type patterns are listed below. For general value pattern syntax, guards, `as` bindings, `and`/`or` combinators, and exhaustiveness rules, see [Pattern Matching](../control-flow/pattern-matching/index.md).

```text
bool_matches                        -> expr matches pattern
normal_form_head_application_pattern -> expr<type_pattern_argument*>
type_pattern_argument               -> id: pattern
                                     | type_pattern_expression
                                     | pattern
type_pattern_binding                -> id
type_pattern_expression             -> 'id
```

Pay close attention to the lexical distinction inside `type_pattern_argument`:

- A bare identifier `id` introduces a **fresh pattern binding** for that argument position.
- A single-quoted identifier `'id` is a **type pattern expression** that references an existing binding from the enclosing scope and compares the matched argument against its value. It is **not** a cross-stage `quote` expression and **not** a pattern back-reference.
- `id: pattern` matches a **named parameter** of the normal-form head by declaration name.

## Formal Definition

### Scrutinees and Observable Normal-Form Heads

In Flurry, any `Type` expression may serve as a pattern scrutinee (inside `match`, `inline if ... is ...`, `matches`, or destructuring `let`).

When a pattern matches a normal-form head application `H<args>`:

1. **The head may be an arbitrary expression** that evaluates to a normal-form head identity.
2. **Matching requires observable head preservation:** The scrutinee must carry `H` as its preserved normal-form head. Mere semantic equality between the evaluated result of another computation and `H<...>` is **not** sufficient when the scrutinee does not expose `H`'s head shape.
3. **Normal-form heads remain opaque:** Matching never unfolds a normal-form head's body to force a match against the body's return type.

### Effects of Success, Failure, and Unknown Outcomes

| Match Outcome | Bindings Introduced | Structural & Relational Facts | Behavior |
|---|---|---|---|
| **Success** | All pattern bindings become live strictly inside the matched arm's scope | Structural shape, head arguments, and equality/refinement facts enter the arm's fact environment | Branch body is checked and executed with these facts |
| **Failure** | None; bindings from failed guards or partial sub-patterns never leak to subsequent arms | Negation facts apply only where formally warranted (closed/disjoint shapes) | Control proceeds to the next arm with a fresh candidate environment |
| **Unknown** | None until resolved | Neither matched nor disproved | Rejected at sites requiring an immediate decision; deferred with its dependencies where deferral is permitted |

Notice the key discipline on partial information:

- **Ordinary pure factories:** Evaluated by result. Result equality never implies input equality, and two distinct factories can yield the same type (see [Type Identity](type-identity.md)).
- **Classification facts are minimal:** Knowing a type's general category (e.g., "is a tuple") does not grant length or element types.
- **Open rows are open:** Observing one label in an open error or effect row never refutes the presence of other labels.
- **Prerequisites apply per observation:** Every nested observation must satisfy its own preconditions.
- **`Unknown` is not mismatch:** A symbolic scrutinee whose head is not yet known does not automatically fall through to `_` at a decision point unless deferral rules permit postponing the match until instantiation.

### Dependent Domain Propagation Inside Normal-Form Patterns

When a normal-form head declares later parameters whose types depend on earlier parameters (for example, `pure comptime fn Box<T, value: T> -> Type` or `pure comptime fn Packet<enabled: bool, value: Config<enabled>> -> Type`), Flurry allows earlier pattern evidence within the **same candidate arm** to determine the type domain of subsequent pattern parameters.

Evidence for a dependent later parameter may come from four verified intra-candidate sources:

| Source of Dependent Parameter Evidence | Valid? | Boundary / Restriction |
|---|---|---|
| **Constant Type or unique-value pattern** (e.g., `'Bool`, `true`, exact integer constant, `'T`) | Yes | Floating-point constant patterns are **excluded** because floating-point equality does not guarantee a unique bit representation for retained value identity. |
| **`as` bindings, `and` chains, and consistent `or` branches** (e.g., `('Bool as Kind)`, `(Kind and Kind is 'T)`, `('Bool or 'Bool)`) | Yes | `or` branches with *different* types/values (`('Bool or 'u32)`) do **not** establish a unique domain. A guard like `(_ if Bool == Bool)` does not constrain the scrutinee's identity and provides no evidence. An `and` sub-pattern that inspects an unrelated expression (`Kind and Bool is 'Bool`) provides no evidence for `Kind`. |
| **Statically known scrutinee normal-form application** (e.g., matching `Box<bool, true>` directly) | Yes | Bounded by an inspection budget; preserves the original execution plan without invoking factories or unfolding normal-form heads. `Identity<Box<bool, true>>` is opaque and does **not** reveal `Box`'s arguments. |
| **Tuple structural view** (e.g., matching `Tuple<Box<bool, true>, bool>` with `(Box<Kind, contents>, _)`) | Yes | Reads only the `Tuple` protocol's element view while preserving the `Tuple` head. Arity mismatch prevents partial elements from acting as valid context; unrelated factories' return bodies never act as tuple views. |

#### Boundaries on Dependent Pattern Propagation

- **Candidate-local scope:** Evidence established while matching one arm is never added to the global solver environment and never leaks to subsequent arms if a guard or later sub-pattern fails.
- **Arbitrary dynamic `Type` bindings:** When scrutinizing an opaque unknown `T: Type`, a bare binding in `Box<Kind, contents>` does not yet form `contents`'s dependent domain from an arbitrary dynamically bound `Kind`; uncovered dependent patterns report explicit diagnostics rather than guessing.
- **No silent tracking across rewrites:** If an intermediate computation or guard rewrites a binding inside a chained pattern, the checker does not speculate about equality between the original and rewritten values.
- **Construction of dependent normal-form applications:** Positional arguments, late named arguments, and default arguments use sort-preserving dependent substitution (preserving `Type` vs. value sorts). Value-producing argument expressions evaluate **once** in source evaluation order; substitution never invokes the normal-form head's body. Any mismatch between a value argument and its corresponding nominal instance (e.g., passing `Config<false>` where `Config<true>` is required) is rejected.

## Common Examples

### Matching an Array Normal-Form Head and Binding Its Length

Because `Array` preserves its normal-form head, a type pattern can check the element type against an existing type (`'u32`) while binding the length parameter (`length`):

```flurry
pure comptime fn word_array_length(T: Type) -> ?usize {
    inline if T is do {
        Array<'u32, length> => length,
        _ => null,
    }
}

test {
    let accepted = word_array_length(Array<u32, 4>);
    let rejected = word_array_length(Array<f32, 4>);

    accepted match {
        length? => println("word count: {}", length),
        null => println("not a word array"),
    }

    rejected match {
        length? => println("word count: {}", length),
        null => println("not a word array"),
    }
}
```

Output: `word count: 4`, then `not a word array`.

Notice the critical role of `'`:

- `length` (unquoted) introduces a new local binding receiving the array's length (`4`).
- `'u32` (quoted) references the outer type `u32` and requires the matched element type to equal `u32`.
- If written `Array<Element, length>` without `'`, **both** positions would introduce fresh bindings, so `Element` would match *any* element type rather than checking against a pre-existing type.

### Matching Against a Parameterized Expected Element Type

The single-quoted form works equally well with local parameters or compile-time variables:

```flurry
pure comptime fn array_length_of(T: Type, Expected: Type) -> ?usize {
    inline if T is do {
        Array<'Expected, length> => length,
        _ => null,
    }
}

test {
    array_length_of(Array<f32, 8>, f32) match {
        length? => println("sample count: {}", length),
        null => println("element type differs"),
    }
}
```

Output: `sample count: 8`. Here `'Expected` compares against the `Expected` parameter rather than introducing a shadowing binding named `Expected`.

Contrast this with the non-injective factory `StorageFor` in [Type Identity](type-identity.md#common-examples): because `StorageFor` evaluates directly to `u32` and discards its input, no type pattern can recover its input from `u32`.

### Dependent Parameter Domain from a Constant Type Pattern

A successful constant type pattern supplies the domain for subsequent dependent parameters of the same normal-form head:

```flurry
typealias Bool = bool;
pure comptime fn Box<T, value: T> -> Type { T }

comptime fn Contents(value: Type) -> Bool {
    value match {
        Box<('Bool as Kind), contents> => Kind == Bool and contents,
        _ => false,
    }
}
```

Once the first parameter matches `'Bool`, the second parameter `contents` is checked with type `Bool`. Both `as` bindings and guards preserve this evidence, while a failing guard cleanly aborts the candidate arm. Using `('Bool or 'Bool)` works because all branches agree on `Bool`; `('Bool or 'u32)` fails to determine a unique domain, and `Identity<Bool>` remains opaque and does not collapse to `Bool`.

### Chained Patterns Observing the Same Binding

Chained `and` patterns retain evidence established on the left (such as `('Bool and condition is true)`), and can first bind a type and immediately refine that same binding:

```flurry
comptime fn ContentsOr(value: Type, fallback: T) -> T where T {
    value match {
        Box<(Kind and Kind is 'T), contents> => contents,
        _ => fallback,
    }
}
```

Here `Kind is 'T` constrains the exact `Kind` binding introduced on the left, authorizing `contents` to be checked as `T`. By contrast, `Kind and Bool is 'Bool` inspects a different expression and supplies no evidence for `Kind`. If the right half of the `and` fails, the entire arm fails and the next arm starts fresh.

### Direct Domain Recovery from a Statically Known Scrutinee

When the scrutinee expression itself exposes a statically known normal-form head and arguments, later pattern fields can directly inherit their domains without repeating a constant type pattern:

```flurry
comptime fn KnownContents() -> bool {
    Box<bool, true> match {
        Box<Kind, contents> => Kind == bool and contents,
        _ => false,
    }
}
```

Here `contents` is checked as `bool` directly from the scrutinee `Box<bool, true>`. The same mechanism applies to nested heads, destructuring `let`, and new scrutinees inside chained patterns; named arguments map to their declared parameters regardless of written order. Because normal-form heads never unfold, matching `Identity<Box<bool, true>>` does **not** expose `Box`'s arguments.

### Tuple Type Pattern Propagation

Matching a `Tuple<...>` type propagates known element types into nested patterns:

```flurry
pure comptime fn Wrap<T> -> Type { T }

comptime fn NestedContents() -> bool {
    Wrap<Tuple<Box<bool, true>, bool>> match {
        Wrap<(Box<Kind, contents>, _)> => Kind == bool and contents,
        _ => false,
    }
}
```

Here the scrutinee constructs a tuple *type* explicitly using `Tuple<Box<bool, true>, bool>` (writing parentheses `(Box<bool, true>, bool)` would construct a tuple *value* of two `Type`s, which is not a valid `Type` argument to `Wrap`). Inside the pattern, parentheses inspect the `Tuple` element view while preserving the `Tuple` head, propagating `Box<bool, true>` to the nested `Box<Kind, contents>` pattern.

### Value Parameters Driving Subsequent Nominal Parameter Types

An earlier value parameter in a normal-form head can determine a later parameterized nominal type:

```flurry
struct Config where enabled: bool {
    flag: bool,
}

pure comptime fn Packet<enabled: bool, value: Config<enabled>> -> Type {
    bool
}

comptime fn inspect(input: Type) -> bool {
    input match {
        Packet<true, item> => item.flag,
        _ => false,
    }
}
```

Matching `true` for `enabled` establishes that `item` has type `Config<true>`, allowing `item.flag` to be checked safely. Exact integer constants, whole-pattern aliases, and consistent `or` patterns work identically; inconsistent `or` branches and floating-point constants do not establish a unique retained value identity.

### Rejected Patterns: Invalid Dependent Domain Sources

The following cases illustrate the exact soundness boundaries where an earlier sub-pattern does **not** establish a unique domain for a later dependent parameter:

```flurry
-- 1. Inconsistent `or` pattern: `Bool` vs. `u32` provides no unique type for `contents`.
comptime fn bad_or(value: Type) -> bool {
    value match {
        -- Compile error: `('Bool or 'u32)` does not determine a single domain for `contents`.
        Box<('Bool or 'u32), contents> => true,
        _ => false,
    }
}

-- 2. Guard does not constrain the scrutinee's identity:
comptime fn bad_guard(value: Type) -> bool {
    value match {
        -- Compile error: `Bool == Bool` is tautological and does not prove the first argument is `Bool`.
        Box<(_ if Bool == Bool), contents> => contents,
        _ => false,
    }
}

-- 3. Unrelated `and` sub-pattern inspects a different expression:
comptime fn bad_and(value: Type) -> bool {
    value match {
        -- Compile error: `Bool is 'Bool` does not constrain `Kind`.
        Box<(Kind and Bool is 'Bool), contents> => contents,
        _ => false,
    }
}

-- 4. Floating-point constant cannot determine a unique retained value identity:
struct FloatTagged where scale: f64 {
    raw: u32,
}
pure comptime fn ScaleBox<scale: f64, item: FloatTagged<scale>> -> Type { bool }

comptime fn bad_float(value: Type) -> bool {
    value match {
        -- Compile error: floating-point equality does not guarantee a unique bit representation
        -- (e.g., `+0.0` vs `-0.0`), so `0.0` cannot supply a retained value identity for `item`.
        ScaleBox<0.0, item> => item.raw == 0,
        _ => false,
    }
}
```

### Rejected Example: Attempting to Match Through an Opaque Normal-Form Head

```flurry
pure comptime fn Identity<T: Type> -> Type {
    T
}

comptime fn opaque_head_check() -> bool {
    -- `Identity<Box<bool, true>>` preserves `Identity` as its normal-form head.
    -- Matching against `Box<Kind, contents>` does NOT unfold `Identity`:
    -- the `Box` arm does not match, so control falls through to `_ => false`.
    Identity<Box<bool, true>> match {
        Box<Kind, contents> => true,
        _ => false,
    }
}
```

## Candidate Bindings in Parameter Patterns

Later parameter patterns inside a normal-form head pattern may reference bindings introduced by earlier parameter patterns—for instance, inside a guard:

```flurry
pure comptime fn Pair<Left, Right> -> Type { Left }

comptime fn Same(value: Type) -> bool {
    value match {
        Pair<A, (B if A == B)> => true,
        _ => false,
    }
}
```

This compares the two preserved arguments stored in `Pair`'s normal form without ever calling `Pair`'s body. Value parameters and nested normal-form patterns obey the same rule. If the guard `A == B` evaluates to `false`, `A` and `B` do not escape into subsequent match arms.

### Dual-Order Rule for Named Parameter Patterns

Two distinct orders govern visibility and evaluation inside a normal-form parameter pattern:

1. **Lexical visibility order:** Names become lexically visible in **source-written order** (left to right as written in the pattern).
2. **Matching execution order:** Sub-patterns are matched in **parameter declaration order** (as declared on the normal-form head).

Named parameter patterns (`id: pattern`) may reorder arguments relative to the head's declaration, but any binding referenced inside a guard must already be established in **both** orders. Referencing a parameter that has not yet been matched in declaration order—even if written earlier in source—is rejected. Reordering named parameter patterns never alters the underlying matching order.

| Pattern Writing (`Pair<Left, Right>`) | Lexical Order | Declaration Match Order | Valid? | Reason |
|---|---|---|---|---|
| `Pair<A, (B if A == B)>` | `A` before `B` | `Left` (`A`) before `Right` (`B`) | **Yes** | `A` is established in both orders before the guard |
| `Pair<Left: A, Right: (B if A == B)>` | `A` before `B` | `Left` (`A`) before `Right` (`B`) | **Yes** | Named order matches declaration order |
| `Pair<Right: B, Left: (A if A == B)>` | `B` before `A` | `Left` (`A`) before `Right` (`B`) | **No (rejected)** | `B` has **not yet matched** in declaration order when `Left`'s guard runs |
| `Pair<Right: (B if A == B), Left: A>` | `B` before `A` | `Left` (`A`) before `Right` (`B`) | **No (rejected)** | `A` is **not yet lexically visible** in source order inside `Right`'s guard |

## Key Differences from Rust, Zig, C, and C++

- **C++ partial template specialization:** C++ matches type shapes declaratively across partial specializations to select definitions. Flurry makes type pattern matching an explicit compile-time expression/control-flow construct with scoped bindings, guards, and explicit distinction between preserved normal-form heads and evaluated factories. See [C++ Draft: Partial Specialization](https://eel.is/c++draft/temp.spec.partial).
- **Rust patterns:** Rust's `match` operates on runtime values rather than first-class `Type` values. Flurry reuses the same surface pattern syntax across both runtime values and compile-time types. See [Rust Reference: Patterns](https://doc.rust-lang.org/reference/patterns.html).
- **C and Zig:** C uses explicit runtime tags or external code generation; Zig branches via imperative compile-time reflection (`@typeInfo`). Flurry combines declarative pattern matching on preserved normal-form heads with structural reflection APIs, keeping the two mechanisms strictly separated so factories are never spuriously inverted.

## Runtime Implementation Guide

Compile-time type pattern matching resolves before code generation, selecting the active branch or specialized instance so that **no runtime branch** need remain for purely compile-time type dispatches. Any nested condition that genuinely depends on runtime values continues to lower according to standard runtime control-flow contracts.

## Compiler Implementation Guide

Implement type pattern checking as a six-step pipeline:

1. **Resolve the head expression:** Evaluate or resolve the pattern's normal-form head expression to a concrete head identity.
2. **Partition named vs. positional arguments:** Match `id: pattern` entries against declared parameter names first, then align remaining positional patterns; enforce the dual-order rule for guard references.
3. **Resolve identifiers vs. quoted references:** Treat unquoted `id` as a fresh candidate binding and `'id` as a lookup in the enclosing lexical scope.
4. **Recurse on observable shapes only:** Recurse into sub-patterns using preserved head arguments or protocol-defined structural views (`Tuple`); never unfold normal-form bodies or invert ordinary factories.
5. **Delegate domain checks to theory solvers:** Dispatch type equalities, length constraints, and bit-pattern checks to their corresponding PTC theories.
6. **Commit candidate bindings atomically:** Introduce the arm's bindings and derived facts into the branch body only after the entire pattern and its guards are checked; discard them completely on candidate failure.

Every type pattern result must carry four components: **match status** (`Matched` / `Refuted` / `Unknown`), **bindings**, **head-observation provenance**, and **residual obligations**. Type equalities must never erase head-observation provenance, and hitting a finite expansion or inspection budget must yield `Unknown` (or a budget diagnostic)—never a false claim that the pattern failed to match.

| Result Component | Contents | Invariant |
|---|---|---|
| **Match status** | `Matched`, `Refuted`, or `Unknown` | Budget exhaustion yields `Unknown` or diagnostic—never `Refuted` |
| **Bindings** | Map from freshly bound pattern identifiers to their typed compile-time values/types | Visible strictly inside the winning arm; discarded completely on guard or sub-pattern failure |
| **Head-observation provenance** | Exact normal-form head and scrutinized subject that produced the match | Preserved independently from semantic equality; never transferred across non-injective factories |
| **Residual obligations** | Pending PTC equalities, length checks, or deferred matches under symbolic scrutinees | Retained with scope and dependencies where deferral is legal; rejected where an immediate decision is required |

### Constructing Dependent Normal-Form Applications Safely

When constructing a dependent normal-form application (such as `Packet<enabled, value>` or `Box<T, value>`), elaboration follows four strict evaluation invariants:

1. **Sort-preserving dependent substitution:** Positional arguments, late named arguments (`.id = expr`), and default arguments substitute while strictly preserving `Type` vs. value sorts.
2. **Single source-order evaluation:** Value-producing argument expressions evaluate **once** in source evaluation order, even when later named arguments reorder parameters relative to declaration order.
3. **Zero head-body execution:** Constructing or substituting a normal-form application **never** invokes the normal-form head's body.
4. **Nominal argument consistency:** Passing a value whose nominal instance conflicts with an earlier value argument (for example, `Packet<true, Config<false> { flag: false }>`) is rejected immediately.

### Example: Dependent Normal-Form Construction with Named Arguments

```flurry
struct Config where enabled: bool {
    flag: bool,
}

pure comptime fn Packet<enabled: bool, value: Config<enabled>> -> Type {
    bool
}

-- Valid: named arguments reorder source position; substitution checks `value`
-- against `Config<true>` without calling `Packet`'s body.
typealias GoodPacket = Packet<.value = Config<true> { flag: true }, .enabled = true>;

-- Rejected: `enabled = true` fixes `value`'s domain to `Config<true>`,
-- conflicting with `Config<false> { flag: false }`.
-- typealias BadPacket = Packet<true, Config<false> { flag: false }>;
```

### Partial Information Boundaries in Type Patterns

| Available Knowledge About Scrutinee `T` | Valid Observation | Prohibited Leap |
|---|---|---|
| `T` matches `Array<'u32, len>` | `T` is an `Array` of `u32` with length `len` | Does not unfold `Array` into a raw pointer or struct |
| `Type.predicates.is_tuple(T)` | `T` is classified as a tuple | Does **not** imply tuple length or element types |
| Open error row `ρ` contains `IoErr` | `IoErr` is present in `ρ` | Does **not** refute presence of `ParseErr` in tail |
| Unknown symbolic `T: Type` | Pattern remains `Unknown` | Does **not** treat `Unknown` as mismatch at a mandatory decision point |

### Candidate-Local Isolation on Guard Failure

Whenever a pattern guard evaluates to `false` (or a later sub-pattern fails inside a normal-form head pattern), the compiler rolls back **all** bindings and dependent-domain facts accumulated for that candidate arm before testing the next arm:

- Bindings introduced before the failing guard are never visible in subsequent arms.
- Dependent type domains established by earlier sub-patterns in the failed arm never enter the global PTC solver environment.
- Each subsequent arm begins from the exact pre-match fact environment of the scrutinee.
