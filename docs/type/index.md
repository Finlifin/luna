# Type System

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/type/index.md)

## Overview

A type governs two distinct but connected aspects of a Flurry program: the operations that are valid on a value, and the storage and runtime environment a program must prepare to represent and manipulate that value. Flurry treats types as first-class compile-time values (`Type`), allowing programs to compute types directly during compilation. At the same time, Flurry does not require every type parameter to be reduced to a concrete result before type checking begins: the compiler checks generic and parameterized code directly against known facts—declarations, trait bounds, refinement requirements, structural observations, and verified contracts.

Developers coming from C-family systems languages benefit from keeping three questions strictly separated:

1. **Identity:** Are two expressions of the *same type*?
2. **Compatibility and conversion:** Can a value of one type be passed to an operation expecting another?
3. **Representation:** What memory layout and runtime environment does a value require?

Although these three questions interact, they do not share a single answer. Two structs with identical field names, types, and byte layouts remain distinct nominal types. Conversely, a pointer type can have a statically known, fixed representation size even when the size of the object it points to depends on runtime information. Likewise, a `newtype` shares the direct in-memory representation of its underlying type while establishing an independent nominal identity and separate interface surface.

Flurry's type system is organized around explicit boundaries: between compile-time values and runtime execution, between nominal identity and structural observation, between static proof and deferred instantiation obligations, and between type-level propositions and program-level memory or resource verification.

## Syntax

The productions below serve as the syntactic entry point for type declarations and type constructors. Each chapter specifies its own detailed grammar; `expr`, `parameter`, and `clauses` follow the [Global Syntax](../grammar/syntax).

```text
typealias_def   -> typealias id (<parameter*>)? = expr
newtype_def     -> newtype id (<parameter*>)? = expr
pointer_type    -> *expr
optional_type   -> ?expr
error_type      -> !expr expr
effect_type     -> #expr expr
closure_type    -> %expr expr
refinement_type -> refines { expr } expr
```

In addition to these prefix constructors and nominal type definitions, Flurry uses ordinary expression and call syntax for type computation:

- **Type factories** are written as `pure comptime fn` calls (`PairOf(u32)`).
- **Normal-form heads** are written with angle-bracket applications (`Tuple<u32, bool>`, `Array<u8, 16>`).
- **Data declarations** (`struct`, `enum`, `union`) introduce nominal types with optional `where` clauses for type, value, and `quote` runtime-dependent parameters.
- **Modal and optional types** compose directly on the left of a value type, such as `!IoErr ?u32` or `#Log !DecodeErr Frame`. The four modal types—error (`!ρ A`), effect (`#ε A`), closure (`%c A`), and reachability (`&r A`)—are formalized in [Proposal 0017](../proposal/0017-modal-types.md); optional types (`?T`) independently express layered presence.

## Formal Definition

### Reading Map

The type system specification is organized by the specific engineering and semantic questions each chapter answers:

| Question to Answer | Chapter |
|---|---|
| How do types participate in computation, and where is the boundary with runtime? | [Two-Level Types and Stage Boundaries](2-level-type.md) |
| How are declared types, aliases, newtypes, and factory results compared? | [Type Identity and Type Relations](type-identity.md) |
| How is a cross-session, cross-package, cross-version ABI type hash identity defined? | [Type ID (Unstable)](type_id.md) |
| How are `Any`, parameterization, and control-flow branch joins checked? | [Parameterization and Contextual Checking](comptime-gradual-dependent-type.md) |
| What facts can refinement constraints and propositional contracts supply? | [Refinement Requirements](refined-type.md), [PTC Overview](propositional-constraints/index.md) |
| What exact propositions can the compiler prove and combine? | [Atom Catalog](propositional-constraints/atoms.md), [Theory Solvers](propositional-constraints/theory-solvers.md), [Composition and Diagnostics](propositional-constraints/solver-protocol.md) |
| What can type patterns inspect and bind? | [Type Patterns](type-patterns.md), [Occurrence Typing](propositional-constraints/occurrence-typing.md) |
| How are fields, sizes, alignments, and layouts queried? | [Reflection and Layout](reflection-and-layout.md) |
| Where do members come from, and what do the three reflexive keywords denote? | [Member Projection](member-projection.md), [`Self` / `Itself` / `itself`](self-reference.md) |
| Why do some calls automatically take addresses, dereference, or convert receivers? | [Receiver Adaptation and Implicit Conversions](receiver-adaptation.md) |
| How are implementation parameters recovered and runtime dependencies delivered? | [Substitution and Dependency Delivery](substitution-inference.md), [Traits Overview](../traits/index.md) |
| How are concrete data representations defined? | [`struct`](user-defined-types/structs.md), [`enum`](user-defined-types/enums.md), [`union`](user-defined-types/unions.md), [`newtype` and `typealias`](user-defined-types/newtype-and-typealias.md) |
| How do absence, failure, and algebraic effects enter types? | [Optional Types](qualified-types/optional-type.md), [Error Modal Types](qualified-types/error-type.md), [Effect Modal Types](qualified-types/effect-type.md), [Error and Effect Rows](rows.md), [Handler Type Contracts](handlers.md) |
| How are values carrying runtime object dependencies typed and passed? | [Runtime-Dependent Types](runtime-dependent-type.md), [Closure Modal Types](qualified-types/closure-type.md) |

