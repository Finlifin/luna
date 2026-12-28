# Representation of Runtime-Dependent Types

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/compilation/runtime-dependent-types.md)

## Overview

Two sensors can share the exact same in-memory data layout while depending on two completely different runtime calibration objects. A scalable compiler should intern and share the duplicated structural type definition without erasing which runtime object each specific value depends on.

To satisfy both goals simultaneously, Flurry separates type representation into two layers:

1. An **immutable, internable holed template (`TypeCore`)** capturing the shared structural type and explicit hole signatures;
2. A **reference-side substitution (`TypeRef = (core, σ)`)** binding each hole to its concrete compile-time value or runtime dependency identity.

Sharing `core` maximizes memory compactness and structural cache hits, while `σ` preserves exact runtime object identity across calls, aggregates, and cleanups.

## Syntax

```text
quote_decl_clause -> quote decl_clause
lift_type -> lift expr
normal_form_head_application -> expr<argument*>
```

Holes, `TypeCore` templates, and reference-side substitutions are internal compiler representations that add no new surface syntax. User-facing rules for `quote` runtime-dependent parameters and `lift` types are specified in [Runtime-Dependent Types](../type/runtime-dependent-type.md).

## Formal Specification

### Type Dependencies vs. Runtime Object Contents

A Flurry type may depend on either a `comptime`-computable input or a runtime value possessing a stable **identity**. Participating in a type and its operation environment does **not** promote a runtime object's contents into compile-time constants:

- **Identity is stronger than value equality**: Two runtime objects having the same type, identical current field values, or structurally similar access paths are still distinct dependencies unless proven to name the same identity.
- **No silent rebinding**: Once a value's type fixes a runtime dependency identity, the type checker may never silently rebind it to a different object merely to make an interface match.
- **Three-step admission when constructing a runtime dependency**:
  1. Identify `quote` argument positions from the callee or type signature;
  2. Verify that the supplied expression path denotes a stable identity;
  3. Construct the reference-side environment substitution `σ`.
- **Mutable `var` bindings are rejected as direct identities**: For a reassignable local `var`, its local stack slot index cannot represent a single stable value identity across all assignment points, and the compiler does **not** silently allocate a hidden snapshot copy. Diagnostics must explicitly identify the mutable `var` binding and advise fixing the read into an immutable `let` binding first.
- **Address-taking reachability and `.ref` / `.*` cancellation**: When forming a pointer-based runtime dependency via `.ref`, the compiler checks the reachability and validity of the underlying storage location. Paired address-of and dereference operations (for example, `(x.ref).*` or `(p.*).ref`) must be cancelled algebraically *before* judging path stability so redundant syntactic indirections do not distort identity checks.

| Supply Expression | Path Stability Verdict | Compiler Action |
|---|---|---|
| Immutable `let cal` (value or pointer) | Stable | Admit directly as `R_cal` |
| `let cal; cal.ref` (reachable storage) | Stable | Verify storage reachability; preserve address-taking in delivery plan |
| `let pair; pair.right` (immutable projection) | Stable | Record both base binding and `.right` field index in delivery plan |
| `(p.ref).*` or `(x.ref).*` | Cancel `.ref`/`.*` first | Judge stability of the simplified path after cancellation |
| Reassignable `var cur` | **Unstable (Rejected)** | Diagnose mutable `var` binding; suggest `let fixed = cur;` without implicit snapshotting |

### Value Body vs. Runtime Environment

Runtime-dependent values cleanly separate **what is stored per value** from **what is supplied by the enclosing environment**:

- **Value body**: Stores only the type's own declared data fields.
- **Operation environment**: Supplies the runtime dependency objects needed to interpret or operate on that data (such as an allocator handle, arena base pointer, or calibration record). Multiple values inside an aggregate or scope may share one ambient environment without storing redundant per-element dependency pointers.
- **Identity vs. accessibility**: Knowing *which* runtime dependency a type refers to and being able to *acquire* that dependency at a given use site are two separate obligations. Crossing function calls, return boundaries, closure captures, or destructor calls must preserve a legal environment delivery path.
- **No implicit lifetime extension**: Appearing as a `quote` type dependency never automatically extends the lifetime or storage validity of the referenced runtime object; standard reachability and cleanup rules still apply.

