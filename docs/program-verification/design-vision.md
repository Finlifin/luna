# Program Verification and Structural Program Observation Vision (Post-Self-Hosting)

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/program-verification/design-vision.md)

> [!NOTE]
> This document records Flurry's architectural vision for **General Program Verification**, **Gradual Verification and Runtime Verification (RV)**, and **Structural Program Observation (SPO)**. The full verification and observation engines are scheduled for formal design and implementation after compiler self-hosting. At the current stage, this document fixes the core architectural direction, the interface boundaries with the `safe` memory-effect system, and the surface syntax conventions.

---

## 1. General Program Verification (OSL + Host Pipeline IIR)

### 1.1 Formal Foundation and Checking Location

Flurry's `verified` tier is designed around a deliberate pairing of program logic and compiler intermediate representation:

- **Formal foundation: Outcome Logic + Separation Logic (OSL)**
  - Flurry functions natively exhibit multi-exit semantics: normal value delivery `T`, optional absence `null` (`?T`), multi-label error rows `!E1 !E2` (`![E1, E2]`), and explicit verification check-failure paths.
  - **Outcome Logic** models multi-branch outcome decomposition ($\langle P \rangle\ C\ \langle \Phi \rangle$), directly matching Flurry's `outcomes` clauses and error rows. This enables a single function contract to express distinct, sharp postconditions for normal delivery and for each individual error exit—for example, a strong failure guarantee proving that a failed container reallocation leaves the old buffer pointer, length, and stored elements completely intact.
  - **Separation Logic** supplies separating conjunction (`*`) and the Frame Rule, providing local heap reasoning for pointers, slices, arenas, and heap-allocated containers without forcing callers to re-prove invariants over unrelated memory.

- **Checking carrier: Host Pipeline IIR (concrete instances)**
  - Formal verification does **not** execute on HIR or generic `BodyIr`; instead, it executes on concrete **host pipeline IIR** instances:
    - By the time an instance reaches host pipeline IIR, all `comptime` computation, `inline if` / `inline when` branches, `quote fn` expansions, CMTT splices, generic arguments, selected trait / `Drop` / `Allocator` implementations, and host target layout details (word size, field offsets, alignment, and zero-sized types) are fully resolved. Consequently, the OSL engine reasons over a concrete, first-order heap rather than an open-ended meta-program.
    - At the same time, IIR retains high-level structured control flow (`while`, `if`, `match`), closure captures, explicit error rows `!E`, and deterministic resource cleanup scopes, avoiding fragile control-flow reconstruction from low-level SSA.
    - Because checking attaches to a concrete pipeline IIR, future device pipelines (such as GPU concurrency verifiers) can integrate dedicated verification passes on their own target pipeline IIR, cleanly decoupled from host OSL.

- **Verification strategy for generic `verified fn`**
  - Generic `verified` functions are checked uniformly at their concrete host pipeline IIR instantiations rather than through a separate, approximate generic-level pseudo-IIR verifier.
  - Before any final artifact is delivered, every `verified` instance reachable in its dependency closure must hold a valid proof under the target layout.
  - Generic library authors exercise and validate key instantiations during development by writing test cases that instantiate their generic `verified` APIs with representative concrete types and allocators.

#### Why Host Pipeline IIR Beats Earlier or Later Stages

| Candidate Stage | What Is Resolved | Why It Is (or Is Not) Chosen for OSL |
| --- | --- | --- |
| HIR / Generic `BodyIr` | Syntax, scopes, abstract trait bounds | Unresolved comptime branches, abstract layouts, and uninstantiated `Drop` / `Allocator` impls force a much heavier higher-order meta-logic |
| **Host Pipeline IIR (chosen)** | Comptime, generics, selected impls, concrete target layout, structured control flow, explicit `!E` and cleanup scopes | Exact first-order heap layout plus intact structured control flow and multi-exit boundaries; naturally decouples host OSL from future device pipelines |
| Low-level SSA / LLVM IR | Lowered basic blocks, flattened stack slots, erased error rows | Structured loops, `outcomes`, and cleanup scopes are lost and would have to be heuristically reconstructed |

