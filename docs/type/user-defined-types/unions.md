# `union`

**Languages:** English · [简体中文](../../../i18n/zh-CN/docs/type/user-defined-types/unions.md)

## Introduction

A `union` provides shared, overlapping storage for two or more named member types. Its primary purpose is interoperating with C data layouts and performing low-level memory reinterpretation without adding an implicit discriminant tag. Unlike `enum`, a `union` does **not** track which member was most recently written; responsibility for tracking the active member and preserving representation validity rests explicitly with the programmer. This deliberate boundary avoids imposing hidden tag bytes or dynamic discriminant overhead on FFI and systems-level memory structures.

In Flurry, **constructing** a `union` via a chosen member and **subsequently reading, mutating, or reinterpreting** that shared storage are distinct operations with distinct safety obligations.

## Syntax

```text
union_def -> union id clauses? { (configuration | union_variant | definition | statement)* }
union_variant -> id: expr
union_construction -> expr.id(expr)
```

- Union members are comma-separated `id: Type` entries.
- Generic `where` clauses, prefix attributes, and nested declarations follow the global grammar (`union TaggedSlot where T { raw: usize, value: T }`).

## Formal Specification

### Nominal Identity, Fixed-Size Members, and C ABI Layout

1. **Nominal identity**: Every `union` declaration defines an independent nominal type identity.
2. **Fixed-size member precondition**: Every member of a `union` must have a valid fixed-size runtime representation (`not NotSized`). Following [Type Reflection and Layout](../reflection-and-layout.md), the compiler distinguishes:
   - A member whose size is temporarily unknown because of a symbolic generic parameter (layout obligation retained until instantiation);
   - A member whose representation inherently depends on runtime value information (`NotSized`, rejected);
   - A member that is comptime-only or forms a direct/indirect by-value layout cycle (`IllFormed`, rejected).
3. **C ABI layout**: The physical size and alignment of a `union` follow the target platform's **C ABI** union layout rules.

### Construction vs. `unsafe` Operations

- **Safe construction**: Initializing a `union` value through an explicit member constructor `UnionName.member(value)` is safe (assuming constructing `value` itself is safe), because writing a valid value of the chosen member into fresh storage cannot read an inactive member.
- **All post-construction instance operations require `unsafe`**: Reading a member, mutating a member, taking references to overlapping fields, or overwriting an existing `union` slot requires an `unsafe` context.
- **Scoped rule**: This `unsafe` requirement is specific to `union` instance operations; it does not imply or override general pointer safety rules.

### Assignment and Resource Cleanup (`Drop`)

- **No implicit old-member `drop`**: Assigning to a `union` slot (`slot.* = Number.real(value)` or `slot = Number.real(value)`) does **not** run `Drop.drop` on the previously stored member. Because a `union` carries no automatic discriminant, the compiler has no general, sound way to know which member is currently active.
- **No blanket bit-pattern validity inside `unsafe`**: Entering an `unsafe` block authorizes the programmer to uphold the active-member and representation invariants manually; it never makes arbitrary bit patterns legally valid inhabitants of a member type (for example, reinterpreting an invalid integer bit pattern as `bool`, `char`, or a sparse fixed-width `enum` remains undefined behavior).

### Comptime Execution vs. Metadata Observation

- **No general comptime execution on `union` instances**: `union` values do not execute as ordinary comptime values inside the comptime VM (eliminating arbitrary untyped bit-reinterpretation ambiguities at compile time).
- **Type and layout metadata remain queryable within domain**: This runtime-instance restriction does **not** erase the type's own metadata. Reflection and layout queries (`Type.size_of(Number)`, `Type.align_of(Number)`, member metadata queries) succeed whenever they satisfy their own well-formedness domains.

## Examples

### Shared Storage Construction and `unsafe` Overwrite

The following `union` shares storage between an `i32` and an `f32`. Initial construction selects `.integer` safely, while overwriting the slot through a pointer takes place inside `unsafe`:

```flurry
union Number {
    integer: i32,
    real: f32,
}

unsafe fn replace_with_real(slot: *Number, value: f32) {
    slot.* = Number.real(value);
}

test {
    var slot = Number.integer(12);

    unsafe {
        replace_with_real(slot.ref, 1.5);
    }

    println("storage size: {}", Type.size_of(Number));
}
```

Here:

1. `var slot = Number.integer(12);` initializes the shared storage with the `i32` value `12`.
2. `replace_with_real` overwrites the shared storage with the `f32` representation of `1.5` inside `unsafe`.
3. The program neither speculatively reads an inactive member nor relies on assignment to drop the old member.
4. `Type.size_of(Number)` queries the target C ABI layout size of `Number` at compile time without needing to evaluate a `union` value at comptime.

### When You Need Safe Runtime Discrimination: Use `enum`

Whenever application code must inspect which variant is currently stored, use a payload-carrying `enum` instead of a `union`:

```flurry
enum TaggedNumber {
    integer(i32),
    real(f32),
}

fn show_number(number: TaggedNumber) {
    number match {
        .integer(value) => println("integer: {}", value),
        .real(value) => println("real: {}", value),
    }
}

test {
    show_number(TaggedNumber.integer(12));
    show_number(TaggedNumber.real(1.5));
}
```

