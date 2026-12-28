# Proposal 0003: `pipeline-projection` Layered IR and Rule/Backend Plugin Architecture

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/proposal/0003-pipeline-projection-ir-and-plugin-architecture.md)

- **Status**: Draft / Architecture Proposal
- **Date**: 2026-12-11
- **Related Specifications**:
  - [Pipeline Projection Overview](../pipeline-projection/index.md)
  - [Declarations and Interfaces](../pipeline-projection/declarations-and-interfaces.md)
  - [Backends and Artifacts](../pipeline-projection/backends-and-artifacts.md)
- **Related Proposals**:
  - [Proposal 0001: Posterior Superoptimization and Rule Packages](0001-posterior-superoptimization-and-rule-packages.md)
  - [Proposal 0002: Layered Trust Model and WASM Sandbox Execution for `meta.runtime.invoke`](0002-meta-runtime-invoke-and-layered-execution.md)

---

## 1. Role and Design Goals

`pipeline-projection` serves as Flurry's **programmable projection and extension interface** positioned between unified frontend semantic verification and target-specific backend lowering. Its core responsibility is to project structured, high-level layered IR views out of the compiler to external packages—covering both **posterior superoptimization rule packages** and **custom target backend packages**—while upholding three invariants:

1. **Decoupling of interface contracts from target execution**: Public type signatures, P0–P5 purity tiers, algebraic effect rows, and resource/reachability contracts for every projected declaration are verified once by the primary Flurry compiler. External rule packages and backends may only deliver semantically equivalent implementations or target artifacts; they can never weaken or bypass Flurry's language safety boundaries.
2. **Zero intrusion into canonical source packages**: Standard and domain libraries such as `std.text.utf8` and `json_kit_neo` remain pure, platform-independent, high-level Flurry source code. Optimization rule packages and custom backends are attached externally via build configuration or projection attributes on demand.
3. **Unified substrate for two external ecosystems**:
   - **Equality-saturation and scheduling rule packages** targeting posterior superoptimization for CPU and SIMD instruction sets;
   - **Heterogeneous and specialized target backends** targeting GPUs, WebAssembly, embedded DSPs, and custom hardware accelerators.

```text
  Unified Frontend (Parsing, Elaboration, Type/Effect/Resource Verification)
                                   │
                                   ▼
                 ┌───────────────────────────────────┐
                 │        pipeline-projection        │
                 │  (Verified Interface Contracts)   │
                 └─────────┬───────────────┬─────────┘
                           │               │
         ┌─────────────────▼──┐         ┌──▼─────────────────────┐
         │  Rule Packages     │         │  Target Backend Plugins │
         │  (Layer 1 / 2 Opt) │         │  (GPU / WASM / DSP)    │
         │  Tier 0 / Tier 1   │         │  Tier 1 / Tier 2       │
         └─────────────────┬──┘         └──┬─────────────────────┘
                           │               │
                           ▼               ▼
                 Layer 3 Target / LLVM   External Target Artifacts
                 Machine Code Emission   (SPIR-V / PTX / WASM / Bin)
```

---

## 2. Three-Layer IR for Projection and Superoptimization

To prevent frontend semantic erasure before domain optimization and target lowering can run, `pipeline-projection` exposes three cleanly stratified IR views matched to their level of abstraction:

### Layer 1: Purity- and Effect-Aware Structured IR (RVSDG + DecisionDag)

- **Preserved information**: P0–P5 purity tiers, algebraic effect rows, `&view` reachability borrows, `requires` preconditions, exhaustive `pattern enum` domains, and structured loop and branch regions (without premature flattening into unstructured CFG basic blocks).
- **Supported transformations**:
  - **Branch scheduling**: Uses P0–P5 purity guarantees to safely reorder conditional checks, merge redundant guards, and automatically outline cold error or fallback paths via `^cold` to keep hot code dense inside the L1 instruction cache.
  - **I/O scheduling**: Uses explicit algebraic effect-row boundaries to coalesce small I/O reads and writes, eliminate dead parser/buffer zero-initializations, and avoid store-forwarding stalls.
  - **Pattern-automata superoptimization**: Compiles `pattern enum` and struct-field key dispatch into minimal `DecisionDag` automata, and lifts single-byte `pattern enum` scanning loops into 16B, 32B, or 64B SIMD block scanners.

