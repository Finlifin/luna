# Type ID (Unstable)

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/type/type_id.md)

> **Status: Unstable**
> This document specifies the in-design ABI-level `type_id` mechanism, which is a prerequisite for Flurry's future ABI stability guarantees. The exact hash primitive, canonical serialization byte format, attribute-inheritance declaration protocol, `__flurry_stable_since` validation rules, runtime reflection entry points, and `!E T` sentinel encoding are **not yet frozen and not yet wired end to end in the compiler**. Until stability is formally declared, any cross-version detail may evolve alongside implementation.

## Overview

`type_id` is a deterministic **128-bit Merkle hash identity for concrete `Type`s** designed to remain meaningful across **compilation sessions, package boundaries, and package versions**. It is strictly an **ABI-level identity**. Whenever independently compiled binaries or cross-version library boundaries must agree on whether two concrete types are identical and layout-compatible at runtime—such as error branch tags in error-qualified types (`!E T`), cross-package error propagation, or future stable binary interfaces—compile-time nominal handles alone cannot align independently compiled artifacts. A deterministic 128-bit Merkle digest binds a type's canonical identity and its physical layout commitment together.

`type_id` and compile-time semantic type identity (see [Type Identity and Type Relations](type-identity.md)) operate on **orthogonal layers**:

| Layer | Mechanism | Purpose | Non-Goal |
|---|---|---|---|
| **Compile-time semantic layer** | Nominal declarations, normal-form heads, semantic arguments, and PTC proofs | Static type equality (`==`), generic checking, trait resolution, pattern matching | Never replaced or approximated by a 128-bit hash |
| **ABI delivery layer** | 128-bit Merkle `type_id` | Cross-session / cross-package identification and layout compatibility verification for concrete deliverable types | Never used as a substitute for compile-time semantic equality proofs or open generic comparison |

## Syntax

`type_id` introduces **no** new surface type operators. Version anchoring is declared using the standard attribute wrapper `attrs.stable_since("...")` (exported by `attrs` and `attrs.prelude`, constructing the `{ __flurry_stable_since: version }` metadata object; see [Attribute System](../comptime/attribute.md)):

```text
attribute     -> ^expr
configuration -> .id expr
```

Attach the attribute wrapper directly above a type declaration or normal-form type constructor:

```flurry
^attrs.stable_since("1.0.0")
pub struct Example { ... }
```

Versioned path notation used later in this document—such as:

```text
std@"1.0.0".collections.Vec<u32, .A = DefaultAllocator, .allocator = DefaultAllocator.default>
```

is **specification notation describing the canonical hash input** constructed internally by the compiler. Users do **not** write `@"1.0.0"` path syntax in Flurry source code.

## Formal Definition

### 1. 128-Bit ABI Identity and Preconditions

For every concrete type with a deliverable ABI representation on a given target platform, `type_id` deterministically computes a **128-bit integer digest** subject to two mandatory preconditions:

1. **Cross-session and cross-unit determinism:** The digest depends **exclusively** on canonical type identity, canonical package path and effective version, target ABI layout, and transitive symbol dependencies. It must **never** depend on session-local IDs (`HirId`, `OwnerId`, `DefId`), host process memory addresses, hash-table iteration order, or file scan order.
2. **Concrete instantiation precondition:** Only a fully instantiated concrete type with a definite declaration origin and concrete target layout (including concrete global environment identities where runtime-dependent parameters exist) has a well-defined cross-session `type_id`. Open generic parameters and unresolved inference metavariables do **not** possess a cross-version ABI `type_id`.

### 2. Merkle Tree Hash Inputs (Three Mandatory Components)

`type_id` is computed recursively as a **Merkle tree digest**. All three components below **must** enter the hash input for every concrete type node:

| Input Component | Mandatory Contents | Role in ABI Safety |
|---|---|---|
| **Full Canonical Path & Effective Version** (`FullPath`) | Package name, effective version (defaults to the current package version; uses `__flurry_stable_since` when annotated), canonical module path, declaration name, and all canonical arguments (type arguments, `comptime` value arguments, and canonical lifted runtime-dependency paths) | Distinguishes originating package, version lineage, nominal module identity, and parameterized instantiation |
| **Target ABI Layout** (`Layout of Type`) | Target-specific byte size, alignment, representation strategy (default, `packed.byte`, `packed.bit` including logical bit width `W` and field bit offsets, `C`, fixed-width enum bit widths, tagged-union tag/payload format, pointer/`BitVec` widths), physical field offsets, variant discriminants, and payload layouts | Guarantees that **any** physical memory-layout change automatically produces a different `type_id` |
| **Every Symbol Dependency** | Recursive `type_id` / canonical identities of every field type, enum variant payload, primitive or wrapped underlying type, type/value argument, normal-form head, and associated constraint symbol | Completes the Merkle tree so any deep transitive change propagates upward to the root digest |

