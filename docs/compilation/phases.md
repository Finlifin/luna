# Compilation Pipeline

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/compilation/phases.md)

## Overview

A Flurry compiler incrementally transforms source programs into executable concrete instances. Some program constructs require only a value's type or operational contract before checking can proceed, whereas others require completing a compile-time computation before subsequent declarations, arguments, or control-flow branches can even be type-checked.

As a result, elaboration and `comptime` execution are inherently interleaved. The compilation pipeline defines **artifact contracts**—what invariants each intermediate representation must establish and what may legally remain deferred—rather than mandating a rigid batch sequence that finishes checking the entire program before executing any compile-time computation.

This contract-first organization enables three core engineering properties:

1. **Incremental responsiveness**: Definitions whose signatures and contracts are already checked can be queried by callers without eagerly instantiating unrelated modules.
2. **Sound two-stage checking**: `ordinary` open definitions are validated against their declared contracts at definition time rather than deferring all errors to instantiation sites.
3. **Target flexibility**: Concrete instances enter Instance Intermediate Representation (IIR) with `comptime`-complete types while retaining structured high-level constructs so host and device projection backends can each perform domain-specific lowering.

## Syntax

```text
comptime_function -> pure? comptime fn id(parameter*) (-> result)? clauses? (block | (= expr))
comptime_param -> comptime parameter
defer_expr -> defer expr
normal_form_head_application -> expr<argument*>
attribute -> ^expr
```

These source constructs directly influence stage boundaries, when computations execute, and what remains symbolic across compilation phases. Internal compiler representations—AST, HIR, normalization results, and IIR—do not introduce additional surface syntax.

## Formal Specification

### Checking, Evaluation, and Instantiation

Compilation separates three distinct semantic activities that cooperate on demand:

1. **Normalization (definition-site checking)**: Checks a declaration according to its `ordinary` or `loose` checking regime. It validates every required definition-time obligation against the declaration's stated contracts and preserves only the established contracts, stable bindings, and language-permitted deferred work.
2. **Compile-time evaluation (`comptime` interpretation and invocation)**: Executes compile-time computations whenever their required inputs and control conditions are available and their results are needed for checking, type formation, or code construction.
3. **Instantiation**: Binds concrete inputs to a checked open definition, resumes any legally deferred computations and obligations, and produces a concrete instance suitable for lowering. A concrete call encountered while checking another definition may be instantiated in place; the compiler does not wait for the entire source tree to finish parsing or normalizing before instantiating that call.

Two orthogonality invariants govern the interaction between checking and evaluation:

- **Checking completion does not imply evaluation completion**: A well-checked expression or definition may still depend on `comptime` parameters or deferred computations that await instantiation inputs.
- **Evaluation completion does not bypass checking**: Producing a concrete `comptime` value does not exempt that value or its surrounding expression from type compatibility, stage discipline, resource accounting, or contract verification.

Within a single call site, the callee's signature, the surrounding expected type, and all explicit arguments cooperate bidirectionally to constrain the call's fresh inference variables. For example, a later argument may supply the type needed to check an earlier unannotated lambda. This compile-time information flow strictly affects type and protocol resolution; it never reorders the runtime evaluation order of ordinary arguments.

### Separation of Symbolic Entity Classes

The pipeline strictly separates three classes of symbolic entities so inference never confuses a rigid contract, a runtime identity, and an ephemeral unknown:

| Entity Class | Origin | Mutability During Inference | Runtime Content Access |
|---|---|---|---|
| **Definition-site rigid parameter** | Quantified `where` or `comptime` parameter of an open definition | Fixed; cannot be specialized to satisfy a body operation | Unavailable at definition time |
| **Runtime-dependent identity** | `quote` runtime parameter or bound runtime object | Fixed to its specific runtime identity; cannot be rebound to another object of the same type | Type checking references identity only; it never reads future runtime contents |
| **Call-site inference variable** | Fresh unknown created for a specific call or local expression | Solvable within its valid constraints and candidate transaction scope | N/A (resolved before freezing or IIR entry) |

