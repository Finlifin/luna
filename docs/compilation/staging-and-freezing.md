# Two-Stage Computation and Freezing

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/compilation/staging-and-freezing.md)

## Overview

Definition-site checking can legally export a computation that still awaits concrete instantiation inputs, but it can never hand a live checker's transient call stack, solver variables, or wait queues to a later compilation step or cached session.

**Freezing** marks the boundary between ephemeral definition-time elaboration and reusable checked artifacts: it preserves stable bindings, proved contracts, and language-permitted residual computations while discarding all live solver machinery. When instantiation supplies concrete arguments, the compiler allocates a fresh local region, rebinds the frozen artifact, and drives the remaining computations to completion.

## Syntax

```text
defer_expr -> defer expr
comptime_block -> comptime { (definition | statement)* }
comptime_function -> pure? comptime fn id(parameter*) (-> result)? clauses? (block | (= expr))
normal_form_head_application -> expr<argument*>
```

User-facing rules for `ordinary` vs. `loose` checking, `defer`, and `assumes` appear in [Normalization and Instantiation](../comptime/normalization-and-instantiation.md). Freezing is an internal compiler boundary contract and adds no `freeze` keyword or surface operation to Flurry.

## Formal Specification

### Interleaved Two-Stage Execution

Definition-time checking (`normalization`) and instantiation-time specialization (`instantiation`) form an interleaved, demand-driven loop rather than a single one-way pass:

- **During normalization**: The compiler validates mandatory definition-time obligations against available contracts. Whenever a concrete compile-time value is needed and all of its inputs and control conditions are already available, that `comptime` computation executes immediately and feeds its result back into ongoing elaboration.
- **During instantiation**: The compiler binds concrete inputs to a frozen definition and resumes legally deferred computations and obligations. A newly evaluated concrete type can dictate how subsequent arguments are checked, which trait implementation is chosen, or which code branch is spliced; checking those newly unblocked fragments can in turn issue further `comptime` requests.

Because of this mutual dependency, a compiler cannot replace interleaved elaboration and `comptime` execution with an irreversible "finish all elaboration first, then run all `comptime` later" phase split.

When a type computation references a runtime object (via a `quote` parameter or runtime binder), it may observe only the admitted **identity** or **code description**—never the object's future runtime contents. By the time a concrete instance enters IIR, the `comptime` portion of every type must be complete, while legal runtime dependencies remain intact under the two-layer representation specified in [Representation of Runtime-Dependent Types](runtime-dependent-types.md).

### What May Cross the Freeze Boundary

| Item | Allowed in Frozen Definition Artifact? | Boundary Contract |
|---|---|---|
| Explicitly bound parameters and proved contracts | **Yes** | Preserved with stable binder identities and exact validity premises |
| Residual computations with legal deferral basis (e.g., `defer`, open `comptime` parameters) | **Yes** | Preserved with explicit input bindings, control dependencies, and provenance |
| Runtime-dependent items with semantic identity | **Yes** | Preserved via explicit binder references, never raw runtime addresses |
| Transient inference variables, active watchers, or local continuations | **No** | Must be completely solved, cancelled, or rejected before freezing |
| Failed or unfinished mandatory definition-time obligations | **No** | Must never be exported as a valid checked definition |

Crucially, **frozen does not mean fully concrete**. A frozen artifact may remain polymorphic and carry unresolved `comptime` residuals; what "frozen" guarantees is that the artifact is completely **self-interpretable** from its own explicit parameters, stable binders, and recorded contracts without referencing any live memory or mutable state from the checking session that created it.

### Two Execution Carriers with Identical Semantics

The compiler executes `comptime` code through two complementary carriers:

| Execution Carrier | Primary Role | Typical Invocation Context |
|---|---|---|
| **`comptime` interpretation** | Evaluates mixed-stage IR directly in place | Interleaved elaboration expressions, `defer` fragments, `inline if`, and partial expressions referencing local staged binders |
| **`comptime` invocation** | Executes compiled engine bytecode produced for standalone `comptime fn` declarations | Closed pure/impure `comptime` functions, type constructors, attribute builders, and reusable compile-time helpers |

