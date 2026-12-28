# Proposal 0013 — Pipeline Projection and the Zero-LLVM Native Compilation Stack: Atomic CGUs, FlowIR, Frontier MachIR, Incremental Hydration, and Backend Reflection (Phase I Specification)

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/proposal/0013-pipeline-projection-and-native-compilation-stack.md)

2026-12-20 · Architectural Proposal (Phase I Specification) · Complete post-`IirUnit` compilation stack for the pure-Flurry self-hosting compiler [`compiler-neo`](../../compiler-neo/README.md), unifying the [Pipeline Projection Specification](../pipeline-projection/index.md), the [FCU Final Architecture](../compilation/fcu-architecture/00-overview-and-roadmap.md), and Proposals [0001](0001-posterior-superoptimization-and-rule-packages.md)–[0008](0008-simd-superoptimization.md) and [0012](0012-ho-dosl-nir-verification.md).

**Overall Positioning and Two-Phase Boundary.** This proposal specifies the end-to-end pure-Flurry native compilation stack that replaces LLVM as Flurry's backend and unifies mid-end optimization on a single strongly typed IR rather than a multi-dialect MLIR stack. Engineering delivery is partitioned into two clean phases:

- **Phase I (fully covered by this specification)**: Build the complete zero-LLVM native compilation stack inside `compiler-neo` from `IirUnit` to final artifacts — **atomic CGUs → attribute-driven pipeline routing and declarative augmentation + Typed Pass DAG → unique mid-end `FlowIR` (RVSDG + explicit resource/effect edges + E-Graph/Statewalk DP + SPL-PCSP + Cursor scheduling) → dual-tier frontier `MachIR` (TPDE ultra-fast single-pass / SPL + SSA chordal graph + bounded joint solver) → custom parallel, incremental, and bounded-memory streaming three-path hydration linker → CGU-native `flurry_rt` → bidirectional single-flight frontend backend reflection with monotonic upper-bound contracts → third-party dialect/pass/rule/schedule extension protocols**. The initial end-to-end targets are **Linux `x86_64` native** and **`target_wasm`** (which also self-hosts compilation of Tier-1 sandboxed plugins). `backend_llvm` is demoted to a differential-testing oracle until retirement.
- **Phase II (specified separately after Phase I acceptance)**: Expand the full heterogeneous hardware backend ecosystem atop the non-blocking multi-domain and hydration primitives locked in Phase I — including `target_ptx`, `target_spirv`, `target_wgsl`, `target_ebpf` (with SPO single-source automatic splitting and reverse probe hydration), `target_aarch64`, `target_riscv64`, and zero-toolchain Mach-O/PE cross-hydration. Phase I deliberately avoids prematurely freezing Phase II hardware-specific codegen details while stabilizing every cross-domain boundary so Phase II attaches without architectural rework.

---

## I. Phase I Hard Acceptance Metrics

Phase I delivery is governed by five hard quantitative and functional acceptance gates. Every gate is verified against fixed benchmark suites, full semantic parity, and repeatable self-hosting checks rather than isolated micro-optimizations or partial test runs.

| Metric Dimension | Comparison Baseline | Phase I Hard Target | Acceptance Scope and Discipline |
|---|---|---|---|
| **1. `debug` (`-O0`) compilation speed** | Same-machine `LLVM -O0` (including backend emission + system linker) | **$\ge 20\times$ faster** (cold-start post-IIR backend + hydration link $\ge 20\times$; hot incremental single-function edit reaches millisecond-level in-place/local hydration) | Unified yardsticks: `compiler-neo` 17-package self-hosting build, `packages/json_kit_neo`, and the 6-package sysroot. Frontend caches are cleanly factored out; both full cold start and single-function hot incremental edits are measured and reported separately. |
| **2. `max-opt` output runtime performance** | Same-machine `LLVM -O3 --native-target` | **$\ge 5\%$ faster on average across the comprehensive benchmark suite; $\ge 20\%$ faster on peak/hotspot target workloads** (without sacrificing stack-frame upper bounds or memory safety) | Fixed benchmark matrix covering `std.text.utf8`, `json_kit_neo` (peak hotspot workloads), `compiler-neo` self-hosting compilation workload, and general container/arithmetic/state-machine benchmarks (comprehensive suite). Report "default `max-opt`" and "with posterior rule packages mounted" tiers separately; cherry-picking is prohibited. |
| **3. Hydration linker memory scalability** | Traditional linkers consuming 30–60 GiB RSS on Chromium-scale projects and failing with OOM | **Native bounded-memory streaming hydration path (`--hydrate-mem-budget`)** whose peak RSS is decoupled from total code and debug-section volume | Alongside the parallel and incremental paths, the streaming path enables very large repositories to link reliably on standard 8–16 GiB machines (including GC, hash-based ICF, IPRA, Ext-TSP layout, and split/streaming DWARF). |
| **4. Zero external backend dependencies end-to-end** | Reliance on `libLLVM`, `cc`/`ld`/`crt*.o`, and `libcompiler_rt.a` | **100% zero `libLLVM`, zero system `cc`/`ld`/`crt`, and zero external `compiler-rt` for pure-Flurry builds** | Complete Stage-1 → Stage-2 → Stage-3 zero-LLVM self-hosting fixed-point verification. C FFI remains supported via a compatible external `.o`/`.a`/`.so` importer. |
| **5. Full fidelity to Flurry language contracts** | Conservative approximations or metadata workarounds under LLVM | **100% native representation** of HO-DOSL, P0–P5 purity, `Once`/Drop, separated `!E` and `#Eff` (zero-TLS OSDC + cooperative async chains), `BitVec<N>`, `pattern enum`, attribute-driven pipeline routing/augmentation, single-flight backend reflection (e.g., `bounded_stack_bytes`), and third-party extension protocols | Full language regression suite + 1M `BoundedStackPool` coroutine stress test + end-to-end third-party dialect/rule-package/single- and multi-file hydration acceptance + continuous three-way differential testing (`TPDE == max-opt == LLVM`). |

### Benchmark Matrix and Attribution Protocol

To ensure all five gates remain objective and non-gameable throughout development, measurements follow a strict reporting schema:

| Benchmark Tier | Workloads Included | Primary Metric & Baseline | Attribution Requirement |
|---|---|---|---|
| **Compile-Time Cold (`debug`)** | `compiler-neo` (17 packages), `packages/json_kit_neo`, 6-package sysroot | Post-IIR wall time (`FlowIR` + `TPDE` + `luna_hydrate`) vs. `LLVM -O0 + ld` | Frontend parse/elab/IIR time excluded cleanly via frozen `IirUnit` snapshots |
| **Compile-Time Hot (`debug`)** | Single-function body edit in `compiler-neo` and `json_kit_neo` | End-to-end edit-to-binary latency vs. `LLVM -O0 + ld` | Separately report CGU recompilation time vs. `Wild`-style in-place hydration time |
| **Runtime Peak Hotspots (`max-opt`)** | `std.text.utf8` validation/transcoding, `json_kit_neo` scanner/decoder | Throughput (MiB/s) and instructions retired vs. `LLVM -O3 --native-target` | Report both default `max-opt` and `max-opt + posterior rule packages`; verify identical ISA flags |
| **Runtime Comprehensive (`max-opt`)** | `compiler-neo` self-hosting workload + general containers, arithmetic, and state machines | Geometric mean speedup vs. `LLVM -O3 --native-target` | No safety checks, bounds checks, or `CertifiedBound` stack limits may be weakened |
| **Linker Memory Scalability** | Synthetic and self-hosted multi-thousand-CGU graphs with large DWARF payloads | Peak RSS (`VmHWM`) under `--hydrate-mem-budget` + output bit equality | Streaming output must be byte-for-byte identical to full-in-memory parallel hydration |

### Bootstrap Fixed-Point Discipline

Zero-LLVM self-hosting requires a complete three-stage fixed-point proof:
1. **Stage 0 → Stage 1**: Build `compiler-neo` (`luna` Stage 1) using the bootstrap compiler.
2. **Stage 1 → Stage 2**: Compile `compiler-neo` using Stage 1 with `target_x86_64` + `target_wasm` + `luna_hydrate` + `flurry_rt` (zero `libLLVM`, zero external `cc`/`ld`/`crt*.o`).
3. **Stage 2 → Stage 3**: Compile `compiler-neo` using Stage 2 under identical flags and verify **bit-exact equality** between the Stage-2 and Stage-3 compiler binaries as well as full pass rates on the language regression suite and 1M `BoundedStackPool` coroutine tests.

---

## II. Architectural Rationale: Clean-Slate Advantages of Replacing LLVM and Designing Beyond Multi-Dialect MLIR

LLVM and MLIR were architected to support C and C++ legacy semantics alongside diverse legacy frontends. Those semantic obligations impose six structural constraints that directly conflict with Flurry's language model. Conversely, Flurry's frontend design eliminates these legacy requirements by construction, enabling compiler algorithms that remain impractical or prohibitively expensive in C-oriented compilation stacks.

| Structural Dimension | Constraints Inherited by LLVM / MLIR | Clean-Slate Properties of Flurry |
|---|---|---|
| **Control-flow structure** | Must permit arbitrary `goto` and irreducible loops, anchoring mid- and back-ends in flat CFGs, iterative fixed-point dataflow, and heuristic treewidth/pathwidth approximations | **No arbitrary `goto`**; `IirUnit` and `FlowIR` (RVSDG) are natively **SPL (Series-Parallel-Loop) grammar decomposition trees**, driving $O(n)$ liveness, LOSPRE, and SPL grammar DP register allocation with zero graph-decomposition overhead |
| **Value and bit semantics** | `undef`, `poison`, `nsw`/`nuw`, and weak aliasing semantics complicate rewrites and superoptimization, making formal equivalence verification fragile | **Zero `undef` and zero `poison`**; exact `BitVec<N>` and exhaustive `pattern enum` encoding domains align 1-to-1 with SMT bitvector semantics |
| **Side effects and aliasing** | A single coarse global heap-state model yields conservative alias analysis, complex bufferization passes (such as MLIR `One-Shot Bufferize`), and expensive ILP extraction for effectful E-graphs | **HO-DOSL `separated` memory views + `Once` affine ownership + P0–P5 purity + explicit effect rows** partition coarse state edges into fine-grained linear tokens, keeping OOPSLA '26 `Statewalk DP` `statewalk width` minimal |
| **Dialects and metaprogramming** | TableGen plus dozens of loosely typed C++ dialects with lowering bridges and external Transform Dialect scripts | **Single strongly typed `FlowIR` core** + native Flurry `BitVec` / `pattern enum` (replacing TableGen) + `Exo 2`-style user-space `Cursor` scheduling libraries (replacing Transform Dialect) |
| **Compilation granularity and linking** | Functions are grouped into coarse multi-function modules (e.g., 256 declarations) to amortize module overhead; backends emit `.o` files that external `ld` parses back into memory while honoring C `.a` archive ordering and weak symbols | **Single-function / single-data atomic CGUs** + zero-`.o`-roundtrip sectioned `mmap` DOD `CguProduct` + a **parallel, incremental hot-patching, and bounded-memory streaming three-path hydration linker** free of C archive-order and weak-symbol legacy rules |
| **Runtime and backend reflection** | Opaque external `libcompiler_rt.a` archives and black-box frame layout force frontends to estimate stack bounds conservatively | **On-demand atomic-CGU `flurry_rt`** + single-flight `MachIR` frame-layout reflection + an unbreakable **monotonic upper-bound contract (`CertifiedBound`)** enforced through hydration |

### How Each Clean-Slate Property Compounds Across the Stack

1. **SPL Grammar Trees Eliminate Iterative Dataflow and Graph Decomposition**:
   - Arbitrary `goto` forces flat-CFG compilers to maintain dominator trees, recompute dominance frontiers after structural edits, iterate dataflow equations to fixed points, and fall back to heuristics when approximating CFG pathwidth or treewidth.
   - Flurry constructs control flow strictly from sequential blocks, structured conditionals/matches, tail-structured loops, labeled breaks, early returns, `!` error propagation, and delimited `#` effect handlers. Lowering `IirUnit` into `FlowIR` yields an exact SPL grammar decomposition tree directly at zero extra decomposition cost. That single tree powers $O(n)$ two-pass dataflow, polynomial-time LOSPRE, and bottom-up SPL DP register allocation.
2. **Zero `undef` / Zero `poison` Enables Modular SMT Soundness Gates**:
   - In IRs with `undef` and `poison`, an otherwise elementary algebraic identity can become unsound across refinement boundaries, forcing fragile side-condition checklists or disabling rewrites altogether.
   - In Flurry, overflow behavior is explicit (`checked`, `wrapping`, `saturating`), trap and error exits are explicit graph edges, and `BitVec<N>` / `pattern enum` have total mathematical domains. Both mid-end E-Graph rules and `target_x86_64` instruction-selection patterns translate cleanly into SMT-LIB formulas and verify deterministically.
3. **Fine-Grained Linear State Edges Unlock Fast Effectful E-Graphs**:
   - Extracting an optimal program from an E-Graph with side effects ordinarily collapses into integer linear programming (ILP) because every memory operation touches one monolithic global heap edge.
   - Flurry's frontend already establishes `Once` affine ownership, HO-DOSL `separated` memory views, P0–P5 purity tiers, and explicit effect rows. Carrying these facts directly into `FlowIR` splits the global state chain into independent linear tokens, shrinking `Statewalk DP`'s `statewalk width` so globally optimal effectful extraction completes in milliseconds.
