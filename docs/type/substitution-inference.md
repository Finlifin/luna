# Substitution and Runtime Dependency Delivery

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/type/substitution-inference.md)

## Overview

In Flurry, a trait implementation (`impl`) can be parameterized not only by compile-time types and values, but also by **concrete runtime objects** via `quote` runtime-dependent parameters (such as an allocator instance, a calibration table, or a memory arena). Supporting this cleanly requires separating two concepts:

1. **Substitution ($\sigma$):** Which compile-time types, compile-time values, and runtime object identities correspond to the implementation's declared parameters?
2. **Environment delivery plan:** When an operation actually executes at runtime, *where and how* does it obtain a live reference to each required runtime object?

Whenever a dependency is already encoded in an input type (such as `Sensor<calibration>` or `Vec<T, .allocator = arena>`), Flurry recovers the substitution automatically so callers do not repeat it at every call site. Conversely, when an implementation has an open runtime dependency with **no** source in the input types, the caller must bind it explicitly—the compiler never guesses an object merely because a local variable happens to share a name or type.

## Syntax

```text
quote_decl_clause            -> quote decl_clause
normal_form_head_application -> expr<argument*>
optional_arg                 -> .id = expr
type_cast                    -> expr.as(expr)
closure_type                 -> %expr expr
```

Binding open parameters on a trait implementation view reuses standard expression composition:

```flurry
value.as(Trait)<.dependency = object>
```

Here, `<.dependency = object>` binds an open parameter declared on the **selected `impl`**. It does **not** add a new parameter to the `Trait` definition itself, and it does **not** add an ordinary runtime argument to the method invoked afterward.

## Formal Definition

### 1. Sources of Implementation Substitution

Substitution bindings for an `impl`'s parameters arise from three co-equal constraint sources:

| Source | Example | Role |
|---|---|---|
| **Explicit view arguments** | `reading.as(Measure)<.calibration = first.ref>` | Directly binds an open `impl` parameter by name |
| **Subject and trait-instance unification** | Matching `Sensor<cal_a>` against `impl Measure for Sensor<calibration>` | Recovers `calibration = cal_a` from the target type or trait arguments |
| **Pre-existing delivered evidence** | A generic function receiving `where T :- Measure` | Carries already-resolved substitution and environment evidence from caller to callee |

**Agreement without silent override:**

- All three sources contribute **joint constraints**; none silently overrides another by priority.
- If a subject type already fixes `allocator1`, and the caller explicitly writes `<.allocator = allocator2>`, the compiler must **prove that `allocator1` and `allocator2` denote the exact same runtime identity**. An explicit argument can never rebind or overwrite a dependency already fixed by the type.
- Two distinct runtime objects having the same type or holding equal field values at runtime does **not** prove they share runtime identity.
- Any `impl` parameter with no constraint source remains an **open parameter**. Before capability delivery (such as calling a method or forming a `dyn Trait`), every open parameter must be closed explicitly; a local variable in scope with a matching name or type is **never** a legal implicit source.

#### Dependent Clause Type Inference from Later Explicit Arguments

In a type application or call whose clause parameters include a dependent carrier domain (such as `.A: Type = DefaultAllocator, requires A :- Allocator, quote .allocator: lift *A = DefaultAllocator.default`—whether written by hand or imported via `template where`):

- When a later explicit argument has an independently known carrier type `*B` and its formal domain is `lift *A` (or `*A`), the compiler uses that structural evidence to solve an omitted `A` **before** filling defaults. Thus `Vec<u8, .allocator = arena.ref>` solves `.A = ArenaAllocator` automatically.
- If `A` was already specified explicitly or fixed by an enclosing type and conflicts with `*B` (e.g., `Vec<u8, .A = SystemAllocator, .allocator = arena.ref>`), the compiler rejects the conflict rather than overriding either side.
- When no later explicit argument constrains `A`, ordinary defaults apply (e.g., `Vec<u8>` selects `DefaultAllocator` and `DefaultAllocator.default`).
- Specifying or inferring an allocator type alone **never** synthesizes a particular allocator instance (e.g., `Vec<u8, .A = ArenaAllocator>` without `.allocator` is rejected because `DefaultAllocator.default` does not match `*ArenaAllocator`).

### 2. Open Implementation Views (`value.as(Trait)<...>`)

