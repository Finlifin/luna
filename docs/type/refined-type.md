# Refinement Requirements

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/type/refined-type.md)

## Overview

A type description in Flurry does not need to specify every concrete detail of a type up front. A **refinement** attaches an explicit logical predicate to a type description, stating the properties that must hold whenever a value or type is accepted at that boundary. This enables the compiler to type-check operations—such as structural queries, trait method calls, or bounded compile-time arithmetic—even when the concrete type or value is not yet fully known.

A refinement is purely a **contract on existing entities**:

- It **never** synthesizes new fields, methods, wrapper structs, or runtime metadata boxes.
- It asserts properties that the scrutinized type or value already satisfies.
- Every downstream operation unlocked by a refinement still executes through its normal member resolution, trait implementation, and representation contracts.

Refinement requirements work hand in hand with Flurry's [Propositional Type Constraint (PTC)](propositional-constraints/index.md) system: refinements introduce and require logical facts, while PTC decides which facts follow soundly from the active context.

## Syntax

```text
refinement_type -> refines { expr } expr
requires_clause -> requires expr
ensures_clause  -> ensures expr
bool_matches    -> expr matches pattern
```

Boolean predicates inside refinements and clauses combine formulas with `and`, `or`, `not`, implication (`==>`), and quantifiers (`forall`, `exists`). For the exact binding rules of reflexive names (`Self`, `Itself`, `itself`) inside refinement predicates, see [`Self`, `Itself`, and `itself`](self-reference.md).

## Formal Definition

### Structure of a Refinement

A refinement type `refines { P } Base` consists of two parts:

1. **Base type description (`Base`):** The underlying type domain (which may be a concrete type, a generic parameter, a normal-form application, or `Any`).
2. **Predicate (`P`):** A boolean proposition over the scrutinized entity (bound via `Itself` for the scrutinized type and `itself` for the scrutinized value, according to context).

When checking a value or type against `refines { P } Base`:

1. The compiler binds the local scrutinized entity (`Itself` / `itself`).
2. The compiler checks that the value/type conforms to `Base`.
3. The compiler verifies that `P` is well-defined and holds in the current fact environment.
4. Only **established** facts may be added to the environment to justify downstream operations. Unproven or `Unknown` predicates never grant permission to proceed.

### Preconditions (`requires`) and Postconditions (`ensures`)

`requires` and `ensures` express the two halves of a function or declaration contract:

- **`requires P` (Precondition):** An obligation that the **caller** must prove before invoking the operation, and a fact that the **callee body** may assume holds on entry.
- **`ensures Q` (Postcondition):** A guarantee that the **callee** must establish before returning, and a fact that the **caller** receives after a valid call succeeds.

Two strict soundness rules prevent circular or unchecked assumptions:

1. **No circular self-justification:** A call may **never** use its own not-yet-authorized `ensures` guarantee to prove its own `requires` precondition. The precondition must be established *strictly prior* to accepting the call.
2. **No unchecked user axioms:** A user-authored `ensures` clause is never accepted as an unverified axiom. It must either be proven statically from the definition body or verified through concrete execution in a permitted compile-time stage before being delivered to callers.

### Fact Categories and Independent Prerequisites

Establishing a refinement fact enables only the specific checks that logically follow from it; independent prerequisites remain enforced separately:

| Established Requirement | Checks Enabled | Independent Prerequisites Still Required |
|---|---|---|
| Structural classification (e.g., `is_tuple(Itself)`) | Observations permitted for that classification | Concrete element types, arity, or field presence |
| Field presence and field type | Type-level prerequisite for structural field operations | Module visibility rules and access permissions (`pub` / `private`) |
| Trait instance (`T :- Trait`) | Trait methods, capabilities, and associated items | Valid concrete implementation at instantiation delivery |
| Length and index relations (e.g., `0 <= i and i < len`) | Preconditioned sequence/index operations | Container-specific access and resource contracts |
| Executable predicate (`comptime predicate`) | That specific proposition and its admissible consequences | Full symbolic solving beyond the predicate's admissible theory |

### Member Origin Disambiguation

Sharing a member name does **not** imply sharing a member origin. If two distinct refinement facts or trait bounds both establish a member with the same name (for example, `T :- Reader` and `T :- Cursor` both exposing `next`), the compiler does not silently pick one based on textual order. The caller must disambiguate through an explicit interface view (such as `value.as(Reader).next()`) or a more specific requirement that uniquely determines the origin (see [Member Projection](member-projection.md)).

### Boundary with Program Verification

Refinements specified in this chapter belong to **type-level propositional checking** (PTC). They establish compile-time type capabilities, structural properties, row inclusions, and compile-time integer/value relationships. They do **not** automatically constitute a full program-verification logic over arbitrary runtime heap mutations or aliasing state; runtime memory and state verification belong to the dedicated [Program Verification](../program-verification/design-vision.md) and [Resource Management](../resource-management/contracts-and-verification.md) layers.

## Common Examples

### Refining `Any` with a Structural Classification Predicate

The function below accepts any value whose type satisfies `Type.predicates.is_tuple(Itself)`, regardless of tuple arity or element types:

```flurry
fn accept_tuple(value: refines {
    Type.predicates.is_tuple(Itself)
} Any) -> bool {
    true
}

test {
    println("pair: {}", accept_tuple((1u32, true)));
    println("triple: {}", accept_tuple((1u32, 2u32, 3u32)));
}
```

Both calls succeed and print `true`. Notice the exact scope of what this refinement grants:

- `accept_tuple` requires only the tuple classification; it places no constraint on length or element types.
- Inside `accept_tuple`, the body does **not** gain evidence to index `.0` or `.2`, because tuple length is not established by `is_tuple(Itself)`.
- Calling `accept_tuple(1u32)` fails type checking immediately because `u32` does not satisfy `Type.predicates.is_tuple(Itself)`.