Both carriers must obey **identical** stage, evaluation-order, type, resource, and side-effect semantics:

- Calling a `comptime fn` directly via invocation or stepping through an equivalent expression via interpretation must agree on values, error exits, and observable diagnostics.
- While the two carriers may be configured with different execution budgets or optimization tiers, budget differences never define a separate language subset or alter which valid programs are accepted.

### Normal Forms, Control Dependencies, and Execution Counts

Three semantic invariants govern residual execution across both stages:

1. **Normal-form heads do not unfold**: A normal-form application (`Identity<u32>`, `Tuple<.Es = Es>`) retains its head and evaluated arguments even when every argument is concrete. A legally preserved normal-form term is a finished value/type result, not a pending ordinary function call awaiting evaluation.
2. **Control dependencies gate `comptime` side effects**: When a compile-time branch condition (such as `inline if cond`) is not yet determined, the compiler must never speculatively execute `comptime` side effects in both branches. Only the taken branch executes once `cond` becomes concrete.
3. **Exact execution counts across queries and retries**: Default-argument computations, explicit `comptime` calls, and deferred expressions follow their own evaluation rules. Re-entering a query or resuming a suspended local goal never grants permission to execute a required `comptime` operation more than once.

### Stage-Invariant Contract Enforcement (`const`, `static`, and Residualization)

Evaluating or binding a value in `const`, `static`, or `comptime` never exempts it from runtime safety contracts once it enters the runtime universe (`U₀`):

1. **Verification of `const` and `static` initializers**: Every `refines` predicate (including callback refinements such as `refines { nonescaping_args(itself) }`), memory contract, and affine/linear obligation attached to a `const` or `static` declaration must be verified by the same verification pipeline as runtime functions—never skipped because the item is a top-level constant or static.
2. **Phase-independent `target_feature` function-pointer checks (DR-0017)**: Coercing a `^attrs.target_feature(...)` function to an ordinary function pointer must be rejected uniformly in `comptime_phase`, `const`/`static` initializers, and `runtime_phase` alike.
3. **No `comptime`-only types in runtime bindings or generic instantiations**: Generic runtime calls and runtime `let`/`var` bindings must reject `comptime`-only types (`Integer`, `Float`, `Type`, etc.) during elaboration (`luna check`) rather than letting them leak into IIR verification.

## Common Examples

### One Frozen Open Definition Instantiated Twice Independently

```flurry
use std.prelude.*;

pure comptime fn SelectType(wide: bool) -> Type {
    if wide {
        i64
    } else {
        i32
    }
}

fn keep_selected(
    comptime wide: bool,
    value: defer SelectType(wide),
) -> defer SelectType(wide) {
    value
}

test independent_instantiations {
    let narrow = keep_selected(false, 3i32);
    let wide = keep_selected(true, 7i64);
    println("{} {}", narrow, wide);
}
```

Freezing `keep_selected` saves the stable binder `wide` and the deferred residual `SelectType(wide)` shared by both the parameter and return type. Each call site instantiates the frozen definition inside a fresh local region—one binding `wide ↦ false` to yield `i32`, the other binding `wide ↦ true` to yield `i64`. Neither call may overwrite or reuse mutable type slots belonging to the other.

```text
Frozen definition: parameter wide; residual SelectType(wide); input and return share identical deferred type
Instance 1:        wide ↦ false; type computation ↦ i32
Instance 2:        wide ↦ true;  type computation ↦ i64
```

*(The notation above illustrates internal artifact relationships, not Flurry source syntax.)*

### Ordinary Computation vs. Non-Unfolding Normal-Form Application

```flurry
pure comptime fn Identity<T: Type> -> Type {
    T
}

typealias Element = Identity<u32>;

fn keep_element(value: Element) -> Element {
    value
}
```

`Element` aliases the normal-form application `Identity<u32>`. Inside `keep_element`, the input and output both have type `Element`, so returning `value` checks cleanly. Because normal-form heads do not unfold, the compiler does **not** deduce `Element == u32` from the body of `Identity`.

Accordingly, the following standalone function is **rejected**:

```flurry
fn invalid_element(value: u32) -> Element {
    value
}
```

No conversion or identity evidence equates `u32` with `Identity<u32>`, so returning a `u32` where `Element` is expected fails type checking at both normalization and instantiation time.

### Compile-Time Branching Selects Only the Taken Body

```flurry
fn select(comptime first: bool, left: i32, right: i32) -> i32 {
    inline if first {
        left
    } else {
        right
    }
}
```

At instantiation time, `first` determines which branch body is spliced into the concrete instance. However, `left` and `right` remain ordinary runtime value parameters: explicit argument expressions passed by the caller still obey ordinary call-argument evaluation rules. Selecting `left` inside the body does not retroactively suppress side effects that occurred while evaluating the caller's argument expression for `right`.

### Control-Guarded `comptime` Diagnostics Do Not Fire in Untaken Branches

```flurry
fn checked_mode(comptime enabled: bool, x: i32) -> i32 {
    inline if enabled {
        x
    } else {
        comptime {
            meta.compilation.err("mode is disabled");
        }
        0i32
    }
}

test enabled_branch_succeeds {
    let ok = checked_mode(true, 42i32);
    let _ = ok;
}
```

During normalization of `checked_mode`, `enabled` is unknown, so the `else` branch's `comptime` block carries the control guard `not enabled` and is **frozen** rather than executed eagerly. When `checked_mode(true, 42i32)` instantiates, only the `enabled == true` branch activates; the `else` branch never executes and compilation succeeds cleanly. Instantiating `checked_mode(false, 0i32)` activates the `else` branch and emits `"mode is disabled"` attributed to that call site.

### Rejected Example: Unconstrained Operation Inside an `ordinary` Deferred Definition

```flurry
fn invalid_add_selected(
    comptime wide: bool,
    value: defer SelectType(wide),
) -> defer SelectType(wide) {
    -- Rejected at definition time: `defer SelectType(wide)` is opaque
    -- before instantiation, and no contract guarantees `+ 1` on it.
    value + 1
}
```

Even though every future call with `true` or `false` would yield `i64` or `i32` (both of which support `+ 1`), `invalid_add_selected` is an `ordinary` definition. Freezing cannot export an unproved `ordinary` obligation by pretending it is a legal residual.

### Rejected Example: Passing a Runtime Condition to `inline if`

```flurry
fn invalid_runtime_inline(flag: bool, left: i32, right: i32) -> i32 {
    -- Rejected: `inline if` requires a `comptime` condition so branch
    -- selection completes during instantiation rather than at runtime.
    inline if flag {
        left
    } else {
        right
    }
}
```

Unlike an ordinary `if flag { left } else { right }` (which lowers to a runtime branch in IIR), `inline if` is a staging construct whose guarding control condition must resolve before IIR entry.

### Worked Trace: Two-Stage Instantiation With Interleaved Trait Selection

Consider an open function whose concrete type drives which trait implementation applies during instantiation:

```flurry
use std.prelude.*;

trait FormatKind {
    fn kind_name(*self) -> str;
}

impl FormatKind for i32 {
    fn kind_name(*self) -> str { "narrow" }
}

impl FormatKind for i64 {
    fn kind_name(*self) -> str { "wide" }
}

fn describe_selected(
    comptime wide: bool,
    value: defer SelectType(wide),
) -> str
where requires defer SelectType(wide) :- FormatKind
{
    value.kind_name()
}

test staged_trait_instantiation {
    println("{} {}", describe_selected(false, 1i32), describe_selected(true, 2i64));
}
```

Tracing the two compilation stages step by step:

1. **Normalization of `describe_selected`**:
   - Records rigid `comptime` parameter `wide: bool`.
   - Records deferred type `T = defer SelectType(wide)` and the declared contract `requires T :- FormatKind`.
   - Checks `value.kind_name()` at definition time strictly against the declared `FormatKind` contract—succeeding without executing `SelectType`.
   - Freezes the definition with zero live solver variables and exports the residual `SelectType(wide)` plus the trait obligation witness slot.