An open implementation view proceeds in two steps:

1. `value.as(Trait)` fixes the trait origin and selects the applicable `impl` declaration.
2. `<.dep = obj>` closes any remaining open parameters of that `impl`, producing a closed view that can either be invoked immediately (`.method()`) or stored in a local binding for repeated use.

Key rules governing open implementation parameters:

- **Public binding API:** Parameter names referenced via `.id = expr` on an open implementation view are part of the implementation's public binding surface—they are not unobservable private internal names.
- **Identity without reading or copying:** For a `quote` runtime-dependent parameter, binding records the runtime object's **identity and acquisition relationship**. It never reads the object's future runtime contents at compile time and never copies the object merely because `<...>` was applied. Stage validation enforces the dependency parameter's declared contract.
- **No duplicate global implementations:** Closing open parameters binds an environment to a single existing `impl` declaration; it does **not** register a second global implementation. Two call sites binding different environments (`first.ref` vs. `second.ref`) share the exact same `impl` declaration and never gain extra coherence priority over other `impl`s by virtue of carrying distinct environments.

### 3. Dependency Identity vs. Runtime Acquisition

Knowing *which* runtime object an operation depends on (its identity in $\sigma$) is distinct from being able to **acquire** that object at the point of execution (its entry in `environment_plan`).

Valid runtime environment carriers include:

| Carrier Kind | Description | Storage Impact on Value |
|---|---|---|
| **Enclosing aggregate** | The dependency already lives inside an enclosing struct or frame | Zero extra fields on the inner value |
| **Hidden call parameter** | Passed alongside the call by the caller's delivery plan | Zero extra fields on the value |
| **Valid global / static object** | E.g., `std.mem.DefaultAllocator.default` | Zero runtime passing overhead |
| **Closed environment carrier** | Stored inside a closure environment `%env`, view object, or `dyn Trait` bundle | Explicit carrier storage at the boundary |

Crucial boundary rules:

- **Never mandate per-value fields:** Flurry's representation model never forces every runtime-dependent value to embed an extra pointer field when the environment can be delivered from an enclosing scope, static object, or call parameter.
- **Boundary preservation:** Whenever a value or capability crosses a function boundary, return value, closure capture, or `dyn` interface erasure, the boundary **must preserve** every runtime environment actually required by subsequent operations. If a required dependency cannot be delivered across a boundary, the compiler rejects the program **at that boundary** rather than hunting for a substitute object at a later use site.
- **`Any` / `any` never fabricates environments:** Relaxing a type description to `Any` or `any` never creates or supplies a missing runtime environment.
- **No hidden requirement injection on generic callers:** When a generic signature already requires a trait capability (`where T :- Measure`), the caller's delivered evidence carries whatever environment that trait implementation needs. If a function body needs a *brand-new* runtime dependency that has no source in the function's existing signature, the function must expose it through an explicit parameter or contract—never by silently mutating all callers' signatures.

### 4. Lifetimes, Cleanup Responsibility (`Drop`), and Control-Flow Joins

- **Cleanup responsibility is invariant under views:** Creating an ordinary call view (`value.as(Trait)<...>`) never reassigns or alters the underlying object's cleanup (`Drop`) responsibility. The evidence required for `Drop` (such as an allocator identity) is fixed when ownership responsibility is established and travels with the value on every move; later `.as(...)` views do not alter it.
- **No lifetime extension:** Binding an external runtime object into a view (`<.calibration = first.ref>`) does **not** extend `first`'s lifetime; standard reachability and pointer liveness checks enforce that `first` remains valid for every use of the view.
- **Control-flow joins preserve distinct dependencies:** If two control-flow branches bind *different* runtime dependencies (e.g., `first.ref` vs. `second.ref`), the join must preserve that distinction:
  - If the target interface allows a closed environment-carrying representation (such as a closure or `dyn` view carrying its own environment), the join can carry each branch's respective environment.
  - Otherwise, the interface must be adjusted explicitly (or rejected). The compiler must **never** erase distinct runtime dependencies merely because both branches share the same primary value type.

## Common Examples

### Recovering a Runtime Dependency Automatically from the Subject Type

In this example, `Sensor` carries a `quote` runtime dependency on a `*Calibration` object. The type tracks the calibration's **identity**, while `calibration.offset` is read strictly at runtime:

```flurry
struct Calibration {
    offset: i32,
}

trait Measure {
    fn measure(*self) -> i32;
}

struct Sensor
where quote calibration: lift *Calibration
{
    value: i32,
}

impl Measure for Sensor<calibration>
where quote calibration: lift *Calibration
{
    fn measure(*self) -> i32 {
        self.value.* + calibration.offset.*
    }
}

fn show_sensor(sensor: *Sensor<calibration>)
where quote calibration: lift *Calibration
{
    println("{}", sensor.measure());
}

test {
    let calibration = Calibration { offset: 3 };
    let sensor = Sensor<calibration.ref> { value: 10 };
    show_sensor(sensor.ref);
}
```

Output: `13`.

Trace how substitution and delivery work here:

1. Constructing `Sensor<calibration.ref>` fixes `Sensor`'s type-level runtime dependency to `calibration.ref`.
2. Calling `show_sensor(sensor.ref)` unifies `*Sensor<calibration.ref>` with `*Sensor<calibration>`, recovering `calibration = calibration.ref` automatically without an explicit angle-bracket annotation.
3. Inside `show_sensor`, calling `sensor.measure()` matches `Sensor<calibration>` against `impl Measure for Sensor<calibration>`, reusing the exact same `calibration` identity and delivering the live `*Calibration` pointer through the call's environment plan. `calibration.offset` is never read during type matching.

Standard containers such as `Vec`, `String`, and `Tensor` follow this exact same rule for their allocators: because the container type encodes the allocator identity, `Drop`, `Clone`, and growth operations recover that identical allocator via type matching and receive the live handle through the environment plan—no name-based allocator search is ever used.

### Explicitly Binding an Open Implementation Dependency

When `Calibration` does **not** appear in `Reading`'s type, `impl Measure for Reading` leaves `calibration` open, and callers supply it explicitly on the implementation view:

```flurry
struct Calibration {
    offset: i32,
}

struct Reading {
    value: i32,
}

trait Measure {
    fn measure(*self) -> i32;
}

impl Measure for Reading
where quote calibration: lift *Calibration
{
    fn measure(*self) -> i32 {
        self.value.* + calibration.offset.*
    }
}

test {
    let first = Calibration { offset: 3 };
    let second = Calibration { offset: 8 };
    let reading = Reading { value: 10 };

    println("{}", reading.as(Measure)<.calibration = first.ref>.measure());
    println("{}", reading.as(Measure)<.calibration = second.ref>.measure());
}
```

Output: `13`, then `18`. Both calls invoke the **exact same `impl`** bound to two different runtime environments—`Reading` does not have two competing `Measure` implementations.

### Rejected Example: Relying on a Same-Named Local Variable

Omitting the explicit binding is rejected even when the current scope contains a variable literally named `calibration` of the exact expected type `*Calibration`:

```flurry
-- Continuing the `Reading` / `Calibration` / `Measure` declarations above.
fn missing_binding(reading: *Reading, calibration: *Calibration) -> i32 {
    -- Compile error: open implementation parameter `calibration` has no constraint source.
    -- Fix: write `reading.as(Measure)<.calibration = calibration>.measure()`.
    reading.as(Measure).measure()
}
```

Renaming local variables never satisfies an open `impl` parameter.

### Rejected Example: Conflicting Explicit Binding Against a Fixed Type Dependency

```flurry
-- Continuing the `Sensor` / `Calibration` / `Measure` declarations above.
fn conflicting_binding(sensor: *Sensor<first>) -> i32
where
    quote first: lift *Calibration,
    quote second: lift *Calibration,
{
    -- Compile error: `sensor`'s type fixes `calibration = first`, which conflicts with
    -- explicit `.calibration = second` (distinct runtime identities cannot be unified).
    sensor.as(Measure)<.calibration = second>.measure()
}
```

### Saving a Closed Implementation View for Repeated Calls

A closed view may be bound to a local variable and reused while its bound dependencies remain live:

```flurry
-- Continuing the `Reading` / `Calibration` / `Measure` declarations above.
fn show_calibrated(reading: *Reading, calibration: *Calibration) {
    let measured = reading.as(Measure)<.calibration = calibration>;
    println("{}", measured.measure());
    println("{}", measured.measure());
}
```