### Chaining `requires` and `ensures` in Compile-Time Arithmetic

Preconditions and postconditions compose into verifiable proof chains across pure compile-time functions:

```flurry
pure comptime fn next_index(index: Integer) -> result: Integer
where ensures result == index + 1
{
    index + 1
}

pure comptime fn checked_index(index: Integer, length: Integer) -> Integer
where requires 0 <= index and index < length
{
    index
}

pure comptime fn next_checked_index(index: Integer, length: Integer) -> Integer
where requires 0 <= index and index + 1 < length
{
    let next = next_index(index);
    checked_index(next, length)
}

test {
    const NEXT: usize = next_checked_index(2, 4).as(usize);
    println("next index: {}", NEXT);
}
```

Output: `next index: 3`.

Walk through the proof obligations step by step:

1. `next_checked_index` enters with the caller-supplied preconditions `0 <= index` and `index + 1 < length`.
2. Calling `next_index(index)` requires no precondition and delivers the verified postcondition `next == index + 1`.
3. Combining `0 <= index`, `index + 1 < length`, and `next == index + 1`, the PTC linear integer arithmetic solver proves `0 <= next` and `next < length`.
4. Those proven facts discharge the `requires` clause of `checked_index(next, length)`.

Because these functions operate on compile-time unbounded mathematical integers (`Integer`), the proof never relies on unsound wrap-around assumptions that could fail under fixed-width machine integer overflow.

### Rejected Example: Unsatisfied Precondition and Circular Reasoning

```flurry
test {
    -- Compile error: `3 + 1 < 4` is false; precondition of `next_checked_index` fails.
    const BAD: usize = next_checked_index(3, 4).as(usize);
}
```

Similarly, a body cannot assume that a downstream call succeeds in order to justify its own precondition:

```flurry
pure comptime fn invalid_chain(index: Integer, length: Integer) -> Integer
where requires 0 <= index
{
    -- Compile error: `index < length` is not established before calling `checked_index`.
    -- The compiler never assumes `checked_index` succeeded to back-prove its input bound.
    checked_index(index, length)
}
```

### Validating Nested Refinements with `Itself` vs. `Self`

Inside an `impl` block, `Self` refers to the enclosing implementing type, while `Itself` inside a `refines { ... }` block binds the locally scrutinized parameter type:

```flurry
struct Wrapper where T {
    inner: T,
}

impl Wrapper<T> where T {
    fn accepts_same_type(
        *self,
        other: refines { Itself == T } Any
    ) -> bool {
        true
    }
}
```

Here, `Itself` denotes the type of `other`, allowing the predicate to relate `other`'s type to the enclosing type parameter `T` without shadowing `Self` (`Wrapper<T>`).

## Key Differences from Rust, Zig, C, and C++

- **Rust trait bounds and C++ constraints:** Rust's `where T: Trait` bounds and C++20 `requires` constraints both gate generic operations on declared capabilities. Flurry generalizes this mechanism through PTC, combining trait bounds with structural type predicates, mathematical integer arithmetic, pattern matches, and error/effect row propositions in one unified contract layer. See [C++ Draft: Constraints](https://eel.is/c++draft/temp.constr) and [Rust Reference: Trait Bounds](https://doc.rust-lang.org/reference/trait-bounds.html).
- **C and Zig:** C expresses preconditions through informal documentation or runtime assertions; Zig allows imperative `comptime` checks inside generic functions during monomorphization. Neither replaces Flurry's definition-site propositional proof rules, where `requires`/`ensures` contracts are checked compositionally before concrete instantiation.

## Runtime Implementation Guide

Static refinement proofs exist purely during compilation and require **no** runtime witness objects, proof tokens, or boxed wrappers.

At the same time, discharging a refinement predicate does **not** eliminate concrete runtime delivery obligations:

- Any runtime environment (`quote` dependencies), trait implementation entry point, or effect handler routing needed by the body's operations must still be delivered according to the standard calling and layout plans.
- **No silent downgrade to runtime checks:** If a static refinement proof fails (or evaluates to `Unknown` at a mandatory proof point), the compiler must reject the program rather than silently inserting a runtime assertion or trap. Runtime validation must be requested explicitly through an appropriate runtime check or contract.

## Compiler Implementation Guide

Process every refinement type and clause through six structured steps:

1. **Classify subject and bind reflexive pronouns:** Determine whether the refinement scrutinizes a type (`Itself`) or a value (`itself`), and create fresh local bindings for the predicate scope.
2. **Check predicate well-formedness:** Type-check the predicate expression itself; if the predicate uses partial observations (such as field queries or indexed access), prove their prerequisites first before accepting the predicate.
3. **Submit admissible formulas to PTC:** Translate the predicate into PTC atoms while preserving fact provenance, symbolic dependencies, and execution stage.
4. **Commit established facts on success:** On paths where verification succeeds, insert the resulting facts into the path environment; any pattern bindings introduced by `matches` predicates become active strictly alongside the proof evidence.
5. **Preserve operation metadata independently:** Record member origins, resolved signatures, and receiver adaptations separately from boolean proof status.
6. **Handle residual obligations by normalization mode:** Under ordinary normalization, reject unproven mandatory predicates immediately; under loose normalization, retain pending obligations with their scope and dependencies and enforce full discharge prior to instantiation delivery.

**Scoping and caching invariants:**

- Nested `refines { ... }` predicates rebind local `Itself`/`itself` for their own target without overwriting or shadowing the enclosing lexical `Self`.
- Proof cache keys must include the **actual scrutinized subject identity**, not just the source text of the predicate: the same predicate text applied to two different parameters or types represents two distinct queries.
