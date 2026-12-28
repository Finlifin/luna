# Host Backends and Artifact Delivery

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/pipeline-projection/backends-and-artifacts.md)

## Overview

A pipeline callback bridges the Flurry compiler front end and a target-specific backend by delivering compiler-managed IR for compilation. In this architecture, compile-time Flurry code acts purely as lightweight glue connecting declarations, metadata, and compiler tasks, while the actual target compiler executes natively as a host program.

Although a pipeline callback's Flurry return type is `void`, the compilation task itself carries dedicated channels for delivering compiled object code, entry-point bindings, recorded dependencies, and structured diagnostics. Keeping the callback's value return separate from the task's artifact channel prevents backends from having to serialize entire binary artifacts through compile-time value memory.

---

## Syntax

```text
attribute         -> ^expr
function          -> pure? comptime? inline? (unsafe | spec | verified | atomic)? fn id(parameter*) (-> result)? clauses? (block | (= expr))?
error_elimination -> expr! { error_arm* }
```

Pipeline callbacks, projection attributes, and backend error handling all reuse Flurry's existing syntax for attributes, functions, and `! { ... }` error elimination. Within callback signatures, `meta.compilation.IIR.Func` names the compiler-managed IR handle type passed to the pipeline.

---

## Formal Specification

### Callbacks, Host Execution, and the `meta.runtime.invoke` Bridge

A function annotated with `^attrs.compilation.pipeline` serves as a compilation pipeline callback:

1. **Task-scoped invocation:** The compiler invokes the callback with an IR handle representing the projected declaration's concrete instance and its target dependencies. The callback reads required inputs, invokes the target backend, and publishes results through the active compilation task.
2. **Runtime Flurry backends executing on the host:** Target backends may be implemented in ordinary runtime Flurry and executed natively in the compiler's host environment. Here, *runtime* describes how the backend program itself executes; the artifacts that backend emits may target GPUs, DSPs, embedded cores, or any other architecture.
3. **Strict semantics of `meta.runtime.invoke`:** Bridging compile-time glue to a host backend via `meta.runtime.invoke` obeys two strict non-goals:
   - It does **not** schedule the projected *device program* to execute on the host.
   - It does **not** implicitly convert arbitrary runtime functions into `comptime` functions.
   - Every bridged call must still satisfy the bridge interface's input, lifetime, and task contracts.

#### Execution Domains Across the Compilation Boundary

Keeping the three execution domains clearly separated eliminates ambiguity about what runs when and where:

| Domain | Execution Environment | Access to Compiler IIR | Primary Outputs |
|---|---|---|---|
| **Pipeline callback (`^attrs.compilation.pipeline`)** | Compile-time evaluator (`pure comptime fn`) | Holds opaque `meta.compilation.IIR.Func` handle; passes scoped accessor via `IIR.access(ir)`. | Bridges inputs to host backend, emits diagnostics, returns `void`. |
| **Host backend (`cuda_compile.compile_kernel`)** | Native runtime Flurry code on the compiler's host machine | Reads compiler-managed IIR directly through the task-scoped accessor without deep cloning. | Target machine code / PTX / object files, entry-point bindings, structured diagnostics. |
| **Projected target artifact** | Target hardware (GPU, DSP, embedded core, or host ISA) at program runtime | None (compilation is finished; IR handles no longer exist). | Runtime computation results delivered through the target library's launch/wait API. |

### Compiler-Managed IR Handles

An IR handle (`meta.compilation.IIR.Func`) references compiler-managed intermediate representation directly in place:

- **Zero redundant round-trip copying:** Passing an IR handle avoids serializing the entire IIR graph into compile-time Flurry values only to deserialize it back into host backend data structures.
- **Scoped lifetime and access permissions:** Access to an IR handle (via `meta.compilation.IIR.access(ir)`) is valid **only** within the lifetime and authorization scope of the owning compilation task.
- **No post-invalidation access or raw persistence:** A backend must never dereference or retain an IR handle after its task completes or is canceled. Any information that must survive across compilation tasks, cache entries, or compiler processes must be serialized into a supported persistent artifact format; raw in-process handles are never stable cross-session identities.

#### IR Handle Lifecycle and Forbidden Operations