For end-to-end worked demonstrations, see the [ADD/SUB Fixed-Width Enum](user-defined-types/fixed-width-enum-example.md) tutorial (deriving disjointness and exhaustiveness from concrete bit tables) and [Static-Shaped Tensors](../comptime/static-shaped-tensors.md) (parameterized compile-time shape computation).

### Four Core Principles

Four invariants hold across every chapter of the type system:

1. **Types belong to the compile-time universe.**
   Computing a type may observe compile-time inputs and may preserve a dependency on a runtime object's identity (for example, an allocator handle or a table arena). Preserving a runtime dependency never grants the compile-time evaluator access to that object's future runtime memory contents.

2. **Every operation requires documented evidence.**
   Valid sources of evidence include nominal declarations, established `requires` / `refines` constraints, observed type structure (such as type patterns), verified trait implementations, and verified contracts. When available information is insufficient to prove a proposition, the compiler keeps the fact unknown or rejects the operation—it never fabricates an affirmative or negative conclusion from missing information.

3. **Equality, matching, compatibility, subtyping, and conversion are distinct relations.**
   Each relation has its own formal definition and algebraic properties. The fact that a particular call accepts an argument of type `A` where `B` is expected does not imply `A == B`, nor does it imply that `A` and `B` share storage layout or participate in symmetric substitution.

4. **Every instantiation delivery point must discharge all required obligations.**
   When an executable instance is delivered, every required type, member resolution, concrete layout, runtime environment carrier, and stage obligation must be fully discharged. Retaining symbolic or unknown information at a generic definition site permits modular checking; it never authorizes a compiled program to guess or dynamically fabricate missing static contracts at runtime.

### Separation of Orthogonal Contracts

Type checking interacts with—but does not replace—three sibling verification domains:

| Sibling Domain | What It Governs | Boundary with the Type System |
|---|---|---|
| **Resource Management** | Move semantics (`Once`), initialization, aliasing, pointer validity, and drop elaboration | Types describe what resources exist and which runtime dependencies they reference; having a well-formed type does not by itself prove a pointer is live or unaliased. |
| **Safety Tiers** | `unsafe` boundaries, raw memory operations, and verified contracts | Type compatibility does not waive `unsafe` obligations or precondition proofs. |
| **Trait Resolution & Coherence** | Orphan rules, implementation selection, and associated item delivery | Type identity and structural patterns feed trait lookup, but nominal type equality alone does not synthesize missing implementations. |

### Relation Matrix at a Glance

The table below summarizes why Flurry separates the five core relations across the specification:

| Relation | Directionality | Transitive? | Implies Identical Layout? | Primary Chapter |
|---|---|---|---|---|
| **Equality (`==`)** | Symmetric | Yes | Yes (for concrete runtime types) | [Type Identity](type-identity.md) |
| **Pattern Matching** | Scrutinee $\to$ Pattern | No | No | [Type Patterns](type-patterns.md) |
| **Compatibility** | Context-dependent | No (`Any` is compatible with distinct types) | No | [Parameterization](comptime-gradual-dependent-type.md) |
| **Subtyping (`<:`)** | Source $\to$ Target | Yes (within defined rules) | Not necessarily | [Type Identity](type-identity.md), [Rows](rows.md) |
| **Conversion / Adaptation** | Source $\to$ Target | No (limited chains, explicit casts) | Only for specific rules (e.g., `newtype`) | [Receiver Adaptation](receiver-adaptation.md) |

## Common Examples

### Nominal Identity, Aliases, Newtypes, and Optional Values

The program below combines nominal struct identity, a transparent `typealias`, an opaque `newtype`, explicit `.as(...)` conversion, and native optional types (`?T`). Screen coordinates and world coordinates share the exact same underlying layout (`x: i32`, `y: i32`), yet the API deliberately prevents accidental mixing of the two coordinate spaces:

```flurry
struct Position {
    x: i32,
    y: i32,
}

typealias ScreenPosition = Position;
newtype WorldPosition = Position;

fn locate_marker(visible: bool) -> ?ScreenPosition {
    if visible {
        ScreenPosition { x: 12, y: 8 }
    } else {
        null
    }
}

fn show_world_position(position: WorldPosition) {
    let raw = position.as(Position);
    println("world position: ({}, {})", raw.x, raw.y);
}

fn show_marker(visible: bool) {
    locate_marker(visible) match {
        position? => {
            show_world_position(position.as(WorldPosition));
        },
        null => println("marker hidden"),
    }
}

test {
    show_marker(true);
    show_marker(false);
}
```

Running this test prints `world position: (12, 8)` followed by `marker hidden`.

Notice how each construct obeys the four core principles:

- `ScreenPosition` is an alias for `Position`; it introduces no new identity, so `ScreenPosition { x: 12, y: 8 }` directly constructs a `Position`.
- `WorldPosition` is a `newtype` over `Position`; it establishes an independent nominal identity while guaranteeing identical direct representation. Passing a `ScreenPosition` directly to `show_world_position` without `.as(WorldPosition)` is rejected at compile time.
- The explicit conversion `position.as(WorldPosition)` re-tags the representation according to the `newtype` contract; it assumes an identity numeric mapping here and does not perform coordinate translation or scaling.
- The return type `?ScreenPosition` lifts a valid `ScreenPosition` into the optional result without inventing sentinel coordinates, and `match` unwraps the full coordinate struct without storing any `Type` metadata at runtime.

### Rejected Example: Conflating Layout Similarity with Type Identity

Two independent structs with identical fields are never interchangeable, even when their memory layouts are byte-for-byte identical:

```flurry
struct Meter {
    amount: i32,
}

struct Second {
    amount: i32,
}

fn log_distance(d: Meter) {
    println("distance: {}m", d.amount);
}

fn invalid_call(t: Second) {
    -- Compile error: `Second` and `Meter` have distinct nominal identities.
    log_distance(t);
}
```

### Rejected Example: Ignoring an Error Modal Type

Error modal types (`!E T`) are distinct from their bare value types (`T`). A function returning `!DecodeErr u32` cannot be used as a plain `u32` without explicitly handling or propagating the error row:

```flurry
enum DecodeErr {
    Truncated,
}

fn parse_tag(byte: u8) -> !DecodeErr u32 {
    if byte == 0 {
        error DecodeErr.Truncated
    } else {
        byte.as(u32)
    }
}

fn valid_use(byte: u8) -> u32 {
    parse_tag(byte)! {
        DecodeErr.Truncated => 0,
    }
}

fn invalid_use(byte: u8) -> u32 {
    -- Compile error: expected `u32`, found `!DecodeErr u32`.
    parse_tag(byte)
}
```

### Separating Identity, Compatibility, and Representation in One Example

The snippet below illustrates why the three introductory questions have three independent answers:

```flurry
struct Pixel {
    raw: u32,
}

newtype ColorKey = u32;
typealias SampleWord = u32;

comptime {
    -- Same byte layout (4 bytes), different identity outcomes:
    assumes SampleWord == u32;
    assumes ColorKey != u32;
    assumes Pixel != u32;
    assumes Type.size_of(Pixel) == Type.size_of(u32);
    assumes Type.size_of(ColorKey) == Type.size_of(u32);
}
```

- `SampleWord` and `u32` share **identity**, **compatibility**, and **representation**.
- `ColorKey` and `u32` share **direct representation** (`newtype` guarantee) and have an explicit `.as(...)` conversion path, yet have **distinct nominal identities**.
- `Pixel` and `u32` may happen to share a 4-byte size on the target, yet have **distinct identities** and **no** implicit or direct `newtype` representation cast between them.

### Example Navigation Map

Follow these code paths to see each major type-system mechanism in action:

| Program Pattern | Entry Point |
|---|---|
| Generate field types from compile-time inputs and construct runtime values | [`PairOf` Type Factory](2-level-type.md#common-examples) |
| Query an array normal-form head and extract its length parameter | [Type Patterns](type-patterns.md#common-examples) |
| Build a provable bounds chain for indexed access | [PTC Contract Chain](propositional-constraints/index.md) |
| Decode register indices directly from raw instruction words | [ADD/SUB Decoding](user-defined-types/fixed-width-enum-example.md) |
| Distinguish unchanged, cleared, and updated settings | [Nested Optional Types](qualified-types/optional-type.md) |
| Observe inner and outer handler ordering for same-named effects | [Handler Contracts](handlers.md#common-examples) |
| Index a specific storage column using a runtime-dependent integer handle | [`NodeIndex`](runtime-dependent-type.md#common-examples) |

## Key Differences from Rust, Zig, C, and C++

Developers familiar with other systems languages can use the following mapping to calibrate expectations when reading Flurry's type specification:

| Reference Mechanism | Calibration for Flurry |
|---|---|
| C declared types, `typedef`, and explicit data representation | Compile-time type computation in Flurry is typed evaluation, not preprocessor text substitution; its results participate directly in formal type checking and nominal identity. See [C11 Draft §6.7](https://www.open-std.org/jtc1/sc22/wg14/www/docs/n1570.pdf). |
| Rust nominal data types and generics | Nominal declaration identity is closely analogous. In Flurry, a `Type` parameter carries no implicit layout, sizing, or trait assumptions until declared via clauses or observed via contracts. See [Rust Reference: Types](https://doc.rust-lang.org/reference/types.html). |
| Zig compile-time `type` values | Treating types as values computed at compile time is closely analogous. Flurry additionally checks generic definitions under unknown inputs using propositional requirements and result contracts rather than deferring all checking to monomorphization. See [Zig 0.15.2: Comptime](https://ziglang.org/documentation/0.15.2/#comptime). |
| C++ templates and constraints | Constraints are a helpful conceptual parallel. Flurry's Propositional Type Constraint (PTC) system defines explicit atoms, staged obligation discharge, and a three-valued `Unknown` outcome with its own solver protocol. See [C++ Draft: Constraints](https://eel.is/c++draft/temp.constr). |

## Runtime Implementation Guide

At runtime, a compiled Flurry program delivers value representations and the environments required by operations; it never ships the compiler's `Type` universe or PTC solver inside the executable.

For every delivery site (a concrete function instantiation, struct layout, closure invocation, or trait object), the backend should maintain an explicit delivery checklist:

1. **Primary value representation:** Size, alignment, field offsets, tag niches, and valid bit encodings.
2. **Required runtime environment:** Any `quote` runtime-dependent object references, allocator handles, or captured closure environments.
3. **Call entry points:** Direct function addresses, monomorphized trait implementations, or dynamic interface dispatch tables.
4. **Materialized conversions:** Explicit casts, receiver adaptations, and representation coercions.
5. **Error and effect routing:** Error-row return channels, direct-passing handler pointers, or multi-prompt continuation frames.

Everything statically determined lowers directly to target machine code and static data layouts. Anything requiring a runtime environment must be sourced from a verified, live carrier specified by the delivery plan. Implementations must never fall back to an unspecified dynamic box to paper over an undischarged static obligation.

Zero-overhead environment elimination (such as default global allocators), shared environment carriers, and per-value environment fields are distinct layout strategies. Optimizations may eliminate redundant storage only when they preserve identical value semantics, runtime object dependencies, and handler routing.

## Compiler Implementation Guide

Organize type checking into six independently verifiable contract stages so that each phase produces explicit, inspectable evidence rather than opaque booleans:

1. **Term construction and nominal identity:** Assign stable declaration identities to type definitions and preserve symbolic inputs awaiting later instantiation.
2. **Provenance-tracked fact collection:** Gather facts from lexical scopes, signatures, `where` clauses, and control-flow paths with explicit provenance; emit concrete proof goals for each checked operation.
3. **Explicit resolution records:** Record member origins, trait and associated-item evidence, and exact conversion or adaptation actions; never collapse these distinct decisions into a single "is-compatible" boolean.
4. **Interleaved computation and solving:** Advance compile-time type evaluation and PTC solving together; for deferred obligations, preserve their stage, lexical scope, and runtime/comptime dependencies.
5. **Instantiation and substitution:** Substitute eligible parameters at instantiation sites, resume pending computations, and continue discharging deferred obligations.
6. **Delivery verification:** At representation and codegen delivery points, validate concrete layouts, runtime environment carriers, and effect/error routing, emitting an executable representation plan.

Diagnostics must clearly distinguish the specific contract that failed: nominal type inequality, an unproven propositional requirement (`Unknown` vs. refuted `False`), an illegal runtime layout (such as attempting to store a comptime-only type in a runtime struct), and solver budget exhaustion must each surface distinct, actionable errors:

| Diagnostic Category | Trigger Condition | Expected Guidance |
|---|---|---|
| **Identity mismatch** | Two nominal types or normal-form heads are provably distinct | Show both canonical names/arguments; suggest explicit `.as(...)` only when a legal conversion exists |
| **Unproven requirement (`Unknown`)** | Active context lacks facts to establish a `requires`, trait bound, or pattern | Identify the missing predicate or bound and point to the declaration requiring it |
| **Refuted requirement (`False`)** | Active facts contradict the required proposition or pattern | Highlight the conflicting facts with provenance |
| **Illegal layout / universe violation** | By-value layout cycle or comptime-only type reaching runtime storage | Distinguish cycle/universe error from `is_not_sized` |
| **Solver / expansion budget exhausted** | Finite proof or expansion limit reached | Report exact stalled goal rather than misreporting it as `False` or "no member" |
