# Target Validation and Assembly Wrappers

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/pipeline-projection/target-validation-and-assembly.md)

## Overview

Handing a projected entry point to a target pipeline does not validate the entry function in isolation—it requires validating the **entire concrete body of code** that the entry actually depends on. When a projected kernel calls an ordinary helper function, the helper does not need to be duplicated or re-annotated with a projection attribute, yet every operation inside that helper must be valid on the target pipeline.

Low-level inline assembly follows the exact same intrinsic architecture. Wrapper functions expose clean, well-typed signatures and explicit safety contracts to callers, while the target backend validates and lowers the underlying target operations.

---

## Syntax

```text
intrinsic_application       -> expr'intrinsic(argument*)
typed_intrinsic_application -> intrinsic_application.as(expr)
inline_if                   -> inline if expr block (else block)?
```

Function definitions, `unsafe` qualifiers, `comptime` parameters, and attributes reuse Flurry's [Global Grammar](../grammar/syntax). Note that `inline if` takes a block and an optional `else block` (for multi-branch compile-time selection, use `inline when { ... }`). No dedicated inline-assembly string production exists in the language.

---

## Formal Specification

### Actual Dependency Closure

When a target pipeline validates a projected entry, it computes and checks the entry's **actual dependency closure**—every concrete function instance, type representation, and intrinsic reachable from the entry:

1. **Transitive validation of ordinary helpers:** Whether a helper is legal on a target depends on its concrete instantiated body, the data representations it manipulates, and the operations it invokes—not merely on checking the top-level entry signature.
2. **No mutation of ordinary interfaces:** Pulling an ordinary helper into a target pipeline's dependency closure neither alters the helper's public interface for other callers nor requires duplicating the entry's projection attribute onto every helper.
3. **Respecting nested projected interfaces:** If an entry references *another* explicitly projected declaration, that second declaration still obeys its own projection interface; it cannot be treated as an ordinary callable helper just because it is mentioned inside a projected body.
4. **Compile-time vs. runtime dead branches:**
   - Code eliminated at compile time (for example, the untaken branch of an `inline if`) is **excluded** from the final target execution dependency closure, although any earlier-stage syntactic or compile-time checks required for that branch still obey their normal rules.
   - Both branches of a **runtime** conditional (`if cond { ... } else { ... }`) belong to the target execution dependency closure and must have valid target implementations. A compiler may never ignore an unsupported operation in one runtime branch on the assumption that a test suite never takes that branch.
5. **Indirect calls and target restrictions:** Recursion, function pointers, dynamic dispatch (`dyn`), and runtime library services are all subject to target capabilities. Whenever a call target cannot be enumerated statically, the target backend must provide an explicit target calling protocol supporting that indirect call; otherwise, target validation rejects it. A backend must **never** reinterpret a host function address as a valid device entry.

#### Dependency Category Validation Matrix

| Reachable Dependency Kind | How Target Validation Handles It |
|---|---|
| **Direct call to ordinary concrete helper** | Added to the worklist; concrete instantiated body, types, and intrinsics are validated on the target. |
| **Generic helper instantiated at distinct types** | Each distinct concrete instantiation (e.g., `helper<f32>` vs. `helper<f64>`) is validated independently under its full substitution key. |
| **Mutually recursive ordinary helpers** | Validated for target representation and target recursion/stack support; rejected if the target prohibits recursion or lacks stack frames. |
| **Function pointer or `dyn Trait` indirect call** | Requires an explicit target indirect-call protocol; rejected if the target cannot enumerate or dispatch the call safely. |
| **Host runtime service (allocator, OS I/O, thread spawn)** | Rejected on device targets that do not provide that service, with a full provenance chain from entry to failing call. |
| **Untaken `inline if` / `inline when` branch** | Excluded from the final target dependency closure after compile-time pruning. |
| **Untaken runtime `if` branch** | **Included** in the target dependency closure and must be fully valid on the target. |

### Configuration Queries and Data Representations