4. **One Typed Core Replaces Dialect Proliferation**:
   - Maintaining dozens of C++ dialects via TableGen duplicates type checkers, verifiers, printers, and lowering glue at every boundary.
   - By combining a single strongly typed `FlowIR` core (following `MimIR`'s typed-core discipline), native Flurry `BitVec`/`pattern enum` ISA definitions, and `Exo 2`-style user-space `Cursor` libraries, third-party domain extensions compose directly inside `FlowIR` with a minimal trusted verification core.
5. **Sectioned Atomic `CguProduct`s Eliminate the Object-File Bottleneck**:
   - Emitting full ELF `.o` files only for an external linker to immediately parse them back into memory wastes CPU time and RAM, and forces large compilation buckets (such as 256 declarations per LLVM module) that destroy single-function incremental builds.
   - Atomic CGUs emit flat DOD `CguProduct`s whose headers, code/relocation payloads, and DWARF debug fragments live in separate contiguous regions — enabling lock-free per-function caching, millisecond hot-patching, and constant-memory streaming linking.
6. **Transparent Runtime and Exact Reflection Close the Frontend-Backend Loop**:
   - Treating compiler runtime helpers (`memcpy`, `u128`, stack switching) as opaque external archives hides their stack usage and clobber sets from both the optimizer and frontend reflection.
   - Making every `flurry_rt` routine an ordinary on-demand atomic CGU brings the entire call closure inside `FlowIR` inlining, hydration IPRA, and single-flight `bounded_stack_bytes` reflection.

---

## III. Global Unified Architecture: Three IR Layers, Two Optimization Scopes, and Four Pipeline Stages

The post-`IirUnit` compilation stack is strictly constrained to **4 orthogonal stages, 3 IR layers (with exactly 1 mid-end IR), and 2 optimization scopes**. No additional intermediate IR layer or overlapping optimization scope is introduced.

```mermaid
flowchart TD
    FCU["Fcu Frontend & Monomorphization Queue (Interface-First / HO-DOSL / Verification Summaries Frozen)"] --> ATOM["Stage 1: Atomic CGU Differentiation (CguAtomKey = DomainId + EntryRole + AtomKind + PhysicalCodegenKey)"]
    ATOM --> DAG["Stage 2: Entry Routing & Typed Pass DAG (Per-CGU Parallel / Content-Addressed Cache / 1->N Splitting)"]

    DAG --> FAST["debug / -O0 Fast Path: IirUnit -> FlowIR -> TPDE Single-Pass Fused Emission (>=20x vs LLVM -O0)"]
    DAG --> OPT["max-opt Peak Path: IirUnit -> FlowIR (Inline/RVSDG/SPL-PCSP/E-Graph+Statewalk) -> MachIR (SPL/SSA Chordal/Unison/DDG Sched)"]
    DAG --> WASM["target_wasm Path: FlowIR (Structured RVSDG) -> Wasm32 (Self-Hosted Tier-1 Plugins)"]
    DAG --> LLVM["Transitional Oracle Path: IirUnit / FlowIR -> backend_llvm (Ordinary Leaf Pipeline)"]

    FAST & OPT & WASM & LLVM --> PROD["Stage 3: Dehydrated CguProduct (Typed Payload Tiers + Exports/Imports + CertifiedBound + BB Layout Metadata)"]
    PROD --> REFL["Frontend Bidirectional Single-Flight Reflection (ensure_cgu_facts -> Exact Frame Bounds Back to comptime + Lock CertifiedBound)"]
    PROD --> HYD["Stage 4: Custom Parallel / Incremental / Streaming Hydration Graph (Merge / Embed / Sidecar / ExtractMeta / Bridge)"]
    HYD --> OUT["Final Delivery HydrationManifest (Single Executable / Multi-File Bundle / Split Debug / Plugins / Sidecars)"]
```

### Unambiguous Definitions of Core Architectural Entities

1. **Pipeline**: The complete trajectory of an atomic CGU starting from its frozen `IirUnit`, routed via its entry descriptor (`Entry`), traversing a Typed Pass DAG, emitting a dehydrated `CguProduct`, and participating in the Hydration Graph to produce final deliverables.
2. **Strict Separation of the Three IR Layers (Unique Mid-End `FlowIR`)**:
   - **`IirUnit` (existing)**: The frontend's frozen semantic anchor. Non-SSA, zero target or optimization coupling; retains logical types (`TermId.ty_usize`, `TermId.ty_isize`) and logical projections (`ptr_field(idx)`).
   - **`FlowIR` (the unique mid-end IR)**: **RVSDG + explicit fine-grained linear state/effect/purity edges + Nesting Tree**. Every mid-end optimization — **third-party dialects, pre-inlining RVSDG rewrites, cross-CGU inlining, post-inlining rewrites, SPL-PCSP (LOSPRE), `Exo 2` Cursor scheduling, and E-Graph equality-saturation views over pure or fine-state subgraphs** — executes directly on `FlowIR`. A second mid-end IR is explicitly forbidden.
   - **`MachIR` (the unified backend IR)**: **Flat DOD machine-level IR that stays in SSA form until after register coloring, paired with a flat CSR data-dependence graph**. On the `debug` (`-O0`) fast path, `TPDE` lowers lightly normalized `FlowIR` directly to native machine code in a single fused traversal without constructing heavyweight `MachIR`.
3. **Physical Boundary Between the Two Optimization Scopes**:
   - **Intra-Pass-DAG Optimization Scope**: Visibility is strictly restricted to **a single atomic CGU plus read-only pulls of frozen summaries (`InlineSummary` / `FnVerificationSummary`)**. This guarantees 100% lock-free function-level parallelism and precise single-atom content-addressed caching.
   - **Hydration-Layer Optimization Scope (`Hydration Opt`)**: Visibility spans **the whole program, multiple CGUs, and cross-pipeline graphs**. It performs inter-function dead-code elimination (GC), parallel identical-code folding (ICF), bottom-up **IPRA (Inter-Procedural Register Allocation)**, zero-disassembly **`Ext-TSP` whole-program hot/cold code layout**, cache-conscious data placement, and cross-domain pruning.

### Optimization Scope Placement Matrix

| Transformation / Analysis | Scope | Allowed Inputs | Prohibited Dependencies |
|---|---|---|---|
| `ComplianceGate` & layout materialization | Pass DAG (intra-CGU) | Single `IirUnit` + `TargetLayoutSpec` | Mutable global module state |
| Cross-CGU inlining (`InlinePass`) | Pass DAG (intra-CGU) | Caller `FlowIR` + read-only callee `InlineSummary` | Unfrozen callee AST/body mutation |
| `ægraph` / `egglog` + `Statewalk DP` / SPL-PCSP / `Exo 2` Cursor | Pass DAG (intra-CGU) | Single `FlowIR` + rule packs + `FnVerificationSummary` | Direct writes to sibling CGUs |
| Instruction selection, DDG scheduling, SPL/Unison/Chordal RA | Pass DAG (intra-CGU) | Single `FlowIR` / `MachIR` + `CertifiedBound` contracts | Whole-program call-graph mutation |
| Dead symbol GC & hash-based ICF | Hydration Opt (whole-program) | All `CguProduct` headers / hashes in target domain | Re-running frontend elaboration |
| Bottom-up IPRA & private calling-convention tightening | Hydration Opt (whole-program) | Closed call graph + per-CGU clobber masks / `frozen_mach_ir` | Violating any `CertifiedBound` or public ABI |
| `Ext-TSP` block/function hot-cold layout & cache data placement | Hydration Opt (whole-program) | `bb_layout` metadata + call/edge weights across domain | Disassembling already-encoded raw text bytes |

---

## IV. Core Mechanism 1: Atomic CGU and Multi-Domain Projection Model

### 1. Evolving from 256-Declaration Bucketing to Compilation Atoms

In [`compiler-neo/iir/src/cgu.fl`](../../compiler-neo/iir/src/cgu.fl), the legacy `CguUnit` batches `Vec<IirUnit>` by `(pkg, module, decl_idx / 256)` solely to amortize LLVM `Module` construction overhead. Phase I replaces this batching with true atomic granularity:

- **`luna_iir` produces exclusively atomic CGUs**, each uniquely addressed by a deterministic `CguAtomKey`.
- Legacy 256-declaration batching is demoted into a private internal batching adapter inside the transitional `backend_llvm` hydrator; neither the frontend, `luna_iir`, nor `luna_pipeline` contains any awareness of declaration buckets.

```flurry
use luna_base.{DeclId, Digest128, Digest256, SymId};
use luna_iir.keys.PhysicalCodegenKey;

pub enum AtomKind {
    fn_unit,          -- Monomorphized function / entry / DropGlue / closure thunk / flurry_rt primitive
    data_unit,        -- Immutable static (.rodata) / static var / constant table / device global or map (Phase II)
    table_unit,       -- dyn Trait VTable / OptionCase witness / reflection and OSDC frame tables
    synthetic_unit,   -- Minimal _start / CPUID multiversion dispatch shell / DAG 1->N split child / hydration bridge stub
}

pub enum EntryRole {
    normal_fn,
    domain_entry(SymId),
    domain_helper,
    rt_primitive,
    data_blob,
    split_child(u32),
}

pub struct CguAtomKey {
    pub domain: DomainId,                -- Target pipeline domain identity (Phase I: host.native / wasm.plugin / llvm.oracle)
    pub role: EntryRole,
    pub kind: AtomKind,
    pub augment_hash: Digest128,         -- Fingerprint of effective pipeline overlay attributes (rule packs/passes/schedules/sections/profiles)
    pub physical: PhysicalCodegenKey,    -- Preserves physical ABI deduplication key (including DefaultAllocator zero-slot invariant)
}
```

#### `CguAtomKey` Deduplication and Invalidation Rules

| Field | Role in Identity | Change Impact |
|---|---|---|
| `domain` | Identifies target execution domain (`host.native`, `wasm.plugin`, `llvm.oracle`, Phase II GPU/eBPF) | Differentiates the same Flurry helper compiled for multiple targets with independent caches and `TargetLayoutSpec`s |
| `role` | Distinguishes exported domain entry, internal helper, `flurry_rt` primitive, data blob, or `split_child(idx)` | Controls ABI exposure, visibility, and 1→N child indexing |
| `kind` | Distinguishes `fn_unit`, `data_unit`, `table_unit`, and `synthetic_unit` | Routes the atom to the appropriate Pass DAG template (code vs. static data vs. table synthesis) |
| `augment_hash` | Canonical digest of effective overlays (rule packs, custom passes, `Exo 2` schedules, profile/RA overrides, section/hydration tags) | Any change to an overlay invalidates only atoms sharing the altered `augment_hash` and their downstream hydration nodes |
| `physical` | Existing `PhysicalCodegenKey` (erased physical ABI + environment slot kind) | Preserves zero-slot `DefaultAllocator` sharing and physical deduplication within the same `(domain, role, kind, augment_hash)` |

### 2. Attribute-Driven Pipeline Routing and Declarative Augmentation

In Flurry, **functions (`fn`), global variables (`static` / `static var`), modules (`mod`), and data/type declarations** configure both pipeline selection and pipeline customization via official typed attributes (`^attrs.*`, which wrap underlying `__flurry_*` keys). Authors never need to author a custom Pipeline solely to attach a rule package, an extra pass, or a section placement to a declaration:

1. **Layer 1 — Primary Pipeline Routing Attributes (Selecting Which Pipeline to Run)**:
   - `^attrs.compilation.project(protocol)` — together with domain-specific aliases such as `^wasm.export` (and Phase II `^cuda.global` / `^ebpf.map`) — binds a `fn`, `static`, or `mod` to a target `DomainId`, `EntryRole`, and primary Pass DAG. Declarations without an explicit routing attribute inherit their enclosing module's route, defaulting to the package's Host Pipeline at package root.
   - **Strict Enforcement of the Interface-First Invariant** ([declarations-and-interfaces.md](../pipeline-projection/declarations-and-interfaces.md)): A declaration's public type interface is completely determined in the frontend from its signature, attributes, and required `comptime` inputs; public interface resolution never waits on backend lowering or target code generation.
2. **Layer 2 — Declarative Pipeline Augmentation Attributes (Attaching Capabilities onto the Selected Pipeline)**:
   - Independently attachable to any `fn`, `static`, or `mod`, declaratively extending the selected Pass DAG at standardized anchors or assigning hydration placement:
     - **Posterior superoptimization rule packages**: `^attrs.pipeline.with_rules(pkg)` — injects `pkg` into the atom's (or module closure's) `FlowIR`/E-Graph saturation pass.
     - **Custom Pass DAG nodes**: `^attrs.pipeline.with_pass(anchor, pass)` — inserts a third-party or project-local pass at one of five standardized anchors (`.after_iir`, `.before_inline`, `.after_inline`, `.before_isel`, `.post_ra`).
     - **`Exo 2` user-space scheduling strategies**: `^attrs.pipeline.schedule(cursor_fn)` — runs a reusable `Cursor` schedule function over the atom's `FlowIR`.
     - **Local optimization/solver profiles and multiversioning**: `^attrs.pipeline.profile(.max_opt)`, `^attrs.pipeline.joint_ra_sched(.bounded_unison)`, and `^attrs.pipeline.multiversion([.avx512, .avx2, .scalar])`.
     - **Section placement, alignment, and hydration group tagging (first-class for both `fn` and `static`)**: `^attrs.pipeline.hydrate_group(.plugins)`, `^attrs.pipeline.section(".rodata.hot")`, and `^attrs.pipeline.align_section(64usize)` directly govern which Hydration Graph `Merge` node consumes the atom and its final binary section placement.