| Lifecycle Phase | Permitted Operations | Strictly Forbidden Operations |
|---|---|---|
| **Task prepared** | Task manager mints a task-scoped `IIR.Func` handle bound to the concrete target closure. | Sharing the handle across unrelated compilation tasks. |
| **Callback / host backend running** | Reading IIR nodes, types, source spans, and dependency metadata via `meta.compilation.IIR.access(ir)`. | Mutating the already-published public type interface; storing raw handle pointers into global static state. |
| **Task validated / failed / canceled** | Publishing serializable artifacts and diagnostics; releasing temporary files. | Any further handle dereference; writing raw handle integers into disk caches for future compiler runs. |

### Task Artifacts vs. Callback Return Value

- **`void` return vs. task delivery:** Returning `void` from a pipeline callback indicates only that the Flurry function call itself produces no ordinary return value. Target machine code, entry-point associations, dependency records, and compiler diagnostics are delivered through the active compilation task.
- **Strict interface conformance:** Every entry successfully published by a task must honor the [public type interface](declarations-and-interfaces.md) already exposed to callers. A backend cannot retroactively alter parameter encodings or calling interfaces that host code has already type-checked against.
- **Atomic visibility of published artifacts:** Downstream consumers (host linkers, launch wrappers, subsequent tasks) may observe **only** artifacts from tasks that reached a validated, published state.
  - A failed compilation task must never be treated as complete merely because it left behind a partial temporary file on disk.
  - A cache hit must restore both the actual compiled code payloads and their entry-point associations before downstream consumers proceed.

#### Required Components of a Published Artifact Bundle

Before a compilation task may transition from `Validated` to `Published`, its deliverable bundle must contain four verifiable components:

| Bundle Component | Responsibility | Verification Before Publication |
|---|---|---|
| **Target code payload** | Compiled object code, PTX/SPIR-V/ISA binary, or target-native artifact bytes. | Non-empty integrity checksum and atomic rename into published artifact storage. |
| **Entry-point association table** | Exact mapping from each projected Flurry declaration ID to its target symbol name, section, or module entry descriptor. | Every expected entry exists and uniquely maps to a valid target symbol. |
| **Interface conformance attestation** | Proof/check record confirming that emitted parameter encodings and calling conventions match the already-published public type interface. | Verified against `projection_interface(declaration)` with zero post-hoc mutation. |
| **Recorded dependency manifest** | Exact set of IIR fingerprints, projection attributes, package metadata keys, and toolchain versions read during compilation. | Complete and serializable without ephemeral process handles or raw pointers. |

When an incremental build hits the cache, all four components are re-validated before exposing the artifact:

1. Verify that every recorded dependency fingerprint in the manifest matches current workspace inputs and package metadata.
2. Verify that the target code payload file exists on disk and passes its recorded integrity digest.
3. Rehydrate the entry-point association table and interface conformance attestation into the current compilation session without reusing any raw handles or process IDs from the previous build.
4. On any mismatch, missing file, or digest failure, discard the stale cache entry and re-enter `Prepared` cleanly.

### Errors, Diagnostics, and Dependency Recording

1. **Diagnostic channel:** Backend failures are reported through the compiler's diagnostic channel (`meta.compilation.emit_diagnostic`), preserving source provenance back to the projected declaration, attribute, or failing operation, and preventing failed outputs from reaching linking or launch preparation.
2. **Complete dependency capture:** Every input actually read by the backend—including the IIR instance, projection attributes, package metadata features, and output-affecting toolchain versions/flags—becomes part of the task's recorded dependency set. Executing the backend as a host program never excuses omitting those inputs from incremental tracking.
3. **Side-effect isolation:** The pipeline protocol does not promise transactional rollback of arbitrary external OS side effects performed by a host backend. Task implementations are responsible for isolating temporary files/directories and atomically publishing only complete, verified results.

---

## Common Examples

### Comptime Glue Calling a Host Backend

The following example shows the callback shape of `cuda.pipelines.global`, where `cuda_compile` is the package implementing the host-side CUDA backend and `compile_kernel` is its entry point:

```flurry
use cuda_compile;

^attrs.compilation.pipeline
pub pure comptime fn global(ir: meta.compilation.IIR.Func) -> void {
    meta.runtime.invoke(
        cuda_compile.compile_kernel,
        meta.compilation.IIR.access(ir),
    )! {
        .diagnostic(diag) => meta.compilation.emit_diagnostic(diag),
    }
}
```

Key design details in this callback:

- `.diagnostic(diag)` handles diagnostic errors returned across the `meta.runtime.invoke` bridge and forwards them into the compiler's diagnostic stream via `meta.compilation.emit_diagnostic(diag)`.
- Passing `meta.compilation.IIR.access(ir)` grants the host backend scoped read access to compiler-managed IIR without recursively cloning every IR node in compile-time Flurry code.
- The `pure` modifier follows the [Comptime Purity and Normal Form](../comptime/purity-and-normal-form.md) contract; it does **not** exempt the backend from recording actual compilation dependencies or faithfully restoring cached artifacts.

### Reading Target Architecture from Package Metadata

```flurry
use cuda;

comptime {
    const features = build.package_metadata("cuda").features;
    const arch: ?cuda.config.TargetArch = features.get(.target_arch, cuda.config.TargetArch);
}
```

- `arch` keeps the explicit optionality (`?cuda.config.TargetArch`) returned by `features.get(...)`.
- Whether a `null` architecture selects a package-defined default or triggers a compile error is determined by the CUDA package's own contract; the compiler never silently substitutes `build.target.arch`.
- Whatever configuration value the backend actually consumes must be recorded in the task's dependency set so that changing `target_arch` invalidates and rebuilds affected kernels.

### Combining Configuration Validation and Host Backend Invocation

In practice, a pipeline callback often validates required package configuration before bridging into the host compiler, emitting clean diagnostics if configuration is missing:

```flurry
use cuda;
use cuda_compile;

^attrs.compilation.pipeline
pub pure comptime fn global_checked(ir: meta.compilation.IIR.Func) -> void {
    const features = build.package_metadata("cuda").features;
    const arch = features.get(.target_arch, cuda.config.TargetArch) match {
        resolved? => resolved,
        null => meta.compilation.err("cuda.pipelines.global requires cuda .target_arch feature"),
    };

    meta.runtime.invoke(
        cuda_compile.compile_kernel_for_arch,
        meta.compilation.IIR.access(ir),
        arch,
    )! {
        .diagnostic(diag) => meta.compilation.emit_diagnostic(diag),
    }
}
```

Notice how both failure modes—missing package configuration and target backend compilation errors—flow through Flurry's standard compile-time diagnostic channel without exposing unvalidated artifacts.

### End-to-End Pipeline Flow: Declaration to Launchable Entry

```text
Projected Declaration
    ├─ Signature, attributes, required comptime inputs ──→ Type-Checkable Public Interface (Host)
    └─ Target instance & dependencies ──→ IIR Handle ──→ Pipeline Callback (Comptime Glue)
                                                                ↓
                                                       Host Backend Program
                                                                ↓
                                                Code Artifacts, Entry Bindings, Diagnostics
                                                                ↓
                                                  Library Load / Launch Interface
```

Notice the two distinct dependency paths:

- The upper path delivers the **public type interface** early so host launch calls can be type-checked immediately.
- The lower path delivers the **compiled target artifacts** needed before linking and runtime execution can succeed.
- Returning `void` from the callback never collapses these two requirements into a single unchecked "completed" flag.

### Incremental Build and Recovery Scenarios

| Build Scenario | Required Compiler and Task Handling |
|---|---|
| **Cold (first) build** | Execute target validation and codegen, verify interface conformance, and publish the complete artifact bundle. |
| **Warm build with matching inputs and intact cache** | Verify dependencies and artifact integrity, restore code payloads and entry-point associations, and proceed without rerunning the backend. |
| **Cache metadata exists, but code artifact file is missing or corrupted** | Detect mismatch/absence during verification; fetch a verified copy or re-execute the compilation task cleanly. |
| **Consumed device target configuration changes (e.g., `target_arch`)** | Invalidate affected task entries, revalidate target dependencies under the new config, and generate updated artifacts. |
| **Backend fails after writing temporary files** | Report diagnostics, mark the task failed, quarantine/discard temporary files, and never publish them as valid outputs. |

---

## Key Differences from Rust, Zig, C, and C++