The second `measured.measure()` call reuses the closed view's environment binding directly without re-resolving `calibration`. Whether repeated invocation is permitted still depends on the method's and environment's **resource contract**: if the first call consumes an affine (`Once`) resource inside the environment, having identical static evidence does **not** permit a second call.

### Control-Flow Joins Preserve Distinct Runtime Dependencies

When two branches construct values bound to *different* runtime objects, the join cannot collapse them into a single concrete `Sensor<...>` type even though both share the exact same 4-byte `value: i32` body layout:

```flurry
-- Continuing `Calibration` and `Sensor` declarations above.
fn pick_sensor(
    use_first: bool,
    first: *Calibration,
    second: *Calibration,
) -> i32 {
    -- Each branch has a distinct type: `Sensor<first>` vs. `Sensor<second>`.
    -- Without an explicit closed environment carrier (e.g., a closure or `dyn Measure`),
    -- the two branches cannot unify into one concrete `Sensor<...>` dependency.
    if use_first {
        let s = Sensor<first> { value: 10 };
        s.measure()
    } else {
        let s = Sensor<second> { value: 10 };
        s.measure()
    }
}
```

Evaluating `s.measure()` inside each branch produces `i32` (which carries no runtime dependency) on both sides, so the `if` joins cleanly at `i32`. Returning the `Sensor` values themselves without closing over their differing environments is rejected rather than silently discarding which `Calibration` each branch depended on.

### `Drop` Evidence Invariance Across Views and Moves

Consider a heap container allocated from a custom arena `arena`:

```flurry
-- Conceptual illustration of allocator-dependent Drop invariance:
-- 1. `buf` is created with `quote .allocator = arena.ref`.
--    Its Drop evidence permanently records `allocator = arena.ref`.
-- 2. Moving `buf` into another local binding or function parameter transfers both
--    the container body AND its fixed Drop evidence (`arena.ref`).
-- 3. Taking an implementation view `buf.as(SomeTrait)<.ctx = other_ctx>` changes ONLY
--    the environment used by `SomeTrait`'s methods; it NEVER changes which allocator
--    `Drop` deallocates `buf` back into.
```

### Environment Delivery Cost Matrix

| Dependency Source | Example | Value Body Overhead | Call-Site Passing Cost | Cross-Boundary Escape Behavior |
|---|---|---|---|---|
| **Static global object** | `std.mem.DefaultAllocator.default` | `0` bytes | `0` registers (resolved statically) | Free escape; globally valid |
| **Enclosing aggregate / caller frame** | `Sensor<calibration.ref>` inside `show_sensor` | `0` bytes | Hidden pointer parameter (or inlined) | Must preserve carrier if returning or capturing |
| **Explicitly closed local view** | `let m = r.as(Measure)<.calibration = c>;` | Scalarized locally when non-escaping | Passed directly to `m.measure()` | Must stay within `c`'s valid lifetime |
| **Escaping closure / `dyn Trait`** | Returning `%{calibration: *Calibration} fn() -> i32` | Explicit captured pointer in closure/dyn carrier | Passed via closure/vtable environment pointer | Valid only while `calibration` remains live |

### Rejected Example: Dropping a Required Dependency Across a Return Boundary

```flurry
-- Continuing `Calibration` and `Sensor` declarations above.
-- Compile error: `local_cal` lives on `make_dangling`'s stack frame and is destroyed
-- on return, so `Sensor<local_cal.ref>` cannot legally deliver its environment
-- across the return boundary.
fn make_dangling() -> Any {
    let local_cal = Calibration { offset: 5 };
    Sensor<local_cal.ref> { value: 1 }
}
```

Widening the return type to `Any` never creates a substitute environment and never extends `local_cal`'s lifetime past the end of `make_dangling`.

### Generic Callers Do Not Inherit Hidden New Dependencies

When a generic function already demands `where T :- Measure`, the caller's delivered `Measure` evidence carries whatever runtime environment `T`'s implementation needs:

```flurry
fn print_measurement(item: *T)
where T :- Measure
{
    -- Valid: `Measure` evidence delivered by the caller already includes any
    -- runtime environment needed by `T`'s `impl Measure`.
    println("measured: {}", item.measure());
}
```

By contrast, if `print_measurement`'s body needed a **second, unrelated** runtime object (for instance, a `*Logger` not mentioned in `print_measurement`'s parameters or trait bounds), the function must declare that dependency explicitly in its signature rather than silently mutating every caller's contract.