2. **Instantiation 1 (`wide ↦ false`)**:
   - Opens a fresh local region, invokes `SelectType(false) -> i32`, resolves `FormatKind for i32`, validates `1i32 : i32`, and emits concrete IIR returning `"narrow"`.
3. **Instantiation 2 (`wide ↦ true`)**:
   - Opens an independent fresh region, invokes `SelectType(true) -> i64`, resolves `FormatKind for i64`, validates `2i64 : i64`, and emits concrete IIR returning `"wide"`.

### Execution Carrier Selection and Parity Matrix

| Construct Being Evaluated | Default Execution Carrier | Side-Effect / Purity Rules | Result Parity Requirement |
|---|---|---|---|
| Closed `pure comptime fn` (e.g., `SelectType`) | Bytecode **invocation** (memoizable) | Pure; deterministic for equal canonical inputs | Identical to interpreting IR directly |
| Closed impure `comptime fn` (e.g., `require_enabled`) | Bytecode **invocation** (non-memoized) | Runs exactly once per explicit source request | Diagnostics and order identical across carriers |
| Mixed-stage `defer` expression capturing local binders | In-place **interpretation** | Obeys enclosing control guards (`inline if`) | Identical stage/type checking to invocation |
| `comptime { ... }` block referencing outer constants | **Interpretation** calling **invocation** helpers | Never replayed across goal retries or query re-entry | Identical semantics regardless of split |

## Key Differences from Rust, Zig, C, and C++

