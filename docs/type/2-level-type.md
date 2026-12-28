# Two-Level Types and Stage Boundaries

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/type/2-level-type.md)

## Overview

A Flurry program determines its types at compile time and manipulates values governed by those types at runtime. Although a type may depend on the identity of a runtime object (for instance, a specific allocator instance or an arena handle), that dependency never gives the compile-time evaluator the ability to inspect future runtime memory.

Understanding Flurry's two-level architecture requires separating two orthogonal questions:

1. **Universe (which level a value belongs to):** Is this value a compile-time-only artifact (such as a `Type`, a reflection descriptor, or a compile-time metadata list), a runtime-representable value (such as `u32` or a `struct` of integers), or a cross-stage value with a defined lowering contract?
2. **Execution stage (when an expression runs):** Is this expression evaluated during compilation (`comptime`) or executed in the compiled target binary (`runtime`)?

Compile-time expressions can describe, validate, and construct runtime programs; describing a program and running it are strictly separate actions. This stratification draws on multi-stage programming (MSP): the type system enforces stage boundaries statically to prevent stage leaks while still enabling type-safe code generation, generic type factories, and runtime-dependent typing.

## Syntax

The primary stage-crossing and compile-time syntactic forms that interact with the type system are:

```text
comptime_block -> comptime { (definition | statement)* }
quote_param    -> quote parameter
lift_type      -> lift expr
```

Ordinary cross-stage value transfer (for example, materializing a compile-time integer constant into a runtime expression) does not require a single universal explicit splice expression.

The exact operational rules for quoting, lifting, materialization, and splicing are specified in [Cross-Stage Value Passing](../comptime/quoting-and-splicing.md) and [CMTT](../cmtt/index.md). This chapter specifies how those mechanisms interact with types, universes, and checking phases. Note that `Type`, `Any`, and `any` are ordinary value/type names parsed using standard expression syntax rather than special keyword productions.

## Formal Definition

### The Compile-Time Type Universe (`Type`)

`Type` is the type of type values. Every type expression (`u32`, `?str`, `PairOf(u32)`, `Tuple<u32, bool>`) evaluates to a value of type `Type`.

`Type` belongs strictly to the **compile-time universe**:

- It is **not** a runtime descriptor that can be automatically boxed or stored inside a runtime struct, union, slice, or register.
- Consequently, `Type` has no universal runtime proxy that automatically lowers a `Type` value across the compile-time/runtime boundary.
- A compile-time-only struct or value may freely hold fields of type `Type` as long as that value never crosses into a runtime representation delivery point.

Type expressions may reference compile-time parameters, invoke valid `comptime` functions, perform pattern matching on types, and construct new types. Crucially, when a type expression cannot yet be reduced to a concrete type (because one of its inputs is an uninstantiated parameter), the compiler does **not** halt checking or discard type safety: it continues checking subsequent operations against the expression's declared return type and active contracts (such as trait bounds, `requires`, `ensures`, and `refines` clauses).

### Description vs. Execution (`quote` and `lift`)

`quote` and `lift` allow compile-time type expressions and signatures to refer to code fragments or runtime object identities without violating phase separation:

- **`quote` parameters and `lift` types** preserve a runtime object's identity (or quoted code structure) inside a type-level expression.
- Preserving a runtime identity **never** promotes the runtime object's current or future mutable contents into a compile-time constant. Two references to the same `quote` binding share identity, so the type system can prove they belong to the same allocator or table, without reading any bytes stored inside that allocator or table at compile time.
- **Splicing** re-integrates a valid quoted artifact back into a program according to the governing cross-stage contract (such as CMTT code quotation or `quote fn`). Whether a given value may be spliced is determined by the specific mechanism and its context contract, not by a blanket rule.

The table below summarizes the exact inferences permitted from two-level type facts:

| Available Information | Permitted Conclusion | Prohibited Leap |
|---|---|---|
| Parameter `T` has type `Type` | `T` is a compile-time type value | Does *not* prove `T` has a runtime layout, fixed size, or specific trait implementation |
| Structural facts about `T` are established (e.g., via type pattern or bound) | Operations authorized by those established facts are permitted | Does *not* grant access to unestablished fields, methods, or concrete bit representations |
| A runtime object has a referable identity (`quote` / `lift`) | Types and signatures may record and compare that dependency | Does *not* allow compile-time reads of the object's runtime memory contents |
| A type `T` describes valid runtime values (e.g., `u32`) | Runtime values of type `T` have a runtime representation | Does *not* mean the `Type` value `T` itself can be passed or stored as runtime data |

### Universe vs. Stage: Two Independent Checks

The compiler must check **universe membership** (a property of a type) separately from **execution stage** (a property of the surrounding expression context):

| Check Dimension | Question Answered | Example |
|---|---|---|
| **Universe check** | Can values of this type exist in runtime storage, or only at compile time? | `u32` is runtime-representable; `Type` is comptime-only. |
| **Stage check** | Is this expression executing during compilation or in the target runtime program? | An expression inside `comptime { ... }` executes at compile time; an expression inside a normal `fn` executes at runtime. |

Because these checks are distinct, a runtime-layout query (such as querying byte size or ABI alignment) applied to a comptime-only type must report a **violated precondition** (the type is not in the runtime-representable universe), rather than silently misreporting it as "unsized" or returning a synthetic zero size.

The full interaction between universe membership and execution stage is captured in the matrix below:

| Type Universe \ Execution Stage | Inside `comptime` Stage | Inside `runtime` Stage | Crossing `comptime` $\to$ `runtime` |
|---|---|---|---|
| **Comptime-only** (e.g., `Type`, `meta.List<Type>`) | Valid values, parameters, local variables, and returns | **Rejected** (cannot inhabit runtime variables, fields, or registers) | **Rejected** (no universal runtime proxy for `Type`) |
| **Dual-stage / runtime-representable** (e.g., `u32`, `bool`, `str`, pure value structs) | Valid values; operations use compile-time semantics (`pure comptime trait` where dual-staged) | Valid values with concrete target ABI layout | Valid via constant materialization or generated code |
| **Runtime-dependent** (e.g., `NodeIndex<storage.ref>`, `Vec<T, .allocator = a>`) | Type itself is a valid `Type` value carrying runtime identity; contents unreadable | Valid runtime value paired with verified environment delivery plan | Type resolves at `comptime`; runtime object identity binds strictly at `runtime` |

### Checking Modes and Obligation Discharge

Flurry pairs its two-level type structure with two normalization modes (detailed in [Normalization and Instantiation](../comptime/normalization-and-instantiation.md)):

| Context | Normalization Mode | Obligation Handling |
|---|---|---|
| Runtime `fn` bodies (including runtime `fn` nested inside a `comptime` block or `comptime fn`) | **Ordinary normalization** | Every operation must be justified by evidence available in the current checking context. |
| `comptime fn` bodies and `comptime { ... }` blocks | **Loose normalization** | May defer obligations according to loose normalization rules while preserving their stage, scope, and dependency provenance. |
| Concrete instantiation / delivery sites | **Full discharge** | Substitutes concrete inputs, resumes evaluation and constraint solving, and rejects any instance with undischarged mandatory obligations. |

Notice the nesting rule: defining a runtime `fn` inside a `comptime` function or `comptime` block does **not** weaken the runtime function's body to loose normalization. The outer `comptime` context may construct or parameterize the runtime function under loose rules, while the runtime function's own body is still checked under ordinary normalization.

## Common Examples

### Type Factory Producing a Runtime Struct

The following `pure comptime fn` computes a struct type holding two values of the same element type `T`. Callers then instantiate and manipulate values of the generated struct at runtime:

```flurry
pure comptime fn PairOf(T: Type) -> Type {
    struct Pair {
        first: T,
        second: T,
    }

    Pair
}

typealias Samples = PairOf(u32);

fn show_samples(first: u32, second: u32) {
    let samples = Samples { first: first, second: second };
    println("samples: {}, {}", samples.first, samples.second);
}

test {
    show_samples(12, 18);
}
```

This test prints `samples: 12, 18`. At compile time, `PairOf(u32)` determines the layout and field types of `Samples`. At runtime, `samples` stores only the two `u32` values—neither the `PairOf` factory nor any `Type` descriptor exists in runtime memory.

### Composing Compile-Time Type Constants and Aliases

A compile-time `const` of type `Type` can feed aliases and downstream type factories cleanly without crossing into runtime storage:

```flurry
const Word: Type = u32;
typealias Counter = Word;
typealias CounterPair = PairOf(Counter);

test {
    let counters = CounterPair { first: 3, second: 9 };
    println("counters: {}, {}", counters.first, counters.second);
}
```

Here, `Word` binds a compile-time `Type` value, `Counter` names that type transparently, and `CounterPair` evaluates the type factory on `Counter`. All three declarations live purely in the compile-time layer; the runtime `counters` value contains only two `u32` fields.

### Comptime-Only Helper Struct vs. Runtime Delivery

A struct containing a `Type` field is well-formed as a compile-time-only data carrier (for example, returning a layout bundle from a compile-time function), provided it stays strictly within the compile-time universe:

```flurry
struct TypePairMeta {
    key_type: Type,
    value_type: Type,
}

pure comptime fn make_meta(K: Type, V: Type) -> TypePairMeta {
    TypePairMeta { key_type: K, value_type: V }
}

pure comptime fn EntryOf(meta: TypePairMeta) -> Type {
    struct Entry {
        key: meta.key_type,
        value: meta.value_type,
    }

    Entry
}

typealias IntEntry = EntryOf(make_meta(u32, i64));
```

`TypePairMeta` never crosses into runtime; only `Entry` (whose fields are `u32` and `i64`) is delivered to runtime code.

### Rejected Example: Delivering `Type` in a Runtime Struct

Attempting to deliver a `Type` field as part of a runtime value is rejected wherever runtime representation is required:

```flurry
struct RuntimeTypeBox {
    stored_type: Type,
}

fn make_type_box() -> RuntimeTypeBox {
    -- Compile error: `Type` is comptime-only and cannot be delivered in a runtime value.
    RuntimeTypeBox { stored_type: u32 }
}
```

No universal runtime proxy exists for `Type`. If the goal is to parameterize a runtime struct by a type, a type factory (such as `PairOf`) or a `where T` generic struct solves the problem statically. If a runtime program needs a compact type identifier across ABI boundaries, it must use an explicit runtime representation contract such as a [Type ID](type_id.md) hash rather than storing `Type`.

### Rejected Example: Reading Runtime State at Compile Time

Preserving a runtime dependency via `quote` does not permit reading the runtime object's value during compile-time type computation:

```flurry
struct Config {
    width: usize,
}

-- Compile error: `cfg` is a runtime-dependent identity; its runtime field `cfg.width`
-- cannot be read as a compile-time constant to compute a type.
fn bad_buffer(cfg: *Config) -> Array<u8, cfg.width> {
    -- invalid
}
```

A type may depend on the *identity* of `cfg` (see [Runtime-Dependent Types](runtime-dependent-type.md)), or take a compile-time `width: usize` parameter, but it cannot dereference `cfg.width` during compilation.

### Nested Runtime Function Inside a `comptime` Factory Still Uses Ordinary Normalization

Even when a runtime function is generated inside a `comptime` block or type factory (which itself checks under loose normalization), the inner runtime function's own body is still checked under **ordinary normalization**:

```flurry
pure comptime fn BoxedAccess(T: Type) -> Type {
    struct Holder {
        item: T,

        -- Checked under ordinary normalization: `self.item` has abstract type `T`
        -- with no trait or field constraints, so accessing an unknown field fails
        -- immediately rather than waiting for instantiation.
        fn get(*self) -> *T {
            self.item
        }
    }

    Holder
}
```