---

### 1.2 Unified Interface with the `safe` Memory-Effect System

Writing `verified` code does not require learning a second specification language disconnected from `safe`. Instead, `verified` reuses the exact same surface views and contract constructs as `safe` (HO-DOSL) and gives them a stronger, full OSL interpretation:

| Surface Syntax / `safe` (HO-DOSL) Concept | OSL Interpretation in the `verified` Tier |
| --- | --- |
| `ptr'refcell` | Single-cell points-to permission assertion `ptr ↦{π} v` (`read` corresponds to fractional permission $0 < \pi \le 1$; `write` and `kill` require exclusive permission $\pi = 1$) |
| `ptr'refcell(b..e)` | Iterated separating conjunction $\bigast_{i \in [b, e)} (\text{ptr} + i \mapsto\{\pi\} v_i)$ |
| `x'reach` | Abstract footprint predicate $\text{Reach}(x)$ describing the external memory slices reachable through `x` |
| Private container `spec fn` views (e.g., `vec.buffer()`) | Abstract separation predicate; explicitly unfolded and folded via take-view inside modules with private field visibility, and reasoned about across module boundaries via public `lemma` declarations |
| `.immortal` (including `.constant` and `.global`) | Persistent read-only or globally shared heap region $\mathcal{H}_{\text{immortal}}$ |
| `sub_view(V1, V2)` | Footprint containment implication $\text{Foot}(V_1) \subseteq \text{Foot}(V_2)$ |
| `separated(V1, V2)` | Separating conjunction `P(V1) * Q(V2)`, enabling application of the Frame Rule |
| `CapFact(V, ReadOnly \| Writable \| Align(N))` | Fractional read permission $\exists \pi.\, V \mapsto\{\pi\} \_$, exclusive write permission $V \mapsto\{1\} \_$, and pure alignment arithmetic precondition $\text{addr}(V) \bmod N = 0$ |
| `CallSpec` and `f(a)'call_outcomes` / `f(a)'call_view` | Higher-order OSL specification triple $\langle P_{\text{req}} \rangle\; f(a)\; \langle \Phi_{\text{outcomes},\,\text{ret\_view}} \rangle$ |
| `outcomes` branches and `!E` | OSL multi-exit outcome assertion $\Phi_1 \oplus_o \Phi_2$ |

> [!IMPORTANT]
> Ordinary Flurry pointers `*T` allow sequential aliasing. When lowering a signature to OSL, the verifier **must never** synthesize a separating conjunction `*` simply because two parameters both have pointer type `*T`. Memory cells may be split into a separating conjunction only when backed by an explicit `separated` contract, non-overlapping struct field layout, or proven disjoint address ranges.

#### Conceptual Example: Explicit Separation and Strong Failure Outcomes

The sketch below shows how `safe` view predicates (`separated`, `CapFact`), `'old` snapshots, labeled clauses, and multi-exit `outcomes` work together in one vocabulary:

```flurry
verified fn write_slot(dst: *u64, src: *u64)
where
    requires:distinct separated(dst'refcell, src'refcell),
    requires:readable CapFact(src'refcell, ReadOnly),
    requires:writable CapFact(dst'refcell, Writable),
    ensures:copied dst.* == src'old.*,
    ensures:src_unchanged src.* == src'old.*,
{
    dst.* = src.*;
}
```

Without `requires:distinct separated(dst'refcell, src'refcell)`, `dst` and `src` could alias the same cell. The verifier refuses to frame `src'refcell` across `dst.* = src.*` unless disjointness is stated or proved from distinct struct fields or disjoint slice intervals.

Similarly, for a fallible container operation such as buffer growth, OSL separates the normal and error outcomes cleanly:

```flurry
-- Conceptual sketch of strong failure guarantee via labeled `outcomes`
verified fn reserve_exact(buf: *RawBuf, needed: usize) -> !AllocErr void
where
    requires:valid buf.inv(),
    outcomes {
        case:ok => ensures:grown buf.cap() >= needed and buf.len() == buf'old.len(),
        case:need_realloc => ensures:preserved
            buf.ptr() == buf'old.ptr() and buf.len() == buf'old.len(),
    },
{
    buf'unfold(inv);
    ...
    buf'fold(inv);
}
```