### Type-Completion Criteria

Entering a concrete instance (IIR) imposes three exact completeness conditions on runtime-dependent types:

1. **Completed `comptime` part**: Every `comptime` type computation inside the type has finished. Runtime dependencies may remain symbolic references to instance parameters, in-scope local bindings, or delivered environment slots; they do not need to become compile-time constants.
2. **Intact normal-form heads**: Legally preserved normal-form heads (such as `Identity<T>`) are valid completed type results. The compiler must never unfold `Identity<T>` or inspect runtime object contents merely to eliminate holes from its internal representation.
3. **Complete substitution vs. hole-free rewriting**: Requiring that every hole slot in a `TypeRef` carries a legal substitution is fundamentally different from rewriting shared templates into monolithic hole-free copies. Complete substitutions on interned cores preserve full instantiated type identity with zero template duplication.

## Common Examples

### Identical Structural Layout, Distinct Runtime Calibration Dependencies

```flurry
use std.prelude.*;

struct Calibration {
    offset: i32,
}

struct Sensor
where quote calibration: lift *Calibration
{
    value: i32,

    fn measure(*self) -> i32 {
        self.value.* + calibration.offset.*
    }
}

fn show_sensor(sensor: *Sensor<calibration>)
where quote calibration: lift *Calibration
{
    println("{}", sensor.measure());
}

test distinct_calibrations {
    let first = Calibration { offset: 3 }
    let second = Calibration { offset: 8 }
    let first_sensor = Sensor<first.ref> { value: 10 }
    let second_sensor = Sensor<second.ref> { value: 10 }

    show_sensor(first_sensor.ref);
    show_sensor(second_sensor.ref);
}
```

This prints `13` and `18`. Type unification recovers which calibration identity each call to `show_sensor` binds, while reading `calibration.offset.*` happens strictly at runtime inside `measure`.

Internally, both sensors share a single interned `TypeCore` while carrying distinct substitutions (`H0` is a template hole; `R_first` and `R_second` are semantic runtime identities, not source identifier strings):

```text
Shared core:    Apply(SensorDeclaration, [H0])
Hole signature: H0 : runtime dependency, lift *Calibration

TypeRef(first_sensor):  (core, { H0 ↦ R_first })
TypeRef(second_sensor): (core, { H0 ↦ R_second })
```

Even though `first_sensor` and `second_sensor` have identical `core` intern IDs, type equality must still compare their substitutions (`R_first != R_second`). Comparing interned core IDs alone would unsoundly equate distinct dependent types.

### Preserving Fixed Dependencies Across Function Boundaries

Continuing with the declarations above:

```flurry
fn forward_sensor(sensor: Sensor<calibration>) -> Sensor<calibration>
where quote calibration: lift *Calibration
{
    sensor
}
```

Both parameter and return type refer to the exact same `calibration` binder. Moving the `Sensor` value body across `forward_sensor` never changes its dependency to another `Calibration` object, and the caller/callee boundary retains a valid environment delivery plan for every method or destructor that needs `calibration`.

### Runtime Dependencies Do Not Force Per-Value Pointer Fields

```flurry
struct SensorPair
where quote calibration: lift *Calibration
{
    first: Sensor<calibration>,
    second: Sensor<calibration>,
}
```

Both `first` and `second` obtain `calibration` from the enclosing `SensorPair`'s shared environment. This declaration does not force each `Sensor` element to inflate its body with a hidden pointer field—nor does it license arbitrary environment optimizations that break accessibility or resource cleanup obligations.

### Allocator-Parametric Containers as a Canonical Two-Layer Example

Flurry's runtime-dependent allocator paradigm relies directly on the `(TypeCore, substitution)` split:

```flurry
struct Buffer
where
    T,
    .A: Type = std.mem.DefaultAllocator,
    requires A :- std.mem.Allocator,
    quote .allocator: lift *A = std.mem.DefaultAllocator.default,
{
    ptr: ?*T,
    len: usize,
    cap: usize,
}
```

Tracing how the two-layer representation handles `Buffer`:

1. **Shared `TypeCore`**: `Buffer<u8, .A = ArenaAlloc, .allocator = arena_a.ref>` and `Buffer<u8, .A = ArenaAlloc, .allocator = arena_b.ref>` share the exact same interned `TypeCore` with hole signature `[H0: Type = u8, H1: Type = ArenaAlloc, H2: runtime lift *ArenaAlloc]`.
2. **Zero per-instance pointer inflation**: The value body stores only `(ptr, len, cap)`—3 machine words—regardless of whether `allocator` is `std.mem.DefaultAllocator.default` or a custom stack arena `arena_a.ref`.
3. **Exact cleanup delivery**: At scope exit, `Drop` reads `EnvironmentPlan[R_arena_a]` to free `buf_a` back into `arena_a`, and `EnvironmentPlan[R_arena_b]` to free `buf_b` back into `arena_b`.
4. **Type safety against cross-arena confusion**: Assigning `buf_a` into a slot typed `Buffer<u8, .A = ArenaAlloc, .allocator = arena_b.ref>` fails immediately because `R_arena_a != R_arena_b`, preventing deallocation into the wrong arena.

### Preserving Field Projections in Environment Delivery Plans

```flurry
struct CalPair {
    left: *Calibration,
    right: *Calibration,
}

fn read_right_sensor(pair: CalPair) -> i32 {
    let s = Sensor<pair.right> { value: 10 }
    s.measure()
}
```

Because `pair.left` and `pair.right` have the exact same type `*Calibration`, the environment delivery plan for `s` must record **both** the local slot of `pair` **and** the exact field index `.right`. Every method call, trait witness, and implicit `Drop` cleanup on `s` fetches `pair.right`—never merely the base slot of `pair` or the wrong same-typed field.

### Rejected Examples: Unstable Mutable Binding and Cross-Identity Mismatch

```flurry
test rejected_unstable_and_mismatched {
    let first = Calibration { offset: 3 }
    let second = Calibration { offset: 8 }
    let s1 = Sensor<first.ref> { value: 10 }
    -- Rejected: `Sensor<first.ref>` cannot be assigned where `Sensor<second.ref>` is expected,
    -- even though both share the identical TypeCore and identical runtime `value`.
    let s2: Sensor<second.ref> = s1;

    var dynamic_cal = first.ref;
    -- Rejected: `dynamic_cal` is a reassignable `var`; bind it to an immutable `let`
    -- to establish a stable runtime identity before forming `Sensor<...>`.
    let bad_sensor = Sensor<dynamic_cal> { value: 10 }
    dynamic_cal = second.ref;
}
```

Both errors catch identity violations statically: the first rejects cross-identity coercion between two sensors sharing a core, and the second refuses to use a mutable `var` slot as a stable runtime identity.

### Fixing a Mutable Read With an Explicit `let` Binding

To construct a valid runtime-dependent value from a pointer currently held in a `var`, bind the read once into an immutable `let`:

```flurry
test fixed_let_identity {
    let first = Calibration { offset: 3 }
    let second = Calibration { offset: 8 }
    var current = first.ref;

    let snapshot = current;
    let sensor = Sensor<snapshot> { value: 10 }
    current = second.ref;

    -- Valid: `sensor` remains bound strictly to `snapshot` (which still points to `first`),
    -- completely unaffected by reassigning `current`.
    println("{}", sensor.measure());
}
```

Here `snapshot` is an immutable `let` binding whose identity never changes after initialization. Reassigning `current = second.ref` modifies only `current`, leaving `sensor`'s environment plan (`EnvironmentPlan[R_snapshot] = slot(snapshot)`) sound and unambiguous.

### Algebraic Cancellation of Paired `.ref` and `.*` Before Stability Checking

```flurry
fn measure_via_ptr(cal_ptr: *Calibration) -> i32 {
    -- `(cal_ptr.*).ref` cancels algebraically to `cal_ptr` before path
    -- stability and identity comparison run.
    let s1: Sensor<cal_ptr> = Sensor<(cal_ptr.*).ref> { value: 10 }
    s1.measure()
}
```

Without algebraic cancellation of paired `.ref` and `.*`, `(cal_ptr.*).ref` would appear syntactically distinct from `cal_ptr` and trigger spurious identity mismatches or unnecessary address-taking records in the delivery plan. Cancelling matched pairs normalizes both expressions to the identical runtime binder `R_cal_ptr`.

