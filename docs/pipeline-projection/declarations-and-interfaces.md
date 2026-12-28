# Projected Declarations and Type Interfaces

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/pipeline-projection/declarations-and-interfaces.md)

## Overview

The syntactic shape of a declaration and the interface through which callers use it do not have to be identical. A GPU kernel naturally requires a typed parameter list and an imperative body, making `fn` the right surface form for authoring it. Yet host code that uses that kernel does not call it through the host C/Flurry calling convention—it needs a typed device entry descriptor paired with a launch configuration.

**Projection attributes** bridge these two sides cleanly:

1. Callers first obtain a deterministic, type-checkable public interface computed by the projection protocol.
2. The target backend later validates the body and its dependencies, delivering executable code and symbols that strictly fulfill that interface.

---

## Syntax

```text
attributed_definition -> ^expr definition
attribute             -> ^expr
extended_application  -> expr { (property | expr)* }
property              -> id: expr
```

Function parameters, `where` clauses, return qualifiers, and bodies reuse Flurry's standard [Calls and Returns](../functions/calls-and-returns.md) syntax.

A projection attribute such as `^cuda.global` resolves through ordinary lexical and module name lookup. The attribute evaluates at compile time to a typed configuration value whose projection protocol is then inspected by the compiler.

---

## Formal Specification

### Declaration Interface and Body Separation

When a declaration carries a projection attribute, the selected projection protocol derives the declaration's **public type interface** from three inputs:

1. The declaration's elaborated signature;
2. The evaluated projection attribute(s);
3. Any compile-time inputs explicitly required by the protocol.

Crucial interface invariants:

- **No codegen-before-typecheck cycle:** Interface computation may retain normal compile-time query dependencies (such as resolving type parameters or reading package metadata), but it **never** requires full target code generation to complete before surrounding code can type-check.
- **No post-hoc interface mutation:** The target backend must deliver an entry point, parameter encoding, and result protocol that match the published interface exactly. A compiler must never allow a declaration to pass host type checking under one interface and later replace it with a different interface based on code generation results.
- **Body parameters are target inputs, not a host ABI:** The parameter list written in the projected `fn` body specifies the inputs to the target computation. It does not automatically create a host-callable function ABI.
  - For a CUDA kernel, calling the kernel directly as an ordinary function cannot substitute for the library's launch interface.
  - Taking a reference or handle to a projected entry does not automatically confer host function-pointer callability.
- **Protocol-defined callable wrappers:** Ordinary wrapper functions, module loading, kernel launch, and completion waiting are defined by the target library. A specific projection protocol *may* choose to expose a host-callable function interface, but that capability must be explicitly supplied by the protocol—never inferred merely because the source declaration used the `fn` keyword.

#### Protocol-Exposed Callable Wrappers vs. Opaque Entry Handles

Different target pipelines can expose deliberately different public interfaces for `fn`-shaped declarations:

| Interface Style | Example Protocol | Host Callability | Intended Usage Pattern |
|---|---|---|---|
| **Opaque device entry descriptor** | `^cuda.global` (GPU kernel) | Not host-callable (direct `k(...)` is a compile error, even in `unsafe`). | Passed to a typed library launch API (`cuda.launch_kernel { kernel: k, args: ... }`) that binds grid/block geometry and parameter types. |
| **Typed callable wrapper** | Custom RPC / accelerator stub protocol | Host-callable **only** because the protocol explicitly generates and publishes a host function signature. | Invoked through ordinary function call syntax with marshaling, error propagation (`!E T`), and synchronization baked into the published signature. |
| **Ordinary unprojected helper** | Plain `fn add_values(...)` | Ordinary host function; also usable inside projected bodies if target-compatible. | Called directly on host or pulled into a projected kernel's transitive dependency closure without re-annotation. |

#### Step-by-Step Interface Resolution Walkthrough

When the front end encounters a projected declaration such as `^cuda.global unsafe fn add_kernel(left: *f32, right: *f32, output: *f32)`:

1. **Attribute elaboration:** `cuda.global` resolves via ordinary module lookup and evaluates at compile time to an attribute `Object` carrying the projection protocol callback.
2. **Signature checking:** The parameter list `(left: *f32, right: *f32, output: *f32)`, return type (`void`), and any `where` clauses are checked without touching device code generation.
3. **Public interface synthesis:** The projection protocol inspects the checked signature and attributes, publishing `add_kernel`'s public interface (matching `cuda.Kernel<Tuple<*f32, *f32, *f32>, Any, any>`).
4. **Host caller type checking:** Host functions referencing `add_kernel` inside `cuda.launch_kernel { ... }` immediately check argument count, tuple types, and error handling against that published interface.
5. **Asynchronous/independent target generation:** In parallel or on demand for linking, the target backend validates `add_kernel`'s body and transitive helpers, emits PTX/SASS or object code, and verifies strict conformance with step 3's published interface.

### Type Relationship Between Kernel and Launch Arguments

A target library can tie a kernel's parameter signature directly to the launch configuration's argument bundle using type pattern constraints in `where` clauses.

For example, constraining a type parameter `F` with `requires F matches cuda.Kernel<A, Any, any>` while giving the configuration's `args` field the type `A` establishes a compile-time link between the target entry and the collected launch arguments:

- **Preservation of concrete identity:** `F` retains its actual concrete entry type. The presence of `Any` or `any` in uninspected type/value argument positions of `cuda.Kernel<...>` does **not** turn `F` into an arbitrarily callable object, nor does it weaken the constraint binding `A` to `args`.
- **Library-owned parameter semantics:** The meaning of the remaining parameter slots of `cuda.Kernel` belongs strictly to the CUDA library's interface contract.
- **Standard parameter elaboration:** Extended variadic argument collection reuses Flurry's existing [Parameter Elaboration](../functions/parameter-elaboration.md) protocol. Argument ownership, evaluation count (exactly once per ordinary argument), and left-to-right evaluation order follow standard call rules; a projection or launch protocol may never re-evaluate ordinary arguments in order to check kernel compatibility.

### Host Configuration vs. Target Library Configuration

Flurry draws a hard boundary between the **host pipeline configuration** and **external/device pipeline configurations**:

| Query Mechanism | What It Describes | Visibility and Scoping Rules |
|---|---|---|
| `build` (`build.target`, `build.target.arch`, `build.target.features`, etc.) | Always describes the **host pipeline**—the target pipeline compiling the host program itself. Note that "host pipeline" does *not* mean "the machine running the compiler" (which may differ during cross-compilation). | Governed by the package's build instance; never silently overwritten because a declaration carries a device projection attribute. |
| `build.package_metadata("<pkg>").features` | Explicitly queried configuration for a specific target library or package (such as `"cuda"`). | Retrieved by package name and typed feature key; governed by the build instance rules in [Builtin Packages](../code-organization/builtin-packages.md). |

Important consequences of this separation:

1. **No implicit `build.target` mutation:** Projecting a declaration to CUDA (or any other secondary pipeline) **never** implicitly switches `build.target` inside that declaration or its callees to describe the GPU device. Code that needs CUDA configuration must explicitly query `build.package_metadata("cuda")` and read its library-defined typed features.
2. **Lexical build-instance scoping:** Package metadata lookups obey [Builtin Packages](../code-organization/builtin-packages.md) build-instance rules. Calling or inlining an ordinary helper function never causes that helper to silently read a caller's dynamic global configuration.
3. **Immutable compile-time results:** Any numeric or layout value already computed by a compile-time expression retains its original semantics. A target backend cannot silently reinterpret a previously completed host layout query as a device layout result; instead, compatibility between device-side representations and the published interface must be verified by target compliance checks.
4. **Device-specific layout and capability queries:** Whenever code requires device-specific alignment, register width, or target architecture capabilities, it must query the corresponding target library interface rather than treating default host `build` queries as device queries.

#### Configuration Isolation Matrix