### Checking Regime Obligations Across Stages

| Checking Regime | Normalization (Definition Site) | Instantiation (Call Site) |
|---|---|---|
| **`ordinary`** | Must prove every non-deferred operation strictly from declared bounds and contracts; rejects unconstrained generic operations immediately | Substitutes concrete inputs, evaluates legal residuals (`defer`, `inline if`), and verifies `assumes` predicates |
| **`loose`** | Validates syntax, lexical scope, and statically known parts; preserves open operations as deferred residuals | Executes deferred computations and checks all deferred operations against concrete instantiated types |

### Delivery Boundaries

Each pipeline stage defines a strict contract between producer and consumer:

| Artifact | Mandatory Invariants (Must Provide) | Permitted Residuals (May Retain) |
|---|---|---|
| **AST** | Source structure, delimited grouping scopes, attribute attachments, and provenance spans | Unresolved names, unverified types, and pending semantic decisions |
| **HIR** | Canonical construct kinds, resolved or scoped bindings, structured resolution inputs, dedicated `take view` nodes, and checking context | Pending elaboration of types, parameter protocols, trait resolution, and `comptime` computations |
| **Normalization result** | Completed outcomes of all mandatory definition-time obligations, validated contracts with premises, and stable explicit binders | Language-permitted residual computations (such as `defer` expressions and open-parameter dependent work) and symbolic dependencies |
| **Concrete instance IIR** | Completed `comptime` portion of every type, resolved instance identities, validated operation interfaces, and high-level structured operations ready for target processing | Valid runtime dependencies with substitutions, structured control flow, closures, algebraic effects, error handling, and other high-level constructs |
| **Backend artifact** | Target-validated executable code, metadata, and artifacts fulfilling the declared target interfaces | Runtime execution obligations specified by the language and target ABI (value-dependent layout math, effect handling, environment acquisition, runtime checks) |

Two critical boundaries distinguish IIR from low-level backend IRs:

- **IIR does not require SSA form**: Completing the `comptime` portion of all types does not require lowering loops into CFG basic blocks with phi nodes, flattening closures, eliminating algebraic effects, or turning runtime-dependent type parameters into compile-time constants.
- **Normal-form heads remain intact**: Preserving a normal-form head application (such as `Identity<u32>` or `Tuple<.Es = Es>`) is a completed type result, not a pending computation. A normal-form head does not unfold into its body's return expression merely because its arguments are concrete, its function is marked `pure`, or the instance enters IIR.

### Demand Classification Across Pipeline Edges

Not every cross-declaration reference blocks on the same kind of artifact. Distinguishing demand strength prevents unnecessary serialization and false dependency cycles:

| Demand Class | Typical Trigger | Artifact Needed | Blocks on Target Body? |
|---|---|---|---|
| **Structural read** | Inspecting a `struct` field list, reading an explicit function signature, or resolving a static `mod` path | Parsed and HIR-lowered header / signature | No |
| **Contract query** | Checking a call to `is_odd(value - 1)` or checking memory/reachability contracts at a public boundary | Normalized signature, parameter roles, effects, and memory contracts | No |
| **Concrete value query** | Evaluating `SelectType(true)`, reading a `const` array bound, or running a `comptime` attribute builder | Complete `comptime` evaluation of the target computation | Yes |

### Failure and Isolation Boundaries

Failure handling obeys strict non-contamination rules across every stage boundary:

- **No error placeholders in executable instances**: When a mandatory computation fails, an `ordinary` definition-time obligation remains unsatisfied, required implementation evidence is missing, or a runtime environment cannot be delivered, the compiler must reject the instance. Placeholders synthesized to keep IDE analysis responsive on unrelated declarations must carry failure propagation flags and may never be promoted into valid backend inputs.
- **No live inference state across freeze boundaries**: Legally deferred computations may cross definition-checking boundaries as frozen residuals, but frozen artifacts must never retain live references to transient inference variables, active wait tickets, continuations, or uncommitted candidate state from the checking session. See [Two-Stage Computation and Freezing](staging-and-freezing.md) for the exact freezing contract.
- **Provenance preservation on failure**: Any error detected during instantiation, IIR validation, or target lowering must preserve the complete provenance chain linking the definition site, the instantiating call site, and any macro or generated-code origin.

### Reading Map

| Document | Scope |
|---|---|
| [Source Preparation, Parsing, and HIR](syntax-and-hir.md) | Engineering input dependencies, nested attribute prefixes, context-sensitive delimiter boundaries, and dedicated `take view` lowering |
| [Elaboration and Contextual Checking](elaboration.md) | Bidirectional constraint flow, rigid parameters vs. solvable unknowns, parameter role routing, and unified call evaluation plans |
| [Local Dependencies and Suspension](local-dependencies.md) | Goal boundaries, incremental observation, lossless watcher registration, wakeup deduplication, failure propagation, and cancellation |
| [Candidate Solving and Commitment](candidate-solving.md) | Structural index completeness, PTC boundaries, transaction rollback scope, and non-replayable `comptime` execution boundaries |
| [Two-Stage Computation and Freezing](staging-and-freezing.md) | `comptime` interpretation vs. invocation, residual freezing, instantiation resumption, and control-dependency preservation |
| [Representation of Runtime-Dependent Types](runtime-dependent-types.md) | Internable holed `TypeCore`, reference-side substitutions, environment delivery plans, and IIR entry verification |
| [Incremental Queries and Diagnostics](incremental-queries.md) | Stable reusable results, dependency fingerprinting, invalidation, real cycle detection, error recovery, and FCU `.flimg` persistence |
| [IIR and Code Delivery](iir-and-codegen.md) | High-level instance IR invariants, type-completion criteria, lowering contracts, and target projection validation |

## Common Examples

### Computing a Parameter Type During Call Elaboration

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

test select_type_call {
    let result = keep_selected(true, 7i64);
    println("{}", result);
}
```

This test prints `7`. During normalization of `keep_selected`, the body simply returns `value`, whose deferred type matches the declared return type identically; no operations requiring a concrete integer representation occur at definition time. At the call site, supplying `true` triggers `SelectType(true)` during call elaboration, yielding `i64`, which then checks both `7i64` and `result`.

| Stage Activity | Established Information |
|---|---|
| Normalize `keep_selected` | `wide` is a `comptime bool` parameter; `value` and return type share the identical deferred expression `SelectType(wide)` |
| Prepare call `keep_selected(true, 7i64)` | Bind `wide` to `true`; observe ordinary argument `7i64` |
| Evaluate `comptime` type | Invoke `SelectType(true)` and obtain concrete type `i64` |
| Complete call checking | Verify `7i64` matches `i64`; determine `result` has type `i64` |
| Deliver concrete IIR | Retain plain `i64` value forwarding; `SelectType` no longer appears as a pending type computation |

#### Rejected Example: Supplying a Runtime Value to a `comptime` Parameter

```flurry
fn runtime_select(flag: bool, x: i64) -> i64 {
    keep_selected(flag, x)
}
```

This declaration is rejected at compile time with a stage mismatch diagnostic. Because `flag` is only known at runtime, it cannot satisfy `comptime wide: bool`. The compiler does not synthesize a runtime type factory or implicit dynamic dispatch wrapper to bridge a `comptime` parameter boundary.

### Mutual Recursion Relies on Declared Signatures

```flurry
fn is_even(value: u32) -> bool {
    if value == 0 {
        true
    } else {
        is_odd(value - 1)
    }
}