- **Host vs. device target configuration:** `build` always describes the **host pipeline**. Host assembly wrappers therefore inspect `build.target.arch` and `build.target.features`, whereas device libraries read their target settings explicitly through `build.package_metadata(...)` (see [Projected Declarations and Type Interfaces](declarations-and-interfaces.md)).
- **Compile-time target checks are not runtime CPU detection:** Checking `build.target.features.get(.avx2)` at compile time verifies the compilation target configuration—it does **not** emit runtime CPUID probing. A binary compiled for an AVX2 target still requires deployment on hardware supporting AVX2.
- **Equal static types do not guarantee target ABI compatibility:** Even when two pipelines share the same static Flurry type name, the target backend must independently validate concrete element representations, alignment, calling conventions, and cross-boundary data marshaling rules.

#### Target Representation and ABI Validation Checklist

When validating a concrete instance inside a secondary pipeline (such as a GPU or embedded accelerator), the backend checks five representation dimensions beyond front-end type equality:

| Dimension | What the Target Backend Must Verify |
|---|---|
| **Scalar & vector support** | Whether types such as `f64`, `i128`, or 256-bit SIMD vectors have legal representations or software emulation on the target. |
| **Alignment & padding** | Whether aggregate alignment and field offsets match the cross-boundary parameter layout promised by the public projection interface. |
| **Pointer width & address spaces** | Whether pointer bit widths and device/shared/constant address-space rules match the target execution model. |
| **Calling convention & stack limits** | Whether helper call frames, parameter registers, and recursion depth fit the target's calling convention. |
| **Target-forbidden operations** | Whether any reachable helper attempts host-only syscalls, OS thread primitives, or unsupported trap/unwinding paths. |

### Optimization Boundaries

| Operation State | Permitted Optimizer Assumptions | Prohibited Optimizer Assumptions |
|---|---|---|
| **Unrecognized / pre-validation intrinsic** | Only the explicit output type (`.as(T)` or `void`) for enclosing type checking. | Never assume purity, no-trap, non-aliasing of pointer operands, dead-code eliminability, or reorderability. |
| **Target-recognized intrinsic with explicit behavioral contract** | Transformations strictly justified by the operation's documented control, memory, synchronization, and numerical contract. | Any transformation violating the recorded contract (e.g., moving a memory access across a barrier or discarding a store because its return type is `void`). |

Additional wrapper rules:

- **`unsafe` is not an optimizer purity proof:** Marking a function or block `unsafe` authorizes calling operations whose preconditions are discharged by the caller; it never grants the optimizer permission to assume extra purity or freedom from side effects.
- **`inline fn` vs. `quote fn`:**
  - `inline fn` expresses an optimization/inlining intent (and participates in direct-passing protocols where specified), without guaranteeing that a generic optimization pass must expand every call site.
  - `quote fn` deterministically expands its body at the call site according to Flurry's quoting rules while evaluating ordinary arguments once (see [Inline and Quote Functions](../functions/inline-and-quote.md)).
  - **Neither `inline fn` nor `quote fn` bypasses target validation.** Every resulting intrinsic and dependency is still checked by the target backend.

#### Detailed Comparison: `inline fn` vs. `quote fn` for Assembly Wrappers

| Dimension | `inline fn` Wrapper | `quote fn` Wrapper |
|---|---|---|
| **Expansion guarantee** | Hint / direct-passing eligibility; optimizer may still keep an out-of-line call. | Guaranteed deterministic expansion into the call site per quoting rules. |
| **Ordinary argument evaluation** | Evaluated once per standard call convention. | Evaluated once before spliced body executes (no macro double-evaluation). |
| **Target validation** | Full target validation on the concrete wrapper instance. | Full target validation on the expanded code at the call site. |
| **Diagnostic spans** | Points inside wrapper body with caller stack trace. | Preserves both wrapper definition span and call-site expansion span. |
| **Bypassing target restrictions** | **Never** bypasses validation. | **Never** bypasses validation. |

---

## Common Examples

### Host Architecture Guard with Explicit Scalar Output

The following wrapper uses instruction tags from `std.asm.x86`:

```flurry
use std.asm.x86.*;

unsafe fn fused_multiply_add(a: f32, b: f32, c: f32) -> f32 {
    inline if build.target.arch != .x86_64 {
        meta.compilation.err("fused_multiply_add requires an x86_64 target");
    }

    X86Instructions.fma'intrinsic(a, b, c).as(f32)
}
```

Notice the layered responsibility:

- The `inline if` guard fails fast with a clear diagnostic on non-`x86_64` host targets.
- Whether the selected `x86_64` subtarget actually enables the required `fma` instruction set feature is still verified by the target backend; checking `arch == .x86_64` alone does not claim every `x86_64` processor implements FMA.

### Complete Vector Load, Add, and Store Data Path

Here, `Vector` is an explicit `comptime` type parameter supplied by the caller using a vector representation supported by the target library (avoiding inventing a synthetic standard-library vector name). The target backend rejects any `Vector` whose concrete representation does not match the AVX2 `ps` instructions:

```flurry
use std.asm.x86.*;

unsafe fn add_arrays_avx2(
    comptime Vector: Type,
    xs: *Array<f32, 8>,
    ys: *Array<f32, 8>,
    zs: *Array<f32, 8>,
) {
    inline if build.target.arch != .x86_64 or not (build.target.features.get(.avx2) matches true?) {
        meta.compilation.err("add_arrays_avx2 requires x86_64 with AVX2");
    }

    let left = X86Instructions._mm256_loadu_ps'intrinsic(xs).as(Vector);
    let right = X86Instructions._mm256_loadu_ps'intrinsic(ys).as(Vector);
    let sum = X86Instructions._mm256_add_ps'intrinsic(left, right).as(Vector);
    X86Instructions._mm256_storeu_ps'intrinsic(zs, sum);
}
```

Key contract details:

- All three value-producing intrinsics (`loadu`, `loadu`, `add`) explicitly attach `.as(Vector)`; `_mm256_storeu_ps` produces no value and omits `.as(...)`.
- The caller must guarantee that `xs` and `ys` each point to eight readable `f32` elements, `zs` points to eight writable `f32` elements, and all pointer validity requirements of the operations hold.
- Both loads precede the store, and the backend cannot eliminate `_mm256_storeu_ps` merely because its static type is `void`.
- Passing `u32` as `Vector` still passes front-end parameter substitution, but **fails target operation validation** because `u32` is not a valid 256-bit floating-point vector representation for `_mm256_loadu_ps`.

### Ordinary Helper Entering a Projected Kernel's Dependency Closure

```flurry
use cuda;

fn add_values(left: f32, right: f32) -> f32 {
    left + right
}

^cuda.global
unsafe fn add_kernel(left: *f32, right: *f32, output: *f32) {
    output.* = add_values(left.*, right.*);
}
```

- Target validation inspects the concrete instance of `add_values` required by `add_kernel`.
- The CUDA backend may emit a device call or inline `add_values`, but program acceptance never depends on an optimizer happening to inline the call away.
- If `add_values` were changed to invoke a host-only runtime service unsupported on CUDA, target validation would reject the kernel and report both the offending service and the full dependency chain `add_kernel -> add_values -> <unsupported service>`.

#### Generic Helper Instantiated Separately Per Target Entry

Because closure validation keys on concrete instantiations rather than source declaration names, a generic helper may succeed for one projected entry while failing target validation for another:

```flurry
use cuda;

pure fn identity(x: T) -> T
where
    T: Type,
{
    x
}

^cuda.global
unsafe fn copy_f32_kernel(src: *f32, dst: *f32) {
    -- Concrete instance `identity<f32>`: valid on an f32-capable target
    dst.* = identity(src.*);
}

^cuda.global
unsafe fn copy_f64_kernel(src: *f64, dst: *f64) {
    -- Concrete instance `identity<f64>`: validated independently;
    -- rejected if the configured device target lacks f64 support,
    -- without invalidating `copy_f32_kernel`.
    dst.* = identity(src.*);
}
```

Each projected entry builds its own concrete dependency closure (`identity<f32>` vs. `identity<f64>`), and host calls to `identity<f64>` remain unaffected on an `f64`-capable host CPU.

### Deterministic Wrapper Expansion via `quote fn`

```flurry
quote fn fused_multiply_add_expanded(a: f32, b: f32, c: f32) -> f32 {
    unsafe {
        X86Instructions.fma'intrinsic(a, b, c).as(f32)
    }
}
```

- `quote fn` deterministically splices the intrinsic expression into the call site while still evaluating ordinary argument expressions (`a`, `b`, `c`) exactly once according to call semantics.
- The `unsafe { ... }` block inside the wrapper encapsulates the intrinsic call while the target backend still performs full instruction and feature validation at the expanded site.
- Declaring the same wrapper as `inline fn` instead conveys only an inlining hint and cannot be relied upon to force syntactic expansion.