| Scenario | Value Seen by `build.target` | Value Seen by `build.package_metadata("cuda")` | Governing Rule |
|---|---|---|---|
| **Ordinary host function** | Host compilation target (e.g., `x86_64-linux-gnu`) | CUDA package metadata (if `"cuda"` is a declared dependency) | Default build instance rules |
| **Host cross-compiling to ARM64 from x86_64** | `aarch64` (the host program's target, **not** the compiler's CPU) | CUDA package metadata configured for this build | `build` tracks the host target pipeline, never the compiler's own host CPU |
| **Inside a `^cuda.global` kernel body** | Still the host pipeline's `build.target` | Explicit CUDA device target features (`target_arch`, etc.) | Projection attributes never silently mutate `build.target` |
| **Ordinary helper called from both host and CUDA kernel** | Helper's own build instance (`build.target`) | Helper's own explicit package metadata queries | Calling or inlining never injects caller's dynamic global config |
| **Feature omitted in project config** | N/A | `null` (of type `?T`) | Owning library chooses default or emits error; compiler never guesses from local machine |

#### Extended Variadic Argument Evaluation Order

When a launch API uses extended application (`cuda.launch_kernel { kernel: ..., args: (e1, e2, e3) }`) with Flurry's variadic collection protocol:

1. **Single evaluation per argument:** Every ordinary argument expression (`e1`, `e2`, `e3`) is evaluated **exactly once** in strict left-to-right source order before constructing the launch configuration.
2. **No double evaluation for type checking:** Checking `args` against `A` happens purely at the static type level using `requires F matches cuda.Kernel<A, Any, any>`; the protocol never re-evaluates runtime expressions to inspect argument shapes.
3. **Affine resource preservation:** If any field in the launch configuration transfers an affine (`Once`) handle (such as a device buffer lease or stream token), move checking and `Drop` elaboration apply to the collected configuration just like any ordinary struct value.

### Failure Boundaries

| Failure Condition | Required Outcome |
|---|---|
| The evaluated projection attribute value does not conform to the selected protocol | Compile-time error at the attribute site |
| Host code invokes a projected kernel as an ordinary function when the protocol provides no host-callable interface | Compile-time error at the call site |
| Launch arguments fail to match the kernel's parameter interface (`A`) | Type-checking error tying launch `args` to the kernel signature |
| Required target configuration is missing or unsupported | Compile-time diagnostic reported by the owning library or target backend |
| Backend compilation cannot deliver artifacts matching the already-published public interface | Compilation task fails; no partial or mismatched entry is published |

#### Optional Configuration Absence (`null`) vs. Concrete Defaults

Querying an optional package feature returns `?T`. Receiving `null` is semantically distinct from receiving a concrete target configuration value. Whether a missing feature is permitted—and what default value applies when it is omitted—is decided **exclusively by the owning library's interface**. The compiler must never silently substitute properties of the machine currently running the compiler to fill in a `null` target configuration.

---

## Common Examples

### Using an Ordinary Helper Inside a Projected Body

An ordinary pure or runtime helper function does not need to be annotated with `^cuda.global` or a separate device attribute to be called from a projected kernel:

```flurry
use cuda;
use cuda.prelude.*;

fn add_values(left: f32, right: f32) -> f32 {
    left + right
}

^cuda.global
unsafe fn add_kernel(left: *f32, right: *f32, output: *f32) {
    output.* = add_values(left.*, right.*);
}
```

How this behaves across both pipelines:

- When compiling `add_kernel`, `add_values` enters the kernel's actual dependency closure and is validated by the CUDA pipeline for target compatibility.
- If host code also calls `add_values(1.0, 2.0)`, that host usage continues to use `add_values`'s ordinary host function interface completely unaffected by its inclusion in `add_kernel`.

### Expressing Kernel-to-Argument Coupling in a Configuration Struct

