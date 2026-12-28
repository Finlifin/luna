# IIR and Code Delivery

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/compilation/iir-and-codegen.md)

## Overview

When a concrete instance's types are completely resolved, the instance can still contain structured loops, capturing closures, rich pattern matching, error propagation, and algebraic effect handlers. Finishing compile-time type computation and lowering a program into flat machine instructions are two distinct architectural boundaries.

**Instance Intermediate Representation (IIR)** captures this high-level, `comptime`-complete concrete instance for target validation, domain-specific optimization, and downstream lowering. Entering IIR does **not** require converting the program into Static Single Assignment (SSA) form.

Keeping IIR structured above SSA yields three concrete benefits:

1. **Multi-backend reuse**: Host native backends (LLVM, Cranelift, or direct native emitters) and target projection backends (such as GPU/accelerator kernels or synthesis passes) all consume one unified validated instance representation.
2. **Faithful resource and control-flow lowering**: Cleanup scheduling, algebraic effect ABI selection, and error result propagation operate directly on structured scopes instead of reverse-engineering control-flow graphs.
3. **Domain-specific synthesis**: High-level bit-vector, matching-automaton, and tensor algebras remain directly visible to optimization and program-synthesis passes.

## Syntax

```text
while_statement -> while label? expr block
lambda -> |anchored_parameter*| (-> expr)? expr
effect_elimination -> expr# { case_arm* }
error_elimination -> expr! { error_arm* }
```

These source constructs retain their structured semantic intent inside IIR. The concrete binary or in-memory encoding of IIR is an internal compiler design concern and adds no surface syntax.

## Formal Specification

### What "Type-Complete" Means in IIR

An IIR instance guarantees that every type's **compile-time portion** is fully resolved:

- Every template hole inside every `TypeRef` carries a valid substitution, and every runtime dependency is explained by the instance's parameters, in-scope local bindings, or explicitly delivered runtime environment.
- **Normal-form heads stay intact**: Retaining a valid normal-form application (such as `Identity<u32>`) in IIR is a completed type result, not an unfinished function body waiting to be unfolded.
- **No unfinished mandatory work slips through**: Uncompleted ordinary `comptime` type computations, unresolved mandatory inference variables, failed trait evidence, or dangling dependency environments may **never** enter a valid IIR instance under the excuse that "a high-level IR can stay open."
- **Runtime information remains preserved**: Type completeness does not require erasing all runtime-dependent information. Value-dependent sizes, runtime operation environments, and dynamic source branches remain intact according to their respective runtime semantics.

| Artifact Property | Required at IIR Entry? | Permitted After IIR Entry? |
|---|---|---|
| All `comptime` type computations finished | **Yes** (mandatory) | Already consumed |
| Normal-form type heads (`Identity<u32>`, `Tuple<...>`) | Preserved intact | Lowered to physical layout by backend |
| Runtime-dependent substitutions (`Sensor<cal>`) | Bound to `Γ` / `EnvironmentPlan` | Co-transformed across renames and SSA |
| Structured control flow (`while`, `if`, `match`) | Retained directly | Lowered to CFG / SSA by backend if needed |
| Unresolved inference variables or failed evidence | **Forbidden** | **Forbidden** |

### High-Level Structure and Observable Behavior

IIR preserves high-level semantic constructs directly so downstream analyses, synthesis passes, and specialized projection backends can operate without reconstructing lost intent:

- Structured control flow (`if`, `while`, `for`, labeled exits);
- Patterns, scrutinee discrimination, and move/view bindings;
- Closure captures and explicit capture environments;
- Algebraic effect requests, direct-passing handlers, and continuation/return relationships;
- Linear/affine resource ownership and cleanup/drop delivery plans.

Every downstream lowering pass must strictly preserve the observable behavior of these constructs. Entering IIR does not prematurely commit to a single target's instruction selection or ABI layout details; calling conventions, target representations, and platform capabilities are validated at the appropriate target delivery boundary, and final code generation must never receive unresolved mandatory obligations.

### Strict Separation of Errors and Algebraic Effects

Although both errors and algebraic effects can cause non-local control transfers, IIR preserves their distinct semantic and ABI contracts:

| Mechanism | Delivery Protocol | Continuation Capture | IIR Representation Requirement |
|---|---|---|---|
| **Error handling (`!E T`, `expr! { ... }`)** | Tagged/error-result value delivery and propagation | None (purely return-path discrimination) | Preserves error result union/row, handler arm ordering, and resource cleanup on error exits |
| **Algebraic effects (`#op R`, `op(...)#`, `expr# { ... }`)** | Control-backend transfer (direct-passing, pooled multi-prompt stack, or async control chain) | Supported per effect ABI category | Preserves operation identity, handler scope, return/resume contract, and linear resource tracking |
| **Capabilities** | Trait protocol + elaboration evidence | None (ordinary static/environment parameter passing) | Stored as committed evidence and environment delivery plans; never forces an ad-hoc handler list onto every function signature |

Errors and effects may compose freely within the same function, but a compiler must never collapse them into one unified low-level jump or exception ABI at the expense of return targets, resumption counts, or cleanup ordering.

### Target Projection and Pipeline Boundaries

A projection backend consuming IIR may perform its own high-level target-specific transformations (for instance, GPU kernel structuring, SIMD bit-vector synthesis, or specialized memory-space lowering). At the projection boundary:

- The backend must validate all actual runtime dependencies, target intrinsics, data representations, and calling conventions, and must fulfill the typed interface contract previously declared to the frontend.
- `build` refers to the **host pipeline** by default; device or target libraries read their own explicit package configurations.
- A backend may never silently alter or contradict compile-time type computations already finalized by the frontend.

## Common Examples

### Loops Remain Structured Operations in IIR

```flurry
fn even_by_loop(value: u32) -> bool {
    var remaining = value;
    var even = true;

    while remaining != 0 {
        even = not even;
        remaining -= 1;
    }
    even
}
```

At IIR entry, the compiler knows `remaining: u32`, `even: bool`, and the return type `bool`, while keeping the structured `while` loop, variable updates, and exit value intact. IIR does not need to synthesize SSA phi nodes for `remaining` and `even`; any backend that targets SSA (such as LLVM) constructs basic blocks and SSA definitions downstream from this structured form.

### Closure Types Are Known While Environments Are Built at Runtime

```flurry
use std.prelude.*;

fn show_shifted(value: i32, bias: i32) {
    let shift = |input: i32| input + bias;
    println("{}", shift(value));
}
```

Elaboration fixes the closure's parameter type (`i32`), return type (`i32`), and capture set (`bias: i32`), while the runtime value of `bias` arrives at call time. IIR preserves the capture bindings and cleanup responsibilities cleanly; downstream optimization passes may eliminate environment allocation or inline `shift`, provided evaluation order and resource semantics remain identical.

### Effect Requests Preserve Handler Relationships

```flurry
use std.prelude.*;

effect read_number() -> u32;

fn twice_input() -> #[read_number] u32 {
    let number = read_number()#;
    number * 2u32
}

test direct_effect_iir {
    let result = twice_input()# { read_number() => 7u32, }
    println("{}", result);
}
```

This prints `14`. IIR retains the `read_number()#` request, its enclosing handler arm `read_number() => 7u32`, and the linkage between request and result so the selected control backend can lower it via direct passing or the appropriate effect ABI. Finishing type computation never requires flattening all handlers prematurely.

### Error Handling Is Result Delivery

```flurry
use std.prelude.*;

enum InputErr { Missing, }

fn load_number(present: bool) -> !InputErr u32 {
    if present {
        7u32
    } else {
        error InputErr.Missing
    }
}

test error_result_iir {
    let result = load_number(false)! { .Missing => 0u32, }
    println("{}", result);
}
```

This prints `0`. `load_number(false)! { .Missing => 0u32, }` discriminates an error result value without capturing or managing a delimited continuation of `load_number`, using a completely separate delivery protocol from `read_number()#`.

### Composing Effects and Errors Without Merging Their ABIs

```flurry
use std.prelude.*;

fn load_or_read(present: bool) -> #[read_number] !InputErr u32 {
    if present {
        read_number()#
    } else {
        error InputErr.Missing
    }
}

test compose_effect_and_error {
    let res = (load_or_read(true)# { read_number() => 21u32, })! {
        .Missing => 0u32,
    };
    println("{}", res);
}
```

IIR tracks `read_number` through the effect-handler protocol and `InputErr` through the error-result protocol independently. When `present == true`, the inner `# { ... }` handles the effect to yield `!InputErr u32` (`21u32`), and the outer `! { ... }` eliminates the error row to produce `21u32`.

### Resource Cleanup Across Structured Exits in IIR

