# Runtime-Dependent Types

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/type/runtime-dependent-type.md)

## Overview

In high-performance systems programming, a compact handle—such as a 32-bit integer `NodeIndex` or a raw buffer header `Vec`—frequently carries only minimal payload data, yet is meaningful **only** in relation to a specific runtime context object such as an arena, a Structure-of-Arrays (SoA) table, or an allocator instance. Drawing on dependent type theory, Flurry lets types record that exact dependency on a runtime object's **identity**, while operations retrieve the live context object from a statically verified environment plan.

This design cleanly decouples two concerns that traditional layouts often entangle:

1. **Logical association ("which object does this value belong to?"):** Tracked statically in the type (`NodeIndex<storage.ref>`, `Vec<T, .allocator = arena.ref>`), preventing accidental cross-table indexing or cross-allocator deallocation at compile time.
2. **Physical storage ("how many bytes does this value occupy?"):** Determined solely by the value's own data fields (`index: u32`). Depending on a runtime object **never** forces every value to embed an extra pointer field, and **never** forces the value to become dynamically sized.

## Syntax

```text
quote_decl_clause            -> quote decl_clause
type_bound_decl_clause       -> id : expr
lift_type                    -> lift expr
normal_form_head_application -> expr<argument*>
closure_type                 -> %expr expr
```

Parameter and `where` clause syntax follows the [Global Syntax](../grammar/syntax). A `quote` parameter captures a permitted runtime object's **identity** inside the type layer without ever attempting to read that object's future runtime memory contents at compile time.

## Formal Definition

### 1. Dependent Inputs and Identity Semantics

An argument to a parameterized type must be either:

- A **compile-time computable value** (such as a `Type`, a `usize` array length, or a `Symbol`), or
- A **runtime value with a stable identity** passed into a `quote` / `lift` slot.

Five foundational rules govern runtime-dependent inputs:

1. **No compile-time content peeking:** Referencing a runtime object in a type parameter participates in type identity and environment delivery, **never** promoting that object's runtime fields into compile-time constants.
2. **Availability and resource liveness:** Wherever an operation uses the dependency, the object must be legally acquirable via an environment plan and satisfy all resource/liveness contracts. Capturing a runtime dependency in a type **never** extends the lifetime of the referenced object or its underlying allocation.
3. **Identity equality, not value equality:** Two runtime-dependent arguments compare equal if and only if they satisfy the runtime identity contract. Two distinct runtime objects that currently hold byte-for-byte identical contents do **not** have equal type-level identities. Object moves, reassignments, and invalidations are governed by resource contracts; type equality must never substitute raw runtime memory addresses or transient contents for formal identity.
4. **Stable-path requirement for runtime `quote` arguments:** Every runtime argument supplied to a `quote` parameter must come from a **statically stable path**:

| Expression Kind | Permitted as Runtime `quote` Argument? | Reason / Remedy |
|---|---|---|
| Immutable `let` binding (`let s = ...; Ticket<s>`) | **Yes** | Binding cannot be rebound; identity stays fixed for its scope |
| Fixed global / static source (`DefaultAllocator.default`) | **Yes** | Globally fixed identity |
| Immutable dependent parameter (`quote storage: lift *S`) | **Yes** | Parameter identity is fixed across the call |
| Provably stable field or deref projection | **Yes** | Target path cannot change identity |
| Mutable `var` binding (`var p = ...; Ticket<p>`) | **No (rejected)** | Rebinding `p` would split a value's creation identity from its later method/drop environment. **Fix:** snapshot into an immutable binding first (`let snap = p; Ticket<snap>`), so later reassignments to `p` leave `Ticket<snap>`'s environment intact |
| Address of a mutable storage slot (`var owner; owner.ref`) | **Yes** (within `owner`'s valid storage lifetime) | Taking `.ref` refers to the stable storage location itself (mutating `owner`'s fields does not change `owner.ref`'s slot identity) |
| Dereferencing a mutable binding (`p.ref.*`) | **No (rejected)** | Still reads `p`'s mutable current value; cannot be used to circumvent the stability check |

### 2. Runtime-Dependent Allocator Contracts (DR-0012)

Flurry's standard containers (`Box`, `Vec`, `String`, etc.) use the runtime-dependent allocator paradigm (`where .A: Type = std.mem.DefaultAllocator, requires A :- std.mem.Allocator, quote .allocator: lift *A = std.mem.DefaultAllocator.default`). Three formal safety boundaries (DR-0012) govern this paradigm:

- **Trust boundary (A1):** `std.mem.Allocator` is a `pub unsafe trait`, and `RawBlock.from_raw_parts` is an `unsafe fn`. Implementors writing `unsafe impl Allocator` assume the safety invariant that every returned memory block is valid, exclusively owned, properly aligned, and satisfies the requested layout size.
- **Bulk-reset boundary (B1):** Any container carrying `quote .allocator` implicitly depends on that allocator's heap state view for its allocated storage. Under the full HO-DOSL design, bulk reset operations (`reset`, `reset_retain`, `rewind`) on `ArenaAllocator`, `PoolAllocator`, `ScratchAllocator`, `FixedBufferAllocator`, and `CursorAllocator` declare `outcomes kill(self.alloc_state_view())`, statically rejecting any reset while live containers referencing that allocator remain active. Until that HO-DOSL contract wiring is fully connected, those bulk-reset methods remain gated as `unsafe fn`.
- **Leaked-pointer reachability (C1):** `Box.leak(self) -> &alloc *T` and `Box.into_raw(self) -> &alloc *T` must bind the returned pointer's reachability qualifier to `&alloc`:
  - When `alloc` is `std.mem.DefaultAllocator.default`, the pointer belongs to the global indestructible writable region and may freely escape across scopes.
  - When `alloc` is a local arena or stack allocator, attempting to let the leaked pointer escape past `alloc`'s lifetime is statically rejected with error `E7306`.

### 3. Value Body vs. Runtime Environment

Every runtime-dependent value separates cleanly into two parts:

- **Value body (storage payload):** Holds only the struct's declared fields (for example, `index: u32`, occupying 4 bytes).
- **Runtime environment:** Provides the live references needed to interpret or operate on the body. The environment may reside in an enclosing aggregate, be passed as a hidden call argument, refer to a valid static global (such as `DefaultAllocator.default`, costing zero storage and zero passing overhead), or be captured explicitly in a closed carrier (`%env` closure or view) when crossing an escape boundary.

Consequently:

- An array or `Vec` of ten thousand `NodeIndex<storage.ref>` values stores **ten thousand 4-byte integers**, not ten thousand `(u32, *NodeStorage)` pairs, when `storage.ref` is supplied from the shared enclosing scope.
- Whenever a runtime-dependent value crosses out of the scope where its environment is directly accessible (such as returning from a function or capturing into a closure), a legal environment acquisition path **must** be preserved across that boundary. Erasing a type parameter to `Any` or `any` never conjures a missing runtime environment.

## Common Examples

### Structure-of-Arrays (SoA) Storage with Zero-Overhead `NodeIndex`

In this example, `NodeStorage` splits node values and left-child links into separate parallel arrays. `NodeIndex<storage.ref>` stores only a single `u32` index while binding statically to its specific `NodeStorage`; each method touches only the single column it needs:

```flurry
struct NodeStorage {
    values: Array<u32, 3>,
    left_indices: Array<u32, 3>,
}

struct NodeIndex
where quote storage: lift *NodeStorage
{
    index: u32,

    unsafe fn value(*self) -> ?u32 {
        let index = self.index.*;
        if index < 3 {
            storage.*.values[index.as(usize)]
        } else {
            null
        }
    }

    unsafe fn left(*self) -> ?Self {
        let index = self.index.*;
        if index < 3 {
            let child = storage.*.left_indices[index.as(usize)];
            if child < 3 {
                Self { index: child }
            } else {
                null
            }
        } else {
            null
        }
    }
}

test {
    let storage = NodeStorage {
        values: [10, 20, 30],
        left_indices: [3, 0, 1],
    };
    let root = NodeIndex<storage.ref> { index: 2 };

    unsafe {
        root.value() match {
            value? => println("root value: {}", value),
            null => println("invalid root"),
        }

        root.left() match {
            child? => {
                child.value() match {
                    value? => println("left value: {}", value),
                    null => println("invalid child"),
                }
            },
            null => println("no left child"),
        }
    }
}
```

Output: `root value: 30`, then `left value: 20`.

Notice every architectural property demonstrated here:

- `3` is an application-level sentinel encoding "no child"; both methods bounds-check `index < 3` before indexing.
- `value()` reads only `storage.*.values` (never touching `left_indices`); `left()` reads only `storage.*.left_indices` (never touching `values`).
- `NodeIndex`'s physical body contains **only** `index: u32`.
- `left()` returns `?Self`, preserving the exact `storage.ref` identity so the returned child handle remains statically tied to the same `NodeStorage`.
- Raw storage access is isolated inside `unsafe` methods invoked within `storage`'s live scope. (Fixed 3-element arrays keep this example self-contained; scaling to dynamic container columns uses the exact same dependency mechanism, with moves, growth, and deallocation governed by resource contracts.)

### Identity Boundary: Identical Contents Do Not Equate Distinct Storages

Two `NodeStorage` instances initialized with identical arrays still have completely distinct runtime identities:

```flurry
test {
    let first_storage = NodeStorage {
        values: [10, 20, 30],
        left_indices: [3, 0, 1],
    };
    let second_storage = NodeStorage {
        values: [10, 20, 30],
        left_indices: [3, 0, 1],
    };

    let first = NodeIndex<first_storage.ref> { index: 2 };
    let second = NodeIndex<second_storage.ref> { index: 2 };

    unsafe {
        first.value() match {
            value? => println("first: {}", value),
            null => println("invalid"),
        }

        second.value() match {
            value? => println("second: {}", value),
            null => println("invalid"),
        }
    }
}
```

Both prints output `30`, yet `first` has type `NodeIndex<first_storage.ref>` and `second` has type `NodeIndex<second_storage.ref>`. Passing `first` to a function expecting `NodeIndex<second_storage.ref>` is a **compile-time type error**—identical contents never establish runtime identity equality.

### Rejected Example: Using a Reassignable `var` as a `quote` Dependency

```flurry
fn unstable_dependency(a: *NodeStorage, b: *NodeStorage) {
    var current: *NodeStorage = a;

    -- Compile error: `current` is a reassignable `var`, not a stable path.
    -- let bad = NodeIndex<current> { index: 0 };

    -- Valid fix: snapshot into an immutable `let` binding first.
    let snap = current;
    let good = NodeIndex<snap> { index: 0 };

    -- Rebinding `current` later does NOT affect `good`'s environment (`snap` still points to `a`).
    current = b;
}
```

### Contrasting `owner.ref` (Stable Slot Address) vs. `p.ref.*` (Unstable Value Read)

Flurry distinguishes taking the address of a variable's storage location from dereferencing a mutable pointer binding:

```flurry
fn slot_vs_value_stability(other: *NodeStorage) {
    var owner = NodeStorage {
        values: [1, 2, 3],
        left_indices: [3, 0, 1],
    };

    -- Valid: `owner.ref` identifies the fixed stack slot of `owner` for its lifetime;
    -- mutating fields inside `owner` never changes the slot's identity.
    let idx = NodeIndex<owner.ref> { index: 1 };

    var p: *NodeStorage = owner.ref;
    -- Rejected: `p.ref.*` reads the current value of reassignable `p`, so it does NOT
    -- bypass the stability check on `var p`.
    -- let bad_idx = NodeIndex<p.ref.*> { index: 1 };
    p = other;
}
```

### DR-0012 Allocator Safety Boundaries in Practice

The table below summarizes how the three DR-0012 contracts work together on runtime-dependent containers (`Box`, `Vec`, `String`):

| DR-0012 Rule | Governing Construct | Compile-Time Guarantee | Failure Mode |
|---|---|---|---|
| **A1 (Trust boundary)** | `pub unsafe trait Allocator`, `unsafe fn RawBlock.from_raw_parts` | Unsafe memory invariants are isolated strictly inside `unsafe impl Allocator` | Unsound custom allocators must audit `unsafe impl` |
| **B1 (Bulk-reset boundary)** | `reset` / `reset_retain` / `rewind` on `ArenaAllocator`, `PoolAllocator`, `ScratchAllocator`, `FixedBufferAllocator`, `CursorAllocator` | Long-term HO-DOSL `outcomes kill(self.alloc_state_view())` statically forbids resetting while dependent containers live (interim `unsafe fn` gate) | Static rejection of use-after-reset |
| **C1 (Leaked pointer reachability)** | `Box.leak(self) -> &alloc *T`, `Box.into_raw(self) -> &alloc *T` | Global `DefaultAllocator.default` escapes freely; local arena/stack pointers stay bounded by `&alloc` | Static rejection with error `E7306` on local arena escape |

```flurry
-- Illustrating C1 (`Box.leak` reachability bound to `&alloc`):
-- 1. With `DefaultAllocator.default`: `&DefaultAllocator.default *u32` belongs to
--    the global indestructible writable region and may be returned from any function.
-- 2. With a local arena `let arena = ...;`:
--    `Box.leak(local_box)` returns `&arena *u32`. Attempting to return that pointer
--    after `arena` goes out of scope is rejected statically with `E7306`.
```

### Zero Per-Element Pointer Overhead in Shared-Environment Collections

When a collection holds many handles bound to the same `NodeStorage`, the storage layout keeps every element compact while delivering `storage.ref` once from the enclosing scope:

| Type | Physical Size (64-bit target) | Contains Embedded `*NodeStorage`? | Type-Checked Against Wrong Storage? |
|---|---|---|---|
| `NodeIndex<storage.ref>` | `4` bytes (`u32`) | **No** | **Yes** (compile-time error) |
| `Array<NodeIndex<storage.ref>, 1024>` | `4096` bytes (`1024 * 4`) | **No** | **Yes** (compile-time error) |
| Struct manually storing `(u32, *NodeStorage)` per item | `16` bytes (`16384` bytes for 1024 items) | Yes (`4x` memory overhead) | Runtime check only |

### Crossing Function Boundaries While Preserving Environment Acquisition

When a function operates on handles tied to a caller-owned `NodeStorage`, declaring `where quote storage: lift *NodeStorage` passes the storage identity symbolically at compile time and delivers the live pointer via the function's environment plan at runtime:

```flurry
unsafe fn read_both(
    first: *NodeIndex<storage>,
    second: *NodeIndex<storage>,
) -> ?u32
where quote storage: lift *NodeStorage
{
    let a = first.value()?;
    let b = second.value()?;
    a + b
}
```

Notice two consequences of this signature:

1. **Same-storage guarantee:** `first` and `second` are statically proven to belong to the **exact same `storage`**. Passing a `NodeIndex<first_storage.ref>` alongside a `NodeIndex<second_storage.ref>` is rejected at compile time.
2. **Single shared runtime environment:** At runtime, `read_both` receives **one** hidden `*NodeStorage` environment argument shared by both `first` and `second`, rather than storing a `*NodeStorage` inside every `NodeIndex`.

## Key Differences from Rust, Zig, C, and C++

- **C and C++:** C pairs raw integer handles with manually passed context pointers; C++ wraps handles in helper classes or stores pointers inside every handle object. Neither tracks per-instance runtime object identity statically in the handle type without extra per-value storage or ad hoc tag types.
- **Rust:** Rust can emulate some arena-branding patterns via lifetime generativity (e.g., invariant phantom lifetimes), but Rust's generic parameter system does not admit first-class runtime object identities with automatic environment delivery plans. See [Rust Reference: Generic Parameters](https://doc.rust-lang.org/reference/items/generics.html).
- **Zig:** Zig passes explicit allocator or context parameters to every method call manually. Flurry encodes the association in the type itself and delivers the environment automatically through verified plans while keeping the value body lean.

## Runtime Implementation Guide

For every operation consuming a runtime-dependent type, construct an explicit **environment acquisition plan**:

1. **Identify live dependencies:** Enumerate only the runtime identities actually required by the lowered operation.
2. **Source from the nearest valid carrier:** Acquire each dependency from the enclosing aggregate, a hidden call parameter, or a valid static global (`DefaultAllocator.default`).
3. **Close across escape boundaries:** Whenever a dependent value escapes its defining scope, materialize the required environment in an explicit boundary carrier (closure environment or paired return value).
4. **Deliver body + environment together:** Pass the compact value body alongside the acquired environment to the selected operation entry point.
5. **Enforce resource liveness:** Verify pointer/arena liveness and HO-DOSL state-view invariants at every required use site.

**Representation invariants:**

- One shared outer environment may serve arbitrarily many values in a container; eliminating per-value pointer duplication must **never** blur nominal identity distinctions or allow a value to escape without its required environment.
- Hidden call parameters used to deliver environments are calling-convention details—they never appear as user-visible struct fields in reflection or layout queries.

## Compiler Implementation Guide

Flurry represents runtime-dependent types using a **two-layer representation** (detailed in [Representation of Runtime-Dependent Types](../compilation/runtime-dependent-types.md)):

1. **Internable hole-bearing core:** An immutable, hash-consed structural template containing parameter holes.
2. **Reference-side substitution:** Attached at each type reference, mapping each hole to a concrete type, compile-time value, or runtime dependency identity.

Key compiler invariants:

- **Template holes are not mutable inference metavariables:** Sharing the same interned core with two different substitutions does **not** make two types equal.
- **Separate identity from acquisition:** Store type-level runtime dependency identities separately from `environment_plan` acquisition paths. By IIR lowering, the compile-time portion of every type is complete, while valid runtime dependencies remain interpreted through their substitutions and bound environments.
- **Exclude environment-only dependencies from `sizeof` graphs:** Record body-layout dependencies and operation-environment dependencies separately; never pollute the by-value layout cycle/size graph with pure runtime environment parameters (so `NodeIndex<storage.ref>` still has fixed size 4 bytes).
- **Per-use-site supply/demand table:** At every use site, match `(required dependencies)` against `(acquirable environments)` in dependency order. When delivery fails, diagnose both the original binding source and the exact boundary across which delivery broke.
- **Preserve identity without collapsing to constants:** Instantiation preserves symbolic runtime identity rather than reducing it to a raw runtime address constant. Environment-sharing optimizations must prove that all participating values reference the **exact same dependency identity**—never merging merely because two parameters share the same source name.

**Acceptance checklist:** Implementations must verify all five core invariants end to end:

| # | Acceptance Invariant | Verification Criteria |
|---|---|---|
| 1 | **Distinct storages never mix** | Equal-valued indices bound to `first_storage.ref` and `second_storage.ref` are statically rejected as unequal types |
| 2 | **Zero per-element pointer overhead** | Shared outer environments store zero extra pointer bytes per element in arrays/containers |
| 3 | **Fixed-size body + runtime dependency** | `Type.size_of(NodeIndex<storage.ref>) == Type.size_of(u32)` while still checking `storage` identity |
| 4 | **Escape enforces environment delivery** | Values crossing scope boundaries either preserve a valid carrier or fail statically at the escape boundary |
| 5 | **Single-column SoA isolation** | Reading `value()` touches only the `values` column and never forces loading `left_indices` |

### Worked Two-Layer Representation Trace

Consider two expressions referencing `NodeIndex`: `let a = NodeIndex<first_storage.ref> { index: 2 };` and `let b = NodeIndex<second_storage.ref> { index: 2 };`.

```text
Interned Core (shared immutable template):
  CoreId(#42) = StructTemplate(
      decl = NodeIndex,
      holes = [Hole(0): quote lift *NodeStorage],
      body_fields = [index: u32],
  )

Reference-Side Substitutions (distinct per type reference):
  TypeRef(a) = (core = #42, subst = { Hole(0) -> RuntimeId(first_storage.ref) })
  TypeRef(b) = (core = #42, subst = { Hole(0) -> RuntimeId(second_storage.ref) })
```

Step-by-step compiler checks using this representation:

1. **Equality check (`TypeRef(a) == TypeRef(b)`):** Both share `core = #42`, so the checker compares `subst[Hole(0)]`: `RuntimeId(first_storage.ref) != RuntimeId(second_storage.ref)` $\to$ **distinct types**.
2. **Layout query (`Type.size_of(TypeRef(a))`):** Consults only `body_fields = [index: u32]` (never adding `Hole(0)` to the `sizeof` dependency graph) $\to$ **4 bytes**.
3. **Method call (`a.value()`):** Requires `RuntimeId(first_storage.ref)` in its use-site supply/demand table, locates `first_storage.ref` in the active lexical frame, verifies liveness, and delivers it as the operation's environment argument.
4. **Escape check:** If `a` is returned past the scope where `first_storage` is destroyed, the supply/demand table has no valid surviving carrier for `RuntimeId(first_storage.ref)` $\to$ **static rejection at the return boundary**, naming both `first_storage` and the crossed scope boundary.

### Diagnostic Checklist for Runtime-Dependent Type Failures

| Failure Condition | Required Diagnostic Details |
|---|---|
| **Unstable `quote` argument (`var p` or `p.ref.*`)** | Point to the mutable binding and suggest snapshotting via `let snap = p;` |
| **Cross-object mismatch (`NodeIndex<a.ref>` vs. `NodeIndex<b.ref>`)** | Identify both runtime dependency identities and clarify that identical contents do not equate them |
| **Escaping dependency (`E7306` / broken carrier)** | Show the dependency's defining scope and the return/closure boundary it attempted to cross |
| **Bulk reset while containers live (DR-0012 B1)** | Point to the live container referencing the allocator's state view and the conflicting `reset` call |

### Separation Between Body Representation and Environment Dependencies

Keeping body-layout dependencies separate from operation-environment dependencies guarantees that:

1. Querying `Type.size_of(NodeIndex<storage.ref>)` inspects only `index: u32` and never chases `storage.ref` into the layout graph.
2. Changing the runtime environment carrier strategy (static global vs. hidden parameter vs. enclosing struct) preserves identical nominal type identity and source-level semantics.
3. Hidden runtime environment parameters never leak into `meta.struct_field_names` or `meta.struct_field_types`.
