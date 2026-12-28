# Pipeline Projection

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/pipeline-projection/index.md)

## Overview

A single Flurry codebase can author computations that target completely different execution domains and compilation backends. For example, a GPU compute kernel—complete with its parameters, typed pointer operations, and helper calls—can be written directly in Flurry source code while being handed off to a CUDA compilation pipeline to produce device code, and launched from the host program through a strongly typed CUDA library interface.

**Pipeline projection** is the language mechanism that binds a Flurry declaration to an external or target-specific compilation pipeline through typed attributes. Understanding pipeline projection requires keeping two concerns strictly separated:

1. **The public interface visible to callers:** What type, entry descriptor, and invocation protocol the projected declaration exposes to the surrounding program during type checking.
2. **The target execution domain:** Where the declaration's body and its transitive dependencies are actually validated, lowered, and executed.

By decoupling early interface checking from target code generation, Flurry allows host code, device kernels, and custom compilation backends to compose cleanly without introducing special-purpose target keywords into the core language grammar.

---

## Syntax

```text
attributed_definition       -> ^expr definition
intrinsic_application       -> expr'intrinsic(argument*)
typed_intrinsic_application -> intrinsic_application.as(expr)
```

Every syntactic element in pipeline projection reuses existing core surface grammar from the [Global Grammar](../grammar/syntax):

- **Projection attributes (`^expr definition`)** reuse Flurry's general [Attribute System](../comptime/attribute.md). A pipeline identifier or projection descriptor is an ordinary expression resolved through standard lexical and module rules—not a hard-coded compiler keyword.
- **Intrinsic operations (`expr'intrinsic(argument*)`)** reuse the take-view postfix operator (`'`), where `intrinsic` is the view name applied to a target operation tag, followed by an ordinary call argument list.
- **Explicit intrinsic output typing (`intrinsic_application.as(expr)`)** reuses the `.as(...)` type-cast surface syntax immediately after an intrinsic call to specify the operation's expected output type.

No separate inline-assembly string literal syntax or kernel-launch syntax (such as `<<<...>>>`) is added to Flurry's grammar.

---

## Formal Specification

### Core Responsibility Boundaries

Pipeline projection partitions compiler, library, and backend responsibilities across five distinct entities:

| Entity | What Callers and Surrounding Code May Rely On | Responsibility for Downstream Processing |
|---|---|---|
| **Projected declaration** | The type and usage interface provided by the selected projection protocol. | The target pipeline delivers compiled code, symbols, and runtime artifacts conforming strictly to that interface. |
| **Ordinary helper function** | Its own parameter types, return type, purity, and contracts. | Each target pipeline that depends on the helper validates whether its concrete body and transitive dependencies are legal on that target. |
| **Intrinsic application** | The explicit result type specified by an immediately attached `.as(T)`; defaults to `void` when omitted. | The target pipeline interprets the operation tag, validates operand counts/representations, enforces target capabilities, and lowers the instruction. |
| **Host pipeline** | The default pipeline environment described by `build` (e.g., `build.target`). | Compiles ordinary host code and validates host-target operations and ABI requirements. |
| **Other pipeline configuration** | Typed configuration values retrieved explicitly from package metadata (`build.package_metadata(...)`). | The corresponding library validates its own configuration values and drives its target backend accordingly. |

### Decoupling Type Checking from Code Generation

A projection protocol computes and publishes the declaration's public type interface from its signature, attributes, and required compile-time inputs. Surrounding host code can type-check kernel references, launch configurations, and argument lists **without waiting for full target code generation to complete**.

This decoupling imposes a strict soundness obligation in the opposite direction: **backend delivery must honor the already-finalized interface**. A target backend may reject an invalid body or unsupported target feature during code generation, but it may never silently change parameter layouts, calling conventions, or interface types that host code has already type-checked against.

### Declaration Shape vs. Host Callable ABI

Writing a projected declaration with `fn` surface syntax describes its input parameters and body structure; it **does not** automatically promise a host-callable function ABI:

- A CUDA kernel declared with `^cuda.global unsafe fn ...` cannot be called directly as an ordinary host function, even inside an `unsafe` block.
- Obtaining a reference to a projected entry does not automatically grant host function-pointer callability.
- Target invocation rules, parameter marshaling, asynchronous execution, and synchronization guarantees are defined entirely by the library interface (such as `cuda.launch_kernel`).
- If a particular projection protocol *does* expose a host-callable wrapper interface, that capability is explicitly constructed by the protocol rather than inferred from the `fn` keyword.

### Open Intrinsics and Layered Checking Boundaries

Intrinsics expose an **open operand interface** whose operational meaning is defined by the target pipeline rather than the core front end. Because the front end does not assume fixed operand counts, target register constraints, or memory/synchronization side effects for arbitrary pipeline tags:

1. **Mandatory `unsafe` boundary:** Invoking any `'intrinsic(...)` operation requires an `unsafe` context.
2. **Front-end expression validity:** Ordinary argument expressions still undergo standard front-end checking—identifiers must resolve, required compile-time expressions must evaluate, and runtime expressions retain their exact evaluation order and resource semantics.
3. **Target-side validation:** Operation tag lookup, operand arity/representation checks, immediate-operand bounds, and hardware capability requirements belong to the target pipeline.
4. **Surrounding type checking:** The surrounding program relies strictly on the explicit `.as(T)` result type (or `void` if omitted) without inspecting backend internals.

### Interaction with Sibling Language Subsystems

Pipeline projection composes cleanly with Flurry's core subsystems instead of carving out a separate target-specific language dialect:

| Sibling Subsystem | How It Interacts with Pipeline Projection |
|---|---|
| **Attributes & Comptime** ([Attribute System](../comptime/attribute.md)) | Projection markers (`^cuda.global`, `^attrs.compilation.pipeline`) are ordinary typed attribute expressions evaluated at compile time. |
| **Error Handling** ([Error Handling](../algebraic-effect-and-delimited-continuation/error-handling.md)) | Host launch failures and backend bridge errors (`meta.runtime.invoke`) propagate through Flurry's native `!E T` error types and `!` / `! { ... }` elimination. |
| **Safety Tiers** ([Safety Tiers](../program-verification/safety.md)) | Raw intrinsic invocations and unchecked device pointer operations require `unsafe`; library wrappers may encapsulate `unsafe` behind checked contracts. |
| **Resource Management** ([Moves and Initialization](../resource-management/moves-and-initialization.md)) | Argument moves, `Once` linearity, and `Drop` cleanups at host launch sites obey standard Flurry rules; host-to-device lifetime obligations belong to the launch library's contract. |
| **Build & Package Metadata** ([Builtin Packages](../code-organization/builtin-packages.md)) | `build` always describes the host pipeline; target-specific pipeline settings live under `build.package_metadata(...)`. |

### End-to-End Lifecycle Walkthrough

From writing a projected declaration to executing it on a device, work proceeds across four clearly bounded stages:

1. **Front-end interface synthesis:** The compiler evaluates the projection attribute, checks the declaration's signature, and asks the projection protocol for the declaration's public type interface.
2. **Host-side type checking:** Callers pass the projected entry into a typed library launch API (such as `cuda.launch_kernel`), verifying parameter tuples, configuration fields, and error types without blocking on target codegen.
3. **Target validation and backend delivery:** The target pipeline computes the concrete dependency closure (including ordinary helpers and intrinsics), validates target compliance, generates machine code, and atomically publishes verified artifacts.
4. **Runtime execution:** The host binary consumes the published artifacts via the runtime library—resolving the device entry, encoding arguments, enqueuing execution, and waiting for completion according to the library's synchronization contract.

### Chapter Roadmap

Read the remaining chapters in this section in the following order:

| Document | Core Questions Addressed |
|---|---|
| [Projected Declarations and Type Interfaces](declarations-and-interfaces.md) | How kernels and projected entries are declared, configured, typed, passed, and launched, and how host vs. target metadata stays isolated. |
| [Intrinsics and Output Types](intrinsics.md) | How open-input target operations connect back to deterministic output types via `.as(T)` and `void` defaults while preserving side effects. |
| [Target Validation and Assembly Wrappers](target-validation-and-assembly.md) | What rules govern helper dependency closures, target-specific assembly wrappers, `inline fn` vs. `quote fn`, and optimization boundaries. |
| [Host Backends and Artifact Delivery](backends-and-artifacts.md) | How compiler-managed IIR handles cross into host backends via `meta.runtime.invoke`, and how artifacts, caches, and diagnostics are delivered. |

---

## Common Examples

### Declaring and Launching a Projected CUDA Kernel

The following example uses the projection attribute provided by a CUDA library. The three pointer parameters must satisfy the CUDA library's device-memory validity contract, and the kernel body performs a single `f32` addition on the device:

```flurry
use cuda;
use cuda.prelude.*;

^cuda.global
unsafe fn add_kernel(left: *f32, right: *f32, output: *f32) {
    output.* = left.* + right.*;
}
```

On the host side, the caller submits `add_kernel` through the library's launch interface. The field names `gridDim` and `blockDim` follow the CUDA library's API and specify the grid and thread-block dimensions respectively:

```flurry
unsafe fn submit_add(left: *f32, right: *f32, output: *f32) -> !CudaErr void {
    cuda.launch_kernel {
        kernel: add_kernel,
        gridDim: (1u32, 1u32, 1u32),
        blockDim: (1u32, 1u32, 1u32),
        args: (left, right, output),
    }!;
}
```

Key semantic points illustrated by this example:

- Launching a `(1, 1, 1)` grid with a `(1, 1, 1)` thread block executes exactly one thread, so only one write to `output.*` occurs.
- The caller remains responsible for obeying the CUDA library's device-storage validity, alignment, and completion protocols. Returning from `submit_add` means submission succeeded—this specification does **not** interpret launch return as synchronous completion of device writes.
- Launch failures propagate through Flurry's standard error-qualified return type `!CudaErr void` and the `!` propagation operator (see [Error Handling](../algebraic-effect-and-delimited-continuation/error-handling.md)).

