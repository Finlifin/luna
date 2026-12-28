# Proposal 0002: Layered Trust Model and WASM Sandbox Execution for `meta.runtime.invoke`

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/proposal/0002-meta-runtime-invoke-and-layered-execution.md)

- **Status**: Draft / Architecture Proposal
- **Date**: 2026-12-11
- **Related Specification**: [Backends and Artifacts](../pipeline-projection/backends-and-artifacts.md)
- **Related Proposals**:
  - [Proposal 0001: Posterior Superoptimization and Rule Packages](0001-posterior-superoptimization-and-rule-packages.md)
  - [Proposal 0003: `pipeline-projection` Layered IR and Rule/Backend Plugin Architecture](0003-pipeline-projection-ir-and-plugin-architecture.md)

---

## 1. Background and Core Problem

`pipeline-projection` and posterior superoptimization rule packages execute computationally intensive tasks during compilation—including E-Graph equality saturation search, decision-automata minimization, custom scheduling passes, and target backend code generation. Running these algorithms purely inside the comptime VM interpreter cannot deliver the throughput required for production builds. The compiler therefore needs `meta.runtime.invoke` to bridge compile-time orchestration into a compiled, high-performance execution environment.

However, crossing the boundary between the compiler host and user-supplied compile-time plugin code is fundamentally an **FFI boundary**. Designing that boundary naively immediately creates three severe engineering hazards:

1. **ABI and memory-layout fragility**: Exposing internal compiler data structures (such as compiler-internal Rust types) directly across a dynamic library boundary, or allowing allocations made on one side to be freed on the other, causes memory corruption, crashes, and tight compiler-version lock-in.
2. **Supply-chain security exposure**: Allowing arbitrary dependency packages to execute native machine code with full host OS privileges during `check` or `build` (as occurs in host-native procedural macro systems) turns every transitive optimization or codegen plugin into an unconstrained attack surface.
3. **Non-determinism that breaks incremental caching**: Implicit access to the host filesystem, network, wall-clock time, environment variables, or raw pointer addresses makes build outputs unreproducible and invalidates incremental dependency caches.

This proposal establishes a **three-tier risk-isolation model** and a **strict four-rule cross-boundary exchange protocol** so `meta.runtime.invoke` achieves near-native execution speed while preserving ABI stability, least-privilege security, and deterministic incremental caching.

---

## 2. Three-Tier Risk Isolation and Execution Model

Compile-time extensions vary dramatically in both computational complexity and external toolchain dependencies. Flurry stratifies execution into three explicit trust tiers and defaults every extension to the lowest-privilege tier capable of expressing it:

| Tier | Representation | Execution Engine | Privileges and Isolation | Typical Use Cases |
|---|---|---|---|---|
| **Tier 0** | Pure declarative `comptime` rule data | Built-in compiler E-Graph / SMT engine | **Zero external code execution**; completely deterministic and cross-platform | `BitVec` identity rewrites, `pattern enum` classification rules, simple algebraic and branch equivalence rules |
| **Tier 1 (Default Plugin Tier)** | `meta.runtime.invoke` -> **WASM Sandbox** | Embedded WASM JIT (such as Cranelift / Wasmtime) | Linear memory isolation; **zero WASI I/O by default**; strict fuel (instruction) quotas and memory ceilings | Complex equality-saturation strategies, decision-automata compression, custom IR passes, pure-compute backend lowering |
| **Tier 2 (Explicitly Authorized Tier)** | External Trusted Host Process | Isolated OS child process + pipes / shared memory | Requires explicit project-level allowlist authorization; plugin crashes cannot corrupt or abort the main compiler process | Invoking heavy host toolchains (`nvcc`, `spirv-opt`, standalone SMT solvers such as `z3` or `bitwuzla`) |

### Tier Selection Semantics