- **Zig**: Zig's `comptime` parameters similarly specialize definitions at instantiation time ([Zig Compile-Time Parameters](https://ziglang.org/documentation/master/#Compile-Time-Parameters)). Flurry additionally enforces `ordinary` definition-site checking against explicit contracts and preserves non-unfolding normal-form heads (`Name<...>`), so compile-time evaluability alone does not define type equivalence or skip definition checking.
- **Rust, C++, and C**: Rust uses trait bounds and `const` evaluation, C++ combines template deduction, concepts, and `static_assert`, and C uses preprocessor macros and `_Static_assert`. For detailed user-facing comparisons of two-stage checking across these languages, see [Normalization and Instantiation](../comptime/normalization-and-instantiation.md#design-comparison-across-systems-languages).

## Runtime Implementation Design Guidance

- **No interpreter calls in runtime code**: A lowered runtime instance never invokes a `comptime` interpreter to compute a type at runtime. Purely `comptime` parameters are erased from ordinary runtime calling conventions, while runtime parameters, linear/affine resources, runtime environments, and explicit runtime checks remain intact.
- **Preserve runtime work inside `Splice` methods**: Runtime code produced by or executed inside ordinary `Splice` methods is genuine runtime behavior—not residual `comptime` bookkeeping. Once its type and instance selection are settled, it must execute according to its lowered program semantics and must never be stripped merely because it participated in cross-stage delivery.

## Compiler Implementation Guidance

### Freeze-and-Instantiate Lifecycle

```mermaid
flowchart LR
    A["Definition Region (Mutable Arena)"] -->|"Settle Mandatory Obligations"| B["Freeze Gate"]
    B -->|"Reject Escaping Solver Cells"| C["Immutable Frozen Artifact"]
    C -->|"Call 1: wide = false"| D["Fresh Instance Region 1 -> IIR (i32)"]
    C -->|"Call 2: wide = true"| E["Fresh Instance Region 2 -> IIR (i64)"]
```

### Freezing Algorithm

```text
freeze_definition(region):
    settle all required definition-time obligations
    classify remaining work using language delay rules
    reject non-exportable unresolved inference or failed prerequisites
    rewrite local references into explicit stable binders
    serialize contracts with premises and residual control/data dependencies
    ensure no live solver cells, waiters or continuations escape
    finish or cancel local tasks
    return immutable checked result
```

Every residual node stored in a frozen artifact must capture six fields so instantiation can reconstruct its exact lexical and control context:

| Residual Field | Purpose |
|---|---|
| **Computation IR** | The deferred `comptime` expression or spliced branch body |
| **Stable input binder table** | Explicit references to parameters, captured constants, and runtime binders |
| **Post-evaluation checking obligations** | Type, trait, or stage obligations awaiting the residual's output |
| **Legal deferral basis** | Records *why* deferral is permitted (`defer`, open `comptime` param, `loose`, etc.) |
| **Guarding control conditions** | Enclosing `inline if` / `inline when` predicates that gate activation |
| **Dual provenance** | Definition origin plus slot for instantiation call-site attribution |

Saving only a function name and raw argument text is insufficient to reconstruct a residual that captured lexical bindings or stage premises.

### Instantiation Algorithm

Instantiation transforms a frozen artifact into a concrete IIR instance in six steps:

1. **Import into a fresh region**: Load the frozen checked definition into a brand-new local region and construct the call's concrete substitution and runtime binder bindings.
2. **Demand-driven activation**: Pull required outputs backward, activating only those residual computations whose concrete inputs and guarding control conditions are now satisfied.
3. **Evaluate via the appropriate carrier**: Execute each activated computation via `comptime` interpretation or bytecode invocation and publish both its concrete result and any validated evidence.
4. **Resume dependent elaboration**: Unblock elaboration obligations that waited on those results, completing type checking, trait candidate selection, and stage validation.
5. **Verify instantiation obligations**: Check `assumes` predicates and other instantiation-time PTC obligations; if any fail, abort instance delivery and attribute the diagnostic to both definition and call site.
6. **Verify `comptime`-completeness and emit IIR**: Confirm that no required `comptime` type computation remains pending before handing the instance to IIR validation.

If a `comptime` evaluation invokes another definition whose own elaboration has not yet completed, the engine records a real dependency edge rather than re-entrantly marking the target as already succeeded. Ordinary signature recursion and genuine self-referential value computation cycles are tracked and classified separately.

### Caching, Side-Effect Boundaries, and Acceptance Testing

Caching a **frozen computation description** (the immutable IR and residual graph of a definition) is fundamentally different from caching the result of an **impure execution**:

| Cached Entity | Safe to Memoize / Reuse Across Calls? | Governing Condition |
|---|---|---|
| **Frozen open definition IR** (`keep_selected`) | **Yes** (always immutable) | Source/dependency fingerprint unchanged; instantiated in a fresh local region per call |
| **`pure comptime fn` result** (`SelectType(true)`) | **Yes** | Keyed by `(BodyHash, canonical NormArgsHash)` with complete dependency verification |
| **Explicit impure `comptime` call** (`require_enabled(false)`) | **No** (never elided by return equality) | Must execute its exact source-requested count; resumed tasks advance from recorded checkpoints |
| **Speculative candidate trial state** | **No** (rolled back if rejected) | Only committed winning evidence enters outer context |

Definition artifacts are shared immutably across instantiations, while per-instantiation regions stay strictly isolated.

#### Concrete Example: Memoizable Pure Computation vs. Non-Replayable Impure Call

```flurry
pure comptime fn AlignUp(size: usize, align: usize) -> usize {
    (size + align - 1usize) / align * align
}

comptime fn check_limit(size: usize) {
    if size > 1024usize {
        meta.compilation.err("buffer exceeds static limit");
    }
}

fn reserve_block(comptime raw_size: usize) -> usize {
    comptime {
        check_limit(AlignUp(raw_size, 16usize));
    }
    AlignUp(raw_size, 16usize)
}
```

In `reserve_block`:

- `AlignUp(raw_size, 16usize)` is a `pure comptime fn`: evaluating it twice with identical canonical arguments `(raw_size, 16usize)` may safely reuse the memoized result.
- `check_limit(...)` is an impure `comptime fn` inside an explicit `comptime { ... }` block: it executes exactly once per concrete instantiation of `reserve_block`, never runs during speculative candidate trials, and never replays if a surrounding checking task suspends and resumes.

Acceptance tests must cover:

1. Instantiating the same frozen definition multiple times with distinct inputs;
2. Permuting input arrival order across calls;
3. Retrying a valid instantiation immediately after an earlier invalid instantiation failed;
4. Re-requesting an instantiation after cooperative cancellation;
5. Verifying zero shared mutable type slots and zero replayed `comptime` side effects across every scenario.