3. **Scope Inheritance, Deterministic Merge Order, and Cache Determinism**:
   - Routing and augmentation attributes placed on a `mod` propagate automatically to all nested declarations.
   - A declaration-level primary routing attribute overrides any enclosing module's routing attribute.
   - Augmentation attributes accumulate deterministically in order: **package configuration → enclosing modules (outer-to-inner) → declaration (source order)**.
   - The canonical merged overlay list is hashed into `CguAtomKey.augment_hash`. Any modification to mounted rules, passes, schedules, profiles, or section tags precisely invalidates affected atomic CGUs and downstream hydration nodes.

#### Standardized Pass DAG Anchors

| Anchor Identifier | IR Form at Entry | Permitted Transformations | Applicable `AtomKind` |
|---|---|---|---|
| `.after_iir` | Freshly lowered, `ComplianceGate`-verified `FlowIR` | Domain-specific dialect introduction, early canonicalization | `fn_unit`, `synthetic_unit` |
| `.before_inline` | Canonical `FlowIR` prior to `InlineSummary` freeze | Pre-inlining structural simplification, purity/cost annotation | `fn_unit` |
| `.after_inline` | Post-inlining fused `FlowIR` | Post-inline fusion, scan lifting, `Exo 2` Cursor schedules, E-Graph saturation | `fn_unit` |
| `.before_isel` | Finalized `FlowIR` ready for target lowering | Target-aware `FlowIR` legalization and intrinsics preparation | `fn_unit` |
| `.post_ra` | Register-allocated SSA-exited `MachIR` | Target-specific peepholes and microarchitectural scheduling tweaks (must respect `CertifiedBound`) | `fn_unit` |

#### Valid Attribute Routing and Augmentation Example

```flurry
-- Control both primary pipeline routing and declarative overlays on statics and functions
^attrs.pipeline.hydrate_group(.core_runtime)
^attrs.pipeline.section(".rodata.utf8_tables")
^attrs.pipeline.align_section(64usize)
static UTF8_FALLBACK_TABLE: Array<u8, 256usize> = ...;

^attrs.pipeline.with_rules(utf8_opt_x86)
^attrs.pipeline.with_pass(.after_inline, json_scan_lift)
^attrs.pipeline.multiversion([.avx512, .avx2, .scalar])
pub fn validate_utf8_hot(bytes: Slice<u8>) -> bool { ... }

^wasm.export
^attrs.pipeline.profile(.max_opt)
^attrs.pipeline.hydrate_group(.opt_plugin)
pub fn custom_egraph_strategy(snapshot: Slice<u8>) -> !PassErr Vec<u8> { ... }
```

#### Module-Level Inheritance and Declaration-Level Override

```flurry
^attrs.pipeline.with_rules(simd_ascii_rules)
^attrs.pipeline.hydrate_group(.codec_hot)
mod ascii_codec {
    -- Inherits simd_ascii_rules and .codec_hot from ascii_codec
    pub fn find_quote(bytes: Slice<u8>) -> ?usize { ... }

    -- Appends json_scan_lift after simd_ascii_rules; keeps .codec_hot
    ^attrs.pipeline.with_pass(.after_inline, json_scan_lift)
    pub fn scan_string_fast(bytes: Slice<u8>) -> ?usize { ... }

    -- Overrides primary route to wasm.plugin while keeping package/module compatibility checks
    ^wasm.export
    ^attrs.pipeline.hydrate_group(.opt_plugin)
    pub fn export_scanner_plugin(bytes: Slice<u8>) -> u32 { ... }
}
```

#### Rejected Attribute Configurations (Intercepted at Frontend Validation)

```flurry
-- REJECTED: mutually exclusive primary pipeline routes on the same declaration
^wasm.export
^attrs.compilation.project(host_native_protocol)
pub fn ambiguous_route(x: u32) -> u32 { x }

-- REJECTED: codegen Pass DAG anchor attached to a data_unit static
^attrs.pipeline.with_pass(.before_isel, json_scan_lift)
static INVALID_DATA_PASS: Array<u8, 16usize> = ...;

-- REJECTED: unrecognized anchor outside the five standardized anchors
^attrs.pipeline.with_pass(.after_hydrate, custom_pass)
pub fn invalid_anchor_name(x: u32) -> u32 { x }

-- REJECTED: invalid non-power-of-two section alignment
^attrs.pipeline.align_section(48usize)
static BAD_ALIGN_TABLE: Array<u8, 64usize> = ...;
```

### 3. Four Dependency Propagation Paths and Cross-Target Shared Helper Rules

The complete set of atomic CGUs for a build is closed through four explicit propagation paths:

1. **Explicit Declaration Projection**: Primary routing attributes establish root entry atoms across `fn`, `static`, and aggregate declarations.
2. **Automatic Closure Differentiation**: Unannotated helper functions (and referenced ordinary `static` items) automatically inherit the caller's `DomainId` along the instantiation dependency graph. When a shared helper is called by both Host code and Wasm code (or Phase II GPU/eBPF code), it naturally differentiates into distinct `CguAtomKey` entries, each traversing its own domain Pass DAG with an isolated cache key.
3. **First-Class Non-Function Atomization**: `static` data, `VTable` descriptors, `OptionCase` witnesses, and `flurry_rt` primitives enter the atom graph as first-class atoms subject to identical section/hydration-group attributes and unified symbol resolution.
4. **Intra-DAG 1→N Splitting**: Any Pass DAG node may split a single source CGU into multiple child CGUs tagged with `EntryRole.split_child(index)` and re-enqueue them into the scheduler. Concrete examples include `^attrs.pipeline.multiversion([.avx512, .avx2, .scalar])` expanding into `[AVX512, AVX2, Scalar, DispatchStub]`, and Phase II SPO splitting a single annotated observer into `[EbpfSampler, HostObserver]`.
5. **Cross-Target Layout and `build` Invariant Coordination**:
   - `build` modules always preserve source ownership and the **default Host Pipeline** rule.
   - `IirUnit` retains logical `TermId.ty_usize` / `TermId.ty_isize` and logical field projections `ptr_field(idx)` rather than baking Host byte offsets prematurely during frontend elaboration.
   - Each `DomainId` owns an immutable **`TargetLayoutSpec`** specifying pointer bit-width, endianness, scalar/aggregate alignment, address spaces, and the permitted intrinsic set. The mandatory first hop of every domain Pass DAG executes **`ComplianceGate`**: it verifies that the transitive closure contains no disallowed host-only operations, unsupported intrinsics, or host-frozen incompatible layouts, and then materializes exact byte offsets and widths from `TargetLayoutSpec`.

#### Example: `ComplianceGate` Catching an Illegal Cross-Domain Call

```flurry
-- Host-only system call helper
fn read_host_env() -> !IoErr u64 { ... }

-- REJECTED at wasm.plugin ComplianceGate:
-- wasm.plugin TargetLayoutSpec forbids host system() I/O intrinsics in its transitive closure
^wasm.export
pub fn illegal_plugin_entry() -> !IoErr u64 {
    read_host_env()
}
```

Because `read_host_env` is pulled into the `wasm.plugin` closure via automatic differentiation, `ComplianceGate` inspects its differentiated `CguAtomKey` against `wasm.plugin`'s `TargetLayoutSpec` and rejects the disallowed host syscall intrinsic with a diagnostic pointing from `illegal_plugin_entry` through the exact call chain.

#### 1→N Splitting Example: CPU Multiversion Expansion

When a function carries `^attrs.pipeline.multiversion([.avx512, .avx2, .scalar])`, the `MultiversionSplitPass` emits four child atoms from one source `IirUnit` without modifying the frontend interface:

| Child Atom | `EntryRole` | `AtomKind` | Target Feature Mask | Hydration Role |
|---|---|---|---|---|
| AVX-512 variant | `split_child(0)` | `fn_unit` | AVX-512F/BW/VL | Compiled with AVX-512 rules & `target_feature_gate` |
| AVX2 variant | `split_child(1)` | `fn_unit` | AVX2 + BMI2 | Compiled with AVX2 rules & `target_feature_gate` |
| Scalar baseline | `split_child(2)` | `fn_unit` | Baseline x86-64 SSE2 | Guaranteed universal fallback |
| Dispatch stub | `normal_fn` | `synthetic_unit` | Baseline x86-64 | Wired via `Bridge` primitive to CPUID dispatch table |

---

## V. Core Mechanism 2: Unique Mid-End `FlowIR`, E-Graph Integration, SPL-PCSP, and Third-Party Extensions

### 1. `FlowIR`: Flat SoA RVSDG + Fine-Grained State Edges + Nesting Tree

`FlowIR` is the unique mid-end IR replacing LLVM's mid-end and unifying optimization without multi-dialect lowering churn. Its internal storage adopts the exact same flat `u32`-indexed Data-Oriented Design (DOD) Struct-of-Arrays layout as `luna_pool` and `luna_body_ir` — eliminating pointer-chasing graphs and enabling direct `mmap` serialization and fast structural hashing.

- **Structured Region Nodes (Natively an SPL Grammar Decomposition Tree)**:
  - `Seq` (sequential composition $\otimes$): straight-line dataflow and state chaining.
  - `Gamma` (conditional branch / `DecisionDag` multi-way switch $\oplus$): selects exactly one sub-region based on a predicate or exhaustive `pattern enum` tag.
  - `Theta` (tail-controlled structured loop $^\circledast$): binds loop-carried values and linear state tokens cleanly at entry/exit ports.
  - `Lambda` (function or closure body region): isolates free-variable captures and call signatures.
  - `Handle` (algebraic effect and error-row boundary): delimits `#Eff` handler frames and `!E` error propagation regions explicitly.
  - Structured control flow remains intact all the way until `MachIR` lowering or direct target emission. This keeps loop/branch transformations straightforward and enables near 1-to-1 lossless translation from `FlowIR` to `target_wasm` (and Phase II SPIR-V/WGSL).
- **Fine-Grained Linear State and Effect Edges (Driven by HO-DOSL)**:
  - Consuming frontend `FnVerificationSummary` and HO-DOSL `separated` memory-view facts, `FlowIR` splits disjoint memory regions, local stack slots, read-only constants, `volatile` accesses, algebraic effect tokens, and `system()` I/O into **independent linear state edges**.
  - This removes the need for whole-module bufferization passes (such as MLIR `One-Shot Bufferize`): guided by `Once` affine ownership and separated state tokens, in-place reuse, stack promotion, alias-free load hoisting, and I/O coalescing execute as local graph rewrites.