The following pedagogical `LaunchConfig` struct uses standard `snake_case` field names to illustrate the type-level relationship between a kernel entry and its launch arguments (it is an explanatory model and does not replace the CUDA library's own launch API):

```flurry
struct LaunchConfig
where
    F,
    A,
    requires F matches cuda.Kernel<A, Any, any>,
{
    kernel: *F,
    grid_dim: Tuple<u32, u32, u32>,
    block_dim: Tuple<u32, u32, u32>,
    args: A,
    shared_mem_bytes: u32 = 0,
}

fn take_arguments(config: LaunchConfig<F, A>) -> A
where
    F,
    A,
    requires F matches cuda.Kernel<A, Any, any>,
{
    config.args
}
```

Notice how `kernel` and `args` share the exact same type parameter `A` constrained by `requires F matches cuda.Kernel<A, Any, any>`:

- Any collection or construction protocol building a `LaunchConfig` must produce an `args` value matching the exact parameter tuple `A` declared by `F`.
- It is statically impossible to pass an arbitrary tuple of mismatched arity or types and hope the device runtime happens to decode the raw bytes correctly.

### Explicitly Reading CUDA Package Configuration

```flurry
use cuda;

comptime {
    const features = build.package_metadata("cuda").features;
    const arch: ?cuda.config.TargetArch = features.get(.target_arch, cuda.config.TargetArch);
}
```

Here, `arch` preserves the optionality (`?cuda.config.TargetArch`) returned by `features.get(...)`:

- Reading CUDA's metadata leaves `build.target` (the host pipeline target) completely untouched.
- If `arch` is `null`, the consumer or CUDA library explicitly decides whether to select a library-documented default architecture or emit a compile-time diagnostic via `meta.compilation.err(...)`.

For example, a library helper that requires an explicit CUDA architecture setting handles `null` explicitly rather than silently falling back to host properties:

```flurry
use cuda;

pure comptime fn require_cuda_arch() -> cuda.config.TargetArch {
    const features = build.package_metadata("cuda").features;
    features.get(.target_arch, cuda.config.TargetArch) match {
        resolved? => resolved,
        null => meta.compilation.err("cuda package requires explicit .target_arch feature"),
    }
}
```

### Rejected Example: Direct Host Call Cannot Replace Kernel Launch

Continuing from the first example above, the following code is intentionally invalid and must be rejected at compile time:

```flurry
unsafe fn invalid_host_call(left: *f32, right: *f32, output: *f32) {
    -- Compile error: `add_kernel` is a CUDA-projected entry without a host-callable interface
    add_kernel(left, right, output);
}
```

Even though `invalid_host_call` is marked `unsafe`, `unsafe` never converts a device-projected entry into a host-callable function. To submit the kernel properly, use the library launch interface shown in [Pipeline Projection — Common Examples](index.md#common-examples).

### Rejected Example: Launch Argument Mismatch

```flurry
unsafe fn invalid_launch_args(left: *f32, right: *f32) -> !CudaErr void {
    -- Compile error: `add_kernel` expects `Tuple<*f32, *f32, *f32>`,
    -- so passing a 2-tuple `(left, right)` violates `requires F matches cuda.Kernel<A, Any, any>`.
    cuda.launch_kernel {
        kernel: add_kernel,
        gridDim: (1u32, 1u32, 1u32),
        blockDim: (1u32, 1u32, 1u32),
        args: (left, right),
    }!;
}
```

Because the launch protocol ties `kernel` and `args` through `requires F matches cuda.Kernel<A, Any, any>`, passing an `args` tuple with the wrong arity or element types fails type checking immediately at the launch site—without waiting for device code generation.

### Multi-Kernel Orchestration Sharing an Ordinary Helper

A single ordinary helper can be shared across multiple projected kernels with different parameter signatures and also invoked directly on the host—all without duplicating definitions or attaching projection attributes to the helper:

```flurry
use cuda;
use cuda.prelude.*;

pure fn clamp_unit(x: f32) -> f32 {
    if x < 0.0 {
        0.0
    } else if x > 1.0 {
        1.0
    } else {
        x
    }
}

^cuda.global
unsafe fn bias_and_clamp_kernel(input: *f32, bias: f32, output: *f32) {
    output.* = clamp_unit(input.* + bias);
}

^cuda.global
unsafe fn scale_and_clamp_kernel(input: *f32, factor: f32, offset: f32, output: *f32) {
    output.* = clamp_unit(input.* * factor + offset);
}

unsafe fn submit_pipeline(src: *f32, mid: *f32, dst: *f32) -> !CudaErr void {
    -- Stage 1 checks `args: Tuple<*f32, f32, *f32>` against `bias_and_clamp_kernel`
    cuda.launch_kernel {
        kernel: bias_and_clamp_kernel,
        gridDim: (1u32, 1u32, 1u32),
        blockDim: (1u32, 1u32, 1u32),
        args: (src, 0.25f32, mid),
    }!;

    -- Stage 2 checks `args: Tuple<*f32, f32, f32, *f32>` against `scale_and_clamp_kernel`
    cuda.launch_kernel {
        kernel: scale_and_clamp_kernel,
        gridDim: (1u32, 1u32, 1u32),
        blockDim: (1u32, 1u32, 1u32),
        args: (mid, 0.5f32, 0.1f32, dst),
    }!;
}
```

Each `launch_kernel` call checks its own distinct tuple `A` independently against its kernel's published interface, while `clamp_unit` remains a regular host-callable `pure fn` whose device copy is validated inside the CUDA closure.

---

## Key Differences from Rust, Zig, C, and C++

| Reference Mechanism | Comparison with Flurry |
|---|---|
| **CUDA C++ kernels and launch syntax** | CUDA C++ expresses device entries and launch configurations via compiler-specific language extensions (`__global__`, `<<<...>>>`). Flurry separates these concerns by connecting ordinary typed attributes to projection protocols and expressing launches through typed library structs and extended application. See [Writing CUDA Kernels](https://docs.nvidia.com/cuda/cuda-programming-guide/02-basics/writing-cuda-kernels.html). |
| **C/C++ with CUDA Driver API** | The CUDA Driver API allows explicit module loading and kernel execution via `cuLaunchKernel` taking a `void**` parameter array. Flurry's configuration types additionally bind the entry's static parameter description (`A`) directly to the `args` field at compile time. See [CUDA Driver API Execution Control](https://docs.nvidia.com/cuda/cuda-driver-api/group__CUDA__EXEC.html). |
| **Rust and Zig function pointers** | Function pointers in Rust and Zig represent callable functions for their target ABI rather than a cross-pipeline device entry protocol. Heterogeneous execution in those ecosystems relies on separate device toolchains and runtime bindings. See [Rust Function Pointer Types](https://doc.rust-lang.org/reference/types/function-pointer.html) and [Zig Functions](https://ziglang.org/documentation/master/#Functions). |

---

## Runtime Implementation Design Guidance

A runtime launch library must uphold the contracts promised by its static type interface through five explicit runtime steps:

1. **Resolve the scoped entry:** Retrieve the compiled device entry belonging to the right binary module, device, and active runtime context.
2. **Encode evaluated arguments:** Marshal the already-evaluated argument values according to the entry's parameter layout, alignment, and target address-space requirements.
3. **Supply execution geometry and options:** Pass grid dimensions, thread-block dimensions, shared memory sizes, stream/queue handles, and any other explicit configuration parameters.
4. **Submit and report status:** Enqueue the work on the target device and deliver submission errors, work handles, or completion status strictly according to the library API contract.
5. **Enforce resource lifetimes across completion:** Keep any host or device resources referenced by the in-flight operation valid until the library's documented completion boundary is reached, then release those obligations cleanly.

This sequence does not mandate one uniform function signature across all CUDA or accelerator libraries. A library may expose synchronous wrappers or explicit asynchronous work objects; however, the return, synchronization, and cleanup contracts of distinct submission modes must never be conflated.

#### Asynchronous Resource Lifetime Checklist

When a launch interface submits work asynchronously, runtime library authors must enforce four resource-safety invariants:

- **Buffer liveness:** Host-pinned or device buffers passed in `args` must remain allocated and unaliased for the entire duration until the library's completion fence (e.g., stream synchronization or event wait) has succeeded.
- **No premature `Drop`:** Dropping a host wrapper handle whose `Drop` frees device memory must either synchronize first or require the caller to discharge an explicit affine completion token before destruction.
- **Error-path cleanup:** If argument marshaling or submission returns an error (`!CudaErr`), any temporary staging buffers or parameter arrays created for the failed launch must be freed before returning.
- **Context affinity:** An entry handle resolved for device context `C1` must never be silently dispatched on an incompatible device context `C2`.

---

## Compiler Implementation Guidance

### Attribute Resolution and Protocol Hookup

Projection attributes are resolved and evaluated as ordinary compile-time expressions producing a structured `Object`. A library-provided attribute such as `^cuda.global` simply constructs an `Object` carrying the callback field expected by the compiler's pipeline projection hook. The explicit equivalent of `^cuda.global` is:

```flurry
^{ __flurry_pipeline_projection: cuda.pipelines.global }
unsafe fn add_kernel_explicit(left: *f32, right: *f32, output: *f32) {
    output.* = left.* + right.*;
}
```

Compiler rules for attribute hookup:

- Read the projection callback configuration from the **evaluated attribute object**, preserving full source provenance for both the attribute expression and the attributed declaration.
- Verify that the resolved callback conforms to the compiler's pipeline projection callback protocol.
- **Never dispatch by syntactic spelling:** The compiler must never select the CUDA backend merely because the trailing identifier of an attribute path happens to be named `global`.

### Separating Interface Queries from Target Generation

The following internal pseudocode (not a public `meta` API) illustrates how interface computation and target code generation remain distinct dependency-graph queries:

```text
projection_interface(declaration):
    attributes = checked_attributes(declaration)
    protocol = select_projection(attributes)
    signature = checked_signature(declaration)
    interface = protocol.interface(signature, attributes, required_inputs)
    check_interface_is_a_valid_type_description(interface)
    return interface

generate_projection(declaration):
    interface = projection_interface(declaration)
    body = instantiated_body_with_recorded_dependencies(declaration)
    result = invoke_pipeline(body, interface, explicit_configuration)
    check_delivery_matches(interface, result)
    return result
```

Key implementation invariants:

- Every compile-time dependency actually consumed by `projection_interface` must be recorded in the incremental query graph—none may be elided.
- `generate_projection` consumes `interface` as a read-only contract and verifies `check_delivery_matches(interface, result)`; it can never mutate or overwrite the interface already observed by callers.

### Configuration Provenance and Invalidation

- Track the originating build instance for every `build` query alongside the exact set of `build.package_metadata(...)` keys read.
- Maintain separate provenance records for host pipeline configuration and target library configuration; the presence of a projection attribute on a declaration must never rewrite its host `build` lookups.
- Whenever read metadata or a computed projection interface changes, invalidate all downstream checks and compilation artifacts that actually depended on them.
- In-process memory handles, matching source file paths, or matching backend names alone are **never** sufficient cache keys to establish semantic equivalence between two compilation tasks.

### Checking Cost and Diagnostic Clarity

- The cost of computing a public interface scales with the declaration's signature and the metadata actually read. Answering *"do these launch arguments match this kernel?"* must never trigger a scan of generated target code.
- Diagnose **interface query cycles**, **configuration evaluation failures**, and **target code generation failures** as distinct error classes, always preserving full source spans for the projection attribute, the projected declaration, and the offending call site.

| Diagnostic Class | Triggering Condition | Required Source Spans |
|---|---|---|
| **Invalid projection attribute** | Evaluated `^expr` does not produce an `Object` satisfying the projection callback protocol. | Attribute expression `^expr` and attached declaration header. |
| **Interface query cycle** | Computing `projection_interface(decl)` transitively depends on its own unresolved interface. | Full cycle chain of declaration and attribute spans. |
| **Configuration failure** | Required `build.package_metadata(...)` feature is missing (`null`) or rejected by the target library. | Metadata query site and originating projected declaration. |
| **Host usage mismatch** | Direct host call to non-callable kernel, or launch `args` failing `requires F matches cuda.Kernel<A, Any, any>`. | Call / launch site, `args` expression, and projected kernel signature. |
| **Backend conformance failure** | Backend fails to validate body or cannot honor the already-published public interface. | Failing body operation, dependency path, and projected entry declaration. |