### Compile-Time Pruning vs. Runtime Branch Closure

Compile-time branching (`inline if` / `inline when`) removes the untaken branch **before** constructing the target execution closure, whereas a runtime `if` retains **both** branches in the closure:

```flurry
use std.asm.x86.*;

-- Valid: on non-x86_64 or non-FMA targets, the `X86Instructions.fma` branch is pruned at comptime
-- and never enters the target backend's dependency closure.
unsafe fn portable_fma(a: f32, b: f32, c: f32) -> f32 {
    inline if build.target.arch == .x86_64 and (build.target.features.get(.fma) matches true?) {
        X86Instructions.fma'intrinsic(a, b, c).as(f32)
    } else {
        a * b + c
    }
}
```

By contrast, guarding an unsupported instruction behind a **runtime** boolean flag is **rejected** on targets lacking that instruction, even if callers always pass `use_hw = false`:

```flurry
use std.asm.x86.*;

-- Rejected on targets without FMA (e.g., aarch64 or x86_64 without +fma):
-- Both branches of a runtime `if` belong to the target execution closure.
unsafe fn invalid_runtime_guard(use_hw: bool, a: f32, b: f32, c: f32) -> f32 {
    if use_hw {
        X86Instructions.fma'intrinsic(a, b, c).as(f32)
    } else {
        a * b + c
    }
}
```

### Safe Wrapper Pattern Around Target Intrinsics

Library authors commonly wrap raw `unsafe` intrinsics in a checked interface that verifies static target features at compile time and validates memory bounds at runtime:

```flurry
use std.asm.x86.*;

pub fn safe_fma_scalar(a: f32, b: f32, c: f32) -> f32 {
    inline if build.target.arch == .x86_64 and (build.target.features.get(.fma) matches true?) {
        unsafe {
            X86Instructions.fma'intrinsic(a, b, c).as(f32)
        }
    } else {
        a * b + c
    }
}
```

Because scalar `f32` values carry no pointer aliasing or uninitialized-memory preconditions, encapsulating `X86Instructions.fma` behind an `inline if` target check yields a completely safe, zero-overhead public function while keeping the target backend in full control of instruction validation.

### Quick-Reference Rejection Matrix

| Scenario | Required Compiler / Runtime Outcome |
|---|---|
| Intrinsic tag is unsupported by the active target pipeline | Rejected during target validation |
| Vector load omits `.as(Vector)` and passes its `void` result into vector `add` | Front-end / target rejection (cannot supply required vector value) |
| `.as(T)` requests a type representation incompatible with the instruction (e.g., `u32` for `_mm256_loadu_ps`) | Rejected during target validation |
| One arm of a runtime `if` contains an unsupported target operation | Entire target instance rejected; never accepted because another branch is valid |
| Indirect call lacks a supported calling protocol on the target | Rejected during target validation |
| Validated `unsafe` operation receives an invalid or misaligned pointer at runtime | Governed by the operation's runtime `unsafe` contract |

---

## Key Differences from Rust, Zig, C, and C++