fn is_odd(value: u32) -> bool {
    if value == 0 {
        false
    } else {
        is_even(value - 1)
    }
}
```

Both function bodies check cleanly against each other's declared signatures:

1. Checking `is_even` issues a **contract query** on `is_odd` (`fn(u32) -> bool`), which completes without inspecting `is_odd`'s body.
2. Checking `is_odd` issues a **contract query** on `is_even` (`fn(u32) -> bool`), which likewise completes immediately.
3. Neither body requires a compile-time value from the other, so no cycle exists.

This contrasts sharply with a concrete `comptime` value cycle (such as two `const` definitions whose initializers mutually evaluate each other), where both declarations issue **concrete value queries** on one another and must be rejected with a concrete cycle diagnostic.

### Normal-Form Heads Survive Into Concrete IIR Without Unfolding

```flurry
pure comptime fn Tagged<T: Type> -> Type {
    T
}

fn pass_tagged(x: Tagged<u32>) -> Tagged<u32> {
    x
}
```

When `pass_tagged` enters concrete IIR:

- Every `comptime` computation inside the signature has completed, producing the concrete normal-form head `Tagged<u32>`.
- The compiler does **not** unfold `Tagged<u32>` into `u32` even though `u32` is concrete and `Tagged` is `pure`.
- Attempting to pass a plain `u32` directly to `pass_tagged` is rejected as a type mismatch (`u32` vs. `Tagged<u32>`).

### Attributes Evaluate Across Elaboration and Inform Lowering

```flurry
^attrs.packed.byte
struct CompactHeader {
    kind: u8,
    length: u32,
}

const COMPACT_BYTES = Type.size_of(CompactHeader);
```

This example demonstrates how an attribute expression crosses multiple pipeline boundaries cleanly:

1. **AST / HIR**: Attaches `^attrs.packed.byte` to `CompactHeader` with full source provenance.
2. **Elaboration & `comptime`**: Evaluates `attrs.packed.byte` into a `meta.Object` layout directive before computing `Type.size_of(CompactHeader)`.
3. **Instantiation / IIR**: Fixes `COMPACT_BYTES = 5` (1 byte + 4 bytes with no padding) and preserves the packed layout contract for target lowering so backend field loads emit aligned-safe accesses on every target architecture.

### Interleaved `comptime` and Elaboration Within One Call Site

```flurry
use std.prelude.*;

pure comptime fn WidthBits(wide: bool) -> u32 {
    if wide { 64u32 } else { 32u32 }
}

fn describe_width(
    comptime wide: bool,
    value: defer SelectType(wide),
    label: fn(u32) -> u32,
) -> u32 {
    let _ = value;
    label(WidthBits(wide))
}