### Layer 2: Pure Value-Flow Bit-Vector and SIMD E-Graph IR

- **Preserved information**: Alias-free pure value-flow DAGs, exact-width `BitVec<N>` arithmetic and bit-manipulation operations, and portable SIMD vector primitives.
- **Supported transformations**:
  - Attaches **Tier 0 declarative rule packages** or **Tier 1 WASM custom saturation strategies** (per [Proposal 0002](0002-meta-runtime-invoke-and-layered-execution.md)) to execute **Equality Saturation**.
  - Runs **SMT / proof-checked equivalence verification** on every rewrite rule in a rule package at publish or load time, along with optional cryptographic constant-time invariant verification (ensuring secret-dependent branches or memory accesses are never introduced).
  - Extracts the globally optimal subgraph under a target microarchitectural cost model combining **instruction latency**, **micro-op count (uops)**, and **register pressure** so extracted schedules avoid register spills.

### Layer 3: Low-Level Target / LLVM Lowering IR

- Maps the extracted optimal execution plan directly to target-specific machine instructions and intrinsics:
  - CPU vector/bit-manipulation extensions: x86 SSE2, AVX2, AVX-512, BMI2; ARM NEON, SVE; RISC-V RVV;
  - Heterogeneous external targets: GPU SPIR-V / PTX, WebAssembly, or specialized accelerator formats emitted by attached backend plugins.

### Layer Comparison and Plugin Compatibility

| IR Layer | Canonical Representation | Allowed Plugin Tiers | Primary Consumers |
|---|---|---|---|
| **Layer 1** | Structured RVSDG + `DecisionDag` | Tier 0 (declarative), Tier 1 (WASM sandbox) | Control-flow/branch schedulers, I/O batchers, pattern-automata lifters |
| **Layer 2** | Pure `BitVec<N>` / SIMD E-Graph | Tier 0 (declarative + built-in SMT), Tier 1 (WASM), Tier 2 (external SMT solver) | Posterior superoptimization rule packages (`utf8_opt_*`, `json_opt_*`) |
| **Layer 3** | Target-specific intrinsic / lowering plan | Built-in LLVM backend, Tier 1 (WASM backend), Tier 2 (authorized native toolchain) | Native CPU codegen, GPU SPIR-V/PTX backends, custom hardware backends |

---

## 3. Plugin Attachment and Build-Mode Policy

### 3.1 Build-Mode Stratification

Heavy posterior superoptimization must not degrade everyday interactive edit-compile-test latency. The build pipeline therefore enforces explicit build-mode tiers:

- **Debug / Dev Mode**: Skips heavy posterior superoptimization rule packages entirely, preserving millisecond-to-second incremental edit-and-check iteration speeds. Frontend interface checks and standard fast lowering still run unchanged.
- **Release / Bench Mode**: Enables all optimization rule packages attached by the project. Rules and custom saturation strategies execute via `meta.runtime.invoke` (defaulting to the Tier 1 WASM sandbox), and every verified transformation result is cached by content hash in `DepGraph` so subsequent Release rebuilds pay zero re-optimization cost on unchanged inputs.

### 3.2 Rule Package Publishing and Mounting (Conceptual Model)

- **Publishing a rule package**: A rule package is distributed as an ordinary Flurry package that declares:
  1. Its target IR layer (`Layer 1` or `Layer 2`);
  2. The target architecture and feature predicates it applies to (for example, `x86_64 + avx2`);
  3. The set of rewrite rules and verification contracts to be checked before admission.
- **Mounting in a consumer workspace**: The consuming package or workspace root `package.fl` / `build.fl` declares which rule packages or custom backends mount onto which upstream targets. During compilation, `pipeline-projection` automatically projects matching declarations at the appropriate IR layer, verifies rule soundness, executes the mounted passes within their trust tier, and routes the resulting plan into Layer 3 lowering.

### Security and Soundness Boundaries