### Boundary Counter-Examples (Compile-Time Rejections)

Two common mistakes violate the interface and safety boundaries of pipeline projection and are rejected statically:

```flurry
-- Rejected 1: Direct host invocation of a device-projected kernel.
-- `unsafe` does NOT convert a device kernel entry into a host-callable function.
unsafe fn bad_direct_call(left: *f32, right: *f32, output: *f32) {
    add_kernel(left, right, output);
}

-- Rejected 2: Mismatched launch arguments relative to `add_kernel`'s parameter interface.
-- `add_kernel` expects `Tuple<*f32, *f32, *f32>`, not two pointers.
unsafe fn bad_launch_args(left: *f32, right: *f32) -> !CudaErr void {
    cuda.launch_kernel {
        kernel: add_kernel,
        gridDim: (1u32, 1u32, 1u32),
        blockDim: (1u32, 1u32, 1u32),
        args: (left, right),
    }!;
}
```

Both errors are caught during front-end type checking against `add_kernel`'s published projection interface—without needing to emit device PTX or SASS first.

---

## Key Differences from Rust, Zig, C, and C++

- **CUDA C++:** CUDA C++ extends C++ with dedicated language qualifiers (`__global__`, `__device__`) and custom launch syntax (`kernel<<<grid, block>>>(...)`). Flurry instead connects projected declarations to target pipelines through ordinary typed attributes (`^cuda.global`) and expresses kernel launches through standard library call protocols (extended application with typed configuration structs). See the [CUDA Programming Model](https://docs.nvidia.com/cuda/cuda-programming-guide/01-introduction/programming-model.html).
- **Rust, Zig, standard C, and standard C++:** None of these languages include a built-in language-level pipeline projection protocol equivalent to Flurry's attribute-driven interface/backend split; heterogeneous compilation in those ecosystems is typically assembled by pairing external device compilers, code generators, and host runtime libraries.
- **Instruction-level wrappers:** For low-level target instructions and inline assembly, Rust `asm!`, Zig `asm`, and GNU extended `asm` offer directly comparable operand and constraint mechanisms; see the comparison in [Target Validation and Assembly Wrappers](target-validation-and-assembly.md#key-differences-from-rust-zig-c-and-c).

---

## Runtime Implementation Design Guidance

At runtime, a compiled program consumes finished compilation artifacts and library APIs; it **never** re-evaluates projection attributes or runs compile-time pipeline callbacks.

A heterogeneous device operation typically spans four distinct runtime stages:

1. **Entry resolution:** Locating the compiled device symbol or module entry corresponding to the projected declaration in the active execution context.
2. **Argument encoding:** Marshaling the already-evaluated host argument values according to the parameter layout and alignment promised by the entry's interface.
3. **Work submission:** Enqueueing the kernel or accelerator task onto the target stream, queue, or command buffer and reporting submission-time errors.
4. **Completion notification and cleanup:** Tracking execution completion and releasing resources whose lifetime is bounded by device execution, strictly according to the library's synchronization contract.

Runtime libraries must keep **host code addresses**, **device entry handles**, and **submitted work handles/states** as distinct typed abstractions. Even if all three happen to fit in a single machine word on a given platform, treating any one of them as interchangeable with another violates domain and calling-convention boundaries.

---

## Compiler Implementation Guidance

### End-to-End Dataflow Architecture

```text
Declaration + Attributes ──→ Projection Protocol ──→ Type-Checkable Public Interface
                                      │
                                      └──→ Body & Actual Dependencies ──→ IIR Handle
                                                                              │
Explicitly Read Package Configuration ────────────────────────────────────────┤
                                                                              ↓
                                                                       Target Backend
                                                                              ↓
                                                       Validation, Code & Symbols, Artifact Delivery
```

This diagram defines **data ownership and dependency boundaries**, not a mandatory linear execution schedule:

- Interface queries, body elaboration, transitive dependency discovery, and backend execution can be scheduled concurrently through the compiler's incremental dependency graph.
- Every cached or reusable result must record its **actual inputs** (declaration signature, projection attribute value, transitive IR instances, explicitly queried package metadata, and backend/toolchain identity) so that incremental invalidation stays sound.

### Mandatory Cross-Boundary Invariants

Compiler implementations must enforce three invariants at every handoff between front end, projection protocol, and target backend:

1. **Interface immutability:** The public type interface already delivered to callers is never mutated or reinterpreted by downstream code generation.
2. **Target soundness:** No projected target program may contain unsupported operations, unchecked indirect calls, or forged host addresses masquerading as target entries.
3. **Artifact completeness and recoverability:** Every compilation task reported as successful produces a complete, self-consistent, and cache-recoverable set of code artifacts, entry associations, and diagnostics; partial outputs from failed tasks are never published.