Output:

```text
integer: 12
real: 1.5
```

Here `match` relies on the `enum`'s built-in variant discrimination. The discriminant provided by `TaggedNumber` is **not** implicitly present in `Number`.

### Rejected Cases: Safe Read on a `union` and Comptime Instance Use

```flurry
test {
    let slot = Number.integer(12);
    -- Rejected: reading a union member outside an unsafe block
    let n: i32 = slot.integer;
}

-- Rejected: union instances do not execute as general comptime values
comptime fn bad_comptime_union() -> Number {
    Number.integer(12)
}
```

### Generic `union`, Fixed-Size Obligations, and C ABI Layout Inspection

A generic `union` declares parameters with a `where` clause and enforces the fixed-size precondition (`not NotSized`) on every member:

```flurry
union RawSlot where T {
    raw_word: usize,
    payload: T,
}

struct Pair {
    first: u64,
    second: u64,
}

comptime {
    -- Metadata and C ABI layout queries remain valid within their domain
    -- even though union instances do not execute in the comptime VM
    assumes Type.size_of(RawSlot<Pair>) >= Type.size_of(Pair);
    assumes Type.align_of(RawSlot<Pair>) >= Type.align_of(Pair);
    assumes Type.size_of(RawSlot<u8>) >= Type.size_of(usize);
}
```

If a member type is comptime-only (e.g., `RawSlot<Type>`), dynamically sized (`NotSized`), or creates a by-value recursive cycle:

```flurry
-- Rejected (IllFormed): direct by-value recursion has no finite C ABI layout
union InfiniteUnion {
    tag: u8,
    self_val: InfiniteUnion,
}
```

the declaration or instantiation is rejected statically.

### Lifecycle Safety Summary for `union` Operations

| Operation | Requires `unsafe`? | Runs Old Member `Drop`? | Soundness Responsibility |
|---|---|---|---|
| `Union.member(val)` (construction) | No (if `val` is safe) | N/A (fresh storage) | Compiler writes valid `member` representation |
| Reading `u.member` | **Yes** | No | Programmer guarantees `member` is active and valid |
| Overwriting `slot.* = Union.other(val)` | **Yes** | **No** | Programmer must explicitly clean up old resource if needed |
| Taking member pointer/view | **Yes** | No | Programmer enforces aliasing and active-member validity |
| `Type.size_of(Union)` / `Type.align_of(Union)` | No (comptime metadata) | N/A | Compiler computes target C ABI union layout |
| Evaluating a `Union` instance in `comptime` | N/A (**Rejected**) | N/A | `union` values do not execute as general comptime values |

## Design Comparison with Other Systems Languages

- **C**: `union` is the direct ABI counterpart for overlapping storage layout.
- **C++**: `union` additionally defines special member-function deletion and active-member lifetime rules for non-trivial types. See [C++ Unions](https://eel.is/c++draft/class.union).
- **Rust**: `union` restricts non-`Copy` fields (typically via `ManuallyDrop`) and requires `unsafe` for field reads. See [Rust Unions](https://doc.rust-lang.org/reference/items/unions.html).
- **Zig**: Separates bare `union`, tagged `union(enum)`, and C-ABI `extern union`.

Flurry aligns `union` directly with the target C ABI, requires `unsafe` for all post-construction instance operations, and never runs old-member `drop` on assignment—implementations must not import active-member tracking or implicit destruction rules from other languages.

## Runtime Implementation Guidance

- **Target-verified C ABI layout**: Allocate shared storage using the active target's exact C ABI union size and alignment rules—never blindly assume a naive `max(size_i)` / `max(align_i)` formula without checking target-specific ABI alignment and tail-padding conventions.
- **Direct member write on construction**: Construction writes the chosen member's representation into the shared storage region.
- **No implicit drop insertion on assignment**: Assignment lowering must **not** insert a destructor call for any previous member. Any cleanup of resource-bearing members must come from explicit programmer code and resource contracts; the shared storage itself maintains no automatic active-member tag.

## Compiler Implementation Guidance

1. **Nominal registration**: Create the nominal type identity and member symbol table.
2. **Fixed-size validation**: Verify the fixed-size representation precondition (`not NotSized`, runtime-representable, acyclic) on every member.
3. **Target C ABI layout query**: Request union size and alignment from the target's C ABI layout engine.
4. **Construction checking**: Resolve `Union.member(expr)` to the named member and type-check `expr` against that member's type.
5. **Safety gate**: Enforce `unsafe` on every `union` instance operation other than construction.
6. **Drop-elaboration isolation**: Keep `union` assignment strictly decoupled from automatic drop elaboration so old-member `drop` calls are never synthesized.

#### Unknown Inputs, Cycles, and Acceptance Matrix

- When a generic `union` contains a symbolic type parameter whose layout is not yet known, retain the fixed-size layout obligation until instantiation.
- Reject direct or indirect by-value recursive `union` cycles as `IllFormed`.
- Acceptance tests must verify: (a) valid member selection on construction, (b) target C ABI size and alignment, (c) rejection of unsized or comptime-only members, (d) `unsafe` enforcement on post-construction reads/writes, and (e) codegen verification that `union` assignment never inserts an implicit old-member `drop`.