- **Tier 0 requires no invocation boundary**: Because rules are pure declarative data structures interpreted by the compiler's own verified E-Graph and SMT machinery, they incur zero serialization overhead and execute identically on every host architecture.
- **Tier 1 is the default for compiled plugins**: Whenever a rule package or custom backend needs arbitrary algorithmic control flow (dynamic programming, custom cost extraction, graph coloring, SPIR-V/PTX text or binary emission without external binaries), it compiles to WebAssembly and runs inside the embedded JIT sandbox with deterministic fuel and memory limits.
- **Tier 2 is opt-in and fail-isolated**: External native binaries are never executed silently by a transitive dependency. The root project must explicitly authorize the Tier 2 tool in its build configuration; because execution occurs in a separate OS process over explicit channels, a crash or OOM in the external tool surfaces as a clean structured compiler diagnostic rather than taking down `luna`.

### Resource Budgets and Failure Isolation in Tier 1

Every Tier 1 WASM invocation runs under deterministic bounds configured by the compiler and build profile:

- **Fuel budget**: Bounds total instruction execution so a non-terminating saturation loop or pathological graph pass terminates cleanly with a deterministic budget-exceeded diagnostic rather than hanging the build.
- **Linear memory ceiling**: Caps sandbox heap growth so a misbehaving plugin cannot exhaust host RAM.
- **Zero ambient capabilities**: No filesystem descriptors, network sockets, environment variables, or monotonic/wall clocks are mounted by default. Any data a plugin reads must arrive explicitly inside its input snapshot.

---

## 3. Cross-Boundary Data Exchange Protocol (Four Ironclad Rules)

Tier 1 (embedded WASM sandbox) and Tier 2 (isolated child process) share the exact same cross-boundary data contract, keeping plugin source code portable across tiers and preventing ABI drift:

1. **Flat, versioned binary snapshots (Flat Buffer)**:
   - Only freezable pure value snapshots (`Splice` / `comptime` values and versioned IR snapshots) cross the boundary. Compiler-internal object pointers, arena handles, and internal struct layouts are never exposed.
   - Encoders and decoders are automatically derived via Flurry's own type reflection and `Serialize` machinery, eliminating hand-maintained dual-side FFI glue code.
2. **Strict single-sided memory ownership**:
   - The compiler writes the serialized input buffer read-only into the sandbox linear memory or IPC transport buffer.
   - Outputs are returned by copying a serialized result buffer back into compiler-owned memory (via a compiler-provided callback or return slice). All temporary allocations inside the plugin are reclaimed automatically when the invocation ends; memory is never allocated on one side and freed on the other.
3. **Compiler-generated thin trampolines with zero user FFI boilerplate**:
   - Plugin authors write ordinary, type-safe Flurry functions with standard error rows:
     ```flurry
     enum PassErr {
         BudgetExceeded,
         InvalidSnapshot,
         VerificationFailed,
     }

     pub fn transform(ir: IrSnapshot) -> !PassErr IrSnapshot {
         -- Pure, type-safe transformation over versioned IR snapshots;
         -- zero raw pointers, zero manual ABI marshaling.
         ir
     }
     ```
   - Depending on the target tier (a WASM export for Tier 1 or an IPC entrypoint for Tier 2), the compiler automatically generates a thin trampoline that handles input deserialization, function dispatch, error-row serialization, and trap/abort capture uniformly.
4. **Content-addressed incremental caching (Early Cutoff)**:
   - Inside `DepGraph`, every `meta.runtime.invoke` call is keyed by the content tuple:
     ```text
     cache_key = hash(target_fn_code_hash, input_snapshot_hash, target_spec_hash)
     ```
   - Because Tier 1 WASM plugins have zero ambient I/O by default, their outputs are pure deterministic functions of this tuple. After the first Release or Bench build populates the cache, subsequent incremental rebuilds with unchanged inputs hit the cache directly with zero plugin re-execution cost—and if an upstream edit produces an identical normalized IR snapshot, Early Cutoff stops downstream re-optimization completely.

### Protocol Boundary Summary