#### Conceptual Merkle Node Structure

For any concrete nominal type `T`, the conceptual canonical serialization fed into the 128-bit domain-separated hash function has the following structure:

```text
MerkleInput(T) = DomainTag(kind(T))
              || CanonicalFullPath(pkg, effective_version, mod_path, decl_name, canonical_args)
              || CanonicalLayout(target_triple_abi, size, align, repr_strategy,
                                 field_or_bit_offsets, variant_discriminants, payload_layouts)
              || CanonicalChildren([
                     MerkleRef(field_0_type),
                     MerkleRef(field_1_type),
                     ...
                     MerkleRef(arg_0),
                     ...
                 ])
```

Where `MerkleRef(child)` resolves to:

- A **canonical back-edge token** `BackRef(depth)` if `child` is already present on the active preorder visit stack (at relative stack depth `depth`);
- Otherwise, the recursively computed **128-bit `type_id(child)`** (or canonical value/symbol encoding for compile-time value arguments and lifted global runtime paths).

#### Additional Canonicalization Rules

- **Canonical parameterized example:** `std@"1.0.0".collections.Vec<u32, .A = DefaultAllocator, .allocator = DefaultAllocator.default>` simultaneously encodes the publishing package `std` at effective version `"1.0.0"`, canonical path `collections.Vec`, element type `u32`, named type argument `.A = DefaultAllocator`, and canonical global environment `.allocator = DefaultAllocator.default`, combined with `Vec`'s target layout and dependency Merkle subtrees.
- **`typealias` vs. `newtype`:**
  - `typealias` is completely transparent both semantically and at the ABI level: computing `type_id` unwraps the alias and produces the **exact same `type_id`** as its target type.
  - `newtype` preserves its own `FullPath` and declaration identity as an independent Merkle node while incorporating its underlying type's `type_id` and layout as a Merkle child, producing a **distinct `type_id`**.
- **Runtime-dependent arguments:** Globally nameable lifted sources (such as `std.mem.DefaultAllocator.default`) possess a canonical module path and yield cross-package, cross-session stable `type_id`s. Local stack-frame, heap, or reference-bound runtime dependencies are distinguished strictly by local runtime object identity within their scope (see [Runtime-Dependent Types](runtime-dependent-type.md)) and never acquire a cross-session static path identity.
- **Deterministic termination on recursive types:** For pointer-recursive or mutually recursive nominal types (such as `struct Node { value: u32, next: ?*Node }`), traversal maintains a fixed preorder visit stack and encodes every back-edge as a canonical **cycle depth / back-reference index** (honoring the rule that pointers never infinitely unfold pointee bodies while preserving exact cycle topology). Every legal recursive type therefore terminates in finite steps with a deterministic digest.

#### Walkthrough: Recursive Type Back-Edge Encoding

Consider a self-referential linked list node:

```flurry
struct Node {
    value: u32,
    next: ?*Node,
}
```

When computing `type_id(Node)`:

1. Push `Node` onto the preorder visit stack at depth `0`.
2. Serialize `Node`'s canonical `FullPath` and its target `Layout` (byte size, alignment, and offsets of `value` and `next`, noting that `?*Node` has pointer width without expanding `Node`'s body).
3. Traverse child `value: u32` $\to$ emit `type_id(u32)`.
4. Traverse child `next: ?*Node` $\to$ emit optional-pointer wrapper tags, then encounter `Node` already on the visit stack at relative depth `0` $\to$ emit `BackRef(0)` instead of recursing infinitely.
5. Pop `Node` and finalize the 128-bit digest.

If two structs `A` and `B` are mutually recursive (`A` points to `B`, `B` points to `A`), starting from `A` visits `[A, B]` and encodes the return edge to `A` at depth `1`, while starting from `B` visits `[B, A]` and encodes the return edge to `B` at depth `1`—producing two distinct, deterministic, finite 128-bit digests.

### 3. `attrs.stable_since` and the Four-Part Stability Contract (Unstable)

`attrs.stable_since(version: str) -> Object` wraps the internal attribute key `__flurry_stable_since: str` (argument validation and version-format rules remain under active evolution):