test interleaved_call {
    let bits = describe_width(false, 9i32, |n| n + 8u32);
    println("{}", bits);
}
```

In `interleaved_call`, elaboration binds `wide = false`, invokes `SelectType(false)` to check `9i32` against `i32`, invokes `WidthBits(false)` to obtain `32u32`, and checks the unannotated lambda `|n| n + 8u32` against `fn(u32) -> u32`—all within the same elaboration region before delivering a concrete IIR instance that outputs `40`.

### End-to-End Pipeline Walkthrough of a Generic Staged Function

Tracing `keep_selected(true, 7i64)` across every pipeline artifact illustrates how invariants tighten progressively from source text to executable code:

| Pipeline Boundary | Concrete State of `keep_selected(true, 7i64)` |
|---|---|
| **1. AST** | Preserves exact source tokens, `comptime` / `defer` syntax nodes, call argument spans, and attribute prefixes without resolving `SelectType` |
| **2. HIR** | Binds `keep_selected`, `SelectType`, `wide`, `value`, and `i64` to declaration/local identities; marks `defer SelectType(wide)` as a deferred type node |
| **3. Normalization** | Validates `keep_selected` as an `ordinary` definition: `value`'s deferred type identically matches the return type `defer SelectType(wide)`; no concrete arithmetic or layout is demanded at definition time |
| **4. Frozen Artifact** | Strips all transient solver state; stores immutable `wide` binder, frozen residual `SelectType(wide)`, and proved identity contract (`param_type == return_type`) |
| **5. Instantiation** | Allocates a fresh instance region for `wide ↦ true`; activates `SelectType(true)` via `comptime` invocation, obtaining `i64`; checks `7i64` against `i64` |
| **6. Concrete IIR** | Emits concrete `fn(value: i64) -> i64 { value }`; `comptime` parameter `wide` is erased from runtime calling convention, and zero pending `comptime` computations remain |
| **7. Backend Artifact** | Lowers to native machine code (LLVM or fast dev backend) passing `i64` in a register and returning it directly |

### Error Attribution Matrix Across Pipeline Stages

Because checking, evaluation, and lowering are interleaved, clear diagnostics must attribute each error to its exact responsible stage and origin:

| Failure Kind | Stage Where Detected | Required Provenance Chain |
|---|---|---|
| Delimiter ambiguity or malformed attribute prefix | **AST / Parser** | Exact source byte span and enclosing header construct |
| Unresolved identifier or illegal wildcard re-export | **HIR / Name Resolution** | Source span + import / module chain |
| Unconstrained operation on rigid `where T` parameter | **Normalization** | Definition site only (independent of call sites) |
| Stage mismatch (passing runtime value to `comptime` param) | **Call Elaboration / Instantiation** | Call-site argument span + callee `comptime` parameter declaration |
| `assumes` failure or `meta.compilation.err` inside `inline if` | **Instantiation** | Dual provenance: definition-site guard/assertion + concrete instantiating call site |
| Pending `comptime` type computation or dangling runtime env | **IIR Validator** | Internal invariant failure diagnostic with offending `TypeRef` origin |
| Unsupported target intrinsic or ABI layout violation | **Target Projection / Backend** | Intrinsic call span + target configuration triple / package metadata |

## Key Differences from Rust, Zig, C, and C++

- **Rust**: `rustc` similarly uses staged representations such as HIR and MIR to separate syntactic desugaring from control-flow and borrow analysis ([Rust HIR](https://rustc-dev-guide.rust-lang.org/hir.html), [Rust MIR](https://rustc-dev-guide.rust-lang.org/mir/index.html)). Flurry's pipeline additionally distinguishes definition-site checked contracts, frozen residual `comptime` computations, and a high-level IIR whose types are `comptime`-complete while retaining structured control flow, runtime-dependent types, and algebraic effects; IIR should not be equated by name to a CFG or SSA representation.
- **Zig**: Zig uses `comptime` parameters to drive instantiation-time specialization. Flurry combines `comptime` instantiation with explicit `ordinary` definition-site checking against contracts and non-unfolding normal-form type heads; stage boundaries are therefore defined by both checking regimes and normal-form identity rather than by instantiation-only evaluation.
- **C and C++**: C++ performs template argument deduction and substitution during instantiation, while C relies on preprocessing macros or external code generation followed by checking concrete translation units. Neither has an equivalent open-definition checking boundary paired with frozen residual `comptime` computations. For detailed user-facing stage comparisons, see [Normalization and Instantiation](../comptime/normalization-and-instantiation.md#design-comparison-across-systems-languages).

## Runtime Implementation Design Guidance

- **No compiler machinery at runtime**: Generated executables receive ordinary arguments, linear/affine resources, and explicitly delivered runtime environments. Runtime calls never re-invoke elaboration, trait search, or the Propositional Type Constraint (PTC) solver.
- **Consume compile-time work, preserve runtime work**: Completed `comptime` type computations are fully consumed before runtime execution. Explicit runtime checks, `Splice` method runtime work, algebraic effect handling, and runtime environment acquisition remain intact in generated code.
- **Behavioral equivalence under lowering**: The compiler and backends may transform internal representations and execution carriers, provided they preserve source-specified evaluation counts, evaluation order, observable control effects, runtime dependency identities, and cleanup/drop order. Two expressions having the same result type never authorizes arbitrary reordering or elimination of side effects.

## Compiler Implementation Guidance

### Layered Architecture and Bidirectional Demand

```mermaid
flowchart TD
    A["Project Inputs & Macro Prep"] --> B["AST"]
    B --> C["HIR"]
    C --> D["Elaboration & Normalization"]
    D <--> E["Comptime Interpretation / Invocation"]
    D --> F["Frozen Checked Results & Legal Residuals"]
    F --> G["Instantiation"]
    G <--> E
    G --> H["IIR: High-Level Concrete Instances"]
    H --> I["Target Validation & Lowering"]
    I --> J["Code & Build Artifacts"]
