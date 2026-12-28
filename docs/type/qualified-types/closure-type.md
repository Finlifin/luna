# Closure Environment Qualification

**Languages:** English · [简体中文](../../../i18n/zh-CN/docs/type/qualified-types/closure-type.md)

## Introduction

A value sometimes requires an external environment before it can be used or invoked. Flurry's **closure environment qualification** (`%c T`) records that required environment directly in the type, allowing a value to cross lexical scope boundaries while explicitly declaring where its dependencies come from.

This mechanism is inspired by **Contextual Modal Type Theory (CMTT)**: rather than hiding captured state inside an opaque, anonymous compiler-generated struct, the type system tracks explicit context bindings alongside the subject type. Function closures are the most familiar example, yet the same `%c T` qualifier applies uniformly to non-function values—such as runtime-dependent handles or trait objects—that require external runtime objects to operate.

## Syntax

```text
closure_type -> %closure_context expr
closure_context -> expr | { environment_binding* }
environment_binding -> id : expr (= expr)?
fn_type -> pure? comptime? inline? (unsafe | spec | verified)? fn(parameter_type*) (-> expr)?
```

In `%c T`:

- `c` denotes the **environment context** (either an explicit binding block `{ ... }` or a context parameter/expression).
- `T` denotes the **subject type** (which may be a function type or a non-function type).
- Concrete environment bindings can be written `%{name: U = value} T` to record both the binding type `U` and its origin `value` (or `%{name: U} T` when describing the binding type without pinning a local variable initializer, such as in function return types).
- Open/polymorphic environment parameters use `c: Type.vars.Closure`.
- Non-function subjects work identically—for example, `%{space: Space = space} dyn Drop` preserves the external `space` environment required by a dynamically dispatched `Drop` value.

## Formal Specification

### Subject Types and Canonical Context Normalization

1. **General subject applicability**: `%c T` may qualify both function types and general non-function types.
2. **At most one normalized closure context**: A canonicalized subject carries at most a single `Closure` context qualifier. When multiple environments must be combined, their contexts are composed explicitly rather than stacking duplicate `%c1 %c2 T` qualifiers as an implicit row union.
3. **Empty context elimination**: Qualifying a type with an empty environment is equal to the unqualified subject type:
   - `%{ } T == T`
   - For functions, a closure that captures no environment integrates directly with the corresponding plain `fn(...) -> ...` type.
   - Empty-context elimination holds equally for non-function subjects.
4. **No implicit non-empty capture in plain `fn` targets**: A plain `fn(...) -> ...` target type does **not** implicitly accept a closure with a non-empty capture environment. Interfaces that accept capturing closures must retain `%c` explicitly (for example, `%c fn(u32) -> u32 where c: Type.vars.Closure`).

### Capture, Resource Semantics, and `impl` Eligibility

- **Value capture by default**: Closures capture referenced bindings by value—copying `Copy` values and moving non-`Copy` values. Rules for independent field capture, post-call moved state, and cleanup are defined in [Lambdas](../../functions/lambdas.md) and [Closure Environments](../../functions/closure-environments.md).
- **No user `impl` on closure-qualified types**: Closure-qualified types are **not** eligible as the subject of user-defined `impl` blocks. Blanket generic `impl` blocks cannot bypass this eligibility restriction. Calling a closure and other core operations are provided by built-in language rules.
- **Ordered context, not an unordered row**: A closure context records ordered bindings and their inter-binding dependencies—it is **not** an `error` or `effect` row. Type equivalence preserves valid dependency-respecting declaration order and never automatically equates arbitrary permutations of environment bindings.

### Structural Equivalence vs. Nominal Closure Identity

Flurry defines closure type equivalence structurally over the subject type and context bindings rather than creating a unique anonymous nominal type per lambda expression:

| Comparison Aspect | Normative Equivalence Rule |
|---|---|
| **Local binding renaming (α-equivalence)** | Consistently renaming local environment binding names (while updating references within the context and subject) preserves type equality |
| **External runtime identity** | An external runtime-dependent identity pinned in a binding is *not* an α-renamable local variable; two bindings referencing distinct external identities are compared by identity equality |
| **Function body text** | Distinct lambda bodies do **not** by themselves produce distinct closure types |
| **Ordinary captured values** | Two closures capturing different ordinary runtime values (e.g., `10u32` vs. `20u32`) of the same non-dependent type share the same closure type |
| **Type-level dependencies** | Whenever a captured binding participates in type-level dependency (e.g., a runtime-dependent index or comptime parameter), that dependency **must** be compared during type equivalence |
| **Equivalence vs. physical layout** | Type equivalence is decoupled from storage layout: compliant lowering may share or elide redundant environment slots, but capturing a reference/handle never automatically extends the lifetime of the referenced external object |

### Stage Boundary with Quoted Code

Closure environment qualification (`%c T`) and contextual code quotation in CMTT govern distinct semantic objects:

- α-equivalence on closure contexts does **not** authorize arbitrary staging substitutions on quoted code.
- A quoted code descriptor is never silently treated as an already-executed runtime closure value.

## Examples

### Distinct Captured Values Sharing the Same Closure Type

In the following example, two closures capture different runtime offsets (`10` and `20`), yet both have the same subject signature (`fn(u32) -> u32`) and structurally equivalent environment shape:

```flurry
fn show_offsets(first_offset: u32, second_offset: u32) {
    let first = |value: u32| -> u32 value + first_offset;
    let second = |value: u32| -> u32 value + second_offset;

    println("first: {}", first(5));
    println("second: {}", second(5));
}

test {
    show_offsets(10, 20);
}
```

Output:

```text
first: 15
second: 25
```

Both closures take a `u32` and return a `u32`, while carrying a single `u32` offset in their environment. The environment type specifies how the offset is delivered; `10` and `20` remain distinct runtime values inside each closure instance.

### Different Lambda Bodies Without Unique Nominal Identity

Changing the computation inside the lambda body does not invent a fresh nominal closure type:

```flurry
fn compare_operations(offset: u32) {
    let add_offset = |value: u32| -> u32 value + offset;
    let keep_larger = |value: u32| -> u32 {
        if value < offset {
            offset
        } else {
            value
        }
    }

    println("sum: {}", add_offset(5));
    println("larger: {}", keep_larger(5));
}

test {
    compare_operations(10);
}
```

Output:

```text
sum: 15
larger: 10
```

Because both lambdas share the same subject signature (`fn(u32) -> u32`) and environment binding (`offset: u32`), they share the same closure type—even though their runtime behaviors differ. Sharing a type never collapses two distinct function bodies into the same runtime implementation.

### Explicit Closure Return Type and Polymorphic Closure Parameter

When passing closures across function boundaries, plain `fn` accepts only non-capturing functions, whereas `%c fn` accepts arbitrary environments:

```flurry
fn make_adder(offset: u32) -> %{offset: u32} fn(u32) -> u32 {
    |value: u32| -> u32 value + offset
}

fn apply_twice(f: %c fn(u32) -> u32, x: u32) -> u32
where c: Type.vars.Closure
{
    f(f(x))
}

fn plain_double(x: u32) -> u32 {
    x * 2
}

test {
    let add3 = make_adder(3);
    println("capturing: {}", apply_twice(add3, 4));
    println("non-capturing: {}", apply_twice(plain_double, 4));
}
```

Output:

```text
capturing: 10
non-capturing: 16
```

Notice that `plain_double` has an empty environment (`%{ } fn(u32) -> u32 == fn(u32) -> u32`), so it satisfies `%c fn(u32) -> u32` with `c = {}`.

### Rejected Case: Passing a Capturing Closure to a Plain `fn` Parameter

```flurry
fn run_plain(f: fn(u32) -> u32, x: u32) -> u32 {
    f(x)
}

fn rejected_capture(offset: u32) -> u32 {
    let add = |value: u32| -> u32 value + offset;
    -- Rejected: %{offset: u32} fn(u32) -> u32 has a non-empty environment;
    -- plain fn(u32) -> u32 does not implicitly accept captured environments.
    run_plain(add, 5)
}
```