- Annotating `Vec` with `^attrs.stable_since("1.0.0")` anchors its canonical path prefix to `std@"1.0.0".collections.Vec` even when compiled later inside `std@"1.2.0"`.
- **Four-part joint stability contract (automatic safety net):** Anchoring `attrs.stable_since` **never** forces stale compatibility onto an incompatible layout. A type compiled in an older package version and a newer package version yields the **same `type_id` if and only if all four conditions hold simultaneously**:
  1. The effective version string specified by `__flurry_stable_since` is unchanged;
  2. The canonical package name, module path, and declaration name are unchanged (re-exporting under an alias does not change the original declaration's canonical path);
  3. The concrete instance's target ABI layout (size, alignment, offsets, discriminant/payload encoding) is unchanged;
  4. Every transitive symbol dependency (all field types, variant payloads, and type arguments' `type_id`s) is unchanged.
- If `std@"1.2.0"` retains `^attrs.stable_since("1.0.0")` on `Vec` while accidentally adding/removing a field, changing alignment, or altering a nested dependency's layout, the Merkle hash **immediately produces a brand-new `type_id`**, preventing incompatible binary representations from colliding at an ABI boundary.

#### Stability Verification Matrix (`pkg@"1.0.0"` → `pkg@"1.2.0"`)

| Change Between `1.0.0` and `1.2.0` | `^attrs.stable_since("1.0.0")` Present? | `type_id` Preserved? | Rationale |
|---|---|---|---|
| Pure implementation change in methods; fields & layout unchanged | Yes | **Yes** | All four parts of the joint contract hold |
| No layout change, but `^attrs.stable_since` omitted | No | **No** | Effective version advances from `"1.0.0"` to `"1.2.0"` |
| Re-exported under a new public alias in another module | Yes | **Yes** | Canonical declaration path is unchanged; alias is transparent |
| Added/reordered a field or changed `packed.bit` bit offset | Yes | **No** | Target ABI `Layout` input changed |
| Changed a nested field type's layout in a dependency package | Yes | **No** | Child Merkle `type_id` changed and propagated upward |
| Renamed the declaring struct or moved its defining module | Yes | **No** | Canonical `FullPath` changed |
| Bumped attribute to `^attrs.stable_since("1.2.0")` | Yes (changed) | **No** | Effective version string changed intentionally |

### 4. Automatic Attribute Propagation from Normal-Form Definitions to Instances (Unstable)

An `attrs.stable_since` (`__flurry_stable_since`) attribute attached to a **normal-form definition**—including parameterized `struct`, `enum`, `newtype`, or `pure comptime fn<...> -> Type` normal-form type constructors—**propagates automatically** to every concrete type instance constructed from that definition.

Thus, placing `^attrs.stable_since("1.0.0")` once on `Vec` causes `Vec<u32, ...>`, `Vec<str, ...>`, and all other concrete instances to inherit the `"1.0.0"` stability anchor automatically without annotating each use site.

**General architecture requirement (no one-off special cases):** Many standard-library and compiler attributes—such as layout hints, ABI policies, and export/diagnostic metadata—require this exact same definition-to-instance propagation behavior. The compiler must therefore implement definition-to-instance propagation as a **general mechanism in the attribute system**, compatible with [Attribute System](../comptime/attribute.md)'s existing inner-to-outer merge precedence (instance-local overrides win over definition-level inherited attributes), rather than hard-coding a special case solely for `__flurry_stable_since`.

### 5. Relationship to Error-Qualified Type (`!E T`) ABI (Unstable)

In the ABI design for error-qualified types `!E T` (see [Error-Qualified Types](qualified-types/error-type.md) and [Error Handling](../algebraic-effect-and-delimited-continuation/error-handling.md)):

- **Zero tag reserved for `Ok`:** The success branch **always** uses discriminant `0`, even when an error payload has the exact same type as the success payload `T`.
- **Non-zero tags for error branches:** Every error branch uses a **non-zero** discriminant determined by the complete error type and its runtime environment:
  - **Closed types and canonical global sources** use their cross-session 128-bit Merkle `type_id`. When hashing an entire error-qualified result type `!E T`, the error members' full sub-digests are **sorted canonically** so the result does not depend on session declaration order or source row ordering; the success payload `T` enters the digest separately.
  - **Local runtime-dependent error types** (such as `ArenaErr<a.ref>`) receive scope-local discriminants valid strictly within the relevant call scope, preserving full type structure and canonicalized binding identity (two paths with identical runtime addresses or contents cannot share a tag). Internal closed rows may also use non-zero positional indices, provided row extension, reordering, and forwarding remap discriminants strictly by complete error identity.
- **Export restriction:** Local scope-bound discriminants can **never** be exported as stable `type_id`s. Cross-package stable ABIs and `^attrs.stable_since` declarations must not capture caller-local runtime objects; any interface requiring such a dependency must abstract it explicitly through a `quote` parameter and deliver both the binding and its discriminant mapping across the call boundary.

#### Discriminant Representation Comparison for `!E T`

| Branch / Error Kind | Discriminant Tag | Cross-Session Stable? | Row-Embedding Behavior |
|---|---|---|---|
| Success branch (`Ok(T)`) | Always `0` | Yes | Remains `0` across all embeddings (even if an error shares payload type `T`) |
| Closed or global-environment error (e.g., `IoErr`, `AllocErr`) | Non-zero 128-bit Merkle `type_id` | Yes | Preserves tag directly without positional remapping; canonical sorted order in outer `!E T` hash |
| Local runtime-dependent error (e.g., `ArenaErr<a.ref>`) | Scope-local non-zero discriminant | **No** (scope-local only) | Must remap strictly by complete error identity and binding identity across row extension, reordering, and forwarding |
| Internal closed-row optimization | Non-zero positional index (`1..=N`) | Internal to closed boundary | Remaps explicitly whenever crossing into an open row or wider error set |

## Common Examples

> **Implementation note:** The current compiler accepts version strings in `attrs.stable_since("...")`, and evaluating `'attribute` on a concrete instance or its transparent alias reads the merged attributes from its normal-form head declaration. Cross-package version pinning and full 128-bit Merkle digest computation below represent the target ABI design and are not yet wired end to end.

### Cross-Version Anchoring with Automatic Layout Safety

```flurry
-- Assume package `std` is currently at version "1.2.0".
-- Because `^attrs.stable_since("1.0.0")` is present, the canonical path prefix
-- remains anchored at `std@"1.0.0".collections.Vec`.
^attrs.stable_since("1.0.0")
pub struct Vec
where
    T: Type,
    .A: Type = DefaultAllocator,
    quote .allocator: lift *A = DefaultAllocator.default,
{
    ...
}
```

- Between `std@"1.0.0"` and `std@"1.2.0"`, if `Vec<u32, .A = DefaultAllocator, .allocator = DefaultAllocator.default>` keeps identical field layout and identical dependency layouts (`u32`, `DefaultAllocator`), both versions emit the **exact same 128-bit Merkle `type_id`**.
- If a later edit adds a field, changes alignment, or alters a nested field's type, the layout and dependency inputs change, immediately rotating the `type_id` even if `^attrs.stable_since("1.0.0")` was left in source.

### Automatic Propagation from Normal-Form Type Constructors

```flurry
^attrs.stable_since("1.0.0")
pub pure comptime fn TaggedBuffer<T: Type> -> Type {
    struct Impl {
        len: usize,
        ptr: *T,
    }
    Impl
}

-- `TaggedBuffer<u32>` automatically inherits `__flurry_stable_since: "1.0.0"`.
typealias U32Buf = TaggedBuffer<u32>;
```

Both `TaggedBuffer<u32>` and its transparent alias `U32Buf` expose the propagated `__flurry_stable_since: "1.0.0"` attribute to `type_id` computation and downstream ABI consumers.

### Rejected Pattern: Exporting a Caller-Local Runtime Dependency Under a Stable ABI

```flurry
struct LocalArena {
    cursor: usize,
}

struct ArenaErr
where quote arena: lift *LocalArena
{
    code: u32,
}

-- An error type parameterized by a caller-local `arena.ref` has only a scope-local
-- discriminant; it cannot be exported as a cross-package stable `type_id` without
-- abstracting `arena` explicitly via a `quote` parameter at the interface boundary.
```

### Canonical Sorting of `!E T` Error Digests

Consider two functions in different modules returning the exact same two closed error types written in opposite orders:

```flurry
enum ParseErr { BadSyntax, }
enum IoErr { UnexpectedEof, }

typealias OrderA = ![ParseErr, IoErr] u32;
typealias OrderB = ![IoErr, ParseErr] u32;
```

When computing the 128-bit ABI digest of `OrderA` and `OrderB`:

1. Compute the independent 128-bit Merkle digests `id_parse = type_id(ParseErr)` and `id_io = type_id(IoErr)`.
2. Sort `[id_parse, id_io]` strictly by their canonical 128-bit unsigned digest values (independent of source spelling, row order, or session-local `DefId`).
3. Combine the sorted error digest list with `type_id(u32)` as the success payload child.

Consequently, `type_id(OrderA) == type_id(OrderB)` holds deterministically across compilation units and packages.

### `typealias` Transparency vs. `newtype` Isolation in `type_id`

```flurry
^attrs.stable_since("1.0.0")
pub struct Record {
    id: u64,
    flags: u32,
}

pub typealias RecordAlias = Record;

^attrs.stable_since("1.0.0")
pub newtype ArchivedRecord = Record;
```

Under the Merkle tree rules:

- `RecordAlias` unwraps transparently to `Record`, so `type_id(RecordAlias) == type_id(Record)`.
- `ArchivedRecord` forms an independent Merkle node whose own `FullPath` (`pkg@"1.0.0".mod.ArchivedRecord`) hashes over `Record`'s layout and `type_id(Record)` as a child dependency. Consequently, `type_id(ArchivedRecord) != type_id(Record)`, and any layout change to `Record` automatically propagates upward and changes `type_id(ArchivedRecord)` as well.

### Inner-to-Outer Attribute Merge Precedence on Constructed Instances

When a normal-form definition carries inherited attributes (such as `^attrs.stable_since("1.0.0")` alongside layout or export metadata), instance-level attributes merge **inner-to-outer** so explicit instance overrides take priority over definition defaults while preserving unrelated inherited keys:

| Attribute Layer | Example | Precedence |
|---|---|---|
| **Instance-local annotation** (innermost) | Explicit override on a specific specialized wrapper or instance | Highest (wins on key collision) |
| **Normal-form definition annotation** | `^attrs.stable_since("1.0.0")` on `struct Vec` or `pure comptime fn TaggedBuffer<T>` | Inherited automatically by every constructed instance |
| **Package default version** (outermost fallback) | Current package manifest version (e.g., `"1.2.0"`) when `__flurry_stable_since` is absent | Fallback when no explicit stability anchor exists |

## Key Differences from Rust, Zig, C, and C++

| Language Mechanism | Provided Capability | Key Difference from Flurry `type_id` (Unstable) |
|---|---|---|
| Rust `std::any::TypeId` | Unique type identifier within a single compilation | Explicitly **unstable across compiler versions and builds**, with no layout or package-version Merkle verification contract. See [Rust `std::any::TypeId`](https://doc.rust-lang.org/std/any/struct.TypeId.html). |
| C++ `std::type_info` | Linker/RTTI descriptor object per type | Comparison semantics depend on implementation and symbol visibility; provides no layout-fingerprinted 128-bit Merkle digest or version-anchoring switch. See [C++ Draft: `type_info`](https://eel.is/c++draft/type.info). |
| Zig `comptime type` | First-class compile-time type values | Includes no built-in cross-version 128-bit layout Merkle digest or automatic definition-to-instance attribute propagation contract. See [Zig 0.15.2: Comptime](https://ziglang.org/documentation/0.15.2/#comptime). |
| C | No language-level runtime or ABI type ID | Cross-library struct compatibility relies entirely on manual header conventions and hand-maintained version integers rather than compiler-computed layout digests. |

## Runtime Implementation Guide

Until the final specification freezes, runtime implementations must maintain three strict isolation rules:

1. **Consume digests strictly as opaque equality tokens:** Runtime code may compare 128-bit `type_id` values for equality (for instance, matching `!E T` error tags or dispatching at future dynamic boundaries), but must **never** attempt to invert a 128-bit digest to reconstruct field lists, constructors, or compile-time type proofs.
2. **Reserve `0` for `Ok`, guarantee non-zero `type_id`s:** Value `0` is permanently reserved for the `Ok` branch of `!E T`. No concrete type may ever receive `type_id == 0` (any accidental all-zero hash output must remap deterministically to a non-zero sentinel) so runtime checks distinguish `Ok` from any error tag without an extra discriminant bit.
3. **Explicitly unfrozen runtime/interface boundaries:**
   - Exact 128-bit hash algorithm and Domain Separation Tags (DSTs);
   - Exact deterministic remapping rule for accidental all-zero digest outputs;
   - Whether and how user-facing reflection entry points (such as `Type.id_of(T)`) are exposed and across which stages (`comptime`-only vs. runtime constant materialization);
   - Binary encoding of cross-package dynamic loading or versioned ABI descriptor tables.

## Compiler Implementation Guide

This specification is currently in its unstable design and layering phase. Four compiler subsystems remain to be wired end to end:

1. **Package version metadata plumbing:** The driver and package-graph loader must expose each package's canonical name, current semantic version, and canonical export path to FCU / `SemanticPool`.
2. **General normal-form attribute propagation (Elaboration / Attrs):** Provide a uniform definition-to-instance propagation protocol across `struct`, `enum`, `newtype`, and `pure comptime fn<...> -> Type` constructors, respecting inner-to-outer instance override precedence.
3. **Canonical Merkle serialization and digest service (`TypeIdWorld`):** Build a single `type_id` query entry point layered over `SemanticPool` and `LayoutWorld` (see [Type Reflection and Layout](reflection-and-layout.md)):
   - Canonicalize `FullPath` (package name + `__flurry_stable_since` or package version + canonical module path + declaration name + canonical argument list and global lifted sources);
   - Query the finalized target `LayoutPlan` (size, alignment, representation strategy, physical offsets, bit offsets for `packed.bit`, enum discriminants);
   - Recurse across fields, variant payloads, primitive/wrapped dependencies, and symbol dependencies using a preorder visit stack that deterministically encodes recursive back-edges;
   - Hash a domain-separated canonical byte stream into 128 bits, ensuring zero jitter from AST/HIR traversal order or non-canonical display formatting.
4. **ABI downstream consumers (Host / LLVM):** Once the three layers above are live, migrate `!E T` error-qualified lowering (propagation, `catch`/handling, row embedding, and remapping) from local positional tags to `0` (`Ok`) + non-zero 128-bit `type_id` (`Error`) tags.

### Incremental Invalidation Discipline for `TypeIdWorld`

Because `type_id` sits downstream of both `SemanticPool` and `LayoutWorld`, incremental queries must key `TypeIdWorld` on every true semantic input:

| Dependency Edge | Triggers `type_id` Recomputation? | Notes |
|---|---|---|
| Change in target triple, pointer width, or alignment rules | **Yes** | Alters `LayoutPlan` input |
| Change in any field type, variant payload, or `packed.bit` offset | **Yes** | Alters `LayoutPlan` and child Merkle digests |
| Change in package version (when `attrs.stable_since` is absent) | **Yes** | Alters `FullPath` effective version |
| Change in package version (when `attrs.stable_since` is anchored and layout/deps unchanged) | **No** | Produces identical canonical `FullPath`, layout, and children |
| Reformatting, comment edits, or unrelated method body edits | **No** | Never enters canonical Merkle byte stream |
| Change in compiler file scan order or session-local `HirId` numbering | **No** | Strictly excluded from canonical serialization |

---

**Current Overall Status Summary:** This specification is **unstable**. `library/attrs` currently provides the `attrs.stable_since("...")` wrapper constructor (emitting `{ __flurry_stable_since: ... }`), while the hash primitive and canonical byte encoding remain unfrozen, general normal-form attribute propagation is not yet implemented, and package version metadata plus `!E T` 128-bit `type_id` tags have not yet been integrated into `TypeIdWorld` and the LLVM backend.

| Design Piece | Current Status |
|---|---|
| `attrs.stable_since("...")` attribute constructor | Implemented in `library/attrs` (emits `{ __flurry_stable_since: ... }`) |
| `'attribute` lookup reading normal-form head attributes on instances & transparent aliases | Implemented in compiler |
| General normal-form definition-to-instance attribute propagation | Planned (design active, not yet wired) |
| Exact 128-bit hash primitive, DSTs, and zero-remapping sentinel | Unfrozen (pending ABI freeze) |
| `TypeIdWorld` Merkle service & package-version metadata plumbing | Planned (not yet wired) |
| `!E T` migration from local positional tags to `0` (`Ok`) + 128-bit `type_id` (`Error`) | Planned (downstream of `TypeIdWorld`) |

### Non-Negotiable Invariants Already Fixed by Design

Even before the hash primitive and byte serialization freeze, four architectural invariants are fixed and will not be weakened during stabilization:

1. Compile-time semantic type equality (`==`) never delegates to 128-bit hash equality.
2. `0` is always reserved for the `Ok` branch of `!E T`; every concrete `type_id` is strictly non-zero.
3. `^attrs.stable_since` never overrides a physical layout or Merkle dependency change.
4. Normal-form definition-to-instance attribute propagation is implemented generically across the attribute system, never as a single-purpose hack for `__flurry_stable_since`.