```

Back-edges in the pipeline diagram represent genuine demand-driven data dependencies, not repeated blind re-execution of the same source program. Every cross-stage request is classified into structural read, contract-only query, or concrete value query; only the third class must wait for evaluation of a concrete value.

Static module and type containers come from `mod`, `struct`, `enum`, and `union` definitions that satisfy the clause-free static-scope rules; module discovery, file layout, and macro preparation follow [Code Organization](../code-organization/index.md).

### Separate Identity Domains Inside the Compiler

Compiler internals must maintain five distinct identity domains and never conflate them into a single shared integer space or string table:

| Internal Domain | What It Identifies | Lifetime Scope |
|---|---|---|
| **Declaration identity** | Which item in which package/module was declared | Stable across sessions (via content/path fingerprint) |
| **Package build instance** | Which target triple, build mode, and tracked configuration applies | Per build configuration |
| **Type identity** | Canonical `TypeCore`, normal-form heads, and runtime-dependent substitutions | Process-wide (frozen) or per-image (`.flimg`) |
| **Local binding ID** | Lexical variable, parameter, or capture slot inside one body | Scoped to its enclosing declaration/body |
| **Transient inference variable** | Ephemeral unknown allocated inside one elaboration region | Destroyed before freezing; never persisted |

### Stage-by-Stage Delivery Verification Checklist

Before handing an artifact across a pipeline boundary, the producer and verifier enforce six sequential gates:

1. **AST -> HIR**: Every construct carries its exact semantic kind and source/generated provenance; every recognized `take view` operation is lowered to its dedicated HIR node kind rather than left as an untyped member lookup.
2. **HIR -> Normalization**: All mandatory `ordinary` definition-site obligations succeed; acquired evidence and branch premises are recorded explicitly without leaking trial mutations.
3. **Normalization -> Frozen Artifact**: Only language-permitted residual computations are exported; all local tasks are terminated or cancelled, and zero live solver cells, wait tickets, or continuations escape the local region.
4. **Frozen Artifact -> Instantiation**: Every `comptime` type computation required by the concrete instance finishes; all runtime-dependent type substitutions bind legally to in-scope parameters, locals, or delivered environments.
5. **Instantiation -> IIR**: The IIR validator confirms type `comptime`-completeness, operation stage consistency, and well-formed high-level interfaces; target projection backends subsequently validate target-specific capabilities, intrinsics, and representations.
6. **Backend -> Artifact Delivery**: Before publishing executable or library artifacts, confirm that all target requirements and required safety-tier verification obligations (`safe` / `unsafe` / `verified`) have passed; any failure retains its full provenance chain from definition through instantiation and generated code.

### Sharing, Isolation, and Cost Accounting

Identical pure dependencies may trigger a single shared, reusable computation, but the pipeline must never merge work across distinct inputs, distinct package build instances, distinct runtime environments, or different target configurations.

Compilation performance instrumentation should track costs separately across five buckets:

- **Parsing and HIR lowering**,
- **Constraint and candidate solving**,
- **`comptime` interpretation and bytecode invocation**,
- **Instance expansion and verification**, and
- **Target code generation and linking**.

Raw AST node count alone never accurately predicts total compilation work in a staged language with `comptime` execution and candidate search.