- **External toolchains vs. integrated projection:** Standard Rust, Zig, C, and C++ do not define a built-in pipeline callback protocol connecting ordinary function declarations to alternate backends; heterogeneous artifacts are typically produced through external build scripts, separate device compiler invocations, and manual linking steps. CUDA C++ instead embeds kernel declarations and launch extensions directly in the compiler front end. See the [CUDA Programming Model](https://docs.nvidia.com/cuda/cuda-programming-guide/01-introduction/programming-model.html).
- **LLVM and MLIR pass pipelines:** LLVM and MLIR provide low-level compiler pass managers and IR manipulation frameworks for implementing backend optimizations and code generators. They operate as backend compiler infrastructure, whereas Flurry's pipeline projection specifies how source declarations enter such backends and how surrounding code receives a stable, pre-codegen type interface. See the [LLVM Language Reference](https://llvm.org/docs/LangRef.html) and [MLIR Pass Management](https://mlir.llvm.org/docs/PassManagement/).

---

## Runtime Implementation Design Guidance

1. **Host backend execution boundary:** During compilation, the host backend receives a scoped IR access capability, runs target validation and code generation, and hands structured diagnostics and persistent artifacts back to the task manager. All IR handle reads must finish strictly before the task terminates so no dangling references outlive the task.
2. **Separating compilation, loading, and execution failures:** Once the target program runs, the runtime library loads the delivered artifact, resolves the entry, encodes arguments, and launches execution. Compilation failure, artifact loading failure, and runtime device execution failure occur at distinct lifecycle stages and must be surfaced through their respective error interfaces; a successful compilation never guarantees error-free device execution.

```flurry
enum DeviceLoadErr {
    MissingArtifact,
    IncompatibleDriver,
    EntryNotFound,
}

enum DeviceExecErr {
    InvalidLaunchGeometry,
    DeviceFault,
}

-- Compile-time failures were already diagnosed via `meta.compilation.emit_diagnostic`.
-- Runtime loading and execution report distinct typed errors through `!E T`:
unsafe fn load_and_run(
    loader: *DeviceLoader,
    left: *f32,
    right: *f32,
    output: *f32,
) -> ![DeviceLoadErr, DeviceExecErr] void {
    let handle = loader.load_entry(add_kernel)!;
    handle.launch_single(left, right, output)!;
}
```

3. **Shared module caching and context management:** When multiple host callers invoke kernels from the same compiled artifact, policies for sharing loaded device modules, managing device contexts, and synchronizing streams belong strictly to the runtime library's contract—not to Flurry's pipeline callback protocol.

---

## Compiler Implementation Guidance

### Task State Machine

The following internal state machine (implementation pseudocode, not a public artifact registry API) captures the required publication lifecycle:

```text
Prepared ──→ Running ──→ Validated ──→ Published
                └────────────────────→ Failed

Cached ──→ VerifyDependenciesAndArtifacts ──→ Published
                         └─ miss / corrupt ──→ Prepared
```

Required lifecycle steps:

1. **Prepare:** Assemble the entry identity, concrete target instance, published type interface, and queried configuration to form the task identity.
2. **Mint scoped handle:** Allocate a lifetime-bounded IR handle whose bridge accessor permits reads strictly inside the authorized task window.
3. **Execute callback:** Invoke the pipeline callback, record every actually consumed input dependency, and collect produced artifacts and diagnostics.
4. **Validate delivery:** Verify artifact completeness, absence of fatal diagnostics, and strict conformance between delivered entries and the already-published type interface.
5. **Publish atomically:** On success, publish artifacts and entry associations and wake waiting downstream tasks; on failure, publish the failure status and diagnostics without exposing partial outputs.
6. **Teardown:** Release temporary workspaces and invalidate the IR handle so subsequent accesses fail deterministically.

If multiple backend tasks execute concurrently, each concurrent publication must uphold the exact same atomicity and completeness guarantees.

### Caching, Single-Flight Sharing, and Cycle Detection

- **Cache identity:** A task's cache key must distinguish at minimum the normalized concrete IIR instance, projection protocol and backend version, actually queried package/build configuration, and target constraints. Dependency logs and cryptographic fingerprints allow fine-grained keys without hashing unrelated project settings into every task.
- **Persistent vs. ephemeral separation:** Store only durable, serializable artifact descriptions in the cache. On cache lookup, verify that recorded dependencies still match and that every referenced artifact file exists and passes integrity checks; fall back to `Prepared` on any miss, corruption, or version incompatibility. Never persist or attempt to restore raw process handles, memory addresses, or ephemeral task IDs.
- **Single-flight deduplication:** When multiple consumers depend on the same task identity, share the single in-flight execution and broadcast its eventual published result or failure diagnostics—never launch duplicate concurrent tasks racing to overwrite the same output path.
  - *Example:* If modules `host_a` and `host_b` both reference `^cuda.global unsafe fn add_kernel(...)` under identical target metadata, the task coordinator spawns **one** compilation task for `add_kernel`, parks both consumers on its completion channel, and delivers the single atomically published artifact (or shared diagnostic set) to both once finished.
- **Cycle reporting:** If interface computation, instance preparation, and backend code generation form a dependency cycle, report the full cycle path as a compile error; never break a cycle by substituting an empty or dummy artifact.

#### Cache Key Schema and Invalidation Matrix

A concrete persistent cache key for a projected CUDA kernel task takes the logical form:

```text
TaskCacheKey = hash(
    normalized_iir_closure_digest,
    projection_attribute_value_digest,
    pipeline_callback_identity,
    sorted_consumed_package_metadata_entries,  -- e.g. [("cuda", .target_arch, sm_80)]
    backend_and_toolchain_version_digest,
    target_abi_and_feature_constraints,
)
```

| Input / Environment Change | Part of Cache Key? | Expected Incremental Outcome |
|---|---|---|
| **Normalized concrete IIR of entry or reachable helper** | Yes | Invalidates task; reruns validation and codegen. |
| **Projection attribute value or pipeline callback identity** | Yes | Invalidates task; recomputes interface and backend output. |
| **Actually read `build.package_metadata(...)` feature (e.g., `target_arch`)** | Yes | Invalidates task; revalidates target closure under new feature. |
| **Host backend / target toolchain version or output-affecting flags** | Yes | Invalidates task; regenerates code with updated backend. |
| **Unrelated comment, whitespace, or unreferenced host module edit** | No | Cache hit; verifies intact artifacts and restores directly. |
| **Process PID, memory address of `IIR.Func` handle, or temp directory path** | Never | Excluded from cache identity; artifacts remain reproducible across sessions. |

### Cost Accounting and Mandatory Failure Coverage

- **Realistic cost profiling:** IR handles eliminate full-graph serialization across the comptime/host boundary, but they do not make IR traversal or target code generation constant time. Compilers should track bridge invocations, IR read volume, target validation time, codegen time, and cache recovery latency separately to isolate bottlenecks.
- **Required failure-mode test coverage:** Implementations must test and handle five failure scenarios without ever publishing an incomplete entry:

| Failure Scenario | Required Task State | Cleanup & Recovery Action | Downstream Consumer Behavior |
|---|---|---|---|
| **Abnormal backend exit or panic** | `Failed` | Emit internal/backend diagnostic, discard temp workspace, invalidate handle. | Blocked from linking or launch; receives shared failure status. |
| **Diagnostic failure after writing partial temp files** | `Failed` | Quarantine or delete partial files; never promote temp files to published store. | Never observes partial files as valid artifacts. |
| **Cache index hit with missing/corrupted artifact file** | Transition `Cached -> Prepared` | Detect integrity mismatch, drop stale cache record, rerun compilation cleanly. | Transparently receives newly validated artifact (or diagnostic on failure). |
| **Consumed target package configuration changes** | Cache miss -> `Prepared` | Re-evaluate closure and backend under updated metadata fingerprint. | Links updated device code matching the new target architecture. |
| **External task cancellation** | Canceled / `Failed` | Abort in-flight work, invalidate IR handle immediately, clean temp directory. | Never observes half-written entry or dangling handle reference. |

#### Acceptance Invariants for Host Backends and Artifact Delivery

1. **Strict handle scoping:** `meta.compilation.IIR.Func` handles are valid solely inside the owning task's active window and are never persisted or dereferenced post-teardown.
2. **Immutable interface contract:** Backend codegen verifies and honors the already-published public type interface; it never rewrites host-checked parameter tuples or entry types.
3. **Atomic artifact publication:** Consumers observe only completely validated bundles (code payload, entry table, conformance attestation, and dependency manifest) and never partial temporary files.
4. **Deterministic cache soundness:** Every input that can alter target output—IR, projection attributes, consumed `build.package_metadata` features, and backend/toolchain identity—participates in cache validation, while ephemeral process state is excluded.
5. **Clear lifecycle error separation:** Compile-time diagnostics, runtime artifact loading errors, and runtime device execution errors remain distinct failure channels with full provenance.
