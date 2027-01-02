# Type Reflection and Layout

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/type/reflection-and-layout.md)

## Overview

Reflection allows compile-time Flurry code to inspect types programmatically. A core architectural principle in Flurry is that **structural information** (which fields or variants a type declares) and **representation / layout information** (byte size, ABI alignment, and in-memory field offsets) occupy separate dependency layers.

Because these layers are kept separate, reflection never forces the compiler to compute every property of a type at once. A structural query on a generic or parameterized type can succeed cleanly even while its concrete byte layout is still awaiting a target architecture configuration or remaining type arguments.

## Syntax

```text
application   -> expr(argument*)
take_view     -> expr'id
configuration -> .id expr
```

Type queries use ordinary compile-time function calls—such as `Type.size_of(T)`, `Type.repr_of(T)`, `meta.struct_field_types(T)`, and `meta.struct_field_names(T)`. Querying the static type of an expression uses the view syntax `value'type`. For attribute syntax governing layout representations (such as `^attrs.layout.*`), see the [Attribute System](../comptime/attribute.md). Note that internal compiler algorithm names referenced in the implementation guide below are architectural concepts, not public reflection library APIs.

## Formal Definition

### Layered Observation Model

Each reflection layer requires a specific set of prerequisites and deliberately withholds conclusions that belong to other layers:

| Observation Layer | Required Information | Conclusions **Not** Implied |
|---|---|---|
| **Type classification** (e.g., is struct, is tuple, is enum) | Valid classification description | Concrete element types, arity, or field list |
| **Structure** (fields, variants, signatures) | Valid, sufficient structural definition | Field visibility (`pub`/`private`), caller access permissions, or memory layout |
| **Layout** (size, alignment, field offsets) | Valid runtime representation, concrete required parameters, and target configuration | Behavioral traits (`Copy`, `Eq`, etc.), or validity of arbitrary raw bit patterns |
| **Parameterized definition metadata** | Observable properties of the unapplied definition itself | Validity of applied-type queries (such as `size_of`) |
| **Applied type metadata** | Structural and representation properties permitted for that applied instance | Recovery of all original inputs to an ordinary non-injective type factory |

An unapplied parameterized definition (for example, a generic `struct Pair where T`) does **not** automatically act as an applied `Type` value. Being able to inspect properties of the *definition* does not permit querying the concrete memory layout of an uninstantiated *type*.

### Post-Delivery Stability and Transactional Type Construction

Two invariants protect generated programs and incremental compilation caches from observing unstable or half-built types:

1. **Immutability after delivery:** Once a type is delivered, its fields, variants, and representation-affecting attributes are immutable. Modifying structure during metaprogramming produces a **distinct new type result**; it never mutates in place a type already relied upon by compiled code.
2. **Transactional `build`:** Building a generated type via a type builder is transactional:
   - If validation succeeds, the complete, immutable type is published atomically.
   - If validation fails, **no** partial or half-constructed type is exposed to downstream queries.
   - This transactional boundary governs type-construction publication specifically; it does not promise arbitrary rollback of unrelated compile-time side effects, nor does it turn trait implementation registration into a global transaction.

### Size, Alignment, and Recursive Layout Rules

- **Pointer layout independence:** Every pointer type `*T` has the exact same bit width and alignment as `usize`. Computing the layout of `*T` **never** requires computing the complete layout of the pointee `T`. This allows self-referential recursive structs (such as linked lists and trees using `?*Node`) to have well-defined finite layouts.
- **By-value layout cycles are illegal:** Any direct or indirect by-value containment cycle (`struct A { b: B }`, `struct B { a: A }`, or `struct SelfLoop { next: SelfLoop }`) cannot form a finite representation and must be rejected as an illegal layout error.
- **Strict separation of three "unknown size" states:** The property `is_not_sized` specifically denotes a type whose size genuinely depends on runtime value data (dynamically sized / value-dependent storage). The compiler must never conflate the following three completely different situations:

| Situation | Meaning | Diagnostic / Classification |
|---|---|---|
| **Fixed-size with symbolic parameter** | The type is statically sized once instantiated, but a parameter (e.g., `T` or `N`) is not yet concrete | Pending / symbolic layout (not `is_not_sized`) |
| **Value-dependent size (`is_not_sized`)** | Size genuinely varies with runtime value length or discriminant | Dynamically sized contract |
| **Illegal representation** | By-value cycle, or comptime-only type (such as `Type`) queried for runtime layout | Hard precondition / layout error (never reported as `is_not_sized`) |

## Common Examples

### Compile-Time Layout Constants and Pointer Size Guarantees

Layout queries evaluate at compile time and materialize plain integer constants into runtime code:

```flurry
struct SamplePair {
    first: u32,
    second: u32,
}

const PAIR_SIZE = Type.size_of(SamplePair);
const POINTER_SIZE = Type.size_of(*SamplePair);
const WORD_SIZE = Type.size_of(usize);

comptime {
    assumes POINTER_SIZE == WORD_SIZE;
}

test {
    let pair = SamplePair { first: 12, second: 18 };
    println("values: {}, {}", pair.first, pair.second);
    println("pair size: {}", PAIR_SIZE);
    println("pointer size: {}", POINTER_SIZE);
}
```

At runtime, `pair` prints `12, 18`, while `PAIR_SIZE` and `POINTER_SIZE` print the target's statically computed byte sizes. Proving `POINTER_SIZE == WORD_SIZE` requires neither inspecting any runtime pointer value nor assuming that `SamplePair`'s fields are laid out in declaration order.

### Querying Storage Size via `quote` Without Reading Runtime Values

A pure compile-time helper can accept a `quote` parameter to inspect the static type of a runtime expression via `value'type` without touching its runtime value:

```flurry
pure comptime fn storage_bytes(quote value: Any) -> usize {
    Type.size_of(value'type)
}

fn describe_storage(value: u32) {
    const VALUE_SIZE = storage_bytes(value);
    println("value: {}, size: {}", value, VALUE_SIZE);
}

test {
    describe_storage(27);
}
```

`VALUE_SIZE` depends exclusively on `value`'s static type (`u32`) and the compilation target. The runtime integer `27` is never read at compile time and is used solely by `println` at runtime.

### Valid Pointer Recursion vs. Rejected By-Value Layout Cycle

A struct referencing itself through an optional pointer breaks the by-value dependency cycle:

```flurry
struct Link {
    value: u32,
    next: ?*Link,
}

const LINK_POINTER_SIZE = Type.size_of(*Link);

comptime {
    assumes LINK_POINTER_SIZE == Type.size_of(usize);
}
```

Computing `Type.size_of(*Link)` or `Type.size_of(Link)` does **not** recursively expand the pointee layout through `next`.

By contrast, direct by-value self-containment has no finite layout and is rejected:

```flurry
struct InvalidLink {
    next: InvalidLink,
}

-- Compile error: illegal recursive by-value layout cycle.
const INVALID_SIZE = Type.size_of(InvalidLink);
```

This error specifically reports an **illegal recursive layout**—neither "size not yet computed" nor `is_not_sized`.

The same distinction applies to **mutually recursive** declarations:

```flurry
-- Valid: mutual recursion broken by pointers (`*Beta` has pointer width without
-- expanding `Beta`'s body).
struct Alpha {
    tag: u8,
    peer: ?*Beta,
}

struct Beta {
    count: u32,
    peer: ?*Alpha,
}

-- Rejected: indirect by-value containment cycle (`CycleA -> CycleB -> CycleA`).
struct CycleA {
    b: CycleB,
}

struct CycleB {
    a: CycleA,
}
```

### Rejected Example: Querying Layout on a Comptime-Only Type or Unapplied Generic

```flurry
struct Boxed where T {
    value: T,
}

comptime {
    -- Compile error: `Type` belongs to the comptime-only universe; querying runtime
    -- layout reports a violated precondition (NOT `is_not_sized`).
    -- const BAD_UNIVERSE = Type.size_of(Type);

    -- Compile error: `Boxed` is an unapplied parameterized definition, not an applied `Type`.
    -- const BAD_UNAPPLIED = Type.size_of(Boxed);
}
```

## Source-Level Struct Reflection Entry Points

Flurry exposes two standard compile-time functions in `meta` for inspecting struct structure at the source level:

- `meta.struct_field_types(T) -> meta.List<Type>`
- `meta.struct_field_names(T) -> meta.List<Symbol>`

### Normative Contract

1. **Ordinary compile-time functions:** Both functions follow ordinary call rules; their argument expression `T` is evaluated **once**.
2. **Input prerequisite:** `T` must be an **applied** struct type with valid structural information.
3. **Ordering and empty structs:** Both returned lists follow the struct's **field declaration order**. A valid empty struct (`struct Empty {}`) produces an empty list `[]`.
4. **Generic substitution and head preservation:** For parameterized structs (e.g., `Pair<u32>`), field types have the application's arguments substituted. Every field type preserves its normal-form head; reflection does not unfold normal-form heads or collapse ordinary type factories.
5. **No silent empty-list fallback on errors:** Invalid types (non-structs, unapplied definitions), unknown structure, unsatisfied formation conditions, and budget exhaustion are **invocation errors**—never masked by returning an empty list. Only a genuinely valid empty struct returns an empty list.
6. **Layer isolation:** Calling `meta.struct_field_types` or `meta.struct_field_names` does **not** trigger layout computation and does **not** grant field access, visibility bypass, or `Copy` permission.
7. **Stage restriction:** These reflection functions are compile-time-only and cannot execute at runtime. Generating quoted runtime code inside a `comptime` context does **not** make calling reflection functions inside that generated runtime code valid.

### Safe vs. Unsafe Reflection Layering

Reflection and metaprogramming APIs in `meta` are strictly partitioned into two safety layers:

1. **Safe Reflection**: Structural queries (`meta.struct_field_types`, `meta.struct_field_names`), safe field/value reads, and safe aggregate constructors strictly enforce lexical field visibility (`pub`/private), valid enum discriminants/tags, required alignment, and affine/`Linear` ownership invariants. Safe reflection never exposes unaligned references into `^attrs.packed.*` fields and never duplicates `Linear` values.
2. **`unsafe` Layout Reflection**: Low-level operations that bypass field visibility, synthesize arbitrary raw representations, or perform unaligned raw field reads/writes require an explicit `unsafe` boundary and remain subject to alignment, initialization, and reachability obligations.

### Example: Inspecting Field Types and Names

```flurry
struct Pair where T {
    first: T,
    ready: bool,
}

comptime fn FirstFieldType() -> Type {
    meta.struct_field_types(Pair<u32>)[0]
}

typealias First = FirstFieldType();

fn example() -> First {
    42
}

comptime fn check_names() -> bool {
    let names = meta.struct_field_names(Pair<u32>);
    names.len() == 2 and names[0] == .first and names[1] == .ready
}
```

Here `meta.struct_field_types(Pair<u32>)` yields `[u32, bool]` (with `T` substituted by `u32`), so `First` resolves to `u32`, and `meta.struct_field_names(Pair<u32>)` yields `[.first, .ready]`.

### Preserving Normal-Form Heads Inside Reflected Field Types

When a struct's fields use preserved normal-form heads (such as `Array<T, 4>` or `Tuple<T, bool>`), `meta.struct_field_types` substitutes generic arguments while keeping every normal-form head intact so downstream type patterns can inspect them directly:

```flurry
struct Packet where T {
    samples: Array<T, 4>,
    tagged: Tuple<T, bool>,
}

comptime fn sample_count_of_packet(P: Type) -> ?usize {
    let fields = meta.struct_field_types(P);
    inline if fields[0] is do {
        Array<_, len> => len,
        _ => null,
    }
}

comptime {
    assumes sample_count_of_packet(Packet<u32>) == 4;
}
```

Here `fields[0]` retains the exact normal-form head `Array<u32, 4>` rather than collapsing it into an opaque layout blob, enabling `sample_count_of_packet` to pattern-match its length cleanly.

### Valid Empty Struct vs. Invocation Failures

The table below distinguishes legitimate empty results from hard compile-time invocation errors:

| Reflection Call | Outcome | Explanation |
|---|---|---|
| `meta.struct_field_types(Empty)` (where `struct Empty {}`) | `[]` (`meta.List<Type>`) | Valid applied empty struct |
| `meta.struct_field_names(Pair<u32>)` | `[.first, .ready]` | Valid applied generic struct; declaration order |
| `meta.struct_field_types(u32)` | **Invocation error** | Primitive type is not a struct; never returns `[]` |
| `meta.struct_field_types(Pair)` (unapplied) | **Invocation error** | Unapplied generic definition is not an applied struct type |
| `meta.struct_field_types(T)` (opaque generic `T: Type`) | **Invocation error / pending** | Structure is unknown; never silently returns `[]` |
| Calling `meta.struct_field_names(Pair<u32>)` in a runtime `fn` | **Stage error** | Comptime-only reflection cannot execute at runtime |

Note also that `meta.struct_field_types(T)` does **not** inspect layout: calling it on a struct whose concrete target layout is not yet computed (or even before target ABI alignment queries run) succeeds cleanly because structural and layout query graphs are decoupled.

Note on scope: these two entry points provide source-level **structural observation**. Transactional publication of type builders, resuming active invocations in newly published declaration worlds, and richer definition-description APIs are independent layers; obtaining a `meta.List<Type>` of field types never by itself constitutes a newly generated struct type.

### Example: Explicit Representation Attributes and Target-Dependent Queries

Because ordinary Flurry structs do **not** promise declaration-order field offsets (unlike C structs), code that relies on specific field offsets or packed layouts must declare an explicit layout attribute and query layout properties through `Type.size_of` / `Type.repr_of` rather than assuming byte positions:

```flurry
^attrs.packed.byte
struct PackedHeader {
    magic: u32,
    version: u16,
    flags: u8,
}

const HEADER_SIZE = Type.size_of(PackedHeader);

comptime {
    -- Under `^attrs.packed.byte` (align = 1, no inter-field padding),
    -- `u32` (4) + `u16` (2) + `u8` (1) packs to 7 bytes.
    assumes HEADER_SIZE == 7;
}
```

Similarly, `^attrs.layout.align(16)` specifies an explicit minimum byte alignment (mutually exclusive with packed layouts). For an ordinary unattributed struct, the compiler remains free to reorder fields to minimize padding while preserving every validity and ABI invariant.

### Example: Rejected Runtime Reflection Inside Quoted Code

Reflection queries belong exclusively to the `comptime` stage. Even when a `comptime` function constructs quoted runtime code, embedding a call to `meta.struct_field_names(...)` inside the runtime portion of that quoted code does **not** make runtime reflection legal:

```flurry
struct Config {
    port: u16,
}

-- Valid: reflection evaluates at `comptime` and yields a compile-time constant (`1`).
const CONFIG_FIELD_COUNT: usize = meta.struct_field_names(Config).len();

fn print_field_count() {
    -- Valid: uses the materialized compile-time constant `CONFIG_FIELD_COUNT`.
    println("fields: {}", CONFIG_FIELD_COUNT);

    -- Rejected: calling `meta.struct_field_names(Config)` directly at runtime is illegal.
    -- let bad = meta.struct_field_names(Config);
}
```

## Key Differences from Rust, Zig, C, and C++