### Three-Tier Caching vs. Program-State Validity

| Cache Tier | Key Contents | Can Be Reused Across Call Sites? | Replaces Liveness / Affine Check? |
|---|---|---|---|
| **1. Candidate set cache** | `(trait_id, subject_template, impl_world)` | Yes | **No** |
| **2. Symbolic substitution cache** | `(impl_id, trait_args, explicit_bindings)` | Yes | **No** |
| **3. Use-site delivery verification** | Concrete `environment_plan`, active scopes, pointer liveness, `Once` state | Must run freshly per use site | Performs the actual safety verification |

## Key Differences from Rust, Zig, C, and C++

- **C, C++, and Zig:** C passes explicit context pointer arguments, C++ bundles stateful handles into wrapper objects or virtual classes, and Zig passes explicit allocator/context parameters manually. Flurry elevates "which runtime object an implementation depends on" into a statically checked substitution and delivery relation, without forcing that environment to live as an embedded field inside every value. See [C11 Draft §6.7.6.3](https://www.open-std.org/jtc1/sc22/wg14/www/docs/n1570.pdf), [C++ Draft: Virtual Functions](https://eel.is/c++draft/class.virtual), and [Zig Documentation: Comptime](https://ziglang.org/documentation/master/#comptime).
- **Rust:** Rust trait parameters and associated types operate purely on compile-time types and constants; they do not model runtime object identity substitution or environment delivery plans. See [Rust Reference: Traits](https://doc.rust-lang.org/reference/items/traits.html).

## Runtime Implementation Guide

Lower runtime-dependent trait calls and views according to five operational rules:

1. **Enumerate live dependencies:** List the exact set of runtime identities genuinely needed by the selected operation (discarding purely compile-time parameters).
2. **Acquire via fixed plan:** Obtain each runtime object strictly through its verified `environment_plan` path—never through dynamic or name-based lookup.
3. **Carry across boundaries:** When crossing call, return, closure, or `dyn` boundaries, pass missing environments as hidden arguments or pack them into the boundary's closed carrier.
4. **Preserve runtime safety checks:** Enforce object liveness, memory-view access effects, and affine (`Once`) consumption rules at every call site.
5. **Reuse attached `Drop` evidence:** Automatic cleanup lowers using the exact `Drop` evidence attached when ownership responsibility was established.

**Optimization boundaries:**

- Sharing an enclosing outer environment eliminates redundant pointer storage safely.
- Two distinct runtime identities must **never** be merged, even when their underlying types and layouts are identical.
- Temporary view structs (such as `let measured = reading.as(Measure)<...>`) may be scalarized or completely eliminated in codegen, provided every dependency acquisition and conversion side effect is preserved.

## Compiler Implementation Guide

Represent resolved implementation evidence internally as a five-tuple:

```text
Evidence = (impl_id, trait_instance, σ, obligations, environment_plan)
σ[comptime_parameter] = value or symbolic term
σ[runtime_dependency] = binding identity
environment_plan[identity] = legal access path
```

Each component answers an independent question during checking and lowering:

| Field | What It Stores | Example (`sensor.measure()`) |
|---|---|---|
| `impl_id` | Nominal declaration ID of the selected `impl` block | `impl Measure for Sensor<calibration>` |
| `trait_instance` | Complete trait declaration + trait arguments | `Measure` |
| `σ` | Substitution mapping both `comptime` and `quote` parameters | `σ[calibration] = Id(calibration.ref)` |
| `obligations` | Remaining PTC, trait, or liveness checks required for validity | `alive(calibration.ref)` |
| `environment_plan` | Concrete runtime path that acquires each runtime identity in `σ` | `Id(calibration.ref) <- hidden_arg_0` |

Execute substitution inference and delivery planning in six steps:

1. **Merge constraints in candidate-local state:** Combine explicit view bindings, subject/trait-instance unification results, and incoming evidence constraints inside an isolated candidate state.
2. **Track `quote` slots by identity only:** Establish identity equality constraints on `quote` parameters without ever attempting compile-time reads of runtime object contents.
3. **Check consistency and classify diagnostics:** Verify agreement across redundant constraint sources; report **missing open parameter** and **conflicting dependency identity** as distinct diagnostics.
4. **Synthesize `environment_plan`:** Once `impl` selection completes, walk the dependency graph to build a concrete acquisition path for every required runtime identity.
5. **Validate at call and escape boundaries:** Confirm at every call, return, closure capture, and `dyn` boundary that every path in `environment_plan` is executable and every referenced object remains live.
6. **Commit or erase static parts:** Erase purely static parts of $\sigma$ for codegen while ensuring layout optimizations never alter the meaning of $\sigma$.

**Hygiene, representation, and caching invariants:**

- **Capture-avoiding substitution:** Substitution must strictly avoid variable capture and keep definition-site parameters separate from query meta-variables. Matching source spellings never establish identity, and alpha-renaming a local binding is distinct from proving external runtime dependency equality.
- **Interned hole-bearing core + reference-side substitution:** Type references represent runtime-dependent types using an internable hole-bearing template paired with a reference-side substitution; composing substitutions creates a fresh reference without mutating shared interned cores in place. An `environment_plan` explicitly records *how* a use site acquires each dependency—the mere existence of a template ID or substitution never proves memory access validity. See [Runtime-Dependent Type Representation](../compilation/runtime-dependent-types.md).
- **Three-tier caching:** Separate caches for (a) candidate sets, (b) symbolic substitutions, and (c) use-site delivery validity checks. Hits in (a) or (b) never waive fresh program-state validity verification in (c). Generated machine-code templates may be shared across instances where ABI permits, but two pieces of semantic evidence must never be merged solely because their dependency types match.

### Diagnostic Distinctions for Substitution and Delivery Failures

| Failure Condition | Root Cause | Required Diagnostic Information |
|---|---|---|
| **Missing open `impl` parameter** | An open `quote` or `comptime` parameter on the selected `impl` has no source in type unification, explicit view arguments, or incoming evidence | Name the open parameter and show the exact `.as(Trait)<.param = ...>` binding form (never suggest renaming a local variable) |
| **Conflicting dependency identity** | Two sources bind the same `quote` slot to provably distinct (or unproven-equal) runtime objects | Display both binding sources and note that equal types or runtime contents do not establish runtime identity |
| **Undeliverable environment across boundary** | Substitution $\sigma$ identifies a runtime dependency, but `environment_plan` cannot acquire a live carrier across a return, closure, or `dyn` boundary | Identify the dependency's declaration scope and the exact boundary where liveness/carrier delivery broke |
| **Consumed environment resource** | A saved closed view's environment was already moved or invalidated by an earlier affine (`Once`) operation | Point to the consuming call rather than permitting reuse from cached static evidence |
| **Branch join dependency conflict** | Two control-flow branches bind distinct runtime identities without an environment-carrying target representation | Show both branch dependency identities and note that matching primary body types cannot erase distinct environments |

### Substitution Composition Preserves Immutability

When a generic function with a `quote` parameter invokes another runtime-dependent operation, composing substitutions $\sigma_2 \circ \sigma_1$ creates a **new** reference-side substitution mapping the callee's template holes directly to the caller's runtime identities—leaving all interned templates immutable and thread-safe across parallel compilation units.

### Worked Example: Composing Substitutions Across Two Call Levels

Trace calling `show_sensor(sensor.ref)` from `test`:

```text
Level 0 (test):
  binding `calibration` has RuntimeId(#1)
  `sensor` has type (core = Sensor, σ_0 = { calibration -> #1 })

Level 1 (show_sensor<quote cal_param>):
  Unifying `*Sensor<#1>` with `*Sensor<cal_param>` produces:
    σ_1 = { cal_param -> #1 }
    environment_plan[show_sensor]: #1 <- hidden_arg_0 (supplied from `calibration.ref` in test)

Level 2 (sensor.measure() inside show_sensor):
  Matching `Sensor<cal_param>` against `impl Measure for Sensor<impl_cal>` produces:
    σ_2 = { impl_cal -> cal_param }
  Composing σ_2 ∘ σ_1 yields { impl_cal -> #1 } without mutating Sensor's interned core;
  `environment_plan[measure]` chains #1 <- hidden_arg_0 directly to `Measure.measure`.
```

Notice that `Sensor`'s interned core is never mutated, `calibration.offset` is never inspected at compile time, and `show_sensor` requires zero per-element storage overhead on `Sensor`.