### Step-by-Step Trace of Substitution Composition Across Nested Calls

Consider `forward_sensor` calling `show_sensor` with a nested runtime binder:

```flurry
fn forward_and_show(sensor: Sensor<outer_cal>) -> Sensor<outer_cal>
where quote outer_cal: lift *Calibration
{
    show_sensor(sensor.ref);
    sensor
}
```

Tracing `(TypeCore, substitution)` across the call to `show_sensor`:

1. Inside `forward_and_show`, `sensor` has type `(Core_Sensor, { H0 ↦ R_outer_cal })`.
2. `show_sensor`'s parameter has template type `*(Core_Sensor, { H0 ↦ H_param_cal })`.
3. Call elaboration builds call substitution `θ = { H_param_cal ↦ R_outer_cal }`.
4. Composing `compose({ H0 ↦ H_param_cal }, θ)` yields `{ H0 ↦ R_outer_cal }`, matching `sensor.ref`'s pointee type identically without mutating `Core_Sensor`.
5. `EnvironmentPlan` records that the environment argument for `show_sensor` is forwarded directly from `forward_and_show`'s incoming `outer_cal` parameter slot.

### Body Layout Independence From Non-Layout Environment Dependencies

```flurry
const SENSOR_BODY_BYTES = Type.size_of(i32);

fn verify_sensor_body_only(sensor: *Sensor<calibration>) -> i32
where quote calibration: lift *Calibration
{
    -- Value body layout depends only on `value: i32` (4 bytes),
    -- while `measure()` acquires `calibration` through EnvironmentPlan.
    sensor.measure()
}
```

Because `calibration` participates strictly in `Sensor`'s operation environment rather than as a stored struct field:

- `sizeof(Sensor<calibration>)` equals `sizeof(i32)` (4 bytes), independent of `Calibration`'s size or identity.
- Two `Sensor` values stored side by side in `SensorPair<calibration>` occupy 8 bytes total (not 8 bytes plus two hidden 8-byte pointers).
- Only when an operation actually accesses `calibration` (such as `sensor.measure()` or an allocator-backed container's `Drop`) does lowering emit the parameter/projection instruction prescribed by `EnvironmentPlan[R_calibration]`.

### Diagnostic Checklist for Runtime-Dependent Representation Failures

| Failure Condition | Root Cause | Required Diagnostic Guidance |
|---|---|---|
| `Sensor<first.ref>` assigned to `Sensor<second.ref>` | Same `TypeCore`, distinct runtime substitution (`R_first != R_second`) | Print both runtime dependency identities; note identical layout does not equate identities |
| `Sensor<var_binding>` | Reassignable `var` used directly as `quote` dependency | Point to the `var` declaration; advise binding to an immutable `let` |
| Returning `Sensor<local.ref>` outside `local`'s scope | Dangling runtime dependency (`local` not in caller environment `Γ`) | Report escaping runtime dependency and storage reachability failure |
| Control-flow join of `Sensor<first.ref>` and `Sensor<second.ref>` | Incompatible branch substitutions despite equal body width | Reject join; never silently merge by body size |
| Missing `EnvironmentPlan` entry at implicit `Drop` | Lowering lost field projection (e.g., `pair.right`) or `.ref` step | Internal IIR validator error pointing to the unmapped dependency binder |

## Key Differences from Rust, Zig, C, and C++

- **C, C++, Zig, and Rust**: Passing explicit context pointers alongside handles in C, storing stateful references in C++ objects, threading explicit contexts in Zig, and encoding ownership/lifetime protocols in Rust each address subsets of contextual data management. Flurry records runtime object identity directly inside the type system's dependency layer rather than reducing it to a static type parameter or an unchecked raw pointer. See [Runtime-Dependent Types](../type/runtime-dependent-type.md#key-differences-from-rust-zig-c-and-c).
- **Internal representation vs. surface feature**: The two-layer `(TypeCore, substitution)` split described in this chapter is purely a compiler representation strategy; it does not add a separate kind of generic, hidden object representation, or runtime reflection API to the Flurry language.

## Runtime Implementation Design Guidance

### Exact Environment Delivery Plans

For every dependency actually consumed by an operation, lowering constructs an explicit **environment delivery plan** describing how to acquire the runtime object from parameters, enclosing aggregates, valid static/global locations, or closed capture carriers:

- **Paths are delivery mechanisms, not identities**: The same runtime identity may have multiple valid acquisition paths at different points in a function; the path itself is not the type identity.
- **Projection and address-taking fidelity**: Ordinary calls, trait method witnesses, and implicit `Drop` cleanups must all fetch the **exact same bound value**. For example, if `pair` contains two fields of type `*i32` and a `quote` argument passed `pair.right`, then implicit destruction must still project field `.right` rather than recording only the local slot of `pair`. Similarly, passing `item.ref` must preserve the address-taking operation.
- **Transformations must update delivery plans**: When inlining, outlining, or replay passes renumber or relocate local slots, they must update all associated environment delivery plans while preserving original field projections and address-taking semantics.

### Code Sharing and Layout Independence

- **Per-call environment passing for shared code**: When multiple instantiations share a single compiled code template, each call passes its own concrete runtime environment; two calls originating from the same source location must never reuse a concrete runtime object captured during an earlier execution.
- **Body layout depends only on layout-relevant inputs**: A `quote` dependency used purely by methods or destructors should not unconditionally enter the `sizeof` dependency graph of the value body. Value-dependent sizes still require an explicit legal runtime layout plan and must never be confused with an incomplete compile-time type computation.

## Compiler Implementation Guidance

### Two-Layer Type Architecture

```mermaid
flowchart LR
    R1["TypeRef(first_sensor)<br/>σ1 = { H0 ↦ R_first }"] --> C["Interned Immutable TypeCore<br/>Apply(Sensor, [H0: lift *Calibration])"]
    R2["TypeRef(second_sensor)<br/>σ2 = { H0 ↦ R_second }"] --> C
    R1 -.-> E1["EnvironmentPlan[R_first] = addr_of(slot_first)"]
    R2 -.-> E2["EnvironmentPlan[R_second] = addr_of(slot_second)"]
```

### Separating Three Distinct Placeholder Kinds

A robust compiler never overloads a single placeholder representation across unrelated semantic domains:

| Placeholder Kind | Semantic Role | Mutable by Inference Solver? |
|---|---|---|
| **Template hole (`H_i`)** | Explicit interface slot inside an immutable interned `TypeCore` | Never mutated in place; interpreted via reference-side substitution `σ` |
| **Runtime binder term (`R_i`)** | Established runtime object identity and scope binding | Never rebound to a different object |
| **Inference metavariable (`?M_i`)** | Fresh unknown allocated for a single call or candidate trial | Solved within its valid constraint and transaction scope |

Definition-site rigid parameters are likewise never treated as free call-site unknowns, and ephemeral solver state lives exclusively in the local solver region—never inside shared `TypeCore` nodes.

### Data Structures and Construction Algorithm

The following pseudocode illustrates the logical structure without prescribing exact Rust enum layouts:

```text
TypeCore = immutable_type_term + ordered_hole_signature
TypeRef = (interned_core, substitution)
EnvironmentPlan[dependency_identity] = legal_access_path

make_type_reference(expression, context):
    elaborate the required type computation
    evaluate required comptime inputs; preserve valid normal-form heads
    collect dependency terms without reading runtime contents
    abstract parameter positions into scoped holes
    validate each substitution against its hole's contract
    intern the immutable core
    return TypeRef(core, substitution)
```

Key representation invariants:

- **Ordered hole signatures**: Each `TypeCore` stores declaration identities, type constructors, static inputs, valid normal forms, and an ordered hole signature describing each hole's semantic kind and preceding dependencies. Later hole slots are validated inside the environment established by earlier holes. Type parameters and value/runtime parameters carry distinct semantic kinds so integer slot indices cannot silently alias across domains.
- **Preserve repeated dependency sharing without false merging**: If the same dependency appears twice in a type, both positions share the same hole/binder relationship. Canonicalizing hole numbering may consistently alpha-rename local binders to maximize interning, but must **never** merge two distinct outer runtime objects into a single hole slot merely to increase core-sharing ratios.

### Capture-Avoiding Substitution Composition

```text
compose(σ, θ)[hole] = substitute_capture_avoiding(σ[hole], θ)
```

Here `θ` maps local references inside `σ`'s values into a new enclosing context. Crossing an inner binder adjusts de Bruijn indices or consistently alpha-renames to prevent variable capture. Implementations may represent composed substitutions lazily—evaluating on observation and compacting at convenient boundaries—provided observable semantics match eager capture-avoiding substitution identically.

Binding a `TypeCore` into a new environment allocates only a new `TypeRef` or substitution map and never mutates the interned `TypeCore`. When a candidate trial rolls back, its local substitution is discarded cleanly without affecting any other reference.

### Equality, Hashing, and Persistent Caching

| Operation | Soundness Rule |
|---|---|
| **Type equality** | Matching `core` IDs is only the fast-path starting point; relevant hole slots must then be compared by type equality, `comptime` value equivalence, or runtime identity respectively. Distinct `core` IDs also do **not** automatically prove permanent semantic inequality where ordinary computations or symbolic equalities apply. |
| **Hashing** | Used strictly to narrow comparison or cache buckets; hash equality is never a logical proof of type equality. |
| **Template vs. semantic caching** | Structural templates may be cached purely by immutable `TypeCore`; semantic queries (trait lookup, method resolution, layout) must also include relevant substitutions, branch premises, and environments. A template cache hit never substitutes for use-site accessibility and validity checks. |
| **Persistent serialization** | Any external dependencies abstracted out of a cached artifact must be promoted into explicit cache parameters and rebound upon load. Never persist raw process addresses, live solver nodes, or bare references to a prior call's runtime environment. |

### IIR Entry Verification

For every concrete instance and its valid binding environment `Γ`, the IIR entry verifier enforces five checks:

1. Every template hole carries a substitution matching its semantic kind and stage;
2. Every runtime binder in a substitution is bound by `Γ` or an explicitly delivered environment (zero dangling dependencies);
3. After applying substitutions, zero unresolved mandatory inference variables remain;
4. Every mandatory `comptime` type computation has completed, while valid normal-form heads retain their exact identity;
5. Every required operation environment has a verified, well-typed delivery plan.

This verification neither strips legal runtime binders nor demands SSA conversion first. Any subsequent lowering pass that renames locals or restructures control flow must update all affected `TypeRef` substitutions and `EnvironmentPlan` mappings in lockstep.

| Verification Check | Valid Example | Rejected Example |
|---|---|---|
| Hole kind & stage match | `H0: lift *Calibration ↦ R_first` | Type variable substituted into runtime binder slot |
| In-scope binder (`Γ`) | `R_first` bound in caller frame or delivered parameter | Escaping pointer to destroyed local frame |
| Complete `comptime` part | Concrete `Sensor<first.ref>` or `Identity<u32>` | Unevaluated `defer SelectType(wide)` |
| Delivery plan integrity | `EnvironmentPlan[R_p] = field(slot(pair), .right)` | Missing projection or stale pre-inline slot index |

### Acceptance Coverage and Cost Accounting

Acceptance testing must verify all six behavioral invariants across elaboration, freezing, and IIR lowering:

| Acceptance Scenario | Invariant Verified |
|---|---|
| Identical `TypeCore` with distinct substitutions (`Sensor<first.ref>` vs. `Sensor<second.ref>`) | Core interning shares layout while substitution check rejects cross-identity assignment |
| Repeated dependency slots inside aggregates (`SensorPair`) | Shared environment needs zero per-element hidden pointer fields |
| Nested binder capture-avoiding substitution composition | `compose(σ, θ)` prevents variable capture across nested calls |
| Candidate trial rollback | Discarded local substitutions leave shared `TypeCore` and outer `TypeRef` untouched |
| Cross-call rebinding and field-projected delivery plans (`pair.right`, `item.ref`) | Calls, trait witnesses, and implicit `Drop` fetch the exact projected field or address |
| Body layout (`sizeof`) separation from non-layout environment dependencies | Non-layout `quote` dependencies do not pollute the `sizeof` graph |

Interning cost is measured by shared structural nodes visited, while substitution depth and semantic equality solving are accounted separately—never claiming that all type comparisons reduce to a single pointer equality check.