| Concern | Forbidden Pattern | Enforced Contract |
|---|---|---|
| **Data representation** | Passing raw compiler pointers or unversioned host structs | Versioned flat binary snapshot derived from Flurry types |
| **Memory lifecycle** | Cross-boundary `malloc`/`free` or shared mutable arenas | Strict single-sided ownership; read-only input copy, copied-back output buffer |
| **Error & trap handling** | Uncaught native panics unwinding across FFI | Trampoline serializes `!PassErr` cleanly and catches traps into structured diagnostics |
| **Cache invalidation** | Hidden host timestamps, env vars, or disk reads | Pure content-addressed key `(target_fn_code_hash, input_snapshot_hash, target_spec_hash)` |

### End-to-End Invocation Trace (Tier 1 WASM Sandbox)

A single `meta.runtime.invoke` call executes through six deterministic steps:

1. **Snapshot freezing**: The compiler freezes the target `Splice` / `comptime` value or layered IR view into a canonical versioned flat binary buffer and computes `input_snapshot_hash`.
2. **DepGraph cache probe**: The compiler checks `DepGraph` with `(target_fn_code_hash, input_snapshot_hash, target_spec_hash)`. On a cache hit, the cached output snapshot is returned immediately without instantiating the WASM module.
3. **Sandbox provisioning**: On a cache miss, the embedded WASM JIT allocates a fresh linear memory instance capped at the configured memory ceiling, loads the fuel budget, mounts zero WASI capabilities, and copies the input buffer read-only into linear memory.
4. **Trampoline dispatch**: The compiler invokes the generated WASM export trampoline, which decodes the flat input buffer into typed Flurry values and calls the user's `transform(ir)` entrypoint.
5. **Result and fault capture**:
   - On normal return `IrSnapshot`, the trampoline serializes the output and invokes the host callback to copy the bytes into compiler-owned memory.
   - On typed error `error PassErr.BudgetExceeded`, the trampoline encodes the error tag cleanly across the boundary.
   - On fuel exhaustion, out-of-bounds memory access, or trap/abort, the sandbox terminates the instance deterministically and maps the trap into a structured compiler diagnostic without affecting host memory.
6. **Reclamation and cache publication**: The sandbox linear memory and all temporary plugin allocations are discarded in one sweep, and valid results are stored under the content-addressed `DepGraph` key for Early Cutoff on future builds.

### Boundary and Failure Modes

| Failure Condition | Tier 1 (WASM Sandbox) Behavior | Tier 2 (Authorized Subprocess) Behavior |
|---|---|---|
| **Non-terminating pass / saturation loop** | Fuel counter hits 0; deterministic `BudgetExceeded` diagnostic | Subprocess wall/CPU watchdog terminates child process; structured timeout diagnostic |
| **Plugin memory blowup** | Linear memory growth hits cap; sandbox OOM trap converted to diagnostic | OS cgroup/rlimit or child OOM kills only the subprocess; `luna` remains intact |
| **Version mismatch in IR snapshot** | Magic/schema version check rejects snapshot before decoding | Same versioned header check rejects incompatible IPC payload cleanly |
| **Unauthorized host I/O attempt** | No WASI imports linked; module fails validation/instantiation | Subprocess launch denied unless explicitly allowlisted in root project build config |
| **Invalid plugin output IR** | Rejected by compiler's post-invocation verifier before entering downstream passes | Same post-invocation verifier rejects malformed or unverified output |

---

## 4. Evolution Roadmap

The layered execution architecture rolls out in three incremental phases:

1. **Phase 1 — Flat Snapshot Contract and Cache Keying**: Define the versioned flat binary value encoding/decoding protocol for `meta.runtime.invoke`, wire automatic codec derivation, and integrate `(target_fn_code_hash, input_snapshot_hash, target_spec_hash)` caching into `DepGraph`.
2. **Phase 2 — Tier 1 WASM Sandbox Integration**: Connect the Tier 1 WASM compilation target (reusing existing `std.sys.wasm` infrastructure) to an embedded WASM JIT executor equipped with fuel limits, memory ceilings, zero default WASI I/O, and compiler-generated trampolines.
3. **Phase 3 — Tier 2 Authorized Host Subprocess Channel**: Open the opt-in Tier 2 child-process transport (pipes / shared memory) guarded by explicit project allowlists to support external GPU toolchains (`nvcc`, `spirv-opt`) and standalone SMT solvers (`z3`, `bitwuzla`).