Returning `*T` from `get` is justified by `Holder`'s own declared field `item: T`. Attempting to write `self.item.unknown_field` inside `get` is rejected under ordinary normalization even though `BoxedAccess` itself is a `comptime` function.

## Key Differences from Rust, Zig, C, and C++

- **Zig:** Zig's compile-time `type` values are the closest direct parallel to Flurry's `Type` universe. Flurry differs in its checking model: Flurry checks generic and parameterized definitions under unknown inputs against explicit propositional requirements and result contracts rather than deferring all validation to instantiation.
- **Rust and C++:** Rust const generics and C++ template parameters provide alternative ways to inject compile-time inputs into types, without treating types themselves as first-class computed values in the same language. Because Flurry combines compile-time type computation with definition-site checking and staged obligation discharge, neither monomorphization-only checking nor fixed-kind template parameters maps directly onto Flurry's stage contract. See [Rust Reference: Generic Parameters](https://doc.rust-lang.org/reference/items/generics.html) and [Type System Overview: Key Differences](index.md#key-differences-from-rust-zig-c-and-c).
- **C:** C has no language-level type-value computation; programmers rely on declarations, preprocessor macros, and external code generators, which operate outside the type checker rather than as typed compile-time functions returning `Type`.

## Runtime Implementation Guide

Runtime binaries may receive only well-defined runtime values, compiled code entry points, and verified environment carriers. Every cross-stage edge between compile-time evaluation and runtime codegen must have an explicit lowering classification:

| Cross-Stage Edge Kind | What Crosses to Runtime |
|---|---|
| **Constant materialization** | A concrete runtime-representable constant value (e.g., `u32`, `bool`, static slice) lowered into static data or immediates |
| **Generated code / splice** | Specialized IR or machine code produced by `comptime`, `quote fn`, or template instantiation |
| **Explicit proxy representation** | A type with a formally specified runtime proxy contract (never fabricated for `Type`) |
| **Runtime environment reference** | A pointer or handle to an existing runtime object bound by a `quote` dependency |

Backends must never handle `Type` by passing the address of an internal compiler type-descriptor structure. Whenever a runtime feature requires type-derived metadata (such as a hash tag, destructor entry point, or size table), that metadata must be lowered through an explicit, documented contract rather than leaking compiler internals.

## Compiler Implementation Guide

Represent every analyzed expression with five explicit attributes rather than a single "is comptime" flag:

1. **Universe:** Comptime-only, runtime-representable, or stage-polymorphic (constrained by its parameters).
2. **Execution stage:** The stage at which the expression is evaluated in its current syntactic context.
3. **Dependency set:** Compile-time symbolic parameters and `quote` runtime object identities referenced by the expression.
4. **Result contract:** Known type, structural facts, and verified `ensures` / `refines` propositions.
5. **Pending obligations:** Deferred proof goals, layout queries, or instantiation checks awaiting concrete inputs.

Enforce strict separation in the execution and solving engines: the compile-time evaluator executes only expressions permitted in the current stage, and the constraint solver consumes only facts with valid provenance.

Process every cross-stage operation in five deterministic steps:

1. Verify that all inputs belong to the operation's valid domain and universe.
2. Validate any required trait implementation, proxy contract, or conversion rule.
3. Preserve all necessary object identities, bindings, and lexical scopes.
4. Evaluate when the stage and inputs permit; otherwise retain a constrained symbolic result term carrying its result contract.
5. Before final delivery, verify that all result guarantees hold and all captured dependencies remain valid and in scope.

Memoization and incremental cache keys must cover every semantically relevant input, specifically including `quote` runtime dependency identities and target configuration parameters (pointer width, endianness, ABI). Diagnostics must separate three failure classes: **stage-disallowed reads** (attempting to read runtime state at compile time), **undischarged obligations** (missing proof or layout at delivery), and **evaluation failures** (compile-time panic, assertion failure, or domain error).