- **Rust and Zig inline assembly:** Both Rust (`asm!`) and Zig (`asm`) embed assembly templates paired with explicit register operand descriptors and architecture constraints directly in the assembly expression. Flurry instead names target instructions via `^intrinsic_enum` tags, wraps them in ordinary functions using normal parameters and `inline if` target checks, and delegates instruction validation to the target pipeline. See [Rust Inline Assembly](https://doc.rust-lang.org/reference/inline-assembly.html) and [Zig Assembly](https://ziglang.org/documentation/master/#Assembly).
- **GNU C/C++ extended `asm`:** GNU extended `asm` informs the compiler about side effects and destroyed state via operand constraints and clobber lists. In Flurry, the target backend must obtain an explicit behavioral contract for each intrinsic before optimizing around it; the `.as(T)` output type alone never serves as a clobber specification. See [GNU Extended Asm](https://gcc.gnu.org/onlinedocs/gcc/Extended-Asm.html).

---

## Runtime Implementation Design Guidance

1. **Preserve register and memory data dependencies:** Lowered loads, arithmetic instructions, and stores must faithfully preserve data-flow edges. Register allocation may reuse registers holding dead values, but must never overwrite a register whose input value is still required by an instruction.
2. **Respect cross-domain calling protocols:** Ordinary host calls, device-internal calls, and host-to-device launches follow distinct calling protocols. Reinterpreting the bit pattern of a host address never turns it into a valid device entry point.
3. **Preserve synchronization scopes and participant sets:** For barriers, warp/wavefront collectives, or memory fences, lowering and scheduling must retain the operation's exact scope and convergence/participant requirements. Behavioral contracts supplied to optimizers must be rich enough to decide whether moving, duplicating, or deleting an operation is sound—recording only a bare mnemonic string is insufficient.

---

## Compiler Implementation Guidance

### Dependency Closure Worklist Algorithm

The following internal algorithm (not a public `meta` API) collects and validates the concrete dependency closure of a projected entry:

```text
pending = [projected_entry_instance]
visited = {}
while pending is not empty:
    item = pop(pending)
    if item in visited:
        continue
    add item to visited
    check_target_representation_and_calling_contract(item)
    for dependency in required_dependencies(item):
        if dependency is an ordinary concrete instance:
            push dependency to pending
        else:
            check_target_protocol(dependency)
    check_intrinsics(item)
```

Critical implementation details:

- **Instance identity:** Entries in `visited` must be keyed by full concrete instance identity—including type/comptime substitutions and target-relevant inputs—never merely by source declaration name.
- **Complexity and termination:** Once the concrete dependency graph is finite, traversal takes `O(V + E)` graph visits (with instantiation and per-node target validation accounted for separately). Generative recursion that creates unboundedly many distinct instances requires dedicated recursion-depth or resource-budget diagnostics; `visited` alone does not guarantee termination.

### Evidence-Backed Optimization and Provenance Diagnostics

- Maintain conservative behavioral summaries on every unrecognized intrinsic. Once target recognition succeeds, either lower the node into a target IR operation with explicit semantics or attach a verified optimization contract to the node.
- Every optimization pass must verify the exact property it relies upon:
  - *"Does not write memory"* does **not** imply *"has no control or synchronization effect."*
  - *"Returns `void`"* does **not** imply *"dead code."*
- When rejecting an unsupported transitive dependency, preserve and report the full provenance chain—projected entry, intermediate call edges, and failing operation span. A shared helper body may be diagnosed once, while every affected projected entry remains traceable to that root error. Never disguise a target validation failure as an opaque *"optimizer failed to inline"* message.

#### Instance Keys and Diagnostic Provenance Chain Format

Each entry in the closure worklist carries a structured instance key so distinct instantiations never collide:

```text
InstanceKey = (
    declaration_id,
    comptime_and_type_substitutions,
    active_target_pipeline_id,
    consumed_target_feature_set,
)
```

For example, if a generic helper `scale<T>(x: T)` is called at `T = f32` and `T = UnsupportedType` inside a CUDA kernel, the two keys remain distinct: `scale<f32>` validates cleanly while `scale<UnsupportedType>` produces a traceable chain:

```text
error[target-validation]: operation `host_alloc` is not supported by pipeline `cuda.pipelines.global`
  --> src/kernels.fl:42:12   (failing call `host_alloc`)
  note: required by helper instance `prepare_scratch<f32>` at src/helpers.fl:18:5
  note: required by projected entry `add_kernel` (`^cuda.global`) at src/kernels.fl:10:1
```

Reporting the full call chain lets developers immediately distinguish a bug in a shared helper from an unsupported dependency introduced by a specific projected kernel.

#### Acceptance Invariants for Target Validation

1. **Transitive completeness:** Every concrete helper, type representation, and intrinsic reachable through runtime control flow from a projected entry is validated against the target pipeline.
2. **Compile-time pruning fidelity:** Untaken `inline if` / `inline when` branches never pollute the target execution closure, while all runtime `if` / `match` branches remain strictly validated.
3. **Zero opaque-intrinsic optimism:** Generic optimization passes never eliminate, hoist, duplicate, or reorder any unrecognized intrinsic prior to target contract attachment.
4. **Honest diagnostics:** Target validation failures always report the true failing operation and call chain—never masking rejection as an inlining or optimizer failure.