---

### 1.3 Surface Syntax and Diagnostic Label Conventions

To keep verification diagnostics actionable and proof scripts predictable, the surface layer establishes four core conventions:

- **Duality of `asserts` and `assumes`**:
  - `asserts` introduces a static proof obligation or intermediate proof hint inside a function body; the verifier must prove it from the current symbolic state.
  - `assumes` introduces a conditional fact or establishes an explicit boundary to runtime dynamic verification (see Section 2).

- **`unfold` and `fold` as view-taking expressions**:
  - Expanding and re-packing abstract separation predicates reuses Flurry's postfix `expr'view` syntax—for example, `self'unfold`, `self'fold`, or a named predicate form such as `self'unfold(inv)` and `self'fold(inv)`.
  - Reusing view-taking avoids introducing scattered statement-only keywords and keeps predicate unfolding explicit, preventing automatic blind unfolding of recursive predicates from causing solver divergence.
  - Inside the defining module (where private fields are visible), methods unfold a container's abstract predicate, manipulate its raw pointers or slices, and fold the predicate back before returning. Across module boundaries, callers treat the predicate abstractly and reason through exported `lemma` declarations.

- **Unified `:label` diagnostic tags**:
  - Every verification clause and statement—`requires`, `ensures`, `case`, `asserts`, `assumes`, `invariant`, and `decreases`—accepts an optional `:label` suffix (such as `case:need_realloc`, `requires:in_bounds`, `ensures:sorted`, `invariant:prefix_ok`, or `decreases:remaining`).
  - When a proof fails or the SMT backend returns a counterexample, diagnostics report the exact `:label` alongside the source span, identifying which sub-obligation failed without forcing developers to decode raw solver output.

  ```flurry
  verified fn sum_prefix(xs: Slice<u32>, count: usize) -> total: u64
  where
      requires:in_bounds count <= xs.len(),
      ensures:non_negative total >= 0u64,
  {
      var i: usize = 0usize;
      var acc: u64 = 0u64;
      while i < count {
          invariant:prefix_ok i <= count;
          decreases:remaining count - i;
          acc = acc + xs[i].as(u64);
          i = i + 1usize;
      }
      acc
  }
  ```

- **Layered verification engine architecture**:
  - The engine follows a two-layer **OSL Symbolic Heap Execution + First-Order SMT Backend** design:
    1. **Symbolic heap execution** steps directly along structured host IIR control flow, tracking symbolic heap permissions, generations, and multi-outcome branches. Permission mismatches, missing `separated` evidence, or un-unfolded predicates are pinpointed directly at the offending IIR statement and source line.
    2. **First-order SMT solving** receives the stripped pure obligations—arithmetic, quantifiers, mathematical `Seq`/`Set` properties, and `spec fn` axioms—and feeds concrete counterexample models back into labeled diagnostics.

---

### 1.4 Boundary Between Algebraic Effects and `verified`

Flurry's algebraic effect system supports both direct-passing handlers and general resumable delimited continuations. The `verified` tier draws a sharp, principled boundary between the two:

- **Direct-passing algebraic effects are supported**: Direct-passing effects pass handler environments explicitly as values without capturing or resuming arbitrary non-local continuations. Their control flow remains first-order and structured, so OSL handles them cleanly within host pipeline IIR.
- **Non-direct-passing (general resumable delimited continuation) effects are not supported in `verified`**: Combining general multi-shot or arbitrarily resumable delimited continuations with separation logic remains an open research problem, and Flurry does not attempt an unsound approximation.
- **Bridging the boundary with `assumes`**: When `verified` code interacts with components that use non-direct-passing algebraic effects, the boundary is explicitly declared via `assumes`, delegating preservation of cross-boundary invariants to the gradual verification and runtime verification infrastructure described below.

| Effect Execution Strategy | Allowed in `verified`? | Verification Mechanism |
| --- | --- | --- |
| Pure / no effects | Yes | Full static OSL + SMT |
| Direct-passing algebraic effects (`^attrs.effects.direct_passing`) | Yes | Explicit environment passing in host pipeline IIR + OSL |
| General resumable delimited continuations | No (direct static proof) | Cross-boundary `assumes` checked by synchronous RV gate |

---

## 2. Gradual Verification, Runtime Verification, and Structural Program Observation (SPO)

### 2.1 Motivation for Gradual Verification

As a systems programming language, Flurry provides direct hardware control, dynamic dispatch, concurrency, FFI, and general algebraic effects. Requiring full static formal proof across an entire program is neither realistic nor desirable in systems engineering. Flurry therefore adopts **Gradual Verification**, letting teams combine static proof and dynamic checking smoothly along explicit boundaries:

1. **Static verification**: Properties within the decidable memory-effect fragment are discharged in `safe` (HO-DOSL), while deeper functional and heap invariants are discharged statically in `verified` (OSL + SMT), eliminating runtime overhead.
2. **Dynamic verification at explicit boundaries**: Properties crossing non-static boundaries—such as non-direct-passing algebraic effects, intricate runtime invariants, hardware/OS interactions, or unverified external components—are stated explicitly with `assumes` and delegated to the **Runtime Verification (RV)** engine.
3. **Same-source observation via SPO**: **Structural Program Observation (SPO)** serves as a core low-overhead observation substrate under RV, leveraging platform mechanisms such as eBPF to sample and monitor target programs without detaching observation logic from the program's type definitions.

### 2.2 Core Properties and Three-Role Architecture of SPO

Conventional eBPF workflows require authoring standalone C programs, manually reconciling BTF field offsets, and maintaining separate ring-buffer deserialization schemas—creating semantic drift between the observed program and its instrumentation. By contrast, **SPO observation code is completely same-source with the observed Flurry program**: both share the same Flurry types, enum discriminants, memory layouts, and compilation pipeline.

SPO partitions runtime observation into three collaborating roles:

1. **Observed Program**: Declares named sampling points at semantically meaningful locations and prepares the typed arguments when execution reaches each point.
2. **Sampler (kernel-space execution)**: Deployed onto kernel-space probe pipelines (such as eBPF), executing lightweight filtering, aggregation, and bounded state updates directly at the sampling point so irrelevant events never cross the kernel/user-space boundary.
3. **Observer (user-space execution)**: Receives the distilled event stream from the sampler and executes full user-space logic—structured logging, persistence, rich statistical analysis, external alerting, or interactive diagnostics.

| Role | Execution Domain | Typical Responsibilities | Overhead Profile |
| --- | --- | --- | --- |
| **Observed Program** | Target process / simulator / service | Declares sampling points and exposes typed arguments | Near-zero when unattached; minimal probe preparation when attached |
| **Sampler** | Kernel-space probe pipeline (e.g., eBPF) | In-place predicate filtering, counter aggregation, bounded FSM updates | Filters irrelevant traffic before any user-space copy |
| **Observer** | User-space monitor process | Logging, persistence, complex analytics, external alerts, interactive diagnostics | Runs only on distilled events emitted by the sampler |

> *(Future direction: Combining Flurry's purity analysis with [Pipeline Projection](../pipeline-projection/index.md), the compiler can explore automatically projecting the pure filtering and bounded finite-state transitions of a single observation definition into the kernel-space sampler pipeline while keeping logic that performs `system()` I/O in the user-space observer.)*

### 2.3 Same-Source Sampling Points: Function Templates and Hierarchical Paths

Sampling points build directly on Flurry's existing **function template (`template fn`)** facility (see [Function Templates](../functions/templates.md)). Using templates guarantees at the type-system level that the observed program (which supplies arguments) and the observer (which consumes them) agree on exact parameter names, types, and layouts.

Sampling point paths follow a uniform three-part hierarchical naming convention:

```text
object_path.motion.moment
```

- **`object_path`**: The structural path of the observed entity within the system hierarchy (for example, `GPUDevice.cluster.cta.sm.warp`).
- **`motion`**: The semantic action occurring on that entity (for example, `decode_instruction`, `execute`, or `resume`).
- **`moment`**: The exact lifecycle point of that action being observed (for example, `before`, `after`, or `error`).

The following example sketches an SPO observer attached to a GPU hardware simulator:

```flurry
-- `decode_instruction` is a sampling point defined by the simulator following the
-- `object_path.motion.moment` naming convention.
-- The observed program supplies arguments at the simulation site, and the observer
-- reuses the exact same signature through `use` template instantiation.
fn oh_my_little_gpu_observer use GPUDevice.cluster.cta.sm.warp.decode_instruction.after {
    return while not (cluster_id, cta_id, sm_id, warp_id) matches (0, 0, 0, 0);

    if decoded_instruction.opcode == .yield {
        println("Instruction: {}", decoded_instruction);
    }
}
```

Because `oh_my_little_gpu_observer` instantiates the simulator's sampling-point template via `use`, any layout change to `decoded_instruction` or coordinate change in the simulator is caught immediately at compile time rather than silently corrupting a binary trace buffer.

### 2.4 Cross-Sampling-Time Structured Organization (Post-Self-Hosting Design)

Single-point sampling captures isolated instants, whereas real-world observability and runtime verification frequently correlate events across time—measuring `before` → `after` latency, enforcing multi-instruction ordering protocols, or verifying that an invariant survives across an algebraic effect suspend/resume interval. Post-self-hosting design will focus on three structural mechanisms:

1. **Hierarchical scope mounting along `object_path`**:
   - Stateful observers mount onto a structural path prefix (such as `GPUDevice.cluster.cta.sm.warp` or `GPUDevice.cluster.cta`).
   - The runtime automatically uses the hierarchical instance identity as the state correlation key and tears down attached observer state when the target object or its parent scope exits—eliminating the manual global `HashMap` key-packing boilerplate and state leaks common in ad-hoc probe code.

2. **Structured cross-time protocols (Monitor Automaton)**:
   - Temporal protocols are authored as sequential structured control flow—for example, waiting for a start sampling point, forbidding a violating event within the active window, and completing upon an end event.
   - The compiler lowers these structured protocols into deterministic finite-state machines without unbounded outer loops, simultaneously satisfying kernel eBPF verifier constraints and serving directly as Runtime Verification monitor automata.

3. **Strict separation between Asynchronous Observation and Synchronous `assumes` Verification Gates**:

| Mode | Purpose | Event Transport & Timing | Overflow / Event-Loss Policy |
| --- | --- | --- | --- |
| **Observational / Async** | Tracing, simulator inspection, performance diagnostics | Asynchronous ring-buffer push from sampler to user-space observer; minimizes intrusion on observed program | Best-effort delivery; drop counters may be recorded without halting the program |
| **Enforcing / Sync** | Backing `assumes` on `verified` boundaries (e.g., checking that a memory region was not modified across a non-direct-passing algebraic effect) | State updated synchronously at sampling points and read synchronously at the `assumes` boundary | **Fail-closed**: buffer exhaustion or lost events conservatively trigger verification failure; never silently passes |

#### End-to-End Boundary Flow for `verified` + Non-Direct-Passing Effects

When a `verified` function must cross a non-direct-passing effect boundary:

1. Before suspending, the `verified` caller establishes its pre-boundary state and registers the monitored invariant scope.
2. While external code runs across the non-direct-passing handler, the **Enforcing / Sync** monitor updates its deterministic state synchronously at each relevant mutation sampling point.
3. Upon resumption, the `verified` function executes `assumes:region_intact ...`, which performs a synchronous read against the monitor gate.
4. If the monitor confirms no violation occurred and no events were dropped, verification soundness carries forward (`gradual_sound`); if a violation occurred or any monitor event was lost, execution halts immediately with a named verification failure (fail-closed).

This strict separation guarantees that asynchronous telemetry can never masquerade as formal evidence for a `verified` contract, while synchronous enforcement preserves soundness across every gradual boundary. For the formalized soundness model of gradual checks and synchronous monitor availability, see [Lean Semantics and OSL Verification Design](lean-osl.md).