- **Nesting Tree Scope Tracking (PLDI '26 *SSA without Dominance*)**:
  - Replaces traditional CFG dominator trees with a free-variable Nesting Tree, providing $O(n \log n)$ lightweight maintenance across higher-order closures and zero-TLS OSDC continuations without repeated dominance-frontier recomputation.
- **Zero `undef` and Zero `poison`**:
  - All arithmetic explicitly separates `checked`, `wrapping`, and `saturating` variants with explicit trap or error edges. Full `BitVec<N>` bit-widths, exhaustive `pattern enum` encoding domains, and P0–P5 purity labels remain first-class metadata on every node.

#### Flat SoA Region and State-Edge Contract

Every `FlowIR` unit stores nodes, edges, regions, and Nesting Tree metadata in parallel `u32`-indexed vectors so hashing, `mmap` serialization, and cache transfer execute as contiguous linear scans:

| SoA Table | Indexed By | Key Fields | Structural Invariant |
|---|---|---|---|
| `regions` | `RegionId` (`u32`) | `kind` (`Seq` / `Gamma` / `Theta` / `Lambda` / `Handle`), parent `RegionId`, entry/exit port slices | Forms a strict rooted SPL tree with zero cross-region jumps |
| `nodes` | `NodeId` (`u32`) | `op_tag`, `purity` (P0–P5), input/output port ranges, enclosing `RegionId`, source provenance | Every node lies inside exactly one owning region |
| `state_edges` | `StateEdgeId` (`u32`) | `token_kind` (separated heap partition / local slot / readonly / `volatile` / `#Eff` / `system()`), producer port, consumer port | Strictly linear (single producer, single consumer) within each region |
| `nesting` | `VarId` (`u32`) | binding `RegionId`, free-variable summary bitset, depth | Maintained in $O(n \log n)$ across closure/continuation rewrites without CFG dominator trees |

Because `state_edges` are linear tokens partitioned by HO-DOSL `separated` views, two memory accesses carrying distinct `StateEdgeId` tokens have zero artificial serialization edge between them. Reordering, load hoisting, dead-store elimination, and E-Graph extraction observe exact fine-grained dependencies directly from the graph topology.

### 2. Cross-CGU On-Demand Inlining and Post-Inlining Rewrites

Atomic CGUs preserve full cross-function optimization without sacrificing per-function parallelism via **Milestone Read-Only Import**:

1. **Frozen `InlineSummary` Publication**:
   - Once a function CGU completes early `FlowIR` canonicalization (at the `.before_inline` boundary), it freezes and publishes an immutable **`InlineSummary`** containing:
     - instruction and region cost metrics;
     - effective P0–P5 purity tier and linear state-edge signature;
     - `^attrs.compilation.inline_mode` directives (always, hint, never, cold);
     - a compact, read-only `FlowIR` slice (when within the inlining budget), tagged with an independent content digest **`inline_summary_hash`**.
2. **Single-Flight Pull and Early-Cutoff Dependency Keying**:
   - At the `InlinePass` node of its Pass DAG, a caller CGU performs a single-flight read-only fetch of each candidate callee's `InlineSummary` and records `callee.inline_summary_hash` into the caller's cache dependency key.
   - Recursive cycles in the static call graph are bounded by an explicit call-stack depth cap and cost budget so single-flight pulls never deadlock.
3. **Zero-CFG-Repair RVSDG Substitution**:
   - In an RVSDG, inlining replaces an `Apply` node directly with the callee's `Lambda` region body and wires argument/result ports directly — requiring **zero basic-block splitting and zero Phi-node patching**.
4. **Seamless Post-Inlining Rewrites on the Same `FlowIR`**:
   - Inlining removes abstraction boundaries across packages (for example, fusing `std.simd` helpers, `BitVec` slice views, and `json_kit_neo` byte classifiers into one contiguous hot region). Immediately afterward, post-inlining structural rewrites, matching-automaton lifting, scan-loop vectorization, and E-Graph saturation execute directly on the **exact same `FlowIR` instance**.
5. **Consolidating Scattered Ad-Hoc Passes**:
   - Legacy passes previously dispersed across `fcu_iir` and `backend_llvm` — `opt_inline_effects`, `opt_bitvec`, `opt_scan`, `match_dag`, `digit_chunk`, and `str_match` — are consolidated as standard, composable, independently testable `FlowIR` passes.

#### Consolidated Mid-End Passes Rehomed into `FlowIR`

| Consolidated Pass | Legacy Location | Role Inside `FlowIR` |
|---|---|---|
| `opt_inline_effects` | Frontend / `backend_llvm` | Fuses direct-passing algebraic effect handlers and removes redundant evidence framing after `InlinePass` |
| `opt_bitvec` | `fcu_iir` / `backend_llvm` | Simplifies exact-width `BitVec<N>` bitfield extracts, concatenations, and shifts without `undef`/`poison` loss |
| `opt_scan` | `backend_llvm` | Recognizes structured byte/element scanning `Theta` loops and prepares them for SIMD chunking |
| `match_dag` | `fcu_iir` / `backend_llvm` | Lowers exhaustive `pattern enum` `Gamma` nodes into minimal-depth `DecisionDag` switches |
| `digit_chunk` | `backend_llvm` | Fuses multi-digit ASCII parsing loops into SWAR / SIMD chunk operations |
| `str_match` | `backend_llvm` | Specializes literal and prefix string comparisons into word-aligned / SIMD masked loads |

#### `InlineSummary` Cache Dependency Contract

```flurry
use luna_base.{Digest128, Digest256};

pub struct InlineSummary {
    pub callee: CguAtomKey,
    pub inline_summary_hash: Digest256,   -- Recorded in caller cache key for early cutoff
    pub node_cost: u32,
    pub purity_tier: u8,                  -- P0..P5 summary
    pub inline_mode: InlineMode,          -- default / always / hint / never / cold
    pub flow_slice: ?Vec<u8>,             -- Frozen compact FlowIR slice when eligible for inlining
}
```

When a callee is edited such that its `InlineSummary.inline_summary_hash` remains unchanged (or when `flow_slice` is `null` because the callee is `never`-inline or above budget), callers reuse their cached post-inline `FlowIR` and `CguProduct` without recompilation.

### 3. Dual-Tier E-Graph Integration and `Statewalk DP` Extraction

The E-Graph is **not** a second mid-end IR. Adopting the zero-serialization embedding model (`eqsat`), it attaches directly to `FlowIR` subgraphs as an equality-saturation view, eliminating cross-IR serialization/deserialization overhead.

| Tier | Saturation & Extraction Mechanism | Theoretical Foundation and Flurry Synergy |
|---|---|---|
| **Standard / `-O1` Tier** | **Acyclic append-only `ægraph`** + directed canonicalization rules | EGRAPHS @ PLDI '23 (Cranelift): near-linear execution time with no destructive `rebuild()`, rapidly eliminating common redundancies and algebraic identities |
| **`max-opt` / Rule-Package Tier** | **Bounded `egglog` + `Slotted E-Graphs` + `Statewalk DP` extraction** | (1) **PLDI '23 `egglog`**: jointly solves `BitVec` value ranges, exhaustive `pattern enum` domains, HO-DOSL `separated` facts, and algebraic rewrites in a unified fixed point;<br>(2) **PLDI '25 `Slotted E-Graphs`**: represents RVSDG region parameters, loop induction variables, and OSDC binders as first-class slots, eliminating exponential $\alpha$-equivalence copies;<br>(3) **OOPSLA '26 `Statewalk DP`**: ILP-free polynomial-time extraction for effectful RVSDGs — because HO-DOSL `separated` partitions coarse heap state into fine linear tokens, **`statewalk width` stays naturally small**, extracting globally optimal subgraphs under a microarchitectural cost model in milliseconds |

- **SMT Equivalence Verification and Reference Lowering Fallback** (continuing Proposals [0001](0001-posterior-superoptimization-and-rule-packages.md), [0007](0007-bitvec-and-matching-automata.md), and [0008](0008-simd-superoptimization.md)):
  - Every posterior superoptimization rewrite rule must satisfy:
    $$P(x) \Longrightarrow \operatorname{defined}(\operatorname{rhs}, x) \land \operatorname{rhs}(x) = \operatorname{lhs}(x)$$
    verified by an SMT solver and accompanied by a signed `ProofCert` before admission into the active rule pool.
  - Every `FlowIR` region retains a guaranteed-legal **Reference Lowering**. If equality saturation or `Statewalk DP` exhausts its node, state, or fuel budget — or if SMT checking returns `Unknown` — the compiler falls back safely to the Reference Lowering without introducing undefined behavior.

#### E-Graph Admission and Budget Fallback Matrix

| Outcome During E-Graph Pass | Action Taken by `luna_egraph` | Compilation Result |
|---|---|---|
| Saturation converges + `Statewalk DP` finds lower-cost graph + all applied rules carry valid `ProofCert` | Commit extracted `FlowIR` subgraph | Optimized region proceeds to SPL-PCSP / `MachIR` |
| Rule package contains unverified rule or SMT solver returns `Unknown` / `Counterexample` | Reject unverified rule from active pool; emit diagnostic | Region falls back cleanly to remaining verified rules or Reference Lowering |
| E-Graph node cap, `egglog` iteration cap, or `Statewalk DP` `statewalk width` cap hit | Halt saturation deterministically; extract best valid graph or restore Reference Lowering | Bounded compile time preserved; zero miscompilation risk |

### 4. SPL-PCSP Unified Mid/Back-End Optimization Framework

Exploiting the fact that `FlowIR` is natively an **SPL grammar decomposition tree** (`arXiv:2507.16660`, ASPLOS '25, OOPSLA '23), one two-pass tree-DP engine drives a family of classical mid-end analyses and optimizations:

- **$O(n)$ Non-Iterative Dataflow Analysis**: Liveness, reaching definitions, escape analysis, and constant propagation execute in two deterministic passes (bottom-up summary + top-down propagation) over the SPL tree with zero worklist iteration.
- **LOSPRE (Lifetime-Optimal Speculative Partial Redundancy Elimination)**: Over a fixed small expression domain $D$, eliminates cross-branch and cross-loop redundant computations in $O(|G| \cdot |D|^6)$ time while **strictly forbidding blind code hoisting that stretches live ranges unnecessarily**. This eliminates the register-pressure blowups and spill cascades caused by unconstrained LICM in hot inner loops.
- **Branch Scheduling and Automatic `^cold` Outlining**: Guided by P0–P5 purity guarantees, safely reorders pure guards, merges shared error continuations, and outlines cold error, escape, and cleanup paths into `.text.cold` — keeping hot loops tightly packed within the 32 KB L1 instruction cache.

### 5. Four Third-Party Extension Protocols (Strongly Typed Core + `Exo 2` Cursor + Three-Tier Sandbox)

External ecosystem packages extend the compilation stack without modifying compiler source code or maintaining TableGen backends. Four orthogonal extension surfaces are exposed under the layered trust model of [Proposal 0002](0002-meta-runtime-invoke-and-layered-execution.md):

| Extension Surface | How Third Parties Author It | Safety and Trust Boundary |
|---|---|---|
| **1. Custom Dialect Vocabulary** | Inspired by **POPL '25 `MimIR`** strongly typed core: register new operation families in `FlowIR` via pure Flurry `enum` + `trait` definitions, explicitly declaring purity upper bounds, required state/effect edges, input/output type constraints, and lowering contracts | Compiler core statically verifies that every dialect op respects `FlowIR` linear-state discipline and purity monotonicity; unverified arbitrary type escapes are rejected |
| **2. RVSDG Structural Rewrites & User-Space Schedules (`Exo 2` Cursor)** | Inspired by **ASPLOS '25 `Exo 2`**: `meta.flow` exposes a minimal-TCB **`Cursor`** abstraction (safe mutation `Actions`, property `Inspection`, and stable `References`), allowing ordinary Flurry libraries to implement loop tiling, fusion, unrolling, vectorization, branch reordering, and post-inline rewrite strategies | Every micro-primitive is equivalence-guarded live by the minimal kernel TCB using HO-DOSL `separated` and P0–P5 purity facts |
| **3. E-Graph Posterior Superoptimization Rule Packages** | Follows [Proposal 0001](0001-posterior-superoptimization-and-rule-packages.md) rule-package format, mounted on `FlowIR` E-Graph nodes with optional target microarchitecture cost overrides | **Tier 0**: pure declarative `comptime` rules + mandatory SMT verification (zero external code execution);<br>**Tier 1 (default plugin tier)**: WASM sandbox compiled via `target_wasm` (zero WASI I/O, hard fuel/memory caps, content-hash cached);<br>**Tier 2**: explicitly project-whitelisted external trusted processes (e.g., offline `z3` / `bitwuzla`) |
| **4. Custom Pass DAG Nodes / Target Emitters / Hydrators** | Implement `PipelinePass`, `TargetEmitter`, or `Hydrator` protocols exchanging flat DOD snapshots of `FlowIR`, `MachIR`, or `CguProduct` | Hard gates: forbidden from mutating `interface_hash`, forbidden from breaking any issued `CertifiedBound`, and on `verified` functions restricted exclusively to kernel-verified or `ProofCert`-carrying transformations |

#### Example: Strongly Typed Dialect Op and `Exo 2` Cursor Schedule

```flurry
use meta.flow.{Cursor, FlowOp, LinearStateKind, PurityBound, ScheduleErr};

pub enum ScanDialectOp {
    mask_eq_32,
    first_set_lane,
}

impl FlowOp for ScanDialectOp {
    pure comptime fn purity_bound(self) -> PurityBound {
        PurityBound.p5_total_pure
    }

    pure comptime fn required_states(self) -> meta.List<LinearStateKind> {
        []
    }
}

pub comptime fn tile_and_vectorize_scan(cursor: Cursor) -> !ScheduleErr Cursor {
    let loop_ref = cursor.find_innermost_theta()!;
    let tiled = cursor.tile_theta(loop_ref, 32usize)!;
    tiled.lift_byte_classifier(loop_ref, ScanDialectOp.mask_eq_32)!
}
```

#### Rejected Extension Actions (Enforced by Kernel TCB and Pass Gates)

- **Aliasing Violation in `Cursor`**: Calling `cursor.reorder_nodes(load_ref, store_ref)` when HO-DOSL does not prove `separated` between the two memory tokens fails with `ScheduleErr.UnprovenSeparation`, leaving the `FlowIR` unchanged.
- **Purity Escalation in Custom Dialect**: Declaring a dialect op with `PurityBound.p5_total_pure` whose lowering contract touches a `system()` I/O state edge fails static dialect validation before any CGU compiles.
- **Unverified Transform on `verified fn`**: A Tier-1 WASM `PipelinePass` attempting an uncertified rewrite on a `verified fn` is rejected at the Pass DAG gate unless the rewrite carries a verifiable `ProofCert` (see also [Proposal 0014](0014-comptime-matching-mu-logic.md) Section 6.2).
- **Contract Mutation**: Any custom pass attempting to alter `CguProduct.interface_hash` or inflate a frame beyond an issued `CertifiedBound` fails the Stage-3 product commit gate.

#### Third-Party Plugin Protocol Surface (`PipelinePass`, `TargetEmitter`, `Hydrator`)

| Protocol Trait | Input Snapshot | Output Snapshot | Mandatory Kernel-Enforced Postconditions |
|---|---|---|---|
| `PipelinePass` | Flat DOD `FlowIR` (or `MachIR` at `.post_ra`) + read-only summaries | Transformed flat DOD `FlowIR` / `MachIR` | Valid SoA indices, preserved linear state edges, unchanged `interface_hash`, `ProofCert` required on `verified fn` |
| `TargetEmitter` | Finalized `FlowIR` / `MachIR` + `TargetLayoutSpec` | Dehydrated `CguProduct` | Valid exports/imports, respected `CertifiedBound`, valid section alignment and relocation offsets |
| `Hydrator` | Domain `CguProduct` set + `HydrationRecipe` | Staged artifact + `HydrationManifest` | Acyclic graph, zero unresolved symbols, deterministic output, atomic `rename` publish |

```flurry
-- Protocol trait sketches exchanged across flat DOD snapshots (Tier 0 / Tier 1 / Tier 2)
pub trait PipelinePass {
    fn run_flow(
        self,
        flow: FlowSnapshot,
        summaries: ReadOnlySummaryView,
    ) -> !PassErr FlowSnapshot;
}

pub trait TargetEmitter {
    fn emit_product(
        self,
        flow: FlowSnapshot,
        layout: TargetLayoutSpec,
        contracts: Slice<HydrationContract>,
    ) -> !EmitErr CguProduct;
}

pub trait Hydrator {
    fn hydrate_domain(
        self,
        products: Slice<CguProduct>,
        recipe: HydrationRecipe,
    ) -> !HydrateErr HydrationManifest;
}
```

---

## VI. Core Mechanism 3: Dual-Tier Frontier `MachIR` Backend

Rather than forcing one heavyweight backend pipeline to reconcile ultra-fast debug compilation with peak-throughput optimization, atomic CGUs and the Typed Pass DAG branch cleanly into two specialized backend tiers.

### 1. `debug` (`-O0`) Ultra-Fast Path: `TPDE` (CGO '26) — Target ≥ 20× Faster Than `LLVM -O0`

- **Zero Secondary Lowering, Single-Pass Fused Machine Emission**:
  - Completely bypasses heavyweight `MachIR` graph construction and multi-pass optimization, consuming lightly normalized `FlowIR` directly.
  - Runs **1 lightweight pre-analysis pass** (recording basic-block layout order, value last-use points, and stack-slot assignments) followed by **1 fused codegen pass** (performing fast instruction selection, simple linear-time register assignment, direct native `x86_64` machine-byte encoding, and line-number debug table emission in one pass).

#### `TPDE` Two-Traversal Execution Breakdown

| Traversal | Input | Work Performed | Complexity & Memory |
|---|---|---|---|
| **Pass 1: Lightweight Pre-Analysis** | Lightly normalized `FlowIR` | Computes structured block linearization order, per-SSA-value last-use index, fixed local stack-slot offsets, and call-site argument counts | Strictly linear $O(V + E)$ in a single contiguous scratch arena |
| **Pass 2: Fused Select + RegAlloc + Encode** | `FlowIR` + Pass 1 tables | Walks blocks once in emission order: selects `x86_64` instructions via direct table dispatch, allocates physical registers using last-use eviction, writes encoded machine bytes directly into `SectionBlob`, patches local forward branches, and appends `CompactReloc` + `DebugLineFragment` entries | Single streaming pass; zero intermediate `MachIR` allocation |
- **Structural Basis for Exceeding the $20\times$ Threshold**:
  - Even single-threaded over LLVM IR, `TPDE` demonstrates **8–24×** faster compilation than `LLVM -O0` while keeping generated code runtime performance within $\pm 9\%$.
  - Compounded with four Flurry-native structural multipliers:
    1. **Zero LLVM IR construction or parsing overhead**;
    2. **Lock-free all-core parallelism across atomic CGUs**;
    3. **Zero-`.o`-roundtrip `mmap` `CguProduct` emission**;
    4. **`Wild`-style millisecond incremental hot-patch hydration bypassing external `ld` startup** —
    cold and hot debug builds achieve a structural $> 20\times$ speed advantage over `LLVM -O0 + ld`.

### 2. `max-opt` (`-O3 --native-target`) Peak Performance Path — Target ≥ +5% Overall / ≥ +20% Hotspots

#### A. SSA-Throughout Flat DOD `MachIR` and Four Frontier Data Structures

1. **Instruction Selection (Replacing TableGen & SelectionDAG)**:
   - Combines declarative pattern matching with phased E-Graph lowering rules. Native ISA instruction encodings are written directly in Flurry using **`BitVec<N>` + `pattern enum` + `^attrs.packed.bit`**, emitting machine-code bytes directly without an external assembler.
   - **ASPLOS '24 `Crocus`-Style Modular SMT Verification**: Exploiting Flurry's zero-`undef`/zero-`poison` semantics, every scalar and bitvector instruction-selection rule is automatically lowered to SMT-LIB and verified against formal ISA semantics as a mandatory CI gate.
   - **ASPLOS '24 `Isaria` / OOPSLA '26 `ACT` Vector Rule Synthesis**: For AVX2, AVX-512, BMI2, and PCLMUL (and Phase II SVE, RVV, and GPU ISAs), vector rewrite rules are synthesized offline directly from formal ISA specifications and frozen into SMT-verified rule packages.
2. **Instruction Scheduling (Solving the Scheduling vs. Allocation Phase-Ordering Problem)**:
   - Builds a flat **CSR (Compressed Sparse Row) Data Dependence Graph (DDG)** per basic block or superblock, encoding exact target latencies and HO-DOSL-refined sparse memory/effect edges.
   - **Pre-RA Scheduling**: Uses **CC '22 graph-reduction and register-pressure-aware scheduling**, continuously tracking live `LiveCount` and peak pressure to hide long-latency instructions without provoking extra spills.
   - **Post-RA Scheduling**: Schedules against target CPU microarchitecture **issue-port and latency reservation tables** to fill pipeline bubbles cleanly.
3. **Three-Tier Fused Register Allocation (Remaining Strictly in SSA Form Until Post-Coloring)**:
   First executes controlled live-range splitting along meaningful SPL structural boundaries (`Theta` loop entries/exits, cold `Gamma` arms, and across call sites), then dispatches each function according to its boundary pressure and hotness:
   - **Fast Path and Core Hot Loops (Low/Moderate Pressure or Light Spilling) → ASPLOS '25 SPL Grammar-Decomposition DP**:
     - Solves bottom-up directly over the SPL tree inherited from `FlowIR`. Early exits via `return` and `!` error propagation carry empty local live sets ($L = \emptyset$), adding zero state-space dimensionality; multi-level labeled `break` enforces a nesting-depth threshold.
     - Spill-free regions attain **globally optimal zero-`mov` coalescing allocations** in microseconds; lightly spilling hot loops compute minimum-cost spill + coalescing schedules within strict state/beam budgets.
   - **Ultra-Hot Compact Kernels (Small Footprint, Extreme Hotness, e.g., Inner SIMD/Codec Loops) → Bounded `Unison` (TOPLAS '19) Joint Solver**:
     - Within a strict timeout/fuel budget, models live-range splitting, coalescing, spilling, rematerialization, and instruction scheduling jointly as one combinatorial constraint problem, eliminating phase-ordering losses completely. Timeout degrades cleanly to the standard allocator.
   - **High-Pressure Large Function Fallback (Exceeding DP Budget) → SSA Chordal-Graph Decoupled Allocation**:
     - Leverages the mathematical theorem that **every SSA interference graph is a chordal graph**, cleanly decoupling spilling from coloring: (1) executes **Loop-aware Belady's MIN** along the dominance/SPL tree to drive register pressure at every program point strictly to $\le k$ (automatically hoisting spills outside loops and onto cold arms); (2) executes guaranteed-succeeding **chordal $k$-coloring with affinity coalescing** in near-linear time using compact `LiveSet` bitsets (zero adjacency matrix); (3) runs **Parallel Copy Lowering** as the final step to exit SSA.
   - **Universal Post-Allocation Legality Verifier**: All three allocation tiers pass through a linear-time post-allocation checker (inspired by `regalloc2`'s checker), catching any register clobber, live-range clash, or ABI mismatch before encoding.
4. **Code and Data Layout**:
   - Structured basic-block metadata travels inside `CguProduct` into the hydration layer, where **ASPLOS '23 `Propeller` + `Ext-TSP` block-chain reordering** and **PLDI '22 cache-conscious local data and stack-frame placement** execute with whole-program visibility.

#### Declarative `BitVec` Instruction Encoding Sketch (`target_x86_64`)

```flurry
use builtin.bits.BitVec;

-- Native Flurry declarative encoding replaces external TableGen + external assembler
^attrs.packed.bit
pub struct RexPrefix {
    pub fixed: BitVec<4usize>,   -- 0b0100
    pub w: BitVec<1usize>,       -- 64-bit operand size
    pub r: BitVec<1usize>,       -- ModRM.reg extension
    pub x: BitVec<1usize>,       -- SIB.index extension
    pub b: BitVec<1usize>,       -- ModRM.rm / SIB.base extension
}

^attrs.packed.bit
pub struct ModRmByte {
    pub mode: BitVec<2usize>,
    pub reg: BitVec<3usize>,
    pub rm: BitVec<3usize>,
}

pub pure fn encode_rex_w(reg_hi: BitVec<1usize>, rm_hi: BitVec<1usize>) -> u8 {
    let rex = RexPrefix {
        fixed: BitVec<4usize>.from_u8(0b0100u8),
        w: BitVec<1usize>.from_u8(1u8),
        r: reg_hi,
        x: BitVec<1usize>.from_u8(0u8),
        b: rm_hi,
    };
    rex.to_bits().to_u8()
}
```

#### Register Allocation Tier Selection Matrix

| Tier | Trigger Condition | Core Algorithm | Budget Cap & Fallback |
|---|---|---|---|
| **Tier 1: SPL Grammar DP** | Standard functions and hot loops within boundary liveness & labeled-`break` depth threshold | Bottom-up DP on inherited `FlowIR` SPL tree (ASPLOS '25) | Hard state/beam budget → falls back to Tier 3 |
| **Tier 2: Bounded `Unison`** | Compact ultra-hot inner kernels (`^attrs.pipeline.joint_ra_sched(.bounded_unison)` or auto-detected) | Joint combinatorial RA + scheduling (TOPLAS '19) | Strict wall-clock/fuel cap → falls back to Tier 1/3 |
| **Tier 3: SSA Chordal Decoupled** | Large high-pressure functions exceeding Tier 1 DP budget | Loop-aware Belady's MIN + chordal $k$-coloring + Parallel Copy Lowering | Always finishes in near-linear time; zero adjacency matrix |

#### Linear-Time Post-Allocation Verifier Invariants

Before any allocated `MachIR` function proceeds to `x86_64` byte emission, the linear-time verifier (modeled after `regalloc2`'s checker) simulates abstract value locations across all blocks and checks five mandatory invariants:
1. **Use-Def Location Consistency**: Every operand read at an instruction holds the exact SSA value defined by its producer, whether in a physical register or a spill slot.
2. **Zero Interference Clobber**: No two simultaneously live SSA values occupy the same physical register or overlapping spill slot at any program point.
3. **Call-Site ABI Preservation**: Every value live across a call resides in either a callee-saved register (or IPRA-certified un-clobbered register) or a valid stack slot.
4. **Parallel Copy Acyclicity**: Parallel Copy Lowering at SSA exit preserves exact simultaneous transfer semantics, breaking register permutation cycles via scratch registers or `xchg` without clobbering live values.
5. **`CertifiedBound` Compliance**: The finalized stack frame size (local slots + spill slots + outgoing call arguments + alignment padding) satisfies `actual_frame_bytes <= certified_max_frame.bound_bytes` whenever a `CertifiedBound` contract is present.

#### B. Six Quantified Sources of the `+5%` Overall / `+20%` Peak Advantage Over `LLVM -O3 --native-target`

Outperforming `LLVM -O3 --native-target` by $\ge +5\%$ across the comprehensive suite and $\ge +20\%$ on peak hotspots stems from six compounding end-to-end structural advantages:

1. **High-Level Domain Semantic Preservation + Posterior Superoptimization Rule Packages**: `pattern enum` byte scanning lifts directly into AVX2/AVX-512 block scans, [Proposal 0008](0008-simd-superoptimization.md) synthesizes single-table `vpmaxub + vpshufb` classifiers, and `BitVec` congruence saturation synthesizes `pdep`/`pext`/`pmaddubsw` sequences — eliminating 256-byte LUT lookup waterfalls and cutting core scan instruction counts by 2–8×.
2. **HO-DOSL `separated` + P0–P5 Zero-Alias / Zero-`poison` Dividends**: Safely eliminates redundant bounds checks, reloads, and conservative memory barriers across pure segments, unlocking SIMD vectorization and CSE opportunities blocked by conservative alias assumptions.
3. **LOSPRE (SPL-PCSP) + Three-Tier Exact/Joint Register Allocation**: Eliminates the 35%+ stack-spill storms and oversized stack frames seen in hot parsers such as `decode_json_raw` under blind LICM hoisting and heuristic register allocation.
4. **Native Zero-TLS OSDC Effects + Free Private Calling Conventions + Hydration-Time IPRA**: Package-private functions are freed from fixed C ABI register conventions; bottom-up IPRA shrinks register clobber sets across call trees, removing redundant callee-saved stack saves and restores.
5. **Automatic `^cold` Outlining + Whole-Program Hydration `Ext-TSP` Block Reordering**: Compacts hot loops and hot call chains into high fall-through sequential code streams, locking hot working sets inside the 32 KB L1 instruction cache.
6. **CGU-Native `flurry_rt` Inlining and Multiversion Specialization**: `memcpy`, `memcmp`, `u128` arithmetic, and OSDC continuation-switching primitives inline directly into hot loops and specialize fully for `--native-target` ISA extensions (AVX2, AVX-512, BMI2).

### 3. Phase I Target Backend Matrix

- **`target_x86_64` (Phase I Primary Target)**: Full Linux x86-64 support spanning baseline scalar, SSE2, SSSE3, PCLMUL, AVX2, AVX-512, and BMI1/BMI2 across both `TPDE` ultra-fast debug mode and `max-opt` peak mode.
- **`target_wasm` (Phase I Self-Hosted Plugin Target)**: Direct structured RVSDG lowering from `FlowIR` to Wasm32. Produces both user WebAssembly binaries and **self-hosted Proposal 0002 Tier-1 rule-package/pass plugins** without requiring LLVM for Wasm generation.
- **`backend_llvm` (Phase I Differential Oracle)**: Demoted to an ordinary leaf pipeline serving continuous three-way differential testing and exact performance comparison; moved to an optional external comparison package after M4–M5 acceptance.

---

## VII. Core Mechanism 4: Frontend Bidirectional Single-Flight Backend Reflection and Monotonic Upper-Bound Contract

This mechanism directly powers `meta.runtime.bounded_stack_bytes` (required for fixed-slot million-coroutine `BoundedStackPool<slot_bytes>` in [Proposal 0004](0004-zero-tls-effect-abi-and-osdc-unwinding.md)) and generalizes to hardware/codegen property reflection — including function frame upper bounds, call-closure total stack depth, machine code size, and Phase II GPU `shared_mem_bytes`, `register_count`, and eBPF 512-byte stack limits. It eliminates the structural flaw in which frontends estimate stack sizes conservatively while opaque backends overflow them silently.

### 1. Bidirectional Closed Loop: Pull Exact Queries + Push Budget Constraints

1. **Pull Exact Single-Flight Reflection (`ensure_cgu_facts`)**:
   - When `comptime` or elaboration queries a backend property of a function or call closure (such as `bounded_stack_bytes(worker)`), it sends a single-flight query `ensure_cgu_facts(target_cgu_key)` to the scheduler.
   - The scheduler traverses only the target's static call closure — strictly obeying Proposal 0004 coroutine stack-accounting rules:
     - truncates at unhandled `Capturing`/`Async` effect performs (whose frames switch off the coroutine stack);
     - excludes OSDCU `Drop` unwinding chains that run on `S0` rather than the coroutine stack;
     - **explicitly includes every on-demand `flurry_rt` atomic CGU** invoked within the closure —
     runs lightweight `FlowIR -> MachIR` register allocation and exact stack-frame layout, and returns a **machine-exact metric certificate `CguMetricCert`**.
   - **Causal Cycle Detection**: Reuses `Fcu`'s existing cross-thread `WaitGraph`. Ordinary cross-function reflection (such as `main` reflecting on `worker` to parameterize `BoundedStackPool<N>`) is naturally acyclic and content-hash cached. If a true causal self-reference cycle occurs (`f`'s own type or body depends on `frame_bytes(f)`), `WaitGraph` immediately emits a precise cycle diagnostic.
2. **Push Declarative Budget Constraints**:
   - Users and libraries can attach explicit budget contracts (such as `require_bounded_stack_bytes(f, 1024)` or `^attrs.codegen.max_frame(512)`).
   - Each budget enters the target CGU's Pass DAG as `HydrationContract.max_frame_bytes` and acts as a hard constraint during register allocation and frame layout. Push constraints also cleanly break self-bounding cycles when a declaration must commit to a fixed upper bound upfront.

### 2. Anti-Drift Law: Monotonic Upper-Bound Invariant (`CertifiedBound`)

- Any upper-bound metric read by frontend reflection is immediately frozen as an immutable **`CertifiedBound`** inside the CGU's `CguProduct.contracts`.
- Every downstream Pass DAG stage and hydration-layer optimization (including hydration-time inlining, IPRA, and block reordering) **may only preserve or reduce the true stack frame; exceeding an issued `CertifiedBound` is strictly prohibited**. If an aggressive optimization candidate would push the real frame above `CertifiedBound`, the optimizer must reject that candidate or fall back to a bound-preserving allocation.
- `luna check` and `luna build` execute the exact same single-flight `ensure_cgu_facts` query over the exact same content-addressed cache, eliminating check-vs-build semantic drift completely.

#### Valid Pull Reflection and Push Budget Patterns

```flurry
use meta.runtime.{bounded_stack_bytes, require_bounded_stack_bytes};

-- Push constraint: inject HydrationContract.certified_max_frame { bound_bytes: 512u32 }
^attrs.codegen.max_frame(512u32)
fn parse_header_frame(input: Slice<u8>) -> !ParseErr Header { ... }

-- Pull reflection: derive exact coroutine stack slot size from single-flight MachIR layout
fn worker_task(req: Request) -> #yield_now () { ... }

pub fn run_pool() -> !PoolErr () {
    const SLOT_BYTES: usize = bounded_stack_bytes(worker_task);
    -- SLOT_BYTES is now frozen as CertifiedBound on worker_task's CguProduct;
    -- hydration-layer IPRA or layout may shrink worker_task's frame, never grow it past SLOT_BYTES
    let pool = BoundedStackPool<SLOT_BYTES>.new(1_000_000usize)!;
    pool.spawn(worker_task)!
}
```

#### Breaking Self-Bounding Cycles via Push Constraints

When a subsystem must fix its own stack envelope independently of callers (or break a mutually recursive sizing boundary), a Push budget commits the upper bound upfront so callers read the committed contract without waiting on recursive frame layout:

```flurry
-- Push bound establishes a deterministic 1024-byte ceiling verified during MachIR frame layout
^attrs.codegen.max_frame(1024u32)
fn bounded_protocol_step(buf: Slice<u8>) -> !ProtoErr usize { ... }

pub fn verify_budget() -> () {
    require_bounded_stack_bytes(bounded_protocol_step, 1024usize);
}
```

#### `CguMetricCert` Contract Summary

| Certificate Field | Semantics | Included in Closure Accounting? |
|---|---|---|
| `self_frame_bytes` | Exact local + spill + alignment frame bytes of the single CGU | Always |
| `closure_stack_bytes` | Maximum static call-chain stack depth across reachable callees | Includes direct callees + on-demand `flurry_rt` CGUs |
| `osdc_cutoff_points` | Unhandled `Capturing`/`Async` perform sites where coroutine stack accounting terminates | Cut off per Proposal 0004; OSDCU `Drop` chains run on `S0` and are excluded |
| `code_size_bytes` | Encoded `.text` + `.text.cold` machine-code byte count | Reported for size-budgeted targets and Phase II constraints |
| `certified_bound_digest` | Content digest frozen into `HydrationContract.certified_max_frame` | Verified at Pass DAG commit and Hydration Gate 2 |

#### Rejected Causal Self-Reference Cycle (Intercepted by `WaitGraph`)

```flurry
-- REJECTED: direct causal cycle where self_sizing's local array size depends on its own frame_bytes
fn self_sizing() -> usize {
    const N: usize = bounded_stack_bytes(self_sizing);
    var scratch: Array<u8, N> = ...;
    scratch.len()
}
```

---

## VIII. Core Mechanism 5: Dehydrated Products, Custom Three-Path Hydration Linker, and CGU-Native `flurry_rt`

### 1. Dehydrated CGU Products (`CguProduct`)

Every Pass DAG concludes by committing a flat DOD, `mmap`-ready, content-addressed `CguProduct`:

```flurry
pub enum ProductPayload {
    -- debug / standard terminal state: directly encoded native machine sections and relocations (zero .o roundtrip)
    native_sections {
        sections: Vec<SectionBlob>,          -- .text / .text.cold / .rodata / .data / .eh_frame
        bb_layout: Vec<BbLayoutEntry>,       -- Propeller-style compact relative-offset basic blocks and weights
        relocs: Vec<CompactReloc>,
        unwind: OsdcUnwindFragment,
        debug: ?DebugLineFragment,
    },
    -- max-opt deep hydration state: optionally retains lightweight frozen MachIR for whole-program IPRA/layout before final encoding
    frozen_mach_ir { bytes: Vec<u8> },
    wasm_module { bytes: Vec<u8>, imports: Vec<WasmImport>, exports: Vec<WasmExport> },
    llvm_bitcode { bytes: Vec<u8> },         -- Transitional oracle payload
    -- Phase II reserved extension slot (heterogeneous device PTX/SPIR-V/WGSL, eBPF fragments, pure metadata products)
    ext_blob { format: SymId, bytes: Vec<u8> },
}

pub enum HydrationContract {
    interface_match { expected: Digest128 },
    certified_max_frame { bound_bytes: u32 },      -- Monotonic upper-bound contract: hydration must never exceed this bound
    layout_match { type_id: Digest128, bytes: u32, align: u32 },
    target_feature_gate { required_mask: u64 },
}

pub struct CguProduct {
    pub key: CguAtomKey,
    pub digest: Digest256,
    pub interface_hash: Digest128,
    pub payload: ProductPayload,
    pub exports: Vec<ExportedSymbol>,
    pub imports: Vec<ImportedRef>,
    pub contracts: Vec<HydrationContract>,
}
```

#### Physical Three-Region Layout of Serialized `CguProduct`

To guarantee constant-memory streaming hydration without pulling machine code or debug trees into RAM during symbol resolution, every persisted `CguProduct` is partitioned into three contiguous on-disk regions:

| Region | Contents | Loaded During Streaming Phase A? | Loaded During Streaming Phase B? | Loaded During Streaming Phase C? |
|---|---|---|---|---|
| **Region 1: Compact Header** | `key`, `digest`, `interface_hash`, `exports`, `imports`, `contracts`, section sizes/alignments, canonical section content hashes (for ICF), `bb_layout` summary weights, offsets to Regions 2 & 3 | Yes (streamed in bounded batches) | No (only resolved address table needed) | No |
| **Region 2: Code/Data & Relocs** | `sections`, `relocs`, `unwind` (or `frozen_mach_ir` / `wasm_module`) | Never | Yes (bounded `chunk_budget` windows, released immediately after `pwrite`) | No |
| **Region 3: Debug Fragments** | Optional `DebugLineFragment` and DWARF DIE blobs | Never | Never | Yes (independent single-pass sequential writer) |

### 2. Five Hydration Primitives and Unified Single-File / Multi-File Emission

The **Hydration Graph** is a directed acyclic graph declared in project configuration (`package.fl` or `build`), ending in **one or more `emit` output slots** that together produce a `HydrationManifest` — unifying single-binary self-contained distribution and multi-file engineering layouts under one declarative model.

| Hydration Primitive | Responsibility | Phase I Core Delivery | Phase II Seamless Extension |
|---|---|---|---|
| **`Merge`** | Collects same-domain `CguProduct`s; performs symbol resolution, hydration-layer optimization, section layout, and direct target format output | Host Linux ELF executable / `.a` / `.so`, `target_wasm` `.wasm` module | Multi-kernel CUDA Fatbin, SPIR-V / WGSL module, eBPF `.bpf.o`, Mach-O / PE |
| **`Embed`** | Packs an upstream hydrated artifact into a host read-only section and backfills symbol address/length and entry tables | Embedded Wasm plugins, static resources, built-in rule-package blobs | Embedded CUDA Fatbin, embedded eBPF `.bpf.o`, coprocessor firmware |
| **`Sidecar`** | Writes an upstream artifact as a standalone companion file while injecting its path + SHA-256 verification manifest into the host | Split debug files (`.dwp` / `.debug`), standalone `.wasm` plugins, multi-executable manifests | Standalone `.spv` / `.wgsl` / `.fatbin` |
| **`ExtractMeta`** | Extracts relocated symbol tables, layout maps, or reflection metadata from an already-hydrated artifact to feed downstream hydration nodes | C FFI symbol manifests, debug symbol maps, profiling metadata | **SPO reverse dependency**: hydrated Host emits resolved probe offsets into the eBPF hydrator |
| **`Bridge`** | Generates read-only binding tables or dispatch stubs fulfilling frontend-checked interface contracts using target metadata | CPUID multiversion dispatch jump tables, Wasm Host/Guest trampolines | CUDA argument encoding tables, Shader Descriptor binding tables |

#### Single-File and Multi-File Hydration Configuration Example

```flurry
-- Default zero-config target: Merge(host.native, .executable) -> single native executable

-- Multi-artifact example: emit main executable + standalone Wasm rule plugin + split debug symbols,
-- sharing 100% of the atomic CGU cache
hydration {
    let plugin = hydrate.merge {
        domain: wasm.plugin,
        format: .wasm,
    };
    let app = hydrate.merge {
        domain: host.native,
        format: .executable,
        separate_debug: true,
        inputs: [
            -- Changing this single line to hydrate.embed(plugin, .section = ".flurry.plugin")
            -- switches to a self-contained single binary with zero CGU recompilation
            hydrate.sidecar(plugin, "plugins/opt_rules.wasm"),
        ],
    };
    emit app.primary => "bin/my_app";
    emit app.debug   => "bin/my_app.debug";
    emit plugin      => "plugins/opt_rules.wasm";
}
```

#### `HydrationManifest` Delivery Contract

Every successful Hydration Graph run emits a machine-readable `HydrationManifest` describing every published artifact:
- **Artifact Entries**: Logical output slot name (`app.primary`, `app.debug`, `plugin`), resolved relative path, target domain (`host.native`, `wasm.plugin`), format tag (`.executable`, `.debug`, `.wasm`), byte length, and SHA-256 content digest.
- **Sidecar Integrity Bindings**: For every `Sidecar` edge, records the companion artifact's path and SHA-256 digest injected into the consuming host binary so runtime loaders verify companion files without ambiguity.
- **Zero-Recompilation Topology Switching**: Switching an upstream artifact between `hydrate.sidecar(...)` and `hydrate.embed(...)` modifies only the Hydration Graph recipe; all atomic `CguProduct` cache keys remain untouched, so zero CGUs recompile.

### 3. Custom Parallel · Incremental · Streaming Three-Path Hydration Linker (`luna_hydrate`)

Implemented directly in pure Flurry inside `compiler-neo` — reusing and extending [`symbol_elf.fl`](../../compiler-neo/driver/src/symbol_elf.fl) and [`symbol_dwarf.fl`](../../compiler-neo/driver/src/symbol_dwarf.fl) — `luna_hydrate` eliminates all runtime dependency on system `cc`, `ld`, or `lld`. Traditional linkers (including `ld`, `lld`, and full-in-memory parallel linkers like `mold`) retain every object's code sections, relocation tables, and multi-gigabyte DWARF debug sections in RAM simultaneously, routinely triggering OOM on Chromium-scale codebases on 8–16 GiB workstations. `luna_hydrate` therefore elevates **three complementary hydration paths** to first-class status:

1. **Path 1 — Dev / Incremental Hot-Patching Path (Inspired by `Wild`)**:
   - On initial ELF emission, reserves a configurable small percentage of slack space in code/data sections together with lightweight indirect jump tables.
   - When a developer edits a single function, `TPDE` recompiles **exactly 1 atomic CGU**, and `luna_hydrate` **overwrites that CGU's byte range in place inside the mapped output binary and incrementally patches only the affected relocations** (falling back to local page-segment relayout only if the function outgrows its reserved slack), completing the edit-build cycle in milliseconds.
2. **Path 2 — Release / High-Memory Full-Parallel Terminal Path (Inspired by ASPLOS '27 `mold` + ASPLOS '23 `Propeller`)**:
   - Free from C static-archive ordering rules and weak-symbol legacy semantics, runs data-parallel across all CPU cores: parallel input loading → lock-free atomic CAS symbol resolution → parallel dead-symbol GC → parallel ICF (identical code and constant folding) → bottom-up **IPRA** over the closed call graph → zero-disassembly **`Ext-TSP` basic-block and function hot/cold reordering** → parallel relocation computation and direct ELF writeout.
3. **Path 3 — Bounded-Memory Streaming Hydration Path (`Streaming Hydration Path`, Eliminating Chromium-Scale OOM)**:
   - Activates automatically when total input volume exceeds `--hydrate-mem-budget` (or explicitly via `--hydrate-streaming`). Exploits `CguProduct`'s strict header/payload/debug separation across three phases to pin peak RSS inside a constant memory budget decoupled from total code and debug volume, enabling standard 8–16 GiB machines to link tens-of-millions-of-lines codebases stably:
     - **Phase A — Lightweight Header Streaming Scan (Zero Resident Payloads)**: Reads only compact `CguProduct` headers in bounded batches (`exports`, `imports`, `contracts`, section sizes/alignments, `bb_layout` block weights, and **canonical section content hashes** for ICF) without retaining code payloads, relocation bodies, or DWARF debug blobs in memory. Completes whole-program symbol resolution, GC reachability, **payload-free hash-based ICF**, reverse-topological streaming **IPRA** (retaining only a tiny register-clobber bitmask per function), `Ext-TSP` block/function ordering, contract verification, and exact virtual-address / file-offset assignment.
     - **Phase B — Fixed-Offset Parallel Windowed Relocate & Emit (`Chunked Streaming Relocate & Emit`)**: Pre-allocates the output file to Phase A's computed size (`ftruncate`). A worker pool streams bounded `chunk_budget` windows of surviving CGUs' code/data and relocations, resolves relocations in place against the read-only global symbol address table, writes directly to exact target file offsets via `pwrite` (or windowed mappings), and immediately releases each window (`MADV_DONTNEED` / arena reset). Peak payload memory is strictly bounded by $O(\text{threads} \times \text{chunk\_budget})$.
     - **Phase C — Independent Single-Pass Streaming DWARF / Debug Pipeline**: Isolates debug sections (frequently > 80% of Chromium-scale link memory) from main binary linking and feeds them through an independent single-pass sequential writer and index builder (emitting either split `.debug`/`.dwp` files or streaming directly to the output tail), keeping zero whole-program DIE trees resident in memory.

#### Comparison of the Three Hydration Paths

| Path | Typical Mode | Peak Memory Profile | Incremental Granularity | Bit-Exact Output Parity |
|---|---|---|---|---|
| **Path 1: Dev Hot-Patch (`Wild`-style)** | `debug` / iterative edit loop | Proportional to active edited CGU + mapped binary header | In-place single-CGU byte overwrite within slack | Matches fresh `debug` build when slack-disabled or relaid out |
| **Path 2: Full-Parallel (`mold` + `Propeller`)** | `release` / `max-opt` on abundant RAM | Resident working set across all live CGUs | Whole-domain parallel re-hydration | Exact canonical reference (`threads=1 == threads=N`) |
| **Path 3: Bounded Streaming (`--hydrate-mem-budget`)** | Very large builds / memory-constrained hosts | Constant budget $O(\text{threads} \times \text{chunk\_budget})$ + compact header table | Whole-domain streaming re-hydration | **100% bit-identical to Path 2** (`in-memory == streaming`) |

#### External C FFI Compatibility Importer

When a project explicitly declares external native dependencies via `^attrs.ffi.link` (such as `libc`, `libm`, or third-party `.so`/`.a` libraries), the external importer parses ELF symbol tables and generates standard PLT/GOT entries and dynamic sections (`.dynamic`, `.dynsym`, `.rela.plt`) directly inside `luna_hydrate`, still without invoking system `cc` or `ld`.

```flurry
-- Explicit external C library linkage resolved directly by luna_hydrate's ELF importer
^attrs.ffi.link("m")
^attrs.abi(.c)
unsafe fn hypot(x: f64, y: f64) -> f64;
```

Because C FFI imports remain explicitly isolated behind `^attrs.ffi.link`, pure-Flurry packages without FFI links emit zero dynamic PLT/GOT indirections and zero external runtime library dependencies (`libc`-free static Linux ELF executables starting directly at `flurry_rt._start`).

#### Streaming Hydration Memory-Budget Accounting

Under `--hydrate-mem-budget=<bytes>`, `luna_hydrate` enforces strict per-phase memory partitioning:

1. **Header Table Allocation (Phase A)**: Stores only compact symbol indices, canonical section hashes, clobber bitmasks, `bb_layout` weights, and resolved virtual addresses. Machine code bytes and DWARF DIE streams are never copied into Phase A arenas.
2. **Windowed Relocation Buffer (Phase B)**: Computes `chunk_budget = remaining_budget / worker_threads` and streams Region 2 payloads strictly within that window. After `pwrite` completes for a chunk, its pages are returned immediately via `MADV_DONTNEED` or arena reset before the next window is read.
3. **Streaming Debug Writer (Phase C)**: Processes Region 3 debug fragments sequentially with a fixed ring buffer, emitting either a split `.debug`/`.dwp` artifact or appending sequentially to the output binary tail so debug data never competes with code/relocation working memory.

#### Four Hydration Hard Gates

1. **Zero Dangling `ImportedRef`**: Every imported symbol resolves unambiguously to a live exported atom or declared external FFI symbol.
2. **All Contracts Satisfied**: Every `interface_hash`, `CertifiedBound` (`certified_max_frame`), `layout_match`, and `target_feature_gate` check passes.
3. **Acyclicity and Cross-Path Determinism**: The Hydration Graph is strictly acyclic, and under identical configuration all paths produce 100% bit-identical outputs (`threads=1 == threads=N`, `in-memory == streaming`).
4. **Atomic `rename` Publication**: Final outputs stage to temporary files and publish atomically via `rename`; any error leaves existing target paths uncorrupted.

### 4. CGU-Native `flurry_rt` (Replacing External `compiler-rt.a` and `crt*.o`)

`flurry_rt` is a pure-Flurry low-level runtime system package structured into four submodules:

1. **Software Arithmetic and Wide Bit-Widths**: `i128`/`u128` multiplication, division, and modulo; `f16`/`bf16`/software IEEE-754 floating-point routines; multi-word `BitVec<N>` helper primitives.
2. **High-Performance Memory Primitives**: `memcpy`, `memmove`, `memset`, and `memcmp` written in pure Flurry with `std.simd`, posterior rule packages, and CPU-feature multiversioning.
3. **Startup and Control Runtime**: Minimal Linux x86-64 `_start` entry point (removing `crt1.o`, `crti.o`, and `crtn.o` completely), `stack_probe` preventing large stack frames from jumping past guard pages, atomic fallbacks where hardware instructions are absent, and direct adoption of the **zero-TLS OSDC continuation switching, stack pool, and unwinding runtime** already built in [`compiler-neo/backend_llvm/src/rt_*.fl`](../../compiler-neo/backend_llvm/src/).
4. **Runtime Error and Abort Stubs**: `runtime_abort` (backing the `DefaultAllocator` OOM zero-`AllocErr` paradigm) and controlled panic hooks.

**Key Architectural Dividend**: Every primitive in `flurry_rt` is an **on-demand ordinary atomic CGU** rather than an opaque external `.a` static library. It therefore participates directly in `FlowIR` inlining, hydration-time IPRA, and cross-domain projection — and is **counted with exact machine precision inside `bounded_stack_bytes` single-flight frame reflection**.

#### `flurry_rt` Replacement Mapping

| `flurry_rt` Submodule | Legacy External Artifact Replaced | Core Flurry Capabilities Used |
|---|---|---|
| `flurry_rt.arith` | `libcompiler_rt.a` (`__udivti3`, soft-float) | `BitVec<N>`, explicit `checked`/`wrapping` arithmetic, atomic CGUs |
| `flurry_rt.mem` | `libc` / `libcompiler_rt.a` `memcpy`/`memcmp` | `std.simd`, posterior rule packages, `^attrs.pipeline.multiversion` |
| `flurry_rt.start_osdc` | `crt1.o`, `crti.o`, `crtn.o`, external unwinder | Zero-TLS OSDC continuation switching, `stack_probe`, minimal `_start` |
| `flurry_rt.abort` | External `abort()` / C panic glue | `runtime_abort` backing `DefaultAllocator` zero-`AllocErr` OOM semantics |

---

## IX. Phase I Package Topology in `compiler-neo` and Implementation Milestones

### 1. Extending the Acyclic `compiler-neo` Package Dependency Graph

The new native compilation stack inserts cleanly between Layers 3 and 4 of the existing 17-package `compiler-neo` workspace while preserving strict DAG acyclicity:

```text
Layer 3A — Semantic Anchor and Projection Core (Zero Target Details)
  luna_iir       (existing; upgraded to atomic CGU emission + CguAtomKey, removing 256-decl bucketing)
  luna_pipeline  (new: Typed Pass DAG scheduler / InlineSummary index / single-flight ensure_cgu_facts / CguProduct / Tier 0-2 plugin bridge)

Layer 3B — Unique Mid-End, Superoptimization, and Machine Foundation
  luna_flow_ir   (new: flat SoA RVSDG + fine-grained state edges + Nesting Tree + cross-CGU inlining + SPL-PCSP/LOSPRE + Exo 2 Cursor)
  luna_egraph    (new: embedded ægraph + egglog/Slotted E-Graph + Statewalk DP extraction + SMT ProofCert verification bridge)
  luna_mach_ir   (new: SSA-form MachIR + TPDE single-pass skeleton + CSR pressure-aware DDG scheduler + SPL/SSA chordal/bounded Unison RA + checker)
  luna_hydrate   (new: custom parallel/incremental/streaming three-path hydration linker: Wild hot-patch + mold parallel + streaming path + Propeller Ext-TSP + IPRA + direct ELF emission + C FFI importer)

Layer 3C — Peer Target Pipeline Packages and Native Runtime (All Pure Flurry)
  flurry_rt      (new: on-demand atomic-CGU software arithmetic / SIMD memory primitives / _start / stack_probe / zero-TLS OSDC runtime)
  target_x86_64  (new: BitVec+pattern enum declarative x86-64 encoding + Crocus verified rules + TPDE & max-opt emission)
  target_wasm    (new: structured FlowIR -> Wasm32 direct lowering, self-hosting Tier-1 plugins)
  backend_llvm   (existing; demoted to transitional & three-way differential oracle leaf, internalizing legacy 256-decl batching)

Layer 4 — Unified Driver and CLI
  luna_driver    (upgraded: consumes HydrationRecipe to schedule Pass DAGs, single-flight reflection, and multi-artifact Hydration Graphs)
```

**Strict Layering Boundaries**:
- Layer 3A (`luna_iir`, `luna_pipeline`) never imports any target-specific ISA module or ELF/Wasm format encoder.
- Layer 3B packages (`luna_flow_ir`, `luna_egraph`, `luna_mach_ir`, `luna_hydrate`) depend strictly downward on Layer 3A and base utilities; `luna_flow_ir` remains strictly independent of `luna_mach_ir`.
- Layer 3C target packages (`target_x86_64`, `target_wasm`, `backend_llvm`) are peers with zero cross-target dependencies; removing `backend_llvm` at M5 requires zero edits to Layers 3A, 3B, or `target_x86_64` / `target_wasm`.

### 2. Five Vertical Phase I Delivery Milestones (Each Independently Verifiable)

| Milestone | Core Deliverables | Acceptance Gate |
|---|---|---|
| **M1: Atomic CGU, Attribute Routing/Augmentation Skeleton, and `flurry_rt` Adoption** | Deliver `luna_pipeline` (`CguAtomKey`, `^attrs.pipeline.*` routing & overlay resolution, Pass DAG scheduler, `CguProduct`, base `HydrationGraph`) and `flurry_rt` skeleton; move 256-decl bucketing into `backend_llvm` internal hydration; wire frontend `^attrs.compilation.project` and `ComplianceGate` | All 769+ `compiler-neo` tests and Stage-1 build pass 100% on "Atomic CGU → Pass DAG → LLVM Hydration"; editing a single function recompiles strictly 1 atomic CGU; `fn`/`static`/`mod` routing and overlay validation passes end-to-end |
| **M2: Unique Mid-End `luna_flow_ir` End-to-End** | Implement `IirUnit -> FlowIR` (RVSDG + fine-grained HO-DOSL state edges + Nesting Tree), `InlineSummary` cross-CGU inlining, SPL-PCSP ($O(n)$ liveness + LOSPRE), embedded `ægraph`, and core `Exo 2` Cursor primitives; consolidate `opt_inline_effects`, `opt_bitvec`, `opt_scan`, `match_dag`, `digit_chunk`, and `str_match` | `FlowIR -> backend_llvm` achieves 100% regression and behavioral differential parity; `backend_llvm` codebase shrinks substantially; mid-end optimization operates wholly independently of LLVM |
| **M3: `debug` 20× Target and Streaming Hydration Live (Zero LLVM)** | Implement `TPDE` single-pass `target_x86_64` (`BitVec` + `pattern enum` encoding), `luna_hydrate` (direct ELF emission + `Wild` incremental hot-patching + bounded-memory three-phase streaming path + C FFI dynamic importer + zero-`crt` `_start`), and `ensure_cgu_facts` bidirectional single-flight frame reflection with `CertifiedBound` gating | Zero `libLLVM` and zero system `cc`/`ld` pass the full language test suite, `std`, 1M `BoundedStackPool` coroutines, and `compiler-neo` Stage-1 → Stage-2; **measured `debug` backend + hydration is $\ge 20\times$ faster than `LLVM -O0`**; stress tests confirm streaming hydration under low memory budgets produces bit-identical output to in-memory hydration with zero OOM |
| **M4: `max-opt` +5% Overall / +20% Peak Target and Zero-LLVM Bootstrap Fixed Point** | Implement `target_wasm` + Tier-1 WASM sandbox execution, `luna_egraph` (`egglog` + `Slotted` + `Statewalk DP` + SMT `ProofCert`), complete `mach_ir` `max-opt` path (`Crocus` verified rules + CSR pressure-aware scheduling + SPL/SSA chordal/bounded `Unison` RA + checker), and `mold` parallel hydration + streaming/in-memory IPRA + `Ext-TSP` block reordering; mount `std.text.utf8` and `json_kit_neo` rule packages | Zero discrepancies in three-way differential testing (`TPDE == max-opt == backend_llvm`); **zero-LLVM `max-opt` beats `LLVM -O3 --native-target` by $\ge 5\%$ average across the comprehensive benchmark suite and $\ge 20\%$ on peak hotspot workloads**; **Stage-1 → Stage-2 → Stage-3 zero-LLVM self-hosting fixed point** verified |
| **M5: Third-Party Ecosystem and Multi-Artifact Hydration Sign-Off** | End-to-end verification of external packages mounting custom dialects, Tier 0/1 rule packages, `Exo 2` Cursor scheduling libraries, and single/multi-file hydration configurations via `^attrs.pipeline.*` and `^attrs.compilation.project`; finalize documentation and diagnostic code catalog | External extension packages (zero compiler source modifications) pass end-to-end; `backend_llvm` formally exits the default mainline into an optional external comparison package; Phase II design commences |

#### Phase I → Phase II Interface Freeze Checklist

At M5 sign-off, the following Phase I interfaces are frozen as stable contracts so Phase II heterogeneous backends (`target_ptx`, `target_spirv`, `target_wgsl`, `target_ebpf` with SPO, `target_aarch64`, `target_riscv64`, Mach-O/PE) attach without modifying Layers 3A or 3B:

1. **`CguAtomKey.{domain, role, kind, augment_hash, physical}`**: Supports arbitrary new `DomainId`s, device data blobs, and 1→N `split_child(u32)` products (including SPO `[EbpfSampler, HostObserver]`).
2. **`TargetLayoutSpec` and `ComplianceGate`**: Parameterizes pointer bit-width, endianness, alignment, address spaces, and permitted intrinsics per domain without hardcoding Host assumptions in `IirUnit`.
3. **`ProductPayload.ext_blob { format, bytes }`**: Carries heterogeneous device binaries (PTX, SPIR-V, WGSL, `.bpf.o`) and reverse metadata payloads cleanly through the `CguProduct` cache.
4. **Five Hydration Primitives (`Merge`, `Embed`, `Sidecar`, `ExtractMeta`, `Bridge`)**: Fully support forward embedding (`Embed` CUDA Fatbin / eBPF object), companion emission (`Sidecar` `.spv` / `.wgsl`), and reverse host-to-probe metadata feeding (`ExtractMeta` for SPO).
5. **Single-Flight Reflection (`ensure_cgu_facts`) and `CertifiedBound`**: Generalizes directly from CPU stack frame bounds (`bounded_stack_bytes`) to Phase II hardware budgets (`shared_mem_bytes`, `register_count`, and eBPF 512-byte stack verification).

---

## X. Key Risks and Engineering Discipline

1. **Authenticity of `max-opt` `+5%` Overall / `+20%` Peak Targets and Anti-Overfitting**:
   - Single microbenchmarks are never sufficient to declare completion. M4 acceptance must evaluate both peak hotspot workloads (`std.text.utf8`, `json_kit_neo`) and the comprehensive benchmark suite (`compiler-neo` self-hosting hotspots plus general data-structure, arithmetic, and state-machine benchmarks) against `LLVM -O3 --native-target` on identical hardware and ISA flags, attributing each speedup to concrete optimization layers.
2. **Compile-Time Tail-Latency Explosions in SPL DP, `Unison`, and E-Graph Saturation**:
   - Every exact, saturating, or combinatorial solver must enforce hard node-count, state-count, and fuel budgets: `Statewalk DP` throttles automatically by `statewalk width`; SPL DP falls back seamlessly to near-linear SSA chordal allocation beyond its boundary-liveness threshold; bounded `Unison` runs strictly on annotated or auto-detected compact hot inner loops. Any timeout degrades cleanly to a legal Reference Lowering with zero semantic drift.
3. **Semantic Divergence Across Dual Backends (`TPDE` vs. `max-opt`)**:
   - Automated three-way differential fuzzing against the `backend_llvm` transitional oracle (exercising boundary arithmetic, SIMD, bitvectors, effect resume/cancel, OSDC stack switching, and C FFI ABI), reinforced by `Crocus` rule-level SMT verification and `regalloc2`-style post-allocation checking, drives silent miscompilation risk toward zero.
4. **Boundary Degradation in Incremental Hot-Patching and Streaming Hydration**:
   - `Wild`-style slack reservation applies strictly to `debug`/incremental mode; when an edited function exceeds its reserved slack or triggers cross-section relayout, the hydrator automatically falls back to full parallel or streaming relayout. The streaming hydration path must guarantee 100% bit-identical output to the in-memory parallel path under strict `--hydrate-mem-budget`, and large DWARF debug sections must never spill back into resident heap memory.
5. **Implicit Recompilation Cascades Triggered by Frontend Reflection**:
   - `ensure_cgu_facts` tracks fine-grained dependency edges strictly over the reflected target's static closure and re-checks callers only when the target's `CertifiedBound` actually changes. When optimization shrinks a callee's frame without breaking a caller's certified Push bound, early cutoff halts invalidation immediately.
6. **Attribute Overlay Conflicts and Zero-Rework Phase II Extension Boundary**:
   - Frontend attribute validation explicitly rejects mutually exclusive primary routes and illegal Pass DAG anchors before scheduling. While Phase I defers full GPU/eBPF/ARM64 backends, `CguAtomKey.{domain, augment_hash}`, `TargetLayoutSpec`, `ComplianceGate`, `ProductPayload.ext_blob`, and all five hydration primitives (including `ExtractMeta` reverse metadata flows) are finalized in Phase I so Phase II integrates with zero architectural disruption.

### Risk-to-Gate Traceability Summary

| Risk ID | Primary Enforcement Gate | Automated Verification Harness |
|---|---|---|
| **Risk 1 (Benchmark Authenticity)** | M4 dual-tier benchmark gate | Reproducible hardware-locked suite comparing default `max-opt`, rule-pack `max-opt`, and `LLVM -O3 --native-target` |
| **Risk 2 (Solver Tail Latency)** | Hard per-CGU fuel/state/timeout caps | Pathological high-pressure / wide-expression fuzz corpus verifying bounded compile time + clean fallback |
| **Risk 3 (Dual-Backend Divergence)** | Three-way differential gate + `Crocus` + RA checker | Continuous randomized program generator verifying `TPDE == max-opt == backend_llvm` |
| **Risk 4 (Hydration Degeneration / OOM)** | Bit-equality & RSS cap gate | Multi-thousand-CGU + synthetic large-DWARF stress tests under strict `--hydrate-mem-budget` |
| **Risk 5 (Reflection Recompile Cascade)** | `WaitGraph` + Early-Cutoff cache gate | Incremental edit suite confirming non-binding frame shrinkage triggers zero caller re-elaboration |
| **Risk 6 (Overlay Conflicts & Phase II Lock-In)** | Frontend attribute validator + frozen 3A interfaces | Negative attribute diagnostic suite + mock `ext_blob` / `ExtractMeta` roundtrip integration tests |

---

## XI. Core References

1. Xuran Cai, Amir Kafshdar Goharshady, S. Hitarth, Chun Kit Lam. *Faster Chaitin-like Register Allocation via Grammatical Decompositions of Control-Flow Graphs*. ASPLOS 2025, DOI: `10.1145/3669940.3707286` (preprint HAL: `hal-04672403`).
2. Xuran Cai. *Enhancing Compiler Optimization Efficiency through Grammatical Decompositions of Control-Flow Graphs*. 2025, `arXiv:2507.16660`.
3. Giovanna Kobus Conrado, Amir Kafshdar Goharshady, Chun Kit Lam. *The Bounded Pathwidth of Control-Flow Graphs*. OOPSLA 2023, DOI: `10.1145/3622807`.
4. Ali Ahmadi, Majid Daliri, Amir Kafshdar Goharshady, Andreas Pavlogiannis. *Efficient Approximations for Cache-Conscious Data Placement*. PLDI 2022, DOI: `10.1145/3519939.3523436`.
5. Nico Reissmann, Jan Christian Meyer, Helge Bahmann, Magnus Själander. *RVSDG: An Intermediate Representation for Optimizing Compilers*. ACM TECS 2020, DOI: `10.1145/3391902`.
6. Yihong Zhang, Yisu Remy Wang, Oliver Flatt, et al. *Better Together: Unifying Datalog and Equality Saturation* (`egglog`). PLDI 2023, DOI: `10.1145/3591239`.
7. Oliver Flatt, Anjali Pal, Yihong Zhang, et al. *Efficient Extraction for Effectful E-graphs* (`eggcc` / Statewalk DP). OOPSLA 2026, DOI: `10.1145/3839530`, `arXiv:2609.31887`.
8. Chris Fallin. *ægraphs: Acyclic E-graphs for Efficient Optimization in a Production Compiler*. EGRAPHS @ PLDI 2023.
9. Rudi Schneider, Marcus Rossel, Amir Shaikhha, et al. *Slotted E-Graphs: First-Class Support for (Bound) Variables in E-Graphs*. PLDI 2025, DOI: `10.1145/3729326`.
10. Tobias Schwarz, Tobias Kamm, Alexis Engelke. *TPDE: A Fast Adaptable Compiler Back-End Framework*. CGO 2026, `arXiv:2505.22610`.
11. Roberto Castañeda Lozano, Mats Carlsson, Gabriel Hjort Blindell, Christian Schulte. *Combinatorial Register Allocation and Instruction Scheduling* (`Unison`). ACM TOPLAS 2019, DOI: `10.1145/3301488`.
12. Alexa VanHattum, Monica Pardeshi, Chris Fallin, Adrian Sampson, Fraser Brown. *Lightweight, Modular Verification for WebAssembly-to-Native Instruction Selection* (`Crocus`). ASPLOS 2024, DOI: `10.1145/3617232.3624862`.
13. Samuel Thomas, James Bornholt. *Automatic Generation of Vectorizing Compilers for Customizable Digital Signal Processors* (`Isaria`). ASPLOS 2024 (Best Paper), DOI: `10.1145/3617232.3624873` (and tensor-accelerator evolution `ACT`, OOPSLA 2026, DOI: `10.1145/3839457`).
14. Ghassan Shobaki, Justin Bassett, Mark Heffernan, Austin Kerbow. *Graph Transformations for Register-Pressure-Aware Instruction Scheduling*. CC 2022, DOI: `10.1145/3497776.3517771`.
15. Han Shen, Krzysztof Pszeniczny, Rahman Lavaee, et al. *Propeller: A Profile Guided, Relinking Optimizer for Warehouse-Scale Applications* (with Ext-TSP). ASPLOS 2023, DOI: `10.1145/3575693.3575727`.
16. Marcel Ulrich, Joachim Meyer, Roland Leißa, Sebastian Hack. *MimIR: An Extensible and Type-Safe Intermediate Representation for the DSL Age*. POPL 2025, DOI: `10.1145/3704840` (and *SSA without Dominance for Higher-Order Programs*, PLDI 2026, DOI: `10.1145/3808286`).
17. Yuka Ikarashi, Kevin Qian, Samir Droubi, et al. *Exo 2: Growing a Scheduling Language*. ASPLOS 2025, DOI: `10.1145/3669940.3707218`.
18. Rui Ueyama. *mold: A Massively Parallel Linker*. ASPLOS 2027 (accepted), `arXiv:2608.23228`.