- **Rust:** Rust separates default compiler-chosen layout (`repr(Rust)`) from explicit layout guarantees (`repr(C)`, `repr(transparent)`). Flurry similarly requires querying its own layout contracts rather than assuming declaration-order field offsets for ordinary structs. See [Rust Reference: Type Layout](https://doc.rust-lang.org/reference/type-layout.html).
- **C and C++:** C exposes `sizeof` / `offsetof` with declaration-order struct layout; C++ adds `<type_traits>` compile-time queries. Flurry separates structural observation from layout computation and does not assume C struct field ordering unless explicitly requested via layout attributes. See [C++ Draft: Unary Type Properties](https://eel.is/c++draft/meta.unary.prop).
- **Zig:** Zig offers imperative `@typeInfo` reflection alongside comptime types. Flurry's reflection integrates with its two-level universe model, transactional type builders, and PTC preconditions so that reflection failures and missing prerequisites are strictly typed rather than ad hoc.

## Runtime Implementation Guide

A finalized layout plan delivered to code generation must record at minimum:

1. **Size and alignment strategy:** Compile-time constants for fixed-size types, or a verified runtime calculation path for value-dependent (`is_not_sized`) types.
2. **Field and variant positions:** Concrete byte offsets, discriminant encodings, and niche placements.
3. **Validity invariants:** Valid bit-pattern constraints (e.g., enum tags, non-null pointer niches, `bool` values).
4. **Required runtime environments:** Any `quote` runtime dependencies that must accompany the representation.

Fixed-size results materialize directly into compile-time constants. Value-dependent layouts must obtain their runtime sizing inputs strictly from valid runtime carriers, never by attempting to read runtime memory at compile time.

If a type builder fails, no partial field layout may ever become visible to downstream code generation. After any layout optimization pass (such as field reordering or niche folding), the backend must re-verify all invariants relied upon by field accessors and ABI calling conventions.

## Compiler Implementation Guide

Maintain **two distinct dependency graphs**—a **structural query graph** and a **representation/layout query graph**—sharing nominal type identities while tracking edges independently:

1. **Minimal demand:** Classification and structural queries request only the definition metadata they require, without forcing layout edges.
2. **Prerequisite gating:** Every partial observation validates its domain and universe preconditions before querying (e.g., rejecting layout queries on comptime-only types immediately).
3. **By-value edges only for layout:** Layout computation adds dependency edges for by-value fields and embedded variants; pointer types (`*T`) do **not** traverse into the pointee's layout graph.
4. **Cycle detection vs. symbolic sizing:** Run $O(V + E)$ cycle detection on the by-value layout graph to reject illegal cycles immediately while preserving valid symbolic sizes for generic types.
5. **Isolated builder state:** Type builders accumulate and validate fields, variants, and attributes inside a private unexposed construction state.
6. **Atomic publication:** Only after complete validation succeeds does the builder publish an immutable type identity into the observable world.

Pre-publication references must distinguish **builder handles** from **observable type identities** so that incremental query caches can never observe an uncommitted type through a cache hit across the transaction boundary. (The $O(V + E)$ bound covers graph cycle detection; compile-time type evaluation and arithmetic solver work are budgeted separately.)

### Structural Graph vs. Layout Graph Isolation

| Query Graph | Nodes & Edges | Typical Consumers | Blocked by Missing Target Config? |
|---|---|---|---|
| **Structural graph** | Nominal definitions $\to$ field/variant type terms and attributes | `meta.struct_field_types`, `meta.struct_field_names`, type pattern matching, member lookup | **No** |
| **Layout / representation graph** | Applied types $\to$ by-value field/variant children (stopping at `*T` pointer edges) | `Type.size_of`, `Type.repr_of`, ABI lowering, `TypeIdWorld` | **Yes** (requires target triple, pointer width, and ABI rules) |

### Transactional Type Builder Lifecycle

1. **Private construction (`Draft`):** Builder handle accumulates fields, variants, and layout attributes in isolation; invisible to global reflection queries.
2. **Validation (`Verify`):** Checks duplicate field names, universe legality, by-value cycle freedom, and attribute compatibility.
3. **Commit (`Publish`) or Abort (`Rollback`):** On success, assigns a finalized immutable nominal identity visible to downstream queries; on failure, discards the draft completely without polluting the declaration world or query caches.

### Step-by-Step Layout Cycle Detection Walkthrough

Consider computing layout on three declarations: `Link` (`next: ?*Link`), `InvalidLink` (`next: InvalidLink`), and `GenericBox<T>` (`item: T`):

| Type Under Query | Outgoing By-Value Layout Edges | Pointer Edges (Skipped by Cycle Check) | Cycle Check Result | Final Layout Status |
|---|---|---|---|---|
| `Link` | `Link -> u32`, `Link -> ?*Link` (size of pointer) | `?*Link` does **not** traverse to `Link` | Acyclic ($O(V+E)$) | Concrete fixed layout |
| `InvalidLink` | `InvalidLink -> InvalidLink` | None | **Cycle detected** | Hard illegal-layout diagnostic |
| `GenericBox<T>` (symbolic `T`) | `GenericBox<T> -> T` | None | Acyclic | Symbolic pending layout (not `is_not_sized`) |
| `Type` (comptime-only) | Rejected at prerequisite gate before graph traversal | N/A | N/A | Violated universe precondition diagnostic |
