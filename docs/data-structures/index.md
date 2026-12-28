# Data Structures

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/data-structures/index.md)

Flurry models user-defined data structures as first-class components of the type system rather than ad-hoc syntactic constructs. Complete normative rules for declaring, constructing, inspecting, and laying out composite types are specified across the Type System and Comptime chapters:

| Topic | Specification |
|-------|---------------|
| Named fields, defaults, and declaration-order initialization | [`struct`](../type/user-defined-types/structs.md) |
| Closed variants, payloads, and pattern encoding | [`enum`](../type/user-defined-types/enums.md) |
| Shared storage and C ABI interoperability | [`union`](../type/user-defined-types/unions.md) |
| Distinct nominal identity and transparent aliases | [`newtype` and `typealias`](../type/user-defined-types/newtype-and-typealias.md) |
| Structural queries, size, alignment, and field offsets | [Reflection and Layout](../type/reflection-and-layout.md) |
| Compile-time shape and type computation | [Statically Shaped Tensors](../comptime/static-shaped-tensors.md) |
| Dependent indices and shared storage environments | [Runtime-Dependent Types](../type/runtime-dependent-type.md) |

---

## Basic Struct Declaration and Construction

A `struct` declares an ordered set of named fields. Construction always writes each field explicitly in full `id: expr` property form:

```flurry
struct Point {
    x: f64,
    y: f64,
}

let origin = Point { x: 0.0, y: 0.0 };
```

Field initializers must use the complete `id: expr` syntax; Flurry does not implicitly capture a local variable by writing bare `x` in place of `x: x`. When fields are supplied in a struct literal, initialization follows the rules defined in [`struct`](../type/user-defined-types/structs.md) (including default field expressions and deterministic declaration-order evaluation).

---

## Choosing the Right Composite Declaration

Each composite declaration form in Flurry serves a distinct semantic purpose:

| Declaration | Nominal Identity | Memory Layout | Primary Use Case |
|-------------|------------------|---------------|------------------|
| `struct` | Distinct nominal type | Product of named fields (with optional layout attributes) | Records, headers, stateful objects, affine resource handles |
| `enum` | Distinct nominal type | Closed sum (discriminant tag + active variant payload, or `BitVec` representation) | State machines, protocol packets, AST nodes, error types |
| `union` | Distinct nominal type | Overlapping shared storage (C ABI compatible) | Low-level FFI, untagged hardware registers, manual discriminant management |
| `newtype` | Distinct nominal type | Same representation as underlying type (private by default, or `pub`) | Domain-specific invariants, strong IDs, trait coherence isolation |
| `typealias` | Transparent alias (same identity) | Identical to target type | Readability shorthands for parameterized or qualified types |

For error enums, follow [Grammar Style: Naming Conventions](../grammar/index.md#naming-conventions): error types use `PascalCase` ending in `Err` with `PascalCase` variants, whereas ordinary enum variants use `snake_case`.

---

## Architectural Design of Containers

Because Flurry supports compile-time type computation, runtime-dependent types, and trait-based protocols:

- **No hardcoded container syntax:** Types participate directly in compile-time expressions and function applications, so Flurry does not mandate a single built-in syntax or fixed API for all arrays, slices, or dynamic collections at the grammar level.
- **Explicit operational contracts:** Containers such as `Vec`, `String`, `Box`, and domain-specific SoA or tensor collections are defined in library packages (`builtin`, `std`, and ecosystem libraries) according to their own type parameters, allocator contracts, memory-view guarantees, and trait implementations.
- **Unified reflection and layout control:** Layout attributes (such as `^attrs.packed.*` or `^attrs.layout.*`) and compile-time reflection (`Type.size_of`, `Type.align_of`, field inspection) apply uniformly across user-defined structs, enums, unions, and parameterized containers.

For guidance on designing idiomatic data structures and separating orthogonal container concepts (such as struct-of-arrays vs. tuple-of-arrays layouts), see [API Design and Module Organization](../style/api-and-modules.md).