### Rejected Cases: Binding Reordering and User `impl` on Closure Types

Two additional boundaries frequently arise when working with `%c T`:

1. **Context order matters**: `%{a: u32, b: bool} fn() -> u32` and `%{b: bool, a: u32} fn() -> u32` are **not** automatically equal—a closure context is an ordered dependency context, not an unordered row. By contrast, renaming local bindings consistently (`%{a: u32, b: bool} fn() -> u32` vs. `%{x: u32, y: bool} fn() -> u32`) **is** equivalent by α-renaming.
2. **No user `impl` blocks**:

```flurry
trait Marker {}

-- Rejected: closure-qualified types cannot be the subject of user impl blocks
impl Marker for %{offset: u32} fn(u32) -> u32 {}
```

Neither a concrete `impl` nor a blanket `impl Marker for T where T {}` grants user-defined `impl` eligibility to closure-qualified types; closure invocation and built-in capabilities are supplied solely by language rules.

### Non-Function Environment Qualification

For non-function values whose operations depend on an external runtime object (such as an arena or graph storage), see [Runtime Dependent Types](../runtime-dependent-type.md): the same `%c T` context and identity rules govern how storage identity constrains an integer index across scope boundaries.

## Design Comparison with Other Systems Languages

- **Rust**: Every closure expression generates a unique, unnameable anonymous struct type; polymorphism over closures uses `Fn` / `FnMut` / `FnOnce` traits. See [Rust Closure Types](https://doc.rust-lang.org/reference/types/closure.html).
- **C++**: Every lambda expression produces a unique unnamed closure class type; non-capturing lambdas convert to function pointers. See [C++ Lambda Expressions](https://eel.is/c++draft/expr.prim.lambda).
- **C**: Represents closures manually by pairing a function pointer with an explicit `void*` context parameter.
- **Zig**: Passes explicit context structs alongside function pointers or comptime generic callbacks.

Flurry compares closures structurally by subject type and ordered context dependencies rather than creating unique per-site nominal types, and generalizes the exact same `%c T` mechanism to non-function environment-dependent values.

## Runtime Implementation Guidance

- **Separate environment contract from storage placement**: Lowering first determines what environment bindings the subject's operations require, then chooses how to pass or store them. Function closures may use hidden environment parameters or packed records; non-function operations may draw their dependencies from an enclosing scope without inflating the subject's own in-memory representation.
- **Never drop required environment or forge identity**: Crossing an abstraction boundary must never discard a required environment binding. When a binding is sourced from an external runtime object, lowering must preserve that exact object's identity and resource validity—never substituting an unrelated object that merely happens to share the same type.

## Compiler Implementation Guidance

Type equivalence on closure-qualified types operates on **positional binding correspondence** rather than raw source identifiers:

1. Compare the subject kinds and outer structural type constructors.
2. Pair context bindings strictly in declaration order.
3. Under the accumulated binding correspondence, check each binding's type and inter-binding dependencies.
4. Apply consistent α-renaming (e.g., de Bruijn indices or capture-avoiding explicit substitutions) to local context names; compare external runtime identities using their own identity equality.
5. Compare the subject types after applying the binding correspondence.
6. Generate an environment layout plan independently while preserving the checked semantic contract.

Additional compiler invariants:

- **No body execution during type checking**: Checking closure type equivalence never requires executing or comparing lambda bodies.
- **Residual preservation for open contexts**: When a context contains unknown parameters (`c: Type.vars.Closure`), preserve the comparison as a residual rather than assuming two contexts match merely because they currently list the same number of visible bindings.
- **Theoretical reference**: Contextual Modal Type Theory provides the formal foundation for explicit contexts and capture-avoiding substitution; the scoping, declaration ordering, and delivery rules in this chapter are Flurry's concrete specification. See [Contextual Modal Type Theory](https://software.imdea.org/~aleks/papers/cmtt/cmtt.pdf).