- Mounting a rule package can **never** alter a function's observable semantics, relax its purity tier, add undeclared algebraic effects, or violate its resource/drop invariants.
- Any rule failing SMT equivalence verification—or any Tier 1 WASM plugin exceeding its fuel or linear-memory budget—causes a deterministic, actionable build error without silently falling back to an unverified rewrite.

### Semantic Contracts Enforced Across the Projection Boundary

Because the primary compiler checks every projected declaration before handing IR snapshots to external packages, both rule packages and heterogeneous target backends operate under explicit, machine-checked invariants:

| Frontend Contract | Rule Package Obligation (Layer 1 / Layer 2) | Heterogeneous Target Backend Obligation (Layer 3) |
|---|---|---|
| **Public type signature & ABI** | Must preserve exact input/output types and bit-level semantics across every projected function | Must emit target kernels/artifacts matching the projected parameter and return buffer layout |
| **P0–P5 purity tier** | May reorder, duplicate, or hoist expressions only within the bounds permitted by each region's purity tier | May assume declared pure regions have no hidden memory aliasing or trap side effects |
| **Algebraic effect rows** | May coalesce or reschedule I/O only across regions proven free of conflicting effect boundaries | Must reject or explicitly handle any effect not supported on the target execution environment (e.g., host syscalls inside GPU kernels) |
| **`&view` & `requires` bounds** | May elide bounds checks or widen scalar loads to 16B/32B/64B SIMD loads only within proven view bounds | May map non-aliasing `&view` slices directly to restricted device buffer pointers |
| **Exhaustive `pattern enum`** | May lower partitions into `DecisionDag`, SWAR masks, or SIMD byte classifiers without inserting unreachable trap branches | May generate jump-free branchless tables or target-specific vector predicates |

### Conceptual Attachment Sketch (Consumer Build Configuration)

In a consumer workspace, canonical libraries remain completely unaware of downstream rule packages or custom backends. Attachment happens solely in the project build graph:

```flurry
-- Conceptual build configuration attaching target-specific rule packages
-- without modifying upstream `std.text.utf8` or `json_kit_neo` sources.
struct RuleMountSpec {
    target_package: str,
    rule_package: str,
    ir_layer: u8,
    arch_predicate: str,
}

const RELEASE_RULE_MOUNTS: Array<RuleMountSpec, 2usize> = [
    RuleMountSpec {
        target_package: "std.text.utf8",
        rule_package: "utf8_opt_x86",
        ir_layer: 2u8,
        arch_predicate: "x86_64+avx2+bmi2",
    },
    RuleMountSpec {
        target_package: "json_kit_neo",
        rule_package: "json_kit_neo_opt_x86_64",
        ir_layer: 1u8,
        arch_predicate: "x86_64+avx2",
    },
];
```

During a Debug/Dev build, the driver skips `RELEASE_RULE_MOUNTS` so edit-compile turnaround remains instantaneous. During a Release/Bench build targeting `x86_64+avx2+bmi2`, `pipeline-projection` activates both mounts, validates their rule sets via SMT, executes any Tier 1 WASM passes inside the sandbox, and caches the resulting IR snapshots in `DepGraph`.

---

## 4. Key Prerequisites and Milestones

Delivery of `pipeline-projection`'s layered IR and plugin architecture proceeds across four concrete milestones:

1. **M1 (Execution Foundation)**: Land the flat versioned binary snapshot protocol and Tier 1 WASM sandbox executor for `meta.runtime.invoke` defined in [Proposal 0002](0002-meta-runtime-invoke-and-layered-execution.md).
2. **M2 (IR Snapshot Freeze)**: Define and stabilize the versioned, serializable snapshot formats for Layer 1 (`RVSDG + DecisionDag`) and Layer 2 (`BitVec` / SIMD E-Graph IR).
3. **M3 (SMT Verification Loop)**: Connect automatic SMT equivalence verification for Layer 2 rule packages so every rewrite rule is formally discharged before entering equality saturation.
4. **M4 (Dual-Target End-to-End Acceptance)**: Run end-to-end compilation of `std.text.utf8` and `json_kit_neo` with mounted x86-64 rule packages, verifying empirically that the generated native binaries surpass hand-written `packages/json_kit` in throughput, hot code size, and stack-frame footprint.