```flurry
use std.prelude.*;

struct Guard {
    id: u32,
}

fn early_return_with_resource(flag: bool) -> !InputErr u32 {
    let guard = Guard { id: 1u32 }
    if not flag {
        return error InputErr.Missing;
    }
    guard.id
}
```

Because IIR preserves structured scopes, early returns, and error exits explicitly, lowering schedules cleanup/drop responsibilities deterministically along both the normal exit path and the `error InputErr.Missing` exit path before any backend constructs flat CFG basic blocks or SSA phi nodes.

### Labeled Structured Loops and Value Delivery

```flurry
fn find_first_even(limit: u32) -> ?u32 {
    var i = 1u32;
    var found: ?u32 = null;
    while :search i <= limit {
        if i % 2u32 == 0u32 {
            found = i;
            break search;
        }
        i += 1u32;
    }
    found
}
```

In `find_first_even`, IIR preserves the loop label `:search`, the lexical `break search` target, the optional return type `?u32`, and the exact update order of `i` and `found`. Downstream CFG lowering translates `:search` into an explicit exit block while preserving every cleanup edge crossing out of the loop body.

### Target Projection Boundary Example: Host vs. Device Entry Contract

When a function or kernel is marked for projection to a non-host execution domain:

1. **Frontend & Instantiation**: Completes all `comptime` type computations, verifies all `ordinary` contracts, and validates the host-visible launch signature.
2. **IIR Handoff**: Delivers the concrete structured instance alongside its explicit target metadata (`build.package_metadata` for the device library, never silently inheriting host `build` defaults).
3. **Target Projection Backend**:
   - Verifies that every referenced intrinsic, memory space, and numeric width is supported on the target;
   - Rejects unsupported host-only effects, dynamic allocations, or host pointers crossing into device address space;
   - Emits target artifacts plus the typed launch descriptor required by the host-side library interface.

### Comparison of Lowering Invariants Across Four Sensitive Features

| Feature | Preserved in IIR? | Lowering Must Preserve | Forbidden Shortcut |
|---|---|---|---|
| **Structured loops (`while`, labeled `break`)** | Yes | Exact lexical target, iteration order, and scope cleanup | Dropping intermediate drop edges on early `break` |
| **Closures (`\|x\| x + bias`)** | Yes | Capture order, affine move state, and environment cleanup | Reusing a static global slot across concurrent calls |
| **Error handling (`!E T`, `expr! { ... }`)** | Yes | Error row identity, exact arm matching order, non-continuation return | Merging into a heavyweight continuation capture ABI |
| **Algebraic effects (`#[op] R`, `expr# { ... }`)** | Yes | Operation identity, prompt scope, return/resume multiplicity | Collapsing into a single-exit error tag that loses `resume` |
| **Bit-vector views (`x'bitvec`)** | Yes | Explicit bit widths, slice offsets, and writeback semantics | Widening or silently discarding bits without explicit contract |

### Rejected Cases at the IIR Entry and Target Projection Gates

The following table summarizes invalid instances that the IIR entry validator or target projection gate **must reject** before machine code generation:

| Invalid Instance Pattern | Rejecting Gate | Why It Must Never Reach Codegen |
|---|---|---|
| Deferred `SelectType(wide)` still un-evaluated on a concrete function | **IIR Entry Validator** | `comptime` portion of type is incomplete; physical ABI and layout are undefined |
| Unresolved inference variable `?T` left in a dead branch | **IIR Entry Validator** | Every reachable and unreachable typed node in a concrete instance must have resolved mandatory types |
| Dangling runtime binder `R_local` in a returned `TypeRef` | **IIR Entry Validator** | No legal `EnvironmentPlan` can acquire destroyed stack storage after return |
| Control-flow join merging `Sensor<first.ref>` and `Sensor<second.ref>` | **IIR Entry Validator / SSA Lowering** | Equal body bit-width does not permit merging distinct runtime dependency identities |
| Host-only intrinsic invoked inside a GPU/device projected kernel | **Target Projection Validator** | Target does not implement the requested intrinsic or memory space |
| Function address bit-cast across host and device execution domains | **Target Interface Validator** | Distinct execution domains require explicit library launch protocols |

### Worked Lowering Trace: Structured IIR to Host SSA Backend

Tracing `even_by_loop` from IIR into an SSA backend (such as LLVM) clarifies where SSA responsibility actually begins:

1. **At IIR entry**:
   - Locals `remaining: u32` and `even: bool` exist as mutable structured slots.
   - `while remaining != 0 { even = not even; remaining -= 1; }` is a single structured loop node with explicit exit value `even`.
   - Zero SSA versions (`remaining_0`, `remaining_1`) or phi nodes exist yet.
2. **During host CFG / SSA lowering (downstream of IIR)**:
   - The backend emits `entry`, `loop.cond`, `loop.body`, and `loop.exit` basic blocks.
   - Mutable slots lower either to stack `alloca` + `mem2reg` or direct SSA phi nodes (`%remaining = phi i32 [ %value, %entry ], [ %next, %loop.body ]`).
   - If any local carried a runtime-dependent `TypeRef`, the lowering pass records the mapping from old IIR local slot to new SSA value inside the environment metadata so debug info and drop plans remain coherent.
3. **During alternative non-SSA or synthesis lowering**:
   - A structured shader/device backend or bit-vector synthesis pass consumes the structured `while` and bit-vector nodes directly without first destroying loop structure into arbitrary CFG branches.

## Key Differences from Rust, Zig, C, and C++

- **Rust MIR, GCC GENERIC, and LLVM IR**: `rustc` lowers to a CFG-based MIR for borrow checking and optimization ([Rust MIR](https://rustc-dev-guide.rust-lang.org/mir/index.html)), GCC provides a higher-level tree representation in GENERIC ([GCC GENERIC](https://gcc.gnu.org/onlinedocs/gccint/GENERIC.html)), and LLVM IR mandates SSA form ([LLVM IR](https://llvm.org/docs/LangRef.html)). These are concrete reference points for compiler representation tiers, but Flurry's IIR contract is defined by its own invariants (`comptime`-complete types, runtime-dependent substitutions, structured control flow, and separated error/effect protocols) rather than by analogy to any single existing IR.
- **Target ABI vs. internal pipeline**: Compilers for C, C++, Rust, and Zig may choose varying internal IR stacks while honoring each language's calling, resource, and result contracts. Flurry's distinct error and effect delivery protocols are specified in [Effect ABI and Replaceable Control Backends](../algebraic-effect-and-delimited-continuation/effect-abi.md).

## Runtime Implementation Design Guidance

- **Respect calling, resource, and environment contracts**: Lowered code must pass ordinary arguments, realize closure captures and linear/affine drop responsibilities, and implement error result discrimination and algebraic effect control transfer separately—never merging them into a single low-level jump that corrupts return targets, resumption multiplicity, or cleanup order.
- **Erase pure compile-time work; retain genuine runtime work**: Finished compile-time type computations never execute at runtime, while explicit runtime checks, valid value-dependent layout calculations, and runtime work inside `Splice` methods remain intact. Dependency identities and their actual acquisition paths must match across every call and drop boundary.
- **Execution-domain entry discipline**: Loading, launching, and synchronizing target-projected entry points is managed through their declared library interfaces. An ordinary host function pointer and an entry point belonging to another execution domain (e.g., a device kernel) may never be interchanged by raw bit-casting.

| Runtime Concern | Mandatory Preservation Rule |
|---|---|
| **Ordinary value calls** | Follow target calling convention with `comptime` params erased |
| **Closures** | Allocate/pass capture environment per call; run affine drops on exit |
| **Error results (`!E T`)** | Discriminate tagged error union/row; no continuation frame capture |
| **Algebraic effects (`#[op] R`)** | Execute via selected control backend (direct passing, stack pool, or async chain) |
| **Cross-domain entries** | Invoke exclusively via typed host-to-target library launch APIs |

## Compiler Implementation Guidance

For bit-vector operations, IIR may retain width-explicit concatenation, extraction, and bit-range updates so downstream synthesis passes can extract finite bit-mappings and verify target-optimal sequences; see [BitVec Algebra and Program Synthesis](../program-synthesis/bitvec-algebra.md).

### IIR-to-Backend Pipeline

```mermaid
flowchart TD
    A["Instantiated Concrete Body"] --> B["IIR Entry Validator"]
    B --> C["Structured IIR (Comptime-Complete Types)"]
    C --> D["High-Level Synthesis (BitVec / Automata / Tensor)"]
    D --> E["Host Codegen (LLVM / Fast Native Backend)"]
    D --> F["Target Projection Backend (Device / Accelerator)"]
    E --> G["Delivery Gate & Artifact Publication"]
    F --> G
```

### IIR Validator

Every concrete instance passes through a structural and semantic validator before target lowering:

```text
verify_instance_iir(instance):
    check all type references under their binding environments
    reject pending required comptime type computations
    reject unresolved mandatory inference and failed evidence
    check local control targets, value roles and operation interfaces
    check dependency identities and environment-delivery relations
    preserve resource/specification information for its responsible passes
    retain origins for every diagnostic-relevant operation
```

Note two scope boundaries of the validator:

1. It does **not** require instructions to be in SSA form.
2. Preserving resource and program-verification specifications in IIR does **not** route memory propositions into PTC; the program verification layer handles its own proof obligations, and the final artifact gate enforces every verification requirement demanded by the build's safety tier (`safe`, `unsafe`, `verified`).

### Lowering Contracts for High-Level Operations

| High-Level Lowering Transformation | Invariants That Must Be Preserved |
|---|---|
| Structured control flow -> CFG | Branch conditions, lexical break/continue targets, loop structure, and value delivery |
| Patterns -> discrimination & destructuring | Arm priority order, successful bindings, failure/fallback paths, and evaluation order of guards/side effects |
| Closures -> code pointer & environment | Capture origins, acquisition order, affine/linear resource state, and environment cleanup |
| Resource operations -> explicit moves, copies, and drops | Established ownership responsibilities and cleanup on every normal, error, and effect exit path |
| Error handling -> result discrimination & propagation | Original error payload/row identity and exact ordering of nested error handlers |
| Effect handling -> selected control ABI | Operation identity, handler scope, return/resume multiplicity, and unwind/abort cleanup |
| Intrinsics -> target machine operations | Explicit `.as(T)` output type plus declared memory, control, and numeric semantics |

These entries specify **semantic preservation contracts**, not a mandated pass count or single global pass ordering. Whenever one pass depends on invariants established by an earlier pass, those prerequisites must be declared explicitly; fused passes must uphold every individual invariant simultaneously.

### Co-Transforming Runtime Substitutions and Control-Flow Joins

Whenever a lowering pass renames runtime bindings, outlines code into helper functions, or closes over an environment, it must transform every affected `TypeRef` substitution and `EnvironmentPlan` in lockstep:

1. **Local renaming / slot compaction**: Update every substitution entry `H_i ↦ R_old` and every `EnvironmentPlan[R_old]` path to point to the relocated slot while retaining original field projections and address-taking operations.
2. **Closure / outlining**: Promote any captured runtime binder referenced in an outlined block's `TypeRef` into an explicit environment parameter on the outlined function.
3. **Control-flow joins and SSA phi nodes**: Never merge two values carrying distinct runtime dependency identities merely because their value bodies have identical bit widths; either preserve the enclosing branch-environment correspondence explicitly, or reject the incompatible join according to the type interface.

Backends that require SSA construct SSA form *after* the IIR boundary, mapping old local bindings to new SSA values inside the dependency metadata. Non-SSA backends may consume IIR's high-level structured nodes directly, provided every backend validates all target operations and representations before emission.

### Delivery Gate and Acceptance Testing

Before publishing any final artifact, the delivery pipeline verifies four mandatory release conditions:

1. The selected target supports every actual runtime dependency and intrinsic used by the reachable call graph;
2. All required verification and safety-tier obligations have passed;
3. Every exported or projected entry point fulfills its typed interface;
4. Produced artifacts are complete, recoverable, and properly fingerprinted (see [Host Backends and Artifact Delivery](../pipeline-projection/backends-and-artifacts.md)).

#### Acceptance Coverage Matrix

| Test Category | Required Cases | Expected Verdict |
|---|---|---|
| **Structured control & closures** | `while` loops, labeled `break`, capturing closures, scope cleanup | Preserves order, capture bindings, and drop semantics |
| **Dependent types & environments** | `Sensor<cal>` forwarding, field-projected drop plans | Co-transforms substitutions accurately across SSA / outlining |
| **Separated control ABIs** | `!InputErr` results, `#[read_number]` direct effects, composed effect+error | Distinct result vs. control ABIs; never merges continuations with error tags |
| **Target projection** | Valid device entry points using package-scoped target metadata | Validates target intrinsics and produces launchable artifacts |
| **Mandatory rejections** | Pending `comptime` type, dangling runtime env, unresolved `?T`, unsupported target intrinsic | Rejected cleanly at IIR validator or target projection gate |

Acceptance assertions must verify preservation of the semantic lowering contracts themselves rather than comparing fragile snippets of emitted assembly.
